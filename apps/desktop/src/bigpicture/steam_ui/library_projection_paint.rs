// Paint-only Library projection shared with the measured live Library path.
// Callers own selection, validated asset identity, locale, focus and input.
// No fixture IO, capture state, hard-coded labels or synthetic focus here.
use super::super::{
    glyphs::SteamGlyph, library_backplate_paint as gallery, library_material_paint,
    paint::GlyphFamily,
};
use egui::{CornerRadius, Painter, Rect, load::SizedTexture};

/// The same resting-art implementation the live measured capsule uses.
/// This deliberately has no unverified-art fallback.
pub(crate) fn paint_measured_resting_art(
    p: &Painter,
    rect: Rect,
    texture: SizedTexture,
    dpr: f32,
) -> bool {
    library_material_paint::paint_resting_portrait(p, rect, texture, dpr)
}

/// Keep the resting shadow on the same source as the native capsule.
pub(crate) fn paint_measured_resting_shadow(
    p: &Painter,
    rect: Rect,
    corner: CornerRadius,
    unit: f32,
) {
    super::paint_capsule_resting_shadow(p, rect, corner, unit)
}

/// Only admitted, passive front-card cells. Missing art stays empty at the
/// original ordinal. The host owns the route, inventory count, actual focus,
/// dynamic chrome, and whether a viewport is eligible for comparison.
pub(crate) struct PassiveLibraryProjection<'a> {
    pub(crate) tabs: [gallery::RailTab<'a>; 7],
    pub(crate) active: usize,
    pub(crate) family: GlyphFamily,
    pub(crate) flanks: [SteamGlyph; 2],
    pub(crate) heading: &'a str,
    pub(crate) cards: [Option<SizedTexture>; 12],
}

pub(crate) fn paint_passive_library_projection(
    p: &Painter,
    screen: Rect,
    unit: f32,
    dpr: f32,
    projection: PassiveLibraryProjection<'_>,
) {
    if !screen.is_finite()
        || !screen.is_positive()
        || !unit.is_finite()
        || unit <= 0.0
        || !dpr.is_finite()
        || dpr <= 0.0
        || projection.active >= projection.tabs.len()
    {
        return;
    }
    let clip = screen.intersect(p.clip_rect());
    if !clip.is_finite() || !clip.is_positive() {
        return;
    }
    let p = p.with_clip_rect(clip);
    gallery::paint_recent_backplate(&p, screen, unit, true);
    gallery::paint_recent_rail(
        &p,
        screen.min,
        unit,
        projection.tabs,
        projection.active,
        projection.family,
        projection.flanks,
        |_, _| false,
    );
    gallery::paint_recent_heading(&p, screen.min, unit, projection.heading);
    for (index, card) in projection.cards.into_iter().enumerate() {
        let Some(texture) = card else { continue };
        if !texture.size.x.is_finite()
            || !texture.size.y.is_finite()
            || texture.size.x <= 0.0
            || texture.size.y <= texture.size.x
        {
            continue;
        }
        let rect = gallery::captured_card_rect(screen.min, unit, index, false);
        paint_measured_resting_shadow(&p, rect, CornerRadius::ZERO, unit);
        // Keep raster and UV identical to the native resting-art painter.
        paint_measured_resting_art(&p, rect, texture, dpr);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bigpicture::steam_ui::library::{cover_was_painted, paint_focus_last};
    use egui::{Pos2, Shape, TextureId, vec2};

    #[test]
    fn w52_grid_partitions_only_the_final_focus_and_keeps_resting_order() {
        let mut cells: Vec<_> = (1000..1036).collect();
        let original = cells.clone();
        let mut checks = 0;
        paint_focus_last(&mut cells, |&n| { checks += 1; n == 1013 });
        assert_eq!(checks, 14);
        assert_eq!(cells.pop(), Some(1013));
        assert!(cells.into_iter().eq(original.iter().copied().filter(|&n| n != 1013)));
        let mut cells = original.clone();
        paint_focus_last(&mut cells, |&n| n == 2048);
        assert_eq!(cells, original);
    }

    #[test]
    fn w52_grid_cover_receipt_uses_actual_body_not_the_registered_caption() {
        let body = Rect::from_min_max(egui::pos2(0.0, 10.0), egui::pos2(100.0, 100.0));
        let cover = Rect::from_min_max(egui::pos2(10.0, 0.0), egui::pos2(30.0, 10.0));
        assert!(!cover_was_painted(cover, body));
        assert!(cover_was_painted(cover.translate(vec2(0.0, 0.1)), body));
        assert!(!cover_was_painted(cover.translate(vec2(f32::NAN, 0.0)), body));
    }

    #[test]
    fn mixed_projection_clips_an_unrepacked_sparse_tail_at_150_percent_and_auto() {
        use egui::emath::{GUI_ROUNDING, GuiRounding};
        use gallery::RecentRailCategory as C;
        let tabs = [C::SteamOsCompatible, C::AllGames, C::Installed, C::Favorites,
            C::Collections, C::NonSteam, C::Soundtracks]
            .map(|category| gallery::RailTab { category, label: "Tab", count: None });
        for unit in [1.50, 1.10] {
            let view = Rect::from_min_size(Pos2::ZERO, vec2(1353.5, 761.5) * unit);
            let card = gallery::captured_card_rect(view.min, unit, 7, false);
            let footer = Rect::from_min_max(
                egui::pos2(view.left(), 30.0 * unit),
                egui::pos2(view.right(), card.center().y),
            );
            let id = TextureId::User(97);
            let mut root_clip = Rect::NOTHING;
            let mut out = egui::Context::default().run_ui(
                egui::RawInput { screen_rect: Some(view), ..Default::default() },
                |ui| {
                    root_clip = ui.painter().clip_rect();
                    let painter = ui.painter().with_clip_rect(footer);
                    let mut cards = [None; 12];
                    cards[7] = Some(SizedTexture::new(id, vec2(300.0, 450.0)));
                    paint_passive_library_projection(&painter, view, unit, 1.42,
                        PassiveLibraryProjection {tabs, active: 4, family: GlyphFamily::SteamDeck,
                            flanks: [SteamGlyph::Lb,SteamGlyph::Rb], heading: "Collection", cards});
                },
            );
            // This synthetic test inspects shapes, never submits an egui
            // frame to a renderer. Consume the unused atlas delta before any
            // geometry assertion, including the failure path.
            out.textures_delta.clear();

            // run_ui creates its root painter from viewport_rect(), which
            // deliberately rounds UI coordinates to egui's 1/32-point grid.
            // Compute the required intersection independently and compare
            // exactly, rather than tolerate clipping/reflow changes.
            let rounded_view = view.round_ui();
            assert_eq!(root_clip, rounded_view);
            let expected = footer.intersect(view).intersect(rounded_view);
            let residual = view.right() - rounded_view.right();
            assert!(residual.abs() <= GUI_ROUNDING * 0.5);
            if unit == 1.10 {
                // Auto: raw right 1488.8499755859375, rounded 1488.84375.
                // This is an actual inward viewport clip, not float noise
                // that grants permission to paint beyond the root.
                assert!(residual > 0.0);
                assert_ne!(expected, footer);
            } else {
                assert_eq!(expected, footer);
            }
            let mut meshes = out.shapes.iter().filter_map(|shape| match &shape.shape {
                Shape::Mesh(mesh) if mesh.texture_id == id => Some((shape.clip_rect, mesh)),
                _ => None,
            });
            let (clip, mesh) = meshes.next().expect("sparse final art keeps its measured ordinal");
            assert!(meshes.next().is_none(), "one sparse source is painted once");
            assert_eq!(clip, expected);
            assert!(clip.is_positive() && footer.contains_rect(clip) && root_clip.contains_rect(clip));
            assert_eq!(clip.bottom(), footer.bottom());
            // Counterexamples: a lost footer would expose the lower half;
            // repacking the lone sparse source toward ordinal zero is wrong.
            assert_ne!(clip, view.intersect(rounded_view));
            assert!(!clip.contains_rect(card) && clip.intersect(card).is_positive());
            let first = gallery::captured_card_rect(view.min, unit, 0, false);
            assert!(!mesh.vertices.is_empty());
            assert!(mesh.vertices.iter().all(|vertex| card.expand(1.0).contains(vertex.pos)));
            assert!(mesh.vertices.iter().all(|vertex| !first.expand(1.0).contains(vertex.pos)));
            assert!(mesh.vertices.iter().any(|vertex| clip.contains(vertex.pos)));
            assert!(mesh.vertices.iter().any(|vertex| vertex.pos.y > footer.bottom()));
        }
    }

    #[test]
    fn staged_projection_rejects_non_portraits_and_preserves_the_slot_origin() {
        let view = Rect::from_min_size(Pos2::ZERO, vec2(1353.5, 761.0));
        let rect = gallery::captured_card_rect(view.min, 1.0, 7, false);
        assert_eq!([rect.left(), rect.top()], [264.0, 448.5]);
        use gallery::RecentRailCategory as C;
        let tabs = [
            C::SteamOsCompatible, C::AllGames, C::Installed, C::Favorites,
            C::Collections, C::NonSteam, C::Soundtracks,
        ].map(|category| gallery::RailTab { category, label: "Tab", count: None });
        for (size, admitted) in [
            (vec2(20.0, 30.0), true),
            (vec2(30.0, 20.0), false),
            (vec2(0.0, 30.0), false),
            (vec2(f32::NAN, 30.0), false),
        ] {
            let ctx = egui::Context::default();
            let id = TextureId::User(77);
            let mut out = ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(view),
                    ..Default::default()
                },
                |ui| {
                    let mut cards = [None; 12];
                    cards[7] = Some(SizedTexture::new(id, size));
                    paint_passive_library_projection(
                        ui.painter(),
                        view,
                        1.0,
                        1.42,
                        PassiveLibraryProjection {
                            tabs,
                            active: 2,
                            family: GlyphFamily::SteamDeck,
                            flanks: [SteamGlyph::Lb, SteamGlyph::Rb],
                            heading: "Recent",
                            cards,
                        },
                    );
                },
            );
            out.textures_delta.clear();
            let mesh = out.shapes.iter().find_map(|shape| match &shape.shape {
                Shape::Mesh(mesh) if mesh.texture_id == id => Some(mesh),
                _ => None,
            });
            assert_eq!(mesh.is_some(), admitted);
            if let Some(mesh) = mesh {
                assert!(mesh.vertices.iter().all(|v| rect.expand(1.0).contains(v.pos)));
            }
        }
    }

    #[test]
    fn passive_projection_delegates_portrait_raster_and_rail_to_shared_library_painter() {
        use gallery::RecentRailCategory as C;
        let view = Rect::from_min_size(Pos2::ZERO, vec2(1353.5, 761.5));
        let cats = [
            C::SteamOsCompatible, C::AllGames, C::Installed, C::Favorites,
            C::Collections, C::NonSteam, C::Soundtracks,
        ];
        let tabs = std::array::from_fn(|i| gallery::RailTab {
            category: cats[i], label: "Tab", count: Some(i),
        });
        let id = TextureId::User(88);
        let mut cards = [None; 12];
        cards[0] = Some(SizedTexture::new(id, vec2(300.0, 450.0)));
        let ctx = egui::Context::default();
        let mut out_proj = ctx.run_ui(
            egui::RawInput { screen_rect: Some(view), ..Default::default() },
            |ui| {
                paint_passive_library_projection(
                    ui.painter(),
                    view,
                    1.0,
                    1.42,
                    PassiveLibraryProjection {
                        tabs,
                        active: 2,
                        family: GlyphFamily::SteamDeck,
                        flanks: [SteamGlyph::Lb, SteamGlyph::Rb],
                        heading: "Recent",
                        cards,
                    },
                );
            },
        );
        out_proj.textures_delta.clear();
        let proj_mesh = out_proj.shapes.iter().find_map(|s| match &s.shape {
            Shape::Mesh(m) if m.texture_id == id => Some(m.clone()),
            _ => None,
        }).expect("projected portrait mesh");

        let rect = gallery::captured_card_rect(view.min, 1.0, 0, false);
        let mut out_direct = ctx.run_ui(
            egui::RawInput { screen_rect: Some(view), ..Default::default() },
            |ui| {
                assert!(paint_measured_resting_art(
                    ui.painter(),
                    rect,
                    SizedTexture::new(id, vec2(300.0, 450.0)),
                    1.42,
                ));
            },
        );
        out_direct.textures_delta.clear();
        let direct_mesh = out_direct.shapes.iter().find_map(|s| match &s.shape {
            Shape::Mesh(m) if m.texture_id == id => Some(m.clone()),
            _ => None,
        }).expect("direct measured portrait mesh");
        assert_eq!(proj_mesh.vertices, direct_mesh.vertices);
    }
}
