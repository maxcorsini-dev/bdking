//! bdking: interfaccia grafica.
//!
//! Stato attuale (fase 1 iniziale): apre una cartella Blu-ray in chiaro, mostra
//! titoli e tracce, permette di scegliere cosa tenere e calcola il bitrate per
//! il supporto scelto. La codifica arriva nei prossimi passi della fase 1.

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::path::PathBuf;

use bdr_formats::disc::Disc;
use bdr_formats::mpls::Stream;
use bdr_formats::Codec;
use bdr_plan::{plan, PlanInput, Target};
use bdr_tools::Found;
use eframe::egui;

fn main() -> eframe::Result {
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("bdking")
            .with_inner_size([960.0, 680.0])
            .with_min_inner_size([720.0, 480.0]),
        ..Default::default()
    };
    eframe::run_native("bdking", options, Box::new(|_cc| Ok(Box::new(App::new()))))
}

struct App {
    tools: Vec<Found>,
    disc: Option<Disc>,
    error: Option<String>,
    selected_title: usize,
    keep_audio: Vec<bool>,
    keep_subs: Vec<bool>,
    convert_hd_audio: bool,
    target: Target,
    reserve_percent: f64,
}

impl App {
    fn new() -> Self {
        Self {
            tools: bdr_tools::inventory(),
            disc: None,
            error: None,
            selected_title: 0,
            keep_audio: Vec::new(),
            keep_subs: Vec::new(),
            convert_hd_audio: true,
            target: Target::Bd25,
            reserve_percent: 2.0,
        }
    }

    fn open(&mut self, path: PathBuf) {
        match Disc::open(&path) {
            Ok(disc) if disc.titles.is_empty() => {
                self.error = Some(format!("Nessuna playlist trovata in {}", path.display()));
                self.disc = None;
            }
            Ok(disc) => {
                let main = disc.main_title().map(|m| m.name.clone());
                self.selected_title = disc
                    .titles
                    .iter()
                    .position(|t| Some(&t.name) == main.as_ref())
                    .unwrap_or(0);
                self.disc = Some(disc);
                self.error = None;
                self.reset_tracks();
            }
            Err(e) => {
                self.error = Some(format!("Impossibile leggere {}: {e}", path.display()));
                self.disc = None;
            }
        }
    }

    fn reset_tracks(&mut self) {
        let (audio, subs) = self
            .current_streams()
            .map(|(a, s)| (a.len(), s.len()))
            .unwrap_or_default();
        // Di default teniamo tutte le tracce in italiano, più la prima audio.
        let streams = self
            .current_streams()
            .map(|(a, s)| (a.to_vec(), s.to_vec()));
        self.keep_audio = vec![false; audio];
        self.keep_subs = vec![false; subs];
        if let Some((a, s)) = streams {
            for (i, st) in a.iter().enumerate() {
                self.keep_audio[i] = i == 0 || st.language.as_deref() == Some("ita");
            }
            for (i, st) in s.iter().enumerate() {
                self.keep_subs[i] = st.language.as_deref() == Some("ita");
            }
        }
    }

    fn current_streams(&self) -> Option<(&[Stream], &[Stream])> {
        let t = self.disc.as_ref()?.titles.get(self.selected_title)?;
        let s = t.playlist.streams()?;
        Some((&s.audio, &s.subtitles))
    }

    fn audio_kbps(&self, codec: Codec) -> u32 {
        if codec.is_hd_audio() && self.convert_hd_audio {
            return 640; // conversione in Dolby Digital 5.1
        }
        match codec {
            Codec::TrueHd | Codec::DtsHdMa | Codec::Lpcm => 4_000,
            Codec::DtsHdHra | Codec::Dts => 1_536,
            Codec::Eac3 => 1_024,
            Codec::Ac3 => 640,
            _ => 448,
        }
    }
}

fn fmt_duration(secs: f64) -> String {
    let s = secs.round() as u64;
    format!("{}:{:02}:{:02}", s / 3600, (s / 60) % 60, s % 60)
}

fn fmt_gb(bytes: u64) -> String {
    if bytes == 0 {
        "-".into()
    } else {
        format!("{:.2} GB", bytes as f64 / 1e9)
    }
}

impl eframe::App for App {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        egui::TopBottomPanel::top("top").show(ctx, |ui| {
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                ui.heading("bdking");
                ui.separator();
                if ui.button("Apri cartella Blu-ray…").clicked() {
                    if let Some(path) = rfd::FileDialog::new().pick_folder() {
                        self.open(path);
                    }
                }
                if let Some(d) = &self.disc {
                    ui.label(d.root.display().to_string());
                }
            });
            let missing = bdr_tools::missing_required(&self.tools);
            if !missing.is_empty() {
                let names: Vec<_> = missing.iter().map(|t| t.binary()).collect();
                ui.colored_label(
                    egui::Color32::from_rgb(200, 60, 60),
                    format!("Installazione incompleta, mancano: {}", names.join(", ")),
                );
            }
            ui.label(
                egui::RichText::new("bdking lavora solo su dischi non protetti o già in chiaro.")
                    .small()
                    .weak(),
            );
            ui.add_space(4.0);
        });

        egui::SidePanel::right("plan")
            .min_width(280.0)
            .show(ctx, |ui| {
                ui.heading("Destinazione");
                egui::ComboBox::from_id_salt("target")
                    .selected_text(self.target.label())
                    .show_ui(ui, |ui| {
                        for t in Target::PRESETS {
                            ui.selectable_value(&mut self.target, t, t.label());
                        }
                    });
                ui.add(
                    egui::Slider::new(&mut self.reserve_percent, 0.0..=10.0).text("% di margine"),
                );
                ui.checkbox(
                    &mut self.convert_hd_audio,
                    "Converti audio HD in Dolby Digital 640k",
                );
                ui.separator();

                let streams = self
                    .current_streams()
                    .map(|(a, s)| (a.to_vec(), s.to_vec()));
                let title = self
                    .disc
                    .as_ref()
                    .and_then(|d| d.titles.get(self.selected_title));
                match (title, streams) {
                    (Some(t), Some((audio, _))) => {
                        let audio_kbps = audio
                            .iter()
                            .zip(&self.keep_audio)
                            .filter(|(_, k)| **k)
                            .map(|(s, _)| self.audio_kbps(s.codec))
                            .collect();
                        let input = PlanInput {
                            target: self.target,
                            duration_secs: t.playlist.duration_secs(),
                            audio_kbps,
                            subtitle_tracks: self.keep_subs.iter().filter(|k| **k).count() as u32,
                            reserve_fraction: self.reserve_percent / 100.0,
                        };
                        match plan(&input) {
                            Ok(p) => {
                                let real = bdr_plan::clamp_to_spec(p.video_kbps);
                                ui.label(
                                    egui::RichText::new(format!("Video: {real} kbit/s")).heading(),
                                );
                                if real < p.video_kbps {
                                    ui.label("Limitato al massimo dello standard Blu-ray.");
                                }
                                ui.label(format!("Audio: {} kbit/s", p.audio_kbps_total));
                                ui.label(format!("Spazio utile: {}", fmt_gb(p.usable_bytes)));
                                if let Some(w) = p.warning {
                                    ui.colored_label(egui::Color32::from_rgb(210, 140, 30), w);
                                }
                            }
                            Err(e) => {
                                ui.colored_label(
                                    egui::Color32::from_rgb(200, 60, 60),
                                    e.to_string(),
                                );
                            }
                        }
                    }
                    _ => {
                        ui.label("Apri una cartella per calcolare il bitrate.");
                    }
                }
                ui.separator();
                ui.add_enabled(false, egui::Button::new("Avvia"))
                    .on_disabled_hover_text("La codifica arriva nel prossimo passo della fase 1.");

                ui.separator();
                ui.collapsing("Strumenti installati", |ui| {
                    for f in &self.tools {
                        let state = match &f.path {
                            Some(p) => p.display().to_string(),
                            None if f.tool.is_gpu_encoder() => "non presente (facoltativo)".into(),
                            None => "MANCANTE".into(),
                        };
                        ui.label(format!("{}: {state}", f.tool.binary()));
                    }
                });
            });

        egui::CentralPanel::default().show(ctx, |ui| {
            if let Some(e) = &self.error {
                ui.colored_label(egui::Color32::from_rgb(200, 60, 60), e);
            }
            let Some(disc) = &self.disc else {
                ui.centered_and_justified(|ui| {
                    ui.label("Apri una cartella che contiene BDMV per iniziare.");
                });
                return;
            };

            ui.heading("Titoli");
            let mut clicked = None;
            egui::ScrollArea::vertical()
                .id_salt("titles")
                .max_height(220.0)
                .show(ui, |ui| {
                    egui::Grid::new("titles_grid")
                        .striped(true)
                        .num_columns(5)
                        .show(ui, |ui| {
                            ui.strong("Playlist");
                            ui.strong("Durata");
                            ui.strong("Capitoli");
                            ui.strong("Clip");
                            ui.strong("Dimensione");
                            ui.end_row();
                            for (i, t) in disc.titles.iter().enumerate() {
                                let is_main =
                                    disc.main_title().map(|m| m.name == t.name).unwrap_or(false);
                                let label = if is_main {
                                    format!("{} (principale)", t.name)
                                } else {
                                    t.name.clone()
                                };
                                if ui
                                    .selectable_label(i == self.selected_title, label)
                                    .clicked()
                                {
                                    clicked = Some(i);
                                }
                                ui.label(fmt_duration(t.playlist.duration_secs()));
                                ui.label(t.playlist.chapters().to_string());
                                ui.label(t.playlist.items.len().to_string());
                                ui.label(fmt_gb(t.size_bytes));
                                ui.end_row();
                            }
                        });
                });
            if let Some(i) = clicked {
                self.selected_title = i;
                self.reset_tracks();
            }

            ui.separator();
            ui.heading("Tracce");
            let Some((audio, subs)) = self
                .current_streams()
                .map(|(a, s)| (a.to_vec(), s.to_vec()))
            else {
                return;
            };
            if let Some(v) = self
                .disc
                .as_ref()
                .and_then(|d| d.titles.get(self.selected_title))
                .and_then(|t| t.playlist.streams())
                .and_then(|s| s.video.first())
            {
                ui.label(format!("Video: {}", v.codec.name()));
            }
            egui::ScrollArea::vertical()
                .id_salt("tracks")
                .show(ui, |ui| {
                    ui.label(egui::RichText::new("Audio").strong());
                    for (i, s) in audio.iter().enumerate() {
                        let lang = s.language.as_deref().unwrap_or("?");
                        let mut text = format!("{lang}  {}", s.codec.name());
                        if s.codec.is_hd_audio() && self.convert_hd_audio {
                            text.push_str("  → Dolby Digital 640k");
                        }
                        ui.checkbox(&mut self.keep_audio[i], text);
                    }
                    ui.add_space(6.0);
                    ui.label(egui::RichText::new("Sottotitoli").strong());
                    if subs.is_empty() {
                        ui.label("Nessuno");
                    }
                    for (i, s) in subs.iter().enumerate() {
                        let lang = s.language.as_deref().unwrap_or("?");
                        ui.checkbox(
                            &mut self.keep_subs[i],
                            format!("{lang}  {}", s.codec.name()),
                        );
                    }
                });
        });
    }
}
