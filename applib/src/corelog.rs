//! De logregels van een secundaire core: een begrensde ring per core, die
//! de primaire leegt in de outbox.
//!
//! De outbox heeft één producer, de primaire. Tot 19-12 werd een regel van
//! een andere core daarom gedropt en geteld, en een app die per verzoek
//! logt, kon zijn werk niet over cores verdelen zonder die regels kwijt te
//! raken. Nu heeft elke secundaire een eigen ring van [`LINES`] regels
//! ([`sync::spsc::Channel`]: één producer, die core; één consument, een
//! taak op core 0), en gaat een regel als waarde door de rij (handboek §1:
//! werk tussen cores via een ring met een kick, nooit een gedeelde tabel).
//!
//! De regels van `log!` gelden ook hier: geen allocatie, geen wachten. Is
//! de ring vol, dan valt de regel weg en telt [`LOST`] hem. Elke regel
//! draagt de stand van die teller mee, zodat de primaire precies op de
//! plaats van het gat één regel schrijft met het aantal
//! (`HOPOS_APP_LOG_DROPPED`). De volgorde per core blijft; tussen cores is
//! er geen.
//!
//! De wek is die van de ring zelf: de zender wekt de taak op core 0, en de
//! waker van de executor haalt een core die in de switcher slaapt eruit
//! ([`crate::smp`], "Het wekken").
//!
//! Bij de exit van de app zet de primaire nog één keer over wat er ligt
//! ([`flush`]), zonder te wachten: hoogstens [`FLUSH`] regels per core. De
//! reden van een paniek op een secundaire vlak voor de exit komt zo nog
//! aan. Wat daarna nog in een ring ligt (een core die blijft schrijven),
//! telt als gedropt, met dezelfde regel.
//!
//! Dit module bezit de producer-helften (per core in een `sync::Local` van die
//! core), de consument-helften (in een `sync::Local` van core 0) en de
//! teller [`LOST`]. De ringen zelf komen uit de heap bij de opgang van de
//! cores ([`open`]) en gaan nooit terug.

use crate::app::App;
use crate::log::LINE_MAX;
use crate::ring::Writer;
use crate::smp::MAX_CORES;
use alloc::vec::Vec;
use core::fmt;
use core::future::{Future, poll_fn};
use core::pin::Pin;
use core::sync::atomic::{AtomicU64, Ordering::Relaxed};
use core::task::Poll;
use sync::LocalCell;
use sync::spsc::{Channel, Receiver, Sender};

/// De regels die de ring van één core houdt: een burst van een kwart
/// seconde werk bij 250 regels per seconde. Een ring is ruim 15 KiB heap.
pub const LINES: usize = 64;

/// Hoeveel regels de primaire in één beurt overzet voor hij de andere
/// taken van core 0 hun ronde geeft.
pub const BURST: usize = 16;

/// Hoeveel regels de primaire bij de exit per core nog overzet: de ring één
/// keer leeg, en nog eens zoveel voor wat intussen bijkomt. Een grens in
/// regels en niet in tijd: de exit wacht op niemand.
pub const FLUSH: usize = 2 * LINES;

/// De regels die core `k` kwijtraakte (ring vol, of nog geen ring), sinds
/// de start. Alleen core `k` schrijft zijn woord.
pub static LOST: [AtomicU64; MAX_CORES] = [const { AtomicU64::new(0) }; MAX_CORES];

/// Eén regel onderweg van een secundaire naar de primaire.
pub struct Line {
    /// De stand van [`LOST`] van de zender toen deze regel de ring in ging.
    lost: u64,
    len: u8,
    bytes: [u8; LINE_MAX],
}

const _: () = assert!(LINE_MAX <= u8::MAX as usize);

impl Line {
    /// De tekst van de regel.
    fn text(&self) -> &[u8] {
        self.bytes.get(..usize::from(self.len)).unwrap_or(&[])
    }
}

/// De ring van één core.
type Ring = Channel<Line, LINES>;

/// De producer-helft: van de secundaire core zelf.
pub struct CoreTx {
    tx: Sender<'static, Line, LINES>,
    core: usize,
}

impl CoreTx {
    /// Zet `line` (hoogstens [`LINE_MAX`] bytes) in de ring, of telt hem
    /// als de ring vol is. Wacht nooit.
    pub(crate) fn put(&mut self, line: &[u8]) {
        let mut l = Line {
            lost: lost_on(self.core),
            len: 0,
            bytes: [0; LINE_MAX],
        };
        let n = line.len().min(LINE_MAX);
        if let (Some(dst), Some(src)) = (l.bytes.get_mut(..n), line.get(..n)) {
            dst.copy_from_slice(src);
            l.len = u8::try_from(n).unwrap_or(u8::MAX);
        }
        if self.tx.try_send(l).is_err() {
            lost(self.core);
        }
    }
}

/// Telt één verloren regel van core `core`.
pub(crate) fn lost(core: usize) {
    if let Some(n) = LOST.get(core) {
        n.fetch_add(1, Relaxed);
    }
    crate::log::DROPPED.fetch_add(1, Relaxed);
}

/// De stand van [`LOST`] van core `core`.
fn lost_on(core: usize) -> u64 {
    LOST.get(core).map_or(0, |n| n.load(Relaxed))
}

/// De consument-helft: van de taak op core 0 die de ring leegt.
pub struct Drain {
    rx: Receiver<'static, Line, LINES>,
    core: usize,
    /// De stand van [`LOST`] die al in een regel gemeld is.
    told: u64,
}

impl Drain {
    /// Meldt wat de core kwijtraakte tot stand `lost`, als dat nog niet
    /// gemeld is.
    fn tell(&mut self, out: &mut Option<&mut Writer>, lost: u64) {
        if lost <= self.told {
            return;
        }
        self.say(out, lost - self.told, "its ring was full");
        self.told = lost;
    }

    /// De regel over `n` verloren regels, met de reden.
    fn say(&self, out: &mut Option<&mut Writer>, n: u64, why: &str) {
        crate::log::emit_to(
            out.as_deref_mut(),
            format_args!(
                "applib: core {} dropped {n} log line(s), {why} HOPOS_APP_LOG_DROPPED",
                self.core
            ),
        );
    }

    /// Schrijft `line` naar `out`, met ervoor het gat dat eraan voorafging.
    fn line(&mut self, out: &mut Option<&mut Writer>, line: &Line) {
        self.tell(out, line.lost);
        crate::log::put(out.as_deref_mut(), line.text());
    }

    /// Zet hoogstens `max` regels over naar `out` (de outbox; `None`: de
    /// regels worden geteld als gedropt). Is de ring daarna leeg, dan ook
    /// het gat aan zijn eind. Geeft het aantal regels.
    pub fn pump(&mut self, mut out: Option<&mut Writer>, max: usize) -> usize {
        let mut n = 0;
        while n < max {
            let Some(l) = self.rx.try_recv() else {
                break;
            };
            self.line(&mut out, &l);
            n += 1;
        }
        // Eerst de teller, dan de ring: wat de teller dan telt, viel weg
        // achter regels die bij een lege ring allemaal al overgezet zijn.
        // Wat daarna nog wegvalt, viel van een volle ring, en die wekt ons
        // opnieuw.
        let lost = lost_on(self.core);
        if self.rx.is_empty() {
            self.tell(&mut out, lost);
        }
        n
    }

    /// De laatste beurt, bij de exit van de app: hoogstens `max` regels
    /// naar `out`, en wat er dan nog ligt telt als gedropt, met de regel
    /// erover. Wacht nooit. Geeft het aantal overgezette regels.
    pub fn finish(&mut self, mut out: Option<&mut Writer>, max: usize) -> usize {
        let n = self.pump(out.as_deref_mut(), max);
        let left = self.rx.len() as u64;
        if left > 0 {
            crate::log::DROPPED.fetch_add(left, Relaxed);
            self.say(&mut out, left, "left in its ring at exit");
        }
        n
    }
}

/// De consument van elke ring, in de `sync::Local` van core 0: de taak die
/// de ring leegt ([`run`]) en de exit ([`flush`]) lenen hem elk kort, nooit
/// over een `.await`. Index 0 blijft leeg.
static DRAINS: [LocalCell<Option<Drain>>; MAX_CORES] = [const { LocalCell::cell(None) }; MAX_CORES];

/// Leent de consument van core `core` aan `f`. `None` als er geen is, of
/// als hij al geleend is (een paniek midden in een beurt).
fn with_drain<R>(core: usize, f: impl FnOnce(&mut Drain) -> R) -> Option<R> {
    let mut slot = DRAINS.get(core)?.try_borrow_mut().ok()?;
    slot.as_mut().map(f)
}

/// Legt de consument van een ring op zijn plaats op core 0, voor [`run`]
/// en [`flush`].
pub(crate) fn adopt(drain: Drain) {
    if let Some(cell) = DRAINS.get(drain.core)
        && let Ok(mut slot) = cell.try_borrow_mut()
    {
        *slot = Some(drain);
    }
}

/// De taak op core 0 voor de ring van core `core`: wacht op een regel en
/// zet over wat er ligt, in beurten van [`BURST`].
pub(crate) async fn run(app: &'static App, core: usize) {
    loop {
        // De wacht leent de consument alleen binnen één poll; de waker
        // blijft in de ring staan.
        let first = poll_fn(|cx| {
            with_drain(core, |d| Pin::new(&mut d.rx.recv()).poll(cx)).unwrap_or(Poll::Pending)
        })
        .await;
        let more = with_drain(core, |d| {
            app.with_outbox(|mut out| {
                d.line(&mut out, &first);
                d.pump(out, BURST - 1);
            });
            !d.rx.is_empty()
        });
        if more == Some(true) {
            sync::yield_now().await;
        }
    }
}

/// De laatste beurt van elke ring, bij de exit van de app op core 0
/// ([`Drain::finish`] met [`FLUSH`]). Geen taak en geen wacht: ook goed
/// vanuit de paniek van de primaire.
pub(crate) fn flush(app: &App) {
    for core in 1..MAX_CORES {
        with_drain(core, |d| app.with_outbox(|out| d.finish(out, FLUSH)));
    }
}

/// Maakt de ring van core `core`: de producer voor die core en de consument
/// voor core 0. `None` als de heap hem niet draagt.
pub fn open(core: usize) -> Option<(CoreTx, Drain)> {
    let mut v: Vec<Ring> = Vec::new();
    v.try_reserve_exact(1).ok()?;
    v.push(Channel::new());
    // De ring leeft zo lang de app: de core die erin schrijft gaat nooit
    // terug.
    let ring: &'static Ring = v.leak().first()?;
    let (tx, rx) = ring.split()?;
    Some((CoreTx { tx, core }, Drain { rx, core, told: 0 }))
}

/// De producer van elke core, in de [`sync::Local`] van die core. Leeg op
/// core 0 (die schrijft de outbox zelf) en tot [`install`].
static TX: [LocalCell<Option<CoreTx>>; MAX_CORES] = [const { LocalCell::cell(None) }; MAX_CORES];

/// Hangt `tx` aan zijn core. Op die core zelf: een taak die de primaire
/// daar als eerste neerzet ([`crate::smp`]).
pub(crate) fn install(tx: CoreTx) {
    if let Some(cell) = TX.get(tx.core)
        && let Ok(mut slot) = cell.try_borrow_mut()
    {
        *slot = Some(tx);
    }
}

/// Schrijft `args` als logregel(s) naar de ring van deze secundaire core;
/// het werk achter `log!` daar. Zonder ring (nog niet aangehangen, of al
/// geleend: een `Display` die zelf logt, een paniek midden in een regel)
/// worden de regels geteld in [`LOST`].
pub(crate) fn emit(args: fmt::Arguments<'_>) {
    let core = crate::smp::current();
    // Index 0 is de primaire, en diens `Local` is niet van deze core: een
    // secundaire die zichzelf niet kent (hij is weg), logt niet.
    let Some(cell) = TX.get(core).filter(|_| core > 0) else {
        crate::log::DROPPED.fetch_add(1, Relaxed);
        return;
    };
    match cell.try_borrow_mut() {
        Ok(mut tx) => crate::log::emit_core(tx.as_mut(), core, args),
        Err(_) => crate::log::emit_core(None, core, args),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ring::tests::Backing;
    use crate::ring::{Kind, Reader};

    const CAP: u64 = 0x7000;

    fn outbox() -> (Backing, Writer) {
        let b = Backing::new(CAP);
        let w = Writer::open(b.pa(), CAP).unwrap();
        (b, w)
    }

    fn lines(b: &Backing) -> Vec<String> {
        let mut r = Reader::open(b.pa(), CAP).unwrap();
        let mut buf = [0u8; 512];
        let mut out = Vec::new();
        while let Some(rec) = r.read_into(&mut buf) {
            assert_eq!(rec.kind, Kind::LOG);
            out.push(String::from_utf8(rec.payload.to_vec()).unwrap());
        }
        out
    }

    fn say(tx: &mut CoreTx, args: fmt::Arguments<'_>) {
        let core = tx.core;
        crate::log::emit_core(Some(tx), core, args);
    }

    // Elke test zijn eigen core: `LOST` is één static per core.

    #[test]
    fn lines_of_a_core_reach_the_outbox_in_order() {
        let (mut tx, mut drain) = open(7).unwrap();
        let (b, mut w) = outbox();
        for i in 0..10 {
            say(&mut tx, format_args!("core 7 line {i}"));
        }
        say(&mut tx, format_args!("two\nlines"));
        assert_eq!(drain.pump(Some(&mut w), 4), 4);
        assert_eq!(drain.pump(Some(&mut w), usize::MAX), 8);
        assert_eq!(drain.pump(Some(&mut w), usize::MAX), 0);
        let got = lines(&b);
        assert_eq!(got.len(), 12);
        for (i, l) in got.iter().take(10).enumerate() {
            assert_eq!(l, &format!("core 7 line {i}"));
        }
        assert_eq!(&got[10..], ["two", "lines"]);
        assert_eq!(LOST[7].load(Relaxed), 0);
    }

    #[test]
    fn a_full_ring_drops_counts_and_says_so_where_the_gap_is() {
        let (mut tx, mut drain) = open(8).unwrap();
        let (b, mut w) = outbox();
        let dropped = crate::log::DROPPED.load(Relaxed);
        // De ring vol, en vijf erbovenop: die vallen weg zonder te wachten.
        for i in 0..LINES + 5 {
            say(&mut tx, format_args!("a{i}"));
        }
        assert_eq!(LOST[8].load(Relaxed), 5);
        assert!(crate::log::DROPPED.load(Relaxed) - dropped >= 5);
        // De primaire leegt een deel; er is weer plaats, en de volgende
        // regel draagt het gat mee.
        assert_eq!(drain.pump(Some(&mut w), 10), 10);
        say(&mut tx, format_args!("b0"));
        // Nog een gat aan het eind: de ring weer vol, drie erbovenop, en
        // daarna stilte.
        for i in 0..12 {
            say(&mut tx, format_args!("c{i}"));
        }
        assert_eq!(LOST[8].load(Relaxed), 8);
        assert_eq!(drain.pump(Some(&mut w), usize::MAX), LINES);
        let got = lines(&b);
        let mut want: Vec<String> = (0..LINES).map(|i| format!("a{i}")).collect();
        want.push(
            "applib: core 8 dropped 5 log line(s), its ring was full HOPOS_APP_LOG_DROPPED".into(),
        );
        want.push("b0".into());
        want.extend((0..9).map(|i| format!("c{i}")));
        want.push(
            "applib: core 8 dropped 3 log line(s), its ring was full HOPOS_APP_LOG_DROPPED".into(),
        );
        assert_eq!(got, want);
        // Niets meer te melden, ook niet bij een volgende lege ronde.
        assert_eq!(drain.pump(Some(&mut w), usize::MAX), 0);
        say(&mut tx, format_args!("d0"));
        assert_eq!(drain.pump(Some(&mut w), usize::MAX), 1);
        assert_eq!(lines(&b), ["d0"]);
    }

    // De vloed in beurten die precies opgaan (QEMU virt 19-12: 64 regels in
    // vier beurten van 16, en de regel over het gat kwam niet): ook een
    // beurt die vol was, meldt het gat als de ring daarna leeg is.
    #[test]
    fn the_gap_is_told_when_the_last_turn_was_a_full_one() {
        let (mut tx, mut drain) = open(6).unwrap();
        let (b, mut w) = outbox();
        for i in 0..LINES + 3 {
            say(&mut tx, format_args!("f{i}"));
        }
        for _ in 0..LINES / BURST {
            assert_eq!(drain.pump(Some(&mut w), BURST), BURST);
        }
        let got = lines(&b);
        assert_eq!(got.len(), LINES + 1);
        assert_eq!(
            got[LINES],
            "applib: core 6 dropped 3 log line(s), its ring was full HOPOS_APP_LOG_DROPPED"
        );
    }

    // De exit: wat er ligt gaat nog over, ook het gat; een core die blijft
    // schrijven houdt de exit niet op, en wat blijft liggen is geteld.
    #[test]
    fn the_last_turn_empties_the_ring_within_its_budget() {
        let (mut tx, mut drain) = open(5).unwrap();
        let (b, mut w) = outbox();
        say(
            &mut tx,
            format_args!("panic on core 5: boom HOPOS_APP_PANIC_CORE"),
        );
        assert_eq!(drain.finish(Some(&mut w), FLUSH), 1);
        assert_eq!(lines(&b), ["panic on core 5: boom HOPOS_APP_PANIC_CORE"]);
        // Een volle ring en een budget van tien: tien regels, en de rest in
        // één regel.
        for i in 0..LINES {
            say(&mut tx, format_args!("g{i}"));
        }
        let dropped = crate::log::DROPPED.load(Relaxed);
        assert_eq!(drain.finish(Some(&mut w), 10), 10);
        let got = lines(&b);
        assert_eq!(got.len(), 11);
        assert_eq!(got[9], "g9");
        assert_eq!(
            got[10],
            format!(
                "applib: core 5 dropped {} log line(s), left in its ring at exit HOPOS_APP_LOG_DROPPED",
                LINES - 10
            )
        );
        assert!(crate::log::DROPPED.load(Relaxed) - dropped >= (LINES - 10) as u64);
    }

    // De tabel van core 0: de consument op zijn plaats, en `flush` zet over
    // zonder taak. Een core zonder ring is geen fout.
    #[test]
    fn flush_reaches_an_adopted_ring_through_the_table() {
        let (mut tx, drain) = open(4).unwrap();
        adopt(drain);
        say(&mut tx, format_args!("last words"));
        let (b, mut w) = outbox();
        assert_eq!(with_drain(4, |d| d.finish(Some(&mut w), FLUSH)), Some(1));
        assert_eq!(lines(&b), ["last words"]);
        assert_eq!(with_drain(3, |d| d.finish(None, FLUSH)), None);
    }

    #[test]
    fn a_core_without_a_ring_counts_its_lines() {
        let before = LOST[9].load(Relaxed);
        crate::log::emit_core(None, 9, format_args!("into the void\ntwice"));
        assert_eq!(LOST[9].load(Relaxed) - before, 2);
    }

    #[test]
    fn an_overlong_line_goes_through_in_pieces() {
        let (mut tx, mut drain) = open(10).unwrap();
        let (b, mut w) = outbox();
        let long = "y".repeat(LINE_MAX + 7);
        say(&mut tx, format_args!("{long}"));
        assert_eq!(drain.pump(Some(&mut w), usize::MAX), 2);
        let got = lines(&b);
        assert_eq!((got[0].len(), got[1].len()), (LINE_MAX, 7));
    }

    // Twee threads als twee cores: de zender hamert, de lezer leegt
    // intussen. Wat aankomt staat in volgorde, en wat wegviel is precies
    // wat de regels over de gaten samen zeggen.
    #[test]
    fn two_cores_at_once_keep_order_and_account_for_every_line() {
        const N: u64 = 20_000;
        let (mut tx, mut drain) = open(11).unwrap();
        let sender = std::thread::spawn(move || {
            for i in 0..N {
                say(&mut tx, format_args!("n {i}"));
            }
        });
        let mut next = 0u64;
        let mut gaps = 0u64;
        let mut seen = 0u64;
        let mut done = false;
        loop {
            let (b, mut w) = outbox();
            let n = drain.pump(Some(&mut w), 32);
            for l in lines(&b) {
                if let Some(i) = l.strip_prefix("n ") {
                    let i: u64 = i.parse().unwrap();
                    assert!(i >= next, "line {i} after {next}");
                    next = i + 1;
                    seen += 1;
                } else {
                    let n = l.split(' ').nth(4).unwrap();
                    gaps += n.parse::<u64>().unwrap();
                }
            }
            if done && n == 0 {
                break;
            }
            done = sender.is_finished();
        }
        assert_eq!(seen + gaps, N);
        assert_eq!(gaps, LOST[11].load(Relaxed));
    }
}
