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
p.add_argument("--chunk", type=int, default=64)
p.add_argument("--gap", type=float, default=0.0)
# De kop: de kern peilt buiten een zending elke 20 ms, en de RX-FIFO van de
# dockchannel houdt ~12 bytes vast (de M6, 29-11: van "PING0-abcdefgh\n"
# kwamen er 12 aan). Dus de kop in stukjes van 8 met 30 ms ertussen; na de
# kop leest de kern in een strakke lus.
p.add_argument("--head-chunk", type=int, default=8)
p.add_argument("--head-gap", type=float, default=0.03)
a = p.parse_args()

data = open(a.bundle, "rb").read()
sha = hashlib.sha256(data).hexdigest()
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
