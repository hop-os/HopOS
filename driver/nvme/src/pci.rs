//! NVMe over PCIe (Linux `drivers/nvme/host/pci.c`): de O6N, de Altra en de
//! Pi 5.
//!
//! Het transport kent geen PCI: het board vindt de controller (klasse
//! 01:08:02), leest BAR0 die de firmware toewees (of wijst hem zelf toe: de
//! Pi 5 heeft geen firmware die het doet), zet memory-decode en
//! bus-mastering aan, en geeft het adres. Ziet de controller het geheugen
//! op een ander adres dan de CPU (het inbound-window van de RC van de Pi 5
//! legt DRAM op PCIe 0x10_0000_0000), dan geeft het board die verschuiving
//! mee ([`Nvme::new_behind`]). De SQ is een ring met een
//! tail-deurbel, de deurbellen liggen op de stride die de controller zelf
//! meldt (CAP.DSTRD); dat doet de core allemaal. Wat hier blijft, is de
//! opstart: CAP lezen en toetsen, en CC met onze eigen entry-maten.
//!
//! De lijn: de admin-CQ en de I/O-CQ melden zich allebei op vector 0
//! (Linux: de admin-queue deelt vector 0 met de eerste I/O-queue). Het
//! board zet die vector op MSI-X ([`Nvme::set_irq`]), en dan slaapt de
//! wachter van `blkdev::Queue` op de bel in plaats van na elke submit per
//! ronde te pollen. Niets maskeren, geen ack: een MSI-X is een flank, en de
//! wachter haalt de hele CQ leeg met één head-deurbel (Linux `nvme_irq`).

use super::{
    ADM_GET_FEATURES, CC_EN, CC_IOCQES, CC_IOSQES, COMMAND_TIMEOUT_NS, Cmd, DB, Error, Nvme,
    Q_ENTRIES, Result, Window,
};
use core::convert::Infallible;
use dev::Pa;

/// Hoeveel van BAR0 het board moet mappen: registers en de doorbells van
/// queue 0 en 1, bij de grootste stride die we accepteren.
pub const MMIO_LEN: u64 = 0x2000;
/// De grootste doorbell-stride die in [`MMIO_LEN`] past (4 << 4 = 64 bytes).
const MAX_DSTRD: u32 = 4;

const _: () = assert!(DB + (4 << (2 + MAX_DSTRD)) <= MMIO_LEN);

/// Het PCIe-transport: niets dan de standaard.
#[derive(Debug)]
pub struct Pci;

impl super::Transport for Pci {
    type Error = Infallible;
}

/// Get Features: Number of Queues. Geen data, mag altijd.
const FEAT_NUM_QUEUES: u32 = 0x07;

impl Nvme<Pci> {
    /// Reset de controller, zet de admin-queue op, identificeert
    /// controller en namespace 1, en meldt het I/O-queue-paar aan. `now`
    /// geeft monotone nanoseconden.
    ///
    /// # Safety
    ///
    /// `base` is BAR0 van een NVMe-controller, gemapt als Device voor
    /// minstens [`MMIO_LEN`] bytes en voor altijd; memory-decode en
    /// bus-mastering staan aan. `[dma, dma+dma_size)` is gemapt geheugen dat
    /// alleen deze driver en de controller gebruiken, nu en zolang het
    /// programma draait, op een adres dat de controller ziet zoals de CPU;
    /// het datablok (vanaf [`DATA_OFF`](super::DATA_OFF)) Normal, de rest
    /// niet gecached.
    pub unsafe fn new(base: Pa, dma: Pa, dma_size: u64, now: fn() -> u64) -> Result<Self> {
        // SAFETY: de voorwaarde van deze functie, met een bus die de
        // CPU-adressen ziet.
        unsafe { Self::new_behind(base, dma, dma_size, 0, now) }
    }

    /// Als [`new`](Self::new), achter een root-complex die het geheugen
    /// verschoven aanbiedt: de controller bereikt CPU-adres `a` van de
    /// DMA-regio op busadres `a + bus_off`. Elk adres dat de driver de
    /// controller geeft (de admin-queues, de I/O-queues, de PRP's en de
    /// PRP-lijsten) draagt die verschuiving; zelf leest en schrijft hij op
    /// het CPU-adres.
    ///
    /// # Safety
    ///
    /// Als [`new`](Self::new), met `[dma + bus_off, dma + bus_off +
    /// dma_size)` als het busbereik waarop de controller precies deze
    /// DMA-regio ziet.
    pub unsafe fn new_behind(
        base: Pa,
        dma: Pa,
        dma_size: u64,
        bus_off: u64,
        now: fn() -> u64,
    ) -> Result<Self> {
        let mut n = Self::at(Pci, base, dma, dma_size, now)?;
        n.bus_off = bus_off;
        let r = n.regs();
        let [lo, hi] = &r.cap;
        let cap = u64::from(lo.read()) | (u64::from(hi.read()) << 32);
        if cap == u64::MAX {
            return Err(Error::OffBus);
        }
        let mpsmin = (cap >> 48) & 0xf;
        let dstrd = ((cap >> 32) & 0xf) as u32;
        let mqes = (cap & 0xffff) + 1;
        if mpsmin != 0 || dstrd > MAX_DSTRD || mqes < u64::from(Q_ENTRIES) {
            return Err(Error::Unsupported { cap });
        }
        n.dstrd = dstrd;
        // CAP.TO is de langste tijd die de controller voor RDY vraagt, in
        // halve seconden; een trage controller krijgt die ruimte.
        n.timeout_ns = COMMAND_TIMEOUT_NS.max(((cap >> 24) & 0xff) * 500_000_000);

        r.cc.write(0);
        n.wait_ready(false)?;
        n.enable(CC_EN | CC_IOSQES | CC_IOCQES)?;
        n.identify_namespace()?;
        n.create_io_queues()?;
        n.started = true;
        Ok(n)
    }

    /// Zet het venster van het blokcontract: `blocks` blokken van de schijf
    /// vanaf `first`, in plaats van de hele namespace. Voor een schijf waar
    /// de machine ook van boot (de CM5: de partitietabel en de bootpartitie
    /// vooraan, hopfs in zijn eigen partitie erachter, `fw::mbr`). Hetzelfde
    /// venster als dat van de ANS na macOS: LBA 0 van het contract is blok
    /// `first`, [`sectors`](Nvme::sectors) is de maat van het venster, en
    /// een schrijf erbuiten weigert de core (de invariant van [`Nvme`]).
    /// Lezen met [`read_at`](Nvme::read_at) mag de hele schijf (de tabel).
    ///
    /// Vóór het eerste verzoek van het blokcontract, in de probe: het
    /// venster verschuift wat LBA 0 is.
    pub fn set_window(&mut self, first: u64, blocks: u64) -> Result {
        self.ready()?;
        let ok = blocks != 0
            && first
                .checked_add(blocks)
                .is_some_and(|end| end <= self.blocks);
        if !ok {
            return Err(Error::BadWindow {
                first,
                blocks,
                usable_first: 0,
                usable_last: self.blocks.saturating_sub(1),
            });
        }
        // INVARIANT: het venster ligt binnen de namespace, hierboven
        // getoetst.
        self.window = Some(Window { first, blocks });
        Ok(())
    }

    /// De zelftest van de lijn: één admin-opdracht zonder data (Get
    /// Features, Number of Queues) die ter plekke wacht; zijn completion op
    /// de admin-CQ geeft een interrupt op vector 0.
    pub fn fire_irq(&mut self) -> Result {
        self.admin(Cmd {
            opc: ADM_GET_FEATURES,
            cdw10: FEAT_NUM_QUEUES,
            ..Cmd::default()
        })
    }
}

#[cfg(test)]
mod tests {
    //! Wat alleen PCI doet: CAP toetsen, CC met eigen maten, de stride. De
    //! rest is de core (`tests.rs`), tegen dezelfde nep-controller.

    use super::*;
    use crate::tests::{machine, now, with};
    use crate::{ADM_CREATE_CQ, ADM_CREATE_SQ, ADM_IDENTIFY, DMA_NEED, MAX_TRANSFER, PAGE};
    use blkdev::{AsyncBlockDevice, BlockIo, Spin, block_on};
    use std::vec;
    use std::vec::Vec;

    fn new(cap: u64, lbads: u8) -> (crate::tests::Mem, Result<Nvme<Pci>>) {
        let m = machine(MMIO_LEN, PAGE);
        dev::write64(m.base, cap);
        with(|c| (c.disk, c.lbads) = (vec![0; 4096 << lbads], lbads));
        // SAFETY: registers en DMA liggen in `m`, dat de toets overleeft.
        let n = unsafe { Nvme::<Pci>::new(m.base, m.dma, DMA_NEED, now) };
        (m, n)
    }

    #[test]
    fn new_brings_the_controller_up_with_its_own_cc_on_the_stride_of_cap() {
        let (m, n) = new(1023 | (2 << 32), 9);
        let mut n = n.unwrap();
        assert_eq!((n.block_size(), n.blocks()), (512, 4096));
        assert_eq!(
            (n.max_transfer(), n.model()),
            (MAX_TRANSFER, "HopOS Fake NVMe")
        );
        // CDW10 [7:0] en CDW11: de CQ met PC en IEN op vector 0.
        let admin: Vec<(u8, u64)> = with(|c| {
            c.log
                .iter()
                .map(|e| (e.opc, e.at & 0xffff_ffff_0000_00ff))
                .collect()
        });
        assert_eq!(
            admin,
            [
                (ADM_IDENTIFY, 1),
                (ADM_IDENTIFY, 0),
                (ADM_CREATE_CQ, (3 << 32) | 1),
                (ADM_CREATE_SQ, (0x1_0001 << 32) | 1)
            ]
        );
        let r = |off: u64| dev::read32(m.base.add(off));
        assert_eq!(r(0x24), (63 << 16) | 63);
        assert_eq!(u64::from(r(0x28)), (m.dma.0 + 0x4000) & 0xffff_ffff);
        assert_eq!(r(0x14), CC_EN | CC_IOSQES | CC_IOCQES);
        // DSTRD 2: deurbellen per 16 bytes. Admin: SQ-tail en CQ-head 4.
        assert_eq!((r(0x1000), r(0x1010)), (4, 4));
        let q = blkdev::Queue::new(&mut n, Spin);
        let mut io = &q;
        block_on(io.write(0, &[1; 512])).unwrap();
        drop(q);
        assert_eq!((r(0x1020), r(0x1030)), (1, 1));
    }

    /// Het board hangt de bel eraan; de wachter slaapt erop. De zelftest
    /// is één admin-opdracht op CID 0 zonder data.
    #[test]
    fn the_board_wires_the_bell_and_the_self_test_is_one_admin_command() {
        static BELL: sync::Signal = sync::Signal::new();
        let (_m, n) = new(1023, 9);
        let mut n = n.unwrap();
        assert!(n.irq().is_none());
        n.set_irq(&BELL);
        assert!(n.irq().is_some_and(|b| core::ptr::eq(b, &BELL)));
        with(|c| c.log.clear());
        n.fire_irq().unwrap();
        let got: Vec<(u8, usize, u16, u64, u64)> = with(|c| {
            c.log
                .iter()
                .map(|e| (e.opc, e.q, e.cid, e.at, e.prp1))
                .collect()
        });
        assert_eq!(got, [(ADM_GET_FEATURES, 0, 0, 7, 0)]);
    }

    /// Achter een RC die DRAM verschoven aanbiedt (de Pi 5: PCIe
    /// 0x10_0000_0000 is CPU 0) draagt elk adres dat de controller krijgt
    /// de verschuiving: ASQ en ACQ, de PRP's van de identify, van de
    /// queues en van de data, en elke plek in een PRP-lijst. De
    /// nep-controller rekent terug en voert alles op het CPU-adres uit:
    /// komt de data heel terug, dan klopte elk adres.
    #[test]
    fn behind_a_shifted_window_every_address_carries_the_offset() {
        const OFF: u64 = 0x10_0000_0000;
        let m = machine(MMIO_LEN, PAGE);
        dev::write64(m.base, 1023);
        with(|c| (c.disk, c.lbads, c.bus_off) = (vec![0; 4096 << 9], 9, OFF));
        // SAFETY: registers en DMA liggen in `m`, dat de toets overleeft.
        let mut n = unsafe { Nvme::<Pci>::new_behind(m.base, m.dma, DMA_NEED, OFF, now) }.unwrap();
        assert_eq!((n.block_size(), n.blocks()), (512, 4096));
        assert_eq!(n.model(), "HopOS Fake NVMe");
        let r = |off: u64| u64::from(dev::read32(m.base.add(off)));
        let dma = m.dma.0.wrapping_add(OFF);
        assert_eq!(r(0x28) | (r(0x2c) << 32), dma + 0x4000, "ASQ");
        assert_eq!(r(0x30) | (r(0x34) << 32), dma + 0x8000, "ACQ");
        let prps: Vec<(u8, u64)> = with(|c| c.log.iter().map(|e| (e.opc, e.prp1)).collect());
        assert_eq!(
            prps,
            [
                (ADM_IDENTIFY, dma + crate::DATA_OFF),
                (ADM_IDENTIFY, dma + crate::DATA_OFF),
                (ADM_CREATE_CQ, dma + 0x14000),
                (ADM_CREATE_SQ, dma + 0x10000)
            ]
        );
        // Eén pagina, twee pagina's, en een lijst (drie en meer): schrijven
        // en teruglezen.
        with(|c| c.log.clear());
        let q = blkdev::Queue::new(&mut n, Spin);
        let mut io = &q;
        for (lba, len) in [(0u64, 512usize), (8, 8192), (64, 64 << 10)] {
            let data: Vec<u8> = (0..len).map(|i| (i as u64 * 7 + lba) as u8).collect();
            block_on(io.write(lba, &data)).unwrap();
            let mut back = vec![0; len];
            block_on(io.read(lba, &mut back)).unwrap();
            assert_eq!(back, data, "{len} bytes at lba {lba}");
        }
        drop(q);
        with(|c| {
            assert!(c.log.iter().all(|e| e.prp1 >= dma + crate::DATA_OFF));
            // De lijst van de grote opdracht staat in de PRP-pagina's, op
            // het busadres.
            let big = c.log.iter().find(|e| e.nlb == 128).unwrap();
            assert!((dma + 0x18000..dma + crate::DATA_OFF).contains(&big.prp2));
            let two = c.log.iter().find(|e| e.nlb == 16).unwrap();
            assert!(two.prp2 >= dma + crate::DATA_OFF);
        });
    }

    /// Een schijf met een bootpartitie vooraan: het venster begint
    /// erachter. LBA 0 van het contract is het eerste blok van het
    /// venster, de maat is die van het venster, de blokken ervoor blijven
    /// zoals ze waren (ook na een schrijf op LBA 0 en een op de laatste
    /// LBA), en de core weigert elke schrijf die onder of over het venster
    /// zou vallen. Lezen mag overal: zo leest het board de tabel.
    #[test]
    fn a_window_keeps_every_write_behind_the_boot_partition() {
        const FIRST: u64 = 1024;
        const BLOCKS: u64 = 4096 - FIRST;
        let (_m, n) = new(1023, 9);
        let mut n = n.unwrap();
        with(|c| c.disk.fill(0xb0));
        assert_eq!(blkdev::Disk::sectors(&n), 4096, "the whole namespace");
        // Een venster buiten de schijf, of leeg, komt er niet.
        for (first, blocks) in [(FIRST, BLOCKS + 1), (4096, 1), (0, 0), (u64::MAX, 2)] {
            assert!(
                matches!(n.set_window(first, blocks), Err(Error::BadWindow { .. })),
                "{first}+{blocks}"
            );
        }
        n.set_window(FIRST, BLOCKS).unwrap();
        assert_eq!(blkdev::Disk::sectors(&n), BLOCKS);
        // Blok 0 (de tabel) lezen mag, buiten het venster.
        let mut table = [0u8; 512];
        n.read_at(0, &mut table).unwrap();
        assert_eq!(table, [0xb0; 512]);
        // De core weigert een schrijf onder het venster, eroverheen aan
        // het begin, en voorbij het einde.
        for (block, len) in [(0, 512), (FIRST - 1, 512), (FIRST - 1, 1024), (4095, 1024)] {
            let r = n.start_write(block, &vec![0xee; len], 0);
            assert!(
                matches!(
                    r,
                    Err(Error::OutsideWindow {
                        first: FIRST,
                        blocks: BLOCKS,
                        ..
                    })
                ),
                "{len} bytes at block {block}: {r:?}"
            );
        }
        with(|c| c.log.clear());
        let q = blkdev::Queue::new(&mut n, Spin);
        let mut io = &q;
        block_on(io.write(0, &[0x11; 4096])).unwrap();
        block_on(io.write(BLOCKS - 1, &[0x22; 512])).unwrap();
        // Het contract kent niets voorbij het venster.
        assert!(block_on(io.write(BLOCKS, &[0x33; 512])).is_err());
        assert!(block_on(io.write(BLOCKS - 1, &[0x33; 1024])).is_err());
        let mut back = [0u8; 4096];
        block_on(io.read(0, &mut back)).unwrap();
        assert_eq!(back, [0x11; 4096]);
        drop(q);
        with(|c| {
            // Elke schrijf die de controller zag, lag in het venster.
            let writes: Vec<(u64, u32)> = c
                .log
                .iter()
                .filter(|e| e.opc == crate::IO_WRITE)
                .map(|e| (e.at, e.nlb))
                .collect();
            assert_eq!(writes, [(FIRST, 8), (4095, 1)]);
            let at = |b: u64| (b as usize) << 9;
            assert!(c.disk[..at(FIRST)].iter().all(|&b| b == 0xb0), "below");
            assert!(c.disk[at(FIRST)..at(FIRST + 8)].iter().all(|&b| b == 0x11));
            assert!(c.disk[at(FIRST + 8)..at(4095)].iter().all(|&b| b == 0xb0));
            assert!(c.disk[at(4095)..].iter().all(|&b| b == 0x22));
        });
    }

    #[test]
    fn the_controller_is_checked_before_it_is_trusted() {
        for (cap, lbads, want) in [
            (u64::MAX, 9, Error::OffBus),
            (
                1023 | (1 << 48),
                9,
                Error::Unsupported {
                    cap: 1023 | (1 << 48),
                },
            ),
            (
                1023 | (5 << 32),
                9,
                Error::Unsupported {
                    cap: 1023 | (5 << 32),
                },
            ),
            (31, 9, Error::Unsupported { cap: 31 }),
            (
                1023,
                8,
                Error::Namespace {
                    blocks: 4096,
                    lbads: 8,
                },
            ),
        ] {
            assert_eq!(new(cap, lbads).1.err(), Some(want), "CAP {cap:#x}");
        }
    }
}
