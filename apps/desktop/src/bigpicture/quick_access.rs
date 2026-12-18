//! Quick Access's system controls, performance settings, and Steam activity.

use super::focus::{Dir, Focus, Hit, Place, Scroller};
use super::input::Press;
use super::menu::{
    DrawerRows, active_downloads, avatar, clipped_child, drawer_panel, drawer_position, friend_is_online, friend_unread,
    game_name, paint_vertical_scroll_fades, running_game, scroll_body,
};
use super::nav_sound::{self, Cue};
use super::steam_skin_panels::{self, SteamSkinPalette};
use super::steam_ui::primitives;
use super::color_pass::{
    ColorPreset, DISPLAY_TEMP_STEPS_K, DisplayColorEngine, VIBRANCY_MAX, VIBRANCY_MIN,
};
use super::system::display_ergonomics::{HDR_NIGHT_MODE_BYPASS_NOTICE, NightModeConfig};
use super::system::recording::{RecordingManager, RecordingState};
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
use super::system::panel_refresh::{self, OdinRefreshRate};
#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
use super::system::panel_refresh::PanelCalibrationStatus;
use super::{BigPicture, ChatTarget, Frame, Page, Tab, paint, settings};
use crate::builtin::settings::FpsCorner;
use client::Command;
use egui::{Align2, Color32, Id, Rangef, Rect, Sense, Stroke, Ui, pos2, vec2};
use extensions::Action;
use i18n::t;
use model::{AppId, DownloadStatus, PersonaState, SteamId};
use std::cmp::Reverse;
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::time::Duration;
use ui::{Theme, icons, widgets as w};

pub(crate) mod chord_bridge;
#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
mod color;
#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
mod host_controls;
#[cfg(target_os = "linux")]
mod decky;
pub(crate) mod framegen_status;
pub(crate) mod perf_profile;
mod perf_status;

const OPEN_SECS: f32 = 0.24;
const STOP_CONFIRM_SECS: f64 = 4.0;
const SECTIONS: &[Section] = &[
    Section::System,
    Section::Performance,
    Section::Notifications,
    Section::Friends,
    #[cfg(target_os = "linux")]
    Section::Decky,
];
const STATUSES: [PersonaState; 5] =
    [PersonaState::Online, PersonaState::Away, PersonaState::Busy, PersonaState::Invisible, PersonaState::Offline];

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum SteamRailTab {
    Notifications,
    Friends,
    Settings,
    Performance,
    Help,
    #[cfg(target_os = "linux")]
    Decky,
}

const STEAM_RAIL_TABS: &[SteamRailTab] = &[
    SteamRailTab::Notifications,
    SteamRailTab::Friends,
    SteamRailTab::Settings,
    SteamRailTab::Performance,
    SteamRailTab::Help,
    #[cfg(target_os = "linux")]
    SteamRailTab::Decky,
];

impl SteamRailTab {
    fn from_section(section: Section) -> Self {
        match section {
            Section::Notifications => Self::Notifications,
            Section::Friends => Self::Friends,
            Section::System => Self::Settings,
            Section::Performance => Self::Performance,
            #[cfg(target_os = "linux")]
            Section::Decky => Self::Decky,
        }
    }

    fn section(self) -> Option<Section> {
        match self {
            Self::Notifications => Some(Section::Notifications),
            Self::Friends => Some(Section::Friends),
            Self::Settings => Some(Section::System),
            Self::Performance => Some(Section::Performance),
            Self::Help => None,
            #[cfg(target_os = "linux")]
            Self::Decky => Some(Section::Decky),
        }
    }

    fn tab_id(self) -> Id {
        match self.section() {
            Some(sec) => qa_tab_id(sec),
            None => qa_help_tab_id(),
        }
    }

    fn icon(self) -> &'static str {
        match self {
            Self::Notifications => icons::BELL,
            Self::Friends => icons::USERS,
            Self::Settings => icons::GEAR,
            Self::Performance => icons::LIGHTNING,
            Self::Help => icons::QUESTION,
            #[cfg(target_os = "linux")]
            Self::Decky => icons::PLUGS,
        }
    }

    fn title(self) -> &'static str {
        match self {
            Self::Notifications => t!("Notifications"),
            Self::Friends => t!("Friends"),
            Self::Settings => t!("Settings"),
            Self::Performance => t!("Performance"),
            Self::Help => t!("Support"),
            #[cfg(target_os = "linux")]
            Self::Decky => t!("Decky"),
        }
    }
}

fn is_zh_cn() -> bool {
    i18n::language() == i18n::Lang::SimplifiedChinese
}

fn perf_profile_app(playing: Option<AppId>, page: &Page) -> Option<AppId> {
    playing.or_else(|| match *page {
        Page::Game(id) | Page::GameManage(id) => Some(id),
        _ => None,
    })
}

fn toggle_night_mode(cfg: &mut NightModeConfig) {
    cfg.enabled = !cfg.enabled;
}

pub(super) fn is_steam_skin(ctx: &egui::Context) -> bool {
    ctx.data(|d| {
        d.get_temp::<super::steam_skin_switch::ActiveSkin>(egui::Id::unique("aurora_active_skin"))
            == Some(super::steam_skin_switch::ActiveSkin::SteamGameMode)
    })
}

pub(super) fn play_sound(bp: &BigPicture, f: &Frame<'_>, cue: Cue) {
    nav_sound::play_with_policy(
        cue,
        nav_sound::PlaybackPolicy {
            ui_nav_sounds: f.app.prefs.ui_nav_sounds,
            do_not_disturb: f.app.prefs.do_not_disturb,
            system_muted: bp.sys_status.volume_muted,
            volume_percent: bp.sys_status.volume_percent,
        },
    );
}

fn hdr_env_active() -> bool {
    std::env::var_os("ENABLE_HDR_WSI").is_some_and(|v| v != "0" && !v.is_empty())
        || std::env::var_os("DXVK_HDR").is_some_and(|v| v != "0" && !v.is_empty())
}

#[derive(Default)]
struct FriendRowsCache {
    fingerprint: u64,
    initialized: bool,
    ids: Vec<SteamId>,
}

impl FriendRowsCache {
    fn sync(&mut self, state: &client::State) -> &[SteamId] {
        let mut hasher = DefaultHasher::new();
        let mut online_count = 0usize;
        for (&id, rel) in &state.friends {
            if *rel != model::Relationship::Friend {
                continue;
            }
            if let Some(p) = state.personas.get(&id)
                && friend_is_online(p)
            {
                online_count += 1;
                id.hash(&mut hasher);
                (p.state as u8).hash(&mut hasher);
                p.in_game().hash(&mut hasher);
                p.game_app_id.hash(&mut hasher);
                p.game_name.hash(&mut hasher);
                friend_unread(state, id).hash(&mut hasher);
            }
        }
        online_count.hash(&mut hasher);
        let fp = hasher.finish();
        if !self.initialized || self.fingerprint != fp {
            self.fingerprint = fp;
            self.initialized = true;
            self.ids.clear();
            for (&id, rel) in &state.friends {
                if *rel != model::Relationship::Friend {
                    continue;
                }
                if let Some(p) = state.personas.get(&id)
                    && friend_is_online(p)
                {
                    self.ids.push(id);
                }
            }
            self.ids.sort_by_key(|&id| {
                let in_game = state.personas.get(&id).is_some_and(|p| p.in_game());
                (Reverse(in_game), Reverse(friend_unread(state, id)), id)
            });
            self.ids.truncate(20);
        }
        &self.ids
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum Section {
    #[default]
    System,
    Performance,
    Notifications,
    Friends,
    #[cfg(target_os = "linux")]
    Decky,
}

impl Section {
    fn index(self) -> usize {
        match self {
            Self::System => 0,
            Self::Performance => 1,
            Self::Notifications => 2,
            Self::Friends => 3,
            #[cfg(target_os = "linux")]
            Self::Decky => 4,
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::System => t!("System"),
            Self::Performance => t!("Performance"),
            Self::Notifications => t!("Notifications"),
            Self::Friends => t!("Friends"),
            #[cfg(target_os = "linux")]
            Self::Decky => t!("Decky"),
        }
    }

    fn icon(self) -> &'static str {
        match self {
            Self::System => icons::GEAR,
            Self::Performance => icons::CHART_BAR,
            Self::Notifications => icons::BELL,
            Self::Friends => icons::USERS,
            #[cfg(target_os = "linux")]
            Self::Decky => icons::PUZZLE,
        }
    }
}

#[derive(Default)]
struct SectionState {
    focus: Focus,
    scroll: Scroller,
}

#[derive(Default)]
struct PendingInput {
    dir: Option<Dir>,
    press: bool,
    block_activate: bool,
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    cancelled_output: bool,
    stick: f32,
}

#[derive(Default)]
struct StopConfirmation(Option<(AppId, f64)>);

impl StopConfirmation {
    fn armed(&self, id: AppId, now: f64) -> bool {
        self.0.is_some_and(|(app, expires)| id == app && now < expires)
    }

    fn select(&mut self, id: AppId, now: f64) -> bool {
        if self.armed(id, now) {
            self.0 = None;
            true
        } else {
            self.0 = Some((id, now + STOP_CONFIRM_SECS));
            false
        }
    }
}

pub struct QuickAccess {
    pub section: Section,
    tabs: &'static [Section],
    sections: [SectionState; SECTIONS.len()],
    help_state: SectionState,
    help_active: bool,
    steam_mode: bool,
    pending_sound: Option<Cue>,
    friend_cache: FriendRowsCache,
    night_mode: NightModeConfig,
    display_color: DisplayColorEngine,
    #[cfg(target_os = "linux")]
    decky: decky::Panel,
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    color: color::Panel,
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    panel_rate: PanelRate,
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    panel_calibration: PanelCalibration,
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    selected_refresh: OdinRefreshRate,
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    controls: host_controls::Panel,
    perf_profile: perf_profile::Panel,
    perf_status: perf_status::Panel,
    recording_notice: Option<String>,
    opened: f64,
    closing: Option<f64>,
    pending: PendingInput,
    // Block the return frame, including pointer clicks on the underlying list.
    protect_decky: bool,
    stop: StopConfirmation,
    last_wake_epoch: u64,
}

fn current_wake_epoch() -> u64 {
    #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
    {
        crate::odin_resume::recovery::global_wake_epoch()
    }
    #[cfg(not(any(test, all(target_os = "linux", target_arch = "aarch64"))))]
    {
        0
    }
}

impl QuickAccess {
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    pub(super) fn check_decky_detail(&mut self, detail: Option<u32>) {
        if self.decky.detail_changed(detail) {
            self.revoke_decky();
        }
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    pub(super) fn revoke_decky(&mut self) -> bool {
        // Session changes reach both drawers here, even outside the plugin page.
        self.color.invalidate();
        self.perf_profile.invalidate();
        self.perf_status.invalidate();
        if self.section != Section::Decky || !self.decky.revoke_view(&mut self.sections[Section::Decky.index()]) {
            return false;
        }
        self.protect_decky = true;
        true
    }

    pub fn new(now: f64, section: Section) -> Self {
        #[cfg(target_os = "linux")]
        let tabs = if decky::dedicated_session() { SECTIONS } else { &SECTIONS[..Section::Decky.index()] };
        #[cfg(not(target_os = "linux"))]
        let tabs = SECTIONS;
        Self {
            section: if tabs.contains(&section) { section } else { Section::System },
            tabs,
            sections: Default::default(),
            help_state: SectionState::default(),
            help_active: false,
            steam_mode: false,
            pending_sound: None,
            friend_cache: FriendRowsCache::default(),
            night_mode: NightModeConfig::default(),
            display_color: DisplayColorEngine::default(),
            #[cfg(target_os = "linux")]
            decky: decky::Panel::default(),
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            color: color::Panel::default(),
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            panel_rate: None,
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            panel_calibration: None,
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            selected_refresh: panel_refresh::PanelRefreshStore::global()
                .lock()
                .map(|s| s.current_target_rate())
                .unwrap_or(panel_refresh::ODIN3_LAUNCHER_BASELINE_RATE),
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            controls: host_controls::Panel::default(),
            perf_profile: perf_profile::Panel::default(),
            perf_status: perf_status::Panel::default(),
            recording_notice: None,
            opened: now,
            closing: None,
            pending: PendingInput::default(),
            protect_decky: false,
            stop: StopConfirmation::default(),
            last_wake_epoch: current_wake_epoch(),
        }
    }

    fn position(&self, now: f64, instant: bool) -> Option<(f32, bool)> {
        drawer_position(now, self.opened, self.closing, OPEN_SECS, instant)
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    pub(super) fn system_focus(&mut self, focused: bool) {
        self.controls.focus(focused);
        if !focused {
            self.perf_status.leave();
            self.pending = PendingInput { block_activate: true, ..Default::default() };
            self.stop.0 = None;
        }
    }

    pub fn close(&mut self, now: f64) {
        #[cfg(target_os = "linux")]
        self.decky.pause_or_cancel();
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        self.controls.cancel();
        self.perf_status.leave();
        if self.closing.is_none() {
            self.pending_sound = Some(Cue::Back);
        }
        self.closing.get_or_insert(now);
        self.pending = PendingInput::default();
        self.stop.0 = None;
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    pub(super) fn preview_panel(&mut self) -> bool {
        if self.section != Section::Performance || self.closing.is_some() || self.pending.press || self.pending.dir.is_some() {
            return false;
        }
        let focus = &mut self.sections[self.section.index()].focus;
        focus.current = Some(qa_id("plane-check"));
        focus.by_pointer = false;
        self.pending.press = true;
        true
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    pub(super) fn color_label(&self) -> &'static str {
        self.color.label()
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    pub(super) fn open_demo_plugin(&mut self) -> bool {
        self.section == Section::Decky && self.closing.is_none() && self.decky.open_demo_plugin(&mut self.sections[self.section.index()])
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    pub(super) fn preview_plugin(&mut self) -> bool {
        self.section==Section::Decky && self.closing.is_none() && self.decky.preview()
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    pub(super) fn decky_label(&self) -> &'static str {
        self.decky.sample_label().unwrap_or("decky")
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    pub(super) fn guard_decky(
        &mut self,
        focused: bool,
        target: super::Playback,
        detail: Option<u32>,
        state: &client::State,
    ) -> bool {
        let detached = self.decky.detach_if_stale(focused, target, detail, state);
        if !focused || detached {
            self.protect_decky = true;
            self.stop.0 = None;
        }
        if detached {
            self.pending = PendingInput::default();
            let page = &mut self.sections[self.section.index()];
            *page = SectionState::default();
            page.focus.current = Some(qa_id("decky-refresh"));
        }
        detached
    }

    fn steam_rail_tabs(&self) -> &'static [SteamRailTab] {
        #[cfg(target_os = "linux")]
        {
            if self.tabs.contains(&Section::Decky) {
                STEAM_RAIL_TABS
            } else {
                &STEAM_RAIL_TABS[..STEAM_RAIL_TABS.len() - 1]
            }
        }
        #[cfg(not(target_os = "linux"))]
        {
            STEAM_RAIL_TABS
        }
    }

    fn active_steam_tab(&self) -> SteamRailTab {
        if self.help_active {
            SteamRailTab::Help
        } else {
            SteamRailTab::from_section(self.section)
        }
    }

    fn active_focus(&self) -> &Focus {
        if self.help_active {
            &self.help_state.focus
        } else {
            &self.sections[self.section.index()].focus
        }
    }

    fn active_focus_mut(&mut self) -> &mut Focus {
        if self.help_active {
            &mut self.help_state.focus
        } else {
            &mut self.sections[self.section.index()].focus
        }
    }

    fn leave_current_section(&mut self) {
        #[cfg(target_os = "linux")]
        if !self.help_active && self.section == Section::Decky {
            if self.decky.has_always_render_host() {
                self.decky.pause_or_cancel();
            } else {
                // Leave every nested page on a section switch. B still goes back one level.
                while self.decky.back(&mut self.sections[self.section.index()]) {}
                self.decky.cancel();
            }
        }
        if !self.help_active && self.section == Section::Performance {
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            self.color.clear_check();
            self.perf_status.leave();
        }
    }

    pub(super) fn select(&mut self, section: Section) {
        if self.section != section || self.help_active {
            self.leave_current_section();
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            if section == Section::System { self.controls.enter(); } else { self.controls.cancel(); }
            self.help_active = false;
            self.section = section;
            self.protect_decky = false;
            self.pending = PendingInput::default();
            self.stop.0 = None;
            self.pending_sound = Some(Cue::TabSwitch);
        }
    }

    fn select_steam_tab(&mut self, tab: SteamRailTab) {
        if self.active_steam_tab() == tab {
            return;
        }
        if let Some(section) = tab.section() {
            self.select(section);
        } else {
            self.leave_current_section();
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            self.controls.cancel();
            self.help_active = true;
            self.protect_decky = false;
            self.pending = PendingInput::default();
            self.stop.0 = None;
            self.pending_sound = Some(Cue::TabSwitch);
        }
    }

    fn step_section(&mut self, delta: i32, wrap: bool) {
        if self.steam_mode {
            let previous = self.active_steam_tab();
            let current = self.active_focus().current;
            let rail = self.steam_rail_tabs();
            let pos = rail.iter().position(|&t| t == previous).unwrap_or(0) as i32;
            let count = rail.len() as i32;
            let next = if wrap { (pos + delta).rem_euclid(count) } else { (pos + delta).clamp(0, count - 1) };
            let target = rail[next as usize];
            self.select_steam_tab(target);
            self.block_navigation_activation();
            if target != previous && current.is_some_and(is_qa_tab) {
                let focus = self.active_focus_mut();
                focus.current = Some(target.tab_id());
                focus.by_pointer = false;
            }
            return;
        }
        let previous = self.section;
        let current = self.sections[previous.index()].focus.current;
        let pos = self.tabs.iter().position(|&t| t == previous).unwrap_or(0) as i32;
        let index = pos + delta;
        let count = self.tabs.len() as i32;
        let next = if wrap { index.rem_euclid(count) } else { index.clamp(0, count - 1) };
        self.select(self.tabs[next as usize]);
        self.block_navigation_activation();
        if self.section != previous && current.is_some_and(is_qa_tab) {
            let focus = &mut self.sections[self.section.index()].focus;
            focus.current = Some(qa_tab_id(self.section));
            focus.by_pointer = false;
        }
    }

    // The layer may call input once per key before the next paint. An A
    // accompanying navigation must not reach a row that was not yet shown.
    fn block_navigation_activation(&mut self) {
        self.pending.press = false;
        self.pending.block_activate = true;
        self.stop.0 = None;
    }

    pub fn input(&mut self, presses: &[(Press, bool)], now: f64) {
        if self.closing.is_some() {
            return;
        }
        if self.protect_decky {
            for (p, _) in presses {
                match p {
                    Press::QuickAccess => {
                        self.close(now);
                        return;
                    }
                    #[cfg(target_os = "linux")]
                    Press::B if self.section == Section::Decky && self.decky.back(&mut self.sections[self.section.index()]) => {
                        self.pending = PendingInput { block_activate: true, ..Default::default() };
                        self.stop.0 = None;
                        self.protect_decky = true;
                        return;
                    }
                    Press::B => {
                        self.close(now);
                        return;
                    }
                    _ => {}
                }
            }
            return;
        }
        for (p, _) in presses {
            #[cfg(target_os="linux")]
            if self.section==Section::Decky && self.decky.input(*p){
                self.pending=PendingInput::default();
                continue;
            }
            match p {
                Press::Move(d @ (Dir::Left | Dir::Right))
                    if !self.steam_mode && self.active_focus().current.is_some_and(is_qa_tab) =>
                {
                    self.step_section(if *d == Dir::Left { -1 } else { 1 }, false);
                }
                Press::Move(d @ (Dir::Up | Dir::Down))
                    if self.steam_mode && self.active_focus().current.is_some_and(is_qa_tab) =>
                {
                    self.step_section(if *d == Dir::Up { -1 } else { 1 }, false);
                }
                #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                Press::Move(d) if !self.help_active && self.section == Section::System => {
                    // Vertical navigation must settle before a following
                    // horizontal step or confirm can modify a device.
                    self.block_navigation_activation();
                    if !matches!(self.pending.dir, Some(Dir::Up | Dir::Down)) {
                        self.pending.dir = Some(*d);
                    }
                }
                #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                Press::B if !self.help_active && self.section == Section::System && self.controls.cancel() => {
                    // The layer dispatches each key separately before one draw.
                    // A repeat after Back must not recreate the cancelled preview.
                    self.pending = PendingInput { cancelled_output: true, block_activate: true, ..Default::default() };
                    return;
                }
                Press::Move(d) => {
                    self.block_navigation_activation();
                    self.pending.dir = Some(*d);
                }
                Press::A => self.pending.press = !self.pending.block_activate,
                Press::Scroll(delta) => self.pending.stick += f32::from(*delta),
                Press::Lb => self.step_section(-1, true),
                Press::Rb => self.step_section(1, true),
                #[cfg(target_os = "linux")]
                Press::B if !self.help_active && self.section == Section::Decky && self.decky.back(&mut self.sections[self.section.index()]) => {
                    // The game drawer dispatches each button independently.
                    self.pending = PendingInput { block_activate: true, ..Default::default() };
                    self.stop.0 = None;
                    self.protect_decky = true;
                    return;
                }
                Press::B | Press::QuickAccess => {
                    self.close(now);
                    return;
                }
                _ => {}
            }
        }
    }
}

fn qa_id(key: &str) -> Id {
    Id::unique(("bp-qa", key))
}

fn qa_tab_id(tab: Section) -> Id {
    Id::unique(("bp-qa-tab", tab.index()))
}

fn qa_help_tab_id() -> Id {
    Id::unique(("bp-qa-tab", "help"))
}

fn is_qa_tab(id: Id) -> bool {
    id == qa_help_tab_id() || SECTIONS.iter().any(|&tab| qa_tab_id(tab) == id)
}

fn steam_drawer_theme(base: &Theme, palette: &SteamSkinPalette) -> Theme {
    let mut t = super::steam_skin_switch::steam_frame_theme(base);
    t.bg = palette.qam_panel_bg;
    t.chrome = palette.qam_panel_bg;
    t.raised = palette.value_pill_bg;
    t.surface = palette.value_pill_bg;
    t.surface_hover = palette.focus_fill;
    t.border = palette.divider_hairline;
    t.accent = palette.accent_blue;
    t.accent_2 = palette.accent_blue;
    t.text = palette.text_primary;
    t.text_dim = palette.text_secondary;
    t.text_faint = palette.text_section;
    t.on_accent = Color32::WHITE;
    t
}

/// Resolve horizontal D-pad routing for Quick Access:
/// - In `AuroraDefault`: preserves legacy slider/choice stepping (`(None, ±1, None)`).
/// - In `SteamGameMode`:
///   - On a right-rail tab (`is_qa_tab`): `Dir::Left` navigates back to the content pane; `Dir::Right` stays on rail.
///   - On a steppable control (slider / stepped choice): `Dir::Left`/`Dir::Right` steps the value (`(None, ±1, None)`).
///   - On any non-steppable row (button, toggle, header, close): `Dir::Right` moves directly to `active_steam_tab_id`.
fn resolve_qam_horizontal_nav(
    steam_skin: bool,
    dir: Option<Dir>,
    prev_focus: Option<Id>,
    prev_is_steppable: bool,
    active_steam_tab_id: Id,
) -> (Option<Dir>, i32, Option<Id>) {
    if !steam_skin {
        return match dir {
            Some(Dir::Left) => (None, -1, None),
            Some(Dir::Right) => (None, 1, None),
            other => (other, 0, None),
        };
    }
    if prev_focus.is_some_and(is_qa_tab) {
        return match dir {
            Some(Dir::Left) => (Some(Dir::Left), 0, None),
            Some(Dir::Right) => (None, 0, None),
            other => (other, 0, None),
        };
    }
    if prev_is_steppable {
        return match dir {
            Some(Dir::Left) => (None, -1, None),
            Some(Dir::Right) => (None, 1, None),
            other => (other, 0, None),
        };
    }
    match dir {
        Some(Dir::Right) => (None, 0, Some(active_steam_tab_id)),
        other => (other, 0, None),
    }
}

fn qam_drawer_skip(
    id: Id,
    decky_subpage: bool,
    steam_skin: bool,
    prev_focus: Option<Id>,
    available_tab: Id,
) -> bool {
    if decky_subpage {
        is_qa_tab(id) || id == qa_id("close")
    } else if steam_skin {
        if prev_focus.is_some_and(is_qa_tab) {
            !is_qa_tab(id)
        } else {
            is_qa_tab(id)
        }
    } else {
        is_qa_tab(id) && id != available_tab
    }
}

fn initial_focus_candidates(section: Section, help_active: bool, playing: Option<AppId>) -> Vec<Id> {
    let mut ids = Vec::with_capacity(7);
    if let Some(id) = playing {
        ids.push(Id::unique(("bp-qa-view", id)));
    }
    if help_active {
        ids.push(qa_id("help-chord-0"));
        return ids;
    }
    match section {
        Section::System => {
            ids.push(qa_id("volume"));
            ids.push(qa_id("brightness"));
            ids.push(qa_id("night-mode"));
            ids.push(qa_id("system-battery"));
            ids.push(qa_id("fullscreen"));
            ids.push(qa_id("leave"));
        }
        Section::Performance => {
            ids.push(qa_id("perf-profile-scope"));
            ids.push(qa_id("overlay-enabled"));
            ids.push(qa_id("display-color-preset"));
        }
        Section::Notifications => {
            ids.push(qa_id("mark-all"));
            ids.push(qa_id("notification-toasts"));
        }
        Section::Friends => {
            ids.push(qa_id("friends-page"));
        }
        #[cfg(target_os = "linux")]
        Section::Decky => {
            ids.push(qa_id("decky-refresh"));
        }
    }
    ids
}

pub fn show(bp: &mut BigPicture, ui: &mut Ui, f: &mut Frame, screen: Rect) {
    let Some(mut drawer) = bp.quick_access.take() else {
        return;
    };
    let (base_theme, s, now) = (f.t.clone(), f.s, f.now);
    let steam_skin = is_steam_skin(ui.ctx());
    drawer.steam_mode = steam_skin;
    if !steam_skin && drawer.help_active {
        drawer.help_active = false;
    }
    if let Some(cue) = drawer.pending_sound.take() {
        play_sound(bp, f, cue);
    }
    if let Some(cfg) = ui.ctx().data(|d| d.get_temp::<NightModeConfig>(Id::unique("aurora_night_mode_config"))) {
        drawer.night_mode = cfg;
    }
    if let Some(eng) = ui.ctx().data(|d| d.get_temp::<DisplayColorEngine>(Id::unique("aurora_display_color_engine"))) {
        drawer.display_color = eng;
    }
    let Some((e, animating)) = drawer.position(now, f.app.prefs.bigpicture_instant_menus) else {
        if bp.surface != super::PictureSurface::Drawer {
            ui.ctx().request_repaint();
        }
        return;
    };
    if animating {
        ui.ctx().request_repaint();
    }
    let palette = SteamSkinPalette::steam_deck_dark();
    let theme = if steam_skin { steam_drawer_theme(&base_theme, &palette) } else { base_theme };
    let width = if steam_skin {
        (steam_skin_panels::QAM_TOTAL_WIDTH * s).min(screen.width() * 0.90)
    } else {
        (660.0 * s).min(screen.width() * 0.90)
    };
    if bp.surface == super::PictureSurface::Drawer
        && super::menu::retracted(drawer.closing.is_some(), e, width, ui.ctx().pixels_per_point())
    {
        return;
    }
    let reserve_ingame_footer_clearance = steam_skin && bp.surface == super::PictureSurface::Drawer;
    let (panel, outside, content_pane, rail_rect) = if steam_skin {
        let panel = Rect::from_min_size(pos2(screen.right() - width * e, screen.top()), vec2(width, screen.height()));
        let outside_rect = Rect::from_min_max(screen.min, pos2(panel.left(), screen.bottom()));
        let rail_w = (steam_skin_panels::QAM_RAIL_WIDTH * s)
            .max(paint::MIN_HIT_TARGET_PX)
            .min(width);
        let rail_bg = Rect::from_min_max(pos2(panel.right() - rail_w, panel.top()), panel.max);
        let rail = qam_rail_slots_rect(panel, s, reserve_ingame_footer_clearance);
        let pane = Rect::from_min_max(panel.min, pos2(rail_bg.left(), panel.bottom()));
        let p = ui.painter().with_clip_rect(screen);
        p.rect_filled(screen, 0.0, Color32::from_rgba_unmultiplied(6, 10, 14, (184.0 * e) as u8));
        paint::shadow(&p, panel, 0.0, s, e, Color32::from_black_alpha(200));
        p.rect_filled(pane, 0.0, palette.qam_panel_bg);
        p.rect_filled(rail_bg, 0.0, palette.qam_rail_bg);
        p.line_segment(
            [pos2(rail_bg.left(), panel.top()), pos2(rail_bg.left(), rail.bottom())],
            Stroke::new(1.0 * s, palette.qam_rail_divider),
        );
        let visible = panel.intersect(screen);
        if visible.is_positive() {
            ui.interact(visible, Id::unique(("bp-qa", "panel")), Sense::click());
        }
        let clicked = ui.interact(outside_rect, Id::unique(("bp-qa", "outside")), Sense::click()).clicked();
        (panel, clicked, pane, Some(rail))
    } else {
        let (panel, clicked) = drawer_panel(ui, &theme, screen, width, s, e, "bp-qa");
        (panel, clicked, panel, None)
    };
    #[cfg(target_os="linux")]
    let editing = !drawer.help_active && drawer.decky.editing();
    #[cfg(not(target_os="linux"))]
    let editing = false;
    // A game layer's RawInput is synthetic. Use its actual seat focus
    // as well. A seat without a keyboard still accepts controller input.
    let focused = !bp.chat_input_blocked && super::handoff::focused(ui.ctx());
    if !focused {
        drawer.perf_status.leave();
        drawer.pending = PendingInput::default();
        drawer.stop.0 = None;
    }
    if focused && outside && !drawer.protect_decky && !editing && drawer.closing.is_none() {
        drawer.close(now);
        if let Some(cue) = drawer.pending_sound.take() {
            play_sound(bp, f, cue);
        }
        ui.ctx().request_repaint();
    }
    let active = focused && !std::mem::take(&mut drawer.protect_decky) && !editing && drawer.closing.is_none();
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    let active = if !drawer.help_active && drawer.section == Section::System {
        if !bp.in_game() { drawer.system_focus(focused); }
        active && !drawer.pending.cancelled_output && drawer.controls.ready(ui.ctx())
    } else { active };
    let pad = if steam_skin {
        (steam_skin_panels::QAM_CONTENT_PAD_X * s).min(content_pane.width() * 0.12)
    } else {
        (32.0 * s).min(width * 0.1)
    };
    let span = Rangef::new(content_pane.left() + pad, content_pane.right() - pad);
    let tabs = if steam_skin {
        Rect::from_min_size(content_pane.min, vec2(content_pane.width(), steam_skin_panels::QAM_HEADER_HEIGHT * s))
    } else {
        Rect::from_min_size(pos2(span.min, panel.top() + 68.0 * s), vec2(span.span(), 66.0 * s))
    };
    let active_rail_tabs = drawer.steam_rail_tabs();
    let active_steam_tab = drawer.active_steam_tab();
    let help_active = drawer.help_active;
    let active_section = drawer.section;
    let section = if help_active {
        &mut drawer.help_state
    } else {
        &mut drawer.sections[active_section.index()]
    };
    let input = std::mem::take(&mut drawer.pending);
    #[cfg(target_os = "linux")]
    let decky_subpage = !help_active && active_section == Section::Decky && drawer.decky.in_subpage();
    #[cfg(not(target_os = "linux"))]
    let decky_subpage = false;
    #[cfg(target_os = "linux")]
    if decky_subpage
        && section.focus.current.is_none_or(|id| is_qa_tab(id) || id == qa_id("close"))
        && let Some(target) = drawer.decky.subpage_default_focus()
    {
        section.focus.current = Some(target);
        section.focus.by_pointer = false;
    }
    let prev_focus = section.focus.current;
    let prev_is_steppable = prev_focus.is_some_and(|id| section.focus.was_steppable(id));
    let available_tab = prev_focus
        .filter(|id| is_qa_tab(*id))
        .unwrap_or_else(|| if steam_skin { active_steam_tab.tab_id() } else { qa_tab_id(active_section) });
    let (nav, horizontal, direct_rail_target) = resolve_qam_horizontal_nav(
        steam_skin && !decky_subpage,
        input.dir.filter(|_| active),
        prev_focus,
        prev_is_steppable,
        active_steam_tab.tab_id(),
    );
    let step = Step {
        item: prev_focus.filter(|_| section.focus.current_place() == Some(Place::Page)),
        delta: horizontal,
    };
    section.focus.begin_drawer(
        ui,
        nav,
        active && input.press,
        |id| qam_drawer_skip(id, decky_subpage, steam_skin, prev_focus, available_tab),
        false,
    );
    if let Some(target) = direct_rail_target {
        section.focus.current = Some(target);
        section.focus.by_pointer = false;
        section.focus.moved = true;
    } else if steam_skin
        && !decky_subpage
        && nav == Some(Dir::Left)
        && prev_focus.is_some_and(is_qa_tab)
        && section.focus.current.is_some_and(is_qa_tab)
    {
        // Empty tab fallback: move focus into the content header's Close button
        // so D-pad Left from any right-rail tab never traps the user on the rail
        // (including when compact chip-strip wrap lands on an adjacent rail icon).
        section.focus.current = Some(qa_id("close"));
        section.focus.by_pointer = false;
        section.focus.moved = true;
    }
    let mut header_ui = clipped_child(ui, panel, panel.intersect(screen));
    let pad_mode = bp.effective_pad_mode(f.app.prefs.bigpicture_hints);
    let (header_close, tab_clicked, steam_tab_clicked) = if let Some(rail) = rail_rect {
        let (closed, rail_click) = draw_steam_header_and_rail(
            active_rail_tabs,
            active_steam_tab,
            &mut section.focus,
            &mut header_ui,
            f,
            content_pane,
            tabs,
            rail,
            active,
            &palette,
        );
        (closed, None, rail_click)
    } else {
        let (closed, top_click) = draw_header(
            drawer.tabs,
            active_section,
            &mut section.focus,
            &mut header_ui,
            f,
            panel,
            tabs,
            active,
            pad_mode,
        );
        (closed, top_click, None)
    };
    let active = active && !header_close && tab_clicked.is_none() && steam_tab_clicked.is_none();

    let playing = f.app.state.playing;
    #[cfg(target_os = "linux")]
    super::system::panel_refresh::reconcile_active_game_refresh_background(playing);
    let wake_epoch = current_wake_epoch();
    if wake_epoch != drawer.last_wake_epoch {
        drawer.last_wake_epoch = wake_epoch;
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        {
            drawer.color.reset_for_wake(wake_epoch);
            if let Ok(store) = panel_refresh::PanelRefreshStore::global().lock() {
                drawer.selected_refresh = store.effective_rate(playing);
            }
        }
        drawer.perf_profile.invalidate();
    }
    let download = if playing.is_none() {
        active_downloads(&f.app.state).min_by_key(|d| (d.paused, d.app_id)).cloned()
    } else {
        None
    };
    if drawer.stop.0.is_some_and(|(id, _)| playing != Some(id) || !drawer.stop.armed(id, now)) {
        drawer.stop.0 = None;
    }

    let banner_top = qam_banner_top(tabs.bottom(), content_pane.bottom(), s, steam_skin);
    let banner_height = if playing.is_some() {
        208.0 * s
    } else {
        download.as_ref().map_or(0.0, |d| if d.verifying() { 82.0 * s } else { 146.0 * s })
    };
    let pinned = banner_height > 0.0 && content_pane.bottom() - banner_top - banner_height >= 140.0 * s;
    let footer = qam_footer_height(content_pane.bottom() - banner_top, s, reserve_ingame_footer_clearance);
    let body_top = banner_top + if pinned { banner_height } else { 0.0 };
    let viewport = Rect::from_min_max(pos2(content_pane.left(), body_top), pos2(content_pane.right(), content_pane.bottom() - footer));
    let body_clip = viewport.intersect(screen);
    let body_ui = clipped_child(ui, viewport, body_clip);
    let mut close = header_close;
    if pinned {
        let bounds = Rect::from_min_max(pos2(content_pane.left(), banner_top), pos2(content_pane.right(), body_top));
        let clip = bounds.intersect(screen);
        let banner_ui = clipped_child(ui, bounds, clip);
        let mut rows = DrawerRows {
            ui: &banner_ui,
            theme: &theme,
            focus: &mut section.focus,
            clip,
            span,
            y: banner_top + 4.0 * s,
            s,
            active,
            place: Place::Bar,
            open_style: true,
        };
        close |= live_banner(&mut rows, bp, f, &mut drawer.stop, playing, download.as_ref());
    }
    let top = viewport.top() - section.scroll.pos;
    let mut rows = DrawerRows {
        ui: &body_ui,
        theme: &theme,
        focus: &mut section.focus,
        clip: body_clip,
        span,
        y: top + 6.0 * s,
        s,
        active: active && !close,
        place: Place::Page,
        open_style: true,
    };
    if !pinned {
        close |= live_banner(&mut rows, bp, f, &mut drawer.stop, playing, download.as_ref());
        rows.active &= !close;
    }
    #[cfg(target_os = "linux")]
    let mut decky_nav = None;
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    let color_visible = {
        let active = !close && drawer.closing.is_none() && !f.app.exiting && decky::dedicated_session();
        if !active {
            drawer.color.invalidate();
        }
        active && !help_active && active_section == Section::Performance
    };
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    if !color_visible {
        drawer.panel_rate = None;
    }
    close |= if help_active {
        help_rows(&mut rows, steam_skin, &palette, bp.active_glyph_family(true))
    } else {
        match active_section {
            Section::System => {
                #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                drawer.controls.show(&mut rows, bp, f, step);
                system_rows(
                    &mut rows,
                    bp,
                    f,
                    step,
                    steam_skin,
                    &palette,
                    &mut drawer.night_mode,
                    &mut drawer.recording_notice,
                )
            }
            Section::Performance => {
                #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                if color_visible {
                    drawer.color.enter(f.app.demo);
                    drawer.color.before(&mut rows, f);
                }
                if !f.app.demo {
                    let live = perf_status::LiveContext {
                        #[cfg(target_os = "linux")]
                        decky: drawer.decky.plugin_counts(),
                        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                        sway_summary: if color_visible { drawer.color.summary() } else { None },
                        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                        color_report: if color_visible { drawer.color.report() } else { None },
                        _marker: std::marker::PhantomData,
                    };
                    drawer.perf_status.show(&mut rows, bp, f, live);
                }
                #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                if color_visible && !f.app.demo {
                    panel_rate_row(
                        &mut rows,
                        step,
                        &mut drawer.panel_rate,
                        &mut drawer.panel_calibration,
                        &mut drawer.selected_refresh,
                        f,
                    );
                }
                let perf_app = perf_profile_app(playing, &bp.page());
                drawer.perf_profile.show(&mut rows, f, perf_app, step);
                performance_rows(&mut rows, bp, f, step, steam_skin, &palette, &mut drawer.display_color)
            }
            Section::Notifications => notification_rows(&mut rows, bp, f, steam_skin, &palette),
            Section::Friends => friend_rows(&mut rows, bp, f, &mut drawer.friend_cache),
            #[cfg(target_os = "linux")]
            Section::Decky => {
                let detail = match bp.page() {
                    Page::Game(id) | Page::GameManage(id) => Some(id),
                    _ => None,
                };
                // A second event drain can run between poll() and rendering.
                #[cfg(target_arch = "aarch64")]
                let ready = {
                    if bp.decky_pending.poll {
                        rows.ui.ctx().request_repaint();
                    }
                    !bp.decky_pending.poll && !bp.decky_pending.apps && !bp.decky_pending.game
                };
                #[cfg(not(target_arch = "aarch64"))]
                let ready = true;
                let lock_screen_active = bp.pin_modal_open() || bp.is_lock_screen_active();
                drawer.decky.set_lock_screen_active(lock_screen_active);
                decky_nav = drawer.decky.show(&mut rows, f, bp.playback, detail, ready);
                false
            }
        }
    };
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    if !close && color_visible {
        drawer.color.show(&mut rows, f);
    }
    if !close && !help_active && active_section == Section::Performance && f.app.demo {
        let live = perf_status::LiveContext {
            #[cfg(target_os = "linux")]
            decky: drawer.decky.plugin_counts(),
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            sway_summary: if color_visible { drawer.color.summary() } else { None },
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            color_report: if color_visible { drawer.color.report() } else { None },
            _marker: std::marker::PhantomData,
        };
        drawer.perf_status.show(&mut rows, bp, f, live);
    }
    if close || drawer.closing.is_some() || help_active || active_section != Section::Performance {
        drawer.perf_status.leave();
    }
    let height = rows.y - top + 16.0 * s;
    if steam_skin {
        paint_vertical_scroll_fades(
            body_ui.painter(),
            viewport,
            section.scroll.pos,
            height,
            16.0 * s,
            palette.qam_panel_bg,
        );
    }
    #[cfg(target_os = "linux")]
    let fallback_focus = if decky_subpage {
        drawer.decky.subpage_default_focus()
    } else {
        None
    };
    #[cfg(not(target_os = "linux"))]
    let fallback_focus: Option<Id> = None;
    let initial_assigned = if let Some(target) = fallback_focus {
        section.focus.end(&[target], target)
    } else {
        let candidates = initial_focus_candidates(active_section, help_active, playing);
        let fallback_tab = if steam_skin { active_steam_tab.tab_id() } else { qa_tab_id(active_section) };
        section.focus.end(&candidates, fallback_tab)
    };
    if initial_assigned {
        ui.ctx().request_repaint();
    } else if prev_focus.is_some() && section.focus.current != prev_focus && input.dir.is_some() {
        play_sound(bp, f, Cue::FocusMove);
    }
    if !steam_skin
        && let Some((rect, Place::Page)) = section.focus.focused()
    {
        section.focus.ring_around_clipped(rect, 12.0 * s, body_clip);
    }
    scroll_body(
        &body_ui,
        &section.focus,
        &mut section.scroll,
        viewport,
        height,
        input.stick * 44.0 * s,
        active && !close,
    );
    // In Steam Game Mode, rows render white-fill/dark-ink focus directly; suppress Aurora's accent ring.
    if !steam_skin {
        section.focus.paint_ring(ui, &theme, s, 12.0 * s, body_clip);
    }
    #[cfg(target_os = "linux")]
    if let Some(nav) = decky_nav {
        drawer.decky.navigate(nav, section);
        ui.ctx().request_repaint();
    }
    if !bp.active {
        return;
    }
    if close {
        drawer.close(now);
        if let Some(cue) = drawer.pending_sound.take() {
            play_sound(bp, f, cue);
        }
        ui.ctx().request_repaint();
    } else if let Some(tab) = steam_tab_clicked {
        drawer.select_steam_tab(tab);
        if let Some(cue) = drawer.pending_sound.take() {
            play_sound(bp, f, cue);
        }
        let focus = drawer.active_focus_mut();
        focus.current = Some(tab.tab_id());
        focus.by_pointer = false;
        ui.ctx().request_repaint();
    } else if let Some(tab) = tab_clicked {
        drawer.select(tab);
        if let Some(cue) = drawer.pending_sound.take() {
            play_sound(bp, f, cue);
        }
        let focus = &mut drawer.sections[tab.index()].focus;
        focus.current = Some(qa_tab_id(tab));
        focus.by_pointer = false;
        ui.ctx().request_repaint();
    }
    #[cfg(target_os="linux")]
    if drawer.closing.is_none(){drawer.decky.keyboard(ui,screen,s,&theme,now);}
    bp.quick_access = Some(drawer);
}

fn draw_header(
    sections: &[Section], section: Section, focus: &mut Focus, ui: &mut Ui, f: &Frame<'_>, panel: Rect, tabs: Rect, active: bool, pad_mode: bool,
) -> (bool, Option<Section>) {
    let s = f.s;
    let p = ui.painter().with_clip_rect(panel);
    paint::line(
        &p,
        pos2(tabs.left(), panel.top() + 20.0 * s),
        Align2::LEFT_TOP,
        t!("Quick Access"),
        w::font_bold(30.0 * s),
        f.t.text,
        (tabs.width() - 64.0 * s).max(0.0),
    );
    let close = Rect::from_center_size(pos2(tabs.right() - 23.0 * s, panel.top() + 36.0 * s), vec2(46.0 * s, 46.0 * s));
    p.circle_filled(close.center(), 22.0 * s, egui::Color32::from_white_alpha(12));
    p.text(close.center(), Align2::CENTER_CENTER, icons::X, w::font(21.0 * s), f.t.text_dim);
    let clip = if active { ui.clip_rect() } else { Rect::NOTHING };
    let close_hit = focus.item(ui, qa_id("close"), close, clip, Place::Bar);
    if let Some(response) = close_hit.response {
        response.on_hover_text(t!("Close"));
    }
    if close_hit.focused {
        focus.ring_around_clipped(close, 23.0 * s, ui.clip_rect());
    }

    let notifications = f.app.state.notifications.as_ref().map_or(0, |n| n.unread);
    let friend_messages = f
        .app
        .state
        .unread
        .iter()
        .filter(|(id, _)| f.app.state.friends.get(id) == Some(&model::Relationship::Friend))
        .map(|(_, n)| n)
        .sum::<usize>();
    let badge_scale = (s * 0.8).min(tabs.width() / 220.0);
    let (left, right) = if pad_mode { ("LB", "RB") } else { ("Q", "E") };
    let left_badge = paint::glyph(&p, &f.t, tabs.left_center(), left, false, badge_scale, 0.0);
    let right_width = paint::glyph_width(&p, right, false, badge_scale);
    let right_badge = paint::glyph(&p, &f.t, tabs.right_center() - vec2(right_width, 0.0), right, false, badge_scale, 0.0);
    let gap = (8.0 * s).min(tabs.width() * 0.025);
    let start = left_badge.right() + gap;
    let stride = (right_badge.left() - gap - start).max(0.0) / sections.len() as f32;
    let mut clicked = None;
    for &tab in sections {
        let rect = Rect::from_min_size(
            pos2(start + tab.index() as f32 * stride, tabs.top()),
            vec2((stride - gap * 0.5).max(0.0), tabs.height()),
        );
        let hit = focus.item(ui, qa_tab_id(tab), rect, clip, Place::Bar);
        if hit.focused {
            focus.ring_around_clipped(rect, 12.0 * s, ui.clip_rect());
        }
        if let Some(response) = hit.response {
            response.on_hover_text(tab.label());
        }
        if hit.activated && tab != section {
            clicked = Some(tab);
        }
        let selected = tab == section;
        let fill = if selected {
            w::mix(f.t.raised, f.t.accent.gamma_multiply(0.24), 0.35)
        } else {
            egui::Color32::from_white_alpha(7)
        };
        let color = if selected { f.t.accent } else { f.t.text_dim };
        let text_color = if selected { f.t.text } else { f.t.text_dim };
        p.rect_filled(rect, paint::radius(12.0 * s), fill);
        p.text(
            pos2(rect.center().x, rect.top() + 20.0 * s),
            Align2::CENTER_CENTER,
            tab.icon(),
            w::font(24.0 * s),
            color,
        );
        paint::line(
            &p,
            pos2(rect.center().x, rect.bottom() - 15.0 * s),
            Align2::CENTER_CENTER,
            tab.label(),
            w::font_semibold(15.5 * s),
            text_color,
            rect.width() - 10.0 * s,
        );
        if selected {
            let underline = Rect::from_center_size(
                pos2(rect.center().x, rect.bottom() - 2.5 * s),
                vec2(rect.width() * 0.48, 3.5 * s),
            );
            p.rect_filled(underline, paint::radius(2.0 * s), color);
        }
        let unread = match tab {
            Section::Notifications => notifications as usize,
            Section::Friends => friend_messages,
            _ => 0,
        };
        if unread > 0 {
            count_badge(&p, &f.t, rect.right_top() + vec2(-5.0 * s, 4.0 * s), Align2::RIGHT_TOP, unread, s * 0.92);
        }
    }
    p.hline(
        tabs.x_range(),
        tabs.bottom() + 12.0 * s,
        egui::Stroke::new(1.0, egui::Color32::from_white_alpha(18)),
    );
    (close_hit.activated, clicked)
}

#[allow(clippy::too_many_arguments)]
fn draw_steam_header_and_rail(
    rail_tabs: &[SteamRailTab],
    active_tab: SteamRailTab,
    focus: &mut Focus,
    ui: &mut Ui,
    f: &Frame<'_>,
    content_pane: Rect,
    header_rect: Rect,
    rail_rect: Rect,
    active: bool,
    palette: &SteamSkinPalette,
) -> (bool, Option<SteamRailTab>) {
    let s = f.s;
    let p = ui.painter().with_clip_rect(content_pane.union(rail_rect));
    let clip = if active { ui.clip_rect() } else { Rect::NOTHING };
    let pad_x = (steam_skin_panels::QAM_CONTENT_PAD_X * s).min(content_pane.width() * 0.12);

    // >= 44px Close button in the top-right corner of the content pane.
    let close_size = (46.0 * s).max(paint::MIN_HIT_TARGET_PX);
    let close = Rect::from_center_size(
        pos2(header_rect.right() - pad_x * 0.5 - close_size * 0.5, header_rect.center().y),
        vec2(close_size, close_size),
    );
    let close_hit = focus.item(ui, qa_id("close"), close, clip, Place::Bar);
    if let Some(response) = close_hit.response {
        response.on_hover_text(t!("Close"));
    }
    if close_hit.focused {
        p.rect_filled(close, paint::radius(4.0 * s), palette.focus_fill);
    }
    p.text(
        close.center(),
        Align2::CENTER_CENTER,
        icons::X,
        w::font(19.0 * s),
        if close_hit.focused { palette.focus_text } else { palette.text_secondary },
    );

    paint::line(
        &p,
        pos2(header_rect.left() + pad_x, header_rect.center().y),
        Align2::LEFT_CENTER,
        active_tab.title(),
        w::font_bold(20.0 * s),
        palette.text_primary,
        (close.left() - (header_rect.left() + pad_x) - 8.0 * s).max(1.0),
    );
    p.line_segment(
        [
            pos2(header_rect.left() + pad_x, header_rect.bottom()),
            pos2(header_rect.right() - pad_x, header_rect.bottom()),
        ],
        Stroke::new(1.0 * s, palette.divider_hairline),
    );

    let notifications = f.app.state.notifications.as_ref().map_or(0, |n| n.unread) as usize;
    let friend_messages = f
        .app
        .state
        .unread
        .iter()
        .filter(|(id, _)| f.app.state.friends.get(id) == Some(&model::Relationship::Friend))
        .map(|(_, n)| n)
        .sum::<usize>();

    let slots = steam_skin_panels::compute_qam_live_rail_slots(rail_rect, rail_tabs.len(), s);
    let mut clicked = None;
    for (&tab, slot) in rail_tabs.iter().zip(slots.iter()) {
        let hit_rect = Rect::from_center_size(
            slot.rect.center(),
            vec2(
                slot.rect.width().max(paint::MIN_HIT_TARGET_PX),
                slot.rect.height().max(paint::MIN_HIT_TARGET_PX),
            ),
        )
        .intersect(rail_rect);
        let hit = focus.item(ui, tab.tab_id(), hit_rect, clip, Place::Bar);
        if let Some(response) = hit.response {
            response.on_hover_text(tab.title());
        }
        if hit.activated && tab != active_tab {
            clicked = Some(tab);
        }
        steam_skin_panels::paint_qam_rail_slot(
            &p,
            slot,
            tab.icon(),
            tab == active_tab,
            hit.focused,
            s,
            palette,
        );
        let unread = match tab {
            SteamRailTab::Notifications => notifications,
            SteamRailTab::Friends => friend_messages,
            _ => 0,
        };
        if unread > 0 {
            let label = if unread > 99 { "99+".to_owned() } else { unread.to_string() };
            paint::badge(
                &p,
                slot.rect.right_top() + vec2(-5.0 * s, 6.0 * s),
                Align2::RIGHT_TOP,
                &label,
                s * 0.78,
                palette.accent_blue,
                Color32::WHITE,
            );
        }
    }
    (close_hit.activated, clicked)
}

fn live_banner(
    rows: &mut DrawerRows<'_>,
    bp: &mut BigPicture,
    f: &mut Frame<'_>,
    stop: &mut StopConfirmation,
    playing: Option<AppId>,
    download: Option<&DownloadStatus>,
) -> bool {
    if let Some(id) = playing {
        running_game(rows, &f.app.state, id);
        let view = qa_button(rows, Id::unique(("bp-qa-view", id)), icons::PLAY, t!("View game"), "", false);
        let armed = stop.armed(id, f.now);
        let label = if armed { t!("Select again to stop") } else { t!("Stop game") };
        let pressed = qa_button(rows, Id::unique(("bp-qa-stop", id)), icons::STOP, label, "", true);
        if view {
            bp.open(Page::Game(id), f.now);
            return true;
        }
        if pressed {
            if stop.select(id, f.now) {
                f.app.client.send(Command::StopGame { app_id: id });
            }
            rows.ui.ctx().request_repaint();
        }
        if let Some((_, expires)) = stop.0 {
            rows.ui.ctx().request_repaint_after(Duration::from_secs_f64((expires - f.now).max(0.0)));
        }
    } else if let Some(d) = download {
        let s = rows.s;
        let steam_skin = is_steam_skin(rows.ui.ctx());
        let palette = SteamSkinPalette::steam_deck_dark();
        let rect = rows.next_rect(62.0);
        let p = rows.ui.painter();
        let (card_bg, card_r, title_fg, pct_fg) = if steam_skin {
            (palette.value_pill_bg, paint::radius(4.0 * s), palette.text_primary, palette.text_secondary)
        } else {
            (f.t.raised, paint::radius(10.0 * s), f.t.text, f.t.text_dim)
        };
        p.rect_filled(rect, card_r, card_bg);
        let name = game_name(&f.app.state, d.app_id);
        let percent = format!("{:.0}%", d.fraction() * 100.0);
        paint::line(
            p,
            rect.min + vec2(16.0 * s, 11.0 * s),
            Align2::LEFT_TOP,
            &name,
            w::font_semibold(21.0 * s),
            title_fg,
            rect.width() - 98.0 * s,
        );
        p.text(
            rect.right_top() + vec2(-16.0 * s, 12.0 * s),
            Align2::RIGHT_TOP,
            percent,
            w::font_medium(18.0 * s),
            pct_fg,
        );
        let track = Rect::from_min_size(
            rect.left_bottom() + vec2(16.0 * s, -20.0 * s),
            vec2((rect.width() - 32.0 * s).max(0.0), 7.0 * s),
        );
        if steam_skin {
            let r = paint::radius(track.height() * 0.5);
            p.rect_filled(track, r, palette.track_off);
            let fill_w = track.width() * d.fraction().clamp(0.0, 1.0);
            if fill_w > 0.5 {
                let fill = Rect::from_min_size(track.min, vec2(fill_w, track.height()));
                p.rect_filled(fill, r, palette.accent_blue);
            }
        } else {
            paint::bar(rows.ui, &f.t, track, d.fraction(), false);
        }
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        let controls = crate::builtin::downloads::held_ui::active_controls(d, f.app.state.held.worker());
        #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
        let controls = true;
        if controls && !d.verifying() {
            let app_id = d.app_id;
            let (icon, label, command) = if d.paused {
                (icons::PLAY, t!("Resume"), Command::ResumeDownload { app_id })
            } else {
                (icons::STOP, t!("Pause"), Command::PauseDownload { app_id })
            };
            if qa_button(rows, Id::unique(("bp-qa-download", app_id)), icon, label, "", false) {
                f.app.client.send(command);
            }
        }
    }
    false
}

#[derive(Clone, Copy)]
struct Step {
    item: Option<Id>,
    delta: i32,
}

impl Step {
    fn for_item(self, id: Id, activated: bool) -> i32 {
        if self.item == Some(id) && self.delta != 0 {
            self.delta
        } else if activated {
            2 // A and clicks advance with wrap on enum choices.
        } else {
            0
        }
    }
}

fn stepped<T: Copy + PartialEq>(choices: &[T], value: T, delta: i32) -> T {
    let index = choices.iter().position(|x| *x == value).unwrap_or(0);
    choices[settings::step_index(choices.len(), index, delta, delta > 1)]
}

pub(super) fn qa_caption(rows: &mut DrawerRows<'_>, title: &str) {
    if is_steam_skin(rows.ui.ctx()) {
        let palette = SteamSkinPalette::steam_deck_dark();
        let rect = rows.next_rect(26.0);
        steam_skin_panels::paint_qam_section_header(rows.ui.painter(), rect, title, rows.s, &palette);
    } else {
        rows.caption(title);
    }
}

pub(super) fn qa_tile(rows: &mut DrawerRows<'_>, id: Id, rect: Rect) -> (Hit, bool) {
    if id == qa_id("system-output") {
        rows.focus.mark_steppable(id);
    }
    if is_steam_skin(rows.ui.ctx()) {
        let palette = SteamSkinPalette::steam_deck_dark();
        let clip = if rows.active { rows.clip } else { Rect::NOTHING };
        let hit = rows.focus.item(rows.ui, id, rect, clip, rows.place);
        let bg = if hit.focused { palette.focus_fill } else { palette.value_pill_bg };
        rows.ui.painter().rect_filled(rect, paint::radius(4.0 * rows.s), bg);
        (hit, true)
    } else {
        (rows.tile(id, rect), false)
    }
}

pub(super) fn qa_button(
    rows: &mut DrawerRows<'_>,
    id: Id,
    icon: &str,
    label: &str,
    value: &str,
    danger: bool,
) -> bool {
    if !is_steam_skin(rows.ui.ctx()) {
        return rows.button(id, icon, label, value, danger);
    }
    let palette = SteamSkinPalette::steam_deck_dark();
    let rect = rows.next_rect(48.0);
    let clip = if rows.active { rows.clip } else { Rect::NOTHING };
    let hit = rows.focus.item(rows.ui, id, rect, clip, rows.place);
    steam_skin_panels::paint_qam_action_row(
        rows.ui.painter(),
        rect,
        icon,
        label,
        value,
        hit.focused,
        danger,
        rows.s,
        &palette,
    );
    hit.activated
}

fn qa_choice(
    rows: &mut DrawerRows<'_>,
    step: Step,
    item: Id,
    icon: &str,
    label: &str,
    value: &str,
) -> i32 {
    rows.focus.mark_steppable(item);
    let formatted = format!("{}  {value}  {}", icons::CARET_LEFT, icons::CARET_RIGHT);
    let (rect, activated) = if is_steam_skin(rows.ui.ctx()) {
        let palette = SteamSkinPalette::steam_deck_dark();
        let rect = rows.next_rect(48.0);
        let clip = if rows.active { rows.clip } else { Rect::NOTHING };
        let hit = rows.focus.item(rows.ui, item, rect, clip, rows.place);
        steam_skin_panels::paint_qam_action_row(
            rows.ui.painter(),
            rect,
            icon,
            label,
            &formatted,
            hit.focused,
            false,
            rows.s,
            &palette,
        );
        (rect, hit.activated)
    } else {
        let rect = rows.next_rect(56.0);
        let hit = rows.tile(item, rect);
        rows.button_text(rect, icon, label, &formatted, rows.theme.text);
        (rect, hit.activated)
    };
    if rows.active && rect.intersect(rows.clip).is_positive() {
        step.for_item(item, activated)
    } else {
        0
    }
}

fn qa_toggle(
    rows: &mut DrawerRows<'_>,
    step: Step,
    item: Id,
    icon: &str,
    label: &str,
    on: bool,
) -> Option<bool> {
    let (rect, activated) = if is_steam_skin(rows.ui.ctx()) {
        let palette = SteamSkinPalette::steam_deck_dark();
        let rect = rows.next_rect(48.0);
        let clip = if rows.active { rows.clip } else { Rect::NOTHING };
        let hit = rows.focus.item(rows.ui, item, rect, clip, rows.place);
        paint_steam_sp_toggle_row(rows.ui.painter(), rect, label, on, hit.focused, rows.s, &palette);
        (rect, hit.activated)
    } else {
        let rect = rows.next_rect(56.0);
        let hit = rows.tile(item, rect);
        rows.button_text(rect, icon, label, toggle_value(on), rows.theme.text);
        (rect, hit.activated)
    };
    if !(rows.active && rect.intersect(rows.clip).is_positive()) {
        return None;
    }
    let delta = step.for_item(item, activated);
    let next = match delta {
        0 => return None,
        d if d > 1 => !on,
        d if d < 0 => false,
        _ => true,
    };
    (next != on).then_some(next)
}

#[allow(clippy::too_many_arguments)]
fn qa_notch_slider(
    rows: &mut DrawerRows<'_>,
    step: Step,
    key: &str,
    icon: &str,
    label: &str,
    value_text: &str,
    notch_count: usize,
    selected_notch: usize,
) -> Option<usize> {
    let count = notch_count.max(2);
    let selected = selected_notch.min(count - 1);
    let s = rows.s;
    let steam_skin = is_steam_skin(rows.ui.ctx());
    let rect = rows.next_rect(if steam_skin { 64.0 } else { 80.0 });
    let item = qa_id(key);
    rows.focus.mark_steppable(item);
    let (hit, bar) = if steam_skin {
        let clip = if rows.active { rows.clip } else { Rect::NOTHING };
        let hit = rows.focus.item(rows.ui, item, rect, clip, rows.place);
        let palette = SteamSkinPalette::steam_deck_dark();
        let frac = selected as f32 / (count - 1) as f32;
        let bar = paint_steam_sp_slider_row(
            rows.ui.painter(),
            rect,
            label,
            value_text,
            frac,
            hit.focused,
            s,
            &palette,
        );
        (hit, bar)
    } else {
        let hit = rows.tile(item, rect);
        let p = rows.ui.painter();
        let pad = 18.0 * s;
        p.text(rect.min + vec2(pad, 24.0 * s), Align2::LEFT_CENTER, icon, w::font(22.0 * s), rows.theme.accent);
        paint::line(
            p,
            rect.min + vec2(pad + 34.0 * s, 24.0 * s),
            Align2::LEFT_CENTER,
            label,
            w::font_semibold(20.5 * s),
            rows.theme.text,
            rect.width() - 120.0 * s,
        );
        p.text(
            rect.right_top() + vec2(-pad, 24.0 * s),
            Align2::RIGHT_CENTER,
            value_text,
            w::font_semibold(19.0 * s),
            rows.theme.text_dim,
        );
        let bar = Rect::from_min_size(
            rect.left_bottom() + vec2(pad, -24.0 * s),
            vec2((rect.width() - pad * 2.0).max(1.0), 9.0 * s),
        );
        let frac = selected as f32 / (count - 1) as f32;
        paint::level_bar(p, rows.theme, bar, frac, true);
        (hit, bar)
    };
    let visible = rect.intersect(rows.clip);
    if !(rows.active && visible.is_positive()) {
        return None;
    }
    let pointer_dragging = rows.ui.rect_contains_pointer(visible) && rows.ui.input(|i| i.pointer.primary_down());
    let pointer = hit
        .response
        .as_ref()
        .filter(|r| r.clicked() || pointer_dragging)
        .and_then(|r| r.interact_pointer_pos())
        .or_else(|| pointer_dragging.then(|| rows.ui.input(|i| i.pointer.interact_pos())).flatten());
    if let Some(pointer) = pointer
        && rect.contains(pointer)
    {
        let frac = ((pointer.x - bar.left()) / bar.width().max(1.0)).clamp(0.0, 1.0);
        let next = (frac * (count - 1) as f32).round() as usize;
        rows.focus.current = Some(item);
        rows.focus.by_pointer = true;
        return (next != selected).then_some(next.min(count - 1));
    }
    let delta = step.for_item(item, hit.activated);
    if delta == 0 {
        return None;
    }
    let next = if delta > 1 {
        (selected + 1) % count
    } else {
        (selected as i32 + delta.signum()).clamp(0, (count - 1) as i32) as usize
    };
    (next != selected).then_some(next)
}

fn toggle_value(on: bool) -> &'static str {
    if on { t!("On") } else { t!("Off") }
}

fn toggle_row(
    rows: &mut DrawerRows<'_>,
    steam_skin: bool,
    palette: &SteamSkinPalette,
    id: Id,
    icon: &str,
    label: &str,
    on: bool,
) -> bool {
    if !steam_skin {
        return rows.button(id, icon, label, toggle_value(on), false);
    }
    let rect = rows.next_rect(48.0);
    let clip = if rows.active { rows.clip } else { Rect::NOTHING };
    let hit = rows.focus.item(rows.ui, id, rect, clip, rows.place);
    paint_steam_sp_toggle_row(rows.ui.painter(), rect, label, on, hit.focused, rows.s, palette);
    hit.activated
}

fn paint_steam_sp_toggle_row(
    p: &egui::Painter,
    rect: Rect,
    label: &str,
    on: bool,
    focused: bool,
    s: f32,
    palette: &SteamSkinPalette,
) {
    let bg = if focused { palette.focus_fill } else { palette.value_pill_bg };
    let fg = if focused { palette.focus_text } else { palette.text_primary };
    p.rect_filled(rect, paint::radius(4.0 * s), bg);
    let pad = 12.0 * s;
    let inner = Rect::from_min_max(pos2(rect.left() + pad, rect.top()), pos2(rect.right() - pad, rect.bottom()));
    let pill = primitives::toggle_track_rect(inner, s);
    let label_max_w = (pill.left() - inner.left() - 10.0 * s).max(20.0);
    paint::line(
        p,
        pos2(inner.left(), rect.center().y),
        Align2::LEFT_CENTER,
        label,
        w::font_semibold(16.0 * s),
        fg,
        label_max_w,
    );
    primitives::sp_toggle(p, pill, on, focused, if on { 1.0 } else { 0.0 }, s);
}

#[allow(clippy::too_many_arguments)]
fn paint_steam_sp_slider_row(
    p: &egui::Painter,
    rect: Rect,
    label: &str,
    value_text: &str,
    fraction: f32,
    focused: bool,
    s: f32,
    palette: &SteamSkinPalette,
) -> Rect {
    let bg = if focused { palette.focus_fill } else { palette.value_pill_bg };
    let fg = if focused { palette.focus_text } else { palette.text_primary };
    let val_fg = if focused { palette.focus_subtext } else { palette.text_secondary };
    p.rect_filled(rect, paint::radius(4.0 * s), bg);
    let pad = 12.0 * s;
    let header_y = rect.top() + 20.0 * s;
    paint::line(
        p,
        pos2(rect.left() + pad, header_y),
        Align2::LEFT_CENTER,
        label,
        w::font_semibold(16.0 * s),
        fg,
        (rect.width() - pad * 2.0 - 72.0 * s).max(24.0),
    );
    p.text(
        pos2(rect.right() - pad, header_y),
        Align2::RIGHT_CENTER,
        value_text,
        w::font_medium(15.0 * s),
        val_fg,
    );
    let track_h = (6.0 * s).max(4.0);
    let bar = Rect::from_min_size(
        pos2(rect.left() + pad, rect.bottom() - 18.0 * s - track_h * 0.5),
        vec2((rect.width() - pad * 2.0).max(1.0), track_h),
    );
    primitives::paint_sp_slider_track(p, bar, fraction.clamp(0.0, 1.0), None, focused, focused, s);
    bar
}

fn qam_rail_slots_rect(panel: Rect, s: f32, reserve_ingame_footer_clearance: bool) -> Rect {
    let rail_w = (steam_skin_panels::QAM_RAIL_WIDTH * s)
        .max(paint::MIN_HIT_TARGET_PX)
        .min(panel.width());
    let header_h = steam_skin_panels::QAM_HEADER_HEIGHT * s;
    let footer_h = if reserve_ingame_footer_clearance {
        qam_footer_height((panel.height() - header_h).max(0.0), s, true)
    } else {
        0.0
    };
    Rect::from_min_max(
        pos2(panel.right() - rail_w, panel.top()),
        pos2(panel.right(), (panel.bottom() - footer_h).max(panel.top())),
    )
}

fn qam_footer_height(avail_h: f32, s: f32, reserve_ingame_footer_clearance: bool) -> f32 {
    if reserve_ingame_footer_clearance {
        (steam_skin_panels::QAM_FOOTER_HEIGHT * s)
            .max(40.0)
            .min((avail_h * 0.25).max(0.0))
    } else {
        (16.0 * s).min((avail_h * 0.1).max(0.0))
    }
}

fn section_caption(rows: &mut DrawerRows<'_>, steam_skin: bool, palette: &SteamSkinPalette, title: &str) {
    if !steam_skin {
        rows.caption(title);
    } else {
        let rect = rows.next_rect(26.0);
        steam_skin_panels::paint_qam_section_header(rows.ui.painter(), rect, title, rows.s, palette);
    }
}

#[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
fn legacy_device_rows(rows: &mut DrawerRows<'_>, bp: &mut BigPicture, f: &Frame<'_>, step: Step) {
    let sys = &bp.sys_status;
    let has_device = sys.can_set_volume || sys.volume_percent.is_some() || sys.brightness_percent.is_some() || sys.battery_percent.is_some();
    if has_device {
        rows.caption(t!("System"));
    }
    if sys.can_set_volume || sys.volume_percent.is_some() {
        let icon = if sys.volume_muted { icons::SPEAKER_X } else { icons::SPEAKER_HIGH };
        if let Some(pct) = level(rows, step, "volume", icon, t!("Volume"), sys.volume_percent, 0, sys.can_set_volume) {
            play_sound(bp, f, Cue::FocusMove);
            bp.system.set_volume(pct, Some(rows.ui.ctx().clone()));
            rows.ui.ctx().request_repaint();
        }
        let (icon, label) =
            if sys.volume_muted { (icons::SPEAKER_X, t!("Unmute")) } else { (icons::SPEAKER_HIGH, t!("Mute")) };
        if sys.can_set_volume && rows.button(qa_id("mute"), icon, label, "", false) {
            play_sound(bp, f, Cue::Confirm);
            bp.system.toggle_mute(Some(rows.ui.ctx().clone()));
            rows.ui.ctx().request_repaint();
        }
    }
    if let Some(brightness) = sys.brightness_percent
        && let Some(pct) =
            level(rows, step, "brightness", icons::SPARKLE, t!("Brightness"), Some(brightness), 5, sys.can_set_brightness)
    {
        play_sound(bp, f, Cue::FocusMove);
        bp.system.set_brightness(pct, Some(rows.ui.ctx().clone()));
        rows.ui.ctx().request_repaint();
    }
    if let Some(battery) = sys.battery_percent {
        let text = if sys.battery_charging {
            t!("Battery {n}% · Charging", n = battery)
        } else {
            t!("Battery {n}%", n = battery)
        };
        rows.note(&text);
    }
    if has_device {
        rows.separator();
    }
}

fn render_do_not_disturb(
    rows: &mut DrawerRows<'_>,
    palette: &SteamSkinPalette,
    shared: &crate::builtin::settings::SharedFlags,
) -> bool {
    if is_steam_skin(rows.ui.ctx()) {
        return super::steam_ui::qam::render_do_not_disturb(rows, shared);
    }

    // Preserve the AuroraDefault renderer, control ID and shared preference.
    let flags = *shared.lock().unwrap_or_else(|e| e.into_inner());
    if toggle_row(
        rows,
        false,
        palette,
        qa_id("quick-dnd"),
        icons::BELL,
        t!("Do Not Disturb"),
        flags.do_not_disturb,
    ) {
        shared.lock().unwrap_or_else(|e| e.into_inner()).do_not_disturb = !flags.do_not_disturb;
        return true;
    }
    false
}

#[allow(clippy::too_many_arguments)]
fn system_rows(
    rows: &mut DrawerRows<'_>,
    bp: &mut BigPicture,
    f: &mut Frame<'_>,
    step: Step,
    steam_skin: bool,
    palette: &SteamSkinPalette,
    night_mode: &mut NightModeConfig,
    recording_notice: &mut Option<String>,
) -> bool {
    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
    legacy_device_rows(rows, bp, f, step);
    let shared = f.app.shared_flags();
    if render_do_not_disturb(rows, palette, &shared) {
        play_sound(bp, f, Cue::Confirm);
        f.app.refresh_popups();
        rows.ui.ctx().request_repaint();
    }
    if qa_button(
        rows,
        qa_id("reorder-controllers"),
        icons::CONTROLLER,
        t!("Reorder controllers"),
        icons::CARET_RIGHT,
        false,
    ) {
        play_sound(bp, f, Cue::Confirm);
        bp.open_settings_at(settings::CONTROLLER, f.now);
        return true;
    }
    rows.separator();
    section_caption(rows, steam_skin, palette, t!("Game Recording"));
    let now_unix_secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let (rec_state, elapsed) = {
        let mut mgr = RecordingManager::global()
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if let Some(reason) = mgr.reconcile_early_exit() {
            *recording_notice = Some(reason.to_owned());
        }
        (mgr.state(), mgr.elapsed_secs(now_unix_secs))
    };
    match rec_state {
        RecordingState::Unavailable { reason } => {
            *recording_notice = None;
            rows.note(reason);
        }
        RecordingState::Saving => {
            rows.note(if is_zh_cn() {
                "正在保存录像片段…"
            } else {
                "Saving recording clip…"
            });
            rows.ui.ctx().request_repaint_after(Duration::from_millis(200));
        }
        RecordingState::Recording { .. } => {
            rows.ui.ctx().request_repaint_after(Duration::from_secs(1));
            let badge = format!("{} · {}:{:02}", t!("Recording active"), elapsed / 60, elapsed % 60);
            if qa_button(rows, qa_id("recording-toggle"), icons::STOP, t!("Stop recording"), &badge, true) {
                play_sound(bp, f, Cue::Confirm);
                let res = RecordingManager::global()
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .stop_and_save();
                match res {
                    Ok(_) => *recording_notice = None,
                    Err(err) => *recording_notice = Some(err.to_owned()),
                }
                rows.ui.ctx().request_repaint();
            }
            if qa_button(rows, qa_id("recording-save-30s"), icons::DOWNLOAD, t!("Save 30s clip"), "", false) {
                play_sound(bp, f, Cue::Confirm);
                let res = RecordingManager::global()
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .save_recent_clip(30, f.app.state.playing);
                match res {
                    Ok(_) => *recording_notice = None,
                    Err(err) => *recording_notice = Some(err.to_owned()),
                }
                rows.ui.ctx().request_repaint();
            }
        }
        RecordingState::Idle => {
            if qa_button(rows, qa_id("recording-toggle"), icons::PLAY, t!("Start recording"), "", false) {
                play_sound(bp, f, Cue::Confirm);
                let res = RecordingManager::global()
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .start_manual(f.app.state.playing, now_unix_secs);
                match res {
                    Ok(()) => *recording_notice = None,
                    Err(err) => *recording_notice = Some(err.to_owned()),
                }
                rows.ui.ctx().request_repaint();
            }
            if qa_button(rows, qa_id("recording-save-30s"), icons::DOWNLOAD, t!("Save 30s clip"), "", false) {
                play_sound(bp, f, Cue::Confirm);
                let res = RecordingManager::global()
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .save_recent_clip(30, f.app.state.playing);
                match res {
                    Ok(_) => *recording_notice = None,
                    Err(err) => *recording_notice = Some(err.to_owned()),
                }
                rows.ui.ctx().request_repaint();
            }
        }
    }
    if let Some(notice) = recording_notice.as_deref() {
        rows.note(notice);
    }
    rows.separator();
    section_caption(rows, steam_skin, palette, t!("Display"));
    let hdr_active = hdr_env_active();
    let minute_of_day = super::system::parse_hm_to_minute_of_day(&bp.sys_status.clock)
        .unwrap_or_else(super::system::local_minute_of_day);
    let nm_eval = night_mode.evaluate(minute_of_day, hdr_active);
    if toggle_row(
        rows,
        steam_skin,
        palette,
        qa_id("night-mode"),
        icons::EYE,
        t!("Night mode"),
        night_mode.enabled,
    ) {
        toggle_night_mode(night_mode);
        let cfg = *night_mode;
        rows.ui.ctx().data_mut(|d| d.insert_temp(Id::unique("aurora_night_mode_config"), cfg));
        let color_settings = rows
            .ui
            .ctx()
            .data(|d| d.get_temp::<DisplayColorEngine>(Id::unique("aurora_display_color_engine")))
            .map(|e| e.settings)
            .unwrap_or_else(|| bp.settings.color_settings());
        settings::persist_display_color_parts(color_settings, cfg);
        play_sound(bp, f, Cue::Confirm);
        rows.ui.ctx().request_repaint();
    }
    if toggle_row(
        rows,
        steam_skin,
        palette,
        qa_id("night-mode-schedule"),
        icons::CLOCK,
        t!("Use schedule"),
        night_mode.use_schedule,
    ) {
        night_mode.use_schedule = !night_mode.use_schedule;
        let cfg = *night_mode;
        rows.ui.ctx().data_mut(|d| d.insert_temp(Id::unique("aurora_night_mode_config"), cfg));
        let color_settings = rows
            .ui
            .ctx()
            .data(|d| d.get_temp::<DisplayColorEngine>(Id::unique("aurora_display_color_engine")))
            .map(|e| e.settings)
            .unwrap_or_else(|| bp.settings.color_settings());
        settings::persist_display_color_parts(color_settings, cfg);
        play_sound(bp, f, Cue::Confirm);
        rows.ui.ctx().request_repaint();
    }
    if nm_eval.is_hdr_bypassed() {
        rows.note(if is_zh_cn() {
            nm_eval.notice.unwrap_or(HDR_NIGHT_MODE_BYPASS_NOTICE)
        } else {
            "Night Mode paused while HDR is active."
        });
    } else if night_mode.use_schedule {
        rows.note(&format!(
            "{} · {} · {}K",
            t!("Night Mode Schedule"),
            night_mode.schedule.format_window(),
            night_mode.clamped_kelvin()
        ));
    } else if night_mode.enabled {
        rows.note(&format!("{} · {}K", t!("Night mode"), night_mode.clamped_kelvin()));
    }
    rows.separator();
    section_caption(rows, steam_skin, palette, t!("Account"));
    if !bp.in_game()
        && toggle_row(rows, steam_skin, palette, qa_id("fullscreen"), icons::MONITOR, t!("Fullscreen"), !bp.is_windowed())
    {
        play_sound(bp, f, Cue::Confirm);
        bp.toggle_fullscreen(rows.ui.ctx());
    }
    let (icon, label) = if bp.in_game() { (icons::PLAY, t!("Return to game")) } else { (icons::DESKTOP, t!("Exit Big Picture")) };
    if qa_button(rows, qa_id("leave"), icon, label, "", false) {
        play_sound(bp, f, Cue::Confirm);
        bp.leave(rows.ui.ctx());
        return true;
    }
    if !f.app.demo {
        let online = f.app.state.online();
        let label = if online { t!("Go offline") } else { t!("Go online") };
        if qa_button(rows, qa_id("offline"), icons::GLOBE, label, "", false) {
            play_sound(bp, f, Cue::Confirm);
            if !f.app.login.offline_once.protected() {
                f.app.prefs.wants_offline = online;
            }
            f.app.client.send(if online { Command::GoOffline } else { Command::GoOnline });
        }
    }
    let status = f.app.state.me().map_or(PersonaState::Online, |p| p.state);
    let item = qa_id("status");
    let delta = qa_choice(rows, step, item, icons::USER_CIRCLE, t!("Status"), &i18n::tr_dyn(status.label()));
    if delta != 0 {
        let next = stepped(&STATUSES, status, delta);
        if next != status {
            play_sound(bp, f, Cue::Confirm);
            f.app.client.send(Command::SetPersonaState(next));
        }
    }
    rows.gap(6.0);
    if f.app.state.steam_id != 0
        && qa_button(rows, qa_id("profile"), icons::USER_CIRCLE, t!("Profile"), icons::CARET_RIGHT, false)
    {
        play_sound(bp, f, Cue::Confirm);
        bp.open(Page::Profile(f.app.state.steam_id), f.now);
        return true;
    }
    if qa_button(rows, qa_id("settings"), icons::GEAR, t!("Settings"), icons::CARET_RIGHT, false) {
        play_sound(bp, f, Cue::Confirm);
        bp.open_settings_at(settings::GENERAL, f.now);
        return true;
    }
    false
}

fn level(
    rows: &mut DrawerRows<'_>,
    step: Step,
    key: &str,
    icon: &str,
    label: &str,
    current: Option<u8>,
    minimum: u8,
    writable: bool,
) -> Option<u8> {
    let s = rows.s;
    let steam_skin = is_steam_skin(rows.ui.ctx());
    let rect = rows.next_rect(if steam_skin { 64.0 } else { 80.0 });
    let item = qa_id(key);
    if writable {
        rows.focus.mark_steppable(item);
    }
    let value = current.map_or_else(|| "—".to_string(), |pct| format!("{pct}%"));
    let (hit, bar) = if steam_skin {
        let clip = if rows.active { rows.clip } else { Rect::NOTHING };
        let hit = writable.then(|| rows.focus.item(rows.ui, item, rect, clip, rows.place));
        let focused = hit.as_ref().is_some_and(|h| h.focused);
        let palette = SteamSkinPalette::steam_deck_dark();
        let frac = f32::from(current.unwrap_or(0).min(100)) / 100.0;
        let bar = paint_steam_sp_slider_row(
            rows.ui.painter(),
            rect,
            label,
            &value,
            frac,
            focused,
            s,
            &palette,
        );
        (hit, bar)
    } else {
        let hit = writable.then(|| rows.tile(item, rect));
        let p = rows.ui.painter();
        if !writable {
            p.rect_filled(rect, paint::radius(12.0 * s), egui::Color32::from_white_alpha(9));
        }
        let pad = 18.0 * s;
        p.text(rect.min + vec2(pad, 24.0 * s), Align2::LEFT_CENTER, icon, w::font(22.0 * s), rows.theme.accent);
        paint::line(
            p,
            rect.min + vec2(pad + 34.0 * s, 24.0 * s),
            Align2::LEFT_CENTER,
            label,
            w::font_semibold(20.5 * s),
            rows.theme.text,
            rect.width() - 120.0 * s,
        );
        p.text(
            rect.right_top() + vec2(-pad, 24.0 * s),
            Align2::RIGHT_CENTER,
            value,
            w::font_semibold(19.0 * s),
            rows.theme.text_dim,
        );
        let bar = Rect::from_min_size(
            rect.left_bottom() + vec2(pad, -24.0 * s),
            vec2((rect.width() - pad * 2.0).max(1.0), 9.0 * s),
        );
        paint::level_bar(p, rows.theme, bar, f32::from(current.unwrap_or(0)) / 100.0, writable);
        (hit, bar)
    };
    let visible = rect.intersect(rows.clip);
    let hit = hit.filter(|_| rows.active && visible.is_positive())?;
    // Full-row touch slider drag & click across the entire row width in both skins.
    let pointer_dragging = rows.ui.rect_contains_pointer(visible) && rows.ui.input(|i| i.pointer.primary_down());
    let pointer = hit
        .response
        .as_ref()
        .filter(|r| r.clicked() || pointer_dragging)
        .and_then(|r| r.interact_pointer_pos())
        .or_else(|| pointer_dragging.then(|| rows.ui.input(|i| i.pointer.interact_pos())).flatten());
    if let Some(pointer) = pointer
        && rect.contains(pointer)
    {
        let frac = ((pointer.x - bar.left()) / bar.width().max(1.0)).clamp(0.0, 1.0);
        let percent = (frac * 100.0).round() as u8;
        rows.focus.current = Some(item);
        rows.focus.by_pointer = true;
        return Some(percent.clamp(minimum, 100)).filter(|pct| Some(*pct) != current);
    }
    let delta = step.for_item(item, hit.activated);
    if delta == 0 {
        return None;
    }
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    if hit.response.as_ref().is_some_and(|r| r.clicked())
        || (delta < 0 && current.is_some_and(|v| v <= minimum))
    {
        return None;
    }
    let pct = (i32::from(current.unwrap_or(0)) + 5 * delta.signum()).clamp(i32::from(minimum), 100) as u8;
    Some(pct).filter(|pct| Some(*pct) != current)
}

// Only an explicit activation reads GET_OUTPUTS. A late reply owns the
// previous slot, so it cannot overwrite another visit to the drawer.
#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
type PanelRate = Option<std::sync::Arc<std::sync::OnceLock<Option<String>>>>;

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
type PanelCalibration = Option<std::sync::Arc<std::sync::OnceLock<Option<PanelCalibrationStatus>>>>;

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
fn panel_rate_row(
    rows: &mut DrawerRows<'_>,
    step: Step,
    slot: &mut PanelRate,
    calibration: &mut PanelCalibration,
    selected_refresh: &mut OdinRefreshRate,
    frame: &Frame<'_>,
) {
    use crate::odin_sway::feedback::Request;
    use std::sync::{Arc, OnceLock};

    let playing = frame.app.state.playing;
    if let Ok(store) = panel_refresh::PanelRefreshStore::global().lock() {
        *selected_refresh = store.effective_rate(playing);
    }

    const ODIN_RATES: [OdinRefreshRate; 2] = [OdinRefreshRate::Hz60, OdinRefreshRate::Hz120];
    let delta = qa_choice(
        rows,
        step,
        qa_id("panel-refresh-switch"),
        icons::MONITOR,
        t!("Refresh rate"),
        selected_refresh.label(),
    );
    if delta != 0 {
        let next = stepped(&ODIN_RATES, *selected_refresh, delta);
        if next != *selected_refresh {
            *selected_refresh = next;
            if let Ok(mut store) = panel_refresh::PanelRefreshStore::global().lock() {
                let _ = if let Some(app_id) = playing {
                    store.set_game_override(app_id, next)
                } else {
                    store.set_baseline(next)
                };
            }
            let ctx = rows.ui.ctx().clone();
            frame.app._rt.spawn(async move {
                let _ = tokio::task::spawn_blocking(move || {
                    let _ = panel_refresh::apply_odin3_refresh_rate(next);
                })
                .await;
                ctx.request_repaint();
            });
            rows.ui.ctx().request_repaint();
        }
    }

    if calibration.is_none() {
        let cell = Arc::new(OnceLock::new());
        *calibration = Some(cell.clone());
        let ctx = rows.ui.ctx().clone();
        frame.app._rt.spawn(async move {
            let status = tokio::task::spawn_blocking(|| panel_refresh::query_panel_calibration_status().ok())
                .await
                .ok()
                .flatten();
            let _ = cell.set(status);
            ctx.request_repaint();
        });
    }
    if let Some(Some(cal)) = calibration.as_ref().and_then(|c| c.get())
        && cal.supported
    {
        let badge = if cal.has_saved_overrides() {
            format!(
                "DSI-1 · 60/120 Hz ({} / {})",
                cal.saved_60.or(cal.live_60).unwrap_or(0),
                cal.saved_120.or(cal.live_120).unwrap_or(0)
            )
        } else {
            format!("DSI-1 · 60/120 Hz ({})", t!("Default"))
        };
        rows.note(&badge);
    }

    let value = match slot.as_ref() {
        None => "—",
        Some(cell) => match cell.get() {
            None => "…",
            Some(None) => t!("Unavailable"),
            Some(Some(hz)) => hz.as_str(),
        },
    };
    if qa_button(rows, qa_id("panel-mode"), icons::MONITOR, t!("Check panel refresh rate"), value, false)
        && rows.active && slot.as_ref().is_none_or(|cell| cell.get().is_some())
    {
        let reply = Arc::new(OnceLock::new());
        *slot = Some(reply.clone());
        let ctx = rows.ui.ctx().clone();
        frame.app._rt.spawn(async move {
            let rate = match Request::detect(false) {
                Some(request) => request.read_panel_hz().await,
                None => None,
            };
            let _ = reply.set(rate);
            ctx.request_repaint();
        });
        rows.ui.ctx().request_repaint();
    }
    rows.note(t!("Last mode reading in Hz. Game FPS may differ."));
}

fn performance_rows(
    rows: &mut DrawerRows<'_>,
    bp: &mut BigPicture,
    f: &mut Frame<'_>,
    step: Step,
    steam_skin: bool,
    palette: &SteamSkinPalette,
    display_color: &mut DisplayColorEngine,
) -> bool {
    let shared = f.app.shared_flags();
    let flags = *shared.lock().unwrap_or_else(|e| e.into_inner());
    section_caption(rows, steam_skin, palette, t!("In-game overlay"));
    if toggle_row(
        rows,
        steam_skin,
        palette,
        qa_id("overlay-enabled"),
        icons::MONITOR,
        t!("Show the overlay in games"),
        flags.overlay_enabled,
    ) {
        shared.lock().unwrap_or_else(|e| e.into_inner()).overlay_enabled = !flags.overlay_enabled;
        play_sound(bp, f, Cue::Confirm);
        rows.ui.ctx().request_repaint();
    }
    rows.note(t!("Open in supported games with Shift+Tab or Guide. Applies on the next game launch."));
    let item = qa_id("fps");
    let delta = qa_choice(rows, step, item, icons::CHART_BAR, t!("FPS counter"), flags.fps_counter.label());
    if delta != 0 {
        let next = stepped(&FpsCorner::ALL, flags.fps_counter, delta);
        if next != flags.fps_counter {
            shared.lock().unwrap_or_else(|e| e.into_inner()).fps_counter = next;
            play_sound(bp, f, Cue::Confirm);
            rows.ui.ctx().request_repaint();
        }
    }
    if flags.fps_counter != FpsCorner::Off
        && toggle_row(
            rows,
            steam_skin,
            palette,
            qa_id("fps-contrast"),
            icons::EYE,
            t!("High contrast color"),
            flags.fps_high_contrast,
        )
    {
        shared.lock().unwrap_or_else(|e| e.into_inner()).fps_high_contrast = !flags.fps_high_contrast;
        play_sound(bp, f, Cue::Confirm);
        rows.ui.ctx().request_repaint();
    }
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    {
        use crate::overlay::OverlayMenu;
        let route = f.app.overlay.menu_route(flags.overlay_enabled);
        let label = match route {
            OverlayMenu::Preview => Some(t!("Preview overlay")),
            OverlayMenu::Disabled => {
                rows.note(t!("The overlay is off for this game."));
                None
            }
            OverlayMenu::OtherSession => {
                rows.note(t!("No matching overlay session is available."));
                None
            }
            OverlayMenu::Window => {
                rows.note(t!("No in-game overlay connection. A separate window may appear behind a fullscreen game."));
                Some(if f.app.overlay.is_visible() { t!("Close overlay window") } else { t!("Try overlay window") })
            }
            OverlayMenu::Connected => Some(t!("Toggle connected overlay")),
        };
        if let Some(label) = label
            && qa_button(rows, qa_id("preview"), icons::EYE, label, "", false)
        {
            play_sound(bp, f, Cue::Confirm);
            if route == OverlayMenu::Window {
                f.app.overlay.toggle_window(rows.ui.ctx(), flags.overlay_enabled);
                return true;
            }
            f.actions.push(Action::ToggleOverlay);
            return true;
        }
    }
    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
    if qa_button(rows, qa_id("preview"), icons::EYE, t!("Preview overlay"), "", false) {
        play_sound(bp, f, Cue::Confirm);
        f.actions.push(Action::ToggleOverlay);
        return true;
    }
    rows.separator();
    section_caption(rows, steam_skin, palette, t!("Display"));
    display_color.hdr_guard.hdr_active = hdr_env_active();
    let hdr_notice = display_color.hdr_guard.localized_notice();
    let preset_label = if is_zh_cn() {
        display_color.settings.preset.label_zh()
    } else {
        display_color.settings.preset.label_en()
    };
    let color_delta = qa_choice(
        rows,
        step,
        qa_id("display-color-preset"),
        icons::PALETTE,
        t!("Profile"),
        preset_label,
    );
    if color_delta != 0 {
        let next = stepped(&ColorPreset::ALL, display_color.settings.preset, color_delta);
        if next != display_color.settings.preset {
            display_color.settings.apply_preset(next);
            let eng = *display_color;
            rows.ui.ctx().data_mut(|d| d.insert_temp(Id::unique("aurora_display_color_engine"), eng));
            let nm = rows
                .ui
                .ctx()
                .data(|d| d.get_temp::<NightModeConfig>(Id::unique("aurora_night_mode_config")))
                .unwrap_or_else(|| bp.settings.night_mode_config());
            settings::persist_display_color_parts(eng.settings, nm);
            play_sound(bp, f, Cue::Confirm);
            rows.ui.ctx().request_repaint();
        }
    }
    let s_cfg = display_color.settings.sanitized();
    // 16 notches: 0.50x .. 2.00x in 0.10x increments.
    let vib_notches = 16usize;
    let vib_idx = (((s_cfg.vibrancy - VIBRANCY_MIN) / (VIBRANCY_MAX - VIBRANCY_MIN)) * (vib_notches - 1) as f32)
        .round()
        .clamp(0.0, (vib_notches - 1) as f32) as usize;
    let vib_text = format!("{:.2}x", s_cfg.vibrancy);
    if let Some(next_idx) = qa_notch_slider(
        rows,
        step,
        "display-color-vibrancy",
        icons::PALETTE,
        t!("Color vibrancy"),
        &vib_text,
        vib_notches,
        vib_idx,
    ) {
        let next_vib = VIBRANCY_MIN + (VIBRANCY_MAX - VIBRANCY_MIN) * (next_idx as f32 / (vib_notches - 1) as f32);
        display_color.settings.set_vibrancy(next_vib);
        let eng = *display_color;
        rows.ui.ctx().data_mut(|d| d.insert_temp(Id::unique("aurora_display_color_engine"), eng));
        let nm = rows
            .ui
            .ctx()
            .data(|d| d.get_temp::<NightModeConfig>(Id::unique("aurora_night_mode_config")))
            .unwrap_or_else(|| bp.settings.night_mode_config());
        settings::persist_display_color_parts(eng.settings, nm);
        play_sound(bp, f, Cue::FocusMove);
        rows.ui.ctx().request_repaint();
    }
    // 14 notches aligned with Settings: 2700K .. 9300K.
    let temp_notches = DISPLAY_TEMP_STEPS_K.len();
    let temp_idx = DISPLAY_TEMP_STEPS_K
        .iter()
        .enumerate()
        .min_by_key(|&(_, &t)| t.abs_diff(s_cfg.temperature_k))
        .map(|(i, _)| i)
        .unwrap_or(7);
    let temp_text = format!("{}K", s_cfg.temperature_k);
    if let Some(next_idx) = qa_notch_slider(
        rows,
        step,
        "display-color-temperature",
        icons::SPARKLE,
        t!("Color temperature"),
        &temp_text,
        temp_notches,
        temp_idx,
    ) {
        let next_temp = DISPLAY_TEMP_STEPS_K[next_idx.min(temp_notches - 1)];
        display_color.settings.set_temperature_k(next_temp);
        let eng = *display_color;
        rows.ui.ctx().data_mut(|d| d.insert_temp(Id::unique("aurora_display_color_engine"), eng));
        let nm = rows
            .ui
            .ctx()
            .data(|d| d.get_temp::<NightModeConfig>(Id::unique("aurora_night_mode_config")))
            .unwrap_or_else(|| bp.settings.night_mode_config());
        settings::persist_display_color_parts(eng.settings, nm);
        play_sound(bp, f, Cue::FocusMove);
        rows.ui.ctx().request_repaint();
    }
    if let Some((notice_zh, notice_en)) = hdr_notice {
        let notice = if is_zh_cn() { notice_zh } else { notice_en };
        if !notice.is_empty() {
            rows.note(notice);
        }
    }
    #[cfg(target_os = "linux")]
    {
        rows.separator();
        let precompile = client::shaders::precompile();
        if toggle_row(
            rows,
            steam_skin,
            palette,
            qa_id("shader-precompile"),
            icons::LIGHTNING,
            t!("Compile shaders before a game starts"),
            precompile,
        ) {
            client::shaders::set_precompile(!precompile);
            let _ = f.app._rt.spawn_blocking(client::apply_steam_prefs);
            play_sound(bp, f, Cue::Confirm);
            rows.ui.ctx().request_repaint();
        }
    }
    rows.separator();
    for (key, label, icon, section) in [
        ("controller-settings", t!("Controller settings"), icons::CONTROLLER, settings::CONTROLLER),
        ("overlay-settings", t!("In-game overlay"), icons::MONITOR, settings::OVERLAY),
    ] {
        if qa_button(rows, qa_id(key), icon, label, icons::CARET_RIGHT, false) {
            play_sound(bp, f, Cue::Confirm);
            bp.open_settings_at(section, f.now);
            return true;
        }
    }
    false
}

fn notification_rows(
    rows: &mut DrawerRows<'_>,
    bp: &mut BigPicture,
    f: &mut Frame<'_>,
    steam_skin: bool,
    palette: &SteamSkinPalette,
) -> bool {
    let unread = f.app.state.notifications.as_ref().map_or(0, |n| n.unread);
    rows.heading(&t!("{n} unread", n = unread));
    rows.gap(4.0);
    if unread > 0 && !f.app.demo && f.app.state.notification_live() && qa_button(rows, qa_id("mark-all"), icons::CHECK, t!("Mark all as read"), "", false) {
        play_sound(bp, f, Cue::Confirm);
        if let Some(cmd) = f.app.state.mark_notification_read(None) { f.app.client.send(cmd); }
    }
    let shared = f.app.shared_flags();
    let flags = *shared.lock().unwrap_or_else(|e| e.into_inner());
    if toggle_row(
        rows,
        steam_skin,
        palette,
        qa_id("notification-toasts"),
        icons::BELL,
        t!("Do Not Disturb"),
        flags.do_not_disturb,
    ) {
        shared.lock().unwrap_or_else(|e| e.into_inner()).do_not_disturb = !flags.do_not_disturb;
        play_sound(bp, f, Cue::Confirm);
        f.app.refresh_popups();
        rows.ui.ctx().request_repaint();
    }
    if toggle_row(
        rows,
        steam_skin,
        palette,
        qa_id("chat-toasts"),
        icons::CHAT,
        t!("New chat messages"),
        flags.toast_messages,
    ) {
        shared.lock().unwrap_or_else(|e| e.into_inner()).toast_messages = !flags.toast_messages;
        play_sound(bp, f, Cue::Confirm);
        f.app.refresh_popups();
        rows.ui.ctx().request_repaint();
    }
    if toggle_row(
        rows,
        steam_skin,
        palette,
        qa_id("hide-chat-previews"),
        icons::EYE_SLASH,
        t!("Hide chat previews"),
        flags.hide_chat_previews,
    ) {
        shared.lock().unwrap_or_else(|e| e.into_inner()).hide_chat_previews = !flags.hide_chat_previews;
        play_sound(bp, f, Cue::Confirm);
        f.app.refresh_popups();
        rows.ui.ctx().request_repaint();
    }
    if qa_button(rows, qa_id("notifications-page"), icons::BELL, t!("Notifications"), icons::CARET_RIGHT, false) {
        play_sound(bp, f, Cue::Confirm);
        bp.open(Page::Notifications, f.now);
        return true;
    }
    let data = f.app.state.notifications.as_ref();
    if let Some(d) = data {
        let mut summary = Vec::new();
        if d.pending_gifts > 0 {
            summary.push(("gifts", icons::GIFT, t!("{n} gifts waiting for you", n = d.pending_gifts), 2));
        }
        if d.pending_friends > 0 {
            summary.push(("friends", icons::USER_PLUS, t!("{n} friend requests", n = d.pending_friends), 5));
        }
        if d.confirmations > 0 {
            summary.push(("confirmations", icons::SHIELD, t!("{n} confirmations waiting in the Steam Mobile app", n = d.confirmations), 26));
        }
        if !summary.is_empty() {
            rows.gap(6.0);
            for (key, icon, text, kind) in summary {
                if qa_button(rows, qa_id(key), icon, &text, icons::CARET_RIGHT, false) {
                    let row = model::Notification { kind, ..Default::default() };
                    return crate::shell::open_notification(rows.ui.ctx(), &f.app.state, &row, f.actions);
                }
            }
        }
    }
    rows.separator();
    if let Some(data) = data.filter(|n| !n.items.is_empty()) {
        let mut navigated = false;
        let mut mark_read_id: Option<u64> = None;
        let s = rows.s;
        for (idx, n) in data.items.iter().take(15).enumerate() {
            let (icon, text) = crate::shell::notification_preview_text(&f.app.state, n, flags.hide_chat_previews);
            let rect = rows.next_rect(82.0);
            let (hit, is_steam) = qa_tile(rows, Id::unique(("bp-qa-notification", n.id, idx)), rect);
            if rect.intersects(rows.clip) {
                let color = if is_steam && hit.focused {
                    palette.focus_text
                } else if n.read {
                    rows.theme.text_dim
                } else {
                    rows.theme.text
                };
                let time_fg = if is_steam && hit.focused { palette.focus_subtext } else { rows.theme.text_faint };
                let pic = Rect::from_center_size(rect.left_center() + vec2(38.0 * s, 0.0), vec2(50.0 * s, 50.0 * s));
                crate::shell::notification_picture_scaled(rows.ui, rows.theme, &f.app.state, n, icon, pic, s, flags.hide_chat_previews);
                let p = rows.ui.painter();
                let x = pic.right() + 16.0 * s;
                let text_w = (rect.right() - x - 26.0 * s).max(40.0);
                paint::wrapped(
                    p,
                    pos2(x, rect.top() + 12.0 * s),
                    &text,
                    w::font_medium(18.5 * s),
                    color,
                    text_w,
                    2,
                );
                paint::line(
                    p,
                    pos2(x, rect.bottom() - 10.0 * s),
                    Align2::LEFT_BOTTOM,
                    &ui::ago(n.time),
                    w::font(15.0 * s),
                    time_fg,
                    text_w,
                );
                if !n.read {
                    let dot = if is_steam { palette.accent_blue } else { rows.theme.accent };
                    p.circle_filled(rect.right_center() - vec2(14.0 * s, 0.0), 4.5 * s, dot);
                }
            }
            if hit.activated && !navigated {
                if !n.read && !f.app.demo {
                    mark_read_id = Some(n.id);
                }
                let queued = f.actions.len();
                navigated = crate::shell::open_notification(rows.ui.ctx(), &f.app.state, n, f.actions);
                if let Some(&Action::OpenChat(id)) = f.actions.get(queued) {
                    f.actions.remove(queued);
                    bp.open(Page::Chat(ChatTarget::Friend(id)), f.now);
                }
            }
        }
        if let Some(id) = mark_read_id {
            if let Some(cmd) = f.app.state.mark_notification_read(Some(id)) {
                f.app.client.send(cmd);
            }
        }
        navigated
    } else {
        rows.note(if data.is_some() { t!("You're all caught up.") } else { t!("Notifications unavailable") });
        false
    }
}

fn friend_rows(
    rows: &mut DrawerRows<'_>,
    bp: &mut BigPicture,
    f: &Frame<'_>,
    cache: &mut FriendRowsCache,
) -> bool {
    if qa_button(rows, qa_id("friends-page"), icons::USERS, t!("Friends"), icons::CARET_RIGHT, false) {
        play_sound(bp, f, Cue::Confirm);
        bp.switch_tab(Tab::Friends, f.now, true);
        return true;
    }
    rows.separator();
    let state = &f.app.state;
    let ids = cache.sync(state);
    if ids.is_empty() {
        rows.note(t!("No friends online"));
    }
    let mut selected = None;
    let s = rows.s;
    let palette = SteamSkinPalette::steam_deck_dark();
    for &id in ids {
        let Some(friend) = state.personas.get(&id) else { continue };
        let rect = rows.next_rect(74.0);
        let (hit, steam_skin) = qa_tile(rows, Id::unique(("bp-qa-friend", id)), rect);
        let color = crate::shell::status_color(rows.theme, friend);
        if rect.intersects(rows.clip) {
            let av = Rect::from_center_size(rect.left_center() + vec2(38.0 * s, 0.0), vec2(46.0 * s, 46.0 * s));
            avatar(rows.ui, rows.theme, av, friend.avatar_hash.as_deref(), color, s);
            let unread = friend_unread(state, id);
            let p = rows.ui.painter();
            let right = rect.right() - 16.0 * s;
            let right = if unread > 0 {
                count_badge(p, rows.theme, pos2(right, rect.center().y), Align2::RIGHT_CENTER, unread, s).left() - 10.0 * s
            } else {
                right
            };
            let x = av.right() + 16.0 * s;
            let name_fg = if steam_skin && hit.focused { palette.focus_text } else { rows.theme.text };
            let status_fg = if steam_skin && hit.focused { palette.focus_subtext } else { color };
            paint::line(
                p,
                pos2(x, rect.top() + 13.0 * s),
                Align2::LEFT_TOP,
                &friend.display_name(),
                w::font_semibold(20.0 * s),
                name_fg,
                right - x,
            );
            paint::line(
                p,
                pos2(x, rect.bottom() - 12.0 * s),
                Align2::LEFT_BOTTOM,
                &crate::shell::status_text(state, friend),
                w::font_medium(16.5 * s),
                status_fg,
                right - x,
            );
        }
        if hit.activated {
            selected = Some(id);
        }
    }
    if let Some(id) = selected {
        play_sound(bp, f, Cue::Confirm);
        bp.open(Page::Chat(ChatTarget::Friend(id)), f.now);
        return true;
    }
    false
}

fn help_rows(
    rows: &mut DrawerRows<'_>,
    steam_skin: bool,
    palette: &SteamSkinPalette,
    family: paint::GlyphFamily,
) -> bool {
    section_caption(rows, steam_skin, palette, t!("Support"));
    let guide = family.guide_glyph();
    let (confirm, _) = family.face_glyph(paint::FaceAction::Confirm);
    let (back, _) = family.face_glyph(paint::FaceAction::Back);
    let (search, _) = family.face_glyph(paint::FaceAction::Search);
    let (lb, rb) = family.shoulder_glyphs();
    let select = family.select_glyph();
    let chords: [(&str, String, &str); 7] = [
        ("help-chord-0", format!("{guide} + {confirm}"), t!("Quick Access")),
        ("help-chord-1", format!("{guide} + {search}"), t!("Keyboard")),
        ("help-chord-2", format!("{guide} + {rb}"), t!("Screenshot")),
        ("help-chord-3", format!("{guide} + {select}"), t!("Save 30s clip")),
        ("help-chord-4", format!("{guide} + LS"), t!("Brightness")),
        ("help-chord-5", format!("{guide} + {lb}"), t!("Display")),
        ("help-chord-6", format!("{guide} + {back}"), t!("Stop game")),
    ];
    let s = rows.s;
    for (key, chord, desc) in &chords {
        let rect = rows.next_rect(50.0);
        if steam_skin {
            let clip = if rows.active { rows.clip } else { Rect::NOTHING };
            let hit = rows.focus.item(rows.ui, qa_id(key), rect, clip, rows.place);
            steam_skin_panels::paint_qam_action_row(
                rows.ui.painter(),
                rect,
                icons::CONTROLLER,
                desc,
                chord,
                hit.focused,
                false,
                s,
                palette,
            );
        } else {
            let _ = rows.tile(qa_id(key), rect);
            rows.button_text(rect, icons::CONTROLLER, desc, chord, rows.theme.text);
        }
    }
    false
}

fn count_badge(p: &egui::Painter, theme: &Theme, pos: egui::Pos2, align: Align2, count: usize, s: f32) -> Rect {
    let label = if count > 99 { "99+".to_owned() } else { count.to_string() };
    paint::badge(p, pos, align, &label, s, theme.accent, theme.on_accent)
}

fn qam_banner_top(tabs_bottom: f32, pane_bottom: f32, s: f32, steam_skin: bool) -> f32 {
    let gap = if steam_skin { 12.0 * s } else { 24.0 * s };
    (tabs_bottom + gap).min(pane_bottom)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn navigation_disarms_stop_without_suppressing_keyboard_or_pad() {
        for keyboard in [false, true] {
            let mut drawer = QuickAccess::new(0.0, Section::Performance);
            drawer.input(&[(Press::A, keyboard)], 1.0);
            assert!(drawer.pending.press);
            assert!(!drawer.stop.select(42, 1.0));
            drawer.input(&[(Press::Move(Dir::Down), keyboard)], 1.1);
            drawer.input(&[(Press::A, keyboard)], 1.1);
            assert!(!drawer.pending.press && !drawer.stop.armed(42, 1.1));
            let _ = std::mem::take(&mut drawer.pending);
            drawer.input(&[(Press::Rb, keyboard), (Press::A, keyboard)], 1.2);
            assert!(!drawer.pending.press);
            let _ = std::mem::take(&mut drawer.pending);
            drawer.input(&[(Press::A, keyboard)], 1.3);
            assert!(drawer.pending.press);
            drawer.input(&[(Press::B, keyboard)], 1.4);
            assert!(drawer.closing.is_some());
        }
    }

    #[test]
    fn bumpers_cycle_in_both_directions_and_wrap() {
        let mut drawer = QuickAccess::new(0.0, Section::default());
        drawer.tabs = &SECTIONS[..4];
        drawer.input(&[(Press::Lb, false)], 1.0);
        assert_eq!(drawer.section, Section::Friends);
        drawer.input(&[(Press::Rb, false)], 2.0);
        assert_eq!(drawer.section, Section::System);
        drawer.input(&[(Press::Rb, false)], 3.0);
        assert_eq!(drawer.section, Section::Performance);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn decky_back_restores_the_selected_plugin_and_scroll_before_closing() {
        let mut drawer = QuickAccess::new(0.0, Section::System);
        drawer.tabs = SECTIONS;
        drawer.input(&[(Press::Lb, false)], 1.0);
        assert_eq!(drawer.section, Section::Decky);
        let state = &mut drawer.sections[Section::Decky.index()];
        let plugin = Id::unique(("bp-qa-decky", "Vela"));
        state.focus.current = Some(plugin);
        state.scroll.pos = 145.0;
        drawer.decky.navigate(decky::Navigation::Open(8), state);
        assert_eq!(state.focus.current, Some(qa_id("decky-back")));
        assert_eq!(state.scroll.pos, 0.0);
        drawer.input(&[(Press::B, false), (Press::A, false)], 2.0);
        assert!(drawer.closing.is_none());
        assert!(!drawer.pending.press);
        // The game layer can dispatch A separately before the same paint.
        drawer.input(&[(Press::A, false)], 2.0);
        assert!(!drawer.pending.press);
        let state = &drawer.sections[Section::Decky.index()];
        assert_eq!(state.focus.current, Some(plugin));
        assert_eq!(state.scroll.pos, 145.0);
        drawer.input(&[(Press::B, false)], 3.0);
        assert!(drawer.closing.is_some());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn decky_manage_and_grants_back_steps_one_level_at_a_time_and_keeps_subpage_focus() {
        let mut drawer = QuickAccess::new(0.0, Section::System);
        drawer.tabs = SECTIONS;
        drawer.input(&[(Press::Lb, false)], 1.0);
        assert_eq!(drawer.section, Section::Decky);

        // Enter Manage Plugins from Decky plugin list.
        let state = &mut drawer.sections[Section::Decky.index()];
        state.focus.current = Some(qa_id("decky-manage"));
        drawer.decky.enter_manage_for_test(state);
        assert!(drawer.decky.in_subpage());
        assert_eq!(drawer.decky.subpage_default_focus(), Some(qa_id("decky-manage-back")));
        assert_eq!(state.focus.current, Some(qa_id("decky-manage-back")));

        // Enter Saved Permissions from Manage Plugins.
        state.focus.current = Some(qa_id("decky-manage-grants"));
        drawer.decky.enter_grants_for_test(7, state);
        assert!(drawer.decky.in_subpage());
        assert_eq!(state.focus.current, Some(qa_id("decky-manage-back")));

        // First B: Saved Permissions -> Manage Plugins (must NOT close QAM).
        drawer.input(&[(Press::B, false)], 2.0);
        assert!(drawer.closing.is_none());
        assert!(drawer.decky.in_subpage());
        assert_eq!(
            drawer.sections[Section::Decky.index()].focus.current,
            Some(qa_id("decky-manage-grants"))
        );

        // Second B (even while protect_decky is still armed): Manage Plugins -> Decky plugin list.
        drawer.input(&[(Press::B, false)], 2.1);
        assert!(drawer.closing.is_none());
        assert!(!drawer.decky.in_subpage());
        assert_eq!(
            drawer.sections[Section::Decky.index()].focus.current,
            Some(qa_id("decky-manage"))
        );

        // Third B: Decky plugin list -> close QAM.
        drawer.input(&[(Press::B, false)], 2.2);
        assert!(drawer.closing.is_some());
    }

    #[test]
    fn each_section_keeps_its_focus_and_scroll() {
        let mut drawer = QuickAccess::new(0.0, Section::Notifications);
        let notification = Id::unique("notification");
        let state = &mut drawer.sections[drawer.section.index()];
        state.focus.current = Some(notification);
        state.scroll.pos = 50.0;
        drawer.input(&[(Press::Rb, false)], 1.0);
        let state = &drawer.sections[drawer.section.index()];
        assert_eq!(state.focus.current, None);
        assert_eq!(state.scroll.pos, 0.0);
        drawer.input(&[(Press::Lb, false)], 2.0);
        let state = &drawer.sections[drawer.section.index()];
        assert_eq!(state.focus.current, Some(notification));
        assert_eq!(state.scroll.pos, 50.0);
    }

    #[test]
    fn stopping_requires_a_second_selection_for_the_same_game_before_timeout() {
        let mut stop = StopConfirmation::default();
        assert!(!stop.select(42, 0.0));
        assert!(!stop.select(99, 1.0));
        assert!(!stop.select(99, 1.0 + STOP_CONFIRM_SECS));
        assert!(stop.select(99, 2.0 + STOP_CONFIRM_SECS));
        assert!(!stop.select(99, 3.0 + STOP_CONFIRM_SECS));
    }

    #[test]
    fn perf_status_leaves_dormant_on_tab_switch_and_close_with_zero_focus_trap() {
        let mut drawer = QuickAccess::new(0.0, Section::Performance);
        assert_eq!(drawer.perf_status.lifecycle(), perf_status::Lifecycle::Dormant);

        // Focus a read-only telemetry card; D-pad, LB/RB and B must never trap focus.
        drawer.sections[Section::Performance.index()].focus.current = Some(qa_id("perf-battery"));
        drawer.input(&[(Press::Move(Dir::Down), false)], 1.0);
        assert_eq!(drawer.pending.dir, Some(Dir::Down));
        assert!(!drawer.pending.press);

        // Switching away via RB returns perf_status to Dormant immediately.
        drawer.input(&[(Press::Rb, false)], 2.0);
        assert_eq!(drawer.section, Section::Notifications);
        assert_eq!(drawer.perf_status.lifecycle(), perf_status::Lifecycle::Dormant);

        // Switching back via LB restores Performance and B closes cleanly.
        drawer.input(&[(Press::Lb, false)], 3.0);
        assert_eq!(drawer.section, Section::Performance);
        assert_eq!(drawer.sections[Section::Performance.index()].focus.current, Some(qa_id("perf-battery")));
        drawer.input(&[(Press::B, false)], 4.0);
        assert!(drawer.closing.is_some());
        assert_eq!(drawer.perf_status.lifecycle(), perf_status::Lifecycle::Dormant);
    }

    #[test]
    fn perf_profile_rows_step_horizontally_without_switching_tabs_or_trapping_focus() {
        let mut drawer = QuickAccess::new(0.0, Section::Performance);
        let fps_row = qa_id("perf-profile-fps-limit");
        drawer.sections[Section::Performance.index()].focus.current = Some(fps_row);

        // Left/Right on a Performance profile choice queues horizontal step and stays on Performance tab.
        drawer.input(&[(Press::Move(Dir::Right), false)], 1.0);
        assert_eq!(drawer.section, Section::Performance);
        assert_eq!(drawer.pending.dir, Some(Dir::Right));
        assert!(!drawer.pending.press);

        // Game-switch observer resets cleanly when switching games or returning to Global.
        assert!(drawer.perf_profile.observe_app(Some(570)));
        assert!(!drawer.perf_profile.observe_app(Some(570)));
        assert!(drawer.perf_profile.observe_app(Some(730)));
        assert!(drawer.perf_profile.observe_app(None));

        // B closes cleanly with zero focus traps.
        drawer.input(&[(Press::B, false)], 2.0);
        assert!(drawer.closing.is_some());
    }

    #[test]
    fn close_shortcuts_stop_section_input() {
        for close in [Press::B, Press::QuickAccess] {
            let mut drawer = QuickAccess::new(0.0, Section::Performance);
            drawer.input(&[(close, false), (Press::Rb, false)], 1.0);
            assert_eq!(drawer.section, Section::Performance);
            assert!(drawer.position(1.1, false).unwrap().1);
            assert!(drawer.position(2.0, false).is_none());
            assert!(drawer.position(1.0, true).is_none());
        }
    }

    #[test]
    fn notifications_privacy_redacts_chat_history_without_trapping_gamepad_focus() {
        let sender = 76561197960265730;
        let mut state = client::State::default();
        state.personas.insert(
            sender,
            model::Persona {
                steam_id: sender,
                name: "HiddenFriend".into(),
                ..Default::default()
            },
        );
        let chat = model::Notification {
            id: 55,
            kind: 13,
            from: Some(sender),
            text: Some("private body".into()),
            ..Default::default()
        };
        let (_, visible) = crate::shell::notification_preview_text(&state, &chat, false);
        assert!(visible.contains("HiddenFriend"));
        let (_, redacted) = crate::shell::notification_preview_text(&state, &chat, true);
        assert!(!redacted.contains("HiddenFriend"));
        assert!(!redacted.contains("private body"));
        assert_eq!(redacted, i18n::tr_dyn("New chat messages"));

        // Focusing a notification item never traps D-pad, bumper, or Back navigation.
        let mut drawer = QuickAccess::new(0.0, Section::Notifications);
        let row_id = Id::unique(("bp-qa-notification", chat.id, 0usize));
        drawer.sections[Section::Notifications.index()].focus.current = Some(row_id);
        drawer.input(&[(Press::Move(Dir::Down), false)], 1.0);
        assert_eq!(drawer.pending.dir, Some(Dir::Down));
        drawer.input(&[(Press::Rb, false)], 2.0);
        assert_eq!(drawer.section, Section::Friends);
        drawer.input(&[(Press::Lb, false)], 3.0);
        assert_eq!(drawer.section, Section::Notifications);
        assert_eq!(drawer.sections[Section::Notifications.index()].focus.current, Some(row_id));
        drawer.input(&[(Press::B, false)], 4.0);
        assert!(drawer.closing.is_some());
    }
}

#[cfg(test)]
#[test]
fn arrows_switch_sections_only_when_a_tab_has_focus() {
    let mut drawer = QuickAccess::new(0.0, Section::System);
    drawer.sections[0].focus.current = Some(qa_id("volume"));
    drawer.input(&[(Press::Move(Dir::Right), false)], 1.0);
    assert_eq!(drawer.section, Section::System);
    assert_eq!(drawer.pending.dir, Some(Dir::Right));
    drawer.sections[0].focus.current = Some(qa_tab_id(Section::System));
    drawer.input(&[(Press::Move(Dir::Right), false)], 2.0);
    assert_eq!(drawer.section, Section::Performance);
    assert_eq!(drawer.sections[1].focus.current, Some(qa_tab_id(Section::Performance)));
    drawer.input(&[(Press::Rb, false)], 3.0);
    assert_eq!(drawer.section, Section::Notifications);
    assert_eq!(drawer.sections[2].focus.current, Some(qa_tab_id(Section::Notifications)));
    drawer.input(&[(Press::Move(Dir::Left), false)], 4.0);
    assert_eq!(drawer.section, Section::Performance);
}

#[cfg(test)]
#[test]
fn reduced_motion_qam_collapses_animation_without_skipping_focus_restoration() {
    let mut drawer = QuickAccess::new(5.0, Section::System);
    // Opens immediately to full extent with animating=false under reduced motion.
    assert_eq!(drawer.position(5.0, true), Some((1.0, false)));

    let vol_id = qa_id("volume");
    let perf_id = qa_id("perf-profile");
    drawer.sections[Section::System.index()].focus.current = Some(vol_id);
    drawer.select(Section::Performance);
    drawer.sections[Section::Performance.index()].focus.current = Some(perf_id);
    drawer.select(Section::System);
    assert_eq!(drawer.sections[Section::System.index()].focus.current, Some(vol_id));

    // Closing collapses immediately to None under reduced motion while preserving section focus.
    drawer.close(5.0);
    assert_eq!(drawer.position(5.0, true), None);
    assert_eq!(drawer.sections[Section::System.index()].focus.current, Some(vol_id));
    assert_eq!(drawer.sections[Section::Performance.index()].focus.current, Some(perf_id));
}


#[cfg(test)]
#[test]
fn m4_qam_dnd_live_path_toggles_only_shared_flag_in_both_skins() {
    use super::steam_skin_switch::ActiveSkin;
    use crate::builtin::settings::{AppFlags, SharedFlags};
    let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(800.0, 600.0));
    for (skin, active, confirm, focused, old, toggled) in [
        (ActiveSkin::SteamGameMode, true, true, true, false, true),
        (ActiveSkin::SteamGameMode, true, true, true, true, true),
        (ActiveSkin::SteamGameMode, false, true, true, false, false),
        (ActiveSkin::SteamGameMode, true, false, true, false, false),
        (ActiveSkin::SteamGameMode, true, true, false, false, false),
        (ActiveSkin::AuroraDefault, true, true, true, false, true),
        (ActiveSkin::AuroraDefault, true, true, true, true, true),
    ] {
        let shared: SharedFlags = std::sync::Arc::new(std::sync::Mutex::new(AppFlags {
            close_to_tray: true,
            toast_notifications: true,
            do_not_disturb: old,
            ..Default::default()
        }));
        let ctx = egui::Context::default();
        ctx.data_mut(|d| d.insert_temp(Id::unique("aurora_active_skin"), skin));
        let palette = SteamSkinPalette::steam_deck_dark();
        let theme = Theme::daylight();
        let mut focus = Focus::default();
        let mut changed = false;
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            focus.current = focused.then(|| qa_id("quick-dnd"));
            focus.begin(ui, None, confirm);
            let mut rows = DrawerRows {
                ui, theme: &theme, focus: &mut focus, clip: screen,
                span: Rangef::new(390.0, 745.0), y: 90.0, s: 1.0, active,
                place: Place::Page, open_style: true,
            };
            changed = render_do_not_disturb(&mut rows, &palette, &shared);
        });
        out.textures_delta.clear();
        let actual = shared.lock().unwrap();
        assert_eq!(changed, toggled);
        assert_eq!(actual.do_not_disturb, old ^ toggled);
        assert!(actual.toast_notifications && actual.close_to_tray);
    }
}

#[cfg(test)]
#[test]
fn steam_skin_detection_defaults_to_aurora_and_toggles_cleanly() {
    use super::steam_skin_switch::ActiveSkin;
    let ctx = egui::Context::default();
    assert!(!is_steam_skin(&ctx));
    ctx.data_mut(|d| d.insert_temp(Id::unique("aurora_active_skin"), ActiveSkin::AuroraDefault));
    assert!(!is_steam_skin(&ctx));
    ctx.data_mut(|d| d.insert_temp(Id::unique("aurora_active_skin"), ActiveSkin::SteamGameMode));
    assert!(is_steam_skin(&ctx));
}

#[cfg(test)]
#[test]
fn steam_qam_rail_navigates_all_tabs_including_help_and_queues_nav_sounds() {
    let mut drawer = QuickAccess::new(0.0, Section::System);
    drawer.steam_mode = true;
    drawer.tabs = SECTIONS;
    assert_eq!(drawer.active_steam_tab(), SteamRailTab::Settings);

    // RB moves Settings -> Performance -> Help, queuing TabSwitch sound.
    drawer.input(&[(Press::Rb, false)], 1.0);
    assert_eq!(drawer.active_steam_tab(), SteamRailTab::Performance);
    assert_eq!(drawer.pending_sound, Some(Cue::TabSwitch));
    drawer.pending_sound = None;

    drawer.input(&[(Press::Rb, false)], 2.0);
    assert_eq!(drawer.active_steam_tab(), SteamRailTab::Help);
    assert!(drawer.help_active);
    assert_eq!(drawer.pending_sound, Some(Cue::TabSwitch));

    // Vertical Up/Down on the right icon rail steps between rail tabs when a rail tab is focused.
    drawer.help_state.focus.current = Some(qa_help_tab_id());
    drawer.input(&[(Press::Move(Dir::Up), false)], 3.0);
    assert_eq!(drawer.active_steam_tab(), SteamRailTab::Performance);
    assert!(!drawer.help_active);
    assert_eq!(
        drawer.sections[Section::Performance.index()].focus.current,
        Some(qa_tab_id(Section::Performance))
    );

    // Closing queues Back sound.
    drawer.input(&[(Press::B, false)], 4.0);
    assert!(drawer.closing.is_some());
    assert_eq!(drawer.pending_sound, Some(Cue::Back));
}

#[cfg(test)]
#[test]
fn initial_focus_candidates_prioritize_running_game_and_cover_all_sections() {
    let running = initial_focus_candidates(Section::System, false, Some(570));
    assert_eq!(running.first().copied(), Some(Id::unique(("bp-qa-view", 570u32))));

    let help = initial_focus_candidates(Section::System, true, None);
    assert_eq!(help.first().copied(), Some(qa_id("help-chord-0")));

    let perf = initial_focus_candidates(Section::Performance, false, None);
    assert!(perf.contains(&qa_id("overlay-enabled")));
    assert!(perf.contains(&qa_id("display-color-preset")));
}

#[cfg(test)]
#[test]
fn friend_rows_cache_sorts_in_game_and_unread_without_rebuilding_on_unchanged_state() {
    let mut state = client::State::default();
    let online_id = 76561197960265731u64;
    let ingame_id = 76561197960265732u64;
    let offline_id = 76561197960265733u64;
    for id in [online_id, ingame_id, offline_id] {
        state.friends.insert(id, model::Relationship::Friend);
    }
    state.personas.insert(
        online_id,
        model::Persona { steam_id: online_id, state: PersonaState::Online, ..Default::default() },
    );
    state.personas.insert(
        ingame_id,
        model::Persona { steam_id: ingame_id, state: PersonaState::Online, game_app_id: Some(570), ..Default::default() },
    );
    state.personas.insert(
        offline_id,
        model::Persona { steam_id: offline_id, state: PersonaState::Offline, ..Default::default() },
    );

    let mut cache = FriendRowsCache::default();
    assert_eq!(cache.sync(&state), &[ingame_id, online_id]);
    let fp1 = cache.fingerprint;
    // Second call on unchanged state keeps identical fingerprint and order.
    assert_eq!(cache.sync(&state), &[ingame_id, online_id]);
    assert_eq!(cache.fingerprint, fp1);

    // Unread message invalidates fingerprint cleanly.
    state.unread.insert(online_id, 3);
    let _ = cache.sync(&state);
    assert_ne!(cache.fingerprint, fp1);
}

#[cfg(test)]
#[test]
fn s04_10_perf_profile_app_falls_back_to_game_detail_and_manage_pages() {
    // Running game takes priority over any viewed page.
    assert_eq!(perf_profile_app(Some(570), &Page::Game(730)), Some(570));
    // When no game is running, Game Detail and Game Manage pages expose per-game profile.
    assert_eq!(perf_profile_app(None, &Page::Game(730)), Some(730));
    assert_eq!(perf_profile_app(None, &Page::GameManage(1091500)), Some(1091500));
    // Non-game pages stay on the global profile.
    assert_eq!(perf_profile_app(None, &Page::Notifications), None);
    assert_eq!(perf_profile_app(None, &Page::Tab(Tab::Home)), None);
}

#[cfg(test)]
#[test]
fn toggling_night_mode_preserves_use_schedule_flag() {
    let mut cfg = NightModeConfig {
        enabled: false,
        use_schedule: true,
        ..NightModeConfig::default()
    };
    toggle_night_mode(&mut cfg);
    assert!(cfg.enabled);
    assert!(cfg.use_schedule, "toggling Night Mode on must preserve use_schedule");

    toggle_night_mode(&mut cfg);
    assert!(!cfg.enabled);
    assert!(cfg.use_schedule, "toggling Night Mode off must preserve use_schedule");
}

#[cfg(test)]
#[test]
fn odin_refresh_and_armada_commands_never_emit_forbidden_npu_writes() {
    for rate in [OdinRefreshRate::Hz60, OdinRefreshRate::Hz120] {
        let cmd = panel_refresh::build_odin3_sway_mode_cmd(rate);
        assert!(cmd.contains("DSI-1"));
        assert!(!cmd.contains("/run/vela-npu/power"));
    }
    for profile in super::system::armada_power::ArmadaPowerProfile::ALL {
        let cmd = perf_profile::build_armada_profile_command(profile).unwrap();
        assert!(!cmd.program.contains("/run/vela-npu/power"));
        assert!(cmd.args.iter().all(|a| !a.contains("/run/vela-npu/power")));
    }
}

#[cfg(test)]
#[test]
fn steam_qam_banner_top_gives_12s_clearance_below_header() {
    let s = 2.07_f32;
    let tabs_bottom = 120.0;
    let pane_bottom = 1080.0;
    let steam_top = qam_banner_top(tabs_bottom, pane_bottom, s, true);
    let aurora_top = qam_banner_top(tabs_bottom, pane_bottom, s, false);
    assert!((steam_top - (tabs_bottom + 12.0 * s)).abs() < 1e-3);
    assert!((aurora_top - (tabs_bottom + 24.0 * s)).abs() < 1e-3);
    assert_eq!(qam_banner_top(1070.0, 1080.0, s, true), 1080.0);
}

#[cfg(test)]
#[test]
fn steam_qam_footer_reserves_40px_floor_only_for_ingame_drawer_while_launcher_and_aurora_use_16px() {
    // SteamGameMode in-game Drawer reserves >= 40px clearance above the in-game footer strip.
    let drawer_h = qam_footer_height(600.0, 1.0, true);
    assert!(drawer_h >= 40.0, "SteamGameMode Drawer QAM footer clearance must be >= 40px, got {drawer_h}");

    // SteamGameMode Launcher (drawer_screen already stops above global footer) and AuroraDefault
    // both use only the clean 16.0 * s scroll-breathing margin.
    let launcher_h = qam_footer_height(600.0, 1.0, false);
    assert!((launcher_h - 16.0).abs() < 1e-3, "Launcher / AuroraDefault QAM footer inset must stay at 16px");
    let launcher_scaled_h = qam_footer_height(900.0, 1.5, false);
    assert!((launcher_scaled_h - 24.0).abs() < 1e-3, "Launcher / AuroraDefault QAM footer inset must scale at 16 * s");
}

#[cfg(test)]
#[test]
fn steam_qam_rail_clamps_above_ingame_drawer_footer_and_reaches_panel_bottom_on_launcher() {
    for (screen_size, s) in [
        (vec2(1280.0, 720.0), 0.67_f32),
        (vec2(1280.0, 720.0), 1.0_f32),
        (vec2(1920.0, 1080.0), 1.5_f32),
    ] {
        let panel_w = (steam_skin_panels::QAM_TOTAL_WIDTH * s).min(screen_size.x * 0.90);
        let panel = Rect::from_min_size(pos2(screen_size.x - panel_w, 0.0), vec2(panel_w, screen_size.y));
        let header_h = steam_skin_panels::QAM_HEADER_HEIGHT * s;

        // Launcher (`reserve_ingame_footer_clearance = false`): rail reaches panel.bottom() flush
        // above the global contextual footer, while content viewport keeps only 16.0 * s inset.
        let launcher_footer_h = qam_footer_height((panel.height() - header_h).max(0.0), s, false);
        assert!(
            (launcher_footer_h - (16.0 * s).min(((panel.height() - header_h).max(0.0) * 0.1).max(0.0))).abs() < 1e-3
        );
        let launcher_rail = qam_rail_slots_rect(panel, s, false);
        assert!(
            (launcher_rail.bottom() - panel.bottom()).abs() < 1e-3,
            "Launcher rail must reach panel.bottom() flush above global footer"
        );
        let launcher_slots = steam_skin_panels::compute_qam_live_rail_slots(launcher_rail, 6, s);
        assert_eq!(launcher_slots.len(), 6);
        for slot in &launcher_slots {
            assert!(slot.rect.bottom() <= panel.bottom() + 1e-3);
        }

        // In-game Drawer (`reserve_ingame_footer_clearance = true`): reserves >= 40px clearance
        // and keeps all 6 right-rail slots strictly above the in-game footer hint strip.
        let drawer_footer_h = qam_footer_height((panel.height() - header_h).max(0.0), s, true);
        assert!(drawer_footer_h >= 40.0);
        let footer_top = panel.bottom() - drawer_footer_h;
        let drawer_rail = qam_rail_slots_rect(panel, s, true);
        assert!(drawer_rail.bottom() <= footer_top + 1e-3);
        let drawer_slots = steam_skin_panels::compute_qam_live_rail_slots(drawer_rail, 6, s);
        assert_eq!(drawer_slots.len(), 6);
        for slot in &drawer_slots {
            assert!(slot.rect.bottom() <= footer_top + 1e-3);
        }
    }
}

#[cfg(test)]
#[test]
fn steam_qam_horizontal_nav_routes_non_sliders_to_rail_and_preserves_sliders() {
    let slider_id = qa_id("volume");
    let button_id = qa_id("settings");
    let rail_tab = SteamRailTab::Performance.tab_id();

    // SteamGameMode on steppable slider: Left/Right steps value, never leaves row.
    assert_eq!(
        resolve_qam_horizontal_nav(true, Some(Dir::Left), Some(slider_id), true, rail_tab),
        (None, -1, None)
    );
    assert_eq!(
        resolve_qam_horizontal_nav(true, Some(Dir::Right), Some(slider_id), true, rail_tab),
        (None, 1, None)
    );

    // SteamGameMode on non-slider row (button/toggle/header): Right moves to active right-rail tab.
    assert_eq!(
        resolve_qam_horizontal_nav(true, Some(Dir::Right), Some(button_id), false, rail_tab),
        (None, 0, Some(rail_tab))
    );

    // SteamGameMode on right-rail tab: Left navigates back into content pane, Right stays put.
    assert_eq!(
        resolve_qam_horizontal_nav(true, Some(Dir::Left), Some(rail_tab), false, rail_tab),
        (Some(Dir::Left), 0, None)
    );
    assert_eq!(
        resolve_qam_horizontal_nav(true, Some(Dir::Right), Some(rail_tab), false, rail_tab),
        (None, 0, None)
    );

    // AuroraDefault preserves legacy horizontal step routing verbatim.
    assert_eq!(
        resolve_qam_horizontal_nav(false, Some(Dir::Left), Some(button_id), false, rail_tab),
        (None, -1, None)
    );
    assert_eq!(
        resolve_qam_horizontal_nav(false, Some(Dir::Right), Some(button_id), false, rail_tab),
        (None, 1, None)
    );
}

#[cfg(test)]
#[test]
fn steam_drawer_theme_overrides_light_theme_tokens_without_mutating_base() {
    let light = Theme::daylight();
    let snapshot = light.clone();
    let palette = SteamSkinPalette::steam_deck_dark();
    let themed = steam_drawer_theme(&light, &palette);
    assert_eq!(light, snapshot);
    assert!(themed.dark);
    assert_eq!(themed.bg, palette.qam_panel_bg);
    assert_eq!(themed.text, palette.text_primary);
    assert_eq!(themed.text_dim, palette.text_secondary);
    assert_eq!(themed.text_faint, palette.text_section);
}

#[cfg(test)]
#[test]
fn p1_04_steam_qam_right_rail_vertical_nav_and_content_return() {
    let ctx = egui::Context::default();
    let screen = Rect::from_min_max(pos2(0.0, 0.0), pos2(440.0, 720.0));
    let close_id = qa_id("close");
    let content_top = qa_id("row-wifi");
    let content_bottom = qa_id("row-bluetooth");
    let rail_tabs = [
        SteamRailTab::Notifications.tab_id(),
        SteamRailTab::Friends.tab_id(),
        SteamRailTab::Settings.tab_id(),
        SteamRailTab::Performance.tab_id(),
        SteamRailTab::Help.tab_id(),
    ];
    let active_tab = SteamRailTab::Settings.tab_id();

    let mut focus = Focus::default();
    let step_frame = |focus: &mut Focus, dir: Option<Dir>, include_content: bool| -> Option<Id> {
        let mut out = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(screen),
                time: Some(1.0),
                ..Default::default()
            },
            |ui| {
                let prev_focus = focus.current;
                let prev_is_steppable = prev_focus.is_some_and(|id| focus.was_steppable(id));
                let available_tab = prev_focus
                    .filter(|id| is_qa_tab(*id))
                    .unwrap_or(active_tab);
                let (nav, _horizontal, direct_rail_target) = resolve_qam_horizontal_nav(
                    true,
                    dir,
                    prev_focus,
                    prev_is_steppable,
                    active_tab,
                );
                focus.begin_drawer(
                    ui,
                    nav,
                    false,
                    |id| qam_drawer_skip(id, false, true, prev_focus, available_tab),
                    false,
                );
                if let Some(target) = direct_rail_target {
                    focus.current = Some(target);
                    focus.by_pointer = false;
                    focus.moved = true;
                } else if nav == Some(Dir::Left)
                    && prev_focus.is_some_and(is_qa_tab)
                    && focus.current.is_some_and(is_qa_tab)
                {
                    focus.current = Some(close_id);
                    focus.by_pointer = false;
                    focus.moved = true;
                }

                // Register right-rail tabs first (matching draw_steam_header_and_rail order)
                // followed by content pane controls.
                for (idx, tab_id) in rail_tabs.iter().enumerate() {
                    focus.item(
                        ui,
                        *tab_id,
                        Rect::from_min_size(pos2(380.0, 64.0 + idx as f32 * 56.0), vec2(48.0, 48.0)),
                        screen,
                        Place::Bar,
                    );
                }
                if include_content {
                    focus.item(
                        ui,
                        content_top,
                        Rect::from_min_size(pos2(16.0, 80.0), vec2(320.0, 48.0)),
                        screen,
                        Place::Page,
                    );
                    focus.item(
                        ui,
                        content_bottom,
                        Rect::from_min_size(pos2(16.0, 144.0), vec2(320.0, 48.0)),
                        screen,
                        Place::Page,
                    );
                }
            },
        );
        out.textures_delta.clear();
        focus.current
    };

    // Prime frame 0 to populate `focus.last`, then frame 1 selects initial content focus (never rail).
    step_frame(&mut focus, None, true);
    assert_eq!(
        step_frame(&mut focus, None, true),
        Some(content_top),
        "initial Steam QAM focus must select content pane, never right rail"
    );

    // D-pad Right on non-steppable content row moves to active right-rail tab.
    assert_eq!(step_frame(&mut focus, Some(Dir::Right), true), Some(active_tab));

    // D-pad Down/Up on right rail must step strictly between rail icons without ejecting to content.
    assert_eq!(
        step_frame(&mut focus, Some(Dir::Down), true),
        Some(SteamRailTab::Performance.tab_id())
    );
    assert_eq!(
        step_frame(&mut focus, Some(Dir::Down), true),
        Some(SteamRailTab::Help.tab_id())
    );
    assert_eq!(
        step_frame(&mut focus, Some(Dir::Up), true),
        Some(SteamRailTab::Performance.tab_id())
    );
    assert_eq!(
        step_frame(&mut focus, Some(Dir::Up), true),
        Some(SteamRailTab::Settings.tab_id())
    );

    // D-pad Left from right rail returns cleanly to content pane.
    let returned = step_frame(&mut focus, Some(Dir::Left), true);
    assert!(
        returned == Some(content_top) || returned == Some(content_bottom),
        "D-pad Left from rail must return to content pane, got {returned:?}"
    );

    // On an empty tab (no content items), D-pad Left from rail falls back to qa_id("close").
    focus.current = Some(active_tab);
    step_frame(&mut focus, None, false);
    assert_eq!(step_frame(&mut focus, Some(Dir::Left), false), Some(close_id));
}
