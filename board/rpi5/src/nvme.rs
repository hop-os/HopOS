//! De NVMe van de Pi 5: de externe PCIe x1 (pcie1, de FFC-connector; op
//! een CM5 de M.2 van de carrier), met de schijf erachter als het
//! blokapparaat onder hopfs.
//!
//! De firmware doet hier niets van (zoals bij de RP1-link): de RC opzetten,
//! de link trainen, de BAR's toewijzen en de lijn bedraden is van ons. Het
//! adresplan is dat van de device tree van de Pi 5 (bcm2712.dtsi en
//! bcm2712-ds.dtsi, raspberrypi/linux rpi-6.12.y; de DTB in
//! `image/firmware/rpi5` zegt hetzelfde, de test hieronder legt de
//! constanten ernaast):
//!
//! - de RC op 0x10_0011_0000, bridge-reset 43 in dezelfde SW_INIT-bank als
//!   pcie2, het gedeelde RESCAL-blok; geen klok en geen voeding in de DT
//!   (de FFC draagt 5 V zodra de Pi aan staat);
//! - outbound: CPU 0x1b_8000_0000 is PCIe 0x8000_0000 (32-bit, niet
//!   prefetchable; de DT geeft 2 GiB, wij gebruiken de eerste, die de
//!   vaste tabel als Device mapt). Daar komen de BAR's van de schijf;
//! - inbound: al het DRAM op PCIe 0x10_0000_0000 (hetzelfde venster als de
//!   RP1 heeft), dus de controller ziet de DMA-regio op CPU-adres plus
//!   [`BUS_OFF`] (`Nvme::new_behind`);
//! - de lijn: MSI-X naar MIP1 (0x10_0013_1000; `msi-parent = <&mip1>`,
//!   niet het MSI-blok van de RC zelf: dat is de overlay
//!   `pciex1-compat-pi5,no-mip`). De endpoint schrijft zijn vector naar
//!   PCIe 0xff_ffff_f000, een tweede inbound-window legt dat op MIP1, en
//!   MIP1 maakt van de data 8 + n een flank op GIC-SPI 247 + 8 + n (Linux
//!   `irq-bcm2712-mip.c`: `brcm,msi-offset = 8` telt bij de data én bij de
//!   SPI). Vector 0 is dus INTID 287;
//! - `brcm,clkreq-mode = "safe"` en `brcm,fifo-qos-map = <3 3 3 3>`
//!   (`driver_brcmpcie`: `with_safe_clkreq`, `Qos::Fifo`).
//!
//! De probe raakt pcie1 alleen aan als zijn node in de DTB aan staat
//! (`dtparam=pciex1` in config.txt; `image/rpi5.sh` zet hem). Zonder die
//! regel, of zonder iets op de connector, is er geen schijf en loopt de
//! boot door zoals voorheen: geen link is één regel en een geparkeerde
//! poort, na de 300 ms die de training krijgt.
//!
//! NIET OP IJZER GEZIEN (17-12): alles hieronder is op de host bewezen
//! tegen nep-registerblokken en een nep-configruimte. De checklist voor de
//! eerste boot staat in docs/boards-pi.md ("De NVMe op pcie1").

use crate::{Bcm2712, MIP_MSI_ADDR, PCIE_SW_INIT, RP1_BUS_OFF};
use board::Error;
use board_raspi::DiskCtx;
use core::fmt;
use cpu::irq::{Line, Trigger};
use dev::Pa;
use driver_brcmpcie::{InWin, OutWin, Qos, Rc};
use driver_nvme::{Nvme, pci::Pci};
use driver_pcie::{
    self as pcie, Bar, Bdf, CMD_INTX_DISABLE, Config, Function, Link, MmioWindow, Msix, MsixTable,
};
use sync::Signal;

/// De PCIe-root-complex van de externe x1-link (pcie1).
pub const PCIE1: Pa = Pa(0x10_0011_0000);
/// Het bridge-reset-id van pcie1 in de SW_INIT-bank.
pub const PCIE1_SW_INIT_ID: u32 = 43;
/// MIP1: het MSI-X-doel van pcie1.
pub const MIP1: Pa = Pa(0x10_0013_1000);
/// De eerste SPI van MIP1 (`msi-ranges`).
pub const MIP1_FIRST_SPI: u32 = 247;
/// `brcm,msi-offset` van MIP1: de data van vector n is 8 + n, en zijn SPI
/// ligt evenveel boven [`MIP1_FIRST_SPI`].
pub const MIP1_MSI_OFFSET: u32 = 8;
/// Het outbound-window: waar de CPU de BAR's van de schijf ziet.
pub const MEM_CPU: u64 = 0x1b_8000_0000;
/// Het PCIe-adres van het begin van het outbound-window.
pub const MEM_PCIE: u64 = 0x8000_0000;
/// De maat die we ervan gebruiken: de ene gigabyte die de vaste tabel mapt.
pub const MEM_SIZE: u64 = 0x4000_0000;
/// De DMA-vertaling: busadres = fysiek + dit, zoals bij de RP1.
pub const BUS_OFF: u64 = RP1_BUS_OFF;
/// De `compatible` van de drie PCIe-controllers van de BCM2712.
pub const PCIE_COMPAT: &str = "brcm,bcm2712-pcie";
/// De klassecode van een NVMe-controller: mass storage, NVM, NVMe.
pub const CLASS_NVME: u32 = 0x01_08_02;
/// De link-generatie (`max-link-speed = <2>`; gen 3 is op de Pi 5 een
/// knop van de eigenaar, `dtparam=pciex1_gen=3`, en niet de onze).
const LINK_GEN: u32 = 2;
/// `brcm,fifo-qos-map = /bits/ 8 <3 3 3 3>`: een nibble per kwart FIFO.
const FIFO_QOS: u32 = 0x3333;

/// De endpoint achter de RC.
const EP: Bdf = Bdf {
    bus: 1,
    dev: 0,
    func: 0,
};

/// Hoe lang een endpoint na de training mag zwijgen voor hij er niet is
/// (PCIe r5.0 §6.6.1: tot een seconde na de reset mag hij "nog niet"
/// zeggen; de RC herhaalt zelf ~240 ms per lezing).
const EP_READY_NS: u64 = 1_000_000_000;
/// Hoe lang de zelftest op zijn interrupt wacht (zoals op de UEFI-boards).
const IRQ_TEST_NS: u64 = 50_000_000;

/// De GIC-lijn van MIP1-vector `v`, en zijn soort: een MSI via de MIP is
/// een flank (zoals `mip_line` van de RP1).
#[must_use]
pub const fn mip1_line(v: u32) -> (Line, Trigger) {
    (
        Line(32 + MIP1_FIRST_SPI + MIP1_MSI_OFFSET + v),
        Trigger::Edge,
    )
}

/// Waar de poort staat: de adressen die op de Pi 5 vast zijn, en die een
/// host-test door blokken in RAM vervangt.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Port {
    /// De RC.
    pub(crate) rc: Pa,
    /// De SW_INIT-bank van de bridge-resets.
    pub(crate) sw_init: Pa,
    /// De MIP van deze poort.
    pub(crate) mip: Pa,
    /// Het CPU-adres van PCIe-adres 0 in het outbound-window: een BAR op
    /// busadres `b` staat voor de CPU op `b + mem_off` (modulo 2^64).
    pub(crate) mem_off: u64,
}

impl Port {
    /// pcie1 van de Pi 5.
    pub(crate) const PI5: Self = Self {
        rc: PCIE1,
        sw_init: PCIE_SW_INIT,
        mip: MIP1,
        mem_off: MEM_CPU - MEM_PCIE,
    };

    /// De RC van deze poort met het adresplan van pcie1.
    ///
    /// # Safety
    ///
    /// `rc` ([`driver_brcmpcie::MMIO_SIZE`]) en `sw_init` zijn gemapte
    /// blokken van een BCM2712-RC en zijn resetbank.
    pub(crate) unsafe fn root(&self, now: fn() -> u64) -> Rc {
        let inb = [
            // Al het DRAM.
            Some(InWin {
                pcie: BUS_OFF,
                cpu: 0,
                size: 0x10_0000_0000,
            }),
            // De MIP: het MSI-X-doel van de schijf.
            Some(InWin {
                pcie: MIP_MSI_ADDR,
                cpu: self.mip.0,
                size: 0x1000,
            }),
            None,
            None,
        ];
        let out = OutWin {
            cpu: MEM_PCIE.wrapping_add(self.mem_off),
            pcie: MEM_PCIE,
            size: MEM_SIZE,
        };
        // SAFETY: de voorwaarde van deze functie; de windows zijn het
        // adresplan van pcie1.
        unsafe {
            Rc::new(
                driver_brcmpcie::Soc::Bcm2712,
                self.rc,
                self.sw_init,
                PCIE1_SW_INIT_ID,
                LINK_GEN,
                out,
                inb,
                now,
            )
        }
        .with_qos(Qos::Fifo(FIFO_QOS))
        .with_safe_clkreq()
    }

    /// Het CPU-adres van busadres `bus` in het outbound-window.
    pub(crate) const fn cpu(&self, bus: u64) -> Pa {
        Pa(bus.wrapping_add(self.mem_off))
    }
}

/// Legt een link stil die een vorige eigenaar liet staan, vóór de bridge
/// eronder gereset wordt: de kern vóór een flip (zijn schijf doet nog DMA
/// naar zijn queues), of de bootloader die van NVMe bootte. Bus-mastering
/// uit en PERST# vast (`Rc::turn_off`): PERST# reset een NVMe-controller
/// helemaal, er is geen driver-stap vooraf nodig zoals bij de GEM. Een
/// koude boot van de kaart vindt de link down en doet niets. Geeft of er
/// iets stil te leggen viel.
pub(crate) fn quiesce(rc: &Rc) -> bool {
    let (phy, dl) = rc.link_status();
    if !(phy && dl) {
        return false;
    }
    rc.turn_off();
    true
}

/// Wat er achter de getrainde link hangt.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Behind {
    /// Niets dat binnen [`EP_READY_NS`] op 01:00.0 antwoordt.
    Silent,
    /// Iets anders dan een NVMe-controller; niet aangeraakt.
    Other(Function),
    /// De schijf, met zijn BAR's toegewezen en open.
    Nvme(Claimed),
}

/// De NVMe-controller zoals [`claim`] hem achterlaat.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Claimed {
    /// De functie.
    pub(crate) f: Function,
    /// BAR0 op de bus (het registerblok).
    pub(crate) bar0: u64,
    /// De maat van BAR0.
    pub(crate) size: u64,
    /// Zijn MSI-X-capability, als hij er een heeft.
    pub(crate) msix: Option<Msix>,
    /// De onderhandelde link.
    pub(crate) link: Option<Link>,
}

/// Zoekt de endpoint achter een getrainde link en neemt hem als het een
/// NVMe-controller is: stil (geen INTx, MSI-X uit, zoals `probe_nvme` van
/// de UEFI-boards), elke memory-BAR gemeten en toegewezen uit `win` (er is
/// geen firmware die dat deed), en dan memory-decode en bus-mastering aan.
/// Iets anders blijft dicht.
pub(crate) fn claim<C: Config>(
    c: &C,
    mut win: MmioWindow,
    now: fn() -> u64,
) -> pcie::Result<Behind> {
    let mut found = None;
    let _ = dev::poll_until(now, EP_READY_NS, || {
        found = pcie::probe(c, EP);
        found.is_some()
    });
    let Some(f) = found else {
        return Ok(Behind::Silent);
    };
    if f.is_bridge() || f.class != CLASS_NVME {
        return Ok(Behind::Other(f));
    }
    f.set_command(c, CMD_INTX_DISABLE);
    let msix = f.msix(c);
    if let Some(m) = &msix {
        f.msix_enable(c, m, false);
    }
    let bars = f.assign_bars(c, &mut win)?;
    let Some((bar0, size)) = bars.first().and_then(Bar::mem) else {
        return Err(pcie::Error::BadBar { bdf: f.bdf, idx: 0 });
    };
    f.enable(c);
    Ok(Behind::Nvme(Claimed {
        f,
        bar0,
        size,
        msix,
        link: f.link(c),
    }))
}

// De registers van de MIP (Linux `irq-bcm2712-mip.c`).
const MIP_CFGL_HOST: u64 = 0x20;
const MIP_CFGH_HOST: u64 = 0x30;
const MIP_MASKL_HOST: u64 = 0x40;
const MIP_MASKH_HOST: u64 = 0x50;
const MIP_MASKL_VPU: u64 = 0x60;
const MIP_MASKH_VPU: u64 = 0x70;
const MIP_STATUSL_HOST: u64 = 0x80;

/// Zet vector 0 van de schijf op de MIP: de MIP open naar de host en op
/// flank (Linux `mip_init_domains`: MASK_HOST 0, MASK_VPU alles, CFG_HOST
/// alles), entry 0 van de MSI-X-tabel naar het MSI-adres met de data van
/// MIP-vector 0, en dan MSI-X aan. De andere vectoren houden hun masker
/// van de reset. Geeft het aantal vectoren van de functie.
///
/// # Safety
///
/// `k` komt van [`claim`] over `c`; de BAR met zijn MSI-X-tabel is voor de
/// CPU gemapt op busadres plus `mem_off`, en `mip` is het gemapte MIP-blok
/// van deze poort.
pub(crate) unsafe fn wire_msix<C: Config>(
    c: &C,
    k: &Claimed,
    mem_off: u64,
    mip: Pa,
) -> Result<u16, &'static str> {
    let m = k.msix.ok_or("no MSI-X capability")?;
    let table = k.f.msix_table_addr(c, &m).ok_or("MSI-X BAR not assigned")?;
    for (o, v) in [
        (MIP_MASKL_HOST, 0),
        (MIP_MASKH_HOST, 0),
        (MIP_MASKL_VPU, u32::MAX),
        (MIP_MASKH_VPU, u32::MAX),
        (MIP_CFGL_HOST, u32::MAX),
        (MIP_CFGH_HOST, u32::MAX),
    ] {
        dev::write32(mip.add(o), v);
    }
    dev::mb();
    // SAFETY: de voorwaarde van deze functie: de tabel van `m.size`
    // vectoren ligt in een toegewezen BAR met memory-decode aan.
    let t = unsafe { MsixTable::new(Pa(table.wrapping_add(mem_off)), m.size) };
    if !t.set(0, MIP_MSI_ADDR, MIP1_MSI_OFFSET) {
        return Err("MSI-X table has no vector 0");
    }
    dev::mb();
    k.f.msix_enable(c, &m, true);
    Ok(m.size)
}

/// Wat de lijn zegt als de zelftest niets hoorde: de functie (control,
/// command, entry 0, zijn pending-woord) en de MIP (wat er bij de host
/// staat, masker en soort). Eén regel, zodat de eerste boot op ijzer zegt
/// waar het stokt: staat het pending-bit van vector 0, dan stuurde de
/// functie niets (masker of adres); is de MIP-status niet nul, dan kwam
/// de schrijf aan en ligt het aan de SPI.
struct Diag {
    control: u16,
    command: u16,
    entry: Option<[u32; 4]>,
    pending: Option<u32>,
    mip: [u32; 3],
}

impl fmt::Display for Diag {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "MSI-X control {:#x}, command {:#x}",
            self.control, self.command
        )?;
        match self.entry {
            Some([lo, hi, data, ctl]) => write!(
                f,
                ", entry 0 addr {hi:#x}_{lo:08x} data {data} control {ctl:#x}"
            )?,
            None => f.write_str(", entry 0 unreadable")?,
        }
        match self.pending {
            Some(p) => write!(f, ", PBA {p:#x}")?,
            None => f.write_str(", PBA unreadable")?,
        }
        let [status, mask, cfg] = self.mip;
        write!(
            f,
            ", MIP1 host status {status:#x} mask {mask:#x} edge {cfg:#x}"
        )
    }
}

/// Leest [`Diag`].
///
/// # Safety
///
/// Als [`wire_msix`].
unsafe fn diag<C: Config>(c: &C, k: &Claimed, m: &Msix, mem_off: u64, mip: Pa) -> Diag {
    let at = |bus: u64| Pa(bus.wrapping_add(mem_off));
    Diag {
        control: k.f.msix_control(c, m),
        command: k.f.command(c),
        entry: k.f.msix_table_addr(c, m).and_then(|t| {
            // SAFETY: de voorwaarde van deze functie.
            unsafe { MsixTable::new(at(t), m.size) }.get(0)
        }),
        pending: k.f.msix_pba_addr(c, m).map(|p| dev::read32(at(p))),
        mip: [MIP_STATUSL_HOST, MIP_MASKL_HOST, MIP_CFGL_HOST].map(|o| dev::read32(mip.add(o))),
    }
}

/// De bel van de NVMe-lijn: de dispatch luidt hem, de wachter van de
/// opslag (`blkdev::Queue`) slaapt erop.
static NVME_BELL: Signal = Signal::new();

/// De schijf van de Pi 5 (`Soc::probe_disk`): de NVMe op pcie1, als de
/// poort in de DTB aan staat en er een hangt. `Ok(None)` = geen schijf
/// (poort uit, geen link, of iets anders dan een NVMe); een schijf die er
/// is maar niet opkomt is [`Error::Disk`], een schijf zonder lijn
/// [`Error::Irq`] (docs/besluiten.md O3).
pub(crate) fn probe(ctx: &DiskCtx) -> Result<Option<Nvme<Pci>>, Error> {
    match board_raspi::device_enabled_at(PCIE_COMPAT, PCIE1.0) {
        Some(true) => {}
        Some(false) => {
            cpu::println!(
                "disk: pcie1 is disabled in the DTB (no dtparam=pciex1 in config.txt), port not touched HOPOS_NVME_OFF"
            );
            return Ok(None);
        }
        None => {
            cpu::println!(
                "disk: no pcie1 node in the DTB ({PCIE_COMPAT} at {:#x}), port not touched HOPOS_NVME_OFF",
                PCIE1.0
            );
            return Ok(None);
        }
    }
    // De RP1-link van een vorige kern eerst stil, zoals `probe_nic` het
    // straks zou doen: RESCAL (hieronder, vóór de eerste bridge) liep tot nu
    // toe altijd met pcie2 al stil, en dat blijft zo. Koud doet dit niets.
    crate::rp1_quiesce(ctx.now);
    let port = Port::PI5;
    // SAFETY: PCIE1 en de SW_INIT-bank zijn BCM2712-blokken in de
    // Device-gigabyte 64 van de vaste tabel.
    let rc = unsafe { port.root(ctx.now) };
    if quiesce(&rc) {
        cpu::println!(
            "disk: the pcie1 link was up from the previous owner (a flip, or the bootloader booting from NVMe): bus mastering off and PERST# held before the bring-up HOPOS_PCIE1_QUIESCE"
        );
    }
    let t0 = (ctx.now)();
    let ms = || (ctx.now)().saturating_sub(t0) / 1_000_000;
    // SAFETY: het RESCAL-blok ligt in dezelfde Device-gigabyte, en is 0
    // als het in dit kernleven al gekalibreerd is.
    let up = unsafe { rc.bring_up_closed(crate::rescal_base(), 0, &[]) };
    crate::rescal_seen(&up);
    match up {
        Ok(()) => {}
        Err(e @ driver_brcmpcie::Error::NoLink { .. }) => {
            rc.park();
            cpu::println!(
                "disk: pcie1: {e} after {} ms: nothing on the PCIe connector, port parked, no NVMe HOPOS_NVME_NONE",
                ms()
            );
            return Ok(None);
        }
        Err(e) => {
            cpu::println!("disk: pcie1: {e}, no NVMe on this boot HOPOS_NVME_NONE");
            return Ok(None);
        }
    }
    let trained = ms();
    let k = match claim(&rc, MmioWindow::new(MEM_PCIE, MEM_SIZE), ctx.now) {
        Ok(Behind::Nvme(k)) => k,
        Ok(Behind::Silent) => {
            rc.park();
            cpu::println!(
                "disk: pcie1 link up after {trained} ms (status {:#x}) but nothing answers at {EP} within {} ms, port parked, no NVMe HOPOS_NVME_NONE",
                rc.status(),
                EP_READY_NS / 1_000_000
            );
            return Ok(None);
        }
        Ok(Behind::Other(f)) => {
            rc.park();
            cpu::println!(
                "disk: pcie1 link up after {trained} ms, but {f} is not an NVMe controller: left closed, port parked HOPOS_NVME_NONE"
            );
            return Ok(None);
        }
        Err(e) => {
            cpu::println!("disk: pcie1: {e} HOPOS_NVME_FAIL");
            return Err(Error::Disk("pcie1: the NVMe BARs could not be assigned"));
        }
    };
    let (speed, width) = k.link.map_or((0, 0), |l| (l.speed, l.width));
    cpu::println!(
        "disk: pcie1 link up after {trained} ms (status {:#x}, gen {speed} x{width}), {} BAR0 at {:#x} (bus {:#x}, {} KB)",
        rc.status(),
        k.f,
        port.cpu(k.bar0).0,
        k.bar0,
        k.size >> 10
    );
    if k.size < driver_nvme::pci::MMIO_LEN {
        cpu::println!("disk: NVMe BAR0 is too small for the registers HOPOS_NVME_FAIL");
        return Err(Error::Disk("pcie1: NVMe BAR0 unusable"));
    }
    // SAFETY: BAR0 is zojuist toegewezen in het outbound-window, dat de
    // vaste tabel als Device mapt (gigabyte 110), met memory-decode en
    // bus-mastering aan. Het schijf-stuk van de DMA-regio is van deze
    // driver alleen: de tabellen Normal-NC, het datablok Normal-WB
    // (`arch`), en de controller ziet het op fysiek + BUS_OFF door het
    // inbound-window van de RC.
    let mut disk = unsafe {
        Nvme::<Pci>::new_behind(
            port.cpu(k.bar0),
            Pa(ctx.dma.base),
            ctx.dma.size,
            BUS_OFF,
            ctx.now,
        )
    }
    .map_err(|e| {
        cpu::println!("disk: {e} HOPOS_NVME_FAIL");
        Error::Disk("nvme init failed")
    })?;
    let (major, minor) = disk.version();
    cpu::println!(
        "disk: nvme {} at {} bar0 {:#x}, NVMe {major}.{minor}, {} blocks of {} bytes, max transfer {} HOPOS_NVME_UP",
        disk.model(),
        k.f.bdf,
        port.cpu(k.bar0).0,
        disk.blocks(),
        disk.block_size(),
        disk.max_transfer()
    );
    let (us, vectors) = wire_line(&port, &rc, &k, &mut disk).map_err(|why| {
        cpu::println!(
            "disk: nvme at {} has no line: {why} HOPOS_NVME_IRQ",
            k.f.bdf
        );
        Error::Irq("the NVMe line did not come up")
    })?;
    let (line, _) = mip1_line(0);
    cpu::println!(
        "disk: nvme at {} MSI-X via MIP1, INTID {} (SPI {}, MSI data {MIP1_MSI_OFFSET}), vector 0 of {vectors}, first interrupt after {us} us HOPOS_NVME_IRQ",
        k.f.bdf,
        line.0,
        line.0 - 32
    );
    Ok(Some(disk))
}

/// Zet de schijf op zijn lijn en bewijst hem: de GIC-lijn als flank, MSI-X
/// vector 0 via MIP1 ([`wire_msix`]), en dan de zelftest van de
/// UEFI-boards: één admin-opdracht, en de dispatch moet zijn interrupt
/// binnen [`IRQ_TEST_NS`] zien. Pas dan krijgt de driver de bel. Geeft de
/// microseconden tot de eerste interrupt en het aantal vectoren.
fn wire_line(
    port: &Port,
    rc: &Rc,
    k: &Claimed,
    disk: &mut Nvme<Pci>,
) -> Result<(u64, u16), &'static str> {
    let m = k.msix.ok_or("no MSI-X capability")?;
    let (line, trigger) = mip1_line(0);
    cpu::irq::enable_as(line, trigger, None, Some(&NVME_BELL)).map_err(|_| "gic: line refused")?;
    board_raspi::set_disk_line(line);
    // SAFETY: `k` komt van `claim` over deze RC; zijn BAR's liggen in het
    // outbound-window (Device-gigabyte 110) en MIP1 in gigabyte 64.
    let vectors = unsafe { wire_msix(rc, k, port.mem_off, port.mip) }?;
    let _ = NVME_BELL.take();
    disk.fire_irq()
        .map_err(|_| "the self-test command failed")?;
    if let Some(us) = board_raspi::bell_within::<Bcm2712>(&NVME_BELL, IRQ_TEST_NS) {
        disk.set_irq(&NVME_BELL);
        return Ok((us, vectors));
    }
    cpu::println!(
        "disk: nvme MSI-X diag: {} HOPOS_NVME_IRQ_DIAG",
        // SAFETY: als `wire_msix` hierboven.
        unsafe { diag(rc, k, &m, port.mem_off, port.mip) }
    );
    k.f.msix_enable(rc, &m, false);
    Err("the self-test interrupt did not arrive within 50 ms")
}

#[cfg(test)]
mod tests;
