#!/bin/sh
# go-1tr.sh — één script voor een bezoek aan Recovery (1TR).
#
#   curl -sSO http://<laptop>:8000/go.sh && sh go.sh
#
# Haalt het image, install.sh en measure.sh van de laptop, draait eerst de
# metingen van deze ronde (measure.sh: wat de laptop nu wil weten), stuurt
# dat log meteen terug, installeert (`install.sh go`, met zijn vragen op de
# terminal), en stuurt het hele log nog eens. Op de laptop luistert een
# ontvanger op :9999 die elke zending als eigen bestand bewaart.
#
# Zo kost één flash één commando, en meet de laptop per ronde mee zonder dat
# er iets overgetypt wordt (de M6, 29-11: elke 1TR-ronde is duur).
HOST="${HOST:-192.168.1.208}"
W=/tmp/hopos
mkdir -p "$W" && cd "$W" || exit 1
LOG="$W/go-$(date +%H%M%S).log"
send() { nc -w 5 "$HOST" 9999 <"$1" >/dev/null 2>&1 || echo "(log niet verstuurd naar $HOST:9999)"; }
get() { curl -sSf -o "$1" "http://$HOST:8000/$1" || { echo "kan $1 niet ophalen van $HOST:8000"; exit 1; }; }

get hopos-apple.img
get install.sh
get measure.sh
{
	echo "== go.sh $(date) op $(hostname 2>/dev/null)"
	ls -la "$W"
	echo "== measure.sh"
	sh measure.sh
} >"$LOG" 2>&1
send "$LOG"
echo "metingen verstuurd; nu installeren"

sh install.sh go </dev/tty 2>&1 | tee -a "$LOG"
echo "== na de installatie" >>"$LOG"
sh measure.sh after >>"$LOG" 2>&1
send "$LOG"
echo "klaar; log verstuurd ($LOG). Herstart de Mac."
