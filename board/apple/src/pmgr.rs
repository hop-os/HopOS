//! De power-manager: blokken aan- en uitzetten, en de tunables die de
//! firmware in de boom achterliet.
//!
//! Op elk ander HopOS-board zette de firmware al aan wat wij nodig hebben.
//! Op Apple silicon niet: iBoot laat de PCIe-controller uit, en wie hem wil,
//! zet zelf zijn power-domein aan. Zolang m1n1 ertussen zat deed híj dat
//! (`pmgr_adt_power_enable`, `src/pmgr.c`); dit is dezelfde mechaniek uit
//! dezelfde bron, de ADT.
//!
//! De boom draagt drie dingen: `/arm-io/<blok>` heeft een
//! `clock-gates`-lijst met device-ID's; `/arm-io/pmgr` heeft een
//! `devices`-tabel die elk ID vertaalt naar (registerbank, offset, ouders);
//! en `ps-regs` zegt waar die banken liggen. t8132 gebruikt ps-regs met
//! u16-ID's (GEMETEN 29-08: de boot meldde "ps-regs, u16 ids"). De M6
//! (t8152) heeft geen `ps-regs` maar `ps-groups` (m1n1 `pmgr_init`, commit
//! 23077748): dan wijst een record met een groep en een offset van 24 bits
//! (bytes 16..20) in plaats van een bank-index en een offset in achtvouden.
//! u8-ID's van andere generaties staan hier niet.

use cpu::idle::now;
use dev::Pa;
use fw::adt::{Adt, Chain, Node};

const AUTO_ENABLE: u32 = 1 << 28;
const WAS_CLK_GATED: u32 = 1 << 9;
const WAS_PWR_GATED: u32 = 1 << 8;
const PS_TARGET: u32 = 0xf;
/// De stand "actief".
pub const PS_ACTIVE: u32 = 0xf;
const FLAG_VIRTUAL: u8 = 0x10;
const DEV_DISABLE: u32 = 1 << 10;
const RESET: u32 = 1 << 31;

/// Eén record in de `devices`-tabel: 48 bytes (m1n1 `struct pmgr_device`,
/// packed).
const REC: usize = 48;
const OFF_FLAGS: usize = 0;
const OFF_PARENTS: usize = 4;
const OFF_ADDR: usize = 10;
const OFF_PSIDX: usize = 11;
/// `group_and_offset` (m1n1): offset in bits 23:0, groep in 31:24.
const OFF_GROUP: usize = 16;
const OFF_ID: usize = 26;
const OFF_NAME: usize = 32;
/// m1n1 `PMGR_DIE_OFFSET`.
const DIE_STEP: u64 = 0x20_0000_0000;

const _: () = assert!(OFF_NAME + 16 == REC);

/// Zo diep volgt `set_mode` de ouders (een kring in de tabel mag niet
/// eindeloos lopen).
const MAX_DEPTH: u32 = 16;

/// De wachttijd op een standwissel.
const POLL_NS: u64 = 10_000_000;

fn le16(b: &[u8], o: usize) -> u16 {
    b.get(o..o + 2)
        .map_or(0, |w| u16::from_le_bytes([w[0], w[1]]))
}

fn le32(b: &[u8], o: usize) -> u32 {
    b.get(o..o + 4)
        .map_or(0, |w| u32::from_le_bytes([w[0], w[1], w[2], w[3]]))
}

/// De uitgepakte tabel; alle slices wijzen in de ADT zelf.
pub(crate) struct Pmgr<'a> {
    t: Adt<'a>,
    chain: Chain,
    ps: &'a [u8],
    devs: &'a [u8],
    /// `ps-groups` in plaats van `ps-regs`.
    groups: bool,
}

impl<'a> Pmgr<'a> {
    /// Leest de tabel uit de boom.
    pub(crate) fn open(t: Adt<'a>) -> Option<Self> {
        let chain = t.trace(crate::fwinfo::pmgr_path())?;
        let n = chain.node();
        let regs = t.prop(n, "ps-regs").filter(|p| !p.is_empty());
        let (ps, groups) = match regs {
            Some(p) => (p, false),
            None => (t.prop(n, "ps-groups").filter(|p| !p.is_empty())?, true),
        };
        let devs = t.prop(n, "devices").filter(|d| d.len() >= 2 * REC)?;
        Some(Self {
            t,
            chain,
            ps,
            devs,
            groups,
        })
    }

    fn rec(&self, i: usize) -> Option<&'a [u8]> {
        self.devs.get(i * REC..(i + 1) * REC)
    }

    fn records(&self) -> impl Iterator<Item = &'a [u8]> + '_ {
        (0..self.devs.len() / REC).filter_map(|i| self.rec(i))
    }

    /// Het adres van registerbank `idx`.
    fn psreg(&self, idx: usize) -> Option<u64> {
        let e = self.ps.get(idx * 12..idx * 12 + 12)?;
        let (reg, off) = (le32(e, 0), le32(e, 4));
        let (base, _) = self.t.reg_at(&self.chain, reg as usize)?;
        Some(base + u64::from(off))
    }

    /// Het statusregister van een record op een die.
    fn addr(&self, die: u64, r: &[u8]) -> Option<u64> {
        let (idx, off) = if self.groups {
            group_and_offset(le32(r, OFF_GROUP))
        } else {
            (
                usize::from(*r.get(OFF_PSIDX)?),
                u64::from(*r.get(OFF_ADDR)?) << 3,
            )
        };
        Some(self.psreg(idx)? + die * DIE_STEP + off)
    }

    /// Zet de devices met deze namen aan, ouders eerst (m1n1
    /// `pmgr_power_on` op naam). Voor een blok zonder `clock-gates`: de
    /// apcie van de M6 heeft een lege lijst, en zijn domeinen staan in de
    /// tabel als `APCIE_*`. Geeft het aantal namen dat aanging.
    pub(crate) fn power_on_named(&self, names: &[&str]) -> usize {
        names
            .iter()
            .filter(|n| {
                self.records()
                    .find(|r| name_of(r) == n.as_bytes())
                    .is_some_and(|r| self.set_mode(0, le16(r, OFF_ID), PS_ACTIVE, 0))
            })
            .count()
    }

    fn find(&self, id: u16) -> Option<&'a [u8]> {
        self.records().find(|r| le16(r, OFF_ID) == id)
    }

    fn is_virtual(r: &[u8]) -> bool {
        r.get(OFF_FLAGS).is_some_and(|f| f & FLAG_VIRTUAL != 0)
    }

    /// Eén device in stand `mode`, ouders eerst bij aanzetten en laatst bij
    /// uitzetten. Virtuele devices hebben geen register.
    fn set_mode(&self, die: u64, id: u16, mode: u32, depth: u32) -> bool {
        // De M6 (ADT 29-11): APCIE_GP_AUS5 heeft elf generaties boven zich,
        // de meeste virtueel (AFISOCNI, AFINS, PIOGW, ...); bij 8 stopte dit
        // stil en ging geen enkel APCIE-domein aan.
        if id == 0 {
            return false;
        }
        if depth > MAX_DEPTH {
            cpu::println!("pmgr: device id {id} is deeper than {MAX_DEPTH} parents, stopping");
            return false;
        }
        let Some(r) = self.find(id) else {
            cpu::println!("pmgr: device id {id} is not in the table");
            return false;
        };
        let real = !Self::is_virtual(r);
        if mode == 0 && real && !self.state(die, r, mode) {
            return false;
        }
        for p in [le16(r, OFF_PARENTS), le16(r, OFF_PARENTS + 2)] {
            if p != 0 && !self.set_mode(die, p, mode, depth + 1) {
                return false;
            }
        }
        if mode != 0 && real && !self.state(die, r, mode) {
            return false;
        }
        true
    }

    /// [`set_state`] op het register van record `r`, met een regel als het
    /// blok de stand niet meldt (welk device, waar, wat het leest).
    fn state(&self, die: u64, r: &[u8], mode: u32) -> bool {
        let Some(a) = self.addr(die, r) else {
            cpu::println!(
                "pmgr: {} has no register (group/bank out of range)",
                core::str::from_utf8(name_of(r)).unwrap_or("?")
            );
            return false;
        };
        let ok = set_state(a, mode);
        if !ok {
            cpu::println!(
                "pmgr: {} at {a:#x} did not reach state {mode:#x}: reads {:#x}",
                core::str::from_utf8(name_of(r)).unwrap_or("?"),
                dev::read32(Pa(a))
            );
        }
        ok
    }

    /// Zet het power-domein van node `n` aan (`clock-gates`), met zijn
    /// ouders. Geeft het aantal devices dat aanging.
    pub(crate) fn power_on(&self, n: Node) -> usize {
        let Some(gates) = self.t.prop(n, "clock-gates") else {
            return 0;
        };
        (0..gates.len() / 4)
            .map(|i| le32(gates, 4 * i))
            .filter(|&v| self.set_mode(u64::from(v >> 28), v as u16, PS_ACTIVE, 0))
            .count()
    }

    /// Reset de devices met deze namen: uit, reset aan, even wachten, en in
    /// omgekeerde volgorde terug. OP NAAM, niet via `clock-gates`:
    /// `/arm-io/ans` HEEFT die eigenschap niet (GEMETEN 30-08), en m1n1 doet
    /// het daarom ook op naam. Op de M4 heet het tweede domein **ANS-V**
    /// (GEMETEN 30-08: `ANS ps=0x380700538`, `ANS-V ps=0x380700000`); de
    /// m1n1-namen alleen raakten er één.
    pub(crate) fn reset_named(&self, names: &[&str]) -> usize {
        let mut done = 0;
        for r in self.records() {
            let name = name_of(r);
            if !names.iter().any(|n| n.as_bytes() == name) || Self::is_virtual(r) {
                continue;
            }
            let Some(a) = self.addr(0, r).map(Pa) else {
                continue;
            };
            // Wat uit staat, resetten we niet (m1n1 weigert het ook).
            if (dev::read32(a) >> 4) & 0xf != PS_ACTIVE {
                continue;
            }
            dev::write32(a, dev::read32(a) | DEV_DISABLE);
            dev::write32(a, dev::read32(a) | RESET);
            dev::delay(now, 10_000);
            dev::write32(a, dev::read32(a) & !RESET);
            dev::write32(a, dev::read32(a) & !DEV_DISABLE);
            done += 1;
        }
        done
    }
}

/// De naam van een record, tot de eerste NUL.
fn name_of(r: &[u8]) -> &[u8] {
    let name = r.get(OFF_NAME..OFF_NAME + 16).unwrap_or_default();
    let len = name.iter().position(|&c| c == 0).unwrap_or(name.len());
    name.get(..len).unwrap_or_default()
}

/// m1n1 `group_and_offset`: (groep, offset in bytes).
const fn group_and_offset(v: u32) -> (usize, u64) {
    ((v >> 24) as usize, (v & 0xff_ffff) as u64)
}

/// Schrijft de gewenste stand en wacht tot het blok hem MELDT: de
/// terugmelding staat in een ander veld (PS_ACTUAL, 7:4) dan het doel.
fn set_state(a: u64, mode: u32) -> bool {
    let a = Pa(a);
    let v = dev::read32(a) & !(AUTO_ENABLE | WAS_CLK_GATED | WAS_PWR_GATED | PS_TARGET);
    dev::write32(a, v | mode);
    dev::poll_until(now, POLL_NS, || (dev::read32(a) >> 4) & 0xf == mode)
}

/// Past de tunables `prop` van node `n` toe op `base`: 24 bytes per regel
/// (m1n1 `struct tunable_local`: offset u32, breedte u32, masker u64,
/// waarde u64). Ze staan in de boom omdat ze per silicium-revisie
/// verschillen. Geeft het aantal regels, of `None` als de lijst er niet is
/// (geen fout: niet elke revisie heeft elke lijst).
pub(crate) fn tunables(t: &Adt<'_>, n: Node, prop: &str, base: u64) -> Option<usize> {
    const LINE: usize = 24;
    let v = t
        .prop(n, prop)
        .filter(|v| !v.is_empty() && v.len() % LINE == 0)?;
    let mut count = 0;
    for r in v.chunks_exact(LINE) {
        let off = u64::from(le32(r, 0));
        let width = le32(r, 4);
        let mask = u64::from(le32(r, 8)) | u64::from(le32(r, 12)) << 32;
        let val = u64::from(le32(r, 16)) | u64::from(le32(r, 20)) << 32;
        let a = Pa(base + off);
        match width {
            1 => dev::write8(a, (dev::read8(a) & !(mask as u8)) | val as u8),
            2 => dev::write16(a, (dev::read16(a) & !(mask as u16)) | val as u16),
            4 => dev::write32(a, (dev::read32(a) & !(mask as u32)) | val as u32),
            8 => dev::write64(a, (dev::read64(a) & !mask) | val),
            _ => continue,
        }
        count += 1;
    }
    Some(count)
}

/// Reset de opslag-coprocessor ("ANS", "ANS2", "ANS-V"). Geeft het aantal
/// geresette domeinen (0 = geen tabel of niets actief).
pub fn reset_ans() -> usize {
    crate::fwinfo::adt()
        .and_then(Pmgr::open)
        .map_or(0, |p| p.reset_named(&["ANS", "ANS2", "ANS-V"]))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn group_and_offset_like_m1n1() {
        // De M6 (ADT 29-11): APCIE_GP in groep 0 op +0x8c0, PCPU_0 op
        // +0x100 van pmgr-child reg[0] (0x3_0070_0000).
        assert_eq!(group_and_offset(0x0000_08c0), (0, 0x8c0));
        assert_eq!(group_and_offset(0x0200_1680), (2, 0x1680));
        let mut r = [0u8; REC];
        r[OFF_NAME..OFF_NAME + 8].copy_from_slice(b"APCIE_GP");
        assert_eq!(name_of(&r), b"APCIE_GP");
    }

    #[test]
    fn tunables_apply_mask_and_value() {
        // Een registerblok van 64 bytes en een lijst van twee regels, via een
        // echte ADT-node.
        let mut regs = vec![0xffu8; 64];
        let base = regs.as_mut_ptr() as u64;
        let mut line = Vec::new();
        for (off, width, mask, val) in [(0u32, 4u32, 0xf0u64, 0x30u64), (8, 1, 0x0f, 0x05)] {
            line.extend(off.to_le_bytes());
            line.extend(width.to_le_bytes());
            line.extend(mask.to_le_bytes());
            line.extend(val.to_le_bytes());
        }
        let mut blob = Vec::new();
        blob.extend(2u32.to_le_bytes());
        blob.extend(0u32.to_le_bytes());
        for (k, v) in [("name", b"device-tree\0".to_vec()), ("t", line)] {
            let mut nb = [0u8; 32];
            nb[..k.len()].copy_from_slice(k.as_bytes());
            blob.extend(nb);
            blob.extend((v.len() as u32).to_le_bytes());
            blob.extend(&v);
            while blob.len() % 4 != 0 {
                blob.push(0);
            }
        }
        let t = Adt::new(&blob).unwrap();
        assert_eq!(tunables(&t, Node::ROOT, "t", base), Some(2));
        assert_eq!(
            u32::from_le_bytes(regs[0..4].try_into().unwrap()),
            0xffff_ff3f
        );
        assert_eq!(regs[8], 0xf5);
        assert_eq!(tunables(&t, Node::ROOT, "absent", base), None);
        assert_eq!(reset_ans(), 0);
    }
}
