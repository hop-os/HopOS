#!/usr/bin/env python3
"""debugflip.py — een flip-bundel naar een kern in debugflip-modus.

    python3 image/apple/debugflip.py BUNDEL --net 192.168.1.91
    python3 image/apple/debugflip.py BUNDEL [--dev /dev/cu.kis-100000-ch-0]

De tegenhanger van hopos/src/debugflip.rs (`hopos.debugflip=1`): één regel
`HOPFLIP1 <len hex> <sha256 hex>\\n` en dan de bytes.

- `--net IP`: over tcp/5556, zodra de kern netwerk heeft. Snel (4 MB in
  0,1 s) en zonder verloren bytes; de kern antwoordt `ok` of `fail`.
- Zonder `--net`: over de debugkabel (de dockchannel), het noodpad voor een
  kern zonder netwerk. Langzaam en gedoseerd, want de FIFO van de
  dockchannel is klein en er is geen terugpraat; het antwoord staat op de
  console (image/apple/console-watch.sh). Een `sha256 mismatch` is een te
  snelle lijn: een kleinere --chunk of een grotere --gap.

Bouwen: `HOPOS_STAMP=<naam> sh image/flip-bundle.sh apple-m6`.
"""
import argparse
import glob
import hashlib
import os
import socket
import sys
import termios
import time

p = argparse.ArgumentParser()
p.add_argument("bundle")
p.add_argument("--net", default=None, help="ip of the node: flip over tcp/5556")
p.add_argument("--dev", default=None)
# Het tempo over de kabel: stukjes van 16 met 2 ms ertussen; op vol tempo
# verloor de kis-kant bytes (de M6, 29-11).
p.add_argument("--chunk", type=int, default=16)
p.add_argument("--gap", type=float, default=0.002)
# De kop: de kern peilt buiten een zending elke 20 ms en de RX-FIFO van de
# dockchannel houdt ~12 bytes vast; dus de kop in kleine stukjes.
p.add_argument("--head-chunk", type=int, default=4)
p.add_argument("--head-gap", type=float, default=0.06)
a = p.parse_args()

data = open(a.bundle, "rb").read()
sha = hashlib.sha256(data).hexdigest()

if a.net:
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
# Opvulling: de laatste bytes bleven op de M6 (29-11) in een buffer van de
# kis-kant hangen; een paar regeleinden erachter duwen ze erdoor, en de kern
# leest ze als lege regels.
for _ in range(8):
    os.write(fd, b"\n" * 8)
    time.sleep(0.03)
dt = time.time() - t0
print(f"debugflip: sent {sent} bytes in {dt:.1f} s ({sent / 1024 / max(dt, 1e-3):.0f} KiB/s); see the console for HOPOS_DEBUGFLIP_*", file=sys.stderr)
os.close(fd)
