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

Fase 1 iniziale:

- [x] Lettura di playlist (MPLS) e clip (CLPI), scelta del titolo principale
- [x] Selezione di tracce audio e sottotitoli
- [x] Calcolo del bitrate per BD-25, BD-9, BD-5, BD-50
- [x] Ricerca degli strumenti inclusi nell'installer
- [ ] Codifica con x264/x265 tramite FFmpeg
- [ ] Mux verso BDMV (tsMuxeR) e MKV (mkvmerge)
- [ ] Encoder GPU, coda di lavori, conversione audio HD (fase 2)

## Struttura

| Cartella | Contenuto |
| --- | --- |
| `crates/bdr-formats` | Parser MPLS, CLPI e analisi della cartella BDMV |
| `crates/bdr-plan` | Calcolo del bitrate per un supporto di dimensione fissa |
| `crates/bdr-tools` | Ricerca degli strumenti esterni inclusi |
| `app` | Interfaccia grafica egui |
| `packaging` | Elenco strumenti e script che li scarica per l'installer |

## Compilare

```sh
cargo test --workspace
cargo run -p bdking
```

Su Linux la finestra di scelta cartella usa il portale XDG del desktop
(`xdg-desktop-portal`), presente nelle distribuzioni moderne.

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
