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

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Candidate {
    pub app: AppId,
    pub uri: String,
}

// Only a URI produced by the existing library artwork model is admitted.
// The outer prefix is the production ImageCache's explicit no-network mode.
pub(super) fn candidate(app: AppId, source: &str, pixels: Vec2) -> Option<Candidate> {
    if app == 0 || app >= 0x8000_0000 || !source.starts_with("https://")
        || !pixels.x.is_finite() || !pixels.y.is_finite() || pixels.x <= 0.0 || pixels.y <= 0.0
    { return None; }
    let size = egui::vec2(pixels.x.clamp(1.0, 2048.0), pixels.y.clamp(1.0, 1536.0));
    Some(Candidate { app, uri: format!("{}{}",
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
    probe_started: Instant,
    probe_due: Instant,
    round_at: Instant,
    attempted: usize,
    exhausted: bool,
}

impl Slideshow {
    pub fn new(sources: Vec<Candidate>, now: Instant) -> Self {
        Self { sources, cursor: 0, current: None, outgoing: None,
            changed_at: now, switch_at: now, probe_started: now, probe_due: now,
            round_at: now, attempted: 0, exhausted: false }
    }
    pub fn sources_match(&self, sources: &[Candidate]) -> bool { self.sources == sources }
    pub fn has_art(&self) -> bool { self.current.is_some() }
    pub fn exhausted_without_art(&self) -> bool { self.exhausted && !self.has_art() }

    fn advance(&mut self, now: Instant) {
        if !self.sources.is_empty() { self.cursor = (self.cursor + 1) % self.sources.len(); }
        self.attempted += 1;
        self.probe_started = now;
        self.probe_due = now + PROBE_STEP;
    }
    fn reset_round(&mut self, now: Instant) {
        self.attempted = 0;
        self.round_at = now;
        self.probe_started = now;
        self.probe_due = now;
        self.exhausted = false;
    }

    pub fn tick(&mut self, ctx: &Context, now: Instant, reduced: bool) {
        // Do not pin an evicted texture or blindly repaint its stale ID.
        if self.current.as_ref().is_some_and(|a| !a.retained(ctx)) {
            self.current = None;
            self.outgoing = None;
            self.reset_round(now);
        }
        if reduced || now.saturating_duration_since(self.changed_at) >= FADE
            || self.outgoing.as_ref().is_some_and(|a| !a.retained(ctx))
        { self.outgoing = None; }
        if self.current.is_some() && now < self.switch_at {
            ctx.request_repaint_after(self.switch_at.saturating_duration_since(now));
            if self.outgoing.is_some() { ctx.request_repaint_after(Duration::from_millis(33)); }
            return;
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
        if self.attempted >= self.sources.len() || now.saturating_duration_since(self.round_at) >= PROBE_BUDGET {
            self.exhausted = true;
            if self.has_art() {
                self.switch_at = now + HOLD;
                ctx.request_repaint_after(HOLD);
            }
            return;
        }
        let choice = self.sources[self.cursor].clone();
        if self.current.as_ref().is_some_and(|art| art.candidate.app == choice.app) {
            self.advance(now);
            ctx.request_repaint_after(PROBE_STEP);
            return;
        }
        match ctx.try_load_texture(&choice.uri, TextureOptions::LINEAR, SizeHint::default()) {
            Ok(TexturePoll::Ready { texture }) if texture.size.x.is_finite()
                && texture.size.y.is_finite() && texture.size.x > 0.0 && texture.size.y > 0.0
                && crate::image_cache::retain_linear_still_for_pass(ctx, &choice.uri, texture.id) =>
            {
                let old = self.current.replace(Art { candidate: choice, texture });
                self.outgoing = if reduced { None } else { old };
                self.changed_at = now;
                self.switch_at = now + HOLD;
                self.advance(now);
                self.reset_round(now + HOLD);
                ctx.request_repaint_after(if self.outgoing.is_some() { Duration::from_millis(33) } else { HOLD });
            }
            Ok(TexturePoll::Pending { .. }) if now.saturating_duration_since(self.probe_started) < PROBE_TIMEOUT => {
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
        let painter = ui.painter().with_clip_rect(rect.intersect(ui.clip_rect()));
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
}
