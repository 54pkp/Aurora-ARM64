//! Passive feedback for hardware level keys and confirmed external changes.
use super::{
    steam_skin::SpPalette, steam_skin_overlay::steam_popup_curve,
    steam_ui::qam::panel_paint::{QamRowIcon, paint_row_icon}, system::SystemStatus,
};
use egui::{Align2, Context, FontId, Id, Order, Rect, pos2, vec2};
use i18n::t;
use std::cell::Cell;
use std::time::{Duration, Instant};

const LIFETIME: f64 = 1.8;
const FADE_IN: f64 = 0.15;
const FADE_OUT: f64 = 0.30;
// MT04 / Steam VolumePopin: transform 220 ms, hidden 48 logical pixels above the card.
const VOLUME_SLIDE: f64 = 0.220;
const VOLUME_TRAVEL: f32 = 48.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Kind {
    Volume { percent: Option<u8>, muted: bool, available: bool },
    Brightness { percent: Option<u8>, available: bool },
}

// A native cached endpoint may still carry its old numeric readout while
// its output is being switched or the controller has become unavailable.
// These predicates retire presentation only; they do not grant a write.
fn level_routes(s: &SystemStatus) -> (bool, bool) {
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    { (!s.controls.unavailable && !s.controls.switching, !s.controls.unavailable) }
    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
    { let _ = s; (true, true) }
}

fn measured_percent(value: Option<u8>) -> Option<u8> {
    value.filter(|&pct| pct <= 100)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum LevelReceipt {
    Quiet,
    MatchedPreview,
    Changed,
}

// Reconcile against the visible value first: a failed write can read back
// exactly the previous baseline. A successful match instead consumes the
// preview without replaying it, and protects its card for this sample only.
fn update_observed_level<T: Copy + Eq>(
    baseline: &mut Option<T>, displayed: Option<T>, observed: Option<T>,
) -> LevelReceipt {
    let receipt = if displayed.or(*baseline).zip(observed).is_some_and(|(old, new)| old != new) {
        LevelReceipt::Changed
    } else if displayed.is_some() && displayed == observed && *baseline != observed {
        LevelReceipt::MatchedPreview
    } else {
        LevelReceipt::Quiet
    };
    *baseline = observed;
    receipt
}

impl Kind {
    pub(super) fn volume(s: &SystemStatus) -> Self {
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        let pending = s.controls.pending_audio && s.controls.current.is_some() && measured_percent(s.volume_percent).is_some();
        #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
        let pending = false;
        let (route, _) = level_routes(s);
        Self::Volume {
            percent: route.then_some(measured_percent(s.volume_percent)).flatten(),
            muted: route && s.volume_muted,
            available: route && (s.can_set_volume || pending),
        }
    }

    pub(super) fn brightness(s: &SystemStatus) -> Self {
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        let pending = s.controls.pending_light && s.controls.light.is_some();
        #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
        let pending = false;
        let (_, route) = level_routes(s);
        Self::Brightness { percent: route.then_some(measured_percent(s.brightness_percent)).flatten(),
            available: route && (s.can_set_brightness || (pending && measured_percent(s.brightness_percent).is_some())) }
    }

    fn display(self) -> (&'static str, String, Option<u8>) {
        let (label, percent, muted, available) = match self {
            Self::Volume { percent, muted, available } => (t!("Volume"), percent, muted, available),
            Self::Brightness { percent, available } => (t!("Brightness"), percent, false, available),
        };
        if !available {
            let why = match self {
                Self::Volume { .. } => t!("Audio backend unavailable"),
                Self::Brightness { .. } => t!("Backlight unavailable"),
            };
            return (label, why.into(), None);
        }
        // A malformed/sentinel level is unknown, not a real 100% or
        // audible zero. Even a cached mute needs current valid evidence.
        let percent = measured_percent(percent);
        // volume_muted is a nonoptional cached bool. It is only a
        // current audible-zero witness together with a known volume readout.
        if muted && percent.is_some() { return (label, t!("Muted").into(), Some(0)); }
        match percent {
            Some(p) => (label, format!("{p}%"), Some(p)),
            None => (label, t!("Unavailable").into(), None),
        }
    }
}

#[derive(Clone, Copy)]
struct Entry {
    kind: Kind, start: f64, last: f64, last_mono: Instant,
    // Keep the entry's lifetime origin separate from a resumed fade-in.
    fade_in_start: f64,
    // Start time and hidden fraction of the current inbound volume transition.
    pop_in: (f64, f32),
}

impl Entry {
    fn slides(self, steam: bool) -> bool { steam && matches!(self.kind, Kind::Volume { .. }) }

    fn fade_alpha(self, now: f64) -> f64 {
        ((now - self.fade_in_start) / FADE_IN)
            .min((self.last + LIFETIME - now) / FADE_OUT)
            .clamp(0.0, 1.0)
    }

    fn volume_hidden(self, now: f64) -> f32 {
        let exit = self.last + LIFETIME - VOLUME_SLIDE;
        if now >= exit { steam_popup_curve((now - exit) / VOLUME_SLIDE) }
        else { self.pop_in.1 * (1.0 - steam_popup_curve((now - self.pop_in.0) / VOLUME_SLIDE)) }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
enum LevelTarget {
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    Volume(super::system::Output),
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    Brightness(super::system::Backlight),
}
fn level_target(s: &SystemStatus, kind: Kind) -> Option<LevelTarget> {
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    {
        match kind {
            Kind::Volume { .. } => s.controls.current.clone().map(LevelTarget::Volume),
            Kind::Brightness { .. } => s.controls.light.clone().map(LevelTarget::Brightness),
        }
    }
    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
    { let _ = (s, kind); None }
}

#[derive(Default)]
pub(super) struct LevelHud {
    entry: Option<Entry>,
    target: Option<LevelTarget>,
    volume_target: Option<LevelTarget>,
    light_target: Option<LevelTarget>,
    // A native side key can leave a projected value while the backend
    // settles. Keep its lane/target provenance even after the card is gone.
    pending_volume_key: Option<LevelTarget>,
    pending_light_key: Option<LevelTarget>,
    volume: Option<(u8, bool)>,
    light: Option<u8>,
    next_audio: f64,
    // ROOT may stop supplying fresh egui time after the last game drawer
    // closes. Keep the sampled monotonic clock even when there is no card.
    sampled_clock: Cell<Option<(f64, Instant)>>,
}

/// Share the notice column's horizontal bounds rather than crossing it on
/// scaled displays. On portrait screens where both cannot fit side by side,
/// put the hardware value at the opposite vertical edge.
fn level_rect(screen: Rect, toast_anchor: Align2) -> Option<Rect> {
    level_rect_scaled(screen, toast_anchor, 1.0)
}

fn bounded_text_factor(factor: f32) -> f32 {
    if factor.is_finite() { factor.clamp(1.0, 1.5) } else { 1.0 }
}

// The isolated passive layer has no launcher chrome. Publish only its
// confirmed text preference for this real paint pass, never a chrome rect
// or a Settings preview. The next pass must supply its own value.
#[derive(Clone, Copy)]
struct NativePassiveTextFactor {
    pass: u64,
    factor: f32,
}

fn native_passive_text_key(ctx: &Context) -> egui::Id {
    egui::Id::unique(("w52-native-passive-hud-text-factor", ctx.viewport_id()))
}

pub(super) fn publish_native_passive_text_factor(ctx: &Context, factor: f32) {
    let key = native_passive_text_key(ctx);
    let pass = ctx.cumulative_pass_nr();
    ctx.data_mut(|d| d.insert_temp(key, NativePassiveTextFactor {
        pass,
        factor: bounded_text_factor(factor),
    }));
}

pub(super) fn passive_hud_text_factor(ctx: &Context) -> f32 {
    let key = native_passive_text_key(ctx);
    let pass = ctx.cumulative_pass_nr();
    ctx.data(|d| d.get_temp::<NativePassiveTextFactor>(key))
        .filter(|stamp| stamp.pass == pass)
        .map_or_else(|| bounded_text_factor(crate::shell::steam_notice_text_factor(ctx)),
            |stamp| stamp.factor)
}

fn level_rect_scaled(screen: Rect, toast_anchor: Align2, text_factor: f32) -> Option<Rect> {
    use super::steam_skin_overlay::compute_toast_rect_in_corner;
    let text_factor = bounded_text_factor(text_factor);
    let height = 44.0 + 18.0 * (text_factor - 1.0);
    if !screen.is_finite() || screen.width() < 108.0 || screen.height() < height + 4.0 { return None; }
    let card = compute_toast_rect_in_corner(screen, toast_anchor, 0.0);
    let left = screen.left() + 12.0;
    let right = screen.right() - 12.0;
    let (lo, hi) = if toast_anchor.x() == egui::Align::Min {
        ((card.right() + 8.0).max(left), right)
    } else {
        (left, (card.left() - 8.0).min(right))
    };
    let inset = (screen.height() * 0.05).clamp(4.0, 36.0)
        .min((screen.height() - height) * 0.5);
    let (lo, hi, y) = if hi - lo >= 84.0 {
        (lo, hi, screen.top() + inset)
    } else {
        let y = if toast_anchor.y() == egui::Align::Min { screen.bottom() - inset - height }
            else { screen.top() + inset };
        (left, right, y)
    };
    let width = (hi - lo).min(280.0 * text_factor);
    let x = (screen.center().x - width * 0.5).clamp(lo, (hi - width).max(lo));
    Some(Rect::from_min_size(pos2(x, y), vec2(width, height)))
}

// Only real current chrome occupies this screen. Both the exclusion and
// paint direction must agree on the same bounds in this pass.
fn level_chrome_safe_rect(mut screen: Rect, header: Option<Rect>, footer: Option<Rect>) -> Rect {
    if let Some(header) = header.filter(|r| r.is_finite() && r.is_positive()) {
        screen.min.y = screen.top().max(header.bottom());
    }
    if let Some(footer) = footer.filter(|r| r.is_finite() && r.is_positive()) {
        screen.max.y = screen.bottom().min(footer.top());
    }
    screen
}

fn level_safe_screen(ctx: &Context, steam: bool) -> Rect {
    let screen = ctx.content_rect();
    if !steam { return screen; }
    level_chrome_safe_rect(screen,
        super::steam_ui::chrome::launcher_toast_header(ctx),
        crate::shell::steam_footer_safe_rect(ctx))
}

// Value clipping at the right edge can turn 100% into a false 00% on a
// narrow toast-adjacent card. Fit a known value or mute readout independently
// of the optional heading; only an unavailable reason may be elided.
fn paint_level_text(p: &egui::Painter, area: Rect, cy: f32, label: &str, value: &str,
    font: FontId, color: egui::Color32, keep_value: bool)
{
    if !area.is_positive() || !area.is_finite() || !font.size.is_finite() || font.size <= 0.0 { return; }
    let gap = 5.0;
    // Layout at the actual painter/DPR: font hinting rounds glyphs to
    // physical pixels, so a single proportional estimate is not a fit proof.
    let ink_bounds = |g: &egui::Galley| {
        if g.mesh_bounds.is_positive() { g.rect.union(g.mesh_bounds) } else { g.rect }
    };
    let fits = |g: &egui::Galley, width: f32| {
        let r = ink_bounds(g);
        r.width() <= width && r.height() <= area.height() && !g.elided
    };
    let preferred = area.width() * 0.56;
    let mut budget = preferred;
    let mut value_galley = p.layout_no_wrap(value.to_owned(), font.clone(), color);
    if keep_value {
        let fit_value = |width: f32| {
            let min_size = 7.0_f32.min(font.size);
            let step = (1.0 / p.pixels_per_point().max(1.0)).max(0.25);
            let mut size = font.size;
            loop {
                let mut f = font.clone();
                f.size = size;
                let galley = p.layout_no_wrap(value.to_owned(), f, color);
                if fits(&galley, width) { return Some(galley); }
                if size <= min_size { return None; }
                let rect = ink_bounds(&galley);
                let ratio = (width / rect.width().max(1.0))
                    .min(area.height() / rect.height().max(1.0));
                // Always progress even if the next hinted face has the same
                // advance. Re-measure after every change, never paint a fake
                // unavailable value for a known numeric reading.
                size = (size * ratio).min(size - step).max(min_size);
            }
        };
        if let Some(galley) = fit_value(preferred) {
            value_galley = galley;
        } else {
            // On exceptionally narrow cards the truthful value takes
            // precedence over the optional descriptive label.
            budget = area.width();
            let Some(galley) = fit_value(budget) else { return; };
            value_galley = galley;
        }
    } else if ink_bounds(&value_galley).width() > budget {
        let mut job = egui::text::LayoutJob::simple(value.to_owned(), font.clone(), color, budget);
        job.wrap.max_rows = 1;
        job.wrap.break_anywhere = true;
        job.wrap.overflow_character = Some('…');
        value_galley = p.layout_job(job);
    }
    let value_bounds = ink_bounds(&value_galley);
    let value_w = value_bounds.width();
    if value_w > budget || value_bounds.height() > area.height() { return; }
    let split = area.right() - value_w;
    let label_budget = (split - area.left() - gap).max(0.0);
    let mut label_galley = p.layout_no_wrap(label.to_owned(), font.clone(), color);
    if ink_bounds(&label_galley).width() > label_budget && label_budget > 0.0 {
        let mut job = egui::text::LayoutJob::simple(label.to_owned(), font, color, label_budget);
        job.wrap.max_rows = 1;
        job.wrap.break_anywhere = true;
        job.wrap.overflow_character = Some('…');
        label_galley = p.layout_job(job);
    }
    let label_bounds = ink_bounds(&label_galley);
    let pos = |left: f32, bounds: Rect| {
        let half = bounds.height() * 0.5;
        pos2(left, cy.max(area.top() + half).min(area.bottom() - half) - half)
            - bounds.min.to_vec2()
    };
    let p = p.with_clip_rect(area);
    if label_budget > 0.0 && label_bounds.width() <= label_budget
        && label_bounds.height() <= area.height()
    {
        p.galley(pos(area.left(), label_bounds), label_galley, color);
    }
    p.galley(pos(split, value_bounds), value_galley, color);
}

impl LevelHud {
    pub(super) fn needs_audio_refresh(&mut self, now: f64) -> bool {
        let now = self.sampled_floor(now);
        if !now.is_finite() {
            self.clear();
            return false;
        }
        self.retire_expired(now);
        if now >= self.next_audio || self.next_audio - now > 5.0 {
            self.next_audio = now + 4.0;
            true
        } else { self.alive(now) }
    }

    pub(super) fn alive(&self, now: f64) -> bool {
        self.entry.is_some_and(|e| now >= e.start && now < e.last + LIFETIME)
    }

    // ROOT's egui clock may be parked behind a fullscreen game. A card's
    // receipt is an additional anchor, never the sole clock: the empty HUD
    // still has to reach the next readback deadline after retirement.
    pub(super) fn presentation_time(&self, now: f64) -> f64 {
        self.presentation_time_at(now, Instant::now())
    }

    fn presentation_time_at(&self, now: f64, at: Instant) -> f64 {
        let mut clock = if now.is_finite() { now } else { f64::NAN };
        if let Some((sample, sampled_at)) = self.sampled_clock.get() {
            clock = clock.max(sample + at.saturating_duration_since(sampled_at).as_secs_f64());
        }
        if let Some(e) = self.entry {
            clock = clock.max(e.last + at.saturating_duration_since(e.last_mono).as_secs_f64());
        }
        if clock.is_finite() {
            self.sampled_clock.set(Some((clock, at)));
        }
        clock
    }

    // Some ROOT callers still hold the raw egui sample from before the
    // layer tick. A delayed snapshot or key must not undo the already
    // sampled clock or cancel a card that was just started by that tick.
    fn sampled_floor(&self, now: f64) -> f64 {
        if now.is_finite() {
            self.sampled_clock.get().map_or(now, |(sample, _)| now.max(sample))
        } else {
            now
        }
    }

    fn retire_expired(&mut self, now: f64) {
        if !self.alive(now) { self.clear(); }
    }

    pub(super) fn clear(&mut self) { self.entry = None; self.target = None; }

    pub(super) fn show_for(&mut self, s: &SystemStatus, kind: Kind, now: f64) {
        let now = self.sampled_floor(now);
        let target = level_target(s, kind);
        if self.target != target { self.clear(); }
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        match kind {
            Kind::Volume { .. } if s.controls.pending_audio && target.is_some() => {
                self.pending_volume_key = target.clone();
            }
            Kind::Brightness { .. } if s.controls.pending_light && target.is_some() => {
                self.pending_light_key = target.clone();
            }
            _ => {}
        }
        self.show(kind, now);
        self.target = target;
    }

    /// A generic QAM presence is not a slider readback. Only an actual fully
    /// rendered same-pass row with the matching native output/brightness
    /// identity may replace the passive HUD. Missing evidence keeps it.
    pub(super) fn same_target_slider_visible(&self, ctx: &Context,
        qam: Option<&super::quick_access::QuickAccess>, s: &SystemStatus) -> bool {
        self.same_target_slider_visible_for_visit(ctx, qam, s, None)
    }

    pub(super) fn same_target_slider_visible_for_visit(&self, ctx: &Context,
        qam: Option<&super::quick_access::QuickAccess>, s: &SystemStatus,
        page_visit: Option<u64>,
    ) -> bool {
        let Some(entry) = self.entry else { return false; };
        let Some(target) = self.target.as_ref() else { return false; };
        if level_target(s, entry.kind).as_ref() != Some(target) { return false; }
        let (key, value, muted) = match entry.kind {
            Kind::Volume { percent: Some(value), muted, available: true }
                if measured_percent(s.volume_percent) == Some(value) && s.volume_muted == muted => ("volume", value, muted),
            Kind::Brightness { percent: Some(value), available: true }
                if measured_percent(s.brightness_percent) == Some(value) => ("brightness", value, false),
            _ => return false,
        };
        qam.is_some_and(|drawer| drawer.painted_hud_level(ctx, s, key, value, muted, page_visit))
    }

    pub(super) fn show(&mut self, kind: Kind, now: f64) {
        self.publish(kind, now);
    }

    fn publish(&mut self, kind: Kind, now: f64) {
        self.publish_at(kind, now, Instant::now());
    }

    fn publish_at(&mut self, kind: Kind, now: f64, at: Instant) {
        if !now.is_finite() { self.clear(); return; }
        let previous = self.entry.filter(|e| self.alive(now)
            && now >= e.last && std::mem::discriminant(&e.kind) == std::mem::discriminant(&kind));
        let start = previous.map_or(now, |e| e.start);
        let fade_in_start = previous.map_or(now, |e| {
            if now > e.last + LIFETIME - FADE_OUT {
                // Resume the original fade-in slope at the opacity already painted.
                now - e.fade_alpha(now) * FADE_IN
            } else {
                e.fade_in_start
            }
        });
        let pop_in = previous.map_or((now, 1.0), |e| {
            if e.slides(true) && now > e.last + LIFETIME - VOLUME_SLIDE {
                (now, e.volume_hidden(now)) // Reverse an in-flight exit from its painted position.
            } else { e.pop_in } // Repeated volume keys refresh the value, not the entrance.
        });
        self.entry = Some(Entry { kind, start, last: now, last_mono: at, fade_in_start, pop_in });
    }

    /// The first sample only establishes a baseline; backend write projections are not readback.
    pub(super) fn observe(&mut self, s: &SystemStatus, now: f64, _qam: bool) {
        let now = self.sampled_floor(now);
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        let (audio_pending, light_pending) = (s.controls.pending_audio, s.controls.pending_light);
        #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
        let (audio_pending, light_pending) = (false, false);
        let next_volume = level_target(s, Kind::volume(s));
        let next_light = level_target(s, Kind::brightness(s));
        if self.volume_target != next_volume {
            self.volume = None;
            if self.entry.is_some_and(|e| matches!(e.kind, Kind::Volume { .. })) && self.target != next_volume {
                self.clear();
            }
        }
        if self.light_target != next_light {
            self.light = None;
            if self.entry.is_some_and(|e| matches!(e.kind, Kind::Brightness { .. })) && self.target != next_light {
                self.clear();
            }
        }
        self.volume_target = next_volume;
        self.light_target = next_light;

        // A missing observation is not a change from a known level to
        // another level. Retire the numeric card and its exclusion at once,
        // without extending its lifetime or creating a spontaneous error
        // card. The next genuine sample seeds a new baseline. A fresh key
        // can still show the appropriate unavailable feedback.
        let (audio_route, light_route) = level_routes(s);
        let audio_readable = audio_route && measured_percent(s.volume_percent).is_some();
        let light_readable = light_route && measured_percent(s.brightness_percent).is_some();
        if !audio_readable {
            self.volume = None;
            if self.entry.is_some_and(|e| matches!(e.kind,
                Kind::Volume { percent: Some(_), available: true, .. }))
            {
                self.clear();
            }
        }
        if !light_readable {
            self.light = None;
            if self.entry.is_some_and(|e| matches!(e.kind,
                Kind::Brightness { percent: Some(_), available: true }))
            {
                self.clear();
            }
        }
        self.retire_expired(now);
        let active = self.entry.map(|e| e.kind);
        let (shown_volume, shown_light) = match active {
            Some(Kind::Volume { percent, muted, available: true }) =>
                (measured_percent(percent).map(|pct| (pct, muted)), None),
            Some(Kind::Brightness { percent, available: true }) =>
                (None, measured_percent(percent)),
            _ => (None, None),
        };

        // Do not promote pending projections to readback or renew the
        // entrance on an unchanged receipt. Both settled drags and keys
        // update the same card through publish below. Settle an expired or
        // superseded side-key projection without replaying its popup: its
        // measured value advances the baseline, not the presentation clock.
        let (light_receipt, light) = if !light_pending {
            let observed = light_route.then_some(measured_percent(s.brightness_percent)).flatten();
            let receipt = update_observed_level(&mut self.light, shown_light, observed);
            let key = self.pending_light_key.take();
            let receipt = if key.is_some() && key == self.light_target
                && !(matches!(active, Some(Kind::Brightness { .. })) && self.target == key)
            { LevelReceipt::Quiet } else { receipt };
            (receipt, (receipt == LevelReceipt::Changed).then_some(Kind::Brightness {
                percent: observed,
                available: observed.is_some() || s.can_set_brightness,
            }))
        } else { (LevelReceipt::Quiet, None) };
        let (volume_receipt, volume) = if !audio_pending {
            let observed = audio_route.then_some(measured_percent(s.volume_percent)).flatten()
                .map(|pct| (pct, s.volume_muted));
            let receipt = update_observed_level(&mut self.volume, shown_volume, observed);
            let key = self.pending_volume_key.take();
            let receipt = if key.is_some() && key == self.volume_target
                && !(matches!(active, Some(Kind::Volume { .. })) && self.target == key)
            { LevelReceipt::Quiet } else { receipt };
            (receipt, (receipt == LevelReceipt::Changed).then_some(Kind::Volume {
                percent: observed.map(|(pct, _)| pct),
                muted: observed.is_some_and(|(_, muted)| muted),
                available: shown_volume.is_some() || s.can_set_volume,
            }))
        } else { (LevelReceipt::Quiet, None) };

        // A matching completion keeps the active card exactly as it was.
        // Both baselines are already updated, so a concurrent change on the
        // other lane is not replayed on the next sample. Independent later
        // changes and explicit keys can still select that lane.
        let change = match active {
            Some(Kind::Brightness { .. }) if light_receipt == LevelReceipt::MatchedPreview => None,
            Some(Kind::Volume { .. }) if volume_receipt == LevelReceipt::MatchedPreview => None,
            Some(Kind::Brightness { .. }) => light.or(volume),
            _ => volume.or(light),
        };
        if let Some(kind) = change {
            let target = level_target(s, kind);
            if self.target != target { self.clear(); }
            self.publish(kind, now);
            self.target = target;
        }
    }

    fn alpha(&self, now: f64, reduced: bool, qam: bool) -> Option<f32> {
        if qam || !self.alive(now) { return None; }
        let e = self.entry?;
        Some(if reduced { 1.0 } else { e.fade_alpha(now) as f32 })
    }

    /// Passive projection in the exact coordinate system used for painting.
    /// Querying this never advances, renews or focuses the HUD.
    pub(super) fn occupied_rect(&self, screen: Rect, anchor: Align2, now: f64) -> Option<Rect> {
        self.alive(now).then(|| level_rect(screen, anchor)).flatten()
    }

    pub(super) fn paint(&self, ctx: &Context, theme: &ui::Theme, now: f64, reduced: bool, qam: bool, steam: bool) {
        self.paint_frame(ctx, theme, now, reduced, qam, steam);
        if !qam && let Some(wait) = self.next_frame(now, reduced, steam) { ctx.request_repaint_after(wait); }
    }

    /// Publish the exact passive occupation for this viewport and pass before
    /// a consumer places notices. The ink uses this same rectangle.
    pub(super) fn publish_exclusion(&self, ctx: &Context, now: f64, suppressed: bool, steam: bool) -> Option<Rect> {
        let bounds = self.entry.filter(|_| !suppressed && self.alive(now)).and_then(|_| {
            let corner = super::system::notif_rules::live_policy().corner;
            let anchor = super::steam_skin_overlay::policy_toast_anchor(corner);
            let screen = level_safe_screen(ctx, steam);
            let text_factor = if steam { passive_hud_text_factor(ctx) } else { 1.0 };
            level_rect_scaled(screen, anchor, text_factor)
        });
        crate::shell::set_level_hud_exclusion(ctx, bounds);
        bounds
    }

    /// Layer-Shell owns its monotonic wake; don't also start an egui repaint loop.
    pub(super) fn paint_frame(&self, ctx: &Context, theme: &ui::Theme, now: f64, reduced: bool, qam: bool, steam: bool) {
        let Some(bounds) = self.publish_exclusion(ctx, now, qam, steam) else { return; };
        let Some(e) = self.entry.filter(|_| !qam && self.alive(now)) else { return; };
        let slide = e.slides(steam);
        let alpha = if slide { 1.0 } else { self.alpha(now, reduced, qam).unwrap() };
        let (label, value, percent) = e.kind.display();
        let screen = level_safe_screen(ctx, steam);
        let text_factor = if steam { passive_hud_text_factor(ctx) } else { 1.0 };

        // The portrait fallback parks at the opposite edge of a top toast stack.
        let toward_edge = if bounds.center().y <= screen.center().y { -1.0 } else { 1.0 };
        let dy = if slide && !reduced { toward_edge * VOLUME_TRAVEL * e.volume_hidden(now) } else { 0.0 };
        let size = bounds.size();
         let (bg, fg, rail, fill) = if steam {
            (SpPalette::GREYNEUTRAL_2, SpPalette::HIGH_EMPHASIS, SpPalette::GREYNEUTRAL_6, SpPalette::BLUE_8)
        } else { (theme.raised, theme.text, theme.border, theme.accent) };
        // The same-pass exclusion is the actual absolute paint slot.
        // An Area can perform an invisible sizing pass or inherit an old
        // size/position when text scale and viewport change. Passive feedback
        // needs neither an Area nor an input/focus registration.
        let slot = bounds;
        let r = slot.translate(vec2(0.0, dy));
        let p = ctx.layer_painter(egui::LayerId::new(Order::Foreground,
            Id::unique("bp-hardware-level-hud"))).with_clip_rect(slot);
        p.rect_filled(r, 22, bg.gamma_multiply(alpha));
        let fg = fg.gamma_multiply(alpha);
        let font = FontId::proportional(14.0 * text_factor);
        let extra = size.y - 44.0;
        let text_rect = Rect::from_min_max(r.min + vec2(16.0, 0.0),
            pos2(r.right() - 16.0, r.top() + 26.0 + extra));
        let cy = r.top() + 14.0 + extra * 0.5;
        let icon_side = (12.0 * text_factor).min(text_rect.width() * 0.32);
        let icon_rect = Rect::from_center_size(
            pos2(text_rect.left() + icon_side * 0.5, cy),
            vec2(icon_side, icon_side),
        );
        let icon = match (e.kind, percent) {
            (Kind::Brightness { .. }, _) => QamRowIcon::BrightnessSun,
            (Kind::Volume { .. }, None) => QamRowIcon::VolumeUnavailable,
            (Kind::Volume { muted: true, .. }, Some(_)) => QamRowIcon::VolumeMuted,
            (Kind::Volume { .. }, Some(0)) => QamRowIcon::VolumeZero,
            (Kind::Volume { .. }, Some(_)) => QamRowIcon::VolumeSpeaker,
        };
        paint_row_icon(&p.with_clip_rect(icon_rect), icon_rect.center(),
            icon_side, icon, fg, bg.gamma_multiply(alpha));
        let value_area = Rect::from_min_max(pos2(icon_rect.right() + 4.0, text_rect.top()), text_rect.max);
        paint_level_text(&p, value_area, cy, label, &value, font, fg, percent.is_some());
        let bar = Rect::from_min_max(r.min + vec2(16.0, 29.0 + extra),
            pos2(r.right() - 16.0, r.top() + 33.0 + extra));
        p.rect_filled(bar, 2, rail.gamma_multiply(alpha));
        if let Some(pct) = percent.filter(|&p| p > 0) {
            p.rect_filled(Rect::from_min_size(bar.min,
                vec2(bar.width() * f32::from(pct) / 100.0, bar.height())),
                2, fill.gamma_multiply(alpha));
        }
    }

    // Animate only transitions. A static card has one deadline, to fade or disappear.
    fn next_frame(&self, now: f64, reduced: bool, steam: bool) -> Option<Duration> {
        let e = self.entry.filter(|_| self.alive(now))?;
        let end = e.last + LIFETIME;
        let (entered, leaving) = if e.slides(steam) {
            (e.pop_in.0 + VOLUME_SLIDE, end - VOLUME_SLIDE)
        } else { (e.fade_in_start + FADE_IN, end - FADE_OUT) };
        // Only changing ink uses the native presentation budget. A card
        // at rest has exactly one wake at its exit boundary, and reduced
        // motion sleeps until expiry. This is not a measured frame rate.
        let frame = super::frame_pacer::NATIVE_120HZ_INTERVAL.as_secs_f64();
        let seconds = if reduced { end - now }
            else if now < entered { (entered - now).min(frame) }
            else if now < leaving { leaving - now }
            else { (end - now).min(frame) };
        Some(Duration::from_secs_f64(seconds).max(Duration::from_nanos(1)))
    }
}


/// Per-surface timer. Repeated ROOT logic ticks must not move the next deadline
/// forward or submit copies of the same resident card. Removing the card dirties once.
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
#[derive(Default)]
pub(super) struct LayerHudTimer {
    // Same kind/value and sampled last time are not a full presentation:
    // a burst can switch lane and return within that tick, starting a fresh
    // inbound animation. Reduced motion has no such moving ink.
    shown: Option<(Kind, u64, bool, bool, Option<(u64, u32)>)>,
    next: Option<f64>,
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
impl LayerHudTimer {
    pub(super) fn poll(&mut self, hud: &LevelHud, now: f64, visible: bool, reduced: bool, steam: bool)
        -> (bool, Option<Duration>)
    {
        let shown = hud.entry.filter(|_| visible && hud.alive(now))
            .map(|e| {
                let motion = (!reduced).then(|| {
                    if e.slides(steam) {
                        (e.pop_in.0.to_bits(), e.pop_in.1.to_bits())
                    } else {
                        (e.fade_in_start.to_bits(), 0)
                    }
                });
                (e.kind, e.last.to_bits(), reduced, steam, motion)
            });
        let dirty = self.shown != shown || self.next.is_some_and(|deadline| now >= deadline);
        if dirty {
            self.shown = shown;
            self.next = shown.and_then(|_| hud.next_frame(now, reduced, steam))
                .map(|wait| now + wait.as_secs_f64());
        }
        (dirty, self.next.map(|at| Duration::from_secs_f64((at - now).max(0.0))))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bigpicture::focus::Focus;

    fn volume(p: u8) -> Kind { Kind::Volume { percent: Some(p), muted: false, available: true } }

    #[test]
    fn w12_hardware_hud_has_room_for_each_native_text_step() {
        let screen = Rect::from_min_size(pos2(17.0, 8.0), vec2(420.0, 460.0));
        let mut last = 0.0;
        for pct in [100_u8, 110, 120, 130, 140, 150] {
            let r = level_rect_scaled(screen, Align2::RIGHT_TOP, f32::from(pct) / 100.0).unwrap();
            assert!(screen.contains_rect(r));
            assert!(r.height() > last);
            last = r.height();
        }
    }

    #[test]
    fn w47_narrow_hardware_card_keeps_the_full_value_at_scaled_size() {
        let ctx = Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let (_, value, percent) = volume(100).display();
        assert_eq!(value, "100%");
        assert_eq!(percent, Some(100));
        let screen = Rect::from_min_size(pos2(5.0, 5.0), vec2(160.0, 160.0));
        let area = Rect::from_min_size(pos2(20.0, 20.0), vec2(52.0, 35.0));
        let color = egui::Color32::WHITE;
        for scale in [1.0, 1.25, 1.42, 1.5] {
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() },
                |ui| paint_level_text(ui.painter(), area, area.center().y,
                    "Brightness long label", &value, FontId::proportional(14.0 * scale), color, true));
            textures.finish(&mut out);
            let mut ink = Vec::new();
            let mut found = false;
            for clipped in &out.shapes {
                if let egui::Shape::Text(text) = &clipped.shape {
                    let rect = text.galley.rect.translate(text.pos.to_vec2());
                    assert!(area.expand(0.5).contains_rect(rect));
                    assert!(clipped.clip_rect.expand(0.5).contains_rect(rect));
                    if text.galley.text() == "100%" {
                        assert!(!text.galley.elided);
                        assert!(text.galley.num_vertices > 0);
                        assert!(area.expand(0.5).contains_rect(text.visual_bounding_rect()));
                        found = true;
                    } else {
                        assert_ne!(text.galley.text(), "00%");
                    }
                    assert!(!ink.iter().any(|previous: &Rect| previous.intersect(rect).is_positive()));
                    ink.push(rect);
                }
            }
            assert!(found, "readout must remain whole rather than clipped");
        }
    }

    #[test]
    fn latest_level_extends_without_stacking_and_respects_motion_and_qam() {
        let mut h = LevelHud::default();
        h.show(volume(0), 0.0);
        assert_eq!(h.alpha(0.0, false, false), Some(0.0));
        assert_eq!(h.alpha(0.0, true, false), Some(1.0));
        assert!((h.alpha(0.075, false, false).unwrap() - 0.5).abs() < 0.001);
        h.show(volume(5), 1.0);
        assert_eq!(h.entry.unwrap().start, 0.0);
        assert_eq!(h.entry.unwrap().kind, volume(5));
        assert!((h.alpha(2.65, false, false).unwrap() - 0.5).abs() < 0.001);
        assert_eq!(h.alpha(2.65, true, false), Some(1.0));
        assert_eq!(h.alpha(2.65, true, true), None);
        assert_eq!(h.alpha(2.8, false, false), None);
        assert_eq!(h.alpha(2.8, true, false), None);
        let mute = Kind::Volume { percent: Some(0), muted: true, available: true };
        let missing = Kind::Volume { percent: None, muted: true, available: false };
        assert_eq!(volume(0).display().1, "0%");
        assert_eq!(mute.display().1, t!("Muted"));
        assert_eq!(missing.display().1, t!("Audio backend unavailable"));
        let unsupported = Kind::Brightness { percent: Some(73), available: false };
        assert_eq!(unsupported.display().1, t!("Backlight unavailable"));
        assert_eq!(unsupported.display().2, None);
        assert_eq!(missing.display().2, None);
        h.show(Kind::Brightness { percent: Some(60), available: true }, 3.0);
        assert_eq!(h.entry.unwrap().start, 3.0);
        h.needs_audio_refresh(5.0);
        assert!(h.entry.is_none());
        assert!(h.next_frame(5.0, false, false).is_none());
    }

    #[test]
    fn m53z_same_tick_alternation_rearms_new_motion_not_retired_timer() {
        let brightness = |p| Kind::Brightness { percent: Some(p), available: true };
        let mute = Kind::Volume { percent: Some(100), muted: true, available: true };
        for (steam, first, other) in [
            (true, mute, brightness(100)), (true, brightness(100), mute),
            (false, mute, brightness(0)), (false, brightness(0), mute),
        ] {
            for reduced in [false, true] {
                let mut h = LevelHud::default();
                let mut timer = LayerHudTimer::default();
                let status = SystemStatus { volume_percent: Some(100), volume_muted: true,
                    brightness_percent: Some(100), can_set_volume: true,
                    can_set_brightness: true, ..Default::default() };
                h.show_for(&status, first, 0.0);
                assert!(timer.poll(&h, 0.0, true, reduced, steam).0);
                h.show_for(&status, first, 1.0); // repeat the capped current value
                assert_eq!(h.entry.unwrap().start, 0.0);
                let prior = timer.poll(&h, 1.0, true, reduced, steam);
                assert!(prior.0 && prior.1.unwrap() > Duration::from_secs(1));
                // A burst can be delivered in one sampled ROOT tick, between
                // passive polls. The final kind, percent and last time match
                // the prior rendered card, but its inbound motion is new.
                h.show_for(&status, other, 1.0);
                h.show_for(&status, first, 1.0);
                let card = h.entry.unwrap();
                assert_eq!((card.kind, card.start, card.last), (first, 1.0, 1.0));
                if card.slides(steam) {
                    assert_eq!(card.volume_hidden(1.0), 1.0);
                } else {
                    assert_eq!(card.fade_alpha(1.0), 0.0);
                }
                let tick = timer.poll(&h, 1.0, true, reduced, steam);
                if reduced {
                    assert!(!tick.0, "identical immediate ink needs no duplicate notification");
                    assert_eq!(tick.1, prior.1);
                } else {
                    assert_eq!(tick, (true, Some(super::super::frame_pacer::NATIVE_120HZ_INTERVAL)),
                        "identical last/value must not park a newly started entrance behind a retired deadline");
                }
                assert!(!timer.poll(&h, 1.0, true, reduced, steam).0);
                h.show_for(&status, first, 1.0);
                assert!(!timer.poll(&h, 1.0, true, reduced, steam).0, "identical repeated value does not restart motion");

                // Hiding the volume/key HUD removes its card without
                // destroying the independent newer brightness/volume timer.
                assert_eq!(timer.poll(&h, 1.05, false, reduced, steam), (true, None));
                h.show_for(&status, other, 1.1);
                assert_eq!(timer.poll(&h, 1.1, true, reduced, steam).0, true);
                assert!(h.alive(2.8)); // the superseded card's original expiry
                assert!(timer.poll(&h, 2.8, true, reduced, steam).1.is_some());
                let expires = 1.1 + LIFETIME;
                assert_eq!(timer.poll(&h, expires, true, reduced, steam), (true, None));
                assert_eq!(timer.poll(&h, expires + 0.01, true, reduced, steam), (false, None));
            }
        }
    }

    #[test]
    fn m53z_alternating_scaled_hud_uses_one_slot_and_truthful_current_ink() {
        let theme = ui::Theme::default();
        let stable_owner = Id::unique("m53z-stable-input-owner");
        for dpr in [1.0, 1.42, 1.50] {
            for factor in [1.0, 1.42, 1.50] {
                let ctx = Context::default();
                let screen = Rect::from_min_size(pos2(13.25, 23.75), vec2(210.0, 370.0));
                let mut hud = LevelHud::default();
                let mut timer = LayerHudTimer::default();
                let mut textures = crate::test_textures::FrameTextures::default();
                let mut s = SystemStatus { volume_percent: Some(100), volume_muted: true,
                    brightness_percent: Some(0), can_set_volume: true,
                    can_set_brightness: true, ..Default::default() };
                hud.observe(&s, 0.0, false);
                for (time, bright, value, muted, hidden) in [
                    (0.1, false, 100, true, false), (0.2, true, 0, true, false),
                    (0.3, false, 95, false, true), (0.4, true, 100, false, false),
                    (0.5, false, 100, false, false), (0.6, true, 100, false, false),
                    (0.7, false, 0, true, false),
                ] {
                    if bright { s.brightness_percent = Some(value); }
                    else { s.volume_percent = Some(value); s.volume_muted = muted; }
                    let kind = if bright { Kind::brightness(&s) } else { Kind::volume(&s) };
                    hud.show_for(&s, kind, time);
                    hud.observe(&s, time, false);
                    assert_eq!(hud.entry.unwrap().kind, kind);
                    assert_eq!(hud.entry.unwrap().last, time);
                    let want = kind.display();
                    let mut raw = egui::RawInput { screen_rect: Some(screen), ..Default::default() };
                    raw.viewports.get_mut(&egui::ViewportId::ROOT).unwrap().native_pixels_per_point = Some(dpr);
                    let mut slot = None;
                    let mut output = ctx.run_ui(raw, |ui| {
                        publish_native_passive_text_factor(ui.ctx(), factor);
                        ui.ctx().memory_mut(|m| m.request_focus(stable_owner));
                        assert_eq!(timer.poll(&hud, time, !hidden, true, true).0, true);
                        hud.paint_frame(ui.ctx(), &theme, time, true, hidden, true);
                        slot = crate::shell::level_hud_exclusion(ui.ctx());
                        assert_eq!(ui.ctx().memory(|m| m.focused()), Some(stable_owner));
                    });
                    textures.finish(&mut output);
                    if hidden {
                        assert!(slot.is_none());
                        assert!(!output.shapes.iter().any(|shape| matches!(&shape.shape, egui::Shape::Text(t) if t.galley.text() == want.1)));
                        continue;
                    }
                    let slot = slot.expect("same pass occupied slot");
                    assert!(screen.contains_rect(slot));
                    let mut value_count = 0;
                    let mut inks = Vec::new();
                    let mut rail = None;
                    let mut fill = None;
                    for shape in output.shapes {
                        match &shape.shape {
                            egui::Shape::Text(text) if shape.clip_rect.intersect(slot).is_positive() => {
                                let ink = text.visual_bounding_rect();
                                assert!(shape.clip_rect.expand(0.5).contains_rect(ink));
                                assert!(slot.expand(0.5).contains_rect(ink));
                                assert!(!inks.iter().any(|old: &Rect| old.intersect(ink).is_positive()));
                                inks.push(ink);
                                if text.galley.text() == want.1 {
                                    value_count += 1;
                                    assert!(!text.galley.elided);
                                }
                            }
                            egui::Shape::Rect(r) if r.fill == SpPalette::GREYNEUTRAL_6 => rail = Some(r.rect),
                            egui::Shape::Rect(r) if r.fill == SpPalette::BLUE_8 => fill = Some(r.rect),
                            _ => {}
                        }
                    }
                    assert_eq!(value_count, 1);
                    let rail = rail.expect("one current rail");
                    assert!(!inks.iter().any(|r| r.intersect(rail).is_positive()));
                    if let Some(pct) = want.2.filter(|pct| *pct > 0) {
                        assert!((fill.unwrap().width() - rail.width() * f32::from(pct) / 100.0).abs() < 0.001);
                    } else {
                        assert!(fill.is_none());
                    }
                }
            }
        }
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    #[test]
    fn m53z_same_tick_external_output_replacement_rearms_only_new_card() {
        use super::super::system::{Output, Target};
        let output = |serial| Output { target: Target::Wire { id: 7, serial, name: "fixture-sink".into() },
            label: "Same display name".into() };
        let mut h = LevelHud::default();
        let mut timer = LayerHudTimer::default();
        let mut s = SystemStatus { volume_percent: Some(100), volume_muted: true,
            can_set_volume: true, brightness_percent: Some(100), can_set_brightness: true,
            ..Default::default() };
        s.controls.current = Some(output(10));
        h.observe(&s, 0.0, false);
        h.show_for(&s, Kind::volume(&s), 0.0);
        assert!(timer.poll(&h, 0.0, true, false, true).0);
        s.controls.pending_audio = true;
        h.show_for(&s, Kind::volume(&s), 1.0);
        assert!(timer.poll(&h, 1.0, true, false, true).1.unwrap() > Duration::from_secs(1));
        assert_eq!(h.pending_volume_key, Some(LevelTarget::Volume(output(10))));
        // Same node ID, same reported value, same time, but new serial. The
        // preceding write is no longer a witness for the current sink.
        s.controls.current = Some(output(11));
        s.controls.pending_audio = false;
        h.show_for(&s, Kind::volume(&s), 1.0);
        h.observe(&s, 1.0, false);
        assert_eq!(h.target, Some(LevelTarget::Volume(output(11))));
        assert_eq!(h.entry.unwrap().start, 1.0);
        assert!(h.pending_volume_key.is_none());
        assert_eq!(timer.poll(&h, 1.0, true, false, true),
            (true, Some(super::super::frame_pacer::NATIVE_120HZ_INTERVAL)));
        h.observe(&s, 1.01, false);
        assert_eq!(h.entry.unwrap().last, 1.0);
        // An unavailable/switching route retires current numeric ink; a
        // later baseline from the new route must not replay the old mute.
        s.controls.switching = true;
        h.observe(&s, 1.02, false);
        assert_eq!(timer.poll(&h, 1.02, true, false, true), (true, None));
        s.controls.switching = false;
        h.observe(&s, 1.03, false);
        assert_eq!(timer.poll(&h, 1.03, true, false, true), (false, None));
    }


    #[test]
    fn layer_timer_sleeps_through_residence_and_erases_once() {
        let mut h = LevelHud::default();
        let mut timer = LayerHudTimer::default();
        h.show(volume(15), 0.0);
        assert_eq!(timer.poll(&h, 0.0, true, false, true), (true, Some(super::super::frame_pacer::NATIVE_120HZ_INTERVAL)));
        assert!(!timer.poll(&h, 0.008, true, false, true).0);
        assert_eq!(h.next_frame(0.149, false, false), Some(Duration::from_millis(1)));
        assert_eq!(h.next_frame(0.15, false, false), Some(Duration::from_millis(1350)));
        assert_eq!(h.next_frame(0.219, false, true), Some(Duration::from_millis(1)));
        assert_eq!(timer.poll(&h, 0.22, true, false, true), (true, Some(Duration::from_millis(1360))));
        assert!(!timer.poll(&h, 1.0, true, false, true).0);
        assert!(!timer.poll(&h, 1.5, true, false, true).0);
        assert!(timer.poll(&h, 1.58, true, false, true).0);
        assert_eq!(h.next_frame(1.799, false, true), Some(Duration::from_millis(1)));
        assert_eq!(timer.poll(&h, 1.8, true, false, true), (true, None));
        assert_eq!(timer.poll(&h, 2.0, true, false, true), (false, None));
    }

    #[test]
    fn w45_parked_root_clock_survives_empty_hud_expiry_and_stale_root_tick() {
        let mut h = LevelHud::default();
        let at = Instant::now();
        let sec = Duration::from_secs;
        let root = 10.0;
        assert_eq!(h.presentation_time_at(root, at), 10.0);
        assert!(h.needs_audio_refresh(root));
        assert_eq!(h.presentation_time_at(root, at + sec(4)), 14.0);
        assert!(h.needs_audio_refresh(root)); // no card, stale ROOT sample
        h.publish_at(volume(25), 14.0, at + sec(4));
        let t = h.presentation_time_at(root, at + sec(5));
        assert_eq!(t, 15.0);
        assert!(h.alive(t));
        assert!(h.needs_audio_refresh(root)); // stale ROOT cannot retire fresh card
        assert!(h.entry.is_some());
        let t = h.presentation_time_at(root, at + sec(6));
        assert_eq!(t, 16.0);
        assert!(!h.needs_audio_refresh(root));
        assert!(h.entry.is_none());
        assert_eq!(h.presentation_time_at(root, at + sec(8)), 18.0);
        assert!(h.needs_audio_refresh(root)); // expiry did not reset 4s deadline
        assert_eq!(h.presentation_time_at(20.0, at + sec(9)), 20.0);
        assert_eq!(h.presentation_time_at(root, at + sec(10)), 21.0);
        // Invalid raw samples cannot poison a valid running projection.
        assert_eq!(h.presentation_time_at(f64::INFINITY, at + sec(11)), 22.0);
        h.show_for(&SystemStatus::default(), volume(30), root);
        assert_eq!(h.entry.unwrap().last, 22.0); // fresh key, stale ROOT
        assert!(h.needs_audio_refresh(root));
    }

    #[test]
    fn w45_active_level_layer_uses_native_budget_but_never_spins_at_rest() {
        use super::super::frame_pacer::NATIVE_120HZ_INTERVAL as frame;
        let mut h = LevelHud::default();
        let mut timer = LayerHudTimer::default();
        h.show(volume(40), 0.0);
        assert_eq!(timer.poll(&h, 0.0, true, false, true), (true, Some(frame)));
        assert!(!timer.poll(&h, 0.004, true, false, true).0);
        assert!(timer.poll(&h, 1.0 / 120.0, true, false, true).0);
        assert!(timer.poll(&h, 2.0 / 120.0, true, false, true).0);
        assert!(timer.poll(&h, VOLUME_SLIDE, true, false, true).0);
        // Resident indicator and root ticks must not cause high-rate copies.
        for n in 1..=120 {
            assert!(!timer.poll(&h, VOLUME_SLIDE + f64::from(n) / 120.0,
                true, false, true).0);
        }
        assert_eq!(timer.poll(&h, 1.58, true, false, true), (true, Some(frame)));
        assert_eq!(timer.poll(&h, 1.8, true, false, true), (true, None));
        assert_eq!(timer.poll(&h, 2.0, true, false, true), (false, None));
        h.show(Kind::Brightness { percent: Some(70), available: true }, 3.0);
        assert_eq!(timer.poll(&h, 3.0, false, false, true), (false, None));
        assert_eq!(timer.poll(&h, 3.0, true, false, true), (true, Some(frame)));
        assert_eq!(timer.poll(&h, 3.1, true, true, true).1,
            Some(Duration::from_millis(1700)));
    }

    #[test]
    fn reduced_hud_updates_on_receipts_not_ready_ticks_and_clears_at_expiry() {
        let mut h = LevelHud::default();
        let mut timer = LayerHudTimer::default();
        h.show(volume(0), 2.0);
        assert_eq!(timer.poll(&h, 2.0, true, true, false), (true, Some(Duration::from_millis(1800))));
        for n in 1..100 {
            assert!(!timer.poll(&h, 2.0 + f64::from(n) / 100.0, true, true, false).0);
        }
        h.show(volume(5), 3.0);
        assert!(timer.poll(&h, 3.0, true, true, false).0);
        assert!(timer.poll(&h, 3.1, true, true, true).0); // skin switch
        assert!(!timer.poll(&h, 3.8, true, true, true).0); // stale old expiry
        assert_eq!(timer.poll(&h, 4.8, true, true, true), (true, None));
        assert_eq!(h.next_frame(4.8, true, true), None);
        assert_eq!(timer.poll(&h, 4.9, false, true, true), (false, None));
    }

    #[test]
    fn scaled_level_hud_clears_all_four_notice_columns_and_portrait_edges() {
        for size in [vec2(1280.0, 720.0), vec2(640.0, 360.0), vec2(320.0, 640.0)] {
            let screen = Rect::from_min_size(pos2(43.0, 59.0), size);
            for anchor in [Align2::LEFT_TOP, Align2::RIGHT_TOP, Align2::LEFT_BOTTOM, Align2::RIGHT_BOTTOM] {
                let level = level_rect(screen, anchor).unwrap();
                assert!(screen.contains_rect(level));
                for offset in [0.0, 96.0, 192.0, 288.0] {
                    let card = super::super::steam_skin_overlay::compute_toast_rect_in_corner(screen, anchor, offset);
                    assert!(!level.intersect(card).is_positive());
                }
            }
        }
    }

    #[test]
    fn w120_volume_popin_keeps_position_when_reversing_and_brightness_uses_legacy_clock() {
        let mut h = LevelHud::default();
        h.show(volume(5), 0.0);
        // At CSS parameter 0.5: x=.305, y=.77375.
        let sample = VOLUME_SLIDE * 0.305;
        assert!((h.entry.unwrap().volume_hidden(sample) - 0.22625).abs() < 0.0001);
        let exit = LIFETIME - VOLUME_SLIDE + sample;
        let old = h.entry.unwrap().volume_hidden(exit);
        assert!((old - 0.77375).abs() < 0.0001);
        h.show(volume(10), exit);
        assert_eq!(h.entry.unwrap().volume_hidden(exit), old);
        h.show(volume(15), exit + sample);
        assert!((h.entry.unwrap().volume_hidden(exit + sample) - old * 0.22625).abs() < 0.0001);
        assert_eq!(h.entry.unwrap().volume_hidden(exit + VOLUME_SLIDE + 0.001), 0.0);
        h.show(Kind::Brightness { percent: Some(30), available: true }, 2.0);
        assert_eq!(h.next_frame(2.15, false, true), Some(Duration::from_millis(1350)));
    }

    #[test]
    fn w120_steam_volume_root_and_passive_frames_move_ink_not_the_surface() {
        let ctx = Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let theme = ui::Theme::default();
        let screen = Rect::from_min_size(egui::Pos2::ZERO, vec2(1024.0, 600.0));
        let mut h = LevelHud::default();
        h.show(volume(35), 0.0);
        let mut frame = |time, reduced, passive| {
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                if passive { h.paint_frame(ui.ctx(), &theme, time, reduced, false, true); }
                else { h.paint(ui.ctx(), &theme, time, reduced, false, true); }
            });
            textures.finish(&mut out);
            out.shapes.iter().find_map(|s| match &s.shape {
                egui::Shape::Rect(r) if r.fill == SpPalette::GREYNEUTRAL_2 && r.rect.height() == 44.0 =>
                    Some((r.rect, s.clip_rect)),
                _ => None,
            })
        };
        let _ = frame(0.0, false, false); // Initial entrance can be fully outside its clip.
        let (rest, clip) = frame(0.5, false, false).unwrap();
        for passive in [false, true] {
            let mid = VOLUME_SLIDE * 0.305;
            for (time, hidden) in [(mid, 0.22625), (LIFETIME - VOLUME_SLIDE + mid, 0.77375)] {
                let (ink, viewport) = frame(time, false, passive).unwrap();
                assert_eq!(viewport, clip);
                assert_eq!(ink.left(), rest.left());
                assert!((rest.top() - ink.top() - VOLUME_TRAVEL * hidden).abs() < 0.02);
                assert_eq!(frame(time, true, passive), Some((rest, clip)));
            }
            assert!(frame(LIFETIME, false, passive).is_none());
        }
    }

    #[test]
    fn external_changes_seed_then_notify_and_qam_presence_is_not_a_receipt() {
        let mut h = LevelHud::default();
        let mut s = SystemStatus { volume_percent: Some(0), brightness_percent: Some(40),
            can_set_brightness: true, can_set_volume: true, ..Default::default() };
        assert!(h.needs_audio_refresh(0.0));
        assert!(!h.needs_audio_refresh(0.1));
        h.observe(&s, 0.0, false);
        assert!(!h.alive(0.0));
        s.volume_muted = true;
        h.observe(&s, 0.3, false);
        assert_eq!(h.entry.unwrap().kind, Kind::volume(&s));
        s.brightness_percent = Some(45);
        h.observe(&s, 0.4, true);
        // QAM presence by itself cannot suppress a physical readback.
        assert!(h.alive(0.4));
        assert!(!h.same_target_slider_visible(&Context::default(), None, &s));
        h.observe(&s, 0.5, false);
        assert!(h.alive(0.5));
        s.brightness_percent = Some(50);
        h.observe(&s, 1.0, false);
        assert_eq!(h.entry.unwrap().kind, Kind::brightness(&s));
    }

    #[test]
    fn w52_invalid_level_is_unknown_and_recovery_reseeds_current_target() {
        assert_eq!(Kind::Volume { percent: Some(255), muted: true, available: true }.display().2, None);
        assert_eq!(Kind::Brightness { percent: Some(101), available: true }.display().2, None);
        for is_volume in [true,false] {
            let mut h=LevelHud::default();
            let mut s=SystemStatus { volume_percent:Some(34),brightness_percent:Some(40),
                can_set_volume:true,can_set_brightness:true,..Default::default() };
            let kind=|s: &SystemStatus| if is_volume { Kind::volume(s) } else { Kind::brightness(s) };
            h.observe(&s,0.0,false);
            h.show_for(&s,kind(&s),0.1);
            assert!(h.alive(0.1));
            if is_volume { s.volume_percent=Some(255); s.volume_muted=true; }
            else { s.brightness_percent=Some(101); }
            assert_eq!(kind(&s).display().2,None);
            h.observe(&s,0.2,false);
            assert!(h.entry.is_none());
            if is_volume { s.volume_percent=Some(100); s.volume_muted=false; }
            else { s.brightness_percent=Some(100); }
            h.observe(&s,0.25,false);
            assert!(h.entry.is_none(),"valid recovery must seed, not replay invalid baseline");
            if is_volume { s.volume_percent=Some(0); } else { s.brightness_percent=Some(0); }
            h.observe(&s,0.3,false);
            assert_eq!(h.entry.unwrap().kind.display().2,Some(0));
        }
    }

    #[test]
    fn w52_first_scaled_hardware_pass_paints_its_exact_current_safe_slot() {
        let ctx=Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let theme=ui::Theme::default();
        let mut h=LevelHud::default();
        h.show(volume(100),0.0);
        for (scale,origin,size) in [
            (1.0,pos2(17.0,8.0),vec2(640.0,420.0)),
            (1.5,pos2(31.0,21.0),vec2(420.0,380.0)),
        ] {
            let screen=Rect::from_min_size(origin,size);
            let mut reserved=None;
            let mut out=ctx.run_ui(egui::RawInput { screen_rect:Some(screen),..Default::default() },|ui| {
                let viewport=ui.ctx().content_rect();
                let footer=Rect::from_min_max(pos2(viewport.left(),viewport.bottom()-22.0),viewport.max);
                crate::shell::set_steam_chrome_footprint(ui.ctx(),footer,scale,None,false);
                reserved=h.publish_exclusion(ui.ctx(),0.25,false,true);
                let slot=reserved.unwrap();
                assert!(viewport.contains_rect(slot) && slot.bottom()<=footer.top());
                assert!((slot.height()-(44.0+18.0*(scale-1.0))).abs()<0.01);
                h.paint_frame(ui.ctx(),&theme,0.25,true,false,true);
            });
            textures.finish(&mut out);
            let slot=reserved.unwrap();
            assert!(out.shapes.iter().any(|shape| matches!(&shape.shape,egui::Shape::Rect(r)
                if r.fill==SpPalette::GREYNEUTRAL_2 && r.rect==slot && shape.clip_rect==slot)),
                "no delayed sizing pass or stale prior geometry");
            assert!(out.shapes.iter().any(|shape| matches!(&shape.shape,egui::Shape::Text(t)
                if t.galley.text()=="100%" && !t.galley.elided
                && slot.expand(0.5).contains_rect(t.visual_bounding_rect()))));
        }
    }

    #[test]
    fn w52_native_passive_level_hud_uses_this_pass_exclusion_and_ink() {
        let ctx = Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let theme = ui::Theme::default();
        let mut h = LevelHud::default();
        h.show(volume(100), 0.0);
        for ppp in [1.0_f32, 1.5] {
            let screen = Rect::from_min_size(pos2(7.25, 12.75), vec2(700.0, 450.0) / ppp);
            for factor in [Some(1.0), Some(1.5), None, Some(1.0)] {
                let mut raw = egui::RawInput { screen_rect: Some(screen), ..Default::default() };
                raw.viewports.get_mut(&egui::ViewportId::ROOT).unwrap().native_pixels_per_point = Some(ppp);
                let mut reserved = None;
                let mut out = ctx.run_ui(raw, |ui| {
                    if let Some(factor) = factor {
                        publish_native_passive_text_factor(ui.ctx(), factor);
                    }
                    let slot = h.publish_exclusion(ui.ctx(), 0.25, false, true).unwrap();
                    assert!(screen.contains_rect(slot));
                    assert!((slot.height() - (44.0 + 18.0 * (factor.unwrap_or(1.0) - 1.0))).abs() < 0.01);
                    assert!(crate::shell::steam_footer_safe_rect(ui.ctx()).is_none());
                    reserved = Some(slot);
                    h.paint_frame(ui.ctx(), &theme, 0.25, true, false, true);
                });
                textures.finish(&mut out);
                let slot = reserved.unwrap();
                assert!(out.shapes.iter().any(|shape| matches!(&shape.shape, egui::Shape::Rect(r)
                    if r.fill == SpPalette::GREYNEUTRAL_2 && r.rect == slot && shape.clip_rect == slot)));
                assert!(out.shapes.iter().any(|shape| matches!(&shape.shape, egui::Shape::Text(t)
                    if t.galley.text() == "100%" && !t.galley.elided
                    && slot.expand(0.5).contains_rect(t.visual_bounding_rect()))));
            }
        }
    }

    #[test]
    fn w52_level_hud_current_header_and_footer_resize_without_stale_slot() {
        for corner in [Align2::LEFT_TOP,Align2::RIGHT_TOP,Align2::LEFT_BOTTOM,Align2::RIGHT_BOTTOM] {
            for scale in [1.0,1.25,1.5] {
                let screen=Rect::from_min_size(pos2(17.0,23.0),vec2(540.0/scale,580.0/scale));
                let header=Rect::from_min_max(screen.min,pos2(screen.right(),screen.top()+74.0));
                let footer=Rect::from_min_max(pos2(screen.left(),screen.bottom()-60.0),screen.max);
                let safe=level_chrome_safe_rect(screen,Some(header),Some(footer));
                let hud=level_rect_scaled(safe,corner,scale).unwrap();
                assert!(safe.contains_rect(hud) && !hud.intersects(header) && !hud.intersects(footer));
                let larger_header=Rect::from_min_max(header.min,pos2(header.right(),header.bottom()+38.0));
                let changed=level_chrome_safe_rect(screen,Some(larger_header),Some(footer));
                let new=level_rect_scaled(changed,corner,scale).unwrap();
                assert!(changed.contains_rect(new));
                assert!(!new.intersects(larger_header) && !new.intersects(footer));
                // On departure the region is not retained; no synthetic
                // header is reserved by the pure calculation.
                assert_eq!(level_chrome_safe_rect(screen,None,None),screen);
                assert_eq!(level_rect_scaled(level_chrome_safe_rect(screen,None,None),corner,scale),
                    level_rect_scaled(screen,corner,scale));
            }
        }
    }

    #[test]
    fn w52_missing_level_receipt_retires_numeric_card_without_fake_zero_or_new_popup() {
        let missing = Kind::Volume { percent: None, muted: true, available: true };
        assert_eq!(missing.display().1, t!("Unavailable"));
        assert_eq!(missing.display().2, None);
        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(640.0, 400.0));
        for is_volume in [true, false] {
            let mut h = LevelHud::default();
            let mut timer = LayerHudTimer::default();
            let mut s = SystemStatus { volume_percent: Some(35), brightness_percent: Some(40),
                can_set_volume: true, can_set_brightness: true, ..Default::default() };
            h.observe(&s, 0.0, false);
            let kind = |s: &SystemStatus| if is_volume { Kind::volume(s) } else { Kind::brightness(s) };
            h.show_for(&s, kind(&s), 0.1);
            assert!(timer.poll(&h, 0.1, true, true, true).0);
            assert!(h.occupied_rect(screen, Align2::LEFT_TOP, 0.2).is_some());
            if is_volume {
                s.volume_percent = None;
                s.volume_muted = true; // retained nonoptional bool is not current evidence
            } else {
                s.brightness_percent = None;
            }
            h.observe(&s, 0.2, false);
            assert_eq!(timer.poll(&h, 0.2, true, true, true), (true, None));
            assert!(h.occupied_rect(screen, Align2::LEFT_TOP, 0.2).is_none());
            assert!(h.entry.is_none());

            // Readback recovery is a new baseline, never a stale value or a
            // spontaneous new popup. A following real change may notify.
            if is_volume { s.volume_percent = Some(62); s.volume_muted = false; }
            else { s.brightness_percent = Some(63); }
            h.observe(&s, 0.3, false);
            assert!(h.entry.is_none());
            assert_eq!(timer.poll(&h, 0.3, true, true, true), (false, None));
            if is_volume { s.volume_percent = Some(64); }
            else { s.brightness_percent = Some(65); }
            h.observe(&s, 0.4, false);
            assert_eq!(h.entry.unwrap().kind, kind(&s));
            assert!(timer.poll(&h, 0.4, true, true, true).0);
        }
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    #[test]
    fn w52_replaced_output_serial_retires_old_card_even_when_level_matches() {
        use super::super::system::{Output,Target};
        let output=|serial|Output { target:Target::Wire{id:7,serial,name:"fixture-sink".into()},
            label:"Fixture speakers".into() };
        let mut h=LevelHud::default();
        let mut timer=LayerHudTimer::default();
        let mut s=SystemStatus{volume_percent:Some(48),can_set_volume:true,..Default::default()};
        s.controls.current=Some(output(10));
        h.observe(&s,0.0,false);
        h.show_for(&s,Kind::volume(&s),0.1);
        assert!(timer.poll(&h,0.1,true,true,true).0);
        // Even identical node/name/percentage cannot reuse the old output serial.
        s.controls.current=Some(output(11));
        h.observe(&s,0.2,false);
        assert!(h.entry.is_none());
        assert_eq!(timer.poll(&h,0.2,true,true,true),(true,None));
        h.observe(&s,0.3,false);
        assert!(h.entry.is_none());
        s.volume_percent=Some(52);
        h.observe(&s,0.4,false);
        assert_eq!(h.entry.unwrap().kind.display().2,Some(52));
        assert_eq!(h.target.as_ref(),Some(&LevelTarget::Volume(output(11))));
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    #[test]
    fn w52_same_cached_level_route_does_not_survive_native_switch_or_backend_loss() {
        let mut h = LevelHud::default();
        let mut s = SystemStatus { volume_percent: Some(20), brightness_percent: Some(45),
            can_set_volume: true, can_set_brightness: true, ..Default::default() };
        h.observe(&s, 0.0, false);
        h.show_for(&s, Kind::volume(&s), 0.1);
        // Producer intentionally leaves the old report while the route is
        // switching. Pending action alone is not a fresh receipt.
        s.controls.switching = true;
        s.controls.pending_audio = true;
        assert_eq!(Kind::volume(&s).display().2, None);
        h.observe(&s, 0.2, false);
        assert!(h.entry.is_none());
        s.controls.switching = false;
        s.controls.pending_audio = false;
        h.observe(&s, 0.3, false);
        assert!(h.entry.is_none());
        h.show_for(&s, Kind::brightness(&s), 0.4);
        s.controls.unavailable = true;
        s.controls.pending_light = true;
        assert_eq!(Kind::brightness(&s).display().2, None);
        h.observe(&s, 0.5, false);
        assert!(h.entry.is_none());
        s.controls.unavailable = false;
        s.controls.pending_light = false;
        h.observe(&s, 0.6, false);
        assert!(h.entry.is_none());
    }

    #[test]
    fn w52_drag_receipts_and_keys_share_the_active_card_and_rollback() {
        for is_volume in [true, false] {
            let mut h = LevelHud::default();
            let mut s = SystemStatus {
                volume_percent: Some(35), brightness_percent: Some(35),
                can_set_volume: true, can_set_brightness: true, ..Default::default()
            };
            let kind = |pct, muted| if is_volume {
                Kind::Volume { percent: Some(pct), muted, available: true }
            } else {
                Kind::Brightness { percent: Some(pct), available: true }
            };
            h.observe(&s, 0.0, false);
            h.show_for(&s, kind(40, false), 0.1);

            // A matching completion must not feel like a second input.
            s.volume_percent = Some(40);
            s.brightness_percent = Some(40);
            h.observe(&s, 0.2, false);
            let card = h.entry.unwrap();
            assert_eq!(card.kind, kind(40, false));
            assert_eq!((card.start, card.last, card.pop_in), (0.1, 0.1, (0.1, 1.0)));
            assert_eq!((h.volume, h.light), (Some((40, false)), Some(40)));
            h.observe(&s, 0.25, false);
            assert_eq!(h.entry.unwrap().kind, kind(40, false));
            assert_eq!(h.entry.unwrap().last, 0.1);

            // Several real readbacks on the same lane advance the card;
            // simultaneous readbacks on the other lane must not cover it.
            for (at, level) in [(0.3, 47), (0.4, 52)] {
                s.volume_percent = Some(level);
                s.brightness_percent = Some(level);
                h.observe(&s, at, false);
                let card = h.entry.unwrap();
                assert_eq!(card.kind, kind(level, false));
                assert_eq!((card.start, card.last, card.pop_in), (0.1, at, (0.1, 1.0)));
            }

            // A failed key has not changed the real output. The key
            // preview must return to the current readback even though
            // the baseline did not move and the other lane changed.
            h.show_for(&s, kind(57, is_volume), 0.5);
            if is_volume {
                s.can_set_volume = false;
                s.brightness_percent = Some(70);
            } else {
                s.can_set_brightness = false;
                s.volume_percent = Some(70);
            }
            h.observe(&s, 0.6, false);
            let card = h.entry.unwrap();
            assert_eq!(card.kind, kind(52, false));
            assert_eq!((card.start, card.last), (0.1, 0.6));
            h.observe(&s, 0.7, false);
            assert_eq!(h.entry.unwrap().last, 0.6);

            // Once a completion is settled an independent change on the
            // other lane is not blocked, even if the old card is still up.
            if is_volume { s.brightness_percent = Some(71); }
            else { s.volume_percent = Some(71); }
            h.observe(&s, 0.8, false);
            let other = h.entry.unwrap();
            assert_ne!(std::mem::discriminant(&other.kind), std::mem::discriminant(&card.kind));
            assert_eq!(other.kind.display().2, Some(71));
            assert_eq!((other.start, other.last), (0.8, 0.8));

            // The retired card doesn't replay the discarded notice.
            h.observe(&s, 3.0, false);
            assert!(h.entry.is_none());
            if is_volume { s.brightness_percent = Some(72); }
            else { s.volume_percent = Some(72); }
            h.observe(&s, 3.1, false);
            assert_eq!(h.entry.unwrap().kind.display().2, Some(72));
        }
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    #[test]
    fn w52_pending_native_volume_does_not_replace_the_confirmed_baseline() {
        use super::super::system::{Output, Target};
        let mut h = LevelHud::default();
        let mut s = SystemStatus {
            volume_percent: Some(35), can_set_volume: true, ..Default::default()
        };
        let output = Output {
            target: Target::Wire { id: 7, serial: 10, name: "fixture-sink".into() },
            label: "Fixture speakers".into(),
        };
        s.controls.current = Some(output.clone());
        h.observe(&s, 0.0, false);
        s.controls.pending_audio = true;
        for (at, requested) in [(0.1, 40), (0.2, 45), (0.3, 50)] {
            s.volume_percent = Some(requested);
            h.show_for(&s, Kind::volume(&s), at);
            h.observe(&s, at, false);
            assert_eq!(h.volume, Some((35, false)));
            assert_eq!(h.entry.unwrap().start, 0.1);
        }
        s.controls.pending_audio = false;
        s.volume_percent = Some(35);
        s.can_set_volume = false;
        h.observe(&s, 0.4, false);
        let card = h.entry.unwrap();
        assert_eq!(card.kind, volume(35));
        assert_eq!((card.start, card.last), (0.1, 0.4));
        assert_eq!(h.target, Some(LevelTarget::Volume(output)));
    }


    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    #[test]
    fn w53_native_sidelane_receipt_cannot_replace_or_reopen_a_retired_card() {
        use super::super::system::{Output, Target};

        for select_brightness in [false, true] {
            let mut h = LevelHud::default();
            let mut s = SystemStatus {
                volume_percent: Some(95), brightness_percent: Some(100),
                can_set_volume: true, can_set_brightness: true, ..Default::default()
            };
            s.controls.current = Some(Output {
                target: Target::Wire { id: 7, serial: 10, name: "fixture-sink".into() },
                label: "Fixture speakers".into(),
            });
            h.observe(&s, 0.0, false);

            // Two short side-key previews (actual first write reaches 100%).
            // The producer keeps publishing projections until the latest
            // mute attempt settles, so the HUD still knows only 95% settled.
            s.controls.pending_audio = true;
            s.volume_percent = Some(100);
            h.show_for(&s, Kind::volume(&s), 0.1);
            s.volume_muted = true;
            h.show_for(&s, Kind::volume(&s), 0.2);
            assert_eq!(h.entry.unwrap().kind.display().2, Some(0));
            h.observe(&s, 0.3, false);
            assert_eq!(h.volume, Some((95, false)));
            if select_brightness {
                h.show_for(&s, Kind::brightness(&s), 1.2);
            }

            // Old mute write fails after its card expired or lost ownership.
            // Actual 100% is a distinct readback, not a new external change.
            s.controls.pending_audio = false;
            s.controls.audio_error = true;
            s.volume_muted = false;
            h.observe(&s, 2.2, false);
            assert_eq!(h.volume, Some((100, false)));
            if select_brightness {
                let card = h.entry.unwrap();
                assert_eq!(card.kind, Kind::brightness(&s));
                assert_eq!((card.start, card.last), (1.2, 1.2));
            } else {
                assert!(h.entry.is_none());
            }
            h.observe(&s, 2.3, false);
            assert_eq!(h.entry.map(|e| e.last), select_brightness.then_some(1.2));

            // Stop suppressing after the exact settled sample. A real
            // external mute at the same level can now produce a new card.
            s.controls.audio_error = false;
            s.volume_muted = true;
            h.observe(&s, 2.4, false);
            let card = h.entry.unwrap();
            assert_eq!(card.kind, Kind::volume(&s));
            assert_eq!(card.kind.display().2, Some(0));
            assert_eq!((card.start, card.last), (2.4, 2.4));
        }
    }

    #[test]
    fn m29e_qam_suppression_and_current_scaled_level_readback_do_not_own_focus() {
        let ctx = Context::default();
        let theme = ui::Theme::default();
        let id = Id::unique("synthetic-game-input-owner");
        let mut focus = Focus::default();
        focus.current = Some(id);
        let mut h = LevelHud::default();
        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(1920.0, 1080.0));
        for (i, (qam, percent, factor)) in [(false, 35, 1.0), (true, 40, 1.25),
            (true, 100, 1.5), (false, 100, 1.5), (true, 99, 1.25)].into_iter().enumerate()
        {
            let now = i as f64 * 0.1;
            h.show(volume(percent), now);
            let mut slot = None;
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                ui.ctx().memory_mut(|m| m.request_focus(id));
                publish_native_passive_text_factor(ui.ctx(), factor);
                h.paint_frame(ui.ctx(), &theme, now + 0.01, true, qam, true);
                slot = crate::shell::level_hud_exclusion(ui.ctx());
                assert_eq!(ui.ctx().memory(|m| m.focused()), Some(id));
            });
            crate::test_textures::finish_frame(&ctx, &mut out);
            assert_eq!(focus.current, Some(id));
            if qam {
                assert_eq!(slot, None);
                assert!(!out.shapes.iter().any(|shape| matches!(&shape.shape, egui::Shape::Text(t)
                    if t.galley.text().ends_with('%'))));
            } else {
                let slot = slot.unwrap();
                let value = format!("{percent}%");
                assert!(screen.contains_rect(slot));
                assert!(out.shapes.iter().any(|shape| matches!(&shape.shape, egui::Shape::Text(t)
                    if t.galley.text() == value.as_str() && slot.expand(0.5).contains_rect(t.visual_bounding_rect()))));
            }
        }
    }

    #[test]
    fn m47p_fading_hud_reverses_from_painted_opacity_without_restarting_on_repeat() {
        let brightness = |p| Kind::Brightness { percent: Some(p), available: true };
        for (steam, kind) in [
            (true, brightness as fn(u8) -> Kind),
            (false, brightness as fn(u8) -> Kind),
            (false, volume as fn(u8) -> Kind),
        ] {
            let ctx = Context::default();
            let theme = ui::Theme::default();
            let bg = if steam { SpPalette::GREYNEUTRAL_2 } else { theme.raised };
            let screen = Rect::from_min_size(pos2(13.0, 17.0), vec2(480.0, 320.0));
            let mut hud = LevelHud::default();
            let mut timer = LayerHudTimer::default();
            let paint = |h: &LevelHud, time, reduced| {
                let mut slot = None;
                let mut out = ctx.run_ui(egui::RawInput {
                    screen_rect: Some(screen), ..Default::default()
                }, |ui| {
                    publish_native_passive_text_factor(ui.ctx(), 1.5);
                    h.paint_frame(ui.ctx(), &theme, time, reduced, false, steam);
                    slot = crate::shell::level_hud_exclusion(ui.ctx());
                });
                crate::test_textures::finish_frame(&ctx, &mut out);
                let colors: Vec<_> = out.shapes.iter().filter_map(|shape| match &shape.shape {
                    egui::Shape::Rect(rect) if Some(rect.rect) == slot && rect.rect == shape.clip_rect =>
                        Some(rect.fill),
                    _ => None,
                }).collect();
                assert_eq!(colors.len(), usize::from(slot.is_some()));
                colors.first().copied()
            };

            hud.show(kind(95), 0.0);
            hud.show(kind(100), 0.06);
            hud.show(kind(100), 0.08); // another capped press does not restart entrance
            assert_eq!(hud.entry.unwrap().start, 0.0);
            assert_eq!(paint(&hud, 0.1, false), Some(bg.gamma_multiply(2.0 / 3.0)));
            let reverse = 0.08 + LIFETIME - FADE_OUT * 0.5;
            let fading = paint(&hud, reverse, false);
            assert_eq!(fading, Some(bg.gamma_multiply(0.5)));
            assert_ne!(fading, Some(bg));

            hud.show(kind(95), reverse);
            assert_eq!(paint(&hud, reverse, false), fading,
                "reversal must keep this frame's opacity (steam={steam}, {:?})", kind(95));
            assert_eq!(paint(&hud, reverse, true), Some(bg), "reduced motion stays immediate");
            assert_eq!(timer.poll(&hud, reverse, true, false, steam),
                (true, Some(super::super::frame_pacer::NATIVE_120HZ_INTERVAL)));
            hud.show(kind(90), reverse + 0.03);
            assert_eq!(paint(&hud, reverse + 0.03, false), Some(bg.gamma_multiply(0.7)));
            assert_eq!(paint(&hud, reverse + 0.09, false), Some(bg));
            assert!(timer.poll(&hud, reverse + 0.09, true, false, steam).0);
            assert!(!timer.poll(&hud, reverse + 0.10, true, false, steam).0,
                "the resumed animation must sleep while resident");
            let end = reverse + 0.03 + LIFETIME;
            assert!(paint(&hud, end - 0.01, false).is_some());
            assert!(paint(&hud, end, false).is_none());
            assert_eq!(timer.poll(&hud, end, true, false, steam), (true, None));
            assert_eq!(timer.poll(&hud, end + 0.01, true, false, steam), (false, None));
        }
    }

    #[test]
    fn m47p_scaled_paint_preserves_complete_clamped_mute_and_unmuted_readouts() {
        let theme = ui::Theme::default();
        let mute = Kind::Volume { percent: Some(100), muted: true, available: true };
        let bright = |p| Kind::Brightness { percent: Some(p), available: true };
        let label_font = t!("Volume");
        assert_ne!(t!("Muted"), "0%");
        for factor in [1.0_f32, 1.42, 1.5] {
            for dpr in [1.0_f32, 1.5] {
                let ctx = Context::default();
                let screen = Rect::from_min_size(pos2(13.25, 23.75), vec2(210.0, 370.0));
                let stable_input_owner = Id::unique(("level-hud-input-owner", factor.to_bits()));
                let mut hud = LevelHud::default();
                let states = [
                    (0.0, volume(95), "95%", Some(95)),
                    (0.05, volume(100), "100%", Some(100)),
                    (0.10, volume(100), "100%", Some(100)),
                    (0.15, mute, t!("Muted"), Some(0)),
                    (0.20, volume(100), "100%", Some(100)),
                    (0.25, volume(95), "95%", Some(95)),
                    (0.30, volume(0), "0%", Some(0)),
                    (0.35, bright(100), "100%", Some(100)),
                    (0.40, bright(95), "95%", Some(95)),
                ];
                for (now, kind, expected, pct) in states {
                    let status = SystemStatus {
                        volume_percent: Some(100), brightness_percent: Some(100),
                        can_set_volume: true, can_set_brightness: true, ..Default::default()
                    };
                    hud.show_for(&status, kind, now);
                    assert_eq!(kind.display().2, pct);
                    let mut raw = egui::RawInput { screen_rect: Some(screen), ..Default::default() };
                    raw.viewports.get_mut(&egui::ViewportId::ROOT).unwrap().native_pixels_per_point
                        = Some(dpr);
                    let mut slot = None;
                    let mut out = ctx.run_ui(raw, |ui| {
                        publish_native_passive_text_factor(ui.ctx(), factor);
                        ui.ctx().memory_mut(|memory| memory.request_focus(stable_input_owner));
                        hud.paint_frame(ui.ctx(), &theme, now, true, false, true);
                        slot = crate::shell::level_hud_exclusion(ui.ctx());
                        assert_eq!(ui.ctx().memory(|memory| memory.focused()), Some(stable_input_owner));
                    });
                    crate::test_textures::finish_frame(&ctx, &mut out);
                    let slot = slot.unwrap();
                    let mut readouts = 0;
                    let mut ink = Vec::new();
                    let mut rail = None;
                    let mut fill = None;
                    let mut icon_slot = None;
                    let mut icon_lines = 0;
                    for shape in &out.shapes {
                        // The HUD icon has its own clip, not just a nominal
                        // position next to ink that was laid out underneath it.
                        let clip = shape.clip_rect;
                        if clip.is_positive() && clip.width() < 20.0 && slot.contains_rect(clip) {
                            assert_eq!(*icon_slot.get_or_insert(clip), clip);
                            assert!(clip.expand(0.5).contains_rect(shape.shape.visual_bounding_rect()));
                            if matches!(&shape.shape, egui::Shape::LineSegment { .. }) {
                                icon_lines += 1;
                            }
                        }
                        match &shape.shape {
                            egui::Shape::Text(text) if shape.clip_rect.intersect(slot).is_positive() => {
                                let bounds = text.visual_bounding_rect();
                                assert!(text.galley.num_vertices > 0);
                                assert!(slot.expand(0.5).contains_rect(bounds));
                                assert!(shape.clip_rect.expand(0.5).contains_rect(bounds));
                                assert!(!ink.iter().any(|r: &Rect| r.intersect(bounds).is_positive()));
                                ink.push(bounds);
                                if text.galley.text() == expected {
                                    readouts += 1;
                                    assert!(!text.galley.elided);
                                } else {
                                    let label = if matches!(kind, Kind::Volume { .. }) {
                                        label_font
                                    } else { t!("Brightness") };
                                    assert!(label.starts_with(text.galley.text().trim_end_matches('…')));
                                }
                            }
                            egui::Shape::Rect(r) if r.fill == SpPalette::GREYNEUTRAL_6 =>
                                rail = Some(r.rect),
                            egui::Shape::Rect(r) if r.fill == SpPalette::BLUE_8 =>
                                fill = Some(r.rect),
                            _ => {}
                        }
                    }
                    assert_eq!(readouts, 1, "one complete truthful readout at {factor}/{dpr}: {kind:?}");
                    let rail = rail.unwrap();
                    let icon_slot = icon_slot.expect("the appropriate HUD glyph must actually be painted");
                    assert!(ink.iter().all(|r| !r.intersect(icon_slot).is_positive()));
                    assert!(!icon_slot.intersect(rail).is_positive());
                    let expected_lines = match kind {
                        Kind::Volume { muted: true, .. } => 2, // muted X
                        Kind::Brightness { .. } => 8, // sun rays
                        Kind::Volume { .. } => 0, // speaker waves are paths, not a muted X
                    };
                    assert_eq!(icon_lines, expected_lines);
                    assert!(!ink.iter().any(|r| r.intersect(rail).is_positive()));
                    if let Some(pct) = pct.filter(|&p| p > 0) {
                        let fill = fill.unwrap();
                        assert_eq!(fill.min, rail.min);
                        assert!((fill.width() - rail.width() * f32::from(pct) / 100.0).abs() < 0.001);
                    } else {
                        assert!(fill.is_none(), "muted at stored 100% cannot paint a full rail");
                    }
                }
            }
        }
    }

    #[test]
    fn both_skins_are_paint_only_and_leave_launcher_and_egui_focus_unchanged() {
        let ctx = Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let theme = ui::Theme::default();
        let row = Id::unique("focused-game");
        let mut focus = Focus::default();
        focus.current = Some(row);
        let mut h = LevelHud::default();
        h.show(volume(35), 0.0);
        for steam in [false, true] {
            let mut out = ctx.run_ui(egui::RawInput {
                screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, vec2(640.0, 360.0))),
                ..Default::default()
            }, |ui| {
                ui.ctx().memory_mut(|m| m.request_focus(row));
                let before = ui.ctx().memory(|m| m.focused());
                assert_eq!(before, Some(row));
                h.paint(ui.ctx(), &theme, 0.5, false, false, steam);
                assert_eq!(before, ui.ctx().memory(|m| m.focused()));
            });
            textures.finish(&mut out);
            assert_eq!(focus.current, Some(row));
        }
    }
}

#[cfg(test)]
#[test]
fn w11_brightness_failure_corrects_announced_value_even_if_baseline_did_not_change() {
    let mut hud = LevelHud::default();
    let mut status = SystemStatus { brightness_percent: Some(37), can_set_brightness: true,
        ..Default::default() };
    hud.observe(&status, 1.0, false);
    assert!(hud.entry.is_none());
    hud.show(Kind::Brightness { percent: Some(42), available: true }, 2.0);
    assert_eq!(hud.light, Some(37));
    status.can_set_brightness = false;
    hud.observe(&status, 2.2, false);
    let reply = hud.entry.unwrap();
    assert_eq!(reply.kind, Kind::Brightness { percent: Some(37), available: true });
    assert_eq!(reply.last, 2.2);
    hud.observe(&status, 2.3, false);
    assert_eq!(hud.entry.unwrap().last, 2.2);
    hud.show(Kind::Brightness { percent: Some(42), available: true }, 3.0);
    status.brightness_percent = Some(42);
    hud.observe(&status, 3.1, false);
    assert_eq!(hud.entry.unwrap().last, 3.0);
}
