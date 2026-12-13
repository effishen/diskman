// SPDX-License-Identifier: GPL-3.0-or-later
//! Colours, fonts and global style.

use eframe::egui::{
    self, Color32, CornerRadius, FontData, FontDefinitions, FontFamily, FontId, Margin, Shadow,
    Stroke, TextStyle, Vec2, Visuals,
};
use std::sync::Arc;

pub const BG: Color32 = Color32::from_rgb(0xF3, 0xF5, 0xF7);
pub const CARD: Color32 = Color32::WHITE;
pub const BORDER: Color32 = Color32::from_rgb(0xE1, 0xE6, 0xEB);
pub const BORDER_STRONG: Color32 = Color32::from_rgb(0xC9, 0xD1, 0xD9);
pub const TEXT: Color32 = Color32::from_rgb(0x17, 0x20, 0x2B);
pub const MUTED: Color32 = Color32::from_rgb(0x5E, 0x6A, 0x77);
pub const FAINT: Color32 = Color32::from_rgb(0x8C, 0x96, 0xA1);
pub const ACCENT: Color32 = Color32::from_rgb(0x15, 0x78, 0x93);
pub const ACCENT_HOVER: Color32 = Color32::from_rgb(0x10, 0x63, 0x7A);
pub const ACCENT_SOFT: Color32 = Color32::from_rgb(0xE4, 0xF2, 0xF6);
pub const SUCCESS: Color32 = Color32::from_rgb(0x1E, 0x9E, 0x5A);
pub const SUCCESS_SOFT: Color32 = Color32::from_rgb(0xE3, 0xF5, 0xEA);
pub const DANGER: Color32 = Color32::from_rgb(0xD0, 0x3B, 0x3B);
pub const DANGER_HOVER: Color32 = Color32::from_rgb(0xB3, 0x2D, 0x2D);
pub const DANGER_SOFT: Color32 = Color32::from_rgb(0xFB, 0xE9, 0xE9);
pub const WARN: Color32 = Color32::from_rgb(0xB7, 0x79, 0x0B);
pub const WARN_SOFT: Color32 = Color32::from_rgb(0xFD, 0xF3, 0xDC);

pub const R_CARD: u8 = 12;
pub const R_CTRL: u8 = 8;

pub fn semibold(size: f32) -> FontId {
    FontId::new(size, FontFamily::Name("semibold".into()))
}
pub fn regular(size: f32) -> FontId {
    FontId::new(size, FontFamily::Proportional)
}

pub fn install(ctx: &egui::Context) {
    let mut fonts = FontDefinitions::default();
    fonts.font_data.insert(
        "inter".into(),
        Arc::new(FontData::from_static(include_bytes!(
            "../../assets/fonts/Inter-Regular.otf"
        ))),
    );
    fonts.font_data.insert(
        "inter-sb".into(),
        Arc::new(FontData::from_static(include_bytes!(
            "../../assets/fonts/Inter-SemiBold.otf"
        ))),
    );
    let fallback: Vec<String> = fonts
        .families
        .get(&FontFamily::Proportional)
        .cloned()
        .unwrap_or_default();
    let mut prop = vec!["inter".to_string()];
    prop.extend(fallback.iter().cloned());
    fonts.families.insert(FontFamily::Proportional, prop);
    let mut sb = vec!["inter-sb".to_string()];
    sb.extend(fallback);
    fonts
        .families
        .insert(FontFamily::Name("semibold".into()), sb);
    ctx.set_fonts(fonts);

    ctx.set_theme(egui::Theme::Light);
    ctx.style_mut_of(egui::Theme::Light, |style| {
        style.text_styles = [
            (TextStyle::Heading, semibold(24.0)),
            (TextStyle::Body, regular(14.5)),
            (TextStyle::Button, regular(14.5)),
            (TextStyle::Small, regular(12.5)),
            (TextStyle::Monospace, FontId::monospace(12.5)),
        ]
        .into();
        style.spacing.item_spacing = Vec2::new(10.0, 8.0);
        style.spacing.button_padding = Vec2::new(14.0, 7.0);
        style.spacing.interact_size.y = 30.0;
        style.spacing.window_margin = Margin::same(20);
        let mut v = Visuals::light();
        v.panel_fill = BG;
        v.window_fill = CARD;
        v.window_stroke = Stroke::new(1.0, BORDER);
        v.window_corner_radius = CornerRadius::same(14);
        v.window_shadow = Shadow {
            offset: [0, 10],
            blur: 32,
            spread: 0,
            color: Color32::from_black_alpha(45),
        };
        v.popup_shadow = Shadow {
            offset: [0, 6],
            blur: 18,
            spread: 0,
            color: Color32::from_black_alpha(35),
        };
        v.extreme_bg_color = Color32::WHITE;
        v.faint_bg_color = Color32::from_rgb(0xF7, 0xF9, 0xFA);
        v.override_text_color = Some(TEXT);
        v.hyperlink_color = ACCENT;
        v.selection.bg_fill = ACCENT_SOFT;
        v.selection.stroke = Stroke::new(1.0, ACCENT);
        let r = CornerRadius::same(R_CTRL);
        for w in [
            &mut v.widgets.noninteractive,
            &mut v.widgets.inactive,
            &mut v.widgets.hovered,
            &mut v.widgets.active,
            &mut v.widgets.open,
        ] {
            w.corner_radius = r;
        }
        v.widgets.noninteractive.bg_stroke = Stroke::new(1.0, BORDER);
        v.widgets.inactive.weak_bg_fill = Color32::WHITE;
        v.widgets.inactive.bg_fill = Color32::from_rgb(0xE9, 0xED, 0xF1);
        v.widgets.inactive.bg_stroke = Stroke::new(1.0, BORDER_STRONG);
        v.widgets.hovered.weak_bg_fill = Color32::from_rgb(0xF4, 0xF7, 0xF9);
        v.widgets.hovered.bg_stroke = Stroke::new(1.0, ACCENT);
        v.widgets.active.weak_bg_fill = ACCENT_SOFT;
        v.widgets.active.bg_stroke = Stroke::new(1.0, ACCENT);
        style.visuals = v;
    });
}
