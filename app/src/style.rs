//! Cores, tema e pequenos componentes visuais.

use eframe::egui::{self, Color32, CornerRadius, RichText, Stroke};
use serde::{Deserialize, Serialize};

pub const ACCENT: Color32 = Color32::from_rgb(0x7c, 0x5c, 0xff);
pub const GREEN: Color32 = Color32::from_rgb(0x2e, 0xa8, 0x4a);
pub const RED: Color32 = Color32::from_rgb(0xe0, 0x45, 0x45);
pub const YELLOW: Color32 = Color32::from_rgb(0xe0, 0xa8, 0x2e);
pub const BLUE: Color32 = Color32::from_rgb(0x3a, 0x86, 0xe0);
pub const GRAY: Color32 = Color32::from_rgb(0x8c, 0x8c, 0x96);

#[derive(Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
pub enum Theme {
    #[default]
    System,
    Dark,
    Light,
}

pub fn apply(ctx: &egui::Context, theme: Theme) {
    ctx.set_theme(match theme {
        Theme::System => egui::ThemePreference::System,
        Theme::Dark => egui::ThemePreference::Dark,
        Theme::Light => egui::ThemePreference::Light,
    });
    ctx.all_styles_mut(|style| {
        style.spacing.item_spacing = egui::vec2(8.0, 6.0);
        style.spacing.button_padding = egui::vec2(10.0, 5.0);
        style.spacing.interact_size.y = 26.0;
        let v = &mut style.visuals;
        v.selection.bg_fill = ACCENT.linear_multiply(0.55);
        v.selection.stroke = Stroke::new(1.0, ACCENT);
        v.hyperlink_color = if v.dark_mode {
            Color32::from_rgb(0xa8, 0x96, 0xff)
        } else {
            Color32::from_rgb(0x5a, 0x3c, 0xe0)
        };
        let r = CornerRadius::same(6);
        v.widgets.inactive.corner_radius = r;
        v.widgets.hovered.corner_radius = r;
        v.widgets.active.corner_radius = r;
        v.widgets.open.corner_radius = r;
        v.window_corner_radius = CornerRadius::same(10);
    });
}

pub fn panel_frame(ctx: &egui::Context, margin: f32) -> egui::Frame {
    egui::Frame::side_top_panel(&ctx.global_style()).inner_margin(egui::Margin::symmetric(margin as i8, 4))
}

/// Faixa colorida com uma mensagem (erro ou aviso).
pub fn banner(ui: &mut egui::Ui, color: Color32, text: &str) {
    egui::Frame::new()
        .fill(color.linear_multiply(0.15))
        .stroke(Stroke::new(1.0, color.linear_multiply(0.6)))
        .corner_radius(6.0)
        .inner_margin(egui::Margin::symmetric(10, 6))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.label(RichText::new(text).color(color));
        });
}

pub fn score_color(score: f64) -> Color32 {
    if score >= 90.0 {
        GREEN
    } else if score >= 60.0 {
        YELLOW
    } else {
        RED
    }
}

/// Selo com a nota do vídeo escolhido.
pub fn score_badge(ui: &mut egui::Ui, score: f64) {
    let color = score_color(score);
    ui.label(
        RichText::new(format!(" {score:.0} "))
            .small()
            .strong()
            .color(color)
            .background_color(color.linear_multiply(0.18)),
    )
    .on_hover_text("Nota do vídeo escolhido: ≥ 90 ótima, 60–90 boa, < 60 duvidosa");
}
