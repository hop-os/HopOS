//! De heap op de host: over een gewone buffer, met na elke stap de
//! invarianten van `State` via [`Heap::check`].

use super::{CORES, CoreId, GlobalAlloc, HDR, Layout, MAX_ALIGN, MIN_BLOCK, Walk};
type Heap = super::Heap<TestCore>;
struct TestCore;
impl CoreId for TestCore {
    fn id() -> u64 {
        std::thread_local! { static ID: u64 = {
            static NEXT: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);
            NEXT.fetch_add(1, core::sync::atomic::Ordering::Relaxed)
        }; }
        ID.with(|id| *id)
    }

    fn index() -> usize {
        INDEX.with(std::cell::Cell::get)
    }
}
std::thread_local! {
    /// De core-index van deze thread voor de telling per core: 0, tot een
    /// test hem met [`on_core`] kiest.
    static INDEX: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// Maakt deze thread core `k` voor de telling per core.
fn on_core(k: usize) {
    INDEX.with(|i| i.set(k));
}
use std::vec::Vec;

/// Een heap over een eigen, op een pagina uitgelijnde buffer.
struct Arena {
    _buf: Vec<u8>,
    heap: Heap,
    base: usize,
    size: usize,
}

impl Arena {
    fn new(size: usize) -> Self {
        let mut buf = vec![0u8; size + MAX_ALIGN];
        let raw = buf.as_mut_ptr().expose_provenance();
        let base = (raw + MAX_ALIGN - 1) & !(MAX_ALIGN - 1);
        let heap = Heap::new();
        // SAFETY: `[base, base + size)` ligt in `buf`, dat de arena bezit en
        // dat de test alleen via de heap aanraakt.
        unsafe { heap.init(base, base + size) };
        Self {
            _buf: buf,
            heap,
            base,
            size,
        }
    }

    fn alloc(&self, size: usize, align: usize) -> Option<usize> {
        self.heap.reserve(size, align)
    }

    fn free(&self, p: usize) {
        // SAFETY: de tests geven alleen terug wat ze kregen, of toetsen met
        // opzet een dubbele of vreemde vrijgave binnen de eigen buffer.
        unsafe { self.heap.release(p) }
    }

    fn walk(&self) -> Walk {
        self.heap.check().unwrap()
    }

    /// De maat van het blok met lijf `p`, kop inbegrepen.
    fn block(&self, p: usize) -> u64 {
        self.heap.st.with(|st| st.size(p - HDR)).unwrap() as u64
    }

    /// De tellers per core.
    fn by_core(&self) -> [u64; CORES] {
        core::array::from_fn(|k| self.heap.core_used_of(k))
    }

    /// Alles vrij: één blok over het hele gebied.
    fn assert_whole(&self) {
        let w = self.walk();
        assert_eq!(w.blocks, 1, "{w:?}");
        assert_eq!(w.free_bytes, self.size);
        assert_eq!(self.heap.used(), 0);
    }
}

/// Vult het lijf `[p, p + n)` met `tag`.
fn fill(p: usize, n: usize, tag: u8) {
    // SAFETY: `[p, p + n)` is een lijf dat de heap aan de test gaf en dat
    // nog niet terug is.
    unsafe { core::ptr::write_bytes(core::ptr::with_exposed_provenance_mut::<u8>(p), tag, n) }
}

/// Zijn alle bytes van `[p, p + n)` nog `tag`?
fn intact(p: usize, n: usize, tag: u8) -> bool {
    // SAFETY: als bij `fill`.
    let s = unsafe { core::slice::from_raw_parts(core::ptr::with_exposed_provenance::<u8>(p), n) };
    s.iter().all(|&b| b == tag)
}

#[test]
fn an_empty_heap_refuses_and_counts() {
    let h = Heap::new();
    assert_eq!(h.reserve(8, 8), None);
    assert_eq!(h.stats().failed, 1);
    assert_eq!(h.check(), Ok(Walk::default()));
    // SAFETY: een gebied op 0 of kleiner dan één blok wordt nooit
    // aangeraakt; de heap blijft leeg.
    unsafe {
        h.init(0, 0x1000);
        assert_eq!(h.capacity(), 0);
        h.init(0x1000, 0x1010);
        assert_eq!(h.capacity(), 0);
    }
    assert_eq!(h.reserve(1, 1), None);
}

#[test]
fn blocks_are_aligned_up_to_a_page() {
    let a = Arena::new(64 << 10);
    let p = a.alloc(1, 1).unwrap();
    assert_eq!(p, a.base + HDR);
    assert_eq!(a.heap.used(), MIN_BLOCK as u64);
    for align in [2, 8, 16, 32, 64, 128, 512, 1024, 4096] {
        let q = a.alloc(24, align).unwrap();
        assert_eq!(q % align, 0, "align {align}");
        a.walk();
    }
    // Boven de pagina, of geen macht van twee: geweigerd en geteld.
    assert_eq!(a.alloc(8, 8192), None);
    assert_eq!(a.alloc(8, 48), None);
    assert_eq!(a.alloc(8, 0), None);
    assert_eq!(a.heap.stats().failed, 3);
    a.walk();
}

#[test]
fn every_free_order_coalesces_back_to_one_block() {
    let sizes = [1, 16, 17, 100, 4096, 3, 999, 64, 12_000, 7];
    let orders: [fn(usize) -> Vec<usize>; 3] = [
        |n| (0..n).rev().collect(),                               // LIFO
        |n| (0..n).collect(),                                     // FIFO
        |n| (0..n).step_by(2).chain((1..n).step_by(2)).collect(), // om en om
    ];
    for order in orders {
        let a = Arena::new(256 << 10);
        let ps: Vec<usize> = (0..40)
            .map(|i| a.alloc(sizes[i % sizes.len()], 1 << (i % 7)).unwrap())
            .collect();
        for i in order(ps.len()) {
            a.free(ps[i]);
            a.walk();
        }
        a.assert_whole();
        let s = a.heap.stats();
        assert_eq!((s.allocs, s.frees, s.bad_frees), (40, 40, 0));
    }
}

#[test]
fn holes_are_reused_before_the_tail() {
    let a = Arena::new(128 << 10);
    let ps: Vec<usize> = (0..64).map(|_| a.alloc(240, 16).unwrap()).collect();
    for p in ps.iter().step_by(2) {
        a.free(*p);
    }
    let w = a.walk();
    assert_eq!(w.free_blocks, 32 + 1, "32 gaten en de staart"); // 256-byte gaten
    let holes: Vec<usize> = ps.iter().step_by(2).copied().collect();
    // Past precies in een gat: komt uit een gat (het laatst vrijgegeven,
    // de lijst per klasse is LIFO), niet van de staart.
    let q = a.alloc(240, 16).unwrap();
    assert!(holes.contains(&q));
    assert_eq!(q, ps[62]);
    // Past in geen gat: van de staart, en de gaten blijven.
    let big = a.alloc(4096, 16).unwrap();
    assert!(big > *ps.last().unwrap());
    assert_eq!(a.walk().free_blocks, 31 + 1);
    // Een bezet blok tussen twee gaten vrij: drie worden er één.
    a.free(ps[1]);
    assert_eq!(a.walk().free_blocks, 30 + 1);
    a.free(q);
    assert_eq!(a.walk().free_blocks, 31 + 1);
    for p in ps.iter().skip(3).step_by(2) {
        a.free(*p);
    }
    a.free(big);
    a.assert_whole();
}

#[test]
fn a_double_or_foreign_free_is_ignored_and_counted() {
    let a = Arena::new(16 << 10);
    let p = a.alloc(64, 8).unwrap();
    let q = a.alloc(64, 8).unwrap();
    a.free(p);
    a.free(p);
    a.free(a.base + 8);
    a.free(0);
    a.free(usize::MAX);
    assert_eq!(a.heap.stats().bad_frees, 4);
    a.walk();
    a.free(q);
    a.assert_whole();
}

#[test]
fn global_alloc_hands_out_and_takes_back() {
    let a = Arena::new(16 << 10);
    let l = Layout::from_size_align(100, 64).unwrap();
    // SAFETY: een geldige layout; het blok gaat terug met dezelfde.
    unsafe {
        let p = GlobalAlloc::alloc(&a.heap, l);
        assert!(!p.is_null());
        assert_eq!(p.addr() % 64, 0);
        GlobalAlloc::dealloc(&a.heap, p, l);
        let huge = Layout::from_size_align(1 << 20, 8).unwrap();
        assert!(GlobalAlloc::alloc(&a.heap, huge).is_null());
    }
    a.assert_whole();
}

/// Een xorshift64: deterministisch per zaad, zonder crate.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }

    fn below(&mut self, n: u64) -> usize {
        (self.next() % n) as usize
    }
}

/// Een willekeurig leven van allocaties en vrijgaven: elk lijf wordt
/// gevuld en bij vrijgave nagekeken (een overlap of een kop in een lijf
/// laat een byte omvallen), en om de zoveel stappen de hele heap.
fn stress(seed: u64, ops: usize) {
    const CAP: usize = 1 << 20;
    let a = Arena::new(CAP);
    let mut rng = Rng(seed);
    let mut live: Vec<(usize, usize, u8)> = Vec::new();
    let mut failed = 0u64;
    for op in 0..ops {
        if live.is_empty() || rng.below(100) < 55 {
            let size = match rng.below(100) {
                0..70 => 1 + rng.below(256),
                70..95 => 257 + rng.below(8192 - 256),
                _ => 8193 + rng.below(65536 - 8192),
            };
            let align = [1, 2, 8, 16, 16, 16, 64, 256, 4096][rng.below(9)];
            match a.alloc(size, align) {
                Some(p) => {
                    assert_eq!(p % align, 0);
                    assert!(p >= a.base + HDR && p + size <= a.base + CAP);
                    let tag = (op % 251) as u8;
                    fill(p, size, tag);
                    live.push((p, size, tag));
                }
                None => failed += 1,
            }
        } else {
            let (p, size, tag) = live.swap_remove(rng.below(live.len() as u64));
            assert!(
                intact(p, size, tag),
                "seed {seed} op {op}: payload overwritten"
            );
            a.free(p);
        }
        if op % 97 == 0 {
            let w = a.walk();
            let s = a.heap.stats();
            assert_eq!(w.free_bytes as u64 + s.used, CAP as u64);
        }
    }
    let s = a.heap.stats();
    assert_eq!(s.failed, failed);
    assert!(s.peak <= CAP as u64);
    for (p, size, tag) in live.drain(..) {
        assert!(intact(p, size, tag));
        a.free(p);
    }
    a.assert_whole();
    assert_eq!(a.heap.stats().bad_frees, 0);
}

#[test]
fn seeded_random_stress_keeps_the_invariants() {
    for seed in [1, 42, 0xdead_beef, 0x9e37_79b9_7f4a_7c15] {
        stress(seed, 20_000);
    }
}

#[test]
fn concurrent_allocations_and_cross_thread_frees_keep_ownership() {
    let arena = Arena::new(4 << 20);
    std::thread::scope(|scope| {
        let mut handles = Vec::new();
        for tag in 1..=4u8 {
            let a = &arena;
            handles.push(scope.spawn(move || {
                let mut keep = Vec::new();
                for i in 0..2000 {
                    let p = a.alloc(1024, 64).unwrap();
                    fill(p, 1024, tag);
                    if i % 100 == 0 {
                        keep.push((p, tag));
                    } else {
                        assert!(intact(p, 1024, tag));
                        a.free(p);
                    }
                }
                keep
            }));
        }
        for h in handles {
            for (p, tag) in h.join().unwrap() {
                assert!(intact(p, 1024, tag));
                arena.free(p);
            }
        }
    });
    arena.assert_whole();
    assert_eq!(arena.heap.stats().bad_frees, 0);
}
#[test]
fn reserved_core_identity_cannot_acquire_the_lock() {
    struct Reserved;
    impl CoreId for Reserved {
        fn id() -> u64 {
            u64::MAX
        }
    }
    let h = super::Heap::<Reserved>::new();
    assert!(h.reserve(16, 16).is_none());
}
/// De werklast van Stulp (JSON-waarden, strings, staatskopieën): veel kleine
/// blokken van wisselende maat, door elkaar terug en opnieuw. Geeft de
/// gemiddelde tijd per alloc+free en het aantal lijststappen; draai met
/// `cargo test -p heap --release -- --ignored json_like --nocapture`.
#[test]
#[ignore = "meting, geen toets"]
fn json_like_churn_cost() {
    let a = Arena::new(32 << 20);
    let mut seed = 0x9e37_79b9_7f4a_7c15_u64;
    let mut next = || {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed
    };
    let size = |r: u64| -> usize {
        match r % 100 {
            0..=69 => 8 + (r as usize >> 8) % 56, // korte strings, kleine objecten
            70..=94 => 64 + (r as usize >> 8) % 192, // grotere strings, vecs
            _ => 256 + (r as usize >> 8) % 3840,  // buffers
        }
    };
    let mut live: Vec<usize> = Vec::new();
    for _ in 0..40_000 {
        let r = next();
        live.push(a.alloc(size(r), 8).unwrap());
    }
    let ops: u32 = 400_000;
    let t0 = std::time::Instant::now();
    for _ in 0..ops {
        let r = next();
        let i = (r as usize >> 3) % live.len();
        a.free(live[i]);
        live[i] = a.alloc(size(next()), 8).unwrap();
    }
    let dt = t0.elapsed();
    let w = a.walk();
    std::println!(
        "json_like: {:.0} ns per free+alloc over {ops} ops; free blocks {}",
        dt.as_nanos() as f64 / f64::from(ops),
        w.free_blocks
    );
}

/// De vorm van Stulp (03-10): duizenden vrije blokken van 32 bytes (vraag
/// 16) en dan vragen van 48 (vraag 32), tot de exacte klassen allebei in de
/// klasse 32 tot 63. Draai met
/// `cargo test -p heap --release -- --ignored stulp_shape --nocapture`.
#[test]
#[ignore = "meting, geen toets"]
fn stulp_shape_cost() {
    let a = Arena::new(32 << 20);
    let mut small = Vec::new();
    let mut keep = Vec::new();
    for _ in 0..4547 {
        small.push(a.alloc(16, 8).unwrap());
        // Een bezet blok ertussen, anders smelten de vrije samen.
        keep.push(a.alloc(16, 8).unwrap());
    }
    for b in small {
        a.free(b);
    }
    let ops: u32 = 100_000;
    let mut p = a.alloc(32, 8).unwrap();
    let t0 = std::time::Instant::now();
    for _ in 0..ops {
        a.free(p);
        // Een vraag van 16 neemt het blok van 48 dat net vrijkwam (de rest
        // is kleiner dan een blok), zodat de vraag van 32 geen passend blok
        // vooraan vindt en de 32'ers langs moet, of eroverheen springt.
        keep.push(a.alloc(16, 8).unwrap());
        p = a.alloc(32, 8).unwrap();
    }
    let dt = t0.elapsed();
    let w = a.walk();
    std::println!(
        "stulp_shape: {:.0} ns per free+alloc+alloc met {} vrije blokken",
        dt.as_nanos() as f64 / f64::from(ops),
        w.free_blocks
    );
    a.free(p);
    for b in keep {
        a.free(b);
    }
}

/// Eén alloc en één free van een klein blok, het kaalste paar: wat de
/// boekhouding per operatie kost (de teller per core kwam er 19-12 bij).
/// Met een core-identiteit die niets kost (een constante, zoals de kern), zodat
/// alleen de heap zelf gemeten wordt; de beste van elf rondes, tegen de
/// ruis van de machine. Draai met
/// `cargo test -p heap --release -- --ignored pair_cost --nocapture`.
#[test]
#[ignore = "meting, geen toets"]
fn pair_cost() {
    struct Plain;
    impl CoreId for Plain {
        fn id() -> u64 {
            1
        }
    }
    let mut buf = vec![0u8; (1 << 20) + MAX_ALIGN];
    let raw = buf.as_mut_ptr().expose_provenance();
    let base = (raw + MAX_ALIGN - 1) & !(MAX_ALIGN - 1);
    let h = super::Heap::<Plain>::new();
    // SAFETY: `[base, base + 1 MiB)` ligt in `buf`, dat deze test bezit en
    // alleen via de heap aanraakt.
    unsafe { h.init(base, base + (1 << 20)) };
    let keep = h.reserve(64, 8).unwrap();
    let ops: u32 = 2_000_000;
    let mut best = f64::MAX;
    for _ in 0..11 {
        let t0 = std::time::Instant::now();
        for _ in 0..ops {
            let p = h.reserve(48, 8).unwrap();
            // SAFETY: `p` kwam net uit `reserve` en wordt niet meer gebruikt.
            unsafe { h.release(std::hint::black_box(p)) };
        }
        best = best.min(t0.elapsed().as_nanos() as f64 / f64::from(ops));
    }
    std::println!("pair: {best:.1} ns per alloc+free (best of 11 rounds of {ops})");
    // SAFETY: als hierboven.
    unsafe { h.release(keep) };
}

// ---- De telling per core ----

// Twee threads als twee cores, tegelijk: elk ziet precies zijn eigen
// blokken, de ander niet, en samen zijn ze `used`.
#[test]
fn two_cores_each_count_their_own_blocks() {
    let a = Arena::new(1 << 20);
    let work = |k: usize, size: usize, n: usize| {
        on_core(k);
        let before = a.heap.core_used();
        let mine: Vec<usize> = (0..n).map(|_| a.alloc(size, 8).unwrap()).collect();
        let bytes: u64 = mine.iter().map(|p| a.block(*p)).sum();
        assert_eq!(a.heap.core_used() - before, bytes);
        (mine, bytes)
    };
    let (one, two) = std::thread::scope(|s| {
        let one = s.spawn(|| work(1, 100, 300));
        let two = s.spawn(|| work(2, 200, 150));
        (one.join().unwrap(), two.join().unwrap())
    });
    assert_eq!(one.1, 300 * 128);
    assert_eq!(two.1, 150 * 224);
    let c = a.by_core();
    assert_eq!((c[0], c[1], c[2]), (0, one.1, two.1));
    assert_eq!(c.iter().sum::<u64>(), a.heap.used());
    // Een core die de heap niet kent, telt als 0 en leest als 0.
    assert_eq!(a.heap.core_used_of(CORES), 0);
    on_core(CORES + 3);
    let p = a.alloc(16, 8).unwrap();
    assert_eq!(a.heap.core_used_of(0), a.block(p));
    a.free(p);
    for p in one.0.into_iter().chain(two.0) {
        a.free(p);
    }
    assert_eq!(a.by_core(), [0; CORES]);
    a.assert_whole();
}

// Een blok dat core 1 nam en core 2 teruggeeft: de teller van core 1 is
// terug waar hij was, en die van core 2 heeft nooit bewogen.
#[test]
fn a_block_taken_on_one_core_and_freed_on_another_leaves_no_drift() {
    let a = Arena::new(1 << 20);
    on_core(2);
    let own = a.alloc(64, 8).unwrap();
    let two = a.heap.core_used();
    assert_eq!(two, a.block(own));
    for round in 0..1000usize {
        let p = std::thread::scope(|s| {
            s.spawn(|| {
                on_core(1);
                let p = a.alloc(32 + round % 900, 8).unwrap();
                assert_eq!(a.heap.core_used(), a.block(p));
                p
            })
            .join()
            .unwrap()
        });
        assert_eq!(a.heap.core_used_of(2), two);
        a.free(p);
        assert_eq!(a.heap.core_used_of(1), 0);
        assert_eq!(a.heap.core_used_of(2), two);
    }
    a.free(own);
    assert_eq!(a.by_core(), [0; CORES]);
    a.assert_whole();
}

// Vier cores, lang door elkaar: elk neemt en geeft terug, en een deel van
// de blokken gaat via een rij naar wie hem maar pakt. Na afloop klopt elke
// teller met de blokken van die core die nog leven, en na de laatste
// vrijgave staat alles op nul.
#[test]
fn a_long_churn_over_four_cores_ends_at_the_right_counts() {
    use std::sync::Mutex;
    const THREADS: usize = 4;
    const OPS: usize = 30_000;
    let a = Arena::new(8 << 20);
    // Blokken onderweg naar een andere core: (lijf, core die het nam).
    let passed: Mutex<Vec<(usize, usize)>> = Mutex::new(Vec::new());
    let held: Vec<Vec<usize>> = std::thread::scope(|s| {
        let handles: Vec<_> = (0..THREADS)
            .map(|t| {
                let (a, passed) = (&a, &passed);
                s.spawn(move || {
                    let core = t + 1;
                    on_core(core);
                    let mut seed = 0x9e37_79b9_7f4a_7c15_u64 ^ ((core as u64) << 32);
                    let mut next = move || {
                        seed ^= seed << 13;
                        seed ^= seed >> 7;
                        seed ^= seed << 17;
                        seed as usize
                    };
                    let mut mine: Vec<usize> = Vec::new();
                    for _ in 0..OPS {
                        let r = next();
                        match r % 8 {
                            0..=3 => {
                                if let Some(p) = a.alloc(8 + (r >> 8) % 2000, 8) {
                                    mine.push(p);
                                }
                            }
                            4 | 5 if !mine.is_empty() => {
                                a.free(mine.swap_remove((r >> 8) % mine.len()));
                            }
                            6 if !mine.is_empty() => {
                                let p = mine.swap_remove((r >> 8) % mine.len());
                                passed.lock().unwrap().push((p, core));
                            }
                            _ => {
                                // Van een andere core, of van onszelf terug.
                                let got = passed.lock().unwrap().pop();
                                if let Some((p, _)) = got {
                                    a.free(p);
                                }
                            }
                        }
                    }
                    mine
                })
            })
            .collect();
        handles.into_iter().map(|h| h.join().unwrap()).collect()
    });
    let passed = passed.into_inner().unwrap();
    let mut want = [0u64; CORES];
    for (t, mine) in held.iter().enumerate() {
        want[t + 1] += mine.iter().map(|p| a.block(*p)).sum::<u64>();
    }
    for (p, core) in &passed {
        want[*core] += a.block(*p);
    }
    assert!(want[1..=THREADS].iter().all(|n| *n > 0), "{want:?}");
    assert_eq!(a.by_core(), want);
    assert_eq!(want.iter().sum::<u64>(), a.heap.used());
    a.walk();
    // Alles terug, vanaf nog een andere core.
    on_core(9);
    for p in held
        .into_iter()
        .flatten()
        .chain(passed.into_iter().map(|(p, _)| p))
    {
        a.free(p);
    }
    assert_eq!(a.by_core(), [0; CORES]);
    assert_eq!(a.heap.used(), 0);
    assert_eq!(a.heap.stats().bad_frees, 0);
    a.assert_whole();
}

// Een nieuwe `init` begint de telling opnieuw.
#[test]
fn init_starts_the_counts_per_core_again() {
    let a = Arena::new(1 << 16);
    on_core(4);
    let _lost = a.alloc(100, 8).unwrap();
    assert!(a.heap.core_used() > 0);
    // SAFETY: hetzelfde gebied van de arena; het oude blok wordt niet meer
    // gebruikt.
    unsafe { a.heap.init(a.base, a.base + a.size) };
    assert_eq!(a.by_core(), [0; CORES]);
    a.assert_whole();
}
