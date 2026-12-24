//! De ARM-klok van de Pi's: één vaste klok, de `arm_freq` van config.txt,
//! één keer gezet bij de boot. Er is geen klokbeleid: op de CM5 scheelde
//! terugklokken naar 800 MHz in rust 1 graad (GEMETEN 23-12), en
//! `arm_freq_min` onder de standaard steunt Raspberry Pi niet.
//!
//! Wat wel telt is de turbo van de rest van de chip: 7 tot 8 graden. De
//! firmware start in turbo en een vorige kern kan hem aan laten, dus eerst
//! het minimum zonder skip-turbo (dat zet hem uit) en dan het maximum mét
//! (dat laat hem uit, zoals Linux altijd vraagt).

use driver_vcmail::{CLOCK_ARM, Mbox, Result};

fn fix(m: &mut Mbox) -> Result<u32> {
    let max = m.max_clock_rate(CLOCK_ARM)?;
    let min = m.min_clock_rate(CLOCK_ARM)?;
    m.set_clock_rate(CLOCK_ARM, min, false)?;
    m.set_clock_rate(CLOCK_ARM, max, true)
}

/// Zet de klok vast en zegt welke het werd.
pub(crate) fn start() {
    match crate::MBOX.borrow_mut().as_mut().map(fix) {
        Some(Ok(hz)) => cpu::println!(
            "clock: ARM fixed at {} MHz, turbo off HOPOS_ARM_FIXED",
            hz / 1_000_000
        ),
        Some(Err(e)) => cpu::println!("clock: the VideoCore mailbox: {e} HOPOS_CLOCK_NONE"),
        None => cpu::println!("clock: the VideoCore mailbox is not open HOPOS_CLOCK_NONE"),
    }
}
