//! Host-tests van de pcie1-keten: de RC over nep-registerblokken in RAM
//! (zoals `driver_brcmpcie`), de endpoint als een nep-configruimte met
//! echte BAR-maskers, de MSI-X-tabel en de MIP in RAM, en het adresplan
//! tegen de DTB die op de kaart gaat. De NVMe-controller zelf (de queues,
//! de PRP's met de bus-verschuiving) bewijst `driver_nvme`.

use super::*;
use driver_brcmpcie::{MMIO_SIZE, off};
use driver_pcie::{CMD_MASTER, CMD_MEM};
use std::cell::{Cell, RefCell};

thread_local! {
    /// De klok van deze test: 100 µs per blik.
    static NOW: Cell<u64> = const { Cell::new(0) };
}

fn ticking() -> u64 {
    NOW.with(|n| {
        n.set(n.get() + 100_000);
        n.get()
    })
}

fn clock() -> u64 {
    NOW.with(Cell::get)
}

fn block(len: u64) -> Vec<u64> {
    vec![0; (len as usize).div_ceil(8)]
}

fn pa(v: &mut [u64]) -> Pa {
    Pa(v.as_mut_ptr() as usize as u64)
}

const STATUS_PHY_LINK_UP: u32 = 1 << 4;
const STATUS_DL_ACTIVE: u32 = 1 << 5;
const STATUS_RC_MODE: u32 = 1 << 7;
const UP: u32 = STATUS_RC_MODE | STATUS_PHY_LINK_UP | STATUS_DL_ACTIVE;
const HD_SERDES_IDDQ: u32 = 1 << 27;

/// De poort over blokken in RAM: de RC, de resetbank, de MIP, en het
/// BAR-geheugen waar busadres [`MEM_PCIE`] op uitkomt.
struct Rig {
    rc: Vec<u64>,
    sw: Vec<u64>,
    mip: Vec<u64>,
    mem: Vec<u64>,
}

impl Rig {
    fn new() -> Self {
        Self {
            rc: block(MMIO_SIZE),
            sw: block(0x100),
            mip: block(0x100),
            mem: block(0x4000),
        }
    }

    fn port(&mut self) -> Port {
        Port {
            rc: pa(&mut self.rc),
            sw_init: pa(&mut self.sw),
            mip: pa(&mut self.mip),
            mem_off: pa(&mut self.mem).0.wrapping_sub(MEM_PCIE),
        }
    }
}

/// De big-endian cellen van `cells` staan zo achter elkaar in `dtb`.
fn has_cells(dtb: &[u8], cells: &[u32]) -> bool {
    let want: Vec<u8> = cells.iter().flat_map(|c| c.to_be_bytes()).collect();
    dtb.windows(want.len()).any(|w| w == want)
}

const fn hi(v: u64) -> u32 {
    (v >> 32) as u32
}

const fn lo(v: u64) -> u32 {
    v as u32
}

/// Het adresplan van deze module is dat van de DTB die `image/rpi5.sh` op
/// de kaart zet: de node van pcie1 (uit, tot `dtparam=pciex1` hem aan
/// zet), zijn 32-bit-venster, zijn twee inbound-ranges, MIP1 met zijn
/// SPI's, en de twee eigenschappen die de RC anders zetten dan de
/// RP1-poort.
#[test]
fn the_plan_is_the_device_tree_on_the_card() {
    let pi5: &[u8] = include_bytes!("../../../../image/firmware/rpi5/bcm2712-rpi-5-b.dtb");
    let cm5: &[u8] = include_bytes!("../../../../image/firmware/cm5/bcm2712-rpi-cm5-cm5io.dtb");
    let cm5l: &[u8] = include_bytes!("../../../../image/firmware/cm5/bcm2712-rpi-cm5l-cm5io.dtb");
    for dtb in [pi5, cm5, cm5l] {
        plan_matches(dtb);
    }
    // De Pi 5 zegt `brcm,clkreq-mode = "safe"`. De CM5 zegt niets (Linux'
    // "default": L1-substates mogen); wij houden ook daar "safe" aan, de
    // stand zonder energiebesparing die van CLKREQ# niets vraagt.
    assert!(pi5.windows(5).any(|w| w == b"safe\0"));
    // De CM5 heeft wat de Pi 5 niet heeft: de voeding van de M.2 als
    // regulator achter RP1-GPIO28, actief hoog, 20 ms tot hij staat.
    let has = |dtb: &[u8], s: &[u8]| dtb.windows(s.len()).any(|w| w == s);
    for dtb in [cm5, cm5l] {
        assert!(has(dtb, b"pcie1-3v3\0") && has(dtb, b"vpcie3v3-supply\0"));
        assert!(has(dtb, b"PCIE_PWR_EN\0FAN_TACH\0"));
        assert!(has_cells(dtb, &[PCIE_PWR_EN, 0]));
        assert!(has_cells(dtb, &[20_000]));
        const { assert!(POWER_STABLE_NS >= 20_000_000) };
        // GPIO28 is de 29e naam van de RP1: 28 namen ervoor.
        let names = b"ID_SDA\0ID_SCL\0GPIO2\0";
        assert!(has(dtb, names));
    }
    assert!(!has(pi5, b"pcie1-3v3\0") && has(pi5, b"PCIE_RP1_WAKE\0"));
}

/// Eén DTB tegen het plan.
fn plan_matches(dtb: &[u8]) {
    let f = fw::fdt::Fdt::new(dtb).unwrap();
    // De RP1-poort staat aan, pcie1 pas met de dtparam, pcie0 nooit.
    assert_eq!(f.enabled_at(PCIE_COMPAT, crate::PCIE2.0), Some(true));
    assert_eq!(f.enabled_at(PCIE_COMPAT, PCIE1.0), Some(false));
    assert_eq!(f.enabled_at(PCIE_COMPAT, 0x10_0010_0000), Some(false));
    assert_eq!(f.enabled_at("brcm,bcm2712-mip", MIP1.0), Some(true));
    // reg van de RC.
    assert!(has_cells(dtb, &[hi(PCIE1.0), lo(PCIE1.0), 0, 0x9310]));
    // ranges: 32-bit, niet prefetchable, PCIe MEM_PCIE op CPU MEM_CPU (de
    // DT geeft 2 GiB, wij nemen de eerste).
    assert!(has_cells(
        dtb,
        &[
            0x0200_0000,
            hi(MEM_PCIE),
            lo(MEM_PCIE),
            hi(MEM_CPU),
            lo(MEM_CPU),
            0,
            0x8000_0000
        ]
    ));
    const { assert!(MEM_SIZE <= 0x8000_0000) };
    // dma-ranges: al het DRAM op PCIe BUS_OFF, en het MSI-adres op MIP1.
    assert!(has_cells(
        dtb,
        &[
            0x0300_0000,
            hi(BUS_OFF),
            lo(BUS_OFF),
            0,
            0,
            0x10,
            0,
            0x0300_0000,
            hi(MIP_MSI_ADDR),
            lo(MIP_MSI_ADDR),
            hi(MIP1.0),
            lo(MIP1.0),
            0,
            0x1000
        ]
    ));
    // MIP1: zijn blok, het MSI-adres, en acht flank-SPI's vanaf 247.
    assert!(has_cells(
        dtb,
        &[
            hi(MIP1.0),
            lo(MIP1.0),
            0,
            0xc0,
            hi(MIP_MSI_ADDR),
            lo(MIP_MSI_ADDR),
            0,
            0x1000
        ]
    ));
    assert!(has_cells(dtb, &[0, MIP1_FIRST_SPI, 1, 8]));
    // brcm,fifo-qos-map = <3 3 3 3>.
    assert!(dtb.windows(4).any(|w| w == [3, 3, 3, 3]));
    assert_eq!(FIFO_QOS, 0x3333);
}

/// Linux `irq-bcm2712-mip.c`: hwirq = n + msi-offset is de MSI-data, en
/// de SPI is hwirq + de eerste van `msi-ranges`.
#[test]
fn mip1_vector_0_is_spi_255_as_an_edge() {
    assert_eq!(mip1_line(0), (Line(287), Trigger::Edge));
    assert_eq!(mip1_line(7), (Line(294), Trigger::Edge));
    assert_eq!(MIP1_MSI_OFFSET, 8);
    assert_eq!(Port::PI5.cpu(MEM_PCIE), Pa(MEM_CPU));
    assert_eq!(Port::PI5.cpu(MEM_PCIE + 0x4000), Pa(0x1b_8000_4000));
}

/// Een Pi 5 zonder iets op de connector: de training krijgt haar 300 ms
/// (100 ms na PERST#, dan pollen tot 200 ms), niet langer, en daarna staat
/// de poort weer stil. De configruimte achter de link is nooit gelezen.
#[test]
fn nothing_on_the_connector_costs_300_ms_and_parks_the_port() {
    let mut rig = Rig::new();
    let mut rescal = block(12);
    let port = rig.port();
    dev::write32(port.rc.add(off::MISC_PCIE_STATUS), STATUS_RC_MODE);
    dev::write32(pa(&mut rescal).add(8), 1);
    // SAFETY: de blokken leven de hele test.
    let rc = unsafe { port.root(ticking) };
    assert!(!quiesce(&rc), "a cold boot finds the link down");
    let t0 = clock();
    // SAFETY: het RESCAL-blok leeft de hele test.
    let up = unsafe { rc.bring_up_closed(pa(&mut rescal).0, 0, &[]) };
    let ms = (clock() - t0) / 1_000_000;
    assert_eq!(
        up,
        Err(driver_brcmpcie::Error::NoLink {
            status: STATUS_RC_MODE
        })
    );
    assert!((300..=310).contains(&ms), "{ms} ms");
    rc.park();
    // PERST# vast, de SerDes in IDDQ, de bridge-reset van id 43 gedaan.
    assert_eq!(dev::read32(port.rc.add(off::MISC_PCIE_CTRL)) & (1 << 2), 0);
    assert_ne!(
        dev::read32(port.rc.add(off::HARD_DEBUG)) & HD_SERDES_IDDQ,
        0
    );
    assert_eq!(dev::read32(port.sw_init.add(0x1c)), 1 << 11);
    assert_eq!(dev::read32(port.rc.add(off::EXT_CFG_INDEX)), 0);
    // RESCAL liep en liet START weer los.
    assert_eq!(dev::read32(pa(&mut rescal)), 0);
    // De MIP en het BAR-geheugen zijn niet aangeraakt.
    assert!(rig.mip.iter().chain(rig.mem.iter()).all(|&w| w == 0));
}

/// RESCAL één keer per kernleven: wie het eerst een RC opzet, doet het.
#[test]
fn rescal_runs_once_for_both_root_complexes() {
    assert_eq!(crate::rescal_base(), crate::PCIE_RESCAL);
    crate::rescal_seen(&Err(driver_brcmpcie::Error::Rescal));
    assert_eq!(crate::rescal_base(), crate::PCIE_RESCAL, "not confirmed");
    // Geen link op pcie1 is toch een gekalibreerd blok: de RP1-link slaat
    // het daarna over.
    crate::rescal_seen(&Err(driver_brcmpcie::Error::NoLink { status: 0x80 }));
    assert_eq!(crate::rescal_base(), 0);
    crate::rescal_seen(&Ok(()));
    assert_eq!(crate::rescal_base(), 0);
}

/// Na een flip (of een boot van NVMe) staat de link nog: bus-mastering uit
/// en PERST# vast, vóór de bridge-reset. Een link die down is, blijft
/// onaangeroerd.
#[test]
fn an_inherited_link_is_quiesced_before_the_reset() {
    let mut rig = Rig::new();
    let port = rig.port();
    let ctrl = port.rc.add(off::MISC_PCIE_CTRL);
    let cmd = port.rc.add(off::EXT_CFG_DATA + 4);
    dev::write32(ctrl, 1 << 2);
    dev::write32(cmd, 0x0010_0406);
    // SAFETY: de blokken leven de hele test.
    let rc = unsafe { port.root(ticking) };
    dev::write32(port.rc.add(off::MISC_PCIE_STATUS), STATUS_RC_MODE);
    assert!(!quiesce(&rc));
    assert_eq!((dev::read32(ctrl), dev::read32(cmd)), (1 << 2, 0x0010_0406));
    dev::write32(port.rc.add(off::MISC_PCIE_STATUS), UP);
    assert!(quiesce(&rc));
    assert_eq!(dev::read32(cmd), 0x0010_0402, "only bus mastering off");
    assert_eq!(dev::read32(ctrl), 0, "PERSTB 0");
}

/// Een endpoint als configruimte met echte BAR's: de adresbits van een BAR
/// zijn schrijfbaar volgens zijn masker, de rest leest zoals hij is.
struct FakeEp {
    regs: RefCell<[u32; 64]>,
    /// Per BAR-plek: de schrijfbare bits en de vaste typebits.
    bars: [(u32, u32); 6],
    /// Zoveel lezingen zegt hij nog niets (alles-enen).
    silent: Cell<u32>,
}

/// MSI-X op 0x40, de PCIe-capability op 0x50.
const MSIX_CAP: u16 = 0x40;

impl FakeEp {
    /// Een functie van `class` met een 64-bit BAR0 van `bar0` bytes.
    fn new(id: u32, class: u32, bar0: u64) -> Self {
        let mut r = [0u32; 64];
        r[0] = id;
        r[1] = 0x0010_0000; // status: capability-lijst
        r[2] = (class << 8) | 3;
        r[4] = 4; // BAR0: 64-bit memory
        r[13] = u32::from(MSIX_CAP);
        // MSI-X: 9 vectoren, aan en gemaskeerd (een vorige eigenaar), de
        // tabel in BAR0 op 0x2000, de PBA op 0x3000.
        r[16] = 0x11 | (0x50 << 8) | ((0xc000 | 8) << 16);
        r[17] = 0x2000;
        r[18] = 0x3000;
        // PCIe: link status gen 2, x1.
        r[20] = 0x10;
        r[24] = ((1 << 4) | 2) << 16;
        let mask = !(bar0 - 1);
        Self {
            regs: RefCell::new(r),
            bars: [
                (mask as u32 & !0xf, 4),
                ((mask >> 32) as u32, 0),
                (0, 0),
                (0, 0),
                (0, 0),
                (0, 0),
            ],
            silent: Cell::new(0),
        }
    }

    fn reg(&self, off: u16) -> u32 {
        self.regs.borrow()[usize::from(off / 4)]
    }
}

impl Config for FakeEp {
    fn read32(&self, bdf: Bdf, off: u16) -> u32 {
        if bdf != EP {
            return u32::MAX;
        }
        if self.silent.get() > 0 {
            self.silent.set(self.silent.get() - 1);
            return u32::MAX;
        }
        self.reg(off)
    }

    fn write32(&self, bdf: Bdf, off: u16, v: u32) {
        if bdf != EP {
            return;
        }
        let i = usize::from(off / 4);
        let v = match i.checked_sub(4).and_then(|b| self.bars.get(b)) {
            Some(&(mask, kind)) => (v & mask) | kind,
            None => v,
        };
        self.regs.borrow_mut()[i] = v;
    }

    fn write16(&self, bdf: Bdf, off: u16, v: u16) {
        let sh = (off & 2) * 8;
        let old = self.reg(off);
        self.write32(
            bdf,
            off & !3,
            (old & !(0xffff << sh)) | (u32::from(v) << sh),
        );
    }
}

const SSD: u32 = 0xa808_144d;

fn window() -> MmioWindow {
    MmioWindow::new(MEM_PCIE, MEM_SIZE)
}

/// De schijf: stil gemaakt, BAR0 gemeten (16 KB) en op het begin van het
/// venster gezet, en pas dan open.
#[test]
fn an_nvme_gets_its_bars_and_is_opened_quiet() {
    let ep = FakeEp::new(SSD, CLASS_NVME, 0x4000);
    let got = claim(&ep, window(), ticking).unwrap();
    let Behind::Nvme(k) = got else {
        panic!("{got:?}")
    };
    assert_eq!(
        (k.f.vendor, k.f.device, k.f.class),
        (0x144d, 0xa808, CLASS_NVME)
    );
    assert_eq!((k.bar0, k.size), (MEM_PCIE, 0x4000));
    assert_eq!(k.link, Some(Link { speed: 2, width: 1 }));
    let m = k.msix.unwrap();
    assert_eq!(
        (m.cap, m.size, m.table.bar, m.table.off),
        (0x40, 9, 0, 0x2000)
    );
    // De BAR staat er, 64-bit, de hoge helft nul; de lege plekken leeg.
    assert_eq!((ep.reg(0x10), ep.reg(0x14)), (0x8000_0004, 0));
    assert!((0x18..0x28).step_by(4).all(|o| ep.reg(o) == 0));
    // Memory-decode en bus-mastering aan, INTx uit, MSI-X uit.
    let cmd = ep.reg(4) as u16;
    assert_eq!(cmd, CMD_MEM | CMD_MASTER | CMD_INTX_DISABLE);
    assert_eq!(ep.reg(0x40) >> 31, 0, "MSI-X off until the line is wired");
    assert_eq!(Port::PI5.cpu(k.bar0), Pa(MEM_CPU));
}

/// Een trage schijf antwoordt pas na een paar lezingen; een endpoint die
/// een seconde lang niets zegt, is er niet.
#[test]
fn a_slow_endpoint_is_waited_for_and_a_silent_one_is_not_there() {
    let ep = FakeEp::new(SSD, CLASS_NVME, 0x4000);
    ep.silent.set(40);
    assert!(matches!(claim(&ep, window(), ticking), Ok(Behind::Nvme(_))));
    ep.silent.set(u32::MAX);
    let t0 = clock();
    assert_eq!(claim(&ep, window(), ticking), Ok(Behind::Silent));
    let ms = (clock() - t0) / 1_000_000;
    assert!((1000..=1010).contains(&ms), "{ms} ms");
}

/// Iets anders dan een NVMe (een xHCI-kaart, een switch) blijft dicht:
/// geen BAR, geen command-bit.
#[test]
fn another_device_is_left_closed() {
    let ep = FakeEp::new(0x0014_1b21, 0x0c_03_30, 0x8000);
    let before = *ep.regs.borrow();
    let got = claim(&ep, window(), ticking).unwrap();
    assert!(matches!(got, Behind::Other(f) if f.class == 0x0c_03_30));
    assert_eq!(*ep.regs.borrow(), before);
    // Een bridge met de klasse van een NVMe bestaat niet, maar een bridge
    // is nooit de schijf.
    let ep = FakeEp::new(SSD, CLASS_NVME, 0x4000);
    ep.regs.borrow_mut()[3] = 1 << 16;
    assert!(matches!(
        claim(&ep, window(), ticking),
        Ok(Behind::Other(_))
    ));
}

/// Een BAR die niet in het venster past, is een fout en geen toewijzing.
#[test]
fn a_bar_larger_than_the_window_is_an_error() {
    let ep = FakeEp::new(SSD, CLASS_NVME, 0x8000_0000);
    assert_eq!(
        claim(&ep, window(), ticking),
        Err(pcie::Error::NoSpace { size: 0x8000_0000 })
    );
}

/// De lijn: de MIP open en op flank, entry 0 naar het MSI-adres met data
/// 8, de andere entries onaangeroerd, en MSI-X aan zonder functiemasker.
#[test]
fn vector_0_goes_to_mip1_with_data_8() {
    let mut rig = Rig::new();
    let port = rig.port();
    let ep = FakeEp::new(SSD, CLASS_NVME, 0x4000);
    let Ok(Behind::Nvme(k)) = claim(&ep, window(), ticking) else {
        panic!("no nvme")
    };
    let table = port.cpu(k.bar0 + 0x2000);
    assert_eq!(table, pa(&mut rig.mem).add(0x2000));
    // Elke entry gemaskeerd, zoals na een reset.
    for v in 0..9 {
        dev::write32(table.add(16 * v + 12), 1);
    }
    // SAFETY: de tabel en de MIP liggen in de blokken van `rig`.
    let vectors = unsafe { wire_msix(&ep, &k, port.mem_off, port.mip) };
    assert_eq!(vectors, Ok(9));
    let entry = |v: u64| [0, 4, 8, 12].map(|o| dev::read32(table.add(16 * v + o)));
    assert_eq!(entry(0), [0xffff_f000, 0xff, MIP1_MSI_OFFSET, 0]);
    assert_eq!(entry(1), [0, 0, 0, 1]);
    let mip = |o: u64| dev::read32(port.mip.add(o));
    assert_eq!((mip(0x40), mip(0x50)), (0, 0), "unmasked for the host");
    assert_eq!(
        (mip(0x60), mip(0x70)),
        (u32::MAX, u32::MAX),
        "masked for the VPU"
    );
    assert_eq!((mip(0x20), mip(0x30)), (u32::MAX, u32::MAX), "edge");
    let ctrl = (ep.reg(0x40) >> 16) as u16;
    assert_eq!(ctrl, 0x8000 | 8, "enabled, function mask off");
    assert_ne!(ep.reg(4) as u16 & CMD_INTX_DISABLE, 0);
    // De diagnose van een zelftest die niets hoorde, leest wat er staat.
    dev::write32(table.add(0x1000), 1);
    dev::write32(port.mip.add(0x80), 1 << 8);
    let m = k.msix.unwrap();
    // SAFETY: zie hierboven.
    let d = unsafe { diag(&ep, &k, &m, port.mem_off, port.mip) }.to_string();
    assert_eq!(
        d,
        "MSI-X control 0x8008, command 0x406, entry 0 addr 0xff_fffff000 data 8 control 0x0, PBA 0x1, MIP1 host status 0x100 mask 0x0 edge 0xffffffff"
    );
}

/// Een schijf zonder MSI-X heeft geen lijn (docs/besluiten.md O3); de MIP
/// blijft dan dicht.
#[test]
fn no_msix_capability_is_no_line() {
    let mut rig = Rig::new();
    let port = rig.port();
    let ep = FakeEp::new(SSD, CLASS_NVME, 0x4000);
    ep.regs.borrow_mut()[1] = 0;
    let Ok(Behind::Nvme(k)) = claim(&ep, window(), ticking) else {
        panic!("no nvme")
    };
    assert_eq!(k.msix, None);
    // SAFETY: de blokken van `rig`.
    let r = unsafe { wire_msix(&ep, &k, port.mem_off, port.mip) };
    assert_eq!(r, Err("no MSI-X capability"));
    assert!(rig.mip.iter().all(|&w| w == 0));
}

/// De hele weg over de echte RC-driver: de bring-up met het plan van
/// pcie1, en dan de endpoint door het EXT_CFG-venster (in RAM heeft elke
/// BAR-plek alle bits schrijfbaar, dus elke BAR "meet" 16 bytes: het gaat
/// hier om de weg, de maten bewijst de nep-configruimte hierboven).
#[test]
fn over_the_real_rc_the_endpoint_is_found_behind_the_bridge() {
    let mut rig = Rig::new();
    let port = rig.port();
    let cfg = |o: u64| port.rc.add(off::EXT_CFG_DATA + o);
    dev::write32(port.rc.add(off::MISC_PCIE_STATUS), UP);
    dev::write32(cfg(0), SSD);
    dev::write32(cfg(8), CLASS_NVME << 8);
    dev::write32(cfg(0x10), 4);
    // SAFETY: de blokken leven de hele test.
    let rc = unsafe { port.root(ticking) };
    let t0 = clock();
    // SAFETY: geen RESCAL-blok.
    unsafe { rc.bring_up_closed(0, 0, &[]) }.unwrap();
    assert!(
        (clock() - t0) / 1_000_000 <= 110,
        "a trained link is not waited for"
    );
    // De bridge: bus 1 erachter, en zijn memory-window over het hele
    // outbound-bereik (PCIe 0x8000_0000 tot 0xbfff_ffff).
    assert_eq!(dev::read32(port.rc.add(off::CFG_PRIMARY_BUS)), 0x01_0100);
    assert_eq!(dev::read32(port.rc.add(off::CFG_MEM_BASE)), 0xbff0_8000);
    // De stand "safe" na de training.
    assert_eq!(
        dev::read32(port.rc.add(off::HARD_DEBUG)) & ((1 << 16) | (1 << 20)),
        (1 << 16) | (1 << 20)
    );
    let Ok(Behind::Nvme(k)) = claim(&rc, window(), ticking) else {
        panic!("no nvme")
    };
    assert_eq!(
        dev::read32(port.rc.add(off::EXT_CFG_INDEX)),
        1 << 20,
        "bus 1"
    );
    assert_eq!((k.f.bdf, k.bar0), (EP, MEM_PCIE));
    assert_eq!(dev::read32(cfg(0x10)), 0x8000_0004);
    assert_eq!(
        dev::read32(cfg(4)) as u16,
        CMD_MEM | CMD_MASTER | CMD_INTX_DISABLE
    );
}
