//! Host-tests over nep-registerblokken in RAM.

use super::*;
use std::sync::atomic::{AtomicU64, Ordering::SeqCst};

static NOW: AtomicU64 = AtomicU64::new(0);

/// 100 µs per lezing: de milliseconden van de link-training lopen vlot af.
fn ticking() -> u64 {
    NOW.fetch_add(100_000, SeqCst)
}

fn block(len: u64) -> Vec<u64> {
    vec![0; (len as usize).div_ceil(8)]
}

fn pa(v: &mut [u64]) -> Pa {
    Pa(v.as_mut_ptr() as usize as u64)
}

const RP1_BASE: u64 = 0x1f_0000_0000;

fn rc(soc: Soc, base: Pa, sw: Pa) -> Rc {
    let inb = [
        Some(InWin {
            pcie: 0,
            cpu: RP1_BASE,
            size: 0x40_0000,
        }),
        Some(InWin {
            pcie: 0x10_0000_0000,
            cpu: 0,
            size: 0x10_0000_0000,
        }),
        Some(InWin {
            pcie: 0xff_ffff_f000,
            cpu: 0x10_0013_0000,
            size: 0x1000,
        }),
        None,
    ];
    let out = OutWin {
        cpu: RP1_BASE,
        pcie: 0,
        size: 0x1000_0000,
    };
    // SAFETY: de blokken leven de hele test.
    unsafe { Rc::new(soc, base, sw, 44, 2, out, inb, ticking) }
}

#[test]
fn window_encodings() {
    assert_eq!(in_size_enc(0x1000), 0x1c);
    assert_eq!(in_size_enc(0x8000), 0x1f);
    assert_eq!(in_size_enc(0x40_0000), 22 - 15);
    assert_eq!(in_size_enc(0x10_0000_0000), 36 - 15);
    assert_eq!(in_size_enc(0x800), 0);
    assert_eq!(in_size_enc(0), 0);
    let (bl, bh, lh) = out_encoding(OutWin {
        cpu: RP1_BASE,
        pcie: 0,
        size: 0x1000_0000,
    });
    // 0x1f_0000_0000 >> 20 = 0x1f000: laag 0x000, hoog 0x1f.
    assert_eq!(bl, (0x0ff << 20));
    assert_eq!((bh, lh), (0x1f, 0x1f));
    assert_eq!(ecam_index(1, 0, 0), 1 << 20);
    assert_eq!(ecam_index(2, 3, 1), (2 << 20) | (3 << 15) | (1 << 12));
}

#[test]
fn setup_programs_windows_ubus_and_the_pll() {
    let mut b = block(MMIO_SIZE);
    let mut sw = block(0x100);
    let (bp, sp) = (pa(&mut b), pa(&mut sw));
    dev::write32(bp.add(off::MISC_PCIE_STATUS), STATUS_RC_MODE);
    dev::write32(bp.add(off::HARD_DEBUG), HD_SERDES_IDDQ | 1);
    let r = rc(Soc::Bcm2712, bp, sp);
    assert!(r.setup());
    assert_eq!(
        dev::read32(bp.add(off::HARD_DEBUG)),
        1,
        "SerDes out of IDDQ"
    );
    // Bridge-reset van id 44: bank 1 (+0x18), SET dan CLEAR (+4), bit 12.
    assert_eq!(dev::read32(sp.add(0x18)), 1 << 12);
    assert_eq!(dev::read32(sp.add(0x1c)), 1 << 12);
    // RC-BAR 2: DRAM op PCIe 0x10_0000_0000, 64 GB.
    assert_eq!(dev::read32(bp.add(0x402c + 8)), 21);
    assert_eq!(dev::read32(bp.add(0x402c + 12)), 0x10);
    // Zijn UBUS-remap: CPU 0 met ACCESS_EN.
    assert_eq!(dev::read32(bp.add(0x40ac + 8)), 1);
    // RC-BAR 3: het MIP-venster, remap naar 0x10_0013_0000.
    assert_eq!(dev::read32(bp.add(0x402c + 16)), 0xffff_f000 | 0x1c);
    assert_eq!(dev::read32(bp.add(0x40ac + 16)), 0x0013_0001);
    assert_eq!(dev::read32(bp.add(0x40ac + 20)), 0x10);
    // MAX_BURST 128 B op de BCM2712.
    assert_eq!(dev::read32(bp.add(off::MISC_CTRL)) & 0x30_0000, 0x10_0000);
    assert_eq!(dev::read32(bp.add(off::MISC_VDM_QOS_HI)), 0xbbaa_9888);
    assert_eq!(dev::read32(bp.add(off::CFG_PHY_CTL15)) & 0xff, 0x12);
    assert_eq!(dev::read32(bp.add(off::MISC_WIN0_BASE_HI)), 0x1f);
}

/// pcie1 van de Pi 5 zoals zijn device tree hem wil: het 32-bit-venster op
/// PCIe 0x8000_0000, al het DRAM op PCIe 0x10_0000_0000, MIP1 als
/// MSI-doel, de FIFO-QoS in plaats van VDM's, en na de training de
/// refclk-override van de stand "safe".
fn pcie1(base: Pa, sw: Pa) -> Rc {
    let inb = [
        Some(InWin {
            pcie: 0x10_0000_0000,
            cpu: 0,
            size: 0x10_0000_0000,
        }),
        Some(InWin {
            pcie: 0xff_ffff_f000,
            cpu: 0x10_0013_1000,
            size: 0x1000,
        }),
        None,
        None,
    ];
    let out = OutWin {
        cpu: 0x1b_8000_0000,
        pcie: 0x8000_0000,
        size: 0x4000_0000,
    };
    // SAFETY: de blokken leven de hele test.
    unsafe { Rc::new(Soc::Bcm2712, base, sw, 43, 2, out, inb, ticking) }
        .with_qos(Qos::Fifo(0x3333))
        .with_safe_clkreq()
}

#[test]
fn pcie1_gets_its_own_windows_fifo_qos_and_no_vdm() {
    let mut b = block(MMIO_SIZE);
    let mut sw = block(0x100);
    let (bp, sp) = (pa(&mut b), pa(&mut sw));
    dev::write32(bp.add(off::MISC_PCIE_STATUS), STATUS_RC_MODE);
    // Wat een vorige eigenaar liet staan: VDM-QoS aan.
    dev::write32(bp.add(off::MISC_CTRL1), CTRL1_EN_VDM_QOS | 1);
    let r = pcie1(bp, sp);
    assert!(r.setup());
    // Bridge-reset van id 43: bank 1 (+0x18), SET dan CLEAR (+4), bit 11.
    assert_eq!(dev::read32(sp.add(0x18)), 1 << 11);
    assert_eq!(dev::read32(sp.add(0x1c)), 1 << 11);
    // RC-BAR 1: DRAM op PCIe 0x10_0000_0000, 64 GB, remap naar CPU 0.
    assert_eq!(dev::read32(bp.add(0x402c)), 21);
    assert_eq!(dev::read32(bp.add(0x4030)), 0x10);
    assert_eq!(dev::read32(bp.add(0x40ac)), 1);
    assert_eq!(dev::read32(bp.add(0x40b0)), 0);
    // RC-BAR 2: het MSI-venster, remap naar MIP1 (0x10_0013_1000).
    assert_eq!(dev::read32(bp.add(0x4034)), 0xffff_f000 | 0x1c);
    assert_eq!(dev::read32(bp.add(0x4038)), 0xff);
    assert_eq!(dev::read32(bp.add(0x40b4)), 0x0013_1001);
    assert_eq!(dev::read32(bp.add(0x40b8)), 0x10);
    // RC-BAR 3 blijft uit.
    assert_eq!(dev::read32(bp.add(0x403c)), 0);
    // Outbound: CPU 0x1b_8000_0000 tot 0x1b_bfff_ffff naar PCIe 0x8000_0000.
    assert_eq!(dev::read32(bp.add(off::MISC_WIN0_LO)), 0x8000_0000);
    assert_eq!(dev::read32(bp.add(off::MISC_WIN0_HI)), 0);
    assert_eq!(
        dev::read32(bp.add(off::MISC_WIN0_BASE_LIMIT)),
        (0x800 << 4) | (0xbff << 20)
    );
    assert_eq!(dev::read32(bp.add(off::MISC_WIN0_BASE_HI)), 0x1b);
    assert_eq!(dev::read32(bp.add(off::MISC_WIN0_LIMIT_HI)), 0x1b);
    // De FIFO-QoS op alle acht traffic classes, VDM-ontvangst uit en de
    // VDM-registers onaangeroerd.
    for tc in 0..8 {
        assert_eq!(dev::read32(bp.add(off::MISC_TC_QOS_MAP0 - 4 * tc)), 0x3333);
    }
    assert_eq!(off::MISC_TC_QOS_MAP0 - 4 * 7, off::MISC_TC_QOS_MAP7);
    assert_eq!(dev::read32(bp.add(off::MISC_CTRL1)), 1);
    assert_eq!(dev::read32(bp.add(off::MISC_VDM_QOS_HI)), 0);
    assert_eq!(dev::read32(bp.add(off::MISC_VDM_QOS_LO)), 0);
    assert_eq!(dev::read32(bp.add(off::RC_TL_VDM_CTL0)), 0);
    // De PLL en de rest van de BCM2712-setup zijn die van elke poort.
    assert_eq!(dev::read32(bp.add(off::CFG_PHY_CTL15)) & 0xff, 0x12);
    assert_eq!(dev::read32(bp.add(off::MISC_CTRL)) & 0x30_0000, 0x10_0000);
}

#[test]
fn safe_clkreq_comes_after_the_training_and_only_with_a_link() {
    let mut b = block(MMIO_SIZE);
    let mut sw = block(0x100);
    let (bp, sp) = (pa(&mut b), pa(&mut sw));
    let all = HD_CLKREQ_DEBUG | HD_REFCLK_OVRD_EN | HD_REFCLK_OVRD_OUT | HD_L1SS_ENABLE;
    // Geen link: de training begint met alle CLKREQ-bits uit, en daar
    // blijft het bij.
    dev::write32(bp.add(off::MISC_PCIE_STATUS), STATUS_RC_MODE);
    dev::write32(bp.add(off::HARD_DEBUG), all);
    dev::write32(bp.add(off::CFG_ROOT_CAP), 0xff);
    let r = pcie1(bp, sp);
    assert_eq!(r.start_link(), (false, false));
    assert_eq!(dev::read32(bp.add(off::HARD_DEBUG)), 0);
    assert_eq!(dev::read32(bp.add(off::CFG_ROOT_CAP)), 0xff);
    // Met een link: de refclk-override aan, L1SS_MODE op 2, de rest van
    // het register onaangeroerd.
    dev::write32(
        bp.add(off::MISC_PCIE_STATUS),
        STATUS_RC_MODE | STATUS_PHY_LINK_UP | STATUS_DL_ACTIVE,
    );
    dev::write32(bp.add(off::HARD_DEBUG), all);
    assert_eq!(r.start_link(), (true, true));
    assert_eq!(
        dev::read32(bp.add(off::HARD_DEBUG)),
        HD_REFCLK_OVRD_EN | HD_REFCLK_OVRD_OUT
    );
    assert_eq!(dev::read32(bp.add(off::CFG_ROOT_CAP)), 0x07 | (2 << 3));
    // De RP1-poort (zonder de keuze) laat beide staan.
    dev::write32(bp.add(off::HARD_DEBUG), all);
    dev::write32(bp.add(off::CFG_ROOT_CAP), 0xff);
    assert_eq!(rc(Soc::Bcm2712, bp, sp).start_link(), (true, true));
    assert_eq!(dev::read32(bp.add(off::HARD_DEBUG)), 0);
    assert_eq!(dev::read32(bp.add(off::CFG_ROOT_CAP)), 0xff);
}

#[test]
fn park_holds_perst_and_puts_the_serdes_back_in_iddq() {
    let mut b = block(MMIO_SIZE);
    let mut sw = block(0x100);
    let (bp, sp) = (pa(&mut b), pa(&mut sw));
    dev::write32(bp.add(off::MISC_PCIE_STATUS), STATUS_RC_MODE);
    let r = pcie1(bp, sp);
    // SAFETY: geen RESCAL-blok.
    let up = unsafe { r.bring_up_closed(0, 0, &[]) };
    assert!(matches!(up, Err(Error::NoLink { .. })));
    assert_ne!(dev::read32(bp.add(off::MISC_PCIE_CTRL)) & (1 << 2), 0);
    let resets = (dev::read32(sp.add(0x18)), dev::read32(sp.add(0x1c)));
    r.park();
    assert_eq!(dev::read32(bp.add(off::MISC_PCIE_CTRL)) & (1 << 2), 0);
    assert_eq!(dev::read32(bp.add(off::HARD_DEBUG)), HD_SERDES_IDDQ);
    // De bridge blijft uit reset, en de configruimte achter de link is
    // niet aangeraakt (de index staat nog op nul).
    assert_eq!(
        (dev::read32(sp.add(0x18)), dev::read32(sp.add(0x1c))),
        resets
    );
    assert_eq!(dev::read32(bp.add(off::EXT_CFG_INDEX)), 0);
}

#[test]
fn bcm2711_has_no_ubus_and_resets_through_rgr1() {
    let mut b = block(MMIO_SIZE);
    let mut sw = block(0x100);
    let (bp, sp) = (pa(&mut b), pa(&mut sw));
    dev::write32(bp.add(off::MISC_PCIE_STATUS), STATUS_RC_MODE);
    let r = rc(Soc::Bcm2711, bp, sp);
    assert!(r.setup());
    assert!(sw.iter().all(|&w| w == 0), "no external reset controller");
    assert_eq!(dev::read32(bp.add(0x40ac)), 0, "no UBUS remap");
    // PERST# blijft vast, de bridge is weer uit reset.
    assert_eq!(dev::read32(bp.add(off::RGR1_SW_INIT)), RGR1_PERST);
    assert_eq!(dev::read32(bp.add(off::MISC_CTRL)) & 0x30_0000, 0);
    // SCB0_SIZE naar het inbound-totaal: 4 MB + 64 GB + 4 KB wordt 128 GB,
    // log2 37 - 15 = 22. Wat er stond (hier all-ones in het veld) telt niet.
    dev::write32(bp.add(off::MISC_CTRL), MISC_CTRL_SCB0_MASK);
    r.setup();
    assert_eq!(r.misc_ctrl() >> MISC_CTRL_SCB0_SHIFT, 22);
}

#[test]
fn scb0_size_is_linux_educated_guess() {
    // De Pi 4: BAR1 uit (maat 0), BAR2 4 GB op PCIe 0; Linux zet 17.
    let pi4 = [
        Some(InWin {
            pcie: 0,
            cpu: 0,
            size: 0,
        }),
        Some(InWin {
            pcie: 0,
            cpu: 0,
            size: 0x1_0000_0000,
        }),
        None,
        None,
    ];
    assert_eq!(scb0_size(&pi4), Some(17));
    // 3 GB (de dma-ranges van de upstream-DT) rondt af naar 4 GB.
    let three = [Some(InWin {
        pcie: 0,
        cpu: 0,
        size: 0xc000_0000,
    })];
    assert_eq!(scb0_size(&three), Some(17));
    assert_eq!(scb0_size(&[None, None]), None);
    assert_eq!(
        scb0_size(&[Some(InWin {
            pcie: 0,
            cpu: 0,
            size: 0x1000
        })]),
        None
    );
}

#[test]
fn the_bcm2712_keeps_its_scb_field() {
    let mut b = block(MMIO_SIZE);
    let mut sw = block(0x100);
    let (bp, sp) = (pa(&mut b), pa(&mut sw));
    dev::write32(bp.add(off::MISC_PCIE_STATUS), STATUS_RC_MODE);
    let r = rc(Soc::Bcm2712, bp, sp);
    r.setup();
    assert_eq!(
        r.misc_ctrl() & MISC_CTRL_SCB0_MASK,
        0,
        "Linux skips it on 7712"
    );
}

#[test]
fn not_a_root_complex_and_no_link_are_errors() {
    let mut b = block(MMIO_SIZE);
    let mut sw = block(0x100);
    let (bp, sp) = (pa(&mut b), pa(&mut sw));
    let r = rc(Soc::Bcm2712, bp, sp);
    // SAFETY: geen RESCAL-blok.
    let first = unsafe { r.bring_up(0, 0, &[]) };
    assert_eq!(first, Err(Error::NotRc { status: 0 }));
    dev::write32(bp.add(off::MISC_PCIE_STATUS), STATUS_RC_MODE);
    assert_eq!(
        // SAFETY: geen RESCAL-blok.
        unsafe { r.bring_up(0, 0, &[]) },
        Err(Error::NoLink {
            status: STATUS_RC_MODE
        })
    );
    // PERSTB is gelost, en de refclk-overrides staan uit.
    assert_ne!(dev::read32(bp.add(off::MISC_PCIE_CTRL)) & (1 << 2), 0);
    assert_eq!(dev::read32(bp.add(off::CFG_LNKCTL2)) & 0xf, 2);
}

#[test]
fn a_trained_link_checks_the_endpoint_and_assigns_bars() {
    let mut b = block(MMIO_SIZE);
    let mut sw = block(0x100);
    let (bp, sp) = (pa(&mut b), pa(&mut sw));
    dev::write32(
        bp.add(off::MISC_PCIE_STATUS),
        STATUS_RC_MODE | STATUS_PHY_LINK_UP | STATUS_DL_ACTIVE,
    );
    // De endpoint (RP1: vendor 0x1de4, device 0x0001) in het venster.
    dev::write32(bp.add(off::EXT_CFG_DATA), 0x0001_1de4);
    let r = rc(Soc::Bcm2712, bp, sp);
    let bars = [
        EpBar { off: 0x14, val: 0 },
        EpBar {
            off: 0x10,
            val: 0x100_0000,
        },
    ];
    // Gesloten: de BAR's staan, het command-register is onaangeroerd.
    // SAFETY: geen RESCAL-blok.
    unsafe { r.bring_up_closed(0, 0x0001_1de4, &bars) }.unwrap();
    assert_eq!(dev::read32(bp.add(off::EXT_CFG_DATA + 0x10)), 0x100_0000);
    assert_eq!(
        dev::read32(bp.add(off::EXT_CFG_DATA + 4)),
        0,
        "still closed"
    );
    r.open_endpoint();
    assert_eq!(dev::read32(bp.add(off::EXT_CFG_DATA + 4)) & 6, 6);
    dev::write32(bp.add(off::EXT_CFG_DATA + 4), 0);
    // SAFETY: geen RESCAL-blok.
    unsafe { r.bring_up(0, 0x0001_1de4, &bars) }.unwrap();
    assert_eq!(dev::read32(bp.add(off::EXT_CFG_INDEX)), 1 << 20);
    assert_eq!(dev::read32(bp.add(off::EXT_CFG_DATA + 0x10)), 0x100_0000);
    assert_eq!(dev::read32(bp.add(off::EXT_CFG_DATA + 4)) & 6, 6);
    assert_eq!(dev::read32(bp.add(off::CFG_PRIMARY_BUS)), 0x01_0100);
    assert_eq!(dev::read32(bp.add(off::CFG_MEM_BASE)), 0x0ff0_0000);
    // Een andere endpoint is een fout.
    dev::write32(bp.add(off::EXT_CFG_DATA), 0x1234_5678);
    assert!(matches!(
        // SAFETY: geen RESCAL-blok.
        unsafe { r.bring_up(0, 0x0001_1de4, &[]) },
        Err(Error::Endpoint { .. })
    ));
}

#[test]
fn turn_off_stops_bus_mastering_and_holds_perst() {
    let mut b = block(MMIO_SIZE);
    let mut sw = block(0x100);
    let (bp, sp) = (pa(&mut b), pa(&mut sw));
    // Wat een vorige eigenaar achterliet: PERST# los, de endpoint open.
    dev::write32(bp.add(off::MISC_PCIE_CTRL), (1 << 2) | 1);
    dev::write32(bp.add(off::EXT_CFG_DATA + 4), 0x0010_0006);
    let r = rc(Soc::Bcm2712, bp, sp);
    r.turn_off();
    assert_eq!(dev::read32(bp.add(off::EXT_CFG_INDEX)), 1 << 20);
    assert_eq!(
        dev::read32(bp.add(off::EXT_CFG_DATA + 4)),
        0x0010_0002,
        "only bus mastering off"
    );
    assert_eq!(dev::read32(bp.add(off::MISC_PCIE_CTRL)), 1, "PERSTB 0");
    // De BCM2711: PERST# in RGR1.
    let r = rc(Soc::Bcm2711, bp, sp);
    r.turn_off();
    assert_eq!(dev::read32(bp.add(off::RGR1_SW_INIT)) & RGR1_PERST, 1);
}

#[test]
fn rescal_needs_start_to_stick_and_status_to_rise() {
    let mut blk = block(12);
    let p = pa(&mut blk);
    // Een nep-blok houdt START vast, maar STATUS komt nooit.
    // SAFETY: het blok leeft de hele test.
    assert!(!unsafe { rescal(p, ticking) });
    assert_eq!(dev::read32(p) & 1, 0, "START cleared again");
    dev::write32(p.add(8), 1);
    // SAFETY: zie hierboven.
    assert!(unsafe { rescal(p, ticking) });
}

#[test]
fn the_config_space_serves_driver_pcie() {
    use driver_pcie::Config as _;
    let mut b = block(MMIO_SIZE);
    let mut sw = block(0x100);
    let (bp, sp) = (pa(&mut b), pa(&mut sw));
    let cfg = |o: u64| bp.add(off::EXT_CFG_DATA + o);
    // De RP1: id, capability-lijst (status bit 4), MSI-X op 0x40 met 64
    // entries, de tabel in BAR2 op offset 0.
    dev::write32(cfg(0), 0x0001_1de4);
    dev::write32(cfg(4), 0x0010_0000);
    dev::write32(cfg(0x18), 0x101_0000);
    dev::write32(cfg(0x34), 0x40);
    dev::write32(cfg(0x40), 0x003f_0011);
    dev::write32(cfg(0x44), 2);
    let r = rc(Soc::Bcm2712, bp, sp);
    let bdf = driver_pcie::Bdf {
        bus: 1,
        dev: 0,
        func: 0,
    };
    let f = driver_pcie::probe(&r, bdf).unwrap();
    assert_eq!((f.vendor, f.device), (0x1de4, 1));
    assert_eq!(dev::read32(bp.add(off::EXT_CFG_INDEX)), 1 << 20, "bus 1");
    let m = f.msix(&r).unwrap();
    assert_eq!((m.cap, m.size), (0x40, 64));
    assert_eq!(f.msix_table_addr(&r, &m), Some(0x101_0000));
    // Een halfwoord raakt alleen zijn helft.
    r.write16(bdf, 0x42, 0x8000);
    assert_eq!(dev::read32(cfg(0x40)), 0x8000_0011);
}

/// L1 over de echte weg: de capability van de root-poort op 0xac, die van de
/// endpoint achter het EXT_CFG-venster. De proef wekt acht keer na 1 ms, telt
/// de recoveries, en ziet een endpoint die niet meer antwoordt.
#[test]
fn l1_is_set_on_both_ends_and_tried() {
    let mut b = block(MMIO_SIZE);
    let mut sw = block(0x100);
    let (bp, sp) = (pa(&mut b), pa(&mut sw));
    let r = pcie1(bp, sp);
    let ep = off::EXT_CFG_DATA;
    assert_eq!(r.l1(), None, "nothing there");
    for (at, id, cap) in [(0, 0x2712_14e4, 0xac), (ep, 0xa808_144d, 0x70)] {
        let w = |o: u64, v| dev::write32(bp.add(at + o), v);
        w(0, id);
        w(4, 1 << 20);
        w(0x34, cap);
        w(u64::from(cap), 0x10);
        w(u64::from(cap) + 4, 7 << 9);
        w(u64::from(cap) + 0xc, (1 << 11) | (6 << 15));
        w(u64::from(cap) + 0x10, 0x1042_0040);
    }
    dev::write32(bp.add(off::PL_LTSSM_STATS_CNT), 0x0007_0008);
    let t0 = NOW.load(SeqCst);
    let l = r.l1().unwrap();
    assert!(NOW.load(SeqCst) - t0 >= 8_000_000, "eight pauses of 1 ms");
    assert_eq!((l.on, l.alive, l.recoveries), (Ok(()), true, 8));
    assert!(l.up.l1() && l.down.l1());
    assert_eq!(dev::read32(bp.add(0xbc)), 0x1042_0042);
    assert_eq!(dev::read32(bp.add(ep + 0x80)), 0x1042_0042);
    assert_eq!(dev::read32(bp.add(off::PL_STATS_CTRL)), 1);
    let line = l.to_string();
    assert!(
        line.starts_with("ASPM L1 on: root 00:00.0 LNKCTL 0x0042")
            && line.ends_with("8 link recoveries in 8 rounds"),
        "{line}"
    );
    // Zonder L1 aan de overkant blijft hij uit, en de regel zegt waarom.
    dev::write32(bp.add(ep + 0x7c), 0);
    let line = r.l1().unwrap().to_string();
    assert!(
        line.starts_with("ASPM L1 off, one of the ends does not support it"),
        "{line}"
    );
}
