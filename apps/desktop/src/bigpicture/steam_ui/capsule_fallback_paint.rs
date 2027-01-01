// Shared no-art and resting-capsule pieces; image loading and interactive effects remain at the caller.

fn paint_capsule_resting_shadow(p: &Painter, shown: Rect, cr: CornerRadius, s: f32) {
    // Settled neighbours need a soft silhouette, not a tessellated blur perimeter.
    p.rect_filled(shown.translate(vec2(0.0, 5.0 * s)).expand(3.0 * s), cr, Color32::from_black_alpha(26));
    p.rect_filled(shown.translate(vec2(0.0, 3.0 * s)).expand(s), cr, Color32::from_black_alpha(52));
}

fn paint_unloaded_capsule_background(p: &Painter, shown: Rect, cr: CornerRadius) {
    p.rect_filled(shown, cr, SpPalette::GREYNEUTRAL_6);
    w::gradient(p, shown, SpPalette::GREYNEUTRAL_6, SpPalette::GREYNEUTRAL_3, false);
}

fn capsule_default_keyline(width: f32) -> Stroke {
    Stroke::new(width, Color32::from_rgba_unmultiplied(6, 10, 14, 115))
}

/// Lay out confirmed-missing title ink against the complete card, not its
/// currently visible slice. The caller already fenced the art draw decision.
pub(super) fn paint_missing_home_capsule_title(
    p: &Painter, bounds: Rect, title: &str, mut font: FontId, ink: Color32,
) {
    let clip = p.clip_rect().intersect(bounds);
    if !rect_is_finite(bounds) || !clip.is_positive() || bounds.width() < 1.0 {
        return;
    }

    // Reserve at most two whole rows. Reflow on card resize, not scroll clip,
    // and keep the ordinary one-row appearance when the title already fits.
    let row_height = p.fonts_mut(|fonts| fonts.row_height(&font));
    if !(row_height.is_finite() && row_height > 0.0) {
        return;
    }
    if row_height > bounds.height() {
        font.size *= bounds.height() / row_height;
    }
    let p = p.with_clip_rect(clip);
    let one = paint::layout_line(&p, title, font.clone(), ink, bounds.width());
    let galley = if one.elided && 2.0 * row_height <= bounds.height() {
        let two = paint::wrapped_galley(&p, title, font, ink, bounds.width(), 2);
        // Layout may round row height or select fallback metrics. Never
        // submit a second row if either axis cannot actually fit its ink.
        if two.size().y <= bounds.height() && two.size().x <= bounds.width() {
            two
        } else {
            one
        }
    } else {
        one
    };
    if galley.size().y <= bounds.height() && galley.size().x <= bounds.width() {
        paint::line_galley(&p, bounds.center(), Align2::CENTER_CENTER, title, galley, ink);
    }
}
