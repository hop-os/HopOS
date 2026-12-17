# Raspberry Pi 4 en 5 op HopOS v3

Alles over de Pi 4 (BCM2711) en de Pi 5 (BCM2712) hieronder is op de host
getest en bouwt voor het target; de Pi 4-kern boot bovendien op QEMU `raspi4b` tot de
executor-tik. Op ijzer (07-11, rc7 en de fixes van rc8): de Pi 5 en de Pi 4
(8 GB, rev 1.5) boten koud en flippen warm, met Hop door de flip heen. De
Pi 4 vroeg twee dingen die QEMU niet zag: de kern zet GPIO14/15 zelf op de
PL011 (ALT0) en de baud uit de klok (de firmware laat de pins op de
mini-UART, ook met `disable-bt`), en de GENET houdt zijn MAC in soft reset
met lokale loopback tot de link er is (zonder PHY-klok is een UMAC-toegang
een SError). De metingen
(07-07 tot 21-09) staan in het commentaar van de code; deze checklist zegt
per stap wat de console moet tonen en wat een afwijking betekent.

## Wat er is

| Deel | Waar | Getest |
| --- | --- | --- |
| Gedeeld Pi-board: de ingang op 0x80000 (EL2-init, cache-invalidate, event-stream), de DTB uit x0, de geheugenkaart uit de DTB (runtime bij de vaste tabel), de pool, de staging uit `/chosen/linux,initrd-*`, `hopos.*` uit de cmdline, de mailbox, de GIC-400 via `cpu::irq`, de CNTHP-lijn van de OS-core | `board/raspi` | 10 host-tests: kaart (1 en 8 GB Pi 4), pool, slot-plan, staging, cmdline, MAC, DTB-status |
| Pi 4: adressen, A72-nummering (aff0), vaste tabellen (GB0 en GB3), GENET-probe | `board/rpi4` | 2 host-tests, const-asserties op de tabellen; QEMU `raspi4b` |
| Pi 5: adressen, A76-nummering (aff1), vaste tabellen (GB0, 64, 65, 110, 124), de RP1-keten en de NIC-interrupt via de MIP | `board/rpi5` | 4 host-tests, const-asserties op tabellen en adressen |
| Pi 5: de NVMe op de externe PCIe x1 (pcie1) als schijf onder hopfs: de RC met zijn eigen adresplan, de BAR's, MSI-X via MIP1, de zelftest van de lijn ("De NVMe op pcie1" hieronder). NIET OP IJZER (17-12) | `board/rpi5/src/nvme.rs`, `driver/nvme` (`new_behind`), `driver/brcmpcie` (`Qos::Fifo`, `with_safe_clkreq`, `park`) | 12 host-tests: het plan tegen de DTB van de kaart, RESCAL één keer, geen link (300 ms, poort geparkeerd), een geërfde link, de endpoint met echte BAR-maskers (schijf, traag, stil, iets anders, te groot), vector 0 naar MIP1, de diagnose, de weg over de echte RC-driver; de NVMe-driver zelf met de bus-verschuiving in `driver/nvme` |
| VideoCore-mailbox: temperatuur, klokken, board-MAC, framebuffer | `driver/vcmail` | 7 host-tests (bericht-indeling, respons-codes, de "pending"-regel, een rondgang met een nep-firmware) |
| GIC-400 als `cpu::irq::Controller`, plus de kick van de OS-core: SGI 8 via GICD_SGIR, de GICC_HPPIR-peek, de EOI met de bron-core | `driver/gicv2`, `board/raspi` (`KICK_SGI`, `os_bell`, `kick_self`) | 5 host-tests op nep-GICD/GICC; QEMU `raspi4b`: `HOPOS_OS_SELFTEST ok` |
| GENET v5 (Pi 4) | `driver/nic/genet` | 9 host-tests: reset met DMA-stopbevestiging, ringen die de hardwaretellers volgen, QTAG, PROD-wrap, volle ring, RX-pad en foute frames, MDIO |
| Cadence GEM (Pi 5) | `driver/nic/gem` | 7 host-tests: ringen met de bus-offset, DBW uit DCFG1, AMP, TX-overdracht, RX en rearm, de expliciete ISR-ack |
| Broadcom-STB PCIe-RC (Pi 5: pcie2 naar de RP1 en pcie1 naar de NVMe; en de BCM2711-variant) | `driver/brcmpcie` | 13 host-tests: window-codering, setup (UBUS, PLL, burst, VDM), het plan van pcie1 (FIFO-QoS, geen VDM), de stand "safe" na de training, parkeren, BCM2711-reset, link-fout, endpoint en BAR's, RESCAL |
| RNG200 (BCM2711 0xFE10_4000, BCM2712 0x10_7D20_8000): de warm-up van iproc-rng200, de continue toets, de NIST/lockout-herstart van Linux; zaait de DRBG van de kern (`cpu::drbg`, `trng::Kind::Soc`) in `discover`, alleen als de DTB-node `brcm,bcm2711-rng200` aan staat | `driver/rng200`, `board/raspi/src/rng.rs` | 6 host-tests op een nep-blok met FIFO (start-volgorde, warm-up-grens, afwezig blok, vastgelopen bron, gezondheid, lege buffer); QEMU: de node ontbreekt, het blok wordt niet aangeraakt |
| PM-watchdog (BCM2711 0xFE10_0000, BCM2712 0x10_7D20_0000): 12 s in tikken van 1/65536 s, eerst FULL_RESET en dan de proef dat de teller loopt (op ijzer telt hij pas ná FULL_RESET, Pi 5 30-09); geen knop om hem uit te zetten (O2 van 01-11) | `board/raspi/src/watchdog.rs`, `hopos/src/watchdog.rs` | 4 host-tests op een nep-PM-blok (tikken, een teller die na FULL_RESET stilstaat wordt weer gestopt en niet gewapend, lopende teller gewapend met behoud van RSTC-bits, erfenis van een flip zonder proef); QEMU: FULL_RESET reset daar meteen, dus de proef eindigt met die reset |
| Klokknop: de ARM-klok via de mailbox (vol = firmware-max of `hopos.mhz`, stil = 600 MHz of het firmware-minimum) onder `driver_dvfs::run`, met dezelfde slot-tellers als de O6N | `board/raspi/src/clock.rs`, `hopos/src/telemetry.rs` | 3 host-tests op de standen (vloer, cap, één klok); QEMU: 700/700 MHz, één klok, geen knop |
| Linkscript: raw image op 0x80000, de ingang vooraan | `hopos/link-raspi.ld` | de builds, `_pi_start == 0x80000` als link-assertie |
| Kaart | `image/rpi4.sh`, `image/rpi5.sh` | leveren `kernel8.img` / `hop-agent5.img` en het kaart-image |
| QEMU-rook | `tools/qemu-rpi4-test.sh` | groen tot de reset van de PM-watchdog: P2, bunny, DTB, kaart, mailbox, staging, RNG200 niet aangeraakt (`HOPOS_RNG_INSECURE`), en dan de reset als verwacht (de kern wapent meteen na `discover`, QEMU reset bij FULL_RESET meteen, `-no-reboot` stopt QEMU; één P2, geen `HOPOS_BOOT`). De GIC-400, de kooi, de zelftest van de OS-core en de tikken ziet QEMU raspi4b sinds 01-11 niet meer (O2: geen knop om de watchdog uit te zetten); dat is ijzerwerk |

## Het plan (beide Pi's gelijk)

| Bereik | Wat | Mapping |
| --- | --- | --- |
| 0x0000_0000 tot 0x0008_0000 | TF-A (BL31 of de armstub): niet van ons, ook geen cache-onderhoud | Normal (vaste tabel) |
| 0x0008_0000 tot 0x0800_0000 | kern-RAM: image, stack, heap | Normal WB |
| 0x0800_0000 tot 0x1000_0000 | laadvenster: DTB 0x0F00_0000, boot-scratch 0x0F10_0000, rolwoord +0x100, staging 0x0F20_0000 (14 MB) | Normal WB |
| 0x1000_0000 tot 0x1400_0000 | control-pages en kooi-regio | Device |
| 0x1400_0000 tot 0x1500_0000 | DMA: NIC 8 MB, mailbox-buffer 0x1480_0000, USB 0x14A0_0000 (2 MB), schijf 0x14C0_0000 (4 MB, `BLK_DMA`) | Normal-NC, op de buffers na die hun driver zelf veegt: Normal-WB en XN (Pi 4 0x1400_0000 tot 0x1420_0000, de GENET; Pi 5 0x1420_0000 tot 0x1460_0000, de GEM, en 0x14E0_0000 tot 0x1500_0000, het datablok van de NVMe; de descriptors van de GEM en de queues van de NVMe blijven NC) |
| vanaf 0x1500_0000 | de pool: DTB `/memory` min `/memreserve/`, runtime gemapt | Normal WB |

## Bouwen en flashen

```sh
sh image/rpi4.sh            # Hop uit ../hop/hop; APP=appspike voor het ABI-bewijs
sh image/rpi5.sh            # GUI=1 voor de gui-smaak, CFG= voor een eigen config
diskutil unmountDisk /dev/diskN
sudo dd if=target/hopos-rpi4.img of=/dev/rdiskN bs=4m    # of hopos-rpi5.img
```

De kaart bouwt `tools/mkcard`. Zonder kaart-image (de firmware
ontbreekt): kopieer `target/sd-rpi4/*` (of `sd-rpi5/*`) op de FAT-partitie
van een bestaande Pi-kaart. De firmware staat in `image/firmware/rpi4` en
`image/firmware/rpi5` (herkomst en sha256 in hun `LEESMIJ.txt`). Pi 4: `start4.elf`,
`fixup4.dat`, `bcm2711-rpi-4-b.dtb` en een zelfgebouwde TF-A `bl31.bin`
(VERPLICHT: de stock armstub8 heeft geen PSCI). Pi 5:
`bcm2712-rpi-5-b.dtb` en `overlays/bcm2712d0.dtbo`. De config.txt van de
Pi 5 draagt sinds 17-12 `dtparam=pciex1`: de poort van de NVMe aan ("De
NVMe op pcie1" hieronder).

`hopos.cfg` staat niet als bestand op de kaart. Het
`initramfs`-kanaal draagt het image van Hop (`hop.elf`), en de config staat
in het venster van de kern ([boards.md](boards.md), "Het config-venster"):
het script zet `CFG=` (standaard `image/cfg/headless.cfg`, of met `GUI=1`
`headfull.cfg`) erin. Hop woont op de OS-core naast de kern (groep `system`,
de standaard van het board).
`cmdline.txt` draagt `EXTRA=` (een gestaged image is Hop, er is geen rol
meer, 01-11); daar mogen ook `hopos.cores=N` en `hopos.system.core=` (op de Pi altijd core 0), maar
een sleutel in het venster wint.

UART: Pi 4 op de header (pin 8 TXD, 10 RXD, 6 GND, 3V3), `screen
/dev/tty.usbserial-* 115200`. Pi 5 op de 3-pins debug-connector tussen de
HDMI-poorten, `screen /dev/tty.usbmodem* 115200`.

## De checklist voor morgen

Per stap: wat er moet staan, en wat het betekent als het er niet staat.

1. **Bootloader-log** (`uart_2ndstage=1`). Niets: kabel, poort, of
   `BOOT_UART=1` in de EEPROM-config.
2. **`P2`**: de Pi-ingang draait op EL2. Wel bootloader-log maar geen P:
   het laden faalt (config.txt, DTB, armstub; Pi 5: `os_check=0`). `P1`:
   geen EL2 van de firmware; de kern meldt `HOPOS_BOOT_EL` en parkeert.
3. **De bunny en `runtime rustc`**: MMU aan met de vaste tabel, BSS, stack,
   `kmain`. P2 en dan niets: de MMU-stap (tabellen in `.data.pagetables`,
   TCR/MAIR van `cpu::boot`) of een fault vóór de console; een
   `exception: ... HOPOS_EXCEPTION`-regel noemt ESR, ELR en FAR.
4. **`fdt: N bytes at 0xf000000, model "Raspberry Pi 4 Model B", serial
   "1000000..."`**. Een ander adres: `device_tree_address` niet gehonoreerd
   (de kern accepteert alles tussen 0x80000 en 0x1000_0000). `WARNING
   HOPOS_RAM_CHECK_SKIPPED`: x0 was geen DTB.
5. **`stage: N KB at 0xf200000, role hop`**. `no initramfs`: de
   `initramfs`-regel in config.txt of `hop.elf` op de kaart ontbreekt.
6. **`mem: B banks, M MB mapped from the DTB, pool P MB`**. Verwacht: Pi 4
   8 GB rond 7,5 GB, Pi 5 8 GB rond 7,9 GB. Een fault direct na deze regel:
   de runtime-mapping (de TLB-invalidate in `board_raspi::arch`); noteer
   ESR/FAR.
7. **`vcmail: T C, ARM F MHz (max X MHz)`**. `HOPOS_VCMAIL_FAIL`: de
   mailbox-buffer (0x1480_0000, Normal-NC) of de basis; de rest boot door.
   Pi 5 met `arm_freq=1500`: max 1500.
8. **`boot: HopOS v3.0.0 on rpi4, EL2, 4 cores (big), N MB DRAM
   HOPOS_BOOT`**.
9. **`irq: GIC-400: GICD ... CTLR 0x1 ... cpu mask 0x1`**. CTLR 0 of mask
   0: TF-A liet de GIC anders achter; noteer de regel.
10. **Pi 4 NIC**: `net: genet rev 0x6000..., PHY at 1 (0x600d:...)`, dan
    `net: genet up, link pending (autoneg), RX and TX done on INTID 189`,
    `HOPOS_NIC_UP`, en (de probe wacht niet meer op de link, 01-11) uit de
    pomp-taak `net: link up at 1000 Mbps after N ms HOPOS_LINK_UP`, pas
    dan de DHCP-lease. `not a v5` of `no PHY`: noteer; geen
    `HOPOS_LINK_UP`: kabel, of de MDIO (de guard reset de node na 120 s).
11. **Pi 5 NIC**: `net: pcie2 link up (status 0x..b0), RP1 1de4:0001`,
    `net: rp1 up, PHY at 1`, `net: gem up, link pending (autoneg), RX and
    TX done on INTID 166`, en dan `net: link up at 1000 Mbps after N ms
    HOPOS_LINK_UP`. De lijn is een flank (een MSI via de MIP): het board
    registreert hem als `Trigger::Edge` en de dispatcher zet GICD_ICFGR
    vóór de enable (`cpu::irq::enable_as`). `PCIe bring-up failed` met de status in de regel ervoor:
    RESCAL, PLL of training (de bewezen probe6-reeks).
    `RX polled: ...`: de NIC werkt, de MSI-X-weg niet; noteer de reden.
12. **`slots: cage up HOPOS_CAGE_UP`** en `core 1..3 mailbox Ok(Cold)`.
13. **`oscore: cpu 0 self-test timer=(Timer, ~1000 us) yield=(Yield, ..
    us) kick=(Ipi, .. us) HOPOS_OS_SELFTEST ok`**. Op QEMU `raspi4b`
    gemeten 29-09: timer 1344 us op een termijn van 1 ms, yield 22 us, kick
    8 us. `kick=(Timer, ~200000 us)`: de SGI kwam niet aan of de peek
    zag hem niet; noteer de `irq: GIC-400`-regel (CTLR, cpu mask). Sinds
    30-09 handelt elke proef eerst af wat al bij de GIC wacht, doet hij het
    tot drie keer opnieuw als een device-lijn hem onderbrak, en noemt een
    onderbroken proef de lijn: `(Irq, 0 us, vec 9, INTID 166, INTID 166
    pending before entry, try 3)`. Les van de eerste Pi 5-boot (30-09): drie
    keer `Irq` na 0 us was de NIC-lijn (of een firmware-lijn, `other=1`)
    die tussen `probe_nic` en de zelftest één keer vuurde; de vector zette
    de vlag en keerde gemaskeerd terug, maar de dispatch-taak draait pas
    als de executor loopt, dus de lijn stond pending bij elke proef. Staat
    er ná drie pogingen nog een INTID, dan is die lijn echt blijvend: een
    level-lijn zonder ack meldt de dispatch daarna als `HOPOS_IRQ_STUCK`
    en zet hem uit.
14. **De eerste plaatsing**: `cage: slot 1 core 1 cold: PSCI CPU_ON
    mpidr=0x1` (Pi 5: `0x100`) `-> Ok(())` en `HOPOS_SLOT_START`. Hangt
    het na `cage: slot 1 built`: geen PSCI (Pi 4: `bl31.bin` ontbreekt of
    `armstub=` staat er niet). `Err(AlreadyOn)` op de Pi 5: de armstub
    zette de cores al aan; dan een upstream-TF-A als armstub.
15. **Hop**: `slot 1: applib: stage-1 on: RAM write-back, control page
    Normal-NC, rings write-back, 16 KB of tables HOPOS_APP_MMU` als eerste
    regel, dan zijn regels via de servicer, `HOPOS_NODE_IP`, en `curl
    http://<ip>:8080/health`. Een fault van Hop op EL1 (een alignment-fault,
    een ongedefinieerde instructie) staat sinds 30-09 als `slot 1: Hop
    faulted at EL1 vec=4 esr=0x96000021 (data abort, alignment fault)
    elr=0x5... far=0x... HOPOS_HOP_FAULT`: de échte ESR, ELR en FAR uit de
    vectortabel van applib. Staat er `Hop faulted vec=8 esr=0x82000005
    (instruction abort, translation fault) far=0x200`, dan sprong hij naar
    een lege VBAR_EL1: een Hop gebouwd tegen een applib van vóór 30-09
    (`image/rpi5.sh` bouwt hem via `tools/hop-build.sh` tegen deze
    werkboom; `HOP_PATCH=0` neemt de tag van de hop-repo). `HOPOS_APP_NO_MMU`:
    de stage-1 is geweigerd en elke ongealigneerde toegang faultt.
16. **`HOPOS_TICK`** elke seconde, `sleeps` loopt op: de WFE-slaap met de
    event-stream van EL2 werkt. Staat `sleeps` op 0 of loopt de tik achter:
    de event-stream (CNTHCTL_EL2 in `pi_entry!`).
17. **Minuten laten draaien met verkeer** (Pi 5): de C1-stepping kan stil
    bevriezen onder RX-DMA plus fabric-werk; noteer de stepping en de tijd tot de freeze.
18. **RNG200** (in de log direct na stap 7): `trng: RNG200 at
    0x107d208000 (BCM2712) online, the kernel DRBG is seeded from rng200
    HOPOS_RNG200_UP` (Pi 4: `0xfe104000 (BCM2711)`). De Pi 4 mag hier tot
    twee seconden staan: de eerste FIFO-woorden na de warm-up komen op de
    BCM2711 traag (11-07). `trng: WARNING RNG200 ... HOPOS_RNG_INSECURE`
    noemt de reden: `no such node in the DTB` (de DTB mist de node, of een
    overlay haalde hem weg), `RNG_CTRL reads 0x... after enabling RBGEN`
    (het blok antwoordt niet), `FIFO stayed empty for 2000 ms after the
    warm-up` (noteer: Pi 4 of Pi 5), `two equal words in a row` of
    `RNG_INT_STATUS ...` (de bron is stuk). Een `HOPOS_EXCEPTION` met FAR
    0x107d208000 of 0xfe104000: het adres klopt niet met de DTB.
19. **Klok** (na `irq: GIC-400`): `dvfs: ARM via the mailbox, full 1500
    MHz, quiet 800 MHz (firmware min/max 800/1500), policy Auto, cap 0,
    ... HOPOS_CLOCK_UP`, daarna `dvfs: -> 1500 MHz (full, boot)
    HOPOS_CLOCK_EDGE`, na 30 s zonder last `dvfs: -> 800 MHz (quiet, idle
    30s) HOPOS_CLOCK_EDGE`, en elke 10 s `dvfs: clock ... temp ... HOPOS_CLOCK`.
    De getallen volgen config.txt (`image/rpi5.sh` zet `arm_freq=1500` en
    sinds 30-09 `arm_freq_min=800`). `the firmware leaves one ARM clock,
    1500 MHz ... HOPOS_CLOCK_NONE`: de kaart draagt een config.txt zonder
    `arm_freq_min`; zet de regel erbij of flash opnieuw. Meldt de
    firmware bij een flank een ander getal dan gevraagd, dan staat dat
    getal in de flankregel (de firmware klemt, de knop liegt niet).
    `hopos.clock=max|quiet|firmware` en `hopos.mhz=N` in cmdline.txt
    werken zoals op de O6N.
20. **Watchdog** (na de zelftest): `watchdog: hardware reset armed (BCM PM
    watchdog at 0x107d200000, 12.0 s (786432 ticks of 1/65536 s)) - boot
    guard: blind pets until the node proves liveness HOPOS_WD_ARMED`, na
    DHCP en de heartbeat van Hop `HOPOS_CANARY_LIVE`. Staat er `watchdog: PM_WDOG
    reads 0x... 2 ms after FULL_RESET with 0xc0000 loaded: the counter
    does not run` en `HOPOS_WD_NONE`, dan telt dit PM-blok ook gewapend
    niet (WRCFG is dan weer clear); noteer de gelezen waarde. Op de Pi 5
    (30-09) bleek dat de teller pas telt ná FULL_RESET, vandaar de
    volgorde wapenen-dan-proeven. De echte toets: `hopos.wd`
    niet zetten, Hop stoppen of de kabel eruit, en binnen ~12 s na de
    eerste `HOPOS_CANARY_MISS` hoort de Pi zelf te herstarten.
21. **VL805, de USB van de Pi 4** (gui-smaak, na de NIC en vóór de
    zelftest; `board/rpi4/src/usb.rs`). De proef is een KOUDE boot: op
    30-09 gaf die `firmware loaded by the VideoCore, version now 0x0`, een
    SError in de zelftest (`vec 11`) en `timeout on HCRST clear`, terwijl
    de warme flips van diezelfde dag werkten. De keten is sindsdien die
    van Linux: de RC op met SCB0_SIZE naar het inbound-venster, de link,
    de BAR's met de endpoint nog dicht, `NOTIFY_XHCI_RESET`, 1 ms stil,
    dan om de 10 ms config 0x50 tot er een versie staat (hoogstens 1 s),
    en pas dan memory-decode aan en de host naar de USB-taak. Verwacht,
    koud en warm:

    ```
    usb: vl805 firmware 0x...... loaded by the VideoCore after N us (attempt 1, reply 0x0)
    usb: vl805 on PCIe (status 0xb0), xHCI window at 0x600000000 (bus 0xf8000000)
    ...
    oscore: cpu 0 self-test ... HOPOS_OS_SELFTEST ok
    usb: vl805 xHCI 1.0, 32 slots, 5 ports, 32-byte contexts
    ```

    Noteer N: dat is de meting die de wachttijd moet dragen (Linux rekent
    op minder dan 1 ms). Een warme flip die een draaiende VL805 erft, zegt
    `usb: vl805 firmware 0x... already loaded (attempt 1)`. Wat het
    betekent als het anders gaat:

    - `usb: vl805 firmware still 0x0 N us after NOTIFY_XHCI_RESET
      (attempt 1, reply 0x..., MISC_CTRL 0x..., status 0x...)
      HOPOS_USB_VL805` en daarna een regel met `(attempt 2)`: de eerste
      keten kreeg geen firmware, de tweede begint weer bij PERST#. Staat de
      tweede er met `loaded`, dan werkt USB, maar noteer beide regels:
      alleen de tweede poging werkt, net als op de warme flips.
    - `usb: vl805: no firmware after 2 attempts, the xHCI registers stay
      untouched HOPOS_USB_VL805` en `usb: no host controllers on this board
      HOPOS_USB_NONE`: geen USB, maar ook geen SError en geen HCRST-timeout
      meer. MISC_CTRL [31:27] hoort 0x11 (17, 4 GB) te zijn; de `reply` is
      wat de firmware in de tag terugschreef.
    - `usb: vl805: SError pending after <stap>; the first EL1 entry will
      take it HOPOS_USB_SERROR`: die stap gaf de asynchrone abort die de
      zelftest daarna als `vec 11` ziet (`the PCIe bring-up`,
      `NOTIFY_XHCI_RESET` of `a config read of the VL805 version`). Zegt
      hij `the boot, before any PCIe access`, dan was het niet de VL805.
    - `usb: vl805 firmware handshake: <reden> (attempt N) HOPOS_USB_VL805`:
      de mailbox nam de notify niet (`NOTIFY_XHCI_RESET refused by the
      firmware`: een start4.elf zonder de tag).
    - `usb: vl805: no enabled brcm,bcm2711-pcie in the DTB, PCIe not
      touched`: de DTB mist de RC (QEMU, of een overlay).

## De NVMe op pcie1 (Pi 5; de basis voor de CM5)

Besluit van 17-12: de Pi 5 krijgt de schijf die de O6N en de Altra hebben,
op de externe PCIe x1 (de FFC-connector met een M.2-HAT; op een CM5 de M.2
van de carrier). Gebouwd en op de host bewezen, NIET OP IJZER. De SD-kaart
blijft het bootmedium; de NVMe is de opslag.

### Wat de kern doet

De firmware doet er niets van, net als bij de RP1: `board/rpi5/src/nvme.rs`
zet de RC op, traint de link, wijst de BAR's toe en bedraadt de lijn. Het
adresplan is dat van de device tree van de Pi 5 (bcm2712.dtsi en
bcm2712-ds.dtsi van raspberrypi/linux rpi-6.12.y, en de DTB op de kaart;
een host-test legt de constanten naast die DTB), de registerreeks die van
Linux' `pcie-brcmstb.c`:

| Wat | Waarde | Bron |
| --- | --- | --- |
| RC | 0x10_0011_0000, bridge-reset 43 (pcie2: 44), het gedeelde RESCAL-blok | `reg`, `resets` |
| Klok, voeding | geen van beide in de DT: geen klok, geen regulator. De FFC draagt 5 V zodra de Pi aan staat | geen `clocks`, geen `vpcie3v3-supply` |
| Outbound | CPU 0x1b_8000_0000 is PCIe 0x8000_0000 (32-bit); de DT geeft 2 GiB, wij de eerste (gigabyte 110, Device in de vaste tabel). BAR0 van de schijf komt op 0x1b_8000_0000 | `ranges` |
| Inbound 1 | al het DRAM op PCIe 0x10_0000_0000: de schijf ziet de DMA-regio op fysiek + 0x10_0000_0000 (`Nvme::new_behind`), hetzelfde venster als de RP1 | `dma-ranges` |
| Inbound 2 | PCIe 0xff_ffff_f000 is MIP1 (0x10_0013_1000): het MSI-adres | `dma-ranges` |
| De lijn | MSI-X vector 0 naar MIP1 met data 8, dat is GIC-SPI 247 + 8 = 255, INTID 287, een flank. NIET het MSI-blok van de RC zelf (SPI 224): dat gebruikt Linux alleen met de overlay `pciex1-compat-pi5,no-mip` | `msi-parent = <&mip1>`, `msi-ranges`, `brcm,msi-offset = <8>`, `irq-bcm2712-mip.c` |
| CLKREQ# | de stand "safe": na de training drijft de RC de refclk altijd, geen L1-substates | `brcm,clkreq-mode = "safe"` |
| QoS | de FIFO-afbeelding 3/3/3/3 op alle acht traffic classes, VDM-ontvangst uit (pcie2 houdt zijn VDM-QoS) | `brcm,fifo-qos-map` |
| Snelheid | gen 2 (`dtparam=pciex1_gen=3` van Linux volgen we niet) | `max-link-speed` |

De volgorde in de boot: direct na `irq: GIC-400` (de schijf vóór het net,
`hopos/src/main.rs`), dus pcie1 vóór pcie2. RESCAL loopt één keer per
kernleven, bij wie het eerst een RC opzet (`rescal_base`). Na een flip legt
de probe eerst de RP1 van de vorige kern stil (`rp1_quiesce`, wat
`probe_nic` anders deed) en dan de eigen link (bus-mastering uit, PERST#),
vóór RESCAL en de bridge-reset.

Geen lijn is geen schijf (O3): de zelftest (één admin-opdracht) moet zijn
interrupt binnen 50 ms op INTID 287 zien, anders stopt de kern met de
diagnose. Er is geen gepolde terugval.

### Aanzetten, en wat het een node zonder schijf kost

De kern raakt pcie1 alleen aan als zijn node in de DTB aan staat
(`board_raspi::device_enabled_at`, de node `pcie@1000110000`). De firmware
zet hem aan met één regel in config.txt:

```
dtparam=pciex1
```

`image/rpi5.sh` schrijft die regel (ook `dtparam=nvme` is goed: een alias).
Een bestaande kaart: de regel met de hand in `config.txt` op de
FAT-partitie. Een node die via een flip aan deze kern komt, houdt zijn oude
config.txt en dus een poort die uit staat (`HOPOS_NVME_OFF`): er verandert
voor hem niets.

Met de regel en zonder schijf: de bridge-reset, de training die haar 300 ms
krijgt (100 ms na PERST#, dan pollen tot 200 ms), één regel
(`HOPOS_NVME_NONE`), de poort weer geparkeerd (PERST# vast, SerDes in IDDQ),
en de boot loopt door naar de NIC zoals altijd. Haal de regel weg om ook dat
niet te doen.

**De schijf is HEEL van HopOS**, zoals op de O6N en de Altra: hopfs begint
op blok 0 en kent geen partities. Een NVMe met iets anders erop (Raspberry
Pi OS, een partitietabel) is na de eerste commit dat andere kwijt. De
standaard is `hopos.storage=stateless` (de boom begint elke koude boot
leeg); een server zet `hopos.storage=stateful` in zijn config
([boards.md](boards.md), "De config").

### Booten van de NVMe (kan nog niet naast hopfs)

De kant van de bootloader, voor als het zover is: de EEPROM-config
(`sudo rpi-eeprom-config --edit` onder Raspberry Pi OS, of het
bootloader-image van de Raspberry Pi Imager; een CM5 via `rpiboot`):

```
BOOT_ORDER=0xf416     # van rechts naar links: 6 = NVMe, 1 = SD, 4 = USB, f = opnieuw
PCIE_PROBE=1          # alleen als de bootloader de schijf niet vindt: een adapter zonder HAT+-EEPROM
```

De fabrieksstand van de Pi 5 is `0xf461` (eerst SD, dan NVMe): zonder kaart
probeert hij de NVMe al. De bootloader leest de FAT-partitie van de schijf
met dezelfde bestanden als de kaart (`target/sd-rpi5/`), en traint daarvoor
pcie1 zelf; de kern vindt die link up en legt hem eerst stil
(`HOPOS_PCIE1_QUIESCE`). config.txt vraagt niets extra's boven
`dtparam=pciex1`.

Wat ontbreekt, is de kant van HopOS: hopfs neemt de hele schijf vanaf blok
0, dus de partitietabel en de FAT waar de bootloader van bootte, overleven
de eerste commit niet. De node boot één keer en daarna nooit meer.
**Boot dus niet van de NVMe waar hopfs op staat.** Nodig is een venster
voor hopfs achter de bootpartitie (wat de M4 doet met `fw::gpt` en het
schrijfvenster van `driver_nvme`); dat is een besluit, geen bug, en het is
niet gebouwd. Tot dan: de kaart boot, de NVMe is opslag.

### Wat je hoort te zien (de eerste boot op ijzer)

De gewone checklist hierboven tot en met stap 9 (`irq: GIC-400`). Dan, vóór
de regels van de NIC (stap 11):

```
disk: pcie1 link up after 1xx ms (status 0xb0, gen 2 x1), 01:00.0 vvvv:dddd class 010802 BAR0 at 0x1b80000000 (bus 0x80000000, 16 KB)
disk: nvme <model> at 01:00.0 bar0 0x1b80000000, NVMe 1.x, N blocks of 512 bytes, max transfer N HOPOS_NVME_UP
disk: nvme at 01:00.0 MSI-X via MIP1, INTID 287 (SPI 255, MSI data 8), vector 0 of N, first interrupt after N us HOPOS_NVME_IRQ
disk: up HOPOS_DISK_UP model=<model> blocks=N block_size=512 max_transfer=N
disk: queue of 32 request(s) at once HOPOS_DISK_QUEUE depth=32
hopfs: stateless (hopos.storage), the index is ignored and the tree starts empty HOPOS_FS_STATELESS
hopfs: mounted N MiB (stateless) HOPOS_FS_UP fresh=1 generation=N
net: pcie2 link up (status 0x..b0), RP1 1de4:0001
```

Noteer: de milliseconden tot de link, `gen` en de breedte, de maat van BAR0,
het aantal vectoren en de microseconden tot de eerste interrupt. Daarna:

- De NIC komt op zoals altijd (stap 11) en `HOPOS_TICK` loopt: de
  interrupts van de schijf tellen onder `other=`, niet onder `nic=`.
- Elke 10 s met schijfwerk `disk: commands=... queue_polls=N
  HOPOS_DISK_STATS`: `queue_polls` hoort ver onder `commands` te blijven
  (de wachter slaapt op de bel; loopt het gelijk op, dan komt de lijn niet
  meer en draait hij op zijn vangrail van 10 ms).
- Met `hopos.storage=stateful`: schrijven, herstarten, en `hopfs: tree
  restored, generation N` met `HOPOS_FS_UP fresh=0`.
- Een flip: `HOPOS_PCIE1_QUIESCE`, dezelfde regels opnieuw, en `fresh=0`
  met de generatie die de oude kern vastlegde.
- De meting van de O6N ([boards.md](boards.md), "Wat je meet" punt 3):
  1 GiB schrijven en teruglezen, MB/s en `slowest_us`.
- De C1-stepping van de Pi 5 (stap 17) kan onder aanhoudende inbound-DMA
  stil bevriezen, en een schijf die leest is inbound-DMA: noteer de
  stepping. De CM5 is D0.

Wat het betekent als het anders gaat (elke regel begint met `disk:`):

| Regel | Betekenis | Doen |
| --- | --- | --- |
| `pcie1 is disabled in the DTB (no dtparam=pciex1 in config.txt), port not touched HOPOS_NVME_OFF` | config.txt mist de regel, of de kaart is van vóór 17-12 | de regel erbij |
| `no pcie1 node in the DTB (brcm,bcm2712-pcie at 0x1000110000) HOPOS_NVME_OFF` | een andere DTB dan de onze, of geen DTB (`HOPOS_RAM_CHECK_SKIPPED` eerder in de log) | welke DTB laadt de firmware? |
| `pcie1: brcmpcie: PCIe link does not train (status 0x80) after 300 ms: nothing on the PCIe connector, port parked, no NVMe HOPOS_NVME_NONE`, daarna `HOPOS_DISK_NONE` | geen link. Status 0x80: niets gezien (geen schijf, de FFC, de voeding van de M.2: zie de CM5 hieronder). 0x90: wel een PHY-link, geen datalink (de kabel, of een schijf die gen 2 niet haalt) | noteer de status; de node draait door zonder schijf |
| `pcie1: brcmpcie: RESCAL calibration not confirmed, no NVMe on this boot HOPOS_NVME_NONE` | het gedeelde kalibratieblok; de NIC gaat daarna hetzelfde zeggen (stap 11) | noteer; dit is nieuw gedrag van het ijzer |
| `pcie1: brcmpcie: not strapped as root complex (status 0x..) ...` | de RC antwoordt niet als RC na de bridge-reset (reset-id 43?) | noteer de status |
| `pcie1 link up after N ms (status 0xb0) but nothing answers at 01:00.0 within 1000 ms, port parked` | link maar geen configruimte | noteer; een tweede koude boot |
| `pcie1 link up after N ms, but 01:00.0 vvvv:dddd class cccccc is not an NVMe controller: left closed, port parked` | iets anders op de connector (een switch, een andere kaart) | alleen een NVMe direct aan de poort |
| `nvme: registers read all-ones (device off the bus?) HOPOS_NVME_FAIL`, dan `HOPOS_FATAL` | BAR0 antwoordt niet op 0x1b_8000_0000: het outbound-window of het bridge-window klopt niet met het ijzer | noteer de link-regel erboven (BAR0, bus) |
| `nvme: CSTS.RDY never became 1 (CSTS=.. CC=..) HOPOS_NVME_FAIL` | de controller komt niet op binnen zijn eigen termijn (CAP.TO) | noteer CSTS en CC; een andere schijf |
| `nvme: timeout on command 0x6, DMA retained, driver dead HOPOS_NVME_FAIL` | de registers werken, de eerste DMA (identify) niet: het inbound-window of de verschuiving 0x10_0000_0000 | het belangrijkste om te noteren; na 5 s |
| `nvme MSI-X diag: MSI-X control 0x.., command 0x.., entry 0 addr 0xff_fffff000 data 8 control 0x0, PBA 0x.., MIP1 host status 0x.. mask 0x0 edge 0xffffffff HOPOS_NVME_IRQ_DIAG`, `nvme at 01:00.0 has no line: the self-test interrupt did not arrive within 50 ms HOPOS_NVME_IRQ`, dan `HOPOS_FATAL` | de schijf werkt, zijn lijn niet. PBA bit 0 gezet: de functie hield de vector vast (masker, MSI-X niet aan: zie control, hoort 0x8... te zijn). MIP1-status niet nul (bit 8): de schrijf kwam bij de MIP aan en de SPI klopt niet (255 volgens Linux). Beide nul: de schrijf kwam nergens aan (het tweede inbound-window, het MSI-adres) | de hele diag-regel noteren |
| `nvme at 01:00.0 has no line: no MSI-X capability` (of `gic: line refused`) | een schijf zonder MSI-X, of de GIC weigert INTID 287 | noteer |
| een reset ~12 s na de boot zonder `HOPOS_FATAL` | de PM-watchdog tijdens een wacht in de probe (hij wordt pas geaaid als de executor loopt) | noteer de laatste regel |

Een `HOPOS_FATAL` in de probe herhaalt zich elke boot (de watchdog reset de
node). Terug naar een node zonder schijf: de NVMe eraf, of `dtparam=pciex1`
uit config.txt.

### Wat op ijzer nog moet blijken

- Dat pcie1 zich gedraagt als pcie2: de statuslezing vóór de bridge-reset,
  RESCAL vóór pcie1 in plaats van vóór pcie2, de 54 MHz-PLL en de training.
- Het adresplan: BAR0 op PCIe 0x8000_0000, de DMA op + 0x10_0000_0000.
- De lijn: MIP1, data 8, INTID 287, als flank.
- Dat een M.2-HAT zonder CLKREQ# traint in de stand "safe", en dat de
  voeding er zonder ons is.
- De 300 ms: een trage schijf die later traint, is "geen schijf".
- De flip met een schijf, en de C1-stepping onder leeslast.

### Wat een CM5-board nog vraagt (niet gebouwd)

Dezelfde SoC, dus deze code is de basis; een `board-cm5` (of een Pi
5-image met de CM5-DTB) vraagt nog:

- **DTB**: `bcm2712-rpi-cm5-cm5io.dtb` (of die van de carrier) op de kaart
  en in `image/raspi.sh`; de firmware weigert te booten zonder passende
  DTB. De nodes van pcie1 en MIP1 komen uit dezelfde dtsi, dus de DTB-toets
  hoort ook tegen die blob te lopen.
- **Ethernet-PHY**: op MDIO-adres 0 in plaats van 1 (`phy1:
  ethernet-phy@0`), reset nog steeds RP1-GPIO32. `driver_mdio::scan` zoekt
  het adres al; te toetsen is dat de scan hem op 0 vindt.
- **Geheugen (4 GB)**: de kaart komt uit `/memory` van de DTB, dus de
  code rekent al met wat de firmware meldt; te toetsen met een 4 GB-blob
  (pool, staging, en dat de vaste tabel niets boven de 4 GB aanneemt).
- **Voeding van de M.2**: RP1-GPIO28 heet op de CM5 `PCIE_PWR_EN` (op de
  Pi 5 is dat `PCIE_RP1_WAKE`). Linux stuurt hem niet (geen regulator in
  de DT); traint de link op de MINIMA niet (status 0x80), dan is dit de
  eerste verdachte, en hij zit achter de RP1-link, die nu ná de schijf
  opkomt.
- **Geen eMMC, geen kaart**: dan moet de node van de NVMe booten, en dat
  kan pas met het hopfs-venster van hierboven.
- De naam (`rpi5` in de bootregel en de node-naam), een eigen
  `image/cfg/cm5.cfg`, en de release-rij.

## De eerste Pi 5-boot (30-09)

Na een gave boot tot `HOPOS_HOP_START` twee fouten, beide in deze boom
gefikst en op de host en QEMU getoetst, nog niet op ijzer:

- **De zelftest van de OS-core** gaf `timer`, `yield` én `kick` op 0 us
  terug, de eerste twee als `Irq`. Niet een lijn die permanent aanstond:
  `set_edge(166)` werd al vóór de enable gezet, de tik telde 58 NIC-
  interrupts per seconde (LAN-ruis, geen storm) en `os(irq=0)`. Wel een
  lijn die al pending stond toen de zelftest begon, in de boot, vóór de
  executor ooit de dispatch draaide (stap 13). De soort van een lijn is
  nu deel van de registratie (`cpu::irq::Trigger`), en een level-lijn
  zonder ack die binnen één ronde blijft terugkomen gaat uit
  (`HOPOS_IRQ_STUCK`).
- **Hop viel op EL1** (`esr=0x82000005 far=0x200`: de instructie-abort op
  `VBAR_EL1 + 0x200`, dus de tweede fault). Een app draaide met de MMU
  uit, dus op Device, en de A76 geeft op Device een alignment-fault bij
  elke ongealigneerde toegang; QEMU-TCG toetst dat niet onder stage 2.
  Sinds 30-09 zet `_start` van elke app een stage-1 aan (`applib::mmu`)
  en vangt een vectortabel elke fault op EL1 (`CTRL_APP_FAULT_*`,
  `tools/qemu-test-fault.sh`).

## Bekende gaten

- **De kick van de OS-core op ijzer** (29-09 gebouwd, alleen de kick naar
  zichzelf bewezen, op QEMU `raspi4b`): het board geeft de rotatie SGI 8 als
  32-bit GICD_SGIR-woord `(1 << (16 + cpu)) | 8` plus de PA van GICD_SGIR
  (Pi 4 0xff84_1f00, Pi 5 0x10_7fff_9f00), en de switcher van een app-core
  schrijft dat woord met de MMU uit. Waarom 8 en niet de 7 van Rockchip:
  zie `board_raspi::KICK_SGI`. Nog te bewijzen, in deze volgorde:
  1. de zelftest op ijzer (stap 13), Pi 4 en Pi 5;
  2. de kick van een app-core: een app die HVC #6 doet (applib na een
     TX-publicatie) of idle yieldt terwijl Hop op de OS-core draait. De
     `HOPOS_TICK`-regel moet `ipi=` en `kicks=` zien oplopen; blijft `ipi`
     0 en loopt `timer` op, dan bereikt de MMIO-schrijf van de app-core de
     distributor niet (Device-attribuut met de MMU uit is het verwachte;
     een ontbrekende `dsb` of een GICD die TF-A als Secure-only liet, niet);
  3. de Pi 5: de GIC-400 zit achter de 40-bit-adressering (0x10_7fff_9000);
     de switcher schrijft met een 64-bit adres, dus dat zou moeten werken,
     maar het is de eerste MMIO van een app-core buiten de onderste 4 GB;
  4. dat TF-A op beide Pi's de SGI's in Group 1 laat (de `plat/rpi`-BL31
     heeft geen beveiligde interrupts): een kick die stil verdwijnt terwijl
     GICD_CTLR 0x1 is, wijst hierop; dan een andere INTID proberen.
- **App-cores na CPU_ON**: de Pi-ingang zet EL2 (VTTBR, CPTR, MDCR, HSTR)
  alleen op core 0. Een app-core komt via PSCI direct in de trampoline van
  `cpu::el2`; als die registers daar garbage zijn (UNKNOWN na reset), zit
  de reparatie in `cpu::el2`, niet in het board.
- **`cpu::idle` zet de event-stream in CNTKCTL_EL1**; onder E2H=0 geldt
  voor EL2 CNTHCTL_EL2. De Pi-ingang zet die voor core 0 (1,2 ms op
  54 MHz); andere EL2-boards (O6N, Altra) hebben hetzelfde nodig.
- **GENET-interrupt** (Pi 4): SPI 157 (INTRL2_0, ring 16) bedraad sinds
  01-11 (`board/rpi4`, `driver-genet`: `RXDMA_MBDONE` met een drempel van
  één frame, het NAPI-ritme). NOG NIET OP IJZER: QEMU `raspi4b` heeft geen
  GENET. Komt de lijn niet, dan start de NIC niet (`HOPOS_NIC_FAIL`).
- **Framebuffer-console**: in de gui-smaak (`GUI=1 sh image/rpi5.sh`, of
  `GUI=1 sh image/flip-bundle.sh rpi5` op een draaiende node), via `FB_ALLOC`
  op de mailbox (board/raspi/src/vcfb.rs). Gemeten 30-09 op de Pi 5:
  1920x1080, 16 bpp, `HOPOS_FB_CONSOLE`, en beide RP1-xHCI's `HOPOS_USB_UP`.
  Kaal meldt de kern alleen of de firmware er een gaf.
- **RNG200, PM-watchdog, klokknop** (30-09 geport, stap 18 tot 20): op de
  host en op QEMU bewezen tot hun weigering, niet op ijzer. Nog te zien: dat
  de RNG200 op beide Pi's binnen de warm-up levert, dat de PM-teller vóór
  FULL_RESET al loopt (anders weigert de proef op ijzer ook), en dat een
  node die geen aai meer krijgt echt reset. De DRBG van de kern is
  gezaaid, maar nog niemand trekt eruit: het zaad voor de slots staat in
  `ALLES.md` (Overal).
- **NVMe (Pi 5 pcie1)**: gebouwd op 17-12, op de host bewezen, niet op
  ijzer ("De NVMe op pcie1"). Booten van de NVMe kan niet naast hopfs.
- `arm_freq=1500` is de thermische cap op de Pi 5; het klokbeleid volgt hem.
- **QEMU `raspi4b`** heeft geen GENET en geen PSCI; `tools/qemu-rpi4-test.sh`
  bewijst de boot tot de tik en de overgang van de OS-core met de kick naar
  zichzelf, niet het net, een app-core of een kick van een andere core.
