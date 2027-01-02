//! 1:1 SteamOS Game Mode Left Steam Main Menu (`sp.js` `mod 18831` / `mod 64617`).
//!
//! Empirical Odin 3 SteamUI specifications:
//! - Strictly `240px` logical width (`SpMetrics::MAIN_MENU_WIDTH`, clamped to `92%` on narrow viewports),
//!   `#0e141b` (`SpPalette::GREYNEUTRAL_2`) drawer sitting strictly between the `40px` Top Bar and
//!   `40px` Bottom Action Bar (`300ms` slide-in with a black `.70` launcher tint fallback).
//! - **ZERO top user-profile header** and **ZERO bottom "Exit Big Picture" bar** in `View::Main`.
//! - Strictly **8 permanent idle focusable rows** in exact official order:
//!   `Home`, `Library`, `Store`, `Friends & Chat`, `Media` (NEVER `Screenshots`),
//!   `Downloads`, `Settings`, `Power` (+ a Running Game entry above `sp_gradient_divider`,
//!   whose controls open in a separate pane to the right).
//! - `48px` row height (floored at `44px`), `20px` icon, `18px` Medium label,
//!   `#1a9fff` active-route left pill indicator (`3x24px`, `6px` radius),
//!   `SURFACE_TRANSLUCENT_20` + smooth `1.1x` `cubic_bezier_steam_focus` scale (`1.0x` reduced motion)
//!   + `focus.hide_ring()`, preserving canonical `main_menu_item_id("home")`.

use egui::{CornerRadius, Id, Pos2, Rect, Ui, Vec2, pos2, vec2};
use i18n::t;
use model::AppId;
use ui::{icons, widgets as w};

use super::super::focus::{Focus, Place, Scroller};
use super::super::steam_skin::{SpMetrics, SpMotion, SpPalette};
use super::super::{Tab, menu, paint, ui_motion};
use super::{chrome, primitives};
pub(crate) use super::main_menu_row_paint::compute_main_menu_width;
use super::main_menu_row_paint::{
    LAUNCHER_BACKDROP_BLUR_CSS_PX, MenuPane, MenuTitle, launcher_exposed_backdrop_rect,
    paint_launcher_dark_tint, paint_main_menu_bottom_shadow, paint_main_menu_row_face,
    running_control_row_height, shortcut_title_row_height,
};
#[cfg(test)]
use super::main_menu_row_paint::{menu_label_top, menu_trailing_inset};

/// Active top-level route highlighted with the SteamOS `#1a9fff` left `.ActiveDot`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum MainMenuRoute {
    Home,
    Library,
    Store,
    Friends,
    Media,
    Downloads,
    Settings,
    Other,
}

/// Pure user intent returned by [`draw`] and mapped to `menu::MenuAction` inside `menu.rs`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum MainMenuTarget {
    OpenRunningGame(AppId),
    OpenRunningShortcut(ShortcutRunningIdentity),
    ResumeShortcut(ShortcutRunningIdentity),
    ShortcutDetails(ShortcutRunningIdentity),
    ResumeGame(AppId),
    ControllerSettings(AppId),
    Achievements(AppId),
    AchievementsNotice(AppId, RunningGuidesBlock),
    Guides(AppId, Option<u64>),
    GuidesUnavailable(AppId, RunningGuidesBlock),
    Notes(AppId),
    GameRecording(AppId),
    SaveRecentRecording(crate::app::client_lifecycle::RecordingIdentity, std::time::Instant),
    RecordingMedia(crate::app::client_lifecycle::RecordingIdentity),
    GameDetails(AppId),
    SwitchWindows(AppId),
    ExitGame(AppId),
    Tab(Tab),
    Media,
    Settings,
    Power,
}

/// A temporary refusal of the existing native per-App reader. Keeping a
/// distinct target lets presentation and pointer admission retire old input.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum RunningGuidesBlock {
    Offline,
    Reconnecting,
    Session,
}

impl RunningGuidesBlock {
    pub(crate) fn label(self, subject: &str) -> String {
        let reason = match self {
            Self::Offline => t!("Offline").to_owned(),
            Self::Reconnecting => t!("Reconnecting…").to_owned(),
            Self::Session => t!("Unavailable: {reason}", reason = t!("Current session")).to_string(),
        };
        format!("{} · {reason}", subject)
    }
}

/// Focusable row descriptor inside the Left Steam Main Menu.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct MainMenuRow {
    pub id: Id,
    pub icon: &'static str,
    pub label: String,
    pub end_mark: &'static str,
    pub active_route: bool,
    pub danger: bool,
    pub target: MainMenuTarget,
}

/// Optional running-game header/context rendered above the gradient divider.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct MainMenuRunningGame {
    pub app_id: AppId,
    pub name: String,
    pub icon_uri: Option<String>,
    pub in_game: bool,
    /// True only when closing this overlay returns to this Steam app.
    pub can_resume: bool,
    /// True while the actor reports `GameExitStatus::Closing` for this launch.
    pub closing: bool,
    /// Capture/notes/controller rows need the signed, settled running card.
    pub controls_available: bool,
    /// None is the unchanged non-native route; native readiness includes the
    /// signed reader generation, not merely a connected icon.
    pub guides: Result<Option<u64>, RunningGuidesBlock>,
    pub achievement_notice: Option<RunningGuidesBlock>,
    pub notes_available: bool,
    pub recording_available: bool,
    pub recording: Option<RunningRecording>,
    /// Set only when the host can revalidate an owned alternate window.
    pub can_switch_windows: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct RunningRecording {
    pub launch: crate::app::client_lifecycle::RecordingIdentity,
    pub sealed_ticket: Option<std::time::Instant>,
    pub savable_ms: Option<u64>,
    pub recent: Option<crate::app::client_lifecycle::RecentRecordingState>,
}

/// Local shortcut identity is never a Steam AppId. The launch serial, account
/// and stable row key all participate in visible action admission.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) struct ShortcutRunningIdentity {
    pub owner: u64,
    pub login: u64,
    pub key: Id,
    pub serial: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct MainMenuRunningShortcut {
    pub identity: ShortcutRunningIdentity,
    pub name: String,
    pub in_game: bool,
    pub details_available: bool,
}

pub(crate) fn running_shortcut_item_id(identity: ShortcutRunningIdentity) -> Id {
    main_menu_item_id("running-shortcut").with(identity)
}

fn shortcut_entry(running: &MainMenuRunningShortcut, opened: bool) -> MainMenuRow {
    MainMenuRow {
        id: running_shortcut_item_id(running.identity),
        icon: icons::PLAY,
        label: if running.name.trim().is_empty() { t!("Running game").into() } else { running.name.clone() },
        end_mark: icons::CARET_RIGHT,
        active_route: opened,
        danger: false,
        target: MainMenuTarget::OpenRunningShortcut(running.identity),
    }
}

pub(crate) fn active_running_shortcut(
    steam_running: bool, shortcut: Option<&MainMenuRunningShortcut>,
) -> Option<&MainMenuRunningShortcut> {
    shortcut.filter(|running| !steam_running && (running.in_game || running.details_available))
}

fn build_running_shortcut_rows(running: &MainMenuRunningShortcut) -> Vec<MainMenuRow> {
    let (key, icon, label, target) = if running.in_game {
        ("resume-shortcut", icons::PLAY, t!("Resume game"), MainMenuTarget::ResumeShortcut(running.identity))
    } else if running.details_available {
        ("shortcut-details", icons::INFO, t!("View game details"), MainMenuTarget::ShortcutDetails(running.identity))
    } else {
        return Vec::new();
    };
    vec![MainMenuRow {
        id: main_menu_item_id(key).with(running.identity), icon, label: label.to_owned(),
        end_mark: "", active_route: false, danger: false, target,
    }]
}

/// Read-only presentation model built by `menu.rs::build_main_menu_model`.
#[derive(Clone, Debug)]
pub(crate) struct MainMenuModel {
    pub active_route: MainMenuRoute,
    pub running_game: Option<MainMenuRunningGame>,
    pub settings_update_pending: bool,
}

/// Pure geometry metrics for the `240px` Left Steam Main Menu drawer.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct MainMenuDrawerLayout {
    pub bounds: Rect,
    pub width: f32,
    pub row_height: f32,
}

/// Canonical focus ID matching `menu::menu_id` (`Id::unique(("bp-menu", key))`).
pub(crate) fn main_menu_item_id(key: &str) -> Id {
    Id::unique(("bp-menu", key))
}

// Permanent routes are logical focus targets, distinct from the active-page
// marker and from an actionable row presentation.
pub(crate) fn is_permanent_root_item(id:Id)->bool {
    ["home","library","store","friends","media","downloads","settings","power"]
        .into_iter().any(|key|main_menu_item_id(key)==id)
}

// Four public home.steam-menu.* layout captures agree on the unfocused
// 240 x 48 CSS rows: Library starts at 237.5 CSS, hence Home at 189.5,
// Settings at 477.5 (269.09 / 678.05 px at DPR 1.42). Centering the eight
// rows in the real 40/41.5 CSS chrome aperture of a 1920x1080 frame
// needs about 1.97 CSS px of optical offset. Use the nearest CSS pixel
// rather than the former symmetric-grid 2.2 / 1.9 conversion, which
// underpositions the grid after the actual footer clip is accounted for.
const IDLE_MENU_CENTER_BIAS_CSS: f32 = 2.0;

fn root_center_offset(view_h:f32,logical_h:f32,content_h:f32,bias:f32)->f32 {
    // The actual host aperture can clip an otherwise centered idle grid.
    // Center in the usable height; a short view must scroll from the top.
    ((view_h.min(logical_h)-content_h)*0.5+bias).max(0.0)
        .min((view_h-content_h).max(0.0))
}

pub(crate) fn running_game_item_id() -> Id {
    main_menu_item_id("running-app")
}

fn running_controls_width(screen: Rect, scale: f32) -> f32 {
    (super::super::steam_skin_overlay::DRAWER_WIDTH * scale).min(screen.width() * 0.5)
}

pub(crate) fn visible_drawer_width(screen: Rect, scale: f32, running_panel: bool) -> f32 {
    let left = compute_main_menu_width(screen, scale);
    if running_panel {
        (left + running_controls_width(screen, primitives::sanitize_scale(scale))).min(screen.width())
    } else {
        left
    }
}

/// Vertical bounds strictly between `40px` top bar and `40px` bottom bar
/// (`screen.top() + header_height .. screen.bottom()` in launcher/pages mode where `drawer_screen`
/// already ends above the footer; `screen.top() .. screen.bottom() - footer_height` in `is_ingame_drawer` mode).
pub(crate) fn compute_main_menu_bounds(screen: Rect, scale: f32, is_ingame_drawer: bool) -> Rect {
    if !primitives::rect_is_finite(screen) {
        return Rect::from_min_size(Pos2::ZERO, Vec2::ZERO);
    }
    let s = primitives::sanitize_scale(scale);
    let (top, bottom) = if is_ingame_drawer {
        let footer_h = chrome::footer_height(screen, s);
        (screen.top(), (screen.bottom() - footer_h).max(screen.top()))
    } else {
        let header_h = chrome::header_height(screen, s);
        ((screen.top() + header_h).min(screen.bottom()), screen.bottom())
    };
    Rect::from_min_max(pos2(screen.left(), top), pos2(screen.right(), bottom))
}

/// Combined drawer layout metrics (headlessly unit-testable).
pub(crate) fn compute_main_menu_layout(
    screen: Rect,
    scale: f32,
    is_ingame_drawer: bool,
) -> MainMenuDrawerLayout {
    let s = primitives::sanitize_scale(scale);
    MainMenuDrawerLayout {
        bounds: compute_main_menu_bounds(screen, s, is_ingame_drawer),
        width: compute_main_menu_width(screen, s),
        row_height: paint::row_height(SpMetrics::MAIN_MENU_ITEM_HEIGHT, s),
    }
}

/// Single-1.42x SteamOS CSS scale for standard launcher Left Menu and Power/Menu
/// overlays (`ui_text_scale_pct == 100`, non-high-contrast). Eliminates `user_scale=1.3`
/// double-inflation (`423 -> 341px` drawer width, `84.7 -> 68.2px` row pitch,
/// `532 -> 398px` Power modal list width) without shrinking smaller desktop scales
/// or compact viewports.
pub(crate) fn launcher_reference_scale(
    screen: Rect,
    scale: f32,
    pixels_per_point: f32,
) -> f32 {
    let s = primitives::sanitize_scale(scale);
    if !primitives::rect_is_finite(screen)
        || !pixels_per_point.is_finite()
        || pixels_per_point <= 0.0
    {
        return s;
    }
    let unit = (screen.width() / 1920.0).min(screen.height() / 1080.0);
    let reference_css = (unit * 1.42).max(pixels_per_point.recip());
    s.min(reference_css)
}

/// Idle launcher layout in logical points. The picture scale already includes
/// zoom and display scaling; physical pixel counts and device identity do not
/// decide which geometry is shown.
#[derive(Clone, Copy, Debug)]
pub(crate) struct IdleLauncherGrid {
    unit: f32,
    bounds: Rect,
    center_height: f32,
}

impl IdleLauncherGrid {
    pub(crate) fn from_chrome_body(body: Rect, scale: f32) -> Option<Self> {
        let s = primitives::sanitize_scale(scale);
        (primitives::rect_is_finite(body) && body.width() >= paint::MIN_HIT_TARGET_PX
            && body.height() >= paint::row_height(SpMetrics::MAIN_MENU_ITEM_HEIGHT, s))
            .then_some(Self { unit: s / 1.9, bounds: body, center_height: body.height() })
    }

    pub(crate) fn responsive(full: Rect, drawer: Rect, picture_scale: f32) -> Option<Self> {
        if !primitives::rect_is_finite(full) || !primitives::rect_is_finite(drawer)
            || !picture_scale.is_finite() || picture_scale <= 0.0
        {
            return None;
        }
        let s = primitives::sanitize_scale(picture_scale);
        let inset = 40.0 * s;
        if full.height() <= 2.0 * inset { return None; }
        let symmetric = full.shrink2(vec2(0.0, inset));
        let bounds = symmetric.intersect(drawer);
        (primitives::rect_is_finite(bounds) && bounds.width() >= paint::MIN_HIT_TARGET_PX
            && bounds.height() >= paint::row_height(SpMetrics::MAIN_MENU_ITEM_HEIGHT, s))
            .then_some(Self { unit: s / 1.9, bounds, center_height: symmetric.height() })
    }
}

/// Build the exact 8 permanent idle SteamOS Left Main Menu rows in official order:
/// `[Home, Library, Store, Friends & Chat, Media, Downloads, Settings, Power]`.
/// Guaranteed ZERO top profile header row and ZERO bottom "Exit Big Picture" row.
pub(crate) fn build_idle_menu_rows(model: &MainMenuModel) -> [MainMenuRow; 8] {

    [
        MainMenuRow {
            id: main_menu_item_id("home"),
            icon: icons::HOUSE,
            label: i18n::steam_loc_or("#Menu_Home", t!("Home")),
            end_mark: "",
            active_route: model.active_route == MainMenuRoute::Home,
            danger: false,
            target: MainMenuTarget::Tab(Tab::Home),
        },
        MainMenuRow {
            id: main_menu_item_id("library"),
            icon: icons::BOOKS,
            label: i18n::steam_loc_or("#StartPage_Library", t!("Library")),
            end_mark: "",
            active_route: model.active_route == MainMenuRoute::Library,
            danger: false,
            target: MainMenuTarget::Tab(Tab::Library),
        },
        MainMenuRow {
            id: main_menu_item_id("store"),
            icon: icons::STORE,
            label: i18n::steam_loc_or("#StartPage_Store", t!("Store")),
            end_mark: "",
            active_route: model.active_route == MainMenuRoute::Store,
            danger: false,
            target: MainMenuTarget::Tab(Tab::Store),
        },
        MainMenuRow {
            id: main_menu_item_id("friends"),
            icon: icons::USERS,
            label: i18n::steam_loc_or("#Menu_FriendsChat", t!("Friends & Chat")),
            end_mark: "",
            active_route: model.active_route == MainMenuRoute::Friends,
            danger: false,
            target: MainMenuTarget::Tab(Tab::Friends),
        },
        MainMenuRow {
            id: main_menu_item_id("media"),
            icon: icons::IMAGE,
            label: i18n::steam_loc_or("#MainTabsMedia", t!("Media")),
            end_mark: "",
            active_route: model.active_route == MainMenuRoute::Media,
            danger: false,
            target: MainMenuTarget::Media,
        },
        MainMenuRow {
            id: main_menu_item_id("downloads"),
            icon: icons::DOWNLOAD,
            label: i18n::steam_loc_or("#MainTabsDownload", t!("Downloads")),
            end_mark: "",
            active_route: model.active_route == MainMenuRoute::Downloads,
            danger: false,
            target: MainMenuTarget::Tab(Tab::Downloads),
        },
        MainMenuRow {
            id: main_menu_item_id("settings"),
            icon: icons::GEAR,
            label: i18n::steam_loc_or("#Menu_Settings", t!("Settings")),
            end_mark: if model.settings_update_pending { "!" } else { "" },
            active_route: model.active_route == MainMenuRoute::Settings,
            danger: false,
            target: MainMenuTarget::Settings,
        },
        MainMenuRow {
            id: main_menu_item_id("power"),
            icon: icons::POWER,
            label: i18n::steam_loc_or("#Menu_Power", t!("Power")),
            end_mark: "",
            active_route: false,
            danger: false,
            target: MainMenuTarget::Power,
        },
    ]
}

/// The Controller opener must be present in the current AppRunning rows.
pub(crate) fn running_controller_row(running:&MainMenuRunningGame)->Option<Id> {
    build_running_game_rows(running).into_iter().find(|row|
        row.target==MainMenuTarget::ControllerSettings(running.app_id)).map(|row|row.id)
}

/// AppRunningControls order from the Steam main menu specification.
pub(crate) fn build_running_game_rows(running: &MainMenuRunningGame) -> Vec<MainMenuRow> {
    use MainMenuTarget as Target;
    let id = running.app_id;
    let mut rows = Vec::with_capacity(11);
    let mut add = |key: &str, icon: &'static str, label: &str, target, danger| {
        let id = match target {
            Target::SaveRecentRecording(launch, ticket) => main_menu_item_id(key).with((launch, ticket)),
            Target::RecordingMedia(launch) => main_menu_item_id(key).with(launch),
            _ => main_menu_item_id(key),
        };
        rows.push(MainMenuRow {
            id, icon, label: label.to_owned(), end_mark: "", active_route: false, danger, target,
        });
    };
    if running.in_game && running.can_resume && !running.closing {
        add("resume-game", icons::PLAY, t!("Resume game"), Target::ResumeGame(id), false);
    }
    let controls = running.controls_available && !running.closing;
    if controls {
        add("controller", icons::CONTROLLER, t!("Controller settings"), Target::ControllerSettings(id), false);
    }
    add("game", icons::INFO, t!("View game details"), Target::GameDetails(id), false);
    match running.achievement_notice {
        None => add("running-achievements", icons::TROPHY, t!("Achievements"), Target::Achievements(id), false),
        Some(reason) => add("running-achievements", icons::TROPHY, &reason.label(t!("Achievements")),
            Target::AchievementsNotice(id, reason), false),
    }
    match running.guides {
        Ok(generation) => add("running-guides", icons::BOOKS, t!("Guides"), Target::Guides(id, generation), false),
        Err(reason) => add("running-guides", icons::BOOKS, &reason.label(t!("Guides")), Target::GuidesUnavailable(id, reason), false),
    }
    if controls && running.notes_available {
        add("running-notes", icons::NOTE, t!("Notes"), Target::Notes(id), false);
    }
    if controls && running.recording_available {
        use crate::app::client_lifecycle::RecentRecordingState as Recent;
        let label = match running.recording.and_then(|recording| recording.recent) {
            Some(Recent::Saving) => t!("Game Recording: Saving clip…").to_owned(),
            Some(Recent::Saved { duration_ms }) => t!("Game Recording: Clip saved ({seconds}s)", seconds = crate::bigpicture::system::recording::saved_clip_seconds(duration_ms)).to_owned(),
            Some(Recent::Failed { reason }) => {
                if reason == crate::app::client_lifecycle::RecordingSaveFailure::Unknown {
                    t!("Game Recording: Unable to save clip").to_owned()
                } else {
                    format!("{} · {}", t!("Game Recording"), reason.message())
                }
            },
            None => t!("Game Recording").to_owned(),
        };
        add("running-recording", icons::CAMERA, &label, Target::GameRecording(id), false);
        if let Some(recording) = running.recording {
            if let (Some(ticket), Some(ms)) = (recording.sealed_ticket, recording.savable_ms) {
                let seconds = format!("{:.1}", ms as f64 / 1000.0);
                let label = t!("Save last {seconds}s", seconds = seconds);
                add("running-save-replay", icons::CAMERA, &label, Target::SaveRecentRecording(recording.launch, ticket), false);
            }
            #[cfg(target_os = "linux")]
            if matches!(recording.recent, Some(Recent::Saved { .. })) {
                add("running-recording-media", icons::CAMERA, t!("Open recordings in Media"), Target::RecordingMedia(recording.launch), false);
            }
        }
    }
    if !running.closing && running.can_switch_windows {
        add("running-windows", icons::MONITOR, t!("Switch Windows"), Target::SwitchWindows(id), false);
    }
    if running.closing {
        add("stop", icons::STOP, t!("Exiting game..."), Target::ExitGame(id), false);
    } else {
        add("stop", icons::STOP, t!("Exit game"), Target::ExitGame(id), true);
    }
    rows
}

fn paint_menu_divider(p: &egui::Painter, band: Rect, s: f32) {
    if !primitives::rect_is_finite(band) {
        return;
    }
    let inset_x = band.width() * 0.12;
    let h = (2.0 * s).clamp(1.0, band.height());
    let div_rect = Rect::from_min_max(
        pos2(band.left() + inset_x, band.center().y - h * 0.5),
        pos2(band.right() - inset_x, band.center().y + h * 0.5),
    );
    primitives::sp_gradient_divider(p, div_rect, SpPalette::GREYNEUTRAL_8);
}

fn running_game_entry(running: &MainMenuRunningGame, opened: bool) -> MainMenuRow {
    MainMenuRow {
        id: running_game_item_id(),
        icon: icons::PLAY,
        label: if running.name.trim().is_empty() {
            t!("Running game").to_owned()
        } else {
            running.name.clone()
        },
        end_mark: icons::CARET_RIGHT,
        active_route: opened,
        danger: false,
        target: MainMenuTarget::OpenRunningGame(running.app_id),
    }
}

/// The host's current account, login, game launch and page identities.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub(crate) struct MainMenuScope {
    pub owner: model::SteamId,
    pub login: u64,
    pub playing_revision: u64,
    pub page: u64,
    // The exact same signed personal-session witness as the real top bar.
    // None is not a personal route; ordinary public menu rows remain usable.
    pub account: Option<(model::SteamId,u64)>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct MenuPresentation {
    frame: u64,
    scope: MainMenuScope,
    viewport: egui::ViewportId,
    running: Option<(AppId, bool, bool, bool)>,
    shortcut: Option<(ShortcutRunningIdentity, bool, bool)>,
    right_pane: bool,
    in_game_drawer: bool,
}

#[derive(Clone, Copy, PartialEq)]
struct PresentedRow {
    id: Id,
    target: MainMenuTarget,
    rect: Rect,
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct RunningRootOwner {
    owner: model::SteamId,
    login: u64,
    account: Option<(model::SteamId,u64)>,
    playing_revision: u64,
    app: Option<AppId>,
    shortcut: Option<ShortcutRunningIdentity>,
}

impl RunningRootOwner {
    fn opener(self) -> Option<Id> {
        self.app.map(|_| running_game_item_id())
            .or_else(|| self.shortcut.map(running_shortcut_item_id))
    }
}

/// Local to one opened Menu, never shared with the power/quit confirmation path.
#[derive(Default)]
pub(crate) struct MainMenuSelection {
    // Consumed before drawing. Never used as a route or presentation key.
    pub(crate) download_phase: Option<&'static str>,
    // Unlike row receipts, the opener's logical owner survives B/Left and
    // the host's per-view reset within this same Menu instance.
    running_root_owner: Option<RunningRootOwner>,
    // The scrim uses a stable egui ID too; a contact from the old stage
    // must not dismiss the new one on a later release or repeated pass.
    retired_pointer_down: bool,
    retired_pointer_frame: Option<u64>,
    stamp: Option<MenuPresentation>,
    // A footer contact is never a physical button and never enters Focus::begin_frame.
    pub(crate) native_footer_row: Option<Id>,
    pub(crate) native_footer_epoch: u64,
    // A logical focus witness is not an activation receipt. It survives an
    // unsettled scroll, but only until the next active draw of this same pane.
    recording_focus: Option<(MenuPresentation, Id)>,
    previous: Vec<PresentedRow>,
    // A terminal retired release may paint stable rows for the next real
    // pointer down. This witness is never a controller/selection receipt.
    previous_registration_only: bool,
    next: Vec<PresentedRow>,
}

impl MainMenuSelection {
    pub(crate) fn clear(&mut self) {
        // Menu::set_view clears on either side of a pane change. A restored
        // fixed opener ID still needs to be checked against its old launch.
        // This logical identity is never a selection or pointer receipt.
        self.recording_focus = None;
        self.clear_presentation();
    }

    // Reversal of the same root may keep the logical opener owner. Never
    // copy row admission, previous pointer contacts or actionable receipts.
    pub(crate) fn root_focus_known(&self,id:Id)->bool {
        is_permanent_root_item(id) || self.running_root_owner.is_some_and(|owner|owner.opener()==Some(id))
    }
    pub(crate) fn inherit_root_owner(&mut self,previous:&Self) {
        self.running_root_owner=previous.running_root_owner;
        self.clear();
    }

    pub(crate) fn native_footer_row_available(&self, id: Id) -> bool {
        self.stamp.is_some_and(|s| s.in_game_drawer) && !self.previous_registration_only
            && self.previous.iter().filter(|r| r.id == id).count() == 1
            // Its generation is not included in MainMenuTarget; keep this footer passive.
            && self.previous.iter().any(|r| r.id == id && !matches!(r.target, MainMenuTarget::SwitchWindows(_)))
    }

    fn clear_presentation(&mut self) {
        if self.stamp.is_some() { self.native_footer_epoch = self.native_footer_epoch.wrapping_add(1); }
        self.native_footer_row = None;
        self.stamp = None;
        self.previous.clear();
        self.previous_registration_only = false;
        self.next.clear();
    }

    fn observe_running_root(&mut self, owner: RunningRootOwner, focus: &mut Focus, fallback:Id) -> bool {
        let Some(old) = self.running_root_owner.replace(owner) else { return false };
        if old == owner {
            return false;
        }

        // The first idle/running frame cannot spend an edge against a list
        // with a different owner. Ordinary rows keep their semantic focus,
        // and gamepad focus-follow reveals them if the running card shifted layout.
        focus.take_press();
        if old.opener().is_some_and(|opener| focus.current == Some(opener)) {
            focus.current = Some(fallback);
            focus.by_pointer = false;
            focus.moved = true;
        } else if !focus.by_pointer {
            focus.moved = true;
        }
        true
    }

    fn retire_stage_pointer(&mut self, ui: &Ui, retire: bool) -> bool {
        let frame = ui.ctx().cumulative_frame_nr();
        let touch = ui.input(|i| super::super::input::primary_projection(
            &i.raw.events, self.retired_pointer_down || i.pointer.primary_down(),
        ));
        let held_from_old_stage = self.retired_pointer_down && (!touch.down_edge || touch.up_edge);
        let retired_this_frame = self.retired_pointer_frame == Some(frame);
        let blocked = retire || held_from_old_stage || touch.retired.is_some() || retired_this_frame;
        self.retired_pointer_down = blocked && touch.retired.unwrap_or(touch.held_after);
        // Later passes can drain the raw release, but must not unretire this frame.
        self.retired_pointer_frame = (blocked && (retired_this_frame || retire || touch.up_edge
            || self.retired_pointer_down)).then_some(frame);
        blocked
    }

    fn recording_focus_matches(&self, now: MenuPresentation, focused: Option<Id>) -> bool {
        self.recording_focus.is_some_and(|(before, id)| {
            now.frame.checked_sub(before.frame) == Some(1)
                && (MenuPresentation { frame: now.frame, ..before }) == now
                && focused == Some(id)
        })
    }

    fn observe(&mut self, now: MenuPresentation, quiet: bool, register: bool) -> RowAdmission<'_> {
        self.next.clear();
        let consecutive = quiet && self.stamp.is_some_and(|before| {
            now.frame.checked_sub(before.frame) == Some(1)
                && (MenuPresentation { frame: now.frame, ..before }) == now
        });
        RowAdmission {
            native_footer_row: self.native_footer_row.take().filter(|_| consecutive && register && now.in_game_drawer),
            download_phase: None,
            scope: now.scope,
            right_pane: now.right_pane,
            register,
            previous: if consecutive { &self.previous } else { &[] },
            previous_registration_only: self.previous_registration_only,
            next: &mut self.next,
        }
    }

    fn publish(&mut self, now: MenuPresentation, settled: bool, registration_only: bool) {
        if settled {
            if self.previous != self.next || self.previous_registration_only != registration_only
                || !self.stamp.is_some_and(|s| (MenuPresentation { frame: now.frame, ..s }) == now)
            { self.native_footer_epoch = self.native_footer_epoch.wrapping_add(1); }
            self.stamp = Some(now);
            self.previous_registration_only = registration_only;
            std::mem::swap(&mut self.previous, &mut self.next);
        } else {
            // Scrolling/animation invalidates selection, not focus ownership.
            self.clear_presentation();
        }
    }
}

struct RowAdmission<'a> {
    native_footer_row: Option<Id>,
    download_phase: Option<&'static str>,
    scope: MainMenuScope,
    right_pane: bool,
    register: bool,
    previous: &'a [PresentedRow],
    previous_registration_only: bool,
    next: &'a mut Vec<PresentedRow>,
}

impl RowAdmission<'_> {
    // Consume once even when the matching row has moved, is no longer focused,
    // or a fresh physical input owns the frame. Never mint a controller witness.
    fn take_native_footer_select(&mut self, id: Id, focused: Option<Id>, selectable: bool, neutral: bool) -> bool {
        if self.native_footer_row != Some(id) { return false; }
        self.native_footer_row = None;
        focused == Some(id) && selectable && neutral
    }

    // (normally selectable, passive prior geometry for a new pointer down).
    fn presented(&mut self, row: &MainMenuRow, rect: Rect, fully_visible: bool) -> (bool, bool) {
        if !self.register || !fully_visible {
            return (false, false);
        }
        let candidate = PresentedRow { id: row.id, target: row.target, rect };
        self.next.push(candidate);
        let same = self.previous.contains(&candidate);
        (same && !self.previous_registration_only, same && self.previous_registration_only)
    }
}

/// The menu can render titles, window names, and recording receipts. Never
/// feed those strings to the reader: only these public commands have a label.
fn reader_main_menu_label(target: MainMenuTarget) -> Option<&'static str> {
    use MainMenuTarget as T;
    Some(match target {
        T::Tab(Tab::Home) => t!("Home"),
        T::Tab(Tab::Library) => t!("Library"),
        T::Tab(Tab::Store) => t!("Store"),
        T::Tab(Tab::Friends) => t!("Friends & Chat"),
        T::Tab(Tab::Downloads) => t!("Downloads"),
        T::Settings => t!("Settings"),
        T::Media => t!("Media"),
        T::Power => t!("Power"),
        T::ResumeGame(_) | T::ResumeShortcut(_) => t!("Resume game"),
        T::GameDetails(_) | T::ShortcutDetails(_) => t!("View game details"),
        T::ControllerSettings(_) => t!("Controller settings"),
        T::Achievements(_) => t!("Achievements"),
        T::Guides(..) => t!("Guides"),
        T::Notes(_) => t!("Notes"),
        T::GameRecording(_) => t!("Game Recording"),
        T::RecordingMedia(_) => t!("Open recordings in Media"),
        T::SwitchWindows(_) => t!("Switch Windows"),
        T::ExitGame(_) => t!("Exit game"),
        // Running card title, other tabs, dynamic replay receipt/duration.
        _ => return None,
    })
}

#[test]
fn w50_reader_menu_targets_are_public_commands_only() {
    assert_eq!(reader_main_menu_label(MainMenuTarget::Tab(Tab::Home)), Some(t!("Home")));
    assert_eq!(reader_main_menu_label(MainMenuTarget::GameRecording(42)), Some(t!("Game Recording")));
    assert_eq!(reader_main_menu_label(MainMenuTarget::ResumeGame(42)), Some(t!("Resume game")));
    assert_eq!(reader_main_menu_label(MainMenuTarget::OpenRunningGame(42)), None);
    assert_eq!(reader_main_menu_label(MainMenuTarget::OpenRunningGame(99)), None);
    assert_eq!(reader_main_menu_label(MainMenuTarget::GameDetails(42)), reader_main_menu_label(MainMenuTarget::GameDetails(99)));
}

#[allow(clippy::too_many_arguments)]
fn paint_menu_row(
    ui: &Ui,
    focus: Option<&mut Focus>,
    row: &MainMenuRow,
    pane: MenuPane,
    rect: Rect,
    body_clip: Rect,
    s: f32,
    active: bool,
    icon_uri: Option<&str>,
    owner_game: Option<AppId>,
    mut admission: Option<&mut RowAdmission<'_>>,
) -> bool {
    let mut download_label = None;
    let clip = if active { body_clip } else { Rect::NOTHING };
    let entry_notice = matches!(row.target, MainMenuTarget::GuidesUnavailable(..) | MainMenuTarget::AchievementsNotice(..));
    let entry_blocked = matches!(row.target, MainMenuTarget::GuidesUnavailable(..)
        | MainMenuTarget::AchievementsNotice(_, RunningGuidesBlock::Session));
    let (focused, glow, picked) = if let Some(focus) = focus {
        let previous_focus = (focus.current, focus.by_pointer);
        let hit = focus.item(ui, row.id, rect, clip, Place::Page);
        let clicked = hit.response.as_ref().is_some_and(|r| r.clicked());
        let primary = hit.response.as_ref().is_some_and(|r| r.clicked_by(egui::PointerButton::Primary));
        let down = hit.response.as_ref().is_some_and(|r| r.is_pointer_button_down_on());
        let hit_clip = clip.intersect(ui.clip_rect());
        let fully_visible = active && primitives::selection_row_visible(rect, hit_clip)
            && hit_clip.contains_rect(rect);
        let (presented, prior_geometry) = admission.as_mut()
            .map_or((false, false), |lane| lane.presented(row, rect, fully_visible));
        let frame=ui.ctx().cumulative_frame_nr();
        let switch_row=matches!(row.target,MainMenuTarget::SwitchWindows(_));
        let plan=if switch_row{
            ui.ctx().data(|d|d.get_temp::<(u64,u64)>(Id::unique("w16-window-plan")))
                .filter(|(at,_)|*at==frame)
        }else{None};
        let previous=ui.ctx().data(|d|d.get_temp::<(u64,u64)>(Id::unique("w16-window-seen")));
        let switch_ready=!switch_row||window_plan_fresh(plan,previous,frame);
        let pointer_id = match row.target {
            MainMenuTarget::OpenRunningShortcut(identity) | MainMenuTarget::ResumeShortcut(identity) | MainMenuTarget::ShortcutDetails(identity) => ui.id().with((row.id, identity)),
            MainMenuTarget::Guides(_, generation) => ui.id().with((row.id, owner_game, generation)),
            MainMenuTarget::GuidesUnavailable(_, reason) | MainMenuTarget::AchievementsNotice(_, reason) =>
                ui.id().with((row.id, owner_game, reason)),
            MainMenuTarget::Achievements(_) => ui.id().with((row.id, owner_game, None::<RunningGuidesBlock>)),
            MainMenuTarget::SwitchWindows(_) => ui.id().with((row.id,owner_game,plan.map(|(_,g)|g))),
            MainMenuTarget::SaveRecentRecording(launch, ticket) => ui.id().with((row.id, owner_game, launch, ticket)),
            MainMenuTarget::RecordingMedia(launch) => ui.id().with((row.id, owner_game, launch)),
            _ => ui.id().with((row.id, owner_game)),
        };
        let pointer_id = pointer_id.with(admission.as_ref().map(|lane| (lane.scope, lane.right_pane)));
        let input_eligible = focus.last_dir.is_none() && !ui.ctx().will_discard();
        let selectable = presented && input_eligible;
        // Geometry alone cannot select. It can arm the existing row ticket
        // only on a separate raw down which egui actually assigned this row.
        // Subsequent release still requires normally selectable presentation.
        let pointer_arm = prior_geometry && input_eligible && down && !clicked && ui.input(|i| {
            let edge = super::super::input::primary_projection(&i.raw.events, false);
            edge.down_edge && !edge.up_edge && edge.held_after && edge.retired.is_none()
                && i.raw.focused && i.viewport().focused != Some(false)
                && i.viewport().minimized != Some(true)
        });
        let (pointer_ok, _) = primitives::visible_selection_pointer(
            ui, pointer_id, rect, hit_clip, selectable || pointer_arm, primary, down,
        );
        // The generic focus still registers invisible rows for D-pad navigation.
        // A rejected press is consumed here; it cannot replay once the row lands.
        let footer_picked = admission.as_mut().is_some_and(|lane| lane.take_native_footer_select(
            row.id, focus.current, selectable && ui.is_enabled() && ui.is_visible(),
            !hit.activated && !clicked && !down && !ui.input(|i| i.pointer.any_down() || i.pointer.any_released()),
        ));
        let picked = selectable && switch_ready && (footer_picked || (hit.activated && (!clicked || pointer_ok)));
        // Egui moves focus before the owner/geometry ticket is checked. The
        // same rejection applies to a persistent root row after its drawer
        // context changes, not just to commands in the running pane.
        let rejected_focus = clicked && !picked && previous_focus.0 != Some(row.id);
        if rejected_focus {
            focus.current = previous_focus.0;
            focus.by_pointer = previous_focus.1;
            ui.ctx().request_repaint();
        }
        let focused = active && hit.focused && !rejected_focus;
        if focused {
            focus.hide_ring();
            if fully_visible && ui.is_enabled() && ui.is_visible() && !ui.ctx().will_discard() {
                if row.target == MainMenuTarget::Tab(Tab::Downloads)
                    && let Some(phase) = admission.as_ref().and_then(|lane| lane.download_phase)
                {
                    download_label = Some(format!("{} · {phase}", row.label));
                }
                let label = download_label.as_deref().or_else(|| {
                    if entry_notice { Some(row.label.as_str()) } else { reader_main_menu_label(row.target) }
                });
                if let Some(label) = label {
                    crate::bigpicture::focus::offer_reader_label(ui.ctx(), row.id, true, label);
                }
            }
        }
        if let Some(stamp)=plan.filter(|_|fully_visible&&!ui.ctx().will_discard()){
            ui.ctx().data_mut(|d|{
                d.insert_temp(Id::unique("w16-window-seen"),stamp);
                if picked{d.insert_temp(Id::unique("w16-window-pick"),stamp);}
            });
        }
        if !clicked && hit.activated && hit.focused && !picked {
            if active && !fully_visible {
                // A on a manually scrolled-away row requests reveal only,
                // including after focus was assigned by the pointer.
                focus.by_pointer = false;
                focus.moved = true;
            }
            ui.ctx().request_repaint();
        }
        if let Some(response) = hit.response {
            response.on_hover_cursor(if entry_blocked { egui::CursorIcon::Help } else { egui::CursorIcon::PointingHand });
        }
        (focused, if active && !rejected_focus { hit.glow } else { 0.0 }, picked)
    } else {
        (false, 0.0, false)
    };

    let frame=ui.ctx().cumulative_frame_nr();
    let reduced_motion=paint::is_reduced_motion_ctx(ui.ctx())||ui.ctx().data(|d|
        d.get_temp::<(u64,bool)>(Id::unique("w16-menu-motion"))==Some((frame,true)));
    let high_contrast = ui.ctx().data(|d| {
        d.get_temp::<bool>(Id::unique("aurora_decky_live_high_contrast"))
            .unwrap_or(false)
    });

    let emphasized = focused || (matches!(pane, MenuPane::Root) && row.active_route);
    let scale_t = if reduced_motion {
        if emphasized { 1.0 } else { 0.0 }
    } else {
        let raw = ui.ctx().animate_bool_with_time(
            row.id.with("sp-menu-scale"),
            emphasized,
            SpMotion::ITEM_SCALE_SECS,
        );
        ui_motion::cubic_bezier_steam_focus(raw)
    };
    let content_scale = if reduced_motion {
        1.0
    } else {
        1.0 + 0.10 * scale_t
    };

    let p = ui.painter();
    let painted_label = download_label.as_deref().unwrap_or(&row.label);
    if active {
        // Record the whole interactive row before either the one- or two-line painter.
        let label = if matches!(row.target, MainMenuTarget::OpenRunningGame(_) | MainMenuTarget::OpenRunningShortcut(_)) { t!("Running game") } else { painted_label };
        paint::qa_record_menu_control(p, row.id, rect.intersect(body_clip), label);
    }
    let mut ink = p.clone();
    if entry_blocked && !focused && !high_contrast {
        ink.set_opacity(ui.opacity() * 0.68);
    }
    paint_main_menu_row_face(
        &ink, rect, pane, s, painted_label, row.end_mark, row.icon, row.danger,
        row.active_route, match row.target {
            MainMenuTarget::OpenRunningGame(_) => MenuTitle::SteamGame,
            MainMenuTarget::OpenRunningShortcut(_) => MenuTitle::Shortcut,
            _ => MenuTitle::Ordinary,
        },
        focused, glow, high_contrast, content_scale,
        |icon_rect| icon_uri.is_some_and(|uri| w::paint_cover(ui, icon_rect, uri, CornerRadius::ZERO)),
    );
    picked
}

// A newly discovered or changed plan must have been painted in a preceding
// frame; selecting an old row/held pointer cannot target its replacement.
fn window_plan_fresh(plan:Option<(u64,u64)>,seen:Option<(u64,u64)>,frame:u64)->bool{
    matches!((plan,seen),(Some((now,g)),Some((before,old))) if now==frame&&g==old&&frame.checked_sub(before)==Some(1))
}
fn record_menu_target(slot:&mut Option<MainMenuTarget>,ambiguous:&mut bool,target:MainMenuTarget){
    if *ambiguous{return;}
    if slot.is_some_and(|prior|prior!=target){*slot=None;*ambiguous=true;}
    else{*slot=Some(target);}
}

/// Draw the root menu and, while open, its right-hand running-game controls.
/// The scrim covers both panes and only the active pane receives focus or clicks.
#[allow(clippy::too_many_arguments)]
pub(crate) fn draw(
    focus: &mut Focus,
    scroll: &mut Scroller,
    selection: &mut MainMenuSelection,
    scope: MainMenuScope,
    ui: &mut Ui,
    screen: Rect,
    scale: f32,
    extent: f32,
    stick_delta: f32,
    stick_input: bool,
    active: bool,
    is_ingame_drawer: bool,
    running_panel: bool,
    model: &MainMenuModel,
    idle_grid: Option<IdleLauncherGrid>,
) -> (Option<MainMenuTarget>, bool) {
    draw_with_shortcut(focus, scroll, selection, scope, ui, screen, scale, extent,
        stick_delta, stick_input, active, is_ingame_drawer, running_panel, model, None, idle_grid, None, false)
}

/// Same presentation/admission as the Steam-only entry point, with an
/// independently typed local shortcut. Only one owning running card is shown.
#[allow(clippy::too_many_arguments)]
pub(crate) fn draw_with_shortcut(
    focus: &mut Focus,
    scroll: &mut Scroller,
    selection: &mut MainMenuSelection,
    scope: MainMenuScope,
    ui: &mut Ui,
    screen: Rect,
    scale: f32,
    extent: f32,
    stick_delta: f32,
    stick_input: bool,
    active: bool,
    is_ingame_drawer: bool,
    running_panel: bool,
    model: &MainMenuModel,
    shortcut: Option<&MainMenuRunningShortcut>,
    idle_grid: Option<IdleLauncherGrid>,
    chrome_body: Option<Rect>,
    accessibility_high_contrast: bool,
) -> (Option<MainMenuTarget>, bool) {
    let download_phase = selection.download_phase.take();
    // An actual Steam game takes the existing Steam-only path, even if a
    // background shortcut is still present.
    let shortcut = active_running_shortcut(model.running_game.is_some(), shortcut);
    let local_rows = shortcut.map(build_running_shortcut_rows).unwrap_or_default();
    let has_running = model.running_game.is_some() || shortcut.is_some();
    // A ROOT aperture comes with its own unified scale. Keep the existing
    // responsive grid and its scaling only for other callers/surfaces.
    let chrome_body = chrome_body.filter(|_| !is_ingame_drawer);
    let s = primitives::sanitize_scale(if chrome_body.is_some() {
        scale
    } else {
        idle_grid.map_or(scale, |g| 1.9 * g.unit)
    });
    let mut layout = compute_main_menu_layout(screen, s, is_ingame_drawer);
    if let Some(body) = chrome_body {
        layout.bounds = body.intersect(screen);
    } else if let Some(grid) = idle_grid {
        layout.bounds = grid.bounds;
    }
    // The child sets its own clip. Use the ancestor aperture for paint,
    // admission and the scroll range on both sides of a game exit: the
    // permanent root rows must not acquire a larger viewport than Exit had.
    layout.bounds = layout.bounds.intersect(ui.clip_rect());
    if !primitives::rect_is_finite(layout.bounds) || !layout.bounds.is_positive() {
        selection.clear_presentation();
        selection.recording_focus = None;
        return (None, false);
    }

    let running_panel = running_panel && (model.running_game.is_some() || !local_rows.is_empty());
    let idle_rows = build_idle_menu_rows(model);
    let fallback = idle_rows.iter().find(|row|row.active_route).map_or(main_menu_item_id("home"),|row|row.id);
    let mut stage_changed = false;
    if ui.is_enabled() && ui.is_visible() && !ui.ctx().will_discard() {
        let owner = RunningRootOwner {
            owner: scope.owner,
            login: scope.login,
            account: scope.account,
            playing_revision: scope.playing_revision,
            app: model.running_game.as_ref().map(|game| game.app_id),
            shortcut: shortcut.map(|game| game.identity),
        };
        if !running_panel {
            stage_changed = selection.observe_running_root(owner, focus, fallback);
        } else if selection.running_root_owner.is_none() {
            // Returning from a directly restored RunningGame pane should
            // inherit its first live owner, not whichever game is next.
            selection.running_root_owner = Some(owner);
        }
    }
    if stage_changed {
        scroll.cancel_drawer_gesture();
    }
    let pointer_blocked = selection.retire_stage_pointer(ui, stage_changed || !active);
    if pointer_blocked {
        focus.retire_drawer_pointer_for_repaint();
    }
    let right_width = if running_panel {
        running_controls_width(layout.bounds, s)
    } else {
        0.0
    };
    let left_width = layout.width.min(layout.bounds.width() - right_width);
    // Match QAM's real global accessibility gate, not a Decky/FPS hint or
    // a geometry fallback. High-contrast chrome owns its opaque footer;
    // neither body nor that invisible footer needs Gaussian sampling.
    // The existing body tint/scrim below still paints exactly once.
    let glass = (!is_ingame_drawer && !accessibility_high_contrast)
        .then(|| menu::root_glass_sample(ui.ctx(), menu::DrawerEdge::Left, extent)).flatten();
    let glass_extent = glass.map_or(extent, |glass| glass.extent);
    if !is_ingame_drawer && !accessibility_high_contrast && glass_extent.is_finite() && glass_extent > 0.0 {
        let e = glass_extent.clamp(0.0, 1.0);
        // The shared ROOT geometry is independent of local row/text density.
        let glass_scale = super::chrome::root_launcher_glass_scale(ui.ctx()).unwrap_or(s);
        let drawer_w = (left_width + right_width).min(layout.bounds.width());
        let panel_right = (layout.bounds.left() + drawer_w * extent.clamp(0.0, 1.0))
            .clamp(layout.bounds.left(), layout.bounds.right());
        let exposed = launcher_exposed_backdrop_rect(layout.bounds, panel_right);
        let mut body_marker = false;
        if exposed.is_positive() {
            // Share QAM's outer `<BackgroundGlass>` root Glow two-pass Gaussian
            // blur transport (`8.0 CSS px`, `σ ≈ 11.36px` at `1.42x`) strictly on
            // the right-hand exposed canvas across ALL underlying routes before
            // the single `rgba(0, 0, 0, 0.70)` dark dim (`sp.js` Mod 13434 / 80096).
            let blur_painter = ui.painter().with_clip_rect(layout.bounds);
            body_marker = super::modal_backdrop_gl::paint_launcher_side_drawer_blur(
                &blur_painter,
                exposed,
                LAUNCHER_BACKDROP_BLUR_CSS_PX,
                glass_scale,
                e,
            );
        }
        // Extend the unified `<BackgroundGlass>` (`blur(8px)` + `rgba(0,0,0,0.70)`)
        // cleanly behind the semi-transparent global bottom footer (`layout.bounds.bottom()..full.bottom()`)
        // strictly disjoint from `layout.bounds` (zero double-darkening, zero opaque black cutoff).
        let footer_band = super::modal_backdrop_paint::background_glass_footer_band(
            layout.bounds,
            ui.ctx().content_rect(),
        );
        if footer_band.is_positive() {
            let footer_painter = ui.painter().with_clip_rect(footer_band);
            // A body callback may already have changed the Gaussian halo.
            // The footer must pair with that exact pre-glass source or keep
            // the unchanged single dim; never sample the filtered body.
            super::modal_backdrop_gl::paint_launcher_side_drawer_footer_blur(
                &footer_painter,
                footer_band,
                LAUNCHER_BACKDROP_BLUR_CSS_PX,
                glass_scale,
                e,
                body_marker,
            );
            super::modal_backdrop_paint::paint_background_glass_footer_dim(
                &footer_painter,
                footer_band,
                super::modal_backdrop_paint::BACKGROUND_GLASS_DIM,
                e,
            );
        }
    }
    // The non-VR Steam Guide keeps BackgroundGlass darkblur during AppRunning;
    // QAM deliberately does not. On the game drawer we can reproduce the
    // single dim, but cannot sample the game's current buffer for a blur.
    let has_running_game = model.running_game.as_ref().is_some_and(|game| game.in_game)
        || shortcut.is_some_and(|game| game.in_game);
    let paint_scrim: fn(&egui::Painter, Rect, f32) = if !is_ingame_drawer && !accessibility_high_contrast {
        super::modal_backdrop_paint::paint_launcher_body_glass_dim
    } else if is_ingame_drawer && !has_running_game {
        primitives::paint_standard_drawer_scrim
    } else {
        paint_launcher_dark_tint
    };
    // Substitute the existing single launcher tint's extent, not another
    // layer. Panel position, hit geometry, and in-game scrims remain unchanged.
    let paint_scrim = if let Some(glass) = glass {
        let painter = ui.painter().with_clip_rect(layout.bounds);
        paint_scrim(&painter, layout.bounds, glass.extent);
        if ui.is_visible() && painter.opacity() >= 0.999 && painter.clip_rect().is_positive()
            && (255.0 * super::modal_backdrop_paint::BACKGROUND_GLASS_DIM * glass.extent).round() > 0.0
            && left_width + right_width > 0.0 {
            menu::record_root_glass(ui.ctx(), glass);
        }
        (|_: &egui::Painter, _: Rect, _: f32| {}) as fn(&egui::Painter, Rect, f32)
    } else { paint_scrim };
    let (panel, dismissed_outside) = primitives::sp_slide_drawer_with_scrim(
        ui, layout.bounds, false, left_width + right_width, extent,
        SpPalette::GREYNEUTRAL_2, "bp-menu", s, paint_scrim,
    );
    // Reserve only the visible sliding drawer, not its backdrop scrim or
    // its full open width while it is entering/leaving the viewport.
    if ui.is_visible() && ui.painter().opacity() > 0.0 && !ui.ctx().will_discard() {
        crate::shell::reserve_left_drawer_rect(ui.ctx(), panel.intersect(layout.bounds));
    }
    let viewport = Rect::from_min_size(panel.min, vec2(left_width, panel.height()));
    let body_clip = viewport.intersect(layout.bounds);
    let body_ui = menu::clipped_child(ui, viewport, body_clip);
    if !running_panel && body_clip.is_positive() {
        // Keep the root SteamOS Left Menu edge flush `#0E141B` without an inner bright border.
        let seam = Rect::from_min_max(
            pos2((viewport.right() - (1.5 * s).max(1.5)).max(viewport.left()), body_clip.top()),
            pos2(viewport.right(), body_clip.bottom()),
        );
        body_ui.painter().rect_filled(seam, CornerRadius::ZERO, SpPalette::GREYNEUTRAL_2);
    }

    let pad_y = 12.0 * s;
    let row_h = layout.row_height;
    let shortcut_card = shortcut.map(|running| {
        let row = shortcut_entry(running, running_panel);
        let height = shortcut_title_row_height(
            body_ui.painter(), viewport.width(), s, &row.label, row.end_mark, row_h, viewport.height(),
        );
        (row, height)
    });
    let card_height = shortcut_card.as_ref().map_or(row_h, |(_, height)| *height);
    // The eight reference rows form one contiguous grid, including Downloads → Settings.
    let row_gap = if idle_grid.is_some() { 0.0 } else { 2.0 * s };
    let divider_h = if idle_grid.is_some() { 0.0 } else { 16.0 * s };
    let content_h = pad_y * 2.0
        + (idle_rows.len() as f32) * row_h
        + (idle_rows.len().saturating_sub(2) as f32) * row_gap
        + divider_h
        + if has_running { card_height + divider_h } else { 0.0 };
    let center_h = idle_grid.map_or(viewport.height(), |g| g.center_height);
    let top_offset = root_center_offset(viewport.height(),center_h,content_h,
        idle_grid.map_or(0.0, |_| IDLE_MENU_CENTER_BIAS_CSS * s));
    let left_content_h=content_h+top_offset;
    // Clamp before painting as well as after input. On a pane/scale change,
    // the previous extent can otherwise paint an empty last row for one frame.
    let controls = model.running_game.as_ref().filter(|_| running_panel).map(build_running_game_rows)
        .or_else(||(running_panel&&!local_rows.is_empty()).then(||local_rows.clone()))
        .map(|rows|{
            // Measure once at maximum focus scale; every later row uses the
            // same stable rectangle for paint, focus, scrolling and admission.
            let rows:Vec<_>=rows.into_iter().map(|row|{
                let h=running_control_row_height(ui.painter(),right_width,s,&row.label,row_h,viewport.height());
                (row,h)
            }).collect();
            let height=2.0*pad_y+rows.iter().map(|(_,h)|*h).sum::<f32>()
                +rows.len().saturating_sub(1) as f32*row_gap;
            (rows,height)
        });
    let height = controls.as_ref().map_or(left_content_h, |(_, h)| *h);
    let drag_pane = if running_panel {
        Rect::from_min_max(viewport.right_top(), panel.max)
    } else {
        viewport
    }.intersect(layout.bounds);
    let before_clamp = scroll.pos;
    scroll.clamp(height, viewport.height());
    let drag_blocked = scroll.drawer_gesture(ui, focus, drag_pane, active && !pointer_blocked);
    scroll.clamp(height, viewport.height());
    let scroll_pos = scroll.pos;
    // Include the same measured row identities and heights used below.
    // Equal total heights can still hide a reflow when two rows trade space.
    let measured_rows = {
        use std::hash::{Hash, Hasher};
        let mut layout = std::collections::hash_map::DefaultHasher::new();
        running_panel.hash(&mut layout);
        if !running_panel {
            if let Some((row, height)) = &shortcut_card {
                row.id.hash(&mut layout);
                height.to_bits().hash(&mut layout);
            }
        }
        ui.ctx().pixels_per_point().to_bits().hash(&mut layout);
        if let Some((rows, _)) = &controls {
            for (row, h) in rows {
                row.id.hash(&mut layout);
                h.to_bits().hash(&mut layout);
            }
        }
        layout.finish()
    };
    let wheel = scroll.root_drawer_wheel_y(
        ui, focus, drag_pane, height, s, measured_rows, active && !pointer_blocked,
        stick_input || stick_delta.is_finite() && stick_delta != 0.0,
    );
    let wheel_input = wheel != 0.0 || ui.rect_contains_pointer(drag_pane.intersect(ui.clip_rect()))
        && ui.input(|i| i.raw.events.iter().any(|event| matches!(event,
            egui::Event::MouseWheel { delta, phase: egui::TouchPhase::Move, source, .. }
            if *source != egui::MouseWheelSource::Momentum && delta.y.is_finite() && delta.y != 0.0)));
    let geometry_settled = active && ui.is_visible() && ui.is_enabled()
        && extent == 1.0 && !stick_input && stick_delta == 0.0
        && !wheel_input && scroll_pos == before_clamp && scroll_pos == scroll.target
        && !ui.ctx().will_discard();
    // A blocked terminal up is not a quiet input frame. If the new owner
    // actually paints stable visible rows, preserve only their geometry for
    // a later fresh down. No old click, A, or held/mixed contact inherits it.
    let retired_up = (pointer_blocked || drag_blocked) && ui.input(|i| {
        let edge = super::super::input::primary_projection(&i.raw.events, false);
        super::super::focus::isolated_primary_release(edge)
            && i.raw.focused && i.viewport().focused != Some(false)
            && i.viewport().minimized != Some(true) && !i.pointer.any_down()
            && !i.raw.events.iter().any(|e| matches!(e, egui::Event::WindowFocused(false)))
    });
    // Preserve the existing neutral stage-change presentation: there is
    // no pointer to retire and the same-scope stamp still rejects its A.
    let quiet = geometry_settled && !drag_blocked && !retired_up;
    let register = geometry_settled && (quiet || retired_up);
    let now = MenuPresentation {
        frame: ui.ctx().cumulative_frame_nr(),
        scope,
        viewport: ui.ctx().viewport_id(),
        running: model.running_game.as_ref().map(|game| (game.app_id, game.in_game, game.can_resume, game.closing)),
        shortcut: shortcut.map(|game| (game.identity, game.in_game, game.details_available)),
        right_pane: running_panel,
        in_game_drawer: is_ingame_drawer,
    };
    // Focus is logical, including during a scroll or when a selected row is
    // clipped. An expiring replay/media row must not fall onto a neighboring
    // command merely because action admission retired its painted receipt.
    // This separate witness grants no action and never crosses a pane/scope.
    let focus_pass = active && ui.is_visible() && ui.is_enabled() && !ui.ctx().will_discard();
    let restore_recording_parent = focus_pass && selection.recording_focus_matches(now, focus.current);
    let mut recording_focus = None;
    let mut admission = selection.observe(now, quiet, register);
    if quiet && !running_panel && !is_ingame_drawer {
        admission.download_phase = download_phase;
    }
    let mut y = viewport.top() + top_offset + pad_y
        - if running_panel { 0.0 } else { scroll_pos };
    let header_y = y;
    let mut activated = None;
    let mut ambiguous=false;

    if let Some(running) = &model.running_game {
        let entry = running_game_entry(running, running_panel);
        let rect = Rect::from_min_size(pos2(viewport.left(), y), vec2(viewport.width(), row_h));
        if paint_menu_row(
            &body_ui, (!running_panel).then_some(&mut *focus), &entry, MenuPane::Root,
            rect, body_clip, s, active, running.icon_uri.as_deref(), Some(running.app_id),
            Some(&mut admission),
        ) {
            record_menu_target(&mut activated,&mut ambiguous,entry.target);
        }
        y += row_h;
        let divider = Rect::from_min_size(pos2(viewport.left(), y), vec2(viewport.width(), divider_h));
        paint_menu_divider(body_ui.painter(), divider, s);
        y += divider_h;
    }

    if let Some((entry, height)) = &shortcut_card {
        let rect = Rect::from_min_size(pos2(viewport.left(), y), vec2(viewport.width(), *height));
        if paint_menu_row(
            &body_ui, (!running_panel).then_some(&mut *focus), entry, MenuPane::Root,
            rect, body_clip, s, active, None, None, Some(&mut admission),
        ) {
            record_menu_target(&mut activated, &mut ambiguous, entry.target);
        }
        y += *height;
        let divider = Rect::from_min_size(pos2(viewport.left(), y), vec2(viewport.width(), divider_h));
        paint_menu_divider(body_ui.painter(), divider, s);
        y += divider_h;
    }

    for (idx, row) in idle_rows.iter().enumerate() {
        let rect = Rect::from_min_size(pos2(viewport.left(), y), vec2(viewport.width(), row_h));
        if paint_menu_row(
            &body_ui, (!running_panel).then_some(&mut *focus), row, MenuPane::Root, rect, body_clip, s, active, None,
            model.running_game.as_ref().map(|game| game.app_id), Some(&mut admission),
        ) {
            record_menu_target(&mut activated,&mut ambiguous,row.target);
        }
        y += row_h;
        if idx == 5 && divider_h > 0.0 {
            let div_band = Rect::from_min_size(pos2(viewport.left(), y), vec2(viewport.width(), divider_h));
            paint_menu_divider(body_ui.painter(), div_band, s);
            y += divider_h;
        } else if idx + 1 < idle_rows.len() {
            y += row_gap;
        }
    }

    let stick_delta = if stick_delta.is_finite() { stick_delta } else { 0.0 };
    if let Some((rows, height)) = controls {
        let right = Rect::from_min_max(viewport.right_top(), panel.max);
        let clip = right.intersect(layout.bounds);
        let right_ui = menu::clipped_child(ui, right, clip);
        right_ui.painter().vline(right.left(), right.y_range(), egui::Stroke::new(1.0, SpPalette::GREYNEUTRAL_8));
        let anchor = header_y.min(right.bottom() - height + pad_y).max(right.top() + pad_y);
        let mut y = anchor - scroll_pos;
        let first = rows[0].0.id;
        // Resolve an omitted opener or retired control before registering and
        // painting rows. End-of-frame geometry must not choose another command
        // or lend it the press intended for the missing row.
        if focus_pass && focus.current.is_none_or(|id| !rows.iter().any(|(row, _)| row.id == id)) {
            let closing = model.running_game.as_ref().is_some_and(|game| game.closing);
            let replacement = rows.iter().find(|(row, _)| {
                (restore_recording_parent && matches!(row.target, MainMenuTarget::GameRecording(_)))
                    || (closing && matches!(row.target, MainMenuTarget::GameDetails(_)))
            }).map_or(first, |(row, _)| row.id);
            focus.take_press();
            focus.redirect_direction(replacement);
        }
        for (row,h) in &rows {
            let rect = Rect::from_min_size(pos2(right.left(), y), vec2(right.width(), *h));
            if paint_menu_row(&right_ui, Some(&mut *focus), row, MenuPane::RunningControls, rect, clip, s, active, None,
                model.running_game.as_ref().map(|game| game.app_id), Some(&mut admission)) {
                record_menu_target(&mut activated,&mut ambiguous,row.target);
            }
            y += *h + row_gap;
        }
        if focus.current.is_some_and(|id| !focus.exists(id)) {
            focus.take_press();
            activated = None;
        }
        if focus.end(&[first], first) {
            ui.ctx().request_repaint();
        }
        if focus_pass {
            recording_focus = focus.current.filter(|id| rows.iter().any(|(row, _)| {
                row.id == *id && focus.exists(*id) && matches!(row.target,
                    MainMenuTarget::SaveRecentRecording(..) | MainMenuTarget::RecordingMedia(_))
            })).map(|id| (now, id));
        }
        primitives::sp_scroll_fades(
            right_ui.painter(), right, scroll_pos, height, SpPalette::GREYNEUTRAL_2, s,
        );
        menu::scroll_body_with_wheel(&right_ui, focus, scroll, right, height, stick_delta, active, true, wheel);
    } else {
        // The host normally restores the opener on Back. A surviving child
        // id (e.g. after a pane switch in the same frame) also identifies its
        // exact parent; never replace another valid root selection with Home.
        let child_selected = focus.current.is_some_and(|id| !focus.exists(id)
            && model.running_game.as_ref().is_some_and(|game|
                build_running_game_rows(game).iter().any(|row| row.id == id)));
        let local_child_selected = focus.current.is_some_and(|id| !focus.exists(id)
            && local_rows.iter().any(|row| row.id == id));
        if child_selected { focus.end(&[running_game_item_id(), fallback], fallback); }
        else if let Some(running) = shortcut.filter(|_| local_child_selected) {
            focus.end(&[running_shortcut_item_id(running.identity), fallback], fallback);
        } else { focus.end(&[fallback], fallback); }
        primitives::sp_scroll_fades(
            body_ui.painter(), viewport, scroll_pos, left_content_h, SpPalette::GREYNEUTRAL_2, s,
        );
        if idle_grid.is_some() && body_clip.is_positive() {
            paint_main_menu_bottom_shadow(body_ui.painter(), body_clip, s);
        }
        menu::scroll_body_with_wheel(&body_ui, focus, scroll, viewport, left_content_h, stick_delta, active, true, wheel);
    }

    let dismissed = active && dismissed_outside && !pointer_blocked && !drag_blocked
        && !ui.ctx().will_discard();
    // The row pass precedes focus-follow / wheel stepping. Recheck the
    // scroller here too, including an instantaneous reduced-motion snap.
    let settled = register && scroll.pos == scroll_pos && scroll.target == scroll_pos
        && !dismissed && !ui.ctx().will_discard();
    selection.recording_focus = if dismissed || ui.ctx().will_discard() {
        None
    } else {
        recording_focus
    };
    selection.publish(now, settled, !quiet);
    (if quiet && settled && !ambiguous { activated } else { None }, dismissed)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_textures::FrameTextures;
    use super::super::super::focus::Dir;

    #[test]
    fn m57v_retired_release_stays_retired_through_all_same_frame_passes() {
        use egui::{Event, Modifiers, PointerButton};
        use std::num::NonZeroUsize;

        let ctx = egui::Context::default();
        ctx.options_mut(|options| options.max_passes = NonZeroUsize::new(4).unwrap());
        let mut textures = FrameTextures::default();
        let mut selection = MainMenuSelection::default();
        let opener = running_game_item_id();
        let library = main_menu_item_id("library");
        let mut focus = Focus::default();
        focus.current = Some(opener);
        let running = RunningRootOwner {
            owner: 1, login: 7, account: Some((1, 8)), playing_revision: 9,
            app: Some(42), shortcut: None,
        };
        let idle = RunningRootOwner { playing_revision: 10, app: None, ..running };
        assert!(!selection.observe_running_root(running, &mut focus, library));

        let pos = pos2(64.0, 64.0);
        let click = |pressed| Event::PointerButton {
            pos, button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE,
        };

        // Holding a running-drawer contact as the menu becomes idle retires
        // its pointer even before the old contact releases over the new menu.
        let mut out = ctx.run_ui(egui::RawInput {
            events: vec![Event::PointerMoved(pos), click(true)], ..Default::default()
        }, |ui| {
            assert!(!selection.retire_stage_pointer(ui, false));
        });
        textures.finish(&mut out);
        selection.clear(); // the host's B/view fence clears receipts, not the old opener's owner
        let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
            let stage_changed = selection.observe_running_root(idle, &mut focus, library);
            assert!(stage_changed);
            assert!(selection.retire_stage_pointer(ui, stage_changed));
            assert!(selection.retired_pointer_down);
        });
        textures.finish(&mut out);

        assert_eq!(focus.current, Some(library));
        assert!(!selection.root_focus_known(opener));
        let mut release_passes = Vec::new();
        let mut out = ctx.run_ui(egui::RawInput {
            events: vec![click(false)], ..Default::default()
        }, |ui| {
            let pass = ui.ctx().current_pass_index();
            let has_raw_primary_up = ui.input(|i| i.raw.events.iter().any(|event|
                matches!(event, Event::PointerButton { button: PointerButton::Primary, pressed: false, .. })));
            release_passes.push((has_raw_primary_up, selection.retire_stage_pointer(ui, false)));
            if pass < 3 {
                ui.ctx().request_discard("Exercise menu repaint after retired release");
            }
        });
        textures.finish(&mut out);
        assert_eq!(release_passes, [(true, true), (false, true), (false, true), (false, true)]);
        assert!(!selection.retired_pointer_down);

        // Quarantine stays limited to that frame. A new gesture is live.
        for pressed in [true, false] {
            let mut out = ctx.run_ui(egui::RawInput {
                events: vec![click(pressed)], ..Default::default()
            }, |ui| assert!(!selection.retire_stage_pointer(ui, false)));
            textures.finish(&mut out);
        }
    }

    #[test]
    fn m26s_local_running_title_uses_its_measured_row_and_keeps_the_footer_clear() {
        let screen = Rect::from_min_size(pos2(19.0, 13.0), vec2(640.0, 360.0));
        for s in [1.0, 1.42, 1.5] {
            let ctx = egui::Context::default();
            let mut textures = FrameTextures::default();
            paint::set_reduced_motion_ctx(&ctx, true);
            let identity = ShortcutRunningIdentity { owner: 1, login: 8, key: Id::new("m26s"), serial: 10 };
            let shortcut = MainMenuRunningShortcut {
                identity, name: "\u{661f}\u{96f2}\u{1f680} long local title ".repeat(16),
                in_game: true, details_available: false,
            };
            let mut focus = Focus::default();
            focus.current = Some(running_shortcut_item_id(identity));
            let mut selection = MainMenuSelection::default();
            let mut scroll = Scroller::default();
            let body = compute_main_menu_layout(screen, s, true).bounds;
            let model = sample_idle_model(MainMenuRoute::Home);
            let mut open = None;
            let mut frame_time = 0.0;
            let mut frame = |dir, press, running_panel| {
                frame_time += 1.0 / 30.0;
                let mut out = ctx.run_ui(egui::RawInput {
                    screen_rect: Some(screen), time: Some(frame_time), ..Default::default()
                }, |ui| {
                    focus.begin_drawer(ui, dir, press, |_| false, true);
                    open = draw_with_shortcut(
                        &mut focus, &mut scroll, &mut selection, MainMenuScope::default(), ui,
                        screen, s, 1.0, 0.0, false, true, true, running_panel, &model,
                        Some(&shortcut), None, None, false,
                    ).0;
                });
                textures.finish(&mut out);
                let card = selection.previous.iter().find(|r| r.id == running_shortcut_item_id(identity))
                    .map(|r| r.rect);
                let home = selection.previous.iter().find(|r| r.id == main_menu_item_id("home"))
                    .map(|r| r.rect);
                let resume = build_running_shortcut_rows(&shortcut)[0].id;
                let resume = selection.previous.iter().find(|r| r.id == resume).map(|r| r.rect);
                (out, open, card, home, resume, focus.current, focus.focused().map(|(r, _)| r), scroll.pos)
            };
            frame(None, false, false);
            let (painted, action, card, home, _, _, _, _) = frame(None, false, false);
            assert_eq!(action, None);
            let (card, home) = (card.expect("registered local card"), home.expect("registered Home"));
            let (title, clip) = painted.shapes.iter().find_map(|shape| match &shape.shape {
                egui::Shape::Text(text) if text.galley.job.text == shortcut.name => Some((text, shape.clip_rect)),
                _ => None,
            }).expect("production title paint");
            assert_eq!(title.galley.rows.len(), 2, "s={s}");
            assert!(title.galley.elided);
            assert!(title.pos.y >= card.top() && title.pos.y + title.galley.size().y <= card.bottom());
            assert!(card.contains_rect(clip) && body.contains_rect(card));
            assert!((home.top() - card.bottom() - 16.0 * s).abs() < 0.01);
            assert_eq!(frame(None, true, false).1, Some(MainMenuTarget::OpenRunningShortcut(identity)));

            let (_, action, _, _, resume, _, _, _) = frame(None, false, true);
            assert_eq!(action, None);
            assert!(body.contains_rect(resume.expect("registered right-pane Resume")));
            // Returning to the root still uses the same typed card. Move through
            // real drawer focus and let the same measured canvas bring Power up.
            let (_, action, _, _, _, current, _, _) = frame(None, false, false);
            assert_eq!(action, None);
            assert_eq!(current, Some(running_shortcut_item_id(identity)));
            for row in build_idle_menu_rows(&model) {
                let (_, action, _, _, _, current, _, _) = frame(Some(Dir::Down), false, false);
                assert_eq!(action, None);
                assert_eq!(current, Some(row.id));
            }
            for _ in 0..90 {
                frame(None, false, false);
            }
            let (_, action, _, _, _, current, focused, scroll) = frame(None, false, false);
            assert_eq!(action, None);
            assert_eq!(current, Some(main_menu_item_id("power")));
            assert!(body.contains_rect(focused.expect("visible Power row")));
            assert!(scroll > 0.0);
        }
    }

    #[test]
    fn w30_shortcut_actions_use_local_identity_and_exclusive_surface() {
        let a = ShortcutRunningIdentity { owner: 1, login: 8, key: Id::new("a"), serial: 10 };
        let b = ShortcutRunningIdentity { serial: 11, ..a };
        let c = ShortcutRunningIdentity { owner: 2, ..a };
        let d = ShortcutRunningIdentity { key: Id::new("b"), ..a };
        let e = ShortcutRunningIdentity { login: 9, ..a };
        let mut running = MainMenuRunningShortcut {
            identity: a, name: "same name".into(), in_game: true, details_available: false,
        };
        let entry = shortcut_entry(&running, false);
        assert_eq!(entry.target, MainMenuTarget::OpenRunningShortcut(a));
        assert_eq!(build_running_shortcut_rows(&running)[0].target, MainMenuTarget::ResumeShortcut(a));
        for identity in [b, c, d, e] {
            running.identity = identity;
            let changed = shortcut_entry(&running, false);
            assert_ne!(entry.id, changed.id);
            assert_ne!(entry.target, changed.target);
        }
        running.identity = a;
        running.in_game = false;
        assert!(build_running_shortcut_rows(&running).is_empty());
        running.details_available = true;
        assert_eq!(build_running_shortcut_rows(&running)[0].target, MainMenuTarget::ShortcutDetails(a));
        running.in_game = true;
        assert_eq!(build_running_shortcut_rows(&running).len(), 1);
        assert_eq!(build_running_shortcut_rows(&running)[0].target, MainMenuTarget::ResumeShortcut(a));
    }

    #[test]
    fn w45_running_control_long_text_uses_bounded_measured_focus_height_and_scroll() {
        let ctx=egui::Context::default();
        let mut textures = FrameTextures::default();
        let screen=Rect::from_min_size(Pos2::ZERO,vec2(560.0,260.0));
        let s=1.5;
        let base=paint::row_height(SpMetrics::MAIN_MENU_ITEM_HEIGHT,s);
        let long="Game Recording: recording output could not be verified because the permitted sample interval ended. ".repeat(4);
        let mut frame_output = ctx.run_ui(egui::RawInput{screen_rect:Some(screen),..Default::default()},|ui|{
            let width=190.0;
            let h=running_control_row_height(ui.painter(),width,s,&long,base,160.0);
            assert!(h>base&&h<=160.0);
            assert_eq!(running_control_row_height(ui.painter(),420.0,s,"Exit game",base,160.0),base);
            let tiny=running_control_row_height(ui.painter(),width,s,&long,base,base+2.0);
            assert!(tiny>=base&&tiny<=base+2.0);
            let r=Rect::from_min_size(pos2(245.0,10.0),vec2(width,h));
            let row=MainMenuRow{id:main_menu_item_id("running-recording"),icon:icons::CAMERA,label:long.clone(),
                end_mark:"",active_route:false,danger:false,target:MainMenuTarget::GameRecording(42)};
            let mut focus=Focus::default();
            focus.current=Some(row.id);
            focus.begin_drawer(ui,None,false,|_|false,true);
            paint_menu_row(ui,Some(&mut focus),&row,MenuPane::RunningControls,r,screen,s,true,None,Some(42),None);
            assert_eq!(focus.focused().unwrap().0,r);
            let mut scroll=Scroller::default();
            let total=base+h+base+24.0*s;
            let clip=Rect::from_min_size(screen.min,vec2(screen.width(),h));
            scroll.reveal(base,base+h,clip.height(),10.0);
            scroll.clamp(total,clip.height());
            assert!(scroll.target>=base-0.01);
        });
        textures.finish(&mut frame_output);
    }

    #[test]
    fn w45_expired_replay_row_returns_to_recording_parent_without_dispatch() {
        let ctx=egui::Context::default();
        let mut textures = FrameTextures::default();
        let mut model=sample_idle_model(MainMenuRoute::Home);
        let launch=(101,42,12);
        let ticket=std::time::Instant::now();
        model.running_game=Some(MainMenuRunningGame{app_id:42,name:"Synthetic".into(),icon_uri:None,in_game:true,can_resume:true,closing:false, controls_available: true,
            guides: Ok(None), achievement_notice: None, notes_available:false,recording_available:true,recording:Some(RunningRecording{launch,
                sealed_ticket:Some(ticket),savable_ms:Some(3000),recent:None}),can_switch_windows:false});
        let replay=main_menu_item_id("running-save-replay").with((launch,ticket));
        let recording=main_menu_item_id("running-recording");
        let scope=MainMenuScope{owner:101,login:7,playing_revision:12,page:8, account: None};
        let mut focus=Focus::default();focus.current=Some(replay);
        let mut scroll=Scroller::default();let mut selection=MainMenuSelection::default();
        let screen=Rect::from_min_size(Pos2::ZERO,vec2(1280.0,720.0));
        let mut frame=|model:&MainMenuModel,focus:&mut Focus,scroll:&mut Scroller,selection:&mut MainMenuSelection,
            screen:Rect,s:f32,press:bool|{
            let mut act=None;
            let mut frame_output = ctx.run_ui(egui::RawInput{screen_rect:Some(screen),..Default::default()},|ui|{
                focus.begin_drawer(ui,None,press,|_|false,true);
                act=draw(focus,scroll,selection,scope,ui,screen,s,1.0,0.0,false,true,true,true,model,None).0;
            });
            textures.finish(&mut frame_output);
            act
        };
        assert_eq!(frame(&model,&mut focus,&mut scroll,&mut selection,screen,1.0,false),None);
        assert_eq!(focus.current,Some(replay));
        let running=model.running_game.as_mut().unwrap();
        running.recording.as_mut().unwrap().sealed_ticket=None;
        running.recording.as_mut().unwrap().savable_ms=None;
        let compact=Rect::from_min_size(Pos2::ZERO,vec2(580.0,300.0));
        assert_eq!(frame(&model,&mut focus,&mut scroll,&mut selection,compact,1.5,true),None);
        assert_eq!(focus.current,Some(recording));
        assert!(!focus.exists(replay));
    }

    #[test]
    fn w52_replay_replacement_while_scrolling_restores_only_its_recording_parent() {
        use std::time::{Duration, Instant};
        for s in [1.0, 1.25, 1.5] {
            let ctx = egui::Context::default();
            let mut textures = FrameTextures::default();
            let mut model = sample_idle_model(MainMenuRoute::Home);
            let launch = (101, 42, 12);
            let ticket = Instant::now();
            let replacement = ticket + Duration::from_millis(1);
            model.running_game = Some(MainMenuRunningGame {
                app_id: 42, name: "Synthetic".into(), icon_uri: None, in_game: true, can_resume: true, closing: false, controls_available: true,
                guides: Ok(None), achievement_notice: None, notes_available: false, recording_available: true, can_switch_windows: false,
                recording: Some(RunningRecording { launch, sealed_ticket: Some(ticket),
                    savable_ms: Some(3000), recent: None }),
            });
            let replay = main_menu_item_id("running-save-replay").with((launch, ticket));
            let new_replay = main_menu_item_id("running-save-replay").with((launch, replacement));
            let recording = main_menu_item_id("running-recording");
            let scope = MainMenuScope { owner: 101, login: 7, playing_revision: 12, page: 8, account: None };
            let mut focus = Focus::default();
            focus.current = Some(replay);
            let mut scroll = Scroller::default();
            let mut selection = MainMenuSelection::default();
            let screen = Rect::from_min_size(Pos2::ZERO, vec2(580.0, 300.0));
            let mut frame = |model: &MainMenuModel, focus: &mut Focus, scroll: &mut Scroller,
                         selection: &mut MainMenuSelection, delta: f32, press: bool| {
                let mut act = None;
                let mut frame_output = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                    focus.begin_drawer(ui, None, press, |_| false, true);
                    act = draw(focus, scroll, selection, scope, ui, screen, s, 1.0,
                        delta, delta != 0.0, true, true, true, model, None).0;
                });
                textures.finish(&mut frame_output);
                act
            };
            assert_eq!(frame(&model, &mut focus, &mut scroll, &mut selection, 20.0, false), None);
            assert_eq!(focus.current, Some(replay));
            assert!(selection.stamp.is_none(), "scroll has retired action receipts");
            assert!(selection.previous.is_empty());
            let (before, id) = selection.recording_focus.expect("logical focus remains registered");
            let next = MenuPresentation { frame: before.frame + 1, ..before };
            assert_eq!(id, replay);
            assert!(selection.recording_focus_matches(next, Some(replay)));
            for scope in [
                MainMenuScope { owner: 102, ..scope },
                MainMenuScope { login: 8, ..scope },
                MainMenuScope { playing_revision: 13, ..scope },
                MainMenuScope { page: 9, ..scope },
            ] {
                assert!(!selection.recording_focus_matches(MenuPresentation { scope, ..next }, Some(replay)));
            }
            assert!(!selection.recording_focus_matches(MenuPresentation { right_pane: false, ..next }, Some(replay)));
            assert!(!selection.recording_focus_matches(MenuPresentation { frame: next.frame + 1, ..next }, Some(replay)));
            assert!(!selection.recording_focus_matches(next, Some(recording)));
            model.running_game.as_mut().unwrap().recording.as_mut().unwrap().sealed_ticket = Some(replacement);
            assert_eq!(frame(&model, &mut focus, &mut scroll, &mut selection, 0.0, true), None,
                "old A cannot select the replacement ticket or restored parent");
            assert!(!focus.exists(replay));
            assert!(focus.exists(new_replay));
            assert_eq!(focus.current, Some(recording), "same active pane restores Recording at {s}");
        }
    }

    #[test]
    fn w52_stale_running_pointer_release_cannot_refocus_a_different_command() {
        use egui::{Event, Modifiers, PointerButton};
        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 900.0));
        let model = MainMenuModel {
            running_game: Some(MainMenuRunningGame {
                app_id: 42, name: "Synthetic".into(), icon_uri: None, in_game: true, can_resume: true, closing: false, controls_available: true,
                guides: Ok(None), achievement_notice: None, notes_available: false, recording_available: false, recording: None, can_switch_windows: false,
            }), ..sample_idle_model(MainMenuRoute::Home)
        };
        let scope = MainMenuScope { owner: 1, login: 2, playing_revision: 3, page: 4, account: None };
        let changed = MainMenuScope { playing_revision: 4, ..scope };
        let resume = main_menu_item_id("resume-game");
        let stop = main_menu_item_id("stop");
        let mut focus = Focus::default();
        let mut scroll = Scroller::default();
        let mut selection = MainMenuSelection::default();
        let mut frame = |focus: &mut Focus, scroll: &mut Scroller, selection: &mut MainMenuSelection,
                     scope: MainMenuScope, events: Vec<Event>| {
            let mut act = None;
            let mut frame_output = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), events, ..Default::default() }, |ui| {
                focus.begin_drawer(ui, None, false, |_| false, true);
                act = draw(focus, scroll, selection, scope, ui, screen, 1.0, 1.0,
                    0.0, false, true, true, true, &model, None).0;
            });
            textures.finish(&mut frame_output);
            act
        };
        assert_eq!(frame(&mut focus, &mut scroll, &mut selection, scope, vec![]), None);
        assert_eq!(frame(&mut focus, &mut scroll, &mut selection, scope, vec![]), None);
        assert_eq!(focus.current, Some(resume));
        let pos = selection.previous.iter().find(|row| row.id == stop).expect("painted Exit").rect.center();
        let button = |pressed| Event::PointerButton { pos, button: PointerButton::Primary,
            pressed, modifiers: Modifiers::NONE };
        assert_eq!(frame(&mut focus, &mut scroll, &mut selection, scope,
            vec![Event::PointerMoved(pos), button(true)]), None);
        // An independent logical return has selected Resume while the old
        // contact is still down. Its late release belongs to neither new row.
        focus.current = Some(resume);
        focus.by_pointer = false;
        assert_eq!(frame(&mut focus, &mut scroll, &mut selection, changed, vec![button(false)]), None);
        assert_eq!(focus.current, Some(resume));
    }

    #[test]
    fn w52_root_stage_retires_held_touch_through_release() {
        use egui::{Event, Modifiers, PointerButton};

        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 900.0));
        let idle = sample_idle_model(MainMenuRoute::Home);
        let running = MainMenuModel {
            running_game: Some(MainMenuRunningGame {
                app_id: 42, name: "Synthetic".into(), icon_uri: None, in_game: true, can_resume: true, closing: false, controls_available: true,
                guides: Ok(None), achievement_notice: None, notes_available: false, recording_available: false, recording: None,
                can_switch_windows: false,
            }), ..sample_idle_model(MainMenuRoute::Home)
        };
        for scale in [1.42, 1.50] {
            for (old, new) in [(&idle, &running), (&running, &idle)] {
                let ctx = egui::Context::default();
                let mut textures = FrameTextures::default();
                paint::set_reduced_motion_ctx(&ctx, scale == 1.50);
                let mut selection = MainMenuSelection::default();
                let mut scroll = Scroller::default();
                let mut focus = Focus::default();
                let power = main_menu_item_id("power");
                focus.current = Some(power);
                let scope = MainMenuScope { owner: 1, login: 2, playing_revision: 3, page: 4, account: None };
                let next = MainMenuScope { playing_revision: 4, ..scope };
                let pos = pos2(screen.right() - 20.0, screen.top() + 80.0);
                // Wayland's primary pointer projection, well outside either body.
                let button = |pressed| Event::PointerButton {
                    pos, button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE,
                };
                let mut frame = |model, scope, events, press, active| {
                    let mut result = (None, false);
                    let mut frame_output = ctx.run_ui(egui::RawInput {
                        screen_rect: Some(screen), events, ..Default::default()
                    }, |ui| {
                        focus.begin_drawer(ui, None, press, |_| false, true);
                        result = draw(&mut focus, &mut scroll, &mut selection, scope, ui,
                            screen, scale, 1.0, 0.0, false, active, true, false, model, None);
                    });
                    textures.finish(&mut frame_output);
                    (result, focus.current)
                };
                assert_eq!(frame(old, scope, vec![], false, true), ((None, false), Some(power)));
                assert_eq!(frame(old, scope, vec![Event::PointerMoved(pos), button(true)], false, true),
                    ((None, false), Some(power)));
                assert_eq!(frame(new, next, vec![], true, true), ((None, false), Some(power)));
                assert_eq!(frame(new, next, vec![], false, true), ((None, false), Some(power)));
                assert_eq!(frame(new, next, vec![button(false)], false, true), ((None, false), Some(power)),
                    "the old scrim contact cannot close or select in the changed stage");
                assert_eq!(frame(new, next, vec![button(true)], false, true), ((None, false), Some(power)));
                assert_eq!(frame(new, next, vec![button(false)], false, true), ((None, true), Some(power)),
                    "a distinct new outside click still dismisses");
            }
        }
    }

    #[test]
    fn w50_running_root_focus_belongs_to_the_painted_game_launch() {
        use crate::bigpicture::focus::Dir;

        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 720.0));
        let game = |app_id| MainMenuRunningGame {
            app_id,
            name: "Synthetic".into(),
            icon_uri: None,
            in_game: true, can_resume: true, closing: false, controls_available: true,
            guides: Ok(None), achievement_notice: None, notes_available: false,
            recording_available: false,
            recording: None,
            can_switch_windows: false,
        };
        let root_id = running_game_item_id();
        let home_id = main_menu_item_id("home");
        let stay = Some(root_id);
        let home = Some(home_id);
        let scope = MainMenuScope {
            owner: 101,
            login: 7,
            playing_revision: 12,
            page: 8,
            account: None,
        };
        let mut focus = Focus::default();
        focus.current = stay;
        let mut scroll = Scroller::default();
        let mut selection = MainMenuSelection::default();
        let mut frame = |playing: Option<AppId>, scope, dir, stick_input, press| {
            let model = MainMenuModel {
                running_game: playing.map(game),
                ..sample_idle_model(MainMenuRoute::Home)
            };
            let mut target = None;
            let mut frame_output = ctx.run_ui(
                egui::RawInput { screen_rect: Some(screen), ..Default::default() },
                |ui| {
                    focus.begin_drawer(ui, dir, press, |_| false, true);
                    target = draw(
                        &mut focus, &mut scroll, &mut selection, scope, ui,
                        screen, 1.0, 1.0, 0.0, stick_input, true, true, false, &model, None,
                    ).0;
                },
            );
            textures.finish(&mut frame_output);
            (target, focus.current)
        };

        assert_eq!(frame(Some(42), scope, None, false, false), (None, stay));
        // Clear the ordinary quiet-frame gate without changing the focused row.
        assert_eq!(frame(Some(42), scope, None, true, false), (None, stay));
        let replacement = MainMenuScope { playing_revision: 13, ..scope };
        assert_eq!(frame(Some(43), replacement, None, false, true), (None, home));
        assert_eq!(frame(Some(43), replacement, None, false, false), (None, home));
        assert_eq!(
            frame(Some(43), replacement, None, false, true),
            (Some(MainMenuTarget::Tab(Tab::Home)), home),
        );
        assert_eq!(
            frame(Some(43), replacement, Some(Dir::Up), false, false),
            (None, stay),
        );
        assert_eq!(
            frame(Some(43), replacement, None, false, true),
            (Some(MainMenuTarget::OpenRunningGame(43)), stay),
        );

        let restart = MainMenuScope { playing_revision: 14, ..replacement };
        assert_eq!(frame(Some(43), restart, None, false, true), (None, home));
        assert_eq!(frame(Some(43), restart, Some(Dir::Up), false, false), (None, stay));
        let exited = MainMenuScope { playing_revision: 15, ..restart };
        assert_eq!(frame(None, exited, None, false, true), (None, home));
    }

    #[test]
    fn w52_running_back_only_restores_the_opener_for_the_same_launch() {
        let root = running_game_item_id();
        let home = main_menu_item_id("home");
        let scope = MainMenuScope { owner: 1, login: 2, playing_revision: 3, page: 4, account: None };
        for (direct, next_app, next_scope) in [
            (false, Some(42), scope),
            (false, Some(42), MainMenuScope { playing_revision: 5, ..scope }),
            (true, Some(43), MainMenuScope { playing_revision: 5, ..scope }),
            (true, Some(42), MainMenuScope { owner: 5, login: 6, ..scope }),
            (false, None, MainMenuScope { playing_revision: 5, ..scope }),
        ] {
            let ctx = egui::Context::default();
            let mut textures = FrameTextures::default();
            let screen = Rect::from_min_size(pos2(19.0, 13.0), vec2(1024.0, 640.0));
            let model = |app: Option<AppId>| MainMenuModel {
                running_game: app.map(|app_id| MainMenuRunningGame {
                    app_id, name: "Same synthetic title".into(), icon_uri: None, in_game: true, can_resume: true, closing: false, controls_available: true,
                    guides: Ok(None), achievement_notice: None, notes_available: false, recording_available: false,
                    recording: None, can_switch_windows: false,
                }),
                ..sample_idle_model(MainMenuRoute::Home)
            };
            let mut selection = MainMenuSelection::default();
            let mut focus = Focus::default();
            let mut scroll = Scroller::default();
            let mut frame = |selection: &mut MainMenuSelection, focus: &mut Focus,
                         scroll: &mut Scroller, model: &MainMenuModel, scope, right, press| {
                let mut result = None;
                let mut frame_output = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                    focus.begin_drawer(ui, None, press, |_| false, true);
                    result = draw(focus, scroll, selection, scope, ui, screen, 1.5, 1.0,
                        0.0, false, true, true, right, model, None).0;
                });
                textures.finish(&mut frame_output);
                result
            };
            if !direct {
                focus.current = Some(root);
                assert_eq!(frame(&mut selection, &mut focus, &mut scroll,
                    &model(Some(42)), scope, false, false), None);
                selection.clear();
            }
            focus = Focus::default();
            focus.current = Some(main_menu_item_id("resume-game"));
            assert_eq!(frame(&mut selection, &mut focus, &mut scroll,
                &model(Some(42)), scope, true, false), None);
            // The actual B handler changes views before the next draw and
            // restores the fixed opener ID. It must not transfer its owner.
            selection.clear();
            focus = Focus::default();
            focus.current = Some(root);
            scroll = Scroller::default();
            let same = next_app == Some(42) && next_scope == scope;
            assert_eq!(frame(&mut selection, &mut focus, &mut scroll,
                &model(next_app), next_scope, false, true), None);
            assert_eq!(focus.current, Some(if same { root } else { home }));
            assert_eq!(frame(&mut selection, &mut focus, &mut scroll,
                &model(next_app), next_scope, false, false), None);
            assert_eq!(focus.current, Some(if same { root } else { home }));
        }
    }

    #[test]
    fn w50_running_exit_reveals_and_activates_above_the_footer_at_100_to_150_percent() {
        use crate::bigpicture::focus::Dir;

        let screen = Rect::from_min_size(Pos2::ZERO, vec2(640.0, 360.0));
        let running = MainMenuRunningGame {
            app_id: 42,
            name: "Synthetic".into(),
            icon_uri: None,
            in_game: true, can_resume: true, closing: false, controls_available: true,
            guides: Ok(None), achievement_notice: None, notes_available: true,
            recording_available: true,
            recording: None,
            can_switch_windows: false,
        };
        let rows = build_running_game_rows(&running);
        let model = MainMenuModel {
            running_game: Some(running),
            ..sample_idle_model(MainMenuRoute::Home)
        };
        for s in [1.0, 1.25, 1.5] {
            let ctx = egui::Context::default();
            let mut textures = FrameTextures::default();
            let mut focus = Focus::default();
            let mut scroll = Scroller::default();
            let mut selection = MainMenuSelection::default();
            let mut time = 0.0;
            let bounds = compute_main_menu_bounds(screen, s, true);
            let mut frame = |dir, press| {
                time += 1.0 / 30.0;
                let mut target = None;
                let mut frame_output = ctx.run_ui(
                    egui::RawInput {
                        screen_rect: Some(screen),
                        time: Some(time),
                        ..Default::default()
                    },
                    |ui| {
                        focus.begin_drawer(ui, dir, press, |_| false, true);
                        target = draw(
                            &mut focus, &mut scroll, &mut selection, MainMenuScope::default(),
                            ui, screen, s, 1.0, 0.0, false, true, true, true, &model, None,
                        ).0;
                    },
                );
                textures.finish(&mut frame_output);
                (target, focus.current, focus.focused().map(|(r, _)| r), scroll.pos)
            };
            assert_eq!(frame(None, false).1, Some(rows[0].id));
            for row in &rows[1..] {
                let (act, current, _, _) = frame(Some(Dir::Down), false);
                assert_eq!(act, None, "navigation cannot dispatch at scale {s}");
                assert_eq!(current, Some(row.id), "row unreachable at scale {s}");
            }
            // Let the production scroller settle through regular egui frames.
            for _ in 0..90 {
                frame(None, false);
            }
            let (act, current, rect, pos) = frame(None, true);
            assert!(pos > 0.0, "case did not exercise scrolling at scale {s}");
            assert!(bounds.contains_rect(rect.unwrap()), "Exit clipped at scale {s}");
            assert_eq!(current, Some(main_menu_item_id("stop")));
            assert_eq!(act, Some(MainMenuTarget::ExitGame(42)));
        }
    }

    #[test]
    fn w51_running_exit_uses_clipped_offset_host_aperture_for_focus_and_touch() {
        use crate::bigpicture::focus::Dir;
        use egui::{Event, Modifiers, PointerButton};
        let screen = Rect::from_min_size(pos2(37.0, 23.0), vec2(640.0, 360.0));
        let host = Rect::from_min_max(screen.min + vec2(12.0, 9.0), screen.max - vec2(27.0, 52.0));
        let game = MainMenuRunningGame {
            app_id: 42, name: "Synthetic long game title for clipped viewport".repeat(3),
            icon_uri: None, in_game: true, can_resume: true, closing: false, controls_available: true, guides: Ok(None), achievement_notice: None, notes_available: true,
            recording_available: true, recording: None, can_switch_windows: false,
        };
        let rows = build_running_game_rows(&game);
        let model = MainMenuModel {
            running_game: Some(game), ..sample_idle_model(MainMenuRoute::Home)
        };
        let scope = MainMenuScope { owner: 1, login: 2, playing_revision: 3, page: 4, account: None };
        let changed = MainMenuScope { playing_revision: 5, ..scope };
        let key = main_menu_item_id("stop");
        let click = |pos, pressed| Event::PointerButton {
            pos, button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE,
        };
        for s in [1.0, 1.25, 1.5] {
            let ctx = egui::Context::default();
            let mut textures = FrameTextures::default();
            let mut focus = Focus::default();
            let mut scroll = Scroller::default();
            let mut selection = MainMenuSelection::default();
            let actual = compute_main_menu_bounds(screen, s, true).intersect(host);
            let mut time = 0.0;
            let mut frame = |dir, press, events, owner, extent| {
                time += 1.0 / 30.0;
                let mut target = None;
                let mut frame_output = ctx.run_ui(egui::RawInput {
                    screen_rect: Some(screen), time: Some(time), events, ..Default::default()
                }, |ui| {
                    ui.set_clip_rect(host);
                    focus.begin_drawer(ui, dir, press, |_| false, true);
                    target = draw(&mut focus, &mut scroll, &mut selection, owner, ui,
                        screen, s, extent, 0.0, false, true, true, true, &model, None).0;
                });
                textures.finish(&mut frame_output);
                (target, focus.current, focus.focused().map(|(r, _)| r))
            };
            assert_eq!(frame(None, false, vec![], scope, 1.0).1, Some(rows[0].id));
            for row in &rows[1..] {
                let (target, focused, _) = frame(Some(Dir::Down), false, vec![], scope, 1.0);
                assert_eq!(target, None);
                assert_eq!(focused, Some(row.id));
            }
            for _ in 0..90 { frame(None, false, vec![], scope, 1.0); }
            let (target, focused, rect) = frame(None, false, vec![], scope, 1.0);
            assert_eq!(target, None);
            assert_eq!(focused, Some(key));
            let rect = rect.expect("real focused Exit row");
            assert!(actual.contains_rect(rect), "Exit row escaped host aperture at {s}: {rect:?}");
            let pos = rect.center();
            assert_eq!(frame(None, false, vec![Event::PointerMoved(pos), click(pos, true)], scope, 1.0).0, None);
            assert_eq!(frame(None, false, vec![click(pos, false)], changed, 1.0).0, None,
                "stale release may not select a new launch");
            assert_eq!(frame(None, true, vec![], changed, 0.95).0, None,
                "moving drawer may not select the dangerous opener");
            frame(None, false, vec![], changed, 1.0);
            let (_, focused, rect) = frame(None, false, vec![], changed, 1.0);
            assert_eq!(focused, Some(key));
            let rect = rect.unwrap();
            assert!(actual.contains_rect(rect));
            let pos = rect.center();
            assert_eq!(frame(None, false, vec![Event::PointerMoved(pos), click(pos, true)], changed, 1.0).0, None);
            assert_eq!(frame(None, false, vec![click(pos, false)], changed, 1.0).0,
                Some(MainMenuTarget::ExitGame(42)), "fresh touch opens the review, not a command");
        }
    }

    #[test]
    fn m46c_long_running_controls_reflow_retires_previous_action_receipts() {
        use egui::{Event, Modifiers, PointerButton, Shape};
        let label = "Game information and additional details\nfor this game".to_owned();
        for view_scale in [1.0_f32, 1.42, 1.5] {
            for text_scale in [1.0_f32, 1.3] {
                let ctx = egui::Context::default();
                super::super::install_main_menu_test_fonts(&ctx);
                let mut textures = crate::test_textures::FrameTextures::default();
                let mut selection = MainMenuSelection::default();
                let mut game = MainMenuRunningGame {
                    app_id: 42,
                    name: "A long synthetic running Steam game name".repeat(4),
                    icon_uri: None,
                    in_game: true,
                    can_resume: true,
                    closing: false,
                    controls_available: true,
                    guides: Ok(None),
                    achievement_notice: None,
                    notes_available: false,
                    recording_available: false,
                    recording: None,
                    can_switch_windows: false,
                };
                let scope = MainMenuScope { owner: 1, login: 1, playing_revision: 41,
                    page: 1, account: Some((1, 1)) };
                let width = 206.0 * view_scale;
                let contact_pos = pos2(40.0, 38.0);
                let button = |pressed| Event::PointerButton {
                    pos: contact_pos,
                    button: PointerButton::Primary,
                    pressed,
                    modifiers: Modifiers::NONE,
                };
                let resume = MainMenuTarget::ResumeGame(42);
                let exit = MainMenuTarget::ExitGame(42);
                let details = MainMenuTarget::GameDetails(42);
                let home = MainMenuTarget::Tab(Tab::Home);
                let mut frame = |game: Option<&MainMenuRunningGame>, s: f32, revision,
                                 events, retire: bool, passive: bool| {
                    let mut paints = Vec::new();
                    let mut selectable = Vec::new();
                    let mut passive_geometry = Vec::new();
                    let mut blocked = false;
                    let mut out = ctx.run_ui(egui::RawInput {
                        screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(780.0, 1000.0))),
                        events, ..Default::default()
                    }, |ui| {
                        let now = MenuPresentation {
                            frame: ui.ctx().cumulative_frame_nr(),
                            scope: MainMenuScope { playing_revision: revision, ..scope },
                            viewport: ui.ctx().viewport_id(),
                            running: game.map(|g| (g.app_id, g.in_game, g.can_resume, g.closing)),
                            shortcut: None, right_pane: game.is_some(), in_game_drawer: true,
                        };
                        blocked = selection.retire_stage_pointer(ui, retire);
                        let model = MainMenuModel {
                            active_route: MainMenuRoute::Home,
                            running_game: None,
                            settings_update_pending: false,
                        };
                        let mut rows = game.map(build_running_game_rows)
                            .unwrap_or_else(|| build_idle_menu_rows(&model).to_vec());
                        if let Some(row) = rows.iter_mut().find(|row| row.target == details) {
                            row.label.clone_from(&label);
                        }
                        let mut lane = selection.observe(now, !passive, true);
                        let mut top = 20.0;
                        for row in &rows {
                            let base = 48.0 * s;
                            let h = if game.is_some() {
                                running_control_row_height(ui.painter(), width, s, &row.label, base, 720.0)
                            } else { base };
                            let rect = Rect::from_min_size(pos2(16.0, top), vec2(width, h));
                            let (allowed, passive_only) = lane.presented(row, rect, true);
                            if allowed { selectable.push(row.target); }
                            if passive_only { passive_geometry.push(row.target); }
                            if row.target == details {
                                let p = ui.painter().with_clip_rect(rect);
                                let mut icon = None;
                                paint_main_menu_row_face(&p, rect, MenuPane::RunningControls, s,
                                    &row.label, "", row.icon, row.danger, false,
                                    MenuTitle::Ordinary, true, 1.0, false, 1.1,
                                    |r| { icon = Some(r); true });
                                paints.push((rect, icon.expect("painted icon column")));
                            }
                            top = rect.bottom();
                        }
                        selection.publish(now, true, passive);
                    });
                    textures.finish(&mut out);
                    if game.is_some() {
                        let (rect, icon) = paints[0];
                        let (text, clip) = out.shapes.iter().find_map(|shape| match &shape.shape {
                            Shape::Text(t) if t.galley.job.text == label => Some((t, shape.clip_rect)),
                            _ => None,
                        }).expect("real running row galley");
                        let ink = text.galley.mesh_bounds.translate(text.pos.to_vec2());
                        assert!(text.galley.rows.len() >= 2);
                        assert!(rect.contains_rect(icon) && rect.contains_rect(clip));
                        assert!(icon.right() < clip.left() && clip.expand(0.05).contains_rect(ink));
                    } else {
                        assert!(paints.is_empty(), "idle must not paint the retired game control");
                    }
                    (selectable, passive_geometry, blocked)
                };

                assert!(frame(Some(&game), view_scale, 41, vec![], false, false).0.is_empty());
                let stable = frame(Some(&game), view_scale, 41, vec![], false, false).0;
                assert!(stable.contains(&resume) && stable.contains(&exit));
                let held = frame(Some(&game), view_scale, 41, vec![button(true)], false, false);
                assert!(!held.2, "new contact remains with the running pane");
                game.can_resume = false;
                game.closing = true;
                let closing = frame(Some(&game), view_scale * text_scale, 41, vec![], true, false);
                assert!(closing.0.is_empty() && closing.2, "reflow cannot spend old A or contact");
                let idle = frame(None, view_scale * text_scale, 42, vec![button(false)], true, true);
                assert!(idle.0.is_empty() && idle.2, "old contact release cannot enter new root");
                let first = frame(None, view_scale * text_scale, 42, vec![], false, false);
                assert!(first.0.is_empty() && first.1.contains(&home) && !first.2,
                    "retired release publishes only geometry");
                let next = frame(None, view_scale * text_scale, 42, vec![], false, false);
                assert!(next.0.contains(&home) && !next.0.contains(&resume) && !next.0.contains(&exit),
                    "fresh input may select only the now-stable root");
            }
        }
    }

    #[test]
    fn m49s_exit_preserves_surviving_root_focus_and_requires_fresh_input() {
        use egui::{Event, Modifiers, PointerButton};

        let screen = Rect::from_min_size(pos2(31.0, 17.0), vec2(660.0, 530.0));
        let host = Rect::from_min_max(screen.min + vec2(9.0, 8.0), screen.max - vec2(7.0, 127.0));
        let idle = sample_idle_model(MainMenuRoute::Library);
        let title = "Synthetic long running game title ".repeat(18);
        let running = MainMenuModel {
            running_game: Some(MainMenuRunningGame {
                app_id: 42, name: title.clone(), icon_uri: None,
                in_game: true, can_resume: true, closing: false, controls_available: true,
                guides: Ok(None), achievement_notice: None, notes_available: true,
                recording_available: false, recording: None, can_switch_windows: false,
            }),
            ..sample_idle_model(MainMenuRoute::Library)
        };
        let before = MainMenuScope { owner: 1, login: 2, playing_revision: 3, page: 4, account: None };
        let after = MainMenuScope { playing_revision: 4, ..before };
        let restarted = MainMenuScope { playing_revision: 5, ..before };
        let opener = running_game_item_id();
        let library = main_menu_item_id("library");
        let store = main_menu_item_id("store");
        let click = |pos, pressed| Event::PointerButton {
            pos, button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE,
        };

        for scale in [1.0, 1.42, 1.50] {
            let ctx = egui::Context::default();
            let mut textures = FrameTextures::default();
            paint::set_reduced_motion_ctx(&ctx, true);
            let mut focus = Focus::default();
            // Store is a selected permanent row, but Library owns the marker.
            focus.current = Some(store);
            let mut scroll = Scroller::default();
            let mut selection = MainMenuSelection::default();
            let mut now = 0.0;
            let mut frame = |model: &MainMenuModel, scope, pressed, events| {
                now += 1.0 / 30.0;
                let mut result = (None, false);
                let mut output = ctx.run_ui(egui::RawInput {
                    screen_rect: Some(screen), time: Some(now), events, ..Default::default()
                }, |ui| {
                    ui.set_clip_rect(host);
                    focus.begin_drawer(ui, None, pressed, |_| false, true);
                    result = draw(&mut focus, &mut scroll, &mut selection, scope, ui,
                        screen, scale, 1.0, 0.0, false, true, true, false, model, None);
                });
                textures.finish(&mut output);
                let title_paint = output.shapes.iter().find_map(|shape| match &shape.shape {
                    egui::Shape::Text(text) if text.galley.job.text == title =>
                        Some((text.galley.elided, text.galley.rows.len(), shape.clip_rect)),
                    _ => None,
                });
                let rect = |id| selection.previous.iter().find(|row| row.id == id).map(|row| row.rect);
                (
                    result, focus.current, rect(opener), rect(store), rect(library), title_paint,
                    selection.native_footer_row_available(opener),
                )
            };

            frame(&running, before, false, vec![]);
            let first = frame(&running, before, false, vec![]);
            assert_eq!(first.1, Some(store));
            let game = first.2.expect("running entry must be registered");
            let old_store = first.3.expect("visible running-era Store");
            let (elided, rows, clip) = first.5.expect("actual long title paint");
            assert!(elided && rows == 1 && game.contains_rect(clip) && host.contains_rect(clip));
            assert!(first.6, "visible game row is initially available to the native footer");
            let down = old_store.center();
            let pressed = frame(&running, before, false, vec![Event::PointerMoved(down), click(down, true)]);
            assert_eq!(pressed.0, (None, false));

            // Teardown between down and up moves the permanent rows: the
            // retained Store focus is not replaced by the active Library.
            let gone = frame(&idle, after, true, vec![]);
            assert_eq!(gone.0, (None, false), "old A must not pick the changed presentation");
            assert_eq!(gone.1, Some(store), "active Library must not steal live Store");
            assert!(gone.2.is_none() && gone.5.is_none() && !gone.6);
            let released = frame(&idle, after, false, vec![click(down, false)]);
            assert_eq!(released.0, (None, false), "old click must not select a shifted row");
            assert_eq!(released.1, Some(store));
            let settled = frame(&idle, after, false, vec![]);
            let new_store = settled.3.expect("permanent Store is again selectable");
            assert_ne!(new_store, old_store, "the fixture must actually reflow");
            assert!(host.contains_rect(new_store) && settled.4.is_some());
            assert_eq!(frame(&idle, after, true, vec![]).0,
                (Some(MainMenuTarget::Tab(Tab::Store)), false));

            let fresh = new_store.center();
            assert_eq!(frame(&idle, after, false,
                vec![Event::PointerMoved(fresh), click(fresh, true)]).0, (None, false));
            assert_eq!(frame(&idle, after, false, vec![click(fresh, false)]).0,
                (Some(MainMenuTarget::Tab(Tab::Store)), false),
                "a distinct new click still selects the exact Store");
            assert_eq!(frame(&idle, after, false, vec![]).0, (None, false));

            // Same AppID/title comes back under a new launch. A belongs to
            // neither the departed card nor the old permanent-row geometry.
            let return_frame = frame(&running, restarted, true, vec![]);
            assert_eq!(return_frame.0, (None, false));
            assert_eq!(return_frame.1, Some(store));
            frame(&running, restarted, false, vec![]);
            assert_eq!(frame(&running, restarted, true, vec![]).0,
                (Some(MainMenuTarget::Tab(Tab::Store)), false));
        }
    }

    #[test]
    fn m52b_left_menu_repeated_launch_handoff_retires_footer_and_old_exit_pointer() {
        use egui::{Event, Modifiers, PointerButton};
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 960.0));
        let idle = sample_idle_model(MainMenuRoute::Library);
        let game = |app_id: AppId, closing: bool| MainMenuModel {
            running_game: Some(MainMenuRunningGame {
                app_id, name: "Identical synthetic long game title ".repeat(8), icon_uri: None,
                in_game: true, can_resume: !closing, closing, controls_available: true,
                guides: Ok(None), achievement_notice: None, notes_available: true,
                recording_available: true, recording: None, can_switch_windows: false,
            }),
            ..sample_idle_model(MainMenuRoute::Library)
        };
        let a = game(42,false);
        let closing = game(42,true);
        let b = game(43,false);
        let scope = MainMenuScope { owner:1, login:2, playing_revision:3, page:4, account:None };
        let started = MainMenuScope{playing_revision:4,..scope};
        let next = MainMenuScope{playing_revision:5,..scope};
        let gone = MainMenuScope{playing_revision:6,..scope};
        let root = running_game_item_id();
        let library = main_menu_item_id("library");
        let resume = main_menu_item_id("resume-game");
        let stop = main_menu_item_id("stop");
        let edge = |pos, pressed| Event::PointerButton{pos,button:PointerButton::Primary,pressed,modifiers:Modifiers::NONE};
        for scale in [1.0_f32,1.25,1.5] {
            let ctx = egui::Context::default();
            let mut textures = FrameTextures::default();
            paint::set_reduced_motion_ctx(&ctx,true);
            let mut focus=Focus::default();
            focus.current=Some(library);
            let mut selection=MainMenuSelection::default();
            let mut scroll=Scroller::default();
            let mut time=0.0;
            let mut frame=|focus:&mut Focus,selection:&mut MainMenuSelection,scroll:&mut Scroller,
                model:&MainMenuModel, scope, pane, press, events:Vec<Event>| {
                time+=1.0/30.0;
                let mut result=(None,false);
                let mut output=ctx.run_ui(egui::RawInput{screen_rect:Some(screen),time:Some(time),events,..Default::default()},|ui|{
                    focus.begin_drawer(ui,None,press, |_| false,true);
                    result=draw(focus,scroll,selection,scope,ui,screen,scale,1.0,0.0,false,true,true,pane,model,None);
                });
                textures.finish(&mut output);
                result
            };
            assert_eq!(frame(&mut focus,&mut selection,&mut scroll,&idle,scope,false,false,vec![]),(None,false));
            assert_eq!(frame(&mut focus,&mut selection,&mut scroll,&a,started,false,true,vec![]),(None,false));
            assert_eq!(focus.current,Some(library));
            let left=selection.previous.iter().find(|r|r.id==library).unwrap().rect.center();
            focus.current=Some(root);
            frame(&mut focus,&mut selection,&mut scroll,&a,started,false,false,vec![]);
            assert_eq!(frame(&mut focus,&mut selection,&mut scroll,&a,started,false,true,vec![]).0,Some(MainMenuTarget::OpenRunningGame(42)));
            // Same behavior as the owning Menu::set_view: retire presentation,
            // never transfer its receipt to the right pane.
            selection.clear(); focus=Focus::default();focus.current=Some(resume);scroll=Scroller::default();
            frame(&mut focus,&mut selection,&mut scroll,&a,started,true,false,vec![]);
            frame(&mut focus,&mut selection,&mut scroll,&a,started,true,false,vec![]);
            let rows=build_running_game_rows(a.running_game.as_ref().unwrap());
            assert_eq!(rows.iter().map(|r|r.target).collect::<Vec<_>>(),vec![
                MainMenuTarget::ResumeGame(42),MainMenuTarget::ControllerSettings(42),MainMenuTarget::GameDetails(42),
                MainMenuTarget::Achievements(42),MainMenuTarget::Guides(42,None),MainMenuTarget::Notes(42),
                MainMenuTarget::GameRecording(42),MainMenuTarget::ExitGame(42)]);
            assert!(selection.previous.iter().all(|r|rows.iter().any(|row|row.target==r.target)));
            // Painted inactive root rows must not be a left-side action or dismiss the right pane.
            assert_eq!(frame(&mut focus,&mut selection,&mut scroll,&a,started,true,false,vec![Event::PointerMoved(left),edge(left,true)]),(None,false));
            assert_eq!(frame(&mut focus,&mut selection,&mut scroll,&a,started,true,false,vec![edge(left,false)]),(None,false));
            assert_eq!(focus.current,Some(resume));
            focus.current=Some(stop);
            frame(&mut focus,&mut selection,&mut scroll,&a,started,true,false,vec![]);
            let exit=selection.previous.iter().find(|r|r.id==stop).unwrap().rect.center();
            assert!(selection.native_footer_row_available(stop));
            let before_footer=selection.native_footer_epoch;
            assert_eq!(frame(&mut focus,&mut selection,&mut scroll,&a,started,true,false,vec![Event::PointerMoved(exit),edge(exit,true)]),(None,false));
            // Previous footer contact and simultaneous A belong to the old available Exit.
            selection.native_footer_row=Some(stop);
            assert_eq!(frame(&mut focus,&mut selection,&mut scroll,&closing,started,true,true,vec![]),(None,false));
            assert_ne!(selection.native_footer_epoch,before_footer);
            assert_eq!(frame(&mut focus,&mut selection,&mut scroll,&closing,started,true,false,vec![edge(exit,false)]),(None,false));
            let live=build_running_game_rows(closing.running_game.as_ref().unwrap());
            assert!(live.iter().all(|r|!matches!(r.target,MainMenuTarget::ResumeGame(_)|MainMenuTarget::ControllerSettings(_)|MainMenuTarget::GameRecording(_)|MainMenuTarget::Notes(_))));
            assert_eq!(live.last().unwrap().target,MainMenuTarget::ExitGame(42));
            assert!(!live.last().unwrap().danger);
            // Host unwinds A's stale pane into root while B (same display title)
            // takes over. A's opener cannot become B's opener without a new edge.
            selection.clear();focus=Focus::default();focus.current=Some(root);scroll=Scroller::default();
            assert_eq!(frame(&mut focus,&mut selection,&mut scroll,&b,next,false,true,vec![]),(None,false));
            assert_eq!(focus.current,Some(library));
            frame(&mut focus,&mut selection,&mut scroll,&b,next,false,false,vec![]);
            focus.current=Some(root);
            assert_eq!(frame(&mut focus,&mut selection,&mut scroll,&b,next,false,true,vec![]).0,Some(MainMenuTarget::OpenRunningGame(43)));
            // Exit to idle while the same root menu remains open.
            assert_eq!(frame(&mut focus,&mut selection,&mut scroll,&idle,gone,false,true,vec![]),(None,false));
            assert_eq!(focus.current,Some(library));
            assert!(!selection.native_footer_row_available(root));
            assert_eq!(build_idle_menu_rows(&idle).len(),8);
            frame(&mut focus,&mut selection,&mut scroll,&idle,gone,false,false,vec![]);
            assert_eq!(frame(&mut focus,&mut selection,&mut scroll,&idle,gone,false,true,vec![]).0,Some(MainMenuTarget::Tab(Tab::Library)));
        }
    }


    #[test]
    fn m52b_equal_rect_closing_status_cannot_inherit_available_exit_footer_receipt() {
        let screen=Rect::from_min_size(Pos2::ZERO,vec2(1280.0,960.0));
        let open=MainMenuRunningGame {
            app_id:42,name:"Synthetic".into(),icon_uri:None,in_game:true,can_resume:false,
            closing:false,controls_available:false,guides:Ok(None),achievement_notice:None,
            notes_available:false,recording_available:false,recording:None,can_switch_windows:false,
        };
        let closed=MainMenuRunningGame { closing:true,..open.clone() };
        let scope=MainMenuScope {owner:1,login:2,playing_revision:3,page:4,account:None};
        let stop=main_menu_item_id("stop");
        for scale in [1.0_f32,1.25,1.5] {
            let ctx=egui::Context::default();
            let mut textures=FrameTextures::default();
            paint::set_reduced_motion_ctx(&ctx,true);
            let mut selection=MainMenuSelection::default();
            let mut scroll=Scroller::default();
            let mut focus=Focus::default();focus.current=Some(stop);
            let mut frame=|model:&MainMenuRunningGame,selection:&mut MainMenuSelection,press| {
                let model=MainMenuModel {running_game:Some(model.clone()),..sample_idle_model(MainMenuRoute::Library)};
                let mut picked=None;
                let mut output=ctx.run_ui(egui::RawInput{screen_rect:Some(screen),..Default::default()},|ui|{
                    focus.begin_drawer(ui,None,press, |_| false,true);
                    picked=draw(&mut focus,&mut scroll,selection,scope,ui,screen,scale,1.0,0.0,false,true,true,true,&model,None).0;
                });
                textures.finish(&mut output);
                picked
            };
            frame(&open,&mut selection,false);
            assert_eq!(frame(&open,&mut selection,false),None);
            let old=selection.previous.iter().find(|r|r.id==stop).unwrap().rect;
            assert!(selection.native_footer_row_available(stop));
            let epoch=selection.native_footer_epoch;
            selection.native_footer_row=Some(stop);
            assert_eq!(frame(&closed,&mut selection,false),None,"old footer gesture must not open Closing status with equal geometry");
            let new=selection.previous.iter().find(|r|r.id==stop).unwrap().rect;
            assert_eq!(old,new,"isolate presentation identity, not row movement");
            assert_ne!(epoch,selection.native_footer_epoch);
            assert!(selection.native_footer_row.is_none());
            // The same available action can legitimately be requested on a
            // separate fresh presentation. The host still reviews it, no stop
            // command is synthesized or issued by this fixture.
            assert_eq!(frame(&open,&mut selection,true),None);
            assert_eq!(frame(&open,&mut selection,false),None);
            assert_eq!(frame(&open,&mut selection,true),Some(MainMenuTarget::ExitGame(42)));
        }
    }


    #[test]
    fn m53p_child_return_old_contact_and_fresh_activation() {
        use egui::{Event, Modifiers, PointerButton, TouchDeviceId, TouchId, TouchPhase};
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1600.0, 1060.0));
        for scale in [1.0_f32, 1.42, 1.50] {
            for change in 0..3 {
                let ctx = egui::Context::default();
                let mut textures = FrameTextures::default();
                paint::set_reduced_motion_ctx(&ctx, true);
                let old_scope = MainMenuScope {owner: 1, login: 2, playing_revision: 7, page: 4, account: None};
                let new_scope = MainMenuScope {playing_revision: if change == 2 {7} else {8}, page: if change == 2 {5} else {4}, ..old_scope};
                let make = |app: Option<AppId>, in_game| MainMenuModel {
                    running_game: app.map(|app_id| MainMenuRunningGame {
                        app_id, name: "A very long indistinguishable synthetic game title ".repeat(12),
                        icon_uri: None, in_game, can_resume: in_game, closing: false,
                        controls_available: true, guides: Ok(None), achievement_notice: None,
                        notes_available: true, recording_available: true, recording: None, can_switch_windows: false,
                    }), ..sample_idle_model(MainMenuRoute::Library)
                };
                let old = make(Some(42),true);
                let new = make(match change {0=>Some(43),1=>None,_=>Some(42)},change!=2);
                let opener = running_game_item_id();
                let library = main_menu_item_id("library");
                let mut selection = MainMenuSelection::default();
                let mut focus = Focus::default();
                let mut scroll = Scroller::default();
                let mut time = 0.0;
                let mut frame = |focus: &mut Focus, selection: &mut MainMenuSelection, scroll: &mut Scroller,
                    model: &MainMenuModel, scope, in_game, right, active, press, dir, events:Vec<Event>| {
                    time+=1.0/30.0;
                    let mut result=(None,false);
                    let mut output=ctx.run_ui(egui::RawInput{screen_rect:Some(screen),time:Some(time),events,..Default::default()}, |ui|{
                        focus.begin_drawer(ui, dir, press, |_| false, true);
                        result=draw(focus,scroll,selection,scope,ui,screen,scale,1.0,0.0,false,active,in_game,right,model,None);
                    });
                    textures.finish(&mut output);
                    result
                };
                // Navigate onto the running-card opener and request the child.
                focus.current=Some(opener);
                assert_eq!(frame(&mut focus,&mut selection,&mut scroll,&old,old_scope,true,false,true,false,None,vec![]),(None,false));
                assert_eq!(frame(&mut focus,&mut selection,&mut scroll,&old,old_scope,true,false,true,true,None,vec![]).0,Some(MainMenuTarget::OpenRunningGame(42)));
                selection.clear(); focus=Focus::default(); scroll=Scroller::default();
                focus.current=Some(main_menu_item_id("resume-game"));
                frame(&mut focus,&mut selection,&mut scroll,&old,old_scope,true,true,true,false,None,vec![]);
                frame(&mut focus,&mut selection,&mut scroll,&old,old_scope,true,true,true,false,None,vec![]);
                let old_pos=selection.previous.iter().find(|r|r.id==main_menu_item_id("running-notes")).expect("visible child row").rect.center();
                let event=|pos, id, pressed| vec![Event::PointerMoved(pos), Event::Touch {
                    device_id:TouchDeviceId(1),id:TouchId(id),phase:if pressed {TouchPhase::Start}else{TouchPhase::End},pos,force:None
                },Event::PointerButton {pos,button:PointerButton::Primary,pressed,modifiers:Modifiers::NONE}];
                assert_eq!(frame(&mut focus,&mut selection,&mut scroll,&old,old_scope,true,true,true,false,None,event(old_pos,1,true)),(None,false));
                // Host Back sets view, resets row receipts, and fences the returning draw.
                selection.clear(); focus=Focus::default(); scroll=Scroller::default();
                focus.current=Some(opener);
                let in_game=change!=2;
                assert_eq!(frame(&mut focus,&mut selection,&mut scroll,&new,new_scope,in_game,false,false,true,None,vec![]),(None,false));
                assert_eq!(frame(&mut focus,&mut selection,&mut scroll,&new,new_scope,in_game,false,false,true,None,event(old_pos,1,false)),(None,false));
                assert_eq!(frame(&mut focus,&mut selection,&mut scroll,&new,new_scope,in_game,false,true,false,None,vec![]),(None,false));
                assert_eq!(focus.current,Some(if change==2 {opener}else{library}),"return only restores current owner");
                // Fresh explicit down and release are accepted, not a permanent debounce.
                let pos=selection.previous.iter().find(|r|r.id==library).expect("live root Library row").rect.center();
                assert_eq!(frame(&mut focus,&mut selection,&mut scroll,&new,new_scope,in_game,false,true,false,None,event(pos,2,true)),(None,false));
                assert_eq!(frame(&mut focus,&mut selection,&mut scroll,&new,new_scope,in_game,false,true,false,None,event(pos,2,false)).0,Some(MainMenuTarget::Tab(Tab::Library)));
                assert_eq!(focus.current,Some(library));
                // Separate direction and confirm remain live.
                frame(&mut focus,&mut selection,&mut scroll,&new,new_scope,in_game,false,true,false,Some(Dir::Down),vec![]);
                assert_eq!(focus.current,Some(main_menu_item_id("store")));
                frame(&mut focus,&mut selection,&mut scroll,&new,new_scope,in_game,false,true,false,None,vec![]);
                assert_eq!(frame(&mut focus,&mut selection,&mut scroll,&new,new_scope,in_game,false,true,true,None,vec![]).0,Some(MainMenuTarget::Tab(Tab::Store)));
            }
        }
    }

    #[test]
    fn m53p_same_launch_child_back_rejects_same_rect_touch_and_accepts_fresh_contact() {
        use egui::{Event,Modifiers,PointerButton,TouchDeviceId,TouchId,TouchPhase};
        let screen=Rect::from_min_size(Pos2::ZERO,vec2(1600.0,1060.0));
        for scale in [1.0_f32,1.42,1.50] {
            let ctx=egui::Context::default();
            let mut textures=FrameTextures::default();
            paint::set_reduced_motion_ctx(&ctx,true);
            let scope=MainMenuScope{owner:1,login:2,playing_revision:7,page:4,account:None};
            let model=MainMenuModel{running_game:Some(MainMenuRunningGame{
                app_id:42,name:"Very long synthetic game title ".repeat(24), icon_uri:None,
                in_game:true,can_resume:true,closing:false,controls_available:true,guides:Ok(None),
                achievement_notice:None,notes_available:true,recording_available:true,recording:None,can_switch_windows:false,
            }),..sample_idle_model(MainMenuRoute::Library)};
            let notes=main_menu_item_id("running-notes");
            let mut selection=MainMenuSelection::default();
            let mut focus=Focus::default();focus.current=Some(notes);
            let mut scroll=Scroller::default();let mut time=0.0;
            let mut frame=|focus:&mut Focus,selection:&mut MainMenuSelection,scroll:&mut Scroller,active,press,events:Vec<Event>|{
                time+=1.0/30.0;
                let mut result=(None,false);
                let mut output=ctx.run_ui(egui::RawInput{screen_rect:Some(screen),time:Some(time),events,..Default::default()},|ui|{
                    focus.begin_drawer(ui,None,press, |_| false,true);
                    result=draw(focus,scroll,selection,scope,ui,screen,scale,1.0,0.0,false,active,true,true,&model,None);
                }); textures.finish(&mut output);result
            };
            frame(&mut focus,&mut selection,&mut scroll,true,false,vec![]);
            assert_eq!(frame(&mut focus,&mut selection,&mut scroll,true,true,vec![]).0,Some(MainMenuTarget::Notes(42)));
            let rect=selection.previous.iter().find(|r|r.id==notes).expect("exact opener").rect;
            let pos=rect.center();
            let contact=|id,pressed|vec![Event::PointerMoved(pos), Event::Touch{device_id:TouchDeviceId(1),id:TouchId(id),phase:if pressed{TouchPhase::Start}else{TouchPhase::End},pos,force:None},Event::PointerButton{pos,button:PointerButton::Primary,pressed,modifiers:Modifiers::NONE}];
            // Open then Back; the old touch arrives while the prior presentation
            // still exists in egui, but the host has reset the menu receipts.
            assert_eq!(frame(&mut focus,&mut selection,&mut scroll,true,false,contact(1,true)),(None,false));
            selection.clear(); focus=Focus::default();focus.current=Some(notes);scroll=Scroller::default();
            assert_eq!(frame(&mut focus,&mut selection,&mut scroll,false,true,vec![]),(None,false));
            assert_eq!(frame(&mut focus,&mut selection,&mut scroll,true,false,vec![]),(None,false));
            assert_eq!(frame(&mut focus,&mut selection,&mut scroll,true,false,contact(1,false)),(None,false));
            assert_eq!(frame(&mut focus,&mut selection,&mut scroll,true,false,vec![]),(None,false));
            assert_eq!(focus.current,Some(notes));
            assert_eq!(selection.previous.iter().find(|r|r.id==notes).unwrap().rect,rect,"identical owner, command and painted rectangle");
            assert_eq!(frame(&mut focus,&mut selection,&mut scroll,true,false,contact(2,true)),(None,false));
            assert_eq!(frame(&mut focus,&mut selection,&mut scroll,true,false,contact(2,false)).0,Some(MainMenuTarget::Notes(42)));
            frame(&mut focus,&mut selection,&mut scroll,true,false,vec![]);
            assert_eq!(frame(&mut focus,&mut selection,&mut scroll,true,true,vec![]).0,Some(MainMenuTarget::Notes(42)));
        }
    }

    #[test]
    fn w52_game_exit_keeps_the_clipped_aperture_and_requires_new_bottom_input() {
        use egui::{Event, Modifiers, PointerButton};

        let screen = Rect::from_min_size(pos2(37.0, 23.0), vec2(640.0, 480.0));
        let host = Rect::from_min_max(screen.min + vec2(12.0, 30.0), screen.max - vec2(30.0, 192.0));
        let idle = sample_idle_model(MainMenuRoute::Home);
        let title = "Synthetic long game title ".repeat(24);
        let running = MainMenuRunningGame {
            app_id: 42, name: title.clone(), icon_uri: None,
            in_game: true, can_resume: true, closing: false, controls_available: true, guides: Ok(None), achievement_notice: None, notes_available: true,
            recording_available: true, recording: None, can_switch_windows: false,
        };
        let game_rows = build_running_game_rows(&running);
        let game = MainMenuModel { running_game: Some(running), ..sample_idle_model(MainMenuRoute::Home) };
        let before = MainMenuScope { owner: 1, login: 2, playing_revision: 3, page: 4, account: None };
        let after = MainMenuScope { playing_revision: 4, ..before };
        let home = main_menu_item_id("home");
        let power = main_menu_item_id("power");
        let stop = main_menu_item_id("stop");
        let click = |pos, pressed| Event::PointerButton {
            pos, button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE,
        };

        for s in [1.0, 1.25, 1.5] {
            let ctx = egui::Context::default();
            let mut textures = FrameTextures::default();
            let chrome = screen.shrink2(vec2(0.0, 40.0 * s));
            let idle_grid = IdleLauncherGrid::from_chrome_body(chrome, s);
            let mut focus = Focus::default();
            let mut scroll = Scroller::default();
            let mut selection = MainMenuSelection::default();
            let mut time = 0.0;
            let mut frame = |playing, dir, press, events| {
                time += 1.0 / 30.0;
                let mut result = (None, false);
                let mut output = ctx.run_ui(egui::RawInput {
                    screen_rect: Some(screen), time: Some(time), events, ..Default::default()
                }, |ui| {
                    ui.set_clip_rect(host);
                    focus.begin_drawer(ui, dir, press, |_| false, true);
                    result = draw_with_shortcut(
                        &mut focus, &mut scroll, &mut selection, if playing { before } else { after },
                        ui, screen, s, 1.0, 0.0, false, true, playing, true,
                        if playing { &game } else { &idle }, None,
                        if playing { None } else { idle_grid }, Some(chrome), false,
                    );
                });
                textures.finish(&mut output);
                let title_paint = output.shapes.iter().find_map(|shape| match &shape.shape {
                    egui::Shape::Text(text) if text.galley.job.text == title => {
                        Some((text.galley.elided, text.galley.rows.len(), shape.clip_rect))
                    }
                    _ => None,
                });
                (result, focus.current, focus.focused().map(|(r, _)| r), scroll.pos, title_paint)
            };

            let first = frame(true, None, false, vec![]);
            assert_eq!(first.1, Some(game_rows[0].id));
            let (elided, lines, title_clip) = first.4.expect("running title painted by the real drawer");
            assert!(elided && lines == 1, "running title must stay one line at {s}");
            assert!(host.contains_rect(title_clip), "title paint escaped its host aperture at {s}");
            for row in &game_rows[1..] {
                let (target, current, _, _, _) = frame(true, Some(Dir::Down), false, vec![]);
                assert_eq!(target, (None, false));
                assert_eq!(current, Some(row.id));
            }
            for _ in 0..90 { frame(true, None, false, vec![]); }
            let (_, current, rect, _, _) = frame(true, None, false, vec![]);
            assert_eq!(current, Some(stop));
            let exit_rect = rect.expect("running Exit must have real focus geometry");
            assert!(host.contains_rect(exit_rect), "Exit must be inside the host at {s}");
            let pos = exit_rect.center();
            assert_eq!(frame(true, None, false, vec![Event::PointerMoved(pos), click(pos, true)]).0,
                (None, false));
            let (result, current, _, _, title_paint) = frame(false, None, true, vec![click(pos, false)]);
            assert_eq!(result, (None, false), "old Exit input cannot choose or dismiss idle at {s}");
            assert!(title_paint.is_none(), "idle may not retain the vanished running title");
            assert_eq!(current, Some(home), "the vanished Exit does not transfer its row index");

            for row in build_idle_menu_rows(&idle).iter().skip(1) {
                let (result, current, _, _, _) = frame(false, Some(Dir::Down), false, vec![]);
                assert_eq!(result, (None, false));
                assert_eq!(current, Some(row.id));
            }
            for _ in 0..90 { frame(false, None, false, vec![]); }
            let (result, current, rect, scroll_pos, _) = frame(false, None, true, vec![]);
            assert_eq!(current, Some(power));
            assert!(scroll_pos > 0.0, "the idle case must exercise scrolling at {s}");
            assert!(chrome.intersect(host).contains_rect(rect.expect("idle Power")),
                "Power may only activate wholly inside the clipped idle aperture at {s}");
            assert_eq!(result, (Some(MainMenuTarget::Power), false), "a new A on Power still works");
        }
    }

    #[test]
    fn w52_stale_root_click_in_a_new_menu_scope_cannot_refocus_settings() {
        let scope = MainMenuScope { owner: 1, login: 2, playing_revision: 3, page: 4, account: None };
        assert_stale_root_click_drains(scope,MainMenuScope{page:5,..scope});
    }

    #[test]
    fn w52_steam_menu_same_account_new_personal_generation_retires_old_contact() {
        let scope=MainMenuScope{owner:1,login:2,playing_revision:3,page:4,account:Some((1,7))};
        assert_stale_root_click_drains(scope,MainMenuScope{account:Some((1,8)),..scope});
        assert_stale_root_click_drains(scope,MainMenuScope{account:None,..scope});
        let unknown=MainMenuScope{account:None,..scope};
        assert_stale_root_click_drains(unknown,scope);
    }

    fn assert_stale_root_click_drains(scope:MainMenuScope,next:MainMenuScope) {
        use egui::{Event, Modifiers, PointerButton};

        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 900.0));
        let model = sample_idle_model(MainMenuRoute::Home);
        let home = main_menu_item_id("home");
        let settings = main_menu_item_id("settings");
        let mut focus = Focus::default();
        let mut selection = MainMenuSelection::default();
        let mut scroll = Scroller::default();
        let mut time = 0.0;
        let mut frame = |focus: &mut Focus, selection: &mut MainMenuSelection, scope, events| {
            time += 1.0 / 30.0;
            let mut result = (None, false);
            let mut frame_output = ctx.run_ui(egui::RawInput {
                screen_rect: Some(screen), time: Some(time), events, ..Default::default()
            }, |ui| {
                focus.begin_drawer(ui, None, false, |_| false, true);
                result = draw(focus, &mut scroll, selection, scope, ui, screen, 1.0, 1.0,
                    0.0, false, true, false, false, &model, None);
            });
            textures.finish(&mut frame_output);
            result
        };

        assert_eq!(frame(&mut focus, &mut selection, scope, vec![]), (None, false));
        assert_eq!(frame(&mut focus, &mut selection, scope, vec![]), (None, false));
        let pos = selection.previous.iter().find(|r| r.id == settings).expect("drawn Settings").rect.center();
        let click = |pressed| Event::PointerButton {
            pos, button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE,
        };
        assert_eq!(frame(&mut focus, &mut selection, scope, vec![Event::PointerMoved(pos), click(true)]),
            (None, false));
        // The independent restore chooses Home while the old contact remains down.
        focus.current = Some(home);
        focus.by_pointer = false;
        assert_eq!(frame(&mut focus, &mut selection, next, vec![click(false)]), (None, false));
        assert_eq!(focus.current, Some(home), "rejected release may not leave focus on Settings");
        assert_eq!(frame(&mut focus, &mut selection, next, vec![click(true)]), (None, false));
        assert_eq!(frame(&mut focus, &mut selection, next, vec![click(false)]),
            (Some(MainMenuTarget::Settings), false), "an independent down/up may choose Settings");
        assert_eq!(focus.current, Some(settings));
    }

    #[test]
    fn w34_multiline_menu_label_centers_true_height_without_top_clip() {
        assert_eq!(menu_label_top(40.0, 66.0, 52.0), 47.0);
        assert_eq!(menu_label_top(40.0, 66.0, 22.0), 62.0);
        assert_eq!(menu_label_top(40.0, 66.0, 70.0), 40.0);
    }

    #[test]
    fn w25_menu_gutter_yields_to_long_labels_before_wrapping() {
        for s in [0.9, 1.0, 1.5, 1.9] {
            let inset = |ink| menu_trailing_inset(180.0*s, ink*s, 50.0*s, 6.0*s);
            assert_eq!(inset(80.0), 50.0*s);
            assert!((inset(160.0) - 20.0*s).abs() < 0.001);
            assert_eq!(inset(260.0), 6.0*s);
        }
    }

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

    #[test]
    fn m25a_root_centering_uses_real_clipped_aperture_and_overflow_starts_at_top() {
        for s in [1.0,1.42,1.5] {
            let content=8.0*48.0*s+24.0*s;
            let full=content+160.0*s;
            let clipped=content+48.0*s;
            let bias=IDLE_MENU_CENTER_BIAS_CSS*s;
            let offset=root_center_offset(clipped,full,content,bias);
            assert!((offset-(24.0*s+bias)).abs()<0.001);
            assert_eq!(root_center_offset(content-8.0*s,full,content,bias),0.0);
            assert_eq!(root_center_offset(content,full,content,bias),0.0);
        }
        assert!(is_permanent_root_item(main_menu_item_id("library")));
        assert!(is_permanent_root_item(main_menu_item_id("power")));
        assert!(!is_permanent_root_item(running_game_item_id()));
    }

    #[test]
    fn m28c_closing_game_hides_controller_and_invalidates_stale_press_at_142_and_150() {
        // Keep the final Closing row below the fold after Notes and Recording retire too.
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(640.0, 280.0));
        let scope = MainMenuScope { owner: 101, login: 7, playing_revision: 12, page: 8, account: None };
        for s in [1.42_f32, 1.50_f32] {
            let ctx = egui::Context::default();
            let mut textures = FrameTextures::default();
            paint::set_reduced_motion_ctx(&ctx, true);
            let mut running = MainMenuRunningGame {
                app_id: 42,
                name: "超长游戏名 Long Running Game ".repeat(8),
                icon_uri: None,
                in_game: true,
                can_resume: true,
                closing: false, controls_available: true,
                guides: Ok(None),
                achievement_notice: None,
                notes_available: true,
                recording_available: true,
                recording: None,
                can_switch_windows: false,
            };
            assert!(running_controller_row(&running).is_some());
            let mut focus = Focus::default();
            focus.current = Some(main_menu_item_id("controller"));
            let mut scroll = Scroller::default();
            let mut selection = MainMenuSelection::default();
            let mut time = 0.0;
            let mut frame = |running: &MainMenuRunningGame, dir, press| {
                time += 1.0 / 30.0;
                let model = MainMenuModel {
                    running_game: Some(running.clone()),
                    ..sample_idle_model(MainMenuRoute::Library)
                };
                let mut target = None;
                let mut frame_output = ctx.run_ui(egui::RawInput {
                    screen_rect: Some(screen), time: Some(time), ..Default::default()
                }, |ui| {
                    focus.begin_drawer(ui, dir, press, |_| false, true);
                    target = draw(
                        &mut focus, &mut scroll, &mut selection, scope, ui, screen, s, 1.0,
                        0.0, false, true, true, true, &model, None,
                    ).0;
                });
                textures.finish(&mut frame_output);
                (target, focus.current, focus.focused().map(|(r, _)| r), scroll.pos)
            };
            assert_eq!(frame(&running, None, false).1, Some(main_menu_item_id("controller")));
            assert_eq!(frame(&running, None, false).1, Some(main_menu_item_id("controller")));
            // Transition to Closing: Resume and Controller vanish, stop becomes non-danger Closing.
            running.can_resume = false;
            running.closing = true;
            assert!(running_controller_row(&running).is_none());
            let rows = build_running_game_rows(&running);
            assert!(rows.iter().all(|r| !matches!(r.target, MainMenuTarget::ResumeGame(_) | MainMenuTarget::ControllerSettings(_))));
            let stop_row = rows.last().expect("closing status stop row");
            assert_eq!(stop_row.target, MainMenuTarget::ExitGame(42));
            assert!(!stop_row.danger);
            assert_eq!(stop_row.label, t!("Exiting game..."));
            // A queued Press::A on the transition frame must NOT activate the shifted first row.
            let (act, current, _, _) = frame(&running, None, true);
            assert_eq!(act, None, "closing transition must reject stale press at s={s}");
            assert_eq!(current, Some(main_menu_item_id("game")));
            // Gamepad scrolling down to Closing… keeps it inside bounds at 1.42/1.50.
            let bounds = compute_main_menu_bounds(screen, s, true);
            for row in &rows[1..] {
                let (act, current, _, _) = frame(&running, Some(Dir::Down), false);
                assert_eq!(act, None);
                assert_eq!(current, Some(row.id));
            }
            for _ in 0..90 { frame(&running, None, false); }
            let (_, current, rect, pos) = frame(&running, None, false);
            assert_eq!(current, Some(main_menu_item_id("stop")));
            assert!(pos > 0.0, "expected scrolling at s={s}");
            assert!(bounds.contains_rect(rect.expect("visible closing stop row")), "s={s}");
        }
    }

    #[test]
    fn m28li_closing_paints_details_for_retired_controls_but_keeps_a_surviving_row() {
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 900.0));
        for s in [1.0_f32, 1.42, 1.50] {
            for (from, to, fresh_target) in [
                ("controller", "game", MainMenuTarget::GameDetails(42)),
                ("resume-game", "game", MainMenuTarget::GameDetails(42)),
                ("game", "game", MainMenuTarget::GameDetails(42)),
                ("running-achievements", "running-achievements", MainMenuTarget::Achievements(42)),
                ("running-guides", "running-guides", MainMenuTarget::Guides(42, None)),
            ] {
                let ctx = egui::Context::default();
                let mut textures = FrameTextures::default();
                paint::set_reduced_motion_ctx(&ctx, true);
                ctx.data_mut(|d| d.insert_temp(Id::unique("aurora_decky_live_high_contrast"), true));
                let mut focus = Focus::default();
                focus.current = Some(main_menu_item_id(from));
                let mut scroll = Scroller::default();
                let mut selection = MainMenuSelection::default();
                let mut frame = |closing: bool, press| {
                    let model = MainMenuModel {
                        running_game: Some(MainMenuRunningGame {
                            app_id: 42, name: "Synthetic".into(), icon_uri: None, in_game: true,
                            can_resume: !closing, closing, controls_available: !closing,
                            guides: Ok(None), achievement_notice: None,
                            notes_available: false, recording_available: false, recording: None,
                            can_switch_windows: false,
                        }),
                        ..sample_idle_model(MainMenuRoute::Library)
                    };
                    let mut result = (None, false);
                    let mut out = ctx.run_ui(egui::RawInput {
                        screen_rect: Some(screen), ..Default::default()
                    }, |ui| {
                        focus.begin_drawer(ui, None, press, |_| false, true);
                        result = draw(&mut focus, &mut scroll, &mut selection, MainMenuScope::default(),
                            ui, screen, s, 1.0, 0.0, false, true, true, true, &model, None);
                    });
                    textures.finish(&mut out);
                    assert!(!result.1, "closing cannot dismiss the menu");
                    assert_eq!(focus.exists(main_menu_item_id("controller")), !closing);
                    assert_eq!(focus.exists(main_menu_item_id("resume-game")), !closing);
                    let rect = focus.focused().expect("registered running-row focus").0;
                    assert!(out.shapes.iter().any(|shape| matches!(&shape.shape,
                        egui::Shape::Rect(ink) if ink.rect == rect && ink.fill == SpPalette::FOCUS_BG
                            && shape.clip_rect.contains_rect(rect)
                    )), "the same pass must paint the actual focus row ({from}, closing={closing}, s={s})");
                    (result.0, focus.current)
                };
                let old = Some(main_menu_item_id(from));
                let next = Some(main_menu_item_id(to));
                assert_eq!(frame(false, false), (None, old));
                assert_eq!(frame(false, false), (None, old));
                assert_eq!(frame(true, true), (None, next), "no stale A at {s} from {from}");
                assert_eq!(frame(true, false), (None, next));
                assert_eq!(frame(true, true), (Some(fresh_target), next));
            }
        }
    }

    fn assert_running_focus_paint(out: &egui::FullOutput, focus: &Focus, expected: Id) -> Rect {
        assert_eq!(focus.current, Some(expected));
        let (rect, place) = focus.focused().expect("focus must be registered this pass");
        assert!(matches!(place, Place::Page));
        assert!(out.shapes.iter().any(|shape| matches!(&shape.shape,
            egui::Shape::Rect(ink) if ink.rect == rect && ink.fill == SpPalette::FOCUS_BG
                && shape.clip_rect.contains_rect(rect)
        )), "the real focused row rectangle must be painted this pass: {expected:?}");
        rect
    }

    #[test]
    fn w53_closing_remaps_notes_and_recording_rows_to_details_before_paint() {
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 900.0));
        let launch = (101, 42, 12);
        let token = std::time::Instant::now();
        let details = main_menu_item_id("game");
        let retired = [
            main_menu_item_id("running-notes"),
            main_menu_item_id("running-recording"),
            main_menu_item_id("running-save-replay").with((launch, token)),
            #[cfg(target_os = "linux")]
            main_menu_item_id("running-recording-media").with(launch),
        ];
        for lang in [i18n::Lang::English, i18n::Lang::SimplifiedChinese] {
            crate::builtin::with_language(lang, || for scale in [1.0, 1.42, 1.50] {
                for old in retired {
                    let ctx = egui::Context::default();
                    let mut textures = FrameTextures::default();
                    paint::set_reduced_motion_ctx(&ctx, true);
                    ctx.data_mut(|d| d.insert_temp(Id::unique("aurora_decky_live_high_contrast"), true));
                    let mut focus = Focus::default();
                    focus.current = Some(old);
                    let mut scroll = Scroller::default();
                    let mut selection = MainMenuSelection::default();
                    let mut frame = |closing: bool, press, expected| {
                        let model = MainMenuModel {
                            running_game: Some(MainMenuRunningGame {
                                app_id: 42, name: "Synthetic".into(), icon_uri: None, in_game: true,
                                can_resume: !closing, closing, controls_available: !closing,
                                guides: Ok(None), achievement_notice: None, notes_available: true,
                                recording_available: true, recording: Some(RunningRecording {
                                    launch, sealed_ticket: Some(token), savable_ms: Some(3000),
                                    recent: Some(crate::app::client_lifecycle::RecentRecordingState::Saved {
                                        duration_ms: 3000,
                                    }),
                                }), can_switch_windows: false,
                            }),
                            ..sample_idle_model(MainMenuRoute::Library)
                        };
                        let mut action = (None, false);
                        let mut out = ctx.run_ui(egui::RawInput {
                            screen_rect: Some(screen), ..Default::default()
                        }, |ui| {
                            focus.begin_drawer(ui, None, press, |_| false, true);
                            action = draw(&mut focus, &mut scroll, &mut selection, MainMenuScope::default(),
                                ui, screen, scale, 1.0, 0.0, false, true, true, true, &model, None);
                        });
                        textures.finish(&mut out);
                        assert_running_focus_paint(&out, &focus, expected);
                        assert_eq!(focus.exists(old), !closing);
                        assert!(!action.1);
                        action.0
                    };
                    assert_eq!(frame(false, false, old), None);
                    assert_eq!(frame(false, false, old), None);
                    assert_eq!(frame(true, true, details), None, "retired row cannot lend old A");
                    assert_eq!(frame(true, false, details), None);
                    assert_eq!(frame(true, true, details), Some(MainMenuTarget::GameDetails(42)));
                }
            });
        }
    }

    #[test]
    fn w53_running_pane_open_without_resume_paints_first_live_row_on_frame_zero() {
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 900.0));
        let identity = ShortcutRunningIdentity { owner: 101, login: 7, key: Id::new("w53-local"), serial: 12 };
        let shortcut = MainMenuRunningShortcut {
            identity, name: "Local fixture".into(), in_game: false, details_available: true,
        };
        for lang in [i18n::Lang::English, i18n::Lang::SimplifiedChinese] {
            crate::builtin::with_language(lang, || for scale in [1.0, 1.42, 1.50] {
                // Launcher Steam card (Controller is first), in-game launch
                // still settling (Details is first), and local launcher shortcut.
                for (in_game, local, controls, expected, target) in [
                    (false, false, true, main_menu_item_id("controller"), MainMenuTarget::ControllerSettings(42)),
                    (true, false, false, main_menu_item_id("game"), MainMenuTarget::GameDetails(42)),
                    (false, true, false, main_menu_item_id("shortcut-details").with(identity),
                        MainMenuTarget::ShortcutDetails(identity)),
                ] {
                    let ctx = egui::Context::default();
                    let mut textures = FrameTextures::default();
                    paint::set_reduced_motion_ctx(&ctx, true);
                    ctx.data_mut(|d| d.insert_temp(Id::unique("aurora_decky_live_high_contrast"), true));
                    let mut model = sample_idle_model(MainMenuRoute::Library);
                    model.running_game = (!local).then(|| MainMenuRunningGame {
                        app_id: 42, name: "Synthetic".into(), icon_uri: None, in_game,
                        can_resume: !in_game, closing: false, controls_available: controls,
                        guides: Ok(None), achievement_notice: None, notes_available: false,
                        recording_available: false, recording: None, can_switch_windows: false,
                    });
                    let old = if local { main_menu_item_id("resume-shortcut").with(identity) }
                        else { main_menu_item_id("resume-game") };
                    let mut focus = Focus::default();
                    focus.current = Some(old);
                    let mut scroll = Scroller::default();
                    let mut selection = MainMenuSelection::default();
                    let mut frame = |press| {
                        let mut action = (None, false);
                        let mut out = ctx.run_ui(egui::RawInput {
                            screen_rect: Some(screen), ..Default::default()
                        }, |ui| {
                            focus.begin_drawer(ui, None, press, |_| false, true);
                            action = draw_with_shortcut(&mut focus, &mut scroll, &mut selection,
                                MainMenuScope::default(), ui, screen, scale, 1.0, 0.0, false,
                                true, in_game, true, &model, local.then_some(&shortcut), None, None, false);
                        });
                        textures.finish(&mut out);
                        assert_running_focus_paint(&out, &focus, expected);
                        assert!(!focus.exists(old) && !action.1);
                        action.0
                    };
                    assert_eq!(frame(true), None, "frame zero must paint without spending old A");
                    assert_eq!(frame(false), None);
                    assert_eq!(frame(true), Some(target));
                }
            });
        }
    }


    #[test]
    fn w53_game_pane_return_rebinds_only_current_launch_and_never_reuses_receipts() {
        let library = main_menu_item_id("library");
        let opener = running_game_item_id();
        let resume = main_menu_item_id("resume-game");
        let exit = main_menu_item_id("stop");
        let rect = Rect::from_min_size(pos2(120.0, 36.0), vec2(122.0, 46.0));
        let row = |id, target| MainMenuRow {
            id, target, icon: "", label: String::new(), end_mark: "", active_route: false, danger: false,
        };
        let a = RunningRootOwner { owner: 1, login: 2, account: None, playing_revision: 7, app: Some(42), shortcut: None };
        let b = RunningRootOwner { playing_revision: 8, app: Some(43), ..a };
        let idle = RunningRootOwner { playing_revision: 9, app: None, ..b };
        let a_frame = MenuPresentation {
            frame: 1, scope: MainMenuScope { owner: a.owner, login: a.login, playing_revision: a.playing_revision, page: 4, account: a.account },
            viewport: egui::ViewportId::ROOT, running: Some((42, true, true, false)), shortcut: None,
            right_pane: true, in_game_drawer: true,
        };
        let b_frame = MenuPresentation {
            frame: 2, scope: MainMenuScope { playing_revision: b.playing_revision, ..a_frame.scope },
            running: Some((43, true, true, false)), ..a_frame
        };
        let mut selection = MainMenuSelection::default();
        let mut focus = Focus::default();
        focus.current = Some(opener);
        assert!(!selection.observe_running_root(a, &mut focus, library));
        {
            let mut first = selection.observe(a_frame, true, true);
            assert_eq!(first.presented(&row(resume, MainMenuTarget::ResumeGame(42)), rect, true), (false, false));
            assert_eq!(first.presented(&row(exit, MainMenuTarget::ExitGame(42)), rect, true), (false, false));
        }
        selection.publish(a_frame, true, false);
        {
            let mut switched = selection.observe(b_frame, true, true);
            // Permanent IDs and matching rectangles do not make old game actions current.
            assert_eq!(switched.presented(&row(resume, MainMenuTarget::ResumeGame(43)), rect, true), (false, false));
            assert_eq!(switched.presented(&row(exit, MainMenuTarget::ExitGame(43)), rect, true), (false, false));
        }
        selection.publish(b_frame, true, false);
        {
            let mut same = selection.observe(MenuPresentation { frame: 3, ..b_frame }, true, true);
            assert_eq!(same.presented(&row(resume, MainMenuTarget::ResumeGame(43)), rect, true), (true, false));
            assert_eq!(same.presented(&row(exit, MainMenuTarget::ExitGame(43)), rect, true), (true, false));
        }
        // Model Menu::set_view's presentation reset on B, then give the
        // painted root the old opener (same logical ID for every Steam app).
        selection.clear();
        assert!(!selection.observe_running_root(a, &mut focus, library));
        assert_eq!(focus.current, Some(opener));
        assert!(selection.observe_running_root(b, &mut focus, library));
        assert_eq!(focus.current, Some(library));
        assert!(focus.moved && !focus.by_pointer);
        assert!(selection.observe_running_root(idle, &mut focus, library));
        assert!(!selection.root_focus_known(opener));
        assert_eq!(focus.current, Some(library));
        assert!(!selection.native_footer_row_available(resume));
        assert!(!selection.native_footer_row_available(exit));
    }

    #[test]
    fn m28c_fenced_return_from_running_pane_hands_off_immediately_on_exit_or_switch() {
        let root = running_game_item_id();
        let library = main_menu_item_id("library");
        let scope = MainMenuScope { owner: 1, login: 2, playing_revision: 3, page: 4, account: None };
        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(1280.0, 720.0));
        for s in [1.42_f32, 1.50_f32] {
            for next_app in [None, Some(43)] {
                let ctx = egui::Context::default();
                let mut textures = FrameTextures::default();
                let make_model = |app: Option<AppId>| MainMenuModel {
                    running_game: app.map(|app_id| MainMenuRunningGame {
                        app_id, name: "Synthetic".into(), icon_uri: None, in_game: true,
                        can_resume: true, closing: false, controls_available: true, guides: Ok(None), achievement_notice: None,
                        notes_available: false, recording_available: false, recording: None,
                        can_switch_windows: false,
                    }),
                    ..sample_idle_model(MainMenuRoute::Library)
                };
                let mut selection = MainMenuSelection::default();
                let mut focus = Focus::default();
                focus.current = Some(main_menu_item_id("resume-game"));
                let mut scroll = Scroller::default();
                let mut draw_frame = |focus: &mut Focus,
                                      selection: &mut MainMenuSelection,
                                      model: &MainMenuModel, sc, active, right, press| {
                    let mut result = None;
                    let mut frame_output = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                        focus.begin_drawer(ui, None, press, |_| false, true);
                        result = draw(focus, &mut scroll, selection, sc, ui, screen, s,
                            1.0, 0.0, false, active, true, right, model, None).0;
                    });
                    textures.finish(&mut frame_output);
                    result
                };
                assert_eq!(draw_frame(&mut focus, &mut selection, &make_model(Some(42)), scope, true, true, false), None);
                // Simulate B/Left returning to root (`active = false` fenced frame) while game exits or switches.
                selection.clear();
                focus = Focus::default();
                focus.current = Some(root);
                let next_scope = MainMenuScope { playing_revision: 4, ..scope };
                assert_eq!(draw_frame(&mut focus, &mut selection, &make_model(next_app), next_scope, false, false, true), None);
                assert_eq!(focus.current, Some(library),
                    "fenced return must immediately land on active route Library, not next game card or Home (s={s}, next={next_app:?})");
            }
        }
    }

    #[test]
    fn m25a_running_owner_replacement_restores_active_route_not_home() {
        let mut selection=MainMenuSelection::default();
        let mut focus=Focus::default();
        focus.current=Some(running_game_item_id());
        let library=main_menu_item_id("library");
        let owner=RunningRootOwner{owner:7,login:8,account:None,playing_revision:10,app:Some(42),shortcut:None};
        assert!(!selection.observe_running_root(owner,&mut focus,library));
        assert!(selection.root_focus_known(running_game_item_id()));
        let mut next=MainMenuSelection::default();next.inherit_root_owner(&selection);
        assert!(next.stamp.is_none()&&next.previous.is_empty());
        assert!(next.observe_running_root(RunningRootOwner{playing_revision:11,app:Some(43),..owner},&mut focus,library));
        assert_eq!(focus.current,Some(library));
        assert!(focus.moved&&!focus.by_pointer);
        assert!(next.observe_running_root(RunningRootOwner{playing_revision:12,app:None,..owner},&mut focus,library));
        assert_eq!(focus.current,Some(library));
    }

    #[test]
    fn m25a_root_power_reveal_in_short_view_keeps_route_marker_and_real_rows() {
        let screen=Rect::from_min_size(pos2(19.0,13.0),vec2(640.0,360.0));
        let body=Rect::from_min_max(screen.min+vec2(0.0,42.0),screen.max-vec2(0.0,40.0));
        for s in [1.0,1.42,1.5] {
            for running in [false,true] {
                let ctx=egui::Context::default();
                let mut textures = FrameTextures::default();
                paint::set_reduced_motion_ctx(&ctx,true);
                let model=MainMenuModel{running_game:running.then(||MainMenuRunningGame{
                    app_id:42,name:"Synthetic long game title ".repeat(10),icon_uri:None,
                    in_game:false,can_resume:true,closing:false, controls_available: true,guides: Ok(None), achievement_notice: None, notes_available:false,recording_available:false,
                    recording:None,can_switch_windows:false,
                }),..sample_idle_model(MainMenuRoute::Home)};
                let rows=build_idle_menu_rows(&model);
                assert!(rows[0].active_route&&!rows[1].active_route);
                let mut focus=Focus::default();focus.current=Some(rows[1].id);
                let mut scroll=Scroller::default();let mut selection=MainMenuSelection::default();let mut time=0.0;
                let grid=(!running).then(||IdleLauncherGrid::from_chrome_body(body,s)).flatten();
                let mut frame=|dir|{
                    time+=1.0/30.0;
                    let mut target=None;
                    let mut frame_output = ctx.run_ui(egui::RawInput{screen_rect:Some(screen),time:Some(time),..Default::default()},|ui|{
                        focus.begin_drawer(ui,dir,false,|_|false,true);
                        target=draw_with_shortcut(&mut focus,&mut scroll,&mut selection,MainMenuScope::default(),
                            ui,screen,s,1.0,0.0,false,true,false,false,&model,None,grid,Some(body),false).0;
                    });
                    textures.finish(&mut frame_output);
                    (target,focus.current,focus.focused().map(|(r,_)|r),scroll.pos)
                };
                assert_eq!(frame(None).1,Some(rows[1].id));
                for row in &rows[2..] {
                    let (act,current,_,_)=frame(Some(Dir::Down));
                    assert_eq!(act,None);assert_eq!(current,Some(row.id));
                }
                for _ in 0..90{frame(None);}
                let (act,current,rect,pos)=frame(None);
                assert!(act.is_none()&&pos>0.0);
                assert_eq!(current,Some(main_menu_item_id("power")));
                assert!(body.contains_rect(rect.unwrap()));
                drop(frame);
                assert!(selection.previous.iter().any(|row|row.id==main_menu_item_id("power")
                    && row.target==MainMenuTarget::Power && body.contains_rect(row.rect)));
            }
        }
    }

    #[test]
    fn s07_10_idle_geometry_respects_zoom_and_clip_across_viewports() {
        for (w, h, scale) in [(1920.0, 1080.0, 1.9), (1280.0, 800.0, 1.25), (900.0, 600.0, 1.0)] {
            let full = Rect::from_min_size(pos2(10.0, 20.0), vec2(w, h));
            let inset = 40.0 * scale;
            let drawer = Rect::from_min_max(full.min, full.max - vec2(0.0, inset * 0.75));
            let grid = IdleLauncherGrid::responsive(full, drawer, scale).unwrap();
            assert_eq!(grid.bounds, full.shrink2(vec2(0.0, inset)));
            assert!(drawer.contains_rect(grid.bounds));
            let cropped = drawer.shrink(100.0);
            let grid = IdleLauncherGrid::responsive(full, cropped, scale).unwrap();
            assert!(cropped.contains_rect(grid.bounds));
            assert!(IdleLauncherGrid::responsive(full, drawer, f32::NAN).is_none());
        }
    }

    #[test]
    fn w42_main_menu_drawer_and_focus_fit_between_the_same_root_bars() {
        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        let model = sample_idle_model(MainMenuRoute::Home);
        let full = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0));
        let s = 1.42;
        let body = Rect::from_min_max(
            pos2(full.left(), full.top() + chrome::header_height(full, s)),
            pos2(full.right(), full.bottom() - chrome::standard_launcher_footer_height(full, s)),
        );
        let drawer = Rect::from_min_max(full.min, body.max);
        let grid = IdleLauncherGrid::from_chrome_body(body, s).unwrap();
        assert_eq!(grid.bounds, body);
        let mut focus = Focus::default();
        focus.current = Some(main_menu_item_id("home"));
        let mut scroll = Scroller::default();
        let mut selection = MainMenuSelection::default();
        let mut frame_output = ctx.run_ui(egui::RawInput { screen_rect: Some(full), ..Default::default() }, |ui| {
            focus.begin_drawer(ui, None, false, |_| false, true);
            let result = draw_with_shortcut(&mut focus, &mut scroll, &mut selection,
                MainMenuScope::default(), ui, drawer, s, 1.0, 0.0, false, true, false, false,
                &model, None, Some(grid), Some(body), false);
            assert_eq!(result, (None, false));
            let (hit, _) = focus.focused().expect("painted Home hit");
            assert!(body.contains_rect(hit));
            assert!((hit.width() - 240.0 * s).abs() < 1e-3);
            assert!((hit.height() - 48.0 * s).abs() < 1e-3);
        });
        textures.finish(&mut frame_output);
    }

    #[test]
    fn w201_gap6_idle_draw_focuses_the_same_rect_it_paints() {
        use crate::bigpicture::system::display_ergonomics::ViewScalePreference::{Auto, Manual};

        let full = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0));
        // Golden home.steam-menu.default: normal Library starts at 237.5 CSS,
        // one 48 CSS row below Home. At manual density retain the original
        // pixel anchors; 1.9 is the resolved picture scale, not a UI setting.
        for (mode, picture, width, top, height) in [
            (Auto { restore: 1.5 }, 1.38, 240.0 * 1.42, (237.5 - 48.0) * 1.42, 48.0 * 1.42),
            (Manual(1.5), 1.9, 456.0, 177.0, 91.2),
        ] {
            let ctx = egui::Context::default();
            let mut textures = FrameTextures::default();
            let home = main_menu_item_id("home");
            let mut focus = Focus::default();
            focus.current = Some(home);
            let mut scroll = Scroller::default();
            let mut selection = MainMenuSelection::default();
            let model = sample_idle_model(MainMenuRoute::Home);

            // The root publishes its scale on *each* pass. Both bars and the
            // idle drawer use that snapshot, not Home's page scale or a
            // symmetric fallback grid with a hard-coded footer.
            for press in [false, true] {
                let mut output = ctx.run_ui(egui::RawInput { screen_rect: Some(full), ..Default::default() }, |ui| {
                    chrome::publish_root_launcher_geometry(ui.ctx(), full, Some(mode), picture);
                    let s = chrome::root_launcher_geometry_scale(ui.ctx()).expect("live ROOT scale");
                    let body = Rect::from_min_max(
                        pos2(full.left(), full.top() + chrome::header_height(full, s)),
                        pos2(full.right(), full.bottom() - chrome::standard_launcher_footer_height(full, s)),
                    );
                    let drawer = Rect::from_min_max(full.min, body.max);
                    let grid = IdleLauncherGrid::from_chrome_body(body, s).expect("idle ROOT grid");
                    focus.begin_drawer(ui, None, press, |_| false, true);
                    let (target, _) = draw_with_shortcut(
                        &mut focus, &mut scroll, &mut selection, MainMenuScope::default(), ui,
                        drawer, s, 1.0, 0.0, false, true, false, false, &model, None,
                        Some(grid), Some(body), false,
                    );
                    assert_eq!(target, press.then_some(MainMenuTarget::Tab(Tab::Home)));
                });
                // This shape-only fixture has no texture painter; retire each frame's
                // texture delta before inspecting the still-intact output shapes.
                textures.finish(&mut output);
                assert_eq!(focus.current, Some(home));
                let (r, _) = focus.focused().expect("Home focus rectangle");
                assert!((r.width() - width).abs() < 0.1, "{mode:?}: {r:?}");
                assert!((r.top() - top).abs() < 1.0, "{mode:?}: {r:?}");
                assert!((r.height() - height).abs() < 0.1, "{mode:?}: {r:?}");
                assert!(collect_shapes(&output.shapes).iter().any(|shape|
                    matches!(shape, egui::Shape::Rect(bg)
                        if bg.rect == r && bg.fill == SpPalette::SURFACE_TRANSLUCENT_20)),
                    "{mode:?} press={press}: focused Home face missing at {r:?}");
            }
        }
    }


    #[test]
    fn w52_retired_menu_geometry_is_not_a_selection_receipt() {
        let row = &build_idle_menu_rows(&sample_idle_model(MainMenuRoute::Home))[0];
        let rect = Rect::from_min_size(pos2(20.0, 30.0), vec2(100.0, 40.0));
        let before = MenuPresentation {
            frame: 10, scope: MainMenuScope { owner: 1, login: 2, page: 3, playing_revision: 0, account: None },
            viewport: egui::ViewportId::ROOT, running: None, shortcut: None,
            right_pane: false, in_game_drawer: false,
        };
        for now in [
            MenuPresentation { frame: 11, ..before },
            MenuPresentation { frame: 12, ..before },
            MenuPresentation { frame: 11, scope: MainMenuScope { login: 4, ..before.scope }, ..before },
        ] {
            let mut selected = MainMenuSelection::default();
            assert_eq!(selected.observe(before, false, true).presented(row, rect, true), (false, false));
            selected.publish(before, true, true);
            {
                let mut admission = selected.observe(now, true, true);
                assert_eq!(admission.presented(row, rect, true), (false, now.frame == 11 && now.scope == before.scope));
                assert_eq!(admission.presented(row, rect.translate(vec2(1.0, 0.0)), true), (false, false));
                assert_eq!(admission.presented(row, rect, false), (false, false));
            }
            // A blocked/inactive next pass cannot consume the witness either.
            assert_eq!(selected.observe(now, false, false).presented(row, rect, true), (false, false));
        }
    }

    #[test]
    fn m8_root_drawer_requires_a_clean_previous_frame_in_the_same_scope() {
        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        let full = Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 720.0));
        let drawer = Rect::from_min_max(full.min, pos2(1280.0, 680.0));
        let model = sample_idle_model(MainMenuRoute::Home);
        let mut focus = Focus::default();
        focus.current = Some(main_menu_item_id("home"));
        let mut scroll = Scroller::default();
        let mut selection = MainMenuSelection::default();
        let scope = MainMenuScope { owner: 10, login: 20, playing_revision: 0, page: 30, account: None };

        let mut frame = |scope, active, stick_input, press| {
            let mut outcome = (None, false);
            let mut output = ctx.run_ui(
                egui::RawInput { screen_rect: Some(full), ..Default::default() },
                |ui| {
                    focus.begin_drawer(ui, None, press, |_| false, true);
                    outcome = draw(
                        &mut focus, &mut scroll, &mut selection, scope, ui, drawer,
                        1.0, 1.0, 0.0, stick_input, active, false, false, &model, None,
                    );
                },
            );
            textures.finish(&mut output);
            assert!(!outcome.1);
            outcome.0
        };
        assert_eq!(frame(scope, true, false, true), None, "first paint cannot select");
        assert_eq!(frame(scope, true, true, true), None, "stick activity with zero delta");
        assert_eq!(frame(scope, true, false, false), None, "rejected input cannot replay");

        let new_page = MainMenuScope { page: 31, ..scope };
        assert_eq!(frame(new_page, true, false, true), None, "old page cannot arm new page");
        assert_eq!(frame(new_page, true, false, true), Some(MainMenuTarget::Tab(Tab::Home)));

        assert_eq!(frame(new_page, false, false, true), None, "inactive drawer cannot select");
        assert_eq!(frame(new_page, true, false, true), None, "inactive frame cannot arm drawer");
        assert_eq!(frame(new_page, true, false, true), Some(MainMenuTarget::Tab(Tab::Home)));

        let signed=MainMenuScope{account:Some((10,7)),..new_page};
        assert_eq!(frame(signed,true,false,true),None,"old personal scope cannot spend A");
        assert_eq!(frame(signed,true,false,true),Some(MainMenuTarget::Tab(Tab::Home)));
        let changed=MainMenuScope{account:Some((10,8)),..signed};
        assert_eq!(frame(changed,true,false,true),None,"same login, changed signed generation");
        assert_eq!(frame(changed,true,false,true),Some(MainMenuTarget::Tab(Tab::Home)));
        assert_eq!(frame(signed,true,false,true),None,"ABA cannot replay a prior selection");
        assert_eq!(frame(signed,true,false,true),Some(MainMenuTarget::Tab(Tab::Home)));
    }

    #[test]
    fn guide_drawer_uses_one_dark_tint_for_launcher_and_running_game() {
        let full = Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 720.0));
        let launcher = Rect::from_min_max(full.min, pos2(1280.0, 680.0));
        let idle = sample_idle_model(MainMenuRoute::Home);
        let game = MainMenuModel {
            running_game: Some(MainMenuRunningGame {
                app_id: 440,
                name: "Running game".to_owned(),
                icon_uri: None,
                in_game: true, can_resume: true, closing: false, controls_available: true,
                guides: Ok(None), achievement_notice: None, notes_available: false,
                recording_available: false,
                recording: None,
                can_switch_windows: false,
            }),
            ..idle.clone()
        };
        for (screen, in_game, model, extent, alpha) in [
            (launcher, false, &idle, 1.0, 179),
            (launcher, false, &idle, 0.5, 89),
            (launcher, false, &idle, 0.0, 0),
            (full, true, &idle, 1.0, 128),
            (full, true, &game, 1.0, 179),
            (full, true, &game, 0.5, 89),
            (full, true, &game, 0.0, 0),
        ] {
            let ctx = egui::Context::default();
            let mut textures = FrameTextures::default();
            let _backdrop = in_game.then(|| super::super::modal_backdrop_gl::PowerBackdrop::new(&ctx, true));
            let mut focus = Focus::default();
            let mut scroll = Scroller::default();
            let mut selection = MainMenuSelection::default();
            let body = compute_main_menu_bounds(screen, 1.0, in_game);
            let mut output = ctx.run_ui(egui::RawInput { screen_rect: Some(full), ..Default::default() }, |ui| {
                focus.begin_drawer(ui, None, false, |_| false, true);
                assert!(!draw(
                    &mut focus, &mut scroll, &mut selection, MainMenuScope::default(),
                    ui, screen, 1.0, extent, 0.0, false, true, in_game, false, model, None,
                ).1);
            });
            textures.finish(&mut output);
            if in_game {
                assert!(!output.shapes.iter().any(|s| matches!(s.shape, egui::Shape::Callback(_))));
            }
            let veils: Vec<_> = output.shapes.iter().filter_map(|s| match &s.shape {
                egui::Shape::Rect(r) if r.rect == body => Some((r.fill, s.clip_rect)),
                _ => None,
            }).collect();
            if alpha == 0 {
                assert!(veils.is_empty());
            } else {
                assert_eq!(veils, vec![(egui::Color32::from_black_alpha(alpha), body)]);
            }
            // Launcher mode extends `<BackgroundGlass>` strictly into the disjoint bottom
            // footer strip (`y=680..720`) without double-darkening `body`; in-game never emits it.
            let footer_band = Rect::from_min_max(pos2(0.0, 680.0), pos2(1280.0, 720.0));
            let footer_veils: Vec<_> = output.shapes.iter().filter_map(|s| match &s.shape {
                egui::Shape::Rect(r) if r.rect == footer_band => Some((r.fill, s.clip_rect)),
                _ => None,
            }).collect();
            if in_game || alpha == 0 {
                assert!(footer_veils.is_empty(), "in_game={in_game} alpha={alpha}");
            } else {
                assert_eq!(
                    footer_veils,
                    vec![(egui::Color32::from_black_alpha(alpha), footer_band)],
                    "launcher footer band must receive single disjoint 0.70 BackgroundGlass dim"
                );
            }
        }
    }

    fn sample_idle_model(active_route: MainMenuRoute) -> MainMenuModel {
        MainMenuModel {
            active_route,
            running_game: None,
            settings_update_pending: false,
        }
    }

    #[test]
    fn drawer_is_240px_between_40px_header_and_footer() {
        // Launcher/pages mode at 1280x720 (`drawer_screen` already ends above 40px footer -> y=0..680).
        let full_720 = Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 720.0));
        let drawer_720 = Rect::from_min_max(pos2(0.0, 0.0), pos2(1280.0, 680.0));
        assert!((compute_main_menu_width(drawer_720, 1.0) - 240.0).abs() < 1e-4);

        let bounds_720 = compute_main_menu_bounds(drawer_720, 1.0, false);
        assert!((bounds_720.top() - 40.0).abs() < 1e-4, "drawer must start below 40px top bar");
        assert!((bounds_720.bottom() - 680.0).abs() < 1e-4, "drawer must end above 40px bottom bar");
        assert!((bounds_720.height() - 640.0).abs() < 1e-4, "expected 640px height at 1280x720");

        let top_bar = Rect::from_min_max(pos2(0.0, 0.0), pos2(1280.0, 40.0));
        let bottom_bar = Rect::from_min_max(pos2(0.0, 680.0), pos2(1280.0, 720.0));
        assert!(!bounds_720.intersect(top_bar).is_positive(), "0 overlap with 40px top bar");
        assert!(!bounds_720.intersect(bottom_bar).is_positive(), "0 overlap with 40px bottom bar");

        // Scaled Odin 3 1920x1080 @ 1.5x (`drawer_screen` ends at 1080 - 60 = 1020).
        let drawer_1080 = Rect::from_min_max(pos2(0.0, 0.0), pos2(1920.0, 1020.0));
        let layout_1080 = compute_main_menu_layout(drawer_1080, 1.5, false);
        assert!((layout_1080.width - 360.0).abs() < 1e-4);
        assert!((layout_1080.bounds.top() - 60.0).abs() < 1e-4);
        assert!((layout_1080.bounds.bottom() - 1020.0).abs() < 1e-4);
        assert!((layout_1080.bounds.height() - 960.0).abs() < 1e-4);
        assert!((layout_1080.row_height - 72.0).abs() < 1e-4);

        // In-game PictureSurface::Drawer mode: top=0, bottom = 720 - 40 = 680.
        let bounds_ingame = compute_main_menu_bounds(full_720, 1.0, true);
        assert!((bounds_ingame.top() - 0.0).abs() < 1e-4);
        assert!((bounds_ingame.bottom() - 680.0).abs() < 1e-4);
        assert!(!bounds_ingame.intersect(bottom_bar).is_positive());

        // Narrow viewport clamp (`<= 92%` of viewport width) and 44px row_height floor.
        let narrow = Rect::from_min_size(Pos2::ZERO, vec2(200.0, 400.0));
        assert!((compute_main_menu_width(narrow, 1.0) - 184.0).abs() < 1e-4);
        let compact_layout = compute_main_menu_layout(drawer_720, 0.67, false);
        assert!(compact_layout.row_height >= paint::MIN_HIT_TARGET_PX);

        // NaN guards.
        assert!((compute_main_menu_width(drawer_720, f32::NAN) - 240.0).abs() < 1e-4);
        let nan_bounds = compute_main_menu_bounds(Rect::NOTHING, f32::NAN, false);
        assert!(nan_bounds.min.x.is_finite() && nan_bounds.min.y.is_finite());
    }

    #[test]
    fn idle_menu_has_exact_8_official_items_media_not_screenshots_and_zero_exit_bar() {
        let model = sample_idle_model(MainMenuRoute::Media);
        let rows = build_idle_menu_rows(&model);
        assert_eq!(rows.len(), 8, "idle main menu must have strictly 8 focusable rows");

        let expected: [(&str, &str, &str, &str, MainMenuTarget); 8] = [
            ("home", icons::HOUSE, "#Menu_Home", t!("Home"), MainMenuTarget::Tab(Tab::Home)),
            ("library", icons::BOOKS, "#StartPage_Library", t!("Library"), MainMenuTarget::Tab(Tab::Library)),
            ("store", icons::STORE, "#StartPage_Store", t!("Store"), MainMenuTarget::Tab(Tab::Store)),
            ("friends", icons::USERS, "#Menu_FriendsChat", t!("Friends & Chat"), MainMenuTarget::Tab(Tab::Friends)),
            ("media", icons::IMAGE, "#MainTabsMedia", t!("Media"), MainMenuTarget::Media),
            ("downloads", icons::DOWNLOAD, "#MainTabsDownload", t!("Downloads"), MainMenuTarget::Tab(Tab::Downloads)),
            ("settings", icons::GEAR, "#Menu_Settings", t!("Settings"), MainMenuTarget::Settings),
            ("power", icons::POWER, "#Menu_Power", t!("Power"), MainMenuTarget::Power),
        ];

        for (idx, (row, (key, icon, token, fallback, target))) in rows.iter().zip(expected.iter()).enumerate() {
            assert_eq!(row.id, main_menu_item_id(key), "row {idx} id mismatch");
            assert_eq!(row.icon, *icon, "row {idx} icon mismatch");
            assert_eq!(row.label, i18n::steam_loc_or(token, fallback), "row {idx} Valve token {token}");
            assert_eq!(row.target, *target, "row {idx} target mismatch");
            assert!(!row.danger, "idle row {idx} must not be marked danger");
        }

        // Item 5 is strictly "Media" / "媒体", NEVER "Screenshots" / "截图".
        assert_eq!(rows[4].label, i18n::steam_loc_or("#MainTabsMedia", t!("Media")));
        assert!(!rows[4].label.eq_ignore_ascii_case("Screenshots"));
        assert_ne!(rows[4].label, "截图");

        // Active route pill marks strictly the matching route.
        assert!(rows[4].active_route);
        assert_eq!(rows.iter().filter(|r| r.active_route).count(), 1);
        let other_rows = build_idle_menu_rows(&sample_idle_model(MainMenuRoute::Other));
        assert_eq!(other_rows.iter().filter(|r| r.active_route).count(), 0);

        // Idle rows never carry social or download counts. Only the Settings
        // row can carry a pending system/client update mark.
        assert!(rows.iter().all(|row| row.end_mark.is_empty()));
        let pending = MainMenuModel { settings_update_pending: true, ..model };
        let rows_pending = build_idle_menu_rows(&pending);
        assert_eq!(rows_pending.iter().filter(|row| !row.end_mark.is_empty()).count(), 1);
        assert_eq!(rows_pending[6].end_mark, "!");

        // INSTANT-FAIL REDLINE: ZERO "Exit Big Picture" / "leave" row and ZERO "user-header" profile row.
        assert!(rows.iter().all(|r| r.id != main_menu_item_id("leave")));
        assert!(rows.iter().all(|r| r.id != main_menu_item_id("user-header")));
        assert!(rows.iter().all(|r| !r.label.contains("Exit Big Picture")));
        assert!(rows.iter().all(|r| !r.label.contains("Return to game")));
    }

    #[test]
    fn m42b_native_footer_select_requires_same_row_focus_geometry_and_neutral_frame() {
        let id = Id::new("guide-row");
        let other = Id::new("other");
        let rect = Rect::from_min_size(pos2(8.0,16.0), vec2(176.0,44.0));
        let row = MainMenuRow { id, icon:"", label:String::from("Select"), end_mark:"",
            active_route:false, danger:false, target:MainMenuTarget::Settings };
        let previous = [PresentedRow { id, target:row.target, rect }];
        let mut next = Vec::new();
        let mut gate = RowAdmission { native_footer_row:Some(id), download_phase:None,
            scope:MainMenuScope { owner:1, login:2, playing_revision:3, page:4, account:None },
            right_pane:true, register:true, previous:&previous, previous_registration_only:false, next:&mut next };
        assert!(!gate.take_native_footer_select(other,Some(other),true,true));
        let stable = gate.presented(&row,rect,true).0;
        assert!(gate.take_native_footer_select(id,Some(id),stable,true));
        assert!(!gate.take_native_footer_select(id,Some(id),stable,true), "one tap cannot replay");
        let moved = gate.presented(&row,rect.translate(vec2(0.0,1.0)),true).0;
        let replaced = MainMenuRow { target:MainMenuTarget::Power, ..row };
        let swapped = gate.presented(&replaced,rect,true).0;
        for (focus,selectable,neutral) in [(Some(other),true,true),(Some(id),moved,true),
            (Some(id),swapped,true),(Some(id),true,false)] {
            gate.native_footer_row=Some(id);
            assert!(!gate.take_native_footer_select(id,focus,selectable,neutral));
            assert!(!gate.take_native_footer_select(id,Some(id),true,true), "a rejection consumes the original receipt");
        }
    }

    #[test]
    fn w38_menu_rows_publish_only_the_current_static_control() {
        let rows = build_idle_menu_rows(&sample_idle_model(MainMenuRoute::Home));
        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        let rect = Rect::from_min_size(pos2(8.0, 16.0), vec2(176.0, 44.0));
        let mut output = ctx.run_ui(egui::RawInput::default(), |ui| {
            for row in &rows {
                paint::qa_begin_frame(true);
                let mut focus = Focus::default();
                focus.current = Some(row.id);
                focus.begin(ui, None, false);
                paint_menu_row(ui, Some(&mut focus), row, MenuPane::Root, rect, rect, 1.0, true, None, None, None);
                let id = focus.current.unwrap();
                assert_eq!(id, row.id);
                assert_eq!(paint::qa_menu_label(id, rect).as_deref(), Some(row.label.as_str()));
                assert!(paint::qa_menu_label(id.with("covered-header"), rect).is_none());
            }
            let mut private_row = rows[0].clone();
            private_row.label = "nickname or custom path".into();
            private_row.target = MainMenuTarget::OpenRunningGame(42);
            paint::qa_begin_frame(true);
            paint_menu_row(ui, None, &private_row, MenuPane::Root, rect, rect, 1.0, true, None, None, None);
            assert_eq!(paint::qa_menu_label(private_row.id, rect).as_deref(), Some(t!("Running game")));
            paint::qa_begin_frame(false);
        });
        textures.finish(&mut output);
    }

    #[test]
    fn w52_running_entry_notice_keeps_row_and_retires_old_paint() {
        use MainMenuTarget as T;
        use RunningGuidesBlock as Block;
        let mut game = MainMenuRunningGame { app_id: 42, name: "Synthetic".into(),
            icon_uri: None, in_game: true, can_resume: true, closing: false, controls_available: true, guides: Ok(Some(9)),
            achievement_notice: None, notes_available: false, recording_available: false,
            recording: None, can_switch_windows: false };
        let row = |g: &MainMenuRunningGame, key| build_running_game_rows(g).into_iter()
            .find(|r| r.id == main_menu_item_id(key)).unwrap();
        let guides = row(&game, "running-guides");
        let achievements = row(&game, "running-achievements");
        let rect = Rect::from_min_size(pos2(20.0, 10.0), vec2(260.0, 46.0));
        for reason in [Block::Offline, Block::Reconnecting, Block::Session] {
            game.guides = Err(reason); game.achievement_notice = Some(reason);
            let new_g = row(&game, "running-guides");
            let new_a = row(&game, "running-achievements");
            assert_eq!(new_g.id, guides.id); assert_eq!(new_a.id, achievements.id);
            assert_eq!(new_g.target, T::GuidesUnavailable(42, reason));
            assert_eq!(new_a.target, T::AchievementsNotice(42, reason));
            assert_ne!(new_g.label, guides.label); assert_ne!(new_a.label, achievements.label);
            let previous = [PresentedRow { id: guides.id, target: guides.target, rect },
                PresentedRow { id: achievements.id, target: achievements.target, rect }];
            let mut next = Vec::new();
            let mut gate = RowAdmission { native_footer_row: None, download_phase: None, scope: MainMenuScope { owner: 1, login: 2,
                playing_revision: 3, page: 4, account: None }, right_pane: true,
                register: true, previous: &previous, previous_registration_only: false, next: &mut next };
            assert_eq!(gate.presented(&new_g, rect, true), (false, false));
            assert_eq!(gate.presented(&new_a, rect, true), (false, false));
        }
        game.guides = Ok(Some(10));
        let replacement = row(&game, "running-guides");
        assert_eq!(replacement.id, guides.id);
        assert_ne!(replacement.target, guides.target);
    }

    #[test]
    fn w29_long_running_title_stays_on_one_line_before_the_caret() {
        let running = MainMenuRunningGame {
            app_id: 440, name: "正在运行的超长游戏名称".repeat(32), icon_uri: None,
            in_game: true, can_resume: true, closing: false, controls_available: true, guides: Ok(None), achievement_notice: None, notes_available: false, recording_available: false, recording: None, can_switch_windows: false,
        };
        let entry = running_game_entry(&running, false);
        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        for s in [1.0, 1.5] {
            let rect = Rect::from_min_size(pos2(12.0, 28.0), vec2(240.0, 46.0) * s);
            let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
                paint_menu_row(ui, None, &entry, MenuPane::Root, rect, rect, s, false, None, None, None);
            });
            textures.finish(&mut out);
            let mut title_right = None;
            let mut caret_left = None;
            for sh in &out.shapes {
                if let egui::Shape::Text(t) = &sh.shape {
                    if t.galley.job.text == running.name {
                        assert!(t.galley.elided);
                        assert_eq!(t.galley.rows.len(), 1);
                        title_right = Some(sh.clip_rect.right());
                    } else if t.galley.job.text == entry.end_mark {
                        caret_left = Some(t.pos.x);
                    }
                }
            }
            assert!(title_right.expect("game title") <= caret_left.expect("running controls caret"));
        }
    }

    #[test]
    fn w42_running_menu_receipt_shows_safe_failure_and_new_saving_without_media_success() {
        use crate::app::client_lifecycle::{RecentRecordingState as Recent, RecordingSaveFailure as Failure};
        let mut running = MainMenuRunningGame {
            app_id: 42, name: "Synthetic".into(), icon_uri: None, in_game: true, can_resume: true, closing: false, controls_available: true,
            guides: Ok(None), achievement_notice: None, notes_available: false, recording_available: true, can_switch_windows: false,
            recording: Some(RunningRecording { launch: (7, 42, 3), sealed_ticket: None, savable_ms: None,
                recent: Some(Recent::Failed { reason: Failure::Writeback }) }),
        };
        let row = |r: &MainMenuRunningGame| build_running_game_rows(r).into_iter()
            .find(|row| row.target == MainMenuTarget::GameRecording(42)).unwrap().label;
        assert!(row(&running).contains(Failure::Writeback.message()));
        #[cfg(target_os = "linux")]
        assert!(!build_running_game_rows(&running).iter().any(|r| matches!(r.target, MainMenuTarget::RecordingMedia(_))));
        running.recording.as_mut().unwrap().recent = Some(Recent::Failed { reason: Failure::Authorization });
        assert!(row(&running).contains(Failure::Authorization.message()));
        running.recording.as_mut().unwrap().recent = Some(Recent::Saving);
        assert_eq!(row(&running), t!("Game Recording: Saving clip…"));
        running.recording.as_mut().unwrap().recent = Some(Recent::Saved { duration_ms: 29_999 });
        assert_eq!(row(&running), t!("Game Recording: Clip saved ({seconds}s)", seconds = "29.999"));
        running.recording.as_mut().unwrap().recent = None;
        assert_eq!(row(&running), t!("Game Recording"));
    }


    #[test]
    fn m56i_static_control_geometry_cannot_transfer_between_launches_or_readers() {
        use MainMenuTarget as Target;

        let owner = 7;
        let ticket = std::time::Instant::now();
        let playing = |app_id, launch_serial, guide_generation| MainMenuRunningGame {
            app_id,
            name: "Identical synthetic title".into(),
            icon_uri: None,
            in_game: true,
            can_resume: true,
            closing: false,
            controls_available: true,
            guides: Ok(Some(guide_generation)),
            achievement_notice: None,
            notes_available: true,
            recording_available: true,
            recording: Some(RunningRecording {
                launch: (owner, app_id, launch_serial),
                sealed_ticket: Some(ticket),
                savable_ms: Some(3000),
                recent: None,
            }),
            can_switch_windows: false,
        };
        let make_frame = |game: &MainMenuRunningGame, frame, revision| MenuPresentation {
            frame,
            scope: MainMenuScope {
                owner,
                login: 2,
                playing_revision: revision,
                page: 4,
                account: None,
            },
            viewport: egui::ViewportId::ROOT,
            running: Some((game.app_id, game.in_game, game.can_resume, game.closing)),
            shortcut: None,
            right_pane: true,
            in_game_drawer: true,
        };
        let exercise = |selection: &mut MainMenuSelection,
                        game: &MainMenuRunningGame,
                        now,
                        footer: Option<Id>,
                        expected: &[bool],
                        allow_footer: bool| {
            let rows = build_running_game_rows(game);
            assert_eq!(rows.len(), expected.len());
            selection.native_footer_row = footer;
            let mut admission = selection.observe(now, true, true);
            let mut footer_claims = 0;
            for (n, (row, &can_select)) in rows.iter().zip(expected).enumerate() {
                let rect =
                    Rect::from_min_size(pos2(245.0, 50.0 + n as f32 * 48.0), vec2(220.0, 48.0));
                let (selectable, geometry_only) = admission.presented(row, rect, true);
                assert_eq!(
                    (selectable, geometry_only),
                    (can_select, false),
                    "{:?}",
                    row.target
                );
                if admission.take_native_footer_select(row.id, footer, selectable, true) {
                    assert_eq!(row.target, Target::ExitGame(game.app_id));
                    footer_claims += 1;
                    assert!(!admission.take_native_footer_select(row.id, footer, selectable, true));
                }
            }
            assert_eq!(footer_claims, usize::from(allow_footer));
            selection.publish(now, true, false);
        };

        let a = playing(42, 11, 21);
        let b = playing(43, 12, 21);
        let b_relaunched = playing(43, 13, 21);
        let b_reader_replaced = playing(43, 13, 22);
        let stop = main_menu_item_id("stop");
        let opener = running_game_item_id();

        assert_eq!(
            running_game_entry(&a, false).target,
            Target::OpenRunningGame(42)
        );
        assert_eq!(
            running_game_entry(&b, false).target,
            Target::OpenRunningGame(43)
        );
        assert_eq!(running_game_entry(&b, false).id, opener);
        let targets_b = build_running_game_rows(&b);
        assert_eq!(
            targets_b.iter().map(|r| r.target).collect::<Vec<_>>(),
            vec![
                Target::ResumeGame(43),
                Target::ControllerSettings(43),
                Target::GameDetails(43),
                Target::Achievements(43),
                Target::Guides(43, Some(21)),
                Target::Notes(43),
                Target::GameRecording(43),
                Target::SaveRecentRecording((owner, 43, 12), ticket),
                Target::ExitGame(43),
            ]
        );
        assert_eq!(
            build_idle_menu_rows(&sample_idle_model(MainMenuRoute::Library)).map(|r| r.id),
            [
                "home",
                "library",
                "store",
                "friends",
                "media",
                "downloads",
                "settings",
                "power"
            ]
            .map(main_menu_item_id)
        );

        let mut selection = MainMenuSelection::default();
        exercise(
            &mut selection,
            &a,
            make_frame(&a, 1, 6),
            None,
            &[false; 9],
            false,
        );
        exercise(
            &mut selection,
            &b,
            make_frame(&b, 2, 7),
            Some(stop),
            &[false; 9],
            false,
        );
        exercise(
            &mut selection,
            &b,
            make_frame(&b, 3, 7),
            Some(stop),
            &[true; 9],
            true,
        );

        // Same AppId, same geometry and same ordinary targets: only the
        // launch scope distinguishes an old Exit contact from the new run.
        assert_ne!(
            targets_b[7].id,
            build_running_game_rows(&b_relaunched)[7].id
        );
        exercise(
            &mut selection,
            &b_relaunched,
            make_frame(&b_relaunched, 4, 8),
            Some(stop),
            &[false; 9],
            false,
        );
        exercise(
            &mut selection,
            &b_relaunched,
            make_frame(&b_relaunched, 5, 8),
            Some(stop),
            &[true; 9],
            true,
        );

        // The new guide reader changes only one target under the same stamp.
        // The guide's old visible row is not selectable despite unchanged ID.
        exercise(
            &mut selection,
            &b_reader_replaced,
            make_frame(&b_reader_replaced, 6, 8),
            None,
            &[true, true, true, true, false, true, true, true, true],
            false,
        );
        exercise(
            &mut selection,
            &b_reader_replaced,
            make_frame(&b_reader_replaced, 7, 8),
            None,
            &[true; 9],
            false,
        );
    }

    #[test]
    fn running_game_renders_one_root_entry_and_ordered_right_controls() {
        use MainMenuTarget as Target;
        let app = 440;
        let mut running = MainMenuRunningGame {
            app_id: app, name: "Team Fortress 2".to_owned(), icon_uri: None,
            in_game: true, can_resume: true, closing: false, controls_available: true, guides: Ok(None), achievement_notice: None, notes_available: true, recording_available: true, recording: None, can_switch_windows: false,
        };
        let normal = [
            Target::ResumeGame(app), Target::ControllerSettings(app), Target::GameDetails(app),
            Target::Achievements(app), Target::Guides(app, None), Target::Notes(app),
            Target::GameRecording(app), Target::ExitGame(app),
        ];
        let targets = |r: &MainMenuRunningGame| {
            build_running_game_rows(r).into_iter().map(|r| r.target).collect::<Vec<_>>()
        };
        assert_eq!(targets(&running).as_slice(), &normal);
        running.notes_available = false;
        assert!(!targets(&running).contains(&Target::Notes(app)));
        running.recording_available = false;
        assert_eq!(targets(&running).as_slice(), &[
            Target::ResumeGame(app), Target::ControllerSettings(app), Target::GameDetails(app),
            Target::Achievements(app), Target::Guides(app, None), Target::ExitGame(app),
        ]);
        running.notes_available = true;
        running.recording_available = true;
        running.in_game = false;
        assert_eq!(targets(&running).as_slice(), &normal[1..]);
        running.in_game = true;
        running.can_switch_windows = true;
        let mut multi = normal.to_vec();
        multi.insert(multi.len() - 1, Target::SwitchWindows(app));
        assert_eq!(targets(&running).as_slice(), multi.as_slice());

        let rows = build_running_game_rows(&running);
        let model = MainMenuModel {
            running_game: Some(running),
            ..sample_idle_model(MainMenuRoute::Home)
        };
        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 720.0));
        let mut focus = Focus::default();
        let mut scroll = Scroller::default();
        let mut selection = MainMenuSelection::default();
        let mut frame = |focus: &mut Focus, pane, press| {
            let mut picked = None;
            let mut out = ctx.run_ui(
                egui::RawInput { screen_rect: Some(screen), ..Default::default() },
                |ui| {
                    focus.begin_drawer(ui, None, press, |_| false, true);
                    picked = draw(
                        focus, &mut scroll, &mut selection, MainMenuScope::default(),
                        ui, screen, 1.0, 1.0, 0.0, false, true, true, pane, &model, None,
                    ).0;
                },
            );
            textures.finish(&mut out);
            let labels = collect_shapes(&out.shapes).into_iter().filter_map(|s| {
                if let egui::Shape::Text(t) = s {
                    Some((t.galley.job.text.clone(), t.pos))
                } else {
                    None
                }
            }).collect::<Vec<_>>();
            (picked, labels)
        };
        let label_pos = |labels: &[(String, Pos2)], label: &str| {
            labels.iter().find_map(|(t, pos)| (t == label).then_some(*pos))
        };

        focus.current = Some(running_game_item_id());
        assert_eq!(frame(&mut focus, false, false).0, None);
        let (picked, labels) = frame(&mut focus, false, true);
        assert_eq!(picked, Some(Target::OpenRunningGame(app)));
        let title = label_pos(&labels, "Team Fortress 2").unwrap();
        let home = label_pos(&labels, t!("Home")).unwrap();
        assert!(title.x < 240.0 && title.y < home.y);
        assert!(label_pos(&labels, icons::CARET_RIGHT).is_some());
        assert!(rows.iter().all(|r| label_pos(&labels, &r.label).is_none()));

        focus = Focus::default();
        let (_, labels) = frame(&mut focus, true, false);
        assert_eq!(focus.current, Some(main_menu_item_id("resume-game")));
        assert!(!focus.exists(main_menu_item_id("home")), "painted parent must not take focus");
        assert!(label_pos(&labels, t!("Home")).unwrap().x < 240.0);
        let mut previous_y = f32::NEG_INFINITY;
        for row in &rows {
            let pos = label_pos(&labels, &row.label).expect("expected real action label");
            assert!(pos.x >= 240.0 && pos.y > previous_y, "wrong pane/order for {:?}", row.target);
            previous_y = pos.y;
        }
        assert_eq!(frame(&mut focus, true, true).0, Some(Target::ResumeGame(app)));
        focus.current = rows.last().map(|row| row.id);
        let _ = frame(&mut focus, false, false);
        assert_eq!(focus.current, Some(running_game_item_id()));
        assert_eq!(frame(&mut focus, false, true).0, Some(Target::OpenRunningGame(app)));
    }

    #[test]
    fn headless_draw_emits_zero_profile_or_exit_text_and_activates_rows() {
        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        let full_screen = Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 720.0));
        let drawer_screen = Rect::from_min_max(pos2(0.0, 0.0), pos2(1280.0, 680.0));
        let model = sample_idle_model(MainMenuRoute::Home);

        let mut focus = Focus::default();
        focus.current = Some(main_menu_item_id("home"));
        let mut scroll = Scroller::default();

        let mut selection = MainMenuSelection::default();

        // Frame 1: idle draw preserves `menu_id("home")` focus and emits zero profile/exit clutter.
        let mut out1 = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(full_screen),
                ..Default::default()
            },
            |ui| {
                focus.begin_drawer(ui, None, false, |_| false, true);
                let (target, outside) = draw(
                    &mut focus,
                    &mut scroll,
                    &mut selection,
                    MainMenuScope::default(),
                    ui,
                    drawer_screen,
                    1.0,
                    1.0,
                    0.0,
                    false,
                    true,
                    false,
                    false,
                    &model,
                    None,
                );
                assert_eq!(target, None);
                assert!(!outside);
            },
        );
        textures.finish(&mut out1);
        assert_eq!(focus.current, Some(main_menu_item_id("home")));

        let shapes = collect_shapes(&out1.shapes);
        let mut saw_media = false;
        let mut saw_friends = false;
        for shape in &shapes {
            if let egui::Shape::Text(text) = shape {
                let s = text.galley.job.text.trim();
                assert!(
                    !s.contains("Exit Big Picture")
                        && !s.contains("Return to game")
                        && !s.eq_ignore_ascii_case("Screenshots")
                        && s != "截图",
                    "forbidden legacy text painted in Left Steam Main Menu: `{s}`"
                );
                if s == t!("Media") {
                    saw_media = true;
                    assert!((text.pos.x - 60.0).abs() <= 1.0, "30px left inset, then icon/gap");
                }
                if s == t!("Friends & Chat") {
                    saw_friends = true;
                }
                assert!(!s.chars().all(|c| c.is_ascii_digit()) || s.is_empty(),
                    "forbidden numeric counter painted: {s}");
                assert_ne!(s, "!", "no update mark without verified pending state");
                assert!(
                    text.pos.y >= 40.0 - 1e-3 && text.pos.y <= 680.0 + 1e-3,
                    "menu text `{s}` at y={} escaped 40px top/bottom chrome bounds",
                    text.pos.y
                );
            }
        }
        assert!(saw_friends, "Friends & Chat row must still be painted");
        assert!(saw_media, "Left Steam Main Menu must render `Media` item");

        // Frame 2: `A` press on focused `home` activates `Tab::Home`.
        let mut target_home = None;
        let mut out2 = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(full_screen),
                ..Default::default()
            },
            |ui| {
                focus.begin_drawer(ui, None, true, |_| false, true);
                let (target, _) = draw(
                    &mut focus,
                    &mut scroll,
                    &mut selection,
                    MainMenuScope::default(),
                    ui,
                    drawer_screen,
                    1.0,
                    1.0,
                    0.0,
                    false,
                    true,
                    false,
                    false,
                    &model,
                    None,
                );
                target_home = target;
            },
        );
        textures.finish(&mut out2);
        assert_eq!(target_home, Some(MainMenuTarget::Tab(Tab::Home)));

        // Frame 3: D-pad Down moves focus from `home` -> `library`.
        let mut out3 = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(full_screen),
                ..Default::default()
            },
            |ui| {
                focus.begin_drawer(ui, Some(Dir::Down), false, |_| false, true);
                let _ = draw(
                    &mut focus,
                    &mut scroll,
                    &mut selection,
                    MainMenuScope::default(),
                    ui,
                    drawer_screen,
                    1.0,
                    1.0,
                    0.0,
                    false,
                    true,
                    false,
                    false,
                    &model,
                    None,
                );
            },
        );
        textures.finish(&mut out3);
        assert_eq!(focus.current, Some(main_menu_item_id("library")));

        // Frame 4: `A` press activates `Tab::Library`.
        let mut target_library = None;
        let mut out4 = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(full_screen),
                ..Default::default()
            },
            |ui| {
                focus.begin_drawer(ui, None, true, |_| false, true);
                let (target, _) = draw(
                    &mut focus,
                    &mut scroll,
                    &mut selection,
                    MainMenuScope::default(),
                    ui,
                    drawer_screen,
                    1.0,
                    1.0,
                    0.0,
                    false,
                    true,
                    false,
                    false,
                    &model,
                    None,
                );
                target_library = target;
            },
        );
        textures.finish(&mut out4);
        assert_eq!(target_library, Some(MainMenuTarget::Tab(Tab::Library)));
    }

    #[test]
    fn main_menu_reference_scene_geometry_is_exact_at_142dpr() {
        let s = 1.42;
        // Reference viewport height is 763 CSS; its menu ends at CSS y=722.5.
        let drawer = Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 722.5) * s);
        let layout = compute_main_menu_layout(drawer, s, false);
        assert!((layout.width / s - 240.0).abs() < 0.01);
        assert!((layout.bounds.top() / s - 40.0).abs() < 0.01);
        assert!((layout.bounds.height() / s - 682.5).abs() < 0.01);
        assert!((layout.row_height / s - 48.0).abs() < 0.01);
        assert_eq!(SpPalette::GREYNEUTRAL_2, egui::Color32::from_rgb(14, 20, 27));
        assert_eq!(SpPalette::GREYNEUTRAL_12, egui::Color32::from_rgb(184, 188, 191));
        assert_eq!(SpPalette::BLUE_8, egui::Color32::from_rgb(26, 159, 255));
    }

    #[test]
    fn tb0c_launcher_reference_scale_locks_1080p_to_341px_and_68px_pitch_without_shrinking_720p() {
        let fhd = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0));
        let locked = launcher_reference_scale(fhd, 1.7665, 1.0);
        assert!((locked - 1.42).abs() < 1e-4);
        let drawer = Rect::from_min_max(pos2(0.0, 0.0), pos2(1920.0, 1021.0));
        let layout = compute_main_menu_layout(drawer, locked, false);
        assert!((layout.width - 340.8).abs() < 0.1, "expected ~341px width, got {}", layout.width);
        assert!((layout.row_height - 68.16).abs() < 0.1, "expected ~68.2px row pitch, got {}", layout.row_height);
        assert!((layout.bounds.top() - 56.8).abs() < 0.1, "expected ~57px top inset, got {}", layout.bounds.top());

        // 1353x761 @ DPR 1.42 stays 1.0 (340.8 physical px).
        let ref_css = Rect::from_min_size(Pos2::ZERO, vec2(1920.0 / 1.42, 1080.0 / 1.42));
        assert!((launcher_reference_scale(ref_css, 1.0, 1.42) - 1.0).abs() < 1e-4);

        // 1280x720 desktop @ 1.0x is never shrunk below 1.0.
        let hd = Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 720.0));
        assert!((launcher_reference_scale(hd, 1.0, 1.0) - 1.0).abs() < 1e-4);

        // Idle grid on 1920x1080 @ 1.42x with 59px footer centers row 0 at y≈269px
        // and row 6 (Settings) at y≈678px, matching SteamOS golden captures.
        let footer_h = chrome::standard_launcher_footer_height(fhd, locked);
        let menu_screen = Rect::from_min_max(fhd.min, pos2(fhd.right(), fhd.bottom() - footer_h));
        let grid = IdleLauncherGrid::responsive(fhd, menu_screen, locked).unwrap();
        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        let mut focus = Focus::default();
        let mut scroll = Scroller::default();
        let mut selection = MainMenuSelection::default();
        let model = sample_idle_model(MainMenuRoute::Home);
        focus.current = Some(main_menu_item_id("home"));
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(fhd), ..Default::default() }, |ui| {
            focus.begin_drawer(ui, None, false, |_| false, true);
            let _ = draw(
                &mut focus, &mut scroll, &mut selection, MainMenuScope::default(),
                ui, menu_screen, locked, 1.0, 0.0, false, true, false, false, &model, Some(grid),
            );
        });
        textures.finish(&mut out);
        let (home_rect, _) = focus.focused().unwrap();
        assert!((home_rect.top() - 269.0).abs() < 0.5, "expected row 0 top ≈ 269px, got {}", home_rect.top());
        assert!((home_rect.height() - 68.16).abs() < 0.1, "expected 68.16px pitch, got {}", home_rect.height());
        let settings_top = home_rect.top() + 6.0 * home_rect.height();
        assert!((settings_top - 678.0).abs() < 0.5, "expected row 6 top ≈ 678px, got {settings_top}");
    }

    #[test]
    fn m25t_real_root_menu_matches_public_unfocused_rows_without_shrinking_720p() {
        // home.steam-menu.{default,home,settings,library}.layout.json:
        // the selected Home has a transformed visual box; derive its
        // untransformed 48 CSS row from the next untransformed row.
        let home_css = 237.5 - 48.0;
        let settings_css = 477.5;
        for (width, height, picture, expected_scale) in [
            (1920.0, 1080.0, 1.7665, 1.42),
            (1280.0, 720.0, 1.0, 1.0),
        ] {
            let ctx = egui::Context::default();
            let mut textures = FrameTextures::default();
            let full = Rect::from_min_size(Pos2::ZERO, vec2(width, height));
            let s = launcher_reference_scale(full, picture, 1.0);
            assert!((s - expected_scale).abs() < 1e-4);
            let body = Rect::from_min_max(
                pos2(full.left(), full.top() + chrome::header_height(full, s)),
                pos2(full.right(), full.bottom() - chrome::standard_launcher_footer_height(full, s)),
            );
            let drawer = Rect::from_min_max(full.min, body.max);
            let grid = IdleLauncherGrid::from_chrome_body(body, s).unwrap();
            let model = sample_idle_model(MainMenuRoute::Home);
            let mut focus = Focus::default();
            focus.current = Some(main_menu_item_id("home"));
            let mut scroll = Scroller::default();
            let mut selection = MainMenuSelection::default();
            let mut frame_output = ctx.run_ui(egui::RawInput { screen_rect: Some(full), ..Default::default() }, |ui| {
                focus.begin_drawer(ui, None, false, |_| false, true);
                assert_eq!(draw_with_shortcut(&mut focus, &mut scroll, &mut selection,
                    MainMenuScope::default(), ui, drawer, s, 1.0, 0.0, false, true,
                    false, false, &model, None, Some(grid), Some(body), false), (None, false));
                let (home, _) = focus.focused().expect("actually painted Home");
                assert!(body.contains_rect(home));
                assert!((home.width() - 240.0 * s).abs() < 0.1);
                assert!((home.height() - 48.0 * s).abs() < 0.1);
                let settings_y = home.top() + 6.0 * home.height();
                if width == 1920.0 {
                    assert!((home.top() - home_css * 1.42).abs() < 0.5);
                    assert!((settings_y - settings_css * 1.42).abs() < 0.5);
                } else {
                    // No optical calibration may compress the actual
                    // 720p width/pitch or escape the smaller body.
                    assert!(home.top() >= body.top());
                    assert!(settings_y + home.height() <= body.bottom());
                }
            });
            textures.finish(&mut frame_output);
        }
    }

    #[test]
    fn tb0c_launcher_drawer_submits_right_hand_backdrop_blur_before_dark_dim() {
        let full = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0));
        let drawer = Rect::from_min_max(full.min, pos2(1920.0, 1021.0));
        let model = sample_idle_model(MainMenuRoute::Home);
        let scale = 1.42;
        let body = compute_main_menu_bounds(drawer, scale, false);
        let expected_exposed = Rect::from_min_max(
            pos2(compute_main_menu_width(drawer, scale), body.top()),
            body.max,
        );

        // 1. Launcher mode with Glow enabled emits a PaintCallback strictly on the right-hand
        // exposed backdrop BEFORE the 0.70 dark dim rectangle.
        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        let _backdrop = super::super::modal_backdrop_gl::PowerBackdrop::new(&ctx, true);
        let mut focus = Focus::default();
        let mut scroll = Scroller::default();
        let mut selection = MainMenuSelection::default();
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(full), ..Default::default() }, |ui| {
            focus.begin_drawer(ui, None, false, |_| false, true);
            let _ = draw(
                &mut focus, &mut scroll, &mut selection, MainMenuScope::default(),
                ui, drawer, scale, 1.0, 0.0, false, true, false, false, &model, None,
            );
        });
        textures.finish(&mut out);
        let cb_idx = out.shapes.iter().position(|s| matches!(&s.shape,
            egui::Shape::Callback(cb) if cb.rect == expected_exposed)).expect("missing right-hand blur callback");
        let dim_idx = out.shapes.iter().position(|s| matches!(&s.shape,
            egui::Shape::Rect(r) if r.rect == body && r.fill == egui::Color32::from_black_alpha(179)))
            .expect("missing 0.70 dark dim");
        assert!(cb_idx < dim_idx, "blur callback must run strictly before dark dim");

        // 2. In-game drawer and zero-extent launcher must NOT emit a root blur callback.
        for (in_game, extent) in [(true, 1.0), (false, 0.0)] {
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(full), ..Default::default() }, |ui| {
                focus.begin_drawer(ui, None, false, |_| false, true);
                let _ = draw(
                    &mut focus, &mut scroll, &mut selection, MainMenuScope::default(),
                    ui, drawer, scale, extent, 0.0, false, true, in_game, false, &model, None,
                );
            });
            textures.finish(&mut out);
            assert!(!out.shapes.iter().any(|s| matches!(s.shape, egui::Shape::Callback(_))),
                "unexpected blur callback for in_game={in_game}, extent={extent}");
        }
    }

    #[test]
    fn w51_actual_left_and_qam_respect_global_contrast_not_noisy_decky_and_retain_default_glass() {
        let full = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0));
        let drawer = Rect::from_min_max(full.min, pos2(1920.0, 1021.0));
        let scale = 1.42;
        let bounds = compute_main_menu_bounds(drawer, scale, false);
        let footer = super::super::modal_backdrop_paint::background_glass_footer_band(bounds, full);
        let body_veil = egui::Color32::from_black_alpha(179);
        let model = sample_idle_model(MainMenuRoute::Home);
        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        let _owner = super::super::modal_backdrop_gl::PowerBackdrop::new(&ctx, true);
        let right_ctx = egui::Context::default();
        let mut right_textures = FrameTextures::default();
        let _right_owner = super::super::modal_backdrop_gl::PowerBackdrop::new(&right_ctx, true);
        let mut focus = Focus::default();
        let mut scroll = Scroller::default();
        let mut selection = MainMenuSelection::default();
        let right_panel = bounds.right() - 350.0;
        let right_exposed = Rect::from_min_max(bounds.min, pos2(right_panel, bounds.bottom()));
        let count_dim = |out: &egui::FullOutput, rect| out.shapes.iter().filter(|sh|
            matches!(&sh.shape, egui::Shape::Rect(r) if r.rect == rect && r.fill == body_veil)).count();
        let callback_count = |out: &egui::FullOutput| out.shapes.iter().filter(|sh|
            matches!(&sh.shape, egui::Shape::Callback(_))).count();
        for (contrast, noise) in [(false,true),(true,false),(true,true),(false,false)] {
            for c in [&ctx,&right_ctx] {
                c.data_mut(|d| d.insert_temp(Id::unique("aurora_decky_live_high_contrast"), noise));
            }
            let mut left_sigmas = Vec::new();
            let mut right_sigmas = Vec::new();
            let mut left = ctx.run_ui(egui::RawInput { screen_rect: Some(full), ..Default::default() }, |ui| {
                focus.begin_drawer(ui,None,false, |_| false,true);
                let _ = draw_with_shortcut(&mut focus,&mut scroll,&mut selection,
                    MainMenuScope::default(),ui,drawer,scale,1.0,0.0,false,true,false,false,
                    &model,None,None,None,contrast);
                left_sigmas = super::super::modal_backdrop_gl::take_test_glass_sigmas(ui.ctx());
            });
            textures.finish(&mut left);
            let mut right = right_ctx.run_ui(egui::RawInput { screen_rect: Some(full), ..Default::default() }, |ui| {
                // The real root footer is inside this explicit full clip.
                let p = ui.painter().with_clip_rect(full);
                p.rect_filled(full,0.0,egui::Color32::BLUE);
                super::super::modal_backdrop_gl::paint_launcher_qam_backdrop(&p,bounds,
                    right_panel,scale,1.0,!contrast);
                right_sigmas = super::super::modal_backdrop_gl::take_test_glass_sigmas(ui.ctx());
            });
            right_textures.finish(&mut right);
            // These are admitted actual rendering callbacks, not the
            // shared constants or an unsubmitted synthetic blur marker.
            assert_eq!(left_sigmas, right_sigmas);
            assert_eq!(left_sigmas, if contrast { Vec::new() } else { vec![8.0 * scale; 2] });
            assert_eq!(callback_count(&left), if contrast {0} else {2});
            assert_eq!(callback_count(&right), if contrast {0} else {2});
            assert_eq!(count_dim(&left,bounds),1);
            assert_eq!(count_dim(&right,right_exposed),1);
            assert_eq!(count_dim(&left,footer),usize::from(!contrast));
            assert_eq!(count_dim(&right,footer),usize::from(!contrast));
        }
        // Preserve the actual opacity ramp without emitting a blur during
        // a high-contrast open or close. A zero extent emits no mask.
        for extent in [0.4_f32, 0.0, 0.65] {
            let mut left = ctx.run_ui(egui::RawInput { screen_rect: Some(full), ..Default::default() }, |ui| {
                focus.begin_drawer(ui,None,false, |_| false,true);
                let _ = draw_with_shortcut(&mut focus,&mut scroll,&mut selection,
                    MainMenuScope::default(),ui,drawer,scale,extent,0.0,false,true,false,false,
                    &model,None,None,None,true);
            });
            textures.finish(&mut left);
            assert_eq!(callback_count(&left),0);
            let alpha = egui::Color32::from_black_alpha((255.0 * 0.70 * extent).round() as u8);
            assert_eq!(left.shapes.iter().filter(|sh| matches!(&sh.shape,
                egui::Shape::Rect(r) if r.rect == bounds && r.fill == alpha)).count(),
                usize::from(extent > 0.0));
            assert_eq!(left.shapes.iter().filter(|sh| matches!(&sh.shape,
                egui::Shape::Rect(r) if r.rect == footer && r.fill == alpha)).count(),0);
        }
        // In-game left still uses its preexisting scrim and never samples the
        // game buffer, even during the high-contrast setting transition.
        for contrast in [false,true] {
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(full), ..Default::default() }, |ui| {
                focus.begin_drawer(ui,None,false, |_| false,true);
                let _ = draw_with_shortcut(&mut focus,&mut scroll,&mut selection,
                    MainMenuScope::default(),ui,drawer,scale,1.0,0.0,false,true,true,false,
                    &model,None,None,None,contrast);
            });
            textures.finish(&mut out);
            assert_eq!(callback_count(&out),0);
            assert_eq!(count_dim(&out,footer),0);
        }
    }


    #[test]
    fn m33a_actual_left_and_qam_same_pass_keep_one_glass_veil_per_pixel() {
        use eframe::egui_glow::CallbackFn;
        use egui::{Color32, RawInput, Shape};

        for (width, height) in [(1920.0, 1080.0), (1080.0, 1920.0)] {
            let full = Rect::from_min_size(Pos2::ZERO, vec2(width, height));
            let drawer = full.with_max_y(height - 59.0);
            for scale in [1.0_f32, 1.42, 1.5] {
                let body = compute_main_menu_bounds(drawer, scale, false);
                let footer =
                    super::super::modal_backdrop_paint::background_glass_footer_band(body, full);
                let left_exposed = body.with_min_x(compute_main_menu_width(drawer, scale));
                let panel_left = body.right() - 350.0 * scale;
                let right_exposed = body.with_max_x(panel_left);
                let remaining = body.with_min_x(panel_left);
                assert!(left_exposed.intersect(right_exposed).is_positive());
                assert!(remaining.is_positive() && footer.is_positive());

                for has_glow in [true, false] {
                    let ctx = egui::Context::default();
                    let mut textures = FrameTextures::default();
                    let _owner =
                        super::super::modal_backdrop_gl::PowerBackdrop::new(&ctx, has_glow);
                    let mut focus = Focus::default();
                    let mut scroll = Scroller::default();
                    let mut selection = MainMenuSelection::default();
                    let model = sample_idle_model(MainMenuRoute::Home);

                    // Same context over both switch directions and a later pass;
                    // only the current pass may supply previous veil evidence.
                    for left_first in [true, false, true] {
                        let mut sigmas = Vec::new();
                        let mut out = ctx.run_ui(
                            RawInput { screen_rect: Some(full), ..Default::default() },
                            |ui| {
                                let p = ui.painter().with_clip_rect(full);
                                p.rect_filled(full, 0.0, Color32::BLUE);
                                let qam = || {
                                    super::super::modal_backdrop_gl::paint_launcher_qam_backdrop(
                                        &p, body, panel_left, scale, 1.0, true,
                                    );
                                };
                                if !left_first {
                                    qam();
                                }
                                focus.begin_drawer(ui, None, false, |_| false, true);
                                let _ = draw(
                                    &mut focus, &mut scroll, &mut selection, MainMenuScope::default(),
                                    ui, drawer, scale, 1.0, 0.0, false, true, false, false, &model, None,
                                );
                                if left_first {
                                    qam();
                                }
                                sigmas = super::super::modal_backdrop_gl::take_test_glass_sigmas(ui.ctx());
                            },
                        );
                        textures.finish(&mut out);
                        assert_eq!(sigmas, if has_glow { vec![8.0 * scale; 2] } else { vec![] });

                        let mut callbacks = Vec::new();
                        use super::super::modal_backdrop_paint::veil_evidence;
                        let panel = body.with_max_x(left_exposed.left());
                        let panel_at = out.shapes.iter().position(|entry| matches!(&entry.shape,
                            Shape::Rect(r) if r.rect == panel && r.fill == SpPalette::GREYNEUTRAL_2))
                            .expect("the actual foreground drawer follows its veil");
                        let veils = veil_evidence::parts(&ctx, &out, |index, r, clip|
                            index < panel_at || r.fill == Color32::from_black_alpha(179)
                            || clip == right_exposed || clip == footer);
                        for (i, entry) in out.shapes.iter().enumerate() {
                            match &entry.shape {
                                Shape::Callback(mark) => {
                                    assert!(mark.callback.is::<CallbackFn>());
                                    assert_eq!(mark.rect, entry.clip_rect);
                                    callbacks.push((i, mark.rect));
                                }
                                _ => {}
                            }
                        }

                        let expected_veils = if left_first {
                            vec![(footer, footer), (body, body)]
                        } else {
                            // The second owner retains the body scissor.
                            // Only the previously uncovered right strip has ink.
                            vec![(right_exposed, right_exposed), (footer, footer), (remaining, body)]
                        };
                        assert_eq!(veils.iter().map(|&(_, r, clip, _)| (r, clip)).collect::<Vec<_>>(),
                            expected_veils, "{width}x{height} scale={scale} left_first={left_first}");
                        veil_evidence::assert_coverage(&veils, full, &[(body, 179), (footer, 179)]);
                        assert!(veils.iter().all(|part| part.0 < panel_at));
                        let expected_callbacks = if !has_glow {
                            vec![]
                        } else if left_first {
                            vec![left_exposed, footer]
                        } else {
                            vec![right_exposed, footer]
                        };
                        assert_eq!(callbacks.iter().map(|(_, rect)| *rect).collect::<Vec<_>>(), expected_callbacks);
                        let first_veil = veils.first().expect("the shared backdrop actually paints a veil").0;
                        assert!(callbacks.iter().all(|(i, _)| *i < first_veil));
                    }
                }
            }
        }
    }
    #[test]
    fn sh2_left_main_menu_uses_unified_darkblur_across_all_routes_matching_qam_glass() {
        assert_eq!(
            LAUNCHER_BACKDROP_BLUR_CSS_PX,
            super::super::modal_backdrop_paint::BACKGROUND_GLASS_BLUR_CSS_PX,
            "Left Main Menu and shared BackgroundGlass must use identical 8.0 CSS px blur token"
        );
        assert_eq!(
            super::super::main_menu_row_paint::LAUNCHER_BACKDROP_DIM,
            super::super::modal_backdrop_paint::QAM_BACKDROP_DIM,
            "Left Main Menu and QAM must share identical 0.70 darkblur dim factor"
        );

        let full = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0));
        let drawer = Rect::from_min_max(full.min, pos2(1920.0, 1021.0));
        let scale = 1.42;
        let body = compute_main_menu_bounds(drawer, scale, false);
        let expected_exposed = Rect::from_min_max(
            pos2(compute_main_menu_width(drawer, scale), body.top()),
            body.max,
        );
        let grid = IdleLauncherGrid::responsive(full, drawer, scale);

        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        let _backdrop = super::super::modal_backdrop_gl::PowerBackdrop::new(&ctx, true);
        for route in [
            MainMenuRoute::Home,
            MainMenuRoute::Library,
            MainMenuRoute::Store,
            MainMenuRoute::Friends,
            MainMenuRoute::Media,
            MainMenuRoute::Downloads,
            MainMenuRoute::Settings,
            MainMenuRoute::Other,
        ] {
            for use_idle_grid in [false, true] {
                let model = sample_idle_model(route);
                let mut focus = Focus::default();
                let mut scroll = Scroller::default();
                let mut selection = MainMenuSelection::default();
                let expected_bounds = if use_idle_grid {
                    grid.unwrap().bounds
                } else {
                    body
                };
                let expected_exp = Rect::from_min_max(
                    pos2(compute_main_menu_width(drawer, scale), expected_bounds.top()),
                    expected_bounds.max,
                );
                let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(full), ..Default::default() }, |ui| {
                    focus.begin_drawer(ui, None, false, |_| false, true);
                    let _ = draw(
                        &mut focus,
                        &mut scroll,
                        &mut selection,
                        MainMenuScope::default(),
                        ui,
                        drawer,
                        scale,
                        1.0,
                        0.0,
                        false,
                        true,
                        false,
                        false,
                        &model,
                        use_idle_grid.then(|| grid.unwrap()),
                    );
                });
                textures.finish(&mut out);
                let cb_idx = out
                    .shapes
                    .iter()
                    .position(|s| matches!(&s.shape, egui::Shape::Callback(cb) if cb.rect == expected_exp))
                    .unwrap_or_else(|| panic!("missing darkblur callback on route={route:?}, idle_grid={use_idle_grid}"));
                let dim_idx = out
                    .shapes
                    .iter()
                    .position(|s| matches!(&s.shape,
                        egui::Shape::Rect(r) if r.rect == expected_bounds && r.fill == egui::Color32::from_black_alpha(179)))
                    .unwrap_or_else(|| panic!("missing 0.70 black dim on route={route:?}, idle_grid={use_idle_grid}"));
                assert!(cb_idx < dim_idx, "blur must precede 0.70 dim on route={route:?}");

                // The shared footer keeps its measured height; its entire last 57
                // physical pixels must receive one disjoint glass layer, not a
                // second body dim or an opaque cutoff.
                let footer = Rect::from_min_max(
                    pos2(full.left(), expected_bounds.bottom()), full.max,
                );
                let foot57 = Rect::from_min_max(pos2(full.left(), full.bottom() - 57.0), full.max);
                assert!(footer.contains_rect(foot57));
                assert!(!footer.intersect(expected_bounds).is_positive());
                let footer_blurs: Vec<_> = out.shapes.iter().enumerate().filter_map(|(idx, shape)| {
                    matches!(&shape.shape, egui::Shape::Callback(cb) if cb.rect == footer)
                        .then_some((idx, shape.clip_rect))
                }).collect();
                let footer_dims: Vec<_> = out.shapes.iter().enumerate().filter_map(|(idx, shape)| {
                    match &shape.shape {
                        egui::Shape::Rect(r) if r.rect == footer => Some((idx, r.fill, shape.clip_rect)),
                        _ => None,
                    }
                }).collect();
                assert_eq!(footer_blurs.len(), 1);
                assert_eq!(footer_dims.len(), 1);
                let (blur_idx, blur_clip) = footer_blurs[0];
                let (footer_idx, fill, footer_clip) = footer_dims[0];
                assert_eq!(blur_clip, footer);
                assert_eq!(footer_clip, footer);
                assert_eq!(fill, egui::Color32::from_black_alpha(179));
                assert!(blur_idx < footer_idx);
                assert!(((1.0 - f32::from(fill.a()) / 255.0) - 0.30).abs() <= 1.0 / 255.0);
                if !use_idle_grid {
                    assert_eq!(expected_exp, expected_exposed);
                }
            }
        }
    }
}

#[cfg(test)]
mod w16_menu_window_fixture_tests{
    use super::*;
    #[test]
    fn w16_window_plan_requires_prior_visible_generation(){
        assert!(!window_plan_fresh(Some((9,5)),None,9));
        assert!(!window_plan_fresh(Some((9,5)),Some((9,5)),9));
        assert!(!window_plan_fresh(Some((9,5)),Some((8,4)),9));
        assert!(!window_plan_fresh(Some((9,5)),Some((6,5)),9));
        assert!(window_plan_fresh(Some((9,5)),Some((8,5)),9));
    }
    #[test]
    fn w16_menu_conflicting_pad_and_touch_never_select_later_target(){
        let mut selected=None;let mut ambiguous=false;
        record_menu_target(&mut selected,&mut ambiguous,MainMenuTarget::Power);
        record_menu_target(&mut selected,&mut ambiguous,MainMenuTarget::Settings);
        record_menu_target(&mut selected,&mut ambiguous,MainMenuTarget::Power);
        assert!(ambiguous&&selected.is_none());
    }
}
