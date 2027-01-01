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

#[cfg(test)]
mod m44g_chrome_geometry_tests {
    use super::*;

    #[test]
    fn w53_m44g_chrome_reserves_real_overhang_at_both_edges() {
        let ctx = egui::Context::default();
        // Headless egui is built without default_fonts. Use the same real face
        // for this ink-bearing fixture regardless of the host's feature set.
        let mut fonts = egui::FontDefinitions::empty();
        let inter = egui::FontData::from_static(include_bytes!(
            "../../../../../crates/ui/assets/fonts/Inter-Regular.ttf"
        ));
        fonts.font_data.insert("fixture-inter".into(), inter.into());
        fonts.families.insert(
            egui::FontFamily::Proportional,
            vec!["fixture-inter".into()],
        );
        ctx.set_fonts(fonts);
        let mut textures = crate::test_textures::FrameTextures::default();
        // These are renderer inputs, not a policy test for choosing Auto.
        // Fractional DPI and a nonzero frame origin change tessellation snapping.
        for (screen, unit, text, dpi) in [
            (
                Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1920.0, 1080.0)),
                1.0, 1.0, 1.0,
            ),
            (
                Rect::from_min_size(pos2(37.25, 25.125), egui::vec2(320.0, 440.0)),
                1.0, 1.5, 1.42,
            ),
            (
                Rect::from_min_size(pos2(37.25, 25.125), egui::vec2(320.0, 440.0)),
                1.25, 1.5, 1.42,
            ),
            (
                Rect::from_min_size(pos2(37.25, 25.125), egui::vec2(320.0, 440.0)),
                1.5, 1.5, 1.5,
            ),
        ] {
            let mut input = egui::RawInput {
                screen_rect: Some(screen),
                ..Default::default()
            };
            input.viewports.entry(egui::ViewportId::ROOT).or_default()
                .native_pixels_per_point = Some(dpi);
            let mut runs = Vec::new();
            let mut out = ctx.run_ui(input, |ui| {
                let p = ui.painter();
                let mut job = egui::text::LayoutJob::default();
                // Real glyphs, with both a negative bearing and a trailing
                // overhang, rather than manually changing the Galley's bounds.
                job.append("jÅf", 0.0, egui::TextFormat {
                    font_id: egui::FontId::proportional(16.0 * unit * text),
                    color: Color32::WHITE,
                    italics: true,
                    ..Default::default()
                });
                let galley = p.layout_job(job);
                let bounds = chrome_galley_bounds(&galley);
                let size = bounds.size() + egui::vec2(4.0, 4.0);
                let header = Rect::from_min_size(screen.min + egui::vec2(8.0, 8.0), size);
                let footer = Rect::from_min_size(
                    screen.max - size - egui::vec2(8.0, 8.0),
                    size,
                );
                for (cell, leading) in [(header, true), (footer, false)] {
                    let inner = cell.shrink(2.0);
                    let origin = if leading {
                        inner.left_center() - bounds.left_center().to_vec2()
                    } else {
                        inner.center() - bounds.center().to_vec2()
                    };
                    p.with_clip_rect(cell).galley(origin, galley.clone(), Color32::WHITE);
                    runs.push((cell, galley.mesh_bounds, galley.size(), bounds));
                }
            });
            textures.with_frame(&mut out, |frame, output| {
                assert_eq!(runs.len(), 2);
                let mesh = ctx.tessellate(output.shapes.clone(), output.pixels_per_point);
                for (cell, ink, size, reserved) in runs {
                    assert!(screen.contains_rect(cell));
                    assert!(ink.left() < 0.0 && ink.right() > size.x,
                        "fixture must have two-sided real ink overhang: {ink:?}, {size:?}");
                    assert!(reserved.contains_rect(ink));
                    assert!(reserved.contains_rect(Rect::from_min_size(egui::Pos2::ZERO, size)));
                    let mut vertices = 0;
                    for item in mesh.iter().filter(|item| item.clip_rect == cell) {
                        if let egui::epaint::Primitive::Mesh(mesh) = &item.primitive {
                            assert!(frame.image(mesh.texture_id).is_some());
                            for vertex in &mesh.vertices {
                                assert!(cell.contains(vertex.pos),
                                    "glyph vertex {:?} escaped {cell:?} at {dpi}", vertex.pos);
                                vertices += 1;
                            }
                        }
                    }
                    assert!(vertices >= 12, "three actual glyph quads are expected");
                }
            });
        }
    }

    #[test]
    fn w53_m44g_chrome_art_keeps_fractional_fit_inside_translated_slot() {
        let cell = Rect::from_min_size(pos2(37.25, 11.375), egui::vec2(18.0, 7.0));
        let design = egui::vec2(28.0, 16.5);
        let scale = fit_chrome_unit(cell, 1.5, design).expect("positive compressed art");
        assert!(scale < 0.5, "art compression must not use the UI scale floor");
        let art = Rect::from_center_size(cell.center(), design * scale);
        assert!(cell.contains_rect(art));
        let normal = Rect::from_min_size(pos2(1878.25, 13.375), egui::vec2(38.0, 22.0));
        assert_eq!(fit_chrome_unit(normal, 1.0, design), Some(1.0));
        assert_eq!(fit_chrome_unit(Rect::NOTHING, 1.5, design), None);
    }
}
