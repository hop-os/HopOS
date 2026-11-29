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
//! Aan met `hopos.debugflip=1`, alleen op een board dat zijn console kan
//! lezen (`Board::CONSOLE_READS`). Tijdens de ontvangst leest de taak in een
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
    if BOARD.boot_param("hopos.debugflip") != "1" {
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
    // Wat er binnenkwam, voor de regel om de paar seconden: de M6 (29-11)
    // kreeg 1,3 MB van de laptop en de kern meldde niets; ziet de kern
    // überhaupt bytes, en welke?
    let (mut total, mut reported) = (0u64, 0u64);
    let mut first = [0u8; 16];
    let mut since = cpu::idle::now();
    let mut report = cpu::idle::now();
    loop {
        while let Some(c) = BOARD.console_read() {
            if let Some(slot) = usize::try_from(total).ok().and_then(|i| first.get_mut(i)) {
                *slot = c;
            }
            total += 1;
            if c == b'\n' || c == b'\r' {
                if let Some((len, sha)) = header(&line) {
                    receive(len, &sha);
                } else if let Some((len, sha, blk)) = header2(&line) {
                    session2(len, &sha, blk);
                }
                line.clear();
            } else if line.len() < 160 {
                line.push(c);
            } else {
                line.clear();
            }
        }
        let now = cpu::idle::now();
        if now.saturating_sub(report) > 5_000_000_000 {
            BOARD.bringup_report();
            report = now;
        }
        if total != reported && now.saturating_sub(since) > 2_000_000_000 {
            println!(
                "debugflip: {total} byte(s) received so far, the first {:02x?} HOPOS_DEBUGFLIP_RX",
                first
                    .get(..usize::try_from(total.min(16)).unwrap_or(0))
                    .unwrap_or_default()
            );
            reported = total;
            since = now;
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

/// De kop van protocol 2: `HOPFLIP2 <len> <sha256> <blokmaat>` (hex).
fn header2(line: &[u8]) -> Option<(usize, [u8; 32], usize)> {
    let rest = line.strip_prefix(b"HOPFLIP2 ")?;
    let text = core::str::from_utf8(rest).ok()?;
    let mut it = text.split_ascii_whitespace();
    let (len_s, sha_s, blk_s) = (it.next()?, it.next()?, it.next()?);
    if it.next().is_some() {
        return None;
    }
    let one = alloc::format!("HOPFLIP1 {len_s} {sha_s}");
    let (len, sha) = header(one.as_bytes())?;
    let blk = usize::from_str_radix(blk_s, 16).ok()?;
    (256..=65536).contains(&blk).then_some((len, sha, blk))
}

/// FNV-1a over 32 bits: de som van een blok, zelfde aan beide kanten.
fn fnv1a(b: &[u8]) -> u32 {
    b.iter().fold(0x811c_9dc5u32, |h, &c| {
        (h ^ u32::from(c)).wrapping_mul(0x0100_0193)
    })
}

/// Eén regel van de console, met een grens in tijd; `None` na `ns` stilte.
fn read_line(buf: &mut Vec<u8>, ns: u64) -> Option<()> {
    buf.clear();
    let now = cpu::idle::now;
    let mut last = now();
    loop {
        match BOARD.console_read() {
            Some(b'\n' | b'\r') if !buf.is_empty() => return Some(()),
            Some(b'\n' | b'\r') => {}
            Some(c) => {
                if buf.len() < 64 {
                    buf.push(c);
                }
                last = now();
            }
            None if now().saturating_sub(last) > ns => return None,
            None => {}
        }
    }
}

/// Protocol 2 (de M6, 29-11: drie van vijf zendingen kregen een sha256-
/// mismatch, de lijn verliest soms een byte): de laptop stuurt per blok
/// `D<index hex>\n` en het blok, de kern meldt `HOPOS_DEBUGFLIP_ACK
/// <index> <fnv1a>` (of `short`), de laptop leest dat uit de log van de
/// console en stuurt een fout blok opnieuw; `E\n` sluit af en dan toetst
/// `flip::prepare` de som van het geheel. De executor staat zolang stil.
fn session2(len: usize, sha: &[u8; 32], blk: usize) {
    let mut buf: Vec<u8> = Vec::new();
    if buf.try_reserve_exact(len).is_err() {
        println!("debugflip: no {len} bytes on the heap for the bundle HOPOS_DEBUGFLIP_FAIL");
        return;
    }
    buf.resize(len, 0);
    let blocks = len.div_ceil(blk);
    println!(
        "debugflip: protocol 2, {len} bytes in {blocks} block(s) of {blk} HOPOS_DEBUGFLIP_READY"
    );
    let now = cpu::idle::now;
    let t0 = now();
    let mut line: Vec<u8> = Vec::new();
    let mut good = 0usize;
    loop {
        if read_line(&mut line, 30_000_000_000).is_none() {
            println!("debugflip: protocol 2 went quiet, {good} block(s) in HOPOS_DEBUGFLIP_FAIL");
            return;
        }
        if line.as_slice() == b"E" {
            break;
        }
        let Some(idx) = line
            .strip_prefix(b"D")
            .and_then(|h| core::str::from_utf8(h).ok())
            .and_then(|h| usize::from_str_radix(h, 16).ok())
            .filter(|&i| i < blocks)
        else {
            continue;
        };
        let start = idx * blk;
        let n = blk.min(len - start);
        let mut got = 0usize;
        let mut last = now();
        while got < n {
            match BOARD.console_read() {
                Some(c) => {
                    if let Some(slot) = buf.get_mut(start + got) {
                        *slot = c;
                    }
                    got += 1;
                    last = now();
                }
                None if now().saturating_sub(last) > 1_000_000_000 => break,
                None => {}
            }
        }
        if got < n {
            println!("debugflip: HOPOS_DEBUGFLIP_ACK {idx:x} short {got:x}");
            continue;
        }
        let sum = buf.get(start..start + n).map_or(0, fnv1a);
        good += 1;
        println!("debugflip: HOPOS_DEBUGFLIP_ACK {idx:x} {sum:08x}");
    }
    let ms = now().saturating_sub(t0) / 1_000_000;
    println!(
        "debugflip: {len} bytes in {ms} ms ({} KB/s), handing them to the flip HOPOS_DEBUGFLIP_GOT",
        (len as u64 * 1000) / ms.max(1) / 1024
    );
    let b = kern::system::FlipBundle {
        slot: kern::Slot::FIRST,
        base: buf.as_ptr() as u64,
        len: len as u64,
    };
    match flip::prepare(&b, sha) {
        Ok(()) => println!("debugflip: accepted, the flip task jumps HOPOS_DEBUGFLIP_OK"),
        Err(e) => println!("debugflip: refused ({e}) HOPOS_DEBUGFLIP_FAIL"),
    }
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

/// Of de tcp-listener mag: dezelfde vlag als de kabel.
pub(crate) fn tcp_enabled() -> bool {
    BOARD.boot_param("hopos.debugflip") == "1"
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fnv_matches_the_laptop() {
        // Python: h = 0x811c9dc5; h = ((h ^ b) * 0x01000193) & 0xffffffff
        assert_eq!(fnv1a(b""), 0x811c_9dc5);
        assert_eq!(fnv1a(b"a"), 0xe40c_292c);
    }

    #[test]
    fn the_header_is_one_strict_line() {
        let sha = "00".repeat(31) + "ff";
        let ok = format!("HOPFLIP1 13f000 {sha}");
        let (len, s) = header(ok.as_bytes()).unwrap();
        assert_eq!((len, s[31], s[0]), (0x13f000, 0xff, 0));
        assert!(header(b"HOPFLIP1 0 00").is_none());
        assert!(header(format!("HOPFLIP1 zz {sha}").as_bytes()).is_none());
        assert!(header(format!("HOPFLIP2 10 {sha}").as_bytes()).is_none());
        assert!(header(format!("HOPFLIP1 10 {sha} extra").as_bytes()).is_none());
        assert!(header(format!("HOPFLIP1 {:x} {sha}", MAX + 1).as_bytes()).is_none());
    }
}
