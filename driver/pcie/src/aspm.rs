//! ASPM L1 op één link: een link die even niets te doen heeft, zet zijn PHY
//! aan beide kanten stil en komt bij het eerste pakket vanzelf terug.
//!
//! De regels zijn die van de spec (PCIe r5.0 §5.4.1.3 en §7.5.3.7) en van
//! Linux (`drivers/pci/pcie/aspm.c`): alleen als beide einden L1 melden en
//! de langste van de twee exit-latencies past bij wat de endpoint verdraagt
//! (`pcie_aspm_check_latency`); aan begint bij de root-poort, uit bij de
//! endpoint (`pcie_config_aspm_link`).
//!
//! Niet hier: L0s, de L1-substates en clock power management, en Linux'
//! common-clock-bit met zijn retrain: die verandert alleen welke latencies
//! de einden melden.

use crate::{Bdf, CAP_PCIE, Config, Function};
use core::fmt;

// In de PCIe-capability (Linux `PCI_EXP_*`).
const DEVCAP: u16 = 0x04;
const LNKCAP: u16 = 0x0c;
const LNKCTL: u16 = 0x10;
/// LNKCAP: ASPM L1.
const LNKCAP_L1: u32 = 1 << 11;
/// LNKCTL: ASPM Control, en daarin L1.
const LNKCTL_ASPM: u16 = 3;
const LNKCTL_L1: u16 = 2;

/// Eén einde van een link, zoals zijn PCIe-capability het meldt.
#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub struct End {
    bdf: Bdf,
    cap: u16,
    /// Device Capabilities.
    pub devcap: u32,
    /// Link Capabilities.
    pub lnkcap: u32,
    /// Link Control.
    pub lnkctl: u16,
}

impl fmt::Display for End {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{} LNKCTL {:#06x} (LNKCAP {:#x}, DEVCAP {:#x})",
            self.bdf, self.lnkctl, self.lnkcap, self.devcap
        )
    }
}

/// Waarom L1 uit blijft.
#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub enum NoL1 {
    /// Een van de einden meldt geen L1.
    Unsupported,
    /// De link komt trager terug dan de endpoint verdraagt.
    TooSlow {
        /// De langste exit-latency van de twee einden.
        exit_us: u32,
        /// Wat de endpoint verdraagt.
        accept_us: u32,
    },
}

impl fmt::Display for NoL1 {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unsupported => f.write_str("one of the ends does not support it"),
            Self::TooSlow { exit_us, accept_us } => write!(
                f,
                "exit takes up to {exit_us} us, the endpoint accepts {accept_us} us"
            ),
        }
    }
}

impl End {
    /// Leest het einde `f`; `None` zonder PCIe-capability.
    pub fn read<C: Config + ?Sized>(c: &C, f: &Function) -> Option<Self> {
        let cap = f.find_cap(c, CAP_PCIE)?;
        Some(Self {
            bdf: f.bdf,
            cap,
            devcap: c.read32(f.bdf, cap + DEVCAP),
            lnkcap: c.read32(f.bdf, cap + LNKCAP),
            lnkctl: c.read16(f.bdf, cap + LNKCTL),
        })
    }

    /// Staat L1 hier aan?
    #[must_use]
    pub const fn l1(&self) -> bool {
        self.lnkctl & LNKCTL_ASPM == LNKCTL_L1
    }

    /// De exit-latency van L1 (LNKCAP [17:15]): 1, 2, 4 tot 64 µs; de
    /// laatste code is "meer dan 64".
    const fn exit_us(&self) -> u32 {
        match (self.lnkcap >> 15) & 7 {
            7 => 65,
            e => 1 << e,
        }
    }

    /// Wat een endpoint verdraagt (DEVCAP [11:9]): dezelfde stappen, en de
    /// laatste code is "geen grens".
    const fn accept_us(&self) -> u32 {
        match (self.devcap >> 9) & 7 {
            7 => u32::MAX,
            e => 1 << e,
        }
    }

    /// Zet het ASPM-veld; een woord, want naast LNKCTL liggen de
    /// RW1C-bits van LNKSTA.
    fn set<C: Config + ?Sized>(&mut self, c: &C, aspm: u16) {
        self.lnkctl = (c.read16(self.bdf, self.cap + LNKCTL) & !LNKCTL_ASPM) | aspm;
        c.write16(self.bdf, self.cap + LNKCTL, self.lnkctl);
        self.lnkctl = c.read16(self.bdf, self.cap + LNKCTL);
    }
}

/// Zet L1 aan op de link tussen root-poort `up` en endpoint `down`, of zegt
/// waarom niet; dan staat ASPM aan beide kanten uit.
pub fn l1_on<C: Config + ?Sized>(c: &C, up: &mut End, down: &mut End) -> Result<(), NoL1> {
    l1_off(c, up, down);
    if up.lnkcap & down.lnkcap & LNKCAP_L1 == 0 {
        return Err(NoL1::Unsupported);
    }
    let (exit_us, accept_us) = (up.exit_us().max(down.exit_us()), down.accept_us());
    if exit_us > accept_us {
        return Err(NoL1::TooSlow { exit_us, accept_us });
    }
    up.set(c, LNKCTL_L1);
    down.set(c, LNKCTL_L1);
    Ok(())
}

/// Zet ASPM uit, de endpoint eerst.
pub fn l1_off<C: Config + ?Sized>(c: &C, up: &mut End, down: &mut End) {
    down.set(c, 0);
    up.set(c, 0);
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::vec::Vec;

    /// De twee einden van een link, elk met alleen een PCIe-capability op
    /// 0x40, en elke schrijf in volgorde.
    struct Pair {
        regs: RefCell<[[u32; 32]; 2]>,
        writes: RefCell<Vec<(u8, u16, u16)>>,
    }

    impl Pair {
        fn new(up_cap: u32, down_cap: u32, down_dev: u32) -> Self {
            let mut r = [[0; 32]; 2];
            for (i, r) in r.iter_mut().enumerate() {
                r[0] = 0x2712_14e4;
                r[1] = 1 << 20;
                r[0x34 / 4] = 0x40;
                r[0x40 / 4] = u32::from(CAP_PCIE);
                r[0x44 / 4] = [0, down_dev][i];
                r[0x4c / 4] = [up_cap, down_cap][i];
                // Common clock en RCB staan al, en LNKSTA is niet nul.
                r[0x50 / 4] = 0x1042_0048;
            }
            Self {
                regs: RefCell::new(r),
                writes: RefCell::default(),
            }
        }

        fn ends(&self) -> (End, End) {
            let at = |bus| {
                let f = crate::probe(self, Bdf::new(bus, 0, 0).unwrap()).unwrap();
                End::read(self, &f).unwrap()
            };
            (at(0), at(1))
        }

        fn lnkctl(&self) -> [u32; 2] {
            self.regs.borrow().map(|r| r[0x50 / 4])
        }
    }

    impl Config for Pair {
        fn read32(&self, bdf: Bdf, off: u16) -> u32 {
            self.regs.borrow()[usize::from(bdf.bus)][usize::from(off / 4)]
        }
        fn write32(&self, _: Bdf, _: u16, _: u32) {
            panic!("a dword write clears the RW1C bits of LNKSTA");
        }
        fn write16(&self, bdf: Bdf, off: u16, v: u16) {
            assert_eq!(off, 0x50, "only LNKCTL");
            self.writes.borrow_mut().push((bdf.bus, off, v & 3));
            let r = &mut self.regs.borrow_mut()[usize::from(bdf.bus)][usize::from(off / 4)];
            *r = (*r & 0xffff_0000) | u32::from(v);
        }
    }

    /// L1 gemeld, met exit-latency-code `el`.
    const fn cap(el: u32) -> u32 {
        LNKCAP_L1 | (el << 15) | 0x42
    }

    #[test]
    fn l1_goes_on_from_the_root_and_off_from_the_endpoint() {
        // 8 µs tegen 32 µs, en de endpoint verdraagt er 64.
        let p = Pair::new(cap(3), cap(5), 6 << 9);
        let (mut up, mut down) = p.ends();
        assert_eq!(l1_on(&p, &mut up, &mut down), Ok(()));
        assert!(up.l1() && down.l1());
        // Alleen het ASPM-veld veranderde.
        assert_eq!(p.lnkctl(), [0x1042_004a; 2]);
        l1_off(&p, &mut up, &mut down);
        assert!(!up.l1() && !down.l1());
        let order: Vec<(u8, u16)> = p.writes.borrow().iter().map(|w| (w.0, w.2)).collect();
        assert_eq!(order, [(1, 0), (0, 0), (0, 2), (1, 2), (1, 0), (0, 0)]);
    }

    #[test]
    fn l1_stays_off_when_an_end_lacks_it_or_wakes_too_slowly() {
        let slow = |exit_us, accept_us| Err(NoL1::TooSlow { exit_us, accept_us });
        for (up_cap, down_cap, dev, want) in [
            (cap(0) & !LNKCAP_L1, cap(0), 7, Err(NoL1::Unsupported)),
            (cap(0), cap(0) & !LNKCAP_L1, 7, Err(NoL1::Unsupported)),
            // De langste van de twee telt, en gelijk is goed genoeg.
            (cap(2), cap(6), 6, Ok(())),
            (cap(6), cap(2), 5, slow(64, 32)),
            (cap(7), cap(0), 6, slow(65, 64)),
            (cap(7), cap(7), 7, Ok(())),
        ] {
            let p = Pair::new(up_cap, down_cap, dev << 9);
            // Wat een vorige eigenaar liet staan, gaat hoe dan ook uit.
            for r in p.regs.borrow_mut().iter_mut() {
                r[0x50 / 4] |= 3;
            }
            let (mut up, mut down) = p.ends();
            assert_eq!(l1_on(&p, &mut up, &mut down), want);
            let on = if want.is_ok() {
                0x1042_004a
            } else {
                0x1042_0048
            };
            assert_eq!(p.lnkctl(), [on; 2]);
        }
    }
}
