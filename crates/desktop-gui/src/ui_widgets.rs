//! Studio Design System & Vector UI Primitives for AudioShare Ultra Desktop.
//!
//! All icons are painted with `egui::Painter` so no platform font fallback can
//! ever produce tofu boxes. Kept in its own module so `main.rs` no longer
//! duplicates these helpers across the app.

use std::collections::VecDeque;
use std::ops::RangeInclusive;

use eframe::egui;
use qrcode::{Color as QrColor, QrCode};

/// Central studio palette, derived once per frame from the dark/light mode.
#[allow(dead_code)]
pub struct Palette {
    pub card_fill: egui::Color32,
    pub card_stroke: egui::Color32,
    pub inner_fill: egui::Color32,
    pub inner_stroke: egui::Color32,
    pub muted_text: egui::Color32,
    pub accent: egui::Color32,
    pub accent_border: egui::Color32,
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
                // Tonal layering: soft 8% white hairline rims instead of
                // heavy blue-gray outlines (calm, borderless studio look).
                card_fill: egui::Color32::from_rgb(14, 20, 32),
                card_stroke: egui::Color32::from_rgba_unmultiplied(255, 255, 255, 20),
                inner_fill: egui::Color32::from_rgb(8, 12, 20),
                inner_stroke: egui::Color32::from_rgba_unmultiplied(255, 255, 255, 14),
                muted_text: egui::Color32::from_rgb(139, 154, 181),
                accent: egui::Color32::from_rgb(37, 99, 235),
                accent_border: egui::Color32::from_rgb(96, 165, 250),
                ok_bg: egui::Color32::from_rgb(20, 83, 45),
                ok_fg: egui::Color32::from_rgb(134, 239, 172),
                warn_bg: egui::Color32::from_rgb(66, 32, 6),
                warn_fg: egui::Color32::from_rgb(253, 224, 71),
                danger: egui::Color32::from_rgb(185, 28, 28),
            }
        } else {
            Self {
                card_fill: egui::Color32::WHITE,
                card_stroke: egui::Color32::from_rgb(214, 222, 234),
                inner_fill: egui::Color32::from_rgb(245, 248, 252),
                inner_stroke: egui::Color32::from_rgb(220, 226, 236),
                muted_text: egui::Color32::from_rgb(100, 116, 139),
                accent: egui::Color32::from_rgb(37, 99, 235),
                accent_border: egui::Color32::from_rgb(59, 130, 246),
                ok_bg: egui::Color32::from_rgb(220, 252, 231),
                ok_fg: egui::Color32::from_rgb(21, 128, 61),
                warn_bg: egui::Color32::from_rgb(254, 243, 199),
                warn_fg: egui::Color32::from_rgb(146, 64, 14),
                danger: egui::Color32::from_rgb(185, 28, 28),
            }
        }
    }
}

pub fn apply_studio_theme(ctx: &egui::Context, dark_mode: bool) {
    let mut style = (*ctx.global_style()).clone();
    style.spacing.item_spacing = egui::vec2(8.0, 8.0);
    style.spacing.window_margin = egui::Margin::same(16);
    style.spacing.button_padding = egui::vec2(12.0, 7.0);
    style.visuals = if dark_mode {
        let mut v = egui::Visuals::dark();
        v.panel_fill = egui::Color32::from_rgb(7, 10, 16);
        v.window_fill = egui::Color32::from_rgb(16, 22, 36);
        v.faint_bg_color = egui::Color32::from_rgb(20, 25, 36);
        v.extreme_bg_color = egui::Color32::from_rgb(7, 9, 14);
        v.selection.bg_fill = egui::Color32::from_rgb(37, 99, 235);
        v.selection.stroke = egui::Stroke::new(1.0_f32, egui::Color32::from_rgb(147, 197, 253));
        v.widgets.noninteractive.bg_stroke =
            egui::Stroke::new(1.0_f32, egui::Color32::from_rgb(32, 40, 56));
        v.widgets.noninteractive.corner_radius = egui::CornerRadius::same(8);
        v.widgets.inactive.bg_fill = egui::Color32::from_rgb(24, 30, 43);
        v.widgets.inactive.weak_bg_fill = egui::Color32::from_rgb(22, 28, 40);
        v.widgets.inactive.bg_stroke = egui::Stroke::new(1.0_f32, egui::Color32::from_rgb(42, 52, 70));
        v.widgets.inactive.corner_radius = egui::CornerRadius::same(7);
        v.widgets.hovered.bg_fill = egui::Color32::from_rgb(34, 43, 62);
        v.widgets.hovered.bg_stroke = egui::Stroke::new(1.0_f32, egui::Color32::from_rgb(96, 165, 250));
        v.widgets.hovered.corner_radius = egui::CornerRadius::same(7);
        v.widgets.active.bg_fill = egui::Color32::from_rgb(37, 99, 235);
        v.widgets.active.corner_radius = egui::CornerRadius::same(7);
        v
    } else {
        let mut v = egui::Visuals::light();
        v.panel_fill = egui::Color32::from_rgb(241, 245, 249);
        v.window_fill = egui::Color32::WHITE;
        v.selection.bg_fill = egui::Color32::from_rgb(37, 99, 235);
        v.widgets.noninteractive.corner_radius = egui::CornerRadius::same(8);
        v.widgets.inactive.corner_radius = egui::CornerRadius::same(7);
        v.widgets.hovered.corner_radius = egui::CornerRadius::same(7);
        v.widgets.active.corner_radius = egui::CornerRadius::same(7);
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
    let stroke = egui::Stroke::new(1.8_f32, color);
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

/// Primary Hero CTA Button with a painted vector Play/Stop glyph.
pub fn primary_cta_button(ui: &mut egui::Ui, is_active: bool, start_lbl: &str, stop_lbl: &str) -> bool {
    let desired = egui::vec2(198.0, 44.0);
    let (rect, resp) = ui.allocate_exact_size(desired, egui::Sense::click());
    let base = if is_active {
        egui::Color32::from_rgb(185, 28, 28)
    } else {
        egui::Color32::from_rgb(22, 163, 74)
    };
    let fill = if resp.is_pointer_button_down_on() {
        base.linear_multiply(0.85)
    } else if resp.hovered() {
        egui::Color32::from_rgb(
            base.r().saturating_add(16),
            base.g().saturating_add(16),
            base.b().saturating_add(16),
        )
    } else {
        base
    };
    let painter = ui.painter();
    painter.rect_filled(rect, egui::CornerRadius::same(9), fill);
    let icon_center = egui::pos2(rect.left() + 24.0, rect.center().y);
    if is_active {
        paint_stop_icon(painter, icon_center, 11.0, egui::Color32::WHITE);
    } else {
        paint_play_icon(painter, icon_center, 12.0, egui::Color32::WHITE);
    }
    let label = if is_active { stop_lbl } else { start_lbl };
    painter.text(
        egui::pos2(rect.left() + 40.0, rect.center().y),
        egui::Align2::LEFT_CENTER,
        label,
        egui::FontId::proportional(14.5),
        egui::Color32::WHITE,
    );
    resp.clicked()
}

// ---------------------------------------------------------------------------
// Containers, Pills, Switches, & Cards
// ---------------------------------------------------------------------------

pub fn studio_card<R>(
    ui: &mut egui::Ui,
    dark_mode: bool,
    add_contents: impl FnOnce(&mut egui::Ui) -> R,
) -> egui::InnerResponse<R> {
    let p = Palette::for_mode(dark_mode);
    egui::Frame::NONE
        .fill(p.card_fill)
        .stroke(egui::Stroke::new(1.0_f32, p.card_stroke))
        .corner_radius(egui::CornerRadius::same(16))
        .inner_margin(egui::Margin::same(18))
        .show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            let r = add_contents(ui);
            if dark_mode {
                let rect = ui.max_rect();
                ui.painter().line_segment(
                    [
                        egui::pos2(rect.left() + 12.0, rect.top() - 17.5),
                        egui::pos2(rect.right() - 12.0, rect.top() - 17.5),
                    ],
                    egui::Stroke::new(
                        1.0_f32,
                        egui::Color32::from_rgba_unmultiplied(255, 255, 255, 24),
                    ),
                );
            }
            r
        })
}

/// Atmospheric Hero Card with a subtle audio-reactive ambient glow behind the
/// CTA. Uses concentric painted circles rather than a shader, so it costs
/// nothing when the stream is idle.
pub fn hero_stage_card<R>(
    ui: &mut egui::Ui,
    dark_mode: bool,
    is_live: bool,
    vu_pct: u8,
    add_contents: impl FnOnce(&mut egui::Ui) -> R,
) -> egui::InnerResponse<R> {
    let p = Palette::for_mode(dark_mode);
    egui::Frame::NONE
        .fill(p.card_fill)
        .stroke(egui::Stroke::new(
            1.0_f32,
            if is_live {
                egui::Color32::from_rgba_unmultiplied(16, 185, 129, 75)
            } else {
                p.card_stroke
            },
        ))
        .corner_radius(egui::CornerRadius::same(18))
        .inner_margin(egui::Margin::same(20))
        .show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            if dark_mode && is_live {
                let rect = ui.max_rect();
                let origin = egui::pos2(rect.left() + 95.0, rect.top() + 26.0);
                let boost = (vu_pct as f32 / 100.0) * 14.0;
                let painter = ui.painter();
                for (radius, alpha) in [(170.0, 6u8), (125.0, 10), (85.0, 14), (50.0, 18)] {
                    painter.circle_filled(
                        origin,
                        radius + boost,
                        egui::Color32::from_rgba_unmultiplied(16, 185, 129, alpha),
                    );
                }
            }
            add_contents(ui)
        })
}

/// Sleek macOS/Linear-style segmented quality selector with a smooth animated
/// pill indicator. Returns the newly selected index on click.
pub fn segmented_mode_bar(
    ui: &mut egui::Ui,
    dark_mode: bool,
    selected_idx: usize,
    items: &[(&str, &str)],
    id_salt: egui::Id,
) -> Option<usize> {
    let p = Palette::for_mode(dark_mode);
    // All animation / interaction ids hang off a caller-scoped base id so two
    // bars (or a bar inside a modal) never share egui state.
    let anim_id = id_salt.with("mode_seg_anim");
    let mut clicked = None;
    egui::Frame::NONE
        .fill(p.inner_fill)
        .stroke(egui::Stroke::new(1.0_f32, p.inner_stroke))
        .corner_radius(egui::CornerRadius::same(12))
        .inner_margin(egui::Margin::same(4))
        .show(ui, |ui| {
            let total_w = ui.available_width();
            let seg_w = total_w / (items.len().max(1) as f32);
            let (full_rect, _) =
                ui.allocate_exact_size(egui::vec2(total_w, 46.0), egui::Sense::hover());
            let anim_idx =
                ui.ctx()
                    .animate_value_with_time(anim_id, selected_idx as f32, 0.16);
            let pill_rect = egui::Rect::from_min_size(
                egui::pos2(full_rect.left() + anim_idx * seg_w, full_rect.top()),
                egui::vec2(seg_w, full_rect.height()),
            );
            ui.painter().rect_filled(
                pill_rect.shrink(2.0),
                egui::CornerRadius::same(9),
                if dark_mode {
                    egui::Color32::from_rgb(30, 58, 138)
                } else {
                    egui::Color32::from_rgb(219, 234, 254)
                },
            );
            for (idx, (title, sub)) in items.iter().enumerate() {
                let r = egui::Rect::from_min_size(
                    egui::pos2(full_rect.left() + idx as f32 * seg_w, full_rect.top()),
                    egui::vec2(seg_w, full_rect.height()),
                );
                if ui
                    .interact(r, id_salt.with(("seg", idx)), egui::Sense::click())
                    .clicked()
                {
                    clicked = Some(idx);
                }
                let is_sel = idx == selected_idx;
                let title_col = if is_sel {
                    if dark_mode {
                        egui::Color32::WHITE
                    } else {
                        egui::Color32::from_rgb(30, 58, 138)
                    }
                } else if dark_mode {
                    egui::Color32::from_rgb(203, 213, 225)
                } else {
                    egui::Color32::from_rgb(30, 41, 59)
                };
                ui.painter().text(
                    egui::pos2(r.center().x, r.top() + 14.0),
                    egui::Align2::CENTER_CENTER,
                    *title,
                    egui::FontId::proportional(13.0),
                    title_col,
                );
                ui.painter().text(
                    egui::pos2(r.center().x, r.top() + 32.0),
                    egui::Align2::CENTER_CENTER,
                    *sub,
                    egui::FontId::proportional(10.5),
                    if is_sel {
                        if dark_mode {
                            egui::Color32::from_rgb(191, 219, 254)
                        } else {
                            egui::Color32::from_rgb(37, 99, 235)
                        }
                    } else {
                        p.muted_text
                    },
                );
            }
        });
    clicked
}

pub fn status_pill(ui: &mut egui::Ui, text: &str, bg: egui::Color32, fg: egui::Color32) {
    egui::Frame::NONE
        .fill(bg)
        .corner_radius(egui::CornerRadius::same(6))
        .inner_margin(egui::Margin::symmetric(9, 4))
        .show(ui, |ui| {
            ui.label(egui::RichText::new(text).color(fg).size(11.5).strong());
        });
}

/// Prominent, dismissible warning banner styled to match the studio palette.
/// Returns `true` when the user clicks the Dismiss button.
pub fn dismissible_warning_banner(ui: &mut egui::Ui, dark_mode: bool, text: &str) -> bool {
    let p = Palette::for_mode(dark_mode);
    let mut dismissed = false;
    egui::Frame::NONE
        .fill(p.warn_bg)
        .stroke(egui::Stroke::new(1.0_f32, p.warn_fg.linear_multiply(0.55)))
        .corner_radius(egui::CornerRadius::same(10))
        .inner_margin(egui::Margin::symmetric(12, 8))
        .show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            ui.horizontal(|ui| {
                let text_w = (ui.available_width() - 78.0).max(120.0);
                ui.allocate_ui_with_layout(
                    egui::vec2(text_w, 0.0),
                    egui::Layout::top_down(egui::Align::Min),
                    |ui| {
                        ui.label(
                            egui::RichText::new(text)
                                .color(p.warn_fg)
                                .size(12.0)
                                .strong(),
                        );
                    },
                );
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.small_button("Dismiss").clicked() {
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
        .fill(p.inner_fill)
        .stroke(egui::Stroke::new(1.0_f32, p.inner_stroke))
        .corner_radius(egui::CornerRadius::same(8))
        .inner_margin(egui::Margin::symmetric(11, 8))
        .show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            ui.vertical(|ui| {
                ui.spacing_mut().item_spacing.y = 2.0;
                ui.label(egui::RichText::new(label).size(11.0).color(p.muted_text));
                ui.monospace(egui::RichText::new(value).size(13.0).strong());
            });
        });
}

pub fn pill_switch(ui: &mut egui::Ui, on: &mut bool) -> egui::Response {
    let desired_size = egui::vec2(38.0, 20.0);
    let (rect, mut response) = ui.allocate_exact_size(desired_size, egui::Sense::click());
    if response.clicked() {
        *on = !*on;
        response.mark_changed();
    }
    if ui.is_rect_visible(rect) {
        let how_on = ui.ctx().animate_bool(response.id, *on);
        let bg_off = egui::Color32::from_rgb(45, 55, 72);
        let bg_on = egui::Color32::from_rgb(37, 99, 235);
        let bg = egui::Color32::from_rgb(
            (bg_off.r() as f32 + (bg_on.r() as f32 - bg_off.r() as f32) * how_on) as u8,
            (bg_off.g() as f32 + (bg_on.g() as f32 - bg_off.g() as f32) * how_on) as u8,
            (bg_off.b() as f32 + (bg_on.b() as f32 - bg_off.b() as f32) * how_on) as u8,
        );
        let radius = 0.5 * rect.height();
        ui.painter()
            .rect_filled(rect, egui::CornerRadius::same(radius.round() as u8), bg);
        let circle_x = (rect.left() + radius) + (rect.width() - rect.height()) * how_on;
        ui.painter().circle_filled(
            egui::pos2(circle_x, rect.center().y),
            radius - 2.5,
            egui::Color32::WHITE,
        );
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
        .fill(p.inner_fill)
        .stroke(egui::Stroke::new(1.0_f32, p.inner_stroke))
        .corner_radius(egui::CornerRadius::same(8))
        .inner_margin(egui::Margin::symmetric(12, 8))
        .show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            ui.horizontal(|ui| {
                let text_w = (ui.available_width() - 48.0).max(80.0);
                ui.allocate_ui_with_layout(
                    egui::vec2(text_w, 0.0),
                    egui::Layout::top_down(egui::Align::Min),
                    |ui| {
                        ui.spacing_mut().item_spacing.y = 1.5;
                        ui.label(egui::RichText::new(title).size(13.0).strong());
                        ui.label(egui::RichText::new(subtitle).size(11.0).color(p.muted_text));
                    },
                );
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if pill_switch(ui, value).changed() {
                        changed = true;
                    }
                });
            });
        });
    changed
}

pub fn pill_choice(ui: &mut egui::Ui, dark_mode: bool, selected: bool, label: &str) -> bool {
    let (fill, stroke, text_col) = if selected {
        (
            egui::Color32::from_rgb(37, 99, 235),
            egui::Stroke::new(1.0_f32, egui::Color32::from_rgb(96, 165, 250)),
            egui::Color32::WHITE,
        )
    } else if dark_mode {
        (
            egui::Color32::from_rgb(24, 30, 43),
            egui::Stroke::new(1.0_f32, egui::Color32::from_rgb(44, 54, 74)),
            egui::Color32::from_rgb(203, 213, 225),
        )
    } else {
        (
            egui::Color32::from_rgb(238, 242, 248),
            egui::Stroke::new(1.0_f32, egui::Color32::from_rgb(203, 213, 225)),
            egui::Color32::from_rgb(30, 41, 59),
        )
    };
    ui.add(
        egui::Button::new(egui::RichText::new(label).size(12.5).strong().color(text_col))
            .fill(fill)
            .stroke(stroke)
            .corner_radius(egui::CornerRadius::same(7)),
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
    let bg = if *open {
        if dark_mode {
            egui::Color32::from_rgb(22, 29, 44)
        } else {
            egui::Color32::from_rgb(235, 241, 250)
        }
    } else {
        p.card_fill
    };
    let stroke = if *open {
        egui::Stroke::new(1.0_f32, egui::Color32::from_rgb(59, 130, 246))
    } else {
        egui::Stroke::new(1.0_f32, p.card_stroke)
    };

    let resp = egui::Frame::NONE
        .fill(bg)
        .stroke(stroke)
        .corner_radius(egui::CornerRadius::same(10))
        .inner_margin(egui::Margin::symmetric(14, 10))
        .show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            ui.horizontal(|ui| {
                let (chev_rect, _) =
                    ui.allocate_exact_size(egui::vec2(14.0, 14.0), egui::Sense::hover());
                paint_chevron(
                    ui.painter(),
                    chev_rect.center(),
                    *open,
                    egui::Color32::from_rgb(147, 197, 253),
                );
                ui.label(egui::RichText::new(title).size(13.5).strong());
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    for &pill in summary_pills.iter().rev() {
                        status_pill(
                            ui,
                            pill,
                            egui::Color32::from_rgb(26, 34, 49),
                            egui::Color32::from_rgb(147, 197, 253),
                        );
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

/// 32-segment precision studio LED VU meter with glow bloom, peak-hold LED, and dB scale.
pub fn draw_led_vu_meter(ui: &mut egui::Ui, vu_pct: u8, peak_hold_pct: f32) {
    let segments = 32usize;
    let width = (ui.available_width() - 48.0).clamp(180.0, 280.0);
    let (full_rect, _) = ui.allocate_exact_size(egui::vec2(width, 28.0), egui::Sense::hover());
    let rect = egui::Rect::from_min_size(full_rect.min, egui::vec2(width, 16.0));
    let painter = ui.painter();
    painter.rect_filled(
        rect,
        egui::CornerRadius::same(5),
        egui::Color32::from_rgb(7, 10, 17),
    );
    painter.rect_stroke(
        rect,
        egui::CornerRadius::same(5),
        egui::Stroke::new(
            1.0_f32,
            egui::Color32::from_rgba_unmultiplied(255, 255, 255, 16),
        ),
        egui::StrokeKind::Inside,
    );

    let gap = 2.0f32;
    let seg_w = (rect.width() - gap * (segments as f32 + 1.0)) / (segments as f32);
    let (active_segs, hold_seg) = vu_segment_counts(vu_pct, peak_hold_pct, segments);

    for i in 0..segments {
        let x = rect.left() + gap + (i as f32) * (seg_w + gap);
        let seg_rect = egui::Rect::from_min_size(
            egui::pos2(x, rect.top() + 2.5),
            egui::vec2(seg_w, rect.height() - 5.0),
        );
        let color = if hold_seg == Some(i) && i >= active_segs {
            egui::Color32::from_rgb(241, 245, 249) // Crisp peak-hold LED
        } else if i < active_segs {
            if i >= 28 {
                egui::Color32::from_rgb(239, 68, 68)
            } else if i >= 22 {
                egui::Color32::from_rgb(245, 158, 11)
            } else {
                egui::Color32::from_rgb(16, 185, 129)
            }
        } else {
            egui::Color32::from_rgb(22, 30, 44)
        };
        if i < active_segs {
            painter.rect_filled(
                seg_rect.expand(1.0),
                egui::CornerRadius::same(2),
                color.linear_multiply(0.28),
            );
        }
        painter.rect_filled(seg_rect, egui::CornerRadius::same(2), color);
    }
    let tick_y = rect.bottom() + 2.0;
    let tick_col = egui::Color32::from_rgb(100, 116, 139);
    for (frac, label) in [
        (0.0f32, "-48"),
        (0.33, "-24"),
        (0.62, "-12"),
        (0.82, "-6"),
        (1.0, "0dB"),
    ] {
        let align = if frac <= 0.01 {
            egui::Align2::LEFT_TOP
        } else if frac >= 0.99 {
            egui::Align2::RIGHT_TOP
        } else {
            egui::Align2::CENTER_TOP
        };
        painter.text(
            egui::pos2(rect.left() + frac * rect.width(), tick_y),
            align,
            label,
            egui::FontId::monospace(8.5),
            tick_col,
        );
    }
}

pub fn studio_fader_row(
    ui: &mut egui::Ui,
    dark_mode: bool,
    title: &str,
    freq_badge: &str,
    value: &mut f32,
    range: RangeInclusive<f32>,
) -> bool {
    let mut changed = false;
    ui.vertical(|ui| {
        ui.spacing_mut().item_spacing.y = 4.0;
        ui.horizontal(|ui| {
            ui.label(egui::RichText::new(title).size(12.5).strong());
            if !freq_badge.is_empty() {
                status_pill(
                    ui,
                    freq_badge,
                    if dark_mode {
                        egui::Color32::from_rgb(24, 31, 46)
                    } else {
                        egui::Color32::from_rgb(230, 236, 245)
                    },
                    egui::Color32::from_rgb(130, 144, 168),
                );
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let is_boosted = value.abs() >= 0.05;
                let (bg, fg) = if is_boosted {
                    (
                        egui::Color32::from_rgb(30, 58, 138),
                        egui::Color32::from_rgb(147, 197, 253),
                    )
                } else {
                    (
                        egui::Color32::from_rgb(24, 30, 43),
                        egui::Color32::from_rgb(148, 163, 184),
                    )
                };
                let db_btn = egui::Button::new(
                    egui::RichText::new(format!("{:+.1} dB", *value))
                        .monospace()
                        .size(11.5)
                        .strong()
                        .color(fg),
                )
                .fill(bg)
                .corner_radius(egui::CornerRadius::same(6));
                if ui
                    .add(db_btn)
                    .on_hover_text("Click to reset band to 0.0 dB")
                    .clicked()
                {
                    *value = 0.0;
                    changed = true;
                }
            });
        });
        let min = *range.start();
        let max = *range.end();
        let span = (max - min).max(1e-4);
        let track_w = ui.available_width().max(140.0);
        let (rect, resp) =
            ui.allocate_exact_size(egui::vec2(track_w, 20.0), egui::Sense::click_and_drag());
        if resp.dragged() || resp.clicked() {
            if let Some(pos) = resp.interact_pointer_pos() {
                let t = ((pos.x - (rect.left() + 8.0)) / (rect.width() - 16.0).max(1.0))
                    .clamp(0.0, 1.0);
                let next = quantize_fader_db(t, min, max);
                if (next - *value).abs() > 1e-4 {
                    *value = next;
                    changed = true;
                }
            }
        }
        if resp.double_clicked() && min <= 0.0 && max >= 0.0 {
            *value = 0.0;
            changed = true;
        }
        let painter = ui.painter();
        let rail = egui::Rect::from_min_max(
            egui::pos2(rect.left() + 8.0, rect.center().y - 2.5),
            egui::pos2(rect.right() - 8.0, rect.center().y + 2.5),
        );
        painter.rect_filled(
            rail,
            egui::CornerRadius::same(3),
            if dark_mode {
                egui::Color32::from_rgb(20, 27, 40)
            } else {
                egui::Color32::from_rgb(218, 226, 238)
            },
        );
        let zero_t = ((0.0 - min) / span).clamp(0.0, 1.0);
        let val_t = ((*value - min) / span).clamp(0.0, 1.0);
        let zero_x = rail.left() + zero_t * rail.width();
        let val_x = rail.left() + val_t * rail.width();
        let fill = egui::Rect::from_min_max(
            egui::pos2(zero_x.min(val_x), rail.top()),
            egui::pos2(zero_x.max(val_x), rail.bottom()),
        );
        painter.rect_filled(
            fill,
            egui::CornerRadius::same(3),
            egui::Color32::from_rgb(59, 130, 246),
        );
        // Center 0 dB hairline detent
        if min < 0.0 && max > 0.0 {
            painter.line_segment(
                [
                    egui::pos2(zero_x, rail.top() - 3.0),
                    egui::pos2(zero_x, rail.bottom() + 3.0),
                ],
                egui::Stroke::new(1.0_f32, egui::Color32::from_rgb(100, 116, 139)),
            );
        }
        let knob_r = if resp.hovered() || resp.dragged() {
            7.5
        } else {
            6.5
        };
        let knob_center = egui::pos2(val_x, rect.center().y);
        painter.circle_filled(
            knob_center,
            knob_r + 2.0,
            egui::Color32::from_rgba_unmultiplied(59, 130, 246, 45),
        );
        painter.circle_filled(knob_center, knob_r, egui::Color32::from_rgb(241, 245, 249));
        painter.circle_stroke(
            knob_center,
            knob_r,
            egui::Stroke::new(1.5_f32, egui::Color32::from_rgb(37, 99, 235)),
        );
    });
    ui.add_space(2.0);
    changed
}

/// Clock-drift oscilloscope with reference gridlines and +/-500 ppm scale labels.
pub fn draw_drift_oscilloscope(ui: &mut egui::Ui, history: &VecDeque<f32>) {
    let (rect, _) =
        ui.allocate_exact_size(egui::vec2(ui.available_width(), 64.0), egui::Sense::hover());
    let painter = ui.painter();
    painter.rect_filled(
        rect,
        egui::CornerRadius::same(8),
        egui::Color32::from_rgb(10, 13, 20),
    );
    painter.rect_stroke(
        rect,
        egui::CornerRadius::same(8),
        egui::Stroke::new(1.0_f32, egui::Color32::from_rgb(30, 38, 54)),
        egui::StrokeKind::Inside,
    );

    let mid_y = rect.center().y;
    let grid_col = egui::Color32::from_rgb(30, 40, 58);
    for frac in [-0.5f32, 0.0, 0.5] {
        let y = mid_y - frac * (rect.height() * 0.84);
        painter.line_segment(
            [
                egui::pos2(rect.left() + 4.0, y),
                egui::pos2(rect.right() - 4.0, y),
            ],
            egui::Stroke::new(1.0_f32, grid_col),
        );
    }
    let lbl_col = egui::Color32::from_rgb(100, 116, 139);
    painter.text(
        egui::pos2(rect.left() + 6.0, rect.top() + 4.0),
        egui::Align2::LEFT_TOP,
        "+500 ppm",
        egui::FontId::monospace(9.5),
        lbl_col,
    );
    painter.text(
        egui::pos2(rect.left() + 6.0, rect.bottom() - 4.0),
        egui::Align2::LEFT_BOTTOM,
        "-500 ppm",
        egui::FontId::monospace(9.5),
        lbl_col,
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
        egui::Stroke::new(1.75_f32, egui::Color32::from_rgb(56, 189, 248)),
    ));
}

/// Cached GPU texture for the pairing QR. Re-encoding a QR and uploading a new
/// texture every frame (the modal repaints at ~16 Hz while streaming) is pure
/// waste; the encoded image only changes when the URI changes.
#[derive(Default)]
pub struct QrTextureCache {
    uri: String,
    texture: Option<egui::TextureHandle>,
}

/// Build the QR as a single nearest-filtered RGBA texture (white quiet zone +
/// black modules). Kept separate from drawing so the encoding happens only on a
/// cache miss.
fn build_qr_texture(ctx: &egui::Context, uri: &str) -> Option<egui::TextureHandle> {
    let code = QrCode::new(uri.as_bytes()).ok()?;
    let width = code.width();
    const QUIET_ZONE: usize = 4;
    let dim = width + QUIET_ZONE * 2;
    // 0xFF everywhere = opaque white background; dark modules are zeroed below.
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

/// Draw the pairing QR, rebuilding the cached texture only when `uri` changes.
pub fn draw_qr_code(ui: &mut egui::Ui, uri: &str, cache: &mut QrTextureCache) {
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
        // Scale 1-texel-per-module texture by 5.0 logical points per module
        // (~185-205 pt square with NEAREST filtering) so phone cameras scan
        // it instantaneously.
        const MODULE_PX: f32 = 5.0;
        let size = tex.size_vec2() * MODULE_PX;
        ui.image((tex.id(), size));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_dark_palette_obsidian_surfaces() {
        let p = Palette::for_mode(true);
        assert_eq!(p.card_fill, egui::Color32::from_rgb(14, 20, 32));
        assert_eq!(p.inner_fill, egui::Color32::from_rgb(8, 12, 20));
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
}
