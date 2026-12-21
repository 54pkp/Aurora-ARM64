//! Vector-drawn SteamOS Game Mode gamepad glyph engine (`.FooterGlyphSize`, `25px`).
//!
//! Renders 100% vector `egui::Painter` controller badges so ARM64 Linux never
//! produces emoji/symbol tofu (`···`, `☰`, `×`, `○`, `□`, `△`) and gamepad mode
//! never leaks keyboard strings (`M`, `Q/E`, `Enter`, `Esc`, `F2`, `Tab`).

use std::sync::Arc;

use egui::text::{LayoutJob, TextFormat};
use egui::{
    Align2, Color32, CornerRadius, FontId, Galley, Painter, Pos2, Rect, Shape, Stroke, StrokeKind,
    pos2, vec2,
};
use ui::widgets as w;

use super::super::focus::Dir;
use super::super::input::{ButtonHintMode, Device, Press};
use super::super::paint::GlyphFamily;
use super::super::steam_skin::{SpMetrics, SpPalette, SpTypography};
use super::primitives::{corner_radius, rect_is_finite, sanitize_scale};

/// Canonical logical button badge rendered via vector `egui::Painter` shapes
/// (zero emoji/symbol tofu on ARM64 Linux; pixel-sharp at 100%/150%/200% DPI).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum SteamGlyph {
    Steam,
    /// Xbox guide mark for the measured Odin launcher footer; mappings are unchanged.
    XboxGuide,
    /// Xbox Start/Menu badge used only by the measured Odin Home legend.
    XboxStart,
    QuickAccess,
    Menu,
    View,
    FaceConfirm,
    FaceBack,
    FaceX,
    FaceY,
    Lb,
    Rb,
    Lt,
    Rt,
    LStick,
    RStick,
    L3,
    R3,
    DpadHoriz,
    DpadVert,
    KeyCap(&'static str),
}

/// Visual rendering variant for SteamOS vector glyphs (M1+M2 active variants;
/// M5 adds `OskInline`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum GlyphStyle {
    /// Standard `.BasicFooter` badge: `#ffffff` silhouette with `#0e141b` ink/vectors.
    FooterLight,
    /// Colored face badges on the uncovered Odin launcher, not overlay/OSK glyphs.
    OdinFooterLight,
    /// Active press flash (`bp.flash` within `0.3s`): `#1a9fff` fill with `#0e141b` ink.
    PressedFlash,
    /// Subtle flanking shoulder badge beside tab bars (`LB`/`RB`, `mod 62645`):
    /// translucent `SpPalette::SURFACE_TRANSLUCENT_15` silhouette with `SpPalette::FIELD_LABEL` ink.
    TabFlank,
}

impl GlyphStyle {
    #[inline]
    const fn colors(self) -> (Color32, Color32) {
        match self {
            Self::FooterLight | Self::OdinFooterLight =>
                (SpPalette::HIGH_EMPHASIS, SpPalette::FOCUS_INK),
            Self::PressedFlash => (SpPalette::BLUE_8, SpPalette::FOCUS_INK),
            Self::TabFlank => (SpPalette::SURFACE_TRANSLUCENT_15, SpPalette::FIELD_LABEL),
        }
    }
}

/// Keep the key silhouette and its meaning legible without changing its
/// dimensions. The high-contrast pressed color remains distinct without relying
/// on family-specific letter colors.
fn badge_colors(glyph: SteamGlyph, family: GlyphFamily, style: GlyphStyle, contrast: bool) -> (Color32, Color32) {
    if contrast {
        return (if style == GlyphStyle::PressedFlash { Color32::YELLOW } else { Color32::WHITE }, Color32::BLACK);
    }
    let (fill, ink) = style.colors();
    if style == GlyphStyle::OdinFooterLight && family == GlyphFamily::Xbox {
        let fill = match glyph {
            SteamGlyph::FaceConfirm => SpPalette::PLAY_GREEN,
            SteamGlyph::FaceBack => SpPalette::DANGER,
            SteamGlyph::FaceX => SpPalette::BLUE_9,
            SteamGlyph::FaceY => SpPalette::AMBER,
            _ => fill,
        };
        (fill, ink)
    } else {
        (fill, ink)
    }
}

/// Gamepad-first input-mode resolution for `ActiveSkin::SteamGameMode`.
/// Prevents stray/synthetic keyboard events on Odin 3 / handhelds from flipping
/// the bottom action bar to `M / Q/E / Enter / Esc / F2`.
pub(crate) fn effective_steam_pad_mode(
    pref: ButtonHintMode,
    deck_mode: bool,
    pads: usize,
    device: Device,
    odin_session: bool,
) -> bool {
    match pref {
        ButtonHintMode::Controller => true,
        ButtonHintMode::Keyboard => false,
        ButtonHintMode::Auto => {
            odin_session || deck_mode || pads > 0 || matches!(device, Device::Pad)
        }
    }
}

impl SteamGlyph {
    /// Map a logical `Press` + `GlyphFamily` to a canonical `SteamGlyph`.
    /// INVARIANT: When `family != GlyphFamily::Keyboard`, MUST NEVER return `SteamGlyph::KeyCap(_)`.
    /// Constructs every variant of `SteamGlyph` across all `Press` arms so 0 variants are dead.
    pub(crate) fn from_press(press: Press, family: GlyphFamily) -> Self {
        if matches!(family, GlyphFamily::Keyboard) {
            return match press {
                Press::A => Self::KeyCap("Enter"),
                Press::B => Self::KeyCap("Esc"),
                Press::X => Self::KeyCap("X"),
                Press::Y => Self::KeyCap("Y"),
                Press::Lb => Self::KeyCap("Q"),
                Press::Rb => Self::KeyCap("E"),
                Press::Lt => Self::KeyCap("["),
                Press::Rt => Self::KeyCap("]"),
                Press::L3 => Self::KeyCap("L3"),
                Press::R3 => Self::KeyCap("R3"),
                Press::Start => Self::KeyCap("M"),
                Press::Select => Self::KeyCap("Tab"),
                Press::QuickAccess => Self::KeyCap("F2"),
                Press::Move(Dir::Left | Dir::Right) => Self::KeyCap("←/→"),
                Press::Move(Dir::Up | Dir::Down) => Self::KeyCap("↑/↓"),
                Press::Scroll(_) => Self::KeyCap("Scroll"),
                // `input::key_map` binds the keyboard menu action to Home.
                Press::Guide => Self::KeyCap("Home"),
                Press::ToggleOsk
                | Press::Screenshot
                | Press::SaveClip
                | Press::BrightnessStep(_)
                | Press::VolumeStep(_)
                | Press::VolumeMute
                | Press::ToggleMagnifier
                | Press::ForceQuitPrompt => Self::KeyCap("Guide"),
            };
        }

        match press {
            Press::A => Self::FaceConfirm,
            Press::B => Self::FaceBack,
            Press::X => Self::FaceX,
            Press::Y => Self::FaceY,
            Press::Lb => Self::Lb,
            Press::Rb => Self::Rb,
            Press::Lt => Self::Lt,
            Press::Rt => Self::Rt,
            Press::L3 => Self::L3,
            Press::R3 => Self::R3,
            Press::Start => Self::Menu,
            Press::Select => Self::View,
            Press::QuickAccess => Self::QuickAccess,
            Press::Move(Dir::Left | Dir::Right) => Self::DpadHoriz,
            Press::Move(Dir::Up | Dir::Down) => Self::DpadVert,
            Press::Scroll(_) => Self::RStick,
            Press::BrightnessStep(_) => Self::LStick,
            Press::Guide
            | Press::ToggleOsk
            | Press::Screenshot
            | Press::SaveClip
            | Press::ToggleMagnifier
            | Press::VolumeStep(_)
            | Press::VolumeMute
            | Press::ForceQuitPrompt => Self::Steam,
        }
    }
}

#[inline]
fn text_width(p: &Painter, text: &str, font: FontId) -> f32 {
    if text.is_empty() {
        return 0.0;
    }
    p.layout_no_wrap(text.to_string(), font, Color32::WHITE)
        .size()
        .x
}

#[inline]
fn draw_centered_text(p: &Painter, center: Pos2, text: &str, font: FontId, color: Color32) {
    if text.is_empty() {
        return;
    }
    let galley = p.layout_no_wrap(text.to_string(), font, color);
    let rect = Align2::CENTER_CENTER.anchor_size(center, galley.size());
    p.galley(rect.min, galley, color);
}

fn layout_footer_label(p: &Painter, label: &str, s: f32, color: Color32) -> Option<Arc<Galley>> {
    if label.is_empty() {
        return None;
    }
    let upper = label.to_uppercase();
    let mut job = LayoutJob::default();
    job.append(
        &upper,
        0.0,
        TextFormat {
            font_id: w::font_bold(SpTypography::FOOTER_LABEL * s),
            extra_letter_spacing: 0.5 * s,
            color,
            ..Default::default()
        },
    );
    Some(p.layout_job(job))
}

#[inline]
const fn steam_pill_label(family: GlyphFamily) -> &'static str {
    match family {
        GlyphFamily::PlayStation => "PS",
        GlyphFamily::Nintendo => "HOME",
        GlyphFamily::SteamDeck | GlyphFamily::Xbox | GlyphFamily::Keyboard => "STEAM",
    }
}

#[inline]
const fn shoulder_label(glyph: SteamGlyph, family: GlyphFamily) -> &'static str {
    let (left, right) = match family {
        GlyphFamily::PlayStation => ("L1", "R1"),
        GlyphFamily::Nintendo => ("L", "R"),
        GlyphFamily::SteamDeck | GlyphFamily::Xbox | GlyphFamily::Keyboard => ("LB", "RB"),
    };
    if matches!(glyph, SteamGlyph::Lb) {
        left
    } else {
        right
    }
}

#[inline]
const fn trigger_label(glyph: SteamGlyph, family: GlyphFamily) -> &'static str {
    let (left, right) = match family {
        GlyphFamily::PlayStation => ("L2", "R2"),
        GlyphFamily::Nintendo => ("ZL", "ZR"),
        GlyphFamily::SteamDeck | GlyphFamily::Xbox | GlyphFamily::Keyboard => ("LT", "RT"),
    };
    if matches!(glyph, SteamGlyph::Lt) {
        left
    } else {
        right
    }
}

/// Measure width in logical pixels of `glyph` rendered at `height`
/// (already scaled or `SpMetrics::FOOTER_GLYPH_HEIGHT * s`).
pub(crate) fn measure_glyph(
    p: &Painter,
    glyph: SteamGlyph,
    family: GlyphFamily,
    height: f32,
    scale: f32,
) -> f32 {
    if !height.is_finite() || height <= 0.0 {
        return 0.0;
    }
    let s = sanitize_scale(scale);
    match glyph {
        SteamGlyph::Steam => {
            let label = steam_pill_label(family);
            let font = w::font_bold((height * 0.42).max(6.0));
            (text_width(p, label, font) + height * 0.72).max(height * 1.65)
        }
        SteamGlyph::XboxGuide => height,
        SteamGlyph::XboxStart => height * 1.15,
        SteamGlyph::QuickAccess => height * 1.45,
        SteamGlyph::Menu | SteamGlyph::View => height * 1.35,
        SteamGlyph::FaceConfirm
        | SteamGlyph::FaceBack
        | SteamGlyph::FaceX
        | SteamGlyph::FaceY
        | SteamGlyph::LStick
        | SteamGlyph::RStick
        | SteamGlyph::L3
        | SteamGlyph::R3
        | SteamGlyph::DpadHoriz
        | SteamGlyph::DpadVert => height,
        SteamGlyph::Lb | SteamGlyph::Rb => {
            let label = shoulder_label(glyph, family);
            let font = w::font_bold((height * 0.46).max(6.0));
            (text_width(p, label, font) + height * 0.60).max(height * 1.45)
        }
        SteamGlyph::Lt | SteamGlyph::Rt => {
            let label = trigger_label(glyph, family);
            let font = w::font_bold((height * 0.45).max(6.0));
            (text_width(p, label, font) + height * 0.65).max(height * 1.40)
        }
        SteamGlyph::KeyCap(cap) => {
            let font = w::font_bold((height * 0.48).max(6.0));
            let pad = (10.0 * s).max(height * 0.45);
            (text_width(p, cap, font) + pad).max(height)
        }
    }
}

fn paint_playstation_face(p: &Painter, c: Pos2, r: f32, glyph: SteamGlyph, ink: Color32) {
    let sw = (r * 0.21).clamp(1.5, 3.5);
    let stroke = Stroke::new(sw, ink);
    match glyph {
        SteamGlyph::FaceConfirm => {
            let arm = r * 0.44;
            p.line_segment([pos2(c.x - arm, c.y - arm), pos2(c.x + arm, c.y + arm)], stroke);
            p.line_segment([pos2(c.x + arm, c.y - arm), pos2(c.x - arm, c.y + arm)], stroke);
        }
        SteamGlyph::FaceBack => {
            p.circle_stroke(c, r * 0.48, stroke);
        }
        SteamGlyph::FaceX => {
            let sq = Rect::from_center_size(c, vec2(r * 0.88, r * 0.88));
            p.rect_stroke(sq, CornerRadius::ZERO, stroke, StrokeKind::Middle);
        }
        SteamGlyph::FaceY => {
            let top = pos2(c.x, c.y - r * 0.50);
            let br = pos2(c.x + r * 0.50, c.y + r * 0.38);
            let bl = pos2(c.x - r * 0.50, c.y + r * 0.38);
            p.add(Shape::closed_line(vec![top, br, bl], stroke));
        }
        _ => {}
    }
}

fn paint_trigger(p: &Painter, rect: Rect, is_left: bool, label: &str, fill: Color32, ink: Color32) {
    let h = rect.height();
    let w = rect.width();
    let top = rect.top() + h * 0.06;
    let bot = rect.bottom() - h * 0.06;
    let left = rect.left();
    let right = rect.right();
    let slope = (w * 0.18).min(w * 0.30);
    let bevel = (h * 0.14).min(w * 0.20).min((bot - top) * 0.25);
    let shoulder_y = top + (bot - top) * 0.36;

    let points = if is_left {
        vec![
            pos2(left + slope, top),
            pos2(right - bevel, top),
            pos2(right, top + bevel),
            pos2(right, bot - bevel),
            pos2(right - bevel, bot),
            pos2(left + bevel, bot),
            pos2(left, bot - bevel),
            pos2(left, shoulder_y),
        ]
    } else {
        vec![
            pos2(left + bevel, top),
            pos2(right - slope, top),
            pos2(right, shoulder_y),
            pos2(right, bot - bevel),
            pos2(right - bevel, bot),
            pos2(left + bevel, bot),
            pos2(left, bot - bevel),
            pos2(left, top + bevel),
        ]
    };

    p.add(Shape::convex_polygon(points, fill, Stroke::NONE));
    let font = w::font_bold((h * 0.45).max(6.0));
    draw_centered_text(p, pos2(rect.center().x, rect.center().y + h * 0.04), label, font, ink);
}

fn paint_dpad(p: &Painter, rect: Rect, horizontal: bool, fill: Color32, ink: Color32) {
    let c = rect.center();
    let size = rect.width().min(rect.height());
    let arm_thick = (size * 0.34).max(2.0);
    let r_arm = corner_radius((size * 0.08).max(1.0));
    let horiz = Rect::from_center_size(c, vec2(size, arm_thick));
    let vert = Rect::from_center_size(c, vec2(arm_thick, size));
    let dim_fill = fill.gamma_multiply(0.35);

    let pad = size * 0.08;
    let tri_depth = size * 0.14;
    let tri_half = arm_thick * 0.26;

    if horizontal {
        p.rect_filled(vert, r_arm, dim_fill);
        p.rect_filled(horiz, r_arm, fill);
        let left_tri = vec![
            pos2(horiz.left() + pad, c.y),
            pos2(horiz.left() + pad + tri_depth, c.y - tri_half),
            pos2(horiz.left() + pad + tri_depth, c.y + tri_half),
        ];
        let right_tri = vec![
            pos2(horiz.right() - pad, c.y),
            pos2(horiz.right() - pad - tri_depth, c.y + tri_half),
            pos2(horiz.right() - pad - tri_depth, c.y - tri_half),
        ];
        p.add(Shape::convex_polygon(left_tri, ink, Stroke::NONE));
        p.add(Shape::convex_polygon(right_tri, ink, Stroke::NONE));
    } else {
        p.rect_filled(horiz, r_arm, dim_fill);
        p.rect_filled(vert, r_arm, fill);
        let up_tri = vec![
            pos2(c.x, vert.top() + pad),
            pos2(c.x + tri_half, vert.top() + pad + tri_depth),
            pos2(c.x - tri_half, vert.top() + pad + tri_depth),
        ];
        let down_tri = vec![
            pos2(c.x, vert.bottom() - pad),
            pos2(c.x - tri_half, vert.bottom() - pad - tri_depth),
            pos2(c.x + tri_half, vert.bottom() - pad - tri_depth),
        ];
        p.add(Shape::convex_polygon(up_tri, ink, Stroke::NONE));
        p.add(Shape::convex_polygon(down_tri, ink, Stroke::NONE));
    }
}

/// Paint `glyph` strictly inside `rect` using vector `egui::Painter` primitives.
/// Guards non-finite/degenerate `rect` and `scale`.
pub(crate) fn paint_glyph(
    p: &Painter,
    rect: Rect,
    glyph: SteamGlyph,
    family: GlyphFamily,
    style: GlyphStyle,
    scale: f32,
) {
    if !rect_is_finite(rect) {
        return;
    }
    let s = sanitize_scale(scale);
    let h = rect.height();
    let w = rect.width();
    let c = rect.center();
    let contrast = p.ctx().data(|d| d.get_temp::<bool>(egui::Id::unique("aurora_decky_live_high_contrast")).unwrap_or(false));
    let (fill, ink) = badge_colors(glyph, family, style, contrast);

    match glyph {
        SteamGlyph::Steam => {
            p.rect_filled(rect, corner_radius(h * 0.5), fill);
            let font = w::font_bold((h * 0.42).max(6.0));
            draw_centered_text(p, c, steam_pill_label(family), font, ink);
        }
        SteamGlyph::XboxGuide => {
            let r = h.min(w) * 0.5;
            p.circle_filled(c, r, fill);
            // An X across the circular guide badge, made from geometry instead of a font.
            let q = |x, y| c + vec2(r * x, r * y);
            let stroke = Stroke::new((r * 0.16).clamp(1.0, 3.5), ink);
            for sign in [-1.0, 1.0] {
                p.add(Shape::line(vec![
                    q(-0.77 * sign, -0.61), q(-0.48 * sign, -0.44),
                    q(-0.18 * sign, -0.12), q(0.22 * sign, 0.37), q(0.47 * sign, 0.84),
                ], stroke));
            }
        }
        SteamGlyph::QuickAccess => {
            p.rect_filled(rect, corner_radius(h * 0.5), fill);
            let dot_r = (h * 0.115).max(1.5);
            let dx = (w * 0.25).min(h * 0.36);
            p.circle_filled(pos2(c.x - dx, c.y), dot_r, ink);
            p.circle_filled(c, dot_r, ink);
            p.circle_filled(pos2(c.x + dx, c.y), dot_r, ink);
        }
        SteamGlyph::XboxStart => {
            let pill = Rect::from_center_size(c, vec2(w, h * 0.60));
            p.rect_filled(pill, corner_radius(pill.height() * 0.5), fill);
            p.add(Shape::convex_polygon(
                vec![c + vec2(-h * 0.09, -h * 0.18),
                     c + vec2(h * 0.13, 0.0),
                     c + vec2(-h * 0.09, h * 0.18)],
                ink, Stroke::NONE,
            ));
        }
        SteamGlyph::Menu => {
            p.rect_filled(rect, corner_radius(h * 0.5), fill);
            let bar_w = (w * 0.52).max(4.0);
            let bar_h = (h * 0.095).max(1.5);
            let gap_y = h * 0.21;
            let bar_r = corner_radius(bar_h * 0.5);
            for dy in [-gap_y, 0.0, gap_y] {
                let bar = Rect::from_center_size(pos2(c.x, c.y + dy), vec2(bar_w, bar_h));
                p.rect_filled(bar, bar_r, ink);
            }
        }
        SteamGlyph::View => {
            p.rect_filled(rect, corner_radius(h * 0.5), fill);
            let stroke_w = (h * 0.08).clamp(1.2, 2.5);
            let stroke = Stroke::new(stroke_w, ink);
            let box_w = (h * 0.44).min(w * 0.55);
            let box_h = h * 0.34;
            let shift_x = h * 0.13;
            let shift_y = h * 0.11;
            let box_r = corner_radius((h * 0.06).max(1.0));
            let back = Rect::from_center_size(
                pos2(c.x - shift_x * 0.5, c.y - shift_y * 0.5),
                vec2(box_w, box_h),
            );
            let front = Rect::from_center_size(
                pos2(c.x + shift_x * 0.5, c.y + shift_y * 0.5),
                vec2(box_w, box_h),
            );
            p.rect_stroke(back, box_r, stroke, StrokeKind::Middle);
            p.rect_filled(front, box_r, fill);
            p.rect_stroke(front, box_r, stroke, StrokeKind::Middle);
        }
        SteamGlyph::FaceConfirm | SteamGlyph::FaceBack | SteamGlyph::FaceX | SteamGlyph::FaceY => {
            let r = h.min(w) * 0.5;
            if matches!(style, GlyphStyle::FooterLight | GlyphStyle::OdinFooterLight | GlyphStyle::PressedFlash) {
                let face = Rect::from_center_size(c, vec2(2.0*r, 2.0*r));
                p.rect_filled(face, corner_radius(r * 0.54), fill);
            } else {
                p.circle_filled(c, r, fill);
            }
            if matches!(family, GlyphFamily::PlayStation) {
                paint_playstation_face(p, c, r, glyph, ink);
            } else {
                let letter = match (family, glyph) {
                    (GlyphFamily::Nintendo, SteamGlyph::FaceConfirm) => "B",
                    (GlyphFamily::Nintendo, SteamGlyph::FaceBack) => "A",
                    (GlyphFamily::Nintendo, SteamGlyph::FaceX) => "Y",
                    (GlyphFamily::Nintendo, SteamGlyph::FaceY) => "X",
                    (_, SteamGlyph::FaceConfirm) => "A",
                    (_, SteamGlyph::FaceBack) => "B",
                    (_, SteamGlyph::FaceX) => "X",
                    (_, SteamGlyph::FaceY) => "Y",
                    _ => "",
                };
                let font = w::font_bold((h * 0.56).max(7.0));
                draw_centered_text(p, c, letter, font, ink);
            }
        }
        SteamGlyph::Lb | SteamGlyph::Rb => {
            let big = (h * 0.48).round().clamp(3.0, 255.0) as u8;
            let small = (h * 0.16).round().clamp(1.0, 255.0) as u8;
            let cr = if matches!(glyph, SteamGlyph::Lb) {
                CornerRadius {
                    nw: big,
                    ne: small,
                    sw: small,
                    se: small,
                }
            } else {
                CornerRadius {
                    nw: small,
                    ne: big,
                    sw: small,
                    se: small,
                }
            };
            let bumper = Rect::from_center_size(c, vec2(w, h * 0.86));
            p.rect_filled(bumper, cr, fill);
            let font = w::font_bold((h * 0.46).max(6.0));
            draw_centered_text(p, c, shoulder_label(glyph, family), font, ink);
        }
        SteamGlyph::Lt | SteamGlyph::Rt => {
            paint_trigger(
                p,
                rect,
                matches!(glyph, SteamGlyph::Lt),
                trigger_label(glyph, family),
                fill,
                ink,
            );
        }
        SteamGlyph::LStick | SteamGlyph::RStick | SteamGlyph::L3 | SteamGlyph::R3 => {
            let r = h.min(w) * 0.5;
            p.circle_filled(c, r, fill);
            let is_click = matches!(glyph, SteamGlyph::L3 | SteamGlyph::R3);
            let groove_w = if is_click {
                (h * 0.09).clamp(1.2, 2.4)
            } else {
                (h * 0.065).clamp(1.0, 1.8)
            };
            p.circle_stroke(c, r * 0.78, Stroke::new(groove_w, ink));
            let (label, font_scale) = match glyph {
                SteamGlyph::LStick => ("L", 0.48),
                SteamGlyph::RStick => ("R", 0.48),
                SteamGlyph::L3 => ("L3", 0.40),
                SteamGlyph::R3 => ("R3", 0.40),
                _ => ("", 0.44),
            };
            draw_centered_text(p, c, label, w::font_bold((h * font_scale).max(6.0)), ink);
        }
        SteamGlyph::DpadHoriz => paint_dpad(p, rect, true, fill, ink),
        SteamGlyph::DpadVert => paint_dpad(p, rect, false, fill, ink),
        SteamGlyph::KeyCap(cap) => {
            let cr = corner_radius((SpMetrics::RADIUS_SM * 2.0 * s).max(2.0).min(h * 0.35));
            p.rect_filled(rect, cr, fill);
            p.rect_stroke(
                rect,
                cr,
                Stroke::new(s.clamp(1.0, 1.5), ink.gamma_multiply(0.32)),
                StrokeKind::Inside,
            );
            let font = w::font_bold((h * 0.48).max(6.0));
            draw_centered_text(p, c, cap, font, ink);
        }
    }
}

/// Measure total logical width of a `.ActionButtonLegend` prompt
/// (`padding + glyph + 8px gap + uppercase label + padding`).
pub(crate) fn measure_prompt_item(
    p: &Painter,
    glyph: SteamGlyph,
    label: &str,
    family: GlyphFamily,
    scale: f32,
) -> f32 {
    measure_prompt_item_inset(p, glyph, label, family, scale, 8.0)
}

pub(super) fn measure_prompt_item_inset(
    p: &Painter,
    glyph: SteamGlyph,
    label: &str,
    family: GlyphFamily,
    scale: f32,
    inset: f32,
) -> f32 {
    let s = sanitize_scale(scale);
    let pad_x = inset * s;
    let glyph_h = SpMetrics::FOOTER_GLYPH_HEIGHT * s;
    let glyph_w = measure_glyph(p, glyph, family, glyph_h, s);
    let label_w = layout_footer_label(p, label, s, SpPalette::HIGH_EMPHASIS)
        .map_or(0.0, |g| g.size().x);
    if label_w > 0.0 {
        pad_x + glyph_w + 8.0 * s + label_w + pad_x
    } else {
        pad_x + glyph_w + pad_x
    }
}

/// Paint a complete `.ActionButtonLegend` prompt anchored at left-center `pos`
/// (`25px * s` glyph + `8px * s` gap + `12px * s` Bold uppercase `#ffffff` label)
/// and return its occupied visual `Rect`.
pub(crate) fn paint_prompt_item(
    p: &Painter,
    pos: Pos2,
    glyph: SteamGlyph,
    label: &str,
    family: GlyphFamily,
    style: GlyphStyle,
    scale: f32,
) -> Rect {
    paint_prompt_item_inset(p, pos, glyph, label, family, style, scale, 8.0)
}

#[allow(clippy::too_many_arguments)]
pub(super) fn paint_prompt_item_inset(
    p: &Painter,
    pos: Pos2,
    glyph: SteamGlyph,
    label: &str,
    family: GlyphFamily,
    style: GlyphStyle,
    scale: f32,
    inset: f32,
) -> Rect {
    if !pos.x.is_finite() || !pos.y.is_finite() {
        return Rect::NOTHING;
    }
    let s = sanitize_scale(scale);
    let pad_x = inset * s;
    let pad_y = 5.0 * s;
    let gap = 8.0 * s;
    let glyph_h = SpMetrics::FOOTER_GLYPH_HEIGHT * s;
    let glyph_w = measure_glyph(p, glyph, family, glyph_h, s);
    let galley = layout_footer_label(p, label, s, SpPalette::HIGH_EMPHASIS);
    let label_w = galley.as_ref().map_or(0.0, |g| g.size().x);
    let total_w = if label_w > 0.0 {
        pad_x + glyph_w + gap + label_w + pad_x
    } else {
        pad_x + glyph_w + pad_x
    };
    let item_h = glyph_h + pad_y * 2.0;
    let item_rect = Rect::from_min_size(pos2(pos.x, pos.y - item_h * 0.5), vec2(total_w, item_h));

    if matches!(style, GlyphStyle::PressedFlash) {
        p.rect_filled(
            item_rect,
            corner_radius(SpMetrics::RADIUS_MD * s),
            SpPalette::SURFACE_TRANSLUCENT_15,
        );
    }

    let glyph_rect = Rect::from_min_size(
        pos2(pos.x + pad_x, pos.y - glyph_h * 0.5),
        vec2(glyph_w, glyph_h),
    );
    paint_glyph(p, glyph_rect, glyph, family, style, s);

    if let Some(g) = galley {
        let text_pos = Align2::LEFT_CENTER
            .anchor_size(pos2(glyph_rect.right() + gap, pos.y), g.size())
            .min;
        p.galley(text_pos, g, SpPalette::HIGH_EMPHASIS);
    }

    item_rect
}

#[cfg(test)]
mod tests {
    use super::*;

    fn collect_shape<'a>(shape: &'a Shape, out: &mut Vec<&'a Shape>) {
        if let Shape::Vec(children) = shape {
            for child in children {
                collect_shape(child, out);
            }
        } else {
            out.push(shape);
        }
    }

    fn run_shapes(screen: Rect, mut draw: impl FnMut(&Painter)) -> Vec<Shape> {
        let ctx = egui::Context::default();
        let mut out = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(screen),
                ..Default::default()
            },
            |ui| draw(ui.painter()),
        );
        out.textures_delta.clear();
        let mut flat = Vec::new();
        for clipped in &out.shapes {
            collect_shape(&clipped.shape, &mut flat);
        }
        flat.into_iter().cloned().collect()
    }

    fn emitted_texts(shapes: &[Shape]) -> Vec<String> {
        shapes
            .iter()
            .filter_map(|shape| match shape {
                Shape::Text(t) => Some(t.galley.job.text.clone()),
                _ => None,
            })
            .collect()
    }

    fn assert_shapes_finite(shapes: &[Shape]) {
        for shape in shapes {
            match shape {
                Shape::Rect(r) => {
                    assert!(rect_is_finite(r.rect), "non-finite rect shape: {:?}", r.rect);
                    assert!(r.stroke.width.is_finite(), "non-finite rect stroke width");
                }
                Shape::Circle(c) => {
                    assert!(
                        c.center.x.is_finite()
                            && c.center.y.is_finite()
                            && c.radius.is_finite()
                            && c.radius >= 0.0,
                        "non-finite circle shape: {c:?}"
                    );
                    assert!(c.stroke.width.is_finite(), "non-finite circle stroke width");
                }
                Shape::LineSegment { points, stroke } => {
                    assert!(
                        points[0].x.is_finite()
                            && points[0].y.is_finite()
                            && points[1].x.is_finite()
                            && points[1].y.is_finite()
                            && stroke.width.is_finite(),
                        "non-finite line segment"
                    );
                }
                Shape::Path(path) => {
                    for pt in &path.points {
                        assert!(pt.x.is_finite() && pt.y.is_finite(), "non-finite path point: {pt:?}");
                    }
                    assert!(path.stroke.width.is_finite(), "non-finite path stroke width");
                }
                Shape::Text(t) => {
                    assert!(t.pos.x.is_finite() && t.pos.y.is_finite(), "non-finite text pos");
                }
                Shape::Mesh(m) => {
                    for v in &m.vertices {
                        assert!(
                            v.pos.x.is_finite() && v.pos.y.is_finite(),
                            "non-finite mesh vertex: {:?}",
                            v.pos
                        );
                    }
                }
                _ => {}
            }
        }
    }

    #[test]
    fn wave3_rounded_faces_scale_equally_and_honor_live_contrast_for_every_pad() {
        // The picture's incoming scale already includes the text-scale setting;
        // do not apply it a second time in either measuring or painting.
        for family in [GlyphFamily::Xbox, GlyphFamily::SteamDeck, GlyphFamily::Nintendo, GlyphFamily::PlayStation] {
            for s in [1.0, 1.25, 1.5] {
                let h = SpMetrics::FOOTER_GLYPH_HEIGHT * s;
                let rect = Rect::from_min_size(pos2(10.0, 10.0), vec2(h, h));
                let shapes = run_shapes(Rect::from_min_size(Pos2::ZERO, vec2(300.0, 200.0)), |p| {
                    p.ctx().data_mut(|d| d.insert_temp(egui::Id::unique("aurora_decky_live_high_contrast"), true));
                    assert_eq!(measure_glyph(p, SteamGlyph::FaceConfirm, family, h, s), h);
                    paint_glyph(p, rect, SteamGlyph::FaceConfirm, family, GlyphStyle::OdinFooterLight, s);
                });
                assert!(shapes.iter().any(|sh| matches!(sh, Shape::Rect(rr) if rr.rect == rect
                    && rr.fill == Color32::WHITE && rr.corner_radius.nw > 0)));
            }
            for style in [GlyphStyle::FooterLight, GlyphStyle::OdinFooterLight, GlyphStyle::PressedFlash, GlyphStyle::TabFlank] {
                let (fill, ink) = badge_colors(SteamGlyph::FaceConfirm, family, style, true);
                assert!(crate::bigpicture::steam_skin::wcag_contrast_ratio(fill, ink) >= 7.0);
            }
        }
    }

    #[test]
    fn gamepad_families_never_emit_keycaps_or_keyboard_strings() {
        let all_presses = [
            Press::Move(Dir::Up),
            Press::Move(Dir::Down),
            Press::Move(Dir::Left),
            Press::Move(Dir::Right),
            Press::A,
            Press::B,
            Press::X,
            Press::Y,
            Press::Lb,
            Press::Rb,
            Press::Lt,
            Press::Rt,
            Press::L3,
            Press::R3,
            Press::Scroll(1),
            Press::Scroll(-1),
            Press::Start,
            Press::Select,
            Press::Guide,
            Press::QuickAccess,
            Press::ToggleOsk,
            Press::Screenshot,
            Press::SaveClip,
            Press::BrightnessStep(1),
            Press::BrightnessStep(-1),
            Press::ToggleMagnifier,
            Press::ForceQuitPrompt,
        ];
        let gamepad_families = [
            GlyphFamily::SteamDeck,
            GlyphFamily::Xbox,
            GlyphFamily::PlayStation,
            GlyphFamily::Nintendo,
        ];
        let forbidden_exact = ["Enter", "Esc", "M", "F2", "Q", "E", "Tab", "Backspace"];
        let forbidden_substrings = ["Enter", "Esc", "F2", "Tab", "Backspace"];
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(400.0, 200.0));

        for family in gamepad_families {
            for press in all_presses {
                let glyph = SteamGlyph::from_press(press, family);
                assert!(
                    !matches!(glyph, SteamGlyph::KeyCap(_)),
                    "gamepad family {family:?} must never emit KeyCap for {press:?}"
                );
                let shapes = run_shapes(screen, |p| {
                    let h = SpMetrics::FOOTER_GLYPH_HEIGHT;
                    let w = measure_glyph(p, glyph, family, h, 1.0);
                    let rect = Rect::from_min_size(pos2(20.0, 20.0), vec2(w, h));
                    paint_glyph(p, rect, glyph, family, GlyphStyle::FooterLight, 1.0);
                });
                for text in emitted_texts(&shapes) {
                    assert!(
                        !forbidden_exact
                            .iter()
                            .any(|bad| text.eq_ignore_ascii_case(bad)),
                        "gamepad glyph {glyph:?} ({family:?}) emitted forbidden keyboard token {text:?}"
                    );
                    assert!(
                        !forbidden_substrings.iter().any(|bad| text.contains(bad)),
                        "gamepad glyph {glyph:?} ({family:?}) contained forbidden keyboard string {text:?}"
                    );
                }
            }
        }

        // Explicit Keyboard family maps to KeyCap variants.
        assert_eq!(
            SteamGlyph::from_press(Press::A, GlyphFamily::Keyboard),
            SteamGlyph::KeyCap("Enter")
        );
        assert_eq!(
            SteamGlyph::from_press(Press::B, GlyphFamily::Keyboard),
            SteamGlyph::KeyCap("Esc")
        );
        assert_eq!(
            SteamGlyph::from_press(Press::Start, GlyphFamily::Keyboard),
            SteamGlyph::KeyCap("M")
        );
        assert_eq!(
            SteamGlyph::from_press(Press::QuickAccess, GlyphFamily::Keyboard),
            SteamGlyph::KeyCap("F2")
        );
        assert_eq!(
            SteamGlyph::from_press(Press::Lb, GlyphFamily::Keyboard),
            SteamGlyph::KeyCap("Q")
        );
        assert_eq!(
            SteamGlyph::from_press(Press::Rb, GlyphFamily::Keyboard),
            SteamGlyph::KeyCap("E")
        );
        assert_eq!(
            SteamGlyph::from_press(Press::Select, GlyphFamily::Keyboard),
            SteamGlyph::KeyCap("Tab")
        );
    }

    #[test]
    fn effective_steam_pad_mode_is_gamepad_first() {
        // Explicit overrides always win.
        assert!(effective_steam_pad_mode(
            ButtonHintMode::Controller,
            false,
            0,
            Device::Keyboard,
            false,
        ));
        assert!(!effective_steam_pad_mode(
            ButtonHintMode::Keyboard,
            true,
            2,
            Device::Pad,
            true,
        ));

        // Auto is strictly gamepad-first whenever Odin session, deck mode, connected pad, or Pad device is active.
        assert!(effective_steam_pad_mode(
            ButtonHintMode::Auto,
            false,
            0,
            Device::Keyboard,
            true,
        ));
        assert!(effective_steam_pad_mode(
            ButtonHintMode::Auto,
            true,
            0,
            Device::Keyboard,
            false,
        ));
        assert!(effective_steam_pad_mode(
            ButtonHintMode::Auto,
            false,
            1,
            Device::Keyboard,
            false,
        ));
        assert!(effective_steam_pad_mode(
            ButtonHintMode::Auto,
            false,
            0,
            Device::Pad,
            false,
        ));
        assert!(!effective_steam_pad_mode(
            ButtonHintMode::Auto,
            false,
            0,
            Device::Keyboard,
            false,
        ));
    }

    #[test]
    fn vector_glyphs_paint_all_variants_and_guard_nan() {
        let all_glyphs = [
            SteamGlyph::Steam,
            SteamGlyph::QuickAccess,
            SteamGlyph::Menu,
            SteamGlyph::View,
            SteamGlyph::FaceConfirm,
            SteamGlyph::FaceBack,
            SteamGlyph::FaceX,
            SteamGlyph::FaceY,
            SteamGlyph::Lb,
            SteamGlyph::Rb,
            SteamGlyph::Lt,
            SteamGlyph::Rt,
            SteamGlyph::LStick,
            SteamGlyph::RStick,
            SteamGlyph::L3,
            SteamGlyph::R3,
            SteamGlyph::DpadHoriz,
            SteamGlyph::DpadVert,
            SteamGlyph::KeyCap("Enter"),
        ];
        let all_families = [
            GlyphFamily::SteamDeck,
            GlyphFamily::Xbox,
            GlyphFamily::PlayStation,
            GlyphFamily::Nintendo,
            GlyphFamily::Keyboard,
        ];
        let all_styles = [
            GlyphStyle::FooterLight,
            GlyphStyle::PressedFlash,
            GlyphStyle::TabFlank,
        ];
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(600.0, 200.0));

        // 1. Exhaustive rendering across all SteamGlyph × GlyphFamily × GlyphStyle combinations.
        for glyph in all_glyphs {
            for family in all_families {
                for style in all_styles {
                    let shapes = run_shapes(screen, |p| {
                        let h = SpMetrics::FOOTER_GLYPH_HEIGHT;
                        let gw = measure_glyph(p, glyph, family, h, 1.0);
                        assert!(gw.is_finite() && gw > 0.0, "non-positive width for {glyph:?}");
                        let pw = measure_prompt_item(p, glyph, "Select", family, 1.0);
                        assert!(pw.is_finite() && pw > gw, "prompt width must exceed glyph width");
                        let rect = paint_prompt_item(
                            p,
                            pos2(16.0, 40.0),
                            glyph,
                            "Select",
                            family,
                            style,
                            1.0,
                        );
                        assert!(rect.is_positive(), "prompt rect must be positive for {glyph:?}");
                        assert!((rect.width() - pw).abs() < 1e-2);
                    });
                    assert!(
                        !shapes.is_empty(),
                        "must emit shapes for {glyph:?} ({family:?}, {style:?})"
                    );
                    assert_shapes_finite(&shapes);
                    let texts = emitted_texts(&shapes);
                    assert!(
                        texts.iter().any(|t| t == "SELECT"),
                        "paint_prompt_item must uppercase label to SELECT"
                    );
                }
            }
        }

        // 1b. TabFlank uses translucent white 15% silhouette + FIELD_LABEL ink.
        assert_eq!(
            GlyphStyle::TabFlank.colors(),
            (SpPalette::SURFACE_TRANSLUCENT_15, SpPalette::FIELD_LABEL)
        );
        let tab_flank_shapes = run_shapes(screen, |p| {
            let h = 22.0;
            let w = measure_glyph(p, SteamGlyph::Lb, GlyphFamily::SteamDeck, h, 1.0);
            paint_glyph(
                p,
                Rect::from_min_size(pos2(10.0, 10.0), vec2(w, h)),
                SteamGlyph::Lb,
                GlyphFamily::SteamDeck,
                GlyphStyle::TabFlank,
                1.0,
            );
        });
        assert_shapes_finite(&tab_flank_shapes);
        assert!(
            tab_flank_shapes
                .iter()
                .any(|s| matches!(s, Shape::Rect(r) if r.fill == SpPalette::SURFACE_TRANSLUCENT_15)),
            "TabFlank LB badge must fill with SURFACE_TRANSLUCENT_15"
        );

        // 2. QuickAccess emits 3 vector circle dots and zero text.
        let qa_shapes = run_shapes(screen, |p| {
            let h = SpMetrics::FOOTER_GLYPH_HEIGHT;
            let w = measure_glyph(p, SteamGlyph::QuickAccess, GlyphFamily::SteamDeck, h, 1.0);
            paint_glyph(
                p,
                Rect::from_min_size(pos2(10.0, 10.0), vec2(w, h)),
                SteamGlyph::QuickAccess,
                GlyphFamily::SteamDeck,
                GlyphStyle::FooterLight,
                1.0,
            );
        });
        let qa_dots = qa_shapes
            .iter()
            .filter(|s| matches!(s, Shape::Circle(c) if c.fill == SpPalette::FOCUS_INK))
            .count();
        assert_eq!(qa_dots, 3, "QuickAccess pill must draw 3 filled vector circles");
        assert!(emitted_texts(&qa_shapes).is_empty(), "QuickAccess must emit 0 text shapes");

        // 3. Menu emits 3 horizontal bars and zero text.
        let menu_shapes = run_shapes(screen, |p| {
            let h = SpMetrics::FOOTER_GLYPH_HEIGHT;
            let w = measure_glyph(p, SteamGlyph::Menu, GlyphFamily::SteamDeck, h, 1.0);
            paint_glyph(
                p,
                Rect::from_min_size(pos2(10.0, 10.0), vec2(w, h)),
                SteamGlyph::Menu,
                GlyphFamily::SteamDeck,
                GlyphStyle::FooterLight,
                1.0,
            );
        });
        let menu_bars = menu_shapes
            .iter()
            .filter(|s| matches!(s, Shape::Rect(r) if r.fill == SpPalette::FOCUS_INK))
            .count();
        assert_eq!(menu_bars, 3, "Menu pill must draw 3 horizontal vector bars");
        assert!(emitted_texts(&menu_shapes).is_empty(), "Menu must emit 0 text shapes");

        // 4. PlayStation face glyphs emit pure vector geometry with zero Unicode text shapes.
        for ps_face in [
            SteamGlyph::FaceConfirm,
            SteamGlyph::FaceBack,
            SteamGlyph::FaceX,
            SteamGlyph::FaceY,
        ] {
            let ps_shapes = run_shapes(screen, |p| {
                let h = SpMetrics::FOOTER_GLYPH_HEIGHT;
                paint_glyph(
                    p,
                    Rect::from_min_size(pos2(10.0, 10.0), vec2(h, h)),
                    ps_face,
                    GlyphFamily::PlayStation,
                    GlyphStyle::FooterLight,
                    1.0,
                );
            });
            assert!(
                emitted_texts(&ps_shapes).is_empty(),
                "PlayStation {ps_face:?} must draw pure vectors with 0 text shapes"
            );
            assert!(
                ps_shapes.len() >= 2,
                "PlayStation {ps_face:?} must emit circle badge + geometric vector symbol"
            );
        }

        // 5. Nintendo face button swap (Confirm=B, Back=A, X=Y, Y=X).
        for (glyph, expected) in [
            (SteamGlyph::FaceConfirm, "B"),
            (SteamGlyph::FaceBack, "A"),
            (SteamGlyph::FaceX, "Y"),
            (SteamGlyph::FaceY, "X"),
        ] {
            let nin_shapes = run_shapes(screen, |p| {
                let h = SpMetrics::FOOTER_GLYPH_HEIGHT;
                paint_glyph(
                    p,
                    Rect::from_min_size(pos2(10.0, 10.0), vec2(h, h)),
                    glyph,
                    GlyphFamily::Nintendo,
                    GlyphStyle::FooterLight,
                    1.0,
                );
            });
            assert_eq!(emitted_texts(&nin_shapes), vec![expected.to_string()]);
        }

        // 6. LB/RB asymmetric corner radius and LT/RT convex polygon contour.
        let lb_shapes = run_shapes(screen, |p| {
            let h = SpMetrics::FOOTER_GLYPH_HEIGHT;
            let w = measure_glyph(p, SteamGlyph::Lb, GlyphFamily::Xbox, h, 1.0);
            paint_glyph(
                p,
                Rect::from_min_size(pos2(10.0, 10.0), vec2(w, h)),
                SteamGlyph::Lb,
                GlyphFamily::Xbox,
                GlyphStyle::FooterLight,
                1.0,
            );
        });
        assert!(
            lb_shapes
                .iter()
                .any(|s| matches!(s, Shape::Rect(r) if r.corner_radius.nw > r.corner_radius.ne)),
            "LB must use asymmetric CornerRadius with nw > ne"
        );
        let lt_shapes = run_shapes(screen, |p| {
            let h = SpMetrics::FOOTER_GLYPH_HEIGHT;
            let w = measure_glyph(p, SteamGlyph::Lt, GlyphFamily::Xbox, h, 1.0);
            paint_glyph(
                p,
                Rect::from_min_size(pos2(10.0, 10.0), vec2(w, h)),
                SteamGlyph::Lt,
                GlyphFamily::Xbox,
                GlyphStyle::FooterLight,
                1.0,
            );
        });
        assert!(
            lt_shapes.iter().any(|s| matches!(s, Shape::Path(_))),
            "LT must emit a convex_polygon Path shape"
        );

        // 7. NaN and degenerate rects emit 0 shapes and never panic.
        let bad_shapes = run_shapes(screen, |p| {
            assert_eq!(measure_glyph(p, SteamGlyph::FaceConfirm, GlyphFamily::Xbox, f32::NAN, 1.0), 0.0);
            assert_eq!(measure_glyph(p, SteamGlyph::FaceConfirm, GlyphFamily::Xbox, 0.0, 1.0), 0.0);
            assert_eq!(measure_glyph(p, SteamGlyph::FaceConfirm, GlyphFamily::Xbox, -10.0, 1.0), 0.0);

            for bad_rect in [
                Rect::from_min_size(pos2(f32::NAN, 10.0), vec2(25.0, 25.0)),
                Rect::from_min_size(pos2(10.0, 10.0), vec2(f32::INFINITY, 25.0)),
                Rect::ZERO,
                Rect::from_min_size(pos2(10.0, 10.0), vec2(-25.0, 25.0)),
            ] {
                paint_glyph(
                    p,
                    bad_rect,
                    SteamGlyph::QuickAccess,
                    GlyphFamily::SteamDeck,
                    GlyphStyle::FooterLight,
                    1.0,
                );
            }

            let bad_prompt = paint_prompt_item(
                p,
                pos2(f32::NAN, 20.0),
                SteamGlyph::FaceConfirm,
                "Select",
                GlyphFamily::SteamDeck,
                GlyphStyle::FooterLight,
                1.0,
            );
            assert_eq!(bad_prompt, Rect::NOTHING);
        });
        assert!(
            bad_shapes.is_empty(),
            "NaN and degenerate rects must emit 0 shapes, got {}",
            bad_shapes.len()
        );
    }
}
