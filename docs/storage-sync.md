# Bevestigde opslagbarrière voor apps

`applib::sys::Client::sync(path)` stuurt de additieve `OP_SYNC` (20) over de
gewone system-API. Een bestaande bestands- of directorynaam bepaalt de
gebruikelijke slot-, generatie- en mountcontrole. `off`, `n` en data zijn
nul/leeg; een antwoord bevat uitsluitend de bevestigde HopFS-boomgeneratie.
Na verwijderen van een rollback-journal gebruikt de aanroeper de oudermap.

De HopFS-eigenaar heeft calls van meerdere apps tegelijk op de schijf,
maar per slot één tegelijk en in de volgorde van binnenkomst (alleen
lezingen mogen naast elkaar, een lees verandert niets): de barrière begint
dus pas als elke eerdere call van die app van het device terug is.
Er loopt hoogstens één vastlegging tegelijk; schrijfs van andere apps
lopen ernaast en gaan met de volgende mee. Is de boom veranderd (een nieuw
blok, een andere lengte, een naam), dan voert hij de bestaande commit uit:
dataflush, metadata in de andere plek (body vóór kop), metadataflush. Pas
daarna bevestigt hij. Is de boom gelijk gebleven, ook na een overschrijving op
zijn plek, dan doet hij alleen de deviceflush (23-12: een app die zo'n 25 keer
per seconde synct, schreef anders elke keer de hele boom). Een fout bij flush of
metadatawrite is het ijzer dat faalt: de kern valt (`HOPOS_FATAL`) en de
watchdog reset de node (docs/besluiten.md, hard falen); de app krijgt dan geen
antwoord, en dus nooit een bevestiging die niet duurzaam is.

## Rename: een bestand in één stap vervangen

`applib::sys::Client::rename(from, to)` stuurt de additieve `OP_RENAME` (22):
`path` is de bron, de data het doel, `off` en `n` nul. Beide paden gaan door
dezelfde slot-, generatie- en mountcontrole. Het bestand `from` krijgt de naam
`to`; een bestaand bestand `to` wordt in dezelfde stap van de boom vervangen.
Alleen bestanden (een map als bron of doel is een weigering), de map van het
doel moet bestaan, en mag een andere zijn dan die van de bron.

- **Atomair.** Een commit legt de hele boom in één keer vast (de kop als
  laatste). Na een stroomuitval staat er dus het oude `to` (met `from` ernaast
  als die al vastlag) of het nieuwe `to` zonder `from`; nooit geen van beide,
  nooit een mengsel.
- **Duurzaam na `sync(to)`.** De rename zelf verandert alleen de boom in RAM;
  de barrière daarna legt de data van het bestand en de nieuwe naam samen
  vast. Eén sync volstaat; wie de bron eerst wil teruglezen van de schijf,
  synct hem vóór de rename.
- **De vervangen blokken** komen pas vrij na die commit, zoals bij remove: tot
  dan wijst de boom op schijf er nog naar.
- **Geen open handvatten.** Calls gaan op naam; een rename begint pas als er
  geen enkele call in de lucht is (zoals remove en truncate) en elke call
  erna ziet de nieuwe naam. Een lees die al liep, krijgt het oude bestand heel.
- **Geen herhaling** na een verloren antwoord: de aanroeper leest af of `from`
  nog bestaat.

De hosttests (`kern/src/hopfs.rs`, `kern/src/rpc/tests.rs`) knippen de stroom
na elke schrijf tussen de rename en het einde van zijn commit en mounten koud.

## Een verloren bevestiging

De client herhaalt een verloren bevestiging niet. Zonder antwoord kan de
barrière tóch op schijf staan: SQLite/Replica moet dan zijn eigen journal-
en herstelprotocol volgen. Een oude kernel weigert het nieuwe opnummer.
Deze API vervangt geen exclusieve database-eigenaar, persistent volume of
veilig parkeren van de SQLite-C-stack tijdens async I/O.

Hosttests gebruiken een devicecache waarvan alleen `flush` de duurzame kopie
bijwerkt. Ze toetsen koude remount na schrijven, overschrijven met dezelfde
maat, verkleinen en journalverwijdering; iedere foutfase van commit (de
schijf blijft bij de vorige generatie); generatie-/padweigeringen en geen
automatische retry.

De volledige proef is `python3 tools/qemu-test-sync.py`. Hij start uitsluitend
een tijdelijke QEMU-schijf, plaatst `apps/syncprobe` via Hop met een eigen
volume, schrijft en synct een journal en 8192 databasebytes, verwijdert het
journal met een directorybarrière en stopt QEMU met SIGKILL. De volgende boot
moet hetzelfde volume lezen, de bytes controleren en het journal missen.
De console en checks komen in `target/qemu-sync/`. Dit is een virtio-toets;
het vervangt geen power-cut-proef met de fysieke NVMe-controller.
