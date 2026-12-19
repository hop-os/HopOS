//! De app-heap: dezelfde allocator als de kern, met de app-core-identiteit.
//!
//! `HEAP.used()` telt de hele app. Een SMP-app die per verzoek of per
//! jobstap een grens bewaakt, meet met [`core_used`]: de bytes in gebruik
//! van wat de eigen core nam (de crate `heap`, "per core"). Op één core is
//! dat hetzelfde getal als `used()`.

pub use heap::{Corrupt, HDR, HeapStats, LockStats, MAX_ALIGN, Walk};

/// De core-identiteit voor de app-allocator.
#[doc(hidden)]
pub struct AppCore;
impl heap::CoreId for AppCore {
    fn id() -> u64 {
        crate::arch::core_id()
    }

    /// De index van deze core binnen de app (0 is de primaire); op de
    /// primaire één lees en één vergelijking.
    fn index() -> usize {
        crate::smp::current()
    }
}

const _: () = assert!(crate::smp::MAX_CORES <= heap::CORES);

/// Vrije lijsten met het app-plafond en SMP-synchronisatie.
pub type Heap = heap::Heap<AppCore>;

/// De heap van dit image, en op het target de global allocator.
#[cfg_attr(all(target_os = "none", not(test)), global_allocator)]
pub static HEAP: Heap = Heap::new();

/// De bytes in gebruik (koppen inbegrepen) van de blokken die de core van
/// de aanroeper nam, wie ze ook teruggeeft. Zonder slot: een paar lezen.
#[must_use]
pub fn core_used() -> usize {
    usize::try_from(HEAP.core_used()).unwrap_or(usize::MAX)
}

/// Als [`core_used`], voor core `core` van de app (0 is de primaire); 0
/// voor een core die de app niet heeft.
#[must_use]
pub fn core_used_of(core: usize) -> usize {
    usize::try_from(HEAP.core_used_of(core)).unwrap_or(usize::MAX)
}
