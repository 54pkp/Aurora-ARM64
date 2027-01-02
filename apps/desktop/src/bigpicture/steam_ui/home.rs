//! SteamOS Game Mode 1:1 Home Screen (`sp.js` `mod 20566` / `mod 39287` / `mod 62645`).
//!
//! Empirical Odin 3 / Steam Deck specifications enforced here:
//! - Full-bleed art from the last selected game's Hero slot with Steam BigArt's
//!   opacity mask. Non-game focus holds the current scene without stealing focus.
//!   The Top Bar keeps its separate scroll-fade and the Hero cache is bounded.
//! - Recent Games carousel: first card strictly `460:215` (`1.5 * 460/215 * portrait_w`),
//!   subsequent cards strictly `2:3` (`172 × 258px` at `1280px` logical width), uniform
//!   `12px` card gap, subtle `2px` vertical `.FeaturedSeparator` between card `0` and `1`,
//!   and tail `GoToLibrary` (`2:3`) tile.
//! - Keep artwork free of UI text; an unloaded capsule shows a clipped, single-line game name
//!   instead. Unfocused cards have no label beneath. Two-pass paint draws the focused card last above neighbors
//!   with `.CarouselCapsuleBackgroundGlow`, up to 1.04x zoom (1.025x on legacy Odin featured cards; the calibrated wide card already has its final CSS size), sheen, `.FocusRing`, and a
//!   `52px` `.CarouselGameLabelWrapper` strictly beneath the focused game card only.
//! - Centered lower 3-tab strip (`What's New` / `Friends` / `Recommended`) flanked by
//!   vector `[LB]` / `[RB]` badges switching natively via `Frame::{lb, rb}` or activation.

use std::collections::VecDeque;

use egui::{
    Align2, Color32, CornerRadius, Id, Mesh, Painter, Pos2, Rect, Stroke, StrokeKind, Ui, pos2,
    vec2,
};
use i18n::t;
use model::{AppId, SteamId, art};
use ui::{icons, widgets as w};

use super::super::focus::{Focus, Hit, Place};
use super::super::paint::{self, GlyphFamily};
use super::super::steam_skin::{SpMetrics, SpMotion, SpPalette, SpTypography};
use super::super::{BigPicture, DEFAULT_HEADER_BG_OPACITY, Frame};
use super::library::gap15;
use super::primitives::{self, SpCapsuleStyle, SpTabItem};
#[path = "gap16_home.rs"]
pub(super) mod gap16;
#[path = "home_scene_paint.rs"]
pub(super) mod home_scene_paint;

#[path = "home_hero_motion.rs"]
mod hero_motion;
#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
#[path = "home_status_thread.rs"]
pub(in crate::bigpicture) mod status_thread;

pub(in crate::bigpicture) fn status_thread_object(event: Id) -> Id {
    Id::unique((event, "read-status-comments"))
}

#[path = "home_news_menu.rs"]
pub(in crate::bigpicture) mod news_menu;

const MAX_BACKDROP_LRU: usize = 6;

/// URI order only: the image loader still owns textures and can trim all of them on launch.
#[derive(Clone, Default)]
struct HomeBackdropLru(VecDeque<String>);

impl HomeBackdropLru {
    fn touch(&mut self, uri: &str) -> Option<String> {
        if self.0.back().is_some_and(|last| last == uri) {
            return None;
        }
        if let Some(index) = self.0.iter().position(|entry| entry == uri) {
            let entry = self.0.remove(index)?;
            self.0.push_back(entry);
            return None;
        }
        let evicted = if self.0.len() == MAX_BACKDROP_LRU { self.0.pop_front() } else { None };
        self.0.push_back(uri.to_owned());
        evicted
    }
}

fn home_backdrop_retains(ctx: &egui::Context, uri: &str) -> bool {
    ctx.data(|d| d.get_temp::<HomeBackdropLru>(Id::unique("steam-home-backdrop-lru")))
        .is_some_and(|lru| lru.0.iter().any(|resident| resident == uri))
}

fn clear_home_backdrop_cache(ctx: &egui::Context, active: Option<&str>, keep: Option<&str>) {
    let id = Id::unique("steam-home-backdrop-lru");
    let old = ctx.data_mut(|d| d.remove_temp::<HomeBackdropLru>(id));
    if let Some(old) = old {
        for uri in old.0 {
            if Some(uri.as_str()) != keep && !hero_motion::backdrop_in_use(ctx, &uri) {
                ctx.forget_image(&uri);
            }
        }
    } else if let Some(old) = active.filter(|uri| Some(*uri) != keep && !hero_motion::backdrop_in_use(ctx, uri)) {
        ctx.forget_image(old);
    }
}
fn sync_home_backdrop(ctx: &egui::Context, active: &mut Option<String>, next: Option<String>) {
    let id = Id::unique("steam-home-backdrop-lru");
    if next.is_some() && active.as_deref() == next.as_deref()
        && ctx.data(|d| d.get_temp::<HomeBackdropLru>(id)).is_some() {
        return;
    }
    if active.is_none() || next.is_none() {
        clear_home_backdrop_cache(ctx, active.as_deref(), next.as_deref());
    }
    if let Some(uri) = next.as_deref() {
        let evicted = ctx.data_mut(|d| d.get_temp_mut_or_default::<HomeBackdropLru>(id).touch(uri));
        if let Some(uri) = evicted.filter(|uri| !hero_motion::backdrop_in_use(ctx, uri)) {
            ctx.forget_image(&uri);
        }
    }
    *active = next;
}

const HEADER_FADE_SCROLL_PX: f32 = 140.0;
include!("home_recents_paint.rs");

// These two integration regressions depend on the live capsule-art loader,
// focus/scroller and desktop theme. Keep the full tests under the real Home
// module, rather than importing desktop-only state into the paint-only include.
#[cfg(test)]
mod home_recents_production_tests {
    use super::*;

    #[test]
    fn w53_m55z_home_end_reversal_keeps_painted_cover_and_caption_separate() {
        use egui::load::{
            LoadError, SizeHint, SizedTexture, TextureLoadResult, TextureLoader, TexturePoll,
        };
        use std::sync::{
            Arc,
            atomic::{AtomicU8, Ordering},
        };

        const LAST: usize = 4;
        const PREVIOUS: usize = 3;
        const TARGET: &str = "https://fixture.invalid/m55z/last.jpg";
        const NEIGHBOUR: &str = "https://fixture.invalid/m55z/neighbour.jpg";
        const TITLE: &str = "The last game has a long but independent caption";
        const STATUS: &str = "Played recently";
        struct Covers {
            stage: AtomicU8,
            low: SizedTexture,
            high: SizedTexture,
            other: SizedTexture,
        }
        impl TextureLoader for Covers {
            fn id(&self) -> &str {
                "m55z-recents-end-reversal-fixture"
            }
            fn load(
                &self,
                _: &egui::Context,
                uri: &str,
                _: egui::TextureOptions,
                _: SizeHint,
            ) -> TextureLoadResult {
                let (source, ..) = w::parse_sized(uri).ok_or(LoadError::NotSupported)?;
                let texture = match (source, self.stage.load(Ordering::Relaxed)) {
                    (NEIGHBOUR, _) => self.other,
                    (TARGET, 0) => self.low,
                    (TARGET, 1) => return Ok(TexturePoll::Pending { size: None }),
                    (TARGET, _) => self.high,
                    _ => return Err(LoadError::NotSupported),
                };
                Ok(TexturePoll::Ready { texture })
            }
            fn forget(&self, _: &str) {}
            fn forget_all(&self) {}
            fn byte_size(&self) -> usize {
                0
            }
        }
        fn visit<'a>(outline: &'a egui::Shape, out: &mut Vec<&'a egui::Shape>) {
            if let egui::Shape::Vec(children) = outline {
                for shape in children {
                    visit(shape, out);
                }
            } else {
                out.push(outline);
            }
        }
        let ctx = egui::Context::default();
        let mut frames = crate::test_textures::FrameTextures::default();
        let texture = |label, size: [usize; 2], color| {
            ctx.load_texture(
                label,
                egui::ColorImage::filled(size, color),
                egui::TextureOptions::LINEAR,
            )
        };
        let low = texture("m55z-low", [8, 12], Color32::LIGHT_BLUE);
        let high = texture("m55z-high", [96, 144], Color32::LIGHT_GREEN);
        let other = texture("m55z-other", [32, 48], Color32::LIGHT_RED);
        let covers = Arc::new(Covers {
            stage: AtomicU8::new(0),
            low: (&low).into(),
            high: (&high).into(),
            other: (&other).into(),
        });
        ctx.add_texture_loader(covers.clone());

        let screen = Rect::from_min_size(Pos2::ZERO, vec2(540.0, 380.0));
        let layout = compute_home_carousel_layout(screen, 0.0, 5, 0.0, 1.0);
        let end = layout.content_width - layout.strip_rect.width();
        // Exact end, rapid reverse, then revisit end. Start with a genuinely
        // drawn low-resolution source, not a cached but still unseen image.
        let inputs = [
            (0.00, end, LAST, 0),
            (0.01, end - 24.0, PREVIOUS, 1),
            (0.02, end, LAST, 1),
            (0.03, end - 16.0, LAST, 2),
            (0.08, end, LAST, 2),
            (0.21, end, LAST, 2),
        ];
        for (sample, (time, scroll, focused, stage)) in inputs.into_iter().enumerate() {
            covers.stage.store(stage, Ordering::Relaxed);
            let layout = compute_home_carousel_layout(screen, 0.0, 5, scroll, 1.0);
            let mut selected = Rect::NOTHING;
            let mut out = ctx.run_ui(
                egui::RawInput {
                    time: Some(time),
                    screen_rect: Some(screen),
                    ..Default::default()
                },
                |ui| {
                    let mut child = ui.new_child(egui::UiBuilder::new().max_rect(screen));
                    child.set_clip_rect(screen);
                    // Same two-pass contract as Home: draw the focused card last,
                    // then overlay ink and the separate, below-card caption.
                    let unfocused = if focused == LAST { PREVIOUS } else { LAST };
                    for index in [unfocused, focused] {
                        let rect = layout.cards[index].rect;
                        let active = index == focused;
                        let hit = Hit {
                            focused: active,
                            activated: false,
                            glow: if active { 1.0 } else { 0.0 },
                            response: None,
                        };
                        let meta = primitives::CapsuleCoverMeta {
                            account: 7,
                            app_id: 700 + index as u32,
                            kind: primitives::CapsuleCoverKind::Portrait,
                            request_size: rect.size(),
                            upstream_pending: gap15::CardArtProbe::Checked(egui::Id::unique((
                                "m55z-art", index,
                            ))),
                        };
                        let uri = if index == LAST { TARGET } else { NEIGHBOUR };
                        let shown = primitives::sp_capsule_card_with_meta(
                            &child,
                            rect,
                            &[uri],
                            meta,
                            &hit,
                            SpCapsuleStyle::default(),
                            1.0,
                            0.0,
                            primitives::CapsuleArtTreatment::Standard,
                            |p, rect| {
                                paint_home_capsule_placeholder(p, rect, "M55Z MUST NOT SHOW", 1.0)
                            },
                        );
                        if active {
                            selected = shown;
                            home_scene_paint::paint_focused_portrait_contrast_lift(
                                child.painter(),
                                shown,
                            );
                        }
                    }
                    paint_home_captured_caption_shared(
                        child.painter(),
                        selected.left(),
                        selected.bottom(),
                        selected.width(),
                        1.0,
                        TITLE,
                        Some(STATUS),
                        1.0,
                    );
                },
            );
            frames.with_frame(&mut out, |textures, frame| {
                let mut art = Vec::new();
                let mut title_index = None;
                let mut status_index = None;
                let mut lift_index = None;
                for (index, clipped) in frame.shapes.iter().enumerate() {
                    let mut leaves = Vec::new();
                    visit(&clipped.shape, &mut leaves);
                    for shape in leaves {
                        if let egui::Shape::Text(text) = shape {
                            let s = &text.galley.job.text;
                            assert_ne!(s, "M55Z MUST NOT SHOW", "sample {sample}");
                            if s == TITLE || s == STATUS {
                                assert!(text.pos.y >= selected.bottom());
                                if s == TITLE {
                                    assert!(title_index.replace(index).is_none());
                                } else {
                                    assert!(status_index.replace(index).is_none());
                                }
                            }
                        }
                        let texture = match shape {
                            egui::Shape::Rect(rect) => rect
                                .brush
                                .as_ref()
                                .map(|b| (b.fill_texture_id, rect.fill.a())),
                            egui::Shape::Mesh(mesh) => Some((
                                mesh.texture_id,
                                mesh.vertices.iter().map(|v| v.color.a()).max().unwrap_or(0),
                            )),
                            _ => None,
                        };
                        if let Some((id, alpha)) = texture
                            && [low.id(), high.id(), other.id()].contains(&id)
                        {
                            assert!(
                                textures.image(id).is_some(),
                                "sample {sample}: dead cover texture"
                            );
                            art.push((index, id, alpha));
                        }
                        if let egui::Shape::Rect(rect) = shape
                            && rect.rect == selected
                            && rect.fill == Color32::from_rgba_unmultiplied(128, 128, 128, 13)
                        {
                            lift_index = Some(index);
                        }
                    }
                }
                let inks: Vec<_> = art.iter().map(|&(_, id, alpha)| (id, alpha)).collect();
                let solid_low = (low.id(), 255);
                let solid_other = (other.id(), 255);
                match sample {
                    0 | 2 | 3 => assert_eq!(inks, [solid_other, solid_low], "sample {sample}"),
                    1 => assert_eq!(
                        inks,
                        [solid_low, solid_other],
                        "reverse focus must paint last"
                    ),
                    4 => {
                        assert_eq!(&inks[..2], [solid_other, solid_low]);
                        assert_eq!(inks.len(), 3);
                        assert_eq!(inks[2].0, high.id());
                        assert!((1..255).contains(&inks[2].1));
                    }
                    5 => assert_eq!(inks, [solid_other, (high.id(), 255)]),
                    _ => unreachable!(),
                }
                assert!(
                    art.last().unwrap().0 < lift_index.unwrap(),
                    "lift must follow art"
                );
                assert!(
                    lift_index.unwrap() < title_index.unwrap(),
                    "lift cannot overpaint title"
                );
                assert!(title_index.unwrap() < status_index.unwrap());
            });
        }
    }
}

#[cfg(test)]
mod m57v_120hz_recents_tests {
    use super::*;
    use crate::bigpicture::focus::{Dir, Focus, Place, Scroller};
    use egui::load::{LoadError, SizeHint, SizedTexture, TextureLoadResult, TextureLoader, TexturePoll};

    #[test]
    fn rapid_120hz_directions_retarget_recents_without_moving_cover_or_tail_identity() {
        const COUNT: usize = 12;
        const LAST: usize = COUNT - 1;
        const TAIL: usize = COUNT;
        struct SyntheticCovers(Vec<SizedTexture>);
        impl TextureLoader for SyntheticCovers {
            fn id(&self) -> &str { "m57v-recents-synthetic" }
            fn load(&self, _: &egui::Context, uri: &str, _: egui::TextureOptions, _: SizeHint) -> TextureLoadResult {
                let (source, ..) = w::parse_sized(uri).ok_or(LoadError::NotSupported)?;
                let idx: usize = source.strip_prefix("https://fixture.invalid/m57v/")
                    .and_then(|suffix| suffix.strip_suffix(".jpg")).and_then(|s| s.parse().ok())
                    .ok_or(LoadError::NotSupported)?;
                self.0.get(idx).copied().map(|texture| TexturePoll::Ready { texture })
                    .ok_or(LoadError::NotSupported)
            }
            fn forget(&self, _: &str) {}
            fn forget_all(&self) {}
            fn byte_size(&self) -> usize { 0 }
        }
        fn leaves<'a>(shape: &'a egui::Shape, out: &mut Vec<&'a egui::Shape>) {
            if let egui::Shape::Vec(children) = shape {
                for child in children { leaves(child, out); }
            } else { out.push(shape); }
        }

        for (size, s, calibrated, dpr) in [
            (vec2(860.0, 620.0), 1.0_f32, false, 1.0_f32),
            (vec2(1353.5, 761.5), 1.0, true, 1.42),
            (vec2(930.0, 680.0), 1.5, false, 1.5),
        ] {
            let ctx = egui::Context::default();
            let mut textures = crate::test_textures::FrameTextures::default();
            let handles: Vec<_> = (0..COUNT).map(|index| ctx.load_texture(
                format!("m57v-{}", index),
                // Normal portrait (4:5) forces a center crop; a deliberate
                // wide fallback is a contained banner, per existing art policy.
                egui::ColorImage::filled(if index == 0 || index % 3 == 0 { [40, 16] } else { [16, 20] }, Color32::from_rgb(40 + index as u8 * 12, 70, 100)),
                egui::TextureOptions::LINEAR,
            )).collect();
            ctx.add_texture_loader(std::sync::Arc::new(SyntheticCovers(handles.iter().map(SizedTexture::from).collect())));
            let screen = Rect::from_min_size(Pos2::ZERO, size);
            let layout_at = |offset| if calibrated {
                compute_home_carousel_layout_calibrated(screen, screen, screen.top(), COUNT, offset, s)
            } else {
                compute_home_carousel_layout(screen, screen.top(), COUNT, offset, s)
            };
            let ids: Vec<_> = (0..=COUNT).map(|index| Id::unique(("m57v-recent", index))).collect();
            let mut focus = Focus::default();
            focus.current = Some(ids[0]);
            let mut scroller = Scroller::default();
            let theme = ui::Theme::default();
            let mut selected = 0;
            let mut seen_tail_partial = false;
            let mut seen_tail_full = false;
            let mut ring_settled = 0;
            let mut last_pos: f32 = 0.0;
            let mut last_target: f32 = 0.0;
            let mut reversed_while_moving = false;
            // One new direction each 8.333ms through right, immediate left,
            // right again, final tail, then reverse after settling.
            for sample in 0..155 {
                let dir = match sample {
                    1..=11 | 22..=32 => Some(Dir::Right),
                    12..=21 | 90..=93 => Some(Dir::Left),
                    94..=97 => Some(Dir::Right),
                    _ => None,
                };
                let previous = selected;
                match dir {
                    Some(Dir::Right) => selected = (selected + 1).min(TAIL),
                    Some(Dir::Left) => selected = selected.saturating_sub(1),
                    _ => {}
                }
                let pos_before = scroller.pos;
                let layout = layout_at(pos_before);
                let clip = screen;
                let rail_w = layout.strip_rect.width();
                let max = (layout.content_width - rail_w).max(0.0);
                let card_view = Rect::from_min_max(pos2(layout.strip_rect.left(), screen.top()),
                    pos2(layout.strip_rect.right(), screen.bottom()));
                let mut shown = vec![Rect::NOTHING; COUNT + 1];
                let mut ring_from = 0;
                let mut raw = egui::RawInput { screen_rect: Some(screen),
                    time: Some(sample as f64 / 120.0), predicted_dt: 1.0 / 120.0, ..Default::default() };
                raw.viewports.get_mut(&egui::ViewportId::ROOT).unwrap().native_pixels_per_point = Some(dpr);
                let mut output = ctx.run_ui(raw, |ui| {
                    let mut child = ui.new_child(egui::UiBuilder::new().max_rect(screen));
                    child.set_clip_rect(clip);
                    focus.begin(&child, dir, false);
                    assert_eq!(focus.current, Some(ids[selected]), "direction at frame {sample}");
                    let hits: Vec<_> = layout.cards.iter().enumerate().map(|(index, card)| {
                        focus.item(&child, ids[index], card.rect,
                            if scroller.pos != scroller.target { Rect::NOTHING } else { card_view }, Place::Page)
                    }).collect();
                    if focus.moved {
                        let card = layout.cards[selected];
                        let start = card.rect.left() - (screen.left() + layout.gutter) + pos_before;
                        scroller.reveal(start, start + card.rect.width(), rail_w,
                            card.rect.width() * 0.35 + layout.card_gap);
                    }
                    scroller.clamp(layout.content_width, rail_w);
                    scroller.step(&child);
                    assert!(scroller.pos.is_finite() && (0.0..=max).contains(&scroller.pos));
                    assert!(scroller.target.is_finite() && (0.0..=max).contains(&scroller.target));
                    // Already-painted position is pos-before (actual Home chronology).
                    // An in-flight target change reverses smoothly rather than snapping.
                    if sample > 0 {
                        let delta = scroller.pos - pos_before;
                        let wanted = scroller.target - pos_before;
                        assert!(delta * wanted >= -0.001 && delta.abs() <= wanted.abs() + 0.001);
                        if selected < previous && last_target > last_pos && scroller.target < last_target {
                            reversed_while_moving = true;
                        }
                    }
                    for index in (0..=COUNT).filter(|index| *index != selected).chain(std::iter::once(selected)) {
                        let rect = layout.cards[index].rect;
                        if index != selected && (rect.right() < clip.left() - 60.0*s || rect.left() > clip.right() + 60.0*s) {
                            continue;
                        }
                        let hit = &hits[index];
                        assert_eq!(hit.focused, index == selected);
                        shown[index] = if index == TAIL {
                            let art = primitives::sp_capsule_card_rect(rect, hit.glow, false);
                            paint_home_library_tail(child.painter(), art, hit.focused, s, "View more in your Library");
                            art
                        } else {
                            let uri = format!("https://fixture.invalid/m57v/{index}.jpg");
                            let meta = primitives::CapsuleCoverMeta { account: 7, app_id: 700 + index as u32,
                                kind: if index == 0 { primitives::CapsuleCoverKind::Header } else { primitives::CapsuleCoverKind::Portrait },
                                request_size: rect.size(), upstream_pending: gap15::CardArtProbe::Checked(ids[index]) };
                            primitives::sp_capsule_card_with_meta(&child, rect, &[uri.as_str()], meta, hit,
                                SpCapsuleStyle::default(), s, 0.0, primitives::CapsuleArtTreatment::Standard,
                                |p, bounds| paint_home_capsule_placeholder(p, bounds, "M57V NO ART", s))
                        };
                    }
                    assert!(shown[selected].is_positive());
                    focus.ring_around_clipped(shown[selected], SpMetrics::RADIUS_SM*s, clip);
                    focus.end(&[ids[0]], ids[0]);
                    // Save ring shape boundary for the actual focus painter.
                    ring_from = child.painter().add(egui::Shape::Noop).0;
                    focus.paint_ring(&child, &theme, s, SpMetrics::RADIUS_SM*s, clip);
                });
                // Validate geometry and actual texture/UV inside the real
                // FrameTextures transaction, including failure unwinding.
                textures.with_frame(&mut output, |frame, out| {
                    assert_eq!(focus.current, Some(ids[selected]));
                    let tail = layout.cards[TAIL].rect;
                    let vis = tail.intersect(card_view);
                    if vis.is_positive() && vis.width()+0.005 < tail.width() { seen_tail_partial = true; }
                    if card_view.expand(0.005).contains_rect(tail) { seen_tail_full = true; }
                    // The previous position is what the actual Home frame paints.
                    // If easing reaches target this frame, do not claim the
                    // unpainted post-step offset for the current tail.
                    assert!((tail.right() - card_view.right() - (max - pos_before)).abs() < 0.005);
                    if sample > 0 {
                        let before = layout_at(last_pos);
                        let moved = pos_before - last_pos;
                        assert!((layout.cards[LAST].rect.left()-before.cards[LAST].rect.left()+moved).abs() < 0.005);
                        assert!((tail.left()-before.cards[TAIL].rect.left()+moved).abs() < 0.005);
                    }
                    let mut covered = vec![false; COUNT];
                    let mut settled_ring_visible = false;
                    for (i, clipped) in out.shapes.iter().enumerate() {
                        let mut parts = vec![];
                        leaves(&clipped.shape, &mut parts);
                        for shape in parts {
                            if let egui::Shape::Rect(rect) = shape {
                                if let Some(brush) = rect.brush.as_ref()
                                    && let Some(index) = handles.iter().position(|h| h.id() == brush.fill_texture_id)
                                {
                                    let banner = index != 0 && index % 3 == 0;
                                    let expected = if banner {
                                        Rect::from_center_size(shown[index].center(),
                                            vec2(shown[index].width(), shown[index].width() * 16.0 / 40.0))
                                    } else { shown[index] };
                                    // Image::paint_at snaps to the physical pixel lattice.
                                    let px = (1.0 / dpr) + 0.005;
                                    assert!((rect.rect.min.x-expected.min.x).abs() <= px && (rect.rect.min.y-expected.min.y).abs() <= px
                                        && (rect.rect.max.x-expected.max.x).abs() <= px && (rect.rect.max.y-expected.max.y).abs() <= px,
                                        "art placement must track its own box (or intentional centered banner), frame {sample}: {:?} vs {:?}", rect.rect, expected);
                                    assert!(frame.image(brush.fill_texture_id).is_some());
                                    assert!(clip.expand(0.005).contains_rect(clipped.clip_rect));
                                    assert!(brush.uv.min.x >= 0.0 && brush.uv.min.y >= 0.0
                                        && brush.uv.max.x <= 1.0 && brush.uv.max.y <= 1.0);
                                    if banner {
                                        assert_eq!(brush.uv, Rect::from_min_max(Pos2::ZERO, pos2(1.0, 1.0)));
                                    } else if index != 0 {
                                        let expected_uv = shown[index].width() / shown[index].height() / (16.0/20.0);
                                        assert!((brush.uv.width()-expected_uv).abs() < 0.001
                                            && (brush.uv.center().x - 0.5).abs() < 0.001);
                                    }
                                    covered[index] = true;
                                }
                                if i > ring_from && rect.stroke.width > 0.0 {
                                    assert!(clip.expand(0.005).contains_rect(clipped.clip_rect));
                                    let expected = shown[selected].expand(SpMetrics::FOCUS_RING_OFFSET*s);
                                    if (rect.rect.center() - expected.center()).length() < 0.5
                                        && (rect.rect.size()-expected.size()).length() < 0.5 {
                                        settled_ring_visible = true;
                                    }
                                }
                            }
                        }
                    }
                    if selected != TAIL && shown[selected].intersect(clip).is_positive() {
                        assert!(covered[selected], "visible focused game must paint its own cover");
                    }
                    if (sample == 89 || sample == 154) && selected == TAIL {
                        eprintln!("m57v s={s} calibrated={calibrated} frame={sample} before={pos_before:.4} after={:.4} target={:.4} residual={:.4} ring={settled_ring_visible}",
                            scroller.pos, scroller.target, max-pos_before);
                        if sample == 154 || (pos_before == scroller.target && scroller.pos == scroller.target) {
                            assert_eq!(pos_before, scroller.target, "final frame is actually painted at its settled offset");
                            assert_eq!(scroller.pos, scroller.target);
                            assert!(card_view.expand(0.005).contains_rect(layout.cards[LAST].rect), "last recent game also fully revealed");
                            assert!(covered[LAST], "last actual game cover survives tail focus");
                            assert!(card_view.expand(0.005).contains_rect(tail), "settled tail fully revealed");
                            assert!(settled_ring_visible, "settled ring fits final shown card");
                            ring_settled += 1;
                        }
                    }
                });
                last_pos = pos_before;
                last_target = scroller.target;
            }
            assert!(reversed_while_moving);
            assert!(seen_tail_partial && seen_tail_full);
            assert!(ring_settled > 0, "the fixed sequence must paint its settled final tail");
            assert_eq!(selected, TAIL);
        }
    }
}
// At 1920x1080 the active wide capsule expands from about 695 x 325
// to 711 x 333 in the Odin reference, versus 4% in the shared painter.
const ODIN_FEATURED_ZOOM_BLEND: f32 = 0.625;

// ---------- Lower 3-Tab Strip Model ----------

/// Official SteamOS Home Screen lower 3-tab strip (`sp.js @ 10825460`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub(crate) enum HomeTab {
    #[default]
    WhatsNew,
    Friends,
    Recommended,
}

impl HomeTab {
    pub(crate) const ALL: [Self; 3] = [Self::WhatsNew, Self::Friends, Self::Recommended];

    pub(crate) const fn index(self) -> usize {
        match self {
            Self::WhatsNew => 0,
            Self::Friends => 1,
            Self::Recommended => 2,
        }
    }

    pub(crate) const fn from_index(idx: usize) -> Self {
        match idx % 3 {
            0 => Self::WhatsNew,
            1 => Self::Friends,
            _ => Self::Recommended,
        }
    }

    /// Cyclically step tab via `LB` (`-1`) or `RB` (`+1`).
    pub(crate) const fn step(self, delta: isize) -> Self {
        let len = Self::ALL.len() as isize;
        let next = (self.index() as isize + delta).rem_euclid(len) as usize;
        Self::from_index(next)
    }

    /// The installed Steam UI dictionary is authoritative. These verified
    /// Valve strings are also the fallback when its Home tokens are absent.
    pub(crate) fn label(self) -> String {
        use i18n::Lang::*;
        let lang = i18n::language();
        match self {
            Self::WhatsNew => i18n::steam_loc_or("#HomeTab_WhatsNew", match lang {
                English => "What's New", SimplifiedChinese => "新情报速递", Russian => "Что нового",
                French => "Nouveautés", Spanish => "Novedades",
            }),
            Self::Friends => i18n::steam_loc_or("#HomeTab_Friends", match lang {
                English => "Friends", SimplifiedChinese => "好友", Russian => "Друзья",
                French => "Contacts", Spanish => "Amigos",
            }),
            Self::Recommended => i18n::steam_loc_or("#HomeTab_Recommended", match lang {
                English => "Recommended", SimplifiedChinese => "推荐", Russian => "Рекомендации",
                French => "Recommandations", Spanish => "Recomendados",
            }),
        }
    }


    pub(crate) fn id(self) -> Id {
        match self {
            Self::WhatsNew => Id::unique("bp-steam-home-tab-whats-new"),
            Self::Friends => Id::unique("bp-steam-home-tab-friends"),
            Self::Recommended => Id::unique("bp-steam-home-tab-recommended"),
        }
    }
}

// Replay is a private, explicit visit. It never reads/writes an onboarding setting.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ReplayCmd { Next, Previous, Cancel, Shortcuts }
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ReplayEffect { Stay, Finish, Shortcuts }

pub(crate) struct HomeReplay {
    page: u64, opened: u64, owner: (Option<SteamId>, u64, u64), viewport: egui::ViewportId,
    step: usize, source: Option<(u64, Rect, Rect, Rect)>, strip: Option<(u64,Rect,Rect)>,
    last_frame: Option<u64>, armed: Option<u64>, shown: Option<(Rect, Option<Rect>, Rect)>,
    captured: Option<u64>, pad: Option<ReplayCmd>, busy: bool,
}

pub(crate) fn replay_input_neutral(ctx: &egui::Context) -> bool {
    ctx.input(|i| !i.pointer.any_down() && !i.pointer.any_pressed() && !i.pointer.any_released()
        && !i.key_down(egui::Key::Enter) && !i.key_down(egui::Key::Space)
        && !i.key_down(egui::Key::Escape))
}

impl HomeReplay {
    pub(crate) fn new(page: u64, frame: u64, owner: (Option<SteamId>, u64, u64), viewport: egui::ViewportId) -> Self {
        Self { page, opened: frame, owner, viewport, step: 0, source: None, strip: None, last_frame: None,
            armed: None, shown: None, captured: None, pad: None, busy: false }
    }
    pub(crate) fn after_navigation(frame: u64, owner: (Option<SteamId>,u64,u64), viewport: egui::ViewportId,
        switch: impl FnOnce(super::super::Tab) -> Option<u64>) -> Option<Self> {
        let accepted_page = switch(super::super::Tab::Home)?;
        Some(Self::new(accepted_page,frame,owner,viewport))
    }
    pub(crate) fn matches(&self, page: u64, owner: (Option<SteamId>, u64, u64), viewport: egui::ViewportId) -> bool {
        self.page == page && self.owner == owner && self.viewport == viewport
    }
    pub(crate) fn tab(&self) -> HomeTab { HomeTab::ALL[self.step] }
    pub(crate) fn clear_landmark(&mut self) { self.source = None; self.strip = None; }
    pub(crate) fn observe_landmark(&mut self, pass: u64, rect: Rect, clip: Rect, strip: Rect) {
        self.source = (rect.is_positive() && rect.is_finite()).then_some((pass, rect, clip, strip));
    }
    pub(crate) fn landmark(&self, pass: u64) -> Option<(Rect,Rect)> {
        self.source.filter(|s| s.0 == pass).map(|(_, r, c, _)| (r,c))
            .or_else(|| self.strip.filter(|s| s.0 == pass).map(|(_,r,c)|(r,c)))
    }
    pub(crate) fn capture(&mut self, frame: u64, presses: &[(super::super::Press, bool)]) {
        use super::super::Press;
        if self.captured == Some(frame) { return; }
        self.captured = Some(frame);
        self.busy = !presses.is_empty();
        self.pad = match presses {
            [(Press::A | Press::Rb, _)] => Some(ReplayCmd::Next),
            [(Press::Lb, _)] => Some(ReplayCmd::Previous),
            [(Press::B, _)] => Some(ReplayCmd::Cancel),
            [(Press::X, _)] => Some(ReplayCmd::Shortcuts),
            _ => None,
        };
    }
    fn respond(&mut self, c: ReplayCmd) -> ReplayEffect {
        self.armed = None; self.shown = None; self.pad = None;
        match c {
            ReplayCmd::Cancel => ReplayEffect::Finish,
            ReplayCmd::Shortcuts => ReplayEffect::Shortcuts,
            ReplayCmd::Previous => { self.step = self.step.saturating_sub(1); ReplayEffect::Stay }
            ReplayCmd::Next if self.step + 1 == HomeTab::ALL.len() => ReplayEffect::Finish,
            ReplayCmd::Next => { self.step += 1; ReplayEffect::Stay }
        }
    }
    pub(crate) fn paint(&mut self, ctx: &egui::Context, view: Rect) -> ReplayEffect {
        let frame = ctx.cumulative_frame_nr();
        if ctx.viewport_id() != self.viewport || !ctx.input(|i| i.focused) { return ReplayEffect::Finish; }
        let once = self.last_frame != Some(frame) && ctx.current_pass_index() == 0 && !ctx.will_discard();
        let target = self.source.filter(|&(p,r,c,s)| p == ctx.cumulative_pass_nr()
            && c.intersect(s).contains_rect(r) && view.contains_rect(r)).map(|s|s.1);
        let above = target.is_none_or(|r| r.center().y > view.center().y);
        let pivot = if above { Align2::CENTER_TOP } else { Align2::CENTER_BOTTOM };
        let here = pos2(view.center().x, if above {view.top()+6.0} else {view.bottom()-6.0});
        let lease = Id::unique(("bp-explicit-home-replay", self.opened, self.page, self.step, self.viewport));
        if let Some(rect) = target {
            ctx.layer_painter(egui::LayerId::new(egui::Order::Foreground, lease.with("mark")))
                .with_clip_rect(view).rect_stroke(rect, 3.0, Stroke::new(3.0, Color32::LIGHT_BLUE), StrokeKind::Inside);
        }
        let mut choice = None;
        let mut covered_card = true;
        let panel = egui::Area::new(lease).order(egui::Order::Foreground).movable(false)
            .pivot(pivot).fixed_pos(here).show(ctx, |ui| {
            egui::Frame::popup(ui.style()).show(ui, |ui| {
                ui.set_width((view.width()-36.0).clamp(1.0, 405.0));
                covered_card = !ui.is_visible() || ui.is_sizing_pass() || !ui.is_enabled();
                if target.is_none() {
                    ui.label(t!("Waiting for this Home tab to be visible."));
                } else {
                    ui.heading(format!("{} / {}   {}", self.step+1, HomeTab::ALL.len(), self.tab().label()));
                ui.label(match self.tab() {
                    HomeTab::WhatsNew => t!("Read news and updates for your games here."),
                    HomeTab::Friends => t!("See your friends and their activity here."),
                    HomeTab::Recommended => t!("Find recommendations here."),
                });
                }
                ui.small(t!("Confirm: Continue / LB: Previous / Back: Cancel / X: Shortcuts"));
                ui.horizontal_wrapped(|ui| {
                    for (cmd,label,enabled) in [
                        (ReplayCmd::Previous,t!("Previous"),self.step>0 && target.is_some()),
                        (ReplayCmd::Next,if self.step+1 == HomeTab::ALL.len(){t!("Finish")}else{t!("Continue")},target.is_some()),
                        (ReplayCmd::Cancel,t!("Cancel"),true), (ReplayCmd::Shortcuts,t!("STEAM Shortcuts"),true)
                    ] {
                        let response = ui.add_enabled(enabled, egui::Button::new(label));
                        let key = lease.with(("pointer",cmd as u8));
                        if primitives::visible_selection_pointer(ui, key, response.rect, ui.clip_rect(),
                            enabled && !covered_card && view.contains_rect(response.rect),
                            response.clicked_by(egui::PointerButton::Primary), response.is_pointer_button_down_on()).0 {
                            choice = Some(cmd);
                        }
                    }
                });
            });
        }).response.rect;
        let stamp = (view,target,panel);
        let consecutive = self.last_frame.is_some_and(|last| last.checked_add(1) == Some(frame));
        let qualify = once && !ctx.will_discard() && !covered_card && view.contains_rect(panel)
            && target.is_none_or(|r| !r.intersects(panel)) && frame > self.opened;
        let same = self.shown == Some(stamp);
        if !same || !consecutive || !qualify {
            // A discarded pass or missing frame can never qualify another pass.
            self.armed = None;
        }
        let ready = qualify && consecutive && same && self.armed.is_some_and(|f| f < frame);
        let repeat = ctx.input(|i| i.events.iter().any(|e| matches!(e, egui::Event::Key{pressed:true,repeat:true,..})));
        let pointer_busy = ctx.input(|i| i.pointer.any_pressed() || i.pointer.any_down() || i.pointer.any_released());
        let action = if ready && !repeat && self.captured == Some(frame) {
            if self.busy && !pointer_busy { self.pad }
            else if !self.busy { choice } else { None }
        } else { None };
        self.last_frame = Some(frame); self.shown = Some(stamp);
        if let Some(cmd) = action.filter(|c| matches!(c,ReplayCmd::Cancel|ReplayCmd::Shortcuts) || target.is_some()) {
            ctx.request_repaint(); return self.respond(cmd);
        }
        if qualify && self.armed.is_none() && !self.busy && replay_input_neutral(ctx) {
            self.armed = Some(frame); ctx.request_repaint();
        }
        ReplayEffect::Stay
    }
}

fn capture_replay_target(tour: &mut HomeReplay, focus: &Focus, pass: u64, strip: Rect, clip: Rect) {
    // The measured strip can request reveal even if a painter culled its
    // cells, but only the actual focused cell qualifies a visible step.
    tour.strip = Some((pass, strip, clip));
    if focus.current == Some(tour.tab().id()) && let Some((r,Place::Page)) = focus.focused() {
        tour.observe_landmark(pass,r,clip,strip);
    }
}


#[cfg(test)]
pub(crate) mod replay_tests {
    use super::*;
    use super::super::super::Press;
    fn paint_example(ctx:&egui::Context,view:Rect,visit: &mut HomeReplay,input:Option<Press>,visible:bool) -> ReplayEffect {            let mut effect = ReplayEffect::Stay;
            let mut out = ctx.run_ui(egui::RawInput { focused:true, screen_rect:Some(view), ..Default::default() }, |ui| {
                let r=Rect::from_min_size(pos2(40.,450.),vec2(252.,48.));
                let labels=HomeTab::ALL.map(HomeTab::label);
                let tabs:[SpTabItem<'_>;3]=std::array::from_fn(|i|SpTabItem{id:HomeTab::ALL[i].id(),label:&labels[i],count:None,unread_dot:false});
                let mut focus=Focus::default(); focus.current=Some(visit.tab().id()); focus.pause_frame();
                let clip=if visible {view} else {Rect::from_min_size(view.min,vec2(24.,24.))};
                assert_eq!(overflow_home_tabs(ui,&mut focus,r,clip,&tabs,0,1.,0.,Some(&[175.,175.,175.])),Some(None));
                visit.clear_landmark();capture_replay_target(visit,&focus,ctx.cumulative_pass_nr(),r,clip);
                let p:Vec<_>=input.into_iter().map(|p|(p,false)).collect();
                visit.capture(ctx.cumulative_frame_nr(), &p);
                effect=visit.paint(&ctx, view);
            });
            crate::test_textures::finish_frame(&ctx,&mut out);
            effect
    }
    pub(crate) fn require_first_visible(ctx:&egui::Context, mut visit:HomeReplay) {
        let view=Rect::from_min_size(egui::Pos2::ZERO,vec2(960.,720.));
        for _ in 0..5 {assert_eq!(paint_example(ctx,view,&mut visit,None,true),ReplayEffect::Stay);}
        assert_eq!(visit.tab(),HomeTab::WhatsNew);
        assert!(matches!(visit.shown,Some((_,Some(r),p)) if r.is_positive() && !r.intersects(p)));
        assert!(visit.armed.is_some(), "the genuine visible first card must accept a subsequent edge");
    }
    // Synthetic platform input, real egui Area, marker, frame lifetime and source IDs.
    #[test]
    fn m44j_three_real_home_tab_ids_replay_previous_finish_cancel_and_stale_edges() {
        let ctx = egui::Context::default();
        let view = Rect::from_min_size(egui::Pos2::ZERO, vec2(960.,720.));
        let owner = (None, 7, 19);
        let fresh = |frame| HomeReplay::new(3, frame, owner, egui::ViewportId::ROOT);
        assert!(HomeReplay::after_navigation(0,owner,ctx.viewport_id(),|tab| {
            assert!(matches!(tab,super::super::super::Tab::Home)); None
        }).is_none());
        let mut visit = fresh(0);
        let draw = |visit: &mut HomeReplay,input:Option<Press>,visible:bool| paint_example(&ctx,view,visit,input,visible);
        let settle=|v:&mut HomeReplay|{for _ in 0..5 {assert_eq!(draw(v,None,true),ReplayEffect::Stay);}};
        assert_ne!(HomeTab::ALL[0].id(), HomeTab::ALL[1].id());
        assert_eq!(draw(&mut visit, Some(Press::A),true),ReplayEffect::Stay);
        assert_eq!(visit.tab(),HomeTab::WhatsNew);settle(&mut visit);
        assert_eq!(draw(&mut visit,Some(Press::A),false),ReplayEffect::Stay); // clipped/replaced control
        assert_eq!(visit.tab(),HomeTab::WhatsNew);settle(&mut visit);
        assert_eq!(draw(&mut visit,Some(Press::A),true),ReplayEffect::Stay);
        assert_eq!(visit.tab(),HomeTab::Friends);
        assert_eq!(draw(&mut visit,Some(Press::A),true),ReplayEffect::Stay); // held into new step
        assert_eq!(visit.tab(),HomeTab::Friends);settle(&mut visit);
        assert_eq!(draw(&mut visit,Some(Press::Lb),true),ReplayEffect::Stay);
        assert_eq!(visit.tab(),HomeTab::WhatsNew);
        settle(&mut visit);draw(&mut visit,Some(Press::Rb),true);
        settle(&mut visit);draw(&mut visit,Some(Press::A),true);
        assert_eq!(visit.tab(),HomeTab::Recommended);settle(&mut visit);
        assert_eq!(draw(&mut visit,Some(Press::A),true),ReplayEffect::Finish);
        let mut replay=fresh(ctx.cumulative_frame_nr()); assert_eq!(replay.tab(),HomeTab::WhatsNew);
        assert!(!replay.matches(4,owner,ctx.viewport_id()));
        assert!(!replay.matches(3,(None,8,19),ctx.viewport_id()));
        settle(&mut replay);assert_eq!(draw(&mut replay,Some(Press::B),true),ReplayEffect::Finish);
        let mut aux=fresh(ctx.cumulative_frame_nr());settle(&mut aux);
        assert_eq!(draw(&mut aux,Some(Press::X),true),ReplayEffect::Shortcuts);
    }
}

// ---------- Read-Only Presentation View-Models ----------

/// View-model for a single game capsule in the Home "Recent Games" carousel.
#[derive(Clone, Debug)]
pub(crate) struct HomeCarouselCard {
    pub app_id: AppId,
    pub focus_id: Id,
    pub title: String,
    /// Rendered strictly underneath ONLY when focused (`.CarouselGameLabelWrapper`); NEVER overlaid on art!
    pub status_label: String,
    /// Read-only detail-action projection; None is unverified, never playable.
    pub action: Option<crate::builtin::library::MainAction>,
    /// Positive Steam rolling-window minutes, present only for the active account.
    pub recent_minutes: Option<u64>,
    pub installed: bool,
    pub running: bool,
    pub soundtrack: bool,
    pub options_available: bool,
    pub friends_playing: usize,
}

/// View-model for a "What's New" event card (opens inline `Page::News`).
#[derive(Clone, Debug)]
pub(crate) struct HomeNewsCard {
    pub app_id: AppId,
    pub post_index: usize,
    pub gid: String,
    pub title: String,
    pub summary: String,
    pub source_label: String,
    pub date_label: String,
    pub image_urls: Vec<String>,
}

impl HomeNewsCard {
    // Older in-card layouts still show both known labels inline, but the
    // calibrated shelf never parses translated text or guesses which slot it belongs to.
    fn inline_meta(&self) -> std::borrow::Cow<'_, str> {
        match (self.source_label.trim(), self.date_label.trim()) {
            ("", other) | (other, "") => std::borrow::Cow::Borrowed(other),
            (source, date) => std::borrow::Cow::Owned(format!("{source} · {date}")),
        }
    }
}

/// View-model for a friend activity card in the Home "Friends" tab.
#[derive(Clone, Debug)]
pub(crate) struct HomeFriendCard {
    pub steam_id: SteamId,
    pub name: String,
    pub status_text: String,
    pub game_app_id: Option<AppId>,
    pub owns_game: bool,
    pub avatar_hash: Option<String>,
    pub in_game: bool,
}

#[derive(Clone, Debug)]
pub(crate) struct HomeFriendFavorite {
    pub card: HomeFriendCard,
    pub online: bool,
}

impl HomeFriendFavorite {
    fn id(&self) -> Id {
        Id::unique(("bp-steam-home-favorite-friend", self.card.steam_id))
    }
}

#[derive(Clone, Copy, Debug, Hash, PartialEq, Eq)]
pub(crate) enum HomeActivityTarget {
    Game(AppId),
    Workshop(AppId, u64),
    File(u64),
    Image,
    /// Read-only currently scoped ordinary shared post, never an external URL.
    Post,
    /// Read-only comments belonging to one exact native status.
    StatusThread,
}

impl HomeActivityTarget {
    pub(crate) fn openable(self) -> bool {
        matches!(self, Self::Game(_) | Self::Post) || (cfg!(all(target_os = "linux", target_arch = "aarch64"))
            && matches!(self, Self::StatusThread | Self::Workshop(_, _)))
    }
}

#[derive(Clone, Debug, Hash)]
pub(crate) struct HomeActivityObject {
    pub focus_id: Id,
    pub label: String,
    pub target: HomeActivityTarget,
}

#[derive(Clone, Debug, Hash)]
pub(crate) struct HomeFriendActivityRow {
    pub focus_id: Id,
    pub author: SteamId,
    pub date: String,
    pub name: String,
    pub action: String,
    pub title: String,
    pub body: String,
    pub comments: Option<u32>,
    pub likes: Option<String>,
    pub objects: Vec<HomeActivityObject>,
}

#[derive(Clone, Debug, Hash)]
pub(crate) enum HomeFriendActivity {
    Inactive,
    Offline,
    Loading,
    Unavailable,
    Ready(Vec<HomeFriendActivityRow>),
}

fn home_friend_row_id(friend: &HomeFriendCard) -> Id {
    if let Some(app) = friend.game_app_id.filter(|&app| app != 0) {
        Id::unique(("bp-steam-home-friend-game", app))
    } else {
        Id::unique(("bp-steam-home-friend", friend.steam_id))
    }
}

fn home_friend_game_action(friend: &HomeFriendCard) -> HomeAction {
    match friend.game_app_id.filter(|&app| app != 0) {
        Some(app) if friend.owns_game => HomeAction::OpenGame(app),
        // The ordinary StoreApp route performs its existing Family View
        // and scoped store checks. Unknown/non-Steam play still opens the friend.
        Some(app) => HomeAction::OpenStoreApp(app),
        None => HomeAction::OpenFriend(friend.steam_id),
    }
}

const HOME_PLAYING_AVATARS: usize = 4;

struct HomePlayingGroup<'a> {
    first: &'a HomeFriendCard,
    count: usize,
    avatars: [Option<&'a HomeFriendCard>; HOME_PLAYING_AVATARS],
}

impl<'a> HomePlayingGroup<'a> {
    fn new(first: &'a HomeFriendCard) -> Self {
        Self { first, count: 1, avatars: [Some(first), None, None, None] }
    }

    fn push(&mut self, friend: &'a HomeFriendCard) {
        if let Some(slot) = self.avatars.get_mut(self.count) { *slot = Some(friend); }
        self.count += 1;
    }
}

fn home_playing_member_id(app: AppId, friend: SteamId) -> Id {
    Id::unique(("bp-steam-home-playing-friend", app, friend))
}

fn home_playing_member_focus(friends: &[HomeFriendCard], id: Id) -> bool {
    let Some((app, member)) = friends.iter().find_map(|friend| {
        let app = friend.game_app_id.filter(|&app| app != 0)?;
        (id == home_playing_member_id(app, friend.steam_id)).then_some((app, friend.steam_id))
    }) else { return false; };
    friends.iter().filter(|friend| friend.game_app_id == Some(app))
        .take(HOME_PLAYING_AVATARS).any(|friend| friend.steam_id == member)
}

fn home_playing_caption(count: usize) -> String {
    let amount = count.to_string();
    let (token, fallback) = if count == 1 {
        ("#AppPortraitHover_FriendsPlaying", "%1$s Friend Playing")
    } else {
        ("#AppPortraitHover_FriendsPlaying_Plural", "%1$s Friends Playing")
    };
    i18n::steam_loc_args(token, fallback, &[&amount])
}

/// Aggregation only when Steam supplied a nonzero AppID, never by game title.
/// Keep the full count and at most the first four current members per game.
fn home_playing_groups(friends: &[HomeFriendCard]) -> Vec<HomePlayingGroup<'_>> {
    let mut by_app = std::collections::HashMap::<AppId, usize>::new();
    let mut groups = Vec::<HomePlayingGroup<'_>>::new();
    for friend in friends {
        let app = friend.game_app_id.filter(|&app| app != 0);
        if !friend.in_game && app.is_none() {
            continue;
        }
        if let Some(app) = app {
            if let Some(&i) = by_app.get(&app) {
                groups[i].push(friend);
                continue;
            }
            by_app.insert(app, groups.len());
        }
        groups.push(HomePlayingGroup::new(friend));
    }
    groups
}

/// View-model for a Play Next (`owned_play_next = true`) or Store recommendation (`owned_play_next = false`) card.
#[derive(Clone, Debug, Hash)]
pub(crate) struct HomeRecommendedCard {
    pub app_id: AppId,
    pub title: String,
    pub subtitle: String,
    /// Size of a real last update, not a fragment parsed from the localized date.
    pub update_size: Option<String>,
    pub owned_play_next: bool,
}

/// Independently obtained real Store specials; failure is not an empty catalog.
#[derive(Clone, Debug, Hash)]
pub(crate) enum HomeSpecials {
    Inactive,
    Loading,
    Offline,
    Unavailable,
    Ready(Vec<HomeRecommendedCard>),
}

impl HomeSpecials {
    pub(crate) fn cards(&self) -> &[HomeRecommendedCard] {
        match self { Self::Ready(cards) => cards, _ => &[] }
    }
}

/// Store selection applied to one live Home recommendation projection.
#[derive(Clone, Debug, Hash, PartialEq, Eq)]
pub(crate) struct HomeStoreScope {
    pub owner: SteamId,
    pub login: u64,
    pub language: &'static str,
    pub platform_mask: u8,
    pub connection_attempt: Option<u64>,
    pub market: Option<String>,
    pub platform_revision: u64,
}

impl HomeStoreScope {
    /// Observe the same authenticated transport/market as the Store provider.
    /// Unknown country remains unknown, especially for the zero-mask bypass.
    pub(crate) fn capture(state: &client::State, platform_mask: u8, platform_revision: u64) -> Option<Self> {
        if !state.online() || state.phase != client::state::Phase::LoggedIn
            || state.account == "demo" || state.steam_id == 0 || state.launch_epoch == 0 {
            return None;
        }
        Some(Self {
            owner: state.steam_id,
            login: state.launch_epoch,
            language: i18n::language().steam_name(),
            platform_mask,
            connection_attempt: state.connection_attempt,
            market: model::store_country(state.wallet.map(|w| w.1), state.country.trim()),
            platform_revision,
        })
    }

    pub(crate) fn same_viewer(&self, other: &Self) -> bool {
        self.owner == other.owner && self.login == other.login && self.language == other.language
            && self.connection_attempt == other.connection_attempt && self.market == other.market
    }
}

/// Complete read-only Home Screen presentation model built by screens::build_home_model.
#[derive(Clone, Debug)]
pub(crate) struct HomeModel {
    pub installed_ready: bool,
    pub carousel: Vec<HomeCarouselCard>,
    pub active_tab: HomeTab,
    pub show_whats_new: bool,
    pub news_loading: bool,
    pub news: Vec<HomeNewsCard>,
    pub updates: Vec<HomeRecommendedCard>,
    pub popular: Vec<HomeRecommendedCard>,
    pub specials: HomeSpecials,
    pub online_friends_count: usize,
    pub friends: Vec<HomeFriendCard>,
    pub friend_owner: Option<SteamId>,
    pub friend_favorites: Vec<HomeFriendFavorite>,
    pub friend_activity: HomeFriendActivity,
    pub recommended: Vec<HomeRecommendedCard>,
    pub store_scope: Option<HomeStoreScope>,
    pub store_unconfirmed: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct HomeRecsRetry {
    pub scope: (SteamId, u64, &'static str),
    pub after_attempt: u64,
    pub readback_attempt: Option<u64>,
    pub tab: HomeTab,
}

impl HomeRecsRetry {
    pub(crate) fn focus_id(self) -> Id {
        Id::unique(("bp-home-recs-retry", self.scope, self.after_attempt, self.readback_attempt, self.tab.id()))
    }
}

#[derive(Clone, Copy, Default)]
pub(crate) struct HomeRecsNotice {
    pub status: HomeRecsStatus,
    pub retry: Option<HomeRecsRetry>,
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub(crate) enum HomeRecsStatus {
    #[default]
    None,
    Checking,
    Loading,
    Offline,
    Unavailable,
    Partial,
    ConfirmedEmpty,
}

impl HomeRecsStatus {
    fn label(self) -> Option<&'static str> {
        match self {
            Self::None | Self::ConfirmedEmpty => None,
            Self::Checking => Some(t!("Checking recommendations")),
            Self::Loading => Some(t!("Loading")),
            Self::Offline => Some(t!("Offline")),
            Self::Unavailable => Some(t!("Recommendations unavailable")),
            Self::Partial => Some(t!("Some recommendations unavailable")),
        }
    }
}

// Keep the current login and library owner/country/language observation
// bound to the new model GID. A stale/reordered ordinal is not article authority.
#[derive(Clone)]
struct HomeNewsLive {
    scope_valid: bool,
    online: bool,
    pending: bool,
    failed: bool,
    exhausted: bool,
    owner: SteamId,
    login_epoch: u64,
    country: String,
    language: &'static str,
    articles: Vec<(AppId, usize, String)>,
    missing_return_origin: Option<(AppId, String)>,
}

fn home_news_live_id() -> Id { Id::unique("bp-home-live-news-observation") }
fn home_news_retry_id(live: &HomeNewsLive) -> Id {
    Id::unique(("bp-home-news-retry", live.owner, live.login_epoch, &live.country, live.language))
}
fn home_news_retry_available(live: &HomeNewsLive) -> bool {
    live.scope_valid && live.online && live.failed && live.exhausted
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum HomeNewsPhase {
    Loading,
    Empty,
    Ready,
    NoNewFromSources,
    Offline,
    OfflineCache,
    Failed,
    Unavailable,
}

impl HomeNewsPhase {
    fn observe(live: Option<&HomeNewsLive>, has_articles: bool, loading: bool) -> Self {
        if let Some(live) = live {
            if !live.online {
                return if has_articles && live.scope_valid { Self::OfflineCache } else { Self::Offline };
            }
            if live.failed && live.scope_valid {
                return Self::Failed;
            }
            if !live.scope_valid {
                return if live.pending { Self::Loading } else { Self::Unavailable };
            }
            if !has_articles && live.pending {
                return Self::Loading;
            }
        }
        if has_articles { Self::Ready }
        else if loading { Self::Loading }
        else { Self::Empty }
    }

    fn label(self) -> Option<&'static str> {
        match self {
            Self::Loading => Some(t!("Loading…")),
            Self::Empty => Some(t!("No news yet")),
            Self::Ready => None,
            Self::Offline => Some(t!("Offline")),
            Self::OfflineCache => Some(t!("Offline. Showing cached news only.")),
            Self::NoNewFromSources => {
                let label = t!("No more news from the current sources");
                Some(if i18n::language() == i18n::Lang::SimplifiedChinese
                    && label == "No more news from the current sources" { "当前来源没有更多新闻" } else { label })
            },
            Self::Failed => Some(t!("Couldn't load news")),
            Self::Unavailable => Some(t!("Unavailable")),
        }
    }
}

// These receipts do not drive the scheduler or confer Retry/article rights.
#[derive(Clone)]
struct NewsTailSource {
    app: AppId,
    slot: u64,
    publication: Result<u64, Option<u64>>,
    gids: Option<std::sync::Arc<[String]>>,
}
#[derive(Clone)]
struct NewsTailRead {
    frame: u64,
    scope: Id,
    sources: Vec<NewsTailSource>,
}
#[derive(Clone)]
struct NewsTailWitness {
    frame: u64,
    scope: Id,
    visit: u64,
    cards: Vec<String>,
    sources: Vec<NewsTailSource>,
    exhausted: bool,
}

fn tail_read_key(ctx: &egui::Context) -> Id { Id::unique(("bp-news-tail-read", ctx.viewport_id())) }

fn publish_news_tail(ctx: &egui::Context, scope: Id,
    sources: Vec<(AppId, u64, Result<u64, Option<u64>>, Option<std::sync::Arc<[String]>>)>,
) {
    let frame = ctx.cumulative_frame_nr();
    let key = tail_read_key(ctx);
    let sources = sources.into_iter().map(|(app, slot, publication, gids)|
        NewsTailSource { app, slot, publication, gids }).collect();
    ctx.data_mut(|d| d.insert_temp(key, NewsTailRead { frame, scope, sources }));
}

fn home_news_tail_phase(
    bp: &BigPicture, ui: &Ui, model: &HomeModel, live: Option<&HomeNewsLive>,
    phase: HomeNewsPhase, tail: Rect, input: &HomeRailInput, content_w: f32, scale: f32,
) -> HomeNewsPhase {
    let ctx = ui.ctx();
    let key = Id::unique(("bp-news-tail-visit", ctx.viewport_id()));
    let source_key = tail_read_key(ctx);
    let frame = ctx.cumulative_frame_nr();
    let tolerance = 0.5 / ctx.pixels_per_point().max(0.5);
    let exposed = tail.intersect(input.clip);
    let presented = model.active_tab == HomeTab::WhatsNew && home_art_interaction_allowed(bp, ui)
        && ui.is_visible() && !news_menu::blocking(ctx) && !input.moving
        && ctx.current_pass_index() == 0 && !ctx.will_discard()
        && tail.is_finite() && input.clip.is_finite() && tail.is_positive()
        && input.clip.right() + tolerance >= tail.right()
        && exposed.width() >= tail.width().min(32.0 * scale)
        && exposed.height() >= tail.height().min(32.0 * scale)
        && (input.scroll - (content_w - input.row.width()).max(0.0)).abs() <= tolerance;
    let Some(live) = live.filter(|v| presented && phase == HomeNewsPhase::Ready
        && v.scope_valid && v.online && !v.failed) else {
        ctx.data_mut(|d| d.remove::<NewsTailWitness>(key));
        return phase;
    };
    let read = ctx.data(|d| d.get_temp::<NewsTailRead>(source_key));
    let Some(read) = read.filter(|r| r.frame == frame && !r.sources.is_empty()) else {
        ctx.data_mut(|d| d.remove::<NewsTailWitness>(key));
        return phase;
    };
    let cards: Option<Vec<_>> = model.news.iter().map(|card| verified_news_gid(live, card).map(str::to_owned)).collect();
    let Some(cards) = cards.filter(|c| !c.is_empty()) else {
        ctx.data_mut(|d| d.remove::<NewsTailWitness>(key));
        return phase;
    };
    let pending = read.sources.iter().any(|s| s.publication.is_err());
    if pending != live.pending {
        ctx.data_mut(|d| d.remove::<NewsTailWitness>(key));
        return phase;
    }
    let exhausted = ctx.data_mut(|d| {
        let old = take_home_temp::<NewsTailWitness>(d, key);
        let exhausted = !pending && old.as_ref().is_some_and(|o|
            o.scope == read.scope && o.visit == bp.page_focus_epoch
            && matches!(frame.checked_sub(o.frame), Some(0 | 1))
            // A newer duplicate may rank an existing GID differently. That
            // changes neither the set of published cards nor article rights.
            && o.cards.len() == cards.len() && cards.iter().all(|gid| o.cards.contains(gid))
            && (o.exhausted || o.sources.iter().any(|s| s.publication.is_err()))
            && o.sources.len() == read.sources.len()
            && o.sources.iter().zip(&read.sources).all(|(a,b)| {
                if (a.app, a.slot) != (b.app, b.slot) { return false; }
                match (a.publication, b.publication) {
                    (Ok(was), Ok(now)) => was == now && a.gids.as_ref().zip(b.gids.as_ref())
                        .is_some_and(|(x,y)| std::sync::Arc::ptr_eq(x,y)),
                    (Err(request), Ok(now)) => request.is_none_or(|id| id == now)
                        && b.gids.as_ref().is_some_and(|gids| gids.iter().all(|gid| cards.contains(gid))),
                    _ => false,
                }
            }));
        d.insert_temp(key, NewsTailWitness { frame, scope: read.scope, visit: bp.page_focus_epoch,
            cards, sources: read.sources, exhausted });
        exhausted
    });
    if pending { HomeNewsPhase::Loading }
    else if exhausted { HomeNewsPhase::NoNewFromSources }
    else { phase }
}

fn home_news_retry_request_id() -> Id { Id::unique("bp-home-news-retry-request") }
fn home_news_live(ctx: &egui::Context) -> Option<HomeNewsLive> {
    ctx.data(|d| d.get_temp(home_news_live_id()))
}

fn verified_news_gid<'a>(live: &'a HomeNewsLive, card: &HomeNewsCard) -> Option<&'a str> {
    if !live.scope_valid || card.gid.trim().is_empty() { return None; }
    let mut matching = live.articles.iter().filter(|(app, index, _)|
        *app == card.app_id && *index == card.post_index);
    let (_, _, gid) = matching.next()?;
    (matching.next().is_none() && gid == &card.gid).then_some(gid.as_str())
}

// Only a current publication can seed a source. Focus and ordering are not read receipts.
#[derive(Clone, Default)]
struct NewsUnreadLedger {
    scope: Option<Id>,
    // Replacing a source slot starts a fresh baseline, even for the same app.
    seen: std::collections::HashMap<AppId, (Option<u64>, std::collections::HashSet<String>)>,
    unread: Vec<(AppId, String)>,
    frame: Option<u64>,
    view: Option<Rect>,
}

#[derive(Clone, Default)]
struct NewsUnreadPaint {
    stamp: Option<(u64, Id)>,
    stories: Vec<(AppId, Option<u64>, String)>,
}

fn news_unread_key(ctx: &egui::Context) -> Id {
    Id::unique(("bp-home-news-unread", ctx.viewport_id()))
}

fn install_news_unread_finish(ctx: &egui::Context) {
    let hook = Id::unique("bp-home-news-unread-finish-installed");
    let installed = ctx.data_mut(|d| std::mem::replace(d.get_temp_mut_or_default::<bool>(hook), true));
    if installed { return; }
    // A later widget can discard a pass after the last story was painted.
    // The next begin-pass distinguishes the next frame from a replay of this one,
    // including when Home itself isn't drawn again.
    ctx.on_begin_pass("bp-home-news-unread-finish", std::sync::Arc::new(|ui| {
        let ctx = ui.ctx();
        let key = news_unread_key(ctx);
        let frame = ctx.cumulative_frame_nr();
        let first = ctx.current_pass_index() == 0;
        ctx.data_mut(|d| {
            let Some(receipt) = d.remove_temp::<NewsUnreadPaint>(key) else { return; };
            let Some((paint_frame, scope)) = receipt.stamp else { return; };
            if !first || paint_frame.checked_add(1) != Some(frame) { return; }
            let book = d.get_temp_mut_or_default::<NewsUnreadLedger>(key);
            if book.scope != Some(scope) { return; }
            for (app, slot, gid) in receipt.stories {
                if let Some((current_slot, seen)) = book.seen.get_mut(&app)
                    && *current_slot == slot { seen.insert(gid); }
            }
        });
    }));
}

fn home_news_unread_dot(ctx: &egui::Context, view: Rect, enabled: bool, cards: &[HomeNewsCard]) -> bool {
    let key = news_unread_key(ctx);
    let frame = ctx.cumulative_frame_nr();
    let live = home_news_live(ctx);
    let source_key = tail_read_key(ctx);
    let read = ctx.data(|d| d.get_temp::<NewsTailRead>(source_key));
    let Some((live, read)) = live.as_ref().filter(|v| enabled && v.online
        && v.scope_valid && v.owner != 0 && v.login_epoch != 0)
        .zip(read.as_ref().filter(|r| r.frame == frame)) else {
        cancel_news_unread_paint(ctx);
        return false;
    };
    install_news_unread_finish(ctx);
    let scope = Id::unique((read.scope, live.owner, live.login_epoch, &live.country, live.language));
    // Tail evidence is all-or-nothing across peers. A failed/contended peer may
    // suppress it even though library readback still verified this app's exact
    // current GIDs. Never invent a slot or seed from the projected model alone.
    let mut sources: std::collections::HashMap<AppId, (Option<u64>, std::collections::HashSet<&str>)> =
        std::collections::HashMap::new();
    for source in &read.sources {
        if let Some(gids) = source.gids.as_deref().filter(|_| source.publication.is_ok() && source.app != 0) {
            sources.insert(source.app, (Some(source.slot), gids.iter().map(String::as_str).collect()));
        }
    }
    if read.sources.is_empty() {
        for &(app, _, ref gid) in &live.articles {
            if app != 0 && !gid.trim().is_empty() { sources.entry(app).or_default().1.insert(gid); }
        }
    }
    ctx.data_mut(|d| {
        d.remove::<NewsUnreadPaint>(key);
        let book = d.get_temp_mut_or_default::<NewsUnreadLedger>(key);
        if book.scope != Some(scope) {
            *book = NewsUnreadLedger { scope: Some(scope), ..Default::default() };
        }
        book.frame = Some(frame);
        book.view = Some(view);
        book.unread.clear();
        for (app, (slot, gids)) in sources {
            let seed = || gids.iter().map(|g| (*g).to_owned()).collect();
            let (known_slot, seen) = book.seen.entry(app).or_insert_with(|| (slot, seed()));
            if slot.is_some() {
                if known_slot.is_some() && *known_slot != slot { *seen = seed(); }
                *known_slot = slot;
            }
            for card in cards.iter().filter(|c| c.app_id == app) {
                if let Some(gid) = verified_news_gid(live, card)
                    && gids.contains(gid) && !seen.contains(gid)
                    && !book.unread.iter().any(|(a, g)| *a == app && g == gid) {
                    book.unread.push((app, gid.to_owned()));
                }
            }
        }
        !book.unread.is_empty()
    })
}

fn stage_news_unread_paint(ctx: &egui::Context, card: &HomeNewsCard, bounds: Rect, clip: Rect) {
    if ctx.current_pass_index() != 0 || ctx.will_discard() || !bounds.is_finite()
        || !bounds.is_positive() || !clip.is_finite() { return; }
    let frame = ctx.cumulative_frame_nr();
    let key = news_unread_key(ctx);
    let staged = ctx.data_mut(|d| {
        let book = d.get_temp_mut_or_default::<NewsUnreadLedger>(key);
        if book.frame != Some(frame) || !book.view.is_some_and(|v| v.intersect(clip).contains_rect(bounds)) {
            return false;
        }
        let Some(scope) = book.scope else { return false; };
        if !book.unread.iter().any(|(app, gid)| *app == card.app_id && gid == &card.gid) { return false; }
        let Some((slot, _)) = book.seen.get(&card.app_id) else { return false; };
        let slot = *slot;
        let receipt = d.get_temp_mut_or_default::<NewsUnreadPaint>(key);
        receipt.stamp = Some((frame, scope));
        if !receipt.stories.iter().any(|(app, _, gid)| *app == card.app_id && gid == &card.gid) {
            receipt.stories.push((card.app_id, slot, card.gid.clone()));
            return true;
        }
        false
    });
    if staged { ctx.request_repaint(); }
}

fn cancel_news_unread_paint(ctx: &egui::Context) {
    let key = news_unread_key(ctx);
    ctx.data_mut(|d| {
        d.remove::<NewsUnreadPaint>(key);
        d.get_temp_mut_or_default::<NewsUnreadLedger>(key).frame = None;
    });
}

fn paint_odin_news_dot(p: &egui::Painter, left: f32, cy: f32, diameter: f32, news: bool) {
    p.circle_filled(
        egui::pos2(left + diameter * 0.5, cy), diameter * 0.5,
        if news { egui::Color32::from_rgb(26, 159, 255) } else { egui::Color32::from_rgb(22, 124, 198) },
    );
}

// This is presentation evidence only. It is captured from the actual
// focused, visible card with a current exact source observation. It never
// participates in news_card_id, open intent, or gesture authorization.
#[derive(Clone, Default)]
pub(in crate::bigpicture) struct PresentedHomeNewsSource {
    pub frame: u64,
    pub visit: u64,
    pub owner: SteamId,
    pub login: u64,
    pub country: String,
    pub language: &'static str,
    pub app: AppId,
    pub index: usize,
    pub gid: String,
}

fn presented_home_news_source_key(ctx: &egui::Context) -> Id {
    Id::unique(("bp-home-presented-news-source", ctx.viewport_id()))
}

pub(in crate::bigpicture) fn take_presented_home_news_source(ctx: &egui::Context) -> Option<PresentedHomeNewsSource> {
    let key = presented_home_news_source_key(ctx);
    ctx.data_mut(|d| d.remove_temp(key))
}

fn record_presented_home_news_source(
    bp: &BigPicture, ui: &Ui, live: Option<&HomeNewsLive>, card: &HomeNewsCard,
    focused: bool, rect: Rect, clip: Rect,
) {
    if !focused || !ui.is_enabled() || !ui.is_visible() || ui.ctx().will_discard()
        || !rect.intersect(clip).intersect(ui.clip_rect()).is_positive() {
        return;
    }
    let Some(observation) = live.filter(|v| v.online) else { return };
    let Some(gid) = verified_news_gid(observation, card) else { return };
    if bp.focus.current != Some(news_card_id(Some(observation), card)) {
        return;
    }
    let key = presented_home_news_source_key(ui.ctx());
    let evidence = PresentedHomeNewsSource {
        frame: ui.ctx().cumulative_frame_nr(), visit: bp.page_focus_epoch,
        owner: observation.owner, login: observation.login_epoch,
        country: observation.country.clone(), language: observation.language,
        app: card.app_id, index: card.post_index, gid: gid.to_owned(),
    };
    ui.ctx().data_mut(|d| d.insert_temp(key, evidence));
}

fn news_card_id(live: Option<&HomeNewsLive>, card: &HomeNewsCard) -> Id {
    if let Some(live) = live {
        if let Some(gid) = verified_news_gid(live, card) {
            return Id::unique(("bp-news-gid", live.owner, live.login_epoch, &live.country, live.language, card.app_id, gid));
        }
    } else if !card.gid.trim().is_empty() {
        // Local/synthetic presentation identity is stable, not authority to
        // open an article without a current trusted observation.
        return Id::unique(("bp-news-gid", card.app_id, &card.gid));
    }
    Id::unique(("bp-news", card.app_id, card.post_index))
}

#[test]
fn home_news_focus_uses_gid_not_reordered_index() {
    let mut card = HomeNewsCard { app_id: 13, post_index: 1, gid: "fixture-a".into(),
        title: String::new(), summary: String::new(), source_label: String::new(), date_label: String::new(), image_urls: Vec::new() };
    let id = news_card_id(None, &card);
    card.post_index = 4;
    assert_eq!(news_card_id(None, &card), id);
    card.gid = "fixture-b".into();
    assert_ne!(news_card_id(None, &card), id);
}

fn observed_news_focus(ctx: &egui::Context, model: &HomeModel, id: Id) -> bool {
    let live = home_news_live(ctx);
    model.show_whats_new && (live.as_ref().is_some_and(|v|
        home_news_retry_available(v) && id == home_news_retry_id(v))
        || news_menu::restore_focus(ctx) == Some(id)
        || model.news.iter().any(|card| news_card_id(live.as_ref(), card) == id))
}

fn home_news_visible_ids_key() -> Id {
    Id::unique("bp-home-news-visible-ids")
}

fn sync_news_focus(bp: &mut BigPicture, ctx: &egui::Context, model: &HomeModel, live: Option<&HomeNewsLive>) {
    let focus = bp.focus.current.filter(|_| model.active_tab == HomeTab::WhatsNew);
    let restore = news_menu::restore_focus(ctx);
    let retired = ctx.data_mut(|data| {
        let ids = data.get_temp_mut_or_insert_with(home_news_visible_ids_key(), Vec::<Id>::new);
        // Carry only previous membership across the refill. Derive every new
        // ID from this pass's projected cards and live Retry, not old scope.
        let previous_member = focus.filter(|id| ids.contains(id));
        ids.clear();
        if model.show_whats_new {
            ids.extend(model.news.iter().map(|card| news_card_id(live, card)));
            ids.extend(restore);
            if let Some(v) = live.filter(|v| home_news_retry_available(v)) {
                ids.push(home_news_retry_id(v));
            }
        }
        previous_member.is_some_and(|id| !ids.contains(&id))
    });
    if retired {
        // A press owned by a retired card/retry is not a press on the tab or
        // on a replacement from the new authenticated news observation.
        bp.focus.take_press();
        bp.focus.current = Some(HomeTab::WhatsNew.id());
        bp.focus.by_pointer = false;
        bp.focus.moved = true;
    }
}

#[derive(Clone, Default)]
struct NewsGesture {
    start: Option<Pos2>,
    last: Option<Pos2>,
    dragged: bool,
}

// A touch or pointer gesture is owned by the rail where it started. Once it
// has moved beyond the slop, even its release is not a card activation.
fn news_gesture(ui: &Ui, key: &str, clip: Rect, scale: f32) -> (bool, f32) {
    let id = Id::unique(("bp-home-news-gesture", key));
    let (pressed, down, released, pos, wheel) = ui.input(|i| (
        i.pointer.primary_pressed(), i.pointer.primary_down(), i.pointer.primary_released(),
        i.pointer.interact_pos(), i.smooth_scroll_delta,
    ));
    ui.ctx().data_mut(|d| {
        let g = d.get_temp_mut_or_default::<NewsGesture>(id);
        if !ui.is_enabled() { *g = Default::default(); return (false, 0.0); }
        if pressed {
            let origin = pos.filter(|p| clip.is_positive() && clip.contains(*p));
            *g = NewsGesture { start: origin, last: origin, dragged: false };
        }
        let mut delta = 0.0;
        if let (Some(start), Some(current)) = (g.start, pos) {
            if down || released {
                let travel = current - start;
                if travel.length_sq() >= home_touch_slop(scale).powi(2) { g.dragged = true; }
                if g.dragged && travel.x.abs() >= travel.y.abs() {
                    delta = g.last.map_or(0.0, |last| last.x - current.x);
                }
                g.last = Some(current);
            }
        }
        let suppress = g.dragged || (wheel.length_sq() > 0.0 && pos.is_some_and(|p| clip.contains(p)));
        if released || !down { *g = Default::default(); }
        (suppress, delta)
    })
}

#[derive(Clone, Copy)]
struct HomeRailInput {
    key: &'static str,
    row: Rect,
    clip: Rect,
    scroll: f32,
    manual: bool,
    moving: bool,
    press_at: Option<Pos2>,
    released: bool,
    released_card: Option<Id>,
    // Only the live friend rails opt in. Other rails keep their own input state.
    friend_guard: bool,
    friend_reveal: Option<Id>,
    friend_trace: Option<Id>,
}

#[derive(Clone)]
struct LiveFriendRailTrace {
    session: FriendReaderSession,
    visit: u64,
    frame: u64,
    row: Rect,
    clip: Rect,
    scale: f32,
    ids: Vec<Id>,
    anchor: Option<Id>,
    need_neutral: bool,
}

fn playing_group_ids(group: &HomePlayingGroup<'_>) -> impl Iterator<Item=Id> {
    let app = group.first.game_app_id.filter(|&id| id != 0);
    let member_ids=group.avatars.map(|member| app.zip(member)
        .map(|(app,member)|home_playing_member_id(app,member.steam_id)));
    std::iter::once(home_friend_row_id(group.first)).chain(member_ids.into_iter().flatten())
}

impl HomeRailInput {
    #[allow(clippy::too_many_arguments)]
    fn begin(
        bp: &mut BigPicture, ui: &Ui, key: &'static str, row: Rect, clip: Rect,
        content_w: f32, scale: f32, drag_scroll: bool,
    ) -> Self {
        let clip = row.intersect(clip).intersect(ui.clip_rect());
        let (manual, delta) = news_gesture(ui, key, clip, scale);
        let sc = bp.scroller(key);
        if drag_scroll {
            sc.target += delta;
        }
        sc.clamp(content_w, row.width());
        let scroll = sc.pos;
        let moving = sc.pos != sc.target;
        let contacts_retired = key == HOME_PLAY_NEXT_RAIL && play_next_contacts_retired(ui);
        let pointer_ok = !contacts_retired && !manual && !moving && ui.is_enabled() && ui.is_visible();
        let (down, released, pressed) = ui.input(|i| {
            let pressed = i.raw.events.iter().rev().find_map(|event| match event {
                egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed: true, .. } => Some(*pos),
                _ => None,
            });
            (i.pointer.primary_down(), i.pointer.primary_released(), pressed)
        });
        let frame = ui.ctx().cumulative_frame_nr();
        let state_id = Self::pointer_id(ui, key);
        let released_card = ui.ctx().data_mut(|d| {
            let previous = d.get_temp::<(Id, u64)>(state_id)
                .filter(|(_, last)| last.saturating_add(1) >= frame)
                .map(|(id, _)| id);
            if !pointer_ok || pressed.is_some() || released || !down {
                d.remove::<(Id, u64)>(state_id);
            } else if let Some(id) = previous {
                d.insert_temp(state_id, (id, frame));
            }
            if pointer_ok && released && pressed.is_none() { previous } else { None }
        });
        Self {
            key, row, clip, scroll, manual, moving,
            press_at: pressed.filter(|_| pointer_ok), released, released_card,
            friend_guard: false, friend_reveal: None, friend_trace: None,
        }
    }

    // Apply only to online/playing Home friends; a prior visible, neutral
    // registration is required for passive reveal. The receipt contains just
    // opaque IDs and current scope/geometry, never names or avatars.
    #[allow(clippy::too_many_arguments)]
    fn begin_friend(
        bp: &mut BigPicture, ui: &Ui, key: &'static str, row: Rect, clip: Rect,
        content_w: f32, scale: f32, owner: Option<SteamId>, ids: Vec<Id>,
    ) -> Self {
        let mut input = Self::begin(bp, ui, key, row, clip, content_w, scale, false);
        let ctx = ui.ctx();
        let trace_key = Id::unique(("bp-home-live-friend-rail", ctx.viewport_id(), key));
        let session_key = friend_reader_session_key(ctx);
        let frame = ctx.cumulative_frame_nr();
        let (old, session) = ctx.data(|d| (
            d.get_temp::<LiveFriendRailTrace>(trace_key),
            d.get_temp::<FriendReaderSession>(session_key),
        ));
        let identity = session.filter(|s| Some(s.owner)==owner && s.owner!=0);
        let scoped = identity.filter(|_| home_art_interaction_allowed(bp,ui) && ui.is_visible()
            && input.clip.is_positive() && input.clip.is_finite()
            && ctx.current_pass_index()==0 && !ctx.will_discard());
        let contact = ui.input(|i| i.pointer.primary_down() || i.pointer.primary_pressed()
            || i.pointer.primary_released() || i.smooth_scroll_delta != egui::Vec2::ZERO
            || i.events.iter().any(|e| matches!(e, egui::Event::Touch { .. })));
        let current = bp.focus.current;
        let pressed = current.is_some_and(|id| bp.focus.controller_press_on(id));
        let same_scope = old.as_ref().zip(identity).is_some_and(|(o,s)|
            o.session==s && o.visit==bp.page_focus_epoch);
        let continuous = old.as_ref().is_some_and(|o| o.frame.checked_add(1)==Some(frame));
        let changed = old.as_ref().is_some_and(|o| scoped.is_none() || !same_scope || !continuous
            || o.ids!=ids || o.row!=row || o.clip!=input.clip || o.scale!=scale)
            || (old.is_none() && identity.is_some());
        let needs_neutral = changed || old.as_ref().is_some_and(|o| o.need_neutral);
        if needs_neutral {
            // Retire old controller/contact at the model/geometry boundary.
            // Preserve registration, but no old press can activate a row.
            input.friend_guard = true;
            input.press_at = None;
            input.released_card = None;
            let pointer = Self::pointer_id(ui,key);
            let gesture = Id::unique(("bp-home-news-gesture",key));
            ctx.data_mut(|d| { d.remove::<(Id,u64)>(pointer); d.remove::<NewsGesture>(gesture); });
            let was_here = old.as_ref().is_some_and(|o| current.is_some_and(|id| o.ids.contains(&id)));
            if was_here || current.is_some_and(|id| ids.contains(&id)) {
                bp.focus.take_press();
                bp.focus.retire_drawer_pointer_for_repaint();
            }
            if was_here && !same_scope {
                bp.focus.redirect_direction(HomeTab::Friends.id());
            }
        }
        if changed && scoped.is_some() && same_scope && continuous
            && !bp.focus.moved && !contact && !input.manual
            && let Some(id) = current.filter(|id| old.as_ref().is_some_and(|o| o.anchor==Some(*id)))
            && ids.iter().filter(|&&candidate| candidate==id).count()==1
        {
            input.friend_reveal = Some(id);
        }
        if let Some(session) = scoped {
            // A neutral transition/settle paint is enough to rearm; a held
            // contact or repeated confirm remains retired until released.
            let need_neutral = needs_neutral && (contact || pressed);
            if needs_neutral && !need_neutral {ctx.request_repaint();}
            let visit = bp.page_focus_epoch;
            ctx.data_mut(|d| d.insert_temp(trace_key,LiveFriendRailTrace {
                session,visit,frame,row,clip:input.clip,scale,ids,anchor:None,need_neutral,
            }));
            input.friend_trace=Some(trace_key);
        } else {
            ctx.data_mut(|d| d.remove::<LiveFriendRailTrace>(trace_key));
        }
        input
    }

    fn pointer_id(ui: &Ui, key: &str) -> Id {
        Id::unique(("bp-home-rail-press", ui.ctx().viewport_id(), key))
    }

    fn item(
        self, bp: &mut BigPicture, ui: &Ui, id: Id, rect: Rect, margin: f32,
    ) -> (super::super::focus::Hit, bool) {
        self.item_with_confirm_gate(bp, ui, id, rect, margin, true)
    }

    fn item_with_confirm_gate(
        self, bp: &mut BigPicture, ui: &Ui, id: Id, rect: Rect, margin: f32,
        route_can_confirm: bool,
    ) -> (super::super::focus::Hit, bool) {
        let visible = rect.intersect(self.clip);
        let offscreen_x = self.clip.width() > 0.0
            && (rect.right() <= self.clip.left() || rect.left() >= self.clip.right());
        let blocked = self.manual || self.moving || self.friend_guard;
        let controller = bp.focus.controller_press_on(id);
        let reveal_only = controller && (blocked || offscreen_x);
        // Keep the existing focus registration, but consume a guarded A here:
        // Focus::item otherwise turns an invisible press into a page move.
        if reveal_only {
            bp.focus.take_press();
        }
        home_pane_observe_row(ui, id, rect, self.clip);
        // A drag release must not activate or focus this card. Egui picks the
        // next down from the previous pass, though: keep the settled rail's
        // clipped widgets registered so an immediately following tap can land.
        if self.manual && self.released && !self.moving && visible.is_positive()
            && primitives::rect_is_finite(visible) && ui.is_visible()
            && home_art_interaction_allowed(bp, ui)
        {
            let _ = ui.interact(visible, id, egui::Sense::click());
        }
        let hit = bp.focus.item(ui, id, rect, if blocked { Rect::NOTHING } else { self.clip }, Place::Page);
        if ui.is_enabled() && !self.manual && !self.friend_guard
            && (hit.focused && bp.focus.moved || reveal_only && offscreen_x)
        {
            let (left, width) = if self.clip.width() > 0.0 {
                (self.clip.left(), self.clip.width())
            } else {
                (self.row.left(), self.row.width())
            };
            bp.scroller(self.key).reveal(rect.left() - left + self.scroll,
                rect.right() - left + self.scroll, width, margin);
        }
        if self.friend_reveal==Some(id) && bp.focus.current==Some(id)
            && rect.is_finite() && rect.is_positive() && self.clip.is_positive()
            && rect.top()>=self.clip.top() && rect.bottom()<=self.clip.bottom()
            && rect.width()<=self.clip.width() && !self.clip.contains_rect(rect)
        {
            // Minimal horizontal reveal, not a reset or a neighbor selection.
            bp.scroller(self.key).reveal(rect.left()-self.clip.left()+self.scroll,
                rect.right()-self.clip.left()+self.scroll,self.clip.width(),0.0);
            ui.ctx().request_repaint();
        }
        if let Some(key)=self.friend_trace
            && !blocked && hit.focused && bp.focus.current==Some(id)
            && !bp.focus.moved && !controller && self.clip.contains_rect(rect)
            && ui.input(|i| !i.pointer.primary_down() && !i.pointer.primary_pressed()
                && !i.pointer.primary_released() && i.smooth_scroll_delta==egui::Vec2::ZERO
                && !i.events.iter().any(|e| matches!(e,egui::Event::Touch { .. })))
        {
            ui.ctx().data_mut(|d| {
                if let Some(mut trace)=d.get_temp::<LiveFriendRailTrace>(key)
                    && trace.ids.iter().filter(|&&candidate|candidate==id).count()==1
                {
                    trace.anchor=Some(id);
                    d.insert_temp(key,trace);
                }
            });
        }
        let press_inside = visible.is_positive()
            && self.press_at.is_some_and(|pos| visible.contains(pos));
        let pointer = hit.response.as_ref().is_some_and(|response| {
            if !self.released && press_inside && response.is_pointer_button_down_on() {
                let frame = ui.ctx().cumulative_frame_nr();
                let state_id = Self::pointer_id(ui, self.key);
                ui.ctx().data_mut(|d| d.insert_temp(state_id, (id, frame)));
            }
            response.clicked_by(egui::PointerButton::Primary)
                && (self.released_card == Some(id) || self.released && press_inside)
                && response.interact_pointer_pos().is_some_and(|pos| visible.contains(pos))
        });
        let can_confirm = ui.is_enabled() && ui.is_visible() && !blocked && visible.is_positive();
        bp.steam_home_navigation.record_confirm(id, rect, can_confirm && route_can_confirm);
        let open = can_confirm && hit.activated && (controller || pointer);
        (hit, open)
    }

    fn finish(self, bp: &mut BigPicture, ui: &Ui, content_w: f32) {
        advance_horizontal_scroller(bp.scroller(self.key), ui, self.clip, content_w, self.row.width());
    }
}


// Home owns these activation boundaries, not Focus: other pages intentionally
// allow confirmation while a target scrolls in. Keep the Home items in the focus
// graph, but never turn a reveal, older contact or earlier paint into an action.
#[derive(Clone, Copy, PartialEq)]
enum HomeOpenTarget {
    Recent(AppId),
    LibraryTail,
    EmptyLibrary,
    NewsStory,
    NewsRetry,
    StoreRecsRetry(HomeRecsRetry),
    RefreshActivity(SteamId, &'static str),
    Activity(Option<SteamId>, SteamId),
    ActivityObject(Option<SteamId>, Id, Id),
    Discovery,
}

// A pane visit owns only anonymous widget IDs and relative geometry. Never
// preserve the feed/card objects or the shared page scroller's absolute value.
#[derive(Clone, Copy, PartialEq)]
struct HomePaneScope {
    owner: SteamId,
    login: u64,
    launch: u64,
    visit: u64,
    language: &'static str,
    view: Rect,
    scale: f32,
    dpr: f32,
    text_pct: u32,
}

#[derive(Clone, Copy, PartialEq)]
struct HomePaneAnchor {
    id: Id,
    gap: f32,
    panel_scale: f32,
}

#[derive(Clone, Copy)]
struct HomePaneRestore {
    anchor: HomePaneAnchor,
    positioned: bool,
    deadline: f64,
}

#[derive(Clone)]
struct HomePaneVisit {
    scope: HomePaneScope,
    tab: HomeTab,
    frame: u64,
    slots: [Option<HomePaneAnchor>; 3],
    stable: Option<HomePaneAnchor>,
    requested: Option<HomeTab>,
    restore: Option<HomePaneRestore>,
}

impl HomePaneVisit {
    fn new(scope: HomePaneScope, tab: HomeTab, frame: u64) -> Self {
        Self { scope, tab, frame, slots: [None; 3], stable: None,
            requested: None, restore: None }
    }

    fn observe(&mut self, scope: HomePaneScope, tab: HomeTab, frame: u64, now: f64) {
        if self.scope != scope || frame != self.frame.saturating_add(1) || !now.is_finite() {
            *self = Self::new(scope, tab, frame);
            return;
        }
        self.frame = frame;
        let requested = self.requested.take();
        if tab != self.tab {
            if requested != Some(tab) {
                // A non-witnessed navigation isn't a tab round trip.
                *self = Self::new(scope, tab, frame);
                return;
            }
            self.tab = tab;
            self.stable = None;
            self.restore = self.slots[tab.index()].take().map(|anchor| HomePaneRestore {
                anchor, positioned: false, deadline: now + 2.0,
            });
        } else if requested.is_some() {
            self.restore = None;
        }
    }

    fn remember(&mut self, anchor: Option<HomePaneAnchor>) {
        // Only consecutive, settled, fully visible registrations are saved.
        if anchor.is_some() && self.stable == anchor {
            self.slots[self.tab.index()] = anchor;
        } else {
            self.slots[self.tab.index()] = None;
        }
        self.stable = anchor;
    }

    fn switch(&mut self, next: HomeTab) {
        if next != self.tab {
            self.requested = Some(next);
            self.restore = None;
            self.stable = None;
        }
    }
}

// The pinned egui 0.37 typed remove_temp API requires Default. Home's
// visit/probe/menu state is real evidence, not a defaultable UI preference.
// Move the exact temporary value out by its typed raw key, without cloning
// the menu's accumulated rows or inventing a visit when none was published.
// A missing/mismatched type is no witness, just as get_temp would report.
fn take_home_temp<T: 'static + Send + Sync>(data: &mut egui::util::id_type_map::IdTypeMap, id: Id) -> Option<T> {
    let value = data.remove_temp_raw(egui::util::id_type_map::RawKey::new::<T>(id))?;
    value.downcast::<T>().ok().map(|value| *value)
}

fn home_pane_visit_key(ctx: &egui::Context) -> Id {
    Id::unique(("steam-home-pane-visit", ctx.viewport_id()))
}

fn home_pane_probe_key(ctx: &egui::Context) -> Id {
    Id::unique(("steam-home-pane-probe", ctx.viewport_id()))
}

// Only the single requested widget is probed, including when vertically
// offscreen. A duplicated ID has no unambiguous geometry to restore.
#[derive(Clone, Copy)]
struct HomePaneProbe {
    id: Id,
    count: u8,
    row: Option<Rect>,
}

impl HomePaneProbe {
    fn observe(&mut self, id: Id, rect: Rect, clip: Rect) {
        if id != self.id { return; }
        self.count = self.count.saturating_add(1);
        self.row = (self.count == 1 && rect.is_finite() && rect.is_positive()
            && clip.is_finite() && clip.width() > 0.0
            && rect.left() >= clip.left() && rect.right() <= clip.right()).then_some(rect);
    }
}

fn home_pane_observe_row(ui: &Ui, id: Id, rect: Rect, clip: Rect) {
    let key = home_pane_probe_key(ui.ctx());
    let clip = clip.intersect(ui.clip_rect());
    ui.ctx().data_mut(|d| {
        if let Some(mut probe) = d.get_temp::<HomePaneProbe>(key) {
            probe.observe(id, rect, clip);
            d.insert_temp(key, probe);
        }
    });
}

fn home_pane_offset(anchor: HomePaneAnchor, rect: Rect, view: Rect, pos: f32, max_scroll: f32) -> Option<f32> {
    if !anchor.gap.is_finite() || !rect.is_finite() || !rect.is_positive()
        || !view.is_finite() || !view.is_positive()
        || rect.height() > view.height() || !pos.is_finite() || !max_scroll.is_finite() {
        return None;
    }
    let gap = anchor.gap.clamp(0.0, view.height() - rect.height());
    let desired = pos + rect.top() - view.top() - gap;
    desired.is_finite().then_some(desired.clamp(0.0, max_scroll.max(0.0)))
}

fn home_pane_content_id(ctx: &egui::Context, model: &HomeModel, id: Id) -> bool {
    if HomeTab::ALL.iter().any(|tab| tab.id() == id) { return false; }
    match model.active_tab {
        HomeTab::WhatsNew => model.news_feed_focus(id) || observed_news_focus(ctx, model, id),
        HomeTab::Friends => model.friends_panel_focus(id),
        HomeTab::Recommended => id == discovery_queue_entry_id() || model.store_recommendation_focus(id)
            || model.recommended.iter().any(|r| home_recommendation_id(r.app_id, r.owned_play_next) == id),
    }
}

fn home_pane_prepare_body(ui: &Ui, model: &HomeModel) {
    let ctx = ui.ctx();
    let key = home_pane_probe_key(ctx);
    let visit_key = home_pane_visit_key(ctx);
    let frame = ctx.cumulative_frame_nr();
    ctx.data_mut(|d| {
        d.remove::<HomePaneProbe>(key);
        if let Some(visit) = d.get_temp::<HomePaneVisit>(visit_key)
            && visit.tab == model.active_tab
            && visit.frame == frame
            && let Some(restore) = visit.restore
        {
            d.insert_temp(key, HomePaneProbe { id: restore.anchor.id, count: 0, row: None });
        }
    });
}

// Called after the actual lower pane is registered, never before hit testing.
#[allow(clippy::too_many_arguments)]
fn home_pane_finish_body(
    bp: &mut BigPicture, ui: &Ui, model: &HomeModel, body: Rect, panel_scale: f32,
    total_height: f32, screen_view: Rect, now: f64, action: Option<HomeAction>,
    switching_input: bool, explicit_input: bool, animated: bool,
) {
    let ctx = ui.ctx();
    let key = home_pane_visit_key(ctx);
    let probe_key = home_pane_probe_key(ctx);
    let (visit, probe) = ctx.data_mut(|d| (
        take_home_temp::<HomePaneVisit>(d, key),
        take_home_temp::<HomePaneProbe>(d, probe_key),
    ));
    let Some(mut visit) = visit else { return; };
    if visit.frame != ctx.cumulative_frame_nr() || visit.tab != model.active_tab
        || ctx.current_pass_index() != 0 || ctx.will_discard()
        || !home_art_interaction_allowed(bp, ui) || !body.is_finite() || !body.is_positive() {
        return;
    }
    let current = bp.focus.current;
    let focused_body = current.is_some_and(|id| home_pane_content_id(ctx, model, id));
    let focused_tab = current.is_some_and(|id| HomeTab::ALL.iter().any(|tab| tab.id() == id));
    let settled = { let sc=bp.scroller("page"); sc.pos == sc.target };
    // Keep the outgoing anchor even when a pointer tap changed focus to a pill.
    if !animated && !switching_input && !explicit_input
        && action.is_none() && visit.restore.is_none() && focused_body {
        let anchor = bp.focus.reader_visible_focus(ctx).and_then(|id| {
            let (rect, place) = bp.focus.focused()?;
            let gap = rect.top() - body.top();
            (place == Place::Page && settled && body.contains_rect(rect)
                && gap.is_finite()).then_some(HomePaneAnchor { id, gap, panel_scale })
        });
        if anchor.is_some() && visit.stable != anchor {
            // Reduced-motion / idle rendering need not otherwise produce
            // a second neutral frame to prove the candidate.
            ctx.request_repaint();
        }
        visit.remember(anchor);
    } else if !switching_input && focused_body && visit.restore.is_none() {
        visit.remember(None);
    }

    if let Some(HomeAction::SelectTab(next)) = action {
        if next != model.active_tab {
            if (focused_body || focused_tab) && !explicit_input {
                visit.switch(next);
                // The target pill is registered in this very Home pass. Do
                // not carry an actionable focus from the retired pane.
                if bp.focus.exists(next.id()) {
                    bp.focus.take_press();
                    bp.focus.current = Some(next.id());
                    bp.focus.by_pointer = false;
                    bp.focus.moved = false;
                }
            } else {
                visit.requested = None;
                visit.restore = None;
            }
        }
    } else if let Some(mut restore) = visit.restore.take() {
        // A user edge, global header, other action, or an unobserved visit wins.
        if !explicit_input && !switching_input && action.is_none()
            && current == Some(model.active_tab.id())
            && now.is_finite() && now <= restore.deadline
            && restore.anchor.panel_scale == panel_scale
        {
            if animated || !settled {
                visit.restore = Some(restore);
                ctx.request_repaint();
            } else if let Some(probe) = probe
                && probe.count == 1 && probe.id == restore.anchor.id
                && home_pane_content_id(ctx, model, probe.id)
                && let Some(rect) = probe.row
            {
                // This is a complete new-pane registration; prove the final
                // restored focus via the real Focus visible-registration gate.
                if body.contains_rect(rect) {
                    let prior = bp.focus.current;
                    bp.focus.current = Some(probe.id);
                    if bp.focus.reader_visible_focus(ctx) == Some(probe.id) {
                        if restore.positioned || (rect.top()-body.top()-restore.anchor.gap).abs() <= 1.0 {
                            bp.focus.take_press();
                            bp.focus.by_pointer = false;
                            bp.focus.moved = false;
                            let actual = HomePaneAnchor {
                                gap: rect.top() - body.top(),
                                ..restore.anchor
                            };
                            visit.stable = Some(actual);
                            visit.slots[model.active_tab.index()] = Some(actual);
                            ctx.request_repaint();
                            ctx.data_mut(|d| d.insert_temp(key,visit));
                            return;
                        }
                    }
                    bp.focus.current = prior;
                }
                if !restore.positioned {
                    let pos = bp.scroller("page").pos;
                    if let Some(desired) = home_pane_offset(restore.anchor, rect, body, pos,
                        total_height - screen_view.height())
                    {
                        let sc = bp.scroller("page");
                        sc.pos = desired;
                        sc.target = desired;
                        bp.focus.take_press();
                        bp.focus.moved = false;
                        restore.positioned = true;
                        visit.restore = Some(restore);
                        ctx.request_repaint();
                    }
                }
                // A missing, clipped, changed or ambiguous registration
                // retires the anchor; the actual selected tab remains.
            }
        }
    }
    ctx.data_mut(|d| d.insert_temp(key, visit));
}

#[cfg(test)]
mod home_pane_visit_tests {
    use super::*;

    fn scope() -> HomePaneScope {
        HomePaneScope {
            owner: 1, login: 1, launch: 1, visit: 1, language: "english",
            view: Rect::from_min_size(pos2(0.0, 0.0), vec2(1280.0, 720.0)),
            scale: 1.0, dpr: 1.0, text_pct: 100,
        }
    }

    fn anchor(id: &'static str, gap: f32) -> HomePaneAnchor {
        HomePaneAnchor { id: Id::new(id), gap, panel_scale: 1.0 }
    }

    #[test]
    fn m17f_home_temporary_visit_and_probe_take_once_without_default() {
        let ctx = egui::Context::default();
        let key = home_pane_visit_key(&ctx);
        let probe_key = home_pane_probe_key(&ctx);
        let scope = scope();
        let saved = anchor("real-home-anchor", 24.0);
        let row = Rect::from_min_size(pos2(6.0, 12.0), vec2(80.0, 20.0));
        ctx.data_mut(|d| {
            assert!(take_home_temp::<HomePaneVisit>(d, key).is_none());
            assert!(take_home_temp::<HomePaneProbe>(d, probe_key).is_none());
            let mut visit = HomePaneVisit::new(scope, HomeTab::WhatsNew, 10);
            visit.remember(Some(saved));
            visit.remember(Some(saved));
            visit.switch(HomeTab::Friends);
            d.insert_temp(key, visit);
            let probe = HomePaneProbe { id: saved.id, count: 1, row: Some(row) };
            d.insert_temp(probe_key, probe);
            d.insert_temp(key, 33u64); // unrelated type under exactly that Id
            let taken = take_home_temp::<HomePaneVisit>(d, key).unwrap();
            assert!(taken.scope == scope); // same equality, no artificial Debug on scope
            assert_eq!(taken.frame, 10);
            assert!(taken.slots[0] == Some(saved));
            assert!(taken.requested == Some(HomeTab::Friends));
            let observed = take_home_temp::<HomePaneProbe>(d, probe_key).unwrap();
            assert_eq!(observed.id, saved.id);
            assert_eq!(observed.count, 1);
            assert_eq!(observed.row, Some(row));
            assert!(take_home_temp::<HomePaneVisit>(d, key).is_none());
            assert!(take_home_temp::<HomePaneProbe>(d, probe_key).is_none());
            assert_eq!(d.get_temp::<u64>(key), Some(33));
            d.insert_temp(key, taken);
            assert!(d.get_temp::<HomePaneVisit>(key).is_some());
        });
    }

    #[test]
    fn home_pane_visit_witnessed_round_trip_consumes_the_independent_anchor() {
        let scope = scope();
        let news = anchor("news", 30.0);
        let friends = anchor("friends", 60.0);
        let mut visit = HomePaneVisit::new(scope, HomeTab::WhatsNew, 10);
        visit.remember(Some(news));
        assert!(visit.slots[0].is_none());
        visit.remember(Some(news));
        visit.switch(HomeTab::Friends);
        visit.observe(scope, HomeTab::Friends, 11, 1.0);
        assert!(visit.restore.is_none());
        visit.remember(Some(friends));
        visit.remember(Some(friends));
        visit.switch(HomeTab::WhatsNew);
        visit.observe(scope, HomeTab::WhatsNew, 12, 1.1);
        assert!(visit.restore.is_some_and(|r| r.anchor == news && !r.positioned));
        assert!(visit.slots[0].is_none());
        assert!(visit.slots[1] == Some(friends));
    }

    #[test]
    fn home_pane_visit_retires_unstable_refresh_and_foreign_scope() {
        let s = scope();
        for changed in [
            HomePaneScope { owner: 2, ..s }, HomePaneScope { login: 2, ..s },
            HomePaneScope { launch: 2, ..s }, HomePaneScope { visit: 2, ..s },
            HomePaneScope { language: "german", ..s }, HomePaneScope { scale: 1.15, ..s },
            HomePaneScope { dpr: 2.0, ..s }, HomePaneScope { text_pct: 150, ..s },
            HomePaneScope { view: s.view.shrink(10.0), ..s },
        ] {
            let mut v = HomePaneVisit::new(s, HomeTab::Friends, 10);
            let a = anchor("visible", 0.0);
            v.remember(Some(a));
            v.remember(Some(a));
            v.switch(HomeTab::Recommended);
            v.observe(changed, HomeTab::Recommended, 11, 1.0);
            assert!(v.restore.is_none() && v.slots.iter().all(Option::is_none));
        }
        let a = anchor("visible", 0.0);
        let mut v = HomePaneVisit::new(s, HomeTab::Friends, 10);
        v.remember(Some(a));
        v.remember(Some(a));
        v.remember(Some(anchor("new row", 0.0)));
        assert!(v.slots[1].is_none());
        v.remember(None);
        v.observe(s, HomeTab::Recommended, 11, 1.0);
        assert!(v.slots.iter().all(Option::is_none) && v.restore.is_none());
        v.remember(Some(a));
        v.remember(Some(a));
        v.observe(s, HomeTab::Recommended, 13, 1.1);
        assert!(v.slots.iter().all(Option::is_none));
    }

    #[test]
    fn home_pane_visit_requires_unique_usable_geometry_and_bounds_relative_scroll() {
        let a = anchor("real", 24.0);
        for scale in [0.85, 1.0, 1.15, 1.3, 1.5] {
            let view = Rect::from_min_size(pos2(0.0, 100.0*scale), vec2(300.0*scale, 200.0*scale));
            let row = Rect::from_min_size(pos2(5.0*scale, 355.0*scale), vec2(280.0*scale, 40.0*scale));
            let a = HomePaneAnchor { gap: 24.0*scale, panel_scale: scale, ..a };
            let expected = (40.0 + 355.0 - 100.0 - 24.0)*scale;
            assert!((home_pane_offset(a, row, view, 40.0*scale, 800.0*scale).unwrap()-expected).abs()<0.01);
            assert_eq!(home_pane_offset(a, row, view, 0.0, 10.0), Some(10.0));
            assert!(home_pane_offset(a, row.expand(200.0*scale), view, 0.0, 10.0).is_none());
            let mut probe = HomePaneProbe { id: a.id, count: 0, row: None };
            probe.observe(Id::new("unrelated"), row, view);
            assert!(probe.row.is_none());
            probe.observe(a.id, row, view);
            assert_eq!(probe.row, Some(row));
            probe.observe(a.id, row, view);
            assert!(probe.row.is_none());
            let mut clipped = HomePaneProbe { id: a.id, count: 0, row: None };
            clipped.observe(a.id, row.translate(vec2(-20.0*scale,0.0)), view);
            assert!(clipped.row.is_none());
        }
    }
}

#[derive(Clone, Copy, PartialEq)]
struct HomeOpenScope {
    visit: u64,
    account: Option<(SteamId, u64)>,
    tab: HomeTab,
    view: Rect,
    scale: f32,
    dpr: f32,
}

#[derive(Clone, Copy, PartialEq)]
struct HomePresented {
    id: Id,
    target: HomeOpenTarget,
    rect: Rect,
    clip: Rect,
}

#[derive(Clone, Copy)]
struct HomePointerPress {
    item: HomePresented,
    origin: Pos2,
    last_frame: u64,
}

#[derive(Clone, Default)]
struct HomeOpenState {
    scope: Option<HomeOpenScope>,
    frame: Option<u64>,
    previous: Vec<HomePresented>,
    drawn: Vec<HomePresented>,
    pointer: Option<HomePointerPress>,
    active: bool,
    manual: bool,
    fresh_confirm: bool,
    opened: bool,
}

impl HomeOpenState {
    fn begin(&mut self, scope: HomeOpenScope, frame: u64, active: bool, manual: bool, fresh_confirm: bool) {
        if !active || self.scope != Some(scope)
            || self.frame.is_some_and(|last| frame != last && frame != last.wrapping_add(1))
        {
            *self = Self::default();
        }
        if self.frame != Some(frame) {
            self.previous = std::mem::take(&mut self.drawn);
            self.frame = Some(frame);
            self.opened = false;
        }
        self.scope = Some(scope);
        self.active = active;
        self.manual = manual;
        self.fresh_confirm = fresh_confirm;
        if !active || manual {
            self.pointer = None;
        }
    }

    fn present(&mut self, item: HomePresented, still: bool) -> bool {
        if !self.active || self.manual || !still {
            return false;
        }
        if !self.drawn.contains(&item) {
            self.drawn.push(item);
        }
        self.previous.contains(&item)
    }
}

fn home_open_state_id(ui: &Ui) -> Id {
    Id::unique(("steam-home-open-state", ui.ctx().viewport_id()))
}

// Home uses launch epoch; the reader also requires the App event login
// generation. Store only opaque identities and geometry, never feed data.
#[derive(Clone, Copy, PartialEq, Eq)]
struct FriendReaderSession {
    owner:SteamId, launch:u64, login:u64, language:&'static str,
}

#[derive(Clone, Copy)]
struct FriendReaderOrigin {
    session:FriendReaderSession, event:Id, object:Id,
    visit:u64, frame:u64, gap:f32, scale:f32, child_seen:bool, arrived:bool,
    first_back:Option<u64>,
}

fn friend_reader_session_key(ctx:&egui::Context)->Id {
    Id::unique(("steam-home-friend-reader-session",ctx.viewport_id()))
}
fn friend_reader_origin_key(ctx:&egui::Context)->Id {
    Id::unique(("steam-home-friend-reader-origin",ctx.viewport_id()))
}

impl FriendReaderOrigin {
    fn child_matches(&self,owner:SteamId,launch:u64,login:u64,language:&str,event:Id,object:Id,visit:u64)->bool {
        self.session.owner==owner && self.session.launch==launch && self.session.login==login
            && self.session.language==language && self.event==event && self.object==object
            && self.visit.wrapping_add(1)==visit
    }
    fn returning(&self,session:Option<FriendReaderSession>,scope:HomeOpenScope)->bool {
        self.child_seen && session==Some(self.session) && scope.tab==HomeTab::Friends
            && scope.account==Some((self.session.owner,self.session.launch))
            && self.visit.wrapping_add(2)==scope.visit
    }
    fn unique_object(&self,rows:&[HomeFriendActivityRow])->bool {
        let mut rows=rows.iter().filter(|row|row.focus_id==self.event);
        let Some(row)=rows.next() else{return false};
        if rows.next().is_some(){return false;}
        let mut objects=row.objects.iter().filter(|object|object.focus_id==self.object);
        objects.next().is_some_and(|object| matches!(object.target,
            HomeActivityTarget::Post | HomeActivityTarget::StatusThread)) && objects.next().is_none()
    }
    fn offset(&self,rect:Rect,clip:Rect,old:f32,scale:f32)->Option<f32> {
        if !self.gap.is_finite() || !old.is_finite() || !rect.is_finite() || !rect.is_positive()
            || !clip.is_finite() || !clip.is_positive() {return None;}
        let factor = if self.scale.is_finite() && self.scale > 0.0
            && scale.is_finite() && scale > 0.0 { scale / self.scale } else { 1.0 };
        let scaled = self.gap * factor;
        if !scaled.is_finite() { return None; }
        let gap=scaled.clamp(0.0,(clip.height()-rect.height()).max(0.0));
        let target=old+rect.top()-clip.top()-gap;
        target.is_finite().then_some(target.max(0.0))
    }
}

// Only the actual scoped friend reader may seal or revoke its exact
// return witness. A Home intent that failed to open cannot do so.
pub(in crate::bigpicture) fn observe_friend_reader(
    ctx:&egui::Context,owner:SteamId,launch:u64,login:u64,language:&str,
    event:Id,object:Id,visit:u64,valid:bool,
) {
    let id=friend_reader_origin_key(ctx);
    ctx.data_mut(|d| {
        let Some(mut origin)=d.get_temp::<FriendReaderOrigin>(id) else{return;};
        if !origin.child_matches(owner,launch,login,language,event,object,visit){return;}
        if valid {origin.child_seen=true;d.insert_temp(id,origin);}
        else {d.remove::<FriendReaderOrigin>(id);}
    });
}

#[allow(clippy::too_many_arguments)]
fn begin_home_open_frame(
    bp: &BigPicture, ui: &Ui, view: Rect, tab: HomeTab, account: Option<(SteamId, u64)>,
    scale: f32, alternate_input: bool, fresh_confirm: bool,
) {
    let scope = HomeOpenScope {
        visit: bp.page_focus_epoch, account, tab, view, scale, dpr: ui.ctx().pixels_per_point(),
    };
    let frame = ui.ctx().cumulative_frame_nr();
    let active = home_art_interaction_allowed(bp, ui) && ui.is_visible()
        && primitives::rect_is_finite(view) && view.is_positive();
    let manual = alternate_input || ui.input(|i| i.smooth_scroll_delta != egui::Vec2::ZERO);
    let state_id = home_open_state_id(ui);
    let session_id=friend_reader_session_key(ui.ctx());
    let origin_id=friend_reader_origin_key(ui.ctx());
    let real_pass=ui.ctx().current_pass_index()==0&&!ui.ctx().will_discard();
    ui.ctx().data_mut(|data| {
        data.get_temp_mut_or_default::<HomeOpenState>(state_id)
            .begin(scope, frame, active, manual, fresh_confirm);
        if real_pass && let Some(mut origin)=data.get_temp::<FriendReaderOrigin>(origin_id) {
            let current=data.get_temp::<FriendReaderSession>(session_id);
            let opening=origin.frame==frame && origin.visit==scope.visit
                && current==Some(origin.session) && scope.tab==HomeTab::Friends;
            let focus_ok = origin.arrived
                || bp.focus.current == Some(origin.object)
                || (!manual && bp.focus.last_dir.is_none() && bp.focus.current == Some(HomeTab::Friends.id()));
            if origin.returning(current,scope) && focus_ok {
                let first = *origin.first_back.get_or_insert(frame);
                if frame.saturating_sub(first) <= 120 {
                    origin.arrived=true;
                    data.insert_temp(origin_id,origin);
                } else {
                    data.remove::<FriendReaderOrigin>(origin_id);
                }
            } else if !opening {
                data.remove::<FriendReaderOrigin>(origin_id);
            }
        }
    });
}

struct HomeOpenHit {
    hit: Hit,
    open: bool,
    reveal_x: bool,
    native_tap: bool,
}

#[allow(clippy::too_many_arguments)]
fn home_open_item(
    bp: &mut BigPicture, ui: &Ui, id: Id, target: HomeOpenTarget, rect: Rect, clip: Rect,
    local_motion: bool, contact_in_progress: bool, fence_pointer: bool, native_tap: bool,
) -> HomeOpenHit {
    home_open_item_impl(bp, ui, id, target, rect, clip, local_motion, contact_in_progress, fence_pointer, native_tap, false)
}

#[allow(clippy::too_many_arguments)]
fn home_open_item_impl(
    bp: &mut BigPicture, ui: &Ui, id: Id, target: HomeOpenTarget, rect: Rect, clip: Rect,
    local_motion: bool, contact_in_progress: bool, fence_pointer: bool, native_tap: bool, stable_pointer: bool,
) -> HomeOpenHit {
    let state_id = home_open_state_id(ui);
    let frame = ui.ctx().cumulative_frame_nr();
    let clip = clip.intersect(ui.clip_rect());
    let visible = rect.intersect(clip);
    let geometry = primitives::rect_is_finite(rect) && rect.is_positive()
        && primitives::rect_is_finite(clip) && clip.is_positive();
    // Exact edge reveals can differ by a few float ULPs after layout/clamping.
    let full = geometry && clip.expand(0.005).contains_rect(rect);
    let controller = bp.focus.controller_press_on(id);
    let page_moving = {
        let page = bp.scroller("page");
        page.pos != page.target
    };
    let still = geometry && visible.is_positive() && !local_motion && !page_moving;
    let item = HomePresented { id, target, rect, clip };
    // A direction can still move focus via the existing host; never accept A
    // on that same frame or let it skip the destination's settled presentation.
    let (active, manual, fresh_confirm, stable) = ui.ctx().data_mut(|d| {
        let state = d.get_temp_mut_or_default::<HomeOpenState>(state_id);
        if state.frame != Some(frame) {
            return (false, true, false, false);
        }
        (state.active, state.manual, state.fresh_confirm, state.present(item, still))
    });
    let direction = bp.focus.last_dir.is_some();
    let pointer_busy = controller && ui.input(|i| i.pointer.primary_down()
        || i.pointer.primary_released()
        || i.events.iter().any(|event| matches!(event, egui::Event::Touch { .. })));
    if controller {
        bp.focus.take_press();
    }
    let pad = controller && fresh_confirm && active && !manual && !direction && !contact_in_progress && !pointer_busy;
    bp.steam_home_navigation.record_confirm(id, rect,
        active && ui.is_enabled() && ui.is_visible() && !manual && !direction
            && !contact_in_progress && full && still && stable);
    let reveal = pad && geometry && !full;
    let reveal_x = reveal && (rect.left() < clip.left() || rect.right() > clip.right());
    if reveal && (rect.top() < clip.top() || rect.bottom() > clip.bottom()) {
        let page = bp.scroller("page");
        let top = rect.top() - clip.top() + page.pos;
        // This frame is already laid out. Let the page's normal clamp/step reveal
        // the target for a later frame, not for the consumed press.
        page.reveal(top, top + rect.height(), clip.height(), 0.0);
        ui.ctx().request_repaint();
    }
    let pointer_allowed = active && !manual && !direction && still && !fence_pointer;
    if !pointer_allowed {
        ui.ctx().data_mut(|d| {
            let state = d.get_temp_mut_or_default::<HomeOpenState>(state_id);
            if state.pointer.is_some_and(|press| press.item.id == id) {
                state.pointer = None;
            }
        });
    }
    home_pane_observe_row(ui, id, rect, clip);
    let mut hit = bp.focus.item(ui, id, rect, if pointer_allowed { clip } else { Rect::NOTHING }, Place::Page);
    let genuine_touch = native_tap && active && !manual && !direction && still && stable;
    let pointer = pointer_allowed && home_open_pointer(ui, state_id, item, visible, hit.response.as_ref());
    let accept = (pad && full && still && stable) || (pointer && (!stable_pointer || stable)) || genuine_touch;
    let open = accept && ui.ctx().data_mut(|d| {
        let state = d.get_temp_mut_or_default::<HomeOpenState>(state_id);
        if state.opened {
            return false;
        }
        state.opened = true;
        state.pointer = None;
        true
    });
    hit.activated = open;
    HomeOpenHit { hit, open, reveal_x, native_tap: open && genuine_touch }
}

fn home_open_pointer(
    ui: &Ui, state_id: Id, item: HomePresented, visible: Rect, response: Option<&egui::Response>,
) -> bool {
    let Some(response) = response else { return false };
    let frame = ui.ctx().cumulative_frame_nr();
    let (saved, scale) = ui.ctx().data_mut(|d| {
        let state = d.get_temp_mut_or_default::<HomeOpenState>(state_id);
        (state.pointer, state.scope.map_or(1.0, |scope| scope.scale))
    });
    let unchanged = saved.filter(|press| press.item == item
        && (frame == press.last_frame || frame == press.last_frame.wrapping_add(1)));
    let (released, origin) = ui.input(|i| {
        let mut origin = unchanged.map(|press| press.origin);
        let mut saw_release = false;
        let mut invalid = false;
        for event in &i.raw.events {
            match event {
                egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed: true, .. } => {
                    invalid |= origin.is_some() || saw_release || !visible.contains(*pos);
                    origin = Some(*pos);
                }
                egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed: false, .. } => {
                    invalid |= saw_release || !visible.contains(*pos)
                        || origin.is_none_or(|start| (*pos - start).length_sq() >= home_touch_slop(scale).powi(2));
                    saw_release = true;
                }
                egui::Event::PointerMoved(pos) => {
                    invalid |= origin.is_some_and(|start| !visible.contains(*pos)
                        || (*pos - start).length_sq() >= home_touch_slop(scale).powi(2));
                }
                egui::Event::Touch { phase: egui::TouchPhase::Cancel, .. } => invalid = true,
                _ => {}
            }
        }
        let released = saw_release && i.pointer.primary_released();
        let valid = !invalid && i.pointer.interact_pos().is_some_and(|pos| visible.contains(pos))
            && (released || i.pointer.primary_down());
        (released, origin.filter(|_| valid))
    });
    // Response::clicked_by reads Context input. Never invoke it while
    // data_mut owns the same exclusive Context lock.
    let real = origin.is_some();
    let clicked = released && real && response.clicked_by(egui::PointerButton::Primary);
    let down_on = !released && real && response.is_pointer_button_down_on();
    ui.ctx().data_mut(|d| {
        let state = d.get_temp_mut_or_default::<HomeOpenState>(state_id);
        if released {
            if unchanged.is_some() {
                state.pointer = None;
            }
            clicked
        } else if down_on {
            state.pointer = origin.map(|origin| HomePointerPress { item, origin, last_frame: frame });
            false
        } else {
            if unchanged.is_some() {
                state.pointer = None;
            }
            false
        }
    })
}

fn home_touch_slop(scale: f32) -> f32 {
    8.0 * scale.max(0.5)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum RecentsAxis {
    Pending,
    Horizontal,
    Vertical,
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct RecentsContact(egui::TouchDeviceId, egui::TouchId);

#[derive(Clone, Copy, PartialEq)]
struct RecentsTouchScope {
    viewport: egui::ViewportId,
    visit: u64,
    account: Option<(SteamId, u64)>,
    tab: HomeTab,
    scale: f32,
    css: f32,
    pixels_per_point: f32,
    extent: (egui::Vec2, f32),
}

#[derive(Clone, Copy)]
struct RecentsPress {
    contact: RecentsContact,
    origin: Pos2,
    last: Pos2,
    card: Option<Id>,
    axis: RecentsAxis,
    sampled_at: f64,
    velocity_x: f32,
}

#[derive(Clone, Default)]
struct RecentsTouch {
    scope: Option<RecentsTouchScope>,
    frame: Option<u64>,
    press: Option<RecentsPress>,
    coast: Option<(f64, f32)>,
    block_click: bool,
}

#[derive(Default)]
struct RecentsTouchFrame {
    x: f32,
    y: f32,
    tap: Option<Id>,
    block_click: bool,
    hold_x: bool,
    repaint: bool,
}

impl RecentsTouch {
    #[allow(clippy::too_many_arguments)]
    fn observe(
        &mut self,
        scope: RecentsTouchScope,
        frame: u64,
        now: f64,
        enabled: bool,
        take_over: bool,
        reduced_motion: bool,
        rail: Rect,
        events: &[(RecentsContact, egui::TouchPhase, Pos2)],
        card_at: impl Fn(Pos2) -> Option<Id>,
    ) -> RecentsTouchFrame {
        if reduced_motion {
            self.coast = None;
        }
        if self.scope == Some(scope) && self.frame == Some(frame) && enabled && !take_over {
            return RecentsTouchFrame {
                block_click: self.block_click || !events.is_empty(),
                hold_x: self.press.is_some_and(|press| press.axis != RecentsAxis::Vertical),
                ..Default::default()
            };
        }
        let stale = self.scope.is_some_and(|old| old != scope)
            || self.frame.is_some_and(|last| frame != last.wrapping_add(1));
        self.scope = Some(scope);
        self.frame = Some(frame);
        self.block_click = self.press.is_some() || !events.is_empty();
        if stale || !enabled || take_over || !now.is_finite() {
            self.press = None;
            self.coast = None;
        }
        let mut result = RecentsTouchFrame { block_click: self.block_click, ..Default::default() };
        if !enabled || take_over || !now.is_finite() {
            return result;
        }
        if let Some(press) = &mut self.press
            && press.card.is_some() && press.card != card_at(press.origin)
        {
            // A contact remains usable for scrolling, not for opening a card
            // that moved, was clipped differently, or was rebound under it.
            press.card = None;
        }
        let mut new_coast = false;
        let mut began = false;
        for &(contact, phase, point) in events {
            use egui::TouchPhase::{Cancel, End, Move, Start};
            match phase {
                Start => {
                    self.coast = None;
                    // One contact can own this frame; never let a second finger
                    // take over from a contact released later in the same pass.
                    if !began && self.press.is_none() && result.tap.is_none() && rail.is_positive()
                        && point.x.is_finite() && point.y.is_finite() && rail.contains(point)
                    {
                        began = true;
                        self.press = Some(RecentsPress {
                            contact, origin: point, last: point, card: card_at(point),
                            axis: RecentsAxis::Pending, sampled_at: now, velocity_x: 0.0,
                        });
                    }
                }
                Move | End | Cancel => {
                    let Some(press) = self.press.as_mut().filter(|press| press.contact == contact)
                        else { continue; };
                    began = true;
                    if phase == Cancel || !point.x.is_finite() || !point.y.is_finite() {
                        self.press = None;
                        continue;
                    }
                    let travel = point - press.origin;
                    let was_pending = press.axis == RecentsAxis::Pending;
                    if was_pending && travel.length_sq() >= home_touch_slop(scope.scale).powi(2) {
                        // The first decisive motion owns the axis, including a later reversal.
                        press.axis = if travel.x.abs() > travel.y.abs() { RecentsAxis::Horizontal }
                            else { RecentsAxis::Vertical };
                    }
                    let delta = if was_pending { -travel } else { press.last - point };
                    match press.axis {
                        RecentsAxis::Horizontal => {
                            result.x += delta.x;
                            let dt = (now - press.sampled_at) as f32;
                            if dt < 0.0 || dt > 0.08 {
                                press.velocity_x = 0.0;
                            } else if delta.x != 0.0 && dt >= 0.001 {
                                press.velocity_x = (delta.x / dt)
                                    .clamp(-2200.0 * scope.scale, 2200.0 * scope.scale);
                            } else if delta.x != 0.0
                                && delta.x.signum() != press.velocity_x.signum()
                            {
                                press.velocity_x = 0.0;
                            }
                        }
                        RecentsAxis::Vertical => result.y += delta.y,
                        RecentsAxis::Pending => {}
                    }
                    // A release with no travel must not refresh a stale flick sample.
                    if point != press.last {
                        press.last = point;
                        press.sampled_at = now;
                    }
                    if phase == End {
                        if press.axis == RecentsAxis::Pending && rail.contains(point)
                            && press.card.is_some() && press.card == card_at(point)
                        {
                            result.tap = press.card;
                        } else if press.axis == RecentsAxis::Horizontal && !reduced_motion
                            && now - press.sampled_at <= 0.08
                            && press.velocity_x.abs() >= 12.0 * scope.scale
                        {
                            self.coast = Some((now, press.velocity_x));
                            new_coast = true;
                        }
                        self.press = None;
                    }
                }
            }
        }
        if let Some((last, velocity)) = self.coast {
            let dt = (now - last) as f32;
            if !new_coast && dt > 0.0 && dt <= 0.25 {
                // Integrate v(t)=v0*e^(-10t), using actual elapsed seconds rather than frames.
                let decay = (-10.0 * dt).exp();
                result.x += velocity * (1.0 - decay) / 10.0;
                self.coast = (velocity.abs() * decay >= 12.0 * scope.scale)
                    .then_some((now, velocity * decay));
            } else if !new_coast && !(0.0..=0.25).contains(&dt) {
                self.coast = None;
            }
        }
        result.hold_x = self.press.is_some_and(|press| press.axis != RecentsAxis::Vertical);
        result.repaint = self.coast.is_some();
        result
    }
}

fn recents_touch_id() -> Id {
    Id::unique("steam-home-carousel-touch")
}

// Preserve ordinary rail reveal and drag, but an asynchronous story must
// have been visible in the same settled geometry before its press can open.
fn witnessed_news_story(
    bp: &BigPicture, ui: &Ui, id: Id, rect: Rect, clip: Rect, settled: bool,
) -> bool {
    let frame = ui.ctx().cumulative_frame_nr();
    let clip = clip.intersect(ui.clip_rect());
    let still = settled && ui.is_enabled() && ui.is_visible()
        && ui.ctx().current_pass_index() == 0 && !ui.ctx().will_discard()
        && rect.is_finite() && clip.is_finite() && rect.intersect(clip).is_positive();
    let controller = bp.focus.controller_press_on(id);
    let direction = bp.focus.last_dir.is_some();
    let key = home_open_state_id(ui);
    ui.ctx().data_mut(|d| {
        let state = d.get_temp_mut_or_default::<HomeOpenState>(key);
        if state.frame != Some(frame) {
            return false;
        }
        let previous = state.present(HomePresented { id, target: HomeOpenTarget::NewsStory, rect, clip }, still);
        previous && !direction && (!controller || state.fresh_confirm)
    })
}

#[allow(clippy::too_many_arguments)]
fn paint_news_status(
    bp: &mut BigPicture, ui: &Ui, left: f32, top: f32, width: f32, clip: Rect,
    phase: HomeNewsPhase, live: Option<&HomeNewsLive>, scale: f32,
) -> f32 {
    let Some(label) = phase.label() else { return 0.0; };
    let s = scale.max(0.5);
    let p = ui.painter().with_clip_rect(clip);
    let retry = live.filter(|v| phase == HomeNewsPhase::Failed && home_news_retry_available(v));
    let beside = retry.is_some() && width >= 360.0 * s;
    let button_w = width.min(150.0 * s);
    let label_w = if beside { width - button_w - 12.0 * s } else { width };
    let mut job = egui::text::LayoutJob::simple(
        label.to_owned(), w::font(16.0 * s), SpPalette::LABEL_SUBTEXT, (label_w - 8.0 * s).max(1.0),
    );
    job.wrap.break_anywhere = true;
    let label = p.layout_job(job);
    let label_h = (label.size().y + 12.0 * s).max(48.0 * s);
    p.galley(pos2(left + 4.0 * s, top + (label_h - label.size().y) * 0.5), label, SpPalette::LABEL_SUBTEXT);
    let Some(live) = retry else { return label_h; };
    let button_top = if beside { top } else { top + label_h };
    let button_left = if beside { left + width - button_w } else { left };
    let button = Rect::from_min_size(pos2(button_left, button_top), vec2(button_w, 48.0 * s));
    let (dragged, _) = news_gesture(ui, "retry", button.intersect(clip), s);
    let retry = home_open_item(bp, ui, home_news_retry_id(live), HomeOpenTarget::NewsRetry,
        button, clip, dragged, dragged, dragged, false);
    p.rect_filled(button, primitives::corner_radius(SpMetrics::RADIUS_SM * s),
        if retry.hit.focused { SpPalette::GREYNEUTRAL_7 } else { SpPalette::GREYNEUTRAL_6 });
    paint::line(&p, button.center(), Align2::CENTER_CENTER, t!("Retry"),
        w::font(16.0 * s), SpPalette::FIELD_LABEL, button.width());
    if retry.open {
        ui.ctx().data_mut(|d| d.insert_temp(home_news_retry_request_id(), true));
    }
    if beside { label_h } else { label_h + button.height() }
}

const NEWS_UPDATES: &str = "home-news-updates";
const NEWS_POPULAR: &str = "home-news-popular";
const NEWS_SPECIALS: &str = "home-news-specials";

pub(crate) fn retire_play_next_contacts(ui: &Ui) {
    let pointer = HomeRailInput::pointer_id(ui, HOME_PLAY_NEXT_RAIL);
    let frame = ui.ctx().cumulative_frame_nr();
    ui.ctx().data_mut(|data| {
        data.remove::<(Id, u64)>(pointer);
        data.remove::<NewsGesture>(Id::unique(("bp-home-news-gesture", HOME_PLAY_NEXT_RAIL)));
        data.insert_temp(pointer.with("retired"), frame);
    });
}

fn play_next_contacts_retired(ui: &Ui) -> bool {
    let pointer = HomeRailInput::pointer_id(ui, HOME_PLAY_NEXT_RAIL);
    let frame = ui.ctx().cumulative_frame_nr();
    ui.ctx().data(|data| data.get_temp::<u64>(pointer.with("retired")) == Some(frame))
}

pub(crate) fn retire_store_recommendation_contacts(ui: &Ui) {
    for key in [HOME_STORE_RECS_RAIL, NEWS_POPULAR] {
        let id = HomeRailInput::pointer_id(ui, key);
        ui.ctx().data_mut(|data| data.remove::<(Id, u64)>(id));
    }
}

impl HomeModel {
    fn play_next_cards(&self) -> impl Iterator<Item = &HomeRecommendedCard> {
        self.recommended.iter()
            .filter(|card| self.active_tab == HomeTab::Recommended && card.owned_play_next)
    }

    pub(crate) fn play_next_focus_ids(&self) -> impl Iterator<Item = Id> + '_ {
        self.play_next_cards().map(|card| home_recommendation_id(card.app_id, true))
    }

    pub(crate) fn has_play_next_card(&self, id: AppId) -> bool {
        self.play_next_cards().any(|card| card.app_id == id)
    }

    fn store_cards(&self) -> impl Iterator<Item = &HomeRecommendedCard> {
        let (cards, store_only) = match self.active_tab {
            HomeTab::WhatsNew => (self.popular.as_slice(), false),
            HomeTab::Recommended => (self.recommended.as_slice(), true),
            _ => (&[][..], false),
        };
        cards.iter().filter(move |card| !store_only || !card.owned_play_next)
    }

    pub(crate) fn has_store_recommendation(&self, id: AppId, owned: bool) -> bool {
        self.store_cards().any(|card| card.app_id == id && card.owned_play_next == owned)
    }

    pub(crate) fn same_store_recommendation_order(&self, other: &Self) -> bool {
        let identities = |card: &HomeRecommendedCard| (card.app_id, card.owned_play_next);
        self.active_tab == other.active_tab
            && self.store_cards().map(identities).eq(other.store_cards().map(identities))
    }

    pub(crate) fn store_recommendation_focus(&self, id: Id) -> bool {
        self.store_cards().any(|card| match self.active_tab {
            HomeTab::WhatsNew => Id::unique((NEWS_POPULAR, card.app_id)) == id,
            HomeTab::Recommended => home_recommendation_id(card.app_id, false) == id,
            _ => false,
        })
    }

    fn news_continuations(&self) -> impl Iterator<Item=(&'static str, &[HomeRecommendedCard], bool)> {
        [(NEWS_UPDATES, self.updates.as_slice(), false), (NEWS_POPULAR, self.popular.as_slice(), true), (NEWS_SPECIALS, self.specials.cards(), true)]
            .into_iter().filter(move |(_, cards, _)| self.active_tab == HomeTab::WhatsNew && !cards.is_empty())
    }
    fn news_feed_focus(&self, id: Id) -> bool {
        id == HomeTab::WhatsNew.id() || id == news_store_id()
            || self.news.iter().any(|n| id == news_card_id(None, n))
            || self.updates.iter().any(|c| id == Id::unique((NEWS_UPDATES, c.app_id)))
            || self.popular.iter().any(|c| id == Id::unique((NEWS_POPULAR, c.app_id)))
            || self.specials.cards().iter().any(|c| id == Id::unique((NEWS_SPECIALS, c.app_id)))
    }
    pub(crate) fn friends_panel_focus(&self, id: Id) -> bool {
        (matches!(&self.friend_activity, HomeFriendActivity::Ready(_) | HomeFriendActivity::Unavailable)
            && self.friend_owner.is_some_and(|owner| id == Id::unique(("steam-home-refresh-activity", owner, i18n::language().steam_name()))))
            || self.friends.iter().any(|friend| id == home_friend_row_id(friend))
            || home_playing_member_focus(&self.friends, id)
            || self.friend_favorites.iter().any(|favorite| id == favorite.id())
            || matches!(&self.friend_activity, HomeFriendActivity::Ready(rows)
                if rows.iter().any(|row| row.focus_id == id || row.objects.iter().any(|object| object.target.openable() && object.focus_id == id)))
    }
    fn lower_pane_focus(&self, id: Id) -> bool {
        HomeTab::ALL.iter().any(|tab| id == tab.id())
            || self.news_feed_focus(id)
            || self.friends_panel_focus(id)
            || (self.active_tab == HomeTab::Recommended && id == discovery_queue_entry_id())
            || self.recommended.iter().any(|r| id == home_recommendation_id(r.app_id, r.owned_play_next))
    }
    /// Options are for a live library game, not a soundtrack or a store-only card.
    fn focused_options_target(&self, focused: Option<Id>) -> Option<(Id, AppId)> {
        let id = focused?;
        self.carousel
            .iter()
            .find(|c| c.focus_id == id && c.options_available && !c.soundtrack && c.app_id != 0)
            .map(|c| (c.focus_id, c.app_id))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum HomeFooter {
    Carousel { options: bool },
    LowerTabs,
    CarouselWithoutSelect { options: bool },
    LowerTabsWithoutSelect,
}

/// Per-frame link between the real Home focus items and the single chrome footer.
#[derive(Default)]
pub(crate) struct HomeNavigation {
    pub(crate) first_focus: Option<Id>,
    lower_top: Option<f32>,
    news_anchor: Option<f32>,
    options: Option<(Id, AppId)>,
    news_options: Option<Id>,
    // Action witnesses come from the actual registered controls, not from the
    // number of feed entries or a focus ID left behind by a previous body.
    confirm_pass: Option<(u64, egui::ViewportId, u64)>,
    confirm_targets: Vec<(Id, Rect, bool)>,
}

impl HomeNavigation {
    fn confirm_stamp(ctx: &egui::Context) -> (u64, egui::ViewportId, u64) {
        (super::super::focus::input_context_id(ctx), ctx.viewport_id(), ctx.cumulative_pass_nr())
    }

    fn record_confirm(&mut self, id: Id, rect: Rect, selectable: bool) {
        self.confirm_targets.push((id, rect, selectable));
    }

    // These shared painters own their actual action registration outside Home.
    // Require the exact supported action ID and a complete enabled current
    // focus registration; passive draft-reading stops never have that proof.
    fn record_shared_control(&mut self, focus: &Focus, ctx: &egui::Context, expected: impl FnOnce(Id) -> bool) {
        if let Some(id) = focus.reader_visible_focus(ctx)
            && expected(id)
            && let Some((rect, Place::Page)) = focus.focused()
        {
            self.record_confirm(id, rect, true);
        }
    }

    fn confirmed_body_target(&self, id: Id, rect: Rect) -> bool {
        let mut matches = self.confirm_targets.iter().filter(|(target, _, _)| *target == id);
        matches.next().is_some_and(|(_, registered, selectable)| *selectable && *registered == rect)
            && matches.next().is_none()
    }

    pub(crate) fn confirm_target(&self, focus: &Focus, ctx: &egui::Context) -> Option<Id> {
        if self.confirm_pass != Some(Self::confirm_stamp(ctx))
            || ctx.will_discard() {
            return None;
        }
        let id = focus.current?;
        let (rect, place) = focus.focused()?;
        if !rect.is_finite() || !rect.is_positive() { return None; }
        // The top-bar and the tab renderer own these ordinary registered
        // controls. Other Home body rows must have a route-specific witness.
        let ordinary = place == Place::Bar || HomeTab::ALL.iter().any(|tab| tab.id() == id);
        (if ordinary { focus.reader_visible_focus(ctx) == Some(id) }
            else { self.confirmed_body_target(id, rect) }).then_some(id)
    }

    pub(crate) fn footer_with_select(&self, focus: &Focus, ctx: &egui::Context) -> HomeFooter {
        let layout = self.footer(focus);
        if self.confirm_target(focus, ctx).is_some() { return layout; }
        match layout {
            HomeFooter::Carousel { options } => HomeFooter::CarouselWithoutSelect { options },
            HomeFooter::LowerTabs => HomeFooter::LowerTabsWithoutSelect,
            layout => layout,
        }
    }

    /// Keep the tab and the real store entry together during keyboard/pad navigation.
    /// Pointer or wheel navigation still uses the ordinary page scroller.
    pub(crate) fn news_reveal(&self, focus: &Focus) -> Option<f32> {
        self.news_anchor.filter(|_| !focus.by_pointer && focus.current.is_some_and(|id|
            id == HomeTab::WhatsNew.id() || id == news_store_id()))
    }
    pub(crate) fn footer(&self, focus: &Focus) -> HomeFooter {
        if self.news_options.is_some_and(|id| focus.current == Some(id)) {
            return HomeFooter::Carousel { options: true };
        }
        if self.lower_top.is_some_and(|top| {
            focus.focused().is_some_and(|(rect, place)| place == Place::Page && rect.center().y >= top)
        }) {
            HomeFooter::LowerTabs
        } else {
            HomeFooter::Carousel {
                options: self.options.is_some_and(|(id, _)| focus.current == Some(id)),
            }
        }
    }
}

#[cfg(test)]
#[test]
fn m56u_home_footer_admits_only_current_registered_action() {
    let ctx = egui::Context::default();
    let mut textures = crate::test_textures::FrameTextures::default();
    let view = Rect::from_min_size(Pos2::ZERO, vec2(480.0, 300.0));
    let body = Rect::from_min_max(pos2(0.0, 45.0), pos2(480.0, 280.0));
    let item = Rect::from_min_size(pos2(30.0, 80.0), vec2(200.0, 55.0));
    let old = Id::unique("synthetic-old-home-action");
    let replacement = Id::unique("synthetic-new-home-action");
    let tab = HomeTab::Friends.id();
    let header = Id::unique("synthetic-header-action");
    let mut focus = Focus::default();
    let mut nav = HomeNavigation::default();
    // The same long activity card paint registers only its real author band.
    let tall = Rect::from_min_size(item.min, vec2(item.width(), 600.0));
    let author = friend_activity_action_rect(tall, body, 42.0, 1.0);
    assert!(body.contains_rect(author) && author.height() < tall.height());
    for (id, registered, place, selectable, duplicate, active, expected) in [
        (None, None, Place::Page, false, false, true, None),
        (Some(old), Some(item), Place::Page, false, false, true, None),
        (Some(old), Some(item), Place::Page, true, false, true, Some(old)),
        (Some(old), Some(item), Place::Page, true, true, true, None),
        (Some(replacement), Some(item), Place::Page, false, false, true, None),
        (Some(replacement), Some(author), Place::Page, true, false, true, Some(replacement)),
        (Some(replacement), Some(author), Place::Page, true, false, false, None),
        (Some(tab), Some(item), Place::Page, false, false, true, Some(tab)),
        (Some(header), Some(item), Place::Bar, false, false, true, Some(header)),
        (Some(replacement), None, Place::Page, true, false, true, None),
        (Some(replacement), Some(item), Place::Page, true, false, true, Some(replacement)),
    ] {
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(view), focused: true,
            ..Default::default() }, |ui| {
            focus.current = id;
            focus.begin(ui, None, false);
            nav = HomeNavigation {
                lower_top: Some(body.top()),
                confirm_pass: active.then(|| HomeNavigation::confirm_stamp(&ctx)),
                ..Default::default()
            };
            if let (Some(id), Some(rect)) = (id, registered) {
                let _ = focus.item(ui, id, rect, body, place);
                nav.record_confirm(id, rect, selectable);
                if duplicate { nav.record_confirm(id, rect, selectable); }
            } else if let Some(id) = id {
                // Witness without a current registered focus is not authority.
                nav.record_confirm(id, item, selectable);
            }
            assert_eq!(nav.confirm_target(&focus, &ctx), expected);
            // Shared action rows must be fully visible; passive read rows or a
            // mismatched action ID cannot become a footer target.
            let mut shared = HomeNavigation {
                confirm_pass: Some(HomeNavigation::confirm_stamp(&ctx)), ..Default::default()
            };
            shared.record_shared_control(&focus, &ctx, |candidate| candidate == replacement);
            assert_eq!(shared.confirmed_body_target(replacement, registered.unwrap_or(item)),
                id == Some(replacement) && registered.is_some());
            let layout = nav.footer_with_select(&focus, &ctx);
            assert_eq!(matches!(layout, HomeFooter::Carousel {..} | HomeFooter::LowerTabs),
                expected.is_some());
        });
        textures.finish(&mut out);
        assert!(nav.confirm_target(&focus, &ctx).is_none(), "completed paint expires");
    }
}


/// Pure user intent returned by [`draw`] and executed by `screens::apply_home_action`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum HomeAction {
    OpenGame(AppId),
    OpenPlayNext(AppId),
    OpenOptions(AppId),
    OpenLibrary,
    OpenStore,
    SelectTab(HomeTab),
    OpenNews(AppId, usize),
    RefreshFriendActivity(SteamId, &'static str),
    OpenFriend(SteamId),
    OpenActivityObject(Option<SteamId>, Id, Id),
    OpenStoreApp(AppId),
    OpenStoreRecommendation(AppId, bool),
    OpenSpecial(AppId),
    OpenDiscoveryQueue,
    RetryStoreRecommendations(HomeRecsRetry),
}

// Home has account-derived content even outside Friends. The shared paint
// transition can transform the live switch-frame body but never retains its
// viewer-scoped ink. The handoff window and live incoming phase stay independent.
fn home_lower_motion_switch(tab: HomeTab, action: Option<HomeAction>, lb: bool, rb: bool) -> Option<(u32, f32)> {
    let Some(HomeAction::SelectTab(to)) = action else { return None; };
    (to != tab).then(|| (to.index() as u32,
        super::content_transition::direction(tab.index(), to.index(), HomeTab::ALL.len(), lb, rb)))
}

#[cfg(test)]
#[test]
fn home_lower_motion_only_real_tab_switch_and_direction() {
    let first = HomeTab::ALL[0];
    let last = HomeTab::ALL[HomeTab::ALL.len()-1];
    assert_eq!(home_lower_motion_switch(first, Some(HomeAction::SelectTab(first)), false, false), None);
    assert_eq!(home_lower_motion_switch(first, Some(HomeAction::OpenLibrary), false, false), None);
    assert_eq!(home_lower_motion_switch(first, Some(HomeAction::SelectTab(last)), true, false), Some((last.index() as u32, -1.0)));
    assert_eq!(home_lower_motion_switch(last, Some(HomeAction::SelectTab(first)), false, true), Some((first.index() as u32, 1.0)));
}

// ---------- Pure Carousel Layout Calculator (headlessly unit-testable) ----------

fn home_lower_panel_top(tab_bottom: f32, s: f32, has_recents: bool) -> f32 {
    let panel_gap = if has_recents { 20.0 } else { 14.0 };
    tab_bottom + 4.0 * s + (1.0 * s).max(1.0) + panel_gap * s
}

/// Dynamic Home Top Bar opacity (`0.0` at scroll top -> `DEFAULT_HEADER_BG_OPACITY` at `>= 140px * s`).
pub(crate) fn home_header_bg_opacity(scroll_y: f32, scale: f32) -> f32 {
    if !scroll_y.is_finite() {
        return if scroll_y.is_infinite() && scroll_y.is_sign_positive() {
            DEFAULT_HEADER_BG_OPACITY
        } else {
            0.0
        };
    }
    let s = primitives::sanitize_scale(scale);
    let threshold = (HEADER_FADE_SCROLL_PX * s).max(1.0);
    (scroll_y.max(0.0) / threshold).clamp(0.0, 1.0) * DEFAULT_HEADER_BG_OPACITY
}

/// The featured and portrait slots are presentations, not different controls. The game ID
/// also keys the host's saved focus across details, downloads and in-game visits.
pub(crate) fn recent_game_focus_id(app: AppId) -> Id {
    Id::unique(("bp-recent", app))
}

/// Canonical focus ID for the tail `GoToLibrary` tile.
pub(crate) fn go_to_library_id() -> Id {
    Id::unique("bp-steam-home-go-to-library")
}

// ---------- Authoritative SteamOS Home Renderer ----------

struct HomeDrawInput {
    view: Rect,
    top: f32,
    scale: f32,
    now: f64,
    lb: bool,
    rb: bool,
    start: bool,
    glyph_family: GlyphFamily,
    reduced_motion: bool,
    odin_recents: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum HomeBackdropStyle {
    Off,
    Suspended,
    Live,
}

#[derive(Clone, Copy)]
enum HomeCaptionStyle {
    Legacy,
    Odin,
    OdinCalibrated,
    OdinFeatured(Rect),
    OdinPortrait(Rect),
    OdinCalibratedFeatured(Rect),
    OdinCalibratedPortrait(Rect),
}

#[derive(Clone, Copy)]
enum HomeCapsuleArt {
    Featured,
    CalibratedFeatured,
    Portrait,
    OdinPortrait,
}

fn home_capsule_art(featured: bool, odin_resting: bool, calibrated: bool) -> HomeCapsuleArt {
    if featured && calibrated {
        HomeCapsuleArt::CalibratedFeatured
    } else if featured {
        HomeCapsuleArt::Featured
    } else if odin_resting {
        HomeCapsuleArt::OdinPortrait
    } else {
        HomeCapsuleArt::Portrait
    }
}

fn gamepad_recents_enabled(
    view: Rect, pixels_per_point: f32, odin_session: bool, pad_mode: bool, covered: bool,
    interface_high_contrast: impl FnOnce() -> bool,
) -> bool {
    // The carousel fits its cards to the logical viewport. Device identity
    // and framebuffer pixels do not change spacing or keyboard hit geometry.
    odin_session && pad_mode && !covered && primitives::rect_is_finite(view)
        && pixels_per_point.is_finite() && pixels_per_point > 0.0
        && !interface_high_contrast()
}

fn show_recents_heading(odin_recents: bool, ready: bool, scroll: f32) -> bool {
    // Use the ordinary populated gamepad reference at the top of Home.
    // Keep the heading during startup and when the user scrolls into the
    // section; the official restart capture also has a heading.
    !odin_recents || !ready || !scroll.is_finite() || scroll > 1.0
}

// Conservative glow/shadow extent matches the carousel's own 60-CSS
// retention margin, with full card zoom included. Clip both axes.
fn home_card_glow_duration(rect: Rect, clip: Rect, scale: f32, visible: bool, reduced: bool) -> f32 {
    let extent=primitives::sp_capsule_card_rect(rect,1.0,false).expand(60.0*scale);
    if reduced || !visible || !extent.intersect(clip).is_positive() { 0.0 }
    else { SpMotion::CAROUSEL_GLOW_SECS }
}

#[cfg(test)]
#[test]
fn w52_hidden_carousel_glow_snaps_but_visible_halo_keeps_duration() {
    let viewport=Rect::from_min_size(pos2(0.0,0.0),vec2(960.0,540.0));
    let card=|x,y|Rect::from_min_size(pos2(x,y),vec2(120.0,180.0));
    assert_eq!(home_card_glow_duration(card(10.,100.),viewport,1.,true,false),SpMotion::CAROUSEL_GLOW_SECS);
    assert_eq!(home_card_glow_duration(card(970.,100.),viewport,1.,true,false),SpMotion::CAROUSEL_GLOW_SECS,
        "the visible halo can cross the clip before the card");
    assert_eq!(home_card_glow_duration(card(10.,650.),viewport,1.,true,false),0.0);
    assert_eq!(home_card_glow_duration(card(-220.,100.),viewport,1.,true,false),0.0);
    assert_eq!(home_card_glow_duration(card(10.,100.),viewport,1.,false,false),0.0);
    assert_eq!(home_card_glow_duration(card(10.,100.),viewport,1.,true,true),0.0);
}

// Independent delayed caption track; never tied to image or Hero loading.
#[derive(Clone, Copy)]
struct HomeLabelMotion {
    page_epoch: u64,
    focus: Option<Id>,
    started: Option<f64>,
}

impl HomeLabelMotion {
    fn sample_owned(&mut self, page_epoch: u64, focus: Option<Id>, now: f64,
        input_owner: bool, visible_existing: bool) -> (f32, Option<std::time::Duration>)
    {
        // Ordinary drawers disable Home input but still paint its current
        // backdrop/label. Only an already-running exact label may continue;
        // never start or retarget a caption from a covered input source.
        let continue_same = visible_existing && self.page_epoch == page_epoch
            && self.focus == focus && self.started.is_some();
        self.sample(page_epoch, focus, now, input_owner || continue_same)
    }

    fn sample(&mut self, page_epoch: u64, focus: Option<Id>, now: f64, moving: bool)
        -> (f32, Option<std::time::Duration>)
    {
        let changed = self.focus != focus;
        if self.page_epoch != page_epoch || !moving || focus.is_none() || !now.is_finite() {
            *self = Self { page_epoch, focus, started: None };
        } else if changed {
            self.focus = focus;
            self.started = Some(now);
        }
        let Some(started) = self.started else {
            return (if focus.is_some() { 1.0 } else { 0.0 }, None);
        };
        let elapsed = now - started;
        const DELAY: f64 = SpMotion::CAROUSEL_LABEL_DELAY_SECS as f64;
        const DURATION: f64 = 0.500;
        if elapsed < 0.0 || elapsed >= DELAY + DURATION {
            self.started = None;
            return (1.0, None);
        }
        if elapsed < DELAY {
            return (0.0, Some(std::time::Duration::from_secs_f64(DELAY - elapsed)));
        }
        let (phase,wake)=super::super::frame_pacer::visible_motion_sample(
            elapsed - DELAY,DURATION,std::time::Duration::from_nanos(33_333_333),true);
        (super::super::ui_motion::cubic_bezier_steam_focus(phase),wake)
    }
}

// The host reconciles default focus after Home has finished painting. Keep
// that first presentation separate from a user retarget, including when an
// empty model was drawn first. This token never assigns a focus or an action.
#[derive(Clone, Copy)]
struct HomeCaptionTrack {
    visit: (u64, u64, Option<(SteamId, u64)>),
    awaiting_first: bool,
    motion: HomeLabelMotion,
}

#[allow(clippy::too_many_arguments)]
fn sample_presented_caption(ctx: &egui::Context, visit: (u64, u64, Option<(SteamId, u64)>),
    focus: Option<Id>, visible: bool, default_card: bool, quiet: bool, now: f64,
    moving: bool, visible_existing: bool) -> (f32, Option<std::time::Duration>) {
    let key = Id::unique(("steam-home-carousel-caption-motion", ctx.viewport_id()));
    ctx.data_mut(|data| {
        let mut track = data.get_temp::<HomeCaptionTrack>(key).filter(|t| t.visit == visit)
            .unwrap_or(HomeCaptionTrack { visit, awaiting_first: true,
                motion: HomeLabelMotion { page_epoch: visit.1, focus, started: None } });
        if track.awaiting_first && quiet && default_card && visible && moving {
            track.motion.focus = focus;
            track.motion.started = None;
        }
        if (visible && focus.is_some()) || !quiet { track.awaiting_first = false; }
        let sample = track.motion.sample_owned(visit.1, focus, now, moving, visible_existing);
        data.insert_temp(key, track);
        sample
    })
}

#[cfg(test)]
mod carousel_label_motion_tests {
    use super::*;

    #[test]
    fn w52_same_visible_caption_finishes_under_ordinary_drawer_without_retarget() {
        let a=Id::new("a"); let b=Id::new("b"); let c=Id::new("c");
        let mut m=HomeLabelMotion { page_epoch:1,focus:Some(a),started:None };
        assert_eq!(m.sample_owned(1,Some(b),1.0,true,false).0,0.0);
        let (alpha,next)=m.sample_owned(1,Some(b),1.30,false,true);
        assert!(alpha>0.0 && alpha<1.0 && next.is_some());
        assert_eq!(m.sample_owned(1,Some(b),1.641,false,true),(1.0,None));
        assert_eq!(m.sample_owned(1,Some(c),2.0,false,true),(1.0,None));
        assert_eq!(m.sample_owned(1,Some(a),3.0,true,false).0,0.0);
        assert_eq!(m.sample_owned(1,Some(a),3.2,false,false),(1.0,None));
        assert_eq!(m.sample_owned(1,Some(a),3.3,false,true),(1.0,None));
    }

    #[test]
    fn delayed_caption_is_bounded_and_retargets_without_background_frames() {
        let a = Id::new("a");
        let b = Id::new("b");
        let mut m = HomeLabelMotion { page_epoch: 1, focus: Some(a), started: None };
        assert_eq!(m.sample(1, Some(a), 0.0, true), (1.0, None));
        let (alpha, next) = m.sample(1, Some(b), 1.0, true);
        assert_eq!(alpha, 0.0);
        assert!((next.unwrap().as_secs_f64() - 0.14).abs() < 1e-6);
        assert_eq!(m.sample(1, Some(b), 1.139, true).0, 0.0);
        let (alpha, next) = m.sample(1, Some(b), 1.39, true);
        assert!((alpha - super::super::super::ui_motion::cubic_bezier_steam_focus(0.5)).abs() < 1e-5);
        assert!(next.is_some());
        assert_eq!(m.sample(1, Some(b), 1.641, true), (1.0, None));
        assert_eq!(m.sample(1, Some(a), 2.0, true).0, 0.0);
        assert_eq!(m.sample(1, Some(a), 2.1, false), (1.0, None));
        assert_eq!(m.sample(1, Some(a), 2.2, true), (1.0, None));
        assert_eq!(m.sample(1, None, 2.3, true), (0.0, None));
        assert_eq!(m.sample(1, Some(b), 2.4, true).0, 0.0);
        assert_eq!(m.sample(2, Some(b), 2.5, true), (1.0, None));
    }
}

// Ordinary side drawers pause page input, but do not replace its visual scene.
fn home_covered(bp: &BigPicture) -> bool {
    bp.in_game() || bp.osk_open() || bp.library_filter_drawer.is_some()
        || bp.cloud_conflict.is_open() || bp.activate_product.is_open() || bp.pin_modal_open()
        || bp.game_gear_menu.is_some()
}

fn home_under_drawer(bp: &BigPicture) -> bool {
    !home_covered(bp) && !bp.launch_dialog && bp.shortcut_picker.is_none()
        && (bp.menu.is_some() || bp.quick_access.is_some())
}

fn home_visuals_enabled(bp: &BigPicture, ui: &Ui) -> bool {
    ui.is_enabled() || home_under_drawer(bp)
}

fn home_news_visuals_enabled(bp: &BigPicture, ui: &Ui) -> bool {
    home_visuals_enabled(bp, ui) && (ui.opacity() >= 0.99 || home_under_drawer(bp))
}

/// Card-focus-owned updates are distinct from passive background painting.
/// A covering drawer or lost native focus may preserve already-loaded art,
/// but must not retarget the Hero or speculatively fetch adjacent capsules.
fn home_art_interaction_allowed(bp: &BigPicture, ui: &Ui) -> bool {
    ui.is_enabled() && ui.opacity() >= 0.99
        && !home_covered(bp) && !home_under_drawer(bp) && !bp.launch_dialog
        && bp.shortcut_picker.is_none() && super::super::handoff::focused(ui.ctx())
}

/// Authoritative SteamOS Game Mode Home Screen renderer invoked from `screens::home()`
/// when `bp.is_steam_skin()`. Returns `(total_content_height, Option<HomeAction>)`.
pub(crate) fn draw(
    bp: &mut BigPicture,
    ui: &mut Ui,
    f: &mut Frame<'_>,
    top: f32,
    model: &HomeModel,
    recs_notice: HomeRecsNotice,
) -> (f32, Option<HomeAction>) {
    let pad_mode = bp.effective_pad_mode(f.app.prefs.bigpicture_hints);
    let glyph_family = bp.active_glyph_family(pad_mode);
    let reduced_motion =
        f.app.prefs.bigpicture_instant_menus || paint::is_reduced_motion_ctx(ui.ctx());
    let covered = home_covered(bp);
    let (high_contrast, ui_text_scale_pct) = {
        let acc = bp.settings.ensure_accessibility_loaded();
        (acc.high_contrast, super::super::system::accessibility::clamp_ui_text_scale_pct(acc.ui_text_scale_pct))
    };
    let odin_recents = gamepad_recents_enabled(
        f.view,
        ui.ctx().pixels_per_point(),
        bp.is_steam_skin(),
        pad_mode,
        covered,
        // The merged Decky setting also includes bright FPS-counter ink.
        // Home's rich layout, like the W20 chrome, follows actual UI contrast.
        || high_contrast,
    );
    // The active feed owns its bands, not the index of the focused game.
    let news_unit = if !covered && !bp.launch_dialog && bp.shortcut_picker.is_none()
        && home_news_visuals_enabled(bp, ui) && !f.app.demo && model.installed_ready
        && model.active_tab == HomeTab::WhatsNew && model.show_whats_new && !model.carousel.is_empty() {
        gap16::NewsBands::picture_unit(f.view.width(), f.view.height(), f.s).filter(|&u|
            bp.is_steam_skin() && primitives::rect_is_finite(f.view)
                && !high_contrast
                && 75.0 * u >= paint::MIN_HIT_TARGET_PX)
    } else { None };
    let (mut lb, mut rb) = (ui.is_enabled() && f.lb, ui.is_enabled() && f.rb);
    if ui.is_enabled() && bp.is_steam_skin() && !covered && !bp.in_game()
        && !bp.is_lock_screen_active() && !bp.launch_dialog && bp.shortcut_picker.is_none()
        && bp.menu.is_none() && bp.quick_access.is_none() && !ui.ctx().egui_wants_keyboard_input()
        && super::super::handoff::focused(ui.ctx()) {
        let left = super::super::input::take_footer_key(ui.ctx(), egui::Key::F6);
        let right = super::super::input::take_footer_key(ui.ctx(), egui::Key::F7);
        if left || right { bp.gap6_keyboard_edge(); }
        lb |= left;
        rb |= right;
    }
    let backdrop = if !f.app.prefs.bp_home_large_art || high_contrast {
        HomeBackdropStyle::Off
    } else if covered || bp.launch_dialog || bp.shortcut_picker.is_some() {
        HomeBackdropStyle::Suspended
    } else {
        HomeBackdropStyle::Live
    };
    let effective_odin = odin_recents || news_unit.is_some();
    // Lock single 1.42x viewport CSS units when standard text scale (100%)
    // is active, eliminating real-device user_scale double-inflation without
    // overriding explicit user accessibility scaling (> 100%).
    let calibrated_css = (effective_odin && !high_contrast && !covered).then(|| {
        home_calibrated_css_unit(
            ui.ctx().content_rect(),
            f.view,
            f.s,
            ui.ctx().pixels_per_point(),
            ui_text_scale_pct,
        )
    }).flatten();
    // The body viewport is already below ROOT's actual header. The
    // old page multiplier (1.15 on Home) cannot reconstruct the 1.42 top.
    let screen = ui.ctx().content_rect();
    let auto = bp.settings.cached_view_scale_preference(f.app.prefs.bigpicture_scale)
        .is_some_and(|mode| mode.is_auto());
    let root = super::detail_body_paint::standard_auto_root_scale(
        screen, f.view, ui.ctx().pixels_per_point(),
        bp.is_steam_skin() && !bp.in_game() && !high_contrast && !covered
            && ui_text_scale_pct == 100 && !bp.launch_dialog && bp.shortcut_picker.is_none(),
        auto, super::chrome::root_launcher_geometry_scale(ui.ctx()),
    );
    let reserved_header = super::detail_body_paint::reserved_root_top(screen, f.view, root);
    let card_compat: Vec<(bool, bool)> = model.carousel.iter().map(|card| {
        f.app.state.apps.as_ref()
            .and_then(|apps| apps.get(&card.app_id))
            .map_or((false, false), |app| (app.categories.contains(&28), app.deck == 3))
    }).collect();
    let live = if model.show_whats_new && !f.app.demo {
        let online = f.app.state.online();
        let owner = f.app.state.steam_id;
        let login_epoch = f.app.qam_identity_epochs().0;
        let allowed = crate::offline_ui::session_owner(&f.app.state).is_some();
        let country = match f.app.state.country.trim() {
            "" => "us".to_owned(),
            cc => cc.to_ascii_lowercase(),
        };
        let language = i18n::language().steam_name();
        let origin = (model.active_tab == HomeTab::WhatsNew).then(||
            news_menu::article_return_origin(bp, ui.ctx(), (owner, f.app.state.launch_epoch))).flatten();
        let observation = super::super::screens::with_library(f.app, f.actions, |lib, ctx|
            lib.home_news_readback(ctx.state, origin.as_ref().map(|(app, gid)| (*app, gid.as_str()))));
        let available = observation.is_some();
        let ((scope_valid, pending, failed, exhausted, articles, origin_absent), sources) =
            observation.unwrap_or_default();
        let scope = Id::unique((owner, login_epoch, f.app.state.launch_epoch, &country, language,
            f.app.prefs.bp_home_updates_only && !bp.in_game()));
        publish_news_tail(ui.ctx(), scope, sources);
        Some(HomeNewsLive { scope_valid, online, pending: pending || (!scope_valid && online && allowed && available),
            failed, exhausted, owner, login_epoch, country, language, articles,
            missing_return_origin: origin.filter(|_| origin_absent) })
    } else { None };
    // The old upstream model can contain the previous slot until the end-of-
    // frame flush. No old-owner or unbound cards may be painted or activated.
    let masked = live.as_ref().and_then(|v| {
        let matches = |card: &HomeNewsCard| verified_news_gid(v, card).is_some();
        if (!v.scope_valid && model.news_loading != v.pending) || model.news.iter().any(|card| !matches(card)) {
            let mut projected = model.clone();
            projected.news.retain(matches);
            projected.news_loading = v.pending;
            Some(projected)
        } else { None }
    });
    let model = masked.as_ref().unwrap_or(model);
    news_menu::begin(bp, ui, f, model, live.as_ref());
    let filtered = news_menu::hidden_projection(ui.ctx(), model);
    let model = filtered.as_ref().unwrap_or(model);
    ui.ctx().data_mut(|d| {
        d.remove::<bool>(home_news_retry_request_id());
        if let Some(live) = &live { d.insert_temp(home_news_live_id(), live.clone()); }
        else { d.remove::<HomeNewsLive>(home_news_live_id()); }
    });
    sync_news_focus(bp, ui.ctx(), model, live.as_ref());
    let start = ui.is_enabled() && f.start;
    // The host already separates a fresh physical A/keyboard edge from
    // synthesized footer clicks, held Enter, and combined navigation input.
    let fresh_confirm = bp.recording_fresh_a;
    // The real authenticated draw supplies both generations, independently
    // of the feed model or any remembered row.
    let friend_session_id=friend_reader_session_key(ui.ctx());
    let friend_session=(!f.app.demo && !f.app.exiting && f.app.state.online()
        && model.active_tab==HomeTab::Friends
        && model.friend_owner==Some(f.app.state.steam_id)
        && f.app.state.steam_id!=0 && f.app.state.launch_epoch!=0 && f.app.qam_identity_epochs().0!=0)
        .then(||FriendReaderSession {owner:f.app.state.steam_id,launch:f.app.state.launch_epoch,
            login:f.app.qam_identity_epochs().0,language:i18n::language().steam_name()});
    ui.ctx().data_mut(|d| {
        if let Some(session)=friend_session {d.insert_temp(friend_session_id,session);}
        else {d.remove::<FriendReaderSession>(friend_session_id);}
    });
    let friend_online = f.app.state.online();
    let favorite_view=FavoriteRailView::current(&f.app.prefs,
        (!f.app.demo&&!f.app.exiting).then(||crate::offline_ui::session_owner(&f.app.state)).flatten(),
        model.friend_owner,f.app.state.launch_epoch,f.app.qam_identity_epochs().0,bp.page_focus_epoch);
    let pane_scope = (!f.app.demo && !f.app.exiting
        && crate::offline_ui::session_owner(&f.app.state).is_some()
        && f.app.state.steam_id != 0 && f.app.qam_identity_epochs().0 != 0
        && f.app.state.launch_epoch != 0 && home_art_interaction_allowed(bp,ui)
        && f.view.is_finite() && f.view.is_positive() && f.s.is_finite() && f.s > 0.0
        && ui.ctx().pixels_per_point().is_finite() && ui.ctx().pixels_per_point() > 0.0
        && ui.ctx().current_pass_index() == 0 && !ui.ctx().will_discard())
        .then(|| HomePaneScope { owner: f.app.state.steam_id, login: f.app.qam_identity_epochs().0,
            launch: f.app.state.launch_epoch, visit: bp.page_focus_epoch,
            language: i18n::language().steam_name(), view: f.view, scale: f.s,
            dpr: ui.ctx().pixels_per_point(), text_pct: ui_text_scale_pct.into() });
    let frame = ui.ctx().cumulative_frame_nr();
    let key = home_pane_visit_key(ui.ctx());
    let probe_key = home_pane_probe_key(ui.ctx());
    ui.ctx().data_mut(|d| {
        d.remove::<HomePaneProbe>(probe_key);
        if let Some(scope) = pane_scope {
            let mut visit = take_home_temp::<HomePaneVisit>(d, key)
                .unwrap_or_else(|| HomePaneVisit::new(scope, model.active_tab, frame));
            visit.observe(scope, model.active_tab, frame, f.now);
            d.insert_temp(key, visit);
        } else {
            d.remove::<HomePaneVisit>(key);
        }
    });
    let warm_home_art = ui.ctx().viewport_id() == egui::ViewportId::ROOT
        && f.app.may_warm_startup_home_art();
    let blocked = news_menu::blocking(ui.ctx());
    let mut disabled;
    let draw_ui = if blocked {
        disabled = ui.new_child(egui::UiBuilder::new().max_rect(ui.max_rect()).disabled());
        disabled.set_clip_rect(ui.clip_rect());
        &mut disabled
    } else { &mut *ui };
    let mut result = draw_inner_with_open_scope(
        bp,
        draw_ui,
        HomeDrawInput {
            view: f.view,
            top,
            scale: f.s,
            now: f.now,
            lb,
            rb,
            start,
            glyph_family: if news_unit.is_some() && bp.gap6_keyboard_hints(f.app.prefs.bigpicture_hints) {
                GlyphFamily::Keyboard
            } else { glyph_family },
            reduced_motion,
            odin_recents: effective_odin,
        },
        model,
        backdrop,
        news_unit,
        (!f.app.demo).then_some((
            &f.app.local.steam_root, f.app._rt.handle(), model::steam_id_to_account(f.app.state.steam_id),
        )),
        calibrated_css,
        &card_compat,
        f.x || f.y || f.lt || f.rt || f.stick_scroll != 0.0,
        (!f.app.demo).then_some((f.app.state.steam_id, f.app.state.launch_epoch)),
        fresh_confirm,
        friend_online,
        reserved_header,
        favorite_view,
        warm_home_art,
        recs_notice,
    );
    if blocked || news_menu::blocking(ui.ctx()) {
        result.1 = news_menu::draw_menu(bp, ui, f, model);
    }
    news_menu::commit_pending(bp, ui, f, model);
    let retry = ui.ctx().data_mut(|d| {
        d.remove::<HomeNewsLive>(home_news_live_id());
        d.remove_temp::<bool>(home_news_retry_request_id()).unwrap_or(false)
    });
    if retry {
        super::super::screens::with_library(f.app, f.actions, |lib, ctx| lib.retry_home_news(ctx.state));
        ui.ctx().request_repaint();
    }
    result
}

#[cfg(test)]
fn draw_inner(bp: &mut BigPicture, ui: &mut Ui, input: HomeDrawInput, model: &HomeModel) -> (f32, Option<HomeAction>) {
    draw_inner_with_art(bp, ui, input, model, HomeBackdropStyle::Off, None, None)
}

#[cfg(test)]
fn draw_inner_with_art(
    bp: &mut BigPicture,
    ui: &mut Ui,
    input: HomeDrawInput,
    model: &HomeModel,
    backdrop: HomeBackdropStyle,
    news_unit: Option<f32>,
    portrait_art: Option<gap15::PortraitArt<'_>>,
) -> (f32, Option<HomeAction>) {
    draw_inner_calibrated(bp, ui, input, model, backdrop, news_unit, portrait_art, None, &[], false)
}

#[cfg(test)]
#[allow(clippy::too_many_arguments)]
fn draw_inner_calibrated(
    bp: &mut BigPicture,
    ui: &mut Ui,
    input: HomeDrawInput,
    model: &HomeModel,
    backdrop: HomeBackdropStyle,
    news_unit: Option<f32>,
    portrait_art: Option<gap15::PortraitArt<'_>>,
    calibrated_css: Option<f32>,
    card_compat: &[(bool, bool)],
    other_pad_input: bool,
) -> (f32, Option<HomeAction>) {
    draw_inner_with_open_scope(bp, ui, input, model, backdrop, news_unit, portrait_art,
        calibrated_css, card_compat, other_pad_input, None, true, false, None, FavoriteRailView::default(), true, HomeRecsNotice::default())
}

fn home_backplate_header_height(view: Rect, scale: f32, reserved: Option<f32>) -> f32 {
    reserved.unwrap_or_else(|| super::chrome::header_height(view, scale))
}

#[test]
fn w52_home_auto_root_backplate_reaches_screen_top_without_moving_scrolled_cards() {
    for ppp in [1.0,2.0] {
        let screen=Rect::from_min_size(pos2(13.0,19.0),vec2(1920.0/ppp,1080.0/ppp));
        let view=Rect::from_min_max(pos2(screen.left(),screen.top()+56.8/ppp),
            pos2(screen.right(),screen.bottom()-59.0/ppp));
        let root=super::detail_body_paint::standard_auto_root_scale(
            screen,view,ppp,true,true,Some(1.42/ppp));
        let reserved=super::detail_body_paint::reserved_root_top(screen,view,root);
        let old=home_backplate_header_height(view,1.15/ppp,None);
        let actual=home_backplate_header_height(view,1.15/ppp,reserved);
        assert!(((view.top()-old-screen.top())*ppp-10.8).abs()<0.05);
        assert!((view.top()-actual-screen.top()).abs()<0.05);
        let scroll=83.0/ppp;
        let card_top=view.top()-scroll;
        assert!((card_top-actual-(screen.top()-scroll)).abs()<0.05);
        assert_eq!(home_backplate_header_height(view,1.15/ppp,None),
            super::chrome::header_height(view,1.15/ppp));
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_inner_with_open_scope(
    bp: &mut BigPicture,
    ui: &mut Ui,
    input: HomeDrawInput,
    model: &HomeModel,
    backdrop: HomeBackdropStyle,
    news_unit: Option<f32>,
    portrait_art: Option<gap15::PortraitArt<'_>>,
    calibrated_css: Option<f32>,
    card_compat: &[(bool, bool)],
    other_pad_input: bool,
    account: Option<(SteamId, u64)>,
    fresh_confirm: bool,
    friend_online: bool,
    reserved_header: Option<f32>,
    favorite_view: FavoriteRailView,
    warm_home_art: bool,
    recs_notice: HomeRecsNotice,
) -> (f32, Option<HomeAction>) {
    let s = primitives::sanitize_scale(input.scale);
    let view = input.view;
    let top = input.top;
    let layout_css = calibrated_css.unwrap_or_else(|| super::chrome::home_css_unit(s));
    begin_home_open_frame(bp, ui, view, model.active_tab, account, s,
        other_pad_input || input.lb || input.rb || input.start, fresh_confirm);
    bp.steam_home_navigation = HomeNavigation {
        first_focus: model.carousel.first().map(|c| c.focus_id)
            .or_else(|| model.installed_ready.then(empty_go_to_library_id)),
        confirm_pass: (home_art_interaction_allowed(bp, ui) && ui.is_visible()
            && bp.home_replay.is_none() && !ui.ctx().will_discard())
            .then(|| HomeNavigation::confirm_stamp(ui.ctx())),
        ..Default::default()
    };

    // 1. Dynamic scroll-fading transparent Top Bar (`0.0` at top -> `0.90` at `>= 140px * s`).
    bp.set_header_bg_opacity(home_header_bg_opacity(view.top() - top, s));

    // Native `LB` / `RB` lower-tab switching.
    let mut action = if ui.is_enabled() && input.lb && !input.rb {
        Some(HomeAction::SelectTab(model.active_tab.step(-1)))
    } else if ui.is_enabled() && input.rb && !input.lb {
        Some(HomeAction::SelectTab(model.active_tab.step(1)))
    } else {
        None
    };

    // Base SteamOS canvas extending behind both the `40px` Top Bar and the
    // adjacent translucent Bottom Footer: official radial `#060A0E -> #0E141B`
    // gradient for calibrated SteamOS Home, retaining `#0E141B` on high-contrast/legacy paths.
    let header_h = home_backplate_header_height(view, s, reserved_header);
    let footer_band = if input.odin_recents && home_visuals_enabled(bp, ui) {
        super::chrome::home_footer_art_band(bp, ui, s)
    } else {
        None
    };
    let full_top = top - header_h;
    let footer_bottom = footer_band.map_or(view.bottom(), |bar| bar.bottom());
    let min_canvas_h = (footer_bottom - full_top).max(view.height() + header_h).max(760.0 * s);
    let canvas_rect = Rect::from_min_size(pos2(view.left(), full_top), vec2(view.width(), min_canvas_h));
    if input.odin_recents && home_visuals_enabled(bp, ui) {
        let canvas_painter = home_scene_paint::footer_material_painter(ui.painter(), footer_band, canvas_rect);
        home_scene_paint::paint_home_radial_backplate(&canvas_painter, canvas_rect);
    } else {
        ui.painter()
            .rect_filled(canvas_rect, CornerRadius::ZERO, SpPalette::GREYNEUTRAL_2);
    }

    let anchor_key = Id::unique(("steam-home-recent-view-anchor", ui.ctx().viewport_id()));
    let carousel_pos = bp.scroller("steam-home-carousel").pos;
    let calibrated_layout = calibrated_css.filter(|_| input.odin_recents);
    let content_rect = ui.ctx().content_rect();
    let layout_at = |carousel_pos| if let Some(css) = calibrated_layout {
        compute_home_carousel_layout_calibrated(
            content_rect,
            view,
            top,
            model.carousel.len(),
            carousel_pos,
            css,
        )
    } else {
        compute_home_carousel_layout(view, top, model.carousel.len(), carousel_pos, s)
    };
    let layout = layout_at(carousel_pos);
    let strip_avail_w = (view.width() - 2.0 * layout.gutter).max(1.0);

    let caption_visit = (bp.page_focus_epoch, bp.page_since.to_bits(), account);
    let quiet_caption = !other_pad_input && !input.lb && !input.rb && !input.start && !fresh_confirm
        && !bp.focus.by_pointer && bp.focus.last_dir.is_none()
        && !bp.focus.current.is_some_and(|id| bp.focus.controller_press_on(id))
        && !super::content_transition::pointer_or_key(ui.ctx())
        && !ui.input(|i| i.events.iter().any(|e| matches!(e, egui::Event::Touch { .. })));
    // 2. An empty recent-games strip must not hide independent news/friends/recommendations.
    if model.carousel.is_empty() {
        ui.ctx().data_mut(|d| d.remove::<RecentRailAnchor>(anchor_key));
        ui.ctx().data_mut(|data| data.remove::<RecentsTouch>(recents_touch_id()));
        let _ = sample_presented_caption(ui.ctx(), caption_visit, None, false, false, quiet_caption,
            input.now, false, false);
        hero_motion::clear(ui.ctx());
        clear_home_header_glow(ui.ctx());
        sync_home_backdrop(ui.ctx(), &mut bp.home_backdrop, None);
        if let Some(empty_action) = paint_empty_state(bp, ui, view, top, s, model.installed_ready)
            && action.is_none()
        {
            action = Some(empty_action);
        }
        let tab_top = top + 288.0 * s + (44.0 * s).max(paint::MIN_HIT_TARGET_PX) * 0.5;
        return draw_lower_tabs(bp, ui, &input, model, tab_top, strip_avail_w, action, None,
            calibrated_css, portrait_art, other_pad_input, account, fresh_confirm, friend_online, favorite_view, recs_notice);
    }


    // 4. Recent Games Carousel: wide first, portraits, then GoToLibrary.
    let carousel_scroll_x = bp.scroller("steam-home-carousel").pos;

    let clip = ui.clip_rect();
    let extent = (layout.strip_rect.size(), layout.content_width);
    let extent_changed = ui.ctx().data_mut(|data| {
        let key = Id::unique("steam-home-carousel-extent");
        let before = data.get_temp::<(egui::Vec2, f32)>(key);
        data.insert_temp(key, extent);
        before.is_some_and(|before| before != extent)
    });
    let wheel_x = if ui.is_enabled() && ui.rect_contains_pointer(layout.strip_rect) {
        ui.input(|i| i.smooth_scroll_delta.x)
    } else {
        0.0
    };

    let rail = layout.strip_rect.intersect(view).intersect(clip);
    // The fixed page viewport remains a valid vertical reveal target even when
    // the entire (content-relative) strip has scrolled outside it.
    let card_view_for = |layout: &HomeCarouselLayout| Rect::from_min_max(
        pos2(layout.strip_rect.left().max(view.left()).max(clip.left()), view.top()),
        pos2(layout.strip_rect.right().min(view.right()).min(clip.right()), view.bottom()),
    );
    let card_view = card_view_for(&layout);
    let focus_id_for = |card: &HomeCarouselCardLayout| if card.is_go_to_library {
        go_to_library_id()
    } else {
        model.carousel[card.index].focus_id
    };
    let touch_id_for = |card: &HomeCarouselCardLayout, rail: Rect| {
        let key = if card.is_go_to_library {
            focus_id_for(card)
        } else {
            focus_id_for(card).with(model.carousel[card.index].app_id)
        };
        let bounds = card.rect.intersect(rail);
        key.with((bounds.left().to_bits(), bounds.top().to_bits(),
            bounds.right().to_bits(), bounds.bottom().to_bits()))
    };
    let card_at = |p| {
        if rail.contains(p) {
            layout.cards.iter().find(|c| c.rect.contains(p)).map(|card| touch_id_for(card, rail))
        }
        else { None }
    };
    let tap_or_move_from_pad = other_pad_input || input.lb || input.rb || input.start
        || bp.focus.last_dir.is_some()
        || bp.focus.current.is_some_and(|id| bp.focus.controller_press_on(id));
    let events = ui.input(|i| i.events.iter().filter_map(|event| match event {
        egui::Event::Touch { device_id, id, phase, pos, .. } =>
            Some((RecentsContact(*device_id, *id), *phase, *pos)),
        _ => None,
    }).collect::<Vec<_>>());
    let raw_wheel = wheel_x != 0.0 && events.is_empty() && ui.input(|i| i.events.iter().any(
        |event| matches!(event, egui::Event::MouseWheel { delta, .. } if delta.x != 0.0),
    ));
    let scope = RecentsTouchScope {
        viewport: ui.ctx().viewport_id(), visit: bp.page_focus_epoch, account,
        tab: model.active_tab, scale: s, css: layout_css,
        pixels_per_point: ui.ctx().pixels_per_point(), extent,
    };
    let enabled = home_art_interaction_allowed(bp, ui) && ui.is_visible();
    let frame = ui.ctx().cumulative_frame_nr();
    let touch = ui.ctx().data_mut(|data| {
        data.get_temp_mut_or_default::<RecentsTouch>(recents_touch_id()).observe(
            scope, frame, input.now, enabled, tap_or_move_from_pad || raw_wheel,
            input.reduced_motion, rail, &events, card_at,
        )
    });
    if touch.y != 0.0 {
        // Same vertical owner as BigPicture::frame, which clamps to page height
        // after this Home draw. A horizontal drag never writes this scroller.
        let page = bp.scroller("page");
        page.pos = (page.pos + touch.y).max(0.0);
        page.target = page.pos;
        ui.ctx().request_repaint();
    }

    let visit = bp.page_focus_epoch;
    let sample = |layout: &HomeCarouselLayout, card_view: Rect, index: usize| {
        let card = &model.carousel[index];
        let rect = layout.cards[index].rect;
        RecentRailAnchor {
            owner: account, app: card.app_id, focus: card.focus_id,
            visit, covered: false, head: model.carousel[0].app_id, rank: index,
            left: rect.left() - card_view.left(), width: rect.width(), view: card_view.width(),
        }
    };
    let real_pass = ui.ctx().current_pass_index() == 0 && !ui.ctx().will_discard();
    let manual_rail = wheel_x != 0.0 || touch.block_click || touch.repaint;
    let can_anchor = enabled && real_pass && rail.is_positive() && !manual_rail && !bp.focus.by_pointer;
    let entry_focus = bp.focus.current;
    let entry_index = entry_focus.and_then(|id| model.carousel.iter().position(|card| card.focus_id == id));
    let saved = ui.ctx().data(|d| d.get_temp::<RecentRailAnchor>(anchor_key));
    let saved_in_scope = saved.filter(|a| a.owner == account).and_then(|anchor| {
        model.carousel.iter().position(|card| card.app_id == anchor.app && card.focus_id == anchor.focus)
            .map(|index| (anchor, index))
    });
    // News keeps its own page-stack focus. The last presented game can restore the
    // rail and Hero as a visual owner, without claiming controller or pointer focus.
    let passive_return = saved_in_scope
        .filter(|(anchor, _)| anchor.returning(visit) && entry_index.is_none()
            && entry_focus.is_some_and(|id| id != go_to_library_id()))
        .map(|(_, index)| index);
    let can_restore = enabled && real_pass && card_view.is_positive() && !manual_rail
        && !bp.focus.by_pointer && bp.focus.last_dir.is_none()
        && bp.scroller("steam-home-carousel").target == carousel_scroll_x;
    let restore_x = if can_restore && (rail.is_positive() || passive_return.is_some()) {
        entry_index.or(passive_return).and_then(|index| {
            let (anchor, _) = saved_in_scope?;
            let target = anchor.restore(sample(&layout, card_view, index), carousel_scroll_x,
                layout.content_width - strip_avail_w)?;
            Some((target, anchor.returning(visit)))
        })
    } else { None };
    let relocated = restore_x.is_some_and(|(_, returning)| returning);
    if let Some((target, _)) = restore_x {
        let scroller = bp.scroller("steam-home-carousel");
        scroller.target = target;
        // A true return already has a trusted focus ID. Reflow before registration and
        // paint rather than showing one frame at the old rank or waiting for easing.
        if relocated {
            scroller.pos = target;
        }
        ui.ctx().request_repaint();
    }
    let carousel_scroll_x = if relocated {
        bp.scroller("steam-home-carousel").pos
    } else {
        carousel_scroll_x
    };
    let layout = if relocated { layout_at(carousel_scroll_x) } else { layout };
    let rail = layout.strip_rect.intersect(view).intersect(clip);
    let card_view = card_view_for(&layout);

    // Registration pass in reading order (`0..=game_count`).
    let mut registered: Vec<(HomeCarouselCardLayout, Id, Hit)> =
        Vec::with_capacity(layout.cards.len());
    for card_layout in &layout.cards {
        let focus_id = focus_id_for(card_layout);
        if card_layout.index == 0 {
            bp.preferred = Some(focus_id);
        }
        // The raw same-card tap has its own gesture proof. Do not accept its
        // concurrent egui fallback click, or the A pressed during that gesture.
        let target = if card_layout.is_go_to_library { HomeOpenTarget::LibraryTail }
            else { HomeOpenTarget::Recent(model.carousel[card_layout.index].app_id) };
        let moving = {
            let sc = bp.scroller("steam-home-carousel");
            relocated || sc.pos != sc.target || touch.x != 0.0 || touch.y != 0.0 || touch.repaint
        };
        let checked = home_open_item(bp, ui, focus_id, target, card_layout.rect, card_view, moving,
            touch.block_click, touch.block_click,
            !relocated && touch.tap == Some(touch_id_for(card_layout, rail)));
        let mut hit = checked.hit;
        if checked.native_tap && action.is_none() {
            bp.focus.current = Some(focus_id);
            bp.focus.by_pointer = false;
            hit.focused = true;
            if let Some(policy) = ui.ctx().data(|d| d.get_temp::<super::super::nav_sound::PlaybackPolicy>(
                Id::unique("aurora_nav_sound_policy"))) {
                super::super::nav_sound::play_with_policy(super::super::nav_sound::Cue::Confirm, policy);
            }
        }
        #[cfg(test)]
        tests::capture_long_recents_hit(ui, input.now, focus_id, &hit);
        if !card_layout.is_go_to_library && let Some(response)=hit.response.as_ref() {
            let title=model.carousel[card_layout.index].title.trim();
            if !title.is_empty() { response.clone().on_hover_text(title); }
        }
        // A viewport or UI-scale change can hide a still-selected card
        // without producing a D-pad move. Follow only the non-pointer focus
        // and leave a manual wheel scroll on this frame alone.
        if checked.reveal_x && restore_x.is_none() {
            let start = card_layout.rect.left() - card_view.left() + carousel_scroll_x;
            bp.scroller("steam-home-carousel").reveal(start, start + card_layout.rect.width(), card_view.width(), 0.0);
            ui.ctx().request_repaint();
        } else if hit.focused && restore_x.is_none() && (bp.focus.moved || (extent_changed && !bp.focus.by_pointer
            && wheel_x == 0.0 && touch.x == 0.0 && !touch.block_click)) {
            let start_x =
                card_layout.rect.left() - (view.left() + layout.gutter) + carousel_scroll_x;
            let end_x = start_x + card_layout.rect.width();
            bp.scroller("steam-home-carousel").reveal(
                start_x,
                end_x,
                strip_avail_w,
                card_layout.rect.width() * 0.35 + layout.card_gap,
            );
        }
        if checked.open && action.is_none() {
            action = Some(if card_layout.is_go_to_library {
                HomeAction::OpenLibrary
            } else {
                HomeAction::OpenGame(model.carousel[card_layout.index].app_id)
            });
        }
        registered.push((*card_layout, focus_id, hit));
    }

    // A hovered card registered later can supersede the focus seen by an
    // earlier one. Paint labels/rings only for the final carousel selection.
    for (_, id, hit) in &mut registered {
        let focused = bp.focus.current == Some(*id);
        if input.reduced_motion && hit.focused != focused {
            hit.glow = if focused { 1.0 } else { 0.0 };
        }
        hit.focused = focused;
    }

    let hero = home_scene_paint::big_art_stage(
        view, full_top, ui.ctx().content_rect().height(), layout_css,
    );
    // Reserve the layer now but bind the image after the lower Home regions
    // register focus. Non-card focus holds the last selected game's Hero;
    // only genuine card focus changes selection.
    let hero_slot = (backdrop == HomeBackdropStyle::Live && home_visuals_enabled(bp, ui)
        && primitives::rect_is_finite(hero.intersect(clip))).then(|| {
        let painter = ui.painter().with_clip_rect(hero);
        let slot = painter.add(egui::Shape::Noop);
        (painter, slot)
    });

    let show_heading = show_recents_heading(input.odin_recents, model.installed_ready, view.top() - top);
    let odin_resting = home_visuals_enabled(bp, ui) && !show_heading;
    let news_heading = news_unit.filter(|_| view.top() - top <= 1.0);
    let density = ui.ctx().pixels_per_point();
    // For the calibrated wide card the CSS layout is the art box itself;
    // neither focus animation nor a news-strip pixel adjustment may move it.
    let measured_card_rect = |rect, featured| if news_heading.is_some()
        && !(featured && calibrated_layout.is_some()) {
        home_scene_paint::snap_measured_card_origin(rect, density)
    } else { rect };
    let mut measured_header = None;
    // Official SteamOS populated Home at scroll zero has NO floating
    // "Recent Games" watermark over the Hero; only show during startup,
    // scrolled view, or non-calibrated legacy presentation.
    if show_heading {
        paint::line(
            ui.painter(),
            layout.header_rect.left_center(),
            Align2::LEFT_CENTER,
            t!("Recent Games|home"),
            w::font_bold(20.0 * s),
            SpPalette::HIGH_EMPHASIS,
            layout.header_rect.width(),
        );
    }

    // Keep wheel/Pad easing, but direct touch follows the finger without a
    // second interpolation step. The already-painted layout is from pos-before.
    {
        let sc = bp.scroller("steam-home-carousel");
        if touch.x != 0.0 {
            sc.pos += touch.x;
            sc.target = sc.pos;
        } else if touch.hold_x || touch.block_click && !raw_wheel {
            sc.target = sc.pos;
        } else if wheel_x != 0.0 {
            sc.target -= wheel_x;
        }
        let intended = sc.pos;
        sc.clamp(layout.content_width, strip_avail_w);
        sc.step(ui);
        if touch.repaint && touch.x != 0.0 && sc.pos != intended {
            ui.ctx().data_mut(|data| {
                data.get_temp_mut_or_default::<RecentsTouch>(recents_touch_id()).coast = None;
            });
        } else if touch.repaint {
            ui.ctx().request_repaint();
        }
        if sc.pos != carousel_scroll_x {
            ui.ctx().request_repaint();
        }
    }

    // Subtle `2px` vertical `.FeaturedSeparator` between card `0` and card `1`.
    if let Some(sep_rect) = layout.featured_separator
        && sep_rect.right() > clip.left() - 20.0 * s
        && sep_rect.left() < clip.right() + 20.0 * s
    {
        paint_vertical_featured_separator(ui.painter(), sep_rect);
    }

    // The existing 60-CSS halo retention margin is deliberately conservative:
    // include full 1.04x focus zoom and capped shadow/bloom before deciding a
    // card is actually invisible. Offscreen vertical as well as horizontal
    // glow must not spend egui's immediate animation wake budget.
    let clip_for_motion=clip.intersect(ui.clip_rect());
    let glow_visible=ui.is_visible();
    let glow_dur = |rect: Rect| home_card_glow_duration(rect,clip_for_motion,s,glow_visible,input.reduced_motion);
    let sheen_allowed=!input.reduced_motion && !hero_motion::power_saver()
        && ui.is_visible() && !bp.is_lock_screen_active() && super::super::handoff::focused(ui.ctx())
        && (home_art_interaction_allowed(bp,ui) || home_under_drawer(bp));
    // A single caption belongs to the final focus after all Home regions
    // register. No off-screen per-card animation or repaint work.
    let mut caption_target = None;

    // Pass 1: Paint all unfocused cards first, with no label beneath them.
    let mut focused_entry: Option<usize> = None;
    for (idx, (card_layout, focus_id, hit)) in registered.iter().enumerate() {
        if hit.focused {
            focused_entry = Some(idx);
            continue;
        }
        if card_layout.rect.right() < clip.left() - 60.0 * s
            || card_layout.rect.left() > clip.right() + 60.0 * s
        {
            continue;
        }
        if card_layout.is_go_to_library {
            let _ = paint_go_to_library_tile(ui, card_layout.rect, hit, input.reduced_motion, s);
        } else {
            let card = &model.carousel[card_layout.index];
            let glow_t = ui
                .ctx()
                .animate_bool_with_time(focus_id.with("sp-carousel-glow"), false, glow_dur(card_layout.rect));
            let max_glow = if card_layout.is_featured_wide { 0.35 } else { 0.50 };
            let shown = paint_carousel_game_capsule_with_base(
                ui,
                card_layout.rect,
                measured_card_rect(card_layout.rect, card_layout.is_featured_wide),
                card,
                home_capsule_art(card_layout.is_featured_wide, odin_resting, calibrated_layout.is_some()),
                hit,
                SpCapsuleStyle {
                    glow_alpha: glow_t * max_glow,
                    sheen_e: 0.0,
                    ring_sample: None,
                },
                s,
                portrait_art,
            );
            if odin_resting && !card_layout.is_featured_wide && card.friends_playing > 0 {
                home_scene_paint::paint_home_card_count_badge_styled(
                    ui.painter(),
                    shown,
                    layout_css,
                    card.friends_playing,
                    false,
                );
            }
        }
    }

    // Pass 2: Paint the focused card last, with metadata strictly below it.
    // Ordinary Odin Home narrows only the featured card's visual expansion.
    if let Some(entry_idx) = focused_entry {
        let (card_layout, focus_id, hit) = &registered[entry_idx];
        if card_layout.is_go_to_library {
            let shown =
                paint_go_to_library_tile(ui, card_layout.rect, hit, input.reduced_motion, s);
            bp.focus.ring_around_clipped(shown, SpMetrics::RADIUS_SM * s, clip.intersect(view));
        } else {
            let card = &model.carousel[card_layout.index];
            let glow_t = ui
                .ctx()
                .animate_bool_with_time(focus_id.with("sp-carousel-glow"), true, glow_dur(card_layout.rect));
            let max_glow = if card_layout.is_featured_wide { 0.35 } else { 0.50 };
            let (sheen_e,sheen_wake)=super::super::frame_pacer::visible_motion_sample(
                input.now-bp.focus.changed_at,0.55,super::super::frame_pacer::NATIVE_120HZ_INTERVAL,
                sheen_allowed);
            let odin_featured = input.odin_recents && card_layout.is_featured_wide;
            let calibrated_resting = calibrated_layout.is_some() && odin_resting;
            // Calibrated layout already owns the full featured art box at
            // 480.5 × 224.5 CSS. The dedicated art mode below also cancels
            // the shared painter's focus zoom, including intermediate frames.
            let art_rect = if odin_featured && calibrated_layout.is_none() {
                odin_featured_painter_rect(
                    card_layout.rect, hit.glow, paint::is_reduced_motion_ctx(ui.ctx()),
                )
            } else {
                card_layout.rect
            };
            let painted_target = measured_card_rect(art_rect, card_layout.is_featured_wide);
            if odin_resting && (card_layout.is_featured_wide || calibrated_resting) {
                // The calibrated wide card is already the final art box. For
                // all other cards the shadow must follow the same zoom sample
                // as the capsule itself, including interrupted focus moves.
                let shadow_anchor = if card_layout.is_featured_wide && calibrated_layout.is_some() {
                    painted_target
                } else {
                    primitives::sp_capsule_card_rect(
                        painted_target, hit.glow, paint::is_reduced_motion_ctx(ui.ctx()),
                    )
                };
                home_scene_paint::paint_featured_card_shadow(ui.painter(), shadow_anchor, layout_css);
            }
            let shown = paint_carousel_game_capsule_with_base(
                ui,
                card_layout.rect,
                painted_target,
                card,
                home_capsule_art(card_layout.is_featured_wide, odin_resting, calibrated_layout.is_some()),
                hit,
                SpCapsuleStyle {
                    glow_alpha: glow_t * max_glow,
                    sheen_e,
                    ring_sample: None,
                },
                s,
                portrait_art,
            );
            // Glow stops after 0.40s; the actual painted sheen is 0.55s.
            // A clipped-away caption or suppressed focus ring must not
            // strand the sheen before its last (transparent) frame.
            if shown.intersect(clip_for_motion).is_positive() && let Some(wake)=sheen_wake {
                ui.ctx().request_repaint_after(wake);
            }
            if odin_resting && card_layout.is_featured_wide {
                home_scene_paint::paint_featured_card_shine(ui.painter(), shown);
            } else if odin_resting && calibrated_resting {
                home_scene_paint::paint_focused_portrait_contrast_lift(ui.painter(), shown);
            }
            if let Some(&(controller_full, deck_verified)) = card_compat.get(card_layout.index)
                && (controller_full || deck_verified)
            {
                home_scene_paint::paint_home_compat_badge(
                    ui.painter(),
                    shown,
                    layout_css,
                    controller_full,
                    deck_verified,
                );
            }
            if odin_resting && !card_layout.is_featured_wide && card.friends_playing > 0 {
                home_scene_paint::paint_home_card_count_badge(
                    ui.painter(),
                    shown,
                    layout_css,
                    card.friends_playing,
                );
            }
            if (card_layout.is_featured_wide && (news_heading.is_some() || calibrated_resting))
                || calibrated_resting
            {
                // Save the paint anchor for the focused capsule glow (M03 portrait
                // or M04 featured header) regardless of whether news items have
                // loaded yet; final focus is verified after lower regions register.
                let snapped = news_heading.is_some()
                    && !(card_layout.is_featured_wide && calibrated_layout.is_some());
                let snap_back = if snapped && density.is_finite() && density > 0.0 {
                    1.0 / density
                } else {
                    0.0
                };
                measured_header = Some((
                    card.app_id,
                    card_layout.is_featured_wide,
                    shown.min + vec2(0.0, snap_back),
                    card_layout.rect,
                ));
            }
            if calibrated_resting && card_layout.is_featured_wide {
                // Official SteamOS Home first screen signals focus on card 0 via
                // wide aspect, drop shadow, ambient header glow, specular lift,
                // and below-card caption—without a detached white outer border.
                bp.focus.hide_ring();
            } else if calibrated_resting {
                // Sharp `r = 0` outer focus ring matching SteamOS sharp capsules.
                bp.focus.ring_around_clipped(shown, 0.0, clip.intersect(view));
            } else if let Some(u) = news_heading.filter(|_| card_layout.is_featured_wide) {
                ui.painter().rect_stroke(shown.expand(3.0*u), CornerRadius::ZERO,
                    Stroke::new(2.5*u, Color32::from_white_alpha(118)), StrokeKind::Outside);
                bp.focus.hide_ring();
            } else if odin_featured && paint_odin_featured_focus(ui.painter(), shown, s) {
                bp.focus.hide_ring();
            } else {
                bp.focus.ring_around_clipped(shown, SpMetrics::RADIUS_SM * s, clip.intersect(view));
            }

            let caption = if calibrated_resting {
                if odin_featured {
                    HomeCaptionStyle::OdinCalibratedFeatured(shown)
                } else {
                    HomeCaptionStyle::OdinCalibratedPortrait(shown)
                }
            } else if odin_resting {
                if odin_featured {
                    HomeCaptionStyle::OdinFeatured(shown)
                } else {
                    HomeCaptionStyle::OdinPortrait(shown)
                }
            } else if calibrated_layout.is_some() {
                // Scrolling reveals the heading, but the band still measures
                // 45.5 CSS pixels. Keep that typography at the unzoomed anchor.
                HomeCaptionStyle::OdinCalibrated
            } else if input.odin_recents {
                HomeCaptionStyle::Odin
            } else {
                HomeCaptionStyle::Legacy
            };
            caption_target = Some((*focus_id, card_layout.index, card_layout.rect, caption));
        }
    }

    let tab_top = if let Some(css) = calibrated_css.filter(|_| input.odin_recents) {
        layout.label_band_rect.bottom() + 0.0 * css
    } else {
        layout.label_band_rect.bottom() + LOWER_TABS_GAP * s
    };
    let result = draw_lower_tabs(bp, ui, &input, model, tab_top, strip_avail_w, action, news_unit,
        calibrated_css, portrait_art, other_pad_input, account, fresh_confirm, friend_online, favorite_view, recs_notice);
    // The lower strip may steal focus in this very pass. Both the neighbor
    // prefetch and Hero must use the final card focus (not registration order).
    let focused_index = bp.focus.current.and_then(|focus|
        model.carousel.iter().position(|card| card.focus_id == focus && card.app_id != 0));
    let returned_hero = passive_return.filter(|_| can_restore && entry_focus == bp.focus.current);
    if real_pass && enabled {
        let sc = bp.scroller("steam-home-carousel");
        let settled = sc.pos == carousel_scroll_x && sc.target == sc.pos;
        let presented_owner = focused_index.or(returned_hero.filter(|_| hero_slot.is_some()));
        if (can_anchor || returned_hero.is_some()) && settled && presented_owner.is_some() {
            let seen = presented_owner.map(|index| sample(&layout, card_view, index))
                .filter(|a| a.fully_visible());
            ui.ctx().data_mut(|d| {
                if let Some(seen) = seen { d.insert_temp(anchor_key, seen); }
                else { d.remove::<RecentRailAnchor>(anchor_key); }
            });
        } else if manual_rail || bp.focus.by_pointer || saved_in_scope.is_none()
            || focused_index.is_some_and(|index| saved_in_scope.is_some_and(|(_, old)| index != old))
        {
            // Manual scrolling or a different active game invalidates the former visual owner.
            ui.ctx().data_mut(|d| d.remove::<RecentRailAnchor>(anchor_key));
        }
    } else if real_pass && home_under_drawer(bp) {
        // Side drawers suspend Home without changing its page visit or owning its anchor.
        ui.ctx().data_mut(|d| {
            if let Some(mut anchor) = d.get_temp::<RecentRailAnchor>(anchor_key) {
                anchor.covered = true;
                d.insert_temp(anchor_key, anchor);
            }
        });
    }
    let art_interactive = home_art_interaction_allowed(bp, ui);
    if warm_home_art && real_pass && action != Some(HomeAction::OpenLibrary)
        && art_interactive && primitives::rect_is_finite(rail)
    {
        // Visible card paint above is unchanged. Do not warm offscreen work on
        // the first root frame, a re-layout pass, or the switch to Library.
        // The rail was laid out at carousel_scroll_x. Translate that exact
        // sample to the clamped target the existing scroller is easing toward.
        let target_shift = carousel_scroll_x - bp.scroller("steam-home-carousel").target;
        let prefetch_focus = if bp.focus.current == Some(go_to_library_id()) {
            Some(model.carousel.len())
        } else {
            focused_index
        };
        prefetch_home_carousel_dual_aspect(
            ui, &layout, &model.carousel, prefetch_focus, rail, target_shift, portrait_art,
        );
    }
    // The lower strip may steal focus in this very pass. Never animate or
    // draw a stale carousel label as a result of registration order.
    let caption_target = caption_target.filter(|(id, ..)| bp.focus.current == Some(*id));
    let focus = caption_target.map(|(id, ..)| id);
    let label_visible = caption_target.is_some_and(|(_, _, card_rect, _)| {
        card_rect.intersect(clip).is_positive() && layout.label_band_rect.intersect(clip).is_positive()
    });
    let caption_motion=label_visible && ui.is_visible() && !input.reduced_motion
        && !bp.is_lock_screen_active() && !hero_motion::power_saver() && super::super::handoff::focused(ui.ctx());
    let moving=caption_motion && art_interactive;
    let visible_existing=caption_motion && home_under_drawer(bp);
    let default_card = focus.is_some() && entry_focus == focus && entry_index == Some(0);
    let (label_t, repaint) = sample_presented_caption(ui.ctx(), caption_visit, focus, label_visible,
        default_card, quiet_caption, input.now, moving, visible_existing);
    if let Some(after) = repaint {
        ui.ctx().request_repaint_after(after);
    }
    if label_visible && label_t > 0.0
        && let Some((_, index, rect, caption)) = caption_target
    {
        paint_focused_carousel_label(
            ui.painter(), layout.label_band_rect, rect, &model.carousel[index],
            label_t, calibrated_css.unwrap_or(s), caption,
        );
    }
    let mut glow_bound = false;
    let uri = if backdrop == HomeBackdropStyle::Off {
        hero_motion::clear(ui.ctx());
        None
    } else {
        let visible = hero_slot.is_some();
        // Keep the previous selection/clock whenever Home can't own focus.
        // Reduced motion still permits a legitimate, immediate card change.
        let selected_focus = focused_index.filter(|_| art_interactive && visible);
        let animate = !input.reduced_motion && !hero_motion::power_saver();
        let mut shapes = Vec::with_capacity(3);
        let hero_focus = selected_focus.or(returned_hero.filter(|_| art_interactive && visible));
        let uri = hero_motion::paint(ui, hero, &model.carousel, hero_focus, portrait_art,
            input.now, layout_css, visible, art_interactive, animate, bp.page_since.to_bits(), &mut shapes);
        if let Some((painter, slot)) = hero_slot {
            // Capsule glow remains a card-focus affordance, independent of the
            // persistent Hero. Do not render a glow under tab/header focus.
            let glow = selected_focus.map(|i| model.carousel[i].app_id)
                .and_then(|app| measured_header.filter(|(owner, ..)| *owner == app))
                .and_then(|(app, featured, origin, card_rect)| {
                    live_capsule_glow(ui, app, featured, origin, layout_css, portrait_art, card_rect)
                });
            glow_bound = glow.is_some();
            shapes.extend(glow);
            match shapes.len() {
                0 => {}
                1 => { painter.set(slot, shapes.pop().expect("one Home backdrop shape")); }
                _ => { painter.set(slot, egui::Shape::Vec(shapes)); }
            }
        }
        uri
    };
    if !glow_bound { clear_home_header_glow(ui.ctx()); }
    sync_home_backdrop(ui.ctx(), &mut bp.home_backdrop, uri);
    result
}

/// Local geometry for the quiet Odin Home friends badge. Delegates directly
/// to the shared `home_scene_paint` helper (`HL_DRIFT = 0`).
fn paint_odin_home_friend_silhouettes(p: &Painter, slot: Rect, color: Color32) {
    home_scene_paint::paint_home_friend_silhouettes(p, slot, color);
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum HomeTabRowStyle {
    Legacy,
    Resting,
    RestingSimplifiedChinese,
    RestingCalibrated,
    NewsPane,
}

impl HomeTabRowStyle {
    fn for_home(resting: bool, simplified_chinese: bool) -> Self {
        if !resting {
            Self::Legacy
        } else if simplified_chinese {
            Self::RestingSimplifiedChinese
        } else {
            Self::Resting
        }
    }
}

fn odin_home_native_zh_label(
    p: &Painter,
    label: &egui::Galley,
    allow_native: bool,
    font_size: f32,
    scale: f32,
) -> Option<std::sync::Arc<egui::Galley>> {
    if !allow_native {
        return None;
    }
    let font = egui::FontId::new(font_size, ui::theme::odin_home_zh_label_family());
    let covered = p.fonts_mut(|f| {
        f.definitions().families.contains_key(&font.family) && f.has_glyphs(&font, &label.job.text)
    });
    if !covered {
        return None;
    }
    let candidate = p.layout_no_wrap(label.job.text.clone(), font, Color32::PLACEHOLDER);
    let size = candidate.size();
    let ink = candidate.mesh_bounds.translate(-size * 0.5);
    let limit = Rect::from_center_size(Pos2::ZERO, label.size() + vec2(2.0 * scale, 4.0 * scale));
    // Compose the measured label once with a real heavier face. Keep the
    // original advance, tab hit and adjoining icons, or retain the old label
    // entirely if the native metrics would spill into them.
    (candidate.rows.len() == 1 && limit.contains_rect(ink) && size.x <= limit.width())
        .then_some(candidate)
}

// One scroll offset and one focus owner for all three Home tabs. Coordinates
// are logical points, not physical pixels; offscreen items remain navigable.
mod home_tab_flow {
    pub(super) fn layout(
        w: f32,
        widths: &[f32],
        gap: f32,
        current: usize,
        prior: f32,
        reveal: bool,
    ) -> Option<(Vec<(f32, f32)>, f32)> {
        if !w.is_finite() || w <= 0.0 || widths.is_empty() {
            return None;
        }
        let mut end = 0.0;
        let mut cells = Vec::with_capacity(widths.len());
        for &natural in widths {
            if !natural.is_finite() || natural <= 0.0 {
                return None;
            }
            let x = if cells.is_empty() {
                0.0
            } else {
                end + gap.max(0.0)
            };
            end = x + natural.min(w);
            cells.push((x, end));
        }
        if end <= w {
            return None;
        }
        let mut offset = if prior.is_finite() { prior } else { 0.0 };
        if reveal {
            let (a, b) = cells[current.min(cells.len() - 1)];
            offset = offset.clamp((b - w).max(0.0), a.max(0.0));
        }
        offset = offset.clamp(0.0, end - w);
        for (a, b) in &mut cells {
            *a -= offset;
            *b -= offset;
        }
        Some((cells, offset))
    }
    #[cfg(test)]
    mod tests {
        use super::*;
        #[test]
        fn localized_tabs_reveal_focused_item_in_both_directions_at_any_scale() {
            for w in [110.25, 320.0, 1280.0 / 1.5, 1280.0] {
                let mut previous = 0.0;
                for current in [0, 1, 2, 1, 0] {
                    let (cells, offset) = layout(
                        w,
                        &[w * 2.0, w * 0.8, w * 0.7],
                        9.0,
                        current,
                        previous,
                        true,
                    )
                    .unwrap();
                    assert!(cells.windows(2).all(|r| r[0].1 < r[1].0));
                    assert!(cells[current].0 >= -0.001 && cells[current].1 <= w + 0.001);
                    let (_, stable) =
                        layout(w, &[w * 2.0, w * 0.8, w * 0.7], 9.0, current, offset, true)
                            .unwrap();
                    assert!((stable - offset).abs() < 0.001);
                    previous = offset;
                }
            }
            assert!(layout(600.0, &[50.0, 100.0, 80.0], 9., 2, 999., true).is_none());
        }
        #[test]
        fn manual_scroll_clamps_and_next_focus_is_revealed() {
            let widths = [220., 200., 100.];
            let (cells, offset) = layout(170., &widths, 10., 0, 1000., false).unwrap();
            assert!((cells[2].1 - 170.).abs() < 0.001);
            let (first, reset) = layout(170., &widths, 10., 0, offset, true).unwrap();
            assert_eq!(reset, 0.0);
            assert_eq!(first[0], (0.0, 170.0));
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn overflow_home_tabs(
    ui: &Ui,
    focus: &mut Focus,
    row: Rect,
    clip: Rect,
    tabs: &[SpTabItem<'_>],
    active: usize,
    s: f32,
    flank: f32,
    minimum_widths: Option<&[f32]>,
) -> Option<Option<usize>> {
    // Reserve shoulder controls in the wide painter when present. On overflow
    // the rail uses the whole row; shoulder input still selects the same tabs.
    let p = ui.painter();
    let font = w::font_bold(16.0 * s);
    let labels: Vec<_> = tabs
        .iter()
        .map(|t| {
            if let Some(n) = t.count.filter(|&n| n > 0) {
                format!("{}  {n}", t.label)
            } else {
                t.label.to_string()
            }
        })
        .collect();
    let widths: Vec<_> = tabs
        .iter()
        .zip(&labels)
        .enumerate()
        .map(|(idx, (tab, label))| {
            (paint::text_width(p, label, font.clone())
                + 32.0 * s
                + if tab.unread_dot { 12.0 * s } else { 0.0 })
            .max(paint::MIN_HIT_TARGET_PX)
            .max(minimum_widths.and_then(|w| w.get(idx)).copied().unwrap_or(0.0))
        })
        .collect();
    let gap = 10.0 * s;
    let room = (row.width() - flank.min(row.width() * 0.25)).max(1.0);
    let owner = focus
        .current
        .and_then(|id| tabs.iter().position(|t| t.id == id));
    let anchor = owner.unwrap_or(active);
    let state = ui.make_persistent_id("home-lower-tabs-horizontal-offset");
    let frame = ui.ctx().cumulative_frame_nr();
    let (old, prev, old_w, old_widths, old_frame) = ui
        .ctx()
        .data(|d| d.get_temp::<(f32, usize, f32, Vec<f32>, u64)>(state))
        .unwrap_or((0., usize::MAX, 0., Vec::new(), frame));
    let layout_changed = old_widths.len() != widths.len()
        || old_widths.iter().zip(&widths).any(|(a, b)| (a - b).abs() > 0.01);
    let returned = frame.saturating_sub(old_frame) > 1;
    let visible = row.intersect(clip).intersect(ui.clip_rect());
    let wheel = ui.input(|i| {
        if ui.is_enabled() && i.pointer.hover_pos().is_some_and(|p| visible.contains(p)) {
            i.smooth_scroll_delta.x
        } else {
            0.
        }
    });
    let reveal = anchor != prev || (old_w - room).abs() > 0.01
        || layout_changed || returned || (owner.is_some() && !focus.by_pointer);
    let Some((cells, offset)) = home_tab_flow::layout(room, &widths, gap, anchor, old - wheel, reveal) else {
        ui.ctx().data_mut(|d| { d.remove::<(f32, usize, f32, Vec<f32>, u64)>(state); });
        return None;
    };
    ui.ctx()
        .data_mut(|d| d.insert_temp(state, (offset, anchor, room, widths, frame)));
    let start = row.center().x - room * 0.5;
    let visible = visible.intersect(Rect::from_min_max(
        pos2(start, row.top()),
        pos2(start + room, row.bottom()),
    ));
    let mut activated = None;
    for (i, ((a, b), tab)) in cells.into_iter().zip(tabs).enumerate() {
        let target = Rect::from_min_max(pos2(start + a, row.top()), pos2(start + b, row.bottom()));
        let hit = focus.item(ui, tab.id, target, visible, Place::Page);
        if hit.activated {
            activated = Some(i);
        }
        if let Some(r) = hit.response {
            // The compact lane may need to elide an exceptionally long count.
            // Its hover text always preserves the current exact data.
            r.on_hover_text(&labels[i]);
        }
        let cell = visible.intersect(target);
        if !cell.is_positive() {
            continue;
        }
        let ink = if hit.focused {
            focus.hide_ring();
            SpPalette::FOCUS_INK
        } else if i == active {
            SpPalette::HIGH_EMPHASIS
        } else {
            SpPalette::GREYNEUTRAL_11
        };
        let painter = p.with_clip_rect(cell);
        if hit.focused {
            painter.rect_filled(
                target,
                primitives::corner_radius(4.0 * s),
                SpPalette::FOCUS_BG,
            );
        }
        let pad = (8.0 * s).min(target.width() * 0.1);
        let dot = if tab.unread_dot {
            (8.0 * s).min(target.width() * 0.15)
        } else {
            0.0
        };
        if dot > 0.0 {
            painter.circle_filled(
                pos2(target.right() - pad - dot * 0.5, target.center().y),
                dot * 0.35,
                SpPalette::BLUE_8,
            );
        }
        // Layout constrains advance, not the glyph mesh. Keep the same
        // hit cell, but never let an elided glyph paint into the dot lane.
        let label_left = target.left() + pad;
        let mut label_right = target.right() - pad - dot;
        if let Some(n) = tab.count.filter(|&n| n > 0) {
            // A long localized label must not consume the live count's lane.
            // In overflow the real count has a compact pill, with its own
            // clip and exact hover value even when the entire count cannot fit.
            let count = n.to_string();
            let count_font = w::font_bold(14.0 * s);
            let available = (label_right - label_left).max(0.0);
            let separation = (4.0 * s).min(available * 0.1);
            let count_pad = (4.0 * s).min(available * 0.1);
            let label_min = (12.0 * s).min(available * 0.25);
            let count_w = (paint::text_width(p, &count, count_font.clone()) + 2.0 * count_pad)
                .min((available - separation - label_min).max(0.0));
            if count_w > 2.0 * count_pad {
                let badge = Rect::from_min_max(
                    pos2(label_right - count_w, target.center().y - (11.0 * s).min(target.height() * 0.5)),
                    pos2(label_right, target.center().y + (11.0 * s).min(target.height() * 0.5)),
                );
                let badge_ink = if hit.focused { Color32::WHITE } else { Color32::from_rgb(187, 190, 193) };
                let badge_bg = if hit.focused { SpPalette::PLAY_GREEN } else { Color32::from_rgb(29, 86, 50) };
                painter.rect_filled(badge, primitives::corner_radius(badge.height() * 0.5), badge_bg);
                let count_box = badge.shrink2(vec2(count_pad, 0.0));
                let count_clip = cell.intersect(count_box);
                if count_clip.is_positive() {
                    paint::line(&painter.with_clip_rect(count_clip), count_box.left_center(),
                        Align2::LEFT_CENTER, &count, count_font, badge_ink, count_box.width());
                }
                label_right = badge.left() - separation;
            }
        }
        let label_clip = cell.intersect(Rect::from_min_max(
            target.min, pos2(label_right, target.bottom()),
        ));
        if label_right > label_left && label_clip.is_positive() {
            paint::line(
                &painter.with_clip_rect(label_clip),
                pos2(label_left, target.center().y),
                Align2::LEFT_CENTER,
                tab.label,
                font.clone(),
                ink,
                label_right - label_left,
            );
        }
    }
    Some(activated)
}

#[derive(Clone, Copy)]
struct HomeTabAddonMetrics {
    gap: f32,
    dot_diameter: f32,
    badge_height: f32,
    badge_pad: f32,
    badge_icon: f32,
    badge_icon_gap: f32,
    count_size: f32,
}

impl HomeTabAddonMetrics {
    fn measured(css: f32) -> Self {
        // Home goldens: 8 CSS px after the label, a 10 px dot, and
        // a 22 px badge with a 16 px icon and a 12 px bold live count.
        Self {
            gap: 8.0 * css,
            dot_diameter: 10.0 * css,
            badge_height: 22.0 * css,
            badge_pad: 5.5 * css,
            badge_icon: 16.0 * css,
            badge_icon_gap: 2.5 * css,
            count_size: 12.0 * css,
        }
    }

    fn legacy(s: f32) -> Self {
        Self {
            gap: 10.0 * s,
            dot_diameter: 12.5 * s,
            badge_height: 27.0 * s,
            badge_pad: 8.0 * s,
            badge_icon: 18.0 * s,
            badge_icon_gap: 5.0 * s,
            count_size: 14.0 * s,
        }
    }

    fn badge_width(self, count_width: f32) -> f32 {
        2.0 * self.badge_pad + self.badge_icon + self.badge_icon_gap + count_width
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct HomeTabTargets {
    focused: bool,
    active: bool,
    hovered: bool,
}

#[derive(Clone, Copy, PartialEq)]
struct HomeTabPaint {
    bg: [f32; 4],
    ink: [f32; 4],
    shadow: f32,
}

impl HomeTabPaint {
    fn target(t: HomeTabTargets) -> Self {
        let bg = if t.focused {
            SpPalette::FOCUS_BG
        } else if t.active && t.hovered {
            // Steam's hovered active pill uses the brighter neutral overlay.
            Color32::from_rgba_unmultiplied(189, 197, 206, 122)
        } else if t.active || t.hovered {
            Color32::from_white_alpha(38)
        } else {
            Color32::TRANSPARENT
        };
        let ink = if t.focused {
            Color32::from_rgb(35, 38, 46)
        } else if t.active || t.hovered {
            Color32::WHITE
        } else {
            Color32::from_rgb(220, 222, 223)
        };
        Self {
            bg: bg.to_array().map(f32::from),
            ink: ink.to_array().map(f32::from),
            shadow: if t.focused { 1.0 } else { 0.0 },
        }
    }

    fn color(channels: [f32; 4]) -> Color32 {
        let [r, g, b, a] = channels.map(|v| v.round() as u8);
        Color32::from_rgba_premultiplied(r, g, b, a)
    }

    fn blend(self, to: Self, bg_t: f32, t: f32) -> Self {
        let lerp = |a, b, t| a + (b - a) * t;
        Self {
            bg: std::array::from_fn(|i| lerp(self.bg[i], to.bg[i], bg_t)),
            ink: std::array::from_fn(|i| lerp(self.ink[i], to.ink[i], t)),
            shadow: lerp(self.shadow, to.shadow, t),
        }
    }
}

#[derive(Clone, Copy)]
struct HomeTabTiming {
    visit: u64,
    now: f64,
    reduced: bool,
}

#[derive(Clone, Copy)]
struct HomeTabMotion {
    visit: u64,
    targets: HomeTabTargets,
    from: HomeTabPaint,
    to: HomeTabPaint,
    started: f64,
    end: f64,
    hover_bg: bool,
}

impl HomeTabMotion {
    fn settled(frame: HomeTabTiming, targets: HomeTabTargets) -> Self {
        let paint = HomeTabPaint::target(targets);
        Self { visit: frame.visit, targets, from: paint, to: paint,
            started: frame.now, end: frame.now, hover_bg: false }
    }

    fn at(self, now: f64) -> HomeTabPaint {
        if now >= self.end || self.from == self.to {
            return self.to;
        }
        let elapsed = (now - self.started).max(0.0);
        let t = hero_motion::css_bezier((elapsed / 0.100).min(1.0) as f32, 0.25, 0.1, 0.25);
        let bg_t = if self.hover_bg {
            hero_motion::css_bezier((elapsed / 0.150).min(1.0) as f32, 0.42, 0.0, 1.0)
        } else { t };
        self.from.blend(self.to, bg_t, t)
    }

    fn sample(&mut self, frame: HomeTabTiming, targets: HomeTabTargets)
        -> (HomeTabPaint, Option<std::time::Duration>)
    {
        if self.visit != frame.visit || frame.reduced || !frame.now.is_finite() || !self.end.is_finite() {
            *self = Self::settled(frame, targets);
            return (self.to, None);
        }
        let now = frame.now.max(self.started);
        if targets != self.targets {
            let to = HomeTabPaint::target(targets);
            if to != self.to {
                let hover_only = self.targets.focused == targets.focused
                    && self.targets.active == targets.active;
                self.from = self.at(now);
                self.to = to;
                self.started = now;
                self.hover_bg = hover_only && self.from.bg != to.bg;
                self.end = now + if self.hover_bg { 0.150 } else { 0.100 };
            }
            self.targets = targets;
        }
        let repaint = (self.from != self.to && now < self.end).then(|| {
            std::time::Duration::from_secs_f64((self.end - now).min(1.0 / 120.0))
        });
        (self.at(now), repaint)
    }
}

fn home_tab_motion_key(ui: &Ui, id: Id) -> Id {
    id.with(("steam-home-sticky-tab-motion", ui.ctx().viewport_id()))
}

fn clear_home_tab_motion(ui: &Ui, tabs: &[SpTabItem<'_>]) {
    let viewport = ui.ctx().viewport_id();
    ui.ctx().data_mut(|d| {
        for tab in tabs {
            d.remove::<HomeTabMotion>(tab.id.with(("steam-home-sticky-tab-motion", viewport)));
        }
    });
}

#[cfg(test)]
#[allow(clippy::too_many_arguments)]
fn draw_odin_home_tab_row(
    ui: &Ui, focus: &mut Focus, row: Rect, clip: Rect, tabs: &[SpTabItem<'_>],
    active: usize, family: GlyphFamily, scale: f32, style: HomeTabRowStyle,
) -> Option<usize> {
    draw_odin_home_tab_row_with_motion(ui, focus, row, clip, tabs, active, family, scale, style, None)
}

// Odin's normal populated Home has a quiet three-item legend. Stick to the
// existing tab IDs, focus host and actions; the lower footer still advertises
// shoulder switching when it applies.
#[allow(clippy::too_many_arguments)]
fn draw_odin_home_tab_row_with_motion(
    ui: &Ui,
    focus: &mut Focus,
    row: Rect,
    clip: Rect,
    tabs: &[SpTabItem<'_>],
    active: usize,
    family: GlyphFamily,
    scale: f32,
    style: HomeTabRowStyle,
    motion: Option<HomeTabTiming>,
) -> Option<usize> {
    if !primitives::rect_is_finite(row) || tabs.is_empty() {
        clear_home_tab_motion(ui, tabs);
        return None;
    }
    let s = primitives::sanitize_scale(scale);
    let p = ui.painter().with_clip_rect(row.intersect(clip));
    let p = &p;
    // The first-screen legend and the pinned pane are different states.
    // The pinned pane uses measured 34px pills (`home.tab.*.default`), while
    // `RestingCalibrated` uses the exact 12px/26px-gap first-screen legend
    // (`home.topbar.default.layout.json` nodes 64-70).
    let news = style == HomeTabRowStyle::NewsPane;
    let motion = motion.filter(|_| news && tabs.len() == 3);
    if motion.is_none() {
        clear_home_tab_motion(ui, tabs);
    }
    let cal_resting = style == HomeTabRowStyle::RestingCalibrated;
    let css = if cal_resting { s } else { super::chrome::home_css_unit(s) };
    let tab_gap = if news {
        2.0 * css
    } else if cal_resting {
        26.0 * css
    } else {
        31.0 * s
    };
    let measured = HomeTabAddonMetrics::measured(css);
    let slot_addon = if news || cal_resting { measured } else { HomeTabAddonMetrics::legacy(s) };
    let resting = matches!(
        style,
        HomeTabRowStyle::Resting
            | HomeTabRowStyle::RestingSimplifiedChinese
            | HomeTabRowStyle::RestingCalibrated
    );
    // Match the first-screen marker boxes without resizing the established
    // localized focus slots or changing the painter for the pinned pane.
    let ink_addon = if resting { measured } else { slot_addon };
    let badge_h = ink_addon.badge_height.min(row.height());
    let label_font = w::font_bold(if news || cal_resting { 12.0 * css } else { 16.0 * s });
    let count_font = w::font_bold(slot_addon.count_size);

    let tracking = if news || cal_resting { 0.5 * css } else { 0.0 };
    let count_lh = (news || cal_resting).then_some(10.0 * css);

    struct TabRun {
        label: std::sync::Arc<egui::Galley>,
        count: Option<std::sync::Arc<egui::Galley>>,
        content_w: f32,
        pill_w: f32,
    }
    let runs: Vec<_> = tabs.iter().map(|tab| {
        let label = if tracking > 0.0 {
            home_tracked_no_wrap(p, tab.label.to_string(), label_font.clone(), tracking, None)
        } else {
            p.layout_no_wrap(tab.label.to_string(), label_font.clone(), Color32::PLACEHOLDER)
        };
        let count = tab.count.filter(|&n| n > 0).map(|n| {
            if tracking > 0.0 {
                home_tracked_no_wrap(p, n.to_string(), count_font.clone(), tracking, count_lh)
            } else {
                p.layout_no_wrap(n.to_string(), count_font.clone(), Color32::PLACEHOLDER)
            }
        });
        let badge_w = count.as_ref().map_or(0.0, |g| {
            slot_addon.badge_width(g.size().x)
        });
        let content_w = label.size().x
            + if tab.unread_dot { slot_addon.gap + slot_addon.dot_diameter } else { 0.0 }
            + if badge_w > 0.0 { slot_addon.gap + badge_w } else { 0.0 };
        let pad_css = if tab.unread_dot || badge_w > 0.0 { 24.0 } else { 32.0 };
        let pill_w = content_w + pad_css * css;
        TabRun { label, count, content_w, pill_w }
    }).collect();
    let widths: Vec<_> = runs.iter()
        .map(|r| if news { r.pill_w.max(paint::MIN_HIT_TARGET_PX) } else { r.content_w })
        .collect();
    let total_w = widths.iter().sum::<f32>()
        + tab_gap * (tabs.len().saturating_sub(1) as f32);
    if let Some(action) = overflow_home_tabs(ui, focus, row, clip, tabs, active, s,
        if news { 96.0*s } else { 0.0 }, news.then_some(widths.as_slice())) {
        clear_home_tab_motion(ui, tabs);
        return action;
    }
    let cy = row.center().y + if news || cal_resting { 0.0 } else { 3.0 * s };
    if news {
        use super::glyphs::{self, GlyphStyle, SteamGlyph};
        let h = (20.5 * css).min(row.height() * 0.72);
        for (left, pad, key) in [(true, SteamGlyph::Lb, "F6"), (false, SteamGlyph::Rb, "F7")] {
            let glyph = if matches!(family, GlyphFamily::Keyboard) { SteamGlyph::KeyCap(key) } else { pad };
            let width = glyphs::measure_glyph(p, glyph, family, h, s);
            let x = if left { row.left() } else { row.right()-width };
            glyphs::paint_glyph(p, Rect::from_min_size(pos2(x,cy-h*0.5),vec2(width,h)),
                glyph, family, GlyphStyle::FooterLight, s);
        }
    }
    let mut slot_x = row.center().x - total_w * 0.5;
    let mut activated = None;
    let mut registered = Vec::with_capacity(tabs.len());
    for (idx, (tab, run)) in tabs.iter().zip(runs).enumerate() {
        let slot_w = widths[idx];
        let width = if news { slot_w } else { (run.content_w + 12.0 * s).max(paint::MIN_HIT_TARGET_PX) };
        let height = (44.0 * s).max(paint::MIN_HIT_TARGET_PX).min(row.height());
        let center = pos2(slot_x + slot_w * 0.5, cy);
        let target = Rect::from_center_size(center, vec2(width, height)).intersect(row);
        let pill = Rect::from_center_size(center, vec2(run.pill_w, (34.0 * css).min(height)))
            .intersect(target);
        let x = if news { pill.left() + 16.0 * css } else { slot_x };
        let hit = focus.item(ui, tab.id, target, clip.intersect(row), Place::Page);
        if hit.activated {
            activated = Some(idx);
        }
        let hovered = hit.response.as_ref().is_some_and(egui::Response::hovered);
        if let Some(response) = hit.response {
            response.on_hover_cursor(egui::CursorIcon::PointingHand);
        }
        registered.push((idx, tab, run, target, pill, x, hovered));
        slot_x += slot_w + tab_gap;
    }
    // Register all targets before painting; a later pointer item can own this pass.
    let current = focus.current;
    if cal_resting && tabs.len() == 3 && tabs.iter().all(|tab| current != Some(tab.id)) {
        paint_home_lower_tabs_legend_shared(
            p,
            row.center().x,
            cy,
            css,
            [tabs[0].label, tabs[1].label, tabs[2].label],
            tabs[0].unread_dot,
            tabs[1].count,
        );
        return activated;
    }
    for (idx, tab, run, target, pill, x, hovered) in registered {
        let focused = current == Some(tab.id);
        if focused { focus.hide_ring(); }
        let ink = if news {
            // The focus host locates the pointer for future pad navigation,
            // but a hover-only selection is not Steam's gpfocus state.
            let targets = HomeTabTargets {
                focused: focused && !focus.by_pointer,
                active: idx == active,
                hovered,
            };
            let (pixel, wake) = if let Some(frame) = motion {
                let key = home_tab_motion_key(ui, tab.id);
                ui.ctx().data_mut(|d| {
                    d.get_temp_mut_or_insert_with(key, || HomeTabMotion::settled(frame, targets))
                        .sample(frame, targets)
                })
            } else {
                (HomeTabPaint::target(targets), None)
            };
            if pill.intersect(p.clip_rect()).is_positive() {
                if let Some(wake) = wake { ui.ctx().request_repaint_after(wake); }
                home_scene_paint::paint_home_tab_pill_shadow(p, pill, css, pixel.shadow);
                let bg = HomeTabPaint::color(pixel.bg);
                if bg.a() != 0 {
                    p.rect_filled(pill, primitives::corner_radius(pill.height() * 0.5), bg);
                }
            }
            HomeTabPaint::color(pixel.ink)
        } else if focused {
            p.rect_filled(target, primitives::corner_radius(3.0 * s), SpPalette::FOCUS_BG);
            SpPalette::FOCUS_INK
        } else if cal_resting {
            Color32::from_rgb(169, 171, 174)
        } else if idx == active {
            SpPalette::GREYNEUTRAL_12
        } else {
            Color32::from_rgb(173, 181, 185)
        };
        let label_w = run.label.size().x;
        let native = odin_home_native_zh_label(
            p, &run.label, style == HomeTabRowStyle::RestingSimplifiedChinese && !focused,
            label_font.size, s,
        );
        if let Some(native) = native {
            let pos = Align2::CENTER_CENTER.anchor_size(pos2(x + label_w * 0.5, cy), native.size()).min;
            p.galley(pos, native, ink);
        } else {
            let pos = Align2::LEFT_CENTER.anchor_size(pos2(x, cy), run.label.size()).min;
            p.galley(pos, run.label, ink);
        }
        let mut right = x + label_w;
        if tab.unread_dot {
            right += ink_addon.gap;
            let d = ink_addon.dot_diameter;
            paint_odin_news_dot(&p, right, cy, d, news);
            right += d;
        }
        if let Some(count) = run.count {
            let count = if resting {
                if tracking > 0.0 {
                    home_tracked_no_wrap(
                        p,
                        count.job.text.clone(),
                        w::font_bold(ink_addon.count_size),
                        tracking,
                        count_lh,
                    )
                } else {
                    p.layout_no_wrap(count.job.text.clone(), w::font_bold(ink_addon.count_size), Color32::PLACEHOLDER)
                }
            } else {
                count
            };
            let badge = Rect::from_min_size(
                pos2(right + ink_addon.gap, cy - badge_h * 0.5),
                vec2(ink_addon.badge_width(count.size().x), badge_h),
            );
            let reference = style != HomeTabRowStyle::Legacy && !focused;
            let focused_pane_badge = news && focused && !focus.by_pointer;
            // Official `home.tab.friends.default.layout.json` nodes 111-115:
            // when the Friends tab pill is focused (white `#FFFFFF` pill), the
            // online count pill switches to bright Steam green `#59BF40` with
            // pure white icon & count ink.
            let badge_ink = if focused_pane_badge {
                Color32::WHITE
            } else if news {
                Color32::from_rgb(220, 222, 223)
            } else if reference {
                Color32::from_rgb(187, 190, 193)
            } else {
                Color32::from_rgb(183, 208, 190)
            };
            let badge_bg = if focused_pane_badge {
                SpPalette::PLAY_GREEN
            } else if news {
                Color32::from_rgb(35, 108, 57)
            } else {
                Color32::from_rgb(29, 86, 50)
            };
            p.rect_filled(badge, primitives::corner_radius(badge_h * 0.5), badge_bg);
            let icon_w = ink_addon.badge_icon;
            let icon_center = pos2(badge.left() + ink_addon.badge_pad + 0.5 * icon_w, cy);
            if reference || focused_pane_badge {
                let icon = Rect::from_center_size(icon_center, vec2(icon_w, icon_w));
                // The pinned pane is not dimmed like the first-screen legend.
                let icon_ink = if news { badge_ink } else { Color32::from_rgb(169, 171, 174) };
                paint_odin_home_friend_silhouettes(p, icon, icon_ink);
            } else {
                p.text(icon_center, Align2::CENTER_CENTER, icons::USERS, w::font(icon_w), badge_ink);
            }
            let count_x = badge.left() + ink_addon.badge_pad + icon_w + ink_addon.badge_icon_gap;
            let count_pos =
                Align2::LEFT_CENTER.anchor_size(pos2(count_x, cy), count.size()).min;
            p.galley(count_pos, count, badge_ink);
        }
    }
    activated
}

#[allow(clippy::too_many_arguments)]
fn draw_lower_tabs(
    bp: &mut BigPicture,
    ui: &mut Ui,
    input: &HomeDrawInput,
    model: &HomeModel,
    tab_bar_top: f32,
    strip_avail_w: f32,
    mut action: Option<HomeAction>,
    news_unit: Option<f32>,
    calibrated_css: Option<f32>,
    portrait_art: Option<gap15::PortraitArt<'_>>,
    other_pad_input: bool,
    account: Option<(SteamId, u64)>,
    fresh_confirm: bool,
    friend_online: bool,
    favorite_view: FavoriteRailView,
    recs_notice: HomeRecsNotice,
) -> (f32, Option<HomeAction>) {
    let view = input.view;
    let top = input.top;
    let s = primitives::sanitize_scale(input.scale);
    let cal_css = calibrated_css.filter(|_| input.odin_recents && !model.carousel.is_empty());
    let clip = ui.clip_rect();
    // 5. Lower Centered 3-Tab Strip (`What's New` / `Friends` / `Recommended`) flanked by `[LB]`/`[RB]`.
    let bands = news_unit.filter(|_| model.active_tab == HomeTab::WhatsNew && model.show_whats_new)
        .and_then(|u| gap16::NewsBands::fit(view.width(), u).map(|g| (u,g)));
    let (content_left, content_w) = if let Some(css) = cal_css {
        let side = (38.0 * css).min(view.width() * 0.08);
        (view.left() + side, (view.width() - 2.0 * side).max(1.0))
    } else {
        let w = bands.map_or_else(|| strip_avail_w.min(SpMetrics::CONTENT_MAX_WIDTH * s), |(_, g)| g.width);
        let l = bands.map_or(view.center().x - w * 0.5, |(_, g)| view.left() + g.side);
        (l, w)
    };
    let odin_tabs = input.odin_recents && model.installed_ready && !model.carousel.is_empty();
    // Retain the underlying first-screen legend while a side drawer owns input.
    let resting_badge =
        home_visuals_enabled(bp, ui) && !show_recents_heading(odin_tabs, model.installed_ready, view.top() - top);
    let scrolled_to_lower = view.top() - top > 1.0;
    let lower_pane_active = cal_css.is_some()
        && odin_tabs
        && (scrolled_to_lower || bp.focus.current.is_some_and(|id| model.lower_pane_focus(id) || observed_news_focus(ui.ctx(), model, id)));
    let news_focus = lower_pane_active
        || (bands.is_some() && bp.focus.current.is_some_and(|id| model.news_feed_focus(id) || observed_news_focus(ui.ctx(), model, id)));

    // Official `home.topbar.default.layout.json` centers the resting 3-tab
    // legend at `cy = 695.5 CSS` (`tab_bar_top + 19.5 CSS`), while all 3
    // pinned lower-tab goldens (`home.tab.*.default.layout.json` node 108)
    // expand the sticky tab header to `58 CSS` (`y = 40..98 CSS`, pill
    // `52..86 CSS`, content `+8 CSS` below at `y = 106 CSS`).
    let tab_bar_h = if let Some(css) = cal_css {
        if lower_pane_active {
            (58.0 * css).max(paint::MIN_HIT_TARGET_PX)
        } else {
            (39.0 * css).max(paint::MIN_HIT_TARGET_PX)
        }
    } else {
        bands.map_or_else(|| home_tab_bar_height(s), |(_, g)| g.tab_h)
    };
    let effective_tab_top = if let Some(css) = cal_css.filter(|_| !lower_pane_active) {
        (tab_bar_top + 19.5 * css) - tab_bar_h * 0.5
    } else {
        tab_bar_top
    };
    let tab_bar_rect =
        Rect::from_min_size(pos2(content_left, effective_tab_top), vec2(content_w, tab_bar_h));

    let show_news_dot = home_news_unread_dot(ui.ctx(), view, model.show_whats_new, &model.news);
    let tab_labels = HomeTab::ALL.map(HomeTab::label);
    let tab_items: [SpTabItem<'_>; 3] = std::array::from_fn(|i| {
        let tab = HomeTab::ALL[i];
        SpTabItem {
            id: tab.id(),
            label: tab_labels[i].as_str(),
            count: match tab {
                HomeTab::Friends if model.online_friends_count > 0 => Some(model.online_friends_count),
                _ => None,
            },
            unread_dot: matches!(tab, HomeTab::WhatsNew) && show_news_dot,
        }
    });

    if news_focus {
        let pane_pad = cal_css.map(|css| 10.0 * css).or_else(|| bands.map(|(u, _)| 10.0 * u)).unwrap_or(0.0);
        let pane_top = (tab_bar_top - pane_pad).max(view.top());
        let pane = Rect::from_min_max(pos2(view.left(), pane_top), view.max);
        let pane_clip = clip.intersect(view).intersect(pane);
        if pane_clip.is_positive() {
            if cal_css.is_some() {
                // Official SteamOS lower tabs (`home.tab.{newsinfo,friends,recommended}.default.png`)
                // retain BasicHome's full-screen radial canvas `#060A0E -> #0E141B` instead of
                // flattening to a solid color.
                let full_screen = ui.ctx().content_rect();
                let canvas = if primitives::rect_is_finite(full_screen) && full_screen.is_positive() {
                    full_screen
                } else {
                    view
                };
                home_scene_paint::paint_home_radial_backplate(&ui.painter().with_clip_rect(pane_clip), canvas);
            } else {
                ui.painter()
                    .with_clip_rect(clip.intersect(view))
                    .rect_filled(pane, CornerRadius::ZERO, Color32::from_rgb(12, 16, 20));
            }
        }
    }
    let row_style = if news_focus {
        HomeTabRowStyle::NewsPane
    } else if cal_css.is_some() && resting_badge {
        HomeTabRowStyle::RestingCalibrated
    } else {
        HomeTabRowStyle::for_home(
            resting_badge, i18n::language() == i18n::Lang::SimplifiedChinese,
        )
    };
    let tab_s = match (cal_css, row_style) {
        (Some(css), HomeTabRowStyle::RestingCalibrated) => css,
        (Some(css), _) => css * (1.50 / 1.42),
        (None, _) => s,
    };
    // The in-flow tab rectangle remains the layout/anchor reference. Only its
    // visual and hit rectangle sticks; the store banner and stories still scroll.
    let odin_news = odin_tabs && home_visuals_enabled(bp, ui) && model.active_tab == HomeTab::WhatsNew;
    let rail = if let Some(css) = cal_css.filter(|_| odin_tabs) {
        NewsRail::calibrated(content_left, content_w, css)
    } else {
        NewsRail::layout(content_left, content_w, s, odin_news.then_some(view),
            bands.map(|(_, g)| g))
    };
    let allow_sticky = rail.odin && (odin_news || cal_css.is_some());
    let (visible_tabs, feed_clip) = if allow_sticky {
        rail.sticky_strip(tab_bar_rect, view, clip)
    } else {
        (tab_bar_rect, clip)
    };
    let sticky = visible_tabs != tab_bar_rect;
    if sticky {
        let backing = Rect::from_min_max(view.min, pos2(view.right(), visible_tabs.bottom()));
        if let Some(css) = cal_css {
            home_scene_paint::paint_home_sticky_tab_backdrop(
                &ui.painter().with_clip_rect(clip.intersect(view)),
                backing,
                css,
            );
        } else {
            let color = if bands.is_some() {
                Color32::from_rgb(12, 16, 20)
            } else {
                SpPalette::GREYNEUTRAL_2
            };
            ui.painter().rect_filled(backing, CornerRadius::ZERO, color);
        }
    }
    let activated = if odin_tabs {
        draw_odin_home_tab_row_with_motion(
            ui, &mut bp.focus, visible_tabs, clip, &tab_items, model.active_tab.index(),
            input.glyph_family, tab_s, row_style,
            Some(HomeTabTiming {
                visit: bp.page_since.to_bits(),
                now: input.now,
                reduced: input.reduced_motion,
            }),
        )
    } else if let Some(action) = overflow_home_tabs(ui, &mut bp.focus, visible_tabs, clip,
        &tab_items, model.active_tab.index(), s, 96.0*s, None) { action
    } else {
        primitives::sp_tab_bar(
            ui, &mut bp.focus, visible_tabs, clip, &tab_items, model.active_tab.index(),
            input.glyph_family, s,
        )
    };
    if let Some(tour) = bp.home_replay.as_mut() {
        capture_replay_target(tour, &bp.focus, ui.ctx().cumulative_pass_nr(), visible_tabs, clip.intersect(view));
    }
    if let Some(idx) = activated && action.is_none() && bp.home_replay.is_none() {
        action = Some(HomeAction::SelectTab(HomeTab::from_index(idx)));
    }

    // The ordinary first screen does not show a hard rule below the legend.
    // Keep the reserved divider space and show the previous divider when
    // scrolling to the lower panel or using another presentation.
    if !sticky && bands.is_none() && cal_css.is_none() && (!odin_tabs || view.top() - top > 1.0) {
        let divider_rect = Rect::from_min_size(
            pos2(content_left, tab_bar_rect.bottom() + 4.0 * s),
            vec2(content_w, (1.0 * s).max(1.0)),
        );
        primitives::sp_gradient_divider(
            ui.painter(),
            divider_rect,
            SpPalette::GREYNEUTRAL_8.gamma_multiply(0.65),
        );
    }

    // 6. Active Lower Tab Content Strip. Clip images, text, pointer hits and rings
    // below the pinned tabs together, without creating a separate page scroller.
    if sticky { ui.set_clip_rect(feed_clip); }
    let panel_s = cal_css.unwrap_or(s);
    let prior_action = action;
    let body_rect = feed_clip.intersect(view);
    let switch = home_lower_motion_switch(model.active_tab, prior_action, input.lb, input.rb);
    let motion_scope = account.filter(|(owner, _)| *owner != 0)
        .filter(|_| !input.reduced_motion && home_art_interaction_allowed(bp, ui))
        .map(|account| Id::unique(("home-lower-motion", bp.page_focus_epoch, account, s.to_bits())));
    let interrupted = other_pad_input || fresh_confirm || input.start
        || super::content_transition::pointer_or_key(ui.ctx())
        || (prior_action.is_some() && switch.is_none());
    let (mut lower_motion, block_pointer) = super::content_transition::BodyPaint::begin(
        ui, Id::unique(("home-lower-motion", ui.ctx().viewport_id())), motion_scope, None,
        view, body_rect, input.now, model.active_tab.index() as u32, switch, interrupted,
    );
    if let Some(motion) = lower_motion.as_mut() {
        // Titles, names, prices, avatars and identifiers can be viewer scoped.
        // Keep the live body paint on this pass for a continuous redirect,
        // without ever capturing or replaying those shapes in another pass.
        motion.forbid_retaining_snapshot();
    }
    let pane_animated = lower_motion.is_some() || block_pointer;
    home_pane_prepare_body(ui,model);
    let (panel_top, panel_h) = {
    // A new pointer contact can be based on previously translated ink. On
    // that frame snap and fence pointer activation, as the library does.
    let mut disabled_body;
    let ui = if block_pointer {
        disabled_body = ui.new_child(egui::UiBuilder::new().max_rect(ui.max_rect()).disabled());
        disabled_body.set_clip_rect(feed_clip);
        &mut disabled_body
    } else { &mut *ui };
    let mut panel_top = if let Some(css) = cal_css {
        tab_bar_rect.bottom() + if lower_pane_active { 8.0 } else { 20.0 } * css
    } else {
        home_lower_panel_top(tab_bar_rect.bottom(), s, !model.carousel.is_empty())
    };
    if let Some(css) = calibrated_css.filter(|_| input.odin_recents
        && model.active_tab == HomeTab::WhatsNew && model.show_whats_new)
    {
        bp.steam_home_navigation.news_anchor = Some((tab_bar_top - top).max(0.0));
        let banner = Rect::from_min_size(
            pos2(content_left, panel_top),
            vec2(content_w, 215.0 * css),
        );
        if paint_news_store_entry(bp, ui, banner, feed_clip, css, s) && action.is_none() {
            action = Some(HomeAction::OpenStore);
        }
        panel_top = banner.bottom() + 24.0 * css;
    } else if let Some((u, g)) = bands {
        bp.steam_home_navigation.news_anchor = Some(gap16::anchor(tab_bar_top, top, u));
        let banner = Rect::from_min_size(pos2(content_left, tab_bar_rect.bottom()+g.tab_gap),
            vec2(content_w,g.banner_h));
        if paint_news_store_entry(bp, ui, banner, feed_clip, u, s) && action.is_none() {
            action = Some(HomeAction::OpenStore);
        }
        panel_top = banner.bottom()+g.row_gap;
    }
    let (mut panel_h, panel_action) = match model.active_tab {
        HomeTab::WhatsNew => draw_whats_new_panel(
            rail,
            bp,
            ui,
            panel_top,
            feed_clip,
            model,
            input.reduced_motion,
            panel_s,
        ),
        HomeTab::Friends => draw_home_friends(
            bp, ui, content_left, panel_top, content_w, feed_clip, model,
            cal_css, portrait_art, input.reduced_motion, s, view, friend_online, favorite_view,
            !pane_animated && !interrupted && prior_action.is_none() && !input.lb && !input.rb,
        ),
        HomeTab::Recommended => {
            let entry = Rect::from_min_size(
                pos2(content_left, panel_top),
                vec2(content_w, 150.0 * panel_s),
            );
            let open = paint_recommended_discovery_entry(bp, ui, entry, feed_clip.intersect(view), model, panel_s);
            let shelf_top = entry.bottom() + 20.0 * panel_s;
            let (height, shelf_action) = draw_recommended_panel(
                bp, ui, content_left, shelf_top, content_w, feed_clip, model,
                cal_css.is_some(), input.reduced_motion, panel_s,
            );
            (shelf_top - panel_top + height, open.then_some(HomeAction::OpenDiscoveryQueue).or(shelf_action))
        },
    };
    if action.is_none() {
        action = panel_action;
    }

    // Each continuation has its own source; an empty news feed does not hide the shelf.
    for (key, cards, wide_art) in model.news_continuations() {
        let heading = if key == NEWS_SPECIALS { t!("Specials") } else if wide_art { t!("Popular with your friends") } else { t!("Recently updated") };
        panel_h += 24.0 * panel_s;
        let (height, next) = news_continuation(bp, ui, rail, panel_top + panel_h,
            feed_clip, key, &heading, cards, wide_art, panel_s);
        panel_h += height;
        if action.is_none() { action = next; }
    }
    if model.active_tab == HomeTab::WhatsNew {
        let notice = match &model.specials {
            HomeSpecials::Inactive => None,
            HomeSpecials::Loading => Some(t!("Loading…")),
            HomeSpecials::Offline => Some(t!("Offline")),
            HomeSpecials::Unavailable => Some(t!("Unavailable")),
            HomeSpecials::Ready(cards) if cards.is_empty() => Some(t!("Nothing here yet")),
            HomeSpecials::Ready(_) => None,
        };
        if let Some(notice) = notice {
            panel_h += 24.0 * panel_s;
            let p = ui.painter_at(feed_clip);
            paint::line(&p, pos2(rail.left, panel_top + panel_h), Align2::LEFT_TOP,
                t!("Specials"), w::font_medium(18.0 * panel_s), SpPalette::HIGH_EMPHASIS, rail.width);
            panel_h += 32.0 * panel_s;
            panel_h += paint_lower_empty_notice(&p, rail.left, panel_top + panel_h, rail.width, notice, panel_s);
        }
    }
    if model.active_tab == HomeTab::Recommended && model.recommended.is_empty()
        && recs_notice.status == HomeRecsStatus::ConfirmedEmpty
    {
        panel_h += paint_lower_empty_notice(&ui.painter_at(feed_clip),
            content_left, panel_top + panel_h, content_w, t!("Nothing here yet"), panel_s);
    }
    if let Some(label) = recs_notice.status.label() {
        panel_h += 8.0 * panel_s;
        if model.active_tab == HomeTab::Recommended
            && model.recommended.iter().all(|card| card.owned_play_next)
        {
            // Keep short "Loading" and "Offline" readouts tied to their
            // own source, not to the independent Discovery Queue.
            paint::line(&ui.painter_at(feed_clip), pos2(content_left, panel_top + panel_h),
                Align2::LEFT_TOP, t!("Store recommendations"), w::font_medium(18.0 * panel_s),
                Color32::WHITE, content_w);
            panel_h += 26.0 * panel_s;
        }
        let (status_h, retry) = paint_store_recs_notice(
            bp, ui, content_left, panel_top + panel_h, content_w, feed_clip,
            label, recs_notice.retry, panel_s, action.is_some() || pane_animated,
        );
        panel_h += status_h;
        if action.is_none() { action = retry; }
    }
    if let Some(motion) = lower_motion {
        // A real tab-selection edge may itself be pointer/confirm input.
        // Preserve the old start allowance for that edge only; an unrelated
        // action or interruption still retires this paint immediately.
        motion.finish(ui, action != prior_action || (interrupted && switch.is_none()));
    }
    if block_pointer { action = prior_action; }
    (panel_top, panel_h)
    };
    if sticky {
        ui.set_clip_rect(clip);
        if let Some(css) = cal_css {
            let backing = Rect::from_min_max(view.min, pos2(view.right(), visible_tabs.bottom()));
            home_scene_paint::paint_home_sticky_tab_fade(
                &ui.painter().with_clip_rect(clip.intersect(view)),
                backing,
                css,
            );
        }
    }

    if news_menu::blocking(ui.ctx()) || !home_art_interaction_allowed(bp, ui) {
        bp.steam_home_navigation.confirm_pass = None;
    }
    bp.steam_home_navigation.lower_top = Some(tab_bar_rect.top());
    let options = model.focused_options_target(bp.focus.current).filter(|_| {
        bp.focus.focused().is_some_and(|(rect, _)| rect.intersect(clip).is_positive())
    });
    bp.steam_home_navigation.options = options;
    bp.steam_home_navigation.news_options = news_menu::option_focus(ui.ctx(), bp.focus.current);
    if input.start && ui.is_enabled() && action.is_none() {
        action = options.map(|(_, app_id)| HomeAction::OpenOptions(app_id));
    }

    let mut total_height = (panel_top + panel_h - top + 36.0 * panel_s).max(view.height());
    if let Some(a) = bp.steam_home_navigation.news_anchor { total_height = total_height.max(a + view.height()); }
    let selecting = matches!(action, Some(HomeAction::SelectTab(tab)) if tab != model.active_tab);
    // A tab click/shoulder is itself explicit selection; other directions,
    // actions and pointer/wheel motion retire, rather than replay, a restore.
    let explicit = other_pad_input || input.start || bp.focus.last_dir.is_some()
        || ((input.lb || input.rb) && fresh_confirm)
        || (!selecting && (fresh_confirm || super::content_transition::pointer_or_key(ui.ctx())));
    // An action/menu or translated body can supersede the painted cards later in this pass.
    if pane_animated || action.is_some() || input.lb || input.rb || news_menu::blocking(ui.ctx())
        || !home_art_interaction_allowed(bp, ui) {
        cancel_news_unread_paint(ui.ctx());
    }
    home_pane_finish_body(bp,ui,model,body_rect,panel_s,total_height,view,input.now,
        action,input.lb || input.rb || selecting,explicit,pane_animated);
    (total_height, action.filter(|_| ui.is_enabled()))
}

// ---------- Internal Painting Helpers ----------

#[cfg(test)]
fn home_big_art_stage_height(viewport_height: f32, scale: f32) -> f32 {
    home_scene_paint::big_art_stage_height(
        viewport_height, super::chrome::home_css_unit(primitives::sanitize_scale(scale)))
}

#[cfg(test)]
fn home_hero_mesh(texture: egui::load::SizedTexture, rect: Rect, clip: Rect) -> Option<Mesh> {
    home_scene_paint::big_art_mesh(texture.id, texture.size, rect, rect, clip)
}

/// At most one small derivative. The weak source identifies the currently
/// decoded bytes without retaining a full-size image or a foreign game's glow.
#[derive(Clone)]
struct HomeHeaderGlow {
    app: AppId,
    featured: bool,
    source: std::sync::Weak<egui::ColorImage>,
    handle: egui::TextureHandle,
}

fn home_header_glow_cache_id() -> Id {
    Id::unique("steam-home-header-glow")
}

fn clear_home_header_glow(ctx: &egui::Context) {
    ctx.data_mut(|d| { d.remove::<HomeHeaderGlow>(home_header_glow_cache_id()); });
}

/// Unlike an iterator's find_map, a pending higher tier stops the lookup:
/// a lower-tier image may already be in cache, but is not the selected art.
fn first_ready_glow_image(
    urls: &[String],
    featured: bool,
    mut poll: impl FnMut(&str) -> Option<egui::load::ImagePoll>,
) -> Option<std::sync::Arc<egui::ColorImage>> {
    for uri in urls {
        match poll(uri) {
            Some(egui::load::ImagePoll::Pending { .. }) => return None,
            Some(egui::load::ImagePoll::Ready { image }) => {
                let [width, height] = image.size;
                let valid = if featured {
                    matches!(image.size, [460, 215] | [920, 430])
                } else {
                    width > 0 && width < height
                };
                if valid { return Some(image); }
            }
            None => {}
        }
    }
    None
}

fn live_capsule_glow(
    ui: &Ui,
    app: AppId,
    featured: bool,
    origin: Pos2,
    css: f32,
    portrait_art: Option<gap15::PortraitArt<'_>>,
    card_rect: Rect,
) -> Option<egui::Shape> {
    if app == 0 || !origin.x.is_finite() || !origin.y.is_finite() || !css.is_finite() || css <= 0.0 {
        return None;
    }
    let ctx = ui.ctx();
    let lookup = if featured {
        gap15::header_art(ui, portrait_art, app, card_rect)
    } else {
        gap15::portrait_art(ui, portrait_art, app, card_rect)
    };
    // Respect the same localized/custom/portrait-only order as its card.
    // A not-yet-resolved owner/local probe isn't permission to query an
    // unsized generic remote capsule for a different ambient field.
    if lookup.pending.is_pending() {
        return None;
    }
    let image = first_ready_glow_image(&lookup.urls, featured, |uri|
        ctx.try_load_image(uri, egui::load::SizeHint::default()).ok())?;
    let id = home_header_glow_cache_id();
    let source = std::sync::Arc::downgrade(&image);
    let cached = ctx.data(|d| d.get_temp::<HomeHeaderGlow>(id));
    let texture = if let Some(cached) = cached.filter(|c| c.app == app && c.featured == featured && c.source.ptr_eq(&source)) {
        cached.handle.id()
    } else {
        let glow = if featured {
            home_scene_paint::header_glow(image.size, &image.pixels)?
        } else {
            home_scene_paint::portrait_glow(image.size, &image.pixels)?
        };
        let handle = ctx.load_texture("steam-home-header-glow", glow, egui::TextureOptions::LINEAR);
        let texture = handle.id();
        ctx.data_mut(|d| d.insert_temp(id, HomeHeaderGlow { app, featured, source, handle }));
        texture
    };
    Some(if featured {
        home_scene_paint::header_glow_shape(texture, origin, css)
    } else {
        home_scene_paint::portrait_glow_shape(texture, origin, css)
    })
}

fn home_hero_uri(url: &str, logical_size: egui::Vec2, pixels_per_point: f32) -> String {
    let density = if pixels_per_point.is_finite() && pixels_per_point > 0.0 {
        pixels_per_point
    } else {
        1.0
    };
    let pixels = logical_size * density;
    // Bound the still decode, not the draw. Contain keeps the full source
    // aspect ratio for the mesh's single cover crop and its anchored mask.
    w::sized_url(url, vec2(pixels.x.clamp(1.0, 2048.0), pixels.y.clamp(1.0, 1536.0)), false)
}

#[cfg(test)]
fn paint_focused_home_hero(
    ui: &Ui, rect: Rect, urls: &[String], paint: impl FnOnce(Mesh),
) -> Option<String> {
    let (texture, uri, _) = hero_motion::poll_urls(ui, rect, urls);
    if let Some(mesh) = texture.and_then(|tex| home_hero_mesh(tex, rect, ui.clip_rect())) { paint(mesh); }
    uri
}

/// Pre-compensate the shared painter without changing the actual card/focus
/// rect or the common 1.04x animation used elsewhere. Keep the same easing
/// and preserve reduced motion/idle exactly.
fn odin_featured_painter_rect(rect: Rect, glow: f32, reduced_motion: bool) -> Rect {
    if !primitives::rect_is_finite(rect) || reduced_motion || !glow.is_finite() || glow <= 0.0 {
        return rect;
    }
    let common = primitives::sp_capsule_card_rect(rect, glow, false);
    let common_zoom = common.width() / rect.width();
    if !common_zoom.is_finite() || common_zoom <= 1.0 {
        return rect;
    }
    let reference_zoom = 1.0 + (common_zoom - 1.0) * ODIN_FEATURED_ZOOM_BLEND;
    Rect::from_center_size(rect.center(), rect.size() * (reference_zoom / common_zoom))
}

/// The calibrated layout already describes the full CSS artwork box. Reuse
/// the common painter's exact easing and compensate its geometric transform
/// without changing the Hit (focus elevation/glow/sheen) or hit-test geometry.
fn calibrated_featured_painter_rect(rect: Rect, glow: f32, reduced_motion: bool) -> Rect {
    if !primitives::rect_is_finite(rect) || reduced_motion || !glow.is_finite() || glow <= 0.0 {
        return rect;
    }
    let shown = primitives::sp_capsule_card_rect(rect, glow, false);
    let zoom = shown.width() / rect.width();
    if zoom.is_finite() && zoom > 1.0 {
        Rect::from_center_size(rect.center(), rect.size() / zoom)
    } else {
        rect
    }
}

fn paint_odin_featured_focus(p: &Painter, shown: Rect, s: f32) -> bool {
    let clip = p.clip_rect().intersect(shown);
    if !primitives::rect_is_finite(shown) || !clip.is_positive() {
        return false;
    }
    // A visible focus keyline without the external white halo that
    // obscures the gap between the wide and first portrait capsules.
    p.with_clip_rect(clip).rect_stroke(
        shown,
        primitives::corner_radius(SpMetrics::RADIUS_SM * s),
        Stroke::new((0.88 * s).max(1.0), Color32::from_white_alpha(190)),
        StrokeKind::Inside,
    );
    true
}

/// Collect deduplicated Home carousel indices to dual-aspect prefetch:
/// the first five slots plus the two neighbors on each side of focus.
/// The Library tail is a focus position, never an asset source.
fn home_carousel_prefetch_indices(game_count: usize, focused_idx: Option<usize>) -> Vec<usize> {
    if game_count == 0 {
        return Vec::new();
    }
    let mut indices = Vec::with_capacity(10);
    for idx in 0..game_count.min(5) {
        indices.push(idx);
    }
    if let Some(focus) = focused_idx.filter(|&i| i <= game_count) {
        let start = focus.saturating_sub(2);
        let end = focus.saturating_add(2).min(game_count - 1);
        for idx in start..=end {
            if !indices.contains(&idx) {
                indices.push(idx);
            }
        }
    }
    indices
}

/// Include a bounded set of incoming cards, prioritizing the edge the rail
/// moves toward. The empty-tail CTA has no artwork and is never queued.
fn append_incoming_home_carousel_indices(
    indices: &mut Vec<usize>,
    layout: &HomeCarouselLayout,
    rail: Rect,
    target_shift: f32,
) {
    if !primitives::rect_is_finite(rail) || !target_shift.is_finite() || target_shift.abs() < 0.5 {
        return;
    }
    let target_rail = rail.translate(vec2(-target_shift, 0.0));
    let mut incoming = layout.cards.iter().filter(|card| {
        !card.is_go_to_library
            && card.rect.intersect(target_rail).is_positive()
            && !card.rect.intersect(rail).is_positive()
    });
    let limit = indices.len() + 5;
    while indices.len() < limit {
        let next = if target_shift < 0.0 { incoming.next() } else { incoming.next_back() };
        let Some(card) = next else { break; };
        if !indices.contains(&card.index) {
            indices.push(card.index);
        }
    }
}

/// Warm both cover aspects using the same request sizes as the Home
/// capsules. Incoming slots are derived from the same clamped destination
/// as the scroll animation; this never changes focus, layout, or Hero art.
fn prefetch_home_carousel_dual_aspect(
    ui: &Ui,
    layout: &HomeCarouselLayout,
    carousel: &[HomeCarouselCard],
    focused_idx: Option<usize>,
    rail: Rect,
    target_shift: f32,
    portrait_art: Option<gap15::PortraitArt<'_>>,
) {
    let Some(featured_rect) = layout.cards.first().map(|c| c.rect) else {
        return;
    };
    let portrait_rect = layout.cards.get(1).map(|c| c.rect).unwrap_or_else(|| {
        Rect::from_min_size(
            featured_rect.min,
            vec2(featured_rect.height() * (2.0 / 3.0), featured_rect.height()),
        )
    });
    let mut indices = home_carousel_prefetch_indices(carousel.len(), focused_idx);
    append_incoming_home_carousel_indices(&mut indices, layout, rail, target_shift);
    for idx in indices {
        let Some(card) = carousel.get(idx) else { continue; };
        let app_id = card.app_id;
        if app_id == 0 {
            continue;
        }
        let header = gap15::prefetch_header_urls(ui, portrait_art, app_id, featured_rect);
        let header_refs: Vec<&str> = header.urls.iter().map(String::as_str).collect();
        if !header_refs.is_empty() {
            w::prefetch_first(ui, &header_refs, featured_rect.size());
        }
        let portrait = gap15::prefetch_portrait_urls(ui, portrait_art, app_id, portrait_rect);
        let (portrait_refs, _) = home_portrait_sources(&portrait, crate::local_art::is_registered_uri);
        if !portrait_refs.is_empty() {
            w::prefetch_first(ui, &portrait_refs, portrait_rect.size());
        }
    }
}

#[cfg(test)]
fn paint_carousel_game_capsule(
    ui: &Ui, rect: Rect, card: &HomeCarouselCard, art_mode: HomeCapsuleArt,
    hit: &Hit, style: SpCapsuleStyle, s: f32,
) -> Rect {
    paint_carousel_game_capsule_with_art(ui, rect, card, art_mode, hit, style, s, None)
}

#[cfg(test)]
#[allow(clippy::too_many_arguments)]
fn paint_carousel_game_capsule_with_art(
    ui: &Ui,
    rect: Rect,
    card: &HomeCarouselCard,
    art_mode: HomeCapsuleArt,
    hit: &Hit,
    style: SpCapsuleStyle,
    s: f32,
    portrait_art: Option<gap15::PortraitArt<'_>>,
) -> Rect {
    paint_carousel_game_capsule_with_base(ui, rect, rect, card, art_mode, hit, style, s, portrait_art)
}

const HOME_CUSTOM_ART_PREFIX: &str = "file:///aurora-local-art/";

/// Match Library's current custom revision boundary. The lookup may have
/// completed just before the user cleared or replaced its registered URI.
fn home_portrait_sources(lookup: &gap15::CardArtLookup, registered: impl Fn(&str) -> bool)
    -> (Vec<&str>, gap15::CardArtProbe) {
    let refs: Vec<_> = lookup.urls.iter().map(String::as_str)
        .filter(|uri| !uri.starts_with(HOME_CUSTOM_ART_PREFIX) || registered(uri)).collect();
    let custom = refs.first().copied().filter(|uri| uri.starts_with(HOME_CUSTOM_ART_PREFIX));
    let probe = lookup.pending;
    let Some(custom) = custom else { return (refs, probe); };
    // Use the same source domain as Library; stock remains in its original
    // key, and a new revision never retains the old one's resident texture.
    let source = Id::new(("library-custom-portrait", probe.source(), custom));
    let probe = if probe.is_pending() { gap15::CardArtProbe::Pending(source) }
        else { gap15::CardArtProbe::Checked(source) };
    (refs, probe)
}

/// Friends use the direct square-corner portrait (not the resident cache).
/// Reject a retired URI before that loader can return its cached alias.
fn paint_home_friend_portrait_with_lookup(
    ui: &Ui, rect: Rect, lookup: &gap15::CardArtLookup, registered: impl Fn(&str) -> bool,
) -> bool {
    let (refs, _) = home_portrait_sources(lookup, registered);
    let painted = !refs.is_empty() && w::paint_cover_first(ui, rect, &refs, CornerRadius::ZERO);
    if !painted { ui.painter().rect_filled(rect, CornerRadius::ZERO, SpPalette::GREYNEUTRAL_2); }
    painted
}

#[allow(clippy::too_many_arguments)]
fn paint_carousel_game_capsule_with_base(
    ui: &Ui,
    base_rect: Rect,
    rect: Rect,
    card: &HomeCarouselCard,
    art_mode: HomeCapsuleArt,
    hit: &Hit,
    style: SpCapsuleStyle,
    s: f32,
    portrait_art: Option<gap15::PortraitArt<'_>>,
) -> Rect {
    let account = portrait_art.map_or(0, |(_, _, acc)| acc);
    let lookup = match art_mode {
        HomeCapsuleArt::Featured | HomeCapsuleArt::CalibratedFeatured =>
            gap15::header_art(ui, portrait_art, card.app_id, base_rect),
        HomeCapsuleArt::Portrait | HomeCapsuleArt::OdinPortrait =>
            gap15::portrait_art(ui, portrait_art, card.app_id, base_rect),
    };
    paint_carousel_game_capsule_with_base_lookup(ui, base_rect, rect, card, art_mode,
        hit, style, s, account, &lookup, crate::local_art::is_registered_uri)
}

/// Actual production painter after its provider lookup; tests supply only
/// synthetic lookup receipts and a synthetic registration witness, never
/// consult real custom art or launch the background filesystem worker.
#[allow(clippy::too_many_arguments)]
fn paint_carousel_game_capsule_with_base_lookup(
    ui: &Ui, base_rect: Rect, rect: Rect, card: &HomeCarouselCard, art_mode: HomeCapsuleArt,
    hit: &Hit, style: SpCapsuleStyle, s: f32, account: u32,
    lookup: &gap15::CardArtLookup, registered: impl Fn(&str) -> bool,
) -> Rect {
    let placeholder = |p: &Painter, shown: Rect| paint_home_capsule_placeholder(p, shown, &card.title, s);
    match art_mode {
        HomeCapsuleArt::Featured | HomeCapsuleArt::CalibratedFeatured => {
            // Keep the invariant unzoomed CSS box for source-density and `#sir-fit=`
            // sizing. Only the paint input is pre-compensated; decorations see the final box.
            let refs: Vec<_> = lookup.urls.iter().map(String::as_str).collect();
            let paint_rect = if matches!(art_mode, HomeCapsuleArt::CalibratedFeatured) {
                calibrated_featured_painter_rect(rect, hit.glow, paint::is_reduced_motion_ctx(ui.ctx()))
            } else {
                rect
            };
            let meta = primitives::CapsuleCoverMeta {
                account,
                app_id: card.app_id,
                kind: primitives::CapsuleCoverKind::Header,
                request_size: base_rect.size(),
                upstream_pending: lookup.pending,
            };
            primitives::sp_capsule_card_with_meta(
                ui,
                paint_rect,
                &refs,
                meta,
                hit,
                style,
                s,
                0.0,
                primitives::CapsuleArtTreatment::Standard,
                placeholder,
            )
        }
        // Request the Steam portrait through its usual sized-image/cache path.
        // A missing poster is not a reason to crop or dress up a wide Header.
        HomeCapsuleArt::Portrait | HomeCapsuleArt::OdinPortrait => {
            let (refs, probe) = home_portrait_sources(lookup, registered);
            let meta = primitives::CapsuleCoverMeta {
                account,
                app_id: card.app_id,
                kind: primitives::CapsuleCoverKind::Portrait,
                request_size: base_rect.size(),
                upstream_pending: probe,
            };
            let treatment = if matches!(art_mode, HomeCapsuleArt::OdinPortrait)
                && !hit.focused
                && (0.0..=0.01).contains(&hit.glow)
                && (0.0..=0.01).contains(&style.glow_alpha)
            {
                primitives::CapsuleArtTreatment::OdinHomeIdle
            } else {
                primitives::CapsuleArtTreatment::Standard
            };
            primitives::sp_capsule_card_with_meta(
                ui, rect, &refs, meta, hit, style, s, 0.0, treatment, placeholder,
            )
        }
    }
}

fn paint_go_to_library_tile(
    ui: &Ui,
    rect: Rect,
    hit: &Hit,
    reduced_motion: bool,
    s: f32,
) -> Rect {
    let shown = primitives::sp_capsule_card_rect(rect, hit.glow, reduced_motion);
    if !primitives::rect_is_finite(shown) {
        return shown;
    }
    paint_home_library_tail(ui.painter(), shown, hit.focused, s, t!("View more in your Library"));
    shown
}

/// A wide selected game's title starts near the painted left edge and can
/// continue past the art, but it never pushes the footer, adds another line,
/// or changes the registered card rectangles. Opt out if the art is clipped.
fn featured_caption_gutter(
    band: Rect, clip: Rect, card_rect: Rect, shown: Rect, s: f32,
) -> Option<(Rect, f32, f32)> {
    if !primitives::rect_is_finite(shown)
        || shown.left() < clip.left() || shown.right() > clip.right()
        || card_rect.left() + 0.5 * s < band.left()
    {
        return None;
    }
    let writable = Rect::from_min_max(
        pos2(band.left() - 10.0 * s, band.top()),
        band.right_bottom(),
    ).intersect(clip);
    if !primitives::rect_is_finite(writable) {
        return None;
    }
    let x = (shown.left() + 3.0 * s).max(writable.left());
    let width = (shown.width() + 32.0 * s).min(writable.right() - x);
    (width > 1.0).then_some((writable, x, width))
}


fn portrait_caption_gutter(
    band: Rect,
    clip: Rect,
    card_rect: Rect,
    shown: Rect,
    s: f32,
) -> Option<(Rect, f32, f32)> {
    if !primitives::rect_is_finite(shown) || !clip.contains_rect(shown) || shown.width() >= shown.height() {
        return None;
    }
    let writable = band.intersect(clip);
    if !primitives::rect_is_finite(writable) {
        return None;
    }
    let x = (shown.left() + 3.0 * s).max(writable.left());
    let width = card_rect.width().max(240.0 * s).min(writable.right() - x);
    // Leave the previous readable anchor for a cropped/tight trailing tile.
    (width >= 96.0 * s).then_some((writable, x, width))
}

fn carousel_social_caption(status_first: bool, status: &str, friends: &str) -> String {
    if status.is_empty() {
        format!("{}  {friends}", icons::USERS)
    } else if status_first {
        // A current running or transfer state must survive single-line ellipsis.
        format!("{status} · {}  {friends}", icons::USERS)
    } else {
        format!("{}  {friends} · {status}", icons::USERS)
    }
}

// Match the focused Home caption's status line (home.topbar.default, node 26):
// 12px/700 with 14px line height and half a pixel of tracking in logical units.
fn home_recent_duration_job(minutes: u64, max_w: f32, s: f32, color: Color32) -> egui::text::LayoutJob {
    // Steam shows the localized minute form at exactly 60 minutes.
    let time = if minutes <= 60 { t!("{n} min", n = minutes) } else { ui::playtime(minutes) };
    home_calibrated_subtitle_job(t!("{time} past 2 weeks|steam-home", time = time), max_w, s, color)
}

/// Paint the focused game's title and real status underneath its artwork.
/// The band always limits the height. A fully visible resting Odin card
/// may anchor to its painted edge within the existing Home gutter.
fn paint_focused_carousel_label(
    p: &Painter,
    label_band_rect: Rect,
    card_rect: Rect,
    card: &HomeCarouselCard,
    alpha: f32,
    s: f32,
    style: HomeCaptionStyle,
) {
    if !primitives::rect_is_finite(label_band_rect) || !alpha.is_finite() || alpha <= 0.0 {
        return;
    }
    let odin_recents = !matches!(style, HomeCaptionStyle::Legacy);
    let calibrated = matches!(
        style,
        HomeCaptionStyle::OdinCalibrated
            | HomeCaptionStyle::OdinCalibratedFeatured(_)
            | HomeCaptionStyle::OdinCalibratedPortrait(_)
    );
    let featured = match style {
        HomeCaptionStyle::OdinFeatured(shown) | HomeCaptionStyle::OdinCalibratedFeatured(shown) =>
            featured_caption_gutter(label_band_rect, p.clip_rect(), card_rect, shown, s),
        _ => None,
    };
    let portrait = match style {
        HomeCaptionStyle::OdinPortrait(shown) | HomeCaptionStyle::OdinCalibratedPortrait(shown) =>
            portrait_caption_gutter(label_band_rect, p.clip_rect(), card_rect, shown, s),
        _ => None,
    };
    let visible_band = label_band_rect.intersect(p.clip_rect());
    if !primitives::rect_is_finite(visible_band) { return; }
    // Official +4 -> -4 CSS translation, expressed relative to the
    // already-calibrated settled (-4) baseline so existing geometry stays exact.
    let lift_y = (1.0 - alpha.clamp(0.0, 1.0)) * 8.0 * s;
    let (clip, x, max_w) = featured.or(portrait).unwrap_or_else(|| {
        let band = visible_band;
        let min_label_w = 240.0 * s;
        let x = card_rect.left().clamp(band.left(), (band.right() - min_label_w).max(band.left()));
        let width = card_rect.width().max(min_label_w).min((band.right() - x).max(1.0));
        (band.intersect(p.clip_rect()), x, width)
    });
    // The elision width alone does not clip wide fallback glyphs or the
    // leading status icon. Constrain both lines to the same visible gutter.
    let caption_clip = clip.intersect(Rect::from_min_max(pos2(x, clip.top()), pos2(x + max_w, clip.bottom())));
    if !caption_clip.is_positive() { return; }
    let clipped = p.with_clip_rect(caption_clip);
    // The final ellipsis is rasterized on a physical pixel boundary. Keep
    // its ink inside the original, often fractional, CSS gutter.
    let text_width = if calibrated {
        caption_clip.width() - 1.0 / p.ctx().pixels_per_point()
    } else {
        max_w
    };

    // Row 1 is the media title, independent of install/playback status.
    // Calibrated 1.42x matches `home.topbar.default.layout.json` node 24
    // (`y = card_bottom + 6.0 CSS`, `18px/800`).
    let title_inset_y = if calibrated {
        6.0
    } else if featured.is_some() {
        9.5
    } else if odin_recents {
        8.0
    } else {
        12.0
    };
    let title_y = label_band_rect.top() + title_inset_y * s + lift_y;
    use crate::builtin::library::MainAction;
    let playable = card.action == Some(MainAction::Play);
    let (lead_icon, lead_color) = match card.action {
        Some(MainAction::Play | MainAction::Running) if !card.soundtrack =>
            (icons::PLAY, SpPalette::PLAY_GREEN),
        Some(MainAction::DownloadIssue { .. } | MainAction::Queued | MainAction::Preparing |
             MainAction::Syncing | MainAction::Moving(_) | MainAction::BackingUp(_) |
             MainAction::Uninstalling) | None => (icons::CLOCK, SpPalette::GREYNEUTRAL_11),
        Some(MainAction::StorePage) if card.soundtrack =>
            (icons::SPEAKER_HIGH, SpPalette::GREYNEUTRAL_11),
        _ => (icons::DOWNLOAD, SpPalette::BLUE_8),
    };

    if calibrated
        && (featured.is_some() || portrait.is_some())
        && lead_icon == icons::PLAY
        && card.friends_playing == 0
        && !card.running
    {
        let recent_owned = if playable && !card.soundtrack
            && let Some(minutes) = card.recent_minutes.filter(|&m| m > 0)
        {
            let time = if minutes <= 60 { t!("{n} min", n = minutes) } else { ui::playtime(minutes) };
            Some(t!("{time} past 2 weeks|steam-home", time = time))
        } else {
            None
        };
        let subtitle = recent_owned
            .as_deref()
            .or_else(|| (!card.status_label.is_empty()).then_some(card.status_label.as_str()));
        if subtitle.is_some() {
            paint_home_captured_caption_shared(
                &clipped,
                x - 3.0 * s,
                label_band_rect.top() + lift_y,
                max_w,
                s,
                &card.title,
                subtitle,
                alpha,
            );
            return;
        }
    }

    let inset = if odin_recents { 0.0 } else { 20.0 * s };
    if !odin_recents {
        clipped.text(
            pos2(x, title_y + 9.0 * s),
            Align2::LEFT_CENTER,
            lead_icon,
            w::font(14.0 * s),
            lead_color.gamma_multiply(alpha),
        );
    }
    paint::line(
        &clipped,
        pos2(x + inset, title_y),
        Align2::LEFT_TOP,
        &card.title,
        if calibrated {
            w::font_bold(18.0 * s)
        } else if odin_recents {
            w::font_bold(SpTypography::MENU_ITEM * s)
        } else {
            w::font_medium(SpTypography::MENU_ITEM * s)
        },
        SpPalette::HIGH_EMPHASIS.gamma_multiply(alpha),
        (text_width - inset).max(1.0),
    );

    // Row 2 uses the existing install, play, soundtrack and friends state.
    // Calibrated 1.42x matches `home.topbar.default.layout.json` nodes 25-26
    // (play triangle centered at `+32.0 CSS`, text at `x+15.5, +26.5 CSS`).
    let meta_inset_y = if calibrated {
        26.5
    } else if featured.is_some() {
        32.0
    } else if odin_recents {
        30.0
    } else {
        34.0
    };
    let meta_y = label_band_rect.top() + meta_inset_y * s + lift_y;
    let meta_inset = if calibrated {
        15.5 * s
    } else if odin_recents {
        16.0 * s
    } else {
        0.0
    };
    let meta_x = x + meta_inset;
    let meta_w = (text_width - meta_inset).max(1.0);
    if (featured.is_some() || portrait.is_some()) && lead_icon == icons::PLAY {
        // A real playable/running game uses the solid compact play mark
        // on the status line. Download and soundtrack glyphs stay truthful.
        if calibrated {
            home_scene_paint::paint_home_play_triangle(
                &clipped,
                pos2(x, label_band_rect.top() + 32.0 * s + lift_y),
                s,
                lead_color.gamma_multiply(alpha),
            );
        } else {
            let y = meta_y + (if featured.is_some() { 13.0 } else { 9.5 }) * s;
            let x = x + 1.4 * s;
            clipped.add(egui::Shape::convex_polygon(
                vec![pos2(x,y-5.0*s), pos2(x+8.7*s,y), pos2(x,y+5.0*s)],
                lead_color.gamma_multiply(alpha), Stroke::NONE,
            ));
        }
    } else if odin_recents {
        let icon_y = if calibrated { 6.0 } else if featured.is_some() { 11.0 } else { 7.0 };
        clipped.text(
            pos2(x, meta_y + icon_y * s),
            Align2::LEFT_CENTER,
            lead_icon,
            w::font(12.0 * s),
            lead_color.gamma_multiply(alpha),
        );
    }
    if card.friends_playing > 0 {
        let friends_text = t!("Friends playing right now: {n}", n = card.friends_playing);
        // Busy is the actual action projection, not a localized label guess.
        // Keep the same friend count/text, but do not lose a current passive
        // transfer status behind it on a narrow one-line caption.
        let status_first = card.running || matches!(card.action, Some(MainAction::Busy { .. }));
        let combined = carousel_social_caption(status_first, &card.status_label, &friends_text);
        let ink = lead_color.gamma_multiply(alpha);
        if calibrated {
            let galley = clipped.layout_job(home_calibrated_subtitle_job(combined, meta_w, s, ink));
            clipped.galley(pos2(meta_x, meta_y), galley, ink);
        } else {
            paint::line(
                &clipped,
                pos2(meta_x, meta_y),
                Align2::LEFT_TOP,
                &combined,
                w::font(SpTypography::ACTIVITY_META * s),
                ink,
                meta_w,
            );
        }
    } else if (featured.is_some() || portrait.is_some())
        && playable && !card.soundtrack
        && let Some(minutes) = card.recent_minutes.filter(|&minutes| minutes > 0)
    {
        let ink = SpPalette::LABEL_SUBTEXT.gamma_multiply(alpha);
        let galley = clipped.layout_job(home_recent_duration_job(minutes, meta_w, s, ink));
        clipped.galley(pos2(meta_x, meta_y), galley, ink);
    } else if !card.status_label.is_empty() {
        let meta_col = if card.running {
            SpPalette::PLAY_GREEN
        } else {
            SpPalette::LABEL_SUBTEXT
        };
        let ink = meta_col.gamma_multiply(alpha);
        if calibrated {
            let galley = clipped.layout_job(home_calibrated_subtitle_job(
                card.status_label.clone(),
                meta_w,
                s,
                ink,
            ));
            clipped.galley(pos2(meta_x, meta_y), galley, ink);
        } else {
            paint::line(
                &clipped,
                pos2(meta_x, meta_y),
                Align2::LEFT_TOP,
                &card.status_label,
                w::font(SpTypography::ACTIVITY_META * s),
                ink,
                meta_w,
            );
        }
    }
}

fn empty_go_to_library_id() -> Id {
    Id::unique("bp-steam-home-empty-go-library")
}

fn paint_empty_state(
    bp: &mut BigPicture,
    ui: &Ui,
    view: Rect,
    top: f32,
    s: f32,
    installed_ready: bool,
) -> Option<HomeAction> {
    let p = ui.painter();
    let cx = view.center().x;
    let y = top + 120.0 * s;
    p.text(
        pos2(cx, y),
        Align2::CENTER_CENTER,
        icons::BOOKS,
        w::font(52.0 * s),
        SpPalette::GREYNEUTRAL_11,
    );

    if !installed_ready {
        paint::line(
            p,
            pos2(cx, y + 54.0 * s),
            Align2::CENTER_CENTER,
            t!("Checking install folders…"),
            w::font_bold(22.0 * s),
            SpPalette::HIGH_EMPHASIS,
            (view.width() - 64.0 * s).max(1.0),
        );
        return None;
    }

    paint::line(
        p,
        pos2(cx, y + 54.0 * s),
        Align2::CENTER_CENTER,
        t!("Nothing installed yet"),
        w::font_bold(22.0 * s),
        SpPalette::HIGH_EMPHASIS,
        (view.width() - 64.0 * s).max(1.0),
    );
    paint::line(
        p,
        pos2(cx, y + 88.0 * s),
        Align2::CENTER_CENTER,
        t!("Install a game from your library to see it here."),
        w::font(16.0 * s),
        SpPalette::GREYNEUTRAL_11,
        (view.width() - 96.0 * s).max(1.0),
    );

    let label = t!("Go to your library");
    let btn_font = w::font_semibold(16.0 * s);
    let btn_w = (paint::text_width(p, label, btn_font.clone()) + 52.0 * s).max(180.0 * s);
    let btn_h = (44.0 * s).max(paint::MIN_HIT_TARGET_PX);
    let btn_rect = Rect::from_center_size(pos2(cx, y + 148.0 * s), vec2(btn_w, btn_h));
    let btn_id = empty_go_to_library_id();
    bp.preferred = Some(btn_id);
    // Register logical focus even when vertically scrolled away. The same
    // Home open gate as the carousel consumes a clipped A to reveal in the
    // page scroller; only a new A on a fully presented, stable row opens.
    let checked = home_open_item(
        bp, ui, btn_id, HomeOpenTarget::EmptyLibrary, btn_rect, view,
        false, false, false, false,
    );
    let hit = checked.hit;
    let cr = primitives::corner_radius(SpMetrics::RADIUS_SM * s);
    let (bg, fg) = if hit.focused {
        bp.focus.hide_ring();
        (SpPalette::FOCUS_BG, SpPalette::FOCUS_INK)
    } else {
        (SpPalette::BLUE_8, SpPalette::HIGH_EMPHASIS)
    };
    p.rect_filled(btn_rect, cr, bg);
    paint::line(
        p,
        btn_rect.center(),
        Align2::CENTER_CENTER,
        label,
        btn_font,
        fg,
        (btn_rect.width() - 20.0 * s).max(1.0),
    );
    checked.open.then_some(HomeAction::OpenLibrary)
}

fn paint_lower_empty_notice(p: &Painter, left: f32, top: f32, width: f32, text: &str, s: f32) -> f32 {
    let h = 108.0 * s;
    let rect = Rect::from_min_size(pos2(left, top), vec2(width, h));
    let cr = primitives::corner_radius(SpMetrics::RADIUS_SM * s);
    p.rect_filled(rect, cr, SpPalette::GREYNEUTRAL_6.gamma_multiply(0.55));
    p.rect_stroke(
        rect,
        cr,
        Stroke::new(1.0, SpPalette::GREYNEUTRAL_8.gamma_multiply(0.45)),
        StrokeKind::Inside,
    );
    paint::line(
        p,
        rect.center(),
        Align2::CENTER_CENTER,
        text,
        w::font(SpTypography::ACTIVITY_META * s),
        SpPalette::GREYNEUTRAL_11,
        (width - 32.0 * s).max(1.0),
    );
    h
}

fn paint_art_placeholder(p: &Painter, rect: Rect, cr: CornerRadius) {
    p.rect_filled(rect, cr, SpPalette::GREYNEUTRAL_6);
    let inner = rect.shrink(1.0);
    if primitives::rect_is_finite(inner) {
        w::gradient(
            &p.with_clip_rect(inner.intersect(p.clip_rect())),
            inner,
            SpPalette::GREYNEUTRAL_6,
            SpPalette::GREYNEUTRAL_3,
            false,
        );
    }
}

fn news_store_id() -> Id { Id::unique("bp-home-news-store") }

// Use the available gutter independently on each side. Keep partially scrolled
// cards clipped normally rather than drawing an artificial edge on the sticky strip.
fn news_focus_bounds(card: Rect, outer: Rect, clip: Rect) -> Rect {
    if clip.contains_rect(card) { outer.intersect(clip) } else { outer }
}

/// Return true only when a native focus border has actually been painted.
fn paint_news_entry_border(p: &Painter, rect: Rect, clip: Rect, u: f32, focused: bool) -> bool {
    if !focused || !rect.is_finite() || !rect.is_positive() || !rect.intersect(clip).is_positive()
        || !u.is_finite() || u <= 0.0 { return false; }
    let clip = clip.intersect(p.clip_rect());
    if !rect.intersect(clip).is_positive() { return false; }
    let width = 2.5 * u;
    let outer = rect.expand(3.0 * u + width);
    let bounds = news_focus_bounds(rect, outer, clip);
    // Preserve the original outline and pixel placement away from an edge.
    let (ring, kind) = if bounds == outer { (rect.expand(3.0 * u), StrokeKind::Outside) }
        else { (bounds, StrokeKind::Inside) };
    p.with_clip_rect(clip).rect_stroke(ring, CornerRadius::ZERO,
        Stroke::new(width, Color32::from_white_alpha(190)), kind);
    true
}

/// Steam's campaign capture leads to the store, not to a library announcement.
/// Aurora has no trusted live seasonal banner field: use a clearly labeled native
/// store surface rather than claiming a sale or borrowing a game's event artwork.
fn paint_news_store_entry(bp: &mut BigPicture, ui: &Ui, rect: Rect, clip: Rect, u: f32, scale: f32) -> bool {
    let id = news_store_id();
    let (dragged, _) = news_gesture(ui, "store", rect.intersect(clip), scale);
    home_pane_observe_row(ui, id, rect, clip);
    let hit = bp.focus.item(ui, id, rect, if dragged { Rect::NOTHING } else { clip }, Place::Page);
    if let Some(resp) = &hit.response {
        resp.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, ui.is_enabled(), t!("Store")));
    }
    let p = ui.painter().with_clip_rect(clip);
    let footer = super::chrome::home_footer_art_band(bp, ui, scale);
    let material = home_scene_paint::footer_material_painter(&p, footer, rect);
    // The Store tile can begin below the content clip yet contribute real
    // pixels to glass. Its icon, text and hit remain clipped to the page.
    home_scene_paint::paint_store_underlay(&material, rect);
    if rect.intersect(clip).is_positive() {
        let ink = SpPalette::HIGH_EMPHASIS;
        p.text(rect.center()-vec2(0.0,28.0*u), Align2::CENTER_CENTER, icons::STOREFRONT,
            w::font(54.0*u), ink);
        paint::line(&p, rect.center()+vec2(0.0,40.0*u), Align2::CENTER_CENTER, t!("Store"),
            w::font_semibold(40.0*u), ink, rect.width()-40.0*u);
        if paint_news_entry_border(&p, rect, clip, u, hit.focused) { bp.focus.hide_ring(); }
    }
    let can_confirm = ui.is_enabled() && ui.is_visible() && !dragged
        && rect.intersect(clip).intersect(ui.clip_rect()).is_positive();
    bp.steam_home_navigation.record_confirm(id, rect, can_confirm);
    can_confirm && hit.activated
}

// One geometry source for painting, hit testing and reveal. A fitted gap16
// shelf owns every measured band, even while its stories scroll underneath
// sticky tabs. Otherwise use the gap1b Odin rail or the unmodified legacy rail.
#[derive(Clone, Copy, Debug)]
struct NewsRail {
    left: f32,
    width: f32,
    card_w: f32,
    img_h: f32,
    meta_h: f32,
    date_h: f32,
    gap: f32,
    odin: bool,
    calibrated: bool,
}

impl NewsRail {
    /// Official calibrated 1.42x What's New card geometry (`home.tab.newsinfo.default.layout.json`
    /// nodes 127-165): `300×265 CSS` sharp cards (`169 CSS` 16:9 art + `96 CSS` translucent footer,
    /// `12 CSS` gap, `22 CSS` date label above each card).
    fn calibrated(left: f32, width: f32, css: f32) -> Self {
        Self {
            left,
            width,
            card_w: (300.0 * css).min(width),
            img_h: 169.0 * css,
            meta_h: 96.0 * css,
            date_h: 22.0 * css,
            gap: 12.0 * css,
            odin: true,
            calibrated: true,
        }
    }

    fn layout(left: f32, width: f32, s: f32, view: Option<Rect>, bands: Option<gap16::NewsBands>) -> Self {
        if let Some(g) = bands {
            Self {
                left, width: g.width, card_w: g.story_w, img_h: g.art_h,
                meta_h: g.meta_h, date_h: g.date_h, gap: g.story_gap, odin: true, calibrated: false,
            }
        } else if let Some(view) = view {
            let inset = (36.0 * s).min(view.width() * 0.1);
            Self {
                left: view.left() + inset, width: (view.width() - inset).max(1.0),
                card_w: 380.0 * s, img_h: (640.0 / 3.0) * s,
                meta_h: 122.0 * s, date_h: 0.0, gap: 15.0 * s, odin: true, calibrated: false,
            }
        } else {
            Self {
                left, width, card_w: 320.0 * s, img_h: 180.0 * s,
                meta_h: 62.0 * s, date_h: 0.0, gap: SpMetrics::CAROUSEL_CARD_GAP * s, odin: false, calibrated: false,
            }
        }
    }

    fn sticky_strip(self, flow: Rect, view: Rect, clip: Rect) -> (Rect, Rect) {
        if !self.odin || flow.top() >= view.top() { return (flow, clip); }
        let pinned = flow.translate(vec2(0.0, view.top() - flow.top()));
        let body = Rect::from_min_max(pos2(view.left(), pinned.bottom()), view.max);
        (pinned, clip.intersect(body))
    }

    fn paint_reader(self, p: &Painter, art: Rect, clip: Rect, summary: &str, focused: bool, s: f32) {
        let visible = art.intersect(clip).intersect(p.clip_rect());
        if self.calibrated || !self.odin || !focused || summary.trim().is_empty() || !visible.is_positive() { return; }
        let reader = p.with_clip_rect(visible);
        reader.rect_filled(art, CornerRadius::ZERO, Color32::from_black_alpha(190));
        let pad = 12.0 * s;
        paint::wrapped(&reader, art.min + vec2(pad, pad), summary, w::font(18.0 * s),
            SpPalette::HIGH_EMPHASIS, (art.width() - 2.0 * pad).max(1.0), 7);
    }
}

#[allow(clippy::too_many_arguments)]
fn news_continuation(
    bp: &mut BigPicture, ui: &Ui, rail: NewsRail, top: f32, clip: Rect,
    key: &'static str, heading: &str, cards: &[HomeRecommendedCard], wide_art: bool, s: f32,
) -> (f32, Option<HomeAction>) {
    let p = ui.painter_at(clip);
    let (heading_font, heading_h) = if rail.calibrated {
        (w::font_medium(18.0 * s), 32.0 * s)
    } else {
        (w::font(22.0 * s), 42.0 * s)
    };
    paint::line(&p, pos2(rail.left, top), Align2::LEFT_TOP, heading, heading_font,
        SpPalette::HIGH_EMPHASIS, rail.width);
    let (cw, ch, card_gap) = if rail.calibrated {
        // Official `home.newsinfo.scrolled.layout.json`:
        // - Recently updated: `300×106 CSS` (`gap 12 CSS`), `rgba(255,255,255,0.15)`
        // - Popular with friends: `228×136 CSS` (`gap 20 CSS`), `#23262E` + `#3C5D84` 28 CSS bar
        if wide_art { (228.0 * s, 136.0 * s, 20.0 * s) } else { (rail.card_w, 106.0 * s, 12.0 * s) }
    } else if wide_art {
        (296.0 * s, 172.0 * s, rail.gap)
    } else {
        (rail.card_w, 138.0 * s, rail.gap)
    };
    let row = Rect::from_min_size(pos2(rail.left, top + heading_h), vec2(rail.width, ch));
    let content_w = (cards.len() as f32 * (cw + card_gap) - card_gap).max(0.0);
    let input = HomeRailInput::begin(bp, ui, key, row, clip, content_w, s, true);
    let mut action = None;
    for (i, card) in cards.iter().enumerate() {
        let offset = i as f32 * (cw + card_gap);
        let rect = Rect::from_min_size(pos2(rail.left + offset - input.scroll, top + heading_h), vec2(cw, ch));
        let (hit, open) = input.item(bp, ui, Id::unique((key, card.app_id)), rect, 16.0 * s);
        if let Some(r) = &hit.response {
            r.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, ui.is_enabled(), &card.title));
        }
        if open && action.is_none() {
            action = Some(if key == NEWS_SPECIALS { HomeAction::OpenSpecial(card.app_id) }
                else if key == NEWS_POPULAR { HomeAction::OpenStoreRecommendation(card.app_id, card.owned_play_next) }
                else if card.owned_play_next { HomeAction::OpenGame(card.app_id) }
                else { HomeAction::OpenStoreApp(card.app_id) });
        }
        // Bind the focus ring before culling. A pad-selected row can be fully
        // behind the sticky strip for a frame while the page scroll catches up.
        if hit.focused { bp.focus.ring_around_clipped(rect, 0.0, clip); }
        if !rect.intersect(clip).is_positive() { continue; }
        let inset = 10.0 * s;
        let special_label = (key == NEWS_SPECIALS).then(|| format!("{} · {}", card.subtitle, card.title));
        let rail_title = special_label.as_deref().unwrap_or(&card.title);
        if rail.calibrated && wide_art {
            p.rect_filled(rect, CornerRadius::ZERO, SpPalette::GREYNEUTRAL_6);
            let bar_h = 28.0 * s;
            let image = Rect::from_min_size(rect.min, vec2(cw, (ch - bar_h).max(1.0)));
            if !w::paint_cover_first(ui, image, &[&art::header(card.app_id)], CornerRadius::ZERO) {
                paint_art_placeholder(&p, image, CornerRadius::ZERO);
            }
            let bar = Rect::from_min_max(pos2(rect.left(), rect.bottom() - bar_h), rect.max);
            p.rect_filled(bar, CornerRadius::ZERO, Color32::from_rgb(60, 93, 132));
            paint::line(&p, pos2(bar.left() + inset, bar.center().y), Align2::LEFT_CENTER,
                rail_title, w::font(14.0 * s), Color32::WHITE, (cw - 2.0 * inset).max(1.0));
        } else if rail.calibrated {
            let bg = if hit.focused {
                Color32::from_rgba_unmultiplied(255, 255, 255, 58)
            } else {
                SpPalette::SURFACE_TRANSLUCENT_15
            };
            p.rect_filled(rect, CornerRadius::ZERO, bg);
            let icon_rect = Rect::from_min_size(rect.min + vec2(10.0 * s, 16.0 * s), vec2(32.0 * s, 32.0 * s));
            if !w::paint_cover_first(ui, icon_rect, &[&art::header(card.app_id)], CornerRadius::ZERO) {
                p.rect_filled(icon_rect, CornerRadius::ZERO, SpPalette::GREYNEUTRAL_2);
            }
            let title_x = icon_rect.right() + 8.0 * s;
            paint::line(&p, pos2(title_x, icon_rect.center().y), Align2::LEFT_CENTER,
                &card.title, w::font(16.0 * s), Color32::WHITE, (rect.right() - title_x - inset).max(1.0));
            if !card.subtitle.is_empty() {
                // Official `home.newsinfo.scrolled.layout.json` nodes 163-164:
                // `12px/400` at `card.top() + 68.0 CSS`, `#DCDEDF` size + `#8B929A` date.
                let sub_pos = pos2(rect.left() + inset, rect.top() + 68.0 * s);
                let sub_w = (cw - 2.0 * inset).max(1.0);
                if let Some(size_part) = &card.update_size {
                    let size_w = paint::text_width(&p, size_part, w::font(12.0 * s));
                    paint::line(&p, sub_pos, Align2::LEFT_TOP, size_part,
                        w::font(12.0 * s), SpPalette::FIELD_LABEL, sub_w);
                    let date_x = sub_pos.x + size_w + 5.0 * s;
                    if date_x < rect.right() - inset {
                        paint::line(&p, pos2(date_x, sub_pos.y), Align2::LEFT_TOP, &card.subtitle,
                            w::font(12.0 * s), Color32::from_rgb(139, 146, 154), (rect.right() - date_x - inset).max(1.0));
                    }
                } else {
                    paint::line(&p, sub_pos, Align2::LEFT_TOP, &card.subtitle,
                        w::font(12.0 * s), Color32::from_rgb(139, 146, 154), sub_w);
                }
            }
        } else if wide_art {
            p.rect_filled(rect, CornerRadius::ZERO, SpPalette::GREYNEUTRAL_6);
            let image = Rect::from_min_size(rect.min, vec2(cw, ch - 32.0 * s));
            if !w::paint_cover_first(ui, image, &[&art::header(card.app_id)], CornerRadius::ZERO) {
                paint_art_placeholder(&p, image, CornerRadius::ZERO);
            }
            paint::line(&p, pos2(rect.left() + inset, image.bottom() + 4.0 * s), Align2::LEFT_TOP,
                rail_title, w::font(16.0 * s), SpPalette::HIGH_EMPHASIS, cw - 2.0 * inset);
        } else {
            p.rect_filled(rect, CornerRadius::ZERO, SpPalette::GREYNEUTRAL_6);
            let split = rect.top() + ch * 0.65;
            paint::line(&p, pos2(rect.left() + inset, (rect.top() + split) * 0.5), Align2::LEFT_CENTER,
                &card.title, w::font(20.0 * s), SpPalette::HIGH_EMPHASIS, cw - 2.0 * inset);
            p.rect_filled(Rect::from_min_max(pos2(rect.left(), split), rect.max),
                CornerRadius::ZERO, SpPalette::GREYNEUTRAL_7);
            let subtitle = card.update_size.as_ref().map(|size| format!("{size} / {}", card.subtitle));
            paint::line(&p, pos2(rect.left() + inset, (split + rect.bottom()) * 0.5), Align2::LEFT_CENTER,
                subtitle.as_deref().unwrap_or(&card.subtitle), w::font(15.0 * s),
                SpPalette::LABEL_SUBTEXT, cw - 2.0 * inset);
        }
    }
    input.finish(bp, ui, content_w);
    (heading_h + ch, action)
}

fn draw_whats_new_panel(
    rail: NewsRail, bp: &mut BigPicture, ui: &Ui, top: f32,
    clip: Rect,
    model: &HomeModel,
    reduced_motion: bool,
    s: f32,
) -> (f32, Option<HomeAction>) {
    let (height, action) = draw_whats_new_cards(rail, bp, ui, top, clip, model, reduced_motion, s);
    let restore = if model.show_whats_new {
        let shown = news_menu::restore_row(bp, ui, rail.left, top + height, rail.width, clip, s);
        if shown > 0.0 {
            let actual = news_menu::restore_focus(ui.ctx());
            bp.steam_home_navigation.record_shared_control(&bp.focus, ui.ctx(), |id| Some(id) == actual);
        }
        shown
    } else { 0.0 };
    (height + restore, action)
}

fn draw_whats_new_cards(
    rail: NewsRail, bp: &mut BigPicture, ui: &Ui, top: f32,
    clip: Rect,
    model: &HomeModel,
    reduced_motion: bool,
    s: f32,
) -> (f32, Option<HomeAction>) {
    let NewsRail { left, width, card_w, img_h, meta_h, date_h, gap, odin, .. } = rail;
    if !model.show_whats_new {
        return (
            paint_lower_empty_notice(ui.painter(), left, top, width, t!("Nothing here yet"), s),
            None,
        );
    }

    let top = top + date_h;
    let card_h = img_h + meta_h;
    let cr = if odin { CornerRadius::ZERO } else { primitives::corner_radius(SpMetrics::RADIUS_SM * s) };

    let live = home_news_live(ui.ctx());
    let returning = news_menu::restore_article(bp, ui, live.as_ref(), model, rail, top, clip);
    let phase = HomeNewsPhase::observe(live.as_ref(), !model.news.is_empty(), model.news_loading);
    if model.news.is_empty() {
        if phase == HomeNewsPhase::Loading {
            let p = ui.painter().with_clip_rect(clip);
            for i in 0..4 {
                let x = left + i as f32 * (card_w + gap);
                if x >= left + width {
                    break;
                }
                let r = Rect::from_min_size(pos2(x, top), vec2(card_w, card_h));
                paint_art_placeholder(&p, r, cr);
                p.rect_stroke(r, cr,
                    Stroke::new(1.0, SpPalette::GREYNEUTRAL_8.gamma_multiply(0.4)), StrokeKind::Inside);
            }
            paint::line(&p, pos2(left + 10.0 * s, top + 12.0 * s), Align2::LEFT_TOP, t!("Loading…"),
                w::font(16.0 * s), SpPalette::LABEL_SUBTEXT, (card_w - 20.0 * s).max(1.0));
            return (date_h + card_h, None);
        }
        if phase == HomeNewsPhase::Empty {
            let height = paint_lower_empty_notice(&ui.painter().with_clip_rect(clip),
                left, top, width, if news_menu::hidden_in_feed(ui.ctx()) {
                    t!("News hidden on this device")
                } else { t!("No news yet") }, s);
            return (date_h + height, None);
        }
        return (date_h + paint_news_status(bp, ui, left, top, width, clip, phase, live.as_ref(), s), None);
    }

    let footer = if odin && cr == CornerRadius::ZERO {
        super::chrome::home_footer_art_band(bp, ui, s)
    } else {
        None
    };
    let row = Rect::from_min_size(pos2(left, top), vec2(width, card_h));
    let content_w = (model.news.len() as f32 * (card_w + gap) - gap).max(0.0);
    let input = HomeRailInput::begin(bp, ui, "steam-home-news", row, clip, content_w, s, true);
    let mut action = None;
    for (i, item) in model.news.iter().enumerate() {
        let local_x = i as f32 * (card_w + gap);
        let rect = Rect::from_min_size(pos2(left + local_x - input.scroll, top), vec2(card_w, card_h));
        let id = news_card_id(live.as_ref(), item);
        let witnessed = witnessed_news_story(bp, ui, id, rect, input.clip, !input.manual && !input.moving);
        let route_can_confirm = witnessed && !returning && !news_menu::blocking(ui.ctx())
            && live.as_ref().and_then(|observation| verified_news_gid(observation, item)).is_some();
        let (hit, open) = input.item_with_confirm_gate(bp, ui, id, rect, card_w * 0.35 + gap, route_can_confirm);
        if odin && let Some(r) = &hit.response {
            r.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, ui.is_enabled(), &item.title));
        }
        let menu_opened = !returning && news_menu::offer(bp, ui, live.as_ref(), item, i, id, rect, input.clip,
            !input.manual && !input.moving, &hit);
        if !returning && !menu_opened && !news_menu::blocking(ui.ctx()) && open && witnessed && action.is_none()
            && let Some(observation) = live.as_ref()
            && let Some(gid) = verified_news_gid(observation, item)
        {
            news_menu::remember_article(ui, observation, model, i, rect, clip, left, card_w + gap);
            bp.focus.current = Some(id);
            super::super::screens::record_home_news_intent(ui.ctx(), item.app_id, item.post_index, gid);
            action = Some(HomeAction::OpenNews(item.app_id, item.post_index));
        }

        if rect.right() < clip.left() - 40.0 * s || rect.left() > clip.right() + 40.0 * s {
            continue;
        }
        // A hidden story still registers focus. Its image can be fetched
        // only if visible on the page or beneath the real translucent band.
        let whole_story = Rect::from_min_max(pos2(rect.left(), rect.top() - date_h), rect.max);
        let image = Rect::from_min_size(rect.min, vec2(rect.width(), img_h.max(1.0)));
        let footer_visible = footer.is_some_and(|bar| {
            image.intersect(bar).is_positive() && home_scene_paint::footer_art_clip(clip, bar).is_some()
        });
        if odin && !footer_visible && !whole_story.expand(5.0 * s).intersect(clip).is_positive() {
            if hit.focused { bp.focus.hide_ring(); }
            continue;
        }
        let shown = if odin { rect } else { primitives::sp_capsule_card_rect(rect, hit.glow, reduced_motion) };
        let p = ui.painter();
        let surface = if hit.focused {
            SpPalette::GREYNEUTRAL_7
        } else {
            SpPalette::GREYNEUTRAL_6
        };
        p.rect_filled(shown, cr, surface);

        let img_rect = Rect::from_min_size(
            shown.min,
            vec2(shown.width(), (shown.height() * (img_h / card_h)).max(1.0)),
        );
        let fallback_header = art::header(item.app_id);
        let mut urls: Vec<&str> = item.image_urls.iter().map(String::as_str).collect();
        urls.push(fallback_header.as_str());
        let news_body = p.with_clip_rect(clip);
        let news_painter = home_scene_paint::footer_material_painter(&news_body, footer, img_rect);
        let painted = if odin && cr == CornerRadius::ZERO {
            img_rect.intersect(news_painter.clip_rect()).is_positive()
                && w::cover_texture_first(ui, img_rect, &urls).is_some_and(|texture|
                    home_scene_paint::paint_news_art(
                        &news_painter, img_rect, texture.id, texture.size))
        } else {
            w::paint_cover_first(ui, img_rect, &urls, cr)
        };
        if !painted {
            paint_art_placeholder(ui.painter(), img_rect, cr);
        }

        let p = ui.painter();
        let pad_x = if odin && meta_h >= 80.0 * s && date_h > 0.0 { 10.0 * s } else { 12.0 * s };
        let max_text_w = (shown.width() - pad_x * 2.0).max(1.0);
        rail.paint_reader(p, img_rect, clip, &item.summary, hit.focused, s);
        if odin && date_h > 0.0 && meta_h >= 80.0 * s {
            // Official calibrated 1.42x News card (`home.tab.newsinfo.default.layout.json`
            // nodes 127-135): `#30353A` (`rgba(255,255,255,0.15)` over `#090D12`) footer,
            // 2-line 16px title, bottom 20×20 app icon + 14px `#8B929A` source label,
            // and date label above the card when present.
            let footer_rect = Rect::from_min_max(pos2(shown.left(), img_rect.bottom()), shown.max);
            let footer_bg = if hit.focused {
                Color32::from_rgb(56, 58, 65)
            } else {
                Color32::from_rgb(48, 53, 58)
            };
            p.rect_filled(footer_rect, CornerRadius::ZERO, footer_bg);
            paint::wrapped(
                p,
                pos2(shown.left() + pad_x, img_rect.bottom() + 10.0 * s),
                &item.title,
                w::font(16.0 * s),
                SpPalette::FIELD_LABEL,
                max_text_w,
                2,
            );
            if !item.date_label.trim().is_empty() {
                paint::line(
                    p,
                    pos2(rect.left(), rect.top() - date_h),
                    Align2::LEFT_TOP,
                    item.date_label.trim(),
                    w::font(14.0 * s),
                    Color32::from_rgb(139, 146, 154),
                    shown.width(),
                );
            }
            if !item.source_label.trim().is_empty() {
                let icon_side = 20.0 * s;
                let icon_rect = Rect::from_min_size(
                    pos2(shown.left() + pad_x, img_rect.bottom() + 66.0 * s),
                    vec2(icon_side, icon_side),
                );
                let header_u = art::header(item.app_id);
                if !w::paint_cover_first(ui, icon_rect, &[header_u.as_str()], CornerRadius::ZERO) {
                    p.rect_filled(icon_rect, CornerRadius::ZERO, SpPalette::GREYNEUTRAL_2);
                }
                let src_x = icon_rect.right() + 5.0 * s;
                paint::line(
                    p,
                    pos2(src_x, icon_rect.center().y),
                    Align2::LEFT_CENTER,
                    item.source_label.trim(),
                    w::font(14.0 * s),
                    Color32::from_rgb(139, 146, 154),
                    (shown.right() - src_x - pad_x).max(1.0),
                );
            }
        } else if odin && date_h == 0.0 {
            paint::wrapped(p, pos2(shown.left() + pad_x, img_rect.bottom() + 12.0 * s), &item.title,
                w::font_semibold(21.0 * s), SpPalette::HIGH_EMPHASIS, max_text_w, 2);
            let meta = item.inline_meta();
            if !meta.is_empty() {
                paint::wrapped(p, pos2(shown.left() + pad_x, img_rect.bottom() + 72.0 * s),
                    &meta, w::font(16.0 * s), SpPalette::LABEL_SUBTEXT, max_text_w, 2);
            }
        } else {
            // A gap16 shelf keeps its date/source above the art and its title
            // below, not in the taller footer of the unbanded gap1b rail.
            paint::line(p, pos2(shown.left() + pad_x, img_rect.bottom() + 10.0 * s), Align2::LEFT_TOP,
                &item.title, w::font_semibold(15.0 * s), SpPalette::HIGH_EMPHASIS, max_text_w);
            let meta = item.inline_meta();
            if !meta.is_empty() {
                let meta_pos = if date_h > 0.0 { pos2(rect.left(), rect.top() - date_h) }
                    else { pos2(shown.left() + pad_x, img_rect.bottom() + 34.0 * s) };
                paint::line(p, meta_pos, Align2::LEFT_TOP, &meta,
                    w::font(SpTypography::ACTIVITY_META * s), SpPalette::LABEL_SUBTEXT, max_text_w);
            }
        }
        let painted_bounds = whole_story.union(shown);
        if !returning && !input.manual && !input.moving && home_art_interaction_allowed(bp, ui)
            && ui.is_visible() && !news_menu::blocking(ui.ctx())
            && !footer.is_some_and(|bar| bar.intersects(painted_bounds))
            && live.as_ref().and_then(|v| verified_news_gid(v, item)).is_some() {
            let shelf_clip = Rect::from_min_max(pos2(left, clip.top()), pos2(left + width, clip.bottom()));
            stage_news_unread_paint(ui.ctx(), item, painted_bounds, shelf_clip.intersect(clip).intersect(ui.clip_rect()));
        }
        record_presented_home_news_source(bp, ui, live.as_ref(), item,
            hit.focused, shown, input.clip);
        if !rail.calibrated {
            p.rect_stroke(
                shown,
                cr,
                Stroke::new(1.0, SpPalette::GREYNEUTRAL_8.gamma_multiply(0.6)),
                StrokeKind::Inside,
            );
        }
        if hit.focused {
            if rail.calibrated {
                bp.focus.hide_ring();
                paint_news_entry_border(p, shown, clip, s, true);
            } else if odin {
                bp.focus.hide_ring();
                let clip = clip.intersect(p.clip_rect());
                let ring = news_focus_bounds(shown, shown.expand(14.0 / 3.0 * s), clip);
                p.with_clip_rect(clip).rect_stroke(ring,
                    cr, Stroke::new(8.0 / 3.0 * s, Color32::from_rgb(154, 157, 160)), StrokeKind::Inside);
            } else {
                bp.focus.ring_around(shown, SpMetrics::RADIUS_SM * s);
            }
        }
    }

    let tail = Rect::from_min_size(pos2(left + content_w - card_w - input.scroll, top), vec2(card_w, card_h));
    let phase = home_news_tail_phase(bp, ui, model, live.as_ref(), phase, tail, &input, content_w, s);
    input.finish(bp, ui, content_w);
    let notice_h = match phase {
        HomeNewsPhase::Failed | HomeNewsPhase::OfflineCache | HomeNewsPhase::Loading | HomeNewsPhase::NoNewFromSources => 8.0 * s
            + paint_news_status(bp, ui, left, top + card_h + 8.0 * s, width, clip, phase, live.as_ref(), s),
        _ => 0.0,
    };
    (card_h + date_h + notice_h, action)
}

#[allow(clippy::too_many_arguments)]
fn draw_home_friends(
    bp: &mut BigPicture, ui: &Ui, left: f32, top: f32, width: f32, clip: Rect, model: &HomeModel,
    css: Option<f32>, portrait_art: Option<gap15::PortraitArt<'_>>, reduced_motion: bool, s: f32,
    view: Rect, online: bool, favorite_view:FavoriteRailView, passive_reflow: bool,
) -> (f32, Option<HomeAction>) {
    let scale = css.unwrap_or(s);
    let favorites=if favorite_view.owner.is_some(){model.friend_favorites.as_slice()}else{&[]};
    let (favorites_h, favorite_action) =
        draw_home_friend_favorites(bp, ui, left, top, width, clip, favorites, scale, favorite_view);
    let live_top = top + favorites_h;
    let (live_h, live_action) = if matches!(model.friend_activity, HomeFriendActivity::Offline) {
        (paint_lower_empty_notice(ui.painter(), left, live_top, width, t!("Unavailable"), scale), None)
    } else if !model.friends.is_empty() || favorites.is_empty() {
        if let Some(css) = css {
            draw_friends_panel_calibrated(bp, ui, left, live_top, width, clip, model, css, portrait_art)
        } else {
            draw_friends_panel(bp, ui, left, live_top, width, clip, model, reduced_motion, s)
        }
    } else {
        (0.0, None)
    };
    let (activity_h, activity_action) = draw_home_friend_activity(
        bp, ui, left, live_top + live_h, width, clip, &model.friend_activity, model.friend_owner, scale,
        clip.intersect(view), online,
        passive_reflow && favorite_action.is_none() && live_action.is_none(),
    );
    (favorites_h + live_h + activity_h, favorite_action.or(live_action).or(activity_action))
}

// Read current presentation preferences on the actual draw, not the cached
// HomeModel. A mismatched/unknown owner cannot lend its favorite rail.
#[derive(Clone,Copy,Debug,Default,PartialEq,Eq)]
struct FavoriteRailView {
    owner:Option<SteamId>,
    launch:u64,
    login:u64,
    visit:u64,
    compact:bool,
}
impl FavoriteRailView {
    fn current(prefs:&crate::app::Prefs,owner:Option<SteamId>,model_owner:Option<SteamId>,
        launch:u64,login:u64,visit:u64)->Self {
        let owner=owner.filter(|&id|id!=0&&Some(id)==model_owner);
        Self{owner,launch,login,visit,compact:prefs.favorite_friends_compact(owner)}
    }
    fn same_owner(self,other:Self)->bool {
        self.owner.is_some()&&self.owner==other.owner&&self.launch==other.launch&&self.login==other.login
    }
}

#[derive(Clone)]
struct FavoriteRailReceipt {
    frame:u64,
    view:FavoriteRailView,
    cards:Vec<Id>,
    pitch:f32,
}
const FAVORITE_RAIL:&str="steam-home-friends-favorites";

fn retire_favorite_rail_contact(ui:&Ui) {
    let pointer=HomeRailInput::pointer_id(ui,FAVORITE_RAIL);
    let gesture=Id::unique(("bp-home-news-gesture",FAVORITE_RAIL));
    ui.ctx().data_mut(|d|{
        d.remove::<(Id,u64)>(pointer);
        d.remove::<NewsGesture>(gesture);
    });
}

fn prepare_favorite_rail(bp:&mut BigPicture,ui:&Ui,view:FavoriteRailView,cards:Vec<Id>,pitch:f32)->bool {
    let key=Id::unique(("home-favorite-rail-receipt",ui.ctx().viewport_id()));
    let frame=ui.ctx().cumulative_frame_nr();
    let previous=ui.ctx().data(|d|d.get_temp::<FavoriteRailReceipt>(key));
    let same_owner=previous.as_ref().is_some_and(|old|old.view.same_owner(view));
    let changed=previous.as_ref().is_none_or(|old|old.view!=view||old.cards!=cards
        || old.pitch!=pitch||old.frame.saturating_add(1)<frame);
    if changed {
        retire_favorite_rail_contact(ui);
        let old_focused=previous.as_ref().is_some_and(|old|
            bp.focus.current.is_some_and(|id|old.cards.contains(&id)));
        let current_focused=bp.focus.current.is_some_and(|id|cards.contains(&id));
        if old_focused||current_focused {bp.focus.take_press();}
        if old_focused&&(!same_owner||!current_focused) {
            bp.focus.redirect_direction(HomeTab::Friends.id());
        } else if current_focused {
            bp.focus.moved=true;
        }
        if let Some(old)=previous.as_ref() {
            let sc=bp.scroller(FAVORITE_RAIL);
            if !same_owner {
                *sc=Default::default();
            } else if old.pitch.is_finite()&&old.pitch>0.0&&pitch.is_finite()&&pitch>0.0&&old.pitch!=pitch {
                // Retain the same fractional card position across density
                // changes. Normal rail reveal/clamp keeps the selected ID visible.
                let ratio=pitch/old.pitch;
                sc.pos*=ratio;
                sc.target*=ratio;
            }
        }
    }
    ui.ctx().data_mut(|d|{
        d.insert_temp(key,FavoriteRailReceipt{frame,view,cards,pitch});
    });
    changed
}

#[allow(clippy::too_many_arguments)]
fn draw_home_friend_favorites(
    bp: &mut BigPicture, ui: &Ui, left: f32, top: f32, width: f32, clip: Rect,
    favorites: &[HomeFriendFavorite], s: f32, favorite_view:FavoriteRailView,
) -> (f32, Option<HomeAction>) {
    let favorites=if favorite_view.owner.is_some(){favorites}else{&[]};
    let compact=favorite_view.compact;
    if !width.is_finite()||width<=0.0||!s.is_finite()||s<=0.0 {
        retire_favorite_rail_contact(ui);
        return (0.0,None);
    }
    let card_w=((if compact{176.0}else{206.0})*s).min(width);
    let card_h=if compact{46.0*s}else{62.0*s};
    let gap=if compact{8.0*s}else{10.0*s};
    let transition=prepare_favorite_rail(bp,ui,favorite_view,
        favorites.iter().map(HomeFriendFavorite::id).collect(),card_w+gap);
    if favorites.is_empty() {
        return (0.0, None);
    }
    let p = ui.painter().with_clip_rect(clip);
    paint::line(&p, pos2(left, top), Align2::LEFT_TOP, t!("Favorites"),
        w::font_medium(18.0 * s), Color32::WHITE, width);
    let y = top + 32.0 * s;
    let row = Rect::from_min_size(pos2(left,y), vec2(width,card_h));
    let content_w = favorites.len() as f32 * (card_w + gap) - gap;
    let mut input = HomeRailInput::begin(bp, ui, FAVORITE_RAIL, row, clip, content_w, s, false);
    if transition {
        // Keep the real registration but a touch that began before the new
        // geometry/owner cannot open this or a newly exposed neighboring card.
        input.press_at=None;
        input.released_card=None;
    }
    let mut action = None;
    for (i, favorite) in favorites.iter().enumerate() {
        let local_x = i as f32 * (card_w + gap);
        let rect = Rect::from_min_size(pos2(left+local_x-input.scroll, y), vec2(card_w, card_h));
        let id = favorite.id();
        let (hit, open) = input.item_with_confirm_gate(bp, ui, id, rect, gap,
            !transition && ui.ctx().current_pass_index() == 0 && !ui.ctx().will_discard());
        if open && !transition && ui.ctx().current_pass_index()==0
            && !ui.ctx().will_discard() && action.is_none()
        {
            bp.focus.current = Some(id);
            action = Some(HomeAction::OpenFriend(favorite.card.steam_id));
        }
        if !rect.intersects(clip) { continue; }
        let p=p.with_clip_rect(rect.intersect(clip));
        let alpha = if hit.focused { 66 } else { 36 };
        p.rect_filled(rect, CornerRadius::ZERO, Color32::from_rgba_unmultiplied(172, 178, 201, alpha));
        let friend = &favorite.card;
        let inset=(if compact{10.0*s}else{15.0*s}).min(card_w*0.15);
        let avatar_size=(if compact{26.0*s}else{31.0*s}).min((card_w-2.0*inset).max(0.0));
        let avatar = Rect::from_min_size(rect.min + vec2(inset,(card_h-avatar_size)*0.5), vec2(avatar_size,avatar_size));
        let avatar_url = art::avatar(friend.avatar_hash.as_deref());
        if !w::paint_cover_first(ui, avatar, &[avatar_url.as_str()], CornerRadius::ZERO) {
            p.rect_filled(avatar, CornerRadius::ZERO, SpPalette::GREYNEUTRAL_5);
            p.text(avatar.center(), Align2::CENTER_CENTER, icons::USER, w::font(15.0 * s), SpPalette::FIELD_LABEL);
        }
        let presence = if !favorite.online { Color32::from_gray(154) }
            else if friend.in_game { SpPalette::PLAY_GREEN }
            else { SpPalette::FRIEND_ONLINE };
        let bar = home_scene_paint::paint_home_friend_presence_bar(&p, avatar, s, presence);
        let text_x = bar.right() + 6.0 * s;
        let available = (rect.right()-text_x-8.0*s).max(1.0);
        let (name_y,status_y)=if compact{(5.0*s,25.0*s)}else{(11.5*s,32.0*s)};
        paint::line(&p, pos2(text_x, rect.top()+name_y), Align2::LEFT_TOP,
            &friend.name, w::font(15.0*s), Color32::WHITE, available);
        paint::line(&p, pos2(text_x, rect.top()+status_y), Align2::LEFT_TOP,
            &friend.status_text, w::font(12.0*s), presence, available);
        if hit.focused {
            bp.focus.hide_ring();
            paint_news_entry_border(&p, rect, clip, s, true);
        }
    }
    input.finish(bp, ui, content_w);
    (32.0*s + card_h + if compact{14.0*s}else{24.0*s}, action)
}

struct HomeActivityLine {
    offset: egui::Vec2,
    galley: std::sync::Arc<egui::Galley>,
    ink: Color32,
}

pub(crate) fn activity_comment_label(count: u32) -> String {
    format!("{}: {count}", t!("Comments"))
}

fn home_activity_card_text(
    p: &Painter, row: &HomeFriendActivityRow, meta: &str, width: f32, s: f32,
) -> (f32, Vec<HomeActivityLine>) {
    let inset = (14.0 * s).min(((width - 1.0) / 2.0).max(0.0));
    let text_w = (width - inset * 2.0).max(1.0);
    let comments = row.comments.map(activity_comment_label);
    let mut lines = Vec::with_capacity(6);
    let mut y = 9.0 * s;
    for (text, font, ink, max_rows) in [
        (meta, w::font(12.0 * s), SpPalette::FIELD_LABEL, 2),
        (&row.action, w::font(16.0 * s), Color32::WHITE, 1),
        (&row.title, w::font_medium(16.0 * s), Color32::WHITE, 2),
        (&row.body, w::font(15.0 * s), Color32::WHITE, 3),
        // Localized captions and all ten digits must fit even on narrow cards.
        (comments.as_deref().unwrap_or_default(), w::font(12.0 * s), SpPalette::FIELD_LABEL, usize::MAX),
        (row.likes.as_deref().unwrap_or_default(), w::font(12.0 * s), SpPalette::FIELD_LABEL, usize::MAX),
    ] {
        let text = text.trim();
        if text.is_empty() {
            continue;
        }
        if !lines.is_empty() {
            y += 5.0 * s;
        }
        // Bound preprocessing even if a friend's entire post is very long.
        // The shaper retains line breaks and adds an ellipsis if the card fills.
        let summary = match text.char_indices().nth(768) {
            Some((cut, _)) => format!("{}…", text[..cut].trim_end()),
            None => text.to_owned(),
        };
        let mut job = egui::text::LayoutJob::simple(summary, font, ink, text_w);
        job.wrap.max_rows = max_rows;
        job.wrap.break_anywhere = max_rows != 3;
        job.wrap.overflow_character = Some('…');
        let galley = p.layout_job(job);
        let offset = vec2(inset, y);
        y += galley.size().y;
        lines.push(HomeActivityLine { offset, galley, ink });
    }
    ((y + 10.0 * s).max(62.0 * s), lines)
}

fn friend_activity_notice(activity: &HomeFriendActivity, online: bool) -> Option<&'static str> {
    match activity {
        HomeFriendActivity::Inactive => None,
        // The upstream withholds the feed both offline and without a valid
        // session. Use the actual link, never restore a retained foreign row.
        HomeFriendActivity::Offline if online => Some(t!("Unavailable")),
        _ if !online => Some(t!("Offline")),
        HomeFriendActivity::Loading => Some(t!("Loading…")),
        HomeFriendActivity::Unavailable => Some(t!("Could not load activity.")),
        HomeFriendActivity::Ready(rows) if rows.is_empty() => Some(t!("No recent activity")),
        _ => None,
    }
}

#[derive(Clone, Copy, PartialEq)]
enum FriendActivityIdentity {
    Author(SteamId),
    Object { author: SteamId, target: HomeActivityTarget },
}

// One retained paint proves one exact activity action, never the feed contents.
#[derive(Clone, Copy)]
struct FriendActivityWitness {
    session: FriendReaderSession,
    scope: HomeOpenScope,
    frame: u64,
    scroll: f32,
    item: HomePresented,
    identity: FriendActivityIdentity,
}

fn friend_activity_action_rect(card: Rect, body: Rect, header_bottom: f32, scale: f32) -> Rect {
    if body.is_positive() && card.height() > body.height() {
        // Long text can extend below the viewport. Only the real author
        // band, including its label and hit area, represents this action.
        let height = header_bottom.max(44.0 * scale).max(paint::MIN_HIT_TARGET_PX).min(card.height());
        Rect::from_min_size(card.min, vec2(card.width(), height))
    } else {
        card
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_home_friend_activity(
    bp: &mut BigPicture, ui: &Ui, left: f32, top: f32, width: f32, clip: Rect,
    activity: &HomeFriendActivity, owner: Option<SteamId>, s: f32, hit_clip: Rect, online: bool,
    passive_reflow: bool,
) -> (f32, Option<HomeAction>) {
    // Preserve the exact reader origin while a live feed briefly loads.
    // Retire on manual navigation, revoked scope or a missing/ambiguous row.
    let session_id=friend_reader_session_key(ui.ctx());
    let origin_id=friend_reader_origin_key(ui.ctx());
    let home_id=home_open_state_id(ui);
    let (session,scope,active,manual,fresh,origin)=ui.ctx().data(|d| {
        let state=d.get_temp::<HomeOpenState>(home_id);
        (d.get_temp::<FriendReaderSession>(session_id),state.as_ref().and_then(|s|s.scope),
            state.as_ref().is_some_and(|s|s.active),state.as_ref().is_some_and(|s|s.manual),
            state.as_ref().is_some_and(|s|s.fresh_confirm),d.get_temp::<FriendReaderOrigin>(origin_id))
    });
    let ctx = ui.ctx();
    let pass=ctx.current_pass_index()==0&&!ctx.will_discard();
    let frame = ctx.cumulative_frame_nr();
    let witness_key = Id::unique(("steam-home-friend-action-witness", ctx.viewport_id()));
    let prior = pass.then(|| ctx.data_mut(|d| take_home_temp::<FriendActivityWitness>(d, witness_key))).flatten();
    let body = hit_clip.intersect(ui.clip_rect());
    let scroll = bp.scroller("page").pos;
    let observed_focus = bp.focus.current;
    let eligible = scope.zip(session).filter(|(scope, session)| {
        passive_reflow && pass && active && online && !manual && !fresh
            && !bp.focus.by_pointer && !bp.focus.moved && bp.focus.last_dir.is_none()
            && scope.tab == HomeTab::Friends && scope.visit == bp.page_focus_epoch
            && owner == Some(session.owner) && scope.account == Some((session.owner, session.launch))
            && scroll.is_finite() && scroll == bp.scroller("page").target
            && body.is_finite() && body.is_positive()
            && !super::content_transition::pointer_or_key(ctx)
            && !ui.input(|i| i.pointer.primary_down() || i.raw.events.iter().any(|event| matches!(event, egui::Event::Touch { .. })))
    });
    let mut observed = None;
    let mut matches = 0u8;
    let mut observe = |id: Id, target: Option<HomeOpenTarget>, rect: Rect, identity| {
        if eligible.is_some() && observed_focus == Some(id) {
            matches = matches.saturating_add(1);
            observed = target.map(|target| (HomePresented { id, target, rect, clip: body }, identity));
        }
    };
    let mut restore=None;
    if pass && active && let Some(origin)=origin
        && origin.arrived && scope.is_some_and(|scope|origin.returning(session,scope))
    {
        let (pressed,held_or_release,back_held)=ui.input(|i|(i.pointer.primary_pressed(),
            i.pointer.primary_down()||i.pointer.primary_released(),
            i.key_down(egui::Key::Escape)));
        let abandon=manual||bp.focus.last_dir.is_some()||pressed
            ||(fresh&&bp.focus.current!=Some(origin.object)&&bp.focus.current!=Some(HomeTab::Friends.id()));
        if abandon || owner!=Some(origin.session.owner) || !online {
            ui.ctx().data_mut(|d|d.remove::<FriendReaderOrigin>(origin_id));
        } else if !held_or_release && !back_held {
            match activity {
                HomeFriendActivity::Ready(rows)=>{
                    ui.ctx().data_mut(|d|d.remove::<FriendReaderOrigin>(origin_id));
                    // Repositioning or retiring a missing/ambiguous origin
                    // must never replay a stale press or release on this frame.
                    bp.focus.take_press();
                    bp.focus.suppress_drawer_pointer();
                    ui.ctx().data_mut(|d|{
                        let state=d.get_temp_mut_or_default::<HomeOpenState>(home_id);
                        state.manual=true;
                        state.pointer=None;
                    });
                    if origin.unique_object(rows) && HomeActivityTarget::Post.openable() {
                        restore=Some(origin);
                        bp.focus.current=Some(origin.object);
                        bp.focus.by_pointer=false;
                        bp.focus.moved=false;
                        bp.preferred=Some(origin.object);
                    }
                }
                HomeFriendActivity::Loading=>{
                    // While waiting for a refreshed/reordered list, quarantine
                    // stale presses so held Back/A cannot fire neighboring rows.
                    bp.focus.take_press();
                }
                _=>{
                    bp.focus.take_press();
                    ui.ctx().data_mut(|d|d.remove::<FriendReaderOrigin>(origin_id));
                }
            }
        } else if back_held {
            // Long-press B / held Escape across return must not trigger old actions.
            bp.focus.take_press();
            ui.ctx().data_mut(|d|{
                let state=d.get_temp_mut_or_default::<HomeOpenState>(home_id);
                state.manual=true;
                state.pointer=None;
            });
        }
    }
    if matches!(activity, HomeFriendActivity::Inactive) {
        return (0.0, None);
    }
    let p = ui.painter().with_clip_rect(clip);
    let heading_y = top + 24.0 * s;
    paint::line(&p, pos2(left,heading_y), Align2::LEFT_TOP, t!("Activity"),
        w::font_medium(18.0*s), Color32::WHITE, width);
    let mut y = heading_y + 32.0 * s;
    let mut action = None;
    // Home uses the production frame's authenticated owner/login, not the
    // cached roster owner alone. The shared composer emits a local intent;
    // there is no direct send (or new unhandled HomeAction) in this renderer.
    if let Some(owner) = owner.filter(|_| online && !matches!(activity, HomeFriendActivity::Offline | HomeFriendActivity::Inactive)) {
        let scope = ui.ctx().data(|d| d.get_temp::<HomeOpenState>(home_id))
            .and_then(|state| state.scope)
            .filter(|scope| scope.tab == HomeTab::Friends && scope.visit == bp.page_focus_epoch)
            .and_then(|scope| scope.account.filter(|&(id,login)| id == owner && login != 0))
            .map(|(owner,login)| super::detail::StatusScope {owner,login,app_id:None,
                visit:bp.page_focus_epoch,language: super::detail::status_language(None)});
        if scope.is_some() {
            let (height, _) = super::detail::draw_status_composer(bp,ui,
                Rect::from_min_size(pos2(left,y),vec2(width,1.0)),hit_clip,None,scope,
                t!("Post a status to friends"),s);
            bp.steam_home_navigation.record_shared_control(&bp.focus, ui.ctx(), |id| {
                id == super::detail::status_scope_editor_id(None)
                    || id == Id::unique(("status-confirm", None::<AppId>))
                    || id == Id::unique(("status-discard", None::<AppId>))
            });
            y += height;
        }
    } else if !online || matches!(activity,HomeFriendActivity::Offline) {
        let (height, _) = super::detail::draw_status_composer(bp,ui,
            Rect::from_min_size(pos2(left,y),vec2(width,1.0)),hit_clip,None,None,
            t!("Post a status to friends"),s);
        y += height;
    }
    if let Some(owner) = owner.filter(|_| online && matches!(activity, HomeFriendActivity::Ready(_) | HomeFriendActivity::Unavailable)) {
        let language = i18n::language().steam_name();
        let button = Rect::from_min_size(pos2(left, y), vec2((174.0*s).min(width), 42.0*s));
        let id = Id::unique(("steam-home-refresh-activity", owner, language));
        let checked = home_open_item(bp, ui, id, HomeOpenTarget::RefreshActivity(owner, language),
            button, hit_clip, false, false, false, false);
        let hit = checked.hit;
        p.rect_filled(button, CornerRadius::ZERO, if hit.focused { SpPalette::GREYNEUTRAL_7 } else { SpPalette::GREYNEUTRAL_6 });
        p.text(button.center(), Align2::CENTER_CENTER, t!("Refresh"), w::font(15.0*s), Color32::WHITE);
        if hit.focused { bp.focus.ring_around(button, 0.0); }
        if checked.open { action = Some(HomeAction::RefreshFriendActivity(owner, language)); }
        y += button.height() + 8.0*s;
    }
    if let Some(note) = friend_activity_notice(activity, online) {
        return (y-top + paint_lower_empty_notice(&p, left, y, width, note, s), action);
    }
    let HomeFriendActivity::Ready(rows) = activity else { return (0.0, None) };
    let mut previous_date: Option<&str> = None;
    for row in rows {
        let first_day = previous_date != Some(row.date.as_str());
        let meta = if row.name.is_empty() { row.date.clone() } else if first_day {
            format!("{} · {}", row.date, row.name)
        } else { row.name.clone() };
        let (height, lines) = home_activity_card_text(&p, row, &meta, width, s);
        let rect = Rect::from_min_size(pos2(left,y), vec2(width,height));
        let header_bottom = lines.first().map_or(0.0, |line| line.offset.y + line.galley.size().y + 6.0 * s);
        let author_rect = friend_activity_action_rect(rect, body, header_bottom, s);
        let author_target = HomeOpenTarget::Activity(owner, row.author);
        let header_only = author_rect != rect;
        observe(row.focus_id, Some(author_target), author_rect, FriendActivityIdentity::Author(row.author));
        let checked = home_open_item_impl(bp, ui, row.focus_id, author_target,
            author_rect, hit_clip, false, false, header_only && !body.expand(0.005).contains_rect(author_rect),
            false, header_only);
        let hit = checked.hit;
        if checked.open && action.is_none() {
            bp.focus.current = Some(row.focus_id);
            action = Some(HomeAction::OpenFriend(row.author));
        }
        if rect.intersects(clip) {
            let bg = if hit.focused { SpPalette::GREYNEUTRAL_7 } else { SpPalette::GREYNEUTRAL_6 };
            p.rect_filled(rect, CornerRadius::ZERO, bg);
            let card_p = p.with_clip_rect(clip.intersect(rect));
            for HomeActivityLine { offset, galley, ink } in lines {
                // Feed content is not a semantic QA label. Paint only inside
                // this card; leave its group/author and object targets intact.
                let origin = rect.min + offset - galley.rect.min.to_vec2();
                card_p.galley(origin, galley, ink);
            }
            if hit.focused {
                bp.focus.hide_ring();
                paint_news_entry_border(&p, author_rect, body, s, true);
            }
        }
        previous_date = Some(row.date.as_str());
        y += height + 8.0 * s;
        for object in &row.objects {
            let inset = 18.0 * s;
            let rect = Rect::from_min_size(pos2(left + inset, y), vec2((width - inset).max(1.0), 38.0*s));
            let openable = object.target.openable() && owner.is_some();
            let object_target = HomeOpenTarget::ActivityObject(owner, row.focus_id, object.focus_id);
            observe(object.focus_id, openable.then_some(object_target), rect,
                FriendActivityIdentity::Object { author: row.author, target: object.target });
            let mut focused = false;
            if openable {
                let checked = home_open_item(bp, ui, object.focus_id, object_target,
                    rect, hit_clip, false, false, false, false);
                focused = checked.hit.focused;
                if let Some(origin)=restore.filter(|origin|origin.event==row.focus_id&&origin.object==object.focus_id) {
                    let viewport=hit_clip.intersect(ui.clip_rect());
                    let old=bp.scroller("page").pos;
                    if let Some(target)=origin.offset(rect,viewport,old,s) {
                        let scroll=bp.scroller("page");
                        scroll.pos=target;
                        scroll.target=target;
                        bp.focus.moved=false;
                        ui.ctx().request_repaint();
                    }
                }
                if checked.open && action.is_none() {
                    bp.focus.current = Some(object.focus_id);
                    if matches!(object.target, HomeActivityTarget::Post | HomeActivityTarget::StatusThread) && pass
                        && let (Some(session),Some(scope))=(session,scope)
                        && owner==Some(session.owner) && scope.account==Some((session.owner,session.launch))
                        && scope.tab==HomeTab::Friends && scope.visit==bp.page_focus_epoch
                    {
                        let viewport=hit_clip.intersect(ui.clip_rect());
                        let gap=rect.top()-viewport.top();
                        if rect.is_finite()&&rect.is_positive()&&viewport.is_finite()&&viewport.is_positive()&&gap.is_finite() {
                            let origin=FriendReaderOrigin {session,event:row.focus_id,object:object.focus_id,
                                visit:scope.visit,frame:ui.ctx().cumulative_frame_nr(),gap,scale:s,
                                child_seen:false,arrived:false,first_back:None};
                            ui.ctx().data_mut(|d|d.insert_temp(origin_id,origin));
                        }
                    }
                    action = Some(HomeAction::OpenActivityObject(owner, row.focus_id, object.focus_id));
                }
                if let Some(response) = checked.hit.response {
                    response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, ui.is_enabled(), &object.label));
                }
            }
            if rect.intersects(clip) {
                p.rect_filled(rect, CornerRadius::ZERO, if focused { SpPalette::GREYNEUTRAL_7 } else { SpPalette::GREYNEUTRAL_6 });
                let caption = if openable { object.label.clone() } else { format!("{} · {}", object.label, t!("Unavailable")) };
                paint::line(&p, rect.left_center() + vec2(12.0*s, 0.0), Align2::LEFT_CENTER,
                    &caption, w::font(14.0*s), if openable { Color32::WHITE } else { SpPalette::FIELD_LABEL },
                    (rect.width() - 24.0*s).max(1.0));
                if focused {
                    bp.focus.hide_ring();
                    paint_news_entry_border(&p, rect, clip, s, true);
                }
            }
            y += 42.0*s;
        }
    }
    if let Some((scope, session)) = eligible
        && matches == 1 && restore.is_none() && action.is_none()
        && bp.focus.current == observed_focus
        && let Some((item, identity)) = observed
        && item.rect.is_finite() && item.rect.is_positive()
        && item.rect.left() >= body.left() && item.rect.right() <= body.right()
        && item.rect.height() <= body.height()
    {
        if body.contains_rect(item.rect) && bp.focus.reader_visible_focus(ctx) == Some(item.id) {
            ctx.data_mut(|d| d.insert_temp(witness_key, FriendActivityWitness {
                session, scope, frame, scroll, item, identity,
            }));
        } else if let Some(old) = prior
            && old.session == session && old.scope == scope && old.scroll == scroll
            && old.frame.checked_add(1) == Some(frame)
            && old.item.id == item.id && old.item.target == item.target && old.identity == identity
            && old.item != item
        {
            // Let the existing page scroller clamp and settle. This paint
            // does not activate or transfer focus to a different registration.
            let start = scroll + item.rect.top() - body.top();
            let page = bp.scroller("page");
            page.reveal(start, start + item.rect.height(), body.height(), 0.0);
            if page.target != scroll {
                bp.focus.take_press();
                ctx.request_repaint();
            }
        }
    }
    (y-top, action)
}

/// Official calibrated 1.42x SteamOS Friends tab (`home.tab.friends.default.layout.json`):
/// - Online-only friends: compact `206×62 CSS` sharp cards (`rgba(172,178,201,0.14)`),
///   `32×32` avatar + `2.5×31` `#4CB4FF` bar + `15px #B3DFFF` name + `12px #4CB4FF` status.
/// - In-game friends: `378×152 CSS` sharp cards (`gap 10 CSS`) with left `86×129 CSS` (2:3)
///   game portrait, right `16px #FFFFFF` title, `12px #59BF40` playing status, `32×32` avatar
///   + `2.5×31 #59BF40` bar + `16px #C2FFB3` friend name, and `12px #8B929A` "In library" label.
#[allow(clippy::too_many_arguments)]
fn draw_friends_panel_calibrated(
    bp: &mut BigPicture,
    ui: &Ui,
    left: f32,
    top: f32,
    width: f32,
    clip: Rect,
    model: &HomeModel,
    css: f32,
    portrait_art: Option<gap15::PortraitArt<'_>>,
) -> (f32, Option<HomeAction>) {
    if model.friends.is_empty() {
        return (
            paint_lower_empty_notice(ui.painter(), left, top, width, if matches!(model.friend_activity, HomeFriendActivity::Offline) { t!("Unavailable") } else { t!("No friends online") }, css),
            None,
        );
    }

    let online_only: Vec<&HomeFriendCard> = model
        .friends
        .iter()
        .filter(|f| !f.in_game && f.game_app_id.is_none_or(|app| app == 0))
        .collect();
    let playing = home_playing_groups(&model.friends);

    let card_bg = Color32::from_rgba_unmultiplied(172, 178, 201, 36);
    let card_bg_focused = Color32::from_rgba_unmultiplied(172, 178, 201, 66);
    let online_blue = Color32::from_rgb(76, 180, 255);
    let online_name = Color32::from_rgb(179, 223, 255);
    let ingame_name = Color32::from_rgb(194, 255, 179);
    let muted_ink = Color32::from_rgb(139, 146, 154);

    let mut cursor_y = top;
    let mut action = None;

    if !online_only.is_empty() {
        let heading_h = 22.0 * css;
        paint::line(
            ui.painter(),
            pos2(left, cursor_y),
            Align2::LEFT_TOP,
            t!("Online"),
            w::font_medium(18.0 * css),
            Color32::WHITE,
            width,
        );
        cursor_y += heading_h + 10.0 * css;

        let card_w = 206.0 * css;
        let card_h = 62.0 * css;
        let gap = 10.0 * css;
        let row = Rect::from_min_size(pos2(left, cursor_y), vec2(width, card_h));
        let content_w = (online_only.len() as f32 * (card_w + gap) - gap).max(0.0);
        let input = HomeRailInput::begin_friend(bp, ui, "steam-home-friends-online", row, clip,
            content_w, css, model.friend_owner, online_only.iter().map(|f|home_friend_row_id(f)).collect());
        for (i, friend) in online_only.iter().enumerate() {
            let local_x = i as f32 * (card_w + gap);
            let rect = Rect::from_min_size(pos2(left + local_x - input.scroll, cursor_y), vec2(card_w, card_h));
            let id = home_friend_row_id(friend);
            let (hit, open) = input.item(bp, ui, id, rect, card_w * 0.35 + gap);
            if open && action.is_none() {
                bp.focus.current = Some(id);
                action = Some(HomeAction::OpenFriend(friend.steam_id));
            }
            if rect.right() < clip.left() - 40.0 * css || rect.left() > clip.right() + 40.0 * css {
                continue;
            }
            let p = ui.painter();
            p.rect_filled(rect, CornerRadius::ZERO, if hit.focused { card_bg_focused } else { card_bg });
            let av_side = 31.0 * css;
            let av_rect = Rect::from_min_size(
                pos2(rect.left() + 16.5 * css, rect.top() + 15.5 * css),
                vec2(av_side, av_side),
            );
            let av_url = art::avatar(friend.avatar_hash.as_deref());
            if !w::paint_cover_first(ui, av_rect, &[av_url.as_str()], CornerRadius::ZERO) {
                p.rect_filled(av_rect, CornerRadius::ZERO, SpPalette::GREYNEUTRAL_5);
                p.text(av_rect.center(), Align2::CENTER_CENTER, icons::USER, w::font(15.0 * css), SpPalette::FIELD_LABEL);
            }
            let bar = home_scene_paint::paint_home_friend_presence_bar(p, av_rect, css, online_blue);
            let text_x = bar.right() + 6.0 * css;
            let max_text_w = (rect.right() - text_x - 8.0 * css).max(1.0);
            paint::line(
                p,
                pos2(text_x, rect.top() + 11.5 * css),
                Align2::LEFT_TOP,
                &friend.name,
                w::font(15.0 * css),
                online_name,
                max_text_w,
            );
            let status = if friend.status_text.is_empty() { t!("Online") } else { friend.status_text.as_str() };
            paint::line(
                p,
                pos2(text_x, rect.top() + 30.5 * css),
                Align2::LEFT_TOP,
                status,
                w::font(12.0 * css),
                online_blue,
                max_text_w,
            );
            if hit.focused {
                bp.focus.hide_ring();
                paint_news_entry_border(p, rect, clip, css, true);
            }
        }
        input.finish(bp, ui, content_w);
        cursor_y += card_h + if playing.is_empty() { 0.0 } else { 24.0 * css };
    }

    if !playing.is_empty() {
        let count: usize = playing.iter().map(|group| group.count).sum();
        let heading = t!("Friends playing right now: {n}", n = count);
        paint::line(
            ui.painter(),
            pos2(left, cursor_y),
            Align2::LEFT_TOP,
            &heading,
            w::font_medium(18.0 * css),
            Color32::WHITE,
            width,
        );
        cursor_y += 22.0 * css + 10.0 * css;

        let card_w = 378.0 * css;
        let card_h = 152.0 * css;
        let gap = 10.0 * css;
        let row = Rect::from_min_size(pos2(left, cursor_y), vec2(width, card_h));
        let content_w = (playing.len() as f32 * (card_w + gap) - gap).max(0.0);
        let input = HomeRailInput::begin_friend(bp, ui, "steam-home-friends", row, clip,
            content_w, css, model.friend_owner, playing.iter().flat_map(playing_group_ids).collect());
        for (i, group) in playing.iter().enumerate() {
            let friend = group.first;
            let local_x = i as f32 * (card_w + gap);
            let rect = Rect::from_min_size(pos2(left + local_x - input.scroll, cursor_y), vec2(card_w, card_h));
            let app = friend.game_app_id.filter(|&app| app != 0);
            let id = home_friend_row_id(friend);
            let avatar_top = rect.top() + 72.5 * css;
            // The game and the individual avatars are separate targets.
            // Do not overlap pointer rectangles or let A open two destinations.
            let game_hit = if app.is_some() {
                Rect::from_min_max(rect.min, pos2(rect.right(), avatar_top))
            } else { rect };
            let (hit, open) = input.item(bp, ui, id, game_hit, card_w * 0.35 + gap);
            if open && action.is_none() {
                bp.focus.current = Some(id);
                action = Some(home_friend_game_action(friend));
            }
            let av_side = (if group.count == 1 { 31.0 } else { 25.0 }) * css;
            let member_x = rect.left() + 116.5 * css;
            let mut members = [None; HOME_PLAYING_AVATARS];
            for (index, member) in group.avatars.iter().flatten().enumerate() {
                let avatar = Rect::from_min_size(
                    pos2(member_x + index as f32 * (av_side + 5.0 * css), avatar_top),
                    vec2(av_side, av_side),
                );
                let focused = if let Some(app) = app {
                    let member_id = home_playing_member_id(app, member.steam_id);
                    let (member_hit, open) = input.item(bp, ui, member_id, avatar, card_w * 0.35 + gap);
                    if let Some(response) = &member_hit.response {
                        response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, ui.is_enabled(), &member.name));
                    }
                    if open && action.is_none() {
                        bp.focus.current = Some(member_id);
                        action = Some(HomeAction::OpenFriend(member.steam_id));
                    }
                    member_hit.focused
                } else { false };
                members[index] = Some((member, avatar, focused));
            }
            if !rect.intersect(clip).is_positive() { continue; }
            let p = ui.painter();
            p.rect_filled(rect, CornerRadius::ZERO, if hit.focused { card_bg_focused } else { card_bg });

            // Left 86×129 CSS (2:3 portrait) game cover (`home.tab.friends.default.layout.json` node 178).
            // Strictly follow TB-0 portrait chain (local `_schinese`/hash/custom override ->
            // localized CDN -> `portrait.png?v=2`), never stretching a horizontal `header` image.
            let cover_rect = Rect::from_min_size(
                rect.min + vec2(12.0 * css, 11.0 * css),
                vec2(86.0 * css, 129.0 * css),
            );
            if let Some(gid) = friend.game_app_id.filter(|&g| g != 0) {
                let lookup = gap15::portrait_art(ui, portrait_art, gid, cover_rect);
                paint_home_friend_portrait_with_lookup(ui, cover_rect, &lookup, crate::local_art::is_registered_uri);
            } else {
                p.rect_filled(cover_rect, CornerRadius::ZERO, SpPalette::GREYNEUTRAL_2);
            }

            let text_x = rect.left() + 108.0 * css;
            let max_text_w = (rect.right() - text_x - 12.0 * css).max(1.0);
            let title_text = if group.count>1 {
                members.iter().flatten().find(|(_,_,focused)|*focused).map(|(member,_,_)|member.name.as_str())
                    .unwrap_or_else(|| if friend.status_text.is_empty(){friend.name.as_str()}else{friend.status_text.as_str()})
            } else if friend.status_text.is_empty() {
                friend.name.as_str()
            } else {
                friend.status_text.as_str()
            };
            paint::line(
                p,
                pos2(text_x, rect.top() + 20.0 * css),
                Align2::LEFT_TOP,
                title_text,
                w::font(16.0 * css),
                Color32::WHITE,
                max_text_w,
            );
            let status = home_playing_caption(group.count);
            paint::line(
                p,
                pos2(text_x, rect.top() + 43.5 * css),
                Align2::LEFT_TOP,
                &status,
                w::font(12.0 * css),
                SpPalette::PLAY_GREEN,
                max_text_w,
            );

            for (member, avatar, focused) in members.into_iter().flatten() {
                if !avatar.intersect(clip).is_positive() { continue; }
                let avatar_url = art::avatar(member.avatar_hash.as_deref());
                if !w::paint_cover_first(ui, avatar, &[avatar_url.as_str()], CornerRadius::ZERO) {
                    p.rect_filled(avatar, CornerRadius::ZERO, SpPalette::GREYNEUTRAL_5);
                    p.text(avatar.center(), Align2::CENTER_CENTER, icons::USER, w::font(15.0 * css), SpPalette::FIELD_LABEL);
                }
                if group.count == 1 {
                    let bar = home_scene_paint::paint_home_friend_presence_bar(p, avatar, css, SpPalette::PLAY_GREEN);
                    let name_x = bar.right() + 6.0 * css;
                    paint::line(p, pos2(name_x, avatar.center().y), Align2::LEFT_CENTER,
                        &member.name, w::font(16.0 * css), ingame_name, (rect.right() - name_x - 10.0 * css).max(1.0));
                }
                if focused {
                    bp.focus.hide_ring();
                    paint_news_entry_border(p, avatar, clip, css, true);
                }
            }
            if friend.owns_game {
                paint::line(
                    p,
                    pos2(text_x, rect.top() + 114.0 * css),
                    Align2::LEFT_TOP,
                    t!("In library"),
                    w::font(12.0 * css),
                    muted_ink,
                    max_text_w,
                );
            }
            if hit.focused {
                bp.focus.hide_ring();
                paint_news_entry_border(p, rect, clip, css, true);
            }
        }
        input.finish(bp, ui, content_w);
        cursor_y += card_h;
    }

    ((cursor_y - top).max(0.0), action)
}

#[allow(clippy::too_many_arguments)]
fn draw_friends_panel(
    bp: &mut BigPicture,
    ui: &Ui,
    left: f32,
    top: f32,
    width: f32,
    clip: Rect,
    model: &HomeModel,
    reduced_motion: bool,
    s: f32,
) -> (f32, Option<HomeAction>) {
    if model.friends.is_empty() {
        return (
            paint_lower_empty_notice(ui.painter(), left, top, width, if matches!(model.friend_activity, HomeFriendActivity::Offline) { t!("Unavailable") } else { t!("No friends online") }, s),
            None,
        );
    }

    let card_w = 280.0 * s;
    let banner_h = 104.0 * s;
    let footer_h = 64.0 * s;
    let card_h = banner_h + footer_h;
    let gap = SpMetrics::CAROUSEL_CARD_GAP * s;
    let cr = primitives::corner_radius(SpMetrics::RADIUS_SM * s);

    let mut action = None;
    let rows = home_playing_groups(&model.friends).into_iter()
        .chain(model.friends.iter().filter(|f| !f.in_game && f.game_app_id.is_none_or(|app| app == 0))
            .map(HomePlayingGroup::new))
        .collect::<Vec<_>>();
    let row = Rect::from_min_size(pos2(left, top), vec2(width, card_h));
    let content_w = (rows.len() as f32 * (card_w + gap) - gap).max(0.0);
    let input = HomeRailInput::begin_friend(bp, ui, "steam-home-friends", row, clip,
        content_w, s, model.friend_owner, rows.iter().flat_map(playing_group_ids).collect());
    for (i, group) in rows.iter().enumerate() {
        let (friend, count) = (group.first, group.count);
        let local_x = i as f32 * (card_w + gap);
        let rect = Rect::from_min_size(pos2(left + local_x - input.scroll, top), vec2(card_w, card_h));
        let id = home_friend_row_id(friend);
        let app = friend.game_app_id.filter(|&id| id != 0);
        let split = rect.top() + banner_h;
        let game_hit = if app.is_some() {
            Rect::from_min_max(rect.min, pos2(rect.right(), split))
        } else { rect };
        let (hit, open) = input.item(bp, ui, id, game_hit, card_w * 0.35 + gap);
        if open && action.is_none() {
            bp.focus.current = Some(id);
            action = Some(home_friend_game_action(friend));
        }
        // The grouped footer is a fixed row of distinct visible targets.
        // Game hit stays above it; focused member exposes its own name.
        let grouped = app.is_some() && count>1;
        let av_side = (if grouped {28.0} else {36.0})*s;
        let mut members = [None; HOME_PLAYING_AVATARS];
        let mut focused_member = None;
        if let Some(app)=app {
            for (index,member) in group.avatars.iter().flatten().enumerate() {
                let avatar=Rect::from_min_size(
                    pos2(rect.left()+12.0*s+index as f32*(av_side+5.0*s),
                        if grouped {split+29.0*s}else{split+(footer_h-av_side)*0.5}),
                    vec2(av_side,av_side));
                let member_id=home_playing_member_id(app,member.steam_id);
                let member_rect=if grouped {avatar}else{Rect::from_min_max(pos2(rect.left(),split),rect.max)};
                let (member_hit,open)=input.item(bp,ui,member_id,member_rect,card_w*0.35+gap);
                if let Some(response)=&member_hit.response {
                    response.widget_info(||egui::WidgetInfo::labeled(egui::Role::Button,ui.is_enabled(),&member.name));
                }
                if open && action.is_none() {
                    bp.focus.current=Some(member_id);
                    action=Some(HomeAction::OpenFriend(member.steam_id));
                }
                if member_hit.focused {focused_member=Some(member);}
                members[index]=Some((member,avatar,member_hit.focused));
            }
        }

        if rect.right() < clip.left() - 40.0 * s || rect.left() > clip.right() + 40.0 * s {
            continue;
        }
        // Grouped member art must coincide with registered hit geometry.
        let shown = if grouped {rect}else{primitives::sp_capsule_card_rect(rect,hit.glow,reduced_motion)};
        let surface = if hit.focused {
            SpPalette::GREYNEUTRAL_7
        } else {
            SpPalette::GREYNEUTRAL_6
        };
        ui.painter().rect_filled(shown, cr, surface);

        let banner_rect = Rect::from_min_size(
            shown.min,
            vec2(shown.width(), (shown.height() * (banner_h / card_h)).max(1.0)),
        );
        let painted_banner = if let Some(gid) = friend.game_app_id.filter(|&g| g != 0) {
            let header_u = art::header(gid);
            let cap_u = art::capsule(gid);
            w::paint_cover_first(ui, banner_rect, &[header_u.as_str(), cap_u.as_str()], cr)
        } else {
            false
        };
        if !painted_banner {
            paint_art_placeholder(ui.painter(), banner_rect, cr);
        }

        // Group member paint uses the registered rectangles. The focused
        // name and count stay within their own clipped footer cells.
        if grouped {
            let p=ui.painter().with_clip_rect(rect.intersect(clip));
            let title=focused_member.map(|member|member.name.as_str()).unwrap_or_else(||
                if friend.status_text.is_empty(){friend.name.as_str()}else{friend.status_text.as_str()});
            paint::line(&p,pos2(rect.left()+12.0*s,split+4.0*s),Align2::LEFT_TOP,
                title,w::font_semibold(15.0*s),SpPalette::HIGH_EMPHASIS,
                (rect.width()-24.0*s).max(1.0));
            let mut after=rect.left()+12.0*s;
            for (member,avatar,focused) in members.into_iter().flatten() {
                let av_url=art::avatar(member.avatar_hash.as_deref());
                if !w::paint_cover_first(ui,avatar,&[av_url.as_str()],cr) {
                    p.rect_filled(avatar,cr,SpPalette::GREYNEUTRAL_5);
                    p.text(avatar.center(),Align2::CENTER_CENTER,icons::USER,
                        w::font(14.0*s),SpPalette::FIELD_LABEL);
                }
                p.rect_stroke(avatar,cr,Stroke::new((2.0*s).clamp(1.0,2.5),SpPalette::FRIEND_IN_GAME),StrokeKind::Inside);
                if focused {bp.focus.ring_around_clipped(avatar,SpMetrics::RADIUS_SM*s,clip);}
                after=avatar.right()+6.0*s;
            }
            let caption=home_playing_caption(count);
            paint::line(&p,pos2(after,split+43.0*s),Align2::LEFT_CENTER,
                &caption,w::font(SpTypography::ACTIVITY_META*s),SpPalette::FRIEND_IN_GAME,
                (rect.right()-after-10.0*s).max(1.0));
            p.rect_stroke(rect,cr,Stroke::new(1.0,SpPalette::GREYNEUTRAL_8.gamma_multiply(0.6)),StrokeKind::Inside);
            if hit.focused {bp.focus.ring_around(shown,SpMetrics::RADIUS_SM*s);}
            continue;
        }

        // Single or unknown game: retain the existing footer and route.
        let footer_cy = (banner_rect.bottom() + shown.bottom()) * 0.5;
        let av_rect = Rect::from_min_size(
            pos2(shown.left() + 12.0 * s, footer_cy - av_side * 0.5),
            vec2(av_side, av_side),
        );
        let av_url = art::avatar(friend.avatar_hash.as_deref());
        if !w::paint_cover_first(ui, av_rect, &[av_url.as_str()], cr) {
            let p = ui.painter();
            p.rect_filled(av_rect, cr, SpPalette::GREYNEUTRAL_5);
            p.text(
                av_rect.center(),
                Align2::CENTER_CENTER,
                icons::USER,
                w::font(16.0 * s),
                SpPalette::FIELD_LABEL,
            );
        }
        let presence_col = if friend.in_game {
            SpPalette::FRIEND_IN_GAME
        } else {
            SpPalette::FRIEND_ONLINE
        };
        let p = ui.painter();
        p.rect_stroke(
            av_rect,
            cr,
            Stroke::new((2.0 * s).clamp(1.0, 2.5), presence_col),
            StrokeKind::Inside,
        );

        let text_x = av_rect.right() + 10.0 * s;
        let max_text_w = (shown.right() - text_x - 10.0 * s).max(1.0);
        paint::line(
            p,
            pos2(text_x, banner_rect.bottom() + 10.0 * s),
            Align2::LEFT_TOP,
            if count > 1 && !friend.status_text.is_empty() { &friend.status_text } else { &friend.name },
            w::font_semibold(15.0 * s),
            SpPalette::HIGH_EMPHASIS,
            max_text_w,
        );
        let status = if count > 1 { t!("Friends playing right now: {n}", n = count) }
            else { friend.status_text.clone() };
        if !status.is_empty() {
            paint::line(
                p,
                pos2(text_x, banner_rect.bottom() + 34.0 * s),
                Align2::LEFT_TOP,
                &status,
                w::font(SpTypography::ACTIVITY_META * s),
                presence_col,
                max_text_w,
            );
        }
        p.rect_stroke(
            shown,
            cr,
            Stroke::new(1.0, SpPalette::GREYNEUTRAL_8.gamma_multiply(0.6)),
            StrokeKind::Inside,
        );
        if hit.focused {
            bp.focus.ring_around(shown, SpMetrics::RADIUS_SM * s);
        } else if focused_member.is_some() {
            bp.focus.ring_around_clipped(av_rect, SpMetrics::RADIUS_SM * s, clip);
        }
    }

    input.finish(bp, ui, content_w);
    (card_h, action)
}

pub(crate) fn discovery_queue_entry_id() -> Id {
    Id::unique("bp-steam-home-discovery-queue")
}

/// Native Button at nodes 134–146 of the Recommended scene. The reward
/// promotion and the reserved space above it depend on live Store content;
/// neither is synthesized when that feed is unavailable.
fn paint_recommended_discovery_entry(
    bp: &mut BigPicture,
    ui: &mut Ui,
    rect: Rect,
    clip: Rect,
    model: &HomeModel,
    u: f32,
) -> bool {
    let clip = clip.intersect(ui.clip_rect());
    let checked = home_open_item(bp, ui, discovery_queue_entry_id(), HomeOpenTarget::Discovery,
        rect, clip, false, false, false, false);
    let hit = checked.hit;
    let title = i18n::steam_loc_or("#DiscoveryQueue_WidgetHeader_Yours", "Explore Your Discovery Queue");
    if let Some(response) = &hit.response {
        response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, ui.is_enabled(), &title));
    }

    let visible = clip.intersect(rect);
    if visible.is_positive() {
        let painter = ui.painter().with_clip_rect(visible);
        // Match the native banner's measured geometry and violet-to-blue base.
        let mid = pos2(rect.left() + 0.55 * rect.width(), rect.bottom());
        let blue = Color32::from_rgb(56, 100, 131);
        w::gradient(&painter, Rect::from_min_max(rect.min, mid),
            Color32::from_rgb(87, 50, 109), blue, true);
        painter.rect_filled(
            Rect::from_min_max(pos2(mid.x, rect.top()), rect.max),
            CornerRadius::ZERO,
            blue,
        );

        let has_art_space = rect.width() >= 540.0 * u;
        if has_art_space {
            let art_area = Rect::from_min_max(
                pos2(rect.left() + 0.57 * rect.width(), rect.top()),
                rect.max,
            );
            // The art is atmospheric decoration from real Store recommendations.
            // It is not presented as a promise about the next queue's app IDs.
            let old_clip = ui.clip_rect();
            ui.set_clip_rect(visible.intersect(art_area));
            let p = ui.painter();
            let mut count = 0;
            for (i, card) in model.recommended.iter().filter(|card| !card.owned_play_next).take(3).enumerate() {
                let x = art_area.left() + art_area.width() * (0.06 + i as f32 * 0.32);
                let artwork = Rect::from_min_size(
                    pos2(x, rect.top() + (54.0 - 36.0 * i as f32) * u),
                    vec2(art_area.width() * 0.34, 180.0 * u),
                );
                let uri = art::capsule_for_locale(card.app_id, i18n::language().steam_name(), false);
                if w::paint_cover_first(ui, artwork, &[uri.as_str()], CornerRadius::ZERO) {
                    count += 1;
                }
            }
            if count == 0 {
                p.text(art_area.center(), Align2::CENTER_CENTER, icons::STACK, w::font(76.0 * u),
                    Color32::from_white_alpha(180));
            }
            ui.set_clip_rect(old_clip);
        }

        let text_pad = (40.0 * u).min(rect.width() * 0.12);
        let text_x = rect.left() + text_pad;
        let text_w = if has_art_space { 0.56 * rect.width() - text_pad }
            else { rect.width() - 2.0 * text_pad };
        paint::line(
            &painter, pos2(text_x, rect.top() + 46.0 * u), Align2::LEFT_TOP, &title,
            w::font_bold(22.0 * u), Color32::WHITE, text_w,
        );
        let subtitle = i18n::steam_loc_or(
            "#DiscoveryQueue_WidgetHeader",
            "Click to open your queue of top-selling, new, and recommended titles",
        );
        paint::line(
            &painter, pos2(text_x, rect.top() + 79.0 * u), Align2::LEFT_TOP, &subtitle,
            w::font(19.0 * u), Color32::WHITE, text_w,
        );
        let ring_painter = ui.painter().with_clip_rect(clip);
        if paint_news_entry_border(&ring_painter, rect, clip, u, hit.focused) {
            bp.focus.hide_ring();
        }
    }
    checked.open
}

#[allow(clippy::too_many_arguments)]
fn paint_store_recs_notice(
    bp: &mut BigPicture, ui: &Ui, left: f32, top: f32, width: f32, clip: Rect,
    label: &str, retry: Option<HomeRecsRetry>, s: f32, interrupted: bool,
) -> (f32, Option<HomeAction>) {
    let p = ui.painter_at(clip);
    let retry = retry.filter(|_| !interrupted && home_art_interaction_allowed(bp, ui));
    let button_w = width.min(150.0 * s);
    let beside = retry.is_some() && width >= 360.0 * s;
    let label_w = if beside { width - button_w - 12.0 * s } else { width };
    let mut job = egui::text::LayoutJob::simple(label.to_owned(), w::font(16.0 * s),
        SpPalette::LABEL_SUBTEXT, (label_w - 8.0 * s).max(1.0));
    job.wrap.break_anywhere = true;
    let label = p.layout_job(job);
    let label_h = (label.size().y + 12.0 * s).max(48.0 * s);
    p.galley(pos2(left + 4.0 * s, top + (label_h - label.size().y) * 0.5),
        label, SpPalette::LABEL_SUBTEXT);

    let Some(proof) = retry else { return (label_h, None); };
    let button_h = (48.0 * s).max(paint::MIN_HIT_TARGET_PX);
    let button = Rect::from_min_size(
        if beside { pos2(left + width - button_w, top) } else { pos2(left, top + label_h) },
        vec2(button_w, button_h),
    );
    // Use Home's settled, visible, previous-paint witness, also on
    // pointer-up. A blocked frame or a different attempt cannot reuse it.
    let hit = home_open_item_impl(bp, ui, proof.focus_id(), HomeOpenTarget::StoreRecsRetry(proof),
        button, clip, interrupted, false, interrupted, false, true);
    p.rect_filled(button, primitives::corner_radius(SpMetrics::RADIUS_SM * s),
        if hit.hit.focused { SpPalette::GREYNEUTRAL_7 } else { SpPalette::GREYNEUTRAL_6 });
    paint::line(&p, button.center(), Align2::CENTER_CENTER, t!("Retry"),
        w::font(16.0 * s), SpPalette::FIELD_LABEL, button.width());
    let height = if beside { label_h.max(button_h) } else { label_h + button_h };
    (height, hit.open.then_some(HomeAction::RetryStoreRecommendations(proof)))
}

const HOME_PLAY_NEXT_RAIL: &str = "steam-home-play-next";
// Keep the historical Store rail key for its existing contact-retirement path.
const HOME_STORE_RECS_RAIL: &str = "steam-home-recommended";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum HomeRecommendationRail {
    PlayNext,
    Store,
}

impl HomeRecommendationRail {
    const ALL: [Self; 2] = [Self::PlayNext, Self::Store];

    fn key(self) -> &'static str {
        match self { Self::PlayNext => HOME_PLAY_NEXT_RAIL, Self::Store => HOME_STORE_RECS_RAIL }
    }

    fn accepts(self, card: &HomeRecommendedCard) -> bool {
        card.owned_play_next == (self == Self::PlayNext)
    }

    fn heading(self) -> String {
        match self {
            Self::PlayNext => i18n::steam_loc_or("#GamepadHome_PlayNext", "Play next from your library"),
            Self::Store => t!("Store recommendations").to_string(),
        }
    }

    fn action(self, id: AppId) -> HomeAction {
        match self { Self::PlayNext => HomeAction::OpenPlayNext(id), Self::Store => HomeAction::OpenStoreRecommendation(id, false) }
    }
}

fn home_recommendation_id(id: AppId, play_next: bool) -> Id {
    Id::unique(("bp-steam-home-rec", id, play_next))
}

/// The discovery CTA stays separate. Each non-empty recommendation source
/// has its own scroll, pointer contact, focus IDs and existing action route.
#[allow(clippy::too_many_arguments)]
fn draw_recommended_panel(
    bp: &mut BigPicture,
    ui: &mut Ui,
    left: f32,
    top: f32,
    width: f32,
    clip: Rect,
    model: &HomeModel,
    calibrated: bool,
    reduced_motion: bool,
    s: f32,
) -> (f32, Option<HomeAction>) {
    if model.recommended.is_empty() { return (0.0, None); }

    let (card_w, img_h, meta_h, gap, cr) = if calibrated {
        (300.0 * s, 169.0 * s, 49.0 * s, 12.0 * s, CornerRadius::ZERO)
    } else {
        (280.0 * s, 158.0 * s, 60.0 * s, SpMetrics::CAROUSEL_CARD_GAP * s,
            primitives::corner_radius(SpMetrics::RADIUS_SM * s))
    };
    let card_h = img_h + meta_h;
    let mut action = None;
    let mut end = top;
    let mut bands = Vec::with_capacity(HomeRecommendationRail::ALL.len());

    // Registration may transfer focus to a later card in the same pass.
    // Preserve the order of interaction and scrolling, but don't commit ink
    // for the old selection before both shelves have registered.
    for rail in HomeRecommendationRail::ALL {
        let cards = model.recommended.iter().filter(|card| rail.accepts(card));
        let count = cards.clone().count();
        if count == 0 { continue; }
        let band_top = if end == top { top } else { end + 24.0 * s };

        let row_top = band_top + 32.0 * s;
        let row = Rect::from_min_size(pos2(left, row_top), vec2(width, card_h));
        let content_w = (count as f32 * (card_w + gap) - gap).max(0.0);
        let input = HomeRailInput::begin(bp, ui, rail.key(), row, clip, content_w, s, true);
        let mut registered = Vec::with_capacity(count);
        for (i, rec) in cards.enumerate() {
            let local_x = i as f32 * (card_w + gap);
            let rect = Rect::from_min_size(pos2(left + local_x - input.scroll, row_top), vec2(card_w, card_h));
            let id = home_recommendation_id(rec.app_id, rec.owned_play_next);
            let (hit, open) = input.item(bp, ui, id, rect, card_w * 0.35 + gap);
            if open && action.is_none() {
                action = Some(rail.action(rec.app_id));
            }
            // Per-card glow is only geometry: an outgoing card may keep its
            // scale while its selected surface and border transfer immediately.
            registered.push((rec, id, rect, hit.glow));
        }
        input.finish(bp, ui, content_w);
        end = row.bottom();
        bands.push((rail, band_top, row, registered));
    }

    let mut selection = bp.focus.current;
    for (rail, band_top, row, cards) in bands {
        paint::line(&ui.painter().with_clip_rect(clip), pos2(left, band_top), Align2::LEFT_TOP,
            &rail.heading(), w::font_medium(18.0 * s), Color32::WHITE, width);
        // Keep moving artwork within this rail's horizontal viewport without
        // clipping its focus ring/zoom vertically. The child has no input.
        let paint_clip = Rect::from_min_max(pos2(row.left(), clip.top()), pos2(row.right(), clip.bottom()))
            .intersect(clip).intersect(ui.clip_rect());
        let mut artwork_ui = ui.new_child(egui::UiBuilder::new().id_salt(rail.key()).max_rect(row));
        artwork_ui.set_clip_rect(paint_clip);
        for (rec, id, rect, glow) in cards {
            let shown = if calibrated { rect } else { primitives::sp_capsule_card_rect(rect, glow, reduced_motion) };
            if !shown.intersect(paint_clip).is_positive() { continue; }

            let focused = selection == Some(id) && rect.is_finite() && rect.is_positive();
            if focused { selection = None; }
            let p = artwork_ui.painter();
            if !calibrated {
                p.rect_filled(shown, cr, if focused { SpPalette::GREYNEUTRAL_7 } else { SpPalette::GREYNEUTRAL_6 });
            }
            let img_rect = Rect::from_min_size(shown.min, vec2(shown.width(), shown.height() * (img_h / card_h)));
            let header_u = art::header(rec.app_id);
            let cap_u = art::capsule(rec.app_id);
            let urls = [header_u.as_str(), cap_u.as_str()];
            if img_rect.intersect(paint_clip).is_positive() && !w::paint_cover_first(&artwork_ui, img_rect, &urls, cr) {
                paint_art_placeholder(p, img_rect, cr);
            }
            if calibrated {
                let footer = Rect::from_min_max(pos2(shown.left(), img_rect.bottom()), shown.max);
                let footer_bg = if focused { Color32::from_rgb(56, 58, 65) }
                    else { Color32::from_rgba_unmultiplied(255, 255, 255, 36) };
                p.rect_filled(footer, CornerRadius::ZERO, footer_bg);
            }
            let pad_x = if calibrated { 10.0 * s } else { 12.0 * s };
            let max_text_w = (shown.width() - 2.0 * pad_x).max(1.0);
            paint::line(p, pos2(shown.left() + pad_x, img_rect.bottom() + if calibrated { 7.0 * s } else { 10.0 * s }),
                Align2::LEFT_TOP, &rec.title,
                if calibrated { w::font_medium(15.0 * s) } else { w::font_semibold(15.0 * s) },
                if calibrated { Color32::WHITE } else { SpPalette::HIGH_EMPHASIS }, max_text_w);
            if !rec.subtitle.is_empty() {
                let sub_col = if rec.owned_play_next { SpPalette::BLUE_8 }
                    else if calibrated { Color32::from_rgb(139, 146, 154) } else { SpPalette::LABEL_SUBTEXT };
                paint::line(p,
                    pos2(shown.left() + pad_x, img_rect.bottom() + if calibrated { 27.0 * s } else { 34.0 * s }),
                    Align2::LEFT_TOP, &rec.subtitle,
                    w::font(if calibrated { 12.0 * s } else { SpTypography::ACTIVITY_META * s }), sub_col, max_text_w);
            }
            if calibrated {
                if focused {
                    bp.focus.hide_ring();
                    paint_news_entry_border(p, shown, paint_clip, s, true);
                }
            } else {
                p.rect_stroke(shown, cr, Stroke::new(1.0, SpPalette::GREYNEUTRAL_8.gamma_multiply(0.6)), StrokeKind::Inside);
                if focused { bp.focus.ring_around(shown, SpMetrics::RADIUS_SM * s); }
            }
        }
    }
    (end - top, action)
}

fn advance_horizontal_scroller(
    sc: &mut super::super::focus::Scroller,
    ui: &Ui,
    row_rect: Rect,
    content_w: f32,
    view_w: f32,
) {
    if ui.is_enabled() && ui.rect_contains_pointer(row_rect) {
        let dx = ui.input(|i| i.smooth_scroll_delta.x);
        if dx != 0.0 {
            sc.target -= dx;
        }
    }
    sc.clamp(content_w, view_w);
    sc.step(ui);
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui::Shape;

    #[test]
    fn w52_m17h_home_friend_activity_reuses_viewport_key_outside_context_lock() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(800.0, 600.0));
        let mut bp = BigPicture::default();
        let mut painted = false;
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), focused: true,
            ..Default::default() }, |ui| {
            if ui.ctx().current_pass_index() != 0 { return; }
            ui.set_clip_rect(screen);
            // A cached roster owner alone is not an authenticated composer.
            // Exercise the actual read with a mismatched current scope.
            begin_home_open_frame(&bp, ui, screen, HomeTab::Friends, Some((43, 9)), 1.0, false, false);
            let (height, action) = draw_home_friend_activity(&mut bp, ui, 20.0, 20.0, 400.0, screen,
                &HomeFriendActivity::Loading, Some(42), 1.0, screen, true, false);
            assert!(height > 0.0);
            assert_eq!(action, None);
            let key = home_open_state_id(ui);
            let observed = ui.ctx().data(|d| d.get_temp::<HomeOpenState>(key)).unwrap();
            assert_eq!(observed.scope.unwrap().account, Some((43, 9)));
            painted = true;
        });
        textures.finish(&mut out);
        assert!(painted);
    }

    // Existing one-pass art tests still sample only their requested output
    // frame. Prime the actual layout's registration without invoking loaders.
    fn prime_recents_confirm(
        textures: &mut crate::test_textures::FrameTextures,
        ctx: &egui::Context, bp: &mut BigPicture, screen: Rect, view: Rect, clip: Rect,
        top: f32, scale: f32, model: &HomeModel, id: Id,
    ) {
        let pos = bp.scroller("steam-home-carousel").pos;
        let layout = compute_home_carousel_layout(view, top, model.carousel.len(), pos, scale);
        let i = model.carousel.iter().position(|card| card.focus_id == id).unwrap();
        let card = &layout.cards[i];
        let rect = Rect::from_min_max(
            pos2(layout.strip_rect.left(), view.top()), pos2(layout.strip_rect.right(), view.bottom()),
        );
        let mut out = ctx.run_ui(egui::RawInput {
            screen_rect: Some(screen), time: Some(0.5), ..Default::default()
        }, |ui| {
            ui.set_clip_rect(clip);
            begin_home_open_frame(bp, ui, view, model.active_tab, None, scale, false, true);
            bp.focus.current = Some(id);
            bp.focus.begin(ui, None, false);
            assert!(!home_open_item(bp, ui, id, HomeOpenTarget::Recent(model.carousel[i].app_id),
                card.rect, rect, false, false, false, false).open);
        });
        textures.finish(&mut out);
    }

    #[test]
    fn w52_home_first_confirm_uses_this_visit_and_the_presented_recent() {
        use crate::bigpicture::{Page, Tab, steam_skin_switch::ActiveSkin};
        use egui::{Event, Modifiers, PointerButton};

        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        ctx.data_mut(|d| d.insert_temp(Id::unique("home-long-recents-hit-probe"), true));
        paint::set_reduced_motion_ctx(&ctx, true);
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0));
        let view = Rect::from_min_max(pos2(0.0, 60.0), pos2(1920.0, 1020.0));
        let css = home_calibrated_css_unit(screen, view, 1.42, 1.0, 100).unwrap();
        let mut model = sample_home_model(HomeTab::WhatsNew);
        // The first card is installed and idle, not a launch/running shortcut.
        model.carousel[0].running = false;
        model.carousel[0].action = Some(crate::builtin::library::MainAction::Play);
        for app_id in 40..46_u32 {
            let mut card = model.carousel[1].clone();
            card.app_id = app_id;
            card.focus_id = Id::unique(("bp-recent", app_id));
            model.carousel.push(card);
        }
        let id = model.carousel[0].focus_id;
        let original = model.carousel[0].app_id;
        let mut bp = BigPicture::default();
        bp.skin.set_skin(ActiveSkin::SteamGameMode);
        bp.tab = Tab::Home;
        bp.focus.current = Some(id);

        // Use the calibrated production registration, not a hand-primed HomeOpenState.
        // 'press' is the host Focus edge; 'fresh' is its independent physical-edge proof.
        let mut draw = |bp: &mut BigPicture, model: &HomeModel, now: f64, press, fresh, events| {
            let mut action = None;
            let mut out = ctx.run_ui(egui::RawInput {
                screen_rect: Some(screen), time: Some(now), events, ..Default::default()
            }, |ui| {
                ui.set_clip_rect(view);
                bp.focus.begin(ui, None, press);
                let top = view.top() - bp.scroller("page").pos;
                (_, action) = draw_inner_with_open_scope(bp, ui, HomeDrawInput {
                    view, top, scale: 1.42, now, lb: false, rb: false, start: false,
                    glyph_family: GlyphFamily::Xbox, reduced_motion: true, odin_recents: true,
                }, model, HomeBackdropStyle::Off, None, None, Some(css), &[], false, Some((7, 3)), fresh, false, None, FavoriteRailView::default(), true, HomeRecsNotice::default());
                bp.focus.end(&[model.carousel[0].focus_id], go_to_library_id());
            });
            textures.finish(&mut out);
            action
        };
        let click = |pos, pressed| Event::PointerButton {
            pos, button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE,
        };
        // Context::read_response may read the preceding widget pass. Observe
        // the Hit returned by this draw's real registration, not that cache.
        let current_hit_rect = |now, focus| {
            let (observed_at, observed_focus, rects) = ctx
                .data(|d| d.get_temp::<LongRecentsHitProbe>(Id::unique("home-long-recents-hit-result")))
                .expect("recent card registered in this pass");
            assert_eq!((observed_at, observed_focus), (now, focus), "stale card Hit");
            let (rect, interact_rect) = rects.expect("visible recent card has a pointer response");
            assert!(view.contains_rect(rect));
            assert_eq!(interact_rect, rect, "recent card is not clipped");
            rect
        };
        let layout_rect = |bp: &mut BigPicture, count, index: usize| {
            let top = view.top() - bp.scroller("page").pos;
            let rail_pos = bp.scroller("steam-home-carousel").pos;
            compute_home_carousel_layout_calibrated(screen, view, top, count, rail_pos, css)
                .cards[index].rect
        };
        let featured = layout_rect(&mut bp, model.carousel.len(), 0);
        assert_eq!(draw(&mut bp, &model, 1.0, false, false, vec![]), None);
        let rect = current_hit_rect(1.0, id);
        assert_eq!(rect, featured);
        assert_eq!(draw(&mut bp, &model, 1.1, false, false,
            vec![Event::PointerMoved(rect.center()), click(rect.center(), true)]), None);

        let old_visit = bp.page_focus_epoch;
        bp.switch_tab(Tab::Library, 1.2, true);
        bp.back(1.4);
        assert!(matches!(bp.page(), Page::Tab(Tab::Home)));
        assert_ne!(bp.page_focus_epoch, old_visit);
        assert_eq!(bp.focus.current, Some(id), "the real return restores the same logical card");
        assert_eq!(draw(&mut bp, &model, 1.5, true, false, vec![click(rect.center(), false)]),
            None, "neither an old A nor the previous visit's release opens on return");
        assert_eq!(draw(&mut bp, &model, 1.55, true, false, vec![]), None, "an unproven edge is still not a new A");
        assert_eq!(draw(&mut bp, &model, 1.6, true, true, vec![]),
            Some(HomeAction::OpenGame(original)), "the very first new settled A opens the actual installed game");
        assert_eq!(draw(&mut bp, &model, 1.7, false, false, vec![]), None, "no replay");

        // A genuine A on the very first return pass is not a settled, witnessed
        // action either. Its release/neutral successor cannot replay it.
        bp.switch_tab(Tab::Library, 1.71, true);
        bp.back(1.72);
        assert_eq!(draw(&mut bp, &model, 1.73, true, true, vec![]), None);
        assert_eq!(draw(&mut bp, &model, 1.74, false, false, vec![]), None);
        assert_eq!(draw(&mut bp, &model, 1.75, true, true, vec![]),
            Some(HomeAction::OpenGame(original)));

        // A dynamic model can reuse the slot/geometry. A press from its old
        // presentation must not silently open the replacement AppId.
        let replacement = 482_u32;
        model.carousel[0].app_id = replacement;
        assert_eq!(draw(&mut bp, &model, 1.8, true, true, vec![]), None);
        assert_eq!(draw(&mut bp, &model, 1.9, false, false, vec![]), None);
        assert_eq!(draw(&mut bp, &model, 2.0, true, true, vec![]),
            Some(HomeAction::OpenGame(replacement)));

        // Both entries keep their actual production game IDs. Focus the original,
        // observe it in place, then move it under a same-frame A.
        model.carousel[0].app_id = original;
        let moved = model.carousel[1].focus_id;
        let moved_app = model.carousel[1].app_id;
        bp.focus.redirect_direction(moved);
        let before_layout = layout_rect(&mut bp, model.carousel.len(), 1);
        assert_eq!(draw(&mut bp, &model, 2.05, false, false, vec![]), None);
        let before = current_hit_rect(2.05, moved);
        assert_eq!(before, before_layout);
        let displaced = model.carousel[2].app_id;
        assert_ne!(displaced, moved_app, "the two portraits must be distinct");
        model.carousel.swap(1, 2);
        assert_eq!(model.carousel[1].app_id, displaced);
        assert_eq!((model.carousel[2].app_id, model.carousel[2].focus_id), (moved_app, moved));
        let after_layout = layout_rect(&mut bp, model.carousel.len(), 2);
        assert_eq!(draw(&mut bp, &model, 2.1, true, true, vec![]), None);
        assert_eq!(bp.focus.current, Some(moved));
        let after = current_hit_rect(2.1, moved);
        assert_eq!(after, after_layout);
        assert_ne!(after, before, "the same portrait must really move on the rejected A pass");
        assert_eq!(bp.focus.focused(), Some((after, Place::Page)));
        assert_eq!(draw(&mut bp, &model, 2.15, false, false, vec![]), None);
        assert_eq!(draw(&mut bp, &model, 2.2, true, true, vec![]),
            Some(HomeAction::OpenGame(moved_app)));

        // The actual rail owner is revealing. The A used while moving is
        // consumed; even the first stationary paint cannot replay that edge.
        bp.scroller("steam-home-carousel").target = 25.0;
        assert_eq!(draw(&mut bp, &model, 2.3, true, true, vec![]), None);
        assert_eq!(bp.scroller("steam-home-carousel").pos, 25.0, "rail reached its real target");
        let revealed_layout = layout_rect(&mut bp, model.carousel.len(), 2);
        assert_eq!(draw(&mut bp, &model, 2.4, false, false, vec![]), None);
        let revealed = current_hit_rect(2.4, moved);
        assert_eq!(revealed, revealed_layout);
        assert!(revealed.left() < after.left(), "the neutral successor observes the scrolled rail");
        assert_eq!(draw(&mut bp, &model, 2.5, true, true, vec![]),
            Some(HomeAction::OpenGame(moved_app)));
        assert_eq!(draw(&mut bp, &model, 2.6, true, false, vec![]), None,
            "holding the new A must not open the scrolled card again");
    }

    #[test]
    fn w52_recent_return_reflows_the_same_app_not_the_new_head() {
        use crate::bigpicture::{Page, Tab, steam_skin_switch::ActiveSkin};
        use egui::{Event, Modifiers, PointerButton};
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        paint::set_reduced_motion_ctx(&ctx, true);
        let mut bp = BigPicture::default();
        bp.skin.set_skin(ActiveSkin::SteamGameMode);
        bp.tab = Tab::Home;
        let mut model = sample_home_model(HomeTab::WhatsNew);
        let view = Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 720.0));
        let original = model.carousel[0].app_id;
        let key = recent_game_focus_id(original);
        bp.focus.current = Some(key);
        let mut draw = |bp: &mut BigPicture, model: &HomeModel, time, scale, press, fresh, options, events| {
            let mut intent = None;
            let mut out = ctx.run_ui(egui::RawInput {
                screen_rect: Some(view), time: Some(time), events, ..Default::default()
            }, |ui| {
                bp.focus.begin(ui, None, press);
                let top = view.top() - bp.scroller("page").pos;
                (_, intent) = draw_inner_with_open_scope(bp, ui, HomeDrawInput {
                    view, top, scale, now: time, lb: false, rb: false, start: options,
                    glyph_family: GlyphFamily::Xbox, reduced_motion: true, odin_recents: false,
                }, model, HomeBackdropStyle::Off, None, None, None, &[], false,
                   Some((7, 3)), fresh, false, None, FavoriteRailView::default(), true, HomeRecsNotice::default());
                bp.focus.end(&[model.carousel[0].focus_id], go_to_library_id());
            });
            textures.finish(&mut out);
            intent
        };
        for app in 41..50 {
            let mut item = model.carousel[1].clone();
            item.app_id = app;
            item.focus_id = recent_game_focus_id(app);
            model.carousel.push(item);
        }
        let pointer = |pos, pressed| Event::PointerButton {
            pos, button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE,
        };
        assert_eq!(draw(&mut bp, &model, 1.0, 1.0, false, false, false, vec![]), None);
        let first = bp.focus.focused().unwrap().0;
        let touch = first.center();
        assert_eq!(draw(&mut bp, &model, 1.1, 1.0, false, false, false,
            vec![Event::PointerMoved(touch), pointer(touch, true)]), None);

        // Real page stack saves the opener. While away, a new running game takes its wide
        // presentation. This models the production builder's keys, not retained object addresses.
        bp.open(Page::Game(original), 1.2);
        let mut head = model.carousel.pop().unwrap();
        head.running = true;
        let head_app = head.app_id;
        model.carousel.insert(0, head);
        model.carousel[1].running = false;
        for row in &mut model.carousel { row.focus_id = recent_game_focus_id(row.app_id); }
        bp.back(1.3);
        assert_ne!(original, head_app);
        assert_eq!(bp.focus.current, Some(key));
        assert_eq!(draw(&mut bp, &model, 1.4, 1.5, true, false, false,
            vec![pointer(touch, false)]), None, "old release or held A must not open the new head");
        assert_eq!(bp.focus.current, Some(key));
        let pos = bp.scroller("steam-home-carousel").pos;
        let layout = compute_home_carousel_layout(view, view.top(), model.carousel.len(), pos, 1.5);
        let current = bp.focus.focused().unwrap().0;
        assert_eq!(current, layout.cards[1].rect, "first returned paint registers the original AppID");
        assert!(layout.strip_rect.expand(0.005).contains_rect(current), "{current:?}");
        assert!(pos > 0.0, "inserting a new first card did not leave the old viewport stranded");
        for t in [1.5, 1.6, 1.7] {
            assert_eq!(draw(&mut bp, &model, t, 1.5, false, false, false, vec![]), None);
            assert_eq!(bp.scroller("steam-home-carousel").pos, pos);
        }
        assert_eq!(draw(&mut bp, &model, 1.8, 1.5, true, true, false, vec![]),
            Some(HomeAction::OpenGame(original)));
        model.carousel[1].status_label = "Refreshed status".into();
        assert_eq!(draw(&mut bp, &model, 1.9, 1.5, false, false, true, vec![]),
            Some(HomeAction::OpenOptions(original)));
        assert_eq!(bp.scroller("steam-home-carousel").pos, pos);
        model.carousel[1].options_available = false;
        assert_eq!(draw(&mut bp, &model, 2.0, 1.5, false, false, true, vec![]), None);

        // The news page returns to the article card, not to a recent-game card.
        // Its parent should still keep the last carousel owner and placement.
        let article = &model.news[0];
        let news_focus = news_card_id(None, article);
        let news_page = Page::News(article.app_id, article.post_index);
        bp.focus.current = Some(news_focus);
        assert_eq!(draw(&mut bp, &model, 2.1, 1.5, false, false, false, vec![]), None);
        assert_eq!(bp.focus.current, Some(news_focus));
        bp.open(news_page, 2.2);
        let moved = model.carousel.remove(1);
        model.carousel.insert(4, moved);
        bp.back(2.3);
        assert_eq!(bp.focus.current, Some(news_focus));
        assert_eq!(draw(&mut bp, &model, 2.4, 1.5, false, false, false, vec![]), None);
        assert_eq!(bp.focus.current, Some(news_focus), "visual restore never steals News focus");
        let news_pos = bp.scroller("steam-home-carousel").pos;
        let returned = compute_home_carousel_layout(view, view.top(), model.carousel.len(), news_pos, 1.5);
        assert_eq!(model.carousel[4].app_id, original);
        assert!(returned.strip_rect.expand(0.005).contains_rect(returned.cards[4].rect));
        assert!((returned.cards[4].rect.left() - current.left()).abs() <= 0.005);
    }

    #[test]
    fn w26_home_recents_hidden_a_reveals_without_replaying_on_game_or_library_tail() {
        let view = Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 720.0));
        let mut model = sample_home_model(HomeTab::WhatsNew);
        for i in 1..=8u32 {
            let mut game = model.carousel[0].clone();
            game.app_id = 4000 + i;
            game.focus_id = Id::unique(("w26-recents-target", i));
            model.carousel.push(game);
        }
        let layout = compute_home_carousel_layout(view, view.top(), model.carousel.len(), 0.0, 1.0);
        let max_scroll = layout.content_width - layout.strip_rect.width();
        assert!(max_scroll > layout.cards[0].rect.width());
        for (id, start_x, expected) in [
            (model.carousel[0].focus_id, max_scroll, HomeAction::OpenGame(model.carousel[0].app_id)),
            (go_to_library_id(), 0.0, HomeAction::OpenLibrary),
        ] {
            let ctx = egui::Context::default();
            let mut textures = crate::test_textures::FrameTextures::default();
            paint::set_reduced_motion_ctx(&ctx, true);
            let mut bp = BigPicture::default();
            bp.focus.current = Some(id);
            bp.scroller("steam-home-carousel").pos = start_x;
            bp.scroller("steam-home-carousel").target = start_x;
            let mut draw = |bp: &mut BigPicture, now, press| {
                let mut action = None;
                let mut out = ctx.run_ui(egui::RawInput {
                    screen_rect: Some(view), time: Some(now), ..Default::default()
                }, |ui| {
                    ui.set_clip_rect(view);
                    bp.focus.begin(ui, None, press);
                    (_, action) = draw_inner(bp, ui, HomeDrawInput {
                        view, top: view.top(), scale: 1.0, now, lb: false, rb: false, start: false,
                        glyph_family: GlyphFamily::Xbox, reduced_motion: true, odin_recents: false,
                    }, &model);
                    assert_eq!(bp.focus.current, Some(id));
                });
                textures.finish(&mut out);
                action
            };
            assert_eq!(draw(&mut bp, 1.0, false), None);
            assert_eq!(bp.scroller("steam-home-carousel").pos, start_x);
            assert_eq!(draw(&mut bp, 1.1, true), None, "offscreen A only reveals");
            assert_ne!(bp.scroller("steam-home-carousel").target, start_x);
            assert_eq!(draw(&mut bp, 1.2, true), None, "first visible paint is not settled yet");
            assert_eq!(draw(&mut bp, 1.3, false), None, "never replay the reveal press");
            assert_eq!(draw(&mut bp, 1.4, true), Some(expected));
            assert_eq!(draw(&mut bp, 1.5, false), None, "return at most one action");
        }
    }

    #[test]
    fn w52_home_comment_digits_survive_narrow_activity_cards() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        ui::install_fonts(&ctx);
        let row = HomeFriendActivityRow {
            focus_id: Id::unique("narrow-post"), author: 17, date: String::new(),
            name: String::new(), action: String::new(), title: String::new(),
            body: "Post".into(), comments: Some(u32::MAX), likes: Some(format!("{} 4294967295", icons::THUMBS_UP)), objects: Vec::new(),
        };
        let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
            for s in [1.0, 1.25, 1.42, 1.5, 2.0] {
                for width in [124.0, 175.0] {
                    let (height, lines) = home_activity_card_text(ui.painter(), &row, "", width, s);
                    let count = &lines[1];
                    assert_eq!(count.galley.text(), format!("{}: 4294967295", t!("Comments")));
                    assert!(!count.galley.elided);
                    assert!(count.offset.x * 2.0 + count.galley.size().x <= width + 1.0);
                    assert!(count.offset.y + count.galley.size().y < height);
                    let likes = &lines[2];
                    assert!(likes.galley.text().ends_with("4294967295") && !likes.galley.elided);
                    assert!(likes.offset.x * 2.0 + likes.galley.size().x <= width + 1.0);
                    assert!(likes.offset.y + likes.galley.size().y < height);
                }
            }
        });
        textures.finish(&mut out);
    }

    #[test]
    fn w52_home_activity_body_and_comment_refresh_keep_one_stable_focus_rect() {
        let view = Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 720.0));
        let owner = 7;
        let author = 17;
        let event = Id::unique("w52-friend-activity-test");
        let object = Id::unique((event, "game", 41));
        for s in [1.0, 1.25, 1.42, 1.5] {
            for width in [280.0, 740.0] {
                let ctx = egui::Context::default();
                let mut textures = crate::test_textures::FrameTextures::default();
                ui::install_fonts(&ctx);
                let mut bp = BigPicture::default();
                bp.steam_home_tab = HomeTab::Friends;
                bp.focus.current = Some(event);
                let mut previous = None;
                for (i, count) in [None, Some(0), Some(1), Some(2), Some(u32::MAX)].into_iter().enumerate() {
                    let row = HomeFriendActivityRow {
                        focus_id: event,
                        author,
                        date: "12 Sep".into(),
                        name: "Fixture".into(),
                        action: "Fixture action".into(),
                        title: "A considerably longer translated heading ".repeat(4),
                        body: "First line\nSecond line\nThird line\nThe tail must not overlap".into(),
                        comments: count, likes: None,
                        objects: vec![HomeActivityObject {
                            focus_id: object,
                            label: "Fixture game".into(),
                            target: HomeActivityTarget::Game(41),
                        }],
                    };
                    let activity = HomeFriendActivity::Ready(vec![row.clone()]);
                    let mut measured = None;
                    let mut out = ctx.run_ui(egui::RawInput {
                        screen_rect: Some(view),
                        time: Some(i as f64 + 1.0),
                        ..Default::default()
                    }, |ui| {
                        ui.set_clip_rect(view);
                        let (height, lines) = home_activity_card_text(ui.painter(), &row, "12 Sep · Fixture", width, s);
                        assert_eq!(lines.len(), if count.is_none() { 4 } else { 5 });
                        assert!(lines[2].galley.rows.len() <= 2);
                        assert_eq!(lines[3].galley.rows.len(), 3);
                        assert!(lines[3].galley.text().starts_with("First line\nSecond line"));
                        if let Some(count) = count {
                            assert_eq!(lines[4].galley.text(), format!("{}: {count}", t!("Comments")));
                            assert!(!lines[4].galley.elided);
                        }
                        for pair in lines.windows(2) {
                            assert!(pair[0].offset.y + pair[0].galley.size().y < pair[1].offset.y);
                        }
                        for line in &lines {
                            assert!(line.offset.x + line.galley.size().x <= width + 1.0);
                            assert!(line.offset.y + line.galley.size().y < height);
                        }

                        bp.focus.begin(ui, None, false);
                        begin_home_open_frame(&bp, ui, view, HomeTab::Friends, None, s, false, true);
                        let (_, action) = draw_home_friend_activity(
                            &mut bp, ui, 10.0, 10.0, width, view, &activity, Some(owner), s, view, true, false,
                        );
                        assert_eq!(action, None);
                        bp.focus.end(&[], HomeTab::Friends.id());
                        assert_eq!(bp.focus.current, Some(event));
                        // egui swaps this_pass and prev_pass at end_pass. Read
                        // the just-registered hit boxes before that swap, or a
                        // persistent ID can return the prior count's geometry.
                        measured = Some((height, ui.ctx().read_response(event), ui.ctx().read_response(object)));
                    });
                    textures.finish(&mut out);
                    let (height, card, tile) = measured.expect("activity rendered");
                    let card = card.expect("real activity hit").rect;
                    let tile = tile.expect("real associated game hit").rect;
                    assert!((card.height() - height).abs() < 0.001, "same-frame measured height");
                    assert!(card.bottom() < tile.top());
                    if count == Some(0) {
                        previous = Some((card, tile));
                    } else if matches!(count, Some(1 | 2)) {
                        assert_eq!(previous, Some((card, tile)));
                    }
                }
            }
        }
    }

    #[test]
    fn w52_friend_reader_back_reuses_only_the_verified_origin_after_reorder() {
        let session=FriendReaderSession {owner:7,launch:3,login:4,language:"english"};
        let event=Id::new("friend-event");
        let object=event.with("selected-post");
        let viewport=Rect::from_min_size(pos2(0.0,100.0),vec2(640.0,360.0));
        let mut origin=FriendReaderOrigin {session,event,object,visit:20,frame:8,gap:82.0,scale:1.0,
            child_seen:false,arrived:false,first_back:None};
        let scope=HomeOpenScope {visit:22,account:Some((7,3)),tab:HomeTab::Friends,
            view:viewport,scale:1.5,dpr:1.0};
        assert!(!origin.returning(Some(session),scope));
        assert!(origin.child_matches(7,3,4,"english",event,object,21));
        assert!(!origin.child_matches(7,3,4,"english",event,object.with("else"),21));
        assert!(!origin.child_matches(7,3,4,"english",event,object,22));
        let ctx=egui::Context::default();
        let id=friend_reader_origin_key(&ctx);
        ctx.data_mut(|d|d.insert_temp(id,origin));
        observe_friend_reader(&ctx,7,3,4,"english",event,object.with("else"),21,true);
        assert!(!ctx.data(|d|d.get_temp::<FriendReaderOrigin>(id)).unwrap().child_seen);
        observe_friend_reader(&ctx,7,3,4,"english",event,object,21,true);
        origin=ctx.data(|d|d.get_temp::<FriendReaderOrigin>(id)).unwrap();
        assert!(origin.returning(Some(session),scope));
        let row=|event,object,target|HomeFriendActivityRow {focus_id:event,author:19,
            date:String::new(),name:String::new(),title:String::new(),body:String::new(),action:String::new(),
            comments:None,likes:None,objects:vec![HomeActivityObject{focus_id:object,label:String::new(),target}]};
        let selected=row(event,object,HomeActivityTarget::Post);
        let other=row(event.with("other"),object.with("other"),HomeActivityTarget::Post);
        assert!(origin.unique_object(&[other.clone(),selected.clone()]));
        assert!(origin.unique_object(&[selected.clone(),other.clone()]));
        assert!(!origin.unique_object(&[other]));
        assert!(!origin.unique_object(&[selected.clone(),selected]));
        assert!(!origin.unique_object(&[row(event,object,HomeActivityTarget::Game(42))]));
        let rect=Rect::from_min_size(pos2(18.0,332.0),vec2(620.0,38.0));
        assert_eq!(origin.offset(rect,viewport,200.0,1.0),Some(350.0));
        assert_eq!(origin.offset(rect,viewport,200.0,1.5),Some(309.0));
        assert!(!origin.returning(Some(FriendReaderSession{login:5,..session}),scope));
        assert!(!origin.returning(Some(session),HomeOpenScope{visit:23,..scope}));
        assert!(!origin.returning(Some(session),HomeOpenScope{tab:HomeTab::WhatsNew,..scope}));
        observe_friend_reader(&ctx,7,3,4,"english",event,object,21,false);
        assert!(ctx.data(|d|d.get_temp::<FriendReaderOrigin>(id)).is_none());
    }

    #[test]
    fn w52_m27y_home_friend_activity_offline_composer_and_notice_withhold_actions() {
        let view = Rect::from_min_size(Pos2::ZERO, vec2(960.0, 640.0));
        let owner = 42;
        let event = Id::unique("w52-m27y-offline-event");
        let row = HomeFriendActivityRow {
            focus_id: event,
            author: 99,
            date: "12 Sep".into(),
            name: "FixtureFriend".into(),
            action: "posted a status".into(),
            title: String::new(),
            body: "Offline should withhold stale rows and composer".into(),
            comments: Some(2),
            likes: None,
            objects: vec![HomeActivityObject {
                focus_id: status_thread_object(event),
                label: i18n::tr_dyn("Comments"),
                target: HomeActivityTarget::StatusThread,
            }],
        };
        assert_eq!(friend_activity_notice(&HomeFriendActivity::Loading, false), Some(t!("Offline")));
        assert_eq!(friend_activity_notice(&HomeFriendActivity::Unavailable, false), Some(t!("Offline")));
        assert_eq!(friend_activity_notice(&HomeFriendActivity::Ready(vec![row.clone()]), false), Some(t!("Offline")));
        assert_eq!(friend_activity_notice(&HomeFriendActivity::Inactive, false), None);

        for scale in [1.0, 1.42, 1.5] {
            for activity in [
                HomeFriendActivity::Offline,
                HomeFriendActivity::Loading,
                HomeFriendActivity::Unavailable,
                HomeFriendActivity::Ready(vec![row.clone()]),
            ] {
                let ctx = egui::Context::default();
                let mut textures = crate::test_textures::FrameTextures::default();
                ui::install_fonts(&ctx);
                let mut bp = BigPicture::default();
                bp.tab = crate::bigpicture::Tab::Home;
                bp.steam_home_tab = HomeTab::Friends;
                bp.page_focus_epoch = 7;
                let refresh_id = Id::unique(("steam-home-refresh-activity", owner, i18n::language().steam_name()));
                bp.focus.current = Some(refresh_id);
                let mut out = ctx.run_ui(egui::RawInput {
                    screen_rect: Some(view), focused: true, ..Default::default()
                }, |ui| {
                    ui.set_clip_rect(view);
                    bp.focus.begin(ui, None, true);
                    begin_home_open_frame(&bp, ui, view, HomeTab::Friends, Some((owner, 3)), scale, false, true);
                    let (_, action) = draw_home_friend_activity(
                        &mut bp, ui, 20.0, 20.0, 720.0, view, &activity, Some(owner), scale, view, false, false,
                    );
                    assert_eq!(action, None);
                    bp.focus.end(&[], HomeTab::Friends.id());
                });
                textures.finish(&mut out);
                let shapes = flatten_clipped_shapes(&out.shapes);
                let has_text = |expected: &str| shapes.iter().any(|shape|
                    matches!(shape, Shape::Text(text) if text.galley.job.text == expected));
                assert!(has_text(t!("Sign in or go online to post")), "offline composer notice at scale {scale}");
                assert!(has_text(t!("Offline")), "offline activity notice at scale {scale}");
                assert!(!has_text(t!("Refresh")), "refresh must be withheld offline at scale {scale}");
                assert!(!has_text(t!("Post a status to friends")), "active composer must not appear offline");
            }
        }
    }

    #[test]
    fn w52_m27y_friend_reader_return_handles_reorder_scale_change_and_held_b() {
        let view = Rect::from_min_size(Pos2::ZERO, vec2(960.0, 640.0));
        let session = FriendReaderSession { owner: 7, launch: 3, login: 4, language: "english" };
        let event = Id::new("w52-m27y-status-event");
        let object = status_thread_object(event);
        let row = |id, obj, target| HomeFriendActivityRow {
            focus_id: id, author: 19, date: "12 Sep".into(), name: "Friend".into(),
            action: "updated status".into(), title: String::new(), body: "synthetic".into(),
            comments: Some(3), likes: None,
            objects: vec![HomeActivityObject { focus_id: obj, label: "Comments".into(), target }],
        };
        let target_row = row(event, object, HomeActivityTarget::StatusThread);
        let other_row = row(Id::new("w52-m27y-other"), Id::new("w52-m27y-other-obj"), HomeActivityTarget::StatusThread);

        for (open_scale, return_scale) in [(1.0_f32, 1.42_f32), (1.0, 1.5), (1.5, 1.0)] {
            let ctx = egui::Context::default();
            let mut textures = crate::test_textures::FrameTextures::default();
            ui::install_fonts(&ctx);
            let mut bp = BigPicture::default();
            bp.tab = crate::bigpicture::Tab::Home;
            bp.steam_home_tab = HomeTab::Friends;
            bp.page_focus_epoch = 22; // visit 20 -> child 21 -> return 22
            bp.focus.current = Some(HomeTab::Friends.id());

            let session_id = friend_reader_session_key(&ctx);
            let origin_id = friend_reader_origin_key(&ctx);
            let origin = FriendReaderOrigin {
                session, event, object, visit: 20, frame: 1, gap: 80.0, scale: open_scale,
                child_seen: true, arrived: false, first_back: None,
            };
            ctx.data_mut(|d| {
                d.insert_temp(session_id, session);
                d.insert_temp(origin_id, origin);
            });

            // Frame 1: Escape/B is held on return while focus fell back to Friends tab.
            // Origin must be kept alive and no action may trigger.
            let mut out = ctx.run_ui(egui::RawInput {
                screen_rect: Some(view), focused: true, time: Some(1.0),
                events: vec![egui::Event::Key {
                    key: egui::Key::Escape, physical_key: None, pressed: true, repeat: true,
                    modifiers: egui::Modifiers::NONE,
                }],
                ..Default::default()
            }, |ui| {
                ui.set_clip_rect(view);
                bp.focus.begin(ui, None, true);
                begin_home_open_frame(&bp, ui, view, HomeTab::Friends, Some((7, 3)), return_scale, false, true);
                let (_, action) = draw_home_friend_activity(
                    &mut bp, ui, 20.0, 20.0, 720.0, view,
                    &HomeFriendActivity::Ready(vec![other_row.clone(), target_row.clone()]),
                    Some(7), return_scale, view, true, false,
                );
                assert_eq!(action, None);
                assert!(ui.ctx().data(|d| d.get_temp::<FriendReaderOrigin>(origin_id)).is_some(),
                    "held B must retain FriendReaderOrigin instead of triggering old action");
            });
            textures.finish(&mut out);

            // Frame 2: Escape released, feed is Loading -> origin still retained.
            let mut out = ctx.run_ui(egui::RawInput {
                screen_rect: Some(view), focused: true, time: Some(1.1),
                events: vec![egui::Event::Key {
                    key: egui::Key::Escape, physical_key: None, pressed: false, repeat: false,
                    modifiers: egui::Modifiers::NONE,
                }],
                ..Default::default()
            }, |ui| {
                ui.set_clip_rect(view);
                bp.focus.begin(ui, None, false);
                begin_home_open_frame(&bp, ui, view, HomeTab::Friends, Some((7, 3)), return_scale, false, false);
                let (_, action) = draw_home_friend_activity(
                    &mut bp, ui, 20.0, 20.0, 720.0, view,
                    &HomeFriendActivity::Loading, Some(7), return_scale, view, true, false,
                );
                assert_eq!(action, None);
                assert!(ui.ctx().data(|d| d.get_temp::<FriendReaderOrigin>(origin_id)).is_some());
            });
            textures.finish(&mut out);

            // Frame 3: Reordered Ready feed arrives -> origin consumed, scaled offset verified.
            let saved = ctx.data(|d| d.get_temp::<FriendReaderOrigin>(origin_id)).unwrap();
            assert!(saved.unique_object(&[other_row.clone(), target_row.clone()]));
            let rect = Rect::from_min_size(pos2(38.0, 320.0), vec2(700.0, 38.0 * return_scale));
            let expected_gap = (80.0 * (return_scale / open_scale)).clamp(0.0, (view.height() - rect.height()).max(0.0));
            assert_eq!(saved.offset(rect, view, 200.0, return_scale), Some((200.0 + 320.0 - expected_gap).max(0.0)));
            let mut out = ctx.run_ui(egui::RawInput {
                screen_rect: Some(view), focused: true, time: Some(1.2), ..Default::default()
            }, |ui| {
                ui.set_clip_rect(view);
                bp.focus.begin(ui, None, true);
                begin_home_open_frame(&bp, ui, view, HomeTab::Friends, Some((7, 3)), return_scale, false, true);
                let (_, action) = draw_home_friend_activity(
                    &mut bp, ui, 20.0, 20.0, 720.0, view,
                    &HomeFriendActivity::Ready(vec![other_row.clone(), target_row.clone()]),
                    Some(7), return_scale, view, true, false,
                );
                assert_eq!(action, None, "reposition frame must never trigger an action");
                assert!(ui.ctx().data(|d| d.get_temp::<FriendReaderOrigin>(origin_id)).is_none());
            });
            textures.finish(&mut out);
        }
    }

    fn reflow_activity_row(id: Id, author: SteamId, grown: bool) -> HomeFriendActivityRow {
        HomeFriendActivityRow {
            focus_id: id, author, date: "12 Sep".into(), name: "Synthetic friend".into(),
            action: "published a note".into(), title: "Title".into(), body: "Short body".into(),
            comments: None, likes: grown.then(|| "a long label with wrapping ".repeat(32)), objects: vec![],
        }
    }

    // The production activity painter registers real focus/hit geometry. The
    // outer test provides only the viewport and the page scroller's settled step.
    #[allow(clippy::too_many_arguments)]
    fn reflow_activity_frame(
        ctx: &egui::Context, textures: &mut crate::test_textures::FrameTextures,
        bp: &mut BigPicture, body: Rect, scale: f32, owner: SteamId,
        rows: &HomeFriendActivity, press: bool, fresh: bool, manual: bool,
        events: Vec<egui::Event>,
    ) -> (Option<HomeAction>, Rect, f32) {
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(430.0, 260.0));
        let session_id = friend_reader_session_key(ctx);
        ctx.data_mut(|d| d.insert_temp(session_id, FriendReaderSession {
            owner, launch: 3, login: 4, language: "english",
        }));
        let top = 340.0 - bp.scroller("page").pos;
        let mut result = None;
        let mut out = ctx.run_ui(egui::RawInput {
            screen_rect: Some(screen), focused: true, events, ..Default::default()
        }, |ui| {
            ui.set_clip_rect(body);
            bp.focus.begin(ui, None, press);
            begin_home_open_frame(bp, ui, screen, HomeTab::Friends, Some((owner, 3)), scale, manual, fresh);
            let (height, action) = draw_home_friend_activity(
                bp, ui, 40.0, top, 210.0, body, rows, Some(owner), scale, body, true, true,
            );
            result = Some((action, bp.focus.focused().map_or(Rect::NOTHING, |(rect, _)| rect), height));
            bp.focus.end(&[], HomeTab::Friends.id());
        });
        textures.finish(&mut out);
        result.expect("production activity paint")
    }

    #[test]
    fn w53_home_friend_activity_same_id_reflow_keeps_real_focus_clear_of_footer() {
        let body = Rect::from_min_max(pos2(8.0, 30.0), pos2(420.0, 225.0));
        let target = Id::new("reflow-current-friend");
        let above = Id::new("reflow-previous-friend");
        for scale in [1.0, 1.5] {
            // Exercise an exact author or child action, explicit scrolling,
            // a changed destination under the same ID, duplicates, and account changes.
            for variant in 0..7 {
                let ctx = egui::Context::default();
                let mut textures = crate::test_textures::FrameTextures::default();
                ui::install_fonts(&ctx);
                let mut bp = BigPicture::default();
                bp.tab = crate::bigpicture::Tab::Home;
                bp.steam_home_tab = HomeTab::Friends;
                bp.page_focus_epoch = 7;
                let child = Id::new("reflow-current-child");
                let focus_id = if variant >= 5 { child } else { target };
                bp.focus.current = Some(focus_id);
                let mut target_row = reflow_activity_row(target, 19, false);
                if variant >= 5 {
                    target_row.objects.push(HomeActivityObject {
                        focus_id: child, label: "Synthetic object".into(), target: HomeActivityTarget::Game(42),
                    });
                }
                let stable = HomeFriendActivity::Ready(vec![
                    reflow_activity_row(above, 17, false), target_row.clone(),
                ]);
                let (_, initial, _) = reflow_activity_frame(&ctx, &mut textures, &mut bp,
                    body, scale, 7, &stable, false, false, false, vec![]);
                let settled = initial.top() - body.top() - 12.0;
                bp.scroller("page").pos = settled;
                bp.scroller("page").target = settled;
                let (_, visible, _) = reflow_activity_frame(&ctx, &mut textures, &mut bp,
                    body, scale, 7, &stable, false, false, false, vec![]);
                assert!(body.contains_rect(visible), "ordinary action initially fully shown");
                let mut updated = vec![reflow_activity_row(above, 17, true), target_row.clone()];
                if variant == 2 { updated[1].author = 99; }
                if variant == 3 { updated.push(target_row); }
                if variant == 6 { updated[1].objects[0].target = HomeActivityTarget::Game(43); }
                let updated = HomeFriendActivity::Ready(updated);
                let (action, clipped, _) = reflow_activity_frame(&ctx, &mut textures, &mut bp,
                    body, scale, if variant == 4 { 8 } else { 7 }, &updated,
                    false, false, variant == 1, vec![]);
                assert!(clipped.top() >= body.bottom(), "fixture must actually occlude the target");
                assert_eq!(action, None, "reflow is navigation only");
                assert_eq!(bp.focus.current, Some(focus_id));
                let desired = bp.scroller("page").target;
                if variant == 0 || variant == 5 {
                    assert!(desired > settled, "same still-focused action is revealed without A");
                    bp.scroller("page").pos = desired;
                    let (action, visible, _) = reflow_activity_frame(&ctx, &mut textures, &mut bp,
                        body, scale, 7, &updated, false, false, false, vec![]);
                    assert_eq!(action, None);
                    assert!(body.expand(0.005).contains_rect(visible));
                    assert_eq!(reflow_activity_frame(&ctx, &mut textures, &mut bp,
                        body, scale, 7, &updated, true, false, false, vec![]).0, None);
                    let expected = if variant == 5 {
                        HomeAction::OpenActivityObject(Some(7), target, child)
                    } else { HomeAction::OpenFriend(19) };
                    assert_eq!(reflow_activity_frame(&ctx, &mut textures, &mut bp,
                        body, scale, 7, &updated, true, true, false, vec![]).0, Some(expected));
                } else {
                    assert_eq!(desired, settled, "no passive scroll for variant {variant}");
                }
            }
        }
    }

    #[test]
    fn w53_home_friend_oversize_activity_can_confirm_only_its_visible_action() {
        let body = Rect::from_min_max(pos2(8.0, 30.0), pos2(420.0, 220.0));
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        ui::install_fonts(&ctx);
        let mut bp = BigPicture::default();
        bp.tab = crate::bigpicture::Tab::Home;
        bp.steam_home_tab = HomeTab::Friends;
        bp.page_focus_epoch = 7;
        let id = Id::new("reflow-oversize-friend");
        bp.focus.current = Some(id);
        let short = HomeFriendActivity::Ready(vec![reflow_activity_row(id, 19, false)]);
        let tall = HomeFriendActivity::Ready(vec![reflow_activity_row(id, 19, true)]);
        let scale = 1.5;
        let (_, _, short_height) = reflow_activity_frame(&ctx, &mut textures, &mut bp,
            body, scale, 7, &short, false, false, false, vec![]);
        let (_, initial, tall_height) = reflow_activity_frame(&ctx, &mut textures, &mut bp,
            body, scale, 7, &tall, false, false, false, vec![]);
        assert!(tall_height - short_height > body.height(), "painted layout proves oversize");
        assert!(initial.height() < body.height(), "author action is a distinct, reachable band");
        let resting = initial.top() - body.top() - 8.0;
        bp.scroller("page").pos = resting;
        bp.scroller("page").target = resting;
        let (first, header, _) = reflow_activity_frame(&ctx, &mut textures, &mut bp,
            body, scale, 7, &tall, true, true, false, vec![]);
        assert_eq!(first, None, "not yet seen in this geometry");
        assert!(body.contains_rect(header));
        assert_eq!(reflow_activity_frame(&ctx, &mut textures, &mut bp,
            body, scale, 7, &tall, true, true, false, vec![]).0, Some(HomeAction::OpenFriend(19)));

        let button = |pos, pressed| egui::Event::PointerButton {
            pos, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE,
        };
        for (pos, expected) in [
            (pos2(header.center().x, header.bottom() + 15.0), None),
            (header.center(), Some(HomeAction::OpenFriend(19))),
        ] {
            assert!(body.contains(pos));
            assert_eq!(reflow_activity_frame(&ctx, &mut textures, &mut bp,
                body, scale, 7, &tall, false, false, false,
                vec![egui::Event::PointerMoved(pos), button(pos, true)]).0, None);
            assert_eq!(reflow_activity_frame(&ctx, &mut textures, &mut bp,
                body, scale, 7, &tall, false, false, false, vec![button(pos, false)]).0, expected);
        }
        let pos = header.center();
        assert_eq!(reflow_activity_frame(&ctx, &mut textures, &mut bp,
            body, scale, 7, &tall, false, false, false, vec![button(pos, true)]).0, None);
        let moved = resting + 4.0;
        bp.scroller("page").pos = moved;
        bp.scroller("page").target = moved;
        assert_eq!(reflow_activity_frame(&ctx, &mut textures, &mut bp,
            body, scale, 7, &tall, false, false, false, vec![button(pos, false)]).0, None,
            "old mouse release no longer owns the shifted author action");
        bp.focus.by_pointer = false;
        bp.focus.current = Some(id);
        // An otherwise valid old action now touches the synthetic sticky strip.
        let occluded = Rect::from_min_max(pos2(body.left(), header.center().y), body.max);
        assert_eq!(reflow_activity_frame(&ctx, &mut textures, &mut bp,
            occluded, scale, 7, &tall, true, true, false, vec![]).0, None);
    }

    #[test]
    fn w26_home_vertical_offscreen_confirm_reveals_all_three_real_routes() {
        let view = Rect::from_min_size(Pos2::ZERO, vec2(720.0, 200.0));
        let owner = 7;
        let author = 17;
        let lang = i18n::language().steam_name();
        let refresh = Id::unique(("steam-home-refresh-activity", owner, lang));
        let activity_id = Id::unique("w26-friend-activity");
        let activity = HomeFriendActivity::Ready(vec![HomeFriendActivityRow {
            focus_id: activity_id, author, date: "12 Sep".into(), name: "Fixture".into(),
            action: "Fixture activity".into(), title: String::new(), body: String::new(),
            comments: None, likes: None, objects: Vec::new(),
        }]);
        let model = sample_home_model(HomeTab::Recommended);
        for (id, expected) in [
            (refresh, HomeAction::RefreshFriendActivity(owner, lang)),
            (activity_id, HomeAction::OpenFriend(author)),
            (discovery_queue_entry_id(), HomeAction::OpenDiscoveryQueue),
        ] {
            let ctx = egui::Context::default();
            let mut textures = crate::test_textures::FrameTextures::default();
            let mut bp = BigPicture::default();
            bp.focus.current = Some(id);
            let discovery = id == discovery_queue_entry_id();
            let tab = if discovery { HomeTab::Recommended } else { HomeTab::Friends };
            let mut draw = |bp: &mut BigPicture, now, press, fresh| {
                let mut action = None;
                let top = 270.0 - bp.scroller("page").pos;
                let mut out = ctx.run_ui(egui::RawInput {
                    screen_rect: Some(view), time: Some(now), ..Default::default()
                }, |ui| {
                    ui.set_clip_rect(view);
                    bp.focus.begin(ui, None, press);
                    begin_home_open_frame(bp, ui, view, tab, Some((owner, 1)), 1.0, false, fresh);
                    action = if discovery {
                        let rect = Rect::from_min_size(pos2(20.0, top), vec2(620.0, 150.0));
                        paint_recommended_discovery_entry(bp, ui, rect, view, &model, 1.0)
                            .then_some(HomeAction::OpenDiscoveryQueue)
                    } else {
                        draw_home_friend_activity(bp, ui, 20.0, top, 620.0, view,
                            &activity, Some(owner), 1.0, view, true, false).1
                    };
                    assert_eq!(bp.focus.current, Some(id));
                });
                textures.finish(&mut out);
                action
            };
            assert_eq!(draw(&mut bp, 1.0, true, true), None, "untouched offscreen route");
            let target = bp.scroller("page").target;
            assert!(target > 0.0);
            assert_eq!(draw(&mut bp, 1.05, true, true), None, "page still moving");
            bp.scroller("page").pos = target;
            assert_eq!(draw(&mut bp, 1.1, true, true), None, "not yet presented");
            assert_eq!(draw(&mut bp, 1.2, true, false), None, "no repeat or synthetic A");
            assert_eq!(draw(&mut bp, 1.3, false, true), None, "no delayed action");
            assert_eq!(draw(&mut bp, 1.4, true, true), Some(expected));
        }
    }

    #[test]
    fn w26_home_discovery_pointer_rejects_swipe_and_old_release() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let mut bp = BigPicture::default();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(640.0, 400.0));
        let rect = Rect::from_min_size(pos2(20.0, 40.0), vec2(580.0, 150.0));
        let p = rect.center();
        let model = sample_home_model(HomeTab::Recommended);
        let button = |pressed| egui::Event::PointerButton {
            pos: p, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE,
        };
        let mut draw = |bp: &mut BigPicture, now, account, events| {
            let mut open = false;
            let mut out = ctx.run_ui(egui::RawInput {
                screen_rect: Some(screen), time: Some(now), events, ..Default::default()
            }, |ui| {
                ui.set_clip_rect(screen);
                bp.focus.begin(ui, None, false);
                begin_home_open_frame(bp, ui, screen, HomeTab::Recommended, Some((7, account)), 1.0, false, true);
                open = paint_recommended_discovery_entry(bp, ui, rect, screen, &model, 1.0);
            });
            textures.finish(&mut out);
            open
        };
        assert!(!draw(&mut bp, 1.0, 1, vec![egui::Event::PointerMoved(p)]));
        assert!(!draw(&mut bp, 1.1, 1, vec![button(true)]));
        assert!(!draw(&mut bp, 1.2, 1, vec![
            egui::Event::PointerMoved(p + vec2(40.0, 0.0)), egui::Event::PointerMoved(p), button(false),
        ]));
        assert!(!draw(&mut bp, 1.3, 1, vec![button(true)]));
        assert!(!draw(&mut bp, 1.4, 2, vec![button(false)]), "release from another login epoch");
        assert!(!draw(&mut bp, 1.5, 2, vec![button(true)]));
        assert!(draw(&mut bp, 1.6, 2, vec![button(false)]), "actual press/release on this item");
        assert!(!draw(&mut bp, 1.7, 2, vec![]));
    }

    #[test]
    fn w26_home_open_history_rejects_rebound_targets_visits_and_blocked_frames() {
        let view = Rect::from_min_size(Pos2::ZERO, vec2(640.0, 500.0));
        let scope = HomeOpenScope {
            visit: 1, account: Some((7, 5)), tab: HomeTab::WhatsNew, view, scale: 1.0, dpr: 1.0,
        };
        let rect = Rect::from_min_size(pos2(12.0, 20.0), vec2(120.0, 100.0));
        let first = HomePresented { id: Id::unique("reused"), target: HomeOpenTarget::Recent(9), rect, clip: view };
        let rebound = HomePresented { target: HomeOpenTarget::Recent(10), ..first };
        let mut state = HomeOpenState::default();
        state.begin(scope, 1, true, false, true);
        assert!(!state.present(first, true));
        state.begin(scope, 2, true, false, true);
        assert!(!state.present(rebound, true));
        state.begin(scope, 3, true, false, true);
        assert!(state.present(rebound, true));
        state.pointer = Some(HomePointerPress { item: rebound, origin: rect.center(), last_frame: 3 });
        state.begin(HomeOpenScope { account: Some((7, 6)), ..scope }, 4, true, false, true);
        assert!(state.pointer.is_none(), "same account after relogin cannot release an old press");
        assert!(!state.present(rebound, true));
        state.pointer = Some(HomePointerPress { item: rebound, origin: rect.center(), last_frame: 4 });
        let other_visit = HomeOpenScope { visit: 2, ..scope };
        state.begin(other_visit, 5, true, false, true);
        assert!(state.pointer.is_none());
        assert!(!state.present(rebound, true));
        state.begin(other_visit, 6, false, false, false);
        assert!(!state.present(rebound, true), "modal/overlay");
        state.begin(other_visit, 7, true, true, true);
        assert!(!state.present(rebound, true), "manual scroll");
        state.begin(other_visit, 8, true, false, true);
        assert!(!state.present(rebound, false), "still changing geometry");
        state.begin(other_visit, 10, true, false, true);
        assert!(!state.present(rebound, true), "skipped render frame");
        state.begin(other_visit, 11, true, false, true);
        assert!(state.present(rebound, true));
    }

    fn recents_test_touch(device: u64, id: u64, phase: egui::TouchPhase, x: f32, y: f32)
        -> (RecentsContact, egui::TouchPhase, Pos2)
    {
        (RecentsContact(egui::TouchDeviceId(device), egui::TouchId(id)), phase, pos2(x, y))
    }

    #[derive(Default)]
    struct RecentsTouchFixture {
        state: RecentsTouch,
        frame: u64,
    }

    impl RecentsTouchFixture {
        fn step(&mut self, time: f64, visit: u64, scale: f32, enabled: bool,
            pad: bool, reduced: bool, events: &[(RecentsContact, egui::TouchPhase, Pos2)])
            -> RecentsTouchFrame
        {
            self.frame += 1;
            let rails = Rect::from_min_max(pos2(5.0, 5.0), pos2(100.0, 60.0));
            self.state.observe(
                RecentsTouchScope { viewport: egui::ViewportId::ROOT, visit, account: None,
                    tab: HomeTab::WhatsNew, scale,
                    css: 1.0, pixels_per_point: 1.0,
                    extent: (rails.size(), 145.0) },
                self.frame, time, enabled, pad, reduced, rails, events,
                |pos| (pos.x >= 78.0 && rails.contains(pos)).then_some(go_to_library_id()),
            )
        }
    }

    #[test]
    fn recents_touch_owns_only_originating_contact_and_clipped_tail_taps_once() {
        use egui::TouchPhase::{End, Move, Start};
        let mut f = RecentsTouchFixture::default();
        let finger = |phase, x, y| recents_test_touch(1, 5, phase, x, y);
        // A gesture starting outside the clipped tail cannot enter from the right.
        f.step(0.0, 1, 1.0, true, false, true, &[finger(Start, 102.0, 25.0)]);
        let outside = f.step(0.01, 1, 1.0, true, false, true, &[finger(End, 98.0, 25.0)]);
        assert!(outside.tap.is_none() && outside.block_click && outside.x == 0.0);
        f.step(0.02, 1, 1.0, true, false, true, &[finger(Start, 98.0, 25.0)]);
        let other = f.step(0.03, 1, 1.0, true, false, true, &[
            recents_test_touch(2, 5, Move, 10.0, 15.0),
            recents_test_touch(2, 5, End, 98.0, 25.0),
        ]);
        assert!(other.tap.is_none() && other.x == 0.0 && other.y == 0.0);
        let tap = f.step(0.04, 1, 1.0, true, false, true, &[finger(End, 96.0, 25.0)]);
        assert_eq!(tap.tap, Some(go_to_library_id()));
        assert!(tap.block_click, "reject egui synthetic mouse replay");
        let neutral = f.step(0.05, 1, 1.0, true, false, true, &[]);
        assert!(neutral.tap.is_none() && !neutral.block_click);
    }

    #[test]
    fn recents_touch_locks_first_axis_and_does_not_click_after_reversing_or_releasing_outside() {
        use egui::TouchPhase::{End, Move, Start};
        let mut f = RecentsTouchFixture::default();
        let finger = |phase, x, y| recents_test_touch(1, 5, phase, x, y);
        f.step(0.0, 1, 1.0, true, false, true, &[finger(Start, 93.0, 25.0)]);
        let horizontal = f.step(0.01, 1, 1.0, true, false, true, &[finger(Move, 70.0, 40.0)]);
        assert_eq!((horizontal.x, horizontal.y), (23.0, 0.0));
        let reverse = f.step(0.02, 1, 1.0, true, false, true, &[finger(Move, 94.0, 64.0)]);
        assert_eq!((reverse.x, reverse.y), (-24.0, 0.0));
        let released = f.step(0.03, 1, 1.0, true, false, true, &[finger(End, 106.0, 65.0)]);
        assert!(released.tap.is_none() && released.block_click && !released.repaint);
        f.step(0.04, 1, 1.0, true, false, true, &[finger(Start, 85.0, 25.0)]);
        let vertical = f.step(0.05, 1, 1.0, true, false, true, &[finger(Move, 80.0, 12.0)]);
        assert_eq!((vertical.x, vertical.y), (0.0, 13.0));
        let vertical_release = f.step(0.06, 1, 1.0, true, false, true, &[finger(End, 100.0, 14.0)]);
        assert_eq!((vertical_release.x, vertical_release.y), (0.0, -2.0));
        assert!(vertical_release.tap.is_none() && !vertical_release.repaint);
    }

    #[test]
    fn recents_touch_inertia_integrates_real_time_and_reduced_motion_never_coasts() {
        use egui::TouchPhase::{End, Move, Start};
        let finger = |phase, x| recents_test_touch(1, 5, phase, x, 25.0);
        let fling = |reduced| {
            let mut f = RecentsTouchFixture::default();
            f.step(0.0, 1, 1.0, true, false, reduced, &[finger(Start, 92.0)]);
            f.step(0.02, 1, 1.0, true, false, reduced, &[finger(Move, 70.0)]);
            let release = f.step(0.03, 1, 1.0, true, false, reduced, &[finger(End, 70.0)]);
            assert_eq!(release.repaint, !reduced);
            f
        };
        let mut fine = fling(false);
        let many = (1..=12).map(|n| {
            fine.step(0.03 + f64::from(n) / 120.0, 1, 1.0, true, false, false, &[]).x
        }).sum::<f32>();
        let mut coarse = fling(false);
        let one = coarse.step(0.13, 1, 1.0, true, false, false, &[]).x;
        assert!(one > 0.0 && (one - many).abs() < 0.01, "{one} vs {many}");
        assert_eq!(fling(true).step(0.13, 1, 1.0, true, false, true, &[]).x, 0.0);
        let mut stopped = fling(false);
        let aborted = stopped.step(0.09, 1, 1.0, true, true, false, &[]);
        assert!(aborted.x == 0.0 && !aborted.repaint);
    }

    #[test]
    fn recents_touch_does_not_rearm_after_scale_visit_focus_pad_or_cancel() {
        use egui::TouchPhase::{Cancel, End, Start};
        let finger = |phase| recents_test_touch(1, 5, phase, 92.0, 25.0);
        for (visit, scale, enabled, pad) in [(2, 1.0, true, false), (1, 1.5, true, false),
            (1, 1.0, false, false), (1, 1.0, true, true)]
        {
            let mut f = RecentsTouchFixture::default();
            f.step(0.0, 1, 1.0, true, false, false, &[finger(Start)]);
            let denied = f.step(0.01, visit, scale, enabled, pad, false, &[finger(End)]);
            assert!(denied.tap.is_none() && denied.block_click && !denied.repaint);
            let late = f.step(0.02, visit, scale, true, false, false, &[finger(End)]);
            assert!(late.tap.is_none() && late.block_click);
        }
        let mut f = RecentsTouchFixture::default();
        f.step(0.0, 1, 1.0, true, false, false, &[finger(Start)]);
        f.step(0.01, 1, 1.0, true, false, false, &[finger(Cancel)]);
        assert!(f.step(0.02, 1, 1.0, true, false, false, &[finger(End)]).tap.is_none());
    }

    #[test]
    fn recents_touch_native_home_route_fences_synthetic_click_and_uses_page_scroller() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let mut bp = BigPicture::default();
        let view = Rect::from_min_size(Pos2::ZERO, vec2(760.0, 620.0));
        let model = sample_home_model(HomeTab::WhatsNew);
        let layout = compute_home_carousel_layout(view, view.top(), model.carousel.len(), 0.0, 1.0);
        let point = layout.cards[0].rect.intersect(layout.strip_rect).intersect(view).center();
        let card = model.carousel[0].app_id;
        let event = |phase, pos| egui::Event::Touch {
            device_id: egui::TouchDeviceId(1), id: egui::TouchId(1), phase, pos, force: None,
        };
        let mouse = |pressed, pos| egui::Event::PointerButton {
            pos, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE,
        };
        let mut paint = |bp: &mut BigPicture, now, events| {
            let mut action = None;
            let mut output = ctx.run_ui(
                egui::RawInput { events, focused: true, time: Some(now), screen_rect: Some(view),
                    ..Default::default() },
                |ui| {
                    ui.set_clip_rect(view);
                    bp.focus.begin(ui, None, false);
                    (_, action) = draw_inner(bp, ui, HomeDrawInput {
                        view, top: view.top(), scale: 1.0, now, lb: false, rb: false, start: false,
                        glyph_family: GlyphFamily::Xbox, reduced_motion: true, odin_recents: false,
                    }, &model);
                },
            );
            textures.finish(&mut output);
            action
        };
        use egui::TouchPhase::{End, Move, Start};
        assert_eq!(paint(&mut bp, 1.00, vec![]), None);
        assert_eq!(paint(&mut bp, 1.01, vec![event(Start, point), mouse(true, point)]), None);
        let up = point - vec2(4.0, 22.0);
        assert_eq!(paint(&mut bp, 1.02, vec![event(Move, up), egui::Event::PointerMoved(up)]), None);
        assert_eq!(paint(&mut bp, 1.03, vec![event(End, up), mouse(false, up)]), None);
        assert_eq!(bp.scroller("page").pos, 22.0);
        assert_eq!(bp.scroller("steam-home-carousel").pos, 0.0);
        assert_eq!(paint(&mut bp, 1.04, vec![event(Start, point), mouse(true, point)]), None);
        assert_eq!(paint(&mut bp, 1.05, vec![event(End, point), mouse(false, point)]),
            Some(HomeAction::OpenGame(card)));
        assert_eq!(paint(&mut bp, 1.06, vec![]), None);
    }

    // home_scene_paint::big_art_mesh uses the same 16 linear ramp segments.
    const HOME_HERO_RAMP_SEGMENTS: usize = 16;

    #[test]
    fn home_backdrop_lru_hits_promote_and_seventh_evicts_only_lru() {
        let mut lru = HomeBackdropLru::default();
        for uri in ["a", "b", "c", "d", "e", "f"] {
            assert_eq!(lru.touch(uri), None);
        }
        assert_eq!(lru.touch("a"), None);
        assert_eq!(lru.touch("a"), None);
        assert_eq!(lru.touch("g").as_deref(), Some("b"));
        assert_eq!(lru.0.iter().map(String::as_str).collect::<Vec<_>>(), ["c", "d", "e", "f", "a", "g"]);
    }

    #[test]
    fn home_backdrop_none_clears_current_and_ctx_lru() {
        let ctx = egui::Context::default();
        let id = Id::unique("steam-home-backdrop-lru");
        let mut current = None;
        for uri in ["a", "b", "a"] {
            sync_home_backdrop(&ctx, &mut current, Some(uri.to_owned()));
        }
        assert_eq!(current.as_deref(), Some("a"));
        assert_eq!(ctx.data(|d| d.get_temp::<HomeBackdropLru>(id)).unwrap().0.len(), 2);
        sync_home_backdrop(&ctx, &mut current, None);
        assert!(current.is_none());
        assert!(ctx.data(|d| d.get_temp::<HomeBackdropLru>(id)).is_none());
    }

    // Each synthetic frame publishes the same exact per-app identities as the production
    // readback. These tests use egui's real begin-pass/discard lifecycle, not a manual clock.
    fn m42s_news_frame(
        ctx: &egui::Context, textures: &mut crate::test_textures::FrameTextures,
        scope: (SteamId, u64, &str, &'static str, u64), published: &[&str], cards: &[(usize, &str)],
        paint: &str, ready: bool,
    ) -> (bool, usize) {
        let (owner, login_epoch, country, language, slot) = scope;
        let view = Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(420.0, 240.0));
        let bounds = Rect::from_min_size(egui::pos2(40.0, 35.0), egui::vec2(130.0, 90.0));
        let cards: Vec<_> = cards.iter().map(|&(index, gid)| HomeNewsCard { app_id: 42, post_index: index,
            gid: gid.into(), title: gid.into(), summary: String::new(), date_label: String::new(),
            source_label: String::new(), image_urls: Vec::new() }).collect();
        let mut passes = 0;
        let mut out = ctx.run_ui(egui::RawInput { focused: true, screen_rect: Some(view), ..Default::default() }, |ui| {
            passes += 1;
            let live = HomeNewsLive { scope_valid: true, online: true, owner, login_epoch,
                country: country.into(), language, pending: !ready, failed: false, exhausted: false,
                articles: published.iter().enumerate().map(|(i,g)| (42, i, (*g).to_owned())).collect(),
                missing_return_origin: None };
            let gids = published.iter().map(|g| (*g).to_owned()).collect::<Vec<_>>();
            let source = if ready { (42, slot, Ok(1), Some(gids.into())) } else { (42, slot, Err(None), None) };
            let sources = if paint == "failed_peer" { vec![] } else { vec![source] };
            publish_news_tail(ctx, Id::unique("m42s-selector"), sources);
            ctx.data_mut(|d| d.insert_temp(home_news_live_id(), live));
            if home_news_unread_dot(ctx, view, true, &cards) {
                paint_odin_news_dot(ui.painter(), 12.0, 16.0, 8.0, true);
            }
            if let Some(first) = cards.first().filter(|_| paint != "none") {
                let clip = if paint == "partial" { bounds.shrink(1.0) } else { view };
                ui.painter().with_clip_rect(clip).rect_filled(bounds, 0, egui::Color32::BLUE);
                stage_news_unread_paint(ctx, first, bounds, clip);
                if paint == "cover" { cancel_news_unread_paint(ctx); }
                if paint == "discard" && ctx.current_pass_index() == 0 {
                    ctx.request_discard("late test discard after the card painted");
                }
            }
        });
        textures.finish(&mut out);
        let blue = egui::Color32::from_rgb(26, 159, 255);
        let dot = out.shapes.iter().any(|s| matches!(&s.shape, egui::Shape::Circle(c)
            if c.fill == blue && c.center == egui::pos2(16.0, 16.0) && c.radius == 4.0
                && s.clip_rect.contains(c.center)));
        (dot, passes)
    }

    #[test]
    fn m42s_unread_uses_committed_visible_gids_not_focus_or_positions() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let mut frame = |p: &[&str], c: &[(usize,&str)], mode, ready|
            m42s_news_frame(&ctx, &mut textures, (12, 1, "us", "english", 51), p, c, mode, ready);
        assert!(!frame(&["cold"], &[(0,"cold")], "none", true).0, "seed, not new");
        assert!(!frame(&["cold"], &[(0,"guess")], "full", true).0, "not the verified GID");
        assert!(!frame(&["fresh"], &[(0,"fresh")], "full", false).0, "no current publication");
        for mode in ["partial", "cover", "discard"] {
            let (dot, passes) = frame(&["fresh"], &[(0,"fresh")], mode, true);
            assert!(dot, "{mode} was not a receipt");
            if mode == "discard" { assert!(passes > 1, "must actually replay the frame"); }
            assert!(frame(&["fresh"], &[(0,"fresh")], "none", true).0);
        }
        assert!(frame(&["fresh", "peer"], &[(0,"fresh"),(1,"peer")], "full", true).0);
        assert!(frame(&["fresh", "peer"], &[(0,"fresh"),(1,"peer")], "none", true).0,
            "the unpainted peer must remain unread");
        assert!(frame(&["peer", "fresh"], &[(0,"peer"),(1,"fresh")], "full", true).0);
        assert!(!frame(&["fresh", "peer"], &[(1,"peer"),(0,"fresh"),(0,"fresh")], "none", true).0);
        assert!(frame(&["newer"], &[(0,"newer")], "failed_peer", true).0,
            "a peer failure does not mask this app's independently verified new publication");
        assert!(!frame(&["newer"], &[(0,"newer")], "none", true).0);
        assert!(frame(&["latest"], &[(0,"latest")], "none", true).0);
    }

    #[test]
    fn m42s_unread_seeds_only_authorized_scopes_and_current_source_slots() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        for scope in [(12,1,"us","english",51), (12,2,"us","english",51),
            (13,2,"us","english",51), (13,2,"gb","english",51),
            (13,2,"gb","german",51), (13,2,"gb","german",52)] {
            assert!(!m42s_news_frame(&ctx, &mut textures, scope, &["cold"], &[(0,"cold")], "none", true).0);
            assert!(m42s_news_frame(&ctx, &mut textures, scope, &["next"], &[(0,"next")], "full", true).0);
        }
        // An identified, successfully empty publication does establish a baseline.
        let scope = (13,2,"gb","german",61);
        assert!(!m42s_news_frame(&ctx, &mut textures, scope, &[], &[], "none", true).0);
        assert!(m42s_news_frame(&ctx, &mut textures, scope, &["first"], &[(0,"first")], "full", true).0);
        assert!(!m42s_news_frame(&ctx, &mut textures, (0,0,"gb","german",61),
            &["other"], &[(0,"other")], "full", true).0);
    }

    #[test]
    fn m42s_same_gid_in_two_apps_and_stale_reads_are_independent() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let view = Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(400.0, 240.0));
        let mut render = |gid: &str, apps: &[AppId], paint: Option<AppId>, publish: bool| {
            let cards: Vec<_> = apps.iter().map(|&app| HomeNewsCard { app_id: app, post_index: 0,
                gid: gid.into(), title: gid.into(), summary: String::new(), source_label: String::new(),
                date_label: String::new(), image_urls: Vec::new() }).collect();
            let mut dot = false;
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(view), ..Default::default() }, |ui| {
                if publish {
                    let live = HomeNewsLive { scope_valid: true, online: true, pending: false, failed: false,
                        exhausted: false, owner: 12, login_epoch: 1, country: "us".into(), language: "english",
                        articles: apps.iter().map(|&app| (app,0,gid.into())).collect(), missing_return_origin: None };
                    let rows = apps.iter().map(|&app| (app, u64::from(app), Ok(1), Some(vec![gid.into()].into()))).collect();
                    publish_news_tail(&ctx, Id::unique("m42s-two-apps"), rows);
                    ctx.data_mut(|d| d.insert_temp(home_news_live_id(), live));
                }
                dot = home_news_unread_dot(&ctx, view, true, &cards);
                if let Some(card) = cards.iter().find(|card| Some(card.app_id) == paint) {
                    let r = view.shrink(8.0);
                    ui.painter().rect_filled(r, 0, egui::Color32::BLUE);
                    stage_news_unread_paint(&ctx, card, r, view);
                }
            });
            textures.finish(&mut out);
            dot
        };
        assert!(!render("seed", &[10,20], None, true));
        assert!(render("shared", &[10,20], Some(10), true));
        assert!(!render("shared", &[10], None, true));
        assert!(!render("shared", &[20], Some(20), false), "previous-frame data is not authority");
        assert!(render("shared", &[20], Some(20), true), "app 10 did not read the copy in app 20");
        assert!(!render("shared", &[10,20], None, true));
    }

    #[test]
    fn m42s_home_draw_inner_news_dot_stays_off_after_return_and_tab_switch() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let view = Rect::from_min_size(Pos2::ZERO, vec2(1400.0, 1100.0));
        let mut model = sample_home_model(HomeTab::Friends);
        // Avoid art loaders for recents; this is the real independent lower-tabs path.
        model.carousel.clear();
        let mut bp = BigPicture::default();
        bp.tab = crate::bigpicture::Tab::Home;
        let mut time = 0.0;
        let mut render = |tab: HomeTab, gid: &str, top: f32, covered: bool, focus: Option<Id>| {
            time += 0.1;
            model.active_tab = tab;
            bp.steam_home_tab = tab;
            model.news[0].gid = gid.into();
            let live = w25_news_fixture(&mut model);
            let source = (model.news[0].app_id, 12, Ok(1), Some(vec![gid.to_string()].into()));
            let mut action = None;
            let mut out = ctx.run_ui(egui::RawInput {
                screen_rect: Some(view), time: Some(time), focused: true, ..Default::default()
            }, |ui| {
                ui.set_clip_rect(view);
                if covered { ui.disable(); }
                publish_news_tail(&ctx, Id::unique("m42s-full-home-selector"), vec![source.clone()]);
                ctx.data_mut(|d| d.insert_temp(home_news_live_id(), live.clone()));
                bp.focus.current = focus;
                bp.focus.begin(ui, None, false);
                (_, action) = draw_inner(&mut bp, ui, HomeDrawInput {
                    view, top, scale: 1.0, now: time, lb: false, rb: false, start: false,
                    glyph_family: GlyphFamily::Keyboard, reduced_motion: true, odin_recents: false,
                }, &model);
            });
            textures.finish(&mut out);
            assert_eq!(action, None, "passive observation must never issue an open, retry or tab action");
            let shapes = flatten_clipped_shapes(&out.shapes);
            (shapes.iter().any(|s| matches!(s, Shape::Circle(c) if c.fill == SpPalette::BLUE_8)),
                shapes.iter().any(|s| matches!(s, Shape::Text(t) if t.galley.job.text == model.news[0].title)))
        };
        assert!(!render(HomeTab::Friends, "old", 0.0, false, None).0);
        assert!(render(HomeTab::Friends, "fresh", 0.0, false, None).0);
        render(HomeTab::WhatsNew, "fresh", -80.0, true, Some(HomeTab::WhatsNew.id()));
        assert!(render(HomeTab::Friends, "fresh", 0.0, false, None).0, "covered News was not read");
        assert!(render(HomeTab::WhatsNew, "fresh", -80.0, false, Some(HomeTab::WhatsNew.id())).1,
            "the genuine full story is painted, not just the active tab");
        assert!(!render(HomeTab::WhatsNew, "fresh", 0.0, false, None).0, "focus/scroll returned to the top");
        assert!(!render(HomeTab::Friends, "fresh", 0.0, false, None).0);
        assert!(render(HomeTab::Friends, "later", 0.0, false, None).0);
    }

    fn w25_news_fixture(model: &mut HomeModel) -> HomeNewsLive {
        let articles = model.news.iter_mut().map(|card| {
            if card.gid.is_empty() {
                card.gid = format!("fixture-{}-{}", card.app_id, card.post_index);
            }
            (card.app_id, card.post_index, card.gid.clone())
        }).collect();
        HomeNewsLive {
            scope_valid: true, online: true, pending: false, failed: false, exhausted: false,
            owner: 1, login_epoch: 1, country: "us".into(), language: "english", articles, missing_return_origin: None,
        }
    }

    #[test]
    fn w52_home_article_return_reordered_or_removed_card_uses_real_scrollers() {
        for (removed, peer_pending, peer_failed) in [
            (false, false, false), (true, false, false),
            (false, true, false), (true, true, false), (true, false, true),
        ] {
            let ctx = egui::Context::default();
            let mut textures = crate::test_textures::FrameTextures::default();
            let view = Rect::from_min_size(Pos2::ZERO, vec2(850.0, 650.0));
            let clip = Rect::from_min_max(pos2(32.0, 80.0), pos2(452.0, 620.0));
            let rail = NewsRail::calibrated(32.0, 420.0, 1.0);
            let mut bp = BigPicture::default();
            bp.tab = crate::bigpicture::Tab::Home;
            bp.page_focus_epoch = 20;
            let mut model = sample_home_model(HomeTab::WhatsNew);
            for n in 1..=2 {
                let mut card = model.news[0].clone();
                card.post_index = n;
                card.gid = format!("synthetic-news-{n}");
                card.app_id += 100 + n as AppId;
                model.news.push(card);
            }
            let live = w25_news_fixture(&mut model);
            let origin = model.news[0].clone();
            let old_id = news_card_id(Some(&live), &origin);
            let next_id = news_card_id(Some(&live), &model.news[1]);
            bp.focus.current = Some(old_id);
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(view), focused: true, ..Default::default() }, |ui| {
                begin_home_open_frame(&bp, ui, view, HomeTab::WhatsNew, Some((1, 1)), 1.0, false, false);
                let rect = Rect::from_min_size(pos2(rail.left, 130.0), vec2(rail.card_w, rail.img_h + rail.meta_h));
                news_menu::remember_article(ui, &live, &model, 0, rect, clip, rail.left, rail.card_w + rail.gap);
                news_menu::seal_article(ui.ctx(), 21, origin.app_id, origin.post_index, &origin.gid);
            });
            textures.finish(&mut out);
            if removed {
                model.news.remove(0);
            } else {
                model.news.swap(0, 1);
            }
            for (i, card) in model.news.iter_mut().enumerate() { card.post_index = i; }
            let mut live = w25_news_fixture(&mut model);
            live.pending = peer_pending;
            live.failed = peer_failed;
            model.news_loading = peer_pending;
            let returned_visit = if removed { 24 } else { 22 };
            bp.page_focus_epoch = returned_visit;
            bp.home_news_back = Some((21, returned_visit));
            bp.focus.current = Some(if removed { HomeTab::WhatsNew.id() } else { old_id });
            bp.scroller("page").pos = 40.0;
            bp.scroller("page").target = 40.0;
            if removed {
                let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(view), focused: true, ..Default::default() }, |ui| {
                    begin_home_open_frame(&bp, ui, view, HomeTab::WhatsNew, Some((1, 1)), 1.0, false, false);
                    assert!(!news_menu::restore_article(&mut bp, ui, Some(&live), &model, rail, 200.0, clip),
                        "a missing card without a same-frame origin witness does not prove removal");
                    assert_eq!(bp.focus.current, Some(HomeTab::WhatsNew.id()));
                    assert_eq!(bp.scroller("page").pos, 40.0);
                    assert_eq!(bp.scroller("steam-home-news").pos, 0.0);
                });
                textures.finish(&mut out);
                live.missing_return_origin = Some((origin.app_id, origin.gid.clone()));
            }
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(view), focused: true, ..Default::default() }, |ui| {
                begin_home_open_frame(&bp, ui, view, HomeTab::WhatsNew, Some((1, 1)), 1.0, false, false);
                assert!(news_menu::restore_article(&mut bp, ui, Some(&live), &model, rail, 200.0, clip));
                assert_eq!(bp.focus.current, Some(if removed { next_id } else { old_id }));
                assert_eq!(bp.scroller("page").pos, 110.0);
                assert_eq!(bp.scroller("page").target, 110.0);
                assert_eq!(bp.scroller("steam-home-news").pos, if removed { 0.0 } else { rail.card_w + rail.gap });
                assert!(!news_menu::restore_article(&mut bp, ui, Some(&live), &model, rail, 200.0, clip),
                    "return is a single immediate Home visit, never a deferred replay");
            });
            textures.finish(&mut out);
        }
    }

    #[test]
    fn m35s_news_tail_uses_current_verified_read_only_at_the_presented_end() {
        use crate::builtin::library::Library;
        for lang in [i18n::Lang::English, i18n::Lang::SimplifiedChinese] {
            for scale in [1.0_f32, 1.42, 1.5] {
                for case in ["duplicate", "reordered", "empty", "new", "filtered", "failed", "unread", "offline", "visit", "selector", "scope", "covered", "clipped"] {
                    crate::builtin::with_language(lang, || {
                        let ctx = egui::Context::default();
                        let mut textures = crate::test_textures::FrameTextures::default();
                        let (mut lib, mut state, finish) = Library::m35s_news_tail_fixture(&ctx);
                        let mut finish = Some(finish);
                        let mut model = sample_home_model(HomeTab::WhatsNew);
                        let prototype = model.news[0].clone();
                        let mut bp = BigPicture::default();
                        bp.tab = crate::bigpicture::Tab::Home;
                        bp.steam_home_tab = HomeTab::WhatsNew;
                        bp.page_focus_epoch = 70;
                        let screen = Rect::from_min_size(Pos2::ZERO, vec2(340.0, 850.0));
                        let rail = NewsRail::calibrated(20.0, 298.0, scale);
                        let end = 2.0 * rail.card_w + rail.gap - rail.width;
                        let mut saved_focus = None;
                        let mut peer_publication = None;
                        for step in 0..6 {
                            if step == 1 {
                                let sc = bp.scroller("steam-home-news");
                                sc.pos = end; sc.target = end;
                            }
                            if step == 3 {
                                finish.take().unwrap()(match case {
                                    "failed" => None, "new" => Some("other"), "filtered" => Some("filtered"),
                                    "reordered" => Some("reorder-fixture"),
                                    "empty" => Some(""), _ => Some("tail"),
                                });
                                if case == "visit" { bp.page_focus_epoch += 1; }
                                if case == "offline" { state.link = client::Link::Offline; }
                            }
                            bp.menu = (case == "covered" && step == 2).then(|| crate::bigpicture::menu::Menu::new(1.0));
                            let mut raw = egui::RawInput { screen_rect: Some(screen), focused: true,
                                time: Some(1.0 + step as f64 / 30.0), ..Default::default() };
                            if step >= 4 {
                                raw.events.push(egui::Event::PointerMoved(pos2(200.0, 140.0)));
                                raw.events.push(egui::Event::MouseWheel { unit: egui::MouseWheelUnit::Point,
                                    phase: egui::TouchPhase::Move, source: egui::MouseWheelSource::Wheel,
                                    delta: vec2(-48.0, 0.0), modifiers: egui::Modifiers::default() });
                            }
                            let mut action = None;
                            let mut retry = false;
                            let mut source_count = 0;
                            let mut peer_read = None;
                            let mut out = ctx.run_ui(raw, |ui| {
                                let ids: &[AppId] = if step >= 3 && case == "unread" { &[] }
                                    else if step >= 3 && case == "selector" { &[10] } else { &[10,20] };
                                let (posts, loading) = lib.selected_home_news_posts(ids, false);
                                model.news_loading = loading;
                                model.news = posts.into_iter().map(|(app_id, post_index, event)| HomeNewsCard {
                                    app_id, post_index, gid: event.gid, title: event.title, ..prototype.clone()
                                }).collect();
                                let ((scope_valid, pending, failed, exhausted, articles, _), sources) =
                                    lib.home_news_readback(&state, None);
                                source_count = sources.len();
                                peer_read = sources.iter().find(|s| s.0 == 20).map(|s| (s.1, s.2));
                                let scope = Id::unique((state.steam_id, lang.steam_name(), case == "scope" && step >= 3));
                                publish_news_tail(ui.ctx(), scope, sources);
                                let live = HomeNewsLive { scope_valid, online: state.online(), pending, failed, exhausted,
                                    owner: state.steam_id, login_epoch: 1, country: "us".into(),
                                    language: lang.steam_name(), articles, missing_return_origin: None };
                                model.news.retain(|card| verified_news_gid(&live, card).is_some());
                                if step == 1 {
                                    saved_focus = model.news.last().map(|card| news_card_id(Some(&live), card));
                                    bp.focus.current = saved_focus;
                                }
                                ui.ctx().data_mut(|d| d.insert_temp(home_news_live_id(), live));
                                bp.focus.begin(ui, None, false);
                                begin_home_open_frame(&bp, ui, screen, HomeTab::WhatsNew,
                                    Some((state.steam_id,1)), scale, false, false);
                                let clip = if case == "clipped" && step == 2 {
                                    Rect::from_min_max(screen.min, pos2(rail.left + rail.width - 45.0, screen.bottom()))
                                } else { screen };
                                (_, action) = draw_whats_new_panel(rail, &mut bp, ui, 50.0, clip, &model, true, scale);
                                retry = ui.ctx().data(|d| d.get_temp::<bool>(home_news_retry_request_id()).unwrap_or(false));
                            });
                            textures.finish(&mut out);
                            let painted = flatten_clipped_shapes(&out.shapes);
                            let has = |label: &str| painted.iter().any(|s|
                                matches!(s, Shape::Text(txt) if txt.galley.job.text == label));
                            let loading = matches!(step, 1 | 2) && !(step == 2 && matches!(case,"covered"|"clipped"));
                            assert_eq!(has(t!("Loading…")), loading, "{case}/{step}/{scale}");
                            let no_new = step >= 3 && matches!(case,"duplicate"|"reordered"|"empty");
                            assert_eq!(has(HomeNewsPhase::NoNewFromSources.label().unwrap()), no_new,
                                "only the completed, witnessed same source may produce this feedback: {case}/{step}");
                            assert_eq!(has(t!("Couldn't load news")), case == "failed" && step >= 3);
                            if case == "failed" && step >= 3 { assert!(!has(t!("Retry")), "first failure has only automatic retry"); }
                            if case == "offline" && step >= 3 { assert!(has(t!("Offline"))); }
                            assert!(action.is_none() && !retry);
                            if case == "reordered" && step >= 3 {
                                assert_eq!(model.news.iter().map(|x| x.gid.as_str()).collect::<Vec<_>>(), ["tail","first"]);
                            }
                            if matches!(case,"duplicate"|"empty") && step >= 1 {
                                assert_eq!(model.news.len(), 2);
                                assert_eq!(source_count, 2);
                                if step == 3 {
                                    assert!(peer_read.is_some_and(|(_,p)| p.is_ok()));
                                    peer_publication = peer_read;
                                } else if step > 3 {
                                    assert_eq!(peer_read, peer_publication, "scroll cannot schedule another request");
                                }
                                assert!(saved_focus.is_some() && bp.focus.current == saved_focus);
                                assert!((bp.scroller("steam-home-news").pos - end).abs() < 0.01);
                            }
                        }
                    });
                }
            }
        }
    }

    #[test]
    fn w52_home_reader_phase_preserves_partial_retry_and_distinguishes_offline_cache() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let mut model = sample_home_model(HomeTab::WhatsNew);
        let mut live = w25_news_fixture(&mut model);
        use HomeNewsPhase::*;
        assert_eq!(HomeNewsPhase::observe(Some(&live), true, false), Ready);
        assert_eq!(HomeNewsPhase::observe(Some(&live), false, false), Empty);
        live.pending = true;
        assert_eq!(HomeNewsPhase::observe(Some(&live), false, false), Loading);
        live.online = false;
        assert_eq!(HomeNewsPhase::observe(Some(&live), false, true), Offline);
        assert_eq!(HomeNewsPhase::observe(Some(&live), true, true), OfflineCache);
        assert!(!home_news_retry_available(&live));
        live.online = true;
        live.pending = false;
        live.scope_valid = false;
        assert_eq!(HomeNewsPhase::observe(Some(&live), false, true), Unavailable);
        live.scope_valid = true;
        live.failed = true;
        live.exhausted = true;
        assert_eq!(HomeNewsPhase::observe(Some(&live), true, false), Failed);
        assert!(home_news_retry_available(&live));

        // With a verified article already visible, focus and painting must
        // still agree about the independently failed source's current Retry.
        let retry = home_news_retry_id(&live);
        ctx.data_mut(|d| d.insert_temp(home_news_live_id(), live.clone()));
        assert!(observed_news_focus(&ctx, &model, retry));
        let view = Rect::from_min_size(Pos2::ZERO, vec2(720.0, 690.0));
        let rail = NewsRail::calibrated(34.0, 265.0, 1.0);
        let mut draw = |bp: &mut BigPicture, press| {
            let mut activated = false;
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(view), ..Default::default() }, |ui| {
                bp.focus.current = Some(retry);
                bp.focus.begin(ui, None, press);
                begin_home_open_frame(bp, ui, view, HomeTab::WhatsNew, Some((1, 1)), 1.5, false, press);
                let (_, article) = draw_whats_new_panel(rail, bp, ui, 60.0, view, &model, true, 1.5);
                assert!(article.is_none(), "the Retry press is not an article press");
                activated = ui.ctx().data_mut(|d| d.remove_temp::<bool>(home_news_retry_request_id())).unwrap_or(false);
            });
            textures.finish(&mut out);
            assert!(flatten_clipped_shapes(&out.shapes).iter().any(|shape|
                matches!(shape, Shape::Text(text) if text.galley.job.text == t!("Couldn't load news"))));
            activated
        };
        let mut bp = BigPicture::default();
        bp.tab = crate::bigpicture::Tab::Home;
        sync_news_focus(&mut bp, &ctx, &model, Some(&live));
        assert!(!draw(&mut bp, true), "first Retry paint cannot inherit a press");
        assert!(!draw(&mut bp, false));
        assert!(draw(&mut bp, true), "the drawn live Retry still works with a real cached card");
        live.online = false;
        ctx.data_mut(|d| d.insert_temp(home_news_live_id(), live.clone()));
        assert!(!observed_news_focus(&ctx, &model, retry));
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(view), ..Default::default() }, |ui| {
            bp.focus.begin(ui, None, true);
            sync_news_focus(&mut bp, ui.ctx(), &model, Some(&live));
            assert_eq!(bp.focus.current, Some(HomeTab::WhatsNew.id()));
            assert!(!bp.focus.take_press(), "retired Retry cannot open content");
            begin_home_open_frame(&bp, ui, view, HomeTab::WhatsNew, Some((1, 1)), 1.5, false, true);
            assert!(draw_whats_new_panel(rail, &mut bp, ui, 60.0, view, &model, true, 1.5).1.is_none());
        });
        textures.finish(&mut out);
        assert!(flatten_clipped_shapes(&out.shapes).iter().any(|shape|
            matches!(shape, Shape::Text(text) if text.galley.job.text == t!("Offline. Showing cached news only."))));
    }

    #[test]
    fn w52_home_reader_arriving_article_needs_same_painted_target_and_fresh_input() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        paint::set_reduced_motion_ctx(&ctx, true);
        let view = Rect::from_min_size(Pos2::ZERO, vec2(850.0, 650.0));
        let rail = NewsRail::calibrated(32.0, 420.0, 1.0);
        let mut ready = sample_home_model(HomeTab::WhatsNew);
        let live = w25_news_fixture(&mut ready);
        let id = news_card_id(Some(&live), &ready.news[0]);
        let expected = HomeAction::OpenNews(ready.news[0].app_id, ready.news[0].post_index);
        let mut loading = ready.clone();
        loading.news.clear();
        loading.news_loading = true;
        let mut draw = |bp: &mut BigPicture, model: &HomeModel, observation: HomeNewsLive, focused, press, fresh| {
            let mut action = None;
            ctx.data_mut(|d| d.insert_temp(home_news_live_id(), observation));
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(view), ..Default::default() }, |ui| {
                bp.focus.current = Some(focused);
                bp.focus.begin(ui, None, press);
                begin_home_open_frame(bp, ui, view, HomeTab::WhatsNew, Some((1, 1)), 1.5, false, fresh);
                (_, action) = draw_whats_new_panel(rail, bp, ui, 60.0, view, model, true, 1.5);
            });
            textures.finish(&mut out);
            action
        };
        let mut bp = BigPicture::default();
        bp.tab = crate::bigpicture::Tab::Home;
        let waiting = HomeNewsLive { pending: true, articles: vec![], ..live.clone() };
        assert_eq!(draw(&mut bp, &loading, waiting, id, true, true), None);
        assert_eq!(draw(&mut bp, &ready, live.clone(), id, true, true), None, "arrival has no previously painted target");
        assert_eq!(draw(&mut bp, &ready, live.clone(), id, true, false), None, "a held edge is not a fresh confirmation");
        assert_eq!(draw(&mut bp, &ready, live.clone(), id, false, false), None);
        assert_eq!(draw(&mut bp, &ready, live, id, true, true), Some(expected));
        ready.news[0].gid = "new-fixture-at-same-place".into();
        let new_live = w25_news_fixture(&mut ready);
        let new_id = news_card_id(Some(&new_live), &ready.news[0]);
        assert_ne!(new_id, id);
        assert_eq!(draw(&mut bp, &ready, new_live, new_id, true, true), None);
    }

    #[test]
    fn w52_home_friends_notice_follows_link_without_exposing_unavailable_activity() {
        let view = Rect::from_min_size(Pos2::ZERO, vec2(1440.0, 1250.0));
        for empty_recents in [false, true] {
            for online in [false, true] {
                let ctx = egui::Context::default();
                let mut textures = crate::test_textures::FrameTextures::default();
                ui::install_fonts(&ctx);
                let mut bp = BigPicture::default();
                bp.tab = crate::bigpicture::Tab::Home;
                let mut model = sample_home_model(HomeTab::Friends);
                model.friend_activity = HomeFriendActivity::Offline;
                model.friends[0].name = "withheld-home-friend".into();
                model.online_friends_count = 0;
                if empty_recents {
                    model.carousel.clear();
                }
                let friend_id = home_friend_row_id(&model.friends[0]);
                let mut out = ctx.run_ui(egui::RawInput {
                    screen_rect: Some(view), ..Default::default()
                }, |ui| {
                    bp.focus.current = Some(friend_id);
                    bp.focus.begin(ui, None, true);
                    let input = HomeDrawInput {
                        view, top: 0.0, scale: 1.0, now: 0.0, lb: false, rb: false, start: false,
                        glyph_family: GlyphFamily::Keyboard, reduced_motion: true, odin_recents: false,
                    };
                    let (_, action) = draw_inner_with_open_scope(
                        &mut bp, ui, input, &model, HomeBackdropStyle::Off, None, None,
                        None, &[], false, None, true, online, None, FavoriteRailView::default(), true, HomeRecsNotice::default(),
                    );
                    assert_eq!(action, None);
                    assert!(!bp.focus.exists(friend_id));
                });
                textures.finish(&mut out);
                let shapes = flatten_clipped_shapes(&out.shapes);
                let has_text = |expected: &str| shapes.iter().any(|shape|
                    matches!(shape, Shape::Text(text) if text.galley.job.text == expected));
                assert!(has_text(t!("Activity")));
                assert!(has_text(if online { t!("Unavailable") } else { t!("Offline") }));
                assert!(!has_text("withheld-home-friend"));
                assert!(!has_text(t!("Refresh")));
                if online {
                    assert!(!has_text(t!("Offline")));
                }
            }
        }
    }

    #[test]
    fn w52_home_reader_friend_status_and_scaled_date_keep_their_own_layout() {
        assert_eq!(friend_activity_notice(&HomeFriendActivity::Offline, false), Some(t!("Offline")));
        assert_eq!(friend_activity_notice(&HomeFriendActivity::Offline, true), Some(t!("Unavailable")));
        assert_eq!(friend_activity_notice(&HomeFriendActivity::Loading, true), Some(t!("Loading…")));
        assert_eq!(friend_activity_notice(&HomeFriendActivity::Unavailable, true), Some(t!("Could not load activity.")));
        assert_eq!(friend_activity_notice(&HomeFriendActivity::Ready(vec![]), true), Some(t!("No recent activity")));

        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        ui::install_fonts(&ctx);
        let row = HomeFriendActivityRow {
            focus_id: Id::unique("home-reader-scaled-fixture"),
            author: 17,
            date: "December 29".into(),
            name: "本地 Fixture".into(),
            action: String::new(),
            title: "无空格长标题ModernLongWord".repeat(12),
            body: String::new(),
            comments: None,
            likes: None,
            objects: vec![],
        };
        let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
            let meta = format!("{} · {}", row.date, row.name);
            for s in [1.25, 1.5] {
                let width = 170.0;
                let (height, lines) = home_activity_card_text(ui.painter(), &row, &meta, width, s);
                let [time, title] = lines.as_slice() else { panic!("separate date and title"); };
                assert_eq!(time.galley.text(), &meta);
                assert!(!time.galley.elided, "scaled date/author stays readable");
                assert!(time.galley.rows.len() <= 2 && title.galley.rows.len() <= 2);
                assert!(time.offset.y + time.galley.size().y < title.offset.y);
                assert!(title.offset.y + title.galley.size().y < height);
                assert!(time.offset.x * 2.0 + time.galley.size().x <= width + 1.0);
                assert!(title.offset.x * 2.0 + title.galley.size().x <= width + 1.0);
            }
        });
        textures.finish(&mut out);
    }

    #[test]
    fn w25_home_rail_pad_reveals_horizontal_edge_then_requires_fresh_a() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        paint::set_reduced_motion_ctx(&ctx, true);
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(600.0, 400.0));
        let row = Rect::from_min_size(pos2(100.0, 100.0), vec2(240.0, 80.0));
        let key = "fixture-w25-edge";
        let id = Id::unique("fixture-w25-card");
        let mut bp = BigPicture::default();
        bp.focus.current = Some(id);
        let mut draw = |bp: &mut BigPicture, a, clip| {
            let mut result = None;
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                ui.set_clip_rect(clip);
                bp.focus.begin(ui, None, a);
                let input = HomeRailInput::begin(bp, ui, key, row, screen, 480.0, 1.0, true);
                let rect = Rect::from_min_size(pos2(row.left() - input.scroll, row.top()), vec2(100.0, 80.0));
                let (hit, open) = input.item(bp, ui, id, rect, 0.0);
                result = Some((hit.response.is_some(), open, bp.focus.moved));
                input.finish(bp, ui, 480.0);
            });
            textures.finish(&mut out);
            result.unwrap()
        };
        for offset in [130.0, 100.0] {
            bp.scroller(key).pos = offset;
            bp.scroller(key).target = offset;
            bp.scroller("fixture-w25-other-rail").target = 35.0;
            assert_eq!(draw(&mut bp, true, screen), (false, false, false));
            assert_eq!(bp.scroller(key).target, 0.0);
            assert_eq!(bp.scroller("fixture-w25-other-rail").target, 35.0);
            assert_eq!(bp.focus.current, Some(id));
            assert_eq!(draw(&mut bp, false, screen), (true, false, false));
            assert_eq!(draw(&mut bp, true, screen), (true, true, false));
        }

        let inner_clip = Rect::from_min_max(pos2(200.0, 0.0), screen.max);
        assert_eq!(draw(&mut bp, true, inner_clip), (false, false, false), "parent clip wins at exact edge");
        let inner_overlap = Rect::from_min_max(pos2(199.0, 0.0), screen.max);
        assert_eq!(draw(&mut bp, true, inner_overlap), (true, true, false), "positive visible area after settling");

        bp.scroller(key).target = 50.0;
        assert_eq!(draw(&mut bp, true, screen), (false, false, false), "inertia is not activation");
        assert_eq!(draw(&mut bp, false, screen), (true, false, false));
        assert_eq!(draw(&mut bp, true, screen), (true, true, false));
    }

    #[test]
    fn w25_home_rail_touch_drops_drag_release_and_reordered_card_click() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        paint::set_reduced_motion_ctx(&ctx, true);
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(600.0, 400.0));
        let row = Rect::from_min_size(pos2(100.0, 100.0), vec2(240.0, 80.0));
        let key = "fixture-w25-touch";
        let a = Id::unique("fixture-w25-touch-a");
        let b = Id::unique("fixture-w25-touch-b");
        let mut bp = BigPicture::default();
        bp.focus.current = Some(a);
        let mut draw = |bp: &mut BigPicture, ids: [Id; 2], time, events, press| {
            let mut opened = None;
            let mut out = ctx.run_ui(egui::RawInput {
                screen_rect: Some(screen), time: Some(time), events, ..Default::default()
            }, |ui| {
                bp.focus.begin(ui, None, press);
                let input = HomeRailInput::begin(bp, ui, key, row, screen, 480.0, 1.0, true);
                for (i, id) in ids.into_iter().enumerate() {
                    let x = row.left() + i as f32 * 120.0 - input.scroll;
                    let rect = Rect::from_min_size(pos2(x, row.top()), vec2(100.0, 80.0));
                    if input.item(bp, ui, id, rect, 0.0).1 { opened = Some(id); }
                }
                input.finish(bp, ui, 480.0);
            });
            textures.finish(&mut out);
            opened
        };
        let p = pos2(150.0, 135.0);
        let q = pos2(115.0, 135.0);
        let button = |pos, pressed| {
            vec![egui::Event::PointerMoved(pos), egui::Event::PointerButton {
                pos, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE,
            }]
        };
        assert_eq!(draw(&mut bp, [a, b], 1.0, vec![], false), None);
        assert_eq!(draw(&mut bp, [a, b], 1.1, button(p, true), false), None);
        assert_eq!(draw(&mut bp, [b, a], 1.2, button(p, false), false), None);
        assert_eq!(draw(&mut bp, [b, a], 1.3, button(p, true), false), None);
        assert_eq!(draw(&mut bp, [b, a], 1.4, vec![egui::Event::PointerMoved(q)], true), None);
        assert_eq!(draw(&mut bp, [b, a], 1.5, button(q, false), false), None);
        assert!(bp.scroller(key).pos > 0.0, "drag still scrolls its original rail");
        assert_eq!(draw(&mut bp, [b, a], 1.6, vec![], false), None);
        assert_eq!(draw(&mut bp, [b, a], 1.7, button(q, true), false), None);
        assert_eq!(draw(&mut bp, [b, a], 1.8, button(q, false), false), Some(b));
        assert_eq!(draw(&mut bp, [b, a], 1.9, vec![], false), None);
    }

    #[test]
    fn w25_home_article_reorder_uses_focused_gid_and_never_opens_old_index() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        paint::set_reduced_motion_ctx(&ctx, true);
        let view = Rect::from_min_size(Pos2::ZERO, vec2(600.0, 500.0));
        let rail = NewsRail::calibrated(40.0, 260.0, 1.0);
        let mut model = sample_home_model(HomeTab::WhatsNew);
        let mut second = model.news[0].clone();
        second.post_index = 1;
        model.news.push(second);
        let live = w25_news_fixture(&mut model);
        let id = news_card_id(Some(&live), &model.news[0]);
        assert_ne!(id, news_card_id(Some(&live), &model.news[1]));
        ctx.data_mut(|d| d.insert_temp(home_news_live_id(), live));
        let mut bp = BigPicture::default();
        bp.focus.current = Some(id);
        bp.scroller("steam-home-news").pos = rail.card_w + rail.gap;
        bp.scroller("steam-home-news").target = rail.card_w + rail.gap;
        let mut draw = |bp: &mut BigPicture, model: &HomeModel, press| {
            let mut action = None;
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(view), ..Default::default() }, |ui| {
                bp.focus.begin(ui, None, press);
                begin_home_open_frame(bp, ui, view, HomeTab::WhatsNew, Some((1, 1)), 1.0, false, press);
                (_, action) = draw_whats_new_panel(rail, bp, ui, 60.0, view, model, true, 1.0);
            });
            textures.finish(&mut out);
            action
        };
        assert_eq!(draw(&mut bp, &model, true), None, "offscreen A only reveals");
        assert_eq!(bp.scroller("steam-home-news").target, 0.0);
        model.news.swap(0, 1);
        model.news[0].post_index = 0;
        model.news[1].post_index = 1;
        let live = w25_news_fixture(&mut model);
        assert_eq!(id, news_card_id(Some(&live), &model.news[1]));
        ctx.data_mut(|d| d.insert_temp(home_news_live_id(), live));
        assert_eq!(draw(&mut bp, &model, false), None, "no deferred first A");
        assert_eq!(draw(&mut bp, &model, true), None, "the reordered card is offscreen again");
        assert_eq!(draw(&mut bp, &model, false), None, "reveal does not leave an intent");
        assert_eq!(draw(&mut bp, &model, true), Some(HomeAction::OpenNews(model.news[1].app_id, 1)));
        assert_eq!(draw(&mut bp, &model, false), None, "one authorized press");
        model.news[1].gid = "unobserved-replacement".into();
        let current = home_news_live(&ctx);
        bp.focus.current = Some(news_card_id(current.as_ref(), &model.news[1]));
        assert_eq!(draw(&mut bp, &model, true), None, "a visible but unverified news row cannot open");
    }

    #[test]
    fn w09_news_drag_suppresses_the_release_and_moves_horizontal_rail() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let clip = Rect::from_min_size(pos2(0.0, 0.0), vec2(500.0, 350.0));
        let mut run = |events| {
            let mut out = (false, 0.0);
            let mut frame = ctx.run_ui(egui::RawInput { screen_rect: Some(clip), events, ..Default::default() }, |ui| {
                out = news_gesture(ui, "fixture", clip, 1.0);
            });
            textures.finish(&mut frame);
            out
        };
        let start = pos2(100.0, 100.0);
        let finish = pos2(60.0, 102.0);
        let button = |pos, pressed| egui::Event::PointerButton {
            pos, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE,
        };
        let first = run(vec![egui::Event::PointerMoved(start), button(start, true)]);
        assert!(!first.0);
        let moved = run(vec![egui::Event::PointerMoved(finish)]);
        assert!(moved.0 && moved.1 > 0.0);
        assert!(run(vec![button(finish, false)]).0);
        assert!(!run(vec![button(finish, true)]).0);
        assert!(!run(vec![button(finish, false)]).0);
    }

    #[test]
    fn w09_news_gid_focus_tracks_reorder_and_distinguishes_scope() {
        let card = HomeNewsCard { app_id: 42, post_index: 3, gid: "gid-a".into(), title: "Fixture".into(), summary: String::new(),
            source_label: "Real source".into(), date_label: String::new(), image_urls: Vec::new() };
        let mut live = HomeNewsLive { scope_valid: true, online: true, pending: false, failed: false,
            exhausted: false, owner: 1, login_epoch: 1, country: "us".into(), language: "english",
            articles: vec![(42, 3, "gid-a".into())], missing_return_origin: None };
        let first = news_card_id(Some(&live), &card);
        let mut reordered = card.clone();
        reordered.post_index = 0;
        live.articles = vec![(42, 0, "gid-a".into())];
        assert_eq!(first, news_card_id(Some(&live), &reordered));
        assert_eq!(verified_news_gid(&live, &reordered), Some("gid-a"));
        let mut stale = reordered.clone(); stale.gid = "different".into();
        assert_eq!(verified_news_gid(&live, &stale), None);
        live.articles.push((42, 0, "gid-a".into()));
        assert_eq!(verified_news_gid(&live, &reordered), None);
        live.articles.pop();
        let old_retry = home_news_retry_id(&live);
        live.online = false;
        assert_eq!(first, news_card_id(Some(&live), &reordered), "offline retains authenticated GID");
        live.online = true;
        live.login_epoch += 1;
        assert_ne!(first, news_card_id(Some(&live), &reordered), "same owner, new login");
        assert_ne!(old_retry, home_news_retry_id(&live));
        live.login_epoch -= 1;
        live.owner = 2;
        assert_ne!(first, news_card_id(Some(&live), &reordered));
        live.scope_valid = false;
        assert_eq!(news_card_id(Some(&live), &reordered), Id::unique(("bp-news", 42_u32, 0_usize)));
    }

    #[test]
    fn m35s_home_duplicate_source_real_tail_preserves_focus_scroll_and_retires() {
        use crate::builtin::library::whats_new::{merge_selected_events_preferred, PreferredNewsSource};
        use std::sync::Arc;
        use store::events::{GameEvent, EventKind};
        let event = |gid: &str, time| GameEvent {
            gid: gid.into(), title: gid.into(), kind: EventKind::Update, time,
            capsule: None, header: None, body: Vec::new(), summary: String::new(),
            votes_up: 0, comments: 0,
        };
        let now = 1000;
        let shared = event("synthetic-g", 100);
        for lang in [i18n::Lang::English, i18n::Lang::SimplifiedChinese] {
            crate::builtin::with_language(lang, || {
                let ctx = egui::Context::default();
                ctx.options_mut(|o| o.max_passes = 1.try_into().unwrap());
                ui::install_fonts(&ctx);
                paint::set_reduced_motion_ctx(&ctx, true);
                let mut textures = crate::test_textures::FrameTextures::default();
                let view = Rect::from_min_size(Pos2::ZERO, vec2(800.0, 740.0));
                let rail = NewsRail::calibrated(40.0, 390.0, 1.5);
                let clip = Rect::from_min_max(pos2(40.0, 32.0), pos2(430.0, 700.0));
                let mut bp = Box::new(BigPicture::default());
                bp.tab = crate::bigpicture::Tab::Home;
                bp.page_focus_epoch = 20;
                let mut model = sample_home_model(HomeTab::WhatsNew);
                model.news.clear();
                let b = Arc::new(vec![event("b-first", 400), shared.clone()]);
                let c = Arc::new(vec![event("c-first", 500)]);
                let a = Arc::new(vec![shared.clone()]);
                let language = lang.steam_name();
                let mut preferred: Option<PreferredNewsSource> = None;
                let mut old_id = None;
                let mut tail_scroll = None;
                let mut changed = shared.clone();
                changed.summary = "Different synthetic body".into();
                let changed = Arc::new(vec![changed]);
                for stage in 0..5 {
                    let mut batches = vec![(30, language, c.clone()), (20, language, b.clone())];
                    if stage > 0 {
                        batches.insert(0, (10, language, if stage == 4 { changed.clone() } else { a.clone() }));
                    }
                    let posts = merge_selected_events_preferred(&batches, language, now, 3, 10000,
                        false, preferred.as_ref());
                    model.news = posts.iter().map(|(app, index, event)| HomeNewsCard {
                        app_id: *app, post_index: *index, gid: event.gid.clone(), title: event.title.clone(),
                        summary: event.summary.clone(), source_label: format!("Synthetic {app}"),
                        date_label: String::new(), image_urls: Vec::new(),
                    }).collect();
                    let live = HomeNewsLive {
                        scope_valid: true, online: true, pending: stage == 0, failed: false,
                        exhausted: false, owner: 7, login_epoch: 11, country: "us".into(), language,
                        articles: posts.iter().map(|(app, index, event)| (*app, *index, event.gid.clone())).collect(),
                        missing_return_origin: None,
                    };
                    assert_eq!(posts.iter().filter(|(_, _, event)| event.gid == "synthetic-g").count(), 1);
                    let tail = model.news.iter().find(|card| card.gid == "synthetic-g").unwrap();
                    let id = news_card_id(Some(&live), tail);
                    if stage == 0 {
                        old_id = Some(id);
                        bp.focus.current = Some(id);
                        let max = (model.news.len() as f32 * (rail.card_w + rail.gap) - rail.gap - rail.width).max(0.0);
                        bp.scroller("steam-home-news").pos = max;
                        bp.scroller("steam-home-news").target = max;
                    }
                    ctx.data_mut(|d| d.insert_temp(home_news_live_id(), live.clone()));
                    let _ = take_presented_home_news_source(&ctx);
                    let mut action = None;
                    let mut out = ctx.run_ui(egui::RawInput {
                        screen_rect: Some(view), focused: true, ..Default::default()
                    }, |ui| {
                        bp.focus.begin(ui, None, stage == 4);
                        sync_news_focus(&mut bp, ui.ctx(), &model, Some(&live));
                        begin_home_open_frame(&bp, ui, view, HomeTab::WhatsNew, Some((7, 1)), 1.5, false, stage == 4);
                        (_, action) = draw_whats_new_panel(rail, &mut bp, ui, 60.0, clip, &model, true, 1.5);
                    });
                    textures.finish(&mut out);
                    assert!(action.is_none(), "no confirm retargeting to replacement source");
                    if stage < 4 {
                        assert_eq!(tail.app_id, 20);
                        assert_eq!(Some(id), old_id);
                        assert_eq!(bp.focus.current, Some(id));
                        let scroll = bp.scroller("steam-home-news").pos;
                        if stage == 0 { tail_scroll = Some(scroll); }
                        assert!((scroll - tail_scroll.unwrap()).abs() <= 0.1);
                        let painted = take_presented_home_news_source(&ctx).expect("real focused tail visible");
                        assert_eq!((painted.app, painted.gid.as_str()), (20, "synthetic-g"));
                        let (_, _, row) = posts.iter().find(|(app, index, event)|
                            *app == painted.app && *index == painted.index && event.gid == painted.gid).unwrap();
                        preferred = Some(PreferredNewsSource { app_id: painted.app, event: row.clone() });
                    } else {
                        assert_eq!(tail.app_id, 10);
                        assert_ne!(Some(id), old_id);
                        assert_eq!(bp.focus.current, Some(HomeTab::WhatsNew.id()));
                        assert!(!bp.focus.take_press());
                        assert!(take_presented_home_news_source(&ctx).is_none());
                    }
                }
            });
        }
    }

    #[test]
    fn w51_news_retired_login_card_and_retry_cannot_retarget_pending_confirm() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let mut model = sample_home_model(HomeTab::WhatsNew);
        let mut live = w25_news_fixture(&mut model);
        let mut bp = BigPicture::default();
        let card = news_card_id(Some(&live), &model.news[0]);
        bp.focus.current = Some(card);
        sync_news_focus(&mut bp, &ctx, &model, Some(&live));
        live.login_epoch += 1;
        let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
            bp.focus.begin(ui, None, true);
            assert!(bp.focus.controller_press_on(card));
            sync_news_focus(&mut bp, &ctx, &model, Some(&live));
            assert_eq!(bp.focus.current, Some(HomeTab::WhatsNew.id()));
            assert!(!bp.focus.take_press(), "retired card's confirm must not retarget");
        });
        textures.finish(&mut out);

        model.news.clear();
        live.failed = true;
        live.exhausted = true;
        let retry = home_news_retry_id(&live);
        bp.focus.current = Some(retry);
        sync_news_focus(&mut bp, &ctx, &model, Some(&live));
        ctx.data_mut(|d| d.insert_temp(home_news_live_id(), live.clone()));
        assert!(observed_news_focus(&ctx, &model, retry));
        live.login_epoch += 1;
        ctx.data_mut(|d| d.insert_temp(home_news_live_id(), live.clone()));
        assert!(!observed_news_focus(&ctx, &model, retry));
        let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
            bp.focus.begin(ui, None, true);
            assert!(bp.focus.controller_press_on(retry));
            sync_news_focus(&mut bp, &ctx, &model, Some(&live));
            assert_eq!(bp.focus.current, Some(HomeTab::WhatsNew.id()));
            assert!(!bp.focus.take_press(), "retired retry's confirm must not retarget");
        });
        textures.finish(&mut out);

        let current_retry = home_news_retry_id(&live);
        assert!(observed_news_focus(&ctx, &model, current_retry));
        live.failed = false;
        ctx.data_mut(|d| d.insert_temp(home_news_live_id(), live));
        assert!(!observed_news_focus(&ctx, &model, current_retry));
    }

    #[test]
    fn w52_news_scratch_reuses_capacity_through_hidden_and_loading_passes() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let mut bp = BigPicture::default();
        let mut model = sample_home_model(HomeTab::WhatsNew);
        let mut other = model.news[0].clone();
        other.post_index += 1;
        model.news.push(other);
        let mut live = w25_news_fixture(&mut model);
        live.failed = true;
        live.exhausted = true;
        let a = news_card_id(Some(&live), &model.news[0]);
        let b = news_card_id(Some(&live), &model.news[1]);
        let retry = home_news_retry_id(&live);
        assert_ne!(a, b);

        let snapshot = |expected: &[Id]| {
            ctx.data_mut(|data| {
                let ids = data.get_temp_mut_or_insert_with(
                    home_news_visible_ids_key(), Vec::<Id>::new,
                );
                assert_eq!(ids.as_slice(), expected);
                (ids.as_ptr(), ids.capacity())
            })
        };

        sync_news_focus(&mut bp, &ctx, &model, Some(&live));
        let storage = snapshot(&[a, b, retry]);
        assert!(storage.1 >= 3);
        for _ in 0..8 {
            sync_news_focus(&mut bp, &ctx, &model, Some(&live));
            assert_eq!(snapshot(&[a, b, retry]), storage);
        }

        let mut hidden = model.clone();
        hidden.show_whats_new = false;
        sync_news_focus(&mut bp, &ctx, &hidden, Some(&live));
        assert_eq!(snapshot(&[]), storage);

        let mut loading = model.clone();
        loading.news.clear();
        loading.news_loading = true;
        let pending = HomeNewsLive {
            pending: true, failed: false, exhausted: false, articles: Vec::new(), ..live.clone()
        };
        sync_news_focus(&mut bp, &ctx, &loading, Some(&pending));
        assert_eq!(snapshot(&[]), storage);

        sync_news_focus(&mut bp, &ctx, &model, Some(&live));
        assert_eq!(snapshot(&[a, b, retry]), storage);
        model.news.swap(0, 1);
        bp.focus.current = Some(a);
        let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
            bp.focus.begin(ui, None, true);
            assert!(bp.focus.controller_press_on(a));
            sync_news_focus(&mut bp, &ctx, &model, Some(&live));
            assert_eq!(snapshot(&[b, a, retry]), storage);
            assert_eq!(bp.focus.current, Some(a), "reordering retains the same GID focus");
            assert!(bp.focus.controller_press_on(a), "unchanged ownership retains the edge");
        });
        textures.finish(&mut out);
    }

    #[test]
    fn w52_news_scratch_same_count_replacement_drops_the_stale_press() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let mut bp = BigPicture::default();
        let mut model = sample_home_model(HomeTab::WhatsNew);
        let live = w25_news_fixture(&mut model);
        let old = news_card_id(Some(&live), &model.news[0]);
        bp.focus.current = Some(old);
        sync_news_focus(&mut bp, &ctx, &model, Some(&live));

        model.news[0].gid = "new-fixture-same-ordinal".into();
        let live = w25_news_fixture(&mut model);
        let replacement = news_card_id(Some(&live), &model.news[0]);
        assert_ne!(old, replacement);
        let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
            bp.focus.begin(ui, None, true);
            assert!(bp.focus.controller_press_on(old));
            sync_news_focus(&mut bp, &ctx, &model, Some(&live));
            assert_eq!(bp.focus.current, Some(HomeTab::WhatsNew.id()));
            assert!(!bp.focus.by_pointer);
            assert!(bp.focus.moved);
            assert!(!bp.focus.take_press(), "old edge must not confirm a replacement");
            let ids = ctx.data(|data| data.get_temp::<Vec<Id>>(home_news_visible_ids_key()));
            assert_eq!(ids.as_deref(), Some([replacement].as_slice()));
        });
        textures.finish(&mut out);
    }

    #[test]
    fn w52_news_scratch_only_retires_owned_focus_from_the_active_news_tab() {
        for tab in [HomeTab::WhatsNew, HomeTab::Friends] {
            for was_member in [false, true] {
                let ctx = egui::Context::default();
                let mut textures = crate::test_textures::FrameTextures::default();
                let mut bp = BigPicture::default();
                let mut model = sample_home_model(HomeTab::WhatsNew);
                let live = w25_news_fixture(&mut model);
                let focus = if was_member {
                    news_card_id(Some(&live), &model.news[0])
                } else {
                    Id::unique("unrelated-home-fixture")
                };
                bp.focus.current = Some(focus);
                sync_news_focus(&mut bp, &ctx, &model, Some(&live));

                model.active_tab = tab;
                model.news.clear();
                let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
                    bp.focus.begin(ui, None, true);
                    assert!(bp.focus.controller_press_on(focus));
                    sync_news_focus(&mut bp, &ctx, &model, Some(&live));
                    let retire = tab == HomeTab::WhatsNew && was_member;
                    let expected = if retire { HomeTab::WhatsNew.id() } else { focus };
                    assert_eq!(bp.focus.current, Some(expected));
                    assert_eq!(bp.focus.take_press(), !retire);
                });
                textures.finish(&mut out);
            }
        }
    }

    #[test]
    fn w32_news_focus_fits_first_and_last_visible_card_without_faking_a_scrolled_edge() {
        for (physical, density) in [(vec2(1280.0, 720.0), 1.0), (vec2(1920.0, 1080.0), 1.5),
                                    (vec2(1366.0, 768.0), 1.25)] {
            let screen = Rect::from_min_size(pos2(3.0, 7.0), physical / density);
            let clip = screen.shrink2(vec2(17.0, 43.0));
            let size = vec2(240.0, 112.0);
            for origin in [clip.min, clip.max - size] {
                let card = Rect::from_min_size(origin, size);
                let ring = news_focus_bounds(card, card.expand(5.5), clip);
                assert!(clip.contains_rect(ring) && ring.contains_rect(card) && ring != card);
            }
            let partly = Rect::from_min_size(clip.min - vec2(4.0, 0.0), size);
            assert_eq!(news_focus_bounds(partly, partly.expand(5.5), clip), partly.expand(5.5));
        }
    }

    #[test]
    fn w29_home_back_keeps_carousel_focus_for_both_skins() {
        use crate::bigpicture::{Tab, steam_skin_switch::ActiveSkin};
        for skin in ActiveSkin::ALL {
            let mut bp = BigPicture::default();
            bp.skin.set_skin(skin);
            bp.tab = Tab::Home;
            bp.stack.clear();
            let card = Id::unique("w29-running-recent");
            bp.focus.current = Some(card);
            bp.scroller("steam-home-carousel").pos = 64.0;
            assert_eq!(bp.consume_steam_home_back(), skin.is_steam_game_mode());
            assert_eq!(bp.focus.current, Some(card));
            assert_eq!(bp.scroller("steam-home-carousel").pos, 64.0);
        }
    }

    #[test]
    fn w29_running_caption_precedes_social_text_without_inventing_status() {
        let social = "正在玩此游戏的好友".repeat(12);
        assert!(carousel_social_caption(true, "运行中", &social).starts_with("运行中 · "));
        assert!(carousel_social_caption(false, "已安装", &social).ends_with(" · 已安装"));
        assert!(!carousel_social_caption(true, "", &social).contains('·'));
    }

    #[test]
    fn scrolled_calibrated_home_keeps_both_rows_of_transfer_ink_inside_the_gutter() {
        use crate::builtin::library::MainAction;

        let ctx = egui::Context::default();
        ui::install_fonts(&ctx);
        let mut textures = crate::test_textures::FrameTextures::default();
        let mut model = sample_home_model(HomeTab::WhatsNew);
        let card = &mut model.carousel[0];
        card.title = "Synthetic transfer title with long caption".into();
        card.friends_playing = 12;
        card.running = false;
        card.soundtrack = false;
        card.action = Some(MainAction::Busy { fraction: 0.5, verifying: false, paused: false });

        for size in [vec2(1920., 1080.), vec2(1280., 720.)] {
            let screen = Rect::from_min_size(Pos2::ZERO, size);
            let view = Rect::from_min_max(pos2(0., 60.), screen.max - vec2(0., 60.));
            let css = home_calibrated_css_unit(screen, view, 1.42, 1., 100).unwrap();
            let top = view.top() - 8. * 1.42;
            assert!(show_recents_heading(true, true, view.top() - top));
            let layout = compute_home_carousel_layout_calibrated(screen, view, top, 12, 196. * 1.42, css);
            let rect = layout.cards[1].rect;
            let band = layout.label_band_rect;
            for status in ["Downloading", "Downloading 50%", "下载中 50%"] {
                card.status_label = status.to_owned();
                for style in [HomeCaptionStyle::OdinCalibrated, HomeCaptionStyle::OdinCalibratedPortrait(rect)] {
                    let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                        ui.set_clip_rect(view);
                        paint_focused_carousel_label(ui.painter(), band, rect, card, 1., css, style);
                    });
                    textures.finish(&mut out);
                    let row = |prefix: &str| {
                        out.shapes.iter().find_map(|item| {
                            let Shape::Text(text) = &item.shape else { return None };
                            let glyphs: String = text.galley.rows.iter()
                                .flat_map(|r| r.row.glyphs.iter().map(|g| g.chr)).collect();
                            if !glyphs.starts_with(prefix) { return None; }
                            let ink = text.visual_bounding_rect();
                            let clip = item.clip_rect;
                            assert!(ink.is_positive() && text.fallback_color.a() != 0);
                            assert!(view.intersect(band).contains_rect(clip) && clip.contains_rect(ink),
                                "clipped {glyphs} at {size:?} ink={ink:?} clip={clip:?}");
                            Some((clip, ink))
                        }).expect("visible shaped caption row")
                    };
                    let (title_clip, title) = row("Synthetic transfer");
                    let (status_clip, meta) = row(status);
                    assert_eq!(title_clip, status_clip);
                    assert!(rect.bottom() <= title.top() && title.bottom() <= meta.top());
                }
            }
        }
    }

    #[test]
    fn w53_busy_recent_caption_keeps_current_glyphs_before_long_social_text() {
        use crate::builtin::library::MainAction;
        for lang in [i18n::Lang::English,i18n::Lang::SimplifiedChinese] {
            crate::builtin::with_language(lang,||{
                let ctx=egui::Context::default();
                let mut textures=crate::test_textures::FrameTextures::default();
                ui::install_fonts(&ctx);
                let screen=Rect::from_min_size(Pos2::ZERO,vec2(1280.,720.));
                for s in [1.,1.42,1.5] {
                    let band=Rect::from_min_size(pos2(24.,500.),vec2(255.,110.));
                    let rect=Rect::from_min_max(pos2(24.,120.),pos2(240.,500.));
                    for style in [HomeCaptionStyle::OdinCalibratedPortrait(rect),HomeCaptionStyle::Legacy] {
                        let mut model=sample_home_model(HomeTab::WhatsNew);
                        let card=&mut model.carousel[0];
                        card.running=false;
                        card.soundtrack=false;
                        card.friends_playing=123456;
                        let friends=t!("Friends playing right now: {n}",n=card.friends_playing);
                        for (action,status,first) in [
                            (Some(MainAction::Busy{fraction:0.99,verifying:false,paused:false}),
                                format!("{} 99%",t!("Downloading")),true),
                            (Some(MainAction::Busy{fraction:0.25,verifying:false,paused:true}),
                                format!("{} 25%",t!("Paused")),true),
                            (Some(MainAction::Play),t!("Installed").to_owned(),false),
                        ] {
                            card.action=action;card.status_label=status.clone();
                            let mut out=ctx.run_ui(egui::RawInput{screen_rect:Some(screen),..Default::default()},|ui|
                                paint_focused_carousel_label(ui.painter(),band,rect,card,1.,s,style));
                            textures.finish(&mut out);
                            let expected=carousel_social_caption(first,&status,&friends);
                            let (text,clip)=out.shapes.iter().find_map(|item|match &item.shape{
                                Shape::Text(t) if t.galley.job.text==expected=>Some((t,item.clip_rect)),_=>None,
                            }).expect("actual focused caption uses typed action priority");
                            assert!(clip.top()>=band.top() && clip.bottom()<=band.bottom());
                            let glyphs:String=text.galley.rows.iter().flat_map(|r|r.row.glyphs.iter().map(|g|g.chr)).collect();
                            if first {
                                assert!(expected.starts_with(&status));
                                assert!(glyphs.contains(&status),"current transfer must fit before elided social tail");
                                assert!(clip.expand(1.).contains_rect(text.visual_bounding_rect()));
                            } else {
                                assert!(expected.ends_with(&status),"ordinary installed social order is unchanged");
                            }
                        }
                    }
                }
            });
        }
    }
    fn collect_shapes<'a>(shape: &'a Shape, out: &mut Vec<&'a Shape>) {
        if let Shape::Vec(children) = shape {
            for child in children {
                collect_shapes(child, out);
            }
        } else {
            out.push(shape);
        }
    }

    fn flatten_clipped_shapes(shapes: &[egui::epaint::ClippedShape]) -> Vec<Shape> {
        let mut flat = Vec::new();
        for clipped in shapes {
            collect_shapes(&clipped.shape, &mut flat);
        }
        flat.into_iter().cloned().collect()
    }

    #[test]
    fn re6_home_tabs_resolve_exact_valve_labels_in_five_languages() {
        use i18n::Lang::*;
        for (lang, expected) in [
            (English, ["What's New", "Friends", "Recommended"]),
            (SimplifiedChinese, ["新情报速递", "好友", "推荐"]),
            (Russian, ["Что нового", "Друзья", "Рекомендации"]),
            (French, ["Nouveautés", "Contacts", "Recommandations"]),
            (Spanish, ["Novedades", "Amigos", "Recomendados"]),
        ] {
            crate::builtin::with_language(lang, || {
                let actual = HomeTab::ALL.map(HomeTab::label);
                assert_eq!(actual.each_ref().map(String::as_str), expected);
            });
        }
    }

    pub(super) fn sample_home_model(active_tab: HomeTab) -> HomeModel {
        HomeModel {
            installed_ready: true,
            carousel: vec![
                HomeCarouselCard {
                    app_id: 1091500,
                    focus_id: recent_game_focus_id(1091500),
                    title: "Cyberpunk 2077".into(),
                    status_label: "Played today".into(),
                    action: Some(crate::builtin::library::MainAction::Running),
                    recent_minutes: None,
                    installed: true,
                    running: true,
                    soundtrack: false,
                    options_available: true,
                    friends_playing: 2,
                },
                HomeCarouselCard {
                    app_id: 1145360,
                    focus_id: recent_game_focus_id(1145360),
                    title: "Hades".into(),
                    status_label: "2 days ago".into(),
                    action: Some(crate::builtin::library::MainAction::Play),
                    recent_minutes: None,
                    installed: true,
                    running: false,
                    soundtrack: false,
                    options_available: true,
                    friends_playing: 0,
                },
                HomeCarouselCard {
                    app_id: 367520,
                    focus_id: recent_game_focus_id(367520),
                    title: "Hollow Knight OST".into(),
                    status_label: "Soundtrack ready".into(),
                    action: Some(crate::builtin::library::MainAction::StorePage),
                    recent_minutes: None,
                    installed: true,
                    running: false,
                    soundtrack: true,
                    options_available: false,
                    friends_playing: 0,
                },
            ],
            active_tab,
            store_scope: None,
            store_unconfirmed: false,
            show_whats_new: true,
            news_loading: false,
            updates: Vec::new(),
            popular: Vec::new(),
            specials: HomeSpecials::Inactive,
            news: vec![HomeNewsCard {
                app_id: 1091500,
                post_index: 0,
                gid: String::new(),
                title: "Patch 2.2 Notes".into(),
                summary: "Live event summary".into(),
                source_label: "Update Bulletin".into(),
                date_label: "Today".into(),
                image_urls: Vec::new(),
            }],
            online_friends_count: 3,
            friend_owner: None,
            friend_favorites: Vec::new(),
            friend_activity: HomeFriendActivity::Inactive,
            friends: vec![HomeFriendCard {
                steam_id: 76561198000000001,
                name: "Alex".into(),
                status_text: "Playing Hades".into(),
                game_app_id: Some(1145360),
                owns_game: true,
                avatar_hash: None,
                in_game: true,
            }],
            recommended: vec![HomeRecommendedCard {
                app_id: 1245620,
                title: "Elden Ring".into(),
                subtitle: "Play next".into(),
                update_size: None,
                owned_play_next: true,
            }],
        }
    }

    #[test]
    fn store_scope_changes_retire_only_exact_recommendation_targets() {
        let mut model = sample_home_model(HomeTab::Recommended);
        let card = |id, owned| HomeRecommendedCard {
            app_id: id, title: String::new(), subtitle: String::new(),
            update_size: None, owned_play_next: owned,
        };
        model.recommended = vec![card(42, true), card(73, false), card(11, false)];
        let owned = Id::unique(("bp-steam-home-rec", 42_u32, true));
        let removed = Id::unique(("bp-steam-home-rec", 73_u32, false));
        let kept = Id::unique(("bp-steam-home-rec", 11_u32, false));
        let mut updated = model.clone();
        updated.recommended.remove(1);
        assert!(!model.store_recommendation_focus(owned));
        assert!(model.store_recommendation_focus(removed));
        assert!(!updated.store_recommendation_focus(removed));
        assert!(updated.store_recommendation_focus(kept));
        assert!(!model.same_store_recommendation_order(&updated));
        assert!(!updated.has_store_recommendation(11, true));
        assert!(updated.has_store_recommendation(11, false));

        // A library-installed friend recommendation still belongs to the
        // Popular rail, unlike the independent local Play Next row.
        updated.active_tab = HomeTab::WhatsNew;
        updated.popular = vec![card(42, true)];
        assert!(updated.has_store_recommendation(42, true));
        assert!(updated.store_recommendation_focus(Id::unique((NEWS_POPULAR, 42_u32))));
        assert!(!updated.store_recommendation_focus(owned));
    }

    #[test]
    fn w50_home_store_scope_keeps_connection_market_and_selection_revision_distinct() {
        let old = HomeStoreScope { owner: 7, login: 1, language: "english", platform_mask: 1,
            connection_attempt: Some(2), market: Some("us".into()), platform_revision: 3 };
        let same_mask_new = HomeStoreScope { platform_revision: 5, ..old.clone() };
        // Returning to the same mask is not permission to replay an old press.
        assert!(old.same_viewer(&same_mask_new));
        assert_ne!(old, same_mask_new);
        let reconnect = HomeStoreScope { connection_attempt: Some(4), ..old.clone() };
        let market = HomeStoreScope { market: Some("de".into()), ..old.clone() };
        let unknown = HomeStoreScope { market: None, platform_mask: 0, ..old.clone() };
        assert!(!old.same_viewer(&reconnect));
        assert!(!old.same_viewer(&market));
        assert!(!old.same_viewer(&unknown));
        assert_ne!(old, reconnect);
        assert_ne!(old, market);
        assert_ne!(old, unknown);
    }

    #[test]
    fn carousel_first_card_is_460_215_remaining_are_2_3_with_12px_gap_and_go_to_library_tail() {
        for (vp, scale) in [
            (Rect::from_min_size(pos2(0.0, 40.0), vec2(1280.0, 640.0)), 1.0_f32),
            (Rect::from_min_size(pos2(0.0, 60.0), vec2(1920.0, 960.0)), 1.5_f32),
        ] {
            let game_count = 4;
            let layout = compute_home_carousel_layout(vp, vp.top(), game_count, 0.0, scale);

            // 4 games + 1 tail GoToLibrary tile.
            assert_eq!(layout.cards.len(), game_count + 1);

            // Card 0: strictly 460:215 featured wide capsule.
            let c0 = layout.cards[0];
            assert!(c0.is_featured_wide);
            assert!(!c0.is_go_to_library);
            let ratio0 = c0.rect.width() / c0.rect.height();
            assert!(
                (ratio0 - SpMetrics::HOME_FEATURED_ASPECT).abs() < 1e-4,
                "card 0 ratio {ratio0} must equal 460/215 ({})",
                SpMetrics::HOME_FEATURED_ASPECT
            );

            // Cards 1..game_count: strictly 2:3 vertical portrait capsules.
            for card in &layout.cards[1..game_count] {
                assert!(!card.is_featured_wide);
                assert!(!card.is_go_to_library);
                let ratio = card.rect.width() / card.rect.height();
                assert!(
                    (ratio - SpMetrics::CAPSULE_PORTRAIT_ASPECT).abs() < 1e-4,
                    "card {} ratio {ratio} must equal 2:3 ({})",
                    card.index,
                    SpMetrics::CAPSULE_PORTRAIT_ASPECT
                );
                assert!(
                    (card.rect.height() - c0.rect.height()).abs() < 1e-4,
                    "all carousel cards must share identical height"
                );
            }

            // Tail GoToLibrary card: strictly 2:3 at index == game_count.
            let tail = *layout.cards.last().expect("tail card");
            assert_eq!(tail.index, game_count);
            assert!(tail.is_go_to_library);
            assert!(!tail.is_featured_wide);
            let tail_ratio = tail.rect.width() / tail.rect.height();
            assert!(
                (tail_ratio - SpMetrics::CAPSULE_PORTRAIT_ASPECT).abs() < 1e-4,
                "GoToLibrary tile ratio {tail_ratio} must equal 2:3"
            );

            // Uniform 12px * scale gap between every adjacent pair of cards.
            let expected_gap = SpMetrics::CAROUSEL_CARD_GAP * scale;
            for pair in layout.cards.windows(2) {
                let actual_gap = pair[1].rect.left() - pair[0].rect.right();
                assert!(
                    (actual_gap - expected_gap).abs() < 1e-3,
                    "expected uniform {expected_gap}px gap, got {actual_gap}px"
                );
            }

            // `.FeaturedSeparator` strictly between card 0 and card 1, 2px * scale wide.
            let sep = layout
                .featured_separator
                .expect(".FeaturedSeparator must exist between card 0 and card 1");
            assert!((sep.width() - FEATURED_SEPARATOR_WIDTH_PX * scale).abs() < 1e-3);
            assert!(sep.left() >= layout.cards[0].rect.right() - 1e-3);
            assert!(sep.right() <= layout.cards[1].rect.left() + 1e-3);

            // Reserved `52px * scale` `.CarouselGameLabelWrapper` immediately beneath `strip_rect`.
            assert!((layout.label_band_rect.top() - layout.strip_rect.bottom()).abs() < 1e-3);
            assert!(
                (layout.label_band_rect.height() - SpMetrics::CAROUSEL_LABEL_HEIGHT * scale).abs()
                    < 1e-3
            );
            assert!(layout.content_width > c0.rect.width());
        }

        // Empty game_count yields empty cards, no separator, zero content_width; NaN inputs stay finite.
        let empty = compute_home_carousel_layout(
            Rect::from_min_size(pos2(f32::NAN, 0.0), vec2(f32::INFINITY, 720.0)),
            f32::NAN,
            0,
            f32::NAN,
            f32::NAN,
        );
        assert!(empty.cards.is_empty());
        assert!(empty.featured_separator.is_none());
        assert_eq!(empty.content_width, 0.0);
        assert!(primitives::rect_is_finite(empty.label_band_rect));
    }



    #[test]
    fn w21_recents_honors_real_ui_contrast_and_short_circuits_other_routes() {
        let view = Rect::from_min_size(pos2(5.0, 12.0), vec2(768.0, 384.0));
        let real_contrast_reads = std::cell::Cell::new(0);
        let ui_contrast = || {
            real_contrast_reads.set(real_contrast_reads.get() + 1);
            true
        };
        assert!(!gamepad_recents_enabled(view, 2.5, true, true, true, ui_contrast));
        assert!(!gamepad_recents_enabled(view, 2.5, false, true, false, ui_contrast));
        assert!(!gamepad_recents_enabled(view, 2.5, true, false, false, ui_contrast));
        assert_eq!(real_contrast_reads.get(), 0);
        assert!(!gamepad_recents_enabled(view, 2.5, true, true, false, ui_contrast));
        assert_eq!(real_contrast_reads.get(), 1);
        assert!(gamepad_recents_enabled(view, 2.5, true, true, false, || false));
    }

    #[test]
    fn home_hero_uri_uses_bounded_physical_size_without_cropping_or_blur() {
        let url = "https://fixture.invalid/42/library_hero.jpg?lang=zh-CN";
        let handheld = vec2(768.0, 512.0);
        for (size, density, width, height) in [
            (handheld, 1.0, 768, 512),
            (handheld, 2.0, 1536, 1024),
            (vec2(1920.0, 1080.0), 1.0, 2048, 1536),
            (vec2(3840.0, 2160.0), 2.0, 2048, 1536),
            (handheld, f32::NAN, 768, 512),
        ] {
            let uri = home_hero_uri(url, size, density);
            assert_eq!(w::parse_sized(&uri), Some((url, false, width, height)));
        }
        let local = "file:///fixture/42/library_hero.png";
        assert_eq!(home_hero_uri(local, handheld, 2.0), local);
    }

    fn home_draw_fixture_hero_uri(url: &str, view: Rect, screen: Rect) -> String {
        let height = home_big_art_stage_height(screen.height(), 1.5);
        home_hero_uri(url, vec2(view.width(), height), 1.0)
    }

    #[test]
    fn home_big_art_stage_uses_full_viewport_not_footer_or_image_height() {
        assert!((home_big_art_stage_height(1080.0, 1.5) - 1009.0).abs() < 0.001);
        assert!((home_big_art_stage_height(760.0, 1.5) - 689.0).abs() < 0.001);
        assert_eq!(home_big_art_stage_height(30.0, 1.5), 0.0);
        assert_eq!(home_big_art_stage_height(f32::NAN, 1.5), 0.0);
    }

    #[test]
    fn home_real_hero_mask_keeps_css_stops_and_global_uv_under_clipping() {
        let hero = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1000.0));
        let texture = egui::load::SizedTexture { id: egui::TextureId::Managed(42), size: vec2(1920.0, 620.0) };
        let whole = home_hero_mesh(texture, hero, hero).unwrap();
        // Both nested CSS masks are applied, so e.g. .85 becomes .85²
        // and the middle of the last ramp is .5² rather than .5.
        for (y, alpha) in [(0.0, 184), (250.0, 255), (800.0, 255), (900.0, 64), (1000.0, 0)] {
            assert!(whole.vertices.iter().any(|v| (v.pos.y - y).abs() < 0.01 && v.color.a() == alpha));
        }
        let mut rows: Vec<_> = whole.vertices.iter().filter(|v| v.pos.x == hero.left())
            .map(|v| (v.pos.y, f32::from(v.color.a()))).collect();
        rows.sort_by(|a, b| a.0.total_cmp(&b.0));
        rows.dedup_by(|a, b| a.0 == b.0);
        assert_eq!(rows.len(), 2 * HOME_HERO_RAMP_SEGMENTS + 2);
        for pair in rows.windows(2) {
            let y = (pair[0].0 + pair[1].0) * 0.5 / hero.height();
            let alpha = if y < 0.25 { 0.85 + 0.15 * y / 0.25 }
                else if y <= 0.8 { 1.0 } else { (1.0 - y) / 0.2 };
            let interpolated = (pair[0].1 + pair[1].1) * 0.5;
            assert!((interpolated - alpha * alpha * 255.0).abs() <= 1.0);
        }
        let clip = Rect::from_min_max(pos2(100.0, 900.0), pos2(1820.0, 990.0));
        let cropped = home_hero_mesh(texture, hero, clip).unwrap();
        assert!(cropped.vertices.iter().all(|v| clip.contains(v.pos)));
        assert!(cropped.vertices.iter().filter(|v| v.pos.y == 900.0).all(|v| v.color.a() == 64));
        assert!(cropped.vertices.iter().all(|v| (v.pos.y / 1000.0 - v.uv.y).abs() < 0.0001));
        assert!(home_hero_mesh(egui::load::SizedTexture { size: vec2(600.0, 900.0), ..texture }, hero, hero).is_none());
    }

    #[derive(Clone, Copy)]
    enum HeroTestState { Ready(u64), Portrait, Pending, Missing }

    struct HeroTestLoader {
        assets: std::sync::Mutex<Vec<(String, HeroTestState)>>,
        calls: std::sync::Mutex<Vec<String>>,
    }

    impl egui::load::TextureLoader for HeroTestLoader {
        fn id(&self) -> &str { "steam-home-live-hero-fixture" }
        fn load(&self, _: &egui::Context, uri: &str, _: egui::TextureOptions, _: egui::load::SizeHint)
            -> egui::load::TextureLoadResult {
            use egui::load::{LoadError, SizedTexture, TexturePoll};
            let state = self.assets.lock().unwrap().iter().find(|(source, _)| source == uri).map(|(_, value)| *value);
            let Some(state) = state else { return Err(LoadError::NotSupported); };
            self.calls.lock().unwrap().push(uri.into());
            match state {
                HeroTestState::Ready(id) => Ok(TexturePoll::Ready {
                    texture: SizedTexture { id: egui::TextureId::Managed(id), size: vec2(1536.0, 496.0) },
                }),
                HeroTestState::Portrait => Ok(TexturePoll::Ready {
                    texture: SizedTexture { id: egui::TextureId::Managed(43), size: vec2(600.0, 900.0) },
                }),
                HeroTestState::Pending => Ok(TexturePoll::Pending { size: None }),
                HeroTestState::Missing => Err(LoadError::Loading("test fixture missing".into())),
            }
        }
        fn forget(&self, _: &str) {}
        fn forget_all(&self) {}
        fn byte_size(&self) -> usize { 0 }
    }


    impl egui::load::ImageLoader for HeroTestLoader {
        fn id(&self) -> &str { "steam-home-live-hero-image-fixture" }
        fn load(&self, _: &egui::Context, uri: &str, _: egui::load::SizeHint)
            -> egui::load::ImageLoadResult
        {
            use egui::load::{ImagePoll, LoadError};
            let entry = self.assets.lock().unwrap().iter().find(|(u, _)| u == uri).map(|(_, s)| *s);
            let Some(entry) = entry else { return Err(LoadError::NotSupported); };
            self.calls.lock().unwrap().push(uri.to_owned());
            match entry {
                HeroTestState::Ready(_) | HeroTestState::Portrait => {
                    let size = if matches!(entry, HeroTestState::Portrait) { [1, 2] } else { [2, 1] };
                    Ok(ImagePoll::Ready { image: Arc::new(egui::ColorImage::filled(size, Color32::WHITE)) })
                }
                HeroTestState::Pending => Ok(ImagePoll::Pending { size: None }),
                HeroTestState::Missing => Err(LoadError::Loading("test fixture missing".into())),
            }
        }
        fn forget(&self, _: &str) {}
        fn forget_all(&self) {}
        fn byte_size(&self) -> usize { 0 }
    }

    /// Separate cache warming from a real selected texture lookup. The
    /// existing scripted loader recognizes only the fixture's Hero URLs;
    /// unrelated capsule/UI requests are deliberately not counted.
    struct HeroRequestWitness {
        fixture: HeroTestLoader,
        texture_calls: std::sync::Mutex<Vec<String>>,
        image_calls: std::sync::Mutex<Vec<String>>,
    }

    impl HeroRequestWitness {
        fn clear(&self) {
            self.fixture.calls.lock().unwrap().clear();
            self.texture_calls.lock().unwrap().clear();
            self.image_calls.lock().unwrap().clear();
        }
    }

    impl egui::load::TextureLoader for HeroRequestWitness {
        fn id(&self) -> &str { "home-hero-request-witness-texture" }
        fn load(&self, ctx: &egui::Context, uri: &str, options: egui::TextureOptions,
            size: egui::load::SizeHint) -> egui::load::TextureLoadResult {
            let result = egui::load::TextureLoader::load(&self.fixture, ctx, uri, options, size);
            if !matches!(&result, Err(egui::load::LoadError::NotSupported)) {
                self.texture_calls.lock().unwrap().push(uri.to_owned());
            }
            result
        }
        fn forget(&self, _: &str) {}
        fn forget_all(&self) {}
        fn byte_size(&self) -> usize { 0 }
    }

    impl egui::load::ImageLoader for HeroRequestWitness {
        fn id(&self) -> &str { "home-hero-request-witness-image" }
        fn load(&self, ctx: &egui::Context, uri: &str, size: egui::load::SizeHint)
            -> egui::load::ImageLoadResult {
            let result = egui::load::ImageLoader::load(&self.fixture, ctx, uri, size);
            if !matches!(&result, Err(egui::load::LoadError::NotSupported)) {
                self.image_calls.lock().unwrap().push(uri.to_owned());
            }
            result
        }
        fn forget(&self, _: &str) {}
        fn forget_all(&self) {}
        fn byte_size(&self) -> usize { 0 }
    }

    #[test]
    fn w115_home_glow_waits_for_authoritative_art_and_rejects_wrong_aspect() {
        use egui::load::ImagePoll;
        let urls = ["custom", "localized", "pregenerated"].map(str::to_owned);
        let poster = Arc::new(egui::ColorImage::filled([20, 30], Color32::WHITE));
        let wide = Arc::new(egui::ColorImage::filled([460, 215], Color32::WHITE));
        let mut calls = Vec::new();
        let pending = first_ready_glow_image(&urls, false, |uri| {
            calls.push(uri.to_owned());
            Some(if uri == "custom" {
                ImagePoll::Pending { size: None }
            } else {
                ImagePoll::Ready { image: poster.clone() }
            })
        });
        assert!(pending.is_none());
        assert_eq!(calls, ["custom"]);
        calls.clear();
        let chosen = first_ready_glow_image(&urls, false, |uri| {
            calls.push(uri.to_owned());
            match uri {
                "custom" => Some(ImagePoll::Ready { image: wide.clone() }),
                "localized" => None,
                _ => Some(ImagePoll::Ready { image: poster.clone() }),
            }
        }).unwrap();
        assert!(Arc::ptr_eq(&chosen, &poster));
        assert_eq!(calls, urls);
        assert!(first_ready_glow_image(&urls[..1], true, |_| Some(
            ImagePoll::Ready { image: poster.clone() })).is_none());
    }

    #[test]
    fn w115_home_window_blur_holds_live_hero_without_retarget_or_neighbor_prefetch() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let mut bp = BigPicture::default();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0));
        let view = Rect::from_min_max(pos2(0.0, 60.0), pos2(1920.0, 1020.0));
        let model = sample_home_model(HomeTab::WhatsNew);
        let urls: Vec<_> = model.carousel.iter()
            .map(|game| home_draw_fixture_hero_uri(&art::hero(game.app_id), view, screen))
            .collect();
        let loader = Arc::new(HeroTestLoader {
            assets: std::sync::Mutex::new(urls.iter().enumerate().map(|(i, url)|
                (url.clone(), HeroTestState::Ready(1150 + i as u64))).collect()),
            calls: Default::default(),
        });
        ctx.add_texture_loader(loader.clone());
        ctx.add_image_loader(loader.clone());
        let mut render = |index: usize, now: f64, focused: bool| {
            loader.calls.lock().unwrap().clear();
            let mut out = ctx.run_ui(egui::RawInput {
                screen_rect: Some(screen), time: Some(now), focused, ..Default::default()
            }, |ui| {
                ui.set_clip_rect(screen);
                bp.focus.current = Some(model.carousel[index].focus_id);
                bp.focus.begin(ui, None, false);
                draw_inner_with_art(&mut bp, ui, HomeDrawInput {
                    view, top: view.top(), scale: 1.5, now, lb: false, rb: false, start: false,
                    glyph_family: GlyphFamily::Xbox, reduced_motion: true, odin_recents: true,
                }, &model, HomeBackdropStyle::Live, None, None);
            });
            textures.finish(&mut out);
            let meshes: Vec<_> = flatten_clipped_shapes(&out.shapes).into_iter().filter_map(|s| {
                match s {
                    Shape::Mesh(m) if matches!(m.texture_id, egui::TextureId::Managed(1150..=1152)) => Some(m),
                    _ => None,
                }
            }).collect();
            (meshes, loader.calls.lock().unwrap().clone())
        };
        let (first, _) = render(0, 0.0, true);
        assert_eq!(first.len(), 1);
        assert_eq!(first[0].texture_id, egui::TextureId::Managed(1150));
        let (held, requests) = render(1, 8.0, false);
        assert_eq!(held.len(), 1);
        assert_eq!(held[0].texture_id, first[0].texture_id);
        assert_eq!(held[0].vertices, first[0].vertices);
        assert!(requests.is_empty(), "blurred Home must not resolve another Hero");
        let (resumed, requests) = render(1, 12.0, true);
        assert_eq!(resumed.len(), 1);
        assert_eq!(resumed[0].texture_id, egui::TextureId::Managed(1151));
        assert!(requests.contains(&urls[1]));
    }

    #[test]
    fn w115_home_live_hero_motion_reaches_production_painter_and_settles() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let mut bp = BigPicture::default();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0));
        let view = Rect::from_min_max(pos2(0.0, 60.0), pos2(1920.0, 1020.0));
        let model = sample_home_model(HomeTab::WhatsNew);
        let urls: Vec<_> = model.carousel.iter()
            .map(|game| home_draw_fixture_hero_uri(&art::hero(game.app_id), view, screen)).collect();
        let loader = Arc::new(HeroTestLoader {
            assets: std::sync::Mutex::new(urls.iter().enumerate().map(|(i, url)|
                (url.clone(), HeroTestState::Ready(1160 + i as u64))).collect()),
            calls: Default::default(),
        });
        ctx.add_texture_loader(loader.clone());
        ctx.add_image_loader(loader.clone());
        let mut render = |index: usize, now: f64, reduced_motion: bool| {
            loader.calls.lock().unwrap().clear();
            let mut out = ctx.run_ui(egui::RawInput {
                screen_rect: Some(screen), time: Some(now), focused: true, ..Default::default()
            }, |ui| {
                ui.set_clip_rect(screen);
                bp.focus.current = Some(model.carousel[index].focus_id);
                bp.focus.begin(ui, None, false);
                draw_inner_with_art(&mut bp, ui, HomeDrawInput {
                    view, top: view.top(), scale: 1.5, now, lb: false, rb: false, start: false,
                    glyph_family: GlyphFamily::Xbox, reduced_motion, odin_recents: true,
                }, &model, HomeBackdropStyle::Live, None, None);
            });
            textures.finish(&mut out);
            let meshes: Vec<_> = flatten_clipped_shapes(&out.shapes).into_iter().filter_map(|s| {
                match s {
                    Shape::Mesh(m) if matches!(m.texture_id, egui::TextureId::Managed(1160..=1162)) => Some(m),
                    _ => None,
                }
            }).collect();
            (meshes, loader.calls.lock().unwrap().clone())
        };
        let (initial, warm) = render(0, 0.0, false);
        let (drift, _) = render(0, 8.0, false);
        assert_eq!(initial.len(), 1);
        assert_eq!(drift.len(), 1);
        if hero_motion::power_saver() {
            // This still tests the production power gate on software GL/Eco.
            assert_eq!(initial[0].vertices, drift[0].vertices);
            assert!(!warm.contains(&urls[1]));
        } else {
            assert!(warm.contains(&urls[1]), "hidden next Hero preload");
            assert!(initial[0].vertices.iter().zip(&drift[0].vertices)
                .any(|(a, b)| (a.uv - b.uv).length() > 0.01), "actual Hero mesh drifts by t=8s");
            let (start, _) = render(1, 8.1, false);
            assert_eq!(start.len(), 1);
            assert_eq!(start[0].texture_id, egui::TextureId::Managed(1160));
            let (mid, _) = render(1, 8.25, false);
            assert_eq!(mid.iter().map(|m| m.texture_id).collect::<Vec<_>>(),
                [egui::TextureId::Managed(1160), egui::TextureId::Managed(1161)]);
            assert!(mid.iter().all(|m| m.vertices.iter().map(|v| v.color.a()).max()
                .is_some_and(|a| a > 0 && a < 255)));
            let (end, _) = render(1, 8.6, false);
            assert_eq!(end.len(), 1);
            assert_eq!(end[0].texture_id, egui::TextureId::Managed(1161));
            let (back, _) = render(0, 8.7, false);
            assert_eq!(back.len(), 1);
            assert_eq!(back[0].texture_id, egui::TextureId::Managed(1161));
            let (returned, _) = render(0, 59.0, false);
            let (settled, _) = render(0, 69.0, false);
            assert_eq!(returned.len(), 1);
            assert_eq!(returned[0].texture_id, egui::TextureId::Managed(1160));
            assert_eq!(returned[0].vertices, settled[0].vertices, "no infinite drift");
        }
        let (reduced, _) = render(2, 70.0, true);
        assert_eq!(reduced.len(), 1);
        assert_eq!(reduced[0].texture_id, egui::TextureId::Managed(1162));
        let (reduced_after, _) = render(2, 78.0, true);
        assert_eq!(reduced[0].vertices, reduced_after[0].vertices);
    }

    #[test]
    fn w112_hero_three_nodes_waits_then_crossfades_and_suppresses_hidden_preload(){
        let model=sample_home_model(HomeTab::WhatsNew);
        let ctx=egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let rect=Rect::from_min_size(Pos2::ZERO,vec2(960.0,400.0));
        let urls:Vec<_>=model.carousel.iter().map(|c|home_hero_uri(&art::hero(c.app_id),rect.size(),1.0)).collect();
        let loader=std::sync::Arc::new(HeroTestLoader{assets:std::sync::Mutex::new(urls.iter().enumerate().map(|(n,u)|(u.clone(),HeroTestState::Ready(200+n as u64))).collect()),calls:Default::default()});
        ctx.add_texture_loader(loader.clone());
        ctx.add_image_loader(loader.clone());
        let mut run=|i:usize,t:f64,moving:bool| {
            loader.calls.lock().unwrap().clear();
            let mut meshes=Vec::new();
            let mut out=ctx.run_ui(egui::RawInput{screen_rect:Some(rect),time:Some(t),..Default::default()},|ui|{
                ui.set_clip_rect(rect);let mut shapes=Vec::new();
                let _=hero_motion::paint(ui,rect,&model.carousel,Some(i),None,t,1.0,true,true,moving,0,&mut shapes);
                for shape in shapes {if let egui::Shape::Mesh(m)=shape{meshes.push(m);}}
            });
            textures.finish(&mut out);
            (meshes,loader.calls.lock().unwrap().clone())
        };
        let(first,calls)=run(0,0.0,true);
        assert_eq!(first.len(),1);assert_eq!(first[0].texture_id,egui::TextureId::Managed(200));assert!(calls.contains(&urls[1]));
        loader.assets.lock().unwrap()[1].1=HeroTestState::Pending;
        let(pending,_)=run(1,1.0,true);assert_eq!(pending.len(),1);assert_eq!(pending[0].texture_id,egui::TextureId::Managed(200));
        loader.assets.lock().unwrap()[1].1=HeroTestState::Ready(201);
        let(start,_)=run(1,1.1,true);assert_eq!(start.len(),1);assert_eq!(start[0].texture_id,egui::TextureId::Managed(200));
        let(mid,_)=run(1,1.25,true);
        assert_eq!(mid.iter().map(|m|m.texture_id).collect::<Vec<_>>(),[egui::TextureId::Managed(200),egui::TextureId::Managed(201)]);
        assert!(mid.iter().all(|m|m.vertices.iter().map(|v|v.color.a()).max().is_some_and(|v|v>0 && v<255)));
        let(end,_)=run(1,1.6,true);assert_eq!(end.len(),1);assert_eq!(end[0].texture_id,egui::TextureId::Managed(201));
        let(_,back)=run(0,2.0,true);assert_eq!(back,[urls[0].clone()],"no negative preload index");
        // Switching off motion retires the outgoing layer. Reversing to
        // that exact still must reuse its validated lease, even when a
        // redundant lookup could no longer supply a texture.
        loader.assets.lock().unwrap()[1].1 = HeroTestState::Pending;
        let (frozen, calls) = run(1, 3.0, false);
        assert_eq!(frozen.len(), 1);
        assert_eq!(frozen[0].texture_id, egui::TextureId::Managed(201));
        assert!(calls.is_empty(), "no duplicate load or hidden neighbor for a leased still");

        // Cold static selection still needs exactly one foreground lookup.
        // A distinct ID proves the retired texture cannot survive clear.
        hero_motion::clear(&ctx);
        loader.assets.lock().unwrap()[1].1 = HeroTestState::Ready(301);
        let (cold, calls) = run(1, 4.0, false);
        assert_eq!(cold.len(), 1);
        assert_eq!(cold[0].texture_id, egui::TextureId::Managed(301));
        assert_eq!(calls, [urls[1].clone()], "only the selected Hero, no hidden preload");
    }

    #[test]
    fn w119_home_hero_rapid_pending_selections_keep_the_original_resident_mesh() {
        let model = sample_home_model(HomeTab::WhatsNew);
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let rect = Rect::from_min_size(Pos2::ZERO, vec2(960.0, 400.0));
        let urls: Vec<_> = model.carousel.iter().map(|c|
            home_hero_uri(&art::hero(c.app_id), rect.size(), 1.0)).collect();
        let loader = Arc::new(HeroTestLoader {
            assets: std::sync::Mutex::new(urls.iter().enumerate().map(|(n, uri)|
                (uri.clone(), if n == 0 { HeroTestState::Ready(1190) } else { HeroTestState::Pending })).collect()),
            calls: Default::default(),
        });
        ctx.add_texture_loader(loader.clone());
        ctx.add_image_loader(loader.clone());
        let mut render = |index, at| {
            let mut meshes = Vec::new();
            let mut out = ctx.run_ui(egui::RawInput {
                screen_rect: Some(rect), time: Some(at), ..Default::default()
            }, |ui| {
                ui.set_clip_rect(rect);
                let mut shapes = Vec::new();
                let _ = hero_motion::paint(ui, rect, &model.carousel, Some(index), None, at, 1.0,
                    true, true, true, 0, &mut shapes);
                meshes = shapes.into_iter().filter_map(|s| match s { Shape::Mesh(m) => Some(m), _ => None }).collect();
            });
            textures.finish(&mut out);
            meshes
        };
        let initial = render(0, 0.0);
        let _ = render(0, 24.9);
        assert_eq!(initial.len(), 1);
        let first_pending = render(1, 25.0);
        assert_eq!(first_pending.len(), 1);
        assert_eq!(first_pending[0].texture_id, egui::TextureId::Managed(1190));
        assert_ne!(first_pending[0].vertices, initial[0].vertices, "resident art has real Ken Burns zoom");
        let next_pending = render(2, 25.1);
        assert_eq!(next_pending.len(), 1);
        assert_eq!(next_pending[0].texture_id, first_pending[0].texture_id);
        assert_eq!(next_pending[0].vertices, first_pending[0].vertices, "unloaded B must not reset A's crop");
        loader.assets.lock().unwrap()[2].1 = HeroTestState::Ready(1192);
        let ready = render(2, 25.2);
        assert_eq!(ready.len(), 1);
        assert_eq!(ready[0].texture_id, first_pending[0].texture_id);
        assert_eq!(ready[0].vertices, first_pending[0].vertices, "new fade starts from the exact resident pose");
        let mid = render(2, 25.35);
        assert_eq!(mid.iter().map(|m| m.texture_id).collect::<Vec<_>>(),
            [egui::TextureId::Managed(1190), egui::TextureId::Managed(1192)]);
    }


    #[test]
    fn m25h_hero_covered_preference_edges_preserve_blend_until_owned_reverse() {
        let model = sample_home_model(HomeTab::WhatsNew);
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let stage = Rect::from_min_size(Pos2::ZERO, vec2(960.0, 400.0));
        let uris: Vec<_> = model.carousel.iter().map(|card| {
            home_hero_uri(&art::hero(card.app_id), stage.size(), 1.0)
        }).collect();
        let loader = Arc::new(HeroTestLoader {
            assets: std::sync::Mutex::new(vec![
                (uris[0].clone(), HeroTestState::Ready(1800)),
                (uris[1].clone(), HeroTestState::Ready(1801)),
                (uris[2].clone(), HeroTestState::Pending),
            ]),
            calls: Default::default(),
        });
        ctx.add_texture_loader(loader.clone());
        ctx.add_image_loader(loader.clone());
        let mut render = |focus, at, foreground, animate| {
            loader.calls.lock().unwrap().clear();
            let mut meshes = Vec::new();
            let mut out = ctx.run_ui(
                egui::RawInput { screen_rect: Some(stage), time: Some(at), ..Default::default() },
                |ui| {
                    ui.set_clip_rect(stage);
                    let mut shapes = Vec::new();
                    hero_motion::paint(ui, stage, &model.carousel, focus, None, at,
                        1.0, true, foreground, animate, 41, &mut shapes);
                    meshes = shapes.into_iter().filter_map(|s| match s {
                        Shape::Mesh(mesh) => Some((mesh.texture_id, mesh.vertices.clone())),
                        _ => None,
                    }).collect();
                },
            );
            textures.finish(&mut out);
            (meshes, loader.calls.lock().unwrap().clone())
        };

        let (initial, _) = render(Some(0), 1.0, true, true);
        assert_eq!(initial.len(), 1);
        assert_eq!(initial[0].0, egui::TextureId::Managed(1800));
        render(Some(0), 9.0, true, true);
        render(Some(1), 9.04, true, true);
        let (blend, _) = render(Some(1), 9.16, true, true);
        assert_eq!(blend.iter().map(|layer| layer.0).collect::<Vec<_>>(), [
            egui::TextureId::Managed(1800), egui::TextureId::Managed(1801),
        ]);

        for (at, animate) in [(10.0, false), (100.0, true)] {
            let (covered, requests) = render(None, at, false, animate);
            assert_eq!(covered, blend, "covered Home retains the actual blend");
            assert!(requests.is_empty(), "covered Home must not probe textures");
        }

        let (snapped, requests) = render(Some(0), 101.0, true, true);
        assert_eq!(snapped, initial, "reverse to the leased exit at the unit pose");
        assert!(requests.is_empty(), "reuse the exact outgoing still");
        let (resumed, _) = render(Some(0), 101.01, true, true);
        assert_eq!(resumed, initial, "the fresh pan does not consume the covered interval");

        let (cold, _) = render(Some(2), 101.02, true, true);
        assert_eq!(cold.len(), 1, "a pending third texture cannot drop the resident");
        assert_eq!(cold[0].0, initial[0].0);
        loader.assets.lock().unwrap()[2].1 = HeroTestState::Ready(1802);
        let (ready, _) = render(Some(2), 101.03, true, true);
        assert_eq!(ready, cold, "wait for the first boundary sample before the incoming layer");
        let (done, _) = render(Some(2), 101.4, true, true);
        assert_eq!(done.len(), 1);
        assert_eq!(done[0].0, egui::TextureId::Managed(1802));
    }

    #[test]
    fn home_hero_snap_pending_never_reveals_resident_art_on_header_or_clip() {
        let model = sample_home_model(HomeTab::WhatsNew);
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let rect = Rect::from_min_size(Pos2::ZERO, vec2(960.0, 400.0));
        let urls = [0, 1].map(|i| home_hero_uri(
            &art::hero(model.carousel[i].app_id), rect.size(), 1.0));
        let loader = Arc::new(HeroTestLoader {
            assets: std::sync::Mutex::new(vec![
                (urls[0].clone(), HeroTestState::Ready(1200)),
                (urls[1].clone(), HeroTestState::Pending),
            ]),
            calls: Default::default(),
        });
        ctx.add_texture_loader(loader.clone());
        ctx.add_image_loader(loader.clone());
        let mut render = |focus, now, visible| {
            let mut result = (None, Vec::new());
            let mut out = ctx.run_ui(
                egui::RawInput { screen_rect: Some(rect), time: Some(now), ..Default::default() },
                |ui| {
                    ui.set_clip_rect(rect);
                    let mut shapes = Vec::new();
                    let uri = hero_motion::paint(ui, rect, &model.carousel, focus, None,
                        now, 1.0, visible, true, false, 0, &mut shapes);
                    result = (uri, shapes.into_iter().filter_map(|s| match s {
                        Shape::Mesh(mesh) => Some(mesh.texture_id), _ => None,
                    }).collect());
                },
            );
            textures.finish(&mut out);
            result
        };
        assert_eq!(render(Some(0), 0.0, true),
            (Some(urls[0].clone()), vec![egui::TextureId::Managed(1200)]));
        assert_eq!(render(Some(1), 0.1, true), (Some(urls[1].clone()), vec![]));
        assert_eq!(render(None, 0.2, false), (None, vec![]));
        assert_eq!(render(None, 0.3, true), (Some(urls[1].clone()), vec![]));
        loader.assets.lock().unwrap()[1].1 = HeroTestState::Ready(1201);
        assert_eq!(render(None, 0.4, true),
            (Some(urls[1].clone()), vec![egui::TextureId::Managed(1201)]));
    }

    #[test]
    fn w17_hero_non_card_focus_upgrades_ready_bucket_without_black_frame_or_motion_restart() {
        let model = sample_home_model(HomeTab::Friends);
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let sizes = [vec2(640.0, 320.0), vec2(1000.0, 500.0), vec2(1500.0, 750.0)];
        let source = art::hero(model.carousel[0].app_id);
        let [base, b, c] = sizes.map(|size| home_hero_uri(&source, size, 1.0));
        let uris = [base, hero_motion::home_upgrade_cache_uri(&b), hero_motion::home_upgrade_cache_uri(&c)];
        let loader = Arc::new(HeroTestLoader {
            assets: std::sync::Mutex::new(vec![
                (uris[0].clone(), HeroTestState::Ready(1700)),
                (uris[1].clone(), HeroTestState::Pending),
                (uris[2].clone(), HeroTestState::Portrait),
            ]),
            calls: Default::default(),
        });
        ctx.add_texture_loader(loader.clone());
        ctx.add_image_loader(loader.clone());
        let mut render = |size, focus, now| {
            let rect = Rect::from_min_size(Pos2::ZERO, size);
            let mut output = (None, Vec::new());
            let mut frame = ctx.run_ui(
                egui::RawInput { screen_rect: Some(rect), time: Some(now), ..Default::default() },
                |ui| {
                    ui.set_clip_rect(rect);
                    let mut shapes = Vec::new();
                    let uri = hero_motion::paint(ui, rect, &model.carousel, focus, None,
                        now, 1.0, true, true, true, 0, &mut shapes);
                    output = (uri, shapes.into_iter().filter_map(|shape| match shape {
                        Shape::Mesh(mesh) => Some(mesh), _ => None,
                    }).collect::<Vec<_>>());
                },
            );
            textures.finish(&mut frame);
            output
        };
        assert_eq!(render(sizes[0], Some(0), 0.0).1[0].texture_id, egui::TextureId::Managed(1700));
        render(sizes[0], Some(0), 8.0);
        let (pending_uri, pending_mesh) = render(sizes[1], None, 9.0);
        assert_eq!(pending_uri.as_ref(), Some(&uris[0]));
        assert_eq!(pending_mesh.len(), 1);
        assert_eq!(pending_mesh[0].texture_id, egui::TextureId::Managed(1700));
        loader.assets.lock().unwrap()[1].1 = HeroTestState::Ready(1701);
        // The pending request finishing after the viewport shrank is not current.
        assert_eq!(render(sizes[0], None, 9.5).0.as_ref(), Some(&uris[0]));
        let (ready_uri, ready_mesh) = render(sizes[1], None, 10.0);
        assert_eq!(ready_uri.as_ref(), Some(&uris[1]));
        assert_eq!(ready_mesh.len(), 1);
        assert_eq!(ready_mesh[0].texture_id, egui::TextureId::Managed(1701));
        assert_eq!(ready_mesh[0].vertices, pending_mesh[0].vertices, "held zoom and mask unchanged");
        assert_eq!(render(sizes[2], None, 11.0).0.as_ref(), Some(&uris[1]));
        assert_eq!(render(sizes[2], None, 12.0).0.as_ref(), Some(&uris[1]));
        assert_eq!(loader.calls.lock().unwrap().iter().filter(|uri| uri.as_str() == uris[2].as_str()).count(), 1);
        assert_eq!(render(sizes[0], None, 13.0).0.as_ref(), Some(&uris[1]), "no held downgrade");
    }

    #[test]
    fn w112_hero_non_card_focus_freezes_and_resets_on_owner_or_visit_change() {
        let model = sample_home_model(HomeTab::Friends);
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let rect = Rect::from_min_size(Pos2::ZERO, vec2(960.0, 400.0));
        let urls: Vec<_> = model.carousel.iter().map(|c|
            home_hero_uri(&art::hero(c.app_id), rect.size(), 1.0)).collect();
        let loader = Arc::new(HeroTestLoader {
            assets: std::sync::Mutex::new(urls.iter().enumerate().map(|(n, uri)|
                (uri.clone(), HeroTestState::Ready(300 + n as u64))).collect()),
            calls: Default::default(),
        });
        ctx.add_texture_loader(loader.clone());
        ctx.add_image_loader(loader.clone());
        let rt = tokio::runtime::Builder::new_current_thread().build().unwrap();
        // Relative fixture root bypasses private filesystem and network probes.
        let run = |textures: &mut crate::test_textures::FrameTextures, focus: Option<usize>, t, visible, owner, visit| {
            loader.calls.lock().unwrap().clear();
            let mut meshes = Vec::new();
            let mut out = ctx.run_ui(
                egui::RawInput { screen_rect: Some(rect), time: Some(t), ..Default::default() },
                |ui| {
                    ui.set_clip_rect(rect);
                    let mut shapes = Vec::new();
                    let _ = hero_motion::paint(ui, rect, &model.carousel, focus,
                        Some((std::path::Path::new("fixture"), rt.handle(), owner)),
                        t, 1.0, visible, true, true, visit, &mut shapes);
                    meshes = shapes.into_iter().filter_map(|s| match s {
                        Shape::Mesh(m) => Some(m), _ => None,
                    }).collect();
                },
            );
            textures.finish(&mut out);
            (meshes, loader.calls.lock().unwrap().clone())
        };
        let (initial, calls) = run(&mut textures, None, 0.0, true, 7, 1);
        assert_eq!(initial[0].texture_id, egui::TextureId::Managed(300));
        assert!(!calls.is_empty() && calls.iter().all(|uri| uri == &urls[0]));
        run(&mut textures, Some(1), 1.0, true, 7, 1);
        let (focused, _) = run(&mut textures, Some(1), 8.0, true, 7, 1);
        assert_eq!(focused[0].texture_id, egui::TextureId::Managed(301));
        let (held, calls) = run(&mut textures, None, 10.0, true, 7, 1);
        assert!(calls.is_empty());
        assert_eq!(held[0].vertices, focused[0].vertices, "exact frozen mask and UV");
        let (hidden, calls) = run(&mut textures, None, 20.0, false, 7, 1);
        assert!(hidden.is_empty() && calls.is_empty());
        let (returned, calls) = run(&mut textures, None, 40.0, true, 7, 1);
        assert!(calls.is_empty());
        assert_eq!(returned[0].vertices, held[0].vertices);
        let (resumed, _) = run(&mut textures, Some(1), 40.5, true, 7, 1);
        assert_eq!(resumed[0].vertices, held[0].vertices, "resume excludes the paused wall time");
        let (switched, calls) = run(&mut textures, None, 41.0, true, 8, 1);
        assert_eq!(switched[0].texture_id, egui::TextureId::Managed(300));
        assert!(!calls.is_empty() && calls.iter().all(|uri| uri == &urls[0]));
        run(&mut textures, Some(1), 42.0, true, 8, 1);
        run(&mut textures, Some(1), 43.0, true, 8, 1);
        let (new_visit, _) = run(&mut textures, None, 44.0, true, 8, 2);
        assert_eq!(new_visit[0].texture_id, egui::TextureId::Managed(300));
        run(&mut textures, Some(1), 45.0, true, 8, 2);
        run(&mut textures, Some(1), 46.0, true, 8, 2);
        // A real frame without Home is unmount, even when the next visit
        // carries the same owner and visit value.
        let mut out = ctx.run_ui(
            egui::RawInput { screen_rect: Some(rect), time: Some(47.0), ..Default::default() },
            |_| {},
        );
        textures.finish(&mut out);
        let (reopened, _) = run(&mut textures, None, 48.0, true, 8, 2);
        assert_eq!(reopened[0].texture_id, egui::TextureId::Managed(300));
    }

    #[test]
    fn home_hero_waits_for_local_before_using_the_same_game_cdn() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0));
        let local = "file:///fixture/appcache/librarycache/42/library_hero.png".to_owned();
        let cdn = "https://fixture.invalid/42/library_hero.jpg".to_owned();
        let remote_uri = home_hero_uri(&cdn, screen.size(), 1.0);
        let loader = std::sync::Arc::new(HeroTestLoader {
            assets: std::sync::Mutex::new(vec![(local.clone(), HeroTestState::Pending), (remote_uri.clone(), HeroTestState::Ready(42))]),
            calls: Default::default(),
        });
        ctx.add_texture_loader(loader.clone());
        ctx.add_image_loader(loader.clone());
        let sources = [local.clone(), cdn];
        for (local_state, cdn_state, picked, texture) in [
            (HeroTestState::Pending, HeroTestState::Ready(42), Some(local.as_str()), None),
            (HeroTestState::Ready(41), HeroTestState::Ready(42), Some(local.as_str()), Some(41)),
            (HeroTestState::Missing, HeroTestState::Ready(42), Some(remote_uri.as_str()), Some(42)),
            (HeroTestState::Portrait, HeroTestState::Ready(42), Some(remote_uri.as_str()), Some(42)),
            (HeroTestState::Missing, HeroTestState::Missing, None, None),
        ] {
            {
                let mut assets = loader.assets.lock().unwrap();
                assets[0].1 = local_state;
                assets[1].1 = cdn_state;
            }
            let mut calls = vec![local.clone()];
            if matches!(local_state, HeroTestState::Missing | HeroTestState::Portrait) {
                calls.push(remote_uri.clone());
            }
            loader.calls.lock().unwrap().clear();
            let mut frame = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                ui.set_clip_rect(screen);
                let uri = paint_focused_home_hero(ui, screen, &sources, |mesh| { ui.painter().add(mesh); });
                assert_eq!(uri.as_deref(), picked);
            });
            textures.finish(&mut frame);
            assert_eq!(*loader.calls.lock().unwrap(), calls);
            let painted = frame.shapes.iter().filter_map(|shape| match &shape.shape {
                Shape::Mesh(mesh) if matches!(mesh.texture_id, egui::TextureId::Managed(41..=43)) => Some(mesh.texture_id),
                _ => None,
            }).collect::<Vec<_>>();
            assert_eq!(painted, texture.map(egui::TextureId::Managed).into_iter().collect::<Vec<_>>());
        }
    }

    #[test]
    fn tb0_home_live_hero_paints_selected_real_local_texture_across_focus_changes() {
        use std::time::{Duration, Instant};

        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let mut model = sample_home_model(HomeTab::WhatsNew);
        let mut uris = Vec::new();
        for (i, app, color) in [(0, 4_292_396, [190, 20, 40]), (1, 4_292_397, [25, 170, 50])] {
            model.carousel[i].app_id = app;
            let dir = root.join("appcache/librarycache").join(app.to_string());
            std::fs::create_dir_all(&dir).unwrap();
            let path = dir.join("library_hero.png");
            image::RgbImage::from_pixel(192 + i as u32, 62, image::Rgb(color)).save(&path).unwrap();
            // A wide Header is not an alternate Hero.
            image::RgbImage::new(200, 100).save(dir.join("header.png")).unwrap();
            uris.push(reqwest::Url::from_file_path(path).unwrap().to_string());
        }

        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        egui_extras::install_image_loaders(&ctx); // no HTTP/file loader
        let rt = tokio::runtime::Builder::new_current_thread().build().unwrap();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0));
        let view = Rect::from_min_max(pos2(0.0, 60.0), pos2(1920.0, 1020.0));
        let mut bp = BigPicture::default();
        let mut now = 0.0;
        let mut texture_ids = Vec::new();
        for i in [0usize, 1, 0] {
            let deadline = Instant::now() + Duration::from_secs(5);
            loop {
                now += 1.0 / 60.0;
                let mut out = ctx.run_ui(
                    egui::RawInput { screen_rect: Some(screen), time: Some(now), ..Default::default() },
                    |ui| {
                        ui.set_clip_rect(screen);
                        bp.focus.current = Some(model.carousel[i].focus_id);
                        bp.focus.begin(ui, None, false);
                        draw_inner_with_art(&mut bp, ui, HomeDrawInput {
                            view, top: view.top(), scale: 1.5, now, lb: false, rb: false, start: false,
                            glyph_family: GlyphFamily::Xbox, reduced_motion: true, odin_recents: true,
                        }, &model, HomeBackdropStyle::Live, None, Some((root, rt.handle(), 7)));
                    },
                );
                textures.finish(&mut out);
                let picked = bp.home_backdrop.as_deref();
                assert!(picked.is_none() || picked == Some(uris[i].as_str()),
                    "focus must not reuse another app's Hero or jump to a remote request: {picked:?}");
                if picked.is_some() && let Ok(egui::load::TexturePoll::Ready { texture }) =
                    ctx.try_load_texture(&uris[i], egui::TextureOptions::LINEAR, egui::load::SizeHint::default())
                {
                    assert_eq!(texture.size, vec2(192.0 + i as f32, 62.0));
                    let painted = out.shapes.iter().any(|shape| matches!(&shape.shape,
                        Shape::Mesh(mesh) if mesh.texture_id == texture.id));
                    if painted {
                        texture_ids.push(texture.id);
                        break;
                    }
                }
                assert!(Instant::now() < deadline, "local Hero did not reach the real Home mesh");
                std::thread::sleep(Duration::from_millis(5));
            }
        }
        assert_ne!(texture_ids[0], texture_ids[1]);
    }

    #[test]
    fn home_real_hero_tracks_every_focused_app_without_reusing_stale_art() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let mut bp = BigPicture::default();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0));
        let view = Rect::from_min_max(pos2(0.0, 60.0), pos2(1920.0, 1020.0));
        let model = sample_home_model(HomeTab::WhatsNew);
        let urls: Vec<_> = model.carousel.iter()
            .map(|game| home_draw_fixture_hero_uri(&art::hero(game.app_id), view, screen))
            .collect();
        let loader = std::sync::Arc::new(HeroTestLoader {
            assets: std::sync::Mutex::new(urls.iter().enumerate().map(|(i, url)| {
                (url.clone(), HeroTestState::Ready(100 + i as u64))
            }).collect()),
            calls: Default::default(),
        });
        ctx.add_texture_loader(loader.clone());
        ctx.add_image_loader(loader.clone());
        // CSS parent stage is 100vh - 50px at the live Home CSS unit.
        // Check the emitted mesh independently of the decode-key helper:
        // 1009 and 1020 happen to share a bucket, but not a mask.
        let stage_height = screen.height() - 50.0 * 1.42;
        // Include non-monotonic moves, a pending frame after a ready game,
        // and valid focused games while the content stage is scrolled.
        for (frame, i, ready, scroll_y) in [
            (0, 0, true, 0.0),
            (1, 1, false, 0.0),
            (2, 1, true, 80.0),
            (3, 2, true, 0.0),
            (4, 0, true, 120.0),
            (5, 2, true, 48.0),
        ] {
            loader.assets.lock().unwrap()[i].1 =
                if ready { HeroTestState::Ready(100 + i as u64) } else { HeroTestState::Pending };
            let now = f64::from(frame);
            let mut out = ctx.run_ui(
                egui::RawInput { screen_rect: Some(screen), time: Some(now), ..Default::default() },
                |ui| {
                    ui.set_clip_rect(screen);
                    bp.focus.current = Some(model.carousel[i].focus_id);
                    bp.focus.begin(ui, None, false);
                    draw_inner_with_art(&mut bp, ui, HomeDrawInput {
                        view, top: view.top() - scroll_y, scale: 1.5, now, lb: false, rb: false, start: false,
                        glyph_family: GlyphFamily::Xbox, reduced_motion: true, odin_recents: true,
                    }, &model, HomeBackdropStyle::Live, None, None);
                },
            );
            textures.finish(&mut out);
            assert_eq!(bp.home_backdrop.as_deref(), Some(urls[i].as_str()));
            let painted: Vec<_> = out.shapes.iter().filter_map(|shape| match &shape.shape {
                Shape::Mesh(m) if matches!(m.texture_id, egui::TextureId::Managed(100..=102)) => {
                    assert!(m.vertices.iter().any(|v| v.pos.y < view.top()), "no extra sliced wash");
                    let stage_top = screen.top() - scroll_y;
                    let stage_bottom = stage_top + stage_height;
                    let visible_top = screen.top();
                    // The top of this clipped raster is still within the first
                    // CSS ramp. Squaring the unclipped alpha models both masks.
                    let single = 0.85 + 0.15 * (visible_top - stage_top) / (0.25 * stage_height);
                    let top_alpha = (single * single * 255.0).round() as u8;
                    let row = |y: f32, alpha: u8| m.vertices.iter().any(|v|
                        (v.pos.y - y).abs() < 0.01 && v.color.a() == alpha);
                    assert!(row(visible_top, top_alpha), "the clip must not restart the nested masks");
                    assert!(row(stage_top + 0.9 * stage_height, 64), "double fade midpoint");
                    assert!(row(stage_bottom, 0), "stage fade ends before the footer");
                    // Fixture Hero is wider than the stage; its cover crop uses
                    // all the source height and crops only centered horizontal UV.
                    let crop_x = (screen.width() / stage_height) / (1536.0 / 496.0);
                    assert!(m.vertices.iter().all(|v| {
                        let expected_u = (1.0 - crop_x) * 0.5
                            + (v.pos.x - view.left()) / view.width() * crop_x;
                        let expected_v = (v.pos.y - stage_top) / stage_height;
                        screen.contains(v.pos) && v.pos.y <= stage_bottom + 0.01
                            && (v.uv.x - expected_u).abs() < 0.0001
                            && (v.uv.y - expected_v).abs() < 0.0001
                    }), "no stretch or UV restart after vertical scroll");
                    Some(m.texture_id)
                }
                _ => None,
            }).collect();
            assert_eq!(painted, if ready { vec![egui::TextureId::Managed(100 + i as u64)] } else { vec![] });
        }
    }

    // A Response returned by Focus::item is this pass's actual ui.interact
    // result. Keep the probe private to the regression's own egui context;
    // Context::read_response can consult widget caches and is not that Hit.
    type LongRecentsHitProbe = (f64, Id, Option<(Rect, Rect)>);

    pub(super) fn capture_long_recents_hit(ui: &Ui, now: f64, focus: Id, hit: &Hit) {
        if !hit.focused || !ui.ctx().data(|d|
            d.get_temp::<bool>(Id::unique("home-long-recents-hit-probe")).unwrap_or(false)) {
            return;
        }
        let observed = hit.response.as_ref().map(|r| (r.rect, r.interact_rect));
        ui.ctx().data_mut(|d| d.insert_temp(
            Id::unique("home-long-recents-hit-result"), (now, focus, observed),
        ));
    }

    #[test]
    fn home_long_recents_hero_follows_every_index_before_and_after_reveal() {
        const COUNT: usize = 12;
        const TEXTURE_BASE: u64 = 9_000;
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        ctx.data_mut(|d| d.insert_temp(Id::unique("home-long-recents-hit-probe"), true));
        paint::set_reduced_motion_ctx(&ctx, true);
        let mut bp = BigPicture::default();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0));
        let view = Rect::from_min_max(pos2(0.0, 60.0), pos2(1920.0, 1020.0));
        let mut model = sample_home_model(HomeTab::WhatsNew);
        let template = model.carousel[0].clone();
        // Test-only unique identities and textures. No bytes are fetched or
        // treated as genuine artwork; the loader is confined to this context.
        model.carousel = (0..COUNT).map(|index| {
            let mut card = template.clone();
            card.app_id = 4_080_010_000 + index as AppId;
            card.focus_id = Id::unique(("home-long-recents-fixture", card.app_id));
            card.title = format!("Long recents fixture {index}");
            card.running = false;
            card
        }).collect();
        let urls: Vec<_> = model.carousel.iter()
            .map(|card| home_draw_fixture_hero_uri(&art::hero(card.app_id), view, screen))
            .collect();
        let loader = Arc::new(HeroRequestWitness {
            fixture: HeroTestLoader {
                assets: std::sync::Mutex::new(urls.iter().enumerate().map(|(index, url)| {
                    (url.clone(), HeroTestState::Ready(TEXTURE_BASE + index as u64))
                }).collect()),
                calls: Default::default(),
            },
            texture_calls: Default::default(),
            image_calls: Default::default(),
        });
        ctx.add_texture_loader(loader.clone());
        ctx.add_image_loader(loader.clone());

        let initial = compute_home_carousel_layout(view, view.top(), COUNT, 0.0, 1.5);
        assert!(initial.cards[COUNT - 1].rect.left() > view.right(),
            "the last game must start outside the horizontal viewport");
        let max_scroll = initial.content_width - initial.strip_rect.width();
        assert!(max_scroll > 0.0);
        // Alternate far-apart indices, include the non-game tail twice, and
        // visit every game. The first frame uses the old strip position;
        // the second must expose the selected card using the real reveal.
        let order = [0, 11, COUNT, 1, 10, 2, 9, 3, 8, 4, 7, 5, 6, COUNT, 0];
        assert!((0..=COUNT).all(|index| order.contains(&index)));
        let mut now = 0.0;
        let mut retained_index = 0;
        let mut previous_visible = None;
        for index in order {
            if index != COUNT { retained_index = index; }
            let focus = if index == COUNT { go_to_library_id() }
                else { model.carousel[index].focus_id };
            for settled in [false, true] {
                now += 1.0;
                let state = if index == COUNT { None }
                    else if index == 8 && !settled { Some(HeroTestState::Missing) }
                    else if index == 10 && !settled { Some(HeroTestState::Pending) }
                    else { Some(HeroTestState::Ready(TEXTURE_BASE + index as u64)) };
                if let Some(state) = state {
                    loader.fixture.assets.lock().unwrap()[index].1 = state;
                }
                loader.clear();
                let mut frame_geometry = None;
                let mut out = ctx.run_ui(
                    egui::RawInput { screen_rect: Some(screen), time: Some(now), ..Default::default() },
                    |ui| {
                        ui.set_clip_rect(screen);
                        bp.focus.current = Some(focus);
                        bp.focus.begin(ui, None, false);
                        bp.focus.moved = !settled;
                        // Home computes its strip layout before Scroll::step.
                        let entry_pos = bp.scroller("steam-home-carousel").pos;
                        let clip = ui.clip_rect();
                        let cached_before = ui.ctx().read_response(focus).map(|r| r.rect);
                        let (_, action) = draw_inner_with_art(&mut bp, ui, HomeDrawInput {
                            view, top: view.top(), scale: 1.5, now, lb: false, rb: false, start: false,
                            glyph_family: GlyphFamily::Xbox, reduced_motion: true, odin_recents: true,
                        }, &model, HomeBackdropStyle::Live, None, None);
                        assert_eq!(action, None);
                        let exit_pos = bp.scroller("steam-home-carousel").pos;
                        let hit = ui.ctx().data(|d| d.get_temp::<LongRecentsHitProbe>(
                            Id::unique("home-long-recents-hit-result")));
                        let cached_inside = ui.ctx().read_response(focus).map(|r| r.rect);
                        frame_geometry = Some((entry_pos, exit_pos, clip, ui.ctx().pixels_per_point(),
                            bp.focus.focused(), hit, cached_before, cached_inside));
                    },
                );
                textures.finish(&mut out);
                assert_eq!(bp.focus.current, Some(focus));
                let expected_uri = match state {
                    Some(HeroTestState::Ready(_) | HeroTestState::Pending) => Some(urls[index].as_str()),
                    None if index == COUNT => Some(urls[retained_index].as_str()),
                    _ => None,
                };
                assert_eq!(bp.home_backdrop.as_deref(), expected_uri);
                let calls = loader.texture_calls.lock().unwrap();
                // Reduced motion never warms a hidden neighbor. Image decode
                // and texture acquisition are separate from the actual mesh.
                assert!(loader.image_calls.lock().unwrap().is_empty(),
                    "reduced-motion Hero must not warm another game");
                let painted: Vec<_> = flatten_clipped_shapes(&out.shapes).into_iter().filter_map(|entry| {
                    let Shape::Mesh(mesh) = entry else { return None; };
                    let egui::TextureId::Managed(id) = mesh.texture_id else { return None; };
                    if !(TEXTURE_BASE..TEXTURE_BASE + COUNT as u64).contains(&id) { return None; }
                    // Horizontal recents reveal must not shift the Hero stage.
                    for x in [screen.left(), screen.right()] {
                        assert!(mesh.vertices.iter().any(|v| v.pos.x == x && v.pos.y == screen.top()
                            && v.color.a() == 184));
                    }
                    Some(id)
                }).collect();
                let expected_texture = match state {
                    Some(HeroTestState::Ready(id)) => vec![id],
                    None if index == COUNT => vec![TEXTURE_BASE + retained_index as u64],
                    _ => vec![],
                };
                assert_eq!(painted, expected_texture, "selected or retained visible Hero at index {index}");
                if index == COUNT {
                    assert!(calls.is_empty(), "GoToLibrary must retain the last Hero without new requests");
                } else {
                    // Never request another game's Hero. A newly selected or
                    // unresolved surface needs a genuine texture lookup;
                    // a previously painted, still-ready exact ID must reuse
                    // the resident same-size/source texture without reloading.
                    assert!(calls.iter().all(|uri| uri == &urls[index]),
                        "only the selected game's Hero may be requested: index={index} {calls:?}");
                    let same_live_surface = matches!(state, Some(HeroTestState::Ready(id))
                        if previous_visible == Some(id));
                    if same_live_surface {
                        assert!(calls.is_empty(), "exact resident rendered last pass must not be reloaded");
                    } else {
                        assert!(!calls.is_empty(),
                            "new selection or unresolved source needs a real lookup");
                    }
                }
                previous_visible = painted.first().copied();
                if settled {
                    let (entry_pos, exit_pos, clip, ppp, registered, hit, cached_before, cached_inside) =
                        frame_geometry.expect("geometry from the settled draw pass");
                    let actual = compute_home_carousel_layout(view, view.top(), COUNT, entry_pos, 1.5)
                        .cards[index].rect;
                    let expected_hit = actual.intersect(clip);
                    let cached_after = ctx.read_response(focus).map(|r| r.rect);
                    let diagnostic = || format!(
                        "index={index} frame={now} ppp={ppp} entry_scroll={entry_pos} exit_scroll={exit_pos} \
                         clip={clip:?} layout={actual:?} registered={registered:?} hit={hit:?} \
                         cache_before={cached_before:?} cache_inside={cached_inside:?} cache_after={cached_after:?}"
                    );
                    // Reduced motion should already have snapped in frame one.
                    // Do not silently compare different scroll positions.
                    assert_eq!(entry_pos, exit_pos, "not settled: {}", diagnostic());
                    assert!(view.contains_rect(actual), "focused card was not revealed: {}", diagnostic());
                    assert_eq!(registered, Some((actual, Place::Page)),
                        "actual focus registration disagrees with layout: {}", diagnostic());
                    let (hit_time, hit_id, rects) = hit.unwrap_or_else(||
                        panic!("missing current-pass hit probe: {}", diagnostic()));
                    assert_eq!((hit_time, hit_id), (now, focus), "stale hit probe: {}", diagnostic());
                    let (response_rect, interact_rect) = rects.unwrap_or_else(||
                        panic!("focused game has no visible response: {}", diagnostic()));
                    // Compare the actual returned Hit response with the exact
                    // visible input to ui.interact, not a cached response.
                    for (label, rect) in [("rect", response_rect), ("interact_rect", interact_rect)] {
                        let delta = [rect.left() - expected_hit.left(), rect.right() - expected_hit.right(),
                            rect.top() - expected_hit.top(), rect.bottom() - expected_hit.bottom()];
                        assert!(delta.iter().all(|d| d.abs() < 0.02),
                            "{label} delta={delta:?}: {}", diagnostic());
                    }
                    // With --nocapture the rerun also reports the original
                    // assertion's divergence even when the real Hit is correct.
                    if !cached_after.is_some_and(|r| (r.left() - expected_hit.left()).abs() < 0.02
                        && (r.right() - expected_hit.right()).abs() < 0.02) {
                        eprintln!("legacy cached rectangle mismatch: {}", diagnostic());
                    }
                    if index == COUNT {
                        assert!((exit_pos - max_scroll).abs() < 0.02);
                    }
                    if index == 0 { assert!(exit_pos.abs() < 0.02); }
                }
            }
        }
    }

    #[test]
    fn home_pointer_focus_switch_never_paints_previous_hero_for_one_frame() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0));
        let view = Rect::from_min_max(pos2(0.0, 60.0), pos2(1920.0, 1020.0));
        let model = sample_home_model(HomeTab::WhatsNew);
        let ids = [model.carousel[0].focus_id, model.carousel[1].focus_id];
        let urls = [0, 1].map(|i| home_draw_fixture_hero_uri(&art::hero(model.carousel[i].app_id), view, screen));
        let loader = std::sync::Arc::new(HeroTestLoader {
            assets: std::sync::Mutex::new(vec![
                (urls[0].clone(), HeroTestState::Ready(110)),
                (urls[1].clone(), HeroTestState::Pending),
            ]),
            calls: Default::default(),
        });
        ctx.add_texture_loader(loader.clone());
        ctx.add_image_loader(loader.clone());
        let mut bp = BigPicture::default();
        bp.focus.current = Some(ids[0]);

        let mut step = |bp: &mut BigPicture, now, events, expected: usize, ready| {
            let mut out = ctx.run_ui(
                egui::RawInput { screen_rect: Some(screen), time: Some(now), events, ..Default::default() },
                |ui| {
                    ui.set_clip_rect(screen);
                    bp.focus.begin(ui, None, false);
                    let (_, action) = draw_inner_with_art(bp, ui, HomeDrawInput {
                        view, top: view.top(), scale: 1.5, now, lb: false, rb: false, start: false,
                        glyph_family: GlyphFamily::Xbox, reduced_motion: true, odin_recents: true,
                    }, &model, HomeBackdropStyle::Live, None, None);
                    assert_eq!(action, None);
                },
            );
            textures.finish(&mut out);
            assert_eq!(bp.focus.current, Some(ids[expected]));
            assert!(bp.bg_want.is_none(), "Home never drives the legacy wallpaper");
            assert_eq!(bp.home_backdrop.as_deref(), Some(urls[expected].as_str()));
            let painted: Vec<_> = out.shapes.iter().filter_map(|shape| match &shape.shape {
                Shape::Mesh(m) if matches!(m.texture_id, egui::TextureId::Managed(110 | 111))
                    && m.vertices.iter().any(|v| v.pos.y < view.top()) => Some(m.texture_id),
                _ => None,
            }).collect();
            assert_eq!(painted, if ready { vec![egui::TextureId::Managed(110 + expected as u64)] } else { vec![] });
        };
        step(&mut bp, 1.0, vec![egui::Event::PointerMoved(view.left_top())], 0, true);
        let second = ctx.read_response(ids[1]).expect("second game card").interact_rect.center();
        step(&mut bp, 2.0, vec![egui::Event::PointerMoved(second)], 1, false);
        loader.assets.lock().unwrap()[1].1 = HeroTestState::Ready(111);
        step(&mut bp, 2.1, vec![], 1, true);
        let first = ctx.read_response(ids[0]).expect("first game card").interact_rect.center();
        step(&mut bp, 3.0, vec![egui::Event::PointerMoved(first)], 0, true);
    }

    #[test]
    fn home_hero_clip_does_not_restart_the_mask() {
        let rect = Rect::from_min_size(pos2(17.0, 9.0), vec2(1280.0, 360.0));
        let clip = Rect::from_min_max(pos2(117.0, 45.0), pos2(1217.0, 333.0));
        let id = egui::TextureId::Managed(19);
        let tex = egui::load::SizedTexture { id, size: vec2(1536.0, 496.0) };
        let mesh = home_hero_mesh(tex, rect, clip).expect("visible part of Hero");
        assert_eq!(mesh.texture_id, id);
        for v in &mesh.vertices {
            assert!(clip.contains(v.pos));
            assert!((0.0..=1.0).contains(&v.uv.x) && (0.0..=1.0).contains(&v.uv.y));
        }
        assert!(mesh.vertices.iter().any(|v| v.pos.y == clip.top() && v.color.a() == 211));
        assert!(mesh.vertices.iter().any(|v| v.pos.y == clip.bottom() && v.color.a() == 64));
        assert!(home_hero_mesh(tex, rect, clip.translate(vec2(0.0, 1000.0))).is_none());
    }

    #[test]
    fn home_non_game_retains_selection_but_suppressed_or_missing_art_does_not_paint() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let mut bp = BigPicture::default();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0));
        let view = Rect::from_min_max(pos2(0.0, 60.0), pos2(1920.0, 1020.0));
        let mut model = sample_home_model(HomeTab::WhatsNew);
        model.carousel[2].app_id = 0;
        let game = model.carousel[1].focus_id;
        let uri = home_draw_fixture_hero_uri(&art::hero(model.carousel[1].app_id), view, screen);
        let loader = std::sync::Arc::new(HeroTestLoader {
            assets: std::sync::Mutex::new(vec![
                (uri.clone(), HeroTestState::Ready(700)),
                (home_draw_fixture_hero_uri(&art::hero(model.carousel[0].app_id), view, screen), HeroTestState::Ready(701)),
                (home_draw_fixture_hero_uri(&art::hero(0), view, screen), HeroTestState::Ready(702)),
            ]),
            calls: Default::default(),
        });
        // A fake Managed(id) with a no-op forget cannot test real still
        // eviction. Feed synthetic pixels through the production bounded
        // texture loader instead; forgetting that canonical URI genuinely
        // retires the exact resident texture lease.
        ctx.add_image_loader(loader.clone());
        crate::image_cache::install_bounded_texture_loader(&ctx);
        let mut live_id = None;
        let mut retired_id = None;
        // focus, style, enabled, provider state, retire real lease, must
        // decode, must visibly paint, may retain the selected URI.
        for (i, (focus, style, enabled, state, retire, requested, paints, retains_uri)) in [
            (Some(game), HomeBackdropStyle::Live, true, HeroTestState::Ready(700), false, true, true, true),
            (Some(go_to_library_id()), HomeBackdropStyle::Live, true, HeroTestState::Ready(700), false, false, true, true),
            (Some(super::super::chrome::top_search_id()), HomeBackdropStyle::Live, true, HeroTestState::Ready(700), false, false, true, true),
            (Some(HomeTab::WhatsNew.id()), HomeBackdropStyle::Live, true, HeroTestState::Ready(700), false, false, true, true),
            (None, HomeBackdropStyle::Live, true, HeroTestState::Ready(700), false, false, true, true),
            (Some(model.carousel[2].focus_id), HomeBackdropStyle::Live, true, HeroTestState::Ready(700), false, false, true, true),
            // Source provider failure alone is not retirement of the
            // previously verified same-source resident: no flicker/reload.
            (Some(game), HomeBackdropStyle::Live, true, HeroTestState::Missing, false, false, true, true),
            // Actual cache eviction plus missing source must clear the real
            // admitted ID. Retain the original missing/no-paint assertion.
            (Some(game), HomeBackdropStyle::Live, true, HeroTestState::Missing, true, true, false, false),
            // Recovery must use a new real texture, never the retired ID.
            (Some(game), HomeBackdropStyle::Live, true, HeroTestState::Ready(700), false, true, true, true),
            // Suppression with a live resident can retain its metadata, but
            // never paint or fetch it. Reopening uses that same valid ID.
            (Some(game), HomeBackdropStyle::Live, false, HeroTestState::Ready(700), false, false, false, true),
            (Some(game), HomeBackdropStyle::Live, true, HeroTestState::Ready(700), false, false, true, true),
            (Some(game), HomeBackdropStyle::Off, true, HeroTestState::Ready(700), false, false, false, false),
            (Some(game), HomeBackdropStyle::Live, false, HeroTestState::Ready(700), false, false, false, false),
        ].into_iter().enumerate() {
            loader.calls.lock().unwrap().clear();
            loader.assets.lock().unwrap()[0].1 = state;
            if retire {
                let old = live_id.take().expect("previously painted real texture");
                ctx.forget_image(&uri);
                assert!(ctx.tex_manager().read().meta(old).is_none(),
                    "the actual texture cache no longer owns the old Hero ID");
                retired_id = Some(old);
            }
            let now = i as f64;
            let mut out = ctx.run_ui(
                egui::RawInput { screen_rect: Some(screen), time: Some(now), ..Default::default() },
                |ui| {
                    ui.set_clip_rect(screen);
                    if !enabled { ui.disable(); }
                    bp.focus.current = focus;
                    bp.focus.begin(ui, None, false);
                    draw_inner_with_art(&mut bp, ui, HomeDrawInput {
                        view, top: view.top(), scale: 1.5, now, lb: false, rb: false, start: false,
                        glyph_family: GlyphFamily::Xbox, reduced_motion: true, odin_recents: true,
                    }, &model, style, None, None);
                },
            );
            textures.finish(&mut out);
            assert_eq!(bp.home_backdrop.as_deref(), retains_uri.then_some(uri.as_str()));
            assert!(bp.bg_want.is_none());
            // The only image loader is synthetic. A cache hit may satisfy
            // the actual render without source decoding; new or retired
            // selected source must reach precisely this fixture URL.
            let calls = loader.calls.lock().unwrap().clone();
            assert!(calls.iter().all(|call| call == &uri), "unselected Hero decode: {calls:?}");
            assert_eq!(!calls.is_empty(), requested,
                "new/retired selected source must be decoded, held or suppressed source must not");
            let shapes = flatten_clipped_shapes(&out.shapes);
            if paints && live_id.is_none() {
                // Look up the exact admitted real texture *after* the paint.
                // The cached lookup must not decode or manufacture the mesh.
                let egui::load::TexturePoll::Ready { texture } = ctx.try_load_texture(
                    &uri, egui::TextureOptions::LINEAR, Default::default(),
                ).expect("actually resident selected Hero") else { panic!("selected Hero is not ready"); };
                assert_eq!(*loader.calls.lock().unwrap(), calls, "resident witness must not decode");
                assert_ne!(Some(texture.id), retired_id, "retired texture ID cannot return");
                live_id = Some(texture.id);
            }
            let count_for = |id| shapes.iter().filter(|shape|
                matches!(shape, Shape::Mesh(m) if m.texture_id == id)).count();
            if let Some(id) = live_id {
                assert_eq!(count_for(id), usize::from(paints),
                    "exact same-source resident Hero pixels for frame {i}");
            }
            if let Some(id) = retired_id {
                assert_eq!(count_for(id), 0, "retired Hero must not be painted");
            }
            // Independent geometry witness prevents a different game's Hero
            // from satisfying either the current or suppressed/missing cases.
            let hero_meshes = shapes.iter().filter(|shape| matches!(shape,
                Shape::Mesh(m) if m.texture_id != egui::TextureId::default()
                    && m.vertices.iter().any(|v| v.pos.x == screen.left()
                        && v.pos.y == screen.top() && v.color.a() == 184)
                    && m.vertices.iter().any(|v| v.pos.x == screen.right()
                        && v.pos.y == screen.top() && v.color.a() == 184)
            )).count();
            assert_eq!(hero_meshes, usize::from(paints), "visible Hero stage identity frame {i}");
        }
    }

    #[test]
    fn all_recents_painters_share_canonical_spacing_and_tail_reveal() {
        let view = Rect::from_min_size(pos2(0.0, 60.0), vec2(1920.0, 960.0));
        let legacy = compute_home_carousel_layout(view, view.top(), 6, 0.0, 1.5);
        let odin = compute_home_carousel_layout_with_gap(
            view, view.top(), 6, 0.0, 1.5, SpMetrics::CAROUSEL_CARD_GAP,
        );
        assert_eq!(legacy.cards[0], odin.cards[0]);
        assert_eq!(legacy.strip_rect, odin.strip_rect);
        assert_eq!(legacy.label_band_rect, odin.label_band_rect);
        for i in 0..odin.cards.len() {
            let a = legacy.cards[i].rect;
            let b = odin.cards[i].rect;
            assert!((b.left() - a.left()).abs() < 0.005);
            assert!((a.width() - b.width()).abs() < 0.005);
            assert_eq!(a.y_range(), b.y_range());
        }
        for pair in odin.cards.windows(2) {
            assert!((pair[1].rect.left() - pair[0].rect.right() - 1.5 * SpMetrics::CAROUSEL_CARD_GAP).abs() < 0.005);
        }
        assert!((odin.content_width - legacy.content_width).abs() < 0.005);
        assert!((odin.featured_separator.unwrap().center().x
            - legacy.featured_separator.unwrap().center().x).abs() < 0.005);
        let right_gap = (view.right() - odin.gutter) - odin.cards.last().unwrap().rect.right();
        let tail = compute_home_carousel_layout_with_gap(
            view, view.top(), 6, -right_gap, 1.5, SpMetrics::CAROUSEL_CARD_GAP,
        );
        assert!(tail.cards.last().unwrap().is_go_to_library);
        assert!((tail.cards.last().unwrap().rect.right() - (view.right() - odin.gutter)).abs() < 0.005);
    }

    #[test]
    fn recents_pitch_uses_one_scaled_gap_on_all_viewports() {
        for width in [640., 1280., 1920.] {
            let view = Rect::from_min_size(Pos2::ZERO, vec2(width,720.));
            let layout = compute_home_carousel_layout(view, view.top(), 6, 0.0, 1.5);
            for pair in layout.cards.windows(2) {
                let actual = pair[1].rect.left() - pair[0].rect.right();
                assert!((actual - SpMetrics::CAROUSEL_CARD_GAP * 1.5).abs() < 0.01);
            }
        }
    }
    #[test]
    fn w19_odin_recents_real_later_card_uses_the_new_spacing_but_same_action_and_id() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0));
        let view = Rect::from_min_max(pos2(0.0, 60.0), pos2(1920.0, 1020.0));
        let model = sample_home_model(HomeTab::WhatsNew);
        let card = &model.carousel[2];
        for measured in [false, true] {
            let mut bp = BigPicture::default();
            let mut action = None;
            prime_recents_confirm(&mut textures, &ctx, &mut bp, screen, view, view, view.top(), 1.5, &model, card.focus_id);
            let mut output = ctx.run_ui(
                egui::RawInput { screen_rect: Some(screen), ..Default::default() },
                |ui| {
                    ui.set_clip_rect(view);
                    bp.focus.current = Some(card.focus_id);
                    bp.focus.begin(ui, None, true);
                    (_, action) = draw_inner(&mut bp, ui, HomeDrawInput {
                        view, top: view.top(), scale: 1.5, now: 1.0, lb: false, rb: false,
                        start: false, glyph_family: GlyphFamily::Xbox, reduced_motion: true,
                        odin_recents: measured,
                    }, &model);
                },
            );
            textures.finish(&mut output);
            assert_eq!(action, Some(HomeAction::OpenGame(card.app_id)));
            let layout = compute_home_carousel_layout(view, view.top(), model.carousel.len(), 0.0, 1.5);
            let expected = layout.cards[2].rect;
            assert_eq!(bp.focus.current, Some(card.focus_id));
            let (actual, place) = bp.focus.focused().expect("current-frame target");
            assert_eq!(place, Place::Page);
            assert!((actual.left() - expected.left()).abs() < 0.005, "{actual:?}, {expected:?}");
            assert_eq!(actual.y_range(), expected.y_range());
        }
    }

    #[test]
    fn m43g_empty_library_confirm_reveals_then_requires_a_fresh_stable_press() {
        let ctx = egui::Context::default();
        ctx.options_mut(|o| o.max_passes = std::num::NonZeroUsize::new(1).unwrap());
        let mut textures = crate::test_textures::FrameTextures::default();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(960.0, 720.0));
        let view = Rect::from_min_max(pos2(0.0, 60.0), pos2(960.0, 380.0));
        let mut bp = BigPicture::default();
        let mut model = sample_home_model(HomeTab::WhatsNew);
        model.carousel.clear();
        model.installed_ready = true;
        model.updates = model.recommended.clone();
        model.popular = model.recommended.clone();
        let id = empty_go_to_library_id();
        let mut now = 1.0;
        let mut frame = |bp: &mut BigPicture, model: &HomeModel, edge, stick, instant, events| {
            now += 1.0 / 60.0;
            paint::set_reduced_motion_ctx(&ctx, instant);
            let mut action = None;
            let mut out = ctx.run_ui(egui::RawInput {
                screen_rect: Some(screen), time: Some(now), focused: true, events, ..Default::default()
            }, |ui| {
                ui.set_clip_rect(view);
                bp.preferred = None;
                bp.focus.begin(ui, None, edge);
                let top = view.top() - bp.scroller("page").pos;
                let (height, result) = draw_inner_with_open_scope(bp, ui, HomeDrawInput {
                    view, top, scale: 1.0, now, lb: false, rb: false, start: false,
                    glyph_family: GlyphFamily::Xbox, reduced_motion: instant, odin_recents: true,
                }, model, HomeBackdropStyle::Off, None, None, None, &[], stick != 0.0,
                    Some((42, 3)), edge, false, None, FavoriteRailView::default(), false,
                    HomeRecsNotice::default());
                action = result;
                let preferred: Vec<_> = bp.preferred.into_iter().collect();
                bp.focus.end(&preferred, go_to_library_id());
                // Same stick admission and clamp/step ordering as ROOT.
                let page = bp.scroller("page");
                page.target += stick;
                page.clamp(height, view.height());
                page.step(ui);
            });
            textures.finish(&mut out);
            action
        };

        assert_eq!(frame(&mut bp, &model, false, 0.0, true, vec![]), None);
        assert_eq!(bp.focus.current, Some(id));
        let before = ctx.read_response(id).expect("actual empty-library button").rect;
        assert!(view.contains_rect(before));
        assert_eq!(frame(&mut bp, &model, false, 450.0, true, vec![]), None);
        let away = bp.scroller("page").pos;
        assert!(away > 0.0);
        assert_eq!(frame(&mut bp, &model, false, 0.0, false, vec![]), None);
        assert!(!view.intersects(before.translate(vec2(0.0, -away))));
        assert_eq!(bp.focus.current, Some(id), "manual scroll preserves logical focus");

        assert_eq!(frame(&mut bp, &model, true, 0.0, false, vec![]), None);
        let target = bp.scroller("page").target;
        assert!(target < away, "first A requests only the existing page reveal");
        assert!(bp.scroller("page").pos > target, "ordinary motion is still in flight");
        assert_eq!(frame(&mut bp, &model, true, 0.0, true, vec![]), None,
            "another edge during reveal does not open");
        assert_eq!(bp.scroller("page").pos, target);
        assert_eq!(frame(&mut bp, &model, true, 0.0, true, vec![]), None,
            "first completely presented settled frame does not reuse an edge");
        assert_eq!(frame(&mut bp, &model, false, 0.0, true, vec![]), None);
        let painted = ctx.read_response(id).expect("actual revealed button").rect;
        assert!(view.expand(0.005).contains_rect(painted));
        assert_eq!(frame(&mut bp, &model, true, 0.0, true, vec![]), Some(HomeAction::OpenLibrary));
        assert_eq!(frame(&mut bp, &model, false, 0.0, true, vec![]), None);

        let p = painted.center();
        let click = |pressed| egui::Event::PointerButton {
            pos: p, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE,
        };
        assert_eq!(frame(&mut bp, &model, false, 0.0, true,
            vec![egui::Event::PointerMoved(p), click(true)]), None);
        assert_eq!(frame(&mut bp, &model, false, 0.0, true,
            vec![click(false)]), Some(HomeAction::OpenLibrary));
        model.installed_ready = false;
        assert_eq!(frame(&mut bp, &model, true, 0.0, true, vec![]), None);
        assert_ne!(bp.preferred, Some(id), "unscanned is not an available action");
    }

    #[test]
    fn w19_odin_recents_visible_tail_and_confirm_use_the_same_scroll_extent() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        paint::set_reduced_motion_ctx(&ctx, true);
        let mut bp = BigPicture::default();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0));
        let view = Rect::from_min_max(pos2(0.0, 60.0), pos2(1920.0, 1020.0));
        let mut model = sample_home_model(HomeTab::WhatsNew);
        for i in 1..=7u32 {
            let mut game = model.carousel[0].clone();
            game.app_id = i;
            game.focus_id = Id::unique(("w19-tail-item", i));
            model.carousel.push(game);
        }
        let expected = compute_home_carousel_layout_with_gap(
            view, view.top(), model.carousel.len(), 0.0, 1.5, SpMetrics::CAROUSEL_CARD_GAP,
        );
        let max_scroll = (expected.content_width - expected.strip_rect.width()).max(0.0);
        assert!(max_scroll > 0.0);
        let tail = go_to_library_id();
        bp.focus.current = Some(tail);
        let mut paint = |now: f64, confirm: bool, dpad: bool| {
            let mut selected = None;
            let mut output = ctx.run_ui(
                egui::RawInput { screen_rect: Some(screen), time: Some(now), ..Default::default() },
                |ui| {
                    ui.set_clip_rect(view);
                    bp.focus.begin(ui, None, confirm);
                    bp.focus.moved = dpad;
                    (_, selected) = draw_inner(&mut bp, ui, HomeDrawInput {
                        view, top: view.top(), scale: 1.5, now, lb: false, rb: false, start: false,
                        glyph_family: GlyphFamily::Xbox, reduced_motion: true, odin_recents: true,
                    }, &model);
                },
            );
            textures.finish(&mut output);
            selected
        };
        assert_eq!(paint(1.0, false, true), None);
        assert_eq!(paint(2.0, true, false), None);
        assert_eq!(paint(3.0, true, false), Some(HomeAction::OpenLibrary));
        assert!((bp.scroller("steam-home-carousel").pos - max_scroll).abs() < 0.01);
        let on_screen = ctx.read_response(tail).expect("tail rebound into actual visible focus").rect;
        assert!(view.contains_rect(on_screen));
        assert!((on_screen.right() - (view.right() - expected.gutter)).abs() < 0.01);
    }

    #[test]
    fn home_tab_hover_retains_hero_in_the_same_frame_without_prefetch() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let mut bp = BigPicture::default();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0));
        let view = Rect::from_min_max(pos2(0.0, 60.0), pos2(1920.0, 1020.0));
        let model = sample_home_model(HomeTab::WhatsNew);
        let game = &model.carousel[1];
        let uri = home_draw_fixture_hero_uri(&art::hero(game.app_id), view, screen);
        let loader = std::sync::Arc::new(HeroTestLoader {
            assets: std::sync::Mutex::new(vec![(uri.clone(), HeroTestState::Ready(810))]),
            calls: Default::default(),
        });
        ctx.add_texture_loader(loader.clone());
        ctx.add_image_loader(loader.clone());
        bp.focus.current = Some(game.focus_id);
        let draw = |bp: &mut BigPicture, now, pointer| {
            ctx.run_ui(egui::RawInput {
                screen_rect: Some(screen), time: Some(now),
                events: vec![egui::Event::PointerMoved(pointer)], ..Default::default()
            }, |ui| {
                ui.set_clip_rect(screen);
                bp.focus.begin(ui, None, false);
                draw_inner_with_art(bp, ui, HomeDrawInput {
                    view, top: view.top(), scale: 1.5, now, lb: false, rb: false, start: false,
                    glyph_family: GlyphFamily::Xbox, reduced_motion: true, odin_recents: true,
                }, &model, HomeBackdropStyle::Live, None, None);
            })
        };
        let mut first = draw(&mut bp, 1.0, view.left_top());
        textures.finish(&mut first);
        assert_eq!(bp.home_backdrop.as_deref(), Some(uri.as_str()));
        let hero = first.shapes.iter().position(|s| matches!(&s.shape, Shape::Mesh(m)
            if m.texture_id == egui::TextureId::Managed(810))).expect("Hero on the reserved layer");
        assert!(first.shapes.iter().skip(hero + 1).any(|s| matches!(&s.shape, Shape::Text(_))),
            "Home labels paint above the Hero");
        let tab = HomeTab::WhatsNew.id();
        let pointer = ctx.read_response(tab).expect("visible News tab").interact_rect.center();
        loader.calls.lock().unwrap().clear();
        let mut second = draw(&mut bp, 2.0, pointer);
        textures.finish(&mut second);
        assert_eq!(bp.focus.current, Some(tab));
        assert_eq!(bp.home_backdrop.as_deref(), Some(uri.as_str()));
        assert!(loader.calls.lock().unwrap().is_empty());
        assert!(second.shapes.iter().any(|s| matches!(&s.shape, Shape::Mesh(m)
            if m.texture_id == egui::TextureId::Managed(810))));
    }

    #[test]
    fn home_hero_clipping_does_not_change_the_decode_key() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 720.0));
        let url = art::hero(42);
        let uri = home_hero_uri(&url, screen.size(), 1.0);
        let loader = Arc::new(HeroTestLoader {
            assets: std::sync::Mutex::new(vec![(uri.clone(), HeroTestState::Ready(825))]),
            calls: Default::default(),
        });
        ctx.add_texture_loader(loader.clone());
        ctx.add_image_loader(loader.clone());
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            ui.set_clip_rect(screen);
            for rect in [screen, screen.translate(vec2(0.0, -400.0))] {
                let key = paint_focused_home_hero(ui, rect, std::slice::from_ref(&url), |mesh| {
                    assert!(mesh.vertices.iter().all(|vertex| screen.contains(vertex.pos)));
                });
                assert_eq!(key.as_deref(), Some(uri.as_str()));
            }
        });
        textures.finish(&mut out);
        assert_eq!(*loader.calls.lock().unwrap(), [uri.clone(), uri]);
    }

    #[test]
    fn home_hero_offscreen_or_invalid_rect_never_requests_art() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 720.0));
        let url = art::hero(42);
        let loader = std::sync::Arc::new(HeroTestLoader {
            assets: std::sync::Mutex::new(vec![(home_hero_uri(&url, screen.size(), 1.0), HeroTestState::Ready(825))]),
            calls: Default::default(),
        });
        ctx.add_texture_loader(loader.clone());
        ctx.add_image_loader(loader.clone());
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            ui.set_clip_rect(screen);
            for rect in [Rect::NOTHING, screen.translate(vec2(0.0, 721.0))] {
                assert!(paint_focused_home_hero(ui, rect, std::slice::from_ref(&url), |_| {
                    panic!("offscreen Hero painted");
                }).is_none());
            }
        });
        textures.finish(&mut out);
        assert!(loader.calls.lock().unwrap().is_empty());
    }

    #[test]
    fn home_news_heading_and_tab_geometry_do_not_depend_on_game_index() {
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0));
        let view = Rect::from_min_max(pos2(0.0, 76.0), pos2(1920.0, 1004.0));
        let model = sample_home_model(HomeTab::WhatsNew);
        let mut baseline = None;
        for card in &model.carousel {
            let ctx = egui::Context::default();
            let mut textures = crate::test_textures::FrameTextures::default();
            let mut bp = BigPicture::default();
            bp.focus.current = Some(card.focus_id);
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                ui.set_clip_rect(screen);
                bp.focus.begin(ui, None, false);
                draw_inner_with_art(&mut bp, ui, HomeDrawInput {
                    view, top: view.top(), scale: 1.5, now: 1.0, lb: false, rb: false, start: false,
                    glyph_family: GlyphFamily::Xbox, reduced_motion: true, odin_recents: true,
                }, &model, HomeBackdropStyle::Off, Some(1.0), None);
            });
            textures.finish(&mut out);
            assert!(!flatten_clipped_shapes(&out.shapes).iter().any(|shape| matches!(shape,
                Shape::Text(t) if t.galley.job.text == t!("Recent Games|home"))));
            let rect = ctx.read_response(HomeTab::WhatsNew.id()).expect("News tab").interact_rect;
            assert!(rect.is_positive());
            if let Some(expected) = baseline { assert_eq!(rect, expected); }
            baseline = Some(rect);
        }
    }

    #[test]
    fn w112_home_draw_retains_the_hero_when_focus_moves_to_the_header() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let mut bp = BigPicture::default();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0));
        let view = Rect::from_min_max(pos2(0.0, 60.0), pos2(1920.0, 1020.0));
        let model = sample_home_model(HomeTab::WhatsNew);
        let game = &model.carousel[1];
        let uri = home_draw_fixture_hero_uri(&art::hero(game.app_id), view, screen);
        let loader = std::sync::Arc::new(HeroTestLoader {
            assets: std::sync::Mutex::new(vec![(uri.clone(), HeroTestState::Ready(810))]),
            calls: Default::default(),
        });
        ctx.add_texture_loader(loader.clone());
        ctx.add_image_loader(loader.clone());
        bp.focus.current = Some(game.focus_id);
        let draw = |bp: &mut BigPicture, now| {
            ctx.run_ui(egui::RawInput {
                screen_rect: Some(screen), time: Some(now), ..Default::default()
            }, |ui| {
                ui.set_clip_rect(screen);
                bp.focus.begin(ui, None, false);
                draw_inner_with_art(bp, ui, HomeDrawInput {
                    view, top: view.top(), scale: 1.5, now, lb: false, rb: false, start: false,
                    glyph_family: GlyphFamily::Xbox, reduced_motion: true, odin_recents: true,
                }, &model, HomeBackdropStyle::Live, None, None);
            })
        };
        let mut first = draw(&mut bp, 1.0);
        textures.finish(&mut first);
        assert_eq!(bp.home_backdrop.as_deref(), Some(uri.as_str()));
        assert!(first.shapes.iter().any(|s| matches!(&s.shape, Shape::Mesh(m)
            if m.texture_id == egui::TextureId::Managed(810))));
        let header = super::super::chrome::top_search_id();
        loader.calls.lock().unwrap().clear();
        bp.focus.current = Some(header);
        let mut second = draw(&mut bp, 2.0);
        textures.finish(&mut second);
        assert_eq!(bp.home_backdrop.as_deref(), Some(uri.as_str()));
        assert!(loader.calls.lock().unwrap().is_empty());
        assert!(second.shapes.iter().any(|s| matches!(&s.shape, Shape::Mesh(m)
            if m.texture_id == egui::TextureId::Managed(810))));
    }

    #[test]
    fn w52_home_side_drawers_keep_hero_news_and_recents_without_background_actions() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let mut bp = BigPicture::default();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0));
        let view = Rect::from_min_max(pos2(0.0, 60.0), pos2(1920.0, 1020.0));
        let model = sample_home_model(HomeTab::WhatsNew);
        let card = &model.carousel[0];
        let uri = home_draw_fixture_hero_uri(&art::hero(card.app_id), view, screen);
        ctx.add_texture_loader(std::sync::Arc::new(HeroTestLoader {
            assets: std::sync::Mutex::new(vec![(uri.clone(), HeroTestState::Ready(811))]),
            calls: Default::default(),
        }));
        bp.focus.current = Some(card.focus_id);
        let mut baseline = None;
        for mode in 0..3 {
            bp.menu = None;
            bp.quick_access = None;
            if mode == 1 { bp.open_menu(2.0); }
            if mode == 2 { bp.open_quick_access(&ctx, super::super::super::quick_access::Section::System, 3.0); }
            assert!(!home_covered(&bp));
            let mut registered_tab = None;
            let mut out = ctx.run_ui(egui::RawInput {
                screen_rect: Some(screen), time: Some(1.0 + mode as f64), ..Default::default()
            }, |ui| {
                ui.set_clip_rect(screen);
                if mode == 0 { bp.focus.begin(ui, None, false); }
                else { bp.focus.pause_frame(); ui.disable(); }
                assert_eq!(home_under_drawer(&bp), mode != 0);
                assert!(home_visuals_enabled(&bp, ui));
                assert!(home_news_visuals_enabled(&bp, ui));
                let recents = gamepad_recents_enabled(view, 1.0, true, true, home_covered(&bp), || false);
                let (_, action) = draw_inner_with_art(&mut bp, ui, HomeDrawInput {
                    view, top: view.top(), scale: 1.5, now: 1.0 + mode as f64,
                    lb: mode != 0, rb: false, start: mode != 0,
                    glyph_family: GlyphFamily::Xbox, reduced_motion: true, odin_recents: recents,
                }, &model, HomeBackdropStyle::Live, Some(1.0), None);
                assert_eq!(action, None);
                assert_eq!(bp.focus.current, Some(card.focus_id));
                let tab = HomeTab::WhatsNew.id();
                assert!(bp.focus.exists(tab), "News tab");
                // Inspect the geometry actually registered by this paint. The
                // paused parent must not create an egui input response merely
                // to make its underlying tab measurable.
                let current = bp.focus.current;
                bp.focus.current = Some(tab);
                let (logical, place) = bp.focus.focused().expect("News tab");
                if mode != 0 {
                    assert!(!bp.focus.controller_press_on(tab));
                }
                bp.focus.current = current;
                assert_eq!(place, Place::Page);
                // Same actual visible rectangle as Focus::item's active
                // Response (the tab target is already intersected with its row).
                let hit = logical.intersect(ui.clip_rect()).intersect(screen);
                assert!(hit.is_positive());
                assert_eq!(bp.focus.current, Some(card.focus_id));
                registered_tab = Some(hit);
            });
            textures.finish(&mut out);
            assert_eq!(bp.home_backdrop.as_deref(), Some(uri.as_str()));
            assert!(flatten_clipped_shapes(&out.shapes).iter().any(|shape| matches!(shape,
                Shape::Mesh(m) if m.texture_id == egui::TextureId::Managed(811))));
            let hit = registered_tab.expect("News tab");
            if mode == 0 {
                let response = ctx.read_response(HomeTab::WhatsNew.id()).expect("visible News tab");
                assert_eq!(response.rect, hit);
            }
            if let Some(expected) = baseline { assert_eq!(hit, expected); }
            baseline = Some(hit);
        }
        bp.launch_dialog = true;
        assert!(!home_under_drawer(&bp));
    }

    #[test]
    fn w18_sticky_home_tab_production_mesh_and_ink_follow_absolute_time() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let row = Rect::from_min_size(pos2(80.0, 80.0), vec2(760.0, 80.0));
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(960.0, 540.0));
        let tabs = [
            SpTabItem { id: HomeTab::WhatsNew.id(), label: "News", count: None, unread_dot: true },
            SpTabItem { id: HomeTab::Friends.id(), label: "Friends", count: Some(3), unread_dot: false },
            SpTabItem { id: HomeTab::Recommended.id(), label: "Recommended", count: None, unread_dot: false },
        ];
        let mut focus = Focus::default();
        let mut render = |time, visit, to: usize, press, reduced| {
            let mut result = None;
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), time: Some(time),
                ..Default::default() }, |ui| {
                focus.current = Some(tabs[to].id);
                focus.begin(ui, None, press);
                result = draw_odin_home_tab_row_with_motion(
                    ui, &mut focus, row, screen, &tabs, 0, GlyphFamily::Xbox, 1.5,
                    HomeTabRowStyle::NewsPane, Some(HomeTabTiming { visit, now: time, reduced }),
                );
            });
            textures.finish(&mut out);
            let hit = ctx.read_response(tabs[2].id).unwrap().rect;
            let shapes = flatten_clipped_shapes(&out.shapes);
            let ink = shapes.iter().find_map(|shape| match shape {
                Shape::Text(t) if t.galley.job.text == "Recommended" => Some(t.fallback_color),
                _ => None,
            }).unwrap();
            let pill_h = 34.0 * super::super::chrome::home_css_unit(1.5);
            let bg = shapes.iter().find_map(|shape| match shape {
                Shape::Rect(r) if (r.rect.center().x - hit.center().x).abs() < 0.01
                    && (r.rect.center().y - hit.center().y).abs() < 0.01
                    && (r.rect.height() - pill_h).abs() < 0.01 => Some(r.fill),
                _ => None,
            }).unwrap_or(Color32::TRANSPARENT);
            let shadow: Vec<_> = shapes.iter().filter_map(|shape| match shape {
                Shape::Rect(r) if (r.rect.center().x - hit.center().x).abs() < 0.01
                    && r.rect.center().y > hit.center().y && r.fill.r() == 0
                    && r.fill.g() == 0 && r.fill.b() == 0 => Some(r.fill.a()),
                _ => None,
            }).collect();
            let mesh = ctx.tessellate(out.shapes, out.pixels_per_point).iter().any(|prim| {
                matches!(&prim.primitive, egui::epaint::Primitive::Mesh(m)
                    if m.vertices.iter().any(|v| hit.contains(v.pos) && v.color == bg))
            });
            // This fixture inspects geometry, not texture rendering.
            (result, hit, bg, ink, shadow, mesh)
        };

        let initial = render(1.0, 42, 1_usize, false, false);
        let zero = render(2.0, 42, 2, true, false);
        let ms16 = render(2.016, 42, 2, false, false);
        let ms50 = render(2.050, 42, 2, false, false);
        let ms50_duplicate = render(2.050, 42, 2, false, false);
        let ms100 = render(2.100, 42, 2, false, false);
        let ms101 = render(2.101, 42, 2, false, false);
        assert_eq!(zero.0, Some(2), "the focus hit is live before animation advances");
        assert_eq!(zero.1, initial.1, "animation cannot change navigation geometry");
        assert_eq!((zero.2, zero.3), (initial.2, initial.3));
        assert_eq!(ms50_duplicate, ms50, "same input-clock passes draw identically");
        assert!(0 < ms16.2.a() && ms16.2.a() < ms50.2.a() && ms50.2.a() < 255);
        assert!(ms16.3.r() > ms50.3.r() && ms50.3.r() > 35);
        assert!(ms16.4.iter().max() < ms50.4.iter().max());
        assert!(ms16.5 && ms50.5 && ms100.5, "sampled fill reaches actual tessellation");
        assert_eq!((ms100.2, ms100.3, ms100.4), (SpPalette::FOCUS_BG,
            Color32::from_rgb(35, 38, 46), vec![14, 26, 42]));
        assert_eq!((ms101.2, ms101.3), (ms100.2, ms100.3));

        render(3.0, 42, 1, false, false);
        let fading = render(3.050, 42, 1, false, false);
        let reverse = render(3.050, 42, 2, false, false);
        assert_eq!((reverse.2, reverse.3, reverse.4), (fading.2, fading.3, fading.4));
        let reduced = render(3.051, 42, 1, false, true);
        assert_eq!((reduced.2, reduced.3), (initial.2, initial.3));
        assert_eq!(render(3.052, 43, 2, false, false).2, SpPalette::FOCUS_BG);
    }

    #[test]
    fn w18_sticky_hover_bg_takes_150_ms_while_ink_has_its_own_100_ms() {
        let frame = |now| HomeTabTiming { visit: 1, now, reduced: false };
        let idle = HomeTabTargets { focused: false, active: false, hovered: false };
        let hovered = HomeTabTargets { hovered: true, ..idle };
        let mut motion = HomeTabMotion::settled(frame(0.0), idle);
        assert_eq!(motion.sample(frame(1.0), hovered).0.bg, [0.0; 4]);
        let (at100, next) = motion.sample(frame(1.100), hovered);
        assert_eq!(HomeTabPaint::color(at100.ink), Color32::WHITE);
        assert!(at100.bg[3] > 0.0 && at100.bg[3] < 38.0 && next.is_some());
        let (at150, next) = motion.sample(frame(1.150), hovered);
        assert_eq!(HomeTabPaint::color(at150.bg), Color32::from_white_alpha(38));
        assert!(next.is_none(), "no wake after the last transition settles");
    }

    #[test]
    fn w17_odin_tabs_draw_reference_badges_from_live_fields_without_flanking_button_names() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0));
        let row = Rect::from_min_size(pos2(450.0, 918.0), vec2(1020.0, 66.0));
        let tabs = [
            SpTabItem { id: HomeTab::WhatsNew.id(), label: "News stream", count: None, unread_dot: true },
            SpTabItem { id: HomeTab::Friends.id(), label: "Friends", count: Some(244), unread_dot: false },
            SpTabItem { id: HomeTab::Recommended.id(), label: "Recommended", count: None, unread_dot: false },
        ];
        let mut focus = Focus::default();
        let mut out = ctx.run_ui(
            egui::RawInput { screen_rect: Some(screen), ..Default::default() },
            |ui| {
                focus.begin(ui, None, false);
                assert_eq!(draw_odin_home_tab_row(
                    ui, &mut focus, row, screen, &tabs, 0, GlyphFamily::Xbox, 1.5, HomeTabRowStyle::Legacy,
                ), None);
            },
        );
        textures.finish(&mut out);
        let shapes = flatten_clipped_shapes(&out.shapes);
        let texts: Vec<_> = shapes.iter().filter_map(|shape| match shape {
            Shape::Text(x) => Some(x.galley.job.text.as_str()),
            _ => None,
        }).collect();
        assert!(texts.contains(&"244") && texts.contains(&icons::USERS), "{texts:?}");
        assert!(!texts.contains(&"LB") && !texts.contains(&"RB"), "{texts:?}");
        assert!(shapes.iter().any(|shape| matches!(shape, Shape::Circle(dot)
            if dot.fill == Color32::from_rgb(22, 124, 198) && (dot.radius * 2.0 - 18.75).abs() < 0.05
                && (dot.center.y - 955.5).abs() < 0.05)));
        assert!(shapes.iter().any(|shape| matches!(shape, Shape::Rect(badge)
            if badge.fill == Color32::from_rgb(29, 86, 50) && row.contains_rect(badge.rect)
                && (badge.rect.height() - 40.5).abs() < 0.05)));
        for tab in &tabs {
            let rect = ctx.read_response(tab.id).expect("click/tab target").rect;
            assert!(row.contains_rect(rect));
            assert!(rect.width() >= 44.0 && rect.height() >= 44.0);
        }
    }

    // The hit and the circles must describe the same completed pass. Preserve
    // all three original dot colors and center-in-cell semantics, but do
    // not treat a clipped-out circle as visible.
    fn news_dot_in_hit(shapes: &[egui::epaint::ClippedShape], hit: Rect) -> bool {
        fn visible_dot(shape: &Shape, hit: Rect, clip: Rect) -> bool {
            match shape {
                Shape::Circle(c) => hit.contains(c.center) && clip.contains(c.center)
                    && [SpPalette::BLUE_8, Color32::from_rgb(26,159,255),
                        Color32::from_rgb(22,124,198)].contains(&c.fill),
                Shape::Vec(children) => children.iter().any(|child| visible_dot(child, hit, clip)),
                _ => false,
            }
        }
        shapes.iter().any(|clipped| visible_dot(&clipped.shape, hit, clipped.clip_rect))
    }

    // Drive the same two observations as Home::draw. A projected or cached card is
    // not a current publication, and the first successful read seeds its source slot.
    fn publish_tab_news_read(ctx: &egui::Context, live: &HomeNewsLive,
        snapshots: &[(AppId, Option<&[&str]>)], serial: u64) {
        let scope = Id::unique(("tab-news-read", live.owner, live.login_epoch, &live.country, live.language));
        // None is an unconfirmed source; Some(&[]) is an identified, successfully
        // empty publication. Do not manufacture these receipts from projected cards.
        let sources = snapshots.iter().map(|&(app, gids)| {
            let (publication, current) = match gids {
                Some(gids) => (Ok(serial), Some(gids.iter().map(|&g| g.to_owned()).collect())),
                None => (Err(None), None),
            };
            (app, u64::from(app), publication, current)
        }).collect();
        publish_news_tail(ctx, scope, sources);
        ctx.data_mut(|d| d.insert_temp(home_news_live_id(), live.clone()));
    }

    #[test]
    fn w53_home_whats_new_dot_respects_hidden_projection_and_scaled_active_pane() {
        use i18n::Lang::{English, French, SimplifiedChinese};
        #[derive(Clone, Copy, Debug, PartialEq, Eq)]
        enum Step {
            EmptySources, HiddenOnly, Friends, Recommended, Drawer, EnterNews, Card, Store,
            Scrolled, Restore, OfflineCache, Waiting, LocaleSeed, Clipped, Visible, Read,
        }
        use Step::*;
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1600.0, 1000.0));
        for scale in [1.0, 1.42, 1.5] {
            for (text_pct, contrast) in [(100, false), (150, false), (100, true), (150, true)] {
                let ctx = egui::Context::default();
                let mut textures = crate::test_textures::FrameTextures::default();
                ui::install_fonts(&ctx);
                ctx.data_mut(|d| {
                    d.insert_temp(Id::unique("aurora_decky_live_high_contrast"), contrast);
                    d.insert_temp(Id::unique("aurora_decky_live_scale_pct"), text_pct);
                });
                let mut bp = BigPicture::default();
                let mut model = sample_home_model(HomeTab::WhatsNew);
                let mut hidden = model.news[0].clone();
                hidden.gid = "fixture-retired".into();
                let mut other = hidden.clone();
                other.app_id += 1; // The same GID in the other app is not hidden.
                other.title = "Long release notes / 更新说明 / Notes de mise à jour. ".repeat(5);
                for (n, step) in [EmptySources, HiddenOnly, Friends, Recommended, Drawer,
                    EnterNews, Card, Store, Scrolled, Restore, OfflineCache, Waiting, LocaleSeed, Clipped,
                    Visible, Read].into_iter().enumerate() {
                    let lang = match step {
                        Scrolled | Restore => English,
                        OfflineCache | Waiting | LocaleSeed | Clipped | Visible | Read => French,
                        _ => SimplifiedChinese,
                    };
                    crate::builtin::with_language(lang, || {
                        model.active_tab = match step {
                            EmptySources | HiddenOnly | Friends => HomeTab::Friends,
                            Recommended => HomeTab::Recommended,
                            _ => HomeTab::WhatsNew,
                        };
                        if step == Clipped { other.gid = "fixture-french-successor".into(); }
                        model.news.clear();
                        if step != EmptySources { model.news.push(hidden.clone()); }
                        let has_other = !matches!(step, EmptySources | HiddenOnly | Drawer);
                        if has_other { model.news.push(other.clone()); }
                        let cache_only = matches!(step, OfflineCache | Waiting);
                        model.news_loading = cache_only;
                        bp.steam_home_tab = model.active_tab;
                        bp.menu = (step == Drawer).then(|| crate::bigpicture::menu::Menu::new(1.0));
                        let live = HomeNewsLive { scope_valid: true, online: step != OfflineCache, pending: step == Waiting, failed: false,
                            exhausted: false, owner: 42, login_epoch: 9, country: "us".into(), language: lang.steam_name(),
                            articles: model.news.iter().map(|c| (c.app_id, c.post_index, c.gid.clone())).collect(),
                            missing_return_origin: None };
                        let mut action = None;
                        let mut projection = Vec::new();
                        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen),
                            time: Some(n as f64), focused: true, ..Default::default() }, |ui| {
                            // The strip remains fully visible; the story cannot earn a receipt
                            // while the body is clipped. The next two complete draws expose it.
                            let mut clip = screen;
                            if step == Clipped { clip.max.y = 225.0; }
                            ui.set_clip_rect(clip);
                            let hidden_gid = [hidden.gid.as_str()];
                            let peer_gid = [other.gid.as_str()];
                            let hidden_now: &[&str] = if step == EmptySources { &[] } else { &hidden_gid };
                            let peer_now: &[&str] = if has_other { &peer_gid } else { &[] };
                            publish_tab_news_read(ui.ctx(), &live, &[
                                (hidden.app_id, (!cache_only).then_some(hidden_now)),
                                (other.app_id, (!cache_only).then_some(peer_now)),
                            ], n as u64 + 1);
                            news_menu::with_synthetic_hidden(ui.ctx(), &model, &hidden);
                            let filtered = news_menu::hidden_projection(ui.ctx(), &model);
                            let projected = filtered.as_ref().unwrap_or(&model);
                            projection = projected.news.iter().map(|c| (c.app_id, c.gid.clone())).collect();
                            bp.focus.begin(ui, None, false);
                            bp.focus.current = match step {
                                Card => Some(news_card_id(Some(&live), &other)),
                                Store => Some(news_store_id()),
                                Restore => news_menu::restore_focus(ui.ctx()),
                                Clipped | Visible | Read => Some(HomeTab::WhatsNew.id()),
                                _ => Some(model.carousel[0].focus_id),
                            };
                            let input = HomeDrawInput { view: screen, top: if step == Scrolled { -80.0 } else { 0.0 },
                                scale, now: n as f64, lb: false, rb: false, start: false,
                                glyph_family: GlyphFamily::Xbox, reduced_motion: true, odin_recents: !contrast };
                            let css = (!contrast).then(|| home_calibrated_css_unit(
                                screen, screen, scale, ui.ctx().pixels_per_point(), text_pct)).flatten();
                            (_, action) = draw_lower_tabs(&mut bp, ui, &input, projected, 120.0, 1450.0,
                                None, None, css, None, false, None, false, false, FavoriteRailView::default(), HomeRecsNotice::default());
                        });
                        textures.finish(&mut out);
                        let cell = crate::test_textures::last_pass_widget(&ctx, HomeTab::WhatsNew.id())
                            .expect("actual news tab in the completed paint").interact_rect;
                        let dot = news_dot_in_hit(&out.shapes, cell);
                        assert_eq!(projection, if has_other { vec![(other.app_id, other.gid.clone())] } else { vec![] },
                            "hide the exact story, not the peer with the same GID");
                        if cache_only {
                            let cached = crate::test_textures::last_pass_widget(&ctx, news_card_id(Some(&live), &other));
                            assert!(cached.is_some_and(|w| w.interact_rect.is_positive()),
                                "cached article is still visible offline or awaiting a new source, not another hidden story");
                        }
                        assert_eq!(dot, matches!(step, Friends | Recommended | EnterNews | Clipped | Visible),
                            "{scale}/{text_pct}/{contrast} {step:?}");
                        assert!(action.is_none());
                    });
                }
            }
        }
    }

    #[test]
    fn m38o_home_news_dot_current_hit_rejects_stale_rect() {
        crate::builtin::with_language(i18n::Lang::English, || {
            let ctx = egui::Context::default();
            let mut textures = crate::test_textures::FrameTextures::default();
            ui::install_fonts(&ctx);
            let screen = Rect::from_min_size(Pos2::ZERO, vec2(1600.0, 1000.0));
            let css = 1.0; // deterministic, calibrated non-overflow branch
            let tab_top = 120.0;
            let tab = HomeTab::WhatsNew.id();
            let mut bp = BigPicture::default();
            let mut model = sample_home_model(HomeTab::WhatsNew);
            model.news[0].gid = "fixture-current-news-hit".into();
            bp.steam_home_tab = model.active_tab;
            let live = HomeNewsLive { scope_valid: true, online: true, pending: false, failed: false,
                exhausted: false, owner: 42, login_epoch: 9, country: "us".into(),
                language: i18n::Lang::English.steam_name(),
                articles: model.news.iter().map(|c|(c.app_id,c.post_index,c.gid.clone())).collect(),
                missing_return_origin: None };
            // A real, successful empty publication seeds this slot; do not put an
            // invented seen/unread list into egui state. No tab widget is drawn here.
            let mut empty = live.clone();
            empty.articles.clear();
            let mut cold_dot = false;
            let mut setup = ctx.run_ui(egui::RawInput { screen_rect: Some(screen),
                time: Some(0.0), focused: true, ..Default::default() }, |ui| {
                publish_tab_news_read(ui.ctx(), &empty, &[(model.news[0].app_id, Some(&[]))], 1);
                cold_dot = home_news_unread_dot(ui.ctx(), screen, true, &[]);
            });
            textures.finish(&mut setup);
            assert!(!cold_dot, "a cold source does not invent an unread mark");
            let mut paint = |entered: bool, now: f64| {
                let mut action = None;
                let mut observed = false;
                let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen),
                    time: Some(now), focused: true, ..Default::default() }, |ui| {
                    ui.set_clip_rect(screen);
                    let publication = [model.news[0].gid.as_str()];
                    publish_tab_news_read(ui.ctx(), &live, &[(model.news[0].app_id, Some(&publication))], 2);
                    bp.focus.begin(ui, None, false);
                    let focus = if entered { news_card_id(Some(&live), &model.news[0]) }
                        else { model.carousel[0].focus_id };
                    bp.focus.current = Some(focus);
                    observed = model.news_feed_focus(focus) || observed_news_focus(ui.ctx(), &model, focus);
                    let input = HomeDrawInput { view: screen, top: 0.0, scale: 1.0, now,
                        lb: false, rb: false, start: false, glyph_family: GlyphFamily::Xbox,
                        reduced_motion: true, odin_recents: true };
                    (_, action) = draw_lower_tabs(&mut bp, ui, &input, &model, tab_top, 1450.0,
                        None, None, Some(css), None, false, None, false, false,
                        FavoriteRailView::default(), HomeRecsNotice::default());
                });
                textures.finish(&mut out);
                let hit = crate::test_textures::last_pass_widget(&ctx,tab)
                    .expect("actual same News id in this completed frame");
                assert_eq!(observed,entered,"real retained news focus selects the lower pane");
                assert!(action.is_none(),"paint-only transition never activates a tab");
                assert!(hit.interact_rect.is_positive() && screen.contains_rect(hit.interact_rect));
                (hit, out.shapes)
            };

            // Exactly two adjacent actual draws of draw_lower_tabs. No
            // extra stabilization frame, different id or substitute widget.
            let (quiet,quiet_shapes) = paint(false,1.0);
            assert!(news_dot_in_hit(&quiet_shapes,quiet.interact_rect),
                "resting News feed with a retained article shows the real dot");
            let (entered,mut entered_shapes) = paint(true,2.0);
            assert!(!news_dot_in_hit(&entered_shapes,entered.interact_rect),
                "entered News pane has no current dot");
            assert_ne!(quiet.rect,entered.rect,"calibrated layouts must really differ");
            assert_ne!(quiet.interact_rect,entered.interact_rect);
            // Verify the chosen actual calibrated branches (not a collapsed
            // overflow/legacy case), using the row centers from draw_lower_tabs.
            assert!((quiet.rect.center().y - (tab_top+19.5*css)).abs()<0.1);
            assert!((entered.rect.center().y - (tab_top+58.0*css*0.5)).abs()<0.1);
            let exclusive = Rect::from_min_max(
                pos2(entered.interact_rect.left(),entered.interact_rect.top().max(quiet.rect.bottom())),
                entered.interact_rect.max);
            let radius = 2.0;
            assert!(exclusive.width()>2.0*radius && exclusive.height()>2.0*radius,
                "real current hit must have room for a marker below the old whole rect: {quiet:?} {entered:?}");
            let center = exclusive.center();
            let marker_bounds = Rect::from_center_size(center,vec2(2.0*radius,2.0*radius));
            assert!(exclusive.contains_rect(marker_bounds) && entered.interact_rect.contains_rect(marker_bounds)
                && !quiet.rect.intersects(marker_bounds) && !quiet.interact_rect.intersects(marker_bounds));

            // The marker exists ONLY in the test's detached current shapes;
            // product rendering/input and texture output are unchanged. First
            // test the clip matters, then move only the marker's clip back to
            // the current hit and contrast the old and correct hit predicates.
            entered_shapes.push(egui::epaint::ClippedShape {
                clip_rect: quiet.rect,
                shape: Shape::circle_filled(center,radius,SpPalette::BLUE_8),
                transform_after_tessellation: egui::emath::TSTransform::IDENTITY,
            });
            assert!(!news_dot_in_hit(&entered_shapes,entered.interact_rect),
                "a circle clipped out of the current hit is not a painted dot");
            entered_shapes.last_mut().unwrap().clip_rect=entered.interact_rect;
            assert!(news_dot_in_hit(&entered_shapes,entered.interact_rect),
                "same-frame hit detects the forbidden current-region marker");
            assert!(!news_dot_in_hit(&entered_shapes,quiet.rect),
                "negative control: the preceding whole rect misses that same marker");
        });
    }

    #[test]
    fn w17_odin_tabs_never_invent_a_friend_count_or_unread_mark() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let row = Rect::from_min_size(pos2(100.0, 350.0), vec2(1100.0, 66.0));
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 720.0));
        let mut focus = Focus::default();
        let tabs = [
            SpTabItem { id: HomeTab::WhatsNew.id(), label: "News", count: None, unread_dot: false },
            SpTabItem { id: HomeTab::Friends.id(), label: "Friends", count: Some(0), unread_dot: false },
            SpTabItem { id: HomeTab::Recommended.id(), label: "Recommended", count: None, unread_dot: false },
        ];
        let mut out = ctx.run_ui(
            egui::RawInput { screen_rect: Some(screen), ..Default::default() },
            |ui| {
                focus.begin(ui, None, false);
                draw_odin_home_tab_row(
                    ui, &mut focus, row, screen, &tabs, 0, GlyphFamily::Xbox, 1.5, HomeTabRowStyle::Resting,
                );
            },
        );
        textures.finish(&mut out);
        let shapes = flatten_clipped_shapes(&out.shapes);
        assert!(!shapes.iter().any(|s| matches!(s, Shape::Text(t)
            if t.galley.job.text == "0" || t.galley.job.text == icons::USERS)));
        assert!(!shapes.iter().any(|s| matches!(s, Shape::Circle(t)
            if t.fill == Color32::from_rgb(22, 124, 198))));
    }

    #[test]
    fn w17_odin_home_reference_uses_physical_not_logical_viewport_room() {
        let high_dpi = Rect::from_min_size(Pos2::ZERO, vec2(800.0, 450.0));
        assert!(gamepad_recents_enabled(high_dpi, 1.0, true, true, false, || false));
        assert!(gamepad_recents_enabled(high_dpi, 2.0, true, true, false, || false));
        assert!(!gamepad_recents_enabled(high_dpi, f32::NAN, true, true, false, || false));
        assert!(!gamepad_recents_enabled(high_dpi, 2.0, true, true, true, || false));
        assert!(!gamepad_recents_enabled(high_dpi, 2.0, false, true, false, || false));
    }

#[test]
    fn w25_resting_friend_badge_paints_filled_people_preserving_count_and_hit_geometry() {
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0));
        let row = Rect::from_min_size(pos2(450.0, 918.0), vec2(1020.0, 66.0));
        let tabs = [
            SpTabItem { id: HomeTab::WhatsNew.id(), label: "News", count: None, unread_dot: true },
            SpTabItem { id: HomeTab::Friends.id(), label: "Friends", count: Some(1_240), unread_dot: false },
            SpTabItem { id: HomeTab::Recommended.id(), label: "Recommended", count: None, unread_dot: false },
        ];
        let render = |resting, focused| {
            let ctx = egui::Context::default();
            let mut textures = crate::test_textures::FrameTextures::default();
            let mut focus = Focus::default();
            let mut out = ctx.run_ui(
                egui::RawInput { screen_rect: Some(screen), time: Some(1.0), ..Default::default() },
                |ui| {
                    if focused {
                        focus.current = Some(HomeTab::Friends.id());
                    }
                    focus.begin(ui, None, focused);
                    assert_eq!(
                        draw_odin_home_tab_row(
                            ui, &mut focus, row, screen, &tabs, 0, GlyphFamily::Xbox, 1.5,
                            HomeTabRowStyle::for_home(resting, false),
                        ),
                        focused.then_some(HomeTab::Friends.index()),
                    );
                },
            );
            textures.finish(&mut out);
            let hits: [Rect; 3] = std::array::from_fn(|i| {
                ctx.read_response(tabs[i].id).expect("real tab").rect
            });
            (hits, out.shapes)
        };
        let (legacy_hits, legacy) = render(false, false);
        let (resting_hits, resting) = render(true, false);
        let (focused_hits, focused) = render(true, true);
        assert_eq!(resting_hits, legacy_hits);
        assert_eq!(resting_hits, focused_hits);
        for hit in resting_hits {
            assert!(row.contains_rect(hit) && hit.height() >= 44.0 && hit.width() >= 44.0);
        }
        let day = Color32::from_rgb(169, 171, 174);
        let pill = Color32::from_rgb(29, 86, 50);
        let visible_count = Color32::from_rgb(187, 190, 193);
        for (shapes, resting_style, has_figures) in [
            (&legacy, false, false), (&resting, true, true), (&focused, true, false),
        ] {
            let shapes = flatten_clipped_shapes(shapes);
            let circle_heads: Vec<_> = shapes.iter().filter_map(|shape| match shape {
                Shape::Circle(c) if c.fill == day => Some(c),
                _ => None,
            }).collect();
            let bodies: Vec<_> = shapes.iter().filter_map(|shape| match shape {
                Shape::Path(p) if p.fill == day => Some(p),
                _ => None,
            }).collect();
            let capsule = shapes.iter().find_map(|shape| match shape {
                Shape::Rect(r) if r.fill == pill => Some(r.rect),
                _ => None,
            }).expect("positive friend count badge");
            let digits = shapes.iter().find_map(|shape| match shape {
                Shape::Text(t) if t.galley.job.text == "1240" => Some(t),
                _ => None,
            }).expect("actual four-digit number");
            let expected_h = if resting_style { 31.24 } else { 40.5 };
            let expected_font = if resting_style { 17.04 } else { 21.0 };
            assert!((capsule.height() - expected_h).abs() < 0.05);
            assert!((digits.galley.job.sections[0].format.font_id.size - expected_font).abs() < 0.05);
            assert!(capsule.contains_rect(digits.galley.mesh_bounds.translate(digits.pos.to_vec2())));
            let outline = shapes.iter().any(|shape| {
                matches!(shape, Shape::Text(t) if t.galley.job.text == icons::USERS)
            });
            assert_eq!((circle_heads.len(), bodies.len(), outline),
                if has_figures { (2, 2, false) } else { (0, 0, true) });
            if has_figures {
                assert_eq!(digits.fallback_color, visible_count);
                let luminance = |c: Color32| {
                    let linear = |d| {
                        let d = f32::from(d) / 255.0;
                        if d <= 0.04045 { d / 12.92 } else { ((d + 0.055) / 1.055).powf(2.4) }
                    };
                    0.2126 * linear(c.r()) + 0.7152 * linear(c.g()) + 0.0722 * linear(c.b())
                };
                assert!((luminance(visible_count) + 0.05) / (luminance(pill) + 0.05) >= 4.5);
                let ink = circle_heads.iter().fold(Rect::NOTHING, |bounds, c| {
                    bounds.union(Rect::from_center_size(c.center, vec2(c.radius, c.radius) * 2.0))
                });
                let ink = bodies.iter().flat_map(|p| &p.points).fold(ink, |bounds, &v| {
                    bounds.union(Rect::from_min_max(v, v))
                });
                assert!(capsule.contains_rect(ink));
                let icon_box = Rect::from_min_size(
                    pos2(capsule.left() + 7.81, capsule.center().y - 11.36), vec2(22.72, 22.72),
                );
                assert!(icon_box.expand(0.01).contains_rect(ink), "{ink:?}");
                assert!(ink.right() < digits.pos.x);
            }
            let expected_diameter = if resting_style { 14.2 } else { 18.75 };
            assert!(shapes.iter().any(|s| matches!(s, Shape::Circle(c) if
                c.fill == Color32::from_rgb(22, 124, 198)
                    && (c.radius * 2.0 - expected_diameter).abs() < 0.05)));
        }
    }

    #[test]
    fn w25_real_home_limits_badge_style_to_first_screen_keeps_real_count_and_shoulder_action() {
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0));
        let view = Rect::from_min_max(pos2(0.0, 60.0), pos2(1920.0, 1020.0));
        let icon_ink = Color32::from_rgb(169, 171, 174);
        for (odin, scroll, enabled, ready, populated, count, expect_figure) in [
            (true, 0.0, true, true, true, 32, true),
            (true, 48.0, true, true, true, 32, false),
            (true, 0.0, false, true, true, 32, false),
            (false, 0.0, true, true, true, 32, false),
            (true, 0.0, true, false, true, 32, false),
            (true, 0.0, true, true, false, 32, false),
            (true, 0.0, true, true, true, 0, false),
        ] {
            let mut model = sample_home_model(HomeTab::WhatsNew);
            model.installed_ready = ready;
            model.online_friends_count = count;
            if !populated {
                model.carousel.clear();
            }
            let mut bp = BigPicture::default();
            let ctx = egui::Context::default();
            let mut textures = crate::test_textures::FrameTextures::default();
            let mut action = None;
            let mut out = ctx.run_ui(
                egui::RawInput { screen_rect: Some(screen), time: Some(1.0), ..Default::default() },
                |ui| {
                    ui.set_clip_rect(screen);
                    if !enabled {
                        ui.disable();
                    }
                    bp.focus.current = model.carousel.first().map(|c| c.focus_id);
                    bp.focus.begin(ui, None, false);
                    (_, action) = draw_inner(&mut bp, ui, HomeDrawInput {
                        view, top: view.top() - scroll, scale: 1.5, now: 1.0,
                        lb: false, rb: true, start: false,
                        glyph_family: GlyphFamily::Xbox, reduced_motion: true, odin_recents: odin,
                    }, &model);
                },
            );
            textures.finish(&mut out);
            if enabled {
                assert_eq!(action, Some(HomeAction::SelectTab(HomeTab::Friends)));
            }
            let shapes = flatten_clipped_shapes(&out.shapes);
            let glyph = shapes.iter().filter(|s| matches!(s, Shape::Circle(c) if c.fill == icon_ink)).count();
            assert_eq!(glyph, if expect_figure { 2 } else { 0 },
                "odin={odin}, scroll={scroll}, enabled={enabled}, ready={ready}, populated={populated}, count={count}");
            assert_eq!(shapes.iter().any(|s| matches!(s, Shape::Text(t) if t.galley.job.text == "32")), count > 0);
        }
    }

    #[test]
    fn w26_odin_home_native_zh_tab_label_preserves_hit_rows_active_focus_and_fallback() {
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0));
        let row = Rect::from_min_size(pos2(450.0, 918.0), vec2(1020.0, 66.0));
        let tabs = [
            SpTabItem { id: HomeTab::WhatsNew.id(), label: "News", count: None, unread_dot: true },
            SpTabItem { id: HomeTab::Friends.id(), label: "Friends", count: Some(32), unread_dot: false },
            SpTabItem { id: HomeTab::Recommended.id(), label: "Recommended", count: None, unread_dot: false },
        ];
        let family = ui::theme::odin_home_zh_label_family();
        let render = |has_family: bool, style: HomeTabRowStyle, on_friends: bool| {
            let ctx = egui::Context::default();
            let mut textures = crate::test_textures::FrameTextures::default();
            if has_family {
                let mut fonts = egui::FontDefinitions::default();
                // Portable fixture for paint routing: the production face
                // loader separately certifies the specific native SC face.
                let baseline = fonts.families[&egui::FontFamily::Proportional].clone();
                fonts.families.insert(family.clone(), baseline);
                ctx.set_fonts(fonts);
            }
            let mut focus = Focus::default();
            let mut output = ctx.run_ui(
                egui::RawInput { screen_rect: Some(screen), ..Default::default() },
                |ui| {
                    if on_friends {
                        focus.current = Some(HomeTab::Friends.id());
                    }
                    focus.begin(ui, None, on_friends);
                    assert_eq!(
                        draw_odin_home_tab_row(
                            ui, &mut focus, row, screen, &tabs, 0, GlyphFamily::Xbox, 1.5, style,
                        ),
                        on_friends.then_some(HomeTab::Friends.index()),
                    );
                },
            );
            textures.finish(&mut output);
            let hits: [Rect; 3] = std::array::from_fn(|i| ctx.read_response(tabs[i].id).unwrap().rect);
            let picked = tabs.iter().map(|tab| {
                flatten_clipped_shapes(&output.shapes).into_iter().find_map(|s| match s {
                    Shape::Text(t) if t.galley.job.text == tab.label => {
                        Some(t.galley.job.sections[0].format.font_id.family == family)
                    }
                    _ => None,
                }).expect("exactly one original label")
            }).collect::<Vec<_>>();
            (hits, picked)
        };
        let (legacy, _) = render(false, HomeTabRowStyle::Legacy, false);
        for (has_face, resting, chinese, focused, expected) in [
            (true, true, true, false, [true, true, true]),
            (true, true, true, true, [true, false, true]),
            (true, false, true, false, [false, false, false]),
            (true, true, false, false, [false, false, false]),
            (false, true, true, false, [false, false, false]),
        ] {
            let (rects, native) = render(has_face, HomeTabRowStyle::for_home(resting, chinese), focused);
            assert_eq!(rects, legacy);
            assert_eq!(native, expected);
        }
    }

    fn w52i_home_tab_cjk_context() -> egui::Context {
        // A checked-in subset with real Han glyphs; not a weight or native
        // installation fixture. Keep this registration in this context only.
        let mut fonts = egui::FontDefinitions::default();
        let family = w::font_bold(16.0).family;
        let native = ui::theme::odin_home_zh_label_family();
        let key = "home-tab-cjk-fixture";
        fonts.font_data.insert(
            key.into(),
            std::sync::Arc::new(egui::FontData::from_static(include_bytes!(
                "sort_font_w52/DroidSansFallback-W52.ttf"
            ))),
        );
        let mut stack = fonts.families[&egui::FontFamily::Proportional].clone();
        stack.insert(0, key.into());
        fonts.families.insert(family, stack);
        fonts.families.insert(native, vec![key.into()]);
        let ctx = egui::Context::default();
        ctx.set_fonts(fonts);
        ctx
    }

    fn w52i_home_tab_input(row: Rect, ppp: f32) -> egui::RawInput {
        let mut raw = egui::RawInput { screen_rect: Some(row.expand(40.0)), ..Default::default() };
        raw.viewports.get_mut(&egui::ViewportId::ROOT).unwrap().native_pixels_per_point = Some(ppp);
        raw
    }

    #[test]
    fn w52i_odin_home_zh_tab_ink_and_addons_share_stable_hits() {
        let tabs = [
            SpTabItem { id: HomeTab::WhatsNew.id(), label: "好友在玩", count: None, unread_dot: true },
            SpTabItem { id: HomeTab::Friends.id(), label: "好友", count: Some(1240), unread_dot: false },
            SpTabItem { id: HomeTab::Recommended.id(), label: "正在玩", count: None, unread_dot: false },
        ];
        let native = ui::theme::odin_home_zh_label_family();
        for (s, ppp) in [(1.0, 1.0), (1.5, 1.25)] {
            let ctx = w52i_home_tab_cjk_context();
            let mut textures = crate::test_textures::FrameTextures::default();
            let row = Rect::from_min_size(pos2(60.0, 80.0), vec2(560.0 * s, 48.0 * s));
            let mut stable_hits = None;
            for current in [None, Some(0), Some(1)] {
                let mut focus = Focus::default();
                let mut out = ctx.run_ui(w52i_home_tab_input(row, ppp), |ui| {
                    focus.current = current.map(|i| tabs[i].id);
                    focus.begin(ui, None, current.is_some());
                    assert_eq!(
                        draw_odin_home_tab_row(
                            ui, &mut focus, row, row, &tabs, 0, GlyphFamily::Xbox, s,
                            HomeTabRowStyle::RestingSimplifiedChinese,
                        ),
                        current,
                    );
                });
                textures.finish(&mut out);
                let hits: [Rect; 3] = std::array::from_fn(|i| ctx.read_response(tabs[i].id).unwrap().rect);
                assert_eq!(*stable_hits.get_or_insert(hits), hits);
                assert!(hits.windows(2).all(|pair| pair[0].right() < pair[1].left()));
                let shapes = flatten_clipped_shapes(&out.shapes);
                let text = |name: &str| shapes.iter().find_map(|shape| match shape {
                    Shape::Text(t) if t.galley.job.text == name => {
                        Some((&t.galley, t.galley.mesh_bounds.translate(t.pos.to_vec2())))
                    }
                    _ => None,
                }).expect("drawn tab text");
                for (i, tab) in tabs.iter().enumerate() {
                    let (galley, ink) = text(tab.label);
                    assert_eq!(galley.job.sections[0].format.font_id.family == native, current != Some(i));
                    assert!(ink.is_positive() && hits[i].contains_rect(ink));
                }
                let dot = shapes.iter().find_map(|shape| match shape {
                    Shape::Circle(c) if c.fill == Color32::from_rgb(22, 124, 198) =>
                        Some(Rect::from_center_size(c.center, egui::Vec2::splat(c.radius * 2.0))),
                    _ => None,
                }).expect("unread dot");
                let badge = shapes.iter().find_map(|shape| match shape {
                    Shape::Rect(r) if r.fill == Color32::from_rgb(29, 86, 50) => Some(r.rect),
                    _ => None,
                }).expect("friend badge");
                assert!(hits[0].contains_rect(dot) && text(tabs[0].label).1.right() < dot.left());
                assert!(hits[1].contains_rect(badge) && text(tabs[1].label).1.right() < badge.left());
                assert!(badge.contains_rect(text("1240").1));
                // Change only the egui scale, never apply the native DPR a second time.
                assert!((dot.width() - 14.2 * s / 1.5).abs() < 0.01);
                assert!((badge.height() - 31.24 * s / 1.5).abs() < 0.01);
            }
        }
    }

    #[test]
    fn w52i_odin_home_zh_overflow_keeps_elided_ink_out_of_dot_lane() {
        let tabs = [
            SpTabItem { id: HomeTab::WhatsNew.id(), label: "好友在玩好友在玩好友在玩", count: None, unread_dot: true },
            SpTabItem { id: HomeTab::Friends.id(), label: "正在玩好友正在玩好友", count: Some(1240), unread_dot: false },
            SpTabItem { id: HomeTab::Recommended.id(), label: "好友好友好友好友好友好友", count: None, unread_dot: false },
        ];
        let family = w::font_bold(16.0).family;
        for (s, ppp) in [(1.0, 1.0), (1.5, 1.25)] {
            let ctx = w52i_home_tab_cjk_context();
            let mut textures = crate::test_textures::FrameTextures::default();
            let row = Rect::from_min_size(pos2(60.0, 80.0), vec2(108.0 * s, 48.0 * s));
            for i in [0, 1, 2, 1, 0] {
                let mut focus = Focus::default();
                let mut out = ctx.run_ui(w52i_home_tab_input(row, ppp), |ui| {
                    focus.current = Some(tabs[i].id);
                    focus.begin(ui, None, true);
                    assert_eq!(
                        draw_odin_home_tab_row(
                            ui, &mut focus, row, row, &tabs, 0, GlyphFamily::Xbox, s,
                            HomeTabRowStyle::RestingSimplifiedChinese,
                        ),
                        Some(i),
                    );
                    assert!(tabs.iter().all(|tab| focus.exists(tab.id)));
                });
                textures.finish(&mut out);
                let hit = ctx.read_response(tabs[i].id).unwrap().rect;
                assert!(row.expand(0.001).contains_rect(hit));
                assert!((hit.width() - row.width()).abs() < 0.001);
                let (label_clip, label) = out.shapes.iter().find_map(|shape| match &shape.shape {
                    Shape::Text(t) if t.galley.job.text.starts_with(tabs[i].label) => Some((shape.clip_rect, t)),
                    _ => None,
                }).expect("visible overflow tab label");
                assert!(label.galley.elided && label.galley.rows.len() == 1);
                assert_eq!(label.galley.job.sections[0].format.font_id.family, family);
                let visible_ink = label_clip.intersect(label.galley.mesh_bounds.translate(label.pos.to_vec2()));
                assert!(visible_ink.is_positive() && hit.expand(0.001).contains_rect(visible_ink));
                if i == 0 {
                    let dot = out.shapes.iter().find_map(|shape| match &shape.shape {
                        Shape::Circle(c) if c.fill == SpPalette::BLUE_8 => Some(c),
                        _ => None,
                    }).expect("visible overflow dot");
                    assert!(hit.contains_rect(Rect::from_center_size(dot.center, egui::Vec2::splat(dot.radius * 2.0))));
                    // The scissor must enforce the separation even for a glyph
                    // whose actual ink is wider than its measured advance.
                    assert!(label_clip.right() < dot.center.x - dot.radius);
                }
            }
        }
    }

    #[test]
    fn w17_odin_tab_pointer_and_shoulder_get_to_the_same_home_action() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let mut bp = BigPicture::default();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0));
        let view = Rect::from_min_max(pos2(0.0, 60.0), pos2(1920.0, 1020.0));
        let model = sample_home_model(HomeTab::WhatsNew);
        bp.focus.current = Some(model.carousel[0].focus_id);
        let mut step = |now: f64, events: Vec<egui::Event>, rb| {
            let mut action = None;
            let mut out = ctx.run_ui(egui::RawInput {
                screen_rect: Some(screen), events, time: Some(now), ..Default::default()
            }, |ui| {
                ui.set_clip_rect(view);
                bp.focus.begin(ui, None, false);
                (_, action) = draw_inner(&mut bp, ui, HomeDrawInput {
                    view, top: view.top(), scale: 1.5, now, lb: false, rb, start: false,
                    glyph_family: GlyphFamily::Xbox, reduced_motion: true, odin_recents: true,
                }, &model);
            });
            textures.finish(&mut out);
            action
        };
        assert_eq!(step(1.0, vec![], false), None);
        let clicked = ctx.read_response(HomeTab::Friends.id()).expect("live Home tab").rect.center();
        let button = |pressed| egui::Event::PointerButton {
            pos: clicked, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE,
        };
        step(1.1, vec![egui::Event::PointerMoved(clicked), button(true)], false);
        assert_eq!(step(1.2, vec![button(false)], false), Some(HomeAction::SelectTab(HomeTab::Friends)));
        assert_eq!(step(1.3, vec![], true), Some(HomeAction::SelectTab(HomeTab::Friends)));
    }

    #[test]
    fn w16_odin_featured_paint_matches_the_observed_active_size_without_moving_the_hit_rect() {
        let card = Rect::from_min_size(pos2(46.08, 504.0), vec2(324.0 * (460.0 / 215.0), 324.0));
        assert_eq!(odin_featured_painter_rect(card, 0.0, false), card);
        assert_eq!(odin_featured_painter_rect(card, 1.0, true), card);
        assert_eq!(odin_featured_painter_rect(card, f32::NAN, false), card);
        let tuned_input = odin_featured_painter_rect(card, 1.0, false);
        let shown = primitives::sp_capsule_card_rect(tuned_input, 1.0, false);
        let common = primitives::sp_capsule_card_rect(card, 1.0, false);
        assert!((shown.width() / card.width() - 1.025).abs() < 1e-4);
        assert!((common.width() / card.width() - 1.040).abs() < 1e-4);
        assert!(shown.center().distance(card.center()) < 0.001);
        assert!((shown.left() - 37.4).abs() < 0.1);
        assert!((shown.top() - 500.0).abs() < 0.1);
    }

    #[test]
    fn w102_calibrated_featured_card_keeps_css_bounds_through_shared_painter() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let card = sample_home_model(HomeTab::WhatsNew).carousel.remove(0);
        for (width, height, scroll) in [(1920.0, 1080.0, 0.0), (1280.0, 720.0, 30.0), (2560.0, 1440.0, 19.0)] {
            let screen = Rect::from_min_size(Pos2::ZERO, vec2(width, height));
            let css = width / 1353.5;
            let view = Rect::from_min_max(pos2(0.0, 40.0 * css), pos2(width,height - 41.5 * css));
            let layout = compute_home_carousel_layout_calibrated(screen, view, view.top()-scroll, 3, 0.0, css);
            let rect = layout.cards[0].rect;
            assert!((rect.width()/css - 480.5).abs() < 0.001);
            assert!((rect.height()/css - 224.5).abs() < 0.001);
            for reduced in [false, true] {
                paint::set_reduced_motion_ctx(&ctx, reduced);
                for glow in [0.0, 0.25, 0.75, 1.0] {
                    let hit = Hit { focused: glow > 0.0, activated: false, glow, response: None };
                    let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                        ui.set_clip_rect(view);
                        let shown = paint_carousel_game_capsule_with_art(
                            ui, rect, &card, home_capsule_art(true, true, true), &hit,
                            SpCapsuleStyle { glow_alpha: 0.35 * glow, sheen_e: 0.5, ring_sample: None },
                            css, None,
                        );
                        assert!(shown.min.distance(rect.min) < 0.001 && shown.max.distance(rect.max) < 0.001,
                            "CSS={rect:?}, painted={shown:?}, glow={glow}, reduced={reduced}");
                        assert!(shown.right() < layout.cards[1].rect.left(), "neighbor gap must survive focus animation");
                    });
                    textures.finish(&mut out);
                }
            }
        }
        assert!(matches!(home_capsule_art(true, true, false), HomeCapsuleArt::Featured));
        assert!(matches!(home_capsule_art(false, true, true), HomeCapsuleArt::OdinPortrait));
    }

    #[test]
    fn w16_odin_caption_scope_keeps_startup_scrolled_and_other_modes() {
        let view = Rect::from_min_size(pos2(0.0, 60.0), vec2(1920.0, 960.0));
        assert!(gamepad_recents_enabled(view, 1.0, true, true, false, || false));
        assert!(!gamepad_recents_enabled(view, 1.0, true, true, true, || false));
        assert!(!gamepad_recents_enabled(view, 1.0, true, false, false, || false));
        assert!(!gamepad_recents_enabled(view, 1.0, false, true, false, || false));
        assert!(gamepad_recents_enabled(Rect::from_min_size(Pos2::ZERO, vec2(800.0, 600.0)), 1.0, true, true, false, || false));
        assert!(!show_recents_heading(true, true, 0.0));
        assert!(show_recents_heading(false, true, 0.0));
        assert!(show_recents_heading(true, false, 0.0));
        assert!(show_recents_heading(true, true, 65.0));
    }



    use std::sync::Arc;

    struct W24PortraitLoader {
        portrait: String,
        local_portrait: Option<String>,
        header: String,
        hero: String,
        phase: std::sync::atomic::AtomicU8,
        calls: std::sync::Mutex<Vec<String>>,
    }

    impl W24PortraitLoader {
        fn new(app_id: AppId, phase: u8) -> Self {
            Self {
                portrait: art::capsule(app_id),
                header: art::header_for_locale(app_id, "english", false),
                hero: art::hero(app_id),
                local_portrait: None,
                phase: std::sync::atomic::AtomicU8::new(phase),
                calls: std::sync::Mutex::new(Vec::new()),
            }
        }
    }

    impl egui::load::TextureLoader for W24PortraitLoader {
        fn id(&self) -> &str { "w24-home-portrait-fixture" }

        fn load(
            &self, _: &egui::Context, uri: &str, _: egui::TextureOptions, _: egui::load::SizeHint,
        ) -> egui::load::TextureLoadResult {
            use egui::load::{LoadError,SizedTexture,TexturePoll};
            let phase=self.phase.load(std::sync::atomic::Ordering::Relaxed);
            let ready=|id,size| Ok(TexturePoll::Ready { texture: SizedTexture {
                id:egui::TextureId::User(id),size,
            }});
            if self.local_portrait.as_deref() == Some(uri) {
                self.calls.lock().unwrap().push(uri.into());
                ready(713, vec2(60.0, 90.0))
            } else if uri.starts_with(&self.portrait) {
                self.calls.lock().unwrap().push(uri.into());
                match phase {
                    0 => Ok(TexturePoll::Pending { size: None }),
                    1 | 3 => ready(710, vec2(360.0,540.0)),
                    _ => Err(LoadError::Loading("HTTP 404 fixture portrait".into())),
                }
            } else if uri.starts_with(&self.header) {
                self.calls.lock().unwrap().push(uri.into());
                if phase == 3 { Err(LoadError::Loading("HTTP 404 fixture header".into())) }
                else { ready(711,vec2(460.0,215.0)) }
            } else if uri.starts_with(&self.hero) {
                self.calls.lock().unwrap().push(uri.into());
                ready(712,vec2(380.0,202.0))
            } else {
                Err(LoadError::NotSupported)
            }
        }

        fn forget(&self, _: &str) {}
        fn forget_all(&self) {}
        fn byte_size(&self) -> usize { 0 }
    }

    #[test]
    fn featured_home_slot_only_requests_a_header_even_if_other_art_is_ready() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let mut card = sample_home_model(HomeTab::WhatsNew).carousel.remove(0);
        card.app_id = 982_701;
        let loader = Arc::new(W24PortraitLoader::new(card.app_id, 1));
        ctx.add_texture_loader(loader.clone());
        let card_rect = Rect::from_min_size(pos2(32.0, 24.0), vec2(460.0, 215.0));
        let hit = Hit { focused: false, activated: false, glow: 0.0, response: None };
        for (phase, missing_header) in [(1, false), (3, true)] {
            loader.phase.store(phase, std::sync::atomic::Ordering::Relaxed);
            loader.calls.lock().unwrap().clear();
            let mut out = ctx.run_ui(Default::default(), |ui| {
                paint_carousel_game_capsule(ui, card_rect, &card, HomeCapsuleArt::Featured,
                    &hit, SpCapsuleStyle::default(), 1.0);
            });
            textures.finish(&mut out);
            let calls = loader.calls.lock().unwrap();
            assert_eq!(calls.len(), 1);
            assert!(w::parse_sized(&calls[0]).is_some_and(|(url, cover, ..)|
                url == loader.header.as_str() && cover));
            assert_eq!(out.shapes.iter().any(|s|
                matches!(&s.shape, Shape::Text(t) if t.galley.text() == card.title)), missing_header);
        }
    }

    // Entirely synthetic registered-source receipt + texture loader. No
    // local_art::lookup, user art registry, file/cache access or network.
    const M29YG_OLD: &str = "file:///aurora-local-art/123456789abcdef0123456789abcdef0.png";
    const M29YG_NEW: &str = "file:///aurora-local-art/23456789abcdef0123456789abcdef01.png";
    const M29YG_STOCK: &str = "https://home-portrait-fixture.invalid/library_600x900.jpg";

    struct M29ygPortraitLoader {
        textures: [egui::TextureHandle; 3],
        phase: std::sync::atomic::AtomicU8,
        calls: std::sync::Mutex<Vec<String>>,
    }

    impl M29ygPortraitLoader {
        fn new(ctx: &egui::Context) -> Self {
            Self {
                textures: [Color32::RED, Color32::GREEN, Color32::BLUE].map(|color|
                    ctx.load_texture("m29yg synthetic portrait", egui::ColorImage::filled([8, 12], color),
                        egui::TextureOptions::LINEAR)),
                phase: std::sync::atomic::AtomicU8::new(0),
                calls: std::sync::Mutex::new(Vec::new()),
            }
        }
    }

    impl egui::load::TextureLoader for M29ygPortraitLoader {
        fn id(&self) -> &str { "m29yg-home-synthetic-portrait" }
        fn load(&self, _: &egui::Context, uri: &str, _: egui::TextureOptions,
            _: egui::load::SizeHint) -> egui::load::TextureLoadResult {
            use egui::load::{LoadError, SizedTexture, TexturePoll};
            let url = w::parse_sized(uri).map_or(uri, |(url, ..)| url);
            let slot = match url {
                M29YG_OLD => 0,
                M29YG_NEW => 1,
                M29YG_STOCK => 2,
                _ => return Err(LoadError::NotSupported),
            };
            self.calls.lock().unwrap().push(url.to_owned());
            let phase = self.phase.load(std::sync::atomic::Ordering::Relaxed);
            if (slot == 0 && phase == 1) || (slot == 1 && phase == 3)
                || (slot == 2 && phase != 6) {
                return Ok(TexturePoll::Pending { size: None });
            }
            // Deliberately still returns the old custom texture when asked
            // after retirement (simulating a cached sized alias).
            Ok(TexturePoll::Ready { texture: SizedTexture {
                id: self.textures[slot].id(), size: vec2(8.0, 12.0),
            } })
        }
        fn forget(&self, _: &str) {}
        fn forget_all(&self) {}
        fn byte_size(&self) -> usize { 0 }
    }

    fn m29yg_texture_painted(shape: &Shape, id: egui::TextureId) -> bool {
        match shape {
            Shape::Mesh(mesh) => mesh.texture_id == id,
            Shape::Rect(rect) => rect.brush.as_ref().is_some_and(|brush| brush.fill_texture_id == id),
            Shape::Vec(shapes) => shapes.iter().any(|shape| m29yg_texture_painted(shape, id)),
            _ => false,
        }
    }

    #[test]
    fn w53_m29yg_home_carousel_portrait_retire_and_replace_never_paints_old_custom() {
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1024.0, 900.0));
        let hit = Hit { focused: false, activated: false, glow: 0.0, response: None };
        let mut model = sample_home_model(HomeTab::WhatsNew);
        let card = &mut model.carousel[0];
        card.app_id = 983_703;
        card.title = "Synthetic current title".into();
        for mode in [HomeCapsuleArt::Portrait, HomeCapsuleArt::OdinPortrait] {
            let ctx = egui::Context::default();
            let mut textures = crate::test_textures::FrameTextures::default();
            let loader = Arc::new(M29ygPortraitLoader::new(&ctx));
            ctx.add_texture_loader(loader.clone());
            // Same source, same app across focus/size buckets and return;
            // OLD is intentionally included in retired lookup receipts.
            let source = Id::new("m29yg synthetic stock resolver");
            for (phase, width, registered, urls, expected) in [
                (0, 120., Some(M29YG_OLD), &[M29YG_OLD, M29YG_STOCK][..], Some(0)),
                (1, 180., Some(M29YG_OLD), &[M29YG_OLD, M29YG_STOCK][..], Some(0)),
                (2, 120., None, &[M29YG_OLD, M29YG_STOCK][..], None),
                (3, 180., Some(M29YG_NEW), &[M29YG_OLD, M29YG_NEW, M29YG_STOCK][..], None),
                (4, 180., Some(M29YG_NEW), &[M29YG_NEW, M29YG_STOCK][..], Some(1)),
                (5, 120., None, &[M29YG_NEW, M29YG_STOCK][..], None),
                (6, 120., None, &[M29YG_STOCK][..], Some(2)),
            ] {
                loader.phase.store(phase, std::sync::atomic::Ordering::Relaxed);
                loader.calls.lock().unwrap().clear();
                let lookup = gap15::CardArtLookup { urls: urls.iter().map(|s| (*s).to_owned()).collect(),
                    pending: if matches!(phase, 1 | 2 | 3 | 5) { gap15::CardArtProbe::Pending(source) }
                        else { gap15::CardArtProbe::Checked(source) } };
                let rect = Rect::from_min_size(pos2(24.0, 64.0), vec2(width, width * 1.5));
                let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen),
                    time: Some(f64::from(phase + 1)), ..Default::default() }, |ui| {
                    paint::set_reduced_motion_ctx(ui.ctx(), true);
                    assert_eq!(paint_carousel_game_capsule_with_base_lookup(
                        ui, rect, rect, card, mode, &hit, SpCapsuleStyle::default(),
                        if width > 120. { 1.5 } else { 1.0 }, 7, &lookup, |uri| registered == Some(uri)), rect);
                });
                textures.with_frame(&mut out, |frame, output| {
                    for (slot, (handle, color)) in loader.textures.iter().zip([Color32::RED, Color32::GREEN, Color32::BLUE]).enumerate() {
                        let painted = output.shapes.iter().any(|layer| m29yg_texture_painted(&layer.shape, handle.id()));
                        assert_eq!(painted, expected == Some(slot), "phase {phase}, slot {slot}");
                        let image = frame.image(handle.id()).expect("actual managed upload remains resident");
                        assert_eq!(image.pixels[0], color);
                    }
                    if expected.is_none() {
                        assert!(!flatten_clipped_shapes(&output.shapes).iter().any(|shape|
                            matches!(shape, Shape::Text(t) if t.galley.text() == card.title)),
                            "stock Pending must not flash title after custom retirement");
                    }
                });
                let calls = loader.calls.lock().unwrap();
                assert!(calls.iter().all(|url| !url.starts_with(HOME_CUSTOM_ART_PREFIX)
                    || registered == Some(url.as_str())), "requested retired custom: {calls:?}");
            }
        }
    }

    #[test]
    fn w53_m29yg_home_friends_retired_portrait_never_requests_cached_alias() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let loader = Arc::new(M29ygPortraitLoader::new(&ctx));
        ctx.add_texture_loader(loader.clone());
        let rect = Rect::from_min_size(pos2(48.0, 96.0), vec2(86.0, 129.0));
        let source = Id::new("m29yg synthetic friend stock resolver");
        for (phase, registered, urls, expected) in [
            (0, Some(M29YG_OLD), &[M29YG_OLD, M29YG_STOCK][..], Some(0)),
            (2, None, &[M29YG_OLD, M29YG_STOCK][..], None),
            (3, Some(M29YG_NEW), &[M29YG_OLD, M29YG_NEW, M29YG_STOCK][..], None),
            (4, Some(M29YG_NEW), &[M29YG_NEW, M29YG_STOCK][..], Some(1)),
            (5, None, &[M29YG_NEW, M29YG_STOCK][..], None),
            (6, None, &[M29YG_STOCK][..], Some(2)),
        ] {
            loader.phase.store(phase, std::sync::atomic::Ordering::Relaxed);
            loader.calls.lock().unwrap().clear();
            let lookup = gap15::CardArtLookup { urls: urls.iter().map(|s| (*s).to_owned()).collect(),
                pending: if matches!(phase, 2 | 3 | 5) { gap15::CardArtProbe::Pending(source) }
                    else { gap15::CardArtProbe::Checked(source) } };
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(Rect::from_min_size(
                Pos2::ZERO, vec2(1024.0, 900.0))), time: Some(f64::from(phase + 1)),
                ..Default::default() }, |ui| {
                let painted = paint_home_friend_portrait_with_lookup(ui, rect, &lookup, |uri| registered == Some(uri));
                assert_eq!(painted, expected.is_some());

            });
            textures.with_frame(&mut out, |frame, output| {
                for (slot, handle) in loader.textures.iter().enumerate() {
                    assert!(frame.image(handle.id()).is_some());
                    assert_eq!(output.shapes.iter().any(|layer| m29yg_texture_painted(&layer.shape, handle.id())),
                        expected == Some(slot), "phase {phase}, slot {slot}");
                }
                if expected.is_none() {
                    assert!(flatten_clipped_shapes(&output.shapes).iter().any(|s|
                        matches!(s, Shape::Rect(r) if r.rect == rect && r.fill == SpPalette::GREYNEUTRAL_2)));
                }
            });
            assert!(loader.calls.lock().unwrap().iter().all(|url| !url.starts_with(HOME_CUSTOM_ART_PREFIX)
                || registered == Some(url.as_str())));
        }
    }

    #[test]
    fn home_portrait_slots_never_request_header_while_pending_or_missing() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let app_id = 982_702;
        let loader = Arc::new(W24PortraitLoader::new(app_id, 0));
        ctx.add_texture_loader(loader.clone());
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0));
        let card = Rect::from_min_size(pos2(960.0, 504.0), vec2(216.0, 324.0));
        let mut model = sample_home_model(HomeTab::WhatsNew);
        let c = &mut model.carousel[0];
        c.app_id = app_id;
        c.title = "Actual title fallback".into();
        let hit = Hit { focused: false, activated: false, glow: 0.0, response: None };
        for mode in [HomeCapsuleArt::Portrait, HomeCapsuleArt::OdinPortrait] {
            // RE-8 Part B: phase 0 (Pending/Loading) paints dark matte ONLY (0 title flash);
            // phase 1 (Ready) paints the portrait texture; phase 2 (HTTP 404 Missing) paints title fallback.
            for (phase, title) in [(0, false), (1, false), (2, true)] {
                loader.phase.store(phase, std::sync::atomic::Ordering::Relaxed);
                loader.calls.lock().unwrap().clear();
                let mut out = ctx.run_ui(
                    egui::RawInput { screen_rect: Some(screen), ..Default::default() },
                    |ui| assert_eq!(paint_carousel_game_capsule(
                        ui, card, c, mode, &hit, SpCapsuleStyle::default(), 1.5,
                    ), card),
                );
                textures.finish(&mut out);
                let calls = loader.calls.lock().unwrap();
                assert_eq!(calls.len(), 1, "{calls:?}");
                assert!(w::parse_sized(&calls[0]).is_some_and(|(url, cover, ..)|
                    url == loader.portrait.as_str() && cover));
                assert_eq!(out.shapes.iter().any(|s|
                    matches!(&s.shape, Shape::Text(t) if t.galley.text() == c.title)), title);
            }
        }
    }

    #[test]
    fn real_home_requests_only_portrait_for_its_neighbour_without_moving_a_navigation() {
        let screen=Rect::from_min_size(Pos2::ZERO,vec2(1920.0,1080.0));
        let view=Rect::from_min_max(pos2(0.0,60.0),pos2(1920.0,1020.0));
        for (odin, scroll) in [(true, 0.0), (true, 32.0), (false, 0.0)] {
            let ctx=egui::Context::default();
            let mut textures = crate::test_textures::FrameTextures::default();
            let mut model=sample_home_model(HomeTab::WhatsNew);
            let c=&mut model.carousel[1];
            c.app_id=982_703;
            let app_id=c.app_id;
            let game=c.focus_id;
            let loader=Arc::new(W24PortraitLoader::new(app_id, 2));
            ctx.add_texture_loader(loader.clone());
            let mut bp=BigPicture::default();
            let mut action=None;
            prime_recents_confirm(&mut textures, &ctx, &mut bp, screen, view, screen, view.top() - scroll, 1.5, &model, game);
            let mut out=ctx.run_ui(
                egui::RawInput { screen_rect:Some(screen), time:Some(1.0), ..Default::default() },
                |ui| {
                    ui.set_clip_rect(screen);
                    bp.focus.current=Some(game);
                    bp.focus.begin(ui,None,true);
                    (_,action)=draw_inner(&mut bp,ui,HomeDrawInput {
                        view,top:view.top()-scroll,scale:1.5,now:1.0,
                        lb:false,rb:false,start:false,glyph_family:GlyphFamily::Xbox,
                        reduced_motion:true,odin_recents:odin,
                    },&model);
                },
            );
            textures.finish(&mut out);
            assert_eq!(action,Some(HomeAction::OpenGame(app_id)));
            let layout=if odin {compute_home_carousel_layout_with_gap(view,view.top()-scroll, model.carousel.len(),0.0,1.5,SpMetrics::CAROUSEL_CARD_GAP)}
                else {compute_home_carousel_layout(view,view.top()-scroll,model.carousel.len(),0.0,1.5)};
            assert_eq!(bp.focus.focused().unwrap().0, layout.cards[1].rect);
            let calls = loader.calls.lock().unwrap();
            assert!(calls.iter().any(|uri| uri.starts_with(&loader.portrait)));
            // RE-8 Part B: Home dual-aspect prefetch warms Header for adjacent slot 1 so
            // slot-0 <-> slot-1 switches hit resident GPU textures, while the portrait card
            // itself STILL never paints the wide Header texture (TextureId::User(711)) on 404.
            assert!(calls.iter().any(|uri| uri.starts_with(&loader.header)));
            let painted_header = flatten_clipped_shapes(&out.shapes).into_iter().any(|shape| match shape {
                Shape::Mesh(m) => m.texture_id == egui::TextureId::User(711),
                Shape::Rect(r) => r.brush.as_ref().is_some_and(|b| b.fill_texture_id == egui::TextureId::User(711)),
                _ => false,
            });
            assert!(!painted_header, "portrait slot must never paint wide Header fallback on 404");
        }
    }

    #[test]
    fn cold_home_prioritizes_visible_portrait_before_optional_header_warm() {
        use crate::bigpicture::startup_scheduler::StartupScheduler;

        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0));
        let view = Rect::from_min_max(pos2(0.0, 60.0), pos2(1920.0, 1020.0));
        let mut model = sample_home_model(HomeTab::WhatsNew);
        let card = &mut model.carousel[1];
        card.app_id = 982_704;
        let focus = card.focus_id;
        let loader = Arc::new(W24PortraitLoader::new(card.app_id, 1));
        ctx.add_texture_loader(loader.clone());
        let mut bp = BigPicture::default();
        let mut scheduler = StartupScheduler::new();
        for id in scheduler.poll_due_tasks(0) {
            assert!(scheduler.complete_task(id, 0));
        }

        // First paint, an offline return, and the visible draw on reconnect.
        // The only texture source is the fixture loader.
        let mut counts = Vec::new();
        for (ms, online) in [(10u32, true), (20, false), (30, true)] {
            let warm = scheduler.may_warm_home_art(online, true);
            let now = f64::from(ms) / 1_000.0;
            loader.calls.lock().unwrap().clear();
            let mut output = ctx.run_ui(egui::RawInput {
                screen_rect: Some(screen),
                time: Some(now),
                ..Default::default()
            }, |ui| {
                ui.set_clip_rect(screen);
                bp.focus.current = Some(focus);
                bp.focus.begin(ui, None, false);
                let _ = draw_inner_with_open_scope(
                    &mut bp, ui, HomeDrawInput {
                        view, top: view.top(), scale: 1.0, now,
                        lb: false, rb: false, start: false, glyph_family: GlyphFamily::Xbox,
                        reduced_motion: true, odin_recents: false,
                    },
                    &model, HomeBackdropStyle::Off, None, None, None, &[], false,
                    None, true, online, None, FavoriteRailView::default(), warm, HomeRecsNotice::default(),
                );
            });
            textures.finish(&mut output);
            let calls = loader.calls.lock().unwrap();
            let portraits = calls.iter().filter(|uri| uri.starts_with(&loader.portrait)).count();
            let headers = calls.iter().filter(|uri| uri.starts_with(&loader.header)).count();
            counts.push((portraits, headers));
            scheduler.observe_first_root_paint(u64::from(ms), true);
        }

        assert!(counts.iter().all(|(visible, _)| *visible > 0), "{counts:?}");
        assert_eq!((counts[0].1, counts[1].1), (0, 0), "{counts:?}");
        assert!(counts[2].1 > 0, "{counts:?}");
    }

    #[test]
    fn tb0_home_portrait_selects_density_without_a_wide_fallback() {
        let mut card = sample_home_model(HomeTab::WhatsNew).carousel.remove(1);
        card.app_id = 983_705;
        let catalog = [("standard/library_capsule.jpg", false), ("dense/library_capsule.jpg", true)].map(
            |(path, double_density)| art::CatalogPath {
                language: String::new(), path: path.into(), double_density, store_asset_mtime: None,
            },
        );
        art::replace_catalog(std::iter::once((card.app_id, catalog.as_slice())), || "english");
        let lang = client::ipc::preferred_steam_ui_language().unwrap_or_else(|| i18n::language().steam_name());
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0));
        let rect = Rect::from_min_size(pos2(960.0, 504.0), vec2(216.0, 324.0));
        let hit = Hit { focused: false, activated: false, glow: 0.0, response: None };
        // Focus zoom and panel DPR must never switch a Game Mode portrait
        // back to the low-density URL (or to wide artwork).
        for dpr in [1.0, 1.25, 2.0] {
            let ctx = egui::Context::default();
            let mut textures = crate::test_textures::FrameTextures::default();
            ctx.set_pixels_per_point(dpr);
            let mut fixture = W24PortraitLoader::new(card.app_id, 2);
            fixture.portrait = art::capsule_for_locale(card.app_id, lang, true);
            let candidates = art::candidate_urls(&fixture.portrait).unwrap();
            assert!(candidates[0].ends_with("/dense/library_capsule.jpg"));
            assert!(candidates.iter().all(|url| !url.contains("/header") && !url.contains("/library_hero")));
            let loader = Arc::new(fixture);
            ctx.add_texture_loader(loader.clone());
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                ui.set_clip_rect(screen);
                paint_carousel_game_capsule(ui, rect, &card, HomeCapsuleArt::OdinPortrait,
                    &hit, SpCapsuleStyle::default(), 1.0);
            });
            textures.finish(&mut out);
            let calls = loader.calls.lock().unwrap();
            assert_eq!(calls.len(), 1, "{calls:?}");
            assert!(w::parse_sized(&calls[0]).is_some_and(|(url, cover, ..)|
                url == loader.portrait.as_str() && cover));
            assert!(out.shapes.iter().any(|s| matches!(&s.shape, Shape::Text(t) if t.galley.text() == card.title)));
        }
    }

    #[test]
    fn tb0_home_portrait_painter_uses_current_owner_without_wide_fallback() {
        use std::time::{Duration, Instant};

        let root = tempfile::tempdir().unwrap();
        let grid = root.path().join("userdata/7/config/grid");
        std::fs::create_dir_all(&grid).unwrap();
        let mut card = sample_home_model(HomeTab::WhatsNew).carousel.remove(1);
        card.app_id = 983_704;
        let path = grid.join(format!("{}p.png", card.app_id));
        image::RgbImage::new(60, 90).save(&path).unwrap();
        let local_url = reqwest::Url::from_file_path(path).unwrap().to_string();
        let mut fixture = W24PortraitLoader::new(card.app_id, 1);
        fixture.local_portrait = Some(local_url.clone());
        let loader = Arc::new(fixture);
        let rt = tokio::runtime::Builder::new_current_thread().build().unwrap();
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        ctx.add_texture_loader(loader.clone());
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0));
        let rect = Rect::from_min_size(pos2(960.0, 504.0), vec2(216.0, 324.0));
        let hit = Hit { focused: false, activated: false, glow: 0.0, response: None };

        // Reuse the same UI context to catch stale artwork across an account switch.
        for (owner, expected) in [(7, local_url.as_str()), (8, loader.portrait.as_str())] {
            loader.calls.lock().unwrap().clear();
            let deadline = Instant::now() + Duration::from_secs(5);
            loop {
                let mut out = ctx.run_ui(
                    egui::RawInput { screen_rect: Some(screen), ..Default::default() },
                    |ui| {
                        ui.set_clip_rect(screen);
                        assert_eq!(paint_carousel_game_capsule_with_art(
                            ui, rect, &card, HomeCapsuleArt::OdinPortrait, &hit,
                            SpCapsuleStyle::default(), 1.5, Some((root.path(), rt.handle(), owner)),
                        ), rect);
                    },
                );
                textures.finish(&mut out);
                let calls = loader.calls.lock().unwrap();
                if !calls.is_empty() {
                    if owner == 7 {
                        assert!(matches!(ctx.try_load_bytes(&local_url), Ok(egui::load::BytesPoll::Ready { .. })),
                            "the live painter's local candidate must have real bytes, not just a URL");
                    }
                    assert!(calls.iter().all(|uri| if owner == 7 {
                        uri == expected // file:// requests use the original URI.
                    } else {
                        w::parse_sized(uri).is_some_and(|(url, cover, ..)| url == expected && cover)
                    }), "owner={owner} requests={calls:?}");
                    break;
                }
                drop(calls);
                assert!(Instant::now() < deadline, "portrait lookup did not finish for owner={owner}");
                std::thread::sleep(Duration::from_millis(5));
            }
        }
    }

    #[test]
    fn w29_idle_odin_portrait_scales_opaque_art_ink_without_touching_focus() {
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0));
        let card_rect = Rect::from_min_size(pos2(940.0, 504.0), vec2(216.0, 324.0));
        let mut model = sample_home_model(HomeTab::WhatsNew);
        let card = &mut model.carousel[1];
        card.app_id = 982_901;
        let subdued = Color32::from_gray(230);
        for (phase, mode, focused, glow, expect_color, texture_id) in [
            (1, HomeCapsuleArt::OdinPortrait, false, 0.0, subdued, 710),
            (1, HomeCapsuleArt::OdinPortrait, true, 0.0, Color32::WHITE, 710),
            (1, HomeCapsuleArt::OdinPortrait, false, 0.4, Color32::WHITE, 710),
            (1, HomeCapsuleArt::Portrait, false, 0.0, Color32::WHITE, 710),
        ] {
            let ctx = egui::Context::default();
            let mut textures = crate::test_textures::FrameTextures::default();
            let loader = Arc::new(W24PortraitLoader::new(card.app_id, phase));
            ctx.add_texture_loader(loader.clone());
            let hit = Hit { focused, activated: false, glow, response: None };
            let mut out = ctx.run_ui(
                egui::RawInput { screen_rect: Some(screen), ..Default::default() },
                |ui| {
                    paint_carousel_game_capsule(
                        ui, card_rect, card, mode, &hit, SpCapsuleStyle::default(), 1.5,
                    );
                },
            );
            textures.finish(&mut out);
            let prim = ctx.tessellate(out.shapes, out.pixels_per_point);
            let opaque: Vec<_> = prim.iter().flat_map(|p| match &p.primitive {
                egui::epaint::Primitive::Mesh(m) if m.texture_id == egui::TextureId::User(texture_id) => {
                    m.vertices.iter().filter(|v| v.color.a() == 255).collect::<Vec<_>>()
                }
                _ => Vec::new(),
            }).collect();
            assert!(opaque.iter().any(|v| v.color == expect_color), "phase={phase} focused={focused} glow={glow}");
            assert!(!opaque.iter().any(|v| v.color == if expect_color == subdued { Color32::WHITE } else { subdued }));
            if phase == 1 && glow == 0.0 {
                let uv = opaque.iter().fold(Rect::NOTHING, |r, v| r.union(Rect::from_min_max(v.uv, v.uv)));
                assert!(uv.left() < 0.02 && uv.top() < 0.02 && uv.right() > 0.98 && uv.bottom() > 0.98);
            }
            let calls = loader.calls.lock().unwrap();
            assert_eq!(calls.iter().filter(|u| u.starts_with(&loader.portrait)).count(), 1);
            assert!(!calls.iter().any(|u| u.starts_with(&loader.header)));
        }
    }

    #[test]
    fn w29_real_home_dims_only_ready_idle_portrait_without_changing_a() {
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0));
        let view = Rect::from_min_max(pos2(0.0, 60.0),pos2(1920.0, 1020.0));
        let mut model = sample_home_model(HomeTab::WhatsNew);
        model.carousel[1].app_id = 982_902;
        for (odin, scroll, target, expected) in [
            (true, 0.0, 0, Color32::from_gray(230)),
            (true, 0.0, 1, Color32::WHITE),
            (true, 40.0, 0, Color32::WHITE),
            (false, 0.0, 0, Color32::WHITE),
        ] {
            let mut bp = BigPicture::default();
            let ctx = egui::Context::default();
            let mut textures = crate::test_textures::FrameTextures::default();
            ctx.add_texture_loader(Arc::new(W24PortraitLoader::new(model.carousel[1].app_id, 1)));
            let mut action = None;
            prime_recents_confirm(&mut textures, &ctx, &mut bp, screen, view, screen, view.top() - scroll, 1.5, &model, model.carousel[target].focus_id);
            let mut out = ctx.run_ui(
                egui::RawInput { screen_rect: Some(screen), time: Some(1.0), ..Default::default() },
                |ui| {
                    ui.set_clip_rect(screen);
                    bp.focus.current = Some(model.carousel[target].focus_id);
                    bp.focus.begin(ui, None, true);
                    (_, action) = draw_inner(&mut bp, ui, HomeDrawInput {
                        view, top: view.top() - scroll, scale: 1.5, now: 1.0,
                        lb: false, rb: false, start: false, glyph_family: GlyphFamily::Xbox,
                        reduced_motion: true, odin_recents: odin,
                    }, &model);
                },
            );
            textures.finish(&mut out);
            assert_eq!(action, Some(HomeAction::OpenGame(model.carousel[target].app_id)));
            let prim = ctx.tessellate(out.shapes, out.pixels_per_point);
            let expected_pixels = prim.iter().any(|p| matches!(&p.primitive, egui::epaint::Primitive::Mesh(m)
                if m.texture_id == egui::TextureId::User(710) && m.vertices.iter().any(|v| v.color == expected)));
            assert!(expected_pixels, "odin={odin} scroll={scroll} target={target}");
        }
    }

    #[test]
    fn w28_ready_idle_odin_portrait_uses_single_pixel_keyline_without_touching_fallback() {
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0));
        let card_rect = Rect::from_min_size(pos2(900.0, 504.0), vec2(216.0, 324.0));
        let mut model = sample_home_model(HomeTab::WhatsNew);
        let card = &mut model.carousel[1];
        card.app_id = 982_801;
        let low = Color32::from_rgba_unmultiplied(6, 10, 14, 46);
        let old = Color32::from_rgba_unmultiplied(6, 10, 14, 115);
        for (phase, mode, focused, glow, wash, dpi, expected) in [
            (1, HomeCapsuleArt::OdinPortrait, false, 0.0, 0.0, 1.0, true),
            (1, HomeCapsuleArt::OdinPortrait, false, 0.0, 0.0, 2.0, true),
            (1, HomeCapsuleArt::OdinPortrait, true, 0.0, 0.0, 1.0, false),
            (1, HomeCapsuleArt::OdinPortrait, false, 0.35, 0.0, 1.0, false),
            (1, HomeCapsuleArt::OdinPortrait, false, 0.0, 0.2, 1.0, false),
            (0, HomeCapsuleArt::OdinPortrait, false, 0.0, 0.0, 1.0, false),
            (2, HomeCapsuleArt::OdinPortrait, false, 0.0, 0.0, 1.0, false),
            (1, HomeCapsuleArt::Portrait, false, 0.0, 0.0, 1.0, false),
        ] {
            let ctx = egui::Context::default();
            let mut textures = crate::test_textures::FrameTextures::default();
            ctx.set_pixels_per_point(dpi);
            let loader = Arc::new(W24PortraitLoader::new(card.app_id, phase));
            ctx.add_texture_loader(loader.clone());
            let hit = Hit { focused, activated: false, glow, response: None };
            let mut shown = card_rect;
            let mut out = ctx.run_ui(
                egui::RawInput { screen_rect: Some(screen), ..Default::default() },
                |ui| shown = paint_carousel_game_capsule(
                    ui, card_rect, card, mode, &hit,
                    SpCapsuleStyle { glow_alpha: wash, ..Default::default() }, 1.5,
                ),
            );
            textures.finish(&mut out);
            let ppp = out.pixels_per_point;
            assert!((ppp - dpi).abs() < 0.01, "expected physical DPI {dpi}, got {ppp}");
            let shapes = flatten_clipped_shapes(&out.shapes);
            let keylines: Vec<_> = shapes.iter().filter_map(|s| match s {
                Shape::Rect(r) if r.rect == shown && [low, old].contains(&r.stroke.color) => {
                    Some(r.stroke)
                }
                _ => None,
            }).collect();
            assert_eq!(keylines.len(), 1, "one existing edge, no duplicate drawing");
            assert_eq!(keylines[0].color, if expected { low } else { old });
            assert!((keylines[0].width - if expected { (1.0 / ppp).min(1.5) } else { 1.5 }).abs() < 0.01);
            let calls = loader.calls.lock().unwrap();
            assert_eq!(calls.iter().filter(|u| u.starts_with(&loader.portrait)).count(), 1);
            assert!(!calls.iter().any(|u| u.starts_with(&loader.header)));
        }
    }

    #[test]
    fn w28_real_home_paints_quiet_edge_only_for_ready_idle_odin_portrait() {
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0));
        let view = Rect::from_min_max(pos2(0.0, 60.0), pos2(1920.0, 1020.0));
        let mut model = sample_home_model(HomeTab::WhatsNew);
        model.carousel[1].app_id = 982_802;
        let low = Color32::from_rgba_unmultiplied(6, 10, 14, 46);
        for (odin, scroll, expect_edge) in [(true, 0.0, true), (true, 48.0, false), (false, 0.0, false)] {
            let ctx = egui::Context::default();
            let mut textures = crate::test_textures::FrameTextures::default();
            ctx.add_texture_loader(Arc::new(W24PortraitLoader::new(model.carousel[1].app_id, 1)));
            let mut bp = BigPicture::default();
            let mut action = None;
            prime_recents_confirm(&mut textures, &ctx, &mut bp, screen, view, screen, view.top() - scroll, 1.5, &model, model.carousel[0].focus_id);
            let mut out = ctx.run_ui(
                egui::RawInput { screen_rect: Some(screen), time: Some(1.0), ..Default::default() },
                |ui| {
                    ui.set_clip_rect(screen);
                    bp.focus.current = Some(model.carousel[0].focus_id);
                    bp.focus.begin(ui, None, true);
                    (_, action) = draw_inner(&mut bp, ui, HomeDrawInput {
                        view, top: view.top() - scroll, scale: 1.5, now: 1.0,
                        lb: false, rb: false, start: false, glyph_family: GlyphFamily::Xbox,
                        reduced_motion: true, odin_recents: odin,
                    }, &model);
                },
            );
            textures.finish(&mut out);
            assert_eq!(action, Some(HomeAction::OpenGame(model.carousel[0].app_id)));
            let shapes = flatten_clipped_shapes(&out.shapes);
            let quiet: Vec<_> = shapes.iter().filter_map(|s| match s {
                Shape::Rect(r) if r.stroke.color == low => Some(r.rect),
                _ => None,
            }).collect();
            assert_eq!(quiet.len(), usize::from(expect_edge), "odin={odin} scroll={scroll}");
            if let Some(rect) = quiet.first() {
                let layout = compute_home_carousel_layout_with_gap(
                    view, view.top(), model.carousel.len(), 0.0, 1.5, SpMetrics::CAROUSEL_CARD_GAP,
                );
                assert_eq!(*rect, layout.cards[1].rect);
                assert_eq!(bp.focus.focused().unwrap().0, layout.cards[0].rect);
            }
        }
    }

    #[test]
    fn w27_focused_odin_portrait_caption_follows_visible_art_and_only_marks_real_play() {
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0));
        let band = Rect::from_min_max(pos2(39.0, 838.0), pos2(1881.0, 922.0));
        let card_rect = Rect::from_min_size(pos2(1000.0, 505.0), vec2(216.0, 324.0));
        let painted = Rect::from_min_size(pos2(993.0, 497.0), vec2(230.0, 340.0));
        let art_title = "Portrait caption";
        let mut model = sample_home_model(HomeTab::WhatsNew);
        let card = &mut model.carousel[1];
        card.title = art_title.into();
        card.status_label = "Actual play status".into();
        card.friends_playing = 0;
        use crate::builtin::library::MainAction;
        for (running, installed, soundtrack, crop, ref_style, action, expected_icon, triangle) in [
            (false, true, false, false, true, Some(MainAction::Play), icons::PLAY, true),
            (true, false, false, false, true, Some(MainAction::Running), icons::PLAY, true),
            (false, false, false, false, true, Some(MainAction::Install), icons::DOWNLOAD, false),
            (false, true, true, false, true, Some(MainAction::StorePage), icons::SPEAKER_HIGH, false),
            (false, true, false, true, true, Some(MainAction::Play), icons::PLAY, false),
            (false, true, false, false, false, Some(MainAction::Play), icons::PLAY, false),
            // Installed metadata without a verified Play action is not authority.
            (false, true, false, false, true, None, icons::CLOCK, false),
            (false, true, false, false, true, Some(MainAction::Preparing), icons::CLOCK, false),
        ] {
            card.running = running;
            card.installed = installed;
            card.soundtrack = soundtrack;
            card.action = action;
            let shown = if crop { painted.translate(vec2(804.0, 0.0)) } else { painted };
            let actual = if crop { card_rect.translate(vec2(804.0, 0.0)) } else { card_rect };
            let style = if ref_style { HomeCaptionStyle::OdinPortrait(shown) } else { HomeCaptionStyle::Odin };
            let ctx = egui::Context::default();
            let mut textures = crate::test_textures::FrameTextures::default();
            let mut out = ctx.run_ui(
                egui::RawInput { screen_rect: Some(screen), ..Default::default() },
                |ui| paint_focused_carousel_label(ui.painter(), band, actual, card, 1.0, 1.5, style),
            );
            textures.finish(&mut out);
            let shapes = flatten_clipped_shapes(&out.shapes);
            let title = shapes.iter().find_map(|s| match s {
                Shape::Text(t) if t.galley.job.text == art_title => Some(t),
                _ => None,
            }).unwrap();
            if ref_style && !crop {
                assert!((title.pos.x - (painted.left() + 4.5)).abs() < 0.6, "{title:?}");
            } else if !crop {
                assert!((title.pos.x - card_rect.left()).abs() < 0.6);
            } else {
                assert!((title.pos.x - (band.right() - 360.0)).abs() < 0.6);
            }
            assert!(shapes.iter().any(|s| matches!(s, Shape::Text(t) if
                t.galley.job.text == card.status_label)));
            let paths: Vec<_> = shapes.iter().filter_map(|s| match s {
                Shape::Path(p) if p.fill == SpPalette::PLAY_GREEN && p.points.len() == 3 => Some(p),
                _ => None,
            }).collect();
            assert_eq!(paths.len(), usize::from(triangle));
            if let Some(path) = paths.first() {
                let center_y = band.top() + (30.0 + 9.5) * 1.5;
                assert_eq!(path.points[0].y, center_y - 7.5);
                assert_eq!(path.points[1].y, center_y);
                assert_eq!(path.points[2].y, center_y + 7.5);
                assert!(path.points.iter().all(|p| band.contains(*p)));
            }
            let existing = shapes.iter().any(|s| matches!(s, Shape::Text(t) if
                t.galley.job.text == expected_icon));
            assert_eq!(existing, !triangle);
        }
    }

    #[test]
    fn w27_real_home_uses_portrait_status_only_on_resting_odin_and_keeps_a_launch_target() {
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0));
        let view = Rect::from_min_max(pos2(0.0, 60.0), pos2(1920.0, 1020.0));
        let mut model = sample_home_model(HomeTab::WhatsNew);
        let card = &mut model.carousel[1];
        card.installed = true;
        card.running = false;
        card.soundtrack = false;
        let target = card.focus_id;
        let app = card.app_id;
        for (odin, scroll, expected) in [(true, 0.0, true), (true, 36.0, false), (false, 0.0, false)] {
            let mut bp = BigPicture::default();
            let ctx = egui::Context::default();
            let mut textures = crate::test_textures::FrameTextures::default();
            let mut action = None;
            prime_recents_confirm(&mut textures, &ctx, &mut bp, screen, view, screen, view.top() - scroll, 1.5, &model, target);
            let mut out = ctx.run_ui(
                egui::RawInput { screen_rect: Some(screen), time: Some(1.0), ..Default::default() },
                |ui| {
                    ui.set_clip_rect(screen);
                    bp.focus.current = Some(target);
                    bp.focus.begin(ui, None, true);
                    (_, action) = draw_inner(&mut bp, ui, HomeDrawInput {
                        view, top: view.top() - scroll, scale: 1.5, now: 1.0,
                        lb: false, rb: false, start: false, glyph_family: GlyphFamily::Xbox,
                        reduced_motion: true, odin_recents: odin,
                    }, &model);
                },
            );
            textures.finish(&mut out);
            assert_eq!(action, Some(HomeAction::OpenGame(app)));
            let shapes = flatten_clipped_shapes(&out.shapes);
            let count = shapes.iter().filter(|s| matches!(s, Shape::Path(p) if
                p.fill == SpPalette::PLAY_GREEN && p.points.len() == 3)).count();
            assert_eq!(count, usize::from(expected), "odin={odin} scroll={scroll}");
            let layout = if odin {
                compute_home_carousel_layout_with_gap(
                    view, view.top() - scroll, model.carousel.len(), 0.0, 1.5, SpMetrics::CAROUSEL_CARD_GAP,
                )
            } else {
                compute_home_carousel_layout(view, view.top() - scroll, model.carousel.len(), 0.0, 1.5)
            };
            assert_eq!(bp.focus.focused().unwrap().0, layout.cards[1].rect);
        }
    }

    #[test]
    fn w26_recent_long_cjk_title_elides_in_its_visible_gutter() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        ui::install_fonts(&ctx);
        let band = Rect::from_min_max(pos2(12.0, 220.0), pos2(450.0, 280.0));
        let card = Rect::from_min_max(pos2(300.0, 20.0), pos2(432.0, 220.0));
        let mut model = sample_home_model(HomeTab::WhatsNew);
        let card_data = &mut model.carousel[0];
        card_data.title = "长标题游戏".repeat(80);
        for style in [HomeCaptionStyle::OdinPortrait(card), HomeCaptionStyle::Legacy] {
            let mut out = ctx.run_ui(egui::RawInput {screen_rect:Some(Rect::from_min_size(Pos2::ZERO,vec2(480.0,320.0))),..Default::default()}, |ui| {
                paint_focused_carousel_label(ui.painter(),band,card,card_data,1.0,1.0,style);
            });
            textures.finish(&mut out);
            let (t, clip) = out.shapes.iter().find_map(|c| match &c.shape {
                Shape::Text(t) if t.galley.job.text == card_data.title => Some((t,c.clip_rect)),
                _ => None,
            }).expect("active title");
            assert!(t.galley.elided && band.contains_rect(clip));
            assert!(t.pos.x >= clip.left() && t.pos.x + t.galley.size().x <= clip.right() + 1.0);
        }
    }

    #[test]
    fn w23_featured_caption_follows_the_painted_edge_and_fits_a_title_beyond_the_art() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        ui::install_fonts(&ctx);
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0));
        let band = Rect::from_min_max(pos2(46.0, 828.0), pos2(1874.0, 906.0));
        let card = Rect::from_min_max(pos2(46.0, 504.0), pos2(740.0, 828.0));
        let shown = Rect::from_min_max(pos2(37.0, 500.0), pos2(749.0, 833.0));
        let mut model = sample_home_model(HomeTab::WhatsNew);
        let c = &mut model.carousel[0];
        c.status_label = "Actual play activity".into();
        let mut input_width = 0.0;
        let mut out = ctx.run_ui(
            egui::RawInput { screen_rect: Some(screen), ..Default::default() },
            |ui| {
                let p = ui.painter();
                let font = w::font_bold(SpTypography::MENU_ITEM * 1.5);
                let (sample, width) = (20..90).find_map(|n| {
                    let title = "W".repeat(n);
                    let width = p.layout_no_wrap(title.clone(), font.clone(), Color32::WHITE).size().x;
                    (width > card.width() + 12.0 && width < shown.width() + 38.0)
                        .then_some((title, width))
                }).expect("one-line title between the old and the observed width");
                c.title = sample;
                input_width = width;
                paint_focused_carousel_label(
                    p, band, card, c, 1.0, 1.5, HomeCaptionStyle::OdinFeatured(shown),
                );
            },
        );
        textures.finish(&mut out);
        let (title, clip) = out.shapes.iter().find_map(|clipped| match &clipped.shape {
            Shape::Text(t) if t.galley.job.text == c.title => Some((t, clipped.clip_rect)),
            _ => None,
        }).expect("title");
        assert!(!title.galley.elided, "measured title of {input_width}px was elided under the wider caption");
        assert!((title.pos.x - 41.5).abs() < 0.51);
        assert!(title.pos.x + title.galley.size().x > shown.right());
        assert!(title.pos.y >= band.top());
        assert_eq!(clip.top(), band.top());
        assert_eq!(clip.bottom(), band.bottom());
        assert!(clip.left() < band.left() && screen.contains_rect(clip));
    }

    #[test]
    fn w23_featured_caption_marks_only_real_play_actions_and_respects_horizontal_clip() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        ui::install_fonts(&ctx);
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0));
        let band = Rect::from_min_max(pos2(46.0, 828.0), pos2(1874.0, 906.0));
        let card = Rect::from_min_max(pos2(46.0, 504.0), pos2(740.0, 828.0));
        let shown = Rect::from_min_max(pos2(37.0, 500.0), pos2(749.0, 833.0));
        let mut model = sample_home_model(HomeTab::WhatsNew);
        let c = &mut model.carousel[0];
        c.title = "Evidence title".into();
        c.status_label = "Evidence status".into();
        c.running = false;
        c.friends_playing = 0;
        use crate::builtin::library::MainAction;
        for (installed, soundtrack, action, requested, scissor, expected, text_glyph) in [
            (true,false,Some(MainAction::Play),HomeCaptionStyle::OdinFeatured(shown),screen,true,None),
            (false,false,Some(MainAction::Install),HomeCaptionStyle::OdinFeatured(shown),screen,false,Some(icons::DOWNLOAD)),
            (true,true,Some(MainAction::StorePage),HomeCaptionStyle::OdinFeatured(shown),screen,false,Some(icons::SPEAKER_HIGH)),
            (true,false,Some(MainAction::Play),HomeCaptionStyle::Odin,screen,false,Some(icons::PLAY)),
            (true,false,Some(MainAction::Play),HomeCaptionStyle::OdinFeatured(shown),
                Rect::from_min_max(pos2(40.0, 0.0), screen.max),false,Some(icons::PLAY)),
            (true,false,None,HomeCaptionStyle::OdinFeatured(shown),screen,false,Some(icons::CLOCK)),
            (true,false,Some(MainAction::Syncing),HomeCaptionStyle::OdinFeatured(shown),screen,false,Some(icons::CLOCK)),
        ] {
            c.installed = installed;
            c.soundtrack = soundtrack;
            c.action = action;
            let mut out = ctx.run_ui(
                egui::RawInput { screen_rect: Some(screen), ..Default::default() },
                |ui| paint_focused_carousel_label(
                    &ui.painter().with_clip_rect(scissor), band, card, c, 1.0, 1.5, requested,
                ),
            );
            textures.finish(&mut out);
            let icon = out.shapes.iter().find_map(|clipped| match &clipped.shape {
                Shape::Path(path) if path.closed && path.points.len() == 3
                    && path.fill == SpPalette::PLAY_GREEN => Some((path, clipped.clip_rect)),
                _ => None,
            });
            assert_eq!(icon.is_some(), expected);
            let title = out.shapes.iter().find_map(|clipped| match &clipped.shape {
                Shape::Text(t) if t.galley.job.text == c.title => Some(t),
                _ => None,
            }).unwrap();
            if let Some((path, clip)) = icon {
                assert!(path.points.iter().all(|p| p.y > title.pos.y && clip.contains(*p)));
                assert!((path.points[1].y - 895.5).abs() < 0.01);
            }
            if let Some(glyph) = text_glyph {
                assert!(out.shapes.iter().any(|item| matches!(&item.shape,
                    Shape::Text(t) if t.galley.job.text == glyph && t.pos.y > title.pos.y)));
            }
            assert!(out.shapes.iter().any(|item| matches!(&item.shape,
                Shape::Text(t) if t.galley.job.text == c.status_label && t.pos.y > title.pos.y)));
        }
    }

    #[test]
    fn w53_home_cold_default_focus_paints_caption_on_first_witnessed_frame() {
        use crate::bigpicture::{focus::Dir, steam_skin_switch::ActiveSkin, Tab};
        use crate::builtin::library::MainAction;
        for lang in [i18n::Lang::English, i18n::Lang::SimplifiedChinese] {
            crate::builtin::with_language(lang, || {
                for initially_empty in [false, true] {
                    let ctx = egui::Context::default();
                    ctx.options_mut(|o| o.max_passes = std::num::NonZeroUsize::new(1).unwrap());
                    let mut textures = crate::test_textures::FrameTextures::default();
                    ui::install_fonts(&ctx);
                    let screen = Rect::from_min_size(Pos2::ZERO, vec2(960.0, 720.0));
                    let scale = 1.5;
                    let mut bp = BigPicture::default();
                    bp.skin.set_skin(ActiveSkin::SteamGameMode);
                    bp.tab = Tab::Home;
                    let mut model = sample_home_model(HomeTab::WhatsNew);
                    model.carousel.truncate(2);
                    for (i, c) in model.carousel.iter_mut().enumerate() {
                        c.installed = true; c.running = false; c.soundtrack = false; c.friends_playing = 0;
                        c.action = Some(MainAction::Play); c.recent_minutes = Some(60);
                        c.title = if i == 0 { "Fixture A" } else { "Fixture B" }.into();
                    }
                    let a = model.carousel[0].focus_id;
                    let b = model.carousel[1].focus_id;
                    let duration = t!("{time} past 2 weeks|steam-home", time=t!("{n} min", n=60));
                    let duration_text: &str = &duration;
                    let mut draw = |bp: &mut BigPicture, m: &HomeModel, now, dir, reduced, clip: Rect, events| {
                        let mut action = None;
                        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), time: Some(now),
                            focused: true, events, ..Default::default() }, |ui| {
                            ui.set_clip_rect(clip);
                            bp.preferred = None;
                            bp.focus.begin(ui, dir, false);
                            (_, action) = draw_inner_with_open_scope(bp, ui, HomeDrawInput {
                                view: screen, top: 0.0, scale, now, lb: false, rb: false, start: false,
                                glyph_family: GlyphFamily::Xbox, reduced_motion: reduced, odin_recents: true,
                            }, m, HomeBackdropStyle::Off, None, None, None, &[], false, Some((42,3)),
                                false, false, None, FavoriteRailView::default(), false, HomeRecsNotice::default());
                            // Same post-draw order as the host. Do not preselect the preferred card.
                            let first: Vec<_> = bp.preferred.into_iter().collect();
                            bp.focus.end(&first, go_to_library_id());
                        });
                        textures.finish(&mut out);
                        assert!(action.is_none(), "neither default focus nor navigation opens a game");
                        let band = compute_home_carousel_layout(screen, 0.0, m.carousel.len(), 0.0, scale).label_band_rect;
                        let rows: Vec<_> = out.shapes.iter().filter_map(|c| match &c.shape {
                            Shape::Text(t) if t.pos.y >= band.top() && t.pos.y < band.bottom()
                                && ["Fixture A", "Fixture B", duration_text].contains(&t.galley.job.text.as_str()) => {
                                    assert!(c.clip_rect.is_positive() && clip.contains_rect(c.clip_rect));
                                    Some((t.galley.job.text.to_string(), t.fallback_color, t.pos.y))
                                }
                            _ => None,
                        }).collect();
                        rows
                    };
                    if initially_empty {
                        let mut empty = model.clone();
                        empty.carousel.clear();
                        assert!(draw(&mut bp, &empty, 9.0, None, false, screen, vec![]).is_empty());
                        assert_eq!(bp.focus.current, Some(empty_go_to_library_id()));
                    }
                    assert!(draw(&mut bp, &model, 9.95, None, false, screen, vec![]).is_empty(),
                        "registration/hero is not a witnessed caption");
                    assert_eq!(bp.focus.current, Some(a), "host reconciled the real first card");
                    let first = draw(&mut bp, &model, 10.0, None, false, screen, vec![]);
                    assert_eq!(first.len(), 2, "both genuine caption rows");
                    assert_eq!(first[0].0, "Fixture A");
                    assert_eq!(first[1].0.as_str(), duration_text);
                    assert!(first[0].2 < first[1].2);
                    for now in [10.139, 10.640] {
                        assert_eq!(draw(&mut bp, &model, now, None, false, screen, vec![]), first,
                            "cold default has no hidden or partially faded interval");
                    }
                    assert!(draw(&mut bp, &model, 11.0, Some(Dir::Right), false, screen, vec![]).is_empty());
                    assert_eq!(bp.focus.current, Some(b), "actual d-pad move");
                    assert!(draw(&mut bp, &model, 11.139, None, false, screen, vec![]).is_empty());
                    assert!(draw(&mut bp, &model, 11.641, None, false, screen, vec![]).iter().any(|r| r.0 == "Fixture B"));
                    assert!(draw(&mut bp, &model, 12.0, Some(Dir::Left), true, screen, vec![]).iter().any(|r| r.0 == "Fixture A"));
                    assert_eq!(bp.focus.current, Some(a));
                    let cropped = Rect::from_min_max(screen.min, pos2(screen.right(), 48.0));
                    assert!(draw(&mut bp, &model, 13.0, None, false, cropped, vec![]).is_empty());
                    draw(&mut bp, &model, 14.0, None, false, screen,
                        vec![egui::Event::PointerMoved(pos2(2.0,2.0))]);
                    let tab = ctx.read_response(HomeTab::Friends.id()).expect("real lower tab hit rectangle").rect.center();
                    assert!(draw(&mut bp, &model, 15.0, None, false, screen, vec![egui::Event::PointerMoved(tab)]).is_empty());
                    assert_eq!(bp.focus.current, Some(HomeTab::Friends.id()), "same-pass lower hover wins without a click");
                }
            });
        }
    }

    #[test]
    fn w23_home_draw_selects_featured_caption_in_steady_view_without_moving_focus_or_action() {
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0));
        let view = Rect::from_min_max(pos2(0.0, 60.0), pos2(1920.0, 1020.0));
        for (odin,ready,scroll,expected) in [
            (true,true,0.0,true),(true,true,38.0,false),(true,false,0.0,false),(false,true,0.0,false),
        ] {
            let ctx = egui::Context::default();
            let mut textures = crate::test_textures::FrameTextures::default();
            ui::install_fonts(&ctx);
            let mut bp = BigPicture::default();
            let mut model = sample_home_model(HomeTab::WhatsNew);
            model.installed_ready = ready;
            model.carousel[0].title = "Stable title from the actual model".into();
            model.carousel[0].installed = true;
            let game = model.carousel[0].focus_id;
            let mut action = None;
            prime_recents_confirm(&mut textures, &ctx, &mut bp, screen, view, screen, view.top() - scroll, 1.5, &model, game);
            let mut out = ctx.run_ui(
                egui::RawInput { screen_rect: Some(screen), time: Some(1.0), ..Default::default() },
                |ui| {
                    ui.set_clip_rect(screen);
                    bp.focus.current = Some(game);
                    bp.focus.begin(ui, None, true);
                    (_,action)=draw_inner(&mut bp, ui, HomeDrawInput {
                        view, top: view.top()-scroll, scale:1.5, now:1.0,
                        lb:false,rb:false,start:false,glyph_family:GlyphFamily::Xbox,
                        reduced_motion:true,odin_recents:odin,
                    }, &model);
                },
            );
            textures.finish(&mut out);
            let layout = compute_home_carousel_layout(view, view.top()-scroll, model.carousel.len(), 0.0, 1.5);
            let clip=out.shapes.iter().find_map(|clipped| match &clipped.shape {
                Shape::Text(t) if t.galley.job.text == model.carousel[0].title
                    && t.pos.y >= layout.label_band_rect.top() => Some(clipped.clip_rect),
                _ => None,
            }).expect("caption below art, not the empty-cover fallback");
            // Wave 26 intersects the caption clip with [x, x + max_w], so the featured
            // caption starts left of label_band_rect.left() (~41.5px vs 46px) while
            // non-featured captions stay within label_band_rect.left().
            assert_eq!(clip.left() < layout.label_band_rect.left(), expected);
            let real = bp.focus.focused().expect("live selected card").0;
            assert_eq!(real,layout.cards[0].rect);
            assert_eq!(action,Some(HomeAction::OpenGame(model.carousel[0].app_id)));
        }
    }

    #[test]
    fn w16_odin_metadata_has_a_clean_title_and_keeps_the_actual_status_on_line_two() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0));
        let band = Rect::from_min_max(pos2(46.0, 828.0), pos2(1874.0, 906.0));
        let card_rect = Rect::from_min_max(pos2(46.0, 504.0), pos2(740.0, 828.0));
        for (installed, running, soundtrack, icon) in [
            (true, false, false, icons::PLAY),
            (false, false, false, icons::DOWNLOAD),
            (true, false, true, icons::SPEAKER_HIGH),
            (true, true, false, icons::PLAY),
        ] {
            let card = HomeCarouselCard {
                app_id: 1, focus_id: Id::unique("w16-fixture-app"), title: "Fixture game".into(),
                status_label: "Actual status".into(), recent_minutes: None, installed, running, soundtrack,
                action: Some(if soundtrack { crate::builtin::library::MainAction::StorePage } else if running { crate::builtin::library::MainAction::Running } else if installed { crate::builtin::library::MainAction::Play } else { crate::builtin::library::MainAction::Install }),
                options_available: true, friends_playing: 0,
            };
            let mut out = ctx.run_ui(
                egui::RawInput { screen_rect: Some(screen), ..Default::default() },
                |ui| paint_focused_carousel_label(
                    ui.painter(), band, card_rect, &card, 1.0, 1.5, HomeCaptionStyle::Odin,
                ),
            );
            textures.finish(&mut out);
            let texts: Vec<_> = out.shapes.iter().filter_map(|x|
                if let Shape::Text(t) = &x.shape { Some((t, x.clip_rect)) } else { None }).collect();
            let pick = |s| texts.iter().find(|(t, _)| t.galley.job.text == s).expect("text");
            let (title, clip) = pick("Fixture game");
            let (status, _) = pick("Actual status");
            let (lead, _) = pick(icon);
            assert!((title.pos.x - band.left()).abs() < 0.01);
            assert!(lead.pos.y > title.pos.y && status.pos.y > title.pos.y);
            assert!(lead.pos.x < status.pos.x);
            assert_eq!(clip.intersect(band), *clip);
        }
    }

    #[test]
    fn steam_home_focused_caption_uses_recent_duration_without_replacing_other_statuses() {
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0));
        let band = Rect::from_min_max(pos2(46.0, 828.0), pos2(1874.0, 906.0));
        let wide = Rect::from_min_max(pos2(46.0, 504.0), pos2(740.0, 828.0));
        let portrait = Rect::from_min_max(pos2(758.0, 504.0), pos2(974.0, 828.0));
        let duration = t!("{time} past 2 weeks|steam-home", time = t!("{n} min", n = 60));
        use crate::builtin::library::MainAction;
        for (rect, style, installed, running, soundtrack, action, friends, minutes, expects_duration) in [
            (wide, HomeCaptionStyle::OdinFeatured(wide), true, false, false, Some(MainAction::Play), 0, Some(60), true),
            (portrait, HomeCaptionStyle::OdinPortrait(portrait), true, false, false, Some(MainAction::Play), 0, Some(60), true),
            (wide, HomeCaptionStyle::OdinFeatured(wide), true, false, false, Some(MainAction::Play), 0, None, false),
            (wide, HomeCaptionStyle::OdinFeatured(wide), true, false, false, Some(MainAction::Play), 0, Some(0), false),
            (wide, HomeCaptionStyle::OdinFeatured(wide), true, true, false, Some(MainAction::Running), 0, Some(60), false),
            (wide, HomeCaptionStyle::OdinFeatured(wide), true, false, true, Some(MainAction::StorePage), 0, Some(60), false),
            (wide, HomeCaptionStyle::OdinFeatured(wide), false, false, false, Some(MainAction::Install), 0, Some(60), false),
            (wide, HomeCaptionStyle::OdinFeatured(wide), true, false, false, Some(MainAction::Play), 2, Some(60), false),
            (wide, HomeCaptionStyle::Legacy, true, false, false, Some(MainAction::Play), 0, Some(60), false),
            (wide, HomeCaptionStyle::OdinFeatured(wide), true, false, false, None, 0, Some(60), false),
            (wide, HomeCaptionStyle::OdinFeatured(wide), true, false, false, Some(MainAction::Syncing), 0, Some(60), false),
        ] {
            let ctx = egui::Context::default();
            let mut textures = crate::test_textures::FrameTextures::default();
            ui::install_fonts(&ctx);
            let mut model = sample_home_model(HomeTab::WhatsNew);
            let card = &mut model.carousel[0];
            card.installed = installed;
            card.running = running;
            card.soundtrack = soundtrack;
            card.action = action;
            card.friends_playing = friends;
            card.recent_minutes = minutes;
            let mut out = ctx.run_ui(
                egui::RawInput { screen_rect: Some(screen), ..Default::default() },
                |ui| paint_focused_carousel_label(ui.painter(), band, rect, card, 1.0, 1.5, style),
            );
            textures.finish(&mut out);
            let expected = if expects_duration {
                duration.clone()
            } else if friends > 0 {
                carousel_social_caption(running, &card.status_label, &t!("Friends playing right now: {n}", n = friends))
            } else {
                card.status_label.clone()
            };
            let text = out.shapes.iter().find_map(|item| match &item.shape {
                Shape::Text(text) if text.galley.job.text == expected
                    && item.clip_rect.top() >= band.top() && item.clip_rect.bottom() <= band.bottom() => Some(text),
                _ => None,
            }).expect("focused status in the existing caption gutter");
            if expects_duration {
                let job = &text.galley.job;
                let format = &job.sections[0].format;
                assert_eq!(format.font_id, w::font_bold(18.0));
                assert_eq!(format.line_height, Some(21.0));
                assert_eq!(format.extra_letter_spacing, 0.75);
                assert_eq!(job.wrap.max_rows, 1);
                assert!(job.wrap.break_anywhere);
                assert_eq!(job.wrap.overflow_character, Some('…'));
            } else {
                assert!(!out.shapes.iter().any(|item| matches!(&item.shape,
                    Shape::Text(text) if text.galley.job.text == duration)));
            }
        }
    }

    #[test]
    fn w16_odin_featured_focus_is_visible_inside_the_art_and_does_not_expand_the_clip() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let clip = Rect::from_min_max(pos2(45.0, 480.0), pos2(600.0, 950.0));
        let art = Rect::from_min_max(pos2(37.0, 500.0), pos2(747.0, 832.0));
        let view = Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 980.0));
        let mut out = ctx.run_ui(
            egui::RawInput { screen_rect: Some(view), ..Default::default() },
            |ui| {
                let before = ui.painter().with_clip_rect(clip);
                assert!(paint_odin_featured_focus(&before, art, 1.5));
                assert!(!paint_odin_featured_focus(&before, art.translate(vec2(0.0, 1000.0)), 1.5));
            },
        );
        textures.finish(&mut out);
        assert!(out.shapes.iter().any(|clipped| match &clipped.shape {
            Shape::Rect(stroke) => stroke.rect == art && stroke.stroke.width >= 1.0
                && stroke.stroke.color.a() == 190 && clipped.clip_rect == clip.intersect(art),
            _ => false,
        }));
    }

    #[test]
    fn w16_odin_home_draw_keeps_confirm_target_and_paints_the_observed_first_screen() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let mut bp = BigPicture::default();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0));
        let view = Rect::from_min_max(pos2(0.0, 60.0), pos2(1920.0, 1020.0));
        let model = sample_home_model(HomeTab::WhatsNew);
        assert!(model.installed_ready);
        let card = &model.carousel[0];
        let expected = compute_home_carousel_layout(view, view.top(), model.carousel.len(), 0.0, 1.5);
        let mut action = None;
        prime_recents_confirm(&mut textures, &ctx, &mut bp, screen, view, view, view.top(), 1.5, &model, card.focus_id);
        let mut output = ctx.run_ui(
            egui::RawInput { screen_rect: Some(screen), ..Default::default() },
            |ui| {
                ui.set_clip_rect(view);
                bp.focus.current = Some(card.focus_id);
                bp.focus.begin(ui, None, true);
                (_, action) = draw_inner(&mut bp, ui, HomeDrawInput {
                    view, top: view.top(), scale: 1.5, now: 1.0, lb: false, rb: false,
                    start: false, glyph_family: GlyphFamily::Xbox, reduced_motion: true,
                    odin_recents: true,
                }, &model);
            },
        );
        textures.finish(&mut output);
        assert_eq!(action, Some(HomeAction::OpenGame(card.app_id)));
        assert_eq!(ctx.read_response(card.focus_id).expect("live item").rect, expected.cards[0].rect);
        let shapes = flatten_clipped_shapes(&output.shapes);
        assert!(!shapes.iter().any(|shape| matches!(shape, Shape::Text(text)
            if text.galley.job.text == t!("Recent Games|home"))));
        assert!(shapes.iter().any(|shape| matches!(shape, Shape::Text(text)
            if text.galley.job.text == card.title && text.pos.y >= expected.label_band_rect.top()
               && (text.pos.x - expected.cards[0].rect.left()).abs() <= 15.0)));
    }

    #[test]
    fn w197_news_bands_win_and_sticky_strip_only_clips_the_feed() {
        let view = Rect::from_min_max(pos2(20.0, 76.0), pos2(1940.0, 1004.0));
        let g = gap16::NewsBands::fit(view.width(), 1.0).unwrap();
        let rail = NewsRail::layout(74.0, 1812.0, 1.5, Some(view), Some(g));
        assert_eq!((rail.left, rail.width, rail.card_w, rail.gap), (74.0, 1812.0, 570.0, 22.0));
        assert_eq!((rail.img_h, rail.meta_h, rail.date_h), (320.0, 58.0, 38.0));
        let flow = Rect::from_min_size(pos2(rail.left, 40.0), vec2(rail.width, g.tab_h));
        let (pinned, body) = rail.sticky_strip(flow, view, view);
        assert_eq!((pinned.top(), pinned.height(), body.top(), body.bottom()), (76.0, 90.0, 166.0, 1004.0));
        let normal = flow.translate(vec2(0.0, 300.0));
        assert_eq!(rail.sticky_strip(normal, view, view), (normal, view));
        let unbanded = NewsRail::layout(100.0, 1400.0, 1.5, Some(view), None);
        assert_eq!((unbanded.left, unbanded.width, unbanded.img_h, unbanded.meta_h),
            (74.0, 1866.0, 320.0, 183.0));
        assert_eq!(unbanded.card_w + unbanded.gap, 592.5);
        let legacy = NewsRail::layout(100.0, 1400.0, 1.5, None, None);
        assert_eq!((legacy.left, legacy.width, legacy.img_h), (100.0, 1400.0, 270.0));
        assert_eq!(legacy.sticky_strip(flow, view, view), (flow, view));
    }

    #[test]
    fn w52t_news_pill_focus_and_active_fill_are_distinct_inside_stable_hit_cells() {
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0));
        let row = Rect::from_min_size(pos2(54.0, 76.0), vec2(1812.0, 90.0));
        let tabs = [
            SpTabItem { id: HomeTab::WhatsNew.id(), label: "News", count: None, unread_dot: true },
            SpTabItem { id: HomeTab::Friends.id(), label: "Friends", count: Some(12), unread_dot: false },
            SpTabItem { id: HomeTab::Recommended.id(), label: "Recommended", count: None, unread_dot: false },
        ];
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let mut previous = None;
        for owned in [false, true] {
            let mut focus = Focus::default();
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                focus.current = owned.then_some(tabs[0].id);
                focus.begin(ui, None, false);
                assert_eq!(draw_odin_home_tab_row(ui, &mut focus, row, row, &tabs, 0,
                    GlyphFamily::Xbox, 1.5, HomeTabRowStyle::NewsPane), None);
            });
            textures.finish(&mut out);
            let hits: [Rect; 3] = std::array::from_fn(|i| ctx.read_response(tabs[i].id).unwrap().rect);
            assert_eq!(*previous.get_or_insert(hits), hits);
            assert!((hits[1].left() - hits[0].right() - 2.84).abs() < 0.01);
            let fill = if owned { Color32::WHITE } else { Color32::from_white_alpha(38) };
            let shapes = flatten_clipped_shapes(&out.shapes);
            let pill = shapes.iter().find_map(|c| match c {
                Shape::Rect(r) if r.fill == fill && r.rect.center().distance(hits[0].center()) < 0.01 => Some(r),
                _ => None,
            }).expect("active pane pill");
            assert!((pill.rect.height() - 48.28).abs() < 0.01);
            assert!(hits[0].contains_rect(pill.rect) && hits[0].height() > pill.rect.height());
            assert!(shapes.iter().any(|s| matches!(s, Shape::Circle(c)
                if c.fill == Color32::from_rgb(26, 159, 255)
                    && (c.radius * 2.0 - 14.2).abs() < 0.01)));
            let news_label_ink = if owned { Color32::from_rgb(35, 38, 46) } else { Color32::WHITE };
            let idle_ink = Color32::from_rgb(220, 222, 223);
            for (label, ink) in [("News", news_label_ink), ("Friends", idle_ink), ("12", idle_ink)] {
                assert!(shapes.iter().any(|s| matches!(s, Shape::Text(t)
                    if t.galley.job.text == label && t.fallback_color == ink)), "{label}");
            }
            let badge = shapes.iter().find_map(|s| match s {
                Shape::Rect(r) if r.fill == Color32::from_rgb(35, 108, 57)
                    && (r.rect.height() - 31.24).abs() < 0.01 => Some(r.rect),
                _ => None,
            }).expect("idle friend badge");
            assert!(hits[1].contains_rect(badge));
            assert_eq!(shapes.iter().filter(|s| matches!(s, Shape::Circle(c)
                if c.fill == idle_ink && badge.contains(c.center))).count(), 2);
            assert_eq!(shapes.iter().filter(|s| matches!(s, Shape::Path(p)
                if p.fill == idle_ink && p.points.iter().all(|&point| badge.contains(point))))
                .count(), 2);
        }
    }

    #[test]
    fn m29e_calibrated_news_focus_does_not_cover_art() {
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0));
        let view = Rect::from_min_max(pos2(0.0, 76.0), pos2(1920.0, 1020.0));
        let mut model = sample_home_model(HomeTab::WhatsNew);
        let live = w25_news_fixture(&mut model);
        let story = news_card_id(Some(&live), &model.news[0]);
        let rail = NewsRail::calibrated(54.0, 1812.0, 1.42);
        let ctx = egui::Context::default();
        ctx.data_mut(|d| d.insert_temp(home_news_live_id(), live));
        let mut bp = BigPicture::default();
        for (focused, press) in [(true, false), (true, true), (false, false)] {
            let mut action = None;
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                ui.set_clip_rect(view);
                bp.focus.current = focused.then_some(story);
                bp.focus.begin(ui, None, press);
                begin_home_open_frame(&bp, ui, view, HomeTab::WhatsNew, Some((1, 1)), 1.42, false, press);
                (_, action) = draw_whats_new_cards(rail, &mut bp, ui, 185.0, view, &model, true, 1.42);
            });
            crate::test_textures::finish_frame(&ctx, &mut out);
            assert_eq!(action, press.then_some(HomeAction::OpenNews(model.news[0].app_id, model.news[0].post_index)));
            let shapes = flatten_clipped_shapes(&out.shapes);
            assert!(shapes.iter().any(|s| matches!(s, Shape::Text(t) if t.galley.job.text == model.news[0].title)));
            assert!(!shapes.iter().any(|s| matches!(s, Shape::Text(t) if t.galley.job.text == model.news[0].summary)
                || matches!(s, Shape::Rect(r) if r.fill == Color32::from_black_alpha(190))));
        }
    }

    #[test]
    fn m29e_calibrated_news_date_stays_above_art_without_source() {
        let view = Rect::from_min_size(Pos2::ZERO, vec2(1000.0, 680.0));
        let rail = NewsRail::calibrated(32.0, 900.0, 1.0);
        let top = 75.0;
        let date = "Synthetic date";
        let source = "Game · Subtitle";
        for has_source in [false, true] {
            let ctx = egui::Context::default();
            let mut model = sample_home_model(HomeTab::WhatsNew);
            let event = &mut model.news[0];
            event.date_label = date.into();
            event.source_label = if has_source { source.into() } else { String::new() };
            let mut bp = BigPicture::default();
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(view), ..Default::default() }, |ui| {
                bp.focus.begin(ui, None, false);
                draw_whats_new_cards(rail, &mut bp, ui, top, view, &model, true, 1.0);
            });
            crate::test_textures::finish_frame(&ctx, &mut out);
            let shapes = flatten_clipped_shapes(&out.shapes);
            let positions = |label: &str| {
                shapes.iter().filter_map(|shape| match shape {
                    Shape::Text(t) if t.galley.job.text == label => Some(t.pos.y),
                    _ => None,
                }).collect::<Vec<_>>()
            };
            let date_y = positions(date);
            assert_eq!(date_y.len(), 1, "date cannot be dropped or painted again as a source");
            assert!(date_y[0] < top + rail.date_h);
            let source_y = positions(source);
            assert_eq!(source_y.len(), usize::from(has_source));
            assert!(source_y.iter().all(|&y| y > top + rail.date_h + rail.img_h));
        }
    }

    #[test]
    fn m29e_calibrated_news_loading_and_empty_keep_live_store_anchor() {
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0));
        let view = Rect::from_min_max(pos2(0.0, 76.0), pos2(1920.0, 1020.0));
        let ctx = egui::Context::default();
        let input = HomeDrawInput {
            view, top: 0.0, scale: 1.42, now: 1.0, lb: false, rb: false, start: false,
            glyph_family: GlyphFamily::SteamDeck, reduced_motion: true, odin_recents: true,
        };
        for (enabled, loading, have_recents) in [(true, true, true), (true, false, true), (true, false, false), (false, false, true)] {
            let mut bp = BigPicture::default();
            let mut model = sample_home_model(HomeTab::WhatsNew);
            model.news.clear();
            if !have_recents { model.carousel.clear(); }
            model.show_whats_new = enabled;
            model.news_loading = loading;
            for press in [false, true] {
                let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                    ui.set_clip_rect(view);
                    bp.focus.current = Some(news_store_id());
                    bp.focus.begin(ui, None, press);
                    let (_, action) = draw_lower_tabs(&mut bp, ui, &input, &model, 125.0, 1400.0,
                        None, None, Some(1.42), None, false, None, press, false, FavoriteRailView::default(), HomeRecsNotice::default());
                    assert_eq!(bp.focus.exists(news_store_id()), enabled);
                    assert_eq!(bp.steam_home_navigation.news_anchor.is_some(), enabled);
                    assert_eq!(action, (press && enabled).then_some(HomeAction::OpenStore));
                });
                crate::test_textures::finish_frame(&ctx, &mut out);
            }
        }
    }


    #[test]
    fn w53_m34n_live_friend_reorder_reveals_exact_previously_visible_id() {
        let key="steam-home-friends-online";
        let screen=Rect::from_min_size(Pos2::ZERO,vec2(1100.0,720.0));
        for variant in 0..4 {
            let ctx=egui::Context::default();
            let mut textures=crate::test_textures::FrameTextures::default();
            paint::set_reduced_motion_ctx(&ctx,true);
            let mut bp=BigPicture::default();
            bp.tab=crate::bigpicture::Tab::Home;
            bp.steam_home_tab=HomeTab::Friends;
            bp.page_focus_epoch=7;
            let mut model=sample_home_model(HomeTab::Friends);
            model.friend_owner=Some(7);
            model.friends=(1..=20).map(|steam_id|HomeFriendCard {
                steam_id,name:format!("Fixture {steam_id}"),status_text:String::new(),
                game_app_id:None,owns_game:false,avatar_hash:None,in_game:false,
            }).collect();
            let target=home_friend_row_id(&model.friends[8]);
            bp.focus.current=Some(target);
            let offset=8.0*216.0-20.0;
            bp.scroller(key).pos=offset;
            bp.scroller(key).target=offset;
            let session_id=friend_reader_session_key(&ctx);
            let mut frame=|bp:&mut BigPicture,model:&HomeModel,owner:SteamId,press:bool| {
                ctx.data_mut(|d|d.insert_temp(session_id,FriendReaderSession {
                    owner,launch:3,login:4,language:"english",
                }));
                let mut observed=None;
                let mut out=ctx.run_ui(egui::RawInput{screen_rect:Some(screen),focused:true,..Default::default()},|ui| {
                    ui.set_clip_rect(screen);
                    bp.focus.begin(ui,None,press);
                    let (_,action)=draw_friends_panel_calibrated(bp,ui,30.0,60.0,600.0,screen,model,1.0,None);
                    observed=Some((action,bp.focus.current,bp.focus.focused().map(|(rect,_)|rect)));
                    bp.focus.end(&[],HomeTab::Friends.id());
                });
                textures.finish(&mut out);
                observed.expect("real friend rail")
            };
            assert_eq!(frame(&mut bp,&model,7,false).0,None);
            let (action,focused,rect)=frame(&mut bp,&model,7,false);
            assert_eq!(action,None);
            assert_eq!(focused,Some(target));
            assert!(rect.is_some_and(|r|r.left()>=30.0&&r.right()<=630.0));
            if variant==1 {
                // Deliberately move the previously focused card out of view.
                bp.scroller(key).pos=offset+650.0;
                bp.scroller(key).target=offset+650.0;
                assert_eq!(frame(&mut bp,&model,7,false).0,None);
            }
            if variant==3 {model.friends.retain(|f|f.steam_id!=9);}
            model.friends.drain(0..4);
            if variant==2 {model.friend_owner=Some(8);}
            let before=bp.scroller(key).target;
            let (action,_,_)=frame(&mut bp,&model,model.friend_owner.unwrap(),true);
            assert_eq!(action,None,"old confirm on changed roster is never an action");
            if variant==0 {
                assert_eq!(bp.scroller(key).target,4.0*216.0);
                assert!(bp.scroller(key).target<before);
                assert_eq!(frame(&mut bp,&model,7,true).0,None,"held confirm stays retired");
                assert_eq!(frame(&mut bp,&model,7,false).0,None);
                let (action,focused,rect)=frame(&mut bp,&model,7,false);
                assert_eq!(action,None);
                assert_eq!(focused,Some(target));
                assert!(rect.is_some_and(|r|r.left()>=29.5&&r.right()<=630.5));
                assert_eq!(frame(&mut bp,&model,7,true).0,Some(HomeAction::OpenFriend(9)));
            } else {
                // No old-visible anchor, different owner, or removed target:
                // clamping is allowed but no passive reveal to index four.
                assert_ne!(bp.scroller(key).target,4.0*216.0);
            }
        }
    }

    #[test]
    fn w53_m34n_scaled_friend_members_keep_four_distinct_visible_targets() {
        let screen=Rect::from_min_size(Pos2::ZERO,vec2(1280.0,720.0));
        let ctx=egui::Context::default();
        let mut textures=crate::test_textures::FrameTextures::default();
        paint::set_reduced_motion_ctx(&ctx,true);
        let mut bp=BigPicture::default();
        bp.tab=crate::bigpicture::Tab::Home;
        bp.steam_home_tab=HomeTab::Friends;
        bp.page_focus_epoch=7;
        let mut model=sample_home_model(HomeTab::Friends);
        model.friend_owner=Some(7);
        let app=246;
        model.friends=(1..=6).map(|steam_id|HomeFriendCard{
            steam_id,name:format!("Fixture {steam_id} 合成好友名称 {}", "long bilingual ".repeat(8)),
            status_text:"Synthetic game".into(),game_app_id:Some(app),owns_game:false,
            avatar_hash:None,in_game:true,
        }).collect();
        let game=home_friend_row_id(&model.friends[0]);
        let target=home_playing_member_id(app,2);
        let hidden=home_playing_member_id(app,5);
        bp.focus.current=Some(target);
        let session_id=friend_reader_session_key(&ctx);
        ctx.data_mut(|d|d.insert_temp(session_id,FriendReaderSession{owner:7,launch:3,login:4,language:"english"}));
        let mut frame=|bp:&mut BigPicture,model:&HomeModel,scaled:bool,press:bool| {
            let mut result=None;
            let mut out=ctx.run_ui(egui::RawInput{screen_rect:Some(screen),focused:true,..Default::default()},|ui| {
                ui.set_clip_rect(screen);
                bp.focus.begin(ui,None,press);
                let (_,action)=if scaled {
                    draw_friends_panel(bp,ui,30.0,60.0,1100.0,screen,model,true,1.25)
                } else {
                    draw_friends_panel_calibrated(bp,ui,30.0,60.0,1100.0,screen,model,1.0,None)
                };
                let members=(1..=4).all(|id|bp.focus.exists(home_playing_member_id(app,id)));
                result=Some((action,bp.focus.current,bp.focus.focused().map(|(rect,_)|rect),
                    members,bp.focus.exists(game),bp.focus.exists(hidden)));
                bp.focus.end(&[],HomeTab::Friends.id());
            });
            textures.finish(&mut out);
            result.expect("real friend group")
        };
        assert_eq!(frame(&mut bp,&model,false,false).0,None);
        assert_eq!(frame(&mut bp,&model,false,false).1,Some(target));
        assert_eq!(frame(&mut bp,&model,true,true).0,None,"old layout confirm cannot open");
        assert_eq!(frame(&mut bp,&model,true,false).0,None);
        let stable=frame(&mut bp,&model,true,false);
        assert_eq!(stable.1,Some(target));
        assert!(stable.3&&stable.4&&!stable.5);
        let member2=stable.2.expect("member 2 has geometry");
        assert!(screen.contains_rect(member2));
        assert_eq!(frame(&mut bp,&model,true,true).0,Some(HomeAction::OpenFriend(2)));
        bp.focus.current=Some(game);
        let game_rect=frame(&mut bp,&model,true,false).2.expect("game hit");
        assert!(game_rect.bottom()<=member2.top(),"member target does not overlap game");
        assert_eq!(frame(&mut bp,&model,true,true).0,Some(HomeAction::OpenStoreApp(app)));
        bp.focus.current=Some(home_playing_member_id(app,3));
        let member3=frame(&mut bp,&model,true,false).2.expect("member 3 hit");
        assert!(member2.right()<member3.left()&&screen.contains_rect(member3));
        assert_eq!(frame(&mut bp,&model,true,true).0,Some(HomeAction::OpenFriend(3)));
        // Reorder within the rendered four. Old input is fenced, new A stays exact.
        model.friends.swap(1,2);
        assert_eq!(frame(&mut bp,&model,true,true).0,None);
        assert_eq!(frame(&mut bp,&model,true,false).0,None);
        assert_eq!(frame(&mut bp,&model,true,false).1,Some(home_playing_member_id(app,3)));
        assert_eq!(frame(&mut bp,&model,true,true).0,Some(HomeAction::OpenFriend(3)));
    }


    #[test]
    fn w53_m34n_scaled_friend_reorder_retires_old_touch_and_rearms_exact_member() {
        let ctx=egui::Context::default();
        let mut textures=crate::test_textures::FrameTextures::default();
        let screen=Rect::from_min_size(Pos2::ZERO,vec2(1100.0,720.0));
        paint::set_reduced_motion_ctx(&ctx,true);
        let mut bp=BigPicture::default();
        bp.tab=crate::bigpicture::Tab::Home;
        bp.steam_home_tab=HomeTab::Friends;
        bp.page_focus_epoch=7;
        let mut model=sample_home_model(HomeTab::Friends);
        model.friend_owner=Some(7);
        let app=246;
        model.friends=(1..=4).map(|steam_id|HomeFriendCard{
            steam_id,name:format!("Fixture {steam_id}"),status_text:"Synthetic game".into(),
            game_app_id:Some(app),owns_game:true,avatar_hash:None,in_game:true,
        }).collect();
        let id=home_playing_member_id(app,2);
        bp.focus.current=Some(id);
        let session_id=friend_reader_session_key(&ctx);
        ctx.data_mut(|d|d.insert_temp(session_id,FriendReaderSession{owner:7,launch:3,login:4,language:"english"}));
        let mut now=0.0;
        let mut frame=|bp:&mut BigPicture,model:&HomeModel,events:Vec<egui::Event>| {
            now+=0.1;
            let mut result=None;
            let mut out=ctx.run_ui(egui::RawInput{screen_rect:Some(screen),focused:true,time:Some(now),events,..Default::default()},|ui|{
                ui.set_clip_rect(screen);
                bp.focus.begin(ui,None,false);
                let (_,action)=draw_friends_panel(bp,ui,30.0,60.0,800.0,screen,model,true,1.25);
                result=Some((action,bp.focus.focused().map(|(rect,_)|rect)));
                bp.focus.end(&[],HomeTab::Friends.id());
            });
            textures.finish(&mut out);
            result.expect("real grouped rail")
        };
        let edge=|pos,pressed|vec![egui::Event::Touch{device_id:egui::TouchDeviceId(1),id:egui::TouchId(1),
            phase:if pressed{egui::TouchPhase::Start}else{egui::TouchPhase::End},pos,force:None},
            egui::Event::PointerMoved(pos),egui::Event::PointerButton{
                pos,button:egui::PointerButton::Primary,pressed,modifiers:egui::Modifiers::NONE}];
        assert_eq!(frame(&mut bp,&model,vec![]).0,None);
        let old=frame(&mut bp,&model,vec![]).1.expect("second visible member").center();
        assert_eq!(frame(&mut bp,&model,edge(old,true)).0,None);
        model.friends.swap(1,2);
        assert_eq!(frame(&mut bp,&model,edge(old,false)).0,None,"old rectangle now belongs to another member");
        bp.focus.current=Some(id);
        assert_eq!(frame(&mut bp,&model,vec![]).0,None);
        let new=frame(&mut bp,&model,vec![]).1.expect("exact member after reorder").center();
        assert!(new.x>old.x);
        assert_eq!(frame(&mut bp,&model,edge(new,true)).0,None);
        assert_eq!(frame(&mut bp,&model,edge(new,false)).0,Some(HomeAction::OpenFriend(2)));
    }

    #[test]
    fn m29e_friends_avatars_keep_distinct_native_focus_and_store_action() {
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 720.0));
        let ctx = egui::Context::default();
        let mut bp = BigPicture::default();
        let mut model = sample_home_model(HomeTab::Friends);
        let app = 246_u32;
        model.friends = (1..=6).map(|steam_id| HomeFriendCard {
            steam_id, name: format!("Fixture {steam_id}"), status_text: "Same synthetic game".into(),
            game_app_id: Some(app), owns_game: false, avatar_hash: None, in_game: true,
        }).collect();
        let game = home_friend_row_id(&model.friends[0]);
        let member = home_playing_member_id(app, 3);
        let hidden = home_playing_member_id(app, 5);
        assert!(model.friends_panel_focus(member));
        assert!(!model.friends_panel_focus(hidden));
        for (id, press, expected) in [
            (game, false, None),
            (game, true, Some(HomeAction::OpenStoreApp(app))),
            (member, false, None),
            (member, true, Some(HomeAction::OpenFriend(3))),
        ] {
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                bp.focus.current = Some(id);
                bp.focus.begin(ui, None, press);
                let (_, action) = draw_friends_panel_calibrated(&mut bp, ui, 30.0, 60.0, 1100.0, screen, &model, 1.0, None);
                assert_eq!(action, expected);
                assert!(bp.focus.exists(game) && bp.focus.exists(member));
                assert!(!bp.focus.exists(hidden));
                assert_eq!(bp.focus.current, Some(id));
            });
            crate::test_textures::finish_frame(&ctx, &mut out);
        }
    }

    #[test]
    fn m29e_recommendation_bands_have_independent_focus_scroll_and_routes() {
        use crate::bigpicture::focus::Dir;
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1200.0, 860.0));
        let card = |app_id, owned_play_next| HomeRecommendedCard {
            app_id, title: format!("Fixture {app_id}"), subtitle: String::new(), update_size: None, owned_play_next,
        };
        let play = home_recommendation_id(20, true);
        let store = home_recommendation_id(30, false);
        assert_ne!(home_recommendation_id(20, false), play);
        for (calibrated, bias) in [(true, 1.42), (false, 1.0)] {
            for (owned, stores) in [(true, false), (false, true), (true, true)] {
                let ctx = egui::Context::default();
                let mut bp = BigPicture::default();
                let mut model = sample_home_model(HomeTab::Recommended);
                model.recommended = [card(30, false), card(20, true), card(29, true), card(31, false)]
                    .into_iter().filter(|card| if card.owned_play_next { owned } else { stores }).collect();
                let first = if owned { play } else { store };
                let expected_first = if owned { HomeAction::OpenPlayNext(20) } else { HomeAction::OpenStoreRecommendation(30, false) };
                let frames = [
                    (None, false, first, None),
                    (None, true, first, Some(expected_first)),
                    (Some(Dir::Down), false, store, None),
                    (None, true, store, Some(HomeAction::OpenStoreRecommendation(30, false))),
                ];
                let mut y = [0.0; 2];
                bp.focus.current = Some(first);
                bp.scroller(HOME_PLAY_NEXT_RAIL).pos = 18.0;
                bp.scroller(HOME_PLAY_NEXT_RAIL).target = 18.0;
                for (i, (dir, press, id, expected)) in frames.into_iter().take(if owned && stores { 4 } else { 2 }).enumerate() {
                    let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                        bp.focus.begin(ui, dir, press);
                        let (height, action) = draw_recommended_panel(&mut bp, ui, 28.0, 49.0, 485.0,
                            screen, &model, calibrated, true, bias);
                        assert_eq!(action, expected);
                        assert_eq!(bp.focus.exists(play), owned);
                        assert_eq!(bp.focus.exists(store), stores);
                        assert_eq!(bp.focus.current, Some(id));
                        let (rect, _) = bp.focus.focused().expect("real row focus");
                        if i == 0 { y[0] = rect.top(); }
                        if i == 2 { y[1] = rect.top(); }
                        assert!(height > 0.0);
                    });
                    crate::test_textures::finish_frame(&ctx, &mut out);
                }
                if owned && stores {
                    assert!(y[1] > y[0], "Play Next and Store must register on different rows");
                }
                assert_eq!(bp.scroller(HOME_STORE_RECS_RAIL).pos, 0.0);
            }
        }
    }

    #[test]
    fn m45g_play_next_contact_retirement_requires_fresh_tap_on_same_app() {
        use egui::{Event, Modifiers, PointerButton};
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1200.0, 860.0));
        let ctx = egui::Context::default();
        let mut bp = BigPicture::default();
        let mut model = sample_home_model(HomeTab::Recommended);
        let app = 45_701;
        model.recommended = vec![HomeRecommendedCard {
            app_id: app, title: "Synthetic game".into(), subtitle: String::new(),
            update_size: None, owned_play_next: true,
        }];
        let pointer = pos2(120.0, 130.0);
        let edge = |pressed| vec![
            Event::PointerMoved(pointer),
            Event::PointerButton { pos: pointer, button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE },
        ];
        let mut render = |now, events, retire| {
            let mut action = None;
            let mut out = ctx.run_ui(egui::RawInput {
                screen_rect: Some(screen), time: Some(now), focused: true, events, ..Default::default()
            }, |ui| {
                ui.set_clip_rect(screen);
                bp.focus.begin(ui, None, false);
                if retire { retire_play_next_contacts(ui); }
                action = draw_recommended_panel(&mut bp, ui, 28.0, 49.0, 485.0,
                    screen, &model, true, true, 1.0).1;
                bp.focus.end(&[], HomeTab::Recommended.id());
            });
            crate::test_textures::finish_frame(&ctx, &mut out);
            action
        };
        assert_eq!(render(1.0, vec![Event::PointerMoved(pointer)], false), None);
        assert_eq!(render(1.016, edge(true), false), None);
        assert_eq!(render(1.032, edge(false), true), None, "retired scope, same visible AppID");
        let quick_contact = [edge(true), edge(false)].concat();
        assert_eq!(render(1.048, quick_contact, true), None, "same-pass old pixels cannot authorize a fresh release");
        assert_eq!(render(1.064, edge(true), false), None);
        assert_eq!(render(1.080, edge(false), false), Some(HomeAction::OpenPlayNext(app)));
    }

    #[test]
    fn m35k_recommended_paints_only_the_final_selected_card() {
        use egui::load::{LoadError, SizeHint, SizedTexture, TextureLoadResult, TextureLoader, TexturePoll};
        use egui::{Event, Modifiers, PointerButton, TextureOptions};

        struct RecommendationArtwork {
            headers: [String; 2],
            ready: std::sync::Mutex<[Option<SizedTexture>; 2]>,
        }

        impl TextureLoader for RecommendationArtwork {
            fn id(&self) -> &str { "m35k-recommendation-artwork" }
            fn load(&self, _: &egui::Context, uri: &str, _: TextureOptions, _: SizeHint)
                -> TextureLoadResult {
                let source = uri.split_once("#sir-fit=").map_or(uri, |(source, _)| source);
                let Some(i) = self.headers.iter().position(|header| header == source) else {
                    return Err(LoadError::NotSupported);
                };
                Ok(match self.ready.lock().unwrap()[i] {
                    Some(texture) => TexturePoll::Ready { texture },
                    None => TexturePoll::Pending { size: None },
                })
            }
            fn forget(&self, _: &str) {}
            fn forget_all(&self) {}
            fn byte_size(&self) -> usize { 0 }
        }

        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0));
        for text_pct in [100_u8, 150] {
            let css = home_calibrated_css_unit(screen, screen, 1.42, 1.0, text_pct);
            let calibrated = css.is_some();
            let s = css.unwrap_or(1.42 * f32::from(text_pct) / 100.0);
            let (card_w, img_h, meta_h, gap) = if calibrated {
                (300.0 * s, 169.0 * s, 49.0 * s, 12.0 * s)
            } else {
                (280.0 * s, 158.0 * s, 60.0 * s, SpMetrics::CAROUSEL_CARD_GAP * s)
            };
            let (left, top) = (28.0, 40.0);
            let width = 2.0 * card_w + gap - 32.0 * s; // B is partially visible.
            let row_top = top + 32.0 * s;
            let x = [left, left + card_w + gap];
            let pointer = x.map(|x| pos2(x + card_w / 2.0, row_top + img_h / 2.0));
            let touch = |pos, pressed| vec![
                Event::Touch {
                    device_id: egui::TouchDeviceId(1), id: egui::TouchId(1),
                    phase: if pressed { egui::TouchPhase::Start } else { egui::TouchPhase::End },
                    pos, force: None,
                },
                Event::PointerMoved(pos),
                Event::PointerButton {
                    pos, button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE,
                },
            ];
            for owned in [true, false] {
                let ctx = egui::Context::default();
                let mut textures = crate::test_textures::FrameTextures::default();
                let mut bp = BigPicture::default();
                let mut model = sample_home_model(HomeTab::Recommended);
                let apps = if owned { [35_750_015, 35_750_016] } else { [35_750_025, 35_750_026] };
                let ids = apps.map(|app| home_recommendation_id(app, owned));
                let titles = [
                    "甲：推荐给玩家的一段很长的合成游戏名称，用来检查同帧焦点和窄屏里的裁剪".repeat(3),
                    "Bravo: A deliberately long synthetic game title for a clipped final-focus card".repeat(3),
                ];
                model.recommended = apps.iter().zip(&titles).map(|(&app_id, title)| HomeRecommendedCard {
                    app_id, title: title.clone(), subtitle: String::new(), update_size: None, owned_play_next: owned,
                }).collect();

                // These real egui uploads use only small synthetic images. B
                // goes from pending to a wide image to a different portrait.
                let images = [
                    ([8, 4], Color32::RED),
                    ([12, 4], Color32::GREEN),
                    ([4, 12], Color32::BLUE),
                ];
                let handles = std::array::from_fn::<_, 3, _>(|i| ctx.load_texture(
                    format!("m35k-fixture-{i}"), egui::ColorImage::filled(images[i].0, images[i].1),
                    TextureOptions::LINEAR,
                ));
                let art = std::array::from_fn::<_, 3, _>(|i| SizedTexture {
                    id: handles[i].id(), size: vec2(images[i].0[0] as f32, images[i].0[1] as f32),
                });
                let loader = Arc::new(RecommendationArtwork {
                    headers: apps.map(art::header),
                    ready: std::sync::Mutex::new([Some(art[0]), None]),
                });
                ctx.add_texture_loader(loader.clone());
                bp.focus.current = Some(ids[0]);

                let mut render = |bp: &mut BigPicture, now, events, covered, selected: Option<usize>,
                                  b_art: Option<usize>| {
                    let mut action = None;
                    let mut out = ctx.run_ui(egui::RawInput {
                        time: Some(now), events, focused: true, screen_rect: Some(screen), ..Default::default()
                    }, |ui| {
                        ui.set_clip_rect(screen);
                        if covered { bp.focus.pause_frame(); }
                        else { bp.focus.begin(ui, None, false); }
                        action = draw_recommended_panel(bp, ui, left, top, width, screen,
                            &model, calibrated, false, s).1;
                        if !covered { bp.focus.end(&[], HomeTab::Recommended.id()); }
                    });
                    let selected_rect = textures.with_frame(&mut out, |frame, out| {
                        let Some(selected) = selected else { return None; };
                        assert_eq!(bp.focus.current, Some(ids[selected]));
                        let shapes = flatten_clipped_shapes(&out.shapes);
                        let selected_fill = if calibrated { Color32::from_rgb(56, 58, 65) }
                            else { SpPalette::GREYNEUTRAL_7 };
                        let ink: Vec<_> = shapes.iter().filter_map(|shape| match shape {
                            Shape::Rect(r) if r.fill == selected_fill && r.rect.width() >= card_w - 0.1
                                && r.rect.height() >= (if calibrated { meta_h } else { img_h + meta_h }) - 0.1
                                => Some(r.rect),
                            _ => None,
                        }).collect();
                        assert_eq!(ink.len(), 1, "one selected surface, pct={text_pct}, owned={owned}, t={now}");
                        assert!(ink[0].contains(pos2(pointer[selected].x, ink[0].center().y)));
                        if calibrated {
                            let borders: Vec<_> = out.shapes.iter().filter_map(|part| match &part.shape {
                                Shape::Rect(r) if r.stroke.color == Color32::from_white_alpha(190)
                                    && (r.stroke.width - 2.5 * s).abs() < 0.01 => Some((r.rect, part.clip_rect)),
                                _ => None,
                            }).collect();
                            assert_eq!(borders.len(), 1, "outgoing card cannot keep an outline");
                            assert!(borders[0].0.contains(pointer[selected]));
                            assert!((borders[0].1.right() - (left + width)).abs() < 0.1);
                        }
                        for (i, prefix) in ["甲：", "Bravo:"].into_iter().enumerate() {
                            assert!(out.shapes.iter().any(|part| matches!(&part.shape, Shape::Text(t)
                                if t.galley.job.text.starts_with(prefix)
                                    && (t.pos.x - x[i]).abs() < card_w * 0.2
                                    && (part.clip_rect.right() - (left + width)).abs() < 0.1)),
                                "each long title still belongs to its clipped card");
                        }
                        let meshes = ctx.tessellate(out.shapes.clone(), out.pixels_per_point);
                        for (i, tex) in art.iter().enumerate() {
                            let owner = if i == 0 { Some(0) } else if b_art == Some(i) { Some(1) } else { None };
                            let painted: Vec<_> = out.shapes.iter().filter_map(|part| match &part.shape {
                                Shape::Rect(r) if r.brush.as_ref().is_some_and(|b| b.fill_texture_id == tex.id)
                                    => Some((r.rect, part.clip_rect)),
                                Shape::Mesh(m) if m.texture_id == tex.id => Some((m.calc_bounds(), part.clip_rect)),
                                _ => None,
                            }).collect();
                            assert_eq!(painted.len(), usize::from(owner.is_some()), "texture {i} t={now}");
                            let mesh: Vec<_> = meshes.iter().filter_map(|part| match &part.primitive {
                                egui::epaint::Primitive::Mesh(m) if m.texture_id == tex.id
                                    => Some((m, part.clip_rect)),
                                _ => None,
                            }).collect();
                            assert_eq!(!mesh.is_empty(), owner.is_some());
                            if let Some(owner) = owner {
                                assert!(frame.image(tex.id).is_some(), "real uploaded texture");
                                assert!(painted[0].0.contains(pointer[owner]));
                                assert!((painted[0].1.right() - (left + width)).abs() < 0.1);
                                assert!(mesh.iter().all(|(m, clip)| {
                                    !m.vertices.is_empty()
                                        && m.vertices.iter().all(|v| (v.pos.x - pointer[owner].x).abs() < card_w * 0.7)
                                        && (clip.right() - (left + width)).abs() < 0.1
                                }), "the real textured mesh cannot move to another card or escape the shelf");
                                // The 2:1/3:1 sources crop on X; the new 1:3 source crops on Y.
                                let min_uv = mesh.iter().flat_map(|(m, _)| &m.vertices).map(|v| v.uv)
                                    .fold(pos2(1.0, 1.0), |min, uv| pos2(min.x.min(uv.x), min.y.min(uv.y)));
                                assert!(if i == 2 { min_uv.y > 0.35 && min_uv.x < 0.01 }
                                    else { min_uv.x > 0.03 && min_uv.y < 0.01 }, "center crop belongs to the current image");
                            }
                        }
                        Some(ink[0])
                    });
                    (action, selected_rect)
                };

                assert_eq!(render(&mut bp, 1.0, vec![Event::PointerMoved(pointer[0])], false, Some(0), None).0, None);
                // Earliest card A was painted in a complete prior frame. This
                // hover moves to later-enumerated B without activation.
                assert_eq!(render(&mut bp, 2.0, vec![Event::PointerMoved(pointer[1])], false, Some(1), None).0, None);
                loader.ready.lock().unwrap()[1] = Some(art[1]);
                assert_eq!(render(&mut bp, 2.1, vec![], false, Some(1), Some(1)).0, None);
                let settled = render(&mut bp, 3.0, vec![], false, Some(1), Some(1));
                loader.ready.lock().unwrap()[1] = Some(art[2]);
                assert_eq!(render(&mut bp, 4.0, vec![], false, Some(1), Some(2)), settled,
                    "replacement art cannot restart selected geometry without a focus change");
                assert_eq!(render(&mut bp, 5.0, vec![Event::PointerMoved(pointer[0])], false, Some(0), Some(2)).0, None);

                // A real down followed by a covered up cannot activate.
                assert_eq!(render(&mut bp, 5.1, touch(pointer[0], true), false, None, None).0, None);
                assert_eq!(render(&mut bp, 5.2, touch(pointer[0], false), true, None, None).0, None);
                assert_eq!(render(&mut bp, 5.3, vec![], false, Some(0), Some(2)).0, None);
                assert_eq!(render(&mut bp, 5.4, touch(pointer[0], false), false, None, None).0, None);
                assert_eq!(render(&mut bp, 5.6, touch(pointer[0], true), false, None, None).0, None);
                let open = if owned { HomeAction::OpenPlayNext(apps[0]) }
                    else { HomeAction::OpenStoreRecommendation(apps[0], false) };
                assert_eq!(render(&mut bp, 5.7, touch(pointer[0], false), false, Some(0), Some(2)).0,
                    Some(open), "a fresh tap still routes to A's exact AppID");
            }
        }
    }

    #[test]
    fn w197_news_preview_paints_only_the_visible_art_with_real_nonempty_text() {
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0));
        let clip = Rect::from_min_max(pos2(0.0, 166.0), pos2(1920.0, 1004.0));
        let art = Rect::from_min_size(pos2(54.0, 135.0), vec2(570.0, 320.0));
        for (focus, odin, summary, offset, expected) in [
            (true, true, "Real entry", 0.0, true), (false, true, "Real entry", 0.0, false),
            (true, false, "Real entry", 0.0, false), (true, true, " ", 0.0, false),
            (true, true, "Real entry", -450.0, false),
        ] {
            let target = art.translate(vec2(0.0, offset));
            let rail = NewsRail::layout(54.0, 1812.0, 1.5, odin.then_some(screen), None);
            let ctx = egui::Context::default();
            let mut textures = crate::test_textures::FrameTextures::default();
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                rail.paint_reader(ui.painter(), target, clip, summary, focus, 1.5);
            });
            textures.finish(&mut out);
            let visible = target.intersect(clip);
            let labels = out.shapes.iter().filter(|c| matches!(&c.shape, Shape::Text(t)
                if t.galley.job.text == "Real entry" && c.clip_rect == visible)).count();
            let washes = out.shapes.iter().filter(|c| matches!(&c.shape, Shape::Rect(r)
                if r.fill == Color32::from_black_alpha(190) && r.rect == target && c.clip_rect == visible)).count();
            assert_eq!((labels, washes), (usize::from(expected), usize::from(expected)));
        }
    }

    #[test]
    fn w12_empty_loading_or_disabled_news_does_not_hide_independent_local_shelves() {
        let mut model = sample_home_model(HomeTab::WhatsNew);
        model.news.clear();
        model.updates = vec![HomeRecommendedCard { app_id: 42, title: "Local update".into(),
            subtitle: String::new(), update_size: None, owned_play_next: true }];
        model.popular.clear();
        for enabled in [false, true] {
            for loading in [false, true] {
                model.show_whats_new = enabled;
                model.news_loading = loading;
                assert_eq!(model.news_continuations().map(|(key, cards, _)| (key, cards[0].app_id))
                    .collect::<Vec<_>>(), vec![(NEWS_UPDATES, 42)]);
            }
        }
        model.active_tab = HomeTab::Friends;
        assert_eq!(model.news_continuations().count(), 0);
    }

    #[test]
    fn w12_refresh_is_available_only_in_an_owned_refreshable_friend_scope() {
        let mut model = sample_home_model(HomeTab::Friends);
        let language = i18n::language().steam_name();
        let id = Id::unique(("steam-home-refresh-activity", 30_u64, language));
        model.friend_owner = Some(30);
        for status in [HomeFriendActivity::Unavailable, HomeFriendActivity::Ready(Vec::new())] {
            model.friend_activity = status;
            assert!(model.friends_panel_focus(id));
        }
        for status in [HomeFriendActivity::Offline, HomeFriendActivity::Inactive, HomeFriendActivity::Loading] {
            model.friend_activity = status;
            assert!(!model.friends_panel_focus(id));
        }
        model.friend_activity = HomeFriendActivity::Unavailable;
        model.friend_owner = Some(31);
        assert!(!model.friends_panel_focus(id));
    }

    #[test]
    fn w197_news_continuation_preserves_band_focus_and_routes_the_live_app() {
        let view = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0));
        for (key, wide, owned) in [(NEWS_UPDATES, false, true), (NEWS_POPULAR, true, false),
            (NEWS_POPULAR, true, true)] {
            let ctx = egui::Context::default();
            let mut textures = crate::test_textures::FrameTextures::default();
            let mut bp = BigPicture::default();
            let mut model = sample_home_model(HomeTab::WhatsNew);
            let card = HomeRecommendedCard { app_id: 42, title: "Library title".into(),
                subtitle: "Local metadata".into(), update_size: None, owned_play_next: owned };
            let id = Id::unique((key, card.app_id));
            assert!(!model.news_feed_focus(id));
            let items = if wide { &mut model.popular } else { &mut model.updates };
            items.push(card);
            assert!(model.news_feed_focus(id));
            let items = if wide { &model.popular } else { &model.updates };
            let rail = NewsRail::layout(54.0, 1812.0, 1.5, Some(view), gap16::NewsBands::fit(1920.0, 1.0));
            let mut result = None;
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(view), ..Default::default() }, |ui| {
                bp.focus.current = Some(id);
                bp.focus.begin(ui, None, true);
                (_, result) = news_continuation(&mut bp, ui, rail, 100.0, view, key, "Section", items, wide, 1.5);
            });
            textures.finish(&mut out);
            assert_eq!(result, Some(if key == NEWS_POPULAR { HomeAction::OpenStoreRecommendation(42, owned) }
                else if owned { HomeAction::OpenGame(42) } else { HomeAction::OpenStoreApp(42) }));
        }
    }

    #[test]
    fn recent_update_metadata_paints_date_and_optional_size_as_distinct_labels() {
        let view = Rect::from_min_size(Pos2::ZERO, vec2(1200.0, 640.0));
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        ui::install_fonts(&ctx);
        let mut bp = BigPicture::default();
        let rail = NewsRail::calibrated(38.0, 1100.0, 1.0);
        let date = "2026/12/27";
        for size in [Some("103.6 MB"), None] {
            let cards = [HomeRecommendedCard {
                app_id: 42,
                title: "Title / Subtitle".into(),
                subtitle: date.into(),
                update_size: size.map(str::to_owned),
                owned_play_next: true,
            }];
            let mut out = ctx.run_ui(
                egui::RawInput { screen_rect: Some(view), ..Default::default() },
                |ui| {
                    bp.focus.begin(ui, None, false);
                    news_continuation(&mut bp, ui, rail, 100.0, view, NEWS_UPDATES,
                        "Recently updated", &cards, false, 1.0);
                },
            );
            textures.finish(&mut out);
            let shapes = flatten_clipped_shapes(&out.shapes);
            let find = |label: &str| shapes.iter().find_map(|shape| match shape {
                Shape::Text(text) if text.galley.job.text == label => Some(text),
                _ => None,
            });
            assert!(find("Title / Subtitle").is_some());
            let date_text = find(date).expect("full localized date, including slashes");
            assert_eq!(date_text.fallback_color, Color32::from_rgb(139, 146, 154));
            let size_text = find("103.6 MB");
            assert_eq!(size_text.is_some(), size.is_some());
            if let Some(size_text) = size_text {
                assert_eq!(size_text.fallback_color, SpPalette::FIELD_LABEL);
                assert!(date_text.pos.x > size_text.pos.x);
            }
        }
    }

    #[test]
    fn w197_news_reader_uses_real_summary_preserves_date_band_and_post_id() {
        let view = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0));
        for (focused, odin, banded, summary, expected) in [
            (true, true, true, "Live event summary", true), (true, true, false, "Live event summary", true),
            (false, true, true, "Live event summary", false), (true, false, false, "Live event summary", false),
            (true, true, true, " ", false),
        ] {
            let ctx = egui::Context::default();
            let mut textures = crate::test_textures::FrameTextures::default();
            let mut bp = BigPicture::default();
            let mut model = sample_home_model(HomeTab::WhatsNew);
            model.news[0].summary = summary.into();
            model.news[0].post_index = 9;
            let live = w25_news_fixture(&mut model);
            let post = &model.news[0];
            let id = news_card_id(Some(&live), post);
            ctx.data_mut(|d| d.insert_temp(home_news_live_id(), live));
            let bands = banded.then(|| gap16::NewsBands::fit(1920.0, 1.0).unwrap());
            let rail = NewsRail::layout(54.0, 1812.0, 1.5, odin.then_some(view), bands);
            let mut action = None;
            let mut render = |press| ctx.run_ui(egui::RawInput { screen_rect: Some(view), ..Default::default() }, |ui| {
                bp.focus.current = focused.then_some(id);
                bp.focus.begin(ui, None, press);
                begin_home_open_frame(&bp, ui, view, HomeTab::WhatsNew, Some((1, 1)), 1.5, false, press);
                (_, action) = draw_whats_new_panel(rail, &mut bp, ui, 100.0, view, &model, true, 1.5);
            });
            let mut warmup = render(false);
            textures.finish(&mut warmup);
            let mut out = render(focused);
            textures.finish(&mut out);
            assert_eq!(action, focused.then_some(HomeAction::OpenNews(post.app_id, 9)));
            let shapes = flatten_clipped_shapes(&out.shapes);
            assert_eq!(shapes.iter().any(|s| matches!(s, Shape::Text(t)
                if t.galley.job.text == "Live event summary")), expected);
            if banded {
                assert!(shapes.iter().any(|s| matches!(s, Shape::Text(t)
                    if t.galley.job.text == post.inline_meta().as_ref() && (t.pos.y - 100.0).abs() < 1.0)));
            }
        }
    }

    #[test]
    fn w201_home_sticky_news_never_expands_an_existing_clip_or_moves_band_layout() {
        for unit in [1.0, 0.75, 0.5] {
            let view = Rect::from_min_size(pos2(32.0, 76.0), vec2(1920.0 * unit, 880.0 * unit));
            let g = gap16::NewsBands::fit(view.width(), unit).unwrap();
            let rail = NewsRail::layout(view.left() + g.side, g.width, 1.5 * unit, Some(view), Some(g));
            let parent = view.shrink2(vec2(60.0 * unit, 10.0 * unit));
            let flow = Rect::from_min_size(pos2(rail.left, view.top() - 200.0 * unit),
                vec2(rail.width, g.tab_h));
            let (tabs, feed) = rail.sticky_strip(flow, view, parent);
            assert_eq!(tabs, flow.translate(vec2(0.0, view.top() - flow.top())));
            assert_eq!(feed, Rect::from_min_max(pos2(parent.left(), tabs.bottom()), parent.max));
            assert_eq!((rail.card_w, rail.img_h, rail.date_h, rail.gap),
                (g.story_w, g.art_h, g.date_h, g.story_gap));
            // Scroll changes the flow coordinates, not the gap16 store anchor. The
            // two feed columns keep their gap1b roles without resizing this banner.
            let dy = 120.0 * unit;
            assert_eq!(gap16::anchor(flow.top(), flow.top() - 600.0 * unit, unit),
                gap16::anchor(flow.top() - dy, flow.top() - 600.0 * unit - dy, unit));
            let above = Rect::from_min_max(view.min, pos2(view.right(), tabs.bottom()));
            assert!(!rail.sticky_strip(flow, view, above).1.is_positive());
        }
    }

    #[test]
    fn w201_home_scrolled_feed_routes_live_rows_without_snapping_back_to_store() {
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0));
        let view = Rect::from_min_max(pos2(0.0, 76.0), pos2(1920.0, 1004.0));
        let outer = Rect::from_min_max(pos2(20.0, 85.0), pos2(1800.0, 987.0));
        let input = HomeDrawInput {
            view, top: -1300.0, scale: 1.5, now: 0.0, lb: false, rb: false, start: false,
            glyph_family: GlyphFamily::Keyboard, reduced_motion: true, odin_recents: true,
        };
        let mut model = sample_home_model(HomeTab::WhatsNew);
        model.updates.push(HomeRecommendedCard { app_id: 42, title: "Updated".into(),
            subtitle: "Local update".into(), update_size: None, owned_play_next: true });
        model.popular.push(HomeRecommendedCard { app_id: 73, title: "Popular".into(),
            subtitle: String::new(), update_size: None, owned_play_next: false });
        for (id, action) in [
            (Id::unique((NEWS_UPDATES, 42_u32)), HomeAction::OpenGame(42)),
            (Id::unique((NEWS_POPULAR, 73_u32)), HomeAction::OpenStoreRecommendation(73, false)),
        ] {
            let ctx = egui::Context::default();
            let mut textures = crate::test_textures::FrameTextures::default();
            let mut bp = BigPicture::default();
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                ui.set_clip_rect(outer);
                let original = ui.clip_rect();
                bp.focus.current = Some(id);
                bp.focus.begin(ui, None, true);
                let (_, got) = draw_lower_tabs(&mut bp, ui, &input, &model, -500.0, 1400.0,
                    None, Some(1.0), None, None, false, None, true, false, FavoriteRailView::default(), HomeRecsNotice::default());
                assert_eq!(ui.clip_rect(), original, "leaking the sticky body clip hides the page chrome");
                assert_eq!(got, Some(action));
                assert!(bp.focus.exists(news_store_id()));
                assert!(bp.focus.exists(id));
                assert!(bp.steam_home_navigation.news_anchor.is_some());
                assert_eq!(bp.steam_home_navigation.news_reveal(&bp.focus), None);
            });
            textures.finish(&mut out);
        }
        // The What's New preference gates the news feed/store entry, not
        // independent current updates and popular shelves. Only the loss of
        // each shelf's own source makes that row stale and unselectable.
        for disabled in [false, true] {
            for (updates, popular) in [(true, true), (true, false), (false, true), (false, false)] {
                let mut filtered = model.clone();
                if disabled { filtered.show_whats_new = false; } else { filtered.news.clear(); }
                if !updates { filtered.updates.clear(); }
                if !popular { filtered.popular.clear(); }
                for (id, expected) in [
                    (Id::unique((NEWS_UPDATES, 42_u32)), updates.then_some(HomeAction::OpenGame(42))),
                    (Id::unique((NEWS_POPULAR, 73_u32)), popular.then_some(HomeAction::OpenStoreRecommendation(73, false))),
                ] {
                    for confirm in [false, true] {
                        let ctx = egui::Context::default();
                        let mut textures = crate::test_textures::FrameTextures::default();
                        let mut bp = BigPicture::default();
                        // Banner, empty notice and preceding shelves all affect the
                        // row's position. Measure this model's actual registration
                        // rather than assuming all targets have the same scroll offset.
                        let probe_top = view.top() - 1.0;
                        let mut measured = None;
                        let mut header_y = None;
                        let mut probe = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                            ui.set_clip_rect(outer);
                            bp.focus.current = Some(id);
                            bp.focus.begin(ui, None, false);
                            let (_, got) = draw_lower_tabs(&mut bp, ui, &input, &filtered, probe_top, 1400.0,
                                None, Some(1.0), None, None, false, None, false, false, FavoriteRailView::default(), HomeRecsNotice::default());
                            assert_eq!(got, None);
                            measured = bp.focus.focused().filter(|_| bp.focus.current == Some(id)).map(|(rect, _)| rect);
                            header_y = ui.ctx().read_response(HomeTab::WhatsNew.id()).map(|r| r.interact_rect.center().y);
                        });
                        textures.finish(&mut probe);
                        assert_eq!(measured.is_some(), expected.is_some(), "only live rows register");
                        let header_y = header_y.expect("the pinned tab has a live hit area");
                        let hidden_top = measured.map_or(probe_top - outer.height(), |r| probe_top + outer.top() - 1.0 - r.bottom());
                        let covered_top = measured.map(|r| probe_top + header_y - r.bottom());
                        let visible_top = measured.map_or(probe_top, |r| probe_top + (outer.center().y - r.center().y).min(0.0));
                        for (tab_top, covered) in std::iter::once((hidden_top, false)).chain(covered_top.map(|y| (y, true))) {
                            let mut hidden = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                                ui.set_clip_rect(outer);
                                bp.focus.current = Some(id);
                                bp.focus.begin(ui, None, true);
                                let (_, got) = draw_lower_tabs(&mut bp, ui, &input, &filtered, tab_top, 1400.0,
                                    None, Some(1.0), None, None, false, None, true, false, FavoriteRailView::default(), HomeRecsNotice::default());
                                assert_eq!(got, None, "offscreen or missing row cannot open");
                                if expected.is_some() {
                                    let (rect, _) = bp.focus.focused().expect("hidden live row is still registered");
                                    if covered {
                                        assert!(rect.intersect(outer).is_positive() && rect.bottom() <= header_y + 0.01,
                                            "on-screen card is completely behind the pinned header: {rect:?}");
                                    } else {
                                        assert!(!rect.intersect(outer).is_positive());
                                    }
                                }
                            });
                            textures.finish(&mut hidden);
                        }
                        // Check idle and a fresh A separately after the page has
                        // settled at a visible continuation, never at the old
                        // scrolled offset. Keep the pinned tabs and source isolation.
                        for active in [false, confirm] {
                            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                                ui.set_clip_rect(outer);
                                let original = ui.clip_rect();
                                bp.focus.current = Some(id);
                                bp.focus.begin(ui, None, active);
                                let (_, got) = draw_lower_tabs(&mut bp, ui, &input, &filtered, visible_top, 1400.0, None, Some(1.0), None, None, false, None, active, false, FavoriteRailView::default(), HomeRecsNotice::default());
                                assert_eq!(ui.clip_rect(), original);
                                if expected.is_some() {
                                    let (rect, _) = bp.focus.focused().expect("visible live row");
                                    assert!(rect.intersect(outer).is_positive(), "{rect:?}");
                                }
                                assert_eq!(got, if active { expected } else { None });
                                assert_eq!(bp.focus.exists(news_store_id()), !disabled);
                                assert_eq!(bp.focus.exists(Id::unique((NEWS_UPDATES, 42_u32))), updates);
                                assert_eq!(bp.focus.exists(Id::unique((NEWS_POPULAR, 73_u32))), popular);
                            });
                            textures.finish(&mut out);
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn w196_gap16_real_egui_store_border_is_clipped_and_only_follows_focus() {
        let screen = Rect::from_min_size(Pos2::ZERO,vec2(1920.0,1080.0));
        let clip = Rect::from_min_max(pos2(0.0,76.0),pos2(1920.0,1004.0));
        let rect = Rect::from_min_size(pos2(54.0,201.0),vec2(1812.0,410.0));
        for (target,focused,expected) in [(rect,false,false),(rect,true,true),
            (rect.translate(vec2(0.0,1300.0)),true,false)] {
            let ctx = egui::Context::default();
            let mut textures = crate::test_textures::FrameTextures::default();
            let mut out = ctx.run_ui(egui::RawInput {screen_rect:Some(screen),..Default::default()}, |ui| {
                assert_eq!(paint_news_entry_border(ui.painter(),target,clip,1.0,focused),expected);
            });
            textures.finish(&mut out);
            let rings = out.shapes.iter().filter(|c| matches!(&c.shape, egui::Shape::Rect(s)
                if s.stroke.width == 2.5 && s.stroke.color.a() == 190 && s.rect == target.expand(3.0)
                && c.clip_rect == clip));
            assert_eq!(rings.count(),usize::from(expected));
        }
    }

    #[test]
    fn w196_gap16_home_news_routes_real_items_and_never_invents_an_event() {
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0));
        let view = Rect::from_min_max(pos2(0.0,76.0),pos2(1920.0,1004.0));
        let mut model = sample_home_model(HomeTab::WhatsNew);
        let live = w25_news_fixture(&mut model);
        let first = &model.carousel[0];
        let post = &model.news[0];
        let post_id = news_card_id(Some(&live), post);
        for (id, expected, offset, anchor) in [
            (first.focus_id, HomeAction::OpenGame(first.app_id), 0.0, false),
            (HomeTab::WhatsNew.id(), HomeAction::SelectTab(HomeTab::WhatsNew), 820.0, true),
            (news_store_id(), HomeAction::OpenStore, 820.0, true),
            (post_id, HomeAction::OpenNews(post.app_id,post.post_index), 820.0, false),
        ] {
            let ctx=egui::Context::default();
            let mut textures = crate::test_textures::FrameTextures::default();
            ctx.data_mut(|d| d.insert_temp(home_news_live_id(), live.clone()));
            let mut bp=BigPicture::default();
            if id == first.focus_id {
                prime_recents_confirm(&mut textures, &ctx, &mut bp, screen, view, view, view.top() - offset, 1.5, &model, id);
            }
            let mut render = |press, time| {
                let mut action = None;
                let mut out = ctx.run_ui(egui::RawInput {
                    screen_rect: Some(screen), time: Some(time), ..Default::default()
                }, |ui| {
                    ui.set_clip_rect(view);
                    bp.focus.current=Some(id);
                    bp.focus.begin(ui,None,press);
                    (_,action)=draw_inner_with_art(&mut bp,ui,HomeDrawInput {
                        view, top:view.top()-offset, scale:1.5, now:1.0, lb:false, rb:false, start:false,
                        glyph_family:GlyphFamily::Keyboard, reduced_motion:true, odin_recents:true,
                    },&model,HomeBackdropStyle::Off,Some(1.0),None);
                });
                textures.finish(&mut out);
                (action, out)
            };
            if id == post_id {
                // A real article must be presented at this position before it accepts a fresh A.
                let (idle, _) = render(false, 0.75);
                assert_eq!(idle, None, "presenting the article is not an open");
            }
            let (action, out) = render(true, 1.0);
            assert_eq!(action,Some(expected));
            assert_eq!(bp.steam_home_navigation.news_reveal(&bp.focus).is_some(),anchor);
            if id == first.focus_id {
                assert!(!flatten_clipped_shapes(&out.shapes).iter().any(|s| matches!(s,
                    Shape::Text(t) if t.galley.job.text == t!("Recent Games|home"))));
            }
        }
        let mut empty=model.clone();
        empty.news.clear();
        let ctx=egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let mut bp=BigPicture::default();
        let mut out=ctx.run_ui(egui::RawInput { screen_rect:Some(screen), ..Default::default() },|ui| {
            bp.focus.begin(ui,None,false);
            draw_inner_with_art(&mut bp,ui,HomeDrawInput { view,top:view.top(),scale:1.5,now:0.0,
                lb:false,rb:false,start:false,glyph_family:GlyphFamily::Keyboard,reduced_motion:true,
                odin_recents:true },&empty,HomeBackdropStyle::Off,Some(1.0),None);
        });
        textures.finish(&mut out);
        assert!(bp.focus.exists(news_store_id()));
        assert!(bp.steam_home_navigation.news_anchor.is_some());
        assert!(!bp.focus.exists(post_id));
    }

    #[test]
    fn w11_home_populated_first_screen_has_hero_clearance_and_keeps_tabs_above_footer() {
        for scale in [1.0, 1.5] {
            let width = 1280.0 * scale;
            let view = Rect::from_min_size(pos2(17.0, 9.0 + 40.0 * scale), vec2(width, 640.0 * scale));
            let layout = compute_home_carousel_layout(view, view.top(), 6, 0.0, scale);
            let strip = layout.strip_rect;
            let portrait = layout.cards[1].rect;
            assert!((strip.top() - (view.top() + 296.0 * scale)).abs() < 0.01, "{strip:?}");
            assert!((portrait.width() - 144.0 * scale).abs() < 0.01);
            assert!((portrait.height() - 216.0 * scale).abs() < 0.01);
            assert!((layout.cards[0].rect.left() - (view.left() + width * 0.024)).abs() < 0.01);
            assert!(layout.header_rect.bottom() < strip.top());
            let tabs = Rect::from_min_size(
                pos2(strip.left(), layout.label_band_rect.bottom() + 8.0 * scale),
                vec2(strip.width(), 44.0 * scale),
            );
            assert!(view.contains_rect(tabs));
            assert!(home_lower_panel_top(tabs.bottom(), scale, true) > view.bottom());
            let scrolled = compute_home_carousel_layout(view, view.top() - 140.0, 6, 0.0, scale);
            assert_eq!(scrolled.strip_rect, strip.translate(vec2(0.0, -140.0)));
            assert!(home_lower_panel_top(tabs.bottom() - 140.0, scale, true) < view.bottom());
            let empty = compute_home_carousel_layout(view, view.top(), 0, 0.0, scale);
            assert!(empty.cards.is_empty() && empty.strip_rect.top() < strip.top());
        }
    }

    #[test]
    fn cropped_no_cover_caption_elides_chinese_within_the_visible_band() {
        let mut model=sample_home_model(HomeTab::WhatsNew);
        model.carousel[0].title="银河探险队的超长游戏名称".repeat(16);
        let card=&model.carousel[0];
        let clip=Rect::from_min_max(pos2(80.,40.),pos2(264.,122.));
        let full=Rect::from_min_max(pos2(-140.,40.),pos2(570.,122.));
        let ctx=egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let mut out=ctx.run_ui(egui::RawInput{screen_rect:Some(clip),..Default::default()},|ui|{
            paint_focused_carousel_label(&ui.painter().with_clip_rect(clip),full,full,card,1.,1.,HomeCaptionStyle::Legacy);
        });
        textures.finish(&mut out);
        let shapes=flatten_clipped_shapes(&out.shapes);
        let text=shapes.iter().find_map(|s| match s {
            Shape::Text(t) if t.galley.job.text==card.title => Some(t), _=>None
        }).expect("the visible title was painted");
        assert!(text.galley.elided && text.galley.rows.len()==1);
        assert!(clip.contains_rect(Rect::from_min_size(text.pos,text.galley.size())));
    }


    #[test]
    fn m53p_compact_home_friends_count_retains_separate_ink_and_hit_target() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let mut focus = Focus::default();
        let row = Rect::from_min_size(pos2(30., 30.), vec2(180., 54.));
        let tabs = [
            SpTabItem { id: Id::new("m53p-news"), label: "Latest news updates", count: None, unread_dot: true },
            SpTabItem { id: Id::new("m53p-friends"), label: "Friends who are playing these games", count: Some(1240), unread_dot: false },
            SpTabItem { id: Id::new("m53p-rec"), label: "Recommended games", count: None, unread_dot: false },
        ];
        let mut action = None;
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(row.expand(20.)), focused: true,..Default::default() }, |ui| {
            focus.current = Some(tabs[1].id);
            focus.begin(ui,None,true);
            action = overflow_home_tabs(ui,&mut focus,row,row,&tabs,0,1.,0.,None).flatten();
            assert!(tabs.iter().all(|tab| focus.exists(tab.id)));
        });
        textures.finish(&mut out);
        assert_eq!(action,Some(1));
        let actual = ctx.read_response(tabs[1].id).expect("existing Friends target").rect;
        assert!(row.expand(0.01).contains_rect(actual));
        let mut count = None;
        let mut label = None;
        for item in &out.shapes {
            if let egui::Shape::Text(t) = &item.shape {
                if t.galley.job.text == "1240" {
                    assert!(!t.galley.elided, "full live count fits in compact lane");
                    count = Some((t.pos, t.galley.size(),item.clip_rect));
                } else if t.galley.job.text == tabs[1].label {
                    label = Some((t.pos,t.galley.size(),item.clip_rect));
                }
            }
        }
        let (p, size, clip) = count.expect("separate live count even when translated tab is too long");
        let (lp, ls, lc) = label.expect("independent label");
        assert!(clip.contains_rect(Rect::from_min_size(p,size)));
        assert!(lc.contains_rect(Rect::from_min_size(lp,ls)));
        assert!(lc.right() < clip.left());
        assert!(actual.contains_rect(Rect::from_min_size(p,size)));
    }

    #[test]
    fn m53p_home_tab_badge_reflow_reveals_same_pointer_owned_tab_and_fresh_pad_handoff() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let mut focus = Focus::default();
        let row=Rect::from_min_size(pos2(30.,30.),vec2(285.,54.));
        let ids = [Id::new("m53p-reflow-news"), Id::new("m53p-reflow-friends"), Id::new("m53p-reflow-rec")];
        let mut current = |count: Option<usize>, unread, choice, confirm, pointer_owned, time| {
            let tabs = [
                SpTabItem { id: ids[0], label:"Latest news",count:None,unread_dot:unread },
                SpTabItem { id: ids[1], label:"Friends",count,unread_dot:false },
                SpTabItem { id: ids[2], label:"Recommended experiences",count:None,unread_dot:false },
            ];
            let mut act = None;
            let mut result = Rect::NOTHING;
            let mut out = ctx.run_ui(egui::RawInput { screen_rect:Some(row.expand(20.)),time:Some(time),focused:true,..Default::default() }, |ui| {
                focus.current=Some(ids[choice]);
                focus.begin(ui,None,confirm);
                focus.by_pointer=pointer_owned;
                act=overflow_home_tabs(ui,&mut focus,row,row,&tabs,0,1.,0.,None).flatten();
                result=focus.focused().expect("same logical focus").0;
                assert!(tabs.iter().all(|tab| focus.exists(tab.id)));
            });
            textures.finish(&mut out);
            (result,act)
        };
        let (before,_) = current(Some(9),false,2,false,true,1.0);
        assert!(row.expand(0.01).contains_rect(before));
        let (after,_) = current(Some(12345),true,2,false,true,1.1);
        assert!(row.expand(0.01).contains_rect(after),"badge growth must keep the same current focus visible: {after:?}");
        let (next,act)=current(Some(12345),true,1,true,false,1.2);
        assert!(row.expand(0.01).contains_rect(next));
        assert_eq!(act,Some(1));
        let (back,act)=current(None,false,2,true,false,1.3);
        assert!(row.expand(0.01).contains_rect(back));
        assert_eq!(act,Some(2));
    }


    #[test]
    fn m53p_compact_home_tab_click_and_vertical_handoff_use_live_cells() {
        use crate::bigpicture::focus::Dir;
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let mut focus = Focus::default();
        let row = Rect::from_min_size(pos2(30., 80.), vec2(210., 54.));
        let above = Rect::from_min_size(pos2(30., 15.),vec2(210., 44.));
        let below = Rect::from_min_size(pos2(30., 155.),vec2(210., 44.));
        let above_id = Id::unique("m53p-above");
        let below_id = Id::unique("m53p-below");
        let ids = [Id::unique("m53p-click-news"), Id::unique("m53p-click-friends"), Id::unique("m53p-click-rec")];
        focus.current=Some(ids[1]);
        let mut t = 1.0;
        let mut frame = |count:Option<usize>, unread:bool, dir, events:Vec<egui::Event>| {
            let tabs = [
                SpTabItem {id:ids[0],label:"Latest news updates",count:None,unread_dot:unread},
                SpTabItem {id:ids[1],label:"Friends with a long translated label",count,unread_dot:false},
                SpTabItem {id:ids[2],label:"Recommended games",count:None,unread_dot:false},
            ];
            let mut act=None;
            let mut current=None;
            t+=0.1;
            let mut out=ctx.run_ui(egui::RawInput{screen_rect:Some(row.union(above).union(below).expand(10.)),time:Some(t),focused:true,events,..Default::default()},|ui|{
                focus.begin(ui,dir,false);
                focus.item(ui,above_id,above,above,Place::Page);
                act=overflow_home_tabs(ui,&mut focus,row,row,&tabs,1,1.,0.,None).flatten();
                focus.item(ui,below_id,below,below,Place::Page);
                focus.end(&[ids[1]],below_id);
                current=focus.current;
            });
            textures.finish(&mut out);
            let badge=out.shapes.iter().any(|s|matches!(&s.shape,egui::Shape::Rect(r) if
                r.fill==SpPalette::PLAY_GREEN || r.fill==Color32::from_rgb(29,86,50)));
            let digit=out.shapes.iter().any(|s|matches!(&s.shape,egui::Shape::Text(t) if t.galley.job.text=="1240"));
            (act,current,badge,digit,ctx.read_response(ids[1]).expect("Friends click target").rect)
        };
        let (_,cur,badge,digit,rect)=frame(Some(1240),true,None,vec![]);
        assert_eq!(cur,Some(ids[1]));
        assert!(badge && digit);
        assert!(row.contains_rect(rect));
        let p=rect.center();
        let button=|pressed|egui::Event::PointerButton {pos:p,button:egui::PointerButton::Primary,pressed,modifiers:egui::Modifiers::NONE};
        frame(Some(1240),true,None,vec![egui::Event::PointerMoved(p)]);
        assert_eq!(frame(Some(1240),true,None,vec![button(true)]).0,None);
        assert_eq!(frame(Some(1240),true,None,vec![button(false)]).0,Some(1));
        let (_,cur,badge,digit,_)=frame(None,false,Some(Dir::Up),vec![egui::Event::PointerGone]);
        assert_eq!(cur,Some(above_id));
        assert!(!badge && !digit, "unknown/absent count must not persist");
        let (_,cur,badge,digit,_)=frame(Some(0),false,Some(Dir::Down),vec![]);
        assert_eq!(cur,Some(ids[1]));
        assert!(!badge && !digit,"zero count does not create a capsule");
        assert_eq!(frame(Some(1240),true,Some(Dir::Down),vec![]).1,Some(below_id));
        let (_,cur,badge,digit,_)=frame(Some(1240),true,Some(Dir::Up),vec![]);
        assert_eq!(cur,Some(ids[1])); assert!(badge&&digit);
    }


    #[test]
    fn m53p_shared_home_legend_and_caption_render_fresh_values_after_empty_return() {
        let ctx=egui::Context::default();
        let mut textures=crate::test_textures::FrameTextures::default();
        let screen=Rect::from_min_size(Pos2::ZERO,vec2(840.,360.));
        for (subtitle,unread,count) in [
            (Some("60 min past 2 weeks"),true,Some(36)),
            (None,false,None),
            (Some("1 hr past 2 weeks"),false,Some(0)),
            (Some("2450 hr past 2 weeks"),true,Some(123456)),
        ] {
            let mut out=ctx.run_ui(egui::RawInput{screen_rect:Some(screen),focused:true,..Default::default()},|ui|{
                let p=ui.painter().with_clip_rect(screen);
                paint_home_captured_caption_shared(&p,28.,140.,400.,1.,"Current fixture title",subtitle,1.);
                paint_home_lower_tabs_legend_shared(&p,screen.center().x,290.,1.,
                    ["Latest updates","Friends","Recommended"],unread,count);
            });
            textures.finish(&mut out);
            let mut dot=false;
            let mut capsule=None;
            let mut numbers=Vec::new();
            let mut times=Vec::new();
            for item in &out.shapes {
                match &item.shape {
                    egui::Shape::Circle(c) if c.fill==Color32::from_rgb(22,124,198)=>dot=true,
                    egui::Shape::Rect(r) if r.fill==Color32::from_rgb(29,86,50)=>capsule=Some(r.rect),
                    egui::Shape::Text(t) if t.galley.job.text.ends_with("past 2 weeks")=>{
                        assert!(!t.galley.elided);
                        assert!(item.clip_rect.contains_rect(Rect::from_min_size(t.pos,t.galley.size())));
                        times.push(t.galley.job.text.clone());
                    },
                    egui::Shape::Text(t) if t.galley.job.text.chars().all(|c|c.is_ascii_digit())=>{
                        assert!(!t.galley.elided);
                        numbers.push((t.galley.job.text.clone(),Rect::from_min_size(t.pos,t.galley.size())));
                    },
                    _=>{},
                }
            }
            assert_eq!(dot,unread);
            assert_eq!(times,subtitle.into_iter().map(str::to_owned).collect::<Vec<_>>());
            if let Some(n)=count.filter(|n|*n>0) {
                assert_eq!(numbers.len(),1); assert_eq!(numbers[0].0,n.to_string());
                assert!(capsule.expect("real current count").contains_rect(numbers[0].1));
            } else { assert!(numbers.is_empty() && capsule.is_none()); }
        }
    }

    #[test]
    fn narrow_translated_home_tabs_keep_one_visible_confirm_target() {
        let ctx=egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let row=Rect::from_min_size(pos2(20.,32.),vec2(165.,48.));
        let labels=["最近更新的超长中文标签","正在一起玩的好友","为你推荐的超长中文标签"];
        let tabs=HomeTab::ALL.map(|t|SpTabItem{id:t.id(),label:labels[t.index()],count:None,unread_dot:false});
        for idx in [0,1,2,1,0] {
            let mut f=Focus::default();
            let mut out=ctx.run_ui(egui::RawInput{screen_rect:Some(row.expand(20.)),..Default::default()},|ui|{
                f.current=Some(tabs[idx].id);f.begin(ui,None,true);
                assert_eq!(overflow_home_tabs(ui,&mut f,row,row,&tabs,0,1.5,0.,None),Some(Some(idx)));
                assert!(tabs.iter().all(|tab|f.exists(tab.id)));
            });
            textures.finish(&mut out);
            let boxes=flatten_clipped_shapes(&out.shapes).into_iter().filter_map(|s|match s{
                Shape::Rect(r) if r.fill==SpPalette::FOCUS_BG => Some(r.rect),_=>None,
            }).collect::<Vec<_>>();
            assert_eq!(boxes.len(),1);assert!(row.expand(0.01).contains_rect(boxes[0]));
        }
    }

    #[test]
    fn home_placeholder_names_do_not_change_focus_label_band_or_card_bounds() {
        let model = sample_home_model(HomeTab::WhatsNew);
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 720.0));
        let view = Rect::from_min_max(pos2(0.0, 40.0), pos2(1280.0, 680.0));

        // Options target only genuine game cards, not soundtracks.
        assert_eq!(
            model.focused_options_target(Some(model.carousel[0].focus_id)),
            Some((model.carousel[0].focus_id, model.carousel[0].app_id))
        );
        assert_eq!(
            model.focused_options_target(Some(model.carousel[2].focus_id)),
            None,
            "soundtracks must not expose game Options"
        );

        // Verify both when card 0 (460:215 featured) is focused and when card 1 (2:3 portrait) is focused.
        for focused_idx in [0usize, 1usize] {
            let ctx = egui::Context::default();
            let mut textures = crate::test_textures::FrameTextures::default();
            ctx.data_mut(|d| {
                d.insert_temp(
                    Id::unique("aurora_active_skin"),
                    crate::bigpicture::steam_skin_switch::ActiveSkin::SteamGameMode,
                );
            });
            paint::set_reduced_motion_ctx(&ctx, true);

            let mut bp = BigPicture::default();
            bp.focus.current = Some(model.carousel[focused_idx].focus_id);

            let expected_layout =
                compute_home_carousel_layout(view, view.top(), model.carousel.len(), 0.0, 1.0);

            let mut out = ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(screen),
                    ..Default::default()
                },
                |ui| {
                    bp.focus.begin(ui, None, false);
                    let _ = draw_inner(
                        &mut bp,
                        ui,
                        HomeDrawInput {
                            view,
                            top: view.top(),
                            scale: 1.0,
                            now: 1.0,
                            lb: false,
                            rb: false,
                            start: false,
                            glyph_family: GlyphFamily::SteamDeck,
                            reduced_motion: true,
                            odin_recents: false,
                        },
                        &model,
                    );
                },
            );
            textures.finish(&mut out);

            let shapes = flatten_clipped_shapes(&out.shapes);
            let game_rects: Vec<Rect> = expected_layout.cards[..model.carousel.len()]
                .iter()
                .map(|c| c.rect)
                .collect();

            let mut saw_focused_title_in_label_band = false;
            let mut named_placeholders = vec![0; model.carousel.len()];
            let focused_title = &model.carousel[focused_idx].title;

            for shape in &shapes {
                let Shape::Text(ts) = shape else {
                    continue;
                };
                let text = ts.galley.job.text.as_str();
                let text_rect = Rect::from_min_size(ts.pos, ts.galley.size());

                let mut inside_placeholder = false;
                for (card_i, &card_rect) in game_rects.iter().enumerate() {
                    if text_rect.intersect(card_rect).is_positive() {
                        assert!(card_rect.shrink(9.0).contains_rect(text_rect));
                        assert_eq!(text, model.carousel[card_i].title);
                        named_placeholders[card_i] += 1;
                        inside_placeholder = true;
                    }
                }
                if inside_placeholder {
                    continue;
                }

                // Still no unfocused title or status beneath a game card.
                for (card_i, card) in model.carousel.iter().enumerate() {
                    if card_i == focused_idx {
                        continue;
                    }
                    assert!(
                        !text.contains(&card.title),
                        "unfocused card {card_i} title {:?} must not be rendered (found {text:?})",
                        card.title
                    );
                    if !card.status_label.is_empty() {
                        assert!(
                            !text.contains(&card.status_label),
                            "unfocused card {card_i} status {:?} must not be rendered (found {text:?})",
                            card.status_label
                        );
                    }
                }

                // Focused card title appears strictly inside `label_band_rect` beneath `strip_rect`.
                if text == focused_title {
                    assert!(
                        text_rect.top() >= expected_layout.strip_rect.bottom() - 0.5
                            && text_rect.top() >= expected_layout.label_band_rect.top() - 0.5
                            && text_rect.bottom() <= expected_layout.label_band_rect.bottom() + 2.0,
                        "focused title {text:?} ({text_rect:?}) must sit strictly inside label_band_rect ({:?})",
                        expected_layout.label_band_rect
                    );
                    saw_focused_title_in_label_band = true;
                }
            }

            assert!(named_placeholders.iter().all(|&count| count == 1), "{named_placeholders:?}");
            assert!(bp.bg_want.is_none(), "carousel labels do not request a generic wallpaper");
            assert!(
                saw_focused_title_in_label_band,
                "focused card {focused_idx} title {focused_title:?} must be revealed inside label_band_rect"
            );
        }
    }


    #[test]
    fn home_capsule_drawn_texture_replaces_only_the_placeholder_name() {
        use egui::load::{LoadError, SizedTexture, TextureLoadResult, TextureLoader, TexturePoll};
        use std::sync::{
            Arc,
            atomic::{AtomicU8, Ordering},
        };

        const MISSING: u8 = 0;
        const PENDING: u8 = 1;
        const READY: u8 = 2;

        // Confined to this context, intercepting every request; no network,
        // accounts, filesystem image decode or real Steam image cache.
        struct FixtureLoader {
            phase: AtomicU8,
            texture: SizedTexture,
        }
        impl TextureLoader for FixtureLoader {
            fn id(&self) -> &str {
                "aurora::home-placeholder-test"
            }
            fn load(
                &self,
                _ctx: &egui::Context,
                _uri: &str,
                _options: egui::TextureOptions,
                _hint: egui::load::SizeHint,
            ) -> TextureLoadResult {
                match self.phase.load(Ordering::Relaxed) {
                    READY => Ok(TexturePoll::Ready {
                        texture: self.texture,
                    }),
                    PENDING => Ok(TexturePoll::Pending { size: None }),
                    _ => Err(LoadError::Loading("HTTP 404 synthetic fixture".into())),
                }
            }
            fn forget(&self, _uri: &str) {}
            fn forget_all(&self) {}
            fn byte_size(&self) -> usize {
                0
            }
        }

        let screen = Rect::from_min_size(Pos2::ZERO, vec2(840.0, 420.0));
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        paint::set_reduced_motion_ctx(&ctx, true);
        let mut fonts = egui::FontDefinitions::default();
        let proportional = fonts.families[&egui::FontFamily::Proportional].clone();
        fonts
            .families
            .insert(w::font_semibold(16.0).family, proportional);
        ctx.set_fonts(fonts);
        let texture = ctx.load_texture(
            "home-test-solid-cover",
            egui::ColorImage::filled([8, 11], Color32::from_rgb(34, 86, 120)),
            egui::TextureOptions::LINEAR,
        );
        let loader = Arc::new(FixtureLoader {
            phase: AtomicU8::new(MISSING),
            texture: SizedTexture::from_handle(&texture),
        });
        ctx.add_texture_loader(loader.clone());

        let mut card = sample_home_model(HomeTab::WhatsNew).carousel.remove(0);
        card.app_id = 4_080_000_751; // Synthetic URL namespace on this fake loader.
        card.title = "Synthetic long game name that cannot fit in a narrow capsule".into();
        // The same long title can wrap on a tall missing poster, but not
        // on a short one. A wide header fits the whole title in one row.
        for (featured, width, height, expected_rows) in [
            (false, 64.0, 96.0, 2),
            (false, 64.0, 46.0, 1),
            (true, 552.0, 258.0, 1),
        ] {
            ctx.forget_all_images();
            let rect = Rect::from_min_size(pos2(80.0, 70.0), vec2(width, height));
            let header = art::header(card.app_id);
            let capsule = art::capsule(card.app_id);
            let urls: &[&str] = if featured {
                &[&header]
            } else {
                &[&capsule]
            };
            for focused in [false, true] {
                let hit = Hit {
                    focused,
                    glow: if focused { 1.0 } else { 0.0 },
                    activated: false,
                    response: None,
                };
                let mut frame = |phase, home_path| {
                    loader.phase.store(phase, Ordering::Relaxed);
                    let mut out = ctx.run_ui(
                        egui::RawInput {
                            screen_rect: Some(screen),
                            ..Default::default()
                        },
                        |ui| {
                            let shown = if home_path {
                                paint_carousel_game_capsule(
                                    ui,
                                    rect,
                                    &card,
                                    home_capsule_art(featured, false, false),
                                    &hit,
                                    SpCapsuleStyle::default(),
                                    1.0,
                                )
                            } else {
                                primitives::sp_capsule_card(
                                    ui,
                                    rect,
                                    urls,
                                    &hit,
                                    SpCapsuleStyle::default(),
                                    1.0,
                                )
                            };
                            assert_eq!(shown, rect);
                        },
                    );
                    textures.finish(&mut out);
                    out
                };
                // RE-8 Part B: MISSING renders title fallback cleanly; PENDING renders clean dark matte ONLY (0 title text).
                let missing_out = frame(MISSING, true);
                let labels: Vec<_> = missing_out
                    .shapes
                    .iter()
                    .filter_map(|s| match &s.shape {
                        Shape::Text(text) => Some((s.clip_rect, text)),
                        _ => None,
                    })
                    .collect();
                assert_eq!(labels.len(), 1);
                let (clip, text) = labels[0];
                assert_eq!(text.galley.job.text, card.title);
                assert_eq!(
                    text.galley.elided, !featured,
                    "only the very narrow test card should elide"
                );
                assert_eq!(
                    text.galley.rows.len(), expected_rows,
                    "missing title rows for {width}x{height}, focused={focused}"
                );
                assert_eq!(text.fallback_color, SpPalette::HIGH_EMPHASIS);
                let actual = Rect::from_min_size(text.pos, text.galley.size());
                assert!(clip.expand(0.5).contains_rect(actual));
                assert!(rect.shrink(9.0).contains_rect(actual));

                // Every non-text shape is identical to existing drawing,
                // including the placeholder gradient, the focus shadow,
                // and normal dimensions.
                let remaining: Vec<_> = missing_out
                    .shapes
                    .into_iter()
                    .filter(|s| !matches!(s.shape, Shape::Text(_)))
                    .collect();
                assert_eq!(remaining, frame(MISSING, false).shapes);

                // Cold PENDING paints clean dark matte ONLY (0 Shape::Text glyphs).
                let pending_out = frame(PENDING, true);
                assert!(
                    pending_out
                        .shapes
                        .iter()
                        .all(|s| !matches!(s.shape, Shape::Text(_))),
                    "Pending/Loading capsule must paint 0 title-text glyphs"
                );
                assert_eq!(pending_out.shapes, frame(PENDING, false).shapes);

                // Same context and same game, now with an actual drawn cover.
                // A title cannot remain, and the exact clipped paint output
                // (including tint, crop geometry and texture) is unchanged.
                let ready = frame(READY, true);
                assert_eq!(ready.shapes, frame(READY, false).shapes);
                assert!(
                    ready
                        .shapes
                        .iter()
                        .all(|s| !matches!(s.shape, Shape::Text(_)))
                );
                let mesh = ctx.tessellate(ready.shapes, ready.pixels_per_point);
                assert!(mesh.iter().any(|p| matches!(&p.primitive,
                    egui::epaint::Primitive::Mesh(m) if m.texture_id == texture.id() && !m.indices.is_empty()
                )));
            }
        }
    }


    #[derive(Clone, Copy)]
    struct CarouselTestDisplay {
        width: f32,
        height: f32,
        native_ppp: f32,
        user_scale: f32,
    }

    impl CarouselTestDisplay {
        fn new(width: f32, height: f32, native_ppp: f32, user_scale: f32) -> Self {
            Self {
                width,
                height,
                native_ppp,
                user_scale,
            }
        }
    }

    fn drive_tail_across_display_change(
        count: usize,
        initial: CarouselTestDisplay,
        changed: CarouselTestDisplay,
        reduced_motion: bool,
    ) {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        ctx.data_mut(|data| {
            data.insert_temp(
                Id::unique("aurora_active_skin"),
                crate::bigpicture::steam_skin_switch::ActiveSkin::SteamGameMode,
            );
        });
        paint::set_reduced_motion_ctx(&ctx, reduced_motion);
        let mut bp = BigPicture::default();
        let mut model = sample_home_model(HomeTab::WhatsNew);
        let mut game = model.carousel[0].clone();
        model.carousel = (0..count)
            .map(|i| {
                game.app_id = 4_082_111_000 + i as u32;
                game.focus_id = Id::unique(("home-carousel-display-fixture", game.app_id));
                game.title = format!("Fixture game {i}");
                game.clone()
            })
            .collect();
        model.news.clear();
        bp.focus.current = Some(model.carousel[0].focus_id);
        let mut now = 0.0;
        let mut frame = |bp: &mut BigPicture, display: CarouselTestDisplay, dir, press| {
            now += 1.0 / 60.0;
            let screen = Rect::from_min_size(Pos2::ZERO, vec2(display.width, display.height));
            let mut raw = egui::RawInput {
                screen_rect: Some(screen),
                time: Some(now),
                ..Default::default()
            };
            raw.viewports
                .entry(egui::ViewportId::ROOT)
                .or_default()
                .native_pixels_per_point = Some(display.native_ppp);
            let mut action = None;
            let mut clip = screen;
            let mut out = ctx.run_ui(raw, |ui| {
                assert!((ui.ctx().pixels_per_point() - display.native_ppp).abs() < 0.001);
                let scale = super::super::super::picture_scale(
                    screen,
                    ui.ctx().pixels_per_point(),
                    ui.ctx().zoom_factor(),
                    Some(125.0),
                    display.user_scale,
                    false,
                );
                let header = super::super::chrome::header_height(screen, scale);
                clip = Rect::from_min_max(
                    pos2(screen.left(), screen.top() + header),
                    pos2(screen.right(), screen.bottom() - header),
                );
                ui.set_clip_rect(clip);
                bp.focus.begin(ui, dir, press);
                (_, action) = draw_inner(
                    bp,
                    ui,
                    HomeDrawInput {
                        view: clip,
                        top: clip.top(),
                        scale,
                        now,
                        lb: false,
                        rb: false,
                        start: false,
                        glyph_family: GlyphFamily::SteamDeck,
                        reduced_motion,
                        odin_recents: false,
                    },
                    &model,
                );
            });
            textures.finish(&mut out);
            (out.shapes, clip, action)
        };

        let assert_visible_tail = |bp: &BigPicture,
                                   shapes: &[egui::epaint::ClippedShape],
                                   clip: Rect,
                                   stage: &str| {
            assert_eq!(bp.focus.current, Some(go_to_library_id()), "{stage}");
            let (cap, _) = bp.focus.focused().expect("tail remains registered");
            let label = t!("View more in your Library");
            let (paint_clip, text) = shapes
                .iter()
                .find_map(|shape| match &shape.shape {
                    Shape::Text(text) if text.galley.job.text == label => {
                        Some((shape.clip_rect, text))
                    }
                    _ => None,
                })
                .unwrap_or_else(|| {
                    panic!("{stage}: selected tail must paint its label; cap={cap:?} clip={clip:?}")
                });
            let text_rect = Rect::from_min_size(text.pos, text.galley.size());
            assert!(
                paint_clip
                    .intersect(clip)
                    .expand(0.5)
                    .contains_rect(text_rect),
                "{stage}: selected tail label is visibly cut off; cap={cap:?} label={text_rect:?} clip={paint_clip:?}"
            );
            assert!(
                clip.expand(0.5).contains_rect(cap),
                "{stage}: focused card {cap:?} outside the visible viewport {clip:?}"
            );
            assert_eq!(text.fallback_color, SpPalette::HIGH_EMPHASIS, "{stage}");
        };

        let _ = frame(&mut bp, initial, None, false);
        let expected = model
            .carousel
            .iter()
            .skip(1)
            .map(|card| card.focus_id)
            .chain([go_to_library_id()]);
        for id in expected {
            let (_, _, action) = frame(
                &mut bp,
                initial,
                Some(super::super::super::focus::Dir::Right),
                false,
            );
            assert!(action.is_none());
            assert_eq!(
                bp.focus.current,
                Some(id),
                "must walk through real carousel focus ids"
            );
        }
        let settle_count = if reduced_motion { 2 } else { 65 };
        for _ in 0..settle_count {
            let _ = frame(&mut bp, initial, None, false);
        }
        let (shapes, clip, _) = frame(&mut bp, initial, None, false);
        assert_visible_tail(&bp, &shapes, clip, "before display change");
        for _ in 0..settle_count {
            let _ = frame(&mut bp, changed, None, false);
        }
        let (shapes, clip, action) = frame(&mut bp, changed, None, false);
        assert!(action.is_none());
        assert!(
            !bp.focus.moved,
            "must reveal a selected tail without a new D-pad move"
        );
        assert_visible_tail(
            &bp,
            &shapes,
            clip,
            "after display change with no controller input",
        );

        let (_, _, action) = frame(&mut bp, changed, None, true);
        assert_eq!(action, Some(HomeAction::OpenLibrary));
        let (_, _, action) = frame(
            &mut bp,
            changed,
            Some(super::super::super::focus::Dir::Left),
            false,
        );
        assert!(action.is_none());
        assert_eq!(
            bp.focus.current,
            Some(model.carousel.last().unwrap().focus_id)
        );
        // The horizontal target immediately after D-pad can still be moving.
        for _ in 0..settle_count {
            let _ = frame(&mut bp, changed, None, false);
        }
        let (_, _, action) = frame(&mut bp, changed, None, true);
        assert_eq!(
            action,
            Some(HomeAction::OpenGame(model.carousel.last().unwrap().app_id))
        );
    }

    #[test]
    fn home_tail_focus_survives_host_viewport_shrink() {
        drive_tail_across_display_change(
            5,
            CarouselTestDisplay::new(960.0, 540.0, 1.0, 1.0),
            CarouselTestDisplay::new(640.0, 540.0, 1.0, 1.0),
            true,
        );
    }

    #[test]
    fn home_tail_focus_survives_host_density_change() {
        // Same physical 1440x810 window, now on a 150% display; logical size shrinks.
        drive_tail_across_display_change(
            7,
            CarouselTestDisplay::new(1440.0, 810.0, 1.0, 1.0),
            CarouselTestDisplay::new(960.0, 540.0, 1.5, 1.0),
            false,
        );
    }

    #[test]
    fn home_tail_focus_survives_host_user_scale_change() {
        drive_tail_across_display_change(
            7,
            CarouselTestDisplay::new(1280.0, 800.0, 1.25, 1.0),
            CarouselTestDisplay::new(1280.0, 800.0, 1.25, 1.5),
            true,
        );
    }

    #[test]
    fn home_short_carousel_stays_visible_when_all_cards_still_fit() {
        drive_tail_across_display_change(
            1,
            CarouselTestDisplay::new(1280.0, 720.0, 1.0, 1.0),
            CarouselTestDisplay::new(640.0, 540.0, 1.0, 1.0),
            true,
        );
    }

    #[test]
    fn lower_panels_activate_with_or_without_recent_games() {
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 720.0));
        for empty in [true, false] {
            for tab in HomeTab::ALL {
                let ctx = egui::Context::default();
                let mut textures = crate::test_textures::FrameTextures::default();
                let mut model = sample_home_model(tab);
                if empty {
                    model.carousel.clear();
                }
                let live = w25_news_fixture(&mut model);
                ctx.data_mut(|d| d.insert_temp(home_news_live_id(), live.clone()));
                let (id, expected) = match tab {
                    HomeTab::WhatsNew => {
                        let n = &model.news[0];
                        (news_card_id(Some(&live), n), HomeAction::OpenNews(n.app_id, n.post_index))
                    }
                    HomeTab::Friends => {
                        let f = &model.friends[0];
                        (home_friend_row_id(f), HomeAction::OpenGame(f.game_app_id.unwrap()))
                    }
                    HomeTab::Recommended => {
                        let r = &model.recommended[0];
                        (Id::unique(("bp-steam-home-rec", r.app_id, r.owned_play_next)), HomeAction::OpenPlayNext(r.app_id))
                    }
                };
                let mut bp = BigPicture::default();
                let mut render = |press, time| {
                    let mut action = None;
                    let mut out = ctx.run_ui(egui::RawInput {
                        screen_rect: Some(screen), time: Some(time), ..Default::default()
                    }, |ui| {
                        bp.focus.current = Some(id);
                        bp.focus.begin(ui, None, press);
                        (_, action) = draw_inner(&mut bp, ui, HomeDrawInput {
                            view: screen, top: if empty { 40.0 } else { -280.0 }, scale: 1.0, now: 0.0,
                            lb: false, rb: false, start: false, glyph_family: GlyphFamily::SteamDeck, reduced_motion: true,
                            odin_recents: false,
                        }, &model);
                    });
                    textures.finish(&mut out);
                    action
                };
                if tab == HomeTab::WhatsNew {
                    assert_eq!(render(false, 0.0), None, "idle news paint, carousel empty={empty}");
                }
                let action = render(true, 1.0 / 60.0);
                assert_eq!(action, Some(expected), "carousel empty={empty}, tab={tab:?}");
            }
        }
    }

    #[test]
    fn m14o_home_news_only_opens_a_presented_and_currently_verified_story() {
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 720.0));
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let mut bp = BigPicture::default();
        bp.tab = crate::bigpicture::Tab::Home;
        let mut model = sample_home_model(HomeTab::WhatsNew);
        model.carousel.clear();
        model.news[0].post_index = 3;
        let live = w25_news_fixture(&mut model);
        let story = &model.news[0];
        let id = news_card_id(Some(&live), story);
        let mut time = 0.0;
        let mut render = |observation: &HomeNewsLive, id, press, fresh| {
            ctx.data_mut(|d| d.insert_temp(home_news_live_id(), observation.clone()));
            let mut action = None;
            let mut out = ctx.run_ui(egui::RawInput {
                screen_rect: Some(screen), time: Some(time), ..Default::default()
            }, |ui| {
                bp.focus.current = Some(id);
                bp.focus.begin(ui, None, press);
                (_, action) = draw_inner_with_open_scope(
                    &mut bp, ui, HomeDrawInput {
                        view: screen, top: 40.0, scale: 1.0, now: time,
                        lb: false, rb: false, start: false, glyph_family: GlyphFamily::SteamDeck,
                        reduced_motion: true, odin_recents: false,
                    }, &model, HomeBackdropStyle::Off, None, None, None, &[], false,
                    Some((live.owner, 1)), fresh, false, None, FavoriteRailView::default(), true, HomeRecsNotice::default(),
                );
            });
            textures.finish(&mut out);
            time += 1.0 / 60.0;
            action
        };
        assert_eq!(render(&live, id, true, true), None, "first paint cannot open a story");
        assert_eq!(render(&live, id, true, false), None, "a held press cannot open it");
        assert_eq!(render(&live, id, false, false), None);
        let expected = HomeAction::OpenNews(story.app_id, 3);
        assert_eq!(render(&live, id, true, true), Some(expected), "open the actual shown post");

        let new_login = HomeNewsLive { login_epoch: live.login_epoch + 1, ..live.clone() };
        let new_id = news_card_id(Some(&new_login), story);
        assert_ne!(new_id, id);
        assert_eq!(render(&new_login, new_id, true, true), None, "old login witness is not reusable");

        let unverified = HomeNewsLive { articles: Vec::new(), ..new_login.clone() };
        let unverified_id = news_card_id(Some(&unverified), story);
        assert_eq!(render(&unverified, unverified_id, false, false), None);
        assert_eq!(render(&unverified, unverified_id, true, true), None, "no GID proof, no event");
        assert_eq!(render(&new_login, new_id, false, false), None);
        assert_eq!(render(&new_login, new_id, true, true), Some(expected), "current login can open its witnessed story");
    }

    #[test]
    fn steam_home_painter_calibrates_carousel_and_shares_options_and_lower_focus() {
        use crate::bigpicture::steam_skin_switch::ActiveSkin;

        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        ui::install_fonts(&ctx);
        paint::set_reduced_motion_ctx(&ctx, true);
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0));
        let mut bp = BigPicture::default();
        bp.skin.set_skin(ActiveSkin::AuroraDefault);
        assert_eq!(bp.launcher_page_scale(1.8), 1.8, "Aurora's Home scale is unchanged");
        assert!(!bp.consume_steam_home_back());
        bp.skin.set_skin(ActiveSkin::SteamGameMode);
        bp.switch_tab(super::super::super::Tab::Library, 1.0, true);
        assert_eq!(bp.launcher_page_scale(1.8), 1.8, "other Steam pages are unchanged");
        bp.switch_tab(super::super::super::Tab::Home, 2.0, true);
        let s = bp.launcher_page_scale(1.8);
        assert!((s - 1.5).abs() < 0.001);
        let top_h = super::super::chrome::header_height(screen, s);
        let footer_h = super::super::chrome::footer_height(screen, s);
        assert!((footer_h - 60.0).abs() < 0.01);
        let view = Rect::from_min_max(pos2(0.0, top_h), pos2(screen.right(), screen.bottom() - footer_h));
        let model = sample_home_model(HomeTab::WhatsNew);
        let game = &model.carousel[1];
        let soundtrack = &model.carousel[2];
        let news = &model.news[0];
        let lower_card = Id::unique(("bp-news", news.app_id, news.post_index));
        let lower_tab = HomeTab::WhatsNew.id();

        ctx.data_mut(|d| d.insert_temp(Id::unique("home-long-recents-hit-probe"), true));
        for (case, (id, confirm, want_action, want_footer)) in [
            (game.focus_id, false, Some(HomeAction::OpenOptions(game.app_id)), HomeFooter::Carousel { options: true }),
            (game.focus_id, true, Some(HomeAction::OpenGame(game.app_id)), HomeFooter::Carousel { options: true }),
            (soundtrack.focus_id, false, None, HomeFooter::Carousel { options: false }),
            (go_to_library_id(), false, None, HomeFooter::Carousel { options: false }),
            (lower_tab, false, None, HomeFooter::LowerTabs),
            (lower_card, false, None, HomeFooter::LowerTabs),
        ].into_iter().enumerate() {
            let now = 3.0 + case as f64 * 0.25;
            // Start/options deliberately fences pointer registration. Measure
            // the two real portrait Hits on neutral frames instead, then
            // present the actual target once before a fresh confirm. Never
            // synthesize simultaneous Start+A or read a stale widget cache.
            let mut portrait_hits = Vec::new();
            for (step, neutral_focus) in [game.focus_id, soundtrack.focus_id, id].into_iter().enumerate() {
                let at = now + step as f64 * 0.04;
                let mut neutral_action = None;
                let mut neutral = ctx.run_ui(
                    egui::RawInput { screen_rect: Some(screen), ..Default::default() },
                    |ui| {
                        ui.set_clip_rect(view);
                        bp.focus.current = Some(neutral_focus);
                        bp.focus.begin(ui, None, false);
                        (_, neutral_action) = draw_inner(&mut bp, ui, HomeDrawInput {
                            view, top: view.top(), scale: s, now: at,
                            lb: false, rb: false, start: false,
                            glyph_family: GlyphFamily::SteamDeck, reduced_motion: true,
                            odin_recents: false,
                        }, &model);
                    },
                );
                textures.finish(&mut neutral);
                assert_eq!(neutral_action, None);
                if step < 2 {
                    let (seen_at, seen_id, hit) = ctx.data(|d| d.get_temp::<LongRecentsHitProbe>(
                        Id::unique("home-long-recents-hit-result"))).expect("current portrait registration");
                    assert_eq!((seen_at, seen_id), (at, neutral_focus));
                    let (rect, interact) = hit.expect("visible portrait item");
                    assert_eq!(rect, interact, "portrait interaction is fully visible");
                    portrait_hits.push(rect);
                }
            }
            let portrait = portrait_hits[0];
            let following = portrait_hits[1];
            assert!((portrait.width() - 216.0).abs() < 0.01);
            assert!((portrait.height() - 324.0).abs() < 0.01);
            assert!((portrait.top() - 504.0).abs() < 0.01);
            assert!((following.left() - portrait.right() - 18.0).abs() < 0.01);

            let mut action = None;
            let mut out = ctx.run_ui(
                egui::RawInput { screen_rect: Some(screen), ..Default::default() },
                |ui| {
                    ui.set_clip_rect(view);
                    bp.focus.current = Some(id);
                    bp.focus.begin(ui, None, confirm);
                    (_, action) = draw_inner(
                        &mut bp, ui,
                        HomeDrawInput {
                            view, top: view.top(), scale: s, now: now + 0.16,
                            lb: false, rb: false, start: !confirm,
                            glyph_family: GlyphFamily::SteamDeck, reduced_motion: true,
                            odin_recents: false,
                        },
                        &model,
                    );
                },
            );
            textures.finish(&mut out);
            assert_eq!(action, want_action, "focus {id:?}");
            assert_eq!(bp.steam_home_navigation.footer(&bp.focus), want_footer);
            let painted = flatten_clipped_shapes(&out.shapes);
            assert!(painted.iter().any(|shape| matches!(shape, Shape::Text(text)
                if text.galley.job.text == t!("Recent Games|home"))));
            assert!(!painted.iter().any(|shape| matches!(shape, Shape::Text(text)
                if text.galley.job.text == t!("Recently played"))));
            if !confirm && model.carousel.iter().any(|card| card.focus_id == id) {
                let (seen_at, seen_id, hit) = ctx.data(|d| d.get_temp::<LongRecentsHitProbe>(
                    Id::unique("home-long-recents-hit-result"))).expect("current options-frame registration");
                assert_eq!((seen_at, seen_id), (now + 0.16, id));
                assert!(hit.is_none(), "options input does not also register a pointer action");
            }
        }

        bp.scroller("page").pos = 160.0;
        bp.scroller("page").target = 160.0;
        bp.scroller("steam-home-carousel").pos = 200.0;
        bp.scroller("steam-home-carousel").target = 200.0;
        assert!(bp.consume_steam_home_back());
        assert_eq!(bp.scroller("page").pos, 0.0);
        assert_eq!(bp.scroller("page").target, 0.0);
        assert_eq!(bp.scroller("steam-home-carousel").pos, 0.0);
        assert_eq!(bp.scroller("steam-home-carousel").target, 0.0);
        assert_eq!(bp.focus.current, Some(model.carousel[0].focus_id));
        assert!(bp.menu.is_none(), "Back from Home must not open the Guide menu");
    }

    #[test]
    fn recommended_discovery_banner_pad_survives_empty_feeds_at_all_home_scales() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        ui::install_fonts(&ctx);
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0));
        let mut model = sample_home_model(HomeTab::Recommended);
        model.carousel.clear();
        model.recommended.clear();
        let id = discovery_queue_entry_id();
        assert!(model.lower_pane_focus(id));
        let mut bp = BigPicture::default();

        for scale in [1.0, 1.25, 1.42, 1.5] {
            // The same egui context retains widget responses from the previous
            // frame. After a scale change, register the new geometry in a real
            // neutral frame before reading its response in the active frame.
            // Do not mistake the previous scale's hit bounds for current paint.
            let mut neutral_action = None;
            let mut neutral = ctx.run_ui(
                egui::RawInput { screen_rect: Some(screen), ..Default::default() },
                |ui| {
                    bp.focus.current = Some(id);
                    bp.focus.begin(ui, None, false);
                    (_, neutral_action) = draw_inner(&mut bp, ui, HomeDrawInput {
                        view: screen, top: 40.0, scale, now: 0.0,
                        lb: false, rb: false, start: false, glyph_family: GlyphFamily::SteamDeck,
                        reduced_motion: true, odin_recents: false,
                    }, &model);
                },
            );
            textures.finish(&mut neutral);
            assert_eq!(neutral_action, None);
            for (lb, rb, expected) in [
                (false, false, HomeAction::OpenDiscoveryQueue),
                (true, false, HomeAction::SelectTab(HomeTab::Friends)),
                (false, true, HomeAction::SelectTab(HomeTab::WhatsNew)),
            ] {
                let mut action = None;
                let mut frame_clip = Rect::NOTHING;
                let mut out = ctx.run_ui(
                    egui::RawInput { screen_rect: Some(screen), ..Default::default() },
                    |ui| {
                        frame_clip = ui.clip_rect();
                        bp.focus.current = Some(id);
                        bp.focus.begin(ui, None, true);
                        (_, action) = draw_inner(&mut bp, ui, HomeDrawInput {
                            view: screen, top: 40.0, scale, now: 0.0,
                            lb, rb, start: false, glyph_family: GlyphFamily::SteamDeck,
                            reduced_motion: true, odin_recents: false,
                        }, &model);
                    },
                );
                textures.finish(&mut out);
                assert_eq!(action, Some(expected));
                // The painter and D-pad retain the full banner bounds; the
                // pointer target must be clipped to the accessible viewport.
                assert_eq!(bp.focus.current, Some(id));
                let (banner, place) = bp.focus.focused().expect("native recommended discovery bounds");
                assert_eq!(place, Place::Page);
                assert!((banner.height() - 150.0 * scale).abs() <= 1.0,
                    "full banner {banner:?} scale={scale}");
                let expected_hit = banner.intersect(frame_clip);
                assert!(expected_hit.is_positive());
                if lb || rb {
                    // The manual shoulder frame paints and registers focus but
                    // does not admit a discovery pointer contact. read_response
                    // may still return prior-frame geometry, not a live hit.
                    let state_id = Id::unique(("steam-home-open-state", ctx.viewport_id()));
                    let state = ctx.data(|d| d.get_temp::<HomeOpenState>(state_id))
                        .expect("current Home frame gate");
                    assert!(state.manual && state.pointer.is_none() && !state.opened);
                    assert!(!state.drawn.iter().any(|item| item.id == id));
                    // Re-register in a real neutral frame at the same scale and
                    // verify the *new* hit, with no replay of the shoulder/A.
                    let mut restored_action = None;
                    let mut restored = ctx.run_ui(
                        egui::RawInput { screen_rect: Some(screen), ..Default::default() },
                        |ui| {
                            bp.focus.current = Some(id);
                            bp.focus.begin(ui, None, false);
                            (_, restored_action) = draw_inner(&mut bp, ui, HomeDrawInput {
                                view: screen, top: 40.0, scale, now: 0.0,
                                lb: false, rb: false, start: false, glyph_family: GlyphFamily::SteamDeck,
                                reduced_motion: true, odin_recents: false,
                            }, &model);
                        },
                    );
                    textures.finish(&mut restored);
                    assert_eq!(restored_action, None);
                    assert_eq!(bp.focus.focused(), Some((banner, Place::Page)));
                    let state = ctx.data(|d| d.get_temp::<HomeOpenState>(state_id))
                        .expect("restored Home frame gate");
                    assert!(!state.manual && state.drawn.iter().any(|item| item.id == id));
                }
                let response = ctx.read_response(id).expect("native recommended discovery button");
                for (actual, expected) in [
                    (response.rect.left(), expected_hit.left()), (response.rect.right(), expected_hit.right()),
                    (response.rect.top(), expected_hit.top()), (response.rect.bottom(), expected_hit.bottom()),
                ] {
                    assert!((actual - expected).abs() <= 1.0,
                        "visible hit {:?} expected {expected_hit:?} scale={scale}", response.rect);
                }
                let right_panel = Rect::from_min_max(
                    pos2(banner.left() + banner.width() * 0.55, banner.top()), banner.max);
                assert!(flatten_clipped_shapes(&out.shapes).iter().any(|shape|
                    matches!(shape, Shape::Rect(r) if r.fill == Color32::from_rgb(56, 100, 131)
                        && (r.rect.height() - 150.0 * scale).abs() <= 1.0
                        && (r.rect.left() - right_panel.left()).abs() <= 1.0
                        && (r.rect.top() - right_panel.top()).abs() <= 1.0)),
                    "actual blue banner painter geometry scale={scale}");
            }
        }

        model.active_tab = HomeTab::Friends;
        assert!(!model.lower_pane_focus(id));
    }

    #[test]
    fn recommended_discovery_banner_pointer_path_clips_to_visible_area() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        ui::install_fonts(&ctx);
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1000.0, 600.0));
        let model = sample_home_model(HomeTab::Recommended);
        let rect = Rect::from_min_size(pos2(70.0, 100.0), vec2(860.0, 150.0));
        let clip = Rect::from_min_max(pos2(0.0, 175.0), screen.max);
        let mut bp = BigPicture::default();
        let mut draw_frame = |events| {
            let mut open = false;
            let mut out = ctx.run_ui(
                egui::RawInput { screen_rect: Some(screen), events, ..Default::default() },
                |ui| {
                    bp.focus.begin(ui, None, false);
                    begin_home_open_frame(&bp, ui, screen, HomeTab::Recommended, None, 1.0, false, true);
                    open = paint_recommended_discovery_entry(&mut bp, ui, rect, clip, &model, 1.0);
                },
            );
            textures.finish(&mut out);
            open
        };
        assert!(!draw_frame(vec![]));
        // egui normalizes touchscreen taps onto this same primary-pointer path.
        for (pos, expected) in [(pos2(150.0, 130.0), false), (pos2(150.0, 200.0), true)] {
            let event = |pressed| egui::Event::PointerButton {
                pos, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE,
            };
            assert!(!draw_frame(vec![egui::Event::PointerMoved(pos), event(true)]));
            assert_eq!(draw_frame(vec![event(false)]), expected);
            assert!(!draw_frame(vec![]), "a released contact may never replay");
            assert!(!draw_frame(vec![event(false)]), "release without a fresh press");
        }
    }

    #[test]
    fn lb_rb_cycles_lower_three_tabs_in_official_order() {
        assert_eq!(
            HomeTab::ALL,
            [HomeTab::WhatsNew, HomeTab::Friends, HomeTab::Recommended]
        );
        assert_eq!(HomeTab::WhatsNew.step(1), HomeTab::Friends);
        assert_eq!(HomeTab::Friends.step(1), HomeTab::Recommended);
        assert_eq!(HomeTab::Recommended.step(1), HomeTab::WhatsNew);
        assert_eq!(HomeTab::WhatsNew.step(-1), HomeTab::Recommended);
        assert_eq!(HomeTab::Recommended.step(-1), HomeTab::Friends);
        assert_eq!(HomeTab::Friends.step(-1), HomeTab::WhatsNew);

        for tab in HomeTab::ALL {
            assert_eq!(HomeTab::from_index(tab.index()), tab);
            assert!(!tab.label().is_empty());
        }
        assert_ne!(HomeTab::WhatsNew.id(), HomeTab::Friends.id());
        assert_ne!(HomeTab::Friends.id(), HomeTab::Recommended.id());
        assert_ne!(HomeTab::WhatsNew.id(), HomeTab::Recommended.id());

        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 720.0));
        let view = Rect::from_min_max(pos2(0.0, 40.0), pos2(1280.0, 680.0));
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();

        // RB steps WhatsNew -> Friends.
        let model = sample_home_model(HomeTab::WhatsNew);
        let mut bp = BigPicture::default();
        let mut rb_action = None;
        let mut out = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(screen),
                ..Default::default()
            },
            |ui| {
                bp.focus.begin(ui, None, false);
                let (_, act) = draw_inner(
                    &mut bp,
                    ui,
                    HomeDrawInput {
                        view,
                        top: view.top(),
                        scale: 1.0,
                        now: 1.0,
                        lb: false,
                        rb: true,
                        start: false,
                        glyph_family: GlyphFamily::SteamDeck,
                        reduced_motion: true,
                        odin_recents: false,
                    },
                    &model,
                );
                rb_action = act;
            },
        );
        textures.finish(&mut out);
        assert_eq!(rb_action, Some(HomeAction::SelectTab(HomeTab::Friends)));

        // LB steps WhatsNew -> Recommended (cyclic wrap).
        let mut lb_action = None;
        let mut out2 = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(screen),
                ..Default::default()
            },
            |ui| {
                bp.focus.begin(ui, None, false);
                let (_, act) = draw_inner(
                    &mut bp,
                    ui,
                    HomeDrawInput {
                        view,
                        top: view.top(),
                        scale: 1.0,
                        now: 2.0,
                        lb: true,
                        rb: false,
                        start: false,
                        glyph_family: GlyphFamily::SteamDeck,
                        reduced_motion: true,
                        odin_recents: false,
                    },
                    &model,
                );
                lb_action = act;
            },
        );
        textures.finish(&mut out2);
        assert_eq!(lb_action, Some(HomeAction::SelectTab(HomeTab::Recommended)));
    }

    #[test]
    fn header_bg_opacity_is_zero_at_top_and_fades_on_scroll() {
        assert_eq!(home_header_bg_opacity(0.0, 1.0), 0.0);
        assert_eq!(home_header_bg_opacity(-40.0, 1.0), 0.0);

        let samples = [0.0_f32, 35.0, 70.0, 105.0, 140.0, 280.0];
        let mut prev = -1.0_f32;
        for scroll in samples {
            let op = home_header_bg_opacity(scroll, 1.0);
            assert!(op.is_finite());
            assert!(op >= prev, "opacity must be monotonically non-decreasing");
            assert!((0.0..=DEFAULT_HEADER_BG_OPACITY).contains(&op));
            prev = op;
        }
        assert!((home_header_bg_opacity(70.0, 1.0) - DEFAULT_HEADER_BG_OPACITY * 0.5).abs() < 1e-4);
        assert!((home_header_bg_opacity(140.0, 1.0) - DEFAULT_HEADER_BG_OPACITY).abs() < 1e-5);
        assert!((home_header_bg_opacity(400.0, 1.0) - DEFAULT_HEADER_BG_OPACITY).abs() < 1e-5);

        // Scale-aware fade threshold (`140px * 1.5 = 210px`).
        assert!(home_header_bg_opacity(140.0, 1.5) < DEFAULT_HEADER_BG_OPACITY);
        assert!((home_header_bg_opacity(210.0, 1.5) - DEFAULT_HEADER_BG_OPACITY).abs() < 1e-5);

        // Non-finite guards.
        assert_eq!(home_header_bg_opacity(f32::NAN, 1.0), 0.0);
        assert_eq!(home_header_bg_opacity(f32::NEG_INFINITY, 1.0), 0.0);
        assert_eq!(home_header_bg_opacity(f32::INFINITY, 1.0), DEFAULT_HEADER_BG_OPACITY);
        assert!((home_header_bg_opacity(140.0, f32::NAN) - DEFAULT_HEADER_BG_OPACITY).abs() < 1e-5);
    }


    #[test]
    fn w52_favorite_compact_rail_uses_exact_density_focus_and_owner() {
        use crate::bigpicture::{Page,Tab};
        use egui::{Event,Modifiers,PointerButton};
        for s in [1.0,1.25,1.5] {
            let ctx=egui::Context::default();
            let mut textures = crate::test_textures::FrameTextures::default();
            let bounds=Rect::from_min_size(Pos2::ZERO,vec2(330.0,600.0));
            let mut bp=BigPicture::default();
            bp.tab=Tab::Home;
            bp.steam_home_tab=HomeTab::Friends;
            let favorites=(0..5).map(|i|{
                let mut card=sample_home_model(HomeTab::Friends).friends.remove(0);
                card.steam_id=100+i;
                card.name=format!("Fixture long favorite {i}");
                card.status_text="Offline".into();
                card.avatar_hash=None;
                HomeFriendFavorite{card,online:false}
            }).collect::<Vec<_>>();
            let id=favorites[1].id();
            bp.focus.current=Some(id);
            let mut prefs=crate::app::Prefs::default();
            let view=FavoriteRailView::current(&prefs,Some(7),Some(7),1,2,3);
            assert!(!view.compact);
            let labels = HomeTab::ALL.map(HomeTab::label);
            let tabs: [SpTabItem<'_>; 3] = std::array::from_fn(|i| SpTabItem {
                id: HomeTab::ALL[i].id(), label: labels[i].as_str(), count: None, unread_dot: false,
            });
            let tab_row = Rect::from_min_size(pos2(10.0, 2.0), vec2(310.0, 40.0 * s));
            let mut draw=|bp:&mut BigPicture,now,view:FavoriteRailView,events:Vec<Event>,press,cards:&[HomeFriendFavorite]|{
                let mut result=(0.0,None);
                let mut hit=None;
                let mut output=ctx.run_ui(egui::RawInput{screen_rect:Some(bounds),time:Some(now),events,..Default::default()},|ui|{
                    bp.focus.begin(ui,None,press);
                    // Production registers the real lower tabs before their rail.
                    // Passing the fallback ID to Focus::end alone does not register it.
                    let before_tabs = bp.focus.current;
                    let tab_action = draw_odin_home_tab_row(
                        ui, &mut bp.focus, tab_row, bounds, &tabs, HomeTab::Friends.index(),
                        GlyphFamily::SteamDeck, s, HomeTabRowStyle::NewsPane,
                    );
                    if before_tabs.is_some_and(|target| favorites.iter().any(|favorite| favorite.id() == target)) {
                        assert_eq!(tab_action, None, "a favorite's input must not activate the fallback tab");
                    }
                    result=draw_home_friend_favorites(bp,ui,10.0,64.0*s,310.0,bounds,cards,s,view);
                    hit=bp.focus.focused().map(|(rect,_)|rect);
                    let directed_to_friends = bp.focus.current == Some(HomeTab::Friends.id());
                    let assigned = bp.focus.end(&[],HomeTab::Friends.id());
                    if directed_to_friends {
                        assert!(hit.is_some_and(|rect| rect.is_positive() && rect.intersects(tab_row)),
                            "semantic fallback must be the registered, visible Friends tab");
                        assert!(!assigned, "reconciliation must retain the real tab, not select a neighbor");
                        assert_eq!(bp.focus.current, Some(HomeTab::Friends.id()));
                    }
                });
                textures.finish(&mut output);
                (result,hit)
            };
            // Start with real selected identity in a narrow rail, not a
            // fabricated hit rectangle. Set a visible nonzero scroll in old units.
            let pitch=216.0*s;
            bp.scroller(FAVORITE_RAIL).pos=pitch;
            bp.scroller(FAVORITE_RAIL).target=pitch;
            let ((regular,action),hit)=draw(&mut bp,1.0,view,vec![],false,&favorites);
            assert_eq!(action,None);
            assert!((regular-118.0*s).abs()<0.001);
            assert!((hit.expect("actual regular card").height()-62.0*s).abs()<0.001);
            assert_eq!(bp.focus.current,Some(id));
            assert!(prefs.set_favorite_friends_compact(7,false,true));
            let compact=FavoriteRailView::current(&prefs,Some(7),Some(7),1,2,3);
            assert!(compact.compact);
            let ((dense,action),hit)=draw(&mut bp,2.0,compact,vec![],true,&favorites);
            assert_eq!(action,None,"density transition must retire old confirm");
            assert!((dense-92.0*s).abs()<0.001&&dense<regular);
            assert!((hit.expect("actual compact card").height()-46.0*s).abs()<0.001);
            assert_eq!(bp.focus.current,Some(id));
            assert!(bp.scroller(FAVORITE_RAIL).pos>0.0,"preserve rail position");
            // Settle the existing scroller; new independent controller edge
            // opens the exact same friend and normal B returns to its focus.
            bp.scroller(FAVORITE_RAIL).pos=bp.scroller(FAVORITE_RAIL).target;
            let _=draw(&mut bp,3.0,compact,vec![],false,&favorites);
            assert_eq!(draw(&mut bp,4.0,compact,vec![],true,&favorites).0.1,
                Some(HomeAction::OpenFriend(favorites[1].card.steam_id)));
            bp.open(Page::Friend(favorites[1].card.steam_id),4.1);
            bp.back(4.2);
            assert_eq!(bp.focus.current,Some(id));
            // A touch begun on compact geometry must not activate on the
            // replacement regular paint. Use the real registered hit.
            let _=draw(&mut bp,5.0,compact,vec![],false,&favorites);
            bp.scroller(FAVORITE_RAIL).pos=bp.scroller(FAVORITE_RAIL).target;
            let _=draw(&mut bp,5.05,compact,vec![],false,&favorites);
            let target=ctx.read_response(id).expect("presented favorite").interact_rect.intersect(bounds);
            assert!(target.is_positive());
            let pos=target.center();
            let button=|pressed|Event::PointerButton{pos,button:PointerButton::Primary,pressed,modifiers:Modifiers::NONE};
            assert_eq!(draw(&mut bp,5.1,compact,vec![Event::PointerMoved(pos)],false,&favorites).0.1,None);
            assert_eq!(draw(&mut bp,5.15,compact,vec![button(true)],false,&favorites).0.1,None);
            assert!(prefs.set_favorite_friends_compact(7,true,false));
            let regular_again=FavoriteRailView::current(&prefs,Some(7),Some(7),1,2,3);
            assert_eq!(draw(&mut bp,5.2,regular_again,vec![button(false)],false,&favorites).0.1,None);
            // A membership change preserves an existing card, but cannot reuse
            // its old confirm or send a removed card's confirm to a neighbor.
            bp.focus.current = Some(id);
            assert_eq!(draw(&mut bp, 5.3, regular_again, vec![], true, &favorites[..4]).0.1, None);
            assert_eq!(bp.focus.current, Some(id));
            let removed = favorites.iter().filter(|card| card.id() != id).cloned().collect::<Vec<_>>();
            assert_eq!(draw(&mut bp, 5.4, regular_again, vec![], true, &removed).0.1, None);
            assert_eq!(bp.focus.current, Some(HomeTab::Friends.id()));
            let _ = draw(&mut bp, 5.5, regular_again, vec![], false, &favorites);
            // Fresh account/reconnect with reused friend ID never inherits
            // the preference, position or pressed target. Missing owner
            // with a stale model projects no card, even with old data.
            let other=FavoriteRailView::current(&prefs,Some(8),Some(8),2,3,4);
            bp.focus.current=Some(id);
            assert_eq!(draw(&mut bp,6.0,other,vec![],true,&favorites).0.1,None);
            assert_eq!(bp.focus.current,Some(HomeTab::Friends.id()));
            assert_eq!(bp.scroller(FAVORITE_RAIL).pos,0.0);
            bp.focus.current = Some(id);
            assert_eq!(draw(&mut bp, 6.25, other, vec![], true, &[]).0, (0.0, None));
            assert_eq!(bp.focus.current, Some(HomeTab::Friends.id()), "empty favorites return to the real tab");
            let _ = draw(&mut bp, 6.5, other, vec![], false, &favorites);
            bp.focus.current = Some(id);
            let mismatch=FavoriteRailView::current(&prefs,Some(8),Some(7),2,3,4);
            assert_eq!(draw(&mut bp,7.0,mismatch,vec![],true,&favorites).0,(0.0,None));
            assert_eq!(bp.focus.current, Some(HomeTab::Friends.id()), "stale owner cannot restore a card");
            assert_eq!(draw(&mut bp,8.0,other,vec![],false,&[]).0,(0.0,None));
        }
    }

    #[test]
    fn steam_home_offline_favorite_and_dated_activity_return_to_exact_pad_or_touch_source() {
        use crate::bigpicture::{Page, Tab};
        use egui::{Event, Modifiers, PointerButton};
        let bounds = Rect::from_min_size(Pos2::ZERO, vec2(800.0, 600.0));
        for (favorite,compact) in [(true,false),(true,true),(false,false)] {
            for touch in [true, false] {
                let ctx = egui::Context::default();
                let mut textures = crate::test_textures::FrameTextures::default();
                let mut card = sample_home_model(HomeTab::Friends).friends.remove(0);
                card.game_app_id = None;
                card.owns_game = false;
                card.in_game = false;
                card.status_text = "Offline".into();
                let author = card.steam_id;
                let favorites = [HomeFriendFavorite { card, online: false }];
                let row = HomeFriendActivityRow {
                    focus_id: Id::unique("fixture-dated-feed-row"), author, date: "12 Sep".into(),
                    name: "Fixture".into(), action: "Fixture activity".into(), title: String::new(),
                    body: String::new(), comments: None, likes: None, objects: Vec::new(),
                };
                let id = if favorite { favorites[0].id() } else { row.focus_id };
                let activity = HomeFriendActivity::Ready(vec![row]);
                let mut bp = BigPicture::default();
                bp.tab = Tab::Home;
                bp.steam_home_tab = HomeTab::Friends;
                if !touch { bp.focus.current = Some(id); }
                let mut draw = |bp: &mut BigPicture, now, events, accept| {
                    let mut action = None;
                    let mut out = ctx.run_ui(egui::RawInput {
                        events, time: Some(now), screen_rect: Some(bounds), ..Default::default()
                    }, |ui| {
                        bp.focus.begin(ui, None, accept);
                        let (_, next) = if favorite {
                            draw_home_friend_favorites(bp, ui, 10.0, 10.0, 780.0, bounds, &favorites, 1.0,
                                FavoriteRailView{owner:Some(7),launch:1,login:1,visit:1,compact})
                        } else {
                            begin_home_open_frame(bp, ui, bounds, HomeTab::Friends, None, 1.0, false, true);
                            draw_home_friend_activity(bp, ui, 10.0, 10.0, 780.0, bounds,
                                &activity, Some(author), 1.0, bounds, true, false)
                        };
                        action = action.or(next);
                        bp.focus.end(&[], HomeTab::Friends.id());
                    });
                    textures.finish(&mut out);
                    action
                };
                assert_eq!(draw(&mut bp, 1.0, vec![], false), None);
                let next = if touch {
                    let target = ctx.read_response(id).expect("actual friend/activity row").interact_rect.intersect(bounds);
                    assert!(target.is_positive());
                    let pos = target.center();
                    let input = |pressed| vec![Event::PointerButton {
                        pos, button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE,
                    }];
                    assert_eq!(draw(&mut bp, 1.8, vec![Event::PointerMoved(pos)], false), None);
                    assert_eq!(draw(&mut bp, 1.9, input(true), false), None);
                    draw(&mut bp, 2.0, input(false), false)
                } else {
                    draw(&mut bp, 2.0, vec![], true)
                };
                assert_eq!(next, Some(HomeAction::OpenFriend(author)));
                assert_eq!(bp.focus.current, Some(id));
                assert_eq!(draw(&mut bp, 2.1, vec![], false), None, "one shot");
                bp.open(Page::Friend(author), 2.2);
                assert!(matches!(bp.page(), Page::Friend(id) if id == author));
                bp.back(3.0);
                assert!(matches!(bp.page(), Page::Tab(Tab::Home)));
                assert_eq!(bp.focus.current, Some(id));
            }
        }
    }


    fn assert_visible_lower_panel_clicks(empty_recents: bool) {
        use egui::{Event, Modifiers, PointerButton};

        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 720.0));
        let view = Rect::from_min_max(pos2(0.0, 40.0), pos2(1280.0, 680.0));

        for tab in HomeTab::ALL {
            let ctx = egui::Context::default();
            let mut textures = crate::test_textures::FrameTextures::default();
            let mut model = sample_home_model(tab);
            if empty_recents {
                model.carousel.clear();
            }
            let live = w25_news_fixture(&mut model);
            ctx.data_mut(|d| d.insert_temp(home_news_live_id(), live.clone()));
            let (card, expected) = match tab {
                HomeTab::WhatsNew => {
                    let news = &model.news[0];
                    (
                        news_card_id(Some(&live), news),
                        HomeAction::OpenNews(news.app_id, news.post_index),
                    )
                }
                HomeTab::Friends => {
                    // Selecting the person must not follow the adjacent unowned game.
                    model.friends[0].owns_game = false;
                    let friend = &model.friends[0];
                    (
                        home_playing_member_id(friend.game_app_id.unwrap(), friend.steam_id),
                        HomeAction::OpenFriend(friend.steam_id),
                    )
                }
                HomeTab::Recommended => {
                    let game = &model.recommended[0];
                    (
                        Id::unique(("bp-steam-home-rec", game.app_id, game.owned_play_next)),
                        HomeAction::OpenPlayNext(game.app_id),
                    )
                }
            };
            let mut draw = |bp: &mut BigPicture, now, page_scroll, events| {
                let mut result = None;
                let mut out = ctx.run_ui(
                    egui::RawInput {
                        events,
                        screen_rect: Some(screen),
                        time: Some(now),
                        ..Default::default()
                    },
                    |ui| {
                        result.get_or_insert_with(|| {
                            ui.set_clip_rect(ui.clip_rect().intersect(view));
                            bp.preferred = None;
                            bp.focus.begin(ui, None, false);
                            let (_, action) = draw_inner(
                                bp,
                                ui,
                                HomeDrawInput {
                                    view,
                                    top: view.top() - page_scroll,
                                    scale: 1.0,
                                    now,
                                    lb: false,
                                    rb: false,
                                    start: false,
                                    glyph_family: GlyphFamily::SteamDeck,
                                    reduced_motion: true,
                                    odin_recents: false,
                                },
                                &model,
                            );
                            let preferred = bp.preferred.into_iter().collect::<Vec<_>>();
                            bp.focus
                                .end(&preferred, super::super::chrome::top_search_id());
                            (action, ui.ctx().read_response(card))
                        });
                    },
                );
                textures.finish(&mut out);
                result.expect("egui ran the HOME frame")
            };
            let mut bp = BigPicture::default();
            if !empty_recents {
                let (resting, hidden) = draw(&mut bp, 1.0, 0.0, Vec::new());
                assert!(resting.is_none() && hidden.is_none(), "no first-screen target for {tab:?}");
            }
            let page_scroll = if empty_recents { 0.0 } else { view.height() * 0.5 };
            let (idle, hit) = draw(&mut bp, 1.05, page_scroll, Vec::new());
            assert_eq!(idle, None);
            assert_ne!(bp.focus.current, Some(card), "do not pre-focus the card");
            let hit = hit.unwrap_or_else(|| {
                panic!(
                    "HOME did not register a visible card: empty_recents={empty_recents}, {tab:?}"
                )
            });
            let visible = hit.interact_rect.intersect(view);
            assert!(
                visible.is_positive(),
                "card must intersect clipped HOME: {tab:?}"
            );
            let pos = visible.center();

            let pointer = |pos, pressed| {
                vec![
                    Event::PointerMoved(pos),
                    Event::PointerButton {
                        pos,
                        button: PointerButton::Primary,
                        pressed,
                        modifiers: Modifiers::NONE,
                    },
                ]
            };
            let (pressed, hit) = draw(&mut bp, 1.1, page_scroll, pointer(pos, true));
            assert_eq!(pressed, None, "pointer down alone cannot activate {tab:?}");
            assert!(
                hit.is_some_and(|r| r.is_pointer_button_down_on()),
                "pointer down did not hit {tab:?}"
            );
            let (released, hit) = draw(&mut bp, 1.2, page_scroll, pointer(pos, false));
            assert!(
                hit.is_some_and(|r| r.clicked()),
                "pointer release did not click {tab:?}"
            );
            assert_eq!(
                released,
                Some(expected),
                "wrong HOME action: empty_recents={empty_recents}, {tab:?}"
            );
            if tab == HomeTab::Friends {
                let friend = &model.friends[0];
                let game = ctx.read_response(home_friend_row_id(friend)).expect("visible game banner");
                let banner = game.interact_rect.intersect(view);
                assert!(banner.is_positive() && !banner.intersect(visible).is_positive());
                let game_pos = banner.center();
                assert_eq!(draw(&mut bp, 1.3, page_scroll, pointer(pos, true)).0, None);
                assert_eq!(draw(&mut bp, 1.4, page_scroll, pointer(game_pos, false)).0, None,
                    "crossing from the player to the game cannot open either destination");
                let game_id = home_friend_row_id(friend);
                assert!(ctx.read_response(game_id).is_some_and(|r| r.interact_rect.contains(game_pos)),
                    "cancelled release must still present the banner for the next down");
                assert_eq!(draw(&mut bp, 1.5, page_scroll, pointer(game_pos, true)).0, None);
                assert!(ctx.read_response(game_id).is_some_and(|r| r.is_pointer_button_down_on()),
                    "fresh press without an idle frame must hit the banner");
                assert_eq!(draw(&mut bp, 1.6, page_scroll, pointer(game_pos, false)).0,
                    Some(HomeAction::OpenStoreApp(friend.game_app_id.unwrap())), "only the unowned game banner opens the store");
                assert_eq!(draw(&mut bp, 1.7, page_scroll, Vec::new()).0, None, "one action per tap");
            }
        }
    }

    #[test]
    fn empty_recents_lower_panels_click_visible_cards() {
        assert_visible_lower_panel_clicks(true);
    }

    #[test]
    fn populated_recents_lower_panels_click_visible_cards() {
        assert_visible_lower_panel_clicks(false);
    }

    #[test]
    fn w89_home_calibrated_layout_locks_single_142_scale_without_floating_watermark() {
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0));
        let view = Rect::from_min_max(pos2(0.0, 57.0), pos2(1920.0, 1021.0));
        // Even when an upstream caller passes an inflated scale (user_scale=1.3),
        // standard text scale (100%) locks Home to the single 1.42x viewport CSS unit.
        let css = home_calibrated_css_unit(screen, view, 1.95, 1.0, 100).expect("calibrated 1080p unit");
        assert!((css - 1080.0 / 761.5).abs() < 0.001);
        assert!(home_calibrated_css_unit(screen, view, 1.95, 1.0, 125).is_none());

        let layout = compute_home_carousel_layout_calibrated(screen, view, view.top(), 6, 0.0, css);
        let c0 = layout.cards[0].rect;
        let c1 = layout.cards[1].rect;
        let c2 = layout.cards[2].rect;
        assert!((c0.top() - 575.8).abs() < 1.0 && (c0.bottom() - 894.2).abs() < 1.0, "{c0:?}");
        assert!((c0.width() - 681.5).abs() < 1.5 && (c0.height() - 318.4).abs() < 1.0, "{c0:?}");
        assert!((c1.top() - 579.4).abs() < 1.0 && (c1.width() - 207.1).abs() < 1.0, "{c1:?}");
        assert!(((c2.left() - c1.left()) - 222.0).abs() < 1.0, "portrait pitch must be ~222px");

        // Render calibrated populated Home at scroll zero: no floating "Recent Games" watermark,
        // compat badge renders on verified/controller-full card, and friends count badge renders on card 1.
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let mut model = sample_home_model(HomeTab::WhatsNew);
        model.carousel[0].recent_minutes = Some(60);
        model.carousel[0].running = false;
        model.carousel[0].friends_playing = 0;
        model.carousel[1].friends_playing = 3;
        let compat = [(true, true), (false, false), (false, false)];
        let mut bp = BigPicture::default();
        let mut out = ctx.run_ui(
            egui::RawInput { screen_rect: Some(screen), time: Some(1.0), ..Default::default() },
            |ui| {
                ui.set_clip_rect(view);
                bp.focus.current = Some(model.carousel[0].focus_id);
                bp.focus.begin(ui, None, false);
                draw_inner_calibrated(
                    &mut bp,
                    ui,
                    HomeDrawInput {
                        view,
                        top: view.top(),
                        scale: 1.95,
                        now: 1.0,
                        lb: false,
                        rb: false,
                        start: false,
                        glyph_family: GlyphFamily::Xbox,
                        reduced_motion: true,
                        odin_recents: true,
                    },
                    &model,
                    HomeBackdropStyle::Off,
                    Some(1.0),
                    None,
                    Some(css),
                    &compat,
                    false,
                );
            },
        );
        textures.finish(&mut out);
        let shapes = flatten_clipped_shapes(&out.shapes);
        assert!(
            !shapes.iter().any(|s| matches!(s, Shape::Text(t) if t.galley.job.text == t!("Recent Games|home"))),
            "populated scroll-zero Home must not paint a floating Recent Games watermark"
        );
        assert!(
            shapes.iter().any(|s| matches!(s, Shape::Text(t) if t.galley.job.text == "3")),
            "secondary portrait card with friends_playing=3 must paint its corner count badge"
        );
        assert!(
            shapes.iter().any(|s| matches!(s, Shape::Mesh(m)
                if m.vertices.iter().any(|v| v.color == Color32::from_rgb(25, 159, 255)))),
            "focused Deck Verified card must paint the SteamOS compat checkmark badge"
        );
    }

    #[test]
    fn w89_home_featured_card_uses_localized_header_urls_and_custom_grid() {
        use std::time::{Duration, Instant};

        let root = tempfile::tempdir().unwrap();
        let grid = root.path().join("userdata/7/config/grid");
        std::fs::create_dir_all(&grid).unwrap();
        let mut card = sample_home_model(HomeTab::WhatsNew).carousel.remove(0);
        card.app_id = 983_715;
        let custom = grid.join(format!("{}.png", card.app_id));
        image::RgbImage::new(92, 43).save(&custom).unwrap();
        let local_url = reqwest::Url::from_file_path(&custom).unwrap().to_string();

        let mut fixture = W24PortraitLoader::new(card.app_id, 1);
        fixture.local_portrait = Some(local_url.clone());
        let loader = Arc::new(fixture);
        let rt = tokio::runtime::Builder::new_current_thread().build().unwrap();
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        ctx.add_texture_loader(loader.clone());
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0));
        let rect = Rect::from_min_size(pos2(38.0, 576.0), vec2(682.0, 319.0));
        let hit = Hit { focused: true, activated: false, glow: 1.0, response: None };

        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let mut out = ctx.run_ui(
                egui::RawInput { screen_rect: Some(screen), ..Default::default() },
                |ui| {
                    ui.set_clip_rect(screen);
                    paint_carousel_game_capsule_with_art(
                        ui,
                        rect,
                        &card,
                        HomeCapsuleArt::Featured,
                        &hit,
                        SpCapsuleStyle::default(),
                        1.5,
                        Some((root.path(), rt.handle(), 7)),
                    );
                },
            );
            textures.finish(&mut out);
            let calls = loader.calls.lock().unwrap();
            if !calls.is_empty() {
                assert!(calls.iter().any(|uri| uri == &local_url), "expected local header override, got {calls:?}");
                break;
            }
            drop(calls);
            assert!(Instant::now() < deadline, "featured header lookup timed out");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    fn w90_home_calibrated_all_three_tabs_and_focused_friends_pill_match_steamos() {
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0));
        let view = Rect::from_min_max(pos2(0.0, 57.0), pos2(1920.0, 1021.0));
        let css = home_calibrated_css_unit(screen, view, 1.95, 1.0, 100).expect("1.42x unit");

        // 1. Focused Friends tab pill inside calibrated lower pane uses bright `#59BF40`
        //    green online count badge with white text & dynamic controller glyphs.
        for tab in HomeTab::ALL {
            let ctx = egui::Context::default();
            let mut textures = crate::test_textures::FrameTextures::default();
            let mut model = sample_home_model(tab);
            model.friends.push(HomeFriendCard {
                steam_id: 76561198000000002,
                name: "Julius".into(),
                status_text: "Online".into(),
                game_app_id: None,
                owns_game: false,
                avatar_hash: None,
                in_game: false,
            });
            let mut bp = BigPicture::default();
            let mut out = ctx.run_ui(
                egui::RawInput { screen_rect: Some(screen), time: Some(1.0), ..Default::default() },
                |ui| {
                    ui.set_clip_rect(view);
                    bp.focus.current = Some(tab.id());
                    bp.focus.begin(ui, None, false);
                    draw_inner_calibrated(
                        &mut bp,
                        ui,
                        HomeDrawInput {
                            view,
                            top: view.top() - 920.0,
                            scale: 1.95,
                            now: 1.0,
                            lb: false,
                            rb: false,
                            start: false,
                            glyph_family: GlyphFamily::Xbox,
                            reduced_motion: true,
                            odin_recents: true,
                        },
                        &model,
                        HomeBackdropStyle::Off,
                        Some(1.0),
                        None,
                        Some(css),
                        &[],
                        false,
                    );
                },
            );
            textures.finish(&mut out);
            let shapes = flatten_clipped_shapes(&out.shapes);
            // Active focused tab pill must render white `#FFFFFF` capsule across ALL 3 tabs.
            assert!(
                shapes.iter().any(|s| matches!(s, Shape::Rect(r) if r.fill == Color32::WHITE && (r.rect.height() - 34.0 * css).abs() < 1.5)),
                "calibrated {tab:?} tab must render focused 34 CSS white pill"
            );
            if tab == HomeTab::Friends {
                assert!(
                    shapes.iter().any(|s| matches!(s, Shape::Rect(r) if r.fill == SpPalette::PLAY_GREEN && (r.rect.height() - 22.0 * css).abs() < 1.5)),
                    "focused Friends pill must elevate online count badge to bright PLAY_GREEN"
                );
                assert!(
                    shapes.iter().any(|s| matches!(s, Shape::Text(t) if t.galley.job.text == "Alex")),
                    "calibrated Friends tab must render in-game friend card"
                );
                assert!(
                    shapes.iter().any(|s| matches!(s, Shape::Text(t) if t.galley.job.text == "Julius")),
                    "calibrated Friends tab must render online-only compact friend card"
                );
            }
            if tab == HomeTab::Recommended {
                assert!(bp.focus.exists(discovery_queue_entry_id()), "native calibrated queue entry");
                assert!(
                    shapes.iter().any(|s| matches!(s, Shape::Text(t) if t.galley.job.text == "Elden Ring")),
                    "calibrated Recommended tab must render calibrated recommendation cards"
                );
            }
        }
    }

    #[test]
    fn w91_home_calibrated_sticky_58css_tabs_tracked_subtitles_and_continuation_rows() {
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0));
        let view = Rect::from_min_max(pos2(0.0, 57.0), pos2(1920.0, 1021.0));
        let css = home_calibrated_css_unit(screen, view, 1.95, 1.0, 100).expect("1.42x unit");

        // 1. Pinned WhatsNew pane uses 58 CSS sticky tab backdrop (`rgba(0,0,0,0.5)`),
        //    hides the unread dot while viewing WhatsNew, and tracks tab labels at 0.5*css.
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let mut model = sample_home_model(HomeTab::WhatsNew);
        model.updates.push(HomeRecommendedCard {
            app_id: 70300,
            title: "VVVVVV".into(),
            subtitle: "2026/12/27".into(),
            update_size: Some("103.6 MB".into()),
            owned_play_next: true,
        });
        model.popular.push(HomeRecommendedCard {
            app_id: 553420,
            title: "TUNIC".into(),
            subtitle: "".into(),
            update_size: None,
            owned_play_next: true,
        });
        let mut bp = BigPicture::default();
        let mut out = ctx.run_ui(
            egui::RawInput { screen_rect: Some(screen), time: Some(1.0), ..Default::default() },
            |ui| {
                ui.set_clip_rect(view);
                bp.focus.current = Some(HomeTab::WhatsNew.id());
                bp.focus.begin(ui, None, false);
                draw_inner_calibrated(
                    &mut bp,
                    ui,
                    HomeDrawInput {
                        view,
                        top: view.top() - 920.0,
                        scale: 1.95,
                        now: 1.0,
                        lb: false,
                        rb: false,
                        start: false,
                        glyph_family: GlyphFamily::SteamDeck,
                        reduced_motion: true,
                        odin_recents: true,
                    },
                    &model,
                    HomeBackdropStyle::Off,
                    Some(1.0),
                    None,
                    Some(css),
                    &[],
                    false,
                );
            },
        );
        textures.finish(&mut out);
        let shapes = flatten_clipped_shapes(&out.shapes);
        assert!(
            shapes.iter().any(|s| matches!(s, Shape::Rect(r)
                if r.fill == Color32::from_black_alpha(128) && (r.rect.height() - 58.0 * css).abs() < 1.5)),
            "pinned lower-tab header must paint 58 CSS rgba(0,0,0,0.5) backdrop"
        );
        assert!(
            !shapes.iter().any(|s| matches!(s, Shape::Circle(c) if c.fill == Color32::from_rgb(26, 159, 255))),
            "active WhatsNew pane must hide the unread blue dot"
        );
        assert!(
            shapes.iter().any(|s| matches!(s, Shape::Text(t)
                if t.galley.job.text == HomeTab::WhatsNew.label()
                    && (t.galley.job.sections[0].format.extra_letter_spacing - 0.5 * css).abs() < 0.05)),
            "calibrated lower-tab labels must apply 0.5 CSS letter-spacing"
        );
        // 2. Calibrated focused status subtitle uses 0.5 CSS tracking even without recent_minutes.
        let mut model2 = sample_home_model(HomeTab::WhatsNew);
        model2.carousel[1].recent_minutes = None;
        model2.carousel[1].friends_playing = 0;
        model2.carousel[1].status_label = "Installed".into();
        let mut bp2 = BigPicture::default();
        let mut out2 = ctx.run_ui(
            egui::RawInput { screen_rect: Some(screen), time: Some(1.0), ..Default::default() },
            |ui| {
                ui.set_clip_rect(view);
                bp2.focus.current = Some(model2.carousel[1].focus_id);
                bp2.focus.begin(ui, None, false);
                draw_inner_calibrated(
                    &mut bp2,
                    ui,
                    HomeDrawInput {
                        view,
                        top: view.top(),
                        scale: 1.95,
                        now: 1.0,
                        lb: false,
                        rb: false,
                        start: false,
                        glyph_family: GlyphFamily::Xbox,
                        reduced_motion: true,
                        odin_recents: true,
                    },
                    &model2,
                    HomeBackdropStyle::Off,
                    Some(1.0),
                    None,
                    Some(css),
                    &[],
                    false,
                );
            },
        );
        textures.finish(&mut out2);
        let shapes2 = flatten_clipped_shapes(&out2.shapes);
        assert!(
            shapes2.iter().any(|s| matches!(s, Shape::Text(t)
                if t.galley.job.text == "Installed"
                    && (t.galley.job.sections[0].format.extra_letter_spacing - 0.5 * css).abs() < 0.05)),
            "calibrated status_label subtitle must apply 0.5 CSS tracking"
        );
        // 3. Focused calibrated portrait applies CSS contrast(0.95) neutral overlay (not featured additive lift),
        //    while calibrated lower-tab panes keep BasicHome's radial backplate mesh rather than flat #090D13.
        assert!(
            shapes2.iter().any(|s| matches!(s, Shape::Rect(r)
                if r.fill == Color32::from_rgba_unmultiplied(128, 128, 128, 13))),
            "calibrated focused portrait card must apply CSS brightness(1) contrast(0.95) lift"
        );
        assert!(
            !shapes.iter().any(|s| matches!(s, Shape::Rect(r) if r.fill == Color32::from_rgb(9, 13, 19))),
            "calibrated lower-tab pane must paint BasicHome radial gradient instead of flat #090D13"
        );
        assert!(
            shapes.iter().any(|s| matches!(s, Shape::Text(t)
                if t.galley.job.text == "103.6 MB"
                    && (t.galley.job.sections[0].format.font_id.size - 12.0 * css).abs() < 0.2)),
            "calibrated Recently updated subtitle must use 12 CSS px typography"
        );
    }

    #[test]
    fn w94_home_calibrated_friends_portrait_uses_tb0_chain_without_header_fallback() {
        use std::time::{Duration, Instant};

        let app_id: AppId = 984_716;
        let root = tempfile::tempdir().unwrap();
        let hash_dir = root.path().join(format!(
            "appcache/librarycache/{app_id}/0123456789abcdef0123456789abcdef01234567"
        ));
        std::fs::create_dir_all(&hash_dir).unwrap();
        let local_portrait = hash_dir.join("library_600x900.jpg");
        image::RgbImage::new(60, 90).save(&local_portrait).unwrap();
        // Stage a horizontal header alongside to ensure the vertical 2:3 slot never picks it.
        image::RgbImage::new(460, 215)
            .save(root.path().join(format!("appcache/librarycache/{app_id}/header.jpg")))
            .unwrap();
        let local_url = reqwest::Url::from_file_path(&local_portrait).unwrap().to_string();

        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0));
        let view = Rect::from_min_max(pos2(0.0, 57.0), pos2(1920.0, 1021.0));
        let css = home_calibrated_css_unit(screen, view, 1.95, 1.0, 100).expect("1.42x unit");
        let mut model = sample_home_model(HomeTab::Friends);
        model.friends = vec![HomeFriendCard {
            steam_id: 76561198000000099,
            name: "Alice".into(),
            status_text: "Playing Test Game".into(),
            game_app_id: Some(app_id),
            owns_game: true,
            avatar_hash: None,
            in_game: true,
        }];

        // 1. Local `<40-hex-hash>/library_600x900.jpg` resolves via `gap15::portrait_urls`.
        let lang = client::ipc::preferred_steam_ui_language()
            .unwrap_or_else(|| i18n::language().steam_name());
        let mut fixture = W24PortraitLoader::new(app_id, 2);
        fixture.portrait = art::capsule_for_locale(app_id, lang, false);
        fixture.local_portrait = Some(local_url.clone());
        let loader = Arc::new(fixture);
        let rt = tokio::runtime::Builder::new_current_thread().build().unwrap();
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        ctx.add_texture_loader(loader.clone());
        let mut bp = BigPicture::default();
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let mut out = ctx.run_ui(
                egui::RawInput { screen_rect: Some(screen), time: Some(1.0), ..Default::default() },
                |ui| {
                    ui.set_clip_rect(view);
                    bp.focus.begin(ui, None, false);
                    let _ = draw_friends_panel_calibrated(
                        &mut bp,
                        ui,
                        38.0 * css,
                        view.top() + 80.0 * css,
                        view.width() - 76.0 * css,
                        view,
                        &model,
                        css,
                        Some((root.path(), rt.handle(), 7)),
                    );
                },
            );
            textures.finish(&mut out);
            let calls = loader.calls.lock().unwrap();
            if !calls.is_empty() {
                assert!(
                    calls.iter().any(|u| u == &local_url || w::parse_sized(u).is_some_and(|(s, ..)| s == local_url)),
                    "expected local hashed portrait via gap15::portrait_urls, got {calls:?}"
                );
                assert!(
                    calls.iter().all(|u| !u.contains("/header")),
                    "2:3 friends cover must never request horizontal header art: {calls:?}"
                );
                break;
            }
            drop(calls);
            assert!(Instant::now() < deadline, "local hashed portrait lookup timed out");
            std::thread::sleep(Duration::from_millis(5));
        }

        // 2. Without a local root and with portrait returning HTTP 404, never fall back to horizontal `header`.
        let mut remote_fixture = W24PortraitLoader::new(app_id, 2);
        remote_fixture.portrait = art::capsule_for_locale(app_id, lang, false);
        let remote_loader = Arc::new(remote_fixture);
        let ctx2 = egui::Context::default();
        let mut textures2 = crate::test_textures::FrameTextures::default();
        ctx2.add_texture_loader(remote_loader.clone());
        let mut bp2 = BigPicture::default();
        let mut out2 = ctx2.run_ui(
            egui::RawInput { screen_rect: Some(screen), time: Some(1.0), ..Default::default() },
            |ui| {
                ui.set_clip_rect(view);
                bp2.focus.begin(ui, None, false);
                let _ = draw_friends_panel_calibrated(
                    &mut bp2,
                    ui,
                    38.0 * css,
                    view.top() + 80.0 * css,
                    view.width() - 76.0 * css,
                    view,
                    &model,
                    css,
                    None,
                );
            },
        );
        textures2.finish(&mut out2);
        let calls2 = remote_loader.calls.lock().unwrap();
        assert!(!calls2.is_empty(), "expected remote portrait request");
        assert!(
            calls2.iter().all(|u| !u.contains("/header")),
            "2:3 friends cover must never fall back to horizontal header art on 404: {calls2:?}"
        );
    }

    #[test]
    fn home_carousel_prefetch_uses_current_destination_when_rapidly_retargeted() {
        let view = Rect::from_min_size(Pos2::ZERO, vec2(830.0, 600.0));
        let count = 30;
        let start = compute_home_carousel_layout(view, view.top(), count, 0.0, 1.0);
        let end = start.content_width - start.strip_rect.width();
        let mut rightward = home_carousel_prefetch_indices(count, Some(0));
        append_incoming_home_carousel_indices(&mut rightward, &start, start.strip_rect, -end);
        let rightward_incoming = &rightward[5..];
        assert!(!rightward_incoming.is_empty() && rightward_incoming.len() <= 5);
        assert!(rightward_incoming.iter().all(|&i| {
            let card = start.cards[i];
            !card.is_go_to_library
                && card.rect.translate(vec2(-end, 0.0)).intersect(start.strip_rect).is_positive()
                && !card.rect.intersect(start.strip_rect).is_positive()
        }));

        // Start to the left again before the scroll reaches its old target.
        // Sample the still-moving rail, but warm only the new target window.
        let sampled_x = end * 0.92;
        let new_target = end * 0.5;
        let sampled = compute_home_carousel_layout(view, view.top(), count, sampled_x, 1.0);
        let mut reversed = home_carousel_prefetch_indices(count, Some(count));
        assert_eq!(reversed, vec![0, 1, 2, 3, 4, count - 2, count - 1]);
        let before = reversed.len();
        append_incoming_home_carousel_indices(
            &mut reversed, &sampled, sampled.strip_rect, sampled_x - new_target,
        );
        let incoming = &reversed[before..];
        assert!(!incoming.is_empty() && incoming.len() <= 5);
        assert!(incoming.windows(2).all(|pair| pair[0] > pair[1]));
        assert!(incoming.iter().all(|&i| {
            !rightward_incoming.contains(&i)
                && sampled.cards[i].rect.translate(vec2(sampled_x - new_target, 0.0))
                    .intersect(sampled.strip_rect).is_positive()
        }));
        assert!(!reversed.contains(&count));
        let original = reversed.clone();
        append_incoming_home_carousel_indices(&mut reversed, &sampled, sampled.strip_rect, 0.0);
        assert_eq!(reversed, original);
    }

    #[test]
    fn re8_home_carousel_prefetches_both_header_and_portrait_for_slots_0_to_4_and_focused_pm_2() {
        use std::sync::{Arc, Mutex};
        use egui::load::{LoadError, SizeHint, SizedTexture, TextureLoadResult, TextureLoader, TexturePoll};

        // 1. Verify exact index selection helper for slots 0..=4 and focused ± 2.
        assert_eq!(home_carousel_prefetch_indices(0, None), Vec::<usize>::new());
        assert_eq!(home_carousel_prefetch_indices(3, Some(1)), vec![0, 1, 2]);
        assert_eq!(home_carousel_prefetch_indices(10, Some(0)), vec![0, 1, 2, 3, 4]);
        assert_eq!(home_carousel_prefetch_indices(10, Some(5)), vec![0, 1, 2, 3, 4, 5, 6, 7]);
        assert_eq!(home_carousel_prefetch_indices(10, Some(7)), vec![0, 1, 2, 3, 4, 5, 6, 7, 8, 9]);

        // 2. Full Home draw_inner under SteamGameMode prefetches BOTH Header (at featured slot 0 size)
        //    and Portrait (at portrait slot size) for slots 0..=4 and focused ± 2, and slot-0 <-> slot-1
        //    swap hits resident textures immediately with 0 title flash!
        struct DualAspectPrefetchLoader {
            calls: Mutex<Vec<String>>,
        }
        impl TextureLoader for DualAspectPrefetchLoader {
            fn id(&self) -> &str { "re8-home-dual-aspect-prefetch-test" }
            fn load(&self, _: &egui::Context, uri: &str, _: egui::TextureOptions, _: SizeHint) -> TextureLoadResult {
                self.calls.lock().unwrap().push(uri.to_owned());
                let Some((base, cover, ..)) = w::parse_sized(uri) else {
                    return Err(LoadError::NotSupported);
                };
                if !cover {
                    return Err(LoadError::NotSupported);
                }
                if base.contains("/header.jpg") {
                    Ok(TexturePoll::Ready {
                        texture: SizedTexture::new(egui::TextureId::User(801), vec2(460.0, 215.0)),
                    })
                } else if base.contains("/library_600x900.jpg") {
                    Ok(TexturePoll::Ready {
                        texture: SizedTexture::new(egui::TextureId::User(802), vec2(600.0, 900.0)),
                    })
                } else {
                    Err(LoadError::NotSupported)
                }
            }
            fn forget(&self, _: &str) {}
            fn forget_all(&self) {}
            fn byte_size(&self) -> usize { 0 }
        }

        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0));
        let view = Rect::from_min_max(pos2(0.0, 57.0), pos2(1920.0, 1021.0));
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        ctx.data_mut(|d| {
            d.insert_temp(
                Id::unique("aurora_active_skin"),
                crate::bigpicture::steam_skin_switch::ActiveSkin::SteamGameMode,
            );
        });
        let loader = Arc::new(DualAspectPrefetchLoader { calls: Mutex::new(Vec::new()) });
        ctx.add_texture_loader(loader.clone());

        let mut model = sample_home_model(HomeTab::WhatsNew);
        model.carousel = (0..10)
            .map(|i| {
                let app_id = 985_000 + i as AppId;
                HomeCarouselCard {
                    app_id,
                    focus_id: Id::unique(("re8-home-prefetch", app_id)),
                    title: format!("Prefetch Game {i}"),
                    status_label: String::new(),
                    action: Some(crate::builtin::library::MainAction::Play),
                    recent_minutes: Some(60),
                    installed: true,
                    running: false,
                    soundtrack: false,
                    options_available: true,
                    friends_playing: 0,
                }
            })
            .collect();

        let mut bp = BigPicture::default();
        bp.focus.current = Some(model.carousel[7].focus_id);
        let mut out = ctx.run_ui(
            egui::RawInput { screen_rect: Some(screen), time: Some(1.0), ..Default::default() },
            |ui| {
                ui.set_clip_rect(view);
                bp.focus.begin(ui, None, false);
                let _ = draw_inner(
                    &mut bp,
                    ui,
                    HomeDrawInput {
                        view,
                        top: view.top(),
                        scale: 1.42,
                        now: 1.0,
                        lb: false,
                        rb: false,
                        start: false,
                        glyph_family: GlyphFamily::SteamDeck,
                        reduced_motion: true,
                        odin_recents: true,
                    },
                    &model,
                );
            },
        );
        textures.finish(&mut out);

        let calls_frame1: Vec<String> = loader.calls.lock().unwrap().clone();
        let expected_layout = compute_home_carousel_layout(view, view.top(), model.carousel.len(), 0.0, 1.42);
        let featured_size = expected_layout.cards[0].rect.size();
        let portrait_size = expected_layout.cards[1].rect.size();

        // Every index in 0..=4 AND focused(7) ± 2 (= 5..=9) must have BOTH Header and Portrait prefetched
        // at the exact featured_size / portrait_size `#sir-fit=` buckets!
        for idx in [0usize, 1, 2, 3, 4, 5, 6, 7, 8, 9] {
            let app = model.carousel[idx].app_id;
            let expected_header = w::sized_url(&art::header_for_locale(app, "english", true), featured_size, true);
            let expected_portrait = w::sized_url(&art::capsule_for_locale(app, "english", true), portrait_size, true);
            let h_suffix = expected_header.split_once("#sir-fit=").unwrap().1;
            let p_suffix = expected_portrait.split_once("#sir-fit=").unwrap().1;
            assert!(
                calls_frame1.iter().any(|u| u.contains(&format!("/{app}/header.jpg")) && u.ends_with(h_suffix)),
                "slot {idx} (app {app}) missing Header prefetch at featured size ({h_suffix}): {calls_frame1:?}"
            );
            assert!(
                calls_frame1.iter().any(|u| u.contains(&format!("/{app}/library_600x900.jpg")) && u.ends_with(p_suffix)),
                "slot {idx} (app {app}) missing Portrait prefetch at portrait size ({p_suffix}): {calls_frame1:?}"
            );
        }

        // Frame 2: Swap slot 0 <-> slot 1 (simulating launching slot 1 so it promotes to featured wide slot 0
        // and former slot 0 demotes to portrait slot 1). Verify BOTH cards paint immediately with 0 title flash
        // and reuse the exact prefetched `#sir-fit=` URIs!
        model.carousel.swap(0, 1);
        bp.focus.current = Some(model.carousel[0].focus_id);
        loader.calls.lock().unwrap().clear();
        let mut out2 = ctx.run_ui(
            egui::RawInput { screen_rect: Some(screen), time: Some(2.0), ..Default::default() },
            |ui| {
                ui.set_clip_rect(view);
                bp.focus.begin(ui, None, false);
                let _ = draw_inner(
                    &mut bp,
                    ui,
                    HomeDrawInput {
                        view,
                        top: view.top(),
                        scale: 1.42,
                        now: 2.0,
                        lb: false,
                        rb: false,
                        start: false,
                        glyph_family: GlyphFamily::SteamDeck,
                        reduced_motion: true,
                        odin_recents: true,
                    },
                    &model,
                );
            },
        );
        textures.finish(&mut out2);

        let calls_frame2: Vec<String> = loader.calls.lock().unwrap().clone();
        let promoted_app = model.carousel[0].app_id;
        let demoted_app = model.carousel[1].app_id;
        let promoted_header_uri = calls_frame2
            .iter()
            .find(|u| u.contains(&format!("/{promoted_app}/header.jpg")))
            .expect("promoted slot 0 header uri");
        let demoted_portrait_uri = calls_frame2
            .iter()
            .find(|u| u.contains(&format!("/{demoted_app}/library_600x900.jpg")))
            .expect("demoted slot 1 portrait uri");
        assert!(
            calls_frame1.contains(promoted_header_uri),
            "promoted slot 0 header URI must match frame-1 prefetched URI: {promoted_header_uri}"
        );
        assert!(
            calls_frame1.contains(demoted_portrait_uri),
            "demoted slot 1 portrait URI must match frame-1 prefetched URI: {demoted_portrait_uri}"
        );
        let shapes2 = flatten_clipped_shapes(&out2.shapes);
        assert!(shapes2.iter().any(|s| match s {
            Shape::Mesh(m) => m.texture_id == egui::TextureId::User(801),
            Shape::Rect(r) => r.brush.as_ref().is_some_and(|b| b.fill_texture_id == egui::TextureId::User(801)),
            _ => false,
        }));
        assert!(shapes2.iter().any(|s| match s {
            Shape::Mesh(m) => m.texture_id == egui::TextureId::User(802),
            Shape::Rect(r) => r.brush.as_ref().is_some_and(|b| b.fill_texture_id == egui::TextureId::User(802)),
            _ => false,
        }));
    }
}


#[cfg(test)]
#[test]
fn steam_home_friends_groups_full_roster_by_real_app_and_keep_stable_focus() {
    let make = |steam_id, game_app_id, owns_game| HomeFriendCard {
        steam_id, name: format!("Fixture {steam_id}"), status_text: "Fixture title".into(),
        game_app_id, owns_game, avatar_hash: None, in_game: true,
    };
    let mut cards = (100..121).map(|id| make(id, Some(25), true)).collect::<Vec<_>>();
    cards.push(make(121, Some(26), false));
    cards.push(make(122, None, false));
    cards.push(make(123, Some(0), false));
    let groups = home_playing_groups(&cards);
    assert_eq!(groups.iter().map(|group| group.count).collect::<Vec<_>>(), vec![21, 1, 1, 1]);
    assert_eq!(groups[0].avatars.iter().flatten().map(|card| card.steam_id).collect::<Vec<_>>(), vec![100, 101, 102, 103]);
    assert_ne!(home_playing_member_id(25, 100), home_playing_member_id(25, 101));
    assert_ne!(home_playing_member_id(25, 100), home_playing_member_id(26, 100));
    assert_eq!(home_friend_game_action(groups[0].first), HomeAction::OpenGame(25));
    assert_eq!(home_friend_game_action(groups[1].first), HomeAction::OpenStoreApp(26));
    assert_eq!(home_friend_game_action(groups[2].first), HomeAction::OpenFriend(122));
    assert_eq!(home_friend_game_action(groups[3].first), HomeAction::OpenFriend(123));
    assert_ne!(home_friend_row_id(groups[2].first), home_friend_row_id(groups[3].first));
    let source = home_friend_row_id(groups[0].first);
    drop(groups);
    cards.remove(0);
    assert_eq!(home_friend_row_id(home_playing_groups(&cards)[0].first), source);
    let favorite = HomeFriendFavorite { card: cards[0].clone(), online: false };
    assert_ne!(favorite.id(), source);
}
