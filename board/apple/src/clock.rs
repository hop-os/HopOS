//! De klokknop van de Mac mini: de p-state per cluster in het DVFM-blok,
//! als [`driver_dvfs::Knob`] voor het klokbeleid van de kern
//! (`hopos/src/telemetry.rs`), zoals de mailbox-knop van de Pi's
//! (`board/raspi/src/clock.rs`).
//!
//! Afgekeken van Linux (`drivers/cpufreq/apple-soc-cpufreq.c`,
//! `apple_soc_cpufreq_set_target`): wacht tot BUSY (bit 31) van het
//! commando-register (CLUSTER_PSTATE, +0x20020) nul is, hoogstens 400 µs;
//! vervang PS1 (bits 4:0) en zet SET (bit 25); schrijf, en wacht daarna
//! niet. Elke cluster is een eigen klok. Er is geen "plafond waaronder de
//! APSC governt": tot 28-11 dacht de code dat, maar wat `pstate_tune` bij de
//! boot schrijft (m1n1's default 5/6) is de gevraagde p-state, en daar
//! bleef de node op staan (E 2172, P 2352 MHz).
//!
//! Twee standen voor beide clusters samen: vol is per cluster de hoogste
//! p-state uit `voltage-states` (begrensd door `hopos.mhz`), stil is de
//! laagste. Het commentaar van Linux: het register negeert "boost
//! limitations", dus de hardware kan lager leveren dan de topstate vraagt.
//!
//! Wat de knop niet weet: de temperatuur (de SMC meet hier alleen bij de
//! boot, `lib.rs`), en de throttle-registers van de M4-familie (die van
//! m1n1 bestaan op de t8132 niet, `wdt.rs`). `hopos.mhz` is daarom de rem.

use crate::fwinfo;
use crate::wdt::{cluster_base, ps_mhz};
use core::fmt;
use dev::Pa;
use driver_dvfs::{Knob, Ladder, Level};

/// Zoveel p-states per cluster houden we bij (PS1 is vijf bits).
pub const MAX_STATES: usize = 32;

const CL_PSTATE: u64 = 0x20020;
// Linux leest de huidige p-state uit `APPLE_DVFS_STATUS` (+0x20050). Op de
// t8132 NIET doen: één lees van dat woord legde kern B na een flip om,
// vóór het net en zonder SError-regel (de M4, 28-11, bisect: met de lees
// een koude reset, zonder geland en vol op 4464 MHz). Wat de chip echt
// draait, zegt de rekenmeting (vitals cpu), niet een register.
const PS_BUSY: u64 = 1 << 31;
const PS_SET: u64 = 1 << 25;
const PS1: u64 = 0x1f;
/// Linux `APPLE_DVFS_TRANSITION_TIMEOUT`: 400 µs.
const BUSY_NS: u64 = 400_000;

/// De tabellen van de clusters in de pmgr-node: E, dan P (GEMETEN op de M4,
/// 01-10; zie `wdt::pstate_tune`).
const TABLES: [&str; 2] = ["voltage-states1", "voltage-states5"];
const NAMES: [&str; 2] = ["E", "P"];

/// De twee standen per cluster.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct Plan {
    /// Vol: de p-state en zijn MHz, per cluster (E, P).
    pub full: [(u64, u32); 2],
    /// Stil: idem.
    pub quiet: [(u64, u32); 2],
    /// Het aantal p-states per cluster.
    pub states: [usize; 2],
}

/// Waarom er geen knop is.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum Error {
    /// Een chip waar de clusterblokken niet gemeten zijn (de M6), zonder
    /// `hopos.pstate` die het toch vraagt.
    NotMeasured {
        /// De SoC.
        soc: &'static str,
    },
    /// Geen ADT, pmgr-node, impl-reg of `voltage-states` voor een cluster.
    NoTable {
        /// De cluster (0 = E, 1 = P).
        cluster: usize,
    },
    /// Een cluster met één p-state: stil en vol vallen samen.
    OneState {
        /// De cluster.
        cluster: usize,
    },
    /// `hopos.mhz` ligt op of onder de stil-stand van een cluster.
    CapBelowQuiet {
        /// De cap in MHz.
        cap_mhz: u32,
        /// De cluster.
        cluster: usize,
        /// Zijn stil-stand in MHz.
        quiet_mhz: u32,
    },
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let name = |c: &usize| NAMES.get(*c).copied().unwrap_or("?");
        match self {
            Self::NotMeasured { soc } => write!(
                f,
                "the cluster blocks of {soc} are not measured (hopos.pstate=E,P tries the M4 recipe)"
            ),
            Self::NoTable { cluster } => write!(
                f,
                "cluster {cluster} ({}) has no impl-reg or voltage-states in the ADT",
                name(cluster)
            ),
            Self::OneState { cluster } => write!(
                f,
                "cluster {cluster} ({}) has one p-state, nothing to turn",
                name(cluster)
            ),
            Self::CapBelowQuiet {
                cap_mhz,
                cluster,
                quiet_mhz,
            } => write!(
                f,
                "hopos.mhz={cap_mhz} is not above the quiet clock of cluster {cluster} ({}), {quiet_mhz} MHz",
                name(cluster)
            ),
        }
    }
}

/// De standen uit de MHz per p-state (index 0 = p-state 1) en `hopos.mhz`.
/// Vol is de snelste p-state binnen de cap (bij gelijke MHz de hoogste),
/// stil de traagste: zo doet de volgorde van de tabel er niet toe.
pub fn plan(mhz: [&[u32]; 2], cap_mhz: Option<u32>) -> Result<Plan, Error> {
    plan_from(mhz, cap_mhz, 1)
}

/// [`plan`] met de stand van het eerste tabelwoord (`chip::Dvfs::first`).
pub fn plan_from(mhz: [&[u32]; 2], cap_mhz: Option<u32>, first: u64) -> Result<Plan, Error> {
    let mut p = Plan {
        full: [(0, 0); 2],
        quiet: [(0, 0); 2],
        states: [0; 2],
    };
    for (cluster, t) in mhz.iter().enumerate() {
        let n = t.len().min(MAX_STATES);
        let ps = |i: usize| i as u64 + first;
        let known = t.iter().take(n).enumerate().filter(|(_, m)| **m > 0);
        let quiet = known
            .clone()
            .min_by_key(|(i, m)| (**m, *i))
            .map(|(i, m)| (ps(i), *m))
            .ok_or(Error::NoTable { cluster })?;
        let top = known
            .clone()
            .max_by_key(|(i, m)| (**m, *i))
            .map(|(i, m)| (ps(i), *m))
            .ok_or(Error::NoTable { cluster })?;
        if top.1 == quiet.1 {
            return Err(Error::OneState { cluster });
        }
        let full = match cap_mhz {
            Some(c) if c <= quiet.1 => {
                return Err(Error::CapBelowQuiet {
                    cap_mhz: c,
                    cluster,
                    quiet_mhz: quiet.1,
                });
            }
            Some(c) => known
                .filter(|(_, m)| **m <= c)
                .max_by_key(|(i, m)| (**m, *i))
                .map_or(quiet, |(i, m)| (ps(i), *m)),
            None => top,
        };
        if let (Some(f), Some(q), Some(s)) = (
            p.full.get_mut(cluster),
            p.quiet.get_mut(cluster),
            p.states.get_mut(cluster),
        ) {
            *f = full;
            *q = quiet;
            *s = n;
        }
    }
    Ok(p)
}

/// Zoveel treden hoogstens: stil plus `hopos.steps`.
pub const MAX_RUNGS: usize = 8;

/// De treden van de ladder: per trede per cluster (E, P) de p-state en zijn
/// MHz; trede 0 is stil (de laagste stand).
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct Rungs {
    /// De treden.
    pub at: [[(u64, u32); 2]; MAX_RUNGS],
    /// Hoeveel er zijn.
    pub n: usize,
}

/// De top van de P-cluster als hij niet is ingesteld: de stand die het
/// dichtst bij zoveel procent van zijn maximum ligt. Op de M6 is dat 3696
/// van 4788 MHz, op de M4 3300 van 4464; beide vóór het steile stuk van
/// hun spanningstabel (de M6: daarna 110-380 mV per GHz; de M4 stapt bij
/// 4416 van 980 naar 1130 mV). Een regel op de helling van één stap koos
/// op de M4 2616, omdat zijn tabel grillig loopt (30-11).
pub const P_TOP_PCT: u32 = 75;

/// De index in `mhz` die het dichtst bij `want` MHz ligt, hoogstens `upto`.
fn nearest(mhz: &[u32], want: u64, upto: usize) -> usize {
    (0..=upto.min(mhz.len().saturating_sub(1)))
        .min_by_key(|&i| {
            mhz.get(i)
                .map_or(u64::MAX, |&f| u64::from(f).abs_diff(want))
        })
        .unwrap_or(0)
}

/// De treden: trede 0 de laagste stand van elke cluster, dan per procent uit
/// `pcts` de stand die het dichtst bij zoveel procent van de top van de
/// cluster ligt. De top is de knik ([`knee`]), of `top_mhz` als die lager
/// ligt (`hopos.mhz`, `hopos.steps.top`). Twee gelijke treden na elkaar
/// worden één.
#[must_use]
pub fn rungs(mhz: [&[u32]; 2], first: u64, top_mhz: Option<u32>, pcts: &[u32]) -> Rungs {
    let mut r = Rungs {
        at: [[(0, 0); 2]; MAX_RUNGS],
        n: 0,
    };
    let mut tops = [0usize; 2];
    for (c, t) in tops.iter_mut().enumerate() {
        let m = mhz[c];
        let last = m.len().saturating_sub(1);
        let max = u64::from(m.get(last).copied().unwrap_or(0));
        // E: zijn maximum; P: zoveel procent van het zijne.
        let mut k = if c == 0 {
            last
        } else {
            nearest(m, max * u64::from(P_TOP_PCT) / 100, last)
        };
        if let Some(cap) = top_mhz {
            while k > 0 && m.get(k).is_some_and(|&f| f > cap) {
                k -= 1;
            }
        }
        *t = k;
    }
    let ps = |i: usize| i as u64 + first;
    let mut push = |rung: [(u64, u32); 2]| {
        if r.n > 0 && r.at.get(r.n - 1) == Some(&rung) {
            return;
        }
        if let Some(slot) = r.at.get_mut(r.n) {
            *slot = rung;
            r.n += 1;
        }
    };
    push([
        (ps(0), mhz[0].first().copied().unwrap_or(0)),
        (ps(0), mhz[1].first().copied().unwrap_or(0)),
    ]);
    for &pct in pcts {
        let mut rung = [(0, 0); 2];
        for (c, slot) in rung.iter_mut().enumerate() {
            let m = mhz[c];
            let top = m.get(tops[c]).copied().unwrap_or(0);
            let want = u64::from(top) * u64::from(pct.min(100)) / 100;
            let i = nearest(m, want, tops[c]);
            *slot = (ps(i), m.get(i).copied().unwrap_or(0));
        }
        push(rung);
    }
    r
}

/// De knop: de standen en het DVFM-blok per cluster.
pub struct PstateKnob {
    plan: Plan,
    base: [Pa; 2],
    /// `chip::Dvfs::verify_ns`.
    verify_ns: u64,
    /// De treden en het ladderbeleid; `None` = de twee standen van `plan`.
    ladder: Option<(Rungs, Ladder)>,
}

impl PstateKnob {
    /// Zet beide clusters op hun stand; `None` als een cluster BUSY bleef.
    /// De Level is die van de P-cluster (de snelste klok van de node).
    fn set(&mut self, to: [(u64, u32); 2]) -> Option<Level> {
        let mut ok = true;
        for (b, (ps, _)) in self.base.iter().zip(to) {
            ok &= switch(*b, ps, self.verify_ns);
        }
        ok.then(|| Level {
            value: to[1].1,
            unit: "MHz",
        })
    }
}

/// Het recept van Linux op één cluster: BUSY af, PS1 en SET, schrijven;
/// met `verify_ns` (de M6) daarna wachten tot BUSY af is en PS1 de stand
/// leest (aurora `apple_soc_cpufreq_set_pstate`).
fn switch(base: Pa, ps: u64, verify_ns: u64) -> bool {
    let a = base.add(CL_PSTATE);
    if !dev::poll_until(cpu::idle::now, BUSY_NS, || dev::read64(a) & PS_BUSY == 0) {
        return false;
    }
    let v = dev::read64(a);
    if v & PS1 == ps {
        return true;
    }
    dev::write64(a, (v & !PS1) | PS_SET | (ps & PS1));
    dev::mb();
    verify_ns == 0
        || dev::poll_until(cpu::idle::now, verify_ns, || {
            let r = dev::read64(a);
            r & PS_BUSY == 0 && r & PS1 == ps
        })
}

/// Een tabel als `912@600 1080@620 ...`.
struct Table<'a>(&'a [u32], &'a [u32]);

impl fmt::Display for Table<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for (i, (m, v)) in self.0.iter().zip(self.1).enumerate() {
            write!(f, "{}{m}@{v}", if i == 0 { "" } else { " " })?;
        }
        Ok(())
    }
}

/// De knop voor de regel `HOPOS_CLOCK_UP`.
impl fmt::Display for PstateKnob {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let p = self.plan;
        f.write_str("p-states per cluster")?;
        for (c, name) in NAMES.iter().enumerate() {
            let (Some(full), Some(quiet), Some(n)) =
                (p.full.get(c), p.quiet.get(c), p.states.get(c))
            else {
                continue;
            };
            write!(
                f,
                ", {name} full {}/{n} ({} MHz) quiet {} ({} MHz)",
                full.0, full.1, quiet.0, quiet.1
            )?;
        }
        if let Some((r, l)) = self.ladder {
            f.write_str(", ladder P/E MHz")?;
            for (i, rung) in r.at.iter().take(r.n).enumerate() {
                write!(f, " {}:{}/{}", i + 1, rung[1].1, rung[0].1)?;
            }
            write!(
                f,
                ", target {}%, up {} s, down {} s, idle {}",
                l.target_permille / 10,
                l.up_ns / 1_000_000_000,
                l.down_ns / 1_000_000_000,
                l.idle_ns.map_or(0, |i| i / 1_000_000_000)
            )?;
        }
        Ok(())
    }
}

impl Knob for PstateKnob {
    fn full(&mut self) -> Option<Level> {
        match self.ladder {
            Some((r, _)) => self.step(r.n.saturating_sub(1)),
            None => self.set(self.plan.full),
        }
    }
    fn quiet(&mut self) -> Option<Level> {
        match self.ladder {
            Some(_) => self.step(0),
            None => self.set(self.plan.quiet),
        }
    }
    fn steps(&self) -> usize {
        self.ladder.map_or(2, |(r, _)| r.n)
    }
    fn step(&mut self, i: usize) -> Option<Level> {
        let Some((r, _)) = self.ladder else {
            return if i == 0 { self.quiet() } else { self.full() };
        };
        let to = *r.at.get(i)?;
        self.set(to)
    }
    fn mhz(&self, i: usize) -> u32 {
        self.ladder
            .and_then(|(r, _)| r.at.get(i).map(|c| c[1].1))
            .unwrap_or(0)
    }
    fn ladder(&self) -> Option<Ladder> {
        self.ladder.map(|(_, l)| l)
    }
}

/// De MHz en mV per p-state van een `voltage-states`-tabel (8 bytes per
/// state: de raw, `wdt::ps_mhz`, en de spanning in mV).
fn table(raw: &[u8], out: &mut [u32; MAX_STATES], mv: &mut [u32; MAX_STATES]) -> usize {
    let mut n = 0;
    for ((o, v), w) in out.iter_mut().zip(mv.iter_mut()).zip(raw.chunks_exact(8)) {
        *o = ps_mhz(u32::from_le_bytes([w[0], w[1], w[2], w[3]]));
        *v = u32::from_le_bytes([w[4], w[5], w[6], w[7]]);
        n += 1;
    }
    n
}

/// De ladder uit de config: `hopos.steps` (procent van de top, standaard
/// 67,85,100; `off` = twee standen), `hopos.steps.top` (`max` of MHz; leeg
/// = [`P_TOP_PCT`]), `hopos.steps.target` (70), `hopos.steps.up` (10 s),
/// `hopos.steps.down` (60 s), `hopos.steps.idle` (600 s, `off`).
pub(crate) struct Config<'a> {
    pub(crate) param: &'a dyn Fn(&'static str) -> &'static str,
}

impl Config<'_> {
    fn pcts(&self, out: &mut [u32; MAX_RUNGS]) -> Option<usize> {
        let v = (self.param)("hopos.steps");
        if v == "off" {
            return None;
        }
        let v = if v.is_empty() { "67,85,100" } else { v };
        let mut n = 0;
        for (o, p) in out
            .iter_mut()
            .zip(v.split(',').filter_map(|p| p.trim().parse().ok()))
        {
            *o = p;
            n += 1;
        }
        (n > 0).then_some(n)
    }

    fn top(&self, cap_mhz: Option<u32>, max: u32) -> Option<u32> {
        let t = match (self.param)("hopos.steps.top") {
            "max" => Some(max),
            v => v.parse().ok(),
        };
        match (t, cap_mhz) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        }
    }

    fn ladder(&self) -> Ladder {
        let num = |k: &'static str, d: u64| (self.param)(k).parse().unwrap_or(d);
        let d = Ladder::DEFAULT;
        Ladder {
            target_permille: num("hopos.steps.target", 70) * 10,
            up_ns: num("hopos.steps.up", 10) * 1_000_000_000,
            down_ns: num("hopos.steps.down", 60) * 1_000_000_000,
            idle_ns: match (self.param)("hopos.steps.idle") {
                "off" => None,
                v => Some(v.parse().unwrap_or(600) * 1_000_000_000),
            },
            ..d
        }
    }
}

/// De p-state die elke cluster nu vraagt (PS1 van het commando-register),
/// als tekst: "E 2, P 3"; `?` waar er geen blok is.
pub(crate) fn boot_states() -> BootStates {
    let mut out = [None; 2];
    {
        for (c, o) in out.iter_mut().enumerate() {
            *o = (0..fwinfo::cpus())
                .find(|&i| fwinfo::is_p_core(i) == (c == 1))
                .and_then(fwinfo::cpu_impl)
                .filter(|&a| a != 0)
                .map(|imp| dev::read64(Pa(cluster_base(imp)).add(CL_PSTATE)) & PS1);
        }
    }
    BootStates(out)
}

/// Zie [`boot_states`].
pub(crate) struct BootStates([Option<u64>; 2]);

impl fmt::Display for BootStates {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for (i, (name, v)) in NAMES.iter().zip(self.0).enumerate() {
            let sep = if i == 0 { "" } else { ", " };
            match v {
                Some(v) => write!(f, "{sep}{name} {v}")?,
                None => write!(f, "{sep}{name} ?")?,
            }
        }
        Ok(())
    }
}

/// De knop van deze boot: de tabellen en de clusterblokken uit de ADT.
/// `asked` is of `hopos.pstate` gezet is (op een niet gemeten chip de
/// enige weg naar een knop).
pub(crate) fn knob(
    cap_mhz: Option<u32>,
    asked: bool,
    cfg: &Config<'_>,
) -> Result<PstateKnob, Error> {
    let chip = &crate::chip::CHIP;
    if !chip.dvfs.known && !asked {
        return Err(Error::NotMeasured { soc: chip.soc });
    }
    let t = fwinfo::adt().ok_or(Error::NoTable { cluster: 0 })?;
    let pm = t
        .path(fwinfo::pmgr_path())
        .ok_or(Error::NoTable { cluster: 0 })?;
    let mut mhz = [[0u32; MAX_STATES]; 2];
    let mut mv = [[0u32; MAX_STATES]; 2];
    let mut n = [0usize; 2];
    let mut base = [Pa(0); 2];
    for c in 0..2 {
        let (Some(m), Some(v), Some(len), Some(b), Some(name)) = (
            mhz.get_mut(c),
            mv.get_mut(c),
            n.get_mut(c),
            base.get_mut(c),
            TABLES.get(c),
        ) else {
            continue;
        };
        *len = table(t.prop(pm, name).unwrap_or_default(), m, v);
        let imp = (0..fwinfo::cpus())
            .find(|&i| fwinfo::is_p_core(i) == (c == 1))
            .and_then(fwinfo::cpu_impl)
            .filter(|&a| a != 0)
            .ok_or(Error::NoTable { cluster: c })?;
        *b = Pa(cluster_base(imp));
    }
    let plan = plan_from(
        [
            mhz[0].get(..n[0]).unwrap_or_default(),
            mhz[1].get(..n[1]).unwrap_or_default(),
        ],
        cap_mhz,
        chip.dvfs.first,
    )?;
    let m = [
        mhz[0].get(..n[0]).unwrap_or_default(),
        mhz[1].get(..n[1]).unwrap_or_default(),
    ];
    let v = [
        mv[0].get(..n[0]).unwrap_or_default(),
        mv[1].get(..n[1]).unwrap_or_default(),
    ];
    for (c, name) in NAMES.iter().enumerate() {
        let (Some(fm), Some(vm)) = (m.get(c), v.get(c)) else {
            continue;
        };
        cpu::println!("cpufreq: {name} table MHz@mV {}", Table(fm, vm));
    }
    let mut pcts = [0u32; MAX_RUNGS];
    let ladder = cfg.pcts(&mut pcts).map(|k| {
        let max = m[1].iter().copied().max().unwrap_or(0);
        let r = rungs(
            m,
            chip.dvfs.first,
            cfg.top(cap_mhz, max),
            pcts.get(..k).unwrap_or_default(),
        );
        (r, cfg.ladder())
    });
    Ok(PstateKnob {
        plan,
        base,
        verify_ns: chip.dvfs.verify_ns,
        ladder: ladder.filter(|(r, _)| r.n > 2),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// De M6 (ADT voltage-states1 en -5, aurora j873g.dts): het eerste
    /// woord is stand 2; E 972..2940, P/M 1440..
    #[test]
    fn the_m6_tables_start_at_state_two() {
        let e = [972, 1152, 1584, 1980, 2304, 2640, 2940];
        let p = [1440, 1728, 2040, 2340, 2640, 2940, 3216, 3468, 3696];
        let plan = plan_from([&e, &p], None, 2).unwrap();
        assert_eq!(plan.quiet, [(2, 972), (2, 1440)]);
        assert_eq!(plan.full, [(8, 2940), (10, 3696)]);
        let capped = plan_from([&e, &p], Some(3000), 2).unwrap();
        assert_eq!(capped.full, [(8, 2940), (7, 2940)]);
    }

    /// De M4: 8 E-states en 20 P-states; de getallen van 01-10 (E 5 = 2172,
    /// P 6 = 2352) op hun plek, de rest oplopend.
    const E: [u32; 8] = [912, 1284, 1752, 2004, 2172, 2460, 2724, 2892];
    const P: [u32; 20] = [
        702, 948, 1188, 1452, 1704, 2352, 2532, 2736, 2952, 3132, 3312, 3480, 3624, 3756, 3864,
        3972, 4080, 4212, 4320, 4440,
    ];

    #[test]
    fn full_is_the_top_state_quiet_is_the_bottom() {
        let p = plan([&E, &P], None).unwrap();
        assert_eq!(p.full, [(8, 2892), (20, 4440)]);
        assert_eq!(p.quiet, [(1, 912), (1, 702)]);
        assert_eq!(p.states, [8, 20]);
    }

    #[test]
    fn the_cap_picks_the_fastest_state_under_it() {
        let p = plan([&E, &P], Some(3000)).unwrap();
        assert_eq!(p.full, [(8, 2892), (9, 2952)]);
        // Een cap onder de E-top maar boven zijn bodem: E zakt mee.
        let p = plan([&E, &P], Some(2000)).unwrap();
        assert_eq!(p.full, [(3, 1752), (5, 1704)]);
        assert_eq!(
            plan([&E, &P], Some(800)),
            Err(Error::CapBelowQuiet {
                cap_mhz: 800,
                cluster: 0,
                quiet_mhz: 912
            })
        );
    }

    #[test]
    fn order_and_holes_do_not_matter() {
        // Een tabel die aflopend staat, met een lege raw ertussen.
        let down = [2892, 0, 1752, 912];
        let p = plan([&down, &P], None).unwrap();
        assert_eq!((p.full[0], p.quiet[0]), ((1, 2892), (4, 912)));
    }

    #[test]
    fn refusals_are_named() {
        assert_eq!(plan([&[], &P], None), Err(Error::NoTable { cluster: 0 }));
        assert_eq!(
            plan([&E, &[1500, 1500]], None),
            Err(Error::OneState { cluster: 1 })
        );
        let e = Error::NotMeasured { soc: "t8152" };
        assert!(format!("{e}").contains("t8152"));
    }

    #[test]
    fn a_raw_table_becomes_mhz() {
        // 22676 is 2890 MHz (wdt::ps_mhz), het tweede woord is de spanning.
        let raw = [0x94, 0x58, 0, 0, 0xaa, 0xbb, 0, 0];
        let (mut out, mut mv) = ([0; MAX_STATES], [0; MAX_STATES]);
        assert_eq!(table(&raw, &mut out, &mut mv), 1);
        assert_eq!((out[0], mv[0]), (2890, 0xbbaa));
    }

    /// De M6 (ADT 29-11): MHz en mV per stand, E en P.
    const M6_E: [u32; 7] = [972, 1152, 1584, 1980, 2304, 2640, 2940];
    const M6_P: [u32; 20] = [
        1440, 1728, 2040, 2340, 2640, 2940, 3216, 3468, 3696, 3924, 4092, 4272, 4416, 4476, 4512,
        4536, 4584, 4644, 4692, 4788,
    ];

    #[test]
    fn the_default_ladder_of_the_m6() {
        let r = rungs([&M6_E, &M6_P], 2, None, &[67, 85, 100]);
        let mhz: Vec<[u32; 2]> = r.at[..r.n].iter().map(|x| [x[0].1, x[1].1]).collect();
        // Stil, dan 67, 85 en 100% van de top (E 2940, P 3696).
        assert_eq!(mhz, [[972, 1440], [1980, 2340], [2640, 3216], [2940, 3696]]);
        // De p-states beginnen op de M6 bij 2.
        assert_eq!(r.at[0], [(2, 972), (2, 1440)]);
        // Met hopos.mhz=3468 ligt de top lager.
        let c = rungs([&M6_E, &M6_P], 2, Some(3468), &[100]);
        assert_eq!(c.at[1][1].1, 3468);
    }

    #[test]
    fn the_default_ladder_of_the_m4() {
        // De M4 (ADT 30-11): de knik-regel koos hier 2616; 75% van 4464 is
        // 3300.
        let e = [900, 1080, 1476, 1860, 2172, 2496, 2808, 2892];
        let p = [
            912, 1260, 1512, 1800, 2088, 2352, 2616, 2868, 3096, 3300, 3468, 3624, 3756, 3876,
            3936, 3984, 4044, 4104, 4416, 4464,
        ];
        let r = rungs([&e, &p], 1, None, &[67, 85, 100]);
        let mhz: Vec<[u32; 2]> = r.at[..r.n].iter().map(|x| [x[0].1, x[1].1]).collect();
        assert_eq!(mhz, [[900, 912], [1860, 2088], [2496, 2868], [2892, 3300]]);
    }
}
