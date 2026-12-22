# bdking

Ricomprime e ricostruisce Blu-ray e DVD **già in chiaro** verso BD-25, BD-9,
BD-5, MKV e MP4. Scritto in Rust, con interfaccia grafica (egui), per Windows,
Linux e macOS. L'installer include già tutti gli strumenti necessari
(FFmpeg, mkvmerge, tsMuxeR e, su Windows, gli encoder GPU NVEncC, QSVEncC,
VCEEncC).

Ispirato alle funzioni di BD-Rebuilder e al convertitore di DVDFab, ma scritto
da zero: nessun codice di quei programmi è stato decompilato o riusato.

## Cosa bdking non fa

bdking **non** rimuove protezioni anticopia (AACS, BD+, CSS, Cinavia) e non
include né scarica strumenti per farlo. In Italia e nell'UE aggirare queste
protezioni è vietato (L. 633/1941, art. 102-quater e 171-ter). Le richieste
in questo senso verranno chiuse.

## Stato

- [x] Lettura di playlist (MPLS) e clip (CLPI), scelta del titolo principale
- [x] UHD 4K (HEVC, HDR10, layer Dolby Vision riconosciuto come secondo flusso video)
- [x] Misura dello spazio di ogni traccia leggendo i file M2TS (stima rapida o precisa)
- [x] Barra grafica "entra / non entra" e verdetto: copia diretta o ricodifica
- [x] Suggerimenti: tenere solo italiano + lingua originale, convertire l'audio HD
- [x] Copia diretta verso BDMV o ISO (tsMuxeR, anche UHD) e MKV (FFmpeg)
- [x] Ricodifica video: x265 10 bit con HDR10 per UHD, x264 compatibile Blu-ray per 1080p
- [x] Esecuzione dei lavori con avanzamento, registro e annullamento
- [ ] Prova su dischi reali (fase 0) e taratura delle opzioni degli encoder
- [ ] Encoder GPU (NVEncC, QSVEncC, VCEEncC), coda di lavori (fase 2)
- [x] Copia del disco completo con i menu, togliendo audio e sottotitoli playlist per playlist
- [ ] Ricodifica del video dentro il disco completo

## Struttura

| Cartella | Contenuto |
| --- | --- |
| `crates/bdr-formats` | Parser MPLS, CLPI, misura per traccia dei file M2TS, analisi della cartella BDMV, rimozione di tracce dai clip |
| `crates/bdr-udf` | Scrittura di immagini ISO UDF 2.50 da un disco completo |
| `crates/bdr-plan` | Calcolo "entra o no" e del bitrate per un supporto di dimensione fissa |
| `crates/bdr-tools` | Ricerca degli strumenti esterni inclusi |
| `crates/bdr-job` | Comandi di copia diretta, ricodifica e mux, esecuzione con avanzamento |
| `app` | Interfaccia grafica egui |
| `packaging` | Elenco strumenti e script che li scarica per l'installer |

## Compilare

```sh
cargo test --workspace
cargo run -p bdking
```

Su Linux la finestra di scelta cartella usa il portale XDG del desktop
(`xdg-desktop-portal`), presente nelle distribuzioni moderne.

## Disco completo con menu

In questa modalità ogni file del disco viene copiato com'è. Fanno eccezione i
clip da cui si tolgono tracce: bdking ne salta i pacchetti, senza rimontare il
video, e aggiorna gli indici (CLPI) e le playlist (MPLS). I menu scelgono audio e
sottotitoli per numero, quindi la numerazione non cambia mai: una traccia audio
tolta punta a una tenuta, una di sottotitoli resta ma è vuota.

I dischi 3D si possono copiare solo interi e come cartella BDMV.

## Creare gli installer

```sh
python packaging/fetch-tools.py --platform windows   # oppure linux, macos
# copia packaging/tools-cache/<piattaforma> in packaging/tools-cache/current
cargo install cargo-packager --locked
cargo packager --release --formats nsis              # dmg su macOS, deb/appimage su Linux
```

La CI (`.github/workflows/package.yml`) fa tutto questo da sola per le tre
piattaforme.

## Licenza

GPL-3.0-or-later. Vedi `LICENSE` e `THIRD_PARTY.md`.
