//! De flip over de debugkabel: een nieuwe kern via de console, zonder net.
//!
//! Zoals m1n1 een image over zijn proxy laadt, maar met het eigen mechaniek
//! van de kern: de laptop stuurt een flip-bundel (`image/flip-bundle.sh`)
//! over de console (op Apple de dockchannel, via Debug USB:
//! `image/apple/debugflip.py`), en deze taak geeft hem aan dezelfde haak die
//! Hop gebruikt (`flip::prepare`: som, ABI, switch-code, relocatie, staging);
//! de sprong is daarna die van de flip-taak. Zo kost een ronde op een board
//! zonder netwerk geen bezoek aan Recovery meer (de M6, 29-11).
//!
//! Het protocol is één regel en dan de bytes:
//!
//! ```text
//! HOPFLIP1 <lengte in hex> <sha256 in hex>\n<lengte bytes>
//! ```
//!
//! Gereedschap voor de bring-up van een nieuw board, standaard niet
//! ingebouwd: de cargo-feature `debugflip` (`FEATURES=debugflip`) plus
//! `hopos.debugflip=1`, alleen op een board dat zijn console kan lezen
//! (`Board::CONSOLE_READS`). Met de vlag aan is tcp/5556 een kernvervanging
//! zonder sleutel en zijn NIC- en schijffouten niet fataal: nooit in
//! productie. Tijdens de ontvangst leest de taak in een
//! strakke lus (de FIFO van de dockchannel is klein); de executor staat dan
//! even stil. Een stilte van [`STALL`] breekt de ontvangst af. Elke uitkomst
//! staat in één regel (`HOPOS_DEBUGFLIP_*`).

use crate::{BOARD, Machine, flip};
use alloc::vec::Vec;
use board::Board;
use core::time::Duration;
use cpu::println;
use executor::Executor;

/// De kop van een zending.
const MAGIC: &[u8] = b"HOPFLIP1 ";
/// Groter dan dit neemt de taak niet aan (een bundel is een paar MB).
const MAX: usize = 32 << 20;
/// Zo lang mag de lijn stil zijn midden in een zending.
const STALL: u64 = 5_000_000_000;
/// De peiling van de console buiten een zending.
const IDLE: Duration = Duration::from_millis(20);

/// Spawnt de taak als `hopos.debugflip=1` en het board kan lezen.
#[inline(never)] // eigen frame, niet in dat van `setup` (main.rs)
pub(crate) fn start(exec: &'static Executor) {
    if BOARD.boot_param("hopos.guardtest") == "1" {
        guard_selftest();
    }
    if !crate::debugflip_mode() {
        return;
    }
    if !<Machine as Board>::CONSOLE_READS {
        println!("debugflip: this board cannot read its console HOPOS_DEBUGFLIP_NONE");
        return;
    }
    if let Err(e) = exec.spawn(run(exec)) {
        println!("debugflip: task not spawned ({e:?})");
    }
}

/// De zelftest van `cpu::vectors::guarded_read32` (`hopos.guardtest=1`):
/// een lees ver buiten de identity map (256 TiB) moet een abort zijn die de
/// guard opvangt, en de kern leeft door.
fn guard_selftest() {
    let far = cpu::vectors::guarded_read32(0xffff_0000_0000);
    let ok = far.is_none();
    println!(
        "debugflip: guard self-test, a read at 256 TiB gives {far:?}: {} HOPOS_GUARD_SELFTEST {}",
        if ok { "caught" } else { "NOT caught" },
        if ok { "ok" } else { "FAIL" }
    );
}

/// Leest regels van de console en neemt een zending aan.
async fn run(exec: &'static Executor) {
    println!(
        "debugflip: listening on the console for HOPFLIP1 <len> <sha256> (image/apple/debugflip.py) HOPOS_DEBUGFLIP_UP"
    );
    let mut line: Vec<u8> = Vec::new();
    loop {
        while let Some(c) = BOARD.console_read() {
            if c == b'\n' || c == b'\r' {
                if let Some((len, sha)) = header(&line) {
                    receive(len, &sha);
                }
                line.clear();
            } else if line.len() < 160 {
                line.push(c);
            } else {
                line.clear();
            }
        }
        exec.after(IDLE).await;
    }
}

/// `HOPFLIP1 <len> <sha256>`: de lengte en de som, of `None`.
pub(crate) fn header(line: &[u8]) -> Option<(usize, [u8; 32])> {
    let rest = line.strip_prefix(MAGIC)?;
    let text = core::str::from_utf8(rest).ok()?;
    let mut it = text.split_ascii_whitespace();
    let len = usize::from_str_radix(it.next()?, 16).ok()?;
    let hex = it.next()?.as_bytes();
    if hex.len() != 64 || it.next().is_some() || len == 0 || len > MAX {
        return None;
    }
    let mut sha = [0u8; 32];
    for (b, pair) in sha.iter_mut().zip(hex.chunks_exact(2)) {
        let s = core::str::from_utf8(pair).ok()?;
        *b = u8::from_str_radix(s, 16).ok()?;
    }
    Some((len, sha))
}

/// Ontvangt `len` bytes in een strakke lus en geeft ze aan `flip::prepare`.
fn receive(len: usize, sha: &[u8; 32]) {
    let mut buf: Vec<u8> = Vec::new();
    if buf.try_reserve_exact(len).is_err() {
        println!("debugflip: no {len} bytes on the heap for the bundle HOPOS_DEBUGFLIP_FAIL");
        return;
    }
    let now = cpu::idle::now;
    let t0 = now();
    let mut last = t0;
    while buf.len() < len {
        match BOARD.console_read() {
            Some(c) => {
                buf.push(c);
                last = now();
            }
            None if now().saturating_sub(last) > STALL => {
                println!(
                    "debugflip: the line went quiet after {} of {len} bytes HOPOS_DEBUGFLIP_FAIL",
                    buf.len()
                );
                return;
            }
            None => {}
        }
    }
    hand_over(&buf, sha, now().saturating_sub(t0));
}

/// De ontvangen bundel naar de flip, met hoe lang het duurde. Ook voor de
/// listener op tcp (net.rs, [`TCP_PORT`]). `true` als de flip hem nam.
pub(crate) fn hand_over(buf: &[u8], sha: &[u8; 32], ns: u64) -> bool {
    let (len, ms) = (buf.len(), ns / 1_000_000);
    println!(
        "debugflip: {len} bytes in {ms} ms ({} KB/s), handing them to the flip HOPOS_DEBUGFLIP_GOT",
        (len as u64 * 1000) / ms.max(1) / 1024
    );
    let b = kern::system::FlipBundle {
        slot: kern::Slot::FIRST,
        base: buf.as_ptr() as u64,
        len: len as u64,
    };
    // `prepare` toetst de som, legt het beeld plat in de staging en
    // relokeert het daar: na `Ok` heeft de flip `buf` niet meer nodig.
    match flip::prepare(&b, sha) {
        Ok(()) => {
            println!("debugflip: accepted, the flip task jumps HOPOS_DEBUGFLIP_OK");
            true
        }
        Err(e) => {
            println!("debugflip: refused ({e}) HOPOS_DEBUGFLIP_FAIL");
            false
        }
    }
}

/// De poort voor een flip over het netwerk in debugflip-modus: dezelfde kop
/// (`HOPFLIP1 <len> <sha256>\n`) en dan de bytes, over tcp (de M6, 29-11:
/// de kabel verliest bytes, het netwerk niet). Alleen met
/// `hopos.debugflip=1`; zonder Hop is er geen andere weg om te flippen.
pub(crate) const TCP_PORT: u16 = 5556;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_header_is_one_strict_line() {
        let sha = "00".repeat(31) + "ff";
        let ok = format!("HOPFLIP1 13f000 {sha}");
        let (len, s) = header(ok.as_bytes()).unwrap();
        assert_eq!((len, s[31], s[0]), (0x13f000, 0xff, 0));
        assert!(header(b"HOPFLIP1 0 00").is_none());
        assert!(header(format!("HOPFLIP1 zz {sha}").as_bytes()).is_none());
        assert!(header(format!("HOPFLIP1 10 {sha} extra").as_bytes()).is_none());
        assert!(header(format!("HOPFLIP1 {:x} {sha}", MAX + 1).as_bytes()).is_none());
    }
}
