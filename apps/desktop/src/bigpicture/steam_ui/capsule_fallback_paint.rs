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

#[cfg(test)]
/// Assert the current cold/missing capsule material, not its old Rect representation.
/// The single default-texture mesh must cover the intended card's rounded
/// footprint (including its visible clipped slice) with the actual neutral
/// top-to-bottom gradient. Shadows, focus rings, arbitrary Rects, and small
/// patches of the right color cannot satisfy this witness.
pub(super) fn has_capsule_matte(
    shapes: &[egui::epaint::ClippedShape],
    card: Rect,
    visible_clip: Rect,
    radius: CornerRadius,
    ppp: f32,
) -> bool {
    let r = f32::from(radius.nw);
    assert_eq!(radius, CornerRadius::same(radius.nw));
    assert!(card.is_positive() && ppp.is_finite() && ppp > 0.0);
    let visible = card.intersect(visible_clip);
    assert!(visible.is_positive());

    // The rounded path's analytic coverage is inset by half an AA pixel.
    // Allow its one-pixel feather, and only a float round-off allowance at
    // the measured focus compositor's inverse-zoom boundary.
    let pixel = 1.0 / ppp;
    let epsilon = 0.005;
    let aa = if r == 0.0 { 0.0 } else { 0.5 * pixel };
    let near_rect = |a: Rect, b: Rect| {
        (a.min - b.min).abs().max_elem() <= epsilon
            && (a.max - b.max).abs().max_elem() <= epsilon
    };
    let near_gradient = |v: &egui::epaint::Vertex| {
        let t = ((v.pos.y - card.top()) / card.height()).clamp(0.0, 1.0);
        let a = SpPalette::GREYNEUTRAL_6.to_array();
        let b = SpPalette::GREYNEUTRAL_3.to_array();
        let c = v.color.to_array();
        c[3] == 255 && (0..3).all(|i| {
            let expected = (f32::from(a[i]) + (f32::from(b[i]) - f32::from(a[i])) * t).round();
            (f32::from(c[i]) - expected).abs() <= 1.0
        })
    };
    let in_rounded = |p: egui::Pos2| {
        if !card.expand(epsilon).contains(p) { return false; }
        let center = p.clamp(card.min + vec2(r, r), card.max - vec2(r, r));
        (p - center).length() <= r + epsilon
    };
    let valid_mesh = |mesh: &egui::Mesh| {
        if mesh.texture_id != egui::TextureId::default()
            || !mesh.is_valid() || mesh.indices.is_empty()
            || mesh.indices.len() % 3 != 0
            || !near_rect(mesh.calc_bounds(), card.expand(aa))
        { return false; }
        let mut opaque_bounds = Rect::NOTHING;
        let (mut top, mut bottom) = (false, false);
        for v in &mesh.vertices {
            if v.color == Color32::TRANSPARENT { continue; }
            if !near_gradient(v) || !in_rounded(v.pos) { return false; }
            opaque_bounds.extend_with(v.pos);
            top |= v.color == SpPalette::GREYNEUTRAL_6;
            bottom |= v.color == SpPalette::GREYNEUTRAL_3;
        }
        if !top || !bottom || !near_rect(opaque_bounds, card.shrink(aa)) {
            return false;
        }
        let cross = |a: egui::Vec2, b: egui::Vec2| a.x * b.y - a.y * b.x;
        let triangles: Vec<_> = mesh.indices.chunks_exact(3).filter_map(|idx| {
            let [a,b,c] = [idx[0],idx[1],idx[2]].map(|i| mesh.vertices[i as usize]);
            (a.color.a() == 255 && b.color.a() == 255 && c.color.a() == 255)
                .then_some([a.pos,b.pos,c.pos])
        }).collect();
        let area: f32 = triangles.iter().map(|[a,b,c]| cross(*b-*a,*c-*a).abs()*0.5).sum();
        let inset = if r == 0.0 { 0.0 } else { pixel };
        let rounded_area = |rect: Rect, rad: f32| {
            rect.area() - (4.0 - std::f32::consts::PI) * rad * rad
        };
        if area + epsilon < rounded_area(card.shrink(inset), (r-inset).max(0.0))
            || area > rounded_area(card, r) + epsilon
        { return false; }

        // Do not accept a pile of disconnected/duplicated triangles whose
        // total area resembles a cover. Sample the whole interior (and its
        // currently visible slice), strictly beyond the AA fringe.
        let covers = |p: egui::Pos2| triangles.iter().any(|[a,b,c]| {
            let side = cross(*b-*a,*c-*a);
            if side.abs() < f32::EPSILON { return false; }
            let u = cross(*b-*a,p-*a)/side;
            let v = cross(*c-*b,p-*b)/side;
            let w = cross(*a-*c,p-*c)/side;
            u >= -0.00001 && v >= -0.00001 && w >= -0.00001
        });
        let core = card.shrink(r + pixel);
        for region in [core, core.intersect(visible)] {
            if !region.is_positive() { return false; }
            for y in 0..=8 {
                for x in 0..=8 {
                    let p = region.min + region.size() * vec2(x as f32 / 8.0, y as f32 / 8.0);
                    if !covers(p) { return false; }
                }
            }
        }
        true
    };
    fn count(shape: &egui::Shape, matches: &impl Fn(&egui::Mesh) -> bool) -> usize {
        match shape {
            egui::Shape::Vec(children) => children.iter().map(|s| count(s,matches)).sum(),
            egui::Shape::Mesh(mesh) => usize::from(matches(mesh)),
            _ => 0,
        }
    }
    shapes.iter()
        .filter(|s| s.transform_after_tessellation == egui::emath::TSTransform::IDENTITY
            && s.clip_rect.expand(epsilon).contains_rect(visible))
        .map(|s| count(&s.shape, &valid_mesh)).sum::<usize>() == 1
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
    let mut punctuation_only = None;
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
        let two = (one.elided && 2.0 * row_height <= bounds.height())
            .then(|| paint::wrapped_galley(&p, title, font.clone(), ink, bounds.width(), 2));
        for galley in two.into_iter().chain(std::iter::once(one)) {
            if let Some(anchor) = missing_capsule_title_anchor(&p, bounds, &galley) {
                // Layout retains the input string even when paint contains
                // only the overflow marker. Retry to keep some title ink.
                let has_title_ink = !galley.elided || galley.rows.iter().any(|row| {
                    row.glyphs.iter().any(|g| g.chr != '…' && !g.chr.is_whitespace())
                });
                if has_title_ink {
                    paint::line_galley(&p, anchor, Align2::CENTER_CENTER, title, galley, ink);
                    return;
                }
                // Preserve the largest fitting marker if no tried size can
                // fit a distinguishable prefix at this extreme card width.
                punctuation_only.get_or_insert((anchor, galley));
            }
        }
        font.size *= 0.875;
    }
    if let Some((anchor, galley)) = punctuation_only {
        paint::line_galley(&p, anchor, Align2::CENTER_CENTER, title, galley, ink);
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
            let first = title.chars().next().expect("fixture has a title");
            assert!(
                shape.galley.rows.iter().any(|row| row.glyphs.iter().any(|g| g.chr == first)),
                "retained galley source text is not proof that title ink survived elision: {title:?} @ {ppp}, {size:?}",
            );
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
    fn w53_m57e_tight_missing_capsule_keeps_a_real_title_prefix() {
        // At 150%, an 81pt reveal-height cap can shrink Home's 2:3 card
        // to 54x81pt. Its 15pt inset leaves 24x51pt for 24pt semibold.
        // A centered ellipsis fits but is not the game's title.
        let title = "好友正在玩好友正在玩好友正在玩";
        for ppp in [1.0, 1.42, 1.5, 2.25] {
            check_title_ink(title, vec2(24.0, 51.0), 24.0, ppp, 1..=2, true);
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

#[cfg(test)]
mod m53n_capsule_matte_witness_tests {
    use super::*;

    #[test]
    fn obsolete_rect_probe_is_red_and_actual_matte_witness_covers_the_card() {
        for ppp in [1.0, 1.42, 2.25] {
            let ctx = egui::Context::default();
            let screen = Rect::from_min_size(egui::Pos2::ZERO, vec2(700.0, 800.0));
            // Cold unfocused, animated zoom, and fractional measured focus.
            for (card, r) in [
                (Rect::from_min_size(egui::pos2(80.0,200.0),vec2(255.0,382.5)), 2),
                (Rect::from_center_size(egui::pos2(207.5,391.25),vec2(265.2,397.8)), 2),
                (Rect::from_min_size(egui::pos2(47.37,88.13),vec2(172.0,258.0)), 4),
            ] {
                let radius = CornerRadius::same(r);
                for clip in [screen, Rect::from_min_max(
                    egui::pos2(card.left()-1.0, card.top()+21.0),
                    egui::pos2(card.right()+1.0, card.bottom()-31.0))] {
                    let mut raw = egui::RawInput { screen_rect: Some(screen), ..Default::default() };
                    raw.viewports.entry(egui::ViewportId::ROOT).or_default()
                        .native_pixels_per_point = Some(ppp);
                    let mut out = ctx.run_ui(raw, |ui| {
                        paint_unloaded_capsule_background(&ui.painter().with_clip_rect(clip), card, radius);
                    });
                    crate::test_textures::finish_frame(&ctx, &mut out);
                    assert!(!out.shapes.iter().any(|s| matches!(&s.shape, egui::Shape::Rect(r)
                        if r.fill == SpPalette::GREYNEUTRAL_6 && r.rect.contains(card.center()))));
                    assert!(has_capsule_matte(&out.shapes, card, clip, radius, out.pixels_per_point),
                        "actual rounded shaded mesh must cover {card:?}, DPR {ppp}, clip {clip:?}");
                    let mat = out.shapes.iter().find(|s| matches!(s.shape, egui::Shape::Mesh(_))).unwrap();
                    let mesh = match &mat.shape { egui::Shape::Mesh(mesh) => mesh, _ => unreachable!() };
                    // Negative controls independently defeat geometry/color/coverage/scissor.
                    let reject = |shape| {
                        let mut bad = mat.clone();
                        bad.shape = shape;
                        assert!(!has_capsule_matte(&[bad], card, clip, radius, out.pixels_per_point));
                    };
                    reject(egui::Shape::rect_filled(card, radius, SpPalette::GREYNEUTRAL_6));
                    let mutated = |f: fn(&mut egui::Mesh)| {
                        let mut m = (**mesh).clone(); f(&mut m); egui::Shape::mesh(m)
                    };
                    reject(mutated(|m| for v in &mut m.vertices { if v.color.a() != 0 { v.color = Color32::BLACK; }}));
                    reject(mutated(|m| for v in &mut m.vertices { if v.color.a() != 0 { v.color = SpPalette::GREYNEUTRAL_6; }}));
                    reject(mutated(|m| m.indices.truncate(3)));
                    reject(mutated(|m| for v in &mut m.vertices { v.pos.x += 5.0; }));
                    reject(mutated(|m| m.indices.clear()));
                    let mut narrow = mat.clone();
                    narrow.clip_rect = Rect::from_center_size(card.center(),vec2(1.0,1.0));
                    assert!(!has_capsule_matte(&[narrow],card,clip,radius,out.pixels_per_point));
                    let mut shifted = mat.clone();
                    shifted.transform_after_tessellation.translation = vec2(5.0, 0.0);
                    assert!(!has_capsule_matte(&[shifted],card,clip,radius,out.pixels_per_point));
                    assert!(!has_capsule_matte(&[mat.clone(),mat.clone()],card,clip,radius,out.pixels_per_point));
                }
            }
        }
    }

    #[test]
    fn square_matte_is_real_gradient_but_cannot_pose_as_a_rounded_cover() {
        let ctx = egui::Context::default();
        let screen = Rect::from_min_size(egui::Pos2::ZERO, vec2(700.0, 800.0));
        let card = Rect::from_min_size(egui::pos2(80.0, 200.0), vec2(255.0,382.5));
        let mut out = ctx.run_ui(egui::RawInput { screen_rect:Some(screen), ..Default::default() }, |ui| {
            paint_unloaded_capsule_background(ui.painter(),card,CornerRadius::ZERO);
        });
        crate::test_textures::finish_frame(&ctx,&mut out);
        assert!(has_capsule_matte(&out.shapes,card,screen,CornerRadius::ZERO,out.pixels_per_point));
        assert!(!has_capsule_matte(&out.shapes,card,screen,CornerRadius::same(4),out.pixels_per_point));
    }
}
