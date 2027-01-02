//! Home's three BigArt nodes. Texture readiness, not repeated focus polling,
//! starts the cross-fade. The hidden preload node never adds a shape.
use super::{HomeCarouselCard, gap15, home_hero_uri, home_scene_paint, primitives};
use egui::{
    Color32, Context, Id, Mesh, Rect, TextureHandle, Ui,
    load::{ImagePoll, LoadError, SizedTexture, TexturePoll},
    vec2,
};
use model::AppId;
use std::time::Duration;
use ui::widgets::{parse_sized, sized_url};

#[path = "home_hero_custom.rs"]
mod custom;

const PERIOD: f64 = 25.0;
// The BigArt keyframes last 300ms. The separate 500ms CSS transition
// isn't an additional phase of a carousel switch.
const FADE: f64 = 0.300;
// Only a short, visible two-layer switch needs display-rate sampling. Keep
// the existing low cadence for the much longer CSS-style slow push.
const SWITCH_FRAME: Duration = Duration::from_nanos(8_333_333);
const PAN_FRAME: Duration = Duration::from_millis(33);
// After a neutral-focus hold, a gap this long cannot be a normal visible
// fade or pan step (even the slower cadence would have drawn 30 frames).
const NEUTRAL_RESUME_GAP: f64 = 1.0;

fn repaint_delay(fade: bool, pan_elapsed: Option<f64>, clip_due: Option<Duration>) -> Option<Duration> {
    let pan = pan_elapsed.filter(|&elapsed| elapsed < 2.0 * PERIOD)
        .map(|elapsed| PAN_FRAME.min(Duration::from_secs_f64(2.0 * PERIOD - elapsed)));
    // A clip can provide shorter frame delays than the display can present.
    // Sample the current PTS each draw; don't spin through unseen samples.
    let clip = clip_due.map(|delay| delay.max(SWITCH_FRAME));
    [fade.then_some(SWITCH_FRAME), pan, clip].into_iter().flatten().min()
}
// Speculative neighbors are not presentation work. Revisit a stable demand
// periodically (including a saturated decoder), not on every 120Hz UI pass.
const WARM_INTERVAL: f64 = 0.125;
// The visible bytes cache keeps transient failures for 120 seconds. Allow one
// bounded recheck on a normal foreground draw, not a Hero repaint loop.
const HELD_RESIZE_RETRY_AFTER: f64 = 120.0;

#[derive(Clone)]
struct Art {
    app: AppId,
    uri: String,
    texture: SizedTexture,
    // Custom frames already retain their handle. Shared stills borrow from
    // the same bounded cache that allocated them, for each drawing pass.
    _owner: Option<TextureHandle>,
}

impl Art {
    fn retain_for_pass(&self, ctx: &Context) -> bool {
        gap15::registered_hero_source_current(&self.uri)
            && (self._owner.is_some()
                || crate::image_cache::retain_linear_still_for_pass(ctx, &self.uri, self.texture.id))
    }

    fn same_source(&self, next: &Self) -> bool {
        self.app == next.app && match (self._owner.is_some(), next._owner.is_some()) {
            // The custom cache transfers its GPU handle only for equal URI
            // and source digest. A changed version at the same path is new art.
            (true, true) => self.uri == next.uri && self.texture.id == next.texture.id,
            (false, false) => same_still_source(&self.uri, &next.uri),
            _ => false,
        }
    }
}

fn same_still_source(old_uri: &str, new_uri: &str) -> bool {
    old_uri == new_uri
        || parse_sized(old_uri).zip(parse_sized(new_uri)).is_some_and(
            |((old, old_cover, _, _), (new, new_cover, _, _))| !old_cover && !new_cover && old == new,
        )
}

// A terminal miss must not show the previous app. Remember just enough to
// recognize a direct reversal to that same still-resident source, without
// keeping a GPU handle or treating the snapshot as a presentation layer.
#[derive(Clone)]
struct FailedRetarget {
    app: AppId,
    missed: AppId,
    uri: String,
    texture: SizedTexture,
    custom: bool,
    elapsed: f64,
}

impl FailedRetarget {
    fn matches(&self, art: &Art) -> bool {
        if self.app != art.app || self.custom != art._owner.is_some() {
            return false;
        }
        if self.custom {
            return self.uri == art.uri && self.texture.id == art.texture.id;
        }
        same_still_source(&self.uri, &art.uri)
    }

    fn leased_still(&self, ctx: &Context, app: AppId) -> Option<Art> {
        if self.custom || self.app != app {
            return None;
        }
        let art = Art {
            app,
            uri: self.uri.clone(),
            texture: self.texture,
            _owner: None,
        };
        art.retain_for_pass(ctx).then_some(art)
    }
}

// The request identity is the Home owner/visit (Scene.scope), app, and full
// source+bucket. The serial separates demand changes even within one visit.
#[derive(Clone, PartialEq, Eq)]
struct HeldUpgrade {
    scope: Id,
    app: AppId,
    demand: String,
    uri: String,
    generation: u64,
    retried: bool,
}

#[derive(Clone)]
struct FailedHeldResize {
    request: HeldUpgrade,
    retry_at: Option<f64>,
}

fn held_resize_retry_at(error: &LoadError, raw_now: f64) -> Option<f64> {
    let LoadError::Loading(detail) = error else { return None };
    // The bytes loader reports HTTP failures in this format. Do not infer
    // recoverability from an opaque decode, owner, format, or policy error.
    let code = detail.strip_prefix("HTTP ")?.split_whitespace().next()?;
    (raw_now.is_finite() && matches!(code, "408" | "429" | "500" | "502" | "503" | "504"))
        .then_some(raw_now + HELD_RESIZE_RETRY_AFTER)
}

// SizedLoader keys the literal URI, but parses '+' on each decimal dimension
// without changing the source, decoded size, aspect, or network URL. Reserve
// this alternate spelling for Home-held upgrades so reaping one cannot forget
// a canonical-sized texture/decoder entry that Library or Details also uses.
// Keep the public/canonical spelling on normal focused and preload lookups.
pub(super) fn home_upgrade_cache_uri(demand: &str) -> String {
    let (prefix, pixels) = demand.rsplit_once(',').expect("held resize has a sized URI");
    let (w, h) = pixels.split_once('x').expect("held resize has a dimension pair");
    format!("{prefix},+{w}x+{h}")
}

// The native resume monitor can publish a new generation while Home has no
// intervening paint (suspend, resume or monitor replacement). This read-only
// boundary is distinct from the carousel visit and does not invalidate art.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct MotionBoundary {
    wake: u64,
    #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
    input: Option<crate::odin_resume::InputStamp>,
}

fn motion_boundary(ctx: &Context) -> (MotionBoundary, bool) {
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    {
        let input = ctx.data(|d| d.get_temp::<crate::odin_resume::Input>(Id::NULL));
        let stamp = input.as_ref().map(crate::odin_resume::Input::stamp);
        // No I/O or new wake source: honor the existing monitor's admission.
        let blocked = input.as_ref().zip(stamp)
            .is_some_and(|(input, stamp)| !input.accepts(stamp));
        (MotionBoundary {
            wake: crate::odin_resume::recovery::global_wake_epoch(),
            input: stamp,
        }, blocked)
    }
    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
    { let _ = ctx; (MotionBoundary::default(), false) }
}

#[derive(Clone, Copy)]
struct WarmProbe {
    app: AppId,
    size: egui::Vec2,
    density: f32,
    animated: bool,
    at: f64,
}

#[derive(Clone, Copy, Default)]
struct MotionPreference {
    presented_animate: bool,
    snap_due: bool,
}

impl MotionPreference {
    fn resolve(&mut self, requested: bool, owns_surface: bool) -> (bool, bool) {
        if !owns_surface {
            // An obscured Home can still draw its exact frozen blend behind
            // the overlay; it may not consume the static preference edge.
            self.snap_due |= !requested && self.presented_animate;
            return (self.presented_animate, false);
        }
        let resume_after_snap = requested && std::mem::take(&mut self.snap_due);
        self.snap_due = false;
        self.presented_animate = requested && !resume_after_snap;
        (self.presented_animate, resume_after_snap)
    }
}

/// Home's visit owns the cache interest, but only its current paint demand
/// owns completion wakes. Demotion does not forget shared decoded pixels.
#[derive(Clone, Default)]
struct StockPaintVisit {
    visit: crate::sized_images::HomeStockVisit,
    demand: Option<(AppId, String)>,
}

impl StockPaintVisit {
    fn retire(&mut self) {
        if self.demand.take().is_some() {
            self.visit.retire();
            self.visit = Default::default();
        }
    }

    fn matches(&self, app: AppId, uri: &str) -> bool {
        self.demand.as_ref().is_some_and(|(owner, key)| *owner == app && key == uri)
    }

    fn poll<T>(&mut self, ctx: &Context, app: AppId, uri: &str, f: impl FnOnce() -> T) -> T {
        if !self.matches(app, uri) {
            self.retire();
            self.demand = Some((app, uri.to_owned()));
        }
        self.visit.poll(ctx, uri, f)
    }
}

#[derive(Clone, Default)]
struct Scene {
    scope: Option<Id>,
    stock_visit: StockPaintVisit,
    seen: Option<(egui::ViewportId, u64)>,
    selection: Option<(AppId, usize)>,
    // The last sampled motion time is held while focus is outside the carousel.
    sample_time: Option<f64>,
    raw_time: Option<f64>,
    boundary: Option<MotionBoundary>,
    paused_at: Option<f64>,
    neutral_resume_pending: bool,
    sampled_motion: bool,
    preference: MotionPreference,
    direction: i8,
    // These clocks belong to the admitted texture, not the pending selection.
    // A tip back to resident art resumes its current pose instead of resetting
    // the slow push; newly ready art always enters from its first frame.
    focused_at: f64,
    focus_away_at: Option<f64>,
    // An offscreen selection reversal cannot consume the clip's new clock
    // anchor. Retire this marker only when that scene actually presents.
    clip_reanchor: bool,
    active: Option<Art>,
    inactive: Option<Art>,
    failed_retarget: Option<FailedRetarget>,
    transition_at: f64,
    // Latched for this two-layer transition. A sampled time or a loaded
    // texture does not imply the incoming masked mesh had any visible ink.
    incoming_presented: bool,
    // Already-visible swaps own their geometry; pending focus moves must not
    // rewrite the outgoing layer's zoom or reverse its direction mid-flight.
    outgoing_elapsed: f64,
    transition_direction: i8,
    preloaded: Option<String>,
    warm_probe: Option<WarmProbe>,
    held_upgrade: Option<HeldUpgrade>,
    failed_held_resize: Option<FailedHeldResize>,
    upgrade_generation: u64,
}
fn key() -> Id {
    Id::unique("steam-home-bigart-motion")
}

pub(super) fn clear(ctx: &Context) {
    custom::clear(ctx);
    if let Some(mut state) = ctx.data_mut(|d| d.remove_temp::<Scene>(key())) {
        state.stock_visit.retire();
        state.clear_held_upgrade(ctx);
        // Preload uses the ordinary cache key; a different view may share it.
        // Drop Home's reference, not the other consumer's global texture.
    }
}

pub(super) fn backdrop_in_use(ctx: &Context, uri: &str) -> bool {
    ctx.data(|d| d.get_temp::<Scene>(key()))
        .is_some_and(|scene| scene.keeps_uri(uri))
}

/// Home can unmount without drawing another Home frame. A single end-of-pass
/// observer releases owner-scoped art when that viewport no longer draws Home.
/// The observer itself never requests a repaint.
fn mark_home_pass(ctx: &Context) {
    let marker = Id::unique("steam-home-bigart-lifecycle-installed");
    if ctx.data(|d| d.get_temp::<bool>(marker)).unwrap_or(false) {
        return;
    }
    ctx.data_mut(|d| d.insert_temp(marker, true));
    ctx.on_end_pass(
        "steam-home-bigart-lifecycle",
        std::sync::Arc::new(|ui| {
            let ctx = ui.ctx();
            if ctx.will_discard() {
                return;
            }
            let viewport = ctx.viewport_id();
            let pass = ctx.cumulative_pass_nr();
            let absent = ctx.data(|d| {
                d.get_temp::<Scene>(key())
                    .and_then(|s| s.seen)
                    .is_some_and(|(owner, seen)| owner == viewport && seen != pass)
            });
            if absent {
                clear(ctx);
                super::clear_home_backdrop_cache(ctx, None, None);
            }
        }),
    );
}

// CSS ease is x(t)=Bezier(.25,.25), y(t)=Bezier(.1,1).
fn ease(t: f32) -> f32 {
    css_bezier(t, 0.25, 0.1, 0.25)
}

// CSS ease/ease-in share an endpoint control y of 1. Keep the Hero's
// established solver; the tab painter supplies its independently measured curve.
pub(super) fn css_bezier(t: f32, x1: f32, y1: f32, x2: f32) -> f32 {
    if t <= 0.0 || t >= 1.0 {
        return t.clamp(0.0, 1.0);
    }
    let cubic = |s: f32, a, b| {
        3.0 * (1.0 - s) * (1.0 - s) * s * a + 3.0 * (1.0 - s) * s * s * b + s * s * s
    };
    let (mut lo, mut hi) = (0.0, 1.0);
    for _ in 0..16 {
        let m = (lo + hi) * 0.5;
        if cubic(m, x1, x2) < t {
            lo = m
        } else {
            hi = m
        }
    }
    cubic((lo + hi) * 0.5, y1, 1.0)
}

fn zoom(t: f64) -> f32 {
    let phase = if t < PERIOD {
        t.max(0.0) / PERIOD
    } else {
        (2.0 - t / PERIOD).max(0.0)
    };
    1.0 + 0.1 * ease(phase as f32)
}
#[derive(Clone, Copy)]
struct SwitchLayer {
    scale: f32,
    dx_css: f32,
    alpha: f32,
}

impl SwitchLayer {
    const SETTLED: Self = Self {
        scale: 1.0,
        dx_css: 0.0,
        alpha: 1.0,
    };
}

fn switch_layers(elapsed: f64, direction: i8) -> (SwitchLayer, SwitchLayer) {
    let p = crate::bigpicture::ui_motion::cubic_bezier_steam_focus(
        (elapsed / FADE).clamp(0.0, 1.0) as f32,
    );
    // Both incoming selectors declare transform twice: the final scale
    // wins. Only the outgoing selector combines translation and scale.
    let incoming = SwitchLayer {
        scale: 1.0 + 0.03 * (1.0 - p),
        dx_css: 0.0,
        alpha: p,
    };
    let outgoing = SwitchLayer {
        scale: 1.0 + 0.08 * p,
        dx_css: -32.0 * f32::from(direction) * p,
        alpha: 1.0 - p,
    };
    (incoming, outgoing)
}

fn art_mesh(
    art: &Art,
    rect: Rect,
    clip: Rect,
    zoom: f32,
    css: f32,
    layer: SwitchLayer,
) -> Option<Mesh> {
    let SwitchLayer {
        scale,
        dx_css,
        alpha,
    } = layer;
    let x = if css.is_finite() { dx_css * css } else { 0.0 };
    if alpha <= 0.0 {
        return None;
    }
    let size = rect.size() * zoom;
    let anchored = Rect::from_min_size(rect.left_bottom() - vec2(0.0, size.y), size);
    let transformed =
        Rect::from_center_size(anchored.center() + vec2(x, 0.0), anchored.size() * scale);
    let mut mesh =
        home_scene_paint::big_art_mesh(art.texture.id, art.texture.size, transformed, rect, clip)?;
    if alpha < 1.0 {
        for v in &mut mesh.vertices {
            v.color = Color32::from_white_alpha((v.color.a() as f32 * alpha).round() as u8);
        }
    }
    mesh.vertices.iter().any(|v| v.color.a() > 0).then_some(mesh)
}

fn held_resize_uri(uri: &str, logical_size: egui::Vec2, density: f32) -> Option<String> {
    let (source, cover, had_width, had_height) = parse_sized(uri)?;
    if cover || !logical_size.is_finite() || logical_size.x <= 0.0 || logical_size.y <= 0.0 {
        return None;
    }
    let demand = home_hero_uri(source, logical_size, density);
    let (_, _, width, height) = parse_sized(&demand)?;
    if width <= had_width && height <= had_height {
        return None;
    }
    // On aspect-ratio changes retain the resident bucket in the other dimension.
    Some(sized_url(source, vec2(width.max(had_width) as f32, height.max(had_height) as f32), false))
}

fn usable_hero_texture(texture: SizedTexture) -> bool {
    texture.size.is_finite() && texture.size.x > texture.size.y && texture.size.y > 0.0
}

impl Scene {
    fn index(&self, cards: &[HomeCarouselCard], focus: Option<usize>) -> Option<usize> {
        focus
            .filter(|&i| cards.get(i).is_some_and(|c| c.app_id != 0))
            .or_else(|| {
                self.selection
                    .and_then(|(id, _)| cards.iter().position(|card| card.app_id == id && id != 0))
            })
            .or_else(|| cards.iter().position(|card| card.app_id != 0))
    }

    fn reanchor_neutral_resume_gap(&mut self, now: f64, hold: bool, same_visible_composition: bool) {
        if !same_visible_composition || !now.is_finite() {
            self.neutral_resume_pending = false;
        } else if self.neutral_resume_pending && !hold && self.paused_at.is_none()
            && let Some(previous) = self.raw_time
        {
            let gap = now - previous;
            if gap > NEUTRAL_RESUME_GAP {
                // Absorb the gap once in the raw observer. The first return
                // already consumed the pause, so the logical clock below
                // would otherwise finish a blend/push that never presented.
                self.raw_time = Some(now);
            } else if gap > 0.0 {
                // Only a real advancing sample ends recovery. Repeated pass
                // timestamps and old samples do not retire the witness.
                self.neutral_resume_pending = false;
            }
        }
    }

    fn clock_scoped(&mut self, now: f64, hold: bool, boundary: MotionBoundary) -> f64 {
        if self.boundary.replace(boundary).is_some_and(|prior| prior != boundary) {
            // No Home paint is guaranteed during a real sleep or a monitor
            // transition. Never interpret that raw gap as visible motion.
            // Reanchor only the raw observer; retain the admitted layer and
            // its exact logical PTS/zoom/fade, including an in-flight blend.
            self.raw_time = now.is_finite().then_some(now);
        }
        self.clock(now, hold)
    }

    fn clock(&mut self, now: f64, hold: bool) -> f64 {
        // Keep a logical presentation timeline. A stale/out-of-order time
        // sample cannot rewind an admitted layer or count the same interval
        // twice. An invalid clock ends the segment, not the Hero.
        let raw = now.is_finite().then_some(now);
        let previous = self.raw_time;
        self.raw_time = raw.map(|t| previous.map_or(t, |last| last.max(t)));
        let mut sample = self.sample_time.unwrap_or(raw.unwrap_or(0.0));
        if hold {
            self.paused_at.get_or_insert(sample);
        } else if self.paused_at.take().is_none() {
            if let Some((last, next)) = previous.zip(self.raw_time) {
                let delta = next - last;
                if delta.is_finite() {
                    let advanced = sample + delta;
                    if advanced.is_finite() { sample = advanced; }
                }
            }
        }
        // Resume samples exactly the held pose; later fresh time progresses.
        // No anchor or transition rewrite at wake, decode, or occlusion.
        self.sample_time = Some(sample);
        sample
    }

    fn select(&mut self, id: AppId, index: usize, now: f64) {
        if self.failed_retarget.as_ref().is_some_and(|old| id != old.app && id != old.missed) {
            self.failed_retarget = None;
        }
        if self.selection.is_some_and(|(app, _)| app == id) {
            self.selection = Some((id, index));
            return;
        }
        if self.active.as_ref().is_some_and(|art| art.app == id) {
            if let Some(away) = self.focus_away_at.take() {
                self.focused_at += (now - away).max(0.0);
                self.clip_reanchor = true;
            }
        } else if self.active.is_some() {
            self.focus_away_at.get_or_insert(now);
        }
        self.direction = if self.selection.is_some_and(|(_, old)| index < old) {
            -1
        } else {
            1
        };
        self.selection = Some((id, index));
    }

    fn active_elapsed(&self, now: f64) -> f64 {
        (self.focus_away_at.unwrap_or(now) - self.focused_at).max(0.0)
    }

    fn active_zoom(&self, now: f64) -> f32 {
        if self.sampled_motion { zoom(self.active_elapsed(now)) } else { 1.0 }
    }

    fn outgoing_zoom(&self) -> f32 {
        zoom(self.outgoing_elapsed)
    }

    #[cfg(test)]
    fn retain_visible_layers(&mut self, ctx: &Context, app: AppId, animate: bool, now: f64) {
        self.retain_visible_layers_with_resident(ctx, app, animate, animate, now);
    }

    fn retire_custom_app(&mut self, ctx: &Context, app: AppId) {
        custom::invalidate_app(ctx, app);
        let affected = |a: &Art| a.app == app && (a._owner.is_some() || gap15::is_registered_hero_source(&a.uri));
        if self.active.as_ref().is_some_and(affected) {
            self.active = None;
            self.neutral_resume_pending = false;
            self.focus_away_at = None;
            self.clip_reanchor = false;
        }
        if self.inactive.as_ref().is_some_and(affected) { self.inactive = None; }
        if self.failed_retarget.as_ref().is_some_and(|a| a.app == app && (a.custom || gap15::is_registered_hero_source(&a.uri))) {
            self.failed_retarget = None;
        }
        if self.held_upgrade.as_ref().is_some_and(|a| a.app == app) || self.failed_held_resize.as_ref().is_some_and(|a| a.request.app == app) {
            self.clear_held_upgrade(ctx);
        }
        if self.warm_probe.as_ref().is_some_and(|a| a.app == app) {
            self.warm_probe = None;
            self.preloaded = None;
        }
    }

    /// A retained GPU handle/previous URI is not permission to paint a source
    /// that was removed or replaced while a fallback decode is still pending.
    fn retire_invalid_sources(&mut self, ctx: &Context) {
        let valid = |a: &Art| gap15::registered_hero_source_current(&a.uri)
            && (a._owner.is_none() || custom::is_current_frame(ctx, a.app, &a.uri, a.texture.id));
        if self.active.as_ref().is_some_and(|a| !valid(a)) {
            self.active = None;
            self.neutral_resume_pending = false;
            self.focus_away_at = None;
            self.clip_reanchor = false;
        }
        if self.inactive.as_ref().is_some_and(|a| !valid(a)) { self.inactive = None; }
        if self.preloaded.as_ref().is_some_and(|uri| !gap15::registered_hero_source_current(uri)) {
            self.preloaded = None;
            self.warm_probe = None;
        }
        if self.failed_retarget.as_ref().is_some_and(|a| !gap15::registered_hero_source_current(&a.uri)
            || (a.custom && !custom::is_current_frame(ctx, a.app, &a.uri, a.texture.id))) {
            self.failed_retarget = None;
        }
    }

    fn retain_visible_layers_with_resident(
        &mut self,
        ctx: &Context,
        app: AppId,
        keep_inactive: bool,
        keep_other_active: bool,
        now: f64,
    ) {
        if self.active.as_ref().is_some_and(|art| {
            (keep_other_active || art.app == app) && !art.retain_for_pass(ctx)
        }) {
            self.active = None;
        }
        if self.inactive.as_ref().is_some_and(|art| {
            !keep_inactive
                || (self.active.is_some() && now >= self.transition_at + FADE)
                || !art.retain_for_pass(ctx)
        }) {
            self.inactive = None;
        }
        if self.active.is_none() && let Some(old) = self.inactive.take() {
            // The incoming ID can be invalidated while away. The old fade's
            // deadline only applies if it still has a live incoming layer.
            // Restore the exact leased fallback at its frozen slow-push phase;
            // the currently selected AppID must supply a fresh ready texture.
            self.focused_at = now - self.outgoing_elapsed;
            self.focus_away_at = (old.app != app).then_some(now);
            // This outgoing texture has not sampled its custom clip since
            // the last actually visible active frame. Restoring the frozen
            // geometric pose must not advance its shared animation handle
            // through that unpainted interval on the first recovered frame.
            self.clip_reanchor = true;
            self.active = Some(old);
        }
    }

    fn custom_paint(&self, app: AppId, now: f64, moving: bool) -> custom::Paint {
        if !moving {
            return custom::Paint::Still;
        }
        let same_layer = self.active.as_ref().is_some_and(|a| a.app == app);
        let entering = !same_layer && self.active.is_some();
        let invisible = same_layer && self.inactive.is_some()
            && switch_layers(now - self.transition_at, self.transition_direction).0.alpha * 255.0 < 0.5;
        if entering || invisible {
            return custom::Paint::EntryPoster;
        }
        if !same_layer
            && let Some(old) = self.failed_retarget.as_ref().filter(|old| old.app == app && old.custom)
        {
            return custom::Paint::ResumeAfterMiss { elapsed: old.elapsed, texture: old.texture.id };
        }
        let elapsed = if same_layer {
            self.active_elapsed(now)
        } else {
            0.0
        };
        custom::Paint::Follow {
            elapsed,
            continuing: same_layer && !self.clip_reanchor,
            source: self.active.as_ref().filter(|a| a.app == app).map(|a| a.texture.id),
        }
    }

    fn custom_keep(&self) -> [Option<AppId>; 2] {
        [
            self.active.as_ref().map(|a| a.app).or_else(|| {
                self.failed_retarget.as_ref().filter(|a| a.custom).map(|a| a.app)
            }),
            self.inactive.as_ref().map(|a| a.app),
        ]
    }

    fn visible_active(&self, app: AppId, animate: bool) -> Option<&Art> {
        // Animated transitions may show outgoing art. A snap keeps it resident
        // for reuse, but neither its pixels nor its URI belong to the new focus.
        self.active.as_ref().filter(|art| animate || art.app == app)
    }

    fn permits_custom_completion_wake(&self, app: AppId, animate: bool, hold: bool) -> bool {
        // After lease validation, an old resident from another selection is
        // not a displayable static surface. Its presence must not suppress the
        // selected poster's one completion wake while focus is neutral.
        !hold || self.visible_active(app, animate).is_none()
    }

    fn keeps_uri(&self, uri: &str) -> bool {
        self.active.as_ref().is_some_and(|a| a.uri == uri)
            || self.inactive.as_ref().is_some_and(|a| a.uri == uri)
            // Home's backdrop LRU clears on a neutral frame. Let the bounded
            // shared texture cache, not that one-frame clear, retire the ID.
            || self.failed_retarget.as_ref().is_some_and(|a| !a.custom && a.uri == uri)
            || self.preloaded.as_deref() == Some(uri)
            || self.held_upgrade.as_ref().is_some_and(|u| u.uri == uri)
    }

    fn retire_held_upgrade(&mut self, ctx: &Context) -> Option<HeldUpgrade> {
        let old = self.held_upgrade.take()?;
        if self.stock_visit.matches(old.app, &old.uri) {
            self.stock_visit.retire();
        }
        if !self.keeps_uri(&old.uri) && !super::home_backdrop_retains(ctx, &old.uri) {
            ctx.forget_image(&old.uri);
        }
        Some(old)
    }

    fn clear_held_upgrade(&mut self, ctx: &Context) {
        self.retire_held_upgrade(ctx);
        self.failed_held_resize = None;
    }

    fn refresh_held_resolution(&mut self, ctx: &Context, size: egui::Vec2, raw_now: f64) {
        let demand = self.scope.zip(self.active.as_ref()
            .filter(|a| a._owner.is_none())
            .and_then(|a| held_resize_uri(&a.uri, size, ctx.pixels_per_point())
                .map(|uri| (a.app, uri))));
        let Some((scope, (app, demand))) = demand else {
            // Viewport shrank back to the resident bucket, or selected custom
            // art now owns this layer. Never poll a retired higher-bucket URI.
            self.clear_held_upgrade(ctx);
            self.stock_visit.retire();
            return;
        };
        let matches_demand = |u: &HeldUpgrade| u.scope == scope && u.app == app && u.demand == demand;
        let retry = match self.failed_held_resize.as_ref().filter(|f| matches_demand(&f.request)) {
            Some(f) if f.retry_at.is_some_and(|at| raw_now.is_finite() && raw_now >= at) => true,
            Some(_) => return,
            None => false,
        };
        if !self.held_upgrade.as_ref().is_some_and(matches_demand) {
            self.clear_held_upgrade(ctx);
            self.upgrade_generation = self.upgrade_generation.wrapping_add(1);
            let uri = home_upgrade_cache_uri(&demand);
            self.held_upgrade = Some(HeldUpgrade {
                scope, app, demand, uri, generation: self.upgrade_generation, retried: retry,
            });
        }
        let request = self.held_upgrade.as_ref().expect("one current demand").clone();
        let polled = self.stock_visit.poll(ctx, app, &request.uri, ||
            ctx.try_load_texture(&request.uri, egui::TextureOptions::LINEAR, Default::default()));
        if self.held_upgrade.as_ref() != Some(&request) {
            return;
        }
        match polled {
            Ok(TexturePoll::Ready { texture }) if usable_hero_texture(texture) => {
                // Swap only the surface. No present(), no reset of active/exit
                // geometry, and no catch-up on the frozen animation clock.
                let Some(art) = self.active.as_mut().filter(|a| a.app == app) else {
                    self.clear_held_upgrade(ctx);
                    return;
                };
                art.texture = texture;
                art.uri = request.uri;
                self.held_upgrade = None;
                self.failed_held_resize = None;
            }
            Ok(TexturePoll::Pending { .. }) => {}
            rejected => {
                let retry_at = match rejected {
                    Err(ref error) if !request.retried => held_resize_retry_at(error, raw_now),
                    _ => None, // Ready but invalid/portrait, unsupported, or retry already spent.
                };
                self.failed_held_resize = self.retire_held_upgrade(ctx)
                    .map(|request| FailedHeldResize { request, retry_at });
            }
        }
    }

    fn warm_due(&mut self, app: AppId, size: egui::Vec2, density: f32, animated: bool, now: f64) -> bool {
        if self.warm_probe.is_some_and(|prior|
            prior.app == app && prior.size == size && prior.density == density
                && prior.animated == animated && now >= prior.at && now - prior.at < WARM_INTERVAL)
        {
            return false;
        }
        self.warm_probe = Some(WarmProbe { app, size, density, animated, at: now });
        true
    }

    fn backdrop_uri(&self, picked: Option<String>) -> Option<String> {
        // Keep the displayed texture hot in Home's bounded cache. Rapid
        // pending choices must not evict the texture we still draw.
        self.active.as_ref().map(|a| a.uri.clone()).or(picked)
    }

    fn defers_retarget(&self, now: f64) -> bool {
        now < self.transition_at + FADE
            && self.inactive.is_some()
            && self.active.as_ref().is_some_and(|art|
                Some(art.app) != self.selection.map(|(app, _)| app))
    }

    #[cfg(test)]
    fn present(&mut self, next: Option<Art>, pending: bool, now: f64, moving: bool) {
        self.present_retiring(next, pending, now, moving, None);
    }

    fn present_retiring(
        &mut self,
        next: Option<Art>,
        pending: bool,
        now: f64,
        moving: bool,
        retiring: Option<(&Art, f64)>,
    ) {
        if !moving || now >= self.transition_at + FADE {
            self.inactive = None;
        } else if self.defers_retarget(now) {
            // A composited A→B swap cannot restart as solid B→C: B is
            // not solid yet. Finish this bounded swap, then sample *current*
            // focus again; never enqueue a stale ready result or third layer.
            return;
        }
        if let Some(next) = next {
            let return_elapsed = self.failed_retarget.take()
                .filter(|old| moving && self.active.is_none() && old.matches(&next))
                .map(|old| old.elapsed)
                .or_else(|| {
                    // A direct reversal can reuse the old pose only through
                    // this pass's validated retiring layer and exact source.
                    // Use its *pre-switch* anchor, not its exit slide/scale.
                    retiring
                        .filter(|(old, _)| moving && old.same_source(&next))
                        .map(|(_, elapsed)| elapsed)
                })
                .unwrap_or(0.0);
            let changed_source = self.active.as_ref().is_none_or(|old| !old.same_source(&next));
            if self.active.as_ref().is_none_or(|old| old.app != next.app) {
                if self.active.is_some() && moving {
                    self.outgoing_elapsed = if self.sampled_motion { self.active_elapsed(now) } else { 0.0 };
                    self.inactive = self.active.take();
                    self.transition_at = now;
                    self.incoming_presented = false;
                    self.transition_direction = self.direction;
                }
            }
            if changed_source {
                self.neutral_resume_pending = false;
                // Same-app artwork replacement is not a carousel switch.
                // Give its first frame a fresh clock without restarting any
                // already-admitted cross-fade or treating a resize as new art.
                self.focused_at = now - return_elapsed;
                self.focus_away_at = None;
            }
            self.active = Some(next);
            self.clip_reanchor = false;
        } else if !pending {
            // A real miss still clears. Preserve only the last painted
            // source/pose for an exact reversal; never paint it for the miss.
            if let (Some(old), Some((missed, _))) = (self.active.as_ref(), self.selection)
                && moving && self.sampled_motion && old.app != missed
            {
                self.failed_retarget = Some(FailedRetarget {
                    app: old.app,
                    missed,
                    uri: old.uri.clone(),
                    texture: old.texture,
                    custom: old._owner.is_some(),
                    elapsed: self.active_elapsed(now),
                });
            } else if self.active.is_some() || !moving {
                self.failed_retarget = None;
            }
            self.active = None;
            self.inactive = None;
            self.neutral_resume_pending = false;
            self.focus_away_at = None;
            self.clip_reanchor = false;
        }
    }
}

fn poll(
    ui: &Ui,
    rect: Rect,
    art: Option<gap15::PortraitArt<'_>>,
    app: AppId,
    paint: custom::Paint,
    keep: [Option<AppId>; 2],
    resident: Option<&Art>,
    mut stock_visit: Option<&mut StockPaintVisit>,
) -> (Option<Art>, Option<String>, bool, Option<Duration>) {
    let registered = gap15::registered_hero_url(art, app);
    if registered.is_none() {
        match custom::frame(ui.ctx(), art, app, paint, keep) {
        Ok(Some(custom::Frame { uri, handle, next_frame })) => {
            if let Some(visit) = stock_visit.as_deref_mut() { visit.retire(); }
            let tex = SizedTexture::from_handle(&handle);
            return (
                Some(Art {
                    app,
                    uri: uri.clone(),
                    texture: tex,
                    _owner: Some(handle),
                }),
                Some(uri),
                false,
                next_frame,
            );
        }
        Err(()) => {
            if let Some(visit) = stock_visit.as_deref_mut() { visit.retire(); }
            return (None, None, true, None);
        }
        Ok(None) => {}
        }
    }
    let (urls, stock_pending) = gap15::hero_lookup(ui, art, app, registered);
    if matches!(paint, custom::Paint::Preload { .. }) {
        // Decode only. TexturePoll would allocate a GPU handle for every
        // visited neighbor, even if it never becomes the selected Hero.
        // The image loader's LRU owns these canonical keys, which can be
        // shared with other views; do not forget them on a Home boundary.
        if !primitives::rect_is_finite(rect.intersect(ui.clip_rect())) {
            return (None, None, false, None);
        }
        for url in &urls {
            let uri = home_hero_uri(url, rect.size(), ui.ctx().pixels_per_point());
            match crate::sized_images::warm_load_image(ui.ctx(), &uri) {
                Ok(ImagePoll::Ready { image }) if image.size[0] > image.size[1] && image.size[1] > 0 =>
                    return (None, Some(uri), false, None),
                Ok(ImagePoll::Pending { .. }) => return (None, Some(uri), true, None),
                _ => {}
            }
        }
        return (None, None, stock_pending, None);
    }

    // A resident is admitted only for this exact AppID, after the per-pass
    // lease check. It is never used for a different app or changed source.
    let resident = resident.filter(|a| a.app == app && a._owner.is_none());
    let (texture, uri, pending) =
        poll_urls_with_resident(ui, rect, &urls, resident, stock_visit.map(|visit| (visit, app)));
    let ready = texture.zip(uri.as_ref()).map(|(texture, uri)| Art {
        app,
        uri: uri.clone(),
        texture,
        _owner: None,
    });
    let pending = pending || (ready.is_none() && stock_pending);
    (ready, uri, pending, None)
}

// Both the live motion renderer and the static mask test harness use the
// same candidate-probe order and texture validation.
pub(super) fn poll_urls(
    ui: &Ui,
    rect: Rect,
    urls: &[String],
) -> (Option<SizedTexture>, Option<String>, bool) {
    poll_urls_with_resident(ui, rect, urls, None, None)
}

fn poll_urls_with_resident(
    ui: &Ui,
    rect: Rect,
    urls: &[String],
    resident: Option<&Art>,
    mut visit: Option<(&mut StockPaintVisit, AppId)>,
) -> (Option<SizedTexture>, Option<String>, bool) {
    if !primitives::rect_is_finite(rect.intersect(ui.clip_rect())) {
        if let Some((visit, _)) = &mut visit { visit.retire(); }
        return (None, None, false);
    }
    let density = ui.ctx().pixels_per_point();
    for url in urls {
        let same_source = resident.filter(|art| {
            parse_sized(&art.uri).is_some_and(|(source, cover, _, _)|
                !cover && source == url.as_str())
        });
        let uri = if let Some(art) = same_source {
            // Never replace a verified larger bucket with a smaller one.
            // A growth on either axis must keep the other resident dimension.
            let Some(uri) = held_resize_uri(&art.uri, rect.size(), density) else {
                if let Some((visit, _)) = &mut visit { visit.retire(); }
                return (Some(art.texture), Some(art.uri.clone()), false);
            };
            uri
        } else {
            home_hero_uri(url, rect.size(), density)
        };
        let load = || ui.ctx().try_load_texture(&uri, egui::TextureOptions::LINEAR, Default::default());
        let polled = if let Some((visit, app)) = &mut visit {
            visit.poll(ui.ctx(), *app, &uri, load)
        } else {
            load()
        };
        match polled {
            Ok(TexturePoll::Ready { texture })
                if usable_hero_texture(texture) =>
            {
                return (Some(texture), Some(uri), false);
            }
            _ if same_source.is_some() => {
                // Growing the viewport is not an art/source change. A failed
                // or still-pending decode of the higher bucket must not clear
                // the actual leased frame (or interrupt its in-flight blend).
                let art = same_source.expect("current matching resident");
                return (Some(art.texture), Some(art.uri.clone()), false);
            }
            Ok(TexturePoll::Pending { .. }) => return (None, Some(uri), true),
            _ => {}
        }
    }
    if let Some((visit, _)) = visit { visit.retire(); }
    // An empty candidate list represents gap15's local probe pending.
    (None, None, urls.is_empty())
}

pub(super) fn power_saver() -> bool {
    #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
    {
        use crate::bigpicture::system::armada_power::{ArmadaPowerProfile, last_requested_profile};
        if last_requested_profile() == Some(ArmadaPowerProfile::Eco) {
            return true;
        }
    }
    // Software GL fallback must not continuously upload/pan Hero textures.
    static SOFTWARE: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *SOFTWARE.get_or_init(|| {
        std::env::var("LIBGL_ALWAYS_SOFTWARE")
            .ok()
            .is_some_and(|s| matches!(s.to_ascii_lowercase().as_str(), "1" | "true" | "yes"))
            || std::env::var("GALLIUM_DRIVER")
                .ok()
                .is_some_and(|s| matches!(s.as_str(), "llvmpipe" | "softpipe"))
    })
}

#[allow(clippy::too_many_arguments)]
pub(super) fn paint(
    ui: &Ui,
    rect: Rect,
    cards: &[HomeCarouselCard],
    focused_index: Option<usize>,
    sources: Option<gap15::PortraitArt<'_>>,
    now: f64,
    css: f32,
    visible: bool,
    foreground: bool,
    animate: bool,
    visit: u64,
    shapes: &mut Vec<egui::Shape>,
) -> Option<String> {
    let ctx = ui.ctx();
    let clip = ui.clip_rect();
    let scope = Id::new((
        ctx.viewport_id(),
        visit,
        sources.map(|(root, _, account)| (root, account)),
    ));
    mark_home_pass(ctx);
    let mut scene = ctx
        .data_mut(|d| d.remove_temp::<Scene>(key()))
        .unwrap_or_default();
    if scene.scope != Some(scope) {
        scene.stock_visit.retire();
        scene.clear_held_upgrade(ctx);
        custom::clear(ctx);
        super::clear_home_backdrop_cache(ctx, None, None);
        scene = Scene {
            scope: Some(scope),
            ..Default::default()
        };
    }
    scene.seen = Some((ctx.viewport_id(), ctx.cumulative_pass_nr()));
    if ctx.will_discard() {
        // A discarded sizing/layout pass never presents shapes on screen.
        // Do not advance the logical clock, consume pause/reduced-motion
        // edges, start decodes, or schedule repaints; keep the resident URI.
        let uri = scene.active.as_ref().map(|art| art.uri.clone());
        ctx.data_mut(|d| d.insert_temp(key(), scene));
        return uri;
    }
    let (viewport_hidden, window_unfocused, window_refocused) = ctx.input(|i| {
        let hidden = i.viewport().visible() == Some(false);
        let unfocused = !i.raw.focused
            || i.viewport().focused == Some(false)
            || i.events
                .iter()
                .any(|e| matches!(e, egui::Event::WindowFocused(false)));
        let refocused = i
            .events
            .iter()
            .any(|e| matches!(e, egui::Event::WindowFocused(true)));
        (hidden, unfocused, refocused)
    });
    let visible = visible
        && ui.is_visible()
        && !viewport_hidden
        && primitives::rect_is_finite(rect.intersect(clip));
    let foreground = foreground && visible && !window_unfocused;
    let (boundary, boundary_blocked) = motion_boundary(ctx);
    let focus = if boundary_blocked || !visible || !foreground {
        None
    } else {
        focused_index
    };
    let Some(index) = scene.index(cards, focus) else {
        scene.stock_visit.retire();
        scene.clear_held_upgrade(ctx);
        custom::clear(ctx);
        return None;
    };
    let app = cards[index].app_id;
    let owns_surface = visible && foreground && !boundary_blocked;
    let (animate, resume_motion_after_snap) = scene.preference.resolve(animate, owns_surface);
    // Motion is currently requested even on the single recovery pass that
    // retires a pre-preference fade and resets zoom to 1.0. Keep an existing
    // outgoing resident displayable and leased while a late target is still
    // pending so foreground return never flashes black for one frame.
    let allow_outgoing_resident = animate || resume_motion_after_snap;
    // The model can change while Home remains mounted. A removed game is no
    // longer eligible, even as an outgoing image held during a pending load.
    let still_listed = |id: AppId| cards.iter().any(|c| c.app_id != 0 && c.app_id == id);
    if !animate || scene.failed_retarget.as_ref().is_some_and(|old| !still_listed(old.app)) {
        scene.failed_retarget = None;
    }
    if scene.active.as_ref().is_some_and(|a| !still_listed(a.app)) {
        scene.active = None;
    }
    if scene
        .inactive
        .as_ref()
        .is_some_and(|a| !still_listed(a.app))
    {
        scene.inactive = None;
    }
    let hold = focus.is_none() || !visible || !foreground || boundary_blocked;
    if window_refocused && scene.raw_time.is_some() {
        // A parked background game or unfocused launcher can return without
        // painting an intervening held frame. Reanchor only the raw observer
        // so the first visible return frame preserves the held pose instead
        // of fast-forwarding the 25s slow push, crossfade, or clip PTS.
        scene.raw_time = now.is_finite().then_some(now);
    }
    let raw_now = now;
    // A queued third card can own focus while the previous two art layers
    // still own the visible blend. Returning to that same selection resumes
    // those layers' clock, not the wall time spent away.
    let same_visible_composition = owns_surface && animate && !window_refocused
        && scene.boundary == Some(boundary)
        && scene.selection.is_some_and(|(selected, _)| selected == app)
        && scene.active.as_ref().is_some_and(|art| art.app == app || scene.inactive.is_some());
    scene.reanchor_neutral_resume_gap(raw_now, hold, same_visible_composition);
    let now = scene.clock_scoped(now, hold || !animate, boundary);
    // Old selected stock may finish as warm data, but not as the visible
    // request from an abandoned card or a covered Home. The poll below
    // separately fences changes of source or physical bucket on the same app.
    if !owns_surface || scene.stock_visit.demand.as_ref().is_some_and(|(owner, _)| *owner != app) {
        scene.stock_visit.retire();
    }
    if !owns_surface {
        // Revoke the old completion witness before any hold/lease processing.
        custom::set_wake_allowed(ctx, false);
    }
    scene.select(app, index, now);
    // Consume successful readback even while covered. No new I/O or decode
    // is admitted here; old custom textures cannot survive a clear/replacement.
    let known_apps = [Some(app), scene.active.as_ref().map(|a| a.app), scene.inactive.as_ref().map(|a| a.app), scene.failed_retarget.as_ref().map(|a| a.app), scene.warm_probe.map(|a| a.app)];
    for changed in known_apps.into_iter().flatten() {
        if crate::local_art::take_hero_invalidation(ctx, changed) {
            scene.retire_custom_app(ctx, changed);
        }
    }
    if owns_surface && (scene.active.as_ref().is_some_and(|a| a.app == app && a._owner.is_some())
            || scene.inactive.as_ref().is_some_and(|a| a.app == app && a._owner.is_some()))
        && gap15::registered_hero_url(sources, app).is_some()
    {
        scene.retire_custom_app(ctx, app);
    }
    scene.retire_invalid_sources(ctx);
    if !visible {
        custom::retire_repaint(ctx);
        // Keep selection across scrolling below the Hero; a hidden pane
        // cannot consume a held upgrade and does not start or draw new art.
        scene.clear_held_upgrade(ctx);
        scene.warm_probe = None;
        // A hidden Home no longer consumes speculative art. Release only its
        // backdrop retention marker; the shared loader may still finish the
        // decode for a later foreground selection or another screen.
        scene.preloaded = None;
        let uri = scene
            .visible_active(app, allow_outgoing_resident)
            .map(|art| art.uri.clone());
        ctx.data_mut(|d| d.insert_temp(key(), scene));
        return uri;
    }
    let moving = animate && !hold;
    // Turning motion back on after an actual static presentation starts
    // from its visible 1.0 pose, not an earlier zoom cursor. Ordinary
    // occlusion leaves sampled_motion intact and resumes the held pose.
    if !animate {
        scene.sampled_motion = false;
    } else if moving && !scene.sampled_motion && let Some(active) = scene.active.as_ref() {
        scene.focused_at = now;
        // A pending selection can reveal the previously static resident as
        // an animated exit. Its visible 1.0 pose is also a fresh anchor.
        scene.focus_away_at = (active.app != app).then_some(now);
        scene.clip_reanchor = true;
    }
    if moving && !scene.incoming_presented
        && scene.inactive.as_ref().is_some_and(|old| old.app == app && old.retain_for_pass(ctx))
    {
        // Direct undo before the first incoming pixel: the outgoing artwork
        // is still exactly what is on screen. Let the ordinary lease recovery
        // below restore its frozen pan/clip anchor instead of flashing B first.
        scene.active = None;
    }
    // A direct reversal may use the retiring game's exact pre-switch pose
    // and (for stills) its resolution bucket. This one-pass candidate does
    // not add a layer or extend the finished blend. Revalidate its lease
    // before the current selection can use it.
    let retiring_selected = scene
        .inactive
        .as_ref()
        .filter(|art| {
            foreground && !boundary_blocked
                && art.app == app
                // A visible neutral focus may turn motion off during an
                // interrupted reversal. Keep the candidate through the snap,
                // but only poll with the exact live lease and source below.
                && (!animate || (!hold && now >= scene.transition_at + FADE))
        })
        .cloned();
    // Pin the exact visible IDs *before* a ready decode can allocate and
    // trim this pass's cache. Reject invalidated IDs, not just changed URIs.
    scene.retain_visible_layers_with_resident(ctx, app, animate, allow_outgoing_resident, now);
    // Decoder jobs may warm the bounded cache in the background, but a
    // covered/offscreen or preparing owner does not spend a completion repaint.
    // A static pending selection still needs its own ready poster; use the
    // exact displayability after retiring/validating the old leases.
    if !boundary_blocked && foreground {
        custom::set_wake_allowed(
            ctx,
            scene.permits_custom_completion_wake(app, allow_outgoing_resident, hold),
        );
    }
    // Non-card focus freezes the actually painted composition, even if the
    // last selected app is still pending behind a resident Hero.
    let selected_resident = scene.active.as_ref().is_some_and(|a| a.app == app);
    let deferred = moving && scene.defers_retarget(now);
    let mut clip_due = None;
    let picked = if boundary_blocked || !foreground {
        // A covered Home can initially have no active layer, or be resized
        // behind a drawer. Neither case starts selected/held/neighbor loads.
        // Preserve the actual painted composition during prepare, even if
        // the monitor changed between raw frames. Do not start another decode,
        // held resize or speculative neighbor while this admission is blocked.
        // Keep an existing resize ticket untouched: it may still be adopted
        // on return if the original demand is current.
        custom::retire_repaint(ctx);
        scene.active.as_ref().map(|a| a.uri.clone())
    } else if deferred {
        custom::retire_repaint(ctx);
        scene.stock_visit.retire();
        scene.clear_held_upgrade(ctx);
        // The selected app may be the outgoing one. A normal custom
        // poll writes into its retained frame's shared handle; postpone
        // that until this swap ends. Other candidates may decode only.
        if scene.inactive.as_ref().is_some_and(|a| a.app != app)
            && scene.warm_due(app, rect.size(), ctx.pixels_per_point(), true, now)
        {
            let _ = poll(
                ui, rect, sources, app, custom::Paint::Preload { animate: true },
                scene.custom_keep(), None, None,
            );
        }
        scene.active.as_ref().map(|a| a.uri.clone())
    } else if hold
        && (scene.visible_active(app, allow_outgoing_resident).is_some()
            || scene.failed_retarget.is_some())
    {
        // A held neutral composition cannot consume a failed return ticket.
        custom::retire_repaint(ctx);
        if selected_resident {
            scene.refresh_held_resolution(ctx, rect.size(), raw_now);
        } else {
            scene.stock_visit.retire();
            scene.clear_held_upgrade(ctx);
        }
        scene.active.as_ref().map(|a| a.uri.clone())
    } else {
        scene.clear_held_upgrade(ctx);
        let return_still = scene.failed_retarget.as_ref().and_then(|old| old.leased_still(ctx, app));
        let retiring = retiring_selected
            .as_ref()
            .filter(|art| art.retain_for_pass(ctx));
        let retiring_pose = retiring.map(|art| (art, scene.outgoing_elapsed));
        let resident = scene.active.as_ref().filter(|art| art.app == app)
            .or(retiring).or(return_still.as_ref());
        let (current, picked, pending, next_frame) = poll(
            ui,
            rect,
            sources,
            app,
            scene.custom_paint(app, now, moving),
            scene.custom_keep(),
            resident,
            Some(&mut scene.stock_visit),
        );
        // The poll can publish a replacement or confirmed miss. Do not keep
        // an outgoing/return ticket to that now-retired version.
        scene.retire_invalid_sources(ctx);
        let retiring_pose = retiring_pose.filter(|(a, _)| gap15::registered_hero_source_current(&a.uri)
            && (a._owner.is_none() || custom::is_current_frame(ctx, a.app, &a.uri, a.texture.id)));
        if !(hold && pending && current.is_none()) {
            clip_due = next_frame;
            scene.present_retiring(current, pending, now, moving, retiring_pose);
            if hold {
                scene.sampled_motion = false;
            }
        }
        picked
    };
    if !hold {
        scene.sampled_motion = moving;
    }
    scene.retain_visible_layers_with_resident(ctx, app, animate, allow_outgoing_resident, now);

    let active = scene.visible_active(app, allow_outgoing_resident);
    let mut incoming = SwitchLayer::SETTLED;
    let mut painted_direction = scene.direction;
    let outgoing = scene.inactive.as_ref();
    let mut painted_outgoing = false;
    if let Some(old) = outgoing {
        painted_direction = scene.transition_direction;
        let (enter, exit) = if active.is_some() {
            switch_layers(now - scene.transition_at, painted_direction)
        } else {
            // A hard invalidation can remove the incoming texture during a fade.
            // If an outgoing texture is still resident, don't fade it into a hole.
            (SwitchLayer::SETTLED, SwitchLayer::SETTLED)
        };
        incoming = enter;
        if let Some(mesh) = art_mesh(old, rect, clip, scene.outgoing_zoom(), css, exit) {
            painted_outgoing = true;
            shapes.push(egui::Shape::mesh(mesh));
            // At the first switch sample only the outgoing mesh may exist.
            if crate::bigpicture::paint::qa_paint_enabled() && css.is_finite() && css > 0.0 {
                let pass = ctx.cumulative_pass_nr();
                crate::bigpicture::qa_cover::hero_outgoing(
                    pass, painted_direction, exit.dx_css, exit.scale, exit.alpha,
                );
                tracing::info!(
                    pass = pass,
                    layer = "outgoing",
                    direction = painted_direction,
                    slide_css_px = exit.dx_css,
                    switch_scale = exit.scale,
                    alpha = exit.alpha,
                    "home_hero_mesh"
                );
            }
        }
    }
    let show_active = active.is_some();
    let mut painted_active = false;
    if let Some(active) = active {
        let z = scene.active_zoom(now);
        if let Some(mesh) = art_mesh(active, rect, clip, z, css, incoming) {
            painted_active = true;
            shapes.push(egui::Shape::mesh(mesh));
            if crate::bigpicture::paint::qa_paint_enabled() && css.is_finite() && css > 0.0 {
                crate::bigpicture::qa_cover::hero(
                    ctx.cumulative_pass_nr(),
                    active.app,
                    outgoing.map(|old| old.app),
                    z,
                    painted_direction,
                    incoming.alpha,
                    incoming.dx_css,
                );
            }
        }
    }
    let painted_selected = painted_active && active.is_some_and(|art| art.app == app);
    if moving {
        // Only the admitted, actually painted foreground composition supplies
        // a deadline. A pending/warm neighbor, occluded surface or neutral
        // focus cannot keep the Hero's rendering loop alive.
        let fade = outgoing.is_some() && show_active && (painted_active || painted_outgoing);
        let pan = painted_selected.then(|| scene.active_elapsed(now));
        let clip = painted_selected.then_some(clip_due).flatten();
        if let Some(delay) = repaint_delay(fade, pan, clip) {
            ctx.request_repaint_after(delay);
        }
    }
    if resume_motion_after_snap && !hold {
        // One visible snap completes the hidden preference transition. The
        // next normal focused pass starts a fresh motion anchor; never arm
        // a periodic timer while reduced, hidden, covered, or neutral.
        ctx.request_repaint();
    }
    // Do not let speculative neighbors spend the decoder's free permit
    // while the selected surface is still unavailable or fully transparent.
    let neighbor = (moving && !deferred && painted_active && active.is_some_and(|a| a.app == app))
        .then(|| index.checked_add_signed(isize::from(scene.direction)))
        .flatten()
        .and_then(|i| cards.get(i))
        .map(|c| c.app_id)
        .filter(|&n| n != 0 && n != app
            && !scene.active.as_ref().is_some_and(|a| a.app == n)
            && !scene.inactive.as_ref().is_some_and(|a| a.app == n));
    let uri = if show_active {
        scene.backdrop_uri(picked)
    } else if let Some(old) = outgoing {
        Some(old.uri.clone())
    } else {
        picked
    };
    // Do not forget earlier ink when a later crop rounds B to zero or a
    // drawer freezes the scene. A new transition clears its own witness.
    scene.incoming_presented |= outgoing.is_some() && painted_active;
    // A warm candidate never controls presentation. Re-query immediately on
    // AppID, viewport size or density change, otherwise use a bounded retry
    // cadence. Foreground selection and deferred retarget above are unaffected.
    if let Some(id) = neighbor {
        if scene.warm_due(id, rect.size(), ctx.pixels_per_point(), false, now) {
            scene.preloaded = poll(
                ui, rect, sources, id, custom::Paint::Preload { animate: false },
                scene.custom_keep(), None, None,
            ).1;
        }
    } else {
        // Canonical preload keys can have other consumers. Drop only our
        // marker: the shared loader owns the actual expiry.
        if !deferred {
            scene.warm_probe = None;
        }
        scene.preloaded = None;
    }
    let painted_blend = scene.inactive.is_some() && (painted_active || painted_outgoing);
    if hold && same_visible_composition && (painted_selected || painted_blend) {
        // A neutral focus on a still-visible Home may hold the admitted art.
        // Hidden, covered, reduced/static, and different-source paths never
        // acquire this extra return guard.
        scene.neutral_resume_pending = true;
    }
    ui.ctx().data_mut(|d| d.insert_temp(key(), scene));
    uri
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn m29yg_retired_custom_layer_cannot_survive_pending_fallback_or_reversal() {
        let ctx = Context::default();
        let art = |app, uri: &str, id| Art { app, uri: uri.into(),
            texture: SizedTexture { id: egui::TextureId::Managed(id), size: vec2(64.0,32.0) }, _owner: None };
        let old = art(42,"file:///aurora-local-art/m29yg-synthetic-retired",41);
        let other = art(43,"fixture:stock",42);
        let mut scene = Scene { selection: Some((42,0)), active: Some(old.clone()),
            inactive: Some(other.clone()), transition_at: 1.0,
            failed_retarget: Some(FailedRetarget { app: 42, missed: 43, uri: old.uri.clone(), texture: old.texture, custom: false, elapsed: 0.2 }),
            ..Default::default() };
        scene.retire_invalid_sources(&ctx);
        assert!(scene.active.is_none());
        assert!(scene.failed_retarget.is_none());
        assert_eq!(scene.inactive.as_ref().unwrap().app,43);
        scene.present(None,true,1.1,true); // selected fallback is pending, no old custom layer
        assert!(scene.active.is_none());
        assert!(scene.inactive.as_ref().is_none_or(|a| a.app != 42));
        scene.active = Some(other);
        scene.inactive = Some(old);
        scene.retire_custom_app(&ctx,42);
        assert!(scene.inactive.is_none());
        assert_eq!(scene.active.as_ref().unwrap().app,43);
    }

    #[test]
    fn m29yg_vertical_registered_candidate_falls_through_real_loader_pending_then_stock() {
        let ctx = Context::default();
        let fixture = std::sync::Arc::new(StillFixture::default());
        ctx.add_image_loader(fixture.clone());
        crate::image_cache::install_bounded_texture_loader(&ctx);
        let rect = Rect::from_min_size(egui::Pos2::ZERO, vec2(640.0,320.0));
        let custom = "fixture:vertical-custom".to_owned();
        let stock = "fixture:stock-hero".to_owned();
        let urls = vec![custom.clone(),stock.clone()];
        for ready in [false,true] {
            let mut output = ctx.run_ui(egui::RawInput { screen_rect: Some(rect), ..Default::default() }, |ui| {
                ui.set_clip_rect(rect);
                let custom_uri = home_hero_uri(&custom,rect.size(),ctx.pixels_per_point());
                let stock_uri = home_hero_uri(&stock,rect.size(),ctx.pixels_per_point());
                fixture.0.lock().unwrap().insert(custom_uri, Some(std::sync::Arc::new(egui::ColorImage::filled([16,64],Color32::WHITE))));
                fixture.set(&stock_uri,ready);
                let (texture,uri,pending) = poll_urls(ui,rect,&urls);
                assert_eq!(uri.as_deref(),Some(stock_uri.as_str()));
                assert_eq!(texture.is_some(),ready);
                assert_eq!(pending,!ready);
            });
            // The signed cumulative helper owns and consumes actual deltas.
            crate::test_textures::finish_frame(&ctx,&mut output);
        }
    }

    #[derive(Default)]
    struct StillFixture(
        std::sync::Mutex<std::collections::HashMap<String, Option<std::sync::Arc<egui::ColorImage>>>>,
        std::sync::Mutex<std::collections::HashMap<String, (Option<&'static str>, usize)>>,
    );

    impl egui::load::ImageLoader for StillFixture {
        fn id(&self) -> &str { "w28-home-still-fixture" }

        fn load(&self, _: &Context, uri: &str, _: egui::load::SizeHint) -> egui::load::ImageLoadResult {
            if let Some((error, attempts)) = self.1.lock().unwrap().get_mut(uri) {
                *attempts += 1;
                if let Some(error) = *error {
                    return Err(LoadError::Loading(error.into()));
                }
            }
            match self.0.lock().unwrap().get(uri) {
                Some(Some(image)) => Ok(ImagePoll::Ready { image: image.clone() }),
                Some(None) => Ok(ImagePoll::Pending { size: None }),
                None => Err(egui::load::LoadError::NotSupported),
            }
        }

        // Scripted source state is independent of the real texture cache.
        fn forget(&self, _: &str) {}
        fn forget_all(&self) {}
        fn byte_size(&self) -> usize { 0 }
    }

    impl StillFixture {
        fn set(&self, uri: &str, ready: bool) {
            self.0.lock().unwrap().insert(uri.to_owned(), ready.then(||
                std::sync::Arc::new(egui::ColorImage::filled([64, 32], Color32::WHITE))));
        }

        fn set_pixels(&self, uri: &str, size: [usize; 2]) {
            self.0.lock().unwrap().insert(uri.to_owned(),
                Some(std::sync::Arc::new(egui::ColorImage::filled(size, Color32::WHITE))));
        }

        fn track_error(&self, uri: &str, error: Option<&'static str>) {
            self.1.lock().unwrap().entry(uri.to_owned()).or_default().0 = error;
        }

        fn attempts(&self, uri: &str) -> usize {
            self.1.lock().unwrap()[uri].1
        }
    }

    fn w28_still_fixture() -> (
        Context, std::sync::Arc<StillFixture>, [HomeCarouselCard; 3], [String; 3],
        crate::test_textures::FrameTextures,
    ) {
        let (ctx, fixture, cards, urls, mut initial) = w28_still_fixture_with_textures();
        let mut textures = crate::test_textures::FrameTextures::default();
        textures.finish(&mut initial);
        (ctx, fixture, cards, urls, textures)
    }

    fn w28_still_fixture_with_textures() -> (
        Context, std::sync::Arc<StillFixture>, [HomeCarouselCard; 3], [String; 3], egui::FullOutput,
    ) {
        let ctx = Context::default();
        let fixture = std::sync::Arc::new(StillFixture::default());
        ctx.add_image_loader(fixture.clone());
        crate::image_cache::install_bounded_texture_loader(&ctx);
        let cards = [84, 85, 86].map(|app| HomeCarouselCard {
            app_id: app, focus_id: Id::new(("w28-test", app)), title: String::new(),
            // An art-only fixture has no verified library action.
            status_label: String::new(), action: None, recent_minutes: None, installed: false,
            running: false, soundtrack: false, options_available: false, friends_playing: 0,
        });
        let mut urls = std::array::from_fn(|_| String::new());
        let output = ctx.run_ui(egui::RawInput::default(), |ui| {
            for (url, card) in urls.iter_mut().zip(&cards) {
                *url = gap15::hero_urls(ui, None, card.app_id).remove(0);
            }
        });
        (ctx, fixture, cards, urls, output)
    }

    fn w28_paint_stills(
        ctx: &Context, textures: &mut crate::test_textures::FrameTextures,
        cards: &[HomeCarouselCard], size: egui::Vec2, focus: Option<usize>, at: f64,
    ) -> (Option<String>, Vec<(egui::TextureId, u8)>) {
        paint_stills_with_motion(ctx, textures, cards, size, focus, at, true)
    }

    fn paint_stills_with_motion(
        ctx: &Context,
        textures: &mut crate::test_textures::FrameTextures,
        cards: &[HomeCarouselCard],
        size: egui::Vec2,
        focus: Option<usize>,
        at: f64,
        animate: bool,
    ) -> (Option<String>, Vec<(egui::TextureId, u8)>) {
        paint_stills_with_visibility(ctx, textures, cards, size, focus, at, animate, true)
    }

    fn paint_stills_with_visibility(
        ctx: &Context,
        textures: &mut crate::test_textures::FrameTextures,
        cards: &[HomeCarouselCard],
        size: egui::Vec2,
        focus: Option<usize>,
        at: f64,
        animate: bool,
        visible: bool,
    ) -> (Option<String>, Vec<(egui::TextureId, u8)>) {
        let mut result = (None, Vec::new());
        let rect = Rect::from_min_size(egui::Pos2::ZERO, size);
        let mut output = ctx.run_ui(egui::RawInput {
            screen_rect: Some(rect), time: Some(at), ..Default::default()
        }, |ui| {
            ui.set_clip_rect(rect);
            let mut shapes = vec![];
            result.0 = paint(ui, rect, cards, focus, None, at, 1.0, visible, true, animate, 1, &mut shapes);
            result.1 = shapes.into_iter().filter_map(|shape| match shape {
                egui::Shape::Mesh(mesh) => Some((mesh.texture_id,
                    mesh.vertices.iter().map(|v| v.color.a()).max().unwrap_or(0))),
                _ => None,
            }).collect();
        });
        textures.finish(&mut output);
        result
    }

    #[test]
    fn m26w_home_hidden_releases_warm_marker_without_losing_first_or_return_frame() {
        let (ctx, fixture, cards, urls, mut initial) = w28_still_fixture_with_textures();
        let mut textures = crate::test_textures::FrameTextures::default();
        textures.finish(&mut initial);
        let size = vec2(640.0, 320.0) / ctx.pixels_per_point();
        let [a, b, c] = urls.map(|url| home_hero_uri(&url, size, ctx.pixels_per_point()));
        for uri in [&a, &b, &c] {
            fixture.set(uri, false);
        }

        let mut draw = |at, focus, visible| {
            let rect = Rect::from_min_size(egui::Pos2::ZERO, size);
            let mut meshes = Vec::new();
            let mut output = ctx.run_ui(egui::RawInput {
                screen_rect: Some(rect), time: Some(at), ..Default::default()
            }, |ui| {
                ui.set_clip_rect(rect);
                let mut shapes = Vec::new();
                let _ = paint(ui, rect, &cards, focus, None, at, 1.42, visible, visible, true, 1, &mut shapes);
                meshes = shapes.into_iter().map(|shape| {
                    let egui::Shape::Mesh(mesh) = shape else { panic!("Hero mesh expected") };
                    mesh
                }).collect::<Vec<_>>();
            });
            let drawn = meshes.iter().map(|mesh| (mesh.texture_id,
                mesh.vertices.iter().map(|v| v.color.a()).max().unwrap())).collect::<Vec<_>>();
            apply_hero_texture_frame(&mut output, &mut textures, &drawn);
            meshes
        };
        assert!(draw(0.0, Some(0), true).is_empty(), "cold pending stays on Home's background");
        fixture.set(&a, true);
        let first = draw(1.0, Some(0), true);
        assert_eq!(first.len(), 1);
        assert!(first[0].vertices.iter().any(|v| v.color.a() == 255));
        let aid = first[0].texture_id;
        let first_scene = ctx.data(|d| d.get_temp::<Scene>(key())).unwrap();
        assert_eq!(first_scene.active_elapsed(first_scene.sample_time.unwrap()), 0.0);
        let settled_zoom = draw(26.0, Some(0), true);
        let before = ctx.data(|d| d.get_temp::<Scene>(key())).unwrap();
        assert!((before.active_zoom(before.sample_time.unwrap()) - 1.1).abs() < 0.00001);
        assert!(backdrop_in_use(&ctx, &b), "foreground A has warmed B");

        assert!(draw(500.0, None, false).is_empty());
        assert!(backdrop_in_use(&ctx, &a), "keep the last presented A");
        assert!(!backdrop_in_use(&ctx, &b), "a hidden Home cannot protect the warm-only URI");
        fixture.set(&b, true);
        let pending = draw(501.0, Some(2), true);
        assert_eq!(pending.len(), 1, "late B is not the current selection C");
        assert_eq!(pending[0].texture_id, aid);
        assert_eq!(pending[0].vertices, settled_zoom[0].vertices, "return keeps the exact CSS pose");

        fixture.set(&c, true);
        let reversal = draw(501.02, Some(1), true);
        assert_eq!(reversal.len(), 1, "first selected B frame starts on the outgoing A");
        assert_eq!(reversal[0].texture_id, aid);
        assert_eq!(reversal[0].vertices, pending[0].vertices);
        let reversed = ctx.data(|d| d.get_temp::<Scene>(key())).unwrap();
        assert_eq!(reversed.transition_direction, -1);
        assert_eq!(reversed.active_elapsed(reversed.sample_time.unwrap()), 0.0);
        let blend = draw(501.17, Some(1), true);
        assert_eq!(blend.len(), 2);
        assert_eq!(blend[0].texture_id, aid);
        let bid = blend[1].texture_id;
        assert_ne!(aid, bid);
        assert!(!backdrop_in_use(&ctx, &c), "late C did not gain a presentation lease");
        let end = draw(501.40, Some(1), true);
        assert_eq!(end.len(), 1);
        assert_eq!(end[0].texture_id, bid);
        let present = ctx.data(|d| d.get_temp::<Scene>(key())).unwrap();
        assert!(present.inactive.is_none(), "bounded transition releases the outgoing layer");
    }


    #[test]
    fn w28_still_lease_rapid_focus_keeps_valid_a_and_skips_evicted_exit() {
        let (ctx, fixture, cards, urls, mut textures) = w28_still_fixture();
        let size = vec2(640.0, 320.0);
        let [a, b, c] = urls.map(|url| home_hero_uri(&url, size, ctx.pixels_per_point()));
        fixture.set(&a, true);
        fixture.set(&b, false);
        fixture.set(&c, false);
        let first = w28_paint_stills(&ctx, &mut textures, &cards, size, Some(0), 1.0).1;
        assert_eq!(first.len(), 1);
        let aid = first[0].0;
        assert_eq!(w28_paint_stills(&ctx, &mut textures, &cards, size, Some(1), 1.1).1, first);
        fixture.set(&b, true); // Finishes just as C takes focus; must not become visible.
        assert_eq!(w28_paint_stills(&ctx, &mut textures, &cards, size, Some(2), 1.2).1, first);
        fixture.set(&c, true);
        assert_eq!(w28_paint_stills(&ctx, &mut textures, &cards, size, Some(2), 1.3).1, first);

        let cross = w28_paint_stills(&ctx, &mut textures, &cards, size, Some(2), 1.45).1;
        assert_eq!(cross.len(), 2);
        assert_eq!(cross[0].0, aid);
        assert!(cross.iter().all(|&(_, alpha)| alpha > 0 && alpha < 255));
        let cid = cross[1].0;
        ctx.forget_image(&a);
        let TexturePoll::Ready { texture: replacement } = ctx
            .try_load_texture(&a, egui::TextureOptions::LINEAR, Default::default()).unwrap()
        else { panic!("expected real synthetic cache replacement") };
        assert_ne!(replacement.id, aid);
        assert_eq!(w28_paint_stills(&ctx, &mut textures, &cards, size, Some(2), 1.46).1, vec![(cid, 255)]);
    }

    #[test]
    fn w41_home_resume_holds_valid_exit_when_incoming_texture_lease_is_lost() {
        let (ctx, fixture, mut cards, urls, mut textures) = w28_still_fixture();
        for card in &mut cards {
            card.title = "Same title".to_owned();
        }
        let size = vec2(640.0, 320.0);
        let [a, b, c] = urls.map(|url| home_hero_uri(&url, size, ctx.pixels_per_point()));
        fixture.set(&a, true);
        fixture.set(&b, true);
        fixture.set(&c, false);
        let mut draw = |focus, at| w28_paint_stills(&ctx, &mut textures, &cards, size, focus, at);
        let aid = draw(Some(0), 1.0).1[0].0;
        assert_eq!(draw(Some(1), 26.0).1, vec![(aid, 255)]);
        let in_flight = draw(Some(1), 26.1).1;
        assert_eq!(in_flight.len(), 2);
        let bid = in_flight[1].0;
        assert_ne!(aid, bid);
        assert_eq!(draw(None, 26.2).1, in_flight, "off-card focus freezes the composition");

        // Invalidate B's actual cache lease while A remains owned. On return,
        // the replacement B is temporarily pending past the aborted fade.
        ctx.forget_image(&b);
        fixture.set(&b, false);
        assert!(ctx.tex_manager().read().meta(bid).is_none());
        for at in [3600.0, 3600.5] {
            let (uri, painted) = draw(Some(1), at);
            assert_eq!(uri.as_deref(), Some(a.as_str()));
            assert_eq!(painted, vec![(aid, 255)]);
            let scene = ctx.data(|d| d.get_temp::<Scene>(key())).unwrap();
            assert!((scene.active_zoom(at) - zoom(25.0)).abs() < 0.00001);
        }

        // B becoming ready late cannot displace the still-pending successor C.
        fixture.set(&b, true);
        assert_eq!(draw(Some(2), 3600.6).1, vec![(aid, 255)]);
        fixture.set(&c, true);
        assert_eq!(draw(Some(2), 3600.7).1, vec![(aid, 255)], "fresh fade starts on A");
        let ac = draw(Some(2), 3600.85).1;
        assert_eq!(ac.len(), 2);
        assert_eq!(ac[0].0, aid);
        let cid = ac[1].0;
        assert_ne!(cid, bid);
        let (uri, painted) = draw(Some(2), 3601.1);
        assert_eq!(uri.as_deref(), Some(c.as_str()));
        assert_eq!(painted, vec![(cid, 255)]);
    }

    #[test]
    fn w28_still_lease_frozen_resize_skips_superseded_bucket_and_recovers_after_clear() {
        let (ctx, fixture, cards, urls, mut textures) = w28_still_fixture();
        let density = ctx.pixels_per_point();
        let base = vec2(640.0, 320.0);
        let middle = vec2(1000.0, 500.0);
        let large = vec2(1500.0, 750.0);
        let a = home_hero_uri(&urls[0], base, density);
        let b = home_upgrade_cache_uri(&held_resize_uri(&a, middle, density).unwrap());
        let c = home_upgrade_cache_uri(&held_resize_uri(&a, large, density).unwrap());
        fixture.set(&a, true);
        fixture.set(&b, false);
        fixture.set(&c, false);
        let id = w28_paint_stills(&ctx, &mut textures, &cards, base, Some(0), 1.0).1[0].0;
        assert_eq!(w28_paint_stills(&ctx, &mut textures, &cards, middle, None, 8.0).1[0].0, id);

        fixture.set(&b, true);
        assert_eq!(w28_paint_stills(&ctx, &mut textures, &cards, large, None, 9.0).1[0].0, id);
        fixture.set(&c, true);
        let (uri, grown) = w28_paint_stills(&ctx, &mut textures, &cards, large, None, 10.0);
        assert_eq!(uri.as_deref(), Some(c.as_str()));
        let grown = grown[0].0;
        assert_ne!(grown, id);
        // No extra owner: the real cache clear frees both handles immediately.
        ctx.forget_all_images();
        assert!(ctx.tex_manager().read().meta(id).is_none());
        assert!(ctx.tex_manager().read().meta(grown).is_none());
        let current = home_hero_uri(&urls[0], large, density);
        fixture.set(&current, false);
        assert!(w28_paint_stills(&ctx, &mut textures, &cards, large, None, 11.0).1.is_empty());
        fixture.set(&current, true);
        let (uri, restored) = w28_paint_stills(&ctx, &mut textures, &cards, large, None, 12.0);
        assert_eq!(uri.as_deref(), Some(current.as_str()));
        assert_ne!(restored[0].0, grown);

        let mut output = ctx.run_ui(egui::RawInput { time: Some(13.0), ..Default::default() }, |_| {});
        textures.finish(&mut output);
        assert!(ctx.data(|d| d.get_temp::<Scene>(key())).is_none(), "unmount releases the Home scene");
    }

    #[test]
    fn w53_held_bucket_recovers_transient_failure_without_advancing_pose() {
        let (ctx, fixture, cards, urls, mut textures) = w28_still_fixture();
        let density = ctx.pixels_per_point();
        let small = vec2(640.0, 320.0);
        let large = vec2(1000.0, 500.0);
        let resident = home_hero_uri(&urls[0], small, density);
        let upgrade = home_upgrade_cache_uri(&held_resize_uri(&resident, large, density).unwrap());
        fixture.set(&resident, true);
        fixture.track_error(&upgrade, Some("HTTP 503 Service Unavailable"));
        let rect = Rect::from_min_size(egui::Pos2::ZERO, large);
        let original = w28_paint_stills(&ctx, &mut textures, &cards, small, Some(0), 1.0).1[0].0;

        let mut draw = |at, foreground| {
            let mut dish = Vec::new();
            let mut reported = None;
            let mut output = ctx.run_ui(egui::RawInput {
                screen_rect: Some(rect), time: Some(at), ..Default::default()
            }, |ui| {
                ui.set_clip_rect(rect);
                dish.clear();
                reported = paint(ui, rect, &cards, None, None, at, 1.0, true,
                    foreground, true, 1, &mut dish);
                ui.painter().extend(dish.iter().cloned());
            });
            let mut texture = None;
            let mut pose = Vec::new();
            let mut dimensions = None;
            textures.with_frame(&mut output, |frame, output| {
                for primitive in ctx.tessellate(output.shapes.clone(), output.pixels_per_point) {
                    let egui::epaint::Primitive::Mesh(mesh) = primitive.primitive else { continue };
                    if mesh.texture_id == egui::TextureId::default() { continue; }
                    let Some(image) = frame.image(mesh.texture_id) else { continue };
                    assert!(texture.replace(mesh.texture_id).is_none(), "one held Hero layer");
                    dimensions = Some(image.size);
                    pose = mesh.vertices;
                }
            });
            let scene = ctx.data(|data| data.get_temp::<Scene>(key())).unwrap();
            (reported, texture, dimensions, pose, (scene.paused_at, scene.focused_at, scene.transition_at))
        };
        let failed = draw(8.0, true);
        assert_eq!(failed.0.as_deref(), Some(resident.as_str()));
        assert_eq!(failed.1, Some(original));
        assert_eq!(failed.2, Some([64, 32]));
        assert!(!failed.3.is_empty());
        assert_eq!(fixture.attempts(&upgrade), 1);

        fixture.track_error(&upgrade, None);
        fixture.set_pixels(&upgrade, [128, 64]);
        assert_eq!(draw(127.99, true), failed, "a foreground draw before the deadline cannot poll");
        assert_eq!(draw(128.1, false), failed, "covered Home cannot spend the ready retry");
        assert_eq!(fixture.attempts(&upgrade), 1);

        let recovered = draw(129.0, true);
        assert_eq!(recovered.0.as_deref(), Some(upgrade.as_str()));
        assert!(recovered.1.is_some() && recovered.1 != Some(original));
        assert_eq!(recovered.2, Some([128, 64]));
        assert_eq!(recovered.3, failed.3, "mesh positions, UVs and alpha remain frozen");
        assert_eq!(recovered.4, failed.4, "do not reset the held motion/transition anchors");
        assert_eq!(draw(249.0, true), recovered);
        assert_eq!(fixture.attempts(&upgrade), 2);
    }

    #[test]
    fn w53_held_bucket_does_not_retry_permanent_or_spent_failure() {
        for (error, attempts) in [(Some("HTTP 404 Not Found"), 1),
            (None, 1), (Some("HTTP 503 Service Unavailable"), 2)]
        {
            let (ctx, fixture, cards, urls, mut textures) = w28_still_fixture();
            let density = ctx.pixels_per_point();
            let small = vec2(640.0, 320.0);
            let large = vec2(1000.0, 500.0);
            let resident = home_hero_uri(&urls[0], small, density);
            let upgrade = home_upgrade_cache_uri(&held_resize_uri(&resident, large, density).unwrap());
            fixture.set(&resident, true);
            fixture.track_error(&upgrade, error);
            fixture.set_pixels(&upgrade, [32, 64]); // A usable decode is not necessarily a valid Hero.
            let initial = w28_paint_stills(&ctx, &mut textures, &cards, small, Some(0), 1.0).1;
            for at in [8.0, 127.99, 128.0, 129.0] {
                let (uri, layers) = w28_paint_stills(&ctx, &mut textures, &cards, large, None, at);
                assert_eq!(uri.as_deref(), Some(resident.as_str()));
                assert_eq!(layers, initial);
            }
            // Even apparent recovery cannot reactivate a terminal/spent request.
            fixture.track_error(&upgrade, None);
            fixture.set_pixels(&upgrade, [128, 64]);
            let (uri, layers) = w28_paint_stills(&ctx, &mut textures, &cards, large, None, 400.0);
            assert_eq!(uri.as_deref(), Some(resident.as_str()));
            assert_eq!(layers, initial);
            assert_eq!(fixture.attempts(&upgrade), attempts);
            // Shrinking back drops the demand; no late completion is consumed.
            assert_eq!(w28_paint_stills(&ctx, &mut textures, &cards, small, None, 401.0).1, initial);
            assert_eq!(fixture.attempts(&upgrade), attempts);
        }
    }

    #[test]
    fn w51_home_live_resize_retains_exact_same_source_through_terminal_miss_and_blend() {
        let (ctx, fixture, cards, urls, mut textures) = w28_still_fixture();
        let density = ctx.pixels_per_point();
        let small = vec2(640.0, 320.0);
        let large = vec2(1500.0, 750.0);
        let a = home_hero_uri(&urls[0], small, density);
        let b = home_hero_uri(&urls[1], small, density);
        let grown_b = held_resize_uri(&b, large, density).unwrap();
        let grown_c = home_hero_uri(&urls[2], large, density);
        fixture.set(&a, true);
        fixture.set(&b, true);
        let aid = w28_paint_stills(&ctx, &mut textures, &cards, small, Some(0), 1.0).1[0].0;
        assert_eq!(w28_paint_stills(&ctx, &mut textures, &cards, small, Some(1), 1.05).1, vec![(aid, 255)]);
        let blended = w28_paint_stills(&ctx, &mut textures, &cards, small, Some(1), 1.15).1;
        assert_eq!(blended.len(), 2);
        let bid = blended[1].0;

        // The new bucket initially has no decodable image. Both live IDs
        // survive the resize; no blank frame or new transition is admitted.
        let (uri, resized) = w28_paint_stills(&ctx, &mut textures, &cards, large, Some(1), 1.18);
        assert_eq!(uri.as_deref(), Some(b.as_str()));
        assert_eq!(resized.iter().map(|p| p.0).collect::<Vec<_>>(), vec![aid, bid]);
        // Fast C -> B reversal while the earlier A -> B fade is live.
        // A missing deferred C can neither erase the blend nor resurrect A.
        for (focus, at) in [(2, 1.22), (1, 1.25)] {
            let (uri, frame) = w28_paint_stills(&ctx, &mut textures, &cards, large, Some(focus), at);
            assert_eq!(uri.as_deref(), Some(b.as_str()));
            assert_eq!(frame.iter().map(|p| p.0).collect::<Vec<_>>(), vec![aid, bid]);
        }
        let settled = w28_paint_stills(&ctx, &mut textures, &cards, large, Some(1), 1.40);
        assert_eq!(settled, (Some(b.clone()), vec![(bid, 255)]));
        assert_eq!(w28_paint_stills(&ctx, &mut textures, &cards, small, Some(1), 1.41).1, vec![(bid, 255)]);

        // A real cache retry may clear a failed bucket; the leased old
        // bucket is independent and must remain resident.
        ctx.forget_image(&grown_b);
        fixture.set(&grown_b, true);
        let (uri, upgraded) = w28_paint_stills(&ctx, &mut textures, &cards, large, Some(1), 1.45);
        assert_eq!(uri.as_deref(), Some(grown_b.as_str()));
        let grown_id = upgraded[0].0;
        assert_ne!(grown_id, bid);
        assert_eq!(upgraded, vec![(grown_id, 255)]);
        assert_eq!(w28_paint_stills(&ctx, &mut textures, &cards, small, Some(1), 1.46).1, vec![(grown_id, 255)]);

        // C is a real miss, not the same source. Never show B as C or
        // resurrect outgoing A, even while the former buckets are cached.
        let (uri, missing) = w28_paint_stills(&ctx, &mut textures, &cards, large, Some(2), 1.50);
        assert!(uri.is_none() && missing.is_empty());
        let scene = ctx.data(|d| d.get_temp::<Scene>(key())).unwrap();
        assert!(scene.active.is_none() && scene.inactive.is_none());
        for at in [1.51, 1.52, 1.53] {
            assert!(w28_paint_stills(&ctx, &mut textures, &cards, large, Some(2), at).1.is_empty());
        }
        ctx.forget_image(&grown_c);
        fixture.set(&grown_c, true);
        let (uri, ready) = w28_paint_stills(&ctx, &mut textures, &cards, large, Some(2), 1.60);
        assert_eq!(uri.as_deref(), Some(grown_c.as_str()));
        assert_eq!(ready.len(), 1);
        assert_ne!(ready[0].0, aid);
        assert_ne!(ready[0].0, grown_id);
        assert_eq!(ready[0].1, 255);
    }

    #[test]
    fn w51_home_steady_120hz_neighbor_probe_is_bounded_and_new_demand_immediate() {
        let mut scene = Scene::default();
        let size = vec2(640.0, 320.0);
        let probes = (0..120).filter(|&frame| {
            scene.warm_due(22, size, 1.0, false, frame as f64 / 120.0)
        }).count();
        assert!((7..=8).contains(&probes), "stable 120Hz demand: {probes} probes, not 120");
        assert!(scene.warm_due(33, size, 1.0, false, 1.0)); // immediate retarget
        assert!(scene.warm_due(33, size * 1.5, 1.0, false, 1.001)); // immediate resize
        assert!(scene.warm_due(33, size * 1.5, 1.5, false, 1.002)); // immediate density change
        assert!(!scene.warm_due(33, size * 1.5, 1.5, false, 1.003));
        // A deferred animated target is distinct from a static neighbor.
        assert!(scene.warm_due(33, size * 1.5, 1.5, true, 1.004));
        scene.warm_probe = None;
        assert!(scene.warm_due(33, size * 1.5, 1.5, true, 1.005)); // resume/new demand
    }

    #[derive(Default)]
    struct HeldFixture {
        entries: std::sync::Mutex<Vec<(String, Option<u64>)>>,
        forgotten: std::sync::Mutex<Vec<String>>,
    }

    impl egui::load::TextureLoader for HeldFixture {
        fn id(&self) -> &str { "w18-home-held-bucket-fixture" }
        fn load(&self, _: &Context, uri: &str, _: egui::TextureOptions, _: egui::load::SizeHint)
            -> egui::load::TextureLoadResult
        {
            match self.entries.lock().unwrap().iter().find(|(u, _)| u == uri) {
                Some((_, Some(id))) => Ok(TexturePoll::Ready {
                    texture: SizedTexture { id: egui::TextureId::Managed(*id), size: vec2(1200.0, 540.0) },
                }),
                Some((_, None)) => Ok(TexturePoll::Pending { size: None }),
                None => Err(egui::load::LoadError::NotSupported),
            }
        }
        fn forget(&self, uri: &str) { self.forgotten.lock().unwrap().push(uri.to_owned()); }
        fn forget_all(&self) {}
        fn byte_size(&self) -> usize { 0 }
    }


    const M23_CADENCE_HERO_SIZE: egui::Vec2 = egui::Vec2 { x: 1280.0, y: 600.0 };

    #[derive(Debug, PartialEq)]
    struct M23CadenceMesh {
        texture: egui::TextureId,
        alpha: u8,
        positions: Vec<egui::Pos2>,
    }

    fn m23_cadence_still_frame(
        ctx: &Context, textures: &mut crate::test_textures::FrameTextures,
        cards: &[HomeCarouselCard], focus: usize, time: f64,
        visible: bool, foreground: bool, animate: bool,
    ) -> (Vec<M23CadenceMesh>, Duration) {
        let rect = Rect::from_min_size(egui::Pos2::ZERO, M23_CADENCE_HERO_SIZE);
        let mut meshes = vec![];
        let mut output = ctx.run_ui(egui::RawInput {
            screen_rect: Some(rect), time: Some(time), ..Default::default()
        }, |ui| {
            ui.set_clip_rect(rect);
            let mut shapes = vec![];
            paint(ui, rect, cards, Some(focus), None, time, 1.0, visible, foreground, animate, 1, &mut shapes);
            meshes = shapes.into_iter().filter_map(|shape| match shape {
                egui::Shape::Mesh(mesh) => Some(M23CadenceMesh {
                    texture: mesh.texture_id,
                    alpha: mesh.vertices.iter().map(|v| v.color.a()).max().unwrap_or(0),
                    positions: mesh.vertices.iter().map(|v| v.pos).collect(),
                }),
                _ => None,
            }).collect();
        });
        textures.finish(&mut output);
        (meshes, output.viewport_output[&egui::ViewportId::ROOT].repaint_delay)
    }

    #[test]
    fn m23_hero_real_paint_fade_at_60_120_and_jitter_keeps_held_pose() {
        for (hz, steps) in [(60., &[1][..]), (120., &[1][..]), (120., &[1, 2, 1, 3][..])] {
            let (ctx, stills, cards, urls, mut textures) = w28_still_fixture();
            // The real loader looks up the render-size/density bucket, not
            // the raw artwork URL returned by hero_urls.
            let density = ctx.pixels_per_point();
            for url in &urls[..2] {
                stills.set(&home_hero_uri(url, M23_CADENCE_HERO_SIZE, density), true);
            }
            let sample = |textures: &mut crate::test_textures::FrameTextures, focus, time| {
                m23_cadence_still_frame(&ctx, textures, &cards, focus, time, true, true, true)
            };
            let (initial, _) = sample(&mut textures, 0, 8.0);
            assert_eq!(initial.len(), 1, "the first real hero must paint");
            assert_eq!(initial[0].alpha, 255);
            let a = initial[0].texture;
            sample(&mut textures, 0, 8.25);
            sample(&mut textures, 0, 8.5);
            let (start, delay) = sample(&mut textures, 1, 9.0);
            assert_eq!(start.len(), 1);
            assert_eq!((start[0].texture, start[0].alpha), (a, 255));
            assert!(!delay.is_zero() && delay <= Duration::from_millis(9));
            let mut step = 0;
            let mut frame = 0;
            let mut last = 0;
            while frame < (0.2 * hz) as usize {
                frame += steps[step % steps.len()];
                step += 1;
                let at = frame as f64 / hz;
                let (drawn, delay) = sample(&mut textures, 1, 9.0 + at);
                assert_eq!(drawn.len(), 2);
                assert_eq!(drawn[0].texture, a);
                let expected = (255. * switch_layers(at, 1).0.alpha).round() as u8;
                assert!(drawn[1].alpha.abs_diff(expected) <= 1);
                assert!(drawn[1].alpha >= last);
                assert!(!delay.is_zero() && delay <= Duration::from_millis(9));
                last = drawn[1].alpha;
            }
            let held = sample(&mut textures, 1, 9.22).0;
            assert_eq!(held.len(), 2, "occlusion must hold an in-flight fade");
            assert_eq!(held[0].texture, a);
            let b = held[1].texture;
            assert_ne!(a, b);
            let (hidden, delay) = m23_cadence_still_frame(&ctx, &mut textures, &cards, 1, 30., false, false, true);
            assert!(hidden.is_empty());
            assert_eq!(delay, Duration::MAX);
            assert_eq!(sample(&mut textures, 1, 90.).0, held, "wake retains both mesh poses");
            let (settled, delay) = sample(&mut textures, 1, 90.10);
            assert_eq!(settled.len(), 1);
            assert_eq!((settled[0].texture, settled[0].alpha), (b, 255));
            assert_eq!(delay, Duration::from_millis(33));
            let (_, delay) = m23_cadence_still_frame(&ctx, &mut textures, &cards, 1, 91., true, true, false);
            assert_eq!(delay, Duration::MAX);
        }
    }

    #[test]
    fn m35s_home_hero_neutral_return_keeps_painted_push_and_blend_after_stall() {
        use super::super::{
            BigPicture, GlyphFamily, HomeBackdropStyle, HomeDrawInput, HomeTab, home_big_art_stage_height,
            tests::sample_home_model,
        };

        type Layer = (egui::TextureId, Vec<egui::epaint::Vertex>);

        fn collect_hero_layers(
            shape: &egui::Shape,
            ids: [Option<egui::TextureId>; 2],
            layers: &mut Vec<Layer>,
        ) {
            match shape {
                egui::Shape::Vec(children) => {
                    for child in children {
                        collect_hero_layers(child, ids, layers);
                    }
                }
                egui::Shape::Mesh(mesh) if ids.contains(&Some(mesh.texture_id)) => {
                    layers.push((mesh.texture_id, mesh.vertices.clone()));
                }
                _ => {}
            }
        }

        for blend in [false, true] {
            let ctx = Context::default();
            let mut textures = crate::test_textures::FrameTextures::default();
            let mut bp = BigPicture::default();
            let screen = Rect::from_min_size(egui::Pos2::ZERO, vec2(1920.0, 1080.0));
            let view = Rect::from_min_max(egui::pos2(0.0, 60.0), egui::pos2(1920.0, 1020.0));
            let model = sample_home_model(HomeTab::WhatsNew);
            let a = &model.carousel[1];
            let b = &model.carousel[0];
            let art_size = vec2(view.width(), home_big_art_stage_height(screen.height(), 1.5));
            let loader = std::sync::Arc::new(StillFixture::default());
            for card in [a, b] {
                loader.set(&home_hero_uri(&model::art::hero(card.app_id), art_size, 1.0), true);
            }
            ctx.add_image_loader(loader);
            crate::image_cache::install_bounded_texture_loader(&ctx);

            let mut sample = |focus, time| {
                let mut output = ctx.run_ui(egui::RawInput {
                    screen_rect: Some(screen), time: Some(time), focused: true, ..Default::default()
                }, |ui| {
                    ui.set_clip_rect(screen);
                    bp.focus.current = Some(focus);
                    bp.focus.begin(ui, None, false);
                    super::super::draw_inner_with_art(&mut bp, ui, HomeDrawInput {
                        view, top: view.top(), scale: 1.5, now: time,
                        lb: false, rb: false, start: false, glyph_family: GlyphFamily::Xbox,
                        reduced_motion: false, odin_recents: true,
                    }, &model, HomeBackdropStyle::Live, None, None);
                });
                textures.with_frame(&mut output, |frame, output| {
                    assert_eq!(bp.focus.current, Some(focus), "actual final Home focus");
                    let scene = ctx.data(|d| d.get_temp::<Scene>(key())).expect("painted Home");
                    let ids = [scene.inactive.as_ref(), scene.active.as_ref()]
                        .map(|art| art.map(|art| art.texture.id));
                    let mut layers = Vec::new();
                    for shape in &output.shapes {
                        collect_hero_layers(&shape.shape, ids, &mut layers);
                    }
                    assert!(layers.iter().all(|(id, _)| frame.image(*id).is_some()),
                        "real Hero textures are resident before retirement");
                    (scene, layers, output.viewport_output[&egui::ViewportId::ROOT].repaint_delay)
                })
            };

            let a_focus = a.focus_id;
            let first_focus = if blend { b.focus_id } else { a_focus };
            assert_eq!(sample(first_focus, 8.0).1.len(), 1);
            sample(a_focus, 8.125);
            let at = if blend { 8.25 } else { 9.5 };
            let (before, initial, _) = sample(a_focus, at);
            let tab = HomeTab::WhatsNew.id();
            let (held, held_layers, _) = sample(tab, at + 0.125);
            assert_eq!(held_layers, initial);
            let (returned, resumed, _) = sample(a_focus, 100.0);
            assert_eq!(resumed, held_layers);
            assert_eq!(held.sample_time, before.sample_time);
            assert_eq!(returned.sample_time, held.sample_time);

            let (stalled, after_gap, delay) = sample(a_focus, 160.0);
            assert_eq!(stalled.scope, before.scope);
            assert!(stalled.boundary == before.boundary, "no native wake/refocus");
            assert_eq!(stalled.raw_time, Some(160.0));
            assert_eq!(stalled.sample_time, returned.sample_time);
            assert_eq!(after_gap, resumed, "no CSS/texture or blend pose jump");

            // Software rendering/Eco keeps the real path static. The focused
            // clock test below also exercises the animated policy there.
            if power_saver() {
                assert_eq!(after_gap.len(), 1);
                assert!(!stalled.neutral_resume_pending);
                assert_eq!(sample(a_focus, 160.0625).1, after_gap);
                continue;
            }

            assert_eq!(after_gap.len(), if blend { 2 } else { 1 });
            assert!(delay <= if blend { SWITCH_FRAME } else { PAN_FRAME });
            let (fresh, next, _) = sample(a_focus, 160.0625);
            assert_eq!(fresh.sample_time, stalled.sample_time.map(|t| t + 0.0625));
            assert_eq!(next.len(), after_gap.len());
            assert_ne!(next, after_gap, "normal frames resume the existing motion");
            if blend {
                let opacity = |layer: &Layer| layer.1.iter().map(|v| v.color.a()).max();
                assert!(opacity(&next[1]) > opacity(&after_gap[1]));
                let settled = sample(a_focus, 160.1875).1;
                assert_eq!(settled.len(), 1);
                assert_eq!(settled[0].0, next[1].0);
                assert_eq!(opacity(&settled[0]), Some(255));
            }
        }
    }

    #[test]
    fn m35s_hero_neutral_resume_ignores_repeated_stalls_until_a_fresh_step() {
        let mut scene = Scene::default();
        assert_eq!(scene.clock(10.0, false), 10.0);
        assert_eq!(scene.clock(10.125, false), 10.125);
        assert_eq!(scene.clock(11.0, true), 10.125);
        scene.neutral_resume_pending = true;
        let mut sample = |now, same_resident| {
            scene.reanchor_neutral_resume_gap(now, false, same_resident);
            scene.clock(now, false)
        };
        assert_eq!(sample(100.0, true), 10.125, "existing pause return");
        assert_eq!(sample(100.0, true), 10.125, "same-time redraw is not a step");
        assert_eq!(sample(99.0, true), 10.125, "an old sample cannot disarm");
        assert_eq!(sample(160.0, true), 10.125);
        assert_eq!(sample(220.0, true), 10.125, "absorb another long gap with no backlog");
        assert_eq!(sample(220.125, true), 10.25);
        assert_eq!(sample(220.25, true), 10.375);
        assert!(!scene.neutral_resume_pending);
        scene.neutral_resume_pending = true;
        scene.reanchor_neutral_resume_gap(251.0, false, false);
        assert!(!scene.neutral_resume_pending, "a different visible owner cannot inherit");
        assert_eq!(scene.raw_time, Some(220.25), "the guard does not reanchor a new owner");
    }

    #[test]
    fn m23_hero_repaint_deadlines_arbitrate_without_linking_clip_to_pan() {
        assert_eq!(repaint_delay(true, Some(0.), None), Some(SWITCH_FRAME));
        assert_eq!(repaint_delay(false, Some(1.), Some(Duration::from_millis(93))), Some(PAN_FRAME));
        assert_eq!(repaint_delay(false, Some(50.), Some(Duration::from_millis(93))), Some(Duration::from_millis(93)));
        assert_eq!(repaint_delay(false, Some(51.), Some(Duration::from_millis(1))), Some(SWITCH_FRAME));
        assert_eq!(repaint_delay(false, Some(50.), None), None);
    }

    fn fixture_held_scene() -> Scene {
        Scene {
            scope: Some(Id::new("w18 anonymous account / visit")),
            selection: Some((42, 0)),
            paused_at: Some(7.25),
            focused_at: 5.0,
            transition_at: 7.0,
            active: Some(Art {
                app: 42,
                uri: home_hero_uri("https://fixture.invalid/42/library_hero.jpg",
                    vec2(620.0, 300.0), 1.0),
                texture: SizedTexture { id: egui::TextureId::Managed(1), size: vec2(620.0, 300.0) },
                _owner: None,
            }),
            ..Default::default()
        }
    }

    #[test]
    fn w18_held_hero_late_b_cannot_displace_a_or_c_and_leaves_shared_b_alone() {
        let ctx = Context::default();
        let f = std::sync::Arc::new(HeldFixture::default());
        ctx.add_texture_loader(f.clone());
        let mut scene = fixture_held_scene();
        let a = scene.active.as_ref().unwrap().uri.clone();
        let b_size = vec2(1000.0, 500.0);
        let c_size = vec2(1500.0, 750.0);
        let shared_b = held_resize_uri(&a, b_size, 1.0).unwrap();
        let shared_c = held_resize_uri(&a, c_size, 1.0).unwrap();
        let b = home_upgrade_cache_uri(&shared_b);
        let c = home_upgrade_cache_uri(&shared_c);
        assert_ne!(b, shared_b);
        assert_eq!(parse_sized(&b), parse_sized(&shared_b), "use the identical source and decode dimensions");
        assert_eq!(parse_sized(&c), parse_sized(&shared_c));
        *f.entries.lock().unwrap() = vec![(b.clone(), None), (c.clone(), None), (shared_b.clone(), Some(22))];

        scene.refresh_held_resolution(&ctx, b_size, 0.0);
        let b_generation = scene.held_upgrade.as_ref().unwrap().generation;
        assert_eq!(scene.active.as_ref().unwrap().uri, a);
        scene.refresh_held_resolution(&ctx, b_size, 0.0);
        assert_eq!(scene.held_upgrade.as_ref().unwrap().generation, b_generation);
        scene.refresh_held_resolution(&ctx, c_size, 0.0);
        assert_ne!(scene.held_upgrade.as_ref().unwrap().generation, b_generation);
        assert_eq!(f.forgotten.lock().unwrap().as_slice(), std::slice::from_ref(&b));

        f.entries.lock().unwrap()[0].1 = Some(2);
        scene.refresh_held_resolution(&ctx, c_size, 0.0);
        assert_eq!(scene.active.as_ref().unwrap().uri, a, "a late B never replaces resident A");
        assert_eq!(scene.held_upgrade.as_ref().unwrap().uri, c);
        f.entries.lock().unwrap()[1].1 = Some(3);
        scene.refresh_held_resolution(&ctx, c_size, 0.0);
        assert_eq!(scene.active.as_ref().unwrap().uri, c);
        assert_eq!(scene.active.as_ref().unwrap().texture.id, egui::TextureId::Managed(3));
        assert_eq!((scene.paused_at, scene.focused_at, scene.transition_at), (Some(7.25), 5.0, 7.0));
        assert!(scene.held_upgrade.is_none());

        let mut reverted = fixture_held_scene();
        f.entries.lock().unwrap()[0].1 = None;
        reverted.refresh_held_resolution(&ctx, b_size, 0.0);
        reverted.refresh_held_resolution(&ctx, vec2(620.0, 300.0), 0.0);
        assert!(reverted.held_upgrade.is_none());
        f.entries.lock().unwrap()[0].1 = Some(2);
        reverted.refresh_held_resolution(&ctx, vec2(620.0, 300.0), 0.0);
        assert_eq!(reverted.active.as_ref().unwrap().uri, a, "reverting sizing cannot expose late B");
        assert_eq!(f.forgotten.lock().unwrap().as_slice(), &[b.clone(), b]);
        assert!(matches!(ctx.try_load_texture(&shared_b, egui::TextureOptions::LINEAR, Default::default()),
            Ok(TexturePoll::Ready { texture }) if texture.id == egui::TextureId::Managed(22)));
    }

    #[test]
    fn w18_held_hero_cleanup_respects_live_and_lru_consumers() {
        let ctx = Context::default();
        let f = std::sync::Arc::new(HeldFixture::default());
        ctx.add_texture_loader(f.clone());
        let mut scene = fixture_held_scene();
        let mut shared_lru = None;
        let demand = held_resize_uri(&scene.active.as_ref().unwrap().uri, vec2(1000.0, 500.0), 1.0).unwrap();
        let uri = home_upgrade_cache_uri(&demand);
        let take = HeldUpgrade { scope: scene.scope.unwrap(), app: 42, demand, uri: uri.clone(), generation: 7, retried: false };
        scene.held_upgrade = Some(take.clone());
        scene.preloaded = Some(uri.clone());
        scene.clear_held_upgrade(&ctx);
        assert!(f.forgotten.lock().unwrap().is_empty());
        scene.preloaded = None;
        scene.inactive = scene.active.clone().map(|a| Art { uri: uri.clone(), ..a });
        scene.held_upgrade = Some(take.clone());
        scene.clear_held_upgrade(&ctx);
        assert!(f.forgotten.lock().unwrap().is_empty());
        scene.inactive = None;
        super::super::sync_home_backdrop(&ctx, &mut shared_lru, Some(uri.clone()));
        scene.held_upgrade = Some(take);
        scene.clear_held_upgrade(&ctx);
        assert!(f.forgotten.lock().unwrap().is_empty());
    }

    #[test]
    fn w17_hero_held_bucket_grows_without_downgrading_the_other_axis() {
        let source = "https://fixture.invalid/42/library_hero.jpg?lang=zh-CN";
        let old = home_hero_uri(source, vec2(768.0, 512.0), 1.0);
        for size in [vec2(767.0, 511.0), vec2(640.0, 320.0)] {
            assert!(held_resize_uri(&old, size, 1.0).is_none());
        }
        let next = held_resize_uri(&old, vec2(790.0, 250.0), 1.0).unwrap();
        assert_eq!(parse_sized(&next), Some((source, false, 1024, 512)));
        let dense = held_resize_uri(&old, vec2(768.0, 512.0), 2.0).unwrap();
        assert_eq!(parse_sized(&dense), Some((source, false, 1536, 1024)));
        assert!(held_resize_uri("file:///fixture/42/library_hero.png",
            vec2(1920.0, 1080.0), 2.0).is_none());
    }

    #[test]
    fn w112_hero_switch_layers_follow_both_directions_without_a_500ms_tail() {
        for direction in [-1_i8, 1] {
            let edge = -32.0 * f32::from(direction);
            let (enter, exit) = switch_layers(0.0, direction);
            assert_eq!((enter.dx_css, enter.scale, enter.alpha), (0.0, 1.03, 0.0));
            assert_eq!((exit.dx_css, exit.scale, exit.alpha), (0.0, 1.0, 1.0));
            for ms in [150, 299] {
                let (enter, exit) = switch_layers(f64::from(ms) / 1000.0, direction);
                assert_eq!(enter.dx_css, 0.0);
                assert!(enter.alpha > 0.0 && enter.alpha < 1.0);
                assert!(enter.scale > 1.0 && enter.scale < 1.03);
                assert!(exit.scale > 1.0 && exit.scale < 1.08);
                assert_eq!(exit.dx_css, edge * enter.alpha);
                assert_eq!(exit.alpha, 1.0 - enter.alpha);
            }
            for ms in [300, 420, 500] {
                let (enter, exit) = switch_layers(f64::from(ms) / 1000.0, direction);
                assert_eq!((enter.dx_css, enter.scale, enter.alpha), (0.0, 1.0, 1.0));
                assert_eq!((exit.dx_css, exit.scale, exit.alpha), (edge, 1.08, 0.0));
            }
        }
    }

    #[test]
    fn w112_hero_retains_old_art_until_ready_then_retires_it_at_300ms() {
        let art = |app| Art {
            app,
            uri: format!("fixture:{app}"),
            texture: SizedTexture {
                id: egui::TextureId::User(u64::from(app)),
                size: vec2(320.0, 160.0),
            },
            _owner: None,
        };
        for (from, to, dir) in [(0, 1, 1_i8), (1, 0, -1)] {
            let mut scene = Scene::default();
            scene.select(11, from, 0.0);
            scene.present(Some(art(11)), false, 0.0, true);
            scene.select(22, to, 0.1);
            scene.present(None, true, 1.0, true);
            assert_eq!(scene.active.as_ref().unwrap().app, 11);
            assert!(scene.inactive.is_none());
            let ready = 2.0;
            scene.present(Some(art(22)), false, ready, true);
            assert_eq!(scene.transition_at, ready);
            assert_eq!(scene.direction, dir);
            for (ms, old) in [
                (0, Some(11)),
                (299, Some(11)),
                (300, None),
                (420, None),
                (500, None),
            ] {
                scene.present(Some(art(22)), false, ready + f64::from(ms) / 1000.0, true);
                assert_eq!(scene.active.as_ref().unwrap().app, 22);
                assert_eq!(
                    scene.inactive.as_ref().map(|a| a.app),
                    old,
                    "{dir} at {ms}ms"
                );
            }
        }
    }

    #[test]
    fn home_hero_reduced_motion_keeps_resident_art_until_ready() {
        let art = |app| Art {
            app,
            uri: format!("fixture:{app}"),
            texture: SizedTexture {
                id: egui::TextureId::User(u64::from(app)),
                size: vec2(320.0, 160.0),
            },
            _owner: None,
        };
        let mut scene = Scene::default();
        scene.select(11, 0, 0.0);
        scene.present(Some(art(11)), false, 0.0, false);

        scene.select(22, 1, 0.1);
        scene.present(None, true, 0.1, false);
        assert_eq!(scene.active.as_ref().map(|a| a.app), Some(11));
        assert!(scene.inactive.is_none());

        // An interrupted selection must not blank the already-visible image.
        scene.select(33, 2, 0.15);
        scene.present(None, true, 0.15, false);
        assert_eq!(scene.active.as_ref().map(|a| a.app), Some(11));
        assert_eq!(scene.backdrop_uri(Some("fixture:33".into())).as_deref(), Some("fixture:11"));

        scene.present(Some(art(33)), false, 0.2, false);
        assert_eq!(scene.active.as_ref().map(|a| a.app), Some(33));
        assert!(scene.inactive.is_none(), "ready swaps without animation");

        scene.select(44, 3, 0.25);
        scene.present(None, false, 0.3, false);
        assert!(scene.active.is_none(), "terminal failures still clear");
    }

    #[test]
    fn w119_home_hero_pending_reverse_does_not_rewrite_an_inflight_outgoing_pose() {
        let art = |app| Art {
            app,
            uri: format!("fixture:{app}"),
            texture: SizedTexture {
                id: egui::TextureId::User(u64::from(app)),
                size: vec2(320.0, 160.0),
            },
            _owner: None,
        };
        let rect = Rect::from_min_size(egui::pos2(0.0, 0.0), vec2(640.0, 320.0));
        let mut scene = Scene::default();
        scene.select(11, 0, 0.0);
        scene.present(Some(art(11)), false, 0.0, true);
        scene.sampled_motion = true;
        scene.select(22, 1, 25.0);
        scene.present(Some(art(22)), false, 25.0, true);
        let sample = 25.15;
        let outgoing = |scene: &Scene| {
            let (_, layer) = switch_layers(sample - scene.transition_at, scene.transition_direction);
            art_mesh(scene.inactive.as_ref().unwrap(), rect, rect, scene.outgoing_zoom(), 1.0, layer).unwrap()
        };
        let before = outgoing(&scene);
        assert_eq!(scene.transition_direction, 1);
        assert!((scene.outgoing_zoom() - 1.1).abs() < 0.00001);
        // Reverse the focus direction while its new art is still pending.
        scene.select(33, 0, sample);
        scene.present(None, true, sample, true);
        assert_eq!(scene.direction, -1);
        assert_eq!(scene.transition_direction, 1);
        assert_eq!(outgoing(&scene).vertices, before.vertices);
        assert!((scene.outgoing_zoom() - 1.1).abs() < 0.00001);
        // A ready reverse still cannot erase A while B is translucent.
        scene.present(Some(art(33)), false, 25.2, true);
        assert_eq!(scene.transition_direction, 1);
        assert_eq!(scene.active.as_ref().unwrap().app, 22);
        assert_eq!(scene.inactive.as_ref().unwrap().app, 11);
        let settled_b_zoom = scene.active_zoom(25.31);
        scene.present(Some(art(33)), false, 25.31, true);
        assert_eq!(scene.transition_direction, -1);
        assert_eq!(scene.inactive.as_ref().unwrap().app, 22);
        assert_eq!(scene.outgoing_zoom(), settled_b_zoom);

        let mut static_scene = Scene::default();
        static_scene.select(11, 0, 0.0);
        static_scene.present(Some(art(11)), false, 0.0, false);
        static_scene.select(22, 1, 25.0);
        static_scene.present(Some(art(22)), false, 25.0, true);
        assert_eq!(static_scene.outgoing_zoom(), 1.0, "the last rendered frame was static");
    }

    #[test]
    fn w10_qp03_saturated_load_keeps_resident_hero_until_new_art_is_ready() {
        let art = |app| Art {
            app,
            uri: format!("fixture:{app}"),
            texture: SizedTexture {
                id: egui::TextureId::User(u64::from(app)),
                size: vec2(320.0, 160.0),
            },
            _owner: None,
        };
        let mut scene = Scene::default();
        scene.select(41, 0, 0.0);
        scene.present(Some(art(41)), false, 0.0, true);
        scene.sampled_motion = true;
        scene.select(43, 1, PERIOD);
        for t in [PERIOD, PERIOD + 0.005, PERIOD + 0.025] {
            scene.present(None, true, t, true);
            assert_eq!(scene.visible_active(43, true).unwrap().app, 41);
            assert!(
                scene.inactive.is_none(),
                "no transition while both workers are busy"
            );
        }
        let ready = PERIOD + 0.040;
        scene.present(Some(art(43)), false, ready, true);
        assert_eq!(scene.visible_active(43, true).unwrap().app, 43);
        assert_eq!(scene.inactive.as_ref().unwrap().app, 41);
        assert!((scene.outgoing_zoom() - 1.1).abs() < 0.00001);
        let (new, old) = switch_layers(ready - scene.transition_at, scene.transition_direction);
        assert_eq!(
            (new.alpha, old.alpha),
            (0.0, 1.0),
            "no blank starting sample"
        );
    }

    // Exercise the production painter with scripted cache readiness, not a
    // screenshot or a caller that swaps fake reference textures on focus.
    #[test]
    fn m43f_hero_unpainted_entry_reversal_preserves_last_painted_pixels_and_pose() {
        let (ctx, loader, cards, urls, mut textures) = w28_still_fixture();
        let size = vec2(640.0, 320.0);
        let rect = Rect::from_min_size(egui::Pos2::ZERO, size);
        let [a, b, c] = urls.map(|url| home_hero_uri(&url, size, ctx.pixels_per_point()));
        let red = Color32::from_rgb(216, 32, 48);
        let blue = Color32::from_rgb(24, 64, 220);
        let set_color = |uri: &str, color| {
            loader.0.lock().unwrap().insert(uri.to_owned(), Some(std::sync::Arc::new(
                egui::ColorImage::filled([64, 32], color),
            )));
        };
        set_color(&a, red);
        loader.set(&b, false);
        loader.set(&c, false);

        let probe = std::cell::Cell::new([0u8; 3]);
        let mut draw = |focus, time, animate| {
            let mut ids = Vec::new();
            let mut out = ctx.run_ui(egui::RawInput {
                time: Some(time), screen_rect: Some(rect), ..Default::default()
            }, |ui| {
                ui.set_clip_rect(rect);
                ids.clear();
                let mut shapes = Vec::new();
                paint(ui, rect, &cards, Some(focus), None, time, 1.0, true, true,
                    animate, 1, &mut shapes);
                for shape in shapes {
                    if let egui::Shape::Mesh(mesh) = &shape {
                        ids.push(mesh.texture_id);
                    }
                    ui.painter().add(shape);
                }
            });
            textures.with_frame(&mut out, |frame, output| {
                let mut layers = Vec::new();
                let mut composite = [0u8; 3];
                for p in ctx.tessellate(output.shapes.clone(), output.pixels_per_point) {
                    if let egui::epaint::Primitive::Mesh(mesh) = p.primitive
                        && ids.contains(&mesh.texture_id)
                    {
                        assert!(!mesh.indices.is_empty());
                        let image = frame.image(mesh.texture_id).expect("drawn Hero must be resident");
                        assert_eq!(image.size, [64, 32]);
                        let texel = image.pixels[16 * 64 + 32]; // solid fixture, independent of UV
                        // Composite the real triangles at the center of the flat mask band.
                        let p = rect.center();
                        let alpha = mesh.indices.chunks_exact(3).find_map(|ix| {
                            let [a, b, c] = [ix[0], ix[1], ix[2]].map(|i| &mesh.vertices[i as usize]);
                            let side = |a: egui::Pos2, b: egui::Pos2| {
                                let d = b - a;
                                d.x * (p.y - a.y) - d.y * (p.x - a.x)
                            };
                            let signs = [side(a.pos, b.pos), side(b.pos, c.pos), side(c.pos, a.pos)];
                            if signs.iter().any(|s| *s < 0.0) && signs.iter().any(|s| *s > 0.0) {
                                return None;
                            }
                            assert_eq!(a.color.a(), b.color.a());
                            assert_eq!(a.color.a(), c.color.a());
                            Some(u16::from(a.color.a()))
                        }).expect("Hero covers the center sample");
                        for (channel, src) in composite.iter_mut().zip([texel.r(), texel.g(), texel.b()]) {
                            *channel = ((u16::from(src) * alpha + u16::from(*channel) * (255 - alpha) + 127) / 255) as u8;
                        }
                        layers.push((mesh.texture_id, texel, mesh.vertices));
                    }
                }
                assert_eq!(layers.len(), ids.len(), "all submitted layers must reach the renderer");
                probe.set(composite);
                layers
            })
        };

        let first = draw(0, 1.0, true);
        let pushed = draw(0, 26.0, true);
        assert_eq!(pushed.len(), 1);
        assert_eq!(pushed[0].1, red);
        assert_ne!(pushed[0].2, first[0].2, "keep the 25 s pan");
        assert_eq!(draw(1, 26.0, true), pushed);
        set_color(&b, blue);
        assert_eq!(draw(1, 26.05, true), pushed, "B is admitted but its first sample has no ink");

        let reversed = draw(0, 26.067, true);
        assert_eq!(reversed.len(), 1, "never show an intermediate B that had no presented pixels");
        assert_eq!(probe.get(), [red.r(), red.g(), red.b()]);
        assert_eq!(reversed, pushed, "return to the exact last painted A and its held pose");

        // Once B actually contributed pixels, do not collapse that blend on reversal.
        assert_eq!(draw(1, 26.067, true), reversed);
        let blend = draw(1, 26.167, true);
        assert_eq!(blend.len(), 2);
        assert_eq!((blend[0].1, blend[1].1), (red, blue));
        let mixed = probe.get();
        assert!(mixed[0] > blue.r() && mixed[2] > red.b(), "both textures contribute real ink");
        assert_eq!(draw(0, 26.167, true), blend);
        assert_eq!(probe.get(), mixed);
        // Reduced motion snaps directly to the selected A, not the abandoned B.
        let snapped = draw(0, 26.18, false);
        assert_eq!(snapped, first);
        assert!(draw(2, 26.19, false).is_empty(), "never label A as unloaded C in static mode");
        let back = draw(0, 26.20, false);
        assert_eq!(back, snapped);
        set_color(&c, Color32::GREEN);
        assert_eq!(draw(0, 26.21, false), back, "late C cannot displace A");
        let settled_b = draw(1, 26.22, false);
        assert_eq!(settled_b.len(), 1);
        assert_eq!(settled_b[0].1, blue);
        assert_eq!(probe.get(), [blue.r(), blue.g(), blue.b()]);
    }

    #[test]
    fn m43f_hero_unpainted_reversal_cannot_restore_a_replaced_exit() {
        let (ctx, loader, cards, urls, mut textures) = w28_still_fixture();
        let size = vec2(640.0, 320.0);
        let [a, b, _] = urls.map(|url| home_hero_uri(&url, size, ctx.pixels_per_point()));
        loader.set(&a, true);
        loader.set(&b, true);
        let mut draw = |focus, time, animate| {
            paint_stills_with_motion(&ctx, &mut textures, &cards, size, Some(focus), time, animate).1
        };
        let original = draw(0, 1.0, true);
        assert_eq!(original.len(), 1);
        assert_eq!(draw(1, 9.0, true), original);
        // B has not contributed any pixels, but the actual outgoing A lease expired.
        ctx.forget_image(&a);
        loader.set(&a, false);
        let held = draw(0, 9.02, true);
        assert_eq!(held.len(), 1, "use the live B rather than an empty frame");
        assert_ne!(held[0].0, original[0].0);
        assert_eq!(held[0].1, 255);
        loader.set(&a, true);
        let replacement = draw(0, 9.04, false);
        assert_eq!(replacement.len(), 1);
        assert_eq!(replacement[0].1, 255);
        assert!(![original[0].0, held[0].0].contains(&replacement[0].0));
    }

    // A visible frame can contain no ink from the incoming texture even at
    // a normal 60 Hz sample: the lower edge of Home's two masks rounds to
    // zero before the old texture does. Time alone is not evidence of ink.
    #[test]
    fn m44i_hero_reversal_after_masked_entry_uses_presented_layers() {
        for (width, dpr, previously_visible) in [
            (640.0, 1.0, false), (640.0, 1.0, true), (432.0, 1.5, false), (432.0, 1.5, true),
        ] {
            let (ctx, loader, cards, urls, mut textures) = w28_still_fixture();
            ctx.set_pixels_per_point(dpr);
            let rect = Rect::from_min_size(egui::Pos2::ZERO, vec2(width, 320.0));
            let tail = rect.with_min_y(rect.bottom() - 4.0);
            let [a, b, c] = urls.map(|url| home_hero_uri(&url, rect.size(), dpr));
            let red = Color32::from_rgb(220, 32, 48);
            let blue = Color32::from_rgb(32, 48, 220);
            let ready = |uri: &str, color| {
                loader.0.lock().unwrap().insert(uri.to_owned(), Some(std::sync::Arc::new(
                    egui::ColorImage::filled([64, 32], color),
                )));
            };
            ready(&a, red);
            loader.set(&b, false);
            loader.set(&c, false);
            let mut draw = |focus, at, clip, visible| {
                let mut ids = Vec::new();
                let mut out = ctx.run_ui(egui::RawInput {
                    time: Some(at), screen_rect: Some(rect), ..Default::default()
                }, |ui| {
                    ui.set_clip_rect(clip);
                    ids.clear();
                    let mut shapes = Vec::new();
                    paint(ui, rect, &cards, Some(focus), None, at, dpr, visible, visible, true, 1, &mut shapes);
                    for shape in shapes {
                        if let egui::Shape::Mesh(mesh) = &shape { ids.push(mesh.texture_id); }
                        ui.painter().add(shape);
                    }
                });
                textures.with_frame(&mut out, |frame, output| {
                    assert_eq!(output.pixels_per_point, dpr);
                    let mut layers = Vec::new();
                    for item in ctx.tessellate(output.shapes.clone(), output.pixels_per_point) {
                        if let egui::epaint::Primitive::Mesh(m) = item.primitive
                            && ids.contains(&m.texture_id)
                        {
                            assert!(!m.indices.is_empty());
                            let image = frame.image(m.texture_id).expect("submitted Hero must be resident");
                            let alpha = m.vertices.iter().map(|v| v.color.a()).max().unwrap();
                            layers.push((m.texture_id, image.pixels[0], alpha, m.vertices));
                        }
                    }
                    assert_eq!(layers.len(), ids.len(), "every submitted layer reaches tessellation");
                    (layers, output.viewport_output[&egui::ViewportId::ROOT].repaint_delay)
                })
            };
            let initial = draw(0, 1.0, rect, true).0;
            let pushed = draw(0, 26.0, rect, true).0;
            assert_eq!(pushed.len(), 1);
            assert_eq!((pushed[0].1, pushed[0].2), (red, 255));
            assert_ne!(initial[0].3, pushed[0].3, "25s pan advances the UVs");
            assert_eq!(draw(1, 26.0, rect, true).0, pushed, "pending B cannot retire A");
            ready(&b, blue);
            assert_eq!(draw(1, 26.01, rect, true).0, pushed);
            if previously_visible {
                let ink = draw(1, 26.02, rect, true).0;
                assert_eq!(ink.len(), 2);
                assert_eq!(ink[1].1, blue);
                assert!(ink[1].2 > 0);
            }
            let (masked, delay) = draw(1, 26.01 + 1.0 / 60.0, tail, true);
            assert_eq!(masked.len(), 1, "positive time step still paints no B under the mask");
            assert_eq!((masked[0].0, masked[0].1, masked[0].2), (pushed[0].0, red, 1));
            assert!(delay > Duration::ZERO && delay <= SWITCH_FRAME, "A remains visible during the fade");
            let (hidden, delay) = draw(1, 30.0, rect, false);
            assert!(hidden.is_empty());
            assert_eq!(delay, Duration::MAX);
            let (back, delay) = draw(0, 90.0, rect, true);
            if previously_visible {
                assert_eq!(back.len(), 2, "a later zero-ink crop cannot erase a previously visible blend");
                assert_eq!((back[0].1, back[1].1), (red, blue));
                assert!(back[1].2 > 0 && back[1].2 < 255);
                assert!(delay > Duration::ZERO && delay <= SWITCH_FRAME);
            } else {
                assert_eq!(back.len(), 1, "undo must not introduce a B frame never shown before occlusion");
                assert_eq!(back, pushed, "original red texture and held pan pose after the long gap");
                assert_eq!(delay, PAN_FRAME);
            }
        }
    }

    #[test]
    fn m46n_hero_neutral_resume_keeps_pending_third_cards_painted_blend() {
        let (ctx, loader, cards, urls, mut textures) = w28_still_fixture();
        let rect = Rect::from_min_size(egui::Pos2::ZERO, vec2(640.0, 320.0));
        let [a, b, c] = urls.map(|url| home_hero_uri(&url, rect.size(), ctx.pixels_per_point()));
        let shared = std::sync::Arc::new(egui::ColorImage::filled([64, 32], Color32::BLUE));
        let set = |uri: &str, image| { loader.0.lock().unwrap().insert(uri.to_owned(), Some(image)); };
        set(&a, std::sync::Arc::new(egui::ColorImage::filled([64, 32], Color32::RED)));
        set(&b, shared.clone());
        loader.set(&c, false);
        let mut draw = |focus, t| {
            let mut ids = Vec::new();
            let mut out = ctx.run_ui(egui::RawInput { time: Some(t), screen_rect: Some(rect), ..Default::default() }, |ui| {
                ids.clear();
                ui.set_clip_rect(rect);
                let mut shapes = Vec::new();
                paint(ui, rect, &cards, focus, None, t, 1.0, true, true, true, 1, &mut shapes);
                for shape in shapes {
                    if let egui::Shape::Mesh(m) = &shape { ids.push(m.texture_id); }
                    ui.painter().add(shape);
                }
            });
            textures.with_frame(&mut out, |frame, output| {
                let mut layers = Vec::new();
                for item in ctx.tessellate(output.shapes.clone(), output.pixels_per_point) {
                    if let egui::epaint::Primitive::Mesh(m) = item.primitive
                        && ids.contains(&m.texture_id)
                    {
                        let image = frame.image(m.texture_id).expect("submitted Hero texture must be resident");
                        assert!(!m.indices.is_empty());
                        let alpha = m.vertices.iter().map(|v| v.color.a()).max().unwrap();
                        layers.push((m.texture_id, image.pixels[0], alpha, m.vertices));
                    }
                }
                assert_eq!(layers.len(), ids.len());
                layers
            })
        };
        let a_only = draw(Some(0), 1.0);
        let aid = a_only[0].0;
        assert_eq!(a_only[0].2, 255);
        assert_eq!(draw(Some(1), 1.0), a_only, "first B sample draws only resident A");
        let ab = draw(Some(2), 1.1); // C is pending; the admitted A/B blend is visible.
        assert_eq!(ab.len(), 2);
        let bid = ab[1].0;
        assert_eq!((ab[0].0, ab[0].1, ab[1].1), (aid, Color32::RED, Color32::BLUE));
        assert!(ab[1].2 > 0 && ab[1].2 < 255);
        assert_eq!(draw(None, 1.125), ab, "neutral focus holds the drawn blend");
        set(&c, shared); // Same artwork as B, but C is a different card and texture.
        assert_eq!(draw(Some(2), 10.0), ab);
        let stalled = draw(Some(2), 20.0);
        assert_eq!(stalled.len(), 2, "an unpresented return gap must not finish A/B or admit late C");
        assert_eq!(stalled, ab, "texture IDs, alpha, UVs and pan all survive retargeted resume");
        let advanced = draw(Some(2), 20.05);
        assert_eq!(advanced.len(), 2);
        assert!(advanced[1].2 > ab[1].2);
        assert_eq!(draw(Some(2), 20.25).iter().map(|l| (l.0, l.2)).collect::<Vec<_>>(), [(bid, 255)]);
        let bc = draw(Some(2), 20.32);
        assert_eq!(bc.len(), 2);
        let cid = bc[1].0;
        assert_ne!(cid, bid);
        assert_eq!((bc[0].0, bc[0].1, bc[1].1), (bid, Color32::BLUE, Color32::BLUE));
        let back = draw(Some(0), 20.35);
        assert_eq!(back.iter().map(|l| l.0).collect::<Vec<_>>(), [bid, cid]);
        assert_eq!(draw(Some(0), 20.60).iter().map(|l| (l.0, l.2)).collect::<Vec<_>>(), [(cid, 255)]);
        assert_eq!(draw(Some(0), 20.71).iter().map(|l| l.0).collect::<Vec<_>>(), [cid, aid]);
        assert_eq!(draw(Some(0), 21.0).iter().map(|l| (l.0, l.2)).collect::<Vec<_>>(), [(aid, 255)]);

        // A different selection on return must not inherit C's stalled-clock guard.
        draw(Some(1), 22.0);
        let ab = draw(Some(2), 22.12);
        assert_eq!(ab.len(), 2);
        assert_eq!(draw(None, 22.14), ab);
        assert_eq!(draw(Some(0), 30.0), ab, "first return still holds the previous frame");
        let different = draw(Some(0), 40.0);
        assert_eq!(different.iter().map(|l| (l.0, l.2)).collect::<Vec<_>>(), [(bid, 255)]);
    }

    #[test]
    fn w36_home_hero_ready_retarget_waits_for_current_blend_and_uses_latest_focus() {
        let (ctx, fixture, cards, urls, mut textures) = w28_still_fixture();
        let size = vec2(640.0, 320.0);
        let [a, b, c] = urls.map(|url| home_hero_uri(&url, size, ctx.pixels_per_point()));
        fixture.set(&a, true);
        fixture.set(&b, true);
        fixture.set(&c, true);
        let mut draw = |focus, at| w28_paint_stills(&ctx, &mut textures, &cards, size, Some(focus), at).1;
        let aid = draw(0, 1.0)[0].0;
        assert_eq!(draw(1, 1.05), vec![(aid, 255)]);
        let ab = draw(1, 1.15);
        assert_eq!(ab.len(), 2);
        let bid = ab[1].0;
        let ids = |drawn: Vec<(egui::TextureId, u8)>|
            drawn.into_iter().map(|(id, _)| id).collect::<Vec<_>>();

        assert_eq!(ids(draw(2, 1.18)), vec![aid, bid], "ready C must not erase the residual A");
        assert_eq!(ids(draw(0, 1.22)), vec![aid, bid], "reverse uses the same in-flight blend");
        // Deliberately miss the old blend's final frames. New input has
        // superseded C; start A at zero opacity over undisturbed settled B.
        assert_eq!(draw(0, 1.60), vec![(bid, 255)]);
        assert_eq!(ids(draw(0, 1.70)), vec![bid, aid]);
        assert_eq!(draw(0, 2.00), vec![(aid, 255)]);
    }

    #[test]
    fn w52_home_hero_reverse_reuses_exact_still_when_its_transition_retires() {
        for animate in [true, false] {
            let (ctx, fixture, cards, urls, mut textures) = w28_still_fixture();
            let old_size = vec2(640.0, 320.0);
            let wide = vec2(1152.0, 300.0);
            let density = ctx.pixels_per_point();
            let a = home_hero_uri(&urls[0], old_size, density);
            let b = home_hero_uri(&urls[1], old_size, density);
            let grown = held_resize_uri(&a, wide, density).unwrap();
            fixture.set(&a, true);
            fixture.set(&b, true);
            fixture.set(&home_hero_uri(&urls[0], wide, density), false);
            fixture.set(&grown, false);

            let aid = w28_paint_stills(&ctx, &mut textures, &cards, old_size, Some(0), 1.0).1[0].0;
            assert_eq!(
                w28_paint_stills(&ctx, &mut textures, &cards, old_size, Some(1), 1.05).1,
                vec![(aid, 255)]
            );
            let blended = w28_paint_stills(&ctx, &mut textures, &cards, old_size, Some(1), 1.15).1;
            assert_eq!(blended.len(), 2);
            let bid = blended[1].0;
            // Reversal and new screen geometry must not cut off the
            // existing blend while B is still translucent.
            let reverse = w28_paint_stills(&ctx, &mut textures, &cards, wide, Some(0), 1.20).1;
            assert_eq!(reverse.iter().map(|pair| pair.0).collect::<Vec<_>>(), [aid, bid]);

            let at = if animate { 1.40 } else { 1.21 };
            let (uri, shown) = paint_stills_with_motion(&ctx, &mut textures, &cards, wide, Some(0), at, animate);
            assert_eq!(uri.as_deref(), Some(a.as_str()), "no wait for a bigger bucket of A");
            assert_eq!(shown, vec![(if animate { bid } else { aid }, 255)]);
            let (uri, settled) = paint_stills_with_motion(&ctx, &mut textures, &cards, wide, Some(0), 1.80, animate);
            assert_eq!(uri.as_deref(), Some(a.as_str()));
            assert_eq!(settled, vec![(aid, 255)]);

            // A ready enlargement swaps only A's resolution, leaving no B.
            fixture.set(&grown, true);
            let (uri, enlarged) = paint_stills_with_motion(&ctx, &mut textures, &cards, wide, Some(0), 1.90, animate);
            assert_eq!(uri.as_deref(), Some(grown.as_str()));
            assert_eq!(enlarged.len(), 1);
            assert_eq!(enlarged[0].1, 255);
            assert!(![aid, bid].contains(&enlarged[0].0));
        }
    }

    #[test]
    fn m26j_hero_direct_reverse_resumes_only_the_live_retiring_source_pose() {
        for valid_lease in [true, false] {
            let (ctx, fixture, cards, urls, mut textures) = w28_still_fixture();
            let size = vec2(640.0, 320.0);
            let density = ctx.pixels_per_point();
            let [a, b, c] = urls.map(|url| home_hero_uri(&url, size, density));
            fixture.set(&a, true);
            fixture.set(&b, false);
            fixture.set(&c, false);
            let mut draw = |app, at| w28_paint_stills(&ctx, &mut textures, &cards, size, Some(app), at);
            let aid = draw(0, 1.0).1[0].0;
            // B's slow decode does not alter A's 25s pose or show neutral.
            assert_eq!(draw(1, 26.0).1, vec![(aid, 255)]);
            fixture.set(&b, true);
            assert_eq!(draw(1, 26.10).1, vec![(aid, 255)]);
            let ab = draw(2, 26.20).1;
            assert_eq!(ab.len(), 2);
            assert_eq!(ab[0].0, aid);
            let bid = ab[1].0;
            fixture.set(&c, true); // C's late completion is superseded by A.
            let (uri, reversed) = draw(0, 26.25);
            assert_eq!(uri.as_deref(), Some(b.as_str()));
            assert_eq!(reversed.iter().map(|pair| pair.0).collect::<Vec<_>>(), [aid, bid]);
            if !valid_lease {
                ctx.forget_image(&a);
                assert!(ctx.tex_manager().read().meta(aid).is_none());
            }

            // On admission the next fade starts from fully painted B, not
            // from a blank frame or a third layer finished out of order.
            let (uri, entered) = draw(0, 26.41);
            assert_eq!(uri.as_deref(), Some(a.as_str()));
            assert_eq!(entered, vec![(bid, 255)]);
            let focus_pose = |scene: &Scene| {
                let sample = scene.sample_time.unwrap();
                (scene.active_elapsed(sample), scene.active_zoom(sample))
            };
            let scene = ctx.data(|d| d.get_temp::<Scene>(key())).unwrap();
            let (elapsed, z) = focus_pose(&scene);
            let expected = if valid_lease { 25.0 } else { 0.0 };
            assert!((elapsed - expected).abs() < 0.00001);
            assert_eq!(z, zoom(expected));
            assert_eq!(scene.transition_direction, -1);
            let admitted_id = scene.active.unwrap().texture.id;
            assert_eq!(admitted_id == aid, valid_lease);
            let blended = draw(0, 26.56).1;
            assert_eq!(blended.iter().map(|pair| pair.0).collect::<Vec<_>>(), [bid, admitted_id]);
            assert_eq!(draw(0, 26.80).1, vec![(admitted_id, 255)]);
        }
    }

    #[test]
    fn m26j_hero_reversal_anchor_rejects_changed_custom_source_and_static_mode() {
        let ctx = Context::default();
        let custom_art = |uri: &str| {
            let handle = ctx.load_texture(
                uri,
                egui::ColorImage::filled([64, 32], Color32::WHITE),
                egui::TextureOptions::LINEAR,
            );
            Art {
                app: 11,
                uri: uri.into(),
                texture: SizedTexture::from_handle(&handle),
                _owner: Some(handle),
            }
        };
        let a = custom_art("fixture:custom/a");
        let replacement = custom_art("fixture:custom/a");
        assert_ne!(a.texture.id, replacement.texture.id);
        let b = Art {
            app: 22,
            uri: "fixture:still/b".into(),
            _owner: None,
            texture: SizedTexture { id: egui::TextureId::User(22), size: vec2(64.0, 32.0) },
        };
        for (next, moving, expected) in [
            (a.clone(), true, 25.0),
            (replacement.clone(), true, 0.0),
            (a.clone(), false, 0.0),
        ] {
            let mut scene = Scene::default();
            scene.select(22, 1, 40.0);
            scene.present(Some(b.clone()), false, 40.0, true);
            scene.sampled_motion = true;
            scene.select(11, 0, 41.0);
            scene.present_retiring(Some(next), false, 41.0, moving, Some((&a, 25.0)));
            assert_eq!(scene.active_elapsed(41.0), expected);
            assert_eq!(scene.inactive.is_some(), moving);
        }
    }

    #[test]
    fn w52_hero_reduced_motion_neutral_reverse_revalidates_selected_exit() {
        for valid_lease in [true, false] {
            let (ctx, fixture, cards, urls, mut textures) = w28_still_fixture();
            let old_size = vec2(640.0, 320.0);
            let wide = vec2(1152.0, 300.0);
            let density = ctx.pixels_per_point();
            let a = home_hero_uri(&urls[0], old_size, density);
            let b = home_hero_uri(&urls[1], old_size, density);
            let grown = held_resize_uri(&a, wide, density).unwrap();
            let pending_a = home_hero_uri(&urls[0], wide, density);
            fixture.set(&a, true);
            fixture.set(&b, true);
            fixture.set(&pending_a, false);
            fixture.set(&grown, false);

            let aid = w28_paint_stills(&ctx, &mut textures, &cards, old_size, Some(0), 1.0).1[0].0;
            w28_paint_stills(&ctx, &mut textures, &cards, old_size, Some(1), 1.05);
            let blend = w28_paint_stills(&ctx, &mut textures, &cards, old_size, Some(1), 1.15).1;
            assert_eq!(blend.len(), 2);
            let bid = blend[1].0;
            let reverse = w28_paint_stills(&ctx, &mut textures, &cards, wide, Some(0), 1.20).1;
            assert_eq!(reverse.iter().map(|pair| pair.0).collect::<Vec<_>>(), [aid, bid]);
            if !valid_lease {
                ctx.forget_image(&a);
                let TexturePoll::Ready { texture } = ctx
                    .try_load_texture(&a, egui::TextureOptions::LINEAR, Default::default()).unwrap()
                else { panic!("expected replacement fixture texture") };
                assert_ne!(texture.id, aid);
            }

            // Neutral focus retains A as the latest selection, not B as the
            // partly painted incoming card. A new sized decode is pending.
            let (uri, result) = paint_stills_with_motion(&ctx, &mut textures, &cards, wide, None, 1.21, false);
            if valid_lease {
                assert_eq!(uri.as_deref(), Some(a.as_str()));
                assert_eq!(result, vec![(aid, 255)]);
            } else {
                assert_eq!(uri.as_deref(), Some(pending_a.as_str()));
                assert!(result.is_empty(), "never revive a stale A or paint B as A");
            }
        }
    }

    #[test]
    fn w52_hero_pending_neighbor_after_static_mode_starts_from_unit_zoom() {
        let (ctx, fixture, cards, urls, mut textures) = w28_still_fixture();
        let size = vec2(640.0, 320.0);
        let density = ctx.pixels_per_point();
        let a = home_hero_uri(&urls[0], size, density);
        let b = home_hero_uri(&urls[1], size, density);
        fixture.set(&a, true);
        fixture.set(&b, false);
        let aid = w28_paint_stills(&ctx, &mut textures, &cards, size, Some(0), 1.0).1[0].0;
        w28_paint_stills(&ctx, &mut textures, &cards, size, Some(0), 26.0);
        let read_scene = || ctx.data(|d| d.get_temp::<Scene>(key()).unwrap());
        let before = read_scene();
        assert!((before.active_zoom(before.sample_time.unwrap()) - 1.1).abs() < 0.00001);

        let still = paint_stills_with_motion(&ctx, &mut textures, &cards, size, Some(1), 26.1, false);
        assert!(still.1.is_empty(), "a static pending B must not paint wrong-app A");
        let resume = paint_stills_with_motion(&ctx, &mut textures, &cards, size, Some(1), 26.2, true);
        assert_eq!(resume.1, vec![(aid, 255)]);
        let resumed = read_scene();
        assert_eq!(resumed.active_elapsed(resumed.sample_time.unwrap()), 0.0);
        assert_eq!(resumed.active_zoom(resumed.sample_time.unwrap()), 1.0);

        fixture.set(&b, true);
        assert_eq!(w28_paint_stills(&ctx, &mut textures, &cards, size, Some(1), 26.3).1, vec![(aid, 255)]);
        let cross = read_scene();
        assert_eq!(cross.inactive.as_ref().unwrap().texture.id, aid);
        assert_eq!(cross.outgoing_zoom(), 1.0);
    }

    #[test]
    fn w52_hero_hidden_reduced_motion_retires_old_fade_before_normal_return() {
        let (ctx, fixture, cards, urls, mut textures) = w28_still_fixture();
        let size = vec2(640.0, 320.0);
        let density = ctx.pixels_per_point();
        fixture.set(&home_hero_uri(&urls[0], size, density), true);
        fixture.set(&home_hero_uri(&urls[1], size, density), true);
        let aid = w28_paint_stills(&ctx, &mut textures, &cards, size, Some(0), 1.0).1[0].0;
        w28_paint_stills(&ctx, &mut textures, &cards, size, Some(1), 1.05);
        let blend = w28_paint_stills(&ctx, &mut textures, &cards, size, Some(1), 1.15).1;
        assert_eq!(blend.len(), 2);
        assert_eq!(blend[0].0, aid);
        let bid = blend[1].0;
        // The hidden stage observes both preference edges, but paints neither.
        for (at, animate) in [(1.20, false), (8.0, true)] {
            assert!(paint_stills_with_visibility(&ctx, &mut textures, &cards, size, None, at, animate, false).1.is_empty());
            let scene = ctx.data(|d| d.get_temp::<Scene>(key())).unwrap();
            assert!(scene.preference.snap_due && scene.warm_probe.is_none());
        }
        let shown = w28_paint_stills(&ctx, &mut textures, &cards, size, Some(1), 9.0).1;
        assert_eq!(shown, vec![(bid,255)], "never revive the pre-preference outgoing blend");
        let snapped = ctx.data(|d| d.get_temp::<Scene>(key())).unwrap();
        assert!(!snapped.sampled_motion && !snapped.preference.snap_due && snapped.inactive.is_none());
        assert_eq!(snapped.active_zoom(snapped.sample_time.unwrap()), 1.0);
        assert_eq!(w28_paint_stills(&ctx, &mut textures, &cards, size, Some(1), 9.1).1, shown);
        let resumed = ctx.data(|d| d.get_temp::<Scene>(key())).unwrap();
        assert!(resumed.sampled_motion);
        assert_eq!(resumed.active_elapsed(resumed.sample_time.unwrap()), 0.0);
        assert_eq!(resumed.active_zoom(resumed.sample_time.unwrap()), 1.0);
        w28_paint_stills(&ctx, &mut textures, &cards, size, Some(1), 10.1);
        let advancing = ctx.data(|d| d.get_temp::<Scene>(key())).unwrap();
        assert!(advancing.active_zoom(advancing.sample_time.unwrap()) > 1.0);
    }

    #[test]
    fn w52_hero_static_neutral_pending_retires_old_completion_target() {
        let (ctx, fixture, cards, urls, mut textures) = w28_still_fixture();
        let size = vec2(640.0, 320.0);
        let density = ctx.pixels_per_point();
        let a = home_hero_uri(&urls[0], size, density);
        let b = home_hero_uri(&urls[1], size, density);
        fixture.set(&a, true);
        fixture.set(&b, false);
        let aid = w28_paint_stills(&ctx, &mut textures, &cards, size, Some(0), 1.0).1[0].0;
        assert!(paint_stills_with_motion(&ctx, &mut textures, &cards, size, Some(1), 1.1, false).1.is_empty());
        assert!(paint_stills_with_motion(&ctx, &mut textures, &cards, size, None, 1.2, false).1.is_empty());
        let pending = ctx.data(|d| d.get_temp::<Scene>(key())).unwrap();
        assert_eq!(pending.active.as_ref().unwrap().texture.id, aid);
        assert!(pending.permits_custom_completion_wake(cards[1].app_id, false, true));
        assert!(!pending.permits_custom_completion_wake(cards[1].app_id, true, true),
            "ordinary neutral motion still holds the resident composition");
        fixture.set(&b, true);
        let shown = paint_stills_with_motion(&ctx, &mut textures, &cards, size, None, 1.3, false).1;
        assert_eq!(shown.len(), 1);
        assert_ne!(shown[0].0, aid);
        assert_eq!(shown[0].1, 255);
        let settled = ctx.data(|d| d.get_temp::<Scene>(key())).unwrap();
        assert!(!settled.permits_custom_completion_wake(cards[1].app_id, false, true));
        assert_eq!(settled.active_zoom(settled.sample_time.unwrap()), 1.0);
        assert!(!settled.sampled_motion && settled.inactive.is_none() && settled.warm_probe.is_none());
    }

    #[test]
    fn w52_home_hero_static_reverse_rejects_replaced_outgoing_texture_id() {
        let (ctx, fixture, cards, urls, mut textures) = w28_still_fixture();
        let old_size = vec2(640.0, 320.0);
        let wide = vec2(1152.0, 300.0);
        let density = ctx.pixels_per_point();
        let a = home_hero_uri(&urls[0], old_size, density);
        let b = home_hero_uri(&urls[1], old_size, density);
        fixture.set(&a, true);
        fixture.set(&b, true);
        let aid = w28_paint_stills(&ctx, &mut textures, &cards, old_size, Some(0), 1.0).1[0].0;
        w28_paint_stills(&ctx, &mut textures, &cards, old_size, Some(1), 1.05);
        assert_eq!(w28_paint_stills(&ctx, &mut textures, &cards, old_size, Some(1), 1.15).1.len(), 2);

        // The old URI can have a new cache ID; missing art must not revive A's
        // stale handle or display B under the A selection in reduced motion.
        ctx.forget_image(&a);
        let TexturePoll::Ready { texture } = ctx
            .try_load_texture(&a, egui::TextureOptions::LINEAR, Default::default()).unwrap()
        else { panic!("expected replacement fixture texture") };
        assert_ne!(texture.id, aid);
        let pending_a = home_hero_uri(&urls[0], wide, density);
        fixture.set(&pending_a, false);
        let (uri, shown) = paint_stills_with_motion(&ctx, &mut textures, &cards, wide, Some(0), 1.20, false);
        assert_eq!(uri.as_deref(), Some(pending_a.as_str()));
        assert!(shown.is_empty());
    }

    // Minimal in-memory renderer ledger: consume every ordered delta for one
    // Verify the real mesh uploads are resident before this frame retires frees.
    fn apply_hero_texture_frame(
        output: &mut egui::FullOutput,
        textures: &mut crate::test_textures::FrameTextures,
        drawn: &[(egui::TextureId, u8)],
    ) {
        textures.with_frame(output, |frame, _| {
            assert!(drawn.iter().all(|(id, _)| frame.image(*id).is_some()));
        });
    }

    #[test]
    fn w52_hero_covered_cold_home_never_requests_art_or_held_resize() {
        let (ctx, fixture, cards, urls, mut initial) = w28_still_fixture_with_textures();
        let mut textures = crate::test_textures::FrameTextures::default();
        textures.finish(&mut initial);
        let small = egui::vec2(640., 320.);
        let large = egui::vec2(1280., 640.);
        fixture.set(&home_hero_uri(&urls[0], small, ctx.pixels_per_point()), true);
        let mut draw = |size: egui::Vec2, foreground: bool, time: f64| {
            let rect = Rect::from_min_size(egui::Pos2::ZERO, size);
            let mut evidence = (None, Vec::new());
            let mut out = ctx.run_ui(egui::RawInput {
                screen_rect: Some(rect), time: Some(time), ..Default::default()
            }, |ui| {
                ui.set_clip_rect(rect);
                let mut shapes = Vec::new();
                let uri = paint(ui, rect, &cards, foreground.then_some(0), None, time, 1.,
                    true, foreground, true, 1, &mut shapes);
                let drawn = shapes.into_iter().filter_map(|s| match s {
                    egui::Shape::Mesh(m) => Some((m.texture_id, m.vertices.iter().map(|v| v.color.a()).max().unwrap_or(0))),
                    _ => None,
                }).collect();
                evidence = (uri, drawn);
            });
            apply_hero_texture_frame(&mut out, &mut textures, &evidence.1);
            evidence
        };
        let cold = draw(small, false, 0.0);
        assert!(cold.0.is_none() && cold.1.is_empty(), "a covered cold Home did not load its ready still");
        let live = draw(small, true, 0.1);
        assert!(live.0.is_some() && !live.1.is_empty());
        let covered = draw(large, false, 12.);
        assert_eq!(covered, live, "covered resize keeps the already painted surface");
        let scene = ctx.data(|d| d.get_temp::<Scene>(key())).unwrap();
        assert!(scene.held_upgrade.is_none() && scene.warm_probe.is_none());
        assert_eq!(draw(small, true, 42.), live, "resume samples the retained pose before advancing again");
    }

    #[test]
    fn w52_hero_texture_frame_consumes_ordered_whole_patches_then_free() {
        use egui::epaint::ImageDelta;
        let id = egui::TextureId::Managed(71);
        let options = egui::TextureOptions::LINEAR;
        let image = |size| egui::ColorImage::filled(size, Color32::WHITE);
        let mut textures = crate::test_textures::FrameTextures::default();
        let mut output = egui::FullOutput::default();
        output.textures_delta.push(id, ImageDelta::full(image([4, 4]), options));
        output.textures_delta.push(id, ImageDelta::partial([1, 1], image([2, 2]), options));
        output.textures_delta.push(id, ImageDelta::partial([3, 3], image([1, 1]), options));
        textures.with_frame(&mut output, |frame, _| {
            assert_eq!(frame.image(id).map(|image| image.size), Some([4, 4]));
        });
        assert!(output.textures_delta.is_empty());
        output.textures_delta.push(id, ImageDelta::partial([0, 0], image([1, 1]), options));
        output.textures_delta.free(id);
        apply_hero_texture_frame(&mut output, &mut textures, &[(id, 255)]);
        assert!(textures.image(id).is_none(), "draw happens before retirement");
        assert!(output.textures_delta.is_empty());
    }

    #[test]
    #[should_panic(expected = "partial update outside resident image")]
    fn w52_hero_texture_frame_checks_later_patch_not_just_first_delta() {
        use egui::epaint::ImageDelta;
        let id = egui::TextureId::Managed(72);
        let options = egui::TextureOptions::LINEAR;
        let image = |size| egui::ColorImage::filled(size, Color32::WHITE);
        let mut output = egui::FullOutput::default();
        output.textures_delta.push(id, ImageDelta::full(image([4, 4]), options));
        output.textures_delta.push(id, ImageDelta::partial([1, 1], image([2, 2]), options));
        output.textures_delta.push(id, ImageDelta::partial([3, 3], image([2, 1]), options));
        let mut textures = crate::test_textures::FrameTextures::default();
        apply_hero_texture_frame(&mut output, &mut textures, &[(id, 255)]);
    }

    #[test]
    fn w52_hero_terminal_miss_reverse_recovers_only_leased_a_after_resume_and_resize() {
        let (ctx, fixture, cards, urls, mut initial) = w28_still_fixture_with_textures();
        let mut textures = crate::test_textures::FrameTextures::default();
        // Consume the actual initialization frame before any fallible fixture
        // setup. A failed assertion must not panic again when dropping it.
        textures.finish(&mut initial);
        assert!(initial.textures_delta.is_empty());

        let density = ctx.pixels_per_point();
        // Specify physical sizes through the real density: 640x320 and
        // 720x360 share the 768x384 decode bucket, whereas 960x480 needs
        // 1024x512. A same-bucket resize is deliberately not an upgrade.
        let old_size = vec2(640.0, 320.0) / density;
        let same_bucket = vec2(720.0, 360.0) / density;
        let new_size = vec2(960.0, 480.0) / density;
        let a = home_hero_uri(&urls[0], old_size, density);
        let b = home_hero_uri(&urls[1], old_size, density);
        assert_eq!(home_hero_uri(&urls[0], same_bucket, density), a);
        assert_eq!(held_resize_uri(&a, same_bucket, density), None);
        let larger_a = held_resize_uri(&a, new_size, density)
            .expect("fixture must cross a real decode bucket");
        let (old_source, old_cover, old_w, old_h) = parse_sized(&a).unwrap();
        let (new_source, new_cover, new_w, new_h) = parse_sized(&larger_a).unwrap();
        assert_eq!((old_source, old_cover), (new_source, new_cover));
        assert!(!old_cover && new_w > old_w && new_h > old_h);
        assert_eq!((old_w, old_h, new_w, new_h), (768, 384, 1024, 512));
        fixture.set(&a, true);
        fixture.set(&b, false);
        fixture.set(&larger_a, false);

        let mut backdrop = None;
        let mut draw = |size, css, at, focus, foreground| {
            let rect = Rect::from_min_size(egui::Pos2::ZERO, size);
            let mut drawn = Vec::new();
            let mut output = ctx.run_ui(egui::RawInput {
                screen_rect: Some(rect), time: Some(at), ..Default::default()
            }, |ui| {
                ui.set_clip_rect(rect);
                let mut shapes = Vec::new();
                let uri = paint(ui, rect, &cards, focus, None, at, css, true, foreground, true, 1, &mut shapes);
                super::super::sync_home_backdrop(ui.ctx(), &mut backdrop, uri);
                drawn = shapes.into_iter().map(|shape| {
                    let egui::Shape::Mesh(mesh) = shape else { panic!("Hero must be a mesh") };
                    let alpha = mesh.vertices.iter().map(|v| v.color.a()).max().unwrap();
                    (mesh.texture_id, alpha)
                }).collect();
            });
            // Follow renderer order: apply all ordered sets, verify drawn
            // mesh IDs, then free. The delta is fully consumed before drop.
            apply_hero_texture_frame(&mut output, &mut textures, &drawn);
            (backdrop.clone(), drawn)
        };

        let first = draw(old_size, 1.42, 1.0, Some(0), true);
        assert_eq!(first.0.as_deref(), Some(a.as_str()));
        assert_eq!(first.1.len(), 1);
        let a_id = first.1[0].0;
        let _ = draw(old_size, 1.42, 26.0, Some(0), true);
        assert_eq!(draw(old_size, 1.42, 26.04, Some(1), true).1, vec![(a_id, 255)]);
        let scene = ctx.data(|d| d.get_temp::<Scene>(key())).unwrap();
        let frozen_zoom = scene.active_zoom(scene.sample_time.unwrap());
        assert!(frozen_zoom > 1.09);

        fixture.0.lock().unwrap().remove(&b);
        ctx.forget_image(&b);
        assert_eq!(draw(old_size, 1.42, 26.08, Some(1), true), (None, vec![]));
        assert!(ctx.tex_manager().read().meta(a_id).is_some(), "neutral B must not flush A's valid lease");
        assert_eq!(draw(new_size, 1.5, 100.0, None, false), (None, vec![]));
        fixture.set(&home_hero_uri(&urls[1], new_size, density), true); // Late B cannot replace A.
        assert_eq!(draw(new_size, 1.5, 101.0, Some(0), true), (Some(a.clone()), vec![(a_id, 255)]));
        let scene = ctx.data(|d| d.get_temp::<Scene>(key())).unwrap();
        assert!(scene.inactive.is_none());
        assert!((scene.active_zoom(scene.sample_time.unwrap()) - frozen_zoom).abs() < 0.00001);

        // A now switches only its resolution. No fade from late B or reset
        // of the saved anchor when the larger bucket becomes ready.
        fixture.set(&larger_a, true);
        let (uri, drawn) = draw(new_size, 1.5, 101.03, Some(0), true);
        assert_eq!(uri.as_deref(), Some(larger_a.as_str()));
        assert_eq!(drawn.len(), 1);
        assert_ne!(drawn[0].0, a_id);
        assert_eq!(drawn[0].1, 255);
    }

    #[test]
    fn w36_home_hero_pending_reverse_freezes_and_resumes_resident_slow_push() {
        let art = |app| Art {
            app,
            uri: format!("fixture:{app}"),
            texture: SizedTexture { id: egui::TextureId::User(u64::from(app)), size: vec2(320.0, 160.0) },
            _owner: None,
        };
        let mut scene = Scene::default();
        scene.select(11, 0, 0.0);
        scene.present(Some(art(11)), false, 0.0, true);
        scene.sampled_motion = true;
        scene.select(22, 1, 25.0);
        scene.present(None, true, 25.0, true);
        let frozen = scene.active_zoom(31.5);
        assert!((frozen - 1.1).abs() < 0.00001);
        scene.select(11, 0, 32.0);
        scene.present(Some(art(11)), false, 32.0, true);
        assert_eq!(scene.active_zoom(32.0), frozen);
        assert!(scene.active_zoom(35.0) < frozen);
        assert!(scene.inactive.is_none(), "the ready A was already visible");

        scene.select(22, 1, 39.0);
        scene.present(None, true, 39.0, true);
        scene.present(Some(art(22)), false, 40.0, true);
        assert_eq!(scene.active_elapsed(40.0), 0.0, "a late first frame has no catch-up");
        assert_eq!(scene.active_zoom(40.0), 1.0);
        assert!((scene.active_zoom(65.0) - 1.1).abs() < 0.00001);
    }

    #[test]
    fn w47_hero_clock_rejects_rewind_and_reanchors_after_occlusion() {
        let mut scene = Scene::default();
        assert_eq!(scene.clock(10.0, false), 10.0);
        scene.transition_at = 10.0;
        scene.focused_at = 10.0;
        let t = scene.clock(10.125, false);
        let phase = switch_layers(t - scene.transition_at, 1).0.alpha;
        assert_eq!(scene.clock(9.0, false), t);
        assert_eq!(scene.clock(10.0, false), t);
        assert_eq!(switch_layers(scene.clock(10.125, false) - scene.transition_at, 1).0.alpha, phase);
        assert_eq!(scene.clock(f64::NAN, false), t);
        assert_eq!(scene.clock(30.0, false), t, "invalid segment cannot catch up");
        assert_eq!(scene.clock(30.125, false), t + 0.125);
        let held = scene.clock(30.25, true);
        assert_eq!(scene.clock(99.0, true), held);
        assert_eq!(scene.clock(100.0, false), held, "first uncovered sample resumes held pose");
        assert_eq!(scene.clock(100.125, false), held + 0.125);
        assert_eq!(scene.focused_at, 10.0);
        assert_eq!(scene.transition_at, 10.0);
    }

    #[test]
    fn w51_hero_native_resume_without_hidden_frame_never_fast_forwards_fade_or_pts() {
        use crate::odin_resume::{Action, Input};
        let (input, transition) = Input::test_pair();
        let mut scene = Scene::default();
        let boundary = |wake| MotionBoundary { wake, input: Some(input.stamp()) };
        assert_eq!(scene.clock_scoped(10.0, false, boundary(1)), 10.0);
        scene.focused_at = 10.0;
        scene.transition_at = 10.0;
        scene.sampled_motion = true;
        let before = scene.clock_scoped(10.125, false, boundary(1));
        let fade = switch_layers(before - scene.transition_at, 1).0.alpha;
        let zoom_before = scene.active_zoom(before);
        let pts_before = scene.active_elapsed(before);

        // The real monitor changes while this viewport never paints a hidden
        // frame. The next visible sample must not consume the sleep interval.
        transition(Action::PrepareForSleep);
        transition(Action::Resume);
        let resumed = scene.clock_scoped(3610.125, false, boundary(2));
        assert_eq!(resumed, before);
        assert_eq!(switch_layers(resumed - scene.transition_at, 1).0.alpha, fade);
        assert_eq!(scene.active_zoom(resumed), zoom_before);
        assert_eq!(scene.active_elapsed(resumed), pts_before);
        let next = scene.clock_scoped(3610.25, false, boundary(2));
        assert_eq!(next, resumed + 0.125);
        assert!(switch_layers(next - scene.transition_at, 1).0.alpha > fade);
        assert_eq!(scene.active_elapsed(next), pts_before + 0.125);

        // A separate observed prepare/monitor transition and a rewind of
        // raw time also preserve the cursor until the next same-boundary tick.
        transition(Action::PrepareForSleep);
        let prepare_stamp = input.stamp();
        assert!(!input.accepts(prepare_stamp));
        assert_eq!(scene.clock_scoped(5000.0, true, boundary(2)), next);
        transition(Action::Resume);
        assert_eq!(scene.clock_scoped(4.0, false, boundary(3)), next);
        assert_eq!(scene.clock_scoped(4.125, false, boundary(3)), next + 0.125);
        transition(Action::MonitorLost);
        let monitor = scene.clock_scoped(100.0, false, boundary(3));
        assert_eq!(monitor, next + 0.125);
        // Later wake-epoch publication without another monitor edge is also
        // a boundary; no second catch-up or duplicate elapsed interval.
        assert_eq!(scene.clock_scoped(101.0, false, boundary(4)), monitor);
        assert_eq!(scene.clock_scoped(101.125, false, boundary(4)), monitor + 0.125);
        assert_eq!(scene.focused_at, 10.0);
        assert_eq!(scene.transition_at, 10.0);
    }

    #[test]
    fn w51_hero_intermediate_curve_and_meshes_use_the_same_css_contract_at_each_scale() {
        // Independently evaluated RE-9 cubic-bezier(.17,.45,.14,.83)
        // at 1/8, 1/4, 1/2, 3/4, 7/8 of its 300ms keyframe.
        let samples = [(0.125, 0.37308225), (0.25, 0.617181),
            (0.5, 0.8326257), (0.75, 0.9373928), (0.875, 0.9723155)];
        let art = |app| Art {
            app, uri: format!("fixture:{app}"),
            texture: SizedTexture { id: egui::TextureId::User(u64::from(app)), size: vec2(640.0, 320.0) },
            _owner: None,
        };
        let old = art(11);
        let new = art(22);
        for css in [1.0_f32, 1.42, 1.5] {
            let rect = Rect::from_min_size(egui::pos2(13.0, 7.0), vec2(640.0, 320.0) * css);
            for direction in [-1_i8, 1] {
                for (fraction, expected) in samples {
                    let (enter, exit) = switch_layers(FADE * fraction, direction);
                    assert!((enter.alpha - expected).abs() < 0.003);
                    assert!((exit.alpha - (1.0 - expected)).abs() < 0.003);
                    assert_eq!(enter.dx_css, 0.0);
                    assert!((exit.dx_css * css - (-32.0 * f32::from(direction) * expected * css)).abs() < 0.15);
                    let outgoing = art_mesh(&old, rect, rect, zoom(8.0), css, exit).unwrap();
                    let incoming = art_mesh(&new, rect, rect, 1.0, css, enter).unwrap();
                    assert_eq!(outgoing.texture_id, old.texture.id);
                    assert_eq!(incoming.texture_id, new.texture.id);
                    assert!(outgoing.vertices.iter().all(|v| v.pos.is_finite() && v.uv.is_finite()));
                    assert!(incoming.vertices.iter().all(|v| v.pos.is_finite() && v.uv.is_finite()));
                    assert!(outgoing.vertices.iter().any(|v| v.color.a() > 0));
                    assert!(incoming.vertices.iter().any(|v| v.color.a() > 0));
                }
            }
        }
    }

    #[test]
    fn w112_hero_stops_after_two_cycles_and_keeps_bottom_left_anchor() {
        assert_eq!(zoom(0.0), 1.0);
        assert!(zoom(8.0) > 1.03);
        assert!((zoom(25.0) - 1.1).abs() < 0.00001);
        assert!((zoom(42.0) - zoom(8.0)).abs() < 0.00001);
        assert_eq!(zoom(50.0), 1.0);
        assert_eq!(zoom(600.0), 1.0);
        let stage = Rect::from_min_size(egui::pos2(100.0, 30.0), vec2(500.0, 250.0));
        let art = Art {
            app: 1,
            uri: "mock".into(),
            texture: SizedTexture {
                id: egui::TextureId::User(100),
                size: stage.size(),
            },
            _owner: None,
        };
        let a = art_mesh(&art, stage, stage, 1.0, 1.0, SwitchLayer::SETTLED).unwrap();
        let b = art_mesh(&art, stage, stage, zoom(8.0), 1.0, SwitchLayer::SETTLED).unwrap();
        assert_eq!(a.vertices.len(), b.vertices.len());
        for (a, b) in a.vertices.iter().zip(&b.vertices) {
            assert_eq!(a.pos, b.pos, "fixed viewport mask");
            assert_eq!(a.color, b.color);
            if a.pos == stage.left_bottom() {
                assert!((a.uv - b.uv).length() < 0.0001);
            }
        }
        assert!(
            b.vertices
                .iter()
                .any(|v| v.pos.y == stage.top() && v.uv.y > 0.01)
        );
    }

    #[test]
    fn m28j_hero_occluded_minimized_and_invisible_ui_pause_without_hidden_repaints() {
        for mode in 0..3 {
            let (ctx, fixture, cards, urls, mut initial) = w28_still_fixture_with_textures();
            let mut textures = crate::test_textures::FrameTextures::default();
            apply_hero_texture_frame(&mut initial, &mut textures, &[]);
            let density = ctx.pixels_per_point();
            let size = vec2(640.0, 320.0) / density;
            for url in &urls {
                fixture.set(&home_hero_uri(url, size, density), true);
            }
            let rect = Rect::from_min_size(egui::Pos2::ZERO, size);
            let mut step = |at: f64, focus: usize, viewport: egui::ViewportInfo, hide_ui: bool| {
                let mut raw = egui::RawInput {
                    screen_rect: Some(rect),
                    time: Some(at),
                    focused: true,
                    ..Default::default()
                };
                raw.viewports.insert(egui::ViewportId::ROOT, viewport);
                let mut meshes = Vec::new();
                let mut out = ctx.run_ui(raw, |ui| {
                    ui.set_clip_rect(rect);
                    if hide_ui {
                        ui.set_invisible();
                    }
                    let mut shapes = Vec::new();
                    let _ = paint(
                        ui, rect, &cards, Some(focus), None, at, 1.42, true, true, true, 1,
                        &mut shapes,
                    );
                    meshes = shapes
                        .into_iter()
                        .map(|shape| {
                            let egui::Shape::Mesh(mesh) = shape else {
                                panic!("Hero mesh expected")
                            };
                            mesh
                        })
                        .collect();
                });
                let drawn: Vec<_> = meshes
                    .iter()
                    .map(|mesh| {
                        (
                            mesh.texture_id,
                            mesh.vertices.iter().map(|v| v.color.a()).max().unwrap_or(0),
                        )
                    })
                    .collect();
                apply_hero_texture_frame(&mut out, &mut textures, &drawn);
                (meshes, out.viewport_output[&egui::ViewportId::ROOT].repaint_delay)
            };
            let normal = egui::ViewportInfo {
                focused: Some(true),
                occluded: Some(false),
                minimized: Some(false),
                ..Default::default()
            };
            let _ = step(1.0, 0, normal.clone(), false);
            let _ = step(11.0, 1, normal.clone(), false);
            let (mid_blend, delay) = step(11.12, 1, normal.clone(), false);
            assert_eq!(mid_blend.len(), 2);
            assert!(delay <= Duration::from_millis(9));

            // Stale focus/foreground flags must still pause and emit zero
            // repaints when the window is occluded by a background game,
            // minimized, or rendered inside an invisible UI pass.
            let hidden_vp = match mode {
                0 => egui::ViewportInfo {
                    focused: Some(true),
                    occluded: Some(true),
                    minimized: Some(false),
                    ..Default::default()
                },
                1 => egui::ViewportInfo {
                    focused: Some(true),
                    occluded: Some(false),
                    minimized: Some(true),
                    ..Default::default()
                },
                _ => normal.clone(),
            };
            let (hidden, hidden_delay) = step(90.0, 2, hidden_vp, mode == 2);
            assert!(hidden.is_empty());
            assert_eq!(hidden_delay, Duration::MAX);
            let paused = ctx.data(|d| d.get_temp::<Scene>(key())).unwrap();
            assert_eq!(paused.selection.map(|(app, _)| app), Some(cards[1].app_id));
            assert!(paused.warm_probe.is_none() && paused.preloaded.is_none());

            // Return resumes the exact held two-layer pose without jumping.
            let (resumed, resume_delay) = step(150.0, 1, normal.clone(), false);
            assert_eq!(resumed.len(), 2);
            assert_eq!(resumed[0].vertices, mid_blend[0].vertices);
            assert_eq!(resumed[1].vertices, mid_blend[1].vertices);
            assert!(resume_delay <= Duration::from_millis(9));
            let (settled, pan_delay) = step(150.25, 1, normal, false);
            assert_eq!(settled.len(), 1);
            assert_eq!(settled[0].texture_id, mid_blend[1].texture_id);
            assert_eq!(pan_delay, PAN_FRAME);
        }
    }

    #[test]
    fn m28j_hero_parked_background_game_refocus_preserves_pose_without_frame_jump() {
        for css in [1.0_f32, 1.42] {
            let (ctx, fixture, cards, urls, mut initial) = w28_still_fixture_with_textures();
            let mut textures = crate::test_textures::FrameTextures::default();
            apply_hero_texture_frame(&mut initial, &mut textures, &[]);
            let density = ctx.pixels_per_point();
            let size = vec2(640.0, 320.0) / density;
            for url in &urls[..2] {
                fixture.set(&home_hero_uri(url, size, density), true);
            }
            let rect = Rect::from_min_size(egui::Pos2::ZERO, size);
            let mut step = |at: f64, focus: usize, focused: bool, events: Vec<egui::Event>| {
                let mut meshes = Vec::new();
                let mut out = ctx.run_ui(
                    egui::RawInput {
                        screen_rect: Some(rect),
                        time: Some(at),
                        focused,
                        events,
                        ..Default::default()
                    },
                    |ui| {
                        ui.set_clip_rect(rect);
                        let mut shapes = Vec::new();
                        let _ = paint(
                            ui, rect, &cards, Some(focus), None, at, css, true, true, true, 1,
                            &mut shapes,
                        );
                        meshes = shapes
                            .into_iter()
                            .map(|shape| {
                                let egui::Shape::Mesh(mesh) = shape else {
                                    panic!("Hero mesh expected")
                                };
                                mesh
                            })
                            .collect();
                    },
                );
                let drawn: Vec<_> = meshes
                    .iter()
                    .map(|mesh| {
                        (
                            mesh.texture_id,
                            mesh.vertices.iter().map(|v| v.color.a()).max().unwrap_or(0),
                        )
                    })
                    .collect();
                apply_hero_texture_frame(&mut out, &mut textures, &drawn);
                (meshes, out.viewport_output[&egui::ViewportId::ROOT].repaint_delay)
            };
            let _ = step(1.0, 0, true, vec![]);
            let _ = step(11.0, 0, true, vec![]);
            let _ = step(11.05, 1, true, vec![]);
            let (before_game, delay) = step(11.17, 1, true, vec![]);
            assert_eq!(before_game.len(), 2);
            assert!(delay <= Duration::from_millis(9));

            // No intervening held paint while the launcher is parked behind a
            // fullscreen game: WindowFocused(true) reanchors raw_time only.
            let (return_first, return_delay) =
                step(131.17, 1, true, vec![egui::Event::WindowFocused(true)]);
            assert_eq!(return_first.len(), 2);
            assert_eq!(return_first[0].vertices, before_game[0].vertices);
            assert_eq!(return_first[1].vertices, before_game[1].vertices);
            assert!(return_delay <= Duration::from_millis(9));

            // Fresh foreground time advances the remaining blend smoothly.
            let (advancing, _) = step(131.22, 1, true, vec![]);
            assert_eq!(advancing.len(), 2);
            let before_in = before_game[1].vertices.iter().map(|v| v.color.a()).max().unwrap();
            let after_in = advancing[1].vertices.iter().map(|v| v.color.a()).max().unwrap();
            assert!(after_in > before_in);

            // An explicit WindowFocused(false) event pauses the visible surface.
            // egui 0.37 can arm an inherent zero-delay settle pass on the event
            // frame itself; Hero must not arm a finite animation timer, and
            // steady unfocused frames must stay frozen and settle to MAX.
            let (blurred, blur_delay) =
                step(131.25, 0, true, vec![egui::Event::WindowFocused(false)]);
            assert_eq!(blurred.len(), 2);
            assert_eq!(blurred[0].vertices, advancing[0].vertices);
            assert_eq!(blurred[1].vertices, advancing[1].vertices);
            assert!(
                blur_delay.is_zero() || blur_delay == Duration::MAX,
                "blur event must not arm a Hero animation timer: {blur_delay:?}"
            );
            let mut idle_delay = blur_delay;
            for dt in [0.05, 0.10] {
                let (held, delay) = step(131.25 + dt, 0, false, vec![]);
                assert_eq!(held.len(), 2);
                assert_eq!(held[0].vertices, advancing[0].vertices);
                assert_eq!(held[1].vertices, advancing[1].vertices);
                assert!(
                    delay.is_zero() || delay == Duration::MAX,
                    "blurred Hero must not arm a finite timer: {delay:?}"
                );
                idle_delay = delay;
            }
            assert_eq!(idle_delay, Duration::MAX);
        }
    }

    #[test]
    fn m28j_hero_covered_reduced_motion_toggle_with_late_target_avoids_black_flash() {
        let (ctx, fixture, cards, urls, mut initial) = w28_still_fixture_with_textures();
        let mut textures = crate::test_textures::FrameTextures::default();
        apply_hero_texture_frame(&mut initial, &mut textures, &[]);
        let density = ctx.pixels_per_point();
        let size = vec2(640.0, 320.0) / density;
        let a = home_hero_uri(&urls[0], size, density);
        let b = home_hero_uri(&urls[1], size, density);
        fixture.set(&a, true);
        fixture.set(&b, false);
        let rect = Rect::from_min_size(egui::Pos2::ZERO, size);
        let mut draw = |at: f64, focus: Option<usize>, foreground: bool, animate: bool| {
            let mut drawn = Vec::new();
            let mut uri = None;
            let mut out = ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(rect),
                    time: Some(at),
                    ..Default::default()
                },
                |ui| {
                    ui.set_clip_rect(rect);
                    let mut shapes = Vec::new();
                    uri = paint(
                        ui, rect, &cards, focus, None, at, 1.42, true, foreground, animate, 1,
                        &mut shapes,
                    );
                    drawn = shapes
                        .into_iter()
                        .map(|shape| {
                            let egui::Shape::Mesh(mesh) = shape else {
                                panic!("Hero mesh expected")
                            };
                            (
                                mesh.texture_id,
                                mesh.vertices.iter().map(|v| v.color.a()).max().unwrap_or(0),
                            )
                        })
                        .collect();
                },
            );
            apply_hero_texture_frame(&mut out, &mut textures, &drawn);
            (uri, drawn, out.viewport_output[&egui::ViewportId::ROOT].repaint_delay)
        };

        let (_, first, _) = draw(1.0, Some(0), true, true);
        assert_eq!(first.len(), 1);
        let aid = first[0].0;
        let _ = draw(26.0, Some(0), true, true);
        let (_, pending_b, _) = draw(26.1, Some(1), true, true);
        assert_eq!(pending_b, vec![(aid, 255)]);

        // Menu opens; user toggles Reduced Motion ON then OFF while covered.
        let (_, covered_off, delay_off) = draw(27.0, None, false, false);
        assert_eq!(covered_off, vec![(aid, 255)]);
        assert_eq!(delay_off, Duration::MAX);
        let (_, covered_on, delay_on) = draw(28.0, None, false, true);
        assert_eq!(covered_on, vec![(aid, 255)]);
        assert_eq!(delay_on, Duration::MAX);

        // Foreground return while late B is still pending must keep A visible
        // at unit zoom instead of flashing blank for one frame.
        let (snap_uri, snap, snap_delay) = draw(29.0, Some(1), true, true);
        assert_eq!(snap_uri.as_deref(), Some(a.as_str()));
        assert_eq!(snap, vec![(aid, 255)]);
        assert_eq!(snap_delay, Duration::ZERO);
        let snapped = ctx.data(|d| d.get_temp::<Scene>(key())).unwrap();
        assert!(!snapped.sampled_motion && !snapped.preference.snap_due);
        assert_eq!(snapped.active_zoom(snapped.sample_time.unwrap()), 1.0);

        let (_, resumed, resumed_delay) = draw(29.01, Some(1), true, true);
        assert_eq!(resumed, vec![(aid, 255)]);
        // ctx.request_repaint() on the snap pass leaves egui 0.37's inherent
        // follow-up settle pass; pending B must not arm pan/fade timers and
        // must settle to Duration::MAX once that pass drains.
        assert!(
            resumed_delay.is_zero() || resumed_delay == Duration::MAX,
            "pending B must not arm a pan/fade timer: {resumed_delay:?}"
        );
        let (_, settled, settled_delay) = draw(29.02, Some(1), true, true);
        assert_eq!(settled, vec![(aid, 255)]);
        assert_eq!(settled_delay, Duration::MAX, "pending B does not spin pan repaints");
        fixture.set(&b, true);
        let (_, start_fade, fade_delay) = draw(29.05, Some(1), true, true);
        assert_eq!(start_fade, vec![(aid, 255)]);
        assert!(fade_delay <= Duration::from_millis(9));
        let cross = ctx.data(|d| d.get_temp::<Scene>(key())).unwrap();
        assert_eq!(cross.outgoing_zoom(), 1.0);
        let (_, mid, _) = draw(29.20, Some(1), true, true);
        assert_eq!(mid.len(), 2);
        assert_eq!(mid[0].0, aid);
        assert_ne!(mid[1].0, aid);
    }

    #[test]
    fn m28j_hero_discarded_pass_and_zero_alpha_tail_do_not_consume_state_or_repaint() {
        let (ctx, fixture, cards, urls, mut initial) = w28_still_fixture_with_textures();
        let mut textures = crate::test_textures::FrameTextures::default();
        apply_hero_texture_frame(&mut initial, &mut textures, &[]);
        let density = ctx.pixels_per_point();
        let size = vec2(640.0, 320.0) / density;
        for url in &urls[..2] {
            fixture.set(&home_hero_uri(url, size, density), true);
        }
        let rect = Rect::from_min_size(egui::Pos2::ZERO, size);
        let mut draw = |at: f64, focus: Option<usize>, hero_rect: Rect, visible: bool, foreground: bool, animate: bool, discard_first: bool| {
            let mut pass0_checked = false;
            let mut shapes_final = Vec::new();
            let mut out = ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(rect),
                    time: Some(at),
                    ..Default::default()
                },
                |ui| {
                    ui.set_clip_rect(rect);
                    let discarding = discard_first && ui.ctx().current_pass_index() == 0;
                    if discarding {
                        ui.ctx().request_discard("m28j synthetic layout discard");
                    }
                    let mut shapes = Vec::new();
                    let _ = paint(
                        ui, hero_rect, &cards, focus, None, at, 1.42, visible, foreground, animate,
                        1, &mut shapes,
                    );
                    if discarding {
                        assert!(shapes.is_empty());
                        let s = ui.ctx().data(|d| d.get_temp::<Scene>(key())).unwrap();
                        assert!(s.preference.snap_due && s.paused_at.is_some());
                        pass0_checked = true;
                    } else {
                        shapes_final = shapes;
                    }
                },
            );
            let drawn: Vec<_> = shapes_final
                .iter()
                .filter_map(|shape| match shape {
                    egui::Shape::Mesh(mesh) => Some((
                        mesh.texture_id,
                        mesh.vertices.iter().map(|v| v.color.a()).max().unwrap_or(0),
                    )),
                    _ => None,
                })
                .collect();
            apply_hero_texture_frame(&mut out, &mut textures, &drawn);
            assert_eq!(pass0_checked, discard_first);
            (drawn, out.viewport_output[&egui::ViewportId::ROOT].repaint_delay)
        };

        let _ = draw(1.0, Some(0), rect, true, true, true, false);
        let _ = draw(1.05, Some(1), rect, true, true, true, false);
        let (blend, _) = draw(1.15, Some(1), rect, true, true, true, false);
        assert_eq!(blend.len(), 2);
        let bid = blend[1].0;
        let _ = draw(2.0, None, rect, false, false, false, false);
        let _ = draw(3.0, None, rect, false, false, true, false);

        // Pass 0 is discarded before paint(); Pass 1 must still execute the
        // single snap recovery cleanly without reviving the old blend.
        let (recovered, _) = draw(4.0, Some(1), rect, true, true, true, true);
        assert_eq!(recovered, vec![(bid, 255)]);
        let snapped = ctx.data(|d| d.get_temp::<Scene>(key())).unwrap();
        assert!(!snapped.sampled_motion && !snapped.preference.snap_due && snapped.inactive.is_none());

        // Scrolled to the final 0-alpha bottom tail: no zero-alpha mesh or
        // hidden pan repaint. Visible recommended-tab band still paints.
        let _ = draw(4.1, Some(1), rect, true, true, true, false);
        let zero_tail = rect.translate(vec2(0.0, -(rect.height() - 0.5)));
        let (tail_drawn, tail_delay) = draw(4.2, Some(1), zero_tail, true, true, true, false);
        assert!(tail_drawn.is_empty());
        assert_eq!(tail_delay, Duration::MAX);
        let tail_scene = ctx.data(|d| d.get_temp::<Scene>(key())).unwrap();
        assert!(tail_scene.warm_probe.is_none() && tail_scene.preloaded.is_none());
        let recommended_band = rect.translate(vec2(0.0, -(rect.height() * 0.88)));
        let (band_drawn, band_delay) = draw(4.3, Some(1), recommended_band, true, true, true, false);
        assert_eq!(band_drawn.len(), 1);
        assert!(band_drawn[0].1 > 0);
        assert_eq!(band_delay, PAN_FRAME);
    }

    struct W53LangGuard(i18n::Lang);
    impl Drop for W53LangGuard {
        fn drop(&mut self) {
            i18n::set_language(self.0);
        }
    }

    fn w53_solid_png(w: u32, h: u32, rgb: [u8; 3]) -> Vec<u8> {
        let img = image::RgbImage::from_pixel(w, h, image::Rgb(rgb));
        let mut out = std::io::Cursor::new(Vec::new());
        img.write_to(&mut out, image::ImageFormat::Png).unwrap();
        out.into_inner()
    }

    fn w53_card(app_id: AppId, title: &str) -> HomeCarouselCard {
        HomeCarouselCard {
            app_id,
            focus_id: Id::new(("w53-stock-preload", app_id)),
            title: title.to_owned(),
            status_label: String::new(),
            action: None,
            recent_minutes: None,
            installed: false,
            running: false,
            soundtrack: false,
            options_available: false,
            friends_playing: 0,
        }
    }

    fn w53_pixel_matches(actual: Color32, expected: [u8; 3]) -> bool {
        actual.r().abs_diff(expected[0]) <= 2
            && actual.g().abs_diff(expected[1]) <= 2
            && actual.b().abs_diff(expected[2]) <= 2
            && actual.a() == 255
    }

    fn w53_drive_cache(
        rt: &tokio::runtime::Runtime,
        cache: &crate::image_cache::ImageCache,
        url: &str,
    ) {
        rt.block_on(async {
            tokio::time::timeout(Duration::from_secs(5), async {
                while cache.test_is_pending(url) {
                    tokio::task::yield_now().await;
                    tokio::time::sleep(Duration::from_millis(1)).await;
                }
                tokio::task::yield_now().await;
            })
            .await
            .expect("offline ImageCache task must settle");
        });
    }

    struct W53HomeFrame {
        drawn: Vec<(egui::TextureId, u8, Vec<egui::Pos2>, Color32)>,
        uploaded_uris: Vec<String>,
        delay: Duration,
    }

    fn run_w53_stock_preload_case(lang: i18n::Lang, scale: f32) {
        const A_RGB: [u8; 3] = [32, 210, 224];
        const B_RGB: [u8; 3] = [236, 148, 36];

        let _lang_guard = W53LangGuard(i18n::language());
        i18n::set_language(lang);

        let tmp = tempfile::tempdir().unwrap();
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let cache = crate::image_cache::ImageCache::test_offline(
            tmp.path().to_path_buf(),
            rt.handle().clone(),
        );
        let (sized, mut queue) = crate::sized_images::SizedLoader::test_suspended();

        let ctx = Context::default();
        ctx.options_mut(|o| o.reduce_texture_memory = true);
        ctx.set_pixels_per_point(scale);
        ctx.add_bytes_loader(cache.clone());
        ctx.add_image_loader(sized.clone());
        crate::image_cache::install_bounded_texture_loader(&ctx);

        let wakes: std::sync::Arc<std::sync::Mutex<Vec<(egui::ViewportId, Duration)>>> =
            Default::default();
        let deadlines = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        ctx.set_request_repaint_callback({
            let wakes = std::sync::Arc::clone(&wakes);
            let deadlines = std::sync::Arc::clone(&deadlines);
            move |info| {
                wakes.lock().unwrap().push((info.viewport_id, info.delay));
                if info.delay > Duration::ZERO
                    && let Some(source) = crate::sized_images::HomeStockVisit::test_repaint_source()
                {
                    deadlines.lock().unwrap().push((info.viewport_id, info.delay, source));
                }
            }
        });
        let take_wakes = || std::mem::take(&mut *wakes.lock().unwrap());

        let mut textures = crate::test_textures::FrameTextures::default();
        let logical_size = vec2(1920.0, 1080.0) / scale;
        let rect = Rect::from_min_size(egui::Pos2::ZERO, logical_size);
        let make_raw = |vp: egui::ViewportId, at: f64| {
            let mut raw = egui::RawInput {
                viewport_id: vp,
                screen_rect: Some(rect),
                time: Some(at),
                focused: true,
                ..Default::default()
            };
            let info = raw.viewports.entry(vp).or_default();
            info.native_pixels_per_point = Some(scale);
            info.focused = Some(true);
            info.occluded = Some(false);
            info.minimized = Some(false);
            if vp != egui::ViewportId::ROOT {
                info.parent = Some(egui::ViewportId::ROOT);
            }
            raw
        };

        // Drain initial egui warmup passes using the same FrameTextures.
        for step in 0..3 {
            let mut out = ctx.run_ui(make_raw(egui::ViewportId::ROOT, 0.01 * f64::from(step)), |_| {});
            textures.finish(&mut out);
        }

        let card_a = w53_card(53001, "VVVVVV");
        let card_b_ready = w53_card(53002, "TUNIC");
        let card_b_miss = w53_card(53003, "MISS");
        let card_b_join_cold = w53_card(53004, "JOIN-COLD");
        let card_b_corrupt = w53_card(53005, "CORRUPT");
        let card_b_retire = w53_card(53006, "RETIRE");
        let card_b_join_sized = w53_card(53007, "JOIN-SIZED");
        let card_b_shared_cold = w53_card(53008, "SHARED-COLD");
        let card_b_shared_sized = w53_card(53009, "SHARED-SIZED");

        let card_retired = [
            w53_card(53012, "VISIBLE-COLD"), w53_card(53013, "VISIBLE-SIZED"),
            w53_card(53014, "ORDINARY-COLD"), w53_card(53015, "ORDINARY-SIZED"),
        ];

        let mut stock_url = |app_id: AppId| -> (String, String) {
            let mut url = String::new();
            let mut out = ctx.run_ui(make_raw(egui::ViewportId::ROOT, 0.05), |ui| {
                url = gap15::hero_urls(ui, None, app_id).remove(0);
            });
            textures.finish(&mut out);
            let uri = home_hero_uri(&url, logical_size, scale);
            (url, uri)
        };
        let (a_url, a_uri) = stock_url(card_a.app_id);
        let (b_ready_url, b_ready_uri) = stock_url(card_b_ready.app_id);
        let (b_miss_url, b_miss_uri) = stock_url(card_b_miss.app_id);
        let (b_join_cold_url, b_join_cold_uri) = stock_url(card_b_join_cold.app_id);
        let (b_corrupt_url, b_corrupt_uri) = stock_url(card_b_corrupt.app_id);
        let (b_retire_url, b_retire_uri) = stock_url(card_b_retire.app_id);
        let (b_join_sized_url, b_join_sized_uri) = stock_url(card_b_join_sized.app_id);
        let (b_shared_cold_url, b_shared_cold_uri) = stock_url(card_b_shared_cold.app_id);
        let (b_shared_sized_url, b_shared_sized_uri) = stock_url(card_b_shared_sized.app_id);

        let retired_sources = card_retired.each_ref().map(|card| stock_url(card.app_id));

        let a_png = w53_solid_png(160, 80, A_RGB);
        let b_png = w53_solid_png(160, 80, B_RGB);
        for (source, _) in &retired_sources { cache.test_seed_disk(source, &b_png); }
        cache.test_seed_disk(&a_url, &a_png);
        cache.test_seed_disk(&b_ready_url, &b_png);
        cache.test_seed_disk(&b_join_cold_url, &b_png);
        cache.test_seed_disk(&b_corrupt_url, b"corrupt-offline-hero-bytes");
        cache.test_seed_disk(&b_retire_url, &b_png);
        cache.test_seed_disk(&b_join_sized_url, &b_png);
        cache.test_seed_disk(&b_shared_cold_url, &b_png);
        cache.test_seed_disk(&b_shared_sized_url, &b_png);

        // The test harness drives the secondary viewport manually. egui still
        // needs its parent to declare it on every ROOT pass, including the
        // one which unmounts Home. Recreating the child would schedule an
        // immediate initial repaint and mask the pending decode deadline.
        let secondary = std::cell::Cell::new(None::<egui::ViewportId>);
        let retain_secondary = |ui: &mut egui::Ui| {
            if let Some(id) = secondary.get() {
                ui.ctx().show_viewport_deferred(id, Default::default(), |_, _| {});
            }
        };
        let mut backdrop = None;
        let run_home = |textures: &mut crate::test_textures::FrameTextures,
                        backdrop: &mut Option<String>,
                        cards: &[HomeCarouselCard],
                        focus: Option<usize>,
                        at: f64,
                        foreground: bool,
                        visit: u64|
         -> W53HomeFrame {
            let mut meshes = Vec::new();
            let mut out = ctx.run_ui(make_raw(egui::ViewportId::ROOT, at), |ui| {
                retain_secondary(ui);
                ui.set_clip_rect(rect);
                let mut shapes = Vec::new();
                let uri = paint(
                    ui, rect, cards, focus, None, at, scale, true, foreground, true, visit,
                    &mut shapes,
                );
                super::super::sync_home_backdrop(ui.ctx(), backdrop, uri);
                for shape in shapes {
                    let egui::Shape::Mesh(mesh) = shape else {
                        panic!("Hero must emit textured meshes");
                    };
                    let alpha = mesh.vertices.iter().map(|v| v.color.a()).max().unwrap_or(0);
                    let positions: Vec<egui::Pos2> = mesh.vertices.iter().map(|v| v.pos).collect();
                    meshes.push((mesh.texture_id, alpha, positions));
                }
            });
            let mut drawn = Vec::new();
            let mut uploaded_uris = Vec::new();
            textures.with_frame(&mut out, |frame, output| {
                let manager = ctx.tex_manager();
                let manager = manager.read();
                for id in output.textures_delta.set.keys() {
                    if let Some(meta) = manager.meta(*id) {
                        uploaded_uris.push(meta.name.clone());
                    }
                }
                for (id, alpha, positions) in &meshes {
                    let image = frame
                        .image(*id)
                        .expect("drawn Hero texture must be uploaded before frame free");
                    let mid = (image.size[1] / 2) * image.size[0] + (image.size[0] / 2);
                    drawn.push((*id, *alpha, positions.clone(), image.pixels[mid]));
                }
            });
            W53HomeFrame {
                drawn,
                uploaded_uris,
                delay: out.viewport_output[&egui::ViewportId::ROOT].repaint_delay,
            }
        };

        let mount_static_a = |textures: &mut crate::test_textures::FrameTextures,
                              backdrop: &mut Option<String>,
                              base_t: f64,
                              visit: u64,
                              queue: &mut crate::sized_images::SizedTestQueue|
         -> (egui::TextureId, Vec<egui::Pos2>) {
            let cards = [card_a.clone()];
            let mut frame = run_home(textures, backdrop, &cards, Some(0), base_t, true, visit);
            if frame.drawn.is_empty() {
                if cache.test_is_pending(&a_url) {
                    w53_drive_cache(&rt, &cache, &a_url);
                    frame = run_home(textures, backdrop, &cards, Some(0), base_t + 0.01, true, visit);
                }
                if frame.drawn.is_empty() {
                    assert!(sized.test_run_next_job(queue), "decode job expected for baseline A");
                    frame = run_home(textures, backdrop, &cards, Some(0), base_t + 0.02, true, visit);
                }
            }
            assert_eq!(frame.drawn.len(), 1);
            assert_eq!(frame.drawn[0].1, 255);
            assert!(w53_pixel_matches(frame.drawn[0].3, A_RGB));
            // Advance past the 50s 2-cycle slow pan so A is static (no pan timer).
            let _ = run_home(textures, backdrop, &cards, Some(0), base_t + 51.0, true, visit);
            let settled = run_home(textures, backdrop, &cards, Some(0), base_t + 51.05, true, visit);
            assert_eq!(settled.drawn.len(), 1);
            assert_eq!(settled.delay, Duration::MAX);
            assert!(w53_pixel_matches(settled.drawn[0].3, A_RGB));
            (settled.drawn[0].0, settled.drawn[0].2.clone())
        };

        // ---------- Stage A: Cold bytes (warm-only Ready, Failed, and Visible Join) ----------
        let (a_id, a_mesh) = mount_static_a(&mut textures, &mut backdrop, 1.0, 1, &mut queue);
        assert_eq!(backdrop.as_deref(), Some(a_uri.as_str()));

        // A1: Cold bytes -> warm-only probe -> Topbar & QAM -> disk Ready -> 0 wakes, 0 GPU upload.
        let _ = take_wakes();
        let warm_a1 = run_home(
            &mut textures, &mut backdrop, &[card_a.clone(), card_b_ready.clone()],
            Some(0), 52.20, true, 1,
        );
        assert_eq!(warm_a1.delay, Duration::MAX, "warm cold bytes must not schedule short retry");
        assert!(!warm_a1.uploaded_uris.contains(&b_ready_uri));
        assert_eq!(warm_a1.drawn.len(), 1);
        assert_eq!((warm_a1.drawn[0].0, &warm_a1.drawn[0].2), (a_id, &a_mesh));
        assert!(w53_pixel_matches(warm_a1.drawn[0].3, A_RGB));
        assert!(cache.test_is_pending(&b_ready_url));
        assert_eq!(cache.test_waiter_count(&b_ready_url), 0);
        assert_eq!(cache.test_admitted_in_flight(), 1);

        let topbar = run_home(
            &mut textures, &mut backdrop, &[card_a.clone(), card_b_ready.clone()],
            None, 52.21, true, 1,
        );
        assert_eq!(topbar.delay, Duration::MAX);
        assert_eq!((topbar.drawn[0].0, &topbar.drawn[0].2), (a_id, &a_mesh));
        assert!(w53_pixel_matches(topbar.drawn[0].3, A_RGB));
        let qam = run_home(
            &mut textures, &mut backdrop, &[card_a.clone(), card_b_ready.clone()],
            None, 52.22, false, 1,
        );
        assert_eq!(qam.delay, Duration::MAX);
        assert_eq!((qam.drawn[0].0, &qam.drawn[0].2), (a_id, &a_mesh));
        assert!(w53_pixel_matches(qam.drawn[0].3, A_RGB));

        let _ = take_wakes();
        w53_drive_cache(&rt, &cache, &b_ready_url);
        assert!(cache.test_is_ready(&b_ready_url));
        assert!(take_wakes().is_empty(), "warm-only cold bytes completion must not wake");
        assert!(!sized.test_has_entry(&b_ready_uri));
        assert!(ctx.tex_manager().read().allocated().all(|(_, m)| m.name != b_ready_uri));

        // A2: Cold bytes -> warm-only failure + transient Failed re-probe -> 0 wakes, 0 timers.
        let warm_a2 = run_home(
            &mut textures, &mut backdrop, &[card_a.clone(), card_b_miss.clone()],
            Some(0), 52.40, true, 1,
        );
        assert_eq!(warm_a2.delay, Duration::MAX);
        assert!(cache.test_is_pending(&b_miss_url));
        assert_eq!(cache.test_waiter_count(&b_miss_url), 0);
        let _ = run_home(
            &mut textures, &mut backdrop, &[card_a.clone(), card_b_miss.clone()],
            None, 52.41, false, 1,
        );
        let _ = take_wakes();
        w53_drive_cache(&rt, &cache, &b_miss_url);
        assert!(cache.test_is_failed(&b_miss_url));
        assert!(take_wakes().is_empty(), "warm-only cold bytes failure must not wake");
        let warm_failed_reprobe = run_home(
            &mut textures, &mut backdrop, &[card_a.clone(), card_b_miss.clone()],
            Some(0), 52.60, true, 1,
        );
        assert_eq!(warm_failed_reprobe.delay, Duration::MAX, "warm hit on transient Failed must not arm timer");
        assert!(!warm_failed_reprobe.uploaded_uris.contains(&b_miss_uri));

        // A3: Cold bytes warm-only -> B becomes visible foreground -> same task, single wake, renders B.
        let warm_a3 = run_home(
            &mut textures, &mut backdrop, &[card_a.clone(), card_b_join_cold.clone()],
            Some(0), 52.80, true, 1,
        );
        assert_eq!(warm_a3.delay, Duration::MAX);
        assert!(cache.test_is_pending(&b_join_cold_url));
        assert_eq!(cache.test_waiter_count(&b_join_cold_url), 0);
        assert_eq!(cache.test_admitted_in_flight(), 1);
        let _ = run_home(
            &mut textures, &mut backdrop, &[card_a.clone(), card_b_join_cold.clone()],
            None, 52.81, true, 1,
        );
        let join_cold = run_home(
            &mut textures, &mut backdrop, &[card_a.clone(), card_b_join_cold.clone()],
            Some(1), 52.82, true, 1,
        );
        assert_eq!(cache.test_admitted_in_flight(), 1, "visible join must reuse the same bytes task");
        assert_eq!(cache.test_waiter_count(&b_join_cold_url), 1);
        assert_eq!(join_cold.delay, Duration::MAX, "visible join on live bytes fetch needs no 96ms retry");
        assert_eq!((join_cold.drawn[0].0, &join_cold.drawn[0].2), (a_id, &a_mesh));

        let _ = take_wakes();
        w53_drive_cache(&rt, &cache, &b_join_cold_url);
        assert_eq!(
            take_wakes(),
            vec![(egui::ViewportId::ROOT, Duration::ZERO)],
            "visible join on cold bytes must wake ROOT exactly once"
        );
        // The immediate visible-bytes wake leaves one settling pass in egui.
        // It must still draw A while admitting B once; the following pass,
        // with the same job parked, exposes the real bounded decode retry.
        let completion_b = run_home(
            &mut textures, &mut backdrop, &[card_a.clone(), card_b_join_cold.clone()],
            Some(1), 52.83, true, 1,
        );
        assert_eq!(completion_b.delay, Duration::ZERO);
        assert_eq!(completion_b.drawn.len(), 1);
        assert_eq!((completion_b.drawn[0].0, &completion_b.drawn[0].2), (a_id, &a_mesh));
        assert!(!completion_b.uploaded_uris.contains(&b_join_cold_uri));
        assert_eq!(sized.test_queued_jobs(), 1);
        assert_eq!(sized.test_pending_waiters(&b_join_cold_uri), Some(1));
        let queued_b = run_home(
            &mut textures, &mut backdrop, &[card_a.clone(), card_b_join_cold.clone()],
            Some(1), 52.835, true, 1,
        );
        assert_eq!(queued_b.drawn, completion_b.drawn);
        assert!(!queued_b.uploaded_uris.contains(&b_join_cold_uri));
        assert_eq!(sized.test_queued_jobs(), 1);
        assert_eq!(sized.test_pending_waiters(&b_join_cold_uri), Some(1));
        assert!(
            queued_b.delay > Duration::ZERO && queued_b.delay <= Duration::from_millis(325),
            "visible queued decode keeps bounded PENDING_REPAINT: {:?}",
            queued_b.delay
        );
        let _ = take_wakes();
        assert!(sized.test_run_next_job(&mut queue));
        assert!(!sized.test_run_next_job(&mut queue), "only one decode job for URI");
        assert_eq!(
            take_wakes(),
            vec![(egui::ViewportId::ROOT, Duration::ZERO)],
            "visible decode completion must wake ROOT exactly once"
        );
        let enter_b = run_home(
            &mut textures, &mut backdrop, &[card_a.clone(), card_b_join_cold.clone()],
            Some(1), 52.84, true, 1,
        );
        assert_eq!(
            enter_b.uploaded_uris.iter().filter(|u| *u == &b_join_cold_uri).count(),
            1,
            "B uploads to GPU exactly once upon becoming visible"
        );
        let mid_b = run_home(
            &mut textures, &mut backdrop, &[card_a.clone(), card_b_join_cold.clone()],
            Some(1), 52.99, true, 1,
        );
        assert_eq!(mid_b.drawn.len(), 2);
        assert_eq!(mid_b.drawn[0].0, a_id);
        assert!(w53_pixel_matches(mid_b.drawn[1].3, B_RGB));
        let settled_b = run_home(
            &mut textures, &mut backdrop, &[card_a.clone(), card_b_join_cold.clone()],
            Some(1), 53.20, true, 1,
        );
        assert_eq!(settled_b.drawn.len(), 1);
        assert_ne!(settled_b.drawn[0].0, a_id);
        assert_eq!(settled_b.drawn[0].1, 255);
        assert!(w53_pixel_matches(settled_b.drawn[0].3, B_RGB));

        // ---------- Stage B: In-flight resized (Ready, Failed, Retired/Expired/Retry, Visible Join) ----------
        let (a_id2, a_mesh2) = mount_static_a(&mut textures, &mut backdrop, 60.0, 2, &mut queue);

        // B1: In-flight resized warm-only -> Ready (b_ready bytes already Ready from A1).
        assert!(cache.test_is_ready(&b_ready_url));
        let warm_b1 = run_home(
            &mut textures, &mut backdrop, &[card_a.clone(), card_b_ready.clone()],
            Some(0), 112.0, true, 2,
        );
        assert_eq!(warm_b1.delay, Duration::MAX, "warm queued resized must not arm 325ms timer");
        assert!(!warm_b1.uploaded_uris.contains(&b_ready_uri));
        assert_eq!(sized.test_queued_jobs(), 1);
        assert_eq!(sized.test_pending_waiters(&b_ready_uri), Some(0));
        let topbar_b1 = run_home(
            &mut textures, &mut backdrop, &[card_a.clone(), card_b_ready.clone()],
            None, 112.01, true, 2,
        );
        assert_eq!(topbar_b1.delay, Duration::MAX);
        assert_eq!((topbar_b1.drawn[0].0, &topbar_b1.drawn[0].2), (a_id2, &a_mesh2));
        assert!(w53_pixel_matches(topbar_b1.drawn[0].3, A_RGB));
        let _ = take_wakes();
        assert!(sized.test_run_next_job(&mut queue));
        assert!(sized.test_is_ready(&b_ready_uri));
        assert!(take_wakes().is_empty(), "warm-only resized completion must not wake");
        assert!(ctx.tex_manager().read().allocated().all(|(_, m)| m.name != b_ready_uri));

        // B2: In-flight resized warm-only -> Failed (corrupt bytes).
        let _ = run_home(
            &mut textures, &mut backdrop, &[card_a.clone(), card_b_corrupt.clone()],
            Some(0), 112.20, true, 2,
        );
        w53_drive_cache(&rt, &cache, &b_corrupt_url);
        let warm_b2 = run_home(
            &mut textures, &mut backdrop, &[card_a.clone(), card_b_corrupt.clone()],
            Some(0), 112.40, true, 2,
        );
        assert_eq!(warm_b2.delay, Duration::MAX);
        assert_eq!(sized.test_queued_jobs(), 1);
        assert_eq!(sized.test_pending_waiters(&b_corrupt_uri), Some(0));
        let qam_b2 = run_home(
            &mut textures, &mut backdrop, &[card_a.clone(), card_b_corrupt.clone()],
            None, 112.41, false, 2,
        );
        assert_eq!(qam_b2.delay, Duration::MAX);
        let _ = take_wakes();
        assert!(sized.test_run_next_job(&mut queue));
        assert!(sized.test_is_failed(&b_corrupt_uri));
        assert!(take_wakes().is_empty(), "warm-only resized failure must not wake");

        // B3: In-flight resized warm-only -> Expired retirement & capacity Retry backoff.
        let _ = run_home(
            &mut textures, &mut backdrop, &[card_a.clone(), card_b_retire.clone()],
            Some(0), 112.60, true, 2,
        );
        w53_drive_cache(&rt, &cache, &b_retire_url);
        let warm_b3 = run_home(
            &mut textures, &mut backdrop, &[card_a.clone(), card_b_retire.clone()],
            Some(0), 112.80, true, 2,
        );
        assert_eq!(warm_b3.delay, Duration::MAX, "no short timer before expiry");
        assert_eq!(sized.test_queued_jobs(), 1);
        assert_eq!(sized.test_pending_waiters(&b_retire_uri), Some(0));
        let _ = run_home(
            &mut textures, &mut backdrop, &[card_a.clone(), card_b_retire.clone()],
            None, 112.81, true, 2,
        );
        assert!(sized.test_expire_pending(&b_retire_uri));
        let _ = take_wakes();
        assert!(sized.test_run_next_job(&mut queue));
        sized.test_sweep_now();
        assert!(!sized.test_has_entry(&b_retire_uri));
        assert_eq!(sized.test_queued_jobs(), 0);
        assert!(take_wakes().is_empty(), "no wake after expiry retirement");
        let after_expiry = run_home(
            &mut textures, &mut backdrop, &[card_a.clone(), card_b_retire.clone()],
            None, 112.82, true, 2,
        );
        assert_eq!(after_expiry.delay, Duration::MAX, "no short timer after expiry");

        // Warm-only DecodeOutcome::Retry must neither wake nor poison source_retry.
        let hold = sized.test_hold_remaining_budget(b_png.len());
        let warm_retry = run_home(
            &mut textures, &mut backdrop, &[card_a.clone(), card_b_retire.clone()],
            Some(0), 113.00, true, 2,
        );
        assert_eq!(warm_retry.delay, Duration::MAX);
        assert_eq!(sized.test_pending_waiters(&b_retire_uri), Some(0));
        let _ = take_wakes();
        assert!(sized.test_run_next_job(&mut queue));
        assert!(!sized.test_has_entry(&b_retire_uri));
        assert!(take_wakes().is_empty(), "warm-only worker Retry must not schedule repaint_after");
        drop(hold);
        assert_eq!(sized.test_queued_jobs(), 0);
        // Immediate visible admission succeeds without waiting 96ms SOURCE_RETRY.
        let mut out = ctx.run_ui(make_raw(egui::ViewportId::ROOT, 113.01), |ui| {
            assert!(matches!(
                ui.ctx().try_load_image(&b_retire_uri, Default::default()),
                Ok(ImagePoll::Pending { .. })
            ));
        });
        textures.finish(&mut out);
        backdrop = None;
        assert_eq!(sized.test_queued_jobs(), 1, "warm-only Retry must not poison source_retry");
        assert!(sized.test_run_next_job(&mut queue));
        assert!(!sized.test_run_next_job(&mut queue));
        let _ = take_wakes();

        // Re-mount static A for B4 since the direct probe frame above did not draw Home.
        let _ = mount_static_a(&mut textures, &mut backdrop, 114.0, 5, &mut queue);

        // B4: In-flight resized warm-only -> B becomes visible foreground -> same job, single wake.
        let _ = run_home(
            &mut textures, &mut backdrop, &[card_a.clone(), card_b_join_sized.clone()],
            Some(0), 165.20, true, 5,
        );
        w53_drive_cache(&rt, &cache, &b_join_sized_url);
        let warm_b4 = run_home(
            &mut textures, &mut backdrop, &[card_a.clone(), card_b_join_sized.clone()],
            Some(0), 165.40, true, 5,
        );
        assert_eq!(warm_b4.delay, Duration::MAX);
        assert!(!warm_b4.uploaded_uris.contains(&b_join_sized_uri));
        assert_eq!(sized.test_queued_jobs(), 1);
        assert_eq!(sized.test_pending_waiters(&b_join_sized_uri), Some(0));
        let _ = run_home(
            &mut textures, &mut backdrop, &[card_a.clone(), card_b_join_sized.clone()],
            None, 165.41, true, 5,
        );
        let join_sized = run_home(
            &mut textures, &mut backdrop, &[card_a.clone(), card_b_join_sized.clone()],
            Some(1), 165.42, true, 5,
        );
        assert_eq!(sized.test_queued_jobs(), 1, "visible join must not duplicate decode job");
        assert_eq!(sized.test_pending_waiters(&b_join_sized_uri), Some(1));
        assert!(join_sized.delay > Duration::ZERO && join_sized.delay <= Duration::from_millis(325));
        let _ = take_wakes();
        assert!(sized.test_run_next_job(&mut queue));
        assert!(!sized.test_run_next_job(&mut queue));
        assert_eq!(take_wakes(), vec![(egui::ViewportId::ROOT, Duration::ZERO)]);
        let enter_b4 = run_home(
            &mut textures, &mut backdrop, &[card_a.clone(), card_b_join_sized.clone()],
            Some(1), 165.43, true, 5,
        );
        assert_eq!(
            enter_b4.uploaded_uris.iter().filter(|u| *u == &b_join_sized_uri).count(),
            1
        );
        let settled_b4 = run_home(
            &mut textures, &mut backdrop, &[card_a.clone(), card_b_join_sized.clone()],
            Some(1), 165.80, true, 5,
        );
        assert_eq!(settled_b4.drawn.len(), 1);
        assert!(w53_pixel_matches(settled_b4.drawn[0].3, B_RGB));

        // ---------- Stage C: Secondary viewport already has a visible watch + Home unmount ----------
        let other_vp = egui::ViewportId::from_hash_of(("w53-secondary-watch", lang.code(), scale.to_bits()));
        ctx.set_embed_viewports(false);
        secondary.set(Some(other_vp));
        for step in 0..3 {
            let mut out = ctx.run_ui(make_raw(other_vp, 166.0 + 0.01 * f64::from(step)), |_| {});
            textures.finish(&mut out);
        }
        let poll_other_vp = |textures: &mut crate::test_textures::FrameTextures,
                             uri: &str,
                             at: f64|
         -> (Option<(egui::TextureId, Color32)>, Vec<String>, Duration) {
            let mut ready_tex = None;
            let mut out = ctx.run_ui(make_raw(other_vp, at), |ui| {
                ui.set_clip_rect(rect);
                if let Ok(TexturePoll::Ready { texture }) =
                    ui.ctx().try_load_texture(uri, egui::TextureOptions::LINEAR, Default::default())
                {
                    let shape = egui::epaint::RectShape::filled(
                        rect, egui::CornerRadius::ZERO, Color32::WHITE,
                    ).with_texture(
                        texture.id,
                        Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)),
                    );
                    ui.painter().add(egui::Shape::Rect(shape));
                    ready_tex = Some(texture.id);
                }
            });
            let mut sampled = None;
            let mut uploaded = Vec::new();
            textures.with_frame(&mut out, |frame, output| {
                let manager = ctx.tex_manager();
                let manager = manager.read();
                for id in output.textures_delta.set.keys() {
                    if let Some(meta) = manager.meta(*id) {
                        uploaded.push(meta.name.clone());
                    }
                }
                if let Some(id) = ready_tex {
                    let img = frame.image(id).expect("secondary viewport texture resident");
                    let mid = (img.size[1] / 2) * img.size[0] + (img.size[0] / 2);
                    sampled = Some((id, img.pixels[mid]));
                }
            });
            (sampled, uploaded, out.viewport_output[&other_vp].repaint_delay)
        };

        // C1: Secondary viewport watches cold bytes -> Home warms -> Home unmounts -> only other_vp wakes.
        let _ = mount_static_a(&mut textures, &mut backdrop, 170.0, 3, &mut queue);
        assert!(poll_other_vp(&mut textures, &b_shared_cold_uri, 222.0).0.is_none());
        let cold_pass = ctx.cumulative_pass_nr_for(other_vp);
        assert!(cold_pass >= 4, "ROOT must preserve the warmed child");
        assert!(cache.test_is_pending(&b_shared_cold_url));
        assert_eq!(cache.test_waiter_count(&b_shared_cold_url), 1);
        assert_eq!(cache.test_admitted_in_flight(), 1);
        let root_warm_c1 = run_home(
            &mut textures, &mut backdrop, &[card_a.clone(), card_b_shared_cold.clone()],
            Some(0), 222.05, true, 3,
        );
        assert_eq!(root_warm_c1.delay, Duration::MAX);
        assert_eq!(cache.test_admitted_in_flight(), 1, "shared warm must not duplicate bytes task");
        assert_eq!(cache.test_waiter_count(&b_shared_cold_url), 1, "warm must not add ROOT waiter");
        // Unmount Home on ROOT without forgetting other_vp's canonical key.
        let mut unmount_c1 = ctx.run_ui(make_raw(egui::ViewportId::ROOT, 222.06), retain_secondary);
        textures.finish(&mut unmount_c1);
        assert_eq!(ctx.cumulative_pass_nr_for(other_vp), cold_pass);
        backdrop = None;
        assert!(ctx.data(|d| d.get_temp::<Scene>(key())).is_none());
        assert!(cache.test_is_pending(&b_shared_cold_url), "Home leave must not forget shared bytes key");
        let _ = take_wakes();
        w53_drive_cache(&rt, &cache, &b_shared_cold_url);
        assert_eq!(
            take_wakes(),
            vec![(other_vp, Duration::ZERO)],
            "only secondary viewport wakes when shared cold bytes finish"
        );
        let (c1_completion, c1_uploads, c1_wake) =
            poll_other_vp(&mut textures, &b_shared_cold_uri, 222.07);
        assert!(c1_completion.is_none() && c1_uploads.iter().all(|u| u != &b_shared_cold_uri));
        assert_eq!(c1_wake, Duration::ZERO, "visible bytes wake is viewport-local");
        assert_eq!(sized.test_queued_jobs(), 1);
        let (c1_pending, _, c1_delay) = poll_other_vp(&mut textures, &b_shared_cold_uri, 222.075);
        assert!(c1_pending.is_none());
        assert!(c1_delay > Duration::ZERO && c1_delay <= Duration::from_millis(325),
            "cold join deadline {c1_delay:?}, scale={scale}");
        assert_eq!(sized.test_queued_jobs(), 1);
        let _ = take_wakes();
        assert!(sized.test_run_next_job(&mut queue));
        assert_eq!(take_wakes(), vec![(other_vp, Duration::ZERO)]);
        let (c1_ready, c1_uploaded, _) = poll_other_vp(&mut textures, &b_shared_cold_uri, 222.08);
        assert_eq!(c1_uploaded.iter().filter(|u| *u == &b_shared_cold_uri).count(), 1);
        assert!(w53_pixel_matches(c1_ready.expect("secondary viewport drew B").1, B_RGB));

        // C2: Secondary viewport watches in-flight resized -> Home warms -> Home unmounts -> only other_vp wakes.
        let _ = mount_static_a(&mut textures, &mut backdrop, 230.0, 4, &mut queue);
        assert!(poll_other_vp(&mut textures, &b_shared_sized_uri, 282.0).0.is_none());
        w53_drive_cache(&rt, &cache, &b_shared_sized_url);
        let (c2_completion, _, c2_wake) = poll_other_vp(&mut textures, &b_shared_sized_uri, 282.01);
        assert!(c2_completion.is_none());
        assert_eq!(c2_wake, Duration::ZERO);
        let (c2_pending, _, c2_delay) = poll_other_vp(&mut textures, &b_shared_sized_uri, 282.015);
        assert!(c2_pending.is_none());
        assert!(c2_delay > Duration::ZERO && c2_delay <= Duration::from_millis(325));
        assert_eq!(sized.test_queued_jobs(), 1);
        assert_eq!(sized.test_pending_waiters(&b_shared_sized_uri), Some(1));
        let sized_pass = ctx.cumulative_pass_nr_for(other_vp);
        let root_warm_c2 = run_home(
            &mut textures, &mut backdrop, &[card_a.clone(), card_b_shared_sized.clone()],
            Some(0), 282.05, true, 4,
        );
        assert_eq!(root_warm_c2.delay, Duration::MAX);
        assert_eq!(sized.test_queued_jobs(), 1, "shared warm must not duplicate decode job");
        assert_eq!(sized.test_pending_waiters(&b_shared_sized_uri), Some(1), "warm must not add ROOT waiter");
        let mut unmount_c2 = ctx.run_ui(make_raw(egui::ViewportId::ROOT, 282.06), retain_secondary);
        textures.finish(&mut unmount_c2);
        assert_eq!(ctx.cumulative_pass_nr_for(other_vp), sized_pass);
        backdrop = None;
        assert!(ctx.data(|d| d.get_temp::<Scene>(key())).is_none());
        assert!(sized.test_has_entry(&b_shared_sized_uri), "Home leave must not forget shared sized key");
        assert_eq!(sized.test_pending_waiters(&b_shared_sized_uri), Some(1));
        let _ = take_wakes();
        assert!(sized.test_run_next_job(&mut queue));
        assert!(!sized.test_run_next_job(&mut queue));
        assert_eq!(
            take_wakes(),
            vec![(other_vp, Duration::ZERO)],
            "only secondary viewport wakes when shared sized decode completes"
        );
        let (c2_ready, c2_uploaded, _) = poll_other_vp(&mut textures, &b_shared_sized_uri, 282.07);
        assert_eq!(c2_uploaded.iter().filter(|u| *u == &b_shared_sized_uri).count(), 1);
        assert!(w53_pixel_matches(c2_ready.expect("secondary viewport drew shared B").1, B_RGB));
        // C3/C4: unlike warm-only C1/C2, the old Home actually SELECTS B.
        // A remains the resident/drawn backdrop: B cannot be retired by an LRU forget.
        let root = egui::ViewportId::ROOT;
        for (i, (url, uri)) in retired_sources.iter().enumerate() {
            let cold = i % 2 == 0;
            let ordinary_root = i >= 2;
            let base_t = 300.0 + 60.0 * i as f64;
            let t = base_t + 52.0;
            let visit = 30 + 2 * i as u64;
            let cards = [card_a.clone(), card_retired[i].clone()];
            let (a, _) = mount_static_a(&mut textures, &mut backdrop, base_t, visit, &mut queue);
            assert!(poll_other_vp(&mut textures, uri, t).0.is_none());
            if !cold {
                w53_drive_cache(&rt, &cache, url);
                // Deliver the child's byte-completion tick as in C2. While
                // it is outstanding egui coalesces the resize wake with it.
                let (pending, uploads, wake) = poll_other_vp(&mut textures, uri, t + 0.01);
                assert!(pending.is_none() && !uploads.contains(uri));
                assert_eq!(wake, Duration::ZERO);
                let (pending, uploads, delay) = poll_other_vp(&mut textures, uri, t + 0.015);
                assert!(pending.is_none() && !uploads.contains(uri));
                assert!(delay > Duration::ZERO && delay <= Duration::from_millis(325));
                assert_eq!(sized.test_queued_jobs(), 1);
                assert_eq!(sized.test_pending_waiters(uri), Some(1));
            }
            let child_pass = ctx.cumulative_pass_nr_for(other_vp);
            let old = run_home(&mut textures, &mut backdrop, &cards, Some(1), t + 0.02, true, visit);
            assert_eq!(old.drawn.len(), 1);
            assert_eq!(old.drawn[0].0, a);
            assert!(w53_pixel_matches(old.drawn[0].3, A_RGB));
            assert!(!old.uploaded_uris.contains(uri));
            assert_eq!(backdrop.as_deref(), Some(a_uri.as_str()));
            let old_scene = ctx.data(|d| d.get_temp::<Scene>(key())).unwrap();
            assert_eq!(old_scene.selection, Some((card_retired[i].app_id, 1)));
            if cold {
                assert_eq!(cache.test_waiter_count(url), 2);
                assert!(cache.test_home_waiter(url, &ctx, root, &old_scene.stock_visit.visit));
            } else {
                assert_eq!(sized.test_pending_waiters(uri), Some(2));
                assert!(sized.test_home_waiter(uri, &ctx, root, &old_scene.stock_visit.visit));
            }

            let mut gone = ctx.run_ui(make_raw(root, t + 0.03), |ui| {
                retain_secondary(ui);
                if ordinary_root {
                    // C5/C6: another ROOT screen really watches the same job before
                    // end-pass removes Home. Its ordinary witness must win the join.
                    assert!(matches!(ui.ctx().try_load_texture(uri, egui::TextureOptions::LINEAR, Default::default()),
                        Ok(TexturePoll::Pending { .. })));
                }
            });
            textures.finish(&mut gone);
            backdrop = None;
            assert!(ctx.data(|d| d.get_temp::<Scene>(key())).is_none());
            assert_eq!(ctx.cumulative_pass_nr_for(other_vp), child_pass);
            let _ = take_wakes();
            if cold {
                assert!(cache.test_is_pending(url));
                assert_eq!(cache.test_admitted_in_flight(), 1);
                assert!(!cache.test_home_waiter(url, &ctx, root, &old_scene.stock_visit.visit));
                w53_drive_cache(&rt, &cache, url);
            } else {
                assert_eq!(sized.test_queued_jobs(), 1);
                assert!(!sized.test_home_waiter(uri, &ctx, root, &old_scene.stock_visit.visit));
                assert!(sized.test_run_next_job(&mut queue));
            }
            let completed = take_wakes();
            assert_eq!(completed.iter().filter(|w| **w == (other_vp, Duration::ZERO)).count(), 1);
            assert_eq!(completed.iter().filter(|w| **w == (root, Duration::ZERO)).count(), usize::from(ordinary_root),
                "retired Home cannot wake ROOT; a separate live ROOT consumer still can");
            assert_eq!(completed.len(), 1 + usize::from(ordinary_root));

            if cold {
                // As in C1, byte completion schedules an immediate pass on
                // the child. Deliver that tick before completing the resize:
                // egui coalesces another ZERO while the first is outstanding.
                let (pending, uploads, wake) = poll_other_vp(&mut textures, uri, t + 0.04);
                assert!(pending.is_none() && !uploads.contains(uri));
                assert_eq!(wake, Duration::ZERO);
                assert_eq!(sized.test_queued_jobs(), 1);
                let (pending, uploads, delay) = poll_other_vp(&mut textures, uri, t + 0.045);
                assert!(pending.is_none() && !uploads.contains(uri));
                assert!(delay > Duration::ZERO && delay <= Duration::from_millis(325));
                assert_eq!(sized.test_pending_waiters(uri), Some(1));
                assert_eq!(sized.test_queued_jobs(), 1);
            }
            if cold && ordinary_root {
                let _ = take_wakes();
                assert!(sized.test_run_next_job(&mut queue));
                assert_eq!(take_wakes(), vec![(other_vp, Duration::ZERO)]);
            } else if cold {
                let before_attach = ctx.cumulative_pass_nr_for(other_vp);
                // No synthetic warm-up pass: drive only a genuine preceding ZERO
                // if egui carried an immediate tick. The first positive aggregate
                // must be the new Home's OWN request from its exact source/paint pass.
                for delivery in 0..=1 {
                    deadlines.lock().unwrap().clear();
                    let attached = run_home(&mut textures, &mut backdrop, &cards[1..], Some(0),
                        t + 0.05 + 0.001 * f64::from(delivery), true, visit + 1);
                    let fresh = ctx.data(|d| d.get_temp::<Scene>(key())).unwrap();
                    assert_ne!(fresh.scope, old_scene.scope);
                    assert!(!fresh.stock_visit.visit.same(&old_scene.stock_visit.visit));
                    assert!(sized.test_home_waiter(uri, &ctx, root, &fresh.stock_visit.visit));
                    assert_eq!(sized.test_pending_waiters(uri), Some(2));
                    assert_eq!(sized.test_queued_jobs(), 1);
                    assert!(!sized.test_is_ready(uri));
                    assert!(attached.drawn.is_empty() && !attached.uploaded_uris.contains(uri));
                    assert_eq!(ctx.cumulative_pass_nr_for(other_vp), before_attach);
                    if delivery == 0 && attached.delay == Duration::ZERO { continue; }
                    assert!(attached.delay > Duration::ZERO && attached.delay <= Duration::from_millis(325));
                    let observed = deadlines.lock().unwrap();
                    let first = observed.first().expect("positive deadline must originate inside stock poll");
                    let (target, delay, (owner, source_view, pass, texture)) = first;
                    assert_eq!((*target, *source_view), (root, root));
                    assert_eq!(Some((root, *pass)), fresh.seen);
                    assert!(owner.same(&fresh.stock_visit.visit) && texture == uri);
                    assert_eq!(*delay, attached.delay, "unrelated/child positive cannot satisfy the deadline");
                    break;
                }

                let _ = take_wakes();
                assert!(sized.test_run_next_job(&mut queue));
                let finished = take_wakes();
                assert_eq!(finished.len(), 2);
                for vp in [root, other_vp] {
                    assert_eq!(finished.iter().filter(|w| **w == (vp, Duration::ZERO)).count(), 1);
                }
            }
            assert!(!sized.test_run_next_job(&mut queue), "no duplicate shared job");
            let (ready, uploads, _) = poll_other_vp(&mut textures, uri, t + 0.07);
            assert_eq!(uploads.iter().filter(|u| *u == uri).count(), 1);
            let (id, pixel) = ready.expect("live child must draw B");
            assert!(w53_pixel_matches(pixel, B_RGB));
            if cold && !ordinary_root {
                let same = run_home(&mut textures, &mut backdrop, &cards[1..], Some(0), t + 0.08, true, visit + 1);
                assert_eq!(same.drawn.len(), 1);
                assert_eq!(same.drawn[0].0, id);
                assert!(w53_pixel_matches(same.drawn[0].3, B_RGB));
                assert!(!same.uploaded_uris.contains(uri), "ROOT reuses the child's single upload");
            } else if ordinary_root && !cold {
                // C6 delivered the resize to both viewports. The child has
                // painted, but the other ROOT screen still owns its ZERO.
                // Account for that tick before measuring the localized load.
                let mut delivery = ctx.run_ui(make_raw(root, t + 0.08), retain_secondary);
                textures.finish(&mut delivery);
                assert_eq!(delivery.viewport_output[&root].repaint_delay, Duration::ZERO);
                assert!(ctx.data(|d| d.get_temp::<Scene>(key())).is_none());
            }
        }
        secondary.set(None);

        // ---------- Stage D: Localized ?aurora_art= alias warm-only vs visible join ----------
        let loc_warm_url = "https://shared.akamai.steamstatic.com/store_item_assets/steam/apps/53010/zh/library_hero.jpg?aurora_art=schinese,en/library_hero.jpg";
        let loc_warm_uri = home_hero_uri(loc_warm_url, logical_size, scale);
        cache.test_seed_disk(loc_warm_url, &b_png);
        let _ = take_wakes();
        let mut out = ctx.run_ui(make_raw(egui::ViewportId::ROOT, 580.0), |ui| {
            assert!(matches!(
                crate::sized_images::warm_load_image(ui.ctx(), &loc_warm_uri),
                Ok(ImagePoll::Pending { .. })
            ));
        });
        textures.finish(&mut out);
        assert_eq!(out.viewport_output[&egui::ViewportId::ROOT].repaint_delay, Duration::MAX);
        assert!(cache.test_is_pending(loc_warm_url));
        assert_eq!(cache.test_waiter_count(loc_warm_url), 0);
        w53_drive_cache(&rt, &cache, loc_warm_url);
        assert!(cache.test_is_ready(loc_warm_url));
        assert!(take_wakes().is_empty(), "localized warm-only completion must not wake");

        let loc_join_url = "https://shared.akamai.steamstatic.com/store_item_assets/steam/apps/53011/zh/library_hero.jpg?aurora_art=schinese,en/library_hero.jpg";
        let loc_join_uri = home_hero_uri(loc_join_url, logical_size, scale);
        cache.test_seed_disk(loc_join_url, &b_png);
        let mut out = ctx.run_ui(make_raw(egui::ViewportId::ROOT, 580.05), |ui| {
            assert!(matches!(
                crate::sized_images::warm_load_image(ui.ctx(), &loc_join_uri),
                Ok(ImagePoll::Pending { .. })
            ));
        });
        textures.finish(&mut out);
        assert_eq!(cache.test_waiter_count(loc_join_url), 0);
        let mut out = ctx.run_ui(make_raw(egui::ViewportId::ROOT, 580.06), |ui| {
            assert!(matches!(
                ui.ctx().try_load_image(&loc_join_uri, Default::default()),
                Ok(ImagePoll::Pending { .. })
            ));
        });
        textures.finish(&mut out);
        assert_eq!(cache.test_waiter_count(loc_join_url), 1);
        let _ = take_wakes();
        w53_drive_cache(&rt, &cache, loc_join_url);
        assert_eq!(take_wakes(), vec![(egui::ViewportId::ROOT, Duration::ZERO)]);
    }

    // One real Home renderer across both visits. A single blocking worker makes
    // the old B result deterministically late without sleeps or fake textures.
    #[test]
    fn m42d_home_custom_visit_retires_late_selection_and_restarts_at_new_density() {
        use std::sync::{Arc, Mutex, mpsc};
        let tmp = tempfile::tempdir().unwrap();
        let grid = tmp.path().join("userdata/7/config/grid");
        std::fs::create_dir_all(&grid).unwrap();
        let cards = [w53_card(54301, "A"), w53_card(54302, "B")];
        let a_first = [224, 32, 48];
        let a_next = [32, 48, 224];
        let b_first = [236, 148, 32];
        let b_next = [32, 208, 88];
        for (card, colors) in cards.iter().zip([[a_first, a_next], [b_first, b_next]]) {
            let file = std::fs::File::create(grid.join(format!("{}_hero.gif", card.app_id))).unwrap();
            let mut encoder = image::codecs::gif::GifEncoder::new(file);
            encoder.set_repeat(image::codecs::gif::Repeat::Infinite).unwrap();
            encoder.encode_frames(colors.into_iter().map(|rgb| {
                image::Frame::from_parts(
                    image::RgbaImage::from_pixel(64, 32, image::Rgba([rgb[0], rgb[1], rgb[2], 255])),
                    0, 0, image::Delay::from_numer_denom_ms(100, 1),
                )
            })).unwrap();
        }
        let rt = tokio::runtime::Builder::new_current_thread()
            .max_blocking_threads(1).enable_all().build().unwrap();
        let ctx = Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let wakes = Arc::new(Mutex::new(Vec::new()));
        ctx.set_request_repaint_callback({
            let wakes = Arc::clone(&wakes);
            move |event| wakes.lock().unwrap().push((event.viewport_id, event.delay))
        });
        let drain = || {
            // Barrier queued behind the actual custom::frame worker. No polling
            // repeated UI frames to manufacture "ready" or count fake wakeups.
            let marker = rt.spawn_blocking(|| ());
            rt.block_on(async {
                tokio::time::timeout(Duration::from_secs(5), marker).await
                    .expect("custom decode must release blocking worker").unwrap();
            });
        };
        let screen = Rect::from_min_size(egui::Pos2::ZERO, vec2(640.0, 320.0));
        let mut draw = |at: f64, visit: u64, focus: Option<usize>, animate: bool, mounted: bool, list: &[HomeCarouselCard]| {
            let mut meshes = Vec::new();
            let mut out = ctx.run_ui(egui::RawInput {
                time: Some(at), screen_rect: Some(screen), ..Default::default()
            }, |ui| {
                meshes.clear();
                if mounted {
                    ui.set_clip_rect(screen);
                    let mut shapes = Vec::new();
                    paint(ui, screen, list, focus, Some((tmp.path(), rt.handle(), 7)),
                          at, 1.0, true, true, animate, visit, &mut shapes);
                    for shape in shapes {
                        if let egui::Shape::Mesh(mesh) = &shape {
                            meshes.push((mesh.texture_id, mesh.vertices.iter().map(|v| v.color.a()).max().unwrap_or(0), mesh.vertices.clone()));
                        }
                        ui.painter().add(shape);
                    }
                }
            });
            let mut drawn = Vec::new();
            let mut uploaded = Vec::new();
            let mut freed = Vec::new();
            textures.with_frame(&mut out, |frame, output| {
                let tessellated = ctx.tessellate(output.shapes.clone(), output.pixels_per_point);
                for (id, alpha, vertices) in &meshes {
                    let id = *id;
                    assert!(tessellated.iter().any(|primitive| matches!(&primitive.primitive,
                        egui::epaint::Primitive::Mesh(mesh) if mesh.texture_id == id && !mesh.indices.is_empty())),
                        "painted Hero must survive tessellation");
                    let image = frame.image(id).expect("painted Hero must have a real resident upload");
                    assert_eq!(image.size, [64, 32], "native tiny art must not be resampled on DPR change");
                    drawn.push((id, *alpha, image.pixels[16 * 64 + 32], vertices.clone()));
                }
                uploaded.extend(output.textures_delta.set.keys().copied());
                freed.extend(output.textures_delta.free.iter().copied());
            });
            (drawn, uploaded, freed, out.viewport_output[&egui::ViewportId::ROOT].repaint_delay, out.pixels_per_point)
        };

        // A is presented and its dynamic frame really updates on the same ID.
        assert!(draw(1.0, 1, Some(0), true, true, &cards[..1]).0.is_empty());
        drain();
        let first = draw(1.01, 1, Some(0), true, true, &cards[..1]);
        assert_eq!(first.0.len(), 1);
        let aid = first.0[0].0;
        assert_eq!(first.0[0].1, 255);
        assert!(w53_pixel_matches(first.0[0].2, a_first));
        assert!(first.1.contains(&aid));
        let later = draw(1.16, 1, Some(0), true, true, &cards[..1]);
        assert_eq!(later.0[0].0, aid);
        assert!(w53_pixel_matches(later.0[0].2, a_next));
        assert!(later.1.contains(&aid));

        // Block B's production decode; rapid A -> B -> A never admits B.
        let (release_tx, release_rx) = mpsc::channel();
        let (entered_tx, entered_rx) = mpsc::channel();
        let gate = rt.spawn_blocking(move || {
            entered_tx.send(()).unwrap();
            release_rx.recv_timeout(Duration::from_secs(5)).unwrap();
        });
        entered_rx.recv_timeout(Duration::from_secs(5)).unwrap();
        let pending = draw(1.17, 1, Some(1), true, true, &cards);
        assert_eq!(pending.0.len(), 1);
        assert_eq!((pending.0[0].0, pending.0[0].1, pending.0[0].2),
                   (aid, 255, later.0[0].2));
        let reversed = draw(1.18, 1, Some(0), true, true, &cards);
        assert_eq!(reversed.0, pending.0, "rapid reversal keeps the exact held pose");
        let gone = draw(2.0, 1, None, true, false, &[]);
        assert!(gone.0.is_empty());
        assert!(gone.2.contains(&aid), "end-pass unmount must free the old GPU handle");
        assert!(ctx.data(|d| d.get_temp::<Scene>(key())).is_none());
        // Drain egui's inherent release/focus settling ticks before observing
        // the actual stale worker delivery. No Home paint keeps it alive.
        for at in [2.01, 2.02] {
            assert!(draw(at, 1, None, true, false, &[]).0.is_empty());
        }
        wakes.lock().unwrap().clear();
        release_tx.send(()).unwrap();
        rt.block_on(gate).unwrap();
        drain();
        assert!(wakes.lock().unwrap().is_empty(), "retired B must not wake another page");
        assert_eq!(draw(2.03, 1, None, true, false, &[]).3, Duration::MAX);

        // Return in a new visit, selecting B under reduced motion at a different
        // physical density. It is a fresh poster, not the old job or A's phase.
        ctx.set_pixels_per_point(1.5);
        let cold = draw(100.0, 2, Some(1), false, true, &cards);
        assert!(cold.0.is_empty());
        drain();
        let poster = draw(100.01, 2, Some(1), false, true, &cards);
        assert_eq!(poster.4, 1.5);
        assert_eq!(poster.0.len(), 1);
        let bid = poster.0[0].0;
        assert_ne!(bid, aid);
        assert_eq!(poster.0[0].1, 255);
        assert!(w53_pixel_matches(poster.0[0].2, b_first));
        assert!(poster.1.contains(&bid));
        for at in [100.02, 100.03] {
            let held = draw(at, 2, Some(1), false, true, &cards);
            assert_eq!(held.0, poster.0);
            assert!(!held.1.contains(&bid), "static poster should not be reuploaded");
        }
        // The first moving paint, not the next worker-drained paint, owns the
        // exact poster pose. The GIF keeps its first texel for 100 ms, but
        // the independent 25 s push advances on every fresh visible sample.
        let resumed = draw(100.10, 2, Some(1), true, true, &cards);
        assert_eq!(resumed.0, poster.0, "animation resumes from the new poster");
        drain();
        let stepping = draw(100.11, 2, Some(1), true, true, &cards);
        let expected_pose = |elapsed| {
            let size = screen.size() * zoom(elapsed);
            let pushed = Rect::from_min_size(screen.left_bottom() - vec2(0.0, size.y), size);
            let art = Rect::from_center_size(pushed.center(), pushed.size());
            home_scene_paint::big_art_mesh(bid, vec2(64.0, 32.0), art, screen, screen)
                .expect("settled B covers the stage").vertices
        };
        let at_10ms = expected_pose(100.11 - 100.10);
        assert_ne!(at_10ms, poster.0[0].3, "a fresh pan sample must move the poster UVs");
        assert_eq!(stepping.0, [(bid, 255, poster.0[0].2, at_10ms)],
                   "decoder completion must not reset the push or advance the first GIF texel");
        let advanced = draw(100.26, 2, Some(1), true, true, &cards);
        assert_eq!(advanced.0[0].0, bid);
        assert!(w53_pixel_matches(advanced.0[0].2, b_next));
        assert!(advanced.1.contains(&bid), "advanced sample must update the real texture");
        assert_eq!(advanced.0[0].3, expected_pose(100.26 - 100.10),
                   "the next GIF frame must keep the same continuous push");

        // The new visit has its own transition and new A handle. Once A is
        // ready the first B->A sample still draws the outgoing B alone.
        let pending_a = draw(100.27, 2, Some(0), true, true, &cards);
        assert_eq!(pending_a.0.len(), 1);
        assert_eq!((pending_a.0[0].0, pending_a.0[0].1, pending_a.0[0].2),
                   (bid, 255, advanced.0[0].2));
        drain();
        let start = draw(100.28, 2, Some(0), true, true, &cards);
        assert_eq!(start.0, pending_a.0, "first fade frame keeps the exact outgoing geometry");
        let blend = draw(100.40, 2, Some(0), true, true, &cards);
        assert_eq!(blend.0.len(), 2);
        assert_eq!(blend.0[0].0, bid);
        let fresh_a = blend.0[1].0;
        assert_ne!(fresh_a, aid);
        assert_ne!(fresh_a, bid);
        assert!(blend.0[0].1 > 0 && blend.0[1].1 > 0 && blend.0[1].1 < 255);
        assert!(blend.3 <= Duration::from_millis(9));
        let end = draw(100.60, 2, Some(0), true, true, &cards);
        assert_eq!(end.0.len(), 1);
        assert_eq!((end.0[0].0, end.0[0].1), (fresh_a, 255));
        let last = draw(101.0, 2, None, true, false, &[]);
        assert!(last.0.is_empty());
        assert!(last.2.contains(&fresh_a) && last.2.contains(&bid));
        assert!(ctx.data(|d| d.get_temp::<Scene>(key())).is_none());
        drop(draw);
        assert!(textures.image(aid).is_none());
        assert!(textures.image(fresh_a).is_none());
        assert!(textures.image(bid).is_none());
    }


    #[test]
    fn w53_home_stock_warm_only_does_not_wake_but_visible_join_does() {
        for lang in [i18n::Lang::SimplifiedChinese, i18n::Lang::English] {
            for scale in [1.0_f32, 1.5, 1.42] {
                run_w53_stock_preload_case(lang, scale);
            }
        }
    }

    struct M52vFrame {
        drawn: Vec<(egui::TextureId, [usize; 2], Color32, Vec<egui::epaint::Vertex>)>,
        uploaded: Vec<String>,
        delay: Duration,
    }

    struct M52vHero {
        ctx: Context,
        textures: crate::test_textures::FrameTextures,
        _tmp: tempfile::TempDir,
        cache: std::sync::Arc<crate::image_cache::ImageCache>,
        rt: tokio::runtime::Runtime,
        sized: std::sync::Arc<crate::sized_images::SizedLoader>,
        jobs: crate::sized_images::SizedTestQueue,
        wakes: std::sync::Arc<std::sync::Mutex<Vec<(egui::ViewportId, Duration)>>>,
        backdrop: Option<String>,
        rect: Rect,
    }

    impl M52vHero {
        fn new() -> Self {
            let tmp = tempfile::tempdir().unwrap();
            let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
            let cache = crate::image_cache::ImageCache::test_offline(tmp.path().to_owned(), rt.handle().clone());
            let (sized, jobs) = crate::sized_images::SizedLoader::test_suspended();
            let ctx = Context::default();
            ctx.options_mut(|o| o.reduce_texture_memory = true);
            ctx.add_bytes_loader(cache.clone());
            ctx.add_image_loader(sized.clone());
            crate::image_cache::install_bounded_texture_loader(&ctx);
            let wakes = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
            ctx.set_request_repaint_callback({
                let wakes = wakes.clone();
                move |r| wakes.lock().unwrap().push((r.viewport_id, r.delay))
            });
            Self {
                ctx, textures: Default::default(), _tmp: tmp, cache, rt, sized, jobs, wakes,
                backdrop: None, rect: Rect::from_min_size(egui::Pos2::ZERO, vec2(128.0, 64.0)),
            }
        }

        fn raw(&self, time: f64, zoom: f32) -> egui::RawInput {
            // Exercise UI zoom, not only a synthetic native viewport scale.
            self.ctx.set_zoom_factor(zoom);
            let mut input = egui::RawInput {
                time: Some(time), screen_rect: Some(self.rect), focused: true, ..Default::default()
            };
            let viewport = input.viewports.entry(egui::ViewportId::ROOT).or_default();
            viewport.native_pixels_per_point = Some(1.0);
            viewport.focused = Some(true);
            input
        }

        fn seed(&mut self, at: f64, app: AppId, rgb: [u8; 3]) -> String {
            let mut url = None;
            let mut out = self.ctx.run_ui(self.raw(at, 1.0), |ui| {
                let (urls, pending) = gap15::hero_lookup(ui, None, app, None);
                assert!(!pending && urls.len() == 1, "use the default stock Hero source");
                let default = urls[0].clone();
                self.cache.test_seed_disk(&default, &w53_solid_png(512, 256, rgb));
                assert!(ui.ctx().try_load_bytes(&default).is_ok());
                url = Some(default);
            });
            self.textures.finish(&mut out);
            let url = url.unwrap();
            w53_drive_cache(&self.rt, &self.cache, &url);
            assert!(self.cache.test_is_ready(&url));
            url
        }

        fn preload_resident(&mut self, uri: &str, at: f64, density: f32) {
            let mut out = self.ctx.run_ui(self.raw(at, density), |ui| {
                assert!(matches!(ui.ctx().try_load_texture(uri, egui::TextureOptions::LINEAR, Default::default()),
                                 Ok(TexturePoll::Pending { .. })));
            });
            self.textures.finish(&mut out);
            self.complete();
            let mut out = self.ctx.run_ui(self.raw(at + 0.001, density), |ui| {
                assert!(matches!(ui.ctx().try_load_texture(uri, egui::TextureOptions::LINEAR, Default::default()),
                                 Ok(TexturePoll::Ready { .. })));
            });
            self.textures.finish(&mut out);
        }

        fn complete(&mut self) -> Vec<(egui::ViewportId, Duration)> {
            self.wakes.lock().unwrap().clear();
            assert!(self.sized.test_run_next_job(&mut self.jobs), "one real queued rescale");
            std::mem::take(&mut *self.wakes.lock().unwrap())
        }

        fn draw(&mut self, at: f64, density: f32, cards: &[HomeCarouselCard], focus: usize, visible: bool, foreground: bool) -> M52vFrame {
            let mut meshes = Vec::new();
            let mut out = self.ctx.run_ui(self.raw(at, density), |ui| {
                ui.set_clip_rect(self.rect);
                let mut shapes = Vec::new();
                let next = paint(ui, self.rect, cards, Some(focus), None, at, density, visible, foreground, true, 1, &mut shapes);
                super::super::sync_home_backdrop(ui.ctx(), &mut self.backdrop, next);
                meshes.clear();
                for shape in shapes {
                    let egui::Shape::Mesh(mesh) = &shape else { panic!("expected Hero mesh") };
                    meshes.push((mesh.texture_id, mesh.vertices.clone()));
                    ui.painter().add(shape);
                }
            });
            let mut drawn = Vec::new();
            let mut uploaded = Vec::new();
            self.textures.with_frame(&mut out, |frame, output| {
                let manager = self.ctx.tex_manager();
                let manager = manager.read();
                for id in output.textures_delta.set.keys() {
                    if let Some(meta) = manager.meta(*id) {
                        uploaded.push(meta.name.clone());
                    }
                }
                assert_eq!(output.pixels_per_point, density);
                let draw = self.ctx.tessellate(output.shapes.clone(), output.pixels_per_point);
                for (id, vertices) in &meshes {
                    assert!(draw.iter().any(|p| matches!(&p.primitive,
                        egui::epaint::Primitive::Mesh(m) if m.texture_id == *id && !m.indices.is_empty())));
                    let img = frame.image(*id).expect("Hero must have a resident real upload");
                    let [w, h] = img.size;
                    assert_eq!(frame.options(*id), Some(egui::TextureOptions::LINEAR));
                    drawn.push((*id, img.size, img.pixels[(h / 2) * w + w / 2], vertices.clone()));
                }
            });
            M52vFrame { drawn, uploaded, delay: out.viewport_output[&egui::ViewportId::ROOT].repaint_delay }
        }

        fn uri(&self, source: &str, density: f32) -> String {
            home_hero_uri(source, self.rect.size(), density)
        }
    }

    #[test]
    fn m52v_stock_old_density_completion_cannot_wake_or_upload_on_current_card() {
        let mut h = M52vHero::new();
        let cards = [w53_card(55260, "A"), w53_card(55261, "B")];
        let a_rgb = [35, 208, 231];
        let b_rgb = [235, 107, 44];
        h.seed(0.01, cards[0].app_id, a_rgb);
        let b = h.seed(0.02, cards[1].app_id, b_rgb);
        let low = h.uri(&b, 1.0);
        let high = h.uri(&b, 1.5);
        assert_eq!(parse_sized(&low), Some((b.as_str(), false, 128, 64)));
        assert_eq!(parse_sized(&high), Some((b.as_str(), false, 192, 96)));

        assert!(h.draw(1.0, 1.0, &cards[..1], 0, true, true).drawn.is_empty());
        h.complete();
        let a = h.draw(1.01, 1.0, &cards[..1], 0, true, true);
        assert_eq!(a.drawn.len(), 1);
        let aid = a.drawn[0].0;
        assert!(w53_pixel_matches(a.drawn[0].2, a_rgb));

        let low_pending = h.draw(1.04, 1.0, &cards, 1, true, true);
        assert_eq!(h.sized.test_queued_jobs(), 1);
        assert_eq!(low_pending.drawn[0].0, aid);
        let high_pending = h.draw(1.05, 1.5, &cards, 1, true, true);
        assert_eq!(h.sized.test_queued_jobs(), 2);
        assert_eq!(high_pending.drawn, low_pending.drawn);
        assert!(!high_pending.uploaded.contains(&low) && !high_pending.uploaded.contains(&high));

        // The zoom setter itself earns an immediate tick; deliver that tick
        // before releasing the worker, so egui coalescing cannot hide a stale zero.
        let zoom_tick = h.draw(1.055, 1.5, &cards, 1, true, true);
        assert_eq!(zoom_tick.drawn, high_pending.drawn);
        assert!(!zoom_tick.uploaded.contains(&low) && !zoom_tick.uploaded.contains(&high));
        let obsolete_wake = h.complete();
        assert!(h.sized.test_is_ready(&low) && !h.sized.test_is_ready(&high));
        let behind = h.draw(1.06, 1.5, &cards, 1, true, true);
        assert_eq!(behind.drawn, high_pending.drawn);
        assert!(!behind.uploaded.contains(&low) && !behind.uploaded.contains(&high));

        let current_wake = h.complete();
        assert!(h.sized.test_is_ready(&high));
        let first = h.draw(1.07, 1.5, &cards, 1, true, true);
        assert_eq!(first.drawn, behind.drawn);
        assert_eq!(first.uploaded.iter().filter(|u| *u == &high).count(), 1);
        assert!(!first.uploaded.contains(&low));
        let blend = h.draw(1.19, 1.5, &cards, 1, true, true);
        assert_eq!(blend.drawn.len(), 2);
        assert_eq!(blend.drawn[0].0, aid);
        let (bid, size, rgb, _) = &blend.drawn[1];
        assert_ne!(aid, *bid);
        assert_eq!(*size, [192, 96]);
        assert!(w53_pixel_matches(*rgb, b_rgb));
        assert!(blend.delay <= SWITCH_FRAME);
        let settled = h.draw(1.40, 1.5, &cards, 1, true, true);
        let stepping = h.draw(1.51, 1.5, &cards, 1, true, true);
        assert_eq!(settled.drawn.len(), 1);
        assert_eq!(stepping.drawn.len(), 1);
        assert_eq!((settled.drawn[0].0, stepping.drawn[0].0), (*bid, *bid));
        assert_ne!(settled.drawn[0].3, stepping.drawn[0].3, "foreground pan must advance on the current texture");
        assert_eq!(stepping.delay, PAN_FRAME);
        assert!(stepping.uploaded.is_empty());
        assert!(obsolete_wake.is_empty(), "superseded DPR completion must not spend this Home wake: {obsolete_wake:?}");
        assert_eq!(current_wake, [(egui::ViewportId::ROOT, Duration::ZERO)]);
    }

    #[test]
    fn m52v_stock_demoted_selection_preloads_without_upload_and_can_readopt_completion() {
        for readopt in [false, true] {
            let mut h = M52vHero::new();
            let cards = [w53_card(55264, "A"), w53_card(55265, "C"), w53_card(55266, "B")];
            let a_rgb = [35, 208, 231];
            let c_rgb = [215, 45, 183];
            let b_rgb = [235, 107, 44];
            h.seed(0.01, cards[0].app_id, a_rgb);
            let c = h.seed(0.02, cards[1].app_id, c_rgb);
            let b = h.seed(0.03, cards[2].app_id, b_rgb);
            let b_uri = h.uri(&b, 1.0);
            let c_uri = h.uri(&c, 1.0);
            h.preload_resident(&c_uri, 0.04, 1.0);
            h.draw(1.0, 1.0, &cards[..1], 0, true, true);
            h.complete();
            let a = h.draw(1.01, 1.0, &cards[..1], 0, true, true);
            assert_eq!(a.drawn.len(), 1);
            let aid = a.drawn[0].0;
            let pending = h.draw(1.04, 1.0, &cards, 2, true, true);
            assert_eq!(pending.drawn[0].0, aid);
            assert_eq!(h.sized.test_queued_jobs(), 1);
            let reversal = h.draw(1.05, 1.0, &cards, 0, true, true);
            assert_eq!(reversal.drawn, pending.drawn);
            let c_entry = h.draw(1.06, 1.0, &cards, 1, true, true);
            assert_eq!(c_entry.drawn[0].0, aid);
            let blend = h.draw(1.19, 1.0, &cards, 1, true, true);
            assert_eq!(blend.drawn.len(), 2);
            assert!(w53_pixel_matches(blend.drawn[1].2, c_rgb));
            let cid = blend.drawn[1].0;
            let scene = h.ctx.data(|d| d.get_temp::<Scene>(key())).unwrap();
            assert_eq!(scene.preloaded.as_deref(), Some(b_uri.as_str()), "late B now really is warm-only");
            assert!(!blend.uploaded.contains(&b_uri));
            assert_eq!(h.sized.test_queued_jobs(), 1, "warm probe shares B job, not a duplicate");
            let settled = h.draw(1.40, 1.0, &cards, 1, true, true);
            assert_eq!(settled.drawn.len(), 1);
            assert_eq!(settled.drawn[0].0, cid);
            if readopt {
                let resume = h.draw(1.41, 1.0, &cards, 2, true, true);
                assert_eq!(resume.drawn[0].0, cid);
                assert_eq!(h.sized.test_queued_jobs(), 1, "visible return adopts the unfinished B job");
            }
            let wakes = h.complete();
            let before = h.draw(1.43, 1.0, &cards, if readopt { 2 } else { 1 }, true, true);
            assert_eq!(before.drawn.len(), 1);
            assert_eq!(before.drawn[0].0, cid);
            assert_eq!(before.uploaded.iter().filter(|u| *u == &b_uri).count(), usize::from(readopt));
            if !readopt {
                let entry = h.draw(1.44, 1.0, &cards, 2, true, true);
                assert_eq!(entry.drawn[0].0, cid);
                assert_eq!(entry.uploaded.iter().filter(|u| *u == &b_uri).count(), 1);
            }
            let finish = h.draw(1.79, 1.0, &cards, 2, true, true);
            assert_eq!(finish.drawn.len(), 1);
            assert_ne!(finish.drawn[0].0, cid);
            assert_eq!(finish.drawn[0].1, [128, 64]);
            assert!(w53_pixel_matches(finish.drawn[0].2, b_rgb));
            assert_eq!(finish.delay, PAN_FRAME);
            if readopt {
                assert_eq!(wakes, [(egui::ViewportId::ROOT, Duration::ZERO)]);
            } else {
                assert!(wakes.is_empty(), "warm-only late prior selection must not wake: {wakes:?}");
            }
        }
    }

    #[test]
    fn m52v_stock_background_drops_old_completion_and_resumes_the_same_visit() {
        let mut stale_wakes = Vec::new();
        for (visible, foreground) in [(false, true), (true, false)] {
            let mut h = M52vHero::new();
            let cards = [w53_card(55268, "A"), w53_card(55269, "B")];
            h.seed(0.01, cards[0].app_id, [35, 208, 231]);
            let b = h.seed(0.02, cards[1].app_id, [235, 107, 44]);
            let uri = h.uri(&b, 1.0);
            h.draw(1.0, 1.0, &cards[..1], 0, true, true);
            h.complete();
            let a = h.draw(1.01, 1.0, &cards[..1], 0, true, true);
            let aid = a.drawn[0].0;
            h.draw(2.0, 1.0, &cards, 1, true, true);
            for at in [2.01, 2.02, 2.03] {
                let back = h.draw(at, 1.0, &cards, 1, visible, foreground);
                assert!(!back.uploaded.contains(&uri));
                assert_eq!(back.drawn.len(), usize::from(visible));
                if visible {
                    assert_eq!(back.drawn[0].0, aid);
                }
            }
            let wakes = h.complete();
            for at in [2.04, 2.05, 2.06] {
                let back = h.draw(at, 1.0, &cards, 1, visible, foreground);
                assert!(!back.uploaded.contains(&uri));
                assert_eq!(back.drawn.len(), usize::from(visible));
                if at == 2.06 {
                    assert_eq!(back.delay, Duration::MAX, "no recurring background repaint");
                }
            }
            let resume = h.draw(20.0, 1.0, &cards, 1, true, true);
            assert_eq!(resume.drawn.len(), 1);
            assert_eq!(resume.drawn[0].0, aid, "return must not jump over first transition frame");
            assert_eq!(resume.uploaded.iter().filter(|u| *u == &uri).count(), 1);
            let moving = h.draw(20.35, 1.0, &cards, 1, true, true);
            assert_eq!(moving.drawn.len(), 1);
            assert_ne!(moving.drawn[0].0, aid);
            assert!(w53_pixel_matches(moving.drawn[0].2, [235, 107, 44]));
            assert_eq!(moving.delay, PAN_FRAME);
            stale_wakes.extend(wakes.into_iter().map(|wake| (visible, foreground, wake)));
        }
        assert!(stale_wakes.is_empty(), "hidden/covered former demand must not wake: {stale_wakes:?}");
    }

    // A single user trace combines a peak-pose reversal with occlusion and a
    // speculative neighbor completion. Keep both real managed texture IDs
    // resident and compare the fully masked mesh, not just the clock value.
    #[test]
    fn m55x_hero_peak_reverse_after_settings_hold_ignores_late_preload() {
        let ctx = Context::default();
        let rect = Rect::from_min_size(egui::Pos2::ZERO, vec2(1920.0, 1080.0));
        let make = |app, color| {
            let handle = ctx.load_texture(format!("m55x-{app}"),
                egui::ColorImage::filled([32, 16], color), egui::TextureOptions::LINEAR);
            Art { app, uri: format!("fixture:{app}"),
                texture: SizedTexture::new(handle.id(), handle.size_vec2()), _owner: Some(handle) }
        };
        let (a,b) = (make(11, Color32::RED), make(22, Color32::BLUE));
        let mut scene = Scene::default();
        let draw = |scene: &Scene, t: f64, raw: f64| {
            let mut meshes = Vec::new();
            let (incoming, outgoing) = if scene.inactive.is_some() {
                switch_layers(t - scene.transition_at, scene.transition_direction)
            } else { (SwitchLayer::SETTLED, SwitchLayer { alpha: 0.0, ..SwitchLayer::SETTLED }) };
            assert!((incoming.alpha + outgoing.alpha - 1.0).abs() < 1e-6);
            if let Some(art) = &scene.inactive {
                meshes.extend(art_mesh(art, rect, rect, scene.outgoing_zoom(), 1.0, outgoing));
            }
            if let Some(art) = &scene.active {
                meshes.extend(art_mesh(art, rect, rect, scene.active_zoom(t), 1.0, incoming));
            }
            assert!(!meshes.is_empty());
            let mut out = ctx.run_ui(egui::RawInput { time: Some(raw), screen_rect: Some(rect),
                ..Default::default() }, |ui| {
                for mesh in &meshes {
                    assert!(mesh.vertices.iter().all(|v| v.pos.x.is_finite() && v.pos.y.is_finite()
                        && (0.0..=1.0).contains(&v.uv.x) && (0.0..=1.0).contains(&v.uv.y)));
                    ui.painter().add(egui::Shape::mesh(mesh.clone()));
                }
            });
            crate::test_textures::finish_frame(&ctx, &mut out);
            meshes.into_iter().map(|mesh| (mesh.texture_id, mesh.vertices)).collect::<Vec<_>>()
        };
        let ids = |m: &Vec<(egui::TextureId, Vec<egui::epaint::Vertex>)>|
            m.iter().map(|(id, _)| *id).collect::<Vec<_>>();
        let t = scene.clock(1.0, false);
        scene.select(a.app, 0, t);
        scene.present(Some(a.clone()), false, t, true);
        scene.sampled_motion = true;
        assert_eq!(ids(&draw(&scene, t, 1.0)), vec![a.texture.id]);
        let t = scene.clock(26.0, false);
        assert_eq!(scene.active_zoom(t), 1.1);
        let peak = draw(&scene, t, 26.0);
        scene.select(b.app, 1, t);
        scene.present(None, true, t, true);
        assert_eq!(draw(&scene, t, 26.01), peak);
        let t = scene.clock(26.04, false);
        scene.present(Some(b.clone()), false, t, true);
        assert_eq!(scene.outgoing_elapsed, PERIOD);
        assert_eq!(draw(&scene, t, 26.04), peak);
        let t = scene.clock(26.12, false);
        let blend = draw(&scene, t, 26.12);
        assert_eq!(ids(&blend), vec![a.texture.id, b.texture.id]);
        let t = scene.clock(26.14, false);
        scene.select(a.app, 0, t);
        assert!(scene.defers_retarget(t));
        scene.present(Some(a.clone()), false, t, true);
        assert_eq!(scene.transition_direction, 1);
        assert_eq!(scene.active.as_ref().unwrap().app, b.app);
        assert!(scene.warm_due(33, rect.size(), 1.0, true, t));
        // Only the non-presenting preload marker is late, not a new Art.
        scene.preloaded = Some("fixture:33".to_owned());
        assert_eq!(scene.backdrop_uri(scene.preloaded.clone()), Some(b.uri.clone()));
        let held = draw(&scene, t, 26.14);
        assert_eq!(ids(&held), ids(&blend));
        for (raw, paused) in [(40.0, true), (60.0, true), (80.0, false)] {
            let resumed = scene.clock(raw, paused);
            assert_eq!(resumed, t);
            assert_eq!(draw(&scene, resumed, raw), held);
        }
        let t = scene.clock(80.30, false);
        let old = scene.inactive.as_ref().unwrap().clone();
        let elapsed = scene.outgoing_elapsed;
        scene.present_retiring(Some(a.clone()), false, t, true, Some((&old, elapsed)));
        assert_eq!(scene.transition_direction, -1);
        assert!((scene.active_elapsed(t) - PERIOD).abs() < 1e-9);
        assert_eq!(scene.active_zoom(t), 1.1);
        assert_eq!(ids(&draw(&scene, t, 80.30)), vec![b.texture.id]);
        let t = scene.clock(80.42, false);
        assert_eq!(ids(&draw(&scene, t, 80.42)), vec![b.texture.id, a.texture.id]);
        let (_, outgoing) = switch_layers(t - scene.transition_at, scene.transition_direction);
        assert!(outgoing.dx_css > 0.0);
        let t = scene.clock(80.61, false);
        scene.present(Some(a.clone()), false, t, true);
        assert_eq!(ids(&draw(&scene, t, 80.61)), vec![a.texture.id]);
        assert!(scene.active_zoom(t) > 1.09);
        let t = scene.clock(105.31, false);
        assert_eq!(scene.active_zoom(t), 1.0);
        assert_eq!(repaint_delay(false, Some(scene.active_elapsed(t)), None), None);
        assert_eq!(ids(&draw(&scene, t, 105.31)), vec![a.texture.id]);
    }

}
