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
