//! Bounded, cache-only game artwork. No credentials, user screenshots,
//! network fallback, audio, power operation, or UI input belongs here.
use egui::{Color32, Context, Rect, TextureOptions, Vec2, load::{SizeHint, SizedTexture, TexturePoll}, pos2};
use model::AppId;
use std::time::{Duration, Instant};

pub(super) const HOLD: Duration = Duration::from_secs(25);
const FADE: Duration = Duration::from_millis(300);
const PROBE_STEP: Duration = Duration::from_millis(400);
const PROBE_TIMEOUT: Duration = Duration::from_millis(1600);
const PROBE_BUDGET: Duration = Duration::from_secs(6);
const AUTO_PROBE_BACKOFF: Duration = Duration::from_secs(1);

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Candidate {
    pub app: AppId,
    pub uri: String,
    source: String,
}

impl Candidate {
    fn same_art(&self, other: &Self) -> bool {
        self.app == other.app && self.source == other.source
    }

    fn updates(&self, current: &Self) -> bool {
        self.app != current.app || (self.same_art(current) && self.uri != current.uri)
    }
}

/// The saver uses the same current-account personal history categories as
/// the library. Only timestamps, not titles, are needed for this projection.
/// Merge duplicates by latest valid personal time, then stable ID on a tie.
/// Filter actual current authorization/availability before taking eight.
pub(super) fn recent_game_ids(
    enabled: bool,
    account: impl IntoIterator<Item=(AppId, Option<u64>)>,
    personal_local: impl IntoIterator<Item=(AppId, Option<u64>)>,
    now: Option<u64>,
    eligible: impl Fn(AppId) -> bool,
) -> Vec<AppId> {
    if !enabled || now.is_none() { return Vec::new(); }
    let mut dates = std::collections::BTreeMap::<AppId,u64>::new();
    for (id,date) in account.into_iter().chain(personal_local) {
        if id==0 || id>=0x8000_0000 { continue; }
        if let Some(date)=local::valid_personal_last_played(date,now) {
            dates.entry(id).and_modify(|old| *old=(*old).max(date)).or_insert(date);
        }
    }
    let mut ordered:Vec<_> = dates.into_iter().filter(|(id,_)| eligible(*id)).collect();
    ordered.sort_unstable_by(|(id_a,time_a),(id_b,time_b)| time_b.cmp(time_a).then_with(|| id_a.cmp(id_b)));
    ordered.into_iter().take(8).map(|(id,_)| id).collect()
}

// Only a URI produced by the existing library artwork model is admitted.
// The outer prefix is the production ImageCache's explicit no-network mode.
pub(super) fn candidate(app: AppId, source: &str, pixels: Vec2) -> Option<Candidate> {
    if app == 0 || app >= 0x8000_0000 || !source.starts_with("https://")
        || !pixels.x.is_finite() || !pixels.y.is_finite() || pixels.x <= 0.0 || pixels.y <= 0.0
    { return None; }
    let size = egui::vec2(pixels.x.clamp(1.0, 2048.0), pixels.y.clamp(1.0, 1536.0));
    Some(Candidate { app, source: source.to_owned(), uri: format!("{}{}",
        crate::image_cache::CACHED_ART_PREFIX, ui::widgets::sized_url(source, size, false)) })
}

#[derive(Clone)]
struct Art {
    candidate: Candidate,
    texture: SizedTexture,
}

impl Art {
    fn retained(&self, ctx: &Context) -> bool {
        crate::image_cache::retain_linear_still_for_pass(ctx, &self.candidate.uri, self.texture.id)
    }
}

#[derive(Clone)]
pub(super) struct Slideshow {
    sources: Vec<Candidate>,
    cursor: usize,
    current: Option<Art>,
    outgoing: Option<Art>,
    changed_at: Instant,
    switch_at: Instant,
    probe_started: Option<Instant>,
    probe_due: Instant,
    round_at: Option<Instant>,
    attempted: usize,
    exhausted: bool,
}

impl Slideshow {
    pub fn new(sources: Vec<Candidate>, now: Instant) -> Self {
        Self { sources, cursor: 0, current: None, outgoing: None,
            changed_at: now, switch_at: now, probe_started: None, probe_due: now,
            round_at: None, attempted: 0, exhausted: false }
    }
    pub(super) fn retire_art(&mut self, now: Instant) {
        // Revoke any retained pixels and drop the old bounded probe cursor.
        // The shared cache itself is not part of this visit's authority.
        *self = Self::new(Vec::new(), now);
    }

    pub(super) fn needs_variant_output_proof(&self, next: &[Candidate]) -> bool {
        self.current.iter().chain(self.outgoing.iter()).any(|art| {
            !next.contains(&art.candidate)
                && next.iter().any(|choice| choice.same_art(&art.candidate))
        })
    }

    pub(super) fn reconcile_sources(&mut self, next: Vec<Candidate>, now: Instant, output_proven: bool) {
        let allowed = |art: &Art| next.contains(&art.candidate)
            || (output_proven && next.iter().any(|choice| choice.same_art(&art.candidate)));
        let retire_current = self.current.as_ref().is_some_and(|art| !allowed(art));
        let retire_outgoing = self.outgoing.as_ref().is_some_and(|art| !allowed(art));
        if retire_outgoing {
            self.outgoing = None;
        }
        if retire_current {
            self.recover_frame(now);
        }
        // Re-evaluate authority even on identical next variants: the live
        // output proof can disappear while a previous bucket is retained.
        if self.sources == next && !retire_current { return; }
        self.sources = next;
        self.reanchor(now);
        self.reset_round(now);
    }

    // Rebase by artwork identity rather than replaying the head after a reorder.
    // Live output-variant changes retain the existing immediate replacement.
    fn reanchor(&mut self, now: Instant) {
        self.cursor = 0;
        if let Some(art) = &self.current {
            if let Some(index) = self.sources.iter().position(|choice|
                choice.same_art(&art.candidate) && *choice != art.candidate)
            {
                self.cursor = index;
                self.switch_at = now;
            } else if let Some(index) = self.sources.iter().position(|choice| *choice == art.candidate) {
                self.cursor = (index + 1) % self.sources.len();
            }
        }
    }

    fn recover_frame(&mut self, now: Instant) {
        // Only a frame still belonging to the live transition can fall back
        // to full opacity. The caller checks authorization or cache residency;
        // tick and paint both recheck residency before the frame can draw.
        self.current = self.outgoing.take()
            .filter(|_| now.saturating_duration_since(self.changed_at) < FADE);
        self.switch_at = if self.current.is_some() { now + HOLD } else { now };
    }

    pub fn has_art(&self) -> bool { self.current.is_some() }
    pub fn exhausted_without_art(&self) -> bool { self.exhausted && !self.has_art() }

    fn advance(&mut self, now: Instant) {
        if !self.sources.is_empty() { self.cursor = (self.cursor + 1) % self.sources.len(); }
        self.attempted += 1;
        self.probe_started = None;
        self.probe_due = now + PROBE_STEP;
    }
    fn reset_round(&mut self, now: Instant) {
        self.attempted = 0;
        self.round_at = None;
        self.probe_started = None;
        self.probe_due = now;
        self.exhausted = false;
    }

    // Repaint deadlines are not attempts. After a delayed repaint, start the
    // budget when a round can actually probe, not at the previous hold's end.
    fn round_has_budget(&mut self, now: Instant) -> bool {
        self.attempted < self.sources.len()
            && now.saturating_duration_since(*self.round_at.get_or_insert(now)) < PROBE_BUDGET
    }

    fn candidate_can_wait(&mut self, now: Instant) -> bool {
        now.saturating_duration_since(*self.probe_started.get_or_insert(now)) < PROBE_TIMEOUT
    }

    pub fn tick(&mut self, ctx: &Context, now: Instant, reduced: bool, automatic: bool) {
        self.tick_with(ctx, now, reduced, automatic, |uri| {
            ctx.try_load_texture(uri, TextureOptions::LINEAR, SizeHint::default()).ok()
        });
    }

    fn tick_with(&mut self, ctx: &Context, now: Instant, reduced: bool, automatic: bool,
        try_load: impl FnOnce(&str) -> Option<TexturePoll>,
    ) {
        if now.saturating_duration_since(self.changed_at) >= FADE
            || self.outgoing.as_ref().is_some_and(|a| !a.retained(ctx))
        { self.outgoing = None; }
        // Do not pin an evicted texture or blindly repaint its stale ID.
        if self.current.as_ref().is_some_and(|a| !a.retained(ctx)) {
            self.recover_frame(now);
            if self.has_art() { self.reanchor(now); }
            self.reset_round(now);
        }
        if reduced { self.outgoing = None; }
        if let Some(current) = &self.current {
            // A singleton can finish its fade but needs neither a rotation
            // deadline nor a probe. Live source/safety checks still run above us.
            if self.outgoing.is_some() { ctx.request_repaint_after(Duration::from_millis(33)); }
            if !self.sources.iter().any(|choice| choice.updates(&current.candidate)) {
                return;
            }
            if now < self.switch_at {
                ctx.request_repaint_after(self.switch_at.saturating_duration_since(now));
                return;
            }
        }
        if self.exhausted {
            if self.current.is_none() { return; }
            self.reset_round(now);
        }
        if now < self.probe_due {
            ctx.request_repaint_after(self.probe_due.saturating_duration_since(now));
            return;
        }
        if self.sources.is_empty() { self.exhausted = true; return; }
        if !self.round_has_budget(now) {
            if automatic && !self.has_art() && self.attempted < self.sources.len() {
                // Yield before continuing the same authorized round. Keep
                // both the visited count and a pending candidate's timeout.
                self.round_at = None;
                self.probe_due = now + AUTO_PROBE_BACKOFF;
                ctx.request_repaint_after(AUTO_PROBE_BACKOFF);
                return;
            }
            self.exhausted = true;
            if self.has_art() {
                self.switch_at = now + HOLD;
                ctx.request_repaint_after(HOLD);
            }
            return;
        }
        let choice = self.sources[self.cursor].clone();
        let replacement = self.current.as_ref().is_some_and(|art|
            art.candidate.same_art(&choice) && art.candidate.uri != choice.uri);
        if self.current.as_ref().is_some_and(|art| !choice.updates(&art.candidate)) {
            self.advance(now);
            ctx.request_repaint_after(PROBE_STEP);
            return;
        }
        match try_load(&choice.uri) {
            Some(TexturePoll::Ready { texture }) if texture.size.x.is_finite()
                && texture.size.y.is_finite() && texture.size.x > 0.0 && texture.size.y > 0.0
                && crate::image_cache::retain_linear_still_for_pass(ctx, &choice.uri, texture.id) =>
            {
                let old = self.current.replace(Art { candidate: choice, texture });
                self.outgoing = if reduced || replacement { None } else { old };
                self.changed_at = now;
                self.switch_at = now + HOLD;
                self.advance(now);
                self.reset_round(now + HOLD);
                ctx.request_repaint_after(if self.outgoing.is_some() { Duration::from_millis(33) } else { HOLD });
            }
            Some(TexturePoll::Pending { .. }) if self.candidate_can_wait(now) => {
                self.probe_due = now + PROBE_STEP;
                ctx.request_repaint_after(PROBE_STEP);
            }
            _ => { self.advance(now); ctx.request_repaint_after(PROBE_STEP); }
        }
    }

    pub fn paint(&self, ui: &egui::Ui, rect: Rect, now: Instant, reduced: bool) -> bool {
        if !rect.is_positive() || !rect.is_finite() { return false; }
        let Some(current) = self.current.as_ref().filter(|a| a.retained(ui.ctx())) else { return false; };
        let Some(uv) = cover_uv(rect.size(), current.texture.size) else { return false; };
        let Some(visible) = paint_clip(rect, ui.clip_rect()) else { return false; };
        let painter = ui.painter().with_clip_rect(visible);
        if let Some(old) = self.outgoing.as_ref().filter(|a| !reduced && a.retained(ui.ctx())) {
            if let Some(previous_uv) = cover_uv(rect.size(), old.texture.size) {
                painter.image(old.texture.id, rect, previous_uv, Color32::WHITE);
                let alpha = (now.saturating_duration_since(self.changed_at).as_secs_f32() / FADE.as_secs_f32()).clamp(0.0, 1.0);
                painter.image(current.texture.id, rect, uv, Color32::from_white_alpha((255.0 * alpha).round() as u8));
                return true;
            }
        }
        painter.image(current.texture.id, rect, uv, Color32::WHITE);
        true
    }
}

// Pure cursor is keyed by the opaque screenshot identity, not AppID.
// A same-app pair therefore really rotates. While source is being
// revalidated the cursor may survive, but no texture/pixels may survive.
#[derive(Clone, Copy)]
struct ShotCursor<I> {
    selected:Option<I>, due:Option<Instant>,
}
impl<I:Copy+Eq> Default for ShotCursor<I>{
    fn default()->Self{Self{selected:None,due:None}}
}
impl<I:Copy+Eq> ShotCursor<I>{
    fn select(&mut self,ids:&[I],now:Instant)->Option<I>{
        if ids.is_empty(){self.selected=None;self.due=None;return None;}
        let old=self.selected.and_then(|id|ids.iter().position(|i|*i==id));
        let index=match old{
            Some(index) if self.due.is_some_and(|at|now>=at)=>(index+1)%ids.len(),
            Some(index)=>index,
            None=>0,
        };
        let next=ids[index];
        if self.selected!=Some(next)||self.due.is_none_or(|at|now>=at){
            self.due=Some(now+HOLD);
        }
        self.selected=Some(next);Some(next)
    }
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum ShotDraw { Unavailable, Ready, Drawn }

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
#[derive(Default)]
pub(super) struct ShotSlides {
    cursor: ShotCursor<super::super::screens::media::saver_shots::ShotId>,
    // Native visit-owned texture only; no global URI/thumbnail cache.
    current: Option<(super::super::screens::media::saver_shots::ShotId, egui::TextureHandle)>,
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
impl ShotSlides {
    pub(super) fn clear_pixels(&mut self) { self.current = None; }

    pub(super) fn reset(&mut self) {
        self.clear_pixels();
        self.cursor = ShotCursor::default();
    }

    pub(super) fn update_and_paint(
        &mut self, ui: &egui::Ui, rect: Rect, now: Instant,
        images: &[super::super::screens::media::saver_shots::SaverShot], paint: bool,
    ) -> ShotDraw {
        // Validate the full list before accepting a non-painting pass. A
        // discarded pass never publishes pixels or advances the cursor.
        if images.is_empty() || images.len() > 20
            || images.iter().enumerate().any(|(i, image)| {
                let [w, h] = image.pixels.size;
                w == 0 || h == 0 || w > 960 || h > 540
                    || w.checked_mul(h) != Some(image.pixels.pixels.len())
                    || images[..i].iter().any(|older| older.id == image.id)
            })
        {
            self.reset();
            return ShotDraw::Unavailable;
        }
        if !paint {
            self.clear_pixels();
            return ShotDraw::Ready;
        }
        let Some(visible) = paint_clip(rect, ui.clip_rect()) else {
            self.clear_pixels();
            return ShotDraw::Unavailable;
        };
        let ids: Vec<_> = images.iter().map(|image| image.id).collect();
        let mut next = self.cursor;
        let Some(image) = next.select(&ids, now)
            .and_then(|id| images.iter().find(|item| item.id == id))
        else {
            self.reset();
            return ShotDraw::Unavailable;
        };
        let [w, h] = image.pixels.size;
        let Some(uv) = cover_uv(rect.size(), egui::vec2(w as f32, h as f32)) else {
            self.clear_pixels();
            return ShotDraw::Unavailable;
        };

        if self.current.as_ref().is_none_or(|(key, _)| *key != image.id) {
            self.current = Some((image.id, ui.ctx().load_texture(
                "saver-owned-shot-visit", image.pixels.clone(), TextureOptions::LINEAR,
            )));
        }
        let Some((_, texture)) = &self.current else { return ShotDraw::Unavailable; };
        ui.painter().with_clip_rect(visible).image(texture.id(), rect, uv, Color32::WHITE);
        self.cursor = next;
        // A singleton needs no animation timer. Authorization polling is
        // owned by the enclosing saver; a live list change can rearm rotation.
        if let (2.., Some(due)) = (images.len(), self.cursor.due) {
            ui.ctx().request_repaint_after(due.saturating_duration_since(now));
        }
        ShotDraw::Drawn
    }
}

#[cfg(all(test, target_os = "linux", target_arch = "aarch64"))]
#[test]
fn w52_saver_owned_same_app_frames_use_visit_textures_only_until_revoked() {
    use super::super::screens::media::saver_shots::{SaverShot, ShotId};
    let ctx = Context::default();
    let mut textures = crate::test_textures::FrameTextures::default();
    let rect = Rect::from_min_size(pos2(0.0, 0.0), egui::vec2(200.0, 100.0));
    let images = [SaverShot { id: ShotId::synthetic(1), app: 42,
        pixels: egui::ColorImage::filled([2, 2], Color32::RED) },
        SaverShot { id: ShotId::synthetic(2), app: 42,
        pixels: egui::ColorImage::filled([2, 2], Color32::BLUE) }];
    let now = Instant::now();
    let mut slides = ShotSlides::default();
    let mut outcome = ShotDraw::Unavailable;
    let mut first = ctx.run_ui(egui::RawInput { screen_rect: Some(rect), ..Default::default() }, |ui| {
        outcome = slides.update_and_paint(ui, rect, now, &images, true);
    });
    textures.finish(&mut first);
    assert_eq!(outcome, ShotDraw::Drawn);
    assert!(slides.current.as_ref().is_some_and(|(id, _)| *id == images[0].id));
    let mut next = ctx.run_ui(egui::RawInput { screen_rect: Some(rect), ..Default::default() }, |ui| {
        outcome = slides.update_and_paint(ui, rect, now + HOLD, &images, true);
    });
    textures.finish(&mut next);
    assert_eq!(outcome, ShotDraw::Drawn);
    assert!(slides.current.as_ref().is_some_and(|(id, _)| *id == images[1].id));
    slides.clear_pixels();
    assert!(slides.current.is_none());
    let mut pending = ctx.run_ui(egui::RawInput { screen_rect: Some(rect), ..Default::default() }, |ui| {
        outcome = slides.update_and_paint(ui, rect, now + HOLD, &images, false);
    });
    textures.finish(&mut pending);
    assert_eq!(outcome, ShotDraw::Ready);
    assert!(slides.current.is_none());
}

#[cfg(all(test, target_os = "linux", target_arch = "aarch64"))]
#[test]
fn w53_saver_shot_loss_restarts_and_nondraw_passes_do_not_skip() {
    use super::super::screens::media::saver_shots::{SaverShot, ShotId};
    let ctx = Context::default();
    let mut textures = crate::test_textures::FrameTextures::default();
    let mut slides = ShotSlides::default();
    let rect = Rect::from_min_size(pos2(0.0, 0.0), egui::vec2(200.0, 100.0));
    let images = [
        SaverShot { id: ShotId::synthetic(1), app: 42, pixels: egui::ColorImage::filled([2, 2], Color32::RED) },
        SaverShot { id: ShotId::synthetic(2), app: 42, pixels: egui::ColorImage::filled([2, 2], Color32::BLUE) },
    ];
    let duplicate = [
        SaverShot { id: images[0].id, app: 42, pixels: egui::ColorImage::filled([2, 2], Color32::RED) },
        SaverShot { id: images[0].id, app: 42, pixels: egui::ColorImage::filled([2, 2], Color32::BLUE) },
    ];
    let oversized = [SaverShot { id: ShotId::synthetic(3), app: 42,
        pixels: egui::ColorImage::filled([961, 1], Color32::GREEN) }];
    let now = Instant::now();
    let frame = |textures: &mut crate::test_textures::FrameTextures, slides: &mut ShotSlides,
                 at, shots: &[SaverShot], paint, clipped, expected_tint: Option<Color32>| {
        let mut outcome = ShotDraw::Unavailable;
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(rect), ..Default::default() }, |ui| {
            if clipped { ui.set_clip_rect(rect.translate(egui::vec2(400.0, 0.0))); }
            outcome = slides.update_and_paint(ui, rect, at, shots, paint);
        });
        let id = slides.current.as_ref().map(|(_, handle)| handle.id());
        textures.with_frame(&mut out, |frame, output| {
            if let Some(tint) = expected_tint {
                let id = id.expect("drawn shot has a resident texture");
                assert_eq!(frame.image(id).expect("uploaded shot").pixels, vec![tint; 4]);
                assert!(ctx.tessellate(output.shapes.clone(), output.pixels_per_point).iter()
                    .any(|p| matches!(&p.primitive, egui::epaint::Primitive::Mesh(mesh)
                        if mesh.texture_id == id && !mesh.indices.is_empty())));
            } else {
                assert!(id.is_none());
            }
        });
        (outcome, id)
    };
    let (drawn, first) = frame(&mut textures, &mut slides, now, &images, true, false, Some(Color32::RED));
    assert_eq!(drawn, ShotDraw::Drawn);
    let first = first.unwrap();
    let at = now + HOLD;
    assert_eq!(frame(&mut textures, &mut slides, at, &images, true, true, None).0, ShotDraw::Unavailable);
    assert!(textures.image(first).is_none());
    assert!(slides.cursor.selected == Some(images[0].id), "the first shot must stay selected until a visible draw");
    assert_eq!(slides.cursor.due, Some(at));
    assert_eq!(frame(&mut textures, &mut slides, at, &images, false, false, None).0, ShotDraw::Ready);
    assert!(slides.cursor.selected == Some(images[0].id), "the first shot must stay selected until a visible draw");
    assert_eq!(frame(&mut textures, &mut slides, at, &images, true, false, Some(Color32::BLUE)).0, ShotDraw::Drawn);
    for invalid in [&[][..], &duplicate[..], &oversized[..]] {
        assert_eq!(frame(&mut textures, &mut slides, at, invalid, false, false, None).0, ShotDraw::Unavailable);
        assert!(slides.cursor.selected.is_none() && slides.cursor.due.is_none());
        assert_eq!(frame(&mut textures, &mut slides, at + HOLD, &images, true, false, Some(Color32::RED)).0, ShotDraw::Drawn);
    }
    let (drawn, blue) = frame(&mut textures, &mut slides, at + HOLD + HOLD, &images, true, false, Some(Color32::BLUE));
    assert_eq!(drawn, ShotDraw::Drawn);
    let blue = blue.unwrap();
    slides.reset(); // the Empty/Unavailable/unauthorized poll transition
    let (drawn, red) = frame(&mut textures, &mut slides, at + HOLD + HOLD, &images, true, false, Some(Color32::RED));
    assert_eq!(drawn, ShotDraw::Drawn);
    assert!(textures.image(blue).is_none());
    slides.reset();
    assert_eq!(frame(&mut textures, &mut slides, at, &images, false, false, None).0, ShotDraw::Ready);
    assert!(textures.image(red.unwrap()).is_none());
}

#[cfg(all(test, target_os = "linux", target_arch = "aarch64"))]
#[test]
fn w53_m48v_saver_shot_rebuild_keeps_only_a_current_valid_texture() {
    use super::super::screens::media::saver_shots::{SaverShot, ShotId};
    use ShotDraw::{Drawn, Ready, Unavailable};
    let ctx = Context::default();
    let mut textures = crate::test_textures::FrameTextures::default();
    let mut slides = ShotSlides::default();
    let rect = Rect::from_min_size(pos2(0.0, 0.0), egui::vec2(200.0, 100.0));
    let now = Instant::now();
    let shot = |key, color| SaverShot {
        id: ShotId::synthetic(key),
        app: 42,
        pixels: egui::ColorImage::filled([2, 2], color),
    };
    let mut frame = |slides: &mut ShotSlides, at, shots: &[SaverShot], paint,
                     expected: ShotDraw, pixel: Option<Color32>, gone: Option<egui::TextureId>| {
        let mut outcome = Unavailable;
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(rect), ..Default::default() }, |ui| {
            outcome = slides.update_and_paint(ui, rect, at, shots, paint);
        });
        let id = slides.current.as_ref().map(|(_, tex)| tex.id());
        textures.with_frame(&mut out, |frame, output| {
            assert_eq!(outcome, expected, "only a complete valid list may draw");
            let nonempty = ctx.tessellate(output.shapes.clone(), output.pixels_per_point)
                .into_iter().filter_map(|p| match p.primitive {
                    egui::epaint::Primitive::Mesh(mesh) if !mesh.indices.is_empty() => Some(mesh.texture_id),
                    _ => None,
                }).collect::<Vec<_>>();
            if let Some(pixel) = pixel {
                let id = id.expect("drawn image has a visit texture");
                assert_eq!(frame.image(id).expect("resident synthetic pixels").pixels,
                    vec![pixel; 4], "the visible shot must follow current list identity");
                assert_eq!(nonempty, [id]);
            } else {
                assert!(id.is_none() && nonempty.is_empty(), "no visit texture or mesh for a denied frame");
                assert!(output.textures_delta.set.is_empty(), "denied frame must not upload an image");
            }
        });
        if let Some(gone) = gone {
            assert!(textures.image(gone).is_none(), "retired visit texture must be freed");
        }
        id
    };

    let original = [shot(1, Color32::RED), shot(2, Color32::BLUE)];
    let red = frame(&mut slides, now, &original, true, Drawn, Some(Color32::RED), None).unwrap();
    let reordered = [shot(2, Color32::BLUE), shot(1, Color32::RED), shot(3, Color32::GREEN)];
    let t = now + HOLD - Duration::from_millis(1);
    assert_eq!(frame(&mut slides, t, &reordered, true, Drawn, Some(Color32::RED), None), Some(red));
    assert_eq!(slides.cursor.due, Some(now + HOLD), "reorder must not restart the hold");
    let t = now + HOLD;
    let green = frame(&mut slides, t, &reordered, true, Drawn, Some(Color32::GREEN), Some(red)).unwrap();

    // Same app, but the shown item is absent from the rebuilt list.
    let rebuilt = [shot(4, Color32::YELLOW), shot(2, Color32::BLUE)];
    let yellow = frame(&mut slides, t, &rebuilt, true, Drawn, Some(Color32::YELLOW), Some(green)).unwrap();
    let mut truncated = shot(5, Color32::MAGENTA);
    truncated.pixels.pixels.pop();
    let malformed = [shot(4, Color32::YELLOW), truncated];
    assert!(frame(&mut slides, t, &malformed, true, Unavailable, None, Some(yellow)).is_none());
    assert!(slides.cursor.selected.is_none() && slides.cursor.due.is_none());

    let twenty = (10..30).map(|key| shot(key, Color32::BLUE)).collect::<Vec<_>>();
    assert!(frame(&mut slides, t, &twenty, false, Ready, None, None).is_none());
    assert!(slides.cursor.selected.is_none());
    let blue = frame(&mut slides, t, &twenty, true, Drawn, Some(Color32::BLUE), None).unwrap();
    let over_limit = (10..31).map(|key| shot(key, Color32::BLUE)).collect::<Vec<_>>();
    assert!(frame(&mut slides, t, &over_limit, true, Unavailable, None, Some(blue)).is_none());
    assert!(frame(&mut slides, t, &[], true, Unavailable, None, None).is_none());
    assert!(slides.cursor.selected.is_none() && slides.cursor.due.is_none());

    let current = [shot(6, Color32::WHITE)];
    let white = frame(&mut slides, t, &current, true, Drawn, Some(Color32::WHITE), None).unwrap();
    assert_eq!(slides.cursor.due, Some(t + HOLD));
    assert!(frame(&mut slides, t, &[], true, Unavailable, None, Some(white)).is_none());
}

#[test]
fn w52_saver_shot_cursor_rotates_distinct_same_app_identities_and_preserves_deadline(){
    let now=Instant::now();
    let mut cursor=ShotCursor::<u64>::default();
    assert_eq!(cursor.select(&[11,12],now),Some(11));
    assert_eq!(cursor.select(&[11,12],now+Duration::from_secs(15)),Some(11));
    assert_eq!(cursor.select(&[11,12],now+HOLD),Some(12));
    assert_eq!(cursor.select(&[11,12],now+HOLD+HOLD),Some(11));
    assert_eq!(cursor.select(&[12],now+HOLD+HOLD),Some(12));
}

pub(super) fn paint_clip(rect: Rect, clip: Rect) -> Option<Rect> {
    let visible = rect.intersect(clip);
    (visible.is_positive() && visible.is_finite()).then_some(visible)
}

#[test]
fn w52_saver_preview_requires_visible_paint_clip() {
    let rect = Rect::from_min_size(pos2(0.0, 0.0), Vec2::splat(100.0));
    let outside = Rect::from_min_size(pos2(100.0, 0.0), Vec2::splat(40.0));
    assert!(paint_clip(rect, outside).is_none());
    let inside = Rect::from_min_size(pos2(20.0, 30.0), Vec2::splat(40.0));
    assert_eq!(paint_clip(rect, inside), Some(inside));
    assert!(paint_clip(rect, Rect::from_min_size(pos2(0.0, 0.0), Vec2::ZERO)).is_none());
}

fn cover_uv(view: Vec2, source: Vec2) -> Option<Rect> {
    if !view.x.is_finite() || !view.y.is_finite() || !source.x.is_finite() || !source.y.is_finite()
        || view.x <= 0.0 || view.y <= 0.0 || source.x <= 0.0 || source.y <= 0.0 { return None; }
    let target = view.x / view.y;
    let original = source.x / source.y;
    if !target.is_finite() || !original.is_finite() { return None; }
    let (x, y) = if original >= target { (target / original, 1.0) } else { (1.0, original / target) };
    Some(Rect::from_min_max(pos2((1.0 - x) * 0.5, (1.0 - y) * 0.5),
        pos2((1.0 + x) * 0.5, (1.0 + y) * 0.5)))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn w52_saver_art_reconciliation_drops_disallowed_presented_and_pending_candidates() {
        let now = Instant::now();
        let a = Candidate { app: 1, uri: "fixture:a".into(), source: "fixture:a".into() };
        let b = Candidate { app: 2, uri: "fixture:b".into(), source: "fixture:b".into() };
        let c = Candidate { app: 3, uri: "fixture:c".into(), source: "fixture:c".into() };
        let mut slides = Slideshow::new(vec![a.clone(), b.clone(), c.clone()], now);
        let art = |candidate, id| Art { candidate,
            texture: SizedTexture { id: egui::TextureId::Managed(id), size: Vec2::splat(2.0) } };
        slides.current = Some(art(a.clone(), 1));
        slides.outgoing = Some(art(b.clone(), 2));
        slides.cursor = 2;
        slides.probe_started = Some(now);

        slides.reconcile_sources(vec![a.clone()], now, true);
        assert!(slides.outgoing.is_none());
        assert!(slides.probe_started.is_none());
        assert_eq!(slides.sources[slides.cursor], a);
        assert!(slides.has_art(), "the still-eligible art is not dropped");
        slides.reconcile_sources(vec![b], now, true);
        assert!(!slides.has_art(), "the retired current frame cannot crossfade out");
        assert!(slides.outgoing.is_none());
        slides.retire_art(now);
        assert!(slides.sources.is_empty());
        assert!(slides.probe_started.is_none());
    }

    #[test]
    fn w53_saver_resize_reuses_live_authorized_art_until_new_bucket_ready() {
        let ctx = Context::default();
        let now = Instant::now();
        let source = "https://fixture.invalid/hero.jpg";
        let old = candidate(7, source, egui::vec2(1280.0, 720.0)).unwrap();
        let resized = candidate(7, source, egui::vec2(1920.0, 1080.0)).unwrap();
        let changed = candidate(7, "https://fixture.invalid/header.jpg",
            egui::vec2(1920.0, 1080.0)).unwrap();
        assert_ne!(old.uri, resized.uri);
        let alloc = |c: &Candidate| ctx.load_texture(&c.uri,
            egui::ColorImage::filled([4, 2], Color32::WHITE), TextureOptions::LINEAR);
        let old_handle = alloc(&old);
        let response = |id| TexturePoll::Ready {
            texture: SizedTexture { id, size: egui::vec2(4.0, 2.0) }
        };
        let mut slides = Slideshow::new(vec![old.clone()], now);
        slides.tick_with(&ctx, now, false, true, |_| Some(response(old_handle.id())));
        assert!(slides.needs_variant_output_proof(&[resized.clone()]));
        let resized_at = now + PROBE_STEP;
        slides.reconcile_sources(vec![resized.clone()], resized_at, true);
        slides.tick_with(&ctx, resized_at, false, true, |uri| {
            assert_eq!(uri, resized.uri.as_str());
            Some(TexturePoll::Pending { size: None })
        });
        assert_eq!(slides.current.as_ref().unwrap().texture.id, old_handle.id());

        let mut lost_proof = slides.clone();
        lost_proof.reconcile_sources(vec![resized.clone()], resized_at, false);
        assert!(!lost_proof.has_art());
        let mut revoked = slides.clone();
        revoked.reconcile_sources(vec![changed], resized_at, true);
        assert!(!revoked.has_art(), "same app does not authorize another artwork URI");

        let new_handle = alloc(&resized);
        let mut stale = slides.clone();
        stale.current.as_mut().unwrap().texture.id = new_handle.id();
        stale.tick_with(&ctx, resized_at + PROBE_STEP, false, true, |_| None);
        assert!(!stale.has_art(), "a texture owned by another URI is not retained");

        slides.tick_with(&ctx, resized_at + PROBE_STEP, false, true,
            |_| Some(response(new_handle.id())));
        assert_eq!(slides.current.as_ref().unwrap().texture.id, new_handle.id());
        assert!(slides.outgoing.is_none(), "new bucket does not crossfade the same art");
    }

    #[test]
    fn w53_saver_auto_probe_reaches_last_authorized_cached_variant() {
        let ctx = Context::default();
        let now = Instant::now();
        let candidates: Vec<_> = (1..=16).map(|app| {
            candidate(app, &format!("https://fixture.invalid/{app}.jpg"),
                egui::vec2(1280.0, 720.0)).unwrap()
        }).collect();
        let tail = &candidates[15].uri;
        let handle = ctx.load_texture(tail, egui::ColorImage::filled([2, 2], Color32::WHITE),
            TextureOptions::LINEAR);
        let mut automatic = Slideshow::new(candidates.clone(), now);
        let mut preview = Slideshow::new(candidates.clone(), now);
        let mut with_pending = Slideshow::new(candidates.clone(), now);
        for (index, candidate) in candidates.iter().take(15).enumerate() {
            let at = now + PROBE_STEP * index as u32;
            let miss = |uri: &str| { assert_eq!(uri, candidate.uri.as_str()); None };
            automatic.tick_with(&ctx, at, false, true, miss);
            preview.tick_with(&ctx, at, false, false, miss);
            if index < 14 {
                with_pending.tick_with(&ctx, at, false, true, miss);
            } else {
                with_pending.tick_with(&ctx, at, false, true, |_| {
                    Some(TexturePoll::Pending { size: None })
                });
            }
        }
        let boundary = now + PROBE_BUDGET;
        automatic.tick_with(&ctx, boundary, false, true, |_| panic!("budget must yield"));
        preview.tick_with(&ctx, boundary, false, false, |_| panic!("preview stays bounded"));
        assert!(!automatic.exhausted_without_art());
        assert!(preview.exhausted_without_art());
        assert_eq!(automatic.attempted, 15);
        with_pending.tick_with(&ctx, boundary, false, true, |_| panic!("budget must yield"));
        assert_eq!(with_pending.attempted, 14);
        assert_eq!(with_pending.probe_started, Some(now + PROBE_STEP * 14));
        with_pending.tick_with(&ctx, boundary + AUTO_PROBE_BACKOFF + PROBE_STEP, false, true,
            |_| Some(TexturePoll::Pending { size: None }));
        assert_eq!(with_pending.attempted, 15, "split cannot restart the candidate timeout");
        with_pending.tick_with(&ctx, boundary + AUTO_PROBE_BACKOFF + PROBE_STEP * 2, false, true,
            |uri| {
                assert_eq!(uri, tail.as_str());
                Some(TexturePoll::Ready {
                    texture: SizedTexture { id: handle.id(), size: Vec2::splat(2.0) }
                })
            });
        assert_eq!(with_pending.current.as_ref().unwrap().candidate.app, 16);
        automatic.tick_with(&ctx, boundary + AUTO_PROBE_BACKOFF, false, true, |uri| {
            assert_eq!(uri, tail.as_str());
            Some(TexturePoll::Ready {
                texture: SizedTexture { id: handle.id(), size: Vec2::splat(2.0) }
            })
        });
        assert_eq!(automatic.current.as_ref().unwrap().candidate.app, 16);
        automatic.retire_art(boundary + AUTO_PROBE_BACKOFF);
        assert!(!automatic.has_art());
        assert!(automatic.sources.is_empty());
    }

    #[test]
    fn w52_saver_recent_history_filters_before_limit_and_has_no_arbitrary_fallback() {
        let account = [(1,Some(99)),(2,Some(98)),(3,Some(97)),(4,Some(96)),
            (5,Some(95)),(6,Some(94)),(7,Some(93)),(8,Some(92)),(9,Some(91)),
            (10,Some(90)),(11,Some(89)),(12,Some(111)),(13,None),(14,Some(0)),
            (0,Some(100)),(0x8000_0001,Some(100))];
        let personal_local = [(7,Some(100)),(11,Some(90)),(4,Some(80)),(15,Some(90))];
        // 1 hidden, 2 unauthorized (e.g. borrowed), 3 unavailable; the
        // remaining list can fill past the original first 8 catalog rows.
        let eligible = |id| !matches!(id,1|2|3);
        let automatic = recent_game_ids(true,account,personal_local,Some(100),eligible);
        let preview = recent_game_ids(true,account,personal_local,Some(100),eligible);
        assert_eq!(automatic,vec![7,4,5,6,8,9,10,11]);
        assert_eq!(preview,automatic);
        assert!(recent_game_ids(false,account,personal_local,Some(100),|_|panic!("disabled may not traverse library authorization")).is_empty());
        assert!(recent_game_ids(true,[],[],Some(100),|_|panic!("no history may not probe catalog")).is_empty());
        assert!(recent_game_ids(true,account,personal_local,None,eligible).is_empty());
        assert!(recent_game_ids(true,account,personal_local,Some(100),|_|false).is_empty());
    }

    #[test]
    fn w52_late_repaint_does_not_charge_unstarted_probes() {
        let now = Instant::now();
        let sources = [7, 8].into_iter().map(|app| Candidate {
            app,
            uri: String::new(), // Clock-only fixture; never passed to a loader.
            source: String::new(),
        }).collect();
        let mut state = Slideshow::new(sources, now);
        state.reset_round(now + HOLD);

        // Resume after the scheduled hold and the entire budget would already
        // have expired if it had been charged against an unattended deadline.
        let resumed = now + HOLD + PROBE_BUDGET + PROBE_STEP;
        assert!(state.round_has_budget(resumed));
        assert!(state.candidate_can_wait(resumed));
        assert!(state.candidate_can_wait(resumed + PROBE_TIMEOUT - Duration::from_millis(1)));
        let timeout = resumed + PROBE_TIMEOUT;
        assert!(!state.candidate_can_wait(timeout));
        state.advance(timeout);

        // The next candidate has not been queried yet despite its missed
        // repaint deadline. It gets its own first Pending window.
        let next = timeout + PROBE_TIMEOUT + PROBE_STEP;
        assert!(state.round_has_budget(next));
        assert!(state.candidate_can_wait(next));
        let last_timeout = next + PROBE_TIMEOUT;
        assert!(!state.candidate_can_wait(last_timeout));
        state.advance(last_timeout);
        let next_round = last_timeout + PROBE_STEP;
        assert!(next_round < resumed + PROBE_BUDGET);
        assert!(!state.round_has_budget(next_round)); // Attempt cap is unchanged.

        state.reset_round(next_round);
        assert!(state.round_has_budget(next_round));
        assert!(!state.round_has_budget(next_round + PROBE_BUDGET));
    }

    #[test]
    fn w49_cover_uses_real_aspect_and_only_cache_art_uris() {
        let square = egui::vec2(100.0, 100.0);
        let uv = cover_uv(square, egui::vec2(200.0, 100.0)).unwrap();
        assert_eq!(uv, Rect::from_min_max(pos2(0.25, 0.0), pos2(0.75, 1.0)));
        let uv = cover_uv(square, egui::vec2(100.0, 200.0)).unwrap();
        assert_eq!(uv, Rect::from_min_max(pos2(0.0, 0.25), pos2(1.0, 0.75)));
        assert!(cover_uv(Vec2::ZERO, square).is_none());
        assert!(candidate(0, "https://fixture.invalid/hero.jpg", square).is_none());
        assert!(candidate(7, "file:///private/screenshot.png", square).is_none());
        let art = candidate(7, "https://fixture.invalid/hero.jpg", square).unwrap();
        assert!(art.uri.starts_with(crate::image_cache::CACHED_ART_PREFIX));
        let state = Slideshow::new(vec![art], Instant::now());
        assert!(!state.has_art()); // A URI or a pending load never confers visibility.
    }

    #[derive(Default)]
    struct ReturnArtLoader {
        assets: std::sync::Mutex<std::collections::HashMap<String, TexturePoll>>,
        calls: std::sync::Mutex<Vec<String>>,
    }

    impl egui::load::TextureLoader for ReturnArtLoader {
        fn id(&self) -> &str { "m46q-saver-return-offline" }
        fn load(&self, _: &Context, uri: &str, _: TextureOptions, _: SizeHint)
            -> egui::load::TextureLoadResult
        {
            self.calls.lock().unwrap().push(uri.to_owned());
            self.assets.lock().unwrap().get(uri).copied()
                .ok_or_else(|| egui::load::LoadError::Loading("synthetic unavailable artwork".into()))
        }
        fn forget(&self, _: &str) {}
        fn forget_all(&self) {}
        fn byte_size(&self) -> usize { 0 }
    }

    struct ReturnRig {
        ctx: Context,
        loader: std::sync::Arc<ReturnArtLoader>,
        art: [(Candidate, egui::TextureHandle); 3],
    }

    impl ReturnRig {
        fn new() -> Self {
            let ctx = Context::default();
            let loader = std::sync::Arc::new(ReturnArtLoader::default());
            ctx.add_texture_loader(loader.clone());
            let art = std::array::from_fn(|i| {
                let choice = candidate(i as AppId + 1, &format!("https://fixture.invalid/return-{i}.png"),
                    egui::vec2(640.0, 360.0)).unwrap();
                let texture = ctx.load_texture(&choice.uri, egui::ColorImage::filled([3, 2],
                    [Color32::RED, Color32::GREEN, Color32::BLUE][i]), TextureOptions::LINEAR);
                loader.assets.lock().unwrap().insert(choice.uri.clone(),
                    TexturePoll::Ready { texture: SizedTexture::from_handle(&texture) });
                (choice, texture)
            });
            Self { ctx, loader, art }
        }

        fn sources(&self, order: &[usize]) -> Vec<Candidate> {
            order.iter().map(|&i| self.art[i].0.clone()).collect()
        }

        fn frame(&self, slides: &mut Slideshow, at: Instant, order: &[usize], reduced: bool)
            -> Vec<egui::TextureId>
        {
            let rect = Rect::from_min_size(pos2(0.0, 0.0), egui::vec2(200.0, 100.0));
            let mut drawn = false;
            let mut output = self.ctx.run_ui(egui::RawInput { screen_rect: Some(rect), ..Default::default() }, |ui| {
                slides.reconcile_sources(self.sources(order), at, true);
                slides.tick(&self.ctx, at, reduced, true);
                drawn = slides.paint(ui, rect, at, reduced);
            });
            crate::test_textures::finish_frame(&self.ctx, &mut output);
            let meshes: Vec<_> = self.ctx.tessellate(output.shapes, output.pixels_per_point).into_iter()
                .filter_map(|shape| match shape.primitive {
                    egui::epaint::Primitive::Mesh(mesh) if !mesh.indices.is_empty()
                        && self.art.iter().any(|(_, handle)| handle.id() == mesh.texture_id)
                        => Some(mesh.texture_id),
                    _ => None,
                }).collect();
            assert_eq!(drawn, !meshes.is_empty());
            meshes
        }
    }

    #[test]
    fn m46q_reorder_uses_successor_of_visible_art_not_list_head() {
        let rig = ReturnRig::new();
        let now = Instant::now();
        let mut slides = Slideshow::new(rig.sources(&[0, 1, 2]), now);
        assert_eq!(rig.frame(&mut slides, now, &[0, 1, 2], true), [rig.art[0].1.id()]);
        let order = &[1, 0, 2];
        assert_eq!(rig.frame(&mut slides, now + HOLD / 2, order, true), [rig.art[0].1.id()]);
        assert_eq!(rig.frame(&mut slides, now + HOLD, order, true), [rig.art[2].1.id()],
            "the visible artwork anchors the next turn in the new order");
    }

    #[test]
    fn m46q_singleton_is_idle_and_rotation_resumes_with_fresh_hold() {
        let rig = ReturnRig::new();
        let now = Instant::now();
        let mut slides = Slideshow::new(rig.sources(&[0, 1]), now);
        assert_eq!(rig.frame(&mut slides, now, &[0, 1], true), [rig.art[0].1.id()]);
        for elapsed in [HOLD / 2, HOLD, HOLD + PROBE_STEP, HOLD * 4] {
            assert_eq!(rig.frame(&mut slides, now + elapsed, &[0], true), [rig.art[0].1.id()]);
            assert_eq!(slides.attempted, 0, "the only visible artwork must not consume a probe round");
            assert!(slides.round_at.is_none(), "singletons must not start a probe clock");
            assert!(!slides.exhausted, "singletons are not failed probe rounds");
            assert_eq!(slides.switch_at, now + HOLD, "no revolving HOLD deadline");
        }
        assert_eq!(rig.loader.calls.lock().unwrap().as_slice(), &[rig.art[0].0.uri.clone()]);
        let resumed = now + HOLD * 4;
        assert_eq!(rig.frame(&mut slides, resumed, &[0, 1, 2], true), [rig.art[1].1.id()]);
        assert_eq!(rig.frame(&mut slides, resumed + HOLD - PROBE_STEP, &[0, 1, 2], true),
            [rig.art[1].1.id()], "elapsed idle holds cannot become catch-up slides");
        assert_eq!(rig.frame(&mut slides, resumed + HOLD, &[0, 1, 2], true), [rig.art[2].1.id()]);
    }

    #[test]
    fn m46q_revoked_current_uses_only_a_live_authorized_outgoing_frame() {
        let rig = ReturnRig::new();
        let now = Instant::now();
        let mut slides = Slideshow::new(rig.sources(&[0, 1, 2]), now);
        let a = rig.art[0].1.id();
        let b = rig.art[1].1.id();
        let c = rig.art[2].1.id();
        assert_eq!(rig.frame(&mut slides, now, &[0, 1, 2], false), [a]);
        let switched = now + HOLD;
        assert_eq!(rig.frame(&mut slides, switched, &[0, 1, 2], false), [a, b]);
        let interrupted = switched + FADE / 2;
        assert_eq!(rig.frame(&mut slides, interrupted, &[0, 1, 2], false), [a, b]);
        let mut expired = slides.clone();
        let mut all_revoked = slides.clone();
        let mut wrong_owner = slides.clone();

        rig.loader.assets.lock().unwrap().insert(rig.art[2].0.uri.clone(), TexturePoll::Pending { size: None });
        // A still-present texture owned by another URI is not retainable.
        // Its ID and the revoked artwork must not be submitted to the painter.
        assert_eq!(rig.frame(&mut slides, interrupted, &[2, 0], false), [a],
            "the last still-authorized visible frame is safe; do not draw the revoked frame or go blank");
        wrong_owner.current.as_mut().unwrap().texture.id = c;
        assert_eq!(rig.frame(&mut wrong_owner, interrupted, &[0, 1, 2], false), [a]);
        rig.loader.assets.lock().unwrap().insert(rig.art[2].0.uri.clone(),
            TexturePoll::Ready { texture: SizedTexture::from_handle(&rig.art[2].1) });
        assert_eq!(rig.frame(&mut slides, interrupted + HOLD - PROBE_STEP, &[2, 0], true), [a]);
        assert_eq!(rig.frame(&mut slides, interrupted + HOLD, &[2, 0], true), [c]);

        rig.loader.assets.lock().unwrap().remove(&rig.art[2].0.uri);
        assert!(rig.frame(&mut expired, switched + FADE, &[2, 0], false).is_empty(),
            "the previous frame cannot be resurrected after the crossfade has elapsed");
        assert!(rig.frame(&mut all_revoked, interrupted, &[2], false).is_empty(),
            "a revoked outgoing frame must never be reused");
        assert!(rig.frame(&mut all_revoked, interrupted + PROBE_STEP, &[], true).is_empty(),
            "losing all authorization returns to ordinary ROOT paint");
        assert!(all_revoked.exhausted_without_art());
    }
}

/// A static shot must not make the visit wake solely to select itself again.
/// Its cursor, authoritative view polling and ownership rules remain intact.
#[cfg(all(test, target_os = "linux", target_arch = "aarch64"))]
#[test]
fn w53_m57l_single_shot_has_no_rotation_repaint_and_retires_pixels() {
    use super::super::screens::media::saver_shots::{SaverShot, ShotId};

    let ctx = Context::default();
    let mut textures = crate::test_textures::FrameTextures::default();
    let mut slides = ShotSlides::default();
    let rect = Rect::from_min_size(pos2(0.0, 0.0), egui::vec2(200.0, 100.0));
    let now = Instant::now();
    let shots = [
        SaverShot {
            id: ShotId::synthetic(1), app: 42,
            pixels: egui::ColorImage::filled([2, 2], Color32::RED),
        },
        SaverShot {
            id: ShotId::synthetic(2), app: 42,
            pixels: egui::ColorImage::filled([2, 2], Color32::BLUE),
        },
    ];

    let mut frame = |slides: &mut ShotSlides, elapsed: Duration, images: &[SaverShot],
                     paint: bool, pixel: Option<Color32>| {
        let mut outcome = ShotDraw::Unavailable;
        let mut output = ctx.run_ui(egui::RawInput {
            screen_rect: Some(rect), time: Some(elapsed.as_secs_f64()), ..Default::default()
        }, |ui| {
            outcome = slides.update_and_paint(ui, rect, now + elapsed, images, paint);
        });
        textures.with_frame(&mut output, |resident, output| {
            let texture = slides.current.as_ref().map(|(_, handle)| handle.id());
            let drawn: Vec<_> = ctx.tessellate(output.shapes.clone(), output.pixels_per_point)
                .into_iter().filter_map(|shape| match shape.primitive {
                    egui::epaint::Primitive::Mesh(mesh) if !mesh.indices.is_empty() =>
                        Some(mesh.texture_id),
                    _ => None,
                }).collect();
            if let Some(pixel) = pixel {
                let id = texture.expect("the visible shot owns a visit texture");
                assert_eq!(outcome, ShotDraw::Drawn);
                assert_eq!(resident.image(id).expect("real uploaded RGBA").pixels, vec![pixel; 4]);
                assert_eq!(drawn, [id]);
            } else {
                assert_eq!(outcome, ShotDraw::Ready);
                assert!(drawn.is_empty() && texture.is_none());
            }
            let delay = output.viewport_output[&egui::ViewportId::ROOT].repaint_delay;
            (texture, delay, output.textures_delta.free.clone())
        })
    };

    let (red, _, _) = frame(&mut slides, Duration::ZERO, &shots[..1], true, Some(Color32::RED));
    // Let egui settle its initial immediate repaints without changing the art.
    for second in 1..=4 {
        assert_eq!(frame(&mut slides, Duration::from_secs(second), &shots[..1],
            true, Some(Color32::RED)).0, red);
    }
    let (unchanged, delay, frees) =
        frame(&mut slides, HOLD, &shots[..1], true, Some(Color32::RED));
    assert_eq!(unchanged, red);
    assert!(frees.is_empty(), "a static slide must not recreate the texture");
    assert_eq!(delay, Duration::MAX, "one admitted shot has no rotation repaint");

    let (unchanged, delay, _) = frame(&mut slides, HOLD + PROBE_STEP, &shots,
        true, Some(Color32::RED));
    assert_eq!(unchanged, red);
    assert!(delay > Duration::ZERO && delay <= HOLD,
        "a second authorized shot reinstates the real rotation deadline");

    let (blue, _, frees) = frame(&mut slides, HOLD * 2, &shots, true, Some(Color32::BLUE));
    assert_ne!(blue, red);
    assert!(frees.contains(&red.unwrap()), "replaced visit texture is retired");
    let (_, _, frees) = frame(&mut slides, HOLD * 2 + PROBE_STEP, &shots, false, None);
    assert!(frees.contains(&blue.unwrap()), "leaving this paint path retires the visit texture");
    assert!(textures.image(blue.unwrap()).is_none());
    assert!(textures.image(red.unwrap()).is_none());
}
