// Shared by the live SteamOS Home footer and the windowless smoke scene.
use egui::{Color32, Painter, Rect, pos2};

pub(crate) fn paint_home_footer_wash(p: &Painter, rect: Rect) {
    let mut mesh = egui::Mesh::default();
    let edge = Color32::TRANSPARENT;
    let top = Color32::from_rgba_unmultiplied(44, 60, 69, 136);
    let bottom = Color32::from_rgba_unmultiplied(60, 79, 89, 162);
    let x = rect.center().x;
    mesh.colored_vertex(rect.left_top(), edge);
    mesh.colored_vertex(pos2(x, rect.top()), top);
    mesh.colored_vertex(rect.right_top(), edge);
    mesh.colored_vertex(rect.left_bottom(), edge);
    mesh.colored_vertex(pos2(x, rect.bottom()), bottom);
    mesh.colored_vertex(rect.right_bottom(), edge);
    mesh.add_triangle(0, 1, 4);
    mesh.add_triangle(0, 4, 3);
    mesh.add_triangle(1, 2, 5);
    mesh.add_triangle(1, 5, 4);
    p.add(mesh);
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui::{Context, RawInput, Shape, vec2};

    #[test]
    fn w53_m49c_home_wash_keeps_transparent_edges_and_inherits_the_footer_clip() {
        let ctx = Context::default();
        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(400.0, 180.0));
        let bar = Rect::from_min_max(pos2(11.25, 118.5), pos2(294.75, 173.25));
        let visible = Rect::from_min_max(pos2(18.25, 120.5), pos2(286.25, 168.75));
        let mut out = ctx.run_ui(
            RawInput {
                screen_rect: Some(screen),
                ..Default::default()
            },
            |ui| {
                paint_home_footer_wash(&ui.painter().with_clip_rect(visible), bar);
            },
        );
        crate::test_textures::finish_frame(&ctx, &mut out);

        let mut washes = out.shapes.iter().filter_map(|s| match &s.shape {
            Shape::Mesh(m) => Some((s.clip_rect, m)),
            _ => None,
        });
        let (clip, mesh) = washes.next().expect("one Home footer wash");
        assert!(
            washes.next().is_none(),
            "not a second overlay or an end mask"
        );
        assert_eq!(
            clip, visible,
            "keep the inherited clip, not the full footer"
        );
        assert_eq!(mesh.calc_bounds(), bar);
        assert_eq!(mesh.vertices.len(), 6);
        for index in [0, 2, 3, 5] {
            assert_eq!(mesh.vertices[index].color, Color32::TRANSPARENT);
        }
        assert_eq!(mesh.vertices[1].pos, bar.center_top());
        assert_eq!(mesh.vertices[4].pos, bar.center_bottom());
        assert_eq!(
            mesh.vertices[1].color,
            Color32::from_rgba_unmultiplied(44, 60, 69, 136)
        );
        assert_eq!(
            mesh.vertices[4].color,
            Color32::from_rgba_unmultiplied(60, 79, 89, 162)
        );
        assert_eq!(mesh.indices, [0, 1, 4, 0, 4, 3, 1, 2, 5, 1, 5, 4]);
    }

    #[test]
    fn w53_m49c_home_wash_is_under_narrow_long_caption_ink() {
        let ctx = Context::default();
        crate::bigpicture::steam_ui::install_controller_test_fonts(&ctx);
        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(760.0, 160.0));
        // Synthetic labels exercise the wash in isolation. The caller, not the
        // wash, supplies the separately measured foreground slots and clips.
        for (width, factor, labels) in [
            (680.0, 1.0, ["MENU", "BACK"]),
            (
                312.0,
                1.42,
                [
                    "MENÜ FÜR DIE ERWEITERTEN EINSTELLUNGEN ÖFFNEN",
                    "ZURÜCK ZUR VORHERIGEN SEITE WECHSELN",
                ],
            ),
            (
                264.0,
                1.5,
                [
                    "打开当前页面的完整快捷控制菜单与更多操作",
                    "返回前一页并保留当前浏览位置和选择状态",
                ],
            ),
        ] {
            let bar = Rect::from_min_size(pos2(7.25, 90.5), vec2(width, 57.0));
            let slots = [
                Rect::from_min_max(
                    bar.min + vec2(24.0, 0.0),
                    pos2(bar.center().x - 5.0, bar.bottom()),
                ),
                Rect::from_min_max(
                    pos2(bar.center().x + 5.0, bar.top()),
                    bar.max - vec2(12.0, 0.0),
                ),
            ];
            for crop in [0.0, 18.0] {
                let clip = Rect::from_min_max(bar.min, bar.max - vec2(crop, 0.0));
                let paint = |with_wash| {
                    let mut out = ctx.run_ui(
                        RawInput {
                            screen_rect: Some(screen),
                            ..Default::default()
                        },
                        |ui| {
                            let p = ui.painter().with_clip_rect(clip);
                            if with_wash {
                                paint_home_footer_wash(&p, bar);
                            }
                            for (slot, text) in slots.into_iter().zip(labels) {
                                let mut job = egui::text::LayoutJob::simple_singleline(
                                    text.to_owned(),
                                    // Same named weight installed by both real font fixtures.
                                    egui::FontId::new(12.0 * factor, egui::FontFamily::Name("bold".into())),
                                    Color32::WHITE,
                                );
                                job.wrap.max_width = slot.width() - 4.0;
                                job.wrap.max_rows = 1;
                                job.wrap.break_anywhere = true;
                                let galley = p.layout_job(job);
                                let x = if slot == slots[0] {
                                    slot.left() + 2.0
                                } else {
                                    slot.right() - galley.rect.width() - 2.0
                                };
                                let at = pos2(x, slot.center().y - galley.rect.height() * 0.5);
                                p.with_clip_rect(slot).galley(at, galley, Color32::WHITE);
                            }
                        },
                    );
                    crate::test_textures::finish_frame(&ctx, &mut out);
                    let mut results = Vec::new();
                    let mut mesh_at = None;
                    for (index, shape) in out.shapes.iter().enumerate() {
                        if let Shape::Mesh(_) = &shape.shape {
                            assert!(mesh_at.replace(index).is_none());
                            assert_eq!(shape.clip_rect, clip);
                        }
                        if let Shape::Text(t) = &shape.shape {
                            if with_wash {
                                assert!(
                                    mesh_at.is_some_and(|mesh| mesh < index),
                                    "caption painted before wash or on a lower layer"
                                );
                            }
                            results.push((
                                t.visual_bounding_rect(),
                                shape.clip_rect,
                                t.galley.elided,
                            ));
                        }
                    }
                    assert_eq!(mesh_at.is_some(), with_wash);
                    results
                };
                let without = paint(false);
                let with = paint(true);
                assert_eq!(
                    with, without,
                    "decorative wash must not change either caption's paint or clip"
                );
                assert_eq!(with.len(), 2);
                assert_eq!(with[0].1, slots[0].intersect(clip));
                assert_eq!(with[1].1, slots[1].intersect(clip));
                assert!(with[0].0.right() < with[1].0.left());
                assert!(
                    with.iter()
                        .all(|(ink, clip, _)| ink.intersect(*clip).is_positive())
                );
                assert_eq!([with[0].2, with[1].2], [factor > 1.0; 2]);
            }
        }
    }
}
