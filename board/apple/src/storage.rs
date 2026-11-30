//! De opslag en de thermometer van de Mac mini: twee coprocessors aan
//! dezelfde RTKit-bus.
//!
//! De SSD is geen PCIe-NVMe maar ANS2: een coprocessor achter een
//! RTKit-mailbox, met een SART als adresfilter (`driver_nvme::apple`,
//! `driver_rtkit`). Twee dingen die dit board anders maken dan elk ander,
//! en die allebei in [`probe_disk`] zitten:
//!
//! 1. De coprocessor moet soms eerst gereset worden. iBoot laat hem draaien
//!    met de NVMe-kant dicht; komt hij niet ready, dan is de weg terug
//!    m1n1's volgorde: netjes in slaap praten, dán het power-domein resetten
//!    (`pmgr::reset_ans`), dán opnieuw (GEMETEN 30-08: resetten zónder die
//!    slaap levert een blok op dat niets meer zegt). Pas escaleren ná een
//!    mislukte poging, nooit ervoor.
//! 2. Deze SSD is niet van ons: macOS staat erop, en Recovery. Het
//!    schrijfvenster komt uit de partitietabel van de schijf zelf
//!    ([`fw::gpt`]): het grootste stuk bruikbare schijf zonder partitie,
//!    NA of TUSSEN de partities van macOS (wie macOS krimpt met
//!    `diskutil apfs resizeContainer`, krijgt zijn ruimte tussen de
//!    container en RecoveryOS, GEMETEN 30-08). Is er geen gat, dan geen
//!    schijf: liever geen volumes dan het bestandssysteem van de eigenaar.
//!    Lezen mag de hele schijf (de GPT); schrijven weigert de driver buiten
//!    het venster.
//!
//! De lijnen (docs/sequence-hopos.md §14.1 O3, [`wire_lines`]): de
//! completion van de NVMe en de ontvangst van de mailbox van de
//! coprocessor (die wacht op een bevestiging vóór hij verder DMA doet),
//! allebei op de AIC, allebei vastgehouden tot de driver ze bediende
//! (`cpu::irq::enable_held`). ONGETOETST op ijzer.
//!
//! De thermometer is de SMC ([`temp_milli_c`]). Welke sleutel de
//! temperatuur draagt, staat nergens en verschilt per machine; eerst de
//! namen van deze generatie, anders de warmste `T`-sleutel. Alleen met
//! `hopos.smc=1`: het INITIALIZE-antwoord met het shmem-adres kwam onder de
//! Go-kern nooit (31-08), dus dit is bring-up-hygiëne, één wijziging per
//! installatie.

use crate::{BLK_DMA, fwinfo, pmgr};
use board::Error;
use core::sync::atomic::AtomicU32;
use core::sync::atomic::{AtomicBool, Ordering::Relaxed};
use cpu::idle::now;
use cpu::irq::Line;
use cpu::println;
use dev::Pa;
use driver_nvme::apple::{self as ans, Ans, Config, Coprocessor};
use driver_rtkit::{Rtkit, ignore, sart::Sart};
use driver_smc::{DieSensors, Smc};
use sync::LocalCell;
use sync::Signal;

/// De ANS-coprocessor voor `driver_nvme::apple`, op RTKit.
pub struct AnsRtkit(pub Rtkit);

impl Coprocessor for AnsRtkit {
    type Error = driver_rtkit::Error;
    fn boot(&mut self) -> Result<(), Self::Error> {
        self.0.boot(&mut ignore)
    }
    /// De mailbox leeg, en daarna de lijnen weer open ([`wire_lines`]):
    /// de driver roept dit bij elke submit en bij elke bel zolang er iets
    /// loopt.
    fn service(&mut self) -> Result<(), Self::Error> {
        let r = self.0.poll(&mut ignore).map(drop);
        for l in &ANS_LINES {
            match l.load(Relaxed) {
                0 => {}
                n => cpu::irq::release(Line(n)),
            }
        }
        r
    }
    fn sleep(&mut self) -> Result<(), Self::Error> {
        self.0.sleep(&mut ignore)
    }
    fn adopt(&mut self) -> bool {
        let ok = self.0.adopt();
        if ok {
            println!(
                "disk: the ANS session of the previous kernel is live, adopting it (aura rtkit_boot_or_adopt)"
            );
        }
        ok
    }
    fn crashlog(&self, out: &mut dyn core::fmt::Write) -> core::fmt::Result {
        write!(out, "{}", self.0.crashlog())
    }
}

/// De schijf van dit board: het venster op de ANS.
pub type Disk = Ans<AnsRtkit>;

/// De eerste 4 MB van de opslag-DMA: queues, TCB's, PRP en databuffer.
const ANS_DMA: (u64, u64) = (BLK_DMA.base.0, driver_nvme::DMA_NEED);
/// Het datablok van de ANS (2 MB, 2 MB-gealigneerd): de driver doet daar
/// zelf het cache-onderhoud (`dev::push` na het vullen, `dev::pull` vóór
/// het lezen), dus het board mapt het Normal WB ([`crate::mmu`]). Normal-NC
/// kostte het leespad zijn snelheid: elke byte die de kern uit de buffer
/// kopieerde, was een ongecachete load (GEMETEN 01-10 op M9: lezen 158 tot
/// 168 MB/s tegen schrijven 723 tot 780; Go mapte dit blok gecached).
pub(crate) const ANS_DATA: (u64, u64) = (ANS_DMA.0 + driver_nvme::DATA_OFF, driver_nvme::DATA_SIZE);
/// Daarachter de buffers die de ANS bij zijn opstart vraagt (syslog,
/// crashlog, ioreport).
const ANS_POOL: (u64, u64) = (BLK_DMA.base.0 + driver_nvme::DMA_NEED, 0x30_0000);
/// En die van de SMC.
const SMC_POOL: (u64, u64) = (ANS_POOL.0 + ANS_POOL.1, 0x10_0000);

const _: () = {
    assert!(SMC_POOL.0 + SMC_POOL.1 == BLK_DMA.base.0 + BLK_DMA.size);
    assert!(ANS_DMA.0.is_multiple_of(ans::DMA_ALIGN));
    assert!(ANS_DATA.0.is_multiple_of(2 << 20) && ANS_DATA.1 == 2 << 20);
    assert!(ANS_DATA.0 + ANS_DATA.1 == ANS_DMA.0 + ANS_DMA.1);
    assert!(ANS_POOL.0.is_multiple_of(driver_rtkit::BUF_ALIGN));
    assert!(SMC_POOL.0.is_multiple_of(driver_rtkit::BUF_ALIGN));
};

static DISK_CLAIMED: AtomicBool = AtomicBool::new(false);

/// De bel van de schijf: de completion van de NVMe en de ontvangst van de
/// mailbox luiden hem, de wachter van `blkdev::Queue` slaapt erop.
static DISK_BELL: Signal = Signal::new();

/// De AIC-lijnen van de ANS die [`AnsRtkit::service`] weer opent: de
/// ontvangst van de mailbox en de NVMe; 0 = (nog) niet bedraad.
static ANS_LINES: [AtomicU32; 2] = [AtomicU32::new(0), AtomicU32::new(0)];

/// Zet de ANS op zijn lijnen: uit `/arm-io/ans` "interrupts", in de
/// volgorde die Linux' devicetree van de M1 er ook heeft (t8103.dtsi): de
/// vier van de mailbox (send-empty, send-not-empty, recv-empty,
/// recv-not-empty) en daarna die van de NVMe. Wij nemen recv-not-empty
/// (woord 3) en de laatste. Beide zijn level en alleen de driver laat ze
/// zakken (de CQ-deurbel, de mailbox leeglezen): de dispatch houdt ze
/// dicht tot [`AnsRtkit::service`]. Geen stilte-toets (zie hieronder). De
/// volgorde is die van de M1; op de M4 (08-11) gaf de ADT er vijf (1005 is
/// woord 3, 1018 de laatste).
///
/// De M6 (ascwrap-v8, aurora `t8152-j873-nvme.dtsi`): vier woorden, de
/// postoffice heeft er twee (send-empty, recv-not-empty: woord 1), en de
/// NVMe staat op `nvme-interrupt-idx` (3: lijn 1349).
fn wire_lines(
    ints: &[u8],
    postoffice: bool,
    nvme_idx: Option<u32>,
    disk: &mut Disk,
) -> Result<(), Error> {
    let word = |i: usize| {
        let w = ints.get(i * 4..i * 4 + 4)?;
        Some(u32::from_le_bytes(w.try_into().ok()?))
    };
    let n = ints.len() / 4;
    let mbox_word = if postoffice { 1 } else { 3 };
    let nvme_word = match nvme_idx {
        Some(i) => usize::try_from(i).ok(),
        None => n.checked_sub(1),
    };
    let (Some(mbox), Some(nvme)) = (word(mbox_word), nvme_word.and_then(word)) else {
        return Err(Error::Irq("/arm-io/ans: no mailbox or NVMe interrupt"));
    };
    if !postoffice && nvme_idx.is_none() && n < 5 {
        return Err(Error::Irq("/arm-io/ans has fewer than five interrupts"));
    }
    // Beide lijnen aan, zonder stilte-toets: de ANS2 van de M4 laat de
    // NVMe-lijn ook gaan zonder completion (08-11, op ijzer: 1018 vuurde op
    // een idle ANS), en Linux eist dat ook niet (`apple_nvme_irq` kijkt in
    // beide CQ's en geeft IRQ_NONE). Een loze bel wekt de wachter, die
    // niets vindt en weer slaapt; een lijn die nooit komt, laat de queue op
    // zijn termijn luid falen.
    for (slot, n) in ANS_LINES.iter().zip([mbox, nvme]) {
        cpu::irq::enable_held(Line(n), &DISK_BELL)
            .map_err(|_| Error::Irq("the AIC refused an ANS line"))?;
        slot.store(n, Relaxed);
    }
    disk.coprocessor().service().map_err(|e| {
        println!("disk: ans: {e}");
        Error::Disk("the ANS mailbox failed")
    })?;
    disk.set_irq(&DISK_BELL);
    println!(
        "disk: ans on AIC lines {mbox} (mailbox recv) and {nvme} (NVMe), words {mbox_word} and {} of {n} HOPOS_ANS_IRQ",
        nvme_word.unwrap_or(0)
    );
    Ok(())
}

/// Eén poging: de mailbox, de controller, en `start`. Weigert `start`, dan
/// gaat de coprocessor eerst netjes in slaap (m1n1's volgorde: slaap, dán
/// de power-reset).
fn open(
    asc: u64,
    nvmmu: u64,
    nvme: u64,
    secure: (bool, bool),
    postoffice: Option<u64>,
) -> Result<Disk, &'static str> {
    let (secure_bar, secure_regs) = secure;
    // SAFETY: `asc` is `/arm-io/ans` reg[0] (GEMETEN 29-08: 0x4_8160_0000),
    // onder 512 GB en dus Device-gemapt; ANS_POOL is van deze coprocessor
    // alleen, Normal-NC, en staat in het SART-venster dat `probe_disk` net
    // opende.
    let mut rt = unsafe { Rtkit::new(Pa(asc), "ans", Pa(ANS_POOL.0), ANS_POOL.1, now) }
        .map_err(|_| "rtkit pool refused")?;
    if let Some(po) = postoffice {
        // SAFETY: `postoffice` rekent binnen `/arm-io/ans` reg[2] (de M6:
        // 0x3_1600_0000, onder 512 GB en dus Device-gemapt).
        unsafe { rt.use_postoffice(Pa(po)) };
    }
    let cfg = Config {
        nvme: Pa(nvme),
        nvmmu: Pa(nvmmu),
        dma: Pa(ANS_DMA.0),
        dma_size: ANS_DMA.1,
        secure_bar,
        secure_regs,
    };
    // SAFETY: de NVMe- en NVMMU-vensters komen uit de ADT (reg[9] en reg[3])
    // en zijn Device-gemapt; ANS_DMA is van deze driver alleen, Normal-NC,
    // in het SART-venster, en DMA-adres == fysiek adres.
    let mut d = unsafe { Ans::new(cfg, AnsRtkit(rt), now) }.map_err(|e| {
        println!("disk: ans: {e}");
        "ans refused its regions"
    })?;
    match d.start() {
        Ok(()) => Ok(d),
        Err(e) => {
            println!("disk: ans: {e} ({})", d.diag());
            let _ = d.coprocessor().sleep();
            Err("ans did not come ready")
        }
    }
}

/// De postoffice-mailbox van een `iop,ascwrap-v8` (de M6; aura
/// `asc_init`): `reg[2]` plus (2 * nummer + !postoffice) * 0x80, en 0x10000
/// erbij als hij niet de alias-bank gebruikt. `None` voor de oude mailbox.
fn postoffice(t: &fw::adt::Adt<'_>, node: fw::adt::Node) -> Option<u64> {
    postoffice_of(t, node, "/arm-io/ans")
}

/// [`postoffice`] voor de node op `path`.
fn postoffice_of(t: &fw::adt::Adt<'_>, node: fw::adt::Node, path: &str) -> Option<u64> {
    if !fwinfo::compatible(t, node, "iop,ascwrap-v8") {
        return None;
    }
    // Zowel een u32 als "true"/"false" komen voor.
    let flag = |name| match t.prop(node, name) {
        None => false,
        Some(b) if b.len() == 4 => b.iter().any(|&x| x != 0),
        Some(b) => b.starts_with(b"true"),
    };
    let num = u64::from(t.u32(node, "msgbox-mailbox-num").unwrap_or(0));
    let (base, size) = t.reg(path, 2)?;
    let mut off = (2 * num + u64::from(!flag("msgbox-using-postoffice"))) * 0x80;
    if !flag("msgbox-using-alias") {
        off += 0x1_0000;
    }
    if off + 0x24 > size {
        println!("{path}: ascwrap-v8 mailbox {num} lies outside reg[2] ({size:#x})");
        return None;
    }
    println!("{path}: ascwrap-v8 mailbox {num} at {:#x}", base + off);
    Some(base + off)
}

/// Brengt de ANS op en geeft het venster na de partities van macOS.
/// `Ok(None)` = geen ANS, geen gat, of `hopos.disk=off`.
pub(crate) fn probe_disk(off: bool) -> Result<Option<Disk>, Error> {
    if DISK_CLAIMED.swap(true, Relaxed) {
        return Err(Error::Twice("probe_disk"));
    }
    if off {
        println!("disk: hopos.disk=off, the internal SSD stays untouched");
        return Ok(None);
    }
    let t = fwinfo::adt().ok_or(Error::Disk("no device tree"))?;
    let Some(node) = t.path("/arm-io/ans") else {
        return Ok(None);
    };
    let reg = |i| t.reg("/arm-io/ans", i).map_or(0, |r| r.0);
    let (asc, nvmmu) = (reg(0), reg(3));
    let secure_bar = t.prop(node, "nvme-secure-bar").is_some();
    // De M6: de queue-registers 0x4000 hoger (aura, driver/nvme apple.rs),
    // en NVMe in hetzelfde venster als de NVMMU (aura: reg[9] alleen bij
    // secure-bar; de M6 heeft een reg[9] die iets anders is, 29-11: een
    // abort op 0x2_0002_9120).
    let secure_regs = t.prop(node, "nvme-secure-reg-layout").is_some();
    // M4 (`nvme-secure-bar`): NVMe in reg[9]; M1-M3 en de M6: reg[3].
    let nvme = match reg(9) {
        n if secure_bar && n != 0 => n,
        _ => nvmmu,
    };
    let postoffice = postoffice(&t, node);
    let (sart, _) = t
        .reg("/arm-io/sart-ans", 0)
        .ok_or(Error::Disk("no /arm-io/sart-ans"))?;
    let version = t
        .path("/arm-io/sart-ans")
        .and_then(|s| t.u32(s, "sart-version"))
        .unwrap_or(driver_rtkit::sart::VERSION);
    println!(
        "disk: ans {asc:#x} nvmmu {nvmmu:#x} nvme {nvme:#x} sart {sart:#x} (v{version}) secure-bar {secure_bar} secure-regs {secure_regs}"
    );
    if asc == 0 || nvme == 0 {
        return Err(Error::Disk("ans reg windows missing"));
    }
    // SAFETY: `/arm-io/sart-ans` reg[0], Device-gemapt; alleen deze code
    // schrijft er, één keer bij boot.
    unsafe { Sart::new(Pa(sart), version) }
        .and_then(|mut s| s.allow(BLK_DMA.base, BLK_DMA.size))
        .map_err(|e| {
            println!("disk: {e}");
            Error::Disk("SART would not open a window for the queues")
        })?;

    let mut disk = match open(asc, nvmmu, nvme, (secure_bar, secure_regs), postoffice) {
        Ok(d) => d,
        Err(why) => {
            crate::serror_check("the first ANS open");
            println!("disk: {why}, resetting the ANS power domain and retrying");
            let n = pmgr::reset_ans();
            if n == 0 {
                return Err(Error::Disk("no ANS power domain to reset"));
            }
            dev::delay(now, 100_000_000);
            crate::serror_check("the ANS reset");
            open(asc, nvmmu, nvme, (secure_bar, secure_regs), postoffice).map_err(Error::Disk)?
        }
    };
    let mut block = [0u8; 4096];
    let table = fw::gpt::read(|lba, b| disk.read_at(lba, b).is_ok(), &mut block).map_err(|e| {
        println!("disk: {e}");
        Error::Disk("no partition table on the internal SSD")
    })?;
    for p in table.parts.iter() {
        println!(
            "gpt: {:<24} LBA {}..{} ({} MB)",
            p.name(),
            p.first,
            p.last,
            (p.blocks() * ans::BLOCK) >> 20
        );
    }
    let (first, count) = fw::gpt::largest_gap(&table);
    if count == 0 {
        println!(
            "disk: the internal SSD is full (macOS, Recovery); free space with `diskutil apfs resizeContainer` first HOPOS_ANS_FULL"
        );
        let _ = disk.shutdown();
        return Ok(None);
    }
    disk.set_window(first, count)
        .map_err(|_| Error::Disk("the free gap lies outside the usable GPT area"))?;
    println!(
        "disk: {} {} blocks of {}, write window LBA {first}..{} ({} MB) after macOS' partitions HOPOS_ANS_UP",
        disk.model(),
        disk.blocks(),
        disk.block_size(),
        first + count - 1,
        (count * ans::BLOCK) >> 20
    );
    // Alleen op de M6 gemeten; de M4 houdt zijn laatste woord (1018).
    let nvme_idx = postoffice.and(t.u32(node, "nvme-interrupt-idx"));
    let ints = t.prop(node, "interrupts").unwrap_or(&[]);
    wire_lines(ints, postoffice.is_some(), nvme_idx, &mut disk)?;
    Ok(Some(disk))
}

/// Het gesprek met de SMC voor de thermometer en de fan: dicht tot de
/// [`THERMO_AFTER`]-ste tik, dan open en blijvend, of uit na een fout.
#[expect(
    clippy::large_enum_variant,
    reason = "één static, nooit verplaatst: een Box zou de heap raken voor niets"
)]
enum Thermo {
    Waiting(u32),
    Open(Smc, DieSensors, u32, FanNow),
    Off,
}

static THERMO: LocalCell<Thermo> = LocalCell::cell(Thermo::Waiting(0));

/// Zoveel tikken (seconden) na de start opent de thermometer: het
/// SMC-gesprek kost tot een seconde op de OS-core, en vóór het net (een
/// flip) laat dat Hop vallen (zijn eerste verbinding moet binnen 3 s terug
/// zijn, 29-11). Na 15 s staat het net, ook na een flip.
const THERMO_AFTER: u32 = 15;
/// Om de zoveel tikken één regel met het systeemvermogen.
const POWER_EVERY: u32 = 10;

/// De temperatuur van de CPU-die in milligraden, elke tik ([`board::Thermal`]):
/// het heetste van de `Te*`/`Tp*`-sensoren via een blijvend SMC-gesprek. Bij
/// het openen zet hij de fan op `fan_pct` procent als dat gevraagd is. 0 =
/// geen meting (nog niet open, uit, of `hopos.smc` niet aan).
pub(crate) fn thermo(fan: Fan) -> i32 {
    let mut t = THERMO.borrow_mut();
    if let Thermo::Waiting(n) = &mut *t {
        *n += 1;
        if *n < THERMO_AFTER {
            return 0;
        }
        *t = match open_thermo(fan) {
            Some((smc, die)) => Thermo::Open(smc, die, 0, FanNow::new(fan)),
            None => Thermo::Off,
        };
    }
    let Thermo::Open(smc, die, n, f) = &mut *t else {
        return 0;
    };
    *n = n.wrapping_add(1);
    match smc.die(die) {
        Ok(Some(c)) => {
            // Elke POWER_EVERY tikken het vermogen van het hele systeem
            // (`PSTR`, aurora `hwmon-common.dtsi` "Total System Power"):
            // de meetlat voor het klokbeleid.
            if *n % POWER_EVERY == 0
                && let Ok(w) = smc.float(driver_smc::key("PSTR"))
            {
                println!(
                    "smc: system {w:.1} W, die {c:.1} C, fan {}% HOPOS_APPLE_POWER",
                    f.pct.map_or(-1, i32::from)
                );
            }
            let mc = (c * 1000.0) as i32;
            f.tick(smc, mc);
            mc
        }
        Ok(None) => 0,
        Err(e) => {
            println!("smc: {e}, the thermometer stops HOPOS_APPLE_SMC_FAIL");
            *t = Thermo::Off;
            0
        }
    }
}

/// Voor de flip ([`board::Board::flip_quiesce`]): een open SMC-gesprek stil
/// (AP quiesced, aura `smc_shutdown`), zodat de nieuwe kern hem overneemt.
/// De fan blijft op zijn stand tot de nieuwe kern hem zet.
pub(crate) fn thermo_quiesce() {
    let mut t = THERMO.borrow_mut();
    if let Thermo::Open(smc, _, _, _) = &mut *t {
        let _ = smc.quiesce();
        *t = Thermo::Off;
    }
}

/// De fan op temperatuur: het gemiddelde van de die over ~10 s, een stand
/// pas schrijven bij 5% verschil, en hoogstens 2% per tik verschuiven
/// (geen fan die gaat zoeken).
pub(crate) struct FanNow {
    target: Option<i32>,
    avg_mc: i32,
    /// Wat er nu geschreven staat.
    pct: Option<u8>,
    /// Onderweg naar een nieuwe stand (dan telt de drempel van 5% niet).
    moving: bool,
}

impl FanNow {
    fn new(fan: Fan) -> Self {
        Self {
            target: match fan {
                Fan::Target(t) => Some(t),
                _ => None,
            },
            avg_mc: 0,
            pct: match fan {
                Fan::Fixed(p) => Some(p),
                _ => None,
            },
            moving: false,
        }
    }

    /// De volgende stand bij `mc` milligraden, of `None` als hij blijft.
    fn next(&mut self, mc: i32) -> Option<u8> {
        let t = self.target?;
        self.avg_mc = if self.avg_mc == 0 {
            mc
        } else {
            (self.avg_mc * 9 + mc) / 10
        };
        let want = Fan::curve(t, self.avg_mc);
        let Some(now) = self.pct else {
            return Some(want);
        };
        let diff = want.abs_diff(now);
        if diff == 0 || (!self.moving && diff < 5) {
            self.moving = false;
            return None;
        }
        let to = if want > now {
            now + diff.min(2)
        } else {
            now - diff.min(2)
        };
        self.moving = to != want;
        Some(to)
    }

    fn tick(&mut self, smc: &mut Smc, mc: i32) {
        let Some(to) = self.next(mc) else { return };
        match smc.fan_fixed(crate::chip::CHIP.fan_mode, to) {
            Ok(_) => self.pct = Some(to),
            Err(e) => {
                println!("smc: fan 0 not set ({e}), the target stops HOPOS_APPLE_FAN_FAIL");
                self.target = None;
            }
        }
    }
}

#[cfg(test)]
mod fan_tests {
    use super::*;

    #[test]
    fn the_curve_from_one_target() {
        // Target 60: tot 50 het minimum, 100% bij 75, daartussen lineair.
        assert_eq!(Fan::curve(60, 45_000), 0);
        assert_eq!(Fan::curve(60, 50_000), 0);
        assert_eq!(Fan::curve(60, 60_000), 40);
        assert_eq!(Fan::curve(60, 75_000), 100);
        // Een hoge target eindigt toch bij 85 C.
        assert_eq!(Fan::curve(80, 85_000), 100);
        assert_eq!(Fan::parse("", "60"), Fan::Target(60));
        assert_eq!(Fan::parse("40", ""), Fan::Fixed(40));
        assert_eq!(Fan::parse("auto", ""), Fan::Auto);
    }

    #[test]
    fn the_fan_moves_in_small_steps_and_not_for_small_changes() {
        let mut f = FanNow::new(Fan::Target(60));
        // Eerst meteen de stand van de curve.
        assert_eq!(f.next(40_000), Some(0));
        f.pct = Some(0);
        // Een paar graden erbij: onder de 5% blijft hij staan.
        assert_eq!(f.next(51_000), None);
        // Flink warmer: 2% per tik tot hij er is.
        let mut steps = Vec::new();
        for _ in 0..200 {
            if let Some(p) = f.next(70_000) {
                steps.push(p);
                f.pct = Some(p);
            }
        }
        assert!(steps.windows(2).all(|w| w[1] - w[0] <= 2));
        // Bij 70 C op target 60 hoort 80%; binnen het dode gebied van 5%.
        assert!(f.pct.is_some_and(|p| p.abs_diff(80) < 5), "{:?}", f.pct);
    }
}

/// Wat de kern met de fan doet (`hopos.fan`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Fan {
    /// Niet aanraken (geen `hopos.fan`).
    Leave,
    /// Terug naar de firmware (`hopos.fan=auto`).
    Auto,
    /// Vast op zoveel procent tussen minimum en maximum.
    Fixed(u8),
    /// Op temperatuur (`hopos.fan.target`, °C): het minimum tot target - 10,
    /// lineair naar 100% bij min(target + 15, 85).
    Target(i32),
}

impl Fan {
    pub(crate) fn parse(v: &str, target: &str) -> Self {
        match (v, target.parse()) {
            ("auto", _) => Self::Auto,
            (_, Ok(t)) => Self::Target(t),
            _ => v.parse().map_or(Self::Leave, Self::Fixed),
        }
    }

    /// De fanstand (procent) bij `milli_c` voor een target van `t` °C.
    pub(crate) fn curve(t: i32, milli_c: i32) -> u8 {
        let lo = (t - 10) * 1000;
        let hi = (t + 15).min(85) * 1000;
        if milli_c <= lo || hi <= lo {
            return 0;
        }
        if milli_c >= hi {
            return 100;
        }
        u8::try_from((milli_c - lo) * 100 / (hi - lo)).unwrap_or(100)
    }
}

/// Opent het SMC-gesprek, zoekt de die-sensoren en zet de fan.
fn open_thermo(fan: Fan) -> Option<(Smc, DieSensors)> {
    let (base, _) = fwinfo::reg("/arm-io/smc", 0)?;
    let (sram, sram_size) = match crate::chip::CHIP.smc_sram {
        Some(s) => s,
        None => fwinfo::reg("/arm-io/smc", 1)?,
    };
    // SAFETY: `/arm-io/smc` reg[0] is het ASC-blok van de SMC (Device-
    // gemapt); SMC_POOL is van deze coprocessor alleen.
    let mut rt = unsafe { Rtkit::new(Pa(base), "smc", Pa(SMC_POOL.0), SMC_POOL.1, now) }.ok()?;
    // De M6: ook de SMC is een ascwrap-v8 (aura: "mailbox 0, aperture 1 in
    // the non-alias bank", wat `postoffice` zonder msgbox-properties geeft).
    let t = fwinfo::adt()?;
    if let Some(po) = t
        .path("/arm-io/smc")
        .and_then(|n| postoffice_of(&t, n, "/arm-io/smc"))
    {
        // SAFETY: binnen `/arm-io/smc` reg[2], onder 512 GB, Device-gemapt.
        unsafe { rt.use_postoffice(Pa(po)) };
    }
    // SAFETY: de SRAM van de SMC (reg[1], of `chip.smc_sram`), onder 512 GB
    // en dus Device-gemapt, voor altijd.
    let mut smc = match unsafe { Smc::open(rt, Pa(sram), sram_size) } {
        Ok(s) => s,
        Err(e) => {
            println!("smc: {e}, no thermometer on this node HOPOS_APPLE_SMC_FAIL");
            return None;
        }
    };
    let die = match smc.die_sensors(crate::chip::CHIP.die_keys) {
        Ok(d) if !d.is_empty() => d,
        Ok(_) => {
            println!("smc: no Te*/Tp* die sensors, no thermometer HOPOS_APPLE_SMC_FAIL");
            return None;
        }
        Err(e) => {
            println!("smc: {e} while looking for die sensors HOPOS_APPLE_SMC_FAIL");
            return None;
        }
    };
    let c = smc.die(&die).ok().flatten().unwrap_or(0.0);
    println!(
        "smc: thermometer on, {} die sensor(s), hottest {c:.1} C HOPOS_APPLE_TEMP",
        die.len()
    );
    let mode = crate::chip::CHIP.fan_mode;
    if fan == Fan::Auto {
        match smc.fan_auto(mode) {
            Ok(()) => println!("smc: fan 0 back to the firmware (hopos.fan=auto) HOPOS_APPLE_FAN"),
            Err(e) => println!("smc: fan 0 not returned ({e}) HOPOS_APPLE_FAN_FAIL"),
        }
    }
    if let Fan::Fixed(pct) = fan {
        match smc.fan_fixed(mode, pct) {
            Ok((min, max, want)) => println!(
                "smc: fan 0 fixed at {want:.0} rpm ({pct} % of {min:.0}..{max:.0}, hopos.fan) HOPOS_APPLE_FAN"
            ),
            Err(e) => {
                println!("smc: fan 0 not set ({e}), the firmware keeps it HOPOS_APPLE_FAN_FAIL")
            }
        }
    }
    Some((smc, die))
}
