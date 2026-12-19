# HopOS v3: de omschrijving

Wat het systeem is, laag voor laag, uit de code gelezen en niet uit de
andere docs. Het doel is review: een omschrijving maakt zichtbaar wat twee
keer bestaat, wat op de verkeerde plek staat en wat geen eigenaar heeft. Het
eerste deel beschrijft; het laatste hoofdstuk, "Opgevallen bij het
schrijven", verzamelt wat dubbel of scheef lijkt, met paden.

Stand: main op 333d91e (04-10-2026), met het config-venster van a6ceae5.
Regelnummers verschuiven; de padnamen blijven.
Bijgewerkt op 24-10-2026 (main op 2d1ed1f) langs de code; §8 houdt
alleen wat nog open is (30-11). De volgorde in de tijd en de afwegingen per
stap: [sequence-hopos.md](sequence-hopos.md); de besluiten:
[besluiten.md](besluiten.md).

## 1. In één alinea

HopOS is één statische binary die het hele OS is. Core 0 (of de core die
`hopos.system.core` aanwijst) draait de kern op EL2 (riscv: machine mode). Elke
app is een ELF in een eigen fysieke partitie achter een hardware-kooi
(stage-2 op arm64, PMP plus Sv39 op riscv), op een eigen core of op een core
die hij expliciet deelt. Er is geen shell, geen libc, geen proces: een app
praat met de kern via een gedeelde pagina, twee ringen en één TCP-verbinding.
De kern is alleen mechanisme. Hop, de orchestrator, is de eerste bewoner:
een app met het ene recht om andere apps te plaatsen, te stoppen en te
vervangen. De kern bezit de kooi, de switch, de opslag en de klok; Hop bezit
het beleid.

## 2. De lagen

```
                 apps/  appspike/  go/ (tamago)           ← apps, elk in een kooi
                 applib/  (runtime, leannet, system-API-client)
 ─────────────────────────── abi/ (het contract) ───────────────────────────
 hopos/          de binary: kiest één board, spawnt alle taken, de lijm
 kern/  net/     lifecycle, system-API, hopfs, flip  |  switch, NAT, pomp
 gui/  media/    fb-grant, USB-invoer, VOP2  |  VPU-driver, optisch
 usb/            de bus: de bouwsteen van gui en media
 board/          het Board-contract + 11 boards
 driver/         één crate per device (± 35)
 cpu/  fw/       boot, vectoren, kooi, switcher, OS-core  |  FDT, ACPI, ADT
 executor/ sync/ heap/ bounded/ dev/ netdev/ blkdev/      ← het fundament
```

Omvang in regels (Rust plus asm en scripts, incl. toetsen): driver 35k,
board 25k, kern 21k, cpu 16k, apps 13k, applib 13k, hopos 11k, tools 9k,
net 7k, abi 7k, gui 5k, media 5k, fw 5k, image 3k, de rest samen 6k.

De afhankelijkheden lopen van boven naar beneden. kern hangt bewust niet af
van net, cpu of board: al het ijzer komt binnen als trait (`kern/src/cage.rs`).
net kent geen kern. Alleen hopos kent alles en verbindt het.

## 3. Afspraken die overal gelden

- **Firmware eerst** (Derek, 30-11-2026). Alles wat de firmware doet, doet
  HopOS niet. Alles wat de firmware niet doet en wel gedaan moet worden,
  doet HopOS wel. Dat "alles" is een vaste lijst: de CPU op- en
  terugklokken (met de temperatuur die daarvoor nodig is, en de fan waar de
  firmware hem laat liggen), het geheugen, de NVMe, het LAN, en in de
  headfull-smaak USB en het scherm. Wat de firmware van een board regelt,
  laat HopOS daar helemaal liggen, niet half; meer dan dit rijtje doet
  HopOS niet. Voorbeelden: de klok van de Radxa en de Altra is van de
  firmware. Op de Mac mini M4 en M6 doet de firmware geen van beide: iBoot
  zet de clusters op een vaste stand en laat ze daar (de M6: E op 972 MHz,
  P op zijn top), en de SMC laat de fan op zijn minimum staan (aurora: ook
  bij 93 C). Daar stuurt HopOS de klok en de fan.
- **Eén eigenaar per staat**, en die eigenaar is een taak (het handboek,
  `rustdoc/README.md` §1). Wie iets wil, stuurt een bericht. Een tabel die
  één taak schrijft en velen kort lezen is een `Local<RefCell<T>>`. De twee
  toegestane sloten: de heap (`heap::HeapLock`) en de console
  (`cpu/src/console.rs`).
- **Alleen `dev` raakt device-geheugen.** Geen `read_volatile`, geen barrière
  en geen cache-onderhoud buiten `dev/` (geverifieerd met grep). Een driver
  krijgt een `dev::Pa` van het board en leest via `Reg<T>`/`regs`.
- **Een driver vindt niets zelf.** Het board ontdekt het device (FDT, ACPI,
  ADT, PCI-walk), mapt het, geeft de driver een registerbasis en een
  DMA-regio die alleen van die driver is.
- **De interruptketen** is overal gelijk: de controller claimt, een
  `IrqAck` van de driver maskeert het device, een `sync::Signal` gaat aan,
  en de eigenaar-taak doet het werk. Nooit werk in exception-context. Het
  masker gaat pas weer open als de ring leeg is.
- **Faalbaar alloceren.** `BoundedVec` geeft `Full`, `try_reserve` in plaats
  van `push`, de executor boxt met `try_box`.
- **Een gebeurtenis, geen klok.** Taken slapen op een `Signal` of een
  deadline, niet in een poll-lus (`docs/apps.md`). Wat toch pollt, staat met
  zijn reden in §4.11; verder pollt niets.

## 4. Van stroom aan tot een app op de draad

### 4.1 Boot

| Pad | Ingang | Wie |
| --- | --- | --- |
| arm64 nVHE (qemuvirt, Pi's, Radxa) | `cpu/src/boot.rs` `_start` (op de Pi eerst `_pi_start`) | core 0, of een core met de feitenpagina in x0 (`admits`) |
| UEFI (generiek, O6N, Altra; VHE of nVHE) | `board/uefi/src/entry.rs` `_start_efi`: zelf-relocatie, EFI-memmap, `ExitBootServices`, `uefi_enter_kernel` | de BSP |
| Mac mini M4 | `board/apple/src/head.rs` (eigen relocatie, VHE-only) | iBoot of m1n1 |
| riscv64 machine mode | `cpu/src/riscv/boot.rs` `_start`; andere harts in een postvak-lus | hart 0 |

De drie arm64-ingangen zetten stack, BSS, vectoren (`__hopos_vectors`),
de identity map en de MMU. Die van riscv zet stack, BSS, `mtvec` (de trap
`__hopos_trap`) en de FPU, zonder MMU: machine mode vertaalt niet. Alle
vier roepen `kmain(x0, el)` in `hopos/src/main.rs` aan. Een
flip-boot komt via dezelfde ingangen binnen, met x0 = de feitenpagina op de
boot-scratch (O6, `docs/flip.md`): de handoff en wat de firmware bij stroom
aan gaf. `kmain` leest de pagina vóór `discover` (`flip::facts`), en bouwt
hem bij stroom aan opnieuw, zonder handoff: een koude boot is een boot
zonder handoff. riscv64 flipt niet en heeft geen pagina.

`kmain` doet console, privilegetoets (EL2 of M-mode, anders parkeren), heap,
`discover`, en `move_to_os_core`: wijst `hopos.system.core` een andere core aan,
dan start `cpu::smp::start_one` die core en wordt de boot-core een app-core
(`cpu::el2::hold`). Daarna `setup` en `exec.run`.

`setup` (`hopos/src/main.rs`) zet in deze volgorde op: flip-landing,
klok, conport, wandklok, het zaad (`seed`), de rol van de staging plus het
`Privilege`-token voor slot 1, opslag (probe, hopfs-actor, committer),
codec, system-API, interrupts met een IRQ-taak, de taken tick, watchdog,
telemetrie en load, de node-config, de NIC (pomp, switch, poort 0, DHCP,
listeners), USB-invoer, flip en slots. Ten slotte Hop in slot 1 (64 MiB,
LicheeRV 10 MiB) of de adoptie van de bewoners na een flip, in beide gevallen
onder zijn supervisor (§4.3). Hop draait in de idle van de kern op de
OS-core (`sleeper.host`).

### 4.2 De OS-core en de app-cores

De OS-core is gastheer: als de executor van de kern niets te doen heeft,
geeft `ArmSleeper::sleep` (`cpu/src/idle.rs`) de core in modus Resident aan
bewoners op EL1 onder stage-2 (`cpu/src/el2/oscore.rs`, `OsCore::run`). De
kern neemt hem terug via IRQ, kick, CNTHP-timer of een yield. riscv volgt
dezelfde vorm (`cpu/src/riscv/oscore.rs`) en deelt de rotatieregel
(`round`, `next`, `due`) en de bewonerslijst (`cpu/src/el2/roster.rs`).

Een app-core draait de **switcher** (`cpu/src/el2/switch.rs`), assembly in
drie smaken (nvhe, vhe, apple) die positie-onafhankelijk naar de plan-regio
gekopieerd wordt (descriptor `HOPSWTC1` met FNV). Een app komt binnen via
`_tramp` (VTTBR, VTCR, HCR, ERET naar EL1) en verlaat de core alleen met een
HVC: #0 exit, #1 yield met wektijd, #4 een sibling wekken, #6 de OS-core
kicken. De wissel is coöperatief: round-robin over de bewoners die due zijn.
Op riscv heeft de switcher een kill-tick van 10 ms, de enige preemptie in
HopOS.

De **kooi** op arm64: stage-2 met 4 KB-granule, 39-bit IPA, 2 MB-blokken,
tabellen in het kooiblok (`cpu/src/el2/stage2.rs`). Intrekken is nullen,
vegen, `tlbi alle1is`. Op riscv: een TOR-whitelist in PMP plus een
Sv39-relocatie (`cpu/src/riscv/{pmp,sv39}.rs`), geschreven door
`hopos/src/cage_riscv.rs`; de switcher leest `pmpcfg0` terug en weigert de
bewoner als het niet klopt.

### 4.3 Een slot van plaatsing tot stop

Wie wat bezit:

| Eigenaar | Staat | Waar |
| --- | --- | --- |
| `Lifecycle` (actor) | partities, het kooi-geheugen, cores, bewoners, kooi, grants | `kern/src/slots.rs`, `kern/src/cageheap.rs` |
| `Servicers` (leesbare tabel) | per levend slot generatie, mounts, job, partitie | `kern/src/slots.rs` |
| servicer-taak per levensduur | de outbox-lezer van één levensduur | `kern/src/slots.rs` |
| `System` | lopende image-stromen, het Privilege-token, de staat van Hop | `kern/src/system.rs` |
| supervisor van Hop (taak) | Hop's spec, zijn image en het vorige | `hopos/src/slots.rs` |
| `FsActor` | de hopfs-boom | `kern/src/rpc.rs` |
| `StoreQueue` | 8 openstaande store-ops | `kern/src/store.rs` |
| `Switch` (actor) | poorten, ringhelften, NAT | `net/src/switch.rs` |
| `Pump` | de NIC | `net/src/pump.rs` |

Er is geen maximum aantal slots (01-11). Een slot bestaat van de plaatsing
tot de stop: de kern geeft het laagste vrije nummer (zoals een fd) en kent
alleen "past het". Zijn tabellen groeien met het hoogste nummer dat er ooit
tegelijk was (`kern::SlotVec`, zoals de fd-tabel van Linux); zijn kooi-blok,
zijn VMID en de groei van een bewonerslijst komen bij de bouw uit het
kooi-geheugen (chunks van 2 MiB uit de pool, `kern/src/cageheap.rs`) en gaan
bij de stop terug. Het plan is per core: cores zijn vast. Het slot-LAN is
10.100.0.0/16, het slot zestien bits (`abi::layout::SLOT_MAX`, een grens van
het adres). `PrivOp::Slots` geeft de bezette slots in stukken, zoals
`getdents`.

1. **Start.** Hop stuurt `START_SLOT` over de system-API. `System::start`
   toetst env, poorten en mounts en vraagt de lifecycle om een claim.
   `Lifecycle::claim` kiest het slot (het laagste vrije, behalve dat van
   Hop), cores (`kern/src/pool.rs`: dedicated, een sharegroep, of de
   OS-core als groep `system`), alloceert een partitie
   (`kern/src/partmem.rs`, best-fit op 2 MiB, levensloop als type
   `Partition<Free|Owned>`) en scrubt die in brokken.
2. **Stromen.** Hop stroomt de ELF met `STREAM_IMAGE`. `Placer`
   (`kern/src/system.rs`) schrijft elk segment rechtstreeks in de partitie,
   leest daarna de symbolen, en `abi::place::build` zet de vier woorden die
   de kern patcht (RamStart, RamSize, slotHint, ABI-stempel). Een Go-image
   (stempel 10) gaat door dezelfde weg.
3. **Wapenen.** `Lifecycle::arm`: poorten publiceren bij de switch, de kooi
   bouwen (het kooi-blok, de VMID en plaats in de bewonerslijsten uit het
   kooi-geheugen; de ringen aan de switch), grants, de servicer registreren
   (de kooi spawnt er één voor deze levensduur, `Cage::serve`), dispatch, en
   wachten tot de boot niet meer pending is. Een
   fout vóór de dispatch is een rollback; een onzekere dispatch is
   `HOPOS_FATAL` (de watchdog reset, docs/besluiten.md).
4. **Draaien.** De servicer leest de outbox (logregels naar de console en
   `NEXT_LOG`, SMP-verzoeken naar de lifecycle).
5. **Stop.** `STOP_SLOT` met een termijn (Hop: 3 s): de kill-vlag met die
   termijn in ms erin (`CTRL_KILL`; 1 was de oude vorm zonder termijn),
   poorten weg, wachten op stil, anders revoke met 1 s gratie. Tijdens het
   wachten houdt de app zijn net, zijn generatie (dus de system-API) en zijn
   outbox-lezer: dat is zijn gratie, SIGTERM vóór SIGKILL. Dan pas evict
   uit de tabel en de ringen van de switch. Stil: partitie, kooi-blok, VMID
   en cores vrij. Niet stil: `HOPOS_FATAL`. De servicer-tabel meldt de stop
   (`Servicers::take_stopped`) en de committer legt hopfs vast.

**Hop zelf.** Hop is de bewoner van slot 1, en de kern is zijn supervisor
(`Supervisor`, `hopos/src/slots.rs`). Eén taak plaatst hem, bewaakt hem
(elke wissel één regel) en herstart hem alleen als hij daar zelf om vraagt,
terwijl elke andere bewoner doordraait:

- **Een vraag van Hop** (`HOP_RESTART`, met hetzelfde image of een nieuw
  dat hij rauw stroomde met de jobnaam `hopos.hop-image`): de system-API
  toetst velden en stroom, de haak toetst som en ELF en kopieert het image
  in de kern-heap, het slot gaat terug in de pool. Dan vertrekt Hop zelf,
  zoals een systemd-dienst die om zijn eigen herstart vraagt: hij schrijft
  het antwoord en zijn staat weg en keert terug uit `main`. De kern wacht
  daar hoogstens zijn termijn op (standaard 3 s,
  `HOPOS_HOP_RESTART reason=request image=new|same n=K`) en belt pas daarna
  de stop-bel met een korte termijn als vangnet
  (`HOPOS_HOP_STOPPED reason=request left=self|bell`, en geen
  `HOPOS_HOP_EXIT`: deze exit is gevraagd); dan de nieuwe Hop. Tot 22-10
  stopte de kern hem na een vaste halve seconde, en een Hop die nog bezig
  was, schreef zijn antwoord nooit. Het image van de Hop die draait blijft
  in de heap voor een volgende herstart met hetzelfde image; een vorig
  image wordt niet bewaard.
- **Een Hop die faalt is een node die faalt** (Derek, 23-10): een fault,
  een exit die niemand vroeg, of een nieuw image dat niet plaatst. De kern
  zet de diagnoseregel neer (`HOPOS_HOP_FAULT`, `HOPOS_HOP_EXIT`,
  `HOPOS_HOP_FAIL`, dan `HOPOS_HOP_DOWN`) en laat hem liggen zoals hij viel.
  Geen herstart met back-off, geen terugval op een vorig image: Hop's
  hartslag en de canary stoppen, de node-watchdog houdt na `STALE_NS` zijn
  pets in, de hardware reset, en de koude boot start de Hop van het
  bootmedium (§4.10). Falen gaat naar het oude; is het ijzer de oorzaak,
  dan helpt een verse start in dezelfde boot niet, en een koude boot
  ontdoet de node juist van zijn toestand. Na een stroomonderbreking is
  het net zo de Hop van het bootmedium.

Elke nieuwe Hop krijgt hetzelfde slot (en dus de bevoegdheid: het token
hoort bij slot 1), dezelfde env, poorten, volume en `Placement`
(`HOPOS_HOP_START`). De start zelf is het seintje: de kern plaatst hem pas
als de oude bevestigd weg is, en laat zijn system-verbindingen toe vanaf
zijn eerste instructie (de generatie van het slot staat vóór het
startschot, en de verbindingsteller hoort bij een levensduur, zodat de
plaatsen van de oude Hop niet meetellen). Hop wacht dus niet en probeert
niet opnieuw: een weigering of een mislukte call naar de kern bij zijn
start is een fout, en dan stopt hij hard; de kern laat hem liggen
(`HOPOS_HOP_DOWN`) en de watchdog reset de node. Een toets in kern houdt
die volgorde vast (`a_resident_is_admitted_from_its_first_instruction`). Wat de oude half deed, een open image-stroom, gaat
terug in de pool (`HOPOS_HOP_STREAMS_DROPPED`). Zijn agent-staat vindt hij
in de kern terug: Hop legt hem bij elke wijziging neer (`STATE_PUT`, één
blob tot 1 MiB, vervangend en atomair) en leest hem na de start
(`STATE_GET`); `HOPOS_HOP_STATE kept=B` zegt bij elke herstart hoeveel er
klaarligt. Het blob leeft in de heap van de system-API en sterft met de
boot, zoals de fdstore van systemd: een koude boot (ook die van de
watchdog na een falende Hop) begint dus leeg, en een
staat van een vorige boot kan nooit een bewoner van deze voor de zijne
houden. Wat een kern-flip ermee doet: [flip.md](flip.md).

### 4.4 De app-kant: applib

applib (`applib/`) is de runtime waar elke Rust-app tegen linkt (op
0x50010000, het canonieke adres dat ook Go gebruikt). `_start` zet vectoren,
de stage-1-identity map en de MMU; `main!` → `rt::run` maakt de `App`
(staart, outbox, control-page, env), de heap (dezelfde crate als de kern),
meldt READY, en draait de executor met de hartslag (`watch`, elke 50 ms)
en `main`, plus `smp::bring_up` als de app meer dan één core heeft; opent
de app zijn net, dan komt de RX-pomp erbij (`appnet.rs`). Ziet de
hartslag de kill-vlag, dan luidt hij de
stopbel van de app (`App::stop`, een `sync::Stop`; `app.stopped().await`
voor de hoofdlus) met de termijn van de kern min 500 ms als gratie
(`HOPOS_APP_STOP grace_ms=`). Keert `main` terug, dan volgt het
net-afscheid (`App::shutdown`, `HOPOS_APP_SHUTDOWN`) en de exit; is `main`
na de gratie nog niet terug, dan doet de hartslag dat afscheid zelf
(`HOPOS_APP_STOP_FORCED`). De slaper (`applib/src/sleep.rs`) wapent eerst
de RX-deurbel en yieldt dan (HVC #1) of wacht op WFE.

Wat een app verder krijgt: een leannet-stack per app (`appnet.rs`: IP en MAC
uit het slotnummer, de kern als gateway, DNS-stub, TCP/UDP/UDP6-handvatten),
de system-API-client (`sys.rs`), de store (`store.rs`), SMP met één executor
per core (`smp.rs`; een waker kickt een core die in de switcher slaapt),
`log!` naar de outbox (van een secundaire core via zijn eigen ring,
`corelog.rs`), een ChaCha20-DRBG (`rand.rs`),
het glas en de invoer (`fb.rs`), de codec-client (`codec.rs`) en `stacktask`
voor synchrone C-code. Alle getallen van het contract komen uit `abi` via
`applib/src/contract.rs`.

### 4.5 Het contract: abi

`abi/` is het enige dat kern en app delen, ABI-versie 1, byte voor byte
gelijk aan Go-ABI 10.

- **De staart**: de bovenste 2 MiB van elke partitie, met de control-page
  (0x0), de outbox-ring (0x1000), de stub, de RISC-V-map en vanaf 0x20000 de
  net-ringen (`abi/src/layout/`). `Tail` rekent elk adres uit.
- **De ring** (`abi/src/ring.rs`): SPSC over gedeeld geheugen, monotone
  indexen, records die nooit wrappen, een `Coherence`-belofte per kant, en
  een lezer die de schrijver wantrouwt (een onmogelijke kop is `Corrupt`).
  `write` meldt de overgang van leeg naar niet-leeg: het deurbelcontract.
- **De system-API** (`abi/src/systemapi.rs`, `hopabi.rs`): een frame
  "HOPS" van 12 bytes over TCP naar 10.100.0.1:10100, met daarin een
  verzoek of antwoord met een kop van 24 bytes. Bestands-, store-, codec-,
  device- en bevoegde ops (`PrivOp`, alleen Hop).
- **De plaatsing** (`place.rs`), het PA-plan (`layout/plan.rs`),
  `sha256`, `checksum` (FNV), `NatState` en `FlowState` (de NAT-staat voor
  de flip, sinds c6e0bf8 één definitie), en `glass` (het glas en het
  invoercontract: de `FB_*`-sleutels, poort 7879, de JSON-invoerregel).

### 4.6 De system-API, van app naar kern en terug

De app opent met zijn eigen stack een TCP-verbinding naar 10.100.0.1:10100.
De switch toetst bron-MAC en -IP en geeft het frame aan poort 0, de
node-stack van de kern (leannet zonder ipv6, `hopos/src/net.rs`). De
listener laat de verbinding toe als het bron-IP bij een levende generatie
hoort (hoogstens 2 verbindingen per slot, Hop 3). Een werker draait
`System::serve`: kop lezen, dispatchen naar log, `FsActor`, store, codec,
device of `PrivOp`, antwoord terug door dezelfde stack. Een bewaker sluit de
verbinding als de generatie verdwijnt of na 300 s stilte.

### 4.7 Het netwerk: switch, NAT, pomp

net/ is geen TCP/IP-stack maar een L2-switch met NAT. Er is in Rust één
TCP/IP-implementatie, leannet, twee keer geïnstantieerd: als node-stack in
de kern en per app in applib. DHCP draait alleen in de kern, DNS alleen in
applib.

- **In:** NIC → `Pump::rx_pass` → ingress-rij → `Switch::switch_pass` →
  `uplink_in`: multicast naar alle slots, IPv6 op een slot-MAC naar dat
  slot, `Nat::inbound` voor het node-IP (antwoord op een masquerade-flow, of
  DNAT naar een gepubliceerde poort), de rest naar poort 0 (DHCP,
  listeners).
- **Uit:** de app schrijft zijn TX-ring en kickt; de switch kiest relay
  (naar een ander slot), forward (broadcast, ARP voor de gateway beantwoordt
  hij zelf), of de gateway: naar poort 0 voor 10.100.0.1, SNAT voor een
  antwoord van een gepubliceerde poort, hairpin voor het eigen node-IP, of
  masquerade naar de uplink. Een gepubliceerde poort op 10.100.0.1 gaat
  ook de hairpin in, net als op het node-IP gaat de publicatie vóór de
  node-stack; het antwoord komt terug van 10.100.0.1. Zo vindt een app de
  publieke poorten van de node zonder het node-IP te kennen.
- **Poorten:** de poorten van een start, die van een jobspec en Hop's
  8080 en 9080 (in zijn `StartSpec`, sinds 110b945), via `Cage::publish`
  naar `Nat::publish` (tcp en udp), hoogstens 512.

### 4.8 hopfs

`kern/src/hopfs.rs`: de boom in RAM, de data in blokken van 4 KiB op de
schijf, twee metaplekken met SHA-256. Een commit schrijft de boom naar de
andere plek en dan de kop; vrijgaven wachten tot de commit erna, zodat de
oude boom nooit naar hergebruikte blokken wijst. De actor
(`kern/src/rpc.rs`) plant synchroon en doet de I/O als futures in een pool
van 16, met de regels: per slot één call tegelijk (lezingen mogen naast
elkaar), één schrijver per bestand, en destructieve ops alleen als niets
anders loopt. `OP_READ_MANY` (21) is een bundel van tot 16 lezingen uit één
bestand in één call: alles in één batch op de wachtrij van het device, één
antwoord met per lees de uitkomst ([apps.md](apps.md), "Veel kleine
lezingen").

Paden: een volume uit de jobspec (`/data` → `/volumes/demo`) wint op
langste prefix, anders `/.tasks/slot<N>`. Die root wist de actor lui, bij
de eerste bestandscall van een nieuwe levensduur (`prepare` in
`kern/src/rpc.rs`): wat een bewoner achterliet, staat er tot zijn
opvolger een bestandscall doet. Een levensduur die bij een warme flip
geadopteerd werd, houdt zijn root.
`OP_SYNC` is een bevestigde barrière (`docs/storage-sync.md`). De committer
legt elke 10 s vast, of zodra een slot stopt.

Onder hopfs: `blkdev::Queue` (blk-mq in het klein, één pacer kijkt op de
bel van de lijn naar het device en wekt de anderen) over nvme of
virtioblk.

### 4.9 De kern-flip

Het beleid staat in `hopos/src/flip.rs`, het mechanisme in
`kern/src/kernflip.rs` en `cpu/src/el2/chain.rs` (`docs/flip.md` voor de
procedure).

1. Hop stroomt een bundel in een rauw slot en stuurt `PrivOp::Flip` met de
   sha. De kern toetst de som en de switch-code, maakt de bundel plat achter
   Hop en relokeert (HOPRELO1).
2. Warm: hopfs bevriezen en committen, de NAT-flows vangen
   (`SnapshotNat`), USB stil, `Lifecycle::snapshot`, het handoff-blob op
   `FLIP_HANDOFF_PA`, en de sprong. Koud: bewoners stoppen, app-cores uit,
   springen zonder adoptie.
3. De nieuwe kern leest het blob (`kernflip::adopted`), houdt de poorten
   vast vóór de eerste switch-ronde, adopteert de bewoners, publiceert de
   poorten opnieuw, zet de NAT terug; de guard van de watchdog (120 s,
   voor elke boot) bewaakt de landing.

### 4.10 Rondom: watchdog, telemetrie, console, config

- **Watchdog** (`hopos/src/watchdog.rs`, beleid in `kern/src/watchdog.rs`):
  gewapend als eerste stap van `setup`, met één guard van 120 s voor elke
  boot: zonder levensteken binnen die termijn geen pets meer. Daarna elke
  2 s een verse TCP-verbinding naar Hop; beweegt de hartslag niet, dan
  stopt het aaien en reset de hardware-watchdog de node. De hardware zit per
  board; op QEMU virt is het de i6300esb op PCIe, in elke ring
  (`driver/i6300esb`, `board/qemuvirt/src/wdt.rs`). Hard falen loopt
  erover: `cpu::fatal!` geeft één regel `HOPOS_FATAL <reden>` en parkeert,
  de pets stoppen, de watchdog reset. Zo ook een falende Hop (§4.3):
  `HOPOS_HOP_DOWN`, `HOPOS_FATAL`, en de koude boot start de Hop van het
  bootmedium (`tools/qemu-test-hop-fail.sh`).
- **Telemetrie** (`hopos/src/telemetry.rs`): thermiek en klokbeleid per
  board, met `driver/dvfs` als governor.
- **Console**: één ring van 32 KiB op de plek van de zwarte doos
  (`kern/src/conport.rs`, `hopos/src/conport.rs`), die een flip en een
  reset overleeft, met drie lezers: de UART (een pomp, de schrijver wacht
  niet op de baudrate), `nc NODE 5555` (eerst de ring, dan live; hoogstens
  4 lezers, gewekt door de schrijver) en Hop met `NEXT_LOG` 0, regel voor
  regel. De tee schrijft verder alleen het glas. Na een reset staat de
  console van de dode kern vóór de nieuwe boot (`HOPOS_CONSOLE_CARRIED`).
- **Config**: een venster van 16 KiB (`#HOPCFG1`) in elke kern
  (`board/src/cfgwin.rs`), gevuld door `image/hopcfg.py` of `hop image`.
  Een gevuld venster wint van de oude bronnen (ESP-`hopos.cfg`, initrd,
  0xF000 op de M4, bootargs). `kern/src/nodecfg.rs` maakt er de env van Hop
  van.

De klok (`driver/dvfs`, `hopos/src/telemetry.rs`): zonder meer twee standen,
stil en vol, op het oordeel van 50 ms. Een knop met treden (Apple,
`board/apple/src/clock.rs`) krijgt de ladder: de basistrede is goed genoeg
voor requests (de eerste request draait toch op de klok van vóór de last),
hoger alleen bij aanhoudend werk, één trede per keer. Werk is bezige tijd
van de drukste core maal de klok van de trede, gemiddeld over 10 s omhoog
(boven 70%) en 60 s omlaag; dat verandert niet met de klok, dus de ladder
pendelt niet. Stil na 10 minuten zonder werk, bij het eerste werk meteen de
basis; vanaf 90 C hooguit de basis. De fan (Apple) volgt `hopos.fan.target`:
het minimum tot target - 10, 100% bij min(target + 15, 85). Gemeten op de M6
(30-11): in rust 3,1 W, 10 cores vol 9,4 W en 47 C; de M4 7,2 W en 57 C met
de fan op 26%.

### 4.11 Wat pollt en waarom

De kern wacht op een bel (R1, docs/besluiten.md): de NIC, de
kick van een app-core (het interne LAN: de TX-ringen en de outboxen), de
schijf, en de timer van een deadline. Elke NIC en elke schijf heeft een
lijn (O3); een board dat er geen bedraadt, start niet. Op de lijn
van de NIC zit ook de TX-completion (elke driver, sinds 01-11): een volle
TX-ring die leegloopt, wekt de pomp (`netif_wake_queue`). Daarnaast
wacht elke wacht hoogstens zijn termijn (de 5 s van een blok-opdracht,
`blkdev::TERM`), en dat is geen poll. Wat wél op een klok kijkt in plaats
van op een bel, staat hier, met de reden. De code verwijst bij elke poll
naar deze tabel. Verder pollt niets (O4, 01-11).

| Wat | Waar | Ritme | Waarom geen bel |
| --- | --- | --- | --- |
| De USB-invoer | `gui/usbin` (`POLL_INTERVAL_NS`), alleen met `gui` | 4 ms | Besluit O4: een optioneel vlak, en een poll houdt de flip eenvoudiger dan een extra lijn (xHCI) |
| De codec | `kern/src/codecabi.rs` (`POLL_PUMP`), alleen met `media` | 1 ms, alleen tijdens een wachtende `OP_CODEC_POLL` | Besluit O4: de engine heeft hier geen interrupt (`media/mve`); de VPU-lijn (intid 358 op de O6N) vraagt ijzer |
| De link, vóór de pomp start | `hopos/src/net.rs` (`LINK_POLL`), via `netdev::Device::link` | 50 ms, alleen tot de eerste link | De PHY heeft hier geen bel: geen board bedraadt een PHY-interrupt, en een link-wissel van de MAC zelf (de LinkChg van de Realtek) heeft niet elke NIC; één weg voor alle boards. Linux pollt zo'n PHY elke seconde (phylib `PHY_POLL`, `phy_state_machine`) en zet de MAC bij de wissel (`adjust_link`); hier zet de driver hem bij de eerste link, en daarna kijkt niemand meer. De probe wacht niet (01-11, elk board); begrensd door de guard van 120 s |
| De slaap van de kern op de LicheeRV | `cpu::riscv::idle::WFI_CAP_NS` (`board/licheerv`) | hoogstens 2 ms | IJzer: op de SG2002 wekt een `wfi` op `mtimecmp` niet betrouwbaar (01-08), en de C906L heeft geen bel naar de C906B. Na elke slaap kijkt de deur in de ringen en de outboxen |
| De slaap van de kern op WFE | `cpu::idle::Mode::Wfe`: de Pi's, de M4 als de timer-FIQ zijn core niet bereikt | de event-stream, ~1 ms | IJzer: WFI op de timer is op de Pi's niet gemeten, en op de M4 bereikt de timer-FIQ een door de kern opgebrachte core niet (29-08). Een slaap die niet wekt is een hang |
| De wekker van de app-cores op de M4 | `hopos/src/cage.rs` (`WAKE_EVERY`) | 1 ms | IJzer: een app-core die in de WFI van de switcher slaapt, wekt geen eigen timer-FIQ (02-09); de kern is de enige die hem wekt |
| De p-states op de M4 | `board/apple/src/lib.rs` (`PSTATE_WATCH_EVERY`) | 2 s | Een meting, alleen-lezen: de APSC heeft geen melding naar ons |

Geen poll maar een klok, omdat de klok het werk is: het aaien van de
watchdog (2 s), `HOPOS_TICK` (1 s), de telemetrie (1 s), de flow-expiry van
de NAT (30 s), de commit van hopfs (`COMMIT_EVERY`), de meetregel van de
schijf (10 s), de timers van TCP en de vernieuwing van de DHCP-lease.

Nog open: een poll die weg moet, naar een bel, of anders de tabel hierboven
in.

| Wat | Waar | Ritme | Wat ervoor nodig is |
| --- | --- | --- | --- |
| De stop wacht op een stille context | `kern/src/slots.rs` (`STOP_POLL`) | 10 ms | de exit-kick bestaat: de stop kan op de kick wachten |
| Hop bewaken, en wachten tot hij weg is | `hopos/src/slots.rs` (`HOP_WATCH`, `LEAVE_POLL`) | 1 s, 50 ms | een bel voor de exit van een bewoner |
| De UART-pomp zolang de UART achterloopt | `hopos/src/conport.rs` (`UART_STEP`) | 1 ms | |
| De input-listener op de stack | `hopos/src/net/input.rs` (`STACK_RETRY`) | 100 ms | starten na `NET_READY` |
| De slaap van een app-core in de yield | de switcher (`SCHED_SLEEP_CAP`, 10 ms op QEMU riscv) | 10 ms | de kern zet bij een stop de wek-latch van de keten |
| De beurt van een bewoner van de OS-core | `cpu::el2::TURN_CAP_NS` | 10 ms | het kwantum van de gedeelde OS-core |

## 5. De lagen één voor één

### 5.1 Het fundament

| Crate | Wat | Gebruikt door |
| --- | --- | --- |
| `dev` (0,9k) | MMIO-lezen en -schrijven, `Reg<T>`, kopieën, barrières, `push`/`pull` (cache), `poll_until`, `delay`, de memcpy-lussen. Op de host no-ops. | ± 50 crates |
| `bounded` (0,3k) | `BoundedVec<T, N>`, `Full<T>` en `Text<N>` (`fmt::Write` op een vaste buffer). Geen map, set of ringbuffer. | 35 bestanden |
| `sync` (1,5k) | `Signal`, `Stop`, `AtomicWaker`, `WakerSet`, `spsc::Channel`, `mpsc::Mailbox`, `Local`/`LocalCell`, `select`, `Futures` (futures zonder heap; tot 04-10 `Pool`), `Doors` (werkers met een acceptor), `Timer`, `yield_now`, `Oneshot` met `oneshot::call` (verzoek en antwoord). Geen mutex. | overal |
| `heap` (1,2k) | De allocator van kern en apps: vrije lijsten met grenslabels, klassen per 16 bytes tot 1 KiB, `HeapLock` (spinslot met core-id). | `board/src/heap.rs`, `applib/src/heap.rs` |
| `executor` (0,8k) | Eén per core: taken in een box, timerwiel, ready-bits, `Sleeper`-trait, uitstelbare timers, `ExecTimer`, `Remote` (de wek naar een core die een SEV niet haalt). | hopos, applib, net |
| `abi` (7k) | Zie §4.5. `forbid(unsafe)`. | kern, net, cpu, boards, applib, hopos, gui |
| `netdev` (0,1k) | Het NIC-contract: `transmit`, `receive`, `flush`, `mac`, `irq`, `stats`; `IrqAck` en `AckSlot` voor de ack van de lijn. | 7 NIC-drivers, net, applib |
| `blkdev` (1,3k) | Het blokcontract: `AsyncBlockDevice` (tickets; zonder tags één, ticket 0), `Disk`, `Pace`, `Queue` als enige voorkant, `BlockIo` voor hopfs. | nvme, virtioblk, hopos |

### 5.2 cpu en fw

`cpu/` (16k) is de architectuur, in twee sporen: boot (`boot`, `vectors`,
`console`) en kooi (`el2/`, `psci`, `smp`, `irq`, `gicv3`, `idle`, `trng`,
`drbg`, `memattr`). `el2/` bevat stage-2, de switcher, dispatch, de
bewonerslijst, de OS-core en de flip-sprong; `riscv/` is de machine-mode-helft
(csr, boot, trap, clint, plic, idle, pmp, sv39, switch, oscore). Op de host
bouwt elk arm64-module als stub, omdat hopos ze bij naam noemt.

`fw/` (5k, `forbid(unsafe)`) leest firmware op `&[u8]`: FDT, ACPI
(MADT, MCFG, SPCR, GTDT, IORT, PCCT, FADT), AML (alleen `_PRT`), de
Apple-ADT, xnuboot, GPT en `bootcfg`. Onvertrouwde input geeft `None`,
nooit een panic.

### 5.3 driver

| Groep | Crates |
| --- | --- |
| Interrupts | `gicv2` (Pi), `gicv3` met ITS (QEMU, Radxa, Altra, O6N), `aic` (M4); de PLIC staat in cpu |
| Console | `pl011`, `ns16550`, `fb` (tekst op een framebuffer) |
| PCIe | `pcie` (ECAM, BAR's, capabilities, MSI-X), `brcmpcie` (Broadcom-root-complex van de Pi's) |
| NIC | `nic/mdio` (gedeelde clause 22), `genet` (Pi 4), `gem` (Pi 5, RP1), `igb` (Altra, QEMU), `rtl8126` (O6N), `stmmac` (Radxa, LicheeRV), `tg3` (M4), `virtionet` |
| Opslag | `virtiopci` (transport mmio en pci), `virtioblk`, `nvme` (pci en Apple-ANS) |
| Firmware | `rtkit` (Apple-coprocessoren), `smc` (Apple), `scmi` (O6N, Radxa), `smpro` (Altra), `vcmail` (Pi) |
| RNG | `rkrng` (Radxa), `rng200` (Pi) |
| Watchdog | `dwwdt` (Radxa, LicheeRV), `i6300esb` (QEMU virt, in elke ring); de andere zitten in hun board |
| USB | `usb/xhci`, `usb/dwc3`, `usb/hid` |
| Geen driver | `dvfs` (klokbeleid), `codec` (het videocodec-contract) |

Een NIC is van de RX-pomp, een blokdriver van de hopfs-actor via
`blkdev::Queue`, xhci van de USB-taak, de firmwarekanalen van de
thermiek-taak.

### 5.4 board

`board/src/lib.rs` definieert `trait Board: Sync + Watchdog + Thermal +
ClockKnob` (sinds a0eaeb0): `Nic`, `Sleeper` en `Disk` als types,
console, privilege, firmware, heap, `discover`, klok, geheugen, cores en
hun klasse (`this_core`, `os_core`, `os_bell`, `kick_self`), de config
(`config`, `bootargs`, `boot_param`), het PA-plan,
`start_interrupts`/`dispatch_interrupts`, `probe_nic`, `probe_disk`,
constanten als `FLAVOR` en `HOP_MEM`, en met `gui` de framebuffer en
USB-hosts. Daarnaast `cfgwin`, `stage` en `heap`.

hopos kiest precies één board met een feature (`board-qemuvirt`, `-rpi4`,
`-rpi5`, `-rk3566`, `-uefi`, `-o6n`, `-altra`, `-qemuvirt-riscv`,
`-licheerv`, `-apple`), linkt het als `vboard` en kiest het linkscript in
`hopos/build.rs`.

| Board | Ijzer en boot | Eigen |
| --- | --- | --- |
| qemuvirt | QEMU virt, `-kernel`, DTB | virtio-mmio, ramfb |
| qemuvirt-riscv | QEMU virt riscv64, `-bios none` | proefbank van de LicheeRV, kooi-zelftest |
| uefi | PE-stub op EDK2 of vendor-UEFI, ACPI | GICv3+ITS, SBSA-watchdog, GOP, vaste kernvensters |
| o6n | Orion O6N (Cix P1), bovenop uefi | rtl8126, NVMe, SCMI-thermiek, `_CPC`-klok, tien xHCI's, VPU, VHE |
| altra | Ampere Altra, bovenop uefi | igb met MSI-X, NVMe, SMpro-thermiek |
| raspi | de gedeelde Pi-laag, `Raspi<S: Soc>` | VideoCore-mailbox, GIC-400, PM-watchdog, RNG200 |
| rpi4 / rpi5 | `Soc` voor BCM2711 / BCM2712 | GENET en VL805 / de RP1-keten met GEM |
| rk3566 | Radxa Zero 3E, U-Boot `booti` | DWMAC4, SCMI-klok, TSADC, DW-WDT, VOP2 |
| licheerv | SG2002, FSBL, M-mode zonder SBI | dwmac1000 met ePHY, C906L als app-hart, Hop ingebakken |
| apple | Mac mini M4, iBoot of m1n1, ADT | AIC, DART, tg3, ANS-NVMe via RTKit, eigen MMU |

### 5.5 kern en net

Zie §4.3 tot §4.9 voor de stromen. Overige modules in `kern/`: `store`
(object-store-ops in de rij, Hop doet de S3-kant), `deviceabi` (de optische
drive via `/devices/discN`), `codecabi` (codec-sessies, feature `media`),
`grants` (het framebuffer-venster in één kooi), `nodecfg`, `watchdog` en
`load` (alleen rekenwerk), `conport` (de bouwstenen van poort 5555).

In `net/` verder: `flows` (conntrack, 4096 flows, 512 per slot), `host`
(poort 0 en de node-stack achter een trait), `gw` (de 1:1-herschrijving
10.100.0.1 ↔ node-IP), `plan` (adresplan), `ring`, `wire`, `nodemac`.

### 5.6 hopos

De binary (11k): `main.rs` (kmain, setup, tick), en de lijm die de traits
van kern invult en de taken spawnt: `slots`, `kooi`, `cage`/`cage_riscv`,
`glue`, `config`, `net`, `storage`, `flip`, `codec`, `optical`, `gui`,
`usb`, `off`, `conport`, `watchdog`, `telemetry`, `seed`, `clock`, `mem`.
Features buiten het board: `gui`, `media` en `vhe`. Headless is zonder
flag; `gui` en `media` staan los en trekken elk de interne bouwsteen `usb`
mee; wat een build niet heeft, staat als stub in `off.rs`. Meten gaat op
één manier (docs/besluiten.md): tellers op de control-page,
`SLOT_STATUS`, Hop rekent.

### 5.7 gui, media en usb

- `usb`: de bouwsteen van beide: bezit de xHCI-hosts, volgt in- en
  uitpluggen en bedient bulk-opslag voor optical; met `usb/hid` (alleen
  gui) de rapporten van toetsenbord en muis.
- `gui/fbgrant`: wie het glas krijgt (`GUI=display` of `FB=1`), de
  `FB_*`-env, en de kernconsole van het scherm af en terug.
- `gui/usbin`: zet HID om naar JSON-regels voor de houder van het glas
  (poort 7879).
- `gui/rkscan`: VOP2 en DW-HDMI van de RK3566 (nog niet op ijzer).
- `media/mve`: de Linlon V8-VPU van de O6N als `driver_codec::Engine`.
- `media/optical`: BOT en MMC READ(10) over `usb`.

### 5.8 Apps

| App | Wat |
| --- | --- |
| `appspike` | De ABI-toets met rollen (SMP, SHARE, FLIPCONN, STORE, VOLUME, FAULT); markers voor de QEMU-tests |
| `welcome` | De nodepagina en `/health`; het referentievoorbeeld |
| `bench` | De serverkant van `tools/netmeter`, plus lastrollen (BURN, MCAST, …) |
| `vitals` | De board-dokter: HTTP-pagina met cpu-, mem-, net- en disktests |
| `syncprobe` | De duurzaamheidsprobe voor `OP_SYNC` |
| `display` | Houdt de fb-grant, tekent klok, cursor en invoer |
| `decode` | Een stream door de VPU (feature `media`) |
| `cloudflared-lean` | De Cloudflare-tunnel in Rust (TLS 1.3, HTTP/2, Cap'n Proto); sinds 19-10 in de Hop-repo (`apps/cloudflared-lean`), met Hop's release |

Go-apps (`go/`, `docs/go-apps.md`): gebouwd met de gepatchte
tamago-toolchain tegen de Go-SDK `metal/v2` (buiten deze repo), met een
eigen netstack. De kern plaatst ze via dezelfde weg (ABI-stempel 10).

### 5.9 Bouwen, testen, release

- **Images**: per board een script in `image/` (build, objcopy, het
  config-venster vullen, Hop als staging, firmware, `tools/mkcard`). Hop
  komt uit de hop-repo via `tools/hop-build.sh`, gepatcht tegen applib, abi
  en sync van deze werkboom. `image/flip-bundle.sh` maakt de flipbundels.
- **Gate** (`tools/gate.sh`): host-tests, clippy, fmt, target-builds van
  alle boards en smaken. Geen QEMU.
- **QEMU-tests**: 21 shellscripts plus `qemu-test-sync.py` op de gedeelde
  laag `tools/lib.sh` (± 520 regels, sinds d4d8700). Elk wacht op markers
  in de console. `tools/qemu-all.sh` draait ze als 33 ringen na elkaar,
  met één eindregel. `tools/soak.sh` (ijzer) en `tools/qemu-soak-hop.sh`
  (QEMU) voor uren.
- **Release** (`tools/release.sh`): elk board headless en headfull, de
  bundels, de apps, `SHA256SUMS`; publiceert zelf niets.
- **Host-tools**: `mkcard` (MBR + FAT16 + raw blobs), `netmeter`, `loc`.

## 6. Waar de documentatie staat

| Doc | Over |
| --- | --- |
| `README.md` | Pitch, mapindeling, de belangrijkste commando's |
| `docs/README.md` | Wat bewezen is op QEMU, de vlakken, images per board |
| `docs/boards*.md` | Per board de checklist; `boards.md` is UEFI én de config voor alle boards |
| `docs/flip.md`, `gui.md`, `media.md`, `apps.md`, `go-apps.md` | De vlakken |
| `docs/heap.md`, `stacktask.md`, `storage-sync.md`, `ipv6.md` | Losse ontwerpen |
| `docs/measurements.md` | Metingen per board naast v2 |
| `docs/sequence-hopos.md`, `besluiten.md` | De volgorde in de tijd met per stap de afweging; de besluiten en wat open is |
| `ALLES.md` | De lijst van wat er nog moet |
| `jobs/README.md` | Jobspecs en het releaseschema |

## 7. Wat nergens in deze repo staat

Hop zelf (`agentd-hopos` in de hop-repo), de `hop`-CLI met `hop image`,
leannet, leanhttp en de andere lean-crates, en de Go-SDK `metal/v2`.

## 8. Open bij het schrijven

Wat dubbel of scheef is en nog zo in de code staat (nagelopen 30-11); wat
opgelost is, staat in git. Gedrag en besluiten:
[besluiten.md](besluiten.md); de polls: §4.11.

### 8.1 Dubbel of scheef

- **arm64 en riscv naast elkaar.** `ArmSleeper::resident` en
  `RvSleeper::resident` zijn bijna kopieën, het `sleep`-skelet ook, en het
  fault-rapport van de OS-core (`settle`), met kleine verschillen (de kick
  in `settle` alleen op arm). De kooi bouwen: op arm in `cpu::el2::stage2`,
  op riscv in `hopos/src/cage_riscv.rs` en nog een keer in de zelftest van
  `board/qemuvirt-riscv/src/cage.rs`. `cpu::el2` draagt arch-neutrale
  delen die riscv gebruikt (roster, de rotatieregel, `OS_STATS`, `chain`).
- **arm64 assembly.** Het EL2-regime voor bewoners staat in de switcher én
  in `oscore::arch::prepare`. "MMU en caches uit" staat op vijf plekken;
  drie boot-stubs (cpu, uefi, apple) hebben elk eigen MAIR/TCR/SCTLR, en
  dezelfde letterlijke waarden (HCR, SCTLR, CPTR) staan in
  `cpu/src/boot.rs`, `board/raspi/src/arch.rs`, `board/uefi/src/entry.rs`
  en `board/uefi/src/el2.rs`. Deels moet het blob blijven. De MMU-aanzet
  van applib staat twee keer (`applib/src/rt.rs`, `applib/src/smp.rs`).
- **Vier FP-beleiden en drie TLB-beleiden** over arm en riscv, OS-core en
  app-core.
- **Wachtpagina's:** geen onder de boot-stack op UEFI en riscv, geen op de
  verhuisde kern-stack (`cpu::smp::NODE_STACK`), geen tussen de stack en de
  heap van een app.
- **`Core`** twee keer, met twee betekenissen: fysiek in `abi::layout`,
  logisch in `kern`.
- **Klok en slaap:** `blkdev::Pace` en `dvfs::Host` naast `sync::Timer` en
  `executor::ExecTimer`; de klokparameter heet per driver `clock` of `now`.
- **De watchdog-drivers** staan nog in `board/` (`board/*/src/watchdog.rs`,
  `wdt.rs`); alleen de DW-WDT is een driver (`driver/dwwdt`).
- **Link en PHY** per driver; `mdio::wait_link` is alleen een voorstel
  (quirks per chip).
- **Tellen in plaats van een klok:** de MDIO van gem (`MDIO_POLLS`) en de
  redistributor-wek van gicv3 (`WAKER_POLLS`).
- **store:** `done[i]` is nog een `Signal` per plek (`kern/src/store.rs`),
  geen `Oneshot`.
- **Het koude linkadres** staat per board in `image/flip-bundle.sh`
  (`COLD=`), niet uit een linkersymbool.
- **Taken in een box** tegen de handboekregel "statische taken"
  (`rustdoc/README.md`, buiten deze repo): bewust, maar de regel zelf staat
  nog.

### 8.2 Keuzes

- **`abi` draagt ook kern-interne dingen** (`sha256`, `checksum`,
  `FlowState`) zonder app-gebruiker: bewust, zo in de moduledoc.
- **Twee DRBG's** (Hash-DRBG in de kern, ChaCha20 in applib) en twee
  jitter-oogsters: bewust gescheiden, wel twee keer review.
- **syncprobe** kan een rol in appspike worden; replica gebruikt hem, dus
  dat kost afstemming.
- **cloudflared-lean** (Rust, in de Hop-repo) naast `go/cloudflared` (de
  upstream-CLI, de Go-SDK, en ABI 1 die vast moet blijven).
