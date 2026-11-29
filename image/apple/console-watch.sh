#!/bin/sh
# console-watch.sh — de dockchannel van een Mac via Debug USB, altijd.
#
#   sh image/apple/console-watch.sh [LOG] [GLOB]
#
# Eén doorlopend proces: elke 20 ms kijken of het kanaal er is
# (/dev/cu.kis-*-ch-0, na `macvdmtool reboot debugusb`), meteen openen en
# lezen, en bij elke herstart opnieuw. Eén log over alle boots heen, met een
# tijdregel bij elke open en dicht.
#
# Waarom zo (de M6, 29-11): het kanaal verdwijnt bij elke reset en komt
# terug, soms binnen een halve seconde. De eerste versie (een lus van sh die
# per keer python startte en `exists` op het pad peilde) bleef dan op de
# oude, dode descriptor zitten en zag de nieuwe boot niet, en wie traag
# opent mist de eerste regels (iBoot, `hopos x...`). Nu: het device-nummer
# en de inode bij het openen vastleggen, elke ronde vergelijken, en bij een
# fout of een ander device dicht en opnieuw.
#
# Standaard: LOG=target/console-<datum>.log. Stoppen: Ctrl-C.
set -u
DIR="$(cd "$(dirname "$0")/../.." && pwd)"
LOG="${1:-$DIR/target/console-$(date +%Y%m%d).log}"
GLOB="${2:-/dev/cu.kis-*-ch-0}"
mkdir -p "$(dirname "$LOG")"
echo "console-watch: $GLOB -> $LOG" >&2
exec python3 -I - "$LOG" "$GLOB" <<'PY'
import glob, os, select, sys, termios, time

log_path, pattern = sys.argv[1], sys.argv[2]
log = open(log_path, "ab", buffering=0)


def stamp(text):
    log.write(f"--- {text} {time.strftime('%F %T')}.{int(time.time() * 1000) % 1000:03d}\n".encode())


def open_tty(dev):
    fd = os.open(dev, os.O_RDWR | os.O_NOCTTY | os.O_NONBLOCK)
    try:
        a = termios.tcgetattr(fd)
        a[0] = a[1] = a[3] = 0
        a[2] = termios.CS8 | termios.CREAD | termios.CLOCAL
        a[4] = a[5] = termios.B115200
        termios.tcsetattr(fd, termios.TCSANOW, a)
    except termios.error:
        pass
    st = os.fstat(fd)
    return fd, (st.st_rdev, st.st_ino)


fd, ident, dev = None, None, None
while True:
    if fd is None:
        hits = sorted(glob.glob(pattern))
        if not hits:
            time.sleep(0.02)
            continue
        dev = hits[0]
        try:
            fd, ident = open_tty(dev)
        except OSError:
            time.sleep(0.02)
            continue
        stamp(f"open {dev}")
    try:
        r, _, _ = select.select([fd], [], [], 0.05)
        if r:
            b = os.read(fd, 65536)
            if b:
                log.write(b)
                continue
            raise OSError("eof")
        st = os.stat(dev)
        if (st.st_rdev, st.st_ino) != ident:
            raise OSError("replaced")
    except OSError as e:
        try:
            os.close(fd)
        except OSError:
            pass
        fd = None
        stamp(f"closed ({e})")
PY
