//! Renkler ve görsel stil.

use eframe::egui::{self, Color32, CornerRadius, FontFamily, FontId, Stroke, TextStyle};
use framefix::EventKind;

pub const BG: Color32 = Color32::from_rgb(0x0F, 0x11, 0x15);
pub const PANEL: Color32 = Color32::from_rgb(0x15, 0x18, 0x1E);
pub const CARD: Color32 = Color32::from_rgb(0x1B, 0x1F, 0x27);
pub const CARD_HI: Color32 = Color32::from_rgb(0x23, 0x28, 0x33);
pub const BORDER: Color32 = Color32::from_rgb(0x2A, 0x30, 0x3C);
pub const TEXT: Color32 = Color32::from_rgb(0xE6, 0xE8, 0xEE);
pub const TEXT_DIM: Color32 = Color32::from_rgb(0xA0, 0xA8, 0xB8);
pub const TEXT_FAINT: Color32 = Color32::from_rgb(0x6B, 0x73, 0x85);
pub const ACCENT: Color32 = Color32::from_rgb(0x5B, 0x8C, 0xFF);
pub const SKIP: Color32 = Color32::from_rgb(0xF5, 0xA5, 0x24);
pub const DUP: Color32 = Color32::from_rgb(0x2E, 0xC4, 0xD6);
pub const SUB: Color32 = Color32::from_rgb(0xA3, 0x7C, 0xFF);
pub const NEW: Color32 = Color32::from_rgb(0x3D, 0xDC, 0x97);
pub const DROP: Color32 = Color32::from_rgb(0xFF, 0x5C, 0x5C);
pub const CUT: Color32 = Color32::from_rgb(0x59, 0x60, 0x75);
pub const OK: Color32 = Color32::from_rgb(0x3D, 0xDC, 0x97);
pub const WARN: Color32 = Color32::from_rgb(0xFF, 0xB4, 0x54);
/// Elle eklenen ara kare
pub const MANUAL: Color32 = Color32::from_rgb(0xFF, 0x7A, 0xB8);

pub fn kind_color(k: EventKind) -> Color32 {
    match k {
        EventKind::Skip => SKIP,
        EventKind::Duplicate => DUP,
        EventKind::Substitution => SUB,
        EventKind::Manual => MANUAL,
    }
}

pub fn dim(c: Color32, a: f32) -> Color32 {
    Color32::from_rgba_unmultiplied(c.r(), c.g(), c.b(), (a * 255.0) as u8)
}

pub fn apply(ctx: &egui::Context) {
    ctx.set_theme(egui::ThemePreference::Dark);
    ctx.all_styles_mut(|style| {
        let v = &mut style.visuals;
        *v = egui::Visuals::dark();
        v.panel_fill = PANEL;
        v.window_fill = CARD;
        v.extreme_bg_color = BG;
        v.faint_bg_color = CARD;
        v.override_text_color = Some(TEXT);
        v.window_stroke = Stroke::new(1.0, BORDER);
        v.window_corner_radius = CornerRadius::same(10);
        v.menu_corner_radius = CornerRadius::same(8);
        v.selection.bg_fill = dim(ACCENT, 0.45);
        v.selection.stroke = Stroke::new(1.0, ACCENT);
        v.hyperlink_color = ACCENT;
        for w in [
            &mut v.widgets.noninteractive,
            &mut v.widgets.inactive,
            &mut v.widgets.hovered,
            &mut v.widgets.active,
            &mut v.widgets.open,
        ] {
            w.corner_radius = CornerRadius::same(6);
        }
        v.widgets.noninteractive.bg_stroke = Stroke::new(1.0, BORDER);
        v.widgets.inactive.bg_fill = Color32::from_rgb(0x2E, 0x35, 0x44);
        v.widgets.inactive.weak_bg_fill = CARD_HI;
        v.widgets.inactive.bg_stroke = Stroke::new(1.0, Color32::from_rgb(0x46, 0x4F, 0x62));
        v.widgets.inactive.fg_stroke = Stroke::new(1.5, TEXT);
        v.widgets.hovered.bg_fill = Color32::from_rgb(0x2C, 0x33, 0x40);
        v.widgets.hovered.weak_bg_fill = Color32::from_rgb(0x2C, 0x33, 0x40);
        v.widgets.active.bg_fill = Color32::from_rgb(0x34, 0x3C, 0x4B);

        style.spacing.item_spacing = egui::vec2(8.0, 6.0);
        style.spacing.window_margin = egui::Margin::same(16);
        style.spacing.button_padding = egui::vec2(10.0, 5.0);
        style.spacing.interact_size.y = 26.0;
        style.text_styles = [
            (TextStyle::Heading, FontId::new(19.0, FontFamily::Proportional)),
            (TextStyle::Body, FontId::new(14.0, FontFamily::Proportional)),
            (TextStyle::Button, FontId::new(14.0, FontFamily::Proportional)),
            (TextStyle::Small, FontId::new(12.0, FontFamily::Proportional)),
            (TextStyle::Monospace, FontId::new(13.0, FontFamily::Monospace)),
        ]
        .into();
    });
}
