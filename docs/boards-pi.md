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
| De CM5 (Compute Module 5): het Pi 5-board met de feature `cm5` ("De CM5" hieronder): naam, PHY-adres, de voeding van de M.2, 4 GB, de NVMe als bootmedium met hopfs achter de bootpartitie. NIET OP IJZER (17-12) | `board/rpi5` (`Bcm2712<true>`), `fw/src/mbr.rs`, `driver/nvme` (`set_window`), `tools/mkcard -hopfs`, `image/cm5.sh` | 5 host-tests in `board/rpi5` (naam, PHY, 4 GB-kaart, GPIO28), 6 in `fw::mbr` (de keuze), 1 in `driver/nvme` (geen schrijf onder het venster), 1 in `mkcard` (het image tegen de lezer van de kern) |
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
sh image/cm5.sh             # de CM5: een NVMe-image, zie "De CM5"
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
| Klok, voeding | geen klok. Op de Pi 5 ook geen regulator: de FFC draagt 5 V zodra de Pi aan staat. Op de CM5 wel: de 3,3 V van de M.2 achter RP1-GPIO28 (`PCIE_PWR_EN`), actief hoog, 20 ms | Pi 5: geen `vpcie3v3-supply`; CM5: `pcie1_3v3` |
| Outbound | CPU 0x1b_8000_0000 is PCIe 0x8000_0000 (32-bit); de DT geeft 2 GiB, wij de eerste (gigabyte 110, Device in de vaste tabel). BAR0 van de schijf komt op 0x1b_8000_0000 | `ranges` |
| Inbound 1 | al het DRAM op PCIe 0x10_0000_0000: de schijf ziet de DMA-regio op fysiek + 0x10_0000_0000 (`Nvme::new_behind`), hetzelfde venster als de RP1 | `dma-ranges` |
| Inbound 2 | PCIe 0xff_ffff_f000 is MIP1 (0x10_0013_1000): het MSI-adres | `dma-ranges` |
| De lijn | MSI-X vector 0 naar MIP1 met data 8, dat is GIC-SPI 247 + 8 = 255, INTID 287, een flank. NIET het MSI-blok van de RC zelf (SPI 224): dat gebruikt Linux alleen met de overlay `pciex1-compat-pi5,no-mip` | `msi-parent = <&mip1>`, `msi-ranges`, `brcm,msi-offset = <8>`, `irq-bcm2712-mip.c` |
| CLKREQ# | de stand "safe": na de training drijft de RC de refclk altijd, geen L1-substates. Ook op de CM5, waar de DT niets zegt (Linux' "default", met L1-substates), en sinds 23-12 op pcie2: "safe" vraagt niets van CLKREQ#, ook niet in L1 | `brcm,clkreq-mode = "safe"` (Pi 5) |
| ASPM | L1 aan op pcie1 en pcie2 (`Rc::l1`, `driver_pcie::aspm`), als laatste stap van de probe, met een proef: acht keer 1 ms stil en wekken. De regel `HOPOS_PCIE_POWER` geeft LNKCTL van beide einden, de wektijd en de recoveries (0 = nooit in L1 geweest). Een endpoint die niet terugkomt is `HOPOS_FATAL` | Linux: `CONFIG_PCIEASPM_POWERSAVE` in `bcm2712_defconfig`; op pcie1 daar ook L0s |
| QoS | de FIFO-afbeelding 3/3/3/3 op alle acht traffic classes, VDM-ontvangst uit (pcie2 houdt zijn VDM-QoS) | `brcm,fifo-qos-map` |
| Snelheid | gen 2 (`dtparam=pciex1_gen=3` van Linux volgen we niet) | `max-link-speed` |

De volgorde in de boot: direct na `irq: GIC-400` (de schijf vóór het net,
`hopos/src/main.rs`). De schijf-probe legt eerst een eigen link stil die
een vorige eigenaar liet staan (een flip, of de bootloader die van de NVMe
bootte: bus-mastering uit, PERST#), brengt dan de RP1-link op (`rp1_up`:
letterlijk de bring-up van `probe_nic`, alleen eerder, dus RESCAL vóór
pcie2 zoals het op ijzer bewezen is), en dan pas pcie1. `probe_nic` vindt
de RP1-link daarna staan en gaat verder bij de PHY. Waarom de RP1 eerst:
op de CM5 hangt de voeding van de M.2 aan een RP1-GPIO ("De CM5"
hieronder); de Pi 5 volgt dezelfde weg, zodat er één is. Met de poort uit
in de DTB gebeurt hier niets en komt de RP1 op waar hij altijd opkwam.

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

**De schijf is HEEL van HopOS**, zoals op de O6N en de Altra, tenzij hij
een hopfs-partitie draagt ("Booten van de NVMe" hieronder). Een NVMe met
iets anders erop (Raspberry Pi OS, een partitietabel zonder
hopfs-partitie) is na de eerste commit dat andere kwijt. De
standaard is `hopos.storage=stateless` (de boom begint elke koude boot
leeg); een server zet `hopos.storage=stateful` in zijn config
([boards.md](boards.md), "De config").

### Booten van de NVMe: hopfs achter de bootpartitie

Een CM5 zonder eMMC op een carrier zonder kaartslot heeft alleen zijn NVMe.
Dan staat op één schijf wat de bootloader leest (een MBR met een
FAT-partitie: `config.txt`, de kern, de DTB's, `hop.elf`) én hopfs. Het
mechanisme is dat van de M4, waar de schijf met macOS gedeeld wordt: het
board leest de partitietabel bij de probe en geeft de driver een venster
(`Nvme::set_window`); het blokcontract ziet alleen dat venster (LBA 0 van
hopfs is het eerste blok ervan) en de core van de driver weigert elke
schrijf erbuiten. Wat op de M4 het grootste gat in de GPT is, is hier een
gemerkte partitie in de MBR:

| Wat op blok 0 staat | Waar hopfs woont | Regel |
| --- | --- | --- |
| geen MBR (geen 0x55AA op 510), of de kop van hopfs (`HOPFSv01`) | de hele schijf, zoals altijd | `HOPOS_NVME_WHOLE` |
| een MBR zonder partitie van type 0xDA | de hele schijf, zoals altijd (de tabel en wat hij beschreef gaan verloren) | `HOPOS_NVME_WHOLE` |
| een MBR met precies één partitie van type 0xDA die klopt | die partitie; maat 0xFFFFFFFF in de entry is "tot het einde van deze schijf" | `HOPOS_NVME_WINDOW` |
| een MBR met een 0xDA-partitie die niet klopt (twee ervan, op blok 0, buiten de schijf, over een andere partitie heen) | nergens: een fout, nooit de hele schijf | `HOPOS_NVME_FAIL`, `HOPOS_FATAL` |

De keuze staat in `fw::mbr::hopfs_window` (de tegenhanger van `fw::gpt`),
het venster in `driver_nvme` (`pci.rs`), en de lijm in
`board/rpi5/src/nvme.rs` (`settle`). Een Pi met een kaart en een lege of
hopfs-eigen NVMe valt in de eerste rij en merkt niets; de O6N en de Altra
raken deze code niet.

Het image maakt `tools/mkcard -hopfs rest|MB`: achter de bootpartitie (64 MB
op LBA 8192) een tweede entry van type 0xDA op de eerste hele MiB (LBA
139264), tot het einde van de schijf of met een eigen maat. Het image zelf
eindigt bij de bootpartitie (68 MB): het stuk van hopfs is van de schijf.
Wat daar al stond, blijft staan: wie het image opnieuw schrijft, houdt met
`hopos.storage=stateful` zijn boom.

```sh
sh image/cm5.sh                  # target/hopos-cm5-nvme.img (HOPFS=rest is daar de standaard)
HOPFS=rest sh image/rpi5.sh      # target/hopos-rpi5-nvme.img: een Pi 5 die van zijn NVMe boot
HOPFS=4096 sh image/cm5.sh       # hopfs krijgt 4096 MB, de rest van de schijf blijft leeg
```

Schrijf op een schijf waar de machine van boot ALTIJD zo'n `-nvme`-image.
Een gewoon kaart-image op de NVMe is de tweede rij: de kern neemt de hele
schijf en de node boot één keer.

De kant van de bootloader (EEPROM): `BOOT_ORDER` met een 6 (NVMe) erin, van
rechts naar links gelezen (1 = SD, 4 = USB, 6 = NVMe, f = opnieuw); de
fabrieksstand van de Pi 5 is `0xf461`. `PCIE_PROBE=1` laat hem pcie1 ook
aftasten zonder HAT+-EEPROM. Hoe je ze zet staat bij "De CM5". De
bootloader traint pcie1 zelf om de kern te lezen; de kern vindt die link up
en legt hem eerst stil (`HOPOS_PCIE1_QUIESCE`). config.txt vraagt niets
boven `dtparam=pciex1`.

### Wat je hoort te zien (de eerste boot op ijzer)

De gewone checklist hierboven tot en met stap 9 (`irq: GIC-400`). Dan komt
eerst de RP1-link (de eerste regel van stap 11), dan de schijf, dan de rest
van de NIC. Dit is een Pi 5 met een kaart en een lege NVMe; de CM5 die van
zijn NVMe boot staat bij "De CM5":

```
net: pcie2 link up (status 0x..b0), RP1 1de4:0001
disk: pcie1 link up after 1xx ms (status 0xb0, gen 2 x1), 01:00.0 vvvv:dddd class 010802 BAR0 at 0x1b80000000 (bus 0x80000000, 16 KB)
disk: nvme <model> at 01:00.0 bar0 0x1b80000000, NVMe 1.x, N blocks of 512 bytes, max transfer N HOPOS_NVME_UP
disk: no partition table on block 0: hopfs takes the whole disk HOPOS_NVME_WHOLE
disk: nvme at 01:00.0 MSI-X via MIP1, INTID 287 (SPI 255, MSI data 8), vector 0 of N, first interrupt after N us HOPOS_NVME_IRQ
disk: up HOPOS_DISK_UP model=<model> blocks=N block_size=512 max_transfer=N
disk: queue of 32 request(s) at once HOPOS_DISK_QUEUE depth=32
hopfs: stateless (hopos.storage), the index is ignored and the tree starts empty HOPOS_FS_STATELESS
hopfs: mounted N MiB (stateless) HOPOS_FS_UP fresh=1 generation=N
net: rp1 up, PHY at 1 (0x600d:0x....), autonegotiating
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
| `the RP1 link did not come up before pcie1 (nic init: rp1: PCIe bring-up failed)`, met de `net:`-regel van de reden erboven | de RP1-keten zelf (stap 11), nu al in de schijf-probe gezien; `probe_nic` probeert hem daarna opnieuw. pcie1 gaat door | de `net:`-regel noteren |
| `pcie1: brcmpcie: RESCAL calibration not confirmed, no NVMe on this boot HOPOS_NVME_NONE` | het gedeelde kalibratieblok, alleen te zien als de RP1 hierboven al faalde | noteer |
| `block 0 could not be read: nvme: ... HOPOS_NVME_FAIL` of `mbr: ...: hopfs does not fall back to the whole disk HOPOS_NVME_FAIL`, dan `HOPOS_FATAL` | de partitietabel: onleesbaar, of een hopfs-partitie die niet klopt (de regel zegt wat) | het `-nvme`-image opnieuw schrijven |
| `a partition table without a hopfs partition (type 0xda): hopfs takes the WHOLE disk ... HOPOS_NVME_WHOLE` | een schijf van een ander, of een gewoon kaart-image op de NVMe: de kern neemt alles | boot je van deze schijf: meteen uit, en het `-nvme`-image erop |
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
  de 54 MHz-PLL en de training. (RESCAL loopt weer vóór pcie2, zoals
  bewezen; nieuw is alleen dat de RP1-link eerder in de boot opkomt.)
- Het adresplan: BAR0 op PCIe 0x8000_0000, de DMA op + 0x10_0000_0000.
- De lijn: MIP1, data 8, INTID 287, als flank.
- Dat een M.2-HAT zonder CLKREQ# traint in de stand "safe", en dat de
  voeding er op de Pi 5 zonder ons is.
- De 300 ms: een trage schijf die later traint, is "geen schijf".
- De flip met een schijf, en de C1-stepping onder leeslast.
- Dat de bootloader een MBR neemt met een tweede entry van type 0xDA die
  voorbij het einde van het image (en met maat 0xFFFFFFFF) loopt. Hij hoort
  alleen de FAT-partitie te lezen.

## De CM5 (Compute Module 5 op de CM5 MINIMA REV2)

Besluit van 17-12, tweede stap: een CM5 Lite (4 GB, geen eMMC) op een CM5
MINIMA REV2 met een NVMe 2230 in het M.2-slot, als instap-server. De MINIMA
heeft geen kaartslot: de NVMe is het enige bootmedium. Gebouwd en op de
host bewezen, NIET OP IJZER.

### Wat er is

De CM5 is het Pi 5-board (`board/rpi5`, `Bcm2712<true>`) met de feature
`cm5`; de kern-binary kiest hem met `--features board-cm5`, en heet dan
`cm5` (de bootregel, en een node zonder `hopos.node`: `cm5-4c54`).

| Wat | Hoe | Getest |
| --- | --- | --- |
| DTB | `image/firmware/cm5`: `bcm2712-rpi-cm5-cm5io.dtb` en `bcm2712-rpi-cm5l-cm5io.dtb` (de Lite), allebei op de bootpartitie: de bootloader kiest zelf op de module. De naam zegt "cm5io" omdat de bootloader daarom vraagt, ook op een andere carrier | de plan-toets van pcie1 loopt tegen alle drie de blobs (Pi 5, CM5, CM5 Lite) |
| Ethernet-PHY | op MDIO-adres 0 (de Pi 5: 1), reset nog steeds RP1-GPIO32. De probe neemt het adres van de device tree als daar een PHY antwoordt, anders wat de scan vindt (`HOPOS_PHY_ADDR`) | host-test met een nep-MDIO-bus, en `ethernet-phy@0`/`@1` uit de drie blobs |
| Geheugen (4 GB) | uit `/memory` van de DTB, zoals elke Pi: niets vast | host-test tegen `board/rpi5/testdata/cm5l-4gb.dtb`: twee banken, gigabyte 0 in blokken van 2 MB, 1 tot 3 heel, niets op of boven 4 GB, de staging in het laadvenster, de pool vrij van het vaste deel en de reserve |
| Voeding van de M.2 | `PCIE_PWR_EN` is RP1-GPIO28 (DT `pcie1_3v3`: `regulator-fixed`, actief hoog, 20 ms). Op de MINIMA gaat CM5-pin 106 naar de EN van de AP3441 (5 V naar `M2_3V3`) met R704, 100 k, naar MASSA: zonder ons staat de schijf uit. De probe zet hem hoog zodra de RP1-link er is (eerst niveau en output-enable in de RIO, dan de funcsel: geen dip op een voeding die al stond) en wacht 100 ms; stond hij al zo, dan niets | host-test op een nep-RP1 (bank 1, bit 0, de volgorde, de herkenning); de regulator uit de twee CM5-blobs |
| Volgorde | pcie1 stil (als de bootloader hem liet staan), de RP1-link, de voeding, pcie1 | zie "De NVMe op pcie1" |
| hopfs | in zijn partitie achter de bootpartitie | zie "Booten van de NVMe" |
| Image, config, release | `image/cm5.sh` (`target/hopos-cm5-nvme.img`), `image/cfg/cm5.cfg`, `hopos-cm5-<smaak>-nvme.img.gz` en de flipbundel in `tools/release.sh`, de build in `tools/gate.sh` | de gate bouwt hem, kaal en met gui |

De MINIMA, uit zijn KiCad-bestanden (REV 2.1, 22-03-2025):

- USB-C (J101): voeding en USB 2.0 naar de CM5 (de poort van `rpiboot`).
- SW101 aan de onderkant: `nRPIBOOT`.
- M.2 (J701): PERST#, CLKREQ#, WAKE#, één lane, refclk; `PWR_EN` zoals
  hierboven. Pin 20 en 22 van het slot dragen GPIO4 en GPIO5 van de CM5
  (via R105/R106, 0 Ω): voor een andere kaart dan een SSD.
- HDMI (één poort), ethernet, een fan-connector, I2C (J502) en SPI (J503).
- **Geen UART op een connector.** De console van HopOS is de debug-UART
  van de SoC (0x10_7D00_1000), en die staat op de CM5 niet op de
  moduleconnectoren maar op twee testpunten van de module zelf (TP35 = TX,
  TP36 = RX volgens het project `schlae/cm5-reveng`; de datasheet noemt de
  debug-UART in §2.8, niet door ons nagelezen). GPIO14/15 (de UART van de
  40-pins header, een RP1-UART) komen op de MINIMA nergens uit, en HopOS
  heeft er geen console op.

Dus zo lees je de eerste boot, in deze volgorde van voorkeur:

1. **HDMI**, met het headfull-image (`GUI=1 sh image/cm5.sh`): de
   bootloader toont zijn diagnosescherm (de EEPROM-versie, de bootvolgorde,
   of hij de NVMe ziet), en de kern zet zijn console op het glas zodra de
   framebuffer er is (`HOPOS_FB_CONSOLE`). Dit is de enige weg die ook een
   kern laat zien die vóór het net sterft.
2. **Het net**: `nc <ip> 5555` zodra de node een lease heeft. De ring
   speelt de hele boot af, ook de regels van een kern die net stierf
   (`HOPOS_CONSOLE_CARRIED`). Het headless-image staat met
   `hopos.insecure=1` open op het eigen LAN.
3. Twee draadjes op TP35/TP36 en massa, 115200 8N1 (3,3 V), als de eerste
   twee niets geven.

### De eerste boot, stap voor stap (vanaf de Mac)

**0. Het image.** In de werkboom:

```sh
GUI=1 sh image/cm5.sh        # target/hopos-cm5-nvme.img, console op HDMI
# of: sh image/cm5.sh        # headless: alleen het net (en de testpunten)
```

De regel van mkcard hoort te eindigen op `hopfs partition (type 0xda) from
LBA 139264 to the end of the disk`. Zonder `../hop`-repo: `APP= sh
image/cm5.sh` bouwt de kern zonder Hop (genoeg voor de schijf en het net).

**1. rpiboot op de Mac** (één keer):

```sh
git clone --recurse-submodules --shallow-submodules --depth=1 https://github.com/raspberrypi/usbboot
cd usbboot
brew install libusb pkg-config
make
```

**2. De EEPROM.** SW101 (onderkant MINIMA) op `nRPIBOOT`, USB-C van de
MINIMA aan de Mac (de Mac voedt hem; een hub met eigen voeding als de poort
het niet trekt). In `usbboot/recovery5/boot.conf`:

```
[all]
BOOT_UART=1
POWER_OFF_ON_HALT=1
BOOT_ORDER=0xf6
PCIE_PROBE=1
```

`0xf6`: NVMe, en opnieuw proberen. Er is geen kaart en geen eMMC om naar
terug te vallen; `rpiboot` blijft altijd bereikbaar met de schakelaar.
`PCIE_PROBE=1` omdat de MINIMA geen HAT+-EEPROM heeft. Dan:

```sh
cd usbboot/recovery5
./update-pieeprom.sh
sudo ../rpiboot -d .
```

Klaar als rpiboot zonder fout terugkeert; geef de module daarna nog tien
seconden (hij schrijft de EEPROM zelf, er is geen UART om het te zien; op
HDMI wordt het scherm groen als het gelukt is). Stroom eraf.

**3. Het image op de NVMe.** Schakelaar nog op `nRPIBOOT`, stroom erop:

```sh
sudo ./rpiboot -d mass-storage-gadget64
diskutil list                         # de NVMe als "external, physical", met zijn eigen maat
diskutil unmountDisk /dev/diskN
sudo dd if=/Volumes/EasyFlorData/wt/hopos-nvme5/target/hopos-cm5-nvme.img of=/dev/rdiskN bs=4m
sync
```

macOS kan na de dd melden dat de schijf niet leesbaar is (de
hopfs-partitie): negeren, niet initialiseren. Verschijnt de NVMe hier NIET
(alleen niets, of een schijf van 0 bytes), dan ziet ook Linux hem niet: de
schijf, het slot of de voeding van de M.2, en dan heeft de rest geen zin.
Dit is de goedkoopste proef van `PWR_EN` op dit board.

**4. Booten.** Stroom eraf, SW101 terug, HDMI en ethernet erin, stroom erop.

### Wat je hoort te zien (CM5, van de NVMe)

Op HDMI eerst het diagnosescherm van de bootloader (de bootvolgorde met
NVMe erin, en wat hij laadt). Dan de kern, in deze volgorde (de stappen 2 tot 9 van de
gewone checklist, met `cm5`):

```
fdt: N bytes at 0xf000000, model "Raspberry Pi Compute Module 5 Lite", serial "..."
stage: N KB at 0xf200000
mem: 2 banks, ~4090 MB mapped from the DTB, pool ~3700 MB in N regions
vcmail: T C, ARM 1500 MHz (max 1500 MHz)
boot: HopOS v3.3.3 on cm5, EL2, 4 cores (big), N MB DRAM HOPOS_BOOT
irq: GIC-400: ...
disk: the pcie1 link was up from the previous owner (a flip, or the bootloader booting from NVMe): bus mastering off and PERST# held before the bring-up HOPOS_PCIE1_QUIESCE
net: pcie2 link up (status 0x..b0), RP1 1de4:0001
disk: M.2 power was already on (PCIE_PWR_EN, RP1 GPIO28) HOPOS_NVME_POWER
disk: pcie1 link up after 1xx ms (status 0xb0, gen 2 x1), 01:00.0 vvvv:dddd class 010802 BAR0 at 0x1b80000000 (bus 0x80000000, 16 KB)
disk: nvme <model> at 01:00.0 bar0 0x1b80000000, NVMe 1.x, N blocks of 512 bytes, max transfer N HOPOS_NVME_UP
disk: boot disk: hopfs lives in its partition (type 0xda), blocks 139264..N (M MiB); nothing below block 139264 is written HOPOS_NVME_WINDOW
disk: nvme at 01:00.0 MSI-X via MIP1, INTID 287 (SPI 255, MSI data 8), vector 0 of N, first interrupt after N us HOPOS_NVME_IRQ
disk: up HOPOS_DISK_UP model=<model> blocks=<N - 139264> block_size=512 max_transfer=N
hopfs: stateless (hopos.storage), the index is ignored and the tree starts empty HOPOS_FS_STATELESS
hopfs: mounted M MiB (stateless) HOPOS_FS_UP fresh=1 generation=N
net: rp1 up, PHY at 0 (0x600d:0x....), autonegotiating
net: gem up, link pending (autoneg), RX and TX done on INTID 166 (RP1 MSI-X via the MIP)
net: link up at 1000 Mbps after N ms HOPOS_LINK_UP
```

Twee regels mogen anders zijn zonder dat er iets mis is:

- `M.2 power on (PCIE_PWR_EN, RP1 GPIO28 driven high), waited 100 ms` in
  plaats van `was already on`: de RP1 hield zijn GPIO niet door onze
  bring-up heen (of de bootloader dreef de pin anders). Noteer welke van de
  twee het is: het zegt of de schijf tussen bootloader en kern even zonder
  stroom zat.
- Geen `HOPOS_PCIE1_QUIESCE`: de bootloader liet de link niet staan.

Daarna de proef waar het om gaat: **herstarten**. De node hoort weer van
de NVMe te booten, met dezelfde regels. Dat bewijst dat hopfs de
bootpartitie liet staan. Met `hopos.storage=stateful` in de config: iets
schrijven, herstarten, en `hopfs: tree restored` met `fresh=0`.

Wat het betekent als het anders gaat, bovenop de tabel van "De NVMe op
pcie1":

| Wat je ziet | Betekenis | Doen |
| --- | --- | --- |
| HDMI blijft zwart of op het scherm van de bootloader, de LED van de module knippert een patroon | de bootloader vond geen bootmedium of geen kern, of de EEPROM is niet gezet (het scherm zegt de bootvolgorde en wat hij probeerde) | stap 2 en 3 opnieuw; in de gadget van stap 3 nakijken dat de FAT-partitie `config.txt` draagt |
| de bootloader zegt de NVMe niet te zien | `PCIE_PROBE`, de schijf, of de voeding van het slot in de bootloader | stap 3: ziet de gadget hem wel? |
| de bootloader laadt, dan niets op het glas | de kern sterft vóór de framebuffer, of het is het headless-image | `nc <ip> 5555`; anders de testpunten |
| `fdt: ... model "Raspberry Pi Compute Module 5"` zonder Lite, of een ander model | de bootloader nam de andere DTB; geen fout | noteer |
| `mem:` ver onder 4 GB, of `HOPOS_POOL_FALLBACK` | `/memory` van de bootloader heeft een andere vorm dan de test-blob | de `mem:`-regel noteren |
| `PCIE_PWR_EN (RP1 GPIO28) cannot be driven without the RP1 ... HOPOS_NVME_POWER` | de RP1-link kwam niet op; de regel erboven zegt waarom | eerst de RP1 (stap 11 van de checklist) |
| `M.2 power on ...` en dan `PCIe link does not train (status 0x80) after 300 ms` | stroom gegeven, geen link: 100 ms was te kort voor deze schijf, of GPIO28 is het niet | noteer; een tweede boot (dan stond de voeding al) |
| `hopfs takes the WHOLE disk ... HOPOS_NVME_WHOLE` | op de NVMe staat geen `-nvme`-image | stroom eraf vóór de eerste commit (10 s), stap 3 opnieuw |
| de eerste boot goed, de tweede vindt geen bootmedium | hopfs schreef toch onder zijn venster | NIET verder testen; de MBR uitlezen in de gadget (`sudo dd if=/dev/rdiskN bs=512 count=1 \| xxd \| tail -5`) en noteren |
| `net: no PHY at MDIO address 0 (the cm5 device tree), the scan found this one HOPOS_PHY_ADDR` | de PHY staat ergens anders; het net werkt | het adres noteren |
| `net: rp1: no PHY on MDIO` | de PHY-reset (GPIO32) of de MDIO | noteer; de schijf werkt los daarvan |

### Wat op ijzer nog moet blijken (CM5)

- Alles van "De NVMe op pcie1": deze boot is de eerste keer dat pcie1 op
  ijzer loopt.
- Dat GPIO28 de voeding is en dat 100 ms genoeg is; en of de RP1 zijn
  GPIO's houdt door de PERST# van onze bring-up.
- De vorm van `/memory` op 4 GB (de test-blob is de vorm van de Pi 5).
- Dat de bootloader de DTB met "cm5io" in de naam vraagt op de MINIMA, en
  de MBR met de hopfs-entry neemt.
- De gui-smaak op de CM5 (de framebuffer en de twee xHCI's van de RP1 zijn
  op de Pi 5 gemeten, niet op de module).
- De testpunten van de debug-UART.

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
- **NVMe (Pi 5 pcie1) en de CM5**: gebouwd op 17-12, op de host bewezen,
  niet op ijzer ("De NVMe op pcie1", "De CM5").
- `arm_freq=1500` is de thermische cap op de Pi 5; het klokbeleid volgt hem.
- **QEMU `raspi4b`** heeft geen GENET en geen PSCI; `tools/qemu-rpi4-test.sh`
  bewijst de boot tot de tik en de overgang van de OS-core met de kick naar
  zichzelf, niet het net, een app-core of een kick van een andere core.
