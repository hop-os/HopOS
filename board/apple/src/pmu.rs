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
//! De vlaggen staan in de "legacy scratchpad" van de primaire PMU (ADT
//! `info-leg_scrpad`, 0xf800 op de M4 en de M6; SID uit `reg`) achter zijn
//! SPMI-controller. Welke dat is, zegt de ADT zoals aura hem leest
//! (`kboot.c` `dt_set_t8132_lifecycle`): de bus onder `/arm-io` met een
//! kind `pmu,spmi` (of `pmu,d2422`, `pmu,d2449`) en `is-primary = 1`. De
//! controller verschilt per chip (aurora `spmi-apple-controller.c`): gen 1
//! op de M4 (`apple,t8103-spmi`: status +0x0, commando +0x4, antwoord +0x8,
//! RX leeg = bit 24), gen 4 op de M6 (`apple,t8142-spmi`: +0x200, +0x210,
//! +0x220, bit 30). Eén byte op een 16-bit adres is een "extended
//! long"-commando: EXT_READL 0x38, EXT_WRITEL 0x30, met de lengte-1 in de
//! lage bits.

use crate::fwinfo;
use cpu::println;
use dev::Pa;

/// De registers van een SPMI-controller-generatie.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Gen {
    status: u64,
    cmd: u64,
    reply: u64,
    rx_empty: u32,
}

/// `apple_spmi_gen1` (t8103 tot en met de M4).
pub const GEN1: Gen = Gen {
    status: 0x0,
    cmd: 0x4,
    reply: 0x8,
    rx_empty: 1 << 24,
};

/// `apple_spmi_gen4` (t8142, de M6).
pub const GEN4: Gen = Gen {
    status: 0x200,
    cmd: 0x210,
    reply: 0x220,
    rx_empty: 1 << 30,
};

/// De scratchpad als de PMU geen `info-leg_scrpad` draagt (aurora's vaste
/// cellen op 0xf801/0xf802, M4 en M6).
const SCRATCH: u16 = 0xf800;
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
    g: Gen,
}

const fn command(opc: u8, sid: u8, param: u16) -> u32 {
    opc as u32 | (sid as u32) << 8 | (param as u32) << 16 | 1 << 15
}

impl Spmi {
    fn empty(&self) -> bool {
        dev::read32(self.base.add(self.g.status)) & self.g.rx_empty != 0
    }

    /// Wat er van een vorige uitwisseling nog in de antwoord-FIFO staat
    /// (aurora `apple_spmi_gen4_recover`).
    fn drain(&self) {
        for _ in 0..64 {
            if self.empty() {
                return;
            }
            let _ = dev::read32(self.base.add(self.g.reply));
        }
    }

    /// Het antwoordwoord van `opc`, als het van deze slave komt.
    fn reply(&self, opc: u8) -> Option<u32> {
        if !dev::poll_until(cpu::idle::now, WAIT_NS, || !self.empty()) {
            return None;
        }
        let r = dev::read32(self.base.add(self.g.reply));
        (r & 0xff == u32::from(opc) && (r >> 8) & 0x7f == u32::from(self.sid)).then_some(r)
    }

    fn read8(&self, addr: u16) -> Option<u8> {
        self.drain();
        dev::write32(
            self.base.add(self.g.cmd),
            command(EXT_READL, self.sid, addr),
        );
        let r = self.reply(EXT_READL)?;
        // Eén dataframe: zijn pariteitsbit moet staan.
        if (r >> 16) & 1 == 0 || self.empty() {
            return None;
        }
        Some(dev::read32(self.base.add(self.g.reply)) as u8)
    }

    fn write8(&self, addr: u16, v: u8) -> bool {
        self.drain();
        dev::write32(
            self.base.add(self.g.cmd),
            command(EXT_WRITEL, self.sid, addr),
        );
        dev::write32(self.base.add(self.g.cmd), u32::from(v));
        self.reply(EXT_WRITEL).is_some_and(|r| r & REPLY_ACK != 0)
    }
}

/// De primaire PMU van deze boot uit de ADT (aura `dt_set_t8132_lifecycle`):
/// de controller, de SID en de legacy scratchpad.
fn pmic(g: Gen) -> Option<(Spmi, u16, &'static str)> {
    let t = fwinfo::adt()?;
    let io = t.path("/arm-io")?;
    for bus in t.children(io) {
        let name = t.name(bus).unwrap_or("");
        if !name.starts_with("nub-spmi") && !name.starts_with("spmi") {
            continue;
        }
        for dev in t.children(bus) {
            let pmu = ["pmu,spmi", "pmu,d2422", "pmu,d2449"]
                .iter()
                .any(|c| fwinfo::compatible(&t, dev, c));
            if !pmu || t.u32(dev, "is-primary") != Some(1) {
                continue;
            }
            let sid = t.u32(dev, "reg").and_then(|r| u8::try_from(r).ok())?;
            if sid > 0xf {
                return None;
            }
            let scr = t
                .u32(dev, "info-leg_scrpad")
                .and_then(|v| u16::try_from(v).ok())
                .unwrap_or(SCRATCH);
            let mut path = [0u8; 48];
            let p = join("/arm-io/", name, &mut path)?;
            let (base, _) = t.reg(p, 0)?;
            // Een controller die er niet is (of uit staat) geeft een abort,
            // geen antwoord: één bewaakte lees eerst.
            cpu::vectors::guarded_read32(base + g.status)?;
            return Some((
                Spmi {
                    base: Pa(base),
                    sid,
                    g,
                },
                scr,
                name,
            ));
        }
    }
    None
}

/// `a` en `b` aan elkaar in `buf`, als `&str`.
fn join<'b>(a: &str, b: &str, buf: &'b mut [u8; 48]) -> Option<&'b str> {
    let n = a.len() + b.len();
    buf.get_mut(..a.len())?.copy_from_slice(a.as_bytes());
    buf.get_mut(a.len()..n)?.copy_from_slice(b.as_bytes());
    core::str::from_utf8(buf.get(..n)?).ok()
}

/// Meldt aan iBoot dat deze boot gelukt is: `boot_stage` = 0x30, en de
/// tellers op nul als er iets in stond. Eén regel, ook als het niet lukt.
pub(crate) fn mark_started() {
    let Some(g) = crate::chip::CHIP.pmu else {
        return;
    };
    let Some((s, scr, bus)) = pmic(g) else {
        println!("pmu: no primary SPMI PMU in the ADT, boot flags untouched HOPOS_APPLE_PMU_NONE");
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
        "pmu: boot_stage {stage:02x?} -> {:02x?}, boot errors {:?} panics {:?} -> {:02x?} ({bus} sid {:#x} at {:#x}) {}",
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
