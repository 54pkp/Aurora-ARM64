//! Shared ink-only painter for Steam's real Symbols and Emoji caps.
//! App-owned hit targets, input/IME guards and actions never enter this module.

use egui::{Align2, Color32, FontFamily, FontId, Galley, Painter, Pos2, Rect};
use std::sync::Arc;

// Local, account-free subset for the Steam default overlay. Text fallback
// names describe the same scalar; they are never sent to the field.
pub(crate) const STEAM_EMOJI_KEYS: [[(char, &str); 8]; 3] = [
    [
        ('😀', "Grin"),
        ('🙂', "Smile"),
        ('😂', "Laugh"),
        ('😉', "Wink"),
        ('😎', "Cool"),
        ('🤔', "Think"),
        ('🙁', "Sad"),
        ('😢', "Tear"),
    ],
    [
        ('👍', "Like"),
        ('👎', "Dislike"),
        ('👏', "Clap"),
        ('👋', "Wave"),
        ('🎉', "Party"),
        ('🔥', "Fire"),
        ('⭐', "Star"),
        ('💡', "Idea"),
    ],
    [
        ('🐱', "Cat"),
        ('🐶', "Dog"),
        ('🍎', "Apple"),
        ('🍕', "Pizza"),
        ('⚽', "Ball"),
        ('🎮', "Game"),
        ('🚀', "Rocket"),
        ('🌈', "Rainbow"),
    ],
];

pub(crate) const STEAM_SYMBOL_KEYS: [[char; 8]; 3] = [
    ['7', '8', '9', '0', '.', '+', '-', '='],
    ['4', '5', '6', '*', '/', '(', ')', '@'],
    ['1', '2', '3', '#', '$', '%', '&', '?'],
];

fn centered_ink(rect: Rect, galley: Arc<Galley>) -> Option<(Pos2, Arc<Galley>)> {
    let pos = Align2::CENTER_CENTER
        .anchor_size(rect.center(), galley.size())
        .min;
    let ink = galley.mesh_bounds.translate(pos.to_vec2());
    (ink.is_finite() && ink.is_positive() && rect.contains_rect(ink)).then_some((pos, galley))
}

// A missing named family can panic on a font lookup. Review the real family
// registry and the whole string before any layout, including display fallback.
fn has_complete_glyphs(p: &Painter, family: &FontFamily, size: f32, text: &str) -> bool {
    !text.is_empty()
        && p.fonts_mut(|fonts| {
            fonts.families().contains(family)
                && fonts.has_glyphs(&FontId::new(size, family.clone()), text)
        })
}

fn fit_fallback(
    p: &Painter,
    rect: Rect,
    name: &str,
    scale: f32,
    ink: Color32,
    family: &FontFamily,
) -> Option<(Pos2, Arc<Galley>)> {
    // Do not turn arbitrary controls/whitespace into a fallback cap.
    if name.trim().is_empty() || name.chars().any(char::is_control) {
        return None;
    }
    let size = (14.0 * scale).clamp(10.0, 18.0);
    if !has_complete_glyphs(p, family, size, name) {
        return None;
    }
    let target = (rect.width() - 8.0 * scale).max(1.0);
    let initial = p.layout_no_wrap(name.to_owned(), FontId::new(size, family.clone()), ink);
    if initial.size().x > target {
        let smaller = (size * target / initial.size().x).clamp(9.0, size);
        // Re-probe the actual fitted face; a size-dependent strike may differ.
        if !has_complete_glyphs(p, family, smaller, name) {
            return None;
        }
        let fitted = p.layout_no_wrap(name.to_owned(), FontId::new(smaller, family.clone()), ink);
        centered_ink(rect, fitted)
    } else {
        centered_ink(rect, initial)
    }
}

fn label_layout(
    p: &Painter,
    rect: Rect,
    glyph: &str,
    fallback: Option<&str>,
    scale: f32,
    ink: Color32,
    fallback_family: FontFamily,
) -> Option<(Pos2, Arc<Galley>)> {
    if !rect.is_finite() || !rect.is_positive() {
        return None;
    }
    let scale = if scale.is_finite() && scale > 0.0 {
        scale
    } else {
        1.0
    };
    let size = (16.0 * scale).clamp(12.0, 24.0);
    let primary = FontFamily::Proportional;
    // Font cmap support alone does not guarantee visible ink: color/bitmap
    // strikes can be absent or clipped. Never paint a replacement-glyph box.
    // Keep covered caps on the primary face. Only a missing or non-fitting
    // glyph gets one chance in the registered alternate before using its name.
    for family in
        std::iter::once(&primary).chain((fallback_family != primary).then_some(&fallback_family))
    {
        if has_complete_glyphs(p, family, size, glyph) {
            let galley = p.layout_no_wrap(glyph.to_owned(), FontId::new(size, family.clone()), ink);
            if let Some(placed) = centered_ink(rect, galley) {
                return Some(placed);
            }
        }
    }
    // egui's has_glyphs consults font cmaps, explicitly not GlyphRasterizers.
    // Aurora registers color-only emoji faces as rasterizers. For an exact
    // curated scalar/name pair only, inspect the actual color glyph allocation
    // before dropping to its name. Ordinary missing-glyph boxes are not color
    // glyphs; do not relax the cmap requirement for symbols or fallback text.
    let mut scalars = glyph.chars();
    if let Some(ch) = scalars.next()
        && scalars.next().is_none()
        && STEAM_EMOJI_KEYS.iter().flatten().any(|&(key, name)| key == ch && fallback == Some(name))
    {
        for family in std::iter::once(&primary).chain((fallback_family != primary).then_some(&fallback_family)) {
            if !p.fonts_mut(|fonts| fonts.families().contains(family)) {
                continue;
            }
            let galley = p.layout_no_wrap(glyph.to_owned(), FontId::new(size, family.clone()), ink);
            let mut glyphs = galley.rows.iter().flat_map(|row| row.row.glyphs.iter());
            let color_ink = !galley.elided && glyphs.next().is_some_and(|g| {
                g.chr == ch && g.is_color && !g.uv_rect.is_nothing()
            }) && glyphs.next().is_none();
            if color_ink && let Some(placed) = centered_ink(rect, galley) {
                return Some(placed);
            }
        }
    }
    let try_name = |name: &str| {
        fit_fallback(p, rect, name, scale, ink, &fallback_family).or_else(|| {
            (fallback_family != primary)
                .then(|| fit_fallback(p, rect, name, scale, ink, &primary))
                .flatten()
        })
    };
    if let Some(placed) = fallback.and_then(|name| try_name(name)) {
        return Some(placed);
    }
    // A single printable scalar without a usable name can still identify
    // itself without inventing glyph art. This label is paint-only.
    let mut chars = glyph.chars();
    let ch = chars.next()?;
    if chars.next().is_none() && !ch.is_control() && !ch.is_whitespace() {
        return try_name(&format!("U+{:04X}", ch as u32));
    }
    None
}

pub(crate) fn paint_label(
    p: &Painter,
    rect: Rect,
    glyph: &str,
    fallback: Option<&str>,
    scale: f32,
    ink: Color32,
    fallback_family: FontFamily,
) {
    if !rect.is_finite() {
        return;
    }
    let clip = rect.intersect(p.clip_rect());
    if !clip.is_positive() {
        return;
    }
    if let Some((at, galley)) = label_layout(p, rect, glyph, fallback, scale, ink, fallback_family)
    {
        p.with_clip_rect(clip).galley(at, galley, ink);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui::{FontData, FontDefinitions, pos2, vec2};

    fn text_only() -> egui::Context {
        let ctx = egui::Context::default();
        // Do not assume device emoji/color fonts; use the repo ordinary face.
        let mut defs = FontDefinitions::empty();
        defs.font_data.insert(
            "text".into(),
            Arc::new(FontData::from_static(include_bytes!(
                "../../../../../crates/ui/assets/fonts/Inter-Regular.ttf"
            ))),
        );
        defs.families
            .entry(FontFamily::Proportional)
            .or_default()
            .push("text".into());
        ctx.set_fonts(defs);
        ctx
    }

    #[test]
    fn real_extra_keys_select_visible_ink_and_same_scalar_name() {
        let ctx = text_only();
        let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
            let p = ui.painter();
            let rect = Rect::from_min_size(pos2(10.0, 10.0), vec2(64.0, 44.0));
            let choose = |glyph, fallback, family| {
                label_layout(p, rect, glyph, fallback, 1.0, Color32::WHITE, family)
                    .map(|(_, g)| g.job.text.clone())
            };
            assert_eq!(
                choose("7", None, FontFamily::Proportional).as_deref(),
                Some("7")
            );
            assert_eq!(
                choose("🌈", Some("Rainbow"), FontFamily::Proportional).as_deref(),
                Some("Rainbow")
            );
            assert_eq!(
                choose(
                    "🌈",
                    Some("Rainbow"),
                    FontFamily::Name("not-installed".into())
                )
                .as_deref(),
                Some("Rainbow")
            );
            // A fallback string itself lacking complete glyphs is not valid
            // display ink, even if the layout returns a positive tofu mesh.
            assert_eq!(
                choose("🌈", Some("🌈"), FontFamily::Proportional).as_deref(),
                Some("U+1F308")
            );
            assert_eq!(
                choose("🌈", None, FontFamily::Proportional).as_deref(),
                Some("U+1F308")
            );
            assert!(p.fonts_mut(|f| f.has_glyph(&FontId::proportional(16.0), ' ')));
            assert!(choose(" ", None, FontFamily::Proportional).is_none());
            assert_eq!(
                choose(" ", Some("Space"), FontFamily::Proportional).as_deref(),
                Some("Space")
            );
            let tiny = Rect::from_min_size(rect.min, vec2(1.0, 1.0));
            assert!(
                label_layout(
                    p,
                    tiny,
                    "🌈",
                    Some("Rainbow"),
                    1.0,
                    Color32::WHITE,
                    FontFamily::Proportional
                )
                .is_none()
            );
        });
        // The test creates a text galley but never uploads its atlas delta.
        out.textures_delta.clear();
    }

    #[test]
    fn extra_cap_uses_original_ink_from_a_registered_alternate_face() {
        let ctx = egui::Context::default();
        let mut defs = FontDefinitions::default();
        let alternate = FontFamily::Name("fixture-emoji".into());
        let (glyph, fallback) = if defs.font_data.contains_key("NotoEmoji-Regular") {
            let emoji_faces = defs.families[&FontFamily::Proportional].clone();
            defs.families.insert(alternate.clone(), emoji_faces);
            defs.font_data.insert(
                "text-only".into(),
                Arc::new(FontData::from_static(include_bytes!(
                    "../../../../../crates/ui/assets/fonts/Inter-Regular.ttf"
                ))),
            );
            defs.families
                .insert(FontFamily::Proportional, vec!["text-only".into()]);
            ("\u{1f308}", "Rainbow")
        } else {
            // `tools/steam-ui-headless` builds egui without `default_fonts` or
            // `monochrome_emoji_fonts`, so `FontDefinitions::default()` is empty.
            // Pair two repo-bundled faces where primary covers ASCII fallback
            // text but lacks `\u{2295}`, while the registered alternate covers it.
            defs.font_data.insert(
                "text-only".into(),
                Arc::new(FontData::from_static(include_bytes!(
                    "../../../../../crates/ui/assets/fonts/Geist-Bold.ttf"
                ))),
            );
            defs.font_data.insert(
                "alternate-symbols".into(),
                Arc::new(FontData::from_static(include_bytes!(
                    "../../../../../crates/ui/assets/fonts/Inter-Regular.ttf"
                ))),
            );
            defs.families
                .insert(FontFamily::Proportional, vec!["text-only".into()]);
            defs.families
                .insert(alternate.clone(), vec!["alternate-symbols".into()]);
            ("\u{2295}", "Plus")
        };
        ctx.set_fonts(defs);
        let rect = Rect::from_min_size(pos2(10.0, 10.0), vec2(64.0, 44.0));
        let mut frame = ctx.run_ui(egui::RawInput::default(), |ui| {
            let p = ui.painter();
            assert!(!has_complete_glyphs(
                p,
                &FontFamily::Proportional,
                16.0,
                glyph
            ));
            assert!(has_complete_glyphs(p, &alternate, 16.0, glyph));
            paint_label(
                p,
                rect,
                glyph,
                Some(fallback),
                1.0,
                Color32::WHITE,
                alternate.clone(),
            );
        });
        frame.textures_delta.clear();
        let labels: Vec<_> = frame
            .shapes
            .iter()
            .filter_map(|shape| match &shape.shape {
                egui::Shape::Text(t) => Some(t.galley.job.text.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(labels, vec![glyph]);
    }

    #[test]
    fn curated_color_rasterizer_only_glyph_is_admitted_without_tofu() {
        let ctx = text_only();
        // Real egui color fallback API, but no device font or downloaded art.
        // The bitmap is deliberately synthetic; the scalar is the real cap.
        ctx.add_glyph_rasterizer(egui::GlyphRasterizer::new("osk-fixture-color-only", |req| {
            let (size, is_color) = match req.cluster {
                "\u{1f642}" => (12, true),   // Smile, color-only
                "\u{1f914}" => (12, false),  // Think, not verified color ink
                "\u{1f602}" => (120, true),  // Laugh, outside cap
                "\u{1f4a9}" => (12, true),   // Not in the curated panel
                _ => return None,
            };
            Some(egui::RasterizedGlyph {
                bitmap: egui::GlyphBitmap {
                    image: egui::ColorImage::filled([size, size], Color32::RED),
                    offset_px: vec2(0.0, -(size as f32 * 0.85)),
                    is_color,
                },
                advance_px: req.font_size_px,
            })
        }));
        let rect = Rect::from_min_size(pos2(10.0, 10.0), vec2(64.0, 44.0));
        let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
            let p = ui.painter();
            let family = FontFamily::Proportional;
            let smile = "\u{1f642}";
            assert!(!has_complete_glyphs(p, &family, 16.0, smile));
            let probe = p.layout_no_wrap(smile.to_owned(), FontId::proportional(16.0), Color32::WHITE);
            let glyph = &probe.rows[0].row.glyphs[0];
            assert_eq!(glyph.chr, '\u{1f642}');
            assert!(glyph.is_color && !glyph.uv_rect.is_nothing());
            let (at, chosen) = label_layout(p, rect, smile, Some("Smile"), 1.0, Color32::WHITE, family.clone()).unwrap();
            assert_eq!(chosen.job.text, smile);
            assert!(rect.contains_rect(chosen.mesh_bounds.translate(at.to_vec2())));
            for (glyph, fallback) in [
                ("\u{1f914}", "Think"), ("\u{1f641}", "Sad"),
                ("\u{1f602}", "Laugh"), ("\u{1f4a9}", "Unlisted"),
            ] {
                assert!(!has_complete_glyphs(p, &family, 16.0, glyph));
                let (_, chosen) = label_layout(p, rect, glyph, Some(fallback), 1.0, Color32::WHITE, family.clone()).unwrap();
                assert_eq!(chosen.job.text, fallback);
            }
            paint_label(p, rect, smile, Some("Smile"), 1.0, Color32::WHITE, family);
        });
        assert!(out.shapes.iter().any(|s| matches!(&s.shape, egui::Shape::Text(t)
            if t.galley.job.text == "\u{1f642}" && t.galley.rows[0].row.glyphs[0].is_color)));
        out.textures_delta.clear();
    }

    #[test]
    fn clipped_cap_paints_only_inside_existing_painter_clip() {
        let ctx = text_only();
        let rect = Rect::from_min_size(pos2(10.0, 10.0), vec2(64.0, 44.0));
        let clip = Rect::from_min_max(pos2(40.0, 0.0), pos2(100.0, 100.0));
        let mut frame = ctx.run_ui(egui::RawInput::default(), |ui| {
            paint_label(
                &ui.painter().with_clip_rect(clip),
                rect,
                "🌈",
                Some("Rainbow"),
                f32::NAN,
                Color32::WHITE,
                FontFamily::Name("not-installed".into()),
            );
        });
        // The test only inspects the clipped text shapes; drop atlas uploads
        // deliberately instead of tripping epaint's unapplied-delta guard.
        frame.textures_delta.clear();
        let text_shapes: Vec<_> = frame
            .shapes
            .iter()
            .filter_map(|shape| match &shape.shape {
                egui::Shape::Text(t) if t.galley.job.text == "Rainbow" => Some(shape.clip_rect),
                _ => None,
            })
            .collect();
        assert_eq!(text_shapes, vec![rect.intersect(clip)]);
    }
}
