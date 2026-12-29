# bdking

Ricomprime e ricostruisce Blu-ray e DVD **già in chiaro** verso BD-25, BD-9,
BD-5, MKV e MP4, e crea Blu-ray da masterizzare a partire da file MKV. Scritto in Rust, con interfaccia grafica (egui), per Windows,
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
- [x] Da un file MKV a una ISO Blu-ray, con conversione di ciò che il disco non accetta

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

## Audio e sottotitoli all'avvio

Nella tabella delle tracce la colonna "All'avvio" indica l'audio con cui parte il
film. Senza una scelta, bdking usa la prima traccia nella lingua preferita delle
impostazioni. Quella traccia diventa la prima del disco e il disco la imposta
all'avvio, così non decide la lingua del lettore.

La stessa colonna ha una casella per i sottotitoli: se ne può spuntare uno solo, o
nessuno per partire senza. In un MKV quelli forzati nella lingua dell'audio sono già
spuntati. Non vale per la copia del disco completo, dove decidono i menu originali.

## Disco completo con menu

In questa modalità ogni file del disco viene copiato com'è. Fanno eccezione i
clip da cui si tolgono tracce: bdking ne salta i pacchetti, senza rimontare il
video, e aggiorna gli indici (CLPI) e le playlist (MPLS). I menu scelgono audio e
sottotitoli per numero, quindi la numerazione non cambia mai: una traccia audio
tolta punta a una tenuta, una di sottotitoli resta ma è vuota.

I dischi 3D si possono copiare solo interi e come cartella BDMV.

## Da MKV a Blu-ray

Si apre un file MKV e si ottiene un disco che parte subito con il film, senza
menu, con i capitoli del file (o uno ogni 10 minuti). bdking converte solo
quello che serve:

- **Video:** copiato com'è se codec, misura, cadenza e livello sono da Blu-ray.
  Altrimenti diventa H.264 a 1080p (o 720p), oppure H.265 per 4K e HDR, con le bande nere al
  posto dei bordi tagliati.
- **Audio:** Dolby Digital, DTS e TrueHD restano com'erano. Al TrueHD bdking
  aggiunge la parte Dolby Digital che il Blu-ray richiede e che negli MKV manca.
  AAC, FLAC, Opus e simili diventano Dolby Digital. Il Dolby Digital Plus si
  converte di norma, perché molti lettori non lo leggono da solo; si può togliere
  la spunta.
- **Sottotitoli:** i PGS si copiano. SRT, ASS e WebVTT vengono disegnati come
  immagini, senza gli stili dell'ASS. I VobSub dei DVD non sono supportati.

I video in Dolby Vision profilo 5 vengono rifiutati: non hanno una base HDR10 e
su disco avrebbero i colori sbagliati.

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
