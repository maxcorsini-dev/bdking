//! Pannelli dell'interfaccia: menu, percorsi, schede Disco/Registro/Coda,
//! barre di avanzamento e finestra Impostazioni.

use std::sync::atomic::Ordering;

use bdr_formats::ts::ScanMode;
use bdr_job::Output;
use bdr_plan::fit::{fit, keep_only_languages, FitReport, TrackKind, Verdict};
use bdr_plan::Target;
use eframe::egui;

use crate::settings::{
    self, EncoderChoice, Mode, Settings, StartSubtitle, LANGUAGES, PRIORITY_LABELS, QUALITY_LABELS,
};
use crate::{fmt_duration, mkv, space_bar, system, App, QueueStatus, Tab};

const TARGETS: [Target; 5] = [
    Target::Bd100,
    Target::Bd50,
    Target::Bd25,
    Target::Bd9,
    Target::Bd5,
];

fn target_menu(ui: &mut egui::Ui, s: &mut Settings) {
    for t in TARGETS {
        if ui
            .radio(s.target == t, format!("Disco {}", t.label()))
            .clicked()
        {
            s.target = t;
            ui.close_menu();
        }
    }
    let custom = matches!(s.target, Target::Custom { .. });
    if ui
        .radio(
            custom,
            format!("Dimensione personalizzata ({} MB)", s.custom_mb),
        )
        .clicked()
    {
        s.target = s.custom_target();
        ui.close_menu();
    }
}

/// `mkv_ok`: si può salvare in MKV (non dal disco completo né da un altro MKV).
fn output_menu(ui: &mut egui::Ui, s: &mut Settings, mkv_ok: bool) {
    for (o, l) in [
        (Output::Iso, "Immagine ISO da masterizzare"),
        (Output::BdmvFolder, "Cartella BDMV"),
        (Output::Mkv, "File MKV (solo copia diretta)"),
    ] {
        let ok = o != Output::Mkv || mkv_ok;
        if ui
            .add_enabled(ok, egui::RadioButton::new(s.output == o, l))
            .clicked()
        {
            s.output = o;
            ui.close_menu();
        }
    }
}

fn encoder_menu(ui: &mut egui::Ui, s: &mut Settings, tools: &[bdr_tools::Found]) {
    for e in EncoderChoice::ALL {
        let installed = e
            .tool()
            .is_none_or(|t| tools.iter().any(|f| f.tool == t && f.path.is_some()));
        let label = if installed {
            e.label().to_string()
        } else {
            format!("{} (non installato)", e.label())
        };
        if ui.radio(s.encoder == e, label).clicked() {
            s.encoder = e;
            ui.close_menu();
        }
    }
}

fn encoding_menu(ui: &mut egui::Ui, s: &mut Settings) {
    ui.label(egui::RichText::new("Priorità").weak());
    for (p, l) in PRIORITY_LABELS {
        if ui.radio(s.priority == p, l).clicked() {
            s.priority = p;
        }
    }
    ui.separator();
    ui.label(egui::RichText::new("Qualità").weak());
    for (i, l) in QUALITY_LABELS.iter().enumerate() {
        if ui.radio(usize::from(s.quality) == i, *l).clicked() {
            s.quality = i as u8;
        }
    }
    ui.separator();
    if ui
        .radio(s.two_pass, "Due passate (dimensione più precisa)")
        .clicked()
    {
        s.two_pass = true;
    }
    if ui.radio(!s.two_pass, "Una passata (più veloce)").clicked() {
        s.two_pass = false;
    }
}

impl App {
    pub(crate) fn menu_bar(&mut self, ctx: &egui::Context) {
        egui::TopBottomPanel::top("menu").show(ctx, |ui| {
            egui::menu::bar(ui, |ui| {
                ui.menu_button("File", |ui| {
                    if ui.button("Apri disco…").clicked() {
                        ui.close_menu();
                        if let Some(p) = rfd::FileDialog::new()
                            .set_title("Cartella del Blu-ray (quella che contiene BDMV)")
                            .pick_folder()
                        {
                            self.open(p);
                        }
                    }
                    if ui.button("Crea un Blu-ray da un file MKV…").clicked() {
                        ui.close_menu();
                        if let Some(p) = mkv::pick_file() {
                            self.open(p);
                        }
                    }
                    if ui.button("Apri progetto…").clicked() {
                        ui.close_menu();
                        if let Some(p) = rfd::FileDialog::new()
                            .add_filter("Progetto bdking", &["bdking"])
                            .pick_file()
                        {
                            self.open_project(&p);
                        }
                    }
                    if ui
                        .add_enabled(
                            self.disc.is_some() || self.mkv.is_some(),
                            egui::Button::new("Salva progetto…"),
                        )
                        .clicked()
                    {
                        ui.close_menu();
                        self.save_project();
                    }
                    ui.separator();
                    ui.checkbox(
                        &mut self.settings.save_log,
                        "Salva il registro accanto al risultato",
                    );
                    ui.checkbox(&mut self.shutdown_after, "Spegni il computer a fine lavoro");
                    ui.separator();
                    if ui.button("Apri il file delle impostazioni").clicked() {
                        ui.close_menu();
                        let _ = self.settings.save();
                        if let Some(p) = Settings::path() {
                            if let Err(e) = system::open_text(&p) {
                                self.error =
                                    Some(format!("Impossibile aprire {}: {e}", p.display()));
                            }
                        }
                    }
                    if ui.button("Masterizza un'immagine ISO…").clicked() {
                        ui.close_menu();
                        if let Some(p) = rfd::FileDialog::new()
                            .add_filter("Immagine ISO", &["iso"])
                            .pick_file()
                        {
                            if let Err(e) = system::burn_iso(&p) {
                                self.error = Some(format!("Masterizzazione non avviata: {e}"));
                            }
                        }
                    }
                    ui.separator();
                    if ui.button("Svuota la coda").clicked() {
                        ui.close_menu();
                        self.queue.retain(|q| q.status == QueueStatus::Running);
                        self.running = self
                            .queue
                            .iter()
                            .position(|q| q.status == QueueStatus::Running);
                    }
                    ui.separator();
                    if ui.button("Esci").clicked() {
                        ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                    }
                });
                ui.menu_button("Modalità", |ui| {
                    self.mode_choice(ui);
                    ui.separator();
                    if ui
                        .add_enabled(
                            self.disc.is_some(),
                            egui::Button::new("Scegli un'altra playlist…"),
                        )
                        .clicked()
                    {
                        self.show_all_titles = true;
                        self.tab = Tab::Disc;
                        ui.close_menu();
                    }
                });
                let mkv_ok = self.mkv.is_none() && self.mode() == Mode::Movie;
                ui.menu_button("Impostazioni", |ui| {
                    ui.menu_button("Codificatore", |ui| {
                        encoder_menu(ui, &mut self.settings, &self.tools)
                    });
                    ui.menu_button("Destinazione", |ui| target_menu(ui, &mut self.settings));
                    ui.menu_button("Formato di uscita", |ui| {
                        output_menu(ui, &mut self.settings, mkv_ok)
                    });
                    ui.menu_button("Ricodifica", |ui| encoding_menu(ui, &mut self.settings));
                    ui.separator();
                    if ui.button("Impostazioni…").clicked() {
                        self.settings_draft = Some(self.settings.clone());
                        ui.close_menu();
                    }
                });
                ui.menu_button("Aiuto", |ui| {
                    if ui.button("Guida rapida").clicked() {
                        self.show_guide = true;
                        ui.close_menu();
                    }
                    if ui.button("Informazioni su bdking").clicked() {
                        self.show_about = true;
                        ui.close_menu();
                    }
                });
            });
        });

        egui::TopBottomPanel::top("paths").show(ctx, |ui| {
            ui.add_space(4.0);
            let field_w = (ui.available_width() - 260.0).max(200.0);
            egui::Grid::new("paths_grid").num_columns(3).show(ui, |ui| {
                ui.label("Sorgente:");
                let src = match (&self.mkv, &self.disc) {
                    (Some(m), _) => m.info.path.display().to_string(),
                    (None, Some(d)) => crate::disc_folder(&d.root).display().to_string(),
                    (None, None) => String::new(),
                };
                ui.add_sized(
                    [field_w, 20.0],
                    egui::TextEdit::singleline(&mut src.as_str()),
                );
                ui.horizontal(|ui| {
                    if ui.button("Disco…").clicked() {
                        if let Some(p) = rfd::FileDialog::new().pick_folder() {
                            self.open(p);
                        }
                    }
                    if ui.button("File MKV…").clicked() {
                        if let Some(p) = mkv::pick_file() {
                            self.open(p);
                        }
                    }
                });
                ui.end_row();
                ui.label("Cartella di lavoro:");
                let wd = self
                    .settings
                    .work_dir
                    .as_ref()
                    .map(|p| p.display().to_string())
                    .unwrap_or_else(|| "accanto al risultato".into());
                ui.add_sized(
                    [field_w, 20.0],
                    egui::TextEdit::singleline(&mut wd.as_str()),
                );
                ui.horizontal(|ui| {
                    if ui.button("Sfoglia…").clicked() {
                        if let Some(p) = rfd::FileDialog::new()
                            .set_title("Cartella per i file temporanei")
                            .pick_folder()
                        {
                            self.settings.work_dir = Some(p);
                        }
                    }
                    if self.settings.work_dir.is_some()
                        && ui
                            .small_button("✖")
                            .on_hover_text("Usa la cartella del risultato")
                            .clicked()
                    {
                        self.settings.work_dir = None;
                    }
                });
                ui.end_row();
            });
            let missing = bdr_tools::missing_required(&self.tools);
            if !missing.is_empty() {
                let names: Vec<_> = missing.iter().map(|t| t.binary()).collect();
                ui.colored_label(
                    space_bar::BAD,
                    format!("Installazione incompleta, mancano: {}", names.join(", ")),
                );
            }
            ui.add_space(4.0);
        });
    }

    /// Scelta tra solo film e disco completo.
    fn mode_choice(&mut self, ui: &mut egui::Ui) {
        for (m, label) in [
            (Mode::Movie, "Solo il film"),
            (Mode::FullDisc, "Disco completo con menu"),
        ] {
            // Un MKV non ha menu da copiare.
            let ok = m == Mode::Movie || self.mkv.is_none();
            let radio = egui::RadioButton::new(self.mode() == m, label);
            if ui.add_enabled(ok, radio).clicked() && self.mkv.is_none() {
                self.set_mode(m);
                ui.close_menu();
            }
        }
    }

    pub(crate) fn bottom_panel(&mut self, ctx: &egui::Context, report: Option<&FitReport>) {
        egui::TopBottomPanel::bottom("progress").show(ctx, |ui| {
            ui.add_space(6.0);
            let snap = self.running.and(self.job.as_ref()).map(|j| j.snapshot());
            let waiting = self
                .queue
                .iter()
                .filter(|q| q.status == QueueStatus::Waiting)
                .count();
            let total_jobs = self
                .queue
                .iter()
                .filter(|q| q.status != QueueStatus::Cancelled)
                .count()
                .max(1);
            let done_jobs = self
                .queue
                .iter()
                .filter(|q| q.status == QueueStatus::Done)
                .count();
            egui::Grid::new("bars").num_columns(2).show(ui, |ui| {
                let (label, step) = match &snap {
                    Some(s) => (
                        format!(
                            "Passo {} di {}: {}",
                            s.step_index + 1,
                            s.step_count,
                            s.step_label
                        ),
                        s.step_fraction as f32,
                    ),
                    None => ("Passo corrente".into(), 0.0),
                };
                ui.label("Passo corrente:");
                ui.add(
                    egui::ProgressBar::new(step)
                        .show_percentage()
                        .text(format!("{label}  {:.1}%", step * 100.0)),
                );
                ui.end_row();
                let overall = match &snap {
                    Some(s) => (done_jobs as f64 + s.overall) / total_jobs as f64,
                    None if done_jobs > 0 && waiting == 0 => 1.0,
                    None => 0.0,
                };
                if let Some(s) = &snap {
                    let mut parts = Vec::new();
                    if let Some(f) = s.fps {
                        parts.push(format!("{f:.1} fps"));
                    }
                    parts.push(format!("trascorso {}", fmt_duration(s.step_elapsed_secs)));
                    if let Some(r) = s.step_remaining_secs {
                        parts.push(format!("mancano circa {}", fmt_duration(r)));
                    }
                    ui.label("");
                    ui.label(egui::RichText::new(parts.join("   ·   ")).strong());
                    ui.end_row();
                }
                ui.label("Totale:");
                ui.add(egui::ProgressBar::new(overall as f32).show_percentage());
                ui.end_row();
                if let Some(s) = &snap {
                    let mut txt = format!("trascorso {}", fmt_duration(s.job_elapsed_secs));
                    if let Some(r) = s.job_remaining_secs {
                        txt.push_str(&format!(
                            "   ·   fine prevista tra circa {}",
                            fmt_duration(r)
                        ));
                        if waiting > 0 {
                            txt.push_str(&format!(" (più {waiting} lavori in coda)"));
                        }
                    }
                    ui.label("");
                    ui.label(egui::RichText::new(txt).strong());
                    ui.end_row();
                }
            });
            if let Some(n) = &self.notice {
                ui.colored_label(space_bar::OK, n);
            }
            ui.add_space(4.0);
            ui.horizontal(|ui| {
                let full_mode = self.mode() == Mode::FullDisc;
                let verdict = report.map(|r| &r.verdict);
                let needs_reencode = match (&self.mkv, report) {
                    (Some(_), Some(r)) => self.mkv_reencode(r).is_some(),
                    _ => matches!(verdict, Some(Verdict::NeedsReencode { .. })),
                };
                let ready = if full_mode {
                    self.full.as_ref().is_some_and(|f| f.is_ready())
                } else {
                    verdict.is_some_and(|v| *v != Verdict::Impossible)
                        && !self.mkv.as_ref().is_some_and(|m| m.is_blocked())
                        && bdr_tools::missing_required(&self.tools).is_empty()
                        && !(self.settings.output == Output::Mkv && needs_reencode)
                };
                let busy = self.running.is_some();
                let label = if full_mode {
                    "Avvia copia completa"
                } else if needs_reencode {
                    "Avvia ricodifica"
                } else {
                    "Avvia copia diretta"
                };
                if ui
                    .add_enabled(
                        ready && !busy,
                        egui::Button::new(egui::RichText::new(label).size(17.0))
                            .min_size(egui::vec2(220.0, 34.0)),
                    )
                    .clicked()
                    && self.enqueue(report)
                {
                    self.start_queue();
                }
                if ui
                    .add_enabled(
                        ready,
                        egui::Button::new("Aggiungi alla coda").min_size(egui::vec2(0.0, 34.0)),
                    )
                    .clicked()
                    && self.enqueue(report)
                {
                    self.notice = Some("Aggiunto alla coda.".into());
                }
                if waiting > 0
                    && !busy
                    && ui
                        .add(
                            egui::Button::new(format!("Avvia la coda ({waiting})"))
                                .min_size(egui::vec2(0.0, 34.0)),
                        )
                        .clicked()
                {
                    self.start_queue();
                }
                if busy
                    && ui
                        .add(egui::Button::new("Annulla").min_size(egui::vec2(0.0, 34.0)))
                        .clicked()
                {
                    self.cancel_current();
                }
                if self.shutdown_after {
                    ui.colored_label(space_bar::WARN, "Il computer si spegnerà a fine lavoro.");
                }
            });
            ui.add_space(6.0);
        });
    }

    fn enqueue(&mut self, report: Option<&FitReport>) -> bool {
        match (self.mode(), report) {
            (Mode::FullDisc, _) => self.enqueue_full_disc(),
            (Mode::Movie, Some(r)) => self.enqueue_current(r),
            (Mode::Movie, None) => false,
        }
    }

    pub(crate) fn side_panel(&mut self, ctx: &egui::Context) {
        egui::SidePanel::right("options")
            .min_width(270.0)
            .show(ctx, |ui| {
                ui.heading("Cosa copiare");
                self.mode_choice(ui);
                ui.separator();
                let mode = self.mode();
                let mkv_ok = self.mkv.is_none() && mode == Mode::Movie;
                let s = &mut self.settings;
                ui.heading("Destinazione");
                egui::ComboBox::from_id_salt("target")
                    .selected_text(s.target.label())
                    .show_ui(ui, |ui| target_menu(ui, s));
                if matches!(s.target, Target::Custom { .. }) {
                    ui.add(
                        egui::DragValue::new(&mut s.custom_mb)
                            .range(1000..=200_000)
                            .suffix(" MB"),
                    );
                    s.target = s.custom_target();
                }
                ui.add(egui::Slider::new(&mut s.reserve_percent, 0.0..=8.0).text("% di margine"));
                ui.separator();
                ui.label("Formato di uscita");
                output_menu(ui, s, mkv_ok);
                ui.separator();
                if mode == Mode::Movie {
                    ui.label("Se serve ricodificare");
                    egui::ComboBox::from_id_salt("encoder")
                        .selected_text(s.encoder.label())
                        .width(240.0)
                        .show_ui(ui, |ui| encoder_menu(ui, s, &self.tools));
                    egui::ComboBox::from_id_salt("quality")
                        .selected_text(format!(
                            "Qualità: {}",
                            QUALITY_LABELS[usize::from(s.quality.min(4))]
                        ))
                        .width(240.0)
                        .show_ui(ui, |ui| {
                            for (i, l) in QUALITY_LABELS.iter().enumerate() {
                                ui.selectable_value(&mut s.quality, i as u8, *l);
                            }
                        });
                    ui.checkbox(&mut s.two_pass, "Due passate (dimensione più precisa)");
                    ui.separator();
                }
                if ui.button("Altre impostazioni…").clicked() {
                    self.settings_draft = Some(self.settings.clone());
                }
                ui.add_space(8.0);
                ui.collapsing("Strumenti installati", |ui| {
                    for f in &self.tools {
                        let state = match &f.path {
                            Some(p) => p.display().to_string(),
                            None if !f.tool.required() => "non presente (facoltativo)".into(),
                            None => "MANCANTE".into(),
                        };
                        ui.label(
                            egui::RichText::new(format!("{}: {state}", f.tool.binary())).small(),
                        );
                    }
                });
                ui.add_space(8.0);
                ui.label(
                    egui::RichText::new(
                        "bdking lavora solo su dischi non protetti o già in chiaro.",
                    )
                    .small()
                    .weak(),
                );
            });
    }

    pub(crate) fn central_panel(&mut self, ctx: &egui::Context, report: Option<&FitReport>) {
        egui::CentralPanel::default().show(ctx, |ui| {
            ui.horizontal(|ui| {
                ui.selectable_value(
                    &mut self.tab,
                    Tab::Disc,
                    egui::RichText::new("Disco").size(15.0),
                );
                ui.selectable_value(
                    &mut self.tab,
                    Tab::Log,
                    egui::RichText::new("Registro").size(15.0),
                );
                let n = self.queue.len();
                let q = if n > 0 {
                    format!("Coda ({n})")
                } else {
                    "Coda".into()
                };
                ui.selectable_value(&mut self.tab, Tab::Queue, egui::RichText::new(q).size(15.0));
            });
            ui.separator();
            if let Some(e) = self.error.clone() {
                ui.horizontal(|ui| {
                    ui.colored_label(space_bar::BAD, e);
                    if ui.small_button("✖").clicked() {
                        self.error = None;
                    }
                });
            }
            match self.tab {
                Tab::Disc => self.disc_tab(ui, report),
                Tab::Log => self.log_tab(ui),
                Tab::Queue => self.queue_tab(ui),
            }
        });
    }

    fn log_tab(&mut self, ui: &mut egui::Ui) {
        let mut lines = self.log.clone();
        if let (Some(_), Some(j)) = (self.running, &self.job) {
            lines.extend(j.log_all());
        }
        ui.horizontal(|ui| {
            if ui.button("Salva il registro…").clicked() {
                if let Some(p) = rfd::FileDialog::new()
                    .add_filter("Testo", &["txt"])
                    .set_file_name("registro-bdking.txt")
                    .save_file()
                {
                    if let Err(e) = std::fs::write(&p, lines.join("\n")) {
                        self.error = Some(e.to_string());
                    }
                }
            }
            if ui.button("Copia").clicked() {
                ui.ctx().copy_text(lines.join("\n"));
            }
            if ui.button("Pulisci").clicked() {
                self.log.clear();
            }
        });
        egui::ScrollArea::both()
            .stick_to_bottom(true)
            .auto_shrink([false, false])
            .show(ui, |ui| {
                if lines.is_empty() {
                    ui.label(
                        egui::RichText::new("Qui compaiono i comandi eseguiti e i loro messaggi.")
                            .weak(),
                    );
                }
                for l in lines.iter().rev().take(3000).rev() {
                    ui.label(egui::RichText::new(l).monospace().small());
                }
            });
    }

    fn queue_tab(&mut self, ui: &mut egui::Ui) {
        if self.queue.is_empty() {
            ui.label(
                "La coda è vuota. Prepara un disco e premi \"Aggiungi alla coda\": puoi metterne in fila \
                 quanti vuoi e lasciarli lavorare uno dopo l'altro.",
            );
            return;
        }
        let mut remove = None;
        let mut up = None;
        let mut retry = None;
        egui::ScrollArea::vertical().show(ui, |ui| {
            egui::Grid::new("queue_grid")
                .striped(true)
                .num_columns(5)
                .show(ui, |ui| {
                    ui.strong("");
                    ui.strong("Disco");
                    ui.strong("Lavoro");
                    ui.strong("Stato");
                    ui.strong("");
                    ui.end_row();
                    for (i, q) in self.queue.iter().enumerate() {
                        ui.label(format!("{}.", i + 1));
                        ui.label(&q.name)
                            .on_hover_text(q.out_path.display().to_string());
                        ui.label(&q.detail);
                        match &q.status {
                            QueueStatus::Waiting => ui.label("In attesa"),
                            QueueStatus::Running => {
                                let pct = self
                                    .job
                                    .as_ref()
                                    .map(|j| j.snapshot().overall * 100.0)
                                    .unwrap_or(0.0);
                                ui.colored_label(space_bar::WARN, format!("In corso, {pct:.1}%"))
                            }
                            QueueStatus::Done => ui.colored_label(space_bar::OK, "Completato"),
                            QueueStatus::Cancelled => ui.label("Annullato"),
                            QueueStatus::Failed(e) => {
                                ui.colored_label(space_bar::BAD, "Errore").on_hover_text(e)
                            }
                        };
                        ui.horizontal(|ui| {
                            if q.status != QueueStatus::Running {
                                if ui.small_button("Togli").clicked() {
                                    remove = Some(i);
                                }
                                if i > 0
                                    && q.status == QueueStatus::Waiting
                                    && ui.small_button("▲").clicked()
                                {
                                    up = Some(i);
                                }
                            }
                            if q.status == QueueStatus::Done {
                                if let Some(dir) = q.out_path.parent() {
                                    if ui.small_button("Apri cartella").clicked() {
                                        let _ = system::open_folder(dir);
                                    }
                                }
                                if q.out_path.extension().is_some_and(|e| e == "iso")
                                    && ui.small_button("Masterizza").clicked()
                                {
                                    let _ = system::burn_iso(&q.out_path);
                                }
                            }
                            if matches!(q.status, QueueStatus::Failed(_) | QueueStatus::Cancelled)
                                && ui.small_button("Riprova").clicked()
                            {
                                retry = Some(i);
                            }
                        });
                        ui.end_row();
                    }
                });
        });
        if let Some(i) = remove {
            self.queue.remove(i);
            if let Some(r) = self.running {
                if r > i {
                    self.running = Some(r - 1);
                }
            }
        }
        if let Some(i) = retry {
            self.queue[i].status = QueueStatus::Waiting;
        }
        if let Some(u) = up {
            if self.running != Some(u) && self.running != Some(u - 1) {
                self.queue.swap(u, u - 1);
            }
        }
    }

    fn disc_tab(&mut self, ui: &mut egui::Ui, report: Option<&FitReport>) {
        if self.mkv.is_some() {
            self.mkv_tab(ui, report);
            return;
        }
        if self.settings.mode == Mode::FullDisc && self.disc.is_some() {
            self.full_disc_tab(ui);
            return;
        }
        let Some(disc) = &self.disc else {
            ui.add_space(40.0);
            ui.vertical_centered(|ui| {
                ui.label(
                    egui::RichText::new(
                        "Apri la cartella di un Blu-ray in chiaro o un file MKV per iniziare.",
                    )
                    .size(16.0),
                );
                ui.add_space(8.0);
                if ui
                    .button(egui::RichText::new("Apri disco…").size(16.0))
                    .clicked()
                {
                    if let Some(p) = rfd::FileDialog::new().pick_folder() {
                        self.open(p);
                    }
                }
                ui.add_space(4.0);
                if ui
                    .button(egui::RichText::new("Crea un Blu-ray da un MKV…").size(16.0))
                    .clicked()
                {
                    if let Some(p) = mkv::pick_file() {
                        self.open(p);
                    }
                }
            });
            return;
        };

        let mut clicked = None;
        let candidates = disc.titles.iter().filter(|t| t.is_candidate()).count();
        egui::CollapsingHeader::new(format!(
            "Scegli il titolo: {candidates} possibili film su {} playlist",
            disc.titles.len()
        ))
        .default_open(true)
        .show(ui, |ui| {
            if candidates > 1 {
                ui.label(
                    egui::RichText::new(
                        "Molti dischi contengono playlist \"esca\". Quella con ★ è la più probabile: \
                         se le lingue o la durata non tornano, scegline un'altra.",
                    )
                    .small()
                    .weak(),
                );
            }
            ui.checkbox(&mut self.show_all_titles, "Mostra anche menu, trailer ed extra");
            egui::ScrollArea::vertical().id_salt("titles").max_height(170.0).show(ui, |ui| {
                egui::Grid::new("titles_grid").striped(true).num_columns(6).show(ui, |ui| {
                    ui.strong("Playlist");
                    ui.strong("Durata");
                    ui.strong("Pezzi");
                    ui.strong("Spazio");
                    ui.strong("Audio");
                    ui.strong("Sottotitoli");
                    ui.end_row();
                    for (i, t) in disc.titles.iter().enumerate() {
                        if !self.show_all_titles && !t.is_candidate() && i != self.selected_title {
                            continue;
                        }
                        let star = if i == 0 && t.is_candidate() { "★ " } else { "" };
                        if ui
                            .selectable_label(i == self.selected_title, format!("{star}{}", t.name))
                            .clicked()
                        {
                            clicked = Some(i);
                        }
                        ui.label(fmt_duration(t.playlist.duration_secs()));
                        let pieces = t.playlist.items.len().to_string();
                        if t.repeats_clips {
                            ui.label(pieces + " (ripete clip)")
                                .on_hover_text("Lo stesso clip compare più volte: tipico delle playlist esca.");
                        } else {
                            ui.label(pieces);
                        }
                        ui.label(space_bar::gb(t.size_bytes));
                        ui.label(t.audio_languages.join(", "));
                        ui.label(t.subtitle_count.to_string());
                        ui.end_row();
                    }
                });
            });
        });
        if let Some(i) = clicked {
            self.select_title(i);
        }

        ui.add_space(6.0);
        if let Some(a) = &self.analysis {
            let done = a.progress.done.load(Ordering::Relaxed) as f32;
            let total = a.progress.total.load(Ordering::Relaxed).max(1) as f32;
            ui.label("Misuro lo spazio occupato da ogni traccia…");
            ui.add(egui::ProgressBar::new(done / total).show_percentage());
        } else if let Some(r) = report {
            let label = self.target().label();
            space_bar::verdict(ui, r, &label);
            ui.add_space(8.0);
            space_bar::show(ui, r, &label);
            ui.horizontal(|ui| {
                if let Some((_, ScanMode::Sampled { .. })) = &self.measured {
                    ui.label(
                        egui::RichText::new("Stima rapida su campioni del disco.")
                            .small()
                            .weak(),
                    );
                    if ui.small_button("Misura precisa").clicked() {
                        self.start_analysis(ScanMode::Full);
                    }
                } else {
                    ui.label(egui::RichText::new("Misura precisa.").small().weak());
                }
            });
            self.suggestions(ui, r);
        }
        self.track_list(ui, report);
    }

    /// Tabella delle tracce, con la scelta di cosa tenere e convertire.
    pub(crate) fn track_list(&mut self, ui: &mut egui::Ui, report: Option<&FitReport>) {
        ui.separator();
        ui.heading("Tracce");
        let total = report.map(|r| r.original_bytes).unwrap_or(0).max(1);
        let kbps = self.settings.ac3_kbps;
        let default_audio = self.default_audio();
        let start_subtitle = self.start_subtitle();
        let mut chosen = None;
        let mut chosen_subtitle = None;
        egui::ScrollArea::vertical()
            .id_salt("tracks")
            .show(ui, |ui| {
                egui::Grid::new("tracks_grid")
                    .striped(true)
                    .num_columns(7)
                    .show(ui, |ui| {
                        ui.strong("Tieni");
                        ui.strong("All'avvio");
                        ui.strong("Tipo");
                        ui.strong("Lingua");
                        ui.strong("Formato");
                        ui.strong("Spazio");
                        ui.strong("Opzioni");
                        ui.end_row();
                        for t in &mut self.tracks {
                            let hd = t.codec.is_some_and(|c| c.is_hd_audio());
                            let tr = &mut t.track;
                            let fixed = tr.kind == TrackKind::Video
                                || (tr.kind == TrackKind::Other && tr.pid == 0);
                            ui.add_enabled(!fixed, egui::Checkbox::without_text(&mut tr.keep));
                            if tr.kind == TrackKind::Audio {
                                let on = default_audio == Some(tr.pid);
                                let radio = egui::RadioButton::new(on, "");
                                if ui
                                    .add_enabled(tr.keep, radio)
                                    .on_hover_text("Il film parte con questa traccia audio.")
                                    .clicked()
                                {
                                    chosen = Some(tr.pid);
                                }
                            } else if tr.kind == TrackKind::Subtitle {
                                // Casella e non pulsante: si può anche non sceglierne.
                                let mut on = start_subtitle == Some(tr.pid);
                                let check = egui::Checkbox::without_text(&mut on);
                                if ui
                                    .add_enabled(tr.keep, check)
                                    .on_hover_text(
                                        "Il film parte con questi sottotitoli visibili. \
                                         Senza nessuna spunta parte senza sottotitoli.",
                                    )
                                    .changed()
                                {
                                    chosen_subtitle = Some(if on {
                                        StartSubtitle::Track(tr.pid)
                                    } else {
                                        StartSubtitle::Off
                                    });
                                }
                            } else {
                                ui.label("");
                            }
                            let (kind, color) = match tr.kind {
                                TrackKind::Video | TrackKind::ExtraVideo => {
                                    ("Video", space_bar::VIDEO)
                                }
                                TrackKind::Audio => ("Audio", space_bar::AUDIO),
                                TrackKind::Subtitle => ("Sottotitoli", space_bar::SUBS),
                                TrackKind::Other => ("Altro", space_bar::OTHER),
                            };
                            ui.colored_label(color, kind);
                            match tr.language.as_deref() {
                                Some(l) => ui.label(l).on_hover_text(settings::lang_name(l)),
                                None => ui.label(""),
                            };
                            ui.label(&tr.label);
                            if tr.bytes > 0 {
                                ui.label(format!(
                                    "{} ({:.0}%)",
                                    space_bar::gb(tr.bytes),
                                    tr.bytes as f64 * 100.0 / total as f64
                                ));
                            } else {
                                ui.label("…");
                            }
                            if t.ac3_kbps.is_some() {
                                mkv::conversion_option(ui, t);
                            } else if tr.kind == TrackKind::Audio && hd {
                                let mut conv = tr.convert_kbps.is_some();
                                let cb = egui::Checkbox::new(
                                    &mut conv,
                                    format!("Converti in Dolby Digital {kbps}k"),
                                );
                                if ui.add_enabled(tr.keep, cb).changed() {
                                    tr.convert_kbps = conv.then_some(kbps);
                                }
                            } else {
                                ui.label("");
                            }
                            ui.end_row();
                        }
                    });
            });
        if chosen.is_some() {
            self.default_audio = chosen;
        }
        if let Some(s) = chosen_subtitle {
            self.start_subtitle = s;
        }
    }

    /// Suggerimenti per rientrare nel disco: lingue preferite e audio HD in Dolby Digital.
    pub(crate) fn suggestions(&mut self, ui: &mut egui::Ui, r: &FitReport) {
        let Some(input) = self.fit_input() else {
            return;
        };
        let langs: Vec<String> = self.settings.audio_langs.clone();
        let lang_refs: Vec<&str> = langs.iter().map(String::as_str).collect();
        let only = fit(&keep_only_languages(&input, &lang_refs));
        if only.remux_bytes + r.remux_bytes / 200 < r.remux_bytes {
            let names: Vec<&str> = langs.iter().map(|l| settings::lang_name(l)).collect();
            let fits_now = matches!(only.verdict, Verdict::Fits { .. });
            let msg = format!(
                "Tenendo solo {} e la lingua originale risparmi {}{}",
                names.join(", ").to_lowercase(),
                space_bar::gb(r.remux_bytes - only.remux_bytes),
                if fits_now {
                    ": così entra senza ricodifica."
                } else {
                    "."
                }
            );
            ui.horizontal(|ui| {
                ui.label(msg);
                if ui.button("Applica").clicked() {
                    self.apply_languages(&lang_refs);
                }
            });
        }
        let kbps = self.settings.ac3_kbps;
        let mut converted = input.clone();
        for (t, ui_t) in converted.tracks.iter_mut().zip(&self.tracks) {
            if t.keep && t.convert_kbps.is_none() && ui_t.codec.is_some_and(|c| c.is_hd_audio()) {
                t.convert_kbps = Some(kbps);
            }
        }
        let conv = fit(&converted);
        if conv.remux_bytes + r.remux_bytes / 200 < r.remux_bytes {
            let fits_now = matches!(conv.verdict, Verdict::Fits { .. });
            let msg = format!(
                "Convertendo l'audio HD tenuto in Dolby Digital {kbps}k risparmi {}{}",
                space_bar::gb(r.remux_bytes - conv.remux_bytes),
                if fits_now {
                    ": così entra senza ricodifica."
                } else {
                    "."
                }
            );
            ui.horizontal(|ui| {
                ui.label(msg);
                if ui.button("Applica").clicked() {
                    for (ui_t, t) in self.tracks.iter_mut().zip(&converted.tracks) {
                        ui_t.track.convert_kbps = t.convert_kbps;
                    }
                }
            });
        }
    }

    pub(crate) fn windows(&mut self, ctx: &egui::Context) {
        if let Some(mut draft) = self.settings_draft.take() {
            let mut keep_open = true;
            let mut discard = false;
            let mut save = false;
            egui::Window::new("Impostazioni")
                .collapsible(false)
                .resizable(true)
                .default_width(760.0)
                .open(&mut keep_open)
                .show(ctx, |ui| {
                    settings_form(ui, &mut draft, &self.disc_languages());
                    ui.separator();
                    ui.horizontal(|ui| {
                        if ui
                            .button(egui::RichText::new("Salva le modifiche").size(15.0))
                            .clicked()
                        {
                            save = true;
                        }
                        if ui.button("Esci senza salvare").clicked() {
                            discard = true;
                        }
                        if ui.button("Ripristina i valori iniziali").clicked() {
                            draft = Settings::default();
                        }
                    });
                });
            if save {
                let langs_changed = draft.audio_langs != self.settings.audio_langs
                    || draft.sub_langs != self.settings.sub_langs
                    || draft.one_audio_per_lang != self.settings.one_audio_per_lang
                    || draft.one_sub_per_lang != self.settings.one_sub_per_lang
                    || draft.keep_original_audio != self.settings.keep_original_audio;
                self.settings = draft;
                if langs_changed && self.mkv.is_some() {
                    self.tracks.clear();
                    self.build_mkv_tracks();
                } else if langs_changed && self.disc.is_some() {
                    // Riapplica le lingue alle tracce del titolo aperto.
                    let measured = self.measured.take();
                    self.tracks.clear();
                    self.build_tracks(measured.as_ref().map(|(a, _)| a));
                    self.measured = measured;
                }
            } else if keep_open && !discard {
                self.settings_draft = Some(draft);
            }
        }

        egui::Window::new("Informazioni su bdking")
            .open(&mut self.show_about)
            .collapsible(false)
            .resizable(false)
            .show(ctx, |ui| {
                ui.heading(format!("bdking {}", env!("CARGO_PKG_VERSION")));
                ui.label("Ricompressione di Blu-ray e Blu-ray UHD in chiaro verso BD-50, BD-25, BD-9, BD-5 e MKV, e creazione di Blu-ray da file MKV.");
                ui.label("Software libero, licenza GPL-3.0 o successiva.");
                ui.hyperlink_to("Codice sorgente", "https://github.com/maxcorsini-dev/bdking");
                ui.add_space(6.0);
                ui.label(
                    "Usa FFmpeg, tsMuxeR, MKVToolNix e, se presenti, NVEncC, QSVEncC e VCEEncC. \
                     bdking non rimuove protezioni anticopia.",
                );
            });

        egui::Window::new("Guida rapida")
            .open(&mut self.show_guide)
            .collapsible(false)
            .default_width(520.0)
            .show(ctx, |ui| {
                for (n, t) in [
                    ("1.", "File > Apri disco: scegli la cartella del Blu-ray in chiaro (quella che contiene BDMV)."),
                    ("2.", "Controlla il titolo con ★ nell'elenco: durata e lingue devono essere quelle del film. Se no, scegline un altro."),
                    ("3.", "Scegli la destinazione a destra (BD-50, BD-25…). La barra dice se basta una copia diretta o se serve ricodificare."),
                    ("4.", "Togli le tracce che non ti servono o usa i suggerimenti \"Applica\" per rientrare senza ricodifica."),
                    ("5.", "Premi Avvia, oppure Aggiungi alla coda per preparare più dischi e lanciarli tutti insieme."),
                    ("6.", "Per tenere anche i menu scegli \"Disco completo con menu\": poi, playlist per playlist, togli la spunta alle tracce che non vuoi."),
                    ("7.", "Per creare un Blu-ray da un MKV: File > Crea un Blu-ray da un file MKV. bdking converte solo quello che il disco non accetta e prepara la ISO; a lavoro finito premi Masterizza nella scheda Coda."),
                    ("8.", "In Impostazioni > Impostazioni… scegli una volta per tutte le lingue da tenere, il codificatore e le altre opzioni."),
                ] {
                    ui.horizontal_wrapped(|ui| {
                        ui.strong(n);
                        ui.label(t);
                    });
                }
            });
    }

    /// Lingue presenti nel disco aperto, per mostrarle in cima agli elenchi.
    fn disc_languages(&self) -> Vec<String> {
        let mut v: Vec<String> = Vec::new();
        for t in &self.tracks {
            if let Some(l) = &t.track.language {
                let n = settings::normalize_lang(l).to_string();
                if !v.contains(&n) {
                    v.push(n);
                }
            }
        }
        v
    }
}

fn lang_list(ui: &mut egui::Ui, id: &str, selected: &mut Vec<String>, on_disc: &[String]) {
    let mut codes: Vec<&str> = on_disc.iter().map(String::as_str).collect();
    for (c, _) in LANGUAGES.iter() {
        if !codes.contains(c) {
            codes.push(c);
        }
    }
    egui::ScrollArea::vertical()
        .id_salt(id)
        .max_height(150.0)
        .show(ui, |ui| {
            for c in codes {
                let mut on = selected.iter().any(|s| s == c);
                let mark = if on_disc.iter().any(|d| d == c) {
                    " (nel disco)"
                } else {
                    ""
                };
                if ui
                    .checkbox(&mut on, format!("{} ({c}){mark}", settings::lang_name(c)))
                    .changed()
                {
                    if on {
                        selected.push(c.to_string());
                    } else {
                        selected.retain(|s| s != c);
                    }
                }
            }
        });
}

fn settings_form(ui: &mut egui::Ui, s: &mut Settings, on_disc: &[String]) {
    ui.columns(2, |cols| {
        let ui = &mut cols[0];
        ui.strong("Lingue audio da tenere");
        lang_list(ui, "audio_langs", &mut s.audio_langs, on_disc);
        ui.checkbox(&mut s.one_audio_per_lang, "Una sola traccia per lingua");
        ui.checkbox(
            &mut s.keep_original_audio,
            "Tieni sempre la prima traccia (lingua originale)",
        );
        ui.add_space(8.0);
        ui.strong("Opzioni video");
        ui.checkbox(
            &mut s.resize_720,
            "Riduci 1920x1080 a 1280x720 quando si ricodifica",
        );
        ui.checkbox(
            &mut s.deinterlace,
            "Deinterlaccia le sorgenti interlacciate",
        );
        ui.add_space(8.0);
        ui.strong("Opzioni audio");
        ui.horizontal(|ui| {
            ui.label("Dolby Digital per le conversioni:");
            egui::ComboBox::from_id_salt("ac3")
                .selected_text(match s.ac3_kbps {
                    640 => "640 kbps, 5.1",
                    448 => "448 kbps, 5.1",
                    _ => "192 kbps, stereo",
                })
                .show_ui(ui, |ui| {
                    ui.selectable_value(&mut s.ac3_kbps, 640, "640 kbps, 5.1");
                    ui.selectable_value(&mut s.ac3_kbps, 448, "448 kbps, 5.1");
                    ui.selectable_value(&mut s.ac3_kbps, 192, "192 kbps, stereo");
                });
        });
        ui.checkbox(
            &mut s.auto_convert_hd_audio,
            "Converti da solo l'audio HD in Dolby Digital se serve a evitare la ricodifica",
        );
        ui.label(
            egui::RichText::new("L'audio Dolby Digital e DTS normale non viene mai ricodificato.")
                .small()
                .weak(),
        );

        let ui = &mut cols[1];
        ui.strong("Lingue dei sottotitoli da tenere");
        lang_list(ui, "sub_langs", &mut s.sub_langs, on_disc);
        ui.checkbox(&mut s.one_sub_per_lang, "Una sola traccia per lingua");
        ui.add_space(8.0);
        ui.strong("Codifica");
        egui::ComboBox::from_id_salt("enc_form")
            .selected_text(s.encoder.label())
            .show_ui(ui, |ui| {
                for e in EncoderChoice::ALL {
                    ui.selectable_value(&mut s.encoder, e, e.label());
                }
            });
        egui::ComboBox::from_id_salt("q_form")
            .selected_text(format!(
                "Qualità: {}",
                QUALITY_LABELS[usize::from(s.quality.min(4))]
            ))
            .show_ui(ui, |ui| {
                for (i, l) in QUALITY_LABELS.iter().enumerate() {
                    ui.selectable_value(&mut s.quality, i as u8, *l);
                }
            });
        egui::ComboBox::from_id_salt("p_form")
            .selected_text(format!(
                "Priorità: {}",
                PRIORITY_LABELS
                    .iter()
                    .find(|(p, _)| *p == s.priority)
                    .map(|(_, l)| *l)
                    .unwrap_or("")
            ))
            .show_ui(ui, |ui| {
                for (p, l) in PRIORITY_LABELS {
                    ui.selectable_value(&mut s.priority, p, l);
                }
            });
        ui.checkbox(&mut s.two_pass, "Due passate (dimensione più precisa)");
        ui.add_space(8.0);
        ui.strong("Opzioni generali");
        ui.checkbox(
            &mut s.remove_work_files,
            "Elimina i file di lavoro a fine lavoro",
        );
        ui.checkbox(&mut s.save_log, "Salva il registro accanto al risultato");
        ui.checkbox(&mut s.beep, "Avviso sonoro a fine lavoro");
        ui.horizontal(|ui| {
            ui.label("Dimensione personalizzata:");
            ui.add(
                egui::DragValue::new(&mut s.custom_mb)
                    .range(1000..=200_000)
                    .suffix(" MB"),
            );
        });
        if matches!(s.target, Target::Custom { .. }) {
            s.target = s.custom_target();
        }
    });
}
