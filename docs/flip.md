# De kern-flip

Een draaiende node vervangt zijn kern zonder herstart. Alleen warm (Derek,
01-11): de apps en Hop draaien door in hun kooien, de volumes blijven, de
lease blijft; alleen de kern wisselt. Een verbinding mag breken: wie hem
had, krijgt een fout of een time-out van zijn stack en verbindt opnieuw
("internet is toch gemaakt om te herconnecten"). Fout flippen is fataal,
zonder opvangmechanismen tot blijkt dat ze nodig zijn.

**De vorm (01-11, docs/besluiten.md): de flip is een gewone boot plus een handoff.** Kern B
loopt dezelfde bootreeks als een koude boot; per stap begint hij leeg, of
neemt hij het stuk van kern A over. Elk onderdeel kent alleen zijn eigen
stuk: kern A vangt het (`capture`), kern B neemt het over (`restore`).
Alleen de flip zelf (`hopos/src/flip.rs`, en `setup` in
`hopos/src/main.rs` dat de stukken uitdeelt) weet dat er een flip is.

De code: `hopos/src/flip.rs` (de haak, de vangst, de sprong en de landing),
`kern/src/kernflip.rs` (het blob, de bundel),
`cpu/src/el2/chain.rs` (de sprong), de feitenpagina
(`abi::layout::facts_pa`, `kernflip::facts`), de poort van de ingangen
(`cpu/src/boot.rs` `admits`, `board/uefi/src/entry.rs`; de UEFI-feiten in
`board/uefi/src/flip.rs`, de boot_args van Apple in
`board/apple/src/head.rs`), `image/flip-bundle.sh` (de bundel) en de
`FLIP_*`-blokken in `board/*/src/slots.rs` (de adressen).

## De reeks, met per stap leeg of uit de handoff

| Stap | Leeg (koude boot) | Uit de handoff | Wie |
| --- | --- | --- | --- |
| klok | de vaste wandklok tot SNTP | `wall_off` van kern A | `clock::restore` in `flip::land` |
| opslag | `hopos.storage` zegt stateless of stateful | de generatie die kern A vastlegde (`keep`) | `storage::start` |
| hok (claims) | `cage::new`: eigen switch-code, CPU_ON | `cage::adopt`, per bewoner `adopt_slot`, `Lifecycle::adopt` | `slots::start` (in `setup`) |
| lease | DHCP | uit de handoff, geen DHCP (H1) | `Node::run` |
| uplink, stack, listener | `SetUplink`, de stack, de listen-socket vóór de lus van poort 0, dan `NET_READY` | idem | `Node::run` |
| slots (net) | | de poorten van de bewoners open (`Lifecycle::republish`) na `NET_READY` | de lifecycle-actor |
| Hop | plaatsen uit de staging, na `NET_READY` | de supervisor terug (`HOPOS_HOP_RESUMED`), na `NET_READY` | `HopNode::supervise` |

De claims van het hok staan synchroon in `setup`, vóór de executor draait:
er draaien cores in de switch-code, en `OsCore::new` en de eerste
plaatsing mogen hun partities, cores en sched-blok niet opnieuw uitdelen.
Wat het hok op het net zet (de poorten), komt pas na de listener. De
ringen sluiten wel meteen aan (`Attach`): een frame van een app vóór de
uplink is er gaat verloren, en dat mag.

**Wat een flip niet overleeft:** de conntrack (een verbinding door de
masquerade breekt; de app krijgt een RST van zijn peer, gemeten op QEMU:
`connection reset by peer`, en verbindt opnieuw), de open verbindingen van
de node-stack (de system-API: de ene retry van applib, O9; ook na een
time-out, want een lange wacht die over de sprong liep hoort nooit meer
iets: de Pi 5, 07-11), de
next-hops, de staat van Hop in de kern (`STATE_PUT`) en een image van
`HOP_RESTART`. Een DNAT naar een gepubliceerde poort is stateloos: een
verbinding naar Hop loopt door zodra zijn poort weer open staat.

**De masquerade begint per boot ergens anders** (`net::nat::masq_start`,
de klok, RFC 6056). Met een vaste start gaf kern B de node-poorten van
kern A opnieuw uit; de peer (de slirp van QEMU) had het oude tupel nog
open en antwoordde de nieuwe SYN met een RST, en Hop kwam niet meer terug
(01-11, twee van drie runs).

**Wat meegaat en wat achterblijft** (Derek, 22-12: "kunnen we niet gewoon
die app niet meenemen?"). Geen enkel slot houdt de flip tegen:

| Slot op het moment van de vangst | Wat ermee gebeurt |
| --- | --- |
| De app draait of slaapt | gaat mee en merkt niets |
| Het image laadt nog | blijft achter (`HOPOS_FLIP_LEFT`). Er draaide niets in, dus zijn nummer, partitie en cores zijn bij kern B vrij, en de volgende start wist de partitie |
| De app is dood, Hop ruimde hem nog niet op | gaat mee, dood. Hop ziet bij kern B zijn exitcode of fout en stopt hem daar, zoals altijd; pas die stop bevestigt dat al zijn cores stil zijn. Een app die tijdens de sprong doodgaat, loopt dezelfde weg |
| Een stop loopt | de stop gaat voor: de lifecycle doet één verzoek tegelijk, en de vangst wacht erop |
| Een start of stop staat nog in de rij | gebeurt niet: na de vangst neemt de lifecycle niets meer aan. Hop vraagt het kern B |

Hop houdt zijn boekhouding. Voor het slot dat achterbleef, krijgt hij op zijn
volgende brok een gewone fout, en dat is een mislukte start: zijn timer
probeert hem opnieuw. **Komt er geen volgende brok, dan ziet Hop het pas als
zijn download een stilte-grens heeft.** De flip breekt de verbinding van die
download (de conntrack gaat niet mee), en wie alleen leest, hoort daar niets
van. Hop 3.2.1 heeft die grens niet: zijn download hangt dan, en elke start
erachter ook, tot een `POST /restart` van Hop. Dit alles geldt voor een flip
vanaf een kern met deze regel. Kern 3.3.4 en ouder als kern A resetten de node
nog na de 202 als een slot laadt of net omviel.

**Na de 202 is er geen weg terug (docs/besluiten.md).** Een vangst die faalt (hopfs
bevriest niet binnen 2 s, of het blob past niet), of een landing die een stuk niet terugkrijgt
(het blob, de cage, een bewoner, de NIC): `HOPOS_FATAL`. Dat is de
`fatal()` van het fundament, `cpu::fatal!`: één regel, de core parkeert,
de pets stoppen en de watchdog reset; wat de kern als laatste zei, staat
in de zwarte doos (hieronder). Wat vooraf te toetsen is, toetst de haak:
de som, de bundel, de switch-code, de maat, de staging en de indeling van
de sprong (`Jump::check`). Wat het blob per slot kan dragen, toetst de start
al (`START_SLOT`): poorten, volumes en hun paden, de groep en de jobnaam. Het
hele blob is 256 KiB; een gewoon slot kost er een paar honderd bytes van.

**riscv64 flipt niet** (`flip::FLIPS`, de haak weigert vóór de 202: `no
flip on riscv64`). De switch-code draait daar uit het kern-image; kern B
zou hem onder de app-harts overschrijven. Wat ontbreekt voor een warme
flip: een kopie van de M-mode-switcher buiten het image (zoals de
plan-regio op arm64), `mtvec` van elk app-hart op die kopie, een
`adopt` in `cage_riscv`, en een trampoline in machine mode in
`cpu::el2::chain` (die zonder gebruiker ging er op 07-11 uit, F2).

## Het blob

`kern::kernflip::Handoff`, versie 8 (`FLIP_ABI` 5), op `FLIP_HANDOFF_PA`
(direct onder het staging-maatwoord), met zijn adres als laatste in de
feitenpagina (de ene ingang, hieronder). De kop is 80 bytes:

| Woord | Wat |
| --- | --- |
| 0, 1 | magic `HOPHAND1`, versie 8 |
| 2 | het aantal bewoners |
| 3 | de generatie van kern B |
| 4 | de wandklok (`wall_off`) |
| 5 tot 9 | de lease: ip en masker, gateway en dns, server en looptijd, T1 en T2, de tellerstand van de ACK; ip 0 = geen lease |

Daarachter de bewoners (`SlotState`: partitie, core, SMP-breedte, groep,
poorten, job, volumes, en sinds versie 8 zijn kooi-blok en zijn VMID), en
als laatste het kooi-geheugen (`kern::cageheap`): het aantal chunks, dan
per chunk zijn basis en zijn bezetting. Er is geen maximum aantal slots
(v3.2.0): het kooi-blok van een slot en zijn VMID liggen niet meer vast in
het plan maar komen bij de plaatsing uit de pool, dus kern B adopteert ze
zoals kern A ze uitdeelde (`Kooi::adopt_slot`); hij haalt de chunks uit
zijn pool (`PartitionPool::adopt_device`), zet ze op Device in zijn map en
neemt hun bezetting over (`Lifecycle::adopt`). De bewonerslijsten van de
cores (arrays van ctx-PA's) liggen in die chunks en blijven waar ze waren,
in de sched-blokken van het plan. `FLIP_ABI` 5 kwam met versie 8: de
switch-code van een kern van ABI 4 leest de lijsten en de VMID in het
ctx-blok niet. Versie 7 kwam op 01-11: de conntrack, de koude
vlag en de nulwoorden van oudere vormen gingen eruit, net als de vier
recorder-stappen zonder schrijver. `FLIP_ABI` 4 liet een kern van 3.0.20
(ABI 3) zo'n bundel weigeren vóór de 202; `FLIP_ABI` 5 (01-11, de ene
ingang) doet hetzelfde met een kern die nog met x3 = `HOPFLIPE` springt.
Zo'n node komt naar deze vorm via zijn bootmedium, niet via een flip.

De vluchtrecorder (een woord per board, `FLIP_RECORDER_PA`, met de stap
waar een flip was en een archief van de poging daarvoor, `HOPOS_FLIP_LAST`
en `HOPOS_FLIP_ARCHIVED` op de koude boot erna) ging eruit op 07-11 (F1):
vóór de 202 is een fout een weigering met een reden, en wat een kern na de
202 als laatste zei, staat in de zwarte doos. De bundel heeft één vorm,
versie 2 met de som van de switch-code (64 bytes kop); versie 1 (56
bytes, van 3.0.x) is een onbekende versie (F3, 07-11).

## Inventaris: wie weet van de flip (01-11)

Gemeten met een grep op `flip|handoff|adopt` in code (geen commentaar,
geen toetsen): 45 bestanden op de start van de vorige ronde (4461670), 43 na
die ronde, buiten `flip.rs` en `kernflip.rs` (weg: `net/src/nat.rs`,
`switch.rs`, `kern/src/nodecfg.rs`; erbij: `hopos/src/net.rs`, de lease); weggelaten zijn de woorden
die iets anders betekenen (`cpu/src/smp.rs` `Handoff`, de `adopt_*` van
applib) en de toetsrol FLIPCONN van appspike. Met de ene ingang (O6) gingen
er nog drie af: 46 op 4dc42af, 43 erna (dezelfde grep, ook over de
toetsbestanden die geen `mod tests` zijn; weg: `cpu/src/boot.rs`,
`cpu/src/el2/chain.rs` en `board/apple/src/head.rs`, die nu alleen een
adres vergelijken of lezen). Het getal zakt weinig: de
meeste plekken zijn de adressen van het board (`FLIP_*` in elk
`slots.rs`) en de adoptie van het hok, en die horen erbij. Wat weg is, zijn
de takken: geen `flip::landed()`, geen `adopted_ok`, geen koude weg, geen
conntrack, geen merkteken in x3 en geen `Stale`.

| Waar | Wat | Kant |
| --- | --- | --- |
| `kern/src/system.rs` | `PrivOp::Flip` (n moet 0 zijn), `FlipBundle`, `FLIP_BUNDLE_JOB`, `MAX_FLIP_PATH` bij een start | de haak |
| `abi/src/systemapi.rs` | `FLIP_BUNDLE_JOB` | de haak |
| `abi/src/layout` | `FLIP_HANDOFF_LEN`, `FACTS_*`, `facts_pa`, `flip_handoff_pa` | adressen, ingang |
| `board/*/src/slots.rs`, `board/uefi/src/flip.rs`, `facts.rs` | `FLIP_*`, `BLACK_BOX`, de feitenpagina van UEFI | adressen, ingang |
| `board/*` | `flip_carry_config` (Apple), `flip_carry_seed` (UEFI) | vangst |
| `board/uefi/src/entry.rs` | x0 = de feitenpagina: de flip-ingang naar de UEFI-feiten | ingang |
| `cpu/src/el2/chain.rs`, `dispatch.rs` | `relocate`, `chain`, `installed_hash`, `adopt` | sprong, hok |
| `hopos/src/storage.rs` | `freeze_for_flip`; `start(keep)` | opslag |
| `hopos/src/usb.rs`, `telemetry.rs`, `watchdog.rs` | `quiesce`, de klok vol, een aai | vangst |
| `hopos/src/net.rs` | `lease()`; `start(lease)`, `NET_READY` | lease |
| `kern/src/slots.rs` | `snapshot`, `validate_adoption`, `adopt`, `republish`, `Life::adopted` | hok |
| `kern/src/partmem.rs`, `pool.rs`, `grants.rs`, `gui/fbgrant` | `adopt` | hok |
| `hopos/src/slots.rs`, `kooi.rs`, `cage.rs`, `cage_riscv.rs` | `start(adopt)`, `adopt_slot`, `cage::adopt`, `supervise(Some)` | hok |
| `hopos/src/main.rs` | `setup` deelt de stukken uit, `hop_adopted` | de reeks |
| `kern/src/rpc.rs` | `Freeze` | opslag |

## De ene ingang (O6)

Kern B start via dezelfde ingang als bij stroom aan, met dezelfde
feitenpagina (Derek, 01-11: generiek, overal dezelfde ingang, x3 weg). Er is
één merkteken op elk arm64-board: **x0 = de feitenpagina**.

1. **De pagina** staat op de boot-scratch van elk board
   (`abi::layout::facts_pa`: boot-scratch + `0x80`, waar tot 01-11 het
   pointer/magic-paar stond), buiten de kern-RAM en de pool. Twee woorden:
   de handoff (het adres van het blob, of 0) en wat de firmware bij stroom
   aan in x0 gaf (de DTB, de boot_args van Apple; op UEFI 0, de feiten van
   de stub staan daar in een eigen pagina, `FLIP_FACTS_PA`).
2. **Stroom aan:** de firmware geeft iets anders in x0, en `kmain` bouwt de
   pagina vóór `discover` opnieuw, met handoff 0 (`flip::facts`,
   `kernflip::facts`). Een oude handoff (een sprong die niet landde, een
   reset na een landing, O6N 04-10) gaat zo vanzelf weg: geen `Stale` meer,
   geen wissen bij het lezen.
3. **Kern A** legt het blob neer, zet de handoff in de pagina en veegt hem
   naar DRAM (`kernflip::hand_over`), en springt met x0 = de pagina, x1 tot
   x3 nul (`cpu::el2::chain`).
4. **De ingang** toetst x0 tegen het vaste adres: een
   register-vergelijking, geen lees op een adres dat de firmware gaf, met
   de MMU uit. Gelijk: een sprong, en elke core mag door (de OS-core is
   niet per se core 0). Anders: de firmware, en alleen core 0
   (`cpu::boot::admits`). Geen firmware geeft dat adres: het
   Linux-bootprotocol zet de DTB of 0 in x0, UEFI de ImageHandle (de
   pagina ligt in het kernvenster dat de stub pas daarna alloceert), iBoot
   de boot_args onder het venster van de M4.
5. **Een koude boot is een boot zonder handoff.** `flip::land` leest het
   blob alleen als de pagina een handoff draagt; een handoff die niet op
   het blob wijst, of een blob dat niet decodeert, is `HOPOS_FLIP_BLOB_BAD`
   (er leven misschien bewoners).

Per ingang:

| Ingang | Board | Wat er met x0 gebeurt |
| --- | --- | --- |
| `cpu::boot` `_start` | QEMU virt, Radxa (U-Boot `booti`), de Pi's na `_pi_start` | de poort (`admits` tegen `__hopos_facts`, een absoluut symbool van de binary), x0 ongeschonden naar `kmain` |
| `board/raspi` `_pi_start` | Pi 4, Pi 5 | x0 in x20 over het kladwerk heen naar `_start` (tot 01-11 ook x3 in x22) |
| `board/uefi` `_start_efi` | QEMU/EDK2, O6N, Altra | x0 = de pagina: de flip-ingang (de UEFI-feiten terug, `hopos_efi_flip_facts`), en `kmain` krijgt de pagina; anders de koude stub en `kmain(0)` |
| `board/apple` `_start_apple` | Mac mini M4 | geen poort (de andere cores wachten in de brievenbus); `apple_early` leest de boot_args uit de pagina, met de MMU uit, en `kmain` krijgt de pagina |
| `cpu::riscv::boot` | QEMU virt riscv64, LicheeRV | niets: riscv64 flipt niet en heeft geen pagina (`flip::FLIPS`); de haak weigert vóór de 202 |

`FLIP_ABI` is 5: een kern A van ABI 4 springt met x3 en de DTB in x0, en een
kern B van deze vorm zou dat als een firmware-boot lezen (op een andere
core dan 0 parkeren, op core 0 koud over levende bewoners heen). Kern A
weigert zo'n bundel vóór de 202, in beide richtingen.

## De procedure, voor elk board

De flip heeft één trigger: `POST /flip` op de agent-API van Hop, achter
dezelfde HMAC als een jobspec (met `hopos.insecure=1` zonder).

1. Bouw de bundel van dezelfde bron als de draaiende kern, met een eigen
   stempel: `HOPOS_STAMP=B sh image/flip-bundle.sh <board>` (board: `virt`,
   `uefi`, `o6n`, `altra`, `rpi4`, `rpi5`, `radxa`, `apple`). Uitvoer:
   `target/hopos-<board>.flip`, `.sha256` (het vertrouwensanker) en
   `.switch` (de som van de switch-code).
2. Zet hem op een webserver en vraag de flip aan:

   ```sh
   curl -X POST -H 'Content-Type: application/json' \
     -d '{"url":"http://LAPTOP:8000/hopos-<board>.flip","sha256":"<de som uit .sha256>"}' \
     http://NODE:8080/flip
   ```

   `202`: de kern nam de bundel aan en springt over een halve seconde; er
   is geen weg terug. `502` met een reden: de kern weigerde en draait door.
   `switch code mismatch`: deze bundel kan niet warm; de weg is het
   bootmedium.

3. Kijk naar de console, in deze volgorde:

   | Kern | Marker | Betekenis |
   | --- | --- | --- |
   | A | `HOP_FLIP` (slot 1) | Hop haalt de bundel |
   | A | `HOPOS_FLIP_SWITCHCODE_OK` | de switch-code van de bundel is die van de bewoners |
   | A | `HOPOS_FLIP_STAGED` | som getoetst, beeld plat en gerelokeerd, de sprong past |
   | A | `HOP_FLIP_ACCEPTED` (slot 1) | Hop kreeg het ja (de 202) |
   | A | `HOPOS_FS_FROZEN generation=N` | hopfs vastgelegd en dicht (alleen met een schijf) |
   | A | `HOPOS_FLIP_JUMP gen=G` | de laatste regel van kern A |
   | B | de bunny, `HOPOS_FLIP_BOOT gen=G` | het blob is gelezen, met de lease |
   | B | `HOPOS_BOOT gen=G stamp=B` | de nieuwe kern met het nieuwe stempel |
   | B | `HOPOS_FS_UP fresh=0 generation=N` | dezelfde N als bij `HOPOS_FS_FROZEN` |
   | B | `HOPOS_FLIP_ADOPT n of n resident(s)` | alle bewoners terug |
   | B | `HOPOS_DHCP_CARRIED`, `HOPOS_NET_UP`, `HOPOS_SYSTEM_UP` | de lease van kern A, de stack en de listener, zonder DHCP |
   | B | `HOPOS_FLIP_SETTLED` | het net luistert binnen de gratie |
   | B | `HOPOS_SLOT_PUBLISH` (per bewoner), `HOPOS_HOP_RESUMED` | de poorten weer open, Hop draait door |

### Per board

| Board | Bundel | Koud adres | Staging, blob, trampoline | Bewezen |
| --- | --- | --- | --- | --- |
| QEMU virt | `flip-bundle.sh virt` | `0x4020_0000` (link.ld) | de staging van QEMU op `0xB020_0000`, de boot-scratch-pagina's op `0xB000_0000` | `sh tools/qemu-test-flip.sh`, ook `MISMATCH=1` en `OSCORE=1` |
| UEFI (EDK2) | `flip-bundle.sh uefi` | de basis die de firmware koos (`__efi_head`), binnen `SizeOfImage` | de loader-regio van het kernvenster (`0x5000_0000` + 256 MB) | `BOARD=uefi sh tools/qemu-test-flip.sh` |
| Orion O6N | `flip-bundle.sh o6n` | idem | idem, venster op `0x8800_0000` | op ijzer (ALLES.md) |
| Ampere Altra | `flip-bundle.sh altra` | idem | idem, venster op `0xB000_0000` | op ijzer, 03-10 (ALLES.md) |
| Pi 4, Pi 5 | `flip-bundle.sh rpi4` / `rpi5` | `0x80000` (link-raspi.ld) | achter de initramfs van Hop op `0x0F20_0000`, de boot-scratch op `0x0F10_0000` | op ijzer (ALLES.md); de ingang ook op QEMU raspi4b (`BOARD=rpi4 sh tools/qemu-test-flip.sh`) |
| Radxa Zero 3E | `flip-bundle.sh radxa` | `0x0221_0000` (link-rk3566.ld) | het staging-venster op `0x0780_0000`, de trampoline op de bovenste pagina van de kern-RAM (`0x061F_F000`), buiten de heap | op ijzer (ALLES.md); de ingang is `_start`, dezelfde als virt (`OSCORE=1`) |
| Mac mini M4 | `flip-bundle.sh apple` | `0x101_0000_0000` (link-apple.ld `KERN_BASE`, het RAM-venster) | de staging in de loader-regio (`LOADER` + 2 MB) met het blob vlak onder de stagingkop; de trampoline op de bovenste pagina van de kern-RAM, buiten de heap (`board/apple/src/slots.rs`) | op ijzer geflipt tot 3.0.20 (24-10, ALLES.md), met het blob van versie 6 |

Wat per board eerst te kijken is, morgen op het ijzer:

- **UEFI, O6N, Altra.** Een geflipte kern komt binnen zonder firmware:
  `_start_efi` ziet x0 = de feitenpagina en leest de feiten van de koude
  stub uit de UEFI-pagina (`FLIP_FACTS_PA`, `board/uefi/src/flip.rs`). Die
  pagina schrijft alleen een stub van déze versie. Boot de node dus eerst
  koud van een stick met deze code; een kern met de oude ingang (x1 = 0,
  `FLIP_ABI` 4) weigert de bundel vóór de 202. Na de flip staat er geen
  `HOPOS_UEFI_STUB` op de console: er is geen ConOut meer, de eerste regel
  is de bunny. De nieuwe kern moet in de maat van de oude passen (`image
  too large` anders).
- **Pi 4, Pi 5.** De nieuwe kern komt binnen op `_pi_start` met x0 = de
  feitenpagina (`0x0F10_0080`, de boot-scratch in het laadvenster) en x1
  tot x3 nul, op de core waar de oude kern draaide. `_pi_start` geeft x0
  door (x20), en `_start` laat een andere core dan core 0 alleen met dat
  adres door. De pagina draagt de DTB-pointer die de firmware de eerste
  kern gaf: de firmware legde de DTB in het laadvenster
  (`device_tree_address`), buiten de kern-RAM en de pool, en de oude kern
  toetst vóór de sprong dat daar nog een FDT-kop staat
  (`HOPOS_FLIP_REFUSED firmware DTB gone`). Bewezen op QEMU raspi4b
  (`BOARD=rpi4 sh tools/qemu-test-flip.sh`): core 1 met x0 = de pagina komt
  door `_pi_start` en `_start` tot kmain en leest dezelfde DTB uit de
  pagina (`fdt:`); met de DTB in x0, zoals de firmware, parkeert hij na
  `P2`. De Pi houdt zijn kern op core 0 (`board_raspi::os_core`, de
  SPI-route van de GIC-400), dus op ijzer landt een flip altijd op core 0;
  een kern die elders landt, verhuist terug (`HOPOS_OSCORE_MOVE`). Op ijzer
  eerst kijken: de 'P2' en de bunny na `HOPOS_FLIP_JUMP`, en `fdt:` met
  hetzelfde adres als bij de koude boot. De staging is de plek van het
  initramfs van Hop; het nieuwe beeld gaat erachter, zodat Hop er blijft
  liggen voor een herstart van Hop op de nieuwe kern.
- **Radxa.** De ingang is `_start` zelf (U-Boot `booti`), met dezelfde
  poort als virt: `OSCORE=1 sh tools/qemu-test-flip.sh` bewijst een flip
  vanaf core 1 op precies die code. De DTB en de initrd (`hopos.cfg`)
  liggen in gaten van de pool (`FW_HOLES`), en de feitenpagina op de
  boot-scratch in het structuurvenster (`0x062E_0080`) draagt het adres van
  de DTB.
  De trampoline staat in de kern-RAM, op de bovenste pagina: het enige
  uitvoerbare RAM buiten de pool. Die pagina is niet van de heap: het
  linkscript (`hopos/link-rk3566.ld`) laat de heap een pagina eerder
  ophouden en toetst bij het linken dat `__heap_end` niet boven de
  trampoline komt (`KERN_BASE + __hopos_flip_tramp_off`, uit
  `hopos/src/flip.rs`: een afstand, want de schaduwlink van de bundel
  verschuift het beeld en niet de trampoline). Tot 07-11
  (F5) was het de bovenste heap-pagina, met de hoop dat de heap hem op het
  moment van de flip niet uitdeelde. `cpu::el2::chain` staat de kern-RAM
  toe zolang het beeld de trampoline niet raakt (`FLIP_IMAGE_END`).
- **Mac mini M4.** De nieuwe kern komt binnen op `_start_apple` met x0 =
  de feitenpagina op de boot-scratch (`LOADER` + `0x80`); `apple_early`
  leest daar met de MMU uit de boot_args van iBoot, en `kmain` krijgt de
  pagina. iBoot legt het bootobject bij elke firmware-boot terug over de
  boot-scratch, en dat mag: bij stroom aan komt de pagina er toch opnieuw.
  De trampoline staat zoals op de Radxa op de bovenste pagina van de
  kern-RAM, die `hopos/link-apple.ld` buiten de heap houdt (dezelfde
  toets bij het linken); niet op de boot-scratch zoals op de andere
  boards, want daar legt iBoot bij een reset het bootobject terug, en de
  kale vector van de trampoline (`HOPOS_FLIP_TRAP`) moet die overleven.
  Op ijzer eerst kijken: de eerste regel op de dockchannel (`hopos x`) na
  `HOPOS_FLIP_JUMP` draagt dezelfde boot_args als bij de koude boot, en de
  kaart en de pool van `fwinfo` zijn die van de koude boot.

## De faalmodi

Vóór de 202 is elke fout een weigering (`HOPOS_FLIP_REFUSED <reden>`,
`HOP_FLIP_FAIL` en `502` bij Hop), en kern A draait door:

| Reden | Wat |
| --- | --- |
| `sha256 mismatch` | de bytes zijn niet wat de som zegt |
| `bundle invalid` | geen HOPRELO1-staart, een staart van een andere versie dan 2 (versie 1, van 3.0.x, droeg de som van de switch-code niet), een afgekapte stroom, een beeld buiten de grenzen, een relocatie die niet klopt |
| `flip ABI mismatch` | een bundel van een andere vorm (een kern van ABI 4 weigert een bundel van ABI 5, en omgekeerd) |
| `switch code mismatch` | de EL2-switch-code is een andere dan die waarin de bewoners draaien |
| `image too large` | het beeld past niet in de staging of op het koude adres |
| `jump layout` | de trampoline, de vensters of de kopie van de sprong kloppen niet (`Jump::check`) |
| `firmware DTB gone` | op een DTB-board staat op x0 van de firmware geen FDT-kop meer |
| `no flip on riscv64` | riscv64 flipt niet |
| `a flip is already under way` | een tweede FLIP (`HOPOS_FLIP_BUSY`) |
| `Version { have: n, want: 0 }` (system-API) | een vlag in `n`, zoals de koude flip van een oudere Hop |

Na de 202 is elke fout `HOPOS_FATAL` en een koude boot (de bewoners
beginnen opnieuw, hopfs houdt hun volumes):

| Marker na `HOPOS_FATAL` | Waar |
| --- | --- |
| `HOPOS_FS_FREEZE_FAIL`, `HOPOS_FLIP_FAIL` | kern A: de vangst of de sprong |
| `HOPOS_FLIP_BLOB_BAD` | kern B: de feitenpagina draagt een handoff, maar die wijst niet op het blob, of het blob decodeert niet |
| `HOPOS_FLIP_ADOPT_FAIL` | kern B: de cage, een bewoner of de lifecycle weigert de adoptie |
| `HOPOS_NIC_FAIL`, `HOPOS_NET_FAIL` | kern B: het net komt niet terug |

En verder:

| Marker | Wat er gebeurt |
| --- | --- |
| niets na `HOPOS_FLIP_JUMP` | kern B hangt vóór zijn console; alleen een hardware-watchdog helpt. De volgende koude boot speelt de zwarte doos af: wat kern B nog zei, of niets |
| `HOPOS_FLIP_TRAP` | op de volgende koude boot: de sprong of de eerste stappen van kern B faalden op de kale vector van de trampoline (ESR, ELR, FAR) |
| `HOPOS_CONSOLE_CARRIED` | bij elke boot, als eerste regel: hoeveel bytes van een vorige kern nog in de console-ring staan; `nc NODE 5555` speelt ze af vóór de nieuwe boot (de zwarte doos, hieronder) |

## De zwarte doos

De zwarte doos zegt wat een kern als laatste zei, ook na een flip of een
reset. Aanleiding: de Pi 5 zonder UART (30-09). Een geflipte kern
stierf daar vlak na de landing; de koude boot erna meldde alleen de stap
van de vluchtrecorder ("landed"), want de TCP-console
(`hopos/src/conport.rs`) kwam pas na DHCP en zijn ring lag in de BSS van
de dode kern. Sinds 07-11 is de doos het enige spoor (F1): de recorder
ging eruit.

Sinds 01-11 is de zwarte doos de console zelf: één ring op een vaste plek
(`kern/src/conport.rs`, `hopos/src/conport.rs`), met de
UART, tcp/5555 en `NEXT_LOG` 0 van Hop als lezers. De kop (magic
`HOPCON01`, de ringmaat, de schrijfpositie en de posities van de UART en
van Hop) en elke schrijf gaan meteen naar DRAM, want een watchdog-reset
spoelt geen cache. Een kern opent de ring die er ligt in `kmain`, vóór de
bunny, en schrijft verder: na een flip of een reset staat de console van
de vorige kern dus vóór die van de nieuwe op 5555, zet de UART eerst wat
er nog niet op de draad stond (hoogstens 8 KiB), en leest Hop verder waar
hij was. Alleen een andere magic of maat is een verse ring. De flip weet
er niets van.

| Board | Doos | Waarom die een reset overleeft |
| --- | --- | --- |
| Pi 4, Pi 5 | `0x0F1B_7000` (het blob min 32 KiB) | het laadvenster, in het gat van de boot-scratch tussen de trampoline (`0x0F10_2000`) en het blob (`0x0F1B_F000`); de firmware schrijft er alleen de DTB (`0x0F00_0000`) en de initramfs (`0x0F20_0000`) |
| QEMU virt | `0xB00B_8000` | hetzelfde gat onder `0xB00C_0000`; een QEMU-reset laadt alleen de ROM's terug (de kern op `0x4020_0000`, de staging) |
| UEFI, O6N, Altra | loader-regio + `0xB_8000` (virt: `0x600B_8000`) | hetzelfde gat, boven de feitenpagina van de stub (+ `0x3000`, 8 KiB) |
| Radxa Zero 3E | `0x0630_8000` (`slots::BLACK_BOX`, 32 KiB) | het plan had de doos al, in het structuurvenster naast de levenstekens, Device |
| Mac mini M4 | ADMIN + `0xc0_8000` (`slots::BLACK_BOX`, 32 KiB) | idem, in het kooi-venster achter de kooi-regio; niet op de boot-scratch, want iBoot legt daar het bootobject terug (01-09) |
| riscv64 | geen: de ring staat in .bss | nog geen plek die bewezen een reset overleeft |

De plek staat per board in zijn `slots.rs` (`BLACK_BOX`), met daar de
`const`-asserties: op virt en de Pi's boven de trampoline, op UEFI boven
de feitenpagina, op de M4 achter de kooi-regio en binnen het kooi-venster, op de Radxa binnen zijn structuurvenster. Op virt, de Pi's
en UEFI ligt hij per constructie direct onder het blob (het blob min 32
KiB). `hopos/src/conport.rs` leest die plek en toetst alleen dat de doos
op 64 bytes ligt.

## De boot-guard

De flip heeft geen eigen guard meer: de ene guard van 120 s van de
watchdog (O1, `kern::watchdog::GUARD_SECS`) geldt voor elke boot, ook na
een landing. Komt kern B niet tot een levensteken (een self-dial die
verbindt, en Hop die slaat), dan houdt de watchdog zijn pets in
(`HOPOS_BOOT_GUARD_EXPIRED`) en reset de node koud. Luistert het net
(`net::NET_READY`: de lease, de stack en de system-listener), dan zegt
`flip::settle` `HOPOS_FLIP_SETTLED`.

## Toetsen

- `sh tools/qemu-test-flip.sh`: virt warm. Hop en FLIPCONN (een appspike
  met een uitgaande TCP-verbinding door de masquerade naar een echo op de
  host) leven door; FLIPCONN krijgt na de sprong een fout van zijn stack
  (`HOPOS_APPSPIKE_FLIPCONN_BROKE read: ... connection reset by peer`),
  verbindt opnieuw en krijgt drie antwoorden via kern B
  (`HOPOS_APPSPIKE_FLIPCONN ok ... breaks=1`). Verder: dezelfde
  hopfs-generatie, de lease (`HOPOS_DHCP_CARRIED`, geen
  `HOPOS_DHCP_BOUND` na de landing), één `HOP_BOOT`, een jobspec op kern B,
  en de zwarte doos na een `system_reset` over QMP: kern A boot koud op
  dezelfde ring (`HOPOS_CONSOLE_CARRIED` met meer dan 0 bytes), en
  tcp/5555 speelt de laatste `HOPOS_APPSPIKE_DONE` van kern B af vóór de
  bootregel van kern A. Een TCP-verbinding naar
  Hop die op kern A opengaat, mag breken (alleen gemeld); gemeten liep hij
  drie van drie keer door. Rood is ook `HOPOS_FATAL`.
- `MISMATCH=1`: een andere switch-code-som; groen alleen bij een weigering
  vóór de sprong.
- `OSCORE=1`: de kern op core 1; kern B komt daar door `_start`.
- `BOARD=rpi4`: de flip-ingang van de Pi op QEMU raspi4b.
- `BOARD=uefi`: onder EDK2, met de PIE-basis en de feitenpagina.
- Host: `kern` (`kernflip`: `handoff_round_trip` met de lease,
  `a_lease_of_zero_is_no_lease`, de bundel van één versie; `slots`:
  `adoption_separates_cages_from_smp_cores` met `republish`), `net`
  (`the_first_masquerade_port_moves_with_the_clock_and_stays_in_range`),
  `cpu` (`chain`, `boot`).

Ongetoetst (geen QEMU): de M4, en het ijzer van de Pi 4, de Pi 5, de Radxa,
de O6N en de Altra.

## Lessen

- 29-09: de eerste flip met een app op een app-core (FLIPCONN) hing de
  OS-core van kern B, zonder regel, zodra Hop daarna een taak plaatste. De
  `Ack` van de switch is een brievenbus met één plaats, en de adoptie
  stuurt twee `Attach`-en met dezelfde `Ack` vóór de switch draait. Bij één
  plaats is het volgnummer "gevuld" van de ene ronde hetzelfde getal als
  "leeg" van de volgende, dus het tweede resultaat won het slot opnieuw en
  daarna draaide elke `try_recv` voor altijd (gevonden met `info registers`
  over QMP: de PC in `cage::attach`, in `Mailbox::try_recv`). De fix zit in
  `sync::mpsc`: de producer toetst `enq - deq < N` vóór de claim. Een flip
  met alleen Hop (op de OS-core) zag het nooit.
