# HopOS v3: de volgorde en de afwegingen

Wat HopOS doet, in de volgorde waarin het gebeurt, met per stap waarom het
zo is en of de volgorde verplicht is. Het doel is het ontwerp na te lopen:
is elke keuze logisch, en waar kan het simpeler. Dit is deel 1 van drie:
eerst HopOS (deze repo), dan LEAN, dan HOP.

Stand 30-11. Uit de code gelezen, niet uit de andere docs. Regelnummers
verschuiven, dus de verwijzingen noemen pad en functie. De besluiten en wat
nog open is: [besluiten.md](besluiten.md) (tot 30-11 §11-§15 hier).

**Buiten beschouwing:** de drivers (`driver/*`) en de boards voor zover ze
ijzer bedienen. Ze komen alleen voor waar het contract met de kern loopt. De
TCP/IP-stack (leannet) en Hop zelf komen in deel 2 en 3; hier alleen hoe de
kern ze gebruikt.

**Hoe te lezen.** Elke sequence is een genummerde lijst in de echte
volgorde. Bij een stap staat:

- **Waarom**: de reden uit de code of de commit (met datum of hash). Staat
  er geen, dan zegt de stap dat: *geen reden gedocumenteerd*.
- **Verplicht**: de volgorde moet zo, met wat er misgaat als je hem omdraait.
- **Te wegen**: wat bij het lezen opviel en nog zo in de code staat.

## Inhoud

1. Het hele verloop op één pagina
2. Stroom aan tot `kmain`
3. `kmain` tot de executor draait
4. Eén ronde van de executor, en de OS-core als gastheer
5. Hop: plaatsen, bewaken, herstarten, vallen
6. Een app van `START_SLOT` tot zijn eerste instructie
7. Een app draait: net, system-API, opslag, slaap
8. De stop
9. hopfs: mount, call, commit, sync
10. De kern-flip

---

## 1. Het hele verloop op één pagina

```
firmware ─► boot-stub (cpu::boot | uefi entry | apple head | riscv boot)
            stack, BSS, [vectoren, EL2-regime, MMU]
         ─► kmain: console, bunny, EL2-toets, heap, feitenpagina, discover,
                   watchdog gewapend
         ─► move_to_os_core  (start de OS-core, boot-core wacht in el2::hold)
         ─► setup  (in een eigen frame dat weg is vóór de executor draait)
              flip::land ─ klok ─ conport ─ wandklok ─ zaad ─ Privilege
              interrupts ─ opslag (probe, mount, actor, committer) ─ codec ─ System
              tick ─ watchdog-taak ─ telemetrie
              node-config ─ NIC (pomp, switch, host-taak: link → DHCP → stack → listeners)
              USB ─ flip-taak ─ slots (kooi, lifecycle, servicers, supervisor Hop)
              OsCore + zelftest ─ sleeper.host
         ─► exec.run(doorbell(sleeper))
              idle = beurten voor Hop (en groep `system`) op de OS-core
```

Daarna gebeurt alles als taak op de executor van de OS-core. Er is één
executor in de kern en één per core van elke app. De app-cores draaien geen
kern-code. Ze draaien alleen de switcher, die in de plan-regio staat.

De vier dingen die overal terugkomen, en die in de stappen hieronder steeds
de reden zijn:

1. **Eén eigenaar per staat.** Die eigenaar is een taak. Wie iets wil,
   stuurt een bericht (rustdoc §1).
2. **Alles faalbaar vóór het startschot, niets erna.** Een start die faalt
   vóór de dispatch draait terug. Een dispatch met onbekende uitkomst is
   `fatal`.
3. **Luid falen, en de watchdog reset.** De kern reconcilieert geen staat
   (`kern/src/slots.rs`, moduledoc). Een falende Hop is een falende node
   (23-10).
4. **Een gebeurtenis, geen klok.** Taken slapen op een bel of een deadline.
   Wat toch pollt, staat met de reden in `docs/description.md` §4.11.

---

## 2. Stroom aan tot `kmain`

Er zijn vier ingangen. Alle vier eindigen in `kmain(x0, el)` in
`hopos/src/main.rs`. Een flip komt door dezelfde ingang binnen als stroom
aan, met x0 = de feitenpagina op de boot-scratch (O6, 01-11,
`docs/flip.md`): de handoff, of nul, en wat de firmware bij stroom aan gaf.
`kmain` leest de pagina vóór `discover` (`flip::facts`), en bouwt hem bij
stroom aan opnieuw, met handoff nul. Een koude boot is een boot zonder
handoff.

### 2.1 `cpu/src/boot.rs` `_start` (qemuvirt, rk3566; de Pi via `_pi_start`)

1. **De poort** (`admits`). Een core met affiniteit ≠ 0 parkeert voorgoed
   in een wfe-lus, zonder stack. Behalve als x0 = de feitenpagina
   (`__hopos_facts`, een absoluut symbool van de binary): een
   register-vergelijking, geen lees.
   - **Waarom:** een firmware die alle cores loslaat, geeft zo toch één kern.
     Een flip komt van de OS-core, en die is niet per se core 0 (29-09).
     Geen firmware geeft dat adres in x0 (de DTB, of 0).
2. x20 = x0, x21 = CurrentEL, sp = `__stack_top`, BSS op nul.
3. Is het EL niet 2, dan meteen naar `kmain`. Die meldt het luid en
   parkeert.
4. VBAR_EL2, HCR_EL2 (RW|IMO|FMO|AMO), MAIR, TCR (39 bit, 4 KB).
   - **Waarom IMO:** zonder IMO wordt een IRQ op EL2 nooit genomen.
   - De plek van VBAR (vóór de MMU; UEFI en Apple doen het erna): *geen
     reden gedocumenteerd*.
5. **De wachtpagina onder de stack**, met de MMU nog uit.
   - **Waarom:** een stackoverloop schreef stil in `.bss` (5682072, 30-09).
   - **Verplicht:** vóór SCTLR.M=1, want dan is break-before-make niet nodig.
6. TTBR0, `tlbi`, SCTLR (M|C|I|SA), `kmain`.

De Pi heeft een eigen stap ervóór, `board/raspi/src/arch.rs` `_pi_start`:

- x0 bewaren in x20 (de DTB, of na een sprong de feitenpagina), en
  ongeschonden door naar `_start`.
- Een 'P' op de UART.
- De Linux-`init_el2`-set: MDCR, CPTR, HSTR, VTTBR=0, CNTHCTL, CNTVOFF.
- `dc ivac` boven 0x80000.
  - **Waarom:** schone firmware-regels zouden de walker na MMU-aan voeden.
  - **Verplicht:** vóór de MMU.

### 2.2 UEFI (generiek, O6N, Altra): `board/uefi/src/entry.rs`

1. **x0 = de feitenpagina is een flip** (geen ImageHandle: de pagina ligt
   in het kernvenster dat de stub pas daarna alloceert). Dat wordt getoetst
   vóór de eerste store, omdat de stack van de oude kern op onze code kan
   liggen.
2. **Koude weg:**
   1. Zelf-relocatie, dan de BSS.
   2. `hopos_efi_main`, met de boot services nog levend: console, de
      firmware-watchdog uit, `prepare`.
   3. `prepare` doet, in deze volgorde: GOP, ACPI, de feiten, het
      kernvenster `allocate_at`, `hopos.cfg`, de staging en de memory map.
   4. `build_map` maakt een 48-bit identity map.
   5. `go`: de console naar stil, `ExitBootServices`, de feitenpagina
      publiceren (magic als laatste), de tabellen naar DRAM.
   - **Waarom de console stil:** een print kan alloceren en dan wordt de
     MapKey ongeldig.
   - **Waarom eigen relocatie:** EDK2 image-protection en een lege
     relocatie-directory.
3. **`uefi_enter_kernel`:**
   1. DAIF dicht, MMU uit.
   2. **HCR vóór TCR/SCTLR.** **Verplicht onder VHE:** E2H bepaalt de
      lay-out van die twee.
   3. MDCR, HSTR, CPTR, CNTHCTL, CNTVOFF.
   4. Afhankelijk van de feature-registers: FGT, HCRX, MPAM, ICC_SRE en
      ICH_HCR.
   5. MAIR, TCR, TTBR0, SCTLR, VBAR, sp.
   6. `kmain(0, el)`: er is geen DTB.
4. **Flip-weg:** relocatie en BSS, de magic van de UEFI-feiten
   (`FLIP_FACTS_PA`), en het regime van de koude boot terugzetten. Dan
   dezelfde enter. Na MMU-aan zet `hopos_efi_flip_facts` de statics terug,
   en `kmain` krijgt de feitenpagina in x0.

UEFI heeft geen wachtpagina onder de stack. Dat is gedocumenteerd in
`board/uefi/src/boot.rs`.

### 2.3 Apple (Mac mini M4): `board/apple/src/head.rs`

1. **`stub_reset`:** elke core uit reset wacht in WFE op een brievenbus met
   zijn affiniteit, en bevestigt met -1.
   - **Waarom -1:** E-core 0 heeft affiniteit 0.
   - **Waarom geen exclusives:** met de MMU uit zijn die onvoorspelbaar.
2. **`stub_entry`:** iBoot springt op een willekeurig adres. De stub kopieert
   zichzelf naar het linkadres, met `dc civac` op bron en doel.
3. **`_start_apple`:**
   1. BSS en stack vegen (de firmware schreef met caches aan), BSS op nul.
   2. HCR met E2H (dat is daar RES1), CNTHCTL.
   3. `apple_early` met de MMU uit: na een sprong de boot_args uit de
      feitenpagina, de dockchannel en de map met wachtpagina.
   4. MAIR, TCR, TTBR0, SCTLR, VBAR, `kmain` met de x0 van de ingang.

### 2.4 riscv64 machine mode: `cpu/src/riscv/boot.rs`

1. Elk hart: `mie`=0, `mtvec`, het T-Head-regime (caches aan).
   - **Waarom het T-Head-regime:** de C906L komt kaal uit reset, ~77×
     trager (18-08).
2. Hart 0: sp, BSS, `kmain(a1, 3)`. Er is geen MMU en geen wachtpagina.
3. De andere harts gaan in een postvak in `.data`.
   - **Waarom `.data`:** hart 0 wist de BSS terwijl de andere harts kijken.
4. riscv64 flipt niet (`flip::FLIPS`) en heeft geen feitenpagina: `kmain`
   leest er niets, dus een oud blob wordt er nooit gelezen (F17 is weg,
   01-11).

### 2.5 Te wegen

- **Vijf EL2-ingangen, vijf verschillende saneringen.** `cpu::boot` zet
  alleen het regime en vertrouwt de firmware voor CPTR, MDCR, VTTBR en
  CNTHCTL. De Pi doet de Linux-set, UEFI nog meer. De verhuisde kern
  (`hopos_smp_entry`) zet niets naast het regime. Dezelfde letterlijke
  waarden (HCR, SCTLR 0x30c50830, CPTR 0x33ff) staan op vier tot vijf
  plekken (`docs/description.md` §8).

---

## 3. `kmain` tot de executor draait

Alles in `hopos/src/main.rs`, synchroon, vóór de eerste ronde van de
executor.

### 3.1 `kmain`

1. **Console-sink, conport-ring, de bunny, de runtime-regel.**
2. **`board.privilege(el)`**, en anders parkeren.
   - **Waarom vóór alles:** de kooi is een invariant, geen optie. Zonder
     EL2 (riscv: M-mode) start de kern niet.
3. De firmware-regel, **`init_heap`**, **`discover(flip::facts(x0))`**: de
   feitenpagina eerst, dan het board.
   - **Verplicht vóór de verhuizing:** `start_one` alloceert stack en
     handoff op de heap, en `discover` levert de cores en hun mpidr.
4. **`watchdog::arm`.** De hardware staat er na `discover`; vanaf hier
   eindigt elke `fatal` in een reset, ook die van de verhuizing (O1).
5. **`move_to_os_core`.** Wijst `hopos.system.core` een andere core aan:
   1. `cpu::smp::start_one` start die core met het levende regime (MAIR,
      TCR, TTBR0, HCR, VBAR, SCTLR) en een stack van 256 KiB uit de heap.
   2. De boot-core gaat in `cpu::el2::hold` en wacht tot de kooi-regio er is.
   3. Daarna wordt hij een geparkeerde app-core (`release_held` in
      `cage::new`).
   - **Waarom (PORT.md beslissing 2, 30-09):** het OS plus Hop op één
     gekozen core. De verhuizing gebeurt vóór er één lijn, timer of bewoner
     aan de boot-core hangt.
   - **Waarom het regime van de bron en niet afgeleid:** de hoge periferie
     van de Altra (17-07).
   - Een verhuizing die niet lukt, of een OS-core die de config vraagt
     maar er niet kan zijn, is `fatal`.
   - De verhuisde stack heeft geen wachtpagina. Stopt `slots::start`
     vroeg (`HOPOS_SLOT_PLAN`, `HOPOS_CAGE_FAIL`), dan wordt de wachtende
     boot-core nooit vrijgegeven.
6. **`boot` → `setup`, dan `exec.run(doorbell(sleeper))`.**
   - **Waarom twee functies:** de les van 30-09. Het frame van `setup` was
     125 tot 200 KB en bleef onder `exec.run` staan. Op de Altra liep het
     zonder wachtpagina over `.bss` heen. Nu bouwt `setup` alles in een
     eigen frame (`#[inline(never)]`), en elke `start` die een future bouwt
     ook.

### 3.2 `setup`, stap voor stap

| # | Stap | Waarom hier | Verplicht? |
| --- | --- | --- | --- |
| 1 | `flip::land`: de handoff lezen en ontcijferen (§10.3), de klok terug; geeft een `Landing` of niets | Eén reeks met of zonder overdracht: elke stap hieronder begint leeg of neemt zijn stuk uit de `Landing` | Vóór alles wat staat bouwt die de handoff kan dragen (klok, Privilege, opslag, net, slots) |
| 2 | `exec.set_clock`, de regel `HOPOS_BOOT gen=` | | |
| 3 | `conport::here`, de console op het glas, spawn `conport::drain` | Een regel wacht niet op de baudrate (7,7 ms per regel op 115200, 04-10) | Vóór er taken loggen |
| 4 | Wandklok: de offset uit de flip, anders vast op 29-09-2026 | Hop stempelt vanaf zijn eerste regel; 1970 breekt de leader | Vóór de eerste kooi (`CTRL_WALL_OFF` bij de bouw) |
| 5 | `seed::init`: de DRBG gezaaid (board, anders CPU/jitter) | Een app heeft zaad nodig vóór hij een verbinding heeft | Vóór de eerste kooi |
| 6 | Is er een Hop (gestaged of geadopteerd)? Dan het **Privilege-token** voor slot 1 | PORT.md beslissing 1: het token bestaat vóór de listener; de M4 van 03-10 (Hop ingebakken, de bundel niet). Eén keer beslist, ook voor de watchdog (24-10) | Vóór `system()`: het token zit vast in `System` |
| 7 | `start_interrupts`, spawn `irq_dispatch`; een fout is `fatal` | De schijf en de NIC bedraden hun lijn in hun probe (O3) | Vóór elk device |
| 8 | `storage::start(storage::probe(), landed)`: mount, actor, committer; dan `codec::up` | De mount mag wachten, er is nog niemand die stil zou staan; de firmware van de codec staat op het volume | Vóór `system()` (`with_fs` wordt bij de bouw gekozen) |
| 9 | `system(privilege, fs)`: één `System`, gelekt | Niet `const`, dus geen `static` | |
| 10 | spawn `tick`, `watchdog::start`, `telemetry::start`, gui-status | | |
| 11 | De node-config: `NodeCfg::new(config, bootargs)`, op QEMU de bank eronder; conport, tick | De console over TCP kiest uit dezelfde config, ook na een flip zonder herplaatsing | Vóór het net |
| 12 | `probe_nic` → `nic_up` → `net::start` (§3.3), met de lease uit de `Landing` | Geen NIC is een board, geen fout. Een NIC die faalt, probeert niemand opnieuw: de guard reset (01-11). Na een flip is het `fatal` | |
| 13 | `optical::start` (media), `usb::start` | De invoer naar de display-app loopt over de switch | Na het net |
| 14 | `flip::start`: de flip-taak, en na een landing `settle` | | |
| 15 | `slots::start` (§5, §6): de kooi (of de adoptie), de partitiepool, de lifecycle-actor, een servicer per slot, de supervisor van Hop | | Na de interrupts (de zelftest), vóór `OsCore::new` (`init_region` wist sched-blok 0) |
| 16 | `board.sleeper()`, `slots::os_core()`: `OsCore::new` en de zelftest, dan `sleeper.host`; een fout is `fatal` | De idle van de kern wordt de rotatie over Hop | Na stap 7 en 15 |

Te wegen:

- **Twee wegen naar een sleutel.** De opslag leest `hopos.storage` met
  `Board::boot_param` (stap 8), vóór er een `NodeCfg` is (stap 11). Dat
  geeft dezelfde lagen, behalve de bank van QEMU.

### 3.3 Het netwerkvlak: `nic_up` → `net::start` (`hopos/src/net.rs`)

1. `UPLINK_MAC`. De ingress- en egress-rij splitsen. Twee host-ringen in
   de kern-heap.
2. `Switch::new` en `attach_host` (poort 0).
3. **De pomp eerst, dan de switch.** Na de switch volgt `SWITCH_UP = true`.
   - **Waarom de pomp eerst:** "de pompen eerst" (rustdoc §4): de
     spawn-volgorde is de poll-volgorde. Dat geldt alleen binnen
     `net::start`: de opslag, IRQ, tick en watchdog zijn al eerder gespawnd,
     en een vrijgekomen taakslot hergebruikt zijn index.
   - **Waarom `SWITCH_UP` na de spawn:** wie op een bevestiging wil wachten,
     kijkt eerst hier.
4. De host-taak `Node::run`, in deze volgorde:
   1. **De link** (`LINK_UP`, de pomp-taak wacht erop) en **de
      DHCP-lease**, rauw over de host-ringen: één leandhcp-client zonder
      termijn, die in vaste rondes van 3 s opnieuw vraagt tot er een lease
      is; het einde is de boot-guard (N4). Na een flip: de lease uit de
      handoff, zonder DHCP en zonder wacht op de link (H1).
   2. **`SetUplink` met ack.**
   3. **`Stack::new`**, dan `UPLINK_IP`.
   4. De DHCP-keeper, de system-listener en de console-listener; dan
      `NET_READY`.
   5. De host-port-lus.
   - **Verplicht: de lease vóór de stack.** De stack kan niet van adres
     wisselen (Go: `hopnet.Up`).
   - **Verplicht: `SetUplink` vóór de stack.** Pas dan scheidt de NAT de
     gepubliceerde poorten van het verkeer voor de node zelf.
   - De onderlinge volgorde van keeper, system-listener en console-listener:
     *geen reden gedocumenteerd*. Ze zijn onafhankelijk.
5. In `boot` wikkelt `net::doorbell` de slaper.
   - **Waarom:** een kick van een app haalde de OS-core uit WFE, maar
     niemand belde de switch. Elk frame wachtte dan op de failsafe van 1 ms
     (dbc522f, 30-09: 875 → 11 failsafe-wekken/s).

**Het gevolg van stap 4: de system-API bestaat pas na een DHCP-lease.**
Daarom wacht de plaatsing van Hop op `NET_READY` (§5.2): zijn eerste call
vindt de listener.

---

## 4. Eén ronde van de executor, en de OS-core als gastheer

### 4.1 De executor (`executor/src/lib.rs`)

1. **`spawn`:** de future in een box op de heap, en meteen een plaats in
   de tabel (een teller). De tabel groeit in blokken van 64 tot 512; geen
   plaats is `SpawnError::TooMany`, nooit een stille drop (21-11). De taak
   gaat in een rij.
   - **Waarom een rij:** de Altra spawnde 128 servicers vóór de eerste
     ronde (03-10).
2. **`step`**, in deze volgorde:
   1. **`drain_spawns`:** elke verse taak op zijn plaats, met zijn
      ready-bit.
   2. **`expire_timers`** (een min-heap die verdubbelt tot zijn plafond).
   3. **Per woord van `ready`:** eerst een kale load, dan `swap(0)`, dan per
      bit `poll`.
      - **Waarom:** 512 swaps per ronde kostten tot 03-10 de rtt (359 → 108
        µs).
      - **Waarom `polling`:** een geneste ronde gooide een verse spawn weg
        (29-09).
3. **`run`:** een ronde met werk gaat meteen door. Anders volgt
   `sleeper.sleep(now, next_deadline, has_ready)`.
4. **Een wek** is `fetch_or` op het bit plus `dsb sy; sev`. Dat mag vanuit
   een ISR of een andere core.
5. **Een uitstelbare timer** telt niet mee in de deadline en wekt dus geen
   slapende core.
   - **Waarom:** de OS-core ging van 710 naar 210 wekken/s (262ea1f).

Te wegen:

- Taken in een box op de heap gaat tegen rustdoc §2/§4 ("statische taken").
  Dat is bewust en gedocumenteerd.

### 4.2 De slaap van de OS-core (`cpu/src/idle.rs`, `cpu/src/el2/oscore.rs`)

1. **`Doorbell::sleep`** (`net/src/switch.rs`) toetst binnen `ready()` ook de
   TX-ringen, met de maskers dicht, en ná de beurt nog een keer.
   - **Waarom:** dit dicht de race van de verloren wek.
2. **`ArmSleeper::sleep`:**
   1. Maskers dicht, `ready()`. Is er werk, dan meteen terug.
   2. Anders `resident` met deadline = min(until, nu + 10 ms).
   - **Waarom de cap van 10 ms:** "geen deadline" als oneindig lezen is een
     hang.
3. **`OsCore::run` → `next`:** round-robin over de bewonerslijst. Due
   betekent:
   - BootPending;
   - Saved met een verstreken wektijd;
   - een kick, of RX voorbij de gewapende drempel.

   **Hier en alleen hier** gaat een ingetrokken bewoner dood (`CTX_REVOKE`,
   het KVM-model, a5885f7).
4. **`turn`**, in deze volgorde:
   1. VTTBR van de eenheid, met TLBI en `ic iallu` alleen bij een verse
      bewoner. **Waarom:** de entries zijn VMID-getagd (Altra 15-07).
   2. CNTHP op de deadline.
   3. `listen(true)`: de switcher stuurt een SGI in plaats van een SEV.
      **Waarom:** tijdens een beurt hoort de kern geen SEV.
   4. Lazy FP. **Waarom:** 66 stores op Device per kick (O6N, b6878f9).
   5. `eret` naar EL1 van de bewoner.
5. **Terug** via een eigen vectortabel (`settle`):

   | Route | Wat de bewoner wordt | Wat de kern ziet |
   | --- | --- | --- |
   | HVC #0 | Dead | Exit |
   | HVC #1 | Saved, wektijd = x1 | Yield |
   | andere HVC | yield naar nu | Yield |
   | andere sync | fault-rapport op de control-page, Dead | Fault |
   | IRQ of FIQ | Saved | Timer, Ipi of Irq |

6. **`Turn::Ran`:** terug naar de executor, want de kern gaat altijd voor.
   **`Turn::Idle`:** slapen tot de vroegste wektijd (WFI of WFE, cap 10 ms).

Het resultaat: Hop draait in de idle van de kern. Elke interrupt, kick of
timer geeft de core terug. Er is geen preemptie, behalve de 10 ms-cap per
beurt.

Te wegen:

- De `slept_ns` van de executor meet de wandtijd om `sleep` heen, dus de
  beurten van Hop tellen mee. Slot 0 `idle_ns` in `SLOT_STATUS` noemt de
  draaitijd van Hop "idle van de kern".
- Er zijn vier FP-beleiden en drie TLB-beleiden over arm en riscv, en
  OS-core en app-core. Elk heeft zijn reden, maar het is veel om te dragen.

### 4.3 De interruptketen

1. **De vector** (`cpu/src/vectors.rs`) redt de registers, zet `I` dicht en
   doet `IRQ_PENDING.set()`, dan `eret`. Geen werk in exception-context
   (Ampere 19-09, M4 21-09).
2. **De taak `irq_dispatch`** doet `board.dispatch_interrupts()`: claim, de
   `IrqAck` van de driver, de bel, complete. Daarna het masker open.
3. Een onbekende lijn gaat uit. Bij `STRAY_LIMIT` gaat een level-lijn zonder
   ack uit.

---

## 5. Hop: plaatsen, bewaken, herstarten, vallen

Hop is de bewoner van slot 1. De kern is zijn supervisor:
`hopos/src/slots.rs` `HopNode::supervise` en `Supervisor`.

### 5.1 De voorbereiding in `slots::start`

1. **`init_hop_group`:** de sharegroup van Hop.
   - Zonder sleutel: `system` (de OS-core) waar de kern deelt, anders `hop`.
   - Na een warme flip is zijn meegekomen groep de waarheid; een nieuwe
     config geldt pas bij een koude start.
2. **Het plan**, dan **de kooi:** `cage::new` (switch-code installeren,
   app-cores klaarzetten, de boot-core parkeren) of `cage::adopt`.
3. **De partitiepool:** het vrije DRAM minus kern en DMA.
4. **De lifecycle-actor**, gebouwd buiten zijn future en in een `Box`.
   - **Waarom:** het frame van 57 KB reserveerde zich elke poll opnieuw
     (30-09), en twee kopieën brachten de boot-stack over zijn wachtpagina
     (02-10).
5. **Een servicer per slot**, uit een vaste pool.
   - **Waarom:** er wordt nooit per start gespawnd.
6. **De supervisor.** De kern plaatst alleen Hop (O7); de toetsen lopen
   via Hop.

### 5.2 De eerste plaatsing (`supervise(None)` → `put`)

1. **`wait_uplink`:** wacht op `NET_READY` (lease, uplink, stack en de
   system-listener), zonder termijn: komt het net niet, dan reset de guard.
   Zonder net (geen NIC) start Hop meteen, met zijn slot-adres
   (`HOPOS_HOP_NO_UPLINK`).
   - **Waarom:** Hop meldt zijn node-IP aan de leader (Go, 19-09), en zijn
     eerste call moet de listener vinden.
2. **`spec`:**
   - De env uit `NodeCfg` plus de feiten van de kern: node-IP, DNS, cores,
     groep, pool minus de codec-arena, `HOP_MEM`.
   - De plaatsing: `Placement::hop` plus `hopos.hop.coreclass` als
     voorkeur.
3. **`set_resident`** vóór de plaatsing.
   - **Waarom:** zodra de poort aan de switch hangt, mag de switch niet op
     Hop's ring wachten. Hop's consument draait pas als de executor afgeeft
     (30-09).
4. **`place`:** dezelfde weg als elke start (§6), met het hele image in één
   brok, volume `/hop → /volumes/hop` en poorten 8080/9080.
5. `HOPOS_HOP_START`.

### 5.3 Bewaken (`Supervisor::watch`)

1. Elke seconde `Request::Status` aan de lifecycle-actor. Een regel per
   wissel, om de 30 s de hartslag.
2. Een fault (EL2, of EL1 via applib), of een exit die niemand vroeg: Hop
   valt (§5.5).
3. Wakker op `ASK_BELL` (een HOP_RESTART) of de volgende ronde.

Er is geen bel voor de exit van een bewoner. Daarom pollen `watch` (1 s) en
`wait_leave` (50 ms); zie `docs/description.md` §4.11.

### 5.4 Herstarten op verzoek (`HOP_RESTART`)

1. **De system-API** toetst de velden (vlaggen, termijn ≤ 30 s, som) en of
   de stroom compleet en rauw is.
2. **De haak `hop_restart`**, synchroon:
   1. Is er een herstart mogelijk (`SAME`)? Is er geen al lopende?
   2. Een nieuw image: sha256, `check_image` (de ELF-toets van de
      plaatsing), en een kopie in de kern-heap.
   3. Dan `ASKED` en `ASK_BELL`.
   - **Waarom de heap:** het slot van het image moet terug in de pool,
     slots zijn schaars. De staging is per board anders. De heap is ruim
     (2,4 MB voor Hop tegen 40-256 MB kern-RAM).
   - **Verplicht: synchroon.** Na `Ok` geeft de system-API het slot terug.
     Wat de haak nodig heeft, moet dan al gekopieerd zijn.
3. **Hop schrijft zijn antwoord en zijn staat weg** (`STATE_PUT`) en keert
   terug uit `main`.
4. **`after_ask`:** wacht hoogstens de termijn tot Hop zelf vertrok, dan de
   stop-bel met 1 s als vangnet.
   - **Waarom:** tot 22-10 een vaste halve seconde. Een Hop die nog met SNTP
     bezig was, schreef zijn 202 nooit (curl HTTP 000).
5. **`replace`**, in deze volgorde:
   1. De oude stoppen. Dat moet bevestigd zijn, anders geen nieuwe.
   2. `drop_streams`: de open stromen van de oude terug in de pool.
   3. De staat die klaarligt melden (`HOPOS_HOP_STATE kept=`).
   4. `put`.
   - **Verplicht (323465f):** de nieuwe Hop pas na de bevestigde stop van de
     oude.
   - **Verplicht:** zijn system-verbindingen worden toegelaten vanaf zijn
     eerste instructie. De generatie staat vóór het startschot (`register`
     vóór `dispatch`), en de verbindingsteller hoort bij een levensduur.
     Daarom wacht Hop niet en probeert hij niet opnieuw. Toets:
     `a_resident_is_admitted_from_its_first_instruction`.
6. Het nieuwe image wordt het huidige. Er wordt geen vorig bewaard.

### 5.5 Vallen

Een fault, een ongevraagde exit, of een nieuw image dat niet plaatst:

1. De diagnoseregel (`HOPOS_HOP_FAULT`, `_EXIT`, `_FAIL`).
2. `stay_down`: `HOPOS_HOP_DOWN` en `fatal`. Hop blijft liggen zoals hij
   viel, de kern parkeert, de pets stoppen en de hardware reset.
3. De koude boot start de Hop van het bootmedium.

**Waarom (Derek, 23-10):** falen gaat naar het oude. Is het ijzer de
oorzaak, dan helpt een verse start in dezelfde boot niet, en een koude boot
ontdoet de node van zijn toestand.

### 5.6 De watchdog (`kern/src/watchdog.rs`, `hopos/src/watchdog.rs`)

1. **De guard:** gewapend in `kmain`, blind aaien tot het eerste
   levensteken, hoogstens `GUARD_SECS` (120 s), voor elke boot (O1). Het
   levensteken is een geslaagde dial plus een Hop die slaat. Komt het niet,
   dan geen pets meer en de hardware reset.
   - **Waarom de grens:** de M4 bleef op 06-09 zeven minuten donker.
2. **Live:** aaien alleen op bewijs. Ontbreekt het `STALE_NS` (15 s), dan
   geen pets meer, en de hardware reset.
3. **Waarom het bewijs een nieuwe verbinding is:** op 02-08 waren nieuwe
   verbindingen en ICMP dood terwijl alle interne lussen gezond waren.

---

## 6. Een app van `START_SLOT` tot zijn eerste instructie

Wie wat bezit:

| Eigenaar | Staat |
| --- | --- |
| `System` | lopende image-stromen, het Privilege-token, Hop's staat |
| `Lifecycle` | partities, cores, bewoners, de kooi, de grants |
| `Servicers` | de leesbare tabel van levende generaties, mounts, jobs |
| `Kooi` | per gebouwde kooi de control-page, core en breedte |
| `Switch` | poorten, ringhelften, NAT |

### 6.1 De claim: `START_SLOT` (`kern/src/system.rs` `System::start`)

1. **Velden toetsen:** image-maat ≠ 0, env ≤ `CTRL_ENV_MAX`,
   `memory_limit` > `ABI_TAIL`, plaats in de stromentabel (8).
2. **Een rauwe stroom** (`FLIP_BUNDLE_JOB`, `HOP_IMAGE_JOB`) krijgt de
   plaatsing van Hop, en de kern bemeet de partitie zelf.
   - **Waarom de plaatsing van Hop:** een bundel draait nooit. Met één
     app-hart bezet weigerde de reservering (02-10).
   - **Waarom zelf bemeten:** 4 KiB te weinig na de guard-pagina (O6N 30-09).
3. **`free_slot`:** één vraag `FirstEmpty` aan de actor, en de slots van
   Hop en van lopende stromen slaat hij over.
4. Poorten (ontdubbeld) en volumes (`mount_table`).
   - **Waarom de volumes hier geweigerd worden:** wat de flip niet kan
     dragen (`MAX_FLIP_PATH`), zou anders pas bij een latere flip een
     weigering geven.
5. **`Request::Claim` → `Lifecycle::claim`:**
   1. `mount_table` opnieuw.
   2. Slot in bereik en niet bezet.
   3. **`place_anywhere`** (`kern/src/pool.rs`):
      - dedicated, of een sharegroup, of de OS-core als groep `system`;
      - een dedicated job van één core die geen vrije app-core vindt, komt
        in `system` terecht.
   4. Dedicated cores moeten Off zijn.
   5. **`parts.alloc`:** best-fit op 2 MiB, de hoogste basis.
   6. **De scrub in brokken van 4 MiB, met een yield ertussen.**
      - **Waarom:** een ononderbroken veeg verhongert de netstack (12 s in
        Go).
   7. Generatie+1, `Resident{Streaming}`, en de `ImageGrant` terug.
   - **Waarom twee stappen (claim, dan arm):** de download duurt minuten en
     mag de actor niet vasthouden. Grote data loopt niet door de kern; de
     grant wel.
6. `Placer::for_grant`, de logring van het slot leeg, `put_stream`.

Een geweigerde claim laat niets achter (`places.release` op elk faalpad).

### 6.2 Het stromen: `STREAM_IMAGE` → `Placer`

1. **Per brok:** de offset moet gelijk zijn aan wat er binnen is.
2. **Tot de program headers compleet zijn:** bufferen (hoogstens 64 KiB).
   Daarna routeert elke byte meteen naar zijn eindadres:
   - binnen een PT_LOAD naar de partitie;
   - de staart van het bestand (sectieheaders, symbooltabel) naar een
     exact passende schrapruimte bovenin het app-RAM.
   - **Waarom:** geen kopie van het image op de heap.
   - **De enige aanname:** PT_LOAD in oplopende bestandsoffset. Anders
     faalt het luid.
3. **Na de laatste byte, `Placer::finish`:**
   1. De symbolen lezen, in brokken uit de partitie.
      - **Waarom brokken:** een riscv-welcome draagt 42.000 symbolen;
        "out of memory (1012680 bytes)" op de LicheeRV, 03-10.
   2. `abi::place::build`: het plan met álle toetsen. Het controleert dat
      plan en stroom overeenkomen.
   3. BSS nullen, patchen (RamStart, RamSize, SlotHint), de schrapruimte
      wissen, cache vegen.
4. **De env**, langs de grant-aanbieder (`Request::Env`), op de
   control-page.
5. **`Request::Arm`.**

Een rauwe stroom blijft in de tabel liggen tot `FLIP` of `HOP_RESTART` hem
opeist.

### 6.3 Wapenen: `Lifecycle::arm` (`kern/src/slots.rs`)

| # | Stap | Faalt het, dan |
| --- | --- | --- |
| 1 | De grant hoort bij de stroom van deze levensduur | Niets aanraken (fail-closed) |
| 2 | **Poorten publiceren** (`Cage::publish` → switch, tcp+udp, met ack) | Unpublish en abort: er draaide niets |
| 3 | **`cage.build`** (§6.4) | Unpublish en abort |
| 4 | `grants.arm` (het glas de kooi in) | Unpublish, detach en abort |
| 5 | **`register`**: mounts, job, ctl-basis/maat, **de generatie in `Servicers`**, de servicer start | |
| 6 | **`cage.dispatch`** | `fatal`: de uitkomst is onbekend (ook een geweigerde CPU_ON) |
| 7 | `boots`: wachten tot de bewoner niet meer boot-pending is (gedeelde core: na 2 s de vasthouder offeren, nooit Hop en nooit de OS-core) | `fatal` |

- **Verplicht: poorten vóór de bouw.** Een poort van een ander slot laat de
  start falen terwijl er nog niets draait (Go `armSlot`).
- **Verplicht: `register` vóór `dispatch`.** De app is toegelaten tot de
  system-API vanaf zijn eerste instructie (323465f).
- **Verplicht: na een geslaagde dispatch geen faalbare stap meer.**
- **Waarom `fatal` en geen quarantaine:** de kern kan de isolatie niet
  meer bevestigen, en de koude boot geeft de core schoon terug. Tot 01-11
  een quarantaine; op 01-10 legde die op de M4 met één POST zes slots en
  elke flip stil.
- **Waarom offeren (reclaim):** in Go (LicheeRV, 14/15-08) hield een buur die
  nooit yieldt de core urenlang vast, en elke plaatsing was dood.

### 6.4 De kooi bouwen en starten (`hopos/src/kooi.rs` + `cage.rs`)

**`Kooi::build`:**

1. **`roster::forget`** op elke core.
   - **Waarom:** een dode byte op een oude core zou een nieuwe levensduur
     twee keer starten.
2. Het ctx-blok op nul (staat Empty).
3. **`Isa::build`:**
   - arm: de stage-2-tabel in het kooiblok, dan `dev::pull` (clean+inv).
     **Verplicht:** de walker leest cacheable, de kern schreef Device.
   - op de OS-core: `el2::prepare`, de eerste beurt zonder trampoline.
   - de woorden van de trampoline en de wek-keten.
4. **`arm_page`:**
   - ENTRY, SLOT, CORES, STATUS=Booting, WALL_OFF en HART;
   - het zaad;
   - de page naar DRAM;
   - drie ringen `init` (outbox, net-TX, net-RX).
5. De ctx-woorden, `mb`, en **`attach`**: de frame-ringen aan de switch
   (`try_send`, de ack pas bij de volgende attach).
6. `clock::attach(slot, ctrl)`: de control-page in de tabel van klok,
   telemetrie, zaad en watchdog.

**`Kooi::dispatch`:**

- **OS-core:** `el2::host`, de bewonerslijst, dan BootPending.
- **App-core:**
  - koud: CPU_ON;
  - geparkeerd: de mailbox (eerst MBOX_PC, dan MBOX_CTX) plus SEV;
  - al draaiend (sharegroup): `join` in de rotatie.

  Daarna `refresh_shared`.
- `HOPOS_SLOT_START`.

**De trampoline** (`cpu/src/el2/switch.rs`), in deze volgorde:

1. VBAR = CTRL_VEC_PA. **Waarom eerst:** elke exception hierna rapporteert.
2. TPIDR_EL2 en sp.
3. VPIDR/VMPIDR. **Waarom:** ze zijn UNKNOWN (M4 03-09).
4. VTCR met PS = min(PARange, 44). **Waarom:** de Altra, 15-07.
5. VTTBR met de VMID, TLBI.
6. HCR = RW|TSC|FMO|VM, zonder IMO en zonder TWE. **Waarom:** de hard-kill
   is stage-2, de wissel een expliciete yield.
7. SCTLR_EL1 schoon. **Waarom:** nooit erven (Pi 5, 10-07).
8. CPTR, CNTHCTL, `eret` naar EL1.

### 6.5 De eerste instructies van de app (`applib/src/rt.rs`)

1. **`_start`:**
   1. DAIF dicht, FP aan.
   2. **VBAR_EL1 = de vectoren van applib.**
      - **Verplicht vóór alles wat kan faulten:** de Pi 5 sprong naar een
        lege VBAR (30-09).
   3. sp.
   4. **De stage-1 bouwen met de MMU uit:** RAM write-back, control-page
      Normal-NC, ringen write-back.
   5. MMU aan.
   6. **sp opnieuw.**
   7. **`.bss` vegen ná MMU-aan**, dan het boot-woord.
2. **`rt::run`**, in deze volgorde:
   1. De gepatchte symbolen lezen.
   2. **`App::new`:** de staart, de outbox, de control-page, de env.
   3. **`APP` zetten.** Vanaf hier werkt `log!`, ook in een panic.
   4. **De heap**, tot top − 256 KiB.
   5. **`clock::adopt_timebase`.** **Verplicht vóór de eerste kloklees:** de
      LicheeRV liep 2,5× te traag.
   6. De event-stream.
   7. **`announce`:** eerst `CTRL_RAM_SIZE`, dan `STATUS=Ready`.
      **Verplicht:** wie op READY wacht, ziet de maat al.
   8. `smp::init`.
   9. Spawn `bring_up` (bij SMP), `watch`, en `main` plus `shutdown`.
   10. `exec.run(AppSleeper)`.
3. Het netwerk komt pas op als `main` `appnet::up` roept (§7.1).

Te wegen:

- **Geen wachtpagina tussen de stack van de app en zijn heap.** Een
  overloop schrijft stil in de heap.
- **De MMU-aanzet staat twee keer in asm:** in `_start` (`applib/src/rt.rs`)
  en in de SMP-ingang (`applib/src/smp.rs`).

---

## 7. Een app draait

### 7.1 Het net van de app (`applib/src/appnet.rs`)

1. `appnet::up` doet:
   1. De NIC op de ringen, met de coherentie uit de MMU-staat.
   2. Een budget.
   3. Zaad.
   4. DNS uit de env.
   5. Een leannet-stack: IP 10.100.0.1 + slot in een /16 (slot 1 is 10.100.0.2), MAC 02:00:00:00 met de zestien bits van het slot.
   6. De gateway 10.100.0.1 als statische buur, zonder ARP.
   7. De pomp.
2. **Een frame naar buiten:**
   1. De app schrijft in zijn TX-ring.
   2. Bij de overgang van leeg naar niet-leeg kickt hij: SEV plus HVC #6.
      Op de OS-core gebeurt dat pas bij de idle-yield.
   3. De switch ziet het via de deurbel.
3. **De switch** (`net/src/switch.rs` `switch_pass`) doet per ronde:
   1. Eerst poort 0. *Geen reden gedocumenteerd waarom eerst.*
   2. Dan de slots, elk hoogstens 64 records.
   3. Dan hoogstens 64 ingress-frames.
4. **Per frame van een slot, in deze volgorde:**
   1. **De bron-MAC en het bron-IP moeten van het slot zijn.**
      - **Waarom:** daardoor is het remote IP aan 10.100.0.1 een
        betrouwbare capability. Daarop rust de toelating van de system-API
        en het Privilege.
   2. Broadcast en ARP voor de gateway: de switch antwoordt zelf.
   3. Naar een ander slot: relay, één kopie van ring naar ring.
      - **Waarom één kopie:** op de M4 was de switch 130 van de 137 ms bezig
        (01-10).
   4. Naar 10.100.0.1: poort 0.
   5. Een antwoord van een gepubliceerde poort: SNAT.
   6. Het eigen node-IP: hairpin.
   7. De rest: masquerade naar de uplink.
5. **Naar binnen:**
   1. De NIC, dan de pomp (`rx_pass`, ≤ 32).
   2. De ingress, dan `uplink_in`.
   3. Multicast naar alle slots, IPv6 op een slot-MAC naar dat slot.
   4. `Nat::inbound` (een antwoord op een masquerade-flow, of DNAT).
   5. De rest naar poort 0.
6. **Backpressure:**
   - Een volle egress zet Xoff, en dan leest de switch niets meer. Dat
     geldt ook voor slot-naar-slot en de system-API.
     - **Waarom:** "zoals Linux één rij per device". Tot 24-10 dropte de
       switch hier (ORION ~17 MB/s).
   - Een volle RX-ring van een slot: één wek, 10 ms spinnen, dan droppen.
     Poort 0 en een OS-core-bewoner droppen meteen.
     - **Waarom:** hun consument draait op déze core (soak 30-09).

### 7.2 Een system-API-call (`kern/src/system.rs`, `hopos/src/net.rs`)

1. **TCP naar 10.100.0.1:10100.** Het antwoord van de node-stack loopt via
   de ARP van de LAN-gateway, omdat 10.100.0.x buiten het subnet van de
   lease valt.
2. **`system_listener`:**
   1. `accept`.
   2. De self-dial van de watchdog wordt stil gesloten.
   3. **`admit`:**
      - het slot uit het bron-IP;
      - een levende generatie in `Servicers`;
      - hoogstens 2 verbindingen per levensduur (Hop 3), als één atomic
        met de generatie erin (fb81b13).
   4. **`DOORS.hand`** aan een vrije werker (13), anders meteen weigeren.
   - **Waarom de listener nooit leest:** een half-open verbinding hield de
     listener tot 29-09 voor altijd vast.
3. **`System::serve` → `frames`**, per frame:
   1. De kop en de payload.
   2. **`alive()`:** heeft de stopbel van de levensduur geluid?
   3. Dispatch:
      - `Kind::Log` (Go-apps);
      - fs- of device-op;
      - store-op;
      - codec-op;
      - anders `call` met `PrivOp`, alleen als `privilege.slot == slot`.
   4. Antwoord.
4. **De bewaking:** elke wachtende read of write wacht ook op de stopbel
   van haar levensduur (`ServicerCtl::ended`, een `sync::Stop` met plaats
   voor de servicer, de verbindingen en de store-calls) en op het einde van
   de stilte. Luidt de stop, dan `Evicted`; na 300 s stilte `Idle` (O1).
5. **De werker:** eerst `close`, dan `drop(job)`, dan `DOORS.free`.
   - **Verplicht:** een nieuwe verbinding van het slot vindt de oude nooit
     half open.

Te wegen:

- **Poort 5555 luistert ook op 10.100.0.1 zonder bronfilter**, en de ring
  bevat de logregels van alle apps. Een app leest dus de logs van zijn buren
  als de console aan staat. Dat geldt standaard bij `hopos.insecure=1`.

### 7.3 Een bestandscall: zie §9.2. Een store-op (`kern/src/store.rs`)

1. **De app:**
   1. `OP_STORE_*` met de naam en het lokale pad.
   2. `valid`: de jobnaam komt uit de lifecycle, niet van de app.
   3. `submit` in een van 8 plaatsen. Vol geeft meteen een fout.
2. **De app wacht** op de bel van zijn plaats, de stopbel van zijn
   levensduur, het einde van de Hop die hem ophaalde, of de termijn; dan
   `check`:
   - klaar;
   - de app leeft niet meer;
   - 30 s niet opgehaald;
   - 14 min oud;
   - de Hop die hem ophaalde is weg: een fout aan de app (O5).
3. **Hop:**
   1. `NEXT_STORE` (wachten ≤ 5 s).
   2. `STORE_READ`/`STORE_WRITE`. Dat zijn `FsCall`'s met het slot en de
      generatie **van de app**, dus langs zijn mount-tabel.
   3. `STORE_DONE`.
4. **Waarom 8 plaatsen:** elke wachtende call houdt een verbindingstaak
   vast.

### 7.4 De outbox en de servicer (`kern/src/slots.rs` `servicer_task`)

1. Per slot leest één vaste taak de outbox van de levensduur:
   - logregels naar de console en `NEXT_LOG`;
   - SMP-verzoeken als `Request::Smp` naar de lifecycle.
2. **16 records per burst, dan een yield.**
   - **Waarom:** een app die zijn outbox volschreef, hield de OS-core vast
     (soak 30-09).
3. **Geen tik:** de servicer slaapt op zijn bel (de kick van de app, O10)
   of zijn stop. Alleen vóór de context de eerste keer leeft, wacht hij
   hoogstens `IDLE_GRACE` (2 s).
4. **Bij een stop:** eerst de outbox leeg, dan pas weg.
   - **Waarom:** het afscheid van de app haalde de console anders niet
     (05-10).

### 7.5 De slaap van de app (`applib/src/sleep.rs`)

1. De RX-deurbel wapenen (`CTRL_RX_DOOR`), en dan **opnieuw kijken**.
   - **Verplicht:** een frame net vóór het wapenen.
2. **Yield (HVC #1 met de wektijd)** als de core gedeeld wordt, bij Apple,
   op riscv en op de OS-core. **Anders WFE** tot het werk komt of de
   deadline.
   - **Waarom WFE op Apple niet:** daar slaapt WFE niet (02-09).
   - **Waarom de WFE-lus binnen:** een wek zonder werk gaat terug de WFE in
     en wordt geen ronde (262ea1f).
3. `CTRL_IDLE` en `CTRL_WAKES` publiceren, de deurbel ontwapenen.
   - **Waarom:** de dvfs en de meetlat van docs/apps.md.

---

## 8. De stop

### 8.1 De kern-kant (`Lifecycle::stop`)

1. Een slot in de stroom: weigeren. Eerst Abort; Hop serialiseert dat.
2. **`request_exit`:** `CTRL_KILL` = de termijn in ms (≥ 1), `refresh_shared`
   en een kick.
3. **`unpublish`:** de deuren dicht, ook zonder poorten (flows weg).
4. **`wait_quiet`:** elke 10 ms, hoogstens de termijn.
5. Niet stil: **`revoke`** plus een kick, en nog 1 s.
   Nog steeds niet stil: `fatal`.
6. **`evict`:** de generatie uit `Servicers`. Een open system-verbinding
   hoort de stopbel van haar levensduur. Daarna wacht `evict` tot de
   servicer weg is.
7. **`detach`:** de ringen van de switch en de klok, met ack.
8. Grant vrij, partitie vrij, cores vrij, `HOPOS_SLOT_STOPPED`.

- **Verplicht: de vlag vóór net, generatie en outbox weg.** Tot 05-10 ging
  het andersom, en de app had niets meer om netjes mee af te sluiten. Nu is
  het SIGTERM vóór SIGKILL (b1ae2a8).
- **Verplicht: `detach` vóór de partitie vrijkomt.** Daarna schrijft niemand
  meer in die staart.

### 8.2 De app-kant (`applib/src/rt.rs` `watch`, `app.rs`)

1. **De hartslag (elke 50 ms)** ziet `CTRL_KILL`. De kick van de kern helpt
   niet, want de WFE-lus leest het woord niet.
2. **`request_stop`:** de gratie is de termijn min 500 ms, dan `Stop::set`
   en `HOPOS_APP_STOP`.
   - **Waarom 500 ms:** één slag, het net-afscheid en de poll van de kern.
3. **`main` keert terug**, dan `App::shutdown`:
   1. `Net::shutdown(200 ms)`: FIN's.
   2. `HOPOS_APP_SHUTDOWN`.
   3. `mark_exited`: de exit-code, dan `Exited`, dan `dsb`.
   4. HVC #0.
   - **Waarom het net-afscheid:** `exit` parkeerde de core met een zendbuffer
     die niemand bereikte (29-09).
4. **Na de gratie zonder terugkeer:** `HOPOS_APP_STOP_FORCED` en hetzelfde
   afscheid, met exitcode 0.

Te wegen:

- **Een geforceerde stop meldt exitcode 0**, net als een nette.

---

## 9. hopfs: mount, call, commit, sync

### 9.1 De mount (`hopos/src/storage.rs`, `kern/src/hopfs.rs`)

1. `Queue::new(disk, ExecPace)`: één wachtrij voor de hele levensduur van de
   kern.
2. **Stateless tenzij `hopos.storage=stateful` of een landing.**
   - **Waarom:** zoals in Go begint een device schoon. `landed` en niet
     `jumped`, want riscv telt elke boot als sprong.
3. **`block_on(Fs::mount)`**, vóór `exec.run`.
4. **De mount:**
   - De plekgrootte is min(64 MiB, schijf/64). Is de schijf te klein voor
     twee plekken, dan een fout, en de binary valt erop.
   - Stateless: beide koppen op nul.
   - Anders beide plekken lezen en hashen. De hoogste geldige generatie
     wint. Een blokfout, of een geldige boom die niet ontcijfert, is een
     fout; alleen "geen enkele geldige plek" is een lege boom.
5. De actor, de committer en de stats.

### 9.2 Een bestandscall (`kern/src/rpc.rs` `FsActor`)

1. **`fs_call`:** de buffers van de verbinding gaan als waarde de actor in,
   en komen met het antwoord terug.
   - **Waarom:** geen lening over een `.await` en geen allocatie per call.
2. **`admit_call`**, de regels:
   - **Bevroren:** `Busy`.
   - **Per slot één call.** Lezingen mogen naast elkaar. **Waarom:** de app
     wacht toch op zijn antwoord.
   - **Een nieuwe levensduur, `REMOVE`, `RENAME` en `TRUNCATE`:** alleen bij
     een lege pool. **Waarom:** ze geven nodes en blokken vrij.
   - **`OP_SYNC`:** niet tijdens een vastlegging.
   - **Wat wacht, blijft vooraan, en alles erachter wacht ook.** **Waarom:**
     de volgorde van binnenkomst is de volgorde van beginnen.
   - **Eén schrijver per bestand.**
3. **`plan` (synchroon):**
   1. De generatie moet levend zijn.
   2. **`prepare`**, één keer per (slot, generatie): `/.tasks/slot<N>` weg
      en opnieuw aanmaken, en de mappen van de volumes aanmaken.
   3. **`resolve`:** het langste volume-prefix, anders de eigen root. Een
      `..` is een weigering.
4. **De I/O als future** in een pool van 16:
   - `read_step` met de boom kort geleend, dan de await;
   - `write_step`: een verse run voor ongemapte blokken, gemapte blokken
     ter plekke.
   - **Verplicht: de mapping pas ná de data** (`write_landed`). Omgedraaid
     ziet een lezer of commit de bytes van een vorige eigenaar.
5. **blkdev `Queue`:** de eerste wachter is de pacer en wekt de anderen.
   - **Waarom:** 16 pollende wachters zijn 16 keer het device lezen
     (01-10: 11.888 tegen 175.055 lezingen/s).

### 9.3 De commit

1. **De committer:** elke 10 s (`COMMIT_EVERY`), en meteen na een stop
   (`Servicers::changed`). Een commit tijdens een commit valt weg: `dirty`
   draagt hem naar de volgende.
   - **Waarom:** wat een app schreef, overleeft dan een stroomuitval.
2. **`commit_begin` (synchroon):**
   1. De hele boom encoderen.
   2. **Doel = de andere plek**, met generatie+1.
   3. De vrijgaven apart nemen.
3. **De I/O: FLUSH, de body, de kop, FLUSH.**
4. **`commit_end`:** pas dan de vrijgaven echt vrij.

Verplichte volgordes (crash-consistentie):

- **FLUSH vóór de boom.** De blokken waar de nieuwe boom naar wijst, moeten
  duurzaam zijn. Anders wijst de boom na een stroomuitval naar oude bytes
  van andere apps.
- **Altijd de andere plek.** Anders blijft er bij een scheur niets geldigs
  over.
- **De vrijgaven pas na de tweede FLUSH.** Anders hergebruik je een blok
  waar de op schijf geldende boom nog naar wijst.
- **Eén commit tegelijk.**
- **Body vóór kop is géén duurzaamheidsvolgorde.** Er zit geen FLUSH
  tussen; de SHA-256 beslist.

### 9.4 `OP_SYNC` en de belofte

1. De sync gaat pas van start als elke eerdere call van dit slot terug is
   van het device.
2. Daarna een commit (of alleen een FLUSH). De gemelde generatie is
   duurzaam.
3. **Niet beloofd:** de schrijfs van andere apps die in de lucht zijn.

Te wegen:

- **De standaard (`image/cfg/headless.cfg`, `headfull.cfg`) is
  `stateless`** (O8). Een koude boot wist dan alles, ook de volumes. Commit
  en `OP_SYNC` beloven dus een duurzaamheid die alleen een flip overleeft;
  de sync-toets boot `stateful`.
- **Head-of-line-blokkering over alle slots**, bewust (LEAN). Eén wachtend
  bericht vooraan houdt de hele rij op:
  - een sync tijdens een commit;
  - `REMOVE`, `TRUNCATE` of de eerste call van een levensduur bij een
    niet-lege pool.

  Het contract vraagt alleen volgorde per slot. Op virtio-blk (diepte 1)
  lopen calls niet echt naast een commit, en de slowdisk-toets toetst geen
  bestandscalls.
- **`OP_SYNC` is een globale commit:** de hele boom, twee FLUSH'en. Het pad
  is alleen een toegangstoets.
- **De root van een gestopte app wordt lui gewist**, pas bij de eerste call
  van de volgende bewoner.

---

## 10. De kern-flip

Kern A vervangt zichzelf door kern B, zonder de apps te stoppen. Er is
alleen een warme flip (01-11): een flip is een gewone boot plus een
handoff, en een koude boot is een boot zonder handoff. riscv64 flipt niet.

- Het beleid staat in `hopos/src/flip.rs`.
- Het mechanisme staat in `kern/src/kernflip.rs`.
- De sprong staat in `cpu/src/el2/chain.rs`.
- De procedure per board en de markers staan in `docs/flip.md`.

### 10.1 De aanvraag (alles waar "nee" nog een antwoord aan Hop is)

1. Hop reserveert een rauw slot (`FLIP_BUNDLE_JOB`), stroomt de bundel en
   stuurt `PrivOp::Flip` met de sha.
2. **De system-API:**
   1. De som.
   2. Een onbekende vlag is een weigering. **Waarom:** liever nee dan een
      flip als er iets anders gevraagd was.
   3. De stroom moet compleet zijn.
   4. De haak (synchroon).
   5. **Het slot gaat altijd terug.**
3. **`prepare_inner`**, in deze volgorde:
   1. riscv64: weigeren.
   2. Een flip die al aangenomen is: weigeren (`HOPOS_FLIP_BUSY`).
   3. sha256 over de bundel.
   4. `Bundle::parse`, dan `FLIP_ABI`.
   5. **De som van de switch-code moet gelijk zijn**, want de bewoners
      draaien in die kopie.
   6. De DTB van de firmware is er nog.
   7. De maat, `stage_slot`, `flatten`, `relocate`.
   8. De config meenemen (een leeg venster krijgt het onze).
   9. De indeling van de sprong (`Jump::check`).
   10. `Phase::Pending` en `BELL`.
   - **Verplicht: de som vóór het parsen.** Bytes van het net worden niet
     geïnterpreteerd voordat ze vertrouwd zijn.
   - **Verplicht: alle weigeringen hier, vóór er iets bevroren wordt.**
     Alleen hier hoort Hop de weigering als antwoord (502). De Pi 5-bug van
     03-10 was precies een weigering ná een 202.

### 10.2 Vangen en springen (`capture_and_jump`)

1. 500 ms wachten (`JUMP_DELAY`), zodat het antwoord naar Hop nog de draad
   op gaat.
2. **hopfs vastleggen en dicht** (`ACTOR_WAIT` 2 s).
3. **USB stil.** **Waarom:** DMA-masters op de RP1 schreven door de
   link-reset van kern B heen (Pi 5, 30-09).
4. **`Lifecycle::snapshot`**, het laatste `.await`: de bewoners en het
   kooi-geheugen. Een image dat nog laadt blijft achter; een dode app gaat
   mee en wordt bij kern B gestopt (`docs/flip.md`). Daarna neemt de
   lifecycle niets meer aan. Dan de lease en de wandklok.
5. **`handoff_and_jump`:**
   1. De klok vol, een aai van de watchdog, de coprocessoren stil (de SMC
      van Apple).
   2. Het blob op `FLIP_HANDOFF_PA`.
   3. **De handoff in de feitenpagina**, als laatste.
   4. `chain`: de trampoline kopieert het beeld en springt met x0 = de
      feitenpagina.
   - **Verplicht: de handoff ná het blob.** Een reset ertussen mag geen
     geldige handoff laten die naar een half blob wijst.

Na de 202 is er geen weg terug: een vangst of sprong die faalt, is
`HOPOS_FATAL`. De app-cores draaien intussen door in hun partities, op de
switch-code in de plan-regio. Hop (op de OS-core) staat stil tot kern B hem
terugzet.

### 10.3 De landing in kern B

1. **`kmain`:** `flip::facts` leest de feitenpagina vóór `discover`; dan de
   watchdog en `move_to_os_core`. In `setup` eerst **`flip::land`**:
   1. Geen handoff: een koude boot.
   2. Het blob ontcijferen: de generatie, de wandklok, de bewoners, het
      kooi-geheugen en de lease.
   3. Een handoff die niet op de plek van het blob wijst, of een blob dat
      niet ontcijfert: `fatal`. **Waarom:** een koude boot zou de regio's
      van levende bewoners vrij noemen.
2. **Het Privilege** voor slot 1 als Hop meekwam.
3. **De opslag houdt de boom** die kern A vastlegde, ook als de config
   stateless zegt.
4. **Het net** met de lease uit de handoff: geen DHCP (H1). Een NIC die
   niet opkomt, is `fatal`.
5. **`slots::start`** met de adoptie:
   1. `cage::adopt`: niets schrijven, de som moet gelijk zijn.
   2. Per bewoner `adopt_slot`; een bewoner die niet terugkomt, is
      `fatal`.
   3. **`lc.adopt`:** eerst álle eigendomsclaims, dan de grants, dan pas de
      servicers.
   4. Als het net luistert (`NET_READY`): `republish`, de poorten open.
   - **Verplicht:** geen servicer vóór alle oude claims terug zijn (E8).
6. **`settle`:** het net luistert, `HOPOS_FLIP_SETTLED`. Komt het net niet,
   dan reset de ene guard van de watchdog de node (O1).

Te wegen:

- **De conntrack gaat niet mee.** Een open verbinding van de node-stack of
  een NAT-flow breekt, en wie hem had, verbindt opnieuw (Derek, 01-11).
