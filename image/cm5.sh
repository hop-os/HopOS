#!/bin/sh
# Bouw het NVMe-image van HopOS v3 voor de Raspberry Pi Compute Module 5
# (het Pi 5-board met de feature cm5, board/rpi5): hop-agent5.img,
# config.txt, cmdline.txt, de twee CM5-DTB's en het image van Hop op een
# FAT-bootpartitie, met in de MBR de partitie van hopfs erachter. De
# knoppen (APP, GUI, FW, CFG, EXTRA, HOPFS) en het boot-recept staan in
# image/raspi.sh; de eerste boot staat in docs/boards-pi.md ("De CM5").
#
# Uitvoer: target/sd-cm5/ en target/hopos-cm5-nvme.img (MBR + FAT16 +
# de hopfs-partitie tot het einde van de schijf, dd-baar). Met HOPFS= (leeg)
# een gewone kaart: target/hopos-cm5.img.
exec sh "$(dirname "$0")/raspi.sh" cm5
