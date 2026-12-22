#!/bin/sh
# De kern-flip met slots die niet draaien (docs/flip.md, "Wat meegaat en wat
# achterblijft"): een image dat nog laadt, en een app die net omviel. Geen
# van beide houdt de flip tegen, en wat draait merkt er niets van.
#
# Drie jobs op kern A, dan POST /flip:
#
#   stay   appspike met HOLD=1: draait door;
#   dead   appspike met FAULT=<ip:poort>: valt om als de server zijn
#          verbinding sluit, en dat is 0,25 s nadat de bundel klaarligt. De
#          sprong komt 0,5 s erna: Hop ruimde hem nog niet op;
#   slow   appspike van een server die het eerste verzoek laat druppelen:
#          zijn image is dan nog niet binnen.
#
# Groen alleen als:
#
#   de flip   202, HOPOS_FLIP_LEFT voor het slot van slow, en kern B adopteert
#             de andere drie (HOPOS_FLIP_ADOPT 3 of 3) en komt tot
#             HOPOS_FLIP_SETTLED; geen HOPOS_FATAL en geen tweede koude boot;
#   stay      dezelfde taak op dezelfde start: één keer HOPOS_SLOT_START, en
#             GET /tasks geeft dezelfde id en herstart-teller;
#   dead      Hop ziet zijn val bij kern B, de kern geeft zijn slot vrij;
#   slow      met SLOW=1: start daarna vanzelf (HOPOS_APPSPIKE_DONE).
#             De flip breekt zijn download (de conntrack gaat niet mee), en
#             die stilte ziet Hop alleen als zijn download een stilte-grens
#             heeft. Hop 3.2.1 heeft die niet; zonder SLOW=1 toetst de ring
#             dit niet. Kies de Hop met HOP_DIR en HOP_REV.
#
#   tools/qemu-test-flip-left.sh             TIMEOUT=150 standaard, in seconden
#   KEEP_LOG=pad tools/qemu-test-flip-left.sh  bewaart ook een groene console
#   HOP_DIR=pad, HOP_REV=rev                 de hop-repo (tools/hop-build.sh)
set -eu

DIR="$(cd "$(dirname "$0")/.." && pwd)"
. "$(dirname "$0")/lib.sh"
TIMEOUT="${TIMEOUT:-150}"
TARGET=aarch64-unknown-none-softfloat
scratch qemu-flip-left
ports SYS AGENT LEADER ART SLOW KILL

cd "$DIR"
echo "== bouwen: kern A (stempel A), bundel B (stempel B), appspike, agentd-hopos"
apps appspike
hop_elf
HOPOS_STAMP=B sh "$DIR/image/flip-bundle.sh" virt
cp "$DIR/target/hopos-virt.flip" "$ART/"
SHA="$(cat "$DIR/target/hopos-virt.flip.sha256")"
serve
cat >"$ART/slow.py" <<'PY'
import os, socket, sys, threading, time
slow, kill, art, log = int(sys.argv[1]), int(sys.argv[2]), sys.argv[3], sys.argv[4]
def listen(port):
    s = socket.socket()
    s.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
    s.bind(("127.0.0.1", port))
    s.listen(4)
    return s
# Het image: het eerste verzoek 8 KB per seconde, de volgende meteen.
def image(c, first):
    c.recv(4096)
    b = open(art + "/appspike.elf", "rb").read()
    step = 8192 if first else len(b)
    try:
        c.sendall(b"HTTP/1.1 200 OK\r\nContent-Length: %d\r\n\r\n" % len(b))
        if first:
            open(art + "/slow.asked", "w").close()
        for i in range(0, len(b), step):
            c.sendall(b[i:i + step])
            if first:
                time.sleep(1)
    except OSError:
        pass
    c.close()
# De val van dead: 0,25 s nadat de bundel klaarligt.
def fall(c):
    while b"HOPOS_FLIP_STAGED" not in open(log, "rb").read():
        time.sleep(0.01)
    time.sleep(0.25)
    c.close()
def falls():
    while True:
        c, _ = end.accept()
        threading.Thread(target=fall, args=(c,), daemon=True).start()
srv, end = listen(slow), listen(kill)
threading.Thread(target=falls, daemon=True).start()
n = 0
while True:
    c, _ = srv.accept()
    n += 1
    threading.Thread(target=image, args=(c, n == 1), daemon=True).start()
PY
python3 "$ART/slow.py" "$SLOWPORT" "$KILLPORT" "$ART" "$LOG" >"$ART/slow.log" 2>&1 &
PIDS="$PIDS $!"

echo "== booten op QEMU virt met Hop (tot ${TIMEOUT}s; agent :$AGENTPORT, leader :$LEADERPORT)"
hop_virt HOPOS_STAMP=A

RED="HOPOS_PANIC|HOPOS_FATAL|HOPOS_EXCEPTION|HOPOS_HOP_FAULT|HOPOS_HOP_EXIT|HOPOS_HOP_FAIL|HOPOS_FLIP_REFUSED|HOP_FLIP_FAIL"
FLIP_MARKS="slot 4: .*HOPOS_FLIP_LEFT|HOPOS_FLIP_JUMP gen=2|HOPOS_BOOT gen=2 stamp=B|HOPOS_FLIP_ADOPT 3 of 3 resident\\(s\\)|HOPOS_HOP_RESUMED|HOPOS_FLIP_SETTLED"

job() { # naam poort env
	printf '{"name":"%s","driver":"hop","artifacts":[{"url":"http://10.0.2.2:%s/appspike.elf"}],"memory_limit":33554432,"env":{%s}}' "$1" "$2" "$3"
}
# Alleen wat ná de landing van kern B op de console kwam.
after() { tr -d '\r' <"$LOG" | awk '/HOPOS_FLIP_BOOT/ { f = 1 } f' | grep -q -E "$1"; }
# De taak van job $1 in GET /tasks: id, slot, herstarts en staat.
task() {
	curl -s -m 5 "http://127.0.0.1:$AGENTPORT/tasks" 2>/dev/null | python3 -c '
import json, sys
for t in json.load(sys.stdin):
    if t.get("job_name") == sys.argv[1]:
        print(t["id"], t.get("pid"), t.get("restart_count"), t.get("state"))' "$1" 2>/dev/null || true
}
# dead is opgeruimd, en slow draaide (met SLOW=1).
settled() {
	all "$FLIP_MARKS" && after "slot 3: stopped, partition and core released" || return 1
	[ -z "${SLOW:-}" ] || after "HOPOS_APPSPIKE_DONE pass=9 fail=0"
}
STAGE=boot
STAY=""
NOW=""
FLIP=""
started
while alive; do
	case "$STAGE" in
	boot)
		if has "slot 1: .*HOP_UP"; then
			post_job "$(job stay "$ARTPORT" '"HOLD":"1"')" || break
			STAGE=stay
		fi
		;;
	stay)
		if has "slot 2: HOPOS_APPSPIKE_DONE pass=9 fail=0"; then
			STAY="$(task stay)"
			post_job "$(job dead "$ARTPORT" '"FAULT":"10.0.2.2:'"$KILLPORT"'"')" || break
			STAGE=dead
		fi
		;;
	dead)
		if has "slot 3: .*HOPOS_APPNET_UP"; then
			post_job "$(job slow "$SLOWPORT" '')" || break
			STAGE=slow
		fi
		;;
	slow)
		if [ -e "$ART/slow.asked" ]; then
			sleep 1
			FLIP="$(curl -s -m 60 -w ' HTTP %{http_code}' -X POST -H 'Content-Type: application/json' \
				-d '{"url":"http://10.0.2.2:'"$ARTPORT"'/hopos-virt.flip","sha256":"'"$SHA"'"}' \
				"http://127.0.0.1:$AGENTPORT/flip" 2>&1 || true)"
			STAGE=flip
		fi
		;;
	flip)
		if settled; then
			NOW="$(task stay)"
			break
		fi
		;;
	esac
	step
done
qemu_stop

fail=0
marks "$FLIP_MARKS"
ok() { if eval "$2"; then echo "   ok  $1"; else echo "   ROOD $1"; fail=1; fi; }
ok "POST /flip: $FLIP" 'case "$FLIP" in *"HTTP 202") true ;; *) false ;; esac'
ok "dead viel om vóór de sprong en ging mee" 'tr -d "\r" <"$LOG" | awk "/HOPOS_APPSPIKE_FAULT reading/ { d = 1 } /HOPOS_FLIP_JUMP/ { exit !d }"'
ok "Hop ruimde dead op bij kern B" 'after "slot 3: stopped, partition and core released"'
[ -z "${SLOW:-}" ] || ok "slow startte na de flip vanzelf" 'after "HOPOS_APPSPIKE_DONE pass=9 fail=0"'
ok "stay draaide door: $STAY, daarna $NOW, $(count "HOPOS_SLOT_START slot=2 ") start(s)" '[ -n "$STAY" ] && [ "$STAY" = "$NOW" ] && [ "$(count "HOPOS_SLOT_START slot=2 ")" = 1 ]'
ok "één koude boot" '[ "$(count "HOPOS_BOOT gen=1")" = 1 ]'
reds
took
verdict qemu-flip-left 150
echo "qemu-flip-left groen${SLOW:+ (met slow)}"
