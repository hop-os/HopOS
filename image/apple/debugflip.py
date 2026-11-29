#!/usr/bin/env python3
"""debugflip.py — een flip-bundel over de debugkabel naar een draaiende kern.

    python3 image/apple/debugflip.py target/hopos-apple-m6.flip
    python3 image/apple/debugflip.py BUNDEL [--dev /dev/cu.kis-100000-ch-0]
                                            [--chunk 512] [--gap 0.0005]

De tegenhanger van hopos/src/debugflip.rs (`hopos.debugflip=1`): één regel
`HOPFLIP1 <len hex> <sha256 hex>\\n` en dan de bytes, in stukken met een
korte pauze, want de FIFO van de dockchannel is klein en er is geen
terugpraat. Het antwoord staat op de console (`HOPOS_DEBUGFLIP_*`,
`HOPOS_FLIP_*`): image/apple/console-watch.sh leest mee, dit script schrijft
alleen. Een som die niet klopt (`sha256 mismatch`) is een te snelle lijn:
probeer een kleinere --chunk of een grotere --gap.

Bouwen: `HOPOS_STAMP=<naam> sh image/flip-bundle.sh apple-m6`.
"""
import argparse
import glob
import hashlib
import os
import sys
import termios
import time

p = argparse.ArgumentParser()
p.add_argument("bundle")
p.add_argument("--dev", default=None)
# Het tempo binnen een zending: stukjes van 16 met 2 ms ertussen. Op vol
# tempo verloor de kis-kant af en toe een byte, steeds bij een blok van 4096
# keer dezelfde byte (de M6, 29-11: "ACK 100 short fff", twaalf keer); zo
# rustig kwamen alle zendingen heel aan.
p.add_argument("--chunk", type=int, default=16)
p.add_argument("--gap", type=float, default=0.002)
# De kop: de kern peilt buiten een zending elke 20 ms, en de RX-FIFO van de
# dockchannel houdt ~12 bytes vast (de M6, 29-11: van "PING0-abcdefgh\n"
# kwamen er 12 aan). Dus de kop in stukjes van 8 met 30 ms ertussen; na de
# kop leest de kern in een strakke lus.
p.add_argument("--head-chunk", type=int, default=4)
p.add_argument("--head-gap", type=float, default=0.06)
# Protocol 2: blokken met een ack van de kern op de console (de log van
# image/apple/console-watch.sh), en een fout blok gaat opnieuw. Nodig sinds de
# lijn soms een byte verliest (de M6, 29-11: drie van vijf zendingen kregen
# een sha256-mismatch). Alleen een kern met protocol 2 kent HOPFLIP2.
p.add_argument("--proto", type=int, default=1)
# Over het netwerk (de kern luistert op tcp/5556 in debugflip-modus): geen
# pacing, geen verloren bytes; de kern antwoordt "ok" of "fail".
p.add_argument("--net", default=None, help="ip of the node: flip over tcp/5556")
p.add_argument("--blk", type=int, default=4096)
p.add_argument("--log", default=os.path.join(os.path.dirname(os.path.abspath(__file__)), "..", "..", "target", "console-m6.log"))
a = p.parse_args()

data = open(a.bundle, "rb").read()
sha = hashlib.sha256(data).hexdigest()
if a.net:
    import socket
    with socket.create_connection((a.net, 5556), timeout=30) as s:
        t0 = time.time()
        s.sendall(f"HOPFLIP1 {len(data):x} {sha}\n".encode() + data)
        s.shutdown(socket.SHUT_WR)
        reply = s.recv(64).decode(errors="replace").strip()
    print(f"debugflip: {len(data)} bytes over tcp in {time.time() - t0:.1f} s: {reply or 'no reply'}", file=sys.stderr)
    sys.exit(0 if reply == "ok" else 1)

dev = a.dev or (sorted(glob.glob("/dev/cu.kis-*-ch-0")) or [None])[0]
if dev is None:
    sys.exit("debugflip: no /dev/cu.kis-*-ch-0 (macvdmtool reboot debugusb, en de kabel)")
fd = os.open(dev, os.O_WRONLY | os.O_NOCTTY)
try:
    t = termios.tcgetattr(fd)
    t[1] = 0  # oflag: geen \n -> \r\n
    termios.tcsetattr(fd, termios.TCSANOW, t)
except termios.error:
    pass
def fnv1a(b):
    h = 0x811C9DC5
    for c in b:
        h = ((h ^ c) * 0x01000193) & 0xFFFFFFFF
    return h


def paced(b):
    for i in range(0, len(b), a.head_chunk):
        os.write(fd, b[i:i + a.head_chunk])
        time.sleep(a.head_gap)


def wait_for(pattern, since, secs):
    """Een regel in de log van de console na `since` bytes die `pattern` bevat."""
    end = time.time() + secs
    while time.time() < end:
        try:
            with open(a.log, "rb") as f:
                f.seek(since)
                for line in f.read().decode("utf-8", "replace").splitlines():
                    if pattern in line:
                        return line
        except OSError:
            pass
        time.sleep(0.03)
    return None


if a.proto == 2:
    blocks = (len(data) + a.blk - 1) // a.blk
    print(f"debugflip: protocol 2, {blocks} blocks of {a.blk}, acks from {a.log}", file=sys.stderr)
    since = os.path.getsize(a.log)
    paced(f"\nHOPFLIP2 {len(data):x} {sha} {a.blk:x}\n".encode())
    if not wait_for("HOPOS_DEBUGFLIP_READY", since, 5):
        sys.exit("debugflip: no HOPOS_DEBUGFLIP_READY (a kernel without protocol 2? try --proto 1)")
    t0 = time.time()
    resent = 0
    for i in range(blocks):
        chunk = data[i * a.blk:(i + 1) * a.blk]
        want = f"{fnv1a(chunk):08x}"
        for attempt in range(12):
            since = os.path.getsize(a.log)
            os.write(fd, f"D{i:x}\n".encode())
            for j in range(0, len(chunk), a.chunk):
                os.write(fd, chunk[j:j + a.chunk])
                if a.gap:
                    time.sleep(a.gap)
            line = wait_for(f"HOPOS_DEBUGFLIP_ACK {i:x} ", since, 4)
            if line and line.rstrip().endswith(want):
                break
            resent += 1
            time.sleep(0.2)
        else:
            sys.exit(f"debugflip: block {i} would not go over ({line})")
        if i % 32 == 0:
            print(f"debugflip: block {i}/{blocks}, {resent} resent", file=sys.stderr)
    os.write(fd, b"E\n")
    dt = time.time() - t0
    print(f"debugflip: {len(data)} bytes in {dt:.1f} s ({len(data) / 1024 / max(dt, 1e-3):.0f} KiB/s), {resent} block(s) resent; see HOPOS_DEBUGFLIP_*", file=sys.stderr)
    os.close(fd)
    sys.exit(0)

head = f"\nHOPFLIP1 {len(data):x} {sha}\n".encode()
print(f"debugflip: {a.bundle} {len(data)} bytes sha256 {sha[:16]}... -> {dev}", file=sys.stderr)
for i in range(0, len(head), a.head_chunk):
    os.write(fd, head[i:i + a.head_chunk])
    time.sleep(a.head_gap)
time.sleep(0.3)
t0 = time.time()
sent = 0
while sent < len(data):
    n = os.write(fd, data[sent:sent + a.chunk])
    sent += n
    if a.gap:
        time.sleep(a.gap)
    if sent % (256 << 10) < a.chunk:
        print(f"debugflip: {sent >> 10} KiB", file=sys.stderr)
# Opvulling: de laatste bytes van een zending bleven op de M6 (29-11) in een
# buffer van de kis-kant hangen ("quiet after 1331108 of 1331112"); een paar
# regeleinden erachter duwen ze erdoor, en de kern leest ze als lege regels.
for _ in range(8):
    os.write(fd, b"\n" * 8)
    time.sleep(0.03)
dt = time.time() - t0
print(f"debugflip: sent {sent} bytes in {dt:.1f} s ({sent / 1024 / max(dt, 1e-3):.0f} KiB/s); see the console for HOPOS_DEBUGFLIP_*", file=sys.stderr)
os.close(fd)
