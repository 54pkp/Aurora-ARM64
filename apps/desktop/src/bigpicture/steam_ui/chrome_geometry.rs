// Pure geometry and chrome divider used by desktop and the headless fixture.

/// Clamp scale safely into `0.5..=4.0` (fallback `1.0` for NaN/Inf/<=0).
#[inline]
pub(crate) fn sanitize_scale(scale: f32) -> f32 {
    if scale.is_finite() && scale > 0.0 {
        scale.clamp(0.5, 4.0)
    } else {
        1.0
    }
}

/// True iff `rect` has strictly positive, finite coordinates.
#[inline]
pub(crate) fn rect_is_finite(rect: Rect) -> bool {
    rect.min.x.is_finite()
        && rect.min.y.is_finite()
        && rect.max.x.is_finite()
        && rect.max.y.is_finite()
        && rect.width().is_finite()
        && rect.height().is_finite()
        && rect.width() > 0.0
        && rect.height() > 0.0
}

/// Status art has a local ownership cell. Keep its original nominal scale
/// when it fits, otherwise shrink the whole vector (not just its clipping
/// rectangle). Unlike ordinary UI scale sanitization, never round a
/// compressed unit back UP to an unrelated minimum.
#[inline]
pub(crate) fn fit_chrome_unit(cell: Rect, nominal: f32, design: egui::Vec2) -> Option<f32> {
    if !rect_is_finite(cell) || !nominal.is_finite() || nominal <= 0.0
        || !design.x.is_finite() || !design.y.is_finite() || design.x <= 0.0 || design.y <= 0.0 {
        return None;
    }
    let unit = nominal.min(cell.width()/design.x).min(cell.height()/design.y);
    (unit.is_finite() && unit > 0.0).then_some(unit)
}

/// Galley advance alone can exclude real negative bearings or ink overhang.
/// Use this same extent for reserving the slot, positioning the actual
/// label and deciding whether a complete visible affordance exists.
pub(crate) fn chrome_galley_bounds(galley: &egui::Galley) -> Rect {
    let logical = Rect::from_min_size(egui::Pos2::ZERO,galley.size());
    if rect_is_finite(galley.mesh_bounds) { logical.union(galley.mesh_bounds) } else { logical }
}

/// Convert a logical radius `r` to a clamped `CornerRadius::same(u8)`.
#[inline]
pub(crate) fn corner_radius(r: f32) -> CornerRadius {
    let v = if r.is_finite() {
        r.clamp(0.0, 255.0).round() as u8
    } else {
        0
    };
    CornerRadius::same(v)
}

/// QAM fallback only: launcher-neutral versus independent-game slate; no blur.
pub(crate) fn paint_qam_veil(p: &Painter, bounds: Rect, extent: f32, game_overlay: bool) {
    let alpha = (184.0 * extent.clamp(0.0, 1.0)) as u8;
    if alpha == 0 || !extent.is_finite() || !rect_is_finite(bounds) { return; }
    let [r, g, b] = if game_overlay { [6, 10, 14] } else { [3, 3, 3] };
    p.with_clip_rect(bounds).rect_filled(bounds, 0.0, Color32::from_rgba_unmultiplied(r, g, b, alpha));
}

/// Paint a horizontal center-peaked gradient hairline mesh (`transparent -> peak_color -> transparent`)
/// spanning `rect` (`1px`–`2px` tall).
pub(crate) fn sp_gradient_divider(p: &Painter, rect: Rect, peak_color: Color32) {
    if !rect_is_finite(rect) || peak_color.a() == 0 {
        return;
    }
    let mut mesh = egui::Mesh::default();
    mesh.vertices.reserve(6);
    mesh.indices.reserve(12);
    let edge = Color32::TRANSPARENT;
    let cx = rect.center().x;
    mesh.colored_vertex(pos2(rect.left(), rect.top()), edge);
    mesh.colored_vertex(pos2(cx, rect.top()), peak_color);
    mesh.colored_vertex(pos2(rect.right(), rect.top()), edge);
    mesh.colored_vertex(pos2(rect.left(), rect.bottom()), edge);
    mesh.colored_vertex(pos2(cx, rect.bottom()), peak_color);
    mesh.colored_vertex(pos2(rect.right(), rect.bottom()), edge);
    mesh.add_triangle(0, 1, 4);
    mesh.add_triangle(0, 4, 3);
    mesh.add_triangle(1, 2, 5);
    mesh.add_triangle(1, 5, 4);
    p.add(mesh);
}

/// Paint the official `sp.css` `.BasicFooter` 4-stop top hairline
/// (`transparent 0% -> peak_color 25% -> peak_color 75% -> transparent 100%`).
pub fn sp_footer_hairline(p: &Painter, rect: Rect, peak_color: Color32) {
    if !rect_is_finite(rect) || peak_color.a() == 0 {
        return;
    }
    let mut mesh = egui::Mesh::default();
    mesh.vertices.reserve(8);
    mesh.indices.reserve(18);
    let edge = Color32::TRANSPARENT;
    for (i, (u, color)) in [
        (0.0_f32, edge),
        (0.25, peak_color),
        (0.75, peak_color),
        (1.0, edge),
    ]
    .into_iter()
    .enumerate()
    {
        let x = rect.left() + rect.width() * u;
        mesh.colored_vertex(pos2(x, rect.top()), color);
        mesh.colored_vertex(pos2(x, rect.bottom()), color);
        if i != 0 {
            let n = (2 * i) as u32;
            mesh.add_triangle(n - 2, n, n + 1);
            mesh.add_triangle(n - 2, n + 1, n - 1);
        }
    }
    p.add(mesh);
}

/// Paint a smooth 2-stop vertical linear gradient filling `rect`.
/// Live caller: `steam_ui::detail::draw` (Hero `75px` `.TopGradient` & bottom `#0e141b` blend).
pub(crate) fn sp_vertical_gradient(
    p: &Painter,
    rect: Rect,
    top_color: Color32,
    bottom_color: Color32,
) {
    if !rect_is_finite(rect) || (top_color.a() == 0 && bottom_color.a() == 0) {
        return;
    }
    let mut mesh = egui::Mesh::default();
    mesh.vertices.reserve(4);
    mesh.indices.reserve(6);
    mesh.colored_vertex(rect.left_top(), top_color);
    mesh.colored_vertex(rect.right_top(), top_color);
    mesh.colored_vertex(rect.right_bottom(), bottom_color);
    mesh.colored_vertex(rect.left_bottom(), bottom_color);
    mesh.add_triangle(0, 1, 2);
    mesh.add_triangle(0, 2, 3);
    p.add(mesh);
}
