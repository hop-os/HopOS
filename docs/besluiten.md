# Besluiten

Wat nu geldt, kort en met de datum, en wat nog open is. Wat af is, staat in
de code en in git. De reeks zelf: [sequence-hopos.md](sequence-hopos.md).

Tot 30-11 stonden de besluiten in `docs/sequence-hopos.md` §11-§15, en het
code-commentaar verwijst nog naar die plek. De oude nummers staan bij de
koppen; de labels (R1, O3, F4, K2, N4, ...) zijn dezelfde.

> "RUST (en GO) draaien gewoon in het HOK wat we ze geven, het enige wat wij
> moeten maken is het HOK en we faciliteren NETWERK, punt." (Derek, 01-11)

## De regels (24-10, vast sinds 01-11; was §13.1)

- **R1 Bellen.** Een bel alleen voor wat van buiten de kern komt: de NIC, de
  kick van een app-core, de schijf, de timer van een deadline.
- **R2 Wachten.** Elke wacht is één bel of één antwoord, plus één termijn.
  Geen vangrail naast een bel. Heeft het ijzer geen bel, dan een begrensde
  lees, met de reden erbij.
- **R3 Falen.** Een gemiste termijn, een gebroken invariant of falend ijzer
  is `HOPOS_FATAL`: de core parkeert, de watchdog reset. Geen retry: de
  koude boot is de retry. Een fout van een app blijft van die app, behalve
  Hop: een falende Hop is een falende node (23-10).
- **R4 LEAN.** Code zonder gebruiker of reden gaat weg, een tweede weg naar
  hetzelfde ook. Een vangrail, retry of terugval blijft alleen met een
  reden in de code.

## Boot, watchdog en hard falen (01-11; was §13.2-§13.6, §14.1, §14.7)

- **O1** Eén guard van 120 s voor elke boot, koud of na een flip
  (`kern::watchdog::GUARD_SECS`). De watchdog wapent direct na `discover`.
- **O2** De watchdog is verplicht, overal, ook op QEMU (de i6300esb in elke
  ring). Er is geen knop om hem uit te zetten; alleen de debugflip-modus
  (cargo-feature `debugflip`, bring-up van een nieuw board, 30-11) laat
  hem ongewapend.
- **O3** Altijd een interrupt: elke NIC en elke schijf heeft een lijn. Een
  board zonder lijn start niet.
- **O4** USB (4 ms) en de codec (1 ms) pollen. Wat pollt, staat met de
  reden in [description.md](description.md) §4.11; verder pollt niets.
- **O5** De store-ops van een Hop die vertrekt, falen; de app beslist.
- **O7** De kern plaatst alleen Hop. De toetsen lopen via Hop.
- **O9** De ene retry van applib blijft: hij maakt de warme flip mogelijk.
- **O10** De outbox blijft, met één lezer die de kick wekt.
- Hop valt: `HOPOS_HOP_DOWN` en `fatal`. De supervisor doet alleen nog
  `HOP_RESTART` (§13.4).
- Een stop die niet stil wordt, en een dispatch met een onbekende uitkomst,
  zijn `fatal`. Er is geen quarantaine (§13.5).
- hopfs hard: een fout in de mount, de I/O of de commit is `fatal`; alleen
  "geen enkele geldige plek" is een lege boom. Geen schijf is geen fout:
  dan weigert elke bestandscall luid (§13.6).
- Een NIC die faalt, probeert niemand opnieuw: de guard reset de node.

## De flip (01-11, 07-11; was §13.7, §14.4, §15.1)

- Alleen warm, één flip. De `cold`-vlag is weg uit de API (F4, 07-11).
- **O6** Eén ingang: x0 = de feitenpagina op elk arm64-board, bij stroom
  aan en na een flip.
- Een flip is een gewone boot plus een handoff: de hokken, de volumes, de
  lease en de klok gaan mee; de conntrack en de open verbindingen niet.
- Elke weigering valt vóór de 202. Daarna is elke fout `HOPOS_FATAL`
  (§13.7).
- **Een slot dat niet draait, houdt de flip niet tegen** (Derek, 22-12). Een
  image dat nog laadt blijft achter, een app die al dood is gaat dood mee, en
  Hop ruimt op en probeert opnieuw ([flip.md](flip.md)).
- riscv64 flipt niet (F2, 07-11).
- Geen vluchtrecorder: wat kern B als laatste zei, staat in de console-ring
  die een reset overleeft (F1, 07-11).

## Builds en config (01-11, 07-11; was §14.3)

- Headless is zonder flag. `gui` en `media` staan los en trekken elkaar
  niet mee; `usb` is een interne bouwsteen. Een headless build heeft geen
  regel scherm, media of USB.
- Eén config per smaak (`image/cfg/headless.cfg`, `headfull.cfg`; media
  is headfull), met een laag per board. Waar Hop woont, is de standaard van
  het board (07-11).
- **O8** Stateless is de standaard (`hopos.storage`).
- **Go gaat eruit** (Derek, 22-12: "Go mag weg, zelfs, we doen Rust").
  `go/` (de cloudflared-port en de tamago-patches), zijn doc, zijn jobspec en
  zijn stap in de release zijn weg; de tunnel is cloudflared-lean, in de
  Hop-repo.

## Het hok (07-11; was §15.2)

- Geen maximum aantal slots: de grens is het geheugen (v3.2.0).
- De OS-core-rotatie blijft, op arm en op riscv: op de LicheeRV draaien de
  apps zo op de grote core (K1 vervallen).
- **K2** Het herstel van de registers staat één keer in de arm-assembly
  (`cpu/src/el2/regs.rs`).
- Reclaim blijft: na 2 s de vasthouder van een gedeelde core offeren. Dat
  is beleid voor apps, geen fout van de kern.

## Het netwerk (07-11; was §15.3)

- **N4** DHCP: één client zonder termijn, in vaste rondes van 3 s; de
  guard is het einde.
- **N5** Na een verlopen lease houdt de keeper het adres en rebindt hij
  (`HOPOS_DHCP_RETRY`). Een NAK of een ander adres is een reset.
- Het plafond van een node zit bewust bij de OS-core
  ([apps.md](apps.md)).
- **Een node zonder netwerk reset, en dat is de bedoeling** (Derek, 22-12;
  was S13 onder "Open"). De self-dial van de watchdog blijft binnen de node,
  maar hij loopt via het MAC-adres van de LAN-gateway, en dat vraagt de stack
  steeds opnieuw op over de NIC (de antwoorden van de kern aan apps lopen
  ook zo). Komt er geen antwoord meer, dan slaagt de
  self-dial na ongeveer twee minuten niet meer en reset de node.
  - **Het is de enige bewaking van een vastgelopen NIC.** De self-dial zelf
    ziet de NIC niet. Van binnen is een vaste NIC niet te onderscheiden van
    een dode router: in beide gevallen antwoordt niemand. Een reset herstelt
    de NIC, en bij een dode router was de node toch al onbereikbaar van
    buiten.
  - **Een node die niemand bereikt, draait geen apps door.** De reset sluit
    ze. Zonder DHCP komt Hop niet op en starten er geen apps; de guard (O1)
    reset elke 120 s, tot er een lease is. Een image over https wacht ook op
    de tijd (SNTP). Is het net terug, dan start alles vanzelf.
  - **Een andere node kan het overnemen.** Wat een lease in S3 heeft
    (EasyFlor), kan die zonder net niet verlengen; hij loopt af, en dan pas
    schrijft een ander. Twee schrijvers tegelijk kan dus niet.
  - **Geen vaste route voor 10.100.0.0/16**, en geen aparte controle van de
    NIC erbij. Die route haalt deze bewaking weg, en dan is er weer een
    nieuwe nodig.
  - Deelt de router geen DHCP uit maar een andere server wel, dan komen Hop
    en de apps na elke reset kort op, tot de guard (uit de code gelezen, niet
    getest).

## Opslag (01-11, 07-11; was §13.6, §15.4)

- Opslag blijft: SQLite moet erop kunnen, op NVMe.
- De boom wordt elke 10 s vastgelegd, naast `OP_SYNC` (zoals de writeback
  van Linux). De store-ops zijn een kopie, geen sync.
- De rij van hopfs is één FIFO over alle slots; een commit tijdens een
  commit valt weg.

## Console en meten (01-11, 07-11; was §14.5, §14.6, §15.5, §15.6)

- De console over TCP blijft: één ring die een reset overleeft, met drie
  lezers (de UART, tcp/5555, `NEXT_LOG` 0 van Hop).
- Meten op één manier: de app zet zijn tellers op de control-page
  (`CTRL_IDLE`, `CTRL_WAKES`), de kern geeft ze in `SLOT_STATUS`, Hop
  rekent. `HOPOS_TICK` is de ene diagnoseregel van de kern (`hopos.tick=1`).
- Regels tellen: `cargo run -p loc` per gelinkte smaak, en `tools/loc.py`
  voor de bronboom (M2: beide blijven).

## Lean en Hop (01-11; was §14.1)

Wat in de andere repos geldt, en de kern raakt:

- **L1** Het TLS 1.2-werk is een aparte toevoeging, los aan of uit te zetten.
- **L4** Een afwijking van de RFC alleen met een reden in KAM.
- **H1** De lease gaat mee in de handoff; de listener staat er vóór Hop
  een beurt krijgt.
- **H2-H7** Hard in Hop: een configfout is `fail(config)`, een staat die
  niet te lezen is ook, een leider zonder staat leidt niet, de klok van de
  kern geldt, geen compat-code, foute init-jobs zijn hard.
- **H9** De exitcodes per soort staan in `abi` (`abi/src/hopabi.rs`,
  `EXIT_*`).

## Open

Dubbelingen en scheefheid in de code: [description.md](description.md) §8.
Polls die nog weg moeten: description.md §4.11. Verder:

- **Poort 5555 luistert ook op 10.100.0.1, zonder bronfilter**
  (`hopos/src/net.rs` `console_listener`). Met de console aan leest een app
  de logregels van zijn buren (F9, 24-10).
- **Slot 0 `idle_ns` telt de beurten van Hop als idle van de kern:**
  `slept_ns` meet de wandtijd om `sleep`, en daarin draait Hop
  (`hopos/src/main.rs`, `executor/src/lib.rs`; F16).
- **Een geforceerde stop meldt exitcode 0**, net als een nette
  (`applib/src/rt.rs`, `HOPOS_APP_STOP_FORCED`; S15).
- **Twee wegen naar een sleutel:** `Board::boot_param` naast
  `NodeCfg::one` (S4).
- **Een slotgrens die over is:** de system-API heeft een vaste pool van 13
  werkers (`SYSTEM_WORKERS`, uit `APP_SLOTS` = 9 in `hopos/src/net.rs`),
  terwijl er geen maximum aantal slots meer is.
- `Doors::staffed` (`sync/src/doors.rs`) dekt een half gespawnde werkerpool
  af. Onder R3 is een spawn die faalt `fatal`, en dan kan hij weg.
- **De kern draait nog Go-images:** de Go-stempel (`abi::place`
  `GO_ABI_VERSION`), de deurbel als interrupt (`CTRL_DOOR_IRQ`, HVC 5) en het
  log-frame van de system-API (`Kind::Log`). De repo hop-os-surf bouwt er
  zijn apps nog mee. Stopt die, dan kunnen ze weg; de deurbel zit in de
  switch-code en vraagt dus een koude boot.
- **Dode resten in de switch-code** (`cpu/src/el2/switch.rs`, leesrondes
  van 24-10 en 22-12): `CTX_SLEEPS` en `CTX_WAKES` (de arm-switcher schrijft,
  niemand leest), en de tak voor een node-core (`_s2none`), die alleen een
  toets nog raakt. Ze wachten op een release die toch koud gestart wordt:
  elke wijziging in deze code verandert zijn som, en dan weigert een
  draaiende kern de warme flip (`HOPOS_FLIP_REFUSED switch code mismatch`).
