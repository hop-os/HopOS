//! Veel producers, één consument: [`Mailbox`], de brievenbus van een actor.
//!
//! Het algoritme is Vyukovs begrensde MPMC-rij: elk slot draagt een
//! volgnummer, en een producer wint een slot met één CAS op de
//! enqueue-positie. Geen slot, geen wachtrij-in-de-wachtrij. Wij gebruiken
//! hem met één consument (de actor), en die krijgt een waker.
//!
//! Een volle rij: [`Mailbox::try_send`] geeft het bericht terug,
//! [`Mailbox::send`] wacht tot er plaats is. De wachtende zenders staan met
//! hun waker in een [`WakerSet`] van [`SENDERS`] plaatsen, en elke `try_recv`
//! die een plaats vrijmaakt terwijl er een wacht, wekt ze. Een zender op een
//! andere core wordt zo gewekt als elke taak daar: zijn executor zet het bit
//! en kickt de core als die slaapt (applib `smp`).

use crate::Full;
use crate::waker::{AtomicWaker, WakerSet};
use core::cell::UnsafeCell;
use core::future::Future;
use core::mem::MaybeUninit;
use core::pin::Pin;
use core::sync::atomic::{
    AtomicUsize,
    Ordering::{AcqRel, Acquire, Relaxed, Release, SeqCst},
    fence,
};
use core::task::{Context, Poll};

struct Slot<T> {
    seq: AtomicUsize,
    val: UnsafeCell<MaybeUninit<T>>,
}

/// Hoeveel zenders tegelijk op plaats in één [`Mailbox`] kunnen slapen
/// ([`Mailbox::send`]). Wie er geen plaats meer bij vindt, wekt zichzelf
/// elke ronde tot er plaats is (correct, niet zuinig) en telt in
/// [`Mailbox::send_overflows`], zoals een wachter van [`Stop`](crate::Stop).
pub const SENDERS: usize = 8;

/// Een rij met vaste capaciteit `N` waar elke taak (en elke core) in mag
/// schrijven en één taak uit leest.
///
/// # Invariants
///
/// Voor slot `i` met positie `pos` (`pos % N == i`): `seq == 2 pos` betekent
/// leeg en beschikbaar voor de producer die `pos` wint; `seq == 2 pos + 1`
/// betekent gevuld en beschikbaar voor de consument die `pos` wint; de
/// consument zet `seq` daarna op `2 (pos + N)` voor de volgende ronde. Er
/// staan nooit meer dan `N` elementen in de rij (`enq - deq <= N`).
///
/// Het dubbele volgnummer is er voor `N == 1`. Vyukov telt `pos` en
/// `pos + 1`, en dan is "gevuld voor `pos`" hetzelfde getal als "leeg voor
/// `pos + 1`" (zie [`Mailbox::try_send`]). Even is leeg, oneven gevuld: zo
/// verwart geen enkele `N` de twee.
pub struct Mailbox<T, const N: usize> {
    slots: [Slot<T>; N],
    enq: AtomicUsize,
    deq: AtomicUsize,
    rx: AtomicWaker,
    /// De zenders die op plaats wachten ([`Mailbox::send`]).
    tx: WakerSet<SENDERS>,
    /// Hoeveel van hen een plaats in `tx` hebben: wat `try_recv` leest om
    /// te weten of er iemand te wekken is (één lees, geen ronde over `tx`).
    waiting: AtomicUsize,
}

// SAFETY: elk slot wordt door precies één partij tegelijk aangeraakt: wie
// de CAS op `enq` of `deq` wint, en de `seq`-atomics ordenen schrijven vóór
// lezen. Een `T` reist tussen taken en cores, vandaar `T: Send`.
unsafe impl<T: Send, const N: usize> Sync for Mailbox<T, N> {}
// SAFETY: zie `Sync`.
unsafe impl<T: Send, const N: usize> Send for Mailbox<T, N> {}

impl<T, const N: usize> Mailbox<T, N> {
    /// Een lege brievenbus.
    #[must_use]
    pub const fn new() -> Self {
        const { assert!(N > 0, "een brievenbus zonder plaats is geen brievenbus") };
        let mut slots = [const {
            Slot {
                seq: AtomicUsize::new(0),
                val: UnsafeCell::new(MaybeUninit::uninit()),
            }
        }; N];
        let mut i = 0;
        while i < N {
            slots[i].seq = AtomicUsize::new(2 * i);
            i += 1;
        }
        Self {
            slots,
            enq: AtomicUsize::new(0),
            deq: AtomicUsize::new(0),
            rx: AtomicWaker::new(),
            tx: WakerSet::new(),
            waiting: AtomicUsize::new(0),
        }
    }

    /// Zet `v` in de rij, of geeft hem terug als de rij vol is. Vanaf elke
    /// taak en elke core; nooit vanuit een ISR, want de consument mag geen
    /// `T` van een ISR erven.
    ///
    /// De capaciteitstoets vóór de claim is er voor `N == 1` (29-09, de
    /// kern-flip): daar zegt het volgnummer van een gevuld slot (`pos + 1`)
    /// ook "leeg" tegen de volgende producer. Zonder de toets won een tweede
    /// `try_send` zonder `try_recv` ertussen het slot opnieuw (het eerste
    /// element weg, `seq` op `pos + 2`), en bleef elke `try_recv` daarna
    /// voor altijd draaien. Zo hing de OS-core van QEMU in een `try_take`
    /// van de `Ack` van de switch, na twee geadopteerde `Attach`-en op één
    /// `Ack`. Een verouderde `deq` maakt de toets alleen strenger: vol
    /// zeggen waar net plaats kwam, nooit andersom.
    ///
    /// De toets alleen was niet genoeg (19-12): de consument zet `deq` vóór
    /// hij het slot leest, en een zender op een andere core zag dan zijn
    /// eigen vorige `seq` als "leeg", schreef het slot over terwijl de
    /// consument het nog las, en daarna stond `seq` voor beide kanten op
    /// "niet jouw beurt". Het dubbele volgnummer (de invariant) sluit dat;
    /// de toets blijft als vangrail.
    pub fn try_send(&self, v: T) -> Result<(), Full<T>> {
        let mut pos = self.enq.load(Relaxed);
        loop {
            let slot = &self.slots[pos % N];
            let seq = slot.seq.load(Acquire);
            let dif = seq.wrapping_sub(pos.wrapping_mul(2)) as isize;
            if dif == 0 {
                if pos.wrapping_sub(self.deq.load(Acquire)) >= N {
                    return Err(Full(v));
                }
                if self
                    .enq
                    .compare_exchange_weak(pos, pos.wrapping_add(1), Relaxed, Relaxed)
                    .is_ok()
                {
                    // SAFETY: wij wonnen positie `pos`, dus dit slot is van
                    // ons tot we `seq` op `2 pos + 1` zetten (invariant).
                    unsafe { (*slot.val.get()).write(v) };
                    slot.seq.store(pos.wrapping_mul(2).wrapping_add(1), Release);
                    self.rx.wake();
                    return Ok(());
                }
            } else if dif < 0 {
                return Err(Full(v));
            } else {
                pos = self.enq.load(Relaxed);
            }
        }
    }

    /// Zet `v` in de rij, en wacht tot er plaats is als de rij vol is: een
    /// bericht gaat nooit verloren omdat de consument even achterloopt. Vanaf
    /// elke taak en elke core, zoals [`try_send`](Self::try_send).
    ///
    /// Wie de future laat vallen voordat hij klaar is, laat het bericht
    /// vallen (een `select` met een termijn); een bericht dat al in de rij
    /// staat, blijft daar. Berichten van één zender komen in hun volgorde
    /// aan; tussen zenders die allemaal wachten, is er geen volgorde.
    pub fn send(&self, v: T) -> SendFut<'_, T, N> {
        SendFut {
            mb: self,
            v: Some(v),
            slot: None,
        }
    }

    /// Hoe vaak een wachtende zender geen plaats in de set vond en zichzelf
    /// wekte ([`SENDERS`]); cumulatief, de meetlat.
    #[must_use]
    pub fn send_overflows(&self) -> u32 {
        self.tx.overflows()
    }

    /// Haalt het volgende element eruit, als het er is. Alleen de eigenaar.
    ///
    /// Maakt dat een plaats vrij terwijl een zender wacht
    /// ([`send`](Self::send)), dan wekt hij de wachtende zenders. Wat dat
    /// kost zonder wachter: een `fence(SeqCst)` en één lees, alleen als er
    /// iets uit kwam.
    pub fn try_recv(&self) -> Option<T> {
        let mut pos = self.deq.load(Relaxed);
        loop {
            let slot = &self.slots[pos % N];
            let seq = slot.seq.load(Acquire);
            let dif = seq.wrapping_sub(pos.wrapping_mul(2).wrapping_add(1)) as isize;
            if dif == 0 {
                if self
                    .deq
                    .compare_exchange_weak(pos, pos.wrapping_add(1), Relaxed, Relaxed)
                    .is_ok()
                {
                    // SAFETY: `seq == 2 pos + 1`: het slot is gevuld en wij
                    // wonnen positie `pos`, dus we nemen het precies één keer.
                    let v = unsafe { (*slot.val.get()).assume_init_read() };
                    slot.seq.store(pos.wrapping_add(N).wrapping_mul(2), Release);
                    self.wake_senders();
                    return Some(v);
                }
            } else if dif < 0 {
                return None;
            } else {
                pos = self.deq.load(Relaxed);
            }
        }
    }

    /// Er kwam net een plaats vrij: wek wie erop wacht.
    ///
    /// De volgorde is die van een slaper en zijn waker (applib `smp`): de
    /// zender meldt zich (`waiting`, zijn waker in `tx`), dan een
    /// `fence(SeqCst)`, dan probeert hij nog één keer; de consument maakt de
    /// plaats vrij, dan een `fence(SeqCst)`, dan leest hij `waiting`. Een
    /// van de twee ziet de ander altijd: of de zender vindt de plaats, of de
    /// consument ziet de zender en wekt hem.
    fn wake_senders(&self) {
        fence(SeqCst);
        if self.waiting.load(Relaxed) != 0 {
            self.tx.wake_all();
        }
    }

    /// Wacht op het volgende element. Eén consument: een tweede wachter
    /// verdringt de waker van de eerste.
    pub fn recv(&self) -> RecvFut<'_, T, N> {
        RecvFut { mb: self }
    }

    /// Het aantal elementen dat (ongeveer) klaarligt: een momentopname.
    #[must_use]
    pub fn len(&self) -> usize {
        self.enq
            .load(Relaxed)
            .wrapping_sub(self.deq.load(Relaxed))
            .min(N)
    }

    /// Ligt er (op dit moment) niets?
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

impl<T, const N: usize> Default for Mailbox<T, N> {
    fn default() -> Self {
        Self::new()
    }
}

impl<T, const N: usize> Drop for Mailbox<T, N> {
    fn drop(&mut self) {
        while self.try_recv().is_some() {}
    }
}

/// De future van [`Mailbox::send`].
#[must_use = "een future doet niets tot hij gepolld wordt"]
pub struct SendFut<'a, T, const N: usize> {
    mb: &'a Mailbox<T, N>,
    /// Het bericht, tot het in de rij staat.
    v: Option<T>,
    /// Zijn plaats in de set van wachtende zenders, zodra hij die heeft.
    slot: Option<usize>,
}

// Het bericht wordt nooit vastgepind: `poll` neemt het eruit en zet het
// terug (geen projectie naar `Pin<&mut T>`), dus de future mag bewegen
// welke `T` hij ook draagt.
impl<T, const N: usize> Unpin for SendFut<'_, T, N> {}

impl<T, const N: usize> SendFut<'_, T, N> {
    /// Geeft zijn plaats in de set terug, als hij er een had.
    fn leave(&mut self) {
        if self.slot.is_some() {
            self.mb.tx.release(&mut self.slot);
            self.mb.waiting.fetch_sub(1, AcqRel);
        }
    }
}

impl<T, const N: usize> Future for SendFut<'_, T, N> {
    type Output = ();

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<()> {
        let this = self.get_mut();
        let Some(v) = this.v.take() else {
            return Poll::Ready(());
        };
        let Err(Full(v)) = this.mb.try_send(v) else {
            this.leave();
            return Poll::Ready(());
        };
        let first = this.slot.is_none();
        if this.mb.tx.register(&mut this.slot, cx.waker()) {
            if first {
                this.mb.waiting.fetch_add(1, AcqRel);
            }
        } else {
            // Geen plaats in de set: de volgende ronde weer (geteld).
            cx.waker().wake_by_ref();
        }
        // Zie `Mailbox::wake_senders`: gemeld, dan nog één keer proberen.
        fence(SeqCst);
        match this.mb.try_send(v) {
            Ok(()) => {
                this.leave();
                Poll::Ready(())
            }
            Err(Full(v)) => {
                this.v = Some(v);
                Poll::Pending
            }
        }
    }
}

impl<T, const N: usize> Drop for SendFut<'_, T, N> {
    fn drop(&mut self) {
        self.leave();
    }
}

/// De future van [`Mailbox::recv`].
#[must_use = "een future doet niets tot hij gepolld wordt"]
pub struct RecvFut<'a, T, const N: usize> {
    mb: &'a Mailbox<T, N>,
}

impl<T, const N: usize> Future for RecvFut<'_, T, N> {
    type Output = T;

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<T> {
        if let Some(v) = self.mb.try_recv() {
            return Poll::Ready(v);
        }
        self.mb.rx.register(cx.waker());
        match self.mb.try_recv() {
            Some(v) => Poll::Ready(v),
            None => Poll::Pending,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::{poll_once, waker};
    use std::sync::atomic::Ordering::SeqCst;

    #[test]
    fn fifo_and_full() {
        let mb: Mailbox<u32, 2> = Mailbox::new();
        assert_eq!(mb.try_send(1), Ok(()));
        assert_eq!(mb.try_send(2), Ok(()));
        assert_eq!(mb.try_send(3), Err(Full(3)));
        assert_eq!(mb.try_recv(), Some(1));
        assert_eq!(mb.try_send(3), Ok(()));
        assert_eq!(mb.try_recv(), Some(2));
        assert_eq!(mb.try_recv(), Some(3));
        assert_eq!(mb.try_recv(), None);
    }

    #[test]
    fn one_place_holds_one_and_never_spins() {
        // Een brievenbus van één plaats (tot 04-10 de `Ack` van de switch):
        // twee resultaten zonder `try_recv` ertussen. Het tweede is vol, het
        // eerste blijft, en een lege rij zegt daarna gewoon `None` (vóór
        // 29-09 draaide die `try_recv` voor altijd).
        let mb: Mailbox<u32, 1> = Mailbox::new();
        assert_eq!(mb.try_send(1), Ok(()));
        assert_eq!(mb.try_send(2), Err(Full(2)));
        assert_eq!(mb.try_recv(), Some(1));
        assert_eq!(mb.try_recv(), None);
        for i in 0..5 {
            assert_eq!(mb.try_send(i), Ok(()));
            assert_eq!(mb.try_send(99), Err(Full(99)));
            assert_eq!(mb.try_recv(), Some(i));
        }
        assert_eq!(mb.try_recv(), None);
    }

    #[test]
    fn recv_is_woken() {
        let mb: Mailbox<u32, 1> = Mailbox::new();
        let (c, w) = waker();
        let mut f = core::pin::pin!(mb.recv());
        assert_eq!(poll_once(&mut f, &w), Poll::Pending);
        assert_eq!(mb.try_send(9), Ok(()));
        assert_eq!(c.0.load(SeqCst), 1);
        assert_eq!(poll_once(&mut f, &w), Poll::Ready(9));
    }

    #[test]
    fn many_producers_one_consumer() {
        static MB: Mailbox<u64, 64> = Mailbox::new();
        let producers: Vec<_> = (0..4)
            .map(|p| {
                std::thread::spawn(move || {
                    let mut sent = 0u64;
                    let mut i = 0u64;
                    while i < 1000 {
                        if MB.try_send(p * 1000 + i).is_ok() {
                            sent += i;
                            i += 1;
                        } else {
                            std::thread::yield_now();
                        }
                    }
                    sent
                })
            })
            .collect();
        let mut got = 0u64;
        let mut n = 0;
        while n < 4000 {
            if let Some(v) = MB.try_recv() {
                got += v % 1000;
                n += 1;
            } else {
                std::thread::yield_now();
            }
        }
        let sent: u64 = producers.into_iter().map(|h| h.join().unwrap()).sum();
        assert_eq!(got, sent);
        assert!(MB.is_empty());
    }

    // Eén plaats, een zender en een consument op twee cores tegelijk. Tot
    // 19-12 zette de consument `deq` vóór hij het slot las, en zag de zender
    // het volgnummer van zijn eigen vorige element als "leeg": hij schreef
    // het slot over terwijl de consument het nog las, en een element ging
    // verloren (gemeten: element 23 138 van 200 000 kwam nooit aan), of
    // bleven beide kanten voor altijd draaien (het slot terug op "leeg" voor
    // een positie die al voorbij was).
    #[test]
    fn one_place_across_two_cores_keeps_every_element() {
        use std::time::{Duration, Instant};
        const N: u64 = 200_000;
        static MB: Mailbox<u64, 1> = Mailbox::new();
        let t0 = Instant::now();
        let stuck = move || t0.elapsed() > Duration::from_secs(20);
        let sender = std::thread::spawn(move || {
            for i in 0..N {
                let mut v = i;
                while let Err(Full(back)) = MB.try_send(v) {
                    assert!(!stuck(), "the sender spins at {i}");
                    v = back;
                    std::hint::spin_loop();
                }
            }
        });
        for i in 0..N {
            let got = loop {
                if let Some(v) = MB.try_recv() {
                    break v;
                }
                assert!(!stuck(), "the receiver spins at {i}");
                std::hint::spin_loop();
            };
            assert_eq!(got, i, "an element was lost or overwritten");
        }
        sender.join().unwrap();
        assert!(MB.is_empty());
    }

    // Een volle rij: `send` wacht, en de `try_recv` die plaats maakt wekt
    // hem; daarna staat het bericht erin, na wat er al lag.
    #[test]
    fn send_waits_for_room_and_recv_wakes_it() {
        let mb: Mailbox<u32, 1> = Mailbox::new();
        let (c, w) = waker();
        // Plaats: meteen klaar, zonder wachter.
        assert_eq!(
            poll_once(&mut core::pin::pin!(mb.send(1)), &w),
            Poll::Ready(())
        );
        let mut f = core::pin::pin!(mb.send(2));
        assert_eq!(poll_once(&mut f, &w), Poll::Pending);
        assert_eq!(poll_once(&mut f, &w), Poll::Pending, "nog steeds vol");
        assert_eq!(mb.waiting.load(SeqCst), 1, "één wachter, één keer geteld");
        assert_eq!(c.0.load(SeqCst), 0);
        assert_eq!(mb.try_recv(), Some(1));
        assert_eq!(c.0.load(SeqCst), 1, "de plaats wekte de zender");
        assert_eq!(poll_once(&mut f, &w), Poll::Ready(()));
        assert_eq!(mb.waiting.load(SeqCst), 0);
        assert_eq!(mb.try_recv(), Some(2));
        // Geen wachter meer: een recv wekt niemand.
        assert_eq!(mb.try_send(3), Ok(()));
        assert_eq!(mb.try_recv(), Some(3));
        assert_eq!(c.0.load(SeqCst), 1);
    }

    // Een zender die weggaat terwijl hij wacht, geeft zijn plaats terug en
    // neemt zijn bericht mee; de rij houdt wat erin stond.
    #[test]
    fn a_sender_that_leaves_gives_back_its_place() {
        let v = std::rc::Rc::new(());
        let mb: Mailbox<std::rc::Rc<()>, 1> = Mailbox::new();
        let (c, w) = waker();
        assert_eq!(mb.try_send(v.clone()).map_err(|_| ()), Ok(()));
        {
            let mut f = core::pin::pin!(mb.send(v.clone()));
            assert_eq!(poll_once(&mut f, &w), Poll::Pending);
            assert_eq!(std::rc::Rc::strong_count(&v), 3);
        }
        assert_eq!(std::rc::Rc::strong_count(&v), 2, "het bericht ging mee");
        assert_eq!(mb.waiting.load(SeqCst), 0);
        assert!(mb.try_recv().is_some());
        assert_eq!(c.0.load(SeqCst), 0, "niemand meer om te wekken");
        // Al zijn plaatsen zijn weer vrij: SENDERS nieuwe wachters slapen.
        assert_eq!(mb.try_send(v.clone()).map_err(|_| ()), Ok(()));
        let mut fs: Vec<_> = (0..SENDERS).map(|_| Box::pin(mb.send(v.clone()))).collect();
        for f in &mut fs {
            assert_eq!(poll_once(&mut f.as_mut(), &w), Poll::Pending);
        }
        assert_eq!(mb.send_overflows(), 0);
        assert_eq!(c.0.load(SeqCst), 0);
    }

    // Meer wachters dan plaatsen: de extra wekt zichzelf (geteld) en komt
    // er toch in; de anderen worden alle gewekt bij de plaats.
    #[test]
    fn more_waiting_senders_than_places_still_arrive() {
        let mb: Mailbox<usize, 1> = Mailbox::new();
        assert_eq!(mb.try_send(usize::MAX), Ok(()));
        let (c, w) = waker();
        let (extra_c, extra_w) = waker();
        let mut fs: Vec<_> = (0..SENDERS).map(|i| Box::pin(mb.send(i))).collect();
        for f in &mut fs {
            assert_eq!(poll_once(&mut f.as_mut(), &w), Poll::Pending);
        }
        let mut extra = core::pin::pin!(mb.send(SENDERS));
        assert_eq!(poll_once(&mut extra, &extra_w), Poll::Pending);
        assert_eq!(mb.send_overflows(), 1);
        assert_eq!(extra_c.0.load(SeqCst), 1, "hij wekte zichzelf");
        assert_eq!(mb.try_recv(), Some(usize::MAX));
        assert_eq!(c.0.load(SeqCst), SENDERS, "elke wachter met een plaats");
        // Wie het eerst gepolld wordt, wint de plaats; de rest wacht weer.
        assert_eq!(poll_once(&mut extra, &extra_w), Poll::Ready(()));
        let mut got = vec![mb.try_recv().unwrap()];
        while got.len() <= SENDERS {
            for f in &mut fs {
                let _ = poll_once(&mut f.as_mut(), &w);
            }
            got.extend(mb.try_recv());
        }
        got.sort_unstable();
        assert_eq!(got, (0..=SENDERS).collect::<Vec<_>>());
        assert_eq!(mb.waiting.load(SeqCst), 0);
    }

    /// Een draad als core met een executor van één taak: pollt `f` tot hij
    /// klaar is, en slaapt tussendoor tot zijn waker gaat. Een wek die nooit
    /// komt, is na 20 s een fout (er is geen tweede kans: geen timer die
    /// opnieuw pollt). Geeft het aantal keren dat hij moest slapen.
    fn block_on<F: Future>(f: F) -> (F::Output, u64) {
        use std::sync::Arc;
        use std::sync::atomic::AtomicBool;
        use std::task::Wake;
        use std::time::{Duration, Instant};
        struct Unpark {
            woken: AtomicBool,
            thread: std::thread::Thread,
        }
        impl Wake for Unpark {
            fn wake(self: Arc<Self>) {
                self.wake_by_ref();
            }
            fn wake_by_ref(self: &Arc<Self>) {
                self.woken.store(true, SeqCst);
                self.thread.unpark();
            }
        }
        let me = Arc::new(Unpark {
            woken: AtomicBool::new(false),
            thread: std::thread::current(),
        });
        let w = core::task::Waker::from(me.clone());
        let mut f = core::pin::pin!(f);
        let mut naps = 0u64;
        loop {
            if let Poll::Ready(v) = poll_once(&mut f, &w) {
                return (v, naps);
            }
            naps += 1;
            let t0 = Instant::now();
            while !me.woken.swap(false, SeqCst) {
                assert!(t0.elapsed() < Duration::from_secs(20), "a lost wake");
                std::thread::park_timeout(Duration::from_millis(100));
            }
        }
    }

    // Vier zenders op vier "cores" tegen één consument door een rij van
    // twee: elke zender wacht vaak (de rij is bijna altijd vol), geen
    // bericht gaat verloren, de volgorde per zender blijft, en geen wek
    // gaat verloren (`block_on` pollt alleen na een wek).
    #[test]
    fn senders_on_many_cores_wait_and_lose_nothing() {
        const PER: u64 = 20_000;
        const PRODUCERS: u64 = 4;
        static MB: Mailbox<u64, 2> = Mailbox::new();
        let producers: Vec<_> = (0..PRODUCERS)
            .map(|p| {
                std::thread::spawn(move || {
                    let mut naps = 0;
                    for i in 0..PER {
                        naps += block_on(MB.send(p << 32 | i)).1;
                    }
                    naps
                })
            })
            .collect();
        let mut next = [0u64; PRODUCERS as usize];
        let mut recv_naps = 0;
        for _ in 0..PRODUCERS * PER {
            let (v, naps) = block_on(MB.recv());
            recv_naps += naps;
            let (p, i) = ((v >> 32) as usize, v & 0xffff_ffff);
            assert_eq!(i, next[p], "producer {p} out of order");
            next[p] += 1;
        }
        let send_naps: u64 = producers.into_iter().map(|h| h.join().unwrap()).sum();
        assert_eq!(next, [PER; PRODUCERS as usize]);
        assert!(MB.is_empty());
        assert_eq!(MB.waiting.load(SeqCst), 0);
        assert_eq!(MB.send_overflows(), 0);
        // De rij was vol: de zenders hebben echt gewacht.
        assert!(send_naps > 0, "no sender ever waited");
        std::println!("senders waited {send_naps} times, the receiver {recv_naps}");
    }

    // Eén zender en één consument door één plaats, om en om: de smalste
    // kier. Leegt de consument de rij tussen de mislukte `try_send` van de
    // zender en zijn melding, dan vindt alleen de tweede poging de plaats;
    // zonder die poging slapen ze daarna allebei (de consument op een lege
    // rij, de zender op een wek die al voorbij is).
    #[test]
    fn one_sender_one_place_never_loses_the_wake() {
        const N: u64 = 200_000;
        static MB: Mailbox<u64, 1> = Mailbox::new();
        let sender = std::thread::spawn(|| {
            let mut naps = 0;
            for i in 0..N {
                naps += block_on(MB.send(i)).1;
            }
            naps
        });
        for i in 0..N {
            assert_eq!(block_on(MB.recv()).0, i);
        }
        let naps = sender.join().unwrap();
        assert!(naps > 0, "the sender never waited");
        assert_eq!(MB.waiting.load(SeqCst), 0);
    }
}
