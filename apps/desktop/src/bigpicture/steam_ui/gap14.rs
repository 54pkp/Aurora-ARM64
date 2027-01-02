//! W195 gap14. All coordinates below are design units, never captured pixels.
//! New art is resolved only from this installation's existing disk image cache.
use egui::{
    Align2, Color32, CornerRadius, Id, Painter, Pos2, Rect, Stroke, StrokeKind, Ui, pos2, vec2,
};
use i18n::t;
use model::{AppId, art};
use ui::{icons, widgets as w};

use super::{
    library::{LibraryAction, LibraryCardActivation, RootCollectionView},
    primitives,
};
use crate::bigpicture::{BigPicture, focus::Place, paint, steam_skin::SpPalette};

#[path = "gap14_rules.rs"]
mod rules;
pub(in crate::bigpicture) use rules::demo_parent;
pub(super) use rules::{activity_context, collection_body_top};

pub(super) fn reference(screen: Rect, ppp: f32, scale: f32, allowed: bool) -> Option<f32> {
    if !primitives::rect_is_finite(screen) { return None; }
    super::gap5_geometry::reference_unit(screen.width(), screen.height(), ppp, scale, allowed, false)
}

/// Keep the body in page space. Only the focusable strip is pinned; no duplicate tab IDs.
pub(super) fn strip(flow: Rect, view: Rect, clip: Rect, unit: Option<f32>) -> (Rect, Rect) {
    if unit.is_none() {
        return (flow, clip);
    }
    let bar = flow.translate(vec2(
        0.0,
        rules::pinned_top(flow.top(), view.top()) - flow.top(),
    ));
    (
        bar,
        clip.intersect(Rect::from_min_max(
            pos2(view.left(), bar.bottom()),
            view.max,
        )),
    )
}

#[derive(Clone, Copy)]
struct CollectionLayout {
    origin: Pos2,
    columns: usize,
    side: f32,
    gap: f32,
}

impl CollectionLayout {
    fn new(view: Rect, top: f32, scale: f32) -> Self {
        let inset = (24.0 * scale).min(view.width() * 0.04);
        let width = (view.width() - 2.0 * inset).max(1.0);
        let gap = (20.0 * scale).min(width * 0.06);
        let columns = ((width + gap) / (210.0 * scale + gap)).floor().clamp(1.0, 8.0) as usize;
        let side = ((width - gap * (columns - 1) as f32) / columns as f32).max(1.0);
        Self { origin: pos2(view.left() + inset, top), columns, gap, side }
    }
    fn cell(self, index: usize) -> Rect {
        let step = self.side + self.gap;
        let offset = vec2((index % self.columns) as f32, (index / self.columns) as f32) * step;
        Rect::from_min_size(self.origin + offset, vec2(self.side, self.side))
    }
}

fn tex(ui: &Ui, url: &str, size: egui::Vec2) -> Option<egui::TextureId> {
    // Prefix the sized request as well, so the decoder asks for cached bytes, never the remote URL.
    let sized = w::sized_url(url, size * ui.ctx().pixels_per_point(), true);
    let key = format!("{}{}", crate::image_cache::CACHED_ART_PREFIX, sized);
    match ui
        .ctx()
        .try_load_texture(&key, egui::TextureOptions::LINEAR, Default::default())
    {
        Ok(egui::load::TexturePoll::Ready { texture }) => Some(texture.id),
        _ => None,
    }
}

fn collage(ui: &Ui, p: &Painter, card: Rect, apps: &[AppId], u: f32) {
    let p = p.with_clip_rect(p.clip_rect().intersect(card));
    p.rect_filled(card, 0, Color32::from_rgb(48, 53, 60));
    // Four account-scoped portraits repeat on one tilted plane; nothing identifies a captured collection.
    let urls: Vec<_> = apps
        .iter()
        .copied()
        .filter(|id| *id != 0)
        .take(4)
        .map(|id| tex(ui, &art::capsule(id), vec2(162.0, 244.0) * u))
        .collect();
    if !urls.is_empty() {
        let proj = |x: f32, y: f32| {
            let d = 1.0 + (y * 0.07).clamp(-0.22, 0.22);
            card.center()
                + vec2((0.80 * x + 0.60 * y) / d, (-0.60 * x + 0.80 * y) / d) * card.width()
        };
        for row in -2..=2i32 {
            for col in -2..=2i32 {
                let idx = (row * 3 + col).rem_euclid(urls.len() as i32) as usize;
                let (x, y) = (col as f32 * 0.47, row as f32 * 0.70);
                let pts = [
                    proj(x - 0.216, y - 0.324),
                    proj(x + 0.216, y - 0.324),
                    proj(x + 0.216, y + 0.324),
                    proj(x - 0.216, y + 0.324),
                ];
                if !Rect::from_points(&pts).intersects(p.clip_rect()) {
                    continue;
                }
                if let Some(texture) = urls[idx] {
                    let mut mesh = egui::Mesh::with_texture(texture);
                    for (pos, uv) in pts.into_iter().zip([
                        pos2(0., 0.),
                        pos2(1., 0.),
                        pos2(1., 1.),
                        pos2(0., 1.),
                    ]) {
                        mesh.vertices.push(egui::epaint::Vertex {
                            pos,
                            uv,
                            color: Color32::WHITE,
                        });
                    }
                    mesh.indices.extend([0, 1, 2, 0, 2, 3]);
                    p.add(mesh);
                } else {
                    p.add(egui::Shape::convex_polygon(
                        pts.to_vec(),
                        Color32::from_gray(51 + 5 * idx as u8),
                        Stroke::NONE,
                    ));
                }
            }
        }
    }
    w::gradient(
        &p,
        card,
        Color32::from_black_alpha(12),
        Color32::from_black_alpha(174),
        false,
    );
}

pub(super) fn collections(
    bp: &mut BigPicture,
    ui: &Ui,
    view: Rect,
    top: f32,
    clip: Rect,
    cards: RootCollectionView<'_>,
    activation: &mut LibraryCardActivation,
    u: f32,
    s: f32,
) -> (f32, Option<LibraryAction>) {
    let layout = CollectionLayout::new(view, top, s);
    let origin = layout.origin;
    let mut action = None;
    if let Some(card) = cards.get(0) {
        bp.preferred = Some(super::library::collection_card_id(&card.key));
    }
    for (idx, card) in cards.iter().enumerate() {
        let rect = layout.cell(idx);
        let u = layout.side / 351.0;
        let id = super::library::collection_card_id(&card.key);
        let hit = bp.focus.item(ui, id, rect, clip, Place::Page);
        if let Some(resp) = &hit.response {
            resp.widget_info(|| {
                egui::WidgetInfo::labeled(egui::Role::Button, ui.is_enabled(),
                    super::library::collection_accessible_name(card))
            });
        }
        if activation.accepts_owner(card.key.owner())
            && activation.allow(bp, ui, id, rect, clip.intersect(view), &hit) && action.is_none()
        {
            action = Some(LibraryAction::OpenCollection(
                card.key.clone(),
                card.name.clone(),
            ));
        }
        if !rect.intersect(clip).is_positive() {
            continue;
        }
        let p = ui.painter().with_clip_rect(clip);
        collage(ui, &p, rect, &card.collage_apps, u);
        let mut job = egui::text::LayoutJob::simple(
            card.name.clone(),
            w::font_bold(34.0 * u),
            Color32::WHITE,
            rect.width() - 30.0 * u,
        );
        job.halign = egui::Align::Center;
        job.wrap.max_rows = 2;
        let galley = p.layout_job(job);
        let foot = rect.top() + 250.0 * u;
        p.galley(
            pos2(rect.center().x, foot - galley.size().y),
            galley,
            Color32::WHITE,
        );
        p.text(
            pos2(rect.center().x, rect.top() + 278.0 * u),
            Align2::CENTER_CENTER,
            format!("( {} )", super::library::collection_count_text(card.count,card.eligible_total)),
            w::font(28.0 * u),
            Color32::from_gray(217),
        );
        let badge = super::library::paint_collection_dynamic_badge(&p,&card.key,
            Rect::from_min_max(pos2(rect.left(),rect.top()+300.0*u),rect.max),u);
        if card.read_only_steam {
            let label_pos = pos2(rect.center().x,rect.top()+rect.height()*0.91);
            if let Some(badge) = badge {
                paint::line(&p,label_pos,Align2::CENTER_CENTER,t!("Read-only"),w::font(21.0*u),
                    Color32::WHITE,(2.0*(badge.left()-rect.center().x-4.0*u)).max(1.0));
            } else {
                p.text(label_pos,Align2::CENTER_CENTER,t!("Read-only"),w::font(21.0*u),Color32::WHITE);
            }
        }
        if hit.focused {
            bp.focus.hide_ring();
            p.rect_stroke(
                rect.expand(5.0 * u),
                CornerRadius::ZERO,
                Stroke::new(3.0 * u, Color32::from_white_alpha(158)),
                StrokeKind::Inside,
            );
        }
    }
    let rows = cards.len().div_ceil(layout.columns);
    let mut bottom = if rows == 0 {
        top
    } else {
        layout.cell((rows - 1) * layout.columns).bottom()
    };
    // Keep the live local-management action in the focus order, after the real collection grid.
    if cards.can_manage_local_collections() {
        let r = Rect::from_min_size(
            pos2(origin.x, bottom + 24.0 * u),
            vec2(260.0 * s, paint::row_height(44.0, s)),
        );
        let hit = primitives::sp_button(
            ui,
            &mut bp.focus,
            Id::unique("bp-steam-lib-manage-local-collections"),
            r,
            clip,
            Some(icons::TAG),
            t!("Local collections"),
            primitives::SpButtonKind::Neutral,
            None,
            s,
        );
        if hit.activated && action.is_none() {
            action = Some(LibraryAction::OpenLocalCollectionsManager);
        }
        bottom = r.bottom();
    }
    (bottom, action)
}

/// A live demo may point to its full game. The card has exactly one button / id / action.
pub(super) fn full_game(
    bp: &mut BigPicture,
    ui: &Ui,
    area: Rect,
    clip: Rect,
    demo: AppId,
    parent: AppId,
    title: &str,
    u: f32,
) -> (f32, bool) {
    let rect = Rect::from_min_size(area.min, vec2(area.width(), 351.0 * u));
    let art = Rect::from_min_size(rect.min + vec2(19., 19.) * u, vec2(570., 285.) * u);
    let text_x = art.right() + 19.0 * u;
    let max_w = (rect.right() - text_x - 19.0 * u).max(1.);
    let button = Rect::from_min_size(
        pos2(text_x, rect.top() + 225.0 * u),
        vec2((304.0 * u).min(max_w), 62.0 * u),
    );
    let hit = bp.focus.item(
        ui,
        Id::unique(("w195-full-game-store", demo, parent)),
        button,
        clip,
        Place::Page,
    );
    let p = ui.painter().with_clip_rect(clip.intersect(rect));
    if p.clip_rect().is_positive() {
        w::gradient(
            &p,
            rect,
            Color32::from_rgb(42, 43, 47),
            Color32::from_rgb(54, 58, 67),
            false,
        );
        if art.intersects(p.clip_rect()) {
            p.rect_filled(art, 0, SpPalette::GREYNEUTRAL_3);
            if let Some(id) = tex(ui, &art::header(parent), art.size()) {
                p.image(
                    id,
                    art,
                    Rect::from_min_max(Pos2::ZERO, pos2(1., 1.)),
                    Color32::WHITE,
                );
            }
        }
        let label = t!("View full game");
        paint::line(
            &p,
            pos2(text_x, rect.top() + 83.0 * u),
            Align2::LEFT_CENTER,
            label,
            w::font(26.0 * u),
            SpPalette::GREYNEUTRAL_12,
            max_w,
        );
        paint::line(
            &p,
            pos2(text_x, rect.top() + 137.0 * u),
            Align2::LEFT_CENTER,
            title,
            w::font(43.0 * u),
            Color32::WHITE,
            max_w,
        );
        let (face, ink) = if hit.focused {
            (SpPalette::FOCUS_BG, SpPalette::FOCUS_INK)
        } else {
            (SpPalette::GREYNEUTRAL_7, SpPalette::HIGH_EMPHASIS)
        };
        p.rect_filled(button, 3.0 * u, face);
        paint::line(
            &p,
            button.center(),
            Align2::CENTER_CENTER,
            t!("Store page"),
            w::font(29.0 * u),
            ink,
            button.width() - 12.0 * u,
        );
        if hit.focused {
            bp.focus.ring_around_clipped(button, 3.0 * u, clip);
        }
        if let Some(resp) = &hit.response {
            resp.widget_info(|| {
                egui::WidgetInfo::labeled(egui::Role::Button, ui.is_enabled(), t!("Store page"))
            });
        }
    }
    (rect.height(), hit.activated)
}

/// Date/context labels and entries come only from the current game's actual events.
pub(super) fn activity_entry(
    bp: &mut BigPicture,
    ui: &Ui,
    area: Rect,
    clip: Rect,
    title: &str,
    context: &str,
    id: Option<Id>,
    image: Option<&str>,
    u: f32,
) -> (f32, bool) {
    let inner = area.shrink2(vec2(19.0 * u, 0.0));
    let (label_h, h, after) = rules::entry_vertical(!context.is_empty(), u);
    let row = Rect::from_min_size(
        pos2(inner.left(), area.top() + label_h),
        vec2(inner.width(), h),
    );
    let hit = id.map(|id| bp.focus.item(ui, id, row, clip, Place::Page));
    let p = ui.painter().with_clip_rect(clip);
    if label_h > 0.0 {
        let font = w::font(26.0 * u);
        let width = paint::text_width(&p, context, font.clone()).min(inner.width() * 0.65);
        let y = area.top() + 21.0 * u;
        paint::line(
            &p,
            pos2(inner.left(), y),
            Align2::LEFT_CENTER,
            context,
            font,
            SpPalette::GREYNEUTRAL_11,
            width,
        );
        p.line_segment(
            [
                pos2(inner.left() + width + 16.0 * u, y),
                pos2(inner.right(), y),
            ],
            Stroke::new(u, SpPalette::GREYNEUTRAL_6),
        );
    }
    if row.intersects(clip) {
        p.rect_filled(row, 0, SpPalette::GREYNEUTRAL_5);
        let mut x = row.left() + 13.0 * u;
        if let Some(url) = image {
            let size = vec2(58., 58.) * u;
            if let Some(id) = tex(ui, url, size) {
                let art = Rect::from_min_size(pos2(x, row.center().y - size.y * 0.5), size);
                p.image(
                    id,
                    art,
                    Rect::from_min_max(Pos2::ZERO, pos2(1., 1.)),
                    Color32::WHITE,
                );
                x = art.right() + 16.0 * u;
            }
        }
        paint::line(
            &p,
            pos2(x, row.center().y),
            Align2::LEFT_CENTER,
            title,
            w::font(28.0 * u),
            SpPalette::HIGH_EMPHASIS,
            (row.right() - x - 16.0 * u).max(1.0),
        );
    }
    if let Some(hit) = &hit {
        if let Some(r) = &hit.response {
            r.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, ui.is_enabled(), title));
        }
        if hit.focused {
            bp.focus.ring_around_clipped(row, 0.0, clip);
        }
    }
    (
        label_h + row.height() + after,
        hit.is_some_and(|h| h.activated),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn w195_gap14_tab_stays_visible_while_original_grid_flows() {
        let view = Rect::from_min_max(pos2(0., 76.), pos2(1920., 1003.));
        for scroll in [0., 191., 653., 1024., 4400.] {
            let flow = Rect::from_min_size(pos2(0., view.top() - scroll), vec2(view.width(), 110.));
            let (pinned, body) = strip(flow, view, view, Some(1.));
            assert_eq!(pinned.top(), 76.);
            assert_eq!(body.top(), 186.);
            assert_eq!(body.bottom(), 1003.);
            assert_eq!(strip(flow, view, view, None), (flow, view));
        }
    }
    #[test]
    fn collection_geometry_wraps_at_the_available_width() {
        for width in [360.0, 800.0, 1280.0, 1920.0] {
            let view = Rect::from_min_size(pos2(9., 10.), vec2(width, 700.));
            let grid = CollectionLayout::new(view, 70., 1.6);
            assert!(view.contains_rect(grid.cell(0)));
            assert!(grid.cell(grid.columns - 1).right() <= view.right());
            assert_eq!(grid.cell(grid.columns).left(), grid.cell(0).left());
            assert!(grid.cell(grid.columns).top() > grid.cell(0).bottom());
        }
    }
    #[test]
    fn w195_gap14_only_true_demos_offer_their_distinct_full_game() {
        assert_eq!(demo_parent("Demo", 42, Some(18)), Some(18));
        for (kind, app, parent) in [
            ("game", 42, Some(18)),
            ("dlc", 42, Some(18)),
            ("demo", 0, Some(18)),
            ("demo", 42, Some(0)),
            ("demo", 42, Some(42)),
            ("demo", 42, None),
        ] {
            assert_eq!(demo_parent(kind, app, parent), None);
        }
    }
    #[test]
    fn w195_gap14_reference_gate_preserves_other_hosts_and_zoom() {
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1920., 1080.));
        assert_eq!(reference(screen, 1., 1.8, true), Some(1.));
        assert!(reference(screen, 1., 1.8, false).is_none());
        assert_eq!(reference(screen, 1., 3., true), Some(1.5));
        assert!(
            reference(
                Rect::from_min_size(Pos2::ZERO, vec2(800., 600.)),
                1.,
                1.8,
                true
            )
            .is_some()
        );
    }
}

#[cfg(test)]
mod m54y_collection_collage {
    use super::*;
    use egui::load::{
        LoadError, SizeHint, SizedTexture, TextureLoadResult, TextureLoader, TexturePoll,
    };
    use std::sync::{Arc, Mutex};

    struct CacheFixture {
        slots: Vec<(String, Option<egui::TextureId>)>,
        requests: Mutex<Vec<String>>,
    }

    impl TextureLoader for CacheFixture {
        fn id(&self) -> &str {
            concat!(module_path!(), "::CacheFixture")
        }

        fn load(
            &self,
            _: &egui::Context,
            uri: &str,
            _: egui::TextureOptions,
            _: SizeHint,
        ) -> TextureLoadResult {
            self.requests.lock().unwrap().push(uri.to_owned());
            for (key, texture) in &self.slots {
                if uri == key {
                    return match texture {
                        Some(id) => Ok(TexturePoll::Ready {
                            texture: SizedTexture::new(*id, vec2(2.0, 3.0)),
                        }),
                        None => Ok(TexturePoll::Pending { size: None }),
                    };
                }
            }
            Err(LoadError::NotSupported)
        }

        fn forget(&self, _: &str) {}

        fn forget_all(&self) {}

        fn byte_size(&self) -> usize {
            0
        }
    }

    fn check_collage(apps: &[AppId], present: &[bool]) {
        for (width, user, ppp, ppi) in [
            (1280., 1.0, 1.0, None),
            (1340., 1.5, 1.42, None),
            (900., 1.0, 1.42, Some(260.)),
        ] {
            let ctx = egui::Context::default();
            let view = Rect::from_min_size(pos2(9., 14.), vec2(width, 720.));
            let scale = crate::bigpicture::picture_scale(view, ppp, 1.0, ppi, user, false);
            let flow = Rect::from_min_size(pos2(view.left(), view.top() - 52.), vec2(width, 96.));
            let (rail, body) = strip(flow, view, view, Some(1.));
            let layout = CollectionLayout::new(view, rail.bottom() - 31., scale);
            let card = layout.cell(0);
            let parent_clip = body.intersect(Rect::from_min_max(
                pos2(card.left() - 11., rail.bottom()),
                pos2(card.right() + 11., card.bottom() - 1.),
            ));
            let card_clip = parent_clip.intersect(card);
            assert!(card_clip.is_positive());
            assert_ne!(parent_clip, card_clip);
            assert!(!card_clip.intersects(layout.cell(1)));
            let u = layout.side / 351.;
            let mut raw = egui::RawInput {
                screen_rect: Some(view),
                ..Default::default()
            };
            raw.viewports
                .get_mut(&egui::ViewportId::ROOT)
                .unwrap()
                .native_pixels_per_point = Some(ppp);
            let mut handles = Vec::new();
            let slots: Vec<_> = apps
                .iter()
                .copied()
                .filter(|id| *id != 0)
                .take(4)
                .zip(present.iter().copied())
                .enumerate()
                .map(|(slot, (id, available))| {
                    let uri = format!(
                        "{}{}",
                        crate::image_cache::CACHED_ART_PREFIX,
                        w::sized_url(&art::capsule(id), vec2(162., 244.) * u * ppp, true),
                    );
                    let texture = available.then(|| {
                        let pixel = Color32::from_rgb(190, 20 + slot as u8 * 43, 10);
                        let handle = ctx.load_texture(
                            format!("m54y synthetic tile {slot}"),
                            egui::ColorImage::filled([2, 3], pixel),
                            egui::TextureOptions::LINEAR,
                        );
                        let id = handle.id();
                        handles.push(handle);
                        id
                    });
                    (uri, texture)
                })
                .collect();
            let fixture = Arc::new(CacheFixture {
                slots,
                requests: Mutex::new(Vec::new()),
            });
            ctx.add_texture_loader(fixture.clone());
            let mut output = ctx.run_ui(raw, |ui| {
                assert_eq!(ui.ctx().pixels_per_point(), ppp);
                let painter = ui.painter().with_clip_rect(parent_clip);
                collage(ui, &painter, card, apps, u);
            });
            let mut texture_state = crate::test_textures::FrameTextures::default();
            texture_state.with_frame(&mut output, |resident, frame| {
                let mut textured = Vec::new();
                let mut outside_vertex = false;
                for clipped in &frame.shapes {
                    let egui::Shape::Mesh(mesh) = &clipped.shape else {
                        continue;
                    };
                    if mesh.texture_id == egui::TextureId::default() {
                        continue;
                    }
                    assert_eq!(clipped.clip_rect, card_clip);
                    assert!(mesh.is_valid());
                    assert_eq!(mesh.indices.len(), 6);
                    assert_eq!(mesh.vertices.len(), 4);
                    assert_eq!(
                        mesh.vertices.iter().map(|v| v.uv).collect::<Vec<_>>(),
                        [pos2(0., 0.), pos2(1., 0.), pos2(1., 1.), pos2(0., 1.)]
                    );
                    outside_vertex |= mesh.vertices.iter().any(|v| !card_clip.contains(v.pos));
                    textured.push(mesh.texture_id);
                }
                let mut expected = 0;
                for (slot, (_, texture)) in fixture.slots.iter().enumerate() {
                    if let Some(id) = texture {
                        expected += 1;
                        assert!(textured.iter().filter(|&&used| used == *id).count() >= 2);
                        let image = resident.image(*id).unwrap();
                        assert_eq!(image.size, [2, 3]);
                        assert_eq!(image.pixels[0], Color32::from_rgb(190, 20 + slot as u8 * 43, 10));
                    }
                }
                textured.sort_unstable();
                textured.dedup();
                assert_eq!(textured.len(), expected);
                assert!(outside_vertex, "test must exercise a tile crossing the clip");
                if let Some(missing) = present.iter().position(|available| !available) {
                    assert!(frame.shapes.iter().any(|shape| {
                        shape.clip_rect == card_clip
                            && matches!(&shape.shape, egui::Shape::Path(path)
                                if path.closed && path.fill == Color32::from_gray(51 + 5 * missing as u8))
                    }));
                }
            });
            let requests = fixture.requests.lock().unwrap();
            assert_eq!(
                requests.as_slice(),
                fixture
                    .slots
                    .iter()
                    .map(|(uri, _)| uri.as_str())
                    .collect::<Vec<_>>()
                    .as_slice(),
            );
            drop(requests);
            drop(handles);
            let mut cleanup = ctx.run_ui(Default::default(), |_| {});
            texture_state.finish(&mut cleanup);
        }
    }

    #[test]
    fn missing_middle_portrait_keeps_the_other_tile_ids_and_card_scissor() {
        check_collage(
            &[0, 910_001, 910_002, 910_003, 910_004, 910_005],
            &[true, false, true, true],
        );
    }

    #[test]
    fn single_portrait_repeats_without_registering_a_sibling_or_leaking_into_rail() {
        check_collage(&[910_021], &[true]);
    }
}
