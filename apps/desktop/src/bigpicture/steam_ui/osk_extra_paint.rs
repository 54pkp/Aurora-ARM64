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
    (ink.is_positive() && rect.contains_rect(ink)).then_some((pos, galley))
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
    let font = FontId::proportional((16.0 * scale).clamp(12.0, 24.0));
    // Font cmap support alone is not visible ink: color/bitmap strikes can
    // be absent or clipped at the actual face size. Do not select tofu.
    if p.fonts_mut(|fonts| fonts.has_glyphs(&font, glyph)) {
        let galley = p.layout_no_wrap(glyph.to_owned(), font, ink);
        if let Some(placed) = centered_ink(rect, galley) {
            return Some(placed);
        }
    }
    let name = fallback?;
    let size = (14.0 * scale).clamp(10.0, 18.0);
    let target = (rect.width() - 8.0 * scale).max(1.0);
    let initial = p.layout_no_wrap(
        name.to_owned(),
        FontId::new(size, fallback_family.clone()),
        ink,
    );
    if initial.size().x > target {
        let smaller = (size * target / initial.size().x).clamp(9.0, size);
        let fit = p.layout_no_wrap(name.to_owned(), FontId::new(smaller, fallback_family), ink);
        centered_ink(rect, fit)
    } else {
        centered_ink(rect, initial)
    }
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

    #[test]
    fn full_font_coverage_is_not_required_to_label_real_extra_keys() {
        let ctx = egui::Context::default();
        // Restrict this fixture to the repo's ordinary text font. Device
        // emoji fonts, font bridges and color faces are not assumed.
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
        let mut frame = ctx.run_ui(egui::RawInput::default(), |ui| {
            let p = ui.painter();
            let rect = Rect::from_min_size(pos2(10.0, 10.0), vec2(44.0, 44.0));
            let choose = |glyph, fallback| {
                label_layout(
                    p,
                    rect,
                    glyph,
                    fallback,
                    1.0,
                    Color32::WHITE,
                    FontFamily::Proportional,
                )
                .map(|(_, g)| g.job.text.clone())
            };
            assert_eq!(choose("7", None).as_deref(), Some("7"));
            assert_eq!(choose("🌈", Some("Rainbow")).as_deref(), Some("Rainbow"));
            // Space has a cmap entry but no visible ink. Exercise the same
            // decision point rather than fabricating device Emoji evidence.
            assert!(p.fonts_mut(|f| f.has_glyph(&FontId::proportional(16.0), ' ')));
            assert!(choose(" ", None).is_none());
            assert_eq!(choose(" ", Some("Space")).as_deref(), Some("Space"));
            let tiny = Rect::from_min_size(rect.min, vec2(1.0, 1.0));
            assert!(
                label_layout(
                    p,
                    tiny,
                    "7",
                    None,
                    1.0,
                    Color32::WHITE,
                    FontFamily::Proportional
                )
                .is_none()
            );
        });
        frame.textures_delta.clear();
    }
}
