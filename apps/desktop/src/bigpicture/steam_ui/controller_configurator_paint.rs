//! 1:1 SteamOS Game Mode Controller Configurator (12-page `TB-1d-3` spec) pure shared painter.
//!
//! Shared directly between desktop `apps/desktop/src/bigpicture/steam_ui/` and headless
//! `tools/steam-ui-headless/` (`HL_DRIFT = 0`). All coordinates follow the single `1.42×`
//! viewport CSS ruler (`1353.5 × 761.5 CSS px → 1920 × 1080 px`). No input handling,
//! device probing, or config writes live here.

use egui::epaint::{Vertex, WHITE_UV};
use egui::text::{LayoutJob, TextFormat};
use egui::{
    Align2, Color32, CornerRadius, Mesh, Painter, Pos2, Rect, Shape, Stroke, StrokeKind, pos2, vec2,
};

use super::{SpPalette, glyphs, paint, primitives, w};

// ---------------------------------------------------------------------------
// Canonical TB-1d-3 CSS Geometry & Palette Tokens (single truth @ 1.42× DPR)
// ---------------------------------------------------------------------------

pub(crate) const REF_VIEWPORT_W_CSS: f32 = 1353.5;
pub(crate) const REF_VIEWPORT_H_CSS: f32 = 761.5;
pub(crate) const HEADER_HEIGHT_CSS: f32 = 40.0;
pub(crate) const FOOTER_HEIGHT_CSS: f32 = 40.5;
pub(crate) const HEADER_TITLE_X_CSS: f32 = 38.0;
pub(crate) const HEADER_TITLE_Y_CSS: f32 = 8.0;

// Summary / Preview stage (`tb1d3.controller.cfg.{summary,preview}.layout.json`)
pub(crate) const SUMMARY_STAGE_W_CSS: f32 = 833.0;
pub(crate) const SUMMARY_STAGE_H_CSS: f32 = 468.5;
pub(crate) const SUMMARY_ROW_W_CSS: f32 = 226.5;
pub(crate) const SUMMARY_ROW_H_CSS: f32 = 25.0;
pub(crate) const SUMMARY_ROW_TALL_H_CSS: f32 = 29.5;
pub(crate) const SUMMARY_ROW_PAD_CSS: f32 = 4.0;
pub(crate) const SUMMARY_ROW_RADIUS_CSS: f32 = 2.0;
pub(crate) const SUMMARY_GLYPH_W_CSS: f32 = 15.0;
pub(crate) const SUMMARY_GLYPH_H_CSS: f32 = 17.0;
pub(crate) const SUMMARY_DEVICE_X_CSS: f32 = 231.5;
pub(crate) const SUMMARY_DEVICE_Y_CSS: f32 = 25.5;
pub(crate) const SUMMARY_DEVICE_W_CSS: f32 = 370.5;
pub(crate) const SUMMARY_DEVICE_H_CSS: f32 = 298.0;
pub(crate) const SUMMARY_BOTTOM_Y_CSS: f32 = 323.5;
pub(crate) const SUMMARY_BOTTOM_ROW_STEP_CSS: f32 = 19.0;

// Editor two-column shell (`tb1d3.controller.cfg.{buttons,dpad,triggers,sticks,touchpads,gyroscopes,virtualmenus,actionsets}`)
pub(crate) const EDITOR_RAIL_W_CSS: f32 = 270.5;
pub(crate) const EDITOR_RAIL_ROW_H_CSS: f32 = 42.0;
pub(crate) const EDITOR_RAIL_PAD_X_CSS: f32 = 31.0;
pub(crate) const EDITOR_RAIL_ICON_IDLE_CSS: f32 = 20.0;
pub(crate) const EDITOR_RAIL_ICON_ACTIVE_CSS: f32 = 22.0;
pub(crate) const EDITOR_RAIL_ICON_GAP_CSS: f32 = 16.0;
pub(crate) const EDITOR_RAIL_ACTIVE_BAR_W_CSS: f32 = 1.41;
pub(crate) const EDITOR_RAIL_DIVIDER_GAP_CSS: f32 = 9.0;
pub(crate) const EDITOR_RAIL_PINNED_BOTTOM_Y_CSS: f32 = 619.5;
pub(crate) const EDITOR_PANE_PAD_TOP_CSS: f32 = 64.0;
pub(crate) const EDITOR_PANE_PAD_X_CSS: f32 = 38.0;
pub(crate) const EDITOR_PANE_PAD_BOTTOM_CSS: f32 = 62.0;
pub(crate) const EDITOR_CARD_MAX_W_CSS: f32 = 1007.0;
pub(crate) const EDITOR_CARD_H_CSS: f32 = 64.0;
pub(crate) const EDITOR_CARD_PAD_CSS: f32 = 12.0;
pub(crate) const EDITOR_CARD_GAP_CSS: f32 = 6.0;
pub(crate) const EDITOR_CARD_RADIUS_CSS: f32 = 2.0;
pub(crate) const EDITOR_TITLE_H_CSS: f32 = 28.0;
pub(crate) const EDITOR_TITLE_TO_FIRST_GAP_CSS: f32 = 10.0;
pub(crate) const EDITOR_SECTION_HEADING_H_CSS: f32 = 36.0;
pub(crate) const EDITOR_SECTION_TOP_GAP_CSS: f32 = 24.0;

// Binding + Gear inline control group (`200 + 10 + 40 = 250 CSS`)
pub(crate) const BINDING_BTN_W_CSS: f32 = 200.0;
pub(crate) const BINDING_GEAR_GAP_CSS: f32 = 10.0;
pub(crate) const GEAR_BTN_SIZE_CSS: f32 = 40.0;
pub(crate) const CONTROL_H_CSS: f32 = 40.0;
pub(crate) const STANDALONE_DROPDOWN_W_CSS: f32 = 250.0;
pub(crate) const INLINE_ACTION_BTN_W_CSS: f32 = 160.0;
pub(crate) const HELP_BTN_W_CSS: f32 = 40.0;
pub(crate) const HELP_BTN_H_CSS: f32 = 30.0;
pub(crate) const ACTIONSET_DUAL_BTN_GAP_CSS: f32 = 20.0;
pub(crate) const ROW_GLYPH_SIZE_CSS: f32 = 25.0;
pub(crate) const ROW_GLYPH_LABEL_GAP_CSS: f32 = 8.0;

// ChooseConfiguration pill bar (`tb1d3.controller.cfg.chooseconfiguration*.layout.json`)
pub(crate) const CHOOSE_PILL_Y_CSS: f32 = 52.0;
pub(crate) const CHOOSE_PILL_H_CSS: f32 = 34.0;
pub(crate) const CHOOSE_PILL_RADIUS_CSS: f32 = 64.0;
pub(crate) const CHOOSE_PILL_PAD_X_CSS: f32 = 16.0;
pub(crate) const CHOOSE_PILL_PAD_Y_CSS: f32 = 6.0;
pub(crate) const CHOOSE_PILL_GAP_CSS: f32 = 2.0;
pub(crate) const CHOOSE_BUMPER_SIZE_CSS: f32 = 32.0;
pub(crate) const CHOOSE_BUMPER_Y_CSS: f32 = 53.0;
pub(crate) const CHOOSE_LB_X_CSS: f32 = 164.5;
pub(crate) const CHOOSE_RB_X_CSS: f32 = 1157.0;
pub(crate) const CHOOSE_CONTENT_MAX_W_CSS: f32 = 564.0;
pub(crate) const CHOOSE_HEADING_Y_CSS: f32 = 108.5;
pub(crate) const CHOOSE_BODY_Y_CSS: f32 = 138.5;

// Exact sRGB / alpha colors from TB-1d-3 DOM & pixel measurements
pub(crate) const SUMMARY_FOCUS_BG: Color32 = Color32::from_rgb(0x3D, 0x44, 0x50);
pub(crate) const WIREFRAME_STROKE_COLOR: Color32 = Color32::from_rgb(0x56, 0x5E, 0x68);
pub(crate) const CARD_IDLE_BG: Color32 = SpPalette::GREYNEUTRAL_6; // #23262E
pub(crate) const CARD_FOCUSED_BG: Color32 = SpPalette::SETTINGS_FOCUS_END; // #383A41
pub(crate) const CONTROL_IDLE_BG: Color32 = SpPalette::SURFACE_TRANSLUCENT_15; // rgba(255,255,255,0.15) -> #44464D on #23262E
pub(crate) const CONTROL_FOCUSED_BG: Color32 = SpPalette::FOCUS_BG; // #FFFFFF
pub(crate) const CONTROL_FOCUSED_INK: Color32 = SpPalette::GREYNEUTRAL_6; // #23262E
pub(crate) const CONTROL_FOCUS_SHADOW: Color32 = Color32::from_rgba_unmultiplied_const(0, 0, 0, 64); // 0 4px 4px rgba(0,0,0,0.25)
pub(crate) const CONTROL_UNBOUND_BG: Color32 = Color32::from_rgba_unmultiplied_const(255, 255, 255, 19); // 0.15 * 0.50 -> #33363E on #23262E
pub(crate) const CONTROL_UNBOUND_INK: Color32 = Color32::from_rgba_unmultiplied_const(0xDC, 0xDE, 0xDF, 128); // #DCDEDF @ 0.50
pub(crate) const CONTROL_DISABLED_BG: Color32 = Color32::from_rgba_unmultiplied_const(0x13, 0x14, 0x18, 102); // #131418 @ 0.40 -> #1D1F26
pub(crate) const CONTROL_DISABLED_INK: Color32 = Color32::from_rgba_unmultiplied_const(0xFF, 0xFF, 0xFF, 102); // #FFFFFF @ 0.40

// ---------------------------------------------------------------------------
// Shared Vector Helpers (Header Gradient, Solid Gear/Help, Dynamic Footer, Glyphs)
// ---------------------------------------------------------------------------

fn paint_h_grad_rect(p: &Painter, rect: Rect, left_col: Color32, right_col: Color32) {
    if !rect.is_positive() {
        return;
    }
    let mut mesh = Mesh::default();
    mesh.vertices = vec![
        Vertex { pos: rect.left_top(), uv: WHITE_UV, color: left_col },
        Vertex { pos: rect.right_top(), uv: WHITE_UV, color: right_col },
        Vertex { pos: rect.right_bottom(), uv: WHITE_UV, color: right_col },
        Vertex { pos: rect.left_bottom(), uv: WHITE_UV, color: left_col },
    ];
    mesh.indices = vec![0, 1, 2, 0, 2, 3];
    p.add(Shape::mesh(mesh));
}

/// Paint the smooth `#151619 -> #0D0E10` translucent 40 CSS context header gradient
/// across `x = 135..401 CSS` matching SteamOS `PagedSettingsDialog`.
fn paint_editor_header_bar(p: &Painter, view: Rect, header: Rect, title: &str, s: f32) {
    let left_col = Color32::from_rgb(0x15, 0x16, 0x19);
    let right_col = Color32::from_rgb(0x0D, 0x0E, 0x10);
    let x_a = (view.left() + 135.0 * s).clamp(header.left(), header.right());
    let x_b = (view.left() + 401.0 * s).clamp(x_a, header.right());
    p.rect_filled(Rect::from_min_max(header.min, pos2(x_a, header.bottom())), CornerRadius::ZERO, left_col);
    paint_h_grad_rect(p, Rect::from_min_max(pos2(x_a, header.top()), pos2(x_b, header.bottom())), left_col, right_col);
    p.rect_filled(Rect::from_min_max(pos2(x_b, header.top()), header.max), CornerRadius::ZERO, right_col);
    paint::line(
        p,
        pos2(view.left() + HEADER_TITLE_X_CSS * s, header.top() + (HEADER_TITLE_Y_CSS + 11.2) * s),
        Align2::LEFT_CENTER,
        title,
        w::font_medium(16.0 * s),
        SpPalette::FIELD_LABEL,
        (view.width() - HEADER_TITLE_X_CSS * 2.0 * s).max(1.0),
    );
}

/// Blend a premultiplied `egui::Color32` foreground `fg` over an opaque `bg` into an opaque
/// `Color32`, preventing double-alpha brightening where overlapping vector sub-shapes (e.g., gear
/// teeth + hub) share the same translucent ink color.
fn blend_over_opaque(fg: Color32, bg: Color32) -> Color32 {
    let inv = 1.0 - f32::from(fg.a()) / 255.0;
    let ch = |f: u8, b: u8| (f32::from(f) + f32::from(b) * inv).round().clamp(0.0, 255.0) as u8;
    Color32::from_rgb(ch(fg.r(), bg.r()), ch(fg.g(), bg.g()), ch(fg.b(), bg.b()))
}

/// Paint a crisp solid 8-tooth SteamOS gear vector (`21 × 21 CSS = 30 × 30 px`)
/// with a centered hole cut out in `hole_bg`.
fn paint_solid_gear_icon(p: &Painter, center: Pos2, side: f32, ink: Color32, hole_bg: Color32) {
    let solid_ink = if ink.a() < 255 {
        blend_over_opaque(ink, hole_bg)
    } else {
        ink
    };
    let r_outer = side * 0.48;
    let r_body = side * 0.36;
    let r_hole = side * 0.16;
    let tooth_half_angle = 0.19_f32;
    for i in 0..8 {
        let a = (i as f32) * std::f32::consts::FRAC_PI_4;
        let a0 = a - tooth_half_angle;
        let a1 = a + tooth_half_angle;
        let a0_out = a - tooth_half_angle * 0.72;
        let a1_out = a + tooth_half_angle * 0.72;
        let pts = vec![
            center + vec2(a0.cos() * (r_body * 0.85), a0.sin() * (r_body * 0.85)),
            center + vec2(a0_out.cos() * r_outer, a0_out.sin() * r_outer),
            center + vec2(a1_out.cos() * r_outer, a1_out.sin() * r_outer),
            center + vec2(a1.cos() * (r_body * 0.85), a1.sin() * (r_body * 0.85)),
        ];
        p.add(Shape::convex_polygon(pts, solid_ink, Stroke::NONE));
    }
    p.circle_filled(center, r_body, solid_ink);
    p.circle_filled(center, r_hole, hole_bg);
}

/// Paint the solid circle `?` help icon used on ActionSets header (`20 CSS` circle).
fn paint_help_question_icon(p: &Painter, rect: Rect, ink: Color32, bg: Color32, s: f32) {
    let r = (10.0 * s).min(rect.height() * 0.36);
    p.circle_filled(rect.center(), r, ink);
    paint::line(
        p,
        rect.center() + vec2(0.0, 0.5 * s),
        Align2::CENTER_CENTER,
        "?",
        w::font_bold((14.5 * s).min(r * 1.65)),
        bg,
        rect.width(),
    );
}

/// Rich SteamOS controller input glyph selector supporting directional D-pad arms,
/// trigger full/soft pull badges, capacitive stick touch rings, trackpad click/touch/4-dir
/// glyphs, and Steam Deck rear paddles while remaining 100% compatible with `SteamGlyph`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ConfiguratorIcon {
    Glyph(glyphs::SteamGlyph),
    DpadUp,
    DpadDown,
    DpadLeft,
    DpadRight,
    TriggerSoftLeft,
    TriggerSoftRight,
    StickTouchLeft,
    StickTouchRight,
    TrackpadClickLeft,
    TrackpadClickRight,
    TrackpadTouchLeft,
    TrackpadTouchRight,
    TrackpadUp(bool),
    TrackpadDown(bool),
    TrackpadLeft(bool),
    TrackpadRight(bool),
    BackPaddle(&'static str),
}

impl From<glyphs::SteamGlyph> for ConfiguratorIcon {
    fn from(g: glyphs::SteamGlyph) -> Self {
        Self::Glyph(g)
    }
}

fn paint_dpad_cross_with_dir(p: &Painter, rect: Rect, dir: Option<(f32, f32)>, fill: Color32, ink: Color32) {
    let c = rect.center();
    let side = rect.width().min(rect.height());
    let arm_len = side * 0.94;
    let arm_t = side * 0.34;
    let cr = primitives::corner_radius((side * 0.06).max(1.0));
    p.rect_filled(Rect::from_center_size(c, vec2(arm_len, arm_t)), cr, fill);
    p.rect_filled(Rect::from_center_size(c, vec2(arm_t, arm_len)), cr, fill);
    if let Some((dx, dy)) = dir {
        // Dark directional chevron on the active arm matching SteamOS directional D-pad glyphs
        let tip = c + vec2(dx * side * 0.31, dy * side * 0.31);
        let aw = side * 0.095;
        let ah = side * 0.075;
        let pts = if dy < 0.0 {
            vec![pos2(tip.x, tip.y - ah), pos2(tip.x + aw, tip.y + ah), pos2(tip.x - aw, tip.y + ah)]
        } else if dy > 0.0 {
            vec![pos2(tip.x - aw, tip.y - ah), pos2(tip.x + aw, tip.y - ah), pos2(tip.x, tip.y + ah)]
        } else if dx < 0.0 {
            vec![pos2(tip.x - ah, tip.y), pos2(tip.x + ah, tip.y - aw), pos2(tip.x + ah, tip.y + aw)]
        } else {
            vec![pos2(tip.x - ah, tip.y - aw), pos2(tip.x + ah, tip.y), pos2(tip.x - ah, tip.y + aw)]
        };
        p.add(Shape::convex_polygon(pts, ink, Stroke::NONE));
    }
}

fn paint_trackpad_glyph(
    p: &Painter,
    rect: Rect,
    is_left: bool,
    mode: u8, // 0=click, 1=touch, 2=up, 3=down, 4=left, 5=right
    fill: Color32,
    ink: Color32,
    s: f32,
) {
    let c = rect.center();
    let side = rect.width().min(rect.height());
    let lbl = if is_left { "L" } else { "R" };
    match mode {
        0 => {
            // Trackpad click: crisp square white L/R pad + downward click triangle on top
            let box_s = side * 0.80;
            let box_r = Rect::from_center_size(pos2(c.x, c.y + side * 0.11), vec2(box_s, box_s * 0.90));
            p.rect_filled(box_r, primitives::corner_radius((2.0 * s).max(1.2)), fill);
            paint::line(p, box_r.center(), Align2::CENTER_CENTER, lbl, w::font_bold((box_s * 0.56).max(5.5)), ink, box_s);
            let ty = box_r.top() - side * 0.09;
            let tw = side * 0.17;
            let th = side * 0.11;
            p.add(Shape::convex_polygon(
                vec![pos2(c.x - tw, ty - th), pos2(c.x + tw, ty - th), pos2(c.x, ty + th * 0.5)],
                fill,
                Stroke::NONE,
            ));
        }
        1 => {
            // Trackpad touch: outer rounded outline frame + inner white L/R square
            let outer = Rect::from_center_size(c, vec2(side * 0.88, side * 0.88));
            p.rect_stroke(outer, primitives::corner_radius((2.5 * s).max(1.5)), Stroke::new((1.4 * s).max(1.0), fill), StrokeKind::Inside);
            let inner = Rect::from_center_size(c, vec2(side * 0.64, side * 0.64));
            p.rect_filled(inner, primitives::corner_radius((1.5 * s).max(1.0)), fill);
            paint::line(p, inner.center(), Align2::CENTER_CENTER, lbl, w::font_bold((inner.width() * 0.64).max(5.5)), ink, inner.width());
        }
        dir => {
            // Trackpad directional (Up/Down/Left/Right): crisp rounded L/R square + directional triangle
            let box_s = side * 0.56;
            let (ox, oy) = match dir {
                2 => (0.0, side * 0.13),
                3 => (0.0, -side * 0.13),
                4 => (side * 0.13, 0.0),
                _ => (-side * 0.13, 0.0),
            };
            let box_r = Rect::from_center_size(c + vec2(ox, oy), vec2(box_s, box_s));
            p.rect_filled(box_r, primitives::corner_radius((2.0 * s).max(1.2)), fill);
            paint::line(p, box_r.center(), Align2::CENTER_CENTER, lbl, w::font_bold((box_s * 0.65).max(5.5)), ink, box_s);
            let tw = side * 0.16;
            let th = side * 0.13;
            let gap = side * 0.06;
            let pts = match dir {
                2 => {
                    let base = box_r.top() - gap;
                    vec![pos2(box_r.center().x, base - th), pos2(box_r.center().x + tw, base), pos2(box_r.center().x - tw, base)]
                }
                3 => {
                    let base = box_r.bottom() + gap;
                    vec![pos2(box_r.center().x - tw, base), pos2(box_r.center().x + tw, base), pos2(box_r.center().x, base + th)]
                }
                4 => {
                    let base = box_r.left() - gap;
                    vec![pos2(base - th, box_r.center().y), pos2(base, box_r.center().y - tw), pos2(base, box_r.center().y + tw)]
                }
                _ => {
                    let base = box_r.right() + gap;
                    vec![pos2(base, box_r.center().y - tw), pos2(base + th, box_r.center().y), pos2(base, box_r.center().y + tw)]
                }
            };
            p.add(Shape::convex_polygon(pts, fill, Stroke::NONE));
        }
    }
}

/// The read-only Deck overlay measures and clips its own rows; draw only
/// the authored input glyph without adding a card, caption or hit target.
pub(crate) fn paint_read_only_deck_icon(
    p: &Painter, rect: Rect, icon: ConfiguratorIcon, s: f32,
) {
    paint_configurator_icon(p, rect, icon, paint::GlyphFamily::SteamDeck, false, s);
}

fn paint_configurator_icon(
    p: &Painter,
    rect: Rect,
    icon: ConfiguratorIcon,
    family: paint::GlyphFamily,
    colored_xbox_face: bool,
    s: f32,
) {
    if !primitives::rect_is_finite(rect) {
        return;
    }
    let c = rect.center();
    let side = rect.width().min(rect.height());
    let fill = SpPalette::HIGH_EMPHASIS;
    let ink = SpPalette::FOCUS_INK;

    match icon {
        ConfiguratorIcon::Glyph(g) => paint_controller_glyph(p, rect, g, family, colored_xbox_face, s),
        ConfiguratorIcon::DpadUp => paint_dpad_cross_with_dir(p, rect, Some((0.0, -1.0)), fill, ink),
        ConfiguratorIcon::DpadDown => paint_dpad_cross_with_dir(p, rect, Some((0.0, 1.0)), fill, ink),
        ConfiguratorIcon::DpadLeft => paint_dpad_cross_with_dir(p, rect, Some((-1.0, 0.0)), fill, ink),
        ConfiguratorIcon::DpadRight => paint_dpad_cross_with_dir(p, rect, Some((1.0, 0.0)), fill, ink),
        ConfiguratorIcon::TriggerSoftLeft | ConfiguratorIcon::TriggerSoftRight => {
            let is_left = matches!(icon, ConfiguratorIcon::TriggerSoftLeft);
            if family == paint::GlyphFamily::Xbox {
                // Xbox curved trigger half-shaded soft pull
                let bw = side * 0.88;
                let bh = side * 0.94;
                let r = Rect::from_center_size(c, vec2(bw, bh));
                let cr = CornerRadius {
                    nw: (bw * 0.35).round() as u8,
                    ne: (bw * 0.35).round() as u8,
                    sw: (bw * 0.16).round() as u8,
                    se: (bw * 0.45).round() as u8,
                };
                p.rect_filled(r, cr, fill);
                let txt = if is_left { "LT" } else { "RT" };
                paint::line(p, c, Align2::CENTER_CENTER, txt, w::font_bold((side * 0.44).max(5.5)), ink, bw);
            } else {
                // Steam Deck soft-pull L2/R2: diagonal half-muted grey + half-white square badge
                let box_r = Rect::from_center_size(c, vec2(side * 0.88, side * 0.88));
                let cr = primitives::corner_radius((2.0 * s).max(1.5));
                p.rect_filled(box_r, cr, Color32::from_rgb(0x8B, 0x92, 0x9A));
                let tri = if is_left {
                    vec![box_r.left_top(), box_r.right_top(), box_r.right_bottom()]
                } else {
                    vec![box_r.left_top(), box_r.right_top(), box_r.left_bottom()]
                };
                p.add(Shape::convex_polygon(tri, fill, Stroke::NONE));
                let txt = if is_left { "L2" } else { "R2" };
                paint::line(p, c, Align2::CENTER_CENTER, txt, w::font_bold((side * 0.44).max(5.5)), ink, box_r.width());
            }
        }
        ConfiguratorIcon::StickTouchLeft | ConfiguratorIcon::StickTouchRight => {
            // Circular capacitive stick touch icon with tiny top contact dot
            let r = side * 0.38;
            let body_c = pos2(c.x, c.y + side * 0.08);
            p.circle_filled(body_c, r, fill);
            p.circle_filled(pos2(c.x, body_c.y - r - side * 0.11), (side * 0.09).max(1.4), fill);
            let lbl = if matches!(icon, ConfiguratorIcon::StickTouchLeft) { "L" } else { "R" };
            paint::line(p, body_c, Align2::CENTER_CENTER, lbl, w::font_bold((r * 1.15).max(5.5)), ink, r * 2.0);
        }
        ConfiguratorIcon::TrackpadClickLeft => paint_trackpad_glyph(p, rect, true, 0, fill, ink, s),
        ConfiguratorIcon::TrackpadClickRight => paint_trackpad_glyph(p, rect, false, 0, fill, ink, s),
        ConfiguratorIcon::TrackpadTouchLeft => paint_trackpad_glyph(p, rect, true, 1, fill, ink, s),
        ConfiguratorIcon::TrackpadTouchRight => paint_trackpad_glyph(p, rect, false, 1, fill, ink, s),
        ConfiguratorIcon::TrackpadUp(l) => paint_trackpad_glyph(p, rect, l, 2, fill, ink, s),
        ConfiguratorIcon::TrackpadDown(l) => paint_trackpad_glyph(p, rect, l, 3, fill, ink, s),
        ConfiguratorIcon::TrackpadLeft(l) => paint_trackpad_glyph(p, rect, l, 4, fill, ink, s),
        ConfiguratorIcon::TrackpadRight(l) => paint_trackpad_glyph(p, rect, l, 5, fill, ink, s),
        ConfiguratorIcon::BackPaddle(label) => {
            let box_r = Rect::from_center_size(c, vec2(side * 0.98, side * 0.98));
            p.rect_filled(box_r, primitives::corner_radius((2.0 * s).max(1.5)), fill);
            paint::line(p, c, Align2::CENTER_CENTER, label, w::font_bold((side * 0.46).max(5.5)), ink, box_r.width());
        }
    }
}

/// Paint a crisp SteamOS controller glyph matching official Steam Deck / Xbox / PS /
/// Nintendo / Keyboard families (circular face buttons, clean rectangular Deck bumpers,
/// solid D-pad crosses, stick badges).
fn paint_controller_glyph(
    p: &Painter,
    rect: Rect,
    glyph: glyphs::SteamGlyph,
    family: paint::GlyphFamily,
    colored_xbox_face: bool,
    s: f32,
) {
    if !primitives::rect_is_finite(rect) {
        return;
    }
    let c = rect.center();
    let w_px = rect.width();
    let h_px = rect.height();
    let side = w_px.min(h_px);
    let fill = SpPalette::HIGH_EMPHASIS;
    let ink = SpPalette::FOCUS_INK;

    match glyph {
        glyphs::SteamGlyph::FaceConfirm
        | glyphs::SteamGlyph::FaceBack
        | glyphs::SteamGlyph::FaceX
        | glyphs::SteamGlyph::FaceY
            if family != paint::GlyphFamily::Keyboard =>
        {
            let face_fill = if colored_xbox_face && family == paint::GlyphFamily::Xbox {
                match glyph {
                    glyphs::SteamGlyph::FaceConfirm => SpPalette::PLAY_GREEN,
                    glyphs::SteamGlyph::FaceBack => SpPalette::DANGER,
                    glyphs::SteamGlyph::FaceX => SpPalette::BLUE_8,
                    glyphs::SteamGlyph::FaceY => SpPalette::AMBER,
                    _ => fill,
                }
            } else {
                fill
            };
            let r = side * 0.435;
            p.circle_filled(c, r, face_fill);
            if family == paint::GlyphFamily::PlayStation {
                let sw = (r * 0.21).clamp(1.2, 3.0);
                let stroke = Stroke::new(sw, ink);
                match glyph {
                    glyphs::SteamGlyph::FaceConfirm => {
                        let arm = r * 0.42;
                        p.line_segment([pos2(c.x - arm, c.y - arm), pos2(c.x + arm, c.y + arm)], stroke);
                        p.line_segment([pos2(c.x + arm, c.y - arm), pos2(c.x - arm, c.y + arm)], stroke);
                    }
                    glyphs::SteamGlyph::FaceBack => {
                        p.circle_stroke(c, r * 0.46, stroke);
                    }
                    glyphs::SteamGlyph::FaceX => {
                        p.rect_stroke(Rect::from_center_size(c, vec2(r * 0.84, r * 0.84)), CornerRadius::ZERO, stroke, StrokeKind::Middle);
                    }
                    glyphs::SteamGlyph::FaceY => {
                        p.add(Shape::closed_line(vec![
                            pos2(c.x, c.y - r * 0.48),
                            pos2(c.x + r * 0.48, c.y + r * 0.36),
                            pos2(c.x - r * 0.48, c.y + r * 0.36),
                        ], stroke));
                    }
                    _ => {}
                }
            } else {
                let ch = match (family, glyph) {
                    (paint::GlyphFamily::Nintendo, glyphs::SteamGlyph::FaceConfirm) => "B",
                    (paint::GlyphFamily::Nintendo, glyphs::SteamGlyph::FaceBack) => "A",
                    (paint::GlyphFamily::Nintendo, glyphs::SteamGlyph::FaceX) => "Y",
                    (paint::GlyphFamily::Nintendo, glyphs::SteamGlyph::FaceY) => "X",
                    (_, glyphs::SteamGlyph::FaceConfirm) => "A",
                    (_, glyphs::SteamGlyph::FaceBack) => "B",
                    (_, glyphs::SteamGlyph::FaceX) => "X",
                    (_, glyphs::SteamGlyph::FaceY) => "Y",
                    _ => "",
                };
                paint::line(p, c, Align2::CENTER_CENTER, ch, w::font_bold((side * 0.52).max(6.0)), ink, side);
            }
        }
        glyphs::SteamGlyph::Lb | glyphs::SteamGlyph::Rb if family == paint::GlyphFamily::SteamDeck => {
            let box_r = Rect::from_center_size(c, vec2(side * 0.99, side * 0.92));
            let r_sm = (2.0 * s).max(1.5).round() as u8;
            let r_lg = (4.5 * s).max(3.0).round() as u8;
            let cr = if glyph == glyphs::SteamGlyph::Lb {
                CornerRadius { nw: r_lg, ne: r_sm, sw: r_sm, se: r_sm }
            } else {
                CornerRadius { nw: r_sm, ne: r_lg, sw: r_sm, se: r_sm }
            };
            p.rect_filled(box_r, cr, fill);
            let txt = if glyph == glyphs::SteamGlyph::Lb { "L1" } else { "R1" };
            paint::line(p, c, Align2::CENTER_CENTER, txt, w::font_bold((side * 0.48).max(6.0)), ink, box_r.width());
        }
        glyphs::SteamGlyph::Lb | glyphs::SteamGlyph::Rb if family == paint::GlyphFamily::Xbox => {
            // Xbox rounded horizontal bumper capsule (`35 x 22 px` @ stage scale)
            let box_r = Rect::from_center_size(c, vec2(side * 0.98, side * 0.62));
            p.rect_filled(box_r, primitives::corner_radius(box_r.height() * 0.48), fill);
            let txt = if glyph == glyphs::SteamGlyph::Lb { "LB" } else { "RB" };
            paint::line(p, c, Align2::CENTER_CENTER, txt, w::font_bold((side * 0.40).max(5.5)), ink, box_r.width());
        }
        glyphs::SteamGlyph::Lt | glyphs::SteamGlyph::Rt if family == paint::GlyphFamily::SteamDeck => {
            let box_r = Rect::from_center_size(c, vec2(side * 0.98, side * 0.92));
            let r_sm = (2.0 * s).max(1.5).round() as u8;
            let r_lg = (5.0 * s).max(3.2).round() as u8;
            let cr = if glyph == glyphs::SteamGlyph::Lt {
                CornerRadius { nw: r_sm, ne: r_sm, sw: r_lg, se: r_sm }
            } else {
                CornerRadius { nw: r_sm, ne: r_sm, sw: r_sm, se: r_lg }
            };
            p.rect_filled(box_r, cr, fill);
            let txt = if glyph == glyphs::SteamGlyph::Lt { "L2" } else { "R2" };
            paint::line(p, c, Align2::CENTER_CENTER, txt, w::font_bold((side * 0.46).max(6.0)), ink, box_r.width());
        }
        glyphs::SteamGlyph::Lt | glyphs::SteamGlyph::Rt if family == paint::GlyphFamily::Xbox => {
            let bw = side * 0.90;
            let bh = side * 0.96;
            let r = Rect::from_center_size(c, vec2(bw, bh));
            let cr = CornerRadius {
                nw: (bw * 0.35).round() as u8,
                ne: (bw * 0.35).round() as u8,
                sw: (bw * 0.16).round() as u8,
                se: (bw * 0.45).round() as u8,
            };
            p.rect_filled(r, cr, fill);
            let txt = if glyph == glyphs::SteamGlyph::Lt { "LT" } else { "RT" };
            paint::line(p, c, Align2::CENTER_CENTER, txt, w::font_bold((side * 0.44).max(5.5)), ink, bw);
        }
        glyphs::SteamGlyph::DpadHoriz | glyphs::SteamGlyph::DpadVert if family != paint::GlyphFamily::Keyboard => {
            paint_dpad_cross_with_dir(p, rect, None, fill, ink);
        }
        glyphs::SteamGlyph::LStick | glyphs::SteamGlyph::RStick | glyphs::SteamGlyph::L3 | glyphs::SteamGlyph::R3
            if family != paint::GlyphFamily::Keyboard =>
        {
            // SteamOS mushroom stick silhouette with L/R on Xbox and L3/R3 on Steam Deck clicks
            let cap = Rect::from_center_size(pos2(c.x, c.y + side * 0.08), vec2(side * 0.84, side * 0.50));
            p.rect_filled(cap, primitives::corner_radius(side * 0.14), fill);
            let stem = Rect::from_center_size(pos2(c.x, c.y + side * 0.32), vec2(side * 0.42, side * 0.22));
            p.rect_filled(stem, primitives::corner_radius(side * 0.06), fill);
            if matches!(glyph, glyphs::SteamGlyph::L3 | glyphs::SteamGlyph::R3) {
                let ty = c.y - side * 0.26;
                let tw = side * 0.20;
                let th = side * 0.14;
                p.add(Shape::convex_polygon(
                    vec![pos2(c.x - tw, ty - th), pos2(c.x + tw, ty - th), pos2(c.x, ty + th * 0.5)],
                    fill,
                    Stroke::NONE,
                ));
            }
            let lbl = match (family, glyph) {
                (paint::GlyphFamily::Xbox, glyphs::SteamGlyph::L3) | (_, glyphs::SteamGlyph::LStick) => "L",
                (paint::GlyphFamily::Xbox, glyphs::SteamGlyph::R3) | (_, glyphs::SteamGlyph::RStick) => "R",
                (_, glyphs::SteamGlyph::L3) => "L3",
                (_, glyphs::SteamGlyph::R3) => "R3",
                _ => "",
            };
            paint::line(p, cap.center(), Align2::CENTER_CENTER, lbl, w::font_bold((side * 0.34).max(5.5)), ink, cap.width());
        }
        glyphs::SteamGlyph::View if family != paint::GlyphFamily::Keyboard => {
            let pill_h = if w_px > h_px * 1.25 { (h_px * 0.72).max(side * 0.56) } else { (side * 0.56).min(h_px) };
            let pill = Rect::from_center_size(c, vec2(w_px.max(side * 1.04), pill_h));
            p.rect_filled(pill, primitives::corner_radius(pill.height() * 0.5), fill);
            if family == paint::GlyphFamily::Xbox {
                // Xbox Back/View pill with left-pointing arrow matching SteamOS preview golden
                let aw = pill.height() * 0.30;
                let ah = pill.height() * 0.26;
                p.add(Shape::convex_polygon(
                    vec![pos2(c.x - aw, c.y), pos2(c.x + aw * 0.8, c.y - ah), pos2(c.x + aw * 0.8, c.y + ah)],
                    ink,
                    Stroke::NONE,
                ));
            } else {
                // Steam Deck View glyph: open back-left L-bracket + solid dark front-right rectangle
                let sw = (pill.height() * 0.14).clamp(1.2, 2.4);
                let bw = pill.height() * 0.48;
                let bh = pill.height() * 0.42;
                let shift_x = pill.height() * 0.16;
                let shift_y = pill.height() * 0.12;
                let back = Rect::from_center_size(c - vec2(shift_x, shift_y), vec2(bw, bh));
                let front = Rect::from_center_size(c + vec2(shift_x, shift_y), vec2(bw, bh));
                p.add(Shape::line(vec![back.left_bottom(), back.left_top(), back.right_top()], Stroke::new(sw, ink)));
                p.rect_filled(front, CornerRadius::ZERO, ink);
            }
        }
        glyphs::SteamGlyph::Menu if family != paint::GlyphFamily::Keyboard => {
            let pill = Rect::from_center_size(c, vec2(w_px.max(side * 1.02), (side * 0.56).min(h_px)));
            p.rect_filled(pill, primitives::corner_radius(pill.height() * 0.5), fill);
            if family == paint::GlyphFamily::Xbox {
                let aw = pill.height() * 0.30;
                let ah = pill.height() * 0.26;
                p.add(Shape::convex_polygon(
                    vec![pos2(c.x + aw, c.y), pos2(c.x - aw * 0.8, c.y - ah), pos2(c.x - aw * 0.8, c.y + ah)],
                    ink,
                    Stroke::NONE,
                ));
            } else {
                let bar_w = pill.width() * 0.44;
                let bar_h = (pill.height() * 0.11).max(1.2);
                let dy = pill.height() * 0.22;
                for off in [-dy, 0.0, dy] {
                    p.rect_filled(Rect::from_center_size(pos2(c.x, c.y + off), vec2(bar_w, bar_h)), primitives::corner_radius(bar_h * 0.5), ink);
                }
            }
        }
        glyphs::SteamGlyph::XboxGuide | glyphs::SteamGlyph::Steam if family == paint::GlyphFamily::SteamDeck => {
            let _ = glyphs::paint_home_deck_badge(p, rect, glyphs::SteamGlyph::XboxGuide, s);
        }
        _ => {
            let style = if colored_xbox_face && family == paint::GlyphFamily::Xbox {
                glyphs::GlyphStyle::OdinFooterLight
            } else {
                glyphs::GlyphStyle::FooterLight
            };
            glyphs::paint_glyph(p, rect, glyph, family, style, s);
        }
    }
}

/// Paint the shared `41.5 CSS` translucent `rgba(0,0,0,0.5)` Controller Configurator footer bar
/// with dynamic `GlyphFamily` prompts (`菜单` left, action prompts right). Never hardcodes a
/// `STEAM` pill; switches cleanly between SteamDeck, Xbox, PlayStation, Nintendo, and Keyboard.
pub(crate) fn paint_controller_footer_bar(
    p: &Painter,
    view: Rect,
    scale: f32,
    family: paint::GlyphFamily,
    menu_label: &str,
    right_prompts: &[(glyphs::SteamGlyph, &str)],
) {
    paint_controller_footer_bar_with_style(p, view, scale, false, family, menu_label, right_prompts);
}

/// Paint the shared `41.5 CSS` translucent footer bar for 2-column editor pages, preserving the
/// smooth `#151619 -> #0D0E10` transition across `x = 135..401 CSS` and `rgba(0,0,0,0.5)` over
/// scrolled right-pane cards.
pub(crate) fn paint_editor_footer_bar(
    p: &Painter,
    view: Rect,
    scale: f32,
    family: paint::GlyphFamily,
    menu_label: &str,
    right_prompts: &[(glyphs::SteamGlyph, &str)],
) {
    paint_controller_footer_bar_with_style(p, view, scale, true, family, menu_label, right_prompts);
}

fn paint_controller_footer_bar_with_style(
    p: &Painter,
    view: Rect,
    scale: f32,
    two_column_blur: bool,
    family: paint::GlyphFamily,
    menu_label: &str,
    right_prompts: &[(glyphs::SteamGlyph, &str)],
) {
    let s = primitives::sanitize_scale(scale);
    let bar_h = FOOTER_HEIGHT_CSS * s;
    let bar = Rect::from_min_max(pos2(view.left(), view.bottom() - bar_h), view.max);
    if two_column_blur {
        let left_col = Color32::from_rgb(0x15, 0x16, 0x19);
        let right_col = Color32::from_rgb(0x0D, 0x0E, 0x10);
        let x_a = (view.left() + 135.0 * s).clamp(bar.left(), bar.right());
        let x_b = (view.left() + 401.0 * s).clamp(x_a, bar.right());
        p.rect_filled(Rect::from_min_max(bar.min, pos2(x_a, bar.bottom())), CornerRadius::ZERO, left_col);
        paint_h_grad_rect(p, Rect::from_min_max(pos2(x_a, bar.top()), pos2(x_b, bar.bottom())), left_col, right_col);
        p.rect_filled(Rect::from_min_max(pos2(x_b, bar.top()), bar.max), CornerRadius::ZERO, SpPalette::BAR_TRANSLUCENT_BG);
    } else {
        p.rect_filled(bar, CornerRadius::ZERO, SpPalette::BAR_TRANSLUCENT_BG);
    }
    // Crisp 1px rgba(255,255,255,0.05) top border hairline matching SteamOS footer
    let top_line = Rect::from_min_size(bar.min, vec2(bar.width(), (0.71 * s).max(0.7)));
    p.rect_filled(top_line, CornerRadius::ZERO, Color32::from_rgba_unmultiplied(255, 255, 255, 13));

    // Match the reference positions when all prompts fit. In a narrow/high-scale
    // viewport, measure both sides together before either claims its text lane.
    let label_job = |text: &str, max_width: f32| {
        let mut job = LayoutJob::default();
        if max_width.is_finite() {
            job.wrap.max_width = max_width;
            job.wrap.max_rows = 1;
            job.wrap.break_anywhere = true;
            job.wrap.overflow_character = Some('…');
        }
        job.append(
            &text.to_uppercase(),
            0.0,
            TextFormat {
                font_id: w::font_bold(12.0 * s),
                extra_letter_spacing: 0.5 * s,
                color: SpPalette::HIGH_EMPHASIS,
                ..Default::default()
            },
        );
        p.layout_job(job)
    };
    let menu = (!menu_label.is_empty()).then(|| label_job(menu_label, f32::INFINITY));
    let prompts: Vec<_> = right_prompts
        .iter()
        .copied()
        .filter(|&(_, label)| !label.is_empty())
        .map(|(glyph, label)| (glyph, label, label_job(label, f32::INFINITY)))
        .collect();
    let count = usize::from(menu.is_some()) + prompts.len();
    if count == 0 || !bar.is_positive() {
        return;
    }
    let glyph_width = |glyph| if glyph == glyphs::SteamGlyph::View { 28.0 } else { 25.0 };
    let gaps = count.saturating_sub(1) as f32 * 16.0;
    let fixed = (menu.as_ref().map_or(0.0, |_| 33.0)
        + prompts.iter().map(|(glyph, _, _)| glyph_width(*glyph) + 8.0).sum::<f32>()
        + gaps) * s;
    let mut widths: Vec<_> = menu.iter()
        .map(|gal| gal.size().x)
        .chain(prompts.iter().map(|(_, _, gal)| gal.size().x))
        .collect();
    let natural = widths.iter().sum::<f32>();
    let inset = (31.0 * s).min(((bar.width() - fixed - natural) * 0.5).max(8.0 * s))
        .min(bar.width() * 0.25);
    let mut room = bar.width() - 2.0 * inset;
    // Only shrink fixed cues on extreme widths that cannot hold their slots.
    let compact = ((room - count as f32 * 8.0 * s).max(0.0) / fixed).min(1.0);
    room = (room - fixed * compact).max(0.0);
    widths.sort_by(f32::total_cmp);
    let mut cap = f32::INFINITY;
    for (i, width) in widths.into_iter().enumerate() {
        let share = room / (count - i) as f32;
        if width > share {
            cap = share;
            break;
        }
        room -= width;
    }

    let gs = s * compact;
    let cy = bar.top() + 20.5 * s;
    let bounded = p.with_clip_rect(p.clip_rect().intersect(bar));
    let paint_label = |label: &str, gal: std::sync::Arc<egui::Galley>, x: f32, right: bool| {
        let width = gal.size().x.min(cap);
        if width <= 0.0 {
            return width;
        }
        let gal = if gal.size().x > cap { label_job(label, width) } else { gal };
        let left = if right { x - width } else { x };
        let lane = Rect::from_min_max(pos2(left, bar.top()), pos2(left + width, bar.bottom()));
        let lp = bounded.with_clip_rect(bounded.clip_rect().intersect(lane));
        let align = if right { Align2::RIGHT_CENTER } else { Align2::LEFT_CENTER };
        let pos = align.anchor_size(pos2(x, cy), gal.size()).min;
        lp.galley(pos, gal, SpPalette::HIGH_EMPHASIS);
        width
    };

    if let Some(gal) = menu {
        let guide = match family {
            paint::GlyphFamily::Keyboard => glyphs::SteamGlyph::KeyCap("Tab"),
            paint::GlyphFamily::PlayStation | paint::GlyphFamily::Nintendo => glyphs::SteamGlyph::Steam,
            paint::GlyphFamily::SteamDeck | paint::GlyphFamily::Xbox => glyphs::SteamGlyph::XboxGuide,
        };
        let g_rect = Rect::from_min_size(
            pos2(bar.left() + inset, cy - 12.5 * gs), vec2(25.0 * gs, 25.0 * gs));
        if gs > 0.0 {
            paint_controller_glyph(&bounded, g_rect, guide, family, true, gs);
        }
        paint_label(menu_label, gal, g_rect.right() + 8.0 * gs, false);
    }

    let mut rx = bar.right() - inset;
    for (glyph, label, gal) in prompts.into_iter().rev() {
        rx -= paint_label(label, gal, rx, true) + 8.0 * gs + glyph_width(glyph) * gs;
        let gh = if glyph == glyphs::SteamGlyph::View { 18.0 * gs } else { 25.0 * gs };
        let g_rect = Rect::from_min_size(pos2(rx, cy - gh * 0.5), vec2(glyph_width(glyph) * gs, gh));
        if gs > 0.0 {
            paint_controller_glyph(&bounded, g_rect, glyph, family, family == paint::GlyphFamily::Xbox, gs);
        }
        rx -= 16.0 * gs;
    }
}

// ---------------------------------------------------------------------------
// 1. Summary & Preview Page (`summary` & `preview`)
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SummaryDeviceKind {
    SteamDeck,
    Xbox,
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct SummaryCalloutRow<'a> {
    pub(crate) label: &'a str,
    pub(crate) glyph: ConfiguratorIcon,
    pub(crate) secondary_glyph: Option<ConfiguratorIcon>,
    pub(crate) focused: bool,
    pub(crate) tall: bool,
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct SummaryCalloutGroup<'a> {
    pub(crate) heading: &'a str,
    pub(crate) mode_label: Option<&'a str>,
    pub(crate) rows: &'a [SummaryCalloutRow<'a>],
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct SummaryLayout {
    pub(crate) view: Rect,
    pub(crate) header: Rect,
    pub(crate) stage_origin: Pos2,
    pub(crate) stage_scale: f32,
    pub(crate) device_rect: Rect,
    pub(crate) left_col_x: f32,
    pub(crate) right_col_x: f32,
    pub(crate) row_w: f32,
    pub(crate) bottom_y: f32,
    side_bottom: [f32; 2],
    pub(crate) content_bottom: f32,
}

impl SummaryLayout {
    pub(crate) fn compute(view: Rect, scale: f32) -> Self {
        let s = primitives::sanitize_scale(scale);
        let stage_scale = if primitives::rect_is_finite(view) && view.is_positive() {
            (view.width() / SUMMARY_STAGE_W_CSS).min(view.height() / SUMMARY_STAGE_H_CSS)
        } else {
            s
        };
        let stage_w = SUMMARY_STAGE_W_CSS * stage_scale;
        let stage_h = SUMMARY_STAGE_H_CSS * stage_scale;
        let stage_origin = pos2(
            view.center().x - stage_w * 0.5,
            view.top() + ((view.height() - stage_h) * 0.5).max(0.0),
        );
        let stage_rect = |x: f32, y: f32, w: f32, h: f32| {
            Rect::from_min_size(
                stage_origin + vec2(x * stage_scale, y * stage_scale),
                vec2(w * stage_scale, h * stage_scale),
            )
        };
        Self {
            view,
            header: Rect::from_min_size(view.min, vec2(view.width(), HEADER_HEIGHT_CSS * s)),
            stage_origin,
            stage_scale,
            device_rect: stage_rect(
                SUMMARY_DEVICE_X_CSS,
                SUMMARY_DEVICE_Y_CSS,
                SUMMARY_DEVICE_W_CSS,
                SUMMARY_DEVICE_H_CSS,
            ),
            left_col_x: stage_origin.x + 5.0 * stage_scale,
            right_col_x: stage_origin.x + 601.5 * stage_scale,
            row_w: SUMMARY_ROW_W_CSS * stage_scale,
            bottom_y: stage_origin.y + SUMMARY_BOTTOM_Y_CSS * stage_scale,
            side_bottom: [stage_origin.y; 2],
            content_bottom: view.bottom(),
        }
    }

    pub(crate) fn side_row_rect(&self, is_left: bool, stage_y: f32, tall: bool) -> Rect {
        let x = if is_left {
            self.left_col_x
        } else {
            self.right_col_x
        };
        let h = if tall {
            SUMMARY_ROW_TALL_H_CSS
        } else {
            SUMMARY_ROW_H_CSS
        };
        Rect::from_min_size(
            pos2(x, self.stage_origin.y + stage_y * self.stage_scale),
            vec2(self.row_w, h * self.stage_scale),
        )
    }
}

// Summary text stays attached to its keycap and gets as many layout rows as
// its lane needs. In particular, the slash-separated subcommands passed in by
// the real layout preview must not be reduced to their first visible command.
fn summary_galley(
    p: &Painter, text: &str, width: f32, format: TextFormat,
) -> std::sync::Arc<egui::Galley> {
    let mut job = LayoutJob::default();
    job.wrap.max_width = width.max(1.0);
    job.wrap.overflow_character = None;
    job.append(text, 0.0, format);
    let galley = p.layout_job(job.clone());
    // Prefer word boundaries; a single oversized token still needs to
    // wrap within the lane rather than entering the neighbouring column.
    if galley.size().x > job.wrap.max_width {
        job.wrap.break_anywhere = true;
        p.layout_job(job)
    } else {
        galley
    }
}

pub(crate) fn summary_text(p: &Painter, text: &str, width: f32, size: f32, ink: Color32) -> std::sync::Arc<egui::Galley> {
    summary_galley(p, text, width, TextFormat { font_id: w::font(size), color: ink, ..Default::default() })
}

/// The non-interactive summary diagram is a drag surface. Register it below
/// the selector/action hit targets so a click on either remains a click.
pub(crate) fn summary_scroll_drag(ui: &egui::Ui, id: egui::Id, body: Rect, armed: bool) -> f32 {
    let body = body.intersect(ui.clip_rect());
    if !armed || !ui.is_enabled() || ui.ctx().current_pass_index() != 0 || !body.is_positive() {
        return 0.0;
    }
    let hit = ui.interact(body, id, egui::Sense::drag());
    if hit.dragged_by(egui::PointerButton::Primary) {
        let dy = ui.input(|input| input.pointer.delta().y);
        if dy.is_finite() { return dy; }
    }
    0.0
}

fn summary_heading(p: &Painter, text: &str, width: f32, s: f32) -> std::sync::Arc<egui::Galley> {
    summary_galley(p, text, width, TextFormat {
        font_id: w::font_bold(10.0 * s), extra_letter_spacing: 0.5 * s,
        color: SpPalette::GREYNEUTRAL_11, ..Default::default()
    })
}

fn summary_row_ink(row: SummaryCalloutRow<'_>) -> Color32 {
    if row.focused { SpPalette::HIGH_EMPHASIS } else { SpPalette::FIELD_LABEL }
}

fn summary_side_text_lane(rect: Rect, row: SummaryCalloutRow<'_>, is_left: bool, s: f32) -> (f32, f32) {
    let glyph_budget = (12.0 + SUMMARY_GLYPH_W_CSS + 8.5
        + if row.secondary_glyph.is_some() { 16.0 + SUMMARY_GLYPH_W_CSS } else { 0.0 }) * s;
    let outer = SUMMARY_ROW_PAD_CSS * s;
    if is_left { (rect.left() + outer, rect.right() - glyph_budget) }
    else { (rect.left() + glyph_budget, rect.right() - outer) }
}

fn summary_side_row_height(p: &Painter, rect: Rect, row: SummaryCalloutRow<'_>, is_left: bool, s: f32) -> f32 {
    if row.label.is_empty() { return rect.height(); }
    let (left, right) = summary_side_text_lane(rect, row, is_left, s);
    let text = summary_text(p, row.label, right - left, 10.0 * s, summary_row_ink(row));
    // Reserve enough for the retained keycap anchor as well as the full
    // wrapped galley, even in the shorter trackpad group rows.
    let h = text.size().y;
    let base_center = if row.tall { 12.5 } else { (rect.height() / s * 0.5).min(12.5) };
    let preferred = base_center + if row.secondary_glyph.is_some() { 2.2 } else { -0.6 };
    let cy = summary_text_y(0.0, preferred * s, h, s);
    summary_text_step(0.0, cy, h, rect.height(), s).max(h + 4.0 * s)
}

fn summary_text_y(top: f32, preferred: f32, text_height: f32, s: f32) -> f32 {
    // Preserve the official one-line anchor; a wrapped label starts inside
    // its row and the measured height advances the next keycap row.
    preferred.max(top + text_height * 0.5 + s)
}

fn summary_text_step(top: f32, center: f32, text_height: f32, floor: f32, s: f32) -> f32 {
    floor.max(center - top + text_height * 0.5 + s)
}

pub(crate) fn paint_summary_callout_row(
    p: &Painter,
    rect: Rect,
    row: SummaryCalloutRow<'_>,
    is_left: bool,
    family: paint::GlyphFamily,
    stage_scale: f32,
) {
    if !primitives::rect_is_finite(rect) || !rect.is_positive() { return; }
    let s = stage_scale;
    if row.focused {
        p.rect_filled(rect, primitives::corner_radius(SUMMARY_ROW_RADIUS_CSS * s), SUMMARY_FOCUS_BG);
    }
    let glyph_w = SUMMARY_GLYPH_W_CSS * s;
    let glyph_h = SUMMARY_GLYPH_H_CSS * s;
    // The primary and soft-pull keycaps remain at the leading text line.
    let from_top = if row.tall { 12.5 } else { (rect.height() / s * 0.5).min(12.5) };
    let cy = rect.top() + from_top * s;
    let text_cy = cy + (if row.secondary_glyph.is_some() { 2.2 } else { -0.6 }) * s;
    let x = if is_left { rect.right() - 12.0 * s - glyph_w * 0.5 }
        else { rect.left() + 12.0 * s + glyph_w * 0.5 };
    let glyph = Rect::from_center_size(pos2(x, cy), vec2(glyph_w, glyph_h));
    paint_configurator_icon(p, glyph, row.glyph, family, true, s * 0.65);
    if let Some(sec) = row.secondary_glyph {
        let dx = (16.0 + SUMMARY_GLYPH_W_CSS) * s;
        let sec_rect = glyph.translate(vec2(if is_left { -dx } else { dx }, 2.2 * s));
        paint_configurator_icon(p, sec_rect, sec, family, true, s * 0.65);
    }
    if !row.label.is_empty() {
        let (left, right) = summary_side_text_lane(rect, row, is_left, s);
        let ink = summary_row_ink(row);
        let galley = summary_text(p, row.label, right - left, 10.0 * s, ink);
        let h = galley.size().y;
        let y = summary_text_y(rect.top(), text_cy, h, s).min(rect.bottom() - h * 0.5 - s);
        let (x, align) = if is_left { (right, Align2::RIGHT_CENTER) } else { (left, Align2::LEFT_CENTER) };
        paint::line_galley(p, pos2(x, y), align, row.label, galley, ink);
    }
}

/// Paint a side-column trackpad callout group below the measured side rows.
pub(crate) fn paint_summary_side_group(
    p: &Painter,
    layout: &SummaryLayout,
    is_left: bool,
    stage_y: f32,
    group: SummaryCalloutGroup<'_>,
    focused: bool,
    family: paint::GlyphFamily,
) -> Rect {
    let s = layout.stage_scale;
    let pad = SUMMARY_ROW_PAD_CSS * s;
    let x = if is_left { layout.left_col_x } else { layout.right_col_x };
    let top = (layout.stage_origin.y + stage_y * s).max(layout.side_bottom[usize::from(!is_left)]);
    // The original left heading aligns near its left-keycap gutter.
    let heading_x = x + if is_left { 151.5 * s } else { pad };
    let width = (x + layout.row_w - heading_x - pad).max(1.0);
    let heading = summary_heading(p, group.heading, width, s);
    let hy = summary_text_y(0.0, 8.7 * s, heading.size().y, s);
    let heading_h = summary_text_step(0.0, hy, heading.size().y, 20.0 * s, s);
    let ink = SpPalette::FIELD_LABEL;
    let mode = group.mode_label.map(|text| (text, summary_text(p, text, width, 10.0 * s, ink)));
    let mode_h = mode.as_ref().map_or(0.0, |(_, g)| {
        let h = g.size().y;
        summary_text_step(0.0, summary_text_y(0.0, 7.75 * s, h, s), h, 15.5 * s, s)
    });
    let row_step = 17.0 * s;
    let mut y = top + pad + heading_h + mode_h;
    let rows: Vec<_> = group.rows.iter().map(|&row| {
        let mut rect = Rect::from_min_size(pos2(x, y), vec2(layout.row_w, row_step));
        rect.max.y = y + summary_side_row_height(p, rect, row, is_left, s);
        y = rect.bottom();
        (row, rect)
    }).collect();
    let rect = Rect::from_min_max(pos2(x, top), pos2(x + layout.row_w, y + pad));
    if focused {
        p.rect_filled(rect, primitives::corner_radius(SUMMARY_ROW_RADIUS_CSS * s), SUMMARY_FOCUS_BG);
    }
    let header_top = top + pad;
    let yy = summary_text_y(header_top, header_top + 8.7 * s, heading.size().y, s);
    paint::line_galley(p, pos2(heading_x, yy), Align2::LEFT_CENTER, group.heading, heading, SpPalette::GREYNEUTRAL_11);
    if let Some((text, galley)) = mode {
        let yy = header_top + heading_h;
        let cy = summary_text_y(yy, yy + 7.75 * s, galley.size().y, s);
        paint::line_galley(p, pos2(heading_x, cy), Align2::LEFT_CENTER, text, galley, ink);
    }
    for (row, rect) in rows { paint_summary_callout_row(p, rect, row, is_left, family, s); }
    rect
}

/// Structural Steam Deck or Xbox controller wireframe diagram matching SteamOS
/// `controllerconfigurator/{summary,preview}` (`~1.5px` vector linework).
pub(crate) fn paint_device_wireframe(
    p: &Painter,
    rect: Rect,
    device: SummaryDeviceKind,
    scale: f32,
) {
    if !primitives::rect_is_finite(rect) {
        return;
    }
    let sw = (1.25 * (scale / 2.305).max(0.65)).clamp(1.0, 2.0);
    let stroke = Stroke::new(sw, WIREFRAME_STROKE_COLOR);
    let deck_outer_stroke = Stroke::new(sw, Color32::from_rgb(0x83, 0x8A, 0x92));
    let xbox_outer_stroke = Stroke::new((3.2 * (scale / 2.305)).clamp(1.4, 3.8), Color32::from_rgb(0x67, 0x70, 0x7B));
    let subtle = Stroke::new((sw * 0.90).max(1.0), Color32::from_rgb(0x56, 0x5E, 0x68));
    let sx = rect.width() / 370.5;
    let sy = rect.height() / 298.0;
    let sp = |stage_x: f32, stage_y: f32| {
        pos2(rect.left() + (stage_x - 231.5) * sx, rect.top() + (stage_y - 25.5) * sy)
    };

    match device {
        SummaryDeviceKind::SteamDeck => {
            // Exact measured stage coordinates inside 833 x 468.5 stage:
            // Outer shell: x=231.7..601.3, y=104.1..249.1 with exact top (30.5) vs bottom (37.0) radii
            let body = Rect::from_min_max(sp(231.7, 104.1), sp(601.3, 249.1));
            let r_top = (30.5 * sx).round().clamp(1.0, 255.0) as u8;
            let r_bot = (37.0 * sx).round().clamp(1.0, 255.0) as u8;
            p.rect_stroke(
                body,
                CornerRadius { nw: r_top, ne: r_top, sw: r_bot, se: r_bot },
                deck_outer_stroke,
                StrokeKind::Inside,
            );

            // Top shoulder bumpers (`L1/R1`) + Volume (`-`/`+`) + Power button pips above y=104.1
            for (x_out, x_mid, x_in) in [(245.5, 252.0, 288.0), (587.5, 581.0, 545.0)] {
                let bump = vec![
                    sp(x_out, 105.5),
                    sp(x_mid, 100.8),
                    sp(x_in, 100.8),
                    sp(x_in + if x_in < 400.0 { 4.0 } else { -4.0 }, 104.1),
                ];
                p.add(Shape::line(bump, subtle));
            }
            for (bx0, bx1) in [(321.1_f32, 328.9), (334.5, 342.3), (502.4, 509.8)] {
                let pip = Rect::from_min_max(sp(bx0, 101.6), sp(bx1, 104.1));
                p.rect_stroke(pip, CornerRadius::ZERO, subtle, StrokeKind::Inside);
            }

            // Center 16:10 display bezel (`x=317.15..514.55`, `y=114.97..238.20`, lands on exact y=265..548px)
            let screen = Rect::from_min_max(sp(317.15, 114.97), sp(514.55, 238.20));
            p.rect_stroke(screen, CornerRadius::ZERO, deck_outer_stroke, StrokeKind::Inside);

            // Left & right square trackpads (`centers (285.48, 174.63)` & `(547.09, 174.63)`, `39.9 x 39.5`)
            for pad_cx in [285.48_f32, 547.09] {
                let pad = Rect::from_center_size(sp(pad_cx, 174.63), vec2(39.91 * sx, 39.48 * sy));
                p.rect_stroke(pad, primitives::corner_radius(5.0 * sx), subtle, StrokeKind::Inside);
            }

            // Left & right analog sticks (`centers (288.73, 133.41)` & `(543.40, 133.41)`, `r=10.2` outer)
            for stick_cx in [288.73_f32, 543.40] {
                let stick_c = sp(stick_cx, 133.41);
                p.circle_stroke(stick_c, 10.2 * sx, subtle);
                p.circle_stroke(stick_c, 6.8 * sx, subtle);
            }

            // Upper View / Menu tiny oval pills (`(275.06, 113.67)` & `(557.94, 113.67)`, `13.0 x 6.1`)
            for pill_cx in [275.06_f32, 557.94] {
                let top_pill = Rect::from_center_size(sp(pill_cx, 113.67), vec2(13.02 * sx, 6.07 * sy));
                p.rect_stroke(top_pill, primitives::corner_radius(top_pill.height() * 0.5), subtle, StrokeKind::Inside);
            }

            // Lower Steam/Guide & QAM pill outlines (`(295.45, 205.86)` & `(537.11, 205.86)`, `20.0 x 8.2`)
            for (idx, pill_cx) in [295.45_f32, 537.11].into_iter().enumerate() {
                let bot_pill = Rect::from_center_size(sp(pill_cx, 205.86), vec2(19.96 * sx, 8.24 * sy));
                p.rect_stroke(bot_pill, primitives::corner_radius(bot_pill.height() * 0.5), subtle, StrokeKind::Inside);
                if idx == 1 {
                    let pc = bot_pill.center();
                    for off in [-3.4_f32, 0.0, 3.4] {
                        p.circle_filled(pc + vec2(off * sx, 0.0), (1.0 * sx).max(1.2), WIREFRAME_STROKE_COLOR);
                    }
                }
            }

            // Left D-pad clean 12-vertex cross outline (`center (255.76, 126.47)`, zero internal seams)
            let (dx, dy) = (255.76_f32, 126.47_f32);
            let ax = 14.97_f32;
            let ay = 13.66_f32;
            let t = 4.5_f32;
            let dpad_cross = vec![
                sp(dx - t, dy - ay), sp(dx + t, dy - ay),
                sp(dx + t, dy - t), sp(dx + ax, dy - t),
                sp(dx + ax, dy + t), sp(dx + t, dy + t),
                sp(dx + t, dy + ay), sp(dx - t, dy + ay),
                sp(dx - t, dy + t), sp(dx - ax, dy + t),
                sp(dx - ax, dy - t), sp(dx - t, dy - t),
            ];
            p.add(Shape::closed_line(dpad_cross, subtle));

            // Right ABXY cluster circles WITH `Y/B/A/X` letters (`center (578.33, 124.95)`)
            let face_c = sp(578.33, 124.95);
            let fr = 5.4 * sx;
            let fo = 10.8 * sx;
            let l_font = w::font((fr * 1.4).max(5.0));
            for (dx, dy, ch) in [(0.0, -fo, "Y"), (fo, 0.0, "B"), (0.0, fo, "A"), (-fo, 0.0, "X")] {
                let c = face_c + vec2(dx, dy);
                p.circle_stroke(c, fr, subtle);
                paint::line(p, c, Align2::CENTER_CENTER, ch, l_font.clone(), WIREFRAME_STROKE_COLOR, fr * 2.0);
            }
        }
        SummaryDeviceKind::Xbox => {
            // Exact measured symmetric Xbox stroke centerline inside 833 x 468.5 stage
            // (mirror axis x=417.0, top crest 46.6, center top 53.8, bottom arch 230.6, 3.2px #67707B).
            const HALF_LEFT: [(f32, f32); 29] = [
                (417.0, 53.8),
                (368.0, 53.8),
                (358.0, 51.4),
                (348.0, 47.0),
                (340.0, 46.6),
                (330.0, 48.2),
                (318.0, 52.2),
                (304.0, 59.4),
                (290.0, 73.5),
                (280.5, 84.5),
                (271.5, 101.0),
                (265.2, 118.0),
                (258.5, 137.0),
                (251.2, 159.0),
                (244.8, 181.0),
                (239.4, 203.0),
                (235.6, 224.5),
                (233.8, 245.5),
                (234.2, 261.5),
                (236.6, 276.0),
                (242.8, 289.2),
                (250.5, 297.2),
                (263.5, 302.6),
                (279.5, 301.8),
                (288.5, 294.8),
                (297.8, 281.2),
                (307.2, 267.2),
                (317.8, 252.8),
                (334.5, 236.2),
            ];
            let mut silhouette: Vec<Pos2> = Vec::with_capacity(64);
            for &(lx, y) in &HALF_LEFT {
                silhouette.push(sp(834.0 - lx, y));
            }
            silhouette.push(sp(834.0 - 352.0, 231.0));
            silhouette.push(sp(834.0 - 373.1, 230.6));
            silhouette.push(sp(373.1, 230.6));
            silhouette.push(sp(352.0, 231.0));
            for &(lx, y) in HALF_LEFT.iter().rev() {
                silhouette.push(sp(lx, y));
            }
            p.add(Shape::closed_line(silhouette, xbox_outer_stroke));

            // Inner shoulder bumper seam + top-center ridge + curved yoke wrapping under Xbox Guide
            let bumper_stroke = Stroke::new((2.2 * (scale / 2.305)).clamp(1.2, 2.8), Color32::from_rgb(0x67, 0x70, 0x7B));
            const BUMPER_LEFT: [(f32, f32); 9] = [
                (290.5, 73.8),
                (300.5, 70.2),
                (310.5, 65.5),
                (320.5, 61.9),
                (330.5, 59.6),
                (340.5, 58.6),
                (350.5, 58.6),
                (362.0, 60.9),
                (368.0, 61.4),
            ];
            let mut top_seam: Vec<Pos2> = BUMPER_LEFT.iter().map(|&(x, y)| sp(x, y)).collect();
            for &(x, y) in BUMPER_LEFT.iter().rev() {
                top_seam.push(sp(834.0 - x, y));
            }
            p.add(Shape::line(top_seam, bumper_stroke));

            // Curved Guide yoke dipping beneath the Xbox sphere (`y=58.6 -> 98.9`)
            const YOKE_LEFT: [(f32, f32); 9] = [
                (346.5, 59.2),
                (350.5, 65.3),
                (356.5, 72.6),
                (362.5, 79.8),
                (368.5, 86.7),
                (374.5, 91.9),
                (380.5, 95.4),
                (386.5, 97.4),
                (398.5, 98.9),
            ];
            let mut yoke: Vec<Pos2> = YOKE_LEFT.iter().map(|&(x, y)| sp(x, y)).collect();
            for &(x, y) in YOKE_LEFT.iter().rev() {
                yoke.push(sp(834.0 - x, y));
            }
            p.add(Shape::line(yoke, subtle));

            // Center Xbox Guide sphere (`cx=416.28, cy=77.19, r=16.0`) with authentic curved X cutouts
            let guide = sp(416.28, 77.19);
            let gr = 16.0 * sx;
            p.circle_filled(guide, gr, SpPalette::GREYNEUTRAL_10);
            let x_sw = (gr * 0.24).clamp(1.8, 4.6);
            let x_col = SpPalette::GREYNEUTRAL_2;
            p.add(Shape::line(vec![
                guide + vec2(-gr * 0.64, -gr * 0.68),
                guide + vec2(-gr * 0.16, -gr * 0.28),
                guide + vec2(gr * 0.28, gr * 0.14),
                guide + vec2(gr * 0.68, gr * 0.66),
            ], Stroke::new(x_sw, x_col)));
            p.add(Shape::line(vec![
                guide + vec2(gr * 0.64, -gr * 0.68),
                guide + vec2(gr * 0.16, -gr * 0.28),
                guide + vec2(-gr * 0.28, gr * 0.14),
                guide + vec2(-gr * 0.68, gr * 0.66),
            ], Stroke::new(x_sw, x_col)));

            // Center View & Menu small circles (`(390.25, 116.02)` and `(443.62, 116.02)`, `r=8.0`)
            p.circle_stroke(sp(390.25, 116.02), 8.0 * sx, subtle);
            p.circle_stroke(sp(443.62, 116.02), 8.0 * sx, subtle);

            // Left upper stick (`322.35, 116.24`) & right lower stick (`466.18, 172.64`) concentric rings
            for c in [sp(322.35, 116.24), sp(466.18, 172.64)] {
                p.circle_stroke(c, 26.5 * sx, subtle);
                p.circle_stroke(c, 21.3 * sx, stroke);
                p.circle_stroke(c, 13.9 * sx, subtle);
            }

            // Left lower circular D-pad + clean 12-vertex cross (`(367.26, 176.55)`, `r=31.0`, zero inner seams)
            let (dx, dy) = (367.26_f32, 176.55_f32);
            p.circle_stroke(sp(dx, dy), 31.0 * sx, subtle);
            let a = 26.5_f32;
            let t = 7.4_f32;
            let x_cross = vec![
                sp(dx - t, dy - a), sp(dx + t, dy - a),
                sp(dx + t, dy - t), sp(dx + a, dy - t),
                sp(dx + a, dy + t), sp(dx + t, dy + t),
                sp(dx + t, dy + a), sp(dx - t, dy + a),
                sp(dx - t, dy + t), sp(dx - a, dy + t),
                sp(dx - a, dy - t), sp(dx - t, dy - t),
            ];
            p.add(Shape::closed_line(x_cross, subtle));

            // Right upper ABXY circles WITH `Y/B/A/X` letters (exact measured centers)
            let fr = 13.0 * sx;
            let l_font = w::font_semibold((fr * 1.35).max(6.0));
            for (cx_s, cy_s, ch) in [
                (513.25, 91.95, "Y"),
                (538.41, 117.11, "B"),
                (513.25, 141.84, "A"),
                (487.22, 117.11, "X"),
            ] {
                let c = sp(cx_s, cy_s);
                p.circle_stroke(c, fr, stroke);
                paint::line(p, c, Align2::CENTER_CENTER, ch, l_font.clone(), WIREFRAME_STROKE_COLOR, fr * 2.0);
            }
        }
    }
}

/// Flowing production view: compute in content coordinates but paint only in
/// the real scrolling body. The footer and input stay independently clipped.
pub(crate) struct SummaryFlow<'a> {
    pub(crate) clip: Rect,
    pub(crate) right_header_space: f32,
    pub(crate) trackpads: Option<[SummaryCalloutGroup<'a>; 2]>,
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn paint_summary_page(
    p: &Painter,
    view: Rect,
    scale: f32,
    device: SummaryDeviceKind,
    header_title: Option<&str>,
    family: paint::GlyphFamily,
    left_rows: &[SummaryCalloutRow<'_>],
    right_rows: &[SummaryCalloutRow<'_>],
    bottom_columns: &[SummaryCalloutGroup<'_>],
) -> SummaryLayout {
    paint_summary_flow(p, view, scale, device, header_title, family, left_rows, right_rows, bottom_columns, None)
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn paint_summary_flow(
    p: &Painter,
    view: Rect,
    scale: f32,
    device: SummaryDeviceKind,
    header_title: Option<&str>,
    family: paint::GlyphFamily,
    left_rows: &[SummaryCalloutRow<'_>],
    right_rows: &[SummaryCalloutRow<'_>],
    bottom_columns: &[SummaryCalloutGroup<'_>],
    flow: Option<SummaryFlow<'_>>,
) -> SummaryLayout {
    paint_summary_flow_with_read_only_focus(
        p, view, scale, device, header_title, family, left_rows, right_rows, bottom_columns, flow, None,
    )
}

#[derive(Clone, Copy)]
pub(crate) enum SummaryReadOnlyTarget {
    SideRow { left: bool, index: usize },
    BottomGroup { index: usize },
}

/// Give the read-only host the very same rectangles used to paint the diagram.
/// The optional callback supplies focus appearance only, never edit intents.
#[allow(clippy::too_many_arguments)]
pub(crate) fn paint_summary_flow_with_read_only_focus(
    p: &Painter,
    view: Rect,
    scale: f32,
    device: SummaryDeviceKind,
    header_title: Option<&str>,
    family: paint::GlyphFamily,
    left_rows: &[SummaryCalloutRow<'_>],
    right_rows: &[SummaryCalloutRow<'_>],
    bottom_columns: &[SummaryCalloutGroup<'_>],
    flow: Option<SummaryFlow<'_>>,
    mut read_only_focus: Option<&mut dyn FnMut(SummaryReadOnlyTarget, Rect) -> bool>,
) -> SummaryLayout {
    let s = primitives::sanitize_scale(scale);
    if !primitives::rect_is_finite(view) || !view.is_positive() {
        return SummaryLayout::compute(view, s);
    }
    let nominal_header_h = HEADER_HEIGHT_CSS * s;
    let title_pad = (HEADER_TITLE_X_CSS * s).min(view.width() * 0.20);
    let title_ink = SpPalette::FIELD_LABEL;
    let full_title = flow.as_ref().and(header_title).map(|title| {
        summary_galley(p, title, view.width() - 2.0 * title_pad, TextFormat {
            font_id: w::font_medium(16.0 * s), color: title_ink, ..Default::default()
        })
    });
    let header_h = full_title.as_ref().map_or(nominal_header_h, |galley|
        nominal_header_h.max(galley.size().y + 12.0 * s));
    let mut geometry = view;
    if let Some(flow) = &flow {
        // A short viewport may scroll instead of shrinking the keycaps. The
        // nominal design still fits its original box when there is room.
        let stage_h = SUMMARY_STAGE_H_CSS * (view.width() / SUMMARY_STAGE_W_CSS).min(s);
        geometry.max.y = geometry.max.y.max(geometry.min.y + stage_h);
        geometry = geometry.translate(vec2(0.0, header_h - nominal_header_h));
        let probe = SummaryLayout::compute(geometry, s);
        let right_start = if device == SummaryDeviceKind::SteamDeck { 79.0 } else { 134.5 };
        if flow.right_header_space > 0.0 {
            let selector_clear = view.top() + header_h + flow.right_header_space;
            let shift = (selector_clear - (probe.stage_origin.y + right_start * probe.stage_scale)).max(0.0);
            geometry = geometry.translate(vec2(0.0, shift));
        }
    }
    let mut layout = SummaryLayout::compute(geometry, s);
    layout.view = view;
    layout.header = Rect::from_min_size(view.min, vec2(view.width(), header_h));
    let bounds = flow.as_ref().map_or(view, |f| {
        f.clip.intersect(Rect::from_min_max(view.min, pos2(view.right(), f.clip.bottom().max(view.top()))))
    });
    let p = p.with_clip_rect(p.clip_rect().intersect(bounds));
    let backdrop = p.add(Shape::Noop);
    p.rect_filled(layout.header, CornerRadius::ZERO, SpPalette::BAR_TRANSLUCENT_BG);
    if let Some((title, galley)) = header_title.zip(full_title) {
        paint::line_galley(&p, pos2(view.left() + title_pad, layout.header.center().y), Align2::LEFT_CENTER,
            title, galley, title_ink);
    } else if let Some(title) = header_title {
        paint::line(
            &p,
            pos2(view.left() + HEADER_TITLE_X_CSS * s, layout.header.center().y),
            Align2::LEFT_CENTER,
            title,
            w::font_medium(16.0 * s),
            SpPalette::FIELD_LABEL,
            (view.width() - HEADER_TITLE_X_CSS * 2.0 * s).max(1.0),
        );
    }

    paint_device_wireframe(&p, layout.device_rect, device, layout.stage_scale);

    let start_y = match device {
        SummaryDeviceKind::SteamDeck => 62.0,
        SummaryDeviceKind::Xbox => 134.5,
    };
    for (index, (is_left, start, rows)) in [
        (true, start_y, left_rows),
        (false, if device == SummaryDeviceKind::SteamDeck { 79.0 } else { 134.5 }, right_rows),
    ].into_iter().enumerate() {
        let mut stage_y = start;
        for (index, &row) in rows.iter().enumerate() {
            let mut rect = layout.side_row_rect(is_left, stage_y, row.tall);
            let height = summary_side_row_height(&p, rect, row, is_left, layout.stage_scale);
            rect.max.y = rect.top() + height;
            let mut row = row;
            if let Some(focus) = read_only_focus.as_deref_mut() {
                row.focused |= focus(SummaryReadOnlyTarget::SideRow { left: is_left, index }, rect);
            }
            paint_summary_callout_row(&p, rect, row, is_left, family, layout.stage_scale);
            stage_y += height / layout.stage_scale;
        }
        layout.side_bottom[index] = layout.stage_origin.y + stage_y * layout.stage_scale;
    }

    if let Some(groups) = flow.as_ref().and_then(|flow| flow.trackpads) {
        // Both trackpad columns are part of the measured body, not late
        // overlays that can cover the bottom action-set columns.
        for (index, group) in groups.into_iter().enumerate() {
            let rect = paint_summary_side_group(&p, &layout, index == 0, 195.0, group, false, family);
            layout.side_bottom[index] = layout.side_bottom[index].max(rect.bottom());
        }
    }
    layout.content_bottom = layout.header.bottom().max(layout.device_rect.bottom())
        .max(layout.side_bottom[0]).max(layout.side_bottom[1]);
    if !bottom_columns.is_empty() {
        let ss = layout.stage_scale;
        let glyph_w = SUMMARY_GLYPH_W_CSS * ss;
        let glyph_h = SUMMARY_GLYPH_H_CSS * ss;
        let step = SUMMARY_BOTTOM_ROW_STEP_CSS * ss;
        let max_side = layout.side_bottom[0].max(layout.side_bottom[1]);
        layout.bottom_y = layout.bottom_y.max(max_side + 4.0 * ss);
        // Official flex-space-around anchors remain in place; each lane
        // ends before the next anchor, even between gyro and right stick.
        const DECK_5_XS: [f32; 5] = [96.5, 248.0, 409.5, 533.0, 694.5];
        const XBOX_4_XS: [f32; 4] = [121.0, 307.5, 483.5, 670.0];
        let count = bottom_columns.len();
        let fallback_span = (SUMMARY_STAGE_W_CSS - 160.0) / count as f32;
        let anchor = |idx| match count {
            5 => DECK_5_XS[idx],
            4 => XBOX_4_XS[idx],
            _ => 80.0 + idx as f32 * fallback_span,
        };

        for (idx, col) in bottom_columns.iter().enumerate() {
            let x_stage = anchor(idx);
            let right = if idx + 1 < count { anchor(idx + 1) } else { SUMMARY_STAGE_W_CSS };
            let x = layout.stage_origin.x + x_stage * ss;
            let col_w = (right - x_stage - 5.0).clamp(1.0, 135.0) * ss;
            let mut y = layout.bottom_y;
            let plate = read_only_focus.as_ref().map(|_| p.add(Shape::Noop));
            let header = summary_heading(&p, col.heading, col_w, ss);
            let h = header.size().y;
            let cy = summary_text_y(y, y + 8.7 * ss, h, ss);
            paint::line_galley(&p, pos2(x, cy), Align2::LEFT_CENTER, col.heading, header, SpPalette::GREYNEUTRAL_11);
            y += summary_text_step(y, cy, h, 20.0 * ss, ss);
            let ink = SpPalette::FIELD_LABEL;
            if let Some(mode) = col.mode_label {
                let galley = summary_text(&p, mode, col_w, 10.0 * ss, ink);
                let h = galley.size().y;
                let cy = summary_text_y(y, y + 7.75 * ss, h, ss);
                paint::line_galley(&p, pos2(x, cy), Align2::LEFT_CENTER, mode, galley, ink);
                y += summary_text_step(y, cy, h, 17.5 * ss, ss);
            } else {
                y += 2.0 * ss;
            }
            for row in col.rows {
                let g_rect = Rect::from_min_size(pos2(x, y), vec2(glyph_w, glyph_h));
                paint_configurator_icon(&p, g_rect, row.glyph, family, true, ss * 0.65);
                let text_x = g_rect.right() + 5.0 * ss;
                let galley = summary_text(&p, row.label, col_w - (text_x - x), 10.0 * ss, ink);
                let h = galley.size().y;
                let cy = summary_text_y(y, g_rect.center().y - 0.95 * ss, h, ss);
                paint::line_galley(&p, pos2(text_x, cy), Align2::LEFT_CENTER, row.label, galley, ink);
                y += summary_text_step(y, cy, h, step, ss);
            }
            if let (Some(plate), Some(focus)) = (plate, read_only_focus.as_deref_mut()) {
                let rect = Rect::from_min_max(pos2(x, layout.bottom_y), pos2(x + col_w, y));
                if focus(SummaryReadOnlyTarget::BottomGroup { index: idx }, rect) {
                    p.set(plate, Shape::rect_filled(
                        rect, primitives::corner_radius(SUMMARY_ROW_RADIUS_CSS * ss), SUMMARY_FOCUS_BG,
                    ));
                }
            }
            layout.content_bottom = layout.content_bottom.max(y);
        }
    }

    let bottom = if flow.is_some() { layout.content_bottom.max(view.bottom()) } else { view.bottom() };
    let bg = Rect::from_min_max(view.min, pos2(view.right(), bottom));
    p.set(backdrop, Shape::rect_filled(bg, CornerRadius::ZERO, SpPalette::GREYNEUTRAL_2));
    layout
}

// ---------------------------------------------------------------------------
// 2. Editor Subpages (8 Left-Rail Sections + 200+10+40 Binding/Gear Groups)
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ConfiguratorNavTab {
    Buttons,
    Dpad,
    Triggers,
    Joysticks,
    Trackpads,
    Gyro,
    VirtualMenus,
    ActionSets,
}

impl ConfiguratorNavTab {
    pub(crate) const TOP_GROUP: [Self; 6] = [
        Self::Buttons,
        Self::Dpad,
        Self::Triggers,
        Self::Joysticks,
        Self::Trackpads,
        Self::Gyro,
    ];

    pub(crate) const BOTTOM_PINNED: [Self; 2] = [Self::VirtualMenus, Self::ActionSets];

    pub(crate) const ALL: [Self; 8] = [
        Self::Buttons,
        Self::Dpad,
        Self::Triggers,
        Self::Joysticks,
        Self::Trackpads,
        Self::Gyro,
        Self::VirtualMenus,
        Self::ActionSets,
    ];

    pub(crate) const fn is_bottom_pinned(self) -> bool {
        matches!(self, Self::VirtualMenus | Self::ActionSets)
    }
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct EditorShellLayout {
    pub(crate) view: Rect,
    pub(crate) scale: f32,
    pub(crate) header: Rect,
    pub(crate) rail: Rect,
    pub(crate) pane: Rect,
    pub(crate) content_x: f32,
    pub(crate) card_w: f32,
    pub(crate) title_rect: Rect,
    pub(crate) help_btn_rect: Rect,
    pub(crate) rail_divider_y: f32,
    rail_row_h: f32,
    rail_pinned_top: f32,
}

impl EditorShellLayout {
    pub(crate) fn compute(view: Rect, scale: f32) -> Self {
        let s = primitives::sanitize_scale(scale);
        let rail_w = (view.width() * 0.20)
            .max(240.0 * s)
            .min(EDITOR_RAIL_W_CSS * s)
            .min(view.width() * 0.34);
        let split_x = view.left() + rail_w;
        let rail = Rect::from_min_max(view.min, pos2(split_x, view.bottom()));
        let pane = Rect::from_min_max(pos2(split_x, view.top()), view.max);
        let pad_x = (EDITOR_PANE_PAD_X_CSS * s).min(pane.width() * 0.15);
        let max_fit_w = (pane.width() - pad_x - (pad_x - 1.5 * s).max(0.0)).max(1.0);
        let card_w = (EDITOR_CARD_MAX_W_CSS * s).min(max_fit_w);
        let content_x = pane.left() + pad_x;
        let help_h=(HELP_BTN_H_CSS*s).max(paint::MIN_HIT_TARGET_PX);
        let help_w=(HELP_BTN_W_CSS*s).max(paint::MIN_HIT_TARGET_PX).min(card_w);
        let title_h=(EDITOR_TITLE_H_CSS*s).max(help_h-EDITOR_TITLE_TO_FIRST_GAP_CSS*s+2.0*s);
        let title_rect = Rect::from_min_size(
            pos2(content_x, view.top() + EDITOR_PANE_PAD_TOP_CSS * s),
            vec2(card_w, title_h),
        );
        let help_btn_rect = Rect::from_min_size(
            pos2(content_x+card_w-help_w,title_rect.top()),
            vec2(help_w,help_h),
        );
        let ref_bottom_gap = (REF_VIEWPORT_H_CSS
            - EDITOR_RAIL_PINNED_BOTTOM_Y_CSS
            - 2.0 * EDITOR_RAIL_ROW_H_CSS
            - FOOTER_HEIGHT_CSS
            - 2.0)
            .max(15.5);
        let top_tab_y=view.top()+HEADER_HEIGHT_CSS*s;
        let rail_bottom=(view.bottom()-(FOOTER_HEIGHT_CSS+1.0)*s).max(top_tab_y);
        let regular_h=EDITOR_RAIL_ROW_H_CSS*s;
        let ref_pin=rail_bottom-2.0*regular_h-ref_bottom_gap*s;
        let ref_min=top_tab_y+6.0*regular_h+16.0*s;
        let (rail_row_h,rail_pinned_top,rail_divider_y)=if ref_pin>=ref_min {
            (regular_h,ref_pin,ref_pin-EDITOR_RAIL_DIVIDER_GAP_CSS*s)
        }else{
            // The old max(ref_min) pushed both bottom tabs below the rail
            // at 150%. Fit all eight targets inside the actual content band;
            // keep 44-point rows whenever the viewport can hold them.
            let available=(rail_bottom-top_tab_y).max(0.0);
            let gap=(EDITOR_RAIL_DIVIDER_GAP_CSS*s).min((available-8.0*paint::MIN_HIT_TARGET_PX).max(0.0));
            let h=((available-gap)/8.0).min(regular_h).max(0.0);
            let pin=rail_bottom-2.0*h;
            (h,pin,pin-gap*0.5)
        };

        Self {
            view,
            scale: s,
            header: Rect::from_min_size(view.min, vec2(view.width(), HEADER_HEIGHT_CSS * s)),
            rail,
            pane,
            content_x,
            card_w,
            title_rect,
            help_btn_rect,
            rail_divider_y,
            rail_row_h,
            rail_pinned_top,
        }
    }

    pub(crate) fn rail_tab_rect(&self, tab: ConfiguratorNavTab) -> Rect {
        let s = self.scale;
        let h=self.rail_row_h;
        let y = if tab.is_bottom_pinned() {
            let base=self.rail_pinned_top;
            match tab {
                ConfiguratorNavTab::VirtualMenus => base,
                ConfiguratorNavTab::ActionSets => base + h,
                _ => base,
            }
        } else {
            let idx = ConfiguratorNavTab::TOP_GROUP
                .iter()
                .position(|&t| t == tab)
                .unwrap_or(0) as f32;
            self.view.top()+HEADER_HEIGHT_CSS*s+idx*h
        };
        Rect::from_min_size(pos2(self.rail.left(), y), vec2(self.rail.width(), h))
    }

    pub(crate) fn content_bottom_pad(&self) -> f32 {
        EDITOR_PANE_PAD_BOTTOM_CSS * self.scale
    }

    pub(crate) fn first_content_y(&self) -> f32 {
        self.title_rect.bottom() + EDITOR_TITLE_TO_FIRST_GAP_CSS * self.scale
    }

    pub(crate) fn card_rect(&self, y: f32, height_css: f32) -> Rect {
        Rect::from_min_size(
            pos2(self.content_x, y),
            vec2(self.card_w, height_css * self.scale),
        )
    }

    pub(crate) fn actionset_dual_button_rects(&self, y: f32) -> (Rect, Rect) {
        let s = self.scale;
        let gap = ACTIONSET_DUAL_BTN_GAP_CSS * s;
        let btn_w = ((self.card_w - gap) * 0.5).max(1.0);
        let h = CONTROL_H_CSS * s;
        let left = Rect::from_min_size(pos2(self.content_x, y), vec2(btn_w, h));
        let right = Rect::from_min_size(pos2(left.right() + gap, y), vec2(btn_w, h));
        (left, right)
    }
}

/// Exact `200 + 10 + 40 CSS` right-side binding + gear control geometry inside a `1007 × 64 CSS`
/// Field card, flush-aligned with standalone `250 × 40 CSS` dropdowns and `160 × 40 CSS` buttons.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct BindingRowControlLayout {
    pub(crate) card: Rect,
    pub(crate) primary_btn: Rect,
    pub(crate) gear_btn: Rect,
    pub(crate) standalone_dropdown: Rect,
    pub(crate) inline_action_btn: Rect,
    pub(crate) label_max_right: f32,
}

impl BindingRowControlLayout {
    pub(crate) fn compute(card: Rect, scale: f32) -> Self {
        let s = primitives::sanitize_scale(scale);
        let pad = (EDITOR_CARD_PAD_CSS * s).min(card.width().max(0.0) * 0.15);
        let control_h = (CONTROL_H_CSS * s).min((card.height() - 4.0 * s).max(0.0));
        let cy = card.center().y;
        let right_edge = card.right() - pad;

        let available = (card.width() - 2.0 * pad).max(0.0);
        // The reference 250 CSS group is exact whenever it fits with a
        // readable left lane. On a compact/high-scale pane it must not eat
        // the glyph, label and their gap. This same geometry also feeds the
        // production focus and touch rectangles.
        let label_reserve = (100.0 * s).min(available * 0.44);
        let control_budget = (available - label_reserve).max(0.0);
        let gap = (BINDING_GEAR_GAP_CSS * s).min(control_budget * 0.12);
        let gear_w = (GEAR_BTN_SIZE_CSS * s).min((control_budget - gap) * 0.4);
        let binding_w = (BINDING_BTN_W_CSS * s).min((control_budget - gear_w - gap).max(0.0));
        let dropdown_w = (STANDALONE_DROPDOWN_W_CSS * s).min(control_budget);
        let action_w = (INLINE_ACTION_BTN_W_CSS * s).min(control_budget);

        let gear_btn = Rect::from_min_size(
            pos2(right_edge - gear_w, cy - control_h * 0.5),
            vec2(gear_w, control_h),
        );
        let primary_btn = Rect::from_min_size(
            pos2(gear_btn.left() - gap - binding_w, cy - control_h * 0.5),
            vec2(binding_w, control_h),
        );
        let standalone_dropdown = Rect::from_min_size(
            pos2(right_edge - dropdown_w, cy - control_h * 0.5),
            vec2(dropdown_w, control_h),
        );
        let inline_action_btn = Rect::from_min_size(
            pos2(right_edge - action_w, cy - control_h * 0.5),
            vec2(action_w, control_h),
        );
        let label_max_right = (primary_btn.left() - pad).max(card.left() + pad);

        Self {
            card,
            primary_btn,
            gear_btn,
            standalone_dropdown,
            inline_action_btn,
            label_max_right,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ControlVisualState {
    Normal,
    Focused,
    Unbound,
    Disabled,
}

fn control_colors(state: ControlVisualState) -> (Color32, Color32) {
    match state {
        ControlVisualState::Normal => (CONTROL_IDLE_BG, SpPalette::FIELD_LABEL),
        ControlVisualState::Focused => (CONTROL_FOCUSED_BG, CONTROL_FOCUSED_INK),
        ControlVisualState::Unbound => (CONTROL_UNBOUND_BG, CONTROL_UNBOUND_INK),
        ControlVisualState::Disabled => (CONTROL_DISABLED_BG, CONTROL_DISABLED_INK),
    }
}

pub(crate) fn paint_control_plate(
    p: &Painter,
    rect: Rect,
    state: ControlVisualState,
    scale: f32,
) -> Color32 {
    let s = primitives::sanitize_scale(scale);
    let cr = primitives::corner_radius(EDITOR_CARD_RADIUS_CSS * s);
    let (fill, ink) = control_colors(state);
    if state == ControlVisualState::Focused {
        let shadow = rect.translate(vec2(0.0, 4.0 * s));
        p.rect_filled(shadow, cr, CONTROL_FOCUS_SHADOW);
    }
    p.rect_filled(rect, cr, fill);
    ink
}

fn chevron_scale(rect: Rect, scale: f32) -> f32 {
    primitives::sanitize_scale(scale).min(rect.width().max(0.0) / 72.0)
        .min(rect.height().max(0.0) / 24.0)
}

fn paint_down_chevron(p: &Painter, rect: Rect, ink: Color32, scale: f32) {
    let s = chevron_scale(rect, scale);
    if s <= 0.0 { return; }
    let w = 13.4 * s;
    let h = 7.0 * s;
    let cx = rect.right() - 18.3 * s - w * 0.5;
    let cy = rect.center().y;
    let pts = vec![
        pos2(cx - w * 0.5, cy - h * 0.5),
        pos2(cx + w * 0.5, cy - h * 0.5),
        pos2(cx, cy + h * 0.5),
    ];
    p.add(Shape::convex_polygon(pts, ink, Stroke::NONE));
}

pub(crate) fn paint_rail_tab_icon(
    p: &Painter,
    rect: Rect,
    tab: ConfiguratorNavTab,
    ink: Color32,
    family: paint::GlyphFamily,
    scale: f32,
) {
    let s = primitives::sanitize_scale(scale);
    let c = rect.center();
    let side = rect.width().min(rect.height());
    match tab {
        ConfiguratorNavTab::Buttons => {
            paint_controller_glyph(p, rect, glyphs::SteamGlyph::FaceConfirm, family, false, s);
        }
        ConfiguratorNavTab::Dpad => {
            paint_controller_glyph(p, rect, glyphs::SteamGlyph::DpadHoriz, family, false, s);
        }
        ConfiguratorNavTab::Triggers => {
            paint_controller_glyph(p, rect, glyphs::SteamGlyph::Lt, family, false, s);
        }
        ConfiguratorNavTab::Joysticks => {
            paint_controller_glyph(p, rect, glyphs::SteamGlyph::LStick, family, false, s);
        }
        ConfiguratorNavTab::Trackpads => {
            let box_s = side * 0.62;
            let r = Rect::from_center_size(c, vec2(box_s, box_s));
            p.rect_filled(r, primitives::corner_radius(2.2 * s), SpPalette::HIGH_EMPHASIS);
            paint::line(p, c, Align2::CENTER_CENTER, "L", w::font_bold((side * 0.42).max(6.0)), SpPalette::FOCUS_INK, box_s);
            let chev_x = box_s * 0.5 + side * 0.14;
            let ch = side * 0.18;
            let cw = side * 0.11;
            let sw = (1.3 * s).max(1.0);
            p.add(Shape::line(vec![pos2(c.x - chev_x + cw, c.y - ch), pos2(c.x - chev_x, c.y), pos2(c.x - chev_x + cw, c.y + ch)], Stroke::new(sw, SpPalette::HIGH_EMPHASIS)));
            p.add(Shape::line(vec![pos2(c.x + chev_x - cw, c.y - ch), pos2(c.x + chev_x, c.y), pos2(c.x + chev_x - cw, c.y + ch)], Stroke::new(sw, SpPalette::HIGH_EMPHASIS)));
        }
        ConfiguratorNavTab::Gyro => {
            let r = side * 0.34;
            let sw = (1.25 * s).max(1.0);
            p.circle_stroke(c, r, Stroke::new(sw, ink));
            p.circle_filled(c, r * 0.22, ink);
            for &(dx, dy) in &[(1.0, 0.0), (-1.0, 0.0), (0.0, 1.0), (0.0, -1.0)] {
                p.line_segment(
                    [c + vec2(dx * r * 0.85, dy * r * 0.85), c + vec2(dx * r * 1.42, dy * r * 1.42)],
                    Stroke::new(sw, ink),
                );
            }
        }
        ConfiguratorNavTab::VirtualMenus => {
            let cell = side * 0.40;
            let gap = side * 0.12;
            for (idx, (dx, dy)) in [(-0.5, -0.5), (0.5, -0.5), (-0.5, 0.5), (0.5, 0.5)].into_iter().enumerate() {
                let pt = c + vec2(dx * (cell + gap), dy * (cell + gap));
                let fill = if idx == 0 { SpPalette::HIGH_EMPHASIS } else { ink };
                p.rect_filled(Rect::from_center_size(pt, vec2(cell, cell)), CornerRadius::ZERO, fill);
            }
        }
        ConfiguratorNavTab::ActionSets => {
            let back = Rect::from_center_size(c + vec2(-side * 0.14, -side * 0.14), vec2(side * 0.56, side * 0.56));
            let front = Rect::from_center_size(c + vec2(side * 0.10, side * 0.10), vec2(side * 0.58, side * 0.58));
            let sw = (1.6 * s).max(1.2);
            p.add(Shape::line(vec![back.left_bottom(), back.left_top(), back.right_top()], Stroke::new(sw, ink)));
            p.rect_filled(front, CornerRadius::ZERO, ink);
            let arm = front.width() * 0.28;
            let cut = Stroke::new((1.6 * s).max(1.2), SpPalette::PROPERTIES_NAV_BG);
            p.line_segment([front.center() - vec2(arm, 0.0), front.center() + vec2(arm, 0.0)], cut);
            p.line_segment([front.center() - vec2(0.0, arm), front.center() + vec2(0.0, arm)], cut);
        }
    }
}

/// Paint the shared two-column Configurator shell (`#2B2D33` left rail + `#1A1C21` pane +
/// `40 CSS rgba(0,0,0,0.5)` context header + 6 top tabs + bottom divider + 2 bottom-pinned tabs).
pub(crate) fn paint_editor_shell(
    p: &Painter,
    layout: &EditorShellLayout,
    header_title: &str,
    active_tab: ConfiguratorNavTab,
    rail_focused: bool,
    tab_labels: [&str; 8],
    family: paint::GlyphFamily,
) {
    paint_editor_shell_focused(p, layout, header_title, active_tab, rail_focused.then_some(active_tab), tab_labels, family);
}

/// The active pane follows activation, not D-pad navigation through the rail.
pub(crate) fn paint_editor_shell_focused(
    p: &Painter, layout: &EditorShellLayout, header_title: &str,
    active_tab: ConfiguratorNavTab, focused_tab: Option<ConfiguratorNavTab>,
    tab_labels: [&str; 8], family: paint::GlyphFamily,
) {
    let s = layout.scale;
    let clip = p.clip_rect().intersect(layout.view);
    let p = p.with_clip_rect(clip);

    p.rect_filled(layout.rail, CornerRadius::ZERO, SpPalette::PROPERTIES_NAV_BG);
    p.rect_filled(layout.pane, CornerRadius::ZERO, SpPalette::PROPERTIES_CONTENT_BG);

    // Translucent 40 CSS header overlay with smooth `#151619 -> #0D0E10` horizontal transition
    paint_editor_header_bar(&p, layout.view, layout.header, header_title, s);

    // Bottom-pinned separator hairline (`x = 31..238.7 CSS`, `y = 610.6 CSS`, `#414248`)
    let div_inset = EDITOR_RAIL_PAD_X_CSS * s;
    let div_h = (1.0 * s).max(1.0);
    p.rect_filled(
        Rect::from_min_max(
            pos2(layout.rail.left() + div_inset, layout.rail_divider_y - div_h * 0.5),
            pos2(layout.rail.right() - div_inset, layout.rail_divider_y + div_h * 0.5),
        ),
        CornerRadius::ZERO,
        Color32::from_rgb(0x41, 0x42, 0x48),
    );

    let bar_w = (EDITOR_RAIL_ACTIVE_BAR_W_CSS * s).max(1.0);
    for (idx, tab) in ConfiguratorNavTab::TOP_GROUP
        .into_iter()
        .chain(ConfiguratorNavTab::BOTTOM_PINNED)
        .enumerate()
    {
        let row = layout.rail_tab_rect(tab);
        if !row.is_positive(){continue;}
        let row_p=p.with_clip_rect(row.intersect(p.clip_rect()));
        let p=&row_p;
        let (active, rail_focused) = rail_states(active_tab, focused_tab, tab);
        if active || rail_focused {
            let grad_start = if rail_focused {
                SpPalette::ACTIVE_TAB_BLUE_40
            } else {
                SpPalette::ACTIVE_TAB_BLUE_22
            };
            let grad_area = Rect::from_min_max(row.min + vec2(if rail_focused { bar_w } else { 0.0 }, 0.0), row.max);
            w::gradient(&p, grad_area, grad_start, Color32::TRANSPARENT, true);
            if rail_focused {
                p.rect_filled(
                    Rect::from_min_size(row.min, vec2(bar_w, row.height())),
                    CornerRadius::ZERO,
                    SpPalette::BLUE_8,
                );
            }
        }
        let icon_side = (if active {
            EDITOR_RAIL_ICON_ACTIVE_CSS * s
        } else {
            EDITOR_RAIL_ICON_IDLE_CSS * s
        }).min(row.height()*0.7).min(row.width()*0.22);
        let icon_x=row.left()+(if active{30.0*s}else{32.5*s}).min(row.width()*0.15);
        let icon_rect = Rect::from_min_size(
            pos2(icon_x, row.center().y - icon_side * 0.5),
            vec2(icon_side, icon_side),
        );
        let ink = if active {
            SpPalette::HIGH_EMPHASIS
        } else {
            SpPalette::GREYNEUTRAL_12
        };
        paint_rail_tab_icon(&p, icon_rect, tab, ink, family, s);
        let label_x = icon_rect.right()
            + (if active { EDITOR_RAIL_ICON_GAP_CSS + 1.5 } else { EDITOR_RAIL_ICON_GAP_CSS }) * s;
        let label_w = (row.right() - label_x - 12.0 * s).max(1.0);
        let tab_font=w::font((if active{17.4*s}else{16.0*s}).min(row.height()*0.55));
        paint::line(
            &p,
            pos2(label_x, row.center().y - 1.4 * s),
            Align2::LEFT_CENTER,
            tab_labels[idx],
            tab_font,
            ink,
            label_w,
        );
    }
}

fn rail_states(active: ConfiguratorNavTab, focused: Option<ConfiguratorNavTab>, tab: ConfiguratorNavTab) -> (bool, bool) {
    (active == tab, focused == Some(tab))
}

pub(crate) fn paint_editor_page_title(
    p: &Painter,
    layout: &EditorShellLayout,
    title: &str,
    show_help_button: bool,
    help_focused: bool,
) {
    let s = layout.scale;
    let max_x = if show_help_button {
        layout.help_btn_rect.left() - 12.0 * s
    } else {
        layout.title_rect.right()
    };
    let bounds = Rect::from_min_max(layout.title_rect.min, pos2(max_x, layout.title_rect.bottom()));
    if bounds.is_positive() && !title.is_empty() {
        // A wrapped title can use the existing gap before the first row,
        // with a small clear margin. No control moves to make room.
        let compact_bounds = Rect::from_min_max(
            bounds.min, pos2(bounds.right(), layout.first_content_y() - 2.0 * s),
        );
        let ink = SpPalette::HIGH_EMPHASIS;
        // An unregistered named family produces synthetic boxes in epaint.
        // Measure and paint with the same available face at every size.
        let bold = w::font_bold(22.0 * s);
        let (has_bold, has_proportional) = p.ctx().fonts(|fonts| {
            let families = &fonts.definitions().families;
            let installed = |family: &egui::FontFamily| families.get(family).is_some_and(|faces| !faces.is_empty());
            (installed(&bold.family), installed(&egui::FontFamily::Proportional))
        });
        let title_font = |css: f32| if has_bold { w::font_bold(css * s) } else { w::font(css * s) };
        let regular = paint::layout_line(p, title, title_font(22.0), ink, bounds.width());
        let mut compact = None;
        if regular.elided {
            // Reuse the existing title lane and preserve the help hit target
            // and first row's position. Prefer a full two-line title to a
            // single-line ellipsis when a longer translation fits.
            // Without either face, epaint advances a pixel-rounded box even
            // for spaces and punctuation. Only this case gets two more tries
            // after the normal type scale fails. Keep the same hit/clip bounds.
            let sizes: &[f32] = if has_bold || has_proportional {
                &[18.0, 16.0, 14.0, 12.0]
            } else {
                &[18.0, 16.0, 14.0, 12.0, 11.0, 10.0]
            };
            for &font_css in sizes {
                let mut job = LayoutJob::simple(title.to_owned(), title_font(font_css), ink, bounds.width());
                job.wrap.break_anywhere = true;
                job.wrap.max_rows = 2;
                job.wrap.overflow_character = Some('…');
                let galley = p.layout_job(job);
                if galley.size().y <= compact_bounds.height() && galley.size().x <= bounds.width() + 0.5 {
                    if !galley.elided {
                        compact = Some(galley);
                        break;
                    }
                    if compact.is_none() { compact = Some(galley); }
                }
            }
        }
        let (text_bounds, anchor, galley) = match compact {
            Some(galley) => (compact_bounds, compact_bounds.left_center(), galley),
            None => (bounds, bounds.left_center() - vec2(0.0, 2.0 * s), regular),
        };
        let title_p = p.with_clip_rect(p.clip_rect().intersect(text_bounds));
        paint::line_galley(&title_p, anchor, Align2::LEFT_CENTER, title, galley, ink);
    }
    if show_help_button {
        let state = if help_focused {
            ControlVisualState::Focused
        } else {
            ControlVisualState::Normal
        };
        let ink = paint_control_plate(p, layout.help_btn_rect, state, s);
        let hole_bg = if help_focused {
            CONTROL_FOCUSED_BG
        } else {
            Color32::from_rgb(0x3C, 0x3E, 0x42)
        };
        paint_help_question_icon(p, layout.help_btn_rect, ink, hole_bg, s);
    }
}

pub(crate) fn paint_editor_section_heading(
    p: &Painter,
    layout: &EditorShellLayout,
    y: f32,
    heading: &str,
) -> f32 {
    let s = layout.scale;
    let font=w::font_medium(16.0*s);
    let mut job=LayoutJob::simple(heading.to_owned(),font.clone(),SpPalette::FIELD_LABEL,layout.card_w.max(1.0));
    job.wrap.break_anywhere=true;
    let galley=p.layout_job(job);
    let h=(EDITOR_SECTION_HEADING_H_CSS*s).max(galley.size().y+8.0*s);
    let bounds=Rect::from_min_size(pos2(layout.content_x,y),vec2(layout.card_w,h));
    let bounded=p.with_clip_rect(p.clip_rect().intersect(bounds));
    if galley.rows.len()>1 {
        paint::line_galley(&bounded,bounds.left_center(),Align2::LEFT_CENTER,heading,galley,SpPalette::FIELD_LABEL);
    }else{
        paint::line(&bounded,bounds.left_center(),Align2::LEFT_CENTER,heading,font,
            SpPalette::FIELD_LABEL,layout.card_w);
    }
    y+h
}

/// Paint one standard `1007 × 64 CSS` Configurator binding row with the exact
/// `200 + 10 + 40 CSS` right-hand binding button/dropdown + gear button group.
#[allow(clippy::too_many_arguments)]
pub(crate) fn paint_binding_row_card(
    p: &Painter,
    card: Rect,
    scale: f32,
    row_focused: bool,
    glyph: Option<glyphs::SteamGlyph>,
    family: paint::GlyphFamily,
    row_label: &str,
    primary_label: &str,
    is_dropdown: bool,
    primary_state: ControlVisualState,
    gear_state: ControlVisualState,
) -> BindingRowControlLayout {
    paint_binding_row_card_icon(
        p,
        card,
        scale,
        row_focused,
        glyph.map(ConfiguratorIcon::Glyph),
        family,
        row_label,
        primary_label,
        is_dropdown,
        primary_state,
        gear_state,
    )
}

// Fit a wrapped two-line caption or value inside its own lane, stepping down
// before falling back to single-line truncation on CJK or high-scale layouts.
fn fit_two_line_galley(
    p: &Painter,
    bounds: Rect,
    scale: f32,
    label: &str,
    ink: Color32,
) -> Option<std::sync::Arc<egui::Galley>> {
    let mut fallback = None;
    for css in [14.0_f32, 12.0, 11.0] {
        let mut job = LayoutJob::simple(label.to_owned(), w::font(css * scale), ink, bounds.width());
        job.wrap.max_rows = 2;
        job.wrap.break_anywhere = true;
        job.wrap.overflow_character = Some('…');
        let galley = p.layout_job(job);
        if galley.size().y <= bounds.height() {
            if !galley.elided {
                return Some(galley);
            }
            if fallback.is_none() {
                fallback = Some(galley);
            }
        }
    }
    fallback
}

// Keep the standard one-line layout exactly when it fits. Longer labels may
// use two lines within the existing control, never the adjoining chevron,
// gear, or adjacent row. The read-only preview retains the full binding text.
fn paint_binding_value(
    p: &Painter,
    control: Rect,
    scale: f32,
    label: &str,
    ink: Color32,
    dropdown: bool,
) {
    let s = primitives::sanitize_scale(scale);
    let (left_pad, right_pad, align) = if dropdown {
        ((16.0 * s).min(control.width() * 0.25),
            36.0 * chevron_scale(control, s), Align2::LEFT_CENTER)
    } else {
        let pad = (12.0 * s).min(control.width() * 0.2);
        (pad, pad, Align2::CENTER_CENTER)
    };
    let bounds = Rect::from_min_max(
        pos2(control.left() + left_pad, control.top()),
        pos2(control.right() - right_pad, control.bottom()),
    );
    if !bounds.is_positive() {
        return;
    }
    let p = p.with_clip_rect(p.clip_rect().intersect(bounds));
    let x = if dropdown { bounds.left() } else { bounds.center().x };
    let font = w::font(16.0 * s);
    let anchor = pos2(x, control.center().y - 1.4 * s);
    // A measured maximum line width does not make a multiline binding single-line.
    if !label.contains('\n') && paint::text_width(&p, label, font.clone()) <= bounds.width() {
        paint::line(&p, anchor, align, label, font, ink, bounds.width());
        return;
    }
    if let Some(galley) = fit_two_line_galley(&p, bounds, s, label, ink) {
        paint::line_galley(&p, pos2(x, bounds.center().y), align, label, galley, ink);
    } else {
        paint::line(&p, anchor, align, label, font, ink, bounds.width());
    }
}

// Field captions can wrap inside their own lane just like long bindings.
// Preserve the short official text baseline, but never draw over a control.
fn paint_editor_caption(p: &Painter, bounds: Rect, scale: f32, label: &str, ink: Color32) {
    if !bounds.is_positive() || label.is_empty() { return; }
    let s = primitives::sanitize_scale(scale);
    let p = p.with_clip_rect(p.clip_rect().intersect(bounds));
    let font = w::font(16.0 * s);
    let anchor = bounds.left_center() - vec2(0.0, 1.4 * s);
    if paint::text_width(&p, label, font.clone()) <= bounds.width() {
        paint::line(&p, anchor, Align2::LEFT_CENTER, label, font, ink, bounds.width());
        return;
    }
    if let Some(galley) = fit_two_line_galley(&p, bounds, s, label, ink) {
        paint::line_galley(&p, bounds.left_center(), Align2::LEFT_CENTER, label, galley, ink);
    } else {
        paint::line(&p, anchor, Align2::LEFT_CENTER, label, font, ink, bounds.width());
    }
}

fn paint_editor_gear(p: &Painter, rect: Rect, scale: f32, ink: Color32, hole: Color32) {
    let side = (21.0 * scale).min(rect.width() * 0.7).min(rect.height() * 0.7);
    if side > 0.0 {
        paint_solid_gear_icon(p, rect.center(), side, ink, hole);
    }
}

/// Paint one standard `1007 × 64 CSS` Configurator binding row accepting a rich
/// `ConfiguratorIcon` (directional D-pad, trigger full/soft pull, stick touch, trackpad click/touch/dir).
#[allow(clippy::too_many_arguments)]
pub(crate) fn paint_binding_row_card_icon(
    p: &Painter,
    card: Rect,
    scale: f32,
    row_focused: bool,
    icon: Option<ConfiguratorIcon>,
    family: paint::GlyphFamily,
    row_label: &str,
    primary_label: &str,
    is_dropdown: bool,
    primary_state: ControlVisualState,
    gear_state: ControlVisualState,
) -> BindingRowControlLayout {
    let s = primitives::sanitize_scale(scale);
    let controls = BindingRowControlLayout::compute(card, s);
    let card_bg = if row_focused { CARD_FOCUSED_BG } else { CARD_IDLE_BG };
    p.rect_filled(controls.card, primitives::corner_radius(EDITOR_CARD_RADIUS_CSS * s), card_bg);

    let pad = (EDITOR_CARD_PAD_CSS * s).min(card.width().max(0.0) * 0.15);
    let mut left_x = card.left() + pad;
    if let Some(ic) = icon {
        let lane = (controls.label_max_right - left_x).max(0.0);
        // The paddle glyph is a cue, not a substitute for the field identity.
        // At high zoom the cue yields rather than clipping the entire label.
        let caption_reserve = if row_label.is_empty() { 0.0 } else { 32.0 * s };
        let min_glyph = 12.0 * s;
        let gap = if row_label.is_empty() {
            0.0
        } else {
            // Use spare space for the full gap. In a compact row, keep
            // both the readable caption reserve and a viable stick cue.
            (lane - caption_reserve - min_glyph)
                .clamp(2.0 * s, ROW_GLYPH_LABEL_GAP_CSS * s)
        };
        let g_side = (ROW_GLYPH_SIZE_CSS * s)
            .min((lane - caption_reserve - gap).max(0.0))
            .min(card.height().max(0.0));
        if g_side >= min_glyph {
            let g_rect = Rect::from_min_size(
                pos2(left_x, card.center().y - g_side * 0.5),
                vec2(g_side, g_side),
            );
            let glyph_painter = p.with_clip_rect(p.clip_rect().intersect(
                Rect::from_min_max(card.min, pos2(controls.label_max_right, card.bottom()))));
            paint_configurator_icon(&glyph_painter, g_rect, ic, family, false, s);
            left_x = g_rect.right() + gap;
        }
    }
    if !row_label.is_empty() {
        let bounds = Rect::from_min_max(pos2(left_x, card.top()+4.0*s),
            pos2(controls.label_max_right, card.bottom()-4.0*s));
        let label_ink = if row_focused {
            SpPalette::HIGH_EMPHASIS
        } else {
            SpPalette::FIELD_LABEL
        };
        paint_editor_caption(p, bounds, s, row_label, label_ink);
    }

    // Primary 200 × 40 CSS binding button or behavior dropdown
    let primary_ink = paint_control_plate(p, controls.primary_btn, primary_state, s);
    paint_binding_value(p, controls.primary_btn, s, primary_label, primary_ink, is_dropdown);
    if is_dropdown {
        paint_down_chevron(p, controls.primary_btn, primary_ink, s);
    }

    // 40 × 40 CSS square gear button (10 CSS right of primary_btn) with solid 8-tooth cog
    let gear_ink = paint_control_plate(p, controls.gear_btn, gear_state, s);
    let gear_hole_bg = match gear_state {
        ControlVisualState::Focused => CONTROL_FOCUSED_BG,
        ControlVisualState::Disabled => Color32::from_rgb(0x1D, 0x1F, 0x26),
        ControlVisualState::Unbound => Color32::from_rgb(0x33, 0x36, 0x3E),
        ControlVisualState::Normal => Color32::from_rgb(0x44, 0x46, 0x4D),
    };
    paint_editor_gear(p, controls.gear_btn, s, gear_ink, gear_hole_bg);

    controls
}

/// Paint a `1007 × 64 CSS` row with a standalone `250 × 40 CSS` dropdown
/// (e.g. Triggers Analog Output / Gyro Behavior), right-flush with `200 + 10 + 40`.
pub(crate) fn paint_standalone_dropdown_row(
    p: &Painter,
    card: Rect,
    scale: f32,
    row_focused: bool,
    row_label: &str,
    dropdown_label: &str,
    dropdown_state: ControlVisualState,
) -> BindingRowControlLayout {
    let s = primitives::sanitize_scale(scale);
    let controls = BindingRowControlLayout::compute(card, s);
    let card_bg = if row_focused { CARD_FOCUSED_BG } else { CARD_IDLE_BG };
    p.rect_filled(controls.card, primitives::corner_radius(EDITOR_CARD_RADIUS_CSS * s), card_bg);

    let pad = EDITOR_CARD_PAD_CSS * s;
    let label_ink = if row_focused {
        SpPalette::HIGH_EMPHASIS
    } else {
        SpPalette::FIELD_LABEL
    };
    let bounds = Rect::from_min_max(pos2(card.left()+pad, card.top()+4.0*s),
        pos2(controls.standalone_dropdown.left()-pad, card.bottom()-4.0*s));
    paint_editor_caption(p, bounds, s, row_label, label_ink);

    let ink = paint_control_plate(p, controls.standalone_dropdown, dropdown_state, s);
    paint_binding_value(p, controls.standalone_dropdown, s, dropdown_label, ink, true);
    paint_down_chevron(p, controls.standalone_dropdown, ink, s);
    controls
}

/// Paint a `1007 × 64 CSS` row with an inline `160 × 40 CSS` action button
/// (e.g. Gyro Calibrate / Virtual Menus Add Virtual Menu).
pub(crate) fn paint_inline_action_row(
    p: &Painter,
    card: Rect,
    scale: f32,
    row_focused: bool,
    row_label: &str,
    button_label: &str,
    button_state: ControlVisualState,
) -> BindingRowControlLayout {
    let s = primitives::sanitize_scale(scale);
    let controls = BindingRowControlLayout::compute(card, s);
    let card_bg = if row_focused { CARD_FOCUSED_BG } else { CARD_IDLE_BG };
    p.rect_filled(controls.card, primitives::corner_radius(EDITOR_CARD_RADIUS_CSS * s), card_bg);

    let pad = EDITOR_CARD_PAD_CSS * s;
    if !row_label.is_empty() {
        let label_ink = if row_focused {
            SpPalette::HIGH_EMPHASIS
        } else {
            SpPalette::FIELD_LABEL
        };
        let bounds = Rect::from_min_max(pos2(card.left()+pad, card.top()+4.0*s),
            pos2(controls.inline_action_btn.left()-pad, card.bottom()-4.0*s));
        paint_editor_caption(p, bounds, s, row_label, label_ink);
    }

    let ink = paint_control_plate(p, controls.inline_action_btn, button_state, s);
    paint_binding_value(p, controls.inline_action_btn, s, button_label, ink, false);
    controls
}

// The official wide row keeps its 12+20+10 CSS icon lane. On an
// unusually narrow pane the label takes precedence over the decorative
// icon; measurement and paint use the same remaining lane and gear.
fn actionset_label_layout(card: Rect, s: f32, gear: Rect) -> (Option<Rect>, Rect) {
    let pad = (EDITOR_CARD_PAD_CSS * s).min(card.width().max(0.0) * 0.15);
    let left = card.left() + pad;
    let available = (gear.left() - left).max(0.0);
    let right = gear.left() - (10.0 * s).min(available * 0.18);
    let show_icon = right - left >= 60.0 * s;
    let icon = show_icon.then(|| Rect::from_min_size(
        pos2(left, card.center().y - 10.0 * s), vec2(20.0 * s, 20.0 * s)));
    let text_left = icon.map_or(left, |r| r.right() + 10.0 * s);
    let text = Rect::from_min_max(pos2(text_left, card.top() + 4.0 * s),
        pos2(right.max(text_left), card.bottom() - 4.0 * s));
    (icon, text)
}

fn actionset_label_galley(p: &Painter, label: &str, s: f32, ink: Color32, width: f32)
    -> std::sync::Arc<egui::Galley> {
    let mut job = LayoutJob::simple(label.to_owned(), w::font(16.0 * s), ink, width.max(1.0));
    job.wrap.break_anywhere = true;
    job.wrap.max_rows = usize::MAX;
    job.wrap.overflow_character = None;
    p.layout_job(job)
}

// Measure actual translated label alternatives for one real source. A
// runtime observation or saved-set change must not move its gear/contact.
pub(crate) fn actionset_card_height_variants(p: &Painter, card: Rect, scale: f32, labels: &[&str]) -> f32 {
    let s = primitives::sanitize_scale(scale);
    let controls = BindingRowControlLayout::compute(card, s);
    let (_, text) = actionset_label_layout(card, s, controls.gear_btn);
    if text.width() <= 0.0 { return card.height(); }
    labels.iter().map(|label| actionset_label_galley(p, label, s, SpPalette::FIELD_LABEL, text.width()).size().y + 8.0 * s + 1.0)
        .fold(card.height(), f32::max)
}

pub(crate) fn actionset_card_height(p: &Painter, card: Rect, scale: f32, label: &str) -> f32 {
    actionset_card_height_variants(p, card, scale, &[label])
}

/// Paint an Action Set card row (`1007 × 64 CSS`, left ActionSets icon + label + right-aligned
/// `40 × 40 CSS` gear button at `x = 1263.5`, matching `tb1d3.controller.cfg.actionsets.png`).
pub(crate) fn paint_actionset_row_card(
    p: &Painter,
    card: Rect,
    scale: f32,
    row_focused: bool,
    set_label: &str,
    gear_state: ControlVisualState,
) -> BindingRowControlLayout {
    let s = primitives::sanitize_scale(scale);
    let controls = BindingRowControlLayout::compute(card, s);
    let card_bg = if row_focused { CARD_FOCUSED_BG } else { CARD_IDLE_BG };
    p.rect_filled(controls.card, primitives::corner_radius(EDITOR_CARD_RADIUS_CSS * s), card_bg);

    let (icon_rect, label_bounds) = actionset_label_layout(card, s, controls.gear_btn);
    let label_ink = if row_focused {
        SpPalette::HIGH_EMPHASIS
    } else {
        SpPalette::FIELD_LABEL
    };
    if let Some(icon_rect) = icon_rect {
        paint_rail_tab_icon(p, icon_rect, ConfiguratorNavTab::ActionSets,
            label_ink, paint::GlyphFamily::SteamDeck, s);
    }
    if label_bounds.is_positive(){
        let bounded=p.with_clip_rect(p.clip_rect().intersect(label_bounds));
        let font=w::font(16.0*s);
        let galley=actionset_label_galley(&bounded,set_label,s,label_ink,label_bounds.width());
        if galley.rows.len()>1 && galley.size().y<=label_bounds.height(){
            paint::line_galley(&bounded,label_bounds.left_center(),Align2::LEFT_CENTER,set_label,galley,label_ink);
        }else{
            paint::line(&bounded,label_bounds.left_center()-vec2(0.0,1.4*s),Align2::LEFT_CENTER,
                set_label,font,label_ink,label_bounds.width());
        }
    }
    let gear_ink = paint_control_plate(p, controls.gear_btn, gear_state, s);
    let gear_hole_bg = match gear_state {
        ControlVisualState::Focused => CONTROL_FOCUSED_BG,
        ControlVisualState::Disabled => Color32::from_rgb(0x1D, 0x1F, 0x26),
        ControlVisualState::Unbound => Color32::from_rgb(0x33, 0x36, 0x3E),
        ControlVisualState::Normal => Color32::from_rgb(0x44, 0x46, 0x4D),
    };
    paint_editor_gear(p, controls.gear_btn, s, gear_ink, gear_hole_bg);
    controls
}

/// Paint ActionSets dual-column buttons (`493.5 × 40 CSS` each, `20 CSS` gap).
pub(crate) fn paint_actionset_dual_buttons(
    p: &Painter,
    layout: &EditorShellLayout,
    y: f32,
    left_label: &str,
    left_state: ControlVisualState,
    right_label: &str,
    right_state: ControlVisualState,
) -> (Rect, Rect) {
    let s = layout.scale;
    let (left, right) = layout.actionset_dual_button_rects(y);
    for (rect, label, state) in [(left, left_label, left_state), (right, right_label, right_state)] {
        let ink = paint_control_plate(p, rect, state, s);
        paint_binding_value(p, rect, s, label, ink, false);
    }
    (left, right)
}

// ---------------------------------------------------------------------------
// 3. ChooseConfiguration / ChooseCommunity Pill Bar (`r = 64, h = 34 CSS`)
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug)]
pub(crate) struct ChooseConfigCard<'a> {
    pub(crate) title: &'a str,
    pub(crate) subtitle: &'a str,
    pub(crate) author: Option<&'a str>,
    pub(crate) selected: bool,
    pub(crate) focused: bool,
}

#[derive(Clone, Debug)]
pub(crate) struct ChooseConfigLayout {
    pub(crate) view: Rect,
    pub(crate) scale: f32,
    pub(crate) header: Rect,
    pub(crate) lb_rect: Rect,
    pub(crate) rb_rect: Rect,
    pub(crate) pill_rects: Vec<Rect>,
    pub(crate) content_x: f32,
    pub(crate) content_w: f32,
    pub(crate) heading_y: f32,
    pub(crate) body_y: f32,
}

impl ChooseConfigLayout {
    pub(crate) fn compute(view: Rect, scale: f32, pill_widths_css: &[f32]) -> Self {
        let s = primitives::sanitize_scale(scale);
        let pill_h = CHOOSE_PILL_H_CSS * s;
        let pill_y = view.top() + CHOOSE_PILL_Y_CSS * s;
        // Keep the same measured rectangles for paint and the caller's focus
        // probe. Reserve both shoulder hints before fitting translated tabs.
        let view_w = view.width().max(0.0);
        let bumper_side = (CHOOSE_BUMPER_SIZE_CSS * s).min(view_w * 0.12);
        let bumper_gap = (12.0 * s).min(view_w * 0.04);
        let edge = (8.0 * s).min(view_w * 0.02);
        let strip_w = (view_w - 2.0 * (bumper_side + bumper_gap + edge)).max(0.0);
        let n = pill_widths_css.len().max(1) as f32;
        let gap = (CHOOSE_PILL_GAP_CSS * s).min(strip_w / (2.0 * n));
        let available = (strip_w - gap * pill_widths_css.len().saturating_sub(1) as f32).max(0.0);
        let desired: Vec<f32> = pill_widths_css.iter().map(|w| (w * s).max(pill_h)).collect();
        let desired_total: f32 = desired.iter().sum();
        let floor = pill_h.min(available / n);
        let excess: f32 = desired.iter().map(|w| (w - floor).max(0.0)).sum();
        let widths: Vec<f32> = if desired_total <= available {
            desired
        } else {
            let fraction = if excess > 0.0 { ((available - floor * n).max(0.0) / excess).min(1.0) } else { 0.0 };
            desired.iter().map(|w| floor + (w - floor).max(0.0) * fraction).collect()
        };
        let total_pills_w: f32 = widths.iter().sum::<f32>()
            + gap * widths.len().saturating_sub(1) as f32;
        let mut cursor_x = view.center().x - total_pills_w * 0.5;
        let mut pill_rects = Vec::with_capacity(widths.len());
        for w in widths {
            pill_rects.push(Rect::from_min_size(pos2(cursor_x, pill_y), vec2(w, pill_h)));
            cursor_x += w + gap;
        }
        let bumper_y = view.top() + CHOOSE_BUMPER_Y_CSS * s;
        let span_half = (view.width() * 0.5).min(512.0 * s);
        let lb_x = (view.left() + CHOOSE_LB_X_CSS * s)
            .max(view.center().x - span_half)
            .min(pill_rects.first().map_or(view.center().x, |r| r.left() - bumper_side - bumper_gap))
            .max(view.left() + edge);
        let rb_x = (view.left() + CHOOSE_RB_X_CSS * s)
            .min(view.center().x + span_half - bumper_side)
            .max(pill_rects.last().map_or(view.center().x, |r| r.right() + bumper_gap))
            .min(view.right() - edge - bumper_side);
        let content_w = (view.width() - 64.0 * s).clamp(1.0, CHOOSE_CONTENT_MAX_W_CSS * s);
        let content_x = view.center().x - content_w * 0.5;

        Self {
            view,
            scale: s,
            header: Rect::from_min_size(view.min, vec2(view.width(), HEADER_HEIGHT_CSS * s)),
            lb_rect: Rect::from_min_size(pos2(lb_x, bumper_y), vec2(bumper_side, bumper_side)),
            rb_rect: Rect::from_min_size(pos2(rb_x, bumper_y), vec2(bumper_side, bumper_side)),
            pill_rects,
            content_x,
            content_w,
            heading_y: view.top() + CHOOSE_HEADING_Y_CSS * s,
            body_y: view.top() + CHOOSE_BODY_Y_CSS * s,
        }
    }
}

/// Paint the smooth radial-diagonal `#060A0E -> #0E141B` dark gradient used on
/// ChooseConfiguration (`tb1d3.controller.cfg.chooseconfiguration*.png`).
fn paint_choose_config_backdrop(p: &Painter, view: Rect) {
    let cols = [0.0_f32, 0.25, 0.5, 0.75, 1.0];
    let rows = [0.0_f32, 0.25, 0.5, 0.75, 1.0];
    // Sampled empirical RGB matrix matching SteamOS ChooseConfiguration dark gradient
    let grid: [[(u8, u8, u8); 5]; 5] = [
        [(6, 11, 15), (8, 13, 18), (9, 14, 19), (10, 15, 21), (11, 16, 22)],
        [(8, 13, 17), (8, 13, 18), (9, 14, 19), (10, 15, 21), (11, 17, 23)],
        [(10, 15, 21), (10, 15, 21), (11, 16, 22), (12, 17, 23), (12, 18, 24)],
        [(12, 18, 24), (12, 18, 24), (13, 18, 25), (13, 19, 26), (14, 20, 27)],
        [(13, 19, 26), (14, 19, 26), (14, 20, 27), (14, 20, 27), (14, 20, 27)],
    ];
    let mut mesh = Mesh::default();
    for (r, &ry) in rows.iter().enumerate() {
        let y = view.top() + view.height() * ry;
        for (c, &cx) in cols.iter().enumerate() {
            let x = view.left() + view.width() * cx;
            let (cr, cg, cb) = grid[r][c];
            mesh.vertices.push(Vertex {
                pos: pos2(x, y),
                uv: WHITE_UV,
                color: Color32::from_rgb(cr, cg, cb),
            });
        }
    }
    let nc = cols.len() as u32;
    for r in 0..(rows.len() - 1) as u32 {
        for c in 0..(nc - 1) {
            let i0 = r * nc + c;
            let i1 = i0 + 1;
            let i2 = i0 + nc;
            let i3 = i2 + 1;
            mesh.indices.extend_from_slice(&[i0, i1, i3, i0, i3, i2]);
        }
    }
    p.add(Shape::mesh(mesh));
}

#[derive(Clone, Copy)]
enum ChoosePillIcon {
    Templates,
    Community,
    Search,
    Local,
    Current,
    Official,
}

fn choose_pill_icon(tab_count: usize, index: usize) -> ChoosePillIcon {
    use ChoosePillIcon::*;
    // The live catalog has five tabs and a separate Search field, whereas
    // the three-tab reference strip is Templates / Community / Search.
    match (tab_count, index) {
        (_, 0) => Templates,
        (5, 1) => Local,
        (5, 2) => Current,
        (5, 3) | (_, 1) => Community,
        (5, 4) => Official,
        _ => Search,
    }
}

/// Paint a distinct, size-bounded vector cue for the selected tab role.
fn paint_choose_pill_icon(p: &Painter, center: Pos2, kind: ChoosePillIcon, ink: Color32, bg: Color32, s: f32) {
    let sw = (1.6 * s).max(1.2);
    match kind {
        ChoosePillIcon::Templates => {
            // Gamepad icon (Templates)
            let body = Rect::from_center_size(center, vec2(20.0 * s, 12.5 * s));
            p.rect_filled(body, primitives::corner_radius(5.0 * s), ink);
            // Left D-pad cutout & right dots
            let lx = center.x - 4.5 * s;
            p.line_segment([pos2(lx - 2.2 * s, center.y), pos2(lx + 2.2 * s, center.y)], Stroke::new(1.5 * s, bg));
            p.line_segment([pos2(lx, center.y - 2.2 * s), pos2(lx, center.y + 2.2 * s)], Stroke::new(1.5 * s, bg));
            p.circle_filled(pos2(center.x + 3.8 * s, center.y - 1.5 * s), 1.3 * s, bg);
            p.circle_filled(pos2(center.x + 6.2 * s, center.y + 1.0 * s), 1.3 * s, bg);
        }
        ChoosePillIcon::Community => {
            // Community circular badge (Steam piston / community icon)
            let r = 8.5 * s;
            p.circle_filled(center, r, ink);
            let joint = center + vec2(-r * 0.24, r * 0.25);
            let wheel = center + vec2(r * 0.30, -r * 0.28);
            p.line_segment([center + vec2(-r * 0.85, -r * 0.10), joint], Stroke::new(r * 0.22, bg));
            p.line_segment([joint, wheel], Stroke::new(r * 0.24, bg));
            p.circle_filled(joint, r * 0.20, bg);
            p.circle_filled(wheel, r * 0.30, bg);
            p.circle_filled(wheel, r * 0.16, ink);
        }
        ChoosePillIcon::Local => {
            let at = |x, y| center + vec2(x * s, y * s);
            p.add(Shape::closed_line(vec![
                at(-8.0, -6.0), at(-2.0, -6.0), at(0.0, -3.0), at(8.0, -3.0),
                at(8.0, 6.0), at(-8.0, 6.0),
            ], Stroke::new(sw, ink)));
        }
        ChoosePillIcon::Current => {
            let at = |x, y| center + vec2(x * s, y * s);
            p.add(Shape::line(vec![at(-7.0, 0.0), at(-2.5, 4.5), at(7.0, -5.0)],
                Stroke::new(sw, ink)));
        }
        ChoosePillIcon::Official => {
            let at = |x, y| center + vec2(x * s, y * s);
            p.add(Shape::closed_line(vec![
                at(-7.0, -7.0), at(7.0, -7.0), at(7.0, 2.0),
                at(0.0, 7.0), at(-7.0, 2.0),
            ], Stroke::new(sw, ink)));
        }
        ChoosePillIcon::Search => {
            // Search magnifying glass
            let c = center + vec2(-1.5 * s, -1.5 * s);
            let r = 6.2 * s;
            p.circle_stroke(c, r, Stroke::new(sw, ink));
            p.line_segment([c + vec2(r * 0.72, r * 0.72), c + vec2(r * 1.45, r * 1.45)], Stroke::new(sw * 1.2, ink));
        }
    }
}

/// Measure and paint the official SteamOS `r = 64, h = 34 CSS` centered capsule tab strip
/// flanked by dynamic `LB`/`RB` (`L1`/`R1` / `Q`/`E`) glyphs. Used on ChooseConfiguration
/// and Action Set selectors (Overview).
pub(crate) fn paint_choose_config_pill_bar(
    p: &Painter,
    view: Rect,
    scale: f32,
    tabs: &[&str],
    active_index: usize,
    focused_index: Option<usize>,
    family: paint::GlyphFamily,
) -> ChooseConfigLayout {
    let s = primitives::sanitize_scale(scale);
    let pad_x = CHOOSE_PILL_PAD_X_CSS;
    let icon_space = 32.0_f32; // 20 CSS icon + 12 CSS gap
    let font = w::font_bold(12.0 * s);
    let widths_css: Vec<f32> = tabs
        .iter()
        .map(|label| {
            let mut job = LayoutJob::default();
            job.append(&label.to_uppercase(), 0.0, TextFormat {
                font_id: font.clone(), extra_letter_spacing: 0.5 * s,
                color: Color32::WHITE, ..Default::default()
            });
            let text_w = p.layout_job(job).size().x / s;
            (pad_x + icon_space + text_w + pad_x).max(89.0)
        })
        .collect();
    let layout = ChooseConfigLayout::compute(view, s, &widths_css);

    // Dynamic shoulder glyphs (respects SteamDeck / Xbox / PlayStation / Nintendo / Keyboard)
    let lb_box = layout.lb_rect;
    let rb_box = layout.rb_rect;
    paint_controller_glyph(&p.with_clip_rect(lb_box.intersect(p.clip_rect())), lb_box,
        glyphs::SteamGlyph::Lb, family, false, s);
    paint_controller_glyph(&p.with_clip_rect(rb_box.intersect(p.clip_rect())), rb_box,
        glyphs::SteamGlyph::Rb, family, false, s);

    // Full-capsule radius `r = 64 CSS` (clamped by CornerRadius to full semicircular caps)
    let pill_cr = primitives::corner_radius(CHOOSE_PILL_RADIUS_CSS * s);
    for (idx, (&label, &rect)) in tabs.iter().zip(layout.pill_rects.iter()).enumerate() {
        let focused = focused_index == Some(idx);
        let active = idx == active_index;
        let (fill, ink, icon_cut_bg) = if focused {
            (SpPalette::FOCUS_BG, SpPalette::FOCUS_INK, SpPalette::FOCUS_BG)
        } else if active {
            (CONTROL_IDLE_BG, SpPalette::HIGH_EMPHASIS, Color32::from_rgb(0x2F, 0x33, 0x3A))
        } else {
            (Color32::TRANSPARENT, SpPalette::FIELD_LABEL, SpPalette::GREYNEUTRAL_2)
        };
        if fill.a() > 0 {
            p.rect_filled(rect, pill_cr, fill);
        }
        // In a constrained strip keep icon and title inside this pill's
        // actual hit bounds rather than painting into an adjacent tab.
        let lane = p.with_clip_rect(rect.intersect(p.clip_rect()));
        let pad = (pad_x * s).min(rect.width() * 0.22);
        let icon_lane = (icon_space * s).min(rect.width() * 0.40);
        let icon_scale = (icon_lane / icon_space).min(s);
        let icon_center = pos2(rect.left() + pad + 11.0 * icon_scale, rect.center().y);
        if icon_scale > 0.0 {
            paint_choose_pill_icon(
                &lane, icon_center, choose_pill_icon(tabs.len(), idx), ink, icon_cut_bg, icon_scale,
            );
        }

        let mut job = LayoutJob::default();
        job.append(
            &label.to_uppercase(),
            0.0,
            TextFormat {
                font_id: w::font_bold((12.0 * s).min((rect.height() - 2.0 * CHOOSE_PILL_PAD_Y_CSS * s).max(12.0 * s))),
                extra_letter_spacing: 0.5 * s,
                color: ink,
                ..Default::default()
            },
        );
        job.wrap.max_rows = 1;
        let text_x = rect.left() + pad + icon_lane;
        let text_width = (rect.right() - pad - text_x).max(0.0);
        if text_width > 0.0 {
            job.wrap.max_width = text_width;
            job.wrap.break_anywhere = true;
            job.wrap.overflow_character = Some('…');
            let galley = lane.layout_job(job);
            let pos = Align2::LEFT_CENTER.anchor_size(pos2(text_x, rect.center().y), galley.size()).min;
            let text_rect = Rect::from_min_max(pos2(text_x, rect.top()), pos2(rect.right() - pad, rect.bottom()));
            lane.with_clip_rect(text_rect.intersect(lane.clip_rect())).galley(pos, galley, ink);
        }
    }

    layout
}

// The chooser uses this exact measured card for paint, touch/pad hit and
// its scroll extent. Preserve the original 64 CSS card for ordinary text.
fn choose_config_card_text(p: &Painter, width: f32, s: f32, title: &str, subtitle: &str,
    author: Option<&str>) -> (f32, f32, String, std::sync::Arc<egui::Galley>, std::sync::Arc<egui::Galley>) {
    let pad = (EDITOR_CARD_PAD_CSS*s).min(width*0.24);
    let text_w = (width-2.0*pad).max(1.0);
    let title_g = summary_galley(p,title,text_w,TextFormat {
        font_id:w::font_semibold(16.0*s),color:Color32::PLACEHOLDER,..Default::default()
    });
    let meta = author.map_or_else(|| subtitle.to_owned(),|a| format!("{a} · {subtitle}"));
    let meta_g = summary_galley(p,&meta,text_w,TextFormat {
        font_id:w::font(12.0*s),color:Color32::PLACEHOLDER,..Default::default()
    });
    (pad,(24.0*s).max(title_g.size().y),meta,title_g,meta_g)
}

pub(crate) fn choose_config_card_rect(p: &Painter, layout: &ChooseConfigLayout, y: f32,
    title: &str, subtitle: &str, author: Option<&str>) -> Rect {
    let s = layout.scale;
    let (_,title_h,_,_,meta_g) = choose_config_card_text(p,layout.content_w,s,title,subtitle,author);
    let h = (EDITOR_CARD_H_CSS*s).max(EDITOR_CARD_PAD_CSS*s+title_h+meta_g.size().y+4.0*s);
    Rect::from_min_size(pos2(layout.content_x,y),vec2(layout.content_w,h))
}

pub(crate) fn choose_config_empty_height(p: &Painter, layout: &ChooseConfigLayout, text: &str) -> f32 {
    summary_text(p,text,layout.content_w,12.0*layout.scale,SpPalette::GREYNEUTRAL_12).size().y
}

// The original painter remains the fixed-viewport API for independent
// previews. Native scrolling separates content geometry from visible bounds.
#[allow(clippy::too_many_arguments)]
pub(crate) fn paint_choose_config_page(
    p: &Painter,
    view: Rect,
    scale: f32,
    header_title: &str,
    tabs: &[&str],
    active_tab: usize,
    focused_tab: Option<usize>,
    family: paint::GlyphFamily,
    section_heading: &str,
    cards: &[ChooseConfigCard<'_>],
    empty_message: &str,
) -> ChooseConfigLayout {
    paint_choose_config_page_in_view(p,view,view,scale,header_title,tabs,active_tab,
        focused_tab,family,section_heading,cards,empty_message)
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn paint_choose_config_page_in_view(
    p: &Painter,
    view: Rect,
    viewport: Rect,
    scale: f32,
    header_title: &str,
    tabs: &[&str],
    active_tab: usize,
    focused_tab: Option<usize>,
    family: paint::GlyphFamily,
    section_heading: &str,
    cards: &[ChooseConfigCard<'_>],
    empty_message: &str,
) -> ChooseConfigLayout {
    let s = primitives::sanitize_scale(scale);
    let clip = p.clip_rect().intersect(viewport);
    let p = p.with_clip_rect(clip);
    // Content can be taller than the viewport. Do not clip its scroll-tail
    // against the translated first-screen view or move the background with it.
    paint_choose_config_backdrop(&p, viewport);

    let layout = paint_choose_config_pill_bar(&p, view, s, tabs, active_tab, focused_tab, family);
    let s = layout.scale;
    p.rect_filled(layout.header, CornerRadius::ZERO, SpPalette::BAR_TRANSLUCENT_BG);
    paint::line(
        &p,
        pos2(layout.view.left() + HEADER_TITLE_X_CSS * s, layout.header.center().y),
        Align2::LEFT_CENTER,
        header_title,
        w::font_medium(16.0 * s),
        SpPalette::FIELD_LABEL,
        (layout.view.width() - HEADER_TITLE_X_CSS * 2.0 * s).max(1.0),
    );

    paint::line(
        &p,
        pos2(layout.content_x, layout.heading_y - 0.7 * s),
        Align2::LEFT_TOP,
        section_heading,
        w::font_medium(16.0 * s),
        SpPalette::HIGH_EMPHASIS,
        layout.content_w,
    );

    if cards.is_empty() {
        let g = summary_text(&p,empty_message,layout.content_w,12.0*s,SpPalette::GREYNEUTRAL_12);
        let pos = pos2(layout.content_x,layout.body_y-0.7*s);
        if g.rows.len()<=1 {
            paint::line(&p,pos,Align2::LEFT_TOP,empty_message,w::font(12.0*s),
                SpPalette::GREYNEUTRAL_12,layout.content_w);
        } else {
            paint::line_galley(&p,pos,Align2::LEFT_TOP,empty_message,g,SpPalette::GREYNEUTRAL_12);
        }
    } else {
        let gap = EDITOR_CARD_GAP_CSS * s;
        let cr = primitives::corner_radius(EDITOR_CARD_RADIUS_CSS * s);
        let pad = EDITOR_CARD_PAD_CSS * s;
        let mut y = layout.body_y;
        for card in cards {
            let rect = choose_config_card_rect(&p,&layout,y,card.title,card.subtitle,card.author);
            let (bg, title_ink, sub_ink) = if card.focused {
                (SpPalette::FOCUS_BG, SpPalette::FOCUS_INK, SpPalette::GREYNEUTRAL_6)
            } else if card.selected {
                (SUMMARY_FOCUS_BG, SpPalette::HIGH_EMPHASIS, SpPalette::GREYNEUTRAL_12)
            } else {
                (CARD_IDLE_BG, SpPalette::FIELD_LABEL, SpPalette::GREYNEUTRAL_12)
            };
            p.rect_filled(rect, cr, bg);
            // Selection denotes a verified stored choice, not live output.
            // A descriptive snapshot's Saved author/meta text may be present
            // without ever acquiring this selection accent.
            if card.selected {
                let bar = Rect::from_min_size(rect.min, vec2((3.0 * s).max(2.0), rect.height()));
                p.rect_filled(bar, CornerRadius::ZERO, SpPalette::BLUE_8);
            }
            let (text_pad,title_h,meta,title_g,meta_g) =
                choose_config_card_text(&p,rect.width(),s,card.title,card.subtitle,card.author);
            let card_p = p.with_clip_rect(rect.intersect(p.clip_rect()));
            let x = rect.left()+text_pad;
            let title_y = rect.top()+pad;
            // Keep the exact original short-text paint lane. Only actual
            // overflow uses the expanded, already measured card's galleys.
            if title_g.rows.len()<=1 && meta_g.rows.len()<=1
                && rect.height()<=EDITOR_CARD_H_CSS*s+0.01 {
                let title_box = Rect::from_min_max(pos2(x,title_y),
                    pos2(rect.right()-text_pad,title_y+24.0*s));
                let meta_box = Rect::from_min_max(pos2(x,title_box.bottom()),
                    pos2(title_box.right(),rect.bottom()-4.0*s));
                paint::line(&card_p.with_clip_rect(title_box.intersect(card_p.clip_rect())),
                    title_box.min,Align2::LEFT_TOP,card.title,w::font_semibold(16.0*s),
                    title_ink,title_box.width().max(1.0));
                paint::line(&card_p.with_clip_rect(meta_box.intersect(card_p.clip_rect())),
                    meta_box.min,Align2::LEFT_TOP,&meta,w::font(12.0*s),sub_ink,
                    meta_box.width().max(1.0));
            } else {
                paint::line_galley(&card_p,pos2(x,title_y),Align2::LEFT_TOP,
                    card.title,title_g,title_ink);
                paint::line_galley(&card_p,pos2(x,title_y+title_h),Align2::LEFT_TOP,
                    &meta,meta_g,sub_ink);
            }
            y = rect.bottom()+gap;
        }
    }

    layout
}

#[cfg(test)]
mod tests {
    use crate::test_textures::FrameTextures;
    use super::*;

    #[test]
    fn w52_editor_title_uses_a_measured_second_line_before_the_help_hit_target() {
        check_editor_title(egui::Context::default(), egui::FontFamily::Proportional);
    }

    #[test]
    fn w52_editor_title_keeps_the_installed_bold_face_in_the_same_compact_lane() {
        let ctx = egui::Context::default();
        let mut fonts = egui::FontDefinitions::default();
        let family = w::font_bold(22.0).family;
        fonts.font_data.insert("inter-bold".into(), egui::FontData::from_static(
            include_bytes!("../../../../../crates/ui/assets/fonts/Inter-Bold.ttf"),
        ).into());
        fonts.families.insert(family.clone(), vec!["inter-bold".into()]);
        ctx.set_fonts(fonts);
        check_editor_title(ctx, family);
    }

    #[test]
    fn w52_editor_title_empty_fonts_keep_punctuation_and_both_lines_inside_the_lane() {
        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        ctx.set_fonts(egui::FontDefinitions::empty());
        for title in [
            "Erweitert: Aktionssatzverwaltung",
            "Дополнительно: настройка кнопок",
            "控制器设置：动作集、按键与虚拟菜单的高级配置",
        ] {
            check_editor_title_text(&ctx, &mut textures, egui::FontFamily::Proportional, title);
        }
    }

    fn check_editor_title(ctx: egui::Context, family: egui::FontFamily) {
        let mut textures = FrameTextures::default();
        check_editor_title_text(&ctx, &mut textures, family, "Erweitert: Aktionssatzverwaltung");
    }

    fn check_editor_title_text(ctx: &egui::Context, textures: &mut FrameTextures, family: egui::FontFamily, title: &str) {
        for s in [0.85, 1.0, 1.15, 1.25, 1.30, 1.42, 1.5] {
            // Keep the same compact CSS title lane at each paint scale, and
            // offset the content origin as the scrolled host does.
            let view = Rect::from_min_size(pos2(21.0, -13.0), vec2(400.0, 480.0) * s);
            let screen = Rect::from_min_max(pos2(0.0, 0.0), view.max + vec2(10.0, 10.0));
            let layout = EditorShellLayout::compute(view, s);
            let width = layout.help_btn_rect.left() - 12.0 * s - layout.title_rect.left();
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                assert!(paint::layout_line(ui.painter(), title, w::font_bold(22.0*s),
                    SpPalette::HIGH_EMPHASIS, width).elided);
                let actual = egui::FontId::new(22.0 * s, family.clone());
                assert!(paint::layout_line(ui.painter(), title, actual, SpPalette::HIGH_EMPHASIS, width).elided);
                paint_editor_page_title(ui.painter(), &layout, title, true, true);
            });
            textures.finish(&mut out);
            let (text, clip) = out.shapes.iter().find_map(|s| match &s.shape {
                Shape::Text(t) if t.galley.text() == title => Some((t, s.clip_rect)),
                _ => None,
            }).expect("compact action set title");
            let font = &text.galley.job.sections[0].format.font_id;
            let details = || {
                let rows: Vec<_> = text.galley.rows.iter().map(|row| {
                    let advances: Vec<_> = row.glyphs.iter().map(|g| (g.chr, g.pos.x, g.advance_width)).collect();
                    (row.text(), row.rect(), advances)
                }).collect();
                format!("title={title:?} scale={s} width={width} pos={:?} clip={clip:?} help={:?} first_y={} font={font:?} rows={rows:?}",
                    text.pos, layout.help_btn_rect, layout.first_content_y())
            };
            assert_eq!(text.galley.job.sections[0].format.font_id.family, family, "{}", details());
            assert_eq!(text.galley.rows.len(), 2, "{}", details());
            assert!(!text.galley.elided, "{}", details());
            assert!(clip.expand(0.5).contains_rect(text.galley.rect.translate(text.pos.to_vec2())), "{}", details());
            assert!(clip.right() < layout.help_btn_rect.left(), "{}", details());
            assert!(clip.bottom() < layout.first_content_y(), "{}", details());
            let installed = ctx.fonts(|fonts| fonts.definitions().families.get(&family).is_some_and(|faces| !faces.is_empty()));
            let floor = if installed { 12.0 } else { 10.0 };
            assert!(font.size >= floor * s, "{}", details());
            if !installed {
                let painted: String = text.galley.rows.iter().flat_map(|row| row.glyphs.iter().map(|g| g.chr)).collect();
                assert_eq!(painted, title, "{}", details());
            }
        }
    }

    #[test]
    fn w51_compact_editor_reserves_caption_lane_and_uses_exact_control_hit_rects() {
        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        let caption = "Synthetic long field caption";
        let value = "Synthetic-binding-command-long";
        let gyro = "Synthetic gyro behavior caption";
        let action = "Synthetic calibration button";
        for width in [720.0, 800.0] {
            let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(width, 480.0));
            for s in [1.0, 1.25, 1.42, 1.5] {
                let shell = EditorShellLayout::compute(screen, s);
                let card = shell.card_rect(shell.first_content_y(), EDITOR_CARD_H_CSS);
                let other = card.translate(vec2(0.0, card.height()+EDITOR_CARD_GAP_CSS*s));
                let third = other.translate(vec2(0.0, card.height()+EDITOR_CARD_GAP_CSS*s));
                let expected = BindingRowControlLayout::compute(card, s);
                let expected_drop = BindingRowControlLayout::compute(other, s);
                let expected_action = BindingRowControlLayout::compute(third, s);
                let glyph_right = card.left() + (EDITOR_CARD_PAD_CSS + ROW_GLYPH_SIZE_CSS + ROW_GLYPH_LABEL_GAP_CSS) * s;
                // Old geometry at 150% puts the binding hit rectangle over
                // the glyph lane and consumes the standalone dropdown label.
                assert!(expected.label_max_right > glyph_right + 12.0*s);
                assert!(expected_drop.standalone_dropdown.left() > other.left()+50.0*s);
                assert!(expected_action.inline_action_btn.left() > third.left()+50.0*s);
                assert!(card.contains_rect(expected.primary_btn));
                assert!(card.contains_rect(expected.gear_btn));
                assert!(!expected.primary_btn.intersect(expected.gear_btn).is_positive());
                assert!(expected.primary_btn.width() >= paint::MIN_HIT_TARGET_PX);
                assert!(expected.gear_btn.width()+0.1 >= GEAR_BTN_SIZE_CSS*s);
                assert!(other.contains_rect(expected_drop.standalone_dropdown));
                assert!(third.contains_rect(expected_action.inline_action_btn));
                let mut out = ctx.run_ui(egui::RawInput { screen_rect:Some(screen), ..Default::default() }, |ui| {
                    let actual = paint_binding_row_card_icon(ui.painter(), card, s, true,
                        Some(ConfiguratorIcon::DpadUp), paint::GlyphFamily::Xbox, caption, value, true,
                        ControlVisualState::Focused, ControlVisualState::Normal);
                    assert_eq!(actual, expected);
                    assert_eq!(paint_standalone_dropdown_row(ui.painter(), other, s, false, gyro,
                        "Mouse", ControlVisualState::Normal), expected_drop);
                    assert_eq!(paint_inline_action_row(ui.painter(), third, s, false, "Calibrate", action,
                        ControlVisualState::Normal), expected_action);
                });
                textures.finish(&mut out);
                let text_clip = |label:&str| out.shapes.iter().find_map(|shape|
                    match &shape.shape {
                        Shape::Text(t) if t.galley.job.text == label => Some(shape.clip_rect),
                        _ => None,
                    }).expect("caption/command paint");
                assert!(text_clip(caption).right() <= expected.primary_btn.left());
                assert!(expected.primary_btn.contains_rect(text_clip(value)));
                assert!(text_clip(gyro).right() <= expected_drop.standalone_dropdown.left());
                assert!(expected_action.inline_action_btn.contains_rect(text_clip(action)));
            }
        }
    }

    #[test]
    fn m25l_compact_paddle_card_keeps_its_label_before_the_binding_target() {
        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        let s = 1.5;
        let card = Rect::from_min_size(pos2(20.0, 40.0), vec2(190.0, 64.0 * s));
        let expected = BindingRowControlLayout::compute(card, s);
        let caption = "R5";
        let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
            let actual = paint_binding_row_card_icon(
                ui.painter(), card, s, true, Some(ConfiguratorIcon::BackPaddle(caption)),
                paint::GlyphFamily::SteamDeck, caption, "Long back-paddle command alias", true,
                ControlVisualState::Focused, ControlVisualState::Normal,
            );
            assert_eq!(actual, expected);
        });
        textures.finish(&mut out);
        let (clip, label) = out.shapes.iter().find_map(|shape| match &shape.shape {
            Shape::Text(text) if text.galley.job.text == caption => Some((shape.clip_rect, text)),
            _ => None,
        }).expect("binding card must identify the physical paddle");
        assert!(!label.galley.elided);
        assert!(clip.is_positive());
        assert!(clip.right() < expected.primary_btn.left());
    }

    #[test]
    fn m28j_large_scale_multi_command_binding_card_fits_two_lines_and_distinct_gear_hit() {
        let ctx = egui::Context::default();
        let caption = "Right Trigger Full Pull";
        for (width, s, value) in [
            (1920.0, 1.42_f32, "Commands (3): Long press + Sub"),
            (1920.0, 1.5, "Commands (3): Long press + Sub"),
            (800.0, 1.25, "Commands (3): Long"),
            (800.0, 1.5, "Commands (3): Long"),
        ] {
            let screen = Rect::from_min_size(Pos2::ZERO, vec2(width, 1080.0));
            let shell = EditorShellLayout::compute(screen, s);
            let card = shell.card_rect(shell.first_content_y(), EDITOR_CARD_H_CSS);
            let expected = BindingRowControlLayout::compute(card, s);
            assert!(expected.primary_btn.width() >= paint::MIN_HIT_TARGET_PX);
            assert!(expected.primary_btn.height() >= paint::MIN_HIT_TARGET_PX);
            assert!(expected.gear_btn.width() >= paint::MIN_HIT_TARGET_PX);
            assert!(expected.gear_btn.height() >= paint::MIN_HIT_TARGET_PX);
            assert!(expected.primary_btn.right() < expected.gear_btn.left());
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                let actual = paint_binding_row_card_icon(
                    ui.painter(), card, s, true,
                    Some(ConfiguratorIcon::Glyph(glyphs::SteamGlyph::Rt)), paint::GlyphFamily::SteamDeck,
                    caption, value, false, ControlVisualState::Focused, ControlVisualState::Normal,
                );
                assert_eq!(actual, expected);
            });
            crate::test_textures::finish_frame(&ctx, &mut out);
            let (clip, text) = out.shapes.iter().find_map(|shape| match &shape.shape {
                Shape::Text(t) if t.galley.job.text == value => Some((shape.clip_rect, t)),
                _ => None,
            }).expect("binding value text");
            assert!(expected.primary_btn.contains_rect(clip));
            assert!(!text.galley.elided, "expected full value at width={width} scale={s}");
            assert!(text.galley.size().y <= expected.primary_btn.height() + 0.5);
            assert!(text.galley.rows.len() <= 2);
        }
    }

    #[test]
    fn m56t_back_paddle_keeps_both_saved_lines_inside_its_real_binding_target() {
        let ctx = egui::Context::default();
        let mut fonts = egui::FontDefinitions::default();
        fonts.font_data.insert(
            "m56t-inter".into(),
            egui::FontData::from_static(include_bytes!(
                "../../../../../crates/ui/assets/fonts/Inter-Regular.ttf"
            ))
            .into(),
        );
        fonts
            .families
            .entry(egui::FontFamily::Proportional)
            .or_default()
            .insert(0, "m56t-inter".into());
        ctx.set_fonts(fonts);
        let mut textures = FrameTextures::default();
        for (width, scale, dpr, value, focus_gear) in [
            (710.0, 1.5, 1.42, "Page\nDown", false),
            (840.0, 1.5, 1.0, "Ctrl+F2\nAlt+F12", true),
            (760.0, 1.5, 1.42, "Ctrl+F2", false),
        ] {
            let view = Rect::from_min_size(pos2(27.0, 17.0), vec2(width, 520.0));
            let shell = EditorShellLayout::compute(view, scale);
            let card = shell.card_rect(shell.first_content_y(), EDITOR_CARD_H_CSS);
            let controls = BindingRowControlLayout::compute(card, scale);
            let mut input = egui::RawInput {
                screen_rect: Some(view),
                ..Default::default()
            };
            input
                .viewports
                .entry(egui::ViewportId::ROOT)
                .or_default()
                .native_pixels_per_point = Some(dpr);
            let mut out = ctx.run_ui(input, |ui| {
                let primary_id = egui::Id::unique("m56t-l4-binding");
                let gear_id = egui::Id::unique("m56t-l4-gear");
                ui.set_clip_rect(view);
                let primary = ui.interact(controls.primary_btn, primary_id, egui::Sense::click());
                let gear = ui.interact(controls.gear_btn, gear_id, egui::Sense::click());
                assert_eq!(primary.interact_rect, controls.primary_btn);
                assert_eq!(gear.interact_rect, controls.gear_btn);
                let pad = (12.0_f32 * scale).min(controls.primary_btn.width() * 0.2);
                assert!(
                    paint::text_width(ui.painter(), value, w::font(16.0 * scale))
                        <= controls.primary_btn.width() - 2.0 * pad,
                    "fixture width={width} value={value:?} measured={} available={}", paint::text_width(ui.painter(), value, w::font(16.0 * scale)), controls.primary_btn.width() - 2.0 * pad
                );
                let active = ControlVisualState::Focused;
                let idle = ControlVisualState::Normal;
                assert_eq!(
                    paint_binding_row_card_icon(
                        ui.painter(),
                        card,
                        scale,
                        true,
                        Some(ConfiguratorIcon::BackPaddle("L4")),
                        paint::GlyphFamily::SteamDeck,
                        "L4",
                        value,
                        false,
                        if focus_gear { idle } else { active },
                        if focus_gear { active } else { idle },
                    ),
                    controls
                );
            });
            textures.finish(&mut out);
            let (text, clip) = out
                .shapes
                .iter()
                .find_map(|item| match &item.shape {
                    Shape::Text(text) if text.galley.text() == value => {
                        Some((text, item.clip_rect))
                    }
                    _ => None,
                })
                .expect("saved binding text");
            assert_eq!(
                text.galley.rows.len(),
                value.lines().count(),
                "explicit second binding line was lost in {width}pt at {dpr} DPR"
            );
            assert!(!text.galley.elided, "binding unexpectedly elided: {value:?}");
            assert!(controls.primary_btn.contains_rect(clip));
            let ink = text.galley.mesh_bounds.translate(text.pos.to_vec2());
            assert!(clip.expand(0.5 / dpr).contains_rect(ink));
            assert!(clip.right() < controls.gear_btn.left());
            let focused = if focus_gear {
                controls.gear_btn
            } else {
                controls.primary_btn
            };
            assert!(out.shapes.iter().any(|item| matches!(&item.shape, Shape::Rect(shape)
                if shape.rect == focused && shape.fill == CONTROL_FOCUSED_BG)));
        }
    }

    #[test]
    fn w36_long_binding_uses_bounded_two_line_control_without_changing_hit_geometry() {
        let screen = steamos_1080p_screen();
        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        for (scale, dropdown) in [(1.0, false), (1.42, true)] {
            let card = Rect::from_min_size(pos2(20.0, 100.0), vec2(400.0 * scale, 64.0 * scale));
            let expected = BindingRowControlLayout::compute(card, scale);
            let label = "MMMMMMMMMMMMMMMMMMMM";
            let mut out = ctx.run_ui(
                egui::RawInput { screen_rect: Some(screen), ..Default::default() },
                |ui| {
                    let result = paint_binding_row_card_icon(
                        ui.painter(), card, scale, false, None, paint::GlyphFamily::Xbox,
                        "Fixture", label, dropdown, ControlVisualState::Focused, ControlVisualState::Normal,
                    );
                    assert_eq!(result.primary_btn, expected.primary_btn);
                    assert_eq!(result.gear_btn, expected.gear_btn);
                },
            );
            textures.finish(&mut out);
            let (clip, text) = out.shapes.iter().find_map(|shape| {
                match &shape.shape {
                    Shape::Text(t) if t.galley.job.text == label => Some((shape.clip_rect, t)),
                    _ => None,
                }
            }).expect("binding text");
            assert_eq!(text.galley.rows.len(), 2);
            assert!(!text.galley.elided);
            assert!(expected.primary_btn.contains_rect(clip));
            assert!(clip.right() <= expected.primary_btn.right() - (if dropdown { 36.0 * scale } else { 12.0 * scale }) + 0.1);
            assert!(text.galley.size().y <= expected.primary_btn.height());
        }
    }

    #[test]
    fn w36_binding_value_short_and_extreme_labels_retain_bounded_paint() {
        let screen = steamos_1080p_screen();
        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        let short = "Jump";
        let extreme = "X".repeat(256);
        let first = Rect::from_min_size(pos2(40.0, 100.0), vec2(200.0, 40.0));
        let second = first.translate(vec2(0.0, 50.0));
        let mut out = ctx.run_ui(
            egui::RawInput { screen_rect: Some(screen), ..Default::default() },
            |ui| {
                paint_binding_value(ui.painter(), first, 1.0, short, SpPalette::HIGH_EMPHASIS, false);
                paint_binding_value(ui.painter(), second, 1.0, &extreme, SpPalette::HIGH_EMPHASIS, true);
            },
        );
        textures.finish(&mut out);
        for (label, rect, is_long) in [(short, first, false), (extreme.as_str(), second, true)] {
            let (clip, text) = out.shapes.iter().find_map(|shape| match &shape.shape {
                Shape::Text(t) if t.galley.job.text == label => Some((shape.clip_rect, t)),
                _ => None,
            }).expect("binding label");
            assert!(rect.contains_rect(clip));
            assert_eq!(text.galley.elided, is_long);
            if is_long {
                assert!(text.galley.rows.len() <= 2);
                assert!(clip.right() <= rect.right() - 36.0);
            } else {
                assert_eq!(text.galley.rows.len(), 1);
            }
        }
    }


    #[test]
    fn m48s_live_catalog_paints_community_in_its_actual_tab_not_the_legacy_slot() {
        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        for (scale, width) in [(1.0, 928.0), (1.42, 660.0), (1.5, 480.0)] {
            let view = Rect::from_min_size(pos2(0.0, 0.0), vec2(width, 540.0));
            for tabs in [
                &["模板", "本地布局", "当前布局", "社区布局", "官方布局"][..],
                &["模板", "社区布局", "搜索"][..],
            ] {
                let live = tabs.len() == 5;
                let community = if live { 3 } else { 1 };
                let mut captured = None;
                let mut input = egui::RawInput { screen_rect: Some(view), ..Default::default() };
                input.viewports.get_mut(&egui::ViewportId::ROOT).unwrap().native_pixels_per_point = Some(scale);
                let mut out = ctx.run_ui(input, |ui| {
                    captured = Some(paint_choose_config_pill_bar(
                        ui.painter(), view, scale, tabs, 0, Some(community), paint::GlyphFamily::Xbox,
                    ));
                });
                textures.finish(&mut out);
                let layout = captured.unwrap();
                assert_eq!(layout.pill_rects.len(), tabs.len());
                assert!(layout.lb_rect.right() < layout.pill_rects[0].left());
                assert!(layout.pill_rects.last().unwrap().right() < layout.rb_rect.left());

                // The community mark has a filled outer disc; the search
                // glyph instead has an unfilled outer circle. Check the
                // shapes emitted by the actual painter in each hit lane.
                for (i, rect) in layout.pill_rects.iter().enumerate() {
                    let paths: Vec<_> = out.shapes.iter().filter_map(|clipped| {
                        if clipped.clip_rect != *rect { return None; }
                        match &clipped.shape {
                            Shape::Path(path) => Some((path.closed, path.points.len())),
                            _ => None,
                        }
                    }).collect();
                    let circles: Vec<_> = out.shapes.iter().filter_map(|clipped| {
                        if clipped.clip_rect != *rect { return None; }
                        match &clipped.shape {
                            Shape::Circle(circle) => Some(circle),
                            _ => None,
                        }
                    }).collect();
                    if i == community {
                        assert!(circles.iter().any(|c| c.fill != Color32::TRANSPARENT && c.stroke.width == 0.0),
                            "community icon must be in the community hit slot, tabs={}", tabs.len());
                        assert!(circles.iter().all(|c| c.fill != Color32::TRANSPARENT));
                    } else if live && i != 0 {
                        assert!(circles.is_empty(), "no search or community glyph in lane {i}");
                        let expected = match i { 1 => (true, 6), 2 => (false, 3), 4 => (true, 5), _ => unreachable!() };
                        assert!(paths.contains(&expected), "wrong vector role in lane {i}");
                    } else if !live && i == 2 {
                        assert!(circles.iter().any(|c| c.fill == Color32::TRANSPARENT && c.stroke.width > 0.0));
                    }
                    assert!(out.shapes.iter().any(|shape| match &shape.shape {
                        Shape::Text(t) => t.galley.job.text == tabs[i] && rect.contains_rect(shape.clip_rect),
                        _ => false,
                    }), "label must remain in its original hit slot");
                }
            }
        }
    }

    #[test]
    fn w50_choose_pills_keep_translated_titles_and_touch_slots_between_bumpers() {
        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        let long = "Disposition communautaire — раскладки контроллера 布局";
        let tabs = [long, "Configuraciones locales", "Текущая раскладка", "社区布局"];
        for scale in [1.0, 1.25, 1.42, 1.5] {
            let view = Rect::from_min_size(pos2(20.0, 0.0), vec2(620.0, 540.0));
            let mut captured = None;
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(view), ..Default::default() }, |ui| {
                captured = Some(paint_choose_config_pill_bar(
                    ui.painter(), view, scale, &tabs, 0, Some(2), paint::GlyphFamily::Xbox,
                ));
            });
            textures.finish(&mut out);
            let layout = captured.unwrap();
            assert_eq!(layout.pill_rects.len(), tabs.len());
            assert!(view.contains_rect(layout.lb_rect) && view.contains_rect(layout.rb_rect));
            assert!(layout.lb_rect.right() < layout.pill_rects[0].left());
            assert!(layout.pill_rects.last().unwrap().right() < layout.rb_rect.left());
            for (i, rect) in layout.pill_rects.iter().enumerate() {
                assert!(view.contains_rect(*rect) && rect.is_positive());
                if i > 0 { assert!(layout.pill_rects[i - 1].right() <= rect.left()); }
                let label = tabs[i].to_uppercase();
                let (clip, text) = out.shapes.iter().find_map(|sh| match &sh.shape {
                    Shape::Text(t) if t.galley.job.text == label => Some((sh.clip_rect, t)),
                    _ => None,
                }).expect("painted tab title");
                assert!(rect.contains_rect(clip), "title clip must match its own hit slot");
                assert_eq!(text.galley.rows.len(), 1);
                assert!(text.galley.job.wrap.max_width <= rect.width());
            }
        }
    }

    #[test]
    fn w51_choose_long_card_and_scroll_tail_share_actual_paint_hit_rects() {
        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        let title = format!("{} END", "Disposition communautaire раскладка ".repeat(9));
        let meta = format!("{} END", "Synthetic long status ".repeat(7));
        for s in [1.0_f32,1.42,1.5] {
            let viewport = Rect::from_min_size(pos2(0.0,0.0),vec2(660.0,540.0));
            let content_view = viewport.translate(vec2(0.0,-200.0*s));
            let mut captured=None;
            let mut out=ctx.run_ui(egui::RawInput {screen_rect:Some(viewport),..Default::default()},|ui| {
                let cards=[
                    ChooseConfigCard{title:&title,subtitle:&meta,author:None,selected:false,focused:false},
                    ChooseConfigCard{title:"Later exact template",subtitle:"Fixture",author:None,selected:true,focused:false},
                ];
                let layout=paint_choose_config_page_in_view(ui.painter(),content_view,viewport,s,
                    "Choose Layout",&["Templates","Community"],0,None,paint::GlyphFamily::Xbox,
                    "Templates",&cards,"Empty");
                let first=choose_config_card_rect(ui.painter(),&layout,layout.body_y,&title,&meta,None);
                let next=choose_config_card_rect(ui.painter(),&layout,first.bottom()+EDITOR_CARD_GAP_CSS*s,
                    cards[1].title,cards[1].subtitle,None);
                assert!(first.height()>EDITOR_CARD_H_CSS*s);
                assert!(first.bottom()<next.top());
                captured=Some((first,next));
            });
            textures.finish(&mut out);
            let (first,next)=captured.unwrap();
            let title_shape=out.shapes.iter().find_map(|sh|match &sh.shape {
                Shape::Text(t) if t.galley.job.text==title => Some(t),_=>None
            }).expect("full real title");
            assert!(!title_shape.galley.elided && title_shape.galley.rows.len()>1);
            assert!(title_shape.pos.y+title_shape.galley.size().y <= first.bottom()+0.5);
            let marker=out.shapes.iter().find_map(|sh|match &sh.shape {
                Shape::Rect(r) if r.fill==SpPalette::BLUE_8 && r.rect.min==next.min=>Some(r.rect),_=>None
            }).expect("exact selected next-card paint geometry");
            assert_eq!(marker.height(),next.height());
        }
    }

    #[test]
    fn w51_choose_scrolled_final_card_is_painted_beyond_translated_first_screen() {
        let ctx=egui::Context::default();
        let mut textures = FrameTextures::default();
        let viewport=Rect::from_min_size(pos2(0.0,0.0),vec2(660.0,540.0));
        let content=viewport.translate(vec2(0.0,-300.0));
        let cards:Vec<_>=(0..8).map(|i| ChooseConfigCard {
            title:if i==7 {"Final exact card"} else {"Earlier card"},
            subtitle:"Fixture",author:None,selected:i==7,focused:false,
        }).collect();
        let mut last=None;
        let mut out=ctx.run_ui(egui::RawInput{screen_rect:Some(viewport),..Default::default()},|ui| {
            let layout=paint_choose_config_page_in_view(ui.painter(),content,viewport,1.0,
                "Choose Layout",&["Templates","Community"],0,None,paint::GlyphFamily::Xbox,
                "Templates",&cards,"Empty");
            let mut y=layout.body_y;
            for card in &cards {
                let rect=choose_config_card_rect(ui.painter(),&layout,y,card.title,card.subtitle,None);
                y=rect.bottom()+EDITOR_CARD_GAP_CSS;
                last=Some(rect);
            }
        });
        textures.finish(&mut out);
        let last=last.unwrap();
        assert!(last.top()>content.bottom(),"old moving first-screen clip would hide last card");
        assert!(viewport.contains_rect(last));
        let shape=out.shapes.iter().find(|sh|matches!(&sh.shape,Shape::Text(t)
            if t.galley.job.text=="Final exact card")).expect("visible final card title");
        assert!(viewport.contains_rect(shape.clip_rect) && shape.clip_rect.is_positive()
            && shape.clip_rect.top()>=last.top() && shape.clip_rect.bottom()<=last.bottom());
        assert!(out.shapes.iter().any(|sh|matches!(&sh.shape,Shape::Rect(r)
            if r.fill==SpPalette::BLUE_8 && r.rect.min==last.min)));
    }

    #[test]
    fn w36_choose_card_selection_marker_survives_focus_without_marking_other_card() {
        let screen = steamos_1080p_screen();
        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        let cards = [
            ChooseConfigCard { title: "Selected and focused", subtitle: "Fixture", author: None, selected: true, focused: true },
            ChooseConfigCard { title: "Only focused", subtitle: "Fixture", author: None, selected: false, focused: true },
            ChooseConfigCard { title: "Saved snapshot", subtitle: "Fixture", author: Some("Saved"), selected: false, focused: false },
        ];
        let mut layout = None;
        let mut out = ctx.run_ui(
            egui::RawInput { screen_rect: Some(screen), ..Default::default() },
            |ui| {
                layout = Some(paint_choose_config_page(
                    ui.painter(), screen, 1.0, "Choose Layout", &["Templates", "Community"],
                    0, None, paint::GlyphFamily::Xbox, "Templates", &cards, "Empty",
                ));
            },
        );
        textures.finish(&mut out);
        let layout = layout.unwrap();
        let markers: Vec<_> = out.shapes.iter().filter_map(|shape| match &shape.shape {
            Shape::Rect(r) if r.fill == SpPalette::BLUE_8 && (r.rect.width() - 3.0).abs() < 0.1
                && (r.rect.height() - EDITOR_CARD_H_CSS).abs() < 0.1 => Some(r.rect),
            _ => None,
        }).collect();
        assert_eq!(markers.len(), 1);
        assert_eq!(markers[0].min, pos2(layout.content_x, layout.body_y));
        let saved_y = layout.body_y + 2.0 * (EDITOR_CARD_H_CSS + EDITOR_CARD_GAP_CSS);
        assert!(out.shapes.iter().any(|shape| matches!(&shape.shape, Shape::Rect(r)
            if r.fill == CARD_IDLE_BG && (r.rect.top() - saved_y).abs() < 0.1)));
        assert!(out.shapes.iter().any(|shape| matches!(&shape.shape, Shape::Text(t)
            if t.galley.job.text.contains("Saved · Fixture"))));
    }

    #[test]
    fn ui_w05_c06_rail_focus_does_not_select_a_different_pane() {
        use ConfiguratorNavTab::{Buttons, Dpad};
        assert_eq!(rail_states(Buttons, Some(Dpad), Buttons), (true, false));
        assert_eq!(rail_states(Buttons, Some(Dpad), Dpad), (false, true));
        assert_eq!(rail_states(Dpad, None, Dpad), (true, false));
    }

    fn steamos_1080p_screen() -> Rect {
        Rect::from_min_size(pos2(0.0, 0.0), vec2(1920.0, 1080.0))
    }

    #[test]
    fn tb1d3_summary_page_matches_focused_3d4450_r2_and_viewport_scaling() {
        let screen = steamos_1080p_screen();
        let s = super::super::STEAMOS_CONTROLLER_DPR;
        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        let left_rows = [
            SummaryCalloutRow {
                label: "LB",
                glyph: ConfiguratorIcon::Glyph(glyphs::SteamGlyph::Lb),
                secondary_glyph: None,
                focused: true,
                tall: false,
            },
            SummaryCalloutRow {
                label: "LT",
                glyph: ConfiguratorIcon::Glyph(glyphs::SteamGlyph::Lt),
                secondary_glyph: None,
                focused: false,
                tall: true,
            },
        ];
        let right_rows = [SummaryCalloutRow {
            label: "RB",
            glyph: ConfiguratorIcon::Glyph(glyphs::SteamGlyph::Rb),
            secondary_glyph: None,
            focused: false,
            tall: false,
        }];
        let bottom = [
            SummaryCalloutGroup { heading: "D-Pad", mode_label: None, rows: &left_rows[..1] },
            SummaryCalloutGroup { heading: "Left Stick", mode_label: Some("Joystick"), rows: &[] },
            SummaryCalloutGroup { heading: "Gyro", mode_label: None, rows: &[] },
            SummaryCalloutGroup { heading: "Right Stick", mode_label: Some("Joystick"), rows: &[] },
            SummaryCalloutGroup { heading: "Face Buttons", mode_label: None, rows: &right_rows },
        ];
        let mut out = ctx.run_ui(
            egui::RawInput { screen_rect: Some(screen), ..Default::default() },
            |ui| {
                let layout = paint_summary_page(
                    ui.painter(),
                    screen,
                    s,
                    SummaryDeviceKind::SteamDeck,
                    Some("TUNIC Controller Settings"),
                    paint::GlyphFamily::SteamDeck,
                    &left_rows,
                    &right_rows,
                    &bottom,
                );
                // 833 x 468.5 stage scaled proportionally onto 1920x1080 (~2.305 px/unit)
                let focused = layout.side_row_rect(true, 62.0, false);
                assert!((focused.width() - 522.1).abs() < 0.5, "got {}", focused.width());
                assert!((focused.height() - 57.6).abs() < 0.5, "got {}", focused.height());
                assert!((focused.left() - 11.5).abs() < 0.5, "got {}", focused.left());
                assert!((focused.top() - 142.9).abs() < 0.5, "got {}", focused.top());
            },
        );
        textures.finish(&mut out);
        let focused_pill = out.shapes.iter().find_map(|shape| match &shape.shape {
            Shape::Rect(r) if r.fill == SUMMARY_FOCUS_BG => Some(r),
            _ => None,
        }).expect("summary focused pill #3D4450");
        assert_eq!(focused_pill.fill, Color32::from_rgb(0x3D, 0x44, 0x50));
        assert!(focused_pill.corner_radius.nw >= 4 && focused_pill.corner_radius.nw <= 6);
        assert!((SUMMARY_ROW_RADIUS_CSS - 2.0).abs() < f32::EPSILON);
    }

    #[test]
    fn tb1d3_editor_subpages_match_200_10_40_group_rail_and_focus_inversion() {
        let screen = steamos_1080p_screen();
        let s = super::super::STEAMOS_CONTROLLER_DPR;
        let layout = EditorShellLayout::compute(screen, s);

        // Exact CSS reference (1353.5 x 761.5 @ 1.0x): rail=270.5, pane=1083.0, card_w=1007.0
        let css_ref = EditorShellLayout::compute(
            Rect::from_min_size(pos2(0.0, 0.0), vec2(REF_VIEWPORT_W_CSS, REF_VIEWPORT_H_CSS)),
            1.0,
        );
        assert!((css_ref.rail.width() - 270.5).abs() < 0.05);
        assert!((css_ref.pane.width() - 1083.0).abs() < 0.05);
        assert!((css_ref.card_w - 1007.0).abs() < 0.05);
        assert!((css_ref.content_x - 308.5).abs() < 0.05);

        // 1920x1080 @ 1.42x DPR: rail ~384px, card_w fits 1920 - 384 - 2*53.96 = 1428.08px
        assert!((layout.rail.width() - 270.5 * s).abs() < 0.5);
        assert!((layout.card_w - 1007.0 * s).abs() < 2.0, "got {}", layout.card_w);
        assert!((layout.title_rect.top() - 64.0 * s).abs() < 0.5);
        assert!((layout.title_rect.height() - 28.0 * s).abs() < 0.5);
        // Bottom-pinned tabs sit above 41.5 CSS footer below divider
        let vm = layout.rail_tab_rect(ConfiguratorNavTab::VirtualMenus);
        let acts = layout.rail_tab_rect(ConfiguratorNavTab::ActionSets);
        assert!((vm.height() - 42.0 * s).abs() < 0.2);
        assert!((acts.top() - vm.bottom()).abs() < 0.1);
        assert!(layout.rail_divider_y < vm.top());
        assert!(acts.bottom() <= screen.bottom() - FOOTER_HEIGHT_CSS * s + 1.0);

        // Verify 200 + 10 + 40 CSS binding + gear group flush with 250 CSS dropdown
        let card = layout.card_rect(layout.first_content_y() + EDITOR_SECTION_HEADING_H_CSS * s, EDITOR_CARD_H_CSS);
        let controls = BindingRowControlLayout::compute(card, s);
        assert!((controls.primary_btn.width() - 200.0 * s).abs() < 0.05);
        assert!((controls.primary_btn.height() - 40.0 * s).abs() < 0.05);
        assert!((controls.gear_btn.left() - controls.primary_btn.right() - 10.0 * s).abs() < 0.05);
        assert!((controls.gear_btn.width() - 40.0 * s).abs() < 0.05);
        assert!((controls.gear_btn.height() - 40.0 * s).abs() < 0.05);
        assert!((controls.standalone_dropdown.width() - 250.0 * s).abs() < 0.05);
        assert!((controls.standalone_dropdown.left() - controls.primary_btn.left()).abs() < 0.05);
        assert!((controls.standalone_dropdown.right() - controls.gear_btn.right()).abs() < 0.05);
        assert!((controls.inline_action_btn.width() - 160.0 * s).abs() < 0.05);
        assert!((controls.inline_action_btn.right() - controls.gear_btn.right()).abs() < 0.05);

        // ActionSets dual buttons: 493.5 + 20 + 493.5 = 1007 CSS
        let (css_dual_l, css_dual_r) = css_ref.actionset_dual_button_rects(188.0);
        assert!((css_dual_l.width() - 493.5).abs() < 0.05);
        assert!((css_dual_r.left() - css_dual_l.right() - 20.0).abs() < 0.05);
        assert!((css_dual_r.width() - 493.5).abs() < 0.05);
        let (dual_l, dual_r) = layout.actionset_dual_button_rects(188.0 * s);
        assert!((dual_l.width() - 493.5 * s).abs() < 1.5);
        assert!((dual_r.left() - dual_l.right() - 20.0 * s).abs() < 0.1);
        assert!((dual_r.width() - 493.5 * s).abs() < 1.5);

        // Render and verify focus inversion (#FFFFFF + #23262E + shadow) & unbound/disabled states
        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        let mut out = ctx.run_ui(
            egui::RawInput { screen_rect: Some(screen), ..Default::default() },
            |ui| {
                let p = ui.painter();
                paint_editor_shell(
                    p, &layout, "TUNIC Controller Settings",
                    ConfiguratorNavTab::Buttons, true,
                    ["Buttons", "D-Pad", "Triggers", "Joysticks", "Trackpads", "Gyro", "Virtual Menus", "Action Sets"],
                    paint::GlyphFamily::Xbox,
                );
                paint_editor_page_title(p, &layout, "Buttons", true, false);
                let y = paint_editor_section_heading(p, &layout, layout.first_content_y(), "Face Buttons");
                paint_binding_row_card(
                    p, layout.card_rect(y, EDITOR_CARD_H_CSS), s, true,
                    Some(glyphs::SteamGlyph::FaceConfirm), paint::GlyphFamily::Xbox,
                    "A Button", "Jump", false,
                    ControlVisualState::Focused, ControlVisualState::Normal,
                );
                paint_binding_row_card(
                    p, layout.card_rect(y + (EDITOR_CARD_H_CSS + EDITOR_CARD_GAP_CSS) * s, EDITOR_CARD_H_CSS), s, false,
                    Some(glyphs::SteamGlyph::Lt), paint::GlyphFamily::Xbox,
                    "Full Pull", "Add Command", false,
                    ControlVisualState::Unbound, ControlVisualState::Disabled,
                );
                paint_standalone_dropdown_row(
                    p, layout.card_rect(y + 2.0 * (EDITOR_CARD_H_CSS + EDITOR_CARD_GAP_CSS) * s, EDITOR_CARD_H_CSS), s, false,
                    "Behavior", "None", ControlVisualState::Normal,
                );
                paint_inline_action_row(
                    p, layout.card_rect(y + 3.0 * (EDITOR_CARD_H_CSS + EDITOR_CARD_GAP_CSS) * s, EDITOR_CARD_H_CSS), s, false,
                    "Gyro Calibration", "Calibrate", ControlVisualState::Normal,
                );
                paint_actionset_dual_buttons(
                    p, &layout, y + 4.0 * (EDITOR_CARD_H_CSS + EDITOR_CARD_GAP_CSS) * s,
                    "Add Action Set", ControlVisualState::Normal,
                    "Global Action Set Options", ControlVisualState::Normal,
                );
            },
        );
        textures.finish(&mut out);
        let has_fill = |c: Color32| {
            out.shapes.iter().any(|shape| matches!(&shape.shape, Shape::Rect(r) if r.fill == c))
        };
        assert!(has_fill(SpPalette::PROPERTIES_NAV_BG), "rail #2B2D33");
        assert!(has_fill(SpPalette::PROPERTIES_CONTENT_BG), "pane #1A1C21");
        assert!(has_fill(SpPalette::BLUE_8), "active rail bar #1A9FFF");
        assert!(has_fill(CARD_FOCUSED_BG), "focused card #383A41");
        assert!(has_fill(CARD_IDLE_BG), "idle card #23262E");
        assert!(has_fill(CONTROL_FOCUSED_BG), "focused button #FFFFFF");
        assert!(has_fill(CONTROL_FOCUS_SHADOW), "focused button shadow");
        assert!(has_fill(CONTROL_UNBOUND_BG), "unbound button opacity 0.50");
        assert!(has_fill(CONTROL_DISABLED_BG), "disabled gear #131418 @ 0.40");
    }

    #[test]
    fn tb1d3_choose_config_pills_match_r64_h34_and_card_spacing() {
        let screen = steamos_1080p_screen();
        let s = super::super::STEAMOS_CONTROLLER_DPR;
        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        let cards = [
            ChooseConfigCard {
                title: "Official Layout",
                subtitle: "Recommended gamepad layout",
                author: Some("Developer"),
                selected: true,
                focused: false,
            },
            ChooseConfigCard {
                title: "Community Gyro Aim",
                subtitle: "Flick stick + gyro",
                author: Some("Player"),
                selected: false,
                focused: true,
            },
        ];
        let mut captured_layout = None;
        let mut out = ctx.run_ui(
            egui::RawInput { screen_rect: Some(screen), ..Default::default() },
            |ui| {
                captured_layout = Some(paint_choose_config_page(
                    ui.painter(),
                    screen,
                    s,
                    "Load New Layout",
                    &["Templates", "Community Layouts", "Search"],
                    0,
                    None,
                    paint::GlyphFamily::PlayStation,
                    "Templates",
                    &cards,
                    "No layouts found",
                ));
            },
        );
        textures.finish(&mut out);
        let layout = captured_layout.expect("choose config layout");
        assert_eq!(layout.pill_rects.len(), 3);
        assert!((layout.pill_rects[0].top() - 52.0 * s).abs() < 0.2);
        assert!((layout.pill_rects[0].height() - 34.0 * s).abs() < 0.2);
        assert!((layout.pill_rects[1].left() - layout.pill_rects[0].right() - 2.0 * s).abs() < 0.2);
        assert!((layout.lb_rect.width() - 32.0 * s).abs() < 0.2);
        assert!((layout.rb_rect.width() - 32.0 * s).abs() < 0.2);
        assert!((layout.content_w - 564.0 * s).abs() < 0.5);

        // Verify r=64 CSS capsule corner radius on the active pill
        let active_pill = out.shapes.iter().find_map(|shape| match &shape.shape {
            Shape::Rect(r) if r.fill == CONTROL_IDLE_BG && (r.rect.height() - 34.0 * s).abs() < 1.0 => Some(r),
            _ => None,
        }).expect("active chooseconfig pill");
        assert_eq!(active_pill.corner_radius, primitives::corner_radius(64.0 * s));

        // Verify selected card uses #3D4450 and focused card uses #FFFFFF
        assert!(out.shapes.iter().any(|sh| matches!(&sh.shape, Shape::Rect(r) if r.fill == SUMMARY_FOCUS_BG)));
        assert!(out.shapes.iter().any(|sh| matches!(&sh.shape, Shape::Rect(r) if r.fill == SpPalette::FOCUS_BG)));
    }

    #[test]
    fn w40_summary_flow_measures_the_wrapped_header_and_trackpad_before_bottom_columns() {
        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(980.0, 400.0));
        let title = format!("{} END", "long title e\u{301} ".repeat(50));
        let label = "paired keycap and command e\u{301} ".repeat(200);
        let rows = [SummaryCalloutRow {
            label: &label, glyph: ConfiguratorIcon::TrackpadClickLeft, secondary_glyph: None,
            focused: false, tall: false,
        }; 6];
        let trackpads = [
            SummaryCalloutGroup { heading: "Left trackpad", mode_label: None, rows: &rows },
            SummaryCalloutGroup { heading: "Right trackpad", mode_label: None, rows: &[] },
        ];
        let bottom = [SummaryCalloutGroup { heading: "Tail", mode_label: Some("Final action"), rows: &[] }];
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            for scale in [1.0, 1.25, 1.42, 1.5] {
                let layout = paint_summary_flow(ui.painter(), screen, scale, SummaryDeviceKind::SteamDeck,
                    Some(&title), paint::GlyphFamily::SteamDeck, &[], &[], &bottom,
                    Some(SummaryFlow { clip: screen, right_header_space: 42.0 * scale, trackpads: Some(trackpads) }));
                assert!(layout.header.height() > HEADER_HEIGHT_CSS * scale);
                assert!(layout.bottom_y > layout.side_bottom[0]);
                assert!(layout.content_bottom > layout.bottom_y && layout.content_bottom > screen.bottom());
                assert!(layout.stage_scale > screen.height() / SUMMARY_STAGE_H_CSS);
            }
        });
        textures.finish(&mut out);
    }

    #[test]
    fn w40_summary_touch_drag_changes_only_the_armed_body() {
        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(820.0, 320.0));
        let body = Rect::from_min_size(pos2(10.0, 10.0), vec2(800.0, 240.0));
        let finger = pos2(250.0, 150.0);
        let mut run = |events, armed| {
            let mut dy = 0.0;
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), events, ..Default::default() }, |ui| {
                dy = summary_scroll_drag(ui, egui::Id::new("w40 long summary scroll"), body, armed);
            });
            textures.finish(&mut out);
            dy
        };
        let button = |pos, pressed| egui::Event::PointerButton {
            pos, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE,
        };
        assert_eq!(run(vec![egui::Event::PointerMoved(finger)], true), 0.0);
        assert_eq!(run(vec![button(finger, true)], true), 0.0);
        let moved = finger - vec2(0.0, 64.0);
        assert!(run(vec![egui::Event::PointerMoved(moved)], true) < 0.0);
        assert_eq!(run(vec![button(moved, false)], false), 0.0);
    }

    #[test]
    fn w39_summary_wraps_long_action_labels_without_overlapping_keys_or_next_rows() {
        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        for (width, height, scale) in [(1920.0, 1080.0, 1.0), (1280.0, 720.0, 1.25),
            (960.0, 540.0, 1.5), (852.0, 480.0, 852.0 / REF_VIEWPORT_W_CSS)]
        {
            let view = Rect::from_min_size(Pos2::ZERO, vec2(width, height));
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(view), ..Default::default() }, |ui| {
                let p = ui.painter();
                let device = SummaryDeviceKind::SteamDeck;
                let f = paint::GlyphFamily::SteamDeck;
                let layout = SummaryLayout::compute(view, scale);
                let s = layout.stage_scale;
                let label = "冲刺冲刺冲刺冲刺冲刺 / First long command / Second long command / Last command";
                let row = SummaryCalloutRow { label, glyph: ConfiguratorIcon::Glyph(glyphs::SteamGlyph::Lt),
                    secondary_glyph: Some(ConfiguratorIcon::TriggerSoftLeft), focused: false, tall: true };
                for left in [true, false] {
                    let rect = layout.side_row_rect(left, 79.0, true);
                    let (x0, x1) = summary_side_text_lane(rect, row, left, s);
                    assert!(rect.left() < x0 && x0 < x1 && x1 < rect.right());
                    let galley = summary_text(p, label, x1 - x0, 10.0 * s, summary_row_ink(row));
                    assert_eq!(galley.job.text, label);
                    assert!(galley.rows.len() > 1 && !galley.elided);
                    let measured = summary_side_row_height(p, rect, row, left, s);
                    let cy = summary_text_y(rect.top(), rect.top() + 14.7 * s, galley.size().y, s);
                    assert!(cy - galley.size().y * 0.5 >= rect.top());
                    assert!(cy + galley.size().y * 0.5 <= rect.top() + measured + 0.01);
                }
                let rows = [row];
                let groups = [SummaryCalloutGroup { heading: "Right stick", mode_label: None, rows: &rows }];
                paint_summary_page(p, view, scale, device, None, f, &rows, &rows, &groups);
            });
            textures.finish(&mut out);
        }
    }

    #[test]
    fn w45_compact_editor_rail_help_and_long_current_chord_caption_stay_in_own_slots() {
        let screen=Rect::from_min_size(pos2(7.0,9.0),vec2(720.0,480.0));
        let layout=EditorShellLayout::compute(screen,1.5);
        let tabs=ConfiguratorNavTab::ALL.map(|tab|layout.rail_tab_rect(tab));
        let footer_top=screen.bottom()-FOOTER_HEIGHT_CSS*1.5;
        for (i,tab) in tabs.iter().enumerate(){
            assert!(tab.is_positive()&&layout.rail.expand(0.05).contains_rect(*tab));
            assert!(tab.bottom()<=footer_top+0.05);
            assert!(tab.height()>=paint::MIN_HIT_TARGET_PX-0.05);
            assert!(tabs[i+1..].iter().all(|other|!tab.intersect(*other).is_positive()));
        }
        assert!(layout.help_btn_rect.width()>=paint::MIN_HIT_TARGET_PX);
        assert!(layout.help_btn_rect.height()>=paint::MIN_HIT_TARGET_PX);
        assert!(layout.help_btn_rect.bottom()<=layout.first_content_y());
        let chord="Synthetic Ctrl + Shift + F12 / Alt + Meta + F10 with a distinctive suffix ".repeat(3);
        let ctx=egui::Context::default();
        let mut textures = FrameTextures::default();
        let mut bottom=0.0;
        let mut out=ctx.run_ui(egui::RawInput{screen_rect:Some(screen),..Default::default()},|ui|{
            bottom=paint_editor_section_heading(ui.painter(),&layout,layout.first_content_y(),&chord);
        });
        textures.finish(&mut out);
        assert!(bottom-layout.first_content_y()>EDITOR_SECTION_HEADING_H_CSS*1.5);
        assert!(out.shapes.iter().any(|s|matches!(&s.shape,egui::Shape::Text(t) if t.galley.text()==chord && !t.galley.elided)));
        let mut out=ctx.run_ui(egui::RawInput{screen_rect:Some(screen),..Default::default()},|ui|{
            let base=layout.card_rect(layout.first_content_y(),EDITOR_CARD_H_CSS);
            let h=actionset_card_height(ui.painter(),base,1.5,&chord);
            assert!(h>base.height());
            let card=Rect::from_min_size(base.min,vec2(base.width(),h));
            let controls=paint_actionset_row_card(ui.painter(),card,1.5,false,&chord,ControlVisualState::Normal);
            assert!(card.contains_rect(controls.gear_btn));
            assert!(controls.gear_btn.bottom()<card.bottom());
        });
        textures.finish(&mut out);
        assert!(out.shapes.iter().any(|shape|matches!(&shape.shape,egui::Shape::Text(t)
            if t.galley.text()==chord && !t.galley.elided)));
    }

    #[test]
    fn w52_action_set_status_envelope_keeps_gear_and_long_label_in_same_card() {
        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        let name = "SyntheticActionSet".repeat(8);
        let active = format!("Current active runtime action set: {name}");
        let saved = format!("Saved: {name}");
        let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
            for s in [1.0, 1.25, 1.42, 1.5] {
                for width in [1007.0 * s, 180.0, 118.0] {
                    let base = Rect::from_min_size(pos2(2.0, 3.0), vec2(width, 64.0 * s));
                    let h = actionset_card_height_variants(ui.painter(), base, s, &[&name, &active, &saved]);
                    assert!(h >= actionset_card_height(ui.painter(), base, s, &active));
                    assert!(h >= actionset_card_height(ui.painter(), base, s, &saved));
                    let card = Rect::from_min_size(base.min, vec2(width, h));
                    let geometry = BindingRowControlLayout::compute(card, s);
                    let (_, lane) = actionset_label_layout(card, s, geometry.gear_btn);
                    assert!(lane.is_positive() && card.contains_rect(lane));
                    assert!(lane.right() <= geometry.gear_btn.left());
                    for label in [&name, &active, &saved] {
                        let g = actionset_label_galley(ui.painter(), label, s, Color32::WHITE, lane.width());
                        assert_eq!(g.text(), label.as_str());
                        assert!(!g.elided && g.size().y <= lane.height());
                        let painted = paint_actionset_row_card(ui.painter(), card, s, true, label, ControlVisualState::Focused);
                        assert_eq!(painted.gear_btn, geometry.gear_btn);
                    }
                }
            }
        });
        textures.finish(&mut out);
    }

    #[test]
    fn tb1d3_summary_side_trackpad_group_xbox_preview_and_actionset_row_paint_cleanly() {
        let screen = steamos_1080p_screen();
        let s = super::super::STEAMOS_CONTROLLER_DPR;
        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        let pad_rows = [
            SummaryCalloutRow {
                label: "D-Pad Up",
                glyph: ConfiguratorIcon::DpadUp,
                secondary_glyph: None,
                focused: false,
                tall: false,
            },
            SummaryCalloutRow {
                label: "D-Pad Down",
                glyph: ConfiguratorIcon::DpadDown,
                secondary_glyph: None,
                focused: false,
                tall: false,
            },
        ];
        let mut out = ctx.run_ui(
            egui::RawInput { screen_rect: Some(screen), ..Default::default() },
            |ui| {
                let p = ui.painter();
                let layout = paint_summary_page(
                    p,
                    screen,
                    s,
                    SummaryDeviceKind::Xbox,
                    Some("TUNIC Controller Settings"),
                    paint::GlyphFamily::Xbox,
                    &pad_rows[..1],
                    &pad_rows[1..],
                    &[SummaryCalloutGroup {
                        heading: "Face Buttons",
                        mode_label: None,
                        rows: &[SummaryCalloutRow {
                            label: "A Button",
                            glyph: ConfiguratorIcon::Glyph(glyphs::SteamGlyph::FaceConfirm),
                            secondary_glyph: None,
                            focused: false,
                            tall: false,
                        }],
                    }],
                );
                let side = paint_summary_side_group(
                    p,
                    &layout,
                    true,
                    191.5,
                    SummaryCalloutGroup {
                        heading: "Left Trackpad",
                        mode_label: Some("As Joystick"),
                        rows: &pad_rows,
                    },
                    true,
                    paint::GlyphFamily::SteamDeck,
                );
                assert!((side.width() - SUMMARY_ROW_W_CSS * layout.stage_scale).abs() < 0.5);

                let ed = EditorShellLayout::compute(screen, s);
                let as_card = ed.card_rect(104.0 * s, EDITOR_CARD_H_CSS);
                let ctrl = paint_actionset_row_card(p, as_card, s, false, "Default", ControlVisualState::Normal);
                assert!((ctrl.gear_btn.width() - 40.0 * s).abs() < 0.05);
            },
        );
        textures.finish(&mut out);
        // Xbox face confirm glyph renders with PLAY_GREEN in Preview mode (dynamic GlyphFamily)
        assert!(out.shapes.iter().any(|sh| match &sh.shape {
            Shape::Circle(c) => c.fill == SpPalette::PLAY_GREEN,
            Shape::Rect(r) => r.fill == SpPalette::PLAY_GREEN,
            _ => false,
        }));
    }


    #[test]
    fn m43q_compact_editor_footer_draws_localized_prompts_in_disjoint_lanes() {
        let ctx = egui::Context::default();
        let mut fonts = egui::FontDefinitions::default();
        let mut fallback = fonts.families[&egui::FontFamily::Proportional].clone();
        fonts.font_data.insert("footer-inter-bold".into(), egui::FontData::from_static(
            include_bytes!("../../../../../crates/ui/assets/fonts/Inter-Bold.ttf"),
        ).into());
        fallback.insert(0, "footer-inter-bold".into());
        fonts.families.insert(w::font_bold(12.0).family, fallback);
        ctx.set_fonts(fonts);
        let mut textures = FrameTextures::default();
        for (labels, family) in [
            (["手柄配置与操作集菜单", "选择当前控制器操作集", "返回"], paint::GlyphFamily::SteamDeck),
            (["Меню конфигурации контроллера", "Выбрать активный набор действий", "Назад"], paint::GlyphFamily::Xbox),
            (["Menu", "Select", "Back"], paint::GlyphFamily::Keyboard),
        ] {
            for scale in [1.0, 1.25, 1.5] {
                for width in [330.0, 430.0, 1000.0, 1353.5] {
                    let v = Rect::from_min_size(pos2(150.0, 40.0), vec2(width, 180.0));
                    let bar = Rect::from_min_max(pos2(v.left(), v.bottom() - FOOTER_HEIGHT_CSS * scale), v.max);
                    let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
                        paint_editor_footer_bar(ui.painter(), v, scale, family, labels[0], &[
                            (glyphs::SteamGlyph::FaceConfirm, labels[1]),
                            (glyphs::SteamGlyph::FaceBack, labels[2]),
                        ]);
                    });
                    textures.finish(&mut out);
                    let lanes = labels.map(|label| {
                        let text = label.to_uppercase();
                        let [shape] = out.shapes.iter().filter(|shape| matches!(&shape.shape,
                            Shape::Text(t) if t.galley.text() == text)).collect::<Vec<_>>()[..]
                            else { panic!("expected exactly one painted footer label {text:?}"); };
                        let Shape::Text(t) = &shape.shape else { unreachable!() };
                        let visible = t.galley.rect.translate(t.pos.to_vec2()).intersect(shape.clip_rect);
                        assert!(visible.is_positive() && bar.expand(0.01).contains_rect(visible),
                            "label outside footer, {text:?} at {width} / {scale}: {visible:?}");
                        assert!(t.galley.rows[0].glyphs.len() >= 2, "lost readable label {text:?}");
                        if width == 1353.5 {
                            assert!(!t.galley.elided, "reference-width footer at {scale} should not shorten {text:?}");
                        }
                        visible
                    });
                    assert!(lanes[0].right() < lanes[1].left() && lanes[1].right() < lanes[2].left(),
                        "footer labels overlap at {width} / {scale}: {lanes:?}");
                }
            }
        }
    }

    #[test]
    fn w91_b6_footer_preserves_dynamic_controller_glyph_families_and_exact_1430px_card_width() {
        let screen = steamos_1080p_screen();
        let s = super::super::STEAMOS_CONTROLLER_DPR;
        let ed = EditorShellLayout::compute(screen, s);
        // Exact 1080p @ 1.42x: rail = 384.0px, card = 438.0..1868.0 (1430.0px wide)
        assert!((ed.content_x - (ed.rail.right() + 38.0 * s)).abs() < 0.1);
        assert!((ed.card_w - 1007.0 * s).abs() < 0.2, "got {}", ed.card_w);

        let prompts = [
            (glyphs::SteamGlyph::FaceConfirm, "Select"),
            (glyphs::SteamGlyph::FaceBack, "Back"),
        ];
        // Verify Xbox emits colored green/red face circles whereas Keyboard emits Tab/Enter/Esc keycaps (never STEAM pill)
        for family in [paint::GlyphFamily::Xbox, paint::GlyphFamily::SteamDeck, paint::GlyphFamily::PlayStation, paint::GlyphFamily::Keyboard] {
            let ctx = egui::Context::default();
            let mut textures = FrameTextures::default();
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                paint_editor_footer_bar(ui.painter(), screen, s, family, "Menu", &prompts);
            });
            textures.finish(&mut out);
            let texts: Vec<_> = out.shapes.iter().filter_map(|sh| match &sh.shape {
                Shape::Text(t) => Some(t.galley.text().to_owned()),
                _ => None,
            }).collect();
            assert!(!texts.iter().any(|t| t == "STEAM"), "footer must never hardcode STEAM pill for {family:?}");
            if family == paint::GlyphFamily::Xbox {
                assert!(out.shapes.iter().any(|sh| matches!(&sh.shape, Shape::Circle(c) if c.fill == SpPalette::PLAY_GREEN)));
                assert!(out.shapes.iter().any(|sh| matches!(&sh.shape, Shape::Circle(c) if c.fill == SpPalette::DANGER)));
            }
            if family == paint::GlyphFamily::Keyboard {
                assert!(texts.iter().any(|t| t == "Tab"), "keyboard footer must show Tab keycap");
            }
        }
    }

    #[test]
    fn tb1d3_configurator_12page_lane_c_verify() {
        use egui::epaint::{ClippedPrimitive, Primitive, Vertex, WHITE_UV};
        use egui::{FontData, FontDefinitions, FontFamily};

        const W: usize = 1920;
        const H: usize = 1080;
        const DPR: f32 = super::super::STEAMOS_CONTROLLER_DPR;

        struct Atlas {
            w: usize,
            h: usize,
            rgba: Vec<u8>,
        }
        impl Atlas {
            fn from_image(image: Option<&egui::ColorImage>) -> Self {
                let Some(image) = image else {
                    return Self { w: 0, h: 0, rgba: Vec::new() };
                };
                Self {
                    w: image.size[0],
                    h: image.size[1],
                    rgba: image.pixels.iter().flat_map(|p| p.to_array()).collect(),
                }
            }
            fn sample(&self, uv: Pos2) -> [f64; 4] {
                if self.w == 0 || self.h == 0 {
                    return [255.0; 4];
                }
                let fx = (f64::from(uv.x) * self.w as f64 - 0.5).clamp(0.0, (self.w - 1) as f64);
                let fy = (f64::from(uv.y) * self.h as f64 - 0.5).clamp(0.0, (self.h - 1) as f64);
                let x0 = fx.floor() as usize;
                let y0 = fy.floor() as usize;
                let x1 = (x0 + 1).min(self.w - 1);
                let y1 = (y0 + 1).min(self.h - 1);
                let (tx, ty) = (fx - x0 as f64, fy - y0 as f64);
                let px = |x, y| {
                    let i = (y * self.w + x) * 4;
                    [
                        f64::from(self.rgba[i]),
                        f64::from(self.rgba[i + 1]),
                        f64::from(self.rgba[i + 2]),
                        f64::from(self.rgba[i + 3]),
                    ]
                };
                let (c00, c10, c01, c11) = (px(x0, y0), px(x1, y0), px(x0, y1), px(x1, y1));
                let mut out = [0.0; 4];
                for ch in 0..4 {
                    out[ch] = (c00[ch] * (1.0 - tx) + c10[ch] * tx) * (1.0 - ty)
                        + (c01[ch] * (1.0 - tx) + c11[ch] * tx) * ty;
                }
                out
            }
        }
        fn edge(a: Pos2, b: Pos2, x: f64, y: f64) -> f64 {
            (f64::from(b.x) - f64::from(a.x)) * (y - f64::from(a.y))
                - (f64::from(b.y) - f64::from(a.y)) * (x - f64::from(a.x))
        }
        fn inside(w: f64, a: Pos2, b: Pos2) -> bool {
            w > 0.0 || (w == 0.0 && (b.y < a.y || (b.y == a.y && b.x > a.x)))
        }
        fn rasterize(rgba: &mut [u8], primitives: &[ClippedPrimitive], atlas: &Atlas, dpr: f32) {
            let screen = Rect::from_min_max(Pos2::ZERO, pos2(W as f32, H as f32));
            for ClippedPrimitive { clip_rect, primitive } in primitives {
                let Primitive::Mesh(mesh) = primitive else { continue };
                let to_px = |p: Pos2| pos2(p.x * dpr, p.y * dpr);
                let clip = Rect::from_min_max(to_px(clip_rect.min), to_px(clip_rect.max)).intersect(screen);
                if !clip.is_positive() {
                    continue;
                }
                for tri in mesh.triangles() {
                    let mut v: [Vertex; 3] = tri.map(|i| {
                        let mut vx = mesh.vertices[i as usize];
                        vx.pos = to_px(vx.pos);
                        vx
                    });
                    let mut area = edge(v[0].pos, v[1].pos, f64::from(v[2].pos.x), f64::from(v[2].pos.y));
                    if area == 0.0 {
                        continue;
                    }
                    if area < 0.0 {
                        v.swap(1, 2);
                        area = -area;
                    }
                    let [a, b, c] = v.map(|vx| vx.pos);
                    let min_x = clip.min.x.max(a.x.min(b.x).min(c.x));
                    let max_x = clip.max.x.min(a.x.max(b.x).max(c.x));
                    let min_y = clip.min.y.max(a.y.min(b.y).min(c.y));
                    let max_y = clip.max.y.min(a.y.max(b.y).max(c.y));
                    let lo = |coord: f32| ((f64::from(coord) - 0.5).ceil().max(0.0)) as usize;
                    let colors = v.map(|vx| vx.color.to_array().map(f64::from));
                    let uv = v.map(|vx| vx.uv);
                    let untextured = uv.iter().all(|p| *p == WHITE_UV);
                    for py in lo(min_y)..lo(max_y).min(H) {
                        let y = py as f64 + 0.5;
                        for px in lo(min_x)..lo(max_x).min(W) {
                            let x = px as f64 + 0.5;
                            let w = [edge(b, c, x, y), edge(c, a, x, y), edge(a, b, x, y)];
                            if !inside(w[0], b, c) || !inside(w[1], c, a) || !inside(w[2], a, b) {
                                continue;
                            }
                            let wts = w.map(|val| val / area);
                            let tex = if untextured {
                                [255.0; 4]
                            } else {
                                let ux = wts[0] * f64::from(uv[0].x) + wts[1] * f64::from(uv[1].x) + wts[2] * f64::from(uv[2].x);
                                let uy = wts[0] * f64::from(uv[0].y) + wts[1] * f64::from(uv[1].y) + wts[2] * f64::from(uv[2].y);
                                atlas.sample(pos2(ux as f32, uy as f32))
                            };
                            let src = |ch: usize| {
                                (wts[0] * colors[0][ch] + wts[1] * colors[1][ch] + wts[2] * colors[2][ch])
                                    * tex[ch]
                                    / 255.0
                            };
                            let dst_w = 1.0 - src(3) / 255.0;
                            let off = (py * W + px) * 4;
                            for ch in 0..3 {
                                rgba[off + ch] = (src(ch) + dst_w * f64::from(rgba[off + ch])).round().clamp(0.0, 255.0) as u8;
                            }
                            rgba[off + 3] = 255;
                        }
                    }
                }
            }
        }
        fn write_ppm(path: &std::path::Path, rgba: &[u8]) {
            use std::io::Write;
            let mut f = std::fs::File::create(path).expect("create ppm");
            write!(f, "P6\n{W} {H}\n255\n").expect("ppm header");
            let mut rgb = Vec::with_capacity(W * H * 3);
            for p in rgba.chunks_exact(4) {
                rgb.extend_from_slice(&p[..3]);
            }
            f.write_all(&rgb).expect("ppm data");
        }

        // Fast CI-safe in-memory pixel verification of EditorShellLayout rail/pane boundary.
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(W as f32 / DPR, H as f32 / DPR));
        let quick_ctx = egui::Context::default();
        let mut quick_textures = FrameTextures::default();
        let mut inp = egui::RawInput { screen_rect: Some(screen), ..Default::default() };
        inp.viewports.entry(egui::ViewportId::ROOT).or_default().native_pixels_per_point = Some(DPR);
        let mut q_out = quick_ctx.run_ui(inp.clone(), |ui| {
            let ed = EditorShellLayout::compute(screen, 1.0);
            paint_editor_shell(
                ui.painter(),
                &ed,
                "Controller Settings",
                ConfiguratorNavTab::Buttons,
                true,
                ["Buttons", "D-Pad", "Triggers", "Joysticks", "Trackpads", "Gyro", "Virtual Menus", "Action Sets"],
                paint::GlyphFamily::SteamDeck,
            );
        });
        let q_atlas = quick_textures.with_frame(&mut q_out, |frame, _| {
            Atlas::from_image(frame.image(egui::TextureId::Managed(0)))
        });
        let q_prims = quick_ctx.tessellate(q_out.shapes, q_out.pixels_per_point);
        let mut q_rgba = vec![14u8; W * H * 4];
        for p in q_rgba.chunks_exact_mut(4) {
            p[3] = 255;
        }
        rasterize(&mut q_rgba, &q_prims, &q_atlas, DPR);
        let qpx = |x: usize, y: usize| [q_rgba[(y * W + x) * 4], q_rgba[(y * W + x) * 4 + 1], q_rgba[(y * W + x) * 4 + 2]];
        assert_eq!(qpx(200, 540), [43, 45, 51]);
        assert_eq!(qpx(960, 540), [26, 28, 33]);

        // Optional Lane C 12-page visual parity dump when AURORA_CONTROLLER_VERIFY_OUT_DIR is set.
        let Ok(out_dir) = std::env::var("AURORA_CONTROLLER_VERIFY_OUT_DIR") else {
            return;
        };
        let out_dir = std::path::PathBuf::from(out_dir);
        std::fs::create_dir_all(&out_dir).expect("create controller verify dir");

        let mut defs = FontDefinitions::default();
        for (key, path, idx) in [
            ("inter-reg", concat!(env!("CARGO_MANIFEST_DIR"), "/../../crates/ui/assets/fonts/Inter-Regular.ttf"), 0u32),
            ("inter-med", concat!(env!("CARGO_MANIFEST_DIR"), "/../../crates/ui/assets/fonts/Inter-Medium.ttf"), 0u32),
            ("inter-semi", concat!(env!("CARGO_MANIFEST_DIR"), "/../../crates/ui/assets/fonts/Inter-SemiBold.ttf"), 0u32),
            ("inter-bold", concat!(env!("CARGO_MANIFEST_DIR"), "/../../crates/ui/assets/fonts/Inter-Bold.ttf"), 0u32),
            ("icons", concat!(env!("CARGO_MANIFEST_DIR"), "/../../crates/ui/assets/Phosphor.ttf"), 0u32),
            ("cjk-reg", r"D:\Aurora-Tools\win-ui-fixture\fonts\NotoSansCJK-Regular.ttc", 2u32),
            ("cjk-med", r"D:\Aurora-Tools\win-ui-fixture\fonts\NotoSansCJK-Medium.ttc", 2u32),
            ("cjk-bold", r"D:\Aurora-Tools\win-ui-fixture\fonts\NotoSansCJK-Bold.ttc", 2u32),
        ] {
            if let Ok(bytes) = std::fs::read(path) {
                let mut fd = FontData::from_owned(bytes);
                fd.index = idx;
                defs.font_data.insert(key.to_owned(), fd.into());
            }
        }
        let has_cjk = defs.font_data.contains_key("cjk-reg");
        let build_family = |latin: &str, cjk: &str| {
            let mut v = Vec::new();
            if defs.font_data.contains_key(latin) { v.push(latin.to_owned()); }
            if defs.font_data.contains_key("icons") { v.push("icons".to_owned()); }
            if has_cjk && defs.font_data.contains_key(cjk) { v.push(cjk.to_owned()); }
            else if has_cjk { v.push("cjk-reg".to_owned()); }
            v
        };
        defs.families.insert(FontFamily::Proportional, build_family("inter-reg", "cjk-reg"));
        defs.families.insert(FontFamily::Name("medium".into()), build_family("inter-med", "cjk-med"));
        defs.families.insert(FontFamily::Name("semibold".into()), build_family("inter-semi", "cjk-med"));
        defs.families.insert(FontFamily::Name("bold".into()), build_family("inter-bold", "cjk-bold"));

        let render_page = |name: &str, draw: &dyn Fn(&Painter, Rect)| {
            let ctx = egui::Context::default();
            let mut textures = FrameTextures::default();
            ctx.set_fonts(defs.clone());
            let mut out = ctx.run_ui(inp.clone(), |ui| draw(ui.painter(), screen));
            let atlas = textures.with_frame(&mut out, |frame, _| {
                Atlas::from_image(frame.image(egui::TextureId::Managed(0)))
            });
            let prims = ctx.tessellate(out.shapes, out.pixels_per_point);
            let mut rgba = vec![14u8; W * H * 4];
            for px in rgba.chunks_exact_mut(4) {
                px[0] = 14;
                px[1] = 20;
                px[2] = 27;
                px[3] = 255;
            }
            rasterize(&mut rgba, &prims, &atlas, DPR);
            write_ppm(&out_dir.join(format!("{name}.ppm")), &rgba);
        };

        let tabs = ["按键", "十字键", "扳机键", "摇杆", "触控板", "陀螺仪", "虚拟菜单", "操作集"];
        let header = "TUNIC 控制器设置";
        let gap = EDITOR_CARD_GAP_CSS;
        let editor_footer_prompts = [
            (glyphs::SteamGlyph::View, "预览"),
            (glyphs::SteamGlyph::FaceConfirm, "选择"),
            (glyphs::SteamGlyph::FaceBack, "返回"),
        ];
        let summary_footer_prompts = [
            (glyphs::SteamGlyph::FaceConfirm, "选择"),
            (glyphs::SteamGlyph::FaceBack, "返回"),
        ];
        let choose_footer_prompts = [
            (glyphs::SteamGlyph::FaceX, "显示所有布局"),
            (glyphs::SteamGlyph::FaceConfirm, "选择"),
            (glyphs::SteamGlyph::FaceBack, "返回"),
        ];

        // 1. Summary (Steam Deck)
        render_page("tb1d3.controller.cfg.summary", &|p, sc| {
            let left_rows = [
                SummaryCalloutRow { label: "LB 键", glyph: ConfiguratorIcon::Glyph(glyphs::SteamGlyph::Lb), secondary_glyph: None, focused: true, tall: false },
                SummaryCalloutRow { label: "", glyph: ConfiguratorIcon::Glyph(glyphs::SteamGlyph::Lt), secondary_glyph: None, focused: false, tall: true },
                SummaryCalloutRow { label: "", glyph: ConfiguratorIcon::BackPaddle("L4"), secondary_glyph: None, focused: false, tall: false },
                SummaryCalloutRow { label: "", glyph: ConfiguratorIcon::BackPaddle("L5"), secondary_glyph: None, focused: false, tall: false },
                SummaryCalloutRow { label: "选择", glyph: ConfiguratorIcon::Glyph(glyphs::SteamGlyph::View), secondary_glyph: None, focused: false, tall: false },
            ];
            let right_rows = [
                SummaryCalloutRow { label: "RB 键", glyph: ConfiguratorIcon::Glyph(glyphs::SteamGlyph::Rb), secondary_glyph: None, focused: false, tall: false },
                SummaryCalloutRow { label: "", glyph: ConfiguratorIcon::Glyph(glyphs::SteamGlyph::Rt), secondary_glyph: None, focused: false, tall: true },
                SummaryCalloutRow { label: "", glyph: ConfiguratorIcon::BackPaddle("R4"), secondary_glyph: None, focused: false, tall: false },
                SummaryCalloutRow { label: "", glyph: ConfiguratorIcon::BackPaddle("R5"), secondary_glyph: None, focused: false, tall: false },
                SummaryCalloutRow { label: "开始", glyph: ConfiguratorIcon::Glyph(glyphs::SteamGlyph::Menu), secondary_glyph: None, focused: false, tall: false },
            ];
            let dpad_rows = [
                SummaryCalloutRow { label: "十字上键", glyph: ConfiguratorIcon::DpadUp, secondary_glyph: None, focused: false, tall: false },
                SummaryCalloutRow { label: "十字下键", glyph: ConfiguratorIcon::DpadDown, secondary_glyph: None, focused: false, tall: false },
                SummaryCalloutRow { label: "十字左键", glyph: ConfiguratorIcon::DpadLeft, secondary_glyph: None, focused: false, tall: false },
                SummaryCalloutRow { label: "十字右键", glyph: ConfiguratorIcon::DpadRight, secondary_glyph: None, focused: false, tall: false },
            ];
            let lpad_rows = [
                SummaryCalloutRow { label: "十字上键", glyph: ConfiguratorIcon::TrackpadUp(true), secondary_glyph: None, focused: false, tall: false },
                SummaryCalloutRow { label: "十字下键", glyph: ConfiguratorIcon::TrackpadDown(true), secondary_glyph: None, focused: false, tall: false },
                SummaryCalloutRow { label: "十字左键", glyph: ConfiguratorIcon::TrackpadLeft(true), secondary_glyph: None, focused: false, tall: false },
                SummaryCalloutRow { label: "十字右键", glyph: ConfiguratorIcon::TrackpadRight(true), secondary_glyph: None, focused: false, tall: false },
            ];
            let lstick_rows = [
                SummaryCalloutRow { label: "左摇杆点击", glyph: ConfiguratorIcon::Glyph(glyphs::SteamGlyph::L3), secondary_glyph: None, focused: false, tall: false },
            ];
            let rstick_rows = [
                SummaryCalloutRow { label: "右摇杆点击", glyph: ConfiguratorIcon::Glyph(glyphs::SteamGlyph::R3), secondary_glyph: None, focused: false, tall: false },
            ];
            let rpad_rows = [
                SummaryCalloutRow { label: "右摇杆点击", glyph: ConfiguratorIcon::TrackpadClickRight, secondary_glyph: None, focused: false, tall: false },
            ];
            let face_rows = [
                SummaryCalloutRow { label: "A 键", glyph: ConfiguratorIcon::Glyph(glyphs::SteamGlyph::FaceConfirm), secondary_glyph: None, focused: false, tall: false },
                SummaryCalloutRow { label: "B 键", glyph: ConfiguratorIcon::Glyph(glyphs::SteamGlyph::FaceBack), secondary_glyph: None, focused: false, tall: false },
                SummaryCalloutRow { label: "X 键", glyph: ConfiguratorIcon::Glyph(glyphs::SteamGlyph::FaceX), secondary_glyph: None, focused: false, tall: false },
                SummaryCalloutRow { label: "Y 键", glyph: ConfiguratorIcon::Glyph(glyphs::SteamGlyph::FaceY), secondary_glyph: None, focused: false, tall: false },
            ];
            let bottom = [
                SummaryCalloutGroup { heading: "十字键", mode_label: None, rows: &dpad_rows },
                SummaryCalloutGroup { heading: "左摇杆", mode_label: Some("摇杆"), rows: &lstick_rows },
                SummaryCalloutGroup { heading: "陀螺仪", mode_label: None, rows: &[] },
                SummaryCalloutGroup { heading: "右摇杆", mode_label: Some("摇杆"), rows: &rstick_rows },
                SummaryCalloutGroup { heading: "正面按键", mode_label: None, rows: &face_rows },
            ];
            let layout = paint_summary_page(
                p, sc, 1.0, SummaryDeviceKind::SteamDeck, None,
                paint::GlyphFamily::SteamDeck, &left_rows, &right_rows, &bottom,
            );
            paint_summary_side_group(
                p, &layout, true, 191.5,
                SummaryCalloutGroup { heading: "左触控板", mode_label: None, rows: &lpad_rows },
                false, paint::GlyphFamily::SteamDeck,
            );
            paint_summary_side_group(
                p, &layout, false, 209.0,
                SummaryCalloutGroup { heading: "右触控板", mode_label: Some("作摇杆用"), rows: &rpad_rows },
                false, paint::GlyphFamily::SteamDeck,
            );
            paint_controller_footer_bar(p, sc, 1.0, paint::GlyphFamily::SteamDeck, "菜单", &summary_footer_prompts);
        });

        // 2. Preview (Xbox)
        render_page("tb1d3.controller.cfg.preview", &|p, sc| {
            let left_rows = [
                SummaryCalloutRow { label: "LB 键", glyph: ConfiguratorIcon::Glyph(glyphs::SteamGlyph::Lb), secondary_glyph: None, focused: true, tall: false },
                SummaryCalloutRow { label: "LT 键", glyph: ConfiguratorIcon::Glyph(glyphs::SteamGlyph::Lt), secondary_glyph: Some(ConfiguratorIcon::TriggerSoftLeft), focused: false, tall: true },
                SummaryCalloutRow { label: "选择", glyph: ConfiguratorIcon::Glyph(glyphs::SteamGlyph::View), secondary_glyph: None, focused: false, tall: false },
            ];
            let right_rows = [
                SummaryCalloutRow { label: "RB 键", glyph: ConfiguratorIcon::Glyph(glyphs::SteamGlyph::Rb), secondary_glyph: None, focused: false, tall: false },
                SummaryCalloutRow { label: "RT 键", glyph: ConfiguratorIcon::Glyph(glyphs::SteamGlyph::Rt), secondary_glyph: Some(ConfiguratorIcon::TriggerSoftRight), focused: false, tall: true },
                SummaryCalloutRow { label: "开始", glyph: ConfiguratorIcon::Glyph(glyphs::SteamGlyph::Menu), secondary_glyph: None, focused: false, tall: false },
            ];
            let dpad_rows = [
                SummaryCalloutRow { label: "十字上键", glyph: ConfiguratorIcon::DpadUp, secondary_glyph: None, focused: false, tall: false },
                SummaryCalloutRow { label: "十字下键", glyph: ConfiguratorIcon::DpadDown, secondary_glyph: None, focused: false, tall: false },
                SummaryCalloutRow { label: "十字左键", glyph: ConfiguratorIcon::DpadLeft, secondary_glyph: None, focused: false, tall: false },
                SummaryCalloutRow { label: "十字右键", glyph: ConfiguratorIcon::DpadRight, secondary_glyph: None, focused: false, tall: false },
            ];
            let lstick_rows = [
                SummaryCalloutRow { label: "左摇杆点击", glyph: ConfiguratorIcon::Glyph(glyphs::SteamGlyph::L3), secondary_glyph: None, focused: false, tall: false },
            ];
            let rstick_rows = [
                SummaryCalloutRow { label: "右摇杆点击", glyph: ConfiguratorIcon::Glyph(glyphs::SteamGlyph::R3), secondary_glyph: None, focused: false, tall: false },
            ];
            let face_rows = [
                SummaryCalloutRow { label: "A 键", glyph: ConfiguratorIcon::Glyph(glyphs::SteamGlyph::FaceConfirm), secondary_glyph: None, focused: false, tall: false },
                SummaryCalloutRow { label: "B 键", glyph: ConfiguratorIcon::Glyph(glyphs::SteamGlyph::FaceBack), secondary_glyph: None, focused: false, tall: false },
                SummaryCalloutRow { label: "X 键", glyph: ConfiguratorIcon::Glyph(glyphs::SteamGlyph::FaceX), secondary_glyph: None, focused: false, tall: false },
                SummaryCalloutRow { label: "Y 键", glyph: ConfiguratorIcon::Glyph(glyphs::SteamGlyph::FaceY), secondary_glyph: None, focused: false, tall: false },
            ];
            let bottom = [
                SummaryCalloutGroup { heading: "左摇杆", mode_label: Some("摇杆"), rows: &lstick_rows },
                SummaryCalloutGroup { heading: "十字键", mode_label: None, rows: &dpad_rows },
                SummaryCalloutGroup { heading: "右摇杆", mode_label: Some("摇杆"), rows: &rstick_rows },
                SummaryCalloutGroup { heading: "正面按键", mode_label: None, rows: &face_rows },
            ];
            paint_summary_page(
                p, sc, 1.0, SummaryDeviceKind::Xbox, Some(header),
                paint::GlyphFamily::Xbox, &left_rows, &right_rows, &bottom,
            );
            paint_controller_footer_bar(p, sc, 1.0, paint::GlyphFamily::SteamDeck, "菜单", &summary_footer_prompts);
        });

        // 3. Buttons
        render_page("tb1d3.controller.cfg.buttons", &|p, sc| {
            let ed = EditorShellLayout::compute(sc, 1.0);
            paint_editor_shell(p, &ed, header, ConfiguratorNavTab::Buttons, true, tabs, paint::GlyphFamily::SteamDeck);
            paint_editor_page_title(p, &ed, "按键", false, false);
            let mut y = paint_editor_section_heading(p, &ed, ed.first_content_y(), "正面按键");
            paint_binding_row_card(p, ed.card_rect(y, EDITOR_CARD_H_CSS), 1.0, false, None, paint::GlyphFamily::SteamDeck, "行为", "按键板", true, ControlVisualState::Normal, ControlVisualState::Normal);
            y += EDITOR_CARD_H_CSS + gap;
            for (g, lbl) in [
                (glyphs::SteamGlyph::FaceConfirm, "A 键"),
                (glyphs::SteamGlyph::FaceBack, "B 键"),
                (glyphs::SteamGlyph::FaceX, "X 键"),
                (glyphs::SteamGlyph::FaceY, "Y 键"),
            ] {
                paint_binding_row_card(p, ed.card_rect(y, EDITOR_CARD_H_CSS), 1.0, false, Some(g), paint::GlyphFamily::SteamDeck, "", lbl, false, ControlVisualState::Normal, ControlVisualState::Normal);
                y += EDITOR_CARD_H_CSS + gap;
            }
            y += EDITOR_SECTION_TOP_GAP_CSS - gap;
            y = paint_editor_section_heading(p, &ed, y, "缓冲键") + gap;
            for (g, lbl) in [(glyphs::SteamGlyph::Lb, "LB 键"), (glyphs::SteamGlyph::Rb, "RB 键")] {
                paint_binding_row_card(p, ed.card_rect(y, EDITOR_CARD_H_CSS), 1.0, false, Some(g), paint::GlyphFamily::SteamDeck, "", lbl, false, ControlVisualState::Normal, ControlVisualState::Normal);
                y += EDITOR_CARD_H_CSS + gap;
            }
            y += EDITOR_SECTION_TOP_GAP_CSS - gap;
            let y_back = paint_editor_section_heading(p, &ed, y, "背部按键") + gap;
            paint_binding_row_card(p, ed.card_rect(y_back, EDITOR_CARD_H_CSS), 1.0, false, None, paint::GlyphFamily::SteamDeck, "", "添加指令", false, ControlVisualState::Unbound, ControlVisualState::Disabled);
            paint_editor_footer_bar(p, sc, 1.0, paint::GlyphFamily::SteamDeck, "菜单", &editor_footer_prompts);
        });

        // 4. Dpad
        render_page("tb1d3.controller.cfg.dpad", &|p, sc| {
            let ed = EditorShellLayout::compute(sc, 1.0);
            paint_editor_shell(p, &ed, header, ConfiguratorNavTab::Dpad, true, tabs, paint::GlyphFamily::SteamDeck);
            paint_editor_page_title(p, &ed, "十字键", false, false);
            let mut y = paint_editor_section_heading(p, &ed, ed.first_content_y(), "十字键");
            paint_binding_row_card(p, ed.card_rect(y, EDITOR_CARD_H_CSS), 1.0, false, None, paint::GlyphFamily::SteamDeck, "行为", "十字键", true, ControlVisualState::Normal, ControlVisualState::Normal);
            y += EDITOR_CARD_H_CSS + gap;
            for (ic, lbl) in [
                (ConfiguratorIcon::DpadUp, "十字上键"),
                (ConfiguratorIcon::DpadDown, "十字下键"),
                (ConfiguratorIcon::DpadLeft, "十字左键"),
                (ConfiguratorIcon::DpadRight, "十字右键"),
            ] {
                paint_binding_row_card_icon(p, ed.card_rect(y, EDITOR_CARD_H_CSS), 1.0, false, Some(ic), paint::GlyphFamily::SteamDeck, "", lbl, false, ControlVisualState::Normal, ControlVisualState::Normal);
                y += EDITOR_CARD_H_CSS + gap;
            }
            paint_editor_footer_bar(p, sc, 1.0, paint::GlyphFamily::SteamDeck, "菜单", &editor_footer_prompts);
        });

        // 5. Triggers
        render_page("tb1d3.controller.cfg.triggers", &|p, sc| {
            let ed = EditorShellLayout::compute(sc, 1.0);
            paint_editor_shell(p, &ed, header, ConfiguratorNavTab::Triggers, true, tabs, paint::GlyphFamily::SteamDeck);
            paint_editor_page_title(p, &ed, "扳机键", false, false);
            let mut y = ed.first_content_y();
            for (sec, full_ic, soft_ic, out_lbl) in [
                ("RT 键", ConfiguratorIcon::Glyph(glyphs::SteamGlyph::Rt), ConfiguratorIcon::TriggerSoftRight, "RT 键"),
                ("LT 键", ConfiguratorIcon::Glyph(glyphs::SteamGlyph::Lt), ConfiguratorIcon::TriggerSoftLeft, "LT 键"),
            ] {
                y = paint_editor_section_heading(p, &ed, y, sec);
                paint_binding_row_card(p, ed.card_rect(y, EDITOR_CARD_H_CSS), 1.0, false, None, paint::GlyphFamily::SteamDeck, "行为", "扳机键", true, ControlVisualState::Normal, ControlVisualState::Normal);
                y += EDITOR_CARD_H_CSS + gap;
                paint_binding_row_card_icon(p, ed.card_rect(y, EDITOR_CARD_H_CSS), 1.0, false, Some(full_ic), paint::GlyphFamily::SteamDeck, "全扣", "添加指令", false, ControlVisualState::Unbound, ControlVisualState::Disabled);
                y += EDITOR_CARD_H_CSS + gap;
                paint_binding_row_card_icon(p, ed.card_rect(y, EDITOR_CARD_H_CSS), 1.0, false, Some(soft_ic), paint::GlyphFamily::SteamDeck, "轻扣", "添加指令", false, ControlVisualState::Unbound, ControlVisualState::Disabled);
                y += EDITOR_CARD_H_CSS + gap;
                paint_standalone_dropdown_row(p, ed.card_rect(y, EDITOR_CARD_H_CSS), 1.0, false, "模拟输出扳机键", out_lbl, ControlVisualState::Normal);
                y += EDITOR_CARD_H_CSS + EDITOR_SECTION_TOP_GAP_CSS;
            }
            paint_editor_footer_bar(p, sc, 1.0, paint::GlyphFamily::SteamDeck, "菜单", &editor_footer_prompts);
        });

        // 6. Sticks
        render_page("tb1d3.controller.cfg.sticks", &|p, sc| {
            let ed = EditorShellLayout::compute(sc, 1.0);
            paint_editor_shell(p, &ed, header, ConfiguratorNavTab::Joysticks, true, tabs, paint::GlyphFamily::SteamDeck);
            paint_editor_page_title(p, &ed, "摇杆", false, false);
            let mut y = ed.first_content_y();
            for (sec, click_ic, click_lbl, touch_ic) in [
                ("右摇杆", ConfiguratorIcon::Glyph(glyphs::SteamGlyph::R3), "右摇杆点击", ConfiguratorIcon::StickTouchRight),
                ("左摇杆", ConfiguratorIcon::Glyph(glyphs::SteamGlyph::L3), "左摇杆点击", ConfiguratorIcon::StickTouchLeft),
            ] {
                y = paint_editor_section_heading(p, &ed, y, sec);
                paint_binding_row_card(p, ed.card_rect(y, EDITOR_CARD_H_CSS), 1.0, false, None, paint::GlyphFamily::SteamDeck, "行为", "摇杆", true, ControlVisualState::Normal, ControlVisualState::Normal);
                y += EDITOR_CARD_H_CSS + gap;
                paint_binding_row_card_icon(p, ed.card_rect(y, EDITOR_CARD_H_CSS), 1.0, false, Some(click_ic), paint::GlyphFamily::SteamDeck, "点击", click_lbl, false, ControlVisualState::Normal, ControlVisualState::Normal);
                y += EDITOR_CARD_H_CSS + gap;
                paint_binding_row_card_icon(p, ed.card_rect(y, EDITOR_CARD_H_CSS), 1.0, false, Some(touch_ic), paint::GlyphFamily::SteamDeck, "触摸", "添加指令", false, ControlVisualState::Unbound, ControlVisualState::Disabled);
                y += EDITOR_CARD_H_CSS + gap;
                paint_binding_row_card(p, ed.card_rect(y, EDITOR_CARD_H_CSS), 1.0, false, None, paint::GlyphFamily::SteamDeck, "外环指令", "添加指令", false, ControlVisualState::Unbound, ControlVisualState::Disabled);
                y += EDITOR_CARD_H_CSS + EDITOR_SECTION_TOP_GAP_CSS;
            }
            paint_editor_footer_bar(p, sc, 1.0, paint::GlyphFamily::SteamDeck, "菜单", &editor_footer_prompts);
        });

        // 7. Touchpads
        render_page("tb1d3.controller.cfg.touchpads", &|p, sc| {
            let ed = EditorShellLayout::compute(sc, 1.0);
            paint_editor_shell(p, &ed, header, ConfiguratorNavTab::Trackpads, true, tabs, paint::GlyphFamily::SteamDeck);
            paint_editor_page_title(p, &ed, "触控板", false, false);
            let mut y = paint_editor_section_heading(p, &ed, ed.first_content_y(), "右触控板");
            paint_binding_row_card(p, ed.card_rect(y, EDITOR_CARD_H_CSS), 1.0, false, None, paint::GlyphFamily::SteamDeck, "行为", "作摇杆用", true, ControlVisualState::Normal, ControlVisualState::Normal);
            y += EDITOR_CARD_H_CSS + gap;
            paint_binding_row_card_icon(p, ed.card_rect(y, EDITOR_CARD_H_CSS), 1.0, false, Some(ConfiguratorIcon::TrackpadClickRight), paint::GlyphFamily::SteamDeck, "点击", "右摇杆点击", false, ControlVisualState::Normal, ControlVisualState::Normal);
            y += EDITOR_CARD_H_CSS + gap;
            paint_binding_row_card_icon(p, ed.card_rect(y, EDITOR_CARD_H_CSS), 1.0, false, Some(ConfiguratorIcon::TrackpadTouchRight), paint::GlyphFamily::SteamDeck, "触摸", "添加指令", false, ControlVisualState::Unbound, ControlVisualState::Disabled);
            y += EDITOR_CARD_H_CSS + EDITOR_SECTION_TOP_GAP_CSS;
            y = paint_editor_section_heading(p, &ed, y, "左触控板");
            paint_binding_row_card(p, ed.card_rect(y, EDITOR_CARD_H_CSS), 1.0, false, None, paint::GlyphFamily::SteamDeck, "行为", "十字键", true, ControlVisualState::Normal, ControlVisualState::Normal);
            y += EDITOR_CARD_H_CSS + gap;
            for (ic, lbl) in [
                (ConfiguratorIcon::TrackpadUp(true), "十字上键"),
                (ConfiguratorIcon::TrackpadDown(true), "十字下键"),
                (ConfiguratorIcon::TrackpadLeft(true), "十字左键"),
                (ConfiguratorIcon::TrackpadRight(true), "十字右键"),
            ] {
                paint_binding_row_card_icon(p, ed.card_rect(y, EDITOR_CARD_H_CSS), 1.0, false, Some(ic), paint::GlyphFamily::SteamDeck, "", lbl, false, ControlVisualState::Normal, ControlVisualState::Normal);
                y += EDITOR_CARD_H_CSS + gap;
            }
            paint_editor_footer_bar(p, sc, 1.0, paint::GlyphFamily::SteamDeck, "菜单", &editor_footer_prompts);
        });

        // 8. Gyroscopes
        render_page("tb1d3.controller.cfg.gyroscopes", &|p, sc| {
            let ed = EditorShellLayout::compute(sc, 1.0);
            paint_editor_shell(p, &ed, header, ConfiguratorNavTab::Gyro, true, tabs, paint::GlyphFamily::SteamDeck);
            paint_editor_page_title(p, &ed, "陀螺仪", false, false);
            let mut y = paint_editor_section_heading(p, &ed, ed.first_content_y(), "陀螺仪");
            paint_standalone_dropdown_row(p, ed.card_rect(y, EDITOR_CARD_H_CSS), 1.0, false, "行为", "无", ControlVisualState::Normal);
            y += EDITOR_CARD_H_CSS + gap;
            paint_inline_action_row(p, ed.card_rect(y, EDITOR_CARD_H_CSS), 1.0, false, "陀螺仪校准", "校准", ControlVisualState::Normal);
            paint_editor_footer_bar(p, sc, 1.0, paint::GlyphFamily::SteamDeck, "菜单", &editor_footer_prompts);
        });

        // 9. VirtualMenus
        render_page("tb1d3.controller.cfg.virtualmenus", &|p, sc| {
            let ed = EditorShellLayout::compute(sc, 1.0);
            paint_editor_shell(p, &ed, header, ConfiguratorNavTab::VirtualMenus, true, tabs, paint::GlyphFamily::SteamDeck);
            paint_editor_page_title(p, &ed, "虚拟菜单", false, false);
            paint_inline_action_row(p, ed.card_rect(ed.first_content_y(), EDITOR_CARD_H_CSS), 1.0, false, "", "添加虚拟菜单", ControlVisualState::Normal);
            paint_editor_footer_bar(p, sc, 1.0, paint::GlyphFamily::SteamDeck, "菜单", &editor_footer_prompts);
        });

        // 10. ActionSets
        render_page("tb1d3.controller.cfg.actionsets", &|p, sc| {
            let ed = EditorShellLayout::compute(sc, 1.0);
            paint_editor_shell(p, &ed, header, ConfiguratorNavTab::ActionSets, true, tabs, paint::GlyphFamily::SteamDeck);
            paint_editor_page_title(p, &ed, "操作集", true, false);
            let card_y = 104.0;
            paint_actionset_row_card(p, ed.card_rect(card_y, EDITOR_CARD_H_CSS), 1.0, false, "默认", ControlVisualState::Normal);
            paint_actionset_dual_buttons(p, &ed, 188.0, "添加操作集", ControlVisualState::Normal, "全局操作集选项", ControlVisualState::Normal);
            paint_editor_footer_bar(p, sc, 1.0, paint::GlyphFamily::SteamDeck, "菜单", &editor_footer_prompts);
        });

        // 11 & 12. ChooseConfiguration & ChooseConfiguration-Community
        for name in [
            "tb1d3.controller.cfg.chooseconfiguration",
            "tb1d3.controller.cfg.chooseconfiguration-community",
        ] {
            render_page(name, &|p, sc| {
                paint_choose_config_page(
                    p, sc, 1.0, "载入新布局",
                    &["模板", "社区布局", "搜索"], 0, None,
                    paint::GlyphFamily::SteamDeck,
                    "模板", &[], "无法找到任何布局",
                );
                paint_controller_footer_bar(p, sc, 1.0, paint::GlyphFamily::SteamDeck, "菜单", &choose_footer_prompts);
            });
        }
    }

    #[test]
    fn w92_b6_configurator_icons_and_premultiplied_disabled_gear_blend_cleanly() {
        // Premultiplied disabled ink (#FFFFFF @ 40% -> rgba(102,102,102,102)) over #1D1F26 -> ~(119,121,125)
        let blended = blend_over_opaque(CONTROL_DISABLED_INK, Color32::from_rgb(0x1D, 0x1F, 0x26));
        assert_eq!(blended.a(), 255);
        assert!((i16::from(blended.r()) - 119).abs() <= 2, "got {blended:?}");
        assert!((i16::from(blended.g()) - 121).abs() <= 2, "got {blended:?}");
        assert!((i16::from(blended.b()) - 125).abs() <= 2, "got {blended:?}");

        // Exercise all rich ConfiguratorIcon variants without panics or empty geometry
        let screen = steamos_1080p_screen();
        let s = super::super::STEAMOS_CONTROLLER_DPR;
        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        let icons = [
            ConfiguratorIcon::DpadUp,
            ConfiguratorIcon::DpadDown,
            ConfiguratorIcon::DpadLeft,
            ConfiguratorIcon::DpadRight,
            ConfiguratorIcon::TriggerSoftLeft,
            ConfiguratorIcon::TriggerSoftRight,
            ConfiguratorIcon::StickTouchLeft,
            ConfiguratorIcon::StickTouchRight,
            ConfiguratorIcon::TrackpadClickLeft,
            ConfiguratorIcon::TrackpadClickRight,
            ConfiguratorIcon::TrackpadTouchLeft,
            ConfiguratorIcon::TrackpadTouchRight,
            ConfiguratorIcon::TrackpadUp(true),
            ConfiguratorIcon::TrackpadDown(true),
            ConfiguratorIcon::TrackpadLeft(true),
            ConfiguratorIcon::TrackpadRight(true),
            ConfiguratorIcon::BackPaddle("L4"),
        ];
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            let p = ui.painter();
            for (idx, icon) in icons.into_iter().enumerate() {
                let r = Rect::from_min_size(pos2(20.0 + idx as f32 * 40.0, 20.0), vec2(25.0 * s, 25.0 * s));
                paint_configurator_icon(p, r, icon, paint::GlyphFamily::SteamDeck, true, s);
            }
        });
        textures.finish(&mut out);
        assert!(out.shapes.len() >= icons.len() * 2);
    }

    #[test]
    fn w53_m49s_disabled_stick_rows_keep_localized_caption_and_cues_in_separate_lanes() {
        let ctx=egui::Context::default();
        let mut textures=FrameTextures::default();
        let locales=[
            (["Left joystick outer-ring command","Right joystick outer-ring command"],
                "Unavailable for the current controller layout"),
            (["Команда внешней зоны левого стика","Команда внешней зоны правого стика"],
                "Недоступно в текущей конфигурации контроллера"),
        ];
        for (width,scale,dpr) in [(1280.0,0.85,1.0),(660.0,1.42,1.42),(510.0,1.5,1.0)] {
            let view=Rect::from_min_size(pos2(41.0,13.0),vec2(width,540.0));
            let shell=EditorShellLayout::compute(view,scale);
            for (captions,reason) in locales {
                for (i,icon) in [ConfiguratorIcon::StickTouchLeft,ConfiguratorIcon::StickTouchRight].into_iter().enumerate() {
                    let card=shell.card_rect(shell.first_content_y(),EDITOR_CARD_H_CSS);
                    let mut controls=None;
                    let mut input=egui::RawInput {screen_rect:Some(view),..Default::default()};
                    input.viewports.entry(egui::ViewportId::ROOT).or_default().native_pixels_per_point=Some(dpr);
                    let mut out=ctx.run_ui(input, |ui| {
                        controls=Some(paint_binding_row_card_icon(ui.painter(),card,scale,false,Some(icon),
                            paint::GlyphFamily::Xbox,captions[i],reason,false,
                            ControlVisualState::Disabled,ControlVisualState::Disabled));
                    });
                    textures.finish(&mut out);
                    let controls=controls.expect("painted row");
                    assert_eq!(controls,BindingRowControlLayout::compute(card,scale));
                    let painted=|label:&str| out.shapes.iter().find_map(|s| match &s.shape {
                        Shape::Text(t) if t.galley.text()==label => Some((
                            t.galley.rect.translate(t.pos.to_vec2()).intersect(s.clip_rect),
                            t.galley.rows.iter().map(|row| row.glyphs.len()).sum::<usize>())),
                        _=>None,
                    }).expect("localized row text");
                    let (caption,n)=painted(captions[i]);
                    let (value,m)=painted(reason);
                    assert!(n>=3 && m>=3 && caption.is_positive() && value.is_positive());
                    assert!(caption.right()<=controls.label_max_right+0.01);
                    assert!(controls.primary_btn.expand(0.01).contains_rect(value));
                    assert!(caption.right()<value.left() && value.right()<controls.gear_btn.left());
                    for rect in [controls.primary_btn,controls.gear_btn] {
                        assert!(out.shapes.iter().any(|item| matches!(&item.shape,Shape::Rect(shape)
                            if shape.rect==rect && shape.fill==CONTROL_DISABLED_BG)),
                            "disabled paint does not own its original hit rectangle");
                    }
                    assert!(out.shapes.iter().any(|item| {
                        let box_=item.shape.visual_bounding_rect();
                        !matches!(item.shape,Shape::Text(_)) && box_.is_positive() &&
                            box_.left()>=card.left() && box_.right()<=caption.left()-0.5 &&
                            card.contains_rect(box_)
                    }),"stick glyph absent or crossing the localized caption at {width}/{scale}: caption={caption:?}, card={card:?}, controls={controls:?}");
                }
            }
        }
    }
}
