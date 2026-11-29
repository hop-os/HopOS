#!/bin/sh
# De flip over de console op QEMU virt (hopos/src/debugflip.rs): een kern
# zonder Hop en zonder flip-API krijgt een nieuwe kern over zijn UART, zoals
# de M6 over de dockchannel (image/apple/debugflip.py). Groen alleen als:
#
#   kern A    HOPOS_BOOT gen=1 stamp=A en HOPOS_DEBUGFLIP_UP;
#   de bundel HOPOS_DEBUGFLIP_GOT, HOPOS_FLIP_STAGED, HOPOS_DEBUGFLIP_OK en
#             HOPOS_FLIP_JUMP gen=2;
#   kern B    HOPOS_BOOT gen=2 stamp=B en HOPOS_FLIP_BOOT gen=2;
#   de guard  HOPOS_GUARD_SELFTEST ok (cpu::vectors::guarded_read32 op een
#             adres buiten de map geeft None, de kern leeft door).
#
# De UART van QEMU staat op een TCP-poort; dit script leest de console en
# schrijft de bundel met dezelfde kop en dezelfde stukken als debugflip.py.
set -eu
DIR="$(cd "$(dirname "$0")/.." && pwd)"
. "$DIR/tools/lib.sh"
TARGET=aarch64-unknown-none-softfloat
ART="${ART:-$DIR/target/qemu-debugflip}"
rm -rf "$ART"
mkdir -p "$ART"
cd "$DIR"

# Eerst de bundel (stempel B): flip-bundle bouwt zelf, en schrijft dezelfde
# kern-ELF als de build van A hieronder.
HOPOS_STAMP=B sh "$DIR/image/flip-bundle.sh" virt >"$ART/bundle.log" 2>&1 || {
	tail -5 "$ART/bundle.log"
	echo "ROOD: geen bundel"
	exit 1
}
cp "$DIR/target/hopos-virt.flip" "$ART/b.flip"
# Kern C, voor protocol 2 (B -> C met acks per blok).
HOPOS_STAMP=C sh "$DIR/image/flip-bundle.sh" virt >>"$ART/bundle.log" 2>&1 || {
	echo "ROOD: geen bundel C"
	exit 1
}
cp "$DIR/target/hopos-virt.flip" "$ART/c.flip"
HOPOS_STAMP=A cargo build --quiet --release --target "$TARGET" -p hopos --features board-qemuvirt
cp "$DIR/target/$TARGET/release/hopos" "$ART/kern-a.elf"

PORT="$(port 0 CONPORT)"
FPORT="$(port 0 FLIPPORT)"
qemu-system-aarch64 -M virt,gic-version=3,highmem-ecam=off,virtualization=on \
	-cpu cortex-a53 -smp 2 -m 3G -display none -monitor none \
	-serial "tcp:127.0.0.1:$PORT,server=on,wait=on" \
	-global virtio-mmio.force-legacy=false \
	-device virtio-net-device,netdev=n0,bus=virtio-mmio-bus.0 -netdev "user,id=n0,hostfwd=tcp:127.0.0.1:$FPORT-10.0.2.15:5556" \
	-blockdev driver=null-co,node-name=disk0,size=67108864,read-zeroes=on \
	-device virtio-blk-device,drive=disk0,bus=virtio-mmio-bus.1 \
	-append "hopos.debugflip=1 hopos.watchdog=off hopos.guardtest=1" \
	-kernel "$ART/kern-a.elf" -no-reboot 2>"$ART/qemu.err" &
QPID=$!
trap 'kill $QPID 2>/dev/null || true' EXIT INT TERM

python3 - "$PORT" "$ART/b.flip" "$ART/console.log" "$ART/c.flip" "$FPORT" <<'PY'
import hashlib, socket, sys, time
port, bundle, logp, bundle_c = int(sys.argv[1]), sys.argv[2], sys.argv[3], sys.argv[4]
fport = int(sys.argv[5])
data = open(bundle, "rb").read()
sha = hashlib.sha256(data).hexdigest()
for _ in range(100):
    try:
        s = socket.create_connection(("127.0.0.1", port))
        break
    except OSError:
        time.sleep(0.1)
else:
    sys.exit("ROOD: geen verbinding met de UART van QEMU")
s.settimeout(0.2)
log = open(logp, "wb")
buf = bytearray()

def pump(until, secs):
    end = time.time() + secs
    while time.time() < end:
        try:
            b = s.recv(65536)
        except socket.timeout:
            b = b""
        if b:
            buf.extend(b)
            log.write(b)
            log.flush()
        if until.encode() in buf:
            return True
    return False

def need(marker, secs):
    if not pump(marker, secs):
        print(f"ROOD: geen {marker} binnen {secs} s (console in {logp})")
        sys.exit(1)
    print(f"   {marker}")

need("stamp=A", 60)
need("HOPOS_GUARD_SELFTEST ok", 30)
need("HOPOS_DEBUGFLIP_UP", 30)
s.sendall(f"\nHOPFLIP1 {len(data):x} {sha}\n".encode())
time.sleep(0.05)
t0 = time.time()
for i in range(0, len(data), 512):
    s.sendall(data[i:i + 512])
    time.sleep(0.0005)
    pump("\x00never", 0)
print(f"   {len(data)} bytes verstuurd in {time.time() - t0:.1f} s")
for m in ("HOPOS_DEBUGFLIP_GOT", "HOPOS_FLIP_STAGED", "HOPOS_DEBUGFLIP_OK", "HOPOS_FLIP_JUMP gen=2", "HOPOS_FLIP_BOOT gen=2", "stamp=B"):
    need(m, 60)
# Protocol 2: B -> C, blokken van 4 KiB met een ack per blok.
need("HOPOS_DEBUGFLIP_UP", 30)
data = open(bundle_c, "rb").read()
sha = hashlib.sha256(data).hexdigest()
def fnv1a(b):
    h = 0x811C9DC5
    for c in b:
        h = ((h ^ c) * 0x01000193) & 0xFFFFFFFF
    return h
mark = len(buf)
s.sendall(f"\nHOPFLIP2 {len(data):x} {sha} 1000\n".encode())
need("HOPOS_DEBUGFLIP_READY", 10)
blk = 4096
for i in range((len(data) + blk - 1) // blk):
    chunk = data[i * blk:(i + 1) * blk]
    want = f"HOPOS_DEBUGFLIP_ACK {i:x} {fnv1a(chunk):08x}"
    s.sendall(f"D{i:x}\n".encode() + chunk)
    if not pump(want, 10):
        print(f"ROOD: geen goede ack voor blok {i} ({want})")
        sys.exit(1)
s.sendall(b"E\n")
print(f"   protocol 2: {len(data)} bytes, elk blok bevestigd")
for m in ("HOPOS_FLIP_JUMP gen=3", "HOPOS_FLIP_BOOT gen=3", "stamp=C"):
    need(m, 60)
# Over tcp/5556: C -> B, de kop en de bytes in één stroom, "ok" terug.
need("HOPOS_DEBUGFLIP_TCP", 60)
data = open(bundle, "rb").read()
sha = hashlib.sha256(data).hexdigest()
t = socket.create_connection(("127.0.0.1", fport), timeout=30)
t.sendall(f"HOPFLIP1 {len(data):x} {sha}\n".encode() + data)
t.shutdown(socket.SHUT_WR)
reply = b""
end = time.time() + 30
while time.time() < end and not reply.endswith(b"\n"):
    try:
        r = t.recv(64)
    except socket.timeout:
        r = b""
    if not r:
        break
    reply += r
    pump("\x00never", 0)
print(f"   tcp: {len(data)} bytes, antwoord {reply!r}")
for m in ("HOPOS_FLIP_JUMP gen=4", "HOPOS_FLIP_BOOT gen=4", "stamp=B"):
    need(m, 60)
print("GROEN: flip over de console, kern A -> B (protocol 1) -> C (protocol 2) -> B (tcp/5556)")
PY
