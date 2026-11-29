#!/bin/sh
# console-watch.sh — de dockchannel van een Mac via Debug USB, altijd.
#
#   sh image/apple/console-watch.sh [LOG] [DEV]
#
# Wacht tot het kanaal er is (/dev/cu.kis-100000-ch-0, na `macvdmtool
# [reboot] debugusb`), leest tot het verdwijnt (een herstart, een reset) en
# wacht dan op het volgende: één log over alle boots heen, met een
# tijdregel bij elke open en dicht. Geen pyserial nodig (de M6, 29-11: het
# kanaal verdwijnt bij elke herstart en kwam soms pas na opnieuw insteken
# terug; een lezer die na één boot stopt, mist de volgende).
#
# Standaard: LOG=target/console-<datum>.log. Stoppen: Ctrl-C.
set -u
DIR="$(cd "$(dirname "$0")/../.." && pwd)"
LOG="${1:-$DIR/target/console-$(date +%Y%m%d).log}"
DEV="${2:-/dev/cu.kis-100000-ch-0}"
mkdir -p "$(dirname "$LOG")"
echo "console-watch: $DEV -> $LOG" >&2
while :; do
	if [ -e "$DEV" ]; then
		echo "--- open $(date '+%F %T') $DEV" >>"$LOG"
		python3 -I - "$DEV" >>"$LOG" 2>/dev/null <<'PY'
import os, select, sys, termios
fd = os.open(sys.argv[1], os.O_RDWR | os.O_NOCTTY | os.O_NONBLOCK)
a = termios.tcgetattr(fd)
a[0] = a[1] = a[3] = 0
a[2] = termios.CS8 | termios.CREAD | termios.CLOCAL
a[4] = a[5] = termios.B115200
termios.tcsetattr(fd, termios.TCSANOW, a)
out = sys.stdout.buffer
while os.path.exists(sys.argv[1]):
    r, _, _ = select.select([fd], [], [], 0.5)
    if r:
        try:
            b = os.read(fd, 4096)
        except (BlockingIOError, OSError):
            continue
        if not b:
            break
        out.write(b)
        out.flush()
PY
		echo "--- closed $(date '+%F %T')" >>"$LOG"
	else
		sleep 0.3
	fi
done
