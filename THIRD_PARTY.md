# Software di terze parti incluso negli installer

bdking è distribuito con licenza GPL-3.0-or-later. Gli installer includono,
nella cartella `tools/`, i seguenti programmi, che bdking avvia come processi
separati. Ognuno resta coperto dalla propria licenza.

| Programma | Licenza | Codice sorgente |
| --- | --- | --- |
| FFmpeg e FFprobe (build con libx264 e libx265) | GPL-3.0 | https://ffmpeg.org/download.html#get-sources |
| MKVToolNix (mkvmerge) | GPL-2.0 | https://codeberg.org/mbunkus/mkvtoolnix |
| tsMuxeR | Apache-2.0 | https://github.com/justdan96/tsMuxer |
| NVEncC (solo Windows) | MIT | https://github.com/rigaya/NVEnc |
| QSVEncC (solo Windows) | MIT | https://github.com/rigaya/QSVEnc |
| VCEEncC (solo Windows) | MIT | https://github.com/rigaya/VCEEnc |

Le versioni esatte incluse in ogni release sono indicate nelle note della
release su GitHub. Su richiesta forniamo il codice sorgente corrispondente dei
programmi GPL per almeno tre anni dalla release.
