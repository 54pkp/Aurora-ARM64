//! The Shift+Tab overlay hosts Aurora pages and game tools in tabs. Game
//! panels can be moved, resized and pinned. Pinned panels stay over the game
//! when the overlay closes and let clicks through.
//!
//! For games we start with our steamclient DLL (D3D11, D3D12, D3D9, OpenGL,
//! and Vulkan) it is drawn inside the game, like Steam's (see `ingame.rs` and
//! `crates/steamclient/src/overlay`), so it works in exclusive fullscreen and
//! the game keeps focus. Other games (games whose API hook isn't active, or
//! anti-cheat games real Steam runs) automatically fall back to a separate
//! always-on-top window, which shows over windowed and borderless-fullscreen
//! games.

use ui::widgets::EditMenu;
use i18n::t;
use crate::app::SteamApp;
use crate::bigpicture::steam_skin_overlay::ConfirmStopChoice;
use client::Command;
use egui::{Align, Align2, Color32, CornerRadius, Key, Layout, Margin, Pos2, Rect, Sense, Stroke, Ui, Vec2, pos2, vec2};
use extensions::Action;
use global_hotkey::hotkey::{Code, HotKey, Modifiers};
use global_hotkey::{GlobalHotKeyEvent, GlobalHotKeyManager, HotKeyState};
use model::{AppId, Persona, PersonaState, SteamId, art};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};
use ui::{Theme, icons, widgets as w};

mod achievement_notifications;
mod screenshot_receipts;
pub(crate) mod shot_route;

/// Retire any previous request, including a same-frame preference off/on.
pub(crate) fn revoke_pending_screenshot() { shot_route::revoke(); }
mod session_isolation;

/// The overlay's windows.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Win {
    Overview,
    Achievements,
    Friends,
    Chat,
    Notes,
    /// Community pages: hub, guides, discussions, Workshop items.
    Community,
    /// Local screenshots taken during the game.
    Screenshots,
    /// Per-game Steam Input / controller layout switcher.
    Controller,
    /// Pinnable local clock, stopwatch, and countdown timer widget.
    Timer,
    Pages,
}

impl Win {
    const ALL: [Win; 10] = [
        Win::Overview,
        Win::Achievements,
        Win::Friends,
        Win::Chat,
        Win::Notes,
        Win::Community,
        Win::Screenshots,
        Win::Controller,
        Win::Timer,
        Win::Pages,
    ];
}

/// Mode for the pinnable in-game Timer & Clock overlay widget.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum OverlayTimerMode {
    #[default]
    Stopwatch,
    Countdown,
}

/// Countdown presets in seconds (5m / 15m / 30m / 60m).
const COUNTDOWN_PRESETS_SECS: [(u64, &str); 4] = [
    (5 * 60, "5m"),
    (15 * 60, "15m"),
    (30 * 60, "30m"),
    (60 * 60, "60m"),
];

/// Monotonic stopwatch & countdown timer state for `Win::Timer`.
#[derive(Clone, Debug)]
struct OverlayTimerState {
    mode: OverlayTimerMode,
    running: bool,
    stopwatch_ms: u64,
    countdown_preset_secs: u64,
    countdown_remaining_ms: u64,
    last_tick: Option<Instant>,
}

impl Default for OverlayTimerState {
    fn default() -> Self {
        Self::new()
    }
}

impl OverlayTimerState {
    fn new() -> Self {
        let preset = COUNTDOWN_PRESETS_SECS[0].0;
        Self {
            mode: OverlayTimerMode::Stopwatch,
            running: false,
            stopwatch_ms: 0,
            countdown_preset_secs: preset,
            countdown_remaining_ms: preset.saturating_mul(1000),
            last_tick: None,
        }
    }

    fn start(&mut self, now: Instant) {
        if self.mode == OverlayTimerMode::Countdown && self.countdown_remaining_ms == 0 {
            self.countdown_remaining_ms = self.countdown_preset_secs.saturating_mul(1000);
        }
        self.running = true;
        self.last_tick = Some(now);
    }

    fn pause(&mut self, now: Instant) {
        self.tick(now);
        self.running = false;
        self.last_tick = None;
    }

    fn toggle(&mut self, now: Instant) {
        if self.running {
            self.pause(now);
        } else {
            self.start(now);
        }
    }

    fn reset(&mut self) {
        self.running = false;
        self.last_tick = None;
        match self.mode {
            OverlayTimerMode::Stopwatch => self.stopwatch_ms = 0,
            OverlayTimerMode::Countdown => {
                self.countdown_remaining_ms = self.countdown_preset_secs.saturating_mul(1000);
            }
        }
    }

    fn set_mode(&mut self, mode: OverlayTimerMode, now: Instant) {
        if self.mode != mode {
            self.pause(now);
            self.mode = mode;
        }
    }

    fn select_countdown_preset(&mut self, secs: u64) {
        let clamped = secs.max(60);
        self.mode = OverlayTimerMode::Countdown;
        self.running = false;
        self.last_tick = None;
        self.countdown_preset_secs = clamped;
        self.countdown_remaining_ms = clamped.saturating_mul(1000);
    }

    /// Advance elapsed or remaining time monotonically without panicking or
    /// jumping backward if `now < last_tick`.
    fn tick(&mut self, now: Instant) {
        if !self.running {
            self.last_tick = None;
            return;
        }
        if let Some(prev) = self.last_tick {
            if now <= prev {
                return;
            }
            let dt_ms = now
                .saturating_duration_since(prev)
                .as_millis()
                .min(u128::from(u64::MAX)) as u64;
            match self.mode {
                OverlayTimerMode::Stopwatch => {
                    self.stopwatch_ms = self.stopwatch_ms.saturating_add(dt_ms);
                }
                OverlayTimerMode::Countdown => {
                    self.countdown_remaining_ms = self.countdown_remaining_ms.saturating_sub(dt_ms);
                    if self.countdown_remaining_ms == 0 {
                        self.running = false;
                        self.last_tick = None;
                        return;
                    }
                }
            }
        }
        self.last_tick = Some(now);
    }

    fn display_text(&self) -> String {
        let total_secs = match self.mode {
            OverlayTimerMode::Stopwatch => self.stopwatch_ms / 1000,
            OverlayTimerMode::Countdown => self.countdown_remaining_ms.div_ceil(1000),
        };
        format_duration_hms(total_secs)
    }
}

fn format_duration_hms(total_secs: u64) -> String {
    let h = total_secs / 3600;
    let m = (total_secs % 3600) / 60;
    let s = total_secs % 60;
    if h > 0 {
        format!("{h:02}:{m:02}:{s:02}")
    } else {
        format!("{m:02}:{s:02}")
    }
}

fn unix_now_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

const MAX_GUIDE_BOOKMARKS: usize = 256;
const MAX_GUIDE_TITLE_CHARS: usize = 160;

/// Aurora-local bookmarked Steam guide entry (`$XDG_DATA_HOME/aurora/guide_bookmarks.json`).
/// Never reads or mutates Steam VDF files.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
struct GuideBookmark {
    app_id: AppId,
    file_id: u64,
    title: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
struct GuideBookmarkStore {
    bookmarks: Vec<GuideBookmark>,
}

impl GuideBookmarkStore {
    fn default_path() -> Option<std::path::PathBuf> {
        if let Some(xdg) = std::env::var_os("XDG_DATA_HOME").filter(|v| !v.is_empty()) {
            return Some(
                std::path::PathBuf::from(xdg)
                    .join("aurora")
                    .join("guide_bookmarks.json"),
            );
        }
        directories::BaseDirs::new()
            .map(|d| d.data_local_dir().join("aurora").join("guide_bookmarks.json"))
    }

    fn load_default() -> Self {
        Self::default_path()
            .map(|p| Self::load_from_path(&p))
            .unwrap_or_default()
    }

    fn load_from_path(path: &std::path::Path) -> Self {
        let Ok(meta) = std::fs::symlink_metadata(path) else {
            return Self::default();
        };
        if meta.file_type().is_symlink() || !meta.is_file() {
            return Self::default();
        }
        let Ok(bytes) = std::fs::read(path) else {
            return Self::default();
        };
        let mut parsed = serde_json::from_slice::<Self>(&bytes).unwrap_or_default();
        parsed.bookmarks.retain(|b| b.file_id != 0 && !b.title.trim().is_empty());
        parsed.bookmarks.truncate(MAX_GUIDE_BOOKMARKS);
        parsed
    }

    fn save_default(&self) -> std::io::Result<()> {
        let Some(path) = Self::default_path() else {
            return Ok(());
        };
        self.save_to_path(&path)
    }

    fn save_to_path(&self, path: &std::path::Path) -> std::io::Result<()> {
        if let Ok(meta) = std::fs::symlink_metadata(path)
            && meta.file_type().is_symlink()
        {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "refusing to overwrite symlink guide bookmarks file",
            ));
        }
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let json = serde_json::to_vec_pretty(self)
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
        let tmp = path.with_extension("json.tmp");
        std::fs::write(&tmp, &json)?;
        std::fs::rename(&tmp, path)?;
        Ok(())
    }

    fn is_bookmarked(&self, file_id: u64) -> bool {
        self.bookmarks.iter().any(|b| b.file_id == file_id)
    }

    fn toggle(&mut self, app_id: AppId, file_id: u64, title: &str) -> bool {
        if file_id == 0 {
            return false;
        }
        if let Some(pos) = self.bookmarks.iter().position(|b| b.file_id == file_id) {
            self.bookmarks.remove(pos);
            return false;
        }
        let clean_title: String = title
            .trim()
            .chars()
            .filter(|c| !c.is_control())
            .take(MAX_GUIDE_TITLE_CHARS)
            .collect();
        let final_title = if clean_title.is_empty() {
            format!("#{file_id}")
        } else {
            clean_title
        };
        if self.bookmarks.len() >= MAX_GUIDE_BOOKMARKS {
            self.bookmarks.remove(0);
        }
        self.bookmarks.push(GuideBookmark {
            app_id,
            file_id,
            title: final_title,
        });
        true
    }

    fn for_app(&self, app_id: AppId) -> Vec<GuideBookmark> {
        self.bookmarks
            .iter()
            .filter(|b| b.app_id == app_id)
            .cloned()
            .collect()
    }
}

#[derive(Clone, Copy)]
struct WinState {
    open: bool,
    pinned: bool,
    /// How see-through the window is while pinned over the game.
    opacity: f32,
}

struct PageTab {
    id: u64,
    page: String,
    arg: Option<String>,
}

struct ForegroundProbe {
    in_game: bool,
    game_window: Option<isize>,
    hypr_window: Option<(String, i64, String)>,
}

#[cfg(target_os = "linux")]
#[derive(Default)]
struct HyprOverlayState {
    placement_generation: u64,
    overlay_addr: Option<String>,
}

#[cfg(target_os = "linux")]
impl HyprOverlayState {
    fn cancel_placement(&mut self) {
        self.placement_generation = self.placement_generation.wrapping_add(1);
        self.overlay_addr = None;
    }
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum OverlayMenu {
    Preview,
    Disabled,
    OtherSession,
    Window,
    Connected,
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn menu_route(game: Option<AppId>, enabled: bool, session: Option<(AppId, bool)>) -> OverlayMenu {
    match (game, session) {
        (None, None) => OverlayMenu::Preview,
        (Some(_), _) if !enabled => OverlayMenu::Disabled,
        (Some(_), None) => OverlayMenu::Window,
        (Some(id), Some((owner, true))) if id == owner => OverlayMenu::Connected,
        // Do not redirect the user's command to a stale or different connection.
        _ => OverlayMenu::OtherSession,
    }
}

#[cfg(target_os = "linux")]
struct LinuxWake {
    ctx: egui::Context,
    #[cfg(target_arch = "aarch64")]
    odin: crate::odin_layer::Wake,
}

#[cfg(target_os = "linux")]
impl LinuxWake {
    fn new(ctx: &egui::Context) -> Self {
        Self {
            ctx: ctx.clone(),
            #[cfg(target_arch = "aarch64")]
            odin: crate::odin_layer::Wake::new(ctx),
        }
    }

    fn request(&self) {
        #[cfg(target_arch = "aarch64")]
        self.odin.request();
        self.ctx.send_viewport_cmd_to(
            egui::ViewportId::ROOT,
            egui::ViewportCommand::RequestPaintWhileHidden,
        );
        self.ctx.request_repaint_of(egui::ViewportId::ROOT);
        crate::ingame::wake(&self.ctx, std::time::Duration::ZERO);
    }
}

/// True when running inside the dedicated Odin handheld Sway session, where
/// `odin_layer` owns the native layer-shell in-game overlay and a competing
/// desktop fullscreen fallback window must not be spawned.
fn is_odin_session() -> bool {
    std::env::var("AURORA_ODIN_SESSION").as_deref() == Ok("1")
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
impl Overlay {
    pub(crate) fn menu_route(&self, global: bool) -> OverlayMenu {
        let game = self.game.map(|(id, _)| id);
        let session = self.ingame.as_ref().map(|s| (s.conn.app_id, s.is_alive()));
        menu_route(game, global && self.enabled, session)
    }

    pub(crate) fn toggle_window(&mut self, ctx: &egui::Context, global: bool) {
        if is_odin_session() || self.menu_route(global) != OverlayMenu::Window {
            return;
        }
        // A suspended viewport is hidden but still has open=true. Re-open it
        // on the first press rather than closing a window the user cannot see.
        self.open = self.is_visible();
        self.toggle();
        repaint_fallback(ctx);
        ctx.request_repaint();
    }
}

#[cfg(test)]
mod menu_tests {
    use super::{OverlayMenu::*, menu_route};

    #[test]
    fn no_game_keeps_preview_and_disabled_game_blocks_both_paths() {
        assert_eq!(menu_route(None, false, None), Preview);
        assert_eq!(menu_route(Some(1), false, None), Disabled);
        assert_eq!(menu_route(Some(1), false, Some((1, true))), Disabled);
    }

    #[test]
    fn matching_connection_and_disconnect_use_the_existing_route() {
        let target = |session| menu_route(Some(1), true, session);
        assert_eq!(target(None), Window);
        assert_eq!(target(Some((1, true))), Connected);
        assert_eq!(target(Some((1, false))), OtherSession);
        assert_eq!(target(None), Window);
    }

    #[test]
    fn another_games_session_cannot_receive_a_manual_toggle() {
        assert_eq!(menu_route(Some(1), true, Some((2, true))), OtherSession);
        assert_eq!(menu_route(None, true, Some((2, true))), OtherSession);
    }

    #[test]
    fn action_toggle_noop_and_stale_cleanup_never_report_game_activation() {
        use super::{ManualOverlayToggle::*, plan_manual_action_toggle};
        for (open, game, enabled, session, owner, expected) in [
            (false, None, false, None, None, Opened(None)), // explicit preview
            (false, Some(1), false, None, Some(1), Ignored),
            (false, Some(1), true, Some((2, true)), Some(1), Ignored),
            (false, Some(1), true, Some((1, false)), Some(1), Ignored),
            (false, Some(1), true, None, Some(2), Ignored),
            (false, Some(1), true, None, None, Ignored),
            (false, Some(0), true, None, Some(0), Ignored),
            (false, None, true, None, Some(1), Ignored),
            (true, None, false, None, None, Closed(None)),
            (true, Some(1), true, Some((2, true)), Some(1), Closed(None)),
            (true, Some(1), true, None, Some(2), Closed(None)),
        ] {
            let plan = plan_manual_action_toggle(open, game, enabled, session, owner);
            assert_eq!(plan, expected);
            let after = match plan { Opened(_) => true, Closed(_) => false, Ignored => open };
            assert_eq!(plan.observed_transition(open, after).game_transition(), None);
        }
        // Neither a repeated nor a failed physical/logical transition earns a receipt.
        assert_eq!(Opened(Some(1)).observed_transition(false, false).game_transition(), None);
        assert_eq!(Opened(Some(1)).observed_transition(true, true).game_transition(), None);
        assert_eq!(Closed(Some(1)).observed_transition(false, false).game_transition(), None);
        assert_eq!(Closed(Some(1)).observed_transition(true, true).game_transition(), None);
    }

    #[test]
    fn action_toggle_round_trip_reports_exact_owner_and_preserves_covering_layers() {
        use super::plan_manual_action_toggle;
        use crate::bigpicture::focus_arbitrator::{
            FocusArbitratorState, FocusEvent, ForegroundLayer, InputRoutingTarget,
        };
        let app = 570;
        let mut focus = FocusArbitratorState::new();
        focus.apply_event(FocusEvent::GameStarted { app_id: app });
        let mut open = false;
        for _ in 0..2 {
            let outcome = plan_manual_action_toggle(open, Some(app), true, None, Some(app))
                .observed_transition(open, !open);
            let (id, active, event) = outcome.game_transition().unwrap();
            assert_eq!((id, active), (app, !open));
            assert_eq!(event, if active { FocusEvent::OpenInGameOverlay { app_id: app } }
                else { FocusEvent::CloseInGameOverlay { app_id: app } });
            if !active { assert!(focus.should_restore_after_game_overlay_close(app)); }
            focus.apply_event(event);
            open = active;
        }
        assert_eq!(focus.active_layer(), ForegroundLayer::InGameActive { app_id: app });
        assert_eq!(focus.routing_target(), InputRoutingTarget::RunningGame);

        focus.apply_event(FocusEvent::OpenRightQam);
        focus.apply_event(FocusEvent::OpenInGameOverlay { app_id: app });
        focus.apply_event(FocusEvent::OpenOsk);
        let outcome = plan_manual_action_toggle(true, Some(app), false, Some((app, true)), Some(app))
            .observed_transition(true, false);
        let (_, active, event) = outcome.game_transition().unwrap();
        assert!(!active); // disabling an already open owner still allows a real close
        assert!(!focus.should_restore_after_game_overlay_close(app));
        focus.apply_event(event);
        assert_eq!(focus.routing_target(), InputRoutingTarget::OskCapture);
        focus.apply_event(FocusEvent::CloseTopOverlay);
        assert_eq!(focus.active_layer(), ForegroundLayer::RightQam);
        focus.apply_event(FocusEvent::CloseTopOverlay);
        assert_eq!(focus.active_layer(), ForegroundLayer::InGameActive { app_id: app });
    }
}

/// The consumed ticket can only be compared inside this module. Callers of
/// an informational prompt never get back the raw command witness.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct StopReadbackIdentity<T>(T);

/// Snapshot the producer's exact launch identity when a Stop review opens.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum GameStopReview<T = client::StopReviewTicket> {
    Legacy,
    Reviewed(T),
    ForceReviewed(client::ForceExitReviewTicket),
    /// An informational native Exit prompt never carries command authority.
    Informational { submitted: bool, receipt: Option<StopReadbackIdentity<T>> },
}

impl<T: Copy + Eq> GameStopReview<T> {
    fn capture_route(required: bool, live: Option<T>) -> Option<Self> {
        match live {
            Some(ticket) => Some(Self::Reviewed(ticket)),
            None if !required => Some(Self::Legacy),
            None => None,
        }
    }

    fn matches_route(self, required: bool, live: Option<T>) -> bool {
        match self {
            Self::Legacy => !required && live.is_none(),
            Self::Reviewed(original) => live == Some(original),
            Self::ForceReviewed(_) => false, // specialised comparison below
            Self::Informational { .. } => required,
        }
    }

    /// Take authority for the exact route seen by the user. The reviewed
    /// path loses its ticket before returning it for dispatch; subsequent
    /// frames remain informational even if an actor readback arrives later.
    fn take_dispatch(&mut self, required: bool, live: Option<T>) -> Option<Self> {
        if !self.matches_route(required, live) { return None; }
        match *self {
            Self::Legacy => Some(Self::Legacy), // caller consumes legacy prompt
            original @ Self::Reviewed(ticket) => {
                // Keep an observation-only identity for the receipt. This
                // variant still has no command authority after consumption.
                *self = Self::Informational { submitted: true, receipt: Some(StopReadbackIdentity(ticket)) };
                Some(original)
            }
            Self::ForceReviewed(_) | Self::Informational { .. } => None,
        }
    }
}

impl GameStopReview {
    pub(crate) fn native_ticket_required(state: &client::State, _app: AppId) -> bool {
        // The actor requires a reviewed route on native ARM64. Shell variables,
        // skin and launch-mode guesses cannot grant a fallback certificate.
        cfg!(all(target_os = "linux", target_arch = "aarch64")) && state.account != "demo"
    }

    pub(crate) fn status_text(state: &client::State, app: AppId, submitted: bool) -> &'static str {
        stop_status_label(state.game_exit_status(app), submitted, false, false)
    }

    pub(crate) fn information(self) -> Option<bool> {
        match self { Self::Informational { submitted, .. } => Some(submitted), _ => None }
    }

    // A status receipt is not a command. The state accessor validates the
    // owner, launch epoch, app and playing revision for this exact actor
    // outcome; an Available ticket wins over any retained stale outcome.
    fn current_exit_outcome(state: &client::State, app: AppId)
        -> Option<(client::StopReviewTicket, client::GameExitStatus)>
    {
        use client::GameExitStatus::{Closing, Failed, Rejected};
        let status = state.game_exit_status(app);
        let (ticket, revision, reported) = state.stop_review_outcome?;
        (revision == state.playing_revision && reported == status
            && matches!(status, Closing | Failed | Rejected)).then_some((ticket, status))
    }

    /// Read-only display projection shared by the two existing Exit reviews.
    /// Only time spent observing a current actor Closing receipt counts; a
    /// click or a locally dispatched command cannot start the timer.
    pub(crate) fn status_text_in(
        ctx: &egui::Context, state: &client::State, app: AppId, route: Option<Self>,
        epochs: (u64, u64), compact: bool,
    ) -> &'static str {
        let status = state.game_exit_status(app);
        let outcome = Self::current_exit_outcome(state, app).map(|(ticket, _)| ticket);
        let stamp = OverlayStopStamp::current(state, epochs);
        let key = closing_binding(status, outcome, stamp, app);
        let id = egui::Id::unique(("native-exit-closing-observation", ctx.viewport_id()));
        let remaining = ctx.data_mut(|data| {
            let mut observed = data.get_temp::<StopClosingClock<client::StopReviewTicket>>(id);
            let remaining = observe_stop_closing(&mut observed, key, Instant::now());
            if let Some(observed) = observed { data.insert_temp(id, observed); }
            else { data.remove::<StopClosingClock<client::StopReviewTicket>>(id); }
            remaining
        });
        if let Some(remaining) = remaining.filter(|time| !time.is_zero()) {
            ctx.request_repaint_after(remaining);
        }
        let (shown, submitted) = status_for_stop_route(status, outcome, route);
        stop_status_label(shown, submitted,
            remaining.is_some_and(|time| time.is_zero()), compact)
    }

    pub(crate) fn capture(state: &client::State, app: AppId) -> Option<Self> {
        Self::capture_route(Self::native_ticket_required(state, app), state.stop_review_ticket(app))
    }

    /// Only a fresh, distinctly identified Force Quit gesture may open this
    /// separate review. Generic Exit rows never inspect secondary authority.
    pub(crate) fn capture_explicit_force(state: &client::State, app: AppId) -> Option<Self> {
        Self::native_ticket_required(state, app)
            .then(|| state.force_exit_review_ticket(app).map(Self::ForceReviewed)).flatten()
    }

    pub(crate) fn capture_with_info(state: &client::State, app: AppId) -> Option<Self> {
        Self::capture(state, app)
            .or_else(|| (Self::native_ticket_required(state, app)
            && state.playing == Some(app)).then(|| Self::Informational {
                submitted: false, receipt: Self::current_exit_outcome(state, app).map(|(ticket, _)| StopReadbackIdentity(ticket)),
            }))
    }

    pub(crate) fn is_current(self, state: &client::State, app: AppId) -> bool {
        if let Self::ForceReviewed(ticket) = self {
            return Self::native_ticket_required(state, app) && state.force_exit_review_ticket(app) == Some(ticket);
        }
        self.matches_route(Self::native_ticket_required(state, app), state.stop_review_ticket(app))
    }

    pub(crate) fn force_review(self) -> bool { matches!(self, Self::ForceReviewed(_)) }

    pub(crate) fn force_ticket(self) -> Option<client::ForceExitReviewTicket> {
        match self { Self::ForceReviewed(ticket) => Some(ticket), _ => None }
    }

    pub(crate) fn cancel_command(self) -> Option<Command> {
        match self {
            Self::ForceReviewed(ticket) => Some(Command::CancelForceExitReview { ticket }),
            _ => None,
        }
    }

    // Quick Access already consumes its route by value. Preserve its API and
    // use the same exact-ticket check as the two persistent confirmation UIs.
    pub(crate) fn command(mut self, state: &client::State, app: AppId) -> Option<Command> {
        self.consume_command(state, app)
    }

    pub(crate) fn consume_command(&mut self, state: &client::State, app: AppId) -> Option<Command> {
        // The live lookup is a comparison only. Never submit the live ticket
        // in place of the one that was presented to the user.
        if let Self::ForceReviewed(ticket) = *self {
            if !self.is_current(state, app) { return None; }
            *self = Self::Informational {
                submitted: true,
                receipt: Self::current_exit_outcome(state, app).map(|(ordinary, _)| StopReadbackIdentity(ordinary)),
            };
            return Some(Command::ForceExitReviewed { ticket });
        }
        let original = self.take_dispatch(Self::native_ticket_required(state, app), state.stop_review_ticket(app))?;
        Some(match original {
            Self::Legacy => Command::StopGame { app_id: app },
            Self::Reviewed(ticket) => Command::StopGameReviewed { ticket },
            Self::ForceReviewed(_) | Self::Informational { .. } => return None,
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct OverlayStopStamp {
    owner: SteamId,
    launch: u64,
    playing: Option<AppId>,
    revision: u64,
    login: u64,
    instance: u64,
}

impl OverlayStopStamp {
    fn current(state: &client::State, (login, instance): (u64, u64)) -> Self {
        Self { owner: state.steam_id, launch: state.launch_epoch, playing: state.playing,
            revision: state.playing_revision, login, instance }
    }
}

// First observation time, not the age of the game or the dispatch time.
const EXIT_CLOSING_UNCONFIRMED_AFTER: Duration = Duration::from_secs(60);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct StopClosingBinding<T> {
    ticket: T,
    stamp: OverlayStopStamp,
}

#[derive(Clone, Copy, Debug)]
struct StopClosingClock<T> {
    binding: StopClosingBinding<T>,
    first: Instant,
}

fn closing_binding<T: Copy + Eq>(
    status: client::GameExitStatus, outcome: Option<T>, stamp: OverlayStopStamp, app: AppId,
) -> Option<StopClosingBinding<T>> {
    if status != client::GameExitStatus::Closing || app == 0 || stamp.playing != Some(app)
        || stamp.owner == 0 || stamp.launch == 0 || stamp.revision == 0
        || stamp.login == 0 || stamp.instance == 0
    { return None; }
    Some(StopClosingBinding { ticket: outcome?, stamp })
}

fn observe_stop_closing<T: Copy + Eq>(
    clock: &mut Option<StopClosingClock<T>>, binding: Option<StopClosingBinding<T>>, now: Instant,
) -> Option<Duration> {
    let Some(binding) = binding else { *clock = None; return None; };
    // Different exact ticket/session and a synthetic backwards time each
    // start a fresh observation. No wall clock or UI frame count is used.
    let first = clock.as_ref().filter(|value| value.binding == binding && now >= value.first)
        .map_or(now, |value| value.first);
    *clock = Some(StopClosingClock { binding, first });
    Some(EXIT_CLOSING_UNCONFIRMED_AFTER.saturating_sub(now.saturating_duration_since(first)))
}

fn status_for_stop_route<T: Copy + Eq>(
    status: client::GameExitStatus, outcome: Option<T>, route: Option<GameStopReview<T>>,
) -> (client::GameExitStatus, bool) {
    use client::GameExitStatus::{Available, Unavailable};
    match route {
        Some(GameStopReview::Informational { submitted, receipt: Some(original) })
            if outcome != Some(original.0) =>
        {
            // Never relabel a different ticket's Closing/failed receipt as
            // the originally consumed action.
            (if submitted { Available } else { Unavailable }, submitted)
        }
        Some(GameStopReview::Informational { submitted, .. }) => (status, submitted),
        _ => (status, false),
    }
}

fn stop_status_label(
    status: client::GameExitStatus, submitted: bool, unconfirmed: bool, compact: bool,
) -> &'static str {
    use client::GameExitStatus::*;
    match status {
        Available if submitted => t!("Exit request sent; not yet confirmed."),
        Available => t!("Normal exit is available."),
        Closing if unconfirmed && compact => t!("Exit request sent; not yet confirmed."),
        Closing if unconfirmed => t!("Exit not yet confirmed. The game may still be running."),
        Closing => t!("Exiting game..."),
        Rejected => t!("Exit request was refused. Exit from inside the game."),
        Failed => t!("Could not close the game. Exit from inside the game."),
        Unavailable => t!("Exit from inside the game."),
    }
}

struct ConfirmStopPrompt {
    game: (AppId, Instant),
    stamp: OverlayStopStamp,
    route: GameStopReview,
    focus: ConfirmStopChoice,
    first_frame: Option<u64>,
    presented: Option<u64>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ConfirmStopInput {
    Back,
    Select(ConfirmStopChoice),
    Accept,
    Click(ConfirmStopChoice),
}

pub(crate) use crate::bigpicture::perf_hud_layout::PerfOverlayLevel;

/// Authority comes from the current playing session and native output, never
/// the selected detail page, a previous QAM frame, or the FPS visibility setting.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ManagedGameHudKey {
    pub app_id: AppId,
    pub launch_revision: u64,
    pub output_generation: u64,
}

/// Independent actual shortcut launch identity. A stored performance profile
/// is never part of the window, process or output identity.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ManagedShortcutHudKey {
    pub owner: u64,
    pub launch_epoch: u64,
    pub shortcut: egui::Id,
    pub serial: u64,
    pub pid: u32,
    pub start_ticks: u64,
    pub window: u64,
    pub workspace: u64,
    pub compositor_pid: u32,
    pub compositor_birth: u64,
    pub output_activation: u64,
    pub output_generation: u64,
}
impl ManagedShortcutHudKey {
    pub(crate) fn valid(self) -> bool {
        self.owner != 0 && self.launch_epoch != 0 && self.serial != 0
            && self.pid > 1 && self.start_ticks != 0 && self.window != 0
            && self.workspace != 0 && self.compositor_pid > 1 && self.compositor_birth != 0
            && self.output_activation != 0 && self.output_generation != 0
    }
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    pub(crate) fn matches_lease(self, lease: &crate::builtin::library::ShortcutRunLease) -> bool {
        self.valid() && self.owner == lease.owner && self.launch_epoch == lease.launch_epoch
            && self.shortcut == lease.key && self.serial == lease.serial && self.pid == lease.pid
            && self.start_ticks == lease.start_ticks && lease.is_live()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ManagedHudTarget {
    Steam(ManagedGameHudKey),
    Shortcut(ManagedShortcutHudKey),
}
impl ManagedHudTarget {
    pub(crate) fn output_generation(self) -> u64 {
        match self { Self::Steam(key) => key.output_generation, Self::Shortcut(key) => key.output_generation }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ManagedGameHudPath {
    Hook,
    NativeLayer,
}

/// A selected route or a renderer sample never proves presentation. The layer
/// can acknowledge its exact sequence; the legacy Vulkan transport only emits
/// FPS, so hook's presented_sequence is absent until its own wire is upgraded.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ManagedGameHudReceipt {
    pub path: ManagedGameHudPath,
    pub effective_level: PerfOverlayLevel,
    pub presented_sequence: Option<u64>,
    pub sample_age: Option<std::time::Duration>,
}

const MANAGED_HUD_SAMPLE_MAX_AGE: std::time::Duration = std::time::Duration::from_millis(1500);

/// Producer is the native foreground/session owner (not the QAM's selected
/// detail page). Unknown provenance or external policy is explicit withdrawal.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct ManagedRenderScope {
    pub owner: u64,
    pub app_id: AppId,
    pub playing_revision: u64,
    pub output_generation: u64,
    pub peer_pid: u32,
    pub peer_start_ticks: u64,
}
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct ManagedRenderIntent {
    pub scope: ManagedRenderScope,
    /// Exact Sway observer (connection generation, configure epoch).
    /// Independent of the Vulkan connection and swapchain generations.
    pub foreground_lease: (u64, u32),
    pub half_rate: bool,
    pub target_fps: Option<u32>,
    pub no_frame_generation: bool,
    pub no_external_limiter: bool,
}
impl ManagedRenderIntent {
    /// Use the resolved, same-launch profile, not current list selection or a measured FPS.
    pub(crate) fn from_profile(
        scope: ManagedRenderScope,
        foreground_lease: (u64, u32),
        profile: &client::perf_profile::PerformanceProfile,
        no_frame_generation: bool,
        no_external_limiter: bool,
    ) -> Self {
        Self {
            scope,
            foreground_lease,
            half_rate: profile.half_rate_shading,
            target_fps: profile.fps_limit.as_u32(),
            no_frame_generation,
            no_external_limiter,
        }
    }
}
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) enum ManagedRenderPhase {
    #[default]
    Unavailable,
    Ready,
    Requested,
    Armed,
    Observed,
    Rejected,
    NextLaunchRequired,
    TimedOut,
    Released,
}
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) struct ManagedRenderLane {
    pub connection_generation: u64,
    pub resource_generation: u64,
    pub request_id: u64,
    pub phase: ManagedRenderPhase,
    pub target: u32,
    pub sequence: u64,
    pub evidence: Option<client::ingame::wire::RenderReply>,
    /// Ingress time of the authenticated observed or release reply. A later
    /// ROOT poll, reopen, or another view must not extend its lifetime.
    pub received_at: Option<Instant>,
    /// Scoped VRS diagnostic, never a submission sequence or authority.
    pub half_rate_reason: Option<(client::ingame::wire::HalfRateReason, Instant)>,
}
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) struct ManagedRenderStatus {
    pub half_rate: ManagedRenderLane,
    pub frame_pacing: ManagedRenderLane,
}
#[derive(Clone, Copy, Debug)]
struct RenderLaneSample {
    lane: ManagedRenderLane,
    observed_at: Instant,
}

impl RenderLaneSample {
    fn observe(lane: ManagedRenderLane, now: Instant) -> Self {
        if matches!(lane.phase, ManagedRenderPhase::Observed | ManagedRenderPhase::Released) {
            if let Some(at) = lane.received_at.filter(|&at| now.checked_duration_since(at).is_some()) {
                return Self { lane, observed_at: at };
            }
            // Neither a phase label nor a fresh UI poll supplies proof.
            return Self { lane: ManagedRenderLane::default(), observed_at: now };
        }
        Self { lane, observed_at: now }
    }
}

type HostedRenderIntent = (u64, ManagedRenderIntent);
type RenderIntentStamp = (Instant, HostedRenderIntent);
type RenderOwner = (u64, ManagedRenderScope, (u64, u32));
pub(crate) const MANAGED_RENDER_ROOT_TTL: std::time::Duration = std::time::Duration::from_millis(200);

fn render_owner((login, intent): HostedRenderIntent) -> RenderOwner {
    (login, intent.scope, intent.foreground_lease)
}

#[derive(Clone, Copy, Debug)]
struct RenderFeedback {
    sampled_at: Instant,
    source: HostedRenderIntent,
    half_rate: RenderLaneSample,
    frame_pacing: RenderLaneSample,
}

impl RenderFeedback {
    fn observe(source: HostedRenderIntent, status: ManagedRenderStatus, now: Instant) -> Self {
        Self {
            sampled_at: now,
            source,
            half_rate: RenderLaneSample::observe(status.half_rate, now),
            frame_pacing: RenderLaneSample::observe(status.frame_pacing, now),
        }
    }
}
use crate::bigpicture::quick_access::perf_profile::{
    NATIVE_RENDER_FRESH, native_perf_selection_for_login, publish_native_frame_limit_scope,
    publish_native_half_rate_at, publish_native_half_rate_observation_at, retire_native_frame_limit_scope,
};
use client::perf_profile::{
    FpsLimit, NativePerfContext, NativePerfFeedback, NativePerfPhase, NativePerfTicket,
};
fn perf_owner(scope: ManagedRenderScope) -> NativePerfContext {
    NativePerfContext {
        owner: scope.owner,
        app: scope.app_id,
        playing_revision: scope.playing_revision,
    }
}
fn retire_native_feedback(ctx: &egui::Context, scope: ManagedRenderScope) {
    let c = perf_owner(scope);
    let _ = publish_native_half_rate_at(ctx, c, None);
    let _ = retire_native_frame_limit_scope(ctx, c);
}
fn native_feedback<T>(
    scope: ManagedRenderScope,
    lane: ManagedRenderLane,
    desired: T,
    raw: u32,
    shading: bool,
) -> Option<NativePerfFeedback<T>> {
    use ManagedRenderPhase as P;
    if lane.connection_generation == 0 || lane.resource_generation == 0 || lane.request_id == 0 {
        return None;
    }
    if lane.target != raw && !matches!(lane.phase, P::Ready | P::Unavailable) {
        return None;
    }
    let phase = match lane.phase {
        P::Ready => NativePerfPhase::Ready,
        P::Unavailable => NativePerfPhase::Unavailable,
        P::Requested | P::Armed => NativePerfPhase::Pending,
        P::Rejected => NativePerfPhase::Rejected,
        P::NextLaunchRequired => NativePerfPhase::NextLaunch,
        P::TimedOut => NativePerfPhase::TimedOut,
        P::Released => {
            // A release is the terminal acknowledgement for this Off ticket.
            // A drawer reopening must not turn an old release into new proof.
            if lane.target != 0 || lane.received_at.is_none_or(|at| {
                Instant::now().checked_duration_since(at).is_none_or(|age| age >= NATIVE_RENDER_FRESH)
            }) {
                return None;
            }
            NativePerfPhase::Restored
        }
        P::Observed => match (shading, lane.evidence) {
            (
                true,
                Some(client::ingame::wire::RenderReply::Shaded {
                    submit_sequence,
                    covered_draws,
                    ..
                }),
            ) if submit_sequence != 0 && submit_sequence == lane.sequence && covered_draws != 0 => {
                // Proven covered draws only. Never claim full-game coverage.
                NativePerfPhase::Partial {
                    sequence: submit_sequence,
                }
            }
            (
                false,
                Some(client::ingame::wire::RenderReply::Paced {
                    present_sequence,
                    target_fps,
                    waited_ns,
                    interval_ns,
                    present_result,
                    per_chain_result,
                    ..
                }),
            ) if present_sequence != 0
                && present_sequence == lane.sequence
                && target_fps == raw
                && waited_ns != 0
                && interval_ns != 0
                && matches!(present_result, 0 | 1000001003)
                && per_chain_result.is_none_or(|r| matches!(r, 0 | 1000001003)) =>
            {
                NativePerfPhase::Applied {
                    sequence: present_sequence,
                }
            }
            _ => return None,
        },
    };
    Some(NativePerfFeedback {
        ticket: NativePerfTicket {
            context: perf_owner(scope),
            connection_generation: lane.connection_generation,
            output_generation: scope.output_generation,
            resource_generation: lane.resource_generation,
            request_id: lane.request_id,
        },
        desired,
        phase,
    })
}
fn render_input_id() -> egui::Id {
    egui::Id::new("aurora.native-render.v1.intent")
}
fn render_result_id() -> egui::Id {
    egui::Id::new("aurora.native-render.v1.report")
}
/// Supply every authoritative native session tick, including None on exit.
/// The producer remains ROOT, even when its intent comes from a mapped drawer.
pub(crate) fn sync_managed_render(ctx: &egui::Context, intent: Option<HostedRenderIntent>) {
    let now = Instant::now();
    let intent = intent.filter(|(login, i)| {
        *login != 0
            && i.scope.owner != 0
            && i.scope.app_id != 0
            && i.scope.playing_revision != 0
            && i.scope.output_generation != 0
            && i.scope.peer_pid > 1
            && i.scope.peer_start_ticks != 0
            && i.foreground_lease.0 != 0
            && i.foreground_lease.1 != 0
    });
    let (changed, retired) = ctx.data_mut(|d| {
        let old = d
            .get_temp::<RenderIntentStamp>(render_input_id())
            .map(|(_, i)| i);
        let changed_owner = old.map(render_owner) != intent.map(render_owner);
        if changed_owner {
            d.remove::<RenderFeedback>(render_result_id());
        }
        if let Some(v) = intent {
            d.insert_temp(render_input_id(), (now, v));
        } else {
            d.remove::<RenderIntentStamp>(render_input_id());
        }
        (old != intent, old.filter(|_| changed_owner).map(|(_, i)| i.scope))
    });
    if let Some(key) = retired {
        retire_native_feedback(ctx, key);
    }
    if changed {
        ctx.request_repaint_of(egui::ViewportId::ROOT);
    }
}
// The ROOT session owns the tearing command. Share only this small receipt cell
// with the live drawer; do not put an egui Context inside its own data.
type TearingSource = (u64, ManagedRenderScope, bool);
#[derive(Default)]
struct TearingHost {
    source: Option<(Instant, TearingSource)>,
    sample: Option<RenderLaneSample>,
    // Keep one watermark for the authenticated live stream, across repeated
    // polls, QAM remounts, and withdrawal/reselection of the same target.
    last_receipt: Option<(TearingSource, RenderLaneSample)>,
}
type TearingFeed = std::sync::Arc<std::sync::Mutex<TearingHost>>;
#[derive(Clone)]
struct TearingDrawer(u64, TearingFeed, Option<(TearingSource, TearingView)>);

fn tearing_feed(ctx: &egui::Context) -> TearingFeed {
    ctx.data_mut(|d| {
        let id = egui::Id::new("aurora.native-tearing.root.v1");
        if let Some(feed) = d.get_temp::<TearingFeed>(id) { return feed; }
        let feed = TearingFeed::default();
        d.insert_temp(id, feed.clone());
        feed
    })
}

impl TearingHost {
    fn select(&mut self, source: Option<TearingSource>, now: Instant) {
        if self.live(now) != source { self.sample = None; }
        self.source = source.map(|s| (now, s));
    }

    fn live(&self, now: Instant) -> Option<TearingSource> {
        self.source.filter(|(at, _)| now.checked_duration_since(*at)
            .is_some_and(|age| age < NATIVE_RENDER_FRESH)).map(|(_, s)| s)
    }

    fn record(&mut self, source: Option<TearingSource>, lane: Option<ManagedRenderLane>, now: Instant) {
        // A late poll after capability/session withdrawal cannot repopulate it.
        if self.live(now) != source || source.is_none() { self.sample = None; return; }
        let Some((source, lane)) = source.zip(lane) else { self.sample = None; return; };
        let fresh = RenderLaneSample { lane, observed_at: now };
        if matches!(tearing_view_for(source.2, fresh, now), TearingView::EnableSent | TearingView::RestoreSent) {
            if let Some((old_source, old)) = self.last_receipt
                && old_source.0 == source.0 && old_source.1 == source.1
                && (old.lane.connection_generation, old.lane.resource_generation)
                    == (lane.connection_generation, lane.resource_generation)
                && lane.sequence <= old.lane.sequence
            {
                // Duplicates can remain visible only without a break in
                // authority and only until their original sample clock expires.
                self.sample = (old_source == source && old.lane == lane
                    && self.sample.is_some_and(|s| s.lane == lane)).then_some(old);
                return;
            }
            self.last_receipt = Some((source, fresh));
        }
        self.sample = Some(fresh);
    }
}

fn after_render_proof(
    wanted: Option<TearingSource>, app: AppId, alive: bool, proven: Option<ManagedRenderScope>,
) -> Option<TearingSource> {
    wanted.filter(|(_, scope, _)| alive && scope.app_id == app && Some(*scope) == proven)
}

/// Called on the same foreground-owner tick as sync_managed_render (and None
/// on its fence). A preference, a drawer selection, or a status row alone
/// cannot acquire a connection, process identity or output generation.
pub(crate) fn select_wayland_tearing(ctx: &egui::Context, wanted: Option<TearingSource>) {
    let wanted = wanted.filter(|(login, scope, _)| {
        render_source_for(current_render_intent(ctx), *login, *scope).is_some()
    });
    tearing_feed(ctx).lock().unwrap_or_else(|e| e.into_inner()).select(wanted, Instant::now());
}

pub(crate) fn bind_wayland_tearing_drawer(root: &egui::Context, panel: &egui::Context, visit: u64) {
    let feed = tearing_feed(root);
    let display = {
        let host = feed.lock().unwrap_or_else(|e| e.into_inner());
        let now = Instant::now();
        host.live(now).map(|s| (s, host.sample.map_or(TearingView::Unconfirmed, |sample| tearing_view_for(s.2, sample, now))))
    };
    let changed = panel.data_mut(|d| {
        let id = egui::Id::new("aurora.native-tearing.drawer.v1");
        if d.get_temp::<TearingDrawer>(id).is_some_and(|old| old.0 == visit
            && std::sync::Arc::ptr_eq(&old.1, &feed) && old.2 == display) { return false; }
        d.insert_temp(id, TearingDrawer(visit, feed, display));
        true
    });
    if changed { panel.request_repaint(); }
}

pub(crate) fn unbind_wayland_tearing_drawer(panel: &egui::Context, visit: u64) {
    let removed = panel.data_mut(|d| {
        let id = egui::Id::new("aurora.native-tearing.drawer.v1");
        if !d.get_temp::<TearingDrawer>(id).is_some_and(|bound| bound.0 == visit) { return false; }
        d.remove::<TearingDrawer>(id);
        true
    });
    if removed { panel.request_repaint(); }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum TearingView { Unconfirmed, Pending, Rejected, EnableSent, RestoreSent }

/// Non-scanout QAM readback, independently bound to the current login, game
/// and (for the native drawer) the current visit and effective profile value.
pub(crate) fn wayland_tearing_view(ctx: &egui::Context, context: NativePerfContext, login: u64) -> TearingView {
    let (visit, feed) = ctx.data(|d| {
        d.get_temp::<TearingDrawer>(egui::Id::new("aurora.native-tearing.drawer.v1"))
            .map(|TearingDrawer(visit, feed, _)| (Some(visit), Some(feed)))
            .unwrap_or_else(|| (None, d.get_temp::<TearingFeed>(egui::Id::new("aurora.native-tearing.root.v1"))))
    });
    let Some(feed) = feed else { return TearingView::Unconfirmed };
    let Some(profile) = native_perf_selection_for_login(ctx, context, Some(login), visit) else { return TearingView::Unconfirmed };
    let host = feed.lock().unwrap_or_else(|e| e.into_inner());
    let now = Instant::now();
    let Some((epoch, scope, desired)) = host.live(now) else { return TearingView::Unconfirmed };
    if epoch != login || perf_owner(scope) != context || desired != profile.allow_tearing { return TearingView::Unconfirmed; }
    let Some(sample) = host.sample else { return TearingView::Unconfirmed };
    let state = tearing_view_for(desired, sample, now);
    drop(host);
    if state != TearingView::Unconfirmed {
        ctx.request_repaint_after(NATIVE_RENDER_FRESH.saturating_sub(now.saturating_duration_since(sample.observed_at)));
    }
    state
}

fn tearing_view_for(desired: bool, sample: RenderLaneSample, now: Instant) -> TearingView {
    use ManagedRenderPhase as P;
    let lane = sample.lane;
    if lane.connection_generation == 0 || lane.resource_generation == 0 || lane.request_id == 0
        || lane.target != u32::from(desired)
        || !now.checked_duration_since(sample.observed_at).is_some_and(|age| age < NATIVE_RENDER_FRESH) {
        return TearingView::Unconfirmed;
    }
    use client::ingame::wire::RenderReply::TearingHintSent;
    match (lane.phase, desired, lane.evidence) {
        // The dedicated C30 setter authenticates the full ticket before
        // exposing this reply. It proves a hint was SENT on its owned surface,
        // never physical tearing, display timing, or a direct-scanout outcome.
        (P::Observed, true, Some(TearingHintSent { submit_sequence, allow: true }))
            if submit_sequence != 0 && submit_sequence == lane.sequence => TearingView::EnableSent,
        (P::Released, false, Some(TearingHintSent { submit_sequence, allow: false }))
            if submit_sequence != 0 && submit_sequence == lane.sequence => TearingView::RestoreSent,
        (P::Requested | P::Armed, _, _) => TearingView::Pending,
        (P::Rejected, _, _) => TearingView::Rejected,
        _ => TearingView::Unconfirmed,
    }
}

#[cfg(test)]
mod w36_tearing_host_tests {
    use super::*;

    fn scope() -> ManagedRenderScope {
        ManagedRenderScope { owner: 8, app_id: 9, playing_revision: 11,
            output_generation: 12, peer_pid: 21, peer_start_ticks: 22 }
    }

    #[test]
    fn selection_expiry_revoke_and_session_switch_clear_receipts_independently_of_drawer() {
        let now = Instant::now();
        let source = (3, scope(), true);
        let mut h = TearingHost::default();
        h.select(Some(source), now);
        assert_eq!(h.live(now), Some(source));
        assert_eq!(h.live(now + NATIVE_RENDER_FRESH), None);
        let accepted = ManagedRenderLane { phase: ManagedRenderPhase::Armed, target: 1,
            connection_generation: 7, request_id: 2, resource_generation: 4, ..Default::default() };
        h.record(Some(source), Some(accepted), now);
        assert_eq!(tearing_view_for(true, h.sample.unwrap(), now), TearingView::Pending);
        let other = (3, ManagedRenderScope { output_generation: 13, ..scope() }, true);
        h.select(Some(other), now);
        assert!(h.sample.is_none());
        h.record(Some(source), Some(accepted), now);
        assert!(h.sample.is_none());
        h.select(None, now);
        h.record(Some(other), Some(accepted), now);
        assert!(h.sample.is_none());
    }

    #[test]
    fn reconnected_peer_output_or_a_dead_poll_cannot_acquire_tearing() {
        let s = scope();
        let want = Some((3, s, false));
        assert_eq!(after_render_proof(want, s.app_id, true, Some(s)), want);
        assert!(after_render_proof(want, s.app_id, false, Some(s)).is_none());
        assert!(after_render_proof(want, s.app_id + 1, true, Some(s)).is_none());
        assert!(after_render_proof(want, s.app_id, true, None).is_none());
        for bad in [ManagedRenderScope { owner: 1, ..s }, ManagedRenderScope { playing_revision: 2, ..s },
            ManagedRenderScope { output_generation: 3, ..s }, ManagedRenderScope { peer_pid: 5, ..s },
            ManagedRenderScope { peer_start_ticks: 4, ..s }] {
            assert!(after_render_proof(want, s.app_id, true, Some(bad)).is_none());
        }
    }

    fn sent(allow: bool, seq: u64) -> ManagedRenderLane {
        ManagedRenderLane { phase: if allow { ManagedRenderPhase::Observed } else { ManagedRenderPhase::Released },
            connection_generation: 5, resource_generation: 9, request_id: if allow { 12 } else { 13 },
            target: u32::from(allow), sequence: seq,
            evidence: Some(client::ingame::wire::RenderReply::TearingHintSent { submit_sequence: seq, allow }),
            received_at: None, half_rate_reason: None }
    }

    #[test]
    fn only_signed_enable_or_restore_receipt_for_nonzero_same_submit_and_target_is_visible() {
        let now = Instant::now();
        let classify = |want, lane| tearing_view_for(want, RenderLaneSample { lane, observed_at: now }, now);
        for (want, good) in [(true, TearingView::EnableSent), (false, TearingView::RestoreSent)] {
            let lane = sent(want, 7);
            assert_eq!(classify(want, lane), good);
            for bad in [ManagedRenderLane { target: u32::from(!want), ..lane },
                ManagedRenderLane { request_id: 0, ..lane }, ManagedRenderLane { connection_generation: 0, ..lane },
                ManagedRenderLane { resource_generation: 0, ..lane }, ManagedRenderLane { sequence: 8, ..lane },
                ManagedRenderLane { evidence: sent(!want, 7).evidence, ..lane },
                ManagedRenderLane { phase: sent(!want, 7).phase, ..lane }, sent(want, 0)] {
                assert_eq!(classify(want, bad), TearingView::Unconfirmed);
            }
            let unrelated = client::ingame::wire::RenderReply::Shaded {
                submit_sequence: 7, image_index: 0, fragment_width: 1, fragment_height: 2, covered_draws: 2 };
            assert_eq!(classify(want, ManagedRenderLane { evidence: Some(unrelated), ..lane }), TearingView::Unconfirmed);
            assert_eq!(classify(want, ManagedRenderLane { phase: ManagedRenderPhase::Armed, ..lane }), TearingView::Pending);
        }
    }

    #[test]
    fn duplicate_does_not_refresh_and_rollback_needs_a_strictly_newer_submit_on_same_chain() {
        let start = Instant::now();
        let source = (1, scope(), true);
        let restore = (1, scope(), false);
        let mut h = TearingHost::default();
        h.select(Some(source), start);
        h.record(Some(source), Some(sent(true, 20)), start);
        assert_eq!(tearing_view_for(true, h.sample.unwrap(), start), TearingView::EnableSent);
        let later = start + NATIVE_RENDER_FRESH;
        h.select(Some(source), later);
        h.record(Some(source), Some(sent(true, 20)), later);
        assert!(h.sample.is_none()); // no fresh proof after the lapsed source
        h.select(Some(restore), later);
        for old in [19, 20] {
            h.record(Some(restore), Some(sent(false, old)), later);
            assert!(h.sample.is_none());
        }
        h.record(Some(restore), Some(sent(false, 21)), later);
        assert_eq!(tearing_view_for(false, h.sample.unwrap(), later), TearingView::RestoreSent);
        let repeat = later + std::time::Duration::from_millis(1);
        h.record(Some(restore), Some(sent(false, 21)), repeat);
        assert_eq!(h.sample.unwrap().observed_at, later);
    }

    #[cfg(windows)]
    #[test]
    fn w44_tearing_selection_needs_current_root_login_and_scope() {
        let ctx = egui::Context::default();
        let scope = scope();
        let source = (3, scope, true);
        let intent = ManagedRenderIntent {
            scope,
            foreground_lease: (scope.owner, 1),
            half_rate: false,
            target_fps: None,
            no_frame_generation: true,
            no_external_limiter: true,
        };
        let selected = || tearing_feed(&ctx).lock().unwrap().live(Instant::now());

        select_wayland_tearing(&ctx, Some(source));
        assert_eq!(selected(), None);
        sync_managed_render(&ctx, Some((source.0, intent)));
        select_wayland_tearing(&ctx, Some(source));
        assert_eq!(selected(), Some(source));
        select_wayland_tearing(&ctx, Some((source.0 + 1, scope, true)));
        assert_eq!(selected(), None);
        let other_output = ManagedRenderScope { output_generation: scope.output_generation + 1, ..scope };
        select_wayland_tearing(&ctx, Some((source.0, other_output, true)));
        assert_eq!(selected(), None);
        let expired = Instant::now() - MANAGED_RENDER_ROOT_TTL;
        ctx.data_mut(|data| data.insert_temp(render_input_id(), (expired, (source.0, intent))));
        select_wayland_tearing(&ctx, Some(source));
        assert_eq!(selected(), None);
    }

    #[test]
    fn saved_switch_and_observed_or_released_labels_without_submit_never_confirm_a_hint() {
        let now = Instant::now();
        for desired in [false, true] {
            for phase in [ManagedRenderPhase::Observed, ManagedRenderPhase::Released] {
                let lane = ManagedRenderLane { phase, connection_generation: 7, request_id: 2,
                    resource_generation: 4, target: u32::from(desired), sequence: 3, evidence: None, received_at: Some(now), half_rate_reason: None };
                assert_eq!(tearing_view_for(desired, RenderLaneSample { lane, observed_at: now }, now), TearingView::Unconfirmed);
            }
        }
    }
}

fn cached_render_intent_at(ctx: &egui::Context, now: Instant) -> Option<HostedRenderIntent> {
    let (at, intent) = ctx.data(|d| d.get_temp::<RenderIntentStamp>(render_input_id()))?;
    now.checked_duration_since(at).filter(|&age| age < MANAGED_RENDER_ROOT_TTL)?;
    Some(intent)
}

fn current_render_intent(ctx: &egui::Context) -> Option<HostedRenderIntent> {
    let now = Instant::now();
    let source = cached_render_intent_at(ctx, now)?;
    // Only Odin/Sway publishes native ROOT intents in production. Also
    // reject a revoked worker between the last ROOT tick and this poll.
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    if !crate::odin_sway::game_scaling::render_owner_is_live(source.0, source.1, now) {
        return None;
    }
    Some(source)
}

/// Cross-context delivery may use only the still-current ROOT proof. Never get
/// a PID or birth from the selected AppID, a saved limit, or an older report.
fn render_source_for(
    source: Option<HostedRenderIntent>,
    login: u64,
    scope: ManagedRenderScope,
) -> Option<ManagedRenderIntent> {
    let (current_login, intent) = source?;
    (current_login == login && intent.scope == scope).then_some(intent)
}

fn render_feedback(ctx: &egui::Context, source: HostedRenderIntent) -> Option<RenderFeedback> {
    let report = ctx.data(|d| d.get_temp::<RenderFeedback>(render_result_id()))?;
    (render_owner(report.source) == render_owner(source)
        && report.sampled_at.elapsed() < NATIVE_RENDER_FRESH)
        .then_some(report)
}
pub(crate) fn managed_render_status(
    ctx: &egui::Context,
    scope: ManagedRenderScope,
) -> Option<ManagedRenderStatus> {
    let (login, intent) = current_render_intent(ctx)?;
    if intent.scope != scope {
        return None;
    }
    let report = render_feedback(ctx, (login, intent))?;
    let live = |s: RenderLaneSample| {
        if matches!(s.lane.phase, ManagedRenderPhase::Observed | ManagedRenderPhase::Released)
            && s.observed_at.elapsed() >= NATIVE_RENDER_FRESH
        {
            ManagedRenderLane::default()
        } else {
            s.lane
        }
    };
    let actual = report.source.1;
    let same_fg = actual.no_frame_generation == intent.no_frame_generation;
    Some(ManagedRenderStatus {
        half_rate: (same_fg && actual.half_rate == intent.half_rate)
            .then(|| live(report.half_rate)).unwrap_or_default(),
        frame_pacing: (same_fg && actual.target_fps == intent.target_fps
            && actual.no_external_limiter == intent.no_external_limiter)
            .then(|| live(report.frame_pacing)).unwrap_or_default(),
    })
}

/// Deliver independently to each target view. NativePerfUi owns the per-view,
/// per-feature acceptance watermark, not the producer's last status. An
/// unmounted/uninitialized view cannot acknowledge evidence for another view.
pub(crate) fn publish_managed_render_feedback(
    root: &egui::Context, target: &egui::Context, login: u64, visit: Option<u64>, selected: ManagedRenderIntent,
) {
    let context = perf_owner(selected.scope);
    let Some(view) = native_perf_selection_for_login(target, context, Some(login), visit) else { return };
    let Some(selected) = render_source_for(current_render_intent(root), login, selected.scope)
        .filter(|current| current.foreground_lease == selected.foreground_lease)
    else {
        retire_native_feedback(target, selected.scope);
        return;
    };
    let Some(report) = render_feedback(root, (login, selected)) else {
        let _ = publish_native_half_rate_at(target, context, None);
        // The authenticated foreground still exists. No Vulkan report is not
        // a pacing success, nor is it permission to invent a process identity.
        let _ = publish_native_frame_limit_scope(target, selected, login, visit, None);
        return;
    };
    let actual = report.source.1;
    let same_fg = selected.no_frame_generation == actual.no_frame_generation;

    // An independently selected lane can change before the next ROOT poll.
    // Keep the unchanged sibling and never relabel a ticket from the old choice.
    if view.half_rate_shading != selected.half_rate
        || actual.half_rate != selected.half_rate
        || !same_fg
    {
        let _ = publish_native_half_rate_at(target, context, None);
    } else {
        let lane = report.half_rate;
        let value = native_feedback(
            selected.scope, lane.lane, selected.half_rate, u32::from(selected.half_rate), true,
        ).map(|f| (f, lane.observed_at));
        // The consumer suppresses an expired sequence without retiring its
        // whole live ticket, so a genuinely later sequence can still be shown.
        let _ = publish_native_half_rate_observation_at(target, context, value, lane.lane.half_rate_reason);
    }

    let pacing = if view.fps_limit.as_u32() == selected.target_fps
        && actual.target_fps == selected.target_fps
        && actual.no_external_limiter == selected.no_external_limiter
        && same_fg
    {
        FpsLimit::ALL.into_iter().find(|f| f.as_u32() == selected.target_fps).and_then(|fps| {
            let lane = report.frame_pacing;
            native_feedback(selected.scope, lane.lane, fps, fps.as_u32().unwrap_or(0), false)
                .map(|f| (f, lane.observed_at))
        })
    } else { None };
    let _ = publish_native_frame_limit_scope(target, selected, login, visit, pacing);
}

fn write_render_status(
    ctx: &egui::Context,
    wanted: Option<HostedRenderIntent>,
    value: Option<(ManagedRenderScope, ManagedRenderStatus)>,
) {
    let value = wanted.zip(value).filter(|((_, intent), (scope, _))| intent.scope == *scope);
    // A foreground can be published without a Vulkan report. Track that owner
    // separately so a lost/replaced intent also retires the no-report path.
    let key = wanted.map(render_owner);
    let retired = ctx.data_mut(|d| {
        let id = egui::Id::new("aurora.native-render.v1.projected-source");
        let old = d.get_temp::<RenderOwner>(id);
        if old != key {
            if let Some(key) = key { d.insert_temp(id, key); }
            else { d.remove::<RenderOwner>(id); }
        }
        old.filter(|&old| key != Some(old))
    });
    if let Some((_, scope, _)) = retired { retire_native_feedback(ctx, scope); }
    ctx.data_mut(|d| {
        if let Some((source, (_, status))) = value {
            d.insert_temp(render_result_id(), RenderFeedback::observe(source, status, Instant::now()));
        } else {
            d.remove::<RenderFeedback>(render_result_id());
        }
    });
    if let Some((login, intent)) = wanted {
        publish_managed_render_feedback(ctx, ctx, login, None, intent);
    }
}

#[cfg(test)]
mod w20_native_render_delivery_tests {
    use super::*;
    use client::ingame::wire::RenderReply;

    #[test]
    fn uiw35_limit_source_needs_current_root_login_launch_peer_and_output_even_without_vk() {
        let ctx = egui::Context::default();
        let scope = ManagedRenderScope { owner: 8, app_id: 9, playing_revision: 11, output_generation: 12,
            peer_pid: 14, peer_start_ticks: 15 };
        let intent = ManagedRenderIntent { scope, foreground_lease: (8, 13), half_rate: false,
            target_fps: Some(40), no_frame_generation: true, no_external_limiter: true };
        let prove = |login, scope| {
            render_source_for(cached_render_intent_at(&ctx, Instant::now()), login, scope)
        };
        sync_managed_render(&ctx, Some((3, intent)));
        write_render_status(&ctx, Some((3, intent)), None);
        assert!(render_feedback(&ctx, (3, intent)).is_none());
        assert_eq!(prove(3, scope), Some(intent));
        assert!(prove(4, scope).is_none());
        for wrong in [ManagedRenderScope { owner: 99, ..scope }, ManagedRenderScope { app_id: 99, ..scope },
            ManagedRenderScope { playing_revision: 99, ..scope }, ManagedRenderScope { output_generation: 99, ..scope },
            ManagedRenderScope { peer_pid: 99, ..scope }, ManagedRenderScope { peer_start_ticks: 99, ..scope }] {
            assert!(prove(3, wrong).is_none());
        }
        let at = Instant::now();
        let release = ManagedRenderLane { phase: ManagedRenderPhase::Released, connection_generation: 5,
            resource_generation: 6, request_id: 7, received_at: Some(at), ..Default::default() };
        let first_read = RenderLaneSample::observe(release, at + NATIVE_RENDER_FRESH);
        assert_eq!(first_read.observed_at, at);
        assert_eq!(native_feedback(scope, release, false, 0, true).map(|f| f.phase),
            Some(NativePerfPhase::Restored));
        let stale = ManagedRenderLane { received_at: at.checked_sub(NATIVE_RENDER_FRESH), ..release };
        assert!(native_feedback(scope, stale, false, 0, true).is_none());
        assert_eq!(RenderLaneSample::observe(ManagedRenderLane { received_at: None, ..release }, at)
            .lane.phase, ManagedRenderPhase::Unavailable);
        sync_managed_render(&ctx, None);
        write_render_status(&ctx, None, None);
        assert!(prove(3, scope).is_none());
    }

    #[test]
    fn source_clocks_follow_independent_validated_sequences() {
        let scope = ManagedRenderScope {
            owner: 1, app_id: 2, playing_revision: 3, output_generation: 4,
            peer_pid: 5, peer_start_ticks: 6,
        };
        let intent = ManagedRenderIntent {
            scope, foreground_lease: (10, 15), half_rate: true, target_fps: Some(60),
            no_frame_generation: true, no_external_limiter: true,
        };
        let now = Instant::now();
        let shade = ManagedRenderLane {
            connection_generation: 7, resource_generation: 8, request_id: 9,
            phase: ManagedRenderPhase::Observed, target: 1, sequence: 20, received_at: Some(now), half_rate_reason: None,
            evidence: Some(RenderReply::Shaded {
                submit_sequence: 20, image_index: 0, fragment_width: 1,
                fragment_height: 2, covered_draws: 2,
            }),
        };
        let paced = |sequence, wait| ManagedRenderLane {
            request_id: 10, target: 60, sequence,
            evidence: Some(RenderReply::Paced {
                present_sequence: sequence, target_fps: 60, waited_ns: wait,
                interval_ns: 16_666_667, present_result: 0, call_duration_ns: 15,
                per_chain_result: Some(0),
            }),
            ..shade
        };
        assert_eq!(native_feedback(scope, shade, true, 1, true).map(|f| f.phase),
            Some(NativePerfPhase::Partial { sequence: 20 }));
        assert!(native_feedback(scope, shade, FpsLimit::Fps60, 60, false).is_none());
        assert!(native_feedback(scope, paced(24, 0), FpsLimit::Fps60, 60, false).is_none());
        assert_eq!(native_feedback(scope, paced(24, 4), FpsLimit::Fps60, 60, false).map(|f| f.phase),
            Some(NativePerfPhase::Applied { sequence: 24 }));

        let later = now + NATIVE_RENDER_FRESH;
        let next = RenderFeedback::observe((11, intent), ManagedRenderStatus {
            half_rate: shade,
            frame_pacing: ManagedRenderLane { received_at: Some(later), ..paced(25, 6) },
        }, later);
        // The first read after re-opening or a delayed ROOT poll cannot stamp
        // the old draw with a current time, even if no cached report exists.
        assert_eq!(next.half_rate.observed_at, now);
        assert_eq!(next.frame_pacing.observed_at, later);
        assert_eq!(next.half_rate.lane.request_id, 9);

        let ctx = egui::Context::default();
        sync_managed_render(&ctx, Some((11, intent)));
        write_render_status(&ctx, Some((11, intent)), Some((scope, ManagedRenderStatus {
            half_rate: shade, frame_pacing: paced(24, 4),
        })));
        assert!(render_feedback(&ctx, (11, intent)).is_some());
        let replacement = ManagedRenderIntent { foreground_lease: (11, 15), ..intent };
        assert!(render_feedback(&ctx, (11, replacement)).is_none());
        sync_managed_render(&ctx, Some((11, replacement)));
        assert!(render_feedback(&ctx, (11, intent)).is_none());
        assert!(cached_render_intent_at(&ctx, Instant::now() + MANAGED_RENDER_ROOT_TTL).is_none());
    }
}

/// The renderer's verified successful-present API intervals, not panel scanout.
#[derive(Default)]
struct HudPresentHistory {
    // Absolute proof expiry, never a TTL measured from read or paint.
    until: Option<Instant>,
    scope: Option<ManagedRenderScope>,
    stream: Option<(u64, u64)>,
    high: u64,
    frames: crate::bigpicture::perf_hud_layout::FrametimeRing,
}

impl HudPresentHistory {
    fn update_timed(&mut self, scope: Option<ManagedRenderScope>, sample: Option<(crate::ingame::PresentIntervals, Instant)>) -> bool {
        let incoming = sample.as_ref().map(|(_, until)| *until);
        let changed = self.update(scope, sample.map(|(batch, _)| batch));
        self.until = if self.frames.is_empty() { None } else if changed { incoming }
            else { self.until.zip(incoming).map(|(a,b)| a.min(b)) };
        changed
    }

    // Return a one-shot delay for ROOT. Only a genuine newer packet may
    // extend the absolute deadline. A stale graph clears once, keeping high.
    fn expiry(&mut self, now: Instant, fps_delay: Option<Duration>) -> (Option<Duration>, bool) {
        let visible = !self.frames.is_empty();
        let curve = self.until.filter(|_| visible).and_then(|end| end.checked_duration_since(now))
            .filter(|d| !d.is_zero());
        let expired = visible && curve.is_none();
        if expired { self.frames.clear(); self.until = None; }
        (fps_delay.into_iter().chain(curve).min(), expired)
    }

    fn service_expiry(&mut self, now: Instant, fps_delay: Option<Duration>, fps_expired: bool,
                      repaint_root: impl FnOnce(Duration), wake_hook: impl FnOnce()) {
        let (next, curve_expired) = self.expiry(now, fps_delay);
        if let Some(delay) = next { repaint_root(delay); }
        if curve_expired || fps_expired { wake_hook(); }
    }

    fn clear(&mut self) {
        self.until = None;
        self.scope = None;
        self.stream = None;
        self.high = 0;
        self.frames.clear();
    }

    /// Retain a watermark across a temporary loss of freshness, but never
    /// retain the visible graph. Re-reading that same packet cannot revive it.
    fn update(&mut self, scope: Option<ManagedRenderScope>, packet: Option<crate::ingame::PresentIntervals>) -> bool {
        let was_visible = !self.frames.is_empty();
        let entering = self.scope != scope;
        if entering {
            self.clear();
            self.scope = scope;
        }
        let Some((_, batch)) = scope.zip(packet) else {
            self.frames.clear();
            return was_visible;
        };
        let n = batch.intervals_us.len();
        if batch.connection_generation == 0 || batch.chain_generation == 0
            || n == 0 || n > client::ingame::wire::PRESENT_CAP || batch.last_sequence <= n as u64
            || batch.intervals_us.iter().any(|&us| us == 0 || us >= client::ingame::wire::PRESENT_TTL_US)
        {
            self.frames.clear();
            return was_visible;
        }
        let stream = (batch.connection_generation, batch.chain_generation);
        if self.stream != Some(stream) {
            self.stream = Some(stream);
            self.frames.clear();
            self.high = 0;
        }
        let first = batch.last_sequence - n as u64 + 1;
        if first <= self.high { return false; } // duplicate, overlap, or out of order
        if self.high.checked_add(1) != Some(first) {
            self.frames.clear(); // no invented line across an observation gap
        }
        self.high = batch.last_sequence;
        // The first cached packet may predate this visit (Off -> L4 on the same
        // launch). Fence it; only the next fresh window may paint.
        if entering { return was_visible; }
        for us in batch.intervals_us {
            self.frames.push(us as f32 / 1000.0);
        }
        true
    }
}

type ScopedHookSample = (ManagedGameHudKey, Instant, u32);
type ScopedLayerPresent = (ManagedGameHudKey, PerfOverlayLevel, u64);
const MANAGED_HUD_HOOK_WINDOW: Duration = Duration::from_millis(1100);

#[derive(Clone, Copy, PartialEq, Eq)]
struct HudHookStream {
    scope: ManagedRenderScope,
    connection: u64,
    chain: u64,
}

#[derive(Default)]
struct ManagedGameHud {
    // The foreground/output host owns this grant; a live hook alone is not authorization.
    path: Option<ManagedGameHudPath>,
    key: Option<ManagedGameHudKey>,
    level: Option<PerfOverlayLevel>,
    permitted: bool,
    hook_sample: Option<ScopedHookSample>,
    hook_sample_floor: Option<Instant>,
    hook_stream: Option<HudHookStream>,
    layer_presented: Option<ScopedLayerPresent>,
}

impl ManagedGameHud {
    fn selection(&self, key: ManagedGameHudKey, hook_bound: bool)
        -> Option<(PerfOverlayLevel, ManagedGameHudPath)>
    {
        let level = self.level?;
        let path = self.path?;
        let live_path = if hook_bound { ManagedGameHudPath::Hook } else { ManagedGameHudPath::NativeLayer };
        (path == live_path && self.key == Some(key) && self.permitted && level.is_visible())
            .then_some((level, path))
    }

    fn hook_fps(&self, key: ManagedGameHudKey, now: Instant) -> Option<(u32, std::time::Duration)> {
        let (owner, at, fps) = self.hook_sample?;
        let age = now.checked_duration_since(at)?;
        (owner == key && age < MANAGED_HUD_SAMPLE_MAX_AGE && fps > 0).then_some((fps, age))
    }

    fn retire_hook_rate(&mut self, now: Instant) {
        self.hook_sample = None;
        // Reuse the existing admission window after a scope rotation; the
        // legacy FPS payload has no per-sample connection or chain stamp.
        self.hook_sample_floor = now.checked_add(MANAGED_HUD_HOOK_WINDOW);
    }

    fn observe_hook_stream(&mut self, next: HudHookStream, now: Instant) -> bool {
        let key = ManagedGameHudKey { app_id: next.scope.app_id,
            launch_revision: next.scope.playing_revision, output_generation: next.scope.output_generation };
        if next.connection == 0 || next.chain == 0 || self.selection(key, true).is_none() {
            return false;
        }
        if self.hook_stream.replace(next).is_none_or(|old| old == next) { return false; }

        self.retire_hook_rate(now);
        true
    }

    fn retire_evidence(&mut self) {
        self.retire_hook_rate(Instant::now());
        self.hook_stream = None;
        self.layer_presented = None;
    }
}

// An application-owned non-Steam HUD can only use the native passive
// surface. No ingame Steam hook, FPS sample, synthetic AppID or capture
// authority is borrowed. Its own generation/first-frame receipt is separate.
const SHORTCUT_HUD_FRESH: Duration = Duration::from_millis(600);
#[derive(Default)]
struct ManagedShortcutHud {
    key: Option<ManagedShortcutHudKey>,
    level: Option<PerfOverlayLevel>,
    checked_at: Option<Instant>,
    presented: Option<(ManagedShortcutHudKey, PerfOverlayLevel, u64)>,
}
impl ManagedShortcutHud {
    fn sync(&mut self, key: Option<ManagedShortcutHudKey>, level: Option<PerfOverlayLevel>,
        permitted: bool, now: Instant) -> bool {
        let key = key.filter(|key| permitted && key.valid());
        let level = level.filter(|level| key.is_some() && level.is_visible());
        let key = key.filter(|_| level.is_some());
        let changed = (self.key, self.level) != (key, level)
            || (self.key.is_some() && self.checked_at.is_none_or(|at| now.checked_duration_since(at).is_none_or(|age| age > SHORTCUT_HUD_FRESH)));
        if changed { self.presented = None; }
        self.key = key;
        self.level = level;
        self.checked_at = key.map(|_| now);
        changed
    }
    fn selection(&self, key: ManagedShortcutHudKey, now: Instant) -> Option<PerfOverlayLevel> {
        let age = now.checked_duration_since(self.checked_at?)?;
        (self.key == Some(key) && key.valid() && age <= SHORTCUT_HUD_FRESH).then_some(self.level?).filter(|level| level.is_visible())
    }
    fn note(&mut self, key: ManagedShortcutHudKey, level: PerfOverlayLevel, seq: u64, now: Instant) {
        if seq != 0 && self.selection(key, now) == Some(level)
            && self.presented.is_none_or(|(_, _, old)| seq > old) {
            self.presented = Some((key, level, seq));
        }
    }
    #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
    fn retire_presentation(&mut self, key: ManagedShortcutHudKey, level: PerfOverlayLevel) {
        if self.presented.is_some_and(|(owner, shown, _)| owner == key && shown == level) {
            self.presented = None;
        }
    }
    fn receipt(&self, key: ManagedShortcutHudKey, now: Instant) -> Option<ManagedGameHudReceipt> {
        let level = self.selection(key, now)?;
        Some(ManagedGameHudReceipt { path: ManagedGameHudPath::NativeLayer, effective_level: level,
            presented_sequence: self.presented.filter(|(k, l, _)| *k == key && *l == level).map(|(_, _, seq)| seq),
            sample_age: None })
    }
}

#[cfg(test)]
mod w33_shortcut_hud_receipt_tests {
    use super::*;
    fn key() -> ManagedShortcutHudKey {
        ManagedShortcutHudKey { owner: 7, launch_epoch: 8, shortcut: egui::Id::new("synthetic"),
            serial: 9, pid: 500, start_ticks: 11, window: 12, workspace: 13,
            compositor_pid: 600, compositor_birth: 14, output_activation: 15, output_generation: 16 }
    }
    #[test]
    fn m28o_shortcut_empty_frame_retires_exact_receipt_without_changing_selection() {
        let mut hud = ManagedShortcutHud::default();
        let k = key();
        let level = PerfOverlayLevel::HorizontalBar;
        let now = Instant::now();
        assert!(hud.sync(Some(k), Some(level), true, now));
        hud.note(k, level, 5, now);
        hud.retire_presentation(ManagedShortcutHudKey { output_generation: 24, ..k }, level);
        hud.retire_presentation(k, PerfOverlayLevel::FullVertical);
        assert_eq!(hud.receipt(k, now).unwrap().presented_sequence, Some(5));
        hud.retire_presentation(k, level);
        assert_eq!(hud.selection(k, now), Some(level));
        assert_eq!(hud.receipt(k, now).unwrap().presented_sequence, None);
        hud.note(k, level, 6, now);
        assert_eq!(hud.receipt(k, now).unwrap().presented_sequence, Some(6));
        assert!(hud.receipt(k, now + Duration::from_secs(1)).is_none());
    }

    #[test]
    fn w33_shortcut_hud_exact_level_output_launch_and_presentation_only() {
        let mut hud = ManagedShortcutHud::default();
        let k = key();
        let l = PerfOverlayLevel::HorizontalBar;
        let now = Instant::now();
        assert!(hud.sync(Some(k), Some(l), true, now));
        assert!(hud.receipt(k, now).unwrap().presented_sequence.is_none());
        for wrong in [ManagedShortcutHudKey { serial: 10, ..k },
            ManagedShortcutHudKey { start_ticks: 12, ..k },
            ManagedShortcutHudKey { window: 99, ..k },
            ManagedShortcutHudKey { output_activation: 18, ..k },
            ManagedShortcutHudKey { output_generation: 19, ..k }] {
            hud.note(wrong, l, 4, now);
            assert!(hud.receipt(wrong, now).is_none());
        }
        hud.note(k, l, 0, now);
        assert!(hud.receipt(k, now).unwrap().presented_sequence.is_none());
        hud.note(k, l, 5, now);
        hud.note(k, l, 4, now);
        assert_eq!(hud.receipt(k, now).unwrap().presented_sequence, Some(5));
        let late = now + Duration::from_secs(1);
        assert!(hud.receipt(k, late).is_none());
        hud.sync(Some(k), Some(l), true, late);
        assert!(hud.receipt(k, late).unwrap().presented_sequence.is_none());
        hud.sync(Some(k), Some(l), false, late);
        hud.note(k, l, 6, now);
        assert!(hud.receipt(k, now).is_none());
        let next = ManagedShortcutHudKey { serial: 10, ..k };
        hud.sync(Some(next), Some(l), true, now);
        hud.note(k, l, 7, now);
        assert!(hud.receipt(next, now).unwrap().presented_sequence.is_none());
        hud.sync(Some(next), None, true, now);
        assert!(hud.receipt(next, now).is_none());
    }
}

#[cfg(test)]
mod w15_managed_game_hud_tests {
    use super::*;

    fn key() -> ManagedGameHudKey {
        ManagedGameHudKey { app_id: 7, launch_revision: 19, output_generation: 2 }
    }

    #[test]
    fn uiw15_policy_off_through_four_levels_then_off_never_uses_legacy_counter() {
        let expected = key();
        let mut state = ManagedGameHud { key: Some(expected), permitted: true, ..Default::default() };
        assert!(state.selection(expected, true).is_none());
        for level in PerfOverlayLevel::ALL.into_iter().chain([PerfOverlayLevel::Off]) {
            state.level = Some(level);
            for (path, bound) in [(ManagedGameHudPath::Hook, true), (ManagedGameHudPath::NativeLayer, false)] {
                state.path = Some(path);
                assert_eq!(state.selection(expected, bound), level.is_visible().then_some((level, path)));
                assert!(state.selection(expected, !bound).is_none());
            }
        }
        state.level = Some(PerfOverlayLevel::FullVertical);
        state.permitted = false;
        assert!(state.selection(expected, true).is_none());
        assert!(state.selection(expected, false).is_none());
    }

    #[test]
    fn uiw15_same_app_relaunch_output_switch_and_retirement_hide_stale_evidence() {
        let owner = key();
        let now = Instant::now();
        let mut state = ManagedGameHud {
            key: Some(owner), level: Some(PerfOverlayLevel::HorizontalBar), permitted: true,
            hook_sample: Some((owner, now, 60)), layer_presented: Some((owner, PerfOverlayLevel::HorizontalBar, 2)),
            ..Default::default()
        };
        assert_eq!(state.hook_fps(owner, now).map(|(fps, _)| fps), Some(60));
        assert!(state.hook_fps(owner, now + MANAGED_HUD_SAMPLE_MAX_AGE).is_none());
        for other in [ManagedGameHudKey { launch_revision: 20, ..owner },
            ManagedGameHudKey { output_generation: 3, ..owner }]
        {
            assert!(state.selection(other, true).is_none());
            assert!(state.hook_fps(other, now).is_none());
        }
        state.retire_evidence();
        assert!(state.layer_presented.is_none());
        assert!(state.hook_fps(owner, now).is_none());
    }

    #[test]
    fn uiw35_path_switch_revokes_same_app_key_and_never_reuses_a_native_receipt() {
        let ctx = egui::Context::default();
        let mut overlay = Overlay::new(&ctx);
        let key = key();
        let level = PerfOverlayLevel::FullVertical;
        overlay.game = Some((key.app_id, Instant::now()));
        overlay.enabled = true;
        overlay.set_managed_game_hud_path(&ctx, Some(ManagedGameHudPath::NativeLayer));
        overlay.sync_managed_game_hud(&ctx, Some(key), Some(level), true);
        overlay.note_managed_game_hud_layer_presented(key, level, 17);
        assert_eq!(overlay.managed_game_hud_receipt(key).unwrap().presented_sequence, Some(17));
        assert!(overlay.managed_game_hud.selection(key, true).is_none());
        // The renderer attachment withdraws the binding even if AppID is unchanged.
        overlay.sync_managed_game_hud(&ctx, None, None, false);
        overlay.set_managed_game_hud_path(&ctx, Some(ManagedGameHudPath::Hook));
        assert!(overlay.managed_game_hud.selection(key, true).is_none());
        overlay.sync_managed_game_hud(&ctx, Some(key), Some(level), true);
        assert_eq!(overlay.managed_game_hud.selection(key, true), Some((level, ManagedGameHudPath::Hook)));
        assert!(overlay.managed_game_hud_layer(key).is_none());
        overlay.set_managed_game_hud_path(&ctx, Some(ManagedGameHudPath::NativeLayer));
        assert!(overlay.managed_game_hud_receipt(key).is_none());
        overlay.sync_managed_game_hud(&ctx, Some(key), Some(level), true);
        assert_eq!(overlay.managed_game_hud_receipt(key).unwrap().presented_sequence, None);
        overlay.renderer_boundary();
        assert!(overlay.managed_game_hud_receipt(key).is_none());
    }

    fn managed_readback_test_frame<R>(
        ctx: &egui::Context,
        textures: &mut crate::test_textures::FrameTextures,
        ppp: f32,
        paint: impl FnMut(&egui::Context, Rect) -> R,
    ) -> (R, egui::FullOutput) {
        managed_readback_test_frame_in(ctx, textures, ppp, vec2(1600.0, 1000.0), paint)
    }

    fn managed_readback_test_frame_in<R>(
        ctx: &egui::Context, textures: &mut crate::test_textures::FrameTextures,
        ppp: f32, size: egui::Vec2, mut paint: impl FnMut(&egui::Context, Rect) -> R,
    ) -> (R, egui::FullOutput) {
        let viewport = Rect::from_min_size(Pos2::ZERO, size);
        let mut raw = egui::RawInput { screen_rect: Some(viewport), ..Default::default() };
        raw.viewports.entry(egui::ViewportId::ROOT).or_default().native_pixels_per_point = Some(ppp);
        let mut value = None;
        let mut out = ctx.run_ui(raw, |ui| {
            value = Some(paint(ui.ctx(), ui.ctx().content_rect()));
        });
        textures.finish(&mut out);
        (value.expect("HUD test pass executed"), out)
    }

    #[test]
    fn w53_m34f_managed_hud_saved_corners_survive_hook_native_route_return() {
        // Keep the measured fixture independent of language left by other UI tests.
        crate::builtin::with_language(i18n::Lang::English, check_managed_hud_corner_return);
    }

    // Inspect the actual visible glyph and its tessellated brush, not a model flag.
    fn assert_managed_hud_ink(ctx: &egui::Context, out: &egui::FullOutput, panel: Rect,
        reading: &str, expected: Color32) {
        let reading: Vec<_> = out.shapes.iter().filter(|s| matches!(&s.shape, egui::Shape::Text(t)
            if t.galley.job.text == reading && s.shape.visual_bounding_rect()
                .intersect(s.clip_rect).intersect(panel).is_positive())).cloned().collect();
        assert_eq!(reading.len(), 1, "exactly one visible current reading");
        let meshes = ctx.tessellate(reading, out.pixels_per_point);
        assert!(meshes.iter().any(|p| matches!(&p.primitive, egui::epaint::Primitive::Mesh(mesh)
            if mesh.vertices.iter().any(|v| v.color == expected))),
            "reading must submit the expected glyph color {expected:?}");
    }

    fn check_managed_hud_corner_return() {
        use crate::bigpicture::perf_hud_layout::{HudCorner, PerfHudSnapshot};
        use crate::builtin::settings::FpsCorner;
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let mut picture = crate::bigpicture::BigPicture::default();
        picture.seed_perf_hud_accessibility(100, true);
        let snap = PerfHudSnapshot { native_fps: Some(60.0), ..Default::default() };
        let original = key();
        let resumed = ManagedGameHudKey { output_generation: original.output_generation + 1, ..original };
        let mut overlay = Overlay::native_hud_fixture();
        overlay.game = Some((original.app_id, Instant::now()));
        let wide = vec2(1600.0, 1000.0);
        let narrow = vec2(240.0, 400.0);
        for (level, saved, anchor, size) in [
            (PerfOverlayLevel::FpsOnly, FpsCorner::BottomRight, HudCorner::BottomRight, wide),
            (PerfOverlayLevel::FpsOnly, FpsCorner::TopRight, HudCorner::TopRight, wide),
            (PerfOverlayLevel::FpsOnly, FpsCorner::Off, HudCorner::TopLeft, wide),
            (PerfOverlayLevel::HorizontalBar, FpsCorner::BottomRight, HudCorner::TopLeft, wide),
            (PerfOverlayLevel::HorizontalBar, FpsCorner::BottomRight, HudCorner::TopLeft, narrow),
            (PerfOverlayLevel::FpsOnly, FpsCorner::BottomLeft, HudCorner::BottomLeft, wide),
            (PerfOverlayLevel::FpsOnly, FpsCorner::TopLeft, HudCorner::TopLeft, wide),
        ] {
            let mut previous = None;
            for (path, key, high) in [
                (ManagedGameHudPath::NativeLayer, original, false),
                (ManagedGameHudPath::NativeLayer, original, true),
                (ManagedGameHudPath::NativeLayer, original, true),
                (ManagedGameHudPath::Hook, original, true),
                (ManagedGameHudPath::Hook, original, false),
                (ManagedGameHudPath::NativeLayer, resumed, false),
                (ManagedGameHudPath::NativeLayer, resumed, true),
            ] {
                let bound = path == ManagedGameHudPath::Hook;
                overlay.set_managed_game_hud_path(&ctx, Some(path));
                overlay.sync_managed_game_hud(&ctx, Some(key), Some(level), true);
                let launch = (key.app_id, key.launch_revision);
                let ((draw, viewport), out) = managed_readback_test_frame_in(&ctx, &mut textures, 1.0, size,
                    |ctx, viewport| {
                        let draw = if bound {
                            overlay.managed_game_hud.selection(key, true).and_then(|(level, _)| {
                                paint_hook_perf_panel(ctx, &mut picture, level, &snap,
                                    managed_hud_appearance(level, saved, high), launch, [None; 2])
                            })
                        } else {
                            crate::bigpicture::publish_passive_hud_text_factor(ctx,
                                picture.committed_perf_hud_text_factor());
                            overlay.paint_managed_game_hud_layer_with_snapshot(key, ctx,
                                managed_hud_appearance(level, saved, high), |_, _| snap.clone())
                        };
                        (draw, viewport)
                    });
                let draw = draw.expect("authorized managed route must paint");
                let panel = draw.panel_rect;
                let background = Color32::from_rgba_unmultiplied(12, 16, 22, 212);
                let painted: Vec<_> = out.shapes.iter().filter_map(|s| match &s.shape {
                    egui::Shape::Rect(r) if r.fill == background => Some(r.rect.intersect(s.clip_rect)),
                    _ => None,
                }).collect();
                assert_eq!(painted, [panel], "only the current route may paint a backing");
                let expected = if high && level == PerfOverlayLevel::FpsOnly {
                    Color32::from_rgb(0x4A, 0xFF, 0x4A)
                } else {
                    Color32::from_rgb(104, 224, 146) // normal tone for 60 FPS
                };
                assert_managed_hud_ink(&ctx, &out, panel, "60", expected);
                assert!(out.shapes.iter().any(|s| matches!(&s.shape, egui::Shape::Text(_))));
                assert!(viewport.contains_rect(panel));
                assert_eq!(managed_hud_corner(level, saved), anchor);
                if level == PerfOverlayLevel::HorizontalBar {
                    let margin = (14.0 * draw.scale).round();
                    assert_eq!(panel.min, viewport.min + vec2(margin, margin));
                    if size == narrow {
                        // A wrapped bar still needs its full top lane.
                        assert!(panel.top() < viewport.center().y && panel.width() > viewport.width() * 0.9);
                        assert!(draw.rows.len() > 1);
                    } else {
                        // On a wide surface the game stays visible beyond the measured row.
                        assert_eq!(draw.rows.len(), 1);
                        assert!(panel.right() < viewport.center().x);
                    }
                } else {
                    assert_eq!(panel.center().x > viewport.center().x,
                        matches!(anchor, HudCorner::TopRight | HudCorner::BottomRight));
                    assert_eq!(panel.center().y > viewport.center().y,
                        matches!(anchor, HudCorner::BottomLeft | HudCorner::BottomRight));
                }
                if let Some(previous) = previous { assert_eq!(panel, previous); }
                previous = Some(panel);
            }
            assert!(overlay.managed_game_hud_layer(original).is_none(), "old output may not repaint");
        }
        for (key, level, permitted) in [
            (None, Some(PerfOverlayLevel::FpsOnly), true),
            (Some(resumed), Some(PerfOverlayLevel::FpsOnly), false),
            (Some(resumed), Some(PerfOverlayLevel::Off), true),
        ] {
            overlay.set_managed_game_hud_path(&ctx, Some(ManagedGameHudPath::NativeLayer));
            overlay.sync_managed_game_hud(&ctx, key, level, permitted);
            let mut sampled = false;
            let (draw, out) = managed_readback_test_frame(&ctx, &mut textures, 1.0, |ctx, _| {
                overlay.paint_managed_game_hud_layer_with_snapshot(resumed, ctx,
                    managed_hud_appearance(PerfOverlayLevel::FpsOnly, FpsCorner::BottomRight, true),
                    |_, _| { sampled = true; snap.clone() })
            });
            assert!(draw.is_none() && !sampled);
            assert!(!out.shapes.iter().any(|s| matches!(&s.shape, egui::Shape::Text(_))));
        }
        // A new title cannot paint the previous lease or borrow its known FPS.
        let next = ManagedGameHudKey { app_id: original.app_id + 1, ..resumed };
        overlay.game = Some((next.app_id, Instant::now()));
        let level = PerfOverlayLevel::FpsOnly;
        overlay.set_managed_game_hud_path(&ctx, Some(ManagedGameHudPath::NativeLayer));
        overlay.sync_managed_game_hud(&ctx, Some(next), Some(level), true);
        let face = managed_hud_appearance(level, FpsCorner::BottomRight, true);
        let ((stale, draw), out) = managed_readback_test_frame(&ctx, &mut textures, 1.0, |ctx, _| {
            (overlay.paint_managed_game_hud_layer_with_snapshot(resumed, ctx, face, |_, _| snap.clone()),
             overlay.paint_managed_game_hud_layer_with_snapshot(next, ctx, face, |_, _| Default::default()))
        });
        assert!(stale.is_none());
        assert_managed_hud_ink(&ctx, &out, draw.unwrap().panel_rect, "--", Color32::from_rgb(160, 172, 188));
    }

    #[test]
    fn w53_m34f_hook_perf_reads_committed_text_in_its_pass_with_and_without_menu() {
        use crate::bigpicture::perf_hud_layout::PerfHudSnapshot;
        use crate::builtin::settings::FpsCorner;
        let hook = egui::Context::default();
        let native = egui::Context::default();
        ui::install_fonts(&hook);
        ui::install_fonts(&native);
        let mut hook_textures = crate::test_textures::FrameTextures::default();
        let mut native_textures = crate::test_textures::FrameTextures::default();
        let mut picture = crate::bigpicture::BigPicture::default();
        let snap = PerfHudSnapshot { native_fps: Some(64.0), ..Default::default() };
        let launch = (7, 19);
        let corner = FpsCorner::TopRight;
        for lang in [i18n::Lang::English, i18n::Lang::SimplifiedChinese] {
            crate::builtin::with_language(lang, || {
                for (automatic, ppp) in [(true, 1.42), (false, 1.2)] {
                    for level in [PerfOverlayLevel::DetailVertical, PerfOverlayLevel::FullVertical] {
                        let mut normal = None;
                        for text_pct in [100, 150] {
                            picture.seed_perf_hud_accessibility(text_pct, automatic);
                            let (n, _) = managed_readback_test_frame(&native, &mut native_textures, ppp, |ctx, _| {
                                crate::bigpicture::publish_passive_hud_text_factor(ctx,
                                    picture.committed_perf_hud_text_factor());
                                paint_native_managed_perf_panel(ctx, level, &snap, managed_hud_appearance(level, corner, false), launch)
                            });
                            let n = n.expect("native render");
                            let preview_pct = if text_pct == 100 { 150 } else { 100 };
                            let ((h, footer, preview), out) = managed_readback_test_frame(&hook, &mut hook_textures, ppp,
                                |ctx, _| {
                                    use crate::bigpicture::steam_ui::settings_paint;
                                    settings_paint::publish_settings_text_preview(ctx, Some(preview_pct));
                                    (paint_hook_perf_panel(ctx, &mut picture, level, &snap,
                                        managed_hud_appearance(level, corner, false), launch, [None; 2]),
                                        crate::shell::steam_footer_safe_rect(ctx), settings_paint::settings_text_scale_pct(ctx))
                                });
                            let h = h.expect("passive Hook render");
                            assert_eq!(preview, preview_pct, "fixture supplied the opposite live Settings preview");
                            assert!(footer.is_none(), "a text readback is not a ROOT footer");
                            assert_eq!(h.font_size, n.font_size);
                            assert_eq!(h.panel_rect, n.panel_rect);
                            assert!(out.shapes.iter().any(|s| matches!(&s.shape, egui::Shape::Text(_))));
                            if let Some(normal) = normal { assert!(h.font_size > normal && h.panel_rect.height() > 0.0); }
                            normal = Some(h.font_size);

                            // Occupy the actual right/top anchor with this pass's menu bounds.
                            let menu = h.panel_rect.expand(8.0);
                            let ((m, footer), out) = managed_readback_test_frame(&hook, &mut hook_textures, ppp,
                                |ctx, viewport| {
                                    let menu = menu.intersect(viewport);
                                    ctx.layer_painter(egui::LayerId::background()).rect_filled(menu, 0.0, Color32::BLACK);
                                    (paint_hook_perf_panel(ctx, &mut picture, level, &snap,
                                        managed_hud_appearance(level, corner, false), launch, [Some(menu), None]), crate::shell::steam_footer_safe_rect(ctx))
                                });
                            let m = m.expect("obstructed Hook keeps HUD in available space");
                            assert!(footer.is_none());
                            assert!(!m.panel_rect.intersect(menu).is_positive());
                            assert_eq!(m.font_size, h.font_size);
                            assert!(out.shapes.iter().any(|s| matches!(&s.shape, egui::Shape::Text(_))));
                        }

                        // An output boundary with no fresh committed stamp must
                        // not inherit 150% from the prior pass of this context.
                        let (without_stamp, _) = managed_readback_test_frame(&hook, &mut hook_textures, ppp,
                            |ctx, _| paint_native_managed_perf_panel(ctx, level, &snap,
                                managed_hud_appearance(level, corner, false), launch));
                        assert!(without_stamp.expect("unstamped paint").font_size < normal.unwrap());
                    }
                }
            });
        }
    }

    #[test]
    fn w52_m24i_retired_native_resource_clears_only_exact_presented_witness() {
        let ctx=egui::Context::default();
        let mut overlay=Overlay::new(&ctx);
        let k=key();
        let level=PerfOverlayLevel::FullVertical;
        overlay.game=Some((k.app_id,Instant::now()));
        overlay.enabled=true;
        overlay.set_managed_game_hud_path(&ctx,Some(ManagedGameHudPath::NativeLayer));
        overlay.sync_managed_game_hud(&ctx,Some(k),Some(level),true);
        overlay.note_managed_game_hud_layer_presented(k,level,17);
        overlay.retire_managed_game_hud_layer_presented(ManagedGameHudKey{output_generation:k.output_generation+1,..k},level);
        assert_eq!(overlay.managed_game_hud_receipt(k).unwrap().presented_sequence,Some(17));
        overlay.retire_managed_game_hud_layer_presented(k,PerfOverlayLevel::HorizontalBar);
        assert_eq!(overlay.managed_game_hud_receipt(k).unwrap().presented_sequence,Some(17));
        overlay.retire_managed_game_hud_layer_presented(k,level);
        assert_eq!(overlay.managed_game_hud_layer(k),Some(level));
        assert_eq!(overlay.managed_game_hud_receipt(k).unwrap().presented_sequence,None);
        overlay.note_managed_game_hud_layer_presented(k,level,18);
        assert_eq!(overlay.managed_game_hud_receipt(k).unwrap().presented_sequence,Some(18));
    }

    #[test]
    fn w52_lsfg_rotation_hook_verified_stream_cannot_reuse_previous_window() {
        let key = key();
        let now = Instant::now();
        let scope = ManagedRenderScope {
            owner: 5, app_id: key.app_id, playing_revision: key.launch_revision,
            output_generation: key.output_generation, peer_pid: 42, peer_start_ticks: 9,
        };
        let original = HudHookStream { scope, connection: 4, chain: 3 };
        for successor in [
            HudHookStream { chain: 8, ..original },
            HudHookStream { connection: 9, ..original },
        ] {
            let mut hud = ManagedGameHud {
                path: Some(ManagedGameHudPath::Hook), key: Some(key),
                level: Some(PerfOverlayLevel::FullVertical), permitted: true,
                ..Default::default()
            };
            assert!(!hud.observe_hook_stream(original, now));
            hud.hook_sample = Some((key, now, 82));
            assert!(!hud.observe_hook_stream(original, now));
            assert!(!hud.observe_hook_stream(HudHookStream { chain: 0, ..original }, now));
            assert!(!hud.observe_hook_stream(HudHookStream {
                scope: ManagedRenderScope { output_generation: key.output_generation + 1, ..scope },
                ..successor
            }, now));
            assert_eq!(hud.hook_fps(key, now).map(|(fps, _)| fps), Some(82));
            let changed = now + Duration::from_millis(10);
            assert!(hud.observe_hook_stream(successor, changed));
            assert!(hud.hook_fps(key, changed).is_none());
            let floor = changed + MANAGED_HUD_HOOK_WINDOW;
            assert_eq!(hud.hook_sample_floor, Some(floor));
            assert!(!hud.observe_hook_stream(successor, changed + Duration::from_millis(40)));
            assert_eq!(hud.hook_sample_floor, Some(floor)); // idle redraw cannot rearm
            hud.hook_sample = Some((key, floor, 59));
            assert_eq!(hud.hook_fps(key, floor).map(|(fps, _)| fps), Some(59));
            hud.retire_evidence();
            assert!(hud.hook_stream.is_none());
            assert!(hud.hook_fps(key, floor).is_none());
        }
    }


    #[test]
    fn m29yz_l4_hook_present_history_arms_single_expiry_wake_without_hook_fps() {
        let now = Instant::now();
        let ttl = Duration::from_micros(client::ingame::wire::PRESENT_TTL_US as u64);
        let until = now + ttl;
        let scope = ManagedRenderScope { owner: 8, app_id: 9, playing_revision: 11, output_generation: 12,
            peer_pid: 14, peer_start_ticks: 15 };
        let packet = || crate::ingame::PresentIntervals { connection_generation: 1, chain_generation: 2,
            last_sequence: 8, intervals_us: vec![8_000, 20_000] };
        let mut h = HudPresentHistory::default();
        assert!(!h.update_timed(Some(scope), None));
        assert_eq!(h.expiry(now,None), (None,false));
        assert!(h.update_timed(Some(scope),Some((packet(),until))));
        let mut one_shots = Vec::new();
        let mut hook_wakes = 0;
        h.service_expiry(now,None,false,|remaining|one_shots.push(now+remaining),||hook_wakes+=1);
        assert_eq!(one_shots, [until]);
        assert_eq!(hook_wakes, 0);
        let early = Duration::from_millis(25);
        assert_eq!(h.expiry(now,Some(early)), (Some(early),false));
        assert!(!h.update_timed(Some(scope),Some((packet(),until+early))));
        assert_eq!(h.expiry(now+early,None), (Some(ttl-early),false)); // same absolute wake
        h.service_expiry(until,None,false,|remaining|one_shots.push(until+remaining),||hook_wakes+=1);
        assert_eq!(hook_wakes, 1); // one empty frame even with no FPS producer
        let snapshot = perf_hud_snapshot_for_overlay(None, &h.frames, None, true, Default::default());
        assert!(snapshot.frametime_history.stats().is_none() && snapshot.frametime_ms.is_none());
        assert!(!h.update_timed(Some(scope),Some((packet(),until+early))));
        h.service_expiry(until+early,None,false,|remaining|one_shots.push(until+early+remaining),||hook_wakes+=1);
        assert_eq!((one_shots.as_slice(),hook_wakes), (&[until][..],1));
    }

    #[test]
    fn uiw35_l4_present_windows_are_exact_fresh_scoped_and_never_backfilled() {
        let a = ManagedRenderScope { owner: 8, app_id: 9, playing_revision: 11, output_generation: 12,
            peer_pid: 14, peer_start_ticks: 15 };
        let packet = |connection, chain, end, values: &[u32]| Some(crate::ingame::PresentIntervals {
            connection_generation: connection, chain_generation: chain, last_sequence: end,
            intervals_us: values.to_vec(),
        });
        let mut h = HudPresentHistory::default();
        assert!(!h.update(Some(a), None)); // register interest in this visit
        let now = Instant::now();
        let ttl = Duration::from_micros(client::ingame::wire::PRESENT_TTL_US as u64);
        assert!(h.update_timed(Some(a), packet(3,4,10,&[8_000,24_000]).map(|p|(p,now+ttl))));
        assert_eq!(h.expiry(now,None),(Some(ttl),false));
        assert!(h.update(Some(a), packet(3, 4, 11, &[16_000])));
        let snap = perf_hud_snapshot_for_overlay(None, &h.frames, None, true, Default::default());
        let stats = snap.frametime_history.stats().unwrap();
        assert_eq!((snap.native_fps, snap.frametime_ms, stats.min_ms, stats.avg_ms, stats.max_ms),
            (None, Some(16.0), 8.0, 16.0, 24.0));
        assert!(!h.update(Some(a), packet(3, 4, 11, &[16_000]))); // repeated paint
        assert!(!h.update(Some(a), packet(3, 4, 9, &[5_000]))); // older
        assert!(!h.update(Some(a), packet(3, 4, 12, &[8_000, 9_000]))); // overlaps
        assert_eq!(h.frames.len(), 3);
        assert!(h.update(Some(a), packet(3, 4, 18, &[6_000]))); // noncontiguous
        assert_eq!(h.frames.len(), 1);
        assert!(h.update(Some(a), None)); // expired
        assert!(!h.update(Some(a), packet(3, 4, 18, &[6_000])));
        assert!(h.frames.is_empty());
        assert!(h.update(Some(a), packet(3, 4, 19, &[22_000])));
        assert!(h.update(Some(a), packet(3, 4, 20, &[0])));
        assert!(h.frames.is_empty());
        for (conn, chain) in [(3, 5), (4, 5)] {
            assert!(h.update(Some(a), packet(conn, chain, 3, &[9_000])));
            assert_eq!((h.frames.len(), h.frames.latest()), (1, Some(9.0)));
        }
        let b = ManagedRenderScope { output_generation: 99, ..a };
        assert!(h.update(Some(b), None)); // drop old output
        assert!(h.update(Some(b), packet(4, 5, 3, &[7_000])));
        assert_eq!(h.frames.latest(), Some(7.0));
        assert!(h.update(None, None));
        assert!(!h.update(Some(b), packet(4, 5, 3, &[7_000]))); // cached before regrant
        assert!(h.frames.is_empty());
        assert!(h.update(Some(b), packet(4, 5, 4, &[12_000])));
        assert_eq!(h.frames.latest(), Some(12.0));
    }

    #[test]
    fn uiw15_no_hook_sample_stays_unknown_even_with_old_history() {
        let mut old = crate::bigpicture::perf_hud_layout::FrametimeRing::default();
        old.push(16.0);
        let snap = perf_hud_snapshot_for_overlay(None, &old, None, false, Default::default());
        assert_eq!(snap.native_fps, None);
        assert_eq!(snap.sanitized_frametime_ms(), None);
        assert_eq!(snap.scanout_mode, None);
    }
}

/// Only a real, owner-bound manual transition may produce a game focus event.
/// Preview and stale-surface cleanup deliberately carry no game owner.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ManualOverlayToggle {
    Ignored,
    Opened(Option<AppId>),
    Closed(Option<AppId>),
}

impl ManualOverlayToggle {
    fn observed_transition(self, was_open: bool, is_open: bool) -> Self {
        match (self, was_open, is_open) {
            (Self::Opened(owner), false, true) => Self::Opened(owner),
            (Self::Closed(owner), true, false) => Self::Closed(owner),
            _ => Self::Ignored,
        }
    }

    pub(crate) fn game_transition(self) -> Option<(AppId, bool, crate::bigpicture::focus_arbitrator::FocusEvent)> {
        use crate::bigpicture::focus_arbitrator::FocusEvent;
        match self {
            Self::Opened(Some(id)) => Some((id, true, FocusEvent::OpenInGameOverlay { app_id: id })),
            Self::Closed(Some(id)) => Some((id, false, FocusEvent::CloseInGameOverlay { app_id: id })),
            _ => None,
        }
    }
}

fn plan_manual_action_toggle(
    open: bool,
    game: Option<AppId>,
    enabled: bool,
    session: Option<(AppId, bool)>,
    focus_owner: Option<AppId>,
) -> ManualOverlayToggle {
    use session_isolation::ToggleDecision;
    use ManualOverlayToggle::*;
    let owned = game.filter(|&id| {
        id != 0 && focus_owner == Some(id) && session.is_none_or(|(owner, _)| owner == id)
    });
    match session_isolation::evaluate_manual_toggle(open, game, enabled, session) {
        // Retire even a stale open surface, but never restore/report another
        // game's focus or synthesize a generic CloseTopOverlay.
        ToggleDecision::Close => Closed(owned),
        ToggleDecision::Allow if owned.is_some() => Opened(owned),
        ToggleDecision::Allow if game.is_none() && focus_owner.is_none() => Opened(None),
        _ => Ignored,
    }
}

/// A successful read belongs to one account, game and launch, never merely a
/// visible panel. A failed read is a known, non-editable state, not an empty doc.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct OverlayNotesScope {
    owner: u64,
    app: AppId,
    launch: Instant,
}

impl OverlayNotesScope {
    fn current(owner: u64, game: Option<(AppId, Instant)>) -> Option<Self> {
        let (app, launch) = game?;
        (owner != 0 && app != 0).then_some(Self { owner, app, launch })
    }
}

#[derive(Default)]
struct OverlayNotes {
    scope: Option<OverlayNotesScope>,
    doc: Option<local::notes::GameNotes>,
    text: String,
    status: Option<(String, bool)>,
    dirty: Option<Instant>,
    retry: Option<OverlayNotesScope>,
}

impl OverlayNotes {
    fn ready(&self, current: Option<OverlayNotesScope>) -> bool {
        current.is_some_and(|scope| {
            self.scope == Some(scope)
                && self.doc.as_ref().is_some_and(|doc| {
                    doc.steam_id == scope.owner && doc.app_id == scope.app
                })
        })
    }

    fn request_retry(&mut self) {
        if self.doc.is_none() {
            // An old button or row only grants a retry of the failed read it
            // represented. A new account/game/launch cannot inherit this ticket.
            self.retry = self.scope;
        }
    }

    /// Runs only when the real Notes panel is visible. Failed reads are cached
    /// as failures until a fresh Retry or Notes selection, not every frame.
    /// Returns true when editor focus/undo identity must be retired.
    fn sync_with(
        &mut self,
        current: Option<OverlayNotesScope>,
        active: bool,
        read: impl FnOnce(OverlayNotesScope) -> local::notes::Result<(local::notes::GameNotes, String)>,
    ) -> bool {
        let retired = self.scope.is_some() && self.scope != current;
        if retired {
            *self = Self::default();
        }
        let retry = self.retry.take();
        let Some(scope) = current.filter(|_| active) else { return retired };
        if self.scope == Some(scope) && (self.ready(current) || retry != Some(scope)) {
            return retired;
        }
        // A genuine empty file is Ok with the store's own draft witness.
        // Never manufacture a detached document from an error.
        *self = Self { scope: Some(scope), ..Self::default() };
        match read(scope) {
            Ok((doc, text)) if doc.steam_id == scope.owner && doc.app_id == scope.app => {
                self.doc = Some(doc);
                self.text = text;
            }
            Ok(_) => tracing::warn!("local notes read returned a mismatched identity"),
            Err(err) => tracing::warn!("failed to load local notes for app {}: {err}", scope.app),
        }
        true
    }

    fn mark_edited(&mut self, current: Option<OverlayNotesScope>, now: Instant) {
        if self.ready(current) {
            self.dirty = Some(now);
            self.status = None;
        }
    }

    fn flush_with(
        &mut self,
        save: impl FnOnce(&mut local::notes::GameNotes, &str) -> local::notes::Result<()>,
    ) {
        if self.dirty.take().is_none() || !self.ready(self.scope) {
            return;
        }
        let Some(doc) = self.doc.as_mut() else { return };
        match save(doc, &self.text) {
            Ok(()) => self.status = Some((t!("Saved to local notes").into(), false)),
            Err(err) => {
                tracing::warn!("failed to save local notes for app {}: {err}", doc.app_id);
                self.status = Some((t!("Failed to save notes").into(), true));
            }
        }
    }
}

pub struct Overlay {
    pub open: bool,
    /// Keep the panels open while the standalone window is hidden on Alt+Tab.
    suspended: bool,
    // The offline test host never owned native focus. Keep this capability per
    // instance; a normal constructor in the same test process still owns it.
    #[cfg(test)]
    release_focus_on_drop: Option<fn()>,
    manager: Option<GlobalHotKeyManager>,
    hotkey: HotKey,
    registered: bool,
    shot_hotkey: HotKey,
    shot_registered: bool,
    /// The overlay is turned on for the running game.
    enabled: bool,
    /// When the foreground window was last checked.
    checked: Option<Instant>,
    foreground_check: Option<tokio::sync::oneshot::Receiver<ForegroundProbe>>,
    /// The game's window was in front at the last check.
    game_front: bool,
    pressed: Arc<AtomicBool>,
    pub game: Option<(AppId, Instant)>,
    chat_with: Option<crate::builtin::group_chat::ChatTarget>,
    group_ui: crate::builtin::group_chat::GroupUiState,
    input: crate::builtin::community::ChatInputs<model::SteamId>,
    notes: OverlayNotes,
    search: String,
    show_offline: bool,
    panels: session_isolation::PanelScope,
    tab: Option<u64>,
    pages: Vec<PageTab>,
    next_tab: u64,
    registry_page: Option<u64>,
    raise_pages: bool,
    steam_link: String,
    pending_steam_links: Vec<String>,
    /// Focus was given to the overlay since it opened.
    focused: bool,
    /// The overlay window actually received focus after requesting it.
    had_focus: bool,
    /// The window that had focus when the overlay opened (the game), so it
    /// gets focus back when the overlay closes.
    game_window: isize,
    /// Clicks currently pass through the overlay window.
    passthrough: Option<bool>,
    /// True after `show()` submits the fallback overlay viewport until a pass
    /// omits it, so an occluded root viewport knows when a UI pass is needed.
    fallback_vp_active: bool,
    /// Last known Hyprland window address of the active game.
    game_hypr_addr: Option<String>,
    /// Last known Hyprland `(workspace_id, workspace_name)` of the active game.
    game_hypr_ws: Option<(i64, String)>,
    /// True once `"Aurora Overlay"` has been moved/focused onto `game_hypr_ws`.
    hypr_placed: bool,
    /// Shared Hyprland open/restore state between the UI thread and placement task.
    #[cfg(target_os = "linux")]
    hypr_state: Arc<std::sync::Mutex<HyprOverlayState>>,
    /// Data asked for this session.
    asked: bool,
    /// What the Community window shows (with its own back history).
    community: crate::builtin::hub::HubView,
    /// The Achievements window (compare with a friend inside it).
    achievements: crate::builtin::hub::HubView,
    achievement_notifications: achievement_notifications::Notifications,
    achievement_window_visible: bool,
    achievement_window_signature: [u64; achievement_notifications::MAX_VISIBLE_TOASTS],
    /// `--overlay-open=guides|discussions|hub|store|achievements`: a window to
    /// open for previews.
    preview: Option<String>,
    /// The running game draws the overlay itself.
    pub ingame: Option<crate::ingame::Session>,
    // One renderer can arrive while another game is still active. Do not
    // configure its hotkeys or give it the current game's UI before start.
    next_renderer: Option<client::ingame::Conn>,
    /// Actions from in-game overlay frames, for the main window to apply.
    pending: Vec<Action>,
    /// Live FPS reported by the in-game hook.
    fps: Option<u32>,
    /// Verified per-frame intervals only. The legacy hook FPS window cannot populate this.
    present_history: HudPresentHistory,
    standalone_sample: crate::bigpicture::quick_access::framegen_status::StandaloneHudSampler,
    managed_game_hud: ManagedGameHud,
    managed_shortcut_hud: ManagedShortcutHud,
    /// Whether the Steam hold-Guide chord cheat-sheet overlay is currently shown.
    show_chord_sheet: bool,
    /// Focused item in the Steam in-game left overlay drawer.
    steam_drawer_focus: crate::bigpicture::steam_skin_overlay::OverlayFocusTarget,
    confirm_stop: Option<ConfirmStopPrompt>,
    force_cancel_pending: Option<client::ForceExitReviewTicket>,
    /// Cached list of local screenshots for the running game.
    screenshots: Vec<client::ingame::LocalScreenshot>,
    screenshots_dirty: bool,
    /// In-flight background screenshot encode/save tasks (off the UI thread).
    screenshot_saves: Vec<(screenshot_receipts::CaptureWorker, ShotOrigin)>,
    last_shot_origin: Option<(screenshot_receipts::CaptureKey, ShotOrigin)>,
    capture_gate: screenshot_receipts::CaptureGate,
    post_game_shots: screenshot_receipts::PostGameShots,
    /// Strictly local screenshot capture receipts for the active session.
    screenshot_receipts: screenshot_receipts::ReceiptLog,
    /// Pending screenshot request from the overlay UI button, F12, or controller chord.
    take_shot_requested: bool,
    /// Cross-thread flag set by the Sway IPC listener for `aurora-screenshot`.
    shot_pressed: Arc<AtomicBool>,
    /// Whether the Sway `["binding", "tick"]` IPC listener has been spawned.
    #[cfg(target_os = "linux")]
    sway_ipc_started: bool,
    #[cfg(target_os = "linux")]
    sway_retired: Arc<AtomicBool>,
    /// Cross-thread queue of Odin overlay/drawer actions received via Sway IPC.
    #[cfg(target_os = "linux")]
    sway_odin_presses: Arc<std::sync::Mutex<Vec<crate::bigpicture::input::Press>>>,
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    pub(crate) recording_keys: recording_keys::Channel,
    // Notes and pasted links share game/account boundaries. TextEdit keeps
    // focus and undo state separately from the cleared backing strings.
    editor_epoch: u64,
    /// Whether Aurora's live controller layout bridge is active for the running game.
    /// Last layout source confirmed applied by the game bridge.
    controller_bridge: ControllerBridgeStatus,
    /// Pinnable in-game Timer & Clock widget state (`Win::Timer`).
    timer: OverlayTimerState,
    /// Aurora-local guide bookmarks (`$XDG_DATA_HOME/aurora/guide_bookmarks.json`).
    guide_bookmarks: GuideBookmarkStore,
    /// Collapsible Table of Contents visibility & selected section index in Guides reader.
    guide_toc_open: bool,
    guide_toc_selected: Option<usize>,
    /// Steam Game Recording compact `#AppOverlay_GR` toolbar state (Contract B6).
    recording_toolbar_open: bool,
    /// Last rendered in-game toast signature, used to wake `ingame::Session` when toasts change.
    last_toast_sig: Vec<(String, String, u64, bool)>,
    last_achievement_signature: [u64; achievement_notifications::MAX_VISIBLE_TOASTS],
    achievement_cues: AchievementCueGate,
    hud_quiet: HudQuiet,
}

impl Drop for Overlay {
    fn drop(&mut self) {
        #[cfg(all(not(test), target_os = "linux", target_arch = "aarch64"))]
        crate::odin_sway::text_target::revoke_overlay_focus_return();
        #[cfg(test)]
        if let Some(release) = self.release_focus_on_drop.take() {
            release();
        }
        if let Some(m) = &self.manager {
            if self.registered {
                let _ = m.unregister(self.hotkey);
                self.registered = false;
            }
            if self.shot_registered {
                let _ = m.unregister(self.shot_hotkey);
                self.shot_registered = false;
            }
        }
    }
}

#[cfg(test)]
mod offline_host_tests {
    use super::*;

    #[test]
    fn m39k_detached_properties_projection_starts_closed_and_unbound() {
        let mut overlay = Overlay::for_offline_test();
        // Take before asserting so a regression cannot fire a native callback on unwind.
        assert!(overlay.release_focus_on_drop.take().is_none());
        // This is the real projection used by the Properties input gate.
        assert!(!overlay.is_visible());
        assert!(!overlay.enabled && !overlay.accepts_game_request(570));
        assert!(overlay.game.is_none() && overlay.ingame.is_none() && overlay.next_renderer.is_none());
        assert!(overlay.manager.is_none() && !overlay.registered && !overlay.shot_registered);
        assert!(overlay.preview.is_none() && overlay.guide_bookmarks.bookmarks.is_empty());
        assert!(overlay.foreground_check.is_none() && overlay.screenshot_saves.is_empty());
        assert!(!overlay.pressed.load(Ordering::Relaxed) && !overlay.shot_pressed.load(Ordering::Relaxed));
        #[cfg(target_os = "linux")]
        assert!(!overlay.sway_ipc_started);
    }

    #[test]
    fn m39k_detached_drop_does_not_retire_another_hosts_focus() {
        use std::cell::Cell;
        thread_local! { static RELEASES: Cell<u32> = const { Cell::new(0) }; }
        fn record_release() { RELEASES.with(|n| n.set(n.get() + 1)); }

        let before = RELEASES.with(Cell::get);
        let mut owner = Overlay::for_offline_test();
        owner.release_focus_on_drop = Some(record_release); // synthetic owner, no native resources
        for _ in 0..2 {
            let mut detached = Overlay::for_offline_test();
            // Replace any erroneously acquired authority *before* Drop: a
            // regression counts a mistaken release, never invokes the OS.
            detached.release_focus_on_drop = detached.release_focus_on_drop.map(|_| record_release as fn());
            drop(detached);
            assert_eq!(RELEASES.with(Cell::get), before);
        }
        drop(owner);
        assert_eq!(RELEASES.with(Cell::get), before + 1);
    }
}

// Existing guest/Vulkan Config and env parsers ignore VK=0 and retain F12.
// The current Vulkan key mapper rejects this nonzero unmapped VK; the
// overlay key stays unchanged. The wire and persistence fences also block
// a renderer that ignores its configuration.
fn renderer_screenshot_vk(allowed: bool) -> u32 {
    if allowed { 0x7B } else { client::ingame::QA_DISABLED_SCREENSHOT_VK }
}

impl Overlay {
    pub fn new(ctx: &egui::Context) -> Self {
        if cfg!(all(target_os = "linux", target_arch = "aarch64")) || !client::ingame::parent_screenshot_allowed() {
            client::set_overlay_hotkeys(client::ingame::wire::MOD_SHIFT,0x09,0,renderer_screenshot_vk(false));
        }
        let pressed = Arc::new(AtomicBool::new(false));
        let shot_pressed = Arc::new(AtomicBool::new(false));
        let hotkey = HotKey::new(Some(Modifiers::SHIFT), Code::Tab);
        let hotkey_id = hotkey.id();
        let shot_hotkey = HotKey::new(None, Code::F12);
        let shot_hotkey_id = shot_hotkey.id();
        let manager = GlobalHotKeyManager::new().map_err(|e| tracing::warn!("global hotkeys unavailable: {e}")).ok();
        let (flag, shot_flag, repaint) = (pressed.clone(), shot_pressed.clone(), ctx.clone());
        GlobalHotKeyEvent::set_event_handler(Some(move |e: GlobalHotKeyEvent| {
            if e.state == HotKeyState::Pressed {
                if e.id == hotkey_id {
                    flag.store(true, Ordering::Relaxed);
                    repaint.request_repaint_of(egui::ViewportId::ROOT);
                    repaint.request_repaint_of(overlay_viewport());
                } else if e.id == shot_hotkey_id && client::ingame::parent_screenshot_allowed() {
                    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                    shot_route::request(Instant::now());
                    shot_flag.store(true, Ordering::Release);
                    repaint.request_repaint_of(egui::ViewportId::ROOT);
                    repaint.request_repaint_of(overlay_viewport());
                }
            }
        }));
        // A game's in-game overlay sent something: run the UI.
        let main = ctx.clone();
        client::ingame::set_waker(move || crate::ingame::wake(&main, std::time::Duration::ZERO));
        Self::from_components(
            manager, hotkey, shot_hotkey, pressed, shot_pressed,
            std::env::args().find_map(|a| a.strip_prefix("--overlay-open=").map(String::from)),
            GuideBookmarkStore::load_default(),
        )
    }

    fn from_components(
        manager: Option<GlobalHotKeyManager>,
        hotkey: HotKey,
        shot_hotkey: HotKey,
        pressed: Arc<AtomicBool>,
        shot_pressed: Arc<AtomicBool>,
        preview: Option<String>,
        guide_bookmarks: GuideBookmarkStore,
    ) -> Self {
        Self {
            open: false,
            suspended: false,
            #[cfg(all(test, target_os = "linux", target_arch = "aarch64"))]
            release_focus_on_drop: Some(crate::odin_sway::text_target::revoke_overlay_focus_return),
            #[cfg(all(test, not(all(target_os = "linux", target_arch = "aarch64"))))]
            release_focus_on_drop: None,
            manager,
            hotkey,
            registered: false,
            shot_hotkey,
            shot_registered: false,
            enabled: false,
            checked: None,
            foreground_check: None,
            game_front: false,
            pressed,
            game: None,
            chat_with: None,
            group_ui: Default::default(),
            input: Default::default(),
            notes: OverlayNotes::default(),
            search: String::new(),
            show_offline: false,
            panels: session_isolation::PanelScope::new(),
            tab: None,
            pages: Vec::new(),
            next_tab: 0,
            registry_page: None,
            raise_pages: false,
            steam_link: String::new(),
            pending_steam_links: Vec::new(),
            focused: false,
            had_focus: false,
            game_window: 0,
            passthrough: None,
            fallback_vp_active: false,
            game_hypr_addr: None,
            game_hypr_ws: None,
            hypr_placed: false,
            #[cfg(target_os = "linux")]
            hypr_state: Arc::new(std::sync::Mutex::new(HyprOverlayState::default())),
            asked: false,
            community: Default::default(),
            achievements: Default::default(),
            achievement_notifications: Default::default(),
            achievement_window_visible: false,
            achievement_window_signature: [0; achievement_notifications::MAX_VISIBLE_TOASTS],
            preview,
            ingame: None,
            next_renderer: None,
            pending: Vec::new(),
            fps: None,
            present_history: HudPresentHistory::default(),
            standalone_sample: Default::default(),
            managed_game_hud: ManagedGameHud::default(),
            managed_shortcut_hud: ManagedShortcutHud::default(),
            show_chord_sheet: false,
            steam_drawer_focus: crate::bigpicture::steam_skin_overlay::OverlayFocusTarget::ResumeGame,
            confirm_stop: None,
            force_cancel_pending: None,
            screenshots: Vec::new(),
            screenshots_dirty: true,
            screenshot_saves: Vec::new(),
            last_shot_origin: None,
            capture_gate: Default::default(),
            post_game_shots: Default::default(),
            screenshot_receipts: Default::default(),
            take_shot_requested: false,
            shot_pressed,
            #[cfg(target_os = "linux")]
            sway_ipc_started: false,
            #[cfg(target_os = "linux")]
            sway_retired: Default::default(),
            #[cfg(target_os = "linux")]
            sway_odin_presses: Arc::new(std::sync::Mutex::new(Vec::new())),
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            recording_keys: Default::default(),
            editor_epoch: 0,
            controller_bridge: ControllerBridgeStatus::default(),
            timer: OverlayTimerState::new(),
            guide_bookmarks,
            guide_toc_open: false,
            guide_toc_selected: None,
            recording_toolbar_open: false,
            last_toast_sig: Vec::new(),
            last_achievement_signature: [0; achievement_notifications::MAX_VISIBLE_TOASTS],
            achievement_cues: Default::default(),
            hud_quiet: Default::default(),
        }
    }

    /// An unbound overlay for read-only page projections. Do not go through
    /// new(): even with no hotkey manager it installs process-wide callbacks.
    #[cfg(test)]
    pub(crate) fn for_offline_test() -> Self {
        let mut overlay = Self::from_components(
            None,
            HotKey::new(Some(Modifiers::SHIFT), Code::Tab),
            HotKey::new(None, Code::F12),
            Arc::new(AtomicBool::new(false)),
            Arc::new(AtomicBool::new(false)),
            None,
            GuideBookmarkStore::default(),
        );
        overlay.release_focus_on_drop = None;
        overlay
    }

    #[cfg(test)]
    pub(crate) fn native_hud_fixture() -> Self {
        // Real selection and presentation state, no profile or global hotkeys.
        let mut overlay = Self::from_components(
            None, HotKey::new(Some(Modifiers::SHIFT), Code::Tab), HotKey::new(None, Code::F12),
            Arc::new(AtomicBool::new(false)), Arc::new(AtomicBool::new(false)), None,
            GuideBookmarkStore::default(),
        );
        overlay.enabled = true;
        overlay
    }

    pub fn set_controller_route(&mut self, app_id: AppId, enabled: bool) {
        if self.game.is_none() || self.game.is_some_and(|(id, _)| id == app_id) {
            self.controller_bridge.set_route(app_id, enabled);
        }
    }

    /// Queue a screenshot capture for the active running game or Big Picture UI
    /// (e.g. from F12, Guide+RB, or Sway IPC).
    pub fn request_screenshot(&mut self) {
        self.take_shot_requested = client::ingame::parent_screenshot_allowed();
        // Generic asynchronous Press::Screenshot has no own request stamp.
        // On managed Odin it preserves intent/feedback only, never grants a
        // new game's permission at dequeue. Direct F12/Sway stamp at source.
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    pub(crate) fn request_stamped_screenshot(&mut self, stamp: Option<shot_route::PadStamp>) {
        self.take_shot_requested = client::ingame::parent_screenshot_allowed();
        if self.take_shot_requested {
            if let Some(stamp) = stamp { shot_route::admit_pad_stamp(stamp, Instant::now()); }
        }
    }

    fn discard_private_screenshots(&mut self) {
        revoke_pending_screenshot();
        // Drop receivers (cancels queued workers), retire both pending and
        // ended launch receipts, never read/unlink their paths.
        self.screenshot_saves.clear();
        self.capture_gate=Default::default();
        self.post_game_shots=Default::default();
        self.last_shot_origin = None;
        self.screenshot_receipts.clear();
        self.screenshots.clear();
        self.screenshots_dirty=true;
        self.take_shot_requested=false;
        self.shot_pressed.store(false,Ordering::Release);
    }

    /// Feed only fullscreen drawer hotkeys, never game navigation. The consumer
    /// drains the bridge first and keeps one debounce fence for both sources.
    #[cfg(all(target_os = "linux", any(test, target_arch = "aarch64")))]
    pub(crate) fn push_odin_press(&self, press: crate::bigpicture::input::Press) -> bool {
        let mut queue = self.sway_odin_presses.lock().unwrap_or_else(|e| e.into_inner());
        enqueue_background_odin_press(&mut queue, press)
    }

    /// Drain queued in-game Odin actions received via Sway IPC (`binding` / `tick`),
    /// such as `Press::Guide`, `Press::QuickAccess`, `Press::ToggleOsk`, and
    /// drawer-only navigation ticks.
    #[cfg_attr(not(any(test, all(target_os = "linux", target_arch = "aarch64"))), allow(dead_code))]
    pub(crate) fn drain_sway_odin_presses(&mut self) -> Vec<crate::bigpicture::input::Press> {
        #[cfg(target_os = "linux")]
        {
            let mut q = self.sway_odin_presses.lock().unwrap_or_else(|e| e.into_inner());
            std::mem::take(&mut *q)
        }
        #[cfg(not(target_os = "linux"))]
        {
            Vec::new()
        }
    }

    /// Whether any Sway IPC Odin action is queued for `bigpicture::odin::logic`.
    #[cfg_attr(not(any(test, all(target_os = "linux", target_arch = "aarch64"))), allow(dead_code))]
    pub(crate) fn has_sway_odin_presses(&self) -> bool {
        #[cfg(target_os = "linux")]
        {
            let q = self.sway_odin_presses.lock().unwrap_or_else(|e| e.into_inner());
            !q.is_empty()
        }
        #[cfg(not(target_os = "linux"))]
        {
            false
        }
    }

    #[cfg(target_os = "linux")]
    fn ensure_sway_ipc_listener(&mut self, ctx: &egui::Context, rt: &tokio::runtime::Runtime) {
        if self.sway_ipc_started {
            return;
        }
        let Ok(sock_path) = std::env::var("SWAYSOCK") else { return };
        if sock_path.is_empty() {
            return;
        }
        self.sway_ipc_started = true;
        let expected_pid = std::env::var("AURORA_SWAY_PID")
            .ok()
            .and_then(|v| v.parse::<i32>().ok())
            .filter(|&p| p > 0);
        let shot_flag = self.shot_pressed.clone();
        let odin_presses = self.sway_odin_presses.clone();
        let retired = self.sway_retired.clone();
        let wake = LinuxWake::new(ctx);
        rt.spawn(async move {
            run_sway_ipc_listener(sock_path, expected_pid, shot_flag, odin_presses, retired, wake).await;
        });
    }

    pub fn set_controller_applied(&mut self, app_id: AppId, source: String) {
        if self.game.is_none() || self.game.is_some_and(|(id, _)| id == app_id) {
            self.controller_bridge.receive(app_id, source);
        }
    }

    /// Shift+Tab is only grabbed while the game's own window is in front
    /// (see `sync_hotkey`), so it keeps working normally everywhere else
    /// and the overlay never pops up over other apps.
    pub fn game_started(&mut self, app_id: AppId, enabled: bool) {
        revoke_pending_screenshot();
        self.managed_game_hud = ManagedGameHud::default();
        self.managed_shortcut_hud = Default::default();
        self.standalone_sample.hide();
        self.retire_confirm_stop();
        self.flush_notes();
        // GameStarted creates a fresh launch identity even if AppId is unchanged.
        if let Some(old) = self.ingame.as_mut() { let _ = old.sync_wayland_tearing(None); }
        if self.game.is_some_and(|(id, _)| id == app_id) {
            if let Some(mut old) = self.ingame.take() {
                release_overlay_focus(&old.ctx, true);
                old.set_open(false);
            }
            self.panels.end_game();
        }
        let switched = self.panels.begin_game(app_id);
        let same_app = self.game.is_some_and(|(id, _)| id == app_id);
        if switched || (self.game.is_some() && !same_app) {
            self.retire_game_tools();
            self.achievements = Default::default();
            self.chat_with = None;
            self.group_ui = Default::default();
            self.last_shot_origin = None;
            self.screenshot_receipts.clear();
            self.show_chord_sheet = false;
            self.steam_drawer_focus = crate::bigpicture::steam_skin_overlay::OverlayFocusTarget::ResumeGame;
            // close() would focus the previous game. Retire that focus target
            // without forwarding its hotkey or opening over the next game.
            self.open = false;
            self.suspended = false;
            self.focused = false;
            self.had_focus = false;
            self.game_window = 0;
            self.pressed.store(false, Ordering::Relaxed);
        }
        // A new game (including a same-AppId relaunch) cannot inherit an old receipt.
        self.post_game_shots = Default::default();
        self.game = (app_id != 0).then(|| (app_id, Instant::now()));
        self.achievement_cues = AchievementCueGate { since: unix_now_secs(), ..Default::default() };
        self.screenshot_saves.clear();
        self.retire_presentation(app_id, session_isolation::PresentationBoundary::LaunchOrAccount);
        self.asked = false;
        self.enabled = app_id != 0 && enabled;
        self.checked = None;
        self.foreground_check = None;
        self.game_front = false;
        self.game_hypr_addr = None;
        self.game_hypr_ws = None;
        self.hypr_placed = false;
        #[cfg(target_os = "linux")]
        {
            let mut st = self.hypr_state.lock().unwrap_or_else(|e| e.into_inner());
            st.cancel_placement();
        }
        self.fps = None;
        self.present_history.clear();
        self.screenshots.clear();
        self.screenshots_dirty = true;
        self.take_shot_requested = false;
        self.shot_pressed.store(false, Ordering::Relaxed);
        self.last_toast_sig.clear();
        self.last_achievement_signature = [0; achievement_notifications::MAX_VISIBLE_TOASTS];
        self.notes = OverlayNotes::default();
        // A matching route may have arrived just before GameStarted. Do not
        // carry another game's route or receipt into this game.
        self.controller_bridge.begin_game(app_id);
    }

    /// Register Shift+Tab only while the game is the focused window (or the
    /// overlay is open, so Shift+Tab can close it).
    fn sync_hotkey(&mut self, game_dir: Option<&std::path::Path>, ctx: &egui::Context, rt: &tokio::runtime::Runtime) {
        let fallback = self.ingame.is_none() && self.game.is_some() && !is_odin_session();
        if fallback {
            if let Some(rx) = self.foreground_check.as_mut() {
                match rx.try_recv() {
                    Ok(probe) => {
                        self.game_front = probe.in_game && probe.game_window.map_or(true, |window| window == foreground_window());
                        if let Some((addr, ws_id, ws_name)) = probe.hypr_window {
                            self.game_hypr_addr = Some(addr);
                            self.game_hypr_ws = Some((ws_id, ws_name));
                        }
                        self.foreground_check = None;
                    }
                    Err(tokio::sync::oneshot::error::TryRecvError::Closed) => self.foreground_check = None,
                    Err(tokio::sync::oneshot::error::TryRecvError::Empty) => {}
                }
            }
            if self.foreground_check.is_none() && self.checked.is_none_or(|t| t.elapsed() >= std::time::Duration::from_millis(400)) {
                self.checked = Some(Instant::now());
                if let Some(dir) = game_dir {
                    let (tx, rx) = tokio::sync::oneshot::channel();
                    self.foreground_check = Some(rx);
                    let dir = dir.to_path_buf();
                    let ctx = ctx.clone();
                    rt.spawn_blocking(move || {
                        if tx.send(foreground_probe(&dir)).is_ok() {
                            ctx.request_repaint();
                        }
                    });
                } else {
                    self.game_front = false;
                }
            }
            ctx.request_repaint_after(std::time::Duration::from_millis(400));
        } else {
            self.checked = None;
            self.foreground_check = None;
            self.game_front = false;
        }

        // The in-process overlay receives its own hotkey.
        if self.suspended && self.game_front {
            self.suspended = false;
            self.focused = false;
            self.had_focus = false;
            self.game_window = foreground_window();
            repaint_fallback(ctx);
        }
        let want = fallback && self.enabled && ((self.open && !self.suspended) || self.game_front);
        let want_shot = fallback && self.game_front && client::ingame::parent_screenshot_allowed();
        let Some(m) = &self.manager else { return };
        if want && !self.registered {
            self.registered = m.register(self.hotkey).map_err(|e| tracing::warn!("Shift+Tab: {e}")).is_ok();
        } else if !want && self.registered {
            let _ = m.unregister(self.hotkey);
            self.registered = false;
        }
        if want_shot && !self.shot_registered {
            self.shot_registered = m.register(self.shot_hotkey).map_err(|e| tracing::warn!("F12: {e}")).is_ok();
        } else if !want_shot && self.shot_registered {
            let _ = m.unregister(self.shot_hotkey);
            self.shot_registered = false;
        }
    }

    pub(crate) fn forget_ended_screenshot_launch(&mut self) {
        self.post_game_shots.forget_ended();
    }

    pub(crate) fn finish_game_screenshots(&mut self, app: AppId, account: u32, permitted: bool) -> bool {
        if !client::ingame::parent_screenshot_allowed() {
            self.discard_private_screenshots();
            return false;
        }
        let launch = self.game.filter(|(running, _)| *running == app).map(|(_, since)| since);
        let pending = launch.is_some() && self.screenshot_saves.iter().any(|(job, _)| {
            job.key.game == app && job.key.owner == account && job.key.launch == launch && Instant::now() < job.deadline
        });
        self.post_game_shots.stopped(app, account, launch, pending, permitted, Instant::now())
    }

    pub fn game_stopped(&mut self, ctx: &egui::Context) {
        revoke_pending_screenshot();
        self.managed_game_hud = ManagedGameHud::default();
        self.managed_shortcut_hud = Default::default();
        self.standalone_sample.hide();
        self.retire_confirm_stop();
        if self.ingame.is_none() && (self.open || self.passthrough.is_some()) {
            repaint_fallback(ctx);
        }
        self.flush_notes();
        self.retire_presentation(0, session_isolation::PresentationBoundary::LaunchOrAccount);
        self.achievement_window_visible = false;
        self.achievement_window_signature = [0; achievement_notifications::MAX_VISIBLE_TOASTS];
        self.achievements = Default::default();
        self.game = None;
        self.achievement_cues = Default::default();
        self.enabled = false;
        self.pressed.store(false, Ordering::Relaxed);
        self.foreground_check = None;
        self.game_hypr_addr = None;
        self.game_hypr_ws = None;
        self.hypr_placed = false;
        #[cfg(target_os = "linux")]
        {
            let mut st = self.hypr_state.lock().unwrap_or_else(|e| e.into_inner());
            st.cancel_placement();
        }
        select_wayland_tearing(ctx, None);
        if let Some(old) = self.ingame.as_mut() { let _ = old.sync_wayland_tearing(None); }
        self.ingame = None;
        self.open = false;
        self.suspended = false;
        self.focused = false;
        self.had_focus = false;
        self.game_window = 0;
        self.fps = None;
        self.present_history.clear();
        self.screenshots.clear();
        self.screenshots_dirty = true;
        self.last_shot_origin = None;
        self.screenshot_receipts.clear();
        self.take_shot_requested = false;
        self.shot_pressed.store(false, Ordering::Relaxed);
        self.last_toast_sig.clear();
        self.last_achievement_signature = [0; achievement_notifications::MAX_VISIBLE_TOASTS];
        self.retire_game_tools();
        self.chat_with = None;
        self.group_ui = Default::default();
        self.notes = OverlayNotes::default();
        self.show_chord_sheet = false;
        self.steam_drawer_focus = crate::bigpicture::steam_skin_overlay::OverlayFocusTarget::ResumeGame;
        self.controller_bridge = ControllerBridgeStatus::default();
        self.panels.end_game();
        if self.registered {
            if let Some(m) = &self.manager {
                let _ = m.unregister(self.hotkey);
            }
            self.registered = false;
        }
        if self.shot_registered {
            if let Some(m) = &self.manager {
                let _ = m.unregister(self.shot_hotkey);
            }
            self.shot_registered = false;
        }
    }

    pub(crate) fn set_achievement_quiet(&mut self, quiet: bool) {
        self.achievement_notifications.set_quiet(quiet || suppress_passive_in_drm());
    }

    fn set_achievement_private(&mut self, private: bool) {
        self.achievement_notifications.set_private(private);
    }

    pub fn achievement_unlocked(&mut self, app_id: AppId, since: u64, achievements: &[(u32, model::Achievement)]) {
        self.achievement_notifications.enqueue(app_id, since, achievements);
    }

    pub fn game_achievements_unlocked(
        &mut self, app_id: AppId, achievements: &[model::Achievement], cue_owner: Option<(model::SteamId, u64)>,
    ) {
        if let Some(launch) = self.game.filter(|(id, _)| *id == app_id) {
            self.achievement_cues.observe(launch, achievements, unix_now_secs(), Instant::now(), cue_owner);
        }
        self.achievement_notifications.enqueue_stored(app_id, achievements);
    }

    fn ensure_notes_loaded(&mut self, current: Option<OverlayNotesScope>, active: bool) {
        // Retain the existing scoped flush-before-retirement contract for a
        // valid old draft. An error has no document and can never save.
        if self.notes.scope.is_some() && self.notes.scope != current {
            self.flush_notes();
        }
        if self.notes.sync_with(current, active, |scope| {
            local::notes::NotesStore::default_store()
                .and_then(|store| load_notes_from_store(&store, scope.owner, scope.app))
        }) {
            self.editor_epoch = self.editor_epoch.wrapping_add(1);
        }
    }

    fn flush_notes(&mut self) {
        self.notes.flush_with(|doc, text| {
            local::notes::NotesStore::default_store()
                .and_then(|store| save_notes_to_store(&store, doc, text))
        });
    }

    fn take_hotkey(&self) -> bool {
        self.pressed.swap(false, Ordering::Relaxed)
            && self.registered
            && self.enabled
            && !self.suspended
            && self.game.is_some()
            && self.ingame.is_none()
    }

    pub(crate) fn plan_action_toggle(&self, focus_owner: Option<AppId>, global: bool) -> ManualOverlayToggle {
        let session = self.ingame.as_ref().map(|s| (s.conn.app_id, s.is_alive()));
        plan_manual_action_toggle(self.open, self.game.map(|(id, _)| id),
            global && self.enabled, session, focus_owner)
    }

    pub(crate) fn apply_action_toggle(&mut self, plan: ManualOverlayToggle, restore_game_focus: bool) -> ManualOverlayToggle {
        let was_open = self.open;
        if !matches!((plan, was_open),
            (ManualOverlayToggle::Opened(_), false) | (ManualOverlayToggle::Closed(_), true))
        {
            return ManualOverlayToggle::Ignored;
        }
        self.toggle_with_restore(restore_game_focus);
        plan.observed_transition(was_open, self.open)
    }

    pub fn toggle(&mut self) {
        self.toggle_with_restore(true);
    }

    fn toggle_with_restore(&mut self, restore_game_focus: bool) {
        let session = self.ingame.as_ref().map(|s| (s.conn.app_id, s.is_alive()));
        match session_isolation::evaluate_manual_toggle(self.open, self.game.map(|(id, _)| id), self.enabled, session) {
            session_isolation::ToggleDecision::Close => self.close_with_restore(restore_game_focus),
            session_isolation::ToggleDecision::Ignore(reason) => {
                tracing::debug!("overlay toggle ignored: {}", reason.message());
            }
            session_isolation::ToggleDecision::Allow => {
                revoke_pending_screenshot();
                self.retire_confirm_stop();
                #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                crate::odin_sway::text_target::revoke_overlay_focus_return();
                self.open = true;
                self.suspended = false;
                self.focused = false;
                self.had_focus = false;
                self.hypr_placed = false;
                self.game_window = foreground_window();
                #[cfg(target_os = "linux")]
                if crate::hyprland::is_available() {
                    if let Some(aw) = crate::hyprland::active_window() {
                        if aw.pid != std::process::id() {
                            self.game_hypr_addr = Some(aw.address);
                            self.game_hypr_ws = Some((aw.workspace_id, aw.workspace_name));
                        }
                    }
                }
            }
        }
    }

    fn close(&mut self) {
        self.close_with_restore(true);
    }

    fn close_with_restore(&mut self, restore_game_focus: bool) {
        self.close_with_restore_using(restore_game_focus, |id| {
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            if std::env::var_os("SWAYSOCK").is_some_and(|v| !v.is_empty()) {
                // The matcher owns ambiguity. Never fall back to a stale handle.
                crate::odin_sway::text_target::close_overlay_focus_via_sway(id);
                return true;
            }
            let _ = id;
            false
        });
    }

    fn close_with_restore_using(&mut self, restore_game_focus: bool, sway: impl FnOnce(AppId) -> bool) {
        self.retire_confirm_stop();
        self.show_chord_sheet = false;
        if !self.open {
            return;
        }
        revoke_pending_screenshot();
        if let Some(session) = &self.ingame {
            release_overlay_focus(&session.ctx, true);
        }
        self.open = false;
        self.hypr_placed = false;
        let suspended = std::mem::take(&mut self.suspended);
        // Give the keyboard back to the game and keep any pinned windows above it.
        #[cfg(target_os = "linux")]
        {
            let any_pinned = self.any_pinned();
            let mut st = self.hypr_state.lock().unwrap_or_else(|e| e.into_inner());
            let overlay_addr = if any_pinned { st.overlay_addr.take() } else { None };
            st.cancel_placement();
            drop(st);
            if restore_game_focus && !suspended && crate::hyprland::is_available() {
                if let Some(addr) = self.game_hypr_addr.as_deref() {
                    match crate::hyprland::focus_game_keeping_overlay_top(addr, overlay_addr.as_deref()) {
                        Ok(()) => return,
                        Err(err) => tracing::warn!("Hyprland focus restore failed: {err}"),
                    }
                }
            }
        }
        if restore_game_focus && !suspended {
            if let Some((id, _)) = self.game && id != 0 && sway(id) { return; }
            give_focus(self.game_window);
        }
    }

    fn lost_window_focus(&mut self, ctx: &egui::Context) -> bool {
        if !self.open || self.game.is_none() {
            return false;
        }
        match ctx.input(|i| i.viewport().focused) {
            Some(true) => {
                self.had_focus = true;
                false
            }
            Some(false) => {
                let foreground = foreground_window();
                if foreground != 0 && foreground == self.game_window {
                    return false;
                }
                if !self.had_focus && (foreground == 0 || self.game_window == 0) {
                    return false;
                }
                // Alt+Tab already selected another window. Hide until the game returns.
                self.retire_confirm_stop();
                self.suspended = true;
                self.game_front = false;
                self.checked = None;
                self.foreground_check = None;
                self.passthrough = None;
                #[cfg(windows)]
                ctx.send_viewport_cmd(egui::ViewportCommand::Visible(false));
                repaint_fallback(ctx);
                true
            }
            _ => false,
        }
    }

    fn win(&self, w: Win) -> WinState {
        self.panels.get(w)
    }

    fn win_mut(&mut self, w: Win) -> &mut WinState {
        self.panels.get_mut(w)
    }

    fn show_panel(&mut self, win: Win) {
        if win == Win::Notes {
            self.notes.request_retry();
        }
        self.panels.show_panel(win);
    }

    fn close_panel(&mut self, win: Win) {
        if win == Win::Notes {
            self.notes.retry = None;
        }
        self.panels.close_panel(win);
    }

    pub(crate) fn open_ingame_panel(
        &mut self,
        item: crate::bigpicture::steam_skin_overlay::OverlayMenuItem,
        app_id: model::AppId,
    ) {
        use crate::bigpicture::steam_skin_overlay::{OverlayFocusTarget, OverlayMenuItem};
        if self.confirm_stop.is_some() { return; }
        self.steam_drawer_focus = OverlayFocusTarget::MenuItem(item);
        match item {
            OverlayMenuItem::Overview => self.show_panel(Win::Overview),
            OverlayMenuItem::Achievements => {
                if app_id != 0 {
                    self.achievements.open(
                        crate::builtin::hub::View::Achievements {
                            app: app_id,
                            friend: None,
                        },
                        true,
                    );
                }
                self.show_panel(Win::Achievements);
            }
            OverlayMenuItem::Guides => {
                if app_id != 0 {
                    self.community
                        .open(crate::builtin::hub::View::Guides(app_id), true);
                }
                self.show_panel(Win::Community);
            }
            OverlayMenuItem::Notes => {
                self.show_panel(Win::Notes);
            }
            OverlayMenuItem::Timer => {
                self.show_panel(Win::Timer);
            }
            OverlayMenuItem::Friends => {
                self.show_panel(Win::Friends);
            }
            OverlayMenuItem::ControllerSettings => {
                self.show_panel(Win::Controller);
            }
            OverlayMenuItem::Screenshots => {
                self.screenshots_dirty = true;
                self.show_panel(Win::Screenshots);
            }
            OverlayMenuItem::GameRecording => {
                self.recording_toolbar_open = true;
            }
            // Exit's real drawer entry must supply a reviewed producer route.
            OverlayMenuItem::ExitGame => {}
        }
    }

    fn retire_confirm_stop(&mut self) {
        if let Some(ticket) = self.confirm_stop.take().and_then(|prompt| prompt.route.force_ticket()) {
            self.force_cancel_pending = Some(ticket);
        }
    }

    fn open_stop_review(&mut self, app_id: AppId, stamp: OverlayStopStamp, route: GameStopReview) {
        let Some(game) = self.game.filter(|(id, _)| *id == app_id && *id != 0) else { return; };
        if !self.open || self.confirm_stop.is_some() { return; }
        self.confirm_stop = Some(ConfirmStopPrompt { game, stamp, route,
            focus: ConfirmStopChoice::Cancel, first_frame: None, presented: None });
    }

    fn stop_review_current(&self, stamp: OverlayStopStamp, state: &client::State) -> bool {
        self.open && self.confirm_stop.as_ref().is_some_and(|p|
            self.game == Some(p.game) && p.stamp == stamp && p.route.is_current(state, p.game.0))
    }

    /// `None` means no client command, including both ways to dismiss.
    fn handle_confirm_stop(&mut self, input: ConfirmStopInput, stamp: OverlayStopStamp, state: &client::State) -> Option<Command> {
        if !self.stop_review_current(stamp, state) {
            return self.confirm_stop.take().and_then(|prompt| prompt.route.cancel_command());
        }
        let prompt = self.confirm_stop.as_mut()?;
        let button = if prompt.route.information().is_some() {
            // The informational presentation only offers Back. Even an
            // obsolete higher-layer Stop edge cannot select or confirm it.
            match input {
                ConfirmStopInput::Back | ConfirmStopInput::Accept
                | ConfirmStopInput::Click(ConfirmStopChoice::Cancel) => ConfirmStopChoice::Cancel,
                _ => return None,
            }
        } else {
            match input {
                ConfirmStopInput::Select(choice) => {
                    prompt.focus = choice;
                    return None;
                }
                ConfirmStopInput::Back => ConfirmStopChoice::Cancel,
                ConfirmStopInput::Accept => prompt.focus,
                ConfirmStopInput::Click(choice) => choice,
            }
        };
        // Consume the prompt before returning a command: a repeat, second
        // device, or second egui pass cannot stop the same game twice.
        let mut prompt = self.confirm_stop.take()?;
        use crate::bigpicture::steam_skin_overlay::{OverlayFocusTarget, OverlayMenuItem};
        self.steam_drawer_focus = OverlayFocusTarget::MenuItem(OverlayMenuItem::ExitGame);
        if button != ConfirmStopChoice::Stop { return prompt.route.cancel_command(); }
        let command = prompt.route.consume_command(state, prompt.game.0)?;
        if matches!(&command, Command::StopGameReviewed { .. } | Command::ForceExitReviewed { .. }) {
            // The real actor receipt, not dispatch, controls the closing display.
            self.confirm_stop = Some(ConfirmStopPrompt {
                // consume_command() already consumed the exact reviewed authority.
                focus: ConfirmStopChoice::Cancel, first_frame: None, presented: None, ..prompt
            });
        }
        Some(command)
    }

    pub(crate) fn is_recording(&self) -> bool {
        crate::bigpicture::system::recording::RecordingManager::global()
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .is_recording()
    }

    pub(crate) fn recording_elapsed_secs(&self) -> u64 {
        crate::bigpicture::system::recording::RecordingManager::global()
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .elapsed_secs(unix_now_secs())
    }

    // Overlay is a navigation surface only. Capture and all save receipts
    // are owned by the root recording service and its consent page.
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    pub(crate) fn recording_covers_game(&self) -> bool {
        self.is_visible() || self.active_panel_pin_opacity().0
    }

    pub(crate) fn toggle_active_panel_pin(&mut self) -> bool {
        self.panels.toggle_active_pin(self.enabled)
    }

    pub(crate) fn step_active_panel_opacity(&mut self, delta: f32) -> f32 {
        self.panels.step_active_opacity(delta)
    }

    pub(crate) fn active_panel_pin_opacity(&self) -> (bool, f32) {
        self.panels.active_pin_opacity(self.enabled)
    }

    fn retire_presentation(&mut self, app_id: AppId, boundary: session_isolation::PresentationBoundary) {
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        crate::odin_sway::text_target::revoke_overlay_focus_return();
        if let Some(s) = &self.ingame {
            release_overlay_focus(&s.ctx, true);
        }
        session_isolation::retire_presentation(
            app_id, boundary, &mut self.achievement_notifications, &mut self.screenshot_receipts,
            (&mut self.focused, &mut self.had_focus, &mut self.game_window),
        );
        self.capture_gate = Default::default();
        self.take_shot_requested = false;
        self.shot_pressed.store(false, Ordering::Release);
        self.pending.clear();
        self.achievement_window_visible = false;
        self.achievement_window_signature = [0; achievement_notifications::MAX_VISIBLE_TOASTS];
        self.last_toast_sig.clear();
        self.last_achievement_signature = [0; achievement_notifications::MAX_VISIBLE_TOASTS];
    }

    fn claim_capture(&mut self, key: screenshot_receipts::CaptureKey, now: Instant) -> bool {
        let busy = self.screenshot_saves.iter().any(|(job, _)| job.key == key);
        self.capture_gate.claim(key, busy, now)
    }

    /// A host grant and matching live transport are both required. Replacing the
    /// grant also revokes the old key/witnesses; the owner must bind its new key.
    pub(crate) fn set_managed_game_hud_path(&mut self, ctx: &egui::Context, path: Option<ManagedGameHudPath>) {
        if self.managed_game_hud.path != path {
            self.sync_managed_game_hud(ctx, None, None, false);
            self.managed_game_hud.path = path;
        }
    }

    /// Called by the current session/output owner, even when the QAM is closed.
    /// Unknown policy, permission loss, and Off all withdraw the old HUD.
    #[allow(dead_code)] // W15-10 owns the lifecycle/QAM producer.
    pub(crate) fn sync_managed_game_hud(
        &mut self,
        ctx: &egui::Context,
        key: Option<ManagedGameHudKey>,
        level: Option<PerfOverlayLevel>,
        permitted: bool,
    ) {
        let key = key.filter(|key| key.app_id != 0
            && key.launch_revision != 0 && key.output_generation != 0
            && self.game.is_some_and(|(app, _)| app == key.app_id));
        let permitted = permitted && key.is_some();
        if !permitted { self.managed_game_hud.path = None; }
        if key.is_some() { self.managed_shortcut_hud = Default::default(); }
        if (self.managed_game_hud.key, self.managed_game_hud.level, self.managed_game_hud.permitted)
            == (key, level, permitted)
        {
            return;
        }
        self.managed_game_hud = ManagedGameHud { key, level, permitted, path: self.managed_game_hud.path, ..Default::default() };
        self.managed_game_hud.retire_evidence();
        self.standalone_sample.hide();
        self.present_history.clear();
        if let Some(session) = &self.ingame {
            session.wake_now();
        }
        ctx.request_repaint_of(egui::ViewportId::ROOT);
    }

    fn managed_hud_hook_bound(&self, key: ManagedGameHudKey) -> bool {
        self.ingame.as_ref().is_some_and(|s| s.is_active_for(Some(key.app_id))) && !self.suspended
    }

    /// The Wayland host may attach ONE non-interactive layer only for this lease.
    #[allow(dead_code)] // W15-06 owns the surface and output callback.
    pub(crate) fn managed_game_hud_layer(&self, key: ManagedGameHudKey) -> Option<PerfOverlayLevel> {
        let (level, path) = self.managed_game_hud.selection(key, self.managed_hud_hook_bound(key))?;
        (path == ManagedGameHudPath::NativeLayer && self.enabled && !self.suspended).then_some(level)
    }

    /// Draw once in an output-owned passive layer. This only creates meshes;
    /// callers acknowledge display separately through the real present callback.
    #[allow(dead_code)]
    pub(crate) fn paint_managed_game_hud_layer(
        &mut self, key: ManagedGameHudKey, ctx: &egui::Context,
        rt: &tokio::runtime::Runtime, battery_percent: Option<f32>,
        cached_temperatures: impl FnOnce(Instant, bool) -> (Option<f32>, Option<f32>),
        native_history: Option<&crate::bigpicture::perf_hud_layout::FrametimeRing>,
        appearance: crate::bigpicture::perf_hud_layout::HudAppearance,
    ) -> bool {
        self.paint_managed_game_hud_layer_with_snapshot(key, ctx, appearance, |overlay, level| {
            let title = overlay.game.map(|(id, _)| id);
            let launch = (key.app_id, key.launch_revision);
            let measured = if let Some(report) = basic_standalone_report_scope(level, true, key, title) {
                overlay.standalone_sample.sample_report_for_output(report, key.output_generation, rt, ctx)
            } else {
                let scope = standalone_scope(level, true, Some(launch), title);
                overlay.standalone_sample.sample_for_output(scope, key.output_generation, rt, ctx)
            };
            let snapshot = native_layer_hud_snapshot(level, native_history, battery_percent, measured);
            with_visible_host_temperatures(snapshot,
                level.is_visible() && title == Some(key.app_id), cached_temperatures)
        }).is_some()
    }

    fn paint_managed_game_hud_layer_with_snapshot(
        &mut self, key: ManagedGameHudKey, ctx: &egui::Context,
        appearance: crate::bigpicture::perf_hud_layout::HudAppearance,
        snapshot: impl FnOnce(&mut Self, PerfOverlayLevel) -> crate::bigpicture::perf_hud_layout::PerfHudSnapshot,
    ) -> Option<crate::bigpicture::perf_hud_layout::PerfHudLayout> {
        let level = self.managed_game_hud_layer(key)?;
        let snapshot = snapshot(self, level);
        paint_native_managed_perf_panel(ctx, level, &snapshot, appearance, (key.app_id, key.launch_revision))
    }

    /// An actual compositor-presented callback, never the egui build/commit.
    #[allow(dead_code)]
    pub(crate) fn note_managed_game_hud_layer_presented(
        &mut self, key: ManagedGameHudKey, level: PerfOverlayLevel, sequence: u64,
    ) {
        if sequence == 0 || self.managed_game_hud_layer(key) != Some(level) {
            return;
        }
        if self.managed_game_hud.layer_presented.is_some_and(|(_, _, previous)| sequence <= previous) {
            return;
        }
        self.managed_game_hud.layer_presented = Some((key, level, sequence));
    }

    /// Native-root resource retirement does not withdraw the selected layer
    /// or touch any Hook scope. Only its exact previously presented witness.
    pub(crate) fn retire_managed_game_hud_layer_presented(&mut self, key: ManagedGameHudKey,
        level: PerfOverlayLevel) {
        if self.managed_game_hud.layer_presented.is_some_and(|(owner,shown,_)|owner==key && shown==level) {
            self.managed_game_hud.layer_presented=None;
        }
    }

    #[allow(dead_code)]
    pub(crate) fn managed_game_hud_receipt(&self, key: ManagedGameHudKey) -> Option<ManagedGameHudReceipt> {
        if self.suspended {
            return None;
        }
        let (effective_level, path) =
            self.managed_game_hud.selection(key, self.managed_hud_hook_bound(key))?;
        let presented_sequence = (path == ManagedGameHudPath::NativeLayer)
            .then_some(self.managed_game_hud.layer_presented).flatten()
            .filter(|(owner, level, _)| *owner == key && *level == effective_level)
            .map(|(_, _, sequence)| sequence);
        let sample_age = (path == ManagedGameHudPath::Hook)
            .then(|| self.managed_game_hud.hook_fps(key, Instant::now()).map(|(_, age)| age)).flatten();
        Some(ManagedGameHudReceipt { path, effective_level, presented_sequence, sample_age })
    }

    /// Only the private native host may display this scope. A level is a
    /// saved request, not an acknowledgement. Steam and shortcut lanes are
    /// mutually exclusive without borrowing an AppId.
    pub(crate) fn sync_managed_shortcut_hud(&mut self, ctx: &egui::Context,
        key: Option<ManagedShortcutHudKey>, level: Option<PerfOverlayLevel>, permitted: bool) {
        let permitted = permitted && self.enabled && !self.suspended && self.game.is_none() && self.ingame.is_none();
        if self.managed_shortcut_hud.sync(key, level, permitted, Instant::now()) {
            ctx.request_repaint_of(egui::ViewportId::ROOT);
        }
    }
    pub(crate) fn managed_shortcut_hud_layer(&self, key: ManagedShortcutHudKey) -> Option<PerfOverlayLevel> {
        if !self.enabled || self.suspended || self.game.is_some() || self.ingame.is_some() { return None; }
        self.managed_shortcut_hud.selection(key, Instant::now())
    }
    pub(crate) fn paint_managed_shortcut_hud_layer(&mut self, key: ManagedShortcutHudKey,
        ctx: &egui::Context, battery_percent: Option<f32>,
        cached_temperatures: impl FnOnce(Instant, bool) -> (Option<f32>, Option<f32>)) -> bool {
        use crate::bigpicture::{perf_hud_layout, quick_access::framegen_status};
        let Some(level) = self.managed_shortcut_hud_layer(key) else { return false; };
        // No per-game telemetry is inferred from this window or profile. The
        // stock HUD keeps its honest unavailable fields; battery and cached
        // host temperatures are device-wide. No Steam sample or capture API is used.
        let snapshot = perf_hud_snapshot_for_overlay(None, &Default::default(), battery_percent,
            false, Default::default());
        let snapshot = with_visible_host_temperatures(snapshot, level.is_visible(), cached_temperatures);
        framegen_status::with_standalone_snapshot(ctx, || {
            perf_hud_layout::paint_perf_hud_current_locale(ctx, level, &snapshot, perf_hud_layout::HudCorner::TopLeft).is_some()
        })
    }
    pub(crate) fn note_managed_shortcut_hud_layer_presented(&mut self, key: ManagedShortcutHudKey,
        level: PerfOverlayLevel, seq: u64) {
        if self.managed_shortcut_hud_layer(key) == Some(level) {
            self.managed_shortcut_hud.note(key, level, seq, Instant::now());
        }
    }
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    pub(crate) fn retire_managed_shortcut_hud_layer_presented(
        &mut self, key: ManagedShortcutHudKey, level: PerfOverlayLevel,
    ) {
        self.managed_shortcut_hud.retire_presentation(key, level);
    }
    pub(crate) fn managed_shortcut_hud_receipt(&self, key: ManagedShortcutHudKey) -> Option<ManagedGameHudReceipt> {
        self.managed_shortcut_hud_layer(key)?;
        self.managed_shortcut_hud.receipt(key, Instant::now())
    }

    fn renderer_boundary(&mut self) {
        revoke_pending_screenshot();
        self.managed_shortcut_hud = Default::default();
        self.managed_game_hud = ManagedGameHud::default();
        self.standalone_sample.hide();
        self.fps = None;
        self.present_history.clear();
        let app_id = self.game.map_or(0, |(id, _)| id);
        self.retire_presentation(app_id, session_isolation::PresentationBoundary::Renderer);
        self.screenshot_saves.clear();
        self.post_game_shots = Default::default();
        self.panels.clear_for_account();
        self.editor_epoch = self.editor_epoch.wrapping_add(1);
        self.retire_confirm_stop();
        self.open = false;
        self.suspended = false;
        self.pressed.store(false, Ordering::Release);
        self.checked = None;
        self.foreground_check = None;
        self.game_hypr_addr = None;
        self.game_hypr_ws = None;
        self.hypr_placed = false;
        #[cfg(target_os = "linux")]
        self.hypr_state.lock().unwrap_or_else(|e| e.into_inner()).cancel_placement();
    }

    fn retire_game_tools(&mut self) {
        self.editor_epoch = self.editor_epoch.wrapping_add(1);
        self.close_panel(Win::Notes);
        self.close_panel(Win::Screenshots);
        self.close_panel(Win::Community);
        self.close_panel(Win::Timer);
        self.close_panel(Win::Pages);
        self.timer = OverlayTimerState::new();
        self.guide_toc_open = false;
        self.guide_toc_selected = None;
        self.recording_toolbar_open = false;
        self.community = Default::default();
        self.pages.clear();
        self.tab = None;
        self.raise_pages = false;
        self.steam_link.clear();
        self.pending_steam_links.clear();
        // Leave registry_page intact here: logic() restores desktop navigation.
    }

    pub(crate) fn clear_account_ui(&mut self) {
        self.retire_confirm_stop();
        self.flush_notes();
        self.next_renderer = None;
        self.open = false;
        self.suspended = false;
        self.pressed.store(false, Ordering::Relaxed);
        self.screenshot_saves.clear();
        self.post_game_shots = Default::default();
        self.last_shot_origin = None;
        self.screenshot_receipts.clear();
        self.screenshots.clear();
        self.screenshots_dirty = true;
        self.take_shot_requested = false;
        self.shot_pressed.store(false, Ordering::Relaxed);
        self.last_toast_sig.clear();
        self.last_achievement_signature = [0; achievement_notifications::MAX_VISIBLE_TOASTS];
        // Preserve the running game, hotkeys, and controller routing while isolating
        // per-account notes and overlay panel state.
        self.notes = OverlayNotes::default();
        self.show_chord_sheet = false;
        self.steam_drawer_focus = crate::bigpicture::steam_skin_overlay::OverlayFocusTarget::ResumeGame;
        self.chat_with = None;
        self.group_ui = Default::default();
        self.input.clear();
        self.search.clear();
        self.pending.clear();
        self.editor_epoch = self.editor_epoch.wrapping_add(1);
        self.pending_steam_links.clear();
        self.steam_link.clear();
        self.pages.clear();
        self.tab = None;
        self.registry_page = None;
        self.raise_pages = false;
        self.community = Default::default();
        self.achievements = Default::default();
        self.retire_presentation(0, session_isolation::PresentationBoundary::LaunchOrAccount);
        self.timer = OverlayTimerState::new();
        self.guide_toc_open = false;
        self.guide_toc_selected = None;
        self.recording_toolbar_open = false;
        self.panels.clear_for_account();
        if let Some(session) = &self.ingame {
            crate::builtin::chat_render::clear_account_ui(&session.ctx);
        }
    }

    pub(crate) fn show_page(&mut self, page: String, arg: Option<String>) {
        let id = if let Some(existing) = self.pages.iter().find(|tab| tab.page == page && tab.arg == arg) {
            existing.id
        } else {
            self.next_tab += 1;
            self.pages.push(PageTab { id: self.next_tab, page, arg });
            self.next_tab
        };
        self.tab = Some(id);
        self.raise_pages = true;
        self.show_panel(Win::Pages);
    }

    pub(crate) fn desktop_navigation_changed(&mut self) {
        self.registry_page = None;
    }

    pub(crate) fn is_visible(&self) -> bool {
        self.open && !self.suspended
    }

    pub(crate) fn open_for_game_request(&mut self, ctx: &egui::Context) {
        if !self.open && self.enabled && self.game.is_some() {
            self.toggle();
        }
        repaint_fallback(ctx);
    }

    pub(crate) fn game_has_focus(&self, local: &local::LocalState) -> bool {
        self.enabled && self.game.is_some_and(|(id, _)| {
            local.games.iter().find(|game| game.app_id == id)
                .is_some_and(|game| foreground_is_in(&game.install_dir))
        })
    }

    pub(crate) fn accepts_game_request(&self, app_id: AppId) -> bool {
        self.enabled && self.game.is_some_and(|(id, _)| id == app_id)
    }

    fn any_pinned(&self) -> bool {
        self.panels.any_pinned(self.enabled, self.chat_with.is_some())
    }
}

#[cfg(windows)]
fn foreground_window() -> isize {
    unsafe { windows_sys::Win32::UI::WindowsAndMessaging::GetForegroundWindow() as isize }
}
#[cfg(target_os = "linux")]
fn foreground_window() -> isize {
    x11::active_window().map(|w| w as isize).unwrap_or(0)
}
#[cfg(not(any(windows, target_os = "linux")))]
fn foreground_window() -> isize {
    0
}

/// Check whether a Windows executable path is strictly inside `dir` (respecting
/// path-component boundaries so `C:\Games\App` never matches `C:\Games\App2\...`).
#[cfg(any(windows, test))]
fn win_exe_in_dir(exe: &str, dir: &str) -> bool {
    let exe = exe.to_lowercase().replace('/', "\\");
    let dir = dir.to_lowercase().replace('/', "\\");
    let trimmed = dir.trim_end_matches('\\');
    if trimmed.is_empty() {
        return false;
    }
    let prefix = format!("{trimmed}\\");
    exe.starts_with(&prefix)
}

/// The focused window belongs to a program inside `dir` (the game's folder).
#[cfg(windows)]
fn foreground_is_in(dir: &std::path::Path) -> bool {
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::System::Threading::{OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW};
    use windows_sys::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, GetWindowThreadProcessId};
    unsafe {
        let hwnd = GetForegroundWindow();
        if hwnd.is_null() {
            return false;
        }
        let mut pid = 0u32;
        GetWindowThreadProcessId(hwnd, &mut pid);
        if pid == 0 || pid == std::process::id() {
            return false;
        }
        let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if process.is_null() {
            return false;
        }
        let mut buf = [0u16; 1024];
        let mut len = buf.len() as u32;
        let ok = QueryFullProcessImageNameW(process, 0, buf.as_mut_ptr(), &mut len) != 0;
        CloseHandle(process);
        if !ok {
            return false;
        }
        let exe = String::from_utf16_lossy(&buf[..len as usize]);
        win_exe_in_dir(&exe, &dir.display().to_string())
    }
}
#[cfg(target_os = "linux")]
fn foreground_probe(dir: &std::path::Path) -> ForegroundProbe {
    let our_pid = std::process::id();
    if crate::hyprland::is_available() {
        if let Some(aw) = crate::hyprland::active_window() {
            if aw.pid != our_pid && process_in(aw.pid, dir) {
                return ForegroundProbe {
                    in_game: true,
                    game_window: None,
                    hypr_window: Some((aw.address, aw.workspace_id, aw.workspace_name)),
                };
            }
            return ForegroundProbe {
                in_game: false,
                game_window: None,
                hypr_window: None,
            };
        }
    }
    ForegroundProbe {
        in_game: foreground_is_in(dir),
        game_window: None,
        hypr_window: None,
    }
}
#[cfg(not(target_os = "linux"))]
fn foreground_probe(dir: &std::path::Path) -> ForegroundProbe {
    let window = foreground_window();
    let game_window = (window != 0 && foreground_is_in(dir) && window == foreground_window()).then_some(window);
    ForegroundProbe {
        in_game: game_window.is_some(),
        game_window,
        hypr_window: None,
    }
}

/// Linux: the focused X window (games run on X11 or XWayland) belongs to a
/// process whose program, folder or command line is inside the game's
/// folder. Proton games are Wine processes, so their command line holds the
/// game's Windows path (`Z:\home\…\Game.exe`).
#[cfg(target_os = "linux")]
fn foreground_is_in(dir: &std::path::Path) -> bool {
    let Some(pid) = x11::active_window().and_then(x11::window_pid) else { return false };
    if pid == std::process::id() {
        return false;
    }
    process_in(pid, dir)
}
#[cfg(not(any(windows, target_os = "linux")))]
fn foreground_is_in(_: &std::path::Path) -> bool {
    false
}

/// A process runs from `dir`: its executable, working directory or any
/// command-line argument (Wine paths too) is inside it.
#[cfg(target_os = "linux")]
fn process_in(pid: u32, dir: &std::path::Path) -> bool {
    let dir = dir.to_string_lossy().trim_end_matches('/').to_lowercase();
    if dir.is_empty() {
        return false;
    }
    let inside = |p: &str| {
        let p = wine_to_unix(p).to_lowercase();
        p == dir || p.starts_with(&format!("{dir}/"))
    };
    let proc_ = std::path::PathBuf::from(format!("/proc/{pid}"));
    for link in ["exe", "cwd"] {
        if std::fs::read_link(proc_.join(link)).is_ok_and(|p| inside(&p.to_string_lossy())) {
            return true;
        }
    }
    std::fs::read(proc_.join("cmdline")).is_ok_and(|c| c.split(|b| *b == 0).any(|a| !a.is_empty() && inside(&String::from_utf8_lossy(a))))
}

/// `Z:\home\me\Game.exe` (Wine's drive for `/`) → `/home/me/Game.exe`;
/// other paths unchanged.
#[cfg(target_os = "linux")]
fn wine_to_unix(p: &str) -> String {
    match p.get(..2) {
        Some(d) if d.eq_ignore_ascii_case("z:") => p[2..].replace('\\', "/"),
        _ => p.to_string(),
    }
}

#[cfg(windows)]
fn give_focus(window: isize) {
    if window != 0 {
        unsafe { windows_sys::Win32::UI::WindowsAndMessaging::SetForegroundWindow(window as _) };
    }
}
#[cfg(target_os = "linux")]
fn give_focus(window: isize) {
    if window != 0 {
        x11::activate(window as u32);
    }
}
#[cfg(not(any(windows, target_os = "linux")))]
fn give_focus(_: isize) {}

/// The few X11 calls the overlay needs, on one shared connection.
#[cfg(target_os = "linux")]
mod x11 {
    use std::sync::{Mutex, OnceLock};
    use x11rb::connection::Connection;
    use x11rb::protocol::xproto::{AtomEnum, ClientMessageEvent, ConnectionExt, EventMask};
    use x11rb::rust_connection::RustConnection;

    struct X {
        conn: RustConnection,
        root: u32,
        active: u32,
        pid: u32,
    }

    fn x() -> Option<&'static Mutex<X>> {
        static X11: OnceLock<Option<Mutex<X>>> = OnceLock::new();
        X11.get_or_init(|| {
            let (conn, screen) = x11rb::connect(None).map_err(|e| tracing::info!("overlay: no X11 display ({e})")).ok()?;
            let root = conn.setup().roots.get(screen)?.root;
            let atom = |name: &str| conn.intern_atom(false, name.as_bytes()).ok()?.reply().ok().map(|r| r.atom);
            let (active, pid) = (atom("_NET_ACTIVE_WINDOW")?, atom("_NET_WM_PID")?);
            Some(Mutex::new(X { conn, root, active, pid }))
        })
        .as_ref()
    }

    fn property_u32(x: &X, window: u32, prop: u32, kind: AtomEnum) -> Option<u32> {
        let r = x.conn.get_property(false, window, prop, kind, 0, 1).ok()?.reply().ok()?;
        r.value32()?.next()
    }

    /// The window the window manager says is in front.
    pub fn active_window() -> Option<u32> {
        let x = x()?.lock().ok()?;
        property_u32(&x, x.root, x.active, AtomEnum::WINDOW).filter(|w| *w != 0)
    }

    /// The process that owns a window (`_NET_WM_PID`).
    pub fn window_pid(window: u32) -> Option<u32> {
        let x = x()?.lock().ok()?;
        property_u32(&x, window, x.pid, AtomEnum::CARDINAL).filter(|p| *p != 0)
    }

    /// Ask the window manager to bring a window to the front and focus it.
    pub fn activate(window: u32) {
        let Some(Ok(x)) = x().map(|m| m.lock()) else { return };
        // Source 2: a pager-like request, which window managers honour.
        let ev = ClientMessageEvent::new(32, window, x.active, [2u32, x11rb::CURRENT_TIME, 0, 0, 0]);
        let mask = EventMask::SUBSTRUCTURE_REDIRECT | EventMask::SUBSTRUCTURE_NOTIFY;
        let _ = x.conn.send_event(false, x.root, mask, ev);
        let _ = x.conn.flush();
    }
}

#[cfg(all(test, target_os = "linux"))]
mod linux_tests {
    #[test]
    fn wine_paths_become_unix_paths() {
        assert_eq!(super::wine_to_unix(r"Z:\home\me\Games\Celeste\Celeste.exe"), "/home/me/Games/Celeste/Celeste.exe");
        assert_eq!(super::wine_to_unix("/usr/bin/foo"), "/usr/bin/foo");
    }

    #[test]
    fn finds_this_process_in_its_own_folder() {
        let exe = std::env::current_exe().unwrap();
        assert!(super::process_in(std::process::id(), exe.parent().unwrap()));
        assert!(!super::process_in(std::process::id(), std::path::Path::new("/nonexistent-aurora-dir")));
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RendererRoute {
    Active,
    Launching,
    Unrelated,
}

// A newly attached renderer may precede its own GameStarted event.
pub(crate) fn accepts_stop(current: Option<AppId>, renderer: Option<AppId>, stopped: AppId) -> bool {
    current.or(renderer).is_none_or(|id| id == stopped)
}

fn renderer_route(current: Option<AppId>, launching: Option<AppId>, incoming: AppId) -> RendererRoute {
    // Preserve the existing early handshake and attached-game path when idle.
    if current == Some(incoming) || (current.is_none() && launching.is_none_or(|id| id == incoming)) {
        RendererRoute::Active
    } else if launching == Some(incoming) {
        RendererRoute::Launching
    } else {
        RendererRoute::Unrelated
    }
}

#[cfg(test)]
mod renderer_tests {
    use super::{RendererRoute::*, accepts_stop, drain_captures, renderer_route};

    #[test]
    fn late_stop_keeps_the_current_or_early_renderer() {
        assert!(!accepts_stop(Some(2), Some(1), 1));
        assert!(!accepts_stop(None, Some(2), 1));
        assert!(accepts_stop(Some(2), Some(1), 2));
        assert!(accepts_stop(None, Some(1), 1));
    }
    use crate::ingame::PollResult;

    #[test]
    fn drain_stops_at_empty_or_eof_after_consecutive_captures() {
        for alive in [false, true] {
            let event = |shot: Option<(u32, u32, Vec<u8>)>, saved: Option<bool>| PollResult {
                alive: shot.is_some() || saved.is_some() || alive,
                opened: Some(true), fps: Some(45), screenshot_rgb: shot, screenshot_saved: saved,
            };
            let mut queued = [
                event(Some((1, 1, vec![1; 3])), None),
                event(None, Some(true)),
                event(Some((1, 1, vec![2; 3])), None),
                event(None, None),
            ].into_iter();
            let mut seen = Vec::new();
            drain_captures(|| queued.next().unwrap(), |res| {
                seen.push(res.screenshot_rgb.map(|(_, _, data)| data[0]));
            });
            assert_eq!(seen, [Some(1), None, Some(2)]);
        }
    }

    #[test]
    fn another_renderer_cannot_take_over_during_play() {
        assert_eq!(renderer_route(Some(1), Some(2), 1), Active);
        assert_eq!(renderer_route(Some(1), Some(2), 2), Launching);
        assert_eq!(renderer_route(Some(2), None, 2), Active);
        assert_eq!(renderer_route(Some(2), None, 1), Unrelated);
        assert_eq!(renderer_route(None, Some(2), 2), Active);
        assert_eq!(renderer_route(None, None, 1), Active);
    }
}

// A late error belongs to the receipt log only. Never consume a successful gallery request.
fn failed_shot_disposition(current: bool, ended: bool, launcher: bool) -> (bool, bool) {
    (current || ended || launcher, current || launcher)
}

#[cfg(test)]
#[test]
fn w114_qa_sway_capture_flags_and_renderer_f12_mapping_are_blocked() {
    let flag=AtomicBool::new(true); // even an old pending flag must be retired
    assert!(!queue_sway_screenshot(false,&flag));
    assert!(!flag.load(Ordering::Acquire));
    assert!(queue_sway_screenshot(true,&flag));
    assert!(flag.load(Ordering::Acquire));
    assert_eq!(renderer_screenshot_vk(true),0x7B);
    assert_eq!(renderer_screenshot_vk(false),u32::MAX);
    // Zero is ignored by the existing renderer config protocol.
    assert_ne!(renderer_screenshot_vk(false),0);
}

#[cfg(test)]
#[test]
fn post_game_error_is_logged_but_not_announced() {
    assert_eq!(failed_shot_disposition(false, true, false), (true, false));
    assert_eq!(failed_shot_disposition(false, false, false), (false, false));
    assert_eq!(failed_shot_disposition(true, false, false), (true, true));
    assert_eq!(failed_shot_disposition(false, false, true), (true, true));
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum OverlayCapturePhase {
    Unavailable,
    Idle,
    Running(AppId),
    Closing(AppId),
}

impl OverlayCapturePhase {
    fn project(
        account_ready: bool, launch_pending: bool, closing: bool,
        actor_game: Option<AppId>, overlay_game: Option<AppId>,
    ) -> Self {
        if !account_ready || launch_pending { return Self::Unavailable; }
        match (actor_game, overlay_game) {
            (Some(actor), Some(overlay)) if actor != 0 && actor == overlay => {
                if closing { Self::Closing(actor) } else { Self::Running(actor) }
            }
            (None, None) => Self::Idle,
            _ => Self::Unavailable,
        }
    }

    // Closing retires new commands, not completion of a save already
    // admitted for this exact game. Idle is separate and needs the ended lease.
    fn receipt_game(self) -> Option<AppId> {
        match self {
            Self::Running(app) | Self::Closing(app) => Some(app),
            _ => None,
        }
    }

    fn window_can_capture(self, game: AppId, renderer: Option<AppId>, native: bool, input: bool) -> bool {
        !native && input && self == Self::Running(game) && renderer == Some(game)
    }
}

fn overlay_capture_phase(app: &SteamApp) -> OverlayCapturePhase {
    let actor_game = app.state.playing;
    OverlayCapturePhase::project(
        !app.demo && !app.exiting && app.state.phase == client::state::Phase::LoggedIn
            && model::account_id(app.state.steam_id) != 0,
        app.state.launching.is_some()
            || app.launch_popup.as_ref().is_some_and(|p| matches!(p.stage, crate::launch_popup::Stage::Launching)),
        actor_game.is_some_and(|id| app.state.game_exit_status(id) == client::GameExitStatus::Closing),
        actor_game,
        app.overlay.game.map(|(id, _)| id),
    )
}

fn active_overlay_renderer(overlay: Option<AppId>, actor: Option<AppId>) -> Option<AppId> {
    overlay.filter(|id| *id != 0 && actor == Some(*id))
}

fn renderer_capture_owner(app: &SteamApp) -> screenshot_receipts::RendererCaptureOwner {
    screenshot_receipts::RendererCaptureOwner {
        steam_id: app.state.steam_id,
        launch_epoch: app.state.launch_epoch,
        login_generation: app.qam_identity_epochs().0,
    }
}

fn current_renderer_capture_key(
    app: &SteamApp, ctx: &egui::Context, app_id: AppId,
) -> Option<screenshot_receipts::CaptureKey> {
    screenshot_receipts::CaptureKey::bound_renderer(ctx, renderer_capture_owner(app))
        .filter(|key| key.game == app_id && key.is_current(model::account_id(app.state.steam_id), app.overlay.game))
}

#[cfg(test)]
#[test]
fn w52_overlay_capture_lifecycle_uses_actor_and_original_game_never_an_old_window() {
    use OverlayCapturePhase::*;
    let phase = |ready, pending, closing, actor, overlay| {
        OverlayCapturePhase::project(ready, pending, closing, actor, overlay)
    };
    assert_eq!(phase(true, false, false, None, None), Idle);
    assert_eq!(phase(true, true, false, None, Some(7)), Unavailable);
    assert_eq!(phase(true, false, false, Some(7), None), Unavailable);
    assert_eq!(phase(true, false, false, Some(8), Some(7)), Unavailable);
    assert_eq!(phase(false, false, false, Some(7), Some(7)), Unavailable);
    let live = phase(true, false, false, Some(7), Some(7));
    assert_eq!(live, Running(7));
    assert_eq!(live.receipt_game(), Some(7));
    assert!(live.window_can_capture(7, Some(7), false, true));
    assert!(!live.window_can_capture(7, Some(8), false, true));
    assert!(!live.window_can_capture(7, Some(7), true, true));
    assert!(!live.window_can_capture(7, Some(7), false, false));
    let closing = phase(true, false, true, Some(7), Some(7));
    assert_eq!(closing, Closing(7));
    assert_eq!(closing.receipt_game(), Some(7));
    assert!(!closing.window_can_capture(7, Some(7), false, true));
    assert_eq!(phase(true, false, false, Some(8), Some(8)).receipt_game(), Some(8));
    assert_eq!(active_overlay_renderer(Some(7), None), None);
    assert_eq!(active_overlay_renderer(Some(7), Some(8)), None);
    assert_eq!(active_overlay_renderer(Some(8), Some(8)), Some(8));
}

/// Public captures may only retire after this tick's live renderer and ROOT
/// validation; ordinary completed saves retain their existing end-game route.
fn drain_shot_workers(jobs: &mut Vec<(screenshot_receipts::CaptureWorker, ShotOrigin)>,
    ctx: &egui::Context, public: bool, poll_now: Instant, mut finish: impl FnMut(shot_route::Ticket),
) -> Vec<(screenshot_receipts::CaptureKey, ShotOrigin, Result<std::path::PathBuf, String>)> {
    let mut completed_saves = Vec::new();
    jobs.retain_mut(|(job, source)| {
        if source.is_public() != public { return true; }
        if let ShotOrigin::PublicPerformanceHud { ticket, proof } = *source {
            if !client::ingame::parent_screenshot_allowed()
                || !shot_route::public_receipt_live(ticket, proof, poll_now)
            {
                finish(ticket);
                return false; // Drop the receiver; never publish a revoked result.
            }
        }
        if let Some(result) = job.poll(poll_now) {
            if let ShotOrigin::NativeGameFrame { ticket } = *source {
                // Also handles a disconnected/timed-out publisher. Only A's
                // serial is retired; an already-admitted B remains pending.
                finish(ticket);
            }
            completed_saves.push((job.key, *source, result));
            false
        } else {
            ctx.request_repaint_after_for(job.deadline.saturating_duration_since(poll_now), egui::ViewportId::ROOT);
            true
        }
    });
    completed_saves
}

fn poll_screenshot_saves(app: &mut SteamApp, ctx: &egui::Context, public: bool) {
    let now = ctx.input(|i| i.time);
    let completed_saves = drain_shot_workers(&mut app.overlay.screenshot_saves, ctx, public, Instant::now(), shot_route::finish);
    let current_account = model::account_id(app.state.steam_id);
    let phase = overlay_capture_phase(app);
    for (key, source, saved) in completed_saves {
        if let ShotOrigin::NativeGameFrame { ticket } | ShotOrigin::PublicPerformanceHud { ticket, .. } = source
            && key.launch != Some(ticket.launch) {
            shot_route::finish(ticket);
            continue; // A receipt cannot adopt a replacement launch of the same AppID.
        }
        let current = phase.receipt_game() == Some(key.game)
            && key.is_current(current_account, app.overlay.game);
        if let ShotOrigin::PublicPerformanceHud { ticket, proof } = source {
            let allowed = client::ingame::parent_screenshot_allowed()
                && current
                && shot_route::consume_public_receipt(ticket, proof, Instant::now());
            if !allowed { shot_route::finish(ticket); continue; }
        }
        if !client::ingame::parent_screenshot_allowed() {continue;}
        let screenshot_receipts::CaptureKey { game: origin_app, owner: origin_account, launch } = key;
        let same_account = origin_account != 0 && origin_account == current_account;
        let idle = phase == OverlayCapturePhase::Idle;
        let launcher_shot = same_account && idle && origin_app == 0 && launch.is_none();
        if let ShotOrigin::NativeGameFrame { ticket } = source {
            // A successful result from the sealed native publisher is bound
            // to the original full owner, login and game ticket. Do this
            // BEFORE receipt log/debounce/gallery/toast, not just at paint.
            let (login_generation,game_instance)=app.qam_identity_epochs();
            if app.demo || app.state.phase!=client::state::Phase::LoggedIn
                || !key.native_receipt_context(ticket.identity,app.state.steam_id,
                    app.state.launch_epoch,login_generation,current,idle,
                    app.state.playing,app.state.playing_revision,game_instance)
            {continue;}
        }
        let receipt_now = Instant::now();
        let ended = app.overlay.post_game_shots.accepts_ended(origin_app, origin_account, launch,
            current_account, idle, receipt_now);
        if !(current || launcher_shot || ended) { continue; }
        use screenshot_receipts::ManagedTerminalOrder;
        let terminal = match source {
            ShotOrigin::NativeGameFrame { ticket } | ShotOrigin::PublicPerformanceHud { ticket, .. } =>
                app.overlay.post_game_shots.managed_terminal(key, ticket.request_id()),
            _ => ManagedTerminalOrder::Fresh,
        };
        if terminal == ManagedTerminalOrder::Replay { continue; }
        let superseded = terminal == ManagedTerminalOrder::Superseded;
        // Worker success is only a candidate. A current/ended route may
        // observe its own generated path, but a missing, empty or replaced
        // non-regular result must not consume late-success/gallery effects.
        // Keep one file witness for logging, feedback and the Media refresh.
        let saved=saved.and_then(|path| screenshot_receipts::PersistedShot::observe(path)
            .ok_or_else(||t!("Capture unavailable.").to_owned()));
        match saved {
            Ok(saved) => {
                let path=saved.path();
                if current || launcher_shot { app.overlay.capture_gate.settled(key, receipt_now); }
                tracing::debug!("screenshot worker completed for app {origin_app}");
                let late = if ended {
                    app.overlay.post_game_shots.late_saved_effects(
                        origin_app, origin_account, launch, current_account, idle, receipt_now,
                    )
                } else {
                    screenshot_receipts::LateSavedShot::default()
                };
                // For an Odin game-only save, Media auto-open is a separate
                // preference from announcing this worker's terminal success.
                // The original launch lease still owns both decisions.
                let native_late_saved = matches!(source, ShotOrigin::NativeGameFrame { .. }) && late.notify;
                // Post-game management has its own opt-in lease; it must not
                // repopulate the retired in-game receipt log. A known duplicate
                // named success must not replay a toast or overwrite newer feedback.
                let newly_saved=(current||launcher_shot) && !superseded
                    && app.overlay.screenshot_receipts.record_persisted(origin_app,origin_account,&saved);
                if newly_saved {
                    app.overlay.last_shot_origin=Some((key,source));
                }
                // A once-delivered, witnessed save still exists even if its
                // feedback is superseded. Allow only the existing owned
                // refresh/launch lease; do not replace latest status.
                let current_save = current && (newly_saved || superseded);
                if current_save && let Some(start)=launch {
                    app.overlay.post_game_shots.record(origin_app,origin_account,start);
                }
                if late.open_gallery && app.prefs.bp_manage_screenshots_after_game && !app.demo
                    && app.state.phase == client::state::Phase::LoggedIn {
                    app.bigpicture.open_post_game_screenshots(origin_app, now);
                }
                app.overlay.screenshots_dirty |= current_save;
                let detail = if current {
                    String::new()
                } else if origin_app == 0 {
                    t!("Big Picture").into()
                } else {
                    app.state.app_name(origin_app).map(str::to_owned).unwrap_or_else(|| t!("App {id}", id = origin_app))
                };
                if newly_saved || late.open_gallery || native_late_saved || current_save {
                    present_saved_screenshot(app, key, source, now, &detail, Some(path), !superseded);
                }
            }
            Err(e) => {
                if superseded { continue; }
                tracing::warn!("streamed screenshot save failed");
                let (record, notify) = failed_shot_disposition(current, ended, launcher_shot);
                if record && !ended {
                    app.overlay.screenshot_receipts.record_failed(origin_app, origin_account, e.clone());
                }
                if notify {
                    match source {
                        ShotOrigin::NativeGameFrame { ticket } | ShotOrigin::PublicPerformanceHud { ticket, .. } => {
                            if let Some(proof) = shot_failure_scope(app, ticket) {
                                app.toast_scoped_shot_failure(now, proof, t!("Couldn't save screenshot"), &e);
                            }
                        }
                        _ => app.toast_screenshot_result(now, false, &e),
                    }
                }
            }
        }
    }
}

/// Pick up games that draw the overlay themselves and read what they sent.
fn poll_ingame(app: &mut SteamApp, ctx: &egui::Context) {
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    publish_screenshot_authority(app, ctx);
    let cue_owner = app.notification_app_owner().map(|owner| (owner, app.state.launch_epoch));
    if app.overlay.achievement_cues.take(app.overlay.game, cue_owner, Instant::now())
        && let Some((event_app, _)) = app.overlay.game
    {
        app.refresh_popups();
        if app.achievement_notification_sound(event_app) {
            play_local_achievement_sound(app);
        }
    }
    if !client::ingame::parent_screenshot_allowed() {
        app.overlay.discard_private_screenshots();
    }
    #[cfg(target_os = "linux")]
    if app.overlay.sway_retired.swap(false, Ordering::AcqRel) {
        app.overlay.renderer_boundary();
    }
    // Preserve the ordinary and native game-only post-game receipt drain.
    // Public screenshot results have a stricter active-only scope, below.
    poll_screenshot_saves(app, ctx, false);
    let current = active_overlay_renderer(app.overlay.game.map(|(id, _)| id), app.state.playing);
    if current.is_some_and(|id| app.overlay.ingame.as_ref().is_some_and(|s| s.conn.app_id != id)) {
        // GameStarted already reset A's UI. A request for B may have opened it again.
        retire_ingame(app, ctx);
        app.overlay.checked = None;
    }
    let waiting = app.overlay.next_renderer.take().filter(|c| {
        current == Some(c.app_id) || app.state.launching == Some(c.app_id)
    });
    for conn in waiting.into_iter().chain(client::ingame::take_new()) {
        match renderer_route(current, app.state.launching, conn.app_id) {
            RendererRoute::Active => {}
            RendererRoute::Launching => {
                app.overlay.next_renderer = Some(conn);
                continue;
            }
            RendererRoute::Unrelated => continue,
        }
        let session = renderer_session(app, ctx, conn);
        if session.conn.is_closed() {
            // An unbound dead connection has no authenticated launch lease.
            // Only retire_game drains a renderer still owned by its ending launch.
            continue;
        }
        if app.overlay.ingame.is_some() {
            // A replacement is not a final game stop. Discard old input/captures
            // rather than stamping buffered frames with the new connection.
            app.overlay.renderer_boundary();
            select_wayland_tearing(ctx, None);
            if let Some(mut old) = app.overlay.ingame.take() {
                let _ = old.sync_wayland_tearing(None);
                old.set_open(false);
                old.run(ctx, false, |_| {});
            }
        }
        // Shift+Tab still toggles overlay. Private QA assigns no mapped
        // screenshot key; incoming screenshot payloads are still rejected.
        session.send_config(client::ingame::wire::MOD_SHIFT, 0x09, 0,
            renderer_screenshot_vk(!cfg!(all(target_os = "linux", target_arch = "aarch64"))
                && client::ingame::parent_screenshot_allowed()));
        // Before publishing even a same-AppID replacement, invalidate the old
        // native/hook grant. Only the next foreground/output sync may rebind.
        app.overlay.sync_managed_game_hud(ctx, None, None, false);
        app.overlay.standalone_sample.hide();
        // Bind the capture owner on renderer admission, not on the first
        // asynchronous packet. An account boundary may preserve this peer
        // for input/layout; it must not acquire a different capture owner.
        if client::ingame::parent_screenshot_allowed() {
            let _ = screenshot_receipts::CaptureKey::for_admitted_renderer(
                session.conn.app_id, model::account_id(app.state.steam_id), app.overlay.game,
                !app.demo && app.state.phase == client::state::Phase::LoggedIn,
                current == Some(session.conn.app_id),
            ).and_then(|key| key.bind_renderer(&session.ctx, renderer_capture_owner(app)));
        }
        app.overlay.ingame = Some(session);
        // Let go of Shift+Tab now: the game handles it.
        app.overlay.checked = None;
        // A game can request a Steam page before its renderer connects.
        app.overlay.game_window = 0;
        app.overlay.suspended = false;
    }
    let enabled = app.overlay.enabled && app.prefs.overlay_enabled;
    // Consume global Sway screenshot binding/tick or direct F12 keypress in
    // both Big Picture and in-game modes.
    if app.overlay.shot_pressed.swap(false, Ordering::AcqRel) {
        // Sway F12 is intercepted by the compositor and can reach ROOT as
        // a flag rather than an egui key. Capture must own this same action.
        if crate::bigpicture::input::menu_chords::capture_external_screenshot(ctx) {
            app.overlay.take_shot_requested = false;
            revoke_pending_screenshot();
        } else {
            // The Sway/native hotkey producer already stamped its explicit request.
            // Never retarget an old event to the account/game now in the foreground.
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            { app.overlay.take_shot_requested = client::ingame::parent_screenshot_allowed(); }
            #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
            app.overlay.request_screenshot();
        }
    }
    if crate::bigpicture::input::menu_chords::direct_screenshot_edge(ctx) {
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        if client::ingame::parent_screenshot_allowed() {
            shot_route::request(Instant::now());
        }
        app.overlay.request_screenshot();
    }
    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
    process_screenshot_request(app, ctx, current);
    let wanted = current_render_intent(ctx).filter(|(login, i)| {
        is_steam_skin(app, ctx)
            && !app.demo
            && !app.overlay.suspended
            && app.state.phase == client::state::Phase::LoggedIn
            && app.state.steam_id == i.scope.owner
            && app.state.launch_epoch == *login
            && current == Some(i.scope.app_id)
            && app.state.playing == Some(i.scope.app_id)
            && app.state.playing_revision == i.scope.playing_revision
    });
    let tearing = tearing_feed(ctx);
    let tearing_wanted = tearing.lock().unwrap_or_else(|e| e.into_inner()).live(Instant::now())
        .filter(|(login, scope, _)| wanted.is_some_and(|(epoch, i)| epoch == *login && i.scope == *scope));
    let Some(s) = app.overlay.ingame.as_mut() else {
        tearing.lock().unwrap_or_else(|e| e.into_inner()).record(None, None, Instant::now());
        app.overlay.present_history.clear();
        write_render_status(ctx, wanted, None);
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        {
            // Game-only native capture needs no hook; a public shot does.
            process_screenshot_request(app, ctx, current, None);
            poll_screenshot_saves(app, ctx, true);
        }
        return;
    };
    let origin_app = s.conn.app_id;
    let res = s.poll();
    let feedback = s.sync_render(wanted.map(|(_, intent)| intent));
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    let public_render = wanted.zip(feedback).filter(|((_, intent), (scope, _))|
        res.alive && origin_app == scope.app_id && intent.scope == *scope)
        .map(|(wanted, (_, status))| (wanted, status));
    // C30 binds its tearing lane to the already-authenticated scope of this
    // very sync_render tick. A still-cached intent cannot stand in for it.
    let tearing_wanted = after_render_proof(tearing_wanted, origin_app, res.alive, feedback.as_ref().map(|(scope, _)| *scope));
    let lane = s.sync_wayland_tearing(tearing_wanted.map(|(_, scope, desired)| (scope, desired)));
    tearing.lock().unwrap_or_else(|e| e.into_inner()).record(tearing_wanted, lane, Instant::now());
    write_render_status(ctx, wanted, feedback);
    if wanted.is_some() && res.alive {
        ctx.request_repaint_after_for(
            std::time::Duration::from_millis(350),
            egui::ViewportId::ROOT,
        );
    }
    // A screenshot ends this poll early. Drain any queued input or EOF next frame.
    if res.screenshot_saved.is_some() || res.screenshot_rgb.is_some() {
        ctx.request_repaint();
    }
    if !res.alive {
        tracing::info!("in-game overlay connection closed");
        release_overlay_focus(&s.ctx, true);
        app.overlay.ingame = None;
        app.overlay.renderer_boundary();
        app.overlay.open = false;
        app.overlay.suspended = false;
        app.overlay.focused = false;
        app.overlay.had_focus = false;
        app.overlay.game_window = 0;
        app.overlay.fps = None;
        app.overlay.present_history.clear();
        app.overlay.checked = None;
        app.overlay.pressed.store(false, Ordering::Relaxed);
        return;
    }
    // The authorized renderer can replace its connection or swapchain
    // without changing the foreground HUD key. Use the already authenticated
    // offer returned by this sync, not the untagged FPS drained before it.
    let hook_stream_changed = wanted.zip(feedback.as_ref()).is_some_and(|((_, intent), (scope, status))| {
        enabled && intent.scope == *scope && scope.app_id == origin_app
            && app.overlay.managed_game_hud.observe_hook_stream(HudHookStream {
                scope: *scope, connection: status.half_rate.connection_generation,
                chain: status.half_rate.resource_generation,
            }, Instant::now())
    });
    if hook_stream_changed {
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        crate::odin_sway::text_target::revoke_overlay_focus_return();
        app.overlay.standalone_sample.hide();
        s.wake_now();
    }

    // Request only for the currently authorized L4 hook. The session verifies
    // the peer, connection, chain and freshness; never probe from L1/L2 or from
    // the passive native layer. A frame-rate report is not a present ticket.
    let detailed = wanted.map(|(_, intent)| intent.scope).filter(|scope| {
        let key = ManagedGameHudKey { app_id: scope.app_id, launch_revision: scope.playing_revision,
            output_generation: scope.output_generation };
        enabled && origin_app == key.app_id && app.overlay.managed_game_hud.selection(key, true)
            == Some((PerfOverlayLevel::FullVertical, ManagedGameHudPath::Hook))
    });
    let packet = detailed.and_then(|scope| s.present_intervals(scope));
    if app.overlay.present_history.update_timed(detailed, packet) {
        s.wake_now();
    }
    if let Some(fps) = res.fps {
        let key = app.overlay.managed_game_hud.key.filter(|key|
            enabled && key.app_id == origin_app && current == Some(origin_app)
            && app.state.playing == Some(origin_app)
            && app.state.playing_revision == key.launch_revision
            && app.overlay.managed_game_hud.permitted
            && app.overlay.managed_game_hud.path == Some(ManagedGameHudPath::Hook)
            && app.overlay.managed_game_hud.hook_sample_floor.is_some_and(|not_before| Instant::now() >= not_before)
            && app.overlay.managed_game_hud.level.is_some_and(PerfOverlayLevel::is_visible));
        if let Some(key) = key.filter(|_| fps > 0 && !hook_stream_changed) {
            app.overlay.managed_game_hud.hook_sample = Some((key, Instant::now(), fps));
            // FromGame::Fps is a windowed count, not a per-frame duration.
            s.wake_now();
        }
        app.overlay.fps = Some(fps);
    }
    if (!enabled || current != Some(origin_app)) && app.overlay.open {
        release_overlay_focus(&s.ctx, true);
        app.overlay.open = false;
        s.set_open(false);
    }
    let mut close_owned_renderer = false;
    if let Some(open) = res.opened {
        match session_isolation::evaluate_renderer_toggle(current, origin_app, enabled, open) {
            session_isolation::ToggleDecision::Allow => {
                if !app.overlay.open { app.overlay.retire_confirm_stop(); }
                #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                crate::odin_sway::text_target::revoke_overlay_focus_return();
                app.overlay.open = true;
                // No window to focus: the game keeps focus.
                app.overlay.focused = true;
                app.overlay.game_window = 0;
            }
            session_isolation::ToggleDecision::Close => {
                // A late close from an old renderer must not focus any other game.
                close_owned_renderer = renderer_close_returns_focus(app.overlay.open, current, origin_app);
                if close_owned_renderer {
                    app.overlay.focused = true;
                    app.overlay.game_window = 0;
                }
            }
            session_isolation::ToggleDecision::Ignore(reason) => {
                tracing::debug!("renderer overlay toggle rejected: {}", reason.message());
                s.set_open(false);
            }
        }
    }
    if close_owned_renderer {
        app.overlay.close();
    }
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    {
        // A just-opened private renderer or a closed/replaced/retired game can
        // invalidate the proof above. Do not consume or dispatch until after
        // the real toggle, FPS and current ROOT state have been reconciled.
        process_screenshot_request(app, ctx, current, public_render);
        poll_screenshot_saves(app, ctx, true);
    }
    deliver_capture(app, ctx, origin_app, res);
}

fn renderer_close_returns_focus(open: bool, current: Option<AppId>, origin: AppId) -> bool {
    open && origin != 0 && current == Some(origin)
}

// poll() returns immediately after each capture. Never wait for EOF, and
// never forward the retiring renderer's Opened, FPS or input to the next UI.
fn drain_captures(mut poll: impl FnMut() -> crate::ingame::PollResult, mut deliver: impl FnMut(crate::ingame::PollResult)) {
    loop {
        let res = poll();
        if res.screenshot_saved.is_none() && res.screenshot_rgb.is_none() {
            break;
        }
        deliver(res);
    }
}

fn renderer_session(app: &SteamApp, ctx: &egui::Context, conn: client::ingame::Conn) -> crate::ingame::Session {
    let themes = app.themes.lock().unwrap();
    let fonts = themes.manager.resolved.as_ref().and_then(|theme| theme.custom_fonts.as_ref());
    crate::ingame::Session::new(conn, ctx, &app._rt, &app.prefs.theme, fonts)
}

// Start and stop can both arrive before the next frame polls for new connections.
pub(crate) fn retire_game(app: &mut SteamApp, ctx: &egui::Context, id: AppId) {
    revoke_pending_screenshot();
    retire_game_connections(app, ctx, id);
}

pub(crate) fn retire_stopped_game(app: &mut SteamApp, ctx: &egui::Context, id: AppId) -> bool {
    let current = app.overlay.game.map(|(id, _)| id);
    let renderer = app.overlay.ingame.as_ref().map(|s| s.conn.app_id);
    // State has already applied this event. A late stop can drain its own
    // retiring renderer, not revoke the other foreground game's capture.
    let accepted = accepts_stop(current, renderer, id) && app.state.playing.is_none_or(|app| app == id);
    if accepted {
        retire_game(app, ctx, id);
    } else {
        shot_route::revoke_stopped_game(id);
        retire_game_connections(app, ctx, id);
    }
    accepted
}

fn retire_game_connections(app: &mut SteamApp, ctx: &egui::Context, id: AppId) {
    if app.overlay.ingame.as_ref().is_some_and(|s| s.conn.app_id == id) {
        retire_ingame(app, ctx);
    }
    // take_for() includes closed connections from retired launch tokens as
    // well as queued handshakes. Neither staged nor unadmitted peers has an
    // original UI account/launch key. Do not manufacture one at retirement.
    drop(app.overlay.next_renderer.take_if(|c| c.app_id == id));
    drop(client::ingame::take_for(id));
}

fn drain_renderer(app: &mut SteamApp, ctx: &egui::Context, mut old: crate::ingame::Session) {
    let _ = old.sync_wayland_tearing(None);
    // Only retire_ingame() calls this with the previously admitted renderer.
    // Read the original key from its own context, never restamp on retirement.
    // An admitted final completion may still reach finish_game_screenshots
    // after the actor reports exit but before the old UI launch is cleared.
    let key = current_renderer_capture_key(app, &old.ctx, old.conn.app_id).filter(|key| {
        app.state.playing == Some(key.game)
            || (app.state.playing.is_none() && app.state.launching.is_none())
    });
    if let Some(key) = key {
        drain_captures(|| old.poll(), |res| deliver_capture_owned(app, ctx, key, res));
    }
    old.set_open(false);
    old.run(ctx, false, |_| {});
}

pub(crate) fn retire_ingame(app: &mut SteamApp, ctx: &egui::Context) {
    select_wayland_tearing(ctx, None);
    if let Some(old) = app.overlay.ingame.take() {
        app.overlay.take_shot_requested = false;
        drain_renderer(app, ctx, old);
    }
}

/// Sound is triggered by a new stored-unlock event, never by opening a cached
/// list or by rendering a toast. No private title/icon is retained. Coalesce
/// simultaneous unlocks into one cue; do not replay it after relaunch or DND.
#[derive(Default)]
struct AchievementCueGate {
    since: u64,
    last: u64,
    pending: Option<((AppId, Instant), (model::SteamId, u64), Instant)>,
}

impl AchievementCueGate {
    fn observe(
        &mut self, launch: (AppId, Instant), rows: &[model::Achievement], unix: u64,
        now: Instant, cue_owner: Option<(model::SteamId, u64)>,
    ) {
        let newest = rows.iter().filter(|a| a.unlocked && a.unlock_time > self.since
            && a.unlock_time <= unix && unix - a.unlock_time <= 2)
            .map(|a| a.unlock_time).max();
        if let Some(stamp) = newest.filter(|v| *v > self.last) {
            self.last = stamp;
            self.pending = cue_owner.map(|owner| (launch, owner, now));
        }
    }

    fn take(&mut self, game: Option<(AppId, Instant)>, cue_owner: Option<(model::SteamId, u64)>, now: Instant) -> bool {
        self.pending.take().is_some_and(|(launch, owner, stamp)| game == Some(launch)
            && cue_owner == Some(owner) && now.saturating_duration_since(stamp) <= std::time::Duration::from_secs(2))
    }
}

fn play_local_achievement_sound(app: &SteamApp) {
    use crate::bigpicture::nav_sound::{self, Cue, PlaybackPolicy};
    nav_sound::play_with_policy(Cue::Confirm, PlaybackPolicy {
        ui_nav_sounds: app.prefs.ui_nav_sounds, do_not_disturb: app.prefs.do_not_disturb,
        system_muted: app.bigpicture.sys_status.volume_muted,
        volume_percent: app.bigpicture.sys_status.volume_percent,
    });
}

// Only a completed, owner/launch-validated screenshot receipt reaches this function.
fn present_saved_screenshot(app: &mut SteamApp, key: screenshot_receipts::CaptureKey,
    origin: ShotOrigin, now: f64, detail: &str, _saved_path: Option<&std::path::Path>, announce: bool) {
    use crate::app::ScreenshotNoticeReceipt;
    if key.game == 0 {
        if announce { app.toast_screenshot_result(now, true, detail); }
    } else if let Some(launch) = key.launch {
        let receipt = match origin {
            ShotOrigin::NativeGameFrame { ticket } | ShotOrigin::PublicPerformanceHud { ticket, .. } => {
                // Carry the real request serial through the same save worker.
                // Completion is not a new ticket and never authenticates a
                // different account/login, even after a permitted game exit.
                let identity = ticket.identity;
                if identity.owner != app.state.steam_id || identity.app != key.game
                    || identity.login != app.state.launch_epoch
                    || identity.login_generation != app.qam_identity_epochs().0
                { return; }
                let Some(serial) = std::num::NonZeroU64::new(ticket.request_id()) else { return; };
                ScreenshotNoticeReceipt::Ticket(serial)
            }
            ShotOrigin::RendererFrame | ShotOrigin::ComposedOutput => ScreenshotNoticeReceipt::AdmittedNamed,
        };
        #[cfg(target_os = "linux")]
        if let Some(path) = _saved_path
            && let (ShotOrigin::NativeGameFrame { ticket } | ShotOrigin::PublicPerformanceHud { ticket, .. }) = origin
        {
            // Only these receipts carry the capture-time login. A renderer's
            // anonymous/launch-only receipt must not refresh a later visit.
            app.bigpicture.note_local_screenshot_saved(ticket.identity.owner, ticket.identity.login,
                &app.local.steam_root, key.game, path);
        }
        if announce {
            app.toast_verified_screenshot(now, key.game, launch, receipt, detail);
        }
    }
}

fn deliver_capture(app: &mut SteamApp, ctx: &egui::Context, origin_app: AppId, res: crate::ingame::PollResult) {
    // Ordinary polls are admitted only through the current active renderer and
    // actor's running game. The exit drain hands over an explicit old key.
    if !client::ingame::parent_screenshot_allowed() { return; }
    let Some(session) = app.overlay.ingame.as_ref().filter(|s| s.conn.app_id == origin_app)
        else { return; };
    if overlay_capture_phase(app).receipt_game() != Some(origin_app) { return; }
    let Some(key) = current_renderer_capture_key(app, &session.ctx, origin_app) else { return; };
    deliver_capture_owned(app, ctx, key, res);
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
fn deliver_capture_owned(
    _: &mut SteamApp, _: &egui::Context, _: screenshot_receipts::CaptureKey,
    _: crate::ingame::PollResult,
) {
    // Current renderer wire has no request/session nonce (guest hotkeys also
    // produce these messages). Even a current peer cannot prove that this
    // payload belongs to our exact explicit request. Drop; never save or fall
    // back to composed/fullscreen pixels.
}

#[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
fn deliver_capture_owned(
    app: &mut SteamApp, ctx: &egui::Context, key: screenshot_receipts::CaptureKey,
    res: crate::ingame::PollResult,
) {
    // A guest success, failure or RGB frame is not permission to publish or
    // write in QA. Never reconstruct an old receipt's owner from current UI.
    if !client::ingame::parent_screenshot_allowed() || app.demo
        || app.state.phase != client::state::Phase::LoggedIn
        || !key.is_current(model::account_id(app.state.steam_id), app.overlay.game)
    { return; }
    let origin_app = key.game;
    let account_id = key.owner;
    if let Some(ok) = res.screenshot_saved {
        let now = ctx.input(|i| i.time);
        if ok {
            // The anonymous renderer acknowledgement has no local persisted
            // receipt or stable save identity. Do not claim success, mark
            // Media dirty, or arm post-game gallery on that bool alone.
            // If the same poll supplies real RGB, let its ordinary local
            // writer path establish the result instead.
            if res.screenshot_rgb.is_none() && app.overlay.claim_capture(key, Instant::now()) {
                let reason=t!("Capture unavailable.");
                app.overlay.screenshot_receipts.record_failed(origin_app,account_id,reason.clone());
                app.toast_screenshot_result(now,false,reason);
            }
        } else {
            #[cfg(target_os = "linux")]
            let fell_back = spawn_wayland_screenshot_capture(app, ctx, origin_app);
            #[cfg(not(target_os = "linux"))]
            let fell_back = false;
            if fell_back {
                tracing::debug!(
                    "in-process screenshot capture unavailable for app {origin_app}; falling back to Wayland grim"
                );
            } else if app.overlay.claim_capture(key, Instant::now()) {
                let reason = t!("Capture unavailable.");
                app.overlay.screenshot_receipts.record_failed(origin_app, account_id, reason.clone());
                app.toast_screenshot_result(now, false, reason);
            }
        }
    }
    if let Some((w, h, rgb)) = res.screenshot_rgb {
        if !app.overlay.claim_capture(key, Instant::now()) { return; }
        let app_id = origin_app;
        let logged_in = app.state.phase == client::state::Phase::LoggedIn;
        let demo = app.demo;
        let steam_root = app.local.steam_root.clone();
        #[cfg(target_os = "linux")]
        let wake = LinuxWake::new(ctx);
        #[cfg(not(target_os = "linux"))]
        let ctx_clone = ctx.clone();
        let (job, tx) = screenshot_receipts::CaptureWorker::new(key, Instant::now());
        let deadline = job.deadline;
        app.overlay.screenshot_saves.push((job, ShotOrigin::RendererFrame));
        ctx.request_repaint_after_for(screenshot_receipts::WORKER_TIMEOUT, egui::ViewportId::ROOT);
        app._rt.spawn_blocking(move || {
            if !client::ingame::parent_screenshot_allowed() || tx.is_closed() || Instant::now() >= deadline { return; }
            let res = screenshot_receipts::save_local_screenshot(
                &steam_root,
                account_id,
                app_id,
                logged_in,
                demo,
                w,
                h,
                rgb,
            )
            .map_err(|e| e.detail());
            let _ = tx.send(res);
            #[cfg(target_os = "linux")]
            wake.request();
            #[cfg(not(target_os = "linux"))]
            ctx_clone.request_repaint();
        });
    }
}

#[cfg(all(target_os = "linux", not(target_arch = "aarch64")))]
fn spawn_wayland_screenshot_capture(app: &mut SteamApp, ctx: &egui::Context, app_id: AppId) -> bool {
    if !client::ingame::parent_screenshot_allowed() { return false; }
    if !std::env::var_os("WAYLAND_DISPLAY").is_some_and(|v| !v.is_empty()) {
        return false;
    }
    let account_id = model::account_id(app.state.steam_id);
    let logged_in = app.state.phase == client::state::Phase::LoggedIn;
    let demo = app.demo;
    let steam_root = app.local.steam_root.clone();
    let wake = LinuxWake::new(ctx);
    let Some(key) = screenshot_receipts::CaptureKey::for_game(app_id, account_id, app.overlay.game) else { return false; };
    // Already handled means no second worker, failure toast, or gallery refresh.
    if !app.overlay.claim_capture(key, Instant::now()) { return true; }
    let (job, tx) = screenshot_receipts::CaptureWorker::new(key, Instant::now());
    let deadline = job.deadline;
    app.overlay.screenshot_saves.push((job, ShotOrigin::ComposedOutput));
    ctx.request_repaint_after_for(screenshot_receipts::WORKER_TIMEOUT, egui::ViewportId::ROOT);
    app._rt.spawn_blocking(move || {
        if !client::ingame::parent_screenshot_allowed() || tx.is_closed() || Instant::now() >= deadline { return; }
        let res = screenshot_receipts::validate_local_target(&steam_root, account_id, app_id, logged_in, demo)
            .map_err(|e| e.detail())
            .and_then(|_| screenshot_receipts::capture_wayland_screenshot_png())
            .and_then(|png| {
                if !client::ingame::parent_screenshot_allowed() || tx.is_closed() || Instant::now() >= deadline {
                    return Err(t!("Screenshot save worker stopped.").into());
                }
                screenshot_receipts::save_local_screenshot_png(
                    &steam_root,
                    account_id,
                    app_id,
                    logged_in,
                    demo,
                    &png,
                )
                .map_err(|e| e.detail())
            });
        let _ = tx.send(res);
        wake.request();
    });
    true
}

/// Existing non-Odin platform screenshot path. Managed Odin uses the separate
/// explicit, game-only native route below, never compositor output capture.
#[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
fn process_screenshot_request(app: &mut SteamApp, ctx: &egui::Context, active_game: Option<AppId>) {
    if !std::mem::take(&mut app.overlay.take_shot_requested) {
        return;
    }
    if !client::ingame::parent_screenshot_allowed() || app.overlay.show_chord_sheet { return; }
    let phase = overlay_capture_phase(app);
    if !matches!(phase, OverlayCapturePhase::Idle | OverlayCapturePhase::Running(_)) { return; }
    if let Some(game_id) = active_game
        && let Some(s) = app.overlay.ingame.as_ref()
        && s.is_active_for(Some(game_id))
        && current_renderer_capture_key(app, &s.ctx, game_id).is_some()
        && s.take_screenshot()
    {
        return;
    }
    let app_id = match phase {
        OverlayCapturePhase::Idle => 0,
        OverlayCapturePhase::Running(game) if active_game == Some(game) => game,
        _ => return,
    };
    #[cfg(target_os = "linux")]
    if spawn_wayland_screenshot_capture(app, ctx, app_id) {
        return;
    }
    let account = model::account_id(app.state.steam_id);
    app.overlay.screenshot_receipts.record_failed(app_id, account, t!("Capture requires an in-game connection."));
    app.toast(
        ctx.input(|i| i.time),
        t!("Couldn't save screenshot"),
        t!("Capture requires an in-game connection."),
    );
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
fn publish_screenshot_authority(app: &SteamApp, ctx: &egui::Context) {
    let now = Instant::now();
    let candidate = crate::bigpicture::screenshot_route_identity(app, ctx)
        .filter(|identity| overlay_capture_phase(app) == OverlayCapturePhase::Running(identity.app));
    let witness = candidate.and_then(|id| app.overlay.game
        .filter(|(game, _)| *game == id.app).map(|(_,launch)| (id,launch)));
    shot_route::publish(witness, now);
    if candidate.is_some() {
        // A background global key can only stamp a recently witnessed ROOT.
        // This is an ordinary repaint heartbeat, not a screenshot/read/IPC poll.
        ctx.request_repaint_after_for(shot_route::ROOT_TICK, egui::ViewportId::ROOT);
    }
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RootShotFeedback {
    Unavailable,
    TimedOut,
    Cancelled,
    CancelledAfterDispatch,
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn root_shot_early_feedback(expired: bool, has_route: bool, requested: bool) -> Option<RootShotFeedback> {
    if expired {
        // A same-tick generic input flag is not a separate scoped result.
        Some(RootShotFeedback::TimedOut)
    } else {
        (!has_route && requested).then_some(RootShotFeedback::Unavailable)
    }
}

fn shot_failure_scope(app: &SteamApp, ticket: shot_route::Ticket) -> Option<crate::app::ScreenshotFailureScope> {
    crate::app::ScreenshotFailureScope::from_ticket(ticket.identity, ticket.request_id(), ticket.launch,
        &app.state, app.overlay.game, app.qam_identity_epochs())
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
fn shot_root_feedback(app: &mut SteamApp, ctx: &egui::Context, ticket: shot_route::Ticket, feedback: RootShotFeedback) {
    // Do not publish a guessed owner/app receipt. Keep the existing private QA
    // and notification policy checks; these are not persistence acknowledgments.
    if client::ingame::parent_screenshot_allowed() && !app.demo
        && app.state.phase == client::state::Phase::LoggedIn
    {
        if let Some(proof) = shot_failure_scope(app, ticket) {
            let key = screenshot_receipts::CaptureKey {
                game: ticket.identity.app,
                owner: model::account_id(ticket.identity.owner),
                launch: Some(ticket.launch),
            };
            if app.overlay.post_game_shots.managed_terminal(key, ticket.request_id())
                == screenshot_receipts::ManagedTerminalOrder::Fresh
            {
                app.toast_root_shot_feedback(ctx.input(|i| i.time), proof, feedback);
            }
        }
    }
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
fn shot_unavailable(app: &mut SteamApp, ctx: &egui::Context, ticket: shot_route::Ticket) {
    shot_root_feedback(app, ctx, ticket, RootShotFeedback::Unavailable);
}

type PublicRenderProof = (HostedRenderIntent, ManagedRenderStatus);

fn public_shot_proof(
    identity: shot_route::Identity, synced: Option<PublicRenderProof>, hud: &ManagedGameHud,
    uncovered_hook: bool,
) -> Option<shot_route::PublicProof> {
    let ((login, intent), status) = synced?;
    let scope = intent.scope;
    if !uncovered_hook || !identity.include_ui || login != identity.login
        || scope.owner != identity.owner || scope.app_id != identity.app
        || scope.playing_revision != identity.revision || scope.output_generation == 0
        || intent.foreground_lease.0 == 0 || intent.foreground_lease.1 == 0
    { return None; }
    let connection = status.half_rate.connection_generation;
    let chain = status.half_rate.resource_generation;
    if connection == 0 || chain == 0
        || status.frame_pacing.connection_generation != connection
        || status.frame_pacing.resource_generation != chain
    { return None; }
    let key = ManagedGameHudKey { app_id:scope.app_id, launch_revision:scope.playing_revision,
        output_generation:scope.output_generation };
    let (level, ManagedGameHudPath::Hook) = hud.selection(key, true)? else { return None; };
    Some(shot_route::PublicProof { scope, foreground_lease:intent.foreground_lease, connection, chain, level })
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
fn current_public_shot_proof(app: &SteamApp, identity: shot_route::Identity, synced: Option<PublicRenderProof>)
    -> Option<shot_route::PublicProof>
{
    let synced = synced.filter(|((login,intent),_)|
        crate::odin_sway::game_scaling::render_owner_is_live(*login,*intent,Instant::now()));
    let uncovered_hook = client::ingame::parent_screenshot_allowed()
        && !app.demo && app.overlay.enabled && app.prefs.overlay_enabled
        && !app.overlay.open && !app.overlay.suspended && !app.overlay.any_pinned()
        && app.overlay.ingame.as_ref().is_some_and(|s| s.is_active_for(Some(identity.app)));
    public_shot_proof(identity, synced, &app.overlay.managed_game_hud, uncovered_hook)
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
fn submit_public_shot(app: &mut SteamApp, ctx: &egui::Context, ticket: shot_route::Ticket,
    proof: shot_route::PublicProof) -> bool {
    use crate::bigpicture::{perf_hud_layout::{self, HudCorner}, quick_access::framegen_status};
    let key = ManagedGameHudKey { app_id:proof.scope.app_id, launch_revision:proof.scope.playing_revision,
        output_generation:proof.scope.output_generation };
    let launch = (key.app_id,key.launch_revision);
    let history = if app.overlay.present_history.scope == Some(proof.scope) {
        app.overlay.present_history.frames.clone()
    } else { Default::default() };
    let fps = app.overlay.managed_game_hud.hook_fps(key,Instant::now()).map(|(fps,_)|fps);
    let battery = app.bigpicture.sys_status.battery_percent.map(f32::from);
    let corner = HudCorner::from_fps_corner(app.prefs.fps_counter).unwrap_or(HudCorner::TopLeft);
    let scope = standalone_scope(proof.level,true,Some(launch),Some(key.app_id));
    let rt = &app._rt;
    let allowed=|| client::ingame::parent_screenshot_allowed()
        && shot_route::public_awaiting_allowed(ticket,proof,Instant::now());
    if !allowed() { return false; }
    let Some(session) = app.overlay.ingame.as_mut() else { return false; };
    let sampler = &mut app.overlay.standalone_sample;
    let submitted=session.run_public_shot(ctx,ticket.request_id(),|ui| {
        if !allowed() { return; }
        // Just the standalone public telemetry and paint-only HUD in the
        // Session's fresh context. No ordinary content(), toasts, notifications,
        // texture IDs, private state, QAM draw or old Frame enter this closure.
        let measured = sampler.sample_for_output(scope,key.output_generation,rt,ui.ctx());
        let snapshot = with_visible_host_temperatures(
            perf_hud_snapshot_for_overlay(fps,&history,battery,true,measured),
            proof.level.is_visible(), crate::bigpicture::system::SystemStatus::cached_host_temperatures);
        if !allowed() { return; }
        framegen_status::with_standalone_snapshot(ui.ctx(),|| {
            let _ = perf_hud_layout::paint_perf_hud_for_managed_game(
                ui.ctx(),proof.level,&snapshot,corner,launch);
        });
    });
    if !submitted || !allowed() {
        session.cancel_public_shot();
        return false;
    }
    true
}

fn public_shot_rgb_valid(w:u32,h:u32,rgb:&[u8])->bool {
    w != 0 && h != 0 && w <= 3840 && h <= 2160
        && u64::from(w)*u64::from(h)*3 == rgb.len() as u64
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
fn start_public_shot_save(app: &mut SteamApp,ctx:&egui::Context,ticket:shot_route::Ticket,
    proof:shot_route::PublicProof,key:screenshot_receipts::CaptureKey,
    (w,h,rgb):(u32,u32,Vec<u8>),now:Instant) {
    let app_id=key.game;
    let account_id=key.owner;
    let steam_root=app.local.steam_root.clone();
    let wake=LinuxWake::new(ctx);
    let (job,tx)=screenshot_receipts::CaptureWorker::new(key,now);
    let deadline=job.deadline;
    app.overlay.screenshot_saves.push((job,ShotOrigin::PublicPerformanceHud {ticket,proof}));
    ctx.request_repaint_after_for(shot_route::ROOT_TICK,egui::ViewportId::ROOT);
    app._rt.spawn_blocking(move || {
        let allowed=|| !tx.is_closed() && Instant::now()<deadline
            && client::ingame::parent_screenshot_allowed()
            && shot_route::public_saving_allowed(ticket,proof,Instant::now());
        let result=(|| {
            if !allowed() || !public_shot_rgb_valid(w,h,&rgb) {
                return Err(t!("Screenshot save worker stopped.").into());
            }
            // JPEG and thumbnail are entirely memory-only, outside Route.
            // A revoked scope during CPU work cannot create a gallery file.
            let prepared=shot_route::CommitFailure::Encode
                .discard_detail(client::ingame::prepare_public_shot_rgb(w,h,rgb))
                .map_err(shot_route::CommitFailure::message)?;
            if !allowed(){return Err(t!("Screenshot save worker stopped.").into());}
            let expected=screenshot_receipts::validate_local_target(&steam_root,account_id,app_id,true,false)
                .map_err(|e|e.detail())?;
            if !allowed(){return Err(t!("Screenshot save worker stopped.").into());}
            shot_route::commit_public_save(ticket,proof,|scope_allowed|{
                // Route is now linearized by a nonblocking same-ticket guard.
                // No UI data reads, no encoding and no re-lock of Route.
                let final_allowed=||!tx.is_closed()&&Instant::now()<deadline&&scope_allowed()
                    &&client::ingame::parent_screenshot_allowed();
                if !final_allowed(){return Err(shot_route::CommitFailure::Revoked);}
                let target=shot_route::CommitFailure::Publish.discard_detail(
                    screenshot_receipts::validate_local_target(&steam_root,account_id,app_id,true,false))?;
                if target!=expected||!final_allowed(){return Err(shot_route::CommitFailure::Revoked);}
                shot_route::CommitFailure::Publish.discard_detail(
                    client::ingame::publish_prepared_public_shot_rgb(&target,prepared,&final_allowed))
            }).map_err(shot_route::CommitFailure::message)
        })();
        // The active proof lives through delivery, not just until the worker
        // sends a result. ROOT consumes once after its next real sync.
        let _=tx.send(result);
        wake.request();
    });
}

#[cfg(test)]
#[test]
fn w50_public_shot_requires_same_current_offer_lease_and_actual_hud() {
    let id=shot_route::Identity {owner:8,login:3,app:9,revision:11,login_generation:2,
        game_instance:4,include_ui:true};
    let scope=ManagedRenderScope {owner:8,app_id:9,playing_revision:11,output_generation:12,
        peer_pid:14,peer_start_ticks:15};
    let intent=ManagedRenderIntent {scope,foreground_lease:(16,17),half_rate:false,target_fps:None,
        no_frame_generation:true,no_external_limiter:true};
    let lane=ManagedRenderLane {connection_generation:18,resource_generation:19,..Default::default()};
    let status=ManagedRenderStatus {half_rate:lane,frame_pacing:lane};
    let key=ManagedGameHudKey {app_id:9,launch_revision:11,output_generation:12};
    let hud=ManagedGameHud {key:Some(key),path:Some(ManagedGameHudPath::Hook),
        level:Some(PerfOverlayLevel::FpsOnly),permitted:true,..Default::default()};
    let live=Some(((id.login,intent),status));
    assert!(public_shot_proof(id,live,&hud,true).is_some());
    assert!(public_shot_proof(id,None,&hud,true).is_none());
    assert!(public_shot_proof(id,live,&hud,false).is_none());
    assert!(public_shot_proof(shot_route::Identity {include_ui:false,..id},live,&hud,true).is_none());
    assert!(public_shot_proof(id,Some(((4,intent),status)),&hud,true).is_none());
    assert!(public_shot_proof(id,Some(((3,ManagedRenderIntent {foreground_lease:(0,17),..intent}),status)),&hud,true).is_none());
    assert!(public_shot_proof(id,Some(((3,intent),ManagedRenderStatus {
        frame_pacing:ManagedRenderLane {resource_generation:20,..lane},..status})),&hud,true).is_none());
    assert!(public_shot_proof(id,live,&ManagedGameHud {path:Some(ManagedGameHudPath::NativeLayer),..hud},true).is_none());
    assert!(public_shot_rgb_valid(1,2,&[1;6]));
    assert!(!public_shot_rgb_valid(1,2,&[1;5]));
    assert!(!public_shot_rgb_valid(3841,1,&[1;3841*3]));
    assert!(!public_shot_rgb_valid(1,2161,&[1;2161*3]));
    assert!(!public_shot_rgb_valid(u32::MAX,u32::MAX,&[]));
}

// Revocation is immediate on either path. As with route expiry, a native
// save already has a scoped worker whose terminal result may still be a
// success. A public save loses its receipt with the proof, even mid-write.
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn root_shot_scope_loss_feedback(
    path: shot_route::ActivePath, same_identity: bool,
) -> Option<RootShotFeedback> {
    if !same_identity { return None; }
    match path {
        shot_route::ActivePath::Native => None,
        shot_route::ActivePath::Public { saving: false, .. } => Some(RootShotFeedback::Cancelled),
        shot_route::ActivePath::Public { saving: true, .. } => Some(RootShotFeedback::CancelledAfterDispatch),
    }
}

#[cfg(test)]
#[test]
fn w52_native_scene_loss_leaves_one_scoped_worker_result() {
    use screenshot_receipts::{CaptureKey, CaptureWorker};
    let now = Instant::now();
    let game = Some((9, now));
    let key = CaptureKey::for_game(9, 8, game).unwrap();
    assert_eq!(root_shot_scope_loss_feedback(shot_route::ActivePath::Native, true), None);

    // The scene can disappear before a failed save, after a successful
    // write, or while the worker is still outstanding at its deadline.
    let allowed = client::ingame::parent_screenshot_allowed();
    for result in [
        Some(Err("late failure".to_owned())),
        Some(Ok(std::path::PathBuf::from("synthetic"))),
        None,
    ] {
        let (mut job, tx) = CaptureWorker::new(key, now);
        let deadline = job.deadline;
        let outcome = if let Some(value) = result.as_ref() {
            tx.send(value.clone()).unwrap();
            job.poll(now)
        } else {
            let expired = job.poll(deadline);
            assert!(tx.is_closed());
            expired
        };
        assert!(job.poll(deadline).is_none());
        if !allowed {
            assert!(outcome.is_none());
            continue;
        }
        if result.is_some() {
            assert_eq!(outcome, result);
        } else {
            assert!(matches!(outcome, Some(Err(_))));
        }
    }
    let relaunched = Some((9, now + Duration::from_secs(1)));
    for (owner, active, notify) in [(8, game, true), (7, game, false), (8, relaunched, false)] {
        let current = key.is_current(owner, active);
        assert_eq!(failed_shot_disposition(current, false, false).1, notify);
    }
}

#[cfg(test)]
#[test]
fn w52_public_scene_loss_needs_root_notice_even_during_save() {
    let proof = shot_route::PublicProof {
        scope: ManagedRenderScope { owner: 8, app_id: 9, playing_revision: 11,
            output_generation: 12, peer_pid: 14, peer_start_ticks: 15 },
        foreground_lease: (16, 17), connection: 18, chain: 19, level: PerfOverlayLevel::FpsOnly,
    };
    for (saving, expected) in [
        (false, RootShotFeedback::Cancelled),
        (true, RootShotFeedback::CancelledAfterDispatch),
    ] {
        let path = shot_route::ActivePath::Public { proof, saving, synced_at: Instant::now() };
        assert_eq!(root_shot_scope_loss_feedback(path, true), Some(expected));
        assert_eq!(root_shot_scope_loss_feedback(path, false), None);
    }
}

#[cfg(test)]
#[test]
fn m26l_shot_timeout_and_same_frame_request_emit_one_terminal_status() {
    use RootShotFeedback::{TimedOut, Unavailable};

    // Expired pending/public work always owns this tick's feedback. A fresh
    // scoped ticket may coexist if the producer reacquires the route between
    // expiry and consumption; it is serviced on a later tick, not relabelled.
    for has_route in [false, true] {
        for requested in [false, true] {
            assert_eq!(root_shot_early_feedback(true, has_route, requested), Some(TimedOut));
        }
    }
    assert_eq!(root_shot_early_feedback(false, false, true), Some(Unavailable));
    assert_eq!(root_shot_early_feedback(false, false, false), None);
    assert_eq!(root_shot_early_feedback(false, true, true), None);
}

#[cfg(test)]
#[test]
fn w53_root_shot_terminal_copy_survives_private_and_title_only_presentation() {
    use RootShotFeedback::*;
    use crate::bigpicture::steam_skin_overlay as skin;
    use screenshot_receipts::{CaptureKey,CaptureWorker};
    let now = Instant::now();
    let proof = shot_route::PublicProof {
        scope: ManagedRenderScope { owner: 8, app_id: 9, playing_revision: 11,
            output_generation: 12, peer_pid: 14, peer_start_ticks: 15 },
        foreground_lease: (16, 17), connection:18, chain:19, level:PerfOverlayLevel::FpsOnly,
    };
    // Actual trusted ROOT classification, not a fabricated renderer result.
    let outcomes = [root_shot_early_feedback(false,false,true).unwrap(),
        root_shot_early_feedback(true,true,true).unwrap(),
        root_shot_scope_loss_feedback(shot_route::ActivePath::Public { proof,saving:false,synced_at:now },true).unwrap(),
        root_shot_scope_loss_feedback(shot_route::ActivePath::Public { proof,saving:true,synced_at:now },true).unwrap()];
    assert_eq!(outcomes,[Unavailable,TimedOut,Cancelled,CancelledAfterDispatch]);
    assert_eq!(root_shot_early_feedback(false,false,false),None);
    assert_eq!(root_shot_scope_loss_feedback(shot_route::ActivePath::Public { proof,saving:true,synced_at:now },false),None);
    // A late worker completion cannot generate another terminal after expiry.
    // The synthetic file name is a value only: never opened or published.
    let key = CaptureKey::for_game(9,8,Some((9,now))).unwrap();
    let (mut worker,tx) = CaptureWorker::new(key,now);
    let deadline=worker.deadline;
    let terminal=worker.poll(deadline);
    assert!(!matches!(terminal,Some(Ok(_))));
    assert!(tx.send(Ok(std::path::PathBuf::from("private_synthetic_late_receipt.png"))).is_err());
    assert!(worker.poll(deadline+Duration::from_secs(1)).is_none());

    fn title_glyphs(shape: &egui::Shape, title: &str, text: &mut Option<String>) {
        match shape {
            egui::Shape::Text(t) if t.galley.job.text == title => {
                *text = Some(t.galley.rows.iter().flat_map(|r| r.row.glyphs.iter().map(|g| g.chr)).collect());
            }
            egui::Shape::Vec(shapes) => for child in shapes { title_glyphs(child,title,text); },
            _ => {}
        }
    }
    for (lang,warning,short_warning) in [
        (i18n::Lang::English,"Check result before retrying","Check result"),
        (i18n::Lang::French,"Vérifiez le résultat avant réessai","Vérifiez le résultat"),
        (i18n::Lang::SimplifiedChinese,"先核对结果再重试","先核对结果"),
    ] {
        for (width,zoom,full_warning) in [(420.0,1.0,true),(420.0,1.5,true),(340.0,1.5,false)] {
            let ctx=egui::Context::default();
            ui::theme::install_fonts(&ctx);
            ctx.set_zoom_factor(zoom);
            let screen=Rect::from_min_size(Pos2::ZERO,vec2(width,240.0));
            let mut titles=std::collections::HashSet::new();
            let mut visible=std::collections::HashSet::new();
            for outcome in outcomes {
                let toast=crate::app::Toast::root_shot_for_test(outcome,lang,1.0);
                for private in [false,true] {
                    let spec=steam_hud_toast_spec(&toast,private,2.0).expect("live feedback");
                    let (_,title,body)=spec.resolved_copy();
                    assert_eq!(title,toast.title);
                    assert!(body.is_empty());
                    assert!(spec.hide_preview == false);
                    if !private { assert!(titles.insert(title.clone())); }
                    let mut out=ctx.run_ui(egui::RawInput {screen_rect:Some(screen),..Default::default()},|ui| {
                        let painter=ui.ctx().layer_painter(egui::LayerId::new(egui::Order::Foreground,egui::Id::new("root-shot-terminal-test")));
                        let card=skin::compute_toast_rect_in_corner(screen,Align2::RIGHT_BOTTOM,0.0);
                        let painted=skin::paint_steam_toast_at(&painter,screen,&spec,Align2::RIGHT_BOTTOM,true,card).unwrap();
                        assert!(screen.contains_rect(painted));
                    });
                    // Same real Context/cache in each scale/language series.
                    crate::test_textures::finish_frame(&ctx,&mut out);
                    let mut glyphs=None;
                    for shape in &out.shapes { title_glyphs(&shape.shape,&title,&mut glyphs); }
                    let glyphs=glyphs.expect("real title text painted");
                    assert!(!glyphs.is_empty() && !glyphs.contains("private_synthetic"));
                    if outcome == CancelledAfterDispatch {
                        assert!(glyphs.starts_with(if full_warning {warning} else {short_warning}),"retry protection lost at {width}/{zoom}: {glyphs}");
                    }
                    if private { assert!(visible.insert(glyphs)); }
                }
            }
            assert_eq!(titles.len(),4);
            assert_eq!(visible.len(),4);
        }
    }
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
fn cancel_public_shot(app:&mut SteamApp) {
    if let Some(s)=app.overlay.ingame.as_mut() { s.cancel_public_shot(); }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ShotClaim { Ready, AwaitReceipt, Unavailable }

fn claim_admitted_shot(gate: &mut screenshot_receipts::CaptureGate,
    jobs: &[(screenshot_receipts::CaptureWorker, ShotOrigin)], ticket: shot_route::Ticket,
    key: screenshot_receipts::CaptureKey, now: Instant) -> ShotClaim {
    if key.launch != Some(ticket.launch) || key.game != ticket.identity.app
        || key.owner != model::account_id(ticket.identity.owner) { return ShotClaim::Unavailable; }
    if let Some((_, source)) = jobs.iter().find(|(job, _)| job.key == key) {
        // ROOT may have polled before A's send. Only an already admitted B
        // from that exact native launch can wait behind A's undrained record.
        // No new ticket, queue or deadline; unrelated/legacy busy stays closed.
        return if matches!(source, ShotOrigin::NativeGameFrame {ticket:a}
            if a.identity == ticket.identity && a.launch == ticket.launch && a.request_id() < ticket.request_id())
            { ShotClaim::AwaitReceipt } else { ShotClaim::Unavailable };
    }
    if gate.claim(key, false, now) { ShotClaim::Ready } else { ShotClaim::Unavailable }
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
fn process_screenshot_request(app: &mut SteamApp, ctx: &egui::Context, active_game: Option<AppId>,
    synced: Option<PublicRenderProof>) {
    let requested = std::mem::take(&mut app.overlay.take_shot_requested);
    let now = Instant::now();
    // Re-evaluate after all renderer/session transitions above this call.
    publish_screenshot_authority(app, ctx);
    let expired = shot_route::expire(now);
    let pending = shot_route::pending(now);
    let active = shot_route::active();
    if !active.as_ref().is_some_and(|(_,_,path)|
        matches!(path,shot_route::ActivePath::Public {saving:false,..}))
    {
        cancel_public_shot(app);
    }
    let has_route = pending.is_some() || active.is_some();
    if let Some(feedback) = root_shot_early_feedback(expired.is_some(), has_route, requested) {
        // An unadmitted raw input flag has no trusted launch, even if another
        // game is now active. Never attach that failure to the current game.
        if let Some(ticket) = expired { shot_root_feedback(app, ctx, ticket, feedback); }
        if has_route {
            ctx.request_repaint_after_for(shot_route::ROOT_TICK, egui::ViewportId::ROOT);
        }
        return;
    }
    if !has_route { return; }
    let Some(identity) = crate::bigpicture::screenshot_route_identity(app, ctx)
        .filter(|identity| overlay_capture_phase(app) == OverlayCapturePhase::Running(identity.app))
    else {
        revoke_pending_screenshot();
        cancel_public_shot(app);
        if requested && let Some(ticket) = pending.or_else(|| active.as_ref().map(|a| a.0)) {
            shot_unavailable(app, ctx, ticket);
        }
        return;
    };
    if active_game != Some(identity.app) {
        revoke_pending_screenshot();
        cancel_public_shot(app);
        if requested && let Some(ticket) = pending.or_else(|| active.as_ref().map(|a| a.0)) {
            shot_unavailable(app, ctx, ticket);
        }
        return;
    }
    // Only a scoped explicit request keeps this observer alive. The native
    // worker independently attests the exact current exclusive scene; this
    // metadata alone is never the authorization.
    let scope = crate::bigpicture::screenshot_route_scope(app, ctx, identity);
    if let Some((ticket, original, path)) = active {
        if ticket.identity != identity || scope.as_ref() != Some(&original) {
            shot_route::finish(ticket);
            cancel_public_shot(app);
            if let Some(feedback) = root_shot_scope_loss_feedback(path, ticket.identity == identity) {
                shot_root_feedback(app, ctx, ticket, feedback);
            }
            return;
        }
        if let shot_route::ActivePath::Public {proof,saving,..}=path {
            if current_public_shot_proof(app,identity,synced) != Some(proof)
                || !shot_route::refresh_public(ticket,&original,proof,now)
            {
                shot_route::finish(ticket);
                cancel_public_shot(app);
                if let Some(feedback) = root_shot_scope_loss_feedback(path, true) {
                    shot_root_feedback(app, ctx, ticket, feedback);
                }
                return;
            }
            if !saving {
                let payload=app.overlay.ingame.as_mut().and_then(|s|s.take_public_shot(ticket.request_id()));
                if let Some(payload)=payload {
                    let key=screenshot_receipts::CaptureKey::for_game(identity.app,
                        model::account_id(identity.owner),app.overlay.game);
                    match (payload,key) {
                        (Ok((w,h,rgb)),Some(key)) if public_shot_rgb_valid(w,h,&rgb)
                            && shot_route::accept_public(ticket,&original,proof,Instant::now()) =>
                        {
                            start_public_shot_save(app,ctx,ticket,proof,key,(w,h,rgb),Instant::now());
                        }
                        _ => {
                            shot_route::finish(ticket);
                            cancel_public_shot(app);
                            shot_unavailable(app,ctx,ticket);
                            return;
                        }
                    }
                }
            }
        }
        ctx.request_repaint_after_for(shot_route::ROOT_TICK, egui::ViewportId::ROOT);
        return;
    }
    let Some(ticket) = pending.filter(|t| t.identity == identity) else { return; };
    let proof = if identity.include_ui {
        let Some(proof)=current_public_shot_proof(app,identity,synced) else {
            shot_route::finish(ticket);
            cancel_public_shot(app);
            shot_unavailable(app,ctx,ticket);
            return;
        };
        Some(proof)
    } else { None };
    let Some(scope) = scope else {
        // Wait only within the original request deadline; never retarget/repost.
        ctx.request_repaint_after_for(shot_route::ROOT_TICK, egui::ViewportId::ROOT);
        return;
    };
    let app_id = identity.app;
    let account_id = model::account_id(identity.owner);
    let Some(key) = screenshot_receipts::CaptureKey::for_game(app_id, account_id, app.overlay.game)
        else { shot_route::finish(ticket); shot_unavailable(app, ctx, ticket); return; };
    match claim_admitted_shot(&mut app.overlay.capture_gate, &app.overlay.screenshot_saves, ticket, key, now) {
        ShotClaim::Ready => {}
        ShotClaim::AwaitReceipt => {
            ctx.request_repaint_after_for(shot_route::ROOT_TICK, egui::ViewportId::ROOT);
            return;
        }
        ShotClaim::Unavailable => {
            shot_route::finish(ticket);
            shot_unavailable(app, ctx, ticket);
            return;
        }
    }
    if let Some(proof)=proof {
        if !shot_route::begin_public(ticket,scope,proof,now)
            || !submit_public_shot(app,ctx,ticket,proof)
        {
            shot_route::finish(ticket);
            cancel_public_shot(app);
            shot_unavailable(app,ctx,ticket);
        } else {
            ctx.request_repaint_after_for(shot_route::ROOT_TICK,egui::ViewportId::ROOT);
        }
        return; // No old renderer response/native/compositor fallback.
    }
    if !shot_route::begin(ticket, scope.clone(), now) {
        shot_route::finish(ticket);
        shot_unavailable(app, ctx, ticket);
        return;
    }
    let steam_root = app.local.steam_root.clone();
    let wake = LinuxWake::new(ctx);
    let (job, tx) = screenshot_receipts::CaptureWorker::new(key, now);
    let deadline = job.deadline;
    app.overlay.screenshot_saves.push((job, ShotOrigin::NativeGameFrame { ticket }));
    ctx.request_repaint_after_for(shot_route::ROOT_TICK, egui::ViewportId::ROOT);
    app._rt.spawn_blocking(move || {
        let allowed = || !tx.is_closed() && Instant::now() < deadline
            && client::ingame::parent_screenshot_allowed()
            && shot_route::allowed(ticket, &scope, Instant::now());
        let res = (|| {
            if !allowed() { return Err(t!("Screenshot save worker stopped.").into()); }
            let expected=screenshot_receipts::validate_local_target(&steam_root, account_id, app_id, true, false)
                .map_err(|e| e.detail())?;
            let mut captured=screenshot_receipts::capture_game_only_png(&scope,&allowed)?;
            let png=captured.take_png().ok_or_else(||t!("Screenshot save worker stopped.").to_owned())?;
            // Preserve the same lossless game PNG. The original live
            // compositor snapshot owns the frame through preparation and
            // final publication; never re-acquire from a newer window.
            let prepared=shot_route::CommitFailure::Encode
                .discard_detail(client::ingame::prepare_native_shot_png(png))
                .map_err(shot_route::CommitFailure::message)?;
            if !allowed()||!captured.is_live(){return Err(t!("Screenshot save worker stopped.").into());}
            shot_route::commit_native_save(ticket,&scope,|scope_allowed|{
                let final_allowed=||!tx.is_closed()&&Instant::now()<deadline
                    && client::ingame::parent_screenshot_allowed()
                    && captured.is_live()&&scope_allowed();
                if !final_allowed(){return Err(shot_route::CommitFailure::Revoked);}
                let target=shot_route::CommitFailure::Publish.discard_detail(
                    screenshot_receipts::validate_local_target(&steam_root,account_id,app_id,true,false))?;
                if target!=expected||!final_allowed(){return Err(shot_route::CommitFailure::Revoked);}
                shot_route::CommitFailure::Publish.discard_detail(
                    client::ingame::publish_prepared_native_shot_png(&target,prepared,&final_allowed))
            }).map_err(shot_route::CommitFailure::message)
        })();
        // Make A's receipt drainable before opening admission for B.
        let _ = tx.send(res);
        shot_route::finish(ticket);
        wake.request();
    });
}

#[cfg(any(test, target_os = "linux"))]
const MAX_QUEUED_SWAY_PRESSES: usize = 32;

#[cfg(any(test, target_os = "linux"))]
fn sway_action_to_press(
    action: screenshot_receipts::SwayIpcAction,
) -> Option<crate::bigpicture::input::Press> {
    use crate::bigpicture::focus::Dir;
    use crate::bigpicture::input::Press;
    use screenshot_receipts::SwayIpcAction;
    match action {
        SwayIpcAction::VolumeUp => Some(Press::VolumeStep(1)),
        SwayIpcAction::VolumeDown => Some(Press::VolumeStep(-1)),
        SwayIpcAction::VolumeMute => Some(Press::VolumeMute),
        SwayIpcAction::BrightnessUp => Some(Press::BrightnessStep(1)),
        SwayIpcAction::BrightnessDown => Some(Press::BrightnessStep(-1)),
        SwayIpcAction::CompositorRepaint | SwayIpcAction::Screenshot => None,
        SwayIpcAction::Guide => Some(Press::Guide),
        SwayIpcAction::QuickAccess => Some(Press::QuickAccess),
        SwayIpcAction::ToggleOsk => Some(Press::ToggleOsk),
        SwayIpcAction::Up => Some(Press::Move(Dir::Up)),
        SwayIpcAction::Down => Some(Press::Move(Dir::Down)),
        SwayIpcAction::Left => Some(Press::Move(Dir::Left)),
        SwayIpcAction::Right => Some(Press::Move(Dir::Right)),
        SwayIpcAction::Accept => Some(Press::A),
        SwayIpcAction::Back => Some(Press::B),
        SwayIpcAction::Lb => Some(Press::Lb),
        SwayIpcAction::Rb => Some(Press::Rb),
    }
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn enqueue_background_odin_press(queue: &mut Vec<crate::bigpicture::input::Press>, press: crate::bigpicture::input::Press) -> bool {
    use crate::bigpicture::input::Press;
    if !matches!(press, Press::Guide | Press::QuickAccess | Press::ToggleOsk)
        || queue.len() >= MAX_QUEUED_SWAY_PRESSES || queue.last() == Some(&press)
    {
        return false;
    }
    queue.push(press);
    true
}

#[cfg(any(test, target_os = "linux"))]
fn dispatch_sway_ipc_action(
    action: screenshot_receipts::SwayIpcAction,
    shot_flag: &AtomicBool,
    odin_presses: &std::sync::Mutex<Vec<crate::bigpicture::input::Press>>,
) -> bool {
    // Repaint is a wake receipt, never a controller or screenshot action. It
    // succeeds even if the input queue is full; do not acquire the queue lock.
    if action == screenshot_receipts::SwayIpcAction::CompositorRepaint {
        return true;
    }
    if action == screenshot_receipts::SwayIpcAction::Screenshot {
        return queue_sway_screenshot(client::ingame::parent_screenshot_allowed(),shot_flag);
    }
    if let Some(press) = sway_action_to_press(action) {
        let mut q = odin_presses.lock().unwrap_or_else(|e| e.into_inner());
        if q.len() >= MAX_QUEUED_SWAY_PRESSES {
            return false; // do not report a dropped press as dispatched
        }
        q.push(press);
        return true;
    }
    false
}

#[cfg(any(test, target_os = "linux"))]
fn queue_sway_screenshot(allowed: bool, flag: &AtomicBool) -> bool {
    flag.store(allowed,Ordering::Release);
    allowed
}

// Only the explicitly configured chord of an already armed recording mode
// is registered. We never read raw keyboard input or use ticks as consent.
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
mod recording_keys {
    use serde_json::Value;

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub(super) struct Key {
        pub symbol: char,
        pub manual: bool,
        pub publication: u64,
    }

    impl Key {
        fn token(self) -> String {
            let verb = if self.manual { "manual" } else { "recent" };
            format!("nop aurora-record-{verb}-{:x}-{}", self.publication, self.symbol)
        }

        fn command(self, enable: bool) -> Option<String> {
            if self.publication == 0 || !(self.symbol.is_ascii_lowercase() || self.symbol.is_ascii_digit()) {
                return None;
            }
            let chord = format!("--no-repeat Control+Shift+{}", self.symbol);
            Some(if enable {
                format!("bindsym {chord} {}", self.token())
            } else {
                format!("unbindsym {chord}")
            })
        }

        fn accepts(self, kind: u32, event: &Value) -> bool {
            if kind != super::SWAY_BINDING_EVENT || event["change"] != "run" {
                return false;
            }
            let binding = &event["binding"];
            let Some(mods) = binding["event_state_mask"].as_array() else { return false };
            let Some(symbols) = binding["symbols"].as_array() else { return false };
            let symbol = self.symbol.to_string();
            binding["input_type"] == "keyboard"
                && binding["command"].as_str() == Some(self.token().as_str())
                && binding["symbol"].as_str() == Some(symbol.as_str())
                && symbols.len() == 1 && symbols[0] == binding["symbol"]
                && mods.len() == 2 && mods.iter().any(|m| m == "Shift")
                && mods.iter().any(|m| m == "Control" || m == "Ctrl")
        }
    }

    // This is the private generated Odin layout. Never take a chord away
    // from a desktop session or an imported/user-supplied key map.
    fn managed_layout(config: &str) -> bool {
        let mut guide = false;
        let mut quick = false;
        for line in config.lines().map(str::trim) {
            match line {
                "bindsym --no-repeat Mod4+1 nop aurora-guide" => guide = true,
                "bindsym --no-repeat Mod4+2 nop aurora-qam" => quick = true,
                "bindsym --no-repeat Mod4+x nop aurora-osk"
                | "bindsym --no-repeat F12 nop aurora-screenshot" => {}
                _ if line.starts_with("bindsym --locked XF86") && line.contains(" nop aurora-")
                    && !line.contains(['+', ';', ',']) => {}
                _ if line.starts_with("bindsym --no-repeat Mod4+Shift+d exec exec ")
                    && !line.contains([';', ',']) => {}
                _ => {
                    let lower = line.to_ascii_lowercase();
                    if lower.contains("bindsym") || lower.contains("bindcode")
                        || lower.starts_with("include") || lower.starts_with("mode ") {
                        return false;
                    }
                }
            }
        }
        guide && quick
    }

    // All retries are within one private compositor/configuration and one
    // published chord. Once a write has started, a missing ACK is not proof
    // that Sway did nothing.
    const BIND_ATTEMPTS: usize = 3;

    #[derive(Default)]
    struct BindingLease {
        config: Option<String>,
    }

    impl BindingLease {
        fn begin_install(&mut self, config: &str, current: bool) -> bool {
            if !current || !managed_layout(config) {
                return false;
            }
            if let Some(ours) = &self.config {
                return ours == config;
            }
            self.config = Some(config.to_owned());
            true
        }

        fn can_release(&self, config: &str) -> bool {
            self.config.as_deref() == Some(config) && managed_layout(config)
        }
    }

    #[derive(Clone, Copy, PartialEq, Eq)]
    enum Release {
        NotSent,
        Acknowledged,
        Unknown,
    }

    impl Release {
        fn can_retry(self) -> bool {
            // A timeout after writing may mean the chord was removed, so
            // never issue another unbind against an unproven new owner.
            self == Self::NotSent
        }
    }

    fn live_publication(key: Key, requested: Option<Key>, changed: bool) -> bool {
        !changed && requested == Some(key)
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    mod native {
        use super::{BIND_ATTEMPTS, BindingLease, Key, Release, Value, live_publication};
        use super::super::LinuxWake;
        use crate::bigpicture::{ReplayQueueStamp, capture_registered_recording_key};
        use std::future::Future;
    use std::os::fd::AsRawFd;
        use std::sync::{Arc, Mutex};
        use std::time::Duration;
        use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
        use tokio::net::UnixStream;
        use tokio::sync::watch;
        use tokio::time::timeout;

        #[derive(Default)]
        struct Mailbox {
            stamp: Option<(Key, ReplayQueueStamp)>,
            failed: Option<Key>,
        }
        type Pending = Arc<Mutex<Mailbox>>;

        #[derive(Default)]
        pub(crate) struct Channel {
            sender: Option<watch::Sender<Option<Key>>>,
            pending: Pending,
        }

        impl Channel {
            pub(crate) fn update(&mut self, requested: Option<(char, bool, u64)>,
                rt: &tokio::runtime::Runtime, ctx: &egui::Context) -> (Option<ReplayQueueStamp>, bool) {
                let key = requested.map(|(symbol, manual, publication)| Key { symbol, manual, publication });
                if self.sender.is_none() && key.is_some() {
                    if !crate::odin_session::is_drm_session()
                        || std::env::var("AURORA_WAYLAND_SESSION").as_deref() != Ok("drm") {
                        return (None, false);
                    }
                    let Some(pid) = std::env::var("AURORA_SWAY_PID").ok()
                        .and_then(|pid| pid.parse::<u32>().ok()).filter(|pid| *pid > 0) else {
                        return (None, false);
                    };
                    let Ok(path) = std::env::var("SWAYSOCK") else { return (None, false) };
                    let (sender, receiver) = watch::channel(None);
                    let wake = LinuxWake::new(ctx);
                    rt.spawn(drive(receiver, self.pending.clone(), move || {
                        let path = path.clone();
                        async move { connect(&path, pid).await }
                    }, move || wake.request(), Duration::from_millis(900), Duration::from_millis(200)));
                    self.sender = Some(sender);
                }
                let Some(sender) = self.sender.as_ref() else { return (None, false) };
                let changed = *sender.borrow() != key;
                let Ok(mut slot) = self.pending.lock() else { return (None, false) };
                if changed {
                    *slot = Mailbox::default();
                    sender.send_replace(key);
                    return (None, false);
                }
                let stamp = slot.stamp.take().and_then(|(source, stamp)| {
                    (Some(source) == key && source.manual == stamp.is_manual()).then_some(stamp)
                });
                let failed = slot.failed.take().is_some_and(|source| Some(source) == key);
                (stamp, failed)
            }
        }

        async fn read(stream: &mut (impl AsyncRead + Unpin)) -> Option<(u32, Value)> {
            let mut header = [0u8; 14];
            stream.read_exact(&mut header).await.ok()?;
            if &header[..6] != b"i3-ipc" { return None; }
            let n = u32::from_ne_bytes(header[6..10].try_into().ok()?) as usize;
            if n > 256 * 1024 { return None; }
            let kind = u32::from_ne_bytes(header[10..14].try_into().ok()?);
            let mut data = vec![0; n];
            stream.read_exact(&mut data).await.ok()?;
            Some((kind, serde_json::from_slice(&data).ok()?))
        }

        async fn rpc(stream: &mut (impl AsyncRead + AsyncWrite + Unpin), kind: u32, body: &str) -> Option<Value> {
            let mut out = b"i3-ipc".to_vec();
            out.extend_from_slice(&(body.len() as u32).to_ne_bytes());
            out.extend_from_slice(&kind.to_ne_bytes());
            out.extend_from_slice(body.as_bytes());
            stream.write_all(&out).await.ok()?;
            let (reply, value) = read(stream).await?;
            (reply == kind).then_some(value)
        }

        async fn connect(path: &str, pid: u32) -> Option<UnixStream> {
            let stream = UnixStream::connect(path).await.ok()?;
            crate::odin_session::verify_sway_fd(stream.as_raw_fd(), pid).ok()?;
            Some(stream)
        }

        async fn command(stream: &mut (impl AsyncRead + AsyncWrite + Unpin), key: Key, enable: bool) -> Option<bool> {
            let reply = rpc(stream, 0, &key.command(enable)?).await?;
            let [one] = reply.as_array()?.as_slice() else { return None };
            one["success"].as_bool()
        }

        fn current(rx: &watch::Receiver<Option<Key>>, key: Key) -> bool {
            let requested = *rx.borrow();
            live_publication(key, requested, !matches!(rx.has_changed(), Ok(false)))
        }

        async fn release_once<S, F>(connect: &mut impl FnMut() -> F, key: Key,
            lease: &BindingLease, deadline: Duration) -> Release
        where
            S: AsyncRead + AsyncWrite + Unpin,
            F: Future<Output = Option<S>>,
        {
            let preflight = async {
                let mut stream = connect().await?;
                let config = rpc(&mut stream, 9, "").await?;
                lease.can_release(config["config"].as_str()?).then_some(stream)
            };
            let Ok(Some(mut stream)) = timeout(deadline, preflight).await else {
                return Release::NotSent;
            };
            if matches!(timeout(deadline, command(&mut stream, key, false)).await, Ok(Some(true))) {
                Release::Acknowledged
            } else {
                Release::Unknown
            }
        }

        async fn drive<S, F>(mut rx: watch::Receiver<Option<Key>>, pending: Pending,
            mut connect: impl FnMut() -> F, wake: impl Fn(), deadline: Duration, backoff: Duration)
        where
            S: AsyncRead + AsyncWrite + Unpin,
            F: Future<Output = Option<S>>,
        {
            // Unknown unbinds are not an ownership grant. Do not overwrite
            // that chord again in this pinned compositor session.
            let mut unknown = std::collections::HashSet::new();
            while rx.changed().await.is_ok() {
                let Some(key) = *rx.borrow_and_update() else { continue };
                let mut lease = BindingLease::default();
                if !unknown.contains(&key.symbol) {
                    'attempts: for attempt in 0..BIND_ATTEMPTS {
                        if !current(&rx, key) {
                            break;
                        }
                        // Each socket belongs to one attempt/publication.
                        // A stale ACK cannot make the next publication live.
                        let setup = async {
                            let mut stream = connect().await?;
                            let config = rpc(&mut stream, 9, "").await?;
                            key.command(true)?;
                            let already_attempted = lease.config.is_some();
                            if !lease.begin_install(config["config"].as_str()?,
                                current(&rx, key)) {
                                return None;
                            }
                            // Preserve the same token if an install ACK was
                            // lost; retry only in the same verified layout.
                            if !command(&mut stream, key, true).await? {
                                // An explicit rejection of the first write
                                // is not permission to alter this chord.
                                if !already_attempted {
                                    lease.config = None;
                                }
                                return None;
                            }
                            if !current(&rx, key)
                                || rpc(&mut stream, 2, r#"["binding"]"#).await?["success"] != true {
                                return None;
                            }
                            Some(stream)
                        };
                        if let Ok(Some(mut stream)) = timeout(deadline, setup).await {
                            loop {
                                tokio::select! {
                                    biased;
                                    changed = rx.changed() => {
                                        if changed.is_ok() { rx.mark_changed(); }
                                        break 'attempts;
                                    }
                                    event = read(&mut stream) => {
                                        let Some((kind, event)) = event else { break };
                                        if !key.accepts(kind, &event)
                                            || !current(&rx, key) {
                                            continue;
                                        }
                                        let Some(stamp) = capture_registered_recording_key(key.publication, key.manual)
                                            else { continue };
                                        if let Ok(mut slot) = pending.lock() {
                                            if slot.stamp.is_none() && current(&rx, key) {
                                                slot.stamp = Some((key, stamp));
                                                drop(slot);
                                                wake();
                                            }
                                        }
                                    }
                                }
                            }
                        }
                        if let Ok(mut slot) = pending.lock() { slot.stamp = None; }
                        if attempt + 1 < BIND_ATTEMPTS {
                            tokio::select! {
                                biased;
                                changed = rx.changed() => {
                                    if changed.is_ok() { rx.mark_changed(); }
                                    break;
                                }
                                _ = tokio::time::sleep(backoff) => {}
                            }
                        }
                    }
                }
                if let Ok(mut slot) = pending.lock() { slot.stamp = None; }
                if lease.config.is_some() {
                    let mut result = Release::NotSent;
                    for attempt in 0..BIND_ATTEMPTS {
                        result = release_once(&mut connect, key, &lease, deadline).await;
                        if !result.can_retry() || attempt + 1 == BIND_ATTEMPTS {
                            break;
                        }
                        tokio::time::sleep(backoff).await;
                    }
                    if result != Release::Acknowledged {
                        unknown.insert(key.symbol);
                        tracing::warn!(publication = key.publication,
                            "Managed recording shortcut cleanup is unconfirmed");
                    }
                }
                if let Ok(mut slot) = pending.lock() {
                    if current(&rx, key) {
                        slot.failed = Some(key);
                        drop(slot);
                        wake();
                    }
                }
            }
        }

        #[cfg(test)]
        mod tests {
            use super::*;
            use tokio::io::{DuplexStream, duplex};

            const CONFIG: &str = "bindsym --no-repeat Mod4+1 nop aurora-guide\nbindsym --no-repeat Mod4+2 nop aurora-qam";

            async fn expect_request(io: &mut DuplexStream, kind: u32, body: &str) {
                let mut header = [0; 14];
                io.read_exact(&mut header).await.unwrap();
                assert_eq!(&header[..6], b"i3-ipc");
                assert_eq!(u32::from_ne_bytes(header[10..14].try_into().unwrap()), kind);
                assert_eq!(u32::from_ne_bytes(header[6..10].try_into().unwrap()) as usize, body.len());
                let mut bytes = vec![0; body.len()];
                io.read_exact(&mut bytes).await.unwrap();
                assert_eq!(bytes.as_slice(), body.as_bytes());
            }

            async fn reply(io: &mut DuplexStream, kind: u32, body: &Value) {
                let body = body.to_string();
                let mut frame = b"i3-ipc".to_vec();
                frame.extend_from_slice(&(body.len() as u32).to_ne_bytes());
                frame.extend_from_slice(&kind.to_ne_bytes());
                frame.extend_from_slice(body.as_bytes());
                io.write_all(&frame).await.unwrap();
            }

            async fn provide_config(io: &mut DuplexStream) {
                expect_request(io, 9, "").await;
                reply(io, 9, &serde_json::json!({ "config": CONFIG })).await;
            }

            #[test]
            fn m29j_fake_rpc_recovers_lost_install_ack_in_the_same_publication() {
                let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
                rt.block_on(async {
                    let (sender, receiver) = watch::channel(None);
                    let (first, mut first_server) = duplex(1024);
                    let (retry, mut retry_server) = duplex(1024);
                    let (cleanup, mut cleanup_server) = duplex(1024);
                    let mut streams = [first, retry, cleanup].into_iter();
                    let pending = Pending::default();
                    let key = Key { symbol: 'r', manual: true, publication: 37 };
                    let script = async {
                        sender.send_replace(Some(key));
                        provide_config(&mut first_server).await;
                        let bind = key.command(true).unwrap();
                        expect_request(&mut first_server, 0, &bind).await;
                        // First command could have executed; its ACK is lost.
                        provide_config(&mut retry_server).await;
                        expect_request(&mut retry_server, 0, &bind).await;
                        reply(&mut retry_server, 0, &serde_json::json!([{ "success": true }])).await;
                        expect_request(&mut retry_server, 2, r#"["binding"]"#).await;
                        reply(&mut retry_server, 2, &serde_json::json!({ "success": true })).await;
                        assert!(pending.lock().unwrap().failed.is_none());
                        sender.send_replace(None);
                        provide_config(&mut cleanup_server).await;
                        expect_request(&mut cleanup_server, 0, &key.command(false).unwrap()).await;
                        reply(&mut cleanup_server, 0, &serde_json::json!([{ "success": true }])).await;
                        let mut byte = [0];
                        assert_eq!(cleanup_server.read(&mut byte).await.unwrap(), 0);
                    };
                    timeout(Duration::from_secs(5), async {
                        tokio::select! {
                            _ = drive(receiver, pending.clone(), || std::future::ready(streams.next()),
                                || {}, Duration::from_millis(200), Duration::ZERO) => {
                                panic!("worker stopped before the script completed")
                            }
                            _ = script => {}
                        }
                    }).await.unwrap();
                });
            }

            #[test]
            fn m29j_fake_rpc_retries_then_retires_a_delayed_install_ack() {
                let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
                rt.block_on(async {
                    let (sender, receiver) = watch::channel(None);
                    let (first, mut first_server) = duplex(1024);
                    let (retry, mut retry_server) = duplex(1024);
                    let (cleanup, mut cleanup_server) = duplex(1024);
                    let mut streams = [first, retry, cleanup].into_iter();
                    let pending = Pending::default();
                    let finished = tokio::sync::Notify::new();
                    let old = Key { symbol: 'r', manual: true, publication: 37 };
                    let new = Key { publication: 38, ..old };
                    let script = async {
                        sender.send_replace(Some(old));
                        provide_config(&mut first_server).await;
                        let bind = old.command(true).unwrap();
                        expect_request(&mut first_server, 0, &bind).await;
                        // Leave the first connection open but drop its ACK.
                        provide_config(&mut retry_server).await;
                        expect_request(&mut retry_server, 0, &bind).await;
                        sender.send_replace(Some(new));
                        reply(&mut retry_server, 0, &serde_json::json!([{ "success": true }])).await;
                        let mut byte = [0];
                        assert_eq!(retry_server.read(&mut byte).await.unwrap(), 0); // no subscription
                        provide_config(&mut cleanup_server).await;
                        expect_request(&mut cleanup_server, 0, &old.command(false).unwrap()).await;
                        // Swallow the unbind ACK: no additional connection is granted.
                        finished.notified().await;
                        let slot = pending.lock().unwrap();
                        assert!(slot.stamp.is_none());
                        assert_eq!(slot.failed, Some(new));
                    };
                    let mut connections = 0;
                    timeout(Duration::from_secs(5), async {
                        tokio::select! {
                            _ = drive(receiver, pending.clone(), || {
                                connections += 1;
                                std::future::ready(streams.next())
                            }, || finished.notify_one(), Duration::from_millis(200), Duration::ZERO) => {
                                panic!("worker stopped before the script completed")
                            }
                            _ = script => {}
                        }
                    }).await.unwrap();
                    assert_eq!(connections, 3);
                });
            }
        }
    }
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    pub(super) use native::Channel;

    #[test]
    fn m29j_recording_initial_timeout_retries_same_publication_only() {
        let config = "bindsym --no-repeat Mod4+1 nop aurora-guide\nbindsym --no-repeat Mod4+2 nop aurora-qam";
        let key = Key { symbol: 'r', manual: true, publication: 37 };
        let new = Key { publication: 38, ..key };
        let mut calls = Vec::new();
        let mut lease = BindingLease::default();
        for outcome in [None, Some(true)].into_iter().take(BIND_ATTEMPTS) {
            assert!(lease.begin_install(config, live_publication(key, Some(key), false)));
            calls.push(key.command(true).unwrap());
            // Simulated first install ACK loss, then a reply for the same token.
            if outcome == Some(true) {
                break;
            }
        }
        assert_eq!(calls.len(), 2);
        assert_eq!(calls[0], calls[1]);
        assert!(!lease.begin_install(config, live_publication(key, Some(new), true)));
        assert!(!live_publication(key, Some(key), true)); // A -> B -> A
        assert!(lease.can_release(config));
    }

    #[test]
    fn m29j_recording_unconfirmed_cleanup_is_not_a_new_binding_grant() {
        let config = "bindsym --no-repeat Mod4+1 nop aurora-guide\nbindsym --no-repeat Mod4+2 nop aurora-qam";
        let mut lease = BindingLease::default();
        assert!(lease.begin_install(config, true));
        let changed = format!("{config}\nbindsym --no-repeat Control+Shift+r nop user-chord");
        assert!(!lease.begin_install(&changed, true));
        assert!(!lease.can_release(&changed));
        assert!(lease.can_release(config));
        // Retry an unavailable transport before sending, but never duplicate
        // the unbind after the response may have been lost.
        let mut replies = [Release::NotSent, Release::Unknown, Release::Acknowledged].into_iter();
        let result = replies.by_ref().take(BIND_ATTEMPTS).find(|step| !step.can_retry());
        assert!(result == Some(Release::Unknown));
        assert!(replies.next() == Some(Release::Acknowledged));
    }

    #[test]
    fn w52_recording_key_requires_exact_binding_mode_and_live_publication() {
        let k = Key { symbol: 'r', manual: true, publication: 37 };
        let evt = serde_json::json!({"change":"run","binding":{
            "input_type":"keyboard","symbol":"r","symbols":["r"],
            "event_state_mask":["Shift","Control"],"command":k.token()
        }});
        let binding = super::SWAY_BINDING_EVENT;
        assert!(k.accepts(binding, &evt));
        assert!(!k.accepts(super::SWAY_TICK_EVENT, &evt));
        assert!(!(Key { manual: false, ..k }).accepts(binding, &evt));
        assert!(!(Key { publication: 38, ..k }).accepts(binding, &evt));
        for (field, value) in [
            ("event_state_mask", serde_json::json!(["Control","Shift","Mod4"])),
            ("input_type", serde_json::json!("mouse")),
            ("symbol", serde_json::json!("t")),
            ("symbols", serde_json::json!(["r","t"])),
            ("command", serde_json::json!("nop aurora-repaint"))
        ] {
            let mut wrong = evt.clone();
            wrong["binding"][field] = value;
            assert!(!k.accepts(binding, &wrong));
        }
        assert_eq!(k.command(false).unwrap(), "unbindsym --no-repeat Control+Shift+r");
        assert!((Key { symbol: ';', ..k }).command(true).is_none());
        let config = "bindsym --no-repeat Mod4+1 nop aurora-guide\nbindsym --no-repeat Mod4+2 nop aurora-qam";
        assert!(managed_layout(config));
        assert!(!managed_layout(&format!("{config}\nbindsym Ctrl+Shift+r nop user-chord")));
        assert!(!managed_layout(&format!("{config}\ninclude other.conf")));
    }
}

#[cfg(any(test, target_os = "linux"))]
const SWAY_BINDING_EVENT: u32 = 0x8000_0005;
#[cfg(any(test, target_os = "linux"))]
const SWAY_TICK_EVENT: u32 = 0x8000_0007;

/// Queue before waking logic: an occluded ROOT need not paint for the layer
/// drawer to see the press in the next logic pass.
#[cfg(any(test, target_os = "linux"))]
fn handle_sway_ipc_event(
    kind: u32, payload: &[u8], shot_flag: &AtomicBool,
    odin_presses: &std::sync::Mutex<Vec<crate::bigpicture::input::Press>>,
    wake: impl FnOnce(),
) {
    use screenshot_receipts::SwayIpcAction;
    let parse = match kind {
        SWAY_BINDING_EVENT => screenshot_receipts::parse_sway_binding_event,
        SWAY_TICK_EVENT => screenshot_receipts::parse_sway_tick_event,
        _ => return,
    };
    let Some(action) = serde_json::from_slice(payload).ok().and_then(|event| parse(&event)) else { return };
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    if matches!(action, SwayIpcAction::Screenshot) && client::ingame::parent_screenshot_allowed() {
        shot_route::request(Instant::now());
    }
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    if matches!(action, SwayIpcAction::QuickAccess | SwayIpcAction::Guide) {
        crate::odin_sway::text_target::revoke_overlay_focus_return();
    }
    if dispatch_sway_ipc_action(action, shot_flag, odin_presses) {
        // LinuxWake requests the Odin LogicWake and ROOT viewport repaint.
        // For CompositorRepaint this call is the entire observable action.
        wake();
        if matches!(action, SwayIpcAction::QuickAccess | SwayIpcAction::Guide | SwayIpcAction::Screenshot) {
            eprintln!("aurora-sway-ipc: dispatched {action:?}");
        }
    }
}

#[cfg(target_os = "linux")]
async fn run_sway_ipc_listener(
    sock_path: String,
    expected_pid: Option<i32>,
    shot_flag: Arc<AtomicBool>,
    odin_presses: Arc<std::sync::Mutex<Vec<crate::bigpicture::input::Press>>>,
    retired: Arc<AtomicBool>,
    wake: LinuxWake,
) {
    use std::time::Duration;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    const MAGIC: &[u8; 6] = b"i3-ipc";
    const SUBSCRIBE: u32 = 2;
    const INITIAL_BACKOFF: Duration = Duration::from_millis(250);
    const MAX_BACKOFF: Duration = Duration::from_secs(5);

    let mut backoff = INITIAL_BACKOFF;
    let mut logged_ready = false;
    loop {
        let mut stream = match tokio::net::UnixStream::connect(&sock_path).await {
            Ok(s) => s,
            Err(e) => {
                tracing::debug!("sway ipc listener: could not connect to {sock_path}: {e}");
                tokio::time::sleep(backoff).await;
                backoff = (backoff * 2).min(MAX_BACKOFF);
                continue;
            }
        };
        let Ok(cred) = stream.peer_cred() else {
            tracing::warn!("sway ipc listener: could not verify IPC peer credentials");
            return;
        };
        // SAFETY: geteuid has no preconditions.
        let uid_ok = cred.uid() == unsafe { libc::geteuid() };
        let pid_ok = expected_pid.is_none_or(|p| cred.pid() == Some(p));
        if !uid_ok || !pid_ok {
            tracing::warn!("sway ipc listener: refusing unexpected IPC peer");
            return;
        }
        // Reuse this authenticated connection, not another timer/socket per
        // paint. These extra notifications only revoke an ordinary close visit.
        #[cfg(target_arch = "aarch64")]
        let body: &[u8] = br#"["binding","tick","window","workspace","input"]"#;
        #[cfg(not(target_arch = "aarch64"))]
        let body = br#"["binding","tick"]"#;
        let mut req = Vec::with_capacity(14 + body.len());
        req.extend_from_slice(MAGIC);
        req.extend_from_slice(&(body.len() as u32).to_ne_bytes());
        req.extend_from_slice(&SUBSCRIBE.to_ne_bytes());
        req.extend_from_slice(body);
        if stream.write_all(&req).await.is_err() {
            tokio::time::sleep(backoff).await;
            backoff = (backoff * 2).min(MAX_BACKOFF);
            continue;
        }
        let mut subscribed = false;
        loop {
            let mut hdr = [0u8; 14];
            if stream.read_exact(&mut hdr).await.is_err() {
                break;
            }
            if &hdr[..6] != MAGIC {
                break;
            }
            let len = u32::from_ne_bytes([hdr[6], hdr[7], hdr[8], hdr[9]]) as usize;
            let kind = u32::from_ne_bytes([hdr[10], hdr[11], hdr[12], hdr[13]]);
            if len > 256 * 1024 {
                break;
            }
            let mut payload = vec![0u8; len];
            if stream.read_exact(&mut payload).await.is_err() {
                break;
            }
            if kind == SUBSCRIBE {
                subscribed = serde_json::from_slice::<serde_json::Value>(&payload).ok()
                    .is_some_and(|reply| reply.get("success").and_then(serde_json::Value::as_bool) == Some(true));
                if !subscribed { break; }
                backoff = INITIAL_BACKOFF;
                if !logged_ready {
                    logged_ready = true;
                    eprintln!("aurora-sway-ipc: ready");
                }
            } else if subscribed {
                #[cfg(target_arch = "aarch64")]
                if matches!(kind, 0x8000_0000 | 0x8000_0003 | 0x8000_0015) {
                    let change = serde_json::from_slice::<serde_json::Value>(&payload).ok();
                    let unchanged = kind == 0x8000_0003 && change.as_ref().and_then(|v| v["change"].as_str())
                        .is_some_and(|c| matches!(c, "title" | "urgent" | "mark"));
                    if !unchanged { crate::odin_sway::text_target::revoke_overlay_focus_return(); }
                    continue;
                }
                handle_sway_ipc_event(kind, &payload, &shot_flag, &odin_presses, || wake.request());
            }
        }
        if subscribed {
            shot_flag.store(false, Ordering::Release);
            odin_presses.lock().unwrap_or_else(|e| e.into_inner()).clear();
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            crate::odin_sway::text_target::revoke_overlay_focus_return();
            retired.store(true, Ordering::Release);
            wake.request();
        }
        tracing::debug!("sway ipc listener: disconnected from {sock_path}, reconnecting");
        tokio::time::sleep(backoff).await;
        backoff = (backoff * 2).min(MAX_BACKOFF);
    }
}

/// What the overview and achievements need, once per game session.
fn load_once(app: &mut SteamApp) {
    if !app.overlay.open || app.overlay.asked {
        return;
    }
    app.overlay.asked = true;
    if let Some((id, _)) = app.overlay.game {
        if !app.state.achievement_list.contains_key(&id) {
            app.client.send(Command::LoadAchievements { app_id: id, language: i18n::language().steam_name().into() });
        }
        let me = app.state.steam_id;
        if me != 0 && !app.state.player_games.contains_key(&me) {
            app.client.send(Command::LoadPlayerGames { steam_id: me, language: i18n::language().steam_name().into() });
        }
    }
}

// Match the Odin standalone layer's opt-in: passive cards must not wake
// the in-game HUD or leak into a frame opened by an explicit feedback toast.
fn suppress_passive_in_drm() -> bool {
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    {
        crate::odin_session::is_drm_session()
            && std::env::var("AURORA_TOAST_ALLOW_COMPOSITION").as_deref() != Ok("1")
    }
    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
    { false }
}

/// DND is a presentation decision: never delete unrelated desktop feedback,
/// but never replay an in-game card that was suppressed during its lifetime.
#[derive(Default, Clone, Copy)]
struct HudQuiet {
    muted: bool,
    hidden_through: Option<f64>,
}

impl HudQuiet {
    fn observe(&mut self, muted: bool, now: f64) {
        if (muted || self.muted) && now.is_finite() {
            self.hidden_through = Some(now + f64::from(HUD_TOAST_MS) / 1000.0);
        }
        self.muted = muted;
    }

    fn allowed<'a>(&self, queue: &'a [crate::app::Toast]) -> HudView<'a> {
        HudView { quiet: *self, queue }
    }
}

fn sync_hud_quiet(app: &mut SteamApp, now: f64) {
    let quiet = app.prefs.do_not_disturb ||
        crate::bigpicture::system::notif_rules::live_policy().effective_dnd(app.overlay.game.is_some());
    app.overlay.hud_quiet.observe(quiet, now);
}

use crate::bigpicture::system::notif_rules::FeedbackPriority;

// W07 has two typed routes, feedback and routine. The app owner supplies
// the inherent, more specific priority for typed critical failures in W11.
trait LegacyToastPriority {
    fn feedback_priority(&self) -> FeedbackPriority;
}
impl LegacyToastPriority for crate::app::Toast {
    fn feedback_priority(&self) -> FeedbackPriority {
        if self.is_feedback() { FeedbackPriority::OperationResult } else { FeedbackPriority::Routine }
    }
}

#[derive(Clone, Copy)]
struct HudView<'a> {
    quiet: HudQuiet,
    queue: &'a [crate::app::Toast],
}

impl HudView<'_> {
    fn is_empty(self) -> bool { hud_candidates(self, false).next().is_none() }
}

fn hud_candidates<'a>(view: HudView<'a>, feedback_only: bool) -> impl Iterator<Item = &'a crate::app::Toast> {
    // Choose the budget by typed priority before trimming to three, newest
    // within a tier. Never inspect the private title/body to classify it.
    [FeedbackPriority::CriticalFailure, FeedbackPriority::OperationResult, FeedbackPriority::Routine]
        .into_iter().flat_map(move |tier| view.queue.iter().rev().filter(move |t| {
            t.feedback_priority() == tier && (tier.survives_quiet() ||
                (!feedback_only && !view.quiet.muted &&
                 view.quiet.hidden_through.is_none_or(|cut| t.until > cut)))
        })).take(achievement_notifications::MAX_VISIBLE_TOASTS)
}

fn hud_copy(toast: &crate::app::Toast, hide_chat_previews: bool) -> (String, String) {
    if toast.is_download_complete() && hide_chat_previews {
        // The completion itself is public feedback, not a friend preview.
        // Never send the game title or any old subtitle under privacy.
        return (t!("Download complete").into(), String::new());
    }
    // Typed chat (including Steam kind 13) is redacted before the renderer
    // receives it. The title guard also covers legacy feedback-style previews.
    let (title, body) = toast.display_parts(hide_chat_previews);
    achievement_notifications::format_hud_toast(&title, &body, hide_chat_previews)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AwardPreemption {
    ScopedScreenshot,
    OtherPriority,
}

fn award_preemption(
    toasts: HudView<'_>, hide_chat_previews: bool, main_now: f64, feedback_only: bool,
) -> Option<AwardPreemption> {
    let mut preemption = None;
    for toast in hud_candidates(toasts, feedback_only) {
        if !toast.feedback_priority().survives_quiet()
            || hud_elapsed_ms(toast.until, main_now).is_none()
        {
            continue;
        }
        let (title, body) = hud_copy(toast, hide_chat_previews);
        if title.is_empty() && body.is_empty() {
            continue;
        }
        // These two routes passed account/app/launch retirement in refresh_popups.
        // Explicit failures, anonymous screenshots and other operation feedback
        // retain the original preemption, even during a screenshot burst.
        if toast.is_scoped_shot_failure()
            || (toast.screenshot_feedback_key().is_none() && !toast.is_admitted_named_screenshot()) {
            return Some(AwardPreemption::OtherPriority);
        }
        preemption = Some(AwardPreemption::ScopedScreenshot);
    }
    preemption
}

#[cfg(test)]
fn has_renderable_priority_feedback(
    toasts: HudView<'_>, hide_chat_previews: bool, main_now: f64, feedback_only: bool,
) -> bool {
    award_preemption(toasts, hide_chat_previews, main_now, feedback_only).is_some()
}

fn overlay_toast_signature(toasts: HudView<'_>, hide_chat_previews: bool, feedback_only: bool) -> Vec<(String, String, u64, bool)> {
    hud_candidates(toasts, feedback_only)
        .map(|toast| {
            let (title, body) = hud_copy(toast, hide_chat_previews);
            (title, body, toast.until.to_bits(), toast.is_download_complete())
        })
        .collect()
}

fn requires_native_achievement_visibility() -> bool {
    cfg!(all(target_os = "linux", target_arch = "aarch64")) && is_odin_session()
}

fn native_hook_achievement_observation(
    app: &SteamApp, renderer: Option<AppId>, now: Instant,
) -> achievement_notifications::NativeHookAchievements {
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    {
        use achievement_notifications::{HookAchievementOutput, HookAchievementScope, NativeHookAchievements};
        use crate::odin_sway::game_scaling::{Scope, foreground_readback};

        let scope = active_overlay_renderer(app.overlay.game.map(|(id, _)| id), app.state.playing)
            .filter(|_| !app.demo && !app.exiting && app.state.phase == client::state::Phase::LoggedIn
                && app.state.steam_id != 0 && app.state.launch_epoch != 0 && app.state.playing_revision != 0)
            .map(|app_id| HookAchievementScope {
                owner: app.state.steam_id,
                login: app.state.launch_epoch,
                app: app_id,
                launch: app.state.playing_revision,
            });
        // Read the same sealed Sway observation used by the native game-output
        // owner. It is independent of a HUD preference/scale result, the hook's
        // synthetic focus, and whether a drawer is merely requested/open.
        let output = scope
            .filter(|scope| renderer == Some(scope.app) && !app.overlay.suspended)
            .and_then(|scope| Scope::new(scope.owner, scope.login, scope.app, scope.launch))
            .and_then(|scope| foreground_readback(scope, now))
            .map(|proof| HookAchievementOutput {
                connection: proof.connection_generation,
                output: proof.output_generation,
                resource: proof.resource_generation,
                peer: proof.peer_pid,
                birth: proof.peer_start_ticks,
            });
        NativeHookAchievements { scope, output }
    }
    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
    {
        let _ = (app, renderer, now);
        Default::default()
    }
}

/// One in-game overlay frame, when one is due: the game's input in, the UI
/// run, the triangles out to the game.
fn ingame_frame(app: &mut SteamApp, ctx: &egui::Context, actions: &mut Vec<Action>) {
    let main_now = ctx.input(|i| i.time);
    app.toasts.retain(|t| t.until > main_now);
    let popups = app.refresh_popups();
    sync_hud_quiet(app, main_now);
    app.overlay.set_achievement_private(app.prefs.hide_chat_previews);
    load_once(app);
    let Some(mut s) = app.overlay.ingame.take() else { return };
    let active_game = active_overlay_renderer(app.overlay.game.map(|(id, _)| id), app.state.playing);
    let enabled = app.overlay.enabled && app.prefs.overlay_enabled;
    let session_ok = s.is_active_for(active_game);
    let t = app.prefs.theme.clone();
    s.theme(&t);
    // Opened or closed here (tray, a game's dialog request): tell the game.
    s.set_open_for(active_game, app.overlay.open && enabled);
    let active = app.overlay.open && enabled && session_ok;
    let managed = is_steam_skin(app, ctx);
    let managed_key = app.overlay.managed_game_hud.key.filter(|key|
        session_ok && !app.overlay.suspended && enabled && !app.demo
        && app.state.playing == Some(key.app_id) && app.state.playing_revision == key.launch_revision);
    let fps_visible = if managed {
        managed_key.and_then(|key| app.overlay.managed_game_hud.selection(key, true)).is_some()
    } else {
        app.prefs.fps_counter != crate::builtin::settings::FpsCorner::Off && app.overlay.fps.is_some()
    };
    if fps_visible && managed {
        let now = Instant::now();
        let fps_delay = managed_key.and_then(|key| app.overlay.managed_game_hud.hook_fps(key, now))
            .map(|(_, age)| MANAGED_HUD_SAMPLE_MAX_AGE.saturating_sub(age));
        let fps_expired = app.overlay.managed_game_hud.hook_sample
            .is_some_and(|(_, at, _)| now.saturating_duration_since(at) >= MANAGED_HUD_SAMPLE_MAX_AGE);
        if fps_expired { app.overlay.managed_game_hud.hook_sample = None; }
        let current_curve = managed_key.zip(app.overlay.present_history.scope).is_some_and(|(key, scope)|
            key.app_id == scope.app_id && key.launch_revision == scope.playing_revision
            && key.output_generation == scope.output_generation
            && app.overlay.managed_game_hud.selection(key, true)
                == Some((PerfOverlayLevel::FullVertical, ManagedGameHudPath::Hook)));
        let obsolete = !current_curve && !app.overlay.present_history.frames.is_empty();
        if obsolete { app.overlay.present_history.clear(); }
        app.overlay.present_history.service_expiry(now, fps_delay, fps_expired || obsolete,
            |delay| ctx.request_repaint_after_for(delay, egui::ViewportId::ROOT), || s.wake_now());
    }
    let feedback_only = suppress_passive_in_drm();
    let toast_sig = overlay_toast_signature(app.overlay.hud_quiet.allowed(&app.toasts), app.prefs.hide_chat_previews, feedback_only);
    let has_toasts = !toast_sig.is_empty();
    if toast_sig != app.overlay.last_toast_sig {
        app.overlay.last_toast_sig = toast_sig;
        s.wake_now();
    }
    let native_ready = if requires_native_achievement_visibility() {
        let now = Instant::now();
        let renderer = (session_ok && enabled && popups.achievements).then_some(s.conn.app_id);
        let observation = native_hook_achievement_observation(app, renderer, now);
        app.overlay.achievement_notifications.native_hook_ready(observation, now)
    } else {
        true
    };
    let notification_signature = if enabled && popups.achievements && native_ready {
        app.overlay.achievement_notifications.visible_signature()
    } else {
        [0; achievement_notifications::MAX_VISIBLE_TOASTS]
    };
    let notifications_visible = notification_signature.iter().any(|&id| id != 0);
    // Appearance/dismissal alone misses a sibling arriving or expiring while
    // another card remains visible in a reduced-motion or sleeping viewport.
    if notification_signature != app.overlay.last_achievement_signature {
        app.overlay.last_achievement_signature = notification_signature;
        s.wake_now();
    }
    let draw = session_ok && (active || (enabled && app.overlay.any_pinned()) || fps_visible || has_toasts || notifications_visible);
    let mut close = false;
    // The session is taken out of Overlay while drawing. Window content has no capture endpoint.
    let capture = session_ok.then_some(s.conn.app_id);
    s.run(ctx, draw, |ui| close |= content(app, ui, &t, actions, active, capture, main_now));
    if has_toasts {
        ctx.request_repaint_after(std::time::Duration::from_millis(250));
    }
    if !app.overlay.pending_steam_links.is_empty() {
        ctx.request_repaint_of(egui::ViewportId::ROOT);
    }
    if close && active {
        // The renderer was temporarily taken for this frame, so release its input
        // here as well as returning focus via the normal, app-scoped close path.
        app.overlay.close();
    } else if !enabled || !session_ok {
        app.overlay.open = false;
    }
    if active && !app.overlay.open {
        release_overlay_focus(&s.ctx, true);
    }
    s.set_open_for(active_game, app.overlay.open && enabled);
    app.overlay.ingame = Some(s);
}

/// eframe runs the main window's frames at most every 100 ms while it's
/// minimized or in the tray, which is how it usually is during a game: the
/// in-game overlay would run at 10 fps. So a 1×1 helper window that never
/// takes focus or shows in the taskbar gets the frames instead, and runs the
/// in-game overlay at full speed.
/// The app for a deferred viewport's callback.
struct AppPtr(*mut SteamApp);
// SAFETY: only used on the UI thread: eframe calls deferred viewport
// callbacks there, in their own frames, never inside `App::ui` (callers
// check that viewports aren't embedded), and the app outlives its viewports.
unsafe impl Send for AppPtr {}
unsafe impl Sync for AppPtr {}
impl AppPtr {
    fn get(&self) -> *mut SteamApp {
        self.0
    }
}

/// The window overlay's own viewport.
fn overlay_viewport() -> egui::ViewportId {
    egui::ViewportId::from_hash_of("aurora-overlay")
}

fn keep_ticking(app: &mut SteamApp, ctx: &egui::Context) {
    // Without real windows the callback would run inside this frame, while
    // `app` is borrowed: the main window's frames have to do then.
    if ctx.embed_viewports() {
        return;
    }
    // Linux: the main window keeps getting frames while minimized or behind
    // the game (GNOME on Wayland still sends them), so it drives the overlay.
    // A 1x1 fixed-size helper window is also a Wayland protocol error
    // ("Invalid min/max size") that closes the app.
    if cfg!(target_os = "linux") {
        return;
    }
    let app = AppPtr(app);
    let builder = egui::ViewportBuilder::default()
        .with_title(format!("{} overlay timer", i18n::BRAND))
        .with_decorations(false)
        .with_transparent(true)
        .with_taskbar(false)
        .with_active(false)
        .with_resizable(false)
        .with_mouse_passthrough(true)
        .with_position(egui::pos2(0.0, 0.0))
        .with_inner_size(egui::vec2(1.0, 1.0));
    ctx.show_viewport_deferred(crate::ingame::tick(), builder, move |ui, _| {
        // SAFETY: eframe calls a deferred viewport's callback on the UI
        // thread in its own frame, never inside `App::ui` (viewports aren't
        // embedded, checked above), and the app outlives its viewports.
        let app = unsafe { &mut *app.get() };
        let ctx = ui.ctx().clone();
        poll_ingame(app, &ctx);
        // Window commands from here would go to this helper window, so
        // actions wait for the main window's next frame.
        let mut actions = std::mem::take(&mut app.overlay.pending);
        ingame_frame(app, &ctx, &mut actions);
        app.overlay.pending = actions;
        if !app.overlay.pending.is_empty() {
            ctx.request_repaint_of(egui::ViewportId::ROOT);
        }
    });
}

/// Drive the overlay from `App::logic`, including when the main window is hidden.
pub fn logic(app: &mut SteamApp, ctx: &egui::Context) {
    #[cfg(target_os = "linux")]
    app.overlay.ensure_sway_ipc_listener(ctx, &app._rt);
    // A closed/suspended overlay may never draw another content frame.
    if app.overlay.notes.dirty.is_some() && (!app.overlay.is_visible() || !app.overlay.win(Win::Notes).open) {
        app.overlay.flush_notes();
    }
    let links = std::mem::take(&mut app.overlay.pending_steam_links);
    if !links.is_empty() {
        let mut routed = Vec::new();
        let mut actions = Vec::new();
        for link in links {
            app.route_link(ctx, &link, &mut routed);
        }
        app.route_overlay_actions(routed, &mut actions);
        app.apply_actions(ctx, actions);
        repaint_fallback(ctx);
    }
    if (!app.overlay.open || app.overlay.suspended || !app.overlay.win(Win::Pages).open || app.overlay.tab.is_none())
        && app.overlay.registry_page.take().is_some()
    {
        let page = &app.prefs.page;
        let arg = crate::links::retained_page_arg(page, app.current_arg.as_deref());
        app.registry.navigate(page, arg);
    }
    poll_ingame(app, ctx);
    if let Some((id, _)) = app.overlay.game {
        let dir = app.local.games.iter().find(|g| g.app_id == id).map(|g| g.install_dir.as_path());
        app.overlay.sync_hotkey(dir, ctx, &app._rt);
    }
    // The deferred viewport may already have handled this edge. Never
    // consume a second unregistered press after polling popups.
    let toggled = app.overlay.take_hotkey();
    if toggled && (app.overlay.open || app.prefs.overlay_enabled) {
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        if !app.overlay.open { crate::bigpicture::fence_recording_cover(app, true); }
        app.overlay.toggle();
        repaint_fallback(ctx);
    }
    let main_now = ctx.input(|i| i.time);
    app.toasts.retain(|t| t.until > main_now);
    let popups = app.refresh_popups();
    sync_hud_quiet(app, main_now);
    app.overlay.set_achievement_private(app.prefs.hide_chat_previews);
    let notifications_enabled = app.overlay.enabled && app.prefs.overlay_enabled && popups.achievements;
    if notifications_enabled && app.overlay.game.is_some_and(|(id, _)| matches!(app.state.launch_modes.get(&id), Some(client::LaunchMode::HeadlessHost { .. }))) {
        app.overlay.achievement_notifications.poll(&app.client, ctx);
    }
    if requires_native_achievement_visibility() {
        let now = Instant::now();
        let current = active_overlay_renderer(app.overlay.game.map(|(id, _)| id), app.state.playing);
        let renderer = app.overlay.ingame.as_ref()
            .filter(|s| notifications_enabled && s.is_active_for(current)).map(|s| s.conn.app_id);
        let observation = native_hook_achievement_observation(app, renderer, now);
        app.overlay.achievement_notifications.sync_native_hook(observation, ctx, now);
    } else {
        let can_show = app.overlay.ingame.is_some() || app.overlay.is_visible() || app.overlay.game_front;
        app.overlay.achievement_notifications.update(notifications_enabled && can_show, ctx);
    }
    let fallback_signature = if notifications_enabled && app.overlay.ingame.is_none() && app.overlay.game_front {
        app.overlay.achievement_notifications.visible_signature()
    } else {
        [0; achievement_notifications::MAX_VISIBLE_TOASTS]
    };
    let fallback_visible = fallback_signature.iter().any(|&id| id != 0);
    if fallback_visible != app.overlay.achievement_window_visible
        || fallback_signature != app.overlay.achievement_window_signature
    {
        app.overlay.achievement_window_visible = fallback_visible;
        app.overlay.achievement_window_signature = fallback_signature;
        repaint_fallback(ctx);
        ctx.request_repaint_of(egui::ViewportId::ROOT);
    }
    if app.overlay.ingame.is_none() {
        if is_odin_session() {
            app.overlay.open = false;
            app.overlay.fallback_vp_active = false;
            return;
        }
        if app.overlay.game.is_some() {
            let toast_fallback_visible = !app.overlay.hud_quiet.allowed(&app.toasts).is_empty() && app.overlay.game_front;
            let want_fallback_ui =
                app.overlay.open || (app.overlay.any_pinned() && app.overlay.game_front) || toast_fallback_visible;
            if want_fallback_ui != app.overlay.fallback_vp_active
                || !app.overlay.pending.is_empty()
                || toggled
                || app.overlay.preview.is_some()
                || toast_fallback_visible
            {
                ctx.send_viewport_cmd_to(
                    egui::ViewportId::ROOT,
                    egui::ViewportCommand::RequestPaintWhileHidden,
                );
                ctx.request_repaint();
            }
            if toast_fallback_visible {
                ctx.request_repaint_after(std::time::Duration::from_millis(250));
            }
        } else if app.overlay.fallback_vp_active {
            // Game exited while the fallback overlay viewport was open: ask ROOT for
            // one UI pass so `show()` omits the child viewport and closes it.
            ctx.send_viewport_cmd_to(
                egui::ViewportId::ROOT,
                egui::ViewportCommand::RequestPaintWhileHidden,
            );
            ctx.request_repaint();
        }
        return;
    }
    let mut actions = std::mem::take(&mut app.overlay.pending);
    ingame_frame(app, ctx, &mut actions);
    app.overlay.pending = actions;
    if !app.overlay.pending.is_empty() {
        ctx.request_repaint();
    }
}

fn repaint_fallback(ctx: &egui::Context) {
    // App::ui manages the fallback viewport even when the main window is hidden.
    ctx.send_viewport_cmd_to(egui::ViewportId::ROOT, egui::ViewportCommand::RequestPaintWhileHidden);
}

pub fn show(app: &mut SteamApp, ctx: &egui::Context, actions: &mut Vec<Action>) {
    if let Some(ticket) = app.overlay.force_cancel_pending.take() {
        app.client.send(Command::CancelForceExitReview { ticket });
    }
    actions.append(&mut app.overlay.pending);
    if app.overlay.suspended {
        return;
    }
    let active = app.overlay.open;
    let ingame = app.overlay.ingame.is_some();
    let main_now = ctx.input(|i| i.time);
    app.toasts.retain(|t| t.until > main_now);
    let toast_fallback_visible = !app.overlay.hud_quiet.allowed(&app.toasts).is_empty() && app.overlay.game_front && !is_odin_session();
    // Pinned windows and passive toasts only float over the game, not over other apps.
    if !ingame
        && !active
        && !app.overlay.achievement_window_visible
        && !(app.overlay.any_pinned() && app.overlay.game_front)
        && !toast_fallback_visible
    {
        app.overlay.passthrough = None;
        app.overlay.fallback_vp_active = false;
        return;
    }
    load_once(app);
    if let (Some(what), Some((id, _))) = (app.overlay.preview.take(), app.overlay.game) {
        use crate::builtin::hub::{HubTab, View};
        match what.as_str() {
            "store" => open_store(app, id),
            "achievements" => app.overlay.show_panel(Win::Achievements),
            "guides" => open_community(app, View::Guides(id), true),
            "discussions" => open_community(app, View::Forum { app: id, forum: String::new() }, true),
            _ => open_community(app, View::Hub { app: id, tab: HubTab::All }, true),
        }
    }
    let t = app.prefs.theme.clone();
    // Drawn inside the game: `logic` runs its UI (before this frame, and
    // while the window gets no frames).
    if app.overlay.ingame.is_some() {
        keep_ticking(app, ctx);
        return;
    }
    if is_odin_session() {
        app.overlay.open = false;
        app.overlay.passthrough = None;
        app.overlay.fallback_vp_active = false;
        return;
    }
    let viewport = overlay_viewport();
    // Not true fullscreen on Windows: Windows turns a window that exactly covers
    // the screen into exclusive fullscreen, which drops transparency (the game
    // went black). One pixel short keeps it a normal see-through window.
    // On Linux (especially GNOME Wayland), compositors ignore `with_position`
    // and clamp undecorated floating windows, so request fullscreen directly so
    // the fallback overlay fills the screen without needing manual maximize.
    let monitor = ctx.input(|i| i.viewport().monitor_size).unwrap_or(egui::vec2(1920.0, 1080.0));
    let builder = egui::ViewportBuilder::default()
        .with_title(format!("{} Overlay", i18n::BRAND))
        .with_decorations(false)
        .with_transparent(true)
        .with_always_on_top()
        .with_position(egui::pos2(0.0, 0.0))
        .with_inner_size(monitor - egui::vec2(0.0, 1.0))
        .with_mouse_passthrough(!active)
        .with_taskbar(false);
    #[cfg(target_os = "linux")]
    let builder = if crate::hyprland::is_available() {
        // Fixed-size Wayland toplevels map as floating in Hyprland. This also
        // avoids its tiled-window fullscreen policy during the initial map.
        builder.with_resizable(false)
    } else {
        builder.with_fullscreen(true)
    };
    // Give the transparent overlay its own frames while the main window is
    // minimized or behind the game.
    app.overlay.fallback_vp_active = true;
    if !ctx.embed_viewports() {
        #[cfg(windows)]
        let builder = builder.with_visible(false).with_active(false);
        let ptr = AppPtr(app);
        ctx.show_viewport_deferred(viewport, builder, move |ui, _class| {
            let app = unsafe { &mut *ptr.get() };
            if app.overlay.suspended || app.overlay.lost_window_focus(ui.ctx()) {
                release_overlay_focus(ui.ctx(), false);
                app.overlay.pressed.store(false, Ordering::Relaxed);
                return;
            }
            let was_open = app.overlay.open;
            // Shift+Tab while the overlay is in front closes it right here.
            if was_open && app.overlay.take_hotkey() {
                release_overlay_focus(ui.ctx(), false);
                app.overlay.toggle();
            }
            let active = app.overlay.open;
            let opened_now = active && !app.overlay.focused;
            #[cfg(windows)]
            let first_frame = app.overlay.passthrough.is_none();
            if app.overlay.passthrough != Some(!active) {
                ui.ctx().send_viewport_cmd(egui::ViewportCommand::MousePassthrough(!active));
                app.overlay.passthrough = Some(!active);
            }
            #[cfg(target_os = "linux")]
            if active && !app.overlay.hypr_placed && crate::hyprland::is_available() {
                app.overlay.hypr_placed = true;
                if let Some((ws_id, ws_name)) = app.overlay.game_hypr_ws.clone() {
                    let hypr_state = app.overlay.hypr_state.clone();
                    let generation = hypr_state
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .placement_generation;
                    let game_addr = app.overlay.game_hypr_addr.clone();
                    let overlay_title = format!("{} Overlay", i18n::BRAND);
                    let our_pid = std::process::id();
                    app._rt.spawn_blocking(move || {
                        for attempt in 0..16 {
                            {
                                let st = hypr_state.lock().unwrap_or_else(|e| e.into_inner());
                                if st.placement_generation != generation {
                                    return;
                                }
                            }
                            let all_clients = crate::hyprland::clients();
                            if let Some(win) = crate::hyprland::select_overlay_window(
                                &all_clients,
                                our_pid,
                                &overlay_title,
                            )
                            .filter(|win| win.mapped && !win.hidden)
                            {
                                if win.fullscreen != 0 {
                                    tracing::warn!("Hyprland overlay must be non-fullscreen to float above a game");
                                    return;
                                }
                                let monitors = crate::hyprland::monitors();
                                let target_game = game_addr.as_deref().and_then(|addr| {
                                    all_clients
                                        .iter()
                                        .find(|w| w.address == addr && w.workspace_id == ws_id)
                                });
                                let monitor_geom = crate::hyprland::select_monitor_geom(
                                    &monitors,
                                    target_game,
                                    ws_id,
                                );
                                let placement = crate::hyprland::OverlayPlacement {
                                    overlay_addr: &win.address,
                                    ws_id,
                                    ws_name: &ws_name,
                                    monitor_geom,
                                };
                                let mut st = hypr_state.lock().unwrap_or_else(|e| e.into_inner());
                                if st.placement_generation != generation {
                                    return;
                                }
                                match crate::hyprland::place_overlay_on_workspace(&placement) {
                                    Ok(()) => {
                                        st.overlay_addr = Some(win.address.clone());
                                    }
                                    Err(err) => {
                                        tracing::warn!("Hyprland overlay placement failed: {err}");
                                    }
                                }
                                break;
                            }
                            if attempt < 15 {
                                std::thread::sleep(std::time::Duration::from_millis(25));
                            }
                        }
                    });
                }
            }
            let t = app.prefs.theme.clone();
            let mut actions = std::mem::take(&mut app.overlay.pending);
            let now = ui.ctx().input(|i| i.time);
            if content(app, ui, &t, &mut actions, active, None, now) {
                app.overlay.close();
            }
            app.overlay.pending = actions;
            #[cfg(windows)]
            if first_frame && (!was_open || app.overlay.open) {
                // eframe applies visibility after presenting this first frame.
                ui.ctx().send_viewport_cmd(egui::ViewportCommand::Visible(true));
            }
            if opened_now && app.overlay.open {
                #[cfg(target_os = "linux")]
                if !crate::hyprland::is_available() {
                    ui.ctx().send_viewport_cmd(egui::ViewportCommand::Fullscreen(true));
                    ui.ctx().send_viewport_cmd(egui::ViewportCommand::Focus);
                }
                #[cfg(not(target_os = "linux"))]
                ui.ctx().send_viewport_cmd(egui::ViewportCommand::Focus);
                app.overlay.focused = true;
            }
            // Window commands (and closing) are the main window's job.
            if (was_open && !app.overlay.open) || !app.overlay.pending.is_empty() || !app.overlay.open {
                repaint_fallback(ui.ctx());
                ui.ctx().request_repaint_of(egui::ViewportId::ROOT);
            }
            if app.overlay.open {
                ui.ctx().request_repaint_after(std::time::Duration::from_millis(250));
            }
        });
        #[cfg(windows)]
        if app.overlay.passthrough.is_none() {
            ctx.send_viewport_cmd_to(viewport, egui::ViewportCommand::RequestPaintWhileHidden);
        }
        return;
    }
    let opened_now = active && !app.overlay.focused;
    ctx.show_viewport_immediate(viewport, builder, |ui, _class| {
        // Pinned windows over the game let clicks through; the open overlay takes them.
        if app.overlay.passthrough != Some(!active) {
            ui.ctx().send_viewport_cmd(egui::ViewportCommand::MousePassthrough(!active));
            app.overlay.passthrough = Some(!active);
        }
        if content(app, ui, &t, actions, active, None, main_now) {
            app.overlay.close();
        }
        // As in the deferred viewport, never enqueue Focus after a same-pass
        // close has already handed focus back to the game.
        if opened_now && app.overlay.open {
            ui.ctx().send_viewport_cmd(egui::ViewportCommand::Focus);
            app.overlay.focused = true;
        }
    });
}

/// The overlay itself: the dimmed game, the top bar and the windows. Shared
/// by the window overlay and the in-game one. Returns true to close.
fn release_overlay_focus(ctx: &egui::Context, renderer: bool) {
    // stop_text_input targets this viewport. Popup::close_all, however,
    // clears ALL viewports and is safe only in the renderer's own Context.
    if renderer {
        egui::Popup::close_all(ctx);
    }
    ctx.memory_mut(|m| m.stop_text_input());
}

fn take_overlay_back(ctx: &egui::Context, nested: bool) -> bool {
    ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, Key::Escape)) && !nested
}

fn discard_passive_keys(events: &mut Vec<egui::Event>, accepting: bool) {
    use egui::Event;
    // A focus loss and regain can share one pass. Keep releases, but
    // accept commands only after the last loss has been followed by focus.
    let mut lost = events.iter().filter(|e| matches!(e, Event::WindowFocused(false))).count();
    let mut ready = accepting && lost == 0;
    events.retain(|e| {
        match e {
            Event::WindowFocused(false) => lost -= 1,
            Event::WindowFocused(true) => ready = accepting && lost == 0,
            Event::Key { pressed: true, .. } | Event::Text(_) | Event::Paste(_)
            | Event::Ime(_) | Event::Copy | Event::Cut => return ready,
            _ => {}
        }
        true
    });
}

// Map back events already delivered to this viewport. Never treat the
// printable B key as a controller action (chat and link editors use it).
fn prepare_overlay_return(events: &mut Vec<egui::Event>, local_shift_tab: bool, close: bool) -> bool {
    let mut back = false;
    let mut toggle = false;
    events.retain_mut(|event| {
        let egui::Event::Key { key, pressed: true, repeat, modifiers, .. } = event else { return true };
        match *key {
            Key::Tab if modifiers.shift_only() => {
                // The registered hotkey or renderer owns this same edge.
                toggle |= !*repeat;
                false
            }
            Key::Escape | Key::BrowserBack if modifiers.is_none() => {
                if *repeat || back {
                    return false;
                }
                back = true;
                *key = Key::Escape;
                true
            }
            _ => true,
        }
    });
    // Both chat and the link editor accept lost_focus + Enter. A cancellation
    // in the same input batch must not submit the draft in either order.
    if toggle || close {
        // A mapped shortcut can produce both back and toggle in one batch.
        // Only the explicit overlay close may act, not a nested dialog too.
        events.retain(|event| !matches!(event, egui::Event::Key { key: Key::Escape, pressed: true, .. }));
    }
    if back || toggle || close {
        events.retain(|event| !matches!(event,
            egui::Event::Key { key: Key::Enter, pressed: true, .. }
            | egui::Event::Key { key: Key::Tab, pressed: true, modifiers: egui::Modifiers { ctrl: true, .. }, .. }
        ));
    }
    close || (toggle && local_shift_tab)
}

/// Build a `SteamGameMode` `SpPalette`-derived `Theme` for floating overlay
/// chrome (`top_strip`, `fallback_banner`, and the 10 `ov_window` panels) while
/// keeping `AuroraDefault` (`steam_skin == false`) 100% untouched.
fn steam_overlay_theme(base: &Theme) -> Theme {
    use crate::bigpicture::steam_skin::SpPalette;
    Theme {
        name: "SteamGameMode".into(),
        dark: true,
        bg: SpPalette::GREYNEUTRAL_3,
        chrome: SpPalette::GREYNEUTRAL_2,
        surface: SpPalette::GREYNEUTRAL_6,
        surface_hover: SpPalette::GREYNEUTRAL_7,
        raised: SpPalette::GREYNEUTRAL_6,
        border: SpPalette::GREYNEUTRAL_8,
        text: SpPalette::HIGH_EMPHASIS,
        text_dim: SpPalette::GREYNEUTRAL_11,
        text_faint: SpPalette::GREYNEUTRAL_10,
        accent: SpPalette::BLUE_8,
        accent_2: SpPalette::BLUE_9,
        on_accent: SpPalette::FOCUS_INK,
        play: SpPalette::PLAY_GREEN,
        online: SpPalette::FRIEND_ONLINE,
        in_game: SpPalette::FRIEND_IN_GAME,
        away: SpPalette::AMBER,
        danger: SpPalette::DANGER,
        discount: SpPalette::STORE_GREEN,
        radius: 4,
        weight_preset: base.weight_preset,
        widget_style: base.widget_style,
        native_metrics: base.native_metrics.clone(),
        font_scale: base.font_scale,
    }
}

/// Back wins over any other edge in a batch; selecting Stop and accepting it
/// take separate edges. Repeats and text must not escape into the drawer.
fn take_confirm_stop_key(events: &mut Vec<egui::Event>) -> Option<ConfirmStopInput> {
    let mut back = false;
    let mut selection = None;
    let mut accept = false;
    events.retain(|event| {
        if let egui::Event::Key { key, pressed, repeat, modifiers, .. } = event {
            if *pressed && !*repeat && modifiers.is_none() {
                match key {
                    Key::Escape | Key::BrowserBack => back = true,
                    Key::ArrowLeft | Key::ArrowUp => selection = Some(ConfirmStopChoice::Cancel),
                    Key::ArrowRight | Key::ArrowDown => selection = Some(ConfirmStopChoice::Stop),
                    Key::Enter | Key::Space => accept = true,
                    _ => {}
                }
            }
            false
        } else {
            !matches!(event, egui::Event::Text(_) | egui::Event::Paste(_) | egui::Event::Ime(_)
                | egui::Event::Copy | egui::Event::Cut)
        }
    });
    if back { Some(ConfirmStopInput::Back) }
    else if let Some(choice) = selection { Some(ConfirmStopInput::Select(choice)) }
    else { accept.then_some(ConfirmStopInput::Accept) }
}

/// Only native ordinary Exit uses this complete, visible disclosure.
/// The other platform's original confirm component remains unchanged.
fn draw_native_exit_confirmation(ctx: &egui::Context, theme: &Theme,
    focus: ConfirmStopChoice, move_focus: bool, force: bool, status: &'static str) -> (Option<ConfirmStopChoice>, bool) {
    let viewport = ctx.content_rect();
    let outer = (viewport.width() * 0.90).clamp(1.0, 480.0);
    let pad = (outer * 0.055).min(20.0).round() as i8;
    let width = (outer - 2.0 * (f32::from(pad) + 1.0)).max(1.0);
    let height = (viewport.height() * 0.14).clamp(24.0, 48.0);
    egui::Modal::new(egui::Id::unique("ingame-confirm-native-exit"))
        .backdrop_color(Color32::from_black_alpha(155))
        .frame(egui::Frame::new().fill(theme.surface)
            .stroke(Stroke::new(1.0, theme.border)).corner_radius(theme.corner_small())
            .inner_margin(egui::Margin::same(pad)))
        .show(ctx, |ui| {
            ui.set_width(width);
            let title = ui.add(egui::Label::new(w::text_bold(
                if force { t!("Force quit current game") } else { t!("Stop this game?") }, 21.0, theme.text)).wrap());
            ui.add_space(6.0);
            let body = ui.add(egui::Label::new(w::text(t!("Unsaved game progress may be lost."), 15.0, theme.text_dim)).wrap());
            // Current actor observation, not a guessed save/child-process phase.
            let progress = ui.add(egui::Label::new(w::text(status, 15.0, theme.text_dim)).wrap());
            ui.add_space(12.0);
            let gap = width.min(64.0) * 0.125;
            let (cancel, stop) = ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = gap;
                let size = vec2(((width - gap) * 0.5).max(1.0), height);
                let mut button = |choice, label, ink| {
                    let outline = if choice == focus { Stroke::new(2.0, theme.accent) }
                        else { Stroke::new(1.0, theme.border) };
                    let response = ui.add_sized(size, egui::Button::new(w::text_semibold(label, 15.0, ink))
                        .truncate().fill(theme.raised).stroke(outline).corner_radius(theme.corner_small()));
                    if move_focus && choice == focus { response.request_focus(); }
                    response
                };
                (button(ConfirmStopChoice::Cancel, t!("Cancel"), theme.text),
                 button(ConfirmStopChoice::Stop, if force { t!("Force quit current game") } else { t!("Stop game") }, theme.danger))
            }).inner;
            let shown = [title.rect, body.rect, progress.rect, cancel.rect, stop.rect].into_iter().all(|rect|
                rect.is_positive() && viewport.contains_rect(rect) && ui.clip_rect().contains_rect(rect));
            let choice = if cancel.clicked_by(egui::PointerButton::Primary) { Some(ConfirmStopChoice::Cancel) }
                else if stop.clicked_by(egui::PointerButton::Primary) { Some(ConfirmStopChoice::Stop) }
                else { None };
            (choice, shown && ui.is_visible() && ui.is_enabled())
        }).inner
}

// The informational Back route never carries exit authority. A real B
// may always leave it; A/click first needs one neutral, completely visible
// primary frame. Losing presentation revokes only this input observation.
fn exit_readback_back_ready(
    presented: &mut Option<u64>, frame: u64, opened: u64,
    primary: bool, settled: bool, shown: bool, neutral: bool,
) -> bool {
    let ready = primary && settled && shown && presented.is_some_and(|prior| frame > prior);
    if !shown || !settled { *presented = None; }
    else if primary && frame > opened && neutral && presented.is_none() {
        *presented = Some(frame);
    }
    ready
}

fn confirm_stop_frame(
    app: &mut SteamApp, ctx: &egui::Context, theme: &Theme, exit: bool,
) -> bool {
    let frame = ctx.cumulative_frame_nr();
    let stamp = OverlayStopStamp::current(&app.state, app.qam_identity_epochs());
    let (mut key, neutral) = ctx.input_mut(|input| {
        let neutral = !input.pointer.any_down() && !input.pointer.any_pressed()
            && !input.pointer.any_released() && !input.key_down(Key::Enter) && !input.key_down(Key::Space)
            && !input.key_released(Key::Enter) && !input.key_released(Key::Space);
        (take_confirm_stop_key(&mut input.events), neutral)
    });
    if app.exiting || !crate::bigpicture::handoff::focused(ctx)
        || !app.overlay.stop_review_current(stamp, &app.state)
    {
        if let Some(command) = app.overlay.confirm_stop.take().and_then(|prompt| prompt.route.cancel_command()) {
            app.client.send(command);
        }
        mark_confirm_stop_dismissed(ctx, frame);
        ctx.request_repaint();
        return false;
    }
    let Some(prompt) = app.overlay.confirm_stop.as_mut() else { return false };
    if prompt.route.information().is_some() {
        let explanation = GameStopReview::status_text_in(ctx, &app.state, prompt.game.0,
            Some(prompt.route), (stamp.login, stamp.instance), false);
        let primary = ctx.current_pass_index() == 0 && !ctx.will_discard();
        let first = prompt.first_frame.is_none();
        let opened = *prompt.first_frame.get_or_insert(frame);
        // The A/pointer release that opened or confirmed the old review
        // must not immediately dismiss the now-authority-free readback.
        let (clicked, shown) = egui::Modal::new(egui::Id::unique("ingame-exit-status"))
            .backdrop_color(Color32::from_black_alpha(155))
            .frame(egui::Frame::new().fill(theme.surface).stroke(Stroke::new(1.0, theme.border))
                .corner_radius(theme.corner_small()).inner_margin(egui::Margin::same(20)))
            .show(ctx, |ui| {
                ui.set_max_width((ctx.content_rect().width() * 0.8).min(440.0));
                let title = ui.label(w::text_bold(t!("Exit game"), 21.0, theme.text));
                let detail = ui.add(egui::Label::new(egui::RichText::new(explanation).color(theme.text_dim)).wrap());
                ui.add_space(8.0);
                let response = ui.button(t!("Back"));
                if first { response.request_focus(); }
                let shown = [title.rect, detail.rect, response.rect].into_iter().all(|rect|
                    rect.is_positive() && ctx.content_rect().contains_rect(rect) && ui.clip_rect().contains_rect(rect));
                (response.clicked_by(egui::PointerButton::Primary), shown && ui.is_visible() && ui.is_enabled())
            }).inner;
        let ready = exit_readback_back_ready(&mut prompt.presented, frame, opened, primary,
            !ctx.will_discard(), shown, neutral && key.is_none() && !clicked);
        if exit || matches!(key, Some(ConfirmStopInput::Back))
            || (ready && (clicked || matches!(key, Some(ConfirmStopInput::Accept)))) {
            // The same original Exit row owns the return focus; this is
            // only Back, never another stop attempt.
            dismiss_exit_readback(&mut app.overlay, ctx, stamp, &app.state, frame);
        }
        ctx.request_repaint();
        return false;
    }
    let first = prompt.first_frame.is_none();
    let opened = *prompt.first_frame.get_or_insert(frame);
    let primary_pass = ctx.current_pass_index() == 0 && !ctx.will_discard();
    let ready = primary_pass && prompt.presented.is_some_and(|shown| frame > shown);
    if exit { key = Some(ConfirmStopInput::Back); }
    let can_present = primary_pass && frame > opened && neutral && key.is_none();
    let key = key.filter(|action| ready || *action == ConfirmStopInput::Back);
    let focus = match key {
        Some(ConfirmStopInput::Select(choice)) => choice,
        _ => prompt.focus,
    };
    let move_focus = first || matches!(key, Some(ConfirmStopInput::Select(_)));
    let native = GameStopReview::native_ticket_required(&app.state, prompt.game.0);
    let (click, complete) = if native {
        let status = GameStopReview::status_text_in(ctx, &app.state, prompt.game.0,
            Some(prompt.route), (stamp.login, stamp.instance), false);
        draw_native_exit_confirmation(ctx, theme, focus, move_focus, prompt.route.force_review(), status)
    } else {
        (crate::bigpicture::steam_skin_overlay::draw_confirm_stop(ctx, theme, focus, move_focus), true)
    };
    let stable = !ctx.will_discard();
    if native && (!complete || !stable) {
        prompt.presented = None;
    } else if can_present && click.is_none() && prompt.presented.is_none() {
        prompt.presented = Some(frame);
    }
    // Ignore the edge that opened the prompt even across a second layout pass.
    // Cancel is always the priority, including a simultaneous pointer/keyboard edge.
    let input = match key {
        Some(ConfirmStopInput::Back) => key,
        _ if !stable => None,
        _ if native && click == Some(ConfirmStopChoice::Cancel) =>
            Some(ConfirmStopInput::Click(ConfirmStopChoice::Cancel)),
        _ if !complete => None,
        Some(ConfirmStopInput::Select(_)) => key,
        _ => click.filter(|_| ready).map(ConfirmStopInput::Click).or(key),
    };
    if !ready || input.is_some() { ctx.request_repaint(); }
    if let Some(input) = input {
        let command = app.overlay.handle_confirm_stop(input, stamp, &app.state);
        if app.overlay.confirm_stop.is_none() {
            mark_confirm_stop_dismissed(ctx, frame);
        }
        if let Some(command) = command {
            let native = matches!(&command, Command::StopGameReviewed { .. } | Command::ForceExitReviewed { .. }
                | Command::CancelForceExitReview { .. });
            app.client.send(command);
            // A native game stays visible until the actual GameStopped event.
            return !native;
        }
    }
    if ctx.embed_viewports() { software_cursor(ctx); }
    false
}

fn confirm_stop_dismiss_id(ctx: &egui::Context) -> egui::Id {
    egui::Id::unique(("overlay-confirm-stop-dismiss", ctx.viewport_id()))
}

fn mark_confirm_stop_dismissed(ctx: &egui::Context, frame: u64) {
    // viewport_id reads Context. Snapshot it before taking the data lock.
    let id = confirm_stop_dismiss_id(ctx);
    ctx.data_mut(|data| data.insert_temp(id, frame));
}

fn confirm_stop_dismissed_in_frame(ctx: &egui::Context, frame: u64) -> bool {
    let id = confirm_stop_dismiss_id(ctx);
    ctx.data(|data| data.get_temp::<u64>(id) == Some(frame))
}

fn dismiss_exit_readback(
    overlay: &mut Overlay, ctx: &egui::Context, stamp: OverlayStopStamp,
    state: &client::State, frame: u64,
) {
    let _ = overlay.handle_confirm_stop(ConfirmStopInput::Back, stamp, state);
    mark_confirm_stop_dismissed(ctx, frame);
}

fn content(
    app: &mut SteamApp,
    ui: &mut Ui,
    t: &Theme,
    actions: &mut Vec<Action>,
    active: bool,
    capture: Option<AppId>,
    main_now: f64,
) -> bool {
    let first_action = actions.len();
    let ctx = ui.ctx().clone();
    crate::builtin::chat_render::sync_inline_policy(&ctx, app.prefs.chat_inline_policy());
    // Popups may observe Escape without consuming it. Remember their state
    // before drawing, as the menu may already be gone by the end of the pass.
    let popup = active && egui::Popup::is_any_open(&ctx);
    let nested = popup || ctx.memory(|m| m.top_modal_layer().is_some()) || app.overlay.group_ui.modal.is_some();
    let dedicated = capture.is_some() || ctx.viewport_id() == overlay_viewport();
    if dedicated {
        ctx.input_mut(|i| discard_passive_keys(&mut i.events, active && i.focused));
    }
    let exit = active && ctx.input_mut(|input| {
        let close = input.viewport().close_requested();
        prepare_overlay_return(&mut input.events, capture.is_none() && !app.overlay.registered, close)
    });
    // Dim the game, like Steam does (nothing but pinned windows when closed).
    let steam_skin = is_steam_skin(app, &ctx);
    sync_overlay_active_skin_ctx(&ctx, steam_skin);
    let steam_theme = steam_skin.then(|| steam_overlay_theme(t));
    let chrome_t: &Theme = steam_theme.as_ref().unwrap_or(t);
    let confirming = active && app.overlay.confirm_stop.is_some();
    let frame = ctx.cumulative_frame_nr();
    let guide_frame = egui::Id::unique(("overlay-guide-owned-frame", ctx.viewport_id()));
    let guide_before = active && steam_skin && app.overlay.show_chord_sheet;
    if !confirming && !exit && ctx.current_pass_index() == 0
        && handle_chord_sheet_keys(&ctx, &mut app.overlay.show_chord_sheet, steam_skin, active, nested)
    {
        ctx.data_mut(|d| d.insert_temp(guide_frame, frame));
        ctx.request_repaint();
    }
    let guide_key_owned = guide_before || (active && steam_skin && app.overlay.show_chord_sheet)
        || ctx.data(|d| d.get_temp::<u64>(guide_frame) == Some(frame));
    if guide_key_owned && !nested && !confirming {
        ctx.input_mut(|i| discard_guide_action_keys(&mut i.events));
    }
    if active && confirm_stop_dismissed_in_frame(&ctx, frame) {
        return false;
    }
    let mut drawer_resume = false;
    let mut hud_menu_bounds = [None; 2];
    let fill = if active {
        if steam_skin {
            let scrim = crate::bigpicture::steam_skin_overlay::COLOR_SCRIM_BASE;
            Color32::from_rgba_unmultiplied(scrim.r(), scrim.g(), scrim.b(), 175)
        } else {
            Color32::from_black_alpha(150)
        }
    } else {
        Color32::TRANSPARENT
    };
    egui::CentralPanel::default().frame(egui::Frame::new().fill(fill)).show(ui, |ui| {
        if active {
            if !confirming {
                let before = app.overlay.show_chord_sheet;
                hud_menu_bounds[0] = Some(top_strip(app, ui, chrome_t, steam_skin));
                if before != app.overlay.show_chord_sheet {
                    ctx.data_mut(|d| d.insert_temp(guide_frame, frame));
                }
            }
            let guide_noninteractive = guide_key_owned || app.overlay.show_chord_sheet
                || ctx.data(|d| d.get_temp::<u64>(guide_frame) == Some(frame));
            if !confirming && let Some(notice) = session_isolation::fallback_banner_notice(app.overlay.game.map(|(id, _)| id), capture.is_some()) {
                fallback_banner(app, ui, chrome_t, notice);
            }
            if steam_skin
                && let Some((app_id, since)) = app.overlay.game
            {
                use crate::bigpicture::steam_skin_overlay::{
                    self, InGameOverlaySpec, OverlayFocusTarget,
                };
                let mut activate_target: Option<OverlayFocusTarget> = None;
                if !confirming && !nested && !guide_noninteractive && !ctx.text_edit_focused() {
                    let (up, down, accept) = ui.input_mut(|i| {
                        let up = i.consume_key(egui::Modifiers::NONE, Key::ArrowUp);
                        let down = i.consume_key(egui::Modifiers::NONE, Key::ArrowDown);
                        let mut accept = false;
                        i.events.retain(|event| {
                            if let egui::Event::Key { key: Key::Enter | Key::Space, pressed: true, repeat, modifiers, .. } = event
                                && modifiers.is_none() {
                                accept |= !*repeat;
                                return false;
                            }
                            true
                        });
                        (up, down, accept)
                    });
                    if up {
                        app.overlay.steam_drawer_focus = app.overlay.steam_drawer_focus.step(-1);
                    }
                    if down {
                        app.overlay.steam_drawer_focus = app.overlay.steam_drawer_focus.step(1);
                    }
                    if accept {
                        activate_target = Some(app.overlay.steam_drawer_focus);
                    }
                }
                let full = ui.max_rect();
                let drawer_vp = Rect::from_min_max(
                    pos2(full.left(), (full.top() + STRIP).min(full.bottom())),
                    full.max,
                );
                let title = app
                    .state
                    .app_name(app_id)
                    .map(str::to_owned)
                    .unwrap_or_else(|| t!("App {id}", id = app_id));
                let mut spec = InGameOverlaySpec::new(title, session_text(since));
                spec.focused = app.overlay.steam_drawer_focus;
                let hover_pos = ui.input(|i| i.pointer.hover_pos()).filter(|_| !confirming && !guide_noninteractive);
                let clicked = !confirming && !guide_noninteractive && ui.input(|i| i.pointer.primary_clicked());
                let pre_layout = steam_skin_overlay::compute_ingame_overlay_layout(drawer_vp, &spec);
                if let Some(pos) = hover_pos {
                    if pre_layout.resume_rect.contains(pos) {
                        spec.hovered = Some(OverlayFocusTarget::ResumeGame);
                    } else if let Some((item, _)) =
                        pre_layout.item_rects.iter().find(|(_, r)| r.contains(pos))
                    {
                        spec.hovered = Some(OverlayFocusTarget::MenuItem(*item));
                    }
                }
                let layout = steam_skin_overlay::paint_ingame_overlay_drawer(
                    ui.painter(),
                    drawer_vp,
                    &spec,
                );
                // Protect exactly the controls drawn on this pass, not the
                // full-screen transparent scrim or a previous menu frame.
                hud_menu_bounds[1] = Some(layout.panel_rect
                    .intersect(drawer_vp).intersect(ui.painter().clip_rect()));
                if clicked && let Some(pos) = hover_pos {
                    if layout.resume_rect.contains(pos) {
                        activate_target = Some(OverlayFocusTarget::ResumeGame);
                    } else if let Some((item, _)) =
                        layout.item_rects.iter().find(|(_, r)| r.contains(pos))
                    {
                        activate_target = Some(OverlayFocusTarget::MenuItem(*item));
                    }
                }
                if let Some(target) = activate_target {
                    app.overlay.steam_drawer_focus = target;
                    match target {
                        OverlayFocusTarget::ResumeGame => {
                            drawer_resume = true;
                        }
                        OverlayFocusTarget::MenuItem(steam_skin_overlay::OverlayMenuItem::ExitGame) => {
                            if !exit && !nested && !app.exiting && !app.demo && ui.is_enabled()
                                && crate::bigpicture::handoff::focused(&ctx)
                                && ctx.current_pass_index() == 0 && !ctx.will_discard()
                            {
                                if let Some(route) = GameStopReview::capture_with_info(&app.state, app_id) {
                                    let stamp = OverlayStopStamp::current(&app.state, app.qam_identity_epochs());
                                    app.overlay.open_stop_review(app_id, stamp, route);
                                } else {
                                    actions.push(Action::Toast(t!("Unavailable").into()));
                                }
                            }
                        }
                        OverlayFocusTarget::MenuItem(item) => {
                            app.overlay.open_ingame_panel(item, app_id);
                        }
                    }
                }
            }
        }
    });
    if active && app.overlay.confirm_stop.is_some() {
        // The passive drawer stays visible. No tools, chords or overlay-back handler see this frame.
        return confirm_stop_frame(app, &ctx, chrome_t, exit);
    }
    let in_game_renderer = capture.is_some();
    let hook_perf = fps_hud(app, &ctx, chrome_t, capture, hud_menu_bounds);
    let popups = app.refresh_popups();
    sync_hud_quiet(app, main_now);
    app.overlay.set_achievement_private(app.prefs.hide_chat_previews);
    let notifications_enabled = popups.achievements && app.overlay.enabled && app.prefs.overlay_enabled;
    let native_hook = in_game_renderer && requires_native_achievement_visibility();
    let native_ready = if native_hook {
        let now = Instant::now();
        let renderer = capture.filter(|_| notifications_enabled);
        let observation = native_hook_achievement_observation(app, renderer, now);
        app.overlay.achievement_notifications.native_hook_ready(observation, now)
    } else {
        true
    };
    let award_visible = notifications_enabled && native_ready && app.overlay.achievement_notifications.visible();
    let hud_toasts = app.overlay.hud_quiet.allowed(&app.toasts);
    if award_visible || !hud_toasts.is_empty() {
        let corner = popups.corner;
        let reduced_motion = steam_skin && crate::bigpicture::steam_skin_overlay::toast_reduced_motion(
            &mut app.bigpicture, &app.prefs,
        );
        let mut placement = ToastPlacement::from_policy(ctx.content_rect(), corner, app.overlay.open);
        placement.hook_perf = hook_perf;
        let feedback_only = app.overlay.game.is_some() && suppress_passive_in_drm();
        // ROOT admission is not a grant to paint on a replaced renderer.
        let now = Instant::now();
        let observation = (award_visible && native_hook)
            .then(|| native_hook_achievement_observation(app, capture, now));
        paint_game_notice_stack(
            &mut app.overlay.achievement_notifications, award_visible, observation,
            hud_toasts, app.prefs.hide_chat_previews, steam_skin, &ctx, chrome_t,
            main_now, now, in_game_renderer, app.overlay.game.is_some(), placement, reduced_motion, feedback_only,
        );
    }
    overview_window(app, &ctx, chrome_t);
    achievements_window(app, &ctx, chrome_t);
    friends_window(app, &ctx, chrome_t, actions);
    chat_window(app, &ctx, chrome_t, actions);
    notes_window(app, &ctx, chrome_t);
    timer_window(app, &ctx, chrome_t);
    let guide_owned = guide_key_owned || (active && steam_skin && app.overlay.show_chord_sheet)
        || ctx.data(|d| d.get_temp::<u64>(guide_frame) == Some(frame));
    let capture_input = active && app.overlay.open && ctx.current_pass_index() == 0
        && !nested && !exit && !drawer_resume && !guide_owned;
    screenshots_window(app, &ctx, chrome_t, capture, capture_input);
    controller_window(app, &ctx, chrome_t, actions);
    community_window(app, &ctx, chrome_t, actions);
    steam_pages_window(app, &ctx, chrome_t, actions);
    game_recording_toolbar(app, &ctx, chrome_t, active, steam_skin, capture, capture_input);
    if popup && !egui::Popup::is_any_open(&ctx) {
        // The menu just closed on Escape without consuming the key. Do
        // not let the same edge also close a chat modal or image preview.
        ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, Key::Escape));
    }
    // A pinned chat may still be painted while the game owns input.
    // Keep its draft, but never draw an interactive dialog over the game.
    if active && app.overlay.open {
        crate::builtin::group_chat::modals(&ctx, chrome_t, &app.state, &app.client, &mut app.overlay.group_ui);
        crate::builtin::chat_render::show_lightbox(&ctx, chrome_t);
        if steam_skin && app.overlay.show_chord_sheet {
            let full = ctx.content_rect();
            egui::Area::new(egui::Id::unique("overlay-steam-chord-sheet"))
                .order(egui::Order::Foreground)
                .interactable(false)
                .fixed_pos(full.min)
                .default_size(full.size())
                .constrain(false)
                .show(&ctx, |ui| {
                    // An already open game-overlay viewport is not a ROOT
                    // admission witness. Do not borrow an earlier uncovered frame.
                    use crate::bigpicture::steam_skin_overlay::{self, GuideScreenshotHint};
                    let _ = steam_skin_overlay::paint_chord_sheet(
                        ui.painter(),
                        full,
                        1.0,
                        GuideScreenshotHint::Unavailable,
                    );
                });
        }
    }
    if active && ctx.embed_viewports() {
        software_cursor(&ctx);
    }
    if app.overlay.notes.dirty.is_some_and(|at| at.elapsed() >= std::time::Duration::from_secs(1)) {
        app.overlay.flush_notes();
    }
    let mut links = Vec::new();
    ctx.output_mut(|out| out.commands.retain(|command| {
        if let egui::OutputCommand::OpenUrl(url) = command
            && crate::links::is_aurora_link(&url.url)
        {
            links.push(url.url.clone());
            return false;
        }
        true
    }));
    if !links.is_empty() {
        app.overlay.pending_steam_links.extend(links);
        ctx.request_repaint_of(egui::ViewportId::ROOT);
    }
    let routed = actions.split_off(first_action);
    app.route_overlay_actions(routed, actions);
    // The clock and session time (faster cadence while toasts are visible so
    // fade/expiry clears promptly).
    if !app.overlay.hud_quiet.allowed(&app.toasts).is_empty() {
        ctx.request_repaint_after(std::time::Duration::from_millis(250));
    } else {
        ctx.request_repaint_after(std::time::Duration::from_secs(1));
    }
    // Chat previews and dialogs get the first opportunity to consume back.
    // A Guide dismissal does not also dismiss the underlying overlay.
    let back = active && take_overlay_back(&ctx, nested || guide_owned);
    let close = active && app.overlay.open && (exit || back || drawer_resume);
    if active && (close || !app.overlay.open) && dedicated {
        release_overlay_focus(&ctx, capture.is_some());
    }
    close
}

/// Local time as HH:MM.
fn clock() -> String {
    #[cfg(windows)]
    {
        let mut st = unsafe { std::mem::zeroed::<windows_sys::Win32::Foundation::SYSTEMTIME>() };
        unsafe { windows_sys::Win32::System::SystemInformation::GetLocalTime(&mut st) };
        format!("{:02}:{:02}", st.wHour, st.wMinute)
    }
    // Local time, not UTC.
    #[cfg(target_os = "linux")]
    {
        let now = unsafe { libc::time(std::ptr::null_mut()) };
        let mut tm = unsafe { std::mem::zeroed::<libc::tm>() };
        unsafe { libc::localtime_r(&now, &mut tm) };
        format!("{:02}:{:02}", tm.tm_hour, tm.tm_min)
    }
    #[cfg(not(any(windows, target_os = "linux")))]
    {
        let s = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0) % 86_400;
        format!("{:02}:{:02}", s / 3600, (s / 60) % 60)
    }
}

const STRIP: f32 = 76.0;


// Keep the exit control separate even on a narrow fallback viewport.
// A running game has ten tools, the preview has Friends and Steam pages.
fn strip_lanes(width: f32, game: bool) -> (f32, f32) {
    let count = if game { 10.0 } else { 2.0 };
    let side = ((width - 800.0) * 0.5).max(72.0).min(width * 0.25);
    let cell = ((width - 2.0 * side - 6.0 * (count - 1.0)) / count).floor().max(1.0);
    (side, cell)
}

fn handle_chord_sheet_keys(
    ctx: &egui::Context,
    show_chord_sheet: &mut bool,
    steam_skin: bool,
    active: bool,
    nested: bool,
) -> bool {
    if !steam_skin || !active {
        return false;
    }
    if nested || ctx.text_edit_focused() { return false; }
    ctx.input_mut(|i| apply_chord_sheet_events(&mut i.events, show_chord_sheet))
}

fn discard_guide_action_keys(events: &mut Vec<egui::Event>) {
    // Retain releases so no held key can stick in the renderer. A press
    // delivered to Guide is neither an underlying action nor a new press
    // upon return, including F12 and same-batch Confirm.
    events.retain(|event| !matches!(event,
        egui::Event::Key { pressed: true, .. } | egui::Event::Text(_) | egui::Event::Paste(_)));
}

#[cfg(test)]
#[test]
fn w52_overlay_guide_dismissal_never_replays_capture_or_confirm() {
    let press = |key, pressed| egui::Event::Key {
        key, physical_key: None, pressed, repeat: false, modifiers: egui::Modifiers::NONE,
    };
    let mut showing = false;
    let mut opening = vec![press(Key::F1, true), press(Key::Enter, true), press(Key::F12, true)];
    assert!(apply_chord_sheet_events(&mut opening, &mut showing) && showing);
    discard_guide_action_keys(&mut opening);
    assert!(opening.is_empty());
    let mut closing = vec![press(Key::Escape, true), press(Key::Space, true), press(Key::F12, true),
        press(Key::F12, false)];
    assert!(apply_chord_sheet_events(&mut closing, &mut showing) && !showing);
    discard_guide_action_keys(&mut closing);
    assert_eq!(closing, vec![press(Key::F12, false)]);
}

fn apply_chord_sheet_events(events: &mut Vec<egui::Event>, show_chord_sheet: &mut bool) -> bool {
        let before = *show_chord_sheet;
        let plain = |event: &egui::Event, want: Key| matches!(event,
            egui::Event::Key { key, pressed: true, repeat: false, modifiers, .. }
            if *key == want && *modifiers == egui::Modifiers::NONE);
        let escape = events.iter().any(|event| plain(event, Key::Escape));
        let toggle = events.iter().any(|event| plain(event, Key::F1));
        // A same-frame Back wins. A repeat never toggles, and a modified key
        // must remain available to the editor, another shortcut or game.
        if before && escape {
            *show_chord_sheet = false;
        } else if !escape && toggle {
            *show_chord_sheet = !before;
        }
        if before || toggle {
            events.retain(|event| !matches!(event, egui::Event::Key {
                key, pressed: true, modifiers, ..
            } if *modifiers == egui::Modifiers::NONE &&
                (*key == Key::F1 || (before && *key == Key::Escape))));
        }
    *show_chord_sheet != before
}

fn top_strip(app: &mut SteamApp, ui: &mut Ui, t: &Theme, steam_skin: bool) -> Rect {
    let full = ui.max_rect();
    let strip = Rect::from_min_size(full.min, vec2(full.width(), STRIP));
    let drawn = strip.intersect(ui.painter().clip_rect());
    ui.painter().rect_filled(strip, CornerRadius::ZERO, t.chrome);
    ui.painter().hline(strip.x_range(), strip.bottom() - 0.5, Stroke::new(1.0, t.border));
    let (side, cell) = strip_lanes(strip.width(), app.overlay.game.is_some());
    let inset = (side * 0.1).min(24.0);
    let mid = strip.shrink2(vec2(side, 0.0));
    let left = Rect::from_min_max(strip.min + vec2(inset, 0.0), pos2(mid.left() - 6.0, strip.bottom()));
    let mut c = ui.new_child(egui::UiBuilder::new().max_rect(left).layout(Layout::left_to_right(Align::Center)));
    c.set_clip_rect(c.clip_rect().intersect(left));
    // The game: its art opens the overview.
    match app.overlay.game {
        Some((id, since)) => {
            let (r, resp) = c.allocate_exact_size(vec2(left.width().clamp(1.0, 118.0), 55.0), Sense::click());
            let name = app.state.app_name(id).unwrap_or("").to_string();
            w::image_or_title(&c, t, r, &art::header(id), &name, CornerRadius::same(4));
            if resp.on_hover_text(t!("Game overview")).on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                let s = app.overlay.win_mut(Win::Overview);
                s.open = !s.open;
            }
            if left.width() >= 212.0 {
                c.add_space(14.0);
                c.vertical(|ui| {
                    ui.add_space(16.0);
                    ui.spacing_mut().item_spacing.y = 2.0;
                    ui.add(egui::Label::new(w::text_bold(&name, 18.0, t.text)).truncate()).on_hover_text(&name);
                    ui.add(egui::Label::new(w::text(format!("{}  {}", icons::CLOCK, session_text(since)), 12.5, t.text_dim)).truncate());
                });
            }
        }
        None => {
            w::logo(&mut c, t, 26.0);
            c.label(w::text_bold(t!("Overlay preview"), 18.0, t.text));
        }
    }
    // Window buttons in the middle, like Steam's toolbar.
    let game = app.overlay.game.map(|g| g.0);
    let mut m = ui.new_child(egui::UiBuilder::new().max_rect(mid).layout(Layout::left_to_right(Align::Center)));
    m.set_clip_rect(m.clip_rect().intersect(mid));
    m.spacing_mut().item_spacing.x = 6.0;
    let unread = app.state.total_unread();
    let mut toggle = |m: &mut Ui, win: Win, icon: &str, label: &str, badge: usize| {
        let on = app.overlay.win(win).open;
        if strip_button(m, t, icon, label, on, badge, cell).clicked() {
            let s = app.overlay.win_mut(win);
            s.open = !s.open;
            if win == Win::Notes {
                if on {
                    app.overlay.notes.retry = None;
                } else {
                    app.overlay.notes.request_retry();
                }
            }
        }
    };
    if game.is_some() {
        toggle(&mut m, Win::Overview, icons::CONTROLLER, t!("Overview"), 0);
        toggle(&mut m, Win::Achievements, icons::TROPHY, t!("Achievements"), 0);
    }
    toggle(&mut m, Win::Friends, icons::USERS, t!("Friends"), unread);
    if game.is_some() {
        toggle(&mut m, Win::Notes, icons::NOTE, t!("Notes"), 0);
        toggle(&mut m, Win::Timer, icons::CLOCK, t!("Timer & Clock"), 0);
    }
    if game.is_some() {
        toggle(&mut m, Win::Screenshots, icons::CAMERA, t!("Screenshots"), 0);
        toggle(&mut m, Win::Controller, icons::SLIDERS, t!("Controller"), 0);
    }
    if let Some(id) = game {
        use crate::builtin::hub::View;
        let now = if app.overlay.win(Win::Community).open { app.overlay.community.current().cloned() } else { None };
        let links = [
            (icons::BOOKS, t!("Guides"), View::Guides(id), matches!(now, Some(View::Guides(open)) if open == id)),
            (icons::CHATS, t!("Discussions"), View::Forum { app: id, forum: String::new() }, matches!(now, Some(View::Forum { .. } | View::Thread(_)))),
        ];
        for (icon, label, view, on) in links {
            if strip_button(&mut m, t, icon, label, on, 0, cell).clicked() {
                if on {
                    app.overlay.win_mut(Win::Community).open = false;
                } else {
                    open_community(app, view, true);
                }
            }
        }
    }
    let pages_open = app.overlay.win(Win::Pages).open;
    if strip_button(&mut m, t, icons::LINK, t!("Steam pages"), pages_open, 0, cell).clicked() {
        app.overlay.win_mut(Win::Pages).open = !pages_open;
        app.overlay.raise_pages = !pages_open;
    }
    // Clock and close on the right.
    let right = Rect::from_min_max(pos2(mid.right() + 6.0, strip.top()), strip.max - vec2(inset, 0.0));
    let mut r = ui.new_child(egui::UiBuilder::new().max_rect(right).layout(Layout::right_to_left(Align::Center)));
    r.set_clip_rect(r.clip_rect().intersect(right));
    if w::icon_button(&mut r, t, icons::X, t!("Close (Shift+Tab)"), false, 0).clicked() {
        app.overlay.close();
    }
    if steam_skin {
        r.add_space(6.0);
        if w::icon_button(
            &mut r,
            t,
            icons::QUESTION,
            t!("STEAM Shortcuts"),
            app.overlay.show_chord_sheet,
            0,
        )
        .clicked() && ui.ctx().current_pass_index() == 0
        {
            app.overlay.show_chord_sheet = !app.overlay.show_chord_sheet;
        }
    }
    let min_clock_w = if steam_skin { 172.0 } else { 128.0 };
    if right.width() < min_clock_w {
        return drawn;
    }
    r.add_space(10.0);
    r.vertical(|ui| {
        ui.with_layout(Layout::top_down(Align::Max), |ui| {
            ui.spacing_mut().item_spacing.y = 0.0;
            ui.add_space(14.0);
            ui.label(w::text_bold(clock(), 22.0, t.text));
            let hint = if app.overlay.game.is_some() { t!("Shift+Tab or Esc to return to the game") } else { t!("Esc to close") };
            ui.add(egui::Label::new(w::text(hint, 11.5, t.text_faint)).truncate()).on_hover_text(hint);
        });
    });
    drawn
}

fn fallback_banner(app: &mut SteamApp, ui: &mut Ui, t: &Theme, notice: &str) {
    let full = ui.max_rect();
    let banner = Rect::from_min_size(pos2(full.left(), full.top() + STRIP), vec2(full.width(), 36.0));
    ui.painter().rect_filled(banner, CornerRadius::ZERO, w::mix(t.chrome, t.away.gamma_multiply(0.18), 0.35));
    ui.painter().hline(banner.x_range(), banner.bottom() - 0.5, Stroke::new(1.0, t.border));
    let inner = banner.shrink2(vec2(16.0, 0.0));
    let mut c = ui.new_child(egui::UiBuilder::new().max_rect(inner).layout(Layout::right_to_left(Align::Center)));
    c.set_clip_rect(c.clip_rect().intersect(inner));
    if w::button(&mut c, t, Some(icons::PLAY), t!("Return to game"), w::Kind::Secondary, w::Size::Sm).clicked() {
        app.overlay.close();
    }
    c.add_space(12.0);
    c.with_layout(Layout::left_to_right(Align::Center), |ui| {
        ui.label(w::text(icons::WARNING, 15.0, t.away));
        ui.add(egui::Label::new(w::text(notice, 12.5, t.text)).truncate()).on_hover_text(notice);
    });
}

fn strip_button(ui: &mut Ui, t: &Theme, icon: &str, label: &str, on: bool, badge: usize, cell: f32) -> egui::Response {
    let mut job = egui::text::LayoutJob::simple_singleline(label.to_string(), w::font_medium(11.5), t.text);
    job.wrap.max_width = (cell - 8.0).max(1.0);
    job.wrap.max_rows = 1;
    job.wrap.break_anywhere = true;
    let galley = ui.painter().layout_job(job);
    let width = (galley.size().x.max(44.0) + 20.0).min(cell);
    let (rect, resp) = ui.allocate_exact_size(vec2(width, 58.0), Sense::click());
    let hover = ui.ctx().animate_bool_with_time(resp.id, resp.hovered(), 0.1);
    let p = ui.painter();
    if on || hover > 0.0 {
        p.rect_filled(rect, t.corner_small(), if on { w::active_fill(t) } else { t.surface_hover.gamma_multiply(hover) });
    }
    let color = if on { t.accent } else { w::mix(t.text_dim, t.text, hover) };
    p.text(pos2(rect.center().x, rect.top() + 21.0), Align2::CENTER_CENTER, icon, w::font(20.0), color);
    p.galley(pos2(rect.center().x - galley.size().x / 2.0, rect.top() + 36.0), galley, color);
    if badge > 0 {
        let c = pos2(rect.center().x + 13.0, rect.top() + 11.0);
        p.circle_filled(c, 8.0, t.danger);
        p.text(c, Align2::CENTER_CENTER, badge.min(99).to_string(), w::font_bold(10.0), Color32::WHITE);
    }
    resp.on_hover_text(label).on_hover_cursor(egui::CursorIcon::PointingHand)
}


fn steam_pages_window(app: &mut SteamApp, ctx: &egui::Context, t: &Theme, actions: &mut Vec<Action>) {
    let screen = ctx.content_rect();
    let pos = pos2(screen.left() + 120.0, STRIP + 24.0);
    let size = vec2((screen.width() - 240.0).clamp(360.0, 1060.0), (screen.height() - STRIP - 60.0).clamp(300.0, 780.0));
    ov_window(app, ctx, t, Win::Pages, t!("Steam pages"), pos, size, |app, ui| {
        if std::mem::take(&mut app.overlay.raise_pages) {
            ctx.move_to_top(ui.layer_id());
        }
        let specs = app.registry.pages();
        steam_pages_tabs(app, ui, t, actions, &specs);
        if app.overlay.tab.is_none() {
            if let Some(id) = overlay_page_picker(ui, t, &specs) {
                // Navigate on the next pass; the opening click belongs only to the picker.
                app.overlay.show_page(id, None);
                ui.ctx().request_repaint();
            }
        } else {
            aurora_page(app, ui, t, actions);
        }
    });
}

fn page_choices(specs: &[extensions::PageSpec]) -> impl Iterator<Item = &extensions::PageSpec> {
    specs.iter().filter(|page| {
        page.placement != extensions::Placement::Hidden && !page.id.is_empty() && !page.title.trim().is_empty()
    })
}

fn overlay_page_picker(ui: &mut Ui, t: &Theme, specs: &[extensions::PageSpec]) -> Option<String> {
    let steam_skin = is_steam_skin_ctx(ui.ctx());
    let mut picked = None;
    ui.add_space(10.0);
    let heading_col = if steam_skin {
        crate::bigpicture::steam_skin_overlay::COLOR_TEXT_PRIMARY
    } else {
        t.text
    };
    ui.label(w::text_semibold(t!("Open a tab"), 16.0, heading_col));
    ui.add_space(6.0);
    let choices: Vec<_> = page_choices(specs).collect();
    if choices.is_empty() {
        ui.label(t!("This page isn't available."));
        return None;
    }
    egui::ScrollArea::vertical().id_salt("overlay-page-picker").show(ui, |ui| {
        let width = ui.available_width().max(1.0);
        let cols = (width / 180.0).floor().clamp(1.0, 4.0);
        let cell = ((width - ui.spacing().item_spacing.x * (cols - 1.0)) / cols).floor().max(1.0);
        for row in choices.chunks(cols as usize) {
            ui.horizontal(|ui| {
                for page in row {
                    let title = i18n::tr_dyn(&page.title);
                    let label = if page.icon.is_empty() { title.clone() } else { format!("{}  {title}", page.icon) };
                    let button = if steam_skin {
                        use crate::bigpicture::steam_skin_overlay as sso;
                        egui::Button::new(w::text_medium(label, 15.0, sso::COLOR_TEXT_PRIMARY))
                            .fill(sso::COLOR_PANEL_BG)
                            .stroke(Stroke::new(1.0, sso::COLOR_BORDER_SUBTLE))
                            .corner_radius(CornerRadius::same(4))
                            .truncate()
                    } else {
                        egui::Button::new(w::text_medium(label, 15.0, t.text)).truncate()
                    };
                    let response = ui.push_id(&page.id, |ui| ui.add_sized(vec2(cell, 48.0), button)).inner;
                    if response.on_hover_text(title).clicked() {
                        picked = Some(page.id.clone());
                    }
                }
            });
        }
    });
    picked
}

// Closing a background tab must not move focus. Closing the active one
// selects its right neighbor, or the preceding one at the end of the row.
fn close_page_tab(pages: &mut Vec<PageTab>, selected: &mut Option<u64>, id: u64) {
    let Some(index) = pages.iter().position(|tab| tab.id == id) else { return };
    pages.remove(index);
    if *selected == Some(id) {
        *selected = pages.get(index).or_else(|| pages.last()).map(|tab| tab.id);
    }
}

// Ctrl+Shift+Tab is a page shortcut, not the overlay toggle. Handle it
// only for the frontmost pages window, never while editing or in a modal.
fn page_cycle(events: &mut Vec<egui::Event>) -> Option<bool> {
    let mut backwards = None;
    events.retain(|event| {
        let egui::Event::Key { key: Key::Tab, pressed: true, modifiers, repeat, .. } = event else { return true };
        if !modifiers.ctrl || modifiers.alt || modifiers.mac_cmd {
            return true;
        }
        if !*repeat && backwards.is_none() {
            backwards = Some(modifiers.shift);
        }
        false
    });
    backwards
}

fn neighboring_page(pages: &[PageTab], active: u64, backwards: bool) -> Option<u64> {
    let index = pages.iter().position(|tab| tab.id == active)?;
    let step = if backwards { pages.len() - 1 } else { 1 };
    Some(pages[(index + step) % pages.len()].id)
}

fn link_editor_id(epoch: u64) -> egui::Id {
    egui::Id::unique(("overlay-steam-link", epoch))
}

// A Steam link can represent an action. Enter that confirms an IME
// candidate or accompanies a blur must never also open the destination.
fn page_link_enter(events: &[egui::Event]) -> bool {
    !events.iter().any(|e| matches!(e, egui::Event::Ime(_) | egui::Event::WindowFocused(false)))
        && events.iter().any(|e| matches!(e, egui::Event::Key {
            key: Key::Enter, pressed: true, repeat: false, modifiers, ..
        } if modifiers.is_none()))
}

fn steam_pages_tabs(app: &mut SteamApp, ui: &mut Ui, t: &Theme, actions: &mut Vec<Action>, specs: &[extensions::PageSpec]) {
    if app.overlay.open && app.overlay.pages.len() > 1
        && ui.ctx().top_layer_id() == Some(ui.layer_id())
        && !ui.ctx().text_edit_focused()
        && !egui::Popup::is_any_open(ui.ctx())
        && ui.memory(|m| m.top_modal_layer().is_none())
        && app.overlay.group_ui.modal.is_none()
        && let Some(id) = app.overlay.tab
        && let Some(backwards) = ui.input_mut(|input| page_cycle(&mut input.events))
    {
        app.overlay.tab = neighboring_page(&app.overlay.pages, id, backwards).or(Some(id));
    }
    egui::Frame::new()
        .fill(t.chrome)
        .stroke(Stroke::new(1.0, t.border))
        .corner_radius(t.corner_small())
        .inner_margin(Margin::same(6))
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.menu_button(format!("{} {}", icons::PLUS, icons::CARET_DOWN), |ui| {
                    egui::ScrollArea::vertical().max_height(360.0).show(ui, |ui| {
                        for page in specs {
                            if ui.button(i18n::tr_dyn(&page.title)).clicked() {
                                app.overlay.show_page(page.id.clone(), None);
                                ui.close();
                            }
                        }
                    });
                }).response.on_hover_text(t!("Open a tab"));
                egui::ScrollArea::horizontal().id_salt("steam-pages-tabs").show(ui, |ui| {
                    let tabs: Vec<_> = app.overlay.pages.iter().map(|tab| {
                        let title = match (tab.page.as_str(), tab.arg.as_deref()) {
                            ("store", Some(arg)) => arg.strip_prefix("app:").and_then(|id| id.parse().ok())
                                .and_then(|id| app.state.app_name(id)).map(str::to_owned),
                            (page, arg) => crate::builtin::hub::View::from_page(page, arg).map(|view| view.title(&app.state)),
                        };
                        let title = title.unwrap_or_else(|| specs.iter().find(|page| page.id == tab.page)
                            .map(|page| i18n::tr_dyn(&page.title)).unwrap_or_else(|| tab.page.clone()));
                        (tab.id, title)
                    }).collect();
                    for (id, title) in tabs {
                        let selected = app.overlay.tab == Some(id);
                        ui.push_id(id, |ui| {
                            ui.horizontal(|ui| {
                                ui.spacing_mut().item_spacing.x = 3.0;
                                let tab = w::nav_tab(ui, t, &title, selected, 32.0);
                                if selected && app.overlay.registry_page != Some(id) {
                                    tab.scroll_to_me(Some(Align::Center));
                                }
                                if tab.clicked() {
                                    app.overlay.tab = Some(id);
                                }
                                if w::icon_button_sized(ui, t, icons::X, t!("Close tab"), false, 0, 24.0).clicked() {
                                    close_page_tab(&mut app.overlay.pages, &mut app.overlay.tab, id);
                                }
                            });
                        });
                    }
                });
            });
            ui.horizontal(|ui| {
                ui.label(w::text(icons::LINK, 15.0, t.link_color()));
                let submit = ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    let open = w::button(ui, t, None, t!("Open"), w::Kind::Secondary, w::Size::Sm).clicked();
                    let editor = link_editor_id(app.overlay.editor_epoch);
                    let input = ui.add(egui::TextEdit::singleline(&mut app.overlay.steam_link)
                        .id(editor)
                        .hint_text(t!("Paste a Steam link"))
                        .char_limit(2048)
                        .desired_width(ui.available_width()));
                    open || (input.lost_focus() && !input.changed() && ui.input(|i| i.focused && page_link_enter(&i.events)))
                }).inner;
                if submit {
                    let raw = app.overlay.steam_link.trim();
                    if crate::links::is_aurora_link(raw) {
                        app.overlay.pending_steam_links.push(raw.to_owned());
                        app.overlay.steam_link.clear();
                        ui.ctx().request_repaint_of(egui::ViewportId::ROOT);
                    } else if !raw.is_empty() {
                        actions.push(Action::Toast(t!("This Steam link isn't supported.").into()));
                    }
                }
            });
        });
}

fn aurora_page(app: &mut SteamApp, ui: &mut Ui, t: &Theme, actions: &mut Vec<Action>) {
    let Some(id) = app.overlay.tab else { return };
    let Some(target) = app.overlay.pages.iter_mut().find(|tab| tab.id == id) else { return };
    if app.overlay.registry_page != Some(id) {
        app.registry.navigate(&target.page, target.arg.as_deref());
        target.arg = crate::links::retained_page_arg(&target.page, target.arg.as_deref()).map(str::to_owned);
        app.overlay.registry_page = Some(id);
    }
    let page = target.page.clone();
    egui::Frame::new().fill(t.bg).inner_margin(Margin::same(12)).show(ui, |ui| {
        ui.set_min_size(ui.available_size());
        let env = extensions::Env { state: &app.state, local: &app.local, theme: t, zoom: app.prefs.zoom, client: &app.client, actions };
        if !app.registry.show_page(&page, ui, env) {
            ui.label(t!("This page isn't available."));
        }
    });
}

fn session_text(since: Instant) -> String {
    let mins = since.elapsed().as_secs() / 60;
    if mins < 60 { t!("{n} min this session", n = mins) } else { t!("{h} h {m} min this session", h = mins / 60, m = mins % 60) }
}

fn hours(minutes: u64) -> String {
    if minutes < 60 { t!("{n} min", n = minutes) } else { t!("{h} h", h = format!("{:.1}", minutes as f32 / 60.0)) }
}

/// Solid window look shared by the overlay's windows.
fn window_frame(t: &Theme, opacity: f32) -> egui::Frame {
    egui::Frame::new()
        .fill(t.chrome.gamma_multiply(opacity))
        .stroke(Stroke::new(1.0, t.border.gamma_multiply(opacity)))
        .corner_radius(t.corner())
        .shadow(if opacity < 1.0 { egui::Shadow::NONE } else { egui::Shadow { offset: [0, 12], blur: 40, spread: 0, color: Color32::from_black_alpha(160) } })
        .inner_margin(Margin::same(14))
}

fn page_panel_bounds(mut screen: Rect) -> Rect {
    // Window::constrain_to uses the outer size. Keep at least the 160 pt
    // minimum height on very small viewports and preserve non-zero origins.
    if screen.height() >= STRIP + 160.0 {
        screen.min.y += STRIP;
    }
    screen
}

/// Minimum handheld/touch hit target for overlay window controls (`>= 44px`).
const OVERLAY_CONTROL_MIN_SIZE: f32 = 44.0;

/// One overlay window, Steam style: a title row with pin and close. While the
/// overlay is closed only pinned windows show, see-through and click-through.
fn ov_window(app: &mut SteamApp, ctx: &egui::Context, t: &Theme, win: Win, title: &str, pos: Pos2, size: Vec2, body: impl FnOnce(&mut SteamApp, &mut Ui)) {
    let active = app.overlay.open;
    if !app.overlay.panels.is_panel_visible(app.overlay.enabled, active, app.overlay.chat_with.is_some(), win) {
        return;
    }
    let s = app.overlay.win(win);
    let opacity = app.overlay.panels.effective_opacity(active, win);
    let can_pin = app.overlay.panels.can_pin(app.overlay.enabled, win);
    let session_id = app.overlay.panels.session_id();
    let (mut close, mut pin, mut level) = (false, false, session_isolation::sanitize_opacity(s.opacity));
    let mut opacity_delta = 0.0_f32;
    let mut interacted = false;
    let mut window = egui::Window::new(title)
        .id(egui::Id::unique(("ov-window", session_id, win as u8)))
        .title_bar(false)
        .frame(window_frame(t, opacity))
        .default_pos(pos)
        .default_size(size)
        .min_size(vec2(260.0, 160.0))
        .resizable(true)
        .movable(active)
        .interactable(active)
        .collapsible(false);
    if active && matches!(win, Win::Pages | Win::Community | Win::Chat) {
        window = window.constrain_to(page_panel_bounds(ctx.content_rect()));
    }
    window.show(ctx, |ui| {
            ui.multiply_opacity(opacity.max(0.35));
            if active {
                if ui.rect_contains_pointer(ui.max_rect()) && ui.input(|i| i.pointer.any_pressed()) {
                    interacted = true;
                }
                ui.horizontal(|ui| {
                    // Reserve the right edge first. A long translated page or
                    // chat title must never push Close outside a narrow window.
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        ui.spacing_mut().item_spacing.x = 4.0;
                        close = w::icon_button_sized(
                            ui,
                            t,
                            icons::X,
                            t!("Close"),
                            false,
                            0,
                            OVERLAY_CONTROL_MIN_SIZE,
                        )
                        .clicked();
                        if can_pin {
                            pin = w::icon_button_sized(
                                ui,
                                t,
                                if s.pinned { icons::PUSH_PIN_SLASH } else { icons::PUSH_PIN },
                                t!("Toggle pin"),
                                s.pinned,
                                0,
                                OVERLAY_CONTROL_MIN_SIZE,
                            )
                            .clicked();
                        }
                        ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                            ui.add(egui::Label::new(w::text_bold(title, 15.0, t.text)).truncate().selectable(false))
                                .on_hover_text(title);
                        });
                    });
                });
                if can_pin && s.pinned {
                    ui.add_space(4.0);
                    ui.horizontal_wrapped(|ui| {
                        ui.spacing_mut().item_spacing.x = 6.0;
                        w::pill(ui, t!("Pinned over game"), t.accent, t.accent.gamma_multiply(0.16));
                        let pct = (session_isolation::sanitize_opacity(level) * 100.0).round() as u32;
                        ui.label(w::text_medium(t!("Opacity: {pct}%", pct = pct), 12.5, t.text_dim));
                    });
                    ui.add_space(2.0);
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 6.0;
                        if w::icon_button_sized(
                            ui,
                            t,
                            icons::MINUS,
                            t!("Decrease opacity"),
                            false,
                            0,
                            OVERLAY_CONTROL_MIN_SIZE,
                        )
                        .clicked()
                        {
                            opacity_delta -= session_isolation::OPACITY_STEP;
                            interacted = true;
                        }
                        let slider_w = (ui.available_width() - OVERLAY_CONTROL_MIN_SIZE - 8.0).max(80.0);
                        ui.scope(|ui| {
                            ui.spacing_mut().slider_width = slider_w;
                            let resp = ui
                                .add(
                                    egui::Slider::new(
                                        &mut level,
                                        session_isolation::MIN_OPACITY..=session_isolation::MAX_OPACITY,
                                    )
                                    .show_value(false),
                                )
                                .on_hover_text(t!("Opacity over the game"));
                            if resp.changed() {
                                interacted = true;
                            }
                        });
                        if w::icon_button_sized(
                            ui,
                            t,
                            icons::PLUS,
                            t!("Increase opacity"),
                            false,
                            0,
                            OVERLAY_CONTROL_MIN_SIZE,
                        )
                        .clicked()
                        {
                            opacity_delta += session_isolation::OPACITY_STEP;
                            interacted = true;
                        }
                    });
                }
                ui.add_space(4.0);
                ui.separator();
                ui.add_space(4.0);
            }
            body(app, ui);
        });
    if interacted || pin {
        app.overlay.panels.set_active_panel(win);
    }
    if opacity_delta != 0.0 {
        app.overlay.panels.step_opacity(win, opacity_delta);
    } else {
        app.overlay.panels.set_opacity(win, level);
    }
    if pin {
        app.overlay.panels.set_pinned(app.overlay.enabled, win, !s.pinned);
    }
    if close {
        app.overlay.close_panel(win);
        if win == Win::Chat {
            app.overlay.chat_with = None;
        }
    }
}

fn overview_window(app: &mut SteamApp, ctx: &egui::Context, t: &Theme) {
    let Some((id, since)) = app.overlay.game else { return };
    let name = app.state.app_name(id).unwrap_or("").to_string();
    let pos = pos2(40.0, STRIP + 40.0);
    ov_window(app, ctx, t, Win::Overview, &t!("Game overview"), pos, vec2(460.0, 600.0), |app, ui| {
        egui::ScrollArea::vertical().id_salt("ov-overview").auto_shrink([false, false]).show(ui, |ui| {
            let wdt = ui.available_width();
            let (r, _) = ui.allocate_exact_size(vec2(wdt, wdt * 215.0 / 460.0), Sense::hover());
            w::image_or_title(ui, t, r, &art::header(id), &name, t.corner_small());
            ui.add_space(8.0);
            ui.label(w::text_bold(&name, 18.0, t.text));
            ui.add_space(4.0);
            // Playtime.
            let me = app.state.steam_id;
            let total = match app.state.player_games.get(&me) {
                Some(Ok(list)) => list.iter().find(|g| g.app_id == id).map(|g| (g.playtime_minutes, g.playtime_2weeks)),
                _ => None,
            };
            egui::Grid::new("ov-playtime").num_columns(2).spacing(vec2(16.0, 4.0)).show(ui, |ui| {
                ui.label(w::caption_text(&t, t!("THIS SESSION")));
                ui.label(w::text(session_text(since), 13.0, t.text));
                ui.end_row();
                if let Some((all, recent)) = total {
                    ui.label(w::caption_text(&t, t!("PLAYED IN TOTAL")));
                    ui.label(w::text(hours(all), 13.0, t.text));
                    ui.end_row();
                    ui.label(w::caption_text(&t, t!("LAST TWO WEEKS")));
                    ui.label(w::text(hours(recent), 13.0, t.text));
                    ui.end_row();
                }
            });
            // Achievements.
            ui.add_space(10.0);
            match app.state.achievements.get(&id).copied() {
                Some((done, all)) if all > 0 => {
                    ui.horizontal(|ui| {
                        ui.label(w::caption_text(&t, t!("ACHIEVEMENTS")));
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            ui.label(w::text(t!("{done} of {all}", done = done, all = all), 12.5, t.text_dim));
                        });
                    });
                    w::progress(ui, t, done as f32 / all as f32, ui.available_width());
                    ui.add_space(6.0);
                    if w::button(ui, t, Some(icons::TROPHY), t!("View achievements"), w::Kind::Secondary, w::Size::Sm).clicked() {
                        app.overlay.show_panel(Win::Achievements);
                    }
                }
                Some(_) => {
                    ui.label(w::text(t!("This game has no achievements."), 12.5, t.text_faint));
                }
                None => {
                    ui.label(w::text(t!("Loading achievements…"), 12.5, t.text_faint));
                }
            }
            // Links, like the overview's shortcuts in Steam.
            ui.add_space(10.0);
            ui.horizontal_wrapped(|ui| {
                use crate::builtin::hub::{HubTab, View};
                if w::button(ui, t, Some(icons::STOREFRONT), t!("Store page"), w::Kind::Ghost, w::Size::Sm).clicked() {
                    open_store(app, id);
                }
                for (icon, label, view) in [
                    (icons::USERS, t!("Community hub"), View::Hub { app: id, tab: HubTab::All }),
                    (icons::BOOKS, t!("Guides"), View::Guides(id)),
                    (icons::CHATS, t!("Discussions"), View::Forum { app: id, forum: String::new() }),
                ] {
                    if w::button(ui, t, Some(icon), label, w::Kind::Ghost, w::Size::Sm).clicked() {
                        open_community(app, view, true);
                    }
                }
            });
        });
    });
}

fn achievements_window(app: &mut SteamApp, ctx: &egui::Context, t: &Theme) {
    use crate::builtin::hub::View;
    let Some((id, _)) = app.overlay.game else { return };
    let pos = pos2(520.0, STRIP + 40.0);
    // The full achievements page, with "compare with a friend" inside the window.
    if !matches!(app.overlay.achievements.current(), Some(View::Achievements { app, .. }) if *app == id) {
        app.overlay.achievements.open(View::Achievements { app: id, friend: None }, true);
    }
    let mut toasts = Vec::new();
    ov_window(app, ctx, t, Win::Achievements, &t!("Achievements"), pos, vec2(600.0, 620.0), |app, ui| {
        let (cmds, acts, open) = {
            let mut io = crate::builtin::hub::Io::new(&app.state, true);
            app.overlay.achievements.show(ui, t, &mut io);
            (io.cmds, io.actions, io.open)
        };
        for c in cmds {
            app.client.send(c);
        }
        toasts.extend(acts);
        for v in open {
            match v {
                View::Achievements { .. } => app.overlay.achievements.open(v, true),
                other => open_community(app, other, true),
            }
        }
    });
    for a in toasts {
        if let Action::Toast(s) = a {
            let now = ctx.input(|i| i.time);
            app.toast(now, s, "");
        }
    }
}

/// Show a page in the overlay's Community window (or the Store window).
/// `fresh` starts a new back history, for the overlay's own buttons.
fn open_community(app: &mut SteamApp, view: crate::builtin::hub::View, fresh: bool) {
    use crate::builtin::hub::View;
    match view {
        View::Page(page, arg) if page == "store" => {
            if let Some(id) = arg.as_deref().and_then(|a| a.strip_prefix("app:")).and_then(|a| a.parse().ok()) {
                open_store(app, id);
            }
        }
        View::Page(..) => {}
        v => {
            app.overlay.community.open(v, fresh);
            app.overlay.show_panel(Win::Community);
        }
    }
}

fn open_store(app: &mut SteamApp, id: AppId) {
    app.overlay.show_page("store".into(), Some(format!("app:{id}")));
}

/// Guides, discussions, the community hub and Workshop items, in a window.
fn community_window(app: &mut SteamApp, ctx: &egui::Context, t: &Theme, actions: &mut Vec<Action>) {
    use crate::builtin::hub::View;
    let Some(title) = app.overlay.community.current().map(|v| v.title(&app.state)) else { return };
    let pos = pos2(300.0, STRIP + 30.0);
    let size = vec2(980.0, (ctx.content_rect().height() - STRIP - 80.0).clamp(400.0, 820.0));
    ov_window(app, ctx, t, Win::Community, &title, pos, size, |app, ui| {
        let current_view = app.overlay.community.current().cloned();
        // Upgraded Guides reader: collapsible Table of Contents + Aurora-local bookmarks.
        match &current_view {
            Some(View::Item(file_id)) => {
                let guide_info = app
                    .state
                    .hub
                    .guides
                    .get(file_id)
                    .and_then(|res| res.as_ref().ok())
                    .map(|g| {
                        let sections: Vec<String> = g
                            .sections
                            .iter()
                            .enumerate()
                            .map(|(idx, s)| {
                                let trimmed = s.title.trim();
                                if trimmed.is_empty() {
                                    format!("#{}", idx + 1)
                                } else {
                                    trimmed.to_string()
                                }
                            })
                            .collect();
                        (g.title.clone(), sections)
                    });
                if let Some((guide_title, sections)) = guide_info {
                    let app_id = app.overlay.game.map(|(id, _)| id).unwrap_or(0);
                    let bookmarked = app.overlay.guide_bookmarks.is_bookmarked(*file_id);
                    ui.horizontal_wrapped(|ui| {
                        ui.spacing_mut().item_spacing = vec2(8.0, 6.0);
                        if !sections.is_empty()
                            && overlay_action_button(
                                ui,
                                t,
                                Some(icons::LIST),
                                t!("Table of contents"),
                                app.overlay.guide_toc_open,
                            )
                            .clicked()
                        {
                            app.overlay.guide_toc_open = !app.overlay.guide_toc_open;
                        }
                        if overlay_action_button(
                            ui,
                            t,
                            Some(icons::STAR),
                            t!("Bookmark guide"),
                            bookmarked,
                        )
                        .clicked()
                        {
                            app.overlay.guide_bookmarks.toggle(app_id, *file_id, &guide_title);
                            let _ = app.overlay.guide_bookmarks.save_default();
                        }
                    });
                    if app.overlay.guide_toc_open && !sections.is_empty() {
                        ui.add_space(6.0);
                        egui::Frame::new()
                            .fill(t.surface)
                            .corner_radius(t.corner_small())
                            .inner_margin(Margin::same(8))
                            .stroke(Stroke::new(1.0, t.border))
                            .show(ui, |ui| {
                                ui.label(w::text_semibold(t!("Table of contents"), 13.0, t.text));
                                ui.add_space(4.0);
                                egui::ScrollArea::vertical()
                                    .id_salt(("ov-guide-toc", *file_id))
                                    .max_height(150.0)
                                    .show(ui, |ui| {
                                        ui.horizontal_wrapped(|ui| {
                                            ui.spacing_mut().item_spacing = vec2(6.0, 6.0);
                                            for (idx, heading) in sections.iter().enumerate() {
                                                let selected = app.overlay.guide_toc_selected == Some(idx);
                                                let label = format!("{}. {heading}", idx + 1);
                                                if overlay_action_button(ui, t, None, &label, selected).clicked() {
                                                    app.overlay.guide_toc_selected = Some(idx);
                                                }
                                            }
                                        });
                                    });
                            });
                    }
                    ui.add_space(6.0);
                }
            }
            Some(View::Guides(app_id)) => {
                let saved = app.overlay.guide_bookmarks.for_app(*app_id);
                if !saved.is_empty() {
                    egui::Frame::new()
                        .fill(t.surface)
                        .corner_radius(t.corner_small())
                        .inner_margin(Margin::same(8))
                        .stroke(Stroke::new(1.0, t.border))
                        .show(ui, |ui| {
                            ui.label(w::text_semibold(t!("Bookmarked guides"), 13.0, t.text));
                            ui.add_space(4.0);
                            ui.horizontal_wrapped(|ui| {
                                ui.spacing_mut().item_spacing = vec2(6.0, 6.0);
                                for bm in &saved {
                                    if overlay_action_button(ui, t, Some(icons::STAR), &bm.title, false).clicked() {
                                        app.overlay.guide_toc_selected = None;
                                        open_community(app, View::Item(bm.file_id), false);
                                    }
                                }
                            });
                        });
                    ui.add_space(6.0);
                }
            }
            _ => {}
        }
        let (cmds, acts, open) = {
            let mut io = crate::builtin::hub::Io::new(&app.state, true);
            app.overlay.community.show(ui, t, &mut io);
            (io.cmds, io.actions, io.open)
        };
        for c in cmds {
            app.client.send(c);
        }
        actions.extend(acts);
        for v in open {
            match v {
                View::Page(page, arg) if page != "store" => actions.push(Action::Navigate { page, arg }),
                v => open_community(app, v, false),
            }
        }
    });
}

fn overlay_action_button(ui: &mut Ui, t: &Theme, icon: Option<&str>, label: &str, active: bool) -> egui::Response {
    let text = match icon {
        Some(glyph) => format!("{glyph}  {label}"),
        None => label.to_string(),
    };
    let fill = if active { w::active_fill(t) } else { t.surface };
    let fg = if active { t.accent } else { t.text };
    let stroke = if active {
        Stroke::new(1.5, t.accent)
    } else {
        Stroke::new(1.0, t.border)
    };
    ui.add(
        egui::Button::new(w::text_medium(text, 13.0, fg))
            .fill(fill)
            .stroke(stroke)
            .corner_radius(t.corner_small())
            .min_size(vec2(OVERLAY_CONTROL_MIN_SIZE, OVERLAY_CONTROL_MIN_SIZE)),
    )
    .on_hover_cursor(egui::CursorIcon::PointingHand)
}

fn timer_window(app: &mut SteamApp, ctx: &egui::Context, t: &Theme) {
    let now = Instant::now();
    app.overlay.timer.tick(now);
    if app.overlay.timer.running && app.overlay.win(Win::Timer).open {
        ctx.request_repaint_after(std::time::Duration::from_millis(250));
    }
    let screen = ctx.content_rect();
    let pos = pos2((screen.right() - 360.0).max(40.0), STRIP + 44.0);
    ov_window(app, ctx, t, Win::Timer, t!("Timer & Clock"), pos, vec2(320.0, 290.0), |app, ui| {
        ui.vertical(|ui| {
            ui.spacing_mut().item_spacing.y = 8.0;
            // Local clock header (remains readable when pinned over the game).
            ui.horizontal(|ui| {
                ui.label(w::text(icons::CLOCK, 18.0, t.accent));
                ui.label(w::text_bold(clock(), 24.0, t.text));
            });

            // Mode switcher: Stopwatch vs Countdown timer (>= 44px controls).
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = vec2(8.0, 6.0);
                if overlay_action_button(
                    ui,
                    t,
                    Some(icons::CLOCK),
                    t!("Stopwatch"),
                    app.overlay.timer.mode == OverlayTimerMode::Stopwatch,
                )
                .clicked()
                {
                    app.overlay.timer.set_mode(OverlayTimerMode::Stopwatch, Instant::now());
                }
                if overlay_action_button(
                    ui,
                    t,
                    Some(icons::CLOCK),
                    t!("Countdown timer"),
                    app.overlay.timer.mode == OverlayTimerMode::Countdown,
                )
                .clicked()
                {
                    app.overlay.timer.set_mode(OverlayTimerMode::Countdown, Instant::now());
                }
            });

            // Elapsed / remaining readout.
            let readout = app.overlay.timer.display_text();
            ui.label(w::text_bold(&readout, 32.0, t.text));

            // Countdown presets (5m / 15m / 30m / 60m).
            if app.overlay.timer.mode == OverlayTimerMode::Countdown {
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing = vec2(6.0, 6.0);
                    for (secs, label) in COUNTDOWN_PRESETS_SECS {
                        let selected = app.overlay.timer.countdown_preset_secs == secs;
                        if overlay_action_button(ui, t, None, label, selected).clicked() {
                            app.overlay.timer.select_countdown_preset(secs);
                        }
                    }
                });
            }

            // Start / Pause and Reset controls (>= 44px touch/gamepad targets).
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = vec2(8.0, 6.0);
                let toggle_label = if app.overlay.timer.running {
                    t!("Pause timer")
                } else {
                    t!("Start timer")
                };
                let toggle_icon = if app.overlay.timer.running { icons::STOP } else { icons::PLAY };
                if overlay_action_button(ui, t, Some(toggle_icon), toggle_label, app.overlay.timer.running).clicked() {
                    app.overlay.timer.toggle(Instant::now());
                }
                if overlay_action_button(ui, t, Some(icons::REFRESH), t!("Reset timer"), false).clicked() {
                    app.overlay.timer.reset();
                }
            });
        });
    });
}


#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum RecordingHud {
    Starting,
    RebuildingGameAudio,
    Manual { elapsed: Option<u64> },
    Replay { retained_ms: u64 },
    Stopping,
    Unavailable,
}

impl RecordingHud {
    pub(crate) fn for_source(
        expected: Option<&crate::bigpicture::system::recording::RecordingScope>,
        observed: Option<&crate::bigpicture::system::recording::RecordingScope>,
        now_secs: u64,
        read: impl FnOnce(&crate::bigpicture::system::recording::RecordingScope)
            -> Option<crate::bigpicture::system::recording::RecordingCapabilityReadback>,
    ) -> Option<Self> {
        let expected = expected.filter(|scope| scope.valid() && Some(*scope) == observed)?;
        Self::from_readback(read(expected)?, now_secs)
    }

    // An ordinary drawer stops the live stream. Its already-issued, unspent
    // sealed tail can still describe retained time, never a running recorder.
    pub(crate) fn from_seal(
        expected: &crate::bigpicture::system::recording::RecordingScope,
        unspent: Option<&crate::bigpicture::system::recording::RecordingScope>,
        covered: Option<&crate::bigpicture::system::recording::RecordingScope>,
        read_ms: impl FnOnce(&crate::bigpicture::system::recording::RecordingScope) -> Option<u64>,
    ) -> Option<Self> {
        if !expected.valid() || unspent != Some(expected) || covered != Some(expected) { return None; }
        let ms = read_ms(expected).filter(|ms| *ms > 0)?;
        Some(Self::Replay {
            retained_ms: ms.min(u64::from(crate::bigpicture::system::recording::DEFAULT_CLIP_DURATION_SECS) * 1000),
        })
    }

    // Only the closed contiguous window from the current output is a replay
    // length. The capture start clock belongs to manual elapsed time, not it.
    pub(crate) fn from_readback(
        read: crate::bigpicture::system::recording::RecordingCapabilityReadback,
        now_secs: u64,
    ) -> Option<Self> {
        use crate::bigpicture::system::recording::{DEFAULT_CLIP_DURATION_SECS, RecordingReadbackPhase as Phase};
        match (read.phase, read.sealed_replay_ms) {
            (Phase::Starting, _) => Some(Self::Starting),
            (Phase::RebuildingGameAudio, _) => Some(Self::RebuildingGameAudio),
            (Phase::Healthy { .. }, Some(ms)) => Some(Self::Replay {
                retained_ms: ms.min(u64::from(DEFAULT_CLIP_DURATION_SECS) * 1000),
            }),
            (Phase::Healthy { started_unix_secs }, None) => Some(Self::Manual {
                elapsed: now_secs.checked_sub(started_unix_secs),
            }),
            (Phase::Stopping, _) => Some(Self::Stopping),
            (Phase::Failed { .. }, _) => Some(Self::Unavailable),
            (Phase::Idle, _) => None,
        }
    }

    pub(crate) fn label(self) -> String {
        match self {
            Self::Starting => t!("Waiting for the approved game stream").to_owned(),
            Self::RebuildingGameAudio => t!("Rebuilding game audio. Saving needs a new complete 30-second window.").to_owned(),
            Self::Manual { elapsed: Some(s) } =>
                format!("{} {:02}:{:02}", t!("Recording active"), s / 60, s % 60),
            Self::Manual { elapsed: None } => t!("Recording active").to_owned(),
            Self::Replay { retained_ms } => {
                let time = crate::bigpicture::system::recording::format_duration_secs((retained_ms / 1000) as u32);
                let fraction = retained_ms % 1000;
                if fraction == 0 { format!("{}: {time}", t!("Current retained replay")) }
                else { format!("{}: {time}.{fraction:03}", t!("Current retained replay")) }
            }
            Self::Stopping => t!("Recording is busy").to_owned(),
            Self::Unavailable => t!("Unavailable").to_owned(),
        }
    }
}

#[cfg(test)]
mod replay_hud_source_tests {
    use super::RecordingHud as Hud;
    use crate::bigpicture::system::recording::{RecordingCapabilityReadback as Read,
        RecordingReadbackPhase as Phase, RecordingScope as Scope};

    fn scope() -> Scope { Scope { account: 1, app_id: 2, session: 3, output: "fixture-A".into() } }
    fn frame(t: u64, phase: Phase, sealed: Option<u64>) -> Option<Hud> {
        let root = scope();
        Hud::for_source(Some(&root), Some(&root), t, |_| Some(Read { phase, sealed_replay_ms: sealed }))
    }

    #[test]
    fn w52_replay_hud_frames_use_closed_ms_not_launch_time() {
        assert_eq!(frame(100, Phase::Starting, Some(30_000)), Some(Hud::Starting));
        for stale_ms in [0,29_999,30_000] {
            assert_eq!(frame(100,Phase::RebuildingGameAudio,Some(stale_ms)),Some(Hud::RebuildingGameAudio));
        }
        assert_eq!(Hud::RebuildingGameAudio.label(),i18n::t!("Rebuilding game audio. Saving needs a new complete 30-second window."));
        let healthy = Phase::Healthy { started_unix_secs: 100 };
        for (wall, ms, expected) in [(101, 0, 0), (140, 1, 1), (125, 9_951, 9_951),
            (160, 29_999, 29_999), (300, 30_000, 30_000), (700, 49_000, 30_000)] {
            assert_eq!(frame(wall, healthy, Some(ms)), Some(Hud::Replay { retained_ms: expected }));
        }
        assert_eq!(frame(125, healthy, None), Some(Hud::Manual { elapsed: Some(25) }));
        assert_eq!(frame(99, healthy, None), Some(Hud::Manual { elapsed: None }));
        assert_eq!(frame(171, Phase::Stopping, Some(29_999)), Some(Hud::Stopping));
        assert_eq!(frame(172, Phase::Failed { reason: "fixture interrupted" }, Some(29_999)), Some(Hud::Unavailable));
        assert_eq!(frame(173, Phase::Idle, Some(29_999)), None);
    }

    #[test]
    fn w52_replay_hud_ordinary_cover_never_extends_an_expiring_or_spent_tail() {
        let original = scope();
        let other = Scope { output: "fixture-B".into(), ..scope() };
        for t in [19_999, 20_000, 20_001] {
            let live_ticket = (t < 20_000).then_some(&original);
            let value = Hud::from_seal(&original, live_ticket, Some(&original), |_| Some(9_951));
            assert_eq!(value, (t < 20_000).then_some(Hud::Replay { retained_ms: 9_951 }));
        }
        for (ticket, manager) in [(None, Some(&original)), (Some(&original), None),
            (Some(&other), Some(&original)), (Some(&original), Some(&other))] {
            assert_eq!(Hud::from_seal(&original, ticket, manager, |_| panic!("old/consumed")), None);
        }
        for ms in [None, Some(0)] {
            assert_eq!(Hud::from_seal(&original, Some(&original), Some(&original), |_| ms), None);
        }
    }

    #[test]
    fn w52_replay_hud_switch_retires_prior_output_before_probe() {
        let old = scope();
        for new in [Scope { output: "fixture-B".into(), ..old.clone() },
            Scope { session: 4, ..old.clone() }, Scope { app_id: 4, ..old.clone() },
            Scope { account: 4, ..old.clone() }] {
            assert_eq!(Hud::for_source(Some(&old), Some(&new), 5, |_| panic!("read stale source")), None);
            assert_eq!(Hud::for_source(Some(&new), Some(&new), 5, |_| None), None);
            assert_eq!(Hud::for_source(Some(&new), Some(&new), 6, |_| Some(Read {
                phase: Phase::Starting, sealed_replay_ms: Some(29_999) })), Some(Hud::Starting));
        }
        assert_eq!(Hud::for_source(Some(&old), None, 7, |_| panic!("missing source")), None);
        assert_eq!(Hud::for_source(None, Some(&old), 8, |_| panic!("unbound source")), None);
        let invalid = Scope { output: String::new(), ..old };
        assert_eq!(Hud::for_source(Some(&invalid), Some(&invalid), 9, |_| panic!("invalid")), None);
    }
}

fn game_recording_toolbar(
    app: &mut SteamApp, ctx: &egui::Context, t: &Theme, active: bool, steam_skin: bool,
    capture: Option<AppId>, capture_input: bool,
) {
    if !active || !app.overlay.recording_toolbar_open { return; }
    let OverlayCapturePhase::Running(game) = overlay_capture_phase(app) else {
        app.overlay.recording_toolbar_open = false;
        return;
    };
    let bg = if steam_skin {
        crate::bigpicture::steam_skin::SpPalette::GREYNEUTRAL_6
    } else {
        t.chrome
    };
    let border = if steam_skin {
        crate::bigpicture::steam_skin::SpPalette::GREYNEUTRAL_8
    } else {
        t.border
    };
    egui::Area::new(egui::Id::unique("AppOverlay_GR"))
        .anchor(Align2::CENTER_BOTTOM, vec2(0.0, -20.0))
        .interactable(true)
        .show(ctx, |ui| {
            egui::Frame::new()
                .fill(bg)
                .stroke(Stroke::new(1.0, border))
                .corner_radius(CornerRadius::same(6))
                .inner_margin(Margin::symmetric(12, 8))
                .show(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 8.0;
                        // Never acquire a capture scope, prompt for permissions, or initiate
                        // start/stop/save here. This action only navigates to the root owner.
                        ui.label(w::text_semibold(t!("Game Recording"), 14.0, t.text));
                        ui.add_enabled_ui(capture_input, |ui| {
                            if overlay_action_button(ui, t, None, t!("Game Recording settings"), false).clicked() {
                                app.bigpicture.open_recording_authorization(ctx.input(|i| i.time));
                                app.overlay.recording_toolbar_open = false;
                                app.overlay.close();
                            } else if w::icon_button_sized(ui, t, icons::X, t!("Close"), false, 0, OVERLAY_CONTROL_MIN_SIZE).clicked() {
                                app.overlay.recording_toolbar_open = false;
                            }
                        });
                    });
                    // ingame_frame temporarily owns Session while invoking
                    // content; only its actual capture argument can prove
                    // the renderer game here.
                    if let Some(status) =
                        crate::bigpicture::recording_game_hud(app, &app.bigpicture, capture.filter(|id| *id == game))
                    {
                        ui.label(status.label());
                    }
                });
        });
}

fn friends_window(app: &mut SteamApp, ctx: &egui::Context, t: &Theme, actions: &mut Vec<Action>) {
    let screen = ctx.content_rect();
    let pos = pos2(screen.right() - 370.0, STRIP + 40.0);
    ov_window(app, ctx, t, Win::Friends, &t!("Friends"), pos, vec2(330.0, 600.0), |app, ui| {
        w::search(ui, t, &mut app.overlay.search, &t!("Search friends & groups"), ui.available_width());
        ui.add_space(8.0);
        let sel_group = match app.overlay.chat_with {
            Some(crate::builtin::group_chat::ChatTarget::Group(gid)) => Some(gid),
            _ => None,
        };
        let search = app.overlay.search.clone();
        let mut g_ui = std::mem::take(&mut app.overlay.group_ui);
        let clicked_group = crate::builtin::group_chat::group_list_section(ui, t, &app.state, &search, sel_group, &mut g_ui, &app.client, actions);
        app.overlay.group_ui = g_ui;
        if let Some(gid) = clicked_group {
            open_group_chat(app, gid);
        }
        ui.add_space(6.0);
        let q = app.overlay.search.trim().to_lowercase();
        let mut in_game = Vec::new();
        let mut online = Vec::new();
        let mut offline = Vec::new();
        for (id, persona) in app.state.friend_refs() {
            let name = persona.map_or("", |p| p.name.as_str());
            if !model::contains_ignore_case(name, &q) {
                continue;
            }
            let list = if persona.is_some_and(Persona::in_game) {
                &mut in_game
            } else if persona.is_some_and(|p| p.state != PersonaState::Offline) {
                &mut online
            } else {
                &mut offline
            };
            list.push(id);
        }
        egui::ScrollArea::vertical().id_salt("ov-friends-list").auto_shrink([false, false]).show(ui, |ui| {
            for (title, list, collapsible) in [(t!("In game"), &in_game, false), (t!("Online"), &online, false), (t!("Offline"), &offline, true)] {
                if list.is_empty() {
                    continue;
                }
                let open_section = !collapsible || app.overlay.show_offline || !q.is_empty();
                let head = format!("{}  {} — {}", if open_section { icons::CARET_DOWN } else { icons::CARET_RIGHT }, title.to_uppercase(), list.len());
                let r = ui.add(egui::Label::new(w::text_bold(head, 11.0, t.text_faint)).sense(Sense::click()));
                if collapsible && r.clicked() {
                    app.overlay.show_offline = !app.overlay.show_offline;
                }
                ui.add_space(4.0);
                if open_section {
                    for &id in list {
                        friend_row(app, ui, t, id, actions);
                    }
                }
                ui.add_space(8.0);
            }
            if in_game.is_empty() && online.is_empty() && offline.is_empty() {
                ui.label(w::text(t!("No friends match."), 13.0, t.text_faint));
            }
        });
    });
}

fn friend_row(app: &mut SteamApp, ui: &mut Ui, t: &Theme, id: model::SteamId, actions: &mut Vec<Action>) {
    let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 46.0), Sense::click());
    if !ui.is_rect_visible(rect) && !resp.context_menu_opened() {
        return;
    }
    let persona = app.state.persona(id);
    let p = &persona;
    // The pointer anywhere on the row, its quick buttons included: those take
    // the hover from the row, and checking the row alone made them flicker.
    let over = ui.rect_contains_pointer(rect);
    let hover = over || resp.hovered() || resp.context_menu_opened();
    if hover || app.overlay.chat_with == Some(crate::builtin::group_chat::ChatTarget::Friend(p.steam_id)) {
        ui.painter().rect_filled(rect, t.corner_small(), t.surface_hover);
    }
    let av = Rect::from_min_size(rect.min + vec2(4.0, 7.0), vec2(32.0, 32.0));
    let offline = p.state == PersonaState::Offline;
    if !w::paint_cover(ui, av, &art::avatar(p.avatar_hash.as_deref()), CornerRadius::same(4)) {
        w::skeleton(ui, t, av, CornerRadius::same(4));
    }
    if offline {
        ui.painter().rect_filled(av, CornerRadius::same(4), Color32::from_black_alpha(110));
    }
    let color = crate::shell::status_color(t, p);
    let name_color = if p.in_game() { t.in_game } else if offline { t.text_dim } else { t.text };
    ui.painter().text(pos2(av.right() + 10.0, rect.top() + 15.0), Align2::LEFT_CENTER, &p.name, w::font_semibold(13.5), name_color);
    ui.painter().text(pos2(av.right() + 10.0, rect.top() + 32.0), Align2::LEFT_CENTER, crate::shell::status_text(&app.state, p), w::font(11.5), if offline { t.text_faint } else { color });
    let unread = app.state.unread.get(&p.steam_id).copied().unwrap_or(0);
    if unread > 0 {
        let c = pos2(rect.right() - 14.0, rect.center().y);
        ui.painter().circle_filled(c, 9.0, t.accent);
        ui.painter().text(c, Align2::CENTER_CENTER, unread.to_string(), w::font_bold(10.5), Color32::WHITE);
    }
    // Quick actions on hover, like Steam's overlay. The invite matches what
    // the game reports: its lobby, its match (join string), or just the game.
    let options = crate::shell::invite_options(&app.state);
    let mut invite = None;
    if over && unread == 0 {
        let mut x = rect.right() - 6.0;
        let mut button = |ui: &mut Ui, icon: &str, tip: &str| -> bool {
            let r = Rect::from_center_size(pos2(x - 14.0, rect.center().y), vec2(28.0, 28.0));
            x -= 32.0;
            let b = ui.interact(r, egui::Id::unique(("ov-act", p.steam_id, icon)), Sense::click());
            ui.painter().rect_filled(r, CornerRadius::same(6), if b.hovered() { t.accent } else { t.raised });
            ui.painter().text(r.center(), Align2::CENTER_CENTER, icon, w::font(14.0), if b.hovered() { t.on_accent } else { t.text });
            b.on_hover_text(tip).clicked()
        };
        if let Some((best, label)) = options.first() {
            if button(ui, icons::USER_PLUS, label) {
                invite = Some(best.clone());
            }
        }
        if button(ui, icons::CHAT, t!("Send a message")) {
            open_chat(app, p.steam_id, actions);
        }
    }
    let resp = resp.on_hover_cursor(egui::CursorIcon::PointingHand);
    if resp.clicked() {
        open_chat(app, p.steam_id, actions);
    }
    resp.context_menu(|ui| {
        if ui.button(format!("{}  {}", icons::CHAT, t!("Send a message"))).clicked() {
            open_chat(app, p.steam_id, actions);
            ui.close();
        }
        for (option, label) in &options {
            if ui.button(format!("{}  {}", icons::USER_PLUS, label)).clicked() {
                invite = Some(option.clone());
                ui.close();
            }
        }
        if ui.button(format!("{}  {}", icons::USER_CIRCLE, t!("View profile"))).clicked() {
            actions.push(Action::Navigate { page: "profile".into(), arg: Some(p.steam_id.to_string()) });
            ui.close();
        }
    });
    if let Some(invite) = invite {
        crate::shell::send_invite(app, p, invite, actions);
    }
}

pub(crate) fn open_chat(app: &mut SteamApp, id: SteamId, actions: &mut Vec<Action>) {
    app.overlay.chat_with = Some(crate::builtin::group_chat::ChatTarget::Friend(id));
    app.overlay.show_panel(Win::Chat);
    app.client.send(Command::LoadHistory { friend: id });
    actions.push(Action::MarkRead(id));
}

fn open_group_chat(app: &mut SteamApp, group_id: model::GroupChatId) {
    app.overlay.chat_with = Some(crate::builtin::group_chat::ChatTarget::Group(group_id));
    app.overlay.group_ui.chat_id = None;
    app.overlay.show_panel(Win::Chat);
}

pub(crate) fn open_group_channel(app: &mut SteamApp, group_id: model::GroupChatId, chat_id: Option<model::ChatRoomId>) {
    open_group_chat(app, group_id);
    app.overlay.group_ui.chat_id = chat_id;
}

fn chat_window(app: &mut SteamApp, ctx: &egui::Context, t: &Theme, actions: &mut Vec<Action>) {
    let Some(target) = app.overlay.chat_with else { return };
    let screen = ctx.content_rect();
    let pos = pos2(screen.right() - 830.0, STRIP + 40.0);
    match target {
        crate::builtin::group_chat::ChatTarget::Friend(id) => {
            let p = app.state.persona(id);
            ov_window(app, ctx, t, Win::Chat, &p.name, pos, vec2(440.0, 520.0), |app, ui| {
                ui.horizontal(|ui| {
                    w::avatar(ui, t, &art::avatar(p.avatar_hash.as_deref()), 30.0, Some(crate::shell::status_color(t, &p)));
                    ui.label(w::text(crate::shell::status_text(&app.state, &p), 12.5, t.text_dim));
                });
                ui.add_space(6.0);
                // Exactly the space the window has, so it never grows by itself.
                let h = ui.available_height();
                actions.extend(crate::builtin::community::chat_body(ui, t, &app.state, &app.client, id, app.overlay.input.select(app.state.steam_id, id), h, true));
            });
        }
        crate::builtin::group_chat::ChatTarget::Group(gid) => {
            let Some(g) = app.state.chat_groups.get(&gid).cloned() else {
                app.overlay.chat_with = None;
                app.overlay.close_panel(Win::Chat);
                return;
            };
            let title = app.state.group_display_name(&g);
            ov_window(app, ctx, t, Win::Chat, &title, pos, vec2(500.0, 540.0), |app, ui| {
                let mut g_ui = std::mem::take(&mut app.overlay.group_ui);
                ui.horizontal(|ui| {
                    crate::builtin::group_chat::group_avatar(ui, t, &g, &title, 28.0);
                    ui.label(w::text(t!("{n} members", n = g.active_member_count.max(g.members.len() as u32)), 12.5, t.text_dim));
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        crate::builtin::group_chat::header_actions(ui, t, &app.state, &app.client, &g, &mut g_ui, true);
                    });
                });
                ui.add_space(6.0);
                let h = ui.available_height();
                crate::builtin::group_chat::group_view(ui, t, &app.state, &app.client, gid, &mut g_ui, actions, true, h);
                app.overlay.group_ui = g_ui;
            });
        }
    }
    if !app.overlay.win(Win::Chat).open {
        app.overlay.chat_with = None;
    }
}

/// Draw a crisp software arrow cursor inside the in-game overlay so games that
/// hide the OS/X11 cursor (like Helldivers 2) still show a visible pointer.
fn software_cursor(ctx: &egui::Context) {
    let Some(p) = ctx.pointer_hover_pos() else { return };
    let layer = egui::LayerId::new(egui::Order::Tooltip, egui::Id::unique("ov-soft-cursor"));
    let painter = ctx.layer_painter(layer);
    let pts = [
        p,
        p + vec2(0.0, 17.0),
        p + vec2(4.2, 13.2),
        p + vec2(7.4, 19.5),
        p + vec2(9.8, 18.3),
        p + vec2(6.8, 12.2),
        p + vec2(12.2, 12.2),
    ];
    painter.add(egui::Shape::convex_polygon(
        vec![pts[0], pts[1], pts[2], pts[6]],
        Color32::WHITE,
        Stroke::new(1.5, Color32::BLACK),
    ));
    painter.line_segment([pts[2], pts[3]], Stroke::new(3.0, Color32::BLACK));
    painter.line_segment([pts[2], pts[3]], Stroke::new(1.6, Color32::WHITE));
}

fn load_notes_from_store(
    store: &local::notes::NotesStore,
    steam_id: u64,
    app_id: AppId,
) -> local::notes::Result<(local::notes::GameNotes, String)> {
    let (doc, backup) = store.load_or_recover(steam_id, app_id)?;
    if backup.is_some() {
        tracing::warn!("quarantined corrupt local notes file for app {app_id}");
    }
    let text = doc.notes.first().map(|n| n.body.clone()).unwrap_or_default();
    Ok((doc, text))
}

fn save_notes_to_store(
    store: &local::notes::NotesStore,
    doc: &mut local::notes::GameNotes,
    text: &str,
) -> local::notes::Result<()> {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    if let Some(first) = doc.notes.first_mut() {
        first.body = text.to_string();
        first.updated_at = now;
    } else if !text.is_empty() {
        let id = doc.next_id.max(1);
        doc.next_id = id.saturating_add(1);
        doc.notes.push(local::notes::NoteEntry {
            id,
            title: String::new(),
            body: text.to_string(),
            pinned: false,
            created_at: now,
            updated_at: now,
        });
    }
    store.save(doc)
}

fn notes_window(app: &mut SteamApp, ctx: &egui::Context, t: &Theme) {
    let current = OverlayNotesScope::current(app.state.steam_id, app.overlay.game);
    // Retire old ownership even while the panel is closed. The actual new
    // read is deferred to its foreground panel, never a hidden-frame load.
    if app.overlay.notes.scope.is_some() && app.overlay.notes.scope != current {
        app.overlay.ensure_notes_loaded(current, false);
    }
    let Some((id, _)) = app.overlay.game else { return };
    let screen = ctx.content_rect();
    let pos = pos2(520.0, (screen.bottom() - 460.0).max(STRIP + 80.0));
    ov_window(app, ctx, t, Win::Notes, &t!("Notes"), pos, vec2(360.0, 420.0), |app, ui| {
        let active = app.overlay.is_visible() && ui.is_enabled();
        app.overlay.ensure_notes_loaded(current, active);
        if !app.overlay.notes.ready(current) {
            // No editable widget, empty-state claim, or autosave before a
            // successful read. Failed foreground reads can be retried by
            // touch/mouse or by reselecting Notes in the game drawer (A).
            if current.is_none() || app.overlay.notes.scope != current {
                ui.label(w::text(t!("Unavailable"), 12.0, t.text_dim));
            } else {
                ui.label(w::text(t!("Failed to load notes"), 12.0, t.danger));
                if active && ui.button(t!("Retry")).clicked() {
                    app.overlay.notes.request_retry();
                    ui.ctx().request_repaint();
                }
            }
            return;
        }
        if let Some((status, is_err)) = &app.overlay.notes.status {
            ui.label(w::text(status, 12.0, if *is_err { t.danger } else { t.play }));
        } else if app.overlay.notes.text.trim().is_empty() {
            ui.label(w::text(t!("No notes for this game yet"), 12.0, t.text_dim));
        } else {
            ui.label(w::text(t!("Jot things down while you play. Saved automatically for this game."), 12.0, t.text_dim));
        }
        ui.add_space(6.0);
        let size = ui.available_size();
        let editor = egui::Id::unique(("overlay-notes", app.state.steam_id, id, app.overlay.editor_epoch));
        if !active {
            ui.memory_mut(|m| m.surrender_focus(editor));
        }
        let edit = egui::TextEdit::multiline(&mut app.overlay.notes.text)
            .id(editor)
            .interactive(active)
            .hint_text(t!("No notes for this game yet"))
            .font(w::font(14.0));
        let response = ui.add_sized(size, edit);
        if active && response.with_edit_menu().changed() {
            app.overlay.notes.mark_edited(current, Instant::now());
        }
    });
}

/// Describes the backend of a *completed* save, not a preference or a claim
/// that the renderer excluded every UI layer. Never show source from a prior launch.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ShotOrigin {
    RendererFrame, ComposedOutput,
    NativeGameFrame { ticket: shot_route::Ticket },
    PublicPerformanceHud { ticket: shot_route::Ticket, proof: shot_route::PublicProof },
}

impl ShotOrigin {
    fn is_public(self) -> bool { matches!(self, Self::PublicPerformanceHud { .. }) }

    fn label(self) -> &'static str {
        match self {
            Self::ComposedOutput => t!("Display capture: visible interface elements may be included."),
            Self::NativeGameFrame { .. } => t!("Game-only screenshot."),
            Self::PublicPerformanceHud { .. } => t!("Game frame with public performance overlay."),
            Self::RendererFrame => t!("Game renderer frame: overlay inclusion was not reported."),
        }
    }
}

fn screenshots_window(
    app: &mut SteamApp, ctx: &egui::Context, t: &Theme, capture: Option<AppId>, capture_input: bool,
) {
    let Some((id, _)) = app.overlay.game else { return };
    if !app.overlay.win(Win::Screenshots).open { return; }
    if !client::ingame::parent_screenshot_allowed() {
        app.overlay.discard_private_screenshots();
        let pos=pos2(160.0,STRIP+60.0);
        ov_window(app,ctx,t,Win::Screenshots,&t!("Screenshots"),pos,vec2(520.0,320.0),|_,ui| {
            ui.label(w::text(t!("Capture unavailable."),13.0,t.text_dim));
        });
        return;
    }
    let account = model::account_id(app.state.steam_id);
    let phase = overlay_capture_phase(app);
    let selected = phase == OverlayCapturePhase::Running(id) && app.local.steam_root.is_absolute();
    let native = cfg!(all(target_os = "linux", target_arch = "aarch64"));
    let renderer_offer = selected && phase.window_can_capture(id, capture, native, true)
        && current_renderer_capture_key(app, ctx, id).is_some();
    let can_capture = renderer_offer && capture_input;
    let folder = selected.then(|| client::ingame::screenshots_dir(&app.local.steam_root, account, id));
    if app.overlay.screenshots.first().is_some_and(|s| s.path.parent() != folder.as_deref()) {
        app.overlay.screenshots.clear();
        app.overlay.screenshots_dirty = true;
    }
    if selected && app.overlay.screenshots_dirty {
        app.overlay.screenshots = client::ingame::list_screenshots(&app.local.steam_root, account, id);
        app.overlay.screenshots_dirty = false;
    }
    let screen = ctx.content_rect();
    let pos = pos2(160.0, STRIP + 60.0);
    ov_window(app, ctx, t, Win::Screenshots, &t!("Screenshots"), pos, vec2(520.0, (screen.height() - STRIP - 140.0).clamp(320.0, 620.0)), |app, ui| {
        ui.horizontal_wrapped(|ui| {
            if can_capture {
                if w::button(ui, t, Some(icons::CAMERA), t!("Take screenshot (F12)"), w::Kind::Primary, w::Size::Sm).clicked() {
                    app.overlay.request_screenshot();
                    app.overlay.close();
                }
            } else if native || !selected {
                // The covered Odin overlay cannot prove a fresh uncovered ROOT
                // route, even when it has a renderer. No dead capture button.
                ui.label(w::text(t!("Capture unavailable."), 13.0, t.text_dim));
            } else if !renderer_offer {
                ui.label(w::text(t!("Capture requires an in-game connection."), 13.0, t.text_dim));
            }
            if let Some(dir) = &folder
                && capture_input
                && w::button(ui, t, Some(icons::FOLDER), t!("Open folder"), w::Kind::Secondary, w::Size::Sm).clicked()
                && client::ingame::current_screenshot_folder(&app.local.steam_root, account, id).as_ref() == Some(dir)
            {
                local::open_folder(dir);
            }
            if selected && capture_input
                && w::button(ui, t, Some(icons::RESTORE), t!("Refresh"), w::Kind::Ghost, w::Size::Sm).clicked()
            {
                app.overlay.screenshots_dirty = true;
            }
        });
        ui.add_space(8.0);
        if selected && let Some(receipt) = app.overlay.screenshot_receipts.latest_for(id, account)
            && let Some((text, is_error)) = screenshot_receipts::format_receipt_summary(receipt)
        {
            if !is_error && receipt.upload == screenshot_receipts::UploadDisposition::LocalOnly {
                if let Some((key, source)) = app.overlay.last_shot_origin
                    && key.is_current(account, app.overlay.game)
                {
                    ui.label(w::text(source.label(), 12.0, t.text_dim));
                }
                ui.label(w::text(t!("Local save only. Online sharing permissions are not read or changed here."), 12.0, t.text_dim));
            }
            let color = if is_error { t.danger } else { t.text_dim };
            let text = if app.prefs.hide_chat_previews {
                if is_error { t!("Couldn't save screenshot").to_owned() } else { t!("Screenshot saved").to_owned() }
            } else { text };
            let label = egui::Label::new(w::text(text, 12.0, color));
            ui.add(if is_error { label.wrap() } else { label.truncate() });
            ui.add_space(4.0);
        }
        if app.overlay.screenshots.is_empty() {
            let hint = if renderer_offer { t!("No screenshots for this game yet. Press F12 while playing to capture one.") } else { t!("No screenshots yet") };
            ui.label(w::text(hint, 13.0, t.text_faint));
            return;
        }
        egui::ScrollArea::vertical().id_salt("ov-screenshots").auto_shrink([false, false]).show(ui, |ui| {
            for shot in &app.overlay.screenshots {
                egui::Frame::new()
                    .fill(t.surface)
                    .stroke(Stroke::new(1.0, t.border))
                    .corner_radius(t.corner_small())
                    .inner_margin(Margin::same(8))
                    .show(ui, |ui| {
                        ui.horizontal(|ui| {
                            ui.vertical(|ui| {
                                ui.label(w::text_medium(&shot.name, 13.0, t.text));
                                if let Some(file_name) = shot.path.file_name().and_then(|n| n.to_str())
                                    && file_name != shot.name
                                {
                                    ui.label(w::text(file_name, 11.0, t.text_faint));
                                }
                            });
                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                if capture_input && w::icon_button(ui, t, icons::EXTERNAL, t!("Open"), false, 0).clicked()
                                    && let Some(dir) = client::ingame::current_screenshot_folder(&app.local.steam_root, account, id)
                                    && shot.path.parent() == Some(dir.as_path())
                                    && std::fs::symlink_metadata(&shot.path).is_ok_and(|m| m.is_file())
                                {
                                    let _ = open::that(&shot.path);
                                }
                            });
                        });
                    });
                ui.add_space(6.0);
            }
        });
    });
}

#[derive(Default)]
struct ControllerBridgeStatus {
    route: Option<(AppId, bool)>,
    last_received: Option<String>,
}

impl ControllerBridgeStatus {
    fn begin_game(&mut self, app_id: AppId) {
        if self.route.is_some_and(|(id, _)| id != app_id) {
            *self = Self::default();
        }
    }

    fn set_route(&mut self, app_id: AppId, available: bool) {
        if self.route != Some((app_id, available)) || !available {
            self.last_received = None;
        }
        self.route = Some((app_id, available));
    }

    // An acknowledgement reports receipt by the bridge, not driver or game
    // consumption. An empty receipt revokes any earlier displayed source.
    fn receive(&mut self, app_id: AppId, source: String) {
        if self.route == Some((app_id, true)) {
            self.last_received = (!source.trim().is_empty()).then_some(source);
        }
    }

    fn for_game(&self, app_id: AppId) -> (Option<bool>, Option<&str>) {
        match self.route {
            Some((id, true)) if id == app_id => (Some(true), self.last_received.as_deref()),
            Some((id, false)) if id == app_id => (Some(false), None),
            _ => (None, None),
        }
    }
}

fn paint_controller_bridge_status(
    ui: &mut egui::Ui,
    t: &Theme,
    route: Option<bool>,
    last_received: Option<&str>,
) {
    ui.horizontal_wrapped(|ui| {
        match route {
            Some(true) => {
                w::pill(ui, t!("Controller bridge available"), t.play, t.play.gamma_multiply(0.14));
                if let Some(source) = last_received {
                    ui.label(w::text(
                        t!("Last received by the controller bridge: {source}", source = source),
                        12.0,
                        t.text_dim,
                    ));
                }
            }
            Some(false) => {
                w::pill(ui, t!("Controller bridge unavailable for this launch"), t.away, t.away.gamma_multiply(0.14));
            }
            None => {
                w::pill(ui, t!("Controller bridge status unknown"), t.text_dim, t.raised);
            }
        }
    });
}

fn paint_controller_selected(ui: &mut egui::Ui, t: &Theme) {
    w::pill(ui, t!("Selected"), t.play, t.play.gamma_multiply(0.14));
}

fn controller_window(app: &mut SteamApp, ctx: &egui::Context, t: &Theme, actions: &mut Vec<Action>) {
    let Some((app_id, _)) = app.overlay.game else { return };
    let account = (app.state.steam_id & 0xFFFF_FFFF) as u32;
    let screen = ctx.content_rect();
    let pos = pos2(220.0, STRIP + 60.0);
    let mut open_settings = false;

    ov_window(
        app,
        ctx,
        t,
        Win::Controller,
        &t!("Controller"),
        pos,
        vec2(460.0, (screen.height() - STRIP - 140.0).clamp(320.0, 560.0)),
        |app, ui| {
            let (live_route, last_received) = app.overlay.controller_bridge.for_game(app_id);
            let current = client::app_binding(app_id);
            let options = client::managed_options(&app.local.steam_root, account, app_id);

            paint_controller_bridge_status(ui, t, live_route, last_received);
            ui.add_space(6.0);

            if live_route == Some(false) {
                ui.add(
                    egui::Label::new(w::text(
                        t!("This launch is managed outside Aurora's Steam Input bridge. Changes will be saved for future Aurora-managed launches."),
                        12.0,
                        t.text_dim,
                    ))
                    .wrap(),
                );
                ui.add_space(6.0);
            }

            let can_apply_now = live_route != Some(false);
            let mut next_choice: Option<client::BindingChoice> = None;

            egui::ScrollArea::vertical().id_salt("ov-controller-layouts").max_height(340.0).show(ui, |ui| {
                let is_auto = current == client::BindingChoice::Auto;
                let auto_kind = if is_auto { w::Kind::Primary } else { w::Kind::Secondary };
                ui.horizontal(|ui| {
                    if ui
                        .add_enabled(can_apply_now || !is_auto, |ui: &mut Ui| {
                            w::button(ui, t, Some(icons::CONTROLLER), t!("Automatic (default)"), auto_kind, w::Size::Sm)
                        })
                        .clicked()
                    {
                        next_choice = Some(client::BindingChoice::Auto);
                    }
                });
                ui.add_space(6.0);

                ui.label(w::caption_text(t, t!("TEMPLATES & SAVED LAYOUTS")));
                ui.add_space(4.0);
                for opt in &options {
                    let active = current == opt.choice;
                    let fill = if active { w::active_fill(t) } else { t.surface };
                    let stroke = Stroke::new(1.0, if active { t.accent } else { t.border });
                    egui::Frame::new()
                        .fill(fill)
                        .stroke(stroke)
                        .corner_radius(t.corner_small())
                        .inner_margin(Margin::symmetric(10, 8))
                        .show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            ui.horizontal(|ui| {
                                ui.vertical(|ui| {
                                    let title = crate::builtin::settings_controller::template_display_title(&opt.choice, &opt.label);
                                    ui.label(w::text_semibold(title, 13.0, t.text));
                                    let kind_lbl = match opt.origin {
                                        client::BindingOrigin::Template => t!("Template"),
                                        client::BindingOrigin::Community(_) => t!("Community"),
                                        client::BindingOrigin::Custom => t!("Custom"),
                                        _ => t!("Configuration"),
                                    };
                                    ui.label(w::text(kind_lbl, 11.5, t.text_dim));
                                });
                                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                    if active {
                                        paint_controller_selected(ui, t);
                                    } else if w::button(ui, t, None, t!("Select"), w::Kind::Secondary, w::Size::Sm).clicked() {
                                        next_choice = Some(opt.choice.clone());
                                    }
                                });
                            });
                        });
                    ui.add_space(4.0);
                }
            });

            if let Some(choice) = next_choice {
                client::set_app_binding(app_id, choice);
            }

            ui.add_space(8.0);
            ui.horizontal(|ui| {
                if w::button(ui, t, Some(icons::SLIDERS), t!("Edit Layout…"), w::Kind::Secondary, w::Size::Sm).clicked() {
                    open_settings = true;
                }
            });
        },
    );

    if open_settings {
        actions.push(Action::Navigate { page: "settings".into(), arg: Some(format!("controller:{app_id}")) });
        app.overlay.close();
    }
}

fn is_steam_skin_ctx(ctx: &egui::Context) -> bool {
    crate::bigpicture::steam_skin_switch::is_steam_skin_ctx(ctx)
}

fn is_steam_skin(app: &SteamApp, _ctx: &egui::Context) -> bool {
    app.bigpicture.is_steam_skin()
}

fn sync_overlay_active_skin_ctx(ctx: &egui::Context, steam_skin: bool) {
    let active_skin = if steam_skin {
        crate::bigpicture::steam_skin_switch::ActiveSkin::SteamGameMode
    } else {
        crate::bigpicture::steam_skin_switch::ActiveSkin::AuroraDefault
    };
    crate::bigpicture::steam_skin_switch::publish_active_skin(ctx, active_skin);
}

fn perf_hud_snapshot_for_overlay(
    fps: Option<u32>,
    history: &crate::bigpicture::perf_hud_layout::FrametimeRing,
    battery_percent: Option<f32>,
    ingame: bool,
    metrics: crate::bigpicture::quick_access::framegen_status::StandaloneMetrics,
) -> crate::bigpicture::perf_hud_layout::PerfHudSnapshot {
    let fps = fps.filter(|n| *n > 0);
    crate::bigpicture::perf_hud_layout::PerfHudSnapshot {
        native_fps: fps.map(|n| n as f32),
        framegen_output_fps: metrics.output_fps,
        generated_frames: metrics.generated,
        direct_scanout: metrics.direct,
        // A rate can inform the painter's approximate interval, not this
        // measured field or the per-frame history used by the L4 statistics.
        frametime_ms: if ingame { history.latest() } else { None },
        frametime_history: if ingame { history.clone() } else { Default::default() },
        battery_percent,
        scanout_mode: if ingame { Some("In-Game Hook".to_owned()) } else {
            metrics.direct.map(|direct| if direct { "Direct Scanout" } else { "Composited" }.to_owned())
        },
        ..Default::default()
    }
}

// A measured native history is not a Hook transport and not a frame-rate
// estimate. Preserve the existing scanout/effective metrics and leave FPS alone.
fn native_layer_hud_snapshot(level: PerfOverlayLevel,
    history: Option<&crate::bigpicture::perf_hud_layout::FrametimeRing>, battery: Option<f32>,
    measured: crate::bigpicture::quick_access::framegen_status::StandaloneMetrics)
    -> crate::bigpicture::perf_hud_layout::PerfHudSnapshot {
    let mut snapshot = perf_hud_snapshot_for_overlay(None, &Default::default(), battery, false, measured);
    if let Some(ring) = history.filter(|h| level == PerfOverlayLevel::FullVertical && !h.is_empty()) {
        snapshot.frametime_ms = ring.latest();
        snapshot.frametime_history = ring.clone();
    }
    snapshot
}

// Read exactly the provider's current cache (never start a probe). Preserve
// battery and other metrics; never retain one component from an earlier draw.
fn with_visible_host_temperatures(
    mut snapshot: crate::bigpicture::perf_hud_layout::PerfHudSnapshot, managed_visible: bool,
    read: impl FnOnce(Instant, bool) -> (Option<f32>, Option<f32>),
) -> crate::bigpicture::perf_hud_layout::PerfHudSnapshot {
    let (cpu, gpu) = if managed_visible { read(Instant::now(), true) } else { (None, None) };
    snapshot.cpu_temp_c = cpu.filter(|value| value.is_finite());
    snapshot.gpu_temp_c = gpu.filter(|value| value.is_finite());
    snapshot
}

#[cfg(test)]
mod w36_hud_host_temperature_tests {
    use super::*;

    #[test]
    fn inactive_skip_cache_and_missing_or_expired_sensor_does_not_reuse_a_previous_draw() {
        let snapshot = perf_hud_snapshot_for_overlay(Some(60), &Default::default(),
            Some(81.0), true, Default::default());
        assert_eq!((snapshot.cpu_temp_c, snapshot.gpu_temp_c), (None, None));
        let warm = with_visible_host_temperatures(snapshot, true, |_, visible| {
            assert!(visible); (Some(52.0), Some(48.0))
        });
        assert_eq!((warm.cpu_temp_c, warm.gpu_temp_c), (Some(52.0), Some(48.0)));
        let partial = with_visible_host_temperatures(warm, true, |_, _| (None, Some(49.0)));
        assert_eq!((partial.cpu_temp_c, partial.gpu_temp_c), (None, Some(49.0)));
        let invalid = with_visible_host_temperatures(partial, true, |_, _| (Some(f32::NAN), None));
        assert_eq!((invalid.cpu_temp_c, invalid.gpu_temp_c), (None, None));
        let off = with_visible_host_temperatures(invalid, false, |_, _| panic!("inactive HUD must not read cache"));
        assert_eq!((off.cpu_temp_c, off.gpu_temp_c), (None, None));
        assert_eq!((off.battery_percent, off.native_fps), (Some(81.0), Some(60.0)));
    }
}

fn standalone_scope(
    level: crate::bigpicture::perf_hud_layout::PerfOverlayLevel, visible: bool,
    playing: Option<(AppId, u64)>, rendered: Option<AppId>,
) -> Option<(AppId, u64)> {
    use crate::bigpicture::perf_hud_layout::PerfOverlayLevel as Level;
    if !visible || !matches!(level, Level::DetailVertical | Level::FullVertical) { return None; }
    playing.filter(|(app, _)| *app != 0 && Some(*app) == rendered)
}

fn basic_standalone_report_scope(
    level: PerfOverlayLevel, visible: bool, key: ManagedGameHudKey, title: Option<AppId>,
) -> Option<(AppId, u64)> {
    // This permission concerns only existing producer output. It is not
    // standalone_scope and never authorizes independent hardware sampling.
    (visible && matches!(level, PerfOverlayLevel::FpsOnly | PerfOverlayLevel::HorizontalBar)
        && key.app_id != 0 && title == Some(key.app_id)
        && key.launch_revision != 0 && key.output_generation != 0)
        .then_some((key.app_id, key.launch_revision))
}

/// "Off" here disables the independent legacy counter; it is not a
/// second level selector for the managed HUD. L2 always uses the top band.
pub(crate) fn managed_hud_corner(
    level: PerfOverlayLevel, saved: crate::builtin::settings::FpsCorner,
) -> crate::bigpicture::perf_hud_layout::HudCorner {
    use crate::bigpicture::perf_hud_layout::HudCorner;
    if level == PerfOverlayLevel::HorizontalBar {
        HudCorner::TopLeft
    } else {
        HudCorner::from_fps_corner(saved).unwrap_or_default()
    }
}

pub(crate) fn managed_hud_appearance(
    level: PerfOverlayLevel, saved: crate::builtin::settings::FpsCorner, fps_high_contrast: bool,
) -> crate::bigpicture::perf_hud_layout::HudAppearance {
    crate::bigpicture::perf_hud_layout::HudAppearance {
        corner: managed_hud_corner(level, saved),
        fps_high_contrast: level == PerfOverlayLevel::FpsOnly && fps_high_contrast,
    }
}

fn fps_hud(
    app: &mut SteamApp, ctx: &egui::Context, t: &Theme, capture: Option<AppId>,
    menu_bounds: [Option<Rect>; 2],
) -> Option<Rect> {
    use crate::builtin::settings::FpsCorner;
    let corner = app.prefs.fps_counter;
    if is_steam_skin(app, ctx) {
        let selected = app.overlay.managed_game_hud.key.and_then(|key| {
            if app.demo || app.overlay.suspended || !app.overlay.enabled || !app.prefs.overlay_enabled
                || capture != Some(key.app_id) || app.state.playing != capture
                || app.state.playing_revision != key.launch_revision
            {
                return None;
            }
            app.overlay.managed_game_hud.selection(key, true).map(|(level, _)| (key, level))
        });
        let Some((key, level)) = selected else {
            // Non-hook frames belong to the native layer owner. Off, missing
            // data or explicitly blocked never revives the independent FPS.
            return None;
        };
        let scope = standalone_scope(level, true, Some((key.app_id, key.launch_revision)), capture);
        let measured = app.overlay.standalone_sample.sample_for_output(
            scope, key.output_generation, &app._rt, ctx,
        );
        let fps = app.overlay.managed_game_hud.hook_fps(key, Instant::now()).map(|(value, _)| value);
        let snapshot = perf_hud_snapshot_for_overlay(
            fps,
            &app.overlay.present_history.frames,
            app.bigpicture.sys_status.battery_percent.map(f32::from),
            true,
            measured,
        );
        // The thermal cache exists only on the managed Linux ARM64 host.
        // Elsewhere the base snapshot already has no temperature readings.
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        let snapshot = with_visible_host_temperatures(
            snapshot, level.is_visible(), crate::bigpicture::system::SystemStatus::cached_host_temperatures,
        );
        let appearance = managed_hud_appearance(level, corner, app.prefs.fps_high_contrast);
        return paint_hook_perf_panel(ctx, &mut app.bigpicture, level, &snapshot, appearance,
            (key.app_id, key.launch_revision), menu_bounds).map(|draw| draw.panel_rect);
    }
    let fps = app.overlay.fps?;
    let (align, offset) = match corner {
        FpsCorner::Off => return None,
        FpsCorner::TopLeft => (Align2::LEFT_TOP, vec2(12.0, if app.overlay.open { STRIP + 10.0 } else { 10.0 })),
        FpsCorner::TopRight => (Align2::RIGHT_TOP, vec2(-12.0, if app.overlay.open { STRIP + 10.0 } else { 10.0 })),
        FpsCorner::BottomLeft => (Align2::LEFT_BOTTOM, vec2(12.0, -10.0)),
        FpsCorner::BottomRight => (Align2::RIGHT_BOTTOM, vec2(-12.0, -10.0)),
    };
    let fg = if app.prefs.fps_high_contrast {
        crate::bigpicture::perf_hud_layout::FPS_HIGH_CONTRAST_COLOR
    } else { t.text_dim };
    let bg = if app.prefs.fps_high_contrast { Color32::from_black_alpha(190) } else { Color32::from_black_alpha(130) };
    egui::Area::new(egui::Id::unique("ov-fps-hud"))
        .anchor(align, offset)
        .interactable(false)
        .order(egui::Order::Foreground)
        .show(ctx, |ui| {
            egui::Frame::new()
                .fill(bg)
                .corner_radius(CornerRadius::same(4))
                .inner_margin(Margin::symmetric(8, 4))
                .show(ui, |ui| {
                    ui.add(
                        egui::Label::new(
                            egui::RichText::new(format!("{fps} FPS"))
                                .font(w::font_bold(13.0))
                                .color(fg)
                                .monospace(),
                        )
                        .wrap_mode(egui::TextWrapMode::Extend)
                        .selectable(false),
                    );
                });
        });
    None // The legacy skin does not publish managed-game geometry.
}

fn paint_native_managed_perf_panel(
    ctx: &egui::Context, level: PerfOverlayLevel,
    snapshot: &crate::bigpicture::perf_hud_layout::PerfHudSnapshot,
    appearance: crate::bigpicture::perf_hud_layout::HudAppearance, launch: (AppId, u64),
) -> Option<crate::bigpicture::perf_hud_layout::PerfHudLayout> {
    crate::bigpicture::quick_access::framegen_status::with_standalone_snapshot(ctx, || {
        crate::bigpicture::perf_hud_layout::paint_perf_hud_for_managed_game(
            ctx, level, snapshot, appearance, launch,
        )
    })
}

// Only a painter which submitted ink can reserve space. The rectangle travels
// on the stack of this Hook pass, never as a retained viewport exclusion.
fn paint_hook_perf_panel(
    ctx: &egui::Context, picture: &mut crate::bigpicture::BigPicture,
    level: PerfOverlayLevel, snapshot: &crate::bigpicture::perf_hud_layout::PerfHudSnapshot,
    appearance: crate::bigpicture::perf_hud_layout::HudAppearance,
    launch: (AppId, u64), menu: [Option<Rect>; 2],
) -> Option<crate::bigpicture::perf_hud_layout::PerfHudLayout> {
    // The Hook context has no ROOT footer, and frame dimensions say nothing
    // about Accessibility text size. Publish the committed factor only here,
    // after the caller's same-title/output Hook selection succeeded.
    crate::bigpicture::publish_passive_hud_text_factor(ctx, picture.committed_perf_hud_text_factor());
    crate::bigpicture::quick_access::framegen_status::with_standalone_snapshot(ctx, || {
        crate::bigpicture::perf_hud_layout::paint_perf_hud_for_managed_game_avoiding_menu(
            ctx, level, snapshot, appearance, launch, menu,
        )
    })
}

#[cfg(test)]
mod win_path_tests {
    use super::win_exe_in_dir;

    #[test]
    fn respects_path_component_boundaries() {
        assert!(win_exe_in_dir(r"C:\Games\App\game.exe", r"C:\Games\App"));
        assert!(win_exe_in_dir(r"c:/games/app/sub/game.exe", r"C:\Games\App\"));
        assert!(!win_exe_in_dir(r"C:\Games\App2\game.exe", r"C:\Games\App"));
        assert!(!win_exe_in_dir(r"C:\Games\App", r"C:\Games\App"));
        assert!(!win_exe_in_dir(r"C:\Games\App\game.exe", ""));
    }
}

// The app creates both feedback and event previews with until = main_now + 5.
const HUD_TOAST_MS: u32 = 5_000;

fn hud_elapsed_ms(until: f64, main_now: f64) -> Option<u32> {
    let start = until - f64::from(HUD_TOAST_MS) / 1000.0;
    // Subtracting five seconds can put a freshly enqueued card an ULP in the future.
    let roundoff = 4.0 * f64::EPSILON * until.abs().max(1.0);
    if !until.is_finite() || !main_now.is_finite() || main_now + roundoff < start || main_now >= until {
        return None;
    }
    Some((((main_now - start).max(0.0) * 1000.0) as u32).min(HUD_TOAST_MS - 1))
}

/// Both skins and both kinds of toast share one anchor and one usable rectangle.
/// Settings exposes all four corners; upper anchors clear the open overlay strip.
#[derive(Clone, Copy)]
struct ToastPlacement {
    anchor: Align2,
    bounds: Rect,
    hook_perf: Option<Rect>,
}

impl ToastPlacement {
    fn from_policy(bounds: Rect, corner: crate::bigpicture::system::notif_rules::ToastCorner, open: bool) -> Self {
        let anchor = crate::bigpicture::steam_skin_overlay::policy_toast_anchor(corner);
        Self::new(bounds, anchor, open)
    }

    fn new(mut bounds: Rect, anchor: Align2, open: bool) -> Self {
        if open && anchor.y() == Align::Min {
            bounds.min.y = (bounds.min.y + STRIP).min(bounds.max.y);
        }
        Self { anchor, bounds, hook_perf: None }
    }

    // Find the nearest full Steam card slot on the original edge. If the HUD
    // splits the column, use the near portion first; the next card can still
    // use the far portion. The painter clips text, glow and animation to this
    // aperture rather than merely moving its resting rectangle.
    fn steam_aperture(mut self, reduced_motion: bool) -> Self {
        use crate::bigpicture::steam_skin_overlay as skin;
        let Some(perf) = self.hook_perf.map(|r| r.intersect(self.bounds))
            .filter(|r| r.is_finite() && r.is_positive()) else { return self };
        let card = |r| skin::compute_toast_rect_in_corner(r, self.anchor, 0.0);
        let first = card(self.bounds);
        let travel = skin::SteamToastPose::entry_dx(self.anchor, reduced_motion);
        let lane = first.union(first.translate(vec2(travel, 0.0))).expand(skin::TOAST_MARGIN);
        if lane.right() <= perf.left() || lane.left() >= perf.right() { return self; }

        let top = self.anchor.y() == Align::Min;
        let mut near = self.bounds;
        if top { near.max.y = perf.top(); } else { near.min.y = perf.bottom(); }
        let fits = |r: Rect| r.is_positive() && card(r).height() >= skin::TOAST_HEIGHT;
        if fits(near) {
            self.bounds = near;
        } else {
            let mut far = self.bounds;
            if top { far.min.y = perf.bottom(); } else { far.max.y = perf.top(); }
            self.bounds = if fits(far) { far } else { Rect::NOTHING };
        }
        self
    }

    fn after(mut self, occupied: Option<Rect>) -> Self {
        if let Some(rect) = occupied.filter(|rect| rect.is_positive()) {
            if self.anchor.y() == Align::Min {
                self.bounds.min.y = (rect.bottom() + 8.0).clamp(self.bounds.top(), self.bounds.bottom());
            } else {
                self.bounds.max.y = (rect.top() - 8.0).clamp(self.bounds.top(), self.bounds.bottom());
            }
        }
        self
    }

    fn area(self, id: egui::Id, margin_x: f32, margin_y: f32) -> egui::Area {
        let inner = self.bounds.shrink2(vec2(
            margin_x.min(self.bounds.width() * 0.10),
            margin_y.min(self.bounds.height() * 0.10),
        ));
        egui::Area::new(id)
            .pivot(self.anchor)
            .fixed_pos(self.anchor.pos_in_rect(&inner))
            .constrain(false)
            .fade_in(false) // The card clock, not Area creation time, drives opacity.
            .interactable(false)
            .order(egui::Order::Foreground)
    }
}

fn steam_hud_toast_spec(
    toast: &crate::app::Toast,
    hide_chat_previews: bool,
    main_now: f64,
) -> Option<crate::bigpicture::steam_skin_overlay::SteamToastSpec> {
    use crate::bigpicture::steam_skin_overlay::{SteamToastKind, SteamToastSpec};
    let elapsed_ms = hud_elapsed_ms(toast.until, main_now)?;
    // Download completion is a non-social card, but remains routine for
    // all admission, quiet-mode and priority/budget decisions.
    let non_social = toast.is_feedback() || toast.is_download_complete();
    let (title, body) = hud_copy(toast, hide_chat_previews);
    if title.is_empty() && body.is_empty() {
        return None;
    }
    let (kind, hide_preview) = if non_social {
        (
            SteamToastKind::SystemFeedback {
                title,
                subtitle: body,
            },
            false,
        )
    } else {
        (
            SteamToastKind::FriendStatus {
                display_name_redacted: title,
                status_text: body,
            },
            hide_chat_previews,
        )
    };
    Some(SteamToastSpec {
        kind,
        elapsed_ms,
        duration_ms: HUD_TOAST_MS,
        hide_preview,
    })
}

// Admission, FIFO clocks and typed feedback preemption use the same pass
// and the same aperture as the actual game painters.
#[allow(clippy::too_many_arguments)]
fn paint_game_notice_stack(
    awards: &mut achievement_notifications::Notifications, award_visible: bool,
    observation: Option<achievement_notifications::NativeHookAchievements>, hud: HudView<'_>,
    private: bool, steam_skin: bool, ctx: &egui::Context, theme: &Theme, main_now: f64, now: Instant,
    in_game_renderer: bool, game: bool, placement: ToastPlacement, reduced: bool, feedback_only: bool,
) -> achievement_notifications::StackFootprint {
    use achievement_notifications::{MAX_VISIBLE_TOASTS, StackFootprint};
    let preemption = (award_visible && placement.steam_aperture(reduced).bounds.is_positive()
        && (in_game_renderer || !is_odin_session()))
        .then(|| award_preemption(hud, private, main_now, feedback_only)).flatten();
    let stack = if let Some(priority) = preemption {
        if priority == AwardPreemption::ScopedScreenshot && game {
            awards.yield_to_verified_screenshot_at(now);
        } else {
            awards.yield_to_priority_feedback();
        }
        StackFootprint::default()
    } else if !award_visible {
        StackFootprint::default()
    } else if let Some(observation) = observation {
        awards.show_native_hook_stack(ctx, theme, placement, reduced, observation, now)
    } else {
        awards.show_stack(ctx, theme, placement, reduced)
    };
    render_toasts_hud_view_budget(hud, private, steam_skin, ctx, theme, main_now, in_game_renderer,
        placement.after(stack.occupied), reduced, feedback_only, MAX_VISIBLE_TOASTS.saturating_sub(stack.count));
    stack
}

// Existing sibling renderer fixtures deliberately take a plain queue.
#[cfg(test)]
#[allow(clippy::too_many_arguments)]
fn render_toasts_hud(
    toasts: &[crate::app::Toast], hide_chat_previews: bool, steam_skin: bool,
    ctx: &egui::Context, t: &Theme, main_now: f64, in_game_renderer: bool,
    placement: ToastPlacement, reduced_motion: bool, feedback_only: bool,
) {
    render_toasts_hud_view(HudQuiet::default().allowed(toasts), hide_chat_previews, steam_skin,
        ctx, t, main_now, in_game_renderer, placement, reduced_motion, feedback_only);
}

#[cfg(test)]
pub(crate) fn render_game_shot_hud_for_test(
    cards: &[crate::app::Toast], ctx: &egui::Context, main_now: f64,
) {
    use crate::bigpicture::system::notif_rules::ToastCorner;
    let placement = ToastPlacement::from_policy(ctx.content_rect(), ToastCorner::TopRight, false);
    render_toasts_hud(cards, false, true, ctx, &Theme::default(), main_now, true,
        placement, true, false);
}

#[cfg(test)]
#[allow(clippy::too_many_arguments)]
fn render_toasts_hud_view(
    toasts: HudView<'_>, hide_chat_previews: bool, steam_skin: bool,
    ctx: &egui::Context, t: &Theme, main_now: f64, in_game_renderer: bool,
    placement: ToastPlacement, reduced_motion: bool, feedback_only: bool,
) {
    render_toasts_hud_view_budget(toasts, hide_chat_previews, steam_skin, ctx, t, main_now,
        in_game_renderer, placement, reduced_motion, feedback_only, achievement_notifications::MAX_VISIBLE_TOASTS);
}

#[allow(clippy::too_many_arguments)]
fn render_toasts_hud_view_budget(
    toasts: HudView<'_>,
    hide_chat_previews: bool,
    steam_skin: bool,
    ctx: &egui::Context,
    t: &Theme,
    main_now: f64,
    in_game_renderer: bool,
    placement: ToastPlacement,
    reduced_motion: bool,
    feedback_only: bool,
    budget: usize,
) {
    let content = placement.bounds;
    if budget == 0 || toasts.is_empty() || !content.is_positive() || (!in_game_renderer && is_odin_session()) {
        return;
    }
    let max_w = achievement_notifications::toast_max_width(content.width());
    let max_h = achievement_notifications::toast_max_height(content.height());
    if steam_skin {
        use crate::bigpicture::steam_skin_overlay as skin;
        let id = egui::LayerId::new(egui::Order::Foreground, egui::Id::unique("ov-toasts-hud-steam"));
        let painter = ctx.layer_painter(id);
        // 20 px clears the next card's full 14 px of entry travel as well.
        let step = skin::TOAST_HEIGHT + 20.0;
        let mut cursor = placement;
        for (idx, spec) in hud_candidates(toasts, feedback_only)
            .filter_map(|toast| steam_hud_toast_spec(toast, hide_chat_previews, main_now))
            .take(budget)
            .enumerate()
        {
            let (viewport, card) = if placement.hook_perf.is_some() {
                let aperture = cursor.steam_aperture(reduced_motion).bounds;
                if !aperture.is_positive() { break; }
                let card = skin::compute_toast_rect_in_corner(aperture, placement.anchor, 0.0);
                if card.height() < skin::TOAST_HEIGHT { break; }
                // The next slot's own edge margin supplies the spacing.
                if placement.anchor.y() == Align::Min { cursor.bounds.min.y = card.bottom(); }
                else { cursor.bounds.max.y = card.top(); }
                (aperture, card)
            } else {
                (content, skin::compute_toast_rect_in_corner(content, placement.anchor, step * idx as f32))
            };
            if !card.is_positive() { break; }
            let _ = skin::paint_steam_toast_at(&painter, viewport, &spec, placement.anchor, reduced_motion, card);
        }
        return;
    }
    placement.area(egui::Id::unique("ov-toasts-hud"), 16.0, 16.0)
        .show(ctx, |ui| {
            ui.set_clip_rect(ui.clip_rect().intersect(content));
            ui.set_max_width(max_w);
            for toast in hud_candidates(toasts, feedback_only).take(budget) {
                let Some(elapsed) = hud_elapsed_ms(toast.until, main_now) else { continue };
                let alpha = crate::bigpicture::steam_skin_overlay::toast_alpha_and_tick(ctx, elapsed, HUD_TOAST_MS);
                let (title, body) = hud_copy(toast, hide_chat_previews);
                if title.is_empty() && body.is_empty() {
                    continue;
                }
                let previous_opacity = ui.opacity();
                ui.multiply_opacity(alpha);
                egui::Frame::new()
                    .fill(t.chrome.gamma_multiply(0.94))
                    .stroke(Stroke::new(1.0, t.border))
                    .corner_radius(t.corner_small())
                    .inner_margin(Margin::symmetric(12, 8))
                    .show(ui, |ui| {
                        ui.set_max_width(max_w);
                        ui.set_max_height(max_h);
                        if !title.is_empty() {
                            ui.add(egui::Label::new(w::text_semibold(title, 13.0, t.text)).truncate());
                        }
                        if !body.is_empty() {
                            ui.add(egui::Label::new(w::text(body, 12.0, t.text_dim)).truncate());
                        }
                    });
                ui.set_opacity(previous_opacity);
                ui.add_space(6.0);
            }
        });
}

#[cfg(test)]
mod overlay_return_tests {
    use super::*;

    #[test]
    fn controller_bridge_receipt_stays_distinct_from_selection_and_is_retired_on_game_exit() {
        fn render(status: &ControllerBridgeStatus, game: AppId, theme: &Theme) -> Vec<String> {
            fn texts(shape: &egui::Shape, out: &mut Vec<String>) {
                match shape {
                    egui::Shape::Text(text) => out.push(text.galley.job.text.clone()),
                    egui::Shape::Vec(shapes) => {
                        for shape in shapes {
                            texts(shape, out);
                        }
                    }
                    _ => {}
                }
            }

            let ctx = egui::Context::default();
            let mut textures = crate::test_textures::FrameTextures::default();
            let raw = egui::RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(600.0, 220.0))),
                ..Default::default()
            };
            let mut frame = ctx.run_ui(raw, |ui| {
                let (route, receipt) = status.for_game(game);
                paint_controller_bridge_status(ui, theme, route, receipt);
                // The current choice is B. The real selection badge must
                // stay distinct from the preceding bridge receipt for A.
                ui.horizontal(|ui| {
                    ui.label("Fixture layout B");
                    paint_controller_selected(ui, theme);
                });
            });
            textures.finish(&mut frame);
            let mut labels = Vec::new();
            for shape in frame.shapes {
                texts(&shape.shape, &mut labels);
            }
            labels
        }

        let aurora = Theme::default();
        let steam = steam_overlay_theme(&aurora);
        for theme in [&aurora, &steam] {
            let mut status = ControllerBridgeStatus::default();
            status.receive(7, "Early unmatched reply".into());
            status.set_route(7, true);
            status.begin_game(7);
            assert_eq!(status.for_game(7), (Some(true), None));
            status.receive(7, "Fixture layout A".into());
            status.receive(8, "Wrong App".into());
            let received_a = t!("Last received by the controller bridge: {source}", source = "Fixture layout A");
            let received_b = t!("Last received by the controller bridge: {source}", source = "Fixture layout B");
            let labels = render(&status, 7, theme);
            assert!(labels.iter().any(|line| line.as_str() == received_a.as_str()));
            assert!(labels.iter().any(|line| line.as_str() == "Fixture layout B"));
            assert!(labels.iter().any(|line| line.as_str() == t!("Selected")));
            assert!(!labels.iter().any(|line| line.as_str() == received_b.as_str() || line.contains("Wrong App")));

            status.receive(7, "Fixture layout B".into());
            assert!(render(&status, 7, theme).iter().any(|line| line.as_str() == received_b.as_str()));
            status.receive(7, " ".into());
            assert_eq!(status.for_game(7), (Some(true), None));
            status.receive(7, "Fixture layout A".into());
            status.set_route(7, false);
            status.receive(7, "Late receipt".into());
            let disabled = render(&status, 7, theme);
            assert!(disabled.iter().any(|line| line.as_str() == t!("Controller bridge unavailable for this launch")));
            assert!(!disabled.iter().any(|line| line.as_str() == received_a.as_str() || line.contains("Late receipt")));

            status.set_route(7, true);
            assert_eq!(status.for_game(7), (Some(true), None));
            status.receive(7, "Fixture layout A".into());
            status.begin_game(8);
            assert_eq!(status.for_game(7), (None, None));
            assert_eq!(status.for_game(8), (None, None));
            status.set_route(8, true);
            status.receive(8, "Fixture layout B".into());
            status = ControllerBridgeStatus::default(); // GameStopped uses this same reset.
            let stopped = render(&status, 8, theme);
            assert!(stopped.iter().any(|line| line.as_str() == t!("Controller bridge status unknown")));
            assert!(!stopped.iter().any(|line| line.as_str() == received_b.as_str()));
        }
    }

    fn key(key: Key, repeat: bool) -> egui::Event {
        egui::Event::Key {
            key, physical_key: None, pressed: true, repeat,
            modifiers: if key == Key::Tab { egui::Modifiers::SHIFT } else { egui::Modifiers::NONE },
        }
    }

    #[test]
    fn w53_real_close_consumes_one_overlay_visit_before_async_ipc() {
        let mut overlay = running_stop_overlay();
        let mut inbox = Vec::new();
        overlay.close_with_restore_using(true, |id| { inbox.push(id); true });
        assert!(!overlay.open && !overlay.suspended && inbox == [570]); // worker has not run
        overlay.close_with_restore_using(true, |_| panic!("closed visit must not replay"));
        overlay.open = true;
        overlay.suspended = true;
        overlay.close_with_restore_using(true, |_| panic!("suspended visit has no return"));
        overlay.open = true;
        overlay.close_with_restore_using(false, |_| panic!("teardown must not return focus"));
        assert!(!overlay.open && inbox == [570]);
    }

    fn running_stop_overlay() -> Overlay {
        let mut overlay = Overlay::new(&egui::Context::default());
        // No client, renderer, game process, or global hotkey registration.
        overlay.game = Some((570, Instant::now()));
        overlay.open = true;
        overlay
    }

    fn fixture_stop_state() -> client::State {
        let mut state = client::State::default();
        state.steam_id = 7;
        state.account = "exit-fixture".into();
        state.phase = client::state::Phase::LoggedIn;
        state.launch_epoch = 9;
        state.playing = Some(570);
        state.playing_revision = 1;
        state.launch_modes.insert(570, client::LaunchMode::HeadlessHost { steam_drm: false });
        state
    }

    pub(super) fn enter_exit_row(overlay: &mut Overlay) {
        use crate::bigpicture::steam_skin_overlay::{OverlayFocusTarget, OverlayMenuItem};
        let state = fixture_stop_state();
        let stamp = OverlayStopStamp::current(&state, (1, 1));
        overlay.steam_drawer_focus = OverlayFocusTarget::MenuItem(OverlayMenuItem::ExitGame);
        let route = GameStopReview::capture_with_info(&state, 570).expect("current source route");
        overlay.open_stop_review(570, stamp, route);
        assert!(overlay.open);
        assert_eq!(overlay.steam_drawer_focus, OverlayFocusTarget::MenuItem(OverlayMenuItem::ExitGame));
        assert_eq!(overlay.confirm_stop.as_ref().map(|p| (p.game.0, p.focus)), Some((570, ConfirmStopChoice::Cancel)));
    }

    fn confirm_fixture(overlay: &mut Overlay, input: ConfirmStopInput) -> Option<Command> {
        let state = fixture_stop_state();
        overlay.handle_confirm_stop(input, OverlayStopStamp::current(&state, (1, 1)), &state)
    }

    #[test]
    fn w32_overlay_stop_retires_old_review_on_same_app_relaunch_or_scope_loss() {
        let mut overlay = running_stop_overlay();
        for (login, instance, owner, revision) in [(2, 1, 7, 1), (1, 2, 7, 1), (1, 1, 8, 1), (1, 1, 7, 2)] {
            enter_exit_row(&mut overlay);
            let mut state = fixture_stop_state();
            state.steam_id = owner;
            state.playing_revision = revision;
            let stamp = OverlayStopStamp::current(&state, (login, instance));
            assert!(overlay.handle_confirm_stop(ConfirmStopInput::Click(ConfirmStopChoice::Stop), stamp, &state).is_none());
            assert!(overlay.confirm_stop.is_none());
        }
        enter_exit_row(&mut overlay);
        let (app, opened) = overlay.game.unwrap();
        overlay.game = Some((app, opened + std::time::Duration::from_secs(1)));
        assert!(confirm_fixture(&mut overlay, ConfirmStopInput::Click(ConfirmStopChoice::Stop)).is_none());
    }

    #[test]
    fn w32_reviewed_stop_never_rebinds_or_falls_back_to_legacy() {
        type Route = GameStopReview<u64>;
        assert!(Route::capture_route(true, None).is_none());
        let original = Route::capture_route(true, Some(48)).unwrap();
        assert!(original.matches_route(true, Some(48)));
        assert!(original.matches_route(false, Some(48)));
        assert!(!original.matches_route(true, Some(49)));
        assert!(!original.matches_route(true, None));
        assert!(!original.matches_route(false, None));
        let legacy = Route::capture_route(false, None).unwrap();
        assert!(legacy.matches_route(false, None));
        assert!(!legacy.matches_route(true, None));
        assert!(!legacy.matches_route(false, Some(49)));
        let unavailable = Route::Informational { submitted: false, receipt: None };
        let sent = Route::Informational { submitted: true, receipt: Some(StopReadbackIdentity(48)) };
        assert!(unavailable.matches_route(true, None));
        assert!(sent.matches_route(true, Some(49)));
        assert!(!sent.matches_route(false, None));
        let state = client::State::default();
        assert!(GameStopReview::Informational { submitted: true, receipt: None }.command(&state, 48).is_none());
    }

    #[test]
    fn w51_reviewed_route_consumes_only_original_authority_and_never_equates_dispatch_with_exit() {
        // Same production consume helper as menu and overlay. Actor tickets
        // are opaque outside client; scalars are isolated comparison-only
        // witnesses, never construct or send a real client command.
        type Route = GameStopReview<u64>;
        let mut reviewed = Route::capture_route(true, Some(48)).unwrap();
        assert_eq!(reviewed.take_dispatch(true, None), None); // expired
        assert_eq!(reviewed.take_dispatch(true, Some(49)), None); // same app, new launch
        assert_eq!(reviewed, Route::Reviewed(48));
        assert_eq!(reviewed.take_dispatch(true, Some(48)), Some(Route::Reviewed(48)));
        assert_eq!(reviewed, Route::Informational { submitted: true, receipt: Some(StopReadbackIdentity(48)) });
        for live in [Some(48), Some(49), None] {
            assert_eq!(reviewed.take_dispatch(true, live), None);
        }
        let mut unverified = Route::Informational { submitted: false, receipt: None };
        assert_eq!(unverified.take_dispatch(true, Some(48)), None);
        let mut legacy = Route::capture_route(false, None).unwrap();
        assert_eq!(legacy.take_dispatch(true, None), None);
        assert_eq!(legacy.take_dispatch(true, Some(48)), None);
        assert_eq!(legacy.take_dispatch(false, None), Some(Route::Legacy));
        let state = fixture_stop_state();
        assert_eq!(state.playing, Some(570));
        assert_eq!(state.game_exit_status(570), client::GameExitStatus::Unavailable);
        assert_ne!(GameStopReview::status_text(&state, 570, true), t!("Exiting game..."));
    }

    #[test]
    fn w52_exit_closing_clock_requires_current_actor_ticket_and_exact_monotonic_identity() {
        use client::GameExitStatus::*;
        let start = Instant::now();
        let stamp = OverlayStopStamp::current(&fixture_stop_state(), (3, 4));
        let a = closing_binding(Closing, Some(48_u64), stamp, 570).unwrap();
        let mut clock = None;
        // No dispatch or missing actor outcome can start the observation.
        assert_eq!(closing_binding(Closing, None::<u64>, stamp, 570), None);
        for status in [Available, Unavailable, Rejected, Failed] {
            assert_eq!(closing_binding(status, Some(48_u64), stamp, 570), None);
        }
        assert_eq!(observe_stop_closing(&mut clock, None, start), None);
        assert_eq!(observe_stop_closing(&mut clock, Some(a), start), Some(Duration::from_secs(60)));
        let just_before = start + Duration::from_millis(59_999);
        assert_eq!(observe_stop_closing(&mut clock, Some(a), just_before), Some(Duration::from_millis(1)));
        assert_eq!(observe_stop_closing(&mut clock, Some(a), just_before), Some(Duration::from_millis(1)));
        assert_eq!(observe_stop_closing(&mut clock, Some(a), start + Duration::from_secs(60)), Some(Duration::ZERO));
        assert_eq!(observe_stop_closing(&mut clock, Some(a), start + Duration::from_secs(120)), Some(Duration::ZERO));

        let changed = [
            StopClosingBinding { ticket: 49, stamp },
            StopClosingBinding { ticket: 48, stamp: OverlayStopStamp { owner: 8, ..stamp } },
            StopClosingBinding { ticket: 48, stamp: OverlayStopStamp { launch: 10, ..stamp } },
            StopClosingBinding { ticket: 48, stamp: OverlayStopStamp { revision: 2, ..stamp } },
            StopClosingBinding { ticket: 48, stamp: OverlayStopStamp { login: 4, ..stamp } },
            StopClosingBinding { ticket: 48, stamp: OverlayStopStamp { instance: 5, ..stamp } },
            StopClosingBinding { ticket: 48, stamp: OverlayStopStamp { playing: Some(571), ..stamp } },
        ];
        for binding in changed {
            let mut clock = Some(StopClosingClock { binding: a, first: start });
            assert_eq!(observe_stop_closing(&mut clock, Some(binding), start + Duration::from_secs(121)),
                Some(Duration::from_secs(60)));
            assert_eq!(observe_stop_closing(&mut clock, Some(a), start + Duration::from_secs(122)),
                Some(Duration::from_secs(60)), "an observed replacement cannot resurrect the old wait");
        }
        for invalid in [
            OverlayStopStamp { owner: 0, ..stamp }, OverlayStopStamp { launch: 0, ..stamp },
            OverlayStopStamp { revision: 0, ..stamp }, OverlayStopStamp { login: 0, ..stamp },
            OverlayStopStamp { instance: 0, ..stamp }, OverlayStopStamp { playing: None, ..stamp },
        ] {
            assert_eq!(closing_binding(Closing, Some(48_u64), invalid, 570), None);
        }
        // A true lifecycle loss is no longer a Closing projection, even if
        // an old local ticket remained. Failure/refusal is not a timeout.
        for status in [Failed, Rejected, Unavailable] {
            let mut clock = Some(StopClosingClock { binding: a, first: start });
            let none = closing_binding(status, Some(48_u64), stamp, 570);
            assert_eq!(observe_stop_closing(&mut clock, none, start + Duration::from_secs(180)), None);
            assert!(clock.is_none());
        }
        let mut reversed = Some(StopClosingClock { binding: a, first: start + Duration::from_secs(5) });
        assert_eq!(observe_stop_closing(&mut reversed, Some(a), start), Some(Duration::from_secs(60)));
    }

    #[test]
    fn w52_exit_closing_unconfirmed_is_read_only_and_terminal_receipts_have_priority() {
        use client::GameExitStatus::*;
        type Route = GameStopReview<u64>;
        let mut route = Route::capture_route(true, Some(48)).unwrap();
        assert_eq!(route.take_dispatch(true, Some(48)), Some(Route::Reviewed(48)));
        assert_eq!(route, Route::Informational { submitted: true, receipt: Some(StopReadbackIdentity(48)) });
        for status in [Closing, Rejected, Failed] {
            assert_eq!(status_for_stop_route(status, Some(48), Some(route)), (status, true));
            assert_eq!(status_for_stop_route(status, Some(49), Some(route)), (Available, true));
        }
        assert_eq!(status_for_stop_route(Unavailable, None, Some(route)), (Available, true));
        let info = Route::Informational { submitted: false, receipt: Some(StopReadbackIdentity(48)) };
        assert_eq!(status_for_stop_route(Closing, Some(49), Some(info)), (Unavailable, false));
        assert_eq!(stop_status_label(Closing, true, false, false), t!("Exiting game..."));
        assert_eq!(stop_status_label(Closing, true, true, false),
            t!("Exit not yet confirmed. The game may still be running."));
        assert_eq!(stop_status_label(Closing, true, true, true), t!("Exit request sent; not yet confirmed."));
        assert_eq!(stop_status_label(Failed, true, true, false),
            t!("Could not close the game. Exit from inside the game."));
        assert_eq!(stop_status_label(Rejected, true, true, false),
            t!("Exit request was refused. Exit from inside the game."));
        assert_eq!(stop_status_label(Unavailable, false, true, false), t!("Exit from inside the game."));
        for live in [Some(48), Some(49), None] {
            assert_eq!(route.take_dispatch(true, live), None, "no elapsed time reopens authority");
        }
    }

    #[test]
    fn w52_exit_readback_waits_for_fresh_visible_neutral_frame() {
        let mut presented = None;
        assert!(!exit_readback_back_ready(&mut presented, 10, 10, true, true, true, true));
        // A release/repeat carried across the review transition is not neutral.
        assert!(!exit_readback_back_ready(&mut presented, 11, 10, true, true, true, false));
        assert_eq!(presented, None);
        assert!(!exit_readback_back_ready(&mut presented, 12, 10, true, true, true, true));
        assert_eq!(presented, Some(12));
        // A second paint pass cannot spend the same input edge.
        assert!(!exit_readback_back_ready(&mut presented, 12, 10, false, true, true, true));
        assert_eq!(presented, Some(12));
        assert!(exit_readback_back_ready(&mut presented, 13, 10, true, true, true, false));
        assert!(!exit_readback_back_ready(&mut presented, 14, 10, true, true, false, false));
        assert_eq!(presented, None);
        assert!(!exit_readback_back_ready(&mut presented, 15, 10, true, false, true, true));
        assert!(!exit_readback_back_ready(&mut presented, 16, 10, true, true, true, false));
        assert!(!exit_readback_back_ready(&mut presented, 17, 10, true, true, true, true));
        assert!(exit_readback_back_ready(&mut presented, 18, 10, true, true, true, false));
    }

    #[test]
    fn w53_overlay_exit_readback_dismissal_owns_only_its_frame_and_viewport() {
        use crate::bigpicture::steam_skin_overlay::{OverlayFocusTarget, OverlayMenuItem};

        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        ctx.options_mut(|opts| opts.max_passes = 2.try_into().unwrap());
        let state = fixture_stop_state();
        let stamp = OverlayStopStamp::current(&state, (1, 1));
        let mut overlay = running_stop_overlay();
        // The informational UI does not carry a stop ticket. On platforms
        // without this native route, still exercise its real Back/marker entry.
        overlay.open_stop_review(570, stamp, GameStopReview::Informational {
            submitted: false,
            receipt: None,
        });
        let exit = OverlayFocusTarget::MenuItem(OverlayMenuItem::ExitGame);
        overlay.steam_drawer_focus = exit;
        assert!(overlay.confirm_stop.is_some());

        let mut passes = 0;
        let mut dismissed_frame = None;
        let mut out = ctx.run_ui(Default::default(), |ui| {
            let ctx = ui.ctx();
            let frame = ctx.cumulative_frame_nr();
            passes += 1;
            if ctx.current_pass_index() == 0 {
                assert!(!confirm_stop_dismissed_in_frame(ctx, frame));
                dismiss_exit_readback(&mut overlay, ctx, stamp, &state, frame);
                dismissed_frame = Some(frame);
                ctx.request_discard("replay after the Exit readback Back edge");
            }
            assert_eq!(dismissed_frame, Some(frame));
            assert!(confirm_stop_dismissed_in_frame(ctx, frame));
            assert!(overlay.confirm_stop.is_none());
            assert!(overlay.open);
            assert_eq!(overlay.steam_drawer_focus, exit);
        });
        textures.finish(&mut out);
        assert_eq!(passes, 2, "the dismiss marker must survive a same-frame layout rerun");

        let other_viewport = egui::ViewportId::from_hash_of("w53-other-exit-readback");
        let mut raw = egui::RawInput { viewport_id: other_viewport, ..Default::default() };
        raw.viewports.entry(other_viewport).or_default();
        let mut out = ctx.run_ui(raw, |ui| {
            assert_eq!(ui.ctx().viewport_id(), other_viewport);
            assert!(!confirm_stop_dismissed_in_frame(ui.ctx(), dismissed_frame.unwrap()));
        });
        textures.finish(&mut out);

        let mut out = ctx.run_ui(Default::default(), |ui| {
            let ctx = ui.ctx();
            let frame = ctx.cumulative_frame_nr();
            assert!(frame > dismissed_frame.unwrap());
            assert!(!confirm_stop_dismissed_in_frame(ctx, frame));
            assert!(overlay.open);
        });
        textures.finish(&mut out);
    }

    #[test]
    fn confirm_stop_default_accept_and_back_only_dismiss_the_prompt() {
        use crate::bigpicture::steam_skin_overlay::{OverlayFocusTarget, OverlayMenuItem};
        let mut overlay = running_stop_overlay();
        for keycode in [Key::Enter, Key::Escape, Key::BrowserBack] {
            enter_exit_row(&mut overlay);
            if keycode != Key::Enter {
                assert!(confirm_fixture(&mut overlay, ConfirmStopInput::Select(ConfirmStopChoice::Stop)).is_none());
            }
            let mut events = vec![key(keycode, false)];
            let input = take_confirm_stop_key(&mut events).unwrap();
            assert!(events.is_empty()); // no second back on the overlay or the game
            assert!(confirm_fixture(&mut overlay, input).is_none());
            assert!(overlay.confirm_stop.is_none());
            assert!(overlay.open);
            assert_eq!(overlay.steam_drawer_focus, OverlayFocusTarget::MenuItem(OverlayMenuItem::ExitGame));
        }
    }

    #[test]
    fn confirm_stop_right_then_fresh_accept_emits_exactly_once() {
        let mut overlay = running_stop_overlay();
        enter_exit_row(&mut overlay);
        let mut same_batch = vec![key(Key::ArrowRight, false), key(Key::Enter, false)];
        let select = take_confirm_stop_key(&mut same_batch).unwrap();
        assert!(same_batch.is_empty());
        assert!(confirm_fixture(&mut overlay, select).is_none());
        let state = fixture_stop_state();
        let native = GameStopReview::native_ticket_required(&state, 570);
        let prompt = overlay.confirm_stop.as_ref().expect("selection cannot close the prompt");
        assert_eq!(prompt.focus, if native { ConfirmStopChoice::Cancel } else { ConfirmStopChoice::Stop });
        assert_eq!(prompt.route.information(), native.then_some(false));
        assert!(take_confirm_stop_key(&mut vec![key(Key::Enter, true)]).is_none());
        let accept = take_confirm_stop_key(&mut vec![key(Key::Enter, false)]).unwrap();
        let command = confirm_fixture(&mut overlay, accept);
        if native {
            assert!(command.is_none(), "unverified native game only offers Back");
            assert_eq!(state.game_exit_status(570), client::GameExitStatus::Unavailable);
        } else {
            assert!(matches!(command, Some(Command::StopGame { app_id: 570 })));
        }
        assert_eq!(state.playing, Some(570));
        assert!(overlay.confirm_stop.is_none());
        assert!(confirm_fixture(&mut overlay, accept).is_none());
        assert!(confirm_fixture(&mut overlay, ConfirmStopInput::Click(ConfirmStopChoice::Stop)).is_none());
    }

    #[test]
    fn confirm_stop_explicit_pointer_target_and_stale_game_guard() {
        let mut overlay = running_stop_overlay();
        enter_exit_row(&mut overlay);
        assert!(confirm_fixture(&mut overlay, ConfirmStopInput::Click(ConfirmStopChoice::Cancel)).is_none());
        assert!(overlay.open);
        enter_exit_row(&mut overlay);
        let stop = ConfirmStopInput::Click(ConfirmStopChoice::Stop);
        let state = fixture_stop_state();
        let command = confirm_fixture(&mut overlay, stop);
        if GameStopReview::native_ticket_required(&state, 570) {
            assert!(command.is_none());
            assert_eq!(overlay.confirm_stop.as_ref().unwrap().route.information(), Some(false));
            assert_eq!(overlay.confirm_stop.as_ref().unwrap().focus, ConfirmStopChoice::Cancel);
            assert!(confirm_fixture(&mut overlay, stop).is_none());
            assert!(confirm_fixture(&mut overlay, ConfirmStopInput::Back).is_none());
        } else {
            assert!(matches!(command, Some(Command::StopGame { app_id: 570 })));
            assert!(confirm_fixture(&mut overlay, stop).is_none());
        }
        assert!(overlay.confirm_stop.is_none());
        enter_exit_row(&mut overlay);
        overlay.game = Some((42, Instant::now()));
        assert!(confirm_fixture(&mut overlay, stop).is_none());
        assert!(overlay.confirm_stop.is_none());
    }

    #[test]
    fn back_prevents_chat_and_page_submit_in_either_order() {
        for order in [[Key::Enter, Key::Escape], [Key::BrowserBack, Key::Enter]] {
            let mut events = order.map(|k| key(k, false)).to_vec();
            assert!(!prepare_overlay_return(&mut events, true, false));
            assert!(matches!(events.as_slice(), [egui::Event::Key { key: Key::Escape, .. }]));
        }
        let mut text = vec![key(Key::B, false), key(Key::Enter, false)];
        assert!(!prepare_overlay_return(&mut text, true, false));
        assert_eq!(text.len(), 2);
    }

    #[test]
    fn shift_tab_has_one_owner_and_repeat_is_not_back() {
        for local in [true, false] {
            let mut events = vec![key(Key::Tab, false)];
            assert_eq!(prepare_overlay_return(&mut events, local, false), local);
            assert!(events.is_empty());
            events.extend([key(Key::Escape, false), key(Key::Tab, false), key(Key::Enter, false)]);
            assert_eq!(prepare_overlay_return(&mut events, local, false), local);
            assert!(events.is_empty());
        }
        let mut events = vec![key(Key::Escape, true), key(Key::Tab, true)];
        assert!(!prepare_overlay_return(&mut events, true, false));
        assert!(events.is_empty());
        events.extend([key(Key::BrowserBack, false), key(Key::Escape, false)]);
        assert!(!prepare_overlay_return(&mut events, true, false));
        assert_eq!(events.len(), 1);
    }

    #[test]
    fn returning_to_game_drops_editor_focus_and_popup() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let mut out = ctx.run_ui(Default::default(), |ui| {
            let id = egui::Id::unique("overlay-draft");
            ui.memory_mut(|m| m.request_focus(id));
            egui::Popup::open_id(ui.ctx(), id);
            release_overlay_focus(ui.ctx(), false);
            assert!(!ui.memory(|m| m.has_focus(id)));
            assert!(egui::Popup::is_any_open(ui.ctx()));
            release_overlay_focus(ui.ctx(), true);
            assert!(!egui::Popup::is_any_open(ui.ctx()));
        });
        textures.finish(&mut out);
    }

    #[test]
    fn page_close_keeps_background_selection_and_picks_neighbor() {
        let mut pages = (1..=5).map(|id| PageTab { id, page: String::new(), arg: None }).collect();
        let mut selected = Some(2);
        for (close, expected) in [
            (1, Some(2)), (2, Some(3)), (2, Some(3)), (3, Some(4)), (4, Some(5)), (5, None),
        ] {
            close_page_tab(&mut pages, &mut selected, close);
            assert_eq!(selected, expected);
        }
    }

    #[test]
    fn previous_page_does_not_toggle_and_yields_to_back() {
        let pages = [3, 8, 10].map(|id| PageTab { id, page: String::new(), arg: None });
        assert_eq!(neighboring_page(&pages, 3, true), Some(10));
        assert_eq!(neighboring_page(&pages, 10, false), Some(3));
        assert_eq!(neighboring_page(&[], 3, true), None);
        let mut previous = key(Key::Tab, false);
        if let egui::Event::Key { modifiers, .. } = &mut previous {
            modifiers.ctrl = true;
            modifiers.command = true;
        }
        let mut events = vec![previous.clone()];
        assert!(!prepare_overlay_return(&mut events, true, false));
        assert_eq!(page_cycle(&mut events), Some(true));
        assert_eq!(page_cycle(&mut events), None);
        let mut events = vec![previous, key(Key::Escape, false)];
        assert!(!prepare_overlay_return(&mut events, true, false));
        assert_eq!(page_cycle(&mut events), None);
    }

    #[test]
    fn pinned_chat_ignores_final_submit_but_preserves_releases() {
        let mut release = key(Key::Enter, false);
        if let egui::Event::Key { pressed, .. } = &mut release {
            *pressed = false;
        }
        let mut events = vec![
            key(Key::Enter, false), egui::Event::Text("fixture".into()),
            egui::Event::Paste("fixture".into()), egui::Event::Copy, egui::Event::Cut,
            release, egui::Event::WindowFocused(false),
        ];
        discard_passive_keys(&mut events, false);
        assert!(matches!(events.as_slice(), [
            egui::Event::Key { pressed: false, .. }, egui::Event::WindowFocused(false),
        ]));
    }

    #[test]
    fn overlay_focus_handoff_preserves_only_new_commands() {
        use egui::Event;
        let mut events = vec![
            key(Key::Enter, false), Event::WindowFocused(false), Event::WindowFocused(true),
            key(Key::BrowserBack, false), Event::WindowFocused(false), Event::Cut,
            Event::WindowFocused(true), Event::Text("b".into()), key(Key::Escape, false),
        ];
        discard_passive_keys(&mut events, true);
        assert!(matches!(events.as_slice(), [
            Event::WindowFocused(false), Event::WindowFocused(true),
            Event::WindowFocused(false), Event::WindowFocused(true),
            Event::Text(s), Event::Key { key: Key::Escape, .. },
        ] if s == "b"));
        let mut unfocused = vec![key(Key::Enter, false), Event::Paste("old".into())];
        discard_passive_keys(&mut unfocused, false);
        assert!(unfocused.is_empty());
    }

    #[test]
    fn nested_back_is_consumed_once_before_overlay_exit() {
        for (nested, child_consumed, close) in [(true, false, false), (false, true, false), (false, false, true)] {
            let ctx = egui::Context::default();
            let mut textures = crate::test_textures::FrameTextures::default();
            let input = egui::RawInput {
                events: vec![key(Key::BrowserBack, false), key(Key::Escape, false)],
                ..Default::default()
            };
            let mut out = ctx.run_ui(input, |ui| {
                if ui.ctx().current_pass_index() != 0 { return; }
                ui.input_mut(|i| prepare_overlay_return(&mut i.events, true, false));
                if child_consumed {
                    assert!(ui.input_mut(|i| i.consume_key(egui::Modifiers::NONE, Key::Escape)));
                }
                assert_eq!(take_overlay_back(ui.ctx(), nested), close);
                assert!(!take_overlay_back(ui.ctx(), false));
            });
            textures.finish(&mut out);
        }
    }
}

#[cfg(test)]
mod overlay_page_tests {
    use super::*;
    use super::overlay_return_tests::enter_exit_row;

    #[test]
    fn picker_keeps_registered_order_without_hidden_targets() {
        use extensions::PageSpec;
        let pages = [
            PageSpec::new("one", "First", "").main(),
            PageSpec::new("internal", "Requires a target", "").hidden(),
            PageSpec::new("two", "Second", ""),
            PageSpec::new("", "Missing", ""),
            PageSpec::new("empty", "  ", ""),
        ];
        let ids = page_choices(&pages).map(|p| p.id.as_str()).collect::<Vec<_>>();
        assert_eq!(ids, ["one", "two"]);
        assert!(page_choices(&[]).next().is_none());
    }

    #[test]
    fn narrow_toolbar_reserves_exit_even_with_long_labels() {
        for width in [480.0, 640.0, 800.0, 960.0, 1280.0, 1920.0] {
            for (game, count) in [(true, 9.0), (false, 2.0)] {
                let (side, cell) = strip_lanes(width, game);
                assert!(side - (side * 0.1).min(24.0) - 6.0 >= 40.0);
                assert!(count * cell + (count - 1.0) * 6.0 <= width - 2.0 * side);
            }
        }
    }

    #[test]
    fn active_pages_leave_the_return_strip_accessible() {
        for height in [180.0, 240.0, 360.0, 720.0, 1080.0] {
            let screen = Rect::from_min_size(pos2(11.0, 17.0), vec2(640.0, height));
            let bounds = page_panel_bounds(screen);
            assert_eq!(bounds.left(), screen.left());
            assert_eq!(bounds.max, screen.max);
            assert!(bounds.height() >= 160.0);
            if height >= 240.0 {
                assert_eq!(bounds.top(), screen.top() + STRIP);
            }
        }
    }

    #[test]
    fn link_enter_excludes_repeat_blur_and_ime_commit() {
        let enter = egui::Event::Key {
            key: Key::Enter, pressed: true, repeat: false, physical_key: None, modifiers: egui::Modifiers::NONE,
        };
        assert!(page_link_enter(std::slice::from_ref(&enter)));
        assert!(!page_link_enter(&[enter.clone(), egui::Event::WindowFocused(false)]));
        assert!(!page_link_enter(&[egui::Event::Ime(egui::ImeEvent::Commit("合成".into())), enter.clone()]));
        let mut repeat = enter;
        if let egui::Event::Key { repeat, .. } = &mut repeat { *repeat = true; }
        assert!(!page_link_enter(&[repeat]));
    }

    #[test]
    fn picker_draws_only_visible_page_titles_without_navigating() {
        let pages = [
            extensions::PageSpec::new("visible", "Visible fixture", "").main(),
            extensions::PageSpec::new("hidden", "Hidden fixture", "").hidden(),
        ];
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let raw = egui::RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(260.0, 200.0))),
            ..Default::default()
        };
        let mut out = ctx.run_ui(raw, |ui| {
            assert_eq!(overlay_page_picker(ui, &Theme::default(), &pages), None);
        });
        textures.finish(&mut out);
        let texts: Vec<_> = out.shapes.iter().filter_map(|shape| match &shape.shape {
            egui::Shape::Text(t) => Some(t.galley.job.text.as_str()),
            _ => None,
        }).collect();
        assert!(texts.contains(&"Visible fixture"));
        assert!(!texts.contains(&"Hidden fixture"));
    }

    #[test]
    fn rendered_strip_buttons_leave_exit_lane_clear() {
        let theme = Theme::default();
        for width in [480.0, 960.0, 1280.0] {
            let ctx = egui::Context::default();
            let mut textures = crate::test_textures::FrameTextures::default();
            let screen = Rect::from_min_size(Pos2::ZERO, vec2(width, 160.0));
            let raw = egui::RawInput { screen_rect: Some(screen), ..Default::default() };
            let (side, cell) = strip_lanes(width, true);
            let mid = screen.shrink2(vec2(side, 0.0));
            let mut out = ctx.run_ui(raw, |ui| {
                let mut row = ui.new_child(egui::UiBuilder::new().max_rect(mid).layout(Layout::left_to_right(Align::Center)));
                row.spacing_mut().item_spacing.x = 6.0;
                for _ in 0..9 {
                    let response = strip_button(&mut row, &theme, "", "An exceptionally long title", false, 0, cell);
                    assert!(response.rect.right() <= mid.right() + 0.5);
                }
            });
            textures.finish(&mut out);
        }
    }

    #[test]
    fn pasted_link_editor_isolated_across_account_and_game_boundaries() {
        let a = link_editor_id(1);
        let b = link_editor_id(2);
        assert_ne!(a, b);
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let mut out = ctx.run_ui(Default::default(), |ui| {
            ui.memory_mut(|m| m.request_focus(a));
            assert!(!ui.memory(|m| m.has_focus(b)));
        });
        textures.finish(&mut out);
    }

    #[test]
    fn standalone_sampler_requires_visible_detail_and_matching_renderer() {
        use crate::bigpicture::perf_hud_layout::PerfOverlayLevel as Level;
        for level in Level::ALL {
            let yes = matches!(level, Level::DetailVertical | Level::FullVertical);
            assert_eq!(standalone_scope(level, true, Some((7, 9)), Some(7)), yes.then_some((7, 9)));
            assert_eq!(standalone_scope(level, false, Some((7, 9)), Some(7)), None);
            assert_eq!(standalone_scope(level, true, Some((7, 9)), Some(8)), None);
            assert_eq!(standalone_scope(level, true, None, Some(7)), None);
        }
    }

    #[test]
    fn w35_native_hud_basic_levels_only_admit_same_title_report_reads() {
        let key = ManagedGameHudKey { app_id: 7, launch_revision: 9, output_generation: 2 };
        for level in PerfOverlayLevel::ALL {
            let basic = matches!(level, PerfOverlayLevel::FpsOnly | PerfOverlayLevel::HorizontalBar);
            assert_eq!(basic_standalone_report_scope(level, true, key, Some(7)), basic.then_some((7, 9)));
            assert_eq!(basic_standalone_report_scope(level, false, key, Some(7)), None);
            assert_eq!(basic_standalone_report_scope(level, true, key, Some(8)), None);
            assert_eq!(basic_standalone_report_scope(level, true, key, None), None);
            for invalid in [ManagedGameHudKey { launch_revision: 0, ..key },
                ManagedGameHudKey { output_generation: 0, ..key }] {
                assert_eq!(basic_standalone_report_scope(level, true, invalid, Some(7)), None);
            }
            if basic {
                assert_eq!(standalone_scope(level, true, Some((7, 9)), Some(7)), None);
            }
        }
    }

    #[test]
    fn perf_hud_snapshot_populates_frametime_and_renders_all_levels() {
        use crate::bigpicture::perf_hud_layout::{
            FrametimeRing, HudCorner, PerfOverlayLevel, paint_perf_hud_current_locale,
        };
        let mut ring = FrametimeRing::new(8);
        ring.push(16.67);
        ring.push(16.5);
        let snap = perf_hud_snapshot_for_overlay(Some(60), &ring, Some(82.0), true,
            crate::bigpicture::quick_access::framegen_status::StandaloneMetrics {
                output_fps: Some(105.0), generated: Some(5), direct: Some(false),
            });
        assert_eq!((snap.framegen_output_fps, snap.generated_frames, snap.direct_scanout),
            (Some(105.0), Some(5), Some(false)));
        assert_eq!(snap.native_fps, Some(60.0));
        assert_eq!(snap.frametime_ms, Some(16.5)); // The latest true interval, not 1000/FPS.
        assert_eq!(snap.frametime_history.len(), 2);
        assert_eq!(snap.battery_percent, Some(82.0));

        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let vp = Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 720.0));
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(vp), ..Default::default() }, |ui| {
            for level in PerfOverlayLevel::ALL {
                let res = paint_perf_hud_current_locale(ui.ctx(), level, &snap, HudCorner::TopLeft);
                assert_eq!(res.is_some(), level.is_visible());
            }
        });
        textures.finish(&mut out);
    }

    #[test]
    fn w52_native_layer_measured_l4_draw_has_real_range_without_hook_or_rate_estimate() {
        use crate::bigpicture::perf_hud_layout::{FrametimeRing,HudCorner,paint_perf_hud_for_managed_game};
        use crate::bigpicture::quick_access::framegen_status::StandaloneMetrics;
        let mut intervals=FrametimeRing::default();
        for ms in [8.0,24.0,10.0] { intervals.push(ms); }
        let metrics=StandaloneMetrics { output_fps:Some(120.0),generated:None,direct:Some(false) };
        let native=native_layer_hud_snapshot(PerfOverlayLevel::FullVertical, Some(&intervals),None,metrics);
        assert_eq!(native.native_fps,None);
        assert_eq!(native.sanitized_frametime_ms(),Some(10.0));
        assert_eq!(native.scanout_mode.as_deref(),Some("Composited"));
        assert_eq!(native.frametime_history.stats().unwrap().avg_ms,14.0);
        let ctx=egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        for visible in [true,false] {
            let optional=visible.then_some(&intervals);
            let snap=native_layer_hud_snapshot(PerfOverlayLevel::FullVertical,optional,None,metrics);
            let mut plotted=None;
            let mut out=ctx.run_ui(egui::RawInput {
                screen_rect:Some(Rect::from_min_size(Pos2::ZERO,vec2(1920.0,1080.0))),
                ..Default::default()
            },|ui| {
                plotted=paint_perf_hud_for_managed_game(ui.ctx(),PerfOverlayLevel::FullVertical,
                    &snap,HudCorner::TopLeft,(7,9)).and_then(|layout| layout.sparkline_rect);
            });
            textures.finish(&mut out);
            assert_eq!(plotted.is_some(),visible);
            assert_eq!(snap.frametime_history.len(),if visible {3} else {0});
        }
        for lvl in PerfOverlayLevel::ALL.into_iter().filter(|l| *l!=PerfOverlayLevel::FullVertical) {
            assert!(native_layer_hud_snapshot(lvl,Some(&intervals),None,metrics).frametime_history.is_empty());
        }
    }

    #[test]
    fn w35_hook_fps_window_does_not_create_l4_frame_statistics() {
        use crate::bigpicture::perf_hud_layout::{compute_perf_hud_layout, paint_perf_hud_for_managed_game, FrametimeRing, HudCorner, HudLocale};
        let avg = perf_hud_snapshot_for_overlay(Some(60), &Default::default(), None, true, Default::default());
        assert_eq!(avg.native_fps, Some(60.0));
        assert_eq!(avg.sanitized_frametime_ms(), None);
        assert!(avg.frametime_history.stats().is_none());
        assert_eq!(avg.frametime_history.len(), 0);
        let viewport = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0));
        let full = compute_perf_hud_layout(
            PerfOverlayLevel::FullVertical, &avg, viewport, HudCorner::TopLeft, HudLocale::En,
        ).unwrap();
        // W45 releases unused plot space when there are no admitted frame
        // intervals. The hook supplies an FPS window, not a sample history.
        assert!(full.sparkline_rect.is_none());
        assert!(full.rows.iter().flat_map(|row| &row.segments)
            .any(|segment| segment.label == "FT Range" && segment.value == "--"));

        // Keep the positive L4 sparkline contract for actual intervals,
        // including the rendered stroke, no synthetic samples from the FPS
        // estimate, and true min/avg/max units.
        let mut history = FrametimeRing::new(8);
        for ms in [12.0, 18.0, 24.0] { history.push(ms); }
        let measured = perf_hud_snapshot_for_overlay(Some(60), &history, None, true, Default::default());
        assert_eq!(measured.native_fps, Some(60.0));
        assert_eq!(measured.sanitized_frametime_ms(), Some(24.0));
        assert_eq!(measured.frametime_history.len(), 3);
        let stats = measured.frametime_history.stats().unwrap();
        assert_eq!((stats.min_ms, stats.avg_ms, stats.max_ms), (12.0, 18.0, 24.0));
        let with_plot = compute_perf_hud_layout(
            PerfOverlayLevel::FullVertical, &measured, viewport, HudCorner::TopLeft, HudLocale::En,
        ).unwrap();
        assert!(with_plot.sparkline_rect.is_some());
        assert!(with_plot.panel_rect.height() > full.panel_rect.height());
        assert!(with_plot.rows.iter().flat_map(|row| &row.segments)
            .any(|segment| segment.label == "FT Range" && segment.value == "12.0/18.0/24.0 ms"));
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let mut painted_plot = None;
        let mut frame = ctx.run_ui(egui::RawInput { screen_rect: Some(viewport), ..Default::default() }, |ui| {
            painted_plot = paint_perf_hud_for_managed_game(ui.ctx(), PerfOverlayLevel::FullVertical, &measured, HudCorner::TopLeft, (77, 3))
                .and_then(|layout| layout.sparkline_rect);
        });
        textures.finish(&mut frame);
        let plotted = painted_plot.expect("real measured frame history retains the painted graph");
        fn real_trace(shape: &egui::Shape, clip: Rect, plot: Rect) -> bool {
            match shape {
                egui::Shape::Path(path) => path.points.len() == 3
                    && path.stroke.color == egui::epaint::ColorMode::Solid(egui::Color32::from_rgb(104, 224, 146))
                    && path.points.iter().all(|p| plot.contains(*p) && clip.expand(0.01).contains(*p)),
                egui::Shape::Vec(shapes) => shapes.iter().any(|s| real_trace(s, clip, plot)),
                _ => false,
            }
        }
        assert!(frame.shapes.iter().any(|shape| real_trace(&shape.shape, shape.clip_rect, plotted)));
    }

    #[test]
    fn request_screenshot_queues_even_without_active_game() {
        let ctx = egui::Context::default();
        let mut overlay = Overlay::new(&ctx);
        assert!(overlay.game.is_none());
        assert!(!overlay.take_shot_requested);
        overlay.request_screenshot();
        assert!(overlay.take_shot_requested);
    }

    #[test]
    fn compositor_repaint_only_wakes_once_and_preserves_pending_input_and_screenshots() {
        use crate::bigpicture::input::Press;
        for pending_shot in [false,true] {
            let shot = AtomicBool::new(pending_shot);
            let before = vec![Press::Guide; MAX_QUEUED_SWAY_PRESSES];
            let queue = std::sync::Mutex::new(before.clone());
            let mut wakes = 0;
            for (kind, body) in [
                (SWAY_BINDING_EVENT, br#"{"change":"run","binding":{"command":"nop aurora-repaint"}}"#.as_slice()),
                (SWAY_BINDING_EVENT, br#"{"first":false,"payload":"aurora-repaint"}"#),
                (SWAY_TICK_EVENT, br#"{"first":true,"payload":"aurora-repaint"}"#),
                (SWAY_TICK_EVENT, br#"{"first":false,"payload":"aurora-repaint "}"#),
                (99, br#"{"first":false,"payload":"aurora-repaint"}"#),
            ] { handle_sway_ipc_event(kind, body, &shot, &queue, || wakes += 1); }
            assert_eq!(wakes, 0);
            handle_sway_ipc_event(SWAY_TICK_EVENT, br#"{"first":false,"payload":"aurora-repaint"}"#,
                &shot, &queue, || wakes += 1);
            assert_eq!(wakes, 1);
            assert_eq!(*queue.lock().unwrap(), before);
            assert_eq!(shot.load(Ordering::Acquire), pending_shot);
        }
    }

    #[test]
    fn sway_qam_tick_queues_before_a_single_hidden_root_logic_wake() {
        use crate::bigpicture::input::Press;
        let shot = AtomicBool::new(false);
        let queue = std::sync::Mutex::new(Vec::new());
        let mut wakes = 0;
        let mut wake = || {
            wakes += 1;
            // Simulate the occluded main loop consuming immediately on wake.
            assert_eq!(std::mem::take(&mut *queue.lock().unwrap()), vec![Press::QuickAccess]);
        };
        for payload in [br#"{"first":true,"payload":"aurora-qam"}"#.as_slice(),
                        br#"{"first":false,"payload":"not-an-action"}"#, b"invalid"] {
            handle_sway_ipc_event(SWAY_TICK_EVENT, payload, &shot, &queue, &mut wake);
        }
        handle_sway_ipc_event(SWAY_TICK_EVENT, br#"{"first":false,"payload":"aurora-qam"}"#,
            &shot, &queue, &mut wake);
        assert_eq!(wakes, 1);
        assert!(!shot.load(Ordering::Acquire));
    }

    #[test]
    fn sway_ipc_action_dispatch_routes_screenshot_and_bounds_odin_press_queue() {
        use crate::bigpicture::focus::Dir;
        use crate::bigpicture::input::Press;
        use screenshot_receipts::SwayIpcAction;

        let shot = AtomicBool::new(false);
        let queue = std::sync::Mutex::new(Vec::new());

        assert!(dispatch_sway_ipc_action(SwayIpcAction::Screenshot, &shot, &queue));
        assert!(shot.load(Ordering::Acquire));
        assert!(queue.lock().unwrap().is_empty());

        for (action, key) in [
            (SwayIpcAction::VolumeUp, Press::VolumeStep(1)),
            (SwayIpcAction::VolumeDown, Press::VolumeStep(-1)),
            (SwayIpcAction::VolumeMute, Press::VolumeMute),
            (SwayIpcAction::BrightnessUp, Press::BrightnessStep(1)),
            (SwayIpcAction::BrightnessDown, Press::BrightnessStep(-1)),
        ] {
            assert!(dispatch_sway_ipc_action(action, &shot, &queue));
            assert_eq!(queue.lock().unwrap().pop(), Some(key));
        }

        assert!(dispatch_sway_ipc_action(SwayIpcAction::Guide, &shot, &queue));
        assert!(dispatch_sway_ipc_action(SwayIpcAction::QuickAccess, &shot, &queue));
        assert!(dispatch_sway_ipc_action(SwayIpcAction::ToggleOsk, &shot, &queue));
        assert!(dispatch_sway_ipc_action(SwayIpcAction::Up, &shot, &queue));
        assert!(dispatch_sway_ipc_action(SwayIpcAction::Accept, &shot, &queue));
        assert!(dispatch_sway_ipc_action(SwayIpcAction::Back, &shot, &queue));
        assert!(dispatch_sway_ipc_action(SwayIpcAction::Lb, &shot, &queue));
        assert!(dispatch_sway_ipc_action(SwayIpcAction::Rb, &shot, &queue));

        assert_eq!(
            *queue.lock().unwrap(),
            vec![
                Press::Guide,
                Press::QuickAccess,
                Press::ToggleOsk,
                Press::Move(Dir::Up),
                Press::A,
                Press::B,
                Press::Lb,
                Press::Rb,
            ]
        );

        queue.lock().unwrap().clear();
        for _ in 0..MAX_QUEUED_SWAY_PRESSES {
            assert!(dispatch_sway_ipc_action(SwayIpcAction::Down, &shot, &queue));
        }
        assert!(!dispatch_sway_ipc_action(SwayIpcAction::Down, &shot, &queue));
        assert_eq!(queue.lock().unwrap().len(), MAX_QUEUED_SWAY_PRESSES);
    }

    #[test]
    fn w37_background_drawer_queue_is_bounded_and_does_not_eat_distinct_chords() {
        use crate::bigpicture::input::Press;
        let mut q = vec![];
        assert!(!enqueue_background_odin_press(&mut q, Press::A));
        for p in [Press::Guide, Press::QuickAccess, Press::ToggleOsk] {
            assert!(enqueue_background_odin_press(&mut q, p));
            assert!(!enqueue_background_odin_press(&mut q, p));
        }
        assert_eq!(q, [Press::Guide, Press::QuickAccess, Press::ToggleOsk]);
        q.resize(MAX_QUEUED_SWAY_PRESSES, Press::QuickAccess);
        assert!(!enqueue_background_odin_press(&mut q, Press::Guide));
    }

    #[test]
    fn sway_odin_press_contract_methods_drain_and_report_empty() {
        let ctx = egui::Context::default();
        let mut overlay = Overlay::new(&ctx);
        assert!(!overlay.has_sway_odin_presses());
        assert!(overlay.drain_sway_odin_presses().is_empty());
        #[cfg(target_os = "linux")]
        {
            use crate::bigpicture::input::Press;
            assert!(overlay.push_odin_press(Press::Guide));
            assert!(!overlay.push_odin_press(Press::Guide));
            assert!(overlay.has_sway_odin_presses());
            assert_eq!(overlay.drain_sway_odin_presses(), vec![Press::Guide]);
            assert!(!overlay.has_sway_odin_presses());
        }
    }

    #[test]
    fn open_ingame_panel_routes_all_ten_overlay_menu_items() {
        use crate::bigpicture::steam_skin_overlay::{OverlayFocusTarget, OverlayMenuItem};
        use crate::builtin::hub::View;

        let ctx = egui::Context::default();
        let mut overlay = Overlay::new(&ctx);
        overlay.game_started(570, true);
        overlay.open = true;

        overlay.open_ingame_panel(OverlayMenuItem::Overview, 570);
        assert!(overlay.win(Win::Overview).open);
        assert_eq!(overlay.panels.active_panel(), Win::Overview);
        assert_eq!(overlay.steam_drawer_focus, OverlayFocusTarget::MenuItem(OverlayMenuItem::Overview));

        overlay.open_ingame_panel(OverlayMenuItem::Achievements, 570);
        assert!(overlay.win(Win::Achievements).open);
        assert_eq!(overlay.panels.active_panel(), Win::Achievements);
        assert_eq!(
            overlay.achievements.current(),
            Some(&View::Achievements { app: 570, friend: None })
        );

        overlay.open_ingame_panel(OverlayMenuItem::Guides, 570);
        assert!(overlay.win(Win::Community).open);
        assert_eq!(overlay.panels.active_panel(), Win::Community);
        assert_eq!(overlay.community.current(), Some(&View::Guides(570)));

        overlay.open_ingame_panel(OverlayMenuItem::Notes, 570);
        assert!(overlay.win(Win::Notes).open);
        assert_eq!(overlay.panels.active_panel(), Win::Notes);

        overlay.open_ingame_panel(OverlayMenuItem::Timer, 570);
        assert!(overlay.win(Win::Timer).open);
        assert_eq!(overlay.panels.active_panel(), Win::Timer);
        assert_eq!(overlay.steam_drawer_focus, OverlayFocusTarget::MenuItem(OverlayMenuItem::Timer));

        overlay.open_ingame_panel(OverlayMenuItem::Friends, 570);
        assert!(overlay.win(Win::Friends).open);
        assert_eq!(overlay.panels.active_panel(), Win::Friends);

        overlay.open_ingame_panel(OverlayMenuItem::ControllerSettings, 570);
        assert!(overlay.win(Win::Controller).open);
        assert_eq!(overlay.panels.active_panel(), Win::Controller);

        overlay.screenshots_dirty = false;
        overlay.open_ingame_panel(OverlayMenuItem::Screenshots, 570);
        assert!(overlay.win(Win::Screenshots).open);
        assert_eq!(overlay.panels.active_panel(), Win::Screenshots);
        assert!(overlay.screenshots_dirty);

        overlay.recording_toolbar_open = false;
        overlay.open_ingame_panel(OverlayMenuItem::GameRecording, 570);
        assert!(overlay.recording_toolbar_open);
        assert_eq!(overlay.steam_drawer_focus, OverlayFocusTarget::MenuItem(OverlayMenuItem::GameRecording));

        // Pin & opacity stepping target the active panel cleanly.
        assert!(overlay.toggle_active_panel_pin());
        let stepped = overlay.step_active_panel_opacity(-session_isolation::OPACITY_STEP);
        assert!((stepped - 0.75).abs() < 1e-6);
        let (pinned, opacity) = overlay.active_panel_pin_opacity();
        assert!(pinned);
        assert!((opacity - 0.75).abs() < 1e-6);

        enter_exit_row(&mut overlay);
        assert_eq!(overlay.confirm_stop.as_ref().unwrap().focus, ConfirmStopChoice::Cancel);
    }

    #[test]
    fn overlay_timer_stopwatch_and_countdown_monotonic_tick_and_reset() {
        let mut timer = OverlayTimerState::new();
        let t0 = Instant::now();
        assert_eq!(timer.display_text(), "00:00");

        // Stopwatch advances monotonically and ignores backward instants.
        timer.start(t0);
        timer.tick(t0 + std::time::Duration::from_secs(65));
        assert_eq!(timer.display_text(), "01:05");
        timer.tick(t0); // earlier instant must not jump backward or panic
        assert_eq!(timer.display_text(), "01:05");
        timer.pause(t0 + std::time::Duration::from_secs(70));
        assert!(!timer.running);
        assert_eq!(timer.display_text(), "01:10");
        timer.reset();
        assert_eq!(timer.display_text(), "00:00");

        // Countdown preset ticks down and stops cleanly at zero.
        timer.select_countdown_preset(5 * 60);
        assert_eq!(timer.display_text(), "05:00");
        timer.start(t0);
        timer.tick(t0 + std::time::Duration::from_secs(120));
        assert_eq!(timer.display_text(), "03:00");
        assert!(timer.running);
        timer.tick(t0 + std::time::Duration::from_secs(500));
        assert_eq!(timer.display_text(), "00:00");
        assert!(!timer.running);
        timer.reset();
        assert_eq!(timer.display_text(), "05:00");
    }

    #[test]
    fn guide_bookmarks_persist_locally_and_recover_from_corrupt_json() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("guide_bookmarks.json");

        let mut store = GuideBookmarkStore::default();
        assert!(store.toggle(570, 123456, "  Boss\tWalkthrough  "));
        assert!(store.is_bookmarked(123456));
        assert_eq!(store.for_app(570).len(), 1);
        assert_eq!(store.for_app(570)[0].title, "BossWalkthrough");
        assert!(store.for_app(730).is_empty());

        store.save_to_path(&path).unwrap();
        let reloaded = GuideBookmarkStore::load_from_path(&path);
        assert_eq!(reloaded, store);

        // Toggling again removes the bookmark.
        assert!(!store.toggle(570, 123456, "BossWalkthrough"));
        assert!(!store.is_bookmarked(123456));

        // Corrupt JSON recovers cleanly to an empty store without panic.
        std::fs::write(&path, b"{not-json").unwrap();
        let recovered = GuideBookmarkStore::load_from_path(&path);
        assert!(recovered.for_app(570).is_empty());
    }

    fn synthetic_overlay_note_read(
        scope: OverlayNotesScope,
        text: &str,
    ) -> local::notes::Result<(local::notes::GameNotes, String)> {
        Ok((local::notes::GameNotes::empty(scope.owner, scope.app), text.into()))
    }

    #[test]
    fn w52_overlay_notes_failed_read_is_not_empty_or_writable_until_explicit_retry() {
        let now = Instant::now();
        let current = OverlayNotesScope::current(101, Some((42, now)));
        let mut notes = OverlayNotes::default();
        assert!(notes.sync_with(current, true, |_| Err(local::notes::NotesError::UnavailableRoot)));
        assert!(!notes.ready(current));
        assert!(notes.doc.is_none());
        assert!(notes.text.is_empty());
        notes.mark_edited(current, now);
        assert!(notes.dirty.is_none());
        // Even a stale dirty flag cannot manufacture a backing document.
        notes.dirty = Some(now);
        notes.flush_with(|_, _| panic!("failed read must not save"));
        assert!(notes.dirty.is_none());
        assert!(!notes.sync_with(current, true, |_| panic!("no per-frame retry")));
        notes.request_retry();
        assert!(notes.sync_with(current, true, |scope| synthetic_overlay_note_read(scope, "preserved")));
        assert!(notes.ready(current));
        assert_eq!(notes.text, "preserved");
        notes.mark_edited(current, now);
        assert_eq!(notes.dirty, Some(now));
        let mut saves = 0;
        notes.flush_with(|doc, text| {
            saves += 1;
            assert_eq!((doc.steam_id, doc.app_id, text), (101, 42, "preserved"));
            Ok(())
        });
        notes.request_retry();
        assert!(!notes.sync_with(current, true, |_| panic!("ready draft must not re-read")));
        notes.flush_with(|_, _| panic!("debounce flush is one-shot"));
        assert_eq!(saves, 1);
    }

    #[test]
    fn w52_overlay_notes_genuine_empty_is_editable_and_passive_does_not_read() {
        let now = Instant::now();
        let current = OverlayNotesScope::current(101, Some((42, now)));
        let mut notes = OverlayNotes::default();
        assert!(!notes.sync_with(current, false, |_| panic!("passive pane must not load")));
        assert!(!notes.ready(current));
        assert!(notes.sync_with(current, true, |scope| synthetic_overlay_note_read(scope, "")));
        assert!(notes.ready(current));
        assert!(notes.text.is_empty());
        notes.mark_edited(current, now);
        assert_eq!(notes.dirty, Some(now));
    }

    #[test]
    fn w52_overlay_notes_old_retry_and_text_retire_on_account_game_and_launch_changes() {
        let now = Instant::now();
        let old = OverlayNotesScope::current(101, Some((42, now)));
        for new in [
            None,
            OverlayNotesScope::current(102, Some((42, now))),
            OverlayNotesScope::current(101, Some((43, now))),
            OverlayNotesScope::current(101, Some((42, now + std::time::Duration::from_secs(1)))),
        ] {
            let mut notes = OverlayNotes::default();
            notes.sync_with(old, true, |_| Err(local::notes::NotesError::UnavailableRoot));
            notes.request_retry();
            assert!(notes.sync_with(new, false, |_| panic!("retired retry must not read")));
            assert!(!notes.ready(old));
            assert!(notes.retry.is_none());
            assert!(notes.doc.is_none());
            assert!(notes.dirty.is_none());
            if new.is_some() {
                assert!(notes.sync_with(new, true, |scope| {
                    assert_eq!(Some(scope), new);
                    synthetic_overlay_note_read(scope, "new scope")
                }));
                assert_eq!(notes.text, "new scope");
                assert!(notes.ready(new));
                assert!(!notes.ready(old));
                assert!(notes.sync_with(None, true, |_| panic!("no owner must not read")));
                assert!(notes.text.is_empty());
                assert!(notes.doc.is_none());
                // Re-entry after loss is a fresh read, even to the same game.
                assert!(notes.sync_with(old, true, |scope| synthetic_overlay_note_read(scope, "returned")));
                assert_eq!(notes.text, "returned");
            }
        }
    }

    #[test]
    fn w52_overlay_notes_wrong_owner_or_game_readback_is_not_admitted() {
        let now = Instant::now();
        let current = OverlayNotesScope::current(101, Some((42, now)));
        let mut notes = OverlayNotes::default();
        assert!(notes.sync_with(current, true, |scope| {
            synthetic_overlay_note_read(OverlayNotesScope { owner: 102, ..scope }, "foreign")
        }));
        assert!(!notes.ready(current));
        assert!(notes.text.is_empty());
        notes.request_retry();
        assert!(notes.sync_with(current, true, |scope| {
            synthetic_overlay_note_read(OverlayNotesScope { app: 43, ..scope }, "foreign")
        }));
        assert!(!notes.ready(current));
        assert!(notes.text.is_empty());
    }

    #[test]
    fn notes_store_helpers_persist_recover_and_isolate_accounts() {
        let dir = tempfile::tempdir().unwrap();
        let store = local::notes::NotesStore::new(dir.path());

        let (mut doc_a, text_a) = load_notes_from_store(&store, 76561198000000001, 440).unwrap();
        assert!(text_a.is_empty());
        save_notes_to_store(&store, &mut doc_a, "Boss weak to fire").unwrap();

        // Reload same account + app returns persisted text.
        let (_reloaded, text_reloaded) = load_notes_from_store(&store, 76561198000000001, 440).unwrap();
        assert_eq!(text_reloaded, "Boss weak to fire");

        // Different account sees empty notes (strict account isolation).
        let (_doc_b, text_b) = load_notes_from_store(&store, 76561198000000002, 440).unwrap();
        assert!(text_b.is_empty());

        // Corrupt JSON is quarantined and recovered cleanly without panic.
        let path = store.game_path(76561198000000001, 440);
        std::fs::write(&path, b"{not valid json").unwrap();
        let (_recovered, recovered_text) = load_notes_from_store(&store, 76561198000000001, 440).unwrap();
        assert!(recovered_text.is_empty());
    }

    #[test]
    fn policy_corners_share_the_same_anchor_and_clear_the_open_overlay_strip() {
        use crate::bigpicture::system::notif_rules::ToastCorner;
        let screen = Rect::from_min_size(pos2(31.0, 47.0), vec2(1280.0, 720.0));
        for (policy, anchor) in [
            (ToastCorner::BottomRight, Align2::RIGHT_BOTTOM),
            (ToastCorner::TopRight, Align2::RIGHT_TOP),
            (ToastCorner::BottomLeft, Align2::LEFT_BOTTOM),
            (ToastCorner::TopLeft, Align2::LEFT_TOP),
        ] {
            let closed = ToastPlacement::from_policy(screen, policy, false);
            assert_eq!(closed.anchor, anchor);
            assert_eq!(closed.bounds, screen);
            let open = ToastPlacement::from_policy(screen, policy, true);
            assert_eq!(open.anchor, anchor);
            let inset = if anchor.y() == Align::Min { STRIP } else { 0.0 };
            assert_eq!(open.bounds.top(), screen.top() + inset);
            assert_eq!(open.bounds.bottom(), screen.bottom());
            // Both upper corners stack down below the header; both lower ones
            // stack up. Reserving an achievement must not move the chosen edge.
            let achievement = crate::bigpicture::steam_skin_overlay::compute_toast_rect_in_corner(
                open.bounds, anchor, 0.0,
            );
            let hud = open.after(Some(achievement));
            assert_eq!(hud.anchor, anchor);
            let next = crate::bigpicture::steam_skin_overlay::compute_toast_rect_in_corner(
                hud.bounds, hud.anchor, 0.0,
            );
            assert!(achievement.is_positive() && next.is_positive());
            assert!(!achievement.intersect(next).is_positive());
            assert_eq!(next.center().x < screen.center().x, anchor.x() == Align::Min);
            assert_eq!(achievement.center().y < next.center().y, anchor.y() == Align::Min);
        }
    }

    #[test]
    fn g12_achievement_and_system_toasts_share_corner_anchor_and_dnd_suppression() {
        use crate::bigpicture::system::notif_rules::ToastCorner;
        let screen = Rect::from_min_size(pos2(19.0, 31.0), vec2(800.0, 480.0));
        let stale = crate::app::Toast::chat_for_test("private sender", "", 5.1);
        let new = crate::app::Toast::feedback_for_test("new", "", 6.0);
        let queue = [stale, new];
        for (corner, anchor) in [(ToastCorner::TopLeft, Align2::LEFT_TOP), (ToastCorner::TopRight, Align2::RIGHT_TOP),
                                 (ToastCorner::BottomLeft, Align2::LEFT_BOTTOM), (ToastCorner::BottomRight, Align2::RIGHT_BOTTOM)] {
            let shared = ToastPlacement::from_policy(screen, corner, true);
            let resting = crate::bigpicture::steam_skin_overlay::compute_toast_rect_in_corner(shared.bounds, shared.anchor, 0.0);
            let system = shared.after(Some(resting));
            let next = crate::bigpicture::steam_skin_overlay::compute_toast_rect_in_corner(system.bounds, system.anchor, 0.0);
            assert_eq!((shared.anchor, system.anchor), (anchor, anchor));
            assert!(screen.contains_rect(resting) && screen.contains_rect(next) && !resting.intersect(next).is_positive());
        }
        let ctx = egui::Context::default();
        let mut ach = achievement_notifications::Notifications::default();
        ach.start(7);
        ach.enqueue_stored(7, &[model::Achievement { unlocked: true, ..Default::default() }]);
        ach.update(true, &ctx);
        assert!(ach.visible());
        let mut hud = HudQuiet::default();
        hud.observe(true, 0.2);
        ach.set_quiet(true);
        assert!(!ach.visible());
        assert_eq!(hud_candidates(hud.allowed(&queue), false).map(|t| t.title.as_str()).collect::<Vec<_>>(), ["new"]);
        hud.observe(false, 0.3);
        ach.set_quiet(false);
        assert!(!ach.visible() && hud_candidates(hud.allowed(&queue), false).count() == 1);
        assert_eq!(hud_elapsed_ms(5.1, 0.1), Some(0));
        assert_eq!(hud_elapsed_ms(6.0, 6.0), None);
    }

    #[test]
    fn steam_hud_tracks_the_five_second_lifetime_from_the_first_frame() {
        use crate::bigpicture::steam_skin_overlay::toast_opacity;

        let toast = crate::app::Toast::feedback_for_test("Shot", "", 5.0);
        let start = steam_hud_toast_spec(&toast, false, 0.0).unwrap();
        assert_eq!((start.duration_ms, start.elapsed_ms), (5000, 0));
        let entry = steam_hud_toast_spec(&toast, false, 0.1).unwrap();
        assert_eq!(entry.elapsed_ms, 100);
        let alpha = toast_opacity(entry.elapsed_ms, entry.duration_ms);
        assert!(alpha > 0.0 && alpha < 1.0);
        let hold = steam_hud_toast_spec(&toast, false, 1.0).unwrap();
        assert_eq!(toast_opacity(hold.elapsed_ms, hold.duration_ms), 1.0);
        let exit = steam_hud_toast_spec(&toast, false, 4.9).unwrap();
        assert!(toast_opacity(exit.elapsed_ms, exit.duration_ms) < 1.0);
    }

    #[test]
    fn m25h_only_renderable_typed_feedback_preempts_an_award() {
        use crate::app::Toast;
        let quiet = HudQuiet { muted: true, hidden_through: Some(300.0) };
        let feedback = |title, body, until| Toast::feedback_for_test(title, body, until);
        let live = [feedback("Recording failed", "", 104.5)];
        assert!(has_renderable_priority_feedback(quiet.allowed(&live), false, 100.0, true));
        assert!(!has_renderable_priority_feedback(quiet.allowed(&live), false, 99.0, true));
        assert!(!has_renderable_priority_feedback(quiet.allowed(&live), false, 104.5, true));
        assert!(!has_renderable_priority_feedback(quiet.allowed(&live), false, f64::NAN, true));
        let blank = [feedback(" \t", " \n", 104.5)];
        assert!(!has_renderable_priority_feedback(quiet.allowed(&blank), false, 100.0, true));
        let routine = [Toast::chat_for_test("Critical error", "not typed feedback", 104.5)];
        assert!(!has_renderable_priority_feedback(HudQuiet::default().allowed(&routine), false, 100.0, false));
    }

    #[test]
    fn m26o_only_live_scoped_screenshot_success_can_suspend_award() {
        use crate::app::{ScreenshotNoticeReceipt, Toast};
        let launch = Instant::now();
        let ticket = |id, until| Toast::scoped_screenshot_for_test(7, 2, 3, launch,
            ScreenshotNoticeReceipt::Ticket(std::num::NonZeroU64::new(id).unwrap()),
            "Saved", "", until);
        let named = || Toast::scoped_screenshot_for_test(7, 2, 3, launch,
            ScreenshotNoticeReceipt::AdmittedNamed, "Saved", "private detail", 104.5);
        let anonymous = || Toast::saved_screenshot_for_test("Saved", "", 104.5);
        let routine = || Toast::chat_for_test("Saved", "", 104.5);
        let priority = || Toast::feedback_for_test("Other operation", "", 104.5);
        let classify = |cards: &[Toast], now| {
            award_preemption(HudQuiet::default().allowed(cards), true, now, false)
        };
        assert_eq!(classify(&[ticket(5, 104.5), ticket(6, 104.75), named(), routine()], 100.0),
            Some(AwardPreemption::ScopedScreenshot));
        assert_eq!(classify(&[named(), priority()], 100.0), Some(AwardPreemption::OtherPriority));
        assert_eq!(classify(&[anonymous(), named()], 100.0), Some(AwardPreemption::OtherPriority));
        assert_eq!(classify(&[ticket(5, 99.0), routine()], 100.0), None);
        assert_eq!(classify(&[ticket(5, 104.5)], 99.0), None);
        assert_eq!(classify(&[ticket(5, 104.5)], 104.5), None);
    }

    #[test]
    fn toasts_hud_renders_shapes_while_ingame_taken_and_uses_main_clock() {
        use crate::bigpicture::system::notif_rules::ToastCorner;
        use egui::{FontDefinitions, FontFamily, Shape};
        let theme = Theme::default();
        let screen = Rect::from_min_size(pos2(31.0, 47.0), vec2(1280.0, 720.0));
        let toasts = [crate::app::Toast::feedback_for_test("Screenshot saved", "TUNIC", 504.5)];
        for (steam_skin, corner) in [false, true].into_iter().flat_map(|steam| [
            ToastCorner::BottomRight, ToastCorner::TopRight, ToastCorner::BottomLeft, ToastCorner::TopLeft,
        ].map(|corner| (steam, corner))) {
            let ctx = egui::Context::default();
            let mut textures = crate::test_textures::FrameTextures::default();
            let mut fonts = FontDefinitions::default();
            let fallback = fonts.families[&FontFamily::Proportional].clone();
            for family in ["semibold", "bold"] {
                fonts.families.insert(FontFamily::Name(family.into()), fallback.clone());
            }
            ctx.set_fonts(fonts);
            sync_overlay_active_skin_ctx(&ctx, steam_skin);
            let mut achievements = achievement_notifications::Notifications::default();
            achievements.start(7);
            achievements.enqueue_stored(7, &[model::Achievement { name: "Achievement probe".into(), unlocked: true, ..Default::default() }]);
            achievements.update(true, &ctx);
            let mut render = || {
                let mut occupied = None;
                let mut out = ctx.run_ui(egui::RawInput {
                    screen_rect: Some(screen),
                    // Overlay clock at 2 s, main clock at 500 s.
                    time: Some(2.0), ..Default::default()
                }, |ui| {
                    occupied = achievements.show(ui.ctx(), &theme, corner, true, true);
                    let hud = ToastPlacement::from_policy(ui.ctx().content_rect(), corner, true).after(occupied);
                    render_toasts_hud_view(HudQuiet::default().allowed(&toasts), false, steam_skin, ui.ctx(), &theme, 500.0, true, hud, true, false);
                });
                textures.finish(&mut out);
                (occupied.expect("achievement footprint"), out)
            };
            let _ = render(); // Aurora's egui Area measures itself on the first pass.
            let (achievement, out) = render();
            let title = out.shapes.iter().find_map(|s| match &s.shape {
                Shape::Text(t) if t.galley.job.text == "Screenshot saved" =>
                    Some(s.shape.visual_bounding_rect().intersect(s.clip_rect)),
                _ => None,
            }).expect("HUD must paint after overlay.ingame.take()");
            let hud = if steam_skin {
                use crate::bigpicture::steam_skin_overlay::{TOAST_HEIGHT, TOAST_WIDTH};
                out.shapes.iter().find_map(|s| match &s.shape {
                    Shape::Rect(r) if (r.rect.width() - TOAST_WIDTH).abs() < 0.1
                        && (r.rect.height() - TOAST_HEIGHT).abs() < 0.1
                        && r.rect.contains(title.center()) => Some(r.rect),
                    _ => None,
                }).expect("painted Steam HUD card")
            } else {
                ctx.memory(|m| m.area_rect(egui::Id::unique("ov-toasts-hud"))).expect("Aurora HUD area")
            };
            let top = matches!(corner, ToastCorner::TopLeft | ToastCorner::TopRight);
            let left = matches!(corner, ToastCorner::TopLeft | ToastCorner::BottomLeft);
            for rect in [achievement, hud] {
                assert!(rect.is_positive() && screen.expand(1.0).contains_rect(rect));
                assert_eq!(rect.center().x < screen.center().x, left);
                if top { assert!(rect.top() >= screen.top() + STRIP); }
            }
            assert!(title.is_positive());
            assert!(!achievement.intersect(hud).is_positive(), "{steam_skin:?} {corner:?}");
            assert_eq!(achievement.center().y < hud.center().y, top);
        }
        // Remaining duration uses main_now (500.0), not s.ctx clock (2.0).
        assert_eq!(hud_elapsed_ms(504.5, 500.0), Some(500));
        assert_eq!(hud_elapsed_ms(499.0, 500.0), None);
        assert_eq!(hud_elapsed_ms(505.0, 499.0), None);
        assert_eq!(hud_elapsed_ms(505.0, f64::NAN), None);
        assert_eq!(hud_elapsed_ms(f64::INFINITY, 500.0), None);
    }

    #[test]
    fn renderer_refocus_is_an_owned_open_to_closed_edge() {
        assert!(renderer_close_returns_focus(true, Some(7), 7));
        assert!(!renderer_close_returns_focus(false, Some(7), 7));
        assert!(!renderer_close_returns_focus(true, Some(8), 7));
        assert!(!renderer_close_returns_focus(true, None, 7));
        assert!(!renderer_close_returns_focus(true, Some(0), 0));
    }

    #[test]
    fn w52_saved_screenshot_hud_signature_loses_source_under_privacy() {
        let cards = [crate::app::Toast::saved_screenshot_for_test("Saved", "Fixture", 105.0)];
        let quiet = HudQuiet::default();
        let original = overlay_toast_signature(quiet.allowed(&cards), false, true);
        let hidden = overlay_toast_signature(quiet.allowed(&cards), true, true);
        assert_eq!(original[0].1, "Fixture");
        assert_eq!(hidden[0].1, "");
        assert_eq!(original[0].2, hidden[0].2);
        assert_ne!(original, hidden);
        assert!(overlay_toast_signature(quiet.allowed(&[]), true, true).is_empty());
    }

    #[test]
    fn overlay_toast_signature_tracks_second_toast_and_expiry_clearing() {
        let mut toasts = vec![crate::app::Toast::feedback_for_test("Screenshot saved", "", 105.0)];
        let sig1 = overlay_toast_signature(HudQuiet::default().allowed(&toasts), false, false);
        assert_eq!(sig1.len(), 1);

        // Second toast arriving while already drawing changes the signature so ingame_frame wakes Session.
        toasts.push(crate::app::Toast::feedback_for_test("Screenshot saved", "TUNIC", 107.0));
        let sig2 = overlay_toast_signature(HudQuiet::default().allowed(&toasts), false, false);
        assert_ne!(sig1, sig2);
        assert_eq!(sig2.len(), 2);

        // Expiring all toasts yields an empty signature so ingame_frame sends a clearing frame.
        toasts.retain(|t| t.until > 108.0);
        let sig3 = overlay_toast_signature(HudQuiet::default().allowed(&toasts), false, false);
        assert!(sig3.is_empty());
        assert_ne!(sig2, sig3);
    }

    #[test]
    fn direct_output_receipt_does_not_reveal_or_displace_feedback() {
        use crate::app::Toast;
        let mut cards = vec![Toast::feedback_for_test("Receipt", "ok", 105.0)];
        for _ in 0..4 { cards.push(Toast::chat_for_test("private name", "secret body", 105.0)); }
        assert_eq!(overlay_toast_signature(HudQuiet::default().allowed(&cards), true, true),
            vec![("Receipt".to_string(), "ok".to_string(), 105.0_f64.to_bits(), false)]);
        let previews = overlay_toast_signature(HudQuiet::default().allowed(&cards), true, false);
        assert_eq!(previews.len(), 3);
        assert_eq!((&previews[0].0, &previews[0].1), (&"Receipt".to_string(), &"ok".to_string()));
        assert!(previews[1..].iter().all(|(title, body, _, _)| !title.contains("private name") && body.is_empty()));
        assert!(overlay_toast_signature(HudQuiet::default().allowed(&cards[1..]), false, true).is_empty());
        let legacy = Toast::feedback_for_test("New message", "secret body", 105.0);
        assert!(hud_copy(&legacy, true).1.is_empty());
        assert!(steam_hud_toast_spec(&legacy, true, 101.0).unwrap().resolved_copy().2.is_empty());
    }

    #[test]
    fn steam_overlay_theme_uses_sp_palette_and_preserves_aurora_default() {
        use crate::bigpicture::steam_skin::SpPalette;
        let aurora = Theme::default();
        let steam = steam_overlay_theme(&aurora);
        assert_eq!(steam.chrome, SpPalette::GREYNEUTRAL_2);
        assert_eq!(steam.bg, SpPalette::GREYNEUTRAL_3);
        assert_eq!(steam.surface, SpPalette::GREYNEUTRAL_6);
        assert_eq!(steam.raised, SpPalette::GREYNEUTRAL_6);
        assert_eq!(steam.border, SpPalette::GREYNEUTRAL_8);
        assert_eq!(steam.accent, SpPalette::BLUE_8);
        assert_eq!(steam.text, SpPalette::HIGH_EMPHASIS);
        assert_eq!(steam.text_dim, SpPalette::GREYNEUTRAL_11);
        assert_eq!(steam.font_scale, aurora.font_scale);
        assert_eq!(steam.weight_preset, aurora.weight_preset);
        // AuroraDefault theme remains untouched.
        assert_eq!(aurora, Theme::default());
    }

    #[test]
    fn sync_overlay_active_skin_propagates_to_independent_ctx() {
        use crate::bigpicture::steam_skin_switch::ActiveSkin;
        let session_ctx = egui::Context::default();
        // Fresh independent context defaults to SteamGameMode (no frame-0 fallback).
        assert!(is_steam_skin_ctx(&session_ctx));
        assert!(crate::bigpicture::steam_skin_switch::is_steam_skin_ctx(&session_ctx));

        sync_overlay_active_skin_ctx(&session_ctx, false);
        assert!(!is_steam_skin_ctx(&session_ctx));
        assert!(!crate::bigpicture::steam_skin_switch::is_steam_skin_ctx(&session_ctx));
        assert_eq!(
            session_ctx.data(|d| d.get_temp::<ActiveSkin>(egui::Id::unique("aurora_active_skin"))),
            Some(ActiveSkin::AuroraDefault)
        );

        sync_overlay_active_skin_ctx(&session_ctx, true);
        assert!(is_steam_skin_ctx(&session_ctx));
        assert!(crate::bigpicture::steam_skin_switch::is_steam_skin_ctx(&session_ctx));
        assert_eq!(
            session_ctx.data(|d| d.get_temp::<ActiveSkin>(egui::Id::unique("aurora_active_skin"))),
            Some(ActiveSkin::SteamGameMode)
        );
    }

    #[test]
    fn steam_hud_toast_routes_feedback_vs_chat_under_hide_previews() {
        use crate::bigpicture::steam_skin_overlay::SteamToastKind;

        let feedback = crate::app::Toast::feedback_for_test("Screenshot saved", "TUNIC", 504.5);
        let fb_spec = steam_hud_toast_spec(&feedback, true, 500.0)
            .expect("feedback toast must produce a SteamToastSpec");
        assert!(
            matches!(fb_spec.kind, SteamToastKind::SystemFeedback { .. }),
            "feedback toast must route to SteamToastKind::SystemFeedback"
        );
        assert!(!fb_spec.hide_preview);
        let (fb_tag, fb_title, fb_body) = fb_spec.resolved_copy();
        assert_eq!(fb_tag, i18n::t!("Notifications"));
        assert_ne!(fb_tag, i18n::t!("Friends"));
        assert_ne!(fb_tag, "好友");
        assert_eq!(fb_title, "Screenshot saved");
        assert_eq!(fb_body, "TUNIC");

        let chat = crate::app::Toast::chat_for_test("Alice_Secret", "Secret message", 504.5);
        let chat_spec = steam_hud_toast_spec(&chat, true, 500.0)
            .expect("chat toast must produce a SteamToastSpec");
        assert!(
            matches!(chat_spec.kind, SteamToastKind::FriendStatus { .. }),
            "chat toast must remain SteamToastKind::FriendStatus"
        );
        assert!(chat_spec.hide_preview);
        let (chat_tag, chat_title, chat_body) = chat_spec.resolved_copy();
        assert_eq!(chat_tag, i18n::t!("Friends"));
        assert_eq!(chat_title, i18n::t!("Friend notification"));
        assert_eq!(chat_body, i18n::t!("Notification content hidden"));
        assert!(!chat_title.contains("Alice_Secret"));
        assert!(!chat_body.contains("Secret message"));
    }

    #[test]
    fn w52_download_complete_hud_has_non_social_copy_and_original_routine_gate() {
        use crate::app::Toast;
        use crate::bigpicture::steam_skin_overlay::SteamToastKind;
        let download = Toast::download_complete_for_test("fixture game is ready to play", "fixture detail", 105.0);
        let friend = Toast::chat_for_test("fixture friend", "fixture chat", 105.0);
        assert!(!download.is_feedback());
        for privacy in [false, true] {
            let spec = steam_hud_toast_spec(&download, privacy, 101.0).unwrap();
            assert!(matches!(spec.kind, SteamToastKind::SystemFeedback { .. }));
            let (tag, title, body) = spec.resolved_copy();
            assert_eq!(tag, t!("Notifications"));
            assert_ne!(tag, t!("Friends"));
            if privacy {
                assert_eq!(title, t!("Download complete"));
                assert!(body.is_empty());
            } else {
                assert_eq!(title, "fixture game is ready to play");
                assert_eq!(body, "fixture detail");
            }
            let friend_spec = steam_hud_toast_spec(&friend, privacy, 101.0).unwrap();
            assert!(matches!(friend_spec.kind, SteamToastKind::FriendStatus { .. }));
            assert_eq!(friend_spec.resolved_copy().0, t!("Friends"));
        }
        let same_words = Toast::chat_for_test("fixture game is ready to play", "fixture detail", 105.0);
        let quiet = HudQuiet::default();
        assert_ne!(overlay_toast_signature(quiet.allowed(std::slice::from_ref(&download)), false, false),
            overlay_toast_signature(quiet.allowed(std::slice::from_ref(&same_words)), false, false));
        let hidden = overlay_toast_signature(quiet.allowed(std::slice::from_ref(&download)), true, false);
        assert_eq!(hidden, vec![(t!("Download complete").to_owned(), String::new(), 105.0_f64.to_bits(), true)]);
        let queue = [download, friend];
        assert_eq!(hud_candidates(quiet.allowed(&queue), false).count(), 2);
        assert!(hud_candidates(quiet.allowed(&queue), true).next().is_none());
        assert!(hud_candidates(HudQuiet { muted: true, ..HudQuiet::default() }.allowed(&queue), false).next().is_none());
    }

    #[test]
    fn w11_achievement_cue_requires_new_current_launch_evidence_and_never_replays() {
        let t = Instant::now(); let g = (11, t);
        let owner = Some((7, 1));
        let row = |unlocked, unlock_time| model::Achievement { unlocked, unlock_time, ..Default::default() };
        let mut gate = AchievementCueGate { since: 100, ..Default::default() };
        gate.observe(g, &[row(true, 100), row(false, 101), row(true, 0), row(true, 150)], 102, t, owner);
        assert!(!gate.take(Some(g), owner, t));
        let event = [row(true, 101), row(true, 102)];
        gate.observe(g, &event, 102, t, owner);
        assert!(gate.take(Some(g), owner, t)); assert!(!gate.take(Some(g), owner, t));
        gate.observe(g, &event, 102, t, owner); assert!(!gate.take(Some(g), owner, t));
        gate.observe(g, &[row(true, 103)], 103, t, None);
        gate.observe(g, &[row(true, 103)], 103, t, owner); assert!(!gate.take(Some(g), owner, t));
        gate.observe(g, &[row(true, 104)], 104, t, owner);
        assert!(!gate.take(Some((g.0, t + std::time::Duration::from_secs(1))), owner, t));
    }

    #[test]
    fn w52_achievement_cue_is_retired_on_owner_or_epoch_change() {
        let now = Instant::now();
        let game = (11, now);
        let mut gate = AchievementCueGate::default();
        for (stamp, changed) in [(11, (8, 1)), (12, (7, 2))] {
            let row = model::Achievement { unlocked: true, unlock_time: stamp, ..Default::default() };
            gate.observe(game, &[row], stamp, now, Some((7, 1)));
            assert!(!gate.take(Some(game), Some(changed), now));
            assert!(!gate.take(Some(game), Some((7, 1)), now));
        }
    }

    #[test]
    fn w11_chord_sheet_ignores_repeats_modifiers_and_simultaneous_back() {
        let mut open = false;
        let with_frame = |mut events: Vec<egui::Event>, open: &mut bool| {
            apply_chord_sheet_events(&mut events, open);
        };
        let key = |key, repeat, modifiers| egui::Event::Key { key, physical_key: None, pressed: true, repeat, modifiers };
        with_frame(vec![key(Key::F1, true, egui::Modifiers::NONE)], &mut open);
        assert!(!open);
        with_frame(vec![key(Key::F1, false, egui::Modifiers::CTRL)], &mut open);
        assert!(!open);
        with_frame(vec![key(Key::F1, false, egui::Modifiers::NONE), key(Key::Escape, false, egui::Modifiers::NONE)], &mut open);
        assert!(!open);
    }

    #[test]
    fn chord_sheet_f1_toggle_esc_dismiss_first_and_reset_on_close() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let mut overlay = Overlay::new(&ctx);
        overlay.open = true;
        assert!(!overlay.show_chord_sheet);

        let key = |k: Key| egui::Event::Key {
            key: k,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: egui::Modifiers::NONE,
        };

        let tap = |k| {
            let down = key(k);
            let mut up = key(k);
            if let egui::Event::Key { pressed, .. } = &mut up { *pressed = false; }
            vec![down, up]
        };

        // AuroraDefault (steam_skin = false): F1 does not open chord sheet.
        let mut out = ctx.run_ui(egui::RawInput { events: tap(Key::F1), ..Default::default() }, |ui| {
            if ui.ctx().current_pass_index() != 0 { return; }
            assert!(!handle_chord_sheet_keys(ui.ctx(), &mut overlay.show_chord_sheet, false, true, false));
        });
        textures.finish(&mut out);
        assert!(!overlay.show_chord_sheet);

        // SteamGameMode: F1 opens chord sheet.
        let mut out = ctx.run_ui(egui::RawInput { events: tap(Key::F1), ..Default::default() }, |ui| {
            if ui.ctx().current_pass_index() != 0 { return; }
            assert!(handle_chord_sheet_keys(ui.ctx(), &mut overlay.show_chord_sheet, true, true, false));
        });
        textures.finish(&mut out);
        assert!(overlay.show_chord_sheet);

        // Pressing Esc while chord sheet is open dismisses ONLY the sheet (overlay stays open).
        let mut out = ctx.run_ui(egui::RawInput { events: tap(Key::Escape), ..Default::default() }, |ui| {
            if ui.ctx().current_pass_index() != 0 { return; }
            assert!(handle_chord_sheet_keys(ui.ctx(), &mut overlay.show_chord_sheet, true, true, false));
            assert!(!overlay.show_chord_sheet);
            assert!(!take_overlay_back(ui.ctx(), false));
        });
        textures.finish(&mut out);

        // Subsequent Esc with chord sheet closed passes through to take_overlay_back.
        let mut out = ctx.run_ui(egui::RawInput { events: tap(Key::Escape), ..Default::default() }, |ui| {
            if ui.ctx().current_pass_index() != 0 { return; }
            assert!(!handle_chord_sheet_keys(ui.ctx(), &mut overlay.show_chord_sheet, true, true, false));
            assert!(take_overlay_back(ui.ctx(), false));
        });
        textures.finish(&mut out);

        // F1 toggles open and close; Overlay::close() and game_stopped() reset show_chord_sheet.
        let mut out = ctx.run_ui(egui::RawInput { events: tap(Key::F1), ..Default::default() }, |ui| {
            if ui.ctx().current_pass_index() != 0 { return; }
            assert!(handle_chord_sheet_keys(ui.ctx(), &mut overlay.show_chord_sheet, true, true, false));
        });
        textures.finish(&mut out);
        assert!(overlay.show_chord_sheet);
        overlay.close();
        assert!(!overlay.show_chord_sheet);

        overlay.open = true;
        overlay.show_chord_sheet = true;
        overlay.game_stopped(&ctx);
        assert!(!overlay.show_chord_sheet);
    }
}
