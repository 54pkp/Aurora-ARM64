//! M5 OSK visual primitives. The existing host owns geometry, IDs, Focus,
//! releases, extended keys, IME, KeyOp dispatch and draft semantics.

use egui::{Align2, Color32, Painter, Rect, Stroke, StrokeKind, pos2, vec2};
use i18n::t;
use ui::widgets as w;

use super::super::paint::{self, GlyphFamily};
use super::super::steam_skin::SpOskPalette;
use super::super::steam_skin_osk::OskSkinColors;
use super::glyphs::{GlyphStyle, SteamGlyph, paint_glyph};
use super::primitives::{rect_is_finite, sanitize_scale};

#[derive(Clone, Copy)]
pub(crate) enum SteamOskKeyKind {
    Character,
    Modifier,
    OneShotShift,
    ToggleOn,
}

pub(crate) struct SteamOskHostKey<'a> {
    pub label: &'a str,
    pub secondary_label: Option<&'a str>,
    pub badge: Option<SteamGlyph>,
    pub kind: SteamOskKeyKind,
}

fn remap_face(glyph: SteamGlyph, family: GlyphFamily, swapped_ab: bool) -> SteamGlyph {
    // The Nintendo glyph backend already exchanges face A/B by convention.
    // Honor the actual host switch exactly once without relabeling X/Y.
    if swapped_ab == matches!(family, GlyphFamily::Nintendo) {
        return glyph;
    }
    match glyph {
        SteamGlyph::FaceConfirm => SteamGlyph::FaceBack,
        SteamGlyph::FaceBack => SteamGlyph::FaceConfirm,
        other => other,
    }
}

fn cap_colors(
    kind: SteamOskKeyKind, focused: bool, touched: bool, colors: &OskSkinColors,
) -> (Color32, Color32, Color32, GlyphStyle) {
    if focused {
        return (colors.key_focused, colors.key_focus_text, colors.border_subtle, GlyphStyle::TabFlank);
    }
    if touched {
        return (colors.key_accent, Color32::WHITE, Color32::WHITE, GlyphStyle::FooterLight);
    }
    let (fill, ink, secondary) = match kind {
        SteamOskKeyKind::Character => (colors.key_idle, colors.key_text, colors.key_secondary_text),
        SteamOskKeyKind::Modifier => (colors.key_modifier, colors.key_text, colors.key_secondary_text),
        SteamOskKeyKind::OneShotShift => (colors.key_oneshot_shift, colors.key_text, colors.key_secondary_text),
        SteamOskKeyKind::ToggleOn => (colors.key_accent, SpOskPalette::DARK_TEXT, SpOskPalette::DARK_TEXT),
    };
    (fill, ink, secondary, GlyphStyle::TabFlank)
}

/// Paint within the exact host rectangle and clip. Never registers a widget
/// or handles input; the existing renderer supplies focus and touch visuals.
#[allow(clippy::too_many_arguments)]
pub(crate) fn paint_host_cap(
    p: &Painter,
    rect: Rect,
    cap: SteamOskHostKey<'_>,
    colors: &OskSkinColors,
    focused: bool,
    touched: bool,
    family: Option<GlyphFamily>,
    swapped_ab: bool,
    scale: f32,
) {
    if !rect_is_finite(rect) || !rect.is_positive() {
        return;
    }
    let clip = rect.intersect(p.clip_rect());
    if !clip.is_positive() {
        return;
    }
    let p = p.with_clip_rect(clip);
    let s = sanitize_scale(scale);
    let (fill, ink, secondary_ink, glyph_style) = cap_colors(cap.kind, focused, touched, colors);
    let radius = paint::radius(2.0 * s);
    p.rect_filled(rect, radius, fill);
    if focused {
        p.rect_stroke(rect, radius, Stroke::new((2.0 * s).max(1.5), colors.key_accent), StrokeKind::Inside);
    }
    if let Some(label) = cap.secondary_label {
        // Only a dual-legend character key has a shifted symbol. Auxiliary
        // captions (IME/action hints, for example) keep their own styling.
        let shifted_symbol = matches!(cap.kind, SteamOskKeyKind::Character)
            && cap.label.chars().count() == 1
            && label.chars().count() == 1
            && label != cap.label;
        let (x, align, size) = if shifted_symbol {
            (rect.right() - 6.0 * s, Align2::RIGHT_TOP, 14.0 * s)
        } else {
            (rect.left() + 6.0 * s, Align2::LEFT_TOP, (11.0 * s).clamp(9.0, 14.0))
        };
        p.text(pos2(x, rect.top() + 4.0 * s), align, label, w::font_medium(size), secondary_ink);
    }
    let family = family.filter(|family| *family != GlyphFamily::Keyboard);
    let mut badge_w = 0.0;
    if let Some((glyph, family)) = cap.badge.zip(family)
        && rect.width() >= 34.0 * s
    {
        badge_w = 22.0 * s;
        let box_rect = Rect::from_center_size(
            pos2(rect.left() + badge_w * 0.5 + 4.0 * s, rect.center().y), vec2(18.0 * s, 18.0 * s),
        );
        paint_glyph(&p, box_rect, remap_face(glyph, family, swapped_ab), family, glyph_style, s);
    }
    let single = cap.label.chars().count() == 1;
    let mut size = if single { (20.0 * s).clamp(14.0, 26.0) } else { (14.0 * s).clamp(10.0, 18.0) };
    if !single {
        let width = p.layout_no_wrap(cap.label.to_owned(), w::font_semibold(size), ink).size().x;
        let cap = (rect.width() - 8.0 * s - badge_w).max(1.0);
        if width > cap {
            size = (size * cap / width).clamp(9.0, size);
        }
    }
    p.text(pos2(rect.center().x + badge_w * 0.5, rect.center().y), Align2::CENTER_CENTER,
        cap.label, w::font_semibold(size), ink);
}

/// True when vector hints were painted. Return false for keyboard input,
/// invalid geometry or an insufficient strip; the host keeps its old hints.
#[allow(clippy::too_many_arguments)]
pub(crate) fn paint_host_hints(
    p: &Painter,
    rect: Rect,
    colors: &OskSkinColors,
    family: Option<GlyphFamily>,
    swapped_ab: bool,
    go_label: Option<&str>,
    back_label: &str,
    scale: f32,
) -> bool {
    let Some(family) = family.filter(|family| *family != GlyphFamily::Keyboard) else {
        return false;
    };
    if !rect_is_finite(rect) || !rect.is_positive() || !rect.intersect(p.clip_rect()).is_positive() {
        return false;
    }

    let s = sanitize_scale(scale);
    let font = w::font((13.0 * s).clamp(10.0, 17.0));
    let badge = (18.0 * s).clamp(12.0, 24.0);
    let gap = 6.0 * s;
    let item_gap = 18.0 * s;
    let mut items: Vec<(&[SteamGlyph], &str)> = vec![
        (&[SteamGlyph::FaceY], t!("Space")),
        (&[SteamGlyph::Lb, SteamGlyph::Rb], t!("Move cursor")),
        (&[SteamGlyph::FaceX], t!("Delete")),
        (&[SteamGlyph::FaceBack], back_label),
    ];
    if let Some(go) = go_label { items.push((&[SteamGlyph::Rt], go)); }
    let widths: Vec<_> = items.iter().map(|(glyphs, label)| {
        glyphs.len() as f32 * (badge + 2.0 * s) + gap
            + p.layout_no_wrap((*label).to_owned(), font.clone(), colors.key_secondary_text).size().x
    }).collect();
    let total = widths.iter().sum::<f32>() + item_gap * items.len().saturating_sub(1) as f32;
    if total > rect.width() || badge > rect.height() {
        return false;
    }
    let p = p.with_clip_rect(rect);
    let mut x = rect.center().x - total * 0.5;
    for ((glyphs, label), width) in items.into_iter().zip(widths) {
        let cy = rect.center().y;
        let mut at = x;
        for &glyph in glyphs {
            let badge_rect = Rect::from_center_size(pos2(at + badge * 0.5, cy), vec2(badge, badge));
            paint_glyph(&p, badge_rect, remap_face(glyph, family, swapped_ab), family, GlyphStyle::TabFlank, s);
            at += badge + 2.0 * s;
        }
        p.text(pos2(at + gap, cy), Align2::LEFT_CENTER, label, font.clone(), colors.key_secondary_text);
        x += width + item_gap;
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    fn has_text(shape: &egui::Shape, target: &str) -> bool {
        match shape {
            egui::Shape::Text(s) => s.galley.text() == target,
            egui::Shape::Vec(shapes) => shapes.iter().any(|shape| has_text(shape, target)),
            _ => false,
        }
    }

    #[test]
    fn w09_steam_osk_shift_legend_is_upper_right_at_14pt_and_action_hint_stays_left() {
        fn painted_text(shape: &egui::Shape, target: &str) -> Option<(Rect, f32)> {
            match shape {
                egui::Shape::Text(t) if t.galley.text() == target => Some((
                    Rect::from_min_size(t.pos, t.galley.size()),
                    t.galley.job.sections.first()?.format.font_id.size,
                )),
                egui::Shape::Vec(children) => children.iter().find_map(|s| painted_text(s, target)),
                _ => None,
            }
        }
        let ctx = egui::Context::default();
        let mut fonts = egui::FontDefinitions::default();
        let proportional = fonts.families[&egui::FontFamily::Proportional].clone();
        for family in [w::font_medium(14.0).family, w::font_semibold(20.0).family] {
            fonts.families.insert(family, proportional.clone());
        }
        ctx.set_fonts(fonts);
        let viewport = Rect::from_min_size(pos2(0.0, 0.0), vec2(1280.0, 720.0));
        let colors = OskSkinColors::default();
        for (s, focused) in [(1.0, false), (1.0, true), (1.25, false)] {
            let key = Rect::from_min_size(pos2(100.0, 200.0), vec2(64.0 * s, 44.0 * s));
            let action = key.translate(vec2(120.0, 0.0));
            let mut out = ctx.run_ui(
                egui::RawInput { screen_rect: Some(viewport), ..Default::default() },
                |ui| {
                    for (rect, cap) in [
                        (key, SteamOskHostKey {
                            label: "1", secondary_label: Some("!"), badge: None,
                            kind: SteamOskKeyKind::Character,
                        }),
                        (action, SteamOskHostKey {
                            label: "Go", secondary_label: Some("Hint"), badge: None,
                            kind: SteamOskKeyKind::Modifier,
                        }),
                    ] {
                        paint_host_cap(ui.painter(), rect, cap, &colors, focused, false, None, false, s);
                    }
                },
            );
            out.textures_delta.clear();
            let painted = |name: &str| {
                out.shapes.iter().find_map(|v| painted_text(&v.shape, name)).expect("painted legend")
            };
            let (main, _) = painted("1");
            let (shift, shift_size) = painted("!");
            let (hint, hint_size) = painted("Hint");
            assert_eq!(shift_size, 14.0 * s);
            assert!((shift.right() - (key.right() - 6.0 * s)).abs() <= 1.0);
            assert!(key.contains_rect(shift) && shift.left() > main.right() && shift.top() < main.top());
            assert_eq!(hint_size, (11.0 * s).clamp(9.0, 14.0));
            assert!((hint.left() - (action.left() + 6.0 * s)).abs() <= 1.0 && action.contains_rect(hint));
        }
    }

    #[test]
    fn host_cap_and_hint_paint_the_same_back_mapping_and_leave_keyboard_fallback() {
        let ctx = egui::Context::default();
        let viewport = Rect::from_min_size(pos2(0.0, 0.0), vec2(1280.0, 720.0));
        let cap = Rect::from_min_size(pos2(100.0, 480.0), vec2(140.0, 44.0));
        let hint = Rect::from_min_size(pos2(100.0, 440.0), vec2(840.0, 28.0));
        let colors = OskSkinColors::default();
        assert_eq!(cap_colors(SteamOskKeyKind::Modifier, false, false, &colors).0, Color32::BLACK);
        assert_eq!(cap_colors(SteamOskKeyKind::Character, false, false, &colors).0, colors.key_idle);
        assert_eq!(cap_colors(SteamOskKeyKind::OneShotShift, false, false, &colors).0, colors.key_oneshot_shift);
        assert_eq!(cap_colors(SteamOskKeyKind::ToggleOn, false, false, &colors).0, colors.key_accent);
        for swapped in [false, true] {
            for hints in [false, true] {
                let mut out = ctx.run_ui(
                    egui::RawInput { screen_rect: Some(viewport), ..Default::default() },
                    |ui| {
                        let p = ui.painter();
                        if hints {
                            assert!(!paint_host_hints(p, hint, &colors, None, swapped, None, "Cancel", 1.0));
                            assert!(!paint_host_hints(p, cap, &colors, Some(GlyphFamily::Xbox), swapped, None, "Cancel", 1.0));
                            assert!(paint_host_hints(p, hint, &colors, Some(GlyphFamily::Xbox), swapped, Some("Done"), "Cancel", 1.0));
                        } else {
                            paint_host_cap(p, cap, SteamOskHostKey {
                                label: "Hide", secondary_label: None,
                                badge: Some(SteamGlyph::FaceBack), kind: SteamOskKeyKind::Modifier,
                            }, &colors, false, false, Some(GlyphFamily::Xbox), swapped, 1.0);
                        }
                    },
                );
                out.textures_delta.clear();
                let expected = if swapped { "A" } else { "B" };
                let wrong = if swapped { "B" } else { "A" };
                assert!(out.shapes.iter().any(|shape| has_text(&shape.shape, expected)));
                assert!(!out.shapes.iter().any(|shape| has_text(&shape.shape, wrong)));
                if hints {
                    assert!(out.shapes.iter().any(|shape| has_text(&shape.shape, "Cancel")));
                    assert!(out.shapes.iter().any(|shape| has_text(&shape.shape, "X")));
                    assert!(out.shapes.iter().any(|shape| has_text(&shape.shape, "Y")));
                }
            }
        }
    }
}
