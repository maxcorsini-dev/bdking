//! Barra grafica dello spazio: mostra a colpo d'occhio se il titolo entra nel
//! supporto con una copia diretta o se serve ricodificare il video.

use bdr_plan::fit::{FitReport, Severity, Verdict};
use eframe::egui::{self, Align2, Color32, FontId, Pos2, Rect, Sense, Stroke, StrokeKind, Vec2};

pub const VIDEO: Color32 = Color32::from_rgb(66, 133, 244);
pub const AUDIO: Color32 = Color32::from_rgb(52, 168, 83);
pub const SUBS: Color32 = Color32::from_rgb(171, 71, 188);
pub const OTHER: Color32 = Color32::from_rgb(150, 150, 150);
pub const REMOVED: Color32 = Color32::from_rgb(120, 120, 120);
pub const OK: Color32 = Color32::from_rgb(46, 160, 67);
pub const WARN: Color32 = Color32::from_rgb(219, 140, 20);
pub const BAD: Color32 = Color32::from_rgb(214, 54, 54);

pub fn gb(bytes: u64) -> String {
    if bytes < 1_000_000_000 {
        format!("{:.0} MB", bytes as f64 / 1e6)
    } else {
        format!("{:.1} GB", bytes as f64 / 1e9)
    }
}

/// Disegna due barre: il disco originale e il risultato con le scelte attuali,
/// con una linea verticale alla capacità del supporto.
pub fn show(ui: &mut egui::Ui, r: &FitReport, target_label: &str) {
    let width = ui.available_width().max(300.0);
    let label_w = 120.0;
    let bar_h = 26.0;
    let gap = 14.0;
    let (rect, _) =
        ui.allocate_exact_size(Vec2::new(width, bar_h * 2.0 + gap + 34.0), Sense::hover());
    let painter = ui.painter_at(rect);
    let text = ui.visuals().text_color();
    let scale_max = r.original_bytes.max(r.capacity_bytes) as f32 * 1.04;
    let x0 = rect.left() + label_w;
    let bar_w = rect.width() - label_w - 8.0;
    let x_of = |bytes: u64| x0 + bar_w * (bytes as f32 / scale_max);

    let row = |i: usize| -> (f32, f32) {
        let y = rect.top() + 18.0 + i as f32 * (bar_h + gap);
        (y, y + bar_h)
    };
    let segment = |y: (f32, f32), from: u64, len: u64, color: Color32| {
        if len == 0 {
            return;
        }
        let r = Rect::from_min_max(Pos2::new(x_of(from), y.0), Pos2::new(x_of(from + len), y.1));
        painter.rect_filled(r, 2.0, color);
    };

    // Riga 1: originale.
    let y1 = row(0);
    painter.text(
        Pos2::new(rect.left(), (y1.0 + y1.1) / 2.0),
        Align2::LEFT_CENTER,
        "Originale",
        FontId::proportional(14.0),
        text,
    );
    segment(y1, 0, r.original_bytes, REMOVED);
    painter.text(
        Pos2::new(x_of(r.original_bytes) - 6.0, (y1.0 + y1.1) / 2.0),
        Align2::RIGHT_CENTER,
        gb(r.original_bytes),
        FontId::proportional(13.0),
        Color32::WHITE,
    );

    // Riga 2: con le scelte attuali, senza ricodificare.
    let y2 = row(1);
    painter.text(
        Pos2::new(rect.left(), (y2.0 + y2.1) / 2.0),
        Align2::LEFT_CENTER,
        "Con le tue scelte",
        FontId::proportional(14.0),
        text,
    );
    let mut at = 0;
    for (len, color) in [
        (r.video_bytes, VIDEO),
        (r.audio_bytes, AUDIO),
        (r.subtitle_bytes, SUBS),
        (r.other_bytes, OTHER),
    ] {
        segment(y2, at, len, color);
        at += len;
    }
    // Parte che sfora: bordo rosso.
    if r.remux_bytes > r.usable_bytes {
        let over = Rect::from_min_max(
            Pos2::new(x_of(r.usable_bytes), y2.0),
            Pos2::new(x_of(r.remux_bytes), y2.1),
        );
        painter.rect_stroke(over, 2.0, Stroke::new(2.5_f32, BAD), StrokeKind::Inside);
    }
    painter.text(
        Pos2::new(x_of(r.remux_bytes) + 6.0, (y2.0 + y2.1) / 2.0),
        Align2::LEFT_CENTER,
        gb(r.remux_bytes),
        FontId::proportional(13.0),
        text,
    );

    // Linea della capacità.
    let xc = x_of(r.usable_bytes);
    painter.line_segment(
        [Pos2::new(xc, rect.top() + 17.0), Pos2::new(xc, y2.1 + 8.0)],
        Stroke::new(2.0_f32, text),
    );
    // Etichetta centrata sulla linea ma sempre dentro il riquadro.
    let cap = painter.layout_no_wrap(
        format!("{target_label}: {}", gb(r.usable_bytes)),
        FontId::proportional(12.0),
        text,
    );
    let half = cap.size().x / 2.0;
    let cx = xc.clamp(rect.left() + half, rect.right() - half - 2.0);
    painter.galley(Pos2::new(cx - half, rect.top() + 2.0), cap, text);

    // Legenda.
    let ly = y2.1 + 22.0;
    let mut lx = x0;
    for (name, color) in [
        ("Video", VIDEO),
        ("Audio", AUDIO),
        ("Sottotitoli", SUBS),
        ("Altro", OTHER),
        ("Originale", REMOVED),
    ] {
        painter.rect_filled(
            Rect::from_min_size(Pos2::new(lx, ly - 6.0), Vec2::splat(12.0)),
            2.0,
            color,
        );
        let g = painter.layout_no_wrap(name.to_string(), FontId::proportional(12.0), text);
        let w = g.size().x;
        painter.galley(Pos2::new(lx + 16.0, ly - g.size().y / 2.0), g, text);
        lx += w + 34.0;
    }
}

/// Riquadro con il verdetto: verde (copia diretta), arancio/rosso (ricodifica).
pub fn verdict(ui: &mut egui::Ui, r: &FitReport, target_label: &str) {
    let (color, title, detail) = match &r.verdict {
        Verdict::Fits { free_bytes } => (
            OK,
            format!("Entra in {target_label} senza ricodifica"),
            format!(
                "Copia diretta: qualità video identica all'originale. Restano liberi {}.",
                gb(*free_bytes)
            ),
        ),
        Verdict::NeedsReencode { video_kbps, original_video_kbps, reduction, severity } => {
            let (c, how) = match severity {
                Severity::Light => (WARN, "lieve: differenza difficile da notare"),
                Severity::Medium => (WARN, "media: possibile perdita di dettaglio nelle scene complesse"),
                Severity::Strong => (BAD, "forte: perdita di qualità visibile"),
            };
            (
                c,
                "Serve ricodificare il video".to_string(),
                format!(
                    "Il video passa da {:.1} a {:.1} Mbit/s ({:.0}% in meno). Riduzione {how}. Togli tracce audio o convertile per avvicinarti alla copia diretta.",
                    f64::from(*original_video_kbps) / 1000.0,
                    f64::from(*video_kbps) / 1000.0,
                    reduction * 100.0
                ),
            )
        }
        Verdict::Impossible => (
            BAD,
            "Non entra".to_string(),
            "Anche senza video, audio e sottotitoli scelti superano lo spazio: togli qualche traccia.".to_string(),
        ),
    };
    message(ui, color, &title, &detail);
}

/// Riquadro colorato con un titolo e una spiegazione.
pub fn message(ui: &mut egui::Ui, color: Color32, title: &str, detail: &str) {
    egui::Frame::new()
        .fill(color.gamma_multiply(0.18))
        .stroke(Stroke::new(1.5_f32, color))
        .corner_radius(6.0)
        .inner_margin(10.0)
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.label(egui::RichText::new(title).size(18.0).strong().color(color));
            ui.label(detail);
        });
}
