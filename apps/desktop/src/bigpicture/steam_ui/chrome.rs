//! SteamOS Game Mode global top bar (`40px`) and bottom action footer (`40px`).
//!
//! Matches empirical Odin 3 / SteamOS `sp.css` (`mod 30557`, `mod 61651`,
//! `mod 11555`, `mod 35552`) measurements:
//! - Strictly `40px` logical top bar with ZERO Aurora navigation tabs — left
//!   flex-grow Search / Title container + right status cluster strictly L→R:
//!   `[Download*] [Bell] [Recording*] [BT*] [Wi-Fi] [Battery Icon*] [Clock] [32×32 Square Avatar]`.
//! - Hero-page transparent-to-scrolled backdrop fade (`0.0 -> rgba(0,0,0,0.5)`),
//!   opaque `#000000` on QAM / Main Menu / Modals / High-Contrast,
//!   and forced visible backdrop when focus enters the top bar.
//! - Strictly `40px` logical bottom action bar with `1px` center-peaked gradient
//!   top hairline and crisp `25px` vector gamepad glyphs (zero leaked keyboard
//!   strings in gamepad mode).

use egui::{
    Align2, Color32, CornerRadius, FontId, Id, Painter, Pos2, Rect, Sense, Stroke, StrokeKind, Ui,
    pos2, vec2,
};
use i18n::t;
use ui::{icons, widgets as w};
use crate::builtin::downloads::CapsuleWorker;

use super::super::focus::{Dir, Place};
use super::super::input::Press;
use super::super::paint::{self, GlyphFamily};
use super::super::steam_skin::{SpMetrics, SpPalette, SpTypography};
use super::super::{BigPicture, Frame, Page, Tab, nav_sound, quick_access, screens};
use super::detail_body_paint;
use super::footer_wash::paint_home_footer_wash;
use super::glyphs::{self, GlyphStyle, SteamGlyph};
use super::home::HomeFooter;
use super::primitives;
use super::settings_paint;
use super::super::system::power::{HeaderBatteryDisplay, HeaderBatteryKind};

// ---------- Canonical Focus IDs (SSoT — shared by `mod.rs::is_bar_id` and `AuroraDefault`) ----------

pub(crate) fn top_search_id() -> Id {
    Id::unique("bp-top-search")
}

/// Never export the typed query (which may contain a private name or identifier).
fn expose_top_search_hit(ui: &Ui, rect: Rect, clip: Rect, hit: &super::super::focus::Hit) {
    let label = t!("Search");
    if let Some(response) = &hit.response {
        response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, ui.is_enabled(), label));
        super::super::qa_state::record_focus_label(top_search_id(), rect.intersect(clip), label);
    }
}

#[cfg(test)]
fn top_search_hit(focus: &mut super::super::focus::Focus, ui: &Ui, rect: Rect, clip: Rect)
    -> super::super::focus::Hit
{
    let hit = focus.item(ui, top_search_id(), rect, clip, Place::Bar);
    expose_top_search_hit(ui, rect, clip, &hit);
    hit
}

pub(crate) fn top_settings_id() -> Id {
    Id::unique("bp-steam-home-settings")
}

pub(crate) fn top_download_id() -> Id {
    Id::unique("bp-top-download")
}

pub(crate) fn top_bell_id() -> Id {
    Id::unique("bp-top-bell")
}

pub(crate) fn top_voice_id() -> Id {
    Id::unique("bp-top-voice")
}

pub(crate) fn top_avatar_id() -> Id {
    Id::unique("bp-top-avatar")
}

#[path = "chrome_backdrop.rs"]
mod chrome_backdrop;
use super::home::home_scene_paint;
use chrome_backdrop::paint as paint_home_footer_backdrop;
pub(crate) use chrome_backdrop::set_enabled as set_glow_backdrop_enabled;

include!("chrome_paint.rs");

// Native readback adapter: the shared painters have no platform/session dependency.
impl HeaderRecording {
    fn valid_scope(scope: &super::super::system::recording::RecordingScope) -> bool {
        scope.account != 0 && scope.app_id != 0 && scope.session != 0
            && !scope.output.is_empty() && scope.output.len() <= 128
            && scope.output.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
    }

    #[cfg(test)]
    fn from_scoped_probe(
        expected: Option<&super::super::system::recording::RecordingScope>,
        healthy: Option<&super::super::system::recording::RecordingScope>,
    ) -> Self {
        // Preserve the exact positive readback contract of the earlier tests.
        match (expected, healthy) {
            (Some(expected), Some(healthy)) if expected == healthy && Self::valid_scope(expected) => Self::Recording,
            _ => Self::Stopped,
        }
    }

    fn from_capability(
        readback: super::super::system::recording::RecordingCapabilityReadback,
    ) -> Self {
        use super::super::system::recording::RecordingReadbackPhase as Phase;
        match (readback.phase, readback.sealed_replay_ms) {
            (Phase::Healthy { .. }, None) => Self::Recording,
            (Phase::Healthy { .. }, Some(ms)) if ms > 0 => Self::BackgroundReplay,
            // A healthy ring with no sealed interval cannot save a replay
            // yet; neither that nor startup is a manual capture claim.
            (Phase::Healthy { .. }, Some(0)) | (Phase::Starting | Phase::RebuildingGameAudio, _) => Self::Checking,
            _ => Self::Stopped,
        }
    }

    fn scoped_readback<T>(
        expected: Option<&super::super::system::recording::RecordingScope>,
        manager: Option<&std::sync::Mutex<T>>,
        read: impl FnOnce(&T, &super::super::system::recording::RecordingScope)
            -> Option<super::super::system::recording::RecordingCapabilityReadback>,
    ) -> Self {
        let Some(expected) = expected.filter(|scope| Self::valid_scope(scope)) else {
            return Self::Stopped;
        };
        // Do not retain a positive badge from a previous frame. A valid,
        // current ticket may be checked while the real worker owns either
        // lock, but an absent/retired ticket never reserves a badge.
        let Some(manager) = manager else { return Self::Checking; };
        let Ok(locked) = manager.try_lock() else { return Self::Checking; };
        read(&locked, expected).map_or(Self::Checking, Self::from_capability)
    }
}

#[cfg(test)]
#[test]
fn w16_recording_badge_requires_the_exact_healthy_scope() {
    use super::super::system::recording::RecordingScope;
    let expected = RecordingScope { account: 7, app_id: 42, session: 3, output: "internal".into() };
    let badge = |actual: Option<&RecordingScope>| HeaderRecording::from_scoped_probe(Some(&expected), actual);
    assert_eq!(badge(Some(&expected)), HeaderRecording::Recording);
    for old in [
        RecordingScope { account: 8, ..expected.clone() },
        RecordingScope { app_id: 43, ..expected.clone() },
        RecordingScope { session: 4, ..expected.clone() },
        RecordingScope { output: "other".into(), ..expected.clone() },
    ] {
        assert!(!badge(Some(&old)).is_visible());
    }
    assert!(!badge(None).is_visible());
    assert!(!HeaderRecording::from_scoped_probe(None, Some(&expected)).is_visible());
}

#[cfg(test)]
#[test]
fn w12_recording_badge_requires_a_current_target_readback() {
    use super::super::system::recording::RecordingScope;
    let expected = RecordingScope { account: 7, app_id: 1, session: 3, output: "internal".into() };
    let wrong_app = RecordingScope { app_id: 2, ..expected.clone() };
    assert_eq!(HeaderRecording::from_scoped_probe(Some(&expected), Some(&expected)), HeaderRecording::Recording);
    assert_eq!(HeaderRecording::from_scoped_probe(Some(&expected), Some(&wrong_app)), HeaderRecording::Stopped);
    assert_eq!(HeaderRecording::from_scoped_probe(None, Some(&expected)), HeaderRecording::Stopped);
    assert_eq!(HeaderRecording::from_scoped_probe(Some(&expected), None), HeaderRecording::Stopped);
    // Matching malformed tickets are never positive readback; the separate
    // neutral Checking state requires a valid current scope.
    for invalid in [
        RecordingScope { app_id: 0, ..expected.clone() },
        RecordingScope { account: 0, ..expected.clone() },
        RecordingScope { session: 0, ..expected.clone() },
        RecordingScope { output: String::new(), ..expected.clone() },
        RecordingScope { output: "invalid/output".into(), ..expected.clone() },
    ] {
        assert_eq!(HeaderRecording::from_scoped_probe(Some(&invalid), Some(&invalid)), HeaderRecording::Stopped);
    }
}

#[cfg(test)]
fn install_chrome_footer_test_fonts(ctx: &egui::Context) {
    ui::install_fonts(ctx);
}

/// The Library family eases the search field in once on entry (450 ms). Search itself
/// is immediate, and reduced motion skips the transition entirely.
fn re5_enter_rail(ctx: &egui::Context, layout: &mut TopBarLayout, page: &Page, now: f64) {
    let key = Id::unique("steam-header-search-rail-entry");
    let expanded = layout.live.is_some_and(|c| c.left == Re5Left::Expanded) && *page != Page::Search;
    let start = ctx.data_mut(|data| {
        if !expanded { data.remove::<f64>(key); return now; }
        *data.get_temp_mut_or_insert_with(key,||now)
    });
    if !expanded || paint::is_reduced_motion_ctx(ctx) { return; }
    let t=((now-start)/0.450).clamp(0.0,1.0) as f32;
    if t < 1.0 {
        let r=layout.search_rect;
        let start=(38.0*layout.status_unit).min(r.width());
        layout.search_rect.max.x = r.left()+start+(r.width()-start)*(t*t*(3.0-2.0*t));
        ctx.request_repaint_after(std::time::Duration::from_millis(16));
    }
}

/// The app-scoped gear is always registered by the actual overview painter, even
/// where editing is unavailable. Focus::exists reads only this frame's items.
/// The picker, editor, read-only preview and system Controller settings do not
/// register that overview control, even where they share Page::Controller.
fn launcher_controller_overview_title(
    page: &Page,
    group: SteamHeaderGroup,
    launcher_root: bool,
    focus: &super::super::focus::Focus,
) -> Option<&'static str> {
    let Page::Controller(app) = page else { return None };
    (launcher_root
        && group == (SteamHeaderGroup::ScrollFade { left: SteamHeaderLeftSlot::Native })
        && focus.exists(super::controller::settings_id(*app)))
        .then(|| t!("Controller settings"))
}

// A real read-only visit has no registered overview gear, and must not
// borrow one from a previous paint or expose the underlying controls.
fn launcher_controller_view_title(
    page: &Page, group: SteamHeaderGroup, launcher_root: bool, view_active: bool,
) -> Option<&'static str> {
    (launcher_root && view_active && matches!(page, Page::Controller(_))
        && group == (SteamHeaderGroup::ScrollFade { left: SteamHeaderLeftSlot::Native }))
        .then(|| t!("Controller settings"))
}

pub(in crate::bigpicture) fn paint_controller_view_background(p: &Painter, screen: Rect) {
    p.rect_filled(screen, 0.0, SpPalette::GREYNEUTRAL_2);
}

/// A browser document and an explicit title are inputs, not aliases for the route name.
/// Native Store/Community are not WebViews. No native route sets a document title here.
fn re5_left(page: &Page, group: SteamHeaderGroup, signed_in: bool, browser: bool, title: Option<&str>) -> Re5Left {
    use SteamHeaderGroup::*;
    match group {
        Hidden | OverlaySuppressed { backdrop: SteamOverlayBackdrop::ModalPassThrough } => return Re5Left::Hidden,
        _ if *page == Page::Settings && !signed_in => return Re5Left::Hidden,
        OverlaySuppressed { .. } => return Re5Left::Icon,
        _ => {}
    }
    if browser { return Re5Left::Browser; }
    let blank = matches!(page, Page::Tab(Tab::Downloads) | Page::Game(_));
    #[cfg(target_os="linux")]
    let blank = blank || matches!(page, Page::Media(_));
    if !blank && title.is_some_and(|s| !s.is_empty()) { return Re5Left::Title; }
    if matches!(page, Page::Tab(Tab::Library) | Page::Search | Page::HiddenGames(_)) { return Re5Left::Expanded; }
    #[cfg(all(target_os="linux", target_arch="aarch64"))]
    if matches!(page, Page::LocalCollections(..) | Page::LocalCollectionEdit(..) | Page::DeviceCollections(..)) { return Re5Left::Expanded; }
    Re5Left::Icon
}

// The independent native inventory supplies both identity and actual
// liveness. Throttle positive decisions, not observation of invalidation.
const PAD_ALERT_CADENCE: std::time::Duration = std::time::Duration::from_secs(30);
const PAD_ALERT_STALE: std::time::Duration = std::time::Duration::from_secs(3);

#[derive(Default)]
struct PadAlertCache {
    identities: Vec<(u32, client::pads::ConnectionKind)>,
    low_instances: Vec<u32>,
    seen_at: Option<std::time::Instant>,
    measured_at: Option<std::time::Instant>,
    sampled_at: Option<std::time::Instant>,
    notice_feed: super::super::system::notif_rules::ControllerNoticeFeed,
    route: Option<ControllerInventoryRoute>,
    route_since: Option<std::time::Instant>,
    low_channels: (bool, bool),
    notices: std::collections::VecDeque<(ControllerNotice, Option<(bool, bool)>)>,
}
impl PadAlertCache {
    fn invalidate(&mut self) {
        self.identities.clear();
        self.low_instances.clear();
        self.measured_at = None;
        self.sampled_at = None;
    }

    fn observe(&mut self, snapshot: &client::pads::PadInventorySnapshot, now: std::time::Instant) {
        use client::pads::ConnectionKind;
        let Some(at) = snapshot.sampled_at else {
            self.seen_at = Some(self.seen_at.map_or(now, |seen| seen.max(now)));
            self.invalidate();
            return;
        };
        // Do not warm this lease from a previous session, resurrect after a
        // late delivery, or refresh an unchanged sample's original timestamp.
        if self.seen_at.is_some_and(|seen| at <= seen) {
            return;
        }
        if !snapshot.valid || now.checked_duration_since(at).is_none_or(|age| age >= PAD_ALERT_STALE) {
            self.seen_at = Some(now);
            self.invalidate();
            return;
        }
        self.seen_at = Some(at);

        let mut identities: Vec<_> = snapshot.devices.iter()
            .map(|pad| (pad.instance_generation, pad.connection)).collect();
        identities.sort_unstable_by_key(|entry| entry.0);
        if identities.iter().any(|entry| entry.0 == 0)
            || identities.windows(2).any(|pair| pair[0].0 == pair[1].0)
        {
            self.invalidate();
            return;
        }
        let mut currently_low: Vec<_> = snapshot.devices.iter().filter_map(|pad| {
            (pad.connection == ConnectionKind::Wireless
                && pad.battery_percent.is_some_and(|pct| pct <= 15))
                .then_some(pad.instance_generation)
        }).collect();
        currently_low.sort_unstable();
        let due = self.measured_at.is_none_or(|measured| at.saturating_duration_since(measured) >= PAD_ALERT_CADENCE);
        let recovered = self.sampled_at.is_none_or(|previous| at.saturating_duration_since(previous) >= PAD_ALERT_STALE);
        if self.identities != identities || due || recovered {
            self.identities = identities;
            self.measured_at = Some(at);
            self.low_instances = currently_low;
        } else {
            // A known-low instance losing its battery or becoming healthy
            // disappears immediately, even between positive decisions.
            self.low_instances.retain(|id| currently_low.binary_search(id).is_ok());
        }
        self.sampled_at = Some(at);
    }

    fn remaining(&self, now: std::time::Instant) -> Option<std::time::Duration> {
        if self.low_instances.is_empty() {
            return None;
        }
        PAD_ALERT_STALE.checked_sub(now.checked_duration_since(self.sampled_at?)?)
            .filter(|remaining| !remaining.is_zero())
    }
}

use super::super::system::notif_rules::{ControllerNotice, ControllerNoticeFeed, ControllerNoticeKind};

pub(crate) type ControllerNativeKey = (model::SteamId, u64, model::AppId, u64);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ControllerInventoryRoute {
    Root { game: u64, playing: Option<ControllerNativeKey>, notices: bool },
    AwaitNative(ControllerNativeKey),
    Native(ControllerNativeKey),
}

impl ControllerInventoryRoute {
    // Only the same account/login's already running subscription can span the
    // initial ROOT-to-game transfer. A new/returning owner starts cold.
    fn preserves_baseline(self, next: Self) -> bool {
        match (self, next) {
            (Self::Root { playing, notices: true, .. }, Self::Native(key) | Self::AwaitNative(key)) =>
                playing.is_none_or(|prior| prior == key),
            (Self::Root { playing: None, notices: true, .. },
                Self::Root { playing: Some(_), notices: true, .. }) => true,
            (Self::AwaitNative(prior), Self::Native(key)) => prior == key,
            _ => false,
        }
    }

    pub(crate) fn native_transition(
        key: ControllerNativeKey, live: bool, prior: Option<(Self, std::time::Instant)>,
        now: std::time::Instant,
    ) -> Option<Self> {
        if live { return Some(Self::Native(key)); }
        // Initial compositor proof can arrive after ROOT blur. Hold only
        // the already-warm baseline, never a notification-ready lease.
        prior.filter(|(route, start)| match *route {
            Self::Root { playing, notices: true, .. } => playing.is_none_or(|playing| playing == key),
            Self::AwaitNative(old) => old == key && now.saturating_duration_since(*start) < PAD_ALERT_STALE,
            _ => false,
        }).map(|_| Self::AwaitNative(key))
    }
}

impl PadAlertCache {
    fn set_route(
        &mut self, route: ControllerInventoryRoute, low_channels: (bool, bool),
        now: std::time::Instant,
    ) -> bool {
        let changed = self.route != Some(route);
        if changed {
            if !self.route.is_some_and(|old| old.preserves_baseline(route)) {
                self.notice_feed = ControllerNoticeFeed::new(now);
            } else {
                let _ = self.notice_feed.take_pending(now);
            }
            self.notices.clear();
            // The badge keeps its own scope; a notification-only cover is
            // not a header change. It never carries through native playback.
            if !matches!((self.route, route),
                (Some(ControllerInventoryRoute::Root { game: a, .. }),
                    ControllerInventoryRoute::Root { game: b, .. }) if a == b)
            {
                self.invalidate();
                self.seen_at = Some(now);
            }
            self.route = Some(route);
            self.route_since = Some(now);
        }
        // Turning a channel off extinguishes that effect in pending edges;
        // turning it back on must not give an old edge new permission.
        for (_, channels) in &mut self.notices {
            if let Some((popup, sound)) = channels {
                *popup &= low_channels.0;
                *sound &= low_channels.1;
            }
        }
        self.low_channels = low_channels;
        changed
    }

    fn observe_notices(&mut self, sample: &client::pads::PadInventorySnapshot, now: std::time::Instant) -> bool {
        let Some(route) = self.route else { return false; };
        if matches!(route, ControllerInventoryRoute::Root { notices: false, .. }) {
            return false;
        }
        if self.route_since.is_some_and(|since| sample.sampled_at.is_some_and(|at| at <= since)) {
            return false;
        }
        if matches!(route, ControllerInventoryRoute::AwaitNative(_))
            && sample.valid && sample.sampled_at.is_some()
        {
            // While proof is pending, only the old fresh baseline is held,
            // never a new sample/edge. The feed's normal gap bound still wins.
            return false;
        }
        let changed = self.notice_feed.observe(sample, now);
        self.notices.retain(|(notice, _)| self.notice_feed.keeps_visible(*notice, now));
        for notice in self.notice_feed.take_pending(now) {
            let low = notice.kind == ControllerNoticeKind::LowBattery;
            if low || matches!(route, ControllerInventoryRoute::Root { .. }) {
                let channels = low.then_some(self.low_channels);
                if channels != Some((false, false)) {
                    self.notices.push_back((notice, channels));
                }
            }
        }
        while self.notices.len() > 64 {
            self.notices.pop_front();
        }
        changed
    }
}

fn accept_header_inventory(
    cache: &std::sync::Mutex<Option<PadAlertCache>>,
    sample: &client::pads::PadInventorySnapshot,
    now: std::time::Instant,
) -> bool {
    let mut lock = cache.lock().unwrap_or_else(|e| e.into_inner());
    let Some(cache) = lock.as_mut() else { return false; };
    // A fresh heartbeat arriving after a gap needs to request a repaint even
    // if the previous and next samples both described a low battery.
    let was_visible = cache.remaining(now).is_some();
    let had_low = !cache.low_instances.is_empty();
    let notices_changed = cache.observe_notices(sample, now);
    if cache.route.is_none_or(|route| matches!(route, ControllerInventoryRoute::Root { .. })) {
        cache.observe(sample, now);
    }
    let visible = cache.remaining(now).is_some();
    notices_changed || visible != was_visible || (!visible && had_low)
}

pub(crate) type HeaderControllerScope = (model::SteamId, u64, u64);

pub(crate) struct HeaderControllerObserver {
    _guard: Box<dyn Send + Sync>,
    owner: (model::SteamId, u64),
    cache: std::sync::Arc<std::sync::Mutex<Option<PadAlertCache>>>,
}

impl HeaderControllerObserver {
    pub(crate) fn belongs_to(&self, owner: (model::SteamId, u64)) -> bool {
        self.owner == owner
    }

    pub(crate) fn route(&self) -> Option<(ControllerInventoryRoute, std::time::Instant)> {
        let lock = self.cache.lock().unwrap_or_else(|e| e.into_inner());
        let cache = lock.as_ref()?;
        Some((cache.route?, cache.route_since?))
    }

    pub(crate) fn set_route(
        &self, route: ControllerInventoryRoute, low_channels: (bool, bool), now: std::time::Instant,
    ) -> bool {
        self.cache.lock().unwrap_or_else(|e| e.into_inner()).as_mut()
            .is_some_and(|cache| cache.set_route(route, low_channels, now))
    }

    pub(crate) fn remaining(
        &self, scope: HeaderControllerScope, now: std::time::Instant,
    ) -> Option<std::time::Duration> {
        if self.owner != (scope.0, scope.1) { return None; }
        let lock = self.cache.lock().unwrap_or_else(|e| e.into_inner());
        let cache = lock.as_ref()?;
        matches!(cache.route, Some(ControllerInventoryRoute::Root { game, .. }) if game == scope.2)
            .then(|| cache.remaining(now)).flatten()
    }

    pub(crate) fn take_notices(&self, now: std::time::Instant)
        -> Vec<(ControllerNotice, Option<(bool, bool)>)>
    {
        self.cache.lock().unwrap_or_else(|e| e.into_inner()).as_mut()
            .map_or_else(Vec::new, |cache| {
                let feed = &cache.notice_feed;
                cache.notices.drain(..).filter(|(notice, _)| feed.keeps_visible(*notice, now)).collect()
            })
    }

    pub(crate) fn keeps_notice(&self, notice: super::super::system::notif_rules::ControllerNotice,
        now: std::time::Instant) -> bool
    {
        self.cache.lock().unwrap_or_else(|e| e.into_inner()).as_ref()
            .is_some_and(|cache| cache.notice_feed.keeps_visible(notice, now))
    }
}

impl Drop for HeaderControllerObserver {
    fn drop(&mut self) {
        // A callback already copied out of the native bus cannot republish
        // into the retired lease. The guard then removes its own subscription.
        *self.cache.lock().unwrap_or_else(|e| e.into_inner()) = None;
    }
}

pub(crate) fn observe_header_controller_alert(
    ctx: &egui::Context,
    owner: (model::SteamId, u64),
    route: ControllerInventoryRoute,
    low_channels: (bool, bool),
) -> HeaderControllerObserver {
    let ctx = ctx.clone();
    let now = std::time::Instant::now();
    let cache = std::sync::Arc::new(std::sync::Mutex::new(Some(PadAlertCache {
        seen_at: Some(now),
        notice_feed: ControllerNoticeFeed::new(now),
        route: Some(route),
        route_since: Some(now),
        low_channels,
        ..PadAlertCache::default()
    })));
    let callback_cache = cache.clone();
    let guard = client::pads::observe_inventory(move |sample| {
        if accept_header_inventory(&callback_cache, sample, std::time::Instant::now()) {
            ctx.request_repaint_of(egui::ViewportId::ROOT);
        }
    });
    HeaderControllerObserver { _guard: Box::new(guard), owner, cache }
}

fn re5_controller_alert(ctx: &egui::Context, app: &crate::app::SteamApp, active: bool) -> bool {
    if let Some(remaining) = app.header_controller_alert_remaining(ctx, active) {
        ctx.request_repaint_after(remaining);
        true
    } else {
        false
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SteamConnectionStatus {
    NotSignedIn, Connecting, OfflineMode, CachedOffline, Reconnecting, NetworkUnreachable,
    ConnectionFailed, Online, Pending, OnlineSignInRequired, GoOnlineFailed,
}

impl SteamConnectionStatus {
    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::NotSignedIn => t!("Not connected"),
            Self::Connecting => t!("Connecting to Steam…"),
            Self::OfflineMode => t!("Offline mode"),
            Self::CachedOffline => t!("Steam offline"),
            Self::Reconnecting => t!("Reconnecting…"),
            Self::NetworkUnreachable => t!("Network unreachable"),
            Self::ConnectionFailed => t!("Connection error"),
            Self::Online => t!("Connected to Steam"),
            Self::Pending => t!("Pending"),
            Self::OnlineSignInRequired => t!("Sign in again to go online."),
            Self::GoOnlineFailed => t!("Couldn't connect to Steam. Still offline."),
        }
    }

    fn notice(self) -> Option<&'static str> {
        (self!=Self::Online).then(||self.label())
    }

    fn settings_destination(self, authenticated: bool) -> Option<usize> {
        use super::super::settings::{ACCOUNT, INTERNET};
        if !authenticated { return None; }
        match self {
            // The exact refusal is the only status that indicates re-login.
            // Navigate only; Account keeps its existing sign-out/PIN checks.
            Self::OnlineSignInRequired => Some(ACCOUNT),
            Self::OfflineMode | Self::CachedOffline | Self::Reconnecting
                | Self::Pending | Self::GoOnlineFailed => Some(INTERNET),
            _ => None,
        }
    }

    fn settings_link(self, authenticated:bool) -> bool {
        self.settings_destination(authenticated).is_some()
    }
}

fn steam_status_from_observations(
    state:&client::State, error:Option<&str>,
) -> SteamConnectionStatus {
    use SteamConnectionStatus as Status;
    use client::state::Phase;
    if crate::offline_ui::session_owner(state).is_some() {
        return match state.link {
            client::Link::Online => Status::Online,
            client::Link::Reconnecting { .. } => Status::Reconnecting,
            client::Link::Offline => Status::OfflineMode,
        };
    }
    if matches!(&state.phase,Phase::Connecting) { return Status::Connecting; }
    if state.phase == Phase::LoggedOut && let Some(message)=error {
        // A current saved-login CM failure may carry an explicit route error.
        // Only those actual network-unreachable/down reasons can say so.
        // DNS, TLS, timeout and refused/unknown failures prove only failure to
        // connect to Steam; Wi-Fi/Ethernet availability and raw error strings
        // are never promoted to proof of Steam or displayed as account data.
        let lower=message.to_ascii_lowercase();
        return if lower.contains("network is unreachable") || lower.contains("network is down") {
            Status::NetworkUnreachable
        } else { Status::ConnectionFailed };
    }
    // Link defaults to Online before authentication (and after a failed
    // connection reducer reset). That default is not a live CM session.
    Status::NotSignedIn
}

/// The offline link alone proves a local, non-retrying Steam session, not
/// why it was entered. A protected one-time cached login (automatic or
/// explicit) is not the persisted offline-mode preference. Avoid attributing
/// a deliberate mode switch to a transport failure or cached startup.
fn with_offline_presentation(status: SteamConnectionStatus, temporary_cache: bool,
    persisted_offline_mode: bool) -> SteamConnectionStatus {
    if status == SteamConnectionStatus::OfflineMode && (temporary_cache || !persisted_offline_mode) {
        SteamConnectionStatus::CachedOffline
    } else {
        status
    }
}

fn with_connection_activity(
    status: SteamConnectionStatus,
    activity: Option<quick_access::steam_offline_switch::ConnectionActivity>,
) -> SteamConnectionStatus {
    use SteamConnectionStatus as S;
    use quick_access::steam_offline_switch::ConnectionActivity as A;
    match (status, activity) {
        (S::Online | S::OfflineMode | S::CachedOffline, Some(A::Pending)) => S::Pending,
        (S::OfflineMode | S::CachedOffline, Some(A::AuthenticationRequired)) => S::OnlineSignInRequired,
        (S::OfflineMode | S::CachedOffline, Some(A::FailedStillOffline)) => S::GoOnlineFailed,
        // Neither a prior ticket nor a radio sample can override actual login or reconnect.
        _ => status,
    }
}

/// The saved-login actor receipt can lag a frame behind an admitted user action.
/// A queued cached start is not an attempt to reach Steam. Nothing here changes
/// authentication, starts work, or consumes a receipt.
fn current_login_status(state: &client::State, login: &crate::login::LoginForm) -> SteamConnectionStatus {
    use client::state::Phase;
    use SteamConnectionStatus as S;
    if matches!(&state.phase, Phase::LoggedOut | Phase::Connecting) {
        if login.cancelling {
            return S::NotSignedIn;
        }
        if login.signing_in.is_some() {
            return if login.loading_offline { S::Pending } else { S::Connecting };
        }
    }
    let current_error = (!login.cancelling && login.signing_in.is_none())
        .then(|| login.connection_error.as_ref().map(|card| card.message.as_str())).flatten();
    steam_status_from_observations(state, current_error)
}

pub(crate) fn steam_connection_status(f:&Frame<'_>) -> SteamConnectionStatus {
    if f.app.demo || f.app.exiting { return SteamConnectionStatus::NotSignedIn; }
    let login = &f.app.login;
    with_connection_activity(
        with_offline_presentation(
            current_login_status(&f.app.state, login),
            login.offline_once == crate::login::OfflineOnce::Active,
            f.app.prefs.wants_offline,
        ),
        quick_access::steam_offline_switch::connection_activity(f),
    )
}

// The avatar's neutral strip is also the fallback for absent evidence. A
// default Online link before login, Wi-Fi bars, a cached game, or a missing
// self persona is not evidence of public online presence.
fn header_presence(state: &client::State) -> UserPresence {
    if crate::offline_ui::session_owner(state).is_none() || !state.online() {
        return UserPresence::Offline;
    }
    let Some(me) = state.me() else { return UserPresence::Offline; };
    match me.state {
        model::PersonaState::Offline | model::PersonaState::Invisible => UserPresence::Offline,
        // Process-wide playing can outlive account replacement.
        _ if me.in_game() => UserPresence::InGame,
        model::PersonaState::Away | model::PersonaState::Snooze => UserPresence::Away,
        _ => UserPresence::Online,
    }
}

// A transport failure outranks a radio notice; an online Steam client does
// not prove radio connectivity or active voice. Keep fallbacks lazy and
// preserve the existing current-scope, non-identifying labels.
fn select_header_reason(status: SteamConnectionStatus, radio: impl FnOnce() -> Option<String>,
    voice: impl FnOnce() -> Option<String>) -> Option<String> {
    // A stable authenticated Online snapshot is not a message. The existing
    // admitted Link transition observer owns the short "Back online" toast;
    // never turn its successful steady state into a permanent header badge.
    status.notice().map(str::to_owned).or_else(radio).or_else(voice)
}

fn header_reason_width(ctx: &egui::Context, group: SteamHeaderGroup, label: Option<&str>, scale: f32)
    -> Option<f32> {
    if matches!(group, SteamHeaderGroup::OverlaySuppressed { .. } | SteamHeaderGroup::Hidden) {
        return None;
    }
    label.filter(|label| !label.is_empty()).map(|label|
        ctx.fonts_mut(|fonts| fonts.layout_no_wrap(label.to_owned(),
            w::font(18.0 * scale), SpPalette::HIGH_EMPHASIS).size().x) + 20.0 * scale)
}

fn scaled_header_reason_width(
    ctx: &egui::Context, group: SteamHeaderGroup, label: Option<&str>,
    scale: f32, nominal: f32, text: f32, bar_height: f32,
) -> Option<f32> {
    if text <= 1.0 {
        return header_reason_width(ctx, group, label, scale);
    }
    if matches!(group, SteamHeaderGroup::OverlaySuppressed { .. } | SteamHeaderGroup::Hidden) {
        return None;
    }
    label.filter(|label| !label.is_empty()).map(|label| {
        let font = header_reason_font(nominal * text, bar_height);
        ctx.fonts_mut(|fonts| {
            let g = fonts.layout_no_wrap(label.to_owned(), font, SpPalette::HIGH_EMPHASIS);
            primitives::chrome_galley_bounds(&g).width()
        }) + 20.0 * nominal
    })
}

fn steam_connection_badge(p: &Painter, layout: &TopBarLayout, text: &str)
    -> Option<(Rect,std::sync::Arc<egui::Galley>)> {
    let live = layout.live?;
    let cell = live.reason?.intersect(layout.bar_rect).intersect(p.clip_rect());
    if !cell.is_positive() || text.is_empty() { return None; }
    let s = live.nominal_unit.min(cell.height() / 24.0);
    let horizontal = (5.0 * s).min(cell.width() * 0.10);
    let vertical = (2.0 * s).min(cell.height() * 0.10);
    let mut font = header_reason_font(header_label_unit(layout, s), cell.height());
    let ink = SpPalette::HIGH_EMPHASIS;
    let available = cell.width() - 4.0 * horizontal;
    let available_h = cell.height() - 2.0 * vertical;
    if available <= 0.0 || available_h <= 0.0 { return None; }
    // egui may emit the ellipsis even when its glyph exceeds max_width.
    // Keep the selected text size whenever it shows useful text that fits.
    // Only compress an otherwise empty/clipped reading, without taking
    // width from neighboring indicators or changing the full hover label.
    let mut fit = None;
    for _ in 0..6 {
        let mut job = egui::text::LayoutJob::simple(text.to_owned(), font.clone(), ink, available);
        job.wrap.max_rows = 1;
        job.wrap.break_anywhere = true;
        job.wrap.overflow_character = Some('…');
        let galley = p.layout_job(job);
        let bounds = primitives::chrome_galley_bounds(&galley);
        let has_reading = !galley.elided || galley.rows.iter().any(|row| {
            row.glyphs.iter().any(|glyph| !glyph.chr.is_whitespace() && glyph.chr != '…')
        });
        if bounds.width() <= available && bounds.height() <= available_h {
            fit = Some((galley, bounds));
            if has_reading || font.size <= 8.0 { break; }
        }
        let ratio = (available / bounds.width().max(1.0))
            .min(available_h / bounds.height().max(1.0))
            .min(if has_reading { 0.97 } else { 0.74 });
        let next = (font.size * ratio).max(font.size.min(8.0));
        if next >= font.size { break; }
        font.size = next;
    }
    let (galley, bounds) = fit?;
    // A normal-height lane can fit a readable 24pt pill even if the measured
    // one-line label is shorter. Keep that floor independent of adjacent slots.
    let floor = if cell.height() >= 40.0 { 24.0 } else { 0.0 };
    let width = (bounds.width() + 2.0 * horizontal).min(cell.width() - 2.0 * horizontal);
    let width = if cell.width() >= 32.0 { width.max(32.0) } else { width };
    let size = vec2(width, (bounds.height() + 2.0 * vertical).max(floor).min(available_h));
    if size.x <= 0.0 || size.y <= 0.0 { return None; }
    let r = Rect::from_center_size(cell.center(), size);
    Some((r,galley))
}

fn header_connection_target(p: &Painter, layout: &TopBarLayout, text: &str, clip: Rect) -> Option<Rect> {
    visible_header_target(layout.live?.reason?, layout.bar_rect, clip)?;
    let (rect, _) = steam_connection_badge(p, layout, text)?;
    // A crushed explanation is still readable/passive, not a small hotspot.
    if rect.width() < 32.0 || rect.height() < 24.0 { return None; }
    visible_header_target(rect, layout.bar_rect, clip)
}

fn paint_steam_connection_reason(p: &Painter, layout: &TopBarLayout, text: &str) -> Option<Rect> {
    let (r, galley) = steam_connection_badge(p, layout, text)?;
    let p=p.with_clip_rect(r);
    // Only actual transport/radio/voice messages reserve a cell. Preserve
    // their existing warning treatment, never paint a healthy-state badge.
    let unit = layout.live.map_or(layout.status_unit, |live| live.nominal_unit);
    p.rect_filled(r, primitives::corner_radius((4.0 * unit).min(r.height() * 0.5)), Color32::from_rgb(65,54,34));
    let at = r.center() - primitives::chrome_galley_bounds(&galley).center().to_vec2();
    p.galley(at,galley,SpPalette::HIGH_EMPHASIS);
    Some(r)
}

fn expose_passive_connection_reason(
    ui: &Ui,
    painted: Rect,
    linked: Option<Rect>,
    text: &str,
) -> Option<egui::Response> {
    // Long reasons can be ellipsized even when they are not navigation
    // actions. Disclose the current full reason on exactly the painted pill,
    // without a second widget over an existing gate or a new focus action.
    if !ui.is_enabled() || !ui.is_visible() || linked == Some(painted) {
        return None;
    }
    let rect = visible_header_target(painted, painted, ui.clip_rect())?;
    let response = ui.interact(rect, Id::unique("bp-header-connection-reason"), Sense::hover());
    response.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Label, true, text));
    Some(response.on_hover_text(text))
}

#[cfg(test)]
fn paint_steam_connection(p:&Painter,layout:&TopBarLayout,text:&str) {
    let _ = paint_steam_connection_reason(p,layout,text);
}

#[cfg(test)]
mod re5_header_tests {
    use super::*;
    fn at(page:&Page, signed:bool)->Re5Left {
        re5_left(page,SteamHeaderGroup::for_route(page),signed,false,None)
    }
    #[test]
    fn route_evidence_and_suppression_are_independent() {
        use Re5Left::*;
        for page in [Page::Game(42),Page::Tab(Tab::Downloads),Page::Tab(Tab::Friends),
            Page::Tab(Tab::Home),Page::Tab(Tab::Store),Page::Settings] {
            assert_eq!(at(&page,true),Icon);
            for backdrop in [SteamOverlayBackdrop::QamPassThrough,SteamOverlayBackdrop::LeftMenuScrim] {
                assert_eq!(re5_left(&page,SteamHeaderGroup::OverlaySuppressed{backdrop},true,false,None),Icon);
            }
            assert_eq!(re5_left(&page,SteamHeaderGroup::OverlaySuppressed{backdrop:SteamOverlayBackdrop::ModalPassThrough},true,false,None),Hidden);
        }
        assert_eq!(at(&Page::Settings,false),Hidden);
        for page in [Page::Tab(Tab::Library),Page::HiddenGames(7),Page::Search] { assert_eq!(at(&page,true),Expanded); }
        let g=SteamHeaderGroup::for_route(&Page::Search);
        assert_eq!(re5_left(&Page::Search,g,true,true,Some("document")),Browser);
        assert_eq!(re5_left(&Page::Search,g,true,false,Some("document")),Title);
        for page in [Page::Tab(Tab::Downloads),Page::Game(7)] {
            assert_eq!(re5_left(&page,g,true,false,Some("wrong route title")),Icon);
        }
    }

}

/// Lay out the whole localized string within its own action cell. Prefer
/// wrapping at the normal font size; only fit down if height is exhausted.
pub(super) fn paint_cell_label(p: &Painter, cell: Rect, label: &str, font: FontId, ink: Color32) {
    if !cell.is_positive() || label.is_empty() { return; }
    let layout = |size: f32| {
        let mut f = font.clone();
        f.size = size;
        p.layout(label.to_owned(), f, ink, cell.width())
    };
    let fits = |size: egui::Vec2| size.x <= cell.width() && size.y <= cell.height();
    let mut galley = layout(font.size);
    if !fits(galley.size()) {
        let (mut lo, mut hi) = (0.5_f32.min(font.size), font.size);
        for _ in 0..8 {
            let mid = (lo + hi) * 0.5;
            if fits(layout(mid).size()) { lo = mid; } else { hi = mid; }
        }
        galley = layout(lo);
    }
    let origin = Align2::LEFT_CENTER.anchor_size(cell.left_center(), galley.size()).min;
    p.with_clip_rect(cell.intersect(p.clip_rect())).galley(origin, galley, ink);
}

#[cfg(test)]
#[test]
fn w33_compact_footer_reserves_touch_height_in_layout() {
    for scale in [0.67, 1.0, 1.5] {
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(640.0, 480.0));
        assert!(footer_height(screen, scale) >= paint::MIN_HIT_TARGET_PX);
    }
}

// ---------- Persistent `<Header>` Four-Group State Machine (`sp.js:11106550` HeaderStore) ----------

/// Left-hand slot behavior for visible `<Header>` groups.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SteamHeaderLeftSlot {
    /// Home shell (display and actions are independently gated by live status).
    HomeIcon,
    /// Library / Search / LocalCollections: inline expanded universal search (`show-expanded`).
    ExpandedSearch,
    /// Two-column `PagedSettingsDialog` (`Settings`, `GameManage` / AppProperties):
    /// `#2B2D33 | #1A1C21` rail & pane reach `y = 0` under a transparent header.
    HiddenOverTwoColumnRail,
    /// Ordinary native subpage. This is not evidence of an explicit document title.
    Native,
}

/// Backdrop policy while an overlay covers `<RouteOutlet>` (Group C).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SteamOverlayBackdrop {
    /// Left Steam Main Menu: dark translucent scrim `rgba(0,0,0,0.886)` (226).
    LeftMenuScrim,
    /// Right Quick Access Menu (all 7 tabs, Decky subpages & file pickers): solid `#000000`.
    QamPassThrough,
    /// Centered modals / dropdowns / sort-filter / gear menu / file picker / OSK: solid `#000000`.
    ModalPassThrough,
}

/// Active overlay covering `<RouteOutlet>`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SteamOverlayKind {
    None,
    LeftMenu,
    Qam,
    Modal,
}

/// Pure inputs to [`SteamHeaderGroup::resolve`] (headlessly testable across all 39+ routes).
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct SteamHeaderContext<'a> {
    pub page: &'a Page,
    pub is_login: bool,
    pub in_game_normal_play: bool,
    pub controller_view_fullscreen: bool,
    pub overlay: SteamOverlayKind,
}

/// Declarative `<Header>` 4-group state machine aligned 1:1 with `sp.js:11106550` `HeaderStore`.
///
/// Exhaustively covers every Aurora `Page::*` variant without any route whitelist or
/// competing per-overlay booleans; every visible group shares the single `1.42×` SteamOS
/// right-hand status cluster.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SteamHeaderGroup {
    /// Group A (`Ai` @ `sp.js:11106560`): transparent at scroll=0, fades to `rgba(0,0,0,0.5)` on scroll/focus.
    ScrollFade { left: SteamHeaderLeftSlot },
    /// Group B (`rn` @ `sp.js:11106810`): solid `#000000` `.HeaderOpaque` backdrop + standard status cluster.
    OpaqueBlack { left: SteamHeaderLeftSlot },
    /// Group C (`GamepadModalPosition` / `MenuStore`): header focus disabled, left search suppressed,
    /// right-hand status cluster painted at 100% full brightness without icon degradation.
    OverlaySuppressed { backdrop: SteamOverlayBackdrop },
    /// Group D (`BShowHeader() == false`): `0px` height (`--basicui-header-height: 0px`).
    Hidden,
}

impl SteamHeaderGroup {
    /// Exhaustively classify every `Page::*` route (zero wildcard fallback).
    pub(crate) fn for_route(page: &Page) -> Self {
        use SteamHeaderLeftSlot::*;
        match page {
            // Group A (`Ai` @ `sp.js:11106560`): Transparent / scroll-faded shell routes.
            Page::Tab(Tab::Home) => Self::ScrollFade { left: HomeIcon },
            Page::Tab(Tab::Library) | Page::Search | Page::HiddenGames(_) => {
                Self::ScrollFade { left: ExpandedSearch }
            }
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            Page::LocalCollections(..) | Page::LocalCollectionEdit(..) | Page::DeviceCollections(..) => {
                Self::ScrollFade { left: ExpandedSearch }
            }
            Page::Settings | Page::GameManage(_) | Page::GameLanguage(_) => {
                Self::ScrollFade { left: HiddenOverTwoColumnRail }
            }
            #[cfg(target_os = "linux")]
            Page::Compatibility(_) => Self::ScrollFade { left: HiddenOverTwoColumnRail },
            Page::Tab(Tab::Downloads | Tab::Friends)
            | Page::Game(_)
            | Page::LanguageUpdate(_)
            | Page::Controller(_)
            | Page::ControllerCalibration(..)
            | Page::Notifications
            | Page::Friend(_)
            | Page::Group(_)
            | Page::Chat(_)
            | Page::Voice(..)
            | Page::Install(_) => Self::ScrollFade { left: Native },
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            Page::CancelDownload(..) => Self::ScrollFade { left: Native },
            #[cfg(target_os = "linux")]
            Page::Media(_) => Self::ScrollFade { left: Native },

            // Group B (`rn` @ `sp.js:11106810`): Opaque `#000000` SteamWeb / Store / Community / Profile routes.
            Page::Tab(Tab::Store) => Self::OpaqueBlack { left: Native },
            Page::StoreApp(_)
            | Page::StoreShelf(..)
            | Page::DiscoveryQueue(_)
            | Page::Cart
            | Page::Wishlist
            | Page::Market(_)
            | Page::Review(..)
            | Page::News(..)
            | Page::Profile(_)
            | Page::ProfileGames(_)
            | Page::ProfileBadges(_)
            | Page::ProfileCards(..)
            | Page::ProfileReviews(_)
            | Page::ProfileGroups(_)
            | Page::ProfileEdit
            | Page::Support(..)
            | Page::CommunityNews(..)
            | Page::Embedded(..) => Self::OpaqueBlack { left: Native },
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            Page::Workshop(..) | Page::Broadcasts(..) => {
                Self::OpaqueBlack { left: Native }
            }

            // Group D (`BShowHeader() == false`): Fullscreen headerless surfaces (`0px`).
            Page::Shots(..) | Page::Video(..) => Self::Hidden,
        }
    }

    /// Resolve the live `<Header>` group from route, fullscreen mode, and active overlay.
    pub(crate) fn resolve(ctx: SteamHeaderContext<'_>) -> Self {
        if ctx.is_login || ctx.in_game_normal_play || ctx.controller_view_fullscreen {
            return Self::Hidden;
        }
        let route_group = Self::for_route(ctx.page);
        if route_group == Self::Hidden {
            return Self::Hidden;
        }
        match ctx.overlay {
            SteamOverlayKind::None => route_group,
            SteamOverlayKind::LeftMenu => Self::OverlaySuppressed {
                backdrop: SteamOverlayBackdrop::LeftMenuScrim,
            },
            SteamOverlayKind::Qam => Self::OverlaySuppressed {
                backdrop: SteamOverlayBackdrop::QamPassThrough,
            },
            SteamOverlayKind::Modal => Self::OverlaySuppressed {
                backdrop: SteamOverlayBackdrop::ModalPassThrough,
            },
        }
    }

    pub(crate) fn is_opaque_backdrop(self, high_contrast: bool) -> bool {
        match self {
            Self::ScrollFade { .. } => high_contrast,
            Self::OpaqueBlack { .. } => true,
            Self::OverlaySuppressed { backdrop } => {
                high_contrast || backdrop != SteamOverlayBackdrop::LeftMenuScrim
            }
            Self::Hidden => false,
        }
    }
}

fn properties_subsheet_open(bp: &BigPicture, ctx: &egui::Context, page: &Page) -> bool {
    if let Page::GameManage(app) = page {
        #[cfg(target_os = "linux")]
        let tool_sheet = bp.manage.gap5_tools.is_some();
        #[cfg(not(target_os = "linux"))]
        let tool_sheet = false;
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        let move_modal = bp.manage.move_review_open();
        #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
        let move_modal = false;
        tool_sheet
            || move_modal
            || bp.manage.confirm_uninstall
            || bp.manage.cleanup_plan.is_some()
            || bp.manage.beta_preview.is_some()
            || bp.manage.dlc_plan.is_some()
            || bp.manage.launch.is_some()
            || super::game_menus::properties_dropdown_is_open(ctx, *app)
    } else {
        false
    }
}

/// Only Properties-owned covers, with no change to the separate backdrop
/// policy. A modal can appear between a footer release and its next-frame edge.
pub(in crate::bigpicture) fn properties_menu_covered(
    bp: &BigPicture, ctx: &egui::Context, page: &Page,
) -> bool {
    use super::super::settings::recording_property_input::{
        property_discard_review_key, PropertyDiscardReview,
    };
    let Page::GameManage(app) = *page else { return false; };
    let discard_key = property_discard_review_key(ctx);
    let frame = ctx.cumulative_frame_nr();
    let now = ctx.input(|i| i.time);
    let viewport = ctx.viewport_id();
    properties_subsheet_open(bp, ctx, page)
        || bp.manage.account_privacy.reviewing()
        || super::game_menus::private_beta_input_fenced(ctx)
        || (bp.manage.property_tab == super::game_menus::GamePropertiesTab::GameRecording
            && ctx.data(|d| d.get_temp::<PropertyDiscardReview>(discard_key)).is_some_and(|review| {
                let key = review.key;
                key.app() == app && key.visit == bp.page_since.to_bits()
                    && key.focus_epoch == bp.page_focus_epoch && key.viewport == viewport
                    && review.current(Some(key), frame, now)
            }))
}

fn properties_footer_menu_available(bp: &BigPicture, ctx: &egui::Context, page: &Page) -> bool {
    matches!(page, Page::GameManage(_))
        && bp.active && bp.is_steam_skin() && !bp.in_game()
        && ctx.viewport_id() == egui::ViewportId::ROOT
        && super::super::handoff::focused(ctx)
        && bp.focus_arbitrator.active_layer() == super::super::focus_arbitrator::ForegroundLayer::LauncherBase
        && bp.menu.is_none() && bp.quick_access.is_none() && bp.game_gear_menu.is_none()
        && bp.library_filter_drawer.is_none() && bp.shortcut_picker.is_none()
        && !bp.pin_modal_open() && !bp.cloud_conflict.is_open() && !bp.activate_product.is_open()
        && bp.force_quit.is_none() && !bp.launch_dialog && !bp.launch_modal_owns_input()
        && !footer_cover_owns_input(bp, ctx)
        && !super::super::settings::settings_dropdown_visible(bp)
        && !super::super::input::menu_chords::modal_fenced(ctx)
        && !properties_menu_covered(bp, ctx, page)
}

pub(in crate::bigpicture) fn voice_bar_interactive(bp: &BigPicture, ui: &Ui, page: &Page) -> bool {
    ui.is_enabled() && active_overlay_kind(bp, ui, page) == SteamOverlayKind::None
        && !bp.is_lock_screen_active()
}

fn active_overlay_kind(bp: &BigPicture, ui: &Ui, page: &Page) -> SteamOverlayKind {
    // On Page::Search with OSK open, the `<Header>` ExpandedSearch input is the live
    // typing target rather than an obscured surface behind a modal overlay.
    let search_bar_osk = *page == Page::Search && bp.search_osk_open;
    let blocking_modal = bp.cloud_conflict.is_open()
        || bp.activate_product.is_open()
        || bp.pin_modal_open()
        || bp.is_lock_screen_active()
        || bp.game_gear_menu.is_some()
        || bp.library_filter_drawer.is_some()
        || (bp.osk_open() && !search_bar_osk)
        || bp.launch_dialog
        || bp.guide_chord_sheet
        || super::super::settings::settings_dropdown_visible(bp)
        || properties_subsheet_open(bp, ui.ctx(), page);
    if blocking_modal {
        SteamOverlayKind::Modal
    } else if bp.quick_access.is_some() {
        SteamOverlayKind::Qam
    } else if let Some(menu) = &bp.menu {
        if menu.ordinary_launcher_chrome() {
            SteamOverlayKind::LeftMenu
        } else {
            SteamOverlayKind::Modal
        }
    } else if bp.shortcut_picker.is_some() {
        SteamOverlayKind::Modal
    } else {
        SteamOverlayKind::None
    }
}

fn resolve_header_group(
    bp: &BigPicture,
    ui: &Ui,
    page: &Page,
    controller_view_fullscreen: bool,
) -> SteamHeaderGroup {
    let overlay = active_overlay_kind(bp, ui, page);
    let in_game_normal_play = bp.in_game_normal_play() && overlay == SteamOverlayKind::None;
    SteamHeaderGroup::resolve(SteamHeaderContext {
        page,
        is_login: false,
        in_game_normal_play,
        controller_view_fullscreen,
        overlay,
    })
}

fn appearance_for_header_group(
    group: SteamHeaderGroup,
    page: &Page,
    high_contrast: bool,
) -> ChromeAppearance {
    match group {
        SteamHeaderGroup::ScrollFade { left } => {
            let page_chrome = match page {
                Page::Tab(Tab::Home) if !high_contrast => Some(PageChrome::Home),
                Page::Tab(Tab::Library) => Some(PageChrome::Library),
                Page::Game(_) => Some(PageChrome::Detail),
                Page::Settings if !high_contrast => Some(PageChrome::Settings),
                _ => None,
            };
            ChromeAppearance {
                page: page_chrome,
                launcher_qam: false,
                launcher_main_menu: false,
                expanded_search: left == SteamHeaderLeftSlot::ExpandedSearch,
                two_column_rail: !high_contrast
                    && left == SteamHeaderLeftSlot::HiddenOverTwoColumnRail,
                overlay_suppressed: false,
                unified_footer: true,
                search_page_input: *page == Page::Search,
                search_has_query: false,
                search_caret: 0,
                search_selected_all: false,
                search_show_caret: false,
            }
        }
        SteamHeaderGroup::OpaqueBlack { left } => ChromeAppearance {
            page: None,
            launcher_qam: false,
            launcher_main_menu: false,
            expanded_search: left == SteamHeaderLeftSlot::ExpandedSearch,
            two_column_rail: false,
            overlay_suppressed: false,
            unified_footer: true,
            search_page_input: false,
            search_has_query: false,
            search_caret: 0,
            search_selected_all: false,
            search_show_caret: false,
        },
        SteamHeaderGroup::OverlaySuppressed { backdrop: SteamOverlayBackdrop::LeftMenuScrim } if !high_contrast => ChromeAppearance::ordinary_launcher_main_menu(),
        SteamHeaderGroup::OverlaySuppressed { backdrop } => ChromeAppearance {
            page: None,
            launcher_qam: backdrop == SteamOverlayBackdrop::QamPassThrough,
            launcher_main_menu: !high_contrast && backdrop == SteamOverlayBackdrop::LeftMenuScrim,
            expanded_search: false,
            two_column_rail: false,
            overlay_suppressed: true,
            unified_footer: true,
            search_page_input: false,
            search_has_query: false,
            search_caret: 0,
            search_selected_all: false,
            search_show_caret: false,
        },
        SteamHeaderGroup::Hidden => ChromeAppearance {
            page: None,
            launcher_qam: false,
            launcher_main_menu: false,
            expanded_search: false,
            two_column_rail: false,
            overlay_suppressed: false,
            unified_footer: true,
            search_page_input: false,
            search_has_query: false,
            search_caret: 0,
            search_selected_all: false,
            search_show_caret: false,
        },
    }
}

/// True interface accessibility high-contrast setting. Completely decoupled from
/// `aurora_decky_live_high_contrast` (which tracks FPS-counter ink preferences).
fn chrome_high_contrast(bp: &mut BigPicture) -> bool {
    bp.settings.ensure_accessibility_loaded().high_contrast
}

/// Unified reserved `<Header>` height shared by `mod.rs::frame` (`top_h`) and
/// `chrome::draw_top_bar`, eliminating the `74px` vs `57px` `17px` `full_top_band` seam.
/// Returns `0.0` for [`SteamHeaderGroup::Hidden`].
pub(crate) fn reserved_header_height(
    bp: &mut BigPicture,
    ui: &Ui,
    screen: Rect,
    scale: f32,
    controller_view_fullscreen: bool,
) -> f32 {
    let page = bp.page();
    let group = resolve_header_group(bp, ui, &page, controller_view_fullscreen);
    if group == SteamHeaderGroup::Hidden {
        return 0.0;
    }
    let steam_skin = bp.is_steam_skin();
    let high_contrast = chrome_high_contrast(bp);
    let standard = standard_launcher_chrome_scale(bp, ui, screen, scale, steam_skin, high_contrast);
    let text = launcher_header_text_factor(ui.ctx(), standard);
    header_height_with_text(screen, standard.unwrap_or(scale), text)
}

/// The launcher text selector is not the hosted view multiplier and must
/// not be applied again to QAM, Decky, the game-side drawer, or the OSK.
fn launcher_footer_text_factor(bp: &mut BigPicture, ctx: &egui::Context) -> f32 {
    if bp.in_game() || bp.quick_access.is_some() || bp.osk_open() {
        1.0
    } else {
        root_launcher_geometry(ctx).map_or_else(
            || bp.settings.ensure_accessibility_loaded().ui_text_scale_factor(),
            |root| root.text_factor,
        )
    }
}

fn launcher_header_text_factor(ctx: &egui::Context, standard: Option<f32>) -> f32 {
    // Only the normal root launcher takes this new independent input.
    // Other skins, in-game chrome and high contrast retain their prior path.
    standard.and_then(|_| root_launcher_geometry(ctx)).map_or(1.0, |root| root.text_factor)
}

fn launcher_footer_view_scale(
    bp: &BigPicture, ui: &Ui, screen: Rect, scale: f32, steam_skin: bool, high_contrast: bool,
) -> Option<f32> {
    (steam_skin && !high_contrast && !bp.in_game() && ui.ctx().viewport_id() == egui::ViewportId::ROOT)
        .then(|| {
            root_launcher_geometry(ui.ctx()).map(|root| root.scale)
                .unwrap_or_else(|| steam_launcher_css_scale(screen, scale, ui.ctx().pixels_per_point()))
        })
}

#[derive(Clone, Copy)]
struct RootLauncherGeometry {
    pass: u64,
    scale: f32,
    text_factor: f32,
}

fn root_launcher_geometry_scale_value(
    screen: Rect,
    ppp: f32,
    mode: super::super::system::display_ergonomics::ViewScalePreference,
    picture: f32,
) -> Option<f32> {
    if !primitives::rect_is_finite(screen) || !ppp.is_finite() || ppp <= 0.0
        || !picture.is_finite() || picture <= 0.0
    {
        return None;
    }
    // The full viewport is already in logical points. Auto uses the
    // calibrated physical viewport reference, not the Home page's content
    // multiplier or a second application of egui scale. Manual is the already
    // resolved pre-page picture scale, not a cap or a second multiplier.
    let scale = if mode.is_auto() {
        let fitted = (screen.width() / 1920.0).min(screen.height() / 1080.0);
        (1.42 * fitted).max(ppp.recip())
    } else {
        picture
    };
    scale.is_finite().then(|| primitives::sanitize_scale(scale))
}

fn root_launcher_geometry_id() -> Id {
    Id::unique("root-launcher-chrome-geometry")
}

#[cfg(test)]
pub(in crate::bigpicture) fn publish_root_launcher_geometry(
    ctx: &egui::Context,
    screen: Rect,
    mode: Option<super::super::system::display_ergonomics::ViewScalePreference>,
    picture: f32,
) {
    publish_root_launcher_geometry_with_text(ctx, screen, mode, picture, 1.0);
}

pub(in crate::bigpicture) fn publish_root_launcher_geometry_with_text(
    ctx: &egui::Context,
    screen: Rect,
    mode: Option<super::super::system::display_ergonomics::ViewScalePreference>,
    picture: f32,
    text_factor: f32,
) {
    if ctx.viewport_id() != egui::ViewportId::ROOT {
        return;
    }
    let geometry = mode
        .and_then(|mode| root_launcher_geometry_scale_value(screen, ctx.pixels_per_point(), mode, picture))
        .map(|scale| RootLauncherGeometry {
            pass: ctx.cumulative_pass_nr(), scale, text_factor: header_text_factor(text_factor),
        });
    ctx.data_mut(|d| {
        let key = root_launcher_geometry_id();
        if let Some(geometry) = geometry {
            d.insert_temp(key, geometry);
        } else {
            d.remove::<RootLauncherGeometry>(key);
        }
    });
}

fn root_launcher_geometry(ctx: &egui::Context) -> Option<RootLauncherGeometry> {
    if ctx.viewport_id() != egui::ViewportId::ROOT {
        return None;
    }
    let pass = ctx.cumulative_pass_nr();
    ctx.data(|d| d.get_temp::<RootLauncherGeometry>(root_launcher_geometry_id()))
        .filter(|geometry| geometry.pass == pass)
}

pub(in crate::bigpicture) fn root_launcher_geometry_scale(ctx: &egui::Context) -> Option<f32> {
    // Historical body/menu/controller consumers use this public projection.
    // At non-stock text they previously received no root geometry. Keep that
    // unrelated density contract; only the two chrome bands use the full snapshot.
    root_launcher_geometry(ctx).filter(|root| root.text_factor <= 1.0).map(|root| root.scale)
}

/// BackgroundGlass samples the current ROOT geometry, not the separate
/// accessibility text multiplier or a page-specific body density. Keep
/// the existing body/menu geometry accessor above unchanged.
pub(in crate::bigpicture) fn root_launcher_glass_scale(ctx: &egui::Context) -> Option<f32> {
    root_launcher_geometry(ctx).map(|root| root.scale)
}

#[derive(Clone, Copy)]
struct LauncherToastHeader {
    pass: u64,
    rect: Rect,
}

fn launcher_toast_header_key(ctx: &egui::Context) -> Id {
    Id::unique(("w47-launcher-toast-header", ctx.viewport_id()))
}

fn publish_launcher_toast_header(ctx: &egui::Context, rect: Rect) {
    let rect = rect.intersect(ctx.content_rect());
    let key = launcher_toast_header_key(ctx);
    let pass = ctx.cumulative_pass_nr();
    ctx.data_mut(|data| {
        if rect.is_finite() && rect.is_positive() {
            data.insert_temp(key, LauncherToastHeader { pass, rect });
        } else {
            data.remove::<LauncherToastHeader>(key);
        }
    });
}

pub(in crate::bigpicture) fn launcher_toast_header(ctx: &egui::Context) -> Option<Rect> {
    // The scope key calls viewport_id(), which acquires the Context lock.
    // Resolve both the viewport and pass before borrowing its data.
    let key = launcher_toast_header_key(ctx);
    let pass = ctx.cumulative_pass_nr();
    ctx.data(|data| data.get_temp::<LauncherToastHeader>(key))
        .filter(|receipt| receipt.pass == pass)
        .map(|receipt| receipt.rect)
}


fn launcher_footer_rect(viewport: Rect, height: f32) -> Rect {
    Rect::from_min_max(pos2(viewport.left(), viewport.bottom() - height), viewport.max)
}

pub(in crate::bigpicture) fn footer_cover_owns_input(bp: &BigPicture, ctx: &egui::Context) -> bool {
    bp.osk_open() || bp.guide_chord_sheet || bp.is_lock_screen_active()
        || super::super::system::power::critical_countdown_rect(ctx).is_some()
}

fn publish_footer_footprint(bp: &BigPicture, ui: &Ui, bar: Rect, text_factor: f32) {
    let focus_rect = if let Some(gear) = &bp.game_gear_menu {
        gear.focus.focused().map(|(r, _)| r)
    } else if let Some(drawer) = &bp.library_filter_drawer {
        drawer.focus.focused().map(|(r, _)| r)
    } else if let Some(menu) = &bp.menu {
        menu.focus().focused().map(|(r, _)| r)
    } else if let Some(qam) = &bp.quick_access {
        qam.footer_scope(ui.ctx()).target_rect()
    } else {
        bp.focus.focused().map(|(r, _)| r)
    };
    crate::shell::set_steam_chrome_footprint(
        ui.ctx(),
        bar.intersect(ui.clip_rect()),
        text_factor,
        focus_rect,
        bp.osk_open() || bp.guide_chord_sheet || bp.is_lock_screen_active(),
    );
}

/// Invalidate a held pointer even if the next foreground's slot has exactly
/// the same label (e.g. Select on a page vs Select in a dialog).
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct FooterScope {
    route: String,
    visit: u64,
    opened: u64,
    layer: super::super::focus_arbitrator::ForegroundLayer,
    flags: u16,
    focus: Option<Id>,
    sublayer: String,
    qam: Option<quick_access::QamFooterScope>,
    properties_root_guide: Option<bool>,
}
impl FooterScope {
    fn allows(&self, press: Option<Press>) -> bool {
        if press == Some(Press::Guide) && self.properties_root_guide == Some(false) {
            return false;
        }
        press != Some(Press::A) || self.qam.is_none_or(|qam| {
            self.layer == super::super::focus_arbitrator::ForegroundLayer::RightQam
                && qam.target_rect().is_some()
        })
    }
}

fn footer_action_scope(bp: &BigPicture, ctx: &egui::Context) -> FooterScope {
    let owners = [bp.in_game(), bp.quick_access.is_some(), bp.menu.is_some(), bp.game_gear_menu.is_some(),
        bp.library_filter_drawer.is_some(), bp.cloud_conflict.is_open(), bp.activate_product.is_open(),
        bp.pin_modal_open(), bp.shortcut_picker.is_some(), bp.launch_dialog,
        super::super::settings::settings_dropdown_visible(bp), bp.osk_open(), bp.guide_chord_sheet,
        bp.is_lock_screen_active(), super::super::system::power::critical_countdown_rect(ctx).is_some(),
        bp.controller_view_chrome_active()];
    let flags = owners.into_iter().enumerate().fold(0, |mask, (bit, set)| mask | ((set as u16) << bit));
    let mut qam_scope = None;
    let (focus,sublayer) = if let Some(gear) = &bp.game_gear_menu {
        (gear.focus.current, format!("gear:{:?}:{}:{}",gear.view,gear.app_id,gear.opened_at.to_bits()))
    } else if let Some(drawer) = &bp.library_filter_drawer {
        (drawer.focus.current,format!("filter:{}:{}",drawer.is_sort_menu(),drawer.opened_at.to_bits()))
    } else if let Some(menu) = &bp.menu {
        (menu.focus().current,format!("menu:{}:{}:{}",menu.gap6_main_root(),menu.power_footer_guide_active(),menu.back_label()))
    } else if let Some(qam) = &bp.quick_access {
        let target = qam.footer_scope(ctx);
        qam_scope = Some(target);
        (target.row, String::new())
    } else if matches!(bp.page(), Page::Tab(Tab::Library)) {
        let collection = bp.steam_library_collection.as_ref().map(|(key, _)| key);
        let grid = Id::new((bp.steam_library_tab, collection, &bp.library_query));
        (bp.focus.current, format!("library:{grid:?}"))
    } else if matches!(bp.page(), Page::GameManage(_)) {
        (bp.focus.current, format!("properties:{:?}", bp.manage.property_tab))
    } else {
        (bp.focus.current,String::new())
    };
    let page = bp.page();
    let properties_root_guide = (matches!(page, Page::GameManage(_))
        && bp.menu.is_none() && bp.quick_access.is_none() && bp.game_gear_menu.is_none()
        && bp.library_filter_drawer.is_none() && bp.shortcut_picker.is_none())
        .then(|| properties_footer_menu_available(bp, ctx, &page));
    FooterScope { route: page.key(), visit: bp.page_focus_epoch, opened: bp.page_since.to_bits(),
        layer: bp.focus_arbitrator.active_layer(), flags, focus, sublayer, qam: qam_scope,
        properties_root_guide }
}

#[derive(Clone)]
struct FooterPressStamp {
    scope: FooterScope,
    press: Option<Press>,
    rect: Rect,
    interact_rect: Rect,
    last_frame: u64,
    session: Option<(u64,u64,u64)>,
    presentation: (GlyphFamily, bool),
}
fn footer_session_key() -> Id { Id::unique("w14-footer-session") }
fn footer_queue_key() -> Id { Id::unique("w14-footer-queued") }
fn footer_session(ctx: &egui::Context) -> Option<(u64,u64,u64)> {
    ctx.data(|d| d.get_temp(footer_session_key()))
}
/// A footer release is only a fresh press on the same complete visible action.
/// Holds are retired if the target disappears, moves, changes focus or owner.
fn footer_fresh_click(ui:&Ui, response:&egui::Response, scope:&FooterScope, press:Option<Press>, hit:Rect,
    presentation: (GlyphFamily, bool)) -> bool {
    let ctx=ui.ctx();
    if !scope.allows(press) { return false; }
    let frame=ctx.cumulative_frame_nr();
    let session=footer_session(ctx);
    let key=response.id.with("w14-press-owner");
    let slot=response.interact_rect;
    let from_global=ctx.layer_transform_from_global(response.layer_id);
    let to_layer=|pos: Pos2| from_global.map_or(pos, |t| t * pos);
    let (pressed, down, released, press_pos, release_pos, mixed)=ui.input(|i|{
        let mut press_pos=None;
        let mut release_pos=None;
        let mut saw_press=false;
        let mut saw_release=false;
        let mut mixed=false;
        for event in &i.raw.events {
            match *event {
                egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed: true, .. } => {
                    mixed |= saw_press || saw_release;
                    saw_press=true;
                    press_pos=Some(to_layer(pos));
                }
                egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed: false, .. } => {
                    mixed |= saw_release;
                    saw_release=true;
                    release_pos=Some(to_layer(pos));
                }
                _ => {}
            }
        }
        (
            i.pointer.primary_pressed(),
            i.pointer.primary_down(),
            i.pointer.primary_released(),
            press_pos.or_else(|| i.pointer.press_origin().map(to_layer)),
            release_pos,
            mixed,
        )
    });
    let retained=!ctx.will_discard();
    // Response and viewport queries may acquire the Context lock. Resolve them before data_mut.
    // egui hit-tests against prev_pass with an interact_radius margin, and a later PointerMoved
    // in the same batch overwrites interact_pos. Require both primary edges to land in the
    // same clipped slot, and on press require that slot to match the visible prev_pass slot.
    let prev_same_slot=ctx.viewport(|v|{
        v.prev_pass.widgets.get(response.id).is_some_and(|w|{
            w.enabled && w.layer_id==response.layer_id && w.interact_rect==slot
        })
    });
    let slot_valid=hit.is_positive() && slot.is_positive();
    let press_in_slot=slot_valid && press_pos.is_some_and(|pos| slot.contains(pos));
    let release_in_slot=slot_valid
        && release_pos.or_else(|| response.interact_pointer_pos()).is_some_and(|pos| slot.contains(pos));
    let down_on=response.is_pointer_button_down_on();
    let clicked=!mixed && released && !pressed && release_in_slot
        && response.clicked_by(egui::PointerButton::Primary);
    let pressed_here=!mixed && pressed && !released && prev_same_slot && press_in_slot && down_on;
    ctx.data_mut(|d| {
        let previous=d.get_temp::<FooterPressStamp>(key);
        let current=previous.filter(|p|p.scope==*scope && p.press==press && p.rect==hit
            && p.interact_rect==slot && p.session==session && p.presentation==presentation
            && frame>=p.last_frame && frame-p.last_frame<=1);
        let accepted=clicked && current.is_some() && retained;
        if pressed_here {
            d.insert_temp(key,FooterPressStamp{scope:scope.clone(),press,rect:hit,
                interact_rect:slot,last_frame:frame,session,presentation});
        } else if !mixed && down && down_on && let Some(mut p)=current {
            p.last_frame=frame;d.insert_temp(key,p);
        } else { d.remove::<FooterPressStamp>(key); }
        accepted
    })
}
/// Only the private native drawer Context owns this ticket. It is never added to
/// BigPicture.pointer_hint, bridge input, keyboard input or the launcher's queue.
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
#[derive(Clone, Copy)]
struct NativeGuideTicket { frame: u64, owner: Id, menu: Id, edge: Press }

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn native_guide_queue_key() -> Id { Id::unique("w53-native-guide-footer-ticket") }

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
pub(in crate::bigpicture) fn retire_native_guide_footer(ctx: &egui::Context) {
    let id = native_guide_queue_key();
    ctx.data_mut(|d| d.remove::<NativeGuideTicket>(id));
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn native_footer_owner(bp: &BigPicture, ui: &Ui, host: Option<Id>, p: FooterInputPresentation)
    -> Option<(Id, Id)> {
    if !bp.active || bp.surface != super::super::PictureSurface::Drawer || !bp.is_steam_skin()
        || bp.quick_access.is_some() || bp.chat_input_blocked || bp.recording_drawer_blocked()
        || bp.launch_modal_owns_input() || bp.game_gear_menu.is_some() || bp.library_filter_drawer.is_some()
        || bp.chat_emoticon_picker || footer_cover_owns_input(bp, ui.ctx())
        || !ui.is_visible() || !ui.is_enabled() || !ui.clip_rect().is_positive()
        || ui.input(|i| !i.raw.focused || i.viewport().focused == Some(false) || i.viewport().minimized == Some(true)
            || super::super::input::primary_projection(&i.raw.events, i.pointer.primary_down() && !i.pointer.primary_pressed()).retired.is_some())
        || ui.ctx().current_pass_index() != 0 || ui.ctx().will_discard() { return None; }
    let menu = bp.menu.as_ref()?.native_guide_footer_scope()?;
    Some((host?.with((menu, p.gesture_key(), i18n::language().code())), menu))
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
pub(in crate::bigpicture) fn drain_native_guide_footer(bp: &mut BigPicture, ui: &Ui,
    host: Option<Id>, p: FooterInputPresentation, now: f64, policy: nav_sound::PlaybackPolicy) -> bool {
    let owner = native_footer_owner(bp, ui, host, p);
    let Some(ticket) = take_native_guide_ticket(ui, owner) else { return false };
    bp.menu.as_mut().is_some_and(|m| m.input_native_guide_footer(ticket.menu, ticket.edge, now, policy))
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn take_native_guide_ticket(ui: &Ui, owner: Option<(Id, Id)>) -> Option<NativeGuideTicket> {
    let key = native_guide_queue_key();
    let ticket = ui.ctx().data_mut(|d| {
        let ticket = d.get_temp::<NativeGuideTicket>(key);
        d.remove::<NativeGuideTicket>(key);
        ticket
    })?;
    (ticket.frame.checked_add(1) == Some(ui.ctx().cumulative_frame_nr())
        && owner == Some((ticket.owner, ticket.menu))
        && !ui.input(|i| i.raw.events.iter().any(|e| matches!(e,
            egui::Event::PointerButton { .. } | egui::Event::Touch { .. } | egui::Event::Key { .. } | egui::Event::MouseWheel { .. }
            | egui::Event::WindowFocused(false))))).then_some(ticket)
}

/// Paint against the same bottom edge used by the native menu body; only returned
/// (actually painted) slots get hit targets. Keyboard F2 remains informational.
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
pub(in crate::bigpicture) fn draw_native_guide_footer(bp: &BigPicture, ui: &mut Ui, s: f32,
    screen: Rect, text_factor: f32, host: Option<Id>, p: FooterInputPresentation,
    status: Option<&str>) -> f32 {
    let body = super::main_menu::compute_main_menu_bounds(screen, s, true);
    let bar = Rect::from_min_max(pos2(screen.left(), body.bottom()), screen.max);
    if !bar.is_positive() { return 0.0; }
    let Some(menu) = bp.menu.as_ref() else { return 0.0 };
    let mut hints = Vec::from(menu.running_game_footer_hints());
    if menu.gap6_main_root() {
        hints.push(if p.family == GlyphFamily::Keyboard {
            (Press::QuickAccess, t!("Quick Access").into())
        } else { (Press::Guide, t!("Menu").into()) });
    }
    let prompts: Vec<_> = hints.iter().enumerate().map(|(hint_index,(edge,label))| FooterPrompt {
        glyph: p.glyph(*edge), label, align_left: false, flashed: false, hint_index,
    }).collect();
    let painter = ui.painter().with_clip_rect(bar.intersect(ui.clip_rect()));
    let slots = paint_footer_chrome_with_text(&painter, bar, &prompts, p.family, s, true, false,
        ChromeAppearance::ordinary_launcher_main_menu(), None, text_factor);
    if let Some(status) = status {
        let x = bar.left() + 18.0*s;
        let width = slots.first().map_or(bar.right(), |(_,r)|r.left()) - x - 8.0*s;
        if width > 0.0 {
            paint::line(&painter, pos2(x,bar.center().y), Align2::LEFT_CENTER, status,
                w::font_medium(12.0*s), SpPalette::BLUE_8, width);
        }
    }
    let Some((owner, menu_id)) = native_footer_owner(bp, ui, host, p) else { return bar.height(); };
    let scope = footer_action_scope(bp, ui.ctx());
    let min_target = (44.0*s).max(paint::MIN_HIT_TARGET_PX);
    for (i, &(idx,_)) in slots.iter().enumerate() {
        let (edge, label) = &hints[idx];
        if !matches!(edge, Press::A | Press::B | Press::Guide)
            || *edge == Press::A && (!menu.native_guide_footer_selectable()
                || menu.focus().reader_visible_focus(ui.ctx()).is_none()) { continue; }
        let hit = painted_footer_hit(&slots, i, bar, ui.clip_rect(), min_target);
        if !hit.is_positive() { continue; }
        let id = Id::unique(("native-guide-footer", owner, idx, label));
        let resp = ui.interact(hit, id, Sense::click());
        resp.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, label));
        if footer_fresh_click(ui, &resp, &scope, Some(*edge), hit, p.gesture_key()) {
            let key = native_guide_queue_key();
            let ticket = NativeGuideTicket { frame:ui.ctx().cumulative_frame_nr(), owner, menu:menu_id, edge:*edge };
            ui.ctx().data_mut(|d| if d.get_temp::<NativeGuideTicket>(key).is_none() { d.insert_temp(key,ticket); });
            ui.ctx().request_repaint();
        }
    }
    bar.height()
}

fn painted_footer_hit(slots: &[(usize, Rect)], i: usize, bar: Rect, clip: Rect, min_target: f32) -> Rect {
    let item = slots[i].1;
    let h = item.height().max(min_target).min(bar.height());
    let top = (item.center().y - 0.5*h).max(bar.top()).min(bar.bottom()-h);
    let left = i.checked_sub(1).map_or(bar.left(), |j|(slots[j].1.right()+item.left())*0.5);
    let right = slots.get(i+1).map_or(bar.right(), |(_,r)|(item.right()+r.left())*0.5);
    Rect::from_min_max(pos2(item.left(),top),pos2(item.right(),top+h))
        .intersect(bar).intersect(Rect::from_min_max(pos2(left,bar.top()), pos2(right,bar.bottom())))
        .intersect(clip)
}

fn queue_footer_press(bp:&mut BigPicture, ctx:&egui::Context, scope:&FooterScope, press:Press) {
    if bp.pointer_hint.is_some() || !scope.allows(Some(press))
        || footer_action_scope(bp, ctx) != *scope || footer_cover_owns_input(bp, ctx) || ctx.will_discard()
    {
        return;
    }
    bp.pointer_hint=Some(press);
    ctx.data_mut(|d|d.insert_temp(footer_queue_key(),(scope.clone(),press)));
    ctx.request_repaint();
}
/// Existing app logic runs before the next ROOT UI input consumption. Fence
/// queued synthetic footer edges after account handoff or intervening navigation.
pub(crate) fn sync_footer_session(ctx:&egui::Context,bp:&mut BigPicture,session:(u64,u64,u64)) {
    let previous=footer_session(ctx);
    let queued=ctx.data_mut(|d|{
        d.insert_temp(footer_session_key(),session);
        d.get_temp::<(FooterScope,Press)>(footer_queue_key())
    });
    if let Some((scope,press))=queued {
        let still_queued=bp.pointer_hint==Some(press);
        let stale = previous != Some(session) || footer_action_scope(bp, ctx) != scope
            || !scope.allows(Some(press)) || footer_cover_owns_input(bp, ctx);
        if still_queued && stale { bp.pointer_hint=None; }
        if !still_queued || stale {
            ctx.data_mut(|d|d.remove::<(FooterScope,Press)>(footer_queue_key()));
        }
    }
}

/// Unified reserved `<BasicFooter>` height shared by `mod.rs::frame` (`hint_h`),
/// `chrome::draw_footer_items`, and `home_footer_art_band`.
pub(crate) fn reserved_footer_height(
    bp: &mut BigPicture,
    ui: &Ui,
    screen: Rect,
    scale: f32,
) -> f32 {
    let steam_skin = bp.is_steam_skin();
    let high_contrast = chrome_high_contrast(bp);
    let standard = launcher_footer_view_scale(bp, ui, screen, scale, steam_skin, high_contrast);
    let text_factor = launcher_footer_text_factor(bp, ui.ctx());
    footer_height_with_text(screen, standard.unwrap_or(scale), text_factor, standard.is_some())
}

#[derive(Clone)]
struct DetailBackdrop {
    app_id: model::AppId,
    pass: u64,
    hero_rect: Rect,
    url: String,
}

fn detail_backdrop_id() -> Id {
    Id::unique("steam-game-detail-backdrop")
}

pub(super) fn remember_detail_backdrop(
    ui: &Ui,
    app_id: model::AppId,
    hero_rect: Rect,
    url: Option<String>,
) {
    let pass = ui.ctx().cumulative_pass_nr();
    ui.ctx().data_mut(|data| {
        if let Some(url) = url {
            data.insert_temp(detail_backdrop_id(), DetailBackdrop { app_id, pass, hero_rect, url });
        } else {
            data.remove::<DetailBackdrop>(detail_backdrop_id());
        }
    });
}

/// Reuse the Hero cover transform and sample only the region underneath the header.
fn detail_blur_shape(
    texture: egui::load::SizedTexture,
    hero: Rect,
    bar: Rect,
    opacity: f32,
) -> Option<egui::Shape> {
    let part = hero.intersect(bar);
    if !primitives::rect_is_finite(hero) || !primitives::rect_is_finite(bar)
        || !part.is_positive() || !opacity.is_finite() || opacity <= 0.001
        || !texture.size.x.is_finite() || !texture.size.y.is_finite()
        || texture.size.x <= 0.0 || texture.size.y <= 0.0
    {
        return None;
    }
    let scale = (hero.width() / texture.size.x).max(hero.height() / texture.size.y);
    let cover = Rect::from_center_size(hero.center(), texture.size * scale);
    let uv = |p: Pos2| pos2(
        (p.x - cover.left()) / cover.width(),
        (p.y - cover.top()) / cover.height(),
    );
    Some(egui::Shape::image(
        texture.id,
        part,
        Rect::from_min_max(uv(part.min), uv(part.max)),
        Color32::WHITE.gamma_multiply(opacity.clamp(0.0, 1.0)),
    ))
}

fn paint_detail_blur(ui: &Ui, bar: Rect, app_id: model::AppId, opacity: f32) {
    let data = ui.ctx().data(|d| d.get_temp::<DetailBackdrop>(detail_backdrop_id()));
    let Some(data) = data.filter(|d| d.app_id == app_id && d.pass == ui.ctx().cumulative_pass_nr())
    else {
        return;
    };
    if !data.hero_rect.intersect(bar).is_positive() || opacity <= 0.001 {
        return;
    }
    let px = (data.hero_rect.size() * ui.ctx().pixels_per_point() * 0.5).max(vec2(16.0, 16.0));
    let mut uri = w::sized_url(&data.url, px, false);
    if uri == data.url {
        // The sized decoder cannot blur local artwork; keep the normal scrim.
        return;
    }
    uri.push_str(w::BLUR_SUFFIX);
    if let Ok(egui::load::TexturePoll::Ready { texture }) = ui.ctx().try_load_texture(
        &uri,
        egui::TextureOptions::LINEAR,
        egui::load::SizeHint::default(),
    ) && let Some(shape) = detail_blur_shape(texture, data.hero_rect, bar, opacity) {
        ui.painter().add(shape);
    }
}

fn is_cancel_download_page(page: &Page) -> bool {
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    {
        matches!(page, Page::CancelDownload(..))
    }
    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
    {
        let _ = page;
        false
    }
}

#[cfg(any(test, target_os = "linux"))]
pub(in crate::bigpicture) fn steam_media_footer_prompts_inner(
    drawer_open: bool,
    modal_open: bool,
    actions: screens::SteamMediaFooterActions,
    change_game: bool,
    back_label: &str,
) -> Vec<(Press, String)> {
    use screens::SteamMediaOverlay as Overlay;
    let mut hints: Vec<(Press, String)> = Vec::with_capacity(6);
    if !drawer_open && !modal_open {
        hints.push((Press::Guide, t!("Menu").into()));
        if actions.select_game {
            hints.push((Press::X, if change_game {
                i18n::steam_loc_or("#MediaManager_AppFilterChange_Footer", "Change Game")
            } else { Overlay::SelectGame.footer_label() }));
        }
        if actions.filter {
            hints.push((Press::Y, Overlay::Filter.footer_label()));
        }
        if actions.options {
            hints.push((Press::Start, Overlay::Options.footer_label()));
        }
    }
    hints.push((Press::A, t!("Select").into()));
    let b_label = if !drawer_open && !modal_open {
        i18n::steam_loc_or("#ActionButtonLabelBack", back_label)
    } else {
        back_label.into()
    };
    hints.push((Press::B, b_label));
    // Keep Quick Access for non-gallery surfaces, not as a replacement for
    // the intentionally absent Options affordance on a cloud card.
    if !drawer_open && !modal_open && actions == screens::SteamMediaFooterActions::default() {
        hints.push((Press::QuickAccess, t!("Quick Access").into()));
    }
    hints
}

/// Build the pure contextual SteamOS footer prompt list for M3/M2 screens (testable headlessly).
fn steam_page_footer_prompts(
    page: &Page,
    drawer_open: bool,
    modal_open: bool,
    shortcut_picker_open: bool,
    (x_hint, y_hint): (Option<String>, Option<String>),
    back_label: &str,
    home: Option<HomeFooter>,
) -> Vec<(Press, String)> {
    if !drawer_open && !modal_open && matches!(page, Page::Tab(Tab::Home))
        && let Some(home) = home
    {
        let mut hints = vec![(Press::Guide, t!("Menu").into())];
        match home {
            HomeFooter::Carousel { options } | HomeFooter::CarouselWithoutSelect { options } => {
                if options {
                    hints.push((Press::Start, i18n::steam_loc_or("#ActionButtonLabelContextMenu", t!("Options"))));
                }
                if matches!(home, HomeFooter::Carousel { .. }) {
                    hints.push((Press::A, t!("Select").into()));
                }
                hints.push((Press::B, i18n::steam_loc_or("#ActionButtonLabelBack", back_label)));
            }
            HomeFooter::LowerTabs | HomeFooter::LowerTabsWithoutSelect => {
                // Separate hit rects for each shoulder, a single label for the pair.
                hints.push((Press::Lb, String::new()));
                hints.push((Press::Rb, t!("Switch tabs|home").into()));
                if matches!(home, HomeFooter::LowerTabs) {
                    hints.push((Press::A, t!("Select").into()));
                }
                hints.push((Press::B, t!("Back to top").into()));
            }
        }
        return hints;
    }
    let mut hints: Vec<(Press, String)> = Vec::with_capacity(7);
    let is_properties = matches!(page, Page::GameManage(_));
    let show_system_left =
        !drawer_open && !modal_open && !is_properties;
    if show_system_left {
        hints.push((Press::Guide, t!("Menu").into()));
    }

    if !drawer_open && !modal_open && !is_properties {
        match page {
            Page::Tab(Tab::Library) => {
                if shortcut_picker_open {
                    if let Some(y) = y_hint {
                        hints.push((Press::Y, y));
                    }
                } else {
                    hints.push((Press::X, i18n::steam_loc_or("#Library_FilteredBy_None", t!("Filters"))));
                    hints.push((Press::Y, i18n::steam_loc_or("#Library_SortCollectionBy", t!("Sort by"))));
                    hints.push((Press::Start, i18n::steam_loc_or("#ActionButtonLabelContextMenu", t!("Options"))));
                }
            }
            Page::Tab(Tab::Downloads) if x_hint.is_none() => {
                if let Some(label) = y_hint { hints.push((Press::Y, label)); }
                hints.push((Press::Start, i18n::steam_loc_or("#ActionButtonLabelContextMenu", t!("Options"))));
            }
            Page::Game(_) => {
                hints.push((
                    Press::Start,
                    i18n::steam_loc_or("#ActionButtonLabelContextMenu", t!("Options")),
                ));
            }
            Page::Tab(Tab::Home) => {
                hints.push((Press::Start, t!("Options").into()));
                if let Some(x) = x_hint {
                    hints.push((Press::X, x));
                }
                if let Some(y) = y_hint {
                    hints.push((Press::Y, y));
                }
            }
            _ => {
                if let Some(x) = x_hint {
                    hints.push((Press::X, x));
                }
                if let Some(y) = y_hint {
                    hints.push((Press::Y, y));
                }
            }
        }
    }

    let list_footer = !drawer_open && !modal_open
        && (matches!(page, Page::Tab(Tab::Downloads) | Page::Search | Page::Game(_))
            || (matches!(page, Page::Tab(Tab::Library)) && !shortcut_picker_open));
    hints.push((Press::A, t!("Select").into()));
    hints.push((Press::B, if list_footer {
        i18n::steam_loc_or("#ActionButtonLabelBack", back_label)
    } else { back_label.into() }));

    if !list_footer && !drawer_open && !modal_open && !matches!(page, Page::Settings) && !is_properties {
        hints.push((Press::QuickAccess, t!("Quick Access").into()));
    }
    hints
}

#[cfg(test)]
#[test]
fn m57v_library_sort_action_caption_is_localized_complete_and_owned() {
    let ctx = egui::Context::default();
    install_chrome_footer_test_fonts(&ctx);
    let mut textures = crate::test_textures::FrameTextures::default();
    let page = Page::Tab(Tab::Library);
    let presentation = FooterInputPresentation::capture(true, true, || {
        (Some(GlyphFamily::SteamDeck), false)
    });
    // The stock Simplified Chinese string ends with a fullwidth colon. It is the whole action
    // caption; the selected value belongs to the sort popup, not this legend.
    // Change locale and cover/uncover the parent across successive passes.
    for (lang, expected, text_factor, covered) in [
        (i18n::Lang::SimplifiedChinese, "排序方式：", 1.0, false),
        (i18n::Lang::SimplifiedChinese, "排序方式：", 1.5, false),
        (i18n::Lang::SimplifiedChinese, "排序方式：", 1.5, true),
        (i18n::Lang::English, "SORT BY", 1.5, false),
        (i18n::Lang::French, "TRIER PAR", 1.5, false),
        (i18n::Lang::Russian, "СОРТИРОВКА", 1.5, false),
        (i18n::Lang::Spanish, "ORDENAR POR", 1.5, false),
        (i18n::Lang::SimplifiedChinese, "排序方式：", 1.5, false),
    ] {
        crate::builtin::with_language(lang, || {
            let hints = steam_page_footer_prompts(
                &page, covered, false, false, (None, None), "Back", None,
            );
            let y = hints.iter().position(|(press, _)| *press == Press::Y);
            let prompts = hints.iter().enumerate().map(|(index, (press, label))| FooterPrompt {
                glyph: presentation.glyph(*press),
                label: label.as_str(),
                align_left: *press == Press::Guide,
                flashed: false,
                hint_index: index,
            }).collect::<Vec<_>>();
            for (size, dpr) in [(vec2(1920.0, 1080.0), 1.0), (vec2(1353.5, 761.0), 1.42)] {
                let full = Rect::from_min_size(Pos2::ZERO, size);
                let mut input = egui::RawInput { screen_rect: Some(full), ..Default::default() };
                input.viewports.get_mut(&egui::ViewportId::ROOT).unwrap()
                    .native_pixels_per_point = Some(dpr);
                let mut hits = Vec::new();
                let mut out = ctx.run_ui(input, |ui| {
                    let scale = steam_launcher_css_scale(full, 1.5, ui.ctx().pixels_per_point());
                    let bar = launcher_footer_rect(full, footer_height_with_text(full, scale, text_factor, true));
                    let painter = ui.painter().with_clip_rect(bar);
                    hits = paint_footer_chrome_with_text(&painter, bar, &prompts, presentation.family,
                        scale, covered, false, Some(PageChrome::Library), None, text_factor);
                });
                textures.finish(&mut out);
                assert!((out.pixels_per_point - dpr).abs() <= 0.01);
                let labels = out.shapes.iter().filter_map(|clipped| match &clipped.shape {
                    egui::Shape::Text(text) if text.galley.job.text == expected => Some((text, clipped.clip_rect)),
                    _ => None,
                }).collect::<Vec<_>>();
                if covered {
                    assert!(y.is_none(), "covered library advertised the underlying Y");
                    assert!(labels.is_empty(), "covered library painted the underlying Y");
                } else {
                    let index = y.expect("uncovered grid must advertise Y");
                    assert_eq!(hints[index].1.to_uppercase(), expected);
                    let [(text, clip)] = labels.as_slice() else { panic!("expected one painted {expected} label") };
                    assert!(!text.galley.elided, "ellipsis replaced part of {expected}");
                    let ink = text.galley.mesh_bounds.translate(text.pos.to_vec2());
                    assert!(ink.is_positive() && clip.expand(0.01).contains_rect(ink),
                        "clipped {expected}: {ink:?} outside {clip:?}");
                    assert!(hits.iter().any(|(i, r)| *i == index && r.contains_rect(ink)),
                        "Y must own the whole caption and retained footer hit");
                }
            }
        });
    }
}

/// Replace only with the live action supplied by the Downloads renderer.
/// Hides `Y 更改设备` (`#Downloads_ChangeDevice`) whenever `remote_clients == 0` (`sp.js:14067820`).
fn downloads_focused_footer(hints: &mut Vec<(Press, String)>, focused: screens::DownloadFooter) {
    hints.retain(|(p, _)| match p {
        Press::Start => focused.options && !focused.menu,
        Press::Y => !focused.menu && screens::re5_download_remote_management(focused.remote_clients),
        _ => true,
    });
    if let Some(primary) = focused.primary && !focused.menu
        && let Some((_, label)) = hints.iter_mut().find(|(press, _)| *press == Press::A)
    {
        *label = primary;
    }
}

fn launcher_detail_interface_contrast(
    page: &Page,
    steam_skin: bool,
    covered: bool,
    interface: impl FnOnce() -> bool,
) -> Option<bool> {
    (steam_skin && !covered && matches!(page, Page::Game(_) | Page::GameManage(_)))
        .then(interface)
}

/// Detail and its chrome must agree on the live interface setting, not the
/// FPS-counter ink preference. Covered routes return `None`.
pub(super) fn launcher_detail_high_contrast(
    bp: &mut BigPicture, ui: &Ui, steam_skin: bool,
) -> Option<bool> {
    let page = bp.page();
    let covered = bp.in_game() || active_overlay_kind(bp, ui, &page) != SteamOverlayKind::None;
    launcher_detail_interface_contrast(&page, steam_skin && bp.is_steam_skin(), covered, || {
        bp.settings.ensure_accessibility_loaded().high_contrast
    })
}

pub(super) fn home_footer_art_band(bp: &mut BigPicture, ui: &Ui, scale: f32) -> Option<Rect> {
    if !ui.is_enabled()
        || ui.painter().opacity() < 0.999
        || !bp.is_steam_skin()
        || bp.in_game()
    {
        return None;
    }
    let high_contrast = chrome_high_contrast(bp);
    let page = bp.page();
    let group = resolve_header_group(bp, ui, &page, false);
    if high_contrast
        || group != (SteamHeaderGroup::ScrollFade { left: SteamHeaderLeftSlot::HomeIcon })
    {
        return None;
    }
    let screen = ui.ctx().content_rect();
    let h = reserved_footer_height(bp, ui, screen, scale);
    if !screen.is_finite() || h <= 0.0 {
        return None;
    }
    Some(Rect::from_min_max(pos2(screen.left(), screen.bottom() - h), screen.max))
}

fn standard_launcher_chrome_scale(
    bp: &mut BigPicture,
    ui: &Ui,
    screen: Rect,
    scale: f32,
    steam_skin: bool,
    high_contrast: bool,
) -> Option<f32> {
    if !steam_skin || high_contrast || bp.in_game() || ui.ctx().viewport_id() != egui::ViewportId::ROOT {
        return None;
    }
    if let Some(root) = root_launcher_geometry(ui.ctx()) {
        return Some(root.scale);
    }
    // No same-pass committed root witness: keep the previous fallback, not
    // an invented Auto or manual geometry for an unavailable preference.
    (bp.settings.ensure_accessibility_loaded().ui_text_scale_pct == 100)
        .then(|| steam_launcher_css_scale(screen, scale, ui.ctx().pixels_per_point()))
}

fn overlay_shows_menu_prompt(bp: &BigPicture, group: SteamHeaderGroup, high_contrast: bool) -> bool {
    if high_contrast || bp.in_game() {
        return false;
    }
    match group {
        SteamHeaderGroup::OverlaySuppressed {
            backdrop: SteamOverlayBackdrop::LeftMenuScrim | SteamOverlayBackdrop::QamPassThrough,
        } => true,
        SteamHeaderGroup::OverlaySuppressed {
            backdrop: SteamOverlayBackdrop::ModalPassThrough,
        } => {
            bp.shortcut_picker.is_some()
                && !bp.cloud_conflict.is_open()
                && !bp.activate_product.is_open()
                && !bp.pin_modal_open()
                && !bp.is_lock_screen_active()
                && bp.game_gear_menu.is_none()
                && bp.library_filter_drawer.is_none()
                && !bp.osk_open()
                && !bp.launch_dialog
                && !bp.guide_chord_sheet
                && !super::super::settings::settings_dropdown_visible(bp)
        }
        _ => false,
    }
}

// Undo only the disabled-painter factor after focus registration. The
// original UI remains disabled, and any transition fade is still applied.
fn restore_covered_status_ink(ui: &mut Ui) {
    let disabled = ui.visuals().disabled_alpha();
    if !ui.is_enabled() && disabled.is_finite() && disabled > 0.0 {
        ui.set_opacity((ui.opacity() / disabled).clamp(0.0, 1.0));
    }
}

#[cfg(test)]
#[test]
fn launcher_qam_status_ink_restores_only_disabled_factor() {
    let ctx = egui::Context::default();
    let mut textures = crate::test_textures::FrameTextures::default();
    let mut f = ctx.run_ui(Default::default(), |ui| {
        let mut child = ui.new_child(egui::UiBuilder::new());
        child.multiply_opacity(0.6);
        child.disable();
        assert!(!child.is_enabled());
        restore_covered_status_ink(&mut child);
        assert!((child.opacity() - 0.6).abs() < 0.001);
        assert!(!child.is_enabled());
    });
    textures.finish(&mut f);
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn measured_wifi_strength(signal: Option<u8>, known_disconnected: bool) -> Option<u8> {
    if known_disconnected {
        Some(0)
    } else {
        // A zero/stale reading with unknown radio state is not a disconnect.
        signal.filter(|pct| *pct > 0).map(|pct| u16::from(pct).div_ceil(25).min(4) as u8)
    }
}

fn observed_download_fraction(completed: u64, total: u64) -> Option<(f32, u8)> {
    // Even a fully received byte axis does not prove the app is ready.
    super::super::screens::measured_transfer_progress(completed, total)
        .filter(|&(_, percent)| percent < 100)
}

fn header_download(f: &mut Frame<'_>) -> Option<crate::builtin::downloads::CapsuleTransfer> {
    let app = &mut *f.app;
    let env = extensions::Env {
        state: &app.state, local: &app.local, theme: &app.prefs.theme,
        zoom: app.prefs.zoom, client: &app.client, actions: &mut *f.actions,
    };
    app.registry.with_ext::<crate::builtin::downloads::Downloads, _>("downloads", env, |dl, ctx| {
        dl.header_capsule(ctx.state)
    }).flatten()
}

pub(crate) fn menu_download_phase(f: &mut Frame<'_>) -> Option<&'static str> {
    if f.app.demo || f.app.exiting { return None; }
    menu_capsule_label(header_download(f).map(|d| d.phase))
}

fn menu_capsule_label(phase: Option<CapsulePhase>) -> Option<&'static str> {
    match phase? {
        CapsulePhase::Unknown | CapsulePhase::Paused | CapsulePhase::Failed => None,
        current => Some(capsule_status(current)),
    }
}

#[test]
fn w53_menu_download_explanation_is_passive_and_has_no_stale_phase() {
    use CapsulePhase::*;
    for current in [Network, Offline, Disk, Preparing, Checking, Finishing, Network] {
        assert_eq!(menu_capsule_label(Some(current)), Some(capsule_status(current)));
    }
    for retired in [None, Some(Unknown), Some(Paused), Some(Failed)] {
        assert_eq!(menu_capsule_label(retired), None);
    }
}

fn capsule_status(phase: CapsulePhase) -> &'static str {
    match phase {
        CapsulePhase::Preparing => t!("Preparing…"),
        CapsulePhase::Network => t!("Downloading"),
        CapsulePhase::Disk => t!("Writing to disk"),
        CapsulePhase::Checking => t!("Checking existing files…"),
        CapsulePhase::Finishing => t!("Finishing…"),
        CapsulePhase::Unknown => t!("Unknown"),
        CapsulePhase::Paused => t!("Paused"),
        CapsulePhase::Failed => t!("Failed"),
        CapsulePhase::Offline => t!("Offline"),
    }
}

fn capsule_rate_detail(phase: CapsulePhase, rate: Option<&str>) -> Option<String> {
    if phase != CapsulePhase::Network { return None; }
    rate.filter(|rate| !rate.is_empty()).map(|rate| {
        let network = t!("network {rate}", rate = rate);
        format!("{} · {network}", capsule_status(phase))
    })
}

// Only the measured active byte axis can supply a fraction. Preserve a
// genuine zero and never reuse a stale or finished phase's byte counters.
fn capsule_measured_progress(phase: CapsulePhase, amount: Option<(u64, u64)>) -> Option<(f32, String)> {
    if !matches!(phase, CapsulePhase::Network | CapsulePhase::Disk) { return None; }
    amount.and_then(|(done, total)| observed_download_fraction(done, total))
        .map(|(fraction, percent)| (fraction, format!("{percent}%")))
}

fn capsule_link_label(phase: CapsulePhase, rate_detail: Option<&str>, percent: Option<&str>) -> String {
    let detail = rate_detail.unwrap_or_else(|| capsule_status(phase));
    let mut label = format!("{} · {detail}", t!("Downloads"));
    if matches!(phase, CapsulePhase::Network | CapsulePhase::Disk) && let Some(percent) = percent {
        label.push_str(" · ");
        label.push_str(percent);
    }
    label
}

/// Publish the existing link's semantics from the *final* same-frame paint.
/// A button registered before navigation/overlay/reflow is not a witness for
/// the destination. WidgetInfo and the QA focus label share the same measure.
fn expose_download_header_link(
    ui: &Ui, layout: &TopBarLayout, screen: Rect, registered: Rect,
    response: &egui::Response, phase: CapsulePhase, rate_detail: Option<&str>,
    painted: Option<HeaderDownload<'_>>, still_current: bool,
) -> bool {
    if !still_current || !ui.is_enabled() || !ui.is_visible() || !response.enabled()
        || ui.ctx().will_discard()
        || layout.download_rect.and_then(|rect| visible_header_target(rect, layout.bar_rect,
            layout.bar_rect.intersect(ui.clip_rect()).intersect(screen))) != Some(registered)
    {
        return false;
    }
    let Some(HeaderDownload::Task { phase: painted_phase, progress }) = painted else { return false; };
    if painted_phase != phase { return false; }
    let percent = progress.filter(|(fraction, label)|
        fraction.is_finite() && (0.0..=1.0).contains(fraction) && !label.is_empty())
        .map(|(_, label)| label);
    let accessible = capsule_link_label(phase, rate_detail, percent);
    response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, accessible.clone()));
    // The existing QA privacy guard rejects slash-bearing strings (including
    // a legitimate bytes/s rate) and long digit runs. Keep the scoped static
    // phase + exact percentage as the same-ID fallback; the later full label
    // replaces it on lookup only if that guard accepts it. Do not relax it.
    if rate_detail.is_some() {
        let fallback = capsule_link_label(phase, None, percent);
        super::super::qa_state::record_focus_label(top_download_id(), registered, &fallback);
    }
    super::super::qa_state::record_focus_label(top_download_id(), registered, &accessible);
    true
}

/// An inspected capsule may show a rate outside the measured header rail.
/// This is passive paint, not an Area, response, focus item or second link.
/// Its geometry cannot increase the capsule width or steal a pointer.
fn paint_capsule_rate_detail(ctx: &egui::Context, screen: Rect, anchor: Rect,
    bar: Rect, host_scale: f32, text: &str) -> Option<Rect> {
    if !screen.is_finite() || !screen.is_positive() || !anchor.is_positive()
        || !anchor.is_finite() || !bar.is_finite() || text.is_empty() { return None; }
    let s = primitives::sanitize_scale(host_scale);
    let margin = 6.0 * s;
    let pad = 9.0 * s;
    let room = (screen.width() - 2.0 * margin).min(320.0 * s);
    if room <= 2.0 * pad { return None; }
    let painter = ctx.layer_painter(egui::LayerId::new(egui::Order::Tooltip,
        top_download_id().with("rate-disclosure"))).with_clip_rect(screen);
    let ink = SpPalette::HIGH_EMPHASIS;
    let galley = painter.layout(text.to_owned(), w::font(14.0 * s), ink, room - 2.0 * pad);
    let size = galley.size() + vec2(2.0 * pad, 2.0 * pad);
    let min_x = screen.left() + margin;
    let max_x = screen.right() - margin - size.x;
    let y = bar.bottom().max(anchor.bottom()) + margin;
    if max_x < min_x || y + size.y > screen.bottom() - margin { return None; }
    let rect = Rect::from_min_size(pos2((anchor.center().x - size.x * 0.5).clamp(min_x, max_x), y), size);
    painter.rect_filled(rect, paint::radius(4.0 * s), Color32::from_rgb(35, 38, 46));
    painter.galley(rect.min + vec2(pad, pad), galley, ink);
    Some(rect)
}

#[derive(Clone, Default)]
struct DownloadLinkGate {
    frame: Option<u64>,
    previous: Option<CapsuleWorker>,
    shown: Option<CapsuleWorker>,
    pointer: Option<CapsuleWorker>,
}

impl DownloadLinkGate {
    fn show(&mut self, frame: u64, target: Option<CapsuleWorker>) {
        if self.frame != Some(frame) {
            self.previous = self.frame.filter(|old| old.saturating_add(1) == frame)
                .and(self.shown);
            self.frame = Some(frame);
        }
        if self.shown != target || target.is_none() {
            self.pointer = None;
        }
        self.shown = target;
    }

    fn observe_primary(&mut self, worker: Option<CapsuleWorker>, contacts: &HeaderStatusGate,
        primary: &HeaderPrimary) {
        let action = HeaderStatusAction::Download;
        if primary.mixed || !contacts.stable(action) || contacts.pointer != Some(action) {
            self.pointer = None;
        } else if primary.pressed.is_some() {
            self.pointer = worker;
        }
    }

    fn accepts(&self, worker: CapsuleWorker, pointer_click: bool) -> bool {
        self.previous == Some(worker) && self.shown == Some(worker)
            && (!pointer_click || self.pointer == Some(worker))
    }
}

fn download_worker_hero(worker: CapsuleWorker) -> Id {
    // Existing native Downloads TopSection ID, including the worker token.
    Id::unique(("bp-re5-dl-hero", worker.owner, worker.app, Some((worker.app, worker.job))))
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum HeaderStatusAction {
    Settings, Download, Bell, Voice, Avatar, Wifi, Battery, Connection, Search,
}

impl HeaderStatusAction {
    const ALL: [Self; 9] = [
        Self::Settings, Self::Download, Self::Bell, Self::Voice,
        Self::Avatar, Self::Wifi, Self::Battery, Self::Connection, Self::Search,
    ];

    fn id(self) -> Id {
        match self {
            Self::Settings => top_settings_id(),
            Self::Download => top_download_id(),
            Self::Bell => top_bell_id(),
            Self::Voice => top_voice_id(),
            Self::Avatar => top_avatar_id(),
            Self::Wifi => HomeStatusLink::Wifi.id(),
            Self::Battery => HomeStatusLink::Battery.id(),
            Self::Connection => Id::unique("bp-steam-connection-settings"),
            Self::Search => top_search_id(),
        }
    }
}

type HeaderStatusRects = [Option<Rect>; HeaderStatusAction::ALL.len()];

/// The same voice slot can represent a different authenticated call (even to
/// the same peer), or the incoming-call list. Phase/mute do not change its target.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum HeaderVoiceTarget {
    Call(model::voice::VoiceCallScope),
    Incoming(model::voice::VoiceSessionScope),
}

impl HeaderVoiceTarget {
    fn from_projection(voice: super::VoiceProjection) -> Option<Self> {
        match (voice.call, voice.incoming) {
            (Some(super::VoiceNoticeKey::Call(scope, ..)), _) => Some(Self::Call(scope)),
            (_, Some(super::VoiceNoticeKey::Incoming(scope))) => Some(Self::Incoming(scope)),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Default)]
struct HeaderStatusIdentity {
    avatar: Option<(model::SteamId, u64)>,
    connection: Option<(SteamConnectionStatus, u64)>,
    voice: Option<HeaderVoiceTarget>,
    download: Option<CapsuleWorker>,
    bell: Option<(model::SteamId, u64)>,
}

#[derive(Clone, Copy)]
struct HeaderTouchContact {
    device: egui::TouchDeviceId,
    id: egui::TouchId,
    origin: Pos2,
    at: Pos2,
    since: f64,
    projected: bool,
}

#[derive(Default)]
struct HeaderPrimary {
    pressed: Option<Pos2>,
    released: Option<Pos2>,
    at: Option<Pos2>,
    down: bool,
    mixed: bool,
    touch: Option<HeaderTouchContact>,
    direct_touch_release: bool,
}

fn header_primary(ui: &Ui, held_touch: Option<HeaderTouchContact>, mouse_owned: bool) -> HeaderPrimary {
    use egui::{Event, PointerButton, TouchPhase};
    let from_global = ui.ctx().layer_transform_from_global(ui.layer_id());
    let local = |pos: Pos2| from_global.map_or(pos, |t| t * pos);
    ui.input(|i| {
        let reject = || HeaderPrimary { mixed: true, ..Default::default() };
        if !i.raw.focused || i.viewport().focused == Some(false) || i.viewport().minimized == Some(true) {
            return reject();
        }
        let mut mouse_press = None;
        let mut mouse_release = None;
        let mut gone = false;
        let mut touch = held_touch;
        let mut touch_press = None;
        let mut touch_release = None;
        let mut saw_touch = held_touch.is_some();
        for event in &i.raw.events {
            match *event {
                Event::WindowFocused(false)
                | Event::Key { key: egui::Key::Escape, pressed: true, .. } => return reject(),
                Event::PointerGone => gone = true,
                Event::PointerButton { button: PointerButton::Primary, pressed, pos, .. } => {
                    if pressed {
                        if mouse_release.is_some() || mouse_press.replace(pos).is_some() { return reject(); }
                    } else if mouse_release.replace(pos).is_some() {
                        return reject();
                    }
                }
                Event::Touch { device_id, id, phase, pos, .. } => {
                    saw_touch = true;
                    if touch_release.is_some() { return reject(); }
                    match phase {
                        TouchPhase::Start if touch.is_none() && touch_press.is_none() && !mouse_owned => {
                            touch_press = Some(pos);
                            touch = Some(HeaderTouchContact {
                                device: device_id, id, origin: pos, at: pos, since: i.time, projected: false,
                            });
                        }
                        TouchPhase::Move | TouchPhase::End if touch.is_some_and(|active| {
                            active.device == device_id && active.id == id
                                && pos.distance_sq(active.origin) <= 36.0
                                && (0.0..=0.6).contains(&(i.time - active.since))
                        }) => {
                            if phase == TouchPhase::End {
                                touch_release = Some(pos);
                            } else if let Some(active) = &mut touch {
                                active.at = pos;
                            }
                        }
                        _ => return reject(), // Cancel, extra finger, or changed/dragged contact.
                    }
                }
                _ => {}
            }
        }
        if saw_touch {
            // Winit may mirror native touch as a primary mouse edge. Pair
            // only identical edges; a separate mouse edge must not arm or
            // release either a native contact or the Download worker.
            if mouse_press.is_some() && mouse_press != touch_press
                || mouse_release.is_some() && mouse_release != touch_release
                || touch_press.is_some() && i.pointer.primary_down() && mouse_press.is_none()
                || gone && touch_release.is_none()
            {
                return reject();
            }
            let Some(mut active) = touch else { return reject(); };
            if touch_press.is_some() { active.projected = mouse_press.is_some(); }
            if let Some(pos) = touch_release {
                if active.projected != mouse_release.is_some() { return reject(); }
                return HeaderPrimary {
                    pressed: touch_press.map(local), released: Some(local(pos)), at: Some(local(pos)),
                    direct_touch_release: !active.projected, ..Default::default()
                };
            }
            return HeaderPrimary {
                pressed: touch_press.map(local), at: Some(local(active.at)), down: true, touch: Some(active),
                ..Default::default()
            };
        }
        if gone && mouse_release.is_none() { return reject(); }
        let pressed = mouse_press.or_else(|| {
            i.pointer.primary_pressed().then(|| i.pointer.press_origin()).flatten()
        });
        HeaderPrimary {
            pressed: pressed.map(local), released: mouse_release.map(local),
            at: mouse_release.or_else(|| i.pointer.interact_pos()).map(local),
            down: i.pointer.primary_down(), ..Default::default()
        }
    })
}

/// Header navigation uses the last frame's focus geometry. A press must not
/// activate a reflowed cell, or survive a clip/cover, account or visit change.
#[derive(Clone, Default)]
struct HeaderStatusGate {
    frame: Option<u64>,
    scope: Option<(u64, u64, u64)>,
    previous: HeaderStatusRects,
    shown: HeaderStatusRects,
    pointer: Option<HeaderStatusAction>,
    touch: Option<HeaderTouchContact>,
    direct_touch_release: Option<Pos2>,
    identity: HeaderStatusIdentity,
}

impl HeaderStatusGate {
    #[cfg(test)]
    fn show(&mut self, frame: u64, scope: (u64, u64, u64), cells: HeaderStatusRects, pressed_at: Option<Pos2>) {
        self.show_with_connection(frame,scope,cells,pressed_at,None);
    }

    #[cfg(test)]
    fn show_with_connection(
        &mut self, frame: u64, scope: (u64, u64, u64), cells: HeaderStatusRects,
        pressed_at: Option<Pos2>, connection: Option<(SteamConnectionStatus, u64)>,
    ) -> bool {
        self.show_with_identity(frame, scope, cells, pressed_at, HeaderStatusIdentity {
            connection, ..Default::default()
        }).0
    }

    fn retire(&mut self, action: HeaderStatusAction) {
        self.shown[action as usize] = None;
        self.previous[action as usize] = None;
        if self.pointer == Some(action) {
            self.pointer = None;
        }
    }

    fn show_with_identity(
        &mut self, frame: u64, scope: (u64, u64, u64), cells: HeaderStatusRects,
        pressed_at: Option<Pos2>, identity: HeaderStatusIdentity,
    ) -> (bool, bool) {
        let scope_changed = self.scope != Some(scope);
        let connection_changed = scope_changed || self.identity.connection != identity.connection;
        // A page visit retires old input, but Back may restore the opener when
        // the actual voice target is unchanged (including across a cover).
        let voice_changed = self.identity.voice != identity.voice;
        if scope_changed {
            *self = Self { scope: Some(scope), ..Self::default() };
        }
        if connection_changed {
            self.retire(HeaderStatusAction::Connection);
        }
        if voice_changed {
            self.retire(HeaderStatusAction::Voice);
        }
        if self.identity.avatar != identity.avatar {
            self.retire(HeaderStatusAction::Avatar);
        }
        if self.identity.download != identity.download {
            self.retire(HeaderStatusAction::Download);
        }
        if self.identity.bell != identity.bell {
            self.retire(HeaderStatusAction::Bell);
        }
        self.identity = identity;
        let new_frame = self.frame != Some(frame);
        if new_frame {
            self.previous = if self.frame.is_some_and(|old| old.saturating_add(1) == frame) {
                self.shown
            } else {
                [None; HeaderStatusAction::ALL.len()]
            };
            self.frame = Some(frame);
        }
        if self.pointer.is_some_and(|action| self.visible(action) != cells[action as usize]) {
            self.pointer = None;
        }
        self.shown = cells;
        // A later paint pass may see the same down; never re-arm it after
        // a cell moved during this frame.
        if let Some(pos) = pressed_at.filter(|_| new_frame) {
            let mut at = HeaderStatusAction::ALL.into_iter()
                .filter(|&action| self.stable(action) && self.visible(action).is_some_and(|r| r.contains(pos)));
            self.pointer = at.next().filter(|_| at.next().is_none());
        }
        (connection_changed, voice_changed)
    }

    fn primary_for_frame(&self, ui: &Ui) -> HeaderPrimary {
        if ui.ctx().current_pass_index() != 0 {
            return HeaderPrimary { mixed: true, ..Default::default() };
        }
        let frame = ui.ctx().cumulative_frame_nr();
        let consecutive = self.frame.is_some_and(|old| old.saturating_add(1) == frame);
        let held = if consecutive { self.touch } else { None };
        header_primary(ui, held, consecutive && held.is_none() && self.pointer.is_some())
    }

    fn observe_primary(&mut self, ui: &Ui, primary: &HeaderPrimary) {
        self.direct_touch_release = None;
        if primary.mixed || ui.ctx().will_discard() {
            self.pointer = None;
        }
        if primary.touch.is_some() || primary.direct_touch_release {
            // Pure touch does not create an egui pointer. Still bind its down
            // to the same enabled widget and layer on the preceding pass.
            if let (Some(action), Some(pos)) = (self.pointer, primary.pressed) {
                let visible = self.visible(action);
                let same = ui.ctx().viewport(|v| v.prev_pass.widgets.get(action.id())
                    .is_some_and(|w| w.enabled && w.layer_id == ui.layer_id()
                        && Some(w.interact_rect) == visible && w.interact_rect.contains(pos)));
                if !same || !header_touch_layer(ui, pos) { self.pointer = None; }
            }
        }
        if primary.direct_touch_release && ui.ctx().current_pass_index() == 0 {
            self.direct_touch_release = primary.released.filter(|&pos| header_touch_layer(ui, pos));
        }
        self.touch = primary.touch.filter(|_| self.pointer.is_some());
    }

    fn direct_touch_click(&self, action: HeaderStatusAction) -> bool {
        self.direct_touch_release.is_some() && self.accepts(action, true, self.direct_touch_release)
    }

    fn visible(&self, action: HeaderStatusAction) -> Option<Rect> {
        self.shown[action as usize]
    }

    fn stable(&self, action: HeaderStatusAction) -> bool {
        self.visible(action).is_some() && self.previous[action as usize] == self.visible(action)
    }

    fn accepts(&self, action: HeaderStatusAction, pointer_click: bool, pointer_at: Option<Pos2>) -> bool {
        self.stable(action)
            && (!pointer_click || (self.pointer == Some(action)
                && self.visible(action).is_some_and(|r| pointer_at.is_some_and(|p| r.contains(p)))))
    }

    fn activates(&self, action: HeaderStatusAction, hit: &super::super::focus::Hit,
        pointer_at: Option<Pos2>,
    ) -> bool {
        hit.activated && self.accepts(action, hit.response.as_ref().is_some_and(|r| r.clicked()), pointer_at)
    }
}

/// A confirm from a retired cell must not reach the pane or its fallback.
fn retire_header_status_confirm(focus: &mut super::super::focus::Focus, contacts: &HeaderStatusGate) {
    // Direction uses the previous paint. If an A arrives with that movement,
    // the old header cell must still exist before the resulting focus can act.
    let source = focus.direction_source_id();
    if let Some(current) = focus.current
        && focus.controller_press_on(current)
        && HeaderStatusAction::ALL.into_iter().any(|action| {
            let id = action.id();
            (id == current || Some(id) == source) && !contacts.stable(action)
        })
    {
        let _ = focus.take_press();
    }
}

fn header_touch_layer(ui: &Ui, pos: Pos2) -> bool {
    let ctx = ui.ctx();
    let global = ctx.layer_transform_from_global(ui.layer_id()).map_or(pos, |t| t.inverse() * pos);
    ctx.layer_id_at(global).is_none_or(|layer| layer == ui.layer_id())
        && ui.is_enabled() && ui.is_visible()
}

/// Egui may report a release on a surviving widget ID after reflow or target
/// replacement. Rejection also undoes the click's focus assignment.
fn header_status_hit(
    focus: &mut super::super::focus::Focus, ui: &Ui, action: HeaderStatusAction, rect: Rect,
    clip: Rect, contacts: &HeaderStatusGate, pointer_at: Option<Pos2>,
) -> super::super::focus::Hit {
    let id = action.id();
    let prior = (focus.current, focus.by_pointer);
    let mut hit = focus.item(ui, id, rect, clip, Place::Bar);
    let mut accepted = contacts.activates(action, &hit, pointer_at);
    if !hit.activated && contacts.direct_touch_click(action)
        && hit.response.as_ref().is_some_and(egui::Response::enabled)
    {
        focus.current = Some(id);
        focus.by_pointer = false;
        hit.focused = true;
        super::super::nav_sound::play_generic_focus_confirm(ui.ctx());
        accepted = true;
    }
    if hit.activated && !accepted && hit.response.as_ref().is_some_and(|r| r.clicked()) {
        (focus.current, focus.by_pointer) = prior;
        hit.focused = prior.0 == Some(id);
    }
    hit.activated = accepted;
    hit
}

fn header_search_target(layout: &TopBarLayout, screen: Rect, clip: Rect) -> Option<Rect> {
    let cell = layout.search_rect;
    let container = if layout.bar_rect.contains_rect(cell) { layout.bar_rect } else { screen };
    layout.live
        .filter(|cells| matches!(cells.left, Re5Left::Icon | Re5Left::Expanded))
        .and_then(|_| visible_header_target(cell, container, screen.intersect(clip)))
}

/// The inbox entry belongs to the current account, not to the unread count.
/// A cached/absent inbox is still reachable; its own QAM controls retain
/// their independent read/transport authorization. Never infer a count from
/// chats, another login, or a missing snapshot.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct HeaderNotification {
    scope: (model::SteamId, u64),
    unread: Option<usize>,
}

fn header_notification(state: &client::State, demo: bool, concealed: bool) -> Option<HeaderNotification> {
    if demo || concealed { return None; }
    let owner = crate::offline_ui::session_owner(state)?;
    Some(HeaderNotification {
        scope: (owner, state.launch_epoch),
        unread: state.notifications.as_ref().map(|_| state.notification_badge()),
    })
}

fn header_notification_label(unread: Option<usize>) -> String {
    unread.map_or_else(|| t!("Notifications").to_owned(),
        |unread| format!("{} · {}: {unread}", t!("Notifications"), t!("Unread")))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum HomeStatusLink {
    Wifi,
    Battery,
}

impl HomeStatusLink {
    fn action(self) -> HeaderStatusAction {
        match self {
            Self::Wifi => HeaderStatusAction::Wifi,
            Self::Battery => HeaderStatusAction::Battery,
        }
    }

    fn id(self) -> Id {
        match self {
            Self::Wifi => Id::unique("bp-steam-home-wifi"),
            Self::Battery => Id::unique("bp-steam-home-battery"),
        }
    }

    fn section(self) -> usize {
        use super::super::settings::{INTERNET, POWER};
        match self {
            Self::Wifi => INTERNET,
            Self::Battery => POWER,
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Wifi => t!("Internet"),
            Self::Battery => t!("Power"),
        }
    }
}

fn visible_header_target(rect: Rect, bar: Rect, clip: Rect) -> Option<Rect> {
    // A sliver may paint, but cannot leave a partly hidden action, tooltip,
    // or D-pad row. Do not expand the clip to register unpainted geometry.
    header_clipped_cell(rect, bar.intersect(clip)).filter(|&visible| visible == rect)
}

/// Use the painted cells for direction navigation and taps. SteamUI routes
/// Wi-Fi to Internet and host battery to Power. Clock gets the generic header
/// link role but has no activation callback in the reference.
fn home_status_links(
    layout: &TopBarLayout,
    enabled: bool,
) -> impl Iterator<Item = (HomeStatusLink, Rect)> {
    [
        (HomeStatusLink::Wifi, Some(layout.wifi_rect)),
        (HomeStatusLink::Battery, layout.battery_rect),
    ]
    .into_iter()
    .filter_map(move |(link, rect)| {
        let rect = rect?.intersect(layout.bar_rect);
        (enabled && primitives::rect_is_finite(rect) && rect.is_positive()).then_some((link, rect))
    })
}

fn collect_home_status_targets(
    bp: &BigPicture,
    ui: &Ui,
    layout: &TopBarLayout,
    group: SteamHeaderGroup,
    clip: Rect,
    cells: &mut HeaderStatusRects,
) {
    let page = bp.page();
    let enabled = ui.is_enabled() && ui.is_visible()
        && bp.is_steam_skin()
        && !bp.in_game()
        && page == Page::Tab(Tab::Home)
        && !matches!(group, SteamHeaderGroup::Hidden | SteamHeaderGroup::OverlaySuppressed { .. })
        && active_overlay_kind(bp, ui, &page) == SteamOverlayKind::None;
    for (link, cell) in home_status_links(layout, enabled) {
        cells[link.action() as usize] = visible_header_target(cell, layout.bar_rect, clip);
    }
}

/// Keep the long localized description out of the shared icon rail. The
/// existing Power focus/hover surface exposes it; the icon contains only ink.
fn header_battery_reading(battery: HeaderBatteryDisplay) -> Option<String> {
    use HeaderBatteryKind::*;
    if !battery.visible() { return None; }
    if battery.kind == Legacy { return battery.percent.map(|pct| format!("{pct}%")); }
    if battery.kind == Unknown && battery.percent.is_none() && battery.charge_limit.is_none() {
        return Some(t!("Battery unavailable").to_owned());
    }
    let level = battery.percent.map_or_else(|| t!("Level unknown").to_owned(), |pct| format!("{pct}%"));
    let condition = match battery.kind {
        Unknown | External => t!("Charge status unknown"),
        Discharging => t!("Discharging"),
        Low => t!("Low battery"),
        Charging => t!("Charging"),
        Full => t!("Fully charged"),
        Stopped => t!("Not charging"),
        Fault => t!("Battery fault"),
        Absent | Legacy => return None,
    };
    let mut text = format!("{level} · {condition}");
    if let Some(ac) = battery.power_source {
        text.push_str(&format!(" · {}", if ac { t!("AC") } else { t!("Battery") }));
    } else if battery.charge_limit.is_some() {
        text.push_str(&format!(" · {}: {}", t!("Power source"), t!("Unknown")));
    }
    if let Some(limit) = battery.charge_limit {
        text.push_str(&format!(" · {}: {limit}%", t!("Charge limit (current hardware reading)")));
    }
    Some(text)
}

/// Paint the state mark inside the battery icon's own clipped subcell. Do not
/// allocate another badge or squeeze the notification/clock hit targets.
fn paint_header_battery_mark(p: &Painter, layout: &TopBarLayout, battery: HeaderBatteryDisplay) {
    use HeaderBatteryKind::*;
    let Some(cell) = layout.battery_rect.filter(|r| r.is_positive() && primitives::rect_is_finite(*r)) else {
        return;
    };
    if !battery.visible() { return; }
    let no_level = battery.percent.is_none();
    if !no_level && !matches!(battery.kind, Unknown | External | Stopped | Fault | Low)
        && !(matches!(battery.kind, Full | Charging) && !battery.external)
    {
        return; // already painted by the unchanged measured battery painter
    }
    let s = layout.live.map_or(layout.status_unit, |live| live.nominal_unit);
    let icon = header_battery_icon_cell(layout, cell, s);
    let Some(u) = primitives::fit_chrome_unit(icon, s, vec2(28.0, 16.5)) else { return; };
    let p = p.with_clip_rect(icon);
    let c = icon.center() - vec2(1.40 * u, 0.0);
    let q = |x, y| c + vec2(x, y) * u;
    let ink = match battery.kind {
        Fault => SpPalette::DESTRUCTIVE_RED,
        Low if battery.critical || battery.percent.is_some_and(|pct| pct <= 10) => SpPalette::DESTRUCTIVE_RED,
        Low => SpPalette::BATTERY_LOW_YELLOW,
        _ => SpPalette::HIGH_EMPHASIS,
    };
    let pen = Stroke::new(1.55 * u, ink);
    if no_level {
        // Empty shell, not a 0% reading. No fill or fabricated percentage.
        let body = Rect::from_center_size(c, vec2(23.7, 14.8) * u);
        p.rect_stroke(body, CornerRadius::ZERO, Stroke::new(1.85 * u, ink), StrokeKind::Inside);
        let cap = Rect::from_center_size(q(13.1, 0.0), vec2(2.5, 5.0) * u);
        p.rect_filled(cap, CornerRadius::ZERO, ink);
    } else {
        // Preserve the fill around the mark and its contrast even at 100%.
        p.rect_filled(Rect::from_center_size(c, vec2(10.0, 9.0) * u), CornerRadius::ZERO,
            SpPalette::FOOTER_QAM_BG);
    }
    let line = |a, b| p.line_segment([a, b], pen);
    match battery.kind {
        Unknown => {
            line(q(-2.0, -2.0), q(-1.3, -3.2));
            line(q(-1.3, -3.2), q(1.6, -3.2));
            line(q(1.6, -3.2), q(2.3, -1.7));
            line(q(2.3, -1.7), q(0.0, 0.2));
            p.circle_filled(q(0.0, 2.9), 0.75 * u, ink);
        }
        Stopped => {
            line(q(-1.6, -2.8), q(-1.6, 2.8));
            line(q(1.6, -2.8), q(1.6, 2.8));
        }
        External => {
            line(q(-1.7, -3.4), q(-1.7, -1.0));
            line(q(1.7, -3.4), q(1.7, -1.0));
            line(q(-2.8, -1.0), q(2.8, -1.0));
            line(q(-1.7, -1.0), q(0.0, 1.3));
            line(q(1.7, -1.0), q(0.0, 1.3));
            line(q(0.0, 1.3), q(0.0, 3.2));
        }
        Full => {
            line(q(-3.0, 0.0), q(-0.9, 2.2));
            line(q(-0.9, 2.2), q(3.0, -2.7));
        }
        Charging => {
            line(q(1.5, -3.6), q(-1.4, 0.2));
            line(q(-1.4, 0.2), q(1.2, 0.2));
            line(q(1.2, 0.2), q(-1.3, 3.6));
        }
        Discharging => {
            line(q(-2.4, 0.0), q(2.4, 0.0));
        }
        Fault | Low => {
            line(q(0.0, -3.4), q(0.0, 0.7));
            p.circle_filled(q(0.0, 3.0), 0.75 * u, ink);
        }
        Absent | Legacy => {}
    }
}

/// Reserve the three-digit decimal shape for a present percent reading when text
/// is enlarged, rather than sliding adjacent controls as it changes digits.
/// The painter still fits the exact measured current value into its own cell.
fn header_battery_reserved_ink(
    ctx: &egui::Context, visible: bool, enabled: bool, factor: f32, text_unit: f32,
) -> Option<f32> {
    if !enabled || !factor.is_finite() || factor <= 1.0 || !text_unit.is_finite() || text_unit <= 0.0
        || !visible
    { return None; }
    Some(ctx.fonts_mut(|fonts| {
        let g = fonts.layout_no_wrap("100%".into(), w::font_medium(14.0 * text_unit), SpPalette::HIGH_EMPHASIS);
        primitives::chrome_galley_bounds(&g).width()
    }))
}

/// Static, non-identifying Wi-Fi state label shared by Home links and passive
/// non-Home status cells so offline/connecting state stays reachable everywhere.
fn header_wifi_reading(wifi: HeaderWifi) -> String {
    let reason = match wifi {
        HeaderWifi::Connected(_) => t!("Connected"),
        HeaderWifi::Connecting => t!("Connecting…"),
        HeaderWifi::Disconnected => t!("Disconnected"),
        HeaderWifi::Unknown => t!("Unknown"),
    };
    format!("{} · {reason}", t!("Wi-Fi"))
}

fn header_bluetooth_reading(bluetooth: HeaderBluetooth) -> Option<String> {
    let state = match bluetooth {
        HeaderBluetooth::Powered => t!("On"),
        HeaderBluetooth::Connected => t!("Connected"),
        HeaderBluetooth::Unknown => t!("Unknown"),
        HeaderBluetooth::Hidden => return None,
    };
    Some(format!("{} · {state}", t!("Bluetooth")))
}

fn expose_passive_header_status(ui: &Ui, bar: Rect, cell: Rect, key: &'static str, label: &str) -> Option<egui::Response> {
    if !ui.is_enabled() || !ui.is_visible() || label.is_empty() {
        return None;
    }
    let pixel = ui.ctx().pixels_per_point().recip();
    let rect = header_clipped_cell(cell, bar.intersect(ui.clip_rect()))
        .filter(|rect| rect.width() >= pixel && rect.height() >= pixel)?;
    let response = ui.interact(rect, Id::unique(key), Sense::hover());
    response.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Label, true, label));
    Some(response.on_hover_text(label))
}

// The clock is a read-only label of this frame's actual ink, not a Home
// shortcut, focus item, tooltip or an actively announced status.
const HEADER_CLOCK_READER: &str = "bp-header-clock-state";

// Private, optional evidence from the selected Glow ROOT native update.
// Other integrations/headless callers have no evidence and preserve the
// existing contract. A child's own painter never inherits the ROOT flag.
const ROOT_PRESENTATION_KEY: &str = "aurora-glow-root-submission-eligible-v1";

fn root_clock_presentation_eligible(ctx: &egui::Context) -> bool {
    if ctx.viewport_id() != egui::ViewportId::ROOT {
        return true;
    }
    let key = Id::new(ROOT_PRESENTATION_KEY);
    ctx.data(|data| data.get_temp::<bool>(key)).unwrap_or(true)
}

// Visual proof is independent of input/reader eligibility. The clock on
// a read-only Layout still consumes its minute boundary while visible.
pub(crate) fn painted_clock_visible(p: &Painter, clip: Rect, painted: Option<Rect>, reading: &str) -> bool {
    if !root_clock_presentation_eligible(p.ctx())
        || reading.trim().is_empty() || reading.trim() == "--:--"
        || !p.is_visible() || !p.opacity().is_finite() || p.opacity() <= 0.0
        || !clip.is_finite()
    {
        return false;
    }
    let pixel = p.ctx().pixels_per_point().recip();
    pixel.is_finite() && pixel > 0.0 && painted.is_some_and(|ink| {
        let visible = ink.intersect(clip).intersect(p.clip_rect());
        ink.is_finite() && visible.is_finite()
            && visible.width() >= pixel && visible.height() >= pixel
    })
}

fn expose_painted_header_clock(ui: &Ui, clip: Rect, painted: Option<Rect>, reading: &str) {
    if !ui.is_enabled() || !ui.is_visible() || ui.ctx().will_discard()
        || reading.trim().is_empty() || reading.trim() == "--:--"
    {
        return;
    }
    let pixel = ui.ctx().pixels_per_point().recip();
    if let Some(ink) = painted.filter(|r| {
        clip.contains_rect(*r) && r.width() >= pixel && r.height() >= pixel
    }) {
        let response = ui.interact(ink, Id::unique(HEADER_CLOCK_READER), Sense::hover());
        response.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Label, true, reading));
    }
}

/// Use the already published geometry and existing Settings gate; expose
/// static labels without leaking provider values into the QA label.
fn draw_home_status_links(
    bp: &mut BigPicture,
    ui: &Ui,
    contacts: &HeaderStatusGate,
    clip: Rect,
    pointer_at: Option<Pos2>,
    now: f64,
    wifi: HeaderWifi,
    battery: HeaderBatteryDisplay,
) -> Option<(Id, Rect)> {
    let mut focused = None;
    for link in [HomeStatusLink::Wifi, HomeStatusLink::Battery] {
        let Some(visible) = contacts.visible(link.action()) else { continue; };
        let hit = header_status_hit(&mut bp.focus, ui, link.action(), visible, clip, contacts, pointer_at);
        if let Some(resp) = &hit.response {
            let label = link.label();
            if link == HomeStatusLink::Wifi {
                // Only a static, non-identifying radio state enters the
                // tooltip/accessibility text. QA keeps the same navigation ID.
                let radio = header_wifi_reading(wifi);
                resp.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, format!("{label} · {radio}")));
                resp.clone().on_hover_text(radio);
            } else if let Some(detail) = header_battery_reading(battery) {
                let reading = format!("{label} · {}: {detail}", t!("Battery"));
                resp.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, reading.as_str()));
                resp.clone().on_hover_text(reading);
            } else {
                resp.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, label));
            }
            super::super::qa_state::record_focus_label(link.id(), visible, label);
        }
        if hit.focused {
            bp.focus.hide_ring();
            focused = Some((link.id(), visible));
        }
        if hit.activated {
            // open/Back use the remembered origin, including this Home link.
            bp.open_settings_at(link.section(), now);
            return None;
        }
    }
    focused
}

/// Both the native drawer and launcher header use the same read-only projection.
fn current_header_recording(bp: &BigPicture, app: &super::super::SteamApp) -> HeaderRecording {
    use super::super::{Playback, recording_identity, system::recording::{
        RecordingManager, RecordingCapabilityReadback, RecordingReadbackPhase,
    }};

    let launch = recording_identity(app);
    let Some((owner, app_id, _)) = launch else {
        return HeaderRecording::Stopped;
    };
    if bp.playback != Playback::Steam(app_id)
        || !app.recording_ui.matches_session(owner, app.state.launch_epoch, launch)
    {
        return HeaderRecording::Stopped;
    }
    let Some(expected) = app.recording_ui.target(launch) else {
        return HeaderRecording::Stopped;
    };
    // Passive paint must not initialize the manager or wait on its outer,
    // save, consent or child locks. A different/expired actual scope is a
    // confirmed removal; a matching valid ticket with unavailable readback
    // is a neutral check, never a red recording claim.
    HeaderRecording::scoped_readback(Some(expected), RecordingManager::try_global(), |manager, scope| {
        if manager.running_scope().as_ref() != Some(scope) {
            return Some(RecordingCapabilityReadback { phase:RecordingReadbackPhase::Idle,
                sealed_replay_ms:None });
        }
        manager.scope_capability_readback(scope)
    })
}

impl HeaderCloud {
    fn from_current(value: Option<client::state::CurrentCloudPresentation>) -> Self {
        use client::state::CurrentCloudPresentation as Current;
        match value {
            Some(Current::Syncing) => Self::Syncing,
            Some(Current::Conflict) => Self::Conflict,
            Some(Current::Failed) => Self::Failed,
            // The aggregate never advertises universal success. No badge for
            // a synchronized game, stale report or absent paired evidence.
            Some(Current::Synchronized) | None => Self::Hidden,
        }
    }

    fn label(self) -> Option<String> {
        match self {
            Self::Hidden => None,
            Self::Syncing => Some(t!("Syncing Steam Cloud…").into()),
            Self::Conflict => Some(t!("Steam Cloud conflict").into()),
            Self::Failed => Some(t!("Steam Cloud: {error}", error = t!("Check or sync failed"))),
        }
    }
}

fn current_header_cloud(state: &client::State) -> HeaderCloud {
    HeaderCloud::from_current(state.header_cloud_presentation())
}

// The download focus popup yields only to a badge with same-frame ink
// under the pointer. An explicit held download contact stays independent.
fn header_activity_allows_rate_detail(ink: HeaderActivityInk, pointer: Option<Pos2>,
    download_focused: bool, contact: bool) -> bool {
    contact || (download_focused && !pointer.is_some_and(|pos| {
        [ink.cloud, ink.recording_save].into_iter().flatten()
            .any(|rect| rect.contains(pos))
    }))
}

fn expose_header_activity(ui: &Ui, bar: Rect, ink: HeaderActivityInk, cloud: HeaderCloud)
    -> [Option<egui::Response>; 2]
{
    [
        ink.cloud.zip(cloud.label()).and_then(|(rect, label)| {
            expose_passive_header_status(ui, bar, rect, "bp-header-cloud-sync", &label)
        }),
        ink.recording_save.and_then(|rect| {
            expose_passive_header_status(
                ui, bar, rect, "bp-header-recording-save", t!("Saving recording clip…"),
            )
        }),
    ]
}

#[cfg(test)]
fn current_header_cloud_sync(state: &client::State) -> bool {
    current_header_cloud(state) == HeaderCloud::Syncing
}

fn recording_header_label(recording: HeaderRecording) -> Option<&'static str> {
    match recording {
        HeaderRecording::Stopped => None,
        HeaderRecording::Recording => Some(t!("Manual recording")),
        HeaderRecording::BackgroundReplay => Some(t!("Background recording")),
        HeaderRecording::Checking => Some(t!("Checking recording availability…")),
    }
}

fn header_recording_save_for(
    playback: super::super::Playback,
    launch: Option<crate::app::client_lifecycle::RecordingIdentity>,
    login_epoch: u64, ui: &crate::app::client_lifecycle::RecordingUiLifecycle,
) -> bool {
    let Some((owner, app_id, _)) = launch else { return false; };
    playback == super::super::Playback::Steam(app_id)
        && ui.matches_session(owner, login_epoch, launch)
        && ui.recent_busy(launch)
}

#[cfg(test)]
#[test]
fn w44_header_cloud_sync_requires_current_paired_receipt() {
    let mut state = client::State::default();
    // W50 establishes an authenticated epoch only through LaunchEpoch.
    // A manually assigned numeric epoch is not the paired authority.
    state.apply(&client::Event::LoggedIn { steam_id: 7, account: "fixture".into() });
    state.apply(&client::Event::LaunchEpoch { owner: 7, epoch: 11 });
    state.apply(&client::Event::Link(client::Link::Online));
    state.cloud_syncing.insert(42);
    assert!(!current_header_cloud_sync(&state), "an unpaired active-looking cache is not a status");
    state.apply(&client::Event::CloudSyncing { app_id: 42 });
    assert!(current_header_cloud_sync(&state));
    state.apply(&client::Event::LaunchEpoch { owner: 7, epoch: 12 });
    assert!(!current_header_cloud_sync(&state), "old login receipt must disappear");
    state.apply(&client::Event::CloudSyncing { app_id: 42 });
    assert!(current_header_cloud_sync(&state));
    state.apply(&client::Event::Link(client::Link::Offline));
    assert!(!current_header_cloud_sync(&state));
    state.apply(&client::Event::Link(client::Link::Online));
    state.apply(&client::Event::CloudSyncing { app_id: 42 });
    assert_eq!(current_header_cloud(&state), HeaderCloud::Hidden,
        "online alone cannot resurrect the authenticated epoch");
    state.apply(&client::Event::LaunchEpoch { owner: 7, epoch: 13 });
    assert_eq!(current_header_cloud(&state), HeaderCloud::Hidden, "a fresh epoch is not a new begin");
    state.apply(&client::Event::CloudSyncing { app_id: 42 });
    assert!(current_header_cloud_sync(&state));
    state.apply(&client::Event::CloudReport {
        report: model::CloudReport { app_id: 42, finished: 10, up_to_date: 1,
            errors: vec![(String::new(), "Cloud operation was cancelled before I/O".into())],
            ..Default::default() },
        held_launch: None,
    });
    assert_eq!(current_header_cloud(&state), HeaderCloud::Hidden, "cancelled is not sync or conflict");
    state.apply(&client::Event::CloudSyncing { app_id: 42 });
    assert!(current_header_cloud_sync(&state));
    state.apply(&client::Event::LoggedIn { steam_id: 8, account: "fixture-b".into() });
    state.apply(&client::Event::LaunchEpoch { owner: 8, epoch: 14 });
    state.apply(&client::Event::Link(client::Link::Online));
    assert_eq!(current_header_cloud(&state), HeaderCloud::Hidden, "other owner cannot inherit pending");
    state.apply(&client::Event::LoggedIn { steam_id: 7, account: "fixture".into() });
    state.apply(&client::Event::LaunchEpoch { owner: 7, epoch: 15 });
    state.apply(&client::Event::Link(client::Link::Online));
    assert_eq!(current_header_cloud(&state), HeaderCloud::Hidden, "A-B-A cannot resume an old pair");
    state.apply(&client::Event::CloudSyncing { app_id: 42 });
    assert!(current_header_cloud_sync(&state));
}

#[cfg(test)]
#[test]
fn w51_header_cloud_numeric_epoch_without_accepted_launch_event_is_hidden() {
    let mut state = client::State::default();
    state.apply(&client::Event::LoggedIn { steam_id: 7, account: "fixture".into() });
    state.apply(&client::Event::Link(client::Link::Online));
    state.launch_epoch = 11;
    state.apply(&client::Event::CloudSyncing { app_id: 42 });
    // There really is a legacy current-looking begin stamp, but no accepted
    // authenticated epoch. The header must remain hidden.
    assert!(state.cloud_pending_readout_stamp(42).is_some());
    assert_eq!(current_header_cloud(&state), HeaderCloud::Hidden);
}

#[cfg(test)]
#[test]
fn w50_header_cloud_projection_does_not_advertise_success_from_aggregate() {
    use client::state::CurrentCloudPresentation as Current;
    for (value, expected) in [
        (None, HeaderCloud::Hidden),
        (Some(Current::Synchronized), HeaderCloud::Hidden),
        (Some(Current::Syncing), HeaderCloud::Syncing),
        (Some(Current::Conflict), HeaderCloud::Conflict),
        (Some(Current::Failed), HeaderCloud::Failed),
    ] {
        let header = HeaderCloud::from_current(value);
        assert_eq!(header, expected);
        assert_eq!(header.label().is_some(), expected.is_visible());
    }
    assert_ne!(HeaderCloud::Conflict.label(), HeaderCloud::Failed.label());
}

#[cfg(test)]
#[test]
fn w50_header_recording_requires_actual_healthy_mode_and_closed_replay() {
    use super::super::system::recording::{RecordingCapabilityReadback as Readback,
        RecordingReadbackPhase as Phase};
    let healthy = Phase::Healthy { started_unix_secs: 7 };
    for (phase, sealed, expected) in [
        (healthy, None, HeaderRecording::Recording),
        (healthy, Some(29_900), HeaderRecording::BackgroundReplay),
        (healthy, Some(0), HeaderRecording::Checking),
        (Phase::Starting, Some(0), HeaderRecording::Checking),
        (Phase::RebuildingGameAudio, Some(0), HeaderRecording::Checking),
        (Phase::RebuildingGameAudio, Some(29_999), HeaderRecording::Checking),
        (Phase::Idle, Some(10_000), HeaderRecording::Stopped),
        (Phase::Stopping, Some(10_000), HeaderRecording::Stopped),
        (Phase::Failed {reason:"fixture"}, Some(10_000), HeaderRecording::Stopped),
    ] {
        assert_eq!(HeaderRecording::from_capability(Readback {phase,sealed_replay_ms:sealed}),expected);
    }
    assert_ne!(recording_header_label(HeaderRecording::Recording),
        recording_header_label(HeaderRecording::BackgroundReplay));
    assert!(recording_header_label(HeaderRecording::Stopped).is_none());
}

#[cfg(test)]
#[test]
fn w44_header_save_badge_is_only_the_current_admitted_job() {
    use crate::app::client_lifecycle::RecordingUiLifecycle;
    use super::super::{Playback, system::recording::RecordingScope};
    let mut ui = RecordingUiLifecycle::default();
    let launch = Some((7, 42, 3));
    let scope = RecordingScope { account: 7, app_id: 42, session: 3, output: "fixture".into() };
    ui.bind_session(Some(7), 11, launch);
    assert!(!header_recording_save_for(Playback::Steam(42), launch, 11, &ui));
    ui.record_recent_admission(scope.clone(), 5, false);
    assert!(header_recording_save_for(Playback::Steam(42), launch, 11, &ui));
    for (playback, candidate, epoch) in [
        (Playback::Idle, launch, 11),
        (Playback::Steam(43), launch, 11),
        (Playback::Steam(42), Some((7, 42, 4)), 11),
        (Playback::Steam(42), Some((8, 42, 3)), 11),
        (Playback::Steam(42), launch, 12),
    ] {
        assert!(!header_recording_save_for(playback, candidate, epoch, &ui));
    }
    ui.record_recent_result(&scope, 6, Some(1000));
    assert!(header_recording_save_for(Playback::Steam(42), launch, 11, &ui), "wrong job must not retire current save");
    ui.record_recent_result(&scope, 5, Some(1000));
    assert!(!header_recording_save_for(Playback::Steam(42), launch, 11, &ui));
}

/// Keep the native Expanded Search ink and its only hit in the same actual
/// frame rect, including when a top-docked OSK occupies the normal header.
fn adjust_launcher_search_field(bp: &mut BigPicture, ctx: &egui::Context, screen: Rect,
    host_scale: f32, page: &Page, group: SteamHeaderGroup, layout: &mut TopBarLayout) {
    if *page != Page::Search || !bp.search_osk_open
        || matches!(group, SteamHeaderGroup::OverlaySuppressed { .. } | SteamHeaderGroup::Hidden)
        || !layout.live.is_some_and(|cells| cells.left == Re5Left::Expanded)
    { return; }
    layout.search_rect = bp.osk.prepare_search_field(ctx, screen, host_scale, layout.search_rect)
        .unwrap_or(Rect::NOTHING);
}

/// Stateful Top Bar entry point called from `BigPicture::top_bar()` when `self.is_steam_skin()`.
pub(crate) fn draw_top_bar(bp: &mut BigPicture, ui: &mut Ui, f: &mut Frame<'_>, screen: Rect) -> bool {
    draw_top_bar_with_clock(bp, ui, f, screen, |settings, system_hm| {
        settings.gap2_session_clock(system_hm)
    })
}

fn draw_top_bar_with_clock(
    bp: &mut BigPicture,
    ui: &mut Ui,
    f: &mut Frame<'_>,
    screen: Rect,
    project_clock: impl FnOnce(&super::super::settings::SettingsState, &str) -> Option<String>,
) -> bool {
    let s = f.s;
    let steam_skin = bp.is_steam_skin();
    let route_page = bp.page();
    let initial_group = resolve_header_group(bp, ui, &route_page, false);
    if initial_group == SteamHeaderGroup::Hidden {
        return false;
    }

    let signed_in = f.app.state.steam_id != 0 && matches!(&f.app.state.phase,client::state::Phase::LoggedIn);
    let dl_summary = (!f.app.demo).then(|| header_download(f)).flatten();
    let recording = current_header_recording(bp, f.app);
    let cloud = if f.app.demo { HeaderCloud::Hidden } else { current_header_cloud(&f.app.state) };
    let cloud_sync = cloud.is_visible();
    let recording_save = !f.app.demo && header_recording_save_for(bp.playback,
        super::super::recording_identity(f.app), f.app.state.launch_epoch, &f.app.recording_ui);
    if recording == HeaderRecording::Checking {
        // Retry the nonblocking read while the same legal scope is visible,
        // not an unconditional 120 Hz polling loop.
        ui.ctx().request_repaint_after(std::time::Duration::from_millis(200));
    }
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    let bluetooth = if f.app.demo {
        HeaderBluetooth::Hidden
    } else {
        let readback=bp.sys_status.bluetooth_readback();
        let (_,connected)=bp.sys_status.header_bluetooth_readback();
        // The snapshot is already freshness-filtered. Do not retain the old
        // positive state during withdrawal, or translate Unknown into Off.
        HeaderBluetooth::from_observation(readback.checked(),readback.unavailable(),connected)
    };
    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
    let bluetooth = HeaderBluetooth::Hidden;
    let battery = super::super::system::power::frame_battery_snapshot(ui.ctx(), &bp.sys_status).display;
    let battery_percent = battery.percent;
    let battery_charging = battery.green();
    let battery_full = battery_charging && battery.kind == HeaderBatteryKind::Full;
    let battery_text = super::super::system::power::show_battery_percentage();
    let high_contrast = chrome_high_contrast(bp);
    let standard_chrome_s = standard_launcher_chrome_scale(bp, ui, screen, s, steam_skin, high_contrast);
    let chrome_s = standard_chrome_s.unwrap_or(s);
    let text_factor = launcher_header_text_factor(ui.ctx(), standard_chrome_s);
    // Measure the exact same current reading before layout, then reuse that
    // owned reading for this frame's paint even if focus changes its route.
    // High contrast only controls chrome color/layout, never discarding the
    // launcher clock preference or introducing a stale localtime fallback.
    let clock_text = if !bp.in_game() && steam_skin {
        project_clock(&bp.settings, &bp.sys_status.clock)
    } else { None }.unwrap_or_else(|| bp.sys_status.clock.clone());
    let interactive = ui.is_enabled() && ui.is_visible()
        && !bp.controller_view_chrome_active()
        && !matches!(initial_group, SteamHeaderGroup::OverlaySuppressed { .. });
    // Scoped current-user data only: never show another scanned profile's VAC status,
    // a group-chat unread count as a DM, or somebody else's group voice presence.
    let owner = f.app.state.steam_id;
    let conceal_avatar = bp.pin_modal_open() || f.app.login.cancelling || f.app.login.signing_in.is_some();
    let notifications = header_notification(&f.app.state, f.app.demo, conceal_avatar);
    let unread = notifications.and_then(|n| n.unread).unwrap_or(0);
    let avatar_target = super::super::settings::account_avatar_snapshot(&f.app.state, f.app.demo, conceal_avatar)
        .map(|(target, _)| target);
    let avatar_owner = avatar_target.map(|(owner, _)| owner);
    let dm_sender = signed_in.then(|| f.app.state.unread.iter().filter(|(id,n)|
        **n > 0 && **id != owner && f.app.state.friends.get(*id) == Some(&model::Relationship::Friend))
        .map(|(id,_)| *id).min()).flatten();
    let support = signed_in && (f.app.state.notifications.as_ref().is_some_and(|ns|
        ns.items.iter().any(|n| !n.read && n.kind == 11 && n.ticket.is_some()))
        || f.app.state.profiles.get(&owner).is_some_and(|p| p.steam_id == owner && p.vac_banned));
    let voice = if f.app.demo { super::VoiceProjection::default() }
        else { super::voice_projection(&f.app.state) };
    let voice_link = voice.header_link();
    let voice_key = HeaderVoiceTarget::from_projection(voice);
    let voice_label = voice.label();
    // A cached room membership is not a current voice receipt.
    let party = voice_link.is_some();
    // Odin only has a manual updater; do not translate "not checked" or ordinary
    // game/plugin downloads into a client update. A measured critical alert is real.
    #[cfg(all(target_os="linux", target_arch="aarch64"))]
    let settings_alert = battery.critical;
    #[cfg(not(all(target_os="linux", target_arch="aarch64")))]
    let settings_alert = false;
    let flags = Re5Indicators {controller: re5_controller_alert(ui.ctx(), f.app, bp.active), download: dl_summary.is_some(),
        settings: settings_alert, support, bell: notifications.is_some(), chat:dm_sender.is_some(),
        recording: recording.is_visible(), party, bluetooth: bluetooth.is_visible(),
        battery:battery.visible(), avatar:signed_in};
    if ui.ctx().viewport_id() == egui::ViewportId::ROOT {
        quick_access::steam_offline_switch::observe_connection_receipt(f);
    }
    let steam_status=steam_connection_status(f);
    // One passive frame snapshot for drawing and the guarded Settings link;
    // no Steam connectivity inference and no new hardware read.
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    let header_wifi = {
        let (signal, disconnected) = bp.sys_status.header_wifi_readback();
        let (associated, connecting) = bp.sys_status.header_wifi_association();
        HeaderWifi::from_observation(associated, connecting, measured_wifi_strength(signal, disconnected))
    };
    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
    let header_wifi = HeaderWifi::Unknown;
    let shell_label = (!f.app.demo).then(|| select_header_reason(steam_status,
        || {
            #[cfg(all(target_os="linux",target_arch="aarch64"))]
            { bp.sys_status.header_radio_notice() }
            #[cfg(not(all(target_os="linux",target_arch="aarch64")))]
            { None }
        },
        || voice_label.clone())).flatten();
    let frame_ctx = ui.ctx().clone();
    let frame_time = f.now;
    let launcher_root = steam_skin && !bp.in_game()
        && frame_ctx.viewport_id() == egui::ViewportId::ROOT;
    let initial_title = launcher_controller_view_title(
        &route_page, initial_group, launcher_root, bp.controller_view_chrome_active(),
    ).or_else(|| launcher_controller_overview_title(
        &route_page, initial_group, launcher_root, &bp.focus,
    ));
    let download_amount = dl_summary.and_then(|summary|
        capsule_measured_progress(summary.phase, summary.amount));
    let bar_height = header_height_with_text(screen, chrome_s, text_factor);
    let nominal = re5_header_nominal_unit(chrome_s, bar_height);
    let text_unit = nominal * text_factor;
    let ink_width = |label: String, font: FontId| frame_ctx.fonts_mut(|fonts| {
        let g = fonts.layout_no_wrap(label, font, SpPalette::HIGH_EMPHASIS);
        primitives::chrome_galley_bounds(&g).width()
    });
    let clock_ink_width = (!clock_text.is_empty() && text_unit.is_finite() && text_unit > 0.0)
        .then(|| ink_width(clock_text.clone(), w::font_medium(16.0 * text_unit)));
    let battery_ink_width = header_battery_reserved_ink(
        &frame_ctx, battery.visible(), battery_text, text_factor, text_unit);
    let download_ink_width = (text_factor > 1.0 && dl_summary.is_some_and(|d|
        matches!(d.phase, CapsulePhase::Network | CapsulePhase::Disk)))
        .then(|| download_amount.as_ref().map(|(_, label)| ink_width(label.clone(),
            w::font_bold((SpTypography::BADGE_TINY + 1.5) * text_unit)))).flatten();
    let frame_layout = |page: &Page, group, overview_title: Option<&str>| {
        let reason_width = scaled_header_reason_width(
            &frame_ctx, group, shell_label.as_deref(), chrome_s, nominal, text_factor, bar_height,
        );
        let left = if overview_title.is_some() {
            Re5Left::ControllerTitle
        } else {
            re5_left(page, group, signed_in, false, None)
        };
        let mut l = re5_header_layout_with_text(
            screen, chrome_s, left,
            Re5Indicators {download:flags.download && *page!=Page::Tab(Tab::Downloads),..flags},
            battery_text, reason_width, Re5Activity { cloud_sync, recording_save, clock_ink_width },
            Re5TextSizing { factor: text_factor, battery_ink_width, download_ink_width });
        re5_enter_rail(&frame_ctx,&mut l,page,frame_time);
        l
    };
    let search_open_before = bp.search_osk_open;
    let mut layout = frame_layout(&route_page, initial_group, initial_title);
    adjust_launcher_search_field(bp, &frame_ctx, screen, s, &route_page, initial_group, &mut layout);
    let mut search_focused = false;
    let mut gear_focused = None;
    let mut dl_focused = false;
    let mut rate_tip: Option<(Rect, String, bool)> = None;
    let mut download_link_label = None;
    let mut bell_focused = false;
    let mut avatar_focused = false;
    let mut voice_focused = None;
    let mut connection_focused = None;
    let mut connection_link = None;
    let clip = layout.bar_rect.intersect(ui.clip_rect()).intersect(screen);
    let visible = |rect| visible_header_target(rect, layout.bar_rect, clip);
    let link = if interactive {
        layout.download_rect.and_then(visible).and_then(|rect| {
            dl_summary.and_then(|readout| readout.focus_target().map(|worker| (rect, worker, readout.phase)))
        })
    } else { None };
    use HeaderStatusAction as Status;
    let mut targets = [None; HeaderStatusAction::ALL.len()];
    let search_clip = screen.intersect(ui.clip_rect());
    if interactive {
        targets[Status::Search as usize] = header_search_target(&layout, screen, search_clip);
        targets[Status::Settings as usize] = layout.live.and_then(|cells| cells.settings).and_then(visible);
        targets[Status::Download as usize] = link.map(|(rect, _, _)| rect);
        targets[Status::Bell as usize] = visible(layout.bell_rect);
        if voice_link.is_some() && voice_key.is_some() && voice_bar_interactive(bp, ui, &route_page) {
            targets[Status::Voice as usize] = layout.live.and_then(|cells| cells.party).and_then(visible);
        }
        if avatar_owner.is_some() {
            targets[Status::Avatar as usize] = layout.live.and_then(|cells| cells.avatar_hit).and_then(visible);
        }
        collect_home_status_targets(bp, ui, &layout, initial_group, clip, &mut targets);
        if launcher_root && route_page!=Page::Settings
            && active_overlay_kind(bp,ui,&route_page)==SteamOverlayKind::None
            && steam_status.settings_link(signed_in)
            && shell_label.as_deref()==Some(steam_status.label())
        {
            // Only the actual painted pill owns the action. The destination and
            // current authenticated connection still have to agree at activation.
            targets[Status::Connection as usize] =
                header_connection_target(ui.painter(), &layout, steam_status.label(), clip);
        }
    }
    let gate_id = top_download_id().with("same-worker");
    let mut gate = ui.ctx().data(|data| data.get_temp::<DownloadLinkGate>(gate_id)).unwrap_or_default();
    let visit = bp.page_focus_epoch;
    let contacts_id = Id::unique("bp-header-status-contacts").with(ui.ctx().viewport_id());
    let mut contacts = ui.ctx().data(|data| data.get_temp::<HeaderStatusGate>(contacts_id)).unwrap_or_default();
    let frame = ui.ctx().cumulative_frame_nr();
    let primary = contacts.primary_for_frame(ui);
    // Hit testing must use the actual up, not a later move/hover in this batch.
    let pointer_at = primary.released;
    let connection_id = Status::Connection.id();
    let connection_transport = f.app.state.launch_epoch;
    let avatar_replaced = contacts.identity.avatar != avatar_target || contacts.scope.is_some_and(|(_, old_owner, old_epoch)|
        (old_owner, old_epoch) != (owner, connection_transport));
    let bell_scope = notifications.map(|n| n.scope);
    let bell_replaced = contacts.identity.bell != bell_scope;
    let connection_key=targets[Status::Connection as usize].map(|_|(steam_status,f.app.qam_identity_epochs().0));
    let (connection_changed, voice_changed) = contacts.show_with_identity(
        frame, (visit, owner, connection_transport), targets, primary.pressed,
        HeaderStatusIdentity {
            avatar: avatar_target, connection: connection_key, voice: voice_key,
            download: link.map(|(_, worker, _)| worker),
            bell: bell_scope,
        },
    );
    contacts.observe_primary(ui, &primary);
    retire_header_status_confirm(&mut bp.focus, &contacts);
    if contacts.pointer.is_some_and(|action| contacts.direct_touch_click(action)) {
        // True native touch is the sole confirm in its release frame.
        let _ = bp.focus.take_press();
    }
    if bp.focus.current == Some(top_bell_id()) && (bell_replaced || bell_scope.is_none()) {
        bp.focus.current = None;
        ui.memory_mut(|m| m.surrender_focus(top_bell_id()));
    }
    if bp.focus.current == Some(top_avatar_id()) && (avatar_replaced || avatar_owner.is_none()) {
        bp.focus.current = None;
        ui.memory_mut(|m| m.surrender_focus(top_avatar_id()));
    }
    if bp.focus.current == Some(connection_id)
        && (connection_changed || contacts.visible(Status::Connection).is_none())
    {
        bp.focus.current = None;
    }
    if voice_changed && bp.focus.current == Some(top_voice_id()) {
        bp.focus.current = None;
    }
    let mut register_right = interactive;

    if interactive {
        if let Some(rect) = contacts.visible(Status::Search) {
            let hit = header_status_hit(
                &mut bp.focus, ui, Status::Search, rect, search_clip, &contacts, pointer_at,
            );
            expose_top_search_hit(ui, rect, search_clip, &hit);
            search_focused = hit.focused;
            if hit.focused { bp.focus.hide_ring(); }
            if hit.activated {
                register_right = false;
                if route_page == Page::Search {
                    bp.search_osk_open = true;
                    bp.osk.reset_focus();
                } else {
                    bp.open(Page::Search, f.now);
                }
            }
        }
        if register_right && let Some(rect) = contacts.visible(Status::Settings) {
            let hit = header_status_hit(&mut bp.focus, ui, Status::Settings, rect, clip, &contacts, pointer_at);
            if let Some(resp) = &hit.response {
                resp.widget_info(|| {
                    egui::WidgetInfo::labeled(egui::Role::Button, ui.is_enabled(), t!("Settings"))
                });
            }
            if hit.focused {
                bp.focus.hide_ring();
            }
            if hit.activated {
                register_right = false;
                bp.open(Page::Settings, f.now);
            }
            gear_focused = hit.focused.then_some(rect);
        }

        if register_right && let Some(rect)=contacts.visible(Status::Connection)
            && let Some(destination)=steam_status.settings_destination(signed_in)
        {
            let hit=header_status_hit(&mut bp.focus, ui, Status::Connection, rect, clip, &contacts, pointer_at);
            if let Some(response)=&hit.response {
                connection_link = Some(rect);
                let label=steam_status.label();
                response.widget_info(||egui::WidgetInfo::labeled(egui::Role::Button,true,label));
                if contacts.stable(Status::Connection) {
                    let target=if destination==super::super::settings::ACCOUNT { t!("Account") } else { t!("Internet") };
                    let _=response.clone().on_hover_text(format!("{} · {}",label,target));
                }
                super::super::qa_state::record_focus_label(connection_id,rect,label);
            }
            if hit.focused { bp.focus.hide_ring(); connection_focused=Some(rect); }
            if hit.activated
                && steam_connection_status(f)==steam_status
                && crate::offline_ui::session_owner(&f.app.state)==Some(owner)
                && f.app.qam_identity_epochs().0==connection_key.map(|(_,login)|login).unwrap_or_default()
                && f.app.state.launch_epoch==connection_transport && bp.page_focus_epoch==visit
                && !ui.ctx().will_discard() && !ui.input(|i| i.key_pressed(egui::Key::Escape))
                && super::super::handoff::focused(ui.ctx())
            {
                register_right=false;
                bp.open_settings_at(destination,f.now);
            }
        }

        let link = link.filter(|_| register_right);
        gate.show(frame, link.map(|(_, worker, _)| worker));
        gate.observe_primary(link.map(|(_, worker, _)| worker), &contacts, &primary);
        if let Some((dl_rect, worker, phase)) = link {
            // A replacement app (including a new job of the same app) must
            // not inherit either old controller focus or a held touch.
            if gate.previous != Some(worker) && bp.focus.current == Some(top_download_id()) {
                bp.focus.current = None;
            }
            let dl_hit = header_status_hit(&mut bp.focus, ui, Status::Download, dl_rect, clip, &contacts, pointer_at);
            dl_focused = dl_hit.focused;
            if dl_hit.focused { bp.focus.hide_ring(); }
            let pointer_click = contacts.direct_touch_click(Status::Download)
                || dl_hit.response.as_ref().is_some_and(|r| r.clicked());
            let stable = contacts.stable(Status::Download) && gate.accepts(worker, false);
            let pointer_inside = primary.at.is_some_and(|p| dl_rect.contains(p));
            let rate = if stable && f.app.state.online() {
                dl_summary.filter(|capsule| capsule.worker == worker)
                    .and_then(|capsule| capsule.current_network_rate(f.app.state.steam_id,
                        f.app.state.launch_epoch, std::time::Instant::now()))
            } else { None };
            if let Some((_, remaining)) = rate.as_ref() {
                // Retire an expired accessible label even without another
                // Download event. This deadline belongs to the real sample.
                ui.ctx().request_repaint_after((*remaining).max(std::time::Duration::from_millis(1)));
            }
            let detail = capsule_rate_detail(phase, rate.as_ref().map(|(text, _)| text.as_str()));
            let contact = stable && primary.down && pointer_inside
                && gate.pointer == Some(worker) && contacts.pointer == Some(Status::Download);
            let focused_or_contact = stable && (dl_hit.focused || contact);
            if let Some(response) = &dl_hit.response {
                // Defer the button metadata until the final header layout
                // and the exact paint readout are known. The hint and action
                // retain the existing stable-contact/rate policy.
                download_link_label = Some((response.clone(), dl_rect, phase, detail.clone()));
                if stable && pointer_inside && (!focused_or_contact || detail.is_none()) {
                    let _ = response.clone().on_hover_text(detail.as_deref().unwrap_or_else(|| capsule_status(phase)));
                }
            }
            let navigate = dl_hit.activated
                && gate.accepts(worker, pointer_click)
                && header_download(f).and_then(|r| r.focus_target()) == Some(worker);
            if navigate
            {
                register_right = false;
                bp.switch_tab(Tab::Downloads, f.now, true);
                if bp.page() == Page::Tab(Tab::Downloads) {
                    let scroll_key = format!("{}/page", bp.page().key());
                    bp.scroll.remove(&scroll_key);
                    bp.focus.current = Some(download_worker_hero(worker));
                    bp.focus.by_pointer = false;
                    nav_sound::play_with_policy(nav_sound::Cue::TabSwitch, bp.nav_sound_policy(f.app));
                }
            } else if focused_or_contact && let Some(detail) = detail {
                // Defer passive paint until *all* bar actions have resolved
                // the current page/group/focus and the final actual geometry.
                rate_tip = Some((dl_rect, detail, contact));
            }
        }

        if register_right && let Some(rect) = contacts.visible(Status::Bell) {
            let hit = header_status_hit(&mut bp.focus, ui, Status::Bell, rect, clip, &contacts, pointer_at);
            if let Some(response) = &hit.response {
                let label = header_notification_label(notifications.and_then(|n| n.unread));
                response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, label.as_str()));
                if contacts.stable(Status::Bell) {
                    let _ = response.clone().on_hover_text(label);
                }
                super::super::qa_state::record_focus_label(top_bell_id(), rect, t!("Notifications"));
            }
            bell_focused = hit.focused;
            if hit.focused { bp.focus.hide_ring(); }
            if hit.activated {
                register_right = false;
                bp.open_quick_access(&ui.ctx().clone(), quick_access::Section::Notifications, f.now);
            }
        }
        if register_right && let Some(link) = voice_link
            && let Some(rect) = contacts.visible(Status::Voice)
        {
            let id = top_voice_id();
            let hit = header_status_hit(&mut bp.focus, ui, Status::Voice, rect, clip, &contacts, pointer_at);
            if let Some(response) = &hit.response {
                // The transport warning can occupy the shared reason pill.
                // Keep the independent scoped call readable on its own cell.
                let label = voice_label.as_deref().unwrap_or_else(|| link.label());
                response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, label));
                if contacts.stable(Status::Voice) {
                    let _ = response.clone().on_hover_text(label);
                }
                super::super::qa_state::record_focus_label(id, rect, link.label());
            }
            if hit.focused { bp.focus.hide_ring(); voice_focused = Some(rect); }
            if hit.activated {
                register_right = false;
                bp.open_voice(&f.app.state, link.route, f.now, true);
            }
        }

        // An anonymous avatar is a status icon, not a dead-end profile button.
        if register_right && let Some(avatar_owner) = avatar_owner
            && let Some(rect) = contacts.visible(Status::Avatar)
        {
            let hit = header_status_hit(&mut bp.focus, ui, Status::Avatar, rect, clip, &contacts, pointer_at);
            if hit.focused {
                bp.focus.hide_ring();
            }
            if hit.activated {
                register_right = false;
                bp.open(Page::Profile(avatar_owner), f.now);
            }
            avatar_focused = hit.focused;
        }
    }

    if !interactive {
        gate.show(ui.ctx().cumulative_frame_nr(), None);
    }
    if !primary.down { gate.pointer = None; }
    ui.ctx().data_mut(|data| data.insert_temp(gate_id, gate));
    let status_focus = if register_right {
        draw_home_status_links(bp, ui, &contacts, clip, pointer_at, f.now, header_wifi, battery)
    } else {
        None
    };
    if !primary.down { contacts.pointer = None; }

    // Focus activation can open QAM or navigate in this frame. Re-resolve the live
    // `<Header>` group before painting the backdrop and left slot.
    let page = bp.page();
    let high_contrast = chrome_high_contrast(bp);
    let group = resolve_header_group(bp, ui, &page, false);
    if group == SteamHeaderGroup::Hidden {
        ui.ctx().data_mut(|data| data.insert_temp(contacts_id, HeaderStatusGate::default()));
        return false;
    }
    let suppressed = matches!(group, SteamHeaderGroup::OverlaySuppressed { .. });
    let mut appearance = appearance_for_header_group(group, &page, high_contrast);
    let launcher_root = steam_skin && !bp.in_game() && frame_ctx.viewport_id() == egui::ViewportId::ROOT;
    let page_title = launcher_controller_view_title(
        &page, group, launcher_root, bp.controller_view_chrome_active(),
    ).or_else(|| launcher_controller_overview_title(&page, group, launcher_root, &bp.focus));
    let paint_layout = if page == route_page && group == initial_group && page_title == initial_title
        && bp.search_osk_open == search_open_before {
        layout
    } else {
        let mut next = frame_layout(&page, group, page_title);
        adjust_launcher_search_field(bp, &frame_ctx, screen, s, &page, group, &mut next);
        next
    };
    let home_wifi_linked = register_right && !suppressed && page == route_page
        && group == initial_group && bp.page_focus_epoch == visit
        && contacts.visible(Status::Wifi).is_some();
    let home_battery_linked = register_right && !suppressed && page == route_page
        && group == initial_group && bp.page_focus_epoch == visit
        && contacts.visible(Status::Battery).is_some();
    if suppressed || page != route_page || group != initial_group || !register_right
        || bp.page_focus_epoch != visit || paint_layout != layout
    {
        // The input pass can navigate before the final paint. Its former
        // geometry is not proof that the destination actually showed it.
        for action in HeaderStatusAction::ALL { contacts.retire(action); }
    }
    ui.ctx().data_mut(|data| data.insert_temp(contacts_id, contacts));
    appearance.expanded_search = matches!(paint_layout.live.map(|c| c.left), Some(Re5Left::Expanded));
    let search_active =
        (search_focused || (page == Page::Search && bp.search_osk_open)) && !suppressed;
    let reduced_motion = paint::is_reduced_motion_ctx(ui.ctx());
    if page == Page::Search && !suppressed {
        if page == route_page && bp.search_osk_open && appearance.expanded_search
            && bp.active && !bp.in_game()
        {
            use super::super::osk::{LauncherCaretField, LauncherCaretScope};
            let scope = LauncherCaretScope {
                field: LauncherCaretField::Search,
                owner: f.app.state.steam_id,
                login_epoch: f.app.state.launch_epoch,
                visit: bp.page_focus_epoch,
            };
            let rect = paint_layout.search_rect;
            let scale = paint_layout.status_unit;
            let clip = expanded_search_editor_clip(ui.painter(), rect, scale);
            // Parent chrome remains disabled: this one path only moves the
            // existing ordinary editor's caret, and never invokes top_search_hit.
            if let Some(at) = bp.osk.launcher_caret_release(ui, scope, &bp.query, clip, scale, f.now) {
                let text_scale = header_label_unit(&paint_layout, scale);
                let caret = expanded_search_editor_caret_with_text(
                    ui.painter(), rect, scale, text_scale, &bp.query, bp.osk.caret, at,
                );
                bp.osk.apply_launcher_caret(ui.ctx(), caret);
            }
        }
        appearance.search_page_input = true;
        appearance.search_has_query = !bp.query.is_empty();
        appearance.search_caret = bp.osk.caret;
        appearance.search_selected_all = bp.osk.selected_all;
        appearance.search_show_caret =
            search_active && (reduced_motion || (f.now * 2.0).fract() < 0.55);
        if search_active && !reduced_motion {
            ui.ctx().request_repaint_after(std::time::Duration::from_millis(500));
        }
        if bp.search_osk_open {
            restore_covered_status_ink(ui);
        }
    }

    // A route/focus change must be reflected in this same frame. Search uses its
    // active light field immediately; drawers keep the icon but register no hit.

    let retain_status_focus = !suppressed && page == route_page && group == initial_group
        && bp.page_focus_epoch == visit && paint_layout == layout;
    let current = bp.focus.current;
    let dl_focused = retain_status_focus && dl_focused && current == Some(top_download_id());
    let bell_focused = retain_status_focus && bell_focused && current == Some(top_bell_id());
    let avatar_focused = retain_status_focus && avatar_focused && current == Some(top_avatar_id());
    let focus_cell = retain_status_focus.then(|| {
        status_focus.filter(|(id, _)| current == Some(*id)).map(|(_, rect)| rect)
            .or(voice_focused.filter(|_| current == Some(top_voice_id())))
            .or(connection_focused.filter(|_|current==Some(connection_id)))
            .or(gear_focused.filter(|_| current == Some(top_settings_id())))
    }).flatten();
    let focus_in_bar = !suppressed
        && (search_active || dl_focused || bell_focused || avatar_focused || focus_cell.is_some());
    let raw_bg_opacity = if focus_in_bar {
        1.0
    } else {
        (bp.header_bg_opacity / super::super::DEFAULT_HEADER_BG_OPACITY).clamp(0.0, 1.0)
    };
    let opaque = group.is_opaque_backdrop(high_contrast);
    // Uncovered Settings keeps a transparent header to y=0 over its two-column
    // backdrop (#2B2D33 rail | #1A1C21 content) unless focus enters the top bar.
    let uncovered_settings = matches!(
        group,
        SteamHeaderGroup::ScrollFade { left: SteamHeaderLeftSlot::HiddenOverTwoColumnRail }
    ) && matches!(page, Page::Settings)
        && !opaque
        && !focus_in_bar;
    // Library draws its own continuous backplate and clips its scrolling grid
    // below the header. At rest the CSS header and search wrapper are clear,
    // so applying the generic half-black band here darkens the same material
    // twice. Keep the focused header, overlays and high-contrast opaque path.
    let uncovered_library = steam_skin
        && matches!(page, Page::Tab(Tab::Library))
        && !opaque && !suppressed && !focus_in_bar;
    let bg_opacity = if uncovered_settings || uncovered_library { 0.0 } else { raw_bg_opacity };

    // Keep the independently observed signal, never inferred from Steam.
    let wifi_strength = header_wifi.strength();

    let me = super::super::settings::account_avatar_snapshot(&f.app.state, f.app.demo,
        bp.pin_modal_open() || f.app.login.cancelling || f.app.login.signing_in.is_some())
        .and_then(|(_, persona)| persona);
    let initials: String = me
        .map(|m| m.name.trim())
        .filter(|name| !name.eq_ignore_ascii_case(f.app.state.account.trim()))
        .and_then(|name| name.chars().next())
        .map(|c| c.to_uppercase().to_string())
        .unwrap_or_default();
    let presence = header_presence(&f.app.state);
    let download_summary = dl_summary.map(|summary| HeaderDownload::Task {
        phase: summary.phase,
        progress: download_amount.as_ref().map(|(fraction, label)| (*fraction, label.as_str())),
    });
    // A bounded retired failure needs one exact removal deadline, not
    // 1Hz polling. A persistent live Failed is static until real events.
    // Do not wake a hidden/clipped header; the next real visit reads anew.
    if ui.is_visible() && paint_layout.download_rect.is_some_and(|rect|rect.intersect(ui.clip_rect()).is_positive())
        && let Some(remaining)=dl_summary.and_then(|summary|
            summary.current_failure_remaining(f.app.state.steam_id,std::time::Instant::now()))
    {
        ui.ctx().request_repaint_after(remaining.max(std::time::Duration::from_millis(1)));
    }
    let placeholder = (appearance.expanded_search && (page != Page::Search || bp.query.is_empty()))
        .then(|| i18n::steam_loc_or("#SearchPlaceholder", "Search for games or profiles..."));
    let search_text = if page == Page::Search && !bp.query.is_empty() {
        bp.query.as_str()
    } else {
        placeholder.as_deref().unwrap_or("")
    };
    let state = TopBarState {
        bg_opacity,
        opaque,
        page_title,
        search_focused: search_active,
        home_edge_search: false,
        search_placeholder: search_text,
        download_summary,
        download_focused: dl_focused && !suppressed,
        unread_notifications: unread,
        bell_focused: bell_focused && !suppressed,
        recording,
        bluetooth,
        wifi_strength,
        battery_percent,
        battery_charging,
        clock_text: &clock_text,
        avatar_initials: &initials,
        presence,
        avatar_focused: avatar_focused && !suppressed,
        skip_avatar_fill: true,
    };

    if !state.opaque && let Page::Game(app_id) = page {
        paint_detail_blur(ui, paint_layout.bar_rect, app_id, state.bg_opacity);
    }

    if suppressed { restore_covered_status_ink(ui); }

    let p = ui.painter().clone();
    if uncovered_settings && paint_layout.bar_rect.is_positive() {
        // Extend Settings' left rail (#2B2D33) and right pane (#1A1C21) cleanly to y=0
        // across the unified reserved header band (zero 17px `full_top_band` seam).
        let rail_scale = standard_chrome_s
            .filter(|_| text_factor <= 1.0)
            .and_then(|_| {
                super::settings_paint::launcher_shell_metrics(
                    screen,
                    f.view,
                    s,
                    ui.ctx().pixels_per_point(),
                    f.app.prefs.bigpicture_scale,
                    1.06,
                )
            })
            .map_or(s, |m| m.rail_scale);
        let (rail, pane) = super::settings_paint::settings_chrome_columns(
            ui.ctx(), paint_layout.bar_rect,
            super::settings_paint::rail_width(paint_layout.bar_rect.width(), rail_scale),
        );
        super::settings_paint::paint_columns(
            &p.with_clip_rect(p.clip_rect().intersect(paint_layout.bar_rect)),
            rail,
            pane,
        );
    }

    let status_ink = paint_top_bar_with_radio_and_full(
        &p, &paint_layout, &state, appearance, None, header_wifi, battery_full,
    );
    let clock_painted = page == route_page && bp.page_focus_epoch == visit
        && painted_clock_visible(&p, paint_layout.bar_rect.intersect(screen), status_ink.clock, state.clock_text);
    if steam_skin && !suppressed && paint_layout.live.is_some() {
        expose_painted_header_clock(
            ui, paint_layout.bar_rect.intersect(ui.clip_rect()).intersect(screen),
            status_ink.clock, state.clock_text,
        );
    }
    if let Some((response, rect, phase, detail)) = download_link_label {
        let still_current = register_right && !suppressed && page == route_page && group == initial_group
            && bp.page_focus_epoch == visit && paint_layout == layout
            && f.app.state.steam_id == owner && f.app.state.launch_epoch == connection_transport;
        let _ = expose_download_header_link(ui, &paint_layout, screen, rect, &response,
            phase, detail.as_deref(), state.download_summary, still_current);
    }
    paint_header_battery_mark(&p, &paint_layout, battery);
    if launcher_root && ui.is_visible() && !suppressed {
        let mut header = paint_layout.bar_rect;
        if paint_layout.search_rect.is_positive() {
            header = header.union(paint_layout.search_rect);
        }
        let clipped = header.intersect(ui.clip_rect());
        publish_launcher_toast_header(ui.ctx(), clipped);
        crate::shell::set_launcher_notice_header(ui.ctx(), clipped);
    }
    let animate_activity = !reduced_motion && !high_contrast && !suppressed && ui.is_visible() && ui.is_enabled();
    let activity_ink = paint_header_activity_badges(
        &p, &paint_layout, cloud, recording_save, f.now, animate_activity, high_contrast,
    );
    if activity_ink.pending_visible && animate_activity {
        // Only the visible real pending badges request a bounded animation wake.
        ui.ctx().request_repaint_after(std::time::Duration::from_millis(150));
    }
    if let Some((anchor, detail, contact)) = rate_tip
        && register_right && !suppressed && page == route_page && group == initial_group
        && bp.page_focus_epoch == visit
        && header_activity_allows_rate_detail(
            activity_ink, ui.input(|i| i.pointer.hover_pos()),
            bp.focus.current == Some(top_download_id()), contact,
        )
        && paint_layout.download_rect.and_then(|rect| visible_header_target(
            rect, paint_layout.bar_rect, paint_layout.bar_rect.intersect(ui.clip_rect()).intersect(screen)))
            == Some(anchor)
        && !ui.ctx().will_discard()
    {
        let _ = paint_capsule_rate_detail(ui.ctx(), screen, anchor, paint_layout.bar_rect, chrome_s, &detail);
    }
    if !suppressed && ui.is_enabled() && paint_layout.live.is_some() {
        let _ = expose_header_activity(ui, paint_layout.bar_rect, activity_ink, cloud);
        let download_label = dl_summary.filter(|d| d.focus_target().is_none())
            .map(|d| capsule_status(d.phase));
        let bluetooth_label = header_bluetooth_reading(bluetooth);
        let wifi_label = (!home_wifi_linked).then(|| header_wifi_reading(header_wifi));
        let battery_label = (!home_battery_linked).then(|| header_battery_reading(battery)).flatten();
        for (cell, key, label) in [
            (paint_layout.recording_rect, "bp-header-recording-state", recording_header_label(recording)),
            (paint_layout.download_rect, "bp-header-download-state", download_label),
            (paint_layout.bt_rect, "bp-header-bluetooth-state", bluetooth_label.as_deref()),
            (Some(paint_layout.wifi_rect), "bp-header-wifi-state", wifi_label.as_deref()),
            (paint_layout.battery_rect, "bp-header-battery-state", battery_label.as_deref()),
        ] {
            if let Some((rect, label)) = cell.zip(label) {
                // Static status label only; no new button, focus item, speech
                // priority or action. Existing Home/download links keep ownership.
                let _ = expose_passive_header_status(ui, paint_layout.bar_rect, rect, key, label);
            }
        }
    }
    if !f.app.demo && !suppressed
        && let Some(label) = shell_label.as_deref()
        && let Some(rect) = paint_steam_connection_reason(&p, &paint_layout, label)
    {
        let linked = connection_link.filter(|_| {
            page == route_page && group == initial_group && bp.page_focus_epoch == visit
        });
        let _ = expose_passive_connection_reason(ui, rect, linked, label);
    }
    if let Some(rect) = focus_cell {
        let inset = (paint_layout.status_unit * 2.0).min(rect.width().min(rect.height()) * 0.15);
        p.with_clip_rect(rect).rect_stroke(
            rect.shrink(inset),
            primitives::corner_radius(4.0 * paint_layout.status_unit),
            Stroke::new(paint_layout.status_unit.max(1.0), SpPalette::HIGH_EMPHASIS),
            StrokeKind::Inside,
        );
    }
    if voice_link.is_some_and(|l| l.incoming)
        && let Some(r) = paint_layout.live.and_then(|c| c.party)
    {
        // Static, non-identifying incoming marker. No caller name or avatar.
        let u = paint_layout.status_unit.min(r.width().min(r.height()) / 15.0);
        p.with_clip_rect(r).circle_filled(r.right_top() + vec2(-5.0, 5.0)*u,
            2.5*u, SpPalette::BATTERY_LOW_YELLOW);
    }
    if let Some(r) = paint_layout.live.and_then(|c| c.chat) {
        let side = (24.0 * paint_layout.status_unit).min(r.height()).min(r.width());
        let ink = Rect::from_center_size(r.center(), vec2(side,side));
        let person = dm_sender.and_then(|id|f.app.state.personas.get(&id));
        let painted = person.and_then(|m| m.avatar_hash.as_deref())
            .filter(|h| !h.is_empty() && !h.bytes().all(|c| c == b'0'))
            .is_some_and(|h| w::paint_cover(ui, ink, &model::art::avatar_full(Some(h)), CornerRadius::ZERO));
        if !painted {
            let initial: String = person.and_then(|p|p.name.chars().next()).into_iter().collect();
            paint_avatar_fallback(&p, ink, &initial, paint_layout.status_unit);
        }
    }

    // Paint real square 32 CSS px avatar texture + 3px right presence strip unconditionally.
    let avatar_url = me
        .and_then(|m| m.avatar_hash.as_deref())
        .filter(|hash| !hash.is_empty() && !hash.bytes().all(|byte| byte == b'0'))
        .map(|hash| model::art::avatar_full(Some(hash)));
    let av_rect = paint_layout.avatar_rect;
    if av_rect.is_positive() {
        let cr = CornerRadius::ZERO;
        if !avatar_url.as_deref().is_some_and(|url| w::paint_cover(ui, av_rect, url, cr)) {
            paint_avatar_fallback(&p, av_rect, &initials, av_rect.width() / RE5_AVATAR_SIDE);
        }
        paint_avatar_presence_border(&p.with_clip_rect(paint_layout.bar_rect), av_rect, presence, paint_layout.status_unit, true);
    }
    clock_painted
}

// ---------- Pure Bottom Action Bar Geometry & Painter (headlessly unit-testable) ----------


/// Logical layout gate shared by the semantic footer and its keyboard-only F9 menu.
/// Compute a readable logical unit; actual translated labels are measured before painting.
pub(in crate::bigpicture) fn gap6_keyboard_unit(bp: &mut BigPicture, ui: &Ui, screen: Rect, scale: f32, keyboard: bool) -> Option<f32> {
    let eligible = keyboard && !bp.in_game() && bp.is_steam_skin()
        && !bp.launch_dialog && !footer_cover_owns_input(bp, ui.ctx())
        && bp.menu.as_ref().is_none_or(|m| m.gap6_main_root()) && bp.quick_access.is_none()
        && bp.library_filter_drawer.is_none() && !bp.cloud_conflict.is_open()
        && !bp.activate_product.is_open() && !bp.pin_modal_open() && !bp.osk_open()
        && bp.shortcut_picker.is_none() && !super::super::settings::settings_dropdown_visible(bp)
        && ui.is_enabled() && !bp.settings.ensure_accessibility_loaded().high_contrast;
    if !eligible || !primitives::rect_is_finite(screen) || !scale.is_finite() || scale <= 0.0 {
        return None;
    }
    // Derive the keyboard bar unit from the same root-calibrated reserved footer
    // height across Home/Library/Detail, normalizing physical DPR so 1080p at
    // 1.42x/2.0x keeps identical physical proportions to 1080p @ 1.0x.
    let ppp = ui.ctx().pixels_per_point();
    let dpr = if ppp.is_finite() && ppp > 0.0 { ppp } else { 1.0 };
    let bar_h = reserved_footer_height(bp, ui, screen, scale);
    footer_flow::unit(screen.width() * dpr, bar_h * dpr, paint::MIN_HIT_TARGET_PX)
        .map(|unit_px| unit_px / dpr)
}

fn detail_row_footer_select(bp: &BigPicture, ui: &Ui, page: &Page) -> Option<bool> {
    let Page::Game(app) = *page else { return None; };
    if inferred_footer_covered_above_picker(bp, ui)
        || active_overlay_kind(bp, ui, page) != SteamOverlayKind::None
    { return None; }
    super::detail::action_row_footer_select(bp, ui.ctx(), app)
}

fn apply_detail_row_footer_select(hints: &mut Vec<(Press, String)>, select: Option<bool>) {
    if select == Some(false) {
        hints.retain(|(press, _)| *press != Press::A);
    }
}

fn apply_cancel_download_footer_select(
    hints: &mut Vec<(Press, String)>,
    buttons_visible: Option<bool>,
) {
    if buttons_visible != Some(true) {
        hints.retain(|(press, _)| *press != Press::A);
    }
}

#[test]
fn w52_detail_footer_changes_only_select_at_a_retired_action_row() {
    let original = vec![(Press::Guide, "menu".to_owned()), (Press::Start, "options".to_owned()),
        (Press::A, "select".to_owned()), (Press::B, "back".to_owned())];
    for availability in [None, Some(true), Some(false)] {
        let mut hints = original.clone();
        apply_detail_row_footer_select(&mut hints, availability);
        let expected = original.iter().filter(|(press, _)| availability != Some(false) || *press != Press::A)
            .cloned().collect::<Vec<_>>();
        assert_eq!(hints, expected);
    }
}

// Both live Library drawers accept Guide before their own A/B input in
// ROOT. This is a footer admission only: unlike overlay_shows_menu_prompt
// it does not alter the modal material or grant any new input path.
fn library_drawer_menu_prompt(bp: &BigPicture, ui: &Ui, page: &Page) -> bool {
    bp.active && bp.is_steam_skin() && !bp.in_game()
        && *page == Page::Tab(Tab::Library) && bp.library_filter_drawer.as_ref()
            .is_some_and(|drawer| drawer.is_sort_menu() || drawer.cancels(Press::X))
        && bp.menu.is_none() && bp.quick_access.is_none() && bp.game_gear_menu.is_none()
        && bp.force_quit.is_none()
        && bp.shortcut_picker.is_none() && !bp.cloud_conflict.is_open()
        && !bp.activate_product.is_open() && !bp.pin_modal_open()
        && !bp.launch_dialog && !bp.launch_modal_owns_input()
        && !footer_cover_owns_input(bp, ui.ctx())
        && !super::super::settings::settings_dropdown_visible(bp)
        && !super::super::settings::quick_chat_host::fenced(ui.ctx())
        && !super::super::input::menu_chords::modal_fenced(ui.ctx())
        && !super::game_menus::private_beta_input_fenced(ui.ctx())
        && ui.is_enabled() && ui.is_visible() && super::super::handoff::focused(ui.ctx())
}

fn library_drawer_keyboard_cap(pair: Option<&super::super::input::menu_chords::MenuChords>) -> &'static str {
    use super::super::input::menu_chords::Which;
    // Shift+Tab is the reference chord, but it is user-configurable. Never
    // advertise it if it is unbound/replaced or the current root cannot
    // admit that chord. The existing physical Home -> Guide remains valid.
    if pair.is_some_and(|p| p.valid()
        && p.get(Which::Guide).is_some_and(|chord| chord.label() == "Shift+Tab"))
    { "Shift+Tab" } else { "Home" }
}

fn live_library_drawer_keyboard_cap(bp: &BigPicture, ui: &Ui, f: &Frame<'_>,
    page: &Page) -> &'static str {
    let ctx = ui.ctx();
    let owner = (library_drawer_menu_prompt(bp, ui, page)
        && !f.app.demo && !f.app.exiting && f.app.state.playing.is_none()
        && f.app.state.launching.is_none() && ctx.viewport_id() == egui::ViewportId::ROOT
        && !ctx.egui_wants_keyboard_input())
        .then(|| crate::app::ScreenshotUiScope::current(&f.app.state)).flatten();
    let current = owner.map(|owner| f.app.prefs.menu_chord_view(Some(owner)));
    library_drawer_keyboard_cap(current.as_ref().map(|view| &view.pair))
}

fn keyboard_menu_chord_label(
    pair: Option<&super::super::input::menu_chords::MenuChords>,
) -> Option<String> {
    use super::super::input::menu_chords::Which;
    pair.filter(|pair| pair.valid())
        .and_then(|pair| pair.get(Which::Guide))
        .filter(|chord| chord.fixed_conflict().is_none())
        .map(|chord| chord.label())
}

fn properties_keyboard_menu_glyph(
    pair: Option<&super::super::input::menu_chords::MenuChords>,
) -> SteamGlyph {
    keyboard_menu_chord_label(pair)
        .as_deref().and_then(SteamGlyph::key_chord)
        .unwrap_or(SteamGlyph::KeyCap("Home"))
}

fn home_keyboard_menu_chord(
    bp: &BigPicture, ui: &Ui, owner: Option<crate::app::ScreenshotUiScope>,
) -> Option<String> {
    // Reuse the route actually observed by input instead of advertising a
    // saved chord while a different root, drawer or private editor owns it.
    if !bp.active || !bp.is_steam_home_page() || !ui.is_enabled() || !ui.is_visible()
        || bp.menu.as_ref().is_some_and(|menu| !menu.gap6_main_root())
        || bp.quick_access.is_some() || bp.library_filter_drawer.is_some()
        || bp.game_gear_menu.is_some() || bp.force_quit.is_some()
        || bp.shortcut_picker.is_some() || bp.launch_dialog || bp.launch_modal_owns_input()
        || bp.pin_modal_open() || bp.cloud_conflict.is_open() || bp.activate_product.is_open()
        || footer_cover_owns_input(bp, ui.ctx())
        || super::super::settings::settings_dropdown_visible(bp)
        || super::super::input::menu_chords::modal_fenced(ui.ctx())
        || ui.ctx().egui_wants_keyboard_input()
    {
        return None;
    }
    let pair = super::super::input::menu_chords::current_root_pair(ui.ctx(), owner?)?;
    keyboard_menu_chord_label(Some(&pair))
}

fn gap6_chord_span(chord: &str, separator: f32, text_width: impl Fn(&str) -> f32) -> f32 {
    chord.split('+').map(|cap| (text_width(cap) + 18.0).max(42.0))
        .reduce(|width, cap| width + separator + cap).unwrap_or(0.0)
}

fn live_properties_keyboard_menu_glyph(bp: &BigPicture, ui: &Ui, f: &Frame<'_>) -> SteamGlyph {
    let ctx = ui.ctx();
    let owner = (!f.app.demo && !f.app.exiting && f.app.state.playing.is_none()
        && f.app.state.launching.is_none() && !ctx.egui_wants_keyboard_input()
        && !bp.launch_modal_owns_input())
        .then(|| crate::app::ScreenshotUiScope::current(&f.app.state)).flatten();
    let view = owner.map(|owner| f.app.prefs.menu_chord_view(Some(owner)));
    properties_keyboard_menu_glyph(view.as_ref().map(|view| &view.pair))
}

fn draw_gap6_keyboard_footer(
    bp: &mut BigPicture, ui: &mut Ui, screen: Rect, page: &Page,
    (s, now, keyboard): (f32, f64, bool),
    library_menu_cap: Option<&'static str>, home_menu_chord: Option<&str>,
) -> bool {
    use footer_flow::Key;
    // Overlay owners still receive A/B/Guide from their existing input paths;
    // they must never reveal the covered grid's options or sort action.
    let sort = matches!(page, Page::Tab(Tab::Library))
        && bp.library_filter_drawer.as_ref().is_some_and(|d| d.is_sort_menu());
    let overlay = if let Some(gear) = &bp.game_gear_menu {
        if !gear.gap6_legend { return false; }
        true
    } else { bp.menu.is_some() || sort };
    let home = matches!(page, Page::Tab(Tab::Home));
    let library = matches!(page, Page::Tab(Tab::Library));
    if !(home || library || matches!(page, Page::Game(_))) { return false; }
    let profile = if sort {
        // Only a genuine keyboard edge/explicit keyboard preference gets keycaps;
        // the controller legend and other modals/OSK stay on their normal paths.
        if !keyboard || library_menu_cap.is_none() { return false; }
        super::library::w201_sort_chrome_unit(ui, screen, s)
    } else { gap6_keyboard_unit(bp, ui, screen, s, keyboard) };
    let Some(u) = profile else { return false; };
    let bar_h = reserved_footer_height(bp, ui, screen, s);
    let text_factor = if sort {
        1.0
    } else {
        header_text_factor(launcher_footer_text_factor(bp, ui.ctx()))
    };
    let key_h = (45.0 * u * text_factor).min(bar_h * 0.85);
    let max_font_size = (29.0 * u * text_factor)
        .min(key_h * (29.0 / 45.0))
        .min(bar_h * 0.56);
    let library_footer = if library && !overlay {
        if bp.library_search_open || !super::super::handoff::focused(ui.ctx()) { return false; }
        let Some(footer) = super::library::gap6_library_footer(ui, bp.steam_library_tab, bp.focus.current)
        else { return false; };
        Some(footer)
    } else { None };
    let (options, select) = if overlay { (false, true) } else if home {
        match bp.steam_home_navigation.footer_with_select(&bp.focus, ui.ctx()) {
            HomeFooter::Carousel { options } => (options, true),
            // No current Home action means no Enter ink or hit. It does not
            // retire the keyboard's independently routed Menu and Back.
            HomeFooter::CarouselWithoutSelect { options } => (options, false),
            // The contextual lower-tab footer also owns the shoulder hints.
            HomeFooter::LowerTabs | HomeFooter::LowerTabsWithoutSelect => return false,
        }
    } else if library {
        (library_footer.and_then(super::library::Gap6LibraryFooter::options).is_some(), true)
    } else { (true, true) };
    let bar = launcher_footer_rect(screen, bar_h);
    let p = ui.painter().with_clip_rect(bar);
    let home_chord = home.then_some(home_menu_chord).flatten();
    let command = |key| match key {
            Key::Menu => (home_chord.or(library_menu_cap).unwrap_or("Home"), t!("Menu"), Some(Press::Guide)),
            Key::Filter => ("F3", t!("Filters"), Some(Press::X)),
            Key::Sort => ("F4", t!("Sort by"), Some(Press::Y)),
            Key::Options => ("F9", t!("Options"), (!library).then_some(Press::Start)),
            Key::Select => ("Enter", t!("Select"), Some(Press::A)),
            Key::Back => ("Esc", t!("Back"), Some(Press::B)),
        };
    let filter_sort = library_footer.is_some_and(|footer| footer.filter_sort);
    let mut chosen = None;
    for step in [1.0_f32, 0.90, 0.80, 0.72, 0.64] {
        let candidate_font = w::font((max_font_size * step).max(1.0));
        let (separator, slots) = {
            let width = |v: &str| {
                p.layout_no_wrap(v.to_owned(), candidate_font.clone(), Color32::WHITE).size().x / u
            };
            let separator = width("+") + 8.0;
            let slots = footer_flow::fitted_slots(
                filter_sort,
                options,
                bar.width() / u,
                |key| {
                    let (cap, label, _) = command(key);
                    let cap_text = if key == Key::Menu && home_chord.is_some() {
                        gap6_chord_span(cap, separator, width) - 18.0 // fitted_slots adds the outer cap padding
                    } else {
                        width(cap)
                    };
                    (cap_text, width(label))
                },
            );
            (separator, slots)
        };
        if let Some(slots) = slots {
            chosen = Some((candidate_font, separator, slots));
            break;
        }
    }
    let Some((font, separator, slots)) = chosen else { return false; };
    let width = |v: &str| p.layout_no_wrap(v.to_owned(), font.clone(), Color32::WHITE).size().x / u;
    let odin = Some(if home { PageChrome::Home } else if library { PageChrome::Library } else { PageChrome::Detail });
    publish_footer_footprint(bp, ui, bar, text_factor);
    let scope = footer_action_scope(bp, ui.ctx());
    let detail_select = (!overlay).then(|| detail_row_footer_select(bp, ui, page)).flatten();
    if sort {
        // Measured bottom strip is near-neutral charcoal, not solid black.
        p.rect_filled(bar, CornerRadius::ZERO, Color32::from_gray(6));
    } else {
        let material = (library_footer.is_some()
            && bp.steam_library_tab == super::library::LibraryTab::Installed)
            .then_some(super::library_backplate_paint::paint_live_library_footer_glass as fn(&Painter, Rect));
        paint_footer_chrome_with_material(&p, bar, &[], GlyphFamily::Keyboard, s, overlay, home && !overlay,
            if overlay { None } else { odin }, material);
    }
    let cy = bar.center().y;
    let x = |v| screen.left() + v * u;
    let last = bp.flash.filter(|(_, at)| (0.0..0.3).contains(&(now - at))).map(|(press,_)| press);
    for (key,l,kw,tx,r) in slots {
        if key == Key::Select && !select { continue; }
        let detail_select_key = key == Key::Select && detail_select.is_some();
        if detail_select_key && detail_select == Some(false) { continue; }
        let (cap,label,press) = command(key);
        let key_rect = Rect::from_min_size(pos2(x(l), cy - key_h * 0.5), vec2(kw * u, key_h));
        let hit = Rect::from_min_max(pos2(x(l),bar.top()),pos2(x(r),bar.bottom()))
            .intersect(ui.clip_rect());
        if !hit.is_positive() { continue; }
        let label_rect=Align2::LEFT_CENTER.anchor_size(pos2(x(tx),cy),p.layout_no_wrap(label.to_owned(),font.clone(),Color32::WHITE).size());
        if !hit.expand(0.01).contains_rect(key_rect) || !hit.expand(0.01).contains_rect(label_rect) { continue; }
        // A touch beginning on this cap does not authorize a different tab,
        // game or newly exposed card at release, even if the label is unchanged.
        let target = library_footer.map(|footer| footer.interaction_id(key == Key::Options));
        let resp = (!detail_select_key).then(||
            ui.interact(hit, Id::unique(("w195-gap6-footer",&scope,cap,target)), Sense::click()));
        let active = resp.as_ref().is_some_and(egui::Response::is_pointer_button_down_on)
            || (press.is_some() && last==press);
        let ink = Color32::from_rgb(35,38,46);
        let draw_cap = |rect: Rect, text: &str| {
            p.rect_filled(rect, primitives::corner_radius(5.0*u),
                if active { Color32::from_rgb(180,210,237) } else { Color32::WHITE });
            p.with_clip_rect(hit.intersect(rect)).text(rect.center(), Align2::CENTER_CENTER,
                text, font.clone(), ink);
        };
        if key == Key::Menu && home_chord.is_some() {
            let mut left = key_rect.left();
            for (i, cap) in cap.split('+').enumerate() {
                if i > 0 {
                    p.with_clip_rect(hit).text(pos2(left + separator * u * 0.5, cy),
                        Align2::CENTER_CENTER, "+", font.clone(), Color32::WHITE);
                    left += separator * u;
                }
                let size = vec2((width(cap) + 18.0).max(42.0) * u, key_rect.height());
                draw_cap(Rect::from_min_size(pos2(left, key_rect.top()), size), cap);
                left += size.x;
            }
        } else {
            draw_cap(key_rect, cap);
        }
        p.with_clip_rect(hit).text(pos2(x(tx),cy), Align2::LEFT_CENTER, label,
            font.clone(), Color32::WHITE);
        // Name only the fully painted root Back response. This adds no target,
        // focus entry, or route and leaves the shared/overlay legend ownership alone.
        if key == Key::Back && !overlay && ui.is_enabled()
            && !footer_cover_owns_input(bp, ui.ctx())
            && let Some(response) = resp.as_ref()
        {
            response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, label));
        }
        if let Some(resp) = resp
            && !footer_cover_owns_input(bp, ui.ctx())
            && footer_fresh_click(ui, &resp, &scope, press, hit, (GlyphFamily::Keyboard, false))
            && bp.pointer_hint.is_none()
        {
            if let Some(press) = press { queue_footer_press(bp,ui.ctx(),&scope,press); }
            else if super::super::handoff::focused(ui.ctx())
                && let Some(footer) = super::library::gap6_library_footer(ui, bp.steam_library_tab, bp.focus.current)
                && Some(footer) == library_footer
                && let Some(id) = footer.options()
            {
                bp.open_game_gear_menu(id, now);
            }
            ui.ctx().request_repaint();
        }
    }
    true
}

fn editor_footer_keycap(page: &Page, press: Press, keyboard: bool) -> Option<&'static str> {
    if !keyboard { return None; }
    BigPicture::editor_footer_bindings(page)
        .iter()
        .find_map(|&(_, keycap, action)| (action == press).then_some(keycap))
}

/// Stateful Bottom Action Bar entry point called from `BigPicture::hint_bar()` when `self.is_steam_skin()`.
/// Builds contextual prompts per screen (ignoring Aurora raw text `left` strings so 0 keyboard strings leak).
fn add_launcher_guide_prompt(hints: &mut Vec<(Press, String)>, visible: bool) {
    if visible && !hints.iter().any(|(press, _)| *press == Press::Guide) {
        hints.insert(0, (Press::Guide, t!("Menu").into()));
    }
}

// A horizontal D-pad legend describes the actual range action. It is
// not a face-button Select and not an ambiguous footer tap-to-adjust.
fn settings_storage_edge_allowed(press: Press, ticket: Option<(bool, bool)>) -> bool {
    match (press, ticket) {
        (Press::X, Some((uninstall, _))) => uninstall,
        (Press::Y, Some((_, move_content))) => move_content,
        _ => false,
    }
}

fn settings_storage_keycap(press: Press, ticket: Option<(bool, bool)>, keyboard: bool)
    -> Option<&'static str> {
    if !keyboard || !settings_storage_edge_allowed(press, ticket) { return None; }
    match press { Press::X => Some("F3"), Press::Y => Some("F4"), _ => None }
}

fn apply_settings_storage_footer(hints: &mut Vec<(Press, String)>, ticket: Option<(bool, bool)>) {
    let Some((uninstall, move_content)) = ticket else { return; };
    hints.retain(|(press, _)| !matches!(press, Press::X | Press::Y));
    let mut at = hints.iter().position(|(press, _)| *press == Press::A || *press == Press::B)
        .unwrap_or(hints.len());
    if uninstall {
        hints.insert(at, (Press::X, t!("Uninstall").into()));
        at += 1;
    }
    if move_content {
        hints.insert(at, (Press::Y, t!("Move content").into()));
    }
}

fn apply_settings_scale_footer(hints: &mut Vec<(Press, String)>, steps: Option<(bool, bool)>, pad: bool) {
    let Some((left, right)) = steps else { return; };
    let Some(index) = hints.iter().position(|(press, _)| *press == Press::A) else { return; };
    if !left && !right {
        hints.remove(index);
        return;
    }
    let direction = if right { Dir::Right } else { Dir::Left };
    // Controller artwork identifies the horizontal pad. At an endpoint the
    // visible arrow qualifies that group to the one real stepping direction.
    let label = if pad && left != right {
        format!("{} {}", if left { "←" } else { "→" }, t!("Adjust"))
    } else {
        t!("Adjust").into()
    };
    hints[index] = (Press::Move(direction), label);
}

// Reader rails share the direction legend treatment, not the underlying
// Display/T scale state or any Select/pointer action.
fn apply_settings_reader_footer(hints:&mut Vec<(Press,String)>,steps:Option<(bool,bool)>,pad:bool){
    apply_settings_scale_footer(hints,steps,pad);
}

fn apply_settings_audio_footer(hints: &mut Vec<(Press, String)>, steps: Option<(bool, bool)>, pad: bool) {
    apply_settings_scale_footer(hints, steps, pad);
}

fn settings_rail_keycap(press: Press, steps: Option<(bool, bool)>, keyboard: bool) -> Option<&'static str> {
    if !keyboard || !matches!(press, Press::Move(Dir::Left | Dir::Right)) {
        return None;
    }
    match steps {
        Some((true, false)) => Some("←"),
        Some((false, true)) => Some("→"),
        _ => None,
    }
}

// The caller's explicit modal legends (including Settings Cancel) are
// distinct from a root legend inferred from its underlying Page. An OSK,
// launch popup or chord sheet has its own real actions, while an inactive
// Settings return frame must not republish the parent's retired shortcuts.
fn inferred_footer_covered(bp: &BigPicture, ui: &Ui, page: &Page) -> bool {
    if bp.is_lock_screen_active() || bp.guide_chord_sheet
        || super::super::system::power::critical_countdown_rect(ui.ctx()).is_some()
    {
        return true;
    }
    // Follow the actual priority: PIN/Cloud cover launch, launch covers
    // Activate; an OSK retained behind a foreground drawer is not its owner.
    if bp.pin_modal_open() || bp.cloud_conflict.is_open() {
        return false;
    }
    if bp.launch_dialog {
        return true;
    }
    if bp.activate_product.is_open() || bp.game_gear_menu.is_some() {
        return false;
    }
    let foreground_drawer = bp.quick_access.is_some() || bp.menu.is_some()
        || bp.library_filter_drawer.is_some() || bp.shortcut_picker.is_some();
    !foreground_drawer && (bp.osk_open() || super::super::settings::settings_dropdown_visible(bp)
        || (*page == Page::Settings && !ui.is_enabled()))
}

fn page_owns_footer_bindings(bp: &BigPicture, ui: &Ui, page: &Page) -> bool {
    !bp.in_game() && !footer_cover_owns_input(bp, ui.ctx())
        && active_overlay_kind(bp, ui, page) == SteamOverlayKind::None
}

fn inferred_footer_covered_above_picker(bp: &BigPicture, ui: &Ui) -> bool {
    footer_cover_owns_input(bp, ui.ctx()) || bp.launch_dialog || bp.pin_modal_open()
        || bp.cloud_conflict.is_open() || bp.activate_product.is_open()
        || bp.game_gear_menu.is_some() || bp.menu.is_some() || bp.quick_access.is_some()
        || bp.library_filter_drawer.is_some() || bp.shortcut_picker.is_some()
}

fn dropdown_footer_prompts(hints: &[(Press, String)], actual_picker: bool) -> Option<[(Press, String); 2]> {
    // mod.rs supplies B/Cancel to the real Settings picker before it paints.
    // Its capture_settings_dropdown owns physical A/confirm too. Do not
    // pretend the root footer can synthesize that A to an unknown option.
    (actual_picker && hints.len() == 1 && hints[0].0 == Press::B)
        .then(|| [(Press::A, t!("Select").to_owned()), hints[0].clone()])
}

pub(in crate::bigpicture) fn controller_view_footer_available(bp: &BigPicture, ui: &Ui) -> bool {
    bp.controller_view_chrome_active()
        && !footer_cover_owns_input(bp, ui.ctx())
        && !bp.launch_modal_owns_input()
        && !super::super::settings::quick_chat_host::fenced(ui.ctx())
        && active_overlay_kind(bp, ui, &bp.page()) == SteamOverlayKind::None
}

fn controller_view_footer_prompts() -> [(Press, String); 2] {
    // F6/F7 and context-sensitive LB/RB are displayed by the actual body.
    // There is no Guide/Menu route in this view.
    [(Press::A, t!("Select").into()), (Press::B, t!("Back").into())]
}

pub(in crate::bigpicture) fn draw_controller_view_footer(
    bp: &mut BigPicture, ui: &mut Ui, s: f32, screen: Rect, pad_mode: bool, now: f64,
) {
    if controller_view_footer_available(bp, ui) {
        draw_footer_items(bp, ui, s, screen, pad_mode, now, &controller_view_footer_prompts());
    }
}

pub(crate) fn draw_footer_bar(bp: &mut BigPicture, ui: &mut Ui, f: &Frame<'_>, screen: Rect) {
    let hints_mode = f.app.prefs.bigpicture_hints;
    let drawer_open =
        bp.menu.is_some() || bp.quick_access.is_some() || bp.library_filter_drawer.is_some();
    let conflict_open = bp.cloud_conflict.is_open();
    let activate_open = bp.activate_product.is_open();
    let pin_open = bp.pin_modal_open();
    let gear_open = bp.game_gear_menu.is_some();
    let page = bp.page();
    let cancel_download_open = is_cancel_download_page(&page);
    let other_modal_open = conflict_open || activate_open || pin_open || gear_open
        || properties_subsheet_open(bp, ui.ctx(), &page);
    let modal_open = other_modal_open || cancel_download_open;
    let osk_open = bp.osk_open();
    if inferred_footer_covered(bp, ui, &page) {
        let pad_mode = bp.effective_pad_mode(hints_mode);
        draw_footer_items(bp, ui, f.s, screen, pad_mode, f.now, &[]);
        return;
    }

    let back = if conflict_open || pin_open {
        t!("Cancel")
    } else if activate_open {
        if bp.activate_product.is_activated() {
            t!("Close")
        } else {
            t!("Cancel")
        }
    } else if let Some(gear) = &bp.game_gear_menu {
        gear.footer_back_label(i18n::language())
    } else if bp.library_filter_drawer.as_ref().is_some_and(|drawer| drawer.is_sort_menu()) {
        t!("Cancel")
    } else if bp.quick_access.is_some() {
        // The actual QAM's B also unwinds nested Help/report/preset pages.
        // Official QAM and its preset dropdown use Back, not a parent close.
        t!("Back")
    } else if let Some(menu) = &bp.menu {
        menu.back_label()
    } else if drawer_open || osk_open {
        t!("Close")
    } else if cancel_download_open {
        t!("Cancel")
    } else {
        t!("Back")
    };

    // On handheld Auto, a real contextual keyboard edge selects the keyboard
    // legend just as it does for the existing gap6 pages. Pad input restores it.
    let settings_body_footer = page == Page::Settings && !drawer_open && !modal_open && !osk_open
        && !footer_cover_owns_input(bp, ui.ctx()) && !bp.launch_dialog && bp.shortcut_picker.is_none();
    let storage_ticket = settings_body_footer.then(|| bp.settings_storage_footer(ui.ctx())).flatten();
    let editor_keyboard = (!BigPicture::editor_footer_bindings(&page).is_empty()
        || storage_ticket.is_some_and(|(x, y)| x || y))
        && !drawer_open && !modal_open && !footer_cover_owns_input(bp, ui.ctx())
        && !bp.launch_dialog && bp.shortcut_picker.is_none() && bp.gap6_keyboard_hints(hints_mode);
    let pad_mode = bp.effective_pad_mode(hints_mode) && !editor_keyboard;
    let home_menu_chord = (!modal_open && !osk_open)
        .then(|| home_keyboard_menu_chord(bp, ui, crate::app::ScreenshotUiScope::current(&f.app.state)))
        .flatten();
    let library_guide = library_drawer_menu_prompt(bp, ui, &page);
    let library_menu_cap = library_guide.then(|| live_library_drawer_keyboard_cap(bp, ui, f, &page));
    // This is the Power menu itself, not a confirmation or a retiring
    // drawer. Only this foreground menu receives the Guide dismissal hint.
    let power_guide = !bp.in_game() && !modal_open && !osk_open
        && !bp.launch_dialog && !bp.guide_chord_sheet && !bp.is_lock_screen_active()
        && bp.quick_access.is_none() && bp.library_filter_drawer.is_none()
        && bp.shortcut_picker.is_none() && !super::super::settings::settings_dropdown_visible(bp)
        && bp.menu.as_ref().is_some_and(|menu| menu.power_footer_guide_active());
    // The fixed keyboard legend has special real gear/sort/main-menu
    // branches; never use it for a different covered root (including QAM).
    let keyboard = bp.gap6_keyboard_hints(hints_mode);
    if !power_guide && !conflict_open && !activate_open && !pin_open
        && bp.quick_access.is_none() && !properties_subsheet_open(bp, ui.ctx(), &page)
        && draw_gap6_keyboard_footer(bp, ui, screen, &page,
            (f.s, f.now, keyboard),
            library_menu_cap, home_menu_chord.as_deref()) { return; }
    let hints = steam_page_footer_prompts(
        &page,
        drawer_open,
        modal_open,
        bp.shortcut_picker.is_some(),
        (screens::x_hint(bp), screens::y_hint(bp).or_else(|| screens::search_y_hint(bp, ui))),
        back,
        bp.is_steam_home_page().then(|| bp.steam_home_navigation.footer_with_select(&bp.focus, ui.ctx())),
    );
    #[cfg(target_os = "linux")]
    let hints = if let Page::Media(game) = &page {
        let covered = drawer_open || bp.shortcut_picker.is_some();
        let actions = screens::media::steam_footer_actions(bp, ui, f, *game);
        steam_media_footer_prompts_inner(covered, modal_open, actions, *game != 0, back)
    } else { hints };
    let mut hints = hints;
    apply_detail_row_footer_select(&mut hints, detail_row_footer_select(bp, ui, &page));
    if cancel_download_open && !drawer_open && !other_modal_open && !osk_open {
        apply_cancel_download_footer_select(
            &mut hints,
            screens::download_queue::cancel_modal_buttons_visible(ui.ctx()),
        );
    }
    let audio_steps = settings_body_footer.then(|| bp.settings_audio_footer_adjust(ui.ctx())).flatten();
    if settings_body_footer {
        // Use this same current-body ticket for both the pad caption and the painted keycap.
        apply_settings_audio_footer(&mut hints, audio_steps, pad_mode);
        apply_settings_storage_footer(&mut hints, storage_ticket);
        apply_settings_scale_footer(&mut hints, bp.settings_scale_footer_adjust(ui.ctx()), pad_mode);
        apply_settings_reader_footer(&mut hints,bp.settings_reader_footer_adjust(ui.ctx()),pad_mode);
        apply_settings_scale_footer(&mut hints,bp.settings_keyboard_footer_adjust(ui.ctx()),pad_mode);
    }
    if matches!(page, Page::Tab(Tab::Downloads)) && !bp.in_game() && !drawer_open && !modal_open
    {
        downloads_focused_footer(&mut hints, screens::download_footer(ui, f.app.state.steam_id, bp.focus.current));
    }
    let high_contrast = chrome_high_contrast(bp);
    let group = resolve_header_group(bp, ui, &page, false);
    // The renderer maps Guide to the live input family, not a fixed STEAM pill.
    // Do not loosen the separate background/overlay paint or focus gates.
    let properties_guide = ui.is_enabled() && ui.is_visible()
        && active_overlay_kind(bp, ui, &page) == SteamOverlayKind::None
        && properties_footer_menu_available(bp, ui.ctx(), &page);
    add_launcher_guide_prompt(
        &mut hints,
        properties_guide || power_guide || library_guide
            || overlay_shows_menu_prompt(bp, group, high_contrast),
    );

    if !drawer_open && !modal_open {
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        if let Some(select_idx) = hints.iter().position(|(p, _)| *p == Press::A) {
            if matches!(page, Page::Broadcasts(_, Some(_))) {
                hints[select_idx].1 = t!("Play / pause").into();
                hints.insert(select_idx, (Press::X, t!("Mute / unmute").into()));
            } else if let Some(Page::CommunityNews(
                _,
                screens::community_news::View::Article {
                    alternate,
                    revealed,
                    ..
                },
            )) = bp.stack.last()
            {
                if alternate.is_some() {
                    hints[select_idx].1 = if *revealed {
                        t!("Hide spoilers")
                    } else {
                        t!("Show spoilers")
                    }
                    .into();
                } else {
                    hints.remove(select_idx);
                }
            } else if matches!(
                bp.stack.last(),
                Some(
                    Page::Broadcasts(_, None)
                        | Page::CommunityNews(_, screens::community_news::View::Headlines(_))
                )
            ) && f.app.state.online()
            {
                hints.insert(select_idx, (Press::Y, t!("Refresh").into()));
            }
        }
    }

    let menu_glyph = if properties_guide && !pad_mode {
        Some(live_properties_keyboard_menu_glyph(bp, ui, f))
    } else {
        home_menu_chord.as_deref().and_then(SteamGlyph::key_chord)
            .or_else(|| library_menu_cap.map(SteamGlyph::KeyCap))
    };
    draw_footer_items_with_menu_cap(bp, ui, f.s, screen, pad_mode, f.now, &hints, menu_glyph, audio_steps);
}

use super::glyphs::PromptPresentation as FooterInputPresentation;

/// Stateful entry point called from `BigPicture::draw_hint_bar_items()` when `self.is_steam_skin()`
/// (covers `login.rs:578` and any explicit hint slice caller).
pub(crate) fn draw_footer_items(
    bp: &mut BigPicture,
    ui: &mut Ui,
    s: f32,
    screen: Rect,
    pad_mode: bool,
    now: f64,
    hints: &[(Press, String)],
) {
    draw_footer_items_with_menu_cap(bp, ui, s, screen, pad_mode, now, hints, None, None);
}

fn draw_footer_items_with_menu_cap(
    bp: &mut BigPicture,
    ui: &mut Ui,
    s: f32,
    screen: Rect,
    pad_mode: bool,
    now: f64,
    hints: &[(Press, String)],
    menu_glyph: Option<SteamGlyph>,
    audio_steps: Option<(bool, bool)>,
) {
    let steam_skin = bp.is_steam_skin();
    let high_contrast = chrome_high_contrast(bp);
    let standard_footer_s = launcher_footer_view_scale(bp, ui, screen, s, steam_skin, high_contrast);
    let footer_s = standard_footer_s.unwrap_or(s);
    let bar_h = reserved_footer_height(bp, ui, screen, s);
    let bar_rect = launcher_footer_rect(screen, bar_h);
    if !bar_rect.is_positive() { return; }
    let text_factor = launcher_footer_text_factor(bp, ui.ctx());
    publish_footer_footprint(bp, ui, bar_rect, text_factor);
    let presentation = FooterInputPresentation::capture(pad_mode, steam_skin, || {
        (
            super::super::input::active_pad_glyph_family(),
            super::super::input::swapped_ab(),
        )
    });
    let page = bp.page();
    let base_bindings = page_owns_footer_bindings(bp, ui, &page);
    let detail_select = detail_row_footer_select(bp, ui, &page);
    let picker = page == Page::Settings
        && super::super::settings::settings_dropdown_visible(bp)
        && !inferred_footer_covered_above_picker(bp, ui);
    let picker_prompts = dropdown_footer_prompts(hints, picker);
    let hints = picker_prompts.as_ref().map_or(hints, |items| items.as_slice());
    let storage_ticket = (base_bindings && page == Page::Settings)
        .then(|| bp.settings_storage_footer(ui.ctx())).flatten();
    let storage_page = base_bindings && bp.storage_shortcut_page();
    let scale_steps = base_bindings.then(|| bp.settings_scale_footer_adjust(ui.ctx())).flatten();
    let reader_steps=base_bindings.then(||bp.settings_reader_footer_adjust(ui.ctx())).flatten();
    let keyboard_rail_steps=base_bindings.then(||bp.settings_keyboard_footer_adjust(ui.ctx())).flatten();
    let rail_steps = audio_steps.or(scale_steps).or(reader_steps).or(keyboard_rail_steps);
    let keyboard_delete = base_bindings && ((page.library_field() && bp.library_search_open)
        || bp.profile.active_text_mut(&page).is_some());
    let flash_press = bp
        .flash
        .filter(|(_, at)| (0.0..0.3).contains(&(now - at)))
        .map(|(press, _)| press);
    let has_guide = hints.iter().any(|(p, _)| *p == Press::Guide);

    let hide_help_select = bp.focus_arbitrator.active_layer() == super::super::focus_arbitrator::ForegroundLayer::RightQam
        && bp.quick_access.as_ref().is_some_and(|qam| !qam.help_guide_allows_select_hint(ui.ctx()));
    #[cfg(target_os = "linux")]
    let media_f9 = base_bindings && !pad_mode && matches!(page, Page::Media(_));
    #[cfg(not(target_os = "linux"))]
    let media_f9 = false;
    let prompts: Vec<FooterPrompt<'_>> = hints
        .iter()
        .enumerate()
        // Omitting the prompt here removes both its ink and its footer hitbox.
        .filter(|(_, (press, _))| *press != Press::A || !hide_help_select)
        .map(|(idx, (press, label))| {
            let glyph = if !pad_mode && *press == Press::Guide && let Some(glyph) = menu_glyph {
                glyph
            } else if media_f9 && *press == Press::Start {
                // The media body owns F9, not the generic menu binding.
                SteamGlyph::KeyCap("F9")
            } else if let Some(keycap) = editor_footer_keycap(&page, *press, base_bindings && steam_skin && !pad_mode)
                .or_else(|| settings_storage_keycap(*press, storage_ticket, base_bindings && steam_skin && !pad_mode)) {
                SteamGlyph::KeyCap(keycap)
            } else if let Some(keycap) = settings_rail_keycap(*press, rail_steps, !pad_mode) {
                SteamGlyph::KeyCap(keycap)
            } else if !pad_mode && *press == Press::X && keyboard_delete {
                SteamGlyph::KeyCap("Backspace")
            } else {
                presentation.glyph(*press)
            };
            let align_left =
                matches!(press, Press::Guide) || (*press == Press::Start && !has_guide);
            FooterPrompt {
                glyph,
                label: label.as_str(),
                align_left,
                flashed: flash_press == Some(*press),
                hint_index: idx,
            }
        })
        .collect();

    let group = resolve_header_group(bp, ui, &page, false);
    let appearance = appearance_for_header_group(group, &page, high_contrast);
    let translucent_overlay_footer = overlay_shows_menu_prompt(bp, group, high_contrast);
    let opaque = match group {
        SteamHeaderGroup::ScrollFade { .. } | SteamHeaderGroup::OpaqueBlack { .. } | SteamHeaderGroup::Hidden => {
            high_contrast || (matches!(page, Page::GameManage(_)) && bp.in_game())
        }
        SteamHeaderGroup::OverlaySuppressed { .. } => {
            if translucent_overlay_footer {
                high_contrast
            } else {
                true
            }
        }
    };
    let home = !high_contrast
        && group == (SteamHeaderGroup::ScrollFade { left: SteamHeaderLeftSlot::HomeIcon });
    let p = ui.painter().with_clip_rect(screen);
    let library_material = (matches!(page, Page::Tab(Tab::Library))
        && matches!(group, SteamHeaderGroup::ScrollFade { .. })
        && !opaque
        && bp.steam_library_tab == super::library::LibraryTab::Installed
        && !bp.library_search_open)
        .then_some(super::library_backplate_paint::paint_live_library_footer_glass as fn(&Painter, Rect));
    let hit_rects = paint_footer_chrome_with_text(
        &p,
        bar_rect,
        &prompts,
        presentation.family,
        footer_s,
        opaque,
        home,
        appearance,
        library_material,
        text_factor,
    );

    if !ui.is_enabled() || footer_cover_owns_input(bp, ui.ctx()) { return; }
    let owner = footer_action_scope(bp, ui.ctx());
    let min_target = (44.0 * footer_s).max(paint::MIN_HIT_TARGET_PX);
    for (i, &(hint_index, _)) in hit_rects.iter().enumerate() {
        let Some((press, label)) = hints.get(hint_index) else {
            continue;
        };
        // The picker accepts physical Select through its own current focus
        // and batch. This root chrome has no option identity or presentation
        // receipt, so its informational A glyph must not synthesize a click.
        // The controller view's focus/phase-bound body also owns Select.
        // Its A glyph is informational; direct row touch remains available.
        // The Detail row also consumes only the actual settled A/Enter
        // edge. A footer click has no current action-row admission ticket.
        if (picker_prompts.is_some() || controller_view_footer_available(bp, ui)
            || detail_select.is_some()) && *press == Press::A { continue; }
        if *press == Press::Guide && !owner.allows(Some(*press)) { continue; }
        // The D-pad badge indicates direction(s). A single footer click
        // cannot choose left vs right or acquire an audio route ticket.
        // The actual slider track retains its native pointer interaction.
        if base_bindings && matches!(press, Press::Move(Dir::Left | Dir::Right))
            && (rail_steps.is_some() || bp.settings_audio_footer_adjust(ui.ctx()).is_some()) { continue; }
        // Storage's touch footer is just another request on this same fully
        // painted row and frame. No stale/hidden button may queue an X/Y edge.
        if storage_page && matches!(press, Press::X | Press::Y)
            && !settings_storage_edge_allowed(*press, bp.settings_storage_footer(ui.ctx()))
        { continue; }
        let hit = painted_footer_hit(&hit_rects, i, bar_rect, ui.clip_rect(), min_target);
        if !hit.is_positive() { continue; }
        let id = Id::unique(("bp-steam-footer", &owner, hint_index, label));
        let id = if !pad_mode && *press == Press::Guide && bp.is_steam_home_page() {
            menu_glyph.map_or(id, |glyph| id.with(glyph))
        } else {
            id
        };
        let resp = ui.interact(hit, id, Sense::click());
        // Compact captions keep their actual localized semantics, never
        // discover or infer a Press from the abbreviated ink.
        if !label.is_empty() {
            resp.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, ui.is_enabled(), label));
        }
        if footer_fresh_click(ui, &resp, &owner, Some(*press), hit, presentation.gesture_key())
            && bp.pointer_hint.is_none()
        {
            let edge=if bp.in_game() && *press == Press::Guide { Press::Start } else { *press };
            if !storage_page || !matches!(edge, Press::X | Press::Y)
                || settings_storage_edge_allowed(edge, bp.settings_storage_footer(ui.ctx()))
            {
                queue_footer_press(bp,ui.ctx(),&owner,edge);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn w52_scale_footer_preserves_real_select_and_qualifies_one_way_adjust() {
        let base = [(Press::A, "Select".to_owned()), (Press::B, "Back".to_owned())];
        for pad in [true, false] {
            let mut hints = base.to_vec();
            apply_settings_scale_footer(&mut hints, None, pad);
            assert_eq!(hints, base);
            for (steps, direction, arrow) in [((true, false), Dir::Left, '←'),
                ((false, true), Dir::Right, '→')]
            {
                let mut hints = base.to_vec();
                apply_settings_scale_footer(&mut hints, Some(steps), pad);
                assert_eq!([hints[0].0, hints[1].0], [Press::Move(direction), Press::B]);
                assert_eq!(hints[0].1.starts_with(arrow), pad);
            }
            let mut hints = base.to_vec();
            apply_settings_scale_footer(&mut hints, Some((false, false)), pad);
            assert_eq!(hints.as_slice(), &base[1..]);
        }
    }

    #[test]
    fn w52_reader_adjust_legend_has_only_current_directions_and_preserves_other_controls(){
        let base=[(Press::Guide,"Menu".to_owned()),(Press::X,"Other action".to_owned()),
            (Press::A,"Select".to_owned()),(Press::B,"Back".to_owned())];
        for pad in [false,true]{
            let mut hints=base.to_vec();
            apply_settings_reader_footer(&mut hints,None,pad);
            assert_eq!(hints,base);
            for (steps,dir,arrow) in [((true,true),Dir::Right,None),
                ((true,false),Dir::Left,Some('←')),((false,true),Dir::Right,Some('→'))]{
                let mut hints=base.to_vec();
                apply_settings_reader_footer(&mut hints,Some(steps),pad);
                assert_eq!(hints.iter().map(|(press,_)|*press).collect::<Vec<_>>(),
                    vec![Press::Guide,Press::X,Press::Move(dir),Press::B]);
                let label=&hints[2].1;
                assert!(label.ends_with(t!("Adjust")));
                if pad{assert_eq!(label.chars().next().filter(|c|matches!(*c,'←'|'→')),arrow);}
                else{assert_eq!(label,t!("Adjust"));}
            }
            let mut hints=base.to_vec();
            apply_settings_reader_footer(&mut hints,Some((false,false)),pad);
            assert_eq!(hints,vec![base[0].clone(),base[1].clone(),base[3].clone()]);
        }
    }

    #[test]
    fn w36_conflict_cover_keeps_live_status_but_does_not_borrow_page_footer_actions() {
        // A current cloud-review modal uses the same real OverlaySuppressed
        // contract as active_overlay_kind, not an invented global cloud flag.
        let page = Page::Tab(Tab::Library);
        let group = SteamHeaderGroup::resolve(SteamHeaderContext {
            page: &page, is_login: false, in_game_normal_play: false,
            controller_view_fullscreen: false, overlay: SteamOverlayKind::Modal,
        });
        let left = re5_left(&page, group, true, false, None);
        assert_eq!(left, Re5Left::Hidden);
        let layout = re5_header_layout_with_reason(
            Rect::from_min_size(pos2(13.0,7.0), vec2(560.0,360.0)),
            1.5, left,
            Re5Indicators { download: true, settings: true, battery: true,
                bluetooth: true, recording: true, bell: true, ..Default::default() },
            true, None,
        );
        assert!(!layout.search_rect.is_positive());
        assert!([layout.download_rect, layout.battery_rect, layout.bt_rect, layout.recording_rect,
            Some(layout.bell_rect)].into_iter().all(|r| r.is_some_and(|r| r.is_positive())));
        let covered = steam_page_footer_prompts(
            &page, false, true, false, (Some("Background filter".into()), Some("Background sort".into())),
            "Cancel review", None,
        );
        assert_eq!(covered.iter().map(|(p, _)| *p).collect::<Vec<_>>(), [Press::A, Press::B]);
        assert_eq!(covered[1].1, "Cancel review");
    }

    #[test]
    fn w46_root_footer_does_not_infer_parent_bindings_during_real_cover() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let mut bp = BigPicture::default();
        bp.stack.push(Page::Settings);
        let mut frame = ctx.run_ui(egui::RawInput::default(), |ui| {
            let page = bp.page();
            assert!(page_owns_footer_bindings(&bp, ui, &page));
            assert!(!inferred_footer_covered(&bp, ui, &page));
            bp.quick_access = Some(quick_access::QuickAccess::new(1.0, quick_access::Section::System));
            assert!(!page_owns_footer_bindings(&bp, ui, &page));
            assert!(!inferred_footer_covered(&bp, ui, &page), "QAM keeps its own legend");
            bp.quick_access = None;
            bp.launch_dialog = true;
            assert!(inferred_footer_covered(&bp, ui, &page));
            assert!(!page_owns_footer_bindings(&bp, ui, &page));
            bp.launch_dialog = false;
            bp.guide_chord_sheet = true;
            assert!(inferred_footer_covered(&bp, ui, &page));
            assert!(!page_owns_footer_bindings(&bp, ui, &page));
            bp.guide_chord_sheet = false;
            let mut retired = ui.new_child(egui::UiBuilder::new().max_rect(ui.max_rect()));
            retired.disable();
            assert!(inferred_footer_covered(&bp, &retired, &page),
                "Settings dropdown close frame has blocked background and no inferred parent legend");
            assert!(!inferred_footer_covered(&bp, ui, &page));
        });
        textures.finish(&mut frame);

        let supplied = [(Press::B, "Existing cancel".to_owned())];
        let picker = dropdown_footer_prompts(&supplied, true).unwrap();
        assert_eq!(picker[0], (Press::A, t!("Select").to_owned()));
        assert_eq!(picker[1], supplied[0]);
        assert!(dropdown_footer_prompts(&supplied, false).is_none());
        assert!(dropdown_footer_prompts(&picker, true).is_none());
        assert!(dropdown_footer_prompts(&[], true).is_none());
    }

    #[test]
    fn w52_footer_input_snapshot_tracks_hotplug_disconnect_and_keyboard() {
        // Every observation can change, just as the pad thread can publish a
        // disconnect immediately after the first load during footer painting.
        let mut observations = [
            (Some(GlyphFamily::PlayStation), true),
            (None, true),
            (Some(GlyphFamily::SteamDeck), false),
            (Some(GlyphFamily::Nintendo), true),
            (Some(GlyphFamily::Xbox), true),
            (None, false),
        ].into_iter();
        let mut observe = || observations.next().expect("one input observation per pad draw");
        let connected = FooterInputPresentation::capture(true, true, &mut observe);
        let disconnected = FooterInputPresentation::capture(true, true, &mut observe);
        let keyboard = FooterInputPresentation::capture(false, true, &mut observe);
        let replacement = FooterInputPresentation::capture(true, true, &mut observe);
        let nintendo = FooterInputPresentation::capture(true, true, &mut observe);
        let xbox = FooterInputPresentation::capture(true, true, &mut observe);
        let no_preference = FooterInputPresentation::capture(true, true, &mut observe);
        assert!(observations.next().is_none());

        // Check the first draw after the source is gone and a new pad acts:
        // the previous draw keeps both the old family and its physical labels.
        for (frame, family, swapped) in [
            (connected, GlyphFamily::PlayStation, true),
            (disconnected, GlyphFamily::Nintendo, false),
            (replacement, GlyphFamily::SteamDeck, false),
            (nintendo, GlyphFamily::Nintendo, true),
            (xbox, GlyphFamily::Xbox, true),
            (no_preference, GlyphFamily::Xbox, false),
        ] {
            assert_eq!(frame.gesture_key(), (family, swapped));
            assert_eq!(frame.glyph(Press::Guide), SteamGlyph::Steam);
            assert_eq!(frame.glyph(Press::A),
                if swapped { SteamGlyph::FaceBack } else { SteamGlyph::FaceConfirm });
            assert_eq!(frame.glyph(Press::B),
                if swapped { SteamGlyph::FaceConfirm } else { SteamGlyph::FaceBack });
            for dir in [Dir::Left, Dir::Right] {
                assert_eq!(frame.glyph(Press::Move(dir)), SteamGlyph::DpadHoriz);
            }
        }
        assert_ne!(disconnected.gesture_key(), nintendo.gesture_key(),
            "a live Nintendo pad and the Nintendo fallback differ in A/B ink");
        assert_eq!(keyboard.gesture_key(), (GlyphFamily::Keyboard, false));
        assert_eq!(keyboard.glyph(Press::Guide), SteamGlyph::KeyCap("Home"));
        assert_eq!(keyboard.glyph(Press::A), SteamGlyph::KeyCap("Enter"));
        assert_eq!(keyboard.glyph(Press::B), SteamGlyph::KeyCap("Esc"));
        for dir in [Dir::Left, Dir::Right] {
            assert_eq!(keyboard.glyph(Press::Move(dir)), SteamGlyph::KeyCap("\u{2190}/\u{2192}"));
        }

        // Direct non-Steam preview callers keep the existing fallback rule.
        let preview = FooterInputPresentation::capture(true, false,
            || (Some(GlyphFamily::PlayStation), true));
        assert_eq!(preview.gesture_key(), (GlyphFamily::Nintendo, true));
    }

    #[test]
    fn w46_footer_release_retires_same_rect_on_input_family_or_face_mapping_change() {
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 720.0));
        let hit = Rect::from_min_size(pos2(900.0, 600.0), vec2(120.0, 60.0));
        for (end, expected) in [((GlyphFamily::Xbox, false), true),
            ((GlyphFamily::Keyboard, false), false), ((GlyphFamily::Nintendo, false), false),
            ((GlyphFamily::Xbox, true), false)] {
            let ctx = egui::Context::default();
            let mut textures = crate::test_textures::FrameTextures::default();
            let bp = BigPicture::default();
            let scope = footer_action_scope(&bp, &ctx);
            let mut frame = |events, presentation| {
                let mut accepted = false;
                let mut out = ctx.run_ui(egui::RawInput {
                    screen_rect: Some(screen), events, ..Default::default()
                }, |ui| {
                    let response = ui.interact(hit, Id::unique("w46-footer-same-hit"), Sense::click());
                    accepted |= footer_fresh_click(ui, &response, &scope, Some(Press::A), hit, presentation);
                });
                textures.finish(&mut out);
                accepted
            };
            let edge = |pressed| vec![egui::Event::PointerMoved(hit.center()), egui::Event::PointerButton {
                pos: hit.center(), button: egui::PointerButton::Primary, pressed,
                modifiers: egui::Modifiers::NONE,
            }];
            let original = (GlyphFamily::Xbox, false);
            assert!(!frame(vec![], original));
            assert!(!frame(edge(true), original));
            assert_eq!(frame(edge(false), end), expected);
            assert!(!frame(vec![], end));
            assert!(!frame(edge(true), end));
            assert!(frame(edge(false), end), "a fresh gesture on the newly painted legend still works");
        }
    }

    #[test]
    fn w32_storage_footer_requires_current_ticket_and_distinct_uninstall_move() {
        let base = steam_page_footer_prompts(&Page::Settings, false, false, false,
            (None, None), t!("Back"), None);
        let mut hints = base.clone();
        apply_settings_storage_footer(&mut hints, None);
        assert_eq!(hints, base);
        for (x, y) in [(false, false), (true, false), (false, true), (true, true)] {
            let mut hints = base.clone();
            let ticket = Some((x, y));
            apply_settings_storage_footer(&mut hints, ticket);
            assert_eq!(hints.iter().filter(|(p, _)| *p == Press::X).count(), x as usize);
            assert_eq!(hints.iter().filter(|(p, _)| *p == Press::Y).count(), y as usize);
            assert_eq!(settings_storage_keycap(Press::X, ticket, true), x.then_some("F3"));
            assert_eq!(settings_storage_keycap(Press::Y, ticket, true), y.then_some("F4"));
            assert_eq!(settings_storage_keycap(Press::Y, ticket, false), None);
            assert!(hints.iter().any(|(p, _)| *p == Press::B));
        }
        assert!(!settings_storage_edge_allowed(Press::X, None));
        assert!(!settings_storage_edge_allowed(Press::Y, Some((true, false))));
    }

    #[test]
    fn w32_recording_check_is_neutral_on_real_lock_contention_but_clears_on_scope_revoke() {
        use super::super::super::system::recording::{RecordingScope, RecordingCapabilityReadback, RecordingReadbackPhase};
        let scope = RecordingScope { account: 7, app_id: 42, session: 3, output: "internal".into() };
        let mgr = std::sync::Mutex::new(());
        let lock = mgr.lock().unwrap();
        assert_eq!(HeaderRecording::scoped_readback(Some(&scope), Some(&mgr), |_, _| panic!("must not read while busy")),
            HeaderRecording::Checking);
        assert!(HeaderRecording::Checking.is_visible());
        assert_eq!(HeaderRecording::scoped_readback(None, Some(&mgr), |_, _| panic!("revoked")),
            HeaderRecording::Stopped);
        let invalid = RecordingScope { account: 0, ..scope.clone() };
        assert_eq!(HeaderRecording::scoped_readback(Some(&invalid), Some(&mgr), |_, _| panic!("invalid")),
            HeaderRecording::Stopped);
        drop(lock);
        assert_eq!(HeaderRecording::scoped_readback(Some(&scope), Some(&mgr), |_, _| Some(RecordingCapabilityReadback {
            phase:RecordingReadbackPhase::Healthy {started_unix_secs:1}, sealed_replay_ms:None })), HeaderRecording::Recording);
        assert_eq!(HeaderRecording::scoped_readback(Some(&scope), Some(&mgr), |_, _| None), HeaderRecording::Checking);
        assert_eq!(HeaderRecording::scoped_readback(Some(&scope), Some(&mgr), |_, _| Some(RecordingCapabilityReadback {
            phase:RecordingReadbackPhase::Idle, sealed_replay_ms:None })), HeaderRecording::Stopped);
        assert_eq!(HeaderRecording::scoped_readback::<()>(Some(&scope), None, |_, _| unreachable!()), HeaderRecording::Checking);
    }

    #[test]
    fn w30_audio_footer_adjust_preserves_other_actions_and_never_claims_select() {
        let base = steam_page_footer_prompts(&Page::Settings, false, false, false,
            (None, None), t!("Back"), None);
        assert!(base.iter().any(|(press, _)| *press == Press::A));
        let other: Vec<_> = base.iter().filter(|(press, _)| *press != Press::A).cloned().collect();
        let ctx = egui::Context::default();
        install_chrome_footer_test_fonts(&ctx);
        let mut textures = crate::test_textures::FrameTextures::default();

        for width in [560.0, 1280.0] {
            let screen = Rect::from_min_size(Pos2::ZERO, vec2(width, 800.0));
            let bar = launcher_footer_rect(screen, footer_height(screen, 1.0));
            // Switch both ways on the same context, including return from an invalid ticket.
            for family in [GlyphFamily::Keyboard, GlyphFamily::Xbox, GlyphFamily::SteamDeck, GlyphFamily::Keyboard] {
                let pad = family != GlyphFamily::Keyboard;
                let presentation = FooterInputPresentation::capture(pad, true, || (Some(family), false));
                for (steps, expected, arrow) in [
                    (Some((false, true)), Some(Dir::Right), Some("→")),
                    (Some((true, false)), Some(Dir::Left), Some("←")),
                    (Some((true, true)), Some(Dir::Right), None),
                    (Some((false, false)), None, None), // invalid readback or clipped track
                    (None, None, None), // stale or covered ticket cannot supply directions
                    (Some((false, true)), Some(Dir::Right), Some("→")),
                ] {
                    let mut hints = base.clone();
                    apply_settings_audio_footer(&mut hints, steps, pad);
                    if steps.is_none() {
                        assert_eq!(hints, base, "other controls retain their original prompts");
                    } else {
                        let unchanged: Vec<_> = hints.iter().filter(|(press, _)| !matches!(press,
                            Press::Move(Dir::Left | Dir::Right))).cloned().collect();
                        assert_eq!(unchanged, other, "Back and Menu retain their order and labels");
                    }
                    let adjust = hints.iter().position(|(press, _)| matches!(press, Press::Move(Dir::Left | Dir::Right)));
                    assert_eq!(adjust.map(|i| hints[i].0), expected.map(Press::Move));
                    let prompts: Vec<_> = hints.iter().enumerate().map(|(hint_index, (press, label))| FooterPrompt {
                        glyph: settings_rail_keycap(*press, steps, !pad).map_or_else(
                            || presentation.glyph(*press), SteamGlyph::KeyCap),
                        label, hint_index, align_left: *press == Press::Guide, flashed: false,
                    }).collect();
                    let mut hits = Vec::new();
                    let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                        hits = paint_footer_chrome_with_text(ui.painter(), bar, &prompts, family, 1.0,
                            false, false, Some(PageChrome::Settings), None, 1.0);
                    });
                    textures.finish(&mut out);
                    assert_eq!(hits.iter().map(|(i, _)| *i).collect::<Vec<_>>(), (0..hints.len()).collect::<Vec<_>>());
                    let shapes = collect_shapes(&out.shapes);
                    let ink: Vec<_> = shapes.iter().filter_map(|shape| match shape {
                        egui::Shape::Text(text) if bar.contains(text.visual_bounding_rect().center()) =>
                            Some(text.galley.job.text.as_str()),
                        _ => None,
                    }).collect();
                    let caption = if pad && let Some(arrow) = arrow {
                        format!("{arrow} {}", t!("Adjust")).to_uppercase()
                    } else {
                        t!("Adjust").to_uppercase()
                    };
                    assert_eq!(ink.contains(&caption.as_str()), adjust.is_some(), "{family:?} {steps:?}: {ink:?}");
                    if !pad {
                        assert_eq!(ink.contains(&"←"), arrow == Some("←"));
                        assert_eq!(ink.contains(&"→"), arrow == Some("→"));
                        assert_eq!(ink.contains(&"←/→"), steps == Some((true, true)));
                    } else {
                        assert!(!ink.iter().any(|text| matches!(*text, "←/→" | "←" | "→")));
                    }
                }
            }
        }
    }

    #[test]
    fn w53_audio_instruction_only_footer_cannot_synthesize_a_horizontal_click() {
        let ctx = egui::Context::default();
        install_chrome_footer_test_fonts(&ctx);
        let mut textures = crate::test_textures::FrameTextures::default();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 800.0));
        let mut bp = BigPicture::default();
        bp.active = true;
        bp.skin.set_skin(super::super::super::steam_skin_switch::ActiveSkin::SteamGameMode);
        bp.stack.push(Page::Settings);
        let steps = Some((false, true));
        let mut hints = steam_page_footer_prompts(&Page::Settings, false, false, false,
            (None, None), t!("Back"), None);
        apply_settings_audio_footer(&mut hints, steps, false);
        let scope = footer_action_scope(&bp, &ctx);
        let (i, (_, label)) = hints.iter().enumerate().find(|(_, (press, _))| *press == Press::Move(Dir::Right)).unwrap();
        let id = Id::unique(("bp-steam-footer", &scope, i, label));
        let (back_i, (_, back_label)) = hints.iter().enumerate().find(|(_, (press, _))| *press == Press::B).unwrap();
        let back_id = Id::unique(("bp-steam-footer", &scope, back_i, back_label));
        let mut frame = |events| {
            let mut out = ctx.run_ui(egui::RawInput { focused: true, screen_rect: Some(screen), events,
                ..Default::default() }, |ui| {
                draw_footer_items_with_menu_cap(&mut bp, ui, 1.0, screen, false, 0.0, &hints, None, steps);
            });
            textures.finish(&mut out);
            out
        };
        let first = frame(vec![]);
        assert!(crate::test_textures::last_pass_widget(&ctx, back_id).is_some(), "Back keeps a real hit");
        assert!(crate::test_textures::last_pass_widget(&ctx, id).is_none(), "Adjust is not a footer hit");
        let caption = t!("Adjust").to_uppercase();
        let pos = collect_shapes(&first.shapes).into_iter().find_map(|shape| match shape {
            egui::Shape::Text(text) if text.galley.job.text == caption => Some(text.visual_bounding_rect().center()),
            _ => None,
        }).expect("the informational Adjust caption still paints");
        for pressed in [true, false] {
            let _ = frame(vec![egui::Event::PointerMoved(pos), egui::Event::PointerButton {
                pos, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE,
            }]);
            assert!(crate::test_textures::last_pass_widget(&ctx, id).is_none());
        }
        drop(frame);
        assert!(bp.pointer_hint.is_none());
    }

    #[test]
    fn w25_steam_editor_footer_keycaps_are_page_local_and_keep_pointer_press() {
        let search = Page::Search;
        let chat = Page::Chat(crate::bigpicture::ChatTarget::Friend(42));
        assert_eq!(editor_footer_keycap(&search, Press::X, true), Some("F3"));
        assert_eq!(editor_footer_keycap(&search, Press::Y, true), None);
        assert_eq!(editor_footer_keycap(&chat, Press::X, true), Some("F3"));
        assert_eq!(editor_footer_keycap(&chat, Press::Y, true), Some("F4"));
        assert_eq!(editor_footer_keycap(&chat, Press::X, false), None);
        assert_eq!(editor_footer_keycap(&chat, Press::Y, false), None);
        assert_eq!(editor_footer_keycap(&Page::Tab(Tab::Library), Press::Y, true), None);

        let hints = steam_page_footer_prompts(
            &chat, false, false, false, (Some("Keyboard".into()), Some("Insert emoticon".into())),
            "Back", None,
        );
        assert!(hints.iter().any(|(press, _)| *press == Press::X));
        assert!(hints.iter().any(|(press, _)| *press == Press::Y));
        assert!(!steam_page_footer_prompts(
            &chat, false, true, false, (Some("Keyboard".into()), Some("Insert emoticon".into())),
            "Cancel", None,
        ).iter().any(|(press, _)| matches!(*press, Press::X | Press::Y)));
    }

    #[test]
    fn scrolled_detail_frost_draws_only_the_intersected_hero_with_cover_uvs() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let bar = Rect::from_min_max(pos2(80.0, 0.0), pos2(880.0, 40.0));
        let hero = Rect::from_min_max(pos2(80.0, -100.0), pos2(880.0, 300.0));
        let mut texture_id = None;
        let mut keep_texture = None;
        let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
            let handle = ui.ctx().load_texture(
                "offline-detail-hero-fixture",
                egui::ColorImage::filled([4, 3], Color32::WHITE),
                egui::TextureOptions::LINEAR,
            );
            let texture = egui::load::SizedTexture { id: handle.id(), size: vec2(4.0, 3.0) };
            texture_id = Some(handle.id());
            keep_texture = Some(handle);
            assert!(detail_blur_shape(texture, hero, bar, 0.0).is_none());
            assert!(detail_blur_shape(texture, hero.translate(vec2(0.0, -320.0)), bar, 1.0).is_none());
            ui.painter().add(detail_blur_shape(texture, hero, bar, 0.5).expect("blur mesh"));
        });
        textures.with_frame(&mut out, |frame, output| {
            let image = frame.image(texture_id.expect("fixture texture id")).expect("hero texture was uploaded");
            assert_eq!(image.size, [4, 3]);
            assert!(image.pixels.iter().all(|pixel| *pixel == Color32::WHITE));
            let mesh = output.shapes.iter().find_map(|item| match &item.shape {
                egui::Shape::Mesh(mesh) if Some(mesh.texture_id) == texture_id => Some(mesh),
                _ => None,
            }).expect("header painter did not emit a textured mesh");
            assert_eq!(mesh.vertices.len(), 4);
            for v in &mesh.vertices {
                assert!(bar.contains(v.pos));
                assert!((v.uv.x - (v.pos.x - 80.0) / 800.0).abs() < 1e-4);
                assert!((v.uv.y - (v.pos.y + 200.0) / 600.0).abs() < 1e-4);
                assert!(v.color.a() < 255);
            }
        });
        assert!(keep_texture.is_some());
    }

    use super::*;

    fn collect_shapes<'a>(clipped: &'a [egui::epaint::ClippedShape]) -> Vec<&'a egui::Shape> {
        fn push_shape<'a>(shape: &'a egui::Shape, out: &mut Vec<&'a egui::Shape>) {
            match shape {
                egui::Shape::Vec(v) => {
                    for child in v {
                        push_shape(child, out);
                    }
                }
                other => out.push(other),
            }
        }
        let mut out = Vec::new();
        for c in clipped {
            push_shape(&c.shape, &mut out);
        }
        out
    }

    // The contrast pass follows the very same paths as the status ink. Count
    // logical marks, but require exactly one wider back edge for each one.
    fn assert_wifi_cell(shapes: &[&egui::Shape], cell: Rect, wifi: HeaderWifi) {
        use egui::{epaint::ColorMode, Shape};
        let mut wedges = Vec::new();
        let mut outlines = Vec::new();
        let mut arcs = Vec::new();
        let mut edges = Vec::new();
        let mut lines = Vec::new();
        let mut rings = Vec::new();
        for &shape in shapes {
            // Select by geometry, just like the frozen arc/mesh assertions.
            // A too-wide stroke must fail, not silently fall outside the count.
            let bounds = shape.visual_bounding_rect();
            let owned = match shape {
                Shape::Mesh(m) => !m.vertices.is_empty() && m.vertices.iter().all(|v| cell.contains(v.pos)),
                Shape::Path(p) => !p.points.is_empty() && p.points.iter().all(|&pt| cell.contains(pt)),
                Shape::LineSegment { points, .. } => points.iter().all(|&pt| cell.contains(pt)),
                Shape::Circle(c) => cell.contains(c.center),
                Shape::Rect(r) => cell.contains_rect(r.rect),
                _ => bounds.is_positive() && cell.contains_rect(bounds),
            };
            if !owned { continue; }
            assert!(bounds.is_positive() && cell.contains_rect(bounds), "Wi-Fi ink escapes its cell");
            match shape {
                Shape::Mesh(m) => wedges.push(m),
                Shape::Path(p) if p.closed => outlines.push(p),
                Shape::Path(p) if p.stroke.color == ColorMode::Solid(WIFI_EDGE_INK) => edges.push(p),
                Shape::Path(p) => arcs.push(p),
                Shape::LineSegment { points, stroke } => lines.push((points, stroke)),
                Shape::Circle(c) => rings.push(c),
                unexpected => panic!("unexpected Wi-Fi cell ink: {unexpected:?}"),
            }
        }
        let level = wifi.strength().unwrap_or(0);
        let ink = |n| if level >= n { SpPalette::HIGH_EMPHASIS } else { WIFI_UNLIT_INK };
        assert_eq!((wedges.len(), outlines.len(), arcs.len(), edges.len()), (1, 1, 3, 3));
        let (wedge, outline) = (wedges[0], outlines[0]);
        assert_eq!(wedge.vertices.len(), 10);
        assert_eq!(wedge.indices.len(), 8 * 3);
        assert!(wedge.vertices.iter().all(|v| v.color == ink(1)));
        assert!(outline.points.iter().copied().eq(wedge.vertices.iter().map(|v| v.pos)));
        assert_eq!(outline.fill, Color32::TRANSPARENT);
        assert!(outline.stroke.width > 0.0);
        assert_eq!(outline.stroke.color, ColorMode::Solid(WIFI_EDGE_INK));

        let corner = wedge.vertices[0].pos;
        let mut last_radius = corner.distance(wedge.vertices[1].pos);
        for (i, arc) in arcs.iter().enumerate() {
            assert_eq!(arc.points.len(), 9);
            assert_eq!(arc.fill, Color32::TRANSPARENT);
            assert_eq!(arc.stroke.color, ColorMode::Solid(ink(i as u8 + 2)));
            let radius = corner.distance(arc.points[0]);
            assert!(radius > last_radius, "distinct concentric signal levels");
            assert!(arc.points.iter().all(|p| (corner.distance(*p) - radius).abs() < 0.01));
            last_radius = radius;
            assert!(arc.stroke.width > 0.0);
            assert_eq!(edges.iter().filter(|e| e.points == arc.points
                && e.fill == Color32::TRANSPARENT && e.stroke.width > arc.stroke.width).count(), 1);
        }

        let checked = wifi == HeaderWifi::Connected(None);
        let slash = wifi == HeaderWifi::Disconnected;
        let ring = wifi == HeaderWifi::Connecting;
        let segments = if checked { 2 } else if slash { 1 } else { 0 };
        assert_eq!(lines.len(), 2 * segments);
        let strokes: Vec<_> = lines.iter().filter(|(_, s)| s.color != WIFI_EDGE_INK).collect();
        assert_eq!(strokes.len(), segments);
        for &(points, stroke) in &strokes {
            assert_ne!(points[0], points[1]);
            assert!(stroke.width > 0.0);
            assert_eq!(stroke.color, if checked { SpPalette::HIGH_EMPHASIS } else { SpPalette::DESTRUCTIVE_RED });
            assert_eq!(lines.iter().filter(|(p, s)| p == points && s.color == WIFI_EDGE_INK
                && s.width > stroke.width).count(), 1);
        }
        if checked {
            let (a, b) = (strokes[0].0, strokes[1].0);
            assert_eq!(a[1], b[0]);
            assert!(a[0].x < a[1].x && a[1].x < b[1].x && a[0].y < a[1].y && b[1].y < b[0].y);
        }
        assert_eq!(rings.len(), if ring { 2 } else { 0 });
        if ring {
            let (edge, face) = (rings[0], rings[1]);
            assert_eq!((edge.center, edge.radius), (face.center, face.radius));
            assert!(face.radius > 0.0 && edge.stroke.width > face.stroke.width && face.stroke.width > 0.0);
            assert_eq!((edge.fill, face.fill), (Color32::TRANSPARENT, Color32::TRANSPARENT));
            assert_eq!((edge.stroke.color, face.stroke.color), (WIFI_EDGE_INK, WIFI_UNLIT_INK));
        }
    }

    fn overlap_area(a: Rect, b: Rect) -> f32 {
        let inter = a.intersect(b);
        if inter.is_positive() {
            inter.width() * inter.height()
        } else {
            0.0
        }
    }

    // Geometry still includes the synthetic battery link; no battery reading is supplied.
    const UNOBSERVED_STATUS_LINK_BATTERY: HeaderBatteryDisplay = HeaderBatteryDisplay {
        kind: HeaderBatteryKind::Absent,
        percent: None,
        external: false,
        critical: false,
        charge_limit: None,
        power_source: None,
    };

    #[test]
    fn w07_home_status_pad_and_tap_open_the_exact_section_then_back_to_the_same_link() {
        use super::super::super::steam_skin_switch::ActiveSkin;
        let home = Page::Tab(Tab::Home);
        for (width, scale, text_factor) in [
            (1353.5, 1.0, 1.0), (1353.5, 1.25, 1.0), (1353.5, 1.42, 1.0), (1353.5, 1.5, 1.0),
            (600.0, 1.5, 1.5), (720.0, 1.42, 1.5), (1353.5, 1.42, 1.5),
        ] {
            let screen = Rect::from_min_size(Pos2::ZERO, vec2(width, 761.5));
            let layout = if text_factor > 1.0 {
                // Real Home link/Back route under the combined status layout.
                m29yz_badge_layout(screen, scale, text_factor, PageChrome::Home)
            } else {
                re5_header_layout(
                    screen, scale, Re5Left::Icon,
                    Re5Indicators { battery: true, bluetooth: true, avatar: true, ..Default::default() },
                )
            };
            let links: Vec<_> = home_status_links(&layout, true).collect();
            assert_eq!(links.len(), 2);
            assert!(links[0].1.right() <= links[1].1.left());
            assert!(links.iter().all(|(_, cell)| !cell.intersect(layout.clock_rect).is_positive()));
            for (link, cell) in links {
                for tap in [false, true] {
                    let ctx = egui::Context::default();
                    let mut textures = crate::test_textures::FrameTextures::default();
                    let mut bp = BigPicture::default();
                    bp.skin.set_skin(ActiveSkin::SteamGameMode);
                    assert_eq!(bp.page(), home);
                    if !tap { bp.focus.current = Some(link.id()); }
                    let mut contacts = HeaderStatusGate::default();
                    let mut run = |bp: &mut BigPicture, events, activate| {
                        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), events, ..Default::default() }, |ui| {
                            bp.focus.begin(ui, None, activate);
                            let group = resolve_header_group(bp, ui, &home, false);
                            let clip = layout.bar_rect.intersect(ui.clip_rect());
                            let mut cells = [None; HeaderStatusAction::ALL.len()];
                            collect_home_status_targets(bp, ui, &layout, group, clip, &mut cells);
                            let (pressed, at) = ui.input(|i| (
                                i.pointer.primary_pressed().then(|| i.pointer.interact_pos()).flatten(),
                                i.pointer.interact_pos(),
                            ));
                            contacts.show(ui.ctx().cumulative_frame_nr(), (bp.page_focus_epoch, 0, 0), cells, pressed);
                            draw_home_status_links(bp, ui, &contacts, clip, at, 1.0, HeaderWifi::Unknown, UNOBSERVED_STATUS_LINK_BATTERY);
                        });
                        textures.finish(&mut out);
                    };
                    run(&mut bp, vec![], false);
                    if tap {
                        let pos = cell.center();
                        for pressed in [true, false] {
                            run(&mut bp, vec![
                                egui::Event::PointerMoved(pos),
                                egui::Event::PointerButton {pos, button: egui::PointerButton::Primary,
                                    pressed, modifiers: egui::Modifiers::NONE},
                            ], false);
                        }
                    } else {
                        run(&mut bp, vec![], true);
                    }
                    assert_eq!(bp.page(), Page::Settings, "{link:?} tap={tap} width={width} scale={scale} text={text_factor}");
                    assert_eq!(bp.settings.opened_section_for_test(), link.section());
                    bp.back(2.0);
                    assert_eq!(bp.page(), home);
                    assert_eq!(bp.focus.current, Some(link.id()));
                }
            }
        }
    }

    #[test]
    fn m46n_layout_contacts_passive_abort_and_recover_at_150_percent() {
        use HeaderStatusAction as A;
        use egui::{Event, Key, Modifiers, PointerButton, RawInput};
        for (w, s) in [(420.0, 1.5), (600.0, 1.5), (720.0, 1.42), (1353.5, 1.42)] {
            let screen = Rect::from_min_size(pos2(9., 5.), vec2(w, 720.));
            let ctx = egui::Context::default();
            let mut gate = HeaderStatusGate::default();
            let reason = "Couldn't connect to Steam. Still offline.";
            let mut observed = None;
            let mut out = ctx.run_ui(
                RawInput {
                    screen_rect: Some(screen),
                    ..Default::default()
                },
                |ui| {
                    let nominal = re5_header_nominal_unit(s, header_height_with_text(screen, s, 1.5));
                    let measure = |string: &str, n| {
                        primitives::chrome_galley_bounds(&ui.painter().layout_no_wrap(
                            string.into(),
                            FontId::proportional(n * nominal * 1.5),
                            Color32::WHITE,
                        ))
                        .width()
                    };
                    let layout = re5_header_layout_with_text(
                        screen,
                        s,
                        Re5Left::Icon,
                        Re5Indicators {
                            controller: true,
                            download: true,
                            settings: true,
                            support: true,
                            bell: true,
                            chat: true,
                            recording: true,
                            party: true,
                            bluetooth: true,
                            battery: true,
                            avatar: true,
                        },
                        true,
                        Some(measure(reason, 18.)),
                        Re5Activity {
                            cloud_sync: true,
                            recording_save: true,
                            clock_ink_width: Some(measure("11:59:59 PM (UTC+08:00)", 16.)),
                        },
                        Re5TextSizing {
                            factor: 1.5,
                            battery_ink_width: Some(measure("10%", 14.)),
                            download_ink_width: Some(measure("42%", 14.)),
                        },
                    );
                    let clip = layout.bar_rect.intersect(ui.clip_rect()).intersect(screen);
                    let connection = header_connection_target(ui.painter(), &layout, reason, clip);
                    let pill = steam_connection_badge(ui.painter(), &layout, reason)
                        .unwrap()
                        .0;
                    assert!(layout.live.unwrap().reason.unwrap().contains_rect(pill));
                    if let Some(hit) = connection {
                        assert_eq!(hit, pill);
                    }
                    observed = Some((layout, connection));
                },
            );
            crate::test_textures::finish_frame(&ctx, &mut out);
            let (layout, connection) = observed.unwrap();
            let live = layout.live.unwrap();
            let shape_lanes = [
                Some(layout.search_rect),
                live.reason,
                live.controller,
                layout.download_rect,
                live.cloud_sync,
                live.settings,
                live.support,
                Some(layout.bell_rect),
                live.chat,
                live.recording_save,
                layout.recording_rect,
                live.party,
                layout.bt_rect,
                Some(layout.wifi_rect),
                layout.battery_rect,
                Some(layout.clock_rect),
                live.avatar_hit,
            ]
            .map(Option::unwrap);
            for (i, r) in shape_lanes.iter().enumerate() {
                assert!(
                    r.is_positive() && layout.bar_rect.contains_rect(*r),
                    "{w} lane {i}"
                );
                assert!(
                    shape_lanes[..i]
                        .iter()
                        .all(|o| !r.intersect(*o).is_positive())
                );
            }

            let mut cells = [None; A::ALL.len()];
            for (a, r) in [
                (A::Search, layout.search_rect),
                (A::Download, layout.download_rect.unwrap()),
                (A::Settings, live.settings.unwrap()),
                (A::Bell, layout.bell_rect),
                (A::Voice, live.party.unwrap()),
                (A::Avatar, live.avatar_hit.unwrap()),
            ] {
                cells[a as usize] = visible_header_target(r, layout.bar_rect, screen);
            }
            for (link, r) in home_status_links(&layout, true) {
                cells[link.action() as usize] = visible_header_target(r, layout.bar_rect, screen);
            }
            cells[A::Connection as usize] = connection;
            assert!(
                A::ALL
                    .into_iter()
                    .filter(|&a| a != A::Connection)
                    .all(|a| cells[a as usize].is_some())
            );
            // When squeezed below the status pill's deliberate minimum, the offline
            // explanation stays passive. The separate Internet hit must still work.
            assert_eq!(connection.is_some(), w >= 600.0);

            let edge = |pos, pressed| Event::PointerButton {
                pos,
                button: PointerButton::Primary,
                pressed,
                modifiers: Modifiers::NONE,
            };
            let mut run = |events, visit, ident: HeaderStatusIdentity| {
                let mut actions = Vec::new();
                let mut out = ctx.run_ui(
                    RawInput {
                        screen_rect: Some(screen),
                        events,
                        ..Default::default()
                    },
                    |ui| {
                        let p = gate.primary_for_frame(ui);
                        gate.show_with_identity(
                            ui.ctx().cumulative_frame_nr(),
                            (visit, 7, 20),
                            cells,
                            p.pressed,
                            ident,
                        );
                        gate.observe_primary(ui, &p);
                        if p.released.is_some() {
                            actions.extend(
                                A::ALL
                                    .into_iter()
                                    .filter(|&a| gate.accepts(a, true, p.released))
                                    .map(|a| a.id()),
                            );
                        }
                        if !p.down {
                            gate.pointer = None;
                        }
                    },
                );
                crate::test_textures::finish_frame(&ctx, &mut out);
                actions
            };
            let key = HeaderStatusIdentity {
                connection: Some((SteamConnectionStatus::GoOnlineFailed, 1)),
                download: Some(CapsuleWorker {
                    owner: 7,
                    app: 42,
                    job: 1,
                }),
                bell: Some((7, 1)),
                avatar: Some((7, 1)),
                ..Default::default()
            };
            let pos = |a: A| cells[a as usize].unwrap().center();
            assert!(run(vec![], 1, key).is_empty());
            for a in A::ALL.into_iter().filter(|&a| cells[a as usize].is_some()) {
                let at = pos(a);
                assert!(run(vec![edge(at, true)], 1, key).is_empty());
                assert_eq!(
                    run(vec![edge(at, false)], 1, key),
                    vec![a.id()],
                    "{w}: {:?}",
                    a.id()
                );
            }
            for lane in [
                layout.recording_rect,
                layout.bt_rect,
                Some(layout.clock_rect),
                live.reason.filter(|_| connection.is_none()),
            ]
            .into_iter()
            .flatten()
            {
                let at = lane.center();
                assert!(run(vec![edge(at, true)], 1, key).is_empty());
                assert!(run(vec![edge(at, false)], 1, key).is_empty());
            }
            let b = pos(A::Battery);
            let wifi = pos(A::Wifi);
            assert!(run(vec![edge(b, true)], 1, key).is_empty());
            assert!(
                run(vec![edge(wifi, false)], 1, key).is_empty(),
                "release onto adjacent action must cancel"
            );
            let escape = Event::Key {
                key: Key::Escape,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: Modifiers::NONE,
            };
            assert!(run(vec![edge(b, true)], 1, key).is_empty());
            assert!(
                run(vec![escape, edge(b, false)], 1, key).is_empty(),
                "Escape must cancel"
            );
            let d = pos(A::Download);
            assert!(run(vec![edge(d, true)], 1, key).is_empty());
            let replacement = HeaderStatusIdentity {
                download: Some(CapsuleWorker {
                    owner: 7,
                    app: 42,
                    job: 2,
                }),
                ..key
            };
            assert!(
                run(vec![edge(d, false)], 1, replacement).is_empty(),
                "same-cell worker replacement must cancel"
            );
            assert!(run(vec![edge(wifi, true)], 1, replacement).is_empty());
            assert!(
                run(vec![edge(wifi, false)], 2, replacement).is_empty(),
                "navigation visit change must cancel"
            );
            assert!(run(vec![edge(wifi, true)], 2, replacement).is_empty());
            assert_eq!(
                run(vec![edge(wifi, false)], 2, replacement),
                vec![A::Wifi.id()],
                "fresh input must recover after cancellation"
            );
        }
    }

    #[test]
    fn w07_home_status_overlay_has_no_background_hit_or_route() {
        use super::super::super::steam_skin_switch::ActiveSkin;
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(500.0, 320.0));
        let layout = re5_header_layout(
            screen, 1.5, Re5Left::Icon,
            Re5Indicators { battery: true, bluetooth: true, avatar: true, ..Default::default() },
        );
        for kind in [SteamOverlayKind::LeftMenu, SteamOverlayKind::Modal, SteamOverlayKind::Qam] {
            let ctx = egui::Context::default();
            let mut textures = crate::test_textures::FrameTextures::default();
            let home = Page::Tab(Tab::Home);
            let group = SteamHeaderGroup::resolve(SteamHeaderContext {
                page: &home, is_login: false, in_game_normal_play: false,
                controller_view_fullscreen: false, overlay: kind,
            });
            let mut bp = BigPicture::default();
            bp.skin.set_skin(ActiveSkin::SteamGameMode);
            for (link, cell) in home_status_links(&layout, true) {
                bp.focus.current = Some(link.id());
                let pos = cell.center();
                for pressed in [true, false] {
                    let mut out = ctx.run_ui(egui::RawInput {
                        screen_rect: Some(screen), events: vec![
                            egui::Event::PointerMoved(pos),
                            egui::Event::PointerButton {pos, button: egui::PointerButton::Primary,
                                pressed, modifiers: egui::Modifiers::NONE},
                        ], ..Default::default()
                    }, |ui| {
                        bp.focus.begin(ui, None, true);
                        let clip = layout.bar_rect.intersect(ui.clip_rect());
                        let mut cells = [None; HeaderStatusAction::ALL.len()];
                        collect_home_status_targets(&bp, ui, &layout, group, clip, &mut cells);
                        assert!(cells.iter().all(Option::is_none));
                        let mut contacts = HeaderStatusGate::default();
                        contacts.show(ui.ctx().cumulative_frame_nr(), (bp.page_focus_epoch, 0, 0), cells, Some(pos));
                        assert!(draw_home_status_links(&mut bp, ui, &contacts, clip, Some(pos), 1.0, HeaderWifi::Unknown, UNOBSERVED_STATUS_LINK_BATTERY).is_none());
                    });
                    textures.finish(&mut out);
                }
                assert!(ctx.read_response(link.id()).is_none());
                assert_eq!(bp.page(), home);
            }
        }
    }

    #[test]
    fn w07_status_probes_keep_zero_busy_and_power_distinct() {
        assert_eq!(observed_download_fraction(0, 50), Some((0.0, 0)));
        assert_eq!(observed_download_fraction(10, 0), None);
        assert_eq!(observed_download_fraction(0, 0), None);
        assert_eq!(observed_download_fraction(100, 50), None);
        assert!(!HeaderRecording::from_scoped_probe(None, None).is_visible());
        assert_eq!(HeaderBluetooth::from_probe(false, true), HeaderBluetooth::Hidden);
        assert_eq!(HeaderBluetooth::from_probe(true, false), HeaderBluetooth::Powered);
        assert_eq!(HeaderBluetooth::from_probe(true, true), HeaderBluetooth::Connected);
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(320.0, 240.0));
        for scale in [1.0, 1.42, 1.5] {
            let off = re5_header_layout(screen, scale, Re5Left::Icon, Re5Indicators::default());
            let on = re5_header_layout(
                screen, scale, Re5Left::Icon,
                Re5Indicators { bluetooth: true, recording: true, battery: true, ..Default::default() },
            );
            assert!(off.bt_rect.is_none());
            assert_eq!(home_status_links(&off, true).count(), 1);
            let bt = on.bt_rect.unwrap();
            assert!(bt.is_positive());
            assert!(on.bar_rect.contains_rect(bt));
            assert!(!bt.intersect(on.wifi_rect).is_positive());
            assert!(!bt.intersect(on.recording_rect.unwrap()).is_positive());
        }
    }

    #[test]
    fn w41_right_header_reflow_retires_the_old_contact_and_controller_edge() {
        let screen = Rect::from_min_size(pos2(13.0, 7.0), vec2(1353.5, 761.5));
        let title = Re5Left::Title;
        let download = HeaderStatusAction::Download;
        let mut flags = Re5Indicators { download: true, battery: true, avatar: true, ..Default::default() };
        for scale in [1.42, 1.50] {
            flags.bell = false;
            flags.recording = false;
            let before = re5_header_layout_with_reason(screen, scale, title, flags, true, None);
            flags.bell = true;
            flags.recording = true;
            // A synthetic offline reason now shares the real allocator with title and status.
            let after = re5_header_layout_with_reason(screen, scale, title, flags, true, Some(340.0));
            let old = before.download_rect.unwrap();
            let new = after.download_rect.unwrap();
            let common = old.intersect(new);
            assert!(common.is_positive() && old != new,
                "a held coordinate can stay inside the same worker's moved capsule");
            assert!(after.search_rect.right() <= after.live.unwrap().reason.unwrap().left());
            let mut g = HeaderStatusGate::default();
            let scope = (10, 20, 30);
            let cells = |l: &TopBarLayout, clip: Rect| {
                let mut row = [None; HeaderStatusAction::ALL.len()];
                row[download as usize] = l.download_rect
                    .and_then(|r| visible_header_target(r, l.bar_rect, clip));
                row
            };
            g.show(1, scope, cells(&before, screen), None);
            g.show(2, scope, cells(&before, screen), Some(common.center()));
            assert!(g.accepts(download, true, Some(common.center())));
            g.show(3, scope, cells(&after, screen), None);
            assert!(!g.accepts(download, true, Some(common.center())));
            assert!(!g.accepts(download, false, None));
            g.show(4, scope, cells(&after, screen), None);
            assert!(!g.accepts(download, true, Some(common.center())), "no resurrection of the held contact");
            assert!(g.accepts(download, false, None), "a fresh controller press works on settled geometry");
            g.show(5, scope, cells(&after, screen), Some(new.center()));
            assert!(g.accepts(download, true, Some(new.center())));
            assert!(!g.accepts(download, true, Some(new.right_center() + vec2(2.0, 0.0))));
            let cropped = screen.with_max_x(new.right() - 1.0);
            g.show(6, scope, cells(&after, cropped), None);
            assert_eq!(g.visible(download), None);
            g.show(7, scope, cells(&after, screen), None);
            assert!(!g.accepts(download, true, Some(new.center())));
            assert!(!g.accepts(download, false, None));
            g.show(8, scope, cells(&before, screen), Some(common.center()));
            assert!(!g.accepts(download, true, Some(common.center())), "press during reflow is not armed");
            g.show(9, scope, cells(&before, screen), None);
            assert!(!g.accepts(download, true, Some(common.center())), "settling cannot rearm the rejected touch");
            g.show(10, (11, 20, 30), cells(&before, screen), None);
            assert!(!g.accepts(download, false, None), "a new visit cannot inherit an old edge");
        }
    }

    #[test]
    fn w41_header_readings_fit_only_within_the_visible_clip_or_are_not_painted() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        install_chrome_footer_test_fonts(&ctx);
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(300.0, 200.0));
        let nominal = Rect::from_min_size(pos2(30.0, 20.0), vec2(80.0, 40.0));
        for scale in [1.42, 1.50] {
            for label in ["100%", "97%", "23:59"] {
                let clip = Rect::from_min_max(pos2(78.0, 20.0), nominal.max);
                let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                    paint_complete_header_text(&ui.painter().with_clip_rect(clip), nominal, label,
                        w::font_medium(16.0 * scale), SpPalette::HIGH_EMPHASIS, false);
                    let tiny = Rect::from_min_size(nominal.min, vec2(0.01, 0.01));
                    paint_complete_header_text(&ui.painter().with_clip_rect(tiny), nominal, "1% IMPOSSIBLE",
                        w::font_medium(16.0 * scale), SpPalette::HIGH_EMPHASIS, false);
                });
                textures.finish(&mut out);
                let text = out.shapes.iter().find_map(|shape| match &shape.shape {
                    egui::Shape::Text(t) if t.galley.job.text == label => Some(t),
                    _ => None,
                }).expect("complete reading at available width");
                assert!(!text.galley.elided);
                assert!(clip.expand(0.51).contains_rect(text.visual_bounding_rect()));
                assert!(!out.shapes.iter().any(|shape| matches!(&shape.shape, egui::Shape::Text(t)
                    if t.galley.job.text.contains("IMPOSSIBLE"))));
            }
        }
    }

    #[test]
    fn w53_download_header_reader_uses_final_measured_paint_without_retargeting() {
        use HeaderStatusAction as A;
        use crate::bigpicture::qa_state::{begin_explicit_labels, lookup_explicit_label};
        let worker_a = CapsuleWorker { owner: 7, app: 42, job: 10 };
        let worker_b = CapsuleWorker { job: 11, ..worker_a };
        for lang in [i18n::Lang::English, i18n::Lang::SimplifiedChinese] {
            crate::builtin::with_language(lang, || {
                for scale in [1.0_f32, 1.42, 1.5] {
                    let ctx = egui::Context::default();
                    ctx.enable_accesskit();
                    let mut textures = crate::test_textures::FrameTextures::default();
                    ui::install_fonts(&ctx);
                    let screen = Rect::from_min_size(Pos2::ZERO, vec2(1353.5, 761.5));
                    let layout = m29yz_badge_layout(screen, scale, 1.5, PageChrome::Home);
                    let bar = layout.bar_rect;
                    let dl = layout.download_rect.unwrap();
                    let mut focus = super::super::super::focus::Focus::default();
                    let mut contacts = HeaderStatusGate::default();
                    let mut download = DownloadLinkGate::default();
                    let mut time = 1.0;
                    // One actual consecutive frame stream: A with a measurement,
                    // B unsampled, then B's zero and measured disk/readback;
                    // malformed and non-active phases must never borrow A.
                    for (worker, phase, amount, rate, linked, current, expected) in [
                        (worker_a, CapsulePhase::Network, Some((42,100)), Some("1.0 Mbps"), true, true, Some("42%")),
                        (worker_a, CapsulePhase::Network, Some((42,100)), Some("1.0 MB/s"), true, true, Some("42%")),
                        (worker_a, CapsulePhase::Network, Some((42,100)), Some("12345 Mbps"), true, true, Some("42%")),
                        (worker_a, CapsulePhase::Network, Some((42,100)), None, true, true, Some("42%")),
                        (worker_b, CapsulePhase::Network, None, None, true, true, None),
                        (worker_b, CapsulePhase::Network, Some((0,100)), None, true, true, Some("0%")),
                        (worker_b, CapsulePhase::Disk, Some((42,100)), None, true, true, Some("42%")),
                        (worker_b, CapsulePhase::Disk, Some((0,100)), None, true, true, Some("0%")),
                        (worker_b, CapsulePhase::Network, Some((42,0)), None, true, true, None),
                        (worker_b, CapsulePhase::Disk, Some((101,100)), None, true, true, None),
                        (worker_b, CapsulePhase::Network, Some((100,100)), None, true, true, None),
                        (worker_b, CapsulePhase::Unknown, Some((42,100)), None, true, true, None),
                        (worker_b, CapsulePhase::Preparing, Some((42,100)), None, true, true, None),
                        (worker_b, CapsulePhase::Checking, Some((42,100)), None, true, true, None),
                        (worker_b, CapsulePhase::Paused, Some((42,100)), None, false, true, None),
                        (worker_b, CapsulePhase::Offline, Some((42,100)), None, false, true, None),
                        (worker_b, CapsulePhase::Finishing, Some((42,100)), None, false, true, None),
                        (worker_b, CapsulePhase::Failed, Some((42,100)), None, false, true, None),
                        // Final route changed/covered after the real hit was registered.
                        (worker_b, CapsulePhase::Network, Some((42,100)), None, true, false, Some("42%")),
                        (worker_b, CapsulePhase::Network, Some((42,100)), None, true, true, Some("42%")),
                    ] {
                        time += 0.017;
                        let measurement = capsule_measured_progress(phase, amount);
                        let mut paint = sample_top_state();
                        paint.clock_text = "Wednesday 23:59";
                        paint.download_summary = Some(HeaderDownload::Task {
                            phase, progress: measurement.as_ref().map(|(f,label)| (*f,label.as_str())),
                        });
                        let detail = capsule_rate_detail(phase, rate);
                        let mut raw = egui::RawInput { screen_rect: Some(screen),
                            focused: true, time: Some(time), ..Default::default() };
                        raw.viewports.get_mut(&egui::ViewportId::ROOT).unwrap().native_pixels_per_point = Some(scale);
                        begin_explicit_labels(true);
                        let mut registered = false;
                        let mut published = false;
                        let mut activated = false;
                        let mut focus_rect = None;
                        let mut actual_id = None;
                        let mut out = ctx.run_ui(raw, |ui| {
                            let clip = ui.clip_rect().intersect(bar);
                            let mut cells = [None; A::ALL.len()];
                            cells[A::Download as usize] = linked.then_some(dl)
                                .and_then(|rect| visible_header_target(rect, bar, clip));
                            let nr = ui.ctx().cumulative_frame_nr();
                            contacts.show_with_identity(nr, (1,7,10), cells, None,
                                HeaderStatusIdentity { download: linked.then_some(worker), ..Default::default() });
                            download.show(nr, linked.then_some(worker));
                            focus.current = linked.then_some(top_download_id());
                            focus.begin(ui, None, false);
                            let hit = contacts.visible(A::Download).map(|rect|
                                header_status_hit(&mut focus, ui, A::Download, rect, clip, &contacts, None));
                            paint_top_bar_with_radio_and_full(ui.painter(), &layout, &paint,
                                Some(PageChrome::Home), None, HeaderWifi::Unknown, false);
                            if let Some(hit) = hit {
                                registered = hit.response.is_some();
                                activated = hit.activated;
                                if let Some(response) = hit.response.as_ref() {
                                    actual_id = Some(response.id.accesskit_id());
                                    // The original link must not claim a different phase's
                                    // presentation or metadata from a partially clipped cell.
                                    let wrong = Some(HeaderDownload::Task { phase: CapsulePhase::Finishing,
                                        progress: Some((0.42, "42%")) });
                                    let wrong_published = expose_download_header_link(ui, &layout, screen, dl, response,
                                        phase, detail.as_deref(), wrong, current);
                                    let old_clip = ui.clip_rect();
                                    ui.set_clip_rect(old_clip.intersect(Rect::from_min_max(
                                        pos2(dl.left() + 1.0, old_clip.top()), old_clip.max)));
                                    let clipped_published = expose_download_header_link(ui, &layout, screen, dl, response,
                                        phase, detail.as_deref(), paint.download_summary, current);
                                    ui.set_clip_rect(old_clip);
                                    published = expose_download_header_link(ui, &layout, screen, dl, response,
                                        phase, detail.as_deref(), paint.download_summary, current);
                                    // Check these once both widget outputs and texture deltas
                                    // have been handed to the owning frame.
                                    activated |= wrong_published || clipped_published;
                                }
                            }
                            focus_rect = focus.focused().map(|(rect, _)| rect);
                        });
                        textures.finish(&mut out);
                        let actual = lookup_explicit_label(Some(top_download_id()), dl);
                        begin_explicit_labels(false);
                        assert_eq!(registered, linked, "{phase:?}");
                        assert!(!activated, "metadata cannot create a new action");
                        assert_eq!(published, linked && current);
                        let accesskit = out.platform_output.accesskit_update.as_ref()
                            .expect("actual accessibility tree from the same paint");
                        let node = actual_id.and_then(|id| accesskit.nodes.iter()
                            .find(|(node_id, _)| *node_id == id).map(|(_, node)| node));
                        if linked && current {
                            let expected_label = capsule_link_label(phase, detail.as_deref(), expected);
                            let expected_qa = if matches!(rate, Some("1.0 MB/s" | "12345 Mbps")) {
                                capsule_link_label(phase, None, expected)
                            } else { expected_label.clone() };
                            assert_eq!(actual.as_deref(), Some(expected_qa.as_str()));
                            assert_eq!(actual_id, Some(top_download_id().accesskit_id()));
                            let node = node.expect("existing download button in accessibility tree");
                            assert_eq!(node.role(), egui::Role::Button);
                            assert_eq!(node.label(), Some(expected_label.as_str()));
                            assert_eq!(accesskit.nodes.iter().filter(|(_, n)|
                                n.role() == egui::Role::Button && n.label() == Some(expected_label.as_str())).count(), 1);
                            assert_eq!(focus_rect, Some(dl));
                            if let Some(percent) = expected {
                                assert!(actual.unwrap().ends_with(percent));
                            } else {
                                assert!(!actual.unwrap().contains('%'));
                            }
                        } else {
                            assert!(actual.is_none(), "no link under passive/covered state");
                            assert!(node.and_then(|n| n.label()).is_none_or(|label| !label.contains('%')));
                        }
                        for percent in ["42%", "0%", "100%"] {
                            let painted = collect_shapes(&out.shapes).iter().any(|shape|
                                matches!(shape, egui::Shape::Text(text) if text.galley.job.text == percent));
                            assert_eq!(painted, expected == Some(percent), "{phase:?}, {scale}");
                        }
                    }
                }
            });
        }
    }

    #[test]
    fn w51_capsule_rate_disclosure_is_network_only_and_outside_the_header_hit() {
        let rate = "1.0 Mbps";
        let detail = capsule_rate_detail(CapsulePhase::Network, Some(rate)).unwrap();
        assert!(detail.contains(rate));
        assert!(capsule_link_label(CapsulePhase::Network, Some(&detail), None).ends_with(detail.as_str()));
        for phase in [CapsulePhase::Network, CapsulePhase::Disk, CapsulePhase::Preparing] {
            assert_eq!(
                capsule_link_label(phase, None, None),
                format!("{} · {}", t!("Downloads"), capsule_status(phase))
            );
        }
        assert!(capsule_rate_detail(CapsulePhase::Network, None).is_none());
        for phase in [CapsulePhase::Preparing, CapsulePhase::Disk, CapsulePhase::Checking,
            CapsulePhase::Finishing, CapsulePhase::Unknown, CapsulePhase::Paused,
            CapsulePhase::Failed, CapsulePhase::Offline]
        {
            assert!(capsule_rate_detail(phase, Some(rate)).is_none());
        }
        for s in [1.0_f32, 1.42, 1.5] {
            let ctx = egui::Context::default();
            let mut textures = crate::test_textures::FrameTextures::default();
            ui::install_fonts(&ctx);
            let screen = Rect::from_min_size(Pos2::ZERO, vec2(480.0, 220.0));
            let bar = Rect::from_min_size(Pos2::ZERO, vec2(screen.width(), 40.0*s));
            let anchor = Rect::from_min_size(pos2(320.0, 4.0*s), vec2(72.0*s, 28.0*s));
            let mut pop = None;
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                pop = paint_capsule_rate_detail(ui.ctx(), screen, anchor, bar, s, &detail);
            });
            textures.finish(&mut out);
            let pop = pop.expect("focused current rate is readable within viewport");
            assert!(screen.contains_rect(pop) && pop.top() > bar.bottom());
            assert!(!pop.intersects(anchor));
            assert!((anchor.width() - 72.0*s).abs() < 0.001);
            assert_eq!(paint_capsule_rate_detail(&ctx, screen, Rect::NOTHING, bar, s, &detail), None);
        }
    }

    #[test]
    fn w51_header_cloud_and_network_rate_keep_separate_live_cells_and_disclosures() {
        let mut state = client::State::default();
        state.apply(&client::Event::LoggedIn { steam_id: 7, account: "fixture".into() });
        state.apply(&client::Event::LaunchEpoch { owner: 7, epoch: 11 });
        state.apply(&client::Event::Link(client::Link::Online));
        state.apply(&client::Event::CloudSyncing { app_id: 42 });
        let cloud = current_header_cloud(&state);
        assert_eq!(cloud, HeaderCloud::Syncing);
        let detail = capsule_rate_detail(CapsulePhase::Network, Some("1.0 Mbps")).unwrap();
        for s in [1.0_f32, 1.42, 1.5] {
            let ctx = egui::Context::default();
            let mut textures = crate::test_textures::FrameTextures::default();
            ui::install_fonts(&ctx);
            let screen = Rect::from_min_size(pos2(13.0, 7.0), vec2(1353.5, 761.5));
            let layout = re5_header_layout_with_activity(
                screen, s, Re5Left::Icon,
                Re5Indicators { download: true, battery: true, avatar: true, ..Default::default() },
                true, None, Re5Activity { cloud_sync: cloud.is_visible(), recording_save: false, clock_ink_width: None },
            );
            let dl = layout.download_rect.expect("real download cell");
            let cloud_rect = layout.live.unwrap().cloud_sync.expect("separate paired cloud cell");
            assert!(layout.bar_rect.contains_rect(dl) && layout.bar_rect.contains_rect(cloud_rect));
            assert!(!dl.intersect(cloud_rect).is_positive());
            let mut pop = None;
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                // Real shared badge painter and real passive rate geometry,
                // no fabricated transfer or extra actionable cell.
                let ink = paint_header_activity_badges(
                    ui.painter(), &layout, cloud, false, 1.0, false, false,
                );
                assert!(!header_activity_allows_rate_detail(ink, Some(cloud_rect.center()), true, false));
                assert!(header_activity_allows_rate_detail(ink, Some(dl.center()), true, false));
                for (painter, state) in [
                    (ui.painter().with_clip_rect(Rect::NOTHING), cloud),
                    (ui.painter().clone(), HeaderCloud::Hidden),
                ] {
                    let no_ink = paint_header_activity_badges(
                        &painter, &layout, state, false, 1.0, false, false,
                    );
                    assert!(header_activity_allows_rate_detail(
                        no_ink, Some(cloud_rect.center()), true, false,
                    ));
                }
                pop = paint_capsule_rate_detail(ui.ctx(), screen, dl, layout.bar_rect, s, &detail);
            });
            textures.finish(&mut out);
            let pop = pop.expect("rate text has room below both status marks");
            assert!(screen.contains_rect(pop) && pop.top() > layout.bar_rect.bottom());
            assert!(!pop.intersect(cloud_rect).is_positive() && !pop.intersect(dl).is_positive());
            assert!(out.shapes.iter().any(|shape| matches!(&shape.shape,
                egui::Shape::Text(text) if text.galley.job.text == detail)));
        }
        state.apply(&client::Event::Link(client::Link::Offline));
        assert_eq!(current_header_cloud(&state), HeaderCloud::Hidden);
        assert!(capsule_rate_detail(CapsulePhase::Offline, Some("1.0 Mbps")).is_none());
    }

    #[test]
    fn w53_activity_labels_and_download_tooltip_follow_painted_badges() {
        let ctx = egui::Context::default();
        ui::install_fonts(&ctx);
        let mut textures = crate::test_textures::FrameTextures::default();
        let screen = Rect::from_min_size(pos2(13.0, 7.0), vec2(1353.5, 761.5));
        let detail = capsule_rate_detail(CapsulePhase::Network, Some("1.0 Mbps")).unwrap();
        for (scale, clock) in [(1.0_f32, "23:59"), (1.5, "dimanche 23 h 59")] {
            ctx.set_pixels_per_point(scale);
            let layout = re5_header_layout_with_activity(
                screen, scale, Re5Left::Icon,
                Re5Indicators { download: true, recording: true, battery: true,
                    avatar: true, ..Default::default() },
                true, None, Re5Activity { cloud_sync: true, recording_save: true,
                    clock_ink_width: Some(160.0 * scale) },
            );
            let live = layout.live.unwrap();
            let (cloud_cell, save_cell, dl) = (
                live.cloud_sync.unwrap(), live.recording_save.unwrap(), layout.download_rect.unwrap(),
            );
            let bar = layout.bar_rect;
            // The download remains wholly visible. The rejected status column
            // still owns a positive rectangle, but it is less than a pixel wide.
            let sliver = |cell: Rect| Rect::from_min_max(screen.min,
                pos2(cell.left() + 0.20 / scale, screen.bottom()));
            let cloud_sliver = sliver(cloud_cell);
            let save_sliver = sliver(save_cell);
            assert!(cloud_sliver.contains_rect(dl) && save_sliver.contains_rect(cloud_cell));
            assert!(cloud_sliver.intersect(cloud_cell).is_positive());
            assert!(save_sliver.intersect(save_cell).is_positive());
            let mut status = sample_top_state();
            status.clock_text = clock;
            status.recording = HeaderRecording::BackgroundReplay;
            status.battery_percent = Some(82);
            status.download_summary = Some(HeaderDownload::Task {
                phase: CapsulePhase::Network, progress: Some((0.42, "42%")),
            });
            for (clip, cloud, saving, pointer, contact, expected) in [
                (screen, HeaderCloud::Syncing, true, cloud_cell.center(), false, (true, true, true, false)),
                (cloud_sliver, HeaderCloud::Syncing, true, cloud_sliver.intersect(cloud_cell).center(),
                    false, (false, false, false, true)),
                (screen, HeaderCloud::Conflict, true, cloud_cell.center(), false, (true, true, true, false)),
                (save_sliver, HeaderCloud::Conflict, true, save_sliver.intersect(save_cell).center(),
                    false, (true, false, false, true)),
                (screen, HeaderCloud::Failed, false, dl.center(), false, (true, false, false, true)),
                (screen, HeaderCloud::Hidden, true, save_cell.center(), false, (false, true, true, false)),
                (screen, HeaderCloud::Syncing, true, save_cell.center(), true, (true, true, true, true)),
                (screen, HeaderCloud::Hidden, false, cloud_cell.center(), false, (false, false, false, true)),
            ] {
                let mut actual = None;
                let mut out = ctx.run_ui(egui::RawInput {
                    screen_rect: Some(screen), events: vec![egui::Event::PointerMoved(pointer)],
                    ..Default::default()
                }, |ui| {
                    let p = ui.painter().with_clip_rect(clip);
                    paint_top_bar_with_radio_and_full(&p, &layout, &status, Some(PageChrome::Home),
                        None, HeaderWifi::Connected(Some(4)), false);
                    let ink = paint_header_activity_badges(&p, &layout, cloud, saving, 1.0, true, false);
                    let [cloud_label, save_label] = expose_header_activity(ui, bar, ink, cloud);
                    let anchor = visible_header_target(dl, bar, bar.intersect(clip)).unwrap();
                    let show_rate = header_activity_allows_rate_detail(
                        ink, ui.input(|i| i.pointer.hover_pos()), true, contact,
                    );
                    let rate = show_rate.then(|| paint_capsule_rate_detail(ui.ctx(), screen, anchor,
                        bar, scale, &detail)).flatten();
                    actual = Some((
                        cloud_label.is_some(), save_label.is_some(), ink.pending_visible, rate.is_some(),
                    ));
                });
                // Check the actual paint stream after the same context's
                // font atlas upload, not just the candidate slot allocation.
                textures.with_frame(&mut out, |frame, output| {
                    assert!(frame.image(egui::TextureId::Managed(0)).is_some());
                    assert_eq!(actual, Some(expected), "{cloud:?}, {clip:?}");
                    let cloud_drawn = output.shapes.iter().any(|shape| {
                        cloud_cell.contains_rect(shape.clip_rect)
                            && match &shape.shape {
                                egui::Shape::LineSegment { .. } => true,
                                egui::Shape::Text(t) => t.galley.job.text == icons::REFRESH,
                                _ => false,
                            }
                    });
                    let text = |needle: &str, cell: Option<Rect>| output.shapes.iter().any(|shape| {
                        cell.is_none_or(|r| r.contains_rect(shape.clip_rect))
                            && matches!(&shape.shape, egui::Shape::Text(t) if t.galley.job.text == needle)
                    });
                    assert_eq!(cloud_drawn, expected.0);
                    assert_eq!(text(icons::CLOCK, Some(save_cell)), expected.1);
                    assert_eq!(text(&detail, None), expected.3);
                });
            }
        }
    }

    #[test]
    fn ui_w13_download_link_cannot_retarget_a_held_click_or_focus() {
        let first = CapsuleWorker { owner: 7, app: 91, job: 11 };
        let same_app_new_job = CapsuleWorker { job: 12, ..first };
        let other_account = CapsuleWorker { owner: 8, ..same_app_new_job };
        let mut gate = DownloadLinkGate::default();
        gate.show(1, Some(first));
        assert!(!gate.accepts(first, false));
        gate.show(2, Some(first));
        gate.pointer = Some(first);
        assert!(gate.accepts(first, true));
        gate.show(3, Some(same_app_new_job));
        assert!(!gate.accepts(first, true));
        assert!(!gate.accepts(same_app_new_job, false));
        gate.show(4, Some(same_app_new_job));
        assert!(gate.accepts(same_app_new_job, false));
        assert!(!gate.accepts(same_app_new_job, true));
        gate.show(5, Some(other_account));
        assert!(!gate.accepts(other_account, false));
        gate.show(8, Some(other_account)); // invisible in intervening frames
        assert!(!gate.accepts(other_account, false));
        assert_ne!(download_worker_hero(first), download_worker_hero(same_app_new_job));
        assert_ne!(download_worker_hero(same_app_new_job), download_worker_hero(other_account));
        let (fraction, percent) = observed_download_fraction(u64::MAX - 1, u64::MAX).unwrap();
        assert!(fraction < 1.0);
        assert_eq!(percent, 99);
        assert_eq!(observed_download_fraction(u64::MAX, u64::MAX), None);
    }

    #[test]
    fn w07_download_capsule_does_not_paint_a_percentage_for_an_unknown_total() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let rect = Rect::from_min_size(pos2(20.0, 10.0), vec2(96.0, 42.0));
        for (progress, has_zero) in [
            (HeaderDownload::Indeterminate, false),
            (HeaderDownload::Measured { fraction: 0.0, label: "0%" }, true),
        ] {
            let mut out = ctx.run_ui(Default::default(), |ui| {
                paint_download_capsule(ui.painter(), rect, progress, false, 1.42);
            });
            textures.finish(&mut out);
            let shapes = collect_shapes(&out.shapes);
            assert!(shapes.iter().any(|s| matches!(s, egui::Shape::Text(_))));
            assert_eq!(shapes.iter().any(|s| matches!(s, egui::Shape::Text(text)
                if text.galley.job.text == "0%")), has_zero);
        }
    }

    #[test]
    fn w52_library_drawer_menu_hint_only_while_its_real_foreground_owns_guide() {
        use crate::bigpicture::steam_skin_switch::ActiveSkin;
        use super::super::super::input::menu_chords::{MenuChords, Which};
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let mut bp = BigPicture::default();
        bp.active = true;
        bp.skin.set_skin(ActiveSkin::SteamGameMode);
        let page = Page::Tab(Tab::Library);
        bp.stack.push(page.clone());
        let mut out = ctx.run_ui(egui::RawInput { focused: true, ..Default::default() }, |ui| {
            assert!(!library_drawer_menu_prompt(&bp, ui, &page));
            for sort in [false, true] {
                bp.library_filter_drawer = Some(if sort {
                    super::super::library::LibraryFilterDrawerState::sort_menu(1.0)
                } else {
                    super::super::library::LibraryFilterDrawerState::new(1.0)
                });
                assert!(library_drawer_menu_prompt(&bp, ui, &page));
                assert!(!library_drawer_menu_prompt(&bp, ui, &Page::Settings));
                let right = steam_page_footer_prompts(&page, true, false, false,
                    (Some("Parent filter".into()), Some("Parent sort".into())), "Existing back", None);
                assert_eq!(right.iter().map(|(p, _)| *p).collect::<Vec<_>>(), [Press::A, Press::B]);
                let mut hints = right.clone();
                add_launcher_guide_prompt(&mut hints, library_drawer_menu_prompt(&bp, ui, &page));
                assert_eq!(hints[0].0, Press::Guide);
                assert_eq!(&hints[1..], right.as_slice());
                bp.quick_access = Some(quick_access::QuickAccess::new(2.0, quick_access::Section::System));
                assert!(!library_drawer_menu_prompt(&bp, ui, &page));
                bp.quick_access = None;
                bp.guide_chord_sheet = true;
                assert!(!library_drawer_menu_prompt(&bp, ui, &page));
                bp.guide_chord_sheet = false;
                bp.launch_dialog = true;
                assert!(!library_drawer_menu_prompt(&bp, ui, &page));
                bp.launch_dialog = false;
                let mut disabled = ui.new_child(egui::UiBuilder::new().max_rect(ui.max_rect()));
                disabled.disable();
                assert!(!library_drawer_menu_prompt(&bp, &disabled, &page));
            }
        });
        textures.finish(&mut out);
        let mut pair = MenuChords::default();
        assert_eq!(library_drawer_keyboard_cap(Some(&pair)), "Shift+Tab");
        pair.set(Which::Guide, None);
        assert_eq!(library_drawer_keyboard_cap(Some(&pair)), "Home");
        assert_eq!(library_drawer_keyboard_cap(None), "Home");
        // The displayed default is not a guessed binding: verify the
        // existing ROOT chord extractor for a fresh exact synthetic edge.
        let event = egui::Event::Key { key: egui::Key::Tab, physical_key: Some(egui::Key::Tab),
            pressed: true, repeat: false, modifiers: egui::Modifiers::SHIFT };
        let chord_ctx = egui::Context::default();
        let mut chord_textures = crate::test_textures::FrameTextures::default();
        let mut frame = chord_ctx.run_ui(egui::RawInput {
            events: vec![event], ..Default::default()
        }, |ui| {
            assert_eq!(super::super::super::input::menu_chords::take_press(
                ui.ctx(), &MenuChords::default(), true), Some(Press::Guide));
        });
        chord_textures.finish(&mut frame);
    }

    #[test]
    fn w52_library_drawer_menu_cap_keeps_right_hints_and_real_hit_indices() {
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0));
        for scale in [1.0_f32, 1.42, 1.5] {
            for (family, menu, select, back) in [
                (GlyphFamily::Keyboard, "Menu", "Select", "Back"),
                (GlyphFamily::Keyboard, "菜单", "选择", "返回"),
                (GlyphFamily::SteamDeck, "Menu", "Select", "Back"),
                (GlyphFamily::Xbox, "菜单", "选择", "返回"),
            ] {
                let ctx = egui::Context::default();
                let mut textures = crate::test_textures::FrameTextures::default();
                ui::install_fonts(&ctx);
                let bar = launcher_footer_rect(screen, footer_height(screen, scale));
                let glyph = if family == GlyphFamily::Keyboard { SteamGlyph::KeyCap("Shift+Tab") }
                    else { SteamGlyph::from_press(Press::Guide, family) };
                let right = [
                    FooterPrompt { glyph: SteamGlyph::from_press(Press::A, family), label: select,
                        align_left: false, flashed: false, hint_index: 1 },
                    FooterPrompt { glyph: SteamGlyph::from_press(Press::B, family), label: back,
                        align_left: false, flashed: false, hint_index: 2 },
                ];
                let all = [
                    FooterPrompt { glyph, label: menu, align_left: true, flashed: false, hint_index: 0 },
                    right[0].clone(), right[1].clone(),
                ];
                let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                    let p = ui.painter();
                    let before = paint_footer_chrome_with_text(p, bar, &right, family, scale,
                        true, false, Some(PageChrome::Library), None, 1.0);
                    let after = paint_footer_chrome_with_text(p, bar, &all, family, scale,
                        true, false, Some(PageChrome::Library), None, 1.0);
                    assert_eq!(after.iter().map(|(i, _)| *i).collect::<Vec<_>>(), [0, 1, 2]);
                    assert_eq!(&after[1..], before.as_slice());
                    assert!(bar.contains_rect(after[0].1) && after[0].1.right() < after[1].1.left());
                });
                textures.finish(&mut out);
            }
        }
    }

    #[test]
    fn m29g_home_menu_reads_only_the_live_root_binding() {
        use crate::app::ScreenshotUiScope;
        use crate::bigpicture::{menu::Menu, steam_skin_switch::ActiveSkin};
        use super::super::super::input::menu_chords::{self, MenuChords, Which};
        let ctx = egui::Context::default();
        let owner = ScreenshotUiScope::synthetic(7, 1, None);
        let different = ScreenshotUiScope::synthetic(8, 1, None);
        let original = MenuChords::default();
        let remapped: MenuChords = serde_json::from_str(
            r#"{"guide":{"key":"K","shift":true,"ctrl":true,"alt":false},"quick":null}"#,
        ).unwrap();
        let mut unbound = remapped.clone();
        unbound.set(Which::Guide, None);
        let mut bp = BigPicture::default();
        bp.active = true;
        bp.skin.set_skin(ActiveSkin::SteamGameMode);
        bp.stack.push(Page::Tab(Tab::Home));
        for (pair, same_owner, focused, surface, expected) in [
            (Some(&original), true, true, "home", Some("Shift+Tab")),
            (Some(&remapped), true, true, "left_drawer", Some("Shift+Ctrl+K")),
            (Some(&unbound), true, true, "left_drawer", None),
            (Some(&original), false, true, "home", None),
            (Some(&original), true, false, "home", None),
            (Some(&original), true, true, "sheet", None),
            (Some(&original), true, true, "qam", None),
            (Some(&original), true, true, "game_foreground", None),
            (None, true, true, "home", None),
        ] {
            bp.menu = (surface == "left_drawer").then(|| Menu::new(1.0));
            bp.guide_chord_sheet = surface == "sheet";
            bp.quick_access = (surface == "qam").then(||
                quick_access::QuickAccess::new(1.0, quick_access::Section::System));
            bp.surface = if surface == "game_foreground" { crate::bigpicture::PictureSurface::Drawer }
                else { crate::bigpicture::PictureSurface::Launcher };
            let mut out = ctx.run_ui(egui::RawInput { focused, ..Default::default() }, |ui| {
                menu_chords::take_scoped_press(ui.ctx(), pair.map(|pair| (owner, pair)));
                assert_eq!(home_keyboard_menu_chord(&bp, ui,
                    Some(if same_owner { owner } else { different })).as_deref(), expected);
            });
            crate::test_textures::finish_frame(&ctx, &mut out);
        }
        // Not observing a new frame must not reuse the last admitted pair.
        for observe in [true, false] {
            let mut out = ctx.run_ui(egui::RawInput { focused: true, ..Default::default() }, |ui| {
                if observe {
                    menu_chords::take_scoped_press(ui.ctx(), Some((owner, &original)));
                }
                assert_eq!(home_keyboard_menu_chord(&bp, ui, Some(owner)).as_deref(),
                    observe.then_some("Shift+Tab"));
            });
            crate::test_textures::finish_frame(&ctx, &mut out);
        }
    }

    #[test]
    fn m29g_home_menu_paints_live_caps_and_retires_old_touch() {
        use crate::bigpicture::{menu::Menu, steam_skin_switch::ActiveSkin};
        let page = Page::Tab(Tab::Home);
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0));
        for scenario in ["stable", "changed", "opened"] {
            let ctx = egui::Context::default();
            install_chrome_footer_test_fonts(&ctx);
            let mut bp = BigPicture::default();
            bp.active = true;
            bp.skin.set_skin(ActiveSkin::SteamGameMode);
            bp.settings.set_accessibility_for_test(Default::default());
            bp.stack.push(page.clone());
            let frame = |bp: &mut BigPicture, chord: Option<&str>, events| {
                let mut out = ctx.run_ui(egui::RawInput {
                    focused: true, screen_rect: Some(screen), events, ..Default::default()
                }, |ui| {
                    sync_footer_session(&ctx, bp, (7, 1, 1));
                    assert!(draw_gap6_keyboard_footer(bp, ui, screen, &page,
                        (1.42, 1.0, true), None, chord));
                });
                crate::test_textures::finish_frame(&ctx, &mut out);
                out
            };
            let default = Some("Shift+Tab");
            let out = frame(&mut bp, default, vec![]);
            let caps = collect_shapes(&out.shapes);
            for part in ["Shift", "+", "Tab"] {
                assert!(caps.iter().any(|s| matches!(s, egui::Shape::Text(text)
                    if text.galley.job.text == part)), "missing cap {part}");
            }
            let scope = footer_action_scope(&bp, &ctx);
            // This frame drew no selectable Home control. Keep its real Menu
            // binding, but do not register a stray Enter target or paint its ink.
            let enter = Id::unique(("w195-gap6-footer", &scope, "Enter", Option::<Id>::None));
            assert!(crate::test_textures::last_pass_widget(&ctx, enter).is_none());
            assert!(!caps.iter().any(|s| matches!(s, egui::Shape::Text(text)
                if text.galley.job.text == "Enter" || text.galley.job.text == t!("Select"))));
            let id = Id::unique(("w195-gap6-footer", &scope, "Shift+Tab", Option::<Id>::None));
            let target = ctx.read_response(id).expect("Menu has one live target").rect;
            assert!(screen.contains_rect(target));
            let pos = target.center();
            let edge = |pressed| vec![egui::Event::PointerMoved(pos), egui::Event::PointerButton {
                pos, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE,
            }];
            frame(&mut bp, default, edge(true));
            assert_eq!(bp.pointer_hint, None);
            if scenario == "opened" { bp.menu = Some(Menu::new(2.0)); }
            let next = if scenario == "changed" { Some("Shift+Ctrl+K") } else { default };
            frame(&mut bp, next, edge(false));
            assert_eq!(bp.pointer_hint, (scenario == "stable").then_some(Press::Guide));
            if scenario == "stable" {
                assert_eq!(bp.drain_pad_and_keys(&ctx, false), [(Press::Guide, false)]);
                assert!(bp.drain_pad_and_keys(&ctx, false).is_empty());
            }
        }
    }

    #[test]
    fn w53_m35k_gap6_keyboard_back_names_existing_target_and_keeps_route() {
        use crate::bigpicture::{
            steam_skin_switch::ActiveSkin, system::display_ergonomics::ViewScalePreference,
        };
        use crate::bigpicture::{ButtonHintMode, Device, steam_ui::glyphs::HintInputContext};
        for lang in [i18n::Lang::English, i18n::Lang::SimplifiedChinese] {
            crate::builtin::with_language(lang, || {
                for page in [Page::Tab(Tab::Home), Page::Game(570)] {
                    for (size, scale, mode, text) in [
                        (vec2(1920.0, 1080.0), 1.42, ViewScalePreference::Auto { restore: 1.0 }, 1.0),
                        (vec2(1280.0, 800.0), 1.38, ViewScalePreference::Manual(1.5), 1.5),
                    ] {
                        let screen = Rect::from_min_size(Pos2::ZERO, size);
                        let ctx = egui::Context::default();
                        ctx.enable_accesskit();
                        install_chrome_footer_test_fonts(&ctx);
                        let mut textures = crate::test_textures::FrameTextures::default();
                        let mut bp = BigPicture::default();
                        bp.active = true;
                        bp.skin.set_skin(ActiveSkin::SteamGameMode);
                        bp.settings.set_accessibility_for_test(Default::default());
                        bp.stack.push(page.clone());
                        bp.deck_preview = true;
                        bp.device = Device::Pad;
                        bp.steam_hint_context = HintInputContext::Pad;
                        let hints = [(Press::B, t!("Back").to_owned())];
                        let mut frame = |bp: &mut BigPicture, events, observe: bool, clipped: bool,
                                         covered: bool, expected_gap6: bool, expected_names: usize| {
                            bp.guide_chord_sheet = covered;
                            let mut gap6 = false;
                            let mut target = None;
                            let mut routed = Vec::new();
                            let mut out = ctx.run_ui(egui::RawInput {
                                focused: true, screen_rect: Some(screen), events, ..Default::default()
                            }, |ui| {
                                publish_root_launcher_geometry_with_text(ui.ctx(), screen, Some(mode), scale, text);
                                sync_footer_session(ui.ctx(), bp, (7, 1, 1));
                                if observe {
                                    bp.observe_steam_hint_input(ui.ctx());
                                    routed = bp.drain_pad_and_keys(ui.ctx(), false);
                                }
                                if clipped {
                                    ui.set_clip_rect(ui.clip_rect().intersect(Rect::from_min_max(
                                        screen.min, pos2(screen.right(), screen.center().y),
                                    )));
                                }
                                let keyboard = bp.gap6_keyboard_hints(ButtonHintMode::Auto);
                                gap6 = draw_gap6_keyboard_footer(bp, ui, screen, &page,
                                    (scale, 1.0, keyboard), None, None);
                                if gap6 {
                                    let scope = footer_action_scope(bp, ui.ctx());
                                    target = Some(Id::unique(("w195-gap6-footer", &scope, "Esc", Option::<Id>::None)));
                                } else {
                                    draw_footer_items(bp, ui, scale, screen, !keyboard, 1.0, &hints);
                                }
                            });
                            textures.finish(&mut out);
                            assert_eq!(gap6, expected_gap6, "{page:?}, {lang:?}, {size:?}");
                            let tree = out.platform_output.accesskit_update.as_ref().expect("current AccessKit tree");
                            let named: Vec<_> = tree.nodes.iter().filter(|(_, node)| {
                                node.role() == egui::Role::Button && node.label() == Some(hints[0].1.as_str())
                            }).collect();
                            assert_eq!(named.len(), expected_names, "{page:?}, {lang:?}, {size:?}");
                            let response = target.filter(|_| expected_names > 0).map(|id| {
                                assert_eq!(named[0].0, id.accesskit_id(), "name must be on the existing Esc target");
                                assert_ne!(bp.focus.current, Some(id));
                                ctx.read_response(id).expect("same frame Esc response").rect
                            });
                            (response, routed)
                        };
                        let esc = |pressed| egui::Event::Key { key: egui::Key::Escape,
                            physical_key: Some(egui::Key::Escape), pressed, repeat: false,
                            modifiers: egui::Modifiers::NONE };
                        frame(&mut bp, vec![], false, false, false, false, 1); // shared pad path
                        let (target, routed) = frame(&mut bp, vec![esc(true)], true, false, false, true, 1);
                        assert_eq!(routed, [(Press::B, true)], "physical Esc still routes once");
                        let pos = target.unwrap().center();
                        frame(&mut bp, vec![esc(false)], false, false, false, true, 1);
                        let edge = |pressed| vec![egui::Event::PointerMoved(pos), egui::Event::PointerButton {
                            pos, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE,
                        }];
                        frame(&mut bp, edge(true), false, false, false, true, 1);
                        frame(&mut bp, vec![], false, true, false, true, 0);
                        frame(&mut bp, edge(false), false, false, false, true, 1);
                        assert_eq!(bp.pointer_hint, None, "a clipped interval retires the old down");
                        frame(&mut bp, edge(true), false, false, false, true, 1);
                        frame(&mut bp, edge(false), false, false, true, false, 0);
                        assert_eq!(bp.pointer_hint, None, "a cover cannot borrow the root Back");
                        frame(&mut bp, vec![], false, false, false, true, 1);
                        frame(&mut bp, edge(true), false, false, false, true, 1);
                        frame(&mut bp, edge(false), false, false, false, true, 1);
                        assert_eq!(bp.drain_pad_and_keys(&ctx, false), [(Press::B, false)]);
                        assert!(bp.drain_pad_and_keys(&ctx, false).is_empty(), "no new duplicate action");
                    }
                }
            });
        }
    }

    #[test]
    fn m29g_home_narrow_footer_keeps_live_semantics_and_pad_glyph() {
        use crate::bigpicture::steam_skin_switch::ActiveSkin;
        let page = Page::Tab(Tab::Home);
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(672.0, 418.0));
        let ctx = egui::Context::default();
        install_chrome_footer_test_fonts(&ctx);
        let mut bp = BigPicture::default();
        bp.active = true;
        bp.skin.set_skin(ActiveSkin::SteamGameMode);
        bp.settings.set_accessibility_for_test(Default::default());
        bp.stack.push(page.clone());
        let hints = steam_page_footer_prompts(&page, false, false, false, (None, None), "Back",
            Some(HomeFooter::Carousel { options: false }));
        let chord = SteamGlyph::key_chord("Shift+Ctrl+K");
        let cap_shown = |out: &egui::FullOutput| collect_shapes(&out.shapes).iter().any(|shape|
            matches!(shape, egui::Shape::Text(text) if text.galley.job.text == "Shift+Ctrl+K"));
        for (pad, binding, expected) in [(false, chord, true), (true, chord, false),
            (false, None, false)]
        {
            let mut out = ctx.run_ui(egui::RawInput {
                focused: true, screen_rect: Some(screen), ..Default::default()
            }, |ui| {
                sync_footer_session(&ctx, &mut bp, (7, 1, 1));
                draw_footer_items_with_menu_cap(&mut bp, ui, 1.5, screen, pad, 1.0, &hints, binding, None);
            });
            crate::test_textures::finish_frame(&ctx, &mut out);
            assert_eq!(cap_shown(&out), expected);
            if expected {
                let scope = footer_action_scope(&bp, &ctx);
                let id = Id::unique(("bp-steam-footer", &scope, 0usize, &hints[0].1))
                    .with(chord.unwrap());
                let target = ctx.read_response(id).expect("narrow Menu still has its own target").rect;
                assert!(screen.contains_rect(target) && target.width() > 0.0);
            }
        }
    }

    #[test]
    fn m27z_properties_footer_real_chord_and_guide_glyph() {
        use super::super::super::input::menu_chords::{self, MenuChords, Which};
        use egui::{Event, Key, Modifiers};
        let default = MenuChords::default();
        assert_eq!(properties_keyboard_menu_glyph(Some(&default)), SteamGlyph::key_chord("Shift+Tab").unwrap());

        let remapped: MenuChords = serde_json::from_str(
            r#"{"guide":{"key":"K","shift":true,"ctrl":true,"alt":false},"quick":null}"#,
        ).unwrap();
        let mut unbound = remapped.clone();
        unbound.set(Which::Guide, None);
        assert_eq!(properties_keyboard_menu_glyph(None), SteamGlyph::KeyCap("Home"));
        assert_eq!(properties_keyboard_menu_glyph(Some(&unbound)), SteamGlyph::KeyCap("Home"));

        assert_eq!(properties_keyboard_menu_glyph(Some(&remapped)), SteamGlyph::key_chord("Shift+Ctrl+K").unwrap());
        for (pair, key, modifiers) in [
            (&default, Key::Tab, Modifiers::SHIFT),
            (&remapped, Key::K, Modifiers { shift: true, ctrl: true, command: true, ..Modifiers::NONE }),
        ] {
            let ctx = egui::Context::default();
            let mut textures = crate::test_textures::FrameTextures::default();
            let mut out = ctx.run_ui(egui::RawInput {
                focused: true,
                events: vec![Event::Key { key, physical_key: Some(key), pressed: true, repeat: false, modifiers }],
                ..Default::default()
            }, |ui| assert_eq!(menu_chords::take_press(ui.ctx(), pair, true), Some(Press::Guide)));
            textures.finish(&mut out);
        }
        for family in [GlyphFamily::SteamDeck, GlyphFamily::Xbox] {
            assert!(!matches!(SteamGlyph::from_press(Press::Guide, family),
                SteamGlyph::KeyCap(_) | SteamGlyph::KeyChord(_)));
        }
    }

    #[test]
    fn m27z_properties_footer_touch_follows_live_tab_and_never_enters_a_cover() {
        use crate::bigpicture::steam_skin_switch::ActiveSkin;
        use super::super::game_menus::GamePropertiesTab;
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(672.0, 418.0));
        let page = Page::GameManage(570);
        let session = (7, 1, 1);
        for (tab, scenario, pad, scale) in [
            (GamePropertiesTab::General, "stable", false, 1.5_f32),
            (GamePropertiesTab::GameRecording, "stable", true, 1.5),
            (GamePropertiesTab::General, "sheet", true, 1.5),
            (GamePropertiesTab::General, "switch_tab", false, 1.0),
            (GamePropertiesTab::GameRecording, "queued", false, 1.5),
        ] {
            let ctx = egui::Context::default();
            let mut textures = crate::test_textures::FrameTextures::default();
            install_chrome_footer_test_fonts(&ctx);
            let mut bp = BigPicture::default();
            bp.active = true;
            bp.skin.set_skin(ActiveSkin::SteamGameMode);
            bp.stack.push(page.clone());
            bp.manage.property_tab = tab;
            let back = "Back";
            let label = t!("Menu").to_owned();
            let menu_cap = (!pad).then(|| SteamGlyph::key_chord("Shift+Ctrl+K").unwrap());
            let mut frame = |bp: &mut BigPicture, events| {
                let mut out = ctx.run_ui(egui::RawInput {
                    focused: true, screen_rect: Some(screen), events, ..Default::default()
                }, |ui| {
                    sync_footer_session(&ctx, bp, session);
                    let mut hints = steam_page_footer_prompts(&page, false,
                        properties_menu_covered(bp, &ctx, &page), false, (None, None), back, None);
                    add_launcher_guide_prompt(&mut hints, properties_footer_menu_available(bp, &ctx, &page));
                    draw_footer_items_with_menu_cap(bp, ui, scale, screen, pad, 1.0, &hints, menu_cap, None);
                });
                textures.finish(&mut out);
            };
            frame(&mut bp, vec![]);
            let scope = footer_action_scope(&bp, &ctx);
            assert!(scope.allows(Some(Press::Guide)));
            let id = Id::unique(("bp-steam-footer", &scope, 0usize, &label));
            let rect = ctx.read_response(id).expect("narrow usable Menu target").rect;
            assert!(screen.contains_rect(rect) && rect.width() > 0.0 && rect.height() >= paint::MIN_HIT_TARGET_PX,
                "compact Menu hit {rect:?} on {tab:?}, {scenario}, pad={pad}");
            let pos = rect.center();
            let edge = |pressed| vec![egui::Event::PointerMoved(pos), egui::Event::PointerButton {
                pos, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE,
            }];
            frame(&mut bp, edge(true));
            assert_eq!(bp.pointer_hint, None, "no action on touch down");
            if scenario == "sheet" { bp.manage.confirm_uninstall = true; }
            if scenario == "switch_tab" { bp.manage.property_tab = GamePropertiesTab::Privacy; }
            frame(&mut bp, edge(false));

            if scenario == "queued" {
                assert_eq!(bp.pointer_hint, Some(Press::Guide));
                bp.manage.confirm_uninstall = true;
                sync_footer_session(&ctx, &mut bp, session);
            }
            if scenario == "stable" {
                assert_eq!(bp.drain_pad_and_keys(&ctx, false), [(Press::Guide, false)]);
                assert!(bp.drain_pad_and_keys(&ctx, false).is_empty(), "exactly one menu edge");
            } else {
                assert_eq!(bp.pointer_hint, None, "retired root action: {scenario}");
            }
        }
    }

    #[test]
    fn w07_power_guide_prompt_uses_current_family_and_never_duplicates() {
        let mut hints = vec![(Press::B, "Back".into())];
        add_launcher_guide_prompt(&mut hints, false);
        assert_eq!(hints.len(), 1);
        add_launcher_guide_prompt(&mut hints, true);
        add_launcher_guide_prompt(&mut hints, true);
        assert_eq!(hints.iter().map(|(p, _)| *p).collect::<Vec<_>>(), [Press::Guide, Press::B]);
        assert_eq!(SteamGlyph::from_press(hints[0].0, GlyphFamily::Keyboard), SteamGlyph::KeyCap("Home"));
        for family in [GlyphFamily::SteamDeck, GlyphFamily::Xbox] {
            assert!(!matches!(SteamGlyph::from_press(hints[0].0, family), SteamGlyph::KeyCap(_)));
        }
    }

    fn sample_top_state() -> TopBarState<'static> {
        TopBarState {
            bg_opacity: 1.0,
            opaque: false,
            page_title: None,
            search_focused: false,
            home_edge_search: false,
            search_placeholder: "Search games",
            download_summary: Some(HeaderDownload::Measured { fraction: 0.42, label: "42%" }),
            download_focused: false,
            unread_notifications: 3,
            bell_focused: false,
            recording: HeaderRecording::Recording,
            bluetooth: HeaderBluetooth::Powered,
            wifi_strength: Some(4),
            battery_percent: Some(85),
            battery_charging: false,
            clock_text: "14:30",
            avatar_initials: "A",
            presence: UserPresence::Online,
            avatar_focused: false,
            skip_avatar_fill: false,
        }
    }




    #[test]
    fn w20_home_chrome_selects_real_room() {
        assert_eq!(
            SteamHeaderGroup::for_route(&Page::Tab(Tab::Home)),
            SteamHeaderGroup::ScrollFade { left: SteamHeaderLeftSlot::HomeIcon }
        );
        assert_eq!(
            SteamHeaderGroup::for_route(&Page::Tab(Tab::Library)),
            SteamHeaderGroup::ScrollFade { left: SteamHeaderLeftSlot::ExpandedSearch }
        );
        for p in [
            Page::Embedded("community".into(), None),
            Page::Embedded("inventory".into(), Some("90/440".into())),
            Page::Embedded("market".into(), None),
            Page::Embedded("bp-family-management".into(), None),
            Page::Market(super::super::super::MarketTab::Listings),
        ] {
            assert_eq!(
                SteamHeaderGroup::for_route(&p),
                SteamHeaderGroup::OpaqueBlack { left: SteamHeaderLeftSlot::Native }
            );
            assert_eq!(
                SteamHeaderGroup::resolve(SteamHeaderContext {
                    page: &p,
                    is_login: false,
                    in_game_normal_play: false,
                    controller_view_fullscreen: false,
                    overlay: SteamOverlayKind::Modal,
                }),
                SteamHeaderGroup::OverlaySuppressed {
                    backdrop: SteamOverlayBackdrop::ModalPassThrough,
                }
            );
        }
    }

    #[test]
    fn w50_wifi_association_state_never_invents_signal_or_steam_availability() {
        use HeaderWifi as W;
        for (association, connecting, signal, expected) in [
            (Some(true), false, Some(3), W::Connected(Some(3))),
            (Some(true), false, None, W::Connected(None)),
            (Some(true), false, Some(0), W::Connected(None)),
            (Some(false), false, Some(4), W::Disconnected),
            (None, true, Some(4), W::Connecting),
            (None, false, Some(4), W::Unknown),
        ] {
            assert_eq!(W::from_observation(association, connecting, signal), expected);
        }
        assert_eq!(W::Connected(None).strength(),None);
        assert_eq!(W::Connecting.strength(),None);
        assert_eq!(W::Unknown.strength(),None);
        assert_eq!(W::Disconnected.strength(),Some(0));
        let ctx=egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let rect=Rect::from_min_size(pos2(100.0,10.0),vec2(60.0,48.0));
        for wifi in [W::Unknown, W::Connected(None), W::Connecting, W::Disconnected,
            W::Connected(Some(1)), W::Connected(Some(2)), W::Connected(Some(3)),
            W::Connected(Some(4)), W::Connected(None), W::Unknown] {
            let mut out=ctx.run_ui(egui::RawInput::default(),|ui| {
                paint_header_wifi(ui.painter(),rect,wifi,1.5);
            });
            textures.finish(&mut out);
            assert_wifi_cell(&collect_shapes(&out.shapes), rect, wifi);
        }
    }

    #[test]
    fn w26_detail_chrome_paints_only_measured_wifi_and_always_uses_solid_steamos_bell() {
        assert_eq!(measured_wifi_strength(None, false), None);
        assert_eq!(measured_wifi_strength(Some(0), false), None);
        assert_eq!(measured_wifi_strength(Some(99), true), Some(0));
        assert_eq!(measured_wifi_strength(Some(42), false), Some(2));

        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        ui::install_fonts(&ctx);
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0));
        let bell = Rect::from_min_size(pos2(1395.0, 10.0), vec2(76.0, 52.0));
        let wifi = Rect::from_min_size(pos2(1512.0, 10.0), vec2(72.0, 52.0));
        for (i, (value, slash)) in [(None, false), (Some(2), false), (Some(0), true), (Some(4), false)]
            .into_iter()
            .enumerate()
        {
            let mut out = ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(screen),
                    time: Some(1.0 + i as f64),
                    ..Default::default()
                },
                |ui| {
                    paint_bell_cell(ui.painter(), bell, 1, false, 1.8);
                    paint_status_wifi(ui.painter(), wifi, value, 1.8);
                },
            );
            textures.finish(&mut out);
            // Always solid SteamOS bell silhouette (zero hollow Phosphor BELL fallback).
            let solid = out.shapes.iter().any(|item| matches!(&item.shape, egui::Shape::Path(path)
                if path.closed && path.fill == SpPalette::HIGH_EMPHASIS && path.points.iter().all(|p| bell.contains(*p))));
            assert!(solid, "bell must always paint solid SteamOS silhouette");
            assert!(!out.shapes.iter().any(|item| matches!(&item.shape, egui::Shape::Text(t)
                if t.galley.job.text == icons::BELL)));
            // Always 3-arc quarter-circle fan Wi-Fi (zero legacy 4-bar vertical rectangles).
            let arc_count = out.shapes.iter().filter(|item| matches!(&item.shape, egui::Shape::Path(path)
                if !path.closed && path.points.len() == 9 && path.points.iter().all(|p| wifi.contains(*p)))).count();
            assert_eq!(arc_count, 3, "wifi must always paint 3 concentric fan arcs");
            assert!(!out.shapes.iter().any(|item| matches!(&item.shape, egui::Shape::Rect(r)
                if wifi.contains_rect(r.rect))));
            let has_slash = out.shapes.iter().any(|item| matches!(&item.shape, egui::Shape::LineSegment { points, stroke }
                if stroke.color == SpPalette::DESTRUCTIVE_RED && points.iter().all(|p| wifi.contains(*p))));
            assert_eq!(has_slash, slash);
        }
    }

    #[test]
    fn w22_odin_detail_and_properties_use_real_accessibility_without_unmasking_overlays() {
        for page in [Page::Game(440), Page::GameManage(440)] {
            let normal = launcher_detail_interface_contrast(&page, true, false, || false)
                .expect("uncovered steam route");
            let accessibility = launcher_detail_interface_contrast(&page, true, false, || true)
                .expect("uncovered steam route");
            assert!(!normal);
            assert!(accessibility);
            let group = SteamHeaderGroup::for_route(&page);
            assert!(!group.is_opaque_backdrop(normal));
            assert!(group.is_opaque_backdrop(accessibility));
            assert_eq!(
                launcher_detail_interface_contrast(&page, true, true, || panic!("covered")),
                None,
            );
            assert_eq!(
                launcher_detail_interface_contrast(&page, false, false, || panic!("non-Steam")),
                None,
            );
        }
        assert_eq!(
            launcher_detail_interface_contrast(&Page::Settings, true, false, || panic!("other route")),
            None,
        );
    }

    #[test]
    fn w20_home_uses_interface_contrast_not_fps_tint() {
        use crate::bigpicture::{
            merged_decky_live_accessibility,
            steam_skin_switch::ActiveSkin,
            system::accessibility::AccessibilityConfig,
        };
        let ctx = egui::Context::default();
        ctx.data_mut(|d| d.insert_temp(Id::unique("aurora_decky_live_high_contrast"), true));
        let mut bp = BigPicture::default();
        bp.skin.set_skin(ActiveSkin::SteamGameMode);
        assert!(
            !chrome_high_contrast(&mut bp),
            "FPS ink temp key must never pollute chrome_high_contrast"
        );
        let mut prefs = crate::app::Prefs::default();
        prefs.fps_high_contrast = true;
        let mut acc = AccessibilityConfig::default();
        assert!(!merged_decky_live_accessibility(&prefs, &acc).1, "FPS ink must not flip interface contrast");
        acc.high_contrast = true;
        assert!(merged_decky_live_accessibility(&prefs, &acc).1, "actual accessibility.high_contrast takes effect");
    }

    #[test]
    fn w52t_home_header_composites_only_scroll_opacity_inside_reserved_band() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        ui::install_fonts(&ctx);
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0));
        let odin = Some(PageChrome::Home);
        let mut layout = compute_top_bar_layout(screen, 1.5, false, false, false, false, odin);
        assert_eq!(layout.bar_rect.height(), header_height(screen, 1.5));
        layout.search_rect = home_search_area(layout.bar_rect, layout.search_rect, true);
        assert_eq!(layout.search_rect.min, screen.min);
        assert!(layout.search_rect.right() < layout.bell_rect.left());
        assert!((layout.bell_rect.center().y - layout.bar_rect.center().y).abs() < 0.5);
        let mut state = sample_top_state();
        state.bg_opacity = 0.0;
        state.home_edge_search = true;
        state.wifi_strength = Some(2);
        state.battery_percent = None;
        state.clock_text = "07:58";
        for (focus, opaque, route, opacity, expected_fill) in [
            (false, false, odin, 0.0, None),
            (false, false, odin, 0.5, Some(Color32::from_black_alpha(64))),
            (true, false, odin, 1.0, Some(SpPalette::BAR_TRANSLUCENT_BG)),
            (false, true, None, 0.0, Some(SpPalette::FOOTER_QAM_BG)),
            (false, false, None, 0.0, None),
        ] {
            state.search_focused = focus;
            state.opaque = opaque;
            state.bg_opacity = opacity;
            state.unread_notifications = usize::from(focus);
            let mut out = ctx.run_ui(
                egui::RawInput { screen_rect: Some(screen), ..Default::default() },
                |ui| paint_top_bar_chrome(ui.painter(), &layout, &state, 1.5, route),
            );
            textures.finish(&mut out);
            let shapes = collect_shapes(&out.shapes);
            let bar_fill = shapes.iter().find_map(|shape| match shape {
                egui::Shape::Rect(r) if r.rect == layout.bar_rect => Some(r.fill),
                _ => None,
            });
            assert_eq!(bar_fill, expected_fill);
            assert!(!shapes.iter().any(|shape| matches!(shape, egui::Shape::Mesh(m)
                if m.vertices.len() == 4 && m.vertices[0].pos == layout.bar_rect.left_top()
                    && m.vertices[2].color == Color32::TRANSPARENT)));
            if route == odin {
                let font = shapes.iter().find_map(|shape| match shape {
                    egui::Shape::Text(t) if t.galley.job.text == state.clock_text =>
                        Some(&t.galley.job.sections[0].format.font_id),
                    _ => None,
                }).expect("live clock");
                assert_eq!(*font, w::font_medium(16.0 * home_css_unit(1.5)));
            }
            assert_eq!(shapes.iter().any(|shape| matches!(shape, egui::Shape::Rect(r)
                if r.rect == layout.search_rect && r.fill == SpPalette::FOCUS_BG)), focus);
            assert_eq!(shapes.iter().any(|shape| matches!(shape, egui::Shape::Circle(circle)
                if circle.fill == SpPalette::BLUE_8 && layout.bell_rect.contains(circle.center))), focus);
            assert!(shapes.iter().any(|shape| matches!(shape, egui::Shape::Text(t)
                if t.galley.job.text == state.clock_text)));
            assert!(!shapes.iter().any(|shape| matches!(shape, egui::Shape::Text(t)
                if t.galley.job.text.ends_with('%'))));
        }
    }

    #[test]
    fn w20_home_wifi_does_not_substitute_steam_login_for_signal() {
        assert_eq!(measured_wifi_strength(None, false), None);
        assert_eq!(measured_wifi_strength(Some(71), false), Some(3));
        assert_eq!(measured_wifi_strength(Some(0), false), None);
        assert_eq!(measured_wifi_strength(Some(100), true), Some(0));
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let slot = Rect::from_min_size(pos2(30.0, 30.0), vec2(42.0, 42.0));
        for (signal, white_arcs, slash) in [(None, 0, false), (Some(0), 0, true), (Some(2), 1, false), (Some(4), 3, false)] {
            let mut out = ctx.run_ui(egui::RawInput::default(),
                |ui| paint_odin_wifi_icon(ui.painter(), slot, signal, 1.5));
            textures.finish(&mut out);
            let shapes = collect_shapes(&out.shapes);
            assert_eq!(shapes.iter().filter(|shape| matches!(shape, egui::Shape::Path(path)
                if path.stroke.color == egui::epaint::ColorMode::Solid(SpPalette::HIGH_EMPHASIS))).count(), white_arcs);
            assert_eq!(shapes.iter().any(|shape| matches!(shape, egui::Shape::LineSegment { stroke, .. }
                if stroke.color == SpPalette::DESTRUCTIVE_RED)), slash);
        }
    }

    #[test]
    fn w108_odin_home_options_badge_and_live_back_have_separate_hit_targets() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        ui::install_fonts(&ctx);
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0));
        let bar = Rect::from_min_max(pos2(0.0, 1020.0), screen.max);
        let page = Page::Tab(Tab::Home);
        let hints = steam_page_footer_prompts(
            &page, false, false, false, (None, None), t!("Back"),
            Some(HomeFooter::Carousel { options: true }),
        );
        assert_eq!(hints.iter().map(|(press, _)| *press).collect::<Vec<_>>(),
            [Press::Guide, Press::Start, Press::A, Press::B]);
        for (family, odin, home, expected_glyph) in [
            (GlyphFamily::Xbox, Some(PageChrome::Home), true, SteamGlyph::XboxStart),
            (GlyphFamily::Xbox, None, true, SteamGlyph::Menu),
            (GlyphFamily::Keyboard, Some(PageChrome::Home), true, SteamGlyph::KeyCap("M")),
            (GlyphFamily::Nintendo, Some(PageChrome::Home), true, SteamGlyph::Menu),
        ] {
            let prompts = hints.iter().enumerate().map(|(i, (press, label))| FooterPrompt {
                glyph: SteamGlyph::from_press(*press, family), label, align_left: *press == Press::Guide,
                flashed: false, hint_index: i,
            }).collect::<Vec<_>>();
            let mut hit_rects = Vec::new();
            let mut out = ctx.run_ui(
                egui::RawInput { screen_rect: Some(screen), ..Default::default() },
                |ui| { hit_rects = paint_footer_chrome_for_home(
                    ui.painter(), bar, &prompts, family, 1.5, false, home, odin,
                ); },
            );
            textures.finish(&mut out);
            assert_eq!(hit_rects.iter().map(|(i, _)| *i).collect::<Vec<_>>(), [0, 1, 2, 3]);
            assert!(hit_rects.iter().all(|(_, r)| r.is_positive() && bar.contains_rect(*r)));
            assert!(hit_rects.windows(2).all(|pair| pair[0].1.right() < pair[1].1.left()),
                "Guide, Options, Select and Back have distinct ordered hit targets");
            let options = hit_rects[1].1;
            let shapes = collect_shapes(&out.shapes);
            assert_eq!(footer_glyph(prompts[1].glyph, family, odin, home), expected_glyph);
            // A filled Play triangle inside the Options target is wrong on
            // every route, especially the compact Xbox Home Menu badge.
            assert!(!shapes.iter().any(|s| matches!(s, egui::Shape::Path(path)
                if path.closed && path.points.len() == 3
                    && path.fill != Color32::TRANSPARENT
                    && path.points.iter().all(|pt| options.contains(*pt)))),
                "{family:?} {odin:?}: Options must never paint Play");

            let bars: Vec<_> = shapes.iter().filter_map(|shape| match shape {
                egui::Shape::Rect(r) if r.fill == SpPalette::FOCUS_INK
                    && r.rect.is_positive() && options.contains_rect(r.rect) => Some(r.rect),
                _ => None,
            }).collect();
            if family == GlyphFamily::Keyboard {
                assert!(bars.is_empty(), "keyboard Options stays a keycap");
                assert!(shapes.iter().any(|shape| matches!(shape, egui::Shape::Text(t)
                    if t.galley.job.text == "M" && options.contains_rect(shape.visual_bounding_rect()))));
                continue;
            }

            // Real painted Menu art: a white plate contains the device's
            // physical Menu mark, while the hit still dispatches Press::Start.
            let plates: Vec<_> = shapes.iter().filter_map(|shape| match shape {
                egui::Shape::Rect(r) if r.fill == SpPalette::HIGH_EMPHASIS
                    && r.rect.is_positive() && options.contains_rect(r.rect) => Some(r.rect),
                _ => None,
            }).collect();
            assert_eq!(plates.len(), 1, "{family:?} {odin:?}: one Options plate");
            let plate = plates[0];
            if family == GlyphFamily::Nintendo {
                assert_eq!(bars.len(), 2, "Switch Options paints +, not Xbox Menu");
                assert!(bars.iter().all(|rect| plate.contains_rect(*rect)));
                assert!(bars[0].width() > bars[0].height());
                assert!(bars[1].height() > bars[1].width());
                assert!(bars.iter().all(|rect| rect.center().distance(plate.center()) < 0.05));
                continue;
            }
            let compact = expected_glyph == SteamGlyph::XboxStart;
            let glyph_height = plate.width() / if compact { 1.15 } else { 1.35 };
            let expected_height = if compact { glyph_height * 0.52 } else { glyph_height };
            assert!((plate.height() - expected_height).abs() < 0.05,
                "{family:?} {odin:?}: expected compact={compact}, plate={plate:?}");
            assert_eq!(bars.len(), 3, "{family:?} {odin:?}: three Menu bars");
            let w = (plate.width() * 0.52).min(plate.height() * 0.75);
            let h = plate.height() * 0.095;
            let spacing = plate.height() * 0.21;
            assert!(bars.windows(2).all(|pair| pair[0].bottom() < pair[1].top()),
                "Menu strokes must be separate, not a filled block");
            for (i, rect) in bars.iter().enumerate() {
                let cy = plate.center().y + (i as f32 - 1.0) * spacing;
                assert!(plate.contains_rect(*rect) && rect.width() > rect.height());
                assert!((rect.width() - w).abs() < 0.05 && (rect.height() - h).abs() < 0.05);
                assert!((rect.center().x - plate.center().x).abs() < 0.05
                    && (rect.center().y - cy).abs() < 0.05);
            }
        }
    }

    #[test]
    fn w52_header_avatar_old_press_never_opens_replacement_owner_or_returning_cell() {
        let action = HeaderStatusAction::Avatar;
        let mut cells = [None; HeaderStatusAction::ALL.len()];
        let point = pos2(54.0, 40.0);
        cells[action as usize] = Some(Rect::from_center_size(point, vec2(48.0,48.0)));
        let mut gate = HeaderStatusGate::default();
        gate.show(1,(1,7,4),cells,None);
        gate.show(2,(1,7,4),cells,Some(point));
        assert!(gate.accepts(action,true,Some(point)));
        let blank = [None; HeaderStatusAction::ALL.len()];
        gate.show(3,(1,7,4),blank,None); // PIN/auth transition, same slot
        gate.show(4,(1,7,4),cells,None);
        assert!(!gate.accepts(action,true,Some(point)) && !gate.accepts(action,false,None));
        gate.show(5,(1,7,4),cells,Some(point));
        gate.show(6,(1,8,5),cells,None); // no blank frame between identities
        assert!(!gate.accepts(action,true,Some(point)) && !gate.accepts(action,false,None));
        gate.show(7,(1,8,5),cells,None);
        assert!(!gate.accepts(action,true,Some(point)));
        gate.show(8,(1,8,5),cells,Some(point));
        assert!(gate.accepts(action,true,Some(point)));
        // Reconnecting -> Online entirely between paints; numeric epoch/owner
        // may be unchanged but the old physical press must stay retired.
        let target = |generation| HeaderStatusIdentity { avatar: Some((8,generation)), ..Default::default() };
        gate.show_with_identity(9,(1,8,5),cells,None,target(10));
        gate.show_with_identity(10,(1,8,5),cells,Some(point),target(10));
        assert!(gate.accepts(action,true,Some(point)));
        gate.show_with_identity(11,(1,8,5),cells,None,target(12));
        assert!(!gate.accepts(action,true,Some(point)) && !gate.accepts(action,false,None));
    }

    #[test]
    fn w52w_home_avatar_ink_fits_reserved_hit_slot_and_always_uses_32css_scale() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0));
        let layout = compute_top_bar_layout(screen, 1.5, false, false, false, true,
            Some(PageChrome::Home));
        let slot = layout.avatar_rect;
        let ink = top_avatar_ink_rect(slot, layout.status_unit);
        assert!((ink.width() - 45.44).abs() < 0.001);
        assert!((ink.height() - 45.44).abs() < 0.001);
        assert!((slot.width() - 48.0).abs() < 0.001);
        assert!((slot.right() - ink.right()).abs() < 0.001);
        assert!((slot.center().y - ink.center().y).abs() < 0.001);
        assert!(slot.contains_rect(ink));
        assert!(!ink.intersect(layout.clock_rect).is_positive());
        let mut state = sample_top_state();
        state.opaque = false;
        state.avatar_focused = true;
        state.skip_avatar_fill = false;
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() },
            |ui| paint_top_bar_chrome(ui.painter(), &layout, &state, 1.5, Some(PageChrome::Home)));
        textures.finish(&mut out);
        let shapes = collect_shapes(&out.shapes);
        assert!(shapes.iter().any(|s| matches!(s, egui::Shape::Rect(r)
            if r.rect == ink && r.fill == SpPalette::GREYNEUTRAL_7)));
        assert!(shapes.iter().any(|s| matches!(s, egui::Shape::Rect(r)
            if r.rect == slot.expand(2.0 * layout.status_unit).intersect(layout.bar_rect)
                && r.fill == SpPalette::FOCUS_BG)));
        let tiny = Rect::from_min_size(pos2(12.0, 8.0), vec2(18.0, 18.0));
        assert_eq!(top_avatar_ink_rect(tiny, 1.5), tiny);
    }

    #[test]
    fn w52x_avatar_always_paints_3px_right_presence_strip_with_zero_legacy_4sided_ring() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0));
        for (page, opaque, presence) in [
            (Some(PageChrome::Home), false, UserPresence::Offline),
            (Some(PageChrome::Home), false, UserPresence::InGame),
            (Some(PageChrome::Home), true, UserPresence::Offline),
            (Some(PageChrome::Detail), false, UserPresence::InGame),
            (None, false, UserPresence::Offline),
            (None, true, UserPresence::Online),
        ] {
            let layout = compute_top_bar_layout(screen, 1.5, false, false, false, true, page);
            let mut state = sample_top_state();
            state.opaque = opaque;
            state.presence = presence;
            state.skip_avatar_fill = false;
            let image = top_avatar_ink_rect(layout.avatar_rect, layout.status_unit);
            let strip = home_avatar_presence_strip(image, layout.bar_rect);
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() },
                |ui| paint_top_bar_chrome(ui.painter(), &layout, &state, 1.5, page));
            textures.finish(&mut out);
            let shapes = collect_shapes(&out.shapes);
            let has_strip = shapes.iter().any(|shape| matches!(shape, egui::Shape::Rect(r)
                if r.rect == strip && r.fill == presence.accent_color()
                    && r.corner_radius == CornerRadius::ZERO));
            let has_border = shapes.iter().any(|shape| matches!(shape, egui::Shape::Rect(r)
                if r.rect == image && r.stroke.color == presence.accent_color()));
            assert!(has_strip, "every SteamGameMode header must paint 3px right presence strip");
            assert!(!has_border, "legacy 4-sided presence ring must never be painted");
            assert!((strip.width() - 4.26).abs() < 0.001);
            assert_eq!(strip.height(), image.height());
            assert_eq!(strip.left(), image.right());
            assert!(!strip.intersect(layout.avatar_rect).is_positive());
            assert!(layout.bar_rect.contains_rect(strip));
        }
    }

    #[test]
    fn odin_status_cluster_is_inset_without_moving_the_home_bands_or_hit_order() {
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0));
        let legacy = compute_top_bar_layout(screen, 1.5, false, false, false, true, None);
        let home = compute_top_bar_layout(
            screen, 1.5, false, false, false, true, Some(PageChrome::Home),
        );
        assert_eq!(home.bar_rect, legacy.bar_rect);
        assert_eq!(home.avatar_rect.width(), SpMetrics::AVATAR_SIZE * 1.5);
        assert_eq!(home.avatar_rect.width(), home.avatar_rect.height());
        assert!((screen.right() - home.avatar_rect.right() - 28.4).abs() < 0.01);
        assert!(home.clock_rect.right() <= home.avatar_rect.left());
        let search = home_search_area(home.bar_rect, home.search_rect, true);
        assert_eq!(search.min, screen.min);
        assert!(search.right() < home.bell_rect.left());

        for (size, base) in [(vec2(1920.0, 1080.0), 1.8), (vec2(960.0, 540.0), 2.6)] {
            let view = Rect::from_min_size(pos2(12.0, 20.0), size);
            for bits in 0u8..16 {
                let l = compute_top_bar_layout(
                    view, base, bits & 1 != 0, bits & 2 != 0, bits & 4 != 0, bits & 8 != 0,
                    Some(PageChrome::Library),
                );
                let slots: Vec<_> = [
                    Some(l.search_rect), l.download_rect, Some(l.bell_rect), l.recording_rect,
                    l.bt_rect, Some(l.wifi_rect), l.battery_rect, Some(l.clock_rect),
                    Some(l.avatar_rect),
                ].into_iter().flatten().collect();
                assert!(slots.iter().all(|r| r.is_positive() && l.bar_rect.contains_rect(*r)), "{l:?}");
                assert!(slots.windows(2).all(|p| p[0].right() <= p[1].left()), "{l:?}");
            }
        }
    }

    #[test]
    fn odin_reference_chrome_classifies_overlays_and_two_column_routes_via_header_group() {
        let library = Page::Tab(Tab::Library);
        assert_eq!(
            SteamHeaderGroup::for_route(&library),
            SteamHeaderGroup::ScrollFade { left: SteamHeaderLeftSlot::ExpandedSearch }
        );
        assert_eq!(
            SteamHeaderGroup::resolve(SteamHeaderContext {
                page: &library,
                is_login: false,
                in_game_normal_play: false,
                controller_view_fullscreen: false,
                overlay: SteamOverlayKind::Qam,
            }),
            SteamHeaderGroup::OverlaySuppressed { backdrop: SteamOverlayBackdrop::QamPassThrough }
        );
        assert_eq!(
            SteamHeaderGroup::for_route(&Page::GameManage(1)),
            SteamHeaderGroup::ScrollFade { left: SteamHeaderLeftSlot::HiddenOverTwoColumnRail }
        );
        assert_eq!(
            SteamHeaderGroup::for_route(&Page::Controller(1)),
            SteamHeaderGroup::ScrollFade { left: SteamHeaderLeftSlot::Native }
        );
        assert_eq!(
            SteamHeaderGroup::resolve(SteamHeaderContext {
                page: &Page::Controller(1),
                is_login: false,
                in_game_normal_play: false,
                controller_view_fullscreen: true,
                overlay: SteamOverlayKind::None,
            }),
            SteamHeaderGroup::Hidden
        );
    }

    #[test]
    fn w40_controller_title_requires_the_current_launcher_overview_gear() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(800.0, 450.0));
        let input = || egui::RawInput { screen_rect: Some(screen), ..Default::default() };
        let mut focus = super::super::super::focus::Focus::default();
        let page = Page::Controller(42);
        let group = SteamHeaderGroup::for_route(&page);
        let mut out = ctx.run_ui(input(), |ui| {
            focus.begin(ui, None, false);
            // Same route with a picker/editor/preview rather than the overview
            // is not a title witness. An overview for another app isn't either.
            focus.item(ui, super::super::controller::settings_id(41), screen, screen, Place::Page);
            assert_eq!(launcher_controller_overview_title(&page, group, true, &focus), None);
            focus.item(ui, super::super::controller::settings_id(42), screen, screen, Place::Page);
            assert_eq!(launcher_controller_overview_title(&page, group, true, &focus),
                Some(t!("Controller settings")));
            assert_eq!(launcher_controller_overview_title(&page, group, false, &focus), None);
            for other in [Page::Settings, Page::ControllerCalibration(7, 42), Page::Game(42),
                Page::GameManage(42), Page::Tab(Tab::Home), Page::Search] {
                let other_group = SteamHeaderGroup::for_route(&other);
                assert_eq!(launcher_controller_overview_title(&other, other_group, true, &focus), None);
            }
            for backdrop in [SteamOverlayBackdrop::LeftMenuScrim, SteamOverlayBackdrop::QamPassThrough,
                SteamOverlayBackdrop::ModalPassThrough] {
                assert_eq!(launcher_controller_overview_title(&page,
                    SteamHeaderGroup::OverlaySuppressed { backdrop }, true, &focus), None);
            }
            assert_eq!(launcher_controller_overview_title(&page, SteamHeaderGroup::Hidden, true, &focus), None);
        });
        textures.finish(&mut out);
        let mut out = ctx.run_ui(input(), |ui| {
            focus.begin(ui, None, false);
            assert_eq!(launcher_controller_overview_title(&page, group, true, &focus), None);
        });
        textures.finish(&mut out);
    }

    #[test]
    fn w50_controller_view_chrome_is_scoped_and_paints_solid_without_art() {
        let page = Page::Controller(42);
        let group = SteamHeaderGroup::for_route(&page);
        assert_eq!(launcher_controller_view_title(&page, group, true, true),
            Some(t!("Controller settings")));
        assert_eq!(launcher_controller_view_title(&page, group, true, false), None);
        assert_eq!(launcher_controller_view_title(&page, group, false, true), None);
        assert_eq!(launcher_controller_view_title(&Page::Settings, group, true, true), None);
        for backdrop in [SteamOverlayBackdrop::LeftMenuScrim, SteamOverlayBackdrop::QamPassThrough,
            SteamOverlayBackdrop::ModalPassThrough] {
            assert_eq!(launcher_controller_view_title(&page,
                SteamHeaderGroup::OverlaySuppressed { backdrop }, true, true), None);
        }
        assert_eq!(launcher_controller_view_title(&page, SteamHeaderGroup::Hidden, true, true), None);
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        install_chrome_footer_test_fonts(&ctx);
        let hints = controller_view_footer_prompts();
        assert_eq!(hints[0].0, Press::A);
        assert_eq!(hints[1].0, Press::B);
        assert_eq!(SteamGlyph::from_press(hints[0].0, GlyphFamily::Keyboard), SteamGlyph::KeyCap("Enter"));
        assert_eq!(SteamGlyph::from_press(hints[1].0, GlyphFamily::Keyboard), SteamGlyph::KeyCap("Esc"));
        for scale in [1.0, 1.25, 1.5] {
            let screen = Rect::from_min_size(pos2(8.0, 11.0), vec2(1280.0, 720.0));
            let top = re5_header_layout_with_reason(screen, scale, Re5Left::ControllerTitle,
                Re5Indicators::default(), false, None);
            let bar = launcher_footer_rect(screen, 58.0 * scale);
            let mut status = sample_top_state();
            status.page_title = launcher_controller_view_title(&page, group, true, true);
            let family = GlyphFamily::Xbox;
            let prompts = [
                FooterPrompt { glyph: SteamGlyph::from_press(hints[0].0, family), label: &hints[0].1,
                    align_left:false, flashed:false, hint_index:0 },
                FooterPrompt { glyph: SteamGlyph::from_press(hints[1].0, family), label: &hints[1].1,
                    align_left:false, flashed:false, hint_index:1 },
            ];
            let mut hits = Vec::new();
            let mut out = ctx.run_ui(egui::RawInput { screen_rect:Some(screen), ..Default::default() }, |ui| {
                paint_controller_view_background(ui.painter(), screen);
                paint_top_bar_with_home_marks(ui.painter(), &top, &status,
                    appearance_for_header_group(group, &page, false), None);
                hits = paint_footer_chrome_for_home(ui.painter(), bar, &prompts, family,
                    scale, false, false, None);
            });
            textures.finish(&mut out);
            assert_eq!(hits.iter().map(|(id, _)| *id).collect::<Vec<_>>(), [0, 1]);
            assert!(hits.iter().all(|(_, rect)| bar.contains_rect(*rect)));
            assert!(!hits[0].1.intersects(hits[1].1));
            let shapes = collect_shapes(&out.shapes);
            assert!(shapes.iter().any(|shape| matches!(shape, egui::Shape::Rect(r)
                if r.rect == screen && r.fill == SpPalette::GREYNEUTRAL_2)));
            assert!(shapes.iter().any(|shape| matches!(shape, egui::Shape::Rect(r)
                if r.rect == bar && r.fill == SpPalette::BAR_TRANSLUCENT_BG)));
            assert!(shapes.iter().any(|shape| matches!(shape, egui::Shape::Rect(r)
                if r.rect == top.bar_rect && r.fill == SpPalette::BAR_TRANSLUCENT_BG)));
        }
    }

    #[test]
    fn w40_controller_title_ink_stays_in_the_left_cell_at_manual_and_auto_scale() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        install_chrome_footer_test_fonts(&ctx);
        let label = "Controller settings / Настройки контроллера / Ajustes del mando / إعدادات";
        let page = Page::Controller(42);
        let group = SteamHeaderGroup::for_route(&page);
        for scale in [1.25, 1.42, 1.50] {
            for width in [320.0, 500.0, 1353.5] {
                let screen = Rect::from_min_size(pos2(11.0, 7.0), vec2(width, 420.0));
                let layout = re5_header_layout_with_reason(screen, scale, Re5Left::ControllerTitle,
                    Re5Indicators { controller:true, download:true, settings:true, support:true,
                        bell:true, chat:true, recording:true, party:true, bluetooth:true, battery:true, avatar:true },
                    true, Some(180.0 * scale));
                let live = layout.live.unwrap();
                let cell = controller_title_text_cell(layout.search_rect, layout.status_unit, header_label_unit(&layout, layout.status_unit)).unwrap();
                if width >= 1353.5 {
                    assert!((cell.left() - layout.bar_rect.left() - 38.0 * layout.status_unit).abs() < 0.01);
                }
                let mut state = sample_top_state();
                state.page_title = Some(label);
                let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() },
                    |ui| paint_top_bar_with_home_marks(ui.painter(), &layout, &state,
                        appearance_for_header_group(group, &page, false), None));
                textures.finish(&mut out);
                let title_shapes: Vec<_> = out.shapes.iter().filter(|shape|
                    matches!(&shape.shape, egui::Shape::Text(t) if t.galley.job.text == label)).collect();
                assert_eq!(title_shapes.len(), 1);
                let title = title_shapes[0];
                assert!(cell.expand(0.01).contains_rect(title.clip_rect));
                for trailing in [live.reason, live.controller, layout.download_rect, live.settings,
                    live.support, Some(layout.bell_rect), live.chat, layout.recording_rect, live.party,
                    layout.bt_rect, Some(layout.wifi_rect), layout.battery_rect, Some(layout.clock_rect),
                    live.avatar_hit].into_iter().flatten().filter(|r| r.is_positive()) {
                    assert!(title.clip_rect.right() <= trailing.left() + 0.01);
                }
            }
        }
    }

    #[test]
    fn w48_controller_title_preserves_stock_inset_until_ink_needs_space() {
        let slot = |width| Rect::from_min_size(pos2(11.0, 7.0), vec2(width, 60.0));
        let scale = 1.5;
        let room = controller_title_text_cell(slot(147.5), scale, scale).unwrap();
        assert_eq!(room.left(), 68.0); // 11 origin + 38 CSS px at 150%.
        assert_eq!(room.right(), 146.5);

        let crowded = controller_title_text_cell(slot(80.0), scale, scale).unwrap();
        assert_eq!(crowded.left(), 35.0);
        assert_eq!(crowded.width(), 48.0);
        let very_narrow = controller_title_text_cell(slot(40.0), scale, scale).unwrap();
        assert_eq!(very_narrow.left(), 11.0);
        assert!(slot(40.0).contains_rect(very_narrow));
    }

    #[test]
    fn odin_top_library_draws_search_at_left_and_retains_actual_status_information() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0));
        let odin = Some(PageChrome::Library);
        let layout = compute_top_bar_layout(screen, 1.8, false, false, false, true, odin);
        let mut state = sample_top_state();
        state.search_focused = false;
        state.search_placeholder = "Search games";
        state.page_title = None;
        state.clock_text = "07:58";
        state.battery_percent = Some(100);
        state.battery_charging = true;
        state.wifi_strength = Some(0);
        let mut out = ctx.run_ui(
            egui::RawInput { screen_rect: Some(screen), ..Default::default() },
            |ui| paint_top_bar_chrome(ui.painter(), &layout, &state, 1.8, odin),
        );
        textures.finish(&mut out);
        let shapes = collect_shapes(&out.shapes);
        for expected in ["Search games", "07:58"] {
            assert!(shapes.iter().any(|shape| matches!(shape, egui::Shape::Text(t)
                if t.galley.job.text == expected && !t.galley.elided)), "lost {expected}");
        }
        assert!(shapes.iter().any(|shape| matches!(shape, egui::Shape::LineSegment { stroke, .. }
            if stroke.color == SpPalette::DESTRUCTIVE_RED)), "disconnect indicator hidden");
    }

#[test]
    fn w52w_home_controller_footer_css_ink_edges_gaps_and_scale() {
        // A 1920x1080 1.5-scale sample maps 1 CSS px to 1.42 local units;
        // a half-size logical viewport yields exactly half every interval.
        for factor in [1.0_f32, 0.5, 2.0] {
            let (unit, pad, gap) = home_controller_footer_geometry(1920.0 * factor, 1.5 * factor, 1.35);
            let near = |actual: f32, expected: f32| (actual - expected).abs() < 0.001;
            assert!(near(unit, 1.42 * factor));
            assert!(near(pad + 1.35 * unit, 43.92 * factor)); // near 31 CSS / 44.02 px
            assert!(near(gap + 2.0 * 1.35 * unit, 22.72 * factor));
            assert!(near(25.0 * unit, 35.50 * factor));
            assert!(near(12.0 * unit, 17.04 * factor));
        }
        assert!((footer_safe_inset(1920.0, 1.5, true) - 49.92).abs() < 0.01);
    }

    #[test]
    fn odin_home_footer_centers_on_reference_and_keeps_action_indices_and_paint_band() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let bar = Rect::from_min_max(pos2(0.0, 1020.0), pos2(1920.0, 1080.0));
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0));
        let family = GlyphFamily::Xbox;
        let prompts = [
            FooterPrompt { glyph: SteamGlyph::Steam, label: "Menu",
                align_left: true, flashed: false, hint_index: 3 },
            FooterPrompt { glyph: SteamGlyph::FaceConfirm, label: "Select",
                align_left: false, flashed: false, hint_index: 7 },
            FooterPrompt { glyph: SteamGlyph::QuickAccess, label: "Quick Access",
                align_left: false, flashed: false, hint_index: 9 },
        ];
        let mut hits = Vec::new();
        let mut out = ctx.run_ui(
            egui::RawInput { screen_rect: Some(screen), ..Default::default() },
            |ui| { hits = paint_footer_chrome_for_home(
                ui.painter(), bar, &prompts, family, 1.5, false, true, Some(PageChrome::Home),
            ); },
        );
        textures.finish(&mut out);
        assert_eq!(hits.iter().map(|(i, _)| *i).collect::<Vec<_>>(), [3, 7, 9]);
        assert!(hits.iter().all(|(_, r)| bar.contains_rect(*r)));
        let (unit, pad, _) = home_controller_footer_geometry(bar.width(), 1.5, 1.35);
        assert!((hits[0].1.left() - bar.left() + 1.35 * unit - 43.92).abs() < 0.01);
        assert!((bar.right() - hits[2].1.right() - pad).abs() < 0.01);
        let shapes = collect_shapes(&out.shapes);
        assert!(shapes.iter().any(|shape| matches!(shape, egui::Shape::Text(t)
            if t.galley.job.text == "SELECT"
                && (t.galley.job.sections[0].format.font_id.size - 12.0 * unit).abs() < 0.01)));
        let expected_y = bar.center().y + 0.75 * unit;
        assert!((hits[1].1.center().y - expected_y).abs() < 0.001);
        assert!(shapes.iter().any(|shape| matches!(shape, egui::Shape::Rect(x)
            if x.fill == SpPalette::PLAY_GREEN && (x.rect.center().y - expected_y).abs() < 0.001)));
        assert!(!shapes.iter().any(|shape| matches!(shape, egui::Shape::Text(t)
            if t.galley.job.text == "STEAM")));
        assert!(shapes.iter().any(|shape| matches!(shape, egui::Shape::Rect(r)
            if r.rect == bar && r.fill == SpPalette::BAR_TRANSLUCENT_BG)));
        assert!(!shapes.iter().any(|shape| matches!(shape, egui::Shape::Mesh(m)
            if m.vertices.iter().any(|v| v.pos.y < bar.top()))));
    }

    #[test]
    fn w47_launcher_toast_header_requires_the_current_painted_pass() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let screen = Rect::from_min_size(pos2(11.0, 23.0), vec2(780.0, 470.0));
        let bar = Rect::from_min_max(screen.min - vec2(1.0, 8.0), pos2(screen.right(), screen.top() + 69.0));
        // Identical timestamps do not allow a present frame to inherit old paint.
        let raw = || egui::RawInput { screen_rect: Some(screen), time: Some(1.0), ..Default::default() };
        let mut out = ctx.run_ui(raw(), |ui| {
            assert_eq!(launcher_toast_header(ui.ctx()), None);
            publish_launcher_toast_header(ui.ctx(), bar);
            assert_eq!(launcher_toast_header(ui.ctx()), Some(bar.intersect(screen)));
            // Real helper removal must take effect even within the same pass.
            publish_launcher_toast_header(ui.ctx(), Rect::NOTHING);
            assert_eq!(launcher_toast_header(ui.ctx()), None);
            publish_launcher_toast_header(ui.ctx(), bar);
            assert_eq!(launcher_toast_header(ui.ctx()), Some(bar.intersect(screen)));
        });
        textures.finish(&mut out);
        let mut out = ctx.run_ui(raw(), |ui| {
            assert_eq!(launcher_toast_header(ui.ctx()), None);
            publish_launcher_toast_header(ui.ctx(), Rect::NOTHING);
            assert_eq!(launcher_toast_header(ui.ctx()), None);
        });
        textures.finish(&mut out);
    }

    #[test]
    fn dock_skin_routing_reserves_the_correct_footer_and_keeps_status_cells_separate() {
        use crate::bigpicture::{hint_bar_height, steam_skin_switch::ActiveSkin};
        let ctx = egui::Context::default();
        let mut bp = BigPicture::default();
        let page = Page::Tab(Tab::Library);
        for skin in ActiveSkin::ALL {
            bp.skin.set_skin(skin);
            for (physical_w, physical_h, dpi) in [(1280.,720.,1.),(1280.,800.,1.),(1280.,720.,1.5),(1280.,800.,1.5),(1920.,1080.,1.5),(1920.,1080.,1.),(2560.,1440.,1.),(3840.,2160.,1.)] {
                let (w,h) = (physical_w/dpi,physical_h/dpi);
                let screen = Rect::from_min_size(pos2(11.,23.), vec2(w,h));
                for zoom in [1.,1.25,1.5,1.75,2.] {
                    let s = bp.launcher_page_scale(bp.compute_scale(&ctx, screen, zoom));
                    let (_, inset) = bp.toast_metrics(&ctx, screen, zoom);
                    let group = SteamHeaderGroup::for_route(&page);
                    let footer = if skin.is_steam_game_mode() {
                        assert_eq!(group, SteamHeaderGroup::ScrollFade { left: SteamHeaderLeftSlot::ExpandedSearch });
                        for appearance in [
                            appearance_for_header_group(group, &page, false),
                            ChromeAppearance::ordinary_launcher_qam(),
                        ] {
                            let g = compute_top_bar_layout(screen,s,true,true,true,true,appearance);
                            let cells = [g.search_rect,g.download_rect.unwrap(),g.bell_rect,g.recording_rect.unwrap(),
                                g.bt_rect.unwrap(),g.wifi_rect,g.battery_rect.unwrap(),g.clock_rect,g.avatar_rect];
                            assert!(cells.iter().all(|r| r.is_positive() && g.bar_rect.contains_rect(*r)));
                            assert!(cells.windows(2).all(|r| r[0].right() <= r[1].left() + 0.001));
                        }
                        footer_height(screen,s)
                    } else {
                        hint_bar_height(screen,s)
                    };
                    assert!((inset - footer - 14.0*s).abs() < 0.001 && inset < h);
                }
            }
        }
    }

    #[test]
    fn top_bar_search_focus_exports_nonempty_static_localized_label() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let mut focus = crate::bigpicture::focus::Focus::default();
        let rect = Rect::from_min_size(pos2(16., 8.), vec2(180., 40.));
        let clip = Rect::from_min_size(Pos2::ZERO, vec2(1280., 720.));
        focus.current = Some(top_search_id());
        crate::bigpicture::qa_state::begin_explicit_labels(true);
        let mut out = ctx.run_ui(Default::default(), |ui| {
            focus.begin(ui, None, false);
            let hit = top_search_hit(&mut focus, ui, rect, clip);
            assert!(hit.focused && !hit.activated && hit.response.is_some());
            focus.end(&[top_search_id()], top_search_id());
            let (focused_rect, place) = focus.focused().expect("real Search focus registration");
            assert_eq!(place, Place::Bar);
            assert_eq!(focused_rect, rect);
            let label = crate::bigpicture::qa_state::lookup_explicit_label(focus.current, focused_rect)
                .expect("Search QA label");
            assert!(!label.trim().is_empty());
            assert_eq!(label, t!("Search"));
        });
        textures.finish(&mut out);
        crate::bigpicture::qa_state::begin_explicit_labels(false);
        assert!(crate::bigpicture::qa_state::lookup_explicit_label(Some(top_search_id()), rect).is_none());
    }

    #[test]
    fn top_bar_is_40px_zero_aurora_tabs_square_32px_avatar_and_non_overlapping() {
        // Canonical focus IDs must all be distinct.
        let ids = [
            top_search_id(),
            top_download_id(),
            top_bell_id(),
            top_avatar_id(),
        ];
        for i in 0..ids.len() {
            for j in (i + 1)..ids.len() {
                assert_ne!(ids[i], ids[j], "top bar focus IDs must be distinct");
            }
        }

        let cases = [
            (Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 800.0)), 1.0_f32),
            (Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 720.0)), 1.0_f32),
            (Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0)), 1.5_f32),
            (Rect::from_min_size(pos2(32.0, 16.0), vec2(1920.0, 1080.0)), 1.5_f32),
        ];

        for (screen, scale) in cases {
            assert!((header_height(screen, scale) - 40.0 * scale).abs() < 1e-4);
            let layout = compute_top_bar_layout(screen, scale, true, true, true, true, None);
            assert!((layout.bar_rect.height() - 40.0 * scale).abs() < 1e-4);
            assert!(screen.contains_rect(layout.bar_rect));

            // Avatar is strictly square 32×32 * scale.
            assert!((layout.avatar_rect.width() - 32.0 * scale).abs() < 1e-4);
            assert!((layout.avatar_rect.height() - 32.0 * scale).abs() < 1e-4);

            // Strict L→R ordering and zero overlap across all 9 slots.
            let ordered: [(&str, Rect); 9] = [
                ("search", layout.search_rect),
                ("download", layout.download_rect.expect("download rect")),
                ("bell", layout.bell_rect),
                ("recording", layout.recording_rect.expect("recording rect")),
                ("bt", layout.bt_rect.expect("bt rect")),
                ("wifi", layout.wifi_rect),
                ("battery", layout.battery_rect.expect("battery rect")),
                ("clock", layout.clock_rect),
                ("avatar", layout.avatar_rect),
            ];
            for (name, r) in &ordered {
                assert!(r.is_positive(), "{name} must have positive area");
                assert!(layout.bar_rect.contains_rect(*r), "{name} must stay inside bar_rect");
            }
            for pair in ordered.windows(2) {
                let (na, ra) = pair[0];
                let (nb, rb) = pair[1];
                assert!(
                    ra.right() <= rb.left() + 1e-3,
                    "expected `{na}` (right={:.2}) strictly left of `{nb}` (left={:.2})",
                    ra.right(),
                    rb.left()
                );
                assert!(
                    overlap_area(ra, rb) <= 1e-4,
                    "`{na}` and `{nb}` must not overlap"
                );
            }
        }

        // Paint at 1280×800 @ 1.0x and inspect shapes.
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 800.0));
        let layout = compute_top_bar_layout(screen, 1.0, true, true, true, true, None);
        let state = sample_top_state();
        let mut out = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(screen),
                ..Default::default()
            },
            |ui| {
                paint_top_bar_chrome(ui.painter(), &layout, &state, 1.0, None);
            },
        );
        textures.finish(&mut out);
        let shapes = collect_shapes(&out.shapes);

        // Square 32 CSS px avatar with CornerRadius::same(2), NEVER circular.
        let avatar_ink = top_avatar_ink_rect(layout.avatar_rect, layout.status_unit);
        let has_square_avatar = shapes.iter().any(|s| match s {
            egui::Shape::Rect(r) => {
                r.rect == avatar_ink && r.corner_radius == CornerRadius::same(2)
            }
            _ => false,
        });
        assert!(has_square_avatar, "avatar must paint as 32 CSS px square with 2px radius");
        let has_circular_avatar = shapes.iter().any(|s| match s {
            egui::Shape::Circle(c) => {
                (c.center - layout.avatar_rect.center()).length() < 1.0 && c.radius >= 10.0
            }
            _ => false,
        });
        assert!(!has_circular_avatar, "avatar must NOT be circular");

        // Zero Aurora top nav tabs painted.
        let forbidden_tabs = [
            "Home",
            "Library",
            "Store",
            "Screenshots",
            "Downloads",
            "Friends",
            "主页",
            "库",
            "商店",
            "截图",
            "下载",
            "好友",
        ];
        for shape in &shapes {
            if let egui::Shape::Text(t) = shape {
                let txt = t.galley.job.text.trim();
                for forbidden in forbidden_tabs {
                    assert!(
                        !txt.eq_ignore_ascii_case(forbidden),
                        "Aurora nav tab `{forbidden}` must not appear in SteamOS top bar (found `{txt}`)"
                    );
                }
            }
        }
    }

    #[test]
    fn top_bar_scroll_fade_transparent_translucent_and_opaque() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 800.0));
        let layout = compute_top_bar_layout(screen, 1.0, false, false, false, true, None);

        // 1. Hero top (bg_opacity = 0.0, opaque = false): emits NO backdrop rect.
        let mut state_hero = sample_top_state();
        state_hero.bg_opacity = 0.0;
        state_hero.opaque = false;
        let mut out_hero = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(screen),
                ..Default::default()
            },
            |ui| paint_top_bar_chrome(ui.painter(), &layout, &state_hero, 1.0, None),
        );
        textures.finish(&mut out_hero);
        let hero_bg = collect_shapes(&out_hero.shapes).iter().any(|s| match s {
            egui::Shape::Rect(r) => r.rect == layout.bar_rect,
            _ => false,
        });
        assert!(!hero_bg, "bg_opacity = 0.0 must emit no top bar backdrop rect");

        // 2. Mid-scroll (bg_opacity = 0.5, opaque = false): emits partial alpha translucent backdrop.
        let mut state_mid = sample_top_state();
        state_mid.bg_opacity = 0.5;
        state_mid.opaque = false;
        let mut out_mid = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(screen),
                ..Default::default()
            },
            |ui| paint_top_bar_chrome(ui.painter(), &layout, &state_mid, 1.0, None),
        );
        textures.finish(&mut out_mid);
        let mid_fill = collect_shapes(&out_mid.shapes)
            .into_iter()
            .find_map(|s| match s {
                egui::Shape::Rect(r) if r.rect == layout.bar_rect => Some(r.fill),
                _ => None,
            })
            .expect("mid-scroll top bar must paint partial-alpha backdrop rect");
        assert!(
            mid_fill.a() > 0 && mid_fill.a() < SpPalette::BAR_TRANSLUCENT_BG.a(),
            "mid-scroll alpha {} must sit strictly between 0 and {}",
            mid_fill.a(),
            SpPalette::BAR_TRANSLUCENT_BG.a()
        );

        // 3. Scrolled (bg_opacity = 1.0, opaque = false): emits SpPalette::BAR_TRANSLUCENT_BG.
        let mut state_scrolled = sample_top_state();
        state_scrolled.bg_opacity = 1.0;
        state_scrolled.opaque = false;
        let mut out_scrolled = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(screen),
                ..Default::default()
            },
            |ui| paint_top_bar_chrome(ui.painter(), &layout, &state_scrolled, 1.0, None),
        );
        textures.finish(&mut out_scrolled);
        let scrolled_fill = collect_shapes(&out_scrolled.shapes)
            .into_iter()
            .find_map(|s| match s {
                egui::Shape::Rect(r) if r.rect == layout.bar_rect => Some(r.fill),
                _ => None,
            })
            .expect("scrolled top bar must paint backdrop rect");
        assert_eq!(scrolled_fill, SpPalette::BAR_TRANSLUCENT_BG);

        // 3. Opaque (Settings / QAM / Menu / Modal / High-Contrast): emits #000000 even when bg_opacity = 0.0.
        let mut state_opaque = sample_top_state();
        state_opaque.bg_opacity = 0.0;
        state_opaque.opaque = true;
        let mut out_opaque = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(screen),
                ..Default::default()
            },
            |ui| paint_top_bar_chrome(ui.painter(), &layout, &state_opaque, 1.0, None),
        );
        textures.finish(&mut out_opaque);
        let opaque_fill = collect_shapes(&out_opaque.shapes)
            .into_iter()
            .find_map(|s| match s {
                egui::Shape::Rect(r) if r.rect == layout.bar_rect => Some(r.fill),
                _ => None,
            })
            .expect("opaque top bar must paint #000000 backdrop rect");
        assert_eq!(opaque_fill, Color32::BLACK);

        // 4. Focused search emits #ffffff expanded search bar with 2px micro-radius.
        let mut state_search = sample_top_state();
        state_search.search_focused = true;
        state_search.bg_opacity = f32::NAN; // Also verifies NaN safety.
        let mut out_search = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(screen),
                ..Default::default()
            },
            |ui| paint_top_bar_chrome(ui.painter(), &layout, &state_search, f32::NAN, None),
        );
        textures.finish(&mut out_search);
        let has_white_search = collect_shapes(&out_search.shapes).iter().any(|s| match s {
            egui::Shape::Rect(r) => {
                r.rect == layout.search_rect
                    && r.fill == SpPalette::FOCUS_BG
                    && r.corner_radius == CornerRadius::same(2)
            }
            _ => false,
        });
        assert!(has_white_search, "focused search must paint #ffffff expanded bar");
    }

    #[test]
    fn w13_home_search_paints_to_left_and_top_without_moving_the_status_widgets() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        ui::install_fonts(&ctx);
        for (width, scale) in [(1920.0, 1.5), (640.0, 1.0)] {
            let screen = Rect::from_min_size(pos2(17.0, 9.0), vec2(width, 720.0));
            for has_download in [false, true] {
                let base = compute_top_bar_layout(screen, scale, has_download, true, true, true, None);
                let area = home_search_area(base.bar_rect, base.search_rect, true);
                assert!(base.bar_rect.contains_rect(area));
                assert_eq!(area.min, base.bar_rect.min);
                assert_eq!(area.bottom(), base.bar_rect.bottom());
                assert_eq!(area.right(), base.search_rect.right());
                assert_eq!(home_search_area(base.bar_rect, base.search_rect, false), base.search_rect);
                for status in [base.download_rect, Some(base.bell_rect), Some(base.avatar_rect)].into_iter().flatten() {
                    assert!(!status.intersect(area).is_positive());
                }
                for (target, flush) in [(area, true), (base.search_rect, false)] {
                    let mut out = ctx.run_ui(
                        egui::RawInput { screen_rect: Some(screen), ..Default::default() },
                        |ui| paint_search_bar(ui.painter(), target, true, "Search games", None, scale, flush, ChromeAppearance::from(None)),
                    );
                    textures.finish(&mut out);
                    let shadow = out.shapes.iter().find_map(|s| match &s.shape {
                        egui::Shape::Rect(r) if r.rect == target && r.fill == SpPalette::FOCUS_BG =>
                            Some((r.corner_radius, s.clip_rect)),
                        _ => None,
                    }).expect("focused highlight");
                    assert_eq!(shadow.0 == CornerRadius::ZERO, flush);
                    if flush {
                        assert_eq!(shadow.1, target);
                    }
                }
            }
        }
    }

    #[test]
    fn w13_only_uncovered_home_enables_wider_footer_pad_and_accent_wash() {
        let home = Page::Tab(Tab::Home);
        assert_eq!(
            SteamHeaderGroup::resolve(SteamHeaderContext {
                page: &home,
                is_login: false,
                in_game_normal_play: false,
                controller_view_fullscreen: false,
                overlay: SteamOverlayKind::None,
            }),
            SteamHeaderGroup::ScrollFade { left: SteamHeaderLeftSlot::HomeIcon }
        );
        for overlay in [SteamOverlayKind::LeftMenu, SteamOverlayKind::Qam, SteamOverlayKind::Modal] {
            assert!(matches!(
                SteamHeaderGroup::resolve(SteamHeaderContext {
                    page: &home,
                    is_login: false,
                    in_game_normal_play: false,
                    controller_view_fullscreen: false,
                    overlay,
                }),
                SteamHeaderGroup::OverlaySuppressed { .. }
            ));
        }
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0));
        let bar = Rect::from_min_max(pos2(0.0, 1020.0), screen.max);
        assert!((footer_safe_inset(screen.width(), 1.5, true) - 49.92).abs() < 0.01);
        assert!((footer_safe_inset(screen.width(), 1.5, false) - 32.88).abs() < 0.01);
        for (home, opaque) in [(true, false), (false, false), (true, true)] {
            let mut out = ctx.run_ui(
                egui::RawInput { screen_rect: Some(screen), ..Default::default() },
                |ui| { paint_footer_chrome_for_home(ui.painter(), bar, &[], GlyphFamily::SteamDeck, 1.5, opaque, home, None); },
            );
            textures.finish(&mut out);
            let wash = out.shapes.iter().find_map(|c| match &c.shape {
                egui::Shape::Mesh(m) if m.vertices.len() == 6
                    && m.vertices[1].pos == bar.center_top()
                    && m.vertices[4].pos == bar.center_bottom()
                    && m.vertices[1].color.a() == 136 && m.vertices[4].color.a() == 162 => Some(m),
                _ => None,
            });
            assert_eq!(wash.is_some(), home && !opaque);
            if let Some(m) = wash {
                assert!(m.vertices.iter().all(|v| bar.contains(v.pos)));
                assert!(m.vertices[0].color == Color32::TRANSPARENT && m.vertices[5].color == Color32::TRANSPARENT);
            }
        }
    }

    #[test]
    fn steam_home_footer_paints_separate_carousel_and_lower_tab_prompts() {
        crate::builtin::with_language(i18n::Lang::English, check_home_carousel_and_tabs);
    }

    fn check_home_carousel_and_tabs() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        ui::install_fonts(&ctx);
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0));
        let s = 1.5;
        let bar = Rect::from_min_max(pos2(0.0, 1020.0), screen.max);
        let mut bp = BigPicture::default();
        bp.skin.set_skin(super::super::super::steam_skin_switch::ActiveSkin::SteamGameMode);
        let home = Page::Tab(Tab::Home);
        assert_eq!(
            SteamHeaderGroup::for_route(&home),
            SteamHeaderGroup::ScrollFade { left: SteamHeaderLeftSlot::HomeIcon }
        );
        for (region, want_presses, click) in [
            (HomeFooter::Carousel { options: true }, vec![Press::Guide, Press::Start, Press::A, Press::B], Press::Start),
            (HomeFooter::Carousel { options: false }, vec![Press::Guide, Press::A, Press::B], Press::A),
            (HomeFooter::LowerTabs, vec![Press::Guide, Press::Lb, Press::Rb, Press::A, Press::B], Press::B),
            (HomeFooter::CarouselWithoutSelect { options: true }, vec![Press::Guide, Press::Start, Press::B], Press::Start),
            (HomeFooter::CarouselWithoutSelect { options: false }, vec![Press::Guide, Press::B], Press::B),
            (HomeFooter::LowerTabsWithoutSelect, vec![Press::Guide, Press::Lb, Press::Rb, Press::B], Press::B),
        ] {
            let hints = steam_page_footer_prompts(
                &home, false, false, false, (None, Some(t!("Manage").into())), t!("Back"), Some(region),
            );
            assert_eq!(hints.iter().map(|(press, _)| *press).collect::<Vec<_>>(), want_presses);
            let scope = footer_action_scope(&bp, &ctx);
            let mut frame = |events| {
                let mut out = ctx.run_ui(
                    egui::RawInput { focused: true, screen_rect: Some(screen), events, ..Default::default() },
                    |ui| draw_footer_items(&mut bp, ui, s, screen, true, 1.0, &hints),
                );
                textures.finish(&mut out);
                out
            };
            let out = frame(vec![]);
            let shapes = collect_shapes(&out.shapes);
            for forbidden in [t!("Manage"), t!("Quick Access")] {
                let label = forbidden.to_uppercase();
                assert!(!shapes.iter().any(|shape| matches!(shape, egui::Shape::Text(text)
                    if text.galley.job.text == label)));
            }
            for (_, hint) in hints.iter().filter(|(_, label)| !label.is_empty()) {
                let label = hint.to_uppercase();
                assert!(shapes.iter().any(|shape| matches!(shape, egui::Shape::Text(text)
                    if text.galley.job.text == label
                        && bar.contains(text.visual_bounding_rect().center()))), "{hint}");
            }
            if !want_presses.contains(&Press::A) {
                let label = t!("Select").to_uppercase();
                assert!(!shapes.iter().any(|shape| matches!(shape, egui::Shape::Text(text)
                    if text.galley.job.text == label)), "unavailable Select must not paint");
                for index in 0..=hints.len() {
                    let id = Id::unique(("bp-steam-footer", &scope, index, t!("Select")));
                    assert!(ctx.viewport(|v| v.prev_pass.widgets.get(id).is_none()),
                        "unavailable Select must not register a hit");
                }
            }
            let (index, (_, label)) = hints.iter().enumerate().find(|(_, (press, _))| *press == click).unwrap();
            let id = Id::unique(("bp-steam-footer", &scope, index, label));
            let pos = ctx.read_response(id).expect("painted footer prompt hit target").rect.center();
            assert!(bar.contains(pos));
            let pointer = |pressed| vec![
                egui::Event::PointerMoved(pos),
                egui::Event::PointerButton {
                    pos, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE,
                },
            ];
            let _ = frame(pointer(true));
            let _ = frame(pointer(false));
            assert_eq!(bp.pointer_hint.take(), Some(click));
        }
        assert_eq!(SteamGlyph::from_press(Press::Start, GlyphFamily::SteamDeck), SteamGlyph::Menu);
    }

    #[test]
    fn steam_keyboard_footer_menu_shows_the_real_home_shortcut() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let mut bp = BigPicture::default();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 800.0));
        let hints = steam_page_footer_prompts(
            &Page::Tab(Tab::Home), false, false, false, (None, None), "Back",
            Some(HomeFooter::Carousel { options: true }),
        );
        let keyboard = egui::Event::Key {
            key: egui::Key::Home,
            physical_key: Some(egui::Key::Home),
            pressed: true,
            repeat: false,
            modifiers: egui::Modifiers::NONE,
        };
        let mut out = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(screen),
                events: vec![keyboard],
                ..Default::default()
            },
            |ui| {
                let presses = crate::bigpicture::input::keyboard(ui.ctx(), false);
                assert_eq!(presses, vec![Press::Guide], "Home must reach the menu action");
                draw_footer_items(&mut bp, ui, 1.0, screen, false, 0.0, &hints);
            },
        );
        textures.finish(&mut out);
        let shapes = collect_shapes(&out.shapes);
        let text: Vec<&str> = shapes.iter().filter_map(|shape| match shape {
            egui::Shape::Text(text) => Some(text.galley.job.text.as_str()),
            _ => None,
        }).collect();
        assert!(text.contains(&"Home"), "menu shortcut is not Home: {text:?}");
        assert!(!text.contains(&"Guide"), "controller-only wording leaked: {text:?}");
    }

    #[test]
    fn footer_bar_is_40px_25px_glyphs_and_zero_keyboard_strings_in_gamepad_mode() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 800.0));
        let bar_h = footer_height(screen, 1.0);
        assert!((bar_h - 40.0).abs() < 1e-4, "footer bar height must be 40.0px");
        assert!((SpMetrics::FOOTER_GLYPH_HEIGHT - 25.0).abs() < 1e-4);

        let bar_rect = Rect::from_min_max(pos2(0.0, screen.bottom() - bar_h), screen.max);
        let gamepad_families = [
            GlyphFamily::SteamDeck,
            GlyphFamily::Xbox,
            GlyphFamily::PlayStation,
            GlyphFamily::Nintendo,
        ];
        let forbidden_keys = ["M", "Q", "E", "Q / E", "Enter", "Esc", "F2", "Tab", "Backspace"];

        for family in gamepad_families {
            let prompts = [
                FooterPrompt {
                    glyph: SteamGlyph::from_press(Press::Guide, family),
                    label: "Menu",
                    align_left: true,
                    flashed: false,
                    hint_index: 0,
                },
                FooterPrompt {
                    glyph: SteamGlyph::from_press(Press::Start, family),
                    label: "Options",
                    align_left: false,
                    flashed: false,
                    hint_index: 1,
                },
                FooterPrompt {
                    glyph: SteamGlyph::from_press(Press::A, family),
                    label: "Select",
                    align_left: false,
                    flashed: true,
                    hint_index: 2,
                },
                FooterPrompt {
                    glyph: SteamGlyph::from_press(Press::B, family),
                    label: "Back",
                    align_left: false,
                    flashed: false,
                    hint_index: 3,
                },
                FooterPrompt {
                    glyph: SteamGlyph::from_press(Press::QuickAccess, family),
                    label: "Quick Access",
                    align_left: false,
                    flashed: false,
                    hint_index: 4,
                },
            ];

            // Translucent mode (`opaque = false`).
            let mut rects = Vec::new();
            let mut out = ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(screen),
                    ..Default::default()
                },
                |ui| {
                    rects = paint_footer_chrome(ui.painter(), bar_rect, &prompts, family, 1.0, false);
                },
            );
            textures.finish(&mut out);
            assert_eq!(rects.len(), prompts.len());

            // Left vs right alignment + 25px glyph vertical span.
            let menu_rect = rects.iter().find(|(i, _)| *i == 0).unwrap().1;
            let select_rect = rects.iter().find(|(i, _)| *i == 2).unwrap().1;
            assert!(menu_rect.center().x < bar_rect.center().x, "Menu prompt must align left");
            assert!(select_rect.center().x > bar_rect.center().x, "Select prompt must align right");
            for (_, r) in &rects {
                assert!(
                    r.height() >= SpMetrics::FOOTER_GLYPH_HEIGHT - 1e-3
                        && r.height() <= bar_rect.height() + 1e-3,
                    "footer prompt visual rect height {:.2} must house 25px glyph inside 40px bar",
                    r.height()
                );
            }

            let shapes = collect_shapes(&out.shapes);
            let bg_fill = shapes
                .iter()
                .find_map(|s| match s {
                    egui::Shape::Rect(r) if r.rect == bar_rect => Some(r.fill),
                    _ => None,
                })
                .expect("translucent footer backdrop rect");
            assert_eq!(bg_fill, SpPalette::BAR_TRANSLUCENT_BG);

            let has_top_hairline_mesh = shapes.iter().any(|s| match s {
                egui::Shape::Mesh(m) => {
                    !m.vertices.is_empty()
                        && m.vertices.iter().all(|v| {
                            v.pos.y >= bar_rect.top() - 0.5 && v.pos.y <= bar_rect.top() + 2.5
                        })
                }
                _ => false,
            });
            assert!(
                has_top_hairline_mesh,
                "footer must emit 1px center-peaked top gradient hairline mesh"
            );

            // Strictly 0 raw keyboard strings in emitted Shape::Text under gamepad mode.
            for shape in &shapes {
                if let egui::Shape::Text(t) = shape {
                    let txt = t.galley.job.text.trim();
                    for key in forbidden_keys {
                        assert!(
                            !txt.eq_ignore_ascii_case(key),
                            "keyboard key `{key}` must never appear in gamepad footer for {family:?} (found `{txt}`)"
                        );
                    }
                }
            }

            // Opaque mode (`opaque = true` -> `#000000`).
            let mut out_opaque = ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(screen),
                    ..Default::default()
                },
                |ui| {
                    let _ = paint_footer_chrome(ui.painter(), bar_rect, &prompts, family, 1.0, true);
                },
            );
            textures.finish(&mut out_opaque);
            let opaque_fill = collect_shapes(&out_opaque.shapes)
                .into_iter()
                .find_map(|s| match s {
                    egui::Shape::Rect(r) if r.rect == bar_rect => Some(r.fill),
                    _ => None,
                })
                .expect("opaque footer backdrop rect");
            assert_eq!(opaque_fill, Color32::BLACK);
        }
    }

    #[test]
    fn m3_chrome_opacity_and_library_detail_properties_footer_prompts_exact() {
        crate::builtin::with_language(i18n::Lang::English, check_m3_chrome_footer_prompts);
    }

    fn check_m3_chrome_footer_prompts() {
        // Group A (ScrollFade): transparent unless high-contrast. Group B (OpaqueBlack) & Group C overlays: opaque.
        assert!(!SteamHeaderGroup::for_route(&Page::GameManage(570)).is_opaque_backdrop(false));
        assert!(SteamHeaderGroup::for_route(&Page::GameManage(570)).is_opaque_backdrop(true));
        assert!(!SteamHeaderGroup::for_route(&Page::Tab(Tab::Library)).is_opaque_backdrop(false));
        assert!(!SteamHeaderGroup::for_route(&Page::Game(570)).is_opaque_backdrop(false));
        assert!(SteamHeaderGroup::for_route(&Page::Tab(Tab::Store)).is_opaque_backdrop(false));
        assert!(
            SteamHeaderGroup::OverlaySuppressed { backdrop: SteamOverlayBackdrop::QamPassThrough }
                .is_opaque_backdrop(false)
        );
        assert!(
            SteamHeaderGroup::OverlaySuppressed { backdrop: SteamOverlayBackdrop::ModalPassThrough }
                .is_opaque_backdrop(false)
        );

        // Only actual controls; no appended QuickAccess on the ordinary Library grid.
        let lib = steam_page_footer_prompts(
            &Page::Tab(Tab::Library),
            false,
            false,
            false,
            (None, None),
            "Back",
            None,
        );
        let lib_presses: Vec<Press> = lib.iter().map(|(p, _)| *p).collect();
        assert_eq!(
            lib_presses,
            vec![
                Press::Guide,
                Press::X,
                Press::Y,
                Press::Start,
                Press::A,
                Press::B,
            ]
        );
        assert_eq!(lib[1].1, i18n::steam_loc_or("#Library_FilteredBy_None", t!("Filters")));
        assert_eq!(lib[2].1, i18n::steam_loc_or("#Library_SortCollectionBy", t!("Sort by")));
        assert_eq!(lib[3].1, i18n::steam_loc_or("#ActionButtonLabelContextMenu", t!("Options")));

        // Game Detail footer: Menu, Options, Select, Back (no appended Quick Access).
        let detail = steam_page_footer_prompts(
            &Page::Game(570),
            false,
            false,
            false,
            (Some("Favorite".into()), Some("Manage".into())),
            "Back",
            None,
        );
        let detail_presses: Vec<Press> = detail.iter().map(|(p, _)| *p).collect();
        assert_eq!(
            detail_presses,
            vec![Press::Guide, Press::Start, Press::A, Press::B]
        );
        assert_eq!(
            detail[1].1,
            i18n::steam_loc_or("#ActionButtonLabelContextMenu", t!("Options"))
        );
        assert_eq!(
            detail[3].1,
            i18n::steam_loc_or("#ActionButtonLabelBack", "Back")
        );

        // Game Properties modal footer: strictly Select & Back (no Menu / Quick Access).
        let props = steam_page_footer_prompts(
            &Page::GameManage(570),
            false,
            false,
            false,
            (None, None),
            "Back",
            None,
        );
        let props_presses: Vec<Press> = props.iter().map(|(p, _)| *p).collect();
        assert_eq!(props_presses, vec![Press::A, Press::B]);
    }

    #[test]
    fn steam_search_and_detail_footer_use_steam_loc_back_and_omit_quick_access() {
        crate::builtin::with_language(i18n::Lang::SimplifiedChinese, || {
            let search = steam_page_footer_prompts(
                &Page::Search,
                false,
                false,
                false,
                (None, None),
                t!("Back"),
                None,
            );
            assert_eq!(
                search,
                vec![
                    (Press::Guide, t!("Menu").into()),
                    (Press::A, t!("Select").into()),
                    (Press::B, "返回".into()),
                ]
            );
            assert_ne!(search[2].1, "后退");
            assert!(!search.iter().any(|(p, _)| *p == Press::QuickAccess));

            // Drawer open over Search keeps caller Close label untouched.
            let search_drawer = steam_page_footer_prompts(
                &Page::Search,
                true,
                false,
                false,
                (None, None),
                "Close",
                None,
            );
            assert_eq!(
                search_drawer,
                vec![
                    (Press::A, t!("Select").into()),
                    (Press::B, "Close".into()),
                ]
            );

            let detail = steam_page_footer_prompts(
                &Page::Game(570),
                false,
                false,
                false,
                (Some("Favorite".into()), Some("Manage".into())),
                t!("Back"),
                None,
            );
            assert_eq!(
                detail,
                vec![
                    (Press::Guide, t!("Menu").into()),
                    (Press::Start, "选项".into()),
                    (Press::A, t!("Select").into()),
                    (Press::B, "返回".into()),
                ]
            );
            assert_eq!(
                detail[1].1,
                i18n::steam_loc_or("#ActionButtonLabelContextMenu", t!("Options"))
            );
            assert_ne!(detail[3].1, "后退");
            assert!(!detail.iter().any(|(p, _)| *p == Press::QuickAccess));

            // Modal open over Detail (e.g. gear menu) preserves Close and omits Start/QuickAccess.
            let detail_modal = steam_page_footer_prompts(
                &Page::Game(570),
                false,
                true,
                false,
                (None, None),
                "Close",
                None,
            );
            assert_eq!(
                detail_modal,
                vec![
                    (Press::A, t!("Select").into()),
                    (Press::B, "Close".into()),
                ]
            );

            // Other pages remain untouched (e.g. Page::Embedded("media", None)).
            let embedded = steam_page_footer_prompts(
                &Page::Embedded("media".into(), None),
                false,
                false,
                false,
                (None, None),
                t!("Back"),
                None,
            );
            assert_eq!(
                embedded.iter().map(|(p, _)| *p).collect::<Vec<_>>(),
                vec![Press::Guide, Press::A, Press::B, Press::QuickAccess]
            );
        });

        crate::builtin::with_language(i18n::Lang::English, || {
            let search = steam_page_footer_prompts(
                &Page::Search,
                false,
                false,
                false,
                (None, None),
                t!("Back"),
                None,
            );
            assert_eq!(
                search,
                vec![
                    (Press::Guide, t!("Menu").into()),
                    (Press::A, t!("Select").into()),
                    (Press::B, i18n::steam_loc_or("#ActionButtonLabelBack", t!("Back"))),
                ]
            );

            let detail = steam_page_footer_prompts(
                &Page::Game(570),
                false,
                false,
                false,
                (None, None),
                t!("Back"),
                None,
            );
            assert_eq!(
                detail,
                vec![
                    (Press::Guide, t!("Menu").into()),
                    (
                        Press::Start,
                        i18n::steam_loc_or("#ActionButtonLabelContextMenu", t!("Options")),
                    ),
                    (Press::A, t!("Select").into()),
                    (Press::B, i18n::steam_loc_or("#ActionButtonLabelBack", t!("Back"))),
                ]
            );
        });
    }

    #[test]
    fn w108_downloads_footer_keeps_bound_actions_and_does_not_append_quick_access() {
        crate::builtin::with_language(i18n::Lang::English, check_downloads_footer_prompts);
    }

    fn check_downloads_footer_prompts() {
        let y = i18n::steam_loc_or("#Downloads_ChangeDevice", t!("Manage Downloads"));
        let base = steam_page_footer_prompts(&Page::Tab(Tab::Downloads), false, false,
            false, (None, Some(y.clone())), t!("Back"), None);
        assert_eq!(base, vec![(Press::Guide, t!("Menu").into()), (Press::Y, y.clone()),
            (Press::Start, i18n::steam_loc_or("#ActionButtonLabelContextMenu", t!("Options"))),
            (Press::A, t!("Select").into()), (Press::B, i18n::steam_loc_or("#ActionButtonLabelBack", t!("Back")))]);

        // Standalone device (`remote_clients == 0`): MUST hide `Y 更改设备`!
        let mut standalone = base.clone();
        let now = i18n::steam_loc_or("#Downloads_MoveToTop_Tooltip", "Download now");
        downloads_focused_footer(&mut standalone, screens::DownloadFooter {
            primary: Some(now.clone()), options: true, menu: false, remote_clients: Some(0),
        });
        assert!(!standalone.iter().any(|(p, _)| *p == Press::Y), "Y Change Device must hide when remote_clients == 0");
        assert_eq!(standalone[2], (Press::A, now.clone()));

        // Multi-device (`remote_clients > 0`): preserves `Y 更改设备` while options menu is closed.
        let mut remote = base.clone();
        downloads_focused_footer(&mut remote, screens::DownloadFooter {
            primary: Some(now.clone()), options: true, menu: false, remote_clients: Some(1),
        });
        assert_eq!(remote[1], (Press::Y, y));
        assert_eq!(remote[3], (Press::A, now));

        let mut empty = base.clone();
        downloads_focused_footer(&mut empty, Default::default());
        assert!(!empty.iter().any(|(p, _)| matches!(p, Press::Start | Press::Y)));
        assert_eq!(empty[1].1, t!("Select"));

        let mut covered = base;
        downloads_focused_footer(&mut covered, screens::DownloadFooter {
            primary: None, options: true, menu: true, remote_clients: Some(2),
        });
        assert!(!covered.iter().any(|(p, _)| matches!(p, Press::Y | Press::Start)));
    }

    #[test]
    fn m31w_cancel_download_modal_footer_hides_drawers_and_dead_select() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let mut bp = BigPicture::default();
        bp.skin.set_skin(super::super::super::steam_skin_switch::ActiveSkin::SteamGameMode);
        assert!(!is_cancel_download_page(&Page::Tab(Tab::Downloads)));

        for lang in [
            i18n::Lang::SimplifiedChinese,
            i18n::Lang::English,
            i18n::Lang::French,
            i18n::Lang::Russian,
            i18n::Lang::Spanish,
        ] {
            crate::builtin::with_language(lang, || {
                let menu_label = t!("Menu").to_uppercase();
                let qam_label = t!("Quick Access").to_uppercase();
                let select_label = t!("Select").to_uppercase();
                let cancel_label = t!("Cancel").to_uppercase();

                // Normal viewports across 100% / 142% / 150%: modal hides Guide Menu
                // and Quick Access, labels B as Cancel, and keeps A Select when buttons
                // are registered this frame.
                let normal_screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(1280.0, 720.0));
                for scale in [1.0_f32, 1.42, 1.5] {
                    let mut published = None;
                    let mut hints = Vec::new();
                    let mut out = ctx.run_ui(
                        egui::RawInput {
                            focused: true,
                            screen_rect: Some(normal_screen),
                            ..Default::default()
                        },
                        |ui| {
                            screens::download_queue::publish_cancel_modal_buttons_visible(ui.ctx(), true);
                            published = screens::download_queue::cancel_modal_buttons_visible(ui.ctx());
                            hints = steam_page_footer_prompts(
                                &Page::Tab(Tab::Downloads),
                                false,
                                true,
                                false,
                                (Some("X".into()), Some("Y".into())),
                                t!("Cancel"),
                                None,
                            );
                            apply_cancel_download_footer_select(&mut hints, published);
                            draw_footer_items(&mut bp, ui, scale, normal_screen, true, 1.0, &hints);
                        },
                    );
                    textures.finish(&mut out);

                    assert_eq!(published, Some(true));
                    assert_eq!(
                        hints,
                        vec![
                            (Press::A, t!("Select").into()),
                            (Press::B, t!("Cancel").into()),
                        ]
                    );
                    let shapes = collect_shapes(&out.shapes);
                    for forbidden in [&menu_label, &qam_label] {
                        assert!(
                            !shapes.iter().any(|shape| matches!(shape, egui::Shape::Text(text)
                                if text.galley.job.text == *forbidden)),
                            "cancel modal footer must hide {forbidden} ({lang:?} @ {scale}x)"
                        );
                    }
                    assert!(
                        shapes.iter().any(|shape| matches!(shape, egui::Shape::Text(text)
                            if text.galley.job.text == select_label)),
                        "visible cancel modal buttons must show Select ({lang:?} @ {scale}x)"
                    );
                    assert!(
                        shapes.iter().any(|shape| matches!(shape, egui::Shape::Text(text)
                            if text.galley.job.text == cancel_label)),
                        "cancel modal footer must label B as Cancel ({lang:?} @ {scale}x)"
                    );
                }

                // Constrained viewport / high scale where no buttons are registered:
                // omits dead Press::A Select while keeping Cancel on B.
                let constrained_screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(240.0, 160.0));
                let mut constrained_published = None;
                let mut constrained_hints = Vec::new();
                let mut constrained_out = ctx.run_ui(
                    egui::RawInput {
                        focused: true,
                        screen_rect: Some(constrained_screen),
                        ..Default::default()
                    },
                    |ui| {
                        screens::download_queue::publish_cancel_modal_buttons_visible(ui.ctx(), false);
                        constrained_published =
                            screens::download_queue::cancel_modal_buttons_visible(ui.ctx());
                        constrained_hints = steam_page_footer_prompts(
                            &Page::Tab(Tab::Downloads),
                            false,
                            true,
                            false,
                            (Some("X".into()), Some("Y".into())),
                            t!("Cancel"),
                            None,
                        );
                        apply_cancel_download_footer_select(&mut constrained_hints, constrained_published);
                        draw_footer_items(
                            &mut bp,
                            ui,
                            1.5,
                            constrained_screen,
                            true,
                            2.0,
                            &constrained_hints,
                        );
                    },
                );
                textures.finish(&mut constrained_out);

                assert_eq!(constrained_published, Some(false));
                assert_eq!(constrained_hints, vec![(Press::B, t!("Cancel").into())]);
                let constrained_shapes = collect_shapes(&constrained_out.shapes);
                assert!(
                    !constrained_shapes.iter().any(|shape| matches!(shape, egui::Shape::Text(text)
                        if text.galley.job.text == select_label)),
                    "constrained cancel modal must not paint dead Select ({lang:?})"
                );

                // Subsequent frame without a fresh publish expires prior frame's true flag.
                let mut stale_published = Some(true);
                let mut stale_hints = Vec::new();
                let mut stale_out = ctx.run_ui(
                    egui::RawInput {
                        focused: true,
                        screen_rect: Some(normal_screen),
                        ..Default::default()
                    },
                    |ui| {
                        stale_published =
                            screens::download_queue::cancel_modal_buttons_visible(ui.ctx());
                        stale_hints = steam_page_footer_prompts(
                            &Page::Tab(Tab::Downloads),
                            false,
                            true,
                            false,
                            (None, None),
                            t!("Cancel"),
                            None,
                        );
                        apply_cancel_download_footer_select(&mut stale_hints, stale_published);
                        draw_footer_items(&mut bp, ui, 1.0, normal_screen, true, 3.0, &stale_hints);
                    },
                );
                textures.finish(&mut stale_out);

                assert_eq!(stale_published, None);
                assert_eq!(stale_hints, vec![(Press::B, t!("Cancel").into())]);
            });
        }
    }

    #[test]
    fn w103_media_footer_emits_select_game_filter_options_and_localized_back() {
        crate::builtin::with_language(i18n::Lang::SimplifiedChinese, || {
            let expected = vec![
                (Press::Guide, t!("Menu").into()),
                (Press::X, "选择游戏".into()),
                (Press::Y, "筛选".into()),
                (Press::Start, "选项".into()),
                (Press::A, "选择".into()),
                (Press::B, "返回".into()),
            ];
            let media = steam_media_footer_prompts_inner(
                false,
                false,
                screens::SteamMediaFooterActions::gallery(true),
                false,
                t!("Back"),
            );
            assert_eq!(media, expected);
            let cloud = steam_media_footer_prompts_inner(
                false, false, screens::SteamMediaFooterActions::gallery(false), false, t!("Back"),
            );
            assert_eq!(cloud, expected.iter().filter(|(p, _)| *p != Press::Start).cloned().collect::<Vec<_>>());
            // None of the three gallery commands belongs to the storage child
            // or to the background of an internal overlay.
            let overlay = steam_media_footer_prompts_inner(
                false, false, screens::SteamMediaFooterActions::default(), false, t!("Back"),
            );
            let overlay_presses: Vec<Press> = overlay.iter().map(|(p, _)| *p).collect();
            assert_eq!(
                overlay_presses,
                vec![Press::Guide, Press::A, Press::B, Press::QuickAccess]
            );
            assert_eq!(overlay[2].1, "返回");

            // Drawer open over Media preserves caller back_label (e.g. Close) untouched.
            let drawer = steam_media_footer_prompts_inner(
                true,
                false,
                screens::SteamMediaFooterActions::gallery(true),
                false,
                "Close",
            );
            assert_eq!(
                drawer,
                vec![
                    (Press::A, "选择".into()),
                    (Press::B, "Close".into()),
                ]
            );
        });
    }
    #[test]
    fn w17_properties_header_lives_in_scroll_fade_two_column_rail_group() {
        let game = Page::GameManage(440);
        let group = SteamHeaderGroup::for_route(&game);
        assert_eq!(
            group,
            SteamHeaderGroup::ScrollFade { left: SteamHeaderLeftSlot::HiddenOverTwoColumnRail }
        );
        assert!(!group.is_opaque_backdrop(false));
        assert!(group.is_opaque_backdrop(true));
        assert!(
            SteamHeaderGroup::resolve(SteamHeaderContext {
                page: &game,
                is_login: false,
                in_game_normal_play: false,
                controller_view_fullscreen: false,
                overlay: SteamOverlayKind::Modal,
            })
            .is_opaque_backdrop(false)
        );
        assert_eq!(
            SteamHeaderGroup::for_route(&Page::Settings),
            SteamHeaderGroup::ScrollFade { left: SteamHeaderLeftSlot::HiddenOverTwoColumnRail }
        );
        assert_eq!(
            SteamHeaderGroup::for_route(&Page::Game(440)),
            SteamHeaderGroup::ScrollFade { left: SteamHeaderLeftSlot::Native }
        );
    }

    #[test]
    fn tb0c_left_menu_top_bar_never_degrades_and_restores_full_brightness_ink() {
        use crate::bigpicture::{menu::Menu, steam_skin_switch::ActiveSkin};
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0));
        let mut bp = BigPicture::default();
        bp.skin.set_skin(ActiveSkin::SteamGameMode);
        bp.menu = Some(Menu::new(0.0));
        let mut disabled_restored_opacity = 0.0;
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            // Left Menu resolves to OverlaySuppressed { LeftMenuScrim } on ANY visible route
            // (including Downloads / Store / Friends / Search, not just 5 whitelisted routes).
            for page in [
                Page::Tab(Tab::Home),
                Page::Tab(Tab::Downloads),
                Page::Tab(Tab::Store),
                Page::Tab(Tab::Friends),
                Page::Search,
                Page::GameManage(570),
            ] {
                let group = resolve_header_group(&bp, ui, &page, false);
                assert_eq!(
                    group,
                    SteamHeaderGroup::OverlaySuppressed {
                        backdrop: SteamOverlayBackdrop::LeftMenuScrim,
                    },
                    "open Left Menu over {page:?} must stay in OverlaySuppressed"
                );
                assert!(overlay_shows_menu_prompt(&bp, group, false));
                assert!(!overlay_shows_menu_prompt(&bp, group, true));
            }
            let mut bar_ui = ui.new_child(egui::UiBuilder::new().max_rect(screen));
            bar_ui.disable();
            restore_covered_status_ink(&mut bar_ui);
            disabled_restored_opacity = bar_ui.opacity();
        });
        textures.finish(&mut out);
        assert!((disabled_restored_opacity - 1.0).abs() < 0.001, "covered status ink must restore to full luma=255");
    }

    #[test]
    fn tb0c_left_menu_footer_uses_59px_translucent_bar_and_dynamic_controller_glyphs() {
        use crate::bigpicture::{menu::Menu, steam_skin_switch::ActiveSkin};
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        ui::install_fonts(&ctx);
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0));
        let mut bp = BigPicture::default();
        bp.skin.set_skin(ActiveSkin::SteamGameMode);
        bp.menu = Some(Menu::new(0.0));
        let hints = vec![
            (Press::Guide, t!("Menu").into()),
            (Press::A, t!("Select").into()),
            (Press::B, t!("Close").into()),
        ];
        // Simulate 1.7665 inflated Odin scale -> footer must still lock to ~59px (41.5 * 1.42)
        // with translucent rgba(0,0,0,0.50) fill and NEVER hardcode a "STEAM" text pill on Xbox.
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            draw_footer_items(&mut bp, ui, 1.7665, screen, true, 1.0, &hints);
        });
        textures.finish(&mut out);
        let shapes = collect_shapes(&out.shapes);
        let bg = shapes.iter().find_map(|s| match s {
            egui::Shape::Rect(r) if (r.rect.width() - 1920.0).abs() < 0.5 && r.rect.bottom() == 1080.0 => Some((r.rect, r.fill)),
            _ => None,
        }).expect("left menu footer background");
        assert!((bg.0.height() - 41.5 * 1.42).abs() < 0.1, "expected ~58.93px footer, got {}", bg.0.height());
        assert_eq!(bg.1, SpPalette::BAR_TRANSLUCENT_BG, "launcher drawer footer must composite rgba(0,0,0,0.50)");
        let has_steam = shapes.iter().any(|s| matches!(s, egui::Shape::Text(t) if t.galley.job.text == "STEAM"));
        assert_eq!(
            has_steam,
            bp.active_glyph_family(true) == GlyphFamily::SteamDeck,
            "STEAM text pill must only appear for SteamDeck family, never hardcoded"
        );
    }

    #[test]
    fn w91_b1_aurora_default_skin_unaffected_by_steam_chrome_updates() {
        use crate::bigpicture::steam_skin_switch::ActiveSkin;
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0));
        let mut bp = BigPicture::default();
        bp.skin.set_skin(ActiveSkin::AuroraDefault);
        assert!(!bp.is_steam_skin());
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            assert!(standard_launcher_chrome_scale(&mut bp, ui, screen, 1.5, false, false).is_none());
            assert!(home_footer_art_band(&mut bp, ui, 1.5).is_none());
        });
        textures.finish(&mut out);
    }

    #[test]
    fn w92_b5_decky_subpage_and_file_picker_keep_modern_steamos_chrome_no_wattage() {
        use crate::bigpicture::{
            quick_access::{QuickAccess, Section},
            steam_skin_switch::ActiveSkin,
        };
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        ui::install_fonts(&ctx);
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0));
        let mut bp = BigPicture::default();
        bp.skin.set_skin(ActiveSkin::SteamGameMode);

        // Simulate QAM states where `QuickAccess::ordinary_launcher_chrome()` returns false
        // (Decky plugin subpages, Decky native file picker, return-frame protection, closing).
        let mut qa = QuickAccess::new(1.0, Section::System);
        #[cfg(target_os = "linux")]
        {
            qa.section = Section::Decky;
        }
        qa.close(2.0);
        assert!(
            !qa.ordinary_launcher_chrome(),
            "test fixture must exercise the ordinary_launcher_chrome() == false regression path"
        );
        bp.quick_access = Some(qa);

        let scale = steam_launcher_css_scale(screen, 1.7665, 1.0);
        let mut restored_opacity = 0.0;
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            let group = resolve_header_group(&bp, ui, &Page::Tab(Tab::Downloads), false);
            assert_eq!(
                group,
                SteamHeaderGroup::OverlaySuppressed {
                    backdrop: SteamOverlayBackdrop::QamPassThrough,
                },
                "QAM Decky subpage / native file picker must map to OverlaySuppressed QamPassThrough"
            );
            assert!(overlay_shows_menu_prompt(&bp, group, false));
            assert!(!overlay_shows_menu_prompt(&bp, group, true));

            // Simulate `bar_ui.disable()` from `mod.rs::frame` when overlay covers background.
            let mut bar_ui = ui.new_child(egui::UiBuilder::new().max_rect(screen));
            bar_ui.disable();
            restore_covered_status_ink(&mut bar_ui);
            restored_opacity = bar_ui.opacity();
            assert!(!bar_ui.is_enabled(), "restoring ink must not re-enable covered input");

            let appearance = appearance_for_header_group(group, &Page::Tab(Tab::Downloads), false);
            let layout = compute_top_bar_layout(screen, scale, false, false, false, true, appearance);
            let state = TopBarState {
                bg_opacity: 1.0,
                opaque: true,
                page_title: None,
                search_focused: false,
                home_edge_search: false,
                search_placeholder: "",
                download_summary: None,
                download_focused: false,
                unread_notifications: 1,
                bell_focused: false,
                recording: HeaderRecording::Stopped,
                bluetooth: HeaderBluetooth::Hidden,
                wifi_strength: Some(4),
                battery_percent: Some(92),
                battery_charging: true,
                clock_text: "2:35 AM",
                avatar_initials: "A",
                presence: UserPresence::Online,
                avatar_focused: false,
                skip_avatar_fill: false,
            };
            paint_top_bar_with_home_marks(bar_ui.painter(), &layout, &state, appearance, None);
        });
        textures.finish(&mut out);
        assert!((restored_opacity - 1.0).abs() < 0.001, "covered status ink must restore to full brightness");

        let shapes = collect_shapes(&out.shapes);
        let appearance = appearance_for_header_group(
            SteamHeaderGroup::OverlaySuppressed { backdrop: SteamOverlayBackdrop::QamPassThrough },
            &Page::Tab(Tab::Downloads),
            false,
        );
        let layout = compute_top_bar_layout(screen, scale, false, false, false, true, appearance);
        // 1. Quarter-circle fan Wi-Fi (10-vertex wedge mesh + 3 concentric 9-point arcs), NOT 4 vertical bars.
        assert_wifi_cell(&shapes, layout.wifi_rect, HeaderWifi::Connected(Some(4)));
        // 2. Solid SteamOS bell silhouette (zero hollow Phosphor BELL text fallback).
        assert!(shapes.iter().any(|s| matches!(s, egui::Shape::Path(path)
            if path.closed && path.fill == SpPalette::HIGH_EMPHASIS
                && path.points.iter().all(|pt| layout.bell_rect.contains(*pt)))));
        assert!(!shapes.iter().any(|s| matches!(s, egui::Shape::Text(t)
            if t.galley.job.text == icons::BELL)));
        // 3. Green charging battery fill + 6-vertex white lightning bolt, ZERO wattage or % text.
        let bat = layout.battery_rect.unwrap();
        assert!(shapes.iter().any(|s| matches!(s, egui::Shape::Rect(r)
            if r.fill == SpPalette::PLAY_GREEN && bat.contains_rect(r.rect))));
        assert!(shapes.iter().any(|s| matches!(s, egui::Shape::Mesh(m)
            if m.vertices.len() == 6 && m.vertices.iter().all(|v| bat.contains(v.pos)))));
        assert!(!shapes.iter().any(|s| matches!(s, egui::Shape::Text(t)
            if t.galley.job.text.contains('W') || t.galley.job.text.contains('%'))));
        // 4. Full-brightness white clock un-elided.
        assert!(shapes.iter().any(|s| matches!(s, egui::Shape::Text(t)
            if t.galley.job.text == "2:35 AM" && !t.galley.elided)));
    }

    #[test]
    fn w92_b5_shortcut_file_picker_chrome_preserves_dynamic_controller_menu_prompt() {
        // Verify unified footer renders dynamic bottom-left Menu prompt across all controller
        // families (NEVER hardcoding a STEAM pill on Xbox / PlayStation / Nintendo / Keyboard).
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        ui::install_fonts(&ctx);
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0));
        let scale = steam_launcher_css_scale(screen, 1.7665, 1.0);
        let bar_h = standard_launcher_footer_height(screen, scale);
        let bar = Rect::from_min_max(pos2(0.0, screen.bottom() - bar_h), screen.max);
        let appearance = appearance_for_header_group(
            SteamHeaderGroup::OverlaySuppressed { backdrop: SteamOverlayBackdrop::ModalPassThrough },
            &Page::Tab(Tab::Library),
            false,
        );

        for (family, expected_menu_text) in [
            (GlyphFamily::SteamDeck, Some("STEAM")),
            (GlyphFamily::Xbox, None),
            (GlyphFamily::PlayStation, Some("PS")),
            (GlyphFamily::Nintendo, Some("HOME")),
            (GlyphFamily::Keyboard, Some("Home")),
        ] {
            let menu_glyph = SteamGlyph::from_press(Press::Guide, family);
            let prompts = [
                FooterPrompt {
                    glyph: menu_glyph,
                    label: "Menu",
                    align_left: true,
                    flashed: false,
                    hint_index: 0,
                },
                FooterPrompt {
                    glyph: SteamGlyph::from_press(Press::A, family),
                    label: "Select",
                    align_left: false,
                    flashed: false,
                    hint_index: 1,
                },
                FooterPrompt {
                    glyph: SteamGlyph::from_press(Press::B, family),
                    label: "Close",
                    align_left: false,
                    flashed: false,
                    hint_index: 2,
                },
            ];
            let mut hits = Vec::new();
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                hits = paint_footer_chrome_with_material(
                    ui.painter(), bar, &prompts, family, scale, false, false, appearance, None,
                );
            });
            textures.finish(&mut out);
            let shapes = collect_shapes(&out.shapes);
            assert_eq!(hits.len(), 3);
            let left_slot = hits[0].1;
            assert!(left_slot.center().x < bar.center().x, "Menu prompt must align bottom-left");
            let has_steam = shapes.iter().any(|s| matches!(s, egui::Shape::Text(t)
                if left_slot.contains(t.visual_bounding_rect().center()) && t.galley.job.text == "STEAM"));
            assert_eq!(
                has_steam,
                expected_menu_text == Some("STEAM"),
                "STEAM pill must never be hardcoded for {family:?}"
            );
            if let Some(expected) = expected_menu_text {
                assert!(shapes.iter().any(|s| matches!(s, egui::Shape::Text(t)
                    if left_slot.contains(t.visual_bounding_rect().center()) && t.galley.job.text == expected)),
                    "expected `{expected}` menu glyph for {family:?}"
                );
            }
            if family == GlyphFamily::Xbox {
                assert_eq!(
                    shapes.iter().filter(|s| matches!(s, egui::Shape::Path(path)
                        if !path.closed && path.points.len() == 5
                            && path.points.iter().all(|pt| left_slot.contains(*pt)))).count(),
                    2,
                    "Xbox must paint XboxGuide X arcs instead of STEAM pill"
                );
            }
        }
    }

    #[test]
    fn sh1_steam_header_group_exhaustively_covers_all_routes_and_all_four_groups() {
        use crate::bigpicture::{ChatTarget, MarketTab};
        use SteamHeaderGroup::*;
        use SteamHeaderLeftSlot::*;

        #[allow(unused_mut)]
        let mut cases: Vec<(Page, SteamHeaderGroup)> = vec![
            // Group A: ScrollFade (`Ai`)
            (Page::Tab(Tab::Home), ScrollFade { left: HomeIcon }),
            (Page::Tab(Tab::Library), ScrollFade { left: ExpandedSearch }),
            (Page::Search, ScrollFade { left: ExpandedSearch }),
            (Page::HiddenGames(1), ScrollFade { left: ExpandedSearch }),
            (Page::Settings, ScrollFade { left: HiddenOverTwoColumnRail }),
            (Page::GameManage(570), ScrollFade { left: HiddenOverTwoColumnRail }),
            (Page::GameLanguage(570), ScrollFade { left: HiddenOverTwoColumnRail }),
            (Page::Tab(Tab::Downloads), ScrollFade { left: Native }),
            (Page::Tab(Tab::Friends), ScrollFade { left: Native }),
            (Page::Game(570), ScrollFade { left: Native }),
            (Page::Controller(570), ScrollFade { left: Native }),
            (Page::ControllerCalibration(1, 570), ScrollFade { left: Native }),
            (Page::Notifications, ScrollFade { left: Native }),
            (Page::Friend(2), ScrollFade { left: Native }),
            (Page::Group(3), ScrollFade { left: Native }),
            (Page::Chat(ChatTarget::Friend(2)), ScrollFade { left: Native }),
            (Page::Voice(model::voice::VoiceSessionScope { account: 1, epoch: 1 }, crate::bigpicture::steam_ui::VoiceRoute::Friends(None)), ScrollFade { left: Native }),
            (Page::Install(570), ScrollFade { left: Native }),
            // Group B: OpaqueBlack (`rn`)
            (Page::Tab(Tab::Store), OpaqueBlack { left: Native }),
            (Page::StoreApp(570), OpaqueBlack { left: Native }),
            (Page::DiscoveryQueue(0), OpaqueBlack { left: Native }),
            (Page::Cart, OpaqueBlack { left: Native }),
            (Page::Wishlist, OpaqueBlack { left: Native }),
            (Page::Market(MarketTab::Listings), OpaqueBlack { left: Native }),
            (Page::Review(570, "r1".into()), OpaqueBlack { left: Native }),
            (Page::News(570, 0), OpaqueBlack { left: Native }),
            (Page::Profile(1), OpaqueBlack { left: Native }),
            (Page::ProfileGames(1), OpaqueBlack { left: Native }),
            (Page::ProfileBadges(1), OpaqueBlack { left: Native }),
            (Page::ProfileCards(1, 570, false), OpaqueBlack { left: Native }),
            (Page::ProfileReviews(1), OpaqueBlack { left: Native }),
            (Page::ProfileGroups(1), OpaqueBlack { left: Native }),
            (Page::ProfileEdit, OpaqueBlack { left: Native }),
            (Page::Support(1, Some(570)), OpaqueBlack { left: Native }),
            (Page::Embedded("community".into(), None), OpaqueBlack { left: Native }),
            (Page::Embedded("bp-family-management".into(), None), OpaqueBlack { left: Native }),
            // Group D: Hidden (`0px`)
            (Page::Shots(570, 0), Hidden),
            (Page::Video(570, 0), Hidden),
        ];
        #[cfg(target_os = "linux")]
        cases.extend([
            (Page::Compatibility(570), ScrollFade { left: HiddenOverTwoColumnRail }),
            (Page::Media(570), ScrollFade { left: Native }),
        ]);
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        cases.extend([
            (Page::LocalCollections(1, 570), ScrollFade { left: ExpandedSearch }),
            (Page::DeviceCollections(1, None), ScrollFade { left: ExpandedSearch }),
            (Page::Workshop(1, 570, None), OpaqueBlack { left: Native }),
            (Page::Broadcasts(1, None), OpaqueBlack { left: Native }),
            (
                Page::CommunityNews(1, screens::community_news::View::Headlines(0)),
                OpaqueBlack { left: Native },
            ),
        ]);

        assert!(cases.len() >= 37, "expected comprehensive Page::* coverage, got {}", cases.len());
        for (page, expected) in &cases {
            assert_eq!(SteamHeaderGroup::for_route(page), *expected, "route mismatch for {page:?}");
            // Group D: Login, in-game normal play, and fullscreen controller view always resolve Hidden.
            assert_eq!(
                SteamHeaderGroup::resolve(SteamHeaderContext {
                    page,
                    is_login: true,
                    in_game_normal_play: false,
                    controller_view_fullscreen: false,
                    overlay: SteamOverlayKind::None,
                }),
                Hidden
            );
            assert_eq!(
                SteamHeaderGroup::resolve(SteamHeaderContext {
                    page,
                    is_login: false,
                    in_game_normal_play: true,
                    controller_view_fullscreen: false,
                    overlay: SteamOverlayKind::None,
                }),
                Hidden
            );
            assert_eq!(
                SteamHeaderGroup::resolve(SteamHeaderContext {
                    page,
                    is_login: false,
                    in_game_normal_play: false,
                    controller_view_fullscreen: true,
                    overlay: SteamOverlayKind::None,
                }),
                Hidden
            );
            // Group C: overlays suppress every visible route without dropping into legacy fallback.
            if *expected != Hidden {
                for (overlay, backdrop) in [
                    (SteamOverlayKind::LeftMenu, SteamOverlayBackdrop::LeftMenuScrim),
                    (SteamOverlayKind::Qam, SteamOverlayBackdrop::QamPassThrough),
                    (SteamOverlayKind::Modal, SteamOverlayBackdrop::ModalPassThrough),
                ] {
                    assert_eq!(
                        SteamHeaderGroup::resolve(SteamHeaderContext {
                            page,
                            is_login: false,
                            in_game_normal_play: false,
                            controller_view_fullscreen: false,
                            overlay,
                        }),
                        OverlaySuppressed { backdrop },
                        "overlay {overlay:?} over {page:?}"
                    );
                }
            }
        }
    }

    #[test]
    fn w42_root_chrome_calibrates_full_output_once_and_preserves_manual_scale() {
        use crate::bigpicture::system::display_ergonomics::ViewScalePreference::{Auto, Manual};
        for ppp in [1.0, 1.25, 2.0] {
            let screen = Rect::from_min_size(pos2(11.0, 19.0), vec2(1920.0 / ppp, 1080.0 / ppp));
            let chrome = root_launcher_geometry_scale_value(screen, ppp, Auto { restore: 1.35 }, 1.38 / ppp)
                .unwrap();
            assert!((chrome * ppp - 1.42).abs() < 1e-5);
            for multiplier in [1.0, 1.25, 1.5] {
                let picture = 1.38 * multiplier / ppp;
                assert_eq!(root_launcher_geometry_scale_value(screen, ppp, Manual(multiplier), picture),
                    Some(picture));
            }
        }
        let small = Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 720.0));
        let auto = Auto { restore: 1.0 };
        assert_eq!(root_launcher_geometry_scale_value(small, 1.0, auto, 0.91), Some(1.0));
        assert_eq!(root_launcher_geometry_scale_value(Rect::NOTHING, 1.0, auto, 1.38), None);
        assert_eq!(root_launcher_geometry_scale_value(small, f32::NAN, auto, 1.38), None);
    }

    #[test]
    fn w42_root_chrome_reserves_and_paints_same_pass_without_home_scale() {
        use crate::bigpicture::{steam_skin_switch::ActiveSkin, system::display_ergonomics::ViewScalePreference};
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0));
        let mut bp = BigPicture::default();
        bp.skin.set_skin(ActiveSkin::SteamGameMode);
        bp.stack = vec![Page::Tab(Tab::Home)];
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            publish_root_launcher_geometry(ui.ctx(), screen, Some(ViewScalePreference::Auto { restore: 1.0 }), 1.38);
            let chrome = standard_launcher_chrome_scale(&mut bp, ui, screen, 1.15, true, false).unwrap();
            assert_eq!(launcher_footer_view_scale(&bp, ui, screen, 1.15, true, false), Some(chrome));
            assert!((chrome - 1.42).abs() < 1e-5);
            assert!((reserved_header_height(&mut bp, ui, screen, 1.15, false) - 56.8).abs() < 1e-3);
            assert!((reserved_footer_height(&mut bp, ui, screen, 1.15) - 58.93).abs() < 1e-3);
            assert_eq!(standard_launcher_chrome_scale(&mut bp, ui, screen, 1.15, true, true), None);
            assert_eq!(launcher_footer_view_scale(&bp, ui, screen, 1.15, true, true), None);
        });
        textures.finish(&mut out);
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            assert_eq!(root_launcher_geometry_scale(ui.ctx()), None);
            assert_eq!(standard_launcher_chrome_scale(&mut bp, ui, screen, 1.15, true, false), Some(1.15));
        });
        textures.finish(&mut out);
    }

    #[test]
    fn w52_m27e_launcher_chrome_scale_switch_and_focus_hits_stay_aligned_across_ppp() {
        use crate::bigpicture::{
            steam_skin_switch::ActiveSkin,
            system::display_ergonomics::ViewScalePreference::{Auto, Manual},
        };

        let root = egui::ViewportId::ROOT;
        let flags = Re5Indicators {
            settings: true, bell: true, battery: true, avatar: true, ..Default::default()
        };
        let hints: [(Press, String); 3] = [
            (Press::Guide, t!("Menu").into()),
            (Press::A, t!("Select").into()),
            (Press::B, t!("Back").into()),
        ];

        for ppp in [1.0_f32, 1.25, 1.42, 2.0] {
            let ctx = egui::Context::default();
            let mut textures = crate::test_textures::FrameTextures::default();
            install_chrome_footer_test_fonts(&ctx);
            let screen = Rect::from_min_size(Pos2::ZERO, vec2(1920.0 / ppp, 1080.0 / ppp));
            let mut bp = BigPicture::default();
            bp.active = true;
            bp.settings.set_accessibility_for_test(Default::default());
            bp.skin.set_skin(ActiveSkin::SteamGameMode);

            let modes = [
                (Auto { restore: 1.25 }, 1.38 / ppp, 1.42 / ppp),
                (Manual(1.25), 1.38 * 1.25 / ppp, 1.38 * 1.25 / ppp),
                (Manual(1.0), 1.38 / ppp, 1.38 / ppp),
                (Auto { restore: 1.0 }, 1.38 / ppp, 1.42 / ppp),
            ];
            for (mode, picture, expected_chrome) in modes {
                for (page, page_scale) in [
                    (Page::Settings, picture),
                    (Page::Tab(Tab::Home), picture * (5.0 / 6.0)),
                ] {
                    bp.stack = vec![page];
                    let mut raw = egui::RawInput { focused: true, screen_rect: Some(screen), ..Default::default() };
                    raw.viewports.get_mut(&root).unwrap().native_pixels_per_point = Some(ppp);
                    let mut out = ctx.run_ui(raw, |ui| {
                        publish_root_launcher_geometry_with_text(ui.ctx(), screen, Some(mode), picture, 1.0);
                        let chrome = standard_launcher_chrome_scale(&mut bp, ui, screen, page_scale, true, false)
                            .expect("standard root launcher chrome scale");
                        assert!((chrome - expected_chrome).abs() < 1e-4);
                        assert_eq!(launcher_footer_view_scale(&bp, ui, screen, page_scale, true, false), Some(chrome));
                        let top_h = reserved_header_height(&mut bp, ui, screen, page_scale, false);
                        let bot_h = reserved_footer_height(&mut bp, ui, screen, page_scale);
                        assert!((top_h * ppp - 40.0 * expected_chrome * ppp).abs() < 1e-2);
                        assert!((bot_h * ppp - 41.5 * expected_chrome * ppp).abs() < 1e-2);

                        // Header focus/hit rects must match the reserved bar without overlap.
                        let layout = re5_header_layout_with_text(
                            screen, chrome, Re5Left::Icon, flags, false, None,
                            Re5Activity::default(), Re5TextSizing { factor: 1.0, ..Default::default() },
                        );
                        let cells = layout.live.expect("live header cells");
                        assert!((layout.bar_rect.height() - top_h).abs() < 1e-3);
                        let targets = [
                            layout.search_rect,
                            cells.settings.expect("settings cell"),
                            layout.bell_rect,
                            cells.avatar_hit.expect("avatar hit cell"),
                        ];
                        for (i, rect) in targets.iter().enumerate() {
                            assert!(rect.is_positive() && layout.bar_rect.contains_rect(*rect));
                            assert!(targets[..i].iter().all(|other| !rect.intersect(*other).is_positive()));
                        }
                    });
                    textures.finish(&mut out);
                }
            }

            // Real pointer focus/hit test on the live footer across Auto (1.42x) and Manual (1.25x).
            bp.stack = vec![Page::Settings];
            let (idx, (_, label)) = hints.iter().enumerate().find(|(_, (p, _))| *p == Press::B).unwrap();
            let mut run_footer = |bp: &mut BigPicture, mode, picture, events| {
                let mut raw = egui::RawInput {
                    focused: true, screen_rect: Some(screen), events, ..Default::default()
                };
                raw.viewports.get_mut(&root).unwrap().native_pixels_per_point = Some(ppp);
                let mut bar_h = 0.0;
                let mut back_widget = None;
                let mut out = ctx.run_ui(raw, |ui| {
                    publish_root_launcher_geometry_with_text(ui.ctx(), screen, Some(mode), picture, 1.0);
                    bar_h = reserved_footer_height(bp, ui, screen, picture);
                    let scope = footer_action_scope(bp, ui.ctx());
                    draw_footer_items(bp, ui, picture, screen, true, 1.0, &hints);
                    let id = Id::unique(("bp-steam-footer", &scope, idx, label));
                    // Read the same-pass widget before end_pass swaps prev_pass/this_pass
                    // (post-pass ctx.read_response reads stale this_pass from the prior frame).
                    back_widget = ui.ctx().viewport(|v| v.this_pass.widgets.get(id).copied());
                });
                textures.finish(&mut out);
                (bar_h, back_widget)
            };
            let click_at = |pos, pressed| vec![
                egui::Event::PointerMoved(pos),
                egui::Event::PointerButton {
                    pos, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE,
                },
            ];
            let auto_mode = Auto { restore: 1.25 };
            let manual_mode = Manual(1.25);
            let mut auto_hit = Rect::NOTHING;
            let mut manual_hit = Rect::NOTHING;
            for (mode, picture, expected_chrome) in [
                (auto_mode, 1.38 / ppp, 1.42 / ppp),
                (manual_mode, 1.38 * 1.25 / ppp, 1.38 * 1.25 / ppp),
            ] {
                bp.pointer_hint = None;
                let (bar_h, widget) = run_footer(&mut bp, mode, picture, vec![]);
                assert!((bar_h * ppp - 41.5 * expected_chrome * ppp).abs() < 1e-2);
                let bar = Rect::from_min_max(pos2(screen.left(), screen.bottom() - bar_h), screen.max);
                let widget = widget.expect("painted footer Back target");
                let hit_rect = widget.rect;
                assert_eq!(widget.interact_rect, hit_rect);
                assert!(bar.contains_rect(hit_rect));
                assert!((hit_rect.top() - bar.top()).abs() < 1e-2,
                    "Back top aligned with {mode:?} bar at {ppp} ppp");
                assert!((hit_rect.bottom() - bar.bottom()).abs() < 1e-2,
                    "Back bottom aligned with {mode:?} bar at {ppp} ppp");
                if mode == auto_mode {
                    auto_hit = hit_rect;
                } else {
                    manual_hit = hit_rect;
                    assert!(manual_hit.top() < auto_hit.top() - 1.0 / ppp,
                        "Manual(1.25) Back target must expand above Auto(1.42x) at {ppp} ppp");
                }

                // Click above the reserved footer band must never trigger a footer press.
                let above = pos2(hit_rect.center().x, bar.top() - 8.0 / ppp);
                let _ = run_footer(&mut bp, mode, picture, click_at(above, true));
                let _ = run_footer(&mut bp, mode, picture, click_at(above, false));
                assert_eq!(bp.pointer_hint.take(), None);

                // A near miss is within egui's widget-picking radius. Neither
                // entering after press nor leaving before release is a footer click.
                let x = hit_rect.center().x;
                let inside = pos2(x, hit_rect.top() + 1.0 / ppp);
                let outside = pos2(x, hit_rect.top() - 1.0 / ppp);
                for (down, up) in [(outside, inside), (inside, outside)] {
                    let _ = run_footer(&mut bp, mode, picture, click_at(down, true));
                    let _ = run_footer(&mut bp, mode, picture, click_at(up, false));
                    assert_eq!(bp.pointer_hint.take(), None, "crossed Back edge at {ppp} ppp");
                }

                // Same-frame motion after a primary edge outside the slot cannot spoof
                // an in-slot press or release by overwriting pointer.interact_pos.
                let _ = run_footer(&mut bp, mode, picture, vec![
                    egui::Event::PointerMoved(outside),
                    egui::Event::PointerButton {
                        pos: outside, button: egui::PointerButton::Primary, pressed: true,
                        modifiers: egui::Modifiers::NONE,
                    },
                    egui::Event::PointerMoved(inside),
                ]);
                let _ = run_footer(&mut bp, mode, picture, click_at(inside, false));
                assert_eq!(bp.pointer_hint.take(), None,
                    "same-frame press outside then move inside Back at {ppp} ppp");

                let _ = run_footer(&mut bp, mode, picture, click_at(inside, true));
                let _ = run_footer(&mut bp, mode, picture, vec![
                    egui::Event::PointerMoved(outside),
                    egui::Event::PointerButton {
                        pos: outside, button: egui::PointerButton::Primary, pressed: false,
                        modifiers: egui::Modifiers::NONE,
                    },
                    egui::Event::PointerMoved(inside),
                ]);
                assert_eq!(bp.pointer_hint.take(), None,
                    "same-frame release outside then move inside Back at {ppp} ppp");

                // Click on the painted scaled Back target must queue Press::B.
                let pos = hit_rect.center();
                let _ = run_footer(&mut bp, mode, picture, click_at(pos, true));
                let _ = run_footer(&mut bp, mode, picture, click_at(pos, false));
                assert_eq!(bp.pointer_hint.take(), Some(Press::B));
            }

            // A press started at Auto (1.42x) must retire if scale switches to Manual (1.25x) before release.
            bp.pointer_hint = None;
            let _ = run_footer(&mut bp, auto_mode, 1.38 / ppp, vec![]);
            let _ = run_footer(&mut bp, auto_mode, 1.38 / ppp, click_at(auto_hit.center(), true));
            let _ = run_footer(&mut bp, manual_mode, 1.38 * 1.25 / ppp, click_at(auto_hit.center(), false));
            assert_eq!(bp.pointer_hint.take(), None);

            // A press 1px above the visible Auto (1.42x) Back edge must not be captured when
            // scale expands to Manual (1.25x) in the same press frame, even though the point
            // lands inside the newly enlarged Manual target and within egui's interact_radius.
            let overlap = auto_hit.intersect(manual_hit);
            assert!(overlap.is_positive(), "Auto and Manual Back slots must overlap at {ppp} ppp");
            let seam = pos2(overlap.center().x, auto_hit.top() - 1.0 / ppp);
            assert!(!auto_hit.contains(seam) && manual_hit.contains(seam));
            let _ = run_footer(&mut bp, auto_mode, 1.38 / ppp, vec![]);
            let _ = run_footer(&mut bp, manual_mode, 1.38 * 1.25 / ppp, click_at(seam, true));
            let _ = run_footer(&mut bp, manual_mode, 1.38 * 1.25 / ppp, click_at(seam, false));
            assert_eq!(bp.pointer_hint.take(), None,
                "same-frame scale expansion captured outside Auto Back at {ppp} ppp");

            // Once Manual (1.25x) is visible on screen, a fresh click at that same point succeeds.
            let _ = run_footer(&mut bp, manual_mode, 1.38 * 1.25 / ppp, click_at(seam, true));
            let _ = run_footer(&mut bp, manual_mode, 1.38 * 1.25 / ppp, click_at(seam, false));
            assert_eq!(bp.pointer_hint.take(), Some(Press::B));
        }
    }

    #[test]
    fn w52_root_chrome_text_keeps_auto_and_manual_same_pass_geometry() {
        use crate::bigpicture::{steam_skin_switch::ActiveSkin, system::display_ergonomics::ViewScalePreference::{Auto, Manual}};
        let mut bp = BigPicture::default();
        bp.skin.set_skin(ActiveSkin::SteamGameMode);
        for ppp in [1.0_f32, 1.42] {
            let ctx = egui::Context::default();
            let mut textures = crate::test_textures::FrameTextures::default();
            let screen = Rect::from_min_size(Pos2::ZERO, vec2(1920.0 / ppp, 1080.0 / ppp));
            for (mode, picture, expected) in [
                (Auto { restore: 1.0 }, 1.0 / ppp, 1.42 / ppp),
                (Manual(1.0), 1.0 / ppp, 1.0 / ppp),
                (Manual(1.15), 1.15 / ppp, 1.15 / ppp),
                (Manual(1.25), 1.25 / ppp, 1.25 / ppp),
                (Manual(1.5), 1.5 / ppp, 1.5 / ppp),
            ] {
                let mut previous = None;
                for text in [1.0_f32, 1.1, 1.15, 1.25, 1.5] {
                    let mut raw = egui::RawInput { screen_rect: Some(screen), ..Default::default() };
                    raw.viewports.get_mut(&egui::ViewportId::ROOT).unwrap().native_pixels_per_point = Some(ppp);
                    let mut out = ctx.run_ui(raw, |ui| {
                        // One root snapshot, even when the painted page changes
                        // and the page-private Home multiplier changes with it.
                        publish_root_launcher_geometry_with_text(ui.ctx(), screen, Some(mode), picture, text);
                        let mut heights = None;
                        for (page, page_scale) in [(Page::Tab(Tab::Home), picture * (5.0 / 6.0)),
                                                   (Page::Settings, picture)] {
                            bp.stack = vec![page];
                            let chrome = standard_launcher_chrome_scale(&mut bp, ui, screen, page_scale, true, false);
                            assert!((chrome.unwrap() - expected).abs() < 1.0e-4);
                            assert_eq!(launcher_footer_view_scale(&bp, ui, screen, page_scale, true, false), chrome);
                            assert_eq!(launcher_header_text_factor(ui.ctx(), chrome), text);
                            assert_eq!(launcher_footer_text_factor(&mut bp, ui.ctx()), text);
                            let top = reserved_header_height(&mut bp, ui, screen, page_scale, false);
                            let bottom = reserved_footer_height(&mut bp, ui, screen, page_scale);
                            assert!((top - header_height_with_text(screen, expected, text)).abs() < 1.0e-3);
                            assert!((bottom - footer_height_with_text(screen, expected, text, true)).abs() < 1.0e-3);
                            assert!(bottom <= screen.height() * FOOTER_MAX_SCREEN_HEIGHT_SHARE + 1.0e-3);
                            if text > 1.0 {
                                assert!(bottom < standard_launcher_footer_height(screen, expected)
                                    + 18.0 * expected * (text - 1.0));
                            }
                            if let Some((old_top, old_bottom)) = heights {
                                assert_eq!((top, bottom), (old_top, old_bottom));
                            }
                            heights = Some((top, bottom));
                            assert!(standard_launcher_chrome_scale(&mut bp, ui, screen, page_scale, true, true).is_none());
                            assert_eq!(launcher_header_text_factor(ui.ctx(), None), 1.0);
                        }
                        // Do not change the existing non-stock body/menu projection.
                        assert_eq!(root_launcher_geometry_scale(ui.ctx()).is_some(), text == 1.0);
                        let (top, bottom) = heights.unwrap();
                        if let Some((old_top, old_bottom)) = previous {
                            assert!(top > old_top && bottom >= old_bottom);
                        }
                        previous = Some((top, bottom));
                    });
                    textures.finish(&mut out);
                }
            }
            let mut raw = egui::RawInput { screen_rect: Some(screen), ..Default::default() };
            raw.viewports.get_mut(&egui::ViewportId::ROOT).unwrap().native_pixels_per_point = Some(ppp);
            let mut out = ctx.run_ui(raw, |ui| {
                assert!(root_launcher_geometry(ui.ctx()).is_none());
                assert_eq!(launcher_header_text_factor(ui.ctx(), Some(1.0)), 1.0);
            });
            textures.finish(&mut out);
        }
    }

    #[test]
    fn m30zo_footer_height_stays_bounded_under_142x_manual_150_and_text_150() {
        use crate::bigpicture::{
            steam_skin_switch::ActiveSkin,
            system::display_ergonomics::ViewScalePreference::{Auto, Manual},
        };

        let root = egui::ViewportId::ROOT;
        for (phys_w, phys_h, ppp) in [
            (1920.0_f32, 1080.0_f32, 1.0_f32),
            (1920.0, 1080.0, 1.42),
            (1920.0, 1080.0, 2.0),
            (1280.0, 800.0, 1.0),
        ] {
            let ctx = egui::Context::default();
            let mut textures = crate::test_textures::FrameTextures::default();
            install_chrome_footer_test_fonts(&ctx);
            let ctx_handle = ctx.clone();
            let _vp = ctx_handle.viewport_id();
            let _pass = ctx_handle.cumulative_pass_nr();

            let screen = Rect::from_min_size(Pos2::ZERO, vec2(phys_w / ppp, phys_h / ppp));
            let base = (phys_w / 1920.0).min(phys_h / 1080.0);
            let modes = [
                (Auto { restore: 1.0 }, (base * 1.38).clamp(0.55, 3.0) / ppp, true),
                (Manual(1.0), (base * 1.38 * 1.0).clamp(0.55, 3.0) / ppp, false),
                (Manual(1.25), (base * 1.38 * 1.25).clamp(0.55, 3.0) / ppp, false),
                (Manual(1.5), (base * 1.38 * 1.5).clamp(0.55, 3.0) / ppp, false),
                (Manual(1.5), 3.0 / ppp, false),
            ];

            let mut bp = BigPicture::default();
            bp.active = true;
            bp.skin.set_skin(ActiveSkin::SteamGameMode);
            bp.settings.set_accessibility_for_test(Default::default());

            for lang in [i18n::Lang::English, i18n::Lang::SimplifiedChinese] {
                crate::builtin::with_language(lang, || {
                    for &(mode, picture, is_auto) in &modes {
                        for text in [1.0_f32, 1.25, 1.5] {
                            let mut raw = egui::RawInput {
                                focused: true,
                                screen_rect: Some(screen),
                                ..Default::default()
                            };
                            raw.viewports.get_mut(&root).unwrap().native_pixels_per_point = Some(ppp);
                            let mut out = ctx_handle.run_ui(raw, |ui| {
                                publish_root_launcher_geometry_with_text(
                                    ui.ctx(), screen, Some(mode), picture, text,
                                );
                                let mut shared_bot: Option<f32> = None;
                                let mut shared_gap6 = None;
                                for (page, page_scale) in [
                                    (Page::Tab(Tab::Home), picture * (5.0 / 6.0)),
                                    (Page::Tab(Tab::Library), picture),
                                    (Page::Game(570), picture),
                                    (Page::Settings, picture),
                                ] {
                                    bp.stack = vec![page.clone()];
                                    let top_h = reserved_header_height(&mut bp, ui, screen, page_scale, false);
                                    let bot_h = reserved_footer_height(&mut bp, ui, screen, page_scale);
                                    let phys_bot = bot_h * ppp;
                                    assert!(
                                        phys_bot <= phys_h * FOOTER_MAX_SCREEN_HEIGHT_SHARE + 1.0e-2
                                            && phys_bot < 90.0,
                                        "footer bloated to {phys_bot}px on {phys_w}x{phys_h}@{ppp} {mode:?} text={text} {page:?}"
                                    );
                                    if phys_w == 1920.0 && phys_h == 1080.0 && is_auto && text == 1.0 {
                                        assert!(
                                            (phys_bot - 58.93).abs() < 1.0e-2,
                                            "Auto 100% 1080p footer drifted to {phys_bot}px at ppp={ppp}"
                                        );
                                    }
                                    if let Some(prev) = shared_bot {
                                        assert!((bot_h - prev).abs() < 1.0e-4);
                                    } else {
                                        shared_bot = Some(bot_h);
                                    }
                                    // Body viewport and bottom focus ring preserve breathing room above footer.
                                    let bar = launcher_footer_rect(screen, bot_h);
                                    let view = Rect::from_min_max(
                                        pos2(screen.left(), screen.top() + top_h),
                                        pos2(screen.right(), screen.bottom() - bot_h),
                                    );
                                    assert!((view.bottom() - bar.top()).abs() < 1.0e-3);
                                    assert!(view.height() >= screen.height() * 0.72);
                                    let inset = 8.0 / ppp;
                                    let focus_card = Rect::from_min_max(
                                        pos2(view.left() + inset, (view.bottom() - inset - 48.0 / ppp).max(view.top())),
                                        pos2(view.right() - inset, view.bottom() - inset),
                                    );
                                    let focus_ring = focus_card.expand(3.0 / ppp);
                                    assert!(focus_ring.bottom() <= bar.top() - 4.0 / ppp);

                                    if !matches!(page, Page::Settings) {
                                        let u = gap6_keyboard_unit(&mut bp, ui, screen, page_scale, true);
                                        if let Some(prev_u) = shared_gap6 {
                                            assert_eq!(u, prev_u, "gap6 unit diverged across pages");
                                        } else {
                                            shared_gap6 = Some(u);
                                        }
                                    }
                                }
                            });
                            textures.finish(&mut out);
                        }
                    }

                    // gap6 keyboard footer must never overflow fitted_slots and silently abort
                    // at handheld Manual 150% + Text 150% across Home (Shift+Tab) and Detail.
                    let manual150_picture = (base * 1.38 * 1.5).clamp(0.55, 3.0) / ppp;
                    for (page, page_scale, chord) in [
                        (Page::Tab(Tab::Home), manual150_picture * (5.0 / 6.0), Some("Shift+Tab")),
                        (Page::Game(570), manual150_picture, None),
                    ] {
                        bp.stack = vec![page.clone()];
                        let mut raw = egui::RawInput {
                            focused: true,
                            screen_rect: Some(screen),
                            ..Default::default()
                        };
                        raw.viewports.get_mut(&root).unwrap().native_pixels_per_point = Some(ppp);
                        let mut painted_bar = Rect::NOTHING;
                        let mut drew_gap6 = false;
                        let mut out = ctx_handle.run_ui(raw, |ui| {
                            publish_root_launcher_geometry_with_text(
                                ui.ctx(), screen, Some(Manual(1.5)), manual150_picture, 1.5,
                            );
                            sync_footer_session(ui.ctx(), &mut bp, (7, 1, 1));
                            let h = reserved_footer_height(&mut bp, ui, screen, page_scale);
                            painted_bar = launcher_footer_rect(screen, h);
                            drew_gap6 = draw_gap6_keyboard_footer(
                                &mut bp, ui, screen, &page, (page_scale, 1.0, true), None, chord,
                            );
                        });
                        textures.finish(&mut out);
                        assert!(
                            drew_gap6,
                            "gap6 keyboard footer silently aborted on {phys_w}x{phys_h}@{ppp} {lang:?} {page:?}"
                        );
                        let shapes = collect_shapes(&out.shapes);
                        let caps: Vec<Rect> = shapes.iter().filter_map(|s| match s {
                            egui::Shape::Rect(r) if r.fill == Color32::WHITE && painted_bar.contains_rect(r.rect) => {
                                Some(r.rect)
                            }
                            _ => None,
                        }).collect();
                        assert!(!caps.is_empty(), "expected painted white gap6 keycaps");
                        assert!(caps.iter().all(|r| r.height() < painted_bar.height() - 1.0e-2));
                        assert!(shapes.iter().any(|s| matches!(s, egui::Shape::Text(t)
                            if painted_bar.expand(0.51).contains_rect(t.visual_bounding_rect()))));
                    }
                });
            }

            // German (de) long labels on live footer under Manual 150% + Text 150%.
            let manual150_picture = (base * 1.38 * 1.5).clamp(0.55, 3.0) / ppp;
            let de_hints = [
                (Press::Guide, "Systemeinstellungen".to_owned()),
                (Press::Start, "Optionen".to_owned()),
                (Press::A, "Auswahl bestätigen".to_owned()),
                (Press::B, "Zurück".to_owned()),
            ];
            bp.stack = vec![Page::Settings];
            let mut raw = egui::RawInput {
                focused: true,
                screen_rect: Some(screen),
                ..Default::default()
            };
            raw.viewports.get_mut(&root).unwrap().native_pixels_per_point = Some(ppp);
            let mut de_bar = Rect::NOTHING;
            let mut out = ctx_handle.run_ui(raw, |ui| {
                publish_root_launcher_geometry_with_text(
                    ui.ctx(), screen, Some(Manual(1.5)), manual150_picture, 1.5,
                );
                let h = reserved_footer_height(&mut bp, ui, screen, manual150_picture);
                de_bar = launcher_footer_rect(screen, h);
                draw_footer_items(&mut bp, ui, manual150_picture, screen, true, 1.0, &de_hints);
            });
            textures.finish(&mut out);
            assert!(de_bar.height() * ppp <= phys_h * FOOTER_MAX_SCREEN_HEIGHT_SHARE + 1.0e-2);
            let shapes = collect_shapes(&out.shapes);
            for expected in ["AUSWAHL BESTÄTIGEN", "ZURÜCK"] {
                assert!(shapes.iter().any(|s| matches!(s, egui::Shape::Text(t)
                    if t.galley.job.text == expected
                        && de_bar.expand(0.51).contains_rect(t.visual_bounding_rect()))),
                    "de footer missing/clipped {expected} on {phys_w}x{phys_h}@{ppp}");
            }
        }

        // Compact width <= 720 keeps the 44pt touch floor intact.
        let compact = Rect::from_min_size(Pos2::ZERO, vec2(640.0, 480.0));
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let mut bp = BigPicture::default();
        bp.skin.set_skin(ActiveSkin::SteamGameMode);
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(compact), ..Default::default() }, |ui| {
            for s in [0.67_f32, 1.0, 1.5] {
                assert!(reserved_footer_height(&mut bp, ui, compact, s) >= paint::MIN_HIT_TARGET_PX);
            }
        });
        textures.finish(&mut out);
    }

    #[test]
    fn w52_root_chrome_text_full_status_layout_and_numeric_ink() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        install_chrome_footer_test_fonts(&ctx);
        let flags = Re5Indicators {controller:true, download:true, settings:true, support:true,
            bell:true, chat:true, recording:true, party:true, bluetooth:true, battery:true, avatar:true};
        let reason = "A deliberately long synthetic offline status that must not cover any of the actual status cells";
        let group = SteamHeaderGroup::for_route(&Page::Tab(Tab::Home));
        for (width, scale) in [(420.0,1.5),(720.0,1.42),(1353.5,1.25),(1920.0,1.0),(1920.0,1.15)] {
            let screen = Rect::from_min_size(Pos2::ZERO, vec2(width,720.0));
            for factor in [1.0_f32,1.1,1.15,1.25,1.5] {
                let mut expected_wide_font = None;
                let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                    let height = header_height_with_text(screen, scale, factor);
                    let nominal = re5_header_nominal_unit(scale,height);
                    let unit = nominal * factor;
                    let width_of = |text: &str, font: FontId| {
                        let g = ui.painter().layout_no_wrap(text.to_owned(), font, SpPalette::HIGH_EMPHASIS);
                        primitives::chrome_galley_bounds(&g).width()
                    };
                    let a = Re5Activity { cloud_sync: true, recording_save: true,
                        clock_ink_width: Some(width_of("11:59 PM",w::font_medium(16.0*unit))) };
                    let text = Re5TextSizing { factor,
                        battery_ink_width: Some(width_of("100%",w::font_medium(14.0*unit))),
                        download_ink_width: Some(width_of("42%",w::font_bold((SpTypography::BADGE_TINY+1.5)*unit))) };
                    let reason_w = scaled_header_reason_width(ui.ctx(),group,Some(reason),scale,nominal,factor,height);
                    let l = re5_header_layout_with_text(screen,scale,Re5Left::Icon,flags,true,reason_w,a,text);
                    if factor == 1.0 {
                        assert_eq!(l,re5_header_layout_with_activity(screen,scale,Re5Left::Icon,flags,true,reason_w,a));
                    }
                    let cells = l.live.unwrap();
                    assert_eq!(l.bar_rect.height(),height);
                    assert_eq!(cells.text_factor,factor);
                    assert_eq!(header_label_unit(&l,nominal),unit);
                    let rects = [Some(l.search_rect), cells.reason, cells.controller, l.download_rect,
                        cells.cloud_sync, cells.settings, cells.support, Some(l.bell_rect), cells.chat,
                        cells.recording_save,l.recording_rect,cells.party,l.bt_rect,Some(l.wifi_rect),
                        l.battery_rect,Some(l.clock_rect),cells.avatar_hit];
                    let rects: Vec<_> = rects.into_iter().flatten().collect();
                    assert_eq!(rects.len(),17);
                    for (i,r) in rects.iter().enumerate() {
                        assert!(r.is_positive() && l.bar_rect.contains_rect(*r));
                        assert!(rects[..i].iter().all(|other| !r.intersect(*other).is_positive()));
                    }
                    assert!(scaled_header_reason_width(ui.ctx(), SteamHeaderGroup::Hidden, Some(reason),
                        scale, nominal, factor, height).is_none());
                    let (badge,galley) = steam_connection_badge(ui.painter(),&l,reason).unwrap();
                    assert!(cells.reason.unwrap().contains_rect(badge));
                    assert_eq!(galley.rows.len(),1);
                    let mut state = sample_top_state();
                    state.clock_text = "11:59 PM";
                    state.battery_percent = Some(100);
                    paint_top_bar_with_home_marks(ui.painter(),&l,&state,ChromeAppearance::from(None),None);
                    paint_steam_connection_reason(ui.painter(),&l,reason);
                    if width >= 1920.0 {
                        // The unconstrained clock starts at the exact measured size,
                        // and the stock font size is not used for increased text.
                        expected_wide_font = Some((16.0*unit,l.clock_rect));
                    }
                });
                textures.finish(&mut out);
                if let Some((font,cell)) = expected_wide_font {
                    assert!(out.shapes.iter().any(|shape| matches!(&shape.shape,egui::Shape::Text(t)
                        if t.galley.job.text=="11:59 PM" && cell.contains_rect(shape.clip_rect)
                        && (t.galley.job.sections[0].format.font_id.size-font).abs()<0.001)));
                }
            }
        }
    }

    #[test]
    fn w52_header_battery_numeric_reservation_keeps_neighbor_targets_across_digits() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        install_chrome_footer_test_fonts(&ctx);
        for (width, scale) in [(420.0,1.5),(720.0,1.42),(1353.5,1.5),(1920.0,1.5)] {
            let screen = Rect::from_min_size(Pos2::ZERO, vec2(width,720.0));
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                let height = header_height_with_text(screen, scale, 1.5);
                let nominal = re5_header_nominal_unit(scale, height);
                let unit = nominal * 1.5;
                let flags = Re5Indicators { controller:true, download:true, settings:true,
                    support:true, bell:true, chat:true, recording:true, party:true,
                    bluetooth:true, battery:true, avatar:true };
                let reason = Some(600.0 * nominal);
                let layout = |pct: Option<u8>| re5_header_layout_with_text(screen,scale,Re5Left::Icon,flags,true,
                    reason,Re5Activity::default(),Re5TextSizing { factor:1.5,
                        battery_ink_width:header_battery_reserved_ink(ui.ctx(),pct.is_some_and(|v| v <= 100),true,1.5,unit),
                        download_ink_width:None });
                let l = layout(Some(100));
                assert!(l.battery_rect.unwrap().is_positive() && l.bell_rect.is_positive());
                assert!(l.live.unwrap().reason.unwrap().is_positive());
                for percent in [0, 4, 9, 10, 80, 99] {
                    let other = layout(Some(percent));
                    assert_eq!(other.battery_rect,l.battery_rect);
                    assert_eq!(other.bell_rect,l.bell_rect);
                    assert_eq!(other.live.unwrap().reason,l.live.unwrap().reason);
                    assert_eq!(other.wifi_rect,l.wifi_rect);
                    assert_eq!(other.clock_rect,l.clock_rect);
                }
                assert!(header_battery_reserved_ink(ui.ctx(),false,true,1.5,unit).is_none());
                assert!(header_battery_reserved_ink(ui.ctx(),true,false,1.5,unit).is_none());
                assert!(header_battery_reserved_ink(ui.ctx(),true,true,1.0,nominal).is_none());
                let absent = re5_header_layout_with_text(screen,scale,Re5Left::Icon,
                    Re5Indicators { battery:false,..flags }, true,reason,Re5Activity::default(),
                    Re5TextSizing { factor:1.5,battery_ink_width:None,download_ink_width:None });
                assert!(absent.battery_rect.is_none() && !absent.live.unwrap().battery_text);
                assert!(absent.bell_rect.is_positive() && absent.live.unwrap().reason.unwrap().is_positive());
            });
            textures.finish(&mut out);
        }
        let mut status = super::super::super::system::SystemStatus::default();
        status.battery_percent = Some(101);
        status.battery_charging = true;
        let reading = super::super::super::system::power::header_battery_display(&status);
        assert_eq!(reading.percent, None, "invalid source cannot create a percentage");
        assert!(!reading.green(), "a legacy bool cannot color an unknown battery");
    }

    #[test]
    fn w52_header_battery_state_ink_stays_inside_its_own_cell_at_large_text() {
        use HeaderBatteryKind::*;
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        install_chrome_footer_test_fonts(&ctx);
        for width in [280.0, 420.0, 720.0, 1353.5] {
            let screen = Rect::from_min_size(pos2(7.0, 3.0), vec2(width, 540.0));
            for text_on in [false, true] {
                for (kind, percent, external) in [
                    (Unknown, None, false), (Unknown, Some(80), false),
                    (Stopped, Some(80), true), (External, Some(65), true),
                    (Fault, Some(4), false), (Low, None, false),
                ] {
                    let mut bounds = None;
                    let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                        let layout = re5_header_layout_with_text(screen, 1.5, Re5Left::Icon,
                            Re5Indicators { controller: true, download: true, settings: true, support: true,
                                bell: true, chat: true, recording: true, party: true, bluetooth: true,
                                battery: true, avatar: true },
                            text_on, Some(300.0),
                            Re5Activity { cloud_sync: true, recording_save: true, clock_ink_width: Some(256.0) },
                            Re5TextSizing { factor: 1.5, battery_ink_width: Some(70.0), download_ink_width: Some(84.0) },
                        );
                        let cell = layout.battery_rect.unwrap();
                        assert!(cell.is_positive() && layout.bell_rect.is_positive());
                        assert!(!cell.intersect(layout.bell_rect).is_positive());
                        assert!(!cell.intersect(layout.clock_rect).is_positive());
                        let battery = HeaderBatteryDisplay { kind, percent, external, critical: false, charge_limit: None, power_source: Some(external) };
                        paint_header_battery_mark(ui.painter(), &layout, battery);
                        let icon = if text_on {
                            header_battery_icon_cell(&layout, cell, layout.live.unwrap().nominal_unit)
                        } else { cell };
                        bounds = Some((icon, layout.bell_rect));
                    });
                    textures.finish(&mut out);
                    let (icon, bell) = bounds.unwrap();
                    let shapes = out.shapes.iter().filter(|s| s.clip_rect == icon).collect::<Vec<_>>();
                    assert!(!shapes.is_empty(), "{kind:?} lost its mark at width {width}");
                    for shape in shapes {
                        assert!(!shape.clip_rect.intersect(bell).is_positive());
                        assert!(icon.expand(0.01).contains_rect(shape.shape.visual_bounding_rect()));
                    }
                }
            }
        }
    }

    #[test]
    fn m44d_mixed_clusters_keep_reverse_selection_and_ime_at_painted_scroll_column() {
        use super::launcher_caret::{
            ActivityCursor, launcher_caret_from_paint, launcher_selection_bounds, osk_cluster,
            osk_snap_caret,
        };
        use crate::bigpicture::osk::{
            library_launcher_caret_at, paint_single_line_selection, single_line_ime_cursor_rect,
        };
        let ctx = egui::Context::default();
        // Embedded project faces only: no host font discovery in this test.
        let mut fonts = egui::FontDefinitions::default();
        for (name, bytes) in [
            ("m44d-geist", include_bytes!(concat!(env!("CARGO_MANIFEST_DIR"), "/../../crates/ui/assets/fonts/Geist-Bold.ttf")).as_slice()),
            ("m44d-inter", include_bytes!(concat!(env!("CARGO_MANIFEST_DIR"), "/../../crates/ui/assets/fonts/Inter-Bold.ttf")).as_slice()),
        ] {
            fonts.font_data.insert(name.into(), std::sync::Arc::new(egui::FontData::from_static(bytes)));
            fonts.families.entry(egui::FontFamily::Proportional).or_default().insert(0, name.into());
        }
        ctx.set_fonts(fonts);
        let theme = ui::Theme::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let prefix = "long synthetic editing draft ".repeat(12);
        let units = [
            "e\u{301}", "\u{1f1fa}\u{1f1f8}", "\u{1f1e8}\u{1f1f3}",
            "\u{2764}\u{fe0f}", "\u{1f469}\u{200d}\u{1f680}",
            "\u{1f468}\u{200d}\u{1f469}\u{200d}\u{1f467}\u{200d}\u{1f466}",
        ];
        let text = format!("{prefix}{}Z", units.concat());
        let mut start = prefix.chars().count();
        let mut spans = Vec::new();
        for unit in units {
            let end = start + unit.chars().count();
            spans.push((start, end));
            start = end;
        }
        for &(start, end) in &spans {
            assert_eq!(osk_cluster(&text, start, false), Some((start, end)));
            assert_eq!(osk_cluster(&text, end, true), Some((start, end)));
            for inside in start + 1..end {
                assert_eq!(osk_snap_caret(&text, inside), end);
                assert_eq!(launcher_selection_bounds(&text, inside..start), Some(start..end));
            }
        }
        for (scale, dpr) in [(1.0_f32, 1.0), (1.5, 1.5)] {
            ctx.set_pixels_per_point(dpr);
            let inner = egui::Rect::from_min_size(
                egui::pos2(36.0, 44.0), egui::vec2(210.0, 40.0) * scale);
            let narrow = egui::Rect::from_min_max(
                egui::pos2(inner.left() + 185.0 * scale, inner.top() + 2.0), inner.max);
            let font = egui::FontId::proportional(18.0 * scale);
            for &(start, end) in &spans {
                for (anchor, caret) in [(start, end), (end, start)] {
                    for visible in [inner, narrow, inner] {
                        let mut measured = None;
                        let mut output = ctx.run_ui(egui::RawInput::default(), |panel| {
                            let p = panel.painter().with_clip_rect(visible);
                            let ime = single_line_ime_cursor_rect(
                                &p, inner, &text, font.clone(), theme.text, caret);
                            let picked = library_launcher_caret_at(
                                &p, inner, &text, font.clone(), theme.text, caret, ime.center());
                            paint_single_line_selection(&p, inner, &text, "", font.clone(),
                                &theme, 0.0, true, caret, Some(anchor..caret));
                            measured = Some((ime, picked));
                        });
                        textures.finish(&mut output);
                        let (ime, picked) = measured.expect("real OSK frame");
                        let drawn = output.shapes.iter().find_map(|clipped| {
                            if clipped.clip_rect == visible {
                                if let egui::Shape::Text(shape) = &clipped.shape {
                                    if shape.galley.job.text == text { return Some(shape); }
                                }
                            }
                            None
                        }).expect("actual clipped draft TextShape");
                        assert!(drawn.pos.x < inner.left(), "fixture must horizontally scroll");
                        let x = |i| drawn.pos.x + drawn.galley.pos_from_cursor(
                            egui::text::CCursor::new(i)).min.x;
                        assert!(visible.contains_rect(ime));
                        assert!((ime.center().x - x(caret)).abs() < 0.01);
                        assert_eq!(picked, caret, "IME column must invert to the same painted cluster stop");
                        assert!(output.shapes.iter().any(|clipped| clipped.clip_rect == visible &&
                            matches!(&clipped.shape, egui::Shape::LineSegment { points, stroke }
                                if stroke.width == 2.5 && points.iter().all(|point| (point.x - x(caret)).abs() < 0.01))));
                        assert!(output.shapes.iter().any(|clipped| clipped.clip_rect == visible &&
                            matches!(&clipped.shape, egui::Shape::Rect(rect)
                                if rect.fill == theme.accent.gamma_multiply(0.35)
                                && (rect.rect.left() - x(start)).abs() < 0.01
                                && (rect.rect.right() - x(end)).abs() < 0.01)));
                        let cursor = ActivityCursor::capture(&text, picked, Some(anchor), false);
                        assert!(cursor.current(&text));
                        assert_eq!((cursor.caret, cursor.anchor), (caret, Some(anchor)));
                        assert!(!cursor.current(&format!("{text}!")));
                        for step in 0..=16 {
                            let at = egui::pos2(x(start) + (x(end) - x(start)) * step as f32 / 16.0,
                                visible.center().y);
                            if visible.contains(at) {
                                let stop = launcher_caret_from_paint(
                                    &text, &drawn.galley, drawn.pos, at);
                                assert!([start, end].contains(&stop), "visible pointer split cluster");
                            }
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn w52_root_chrome_text_search_caret_uses_the_painted_font_and_clip() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        install_chrome_footer_test_fonts(&ctx);
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(900.0,500.0));
        for height in [38.0,64.0] {
            let field = Rect::from_min_size(pos2(20.0,20.0),vec2(500.0,height));
            let mut out = ctx.run_ui(egui::RawInput {screen_rect:Some(screen),..Default::default()},|ui| {
                let s = 1.15;
                for text in [s,s*1.1,s*1.5] {
                    let fitted = search_label_unit(field,s,text);
                    let x = field.left()+40.0*home_css_unit(s);
                    let (galley,origin,_) = search_query_ink(ui.painter(),field,x,s,fitted,"SCALE",2);
                    let cursor = galley.pos_from_cursor(egui::text::CCursor::new(2));
                    let at = origin+vec2(cursor.min.x,cursor.center().y);
                    assert!(expanded_search_editor_clip(ui.painter(),field,s).contains(at));
                    assert_eq!(expanded_search_editor_caret_with_text(ui.painter(),field,s,text,"SCALE",2,at),2);
                }
            });
            textures.finish(&mut out);
        }
    }

    #[test]
    fn sh1_decouples_decky_fps_high_contrast_and_unifies_reserved_chrome_heights() {
        use crate::bigpicture::{
            merged_decky_live_accessibility,
            steam_skin_switch::ActiveSkin,
            system::accessibility::AccessibilityConfig,
        };
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        // Pollute ctx with the Decky FPS high-contrast key while accessibility.high_contrast is false.
        ctx.data_mut(|d| d.insert_temp(Id::unique("aurora_decky_live_high_contrast"), true));
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0));
        let mut bp = BigPicture::default();
        bp.skin.set_skin(ActiveSkin::SteamGameMode);

        let mut prefs = crate::app::Prefs::default();
        prefs.fps_high_contrast = true;
        let mut acc = AccessibilityConfig::default();
        assert!(!merged_decky_live_accessibility(&prefs, &acc).1);
        acc.high_contrast = true;
        assert!(merged_decky_live_accessibility(&prefs, &acc).1);

        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            // Visible routes lock to 40 * 1.42 = 56.8px header & 41.5 * 1.42 = 58.93px footer
            // even under inflated scale 1.85 and polluted `aurora_decky_live_high_contrast == true`
            // (eliminating the 74px vs 57px 17px `full_top_band` jump).
            for page in [
                Page::Tab(Tab::Home),
                Page::Tab(Tab::Library),
                Page::Tab(Tab::Downloads),
                Page::Tab(Tab::Store),
                Page::Tab(Tab::Friends),
                Page::Settings,
                Page::GameManage(570),
                Page::GameLanguage(570),
                Page::HiddenGames(1),
                Page::Controller(570),
                Page::Search,
                Page::Profile(1),
            ] {
                bp.stack = vec![page.clone()];
                assert!(!chrome_high_contrast(&mut bp));
                let top_h = reserved_header_height(&mut bp, ui, screen, 1.85, false);
                let hint_h = reserved_footer_height(&mut bp, ui, screen, 1.85);
                let css_s = standard_launcher_chrome_scale(&mut bp, ui, screen, 1.85, true, false)
                    .expect("standard 1.42x scale");
                assert!((css_s - screen.width()/1353.5).abs() < 1e-4);
                assert!((top_h - 40.0 * css_s).abs() < 1e-3, "route {page:?} header jumped to {top_h}");
                assert!((hint_h - 41.5 * css_s).abs() < 1e-3, "route {page:?} footer jumped to {hint_h}");
                let layout = compute_top_bar_layout(
                    screen,
                    css_s,
                    false,
                    false,
                    false,
                    true,
                    appearance_for_header_group(SteamHeaderGroup::for_route(&page), &page, false),
                );
                assert!((top_h - layout.bar_rect.height()).abs() < 1e-4, "zero seam between mod.rs and chrome.rs");
            }
            // Group D (`Hidden`) reserves exactly 0px top bar height.
            for hidden_page in [Page::Shots(570, 0), Page::Video(570, 0)] {
                bp.stack = vec![hidden_page.clone()];
                assert_eq!(reserved_header_height(&mut bp, ui, screen, 1.85, false), 0.0, "{hidden_page:?}");
            }
            // Controller fullscreen preview also reserves 0px.
            bp.stack = vec![Page::Controller(570)];
            assert_eq!(reserved_header_height(&mut bp, ui, screen, 1.85, true), 0.0);

            // Real accessibility.high_contrast == true disables 1.42x lock cleanly.
            assert!(standard_launcher_chrome_scale(&mut bp, ui, screen, 1.85, true, true).is_none());
            assert!((header_height(screen, 1.85) - 40.0 * 1.85).abs() < 1e-3);
        });
        textures.finish(&mut out);
    }

    #[test]
    fn sh1_single_status_icon_engine_zero_degraded_4bar_wifi_hollow_bell_mono_clock_or_ring_across_all_groups() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        ui::install_fonts(&ctx);
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0));
        let scale = steam_launcher_css_scale(screen, 1.85, 1.0);
        let samples = [
            (Page::Tab(Tab::Downloads), SteamHeaderGroup::ScrollFade { left: SteamHeaderLeftSlot::Native }, false),
            (Page::Search, SteamHeaderGroup::ScrollFade { left: SteamHeaderLeftSlot::ExpandedSearch }, false),
            (Page::Tab(Tab::Store), SteamHeaderGroup::OpaqueBlack { left: SteamHeaderLeftSlot::Native }, true),
            (Page::Profile(1), SteamHeaderGroup::OpaqueBlack { left: SteamHeaderLeftSlot::Native }, true),
            (
                Page::Tab(Tab::Downloads),
                SteamHeaderGroup::OverlaySuppressed { backdrop: SteamOverlayBackdrop::LeftMenuScrim },
                false,
            ),
            (
                Page::Tab(Tab::Store),
                SteamHeaderGroup::OverlaySuppressed { backdrop: SteamOverlayBackdrop::QamPassThrough },
                true,
            ),
            (
                Page::Tab(Tab::Friends),
                SteamHeaderGroup::OverlaySuppressed { backdrop: SteamOverlayBackdrop::ModalPassThrough },
                true,
            ),
        ];

        for (page, group, opaque) in samples {
            let appearance = appearance_for_header_group(group, &page, false);
            let layout = compute_top_bar_layout(screen, scale, false, false, false, true, appearance);
            // Unconditional 20 CSS px right inset and single 1.42x cell metrics.
            assert!(
                (screen.right() - layout.avatar_rect.right() - 20.0 * home_css_unit(layout.status_unit)).abs() < 0.02,
                "trailing inset mismatch for {page:?} / {group:?}"
            );
            let state = TopBarState {
                bg_opacity: 1.0,
                opaque,
                page_title: None,
                search_focused: false,
                home_edge_search: false,
                search_placeholder: "Search games",
                download_summary: None,
                download_focused: false,
                unread_notifications: 1,
                bell_focused: false,
                recording: HeaderRecording::Stopped,
                bluetooth: HeaderBluetooth::Hidden,
                wifi_strength: Some(4),
                battery_percent: Some(88),
                battery_charging: true,
                clock_text: "2:35 AM",
                avatar_initials: "A",
                presence: UserPresence::Online,
                avatar_focused: false,
                skip_avatar_fill: false,
            };
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                paint_top_bar_with_home_marks(ui.painter(), &layout, &state, appearance, None);
            });
            textures.finish(&mut out);
            let shapes = collect_shapes(&out.shapes);
            // 1. Fan Wi-Fi (wedge + 3 arcs), ZERO legacy 4-bar rectangles inside wifi_rect.
            assert_wifi_cell(&shapes, layout.wifi_rect, HeaderWifi::Connected(Some(4)));
            assert!(!shapes.iter().any(|s| matches!(s, egui::Shape::Rect(r)
                if layout.wifi_rect.contains_rect(r.rect))));
            // 2. Solid SteamOS bell silhouette, ZERO hollow Phosphor `\u{E0CE}` fallback.
            assert!(shapes.iter().any(|s| matches!(s, egui::Shape::Path(path)
                if path.closed && path.fill == SpPalette::HIGH_EMPHASIS
                    && path.points.iter().all(|pt| layout.bell_rect.contains(*pt)))));
            assert!(!shapes.iter().any(|s| matches!(s, egui::Shape::Text(t)
                if t.galley.job.text == icons::BELL)));
            // 3. 16px Medium clock (NEVER Monospace).
            let clock_font = shapes.iter().find_map(|s| match s {
                egui::Shape::Text(t) if t.galley.job.text == "2:35 AM" => {
                    Some(&t.galley.job.sections[0].format.font_id)
                }
                _ => None,
            }).expect("clock text");
            assert_ne!(clock_font.family, egui::FontFamily::Monospace);
            assert_eq!(clock_font.family, w::font_medium(16.0).family);
            // 4. 32 CSS px square avatar + 3px right presence strip (ZERO 4-sided border ring).
            let ink = top_avatar_ink_rect(layout.avatar_rect, layout.status_unit);
            let strip = home_avatar_presence_strip(ink, layout.bar_rect);
            assert!(shapes.iter().any(|s| matches!(s, egui::Shape::Rect(r)
                if r.rect == strip && r.fill == UserPresence::Online.accent_color()
                    && r.corner_radius == CornerRadius::ZERO)));
            assert!(!shapes.iter().any(|s| matches!(s, egui::Shape::Rect(r)
                if r.rect == ink && r.stroke.color == UserPresence::Online.accent_color())));
            // 5. ZERO wattage / percentage text anywhere in top bar.
            assert!(!shapes.iter().any(|s| matches!(s, egui::Shape::Text(t)
                if t.galley.job.text.contains('W') || t.galley.job.text.contains('%'))));
        }
    }

    #[test]
    fn re3_search_expanded_input_paints_b8bcbf_fill_and_0e141b_live_query_with_caret() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        ui::install_fonts(&ctx);
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0));
        let scale = steam_launcher_css_scale(screen, 1.85, 1.0);
        let mut appearance = appearance_for_header_group(
            SteamHeaderGroup::for_route(&Page::Search),
            &Page::Search,
            false,
        );
        assert!(appearance.expanded_search && appearance.search_page_input);
        appearance.search_has_query = true;
        appearance.search_caret = 5;
        appearance.search_show_caret = true;
        let layout = compute_top_bar_layout(screen, scale, false, false, false, true, appearance);
        let mut state = sample_top_state();
        state.search_focused = true;
        state.search_placeholder = "TUNIC";
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            paint_top_bar_with_home_marks(ui.painter(), &layout, &state, appearance, None);
        });
        textures.finish(&mut out);
        let shapes = collect_shapes(&out.shapes);
        assert!(shapes.iter().any(|s| matches!(s, egui::Shape::Rect(r)
            if r.rect == layout.search_rect && r.fill == SpPalette::GREYNEUTRAL_12
                && r.corner_radius == CornerRadius::ZERO)),
            "Page::Search focused ExpandedSearch must paint #B8BCBF fill"
        );
        assert!(shapes.iter().any(|s| matches!(s, egui::Shape::Text(t)
            if t.galley.job.text == "TUNIC" && t.override_text_color == Some(SpPalette::FOCUS_INK)
                || (t.galley.job.text == "TUNIC" && t.galley.job.sections.iter().all(|sec| sec.format.color == SpPalette::FOCUS_INK)))),
            "Page::Search focused ExpandedSearch must paint #0E141B live query"
        );
        assert!(shapes.iter().any(|s| matches!(s, egui::Shape::LineSegment { points, stroke }
            if layout.search_rect.contains(points[0]) && layout.search_rect.contains(points[1])
                && (points[0].x - points[1].x).abs() < 0.01
                && stroke.color == SpPalette::FOCUS_INK)),
            "Page::Search focused ExpandedSearch must paint #0E141B vertical caret"
        );
    }

    #[test]
    fn w42_steam_header_status_requires_actual_auth_and_current_failure_card() {
        use SteamConnectionStatus as S;
        let mut state=client::State::default();
        assert_eq!(state.link,client::Link::Online);
        assert_eq!(steam_status_from_observations(&state,None),S::NotSignedIn);
        assert_eq!(steam_status_from_observations(&state,Some("Network is unreachable (os error 101)")),S::NetworkUnreachable);
        assert_eq!(steam_status_from_observations(&state,Some("network is down")),S::NetworkUnreachable);
        for error in ["connection refused","DNS error","TLS clock skew","timeout"] {
            assert_eq!(steam_status_from_observations(&state,Some(error)),S::ConnectionFailed);
        }
        state.phase=client::state::Phase::Connecting;
        assert_eq!(steam_status_from_observations(&state,Some("network is unreachable")),S::Connecting);
        state.phase=client::state::Phase::LoggedIn;
        state.account="fixture".into();state.steam_id=7;
        for (link,expected) in [(client::Link::Offline,S::OfflineMode),
            (client::Link::Reconnecting{attempt:2,retry_in:1},S::Reconnecting),
            (client::Link::Online,S::Online)] {
            state.link=link;
            // An old login error is not a current authenticated channel result.
            assert_eq!(steam_status_from_observations(&state,Some("network is unreachable")),expected);
        }
        assert!(S::OfflineMode.settings_link(true));
        assert!(S::Reconnecting.settings_link(true));
        assert!(!S::Online.settings_link(true));
        assert!(!S::OfflineMode.settings_link(false));
    }

    #[test]
    fn w52_offline_banner_tracks_saved_login_cache_and_recovery_without_radio_inference() {
        use client::state::Phase;
        use SteamConnectionStatus as S;
        let mut state = client::State::default();
        let mut login = crate::login::LoginForm::default();
        let wifi = HeaderWifi::from_observation(Some(true), false, Some(4));
        let status = |s: &client::State, l: &crate::login::LoginForm| {
            with_offline_presentation(current_login_status(s, l), false, false)
        };

        assert_eq!(status(&state, &login), S::NotSignedIn); // actor defaults to Link::Online
        login.connection_error = Some(crate::offline_ui::ConnectionError {
            account: "fixture".into(), message: "connection refused".into(), offline_ready: true,
        });
        assert_eq!(status(&state, &login), S::ConnectionFailed);
        login.signing_in = Some("fixture".into());
        assert_eq!(status(&state, &login), S::Connecting); // queued retry supersedes old card
        login.loading_offline = true;
        state.phase = Phase::Connecting;
        assert_eq!(status(&state, &login), S::Pending); // cache loading is not a Steam connection
        login.cancelling = true;
        assert_eq!(status(&state, &login), S::NotSignedIn);
        login.cancelling = false;
        state.phase = Phase::LoggedIn;
        state.steam_id = 7;
        state.account = "fixture".into();
        state.link = client::Link::Offline;
        for _ in 0..2 { // UIW87: Home can be available across repeated online=false frames.
            assert_eq!(status(&state, &login), S::CachedOffline);
            assert_eq!(wifi, HeaderWifi::Connected(Some(4)));
        }
        state.link = client::Link::Reconnecting { attempt: 1, retry_in: 2 };
        assert_eq!(status(&state, &login), S::Reconnecting);
        state.link = client::Link::Online;
        assert_eq!(status(&state, &login), S::Online);
        assert_eq!(status(&state, &login).notice(), None); // no stuck badge after page changes
        assert_eq!(HeaderWifi::from_observation(Some(false), false, Some(4)), HeaderWifi::Disconnected);
        assert_eq!(status(&state, &login), S::Online); // Ethernet, for example, needs no association
    }

    #[test]
    fn w50_header_cached_offline_is_not_a_persisted_mode_or_a_wireless_failure() {
        use SteamConnectionStatus as S;
        use quick_access::steam_offline_switch::ConnectionActivity as A;
        let mut state = client::State::default();
        state.phase = client::state::Phase::LoggedIn;
        state.account = "fixture".into();
        state.steam_id = 7;
        state.link = client::Link::Offline;
        let offline = steam_status_from_observations(&state, Some("old network is unreachable"));
        assert_eq!(with_offline_presentation(offline, false, true), S::OfflineMode);
        for (temporary, persisted) in [(true,false),(true,true),(false,false)] {
            let cached = with_offline_presentation(offline, temporary, persisted);
            assert_eq!(cached, S::CachedOffline);
            assert_eq!(cached.label(), t!("Steam offline"));
            assert!(cached.settings_link(true));
            assert!(!cached.settings_link(false));
            assert_eq!(with_connection_activity(cached, Some(A::Pending)), S::Pending);
            assert_eq!(with_connection_activity(cached, Some(A::AuthenticationRequired)), S::OnlineSignInRequired);
            assert_eq!(with_connection_activity(cached, Some(A::FailedStillOffline)), S::GoOnlineFailed);
            assert_eq!(select_header_reason(cached, || panic!("radio cannot overwrite Steam state"), || None).as_deref(),
                Some(cached.label()));
        }
        // No cause is inferred from a stale preference over the live link.
        state.link = client::Link::Reconnecting { attempt: 2, retry_in: 3 };
        assert_eq!(with_offline_presentation(steam_status_from_observations(&state,None), true, true), S::Reconnecting);
        state.link = client::Link::Online;
        assert_eq!(with_offline_presentation(steam_status_from_observations(&state,None), true, true), S::Online);
        assert_eq!(measured_wifi_strength(Some(80), false), Some(4));
        assert_eq!(measured_wifi_strength(Some(80), true), Some(0));
        assert_eq!(measured_wifi_strength(None, false), None);
    }

    #[test]
    fn w43_header_projection_keeps_ticket_failure_distinct_from_login_and_reconnect() {
        use SteamConnectionStatus as S;
        use quick_access::steam_offline_switch::ConnectionActivity as A;
        for status in [S::NotSignedIn, S::Connecting, S::Reconnecting, S::ConnectionFailed, S::NetworkUnreachable] {
            for activity in [A::Pending, A::AuthenticationRequired, A::FailedStillOffline] {
                assert_eq!(with_connection_activity(status, Some(activity)), status);
            }
        }
        for (status, activity, expected) in [
            (S::Online, A::Pending, S::Pending),
            (S::OfflineMode, A::Pending, S::Pending),
            (S::OfflineMode, A::AuthenticationRequired, S::OnlineSignInRequired),
            (S::OfflineMode, A::FailedStillOffline, S::GoOnlineFailed),
            (S::Online, A::FailedStillOffline, S::Online),
        ] {
            assert_eq!(with_connection_activity(status, Some(activity)), expected);
        }
        for status in [S::Pending, S::OnlineSignInRequired, S::GoOnlineFailed] {
            assert!(status.settings_link(true));
            assert!(!status.settings_link(false));
        }
        assert!(!S::ConnectionFailed.settings_link(false));
    }

    #[test]
    fn w52_only_current_header_auth_refusal_routes_to_account_and_retires_old_touch() {
        use super::super::super::settings::{ACCOUNT, INTERNET};
        use HeaderStatusAction as A;
        use SteamConnectionStatus as S;
        use quick_access::steam_offline_switch::ConnectionActivity as C;
        let denied = with_connection_activity(S::CachedOffline, Some(C::AuthenticationRequired));
        assert_eq!(denied.settings_destination(true), Some(ACCOUNT));
        assert_eq!(denied.settings_destination(false), None);
        for status in [S::OfflineMode, S::CachedOffline, S::Reconnecting, S::Pending, S::GoOnlineFailed] {
            assert_eq!(status.settings_destination(true), Some(INTERNET));
        }
        for status in [S::Connecting, S::NotSignedIn, S::Online, S::ConnectionFailed, S::NetworkUnreachable] {
            assert_eq!(with_connection_activity(status, Some(C::AuthenticationRequired)).settings_destination(true), None);
        }

        let mut gate = HeaderStatusGate::default();
        let r = Rect::from_min_size(pos2(20.0, 4.0), vec2(70.0, 35.0));
        let mut cells = [None; A::ALL.len()];
        cells[A::Connection as usize] = Some(r);
        let scope = (1, 7, 30);
        gate.show_with_connection(1, scope, cells, None, Some((S::CachedOffline, 4)));
        gate.show_with_connection(2, scope, cells, Some(r.center()), Some((S::CachedOffline, 4)));
        assert!(gate.accepts(A::Connection, true, Some(r.center())));
        gate.show_with_connection(3, scope, cells, None, Some((denied, 4)));
        assert!(!gate.accepts(A::Connection, true, Some(r.center())));
        assert!(!gate.accepts(A::Connection, false, None));
        gate.show_with_connection(4, scope, cells, Some(r.center()), Some((denied, 4)));
        assert!(gate.accepts(A::Connection, true, Some(r.center())));
        gate.show_with_connection(5, (1, 7, 31), cells, None, Some((denied, 4)));
        assert!(!gate.accepts(A::Connection, true, Some(r.center())));
    }

    #[test]
    fn w42_same_rectangle_connection_state_or_login_change_retires_contact() {
        use HeaderStatusAction as A;
        use SteamConnectionStatus as S;
        let mut gate=HeaderStatusGate::default();
        let r=Rect::from_min_size(pos2(20.0,4.0),vec2(70.0,35.0));
        let mut cells=[None;A::ALL.len()]; cells[A::Connection as usize]=Some(r);
        let scope=(1,7,9);
        let key=Some((S::OfflineMode,4));
        assert!(gate.show_with_connection(1,scope,cells,None,key));
        assert!(!gate.show_with_connection(2,scope,cells,Some(r.center()),key));
        assert!(gate.accepts(A::Connection,true,Some(r.center())));
        assert!(gate.show_with_connection(3,scope,cells,None,Some((S::Reconnecting,4))));
        assert!(!gate.accepts(A::Connection,true,Some(r.center())));
        assert!(!gate.accepts(A::Connection,false,None));
        gate.show_with_connection(4,scope,cells,Some(r.center()),Some((S::Reconnecting,4)));
        assert!(gate.accepts(A::Connection,true,Some(r.center())));
        gate.show_with_connection(5,scope,cells,None,Some((S::Reconnecting,5)));
        assert!(!gate.accepts(A::Connection,true,Some(r.center())));
        gate.show_with_connection(6,scope,[None;A::ALL.len()],None,None);
        assert!(gate.visible(A::Connection).is_none());
        assert!(!gate.accepts(A::Connection,false,None));
    }

    #[test]
    fn w52_same_rectangle_voice_shortcut_retires_the_old_call_not_its_neighbors() {
        use HeaderStatusAction as A;
        use model::voice::{CallPhase, CallTarget, VoiceCallScope, VoiceSessionScope};
        use super::super::{VoiceNoticeKey, VoiceProjection};

        let session = VoiceSessionScope { account: 7, epoch: 20 };
        let a = VoiceCallScope { session, generation: 11, target: CallTarget::Friend(8) };
        let b = VoiceCallScope { generation: 12, ..a };
        let c = VoiceCallScope { target: CallTarget::Friend(9), generation: 13, ..a };
        let key = |scope, phase, muted, incoming| HeaderVoiceTarget::from_projection(VoiceProjection {
            call: Some(VoiceNoticeKey::Call(scope, phase, muted)), incoming,
        });
        let incoming = Some(VoiceNoticeKey::Incoming(session));
        let a_key = key(a, CallPhase::InCall, false, None);
        assert_eq!(a_key, key(a, CallPhase::Reconnecting, true, incoming));
        let b_key = key(b, CallPhase::Ringing, true, None);
        let c_key = key(c, CallPhase::InCall, false, incoming);
        let inbound_key = HeaderVoiceTarget::from_projection(VoiceProjection { call: None, incoming });
        assert_ne!(a_key, b_key);
        assert_ne!(b_key, c_key);
        assert_eq!(inbound_key, Some(HeaderVoiceTarget::Incoming(session)));

        // The actual admitted incoming set may change while the same generic
        // incoming-list header route remains live. A new individual toast
        // must not replace the header scope or invalidate another cell.
        let mut state=client::State::default();
        state.steam_id=session.account;
        state.phase=client::state::Phase::LoggedIn;
        state.link=client::Link::Online;
        state.voice_session_scope=Some(session);
        state.friends.insert(8,model::Relationship::Friend);
        state.friends.insert(9,model::Relationship::Friend);
        let first=model::voice::VoiceInviteTicket {session,peer:8,voice_chat:100,generation:1};
        let second=model::voice::VoiceInviteTicket {peer:9,voice_chat:101,generation:2,..first};
        state.voice.incoming_tickets=vec![first];
        let before=super::super::voice_toast_projection(&state);
        assert_eq!(HeaderVoiceTarget::from_projection(super::super::voice_projection(&state)),inbound_key);
        state.voice.incoming_tickets.push(second);
        let after=super::super::voice_toast_projection(&state);
        assert_eq!(after.new_since(&before).collect::<Vec<_>>(),[VoiceNoticeKey::IncomingTicket(second)]);
        assert_eq!(HeaderVoiceTarget::from_projection(super::super::voice_projection(&state)),inbound_key);
        state.voice.incoming_tickets.retain(|ticket|*ticket!=first);
        assert_eq!(HeaderVoiceTarget::from_projection(super::super::voice_projection(&state)),inbound_key);
        state.voice.incoming_tickets.clear();
        assert_eq!(HeaderVoiceTarget::from_projection(super::super::voice_projection(&state)),None);

        let screen = Rect::from_min_size(pos2(13.0, 7.0), vec2(600.0, 720.0));
        let layout = re5_header_layout_with_activity(screen, 1.5, Re5Left::Icon,
            Re5Indicators { download: true, bell: true, recording: true, party: true,
                battery: true, avatar: true, ..Default::default() },
            true, None, Re5Activity { cloud_sync: true, clock_ink_width: Some(202.5),
                ..Default::default() });
        let voice = layout.live.unwrap().party.unwrap();
        let bell = layout.bell_rect;
        let mut cells = [None; A::ALL.len()];
        cells[A::Voice as usize] = Some(voice);
        cells[A::Bell as usize] = Some(bell);
        let mut gate = HeaderStatusGate::default();
        let scope = (1, 7, 9);
        let ident = |voice| HeaderStatusIdentity { voice, ..Default::default() };
        gate.show_with_identity(1, scope, cells, None, ident(a_key));
        gate.show_with_identity(2, scope, cells, Some(voice.center()), ident(a_key));
        assert!(gate.accepts(A::Voice, true, Some(voice.center())));
        assert!(gate.show_with_identity(3, scope, cells, None, ident(b_key)).1);
        assert!(!gate.accepts(A::Voice, true, Some(voice.center())));
        assert!(!gate.accepts(A::Voice, false, None));
        assert!(gate.accepts(A::Bell, false, None), "only the replaced voice target retires");
        gate.show_with_identity(4, scope, cells, Some(voice.center()), ident(b_key));
        assert!(gate.accepts(A::Voice, true, Some(voice.center())));
        assert!(gate.show_with_identity(5, scope, cells, None, ident(c_key)).1);
        assert!(!gate.accepts(A::Voice, true, Some(voice.center())));
        assert!(gate.show_with_identity(6, scope, cells, None, ident(inbound_key)).1);
        assert!(!gate.accepts(A::Voice, false, None));
        assert!(!gate.show_with_identity(7, (2, 7, 9), cells, None, ident(inbound_key)).1,
            "Back to the same live voice owner does not reset its restored focus");
        assert!(!gate.accepts(A::Voice, false, None), "new visit still requires fresh input");
        gate.show_with_identity(8, (2, 7, 9), cells, None, ident(inbound_key));
        assert!(gate.accepts(A::Voice, false, None));
        assert!(!gate.accepts(A::Voice, true, Some(voice.center())));

        // Egui sees the same widget ID on release; the production shortcut
        // must reject both the route action and that release's pointer focus.
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let mut focus = super::super::super::focus::Focus::default();
        let mut gate = HeaderStatusGate::default();
        let pos = voice.center();
        for (pressed, key) in [(None, a_key), (Some(true), a_key), (Some(false), b_key)] {
            let events = pressed.map_or_else(Vec::new, |pressed| vec![
                egui::Event::PointerMoved(pos),
                egui::Event::PointerButton { pos, button: egui::PointerButton::Primary,
                    pressed, modifiers: egui::Modifiers::NONE },
            ]);
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), events,
                ..Default::default() }, |ui| {
                focus.begin(ui, None, false);
                let changed = gate.show_with_identity(ui.ctx().cumulative_frame_nr(), scope, cells,
                    pressed.filter(|p| *p).map(|_| pos), ident(key)).1;
                if changed && focus.current == Some(top_voice_id()) { focus.current = None; }
                let prior = focus.current;
                let hit = header_status_hit(&mut focus, ui, A::Voice, voice,
                    layout.bar_rect.intersect(ui.clip_rect()), &gate, Some(pos));
                if pressed == Some(false) {
                    assert!(hit.response.as_ref().is_some_and(|r| r.clicked()), "same egui widget");
                    assert!(!hit.activated);
                    assert_eq!(focus.current, prior);
                }
            });
            textures.finish(&mut out);
        }
    }

    #[test]
    fn w52_dense_header_reflow_retires_search_touch_and_removed_voice_confirm() {
        use HeaderStatusAction as A;
        use model::voice::{CallTarget, VoiceCallScope, VoiceSessionScope};
        use super::super::super::focus::Focus;

        for scale in [1.25, 1.5] {
            let ctx = egui::Context::default();
            let mut textures = crate::test_textures::FrameTextures::default();
            let screen = Rect::from_min_size(pos2(17.0, 9.0), vec2(875.0, 600.0));
            let scope = (11, 7, 20);
            let flags = Re5Indicators {
                download: true, settings: true, bell: true, recording: true, party: true,
                bluetooth: true, battery: true, avatar: true, ..Default::default()
            };
            let activity = Re5Activity {
                cloud_sync: true, recording_save: true, clock_ink_width: Some(220.0),
            };
            let layout = |flags, activity| re5_header_layout_with_activity(
                screen, scale, Re5Left::Icon, flags, true, Some(225.0), activity,
            );
            let dense = layout(flags, activity);
            let reflow = layout(flags, Re5Activity { cloud_sync: false, ..activity });
            let without_voice = layout(Re5Indicators { party: false, ..flags }, activity);
            let search_before = header_search_target(&dense, screen, screen).unwrap();
            let search_after = header_search_target(&reflow, screen, screen).unwrap();
            let common = search_before.intersect(search_after);
            assert_ne!(search_before, search_after);
            assert!(common.is_positive(), "same Search ID remains under the old contact");
            let pos = common.center();

            let identity = HeaderStatusIdentity {
                avatar: Some((7, 1)),
                connection: Some((SteamConnectionStatus::NetworkUnreachable, 20)),
                voice: Some(HeaderVoiceTarget::Call(VoiceCallScope {
                    session: VoiceSessionScope { account: 7, epoch: 20 },
                    generation: 2,
                    target: CallTarget::Friend(8),
                })),
                download: Some(CapsuleWorker { owner: 7, app: 42, job: 1 }),
                bell: Some((7, 1)),
            };
            let mut gate = HeaderStatusGate::default();
            let mut focus = Focus::default();
            focus.current = Some(A::Avatar.id());
            let mut run = |layout: &TopBarLayout, identity, touch: Option<bool>, confirm, fallback| {
                let events = touch.map_or_else(Vec::new, |pressed| vec![
                    egui::Event::PointerMoved(pos),
                    egui::Event::PointerButton { pos, button: egui::PointerButton::Primary,
                        pressed, modifiers: egui::Modifiers::NONE },
                ]);
                let mut result = (false, Vec::new());
                let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), events, ..Default::default() },
                    |ui| {
                        if fallback { focus.current = Some(A::Voice.id()); }
                        focus.begin(ui, fallback.then_some(Dir::Right), confirm);
                        if fallback {
                            // This direction was resolved from the previous
                            // real voice row, before the new layout removed it.
                            assert_eq!(focus.direction_source_id(), Some(A::Voice.id()));
                            assert_eq!(focus.current, Some(A::Avatar.id()));
                        }
                        let live = layout.live.unwrap();
                        let clip = layout.bar_rect.intersect(ui.clip_rect());
                        let mut cells = [None; A::ALL.len()];
                        cells[A::Search as usize] = header_search_target(layout, screen, ui.clip_rect());
                        for (action, rect) in [
                            (A::Download, layout.download_rect), (A::Voice, live.party),
                            (A::Bell, Some(layout.bell_rect)), (A::Avatar, live.avatar_hit),
                        ] {
                            cells[action as usize] = rect.and_then(|r| visible_header_target(r, layout.bar_rect, clip));
                        }
                        gate.show_with_identity(
                            ui.ctx().cumulative_frame_nr(), scope, cells,
                            touch.filter(|down| *down).map(|_| pos), identity,
                        );
                        retire_header_status_confirm(&mut focus, &gate);
                        for action in [A::Search, A::Download, A::Bell, A::Voice, A::Avatar] {
                            let Some(rect) = gate.visible(action) else { continue; };
                            let hit = header_status_hit(&mut focus, ui, action, rect, clip, &gate, touch.map(|_| pos));
                            if action == A::Search {
                                result.0 = hit.response.as_ref().is_some_and(|r| r.clicked());
                            }
                            if hit.activated { result.1.push(action.id()); }
                        }
                        if touch == Some(false) { gate.pointer = None; }
                    });
                textures.finish(&mut out);
                (result, focus.current)
            };

            assert!(run(&dense, identity, None, false, false).0.1.is_empty());
            assert!(run(&dense, identity, Some(true), false, false).0.1.is_empty());
            let ((clicked, actions), focused) = run(&reflow, identity, Some(false), false, false);
            assert!(clicked, "egui still reports release on the same Search widget ID");
            assert!(actions.is_empty(), "retired Search contact opens neither Search nor its neighbor");
            assert_eq!(focused, Some(A::Avatar.id()), "the retired release cannot steal focus");
            assert!(run(&reflow, identity, Some(true), false, false).0.1.is_empty());
            assert_eq!(run(&reflow, identity, Some(false), false, false).0.1, vec![A::Search.id()]);

            let retired = HeaderStatusIdentity { voice: None, ..identity };
            assert!(run(&without_voice, retired, None, true, true).0.1.is_empty());
            assert_eq!(run(&without_voice, retired, None, true, false).0.1, vec![A::Avatar.id()]);

            // Same-container replay can expose A->B->A geometry and the
            // same down again. It must not resurrect the original contact.
            let search_cells = |rect| {
                let mut cells = [None; A::ALL.len()];
                cells[A::Search as usize] = Some(rect);
                cells
            };
            let mut replay = HeaderStatusGate::default();
            replay.show_with_identity(1, scope, search_cells(search_before), None, identity);
            replay.show_with_identity(2, scope, search_cells(search_before), Some(pos), identity);
            assert!(replay.accepts(A::Search, true, Some(pos)));
            replay.show_with_identity(2, scope, search_cells(search_after), Some(pos), identity);
            replay.show_with_identity(2, scope, search_cells(search_before), Some(pos), identity);
            assert!(!replay.accepts(A::Search, true, Some(pos)));

            let worker = identity.download.unwrap();
            let replaced = HeaderStatusIdentity {
                download: Some(CapsuleWorker { job: worker.job + 1, ..worker }), ..identity
            };
            let mut cells = [None; A::ALL.len()];
            let download = dense.download_rect.unwrap();
            cells[A::Download as usize] = Some(download);
            let mut worker_gate = HeaderStatusGate::default();
            worker_gate.show_with_identity(1, scope, cells, None, identity);
            worker_gate.show_with_identity(2, scope, cells, Some(download.center()), identity);
            assert!(worker_gate.accepts(A::Download, true, Some(download.center())));
            worker_gate.show_with_identity(3, scope, cells, None, replaced);
            assert!(!worker_gate.accepts(A::Download, true, Some(download.center())));
            assert!(!worker_gate.accepts(A::Download, false, None));
        }
    }

    #[test]
    fn m26u_header_notification_entry_survives_zero_absent_offline_and_relogin() {
        let mut state = client::State::default();
        assert_eq!(header_notification(&state, false, false), None);
        let owner = 7;
        state.apply(&client::Event::LoggedIn { steam_id: owner, account: "fixture".into() });
        state.apply(&client::Event::LaunchEpoch { owner, epoch: 11 });
        state.apply(&client::Event::Link(client::Link::Online));
        let empty = header_notification(&state, false, false).unwrap();
        assert_eq!(empty.scope, (owner, 11));
        assert_eq!(empty.unread, None);
        assert_eq!(header_notification_label(empty.unread), t!("Notifications"));
        let token = std::sync::Arc::new(());
        let snapshot = |refresh, unread| client::Event::NotificationSnapshot {
            owner, login_epoch: 11, refresh, ticket: std::sync::Arc::downgrade(&token),
            data: model::Notifications { unread, ..Default::default() },
        };
        state.apply(&snapshot(1, 0));
        assert_eq!(header_notification(&state, false, false).unwrap().unread, Some(0));
        state.apply(&snapshot(2, 3));
        let observed = header_notification(&state, false, false).unwrap();
        assert_eq!(observed.unread, Some(3));
        assert_eq!(observed.scope, empty.scope);
        state.apply(&client::Event::Link(client::Link::Offline));
        assert!(!state.notification_live());
        // A known cached observation is displayable but not permission to
        // mark read or fetch. The local entry does not disappear offline.
        assert_eq!(header_notification(&state, false, false), Some(observed));
        assert_eq!(header_notification(&state, false, true), None);
        assert_eq!(header_notification(&state, true, false), None);
        state.apply(&client::Event::LoggedIn { steam_id: 8, account: "fixture2".into() });
        state.apply(&client::Event::LaunchEpoch { owner: 8, epoch: 12 });
        state.apply(&client::Event::Link(client::Link::Online));
        state.apply(&snapshot(3, 5)); // stale account; cannot restore the prior badge
        let replaced = header_notification(&state, false, false).unwrap();
        assert_eq!(replaced.scope, (8, 12));
        assert_eq!(replaced.unread, None);
        state.apply(&client::Event::Connecting);
        assert_eq!(header_notification(&state, false, false), None);
    }

    #[test]
    fn m26u_header_plain_bell_and_unread_dot_share_the_same_live_cell_and_gate() {
        use HeaderStatusAction as A;
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        ui::install_fonts(&ctx);
        for scale in [1.0, 1.5] {
            for width in [720.0, 1353.5, 1920.0] {
                let screen = Rect::from_min_size(pos2(13.0, 7.0), vec2(width, 761.5));
                let flags = Re5Indicators {
                    download: true, bell: true, battery: true, avatar: true, recording: true,
                    bluetooth: true, party: true, ..Default::default()
                };
                let layout = re5_header_layout_with_text(screen, scale, Re5Left::Icon, flags,
                    true, Some(180.0), Re5Activity { cloud_sync: true, recording_save: true,
                        clock_ink_width: Some(120.0) },
                    Re5TextSizing { factor: scale, battery_ink_width: Some(55.0), download_ink_width: None });
                let bell = visible_header_target(layout.bell_rect, layout.bar_rect, screen).unwrap();
                let live = layout.live.unwrap();
                let cells = [Some(layout.search_rect), live.reason, layout.download_rect,
                    live.cloud_sync, Some(bell), layout.recording_rect, live.recording_save,
                    live.party, layout.bt_rect, Some(layout.wifi_rect), layout.battery_rect,
                    Some(layout.clock_rect), live.avatar_hit].map(Option::unwrap);
                for (i, cell) in cells.iter().enumerate() {
                    assert!(cell.is_positive() && layout.bar_rect.contains_rect(*cell));
                    assert!(cells.iter().skip(i + 1).all(|other| !cell.intersect(*other).is_positive()));
                }
                for unread in [0, 3, 0] {
                    let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                        let mut state = sample_top_state();
                        state.unread_notifications = unread;
                        state.download_summary = Some(HeaderDownload::Task { phase: CapsulePhase::Offline, progress: None });
                        paint_top_bar_with_radio_and_full(ui.painter(), &layout, &state, Some(PageChrome::Home),
                            None, HeaderWifi::Disconnected, false);
                    });
                    textures.finish(&mut out);
                    assert!(out.shapes.iter().any(|entry| matches!(&entry.shape, egui::Shape::Path(path)
                        if path.closed && path.fill == SpPalette::HIGH_EMPHASIS
                            && path.points.iter().all(|pt| bell.contains(*pt))
                            && bell.contains_rect(entry.clip_rect))), "entry ink at zero and positive unread");
                    assert_eq!(out.shapes.iter().any(|entry| matches!(&entry.shape, egui::Shape::Circle(c)
                        if c.fill == SpPalette::BLUE_8 && bell.contains(c.center) && bell.contains_rect(entry.clip_rect))), unread > 0);
                }
                let id = HeaderStatusIdentity { bell: Some((7, 11)), ..Default::default() };
                let scope = (1, 7, 11);
                let mut shown = [None; A::ALL.len()];
                shown[A::Bell as usize] = Some(bell);
                let mut gate = HeaderStatusGate::default();
                gate.show_with_identity(1, scope, shown, None, id);
                gate.show_with_identity(2, scope, shown, Some(bell.center()), id);
                assert!(gate.accepts(A::Bell, true, Some(bell.center())));
                // Badge-only refresh keeps the entry geometry/identity.
                gate.show_with_identity(3, scope, shown, None, id);
                assert!(gate.accepts(A::Bell, true, Some(bell.center())));
                // Conceal/reopen in one frame cannot resurrect either the old
                // pointer or controller confirmation, even at identical geometry.
                gate.show_with_identity(3, scope, [None; A::ALL.len()], None, Default::default());
                gate.show_with_identity(3, scope, shown, Some(bell.center()), id);
                assert!(!gate.accepts(A::Bell, true, Some(bell.center())));
                assert!(!gate.accepts(A::Bell, false, None));
                gate.show_with_identity(4, scope, shown, None, id);
                assert!(gate.accepts(A::Bell, false, None));
                assert!(!gate.accepts(A::Bell, true, Some(bell.center())));
                gate.show_with_identity(5, (1, 8, 12), shown, Some(bell.center()),
                    HeaderStatusIdentity { bell: Some((8, 12)), ..Default::default() });
                assert!(!gate.accepts(A::Bell, false, None));
            }
        }
    }

    #[test]
    fn w52_dense_header_paints_independent_status_lanes_with_long_clock() {
        use SteamConnectionStatus as S;
        for scale in [1.25, 1.5] {
            let ctx = egui::Context::default();
            let mut textures = crate::test_textures::FrameTextures::default();
            ui::install_fonts(&ctx);
            let screen = Rect::from_min_size(pos2(17.0, 9.0), vec2(875.0, 600.0));
            let clock = "11:59:59 PM (UTC+08:00)";
            let mut actual = None;
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                let connect = select_header_reason(S::NetworkUnreachable, || None, || None).unwrap();
                let measured = ui.painter().layout_no_wrap(clock.to_owned(),
                    w::font_medium(16.0 * scale), SpPalette::HIGH_EMPHASIS).size().x;
                let layout = re5_header_layout_with_activity(
                    screen, scale, Re5Left::Icon,
                    Re5Indicators { download: true, settings: true, bell: true, recording: true,
                        party: true, bluetooth: true, battery: true, avatar: true, ..Default::default() },
                    true, header_reason_width(ui.ctx(), SteamHeaderGroup::for_route(&Page::Tab(Tab::Home)),
                        Some(&connect), scale),
                    Re5Activity { cloud_sync: true, recording_save: true, clock_ink_width: Some(measured) },
                );
                let live = layout.live.unwrap();
                let mut state = sample_top_state();
                state.battery_percent = Some(4);
                state.clock_text = clock;
                state.recording = HeaderRecording::BackgroundReplay;
                state.bluetooth = HeaderBluetooth::Connected;
                let cells = [Some(layout.search_rect), live.reason, layout.download_rect, live.cloud_sync,
                    live.settings, Some(layout.bell_rect), layout.recording_rect, live.recording_save,
                    live.party, layout.bt_rect, Some(layout.wifi_rect), layout.battery_rect,
                    Some(layout.clock_rect), live.avatar_hit].map(Option::unwrap);
                for (i, cell) in cells.into_iter().enumerate() {
                    assert!(cell.is_positive() && layout.bar_rect.contains_rect(cell));
                    for other in cells.iter().skip(i+1) {
                        assert!(!cell.intersect(*other).is_positive());
                    }
                }
                paint_top_bar_with_radio_and_full(ui.painter(), &layout, &state, Some(PageChrome::Home),
                    None, HeaderWifi::Disconnected, false);
                assert!(paint_header_activity_badges(ui.painter(), &layout, HeaderCloud::Conflict,
                    true, 1.0, false, false).pending_visible);
                assert!(live.reason.unwrap().contains_rect(
                    paint_steam_connection_reason(ui.painter(), &layout, &connect).unwrap()));
                assert!(header_notification_label(Some(state.unread_notifications)).ends_with(": 3"));
                actual = Some(layout);
            });
            textures.finish(&mut out);
            let actual = actual.unwrap();
            let live = actual.live.unwrap();
            let has_text = |text, cell: Rect| out.shapes.iter().any(|shape| matches!(&shape.shape,
                egui::Shape::Text(t) if t.galley.job.text == text && cell.contains_rect(shape.clip_rect)));
            assert!(has_text(clock, actual.clock_rect), "long time survives in its own lane");
            assert!(has_text(icons::CLOCK, live.recording_save.unwrap()), "save remains distinct from replay");
        }
    }


    fn m29yz_badge_layout(screen: Rect, scale: f32, factor: f32, page: PageChrome) -> TopBarLayout {
        let left = if page == PageChrome::Home { Re5Left::Icon } else { Re5Left::Title };
        re5_header_layout_with_text(screen, scale, left, Re5Indicators {
            controller: true, download: true, settings: true, support: true, bell: true,
            chat: true, recording: true, party: true, bluetooth: true, battery: true,
            avatar: true,
        }, true, Some(200.0 * scale), Re5Activity {
            cloud_sync: true, recording_save: true, clock_ink_width: Some(105.0 * scale * factor),
        }, Re5TextSizing { factor, battery_ink_width: Some(33.0 * scale * factor),
            download_ink_width: Some(34.0 * scale * factor) })
    }

    #[test]
    fn m29yz_header_badge_touch_and_same_batch_move_hits() {
        use HeaderStatusAction as A;
        use egui::{Event, PointerButton, TouchPhase};
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let edge = |pos, pressed| Event::PointerButton {
            pos, button: PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE,
        };
        let touch = |id, pos, phase| Event::Touch {
            device_id: egui::TouchDeviceId(1), id: egui::TouchId(id), phase, pos, force: None,
        };
        let worker = CapsuleWorker { owner: 7, app: 42, job: 10 };
        let stale_worker = CapsuleWorker { job: 11, ..worker };
        let mut time = 0.0;
        for lang in [i18n::Lang::SimplifiedChinese, i18n::Lang::English, i18n::Lang::French] {
            crate::builtin::with_language(lang, || {
                for scale in [1.0, 1.25, 1.42, 1.5] {
                    for factor in [1.0, 1.5] {
                        for page in [PageChrome::Home, PageChrome::Library, PageChrome::Detail] {
                            let screen = Rect::from_min_size(Pos2::ZERO, vec2(800.0, 600.0));
                            let layout = m29yz_badge_layout(screen, scale, factor, page);
                            let bar = layout.bar_rect;
                            let mut contacts = HeaderStatusGate::default();
                            let mut download = DownloadLinkGate::default();
                            let mut focus = super::super::super::focus::Focus::default();
                            let mut paint = sample_top_state();
                            paint.bluetooth = HeaderBluetooth::Connected;
                            let mut frame = |events, active_worker| {
                                time += 0.017;
                                let mut result = Vec::new();
                                let mut raw = egui::RawInput {
                                    screen_rect: Some(screen), events, time: Some(time), ..Default::default()
                                };
                                raw.viewports.get_mut(&egui::ViewportId::ROOT).unwrap().native_pixels_per_point = Some(scale);
                                let mut out = ctx.run_ui(raw, |ui| {
                                    let clip = ui.clip_rect().intersect(bar);
                                    let mut cells = [None; A::ALL.len()];
                                    cells[A::Download as usize] = layout.download_rect
                                        .and_then(|rect| visible_header_target(rect, bar, clip));
                                    for (link, rect) in home_status_links(&layout, page == PageChrome::Home) {
                                        cells[link.action() as usize] = visible_header_target(rect, bar, clip);
                                    }
                                    paint_top_bar_with_radio_and_full(ui.painter(), &layout, &paint, Some(page),
                                        None, HeaderWifi::Disconnected, false);
                                    let _ = paint_header_activity_badges(ui.painter(), &layout,
                                        HeaderCloud::Syncing, true, 0.0, false, false);
                                    focus.begin(ui, None, false);
                                    let nr = ui.ctx().cumulative_frame_nr();
                                    let primary = contacts.primary_for_frame(ui);
                                    contacts.show_with_identity(nr, (1, 7, 10), cells, primary.pressed,
                                        HeaderStatusIdentity { download: Some(active_worker), ..Default::default() });
                                    contacts.observe_primary(ui, &primary);
                                    download.show(nr, Some(active_worker));
                                    download.observe_primary(Some(active_worker), &contacts, &primary);
                                    for action in [A::Download, A::Wifi, A::Battery] {
                                        let Some(rect) = contacts.visible(action) else { continue; };
                                        let hit = header_status_hit(&mut focus, ui, action, rect, clip,
                                            &contacts, primary.released);
                                        let pointer = contacts.direct_touch_click(action)
                                            || hit.response.as_ref().is_some_and(|r| r.clicked());
                                        if hit.activated && (action != A::Download || download.accepts(active_worker, pointer)) {
                                            result.push(action.id());
                                        }
                                    }
                                    if !primary.down { contacts.pointer = None; download.pointer = None; }
                                });
                                textures.finish(&mut out);
                                result
                            };
                            let dl = layout.download_rect.unwrap();
                            assert!(frame(vec![], worker).is_empty());
                            for (action, rect) in [(A::Download, dl), (A::Wifi, layout.wifi_rect),
                                (A::Battery, layout.battery_rect.unwrap())] {
                                let target = rect.center();
                                let allowed = action == A::Download || page == PageChrome::Home;
                                assert!(frame(vec![touch(1, target, TouchPhase::Start)], worker).is_empty());
                                let ended = frame(vec![touch(1, target, TouchPhase::End),
                                    Event::PointerMoved(pos2(rect.right() + 1.0, target.y))], worker);
                                assert_eq!(ended, if allowed { vec![action.id()] } else { Vec::new() });

                                // A 2pt cross-boundary release can still look like
                                // a click to egui. A trailing move cannot redeem it.
                                let inside = pos2(rect.right() - 1.0, target.y);
                                let outside = pos2(rect.right() + 1.0, target.y);
                                assert!(frame(vec![Event::PointerMoved(inside), edge(inside, true)], worker).is_empty());
                                let ended = frame(vec![edge(inside, false), Event::PointerMoved(outside)], worker);
                                assert_eq!(ended, if allowed { vec![action.id()] } else { Vec::new() });
                                assert!(frame(vec![Event::PointerMoved(inside), edge(inside, true)], worker).is_empty());
                                assert!(frame(vec![edge(outside, false), Event::PointerMoved(inside)], worker).is_empty());
                            }
                            let target = dl.center();
                            let other = layout.wifi_rect.center();
                            assert!(frame(vec![touch(2, target, TouchPhase::Start), edge(other, true)], worker).is_empty());
                            assert!(frame(vec![touch(2, target, TouchPhase::End), edge(other, false)], worker).is_empty());
                            assert!(frame(vec![touch(3, target, TouchPhase::Start)], worker).is_empty());
                            assert!(frame(vec![touch(3, target, TouchPhase::Cancel)], worker).is_empty());
                            assert!(frame(vec![touch(3, target, TouchPhase::End)], worker).is_empty());
                            assert!(frame(vec![touch(4, target, TouchPhase::Start)], worker).is_empty());
                            assert!(frame(vec![touch(4, target, TouchPhase::End)], stale_worker).is_empty());
                            assert!(frame(vec![touch(5, target, TouchPhase::Start), edge(target, true)], stale_worker).is_empty());
                            assert_eq!(frame(vec![touch(5, target, TouchPhase::End), edge(target, false), Event::PointerGone],
                                stale_worker), vec![A::Download.id()]);
                        }
                    }
                }
            });
        }
    }


    #[test]
    fn m53p_bluetooth_unknown_keeps_a_neutral_current_lane_without_reviving_old_link() {
        let ctx = egui::Context::default();
        ui::install_fonts(&ctx);
        let mut textures = crate::test_textures::FrameTextures::default();
        for (width, dpr) in [(600.0, 1.0), (720.0, 1.42), (1353.5, 1.5)] {
            for factor in [1.0, 1.5] {
                let screen = Rect::from_min_size(pos2(9.0, 5.0), vec2(width, 540.0));
                let scale=1.42;
                let mut known_cells = None;
                for (power, unavailable, connected, expected) in [
                    (Some(true), false, true, HeaderBluetooth::Connected),
                    (None, false, true, HeaderBluetooth::Unknown),
                    (None, false, false, HeaderBluetooth::Unknown),
                    (Some(true), false, false, HeaderBluetooth::Powered),
                    (Some(false), false, true, HeaderBluetooth::Hidden),
                    (None, true, true, HeaderBluetooth::Hidden),
                    (Some(true), false, true, HeaderBluetooth::Connected),
                ] {
                    let state=HeaderBluetooth::from_observation(power, unavailable, connected);
                    assert_eq!(state,expected);
                    let mut raw=egui::RawInput{screen_rect:Some(screen),focused:true,..Default::default()};
                    raw.viewports.entry(egui::ViewportId::ROOT).or_default().native_pixels_per_point=Some(dpr);
                    let mut observed=None;
                    let mut out=ctx.run_ui(raw,|ui|{
                        ui.set_clip_rect(screen);
                        let p=ui.painter();
                        let height=header_height_with_text(screen,scale,factor);
                        let unit=re5_header_nominal_unit(scale,height)*factor;
                        let ink_width=|label:&str,font:FontId| {
                            primitives::chrome_galley_bounds(&p.layout_no_wrap(label.into(),font,SpPalette::HIGH_EMPHASIS)).width()
                        };
                        let clock="vendredi 1 janvier · 23:59";
                        let reason="Synthetic offline";
                        let flags=Re5Indicators{settings:true,bell:true,bluetooth:state.is_visible(),battery:true,avatar:true,..Default::default()};
                        let layout=re5_header_layout_with_text(screen,scale,Re5Left::Icon,flags,true,
                            Some(ink_width(reason,header_reason_font(unit,height))+20.0*unit),
                            Re5Activity{clock_ink_width:Some(ink_width(clock,w::font_medium(16.0*unit))),..Default::default()},
                            Re5TextSizing{factor,battery_ink_width:Some(ink_width("67%",w::font_medium(14.0*unit))),download_ink_width:None});
                        let live=layout.live.unwrap();
                        let mut cells=vec![layout.search_rect,live.reason.unwrap(),live.settings.unwrap(),layout.bell_rect];
                        cells.extend(layout.bt_rect);
                        cells.extend([layout.wifi_rect,layout.battery_rect.unwrap(),layout.clock_rect,live.avatar_hit.unwrap()]);
                        assert!(cells.iter().all(|r| r.is_positive() && layout.bar_rect.contains_rect(*r)));
                        assert!(cells.windows(2).all(|r|r[0].right()<=r[1].left()));
                        let label=header_bluetooth_reading(state);
                        assert_eq!(label.is_some(),state.is_visible());
                        let paint=TopBarState{bg_opacity:0.0,opaque:false,page_title:None,search_focused:false,
                            home_edge_search:false,search_placeholder:"",download_summary:None,download_focused:false,
                            unread_notifications:3,bell_focused:false,recording:HeaderRecording::Stopped,
                            bluetooth:state,wifi_strength:Some(0),battery_percent:Some(67),battery_charging:false,
                            clock_text:clock,avatar_initials:"",presence:UserPresence::Offline,avatar_focused:false,skip_avatar_fill:true};
                        paint_top_bar_with_radio_and_full(p,&layout,&paint,Some(PageChrome::Home),None,HeaderWifi::Disconnected,false);
                        let offline=paint_steam_connection_reason(p,&layout,reason).unwrap();
                        assert!(live.reason.unwrap().contains_rect(offline));
                        if let Some(bt)=layout.bt_rect {
                            let expected_label=match expected {
                                HeaderBluetooth::Connected=>t!("Connected"),
                                HeaderBluetooth::Powered=>t!("On"),
                                HeaderBluetooth::Unknown=>t!("Unknown"),
                                HeaderBluetooth::Hidden=>unreachable!(),
                            };
                            assert_eq!(label.as_deref(),Some(format!("{} · {expected_label}",t!("Bluetooth")).as_str()));
                            let passive=expose_passive_header_status(ui,layout.bar_rect,bt,"m53p-bt-current",label.as_deref().unwrap()).unwrap();
                            assert!(!passive.sense.senses_click() && !passive.sense.is_focusable());
                            let clip=ui.clip_rect();
                            ui.set_clip_rect(Rect::from_min_max(bt.min,pos2(bt.left()+0.2/dpr,bt.bottom())));
                            assert!(expose_passive_header_status(ui,layout.bar_rect,bt,"m53p-bt-clipped",label.as_deref().unwrap()).is_none());
                            ui.set_clip_rect(clip);
                            let positions=(layout.bell_rect,bt,layout.wifi_rect,layout.battery_rect.unwrap(),layout.clock_rect);
                            if let Some(known)=known_cells {assert_eq!(positions,known);}
                            else {known_cells=Some(positions);}
                        } else {assert_eq!(expected,HeaderBluetooth::Hidden);}
                        observed=Some(layout);
                    });
                    textures.with_frame(&mut out,|_,out|{
                        let layout=observed.unwrap();
                        let shapes=|r:Rect|out.shapes.iter().filter(move |s|r.contains_rect(s.clip_rect));
                        assert!(shapes(layout.bell_rect).any(|s|matches!(&s.shape,egui::Shape::Circle(c)if c.fill==SpPalette::BLUE_8)));
                        assert!(shapes(layout.wifi_rect).any(|s|matches!(&s.shape,egui::Shape::LineSegment{stroke,..}if stroke.color==SpPalette::DESTRUCTIVE_RED)));
                        assert!(shapes(layout.battery_rect.unwrap()).any(|s|matches!(&s.shape,egui::Shape::Text(t)if t.galley.text()=="67%")));
                        let clock_shape=shapes(layout.clock_rect).find(|s| matches!(&s.shape,egui::Shape::Text(t)if t.galley.text()=="vendredi 1 janvier · 23:59")).expect("complete long clock reading");
                        assert!(layout.clock_rect.expand(0.1).contains_rect(clock_shape.shape.visual_bounding_rect()));
                        if let Some(bt)=layout.bt_rect {
                            let want=match expected {
                                HeaderBluetooth::Connected=>SpPalette::HIGH_EMPHASIS,
                                HeaderBluetooth::Powered=>SpPalette::FIELD_LABEL,
                                HeaderBluetooth::Unknown=>WIFI_UNLIT_INK,
                                HeaderBluetooth::Hidden=>unreachable!(),
                            };
                            let lines:Vec<_>=shapes(bt).filter_map(|s|match &s.shape {
                                egui::Shape::LineSegment{points,stroke}=>Some((points,stroke)),_=>None
                            }).collect();
                            assert_eq!(lines.len(),5);
                            assert!(lines.iter().all(|(p,s)|s.color==want && p.iter().all(|pt|bt.contains(*pt))));
                        } else {
                            assert_eq!(state,HeaderBluetooth::Hidden);
                        }
                    });
                }
            }
        }
    }

    #[test]
    fn m29yz_header_bluetooth_and_subpixel_passive_disclosures() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(800.0, 600.0));
        for lang in [i18n::Lang::SimplifiedChinese, i18n::Lang::English, i18n::Lang::French] {
            crate::builtin::with_language(lang, || {
                let powered = header_bluetooth_reading(HeaderBluetooth::Powered).unwrap();
                let connected = header_bluetooth_reading(HeaderBluetooth::Connected).unwrap();
                assert_eq!(powered, format!("{} · {}", t!("Bluetooth"), t!("On")));
                assert_eq!(connected, format!("{} · {}", t!("Bluetooth"), t!("Connected")));
                assert_ne!(powered, connected);
                assert_eq!(header_bluetooth_reading(HeaderBluetooth::Hidden), None);
                for scale in [1.0, 1.25, 1.42, 1.5] {
                    for factor in [1.0, 1.5] {
                        for page in [PageChrome::Home, PageChrome::Library, PageChrome::Detail] {
                            let layout = m29yz_badge_layout(screen, scale, factor, page);
                            let bar = layout.bar_rect;
                            let bt = layout.bt_rect.unwrap();
                            let mut raw = egui::RawInput { screen_rect: Some(screen), ..Default::default() };
                            raw.viewports.get_mut(&egui::ViewportId::ROOT).unwrap().native_pixels_per_point = Some(scale);
                            let mut out = ctx.run_ui(raw, |ui| {
                                let item = expose_passive_header_status(ui, bar, bt, "m29yz-bt-on", &powered).unwrap();
                                assert_eq!(item.interact_rect, bt);
                                assert!(!item.sense.senses_click());
                                let item = expose_passive_header_status(ui, bar, bt, "m29yz-bt-connected", &connected).unwrap();
                                assert!(!item.sense.senses_click());
                                let wifi = layout.wifi_rect;
                                let battery = layout.battery_rect.unwrap();
                                let pixel = ui.ctx().pixels_per_point().recip();
                                for (cell, label) in [(bt, connected.as_str()), (wifi, "Wi-Fi"), (battery, "Battery")] {
                                    for clip in [
                                        Rect::from_min_max(cell.min, pos2(cell.left() + 0.2 * pixel, cell.bottom())),
                                        Rect::from_min_max(cell.min, pos2(cell.right(), cell.top() + 0.2 * pixel)),
                                    ] {
                                        let original = ui.clip_rect();
                                        ui.set_clip_rect(clip);
                                        assert!(expose_passive_header_status(ui, bar, cell, "m29yz-sliver", label).is_none());
                                        ui.set_clip_rect(original);
                                    }
                                    let subpixel_bar = Rect::from_min_max(cell.min, pos2(cell.left() + 0.2 * pixel, cell.bottom()));
                                    assert!(expose_passive_header_status(ui, subpixel_bar, cell, "m29yz-outside-bar", label).is_none());
                                }
                            });
                            textures.finish(&mut out);
                        }
                    }
                }
            });
        }
    }

    #[test]
    fn m29yz_concurrent_badges_keep_consistent_scale_and_offline_link_height() {
        let ctx = egui::Context::default();
        install_chrome_footer_test_fonts(&ctx);
        let mut textures = crate::test_textures::FrameTextures::default();
        let mut compressed = 0;
        let mut links = 0;
        for lang in [i18n::Lang::SimplifiedChinese, i18n::Lang::English, i18n::Lang::French] {
            crate::builtin::with_language(lang, || {
                let reason = SteamConnectionStatus::GoOnlineFailed.label();
                for width in [600.0, 800.0, 960.0, 1280.0, 1353.5] {
                    for scale in [1.0, 1.25, 1.42, 1.5] {
                        for factor in [1.0, 1.5] {
                            let screen = Rect::from_min_size(Pos2::ZERO, vec2(width, 700.0));
                            let layout = m29yz_badge_layout(screen, scale, factor, PageChrome::Home);
                            let live = layout.live.unwrap();
                            let reason_cell = live.reason.unwrap();
                            let cells = [layout.download_rect.unwrap(), layout.bt_rect.unwrap(), layout.wifi_rect,
                                layout.battery_rect.unwrap(), live.cloud_sync.unwrap(), live.recording_save.unwrap(), reason_cell];
                            for (i, &cell) in cells.iter().enumerate() {
                                assert!(cell.is_positive() && layout.bar_rect.contains_rect(cell));
                                assert!(cells[i + 1..].iter().all(|&other| !cell.intersect(other).is_positive()));
                            }
                            compressed += usize::from(layout.status_unit < 0.95 * live.nominal_unit);
                            let mut state = sample_top_state();
                            state.download_summary = Some(HeaderDownload::Task { phase: CapsulePhase::Network,
                                progress: Some((0.42, "42%")) });
                            state.bluetooth = HeaderBluetooth::Connected;
                            let mut paint = |layout: TopBarLayout, charging| {
                                state.battery_percent = Some(if charging { 90 } else { 8 });
                                state.battery_charging = charging;
                                let battery = HeaderBatteryDisplay {
                                    kind: if charging { HeaderBatteryKind::Charging } else { HeaderBatteryKind::Low },
                                    percent: state.battery_percent, external: charging, critical: !charging,
                                    charge_limit: None, power_source: Some(charging),
                                };
                                let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                                    let p = ui.painter();
                                    paint_top_bar_with_radio_and_full(p, &layout, &state, Some(PageChrome::Home),
                                        None, HeaderWifi::Connected(Some(4)), false);
                                    paint_header_battery_mark(p, &layout, battery);
                                    let ink = paint_header_activity_badges(p, &layout, HeaderCloud::Syncing,
                                        true, 0.0, false, false);
                                    assert_eq!((ink.cloud, ink.recording_save), (live.cloud_sync, live.recording_save));
                                    let pill = paint_steam_connection_reason(p, &layout, reason).unwrap();
                                    assert!(reason_cell.contains_rect(pill));
                                    let link = header_connection_target(p, &layout, reason, screen);
                                    if layout.bar_rect.height() >= 40.0 && reason_cell.width() >= 32.1 {
                                        assert!(pill.height() >= 24.0 && link == Some(pill));
                                        links += 1;
                                    } else if reason_cell.width() < 32.0 {
                                        assert!(link.is_none());
                                    }
                                    let mut clipped = layout;
                                    clipped.live.as_mut().unwrap().reason = Some(Rect::from_min_size(reason_cell.min,
                                        vec2(31.0_f32.min(reason_cell.width()), reason_cell.height())));
                                    assert!(header_connection_target(p, &clipped, reason, screen).is_none());
                                });
                                textures.with_frame(&mut out, |frame, output| {
                                    assert!(frame.image(egui::TextureId::Managed(0)).is_some());
                                    cells.map(|cell| {
                                        let actual: Vec<_> = output.shapes.iter().filter_map(|shape| {
                                            let ink = shape.shape.visual_bounding_rect().intersect(shape.clip_rect);
                                            (cell.contains_rect(shape.clip_rect) && ink.is_positive()).then_some(ink)
                                        }).collect();
                                        assert!(!actual.is_empty());
                                        assert!(actual.iter().all(|r| cell.contains_rect(*r)));
                                        actual
                                    })
                                })
                            };
                            for charging in [false, true] {
                                let mut wifi_only = layout;
                                wifi_only.status_unit *= 0.55;
                                assert_eq!(paint(layout, charging), paint(wifi_only, charging),
                                    "only Wi-Fi-derived scale changed; width {width}, scale {scale}, text {factor}");
                            }
                        }
                    }
                }
            });
        }
        assert!(compressed > 0 && links > 0);
    }


    #[test]
    fn w42_connection_reason_pill_stays_in_its_own_cell_at_native_ui_scales() {
        let ctx=egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        ui::install_fonts(&ctx);
        let flags=Re5Indicators {controller:true, download:true, settings:true, support:true,
            bell:true, chat:true, recording:true, party:true, bluetooth:true, battery:true, avatar:true};
        for s in [1.0,1.25,1.5] {
            for width in [360.0,500.0,1353.5] {
                let screen=Rect::from_min_size(Pos2::ZERO,vec2(width,761.5));
                let mut out = ctx.run_ui(egui::RawInput {screen_rect:Some(screen),..Default::default()},|ui| {
                    let layout=re5_header_layout_with_reason(screen,s,Re5Left::Icon,flags,true,Some(170.0*s));
                    let Some(reason)=layout.live.and_then(|live|live.reason) else {return;};
                    for label in ["Offline mode","Reconnecting…","Network unreachable","Connection error","Connected to Steam"] {
                        if let Some((rect,_))=steam_connection_badge(ui.painter(),&layout,label) {
                            assert!(reason.contains_rect(rect));
                            assert!(layout.bar_rect.contains_rect(rect));
                            for slot in [layout.search_rect,layout.wifi_rect,layout.bell_rect,
                                layout.clock_rect,layout.avatar_rect] {
                                assert!(!slot.intersect(rect).is_positive());
                            }
                        }
                    }
                });
                textures.finish(&mut out);
            }
        }
    }

    #[test]
    fn w29_transport_reason_priority_is_lazy_and_steam_offline_wins_over_wifi() {
        let mut state = client::State::default();
        state.phase=client::state::Phase::LoggedIn;
        state.steam_id=7;
        state.account="fixture".into();
        state.link = client::Link::Offline;
        let offline=steam_status_from_observations(&state,None);
        assert_eq!(select_header_reason(offline, || panic!("radio must not override Steam"),
            || panic!("voice must not override Steam")).as_deref(), offline.notice());
        state.link = client::Link::Online;
        let online=steam_status_from_observations(&state,None);
        assert_eq!(online, SteamConnectionStatus::Online);
        assert_eq!(select_header_reason(online, || Some("wifi reason".into()),
            || panic!("voice must not override radio")).as_deref(), Some("wifi reason"));
        assert_eq!(select_header_reason(online, || None, || Some("voice notice".into())).as_deref(), Some("voice notice"));
        assert!(select_header_reason(online, || None, || None).is_none());
    }

    #[test]
    fn w50_steady_online_uses_exact_icon_only_header_and_nononline_keeps_priority() {
        use SteamConnectionStatus as S;
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        ui::install_fonts(&ctx);
        let flags = Re5Indicators { controller:true, download:true, settings:true, support:true,
            bell:true, chat:true, recording:true, party:true, bluetooth:true, battery:true, avatar:true };
        let mut state = client::State::default();
        state.phase=client::state::Phase::LoggedIn;
        state.steam_id=7;
        state.account="fixture".into();
        state.link=client::Link::Online;
        let online=steam_status_from_observations(&state,None);
        assert_eq!(online,S::Online);
        // Settings still reads the real authenticated connection status.
        assert!(!online.label().is_empty());
        assert!(online.notice().is_none());
        assert!(!online.settings_link(true));
        for page in [Page::Settings, Page::GameManage(42)] {
            let group = SteamHeaderGroup::for_route(&page);
            let left = re5_left(&page,group,true,false,None);
            assert_eq!(left, Re5Left::Icon);
            for scale in [1.0,1.25,1.42,1.5,2.0] {
                for width in [500.0,1353.5,1920.0] {
                    let screen=Rect::from_min_size(Pos2::ZERO,vec2(width,761.5));
                    let mut out=ctx.run_ui(egui::RawInput {screen_rect:Some(screen),..Default::default()},|ui| {
                        let label=select_header_reason(online,||None,||None);
                        assert!(label.is_none());
                        let measured=header_reason_width(ui.ctx(),group,label.as_deref(),scale);
                        assert!(measured.is_none());
                        let actual=re5_header_layout_with_reason(screen,scale,left,flags,true,measured);
                        let stock=re5_header_layout_with_reason(screen,scale,left,flags,true,None);
                        // No phantom lane or compressed icons/hit geometry.
                        assert_eq!(actual,stock);
                        assert!(actual.live.unwrap().reason.is_none());
                        assert!(actual.search_rect.is_positive() && actual.wifi_rect.is_positive());
                        assert!(actual.bell_rect.is_positive() && actual.clock_rect.is_positive());
                        assert!(actual.avatar_rect.is_positive() && actual.battery_rect.is_some());
                        if let Some(label)=label.as_deref() {
                            paint_steam_connection_reason(ui.painter(),&actual,label);
                        }
                    });
                    textures.finish(&mut out);
                    assert!(!collect_shapes(&out.shapes).iter().any(|shape| matches!(shape,egui::Shape::Rect(r)
                        if r.fill==Color32::from_rgb(32,47,59) || r.fill==Color32::from_rgb(65,54,34))));
                    assert!(!collect_shapes(&out.shapes).iter().any(|shape| matches!(shape,egui::Shape::Text(t)
                        if t.galley.job.text==online.label())));
                }
            }
        }
        // Every non-online/transactional state still outranks other fallback
        // messages. This does not alter the separate admitted link toast.
        for status in [S::NotSignedIn,S::Connecting,S::OfflineMode,S::Reconnecting,
            S::NetworkUnreachable,S::ConnectionFailed,S::Pending,S::OnlineSignInRequired,S::GoOnlineFailed] {
            assert_eq!(select_header_reason(status,||panic!("radio hidden by transport"),
                ||panic!("voice hidden by transport")).as_deref(),Some(status.label()));
        }
    }

    #[test]
    fn w50_actual_reason_layout_paint_and_overlay_visibility_keep_long_messages() {
        use SteamConnectionStatus as S;
        let ctx=egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        ui::install_fonts(&ctx);
        let page=Page::Settings;
        let normal=SteamHeaderGroup::for_route(&page);
        let covered=SteamHeaderGroup::resolve(SteamHeaderContext {
            page:&page,is_login:false,in_game_normal_play:false,controller_view_fullscreen:false,
            overlay:SteamOverlayKind::Modal,
        });
        assert!(matches!(covered,SteamHeaderGroup::OverlaySuppressed { .. }));
        let flags=Re5Indicators { controller:true,download:true,settings:true,support:true,
            bell:true,chat:true,recording:true,party:true,bluetooth:true,battery:true,avatar:true };
        let long="An intentionally long synthetic radio/voice reason that must be clipped to its own current status cell";
        let labels=[
            select_header_reason(S::OfflineMode,||None,||None).unwrap(),
            select_header_reason(S::Reconnecting,||None,||None).unwrap(),
            select_header_reason(S::OnlineSignInRequired,||None,||None).unwrap(),
            select_header_reason(S::Online,||Some(long.into()),||panic!("radio wins")).unwrap(),
            select_header_reason(S::Online,||None,||Some(long.into())).unwrap(),
        ];
        for scale in [1.0,1.25,1.42,1.5,2.0] {
            for width in [500.0,1353.5] {
                let screen=Rect::from_min_size(Pos2::ZERO,vec2(width,761.5));
                for label in &labels {
                    let mut cell=None;
                    let mut out=ctx.run_ui(egui::RawInput {screen_rect:Some(screen),..Default::default()},|ui| {
                        let measured=header_reason_width(ui.ctx(),normal,Some(label),scale);
                        assert!(measured.is_some());
                        let layout=re5_header_layout_with_reason(screen,scale,Re5Left::Icon,flags,true,measured);
                        let reserved=layout.live.unwrap().reason.expect("actual message owns reason lane");
                        cell=Some(reserved);
                        let (badge,galley)=steam_connection_badge(ui.painter(),&layout,label)
                            .expect("nonempty reason must paint");
                        assert!(reserved.contains_rect(badge) && layout.bar_rect.contains_rect(badge));
                        assert_eq!(galley.rows.len(),1);
                        for icon in [layout.search_rect,layout.wifi_rect,layout.bell_rect,layout.clock_rect,layout.avatar_rect] {
                            assert!(!icon.intersect(badge).is_positive());
                        }
                        let _ = paint_steam_connection_reason(ui.painter(),&layout,label);
                        for group in [covered,SteamHeaderGroup::Hidden] {
                            let hidden_width=header_reason_width(ui.ctx(),group,Some(label),scale);
                            assert!(hidden_width.is_none());
                            let hidden=re5_header_layout_with_reason(screen,scale,Re5Left::Icon,flags,true,hidden_width);
                            assert!(hidden.live.unwrap().reason.is_none());
                            assert!(hidden.wifi_rect.is_positive() && hidden.clock_rect.is_positive());
                            assert!(steam_connection_badge(ui.painter(),&hidden,label).is_none());
                        }
                    });
                    textures.finish(&mut out);
                    let reserved=cell.unwrap();
                    assert!(collect_shapes(&out.shapes).iter().any(|shape| matches!(shape,egui::Shape::Rect(r)
                        if r.fill==Color32::from_rgb(65,54,34) && reserved.contains_rect(r.rect))));
                    assert!(out.shapes.iter().any(|shape| matches!(&shape.shape,egui::Shape::Text(t)
                        if reserved.contains_rect(shape.clip_rect) && !t.galley.job.text.is_empty())));
                }
            }
        }
    }

    #[test]
    fn w52_field_clock_dense_keeps_readable_trailing_ink_and_sidebar_focus() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        ui::install_fonts(&ctx);
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(720.0, 520.0));
        let scale = 1.5;
        let clock = "11:59 PM";
        let font = w::font_medium(16.0 * scale);
        let mut observed = None;
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            let page = Page::Settings;
            let group = SteamHeaderGroup::for_route(&page);
            let left = re5_left(&page, group, true, false, None);
            let flags = Re5Indicators { controller: true, download: true, settings: true, support: true,
                bell: true, chat: true, recording: true, party: true, bluetooth: true, battery: true, avatar: true };
            let clock_width = ui.ctx().fonts_mut(|fonts| {
                let g = fonts.layout_no_wrap(clock.to_owned(), font.clone(), SpPalette::HIGH_EMPHASIS);
                primitives::chrome_galley_bounds(&g).width()
            });
            let layout = re5_header_layout_with_activity(screen, scale, left, flags, true, Some(200.0),
                Re5Activity { cloud_sync: true, recording_save: true, clock_ink_width: Some(clock_width) });
            let live = layout.live.unwrap();
            let ordered = [Some(layout.search_rect), live.reason, live.controller, layout.download_rect,
                live.cloud_sync, live.settings, live.support, Some(layout.bell_rect), live.chat,
                live.recording_save, layout.recording_rect, live.party, layout.bt_rect,
                Some(layout.wifi_rect), layout.battery_rect, Some(layout.clock_rect), live.avatar_hit];
            let ordered: Vec<_> = ordered.into_iter().flatten().collect();
            assert_eq!(ordered.len(), 17);
            assert!(ordered.iter().all(|r| r.is_positive() && layout.bar_rect.contains_rect(*r)));
            assert!(ordered.windows(2).all(|p| p[0].right() <= p[1].left()));
            assert!(layout.status_unit < scale, "fixture must actually compress adjacent status cells");
            assert_eq!(layout.avatar_rect.size(), vec2(48.0, 48.0));
            assert!(layout.avatar_rect.left() - layout.clock_rect.right() >= 6.0);

            let sidebar_id = Id::unique("w52-fixture-sidebar");
            let sidebar = Rect::from_min_size(pos2(2.0, layout.bar_rect.bottom() + 2.0), vec2(160.0, 32.0));
            let mut focus = super::super::super::focus::Focus::default();
            focus.begin(ui, None, false);
            focus.current = Some(sidebar_id);
            let hit = focus.item(ui, sidebar_id, sidebar, ui.clip_rect(), Place::Page);
            assert!(hit.focused);
            let search = visible_header_target(layout.search_rect, layout.bar_rect, ui.clip_rect()).unwrap();
            assert!(!top_search_hit(&mut focus, ui, search, ui.clip_rect()).focused);
            assert_eq!(focus.current, Some(sidebar_id));

            let mut state = sample_top_state();
            state.clock_text = clock;
            state.bluetooth = HeaderBluetooth::Connected;
            state.battery_percent = Some(8);
            let reading = paint_top_bar_with_radio_and_full(ui.painter(), &layout, &state,
                appearance_for_header_group(group, &page, false), None, HeaderWifi::Connected(None), false);
            observed = Some((layout, reading.clock));
        });
        textures.finish(&mut out);
        let (layout, receipt) = observed.unwrap();
        let receipt = receipt.expect("clock emits proof of its own complete ink");
        assert!(layout.clock_rect.contains_rect(receipt));
        assert!(!layout.battery_rect.unwrap().intersect(receipt).is_positive());
        let clock_shape = out.shapes.iter().find(|shape| matches!(&shape.shape, egui::Shape::Text(t)
            if t.galley.job.text == clock && layout.clock_rect.contains_rect(shape.clip_rect)))
            .expect("whole real clock paints inside its own clipped lane");
        let egui::Shape::Text(clock_shape) = &clock_shape.shape else { unreachable!() };
        assert_eq!(clock_shape.galley.job.sections[0].format.font_id.size, font.size);
        assert!(out.shapes.iter().any(|shape| matches!(&shape.shape, egui::Shape::Rect(r)
            if r.rect == layout.avatar_rect && r.fill == SpPalette::GREYNEUTRAL_7)));
        assert!(out.shapes.iter().any(|shape| matches!(&shape.shape, egui::Shape::Circle(r)
            if r.fill == SpPalette::DESTRUCTIVE_RED && layout.recording_rect.unwrap().contains(r.center))));
        assert!(out.shapes.iter().any(|shape| matches!(&shape.shape, egui::Shape::LineSegment { points, stroke }
            if stroke.color == SpPalette::HIGH_EMPHASIS
                && points.iter().all(|pt| layout.wifi_rect.contains(*pt)))));
    }

    #[test]
    fn w52_long_clock_and_live_shortcuts_keep_a_full_square_when_it_fits() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        ui::install_fonts(&ctx);
        let screen = Rect::from_min_size(pos2(13.0, 7.0), vec2(600.0, 720.0));
        let scale = 1.5;
        let clock = "11:59:59 PM (UTC+08:00)";
        let flags = Re5Indicators { controller: true, download: true, settings: true, support: true,
            bell: true, chat: true, recording: true, party: true, bluetooth: true,
            battery: true, avatar: true };
        let mut observed = None;
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            let p = ui.painter();
            let galley = p.layout_no_wrap(clock.to_owned(), w::font_medium(16.0 * scale),
                SpPalette::HIGH_EMPHASIS);
            let measured = primitives::chrome_galley_bounds(&galley).width();
            assert!(measured > 108.0 * scale, "exercise the clock's capped extra-width request");
            let activity = Re5Activity { cloud_sync: true, recording_save: true,
                clock_ink_width: Some(measured) };
            let layout = re5_header_layout_with_activity(screen, scale, Re5Left::Icon,
                flags, true, Some(200.0), activity);
            let live = layout.live.unwrap();
            let cells = [layout.download_rect.unwrap(), live.cloud_sync.unwrap(), layout.bell_rect,
                live.recording_save.unwrap(), layout.recording_rect.unwrap(), live.party.unwrap(),
                layout.clock_rect, live.avatar_hit.unwrap()];
            assert!(cells.iter().all(|r| r.is_positive() && layout.bar_rect.contains_rect(*r)));
            assert!(cells.windows(2).all(|p| p[0].right() <= p[1].left()));
            assert!(layout.clock_rect.width() >= 48.0 - 0.01);
            assert!((layout.avatar_rect.width() - 48.0).abs() < 0.01);
            assert!((layout.avatar_rect.height() - 48.0).abs() < 0.01);
            assert!(layout.avatar_rect.left() - layout.clock_rect.right() >= 6.0 - 0.01);

            let mut state = sample_top_state();
            state.clock_text = clock;
            state.download_summary = Some(HeaderDownload::Task {
                phase: CapsulePhase::Network, progress: Some((0.42, "42%")),
            });
            paint_top_bar_with_radio_and_full(p, &layout, &state, Some(PageChrome::Home),
                None, HeaderWifi::Connected(Some(4)), false);
            let _ = paint_header_activity_badges(p, &layout, HeaderCloud::Failed, true, 0.0, false, false);
            observed = Some(layout);
        });
        textures.finish(&mut out);
        let layout = observed.expect("the egui fixture painted");
        let live = layout.live.unwrap();
        let text_in = |text: &str, cell: Rect| out.shapes.iter().any(|s| {
            cell.contains_rect(s.clip_rect) && matches!(&s.shape, egui::Shape::Text(t)
                if t.galley.job.text == text && !t.galley.elided
                    && s.clip_rect.expand(0.51).contains_rect(t.visual_bounding_rect()))
        });
        assert!(text_in(clock, layout.clock_rect));
        assert!(text_in("42%", layout.download_rect.unwrap()));
        let circle_in = |ink, cell: Rect| out.shapes.iter().any(|s| {
            cell.contains_rect(s.clip_rect) && matches!(&s.shape, egui::Shape::Circle(r)
                if r.fill == ink && cell.contains(r.center))
        });
        assert!(circle_in(SpPalette::BLUE_8, layout.bell_rect));
        assert!(circle_in(SpPalette::DANGER, live.cloud_sync.unwrap()));
        assert!(circle_in(SpPalette::DESTRUCTIVE_RED, layout.recording_rect.unwrap()));
        assert!(circle_in(SpPalette::HIGH_EMPHASIS, live.party.unwrap()));
        assert!(out.shapes.iter().any(|s| matches!(&s.shape, egui::Shape::Rect(r)
            if r.rect == layout.avatar_rect && r.fill == SpPalette::GREYNEUTRAL_7)));
    }

    #[test]
    fn w52_passive_connection_reason_uses_only_its_painted_pill() {
        let reason = SteamConnectionStatus::NetworkUnreachable;
        assert!(!reason.settings_link(true));
        for (scale, width) in [(1.42, 1353.5), (1.5, 440.0)] {
            let ctx = egui::Context::default();
            let mut textures = crate::test_textures::FrameTextures::default();
            ui::install_fonts(&ctx);
            let screen = Rect::from_min_size(Pos2::ZERO, vec2(width, 761.5));
            let mut out = ctx.run_ui(
                egui::RawInput { screen_rect: Some(screen), ..Default::default() },
                |ui| {
                    let group = SteamHeaderGroup::for_route(&Page::Tab(Tab::Home));
                    let layout = re5_header_layout_with_activity(
                        screen, scale, Re5Left::Icon,
                        Re5Indicators { download: true, bluetooth: true, battery: true,
                            avatar: true, ..Default::default() },
                        false, header_reason_width(ui.ctx(), group, reason.notice(), scale),
                        Re5Activity { cloud_sync: true, ..Default::default() },
                    );
                    let label = reason.label();
                    let rect = paint_steam_connection_reason(ui.painter(), &layout, label)
                        .expect("painted current network reason");
                    assert!(expose_passive_connection_reason(ui, rect, Some(rect), label).is_none());
                    let response = expose_passive_connection_reason(ui, rect, None, label)
                        .expect("visible passive reason has full-text disclosure");
                    assert_eq!(response.rect, rect);
                    assert_eq!(response.sense, Sense::hover());
                    assert!(!response.clicked());
                    let cells = layout.live.unwrap();
                    for neighbor in [layout.download_rect, layout.bt_rect, Some(layout.wifi_rect),
                        layout.battery_rect, cells.cloud_sync].into_iter().flatten() {
                        assert!(!response.rect.intersect(neighbor).is_positive());
                    }
                    let clipped = ui.painter().with_clip_rect(Rect::NOTHING);
                    assert!(paint_steam_connection_reason(&clipped, &layout, label).is_none());
                },
            );
            textures.finish(&mut out);
        }
    }

    #[test]
    fn w29_short_and_long_reason_paint_only_inside_reserved_current_cell() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        ui::install_fonts(&ctx);
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1353.5, 761.5));
        let flags = Re5Indicators { controller:true, download:true, settings:true, support:true,
            bell:true, chat:true, recording:true, party:true, bluetooth:true, battery:true, avatar:true };
        for label in ["Steam offline", "A very long localized offline reason for the synthetic layout that must be ellipsized not discarded"] {
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                let layout = re5_header_layout_with_reason(screen, 1.42, Re5Left::Icon, flags, true, Some(280.0));
                paint_steam_connection(ui.painter(), &layout, label);
            });
            textures.finish(&mut out);
            let layout = re5_header_layout_with_reason(screen, 1.42, Re5Left::Icon, flags, true, Some(280.0));
            let current = layout.live.unwrap().reason.unwrap();
            let shapes = collect_shapes(&out.shapes);
            assert!(shapes.iter().any(|s| matches!(s, egui::Shape::Rect(r)
                if r.fill == Color32::from_rgb(65,54,34) && current.contains_rect(r.rect))));
            assert!(out.shapes.iter().any(|shape| matches!(&shape.shape, egui::Shape::Text(t)
                if current.contains_rect(shape.clip_rect) && !t.galley.job.text.is_empty())));
        }
    }

    #[test]
    fn w29_shifted_search_has_one_field_one_hit_and_caret_in_current_rect() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        ui::install_fonts(&ctx);
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0));
        let mut layout = re5_header_layout(screen, 1.42, Re5Left::Expanded, Re5Indicators::default());
        let original = layout.search_rect;
        layout.search_rect = original.translate(vec2(0.0, 450.0));
        let shifted = layout.search_rect;
        let mut appearance = appearance_for_header_group(SteamHeaderGroup::for_route(&Page::Search),
            &Page::Search, false);
        appearance.search_has_query = true;
        appearance.search_caret = 4;
        appearance.search_show_caret = true;
        let mut state = sample_top_state();
        state.search_focused = true;
        state.search_placeholder = "fixture";
        let mut focus = super::super::super::focus::Focus::default();
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            let target = visible_header_target(shifted, screen, ui.clip_rect()).unwrap();
            assert_eq!(target, shifted);
            focus.begin(ui, None, false);
            let hit = top_search_hit(&mut focus, ui, target, ui.clip_rect());
            assert_eq!(hit.response.unwrap().rect, shifted);
            paint_top_bar_with_home_marks(ui.painter(), &layout, &state, appearance, None);
        });
        textures.finish(&mut out);
        let shapes = collect_shapes(&out.shapes);
        assert_eq!(shapes.iter().filter(|s| matches!(s, egui::Shape::Rect(r)
            if r.rect == shifted && r.fill == SpPalette::GREYNEUTRAL_12)).count(), 1);
        assert!(!shapes.iter().any(|s| matches!(s, egui::Shape::Rect(r)
            if r.rect == original && r.fill == SpPalette::GREYNEUTRAL_12)));
        assert!(shapes.iter().any(|s| matches!(s, egui::Shape::LineSegment { points, stroke }
            if shifted.contains(points[0]) && shifted.contains(points[1])
                && (points[0].x - points[1].x).abs() < 0.01 && stroke.color == SpPalette::FOCUS_INK)));
        // Closing the keyboard uses the unmodified native layout again.
        assert_eq!(re5_header_layout(screen, 1.42, Re5Left::Expanded, Re5Indicators::default()).search_rect, original);
    }

    #[test]
    fn re3_search_osk_does_not_suppress_header_expanded_search_input() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let mut bp = BigPicture::default();
        bp.stack = vec![Page::Search];
        bp.search_osk_open = true;
        let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
            let group = resolve_header_group(&bp, ui, &Page::Search, false);
            assert_eq!(group, SteamHeaderGroup::ScrollFade { left: SteamHeaderLeftSlot::ExpandedSearch });
        });
        textures.finish(&mut out);
    }

    #[test]
    fn w94_home_footer_paints_translucent_wash_without_live_news_underlay() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0));
        let bar = Rect::from_min_max(pos2(0.0, 1020.0), screen.max);
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            let _ = paint_footer_chrome_for_home(
                ui.painter(), bar, &[], GlyphFamily::SteamDeck, 1.5, false, true, Some(PageChrome::Home),
            );
        });
        textures.finish(&mut out);
        let has_wash = collect_shapes(&out.shapes).iter().any(|s| matches!(s,
            egui::Shape::Mesh(m) if m.vertices.len() == 6
                && m.vertices[1].color.a() == 136 && m.vertices[4].color.a() == 162
        ));
        assert!(has_wash, "Home footer without news underlay must paint SteamOS translucent wash instead of flat #070A0D");
    }

    #[test]
    fn m52b_native_controller_title_and_concurrent_warnings_keep_useful_localized_ink() {
        let ctx = egui::Context::default();
        ui::install_fonts(&ctx);
        let mut textures = crate::test_textures::FrameTextures::default();
        let page = Page::Controller(4_000_052);
        let group = SteamHeaderGroup::for_route(&page);
        let flags = Re5Indicators { controller: true, download: true, settings: true, support: true,
            bell: true, chat: true, recording: true, party: true, bluetooth: true, battery: true, avatar: true };
        assert!(launcher_controller_view_title(&page, group, true, true).is_some());
        for (width, dpr) in [(600.0, 1.42), (720.0, 1.5), (1353.5, 1.0), (1920.0, 1.42)] {
            for scale in [1.0, 1.5] {
                for factor in [1.0, 1.5] {
                    for (title, reason, cloud) in [
                        ("控制器设置", "连接失败，无法恢复 Steam 在线服务", HeaderCloud::Conflict),
                        ("控制器布局和输入设置", "连接失败，无法恢复 Steam 在线服务", HeaderCloud::Conflict),
                        ("Paramètres de configuration avancée de la manette", "Connexion réseau interrompue : réessayer", HeaderCloud::Failed),
                        ("Настройки раскладки контроллера", "Нет подключения к Steam", HeaderCloud::Syncing),
                    ] {
                        let screen = Rect::from_min_size(pos2(9.0, 5.0), vec2(width, 720.0));
                        let mut raw = egui::RawInput { screen_rect: Some(screen), focused: true, ..Default::default() };
                        raw.viewports.entry(egui::ViewportId::ROOT).or_default().native_pixels_per_point = Some(dpr);
                        let mut observed = None;
                        let mut out = ctx.run_ui(raw, |ui| {
                            let p = ui.painter();
                            let height = header_height_with_text(screen, scale, factor);
                            let nominal = re5_header_nominal_unit(scale, height);
                            let unit = nominal * factor;
                            let width_of = |label: &str, font: FontId| primitives::chrome_galley_bounds(
                                &p.layout_no_wrap(label.to_owned(), font, SpPalette::HIGH_EMPHASIS)).width();
                            let measured = scaled_header_reason_width(ui.ctx(), group, Some(reason), scale, nominal, factor, height);
                            let layout = re5_header_layout_with_text(screen, scale, Re5Left::ControllerTitle,
                                flags, true, measured, Re5Activity {
                                    cloud_sync: cloud.is_visible(), recording_save: true,
                                    clock_ink_width: Some(width_of("23:59", w::font_medium(16.0 * unit))),
                                }, Re5TextSizing {
                                    factor,
                                    battery_ink_width: header_battery_reserved_ink(ui.ctx(), true, true, factor, unit),
                                    download_ink_width: (factor > 1.0).then(|| width_of("91%", w::font_bold((SpTypography::BADGE_TINY + 1.5) * unit))),
                                });
                            let live = layout.live.unwrap();
                            let cells = [layout.search_rect, live.reason.unwrap(), live.controller.unwrap(),
                                layout.download_rect.unwrap(), live.cloud_sync.unwrap(), live.settings.unwrap(),
                                live.support.unwrap(), layout.bell_rect, live.chat.unwrap(), live.recording_save.unwrap(),
                                layout.recording_rect.unwrap(), live.party.unwrap(), layout.bt_rect.unwrap(),
                                layout.wifi_rect, layout.battery_rect.unwrap(), layout.clock_rect, live.avatar_hit.unwrap()];
                            assert!(cells.iter().all(|rect| rect.is_positive() && layout.bar_rect.contains_rect(*rect)));
                            assert!(cells.windows(2).all(|pair| pair[0].right() <= pair[1].left()));
                            assert!(header_search_target(&layout, screen, screen).is_none(),
                                "the actual ControllerTitle is display-only, not a ghost search target");
                            let mut state = sample_top_state();
                            state.page_title = Some(title);
                            state.clock_text = "23:59";
                            state.download_summary = Some(HeaderDownload::Task {phase: CapsulePhase::Network,
                                progress: Some((0.91, "91%")) });
                            state.download_focused = false;
                            state.unread_notifications = 4;
                            state.bell_focused = true;
                            state.recording = HeaderRecording::Recording;
                            state.bluetooth = HeaderBluetooth::Connected;
                            state.battery_percent = Some(8);
                            state.battery_charging = false;
                            let _ = paint_top_bar_with_radio_and_full(p, &layout, &state,
                                appearance_for_header_group(group, &page, false), None, HeaderWifi::Disconnected, false);
                            paint_header_battery_mark(p, &layout, HeaderBatteryDisplay {
                                kind: HeaderBatteryKind::Low, percent: Some(8), external: false,
                                critical: true, charge_limit: None, power_source: Some(false),
                            });
                            let ink = paint_header_activity_badges(p, &layout, cloud, true, 0.0, false, false);
                            let pill = paint_steam_connection_reason(p, &layout, reason).unwrap();
                            assert!(live.reason.unwrap().contains_rect(pill));
                            assert_eq!(ink.cloud, live.cloud_sync);
                            assert_eq!(ink.recording_save, live.recording_save);
                            for r in [layout.download_rect.unwrap(), layout.bell_rect, layout.wifi_rect,
                                layout.battery_rect.unwrap(), live.avatar_hit.unwrap()] {
                                assert_eq!(visible_header_target(r, layout.bar_rect, screen), Some(r));
                                assert!(visible_header_target(r, layout.bar_rect, screen.with_min_x(r.center().x)).is_none());
                            }
                            let labels = expose_header_activity(ui, layout.bar_rect, ink, cloud);
                            assert!(labels.iter().all(|resp| resp.as_ref().is_some_and(|resp| !resp.sense.senses_click())));
                            observed = Some(layout);
                        });
                        textures.with_frame(&mut out, |_, output| {
                            let layout = observed.unwrap();
                            let live = layout.live.unwrap();
                            let shapes = |cell: Rect| output.shapes.iter().filter(move |s| cell.contains_rect(s.clip_rect));
                            let text = shapes(layout.search_rect).find_map(|s| match &s.shape {
                                egui::Shape::Text(t) if t.galley.job.text == title => Some(t),
                                _ => None,
                            }).expect("actual native ControllerTitle glyph run");
                            let rendered: String = text.galley.rows.iter().flat_map(|row|
                                row.glyphs.iter().map(|glyph| glyph.chr)).collect();
                            assert!(rendered.chars().any(|c| c != '…' && !c.is_whitespace()),
                                "title only ellipsis at {width}/{scale}/{factor}: {title}");
                            for r in [layout.download_rect.unwrap(), layout.bell_rect, layout.wifi_rect,
                                layout.bt_rect.unwrap(), layout.battery_rect.unwrap(),
                                layout.recording_rect.unwrap(), live.cloud_sync.unwrap(), live.recording_save.unwrap()] {
                                assert!(shapes(r).any(|s| s.shape.visual_bounding_rect().intersect(s.clip_rect).is_positive()),
                                    "real status lost ink in {r:?}");
                            }
                            assert!(shapes(layout.bell_rect).any(|s| matches!(&s.shape, egui::Shape::Rect(r)
                                if r.rect == layout.bell_rect && r.fill == SpPalette::FOCUS_BG)));
                            assert!(shapes(layout.bell_rect).any(|s| matches!(&s.shape, egui::Shape::Circle(c)
                                if c.fill == SpPalette::BLUE_8)));
                            assert!(shapes(layout.recording_rect.unwrap()).any(|s| matches!(&s.shape, egui::Shape::Circle(c)
                                if c.fill == SpPalette::DESTRUCTIVE_RED)));
                            assert!(shapes(layout.wifi_rect).any(|s| matches!(&s.shape, egui::Shape::LineSegment {stroke,..}
                                if stroke.color == SpPalette::DESTRUCTIVE_RED)));
                        });
                    }
                }
            }
        }
    }


    #[test]
    fn m28j_simultaneous_status_microbadges_protect_account_and_bell_across_scales() {
        use HeaderStatusAction as A;
        let ctx = egui::Context::default();
        install_chrome_footer_test_fonts(&ctx);
        let flags = Re5Indicators {
            controller: true, download: true, settings: true, support: true,
            bell: true, chat: true, recording: true, party: true, bluetooth: true,
            battery: true, avatar: true,
        };
        let clock = "11:59:59 PM (UTC+08:00)";
        let reason = SteamConnectionStatus::GoOnlineFailed.label();
        let group = SteamHeaderGroup::for_route(&Page::Tab(Tab::Home));
        for left in [Re5Left::Icon, Re5Left::Expanded] {
            for (width, scale) in [(600.0, 1.5), (720.0, 1.42), (960.0, 1.25), (1353.5, 1.42), (1920.0, 1.5)] {
                let screen = Rect::from_min_size(pos2(9.0, 5.0), vec2(width, 720.0));
                for factor in [1.0_f32, 1.25, 1.5] {
                    let mut observed = None;
                    let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                        let height = header_height_with_text(screen, scale, factor);
                        let nominal = re5_header_nominal_unit(scale, height);
                        let unit = nominal * factor;
                        let width_of = |text: &str, font: FontId| {
                            let g = ui.painter().layout_no_wrap(text.to_owned(), font, SpPalette::HIGH_EMPHASIS);
                            primitives::chrome_galley_bounds(&g).width()
                        };
                        let reason_w = scaled_header_reason_width(
                            ui.ctx(), group, Some(reason), scale, nominal, factor, height,
                        );
                        let layout = re5_header_layout_with_text(
                            screen, scale, left, flags, true, reason_w,
                            Re5Activity {
                                cloud_sync: true,
                                recording_save: true,
                                clock_ink_width: Some(width_of(clock, w::font_medium(16.0 * unit))),
                            },
                            Re5TextSizing {
                                factor,
                                battery_ink_width: header_battery_reserved_ink(ui.ctx(), true, true, factor, unit),
                                download_ink_width: Some(width_of("42%", w::font_bold((SpTypography::BADGE_TINY + 1.5) * unit))),
                            },
                        );
                        let live = layout.live.unwrap();
                        let cells = [
                            Some(layout.search_rect), live.reason, live.controller, layout.download_rect,
                            live.cloud_sync, live.settings, live.support, Some(layout.bell_rect), live.chat,
                            live.recording_save, layout.recording_rect, live.party, layout.bt_rect,
                            Some(layout.wifi_rect), layout.battery_rect, Some(layout.clock_rect), live.avatar_hit,
                        ].map(Option::unwrap);
                        for (i, cell) in cells.iter().enumerate() {
                            assert!(cell.is_positive() && layout.bar_rect.contains_rect(*cell));
                            assert!(cells.iter().skip(i + 1).all(|other| !cell.intersect(*other).is_positive()));
                        }
                        let bell = visible_header_target(layout.bell_rect, layout.bar_rect, screen)
                            .expect("bell entry must stay fully visible");
                        let avatar = visible_header_target(live.avatar_hit.unwrap(), layout.bar_rect, screen)
                            .expect("account entry must stay fully visible");
                        assert!(bell.width() >= (RE5_BELL_ENTRY_MIN * nominal).min(layout.bar_rect.width()) - 0.05,
                            "bell entry squeezed to {} at width={width} scale={scale} factor={factor}", bell.width());
                        assert!((layout.avatar_rect.width() - RE5_AVATAR_SIDE * nominal).abs() < 0.05,
                            "account square squeezed to {} at width={width} scale={scale} factor={factor}", layout.avatar_rect.width());
                        assert!(layout.avatar_rect.left() - layout.clock_rect.right() >= RE5_AVATAR_LEADING_GAP * nominal - 0.05);

                        let mut state = sample_top_state();
                        state.clock_text = clock;
                        state.unread_notifications = 4;
                        state.download_summary = Some(HeaderDownload::Task {
                            phase: CapsulePhase::Network,
                            progress: Some((0.42, "42%")),
                        });
                        state.recording = HeaderRecording::Recording;
                        state.battery_percent = Some(15);
                        state.battery_charging = false;
                        paint_top_bar_with_radio_and_full(ui.painter(), &layout, &state,
                            Some(PageChrome::Home), None, HeaderWifi::Disconnected, false);
                        let low = HeaderBatteryDisplay {
                            kind: HeaderBatteryKind::Low, percent: Some(15), external: false,
                            critical: false, charge_limit: None, power_source: Some(false),
                        };
                        paint_header_battery_mark(ui.painter(), &layout, low);
                        let _ = paint_steam_connection_reason(ui.painter(), &layout, reason).unwrap();
                        observed = Some((layout, bell, avatar));
                    });
                    crate::test_textures::finish_frame(&ctx, &mut out);
                    let (layout, bell, avatar) = observed.unwrap();
                    assert!(out.shapes.iter().any(|s| matches!(&s.shape, egui::Shape::Circle(c)
                        if c.fill == SpPalette::BLUE_8 && bell.contains(c.center))));
                    assert!(out.shapes.iter().any(|s| matches!(&s.shape, egui::Shape::Circle(c)
                        if c.fill == SpPalette::DESTRUCTIVE_RED && layout.recording_rect.unwrap().contains(c.center))));
                    assert!(out.shapes.iter().any(|s| matches!(&s.shape, egui::Shape::LineSegment { points, stroke }
                        if stroke.color == SpPalette::DESTRUCTIVE_RED && points.iter().all(|pt| layout.wifi_rect.contains(*pt)))));
                    assert!(out.shapes.iter().any(|s| matches!(&s.shape, egui::Shape::Rect(r)
                        if r.rect == layout.avatar_rect && r.fill == SpPalette::GREYNEUTRAL_7)));

                    let mut shown = [None; A::ALL.len()];
                    shown[A::Bell as usize] = Some(bell);
                    shown[A::Avatar as usize] = Some(avatar);
                    shown[A::Download as usize] = layout.download_rect;
                    shown[A::Wifi as usize] = Some(layout.wifi_rect);
                    shown[A::Battery as usize] = layout.battery_rect;
                    let id = HeaderStatusIdentity { bell: Some((7, 11)), avatar: Some((7, 11)), ..Default::default() };
                    let mut gate = HeaderStatusGate::default();
                    gate.show_with_identity(1, (1, 7, 11), shown, None, id);
                    gate.show_with_identity(2, (1, 7, 11), shown, Some(bell.center()), id);
                    assert!(gate.accepts(A::Bell, true, Some(bell.center())));
                    assert!(gate.accepts(A::Avatar, false, None));
                    gate.show_with_identity(3, (1, 7, 11), shown, Some(avatar.center()), id);
                    assert!(gate.accepts(A::Avatar, true, Some(avatar.center())));
                }
            }
        }
    }

    #[test]
    fn m29rq_narrow_scaled_left_reserve_yields_to_bell_avatar_and_keeps_search_ink() {
        let flags = Re5Indicators {
            controller: true, download: true, settings: true, support: true,
            bell: true, chat: true, recording: true, party: true, bluetooth: true,
            battery: true, avatar: true,
        };
        for left in [Re5Left::Expanded, Re5Left::Title, Re5Left::Browser] {
            for width in [560.0_f32, 600.0] {
                let screen = Rect::from_min_size(pos2(9.0, 5.0), vec2(width, 720.0));
                for factor in [1.0_f32, 1.25, 1.5] {
                    let scale = 1.5_f32;
                    let height = header_height_with_text(screen, scale, factor);
                    let nominal = re5_header_nominal_unit(scale, height);
                    let layout = re5_header_layout_with_text(
                        screen, scale, left, flags, true, Some(240.0 * nominal * factor),
                        Re5Activity {
                            cloud_sync: true,
                            recording_save: true,
                            clock_ink_width: Some(160.0 * nominal * factor),
                        },
                        Re5TextSizing {
                            factor,
                            battery_ink_width: Some(55.0 * nominal * factor),
                            download_ink_width: Some(45.0 * nominal * factor),
                        },
                    );
                    let live = layout.live.unwrap();
                    let cells = [
                        Some(layout.search_rect), live.reason, live.controller, layout.download_rect,
                        live.cloud_sync, live.settings, live.support, Some(layout.bell_rect), live.chat,
                        live.recording_save, layout.recording_rect, live.party, layout.bt_rect,
                        Some(layout.wifi_rect), layout.battery_rect, Some(layout.clock_rect), live.avatar_hit,
                    ].map(Option::unwrap);
                    for (i, cell) in cells.iter().enumerate() {
                        assert!(cell.is_positive() && layout.bar_rect.contains_rect(*cell));
                        assert!(cells.iter().skip(i + 1).all(|other| !cell.intersect(*other).is_positive()));
                    }
                    let bell = visible_header_target(layout.bell_rect, layout.bar_rect, screen)
                        .expect("bell entry stays visible at narrow scaled width");
                    let _avatar = visible_header_target(live.avatar_hit.unwrap(), layout.bar_rect, screen)
                        .expect("account entry stays visible at narrow scaled width");
                    assert!(bell.width() >= (RE5_BELL_ENTRY_MIN * nominal).min(layout.bar_rect.width()) - 0.05);
                    assert!((layout.avatar_rect.width() - RE5_AVATAR_SIDE * nominal).abs() < 0.05);
                    assert!(layout.avatar_rect.left() - layout.clock_rect.right() >= RE5_AVATAR_LEADING_GAP * nominal - 0.05);
                    assert!(layout.search_rect.width() > 50.0 * layout.status_unit);
                }
            }
        }
        // Extreme 500px widths across scales must keep search ink (> 50 * status_unit)
        // and disjoint positive cells for both dense w36 and w44 activity layouts.
        let narrow = Rect::from_min_size(pos2(13.0, 7.0), vec2(500.0, 720.0));
        for scale in [1.0_f32, 1.25, 1.42, 1.5] {
            for activity in [
                Re5Activity::default(),
                Re5Activity { cloud_sync: true, recording_save: true, clock_ink_width: Some(135.0 * scale) },
            ] {
                for reason in [None, Some(320.0 * scale)] {
                    let layout = re5_header_layout_with_text(
                        narrow, scale, Re5Left::Expanded, flags, true, reason,
                        activity, Re5TextSizing::default(),
                    );
                    let live = layout.live.unwrap();
                    assert!(layout.search_rect.width() > 50.0 * layout.status_unit);
                    let cells: Vec<_> = [
                        Some(layout.search_rect), live.reason, live.controller, layout.download_rect,
                        live.cloud_sync, live.settings, live.support, Some(layout.bell_rect), live.chat,
                        live.recording_save, layout.recording_rect, live.party, layout.bt_rect,
                        Some(layout.wifi_rect), layout.battery_rect, Some(layout.clock_rect), live.avatar_hit,
                    ].into_iter().flatten().collect();
                    assert!(cells.iter().all(|r| r.is_positive() && layout.bar_rect.contains_rect(*r)));
                    assert!(cells.windows(2).all(|r| r[0].right() <= r[1].left()));
                }
            }
        }
    }

    #[test]
    fn m28j_low_battery_measured_mark_and_non_home_passive_disclosures() {
        use HeaderBatteryKind::*;
        let ctx = egui::Context::default();
        install_chrome_footer_test_fonts(&ctx);
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1353.5, 761.5));
        let flags = Re5Indicators {
            download: true, bell: true, recording: true, battery: true, avatar: true, ..Default::default()
        };
        for (kind, percent, external, critical, expected_ink) in [
            (Low, Some(15), false, false, Some(SpPalette::BATTERY_LOW_YELLOW)),
            (Low, Some(22), false, false, Some(SpPalette::BATTERY_LOW_YELLOW)),
            (Low, Some(8), false, true, Some(SpPalette::DESTRUCTIVE_RED)),
            (Charging, Some(80), true, false, None),
            (Full, Some(100), true, false, None),
        ] {
            let mut icon_rect = Rect::NOTHING;
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                let layout = re5_header_layout_with_text(
                    screen, 1.42, Re5Left::Expanded, flags, true, Some(180.0),
                    Re5Activity::default(), Re5TextSizing { factor: 1.5, battery_ink_width: Some(65.0), download_ink_width: None },
                );
                let cell = layout.battery_rect.unwrap();
                let icon = header_battery_icon_cell(&layout, cell, layout.live.unwrap().nominal_unit);
                icon_rect = icon;
                let battery = HeaderBatteryDisplay { kind, percent, external, critical, charge_limit: None, power_source: Some(external) };
                paint_header_battery_mark(ui.painter(), &layout, battery);
                let wifi_label = header_wifi_reading(HeaderWifi::Disconnected);
                assert!(wifi_label.contains(t!("Wi-Fi")) && wifi_label.contains(t!("Disconnected")));
                let wifi_resp = expose_passive_header_status(ui, layout.bar_rect, layout.wifi_rect, "bp-header-wifi-state", &wifi_label)
                    .expect("non-Home Wi-Fi exposes passive status disclosure");
                assert_eq!(wifi_resp.rect, layout.wifi_rect);
                assert_eq!(wifi_resp.sense, Sense::hover());
                let bat_label = header_battery_reading(battery).unwrap();
                let bat_resp = expose_passive_header_status(ui, layout.bar_rect, cell, "bp-header-battery-state", &bat_label)
                    .expect("non-Home Battery exposes passive status disclosure");
                assert_eq!(bat_resp.rect, cell);
                assert_eq!(bat_resp.sense, Sense::hover());
                assert!(!wifi_resp.rect.intersect(bat_resp.rect).is_positive());
            });
            crate::test_textures::finish_frame(&ctx, &mut out);
            let painted_dot = out.shapes.iter().any(|s| s.clip_rect == icon_rect
                && matches!(&s.shape, egui::Shape::Circle(c) if Some(c.fill) == expected_ink));
            assert_eq!(painted_dot, expected_ink.is_some(), "mark mismatch for {kind:?} {percent:?}");
        }
    }


    #[test]
    fn w53_root_clock_uses_glow_submission_evidence_without_stealing_other_wakes() {
        use crate::bigpicture::{frame_pacer::{FramePacerState, RepaintPlan, RepaintReason},
            mark_root_clock_minute};
        use crate::test_textures::FrameTextures;

        #[derive(Clone, Copy, Debug, PartialEq, Eq)]
        enum Scene { Logic, LogicLegacy, LogicWithToast, LogicWithInput, Full, FullLegacy, Unmarked, MultiPass, Child, OldVisit }
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(720.0, 520.0));
        let cell = Rect::from_min_max(pos2(580.0, 0.0), pos2(712.0, 72.0));
        let child = egui::ViewportId::from_hash_of("visible-immediate-clock-fixture-child");
        let key = Id::new(ROOT_PRESENTATION_KEY);
        let ctx = egui::Context::default();
        let other_ctx = egui::Context::default();
        ctx.options_mut(|o| o.max_passes = 2.try_into().unwrap());
        let mut textures = FrameTextures::default();
        let mut pacer = FramePacerState::new();
        for (scene, now, reading, seconds, proof, expected) in [
            (Scene::Logic, 1.0, "12:00", 59, Some(false), RepaintPlan::WaitForEvent),
            (Scene::LogicLegacy, 1.5, "12:00", 58, Some(false), RepaintPlan::WaitForEvent),
            (Scene::LogicWithToast, 2.0, "12:00", 58, Some(false), RepaintPlan::AfterDurationMs(400)),
            (Scene::LogicWithInput, 3.0, "12:00", 57, Some(false), RepaintPlan::ImmediateNextFrame),
            (Scene::Full, 91.0, "12:01", 29, Some(true), RepaintPlan::AfterDurationMs(29_000)),
            (Scene::FullLegacy, 91.5, "12:01", 28, Some(true), RepaintPlan::AfterDurationMs(28_000)),
            (Scene::Unmarked, 92.0, "12:01", 28, None, RepaintPlan::AfterDurationMs(28_000)),
            (Scene::MultiPass, 93.0, "12:01", 27, Some(true), RepaintPlan::AfterDurationMs(27_000)),
            (Scene::Child, 94.0, "12:01", 26, Some(false), RepaintPlan::WaitForEvent),
            (Scene::OldVisit, 95.0, "12:01", 25, Some(true), RepaintPlan::WaitForEvent),
        ] {
            // Match the private optional Glow protocol. The vendor test
            // exercises the actual backend decision + guard lifetime; this
            // one feeds that proof to the real application clock renderer
            // and ROOT pacer, without invoking a native window or clock.
            ctx.data_mut(|data| {
                if let Some(proof) = proof { data.insert_temp(key, proof); }
                else { data.remove::<bool>(key); }
            });
            assert!(root_clock_presentation_eligible(&other_ctx));
            let viewport = if scene == Scene::Child { child } else { egui::ViewportId::ROOT };
            let mut input = egui::RawInput {
                viewport_id: viewport, screen_rect: Some(screen), focused: true,
                time: Some(now), ..Default::default()
            };
            let root_info = input.viewports.entry(egui::ViewportId::ROOT).or_default();
            root_info.native_pixels_per_point = Some(1.0);
            root_info.occluded = None;
            root_info.minimized = None;
            let child_info = input.viewports.entry(child).or_default();
            child_info.parent = Some(egui::ViewportId::ROOT);
            child_info.native_pixels_per_point = Some(1.0);
            child_info.occluded = Some(false);
            child_info.minimized = Some(false);
            let mut plans = Vec::new();
            let mut witnesses = Vec::new();
            let mut out = ctx.run_ui(input, |ui| {
                pacer.begin_frame();
                if scene == Scene::LogicWithToast { pacer.set_toast_remaining_ms(400); }
                if scene == Scene::LogicWithInput { pacer.mark_reason(RepaintReason::UserInput); }
                let p = ui.painter();
                // Deliberately draw the same real glyphs on the logic-only
                // pass. The new gate is submission eligibility, not ink,
                // focus, known minimize/occlusion, or a hidden test UI.
                let ink = if matches!(scene, Scene::LogicLegacy | Scene::FullLegacy) {
                    // Legacy top-bar caller supplies the actual Painter::text
                    // return; use that very path rather than a guessed rect.
                    Some(p.text(cell.center(), Align2::CENTER_CENTER, reading,
                        FontId::proportional(18.0), Color32::WHITE))
                } else {
                    paint_complete_header_text_ink(p, cell, reading,
                        FontId::proportional(18.0), Color32::WHITE, false)
                };
                let visible = painted_clock_visible(p, screen, ink, reading);
                witnesses.push((ink.is_some(), visible,
                    ctx.input(|i| (i.viewport().occluded, i.viewport().minimized))));
                if scene == Scene::MultiPass && plans.is_empty() {
                    ctx.request_discard("synthetic ROOT clock sizing pass");
                }
                mark_root_clock_minute(&mut pacer, &ctx, visible, scene != Scene::OldVisit, seconds);
                plans.push(pacer.plan_repaint((now * 1_000.0) as u64));
            });
            textures.finish(&mut out);
            ctx.data_mut(|data| { data.remove::<bool>(key); });

            if scene == Scene::MultiPass {
                assert_eq!(plans, [RepaintPlan::WaitForEvent, expected],
                    "discarded first pass cannot register a second minute deadline");
            } else {
                assert_eq!(plans, [expected], "{scene:?}");
            }
            let eligible = !matches!(scene, Scene::Logic | Scene::LogicLegacy | Scene::LogicWithToast | Scene::LogicWithInput);
            assert!(witnesses.iter().all(|&(ink, visible, _)| ink && visible == eligible), "{scene:?}");
            if matches!(scene, Scene::Logic | Scene::LogicLegacy | Scene::LogicWithToast | Scene::LogicWithInput) {
                assert!(witnesses.iter().all(|&(_, _, info)| info == (None, None)),
                    "known occlusion/minimize must not explain the negative");
            }
            let shapes = collect_shapes(&out.shapes);
            assert!(shapes.iter().any(|shape| matches!(shape,
                egui::Shape::Text(text) if text.galley.job.text == reading)), "real current clock glyph {scene:?}");
            if matches!(scene, Scene::Full | Scene::FullLegacy) {
                assert!(!shapes.iter().any(|shape| matches!(shape,
                    egui::Shape::Text(text) if text.galley.job.text == "12:00")),
                    "first real present uses a fresh minute, not the former logic paint");
            }
            assert!(root_clock_presentation_eligible(&ctx), "no retained backend marker {scene:?}");
        }
    }

    #[test]
    fn w53_launcher_clock_deadline_follows_painted_header_not_hidden_preview() {
        use crate::bigpicture::{frame_pacer::{FramePacerState, RepaintPlan, RepaintReason},
            mark_root_clock_minute, root_header_paint_enabled};
        use crate::test_textures::FrameTextures;
        #[derive(Clone, Copy, Debug, PartialEq, Eq)]
        enum Scene { Home, Template, Back, ReadOnlyLayout, Blank, Placeholder, Clipped,
            OldVisit, OtherDeadline, Input, Occluded, ZeroOpacity, Legacy, Child, Sizing }
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(720.0, 520.0));
        let cell = Rect::from_min_max(pos2(580.0, 0.0), pos2(712.0, 72.0));
        for (hz, dpi, scale) in [(60, 1.0, 1.0), (120, 1.42, 1.42), (60, 1.0, 1.5)] {
            let ctx = egui::Context::default();
            let mut textures = FrameTextures::default();
            let mut pacer = FramePacerState::new();
            for (scene, now, reading, next_secs, expected) in [
                (Scene::Home, 1.0, "12:00", 59, RepaintPlan::AfterDurationMs(59_000)),
                // Same Controller page hidden-preview witness: allow the old
                // once-queued wake, but no new minute reason on either minute.
                (Scene::Template, 2.0, "12:00", 58, RepaintPlan::WaitForEvent),
                (Scene::Template, 61.0, "12:01", 59, RepaintPlan::WaitForEvent),
                (Scene::Template, 121.0, "12:02", 59, RepaintPlan::WaitForEvent),
                (Scene::Back, 137.0, "12:02", 43, RepaintPlan::AfterDurationMs(43_000)),
                (Scene::ReadOnlyLayout, 138.0, "12:02", 42, RepaintPlan::AfterDurationMs(42_000)),
                (Scene::Blank, 139.0, "", 41, RepaintPlan::WaitForEvent),
                (Scene::Placeholder, 140.0, "--:--", 40, RepaintPlan::WaitForEvent),
                (Scene::Clipped, 141.0, "12:02", 39, RepaintPlan::WaitForEvent),
                (Scene::OldVisit, 142.0, "12:02", 38, RepaintPlan::WaitForEvent),
                (Scene::OtherDeadline, 143.0, "12:02", 37, RepaintPlan::AfterDurationMs(400)),
                (Scene::Input, 144.0, "12:02", 36, RepaintPlan::ImmediateNextFrame),
                (Scene::Occluded, 145.0, "12:02", 35, RepaintPlan::WaitForEvent),
                (Scene::ZeroOpacity, 146.0, "12:02", 34, RepaintPlan::WaitForEvent),
                (Scene::Legacy, 147.0, "12:02", 33, RepaintPlan::AfterDurationMs(33_000)),
                (Scene::Sizing, 148.0, "12:02", 32, RepaintPlan::WaitForEvent),
                (Scene::Child, 149.0, "12:02", 31, RepaintPlan::WaitForEvent),
            ] {
                let viewport = if scene == Scene::Child { egui::ViewportId::from_hash_of("synthetic-clock-child") }
                    else { egui::ViewportId::ROOT };
                let mut raw = egui::RawInput { viewport_id: viewport, screen_rect: Some(screen),
                    focused: true, time: Some(now), ..Default::default() };
                let info = raw.viewports.entry(viewport).or_default();
                info.native_pixels_per_point = Some(dpi);
                info.occluded = Some(scene == Scene::Occluded);
                let mut plans = Vec::new();
                let mut visible = false;
                let mut readonly_disabled = false;
                let mut pass = 0;
                let mut output = ctx.run_ui(raw, |ui| {
                    pacer.begin_frame();
                    if scene == Scene::OtherDeadline { pacer.set_toast_remaining_ms(400); }
                    if scene == Scene::Input { pacer.mark_reason(RepaintReason::UserInput); }
                    // Production consumes the actual header draw witness. Here
                    // the synthetic template/view lifetimes drive the same
                    // ROOT gate, without opening a user layout or host session.
                    let template = matches!(scene, Scene::Template | Scene::OtherDeadline | Scene::Input)
                        || scene == Scene::Sizing && pass > 0;
                    let layout = scene == Scene::ReadOnlyLayout;
                    let draw_header = root_header_paint_enabled(0.0, layout, layout,
                        template || layout, template || layout);
                    if layout {
                        ui.disable();
                        ui.set_opacity(1.0);
                        readonly_disabled = !ui.is_enabled();
                    }
                    if scene == Scene::Clipped {
                        ui.set_clip_rect(Rect::from_min_max(pos2(0.0, 100.0), screen.max));
                    }
                    if scene == Scene::ZeroOpacity { ui.set_opacity(0.0); }
                    let p = ui.painter();
                    visible = if draw_header {
                        // Real native complete ink painter, and the existing
                        // legacy actual text return. Neither requires a hit.
                        let ink = if scene == Scene::Legacy {
                            Some(p.text(cell.center(), Align2::CENTER_CENTER, reading,
                                FontId::proportional(16.0 * scale), Color32::WHITE))
                        } else {
                            paint_complete_header_text_ink(p, cell, reading,
                                FontId::proportional(16.0 * scale), Color32::WHITE, false)
                        };
                        painted_clock_visible(p, screen, ink, reading)
                    } else { false };
                    if scene == Scene::Sizing && pass == 0 { ctx.request_discard("synthetic clock sizing pass"); }
                    mark_root_clock_minute(&mut pacer, &ctx, visible,
                        scene != Scene::OldVisit, next_secs);
                    let plan = pacer.plan_repaint((now * 1_000.0) as u64);
                    plans.push(plan);
                    pass += 1;
                });
                textures.finish(&mut output);
                assert_eq!(plans, vec![expected; pass], "hz={hz} scale={scale} scene={scene:?}");
                if scene == Scene::Sizing { assert_eq!(pass, 2, "retained pass actually exercised"); }
                if scene == Scene::ReadOnlyLayout { assert!(readonly_disabled && visible); }
                let texts = collect_shapes(&output.shapes);
                let ink = texts.iter().any(|shape| matches!(shape,
                    egui::Shape::Text(t) if t.galley.job.text == reading));
                if matches!(scene, Scene::Home | Scene::Back | Scene::ReadOnlyLayout | Scene::Legacy) {
                    assert!(visible && ink, "current fake minute was actually painted");
                }
                if matches!(scene, Scene::Template | Scene::Blank | Scene::Clipped | Scene::Sizing) {
                    assert!(!visible && !ink, "hidden/cropped/no reading never renews minute");
                }
            }
        }
    }


    #[test]
    fn w53_root_clock_actual_template_and_readonly_lifetime() {
        use crate::bigpicture::{frame_pacer::{FramePacerState, RepaintPlan},
            mark_root_clock_minute, root_header_paint_enabled, steam_skin_switch::ActiveSkin,
            screens::{controller_templates_preview as templates, controller_view as layout}};
        use crate::test_textures::FrameTextures;
        #[derive(Clone, Copy, Debug, PartialEq, Eq)]
        enum Stage { Home, OpenPreview, Preview, BackToList, BackToOverview, FirstClock, OpenLayout, Layout }
        let ctx = egui::Context::default();
        ctx.options_mut(|o| o.max_passes = 1.try_into().unwrap());
        let mut textures = FrameTextures::default();
        let mut bp = BigPicture::default();
        bp.active = true;
        bp.tab = Tab::Home;
        bp.skin.set_skin(ActiveSkin::SteamGameMode);
        let mut pacer = FramePacerState::new();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 720.0));
        let cell = Rect::from_min_max(pos2(1120.0, 0.0), pos2(1250.0, 55.0));
        let mut last_visit = 0;
        for (stage, now, reading, seconds, expected) in [
            (Stage::Home, 1.0, "12:00", 59, RepaintPlan::AfterDurationMs(59_000)),
            (Stage::OpenPreview, 2.0, "12:00", 58, RepaintPlan::WaitForEvent),
            (Stage::Preview, 61.0, "12:01", 59, RepaintPlan::WaitForEvent),
            (Stage::Preview, 121.0, "12:02", 59, RepaintPlan::WaitForEvent),
            (Stage::BackToList, 122.0, "12:02", 58, RepaintPlan::WaitForEvent),
            (Stage::BackToOverview, 123.0, "12:02", 57, RepaintPlan::WaitForEvent),
            (Stage::FirstClock, 124.0, "12:02", 56, RepaintPlan::AfterDurationMs(56_000)),
            (Stage::OpenLayout, 125.0, "12:02", 55, RepaintPlan::WaitForEvent),
            (Stage::Layout, 126.0, "12:02", 54, RepaintPlan::AfterDurationMs(54_000)),
        ] {
            let mut seeded = true;
            let mut template_open = false;
            let mut view_open = false;
            let mut readonly_disabled = false;
            let mut visit = 0;
            let mut plans = Vec::new();
            let mut out = ctx.run_ui(egui::RawInput {
                screen_rect: Some(screen), focused: true, time: Some(now), ..Default::default()
            }, |ui| {
                // Match the ROOT's capture -> pre-body chrome ownership ->
                // body open -> live ownership order, using the actual Back
                // capture and synthetic read-only state, not the host app.
                if stage == Stage::OpenPreview && bp.page() != Page::Controller(42) {
                    bp.open(Page::Controller(42), now);
                }
                let back = matches!(stage, Stage::BackToList | Stage::BackToOverview);
                let mut presses = if back { vec![(Press::B, false)] } else { Vec::new() };
                let view_layout_frame = layout::capture(&mut bp, &ctx, &mut presses, true)
                    || templates::capture(&mut bp, &ctx, &mut presses, true);
                if back { seeded = view_layout_frame && presses.is_empty(); }
                let controller_frame = bp.controller_view_chrome_frame(&ctx);
                match stage {
                    Stage::OpenPreview if !templates::is_open(&bp) => {
                        bp.focus.moved = false;
                        seeded = templates::seed_clock_preview_for_test(&mut bp, ui, 42);
                    }
                    Stage::OpenLayout if !layout::is_open(&bp) => {
                        seeded = layout::seed_clock_readonly_view_for_test(&mut bp, &ctx, 42);
                    }
                    _ => {}
                }
                template_open = templates::is_open(&bp);
                view_open = layout::is_open(&bp);
                visit = bp.page_focus_epoch;
                let painted_page = bp.page();
                let controller_bars = controller_frame && bp.controller_view_chrome_active();
                let draw_header = root_header_paint_enabled(0.0, controller_frame, controller_bars,
                    view_layout_frame, template_open || view_open);
                pacer.begin_frame();
                let painted = if draw_header {
                    // The same read-only ROOT input fence, no fake accessibility
                    // proof. Feed its true current clock ink into the pacer.
                    crate::bigpicture::configure_launcher_top_bar_input(ui, controller_bars, false, || false);
                    readonly_disabled = controller_bars && !ui.is_enabled();
                    let p = ui.painter();
                    let ink = paint_complete_header_text_ink(p, cell, reading,
                        FontId::proportional(18.0), Color32::WHITE, false);
                    painted_clock_visible(p, screen, ink, reading)
                } else { false };
                mark_root_clock_minute(&mut pacer, &ctx, painted,
                    bp.page_focus_frame_current(&painted_page, visit), seconds);
                plans.push(pacer.plan_repaint((now * 1_000.0) as u64));
            });
            textures.finish(&mut out);
            assert!(seeded, "actual synthetic seed/Back: {stage:?}");
            assert_eq!(plans, vec![expected; plans.len()], "{stage:?}");
            let clock = collect_shapes(&out.shapes).into_iter().any(|s|
                matches!(s, egui::Shape::Text(t) if t.galley.job.text == reading));
            assert_eq!(clock, matches!(expected, RepaintPlan::AfterDurationMs(_)));
            if stage == Stage::OpenPreview { last_visit = visit; }
            if stage == Stage::Home { assert_eq!(bp.page(), Page::Tab(Tab::Home)); } else { assert_eq!(bp.page(), Page::Controller(42)); }
            if matches!(stage, Stage::OpenPreview | Stage::Preview | Stage::BackToList) {
                assert!(template_open && !view_open);
            }
            if matches!(stage, Stage::BackToOverview | Stage::FirstClock) { assert!(!template_open && !view_open); }
            if matches!(stage, Stage::OpenLayout | Stage::Layout) {
                assert!(!template_open && view_open);
                assert_eq!(readonly_disabled, stage == Stage::Layout);
            }
            if !matches!(stage, Stage::Home | Stage::OpenPreview) { assert_eq!(visit, last_visit); }
        }
    }

    #[test]
    fn m29yg_clock_hour_cycle_preserves_preference_across_high_contrast() {
        use crate::bigpicture::{
            menu::Menu,
            steam_skin_switch::ActiveSkin,
            system::accessibility::AccessibilityConfig,
        };

        const CHILD: &str = "AURORA_M29YG_CLOCK_TOP_FIXTURE";
        const DONE: &str = "m29yg-clock-top-fixture-finished";
        if std::env::var_os(CHILD).is_none() {
            let thread = std::thread::current();
            let exact = thread.name().expect("named Rust test");
            let out = std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact", exact, "--nocapture", "--skip", "--demo",
                    "--skip", "--no-local", "--skip", "--no-auto-login",
                ])
                .env(CHILD, "1")
                .env("RUST_MIN_STACK", "8388608")
                .output()
                .expect("launch offline top-bar clock contrast fixture");
            let stdout = String::from_utf8_lossy(&out.stdout);
            assert!(
                out.status.success() && stdout.contains(DONE),
                "{stdout}\n{}",
                String::from_utf8_lossy(&out.stderr)
            );
            return;
        }

        struct HighContrastGuard<'a> {
            bp: &'a mut BigPicture,
            previous: AccessibilityConfig,
        }
        impl<'a> HighContrastGuard<'a> {
            fn enter(bp: &'a mut BigPicture, high_contrast: bool) -> Self {
                let previous = bp.settings.ensure_accessibility_loaded().clone();
                let mut next = previous.clone();
                next.high_contrast = high_contrast;
                bp.settings.set_accessibility_for_test(next);
                Self { bp, previous }
            }
        }
        impl Drop for HighContrastGuard<'_> {
            fn drop(&mut self) {
                self.bp.settings.set_accessibility_for_test(self.previous.clone());
            }
        }

        let _profile = client::store::begin_demo_preview(std::env::args_os())
            .unwrap()
            .expect("private preview profile");
        store::disable_for_preview().unwrap();

        let ctx = egui::Context::default();
        install_chrome_footer_test_fonts(&ctx);
        let cc = eframe::CreationContext::_new_kittest(ctx.clone());
        let mut app = crate::app::SteamApp::new(&cc, None);
        assert!(app.demo);

        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1353.5, 761.5));
        let view = Rect::from_min_max(pos2(0.0, 57.0), pos2(1353.5, 704.0));
        let mut now = 1.0;

        // Follow-system 12-hour projection matching `steam_launcher_clock_text`
        // for `use_24h = false, zone = 0`: formats valid `HH:MM` and returns
        // `None` for stale `--:--` without consulting host localtime.
        let project_12h_follow_system = |hm: &str| -> Option<String> {
            let (h, m) = hm.split_once(':')?;
            let hour: u8 = h.parse().ok()?;
            let minute: u8 = m.parse().ok()?;
            if hour > 23 || minute > 59 {
                return None;
            }
            let suffix = if hour < 12 { t!("AM") } else { t!("PM") };
            Some(format!("{}:{minute:02} {suffix}", (hour + 11) % 12 + 1))
        };

        let mut render_top_bar = |bp: &mut BigPicture, scale: f32, expect_projection_calls: usize| {
            now += 1.0 / 60.0;
            let mut calls = 0usize;
            let mut standard_scale_present = false;
            let mut out = ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(screen),
                    focused: true,
                    time: Some(now),
                    ..Default::default()
                },
                |ui| {
                    let hc = chrome_high_contrast(bp);
                    standard_scale_present = standard_launcher_chrome_scale(
                        bp, ui, screen, scale, bp.is_steam_skin(), hc,
                    )
                    .is_some();
                    let mut actions = Vec::new();
                    let mut f = Frame {
                        app: &mut app,
                        actions: &mut actions,
                        t: ui::Theme::default(),
                        s: scale,
                        view,
                        pad: 24.0,
                        now,
                        x: false,
                        y: false,
                        lt: false,
                        rt: false,
                        lb: false,
                        rb: false,
                        start: false,
                        stick_scroll: 0.0,
                    };
                    draw_top_bar_with_clock(bp, ui, &mut f, screen, |_settings, system_hm| {
                        calls += 1;
                        project_12h_follow_system(system_hm)
                    });
                },
            );
            crate::test_textures::finish_frame(&ctx, &mut out);
            assert_eq!(
                calls, expect_projection_calls,
                "clock projection must be sampled once per launcher frame"
            );
            let texts: Vec<String> = collect_shapes(&out.shapes)
                .into_iter()
                .filter_map(|shape| match shape {
                    egui::Shape::Text(t) => Some(t.galley.job.text.clone()),
                    _ => None,
                })
                .collect();
            let has_opaque_black_band = collect_shapes(&out.shapes).into_iter().any(|shape| {
                matches!(
                    shape,
                    egui::Shape::Rect(r)
                        if r.fill == SpPalette::FOOTER_QAM_BG
                            && r.rect.width() >= screen.width() - 1.0
                            && r.rect.height() >= 30.0
                )
            });
            (texts, has_opaque_black_band, standard_scale_present)
        };

        for lang in [i18n::Lang::English, i18n::Lang::SimplifiedChinese] {
            crate::builtin::with_language(lang, || {
                let expected_12h = format!("1:07 {}", t!("PM"));
                assert_ne!(expected_12h, "13:07");

                for scale in [1.0, 1.25] {
                    // Bidirectional high-contrast RAII restoration:
                    // (false -> true -> false) and (true -> false -> true).
                    for (initial_hc, toggled_hc) in [(false, true), (true, false)] {
                        let mut bp = BigPicture::default();
                        bp.skin.set_skin(ActiveSkin::SteamGameMode);
                        bp.menu = Some(Menu::new(0.0));
                        bp.sys_status.clock = "13:07".into();

                        let mut base_acc = bp.settings.ensure_accessibility_loaded().clone();
                        base_acc.high_contrast = initial_hc;
                        bp.settings.set_accessibility_for_test(base_acc);
                        assert_eq!(chrome_high_contrast(&mut bp), initial_hc);

                        let (before_texts, before_opaque, before_std) =
                            render_top_bar(&mut bp, scale, 1);
                        assert_eq!(
                            before_texts.iter().filter(|text| *text == &expected_12h).count(),
                            1,
                            "initial hc={initial_hc} lang={lang:?} scale={scale} must paint 12h projection once"
                        );
                        assert!(
                            !before_texts.iter().any(|text| text == "13:07"),
                            "initial hc={initial_hc} must not fall back to raw 24h sys_status.clock"
                        );
                        assert_eq!(before_opaque, initial_hc);
                        assert_eq!(before_std, !initial_hc);

                        {
                            let mut guard = HighContrastGuard::enter(&mut bp, toggled_hc);
                            assert_eq!(chrome_high_contrast(guard.bp), toggled_hc);

                            let (toggled_texts, toggled_opaque, toggled_std) =
                                render_top_bar(guard.bp, scale, 1);
                            assert_eq!(
                                toggled_texts.iter().filter(|text| *text == &expected_12h).count(),
                                1,
                                "toggled hc={toggled_hc} lang={lang:?} scale={scale} must keep 12h projection"
                            );
                            assert!(
                                !toggled_texts.iter().any(|text| text == "13:07"),
                                "toggled hc={toggled_hc} must not jump from 12h projection to raw 13:07"
                            );
                            assert_eq!(toggled_opaque, toggled_hc);
                            assert_eq!(toggled_std, !toggled_hc);

                            // Stale readback remains `--:--` in both contrast modes (no localtime fallback).
                            guard.bp.sys_status.clock = "--:--".into();
                            let (stale_texts, stale_opaque, _) =
                                render_top_bar(guard.bp, scale, 1);
                            assert_eq!(
                                stale_texts.iter().filter(|text| text.as_str() == "--:--").count(),
                                1,
                                "stale clock must remain --:-- under hc={toggled_hc}"
                            );
                            assert!(
                                !stale_texts.iter().any(|text| text.contains(t!("AM")) || text.contains(t!("PM"))),
                                "stale clock must not fabricate AM/PM localtime fallback"
                            );
                            assert_eq!(stale_opaque, toggled_hc);
                            guard.bp.sys_status.clock = "13:07".into();
                        }

                        // RAII guard restored exact prior accessibility state.
                        assert_eq!(chrome_high_contrast(&mut bp), initial_hc);
                        let (restored_texts, restored_opaque, restored_std) =
                            render_top_bar(&mut bp, scale, 1);
                        assert_eq!(
                            restored_texts.iter().filter(|text| *text == &expected_12h).count(),
                            1,
                            "restored hc={initial_hc} must keep 12h projection"
                        );
                        assert_eq!(restored_opaque, initial_hc);
                        assert_eq!(restored_std, !initial_hc);

                        // In-game chrome retains raw system clock without invoking launcher projection.
                        let mut ingame = BigPicture::game_drawer();
                        ingame.skin.set_skin(ActiveSkin::SteamGameMode);
                        ingame.menu = Some(Menu::new(0.0));
                        ingame.sys_status.clock = "13:07".into();
                        assert!(ingame.in_game());
                        let (ingame_texts, _, _) = render_top_bar(&mut ingame, scale, 0);
                        assert_eq!(
                            ingame_texts.iter().filter(|text| text.as_str() == "13:07").count(),
                            1,
                            "in-game top bar keeps raw sys_status.clock"
                        );
                    }
                }
            });
        }

        // Exercise the public `draw_top_bar` wrapper directly under high contrast
        // for both live and stale readbacks without host writes.
        let mut bp = BigPicture::default();
        bp.skin.set_skin(ActiveSkin::SteamGameMode);
        bp.menu = Some(Menu::new(0.0));
        for clock in ["13:07", "--:--"] {
            bp.sys_status.clock = clock.into();
            let mut guard = HighContrastGuard::enter(&mut bp, true);
            now += 1.0 / 60.0;
            let mut out = ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(screen),
                    focused: true,
                    time: Some(now),
                    ..Default::default()
                },
                |ui| {
                    let mut actions = Vec::new();
                    let mut f = Frame {
                        app: &mut app,
                        actions: &mut actions,
                        t: ui::Theme::default(),
                        s: 1.25,
                        view,
                        pad: 24.0,
                        now,
                        x: false,
                        y: false,
                        lt: false,
                        rt: false,
                        lb: false,
                        rb: false,
                        start: false,
                        stick_scroll: 0.0,
                    };
                    draw_top_bar(guard.bp, ui, &mut f, screen);
                },
            );
            crate::test_textures::finish_frame(&ctx, &mut out);
            assert!(collect_shapes(&out.shapes).into_iter().any(|shape| {
                matches!(shape, egui::Shape::Text(t) if t.galley.job.text == clock)
            }));
        }

        public_clock_reader_frames(&ctx, &mut app, now);
        println!("{DONE}");
    }

    /// The existing offline preview fixture also exercises the real top-bar
    /// reader route. No applied time/power settings or host clock reads.
    fn public_clock_reader_frames(ctx: &egui::Context, app: &mut crate::app::SteamApp, mut now: f64) {
        use crate::bigpicture::{
            steam_skin_switch::ActiveSkin, system::display_ergonomics::ViewScalePreference as V,
        };
        use egui::accesskit::Action;

        ctx.enable_accesskit();
        let clock_id = Id::unique(HEADER_CLOCK_READER);
        let node_id = clock_id.accesskit_id();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(720.0, 520.0));
        let view = Rect::from_min_max(pos2(0.0, 70.0), pos2(720.0, 462.0));

        for lang in [i18n::Lang::English, i18n::Lang::SimplifiedChinese] {
            crate::builtin::with_language(lang, || {
                let first = format!("11:59:59 {} (UTC+08:00)", t!("PM"));
                let fresh = format!("12:00:00 {} (UTC+08:00)", t!("AM"));
                for (dpi, scale, mode, text_pct) in [
                    (1.0, 1.0, V::Manual(1.0), 100),
                    (1.42, 1.42, V::Auto { restore: 1.0 }, 100),
                    (1.0, 1.5, V::Manual(1.5), 150),
                ] {
                    let mut bp = BigPicture::default();
                    bp.skin.set_skin(ActiveSkin::SteamGameMode);
                    bp.sys_status.battery_percent = Some(8);
                    let mut access = bp.settings.ensure_accessibility_loaded().clone();
                    access.ui_text_scale_pct = text_pct;
                    access.ui_view_scale = Some(mode);
                    bp.settings.set_accessibility_for_test(access);

                    // Home -> unavailable -> absent -> overlay -> clipped -> another
                    // normal top bar -> back to Home, on the same persistent Context.
                    for (raw_clock, project, expected, covered, clipped, settings) in [
                        ("23:59", Some(first.as_str()), Some(first.as_str()), false, false, false),
                        ("--:--", None, None, false, false, false),
                        ("", None, None, false, false, false),
                        ("00:00", Some(fresh.as_str()), None, true, false, false),
                        ("00:00", Some(fresh.as_str()), None, false, true, false),
                        ("00:00", Some(fresh.as_str()), Some(fresh.as_str()), false, false, true),
                        ("23:59", Some(first.as_str()), Some(first.as_str()), false, false, false),
                    ] {
                        now += 1.0 / 60.0;
                        bp.sys_status.clock = raw_clock.into();
                        bp.guide_chord_sheet = covered;
                        bp.stack.clear();
                        if settings {
                            bp.stack.push(Page::Settings);
                        }
                        let mut input = egui::RawInput {
                            screen_rect: Some(screen),
                            focused: true,
                            time: Some(now),
                            ..Default::default()
                        };
                        input.viewports.get_mut(&egui::ViewportId::ROOT).unwrap().native_pixels_per_point = Some(dpi);
                        let mut painted_clock = false;
                        let mut out = ctx.run_ui(input, |ui| {
                            publish_root_launcher_geometry_with_text(
                                ui.ctx(), screen, Some(mode), scale, f32::from(text_pct) / 100.0,
                            );
                            if clipped {
                                ui.set_clip_rect(ui.clip_rect().intersect(Rect::from_min_max(
                                    pos2(0.0, screen.center().y), screen.max,
                                )));
                            }
                            let mut actions = Vec::new();
                            let mut f = Frame {
                                app: &mut *app, actions: &mut actions, t: ui::Theme::default(),
                                s: scale, view, pad: 24.0, now, x: false, y: false,
                                lt: false, rt: false, lb: false, rb: false, start: false,
                                stick_scroll: 0.0,
                            };
                            painted_clock = draw_top_bar_with_clock(&mut bp, ui, &mut f, screen, |_, _| {
                                project.map(str::to_owned)
                            });
                        });
                        crate::test_textures::finish_frame(ctx, &mut out);
                        let displayed = project.unwrap_or(raw_clock);
                        let clock_ink = out.shapes.iter().any(|shape| match &shape.shape {
                            egui::Shape::Text(t) if t.galley.job.text == displayed => {
                                let clip = primitives::chrome_galley_bounds(&t.galley)
                                    .translate(t.pos.to_vec2()).intersect(shape.clip_rect).intersect(screen);
                                clip.width() >= dpi.recip() && clip.height() >= dpi.recip()
                            }
                            _ => false,
                        });
                        assert_eq!(painted_clock,
                            !displayed.trim().is_empty() && displayed != "--:--" && clock_ink,
                            "actual native clock paint is independent of reader label permission");

                        let tree = out.platform_output.accesskit_update.as_ref().expect("current AccessKit tree");
                        let nodes: Vec<_> = tree.nodes.iter().filter(|(id, _)| *id == node_id).collect();
                        assert_eq!(nodes.len(), usize::from(expected.is_some()),
                            "same-frame clock a11y presence; {lang:?}, dpi {dpi}, scale {scale}, raw {raw_clock}");
                        assert_ne!(tree.focus, node_id);
                        assert_ne!(bp.focus.current, Some(clock_id));
                        if let Some(reading) = expected {
                            let node = &nodes[0].1;
                            assert_eq!(node.role(), egui::Role::Label);
                            assert_eq!(node.value(), Some(reading));
                            assert!(!node.supports_action(Action::Click));
                            assert!(!node.supports_action(Action::Focus));
                            assert_eq!(tree.nodes.iter().filter(|(_, n)| n.value() == Some(reading)).count(), 1);
                            let ink: Vec<_> = out.shapes.iter().filter_map(|shape| match &shape.shape {
                                egui::Shape::Text(t) if t.galley.job.text == reading => Some((
                                    primitives::chrome_galley_bounds(&t.galley).translate(t.pos.to_vec2()),
                                    shape.clip_rect,
                                )),
                                _ => None,
                            }).collect();
                            assert_eq!(ink.len(), 1, "reader must match a complete current paint");
                            assert!(ink[0].1.expand(0.01).contains_rect(ink[0].0));
                            let bounds = node.bounds().expect("label uses current clock ink bounds");
                            assert!((bounds.x0 - f64::from(ink[0].0.left())).abs() < 0.01);
                            assert!((bounds.x1 - f64::from(ink[0].0.right())).abs() < 0.01);
                        } else if clipped {
                            assert!(!collect_shapes(&out.shapes).into_iter().any(|shape| {
                                matches!(shape, egui::Shape::Text(t) if t.galley.job.text == fresh)
                            }), "fully clipped header cannot produce a clock receipt");
                        }
                    }
                }
            });
        }
    }
}

#[cfg(test)]
#[test]
fn w11_top_bar_hidden_and_partial_targets_never_register() {
    let bar = Rect::from_min_size(pos2(4.0, 16.0), vec2(340.0, 44.0));
    let cell = Rect::from_min_size(pos2(22.0, 16.0), vec2(32.0, 44.0));
    let clip = Rect::from_min_max(pos2(25.0, 16.0), bar.max);
    assert_eq!(visible_header_target(cell, bar, bar), Some(cell));
    assert_eq!(visible_header_target(cell, bar, clip), None);
    assert_eq!(visible_header_target(Rect::NOTHING, bar, bar), None);
}

#[cfg(test)]
mod w14_shell_footer_tests {
    use super::*;
    #[test]
    fn w14_footer_scope_retires_same_route_and_subfocus() {
        let ctx = egui::Context::default();
        let mut bp=BigPicture::default();
        let a=footer_action_scope(&bp, &ctx);
        bp.page_focus_epoch=bp.page_focus_epoch.wrapping_add(1);
        let b=footer_action_scope(&bp, &ctx);
        assert_ne!(a,b);
        bp.focus.current=Some(Id::unique("new-field"));
        assert_ne!(b,footer_action_scope(&bp, &ctx));
    }
    #[test]
    fn w14_same_label_release_after_visit_change_is_not_dispatched() {
        let ctx=egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let mut bp=BigPicture::default();
        bp.skin.set_skin(super::super::super::steam_skin_switch::ActiveSkin::SteamGameMode);
        let screen=Rect::from_min_size(pos2(0.0,0.0),vec2(1280.0,720.0));
        let hints=[(Press::A,t!("Select").to_owned())];
        let mut run=|bp:&mut BigPicture,events|{
            let mut out=ctx.run_ui(egui::RawInput{focused:true,screen_rect:Some(screen),events,..Default::default()},
                |ui|draw_footer_items(bp,ui,1.0,screen,true,1.0,&hints));
            textures.finish(&mut out);
        };
        run(&mut bp,vec![]);
        let scope=footer_action_scope(&bp, &ctx);
        let id=Id::unique(("bp-steam-footer",&scope,0usize,&hints[0].1));
        let pos=ctx.read_response(id).expect("visible Select").rect.center();
        let edge=|pressed|vec![egui::Event::PointerMoved(pos),egui::Event::PointerButton{
            pos,button:egui::PointerButton::Primary,pressed,modifiers:egui::Modifiers::NONE}];
        run(&mut bp,edge(true));
        bp.page_focus_epoch=bp.page_focus_epoch.wrapping_add(1);
        run(&mut bp,edge(false));
        assert_eq!(bp.pointer_hint,None);
    }
    #[test]
    fn w28_library_keyboard_footer_queue_drops_cross_tab_edge_with_the_same_focus() {
        use super::super::library::LibraryTab;
        let ctx = egui::Context::default();
        let mut bp = BigPicture::default();
        bp.stack.push(Page::Tab(Tab::Library));
        bp.steam_library_tab = LibraryTab::Installed;
        bp.focus.current = Some(Id::new("same-game"));
        let token = (7, 1, 1);
        sync_footer_session(&ctx, &mut bp, token);
        let old = footer_action_scope(&bp, &ctx);
        queue_footer_press(&mut bp, &ctx, &old, Press::Y);
        assert_eq!(bp.pointer_hint, Some(Press::Y));
        // The same card may appear in a different section with a different sort.
        bp.steam_library_tab = LibraryTab::Favorites;
        sync_footer_session(&ctx, &mut bp, token);
        assert_eq!(bp.pointer_hint, None);
        assert_ne!(footer_action_scope(&bp, &ctx), old);
    }

    #[test]
    fn w27_qam_footer_select_sticks_to_its_painted_row_and_is_consumed_once() {
        use super::super::super::focus_arbitrator::FocusEvent;
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 720.0));
        let area = Rect::from_min_max(pos2(710.0, 140.0), pos2(1260.0, 490.0));
        let rect = Rect::from_min_size(pos2(750.0, 210.0), vec2(380.0, 52.0));
        let row = Id::unique("w27-qam-row1");
        let second = Id::unique("w27-qam-row2");
        let session = (7, 1, 1);
        let hints = [(Press::A, t!("Select").to_owned())];

        for scenario in ["stable", "row", "tab", "help", "rect", "clipped", "cover", "closed", "reopen", "queued"] {
            let ctx = egui::Context::default();
            let mut textures = crate::test_textures::FrameTextures::default();
            let mut bp = BigPicture::default();
            bp.skin.set_skin(super::super::super::steam_skin_switch::ActiveSkin::SteamGameMode);
            bp.focus_arbitrator.apply_event(FocusEvent::OpenRightQam);
            bp.quick_access = Some(quick_access::QuickAccess::new(1.0, quick_access::Section::System));
            sync_footer_session(&ctx, &mut bp, session);

            let mut frame = |bp: &mut BigPicture, id, row_rect, clip, events| {
                let mut activated = false;
                let mut out = ctx.run_ui(
                    egui::RawInput { focused: true, screen_rect: Some(screen), events, ..Default::default() },
                    |ui| {
                        let qam = bp.quick_access.as_mut().unwrap();
                        activated = qam.footer_test_paint(ui, id, row_rect, clip);
                        draw_footer_items(bp, ui, 1.0, screen, true, 1.0, &hints);
                    },
                );
                textures.finish(&mut out);
                activated
            };
            assert!(!frame(&mut bp, row, rect, area, vec![]));
            let scope = footer_action_scope(&bp, &ctx);
            assert!(scope.allows(Some(Press::A)));
            assert_eq!(scope.focus, Some(row));
            assert_eq!(scope.qam.unwrap().target_rect(), Some(rect));
            let id = Id::unique(("bp-steam-footer", &scope, 0usize, &hints[0].1));
            let pos = ctx.read_response(id).expect("visible Select").rect.center();
            let edge = |pressed| vec![egui::Event::PointerMoved(pos), egui::Event::PointerButton {
                pos, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE,
            }];
            assert!(!frame(&mut bp, row, rect, area, edge(true)));

            // Use real QAM tab navigation in the same hold as a pointer press.
            // The hidden launcher root focus and footer caption never change.
            match scenario {
                "tab" => bp.quick_access.as_mut().unwrap().input(&[(Press::Rb, false)], 1.1),
                "help" => bp.quick_access.as_mut().unwrap().footer_test_help_report(),
                "cover" => { bp.focus_arbitrator.apply_event(FocusEvent::OpenModal); }
                "closed" => bp.quick_access.as_mut().unwrap().close(1.1),
                "reopen" => bp.quick_access = Some(
                    quick_access::QuickAccess::new(1.0, quick_access::Section::System)),
                _ => {}
            }
            let id = if scenario == "row" { second } else { row };
            let r = if scenario == "rect" { rect.translate(vec2(0.0, 2.0)) } else { rect };
            let clip = if scenario == "clipped" { Rect::NOTHING } else { area };
            assert!(!frame(&mut bp, id, r, clip, edge(false)));
            if scenario == "queued" {
                assert_eq!(bp.pointer_hint, Some(Press::A), "valid at release");
                // Route changes after enqueue but before the normal app drain.
                bp.quick_access.as_mut().unwrap().footer_test_help_report();
            }
            sync_footer_session(&ctx, &mut bp, session);
            if scenario == "stable" {
                let presses = bp.drain_pad_and_keys(&ctx, false);
                assert_eq!(presses, [(Press::A, false)]);
                bp.quick_access.as_mut().unwrap().input(&presses, 1.2);
                assert!(frame(&mut bp, row, rect, area, vec![]));
                assert!(!frame(&mut bp, row, rect, area, vec![]), "no replay");
                bp.quick_access.as_mut().unwrap().input(&[(Press::A, false)], 1.3);
                assert!(frame(&mut bp, row, rect, area, vec![]), "raw pad Select still works");
                let touch = rect.center();
                let tap = |pressed| vec![egui::Event::PointerMoved(touch), egui::Event::PointerButton {
                    pos: touch, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE,
                }];
                assert!(!frame(&mut bp, row, rect, area, tap(true)));
                assert!(frame(&mut bp, row, rect, area, tap(false)), "direct row touch still works");
            } else {
                assert_eq!(bp.pointer_hint, None, "{scenario}: no stale synthetic A");
            }
        }
    }

    fn inventory(sampled_at: std::time::Instant, generation: u32,
        connection: client::pads::ConnectionKind, battery_percent: Option<u8>,
    ) -> client::pads::PadInventorySnapshot {
        client::pads::PadInventorySnapshot {
            valid: true, sampled_at: Some(sampled_at),
            devices: vec![client::pads::PadInventoryEntry { instance_generation: generation, connection, battery_percent }],
        }
    }

    fn synthetic_controller_observer() -> HeaderControllerObserver {
        HeaderControllerObserver {
            _guard: Box::new(()),
            owner: (7, 5),
            cache: std::sync::Arc::new(std::sync::Mutex::new(Some(PadAlertCache::default()))),
        }
    }

    #[test]
    fn m30m_controller_notice_root_to_exact_native_keeps_only_fresh_low_edge() {
        use client::pads::ConnectionKind::Wireless;
        use ControllerInventoryRoute::*;
        use std::time::{Duration, Instant};
        let now = Instant::now();
        let t = |ms| now + Duration::from_millis(ms);
        let key = (7, 23, 42, 4);
        let old = (7, 23, 42, 3);
        let observer = synthetic_controller_observer();
        let sample = |ms, generation, pct| inventory(t(ms), generation, Wireless, pct);
        observer.set_route(Root { game: 3, playing: None, notices: true }, (true, true), t(0));
        accept_header_inventory(&observer.cache, &sample(100, 8, Some(87)), t(100));
        assert!(observer.take_notices(t(100)).is_empty());
        // GameStarted can arrive while launcher ROOT is still focused.
        observer.set_route(Root { game: 4, playing: Some(key), notices: true }, (true, true), t(200));
        assert_eq!(ControllerInventoryRoute::native_transition(old, false, observer.route(), t(300)), None);
        let wait = ControllerInventoryRoute::native_transition(key, false, observer.route(), t(300)).unwrap();
        observer.set_route(wait, (true, true), t(300));
        assert_eq!(observer.route().unwrap().0, AwaitNative(key));
        assert!(!accept_header_inventory(&observer.cache, &sample(350, 8, Some(14)), t(350)));
        assert!(observer.take_notices(t(350)).is_empty());
        assert!(ControllerInventoryRoute::native_transition(key, false, observer.route(), t(3300)).is_none());
        let native = ControllerInventoryRoute::native_transition(key, true, observer.route(), t(400)).unwrap();
        assert_eq!(native, Native(key));
        observer.set_route(native, (true, true), t(400));
        assert!(!accept_header_inventory(&observer.cache, &sample(350, 8, Some(14)), t(410)), "pre-proof observation");
        assert!(accept_header_inventory(&observer.cache, &sample(420, 8, Some(15)), t(420)));
        let [(notice, channels)] = observer.take_notices(t(420)).try_into().unwrap_or_else(|v: Vec<_>|
            panic!("expected exactly one native low edge, got {v:?}"));
        assert_eq!(notice.kind, ControllerNoticeKind::LowBattery);
        assert_eq!(channels, Some((true, true)));
        assert!(observer.keeps_notice(notice, t(420)));
        assert!(observer.remaining((7, 5, 4), t(420)).is_none(), "native observations never paint the ROOT badge");
        accept_header_inventory(&observer.cache, &sample(430, 8, Some(10)), t(430));
        assert!(observer.take_notices(t(430)).is_empty());

        // Returning to ROOT is a cold notice feed even for the same pad.
        observer.set_route(Root { game: 5, playing: None, notices: true }, (true, true), t(450));
        accept_header_inventory(&observer.cache, &sample(460, 8, Some(10)), t(460));
        assert!(!observer.keeps_notice(notice, t(460)));
        assert!(observer.remaining((7, 5, 5), t(460)).is_some(), "header still presents real current low");
        assert!(observer.take_notices(t(460)).is_empty());
    }

    #[test]
    fn m30m_controller_notice_policy_and_owner_fences_are_non_replaying() {
        use client::pads::ConnectionKind::Wireless;
        use ControllerInventoryRoute::*;
        use std::time::{Duration, Instant};
        let now = Instant::now();
        let t = |ms| now + Duration::from_millis(ms);
        let key = (7, 23, 42, 4);
        let next = (7, 23, 42, 5);
        let observer = synthetic_controller_observer();
        let emit = |ms, generation, pct| accept_header_inventory(
            &observer.cache, &inventory(t(ms), generation, Wireless, pct), t(ms));
        let native = Native(key);
        observer.set_route(native, (true, true), t(0));
        emit(100, 8, Some(90));
        emit(200, 8, None);
        assert!(observer.take_notices(t(200)).is_empty());
        emit(300, 8, Some(13));
        observer.set_route(native, (true, false), t(350));
        observer.set_route(native, (true, true), t(360));
        let first = observer.take_notices(t(360));
        assert_eq!(first.len(), 1);
        assert_eq!(first[0].1, Some((true, false)), "unplayed sound is not recreated");

        emit(400, 8, Some(90));
        observer.set_route(native, (false, true), t(450));
        emit(500, 8, Some(15));
        let sound_only = observer.take_notices(t(500));
        assert_eq!(sound_only.len(), 1);
        assert_eq!(sound_only[0].1, Some((false, true)));
        emit(550, 8, Some(90));
        observer.set_route(native, (false, false), t(560));
        emit(570, 8, Some(15));
        observer.set_route(native, (true, true), t(580));
        assert!(observer.take_notices(t(580)).is_empty(), "DND/While-playing-off edges stay discarded");

        emit(600, 8, Some(90));
        emit(610, 9, Some(12));
        assert!(observer.take_notices(t(610)).is_empty(), "replacement generation has no baseline");
        assert!(ControllerInventoryRoute::native_transition(key, false, observer.route(), t(620)).is_none());
        observer.set_route(Native(next), (true, true), t(630));
        emit(640, 9, Some(8));
        assert!(observer.take_notices(t(640)).is_empty(), "same app relaunch starts cold");
        assert!(!observer.keeps_notice(first[0].0, t(640)), "previous native receipt cannot reappear");
        emit(650, 9, Some(90));
        observer.set_route(Root { game: 5, playing: Some(next), notices: false }, (true, true), t(660));
        emit(670, 9, Some(8));
        assert!(observer.take_notices(t(670)).is_empty(), "lock/privacy cover does not produce");
        assert!(observer.remaining((7, 5, 5), t(670)).is_some(), "existing root badge is independent");
        observer.set_route(Root { game: 5, playing: Some(next), notices: true }, (true, true), t(680));
        emit(690, 9, Some(7));
        assert!(observer.take_notices(t(690)).is_empty(), "uncover does not replay");
    }

    #[test]
    fn w14_pad_inventory_replacement_does_not_inherit_low_battery() {
        use client::pads::ConnectionKind::{Wireless, Wired};
        use std::time::{Duration, Instant};
        let mut cache = PadAlertCache::default();
        let t = Instant::now();
        for (generation, kind, pct, seconds, visible) in [
            (1, Wireless, Some(15), 0, true),
            (2, Wireless, None, 1, false),
            (2, Wired, Some(5), 2, false),
            (3, Wireless, Some(5), 3, true),
            (3, Wireless, None, 4, false),
        ] {
            let at = t + Duration::from_secs(seconds);
            cache.observe(&inventory(at, generation, kind, pct), at);
            assert_eq!(cache.remaining(at).is_some(), visible);
        }
        let empty_at = t + Duration::from_secs(5);
        cache.observe(&client::pads::PadInventorySnapshot {
            valid: true, sampled_at: Some(empty_at), devices: Vec::new(),
        }, empty_at);
        assert!(cache.remaining(empty_at).is_none());
    }

    #[test]
    fn w17_low_inventory_stays_live_across_three_and_thirty_seconds_only_with_fresh_samples() {
        use client::pads::ConnectionKind::Wireless;
        use std::time::{Duration, Instant};
        let mut cache = PadAlertCache::default();
        let t = Instant::now();
        for seconds in 0..=32 {
            let at = t + Duration::from_secs(seconds);
            cache.observe(&inventory(at, 7, Wireless, Some(5)), at);
            assert_eq!(cache.remaining(at), Some(PAD_ALERT_STALE));
        }
        let last = t + Duration::from_secs(32);
        assert_eq!(cache.measured_at, Some(t + PAD_ALERT_CADENCE));
        let later = last + PAD_ALERT_STALE;
        cache.observe(&inventory(last, 7, Wireless, Some(5)), later);
        assert!(cache.remaining(later).is_none());
        assert_eq!(cache.sampled_at, Some(last));
    }

    #[test]
    fn w17_low_inventory_positive_recheck_uses_measurement_cadence() {
        use client::pads::ConnectionKind::Wireless;
        use std::time::{Duration, Instant};
        let t = Instant::now();
        let mut cache = PadAlertCache::default();
        for seconds in 0..=30 {
            let at = t + Duration::from_secs(seconds);
            let pct = if seconds == 0 { 90 } else { 5 };
            cache.observe(&inventory(at, 7, Wireless, Some(pct)), at);
            assert_eq!(cache.remaining(at).is_some(), seconds == 30);
        }
    }

    #[test]
    fn w17_low_inventory_rejects_delayed_and_retired_callbacks() {
        use client::pads::ConnectionKind::Wireless;
        use std::time::{Duration, Instant};
        let t = Instant::now();
        let old = inventory(t, 4, Wireless, Some(5));
        let lock = std::sync::Mutex::new(Some(PadAlertCache::default()));
        assert!(accept_header_inventory(&lock, &old, t));
        let later = t + Duration::from_secs(1);
        assert!(accept_header_inventory(&lock, &client::pads::PadInventorySnapshot::default(), later));
        assert!(!accept_header_inventory(&lock, &old, later));
        assert!(lock.lock().unwrap().as_ref().unwrap().remaining(later).is_none());
        *lock.lock().unwrap() = None;
        let fresh = later + Duration::from_secs(1);
        assert!(!accept_header_inventory(&lock, &inventory(fresh, 5, Wireless, Some(5)), fresh));
        assert!(lock.lock().unwrap().is_none());
    }

    #[test]
    fn w14_steam_link_does_not_inherit_cached_presence() {
        use client::state::Phase;
        let mut state = client::State::default();
        state.steam_id = 7;
        state.account = "fixture".into();
        state.personas.insert(7, model::Persona { steam_id: 7, state: model::PersonaState::Online,
            game_app_id: Some(42), ..Default::default() });
        assert_eq!(header_presence(&state), UserPresence::Offline, "default Link::Online is not a login");
        state.phase = Phase::LoggedIn;
        assert_eq!(header_presence(&state), UserPresence::InGame);
        for link in [client::Link::Offline, client::Link::Reconnecting { attempt: 1, retry_in: 0 }] {
            state.link = link;
            assert_eq!(header_presence(&state), UserPresence::Offline);
        }
        state.link = client::Link::Online;
        state.personas.get_mut(&7).unwrap().state = model::PersonaState::Invisible;
        assert_eq!(header_presence(&state), UserPresence::Offline, "recovery respects invisible presence");
        let me = state.personas.get_mut(&7).unwrap();
        me.state = model::PersonaState::Online;
        me.game_app_id = None;
        state.playing = Some(42);
        assert_eq!(header_presence(&state), UserPresence::Online, "process-wide old game cannot color a replacement account");
        state.personas.clear();
        assert_eq!(header_presence(&state), UserPresence::Offline, "a live link without a persona is neutral");
    }
}

#[test]
fn m48j_offline_header_keeps_download_bell_recording_and_charge_in_their_own_cells() {
    let ctx = egui::Context::default();
    install_chrome_footer_test_fonts(&ctx);
    let mut textures = crate::test_textures::FrameTextures::default();
    let flags = Re5Indicators {
        controller: true, download: true, settings: true, support: true, bell: true,
        chat: true, recording: true, party: true, bluetooth: true, battery: true, avatar: true,
    };
    let active = Re5Activity {
        cloud_sync: true, recording_save: true, clock_ink_width: Some(160.0),
    };
    // Model the observed header worker changing. The renderer admits only
    // one already-elected capsule, never a second hit per queued transfer.
    let mut frames = 0;
    for (width, dpr) in [(440.0, 1.50), (720.0, 1.42), (1353.5, 1.0), (1920.0, 1.42)] {
        let screen = Rect::from_min_size(pos2(13.25, 7.5), vec2(width, 630.0));
        for text in [1.0_f32, 1.25, 1.5] {
            for (phase, progress, charge, full) in [
                (CapsulePhase::Network, (0.27, "27%"), 62, false),
                (CapsulePhase::Disk, (0.91, "91%"), 100, true),
            ] {
                let mut raw = egui::RawInput { screen_rect: Some(screen), ..Default::default() };
                raw.viewports.entry(egui::ViewportId::ROOT).or_default()
                    .native_pixels_per_point = Some(dpr);
                let mut seen = None;
                let mut out = ctx.run_ui(raw, |ui| {
                    let p = ui.painter();
                    let scale = 1.42;
                    let bar_height = header_height_with_text(screen, scale, text);
                    let nominal = re5_header_nominal_unit(scale, bar_height);
                    let text_unit = nominal * text;
                    let ink = |reading: &str, font| {
                        let g = p.layout_no_wrap(reading.to_owned(), font, SpPalette::HIGH_EMPHASIS);
                        primitives::chrome_galley_bounds(&g).width()
                    };
                    let reason = "Offline mode";
                    let reason_width = ink(reason, header_reason_font(text_unit, bar_height)) + 20.0 * nominal;
                    let layout = re5_header_layout_with_text(screen, scale, Re5Left::Icon, flags,
                        true, Some(reason_width), active, Re5TextSizing {
                            factor: text,
                            battery_ink_width: header_battery_reserved_ink(ui.ctx(), true, true, text, text_unit),
                            download_ink_width: Some(ink(progress.1, w::font_bold((SpTypography::BADGE_TINY + 1.5) * text_unit))),
                        });
                    let bar = layout.bar_rect;
                    let live = layout.live.unwrap();
                    let download = layout.download_rect.unwrap();
                    let bell = layout.bell_rect;
                    let recording = layout.recording_rect.unwrap();
                    let battery = layout.battery_rect.unwrap();
                    let reason_cell = live.reason.unwrap();
                    let icon = header_battery_icon_cell(&layout, battery, nominal);
                    let number = Rect::from_min_max(pos2(icon.right(), battery.top()), battery.max);
                    let targets = [reason_cell, download, bell, recording, layout.wifi_rect, battery,
                        layout.clock_rect, live.avatar_hit.unwrap()];
                    assert!(targets.iter().all(|cell| cell.is_positive() && bar.contains_rect(*cell)));
                    assert!(targets.windows(2).all(|pair| pair[0].right() <= pair[1].left()));
                    assert_eq!(visible_header_target(download, bar, screen), Some(download));
                    assert_eq!(visible_header_target(bell, bar, screen), Some(bell));
                    assert_eq!(visible_header_target(battery, bar, screen), Some(battery));
                    let trim = screen.with_min_x(download.center().x);
                    assert_eq!(visible_header_target(download, bar, trim), None);
                    assert_eq!(visible_header_target(bell, bar, trim), Some(bell));
                    assert_eq!(visible_header_target(battery, bar, trim), Some(battery));

                    let pill = paint_steam_connection_reason(p, &layout, reason).unwrap();
                    let (_, reason_galley) = steam_connection_badge(p, &layout, reason).unwrap();
                    assert!(reason_galley.rows.iter().any(|row| row.glyphs.iter().any(|glyph| glyph.chr == 'O')),
                        "dense header must show actual status text, not a lone/clipped ellipsis");
                    if width >= 1920.0 {
                        assert!(!reason_galley.elided, "unconstrained label must remain complete");
                    }
                    let reason_target = header_connection_target(p, &layout, reason, screen);
                    assert!(reason_cell.contains_rect(pill));
                    if let Some(hit) = reason_target {
                        assert_eq!(hit, pill);
                        assert_eq!(header_connection_target(p, &layout, reason,
                            screen.with_min_x(pill.center().x)), None);
                    }
                    let unit = primitives::fit_chrome_unit(download, nominal, vec2(36.0, 16.0)).unwrap();
                    paint_download_capsule_with_text(&p.with_clip_rect(download), download,
                        HeaderDownload::Task { phase, progress: Some(progress) }, true, unit, text_unit);
                    paint_bell_cell(&p.with_clip_rect(bell), bell, 4, false, nominal);
                    paint_recording_indicator(&p.with_clip_rect(recording), recording, nominal, HeaderRecording::Recording);
                    paint_battery_indicator_observed(&p.with_clip_rect(icon), icon, charge, true, full, nominal);
                    let percent = format!("{charge}%");
                    assert!(paint_complete_header_text(&p.with_clip_rect(battery), number, &percent,
                        w::font_medium(14.0 * text_unit), SpPalette::HIGH_EMPHASIS, false));
                    seen = Some((pill, download, bell, recording, icon, number));
                });
                textures.with_frame(&mut out, |frame, output| {
                    let (pill, download, bell, recording, icon, number) = seen.unwrap();
                    assert!(output.shapes.iter().any(|s| matches!(&s.shape, egui::Shape::Rect(r)
                        if s.clip_rect == download && r.rect == download && r.fill == SpPalette::FOCUS_BG)));
                    assert!(output.shapes.iter().any(|s| matches!(&s.shape, egui::Shape::Circle(c)
                        if s.clip_rect == bell && c.fill == SpPalette::BLUE_8 && bell.contains(c.center))));
                    assert!(output.shapes.iter().any(|s| matches!(&s.shape, egui::Shape::Circle(c)
                        if s.clip_rect == recording && c.fill == SpPalette::DESTRUCTIVE_RED && recording.contains(c.center))));
                    assert!(output.shapes.iter().any(|s| matches!(&s.shape, egui::Shape::Rect(r)
                        if s.clip_rect == icon && r.fill == SpPalette::PLAY_GREEN && icon.contains_rect(r.rect))));
                    let bolt = output.shapes.iter().any(|s| matches!(&s.shape, egui::Shape::Mesh(m)
                        if s.clip_rect == icon && m.vertices.len() == 6 && m.vertices.iter().all(|v| icon.contains(v.pos))));
                    let check_strokes = output.shapes.iter().filter(|s| matches!(&s.shape, egui::Shape::LineSegment { points, .. }
                        if s.clip_rect == icon && points.iter().all(|v| icon.contains(*v)))).count();
                    assert_eq!((bolt, check_strokes), (!full, if full { 2 } else { 0 }));
                    let number_shape = output.shapes.iter().find(|s| matches!(&s.shape, egui::Shape::Text(_))
                        && s.clip_rect == number).expect("battery percent has an independent text clip");
                    let egui::Shape::Text(number_text) = &number_shape.shape else { unreachable!() };
                    assert_eq!(number_text.galley.text(), format!("{charge}%"));
                    let reading = output.shapes.iter().find_map(|s| {
                        if let egui::Shape::Text(t) = &s.shape && download.contains_rect(s.clip_rect)
                            && t.galley.text() == progress.1 { Some(s.clip_rect) } else { None }
                    }).expect("both elected progress readings are fully shown");
                    assert!(!reading.intersect(bell).is_positive());
                    // A sliver of a neighboring widget must not be accepted as a
                    // download action or become the notification/battery focus.
                    let meshes = ctx.tessellate(output.shapes.clone(), output.pixels_per_point);
                    for cell in [pill, reading, bell, recording, icon, number] {
                        let mut has_mesh = false;
                        for item in meshes.iter().filter(|m| m.clip_rect == cell) {
                            if let egui::epaint::Primitive::Mesh(m) = &item.primitive {
                                assert!(frame.image(m.texture_id).is_some());
                                // Antialiasing can extend by one logical point;
                                // the renderer's clip must never move with it.
                                assert!(m.vertices.iter().all(|v| cell.expand(1.0).contains(v.pos)),
                                    "mesh escaped its own cell: {cell:?}, width={width}, text={text}, positions={:?}", m.vertices.iter().filter(|v| !cell.expand(1.0).contains(v.pos)).map(|v| v.pos).collect::<Vec<_>>());
                                has_mesh = true;
                            }
                        }
                        assert!(has_mesh, "no real mesh in {cell:?}");
                    }
                });
                frames += 1;
            }
        }
    }
    assert_eq!(frames, 24);
}
