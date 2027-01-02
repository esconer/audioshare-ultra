//! Studio Console v4 Design System & Vector UI Primitives for AudioShare Ultra Desktop.
//!
//! Neutral Carbon-Obsidian dark theme + authentic Braun Warm Aluminum light theme
//! with dark recessed hardware wells for meters, EQ, Spatial Role, and Drift Scope.
//! All icons are painted with `egui::Painter` so no platform font fallback can
//! ever produce tofu boxes.

use std::borrow::Cow;
use std::cell::RefCell;
use std::collections::VecDeque;
use std::fmt::Write as _;
use std::ops::RangeInclusive;
use std::sync::Arc;

use audioshare_protocol::sync_and_eq::ChannelRole;
use eframe::egui;
use qrcode::{Color as QrColor, QrCode};

/// Central Studio Console v4 palette, derived once per frame from dark/light mode.
#[allow(dead_code)]
pub struct Palette {
    // Architectural surfaces
    pub bg_well: egui::Color32,
    pub bg_deck: egui::Color32,
    pub card_fill: egui::Color32,     // bg_bay
    pub card_stroke: egui::Color32,   // seam
    pub seam_strong: egui::Color32,
    pub inner_fill: egui::Color32,    // recessed well / ctrl
    pub ctrl_fill: egui::Color32,
    pub ctrl_hover: egui::Color32,

    // Typography inks
    pub ink_primary: egui::Color32,
    pub muted_text: egui::Color32,    // ink_secondary
    pub ink_meta: egui::Color32,      // ink_tertiary

    // 92/8 Signal colors
    pub sig_emerald: egui::Color32,
    pub sig_cyan: egui::Color32,
    pub sig_violet: egui::Color32,
    pub sig_amber: egui::Color32,
    pub sig_crimson: egui::Color32,

    // Hardware instrument wells & faders (dark recessed in BOTH themes)
    pub meter_well: egui::Color32,
    pub meter_tick: egui::Color32,
    pub fader_groove: egui::Color32,
    pub fader_cap: egui::Color32,
    pub fader_cap_line: egui::Color32,

    // Semantic aliases
    pub accent: egui::Color32,
    pub ok_bg: egui::Color32,
    pub ok_fg: egui::Color32,
    pub warn_bg: egui::Color32,
    pub warn_fg: egui::Color32,
    pub danger: egui::Color32,
}

impl Palette {
    pub fn for_mode(dark: bool) -> Self {
        if dark {
            Self {
                // Neutral Carbon-Obsidian (Zero Tailwind Blue-Slate)
                bg_well: egui::Color32::from_rgb(0x07, 0x08, 0x0A),
                bg_deck: egui::Color32::from_rgb(0x0C, 0x0E, 0x11),
                card_fill: egui::Color32::from_rgb(0x12, 0x15, 0x1A),
                card_stroke: egui::Color32::from_rgb(0x22, 0x26, 0x2E),
                seam_strong: egui::Color32::from_rgb(0x32, 0x38, 0x44),
                inner_fill: egui::Color32::from_rgb(0x07, 0x08, 0x0A),
                ctrl_fill: egui::Color32::from_rgb(0x19, 0x1D, 0x24),
                ctrl_hover: egui::Color32::from_rgb(0x21, 0x27, 0x30),

                ink_primary: egui::Color32::from_rgb(0xF2, 0xF4, 0xF7),
                muted_text: egui::Color32::from_rgb(0x9B, 0xA3, 0xB0),
                ink_meta: egui::Color32::from_rgb(0x84, 0x8D, 0x9B),

                sig_emerald: egui::Color32::from_rgb(0x16, 0xC7, 0x84),
                sig_cyan: egui::Color32::from_rgb(0x29, 0xB6, 0xF6),
                sig_violet: egui::Color32::from_rgb(0xA7, 0x8B, 0xFA),
                sig_amber: egui::Color32::from_rgb(0xF5, 0xA6, 0x23),
                sig_crimson: egui::Color32::from_rgb(0xEF, 0x44, 0x44),

                meter_well: egui::Color32::from_rgb(0x07, 0x08, 0x0A),
                meter_tick: egui::Color32::from_rgb(0x7C, 0x86, 0x96),
                fader_groove: egui::Color32::from_rgb(0x07, 0x08, 0x0A),
                fader_cap: egui::Color32::from_rgb(0xE6, 0xE9, 0xEF),
                fader_cap_line: egui::Color32::from_rgb(0x0C, 0x0E, 0x11),

                accent: egui::Color32::from_rgb(0x29, 0xB6, 0xF6),
                ok_bg: egui::Color32::from_rgba_unmultiplied(0x16, 0xC7, 0x84, 34),
                ok_fg: egui::Color32::from_rgb(0x16, 0xC7, 0x84),
                warn_bg: egui::Color32::from_rgba_unmultiplied(0xF5, 0xA6, 0x23, 36),
                warn_fg: egui::Color32::from_rgb(0xF5, 0xA6, 0x23),
                danger: egui::Color32::from_rgb(0xEF, 0x44, 0x44),
            }
        } else {
            Self {
                // Authentic Braun / Teenage Engineering Warm Anodized Aluminum
                bg_well: egui::Color32::from_rgb(0xDE, 0xDC, 0xD6),
                bg_deck: egui::Color32::from_rgb(0xEC, 0xEA, 0xE4),
                card_fill: egui::Color32::from_rgb(0xF5, 0xF4, 0xF0),
                card_stroke: egui::Color32::from_rgb(0xCF, 0xCB, 0xC2),
                seam_strong: egui::Color32::from_rgb(0xB5, 0xB0, 0xA5),
                inner_fill: egui::Color32::from_rgb(0xE5, 0xE2, 0xDA),
                ctrl_fill: egui::Color32::from_rgb(0xE5, 0xE2, 0xDA),
                ctrl_hover: egui::Color32::from_rgb(0xDA, 0xD6, 0xCC),

                ink_primary: egui::Color32::from_rgb(0x15, 0x17, 0x1A),
                muted_text: egui::Color32::from_rgb(0x52, 0x57, 0x60),
                ink_meta: egui::Color32::from_rgb(0x5E, 0x64, 0x70),

                sig_emerald: egui::Color32::from_rgb(0x0E, 0x9F, 0x6E),
                sig_cyan: egui::Color32::from_rgb(0x02, 0x84, 0xC7),
                sig_violet: egui::Color32::from_rgb(0x7C, 0x3A, 0xED),
                sig_amber: egui::Color32::from_rgb(0xD9, 0x77, 0x06),
                sig_crimson: egui::Color32::from_rgb(0xDC, 0x26, 0x26),

                // Dark recessed hardware wells preserve 100% LED/curve contrast in daylight
                meter_well: egui::Color32::from_rgb(0x11, 0x13, 0x17),
                meter_tick: egui::Color32::from_rgb(0x7A, 0x82, 0x8F),
                fader_groove: egui::Color32::from_rgb(0xC9, 0xC5, 0xBB),
                fader_cap: egui::Color32::from_rgb(0x1C, 0x1F, 0x24),
                fader_cap_line: egui::Color32::from_rgb(0xF5, 0xF4, 0xF0),

                accent: egui::Color32::from_rgb(0x02, 0x84, 0xC7),
                ok_bg: egui::Color32::from_rgba_unmultiplied(0x0E, 0x9F, 0x6E, 30),
                ok_fg: egui::Color32::from_rgb(0x0E, 0x9F, 0x6E),
                warn_bg: egui::Color32::from_rgba_unmultiplied(0xD9, 0x77, 0x06, 34),
                warn_fg: egui::Color32::from_rgb(0xB4, 0x53, 0x09),
                danger: egui::Color32::from_rgb(0xDC, 0x26, 0x26),
            }
        }
    }
}

#[inline]
pub fn with_alpha(c: egui::Color32, alpha: u8) -> egui::Color32 {
    egui::Color32::from_rgba_unmultiplied(c.r(), c.g(), c.b(), alpha)
}

pub fn warn_banner(ui: &mut egui::Ui, p: &Palette, add_contents: impl FnOnce(&mut egui::Ui)) {
    egui::Frame::new()
        .fill(p.warn_bg)
        .stroke(egui::Stroke::new(1.0, p.sig_amber))
        .corner_radius(egui::CornerRadius::same(5))
        .inner_margin(egui::Margin::symmetric(10, 6))
        .show(ui, |ui| {
            ui.horizontal_wrapped(add_contents);
        });
}

pub fn toggle_pill(
    ui: &mut egui::Ui,
    label: &str,
    active: bool,
    accent: egui::Color32,
    p: &Palette,
) -> egui::Response {
    let btn = egui::Button::new(
        egui::RichText::new(label)
            .size(10.5)
            .strong()
            .color(if active { accent } else { p.muted_text }),
    )
    .fill(if active { with_alpha(accent, 36) } else { p.ctrl_fill })
    .stroke(egui::Stroke::new(1.0, if active { accent } else { p.seam_strong }))
    .corner_radius(egui::CornerRadius::same(4));
    ui.add(btn)
}

fn draw_hardware_well(painter: &egui::Painter, rect: egui::Rect, p: &Palette) {
    painter.rect_filled(rect, egui::CornerRadius::same(4), p.meter_well);
    painter.rect_stroke(
        rect,
        egui::CornerRadius::same(4),
        egui::Stroke::new(1.0, p.card_stroke),
        egui::StrokeKind::Inside,
    );
}

pub fn apply_studio_theme(ctx: &egui::Context, dark_mode: bool) {
    let p = Palette::for_mode(dark_mode);
    let mut style = (*ctx.global_style()).clone();
    style.spacing.item_spacing = egui::vec2(7.0, 7.0);
    style.spacing.window_margin = egui::Margin::same(14);
    style.spacing.button_padding = egui::vec2(10.0, 5.0);
    style.visuals = if dark_mode {
        let mut v = egui::Visuals::dark();
        v.panel_fill = p.bg_deck;
        v.window_fill = p.card_fill;
        v.window_stroke = egui::Stroke::new(1.0, p.seam_strong);
        v.window_corner_radius = egui::CornerRadius::same(6);
        v.faint_bg_color = p.ctrl_fill;
        v.extreme_bg_color = p.bg_well;
        v.override_text_color = Some(p.ink_primary);
        v.selection.bg_fill = egui::Color32::from_rgba_unmultiplied(0x29, 0xB6, 0xF6, 52);
        v.selection.stroke = egui::Stroke::new(1.0, p.sig_cyan);

        v.widgets.noninteractive.bg_fill = p.card_fill;
        v.widgets.noninteractive.bg_stroke = egui::Stroke::new(1.0, p.card_stroke);
        v.widgets.noninteractive.fg_stroke = egui::Stroke::new(1.0, p.ink_primary);
        v.widgets.noninteractive.corner_radius = egui::CornerRadius::same(6);

        v.widgets.inactive.bg_fill = p.ctrl_fill;
        v.widgets.inactive.weak_bg_fill = p.ctrl_fill;
        v.widgets.inactive.bg_stroke = egui::Stroke::new(1.0, p.seam_strong);
        v.widgets.inactive.fg_stroke = egui::Stroke::new(1.0, p.ink_primary);
        v.widgets.inactive.corner_radius = egui::CornerRadius::same(4);

        v.widgets.hovered.bg_fill = p.ctrl_hover;
        v.widgets.hovered.weak_bg_fill = p.ctrl_hover;
        v.widgets.hovered.bg_stroke = egui::Stroke::new(1.0, p.sig_cyan);
        v.widgets.hovered.fg_stroke = egui::Stroke::new(1.0, p.ink_primary);
        v.widgets.hovered.corner_radius = egui::CornerRadius::same(4);

        v.widgets.active.bg_fill = egui::Color32::from_rgb(0x26, 0x2D, 0x38);
        v.widgets.active.bg_stroke = egui::Stroke::new(1.0, p.sig_cyan);
        v.widgets.active.fg_stroke = egui::Stroke::new(1.0, p.ink_primary);
        v.widgets.active.corner_radius = egui::CornerRadius::same(4);
        v
    } else {
        let mut v = egui::Visuals::light();
        v.panel_fill = p.bg_deck;
        v.window_fill = p.card_fill;
        v.window_stroke = egui::Stroke::new(1.0, p.seam_strong);
        v.window_corner_radius = egui::CornerRadius::same(6);
        v.faint_bg_color = p.ctrl_fill;
        v.extreme_bg_color = egui::Color32::WHITE;
        v.override_text_color = Some(p.ink_primary);
        v.selection.bg_fill = egui::Color32::from_rgba_unmultiplied(0x02, 0x84, 0xC7, 45);
        v.selection.stroke = egui::Stroke::new(1.0, p.sig_cyan);

        v.widgets.noninteractive.bg_fill = p.card_fill;
        v.widgets.noninteractive.bg_stroke = egui::Stroke::new(1.0, p.card_stroke);
        v.widgets.noninteractive.fg_stroke = egui::Stroke::new(1.0, p.ink_primary);
        v.widgets.noninteractive.corner_radius = egui::CornerRadius::same(6);

        v.widgets.inactive.bg_fill = p.ctrl_fill;
        v.widgets.inactive.weak_bg_fill = p.ctrl_fill;
        v.widgets.inactive.bg_stroke = egui::Stroke::new(1.0, p.seam_strong);
        v.widgets.inactive.fg_stroke = egui::Stroke::new(1.0, p.ink_primary);
        v.widgets.inactive.corner_radius = egui::CornerRadius::same(4);

        v.widgets.hovered.bg_fill = p.ctrl_hover;
        v.widgets.hovered.weak_bg_fill = p.ctrl_hover;
        v.widgets.hovered.bg_stroke = egui::Stroke::new(1.0, p.sig_cyan);
        v.widgets.hovered.fg_stroke = egui::Stroke::new(1.0, p.ink_primary);
        v.widgets.hovered.corner_radius = egui::CornerRadius::same(4);

        v.widgets.active.bg_fill = p.bg_well;
        v.widgets.active.bg_stroke = egui::Stroke::new(1.0, p.sig_cyan);
        v.widgets.active.fg_stroke = egui::Stroke::new(1.0, p.ink_primary);
        v.widgets.active.corner_radius = egui::CornerRadius::same(4);
        v
    };
    ctx.set_global_style(style);
}

// ---------------------------------------------------------------------------
// Vector Icon Painters (Zero OS Font / Tofu Risk)
// ---------------------------------------------------------------------------

pub fn paint_play_icon(painter: &egui::Painter, center: egui::Pos2, size: f32, color: egui::Color32) {
    let r = size * 0.5;
    let pts = vec![
        egui::pos2(center.x - r * 0.65, center.y - r * 0.85),
        egui::pos2(center.x + r * 0.95, center.y),
        egui::pos2(center.x - r * 0.65, center.y + r * 0.85),
    ];
    painter.add(egui::Shape::convex_polygon(pts, color, egui::Stroke::NONE));
}

pub fn paint_stop_icon(painter: &egui::Painter, center: egui::Pos2, size: f32, color: egui::Color32) {
    let rect = egui::Rect::from_center_size(center, egui::vec2(size * 0.78, size * 0.78));
    painter.rect_filled(rect, egui::CornerRadius::same(2), color);
}

pub fn paint_chevron(painter: &egui::Painter, center: egui::Pos2, open: bool, color: egui::Color32) {
    let stroke = egui::Stroke::new(1.6_f32, color);
    if open {
        painter.line_segment(
            [
                egui::pos2(center.x - 4.0, center.y - 2.0),
                egui::pos2(center.x, center.y + 2.5),
            ],
            stroke,
        );
        painter.line_segment(
            [
                egui::pos2(center.x, center.y + 2.5),
                egui::pos2(center.x + 4.0, center.y - 2.0),
            ],
            stroke,
        );
    } else {
        painter.line_segment(
            [
                egui::pos2(center.x - 2.0, center.y - 4.0),
                egui::pos2(center.x + 2.5, center.y),
            ],
            stroke,
        );
        painter.line_segment(
            [
                egui::pos2(center.x + 2.5, center.y),
                egui::pos2(center.x - 2.0, center.y + 4.0),
            ],
            stroke,
        );
    }
}

pub fn paint_lock_icon(painter: &egui::Painter, center: egui::Pos2, color: egui::Color32) {
    let body = egui::Rect::from_center_size(
        egui::pos2(center.x, center.y + 2.0),
        egui::vec2(8.5, 6.5),
    );
    painter.rect_filled(body, egui::CornerRadius::same(2), color);
    let shackle = egui::Stroke::new(1.5_f32, color);
    painter.line_segment(
        [
            egui::pos2(center.x - 2.5, center.y - 1.0),
            egui::pos2(center.x - 2.5, center.y - 4.0),
        ],
        shackle,
    );
    painter.line_segment(
        [
            egui::pos2(center.x + 2.5, center.y - 1.0),
            egui::pos2(center.x + 2.5, center.y - 4.0),
        ],
        shackle,
    );
    painter.line_segment(
        [
            egui::pos2(center.x - 2.5, center.y - 4.0),
            egui::pos2(center.x + 2.5, center.y - 4.0),
        ],
        shackle,
    );
}

pub fn paint_broadcast_icon(painter: &egui::Painter, center: egui::Pos2, color: egui::Color32) {
    let stroke = egui::Stroke::new(1.5, color);
    painter.circle_filled(center, 2.2, color);
    for r in [5.5_f32, 8.5] {
        // Left and right broadcast wave brackets
        for side in [-1.0_f32, 1.0] {
            let pts: Vec<egui::Pos2> = (-2..=2)
                .map(|k| {
                    let a = (k as f32) * 0.28;
                    egui::pos2(center.x + side * r * a.cos(), center.y + r * a.sin())
                })
                .collect();
            painter.add(egui::Shape::line(pts, stroke));
        }
    }
}

pub fn paint_listen_icon(painter: &egui::Painter, center: egui::Pos2, color: egui::Color32) {
    let stroke = egui::Stroke::new(1.6, color);
    // Headphone headband arc
    let pts: Vec<egui::Pos2> = (0..=8)
        .map(|i| {
            let t = std::f32::consts::PI * (1.0 + i as f32 / 8.0);
            egui::pos2(center.x + 7.0 * t.cos(), center.y + 1.0 + 7.0 * t.sin())
        })
        .collect();
    painter.add(egui::Shape::line(pts, stroke));
    // Left & right earcups
    painter.rect_filled(
        egui::Rect::from_center_size(egui::pos2(center.x - 6.8, center.y + 3.5), egui::vec2(3.2, 6.0)),
        egui::CornerRadius::same(1),
        color,
    );
    painter.rect_filled(
        egui::Rect::from_center_size(egui::pos2(center.x + 6.8, center.y + 3.5), egui::vec2(3.2, 6.0)),
        egui::CornerRadius::same(1),
        color,
    );
}

pub fn paint_phone_mic_icon(painter: &egui::Painter, center: egui::Pos2, color: egui::Color32) {
    let stroke = egui::Stroke::new(1.5, color);
    let capsule = egui::Rect::from_center_size(
        egui::pos2(center.x, center.y - 2.5),
        egui::vec2(5.4, 8.6),
    );
    painter.rect_stroke(capsule, egui::CornerRadius::same(3), stroke, egui::StrokeKind::Middle);
    // U-cradle
    let pts: Vec<egui::Pos2> = (0..=6)
        .map(|i| {
            let t = std::f32::consts::PI * (i as f32 / 6.0);
            egui::pos2(center.x + 5.2 * t.cos(), center.y - 0.5 + 5.0 * t.sin())
        })
        .collect();
    painter.add(egui::Shape::line(pts, stroke));
    painter.line_segment(
        [egui::pos2(center.x, center.y + 4.5), egui::pos2(center.x, center.y + 7.5)],
        stroke,
    );
    painter.line_segment(
        [egui::pos2(center.x - 3.5, center.y + 7.5), egui::pos2(center.x + 3.5, center.y + 7.5)],
        stroke,
    );
}

pub fn paint_network_icon(painter: &egui::Painter, center: egui::Pos2, color: egui::Color32) {
    let stroke = egui::Stroke::new(1.4, color);
    let top = egui::pos2(center.x, center.y - 5.5);
    let bl = egui::pos2(center.x - 6.0, center.y + 5.0);
    let br = egui::pos2(center.x + 6.0, center.y + 5.0);
    painter.line_segment([top, bl], stroke);
    painter.line_segment([top, br], stroke);
    painter.line_segment([bl, br], stroke);
    for pt in [top, bl, br] {
        painter.circle_filled(pt, 2.3, color);
    }
}

pub fn paint_prefs_icon(painter: &egui::Painter, center: egui::Pos2, color: egui::Color32) {
    let stroke = egui::Stroke::new(1.5, color);
    for (dy, knob_x) in [(-4.5_f32, -2.5_f32), (0.0, 3.0), (4.5, -1.0)] {
        let y = center.y + dy;
        painter.line_segment(
            [egui::pos2(center.x - 7.0, y), egui::pos2(center.x + 7.0, y)],
            stroke,
        );
        painter.circle_filled(egui::pos2(center.x + knob_x, y), 2.1, color);
    }
}

pub fn paint_power_icon(painter: &egui::Painter, center: egui::Pos2, color: egui::Color32) {
    let stroke = egui::Stroke::new(1.55, color);
    let r = 5.8_f32;
    // Open circle arc leaving a clean gap at the top for the vertical power stem
    let start_deg = -52.0_f32;
    let end_deg = 232.0_f32;
    let steps = 18;
    let pts: Vec<egui::Pos2> = (0..=steps)
        .map(|i| {
            let deg = start_deg + (end_deg - start_deg) * (i as f32 / steps as f32);
            let rad = deg.to_radians();
            egui::pos2(center.x + r * rad.cos(), center.y + r * rad.sin())
        })
        .collect();
    painter.add(egui::Shape::line(pts, stroke));
    painter.line_segment(
        [
            egui::pos2(center.x, center.y - 7.2),
            egui::pos2(center.x, center.y - 0.8),
        ],
        stroke,
    );
}

/// Paint the AudioShare Ultra "Studio Bridge" brand mark matching
/// `assets/icons/app-icon-studio-bridge.svg` and `build_studio_window_icon()`:
/// left cyan transmission arc, right emerald receiver arc, and three center
/// stereo lock bars (cyan, white, emerald).
pub fn paint_brand_mark(painter: &egui::Painter, rect: egui::Rect, p: &Palette) {
    let s = rect.width().min(rect.height()) / 512.0;
    let pt = |x: f32, y: f32| egui::pos2(rect.left() + x * s, rect.top() + y * s);
    let radius = (112.0 * s).round().clamp(3.0, 255.0) as u8;

    painter.rect_filled(rect, egui::CornerRadius::same(radius), p.meter_well);
    painter.rect_stroke(
        rect,
        egui::CornerRadius::same(radius),
        egui::Stroke::new(1.0, p.seam_strong),
        egui::StrokeKind::Inside,
    );

    let arc_stroke = (28.0 * s).max(1.4);
    let arc_r = 140.0 * s;
    const STEPS: usize = 16;

    // Left transmission arc (PC Host): center (220, 256), angles +90 deg -> +270 deg
    let left_center = pt(220.0, 256.0);
    let mut left_pts = [egui::Pos2::ZERO; STEPS + 1];
    for (i, slot) in left_pts.iter_mut().enumerate() {
        let t = i as f32 / STEPS as f32;
        let a = std::f32::consts::FRAC_PI_2 + t * std::f32::consts::PI;
        *slot = egui::pos2(left_center.x + arc_r * a.cos(), left_center.y + arc_r * a.sin());
    }
    let left_stroke = egui::Stroke::new(arc_stroke, p.sig_cyan);
    for pair in left_pts.windows(2) {
        painter.line_segment([pair[0], pair[1]], left_stroke);
    }

    // Right receiver arc (Android Client): center (292, 256), angles -90 deg -> +90 deg
    let right_center = pt(292.0, 256.0);
    let mut right_pts = [egui::Pos2::ZERO; STEPS + 1];
    for (i, slot) in right_pts.iter_mut().enumerate() {
        let t = i as f32 / STEPS as f32;
        let a = -std::f32::consts::FRAC_PI_2 + t * std::f32::consts::PI;
        *slot = egui::pos2(right_center.x + arc_r * a.cos(), right_center.y + arc_r * a.sin());
    }
    let right_stroke = egui::Stroke::new(arc_stroke, p.sig_emerald);
    for pair in right_pts.windows(2) {
        painter.line_segment([pair[0], pair[1]], right_stroke);
    }

    // Center stereo lock bars: x in {204, 256, 308}, width 24, heights {96, 184, 96}
    let bar_w = (24.0 * s).max(1.5);
    let bar_r = (bar_w * 0.5).round().clamp(1.0, 255.0) as u8;
    painter.rect_filled(
        egui::Rect::from_center_size(pt(204.0, 256.0), egui::vec2(bar_w, (96.0 * s).max(4.5))),
        egui::CornerRadius::same(bar_r),
        p.sig_cyan,
    );
    painter.rect_filled(
        egui::Rect::from_center_size(pt(256.0, 256.0), egui::vec2(bar_w, (184.0 * s).max(8.5))),
        egui::CornerRadius::same(bar_r),
        egui::Color32::from_rgb(0xF2, 0xF4, 0xF7),
    );
    painter.rect_filled(
        egui::Rect::from_center_size(pt(308.0, 256.0), egui::vec2(bar_w, (96.0 * s).max(4.5))),
        egui::CornerRadius::same(bar_r),
        p.sig_emerald,
    );
}

// ---------------------------------------------------------------------------
// Hardware Buttons, Containers, Pills, Switches & Drawers
// ---------------------------------------------------------------------------

/// Tactile rectangular ON AIR hardware latching switch (lit emerald top LED bar when live).
pub fn hardware_on_air_switch(
    ui: &mut egui::Ui,
    dark_mode: bool,
    is_live: bool,
    start_lbl: &str,
    stop_lbl: &str,
) -> bool {
    let p = Palette::for_mode(dark_mode);
    let desired = egui::vec2(156.0, 38.0);
    let (rect, resp) = ui.allocate_exact_size(desired, egui::Sense::click());
    let (fill, stroke, text_col) = if is_live {
        let base = if dark_mode {
            egui::Color32::from_rgb(0x13, 0x26, 0x1E)
        } else {
            egui::Color32::from_rgb(0xDF, 0xF3, 0xEA)
        };
        let fill = if resp.hovered() {
            base.linear_multiply(1.08)
        } else {
            base
        };
        (fill, egui::Stroke::new(1.0, p.sig_emerald), p.sig_emerald)
    } else {
        let fill = if resp.hovered() {
            p.ctrl_hover
        } else {
            p.ctrl_fill
        };
        (fill, egui::Stroke::new(1.0, p.seam_strong), p.ink_primary)
    };
    let painter = ui.painter();
    painter.rect_filled(rect, egui::CornerRadius::same(4), fill);
    painter.rect_stroke(
        rect,
        egui::CornerRadius::same(4),
        stroke,
        egui::StrokeKind::Inside,
    );
    // Top hardware LED strip (bright emerald when live, muted graphite when standby)
    let led_rect = egui::Rect::from_min_max(
        egui::pos2(rect.left() + 8.0, rect.top() + 3.0),
        egui::pos2(rect.right() - 8.0, rect.top() + 5.5),
    );
    painter.rect_filled(
        led_rect,
        egui::CornerRadius::same(1),
        if is_live { p.sig_emerald } else { p.seam_strong },
    );
    let icon_center = egui::pos2(rect.left() + 18.0, rect.center().y + 2.0);
    if is_live {
        paint_stop_icon(painter, icon_center, 9.0, text_col);
    } else {
        paint_play_icon(painter, icon_center, 9.5, text_col);
    }
    let label = if is_live { stop_lbl } else { start_lbl };
    painter.text(
        egui::pos2(rect.left() + 31.0, rect.center().y + 2.0),
        egui::Align2::LEFT_CENTER,
        label,
        egui::FontId::proportional(12.5),
        text_col,
    );
    resp.clicked()
}

/// Flush rack bay container (`6px` radius, `1px` architectural seam, zero SaaS shadows).
pub fn studio_card<R>(
    ui: &mut egui::Ui,
    dark_mode: bool,
    add_contents: impl FnOnce(&mut egui::Ui) -> R,
) -> egui::InnerResponse<R> {
    let p = Palette::for_mode(dark_mode);
    egui::Frame::NONE
        .fill(p.card_fill)
        .stroke(egui::Stroke::new(1.0_f32, p.card_stroke))
        .corner_radius(egui::CornerRadius::same(6))
        .inner_margin(egui::Margin::same(12))
        .show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            add_contents(ui)
        })
}

/// Primary Console Hero Bay (zero radial hero blobs; crisp 1px emerald accent border when live).
pub fn hero_stage_card<R>(
    ui: &mut egui::Ui,
    dark_mode: bool,
    is_live: bool,
    _vu_pct: u8,
    add_contents: impl FnOnce(&mut egui::Ui) -> R,
) -> egui::InnerResponse<R> {
    let p = Palette::for_mode(dark_mode);
    egui::Frame::NONE
        .fill(p.card_fill)
        .stroke(egui::Stroke::new(
            1.0_f32,
            if is_live {
                with_alpha(p.sig_emerald, 135)
            } else {
                p.card_stroke
            },
        ))
        .corner_radius(egui::CornerRadius::same(6))
        .inner_margin(egui::Margin::same(12))
        .show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            add_contents(ui)
        })
}

/// Hardware segmented quality selector (`6px` outer well, `4px` inner indicator).
pub fn segmented_mode_bar(
    ui: &mut egui::Ui,
    dark_mode: bool,
    selected_idx: usize,
    items: &[(&str, &str)],
    id_salt: egui::Id,
) -> Option<usize> {
    let p = Palette::for_mode(dark_mode);
    segmented_mode_bar_accented(ui, dark_mode, selected_idx, items, &[p.sig_emerald], id_salt)
}

/// Hardware segmented selector with hover feedback and per-segment accent colors.
pub fn segmented_mode_bar_accented(
    ui: &mut egui::Ui,
    dark_mode: bool,
    selected_idx: usize,
    items: &[(&str, &str)],
    accents: &[egui::Color32],
    id_salt: egui::Id,
) -> Option<usize> {
    let p = Palette::for_mode(dark_mode);
    let anim_id = id_salt.with("mode_seg_anim");
    let mut clicked = None;
    let active_accent = accents
        .get(selected_idx)
        .copied()
        .or_else(|| accents.first().copied())
        .unwrap_or(p.sig_emerald);
    egui::Frame::NONE
        .fill(p.bg_well)
        .stroke(egui::Stroke::new(1.0_f32, p.card_stroke))
        .corner_radius(egui::CornerRadius::same(6))
        .inner_margin(egui::Margin::same(3))
        .show(ui, |ui| {
            let total_w = ui.available_width();
            let seg_w = total_w / (items.len().max(1) as f32);
            let (full_rect, _) =
                ui.allocate_exact_size(egui::vec2(total_w, 42.0), egui::Sense::hover());
            let anim_idx =
                ui.ctx()
                    .animate_value_with_time(anim_id, selected_idx as f32, 0.14);
            let pill_rect = egui::Rect::from_min_size(
                egui::pos2(full_rect.left() + anim_idx * seg_w, full_rect.top()),
                egui::vec2(seg_w, full_rect.height()),
            );
            let active_fill = with_alpha(active_accent, if dark_mode { 38 } else { 32 });
            for (idx, _) in items.iter().enumerate() {
                let r = egui::Rect::from_min_size(
                    egui::pos2(full_rect.left() + idx as f32 * seg_w, full_rect.top()),
                    egui::vec2(seg_w, full_rect.height()),
                );
                let resp = ui
                    .interact(r, id_salt.with(("seg", idx)), egui::Sense::click())
                    .on_hover_cursor(egui::CursorIcon::PointingHand);
                if resp.hovered() && idx != selected_idx {
                    ui.painter().rect_filled(
                        r.shrink(1.5),
                        egui::CornerRadius::same(4),
                        p.ctrl_hover,
                    );
                }
                if resp.clicked() {
                    clicked = Some(idx);
                }
            }
            ui.painter().rect_filled(
                pill_rect.shrink(1.5),
                egui::CornerRadius::same(4),
                active_fill,
            );
            ui.painter().rect_stroke(
                pill_rect.shrink(1.5),
                egui::CornerRadius::same(4),
                egui::Stroke::new(1.0, active_accent),
                egui::StrokeKind::Inside,
            );
            for (idx, (title, sub)) in items.iter().enumerate() {
                let r = egui::Rect::from_min_size(
                    egui::pos2(full_rect.left() + idx as f32 * seg_w, full_rect.top()),
                    egui::vec2(seg_w, full_rect.height()),
                );
                let is_sel = idx == selected_idx;
                let title_col = if is_sel { active_accent } else { p.ink_primary };
                ui.painter().text(
                    egui::pos2(r.center().x, r.top() + 13.0),
                    egui::Align2::CENTER_CENTER,
                    *title,
                    egui::FontId::proportional(12.0),
                    title_col,
                );
                ui.painter().text(
                    egui::pos2(r.center().x, r.top() + 29.0),
                    egui::Align2::CENTER_CENTER,
                    *sub,
                    egui::FontId::monospace(9.5),
                    if is_sel { p.ink_primary } else { p.muted_text },
                );
            }
        });
    clicked
}

/// Compact monospace telemetry micro-badge (`3px` radius, subtle tinted border).
pub fn micro_badge(ui: &mut egui::Ui, text: &str, bg: egui::Color32, fg: egui::Color32) {
    egui::Frame::NONE
        .fill(bg)
        .stroke(egui::Stroke::new(1.0, with_alpha(fg, 88)))
        .corner_radius(egui::CornerRadius::same(3))
        .inner_margin(egui::Margin::symmetric(5, 2))
        .show(ui, |ui| {
            ui.label(egui::RichText::new(text).size(9.5).monospace().strong().color(fg));
        });
}

pub fn status_pill(ui: &mut egui::Ui, text: &str, bg: egui::Color32, fg: egui::Color32) {
    egui::Frame::NONE
        .fill(bg)
        .corner_radius(egui::CornerRadius::same(4))
        .inner_margin(egui::Margin::symmetric(7, 3))
        .show(ui, |ui| {
            ui.label(egui::RichText::new(text).color(fg).size(10.5).strong());
        });
}

/// Prominent, dismissible warning banner styled to match the studio palette.
pub fn dismissible_warning_banner(ui: &mut egui::Ui, dark_mode: bool, text: &str) -> bool {
    let p = Palette::for_mode(dark_mode);
    let mut dismissed = false;
    egui::Frame::NONE
        .fill(p.warn_bg)
        .stroke(egui::Stroke::new(1.0_f32, p.sig_amber))
        .corner_radius(egui::CornerRadius::same(6))
        .inner_margin(egui::Margin::symmetric(10, 7))
        .show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            ui.horizontal(|ui| {
                let text_w = (ui.available_width() - 32.0).max(120.0);
                ui.allocate_ui_with_layout(
                    egui::vec2(text_w, 0.0),
                    egui::Layout::top_down(egui::Align::Min),
                    |ui| {
                        ui.label(
                            egui::RichText::new(text)
                                .color(p.warn_fg)
                                .size(11.5)
                                .strong(),
                        );
                    },
                );
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui
                        .small_button("×")
                        .on_hover_text("Dismiss banner")
                        .clicked()
                    {
                        dismissed = true;
                    }
                });
            });
        });
    dismissed
}

pub fn metric_tile(ui: &mut egui::Ui, dark_mode: bool, label: &str, value: &str) {
    let p = Palette::for_mode(dark_mode);
    egui::Frame::NONE
        .fill(p.bg_well)
        .stroke(egui::Stroke::new(1.0_f32, p.card_stroke))
        .corner_radius(egui::CornerRadius::same(4))
        .inner_margin(egui::Margin::symmetric(9, 6))
        .show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            ui.vertical(|ui| {
                ui.spacing_mut().item_spacing.y = 2.0;
                ui.label(egui::RichText::new(label).size(10.0).color(p.muted_text));
                ui.monospace(egui::RichText::new(value).size(12.0).strong().color(p.ink_primary));
            });
        });
}

pub fn pill_switch(ui: &mut egui::Ui, dark_mode: bool, on: &mut bool) -> egui::Response {
    let p = Palette::for_mode(dark_mode);
    let desired_size = egui::vec2(34.0, 18.0);
    let (rect, mut response) = ui.allocate_exact_size(desired_size, egui::Sense::click());
    if response.clicked() {
        *on = !*on;
        response.mark_changed();
    }
    if ui.is_rect_visible(rect) {
        let how_on = ui.ctx().animate_bool(response.id, *on);
        let bg_off = p.seam_strong;
        let bg_on = p.sig_emerald;
        let bg = egui::Color32::from_rgb(
            (bg_off.r() as f32 + (bg_on.r() as f32 - bg_off.r() as f32) * how_on) as u8,
            (bg_off.g() as f32 + (bg_on.g() as f32 - bg_off.g() as f32) * how_on) as u8,
            (bg_off.b() as f32 + (bg_on.b() as f32 - bg_off.b() as f32) * how_on) as u8,
        );
        ui.painter()
            .rect_filled(rect, egui::CornerRadius::same(4), bg);
        let thumb_w = 12.0;
        let x0 = rect.left() + 3.0 + (rect.width() - thumb_w - 6.0) * how_on;
        let thumb = egui::Rect::from_min_size(
            egui::pos2(x0, rect.top() + 3.0),
            egui::vec2(thumb_w, rect.height() - 6.0),
        );
        ui.painter()
            .rect_filled(thumb, egui::CornerRadius::same(2), egui::Color32::WHITE);
    }
    response
}

pub fn setting_switch_row(
    ui: &mut egui::Ui,
    dark_mode: bool,
    title: &str,
    subtitle: &str,
    value: &mut bool,
) -> bool {
    let p = Palette::for_mode(dark_mode);
    let mut changed = false;
    egui::Frame::NONE
        .fill(p.ctrl_fill)
        .stroke(egui::Stroke::new(1.0_f32, p.card_stroke))
        .corner_radius(egui::CornerRadius::same(4))
        .inner_margin(egui::Margin::symmetric(10, 7))
        .show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            ui.horizontal(|ui| {
                let text_w = (ui.available_width() - 44.0).max(80.0);
                ui.allocate_ui_with_layout(
                    egui::vec2(text_w, 0.0),
                    egui::Layout::top_down(egui::Align::Min),
                    |ui| {
                        ui.spacing_mut().item_spacing.y = 1.0;
                        ui.label(egui::RichText::new(title).size(12.0).strong().color(p.ink_primary));
                        ui.label(egui::RichText::new(subtitle).size(10.5).color(p.muted_text));
                    },
                );
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if pill_switch(ui, dark_mode, value).changed() {
                        changed = true;
                    }
                });
            });
        });
    changed
}

pub fn pill_choice(ui: &mut egui::Ui, dark_mode: bool, selected: bool, label: &str) -> bool {
    pill_choice_colored(ui, dark_mode, selected, label, None)
}

pub fn pill_choice_colored(
    ui: &mut egui::Ui,
    dark_mode: bool,
    selected: bool,
    label: &str,
    signal_accent: Option<egui::Color32>,
) -> bool {
    let p = Palette::for_mode(dark_mode);
    let accent = signal_accent.unwrap_or(p.sig_cyan);
    let (fill, stroke, text_col) = if selected {
        (
            with_alpha(accent, 36),
            egui::Stroke::new(1.0_f32, accent),
            accent,
        )
    } else {
        (
            p.ctrl_fill,
            egui::Stroke::new(1.0_f32, p.seam_strong),
            p.muted_text,
        )
    };
    ui.add(
        egui::Button::new(egui::RichText::new(label).size(11.5).strong().color(text_col))
            .fill(fill)
            .stroke(stroke)
            .corner_radius(egui::CornerRadius::same(4)),
    )
    .clicked()
}

pub fn drawer_header(
    ui: &mut egui::Ui,
    dark_mode: bool,
    open: &mut bool,
    title: &str,
    summary_pills: &[&str],
) {
    let p = Palette::for_mode(dark_mode);
    let bg = if *open { p.ctrl_fill } else { p.card_fill };
    let stroke = if *open {
        egui::Stroke::new(1.0_f32, p.seam_strong)
    } else {
        egui::Stroke::new(1.0_f32, p.card_stroke)
    };

    let resp = egui::Frame::NONE
        .fill(bg)
        .stroke(stroke)
        .corner_radius(egui::CornerRadius::same(6))
        .inner_margin(egui::Margin::symmetric(12, 8))
        .show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            ui.horizontal(|ui| {
                let (chev_rect, _) =
                    ui.allocate_exact_size(egui::vec2(12.0, 12.0), egui::Sense::hover());
                paint_chevron(ui.painter(), chev_rect.center(), *open, p.muted_text);
                ui.label(egui::RichText::new(title).size(12.5).strong().color(p.ink_primary));
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    for &pill in summary_pills.iter().rev() {
                        status_pill(ui, pill, p.bg_well, p.muted_text);
                    }
                });
            });
        })
        .response;

    if ui
        .interact(resp.rect, resp.id.with("drawer_toggle"), egui::Sense::click())
        .clicked()
    {
        *open = !*open;
    }
}

// ---------------------------------------------------------------------------
// Studio Instruments: Calibrated Logarithmic Mono PPM Meter
// ---------------------------------------------------------------------------

/// Convert engine's `0..=100` sqrt-compressed peak percent (`vu_peak_percent`)
/// into calibrated logarithmic dBFS (`-60.0..=0.0`).
pub fn vu_pct_to_dbfs(vu_pct: u8) -> f32 {
    let clamped = vu_pct.min(100);
    if clamped == 0 {
        return -60.0;
    }
    let linear_peak = (clamped as f32 / 100.0).powi(2);
    (20.0 * linear_peak.log10()).clamp(-60.0, 0.0)
}

/// Map dBFS (`-48.0..=0.0`) linearly onto meter bar fraction (`0.0..=1.0`).
pub fn dbfs_to_meter_norm(db: f32) -> f32 {
    ((db + 48.0) / 48.0).clamp(0.0, 1.0)
}

/// Stateful IEC-style mono PPM meter with 1000 ms peak-hold hang + clickable CLIP latch.
#[derive(Clone, Debug)]
pub struct PpmMeterState {
    pub current_db: f32,
    pub peak_hold_db: f32,
    pub peak_hold_hang_secs: f32,
    pub clip_latched: bool,
}

impl Default for PpmMeterState {
    fn default() -> Self {
        Self {
            current_db: -60.0,
            peak_hold_db: -60.0,
            peak_hold_hang_secs: 0.0,
            clip_latched: false,
        }
    }
}

impl PpmMeterState {
    pub fn reset(&mut self) {
        self.current_db = -60.0;
        self.peak_hold_db = -60.0;
        self.peak_hold_hang_secs = 0.0;
        self.clip_latched = false;
    }

    /// Update calibrated PPM ballistics from real engine `AtomicU8` peak percent.
    pub fn update(&mut self, vu_pct: u8, active: bool, dt_secs: f32) {
        let dt = dt_secs.clamp(0.0, 0.25);
        if !active {
            self.current_db = -60.0;
            self.peak_hold_db = (self.peak_hold_db - 48.0 * dt).max(-60.0);
            self.peak_hold_hang_secs = 0.0;
            return;
        }
        let target_db = vu_pct_to_dbfs(vu_pct);
        if target_db >= self.current_db {
            self.current_db = target_db;
        } else {
            // Smooth PPM fall (~36 dB/s)
            self.current_db = (self.current_db - 36.0 * dt).max(target_db);
        }
        if target_db >= self.peak_hold_db {
            self.peak_hold_db = target_db;
            self.peak_hold_hang_secs = 1.0; // 1000 ms peak-hold hang
        } else if self.peak_hold_hang_secs > 0.0 {
            self.peak_hold_hang_secs = (self.peak_hold_hang_secs - dt).max(0.0);
        } else {
            self.peak_hold_db = (self.peak_hold_db - 24.0 * dt).max(self.current_db);
        }
        if target_db >= -0.5 || vu_pct >= 98 {
            self.clip_latched = true;
        }
    }

    pub fn formatted_dbfs(&self, active: bool) -> Cow<'static, str> {
        if !active {
            Cow::Borrowed("--.- dBFS")
        } else if self.current_db > -58.0 {
            Cow::Owned(format!("{:>5.1} dBFS", self.current_db))
        } else {
            Cow::Borrowed("  -∞ dBFS")
        }
    }

    /// True while either the live needle or the peak-hold tick is above the noise floor.
    pub fn has_motion(&self) -> bool {
        self.current_db > -59.5 || self.peak_hold_db > -59.5
    }
}

/// Calibrated logarithmic mono `-48..0 dBFS` PPM meter in a dark recessed hardware well,
/// with 1s peak-hold tick and clickable `CLIP` latch.
pub fn draw_calibrated_ppm_meter(
    ui: &mut egui::Ui,
    dark_mode: bool,
    state: &mut PpmMeterState,
    active: bool,
    dbfs_label: &str,
) {
    let p = Palette::for_mode(dark_mode);
    ui.horizontal(|ui| {
        let bar_w = (ui.available_width() - 118.0).max(110.0);
        let (full_rect, _) = ui.allocate_exact_size(egui::vec2(bar_w, 26.0), egui::Sense::hover());
        let painter = ui.painter();

        // Dark recessed hardware well in BOTH dark and Braun light themes
        painter.rect_filled(full_rect, egui::CornerRadius::same(4), p.meter_well);
        painter.rect_stroke(
            full_rect,
            egui::CornerRadius::same(4),
            egui::Stroke::new(1.0, p.card_stroke),
            egui::StrokeKind::Inside,
        );

        let inner = egui::Rect::from_min_max(
            egui::pos2(full_rect.left() + 4.0, full_rect.top() + 3.0),
            egui::pos2(full_rect.right() - 4.0, full_rect.top() + 13.5),
        );
        let segs = 40usize;
        let gap = 1.5_f32;
        let seg_w = ((inner.width() - gap * (segs as f32 - 1.0)) / segs as f32).max(1.5);
        let cur_norm = if active {
            dbfs_to_meter_norm(state.current_db)
        } else {
            0.0
        };
        let peak_norm = if active {
            dbfs_to_meter_norm(state.peak_hold_db)
        } else {
            0.0
        };

        for i in 0..segs {
            let frac = (i + 1) as f32 / segs as f32;
            let db_pos = -48.0 + frac * 48.0;
            let lit_col = if db_pos >= -1.5 {
                egui::Color32::from_rgb(0xEF, 0x44, 0x44)
            } else if db_pos >= -6.0 {
                egui::Color32::from_rgb(0xF5, 0xA6, 0x23)
            } else {
                egui::Color32::from_rgb(0x16, 0xC7, 0x84)
            };
            let col = if frac <= cur_norm {
                lit_col
            } else {
                egui::Color32::from_rgb(0x1A, 0x1E, 0x26)
            };
            let x = inner.left() + i as f32 * (seg_w + gap);
            let seg_rect = egui::Rect::from_min_size(
                egui::pos2(x, inner.top()),
                egui::vec2(seg_w, inner.height()),
            );
            painter.rect_filled(seg_rect, egui::CornerRadius::same(1), col);
        }

        // 1000 ms peak-hold 2px tick
        if active && peak_norm > 0.02 {
            let px = (inner.left() + peak_norm * inner.width()).min(inner.right() - 2.0);
            let tick_col = if state.peak_hold_db >= -1.5 {
                egui::Color32::from_rgb(0xEF, 0x44, 0x44)
            } else {
                egui::Color32::from_rgb(0xF2, 0xF4, 0xF7)
            };
            painter.rect_filled(
                egui::Rect::from_min_size(
                    egui::pos2(px, inner.top() - 1.0),
                    egui::vec2(2.0, inner.height() + 2.0),
                ),
                egui::CornerRadius::ZERO,
                tick_col,
            );
        }

        // Engraved dBFS ticks (-48, -36, -24, -12, -6, -3, 0)
        let tick_y = inner.bottom() + 1.5;
        for (db_tick, lbl) in [
            (-48.0_f32, "-48"),
            (-36.0, "-36"),
            (-24.0, "-24"),
            (-12.0, "-12"),
            (-6.0, "-6"),
            (-3.0, "-3"),
            (0.0, "0"),
        ] {
            let frac = dbfs_to_meter_norm(db_tick);
            let align = if frac <= 0.01 {
                egui::Align2::LEFT_TOP
            } else if frac >= 0.99 {
                egui::Align2::RIGHT_TOP
            } else {
                egui::Align2::CENTER_TOP
            };
            painter.text(
                egui::pos2(inner.left() + frac * inner.width(), tick_y),
                align,
                lbl,
                egui::FontId::monospace(8.0),
                p.meter_tick,
            );
        }

        // Compact dBFS readout (preformatted once per frame by caller)
        ui.label(
            egui::RichText::new(dbfs_label)
                .monospace()
                .size(10.5)
                .color(if active { p.ink_primary } else { p.muted_text }),
        );

        // Clickable CLIP latch
        let (clip_fill, clip_fg, clip_stroke) = if state.clip_latched {
            (
                p.sig_crimson,
                egui::Color32::WHITE,
                egui::Stroke::new(1.0, p.sig_crimson),
            )
        } else {
            (
                p.ctrl_fill,
                p.ink_meta,
                egui::Stroke::new(1.0, p.card_stroke),
            )
        };
        if ui
            .add(
                egui::Button::new(egui::RichText::new("CLIP").monospace().size(9.5).strong().color(clip_fg))
                    .fill(clip_fill)
                    .stroke(clip_stroke)
                    .corner_radius(egui::CornerRadius::same(3)),
            )
            .on_hover_text("Click to clear peak CLIP latch")
            .clicked()
        {
            state.clip_latched = false;
        }
    });
}

#[allow(dead_code)]
fn vu_segment_counts(vu_pct: u8, peak_hold_pct: f32, segments: usize) -> (usize, Option<usize>) {
    let clamped_vu = (vu_pct as usize).min(100);
    let active_segs = (clamped_vu * segments).div_ceil(100).min(segments);
    let hold_seg = if peak_hold_pct > 2.0 {
        let clamped_peak = peak_hold_pct.clamp(0.0, 100.0) as usize;
        Some(
            (clamped_peak * segments)
                .div_ceil(100)
                .saturating_sub(1)
                .min(segments - 1),
        )
    } else {
        None
    };
    (active_segs, hold_seg)
}

fn quantize_fader_db(t: f32, min: f32, max: f32) -> f32 {
    let span = (max - min).max(1e-4);
    (((min + t.clamp(0.0, 1.0) * span) * 2.0).round() * 0.5).clamp(min, max)
}

const FADER_FINE_DRAG_SCALE: f32 = 0.2;

fn quantize_fader_fine(t: f32, min: f32, max: f32, fine: bool) -> f32 {
    let span = (max - min).max(1e-4);
    let raw = min + t.clamp(0.0, 1.0) * span;
    if fine {
        ((raw * 10.0).round() * 0.1).clamp(min, max)
    } else {
        quantize_fader_db(t, min, max)
    }
}

fn apply_fine_drag_delta(
    current: f32,
    drag_delta_x: f32,
    rail_width: f32,
    min: f32,
    max: f32,
) -> f32 {
    let span = (max - min).max(1e-4);
    let dt = (drag_delta_x / rail_width.max(1.0)) * FADER_FINE_DRAG_SCALE;
    (current + dt * span).clamp(min, max)
}

// ---------------------------------------------------------------------------
// Machined Console Fader (Rectangular Cap, Active/Bipolar Fill, 0 dB Detent)
// ---------------------------------------------------------------------------

/// Interaction state returned by console faders and the parametric EQ so callers
/// can push live audio atomics immediately on `changed` while persisting config
/// to disk only on `committed` (drag release or discrete click/double-click).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct FaderResponse {
    pub changed: bool,
    pub committed: bool,
}

/// Machined horizontal console fader (`egui::Painter`).
/// Double-click resets to `default_val`; Shift+drag enables `0.1` fine trim.
pub fn machined_fader(
    ui: &mut egui::Ui,
    dark_mode: bool,
    value: &mut f32,
    range: RangeInclusive<f32>,
    default_val: f32,
    accent: egui::Color32,
) -> FaderResponse {
    let p = Palette::for_mode(dark_mode);
    let mut changed = false;
    let min = *range.start();
    let max = *range.end();
    let span = (max - min).max(1e-4);
    let track_w = ui.available_width().max(110.0);
    let (rect, resp) =
        ui.allocate_exact_size(egui::vec2(track_w, 22.0), egui::Sense::click_and_drag());

    let fine = ui.input(|i| i.modifiers.shift);
    let fine_acc_id = resp.id.with("fine_drag_acc");
    let rail_width = (rect.width() - 16.0).max(1.0);
    if resp.double_clicked() {
        ui.ctx().data_mut(|d| d.remove::<f32>(fine_acc_id));
        let clamped_def = default_val.clamp(min, max);
        if (clamped_def - *value).abs() > 1e-4 {
            *value = clamped_def;
            changed = true;
        }
    } else if resp.dragged() && fine {
        // Real 0.2x relative pointer-delta fine trim. Persist the unrounded
        // fractional accumulator in egui temp memory so 1 px Shift+drag frames
        // still accumulate cleanly on integer-backed faders (e.g. Gain, Trim).
        let base = ui
            .ctx()
            .data(|d| d.get_temp::<f32>(fine_acc_id))
            .filter(|&acc| (acc - *value).abs() <= 1.0)
            .unwrap_or(*value);
        let next_acc = apply_fine_drag_delta(base, resp.drag_delta().x, rail_width, min, max);
        ui.ctx().data_mut(|d| d.insert_temp(fine_acc_id, next_acc));
        let next = ((next_acc * 10.0).round() * 0.1).clamp(min, max);
        if (next - *value).abs() > 1e-4 {
            *value = next;
            changed = true;
        }
    } else if resp.dragged() || resp.clicked() {
        ui.ctx().data_mut(|d| d.remove::<f32>(fine_acc_id));
        if let Some(pos) = resp.interact_pointer_pos() {
            let t = ((pos.x - (rect.left() + 8.0)) / rail_width).clamp(0.0, 1.0);
            let next = quantize_fader_fine(t, min, max, fine);
            if (next - *value).abs() > 1e-4 {
                *value = next;
                changed = true;
            }
        }
    } else {
        ui.ctx().data_mut(|d| d.remove::<f32>(fine_acc_id));
    }

    let painter = ui.painter();
    let rail = egui::Rect::from_min_max(
        egui::pos2(rect.left() + 8.0, rect.center().y - 2.0),
        egui::pos2(rect.right() - 8.0, rect.center().y + 2.0),
    );
    painter.rect_filled(rail, egui::CornerRadius::same(2), p.fader_groove);
    painter.rect_stroke(
        rail,
        egui::CornerRadius::same(2),
        egui::Stroke::new(0.75, p.card_stroke),
        egui::StrokeKind::Inside,
    );

    let is_bipolar = min < 0.0 && max > 0.0;
    let origin_t = if is_bipolar {
        ((0.0 - min) / span).clamp(0.0, 1.0)
    } else {
        0.0
    };
    let val_t = ((*value - min) / span).clamp(0.0, 1.0);
    let origin_x = rail.left() + origin_t * rail.width();
    let val_x = rail.left() + val_t * rail.width();

    let fill = egui::Rect::from_min_max(
        egui::pos2(origin_x.min(val_x), rail.top()),
        egui::pos2(origin_x.max(val_x), rail.bottom()),
    );
    painter.rect_filled(fill, egui::CornerRadius::same(2), accent);

    // 0 dB center detent hairline
    if is_bipolar {
        painter.line_segment(
            [
                egui::pos2(origin_x, rail.top() - 4.0),
                egui::pos2(origin_x, rail.bottom() + 4.0),
            ],
            egui::Stroke::new(1.0_f32, p.seam_strong),
        );
    }

    // Machined rectangular studio fader cap (14x20px) + recessed center indicator line
    let cap_w = if resp.hovered() || resp.dragged() {
        15.0
    } else {
        13.0
    };
    let cap_rect = egui::Rect::from_center_size(
        egui::pos2(val_x, rect.center().y),
        egui::vec2(cap_w, 18.0),
    );
    painter.rect_filled(cap_rect, egui::CornerRadius::same(3), p.fader_cap);
    painter.rect_stroke(
        cap_rect,
        egui::CornerRadius::same(3),
        egui::Stroke::new(
            1.0,
            if resp.dragged() { accent } else { p.seam_strong },
        ),
        egui::StrokeKind::Inside,
    );
    painter.line_segment(
        [
            egui::pos2(val_x, cap_rect.top() + 3.0),
            egui::pos2(val_x, cap_rect.bottom() - 3.0),
        ],
        egui::Stroke::new(1.5, p.fader_cap_line),
    );

    let committed = resp.drag_stopped() || (changed && !resp.dragged());
    let _ = resp.on_hover_text("Double-click to reset · Shift+drag for fine trim");
    FaderResponse { changed, committed }
}

pub fn studio_fader_row(
    ui: &mut egui::Ui,
    dark_mode: bool,
    title: &str,
    freq_badge: &str,
    value: &mut f32,
    range: RangeInclusive<f32>,
) -> FaderResponse {
    let p = Palette::for_mode(dark_mode);
    let mut changed = false;
    let mut committed = false;
    ui.vertical(|ui| {
        ui.spacing_mut().item_spacing.y = 3.0;
        ui.horizontal(|ui| {
            ui.label(egui::RichText::new(title).size(11.5).strong().color(p.ink_primary));
            if !freq_badge.is_empty() {
                status_pill(ui, freq_badge, p.bg_well, p.muted_text);
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let is_boosted = value.abs() >= 0.05;
                let (bg, fg) = if is_boosted {
                    (
                        with_alpha(p.sig_cyan, 36),
                        p.sig_cyan,
                    )
                } else {
                    (p.bg_well, p.muted_text)
                };
                let db_btn = egui::Button::new(
                    egui::RichText::new(format!("{:+.1} dB", *value))
                        .monospace()
                        .size(10.5)
                        .strong()
                        .color(fg),
                )
                .fill(bg)
                .stroke(egui::Stroke::new(1.0, if is_boosted { p.sig_cyan } else { p.card_stroke }))
                .corner_radius(egui::CornerRadius::same(4));
                if ui
                    .add(db_btn)
                    .on_hover_text("Click or double-click fader to reset to 0.0 dB")
                    .clicked()
                {
                    *value = 0.0;
                    changed = true;
                    committed = true;
                }
            });
        });
        let fader = machined_fader(ui, dark_mode, value, range, 0.0, p.sig_cyan);
        changed |= fader.changed;
        committed |= fader.committed;
    });
    ui.add_space(2.0);
    FaderResponse { changed, committed }
}

// ---------------------------------------------------------------------------
// Signal-Flow Micro-Schematic (Broadcast Hero Top Strip)
// ---------------------------------------------------------------------------

#[allow(clippy::too_many_arguments)]
pub fn draw_signal_flow_schematic(
    ui: &mut egui::Ui,
    dark_mode: bool,
    active: bool,
    source_label: &str,
    codec_label: &str,
    port: u16,
    peers: usize,
    warn_node: bool,
) {
    let p = Palette::for_mode(dark_mode);
    let w = ui.available_width().max(240.0);
    let (rect, _) = ui.allocate_exact_size(egui::vec2(w, 26.0), egui::Sense::hover());
    let painter = ui.painter();

    painter.rect_filled(rect, egui::CornerRadius::same(4), p.bg_well);
    painter.rect_stroke(
        rect,
        egui::CornerRadius::same(4),
        egui::Stroke::new(1.0, p.card_stroke),
        egui::StrokeKind::Inside,
    );

    let wire_col = if warn_node {
        p.sig_amber
    } else if active {
        p.sig_emerald
    } else {
        p.seam_strong
    };

    struct StackBuf<const N: usize> {
        buf: [u8; N],
        len: usize,
    }
    impl<const N: usize> StackBuf<N> {
        const fn new() -> Self {
            Self { buf: [0; N], len: 0 }
        }
        fn as_str(&self) -> &str {
            std::str::from_utf8(&self.buf[..self.len]).unwrap_or("")
        }
    }
    impl<const N: usize> std::fmt::Write for StackBuf<N> {
        fn write_str(&mut self, s: &str) -> std::fmt::Result {
            let bytes = s.as_bytes();
            let avail = N.saturating_sub(self.len);
            let n = bytes.len().min(avail);
            self.buf[self.len..self.len + n].copy_from_slice(&bytes[..n]);
            self.len += n;
            Ok(())
        }
    }

    let mut udp_buf = StackBuf::<24>::new();
    let _ = write!(&mut udp_buf, "UDP {port}");
    let mut peers_buf = StackBuf::<32>::new();
    let _ = write!(
        &mut peers_buf,
        "{peers} {}",
        if peers == 1 { "Peer" } else { "Peers" }
    );
    let nodes: [&str; 4] = [
        source_label,
        codec_label,
        udp_buf.as_str(),
        peers_buf.as_str(),
    ];

    let step = rect.width() / nodes.len() as f32;
    let avail_w = (step - 16.0).max(24.0);
    let max_chars = ((avail_w / 5.8).floor() as usize).max(4);
    let cy = rect.center().y;
    for (idx, text) in nodes.iter().enumerate() {
        let x0 = rect.left() + idx as f32 * step + 6.0;
        let x1 = rect.left() + (idx + 1) as f32 * step - 6.0;
        let cx = (x0 + x1) * 0.5;
        let col = if idx == 0 && warn_node {
            p.sig_amber
        } else if active {
            if idx == 3 && peers > 0 {
                p.sig_emerald
            } else {
                p.ink_primary
            }
        } else {
            p.muted_text
        };
        let display_text = truncate_schematic_label_cow(text, max_chars);
        let node_clip = egui::Rect::from_min_max(
            egui::pos2((x0 + 2.0).min(cx), rect.top()),
            egui::pos2((x1 - 2.0).max(cx), rect.bottom()),
        );
        painter.with_clip_rect(node_clip).text(
            egui::pos2(cx, cy),
            egui::Align2::CENTER_CENTER,
            display_text.as_ref(),
            egui::FontId::monospace(9.5),
            col,
        );
        if idx + 1 < nodes.len() {
            let arrow_x = rect.left() + (idx + 1) as f32 * step;
            painter.line_segment(
                [egui::pos2(arrow_x - 6.0, cy), egui::pos2(arrow_x + 4.0, cy)],
                egui::Stroke::new(1.2, wire_col),
            );
            painter.line_segment(
                [egui::pos2(arrow_x + 1.0, cy - 2.5), egui::pos2(arrow_x + 4.0, cy)],
                egui::Stroke::new(1.2, wire_col),
            );
            painter.line_segment(
                [egui::pos2(arrow_x + 1.0, cy + 2.5), egui::pos2(arrow_x + 4.0, cy)],
                egui::Stroke::new(1.2, wire_col),
            );
        }
    }
}

/// Zero-allocation-when-untruncated variant of [`truncate_schematic_label`].
pub fn truncate_schematic_label_cow(label: &str, max_chars: usize) -> Cow<'_, str> {
    if max_chars == 0 {
        return Cow::Borrowed("");
    }
    if label.chars().count() <= max_chars {
        return Cow::Borrowed(label);
    }
    if max_chars == 1 {
        return Cow::Borrowed("…");
    }
    let mut out = String::with_capacity(label.len().min(max_chars * 4));
    for ch in label.chars().take(max_chars - 1) {
        out.push(ch);
    }
    let trimmed_len = out.trim_end().len();
    out.truncate(trimmed_len);
    out.push('…');
    Cow::Owned(out)
}

/// Truncates a signal-flow schematic node label to at most `max_chars` Unicode
/// scalar values, appending `'…'` when truncated so long isolated app names
/// never collide with adjacent arrows at minimum window width (760px).
#[cfg_attr(not(test), allow(dead_code))]
pub fn truncate_schematic_label(label: &str, max_chars: usize) -> String {
    truncate_schematic_label_cow(label, max_chars).into_owned()
}

// ---------------------------------------------------------------------------
// FabFilter-Grade Calibrated Parametric EQ (Zero Fake FFT, 22pt Hit Radius)
// ---------------------------------------------------------------------------

const EQ_BAND_X: [f32; 3] = [0.16, 0.54, 0.84];
const EQ_BAND_LABELS: [&str; 3] = ["90 Hz", "2.5 kHz", "10 kHz"];
const EQ_BAND_SIGMAS: [f32; 3] = [0.14, 0.15, 0.14];
const EQ_CURVE_STEPS: usize = 64;
pub const EQ_HIT_RADIUS_PT: f32 = 22.0;

/// Precomputed 65-point Gaussian weights for the 3 EQ bands (eliminates 195 `exp()` calls/frame).
fn eq_curve_weights() -> &'static [[f32; 3]; EQ_CURVE_STEPS + 1] {
    static WEIGHTS: std::sync::OnceLock<[[f32; 3]; EQ_CURVE_STEPS + 1]> =
        std::sync::OnceLock::new();
    WEIGHTS.get_or_init(|| {
        let mut table = [[0.0_f32; 3]; EQ_CURVE_STEPS + 1];
        for (i, row) in table.iter_mut().enumerate() {
            let u = i as f32 / EQ_CURVE_STEPS as f32;
            for (b, weight) in row.iter_mut().enumerate() {
                let d = (u - EQ_BAND_X[b]) / EQ_BAND_SIGMAS[b];
                *weight = (-0.5 * d * d).exp();
            }
        }
        table
    })
}

/// Evaluate the smooth 3-band EQ transfer curve in dB at normalized log-freq `u in 0..=1`.
#[cfg_attr(not(test), allow(dead_code))]
pub fn eval_eq_curve(u: f32, bands_db: [f32; 3], bypass: bool) -> f32 {
    if bypass {
        return 0.0;
    }
    let mut sum = 0.0_f32;
    for i in 0..3 {
        let d = (u - EQ_BAND_X[i]) / EQ_BAND_SIGMAS[i];
        sum += bands_db[i] * (-0.5 * d * d).exp();
    }
    sum.clamp(-14.0, 14.0)
}

/// Strict `22.0 pt` Euclidean hit-test against the 3 EQ band node centers.
pub fn eq_hit_test(pointer: egui::Pos2, node_positions: [egui::Pos2; 3], radius_pt: f32) -> Option<usize> {
    let mut best: Option<(usize, f32)> = None;
    for (idx, pos) in node_positions.iter().enumerate() {
        let dist = pointer.distance(*pos);
        if dist <= radius_pt && best.map(|(_, d)| dist < d).unwrap_or(true) {
            best = Some((idx, dist));
        }
    }
    best.map(|(idx, _)| idx)
}

/// Draw calibrated 3-band Parametric EQ in a dark hardware well (NO fake FFT).
/// Supports strict 22pt node drag, double-click node reset to 0.0 dB, and floating drag dB badge.
#[allow(clippy::too_many_arguments)]
pub fn draw_parametric_eq(
    ui: &mut egui::Ui,
    dark_mode: bool,
    bass_db: &mut f32,
    presence_db: &mut f32,
    treble_db: &mut f32,
    preamp_db: f32,
    bypass: bool,
    active_drag_band: &mut Option<usize>,
) -> FaderResponse {
    let p = Palette::for_mode(dark_mode);
    let mut changed = false;
    let mut committed = false;
    let width = ui.available_width().max(240.0);
    let height = 152.0_f32;
    let (rect, resp) = ui.allocate_exact_size(egui::vec2(width, height), egui::Sense::click_and_drag());

    let pad_l = 32.0;
    let pad_r = 10.0;
    let pad_t = 14.0;
    let pad_b = 18.0;
    let plot_w = (rect.width() - pad_l - pad_r).max(40.0);
    let plot_h = (rect.height() - pad_t - pad_b).max(40.0);

    let db_to_y = |db: f32| rect.top() + pad_t + ((12.0 - db) / 24.0) * plot_h;
    let y_to_db = |y: f32| {
        let raw = 12.0 - ((y - (rect.top() + pad_t)) / plot_h) * 24.0;
        ((raw.clamp(-12.0, 12.0) * 2.0).round() * 0.5).clamp(-12.0, 12.0)
    };

    let mut bands = [*bass_db, *presence_db, *treble_db];
    let node_positions = [
        egui::pos2(rect.left() + pad_l + EQ_BAND_X[0] * plot_w, db_to_y(if bypass { 0.0 } else { bands[0] })),
        egui::pos2(rect.left() + pad_l + EQ_BAND_X[1] * plot_w, db_to_y(if bypass { 0.0 } else { bands[1] })),
        egui::pos2(rect.left() + pad_l + EQ_BAND_X[2] * plot_w, db_to_y(if bypass { 0.0 } else { bands[2] })),
    ];

    let hover_band = if bypass {
        None
    } else {
        resp.hover_pos()
            .and_then(|pos| eq_hit_test(pos, node_positions, EQ_HIT_RADIUS_PT))
    };

    if !bypass {
        if resp.drag_started() {
            if let Some(pos) = resp.interact_pointer_pos() {
                *active_drag_band = eq_hit_test(pos, node_positions, EQ_HIT_RADIUS_PT);
            }
        }
        if resp.dragged() {
            if let (Some(idx), Some(pos)) = (*active_drag_band, resp.interact_pointer_pos()) {
                let next = y_to_db(pos.y);
                if (next - bands[idx]).abs() > 1e-4 {
                    bands[idx] = next;
                    changed = true;
                }
            }
        }
        let was_dragging_band = active_drag_band.is_some();
        if (resp.drag_stopped() || !resp.dragged()) && !resp.is_pointer_button_down_on() {
            *active_drag_band = None;
        }
        if resp.double_clicked() {
            if let Some(pos) = resp.interact_pointer_pos() {
                if let Some(idx) = eq_hit_test(pos, node_positions, EQ_HIT_RADIUS_PT) {
                    bands[idx] = 0.0;
                    changed = true;
                    committed = true;
                }
            }
        }
        if (was_dragging_band && resp.drag_stopped()) || (changed && !resp.dragged()) {
            committed = true;
        }
    } else {
        *active_drag_band = None;
    }

    if changed {
        *bass_db = bands[0];
        *presence_db = bands[1];
        *treble_db = bands[2];
    }

    let painter = ui.painter();
    draw_hardware_well(painter, rect, &p);

    // Horizontal dB Grid (+12, +6, 0, -6, -12) — static labels, zero per-frame format!
    for (db, lbl) in [(12, "+12"), (6, "+6"), (0, "0"), (-6, "-6"), (-12, "-12")] {
        let y = db_to_y(db as f32);
        let col = if db == 0 {
            egui::Color32::from_rgb(0x32, 0x38, 0x44)
        } else {
            egui::Color32::from_rgb(0x1A, 0x1E, 0x26)
        };
        painter.line_segment(
            [
                egui::pos2(rect.left() + pad_l, y),
                egui::pos2(rect.right() - pad_r, y),
            ],
            egui::Stroke::new(if db == 0 { 1.2 } else { 0.8 }, col),
        );
        painter.text(
            egui::pos2(rect.left() + pad_l - 4.0, y),
            egui::Align2::RIGHT_CENTER,
            lbl,
            egui::FontId::monospace(8.5),
            if db == 0 {
                egui::Color32::from_rgb(0x9B, 0xA3, 0xB0)
            } else {
                p.meter_tick
            },
        );
    }

    // Vertical log-Hz Grid (50..20k)
    for (frac, lbl) in [
        (0.06_f32, "50"),
        (0.16, "100"),
        (0.28, "200"),
        (0.40, "500"),
        (0.50, "1k"),
        (0.60, "2k"),
        (0.73, "5k"),
        (0.84, "10k"),
        (0.95, "20k"),
    ] {
        let x = rect.left() + pad_l + frac * plot_w;
        painter.line_segment(
            [
                egui::pos2(x, rect.top() + pad_t),
                egui::pos2(x, rect.bottom() - pad_b),
            ],
            egui::Stroke::new(0.8, egui::Color32::from_rgb(0x16, 0x1A, 0x22)),
        );
        painter.text(
            egui::pos2(x, rect.bottom() - 4.0),
            egui::Align2::CENTER_BOTTOM,
            lbl,
            egui::FontId::monospace(8.0),
            p.meter_tick,
        );
    }

    // Dashed True-Peak Limiter Ceiling Line (reacts to Pre-Amp gain)
    let ceil_db = (11.7 - preamp_db.max(0.0)).max(-6.0);
    let ceil_y = db_to_y(ceil_db);
    let ceil_col = if preamp_db > 6.0 {
        egui::Color32::from_rgb(0xF5, 0xA6, 0x23)
    } else {
        egui::Color32::from_rgba_unmultiplied(0xEF, 0x44, 0x44, 115)
    };
    let mut dx = rect.left() + pad_l;
    while dx < rect.right() - pad_r {
        let seg_end = (dx + 5.0).min(rect.right() - pad_r);
        painter.line_segment(
            [egui::pos2(dx, ceil_y), egui::pos2(seg_end, ceil_y)],
            egui::Stroke::new(1.0, ceil_col),
        );
        dx += 9.0;
    }

    // Smooth EQ transfer curve + translucent cyan fill under curve (zero fake FFT)
    let zero_y = db_to_y(0.0);
    let curve_col = if bypass {
        egui::Color32::from_rgb(0x60, 0x68, 0x76)
    } else {
        egui::Color32::from_rgb(0x29, 0xB6, 0xF6)
    };
    let fill_col = if bypass {
        egui::Color32::from_rgba_unmultiplied(0x60, 0x68, 0x76, 18)
    } else {
        egui::Color32::from_rgba_unmultiplied(0x29, 0xB6, 0xF6, 30)
    };

    #[derive(Clone, Copy, PartialEq, Eq)]
    struct EqCurveCacheKey {
        bass_bits: u32,
        pres_bits: u32,
        treb_bits: u32,
        bypass: bool,
        dark_mode: bool,
        rect_bits: [u32; 4],
    }
    struct EqCurveCacheEntry {
        key: EqCurveCacheKey,
        mesh: Arc<egui::Mesh>,
        curve_pts: [egui::Pos2; EQ_CURVE_STEPS + 1],
    }
    thread_local! {
        static EQ_CURVE_CACHE: RefCell<Option<EqCurveCacheEntry>> = const { RefCell::new(None) };
    }

    let cache_key = EqCurveCacheKey {
        bass_bits: bands[0].to_bits(),
        pres_bits: bands[1].to_bits(),
        treb_bits: bands[2].to_bits(),
        bypass,
        dark_mode,
        rect_bits: [
            rect.min.x.to_bits(),
            rect.min.y.to_bits(),
            rect.max.x.to_bits(),
            rect.max.y.to_bits(),
        ],
    };

    let (cached_mesh, cached_pts) = EQ_CURVE_CACHE.with(|cell| {
        let mut slot = cell.borrow_mut();
        if let Some(ref entry) = *slot {
            if entry.key == cache_key {
                return (Arc::clone(&entry.mesh), entry.curve_pts);
            }
        }
        let weights = eq_curve_weights();
        let mut curve_pts = [egui::Pos2::ZERO; EQ_CURVE_STEPS + 1];
        for (i, w) in weights.iter().enumerate() {
            let u = i as f32 / EQ_CURVE_STEPS as f32;
            let x = rect.left() + pad_l + u * plot_w;
            let db = if bypass {
                0.0
            } else {
                (bands[0] * w[0] + bands[1] * w[1] + bands[2] * w[2]).clamp(-14.0, 14.0)
            };
            curve_pts[i] = egui::pos2(x, db_to_y(db));
        }
        // Vertical translucent fill strips between curve and 0 dB line
        let mut mesh = egui::Mesh::default();
        mesh.vertices.reserve(EQ_CURVE_STEPS * 4);
        mesh.indices.reserve(EQ_CURVE_STEPS * 6);
        for pair in curve_pts.windows(2) {
            let a = pair[0];
            let b = pair[1];
            let base = mesh.vertices.len() as u32;
            mesh.colored_vertex(a, fill_col);
            mesh.colored_vertex(b, fill_col);
            mesh.colored_vertex(egui::pos2(b.x, zero_y), egui::Color32::TRANSPARENT);
            mesh.colored_vertex(egui::pos2(a.x, zero_y), egui::Color32::TRANSPARENT);
            mesh.add_triangle(base, base + 1, base + 2);
            mesh.add_triangle(base, base + 2, base + 3);
        }
        let mesh_arc = Arc::new(mesh);
        *slot = Some(EqCurveCacheEntry {
            key: cache_key,
            mesh: Arc::clone(&mesh_arc),
            curve_pts,
        });
        (mesh_arc, curve_pts)
    });

    painter.add(egui::Shape::Mesh(cached_mesh));
    let curve_stroke = egui::Stroke::new(2.0, curve_col);
    for pair in cached_pts.windows(2) {
        painter.line_segment([pair[0], pair[1]], curve_stroke);
    }

    // Direct-drag band nodes + floating drag readout pill
    let updated_nodes = [
        egui::pos2(rect.left() + pad_l + EQ_BAND_X[0] * plot_w, db_to_y(if bypass { 0.0 } else { bands[0] })),
        egui::pos2(rect.left() + pad_l + EQ_BAND_X[1] * plot_w, db_to_y(if bypass { 0.0 } else { bands[1] })),
        egui::pos2(rect.left() + pad_l + EQ_BAND_X[2] * plot_w, db_to_y(if bypass { 0.0 } else { bands[2] })),
    ];
    for (idx, pos) in updated_nodes.iter().enumerate() {
        let is_drag = *active_drag_band == Some(idx);
        let is_active = is_drag || hover_band == Some(idx);
        painter.line_segment(
            [egui::pos2(pos.x, zero_y), *pos],
            egui::Stroke::new(1.0, egui::Color32::from_rgba_unmultiplied(0x29, 0xB6, 0xF6, 90)),
        );
        let r = if is_active { 6.5 } else { 5.0 };
        painter.circle_filled(
            *pos,
            r,
            if bypass {
                egui::Color32::from_rgb(0x60, 0x68, 0x76)
            } else if is_active {
                egui::Color32::from_rgb(0xF2, 0xF4, 0xF7)
            } else {
                egui::Color32::from_rgb(0x29, 0xB6, 0xF6)
            },
        );
        painter.circle_stroke(*pos, r, egui::Stroke::new(1.8, p.meter_well));

        if is_drag {
            let val = bands[idx];
            let txt = format!("{} · {:+.1} dB", EQ_BAND_LABELS[idx], val);
            let badge_w = 104.0;
            let bx = (pos.x - badge_w * 0.5).clamp(rect.left() + pad_l, rect.right() - pad_r - badge_w);
            let by = (pos.y - 26.0).max(rect.top() + 3.0);
            let brect = egui::Rect::from_min_size(egui::pos2(bx, by), egui::vec2(badge_w, 17.0));
            painter.rect_filled(brect, egui::CornerRadius::same(3), egui::Color32::from_rgb(0x14, 0x18, 0x1F));
            painter.rect_stroke(
                brect,
                egui::CornerRadius::same(3),
                egui::Stroke::new(1.0, egui::Color32::from_rgb(0x29, 0xB6, 0xF6)),
                egui::StrokeKind::Inside,
            );
            painter.text(
                brect.center(),
                egui::Align2::CENTER_CENTER,
                txt,
                egui::FontId::monospace(9.0),
                egui::Color32::from_rgb(0xF2, 0xF4, 0xF7),
            );
        }
    }

    FaderResponse { changed, committed }
}

// ---------------------------------------------------------------------------
// Speaker Channel Role Diagram (Dark Hardware Well + Hover + Crossfeed Arc)
// ---------------------------------------------------------------------------

pub fn draw_speaker_role_diagram(
    ui: &mut egui::Ui,
    dark_mode: bool,
    current_role: ChannelRole,
    crossfeed: bool,
) -> Option<ChannelRole> {
    let p = Palette::for_mode(dark_mode);
    let width = ui.available_width().clamp(160.0, 260.0);
    let height = 112.0_f32;
    let (rect, resp) = ui.allocate_exact_size(egui::vec2(width, height), egui::Sense::click());
    let cx = rect.center().x;
    let cy = rect.center().y;
    let rad = rect.width().min(rect.height()) * 0.40;

    let nodes = [
        (ChannelRole::CenterDialogue, "CTR", 0.0_f32, -0.78_f32),
        (ChannelRole::LeftMono, "L", -0.82, -0.22),
        (ChannelRole::Stereo, "ST", 0.0, 0.08),
        (ChannelRole::RightMono, "R", 0.82, -0.22),
        (ChannelRole::SurroundAmbient, "REAR", 0.0, 0.80),
    ];

    let hit_for = |pt: egui::Pos2| -> Option<ChannelRole> {
        let mut best: Option<(ChannelRole, f32)> = None;
        for (role, _, dx, dy) in nodes {
            let npos = egui::pos2(cx + dx * rad, cy + dy * rad);
            let d = pt.distance(npos);
            if d <= 18.0 && best.map(|(_, bd)| d < bd).unwrap_or(true) {
                best = Some((role, d));
            }
        }
        best.map(|(r, _)| r)
    };

    let hovered_role = resp.hover_pos().and_then(hit_for);
    let clicked_role = if resp.clicked() {
        resp.interact_pointer_pos().and_then(hit_for)
    } else {
        None
    };

    let painter = ui.painter();
    draw_hardware_well(painter, rect, &p);

    // Concentric acoustic rings
    for scale in [1.0_f32, 0.55] {
        painter.circle_stroke(
            egui::pos2(cx, cy),
            rad * scale,
            egui::Stroke::new(1.0, egui::Color32::from_rgb(0x1E, 0x24, 0x2E)),
        );
    }

    // Visual acoustic arc when 3D Headphone Crossfeed is active
    if crossfeed {
        let arc_r = rad * 0.85;
        let pts: Vec<egui::Pos2> = (0..=16)
            .map(|i| {
                let a = std::f32::consts::PI * (1.15 + 0.70 * (i as f32 / 16.0));
                egui::pos2(cx + arc_r * a.cos(), cy + arc_r * a.sin())
            })
            .collect();
        painter.add(egui::Shape::line(
            pts,
            egui::Stroke::new(2.0, egui::Color32::from_rgba_unmultiplied(0x16, 0xC7, 0x84, 150)),
        ));
    }

    for (role, lbl, dx, dy) in nodes {
        let pos = egui::pos2(cx + dx * rad, cy + dy * rad);
        let is_sel = current_role == role;
        let is_hov = hovered_role == Some(role);
        if is_sel || is_hov {
            painter.circle_filled(
                pos,
                14.5,
                if is_sel {
                    egui::Color32::from_rgba_unmultiplied(0x29, 0xB6, 0xF6, 46)
                } else {
                    egui::Color32::from_rgba_unmultiplied(0xF2, 0xF4, 0xF7, 22)
                },
            );
        }
        painter.circle_filled(
            pos,
            10.5,
            if is_sel {
                egui::Color32::from_rgb(0x29, 0xB6, 0xF6)
            } else {
                egui::Color32::from_rgb(0x19, 0x1D, 0x24)
            },
        );
        painter.circle_stroke(
            pos,
            10.5,
            egui::Stroke::new(
                1.2,
                if is_sel {
                    egui::Color32::from_rgb(0xF2, 0xF4, 0xF7)
                } else if is_hov {
                    egui::Color32::from_rgb(0x9B, 0xA3, 0xB0)
                } else {
                    egui::Color32::from_rgb(0x32, 0x38, 0x44)
                },
            ),
        );
        painter.text(
            pos,
            egui::Align2::CENTER_CENTER,
            lbl,
            egui::FontId::monospace(8.0),
            if is_sel {
                egui::Color32::from_rgb(0x07, 0x08, 0x0A)
            } else {
                egui::Color32::from_rgb(0xF2, 0xF4, 0xF7)
            },
        );
    }

    clicked_role
}

// ---------------------------------------------------------------------------
// Clock-Drift Oscilloscope (±500 ppm Dark Hardware Well)
// ---------------------------------------------------------------------------

/// Clock-drift oscilloscope with reference gridlines, lock corridor, and ±500 ppm scale labels.
pub fn draw_drift_oscilloscope(ui: &mut egui::Ui, dark_mode: bool, history: &VecDeque<f32>) {
    let p = Palette::for_mode(dark_mode);
    let (rect, _) =
        ui.allocate_exact_size(egui::vec2(ui.available_width().max(180.0), 68.0), egui::Sense::hover());
    let painter = ui.painter();
    painter.rect_filled(rect, egui::CornerRadius::same(4), p.meter_well);
    painter.rect_stroke(
        rect,
        egui::CornerRadius::same(4),
        egui::Stroke::new(1.0_f32, p.card_stroke),
        egui::StrokeKind::Inside,
    );

    let mid_y = rect.center().y;
    // Subtle ±25 ppm emerald lock corridor
    let corridor_h = (25.0 / 500.0) * (rect.height() * 0.42);
    painter.rect_filled(
        egui::Rect::from_min_max(
            egui::pos2(rect.left() + 2.0, mid_y - corridor_h),
            egui::pos2(rect.right() - 2.0, mid_y + corridor_h),
        ),
        egui::CornerRadius::ZERO,
        egui::Color32::from_rgba_unmultiplied(0x16, 0xC7, 0x84, 22),
    );

    let grid_col = egui::Color32::from_rgb(0x22, 0x26, 0x2E);
    for frac in [-0.5_f32, 0.0, 0.5] {
        let y = mid_y - frac * (rect.height() * 0.84);
        painter.line_segment(
            [
                egui::pos2(rect.left() + 4.0, y),
                egui::pos2(rect.right() - 4.0, y),
            ],
            egui::Stroke::new(if frac == 0.0 { 1.1 } else { 0.8 }, grid_col),
        );
    }
    painter.text(
        egui::pos2(rect.left() + 6.0, rect.top() + 3.0),
        egui::Align2::LEFT_TOP,
        "+500 ppm",
        egui::FontId::monospace(8.5),
        p.meter_tick,
    );
    painter.text(
        egui::pos2(rect.left() + 6.0, rect.bottom() - 3.0),
        egui::Align2::LEFT_BOTTOM,
        "-500 ppm",
        egui::FontId::monospace(8.5),
        p.meter_tick,
    );
    painter.text(
        egui::pos2(rect.right() - 6.0, mid_y - 2.0),
        egui::Align2::RIGHT_BOTTOM,
        "0 ppm",
        egui::FontId::monospace(8.0),
        p.meter_tick,
    );

    let step_x = rect.width() / (history.len().max(2) as f32 - 1.0);
    let points: Vec<egui::Pos2> = history
        .iter()
        .enumerate()
        .map(|(i, &ppm)| {
            let x = rect.left() + (i as f32) * step_x;
            let norm_y = (ppm / 500.0).clamp(-1.0, 1.0);
            egui::pos2(x, mid_y - norm_y * (rect.height() * 0.42))
        })
        .collect();
    painter.add(egui::Shape::line(
        points,
        egui::Stroke::new(1.75_f32, egui::Color32::from_rgb(0x29, 0xB6, 0xF6)),
    ));
}

// ---------------------------------------------------------------------------
// Cached Multi-Size QR Renderer
// ---------------------------------------------------------------------------

/// Cached GPU texture for the pairing QR. Re-encoding a QR and uploading a new
/// texture every frame (~16 Hz while streaming) is avoided; the texture only
/// rebuilds when `uri` changes, and can be rendered cleanly at any `target_size_px`.
#[derive(Default)]
pub struct QrTextureCache {
    uri: String,
    texture: Option<egui::TextureHandle>,
}

fn build_qr_texture(ctx: &egui::Context, uri: &str) -> Option<egui::TextureHandle> {
    let code = QrCode::new(uri.as_bytes()).ok()?;
    let width = code.width();
    const QUIET_ZONE: usize = 4;
    let dim = width + QUIET_ZONE * 2;
    let mut rgba = vec![0xFFu8; dim * dim * 4];
    for y in 0..width {
        for x in 0..width {
            if code[(x, y)] == QrColor::Dark {
                let idx = ((y + QUIET_ZONE) * dim + (x + QUIET_ZONE)) * 4;
                rgba[idx] = 0;
                rgba[idx + 1] = 0;
                rgba[idx + 2] = 0;
            }
        }
    }
    let image = egui::ColorImage::from_rgba_unmultiplied([dim, dim], &rgba);
    Some(ctx.load_texture(
        "audioshare_pairing_qr",
        image,
        egui::TextureOptions::NEAREST,
    ))
}

/// Compute crisp integer-scaled QR display size closest to `target_size_px`
/// (minimum 1.0 pt/module, clamped to `>= 64.0` pt).
pub fn qr_display_size(module_dim: usize, target_size_px: f32) -> egui::Vec2 {
    let dim = module_dim.max(1) as f32;
    let target = target_size_px.max(64.0);
    let scale = (target / dim).floor().max(1.0);
    let side = (dim * scale).max(64.0);
    egui::vec2(side, side)
}

/// Draw the pairing QR at `target_size_px`, rebuilding the cached texture only when `uri` changes.
pub fn draw_qr_code(ui: &mut egui::Ui, uri: &str, cache: &mut QrTextureCache, target_size_px: f32) {
    if cache.texture.is_none() || cache.uri != uri {
        match build_qr_texture(ui.ctx(), uri) {
            Some(tex) => {
                cache.texture = Some(tex);
                cache.uri = uri.to_string();
            }
            None => return,
        }
    }
    if let Some(ref tex) = cache.texture {
        let size = qr_display_size(tex.size()[0], target_size_px);
        ui.image((tex.id(), size));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_dark_palette_obsidian_surfaces() {
        let p = Palette::for_mode(true);
        assert_eq!(p.bg_well, egui::Color32::from_rgb(0x07, 0x08, 0x0A));
        assert_eq!(p.bg_deck, egui::Color32::from_rgb(0x0C, 0x0E, 0x11));
        assert_eq!(p.card_fill, egui::Color32::from_rgb(0x12, 0x15, 0x1A));
        assert_eq!(p.inner_fill, egui::Color32::from_rgb(0x07, 0x08, 0x0A));
        assert_eq!(p.ctrl_fill, egui::Color32::from_rgb(0x19, 0x1D, 0x24));
        assert_eq!(p.sig_emerald, egui::Color32::from_rgb(0x16, 0xC7, 0x84));
        assert_eq!(p.sig_cyan, egui::Color32::from_rgb(0x29, 0xB6, 0xF6));
        assert_eq!(p.sig_violet, egui::Color32::from_rgb(0xA7, 0x8B, 0xFA));
    }

    #[test]
    fn test_light_palette_braun_warm_aluminum_and_dark_wells() {
        let p = Palette::for_mode(false);
        assert_eq!(p.bg_well, egui::Color32::from_rgb(0xDE, 0xDC, 0xD6));
        assert_eq!(p.bg_deck, egui::Color32::from_rgb(0xEC, 0xEA, 0xE4));
        assert_eq!(p.card_fill, egui::Color32::from_rgb(0xF5, 0xF4, 0xF0));
        assert_eq!(p.card_stroke, egui::Color32::from_rgb(0xCF, 0xCB, 0xC2));
        // Hardware instrument wells remain dark recessed in light mode for 100% contrast.
        assert_eq!(p.meter_well, egui::Color32::from_rgb(0x11, 0x13, 0x17));
        assert_eq!(p.fader_cap, egui::Color32::from_rgb(0x1C, 0x1F, 0x24));
    }

    #[test]
    fn test_vu_segment_counts_32_seg_bounds_and_peak_hold() {
        assert_eq!(vu_segment_counts(0, 0.0, 32), (0, None));
        assert_eq!(vu_segment_counts(50, 75.0, 32), (16, Some(23)));
        assert_eq!(vu_segment_counts(100, 120.0, 32), (32, Some(31)));
        assert_eq!(vu_segment_counts(200, -5.0, 32), (32, None));
    }

    #[test]
    fn test_quantize_fader_db_half_db_steps_and_clamp() {
        assert!((quantize_fader_db(0.0, -12.0, 12.0) - (-12.0)).abs() < 1e-6);
        assert!((quantize_fader_db(0.5, -12.0, 12.0) - 0.0).abs() < 1e-6);
        assert!((quantize_fader_db(0.51, -12.0, 12.0) - 0.0).abs() < 1e-6);
        assert!((quantize_fader_db(0.525, -12.0, 12.0) - 0.5).abs() < 1e-6);
        assert!((quantize_fader_db(1.2, -12.0, 24.0) - 24.0).abs() < 1e-6);
    }

    #[test]
    fn test_calibrated_ppm_dbfs_mapping_and_peak_hold_clip_latch() {
        assert!((vu_pct_to_dbfs(0) - (-60.0)).abs() < 1e-4);
        assert!((vu_pct_to_dbfs(100) - 0.0).abs() < 1e-4);
        // 50% sqrt-peak => 0.25 linear => -12.04 dBFS
        assert!((vu_pct_to_dbfs(50) - (-12.0412)).abs() < 0.05);
        assert!((dbfs_to_meter_norm(-48.0) - 0.0).abs() < 1e-6);
        assert!((dbfs_to_meter_norm(-24.0) - 0.5).abs() < 1e-6);
        assert!((dbfs_to_meter_norm(0.0) - 1.0).abs() < 1e-6);

        let mut meter = PpmMeterState::default();
        meter.update(99, true, 0.06);
        assert!(meter.clip_latched, "peak >= 98% must latch CLIP");
        let latched_peak = meter.peak_hold_db;
        // During 1000 ms hang, peak_hold_db stays held even when signal drops.
        meter.update(20, true, 0.20);
        assert!((meter.peak_hold_db - latched_peak).abs() < 1e-4);
        // After hang expires (>1.0s), peak_hold falls smoothly.
        for _ in 0..6 {
            meter.update(20, true, 0.20);
        }
        assert!(meter.peak_hold_db < latched_peak);
    }

    #[test]
    fn test_eq_hit_test_22pt_radius_and_curve_bypass() {
        let nodes = [
            egui::pos2(60.0, 80.0),
            egui::pos2(180.0, 60.0),
            egui::pos2(300.0, 90.0),
        ];
        // Direct hit and edge hit within 22pt
        assert_eq!(eq_hit_test(egui::pos2(60.0, 80.0), nodes, EQ_HIT_RADIUS_PT), Some(0));
        assert_eq!(eq_hit_test(egui::pos2(195.0, 70.0), nodes, EQ_HIT_RADIUS_PT), Some(1));
        // Stray click > 22pt away must return None so it never destroys the curve
        assert_eq!(eq_hit_test(egui::pos2(120.0, 80.0), nodes, EQ_HIT_RADIUS_PT), None);

        // Curve evaluation respects bypass
        let active_val = eval_eq_curve(EQ_BAND_X[1], [0.0, 6.0, 0.0], false);
        assert!((active_val - 6.0).abs() < 0.05);
        assert!((eval_eq_curve(EQ_BAND_X[1], [0.0, 6.0, 0.0], true) - 0.0).abs() < 1e-6);
    }

    #[test]
    fn test_qr_display_size_scales_cleanly() {
        let inline = qr_display_size(37, 132.0);
        assert_eq!(inline, egui::vec2(111.0, 111.0));
        let modal = qr_display_size(37, 196.0);
        assert_eq!(modal, egui::vec2(185.0, 185.0));
        let floor = qr_display_size(10, 20.0);
        assert!(floor.x >= 64.0 && floor.y >= 64.0);
    }

    #[test]
    fn test_truncate_schematic_label_ellipsis_and_unicode_bounds() {
        assert_eq!(truncate_schematic_label("All System", 16), "All System");
        assert_eq!(truncate_schematic_label("ExactLen", 8), "ExactLen");
        let long = "App: Google Chrome Canary";
        let truncated = truncate_schematic_label(long, 16);
        assert!(truncated.ends_with('…'));
        assert!(truncated.chars().count() <= 16);
        assert_eq!(truncated, "App: Google Chr…");
        // Trims trailing whitespace before ellipsis
        assert_eq!(truncate_schematic_label("App: Foo Bar", 9), "App: Foo…");
        // Multi-byte UTF-8 safety
        let unicode = "App: 🎵 Studio Synth";
        let u_trunc = truncate_schematic_label(unicode, 10);
        assert!(u_trunc.ends_with('…'));
        assert!(u_trunc.chars().count() <= 10);
        // Edge cases
        assert_eq!(truncate_schematic_label("Hello", 1), "…");
        assert_eq!(truncate_schematic_label("Hello", 0), "");

        // Zero-alloc Cow::Borrowed when within bounds, Cow::Owned when truncated
        assert!(matches!(
            truncate_schematic_label_cow("All System", 16),
            Cow::Borrowed("All System")
        ));
        assert!(matches!(
            truncate_schematic_label_cow("App: Google Chrome Canary", 16),
            Cow::Owned(_)
        ));
    }

    #[test]
    fn test_shift_drag_fine_delta_applies_0_2x_scaling_for_integer_faders() {
        // On a 200px track spanning 0..=100 (e.g. Master Gain), a +20px drag
        // normally moves +10 units, so 0.2x Shift+drag must move +2.0 units.
        let mut val = 50.0_f32;
        for _ in 0..20 {
            val = apply_fine_drag_delta(val, 1.0, 200.0, 0.0, 100.0);
        }
        assert!(
            (val - 52.0).abs() < 1e-4,
            "expected +2.0 units (0.2x of +10), got {}",
            val
        );
        assert_eq!(val.round() as u8, 52);

        // Bipolar integer range (-100..=100, Lip-Sync Trim) clamps cleanly.
        let low = apply_fine_drag_delta(-99.5, -50.0, 200.0, -100.0, 100.0);
        assert!((low - (-100.0)).abs() < 1e-4);
    }
}
