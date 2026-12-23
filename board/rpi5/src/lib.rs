//! Raspberry Pi 5 (BCM2712, 4x Cortex-A76): het BCM2712-eigene. De rest
//! (boot, kaart, plan, mailbox, GIC-bedrading) is `board_raspi`.
//!
//! En de Compute Module 5: dezelfde SoC en dezelfde RP1, dus dezelfde code
//! als [`Bcm2712<true>`](Bcm2712). Wat de module anders heeft, staat op
//! drie plekken: de naam ("cm5"), het MDIO-adres van de ethernet-PHY (0 in
//! plaats van 1), en de voeding van de M.2 achter pcie1, die aan RP1-GPIO28
//! hangt (nvme.rs). De feature `cm5` kiest alleen welke van de twee
//! [`Machine`] is; de host-tests toetsen ze allebei.
//!
//! Boot zonder UEFI: de EEPROM-bootloader laadt `hop-agent5.img` rauw op
//! 0x80000 (hij negeert `kernel_address`, en eist `os_check=0`) en levert
//! ons op EL2 af; PSCI komt van de armstub (TF-A BL31) op EL3 via SMC.
//!
//! Netwerk: de hele keten is van ons, de firmware doet er niets van
//! (gemeten 10-07): RESCAL, de pcie2-RC met de 54 MHz-PLL, link-training
//! (gen 2), de RP1 (1de4:0001), zijn BAR's (BAR1 op PCIe 0: de
//! DMA-loopback-eis), de PHY-reset via RP1-GPIO32, autonegotiatie, de GEM,
//! en de interrupt: RP1-MSI-X naar de MIP naar GIC-SPI 128+n.
//!
//! Opslag: de NVMe op de externe PCIe x1 (pcie1), op dezelfde manier
//! helemaal van ons (nvme.rs); alleen als de DTB de poort aan zet.
//!
//! LET OP de C1-stepping: de BCM2712 C1 heeft een interconnect-deadlock
//! onder PCIe-inbound-DMA (OLD/docs/v1/archief/bcm2712-c1-erratum.md): een
//! stille totale freeze bij aanhoudend RX-verkeer plus fabric-breed werk
//! (image-kopie, cache-onderhoud, TLBI, core-start). D0 heeft de fix. De
//! registerkeuzes die de kans verkleinen staan in `driver-brcmpcie` en
//! `driver-gem` (MAX_BURST 128 B, VDM-QoS, AMP 8/8, PAE).

#![cfg_attr(not(test), no_std)]
#![cfg_attr(
    test,
    allow(
        clippy::unwrap_used,
        clippy::expect_used,
        clippy::panic,
        clippy::indexing_slicing
    )
)]

use board::Error;
use board_raspi::DiskCtx;
use board_raspi::driver_gicv2::Gic;
use board_raspi::map::{self, L2, Tables};
use board_raspi::{NicCtx, Raspi, Soc};
use core::sync::atomic::{AtomicBool, Ordering::Relaxed};
use cpu::irq::{Line, Trigger};
use dev::Pa;
use driver_brcmpcie::{EpBar, InWin, OutWin, Rc};
use driver_gem::Gem;
use driver_nvme::{Nvme, pci::Pci};
use driver_pcie::{self as pcie, Bdf, Config as _};
use driver_pl011::Pl011;

// De NVMe op pcie1 (nvme.rs): de schijf onder hopfs.
pub mod nvme;
// De twee xHCI's in de RP1 (usb.rs): hun hosts alleen met de bouwsteen
// `usb`, hun halt bij de overname altijd.
mod usb;

/// De debug-UART (PL011, de 3-pins JST-SH-connector; Linux ttyAMA10). De
/// firmware zet hem op 115200 zodra hij zelf logt (`uart_2ndstage=1`).
pub const UART10: Pa = Pa(0x10_7D00_1000);
/// De GIC-400: distributor op +0x1000, CPU-interface op +0x2000.
pub const GIC: Pa = Pa(0x10_7FFF_8000);
/// De VideoCore-mailbox (DT mailbox@7c013880).
pub const VCMAIL: Pa = Pa(0x10_7C01_3880);
/// De RNG200 (DT rng@7d208000; de soc-ranges leggen 0 op 0x10_0000_0000).
/// Go: `RNG200Base`.
pub const RNG200: Pa = Pa(0x10_7D20_8000);
/// Het PM-blok met de watchdog (DT watchdog@7d200000, `brcm,bcm2712-pm`).
/// Go: de `WatchdogBase` uit `raspi.SetupPlan`.
pub const PM: Pa = Pa(0x10_7D20_0000);
/// De PCIe-root-complex van de RP1-link (pcie2).
pub const PCIE2: Pa = Pa(0x10_0012_0000);
/// Het gedeelde RESCAL-blok van de PCIe-controllers.
pub const PCIE_RESCAL: u64 = 0x10_0011_9500;
/// De brcm,brcmstb-reset SW_INIT-bank.
pub const PCIE_SW_INIT: Pa = Pa(0x10_0150_4318);
/// Het bridge-reset-id van pcie2 (42/43/44 = pcie0/1/2).
pub const PCIE2_SW_INIT_ID: u32 = 44;
/// De MIP: een MSI-write naar [`MIP_MSI_ADDR`] wordt GIC-SPI 128 + data.
pub const MIP: Pa = Pa(0x10_0013_0000);
/// Het PCIe-adres dat een endpoint in zijn MSI-X-entry zet.
pub const MIP_MSI_ADDR: u64 = 0xff_ffff_f000;
/// De eerste SPI van de MIP.
pub const MIP_FIRST_SPI: u32 = 128;
/// Het ARM-zicht op de RP1: het peripheral-venster (RP1-adres - 0x4000_0000).
pub const RP1: u64 = 0x1f_0000_0000;
/// De GEM in de RP1.
pub const RP1_ETH: Pa = Pa(RP1 + 0x10_0000);
/// RP1-IRQ van de ethernet (dt-bindings/mfd/rp1.h).
pub const RP1_INT_ETH: u32 = 6;
/// De DMA-vertaling van de RP1: busadres = fysiek + dit (het
/// inbound-window van de RC legt PCIe 0x10_0000_0000 op DRAM 0).
pub const RP1_BUS_OFF: u64 = 0x10_0000_0000;
/// De compatible van de RP1-ethernet in de DTB.
pub const GEM_COMPAT: &str = "cdns,macb";

// SAFETY: de debug-PL011 van de BCM2712, in de Device-gigabyte 65 van de
// vaste tabel.
static UART: Pl011 = unsafe { Pl011::new(UART10) };

// SAFETY: de GIC-400 van de BCM2712, in dezelfde Device-gigabyte.
static GIC400: Gic = unsafe { Gic::new(GIC.add(0x1000), GIC.add(0x2000)) };

/// De BCM2712 als SoC: op de Pi 5 (`CM5` = false) of op een Compute
/// Module 5.
pub struct Bcm2712<const CM5: bool = false>;

/// De Pi 5 als board.
pub type Rpi5 = Raspi<Bcm2712>;

/// De Compute Module 5 als board.
pub type Cm5 = Raspi<Bcm2712<true>>;

/// Dit board onder de naam die de kern-binary kiest (`vboard::Machine`).
#[cfg(not(feature = "cm5"))]
pub type Machine = Rpi5;

/// Dit board onder de naam die de kern-binary kiest (`vboard::Machine`):
/// met de feature `cm5` de Compute Module 5.
#[cfg(feature = "cm5")]
pub type Machine = Cm5;

/// Het MDIO-adres van de ethernet-PHY (BCM54213PE) volgens de device tree:
/// `ethernet-phy@1` op de Pi 5, `ethernet-phy@0` op de CM5.
#[must_use]
pub const fn phy_addr(cm5: bool) -> u8 {
    if cm5 { 0 } else { 1 }
}

/// Kiest de PHY: die op het adres van de device tree als daar een PHY
/// antwoordt, anders de eerste die de scan vindt. Geeft ook of het het
/// verwachte adres was. Waarom niet alleen de scan: een PHY kan óók op
/// adres 0 (broadcast) antwoorden, en schrijven naar het broadcast-adres is
/// niet hetzelfde als schrijven naar de PHY (`driver_mdio::scan`).
fn pick_phy<M: driver_mdio::Mdio + ?Sized>(
    m: &mut M,
    want: u8,
) -> Option<(driver_mdio::Phy, bool)> {
    let at = |m: &mut M, addr: u8| {
        let id1 = m.read(addr, driver_mdio::reg::ID1).ok()?;
        let id2 = m.read(addr, driver_mdio::reg::ID2).ok()?;
        (id1 != 0 && id1 != 0xFFFF).then_some(driver_mdio::Phy { addr, id1, id2 })
    };
    match at(m, want) {
        Some(p) => Some((p, true)),
        None => driver_mdio::scan(m).map(|p| (p, false)),
    }
}

impl<const CM5: bool> Soc for Bcm2712<CM5> {
    type Nic = Gem;
    /// De NVMe op pcie1: het hele device, of de hopfs-partitie van een
    /// schijf waar de machine van boot (nvme.rs).
    type Disk = Nvme<Pci>;
    const NAME: &'static str = if CM5 { "cm5" } else { "rpi5" };
    const SOC: &'static str = "BCM2712";
    const MAC_FALLBACK: u8 = 0x05;
    const VCMAIL: Pa = VCMAIL;
    const RNG200: Pa = RNG200;
    const PM: Pa = PM;

    fn uart() -> &'static Pl011 {
        &UART
    }

    fn gic() -> &'static Gic {
        &GIC400
    }

    fn mpidr(core: usize) -> u64 {
        slots::mpidr(core)
    }

    fn core_of(mpidr: u64) -> usize {
        slots::core_of(mpidr)
    }

    #[cfg(feature = "usb")]
    fn usb_hosts(ctx: &board_raspi::usb::UsbCtx) -> board::UsbHosts {
        usb::hosts(ctx)
    }

    fn tables() -> Option<Tables> {
        let (l1, gb0) = arch::tables()?;
        Some(Tables {
            l1,
            l2: [
                Some(L2 {
                    gb: 0,
                    table: gb0,
                    fixed: abi::Region::new(0, map::FIXED_END),
                }),
                None,
            ],
        })
    }

    fn probe_disk(ctx: &DiskCtx) -> Result<Option<Nvme<Pci>>, Error> {
        nvme::probe(ctx, CM5)
    }

    fn probe_nic(ctx: &NicCtx) -> Result<Option<Gem>, Error> {
        if board_raspi::device_enabled(GEM_COMPAT) == Some(false) {
            cpu::println!("net: {GEM_COMPAT} disabled in the DTB, no NIC");
            return Ok(None);
        }
        // De link, als de schijf-probe hem niet al trainde (nvme.rs: met
        // pcie1 aan komt de RP1 daar eerst op, in dezelfde volgorde).
        let rc = rp1_up(ctx.now)?;
        // De ethernet-PHY (BCM54213PE) hangt in reset aan RP1-GPIO32
        // (actief laag, DT phy-reset-gpios; gemeten: zonder dit géén PHY op
        // MDIO).
        rp1_gpio_out(32, false);
        dev::delay(ctx.now, 10_000_000);
        rp1_gpio_out(32, true);
        dev::delay(ctx.now, 50_000_000);

        // SAFETY: RP1_ETH ligt achter de net getrainde link in het
        // outbound-window (Device-gigabyte 124); de NIC-regio is van deze
        // driver alleen, Normal-NC met zijn bufferstuk Normal-WB (`arch`),
        // en de RP1 bereikt hem via het inbound-window op fysiek +
        // RP1_BUS_OFF.
        let mut nic = unsafe {
            Gem::new(
                RP1_ETH,
                RP1_BUS_OFF,
                Pa(ctx.dma.base),
                ctx.dma.size,
                ctx.mac,
            )
        };
        nic.mdio_enable();
        let (phy, expected) =
            pick_phy(&mut nic, phy_addr(CM5)).ok_or(Error::Nic("rp1: no PHY on MDIO"))?;
        cpu::println!(
            "net: rp1 up, PHY at {} ({:#06x}:{:#06x}), autonegotiating",
            phy.addr,
            phy.id1,
            phy.id2
        );
        if !expected {
            cpu::println!(
                "net: no PHY at MDIO address {} (the {} device tree), the scan found this one HOPOS_PHY_ADDR",
                phy_addr(CM5),
                Self::NAME
            );
        }
        // De autonegotiatie start hier, maar de probe wacht er niet op: de
        // link-wacht is van de taak (`netdev::Device::link`, hopos
        // `net::start`), en de GEM zet zijn MAC pas dan op de snelheid.
        nic.start_link(phy.addr)
            .map_err(|_| Error::Nic("rp1: MDIO stuck starting autoneg"))?;
        nic.init()
            .map_err(|_| Error::Nic("gem: DMA region too small"))?;
        let id = wire_irq(&rc, &mut nic).map_err(|why| {
            cpu::println!("net: gem up, link pending (autoneg), but no line: {why}");
            Error::Irq("rp1: the GEM line did not come up")
        })?;
        cpu::println!(
            "net: gem up, link pending (autoneg), RX and TX done on INTID {id} (RP1 MSI-X via the MIP)"
        );
        link_l1(&rc, "net: pcie2").map_err(Error::Nic)?;
        Ok(Some(nic))
    }
}

/// ASPM L1 op een link waarvan de driver al werkt (`Rc::l1`), met één regel.
/// Een link die er niet uit terugkomt, is het ijzer dat faalt.
pub(crate) fn link_l1(rc: &Rc, who: &str) -> Result<(), &'static str> {
    match rc.l1() {
        None => cpu::println!("{who}: no PCIe capability, ASPM untouched HOPOS_PCIE_POWER"),
        Some(l) => {
            cpu::println!("{who}: {l} HOPOS_PCIE_POWER");
            if !l.alive {
                return Err("the PCIe link did not come back from ASPM L1");
            }
        }
    }
    Ok(())
}

/// Is het gedeelde RESCAL-blok in dit kernleven al gekalibreerd? Eén keer,
/// vóór de eerste bridge (`driver_brcmpcie::rescal`; Linux deelt de reset
/// tussen de controllers en vuurt hem ook één keer): wie het eerst een RC
/// opzet doet het, pcie1 voor de schijf als de DTB hem aan zet, anders
/// pcie2 voor de RP1 zoals altijd.
static RESCAL_DONE: AtomicBool = AtomicBool::new(false);

/// Het RESCAL-blok voor de volgende bring-up: 0 als het al gedaan is.
pub(crate) fn rescal_base() -> u64 {
    if RESCAL_DONE.load(Relaxed) {
        0
    } else {
        PCIE_RESCAL
    }
}

/// Noteert de uitkomst van een bring-up die met [`rescal_base`] begon:
/// alles behalve "RESCAL bevestigde niet" is een gekalibreerd blok.
pub(crate) fn rescal_seen(up: &Result<(), driver_brcmpcie::Error>) {
    if !matches!(up, Err(driver_brcmpcie::Error::Rescal)) {
        RESCAL_DONE.store(true, Relaxed);
    }
}

/// De RP1-link van deze kern: de vorige eigenaar stil ([`rp1_quiesce`]) en
/// dan de bring-up ([`rp1_link`]), één keer. Wie hem als tweede vraagt (de
/// NIC na de schijf), krijgt een handvat op de link die er al staat. Een
/// bring-up die faalde, probeert de volgende vrager opnieuw.
pub(crate) fn rp1_up(now: fn() -> u64) -> Result<Rc, Error> {
    if LINK_OURS.load(Relaxed) {
        return Ok(rp1_rc(now));
    }
    rp1_quiesce(now);
    let rc = rp1_link(now)?;
    LINK_OURS.store(true, Relaxed);
    Ok(rc)
}

/// Heeft deze kern de RP1-link zelf getraind? Tot dan is een link die up
/// staat een erfenis van de kern vóór een flip, met zijn DMA-masters nog
/// aan het werk ([`rp1_quiesce`]).
static LINK_OURS: AtomicBool = AtomicBool::new(false);

/// Een RC-handvat zonder windows, om te lezen wat er staat of een
/// endpoint stil te leggen: er wordt niets opgezet.
pub(crate) fn rc_bare(now: fn() -> u64) -> Rc {
    let none = OutWin {
        cpu: 0,
        pcie: 0,
        size: 0,
    };
    // SAFETY: PCIE2 en de SW_INIT-bank zijn BCM2712-blokken in de
    // Device-gigabyte 64 (de vaste tabel); zonder windows zet het handvat
    // niets op.
    unsafe {
        Rc::new(
            driver_brcmpcie::Soc::Bcm2712,
            PCIE2,
            PCIE_SW_INIT,
            PCIE2_SW_INIT_ID,
            0,
            none,
            [None; driver_brcmpcie::MAX_IN],
            now,
        )
    }
}

/// Legt een RP1 stil die de vorige kern liet draaien, vóór [`rp1_link`]
/// de link eronder reset. Een koude boot vindt de link down (de RP1 in
/// PERST#) en doet niets; een warme landing erft hem up, met een GEM die
/// nog ontvangt en (gui) xHCI's die nog lopen. Wie daaronder de bridge
/// reset, kan hun AXI-transacties naar de host halverwege laten staan, en
/// de GEM heeft geen eigen reset die dat opruimt. Dat is de verklaring
/// voor 03-10 (P1g, warm: de ring van de nieuwe kern bleef onaangeroerd,
/// `irq(nic=1)`, geen lease); op ijzer nog niet bewezen. De volgorde is
/// die van Linux' kexec-weg: eerst de drivers (`macb_shutdown`,
/// de xHCI-halt), dan de bus-master-bit, dan PERST# (`brcm_pcie_turn_off`).
/// De O6N kent dit niet: daar blijft de link van de firmware staan en
/// stopt de CmdReset van de RTL zijn eigen DMA.
fn rp1_quiesce(now: fn() -> u64) {
    if LINK_OURS.load(Relaxed) {
        return;
    }
    let rc = rc_bare(now);
    let (phy, dl) = rc.link_status();
    if !(phy && dl) {
        return;
    }
    let id = rc.cfg_read32(1, 0, 0, 0);
    if id != RP1_ID {
        cpu::println!(
            "net: the RP1 link was up but the endpoint reads {id:#x}, nothing quiesced HOPOS_RP1_QUIESCE"
        );
        return;
    }
    // SAFETY: RP1_ETH is het GEM-blok achter de link die DL actief meldt;
    // de vorige kern opende de BAR's, en niemand anders raakt de GEM nu.
    unsafe { driver_gem::stop(RP1_ETH) };
    let halted = usb::halt_inherited(now);
    rc.turn_off();
    cpu::println!(
        "net: the RP1 link was up from the previous kernel: gem stopped, {halted} of 2 xHCIs halted, bus mastering off and PERST# held before the bring-up HOPOS_RP1_QUIESCE"
    );
}

/// De RP1 in zijn configruimte: device 0x0001, vendor 0x1de4.
const RP1_ID: u32 = 0x0001_1de4;

/// De link naar de RP1, boardvast bewezen met probe6 (10-07, runs 2/4/5):
/// RESCAL, de pcie2-RC (54 MHz-PLL!), link-training (gen 2), de RP1
/// (1de4:0001) en zijn BAR's. BAR1 MOET op PCIe 0: RP1's eigen DMA bereikt
/// zijn peripherals via de loopback door het eerste inbound-window.
fn rp1_link(now: fn() -> u64) -> Result<Rc, Error> {
    let rc = rp1_rc(now);
    // BAR-groottes gemeten met probe6: 16 KB / 4 MB / 64 KB.
    let bars = [
        EpBar {
            off: 0x10,
            val: 0x100_0000,
        },
        EpBar { off: 0x14, val: 0 },
        EpBar {
            off: 0x18,
            val: 0x101_0000,
        },
    ];
    // SAFETY: PCIE_RESCAL is het gedeelde RESCAL-blok (Device-gigabyte 64);
    // 0 als het in dit kernleven al gekalibreerd is.
    let up = unsafe { rc.bring_up(rescal_base(), RP1_ID, &bars) };
    rescal_seen(&up);
    up.map_err(|e| {
        cpu::println!("net: {e}");
        Error::Nic("rp1: PCIe bring-up failed")
    })?;
    cpu::println!(
        "net: pcie2 link up (status {:#x}), RP1 1de4:0001",
        rc.status()
    );
    Ok(rc)
}

/// Het RC-handvat van de RP1-link met zijn adresplan; zet zelf niets op.
fn rp1_rc(now: fn() -> u64) -> Rc {
    let inb = [
        // RP1-loopback (BAR1).
        Some(InWin {
            pcie: 0,
            cpu: RP1,
            size: 0x40_0000,
        }),
        // Al het DRAM.
        Some(InWin {
            pcie: RP1_BUS_OFF,
            cpu: 0,
            size: 0x10_0000_0000,
        }),
        // De MIP: het MSI-X-doel van de RP1 (bcm2712.dtsi dma-ranges). Zonder
        // dit window slaat een MSI-write op een ongemapt PCIe-adres,
        // kansgedreven fabric-gif midden in de RX-stroom (13-07).
        Some(InWin {
            pcie: MIP_MSI_ADDR,
            cpu: MIP.0,
            size: 0x1000,
        }),
        None,
    ];
    let out = OutWin {
        cpu: RP1,
        pcie: 0,
        size: 0x1000_0000,
    };
    // SAFETY: PCIE2 en de SW_INIT-bank zijn BCM2712-blokken in de
    // Device-gigabyte 64; de windows zijn het adresplan hierboven.
    unsafe {
        Rc::new(
            driver_brcmpcie::Soc::Bcm2712,
            PCIE2,
            PCIE_SW_INIT,
            PCIE2_SW_INIT_ID,
            2,
            out,
            inb,
            now,
        )
    }
    .with_safe_clkreq()
}

/// Zet RP1-GPIO `pin` als software-output (funcsel 5 = sys_rio) op het
/// gegeven niveau: eerst het niveau, dán output-enable, geen glitch. Alleen
/// bij een getrainde link met BAR1 op PCIe 0.
pub(crate) fn rp1_gpio_out(pin: u32, high: bool) {
    rp1_gpio_out_at(RP1, pin, high);
}

/// [`rp1_gpio_out`] op een RP1 waarvan het peripheral-venster op `rp1`
/// begint (een host-test geeft er RAM voor).
fn rp1_gpio_out_at(rp1: u64, pin: u32, high: bool) {
    let (bank, off) = match pin {
        34.. => (2, pin - 34),
        28.. => (1, pin - 28),
        _ => (0, pin),
    };
    let io = Pa(rp1 + 0xd_0000 + bank * 0x4000);
    let rio = Pa(rp1 + 0xe_0000 + bank * 0x4000);
    let pads = Pa(rp1 + 0xf_0000 + bank * 0x4000);
    let o = u64::from(off);
    // Pad: output-disable (bit 7) eraf, de rest laten staan.
    let pad = pads.add(4 + o * 4);
    dev::write32(pad, dev::read32(pad) & !(1 << 7));
    dev::write32(io.add(o * 8 + 4), 5);
    let out = if high {
        rio.add(0x2000)
    } else {
        rio.add(0x3000)
    };
    dev::write32(out, 1 << off);
    dev::write32(rio.add(0x2000 + 4), 1 << off);
    dev::mb();
}

/// De RP1-kant van de MSI (drivers/mfd/rp1.c): per peripheral-IRQ een
/// MSIX_CFG-woord op 0x10_8000 + 8 + 4n, met de SET-alias op +0x800.
const RP1_MSIX_CFG: u64 = RP1 + 0x10_8000 + 0x8 + 0x800;
const RP1_MSIX_ENABLE: u32 = 1 << 0;
const RP1_MSIX_IACK: u32 = 1 << 2;
const RP1_MSIX_IACK_EN: u32 = 1 << 3;

/// De rearm van de board-kant: de RP1 bekijkt de lijn opnieuw (IACK-modus:
/// na één MSI wacht hij hierop voor hij een nog staande lijn opnieuw
/// afvuurt).
fn rp1_iack() {
    dev::write32(Pa(RP1_MSIX_CFG + 4 * u64::from(RP1_INT_ETH)), RP1_MSIX_IACK);
    dev::mb();
}

/// De device-ack van de dispatcher.
fn gem_ack() {
    // SAFETY: RP1_ETH is het GEM-blok; `wire_irq` zet de lijn pas aan
    // nadat de GEM leeft, en die leeft zolang de node draait.
    unsafe { driver_gem::ack_irq(RP1_ETH) };
}

/// De bel van de GEM-lijn: de dispatch luidt hem, de RX-pomp wacht erop.
static GEM_BELL: sync::Signal = sync::Signal::new();

/// De GIC-lijn van MIP-vector `v`, en zijn soort: SPI 128 + v, en een flank.
///
/// Een MSI via de MIP is een puls (Linux, irq-bcm2712-mip.c: de MIP-lijnen
/// gaan als IRQ_TYPE_EDGE_RISING naar de GIC, en de MIP zelf staat met
/// CFG_HOST op flank), en een SPI staat in de GIC-400 na reset op level. De
/// dispatcher zet de soort vóór de enable (`cpu::irq::enable_as`), zodat
/// het board hem niet los kan vergeten.
const fn mip_line(v: u32) -> (Line, Trigger) {
    (Line(32 + MIP_FIRST_SPI + v), Trigger::Edge)
}

/// Bedraadt de GEM-interrupt: RP1-MSI-X-entry naar de MIP naar de GIC.
/// Elke stap die faalt, is een NIC zonder lijn: een fout met de reden
/// (docs/besluiten.md O3).
fn wire_irq(rc: &Rc, nic: &mut Gem) -> Result<u32, &'static str> {
    // 1. De MSI-X-capability van de RP1 (bus 1, dev 0): tabel-BAR en offset.
    let f = pcie::probe(rc, RP1_BDF).ok_or("rp1: nothing on bus 1")?;
    let m = f.msix(rc).ok_or("rp1: no MSI-X capability")?;
    if u32::from(m.size) <= RP1_INT_ETH {
        return Err("rp1: MSI-X table too small");
    }
    let table = f
        .msix_table_addr(rc, &m)
        .ok_or("rp1: MSI-X BAR not assigned")?;
    let entry = Pa(RP1 + table + 16 * u64::from(RP1_INT_ETH));
    dev::write32(entry, MIP_MSI_ADDR as u32);
    dev::write32(entry.add(4), (MIP_MSI_ADDR >> 32) as u32);
    dev::write32(entry.add(8), RP1_INT_ETH);
    dev::write32(entry.add(12), 0);
    dev::mb();
    // Function mask eraf, MSI-X aan: één dword over de kop, zoals op ijzer
    // bewezen (`Function::msix_enable` schrijft een halfwoord en zet INTx
    // uit, Linux' weg, maar die is hier nog niet gezien).
    let hdr = rc.read32(RP1_BDF, m.cap);
    rc.write32(RP1_BDF, m.cap, (hdr & !(1 << 30)) | (1 << 31));

    // 2. De MIP open naar de host (mip_probe: MASK_HOST 0, MASK_VPU ~0,
    //    CFG_HOST ~0), de lijn als flank (de MIP levert een MSI als edge).
    for (o, v) in [
        (0x40, 0),
        (0x50, 0),
        (0x60, u32::MAX),
        (0x70, u32::MAX),
        (0x20, u32::MAX),
        (0x30, u32::MAX),
    ] {
        dev::write32(MIP.add(o), v);
    }
    dev::mb();
    let (line, trigger) = mip_line(RP1_INT_ETH);
    let id = line.0;
    cpu::irq::enable_as(line, trigger, Some(gem_ack), Some(&GEM_BELL))
        .map_err(|_| "gic: line refused")?;

    // 3. De RP1: MSI aan in IACK-modus, en de GEM zelf open.
    dev::write32(
        Pa(RP1_MSIX_CFG + 4 * u64::from(RP1_INT_ETH)),
        RP1_MSIX_ENABLE | RP1_MSIX_IACK_EN,
    );
    dev::mb();
    // Eén IACK om te beginnen: de vorige kern kan midden in een afhandeling
    // gesprongen zijn (de MSI gestuurd, de IACK nooit gegeven), en dan
    // wacht de RP1 eeuwig op een kern die er niet meer is. GEMETEN 30-09
    // (drie flips vanuit de koud gebootte kaart-kern): de GEM ontving
    // (rxstatus 0x2, de ringpointer liep) en hield zijn latch (isr 0x2),
    // maar er kwam geen MSI meer, irq(nic=0). Op een koude boot doet de
    // IACK niets.
    rp1_iack();
    nic.set_irq(&GEM_BELL, rp1_iack);
    Ok(id)
}

/// De RP1 achter de RC.
const RP1_BDF: Bdf = Bdf {
    bus: 1,
    dev: 0,
    func: 0,
};

/// Het slot-plan: dat van `board_raspi`, met de A76-nummering.
pub mod slots {
    pub use board_raspi::slots::*;

    /// Het MPIDR-target van logische core `core`. LET OP: de Cortex-A76
    /// nummert in affiniteit 1 (MT-formaat: aff0 = thread, altijd 0),
    /// anders dan de A72 van de Pi 4 en QEMU's A53.
    #[must_use]
    pub const fn mpidr(core: usize) -> u64 {
        (core as u64) << 8
    }

    /// De logische core bij een MPIDR: aff1.
    #[must_use]
    pub const fn core_of(mpidr: u64) -> usize {
        ((mpidr >> 8) & 0xff) as usize
    }
}

board_raspi::pi_entry!(0x10_7D00_1000u64, board_raspi::map::FIXED_END);

mod arch {
    //! De vaste tabellen van de Pi 5, als data in het image.
    //!
    //! - niveau 1: gigabyte 0 via een eigen niveau-2-tabel; 64 en 65 (de
    //!   SoC-peripherals op 0x10_0000_0000: PCIe, MIP, GIC, UART, mailbox),
    //!   110 (het begin van het 32-bit-venster van pcie1 op
    //!   0x1b_8000_0000: de BAR's van de NVMe) en 124 (het RP1-venster op
    //!   0x1f_0000_0000) als Device-blokken; de rest leeg tot `discover` er
    //!   DRAM bij zet;
    //! - gigabyte 0: als de Pi 4 (`board_raspi::map`), op twee stukken van
    //!   de DMA-regio na die Normal-WB en XN zijn omdat hun driver ze zelf
    //!   veegt: de framebuffers van de GEM (`driver_gem::BUF_OFF`,
    //!   0x1420_0000 tot 0x1460_0000) en het datablok van de NVMe
    //!   (`driver_nvme::DATA_OFF` in het schijf-stuk, 0x14E0_0000 tot
    //!   0x1500_0000). De descriptors, de queues en de rest blijven NC.
    use board_raspi::map::{BLK_DMA, DMA, MB2, NET_DMA};
    use dev::Pa;

    /// De NC-blokken van de DMA-regio vóór het bufferstuk van de GEM.
    pub(super) const NC_LO: u64 = (NET_DMA.base + driver_gem::BUF_OFF - DMA.base) / MB2;
    /// Het bufferstuk van de GEM, Normal-WB.
    pub(super) const BUF_BLOCKS: u64 = driver_gem::BUF_BLOCK / MB2;
    /// De NC-blokken erna: de rest van de NIC-helft, mailbox, USB en de
    /// queues van de NVMe.
    pub(super) const NC_MID: u64 =
        (BLK_DMA.base + driver_nvme::DATA_OFF - DMA.base) / MB2 - NC_LO - BUF_BLOCKS;
    /// Het datablok van de NVMe, Normal-WB.
    pub(super) const DISK_BLOCKS: u64 = driver_nvme::DATA_SIZE / MB2;

    #[cfg(all(target_arch = "aarch64", target_os = "none"))]
    core::arch::global_asm!(
        r#"
    .section .data.pagetables, "aw"
    .balign 4096
    .global __boot_ttbr0
__boot_ttbr0:
    .quad __pi_l2_gb0 + 3
    .fill 63, 8, 0
    .quad {d64}
    .quad {d65}
    .fill 44, 8, 0
    .quad {d110}
    .fill 13, 8, 0
    .quad {d124}
    .fill 387, 8, 0

    .balign 4096
    .global __pi_l2_gb0
__pi_l2_gb0:
    .set blk, 0
    .rept 128
    .quad {nrm} + (blk * 0x200000)
    .set blk, blk + 1
    .endr
    .rept 32
    .quad {dev} + (blk * 0x200000)
    .set blk, blk + 1
    .endr
    .rept {nc_lo}
    .quad {nc} + (blk * 0x200000)
    .set blk, blk + 1
    .endr
    .rept {buf_blocks}
    .quad {wb_xn} + (blk * 0x200000)
    .set blk, blk + 1
    .endr
    .rept {nc_mid}
    .quad {nc} + (blk * 0x200000)
    .set blk, blk + 1
    .endr
    .rept {disk_blocks}
    .quad {wb_xn} + (blk * 0x200000)
    .set blk, blk + 1
    .endr
    .fill 344, 8, 0
"#,
        nrm = const cpu::boot::block(0, cpu::boot::ATTR_NORMAL),
        dev = const cpu::boot::block(0, cpu::boot::ATTR_DEVICE),
        nc = const cpu::boot::block(0, cpu::boot::ATTR_NORMAL_NC),
        wb_xn = const cpu::boot::block(0, cpu::boot::ATTR_NORMAL) | cpu::boot::xn(false),
        nc_lo = const NC_LO,
        buf_blocks = const BUF_BLOCKS,
        nc_mid = const NC_MID,
        disk_blocks = const DISK_BLOCKS,
        d64 = const cpu::boot::block(64 << 30, cpu::boot::ATTR_DEVICE),
        d65 = const cpu::boot::block(65 << 30, cpu::boot::ATTR_DEVICE),
        d110 = const cpu::boot::block(110 << 30, cpu::boot::ATTR_DEVICE),
        d124 = const cpu::boot::block(124 << 30, cpu::boot::ATTR_DEVICE),
    );

    // De tellingen hierboven tegen het plan en de adressen.
    const _: () = {
        use board_raspi::map::{DEVICE_WINDOW, FIXED_END, LOADER};
        assert!(LOADER.base + LOADER.size == 128 * MB2);
        assert!(DEVICE_WINDOW.size == 32 * MB2);
        assert!(DMA.size == 8 * MB2);
        // Het bufferstuk: hele blokken, binnen de NIC-helft, boven de
        // descriptors.
        assert!(driver_gem::BUF_OFF.is_multiple_of(MB2));
        assert!(driver_gem::BUF_BLOCK.is_multiple_of(MB2));
        assert!(driver_gem::BUF_OFF + driver_gem::BUF_BLOCK <= NET_DMA.size);
        assert!(NET_DMA.base >= DMA.base);
        // Het schijf-stuk: precies wat de NVMe-driver vraagt, het datablok
        // als laatste hele blokken van de regio.
        assert!(BLK_DMA.size == driver_nvme::DMA_NEED);
        assert!(driver_nvme::DATA_OFF.is_multiple_of(MB2));
        assert!(
            BLK_DMA.base + driver_nvme::DATA_OFF + driver_nvme::DATA_SIZE == DMA.base + DMA.size
        );
        assert!(NC_LO + BUF_BLOCKS + NC_MID + DISK_BLOCKS == DMA.size / MB2);
        assert!(FIXED_END == 168 * MB2);
        assert!(super::PCIE2.0 >> 30 == 64 && super::MIP.0 >> 30 == 64);
        assert!(super::UART10.0 >> 30 == 65 && super::GIC.0 >> 30 == 65);
        assert!(super::VCMAIL.0 >> 30 == 65);
        assert!(super::RNG200.0 >> 30 == 65 && super::PM.0 >> 30 == 65);
        assert!(super::RP1 >> 30 == 124);
        // pcie1: de RC en MIP1 bij de andere peripherals, zijn venster in
        // een eigen gigabyte die er helemaal in past.
        assert!(super::nvme::PCIE1.0 >> 30 == 64 && super::nvme::MIP1.0 >> 30 == 64);
        assert!(super::nvme::MEM_CPU == 110 << 30 && super::nvme::MEM_SIZE == 1 << 30);
    };

    #[cfg(all(target_arch = "aarch64", target_os = "none"))]
    pub(super) fn tables() -> Option<(Pa, Pa)> {
        unsafe extern "C" {
            static __boot_ttbr0: u8;
            static __pi_l2_gb0: u8;
        }
        let a = |p: *const u8| Pa(p as usize as u64);
        Some((a(&raw const __boot_ttbr0), a(&raw const __pi_l2_gb0)))
    }

    #[cfg(not(all(target_arch = "aarch64", target_os = "none")))]
    pub(super) fn tables() -> Option<(Pa, Pa)> {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use board::Board;

    /// Blok 161 en 162 (0x1420_0000 tot 0x1460_0000) zijn de framebuffers
    /// van de GEM (Normal-WB), 160 de descriptors en 163 tot 167 de rest
    /// van de DMA-regio (NC).
    #[test]
    fn the_gem_buffers_are_blocks_161_and_162() {
        assert_eq!(
            (
                arch::NC_LO,
                arch::BUF_BLOCKS,
                arch::NC_MID,
                arch::DISK_BLOCKS
            ),
            (1, 2, 4, 1)
        );
        // Blok 166 draagt de queues van de NVMe (NC), 167 zijn datablok.
        assert_eq!(
            (board_raspi::map::BLK_DMA.base + driver_nvme::DATA_OFF) / board_raspi::map::MB2,
            128 + 32 + arch::NC_LO + arch::BUF_BLOCKS + arch::NC_MID
        );
        assert_eq!(
            (board_raspi::map::NET_DMA.base + driver_gem::BUF_OFF) / board_raspi::map::MB2,
            128 + 32 + arch::NC_LO
        );
    }

    #[test]
    fn a76_numbers_cores_in_aff1() {
        assert_eq!(slots::mpidr(2), 0x200);
        assert_eq!(slots::core_of(0x8100_0300), 3);
        assert_eq!(<Bcm2712 as Soc>::core_of(<Bcm2712 as Soc>::mpidr(1)), 1);
    }

    #[test]
    fn the_board_has_a_name_and_the_nic_line_is_mip_vector_6() {
        assert_eq!(<Rpi5 as Board>::NAME, "rpi5");
        assert!(<Bcm2712>::tables().is_none());
        assert_eq!(32 + MIP_FIRST_SPI + RP1_INT_ETH, 166);
        // De NIC-lijn is een flank: een MSI via de MIP (30-09).
        assert_eq!(mip_line(RP1_INT_ETH), (Line(166), Trigger::Edge));
        assert_eq!(RP1_MSIX_CFG, 0x1f_0010_8808);
    }
}

/// De Compute Module 5: dezelfde SoC met zijn eigen naam en PHY-adres, de
/// RP1-GPIO van zijn M.2-voeding, en zijn geheugenkaart uit een 4 GB-DTB.
#[cfg(test)]
mod cm5 {
    use super::*;
    use board::Board;
    use board_raspi::map::{FIXED_END, GB, MB2};
    use driver_mdio::{Mdio, Phy};

    #[test]
    fn the_cm5_is_the_same_soc_under_its_own_name() {
        assert_eq!(<Cm5 as Board>::NAME, "cm5");
        assert_eq!(<Rpi5 as Board>::NAME, "rpi5");
        assert_eq!(<Bcm2712<true> as Soc>::SOC, "BCM2712");
        assert_eq!(<Bcm2712<true> as Soc>::mpidr(3), 0x300);
        assert_eq!((phy_addr(false), phy_addr(true)), (1, 0));
        // De feature kiest alleen welke van de twee de binary neemt.
        let want = if cfg!(feature = "cm5") { "cm5" } else { "rpi5" };
        assert_eq!(<Machine as Board>::NAME, want);
    }

    /// De device trees zeggen het adres van de PHY zelf: `ethernet-phy@1`
    /// op de Pi 5, `ethernet-phy@0` op de CM5 (beide varianten).
    #[test]
    fn the_phy_address_is_the_device_trees() {
        let has = |dtb: &[u8], s: &str| dtb.windows(s.len()).any(|w| w == s.as_bytes());
        let pi5: &[u8] = include_bytes!("../../../image/firmware/rpi5/bcm2712-rpi-5-b.dtb");
        assert!(has(pi5, "ethernet-phy@1\0") && !has(pi5, "ethernet-phy@0\0"));
        for cm5 in [
            &include_bytes!("../../../image/firmware/cm5/bcm2712-rpi-cm5-cm5io.dtb")[..],
            include_bytes!("../../../image/firmware/cm5/bcm2712-rpi-cm5l-cm5io.dtb"),
        ] {
            assert!(has(cm5, "ethernet-phy@0\0") && !has(cm5, "ethernet-phy@1\0"));
        }
    }

    /// Een MDIO-bus met PHY's op vaste adressen: elk adres zijn id.
    struct Bus(&'static [(u8, u16)]);

    impl Mdio for Bus {
        fn read(&mut self, phy: u8, reg: u8) -> driver_mdio::Result<u16> {
            let id = self.0.iter().find(|p| p.0 == phy).map(|p| p.1);
            Ok(match (id, reg) {
                (Some(id), driver_mdio::reg::ID1) => id,
                (Some(_), driver_mdio::reg::ID2) => 0xa2b5,
                _ => 0xFFFF,
            })
        }
        fn write(&mut self, _phy: u8, _reg: u8, _val: u16) -> driver_mdio::Result {
            Ok(())
        }
    }

    #[test]
    fn the_phy_at_the_device_tree_address_wins_over_the_scan() {
        let phy = |addr| Phy {
            addr,
            id1: 0x600d,
            id2: 0xa2b5,
        };
        // De CM5: de PHY op 0. De Pi 5: op 1.
        assert_eq!(pick_phy(&mut Bus(&[(0, 0x600d)]), 0), Some((phy(0), true)));
        assert_eq!(pick_phy(&mut Bus(&[(1, 0x600d)]), 1), Some((phy(1), true)));
        // Een PHY die ook op het broadcast-adres antwoordt: het adres van
        // de device tree, niet het eerste van de scan.
        let both = &[(0, 0x600d), (1, 0x600d)];
        assert_eq!(pick_phy(&mut Bus(both), 1), Some((phy(1), true)));
        // Staat hij ergens anders, dan vindt de scan hem en zegt de boot
        // het; een lege bus is geen PHY.
        assert_eq!(pick_phy(&mut Bus(&[(1, 0x600d)]), 0), Some((phy(1), false)));
        assert_eq!(pick_phy(&mut Bus(&[]), 0), None);
        assert_eq!(pick_phy(&mut Bus(&[(0, 0)]), 0), None);
    }

    /// Een CM5 Lite van 4 GB: de DTB van de kaart met `/memory` zoals de
    /// bootloader hem op 4 GB invult (twee banken: tot 0x3fc0_0000, en van
    /// 1 GB tot 4 GB; de vorm van de Pi 5, de getallen niet op ijzer
    /// gelezen), de staging van `config.txt` en pcie1 aan. De kaart, de
    /// pool en de staging zoals `discover` ze rekent.
    #[test]
    fn a_4gb_cm5_lite_maps_its_two_banks_and_keeps_the_pool_clear() {
        let dtb: &[u8] = include_bytes!("../testdata/cm5l-4gb.dtb");
        let f = fw::fdt::Fdt::new(dtb).unwrap();
        assert_eq!(
            f.root_string("model"),
            Some("Raspberry Pi Compute Module 5 Lite")
        );
        assert_eq!(f.mem_total(), Some(4 * GB - 0x40_0000));
        assert_eq!(f.cpu_count(), Ok(4));
        assert_eq!(f.enabled_at(nvme::PCIE_COMPAT, nvme::PCIE1.0), Some(true));
        let mut regs = f.mem_regions().unwrap();
        let n = abi::layout::coalesce(regs.as_mut_slice()).unwrap();
        regs.truncate(n);
        assert_eq!(
            regs.as_slice(),
            [
                abi::Region::new(0, 0x3fc0_0000),
                abi::Region::new(GB, 3 * GB)
            ]
        );
        // De tabellen van de Pi 5: alleen gigabyte 0 heeft een eigen tabel.
        let t = Tables {
            l1: Pa(0x1000),
            l2: [
                Some(L2 {
                    gb: 0,
                    table: Pa(0x10_0000),
                    fixed: abi::Region::new(0, FIXED_END),
                }),
                None,
            ],
        };
        let mut l1 = Vec::new();
        let mut gb0 = 0;
        let mapped = map::plan_ram(
            regs.as_slice(),
            &t,
            |pa| pa | 1,
            |pa, d| {
                if pa.0 < 0x2000 {
                    l1.push(((pa.0 - 0x1000) / 8, d));
                } else {
                    gb0 += 1;
                }
            },
        );
        // Gigabyte 0 in blokken van 2 MB boven het vaste deel, tot de bank
        // ophoudt; gigabyte 1 tot en met 3 heel; niets op of boven 4 GB, en
        // niets op de Device-gigabytes (64, 65, 110, 124).
        assert_eq!(gb0, (0x3fc0_0000 - FIXED_END) / MB2);
        assert_eq!(l1, [(1, GB | 1), (2, (2 * GB) | 1), (3, (3 * GB) | 1)]);
        assert_eq!(
            mapped.as_slice(),
            [
                abi::Region::new(FIXED_END, 0x3fc0_0000 - FIXED_END),
                abi::Region::new(GB, 3 * GB)
            ]
        );
        // De staging van config.txt ligt in het laadvenster.
        let (start, end) = f.initrd().unwrap();
        let (start, len) = board_raspi::slots::check_stage(start, end).unwrap();
        assert_eq!((start, len), (map::STAGE_PA, 0x40_0000));
        // De pool: wat gemapt is, zonder het vaste deel, de DTB, de staging
        // en wat de firmware voor zich houdt. Ruim 3,6 GB, alles onder 4 GB.
        let reserve = f.mem_reserve();
        let holes = map::holes(
            reserve.as_slice(),
            abi::Region::new(map::DTB_PA, dtb.len() as u64),
            abi::Region::new(start, len),
        );
        let pool = abi::layout::carve_pool(mapped.as_slice(), holes.as_slice(), MB2).unwrap();
        let total: u64 = pool.iter().map(|r| r.size).sum();
        assert!((3 * GB + 0x2000_0000..=4 * GB - FIXED_END).contains(&total));
        for r in pool.iter() {
            assert!(r.base >= FIXED_END && r.base + r.size <= 4 * GB, "{r:?}");
            assert!(reserve.iter().all(|h| !r.overlaps(*h)));
        }
    }

    /// De voeding van de M.2: RP1-GPIO28 is bank 1, bit 0. Eerst niveau en
    /// output-enable in de RIO, dan pas de pad en de funcsel; een pin die
    /// zo al staat, wordt herkend.
    #[test]
    fn pcie_pwr_en_is_rp1_gpio28_raised_without_letting_go() {
        let mut ram = vec![0u64; 0x10_0000 / 8];
        let rp1 = ram.as_mut_ptr() as usize as u64 - 0xd_0000;
        let io = Pa(rp1 + 0xd_4000);
        let rio = Pa(rp1 + 0xe_4000);
        let pad = Pa(rp1 + 0xf_4000 + 4);
        dev::write32(pad, 0x96); // output-disable gezet, de rest eigen bits
        assert!(!nvme::rp1_gpio_is_high_at(rp1, nvme::PCIE_PWR_EN));
        nvme::rp1_gpio_raise_at(rp1, nvme::PCIE_PWR_EN);
        // De SET-aliassen van de RIO: OUT en OE, bit 0.
        assert_eq!(dev::read32(rio.add(0x2000)), 1);
        assert_eq!(dev::read32(rio.add(0x2004)), 1);
        assert_eq!(dev::read32(io.add(4)), 5, "funcsel sys_rio");
        assert_eq!(dev::read32(pad), 0x16, "only output-disable cleared");
        // Bank 0 en bank 2 zijn niet aangeraakt.
        assert_eq!(dev::read32(Pa(rp1 + 0xe_0000 + 0x2000)), 0);
        assert_eq!(dev::read32(Pa(rp1 + 0xe_8000 + 0x2000)), 0);
        // Zoals de bootloader hem achterlaat: funcsel 5, OUT en OE gezet.
        dev::write32(rio, 1);
        assert!(!nvme::rp1_gpio_is_high_at(rp1, nvme::PCIE_PWR_EN), "no OE");
        dev::write32(rio.add(4), 1);
        assert!(nvme::rp1_gpio_is_high_at(rp1, nvme::PCIE_PWR_EN));
        dev::write32(io.add(4), 0x1f);
        assert!(
            !nvme::rp1_gpio_is_high_at(rp1, nvme::PCIE_PWR_EN),
            "not rio"
        );
        // De PHY-reset van de NIC (GPIO32) is bit 4 van dezelfde bank.
        rp1_gpio_out_at(rp1, 32, true);
        assert_eq!(dev::read32(rio.add(0x2000)), 1 << 4);
    }
}

/// Het blok van dit board in zijn image (image/cfg/rpi5.cfg, en cm5.cfg
/// voor de Compute Module) zegt wat de code doet zonder die regels: de
/// sharegroup van Hop en de klasse van zijn core. Zo lopen config en
/// standaard niet uiteen.
#[cfg(test)]
mod cfg_block {
    use board::Board;

    fn says<B: Board>(t: &str) {
        assert_eq!(fw::bootcfg::get(t, "hopos.hop.sharegroup"), B::HOP_GROUP);
        let class = B::HOP_CORE_CLASS.map(|c| format!("{c}"));
        assert_eq!(
            fw::bootcfg::get(t, "hopos.hop.coreclass"),
            class.as_deref().unwrap_or("")
        );
    }

    #[test]
    fn the_board_block_says_what_the_code_does() {
        says::<crate::Rpi5>(include_str!("../../../image/cfg/rpi5.cfg"));
        says::<crate::Cm5>(include_str!("../../../image/cfg/cm5.cfg"));
    }
}
