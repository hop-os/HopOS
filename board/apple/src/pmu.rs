//! De boot-vlaggen van iBoot in de PMIC, zoals macOS en Linux ze zetten
//! (aurora linux `drivers/power/reset/macsmc-reboot.c`,
//! `t8152-j873g.dts` `pmic@e`): een kern die draait, zet `boot_stage` op
//! 0x30 ("kernel started") en de tellers `boot_error_count` en
//! `panic_count` terug op nul.
//!
//! Waarom: zonder dat telt iBoot elke boot van ons als mislukt, en na een
//! paar daarvan (de M6, 29-11, vooral na herstarts vlak na een crash) start
//! hij macOS in plaats van ons image, en blijft dat doen tot iemand de
//! opstartschijf terugzet. macOS ruimt die kruimels zelf op; wij nu ook.
//!
//! De vlaggen staan in de "legacy scratchpad" van `pmu-main` (ADT
//! `info-leg_scrpad` = 0xf800, SID uit `reg`) achter de SPMI-controller
//! `/arm-io/nub-spmi0`. Die is op de M6 gen 4 (aurora
//! `spmi-apple-controller.c` `apple_spmi_gen4`): status +0x200, commando
//! +0x210, antwoord +0x220, RX leeg = bit 30. Eén byte op een 16-bit adres
//! is een "extended long"-commando: EXT_READL 0x38, EXT_WRITEL 0x30, met de
//! lengte-1 in de lage bits.

use crate::fwinfo;
use cpu::println;
use dev::Pa;

const STATUS: u64 = 0x200;
const CMD: u64 = 0x210;
const REPLY: u64 = 0x220;
const RX_EMPTY: u32 = 1 << 30;
const EXT_WRITEL: u8 = 0x30;
const EXT_READL: u8 = 0x38;
/// Het ACK-bit van een antwoord, en de pariteit per dataframe [31:16].
const REPLY_ACK: u32 = 1 << 15;
/// aurora `REG_POLL_TIMEOUT_US`: 50 ms.
const WAIT_NS: u64 = 50_000_000;

/// `boot_stage` (byte 1 van de scratchpad) en de byte met
/// `boot_error_count` [3:0] en `panic_count` [7:4] (byte 2).
const BOOT_STAGE: u16 = 1;
const COUNTS: u16 = 2;
/// `BOOT_STAGE_KERNEL_STARTED`.
const KERNEL_STARTED: u8 = 0x30;

/// Eén SPMI-slave achter een gen4-controller.
struct Spmi {
    base: Pa,
    sid: u8,
}

const fn command(opc: u8, sid: u8, param: u16) -> u32 {
    opc as u32 | (sid as u32) << 8 | (param as u32) << 16 | 1 << 15
}

impl Spmi {
    fn empty(&self) -> bool {
        dev::read32(self.base.add(STATUS)) & RX_EMPTY != 0
    }

    /// Wat er van een vorige uitwisseling nog in de antwoord-FIFO staat
    /// (aurora `apple_spmi_gen4_recover`).
    fn drain(&self) {
        for _ in 0..64 {
            if self.empty() {
                return;
            }
            let _ = dev::read32(self.base.add(REPLY));
        }
    }

    /// Het antwoordwoord van `opc`, als het van deze slave komt.
    fn reply(&self, opc: u8) -> Option<u32> {
        if !dev::poll_until(cpu::idle::now, WAIT_NS, || !self.empty()) {
            return None;
        }
        let r = dev::read32(self.base.add(REPLY));
        (r & 0xff == u32::from(opc) && (r >> 8) & 0x7f == u32::from(self.sid)).then_some(r)
    }

    fn read8(&self, addr: u16) -> Option<u8> {
        self.drain();
        dev::write32(self.base.add(CMD), command(EXT_READL, self.sid, addr));
        let r = self.reply(EXT_READL)?;
        // Eén dataframe: zijn pariteitsbit moet staan.
        if (r >> 16) & 1 == 0 || self.empty() {
            return None;
        }
        Some(dev::read32(self.base.add(REPLY)) as u8)
    }

    fn write8(&self, addr: u16, v: u8) -> bool {
        self.drain();
        dev::write32(self.base.add(CMD), command(EXT_WRITEL, self.sid, addr));
        dev::write32(self.base.add(CMD), u32::from(v));
        self.reply(EXT_WRITEL).is_some_and(|r| r & REPLY_ACK != 0)
    }
}

/// De PMIC van deze boot uit de ADT: de controller, de SID van
/// `pmu-main` en zijn legacy scratchpad.
fn pmic() -> Option<(Spmi, u16)> {
    let t = fwinfo::adt()?;
    let (base, _) = t.reg("/arm-io/nub-spmi0", 0)?;
    let pmu = t.path("/arm-io/nub-spmi0/pmu-main")?;
    let sid = t.prop(pmu, "reg")?.first().copied()?;
    let scr = u16::try_from(t.u32(pmu, "info-leg_scrpad")?).ok()?;
    // Een controller die er niet is (of uit staat) geeft een abort, geen
    // antwoord: één bewaakte lees eerst.
    cpu::vectors::guarded_read32(base + STATUS)?;
    Some((
        Spmi {
            base: Pa(base),
            sid,
        },
        scr,
    ))
}

/// Meldt aan iBoot dat deze boot gelukt is: `boot_stage` = 0x30, en de
/// tellers op nul als er iets in stond. Eén regel, ook als het niet lukt.
pub(crate) fn mark_started() {
    if !crate::chip::CHIP.pmu_flags {
        return;
    }
    let Some((s, scr)) = pmic() else {
        println!(
            "pmu: no nub-spmi0/pmu-main in the ADT, boot flags untouched HOPOS_APPLE_PMU_NONE"
        );
        return;
    };
    let (stage_a, counts_a) = (scr + BOOT_STAGE, scr + COUNTS);
    let stage = s.read8(stage_a);
    let counts = s.read8(counts_a);
    let wrote = s.write8(stage_a, KERNEL_STARTED);
    let cleared = match counts {
        Some(0) => true,
        Some(_) => s.write8(counts_a, 0),
        None => false,
    };
    let after = (s.read8(stage_a), s.read8(counts_a));
    let ok = wrote && cleared && after == (Some(KERNEL_STARTED), Some(0));
    println!(
        "pmu: boot_stage {stage:02x?} -> {:02x?}, boot errors {:?} panics {:?} -> {:02x?} (sid {:#x} at {:#x}) {}",
        after.0,
        counts.map(|c| c & 0xf),
        counts.map(|c| c >> 4),
        after.1,
        s.sid,
        scr,
        if ok {
            "HOPOS_APPLE_PMU_OK"
        } else {
            "HOPOS_APPLE_PMU_FAIL"
        }
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn commands_like_aurora() {
        // apple_spmi_pack_cmd(opc, sid, param): opc | sid << 8 | param << 16
        // | BIT(15); EXT_WRITEL met één byte naar 0xf801 op SID 0xe.
        assert_eq!(command(EXT_WRITEL, 0xe, 0xf801), 0xf801_8e30);
        assert_eq!(command(EXT_READL, 0xe, 0xf802), 0xf802_8e38);
    }
}
