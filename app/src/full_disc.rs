//! Modalità "disco completo": si tiene tutto, menu compresi, e per ogni playlist
//! si scelgono le tracce audio e i sottotitoli da togliere.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};

use bdr_formats::disc::{Disc, Title};
use bdr_formats::edit::{ClipEdit, DiscEditor, Removed};
use bdr_formats::ts::{self, PidSizes, Progress, ScanMode};
use bdr_formats::Codec;
use bdr_job::full_disc::Contents;
use bdr_plan::fit::{FitReport, Verdict};
use bdr_plan::Target;
use eframe::egui;

use crate::settings::{self, Settings};
use crate::{fmt_duration, space_bar, App};

/// Blocchi da 1 MB letti in tutto per stimare il peso delle tracce del disco.
const SAMPLES: u64 = 2000;

struct Loaded {
    editor: DiscEditor,
    sizes: BTreeMap<String, PidSizes>,
    total_bytes: u64,
}

type LoadResult = Arc<Mutex<Option<Result<Loaded, String>>>>;

pub(crate) struct FullDisc {
    progress: Arc<Progress>,
    result: LoadResult,
    loaded: Option<Loaded>,
    error: Option<String>,
    removed: Removed,
    /// Modifiche che verranno fatte davvero, ricalcolate a ogni scelta.
    edits: BTreeMap<String, ClipEdit>,
    /// Tracce tolte per playlist, solo dove ce ne sono.
    removed_count: BTreeMap<String, usize>,
}

impl Drop for FullDisc {
    fn drop(&mut self) {
        self.progress.cancel.store(true, Ordering::Relaxed);
    }
}

/// Traccia di una playlist, sommata su tutti i suoi clip.
struct Row {
    pid: u16,
    codec: Codec,
    language: Option<String>,
    bytes: u64,
    keep: bool,
    editable: bool,
}

fn load(disc: &Disc, progress: &Progress) -> Result<Loaded, String> {
    let editor = DiscEditor::load(&disc.root).map_err(|e| e.to_string())?;
    let contents = Contents::read(&disc.root).map_err(|e| e.to_string())?;
    let total_bytes = contents.total_bytes();
    let streams: Vec<_> = contents
        .files
        .iter()
        .filter_map(|f| {
            let name = f.path.strip_prefix("BDMV/STREAM/")?;
            let clip = bdr_formats::edit::stem_if(name, "m2ts")?;
            // Più campioni ai clip grandi, almeno qualcuno a tutti.
            let samples = (SAMPLES * f.size / total_bytes.max(1)).max(4) as u32;
            Some((clip, f, ScanMode::Sampled { samples }))
        })
        .collect();
    let planned = streams
        .iter()
        .map(|(_, f, mode)| ts::planned_read(f.size, *mode))
        .sum();
    progress.total.store(planned, Ordering::Relaxed);
    let mut sizes = BTreeMap::new();
    for (clip, f, mode) in streams {
        let s = ts::scan_file(&f.source, mode, progress).map_err(|e| e.to_string())?;
        sizes.insert(clip, s);
    }
    Ok(Loaded {
        editor,
        sizes,
        total_bytes,
    })
}

impl FullDisc {
    /// Legge il disco in un thread.
    pub(crate) fn load(disc: &Disc, removed: Removed) -> Self {
        let progress = Arc::new(Progress::default());
        let result: LoadResult = Arc::new(Mutex::new(None));
        let (p, r, disc) = (Arc::clone(&progress), Arc::clone(&result), disc.clone());
        std::thread::spawn(move || {
            let res = load(&disc, &p);
            *r.lock().unwrap() = Some(res);
        });
        Self {
            progress,
            result,
            loaded: None,
            error: None,
            removed,
            edits: BTreeMap::new(),
            removed_count: BTreeMap::new(),
        }
    }

    /// Raccoglie il risultato della lettura; `true` se è ancora in corso.
    pub(crate) fn poll(&mut self) -> bool {
        if self.loaded.is_some() || self.error.is_some() {
            return false;
        }
        match self.result.lock().unwrap().take() {
            Some(Ok(l)) => self.loaded = Some(l),
            Some(Err(e)) => self.error = Some(e),
            None => return true,
        }
        self.refresh();
        false
    }

    pub(crate) fn is_ready(&self) -> bool {
        self.loaded.is_some()
    }

    pub(crate) fn removed(&self) -> &Removed {
        &self.removed
    }

    pub(crate) fn edited_clips(&self) -> usize {
        self.edits.len()
    }

    fn refresh(&mut self) {
        self.removed.retain(|_, pids| !pids.is_empty());
        if let Some(l) = &self.loaded {
            self.edits = l.editor.edits(&self.removed);
            let mut count = BTreeMap::new();
            for (name, p) in &l.editor.playlists {
                let pids: BTreeSet<u16> = p
                    .clips()
                    .iter()
                    .filter_map(|c| self.removed.get(c))
                    .flatten()
                    .copied()
                    .collect();
                let n = pids
                    .into_iter()
                    .filter(|pid| {
                        let clips = l.editor.editable_clips(name, *pid);
                        !clips.is_empty() && clips.iter().all(|c| self.is_removed(c, *pid))
                    })
                    .count();
                if n > 0 {
                    count.insert(name.clone(), n);
                }
            }
            self.removed_count = count;
        }
    }

    /// Byte tolti dalle modifiche.
    fn saved_bytes(&self) -> u64 {
        let Some(l) = &self.loaded else { return 0 };
        self.edits
            .iter()
            .filter_map(|(clip, e)| {
                let s = l.sizes.get(clip)?;
                Some(e.removed_pids().map(|p| s.get(p)).sum::<u64>())
            })
            .sum()
    }

    /// Dimensione stimata della copia.
    pub(crate) fn output_bytes(&self) -> u64 {
        self.loaded
            .as_ref()
            .map_or(0, |l| l.total_bytes.saturating_sub(self.saved_bytes()))
    }

    /// Spazio diviso per tipo di traccia, per la barra grafica.
    fn report(&self, target: Target, reserve_percent: f64) -> Option<FitReport> {
        let l = self.loaded.as_ref()?;
        let (mut video, mut audio, mut subs) = (0, 0, 0);
        for (clip, sizes) in &l.sizes {
            let Some(f) = l.editor.clips.get(clip) else {
                continue;
            };
            let gone: BTreeSet<u16> = self
                .edits
                .get(clip)
                .map(|e| e.removed_pids().collect())
                .unwrap_or_default();
            for s in f.streams.iter().filter(|s| !gone.contains(&s.pid)) {
                let bytes = sizes.get(s.pid);
                match s.codec() {
                    c if c.is_video() => video += bytes,
                    c if c.is_audio() => audio += bytes,
                    Codec::PresentationGraphics => subs += bytes,
                    _ => {}
                }
            }
        }
        let output = self.output_bytes();
        let capacity = target.capacity_bytes();
        let usable = (capacity as f64 * (1.0 - reserve_percent / 100.0)) as u64;
        Some(FitReport {
            capacity_bytes: capacity,
            usable_bytes: usable,
            original_bytes: l.total_bytes,
            remux_bytes: output,
            video_bytes: video,
            audio_bytes: audio,
            subtitle_bytes: subs,
            other_bytes: output.saturating_sub(video + audio + subs),
            removed_bytes: l.total_bytes - output,
            verdict: if output <= usable {
                Verdict::Fits {
                    free_bytes: usable - output,
                }
            } else {
                Verdict::Impossible
            },
        })
    }

    fn is_removed(&self, clip: &str, pid: u16) -> bool {
        self.removed.get(clip).is_some_and(|s| s.contains(&pid))
    }

    fn set(&mut self, clip: &str, pid: u16, keep: bool) {
        let s = self.removed.entry(clip.to_string()).or_default();
        if keep {
            s.remove(&pid);
        } else {
            s.insert(pid);
        }
    }

    fn rows(&self, title: &Title) -> Vec<Row> {
        let Some(l) = &self.loaded else {
            return Vec::new();
        };
        let mut rows: Vec<Row> = Vec::new();
        let streams = |f: fn(&bdr_formats::mpls::StreamTable) -> &Vec<_>| {
            title.playlist.items.iter().flat_map(move |i| f(&i.streams))
        };
        for s in streams(|t| &t.audio).chain(streams(|t| &t.subtitles)) {
            let Some(pid) = s.pid else { continue };
            if rows.iter().any(|r| r.pid == pid) {
                continue;
            }
            let clips = l.editor.editable_clips(&title.name, pid);
            rows.push(Row {
                pid,
                codec: s.codec,
                language: s.language.clone(),
                bytes: l
                    .editor
                    .playlists
                    .get(&title.name)
                    .into_iter()
                    .flat_map(|p| p.clips())
                    .filter_map(|c| l.sizes.get(c))
                    .map(|z| z.get(pid))
                    .sum(),
                keep: clips.is_empty() || clips.iter().any(|c| !self.is_removed(c, pid)),
                editable: !clips.is_empty(),
            });
        }
        rows
    }

    fn set_track(&mut self, title: &Title, pid: u16, keep: bool) {
        let clips: Vec<String> = self
            .loaded
            .as_ref()
            .map(|l| l.editor.editable_clips(&title.name, pid))
            .unwrap_or_default()
            .into_iter()
            .map(String::from)
            .collect();
        for c in clips {
            self.set(&c, pid, keep);
        }
    }

    /// Tiene solo le lingue delle impostazioni. Un clip usato da più playlist segue
    /// la prima dell'elenco che lo usa: il film viene prima delle playlist esca.
    fn apply_languages<'a>(&mut self, titles: impl Iterator<Item = &'a Title>, s: &Settings) {
        let Some(l) = &self.loaded else { return };
        let mut decided = BTreeSet::new();
        let mut changes = Vec::new();
        for t in titles {
            let Some(p) = l.editor.playlists.get(&t.name) else {
                continue;
            };
            let clips: Vec<&str> = p
                .clips()
                .iter()
                .map(String::as_str)
                .filter(|c| !decided.contains(c))
                .collect();
            if clips.is_empty() {
                continue;
            }
            let rows = self.rows(t);
            let (audio, subs): (Vec<&Row>, Vec<&Row>) =
                rows.iter().partition(|r| r.codec.is_audio());
            for (rows, langs, first, one) in [
                (
                    audio,
                    &s.audio_langs,
                    s.keep_original_audio,
                    s.one_audio_per_lang,
                ),
                (subs, &s.sub_langs, false, s.one_sub_per_lang),
            ] {
                let names: Vec<_> = rows.iter().map(|r| r.language.clone()).collect();
                let mut keep = settings::pick_tracks(&names, langs, first, one);
                // Senza nessuna lingua voluta resta la prima traccia audio.
                if rows.first().is_some_and(|r| r.codec.is_audio()) && !keep.contains(&true) {
                    keep[0] = true;
                }
                for (r, k) in rows.iter().zip(keep) {
                    let editable = l.editor.editable_clips(&t.name, r.pid);
                    for c in clips.iter().filter(|c| editable.contains(c)) {
                        changes.push((c.to_string(), r.pid, k));
                    }
                }
            }
            decided.extend(clips);
        }
        for (c, pid, keep) in changes {
            self.set(&c, pid, keep);
        }
        self.refresh();
    }
}

fn verdict(ui: &mut egui::Ui, r: &FitReport, label: &str) {
    let (color, title, detail) = if r.remux_bytes <= r.usable_bytes {
        (
            space_bar::OK,
            format!("Il disco completo entra in {label}"),
            format!(
                "Menu ed extra compresi, video identico all'originale. Restano liberi {}.",
                space_bar::gb(r.usable_bytes - r.remux_bytes)
            ),
        )
    } else {
        (
            space_bar::WARN,
            format!("Non entra in {label}: {} di troppo", space_bar::gb(r.remux_bytes - r.usable_bytes)),
            "Togli altre tracce o scegli un disco più grande. In questa modalità il video non viene \
             ricodificato. Puoi creare comunque la copia, per esempio per tenerla sul computer."
                .to_string(),
        )
    };
    egui::Frame::new()
        .fill(color.gamma_multiply(0.18))
        .stroke(egui::Stroke::new(1.5_f32, color))
        .corner_radius(6.0)
        .inner_margin(10.0)
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.label(egui::RichText::new(title).size(18.0).strong().color(color));
            ui.label(detail);
        });
}

impl App {
    pub(crate) fn full_disc_tab(&mut self, ui: &mut egui::Ui) {
        let target = self.target();
        let (Some(disc), Some(full)) = (&self.disc, &mut self.full) else {
            return;
        };
        if let Some(e) = &full.error {
            ui.colored_label(space_bar::BAD, format!("Lettura non riuscita: {e}"));
            return;
        }
        let Some(report) = full.report(target, self.settings.reserve_percent) else {
            let done = full.progress.done.load(Ordering::Relaxed) as f32;
            let total = full.progress.total.load(Ordering::Relaxed).max(1) as f32;
            ui.label("Leggo tutte le playlist e misuro le tracce del disco…");
            ui.add(egui::ProgressBar::new(done / total).show_percentage());
            return;
        };

        let before = self.selected_title;
        egui::ScrollArea::vertical()
            .id_salt("full_disc")
            .auto_shrink([false, false])
            .show(ui, |ui| {
                verdict(ui, &report, &target.label());
                ui.add_space(6.0);
                space_bar::show(ui, &report, &target.label());
                if full.loaded.as_ref().is_some_and(|l| l.editor.is_3d) {
                    ui.colored_label(
                        space_bar::WARN,
                        "Disco 3D: si può copiare solo intero e come cartella BDMV, senza togliere tracce.",
                    );
                }
                ui.separator();

                ui.horizontal(|ui| {
                    ui.heading("Playlist");
                    ui.checkbox(
                        &mut self.show_all_titles,
                        "Mostra anche menu, trailer ed extra",
                    );
                });
                let mut clicked = None;
                egui::ScrollArea::vertical()
                    .id_salt("full_titles")
                    .max_height(150.0)
                    .show(ui, |ui| {
                        egui::Grid::new("full_titles_grid")
                            .striped(true)
                            .num_columns(5)
                            .show(ui, |ui| {
                                for h in ["Playlist", "Durata", "Audio", "Sottotitoli", "Tracce tolte"] {
                                    ui.strong(h);
                                }
                                ui.end_row();
                                for (i, t) in disc.titles.iter().enumerate() {
                                    let selected = i == self.selected_title;
                                    if !self.show_all_titles && !t.is_candidate() && !selected {
                                        continue;
                                    }
                                    let star = if i == 0 && t.is_candidate() { "★ " } else { "" };
                                    if ui
                                        .selectable_label(selected, format!("{star}{}", t.name))
                                        .clicked()
                                    {
                                        clicked = Some(i);
                                    }
                                    ui.label(fmt_duration(t.playlist.duration_secs()));
                                    ui.label(t.audio_languages.join(", "));
                                    ui.label(t.subtitle_count.to_string());
                                    ui.label(
                                        full.removed_count
                                            .get(&t.name)
                                            .map(usize::to_string)
                                            .unwrap_or_default(),
                                    );
                                    ui.end_row();
                                }
                            });
                    });
                if let Some(i) = clicked {
                    self.selected_title = i;
                    self.measured = None;
                    self.tracks.clear();
                }
                ui.separator();
                let Some(title) = disc.titles.get(self.selected_title) else {
                    return;
                };
                ui.heading(format!("Tracce di {}", title.name));
                let shared = full
                    .loaded
                    .as_ref()
                    .map_or(0, |l| l.editor.shared_with(&title.name));
                if shared > 0 {
                    let who = if shared == 1 {
                        "Un'altra playlist usa".to_string()
                    } else {
                        format!("Altre {shared} playlist usano")
                    };
                    ui.label(format!(
                        "{who} gli stessi file video: le tracce che togli qui spariscono anche da lì."
                    ));
                }
                ui.horizontal_wrapped(|ui| {
                    if ui.button("Solo le mie lingue, in questa playlist").clicked() {
                        full.apply_languages(std::iter::once(title), &self.settings);
                    }
                    if ui.button("Solo le mie lingue, in tutto il disco").clicked() {
                        full.apply_languages(disc.titles.iter(), &self.settings);
                    }
                    if ui
                        .add_enabled(!full.removed.is_empty(), egui::Button::new("Ripristina tutto"))
                        .clicked()
                    {
                        full.removed.clear();
                        full.refresh();
                    }
                });
                let rows = full.rows(title);
                let audio_left = rows
                    .iter()
                    .filter(|r| r.keep && r.codec.is_audio())
                    .count();
                let mut change = None;
                egui::Grid::new("full_tracks_grid")
                    .striped(true)
                    .num_columns(5)
                    .show(ui, |ui| {
                        for h in ["Tieni", "Tipo", "Lingua", "Formato", "Spazio"] {
                            ui.strong(h);
                        }
                        ui.end_row();
                        for r in &rows {
                            let last_audio = r.codec.is_audio() && r.keep && audio_left == 1;
                            let mut keep = r.keep;
                            let resp = ui.add_enabled(
                                r.editable && !last_audio,
                                egui::Checkbox::without_text(&mut keep),
                            );
                            if resp.changed() {
                                change = Some((r.pid, keep));
                            }
                            resp.on_disabled_hover_text(if last_audio {
                                "Serve almeno una traccia audio."
                            } else {
                                "Questa traccia è usata dai menu o dal disco in un modo che non si può modificare."
                            });
                            let (kind, color) = if r.codec.is_audio() {
                                ("Audio", space_bar::AUDIO)
                            } else {
                                ("Sottotitoli", space_bar::SUBS)
                            };
                            ui.colored_label(color, kind);
                            let lang = r.language.as_deref().unwrap_or("");
                            ui.label(lang).on_hover_text(settings::lang_name(lang));
                            ui.label(r.codec.name());
                            ui.label(space_bar::gb(r.bytes));
                            ui.end_row();
                        }
                    });
                if let Some((pid, keep)) = change {
                    full.set_track(title, pid, keep);
                    full.refresh();
                }
                ui.add_space(6.0);
                ui.label(
                    "Il menu del disco resta com'è, quindi elenca ancora le lingue tolte: se ne scegli una \
                     senti l'audio di una lingua tenuta, e i sottotitoli tolti non compaiono.",
                );
            });
        if self.selected_title != before {
            self.build_tracks(None);
        }
    }
}
