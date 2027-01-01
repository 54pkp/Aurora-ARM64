// Shared no-art and resting-capsule pieces; image loading and interactive effects remain at the caller.

fn paint_capsule_resting_shadow(p: &Painter, shown: Rect, cr: CornerRadius, s: f32) {
    // Settled neighbours need a soft silhouette, not a tessellated blur perimeter.
    p.rect_filled(shown.translate(vec2(0.0, 5.0 * s)).expand(3.0 * s), cr, Color32::from_black_alpha(26));
    p.rect_filled(shown.translate(vec2(0.0, 3.0 * s)).expand(s), cr, Color32::from_black_alpha(52));
}

fn paint_unloaded_capsule_background(p: &Painter, shown: Rect, cr: CornerRadius) {
    let top = SpPalette::GREYNEUTRAL_6;
    let bottom = SpPalette::GREYNEUTRAL_3;
    if cr == CornerRadius::ZERO {
        w::gradient(p, shown, top, bottom, false);
        return;
    }

    // The matte is one layer. A rectangular gradient over a rounded fill
    // paints the cropped corners and double-blends a translucent card.
    use egui::epaint::{RoundedRect, tessellator::{Path, path}};
    let mut points = Vec::new();
    path::rounded_rectangle(&mut points, RoundedRect::new(shown, cr));
    let mut outline = Path::default();
    outline.add_line_loop(&points);
    let mut mesh = egui::Mesh::default();
    outline.fill(1.0 / p.pixels_per_point(), Color32::WHITE, &mut mesh);
    for vertex in &mut mesh.vertices {
        if vertex.color.a() != 0 {
            let t = ((vertex.pos.y - shown.top()) / shown.height()).clamp(0.0, 1.0);
            let a = top.to_array();
            let b = bottom.to_array();
            let mix = |i: usize| (f32::from(a[i]) + (f32::from(b[i]) - f32::from(a[i])) * t).round() as u8;
            vertex.color = Color32::from_rgb(mix(0), mix(1), mix(2));
        }
    }
    p.add(mesh);
}

fn capsule_default_keyline(width: f32) -> Stroke {
    Stroke::new(width, Color32::from_rgba_unmultiplied(6, 10, 14, 115))
}

/// Keep the existing centered layout when its rendered ink already fits.
fn missing_capsule_title_anchor(
    p: &Painter,
    bounds: Rect,
    galley: &egui::Galley,
) -> Option<egui::Pos2> {
    use egui::emath::GuiRounding as _;

    let ppp = p.pixels_per_point();
    let ink = galley.mesh_bounds;
    if !ppp.is_finite() || ppp <= 0.0 || !ink.is_positive() || !rect_is_finite(ink) {
        return None;
    }
    let centered = Align2::CENTER_CENTER.anchor_size(bounds.center(), galley.size());
    let origin = centered.min - galley.rect.min.to_vec2();
    if bounds.contains_rect(centered)
        && bounds.contains_rect(ink.translate(origin.to_vec2()))
        && bounds.contains_rect(ink.translate(origin.round_to_pixels(ppp).to_vec2()))
    {
        return Some(bounds.center());
    }

    // Advance metrics are not ink bounds: overhanging glyphs, fallback
    // accents, and tessellator pixel snapping can clip a nominal fit.
    // Find a physical-pixel origin that fits both the layout and mesh.
    let painted = galley.rect.union(ink);
    let snap_fit = |origin: f32, lo: f32, hi: f32| {
        let lo = (lo * ppp).ceil();
        let hi = (hi * ppp).floor();
        (lo <= hi).then(|| (origin * ppp).round().clamp(lo, hi) / ppp)
    };
    let x = snap_fit(
        origin.x,
        bounds.left() - painted.left(),
        bounds.right() - painted.right(),
    )?;
    let y = snap_fit(
        origin.y,
        bounds.top() - painted.top(),
        bounds.bottom() - painted.bottom(),
    )?;
    Some(egui::pos2(x, y) + galley.rect.center().to_vec2())
}

/// Lay out confirmed-missing title ink against the complete card, not its
/// currently visible slice. The caller already fenced the art draw decision.
pub(super) fn paint_missing_home_capsule_title(
    p: &Painter,
    bounds: Rect,
    title: &str,
    mut font: FontId,
    ink: Color32,
) {
    let clip = p.clip_rect().intersect(bounds);
    if !rect_is_finite(bounds) || !clip.is_positive() || bounds.width() < 1.0 {
        return;
    }

    let p = p.with_clip_rect(clip);
    // Reserve at most two whole rows and do not change the ordinary font
    // when it fits. Retry only tight geometries, with a bounded font search.
    for _ in 0..4 {
        let mut row_height = p.fonts_mut(|fonts| fonts.row_height(&font));
        if !(row_height.is_finite() && row_height > 0.0) {
            return;
        }
        if row_height > bounds.height() {
            font.size *= bounds.height() / row_height;
            row_height = p.fonts_mut(|fonts| fonts.row_height(&font));
        }

        let one = paint::layout_line(&p, title, font.clone(), ink, bounds.width());
        if one.elided && 2.0 * row_height <= bounds.height() {
            let two = paint::wrapped_galley(&p, title, font.clone(), ink, bounds.width(), 2);
            if let Some(anchor) = missing_capsule_title_anchor(&p, bounds, &two) {
                paint::line_galley(&p, anchor, Align2::CENTER_CENTER, title, two, ink);
                return;
            }
        }
        if let Some(anchor) = missing_capsule_title_anchor(&p, bounds, &one) {
            paint::line_galley(&p, anchor, Align2::CENTER_CENTER, title, one, ink);
            return;
        }
        font.size *= 0.875;
    }
}

#[cfg(test)]
mod w53_m46q_capsule_title_ink_tests {
    use super::*;

    fn check_title_ink(
        title: &str,
        size: egui::Vec2,
        font_size: f32,
        ppp: f32,
        expected_rows: std::ops::RangeInclusive<usize>,
        require_all_glyphs: bool,
    ) {
        let ctx = egui::Context::default();
        // Preserve the ordinary host fonts and the pinned Balanced Inter
        // face. The renderer regression must also have real Han outlines
        // on workers without a system CJK font.
        ui::theme::install_fonts(&ctx);
        let font = w::font_semibold(font_size);
        use egui::epaint::text::{FontInsert, FontPriority, InsertFontFamily};
        ctx.add_font(FontInsert::new(
            "capsule-test-inter-semibold",
            egui::FontData::from_static(include_bytes!(
                "../../../../../crates/ui/assets/fonts/Inter-SemiBold.ttf"
            )),
            vec![InsertFontFamily {
                family: font.family.clone(),
                priority: FontPriority::Highest,
            }],
        ));
        // Reuse the standalone fixture's licensed, checked-in W52 subset
        // as a last resort in this test context only.
        ctx.add_font(FontInsert::new(
            "capsule-test-han-fallback",
            egui::FontData::from_static(include_bytes!(
                "sort_font_w52/DroidSansFallback-W52.ttf"
            )),
            vec![InsertFontFamily {
                family: font.family.clone(),
                priority: FontPriority::Lowest,
            }],
        ));
        ctx.set_pixels_per_point(ppp);
        let screen = Rect::from_min_size(egui::Pos2::ZERO, vec2(220.0, 180.0));
        // Non-integral origin: even an advance box that fits may snap its
        // leading/trailing ink past the inner card edge.
        let bounds = Rect::from_min_size(egui::pos2(44.21, 35.19), size);
        let partial = Rect::from_min_max(egui::pos2(bounds.center().x, screen.min.y), screen.max);
        let mut reference = None;
        for scroll_clip in [screen, partial, screen] {
            let clip = scroll_clip.intersect(bounds);
            let mut output = ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(screen),
                    ..Default::default()
                },
                |ui| {
                    if require_all_glyphs {
                        assert!(ui.fonts_mut(|fonts| fonts.has_glyphs(&font, title)));
                    }
                    paint_missing_home_capsule_title(
                        &ui.painter().with_clip_rect(scroll_clip),
                        bounds,
                        title,
                        font.clone(),
                        Color32::WHITE,
                    );
                },
            );
            crate::test_textures::finish_frame(&ctx, &mut output);
            let mut text = output.shapes.iter().filter_map(|shape| match &shape.shape {
                egui::Shape::Text(t) if t.galley.text() == title => Some((shape.clip_rect, t)),
                _ => None,
            });
            let (ink_clip, shape) = text.next().expect("readable fallback is not dropped");
            assert!(text.next().is_none());
            assert_eq!(ink_clip, clip);
            assert!(expected_rows.contains(&shape.galley.rows.len()));
            let layout = (shape.pos, shape.galley.rect, shape.galley.elided);
            assert_eq!(
                *reference.get_or_insert(layout),
                layout,
                "scroll must only scissor"
            );
            let mut seen = 0;
            for prim in ctx.tessellate(output.shapes.clone(), output.pixels_per_point) {
                if prim.clip_rect != clip {
                    continue;
                }
                if let egui::epaint::Primitive::Mesh(mesh) = prim.primitive {
                    for vertex in mesh.vertices {
                        seen += 1;
                        assert!(
                            bounds.expand(0.002).contains(vertex.pos),
                            "{title:?} @ {ppp}, {size:?}: font mesh vertex {:?} exceeds {bounds:?}",
                            vertex.pos,
                        );
                    }
                }
            }
            assert!(seen > 0, "test requires actual title ink");
        }
    }

    #[test]
    fn w53_m46q_capsule_accent_and_descender_fit_after_pixel_snap() {
        for ppp in [1.0, 1.42, 1.5] {
            check_title_ink("jÅf", vec2(32.0, 77.0), 24.0, ppp, 1..=2, true);
            check_title_ink("jÅf", vec2(44.0, 15.0), 24.0, ppp, 1..=1, true);
            check_title_ink("j", vec2(7.0, 77.0), 24.0, ppp, 1..=1, true);
        }
    }

    #[test]
    fn w53_m46q_capsule_at_home_portrait_minimum_keeps_visible_ink() {
        // A 64×96 portrait with the Home caller's 10pt inset. Repeat at
        // 150% zoom; the glyphs and physical scissor are measured again.
        for (scale, ppp) in [(1.0, 1.0), (1.0, 1.42), (1.5, 1.42), (1.5, 1.5)] {
            check_title_ink(
                "ffjffjffjffjffj",
                vec2(44.0, 76.0) * scale,
                16.0 * scale,
                ppp,
                1..=2,
                true,
            );
        }
    }

    #[test]
    fn w53_m47jg_capsule_real_han_ink_is_not_replacement_glyphs() {
        // All five characters are in the same licensed W52 fallback even
        // when the desktop test host has no installed CJK fonts.
        let title = "好友正在玩";
        for ppp in [1.0, 1.42, 1.5] {
            check_title_ink(title, vec2(52.0, 77.0), 24.0, ppp, 2..=2, true);
        }
    }

    #[test]
    fn w53_m46q_capsule_two_rows_keep_real_cjk_ink_inside_the_card() {
        for ppp in [1.0, 1.42, 1.5] {
            check_title_ink(
                "合成游戏名称日本語韓国語한글",
                vec2(26.0, 77.0),
                24.0,
                ppp,
                2..=2,
                false,
            );
            check_title_ink(
                "Édition française très longue",
                vec2(72.0, 96.0),
                24.0,
                ppp,
                2..=2,
                true,
            );
        }
    }
}

#[cfg(test)]
mod w53_m49x_capsule_matte_tests {
    use super::*;

    #[test]
    fn cropped_fractional_matte_respects_card_corner_and_keeps_one_tint_layer() {
        for dpr in [1.25, 1.42, 1.5] {
            let ctx = egui::Context::default();
            let screen = Rect::from_min_size(egui::pos2(0.0, 0.0), vec2(430.0, 330.0));
            let card = Rect::from_min_size(egui::pos2(37.37, 11.13), vec2(96.0, 142.0));
            let clip = Rect::from_min_max(egui::pos2(37.76, 10.93), egui::pos2(80.4, 96.8));
            for opacity in [0.58, 1.0] {
                let mut input = egui::RawInput { screen_rect: Some(screen), ..Default::default() };
                input.viewports.entry(egui::ViewportId::ROOT).or_default()
                    .native_pixels_per_point = Some(dpr);
                let mut out = ctx.run_ui(input, |ui| {
                    let mut painter = ui.painter().with_clip_rect(clip);
                    painter.set_opacity(opacity);
                    paint_unloaded_capsule_background(&painter, card, CornerRadius::same(12));
                });
                crate::test_textures::finish_frame(&ctx, &mut out);
                let matte_meshes: Vec<_> = out.shapes.iter().filter_map(|item| {
                    if item.clip_rect != clip { return None; }
                    match &item.shape {
                        egui::Shape::Mesh(mesh) => Some(mesh),
                        _ => None,
                    }
                }).collect();
                assert_eq!(matte_meshes.len(), 1);
                let mesh = matte_meshes[0];
                let corner_center = card.min + vec2(12.0, 12.0);
                let mut colored = 0;
                for v in &mesh.vertices {
                    if v.color.a() == 0 { continue; }
                    colored += 1;
                    if v.pos.x < corner_center.x && v.pos.y < corner_center.y {
                        assert!(v.pos.distance(corner_center) <= 12.0,
                                "matte covers transparent corner at {dpr}: {:?}", v.pos);
                    }
                }
                assert!(colored >= 12, "keep actual curved ink");
                assert!(mesh.vertices.iter().any(|v| v.color == SpPalette::GREYNEUTRAL_6.gamma_multiply(opacity)));
                assert!(mesh.vertices.iter().any(|v| v.color == SpPalette::GREYNEUTRAL_3.gamma_multiply(opacity)));
                assert_eq!(out.shapes.iter().filter(|item| item.clip_rect == clip).count(), 1,
                           "a translucent matte must not darken the card twice");
            }
        }
    }
}
