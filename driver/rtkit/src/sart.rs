//! De SART: Apples adresfilter voor de ANS (de NVMe-coprocessor).
//!
//! Waar een PCIe-device achter een DART hangt (een IOMMU met
//! paginatabellen), staat voor de ANS een eenvoudiger zeef: zestien vensters
//! van (adres, grootte, vlaggen), en wat daarbuiten valt komt er niet door.
//! Een DMA van de coprocessor naar geheugen dat niet in een venster staat,
//! gebeurt gewoon niet, zonder foutmelding: het filter meldt niet wat het
//! tegenhoudt.
//!
//! De vensters die de firmware al zette laten we met rust: die horen bij
//! buffers die iBoot en de ANS-firmware onderling gebruiken, en een venster
//! overschrijven dat nog in gebruik is zet de coprocessor stil. Wij zoeken
//! een lege plek.
//!
//! Registerkaart: m1n1 `src/sart.c`, variant 3; dat is wat de ADT van de
//! mini meldt (`sart-version = 3`, node `sart-ans@85C50000`). De Rust-vorm
//! van `OLD/metal/board/apple/sart.go`.

use core::fmt;
use core::mem::{offset_of, size_of};
use dev::{Pa, Reg};

/// Het aantal vensters.
pub const ENTRIES: usize = 16;
/// De variant van de M1 tot de M4.
pub const VERSION: u32 = 3;
/// De variant van de M6 (`sart-version = 4`, aura `src/sart.c` SARTv4):
/// dezelfde drie velden per venster, PADDR en SIZE verder naar achteren.
pub const VERSION4: u32 = 4;

/// Het registerblok van SART v3: vlaggen (0 = leeg), fysiek adres >> 12 en
/// grootte >> 12, elk een rij van [`ENTRIES`].
#[repr(C)]
struct Regs {
    config: [Reg<u32>; ENTRIES],
    paddr: [Reg<u32>; ENTRIES],
    size: [Reg<u32>; ENTRIES],
}

const _: () = {
    assert!(offset_of!(Regs, config) == 0x00);
    assert!(offset_of!(Regs, paddr) == 0x40);
    assert!(offset_of!(Regs, size) == 0x80);
};

/// Waar PADDR en SIZE beginnen, per variant.
const fn layout(version: u32) -> Option<(u64, u64)> {
    match version {
        VERSION => Some((0x40, 0x80)),
        VERSION4 => Some((0x60, 0xc0)),
        _ => None,
    }
}

/// Hoeveel het board moet mappen (de grootste variant, v4).
pub const MMIO_LEN: u64 = 0xc0 + 4 * ENTRIES as u64;
const _: () = assert!(MMIO_LEN >= size_of::<Regs>() as u64);

const SHIFT: u32 = 12;
const GRAIN: u64 = 1 << SHIFT;
const ALLOW: u32 = 0xff;

/// Waarom er geen venster kwam.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Error {
    /// De ADT meldt een andere variant dan 3.
    Version(u32),
    /// Adres of maat niet op 4 KB, of maat nul.
    Unaligned {
        /// Het adres.
        pa: u64,
        /// De maat.
        size: u64,
    },
    /// Adres of maat past niet in de 32 bits van een register (>> 12).
    TooHigh {
        /// Het adres.
        pa: u64,
        /// De maat.
        size: u64,
    },
    /// Alle zestien vensters zijn bezet.
    Full {
        /// Het adres.
        pa: u64,
        /// De maat.
        size: u64,
    },
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match *self {
            Self::Version(v) => write!(
                f,
                "sart: version {v}, only {VERSION} and {VERSION4} are known"
            ),
            Self::Unaligned { pa, size } => {
                write!(f, "sart: window {size:#x} at {pa:#x} not on 4 KB")
            }
            Self::TooHigh { pa, size } => {
                write!(f, "sart: window {size:#x} at {pa:#x} beyond 44 bits")
            }
            Self::Full { pa, size } => write!(
                f,
                "sart: all {ENTRIES} windows taken, none for {size:#x} at {pa:#x}"
            ),
        }
    }
}

/// De SART van één coprocessor.
pub struct Sart {
    base: Pa,
    paddr: u64,
    size: u64,
}

impl Sart {
    /// Een SART op `base`, van variant `version` (ADT: `sart-version`).
    ///
    /// # Safety
    ///
    /// `base` is het SART-blok uit de ADT, gemapt als Device voor minstens
    /// [`MMIO_LEN`] bytes en voor altijd.
    pub unsafe fn new(base: Pa, version: u32) -> Result<Self, Error> {
        let Some((paddr, size)) = layout(version) else {
            return Err(Error::Version(version));
        };
        Ok(Self { base, paddr, size })
    }

    /// Het register van venster `i` in de rij op `row`.
    fn reg(&self, row: u64, i: usize) -> &'static Reg<u32> {
        // SAFETY: de voorwaarde van `new`: row + 4 * i < MMIO_LEN.
        unsafe { dev::regs(Pa(self.base.0 + row + 4 * i as u64)) }
    }

    /// Opent een venster voor de coprocessor op `[pa, pa + size)` en geeft
    /// de index.
    ///
    /// Staat precies dit venster er al (een vorige kern van ons: elke flip
    /// vraagt dezelfde regio opnieuw), dan is dat het antwoord. Anders
    /// vreet elke flip een entry en na zestien staat de opslag stil (gemeten
    /// 03-09, twaalf flips na de power-cycle).
    pub fn allow(&mut self, pa: Pa, size: u64) -> Result<usize, Error> {
        let e = (pa.0, size);
        if size == 0 || !pa.is_aligned(GRAIN) || !size.is_multiple_of(GRAIN) {
            return Err(Error::Unaligned { pa: e.0, size: e.1 });
        }
        let (Ok(p), Ok(s)) = (u32::try_from(pa.0 >> SHIFT), u32::try_from(size >> SHIFT)) else {
            return Err(Error::TooHigh { pa: e.0, size: e.1 });
        };
        let entries = || {
            (0..ENTRIES).map(|i| {
                (
                    i,
                    (
                        (self.reg(0, i), self.reg(self.paddr, i)),
                        self.reg(self.size, i),
                    ),
                )
            })
        };
        for (i, ((c, ep), es)) in entries() {
            if c.read() != 0 && ep.read() == p && es.read() == s {
                return Ok(i);
            }
        }
        for (i, ((c, ep), es)) in entries() {
            if c.read() != 0 {
                continue; // Van de firmware, of van een vorige kern.
            }
            ep.write(p);
            es.write(s);
            dev::mb();
            c.write(ALLOW);
            dev::mb();
            return Ok(i);
        }
        Err(Error::Full { pa: e.0, size: e.1 })
    }
}
