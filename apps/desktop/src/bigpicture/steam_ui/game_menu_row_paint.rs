//! The Gear command-list row surface shared by the live menu and render-only diagnostics.
//! Focus registration, capability checks, translated labels and commands stay with the live host.

use egui::{Color32, CornerRadius, Painter, Rect, Stroke, pos2, vec2};

use super::SpPalette;

#[derive(Clone, Copy)]
pub(super) enum GearRowTone {
    Normal,
    ReadOnly,
    Destructive,
    Primary,
}

// Red ink on the compact card must stay readable over the idle and hover faces.
const DESTRUCTIVE_INK: Color32 = Color32::from_rgb(239, 128, 108);

fn face_colors(tone: GearRowTone, focused: bool, glow: f32) -> (Color32, Color32) {
    use GearRowTone::*;
    let surface = match (tone, focused) {
        (Primary, true) => SpPalette::PLAY_GREEN,
        (Primary, false) => Color32::from_rgb(63, 140, 49),
        (Destructive, true) => SpPalette::DESTRUCTIVE_RED,
        (_, true) => SpPalette::FOCUS_BG,
        // An inspectable, read-only row has no actionable hover face.
        // Keep its original focus treatment, and do not wash out its
        // quieter label against the lighter interactive hover surface.
        (ReadOnly, false) => Color32::TRANSPARENT,
        (_, false) if glow > 0.01 => SpPalette::GREYNEUTRAL_7.gamma_multiply(glow.clamp(0.0, 1.0)),
        _ => Color32::TRANSPARENT,
    };
    let ink = match (tone, focused) {
        // Keep both shipped green faces; the darker idle green needs stronger ink.
        (Primary, true) => SpPalette::FOCUS_INK,
        (Primary, false) => SpPalette::GREYNEUTRAL_1,
        (Destructive, true) => SpPalette::HIGH_EMPHASIS,
        (_, true) => SpPalette::FOCUS_INK,
        (Destructive, false) => DESTRUCTIVE_INK,
        (ReadOnly, false) => SpPalette::GREYNEUTRAL_11,
        (Normal, false) => SpPalette::GREYNEUTRAL_12,
    };
    (surface, ink)
}

pub(super) fn paint_gear_row_face(
    p: &Painter,
    rect: Rect,
    tone: GearRowTone,
    focused: bool,
    glow: f32,
) -> Color32 {
    let (surface, ink) = face_colors(tone, focused, glow);
    if surface != Color32::TRANSPARENT {
        p.rect_filled(rect, CornerRadius::ZERO, surface);
    }
    ink
}

pub(super) fn paint_gear_context_chevron(p: &Painter, cell: Rect, s: f32) {
    let at = pos2(cell.right() - 13.0 * s, cell.center().y);
    p.line(
        vec![
            at + vec2(-2.0 * s, -4.0 * s),
            at + vec2(2.0 * s, 0.0),
            at + vec2(-2.0 * s, 4.0 * s),
        ],
        Stroke::new((1.4 * s).max(1.0), SpPalette::GREYNEUTRAL_11),
    );
}

#[cfg(test)]
#[test]
fn gear_row_face_keeps_focus_hover_and_readonly_colors_distinct() {
    use GearRowTone::*;
    assert_eq!(
        face_colors(Normal, true, 0.5),
        (SpPalette::FOCUS_BG, SpPalette::FOCUS_INK)
    );
    assert_eq!(
        face_colors(ReadOnly, true, 0.0),
        (SpPalette::FOCUS_BG, SpPalette::FOCUS_INK)
    );
    assert_eq!(
        face_colors(ReadOnly, false, 0.0),
        (Color32::TRANSPARENT, SpPalette::GREYNEUTRAL_11)
    );
    assert_eq!(
        face_colors(ReadOnly, false, 1.0),
        face_colors(ReadOnly, false, 0.0),
        "read-only hovered without focus must not advertise an actionable face"
    );
    assert_eq!(
        face_colors(Destructive, true, 1.0),
        (SpPalette::DESTRUCTIVE_RED, SpPalette::HIGH_EMPHASIS)
    );
    assert_eq!(
        face_colors(Destructive, false, 0.0),
        (Color32::TRANSPARENT, DESTRUCTIVE_INK)
    );
    assert_eq!(
        face_colors(Primary, true, 0.0),
        (SpPalette::PLAY_GREEN, SpPalette::FOCUS_INK)
    );
    assert_eq!(
        face_colors(Primary, false, 1.0),
        (Color32::from_rgb(63, 140, 49), SpPalette::GREYNEUTRAL_1)
    );
    assert_eq!(
        face_colors(Normal, false, 0.5).0,
        SpPalette::GREYNEUTRAL_7.gamma_multiply(0.5)
    );
    assert_eq!(face_colors(Normal, false, 2.0).0, SpPalette::GREYNEUTRAL_7);
}

#[cfg(test)]
#[test]
fn gear_primary_and_destructive_labels_meet_contrast_in_every_face() {
    use crate::bigpicture::steam_skin::wcag_contrast_ratio;

    for (name, tone) in [
        ("primary", GearRowTone::Primary),
        ("destructive", GearRowTone::Destructive),
        ("read-only", GearRowTone::ReadOnly),
    ] {
        for focused in [false, true] {
            // The idle transparent face shows the compact modal's background.
            // Fully hovered is the lightest unfocused background in this path.
            for glow in [0.0, 1.0] {
                let (face, ink) = face_colors(tone, focused, glow);
                let bg = if face == Color32::TRANSPARENT {
                    SpPalette::GREYNEUTRAL_6
                } else {
                    face
                };
                let ratio = wcag_contrast_ratio(ink, bg);
                assert!(
                    ratio >= 4.5,
                    "{name} (focused={focused}, glow={glow}) has contrast {ratio:.2}:1"
                );
            }
        }
    }
}
