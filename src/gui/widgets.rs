// SPDX-License-Identifier: GPL-3.0-or-later
//! Custom widgets and painted icons.

use super::theme::*;
use eframe::egui::{
    self, Align2, Color32, CornerRadius, Pos2, Rect, Response, Sense, Shape, Stroke, StrokeKind,
    Ui, Vec2, pos2, vec2,
};

// ------------------------------------------------------------------ icons
#[derive(Clone, Copy, PartialEq, Eq)]
#[allow(dead_code)]
pub enum Icon {
    Shrink,
    Write,
    Backup,
    Verify,
    SdCard,
    Usb,
    Drive,
    File,
    Check,
    Alert,
    Gear,
    Back,
    Next,
    Folder,
    Copy,
}

/// Paint an icon inside `r` (square-ish) with stroke colour `c`.
pub fn paint_icon(p: &egui::Painter, r: Rect, icon: Icon, c: Color32) {
    let s = r.width().min(r.height());
    let r = Rect::from_center_size(r.center(), vec2(s, s));
    let w = (s / 12.0).max(1.4);
    let st = Stroke::new(w, c);
    let at = |x: f32, y: f32| pos2(r.left() + x * s, r.top() + y * s);
    let line = |pts: Vec<Pos2>| p.add(Shape::line(pts, st));
    match icon {
        Icon::SdCard | Icon::Write => {
            let body = vec![
                at(0.24, 0.12),
                at(0.62, 0.12),
                at(0.78, 0.28),
                at(0.78, 0.88),
                at(0.24, 0.88),
                at(0.24, 0.12),
            ];
            line(body);
            for k in 0..3 {
                let x = 0.36 + k as f32 * 0.11;
                p.line_segment([at(x, 0.22), at(x, 0.34)], st);
            }
            if icon == Icon::Write {
                p.line_segment([at(0.51, 0.44), at(0.51, 0.76)], st);
                line(vec![at(0.39, 0.64), at(0.51, 0.76), at(0.63, 0.64)]);
            }
        }
        Icon::Usb => {
            p.rect_stroke(
                Rect::from_min_max(at(0.30, 0.34), at(0.70, 0.90)),
                CornerRadius::same(3),
                st,
                StrokeKind::Middle,
            );
            p.rect_stroke(
                Rect::from_min_max(at(0.38, 0.10), at(0.62, 0.34)),
                CornerRadius::ZERO,
                st,
                StrokeKind::Middle,
            );
            p.line_segment([at(0.45, 0.18), at(0.45, 0.24)], st);
            p.line_segment([at(0.55, 0.18), at(0.55, 0.24)], st);
        }
        Icon::Drive => {
            p.rect_stroke(
                Rect::from_min_max(at(0.12, 0.30), at(0.88, 0.72)),
                CornerRadius::same(4),
                st,
                StrokeKind::Middle,
            );
            p.line_segment([at(0.12, 0.56), at(0.88, 0.56)], st);
            p.circle_filled(at(0.76, 0.64), w * 0.8, c);
        }
        Icon::File | Icon::Backup => {
            line(vec![
                at(0.26, 0.10),
                at(0.58, 0.10),
                at(0.76, 0.28),
                at(0.76, 0.90),
                at(0.26, 0.90),
                at(0.26, 0.10),
            ]);
            line(vec![at(0.58, 0.10), at(0.58, 0.28), at(0.76, 0.28)]);
            if icon == Icon::Backup {
                p.line_segment([at(0.51, 0.40), at(0.51, 0.74)], st);
                line(vec![at(0.39, 0.62), at(0.51, 0.74), at(0.63, 0.62)]);
            } else {
                line(vec![
                    at(0.34, 0.76),
                    at(0.46, 0.56),
                    at(0.56, 0.68),
                    at(0.62, 0.60),
                    at(0.70, 0.76),
                ]);
            }
        }
        Icon::Shrink => {
            line(vec![at(0.24, 0.16), at(0.24, 0.84)]);
            line(vec![at(0.76, 0.16), at(0.76, 0.84)]);
            p.line_segment([at(0.06, 0.50), at(0.40, 0.50)], st);
            line(vec![at(0.30, 0.38), at(0.42, 0.50), at(0.30, 0.62)]);
            p.line_segment([at(0.94, 0.50), at(0.60, 0.50)], st);
            line(vec![at(0.70, 0.38), at(0.58, 0.50), at(0.70, 0.62)]);
        }
        Icon::Verify => {
            line(vec![
                at(0.50, 0.08),
                at(0.84, 0.22),
                at(0.80, 0.56),
                at(0.50, 0.92),
                at(0.20, 0.56),
                at(0.16, 0.22),
                at(0.50, 0.08),
            ]);
            line(vec![at(0.34, 0.50), at(0.46, 0.62), at(0.68, 0.38)]);
        }
        Icon::Check => {
            p.add(Shape::line(
                vec![at(0.24, 0.52), at(0.42, 0.70), at(0.78, 0.32)],
                Stroke::new(w * 1.4, c),
            ));
        }
        Icon::Alert => {
            p.line_segment([at(0.5, 0.22), at(0.5, 0.60)], Stroke::new(w * 1.4, c));
            p.circle_filled(at(0.5, 0.76), w * 1.0, c);
        }
        Icon::Gear => {
            p.circle_stroke(r.center(), s * 0.18, st);
            for k in 0..8 {
                let a = k as f32 * std::f32::consts::TAU / 8.0;
                let d = vec2(a.cos(), a.sin());
                p.line_segment(
                    [r.center() + d * s * 0.28, r.center() + d * s * 0.40],
                    Stroke::new(w * 1.5, c),
                );
            }
            p.circle_stroke(r.center(), s * 0.30, st);
        }
        Icon::Back => {
            line(vec![at(0.62, 0.20), at(0.32, 0.50), at(0.62, 0.80)]);
        }
        Icon::Next => {
            line(vec![at(0.38, 0.20), at(0.68, 0.50), at(0.38, 0.80)]);
        }
        Icon::Folder => {
            line(vec![
                at(0.10, 0.26),
                at(0.40, 0.26),
                at(0.48, 0.36),
                at(0.90, 0.36),
                at(0.90, 0.82),
                at(0.10, 0.82),
                at(0.10, 0.26),
            ]);
        }
        Icon::Copy => {
            p.rect_stroke(
                Rect::from_min_max(at(0.34, 0.30), at(0.84, 0.88)),
                CornerRadius::same(2),
                st,
                StrokeKind::Middle,
            );
            line(vec![
                at(0.20, 0.70),
                at(0.16, 0.70),
                at(0.16, 0.12),
                at(0.64, 0.12),
                at(0.64, 0.18),
            ]);
        }
    }
}

/// Icon inside a soft-coloured circle.
pub fn icon_badge(ui: &mut Ui, icon: Icon, size: f32, fg: Color32, bg: Color32) -> Response {
    let (r, resp) = ui.allocate_exact_size(vec2(size, size), Sense::hover());
    ui.painter().circle_filled(r.center(), size / 2.0, bg);
    paint_icon(ui.painter(), r.shrink(size * 0.24), icon, fg);
    resp
}

// ------------------------------------------------------------------ containers
pub fn card<R>(ui: &mut Ui, add: impl FnOnce(&mut Ui) -> R) -> R {
    egui::Frame::new()
        .fill(CARD)
        .stroke(Stroke::new(1.0, BORDER))
        .corner_radius(CornerRadius::same(R_CARD))
        .inner_margin(egui::Margin::symmetric(20, 16))
        .shadow(egui::Shadow {
            offset: [0, 1],
            blur: 4,
            spread: 0,
            color: Color32::from_black_alpha(10),
        })
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            add(ui)
        })
        .inner
}

pub fn section_label(ui: &mut Ui, text: &str) {
    ui.label(
        egui::RichText::new(text.to_uppercase())
            .font(semibold(11.5))
            .color(FAINT)
            .extra_letter_spacing(0.6),
    );
    ui.add_space(2.0);
}

pub fn title(ui: &mut Ui, title: &str, subtitle: &str) {
    ui.label(egui::RichText::new(title).font(semibold(26.0)).color(TEXT));
    if !subtitle.is_empty() {
        ui.label(egui::RichText::new(subtitle).color(MUTED).size(14.5));
    }
    ui.add_space(10.0);
}

// ------------------------------------------------------------------ buttons
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Primary,
    Secondary,
    Danger,
}

pub fn button(ui: &mut Ui, text: &str, kind: Kind, enabled: bool) -> Response {
    button_sized(ui, text, kind, enabled, 0.0)
}

pub fn button_sized(ui: &mut Ui, text: &str, kind: Kind, enabled: bool, min_w: f32) -> Response {
    let font = semibold(14.5);
    let galley = ui
        .painter()
        .layout_no_wrap(text.to_string(), font, Color32::WHITE);
    let size = vec2((galley.size().x + 36.0).max(min_w), 40.0);
    let sense = if enabled {
        Sense::click()
    } else {
        Sense::hover()
    };
    let (r, resp) = ui.allocate_exact_size(size, sense);
    let hovered = resp.hovered() && enabled;
    let pressed = resp.is_pointer_button_down_on() && enabled;
    let (fill, stroke, fg) = match (kind, enabled) {
        (_, false) => (Color32::from_rgb(0xE6, 0xEA, 0xEE), Stroke::NONE, FAINT),
        (Kind::Primary, _) => (
            if hovered { ACCENT_HOVER } else { ACCENT },
            Stroke::NONE,
            Color32::WHITE,
        ),
        (Kind::Danger, _) => (
            if hovered { DANGER_HOVER } else { DANGER },
            Stroke::NONE,
            Color32::WHITE,
        ),
        (Kind::Secondary, _) => (
            if pressed {
                Color32::from_rgb(0xEC, 0xF0, 0xF3)
            } else if hovered {
                Color32::from_rgb(0xF5, 0xF7, 0xF9)
            } else {
                Color32::WHITE
            },
            Stroke::new(1.0, if hovered { BORDER_STRONG } else { BORDER }),
            TEXT,
        ),
    };
    let r2 = if pressed {
        r.translate(vec2(0.0, 1.0))
    } else {
        r
    };
    ui.painter().rect(
        r2,
        CornerRadius::same(R_CTRL),
        fill,
        stroke,
        StrokeKind::Inside,
    );
    ui.painter()
        .text(r2.center(), Align2::CENTER_CENTER, text, semibold(14.5), fg);
    if enabled {
        resp.on_hover_cursor(egui::CursorIcon::PointingHand)
    } else {
        resp
    }
}

/// Text-only accent link.
pub fn link(ui: &mut Ui, text: &str) -> Response {
    let galley = ui
        .painter()
        .layout_no_wrap(text.to_string(), semibold(13.5), ACCENT);
    let (r, resp) = ui.allocate_exact_size(galley.size() + vec2(4.0, 4.0), Sense::click());
    let c = if resp.hovered() { ACCENT_HOVER } else { ACCENT };
    ui.painter()
        .text(r.center(), Align2::CENTER_CENTER, text, semibold(13.5), c);
    if resp.hovered() {
        let y = r.bottom() - 2.0;
        ui.painter().line_segment(
            [pos2(r.left() + 2.0, y), pos2(r.right() - 2.0, y)],
            Stroke::new(1.0, c),
        );
    }
    resp.on_hover_cursor(egui::CursorIcon::PointingHand)
}

pub fn icon_button(ui: &mut Ui, icon: Icon, tip: &str) -> Response {
    let (r, resp) = ui.allocate_exact_size(vec2(34.0, 34.0), Sense::click());
    if resp.hovered() {
        ui.painter().rect_filled(
            r,
            CornerRadius::same(R_CTRL),
            Color32::from_rgb(0xE9, 0xED, 0xF1),
        );
    }
    paint_icon(
        ui.painter(),
        r.shrink(9.0),
        icon,
        if resp.hovered() { TEXT } else { MUTED },
    );
    resp.on_hover_text(tip)
        .on_hover_cursor(egui::CursorIcon::PointingHand)
}

// ------------------------------------------------------------------ inputs
/// A row with a title, optional description and a toggle switch on the right.
pub fn toggle_row(ui: &mut Ui, on: &mut bool, title: &str, desc: &str) -> Response {
    let resp = ui
        .horizontal(|ui| {
            let w = ui.available_width();
            let text_w = w - 60.0;
            ui.vertical(|ui| {
                ui.set_width(text_w);
                ui.label(egui::RichText::new(title).color(TEXT));
                if !desc.is_empty() {
                    ui.label(egui::RichText::new(desc).color(MUTED).size(12.5));
                }
            });
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                switch(ui, on)
            })
            .inner
        })
        .inner;
    ui.add_space(4.0);
    resp
}

pub fn switch(ui: &mut Ui, on: &mut bool) -> Response {
    let size = vec2(42.0, 24.0);
    let (r, mut resp) = ui.allocate_exact_size(size, Sense::click());
    if resp.clicked() {
        *on = !*on;
        resp.mark_changed();
    }
    let t = ui.ctx().animate_bool_responsive(resp.id, *on);
    let off_col = if resp.hovered() {
        Color32::from_rgb(0xB4, 0xBE, 0xC8)
    } else {
        Color32::from_rgb(0xC6, 0xCE, 0xD6)
    };
    let bg = lerp_color(
        off_col,
        if resp.hovered() { ACCENT_HOVER } else { ACCENT },
        t,
    );
    ui.painter().rect_filled(r, CornerRadius::same(12), bg);
    let x = egui::lerp((r.left() + 12.0)..=(r.right() - 12.0), t);
    ui.painter()
        .circle_filled(pos2(x, r.center().y), 9.0, Color32::WHITE);
    resp.on_hover_cursor(egui::CursorIcon::PointingHand)
}

fn lerp_color(a: Color32, b: Color32, t: f32) -> Color32 {
    let l = |x: u8, y: u8| (x as f32 + (y as f32 - x as f32) * t).round() as u8;
    Color32::from_rgb(l(a.r(), b.r()), l(a.g(), b.g()), l(a.b(), b.b()))
}

/// Segmented control.
pub fn segmented<T: PartialEq + Copy>(ui: &mut Ui, value: &mut T, options: &[(T, &str)]) -> bool {
    let mut changed = false;
    let font = semibold(13.0);
    let widths: Vec<f32> = options
        .iter()
        .map(|(_, l)| {
            ui.painter()
                .layout_no_wrap(l.to_string(), font.clone(), TEXT)
                .size()
                .x
                + 28.0
        })
        .collect();
    let total: f32 = widths.iter().sum::<f32>() + 6.0;
    let (r, _) = ui.allocate_exact_size(vec2(total, 32.0), Sense::hover());
    ui.painter().rect_filled(
        r,
        CornerRadius::same(R_CTRL),
        Color32::from_rgb(0xEA, 0xEE, 0xF2),
    );
    let mut x = r.left() + 3.0;
    for (i, (v, label)) in options.iter().enumerate() {
        let seg = Rect::from_min_size(pos2(x, r.top() + 3.0), vec2(widths[i], 26.0));
        let resp = ui.interact(seg, ui.scope_id().with(("seg", i, label)), Sense::click());
        let sel = *value == *v;
        if sel {
            ui.painter().rect(
                seg,
                CornerRadius::same(6),
                Color32::WHITE,
                Stroke::new(1.0, BORDER),
                StrokeKind::Inside,
            );
        } else if resp.hovered() {
            ui.painter().rect_filled(
                seg,
                CornerRadius::same(6),
                Color32::from_rgb(0xF3, 0xF5, 0xF7),
            );
        }
        ui.painter().text(
            seg.center(),
            Align2::CENTER_CENTER,
            *label,
            font.clone(),
            if sel { TEXT } else { MUTED },
        );
        if resp.clicked() && !sel {
            *value = *v;
            changed = true;
        }
        x += widths[i];
    }
    changed
}

/// Small coloured pill.
pub fn chip(ui: &mut Ui, text: &str, fg: Color32, bg: Color32) {
    let font = regular(12.5);
    let g = ui
        .painter()
        .layout_no_wrap(text.to_string(), font.clone(), fg);
    let (r, _) = ui.allocate_exact_size(g.size() + vec2(18.0, 8.0), Sense::hover());
    ui.painter().rect_filled(r, CornerRadius::same(255), bg);
    ui.painter()
        .text(r.center(), Align2::CENTER_CENTER, text, font, fg);
}

/// Dashed "choose a file or drop it here" area. Returns true when clicked.
pub fn drop_zone(ui: &mut Ui, title: &str, subtitle: &str, hovering_file: bool) -> bool {
    let w = ui.available_width();
    let (r, resp) = ui.allocate_exact_size(vec2(w, 128.0), Sense::click());
    let hot = resp.hovered() || hovering_file;
    ui.painter().rect_filled(
        r,
        CornerRadius::same(R_CARD),
        if hot {
            ACCENT_SOFT
        } else {
            Color32::from_rgb(0xF8, 0xFA, 0xFB)
        },
    );
    let col = if hot { ACCENT } else { BORDER_STRONG };
    let pts = vec![
        r.left_top(),
        r.right_top(),
        r.right_bottom(),
        r.left_bottom(),
        r.left_top(),
    ];
    let shrunk: Vec<Pos2> = pts
        .iter()
        .map(|p| *p + (r.center() - *p).normalized() * 1.0)
        .collect();
    ui.painter()
        .extend(Shape::dashed_line(&shrunk, Stroke::new(1.5, col), 7.0, 5.0));
    let ic = Rect::from_center_size(pos2(r.center().x, r.top() + 38.0), vec2(34.0, 34.0));
    paint_icon(
        ui.painter(),
        ic,
        Icon::File,
        if hot { ACCENT } else { MUTED },
    );
    ui.painter().text(
        pos2(r.center().x, r.top() + 76.0),
        Align2::CENTER_CENTER,
        title,
        semibold(15.0),
        if hot { ACCENT } else { TEXT },
    );
    ui.painter().text(
        pos2(r.center().x, r.top() + 100.0),
        Align2::CENTER_CENTER,
        subtitle,
        regular(12.5),
        MUTED,
    );
    resp.on_hover_cursor(egui::CursorIcon::PointingHand)
        .clicked()
}

/// Thick rounded progress bar.
pub fn progress_bar(ui: &mut Ui, frac: Option<f32>, color: Color32) {
    let w = ui.available_width();
    let (r, _) = ui.allocate_exact_size(vec2(w, 10.0), Sense::hover());
    ui.painter().rect_filled(
        r,
        CornerRadius::same(5),
        Color32::from_rgb(0xE6, 0xEA, 0xEE),
    );
    match frac {
        Some(f) => {
            let f = f.clamp(0.0, 1.0);
            if f > 0.0 {
                let fr = Rect::from_min_size(r.min, vec2((w * f).max(10.0), r.height()));
                ui.painter().rect_filled(fr, CornerRadius::same(5), color);
            }
        }
        None => {
            // indeterminate: a sliding segment
            let t = ui.input(|i| i.time) as f32;
            let seg = w * 0.25;
            let x = ((t * 0.6).fract() * (w + seg)) - seg;
            let a = (r.left() + x).max(r.left());
            let b = (r.left() + x + seg).min(r.right());
            if b > a {
                ui.painter().rect_filled(
                    Rect::from_min_max(pos2(a, r.top()), pos2(b, r.bottom())),
                    CornerRadius::same(5),
                    color,
                );
            }
            ui.ctx().request_repaint();
        }
    }
}

/// Large clickable card used on the home screen.
pub fn action_card(ui: &mut Ui, size: Vec2, icon: Icon, title: &str, desc: &str) -> Response {
    let (r, resp) = ui.allocate_exact_size(size, Sense::click());
    let t = ui.ctx().animate_bool_responsive(resp.id, resp.hovered());
    let lift = t * 2.0;
    let rr = r.translate(vec2(0.0, -lift));
    ui.painter().add(
        egui::Shadow {
            offset: [0, (2.0 + 4.0 * t) as i8],
            blur: (6.0 + 14.0 * t) as u8,
            spread: 0,
            color: Color32::from_black_alpha((12.0 + 18.0 * t) as u8),
        }
        .as_shape(rr, CornerRadius::same(R_CARD)),
    );
    ui.painter().rect(
        rr,
        CornerRadius::same(R_CARD),
        CARD,
        Stroke::new(1.0, lerp_color(BORDER, ACCENT, t)),
        StrokeKind::Inside,
    );
    let badge = Rect::from_min_size(rr.min + vec2(22.0, 22.0), vec2(48.0, 48.0));
    ui.painter()
        .circle_filled(badge.center(), 24.0, ACCENT_SOFT);
    paint_icon(ui.painter(), badge.shrink(10.0), icon, ACCENT);
    ui.painter().text(
        pos2(rr.left() + 22.0, rr.top() + 92.0),
        Align2::LEFT_CENTER,
        title,
        semibold(17.0),
        TEXT,
    );
    let g = ui
        .painter()
        .layout(desc.to_string(), regular(13.0), MUTED, rr.width() - 44.0);
    ui.painter()
        .galley(pos2(rr.left() + 22.0, rr.top() + 108.0), g, MUTED);
    // chevron
    let ch = Rect::from_center_size(pos2(rr.right() - 26.0, rr.top() + 46.0), vec2(16.0, 16.0));
    paint_icon(
        ui.painter(),
        ch.translate(vec2(4.0 * t, 0.0)),
        Icon::Next,
        lerp_color(BORDER_STRONG, ACCENT, t),
    );
    resp.on_hover_cursor(egui::CursorIcon::PointingHand)
}

/// Selectable row describing a disk.
pub fn disk_row(
    ui: &mut Ui,
    icon: Icon,
    title: &str,
    detail: &str,
    selected: bool,
    warn: Option<&str>,
) -> Response {
    let w = ui.available_width();
    let h = if warn.is_some() { 74.0 } else { 60.0 };
    let (r, resp) = ui.allocate_exact_size(vec2(w, h), Sense::click());
    let hov = resp.hovered();
    let (fill, stroke) = if selected {
        (ACCENT_SOFT, Stroke::new(1.5, ACCENT))
    } else if hov {
        (
            Color32::from_rgb(0xF7, 0xF9, 0xFA),
            Stroke::new(1.0, BORDER_STRONG),
        )
    } else {
        (CARD, Stroke::new(1.0, BORDER))
    };
    ui.painter().rect(
        r,
        CornerRadius::same(R_CTRL + 2),
        fill,
        stroke,
        StrokeKind::Inside,
    );
    let ic = Rect::from_min_size(r.min + vec2(14.0, 14.0), vec2(32.0, 32.0));
    paint_icon(
        ui.painter(),
        ic,
        icon,
        if selected { ACCENT } else { MUTED },
    );
    ui.painter().text(
        pos2(r.left() + 60.0, r.top() + 21.0),
        Align2::LEFT_CENTER,
        title,
        semibold(14.5),
        TEXT,
    );
    ui.painter().text(
        pos2(r.left() + 60.0, r.top() + 41.0),
        Align2::LEFT_CENTER,
        detail,
        regular(12.5),
        MUTED,
    );
    if let Some(wt) = warn {
        ui.painter().text(
            pos2(r.left() + 60.0, r.top() + 60.0),
            Align2::LEFT_CENTER,
            wt,
            semibold(12.0),
            DANGER,
        );
    }
    // radio
    let c = pos2(r.right() - 26.0, r.top() + 30.0);
    ui.painter().circle_stroke(
        c,
        9.0,
        Stroke::new(1.5, if selected { ACCENT } else { BORDER_STRONG }),
    );
    if selected {
        ui.painter().circle_filled(c, 5.0, ACCENT);
    }
    resp.on_hover_cursor(egui::CursorIcon::PointingHand)
}

/// Notice strip (info / warning / error).
pub fn notice(ui: &mut Ui, icon: Icon, text: &str, fg: Color32, bg: Color32) {
    egui::Frame::new()
        .fill(bg)
        .corner_radius(CornerRadius::same(R_CTRL))
        .inner_margin(egui::Margin::symmetric(12, 9))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                let (r, _) = ui.allocate_exact_size(vec2(18.0, 18.0), Sense::hover());
                ui.painter()
                    .circle_stroke(r.center(), 8.0, Stroke::new(1.4, fg));
                paint_icon(ui.painter(), r.shrink(3.0), icon, fg);
                ui.label(egui::RichText::new(text).color(fg).size(13.0));
            });
        });
}

/// Row that leads somewhere (chevron on the right).
pub fn action_row(ui: &mut Ui, icon: Icon, title: &str, detail: &str) -> Response {
    let w = ui.available_width();
    let (r, resp) = ui.allocate_exact_size(vec2(w, 60.0), Sense::click());
    let hov = resp.hovered();
    let (fill, stroke) = if hov {
        (ACCENT_SOFT, Stroke::new(1.0, ACCENT))
    } else {
        (CARD, Stroke::new(1.0, BORDER))
    };
    ui.painter().rect(
        r,
        CornerRadius::same(R_CTRL + 2),
        fill,
        stroke,
        StrokeKind::Inside,
    );
    let ic = Rect::from_min_size(r.min + vec2(14.0, 14.0), vec2(32.0, 32.0));
    paint_icon(ui.painter(), ic, icon, if hov { ACCENT } else { MUTED });
    ui.painter().text(
        pos2(r.left() + 60.0, r.top() + 21.0),
        Align2::LEFT_CENTER,
        title,
        semibold(14.5),
        TEXT,
    );
    ui.painter().text(
        pos2(r.left() + 60.0, r.top() + 41.0),
        Align2::LEFT_CENTER,
        detail,
        regular(12.5),
        MUTED,
    );
    let ch = Rect::from_center_size(pos2(r.right() - 24.0, r.center().y), vec2(14.0, 14.0));
    paint_icon(
        ui.painter(),
        ch,
        Icon::Next,
        if hov { ACCENT } else { BORDER_STRONG },
    );
    resp.on_hover_cursor(egui::CursorIcon::PointingHand)
}
