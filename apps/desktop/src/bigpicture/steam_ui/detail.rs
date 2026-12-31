//! SteamOS Game Mode 1:1 Game Detail screen (`sp.js` `mod 20297` / `mod 4527` /
//! `mod 96821` / `mod 44658` / `mod 89980`).
//!
//! Empirical Odin 3 / Steam Deck specifications enforced here:
//! - Full-bleed `406px` max Hero (`clamp(336px, 80px + 20vw, 406px)`) extending
//!   directly behind the transparent scroll-fading `40px` Top Bar, layered with
//!   the `75px` `.TopGradient`, smooth bottom blend into `#0e141b`, and publisher-positioned
//!   transparent `library_logo.png` (bold `#ffffff` title fallback when unloaded).
//! - **Strictly ONE horizontal Action Row** (`.PlaySection` / `.ActionRow`):
//!   - Left `218×48px` primary CTA (installed Play solid green on focus, translucent
//!     neutral at rest; `Install`/`Update` blue gradient; download progress;
//!     running `Resume` + `48×48px` red Stop
//!     square, or Soundtrack-safe `Browse files` / `Store Page`).
//!   - Middle inline metadata (`STEAM CLOUD`, `LAST PLAYED`, `PLAY TIME`, optional
//!     `ACHIEVEMENTS`) on the same row (`gap: 20px`).
//!   - Right `48×48px` icon-only squares (`[Controller, Gear]` for games;
//!     `[Favorite, Gear]` for soundtracks) — zero Aurora 2-row 8–9 button wall,
//!     zero `"Launch preview"` / `"Refresh launch preview without starting"` box.
//! - Official lower 4-tab strip (`Activity`, `Your stuff`, `Community`, `Game Info`)
//!   when pinned, flanked by edge vector `[LB]`/`[RB]` badges and switchable via `Frame::{lb, rb}`.
//! - Strict Soundtrack safety: Soundtracks never expose `Play`, `Install`,
//!   `Uninstall`, `Controller`, `Compatibility`, or `Properties`.

use egui::{
    Align2, Color32, CornerRadius, Id, Painter, Pos2, Rect, Stroke, StrokeKind, Ui, pos2, vec2,
};
use crate::app::SteamApp;
use crate::builtin::achievement_summary::{
    PERFECT_GAME_BADGE_EN, PERFECT_GAME_BADGE_ZH, achievement_rarity_number,
    achievement_unlock_date, completion_stats, model_global_percent,
    ordered_disclosed_achievements,
};
use crate::builtin::store::{StoreShot, StoreShotFeed};
use i18n::t;
use model::{AppId, LibraryLogoAnchor, SteamId, art};
use model::detail_social::{AppUserNewsEvent, AppUserNewsKind};
use std::{
    path::Path,
    time::{Duration, Instant},
};
use ui::{icons, widgets as w};

use super::super::identity::{FamilyDetail, FamilyRecheck, FamilyRemedy};
use super::super::paint::{self, GlyphFamily};
use super::super::screens::{self as game_notes, GameNotesRead, GameNotesSnapshot, private_ui_id};
use super::super::steam_skin::{SpMetrics, SpPalette, SpTypography};
use super::super::system::display_ergonomics::ViewScalePreference;
use super::super::{BigPicture, DEFAULT_HEADER_BG_OPACITY, Frame, Page};
pub(crate) use super::detail_body_paint::GameDetailHeroLayout;
pub(in crate::bigpicture) use super::detail_body_paint::activity_compose_rects;
use super::detail_body_paint::{
    detail_cover_uv, detail_hero_edge_shade, detail_hero_layout_golden, detail_hero_layout_scoped,
    detail_reference_scale, paint_detail_activity_date_header,
    detail_news_label_layout, detail_news_visible_hit, detail_news_wrapped_galley, paint_detail_news_label_row,
    paint_detail_activity_event_surface, paint_detail_canvas, paint_detail_hero_veil,
    paint_detail_icon_face, paint_detail_installed_play_face, paint_detail_logo,
    paint_detail_playbar_background, DetailPlayBarSurface,
    paint_detail_hero_art, detail_sample_wash, paint_detail_sampled_wash, DetailWash,
    detail_blur_reflection_rect, paint_detail_reflected_body, detail_activity_body_area,
    paint_detail_activity_friends, paint_detail_stock_friends_heading, DetailFriendCard,
    DetailFriendSectionText, STATS_GAP_PX, DETAIL_BODY_WASH_COLUMNS,
    DETAIL_BLUR_MAX_BYTES, DETAIL_BLUR_MAX_HEIGHT, DETAIL_BLUR_MAX_WIDTH,
    detail_blur_dimensions_allowed, paint_detail_soundtrack_notice,
};
#[cfg(test)]
use super::detail_body_paint::{DETAIL_PLAY_IDLE_FACE, detail_friend_card_rects, paint_detail_blur_reflection};
use super::primitives::{self, SpButtonKind, SpTabAddon, SpTabItem};
#[path = "detail_qa_tool.rs"]
mod qa_tool_detail;
#[path = "detail_status_thread.rs"]
mod status_thread;
#[path = "thread_action_card.rs"]
pub(in crate::bigpicture) mod thread_action_card;


#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
pub(in crate::bigpicture) const DETAIL_ENTRY_ROUTE: &str = "bp-native-detail-launch-entry";

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
#[derive(Clone)]
struct DetailEntryPage {
    id: AppId, epoch: u64, owner: SteamId, login: u64,
    choices: Vec<(String, client::LaunchArgs)>,
    painted: Vec<(usize, Rect)>, frame: Option<u64>, press: Option<(usize,Rect)>,
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
fn detail_entry_key(ui: &Ui) -> Id { Id::unique(("bp-detail-entry-page", ui.ctx().viewport_id())) }

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
pub(in crate::bigpicture) fn open_entry_page(
    bp: &mut BigPicture, ui: &Ui, f: &Frame<'_>, id: AppId, choices: Vec<(String, client::LaunchArgs)>,
) {
    if choices.len() < 2 || bp.page() != Page::Game(id) { return; }
    // Ordinary navigation owns physical B/Esc and remembers the true opener.
    bp.focus.current = Some(detail_play_id(id));
    let route = Page::Embedded(DETAIL_ENTRY_ROUTE.into(), None);
    bp.open(route.clone(), f.now);
    if bp.page() != route { return; }
    let page = DetailEntryPage { id, epoch: bp.page_focus_epoch, owner: f.app.state.steam_id,
        login: f.app.state.launch_epoch, choices, painted: Vec::new(), frame: None, press: None };
    let key = detail_entry_key(ui);
    ui.ctx().data_mut(|d| d.insert_temp(key, page));
    ui.ctx().request_repaint();
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn entry_row_accepts(previous: Option<u64>, frame: u64, live: bool, visible: bool,
    same_rect: bool, activated: bool, contact_matches: bool) -> bool {
    live && visible && same_rect && activated && contact_matches &&
        previous.and_then(|n| n.checked_add(1)) == Some(frame)
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn entry_after_back<T>(dismissed: bool, same_parent: bool, selected: Option<T>) -> Option<T> {
    if !dismissed && same_parent { selected } else { None }
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
pub(in crate::bigpicture) fn entry_page(bp: &mut BigPicture, ui: &Ui, f: &mut Frame<'_>, top: f32) -> f32 {
    use super::super::{paint::Kind, screens};
    let key = detail_entry_key(ui);
    let cached = ui.ctx().data(|d| d.get_temp::<DetailEntryPage>(key));
    let current = cached.filter(|p| p.epoch == bp.page_focus_epoch && p.owner == f.app.state.steam_id
        && p.login == f.app.state.launch_epoch && p.owner != 0 && p.login != 0
        && bp.stack.iter().rev().nth(1) == Some(&Page::Game(p.id))
        && f.app.state.phase == client::state::Phase::LoggedIn);
    let base = bp.is_steam_skin() && !bp.in_game() && !f.app.demo && !f.app.exiting
        && detail_retry_input(bp, ui, f) && !bp.pin_modal_open() && !bp.is_lock_screen_active()
        && !bp.launch_modal_owns_input() && !bp.cloud_conflict.is_open() && !f.app.overlay.is_visible()
        && super::super::handoff::focused(ui.ctx()) && ui.ctx().current_pass_index() == 0 && !ui.ctx().will_discard();
    let mut y = top + 18.0 * f.s;
    let left = f.view.left() + f.pad;
    screens::heading(ui, f, &mut y, t!("Launch options"));
    let clip = f.view.intersect(ui.clip_rect()).intersect(ui.ctx().content_rect());
    let frame = ui.ctx().cumulative_frame_nr();
    let mut pick = None;
    let mut dismissed = false;
    if let Some(mut page) = current {
        let prior = std::mem::take(&mut page.painted);
        let press_pos = ui.input(|input| input.events.iter().find_map(|e| match e {
            egui::Event::PointerButton { pos,button:egui::PointerButton::Primary,pressed:true,.. } => Some(*pos),
            _ => None,
        }));
        if !base || press_pos.is_some() { page.press = None; }
        for (i, (name, _)) in page.choices.iter().enumerate() {
            let row = Id::unique(("detail-entry", page.epoch, i));
            if i == 0 { bp.preferred = Some(row); }
            // Never leak executable paths/arguments; ordinal distinguishes
            // duplicate descriptions. The ordinal is not sent to the planner.
            let mut label = if name.is_empty() { format!("{}. {}", i + 1, t!("Play")) }
                else { format!("{}. {}", i + 1, name) };
            let available = (f.view.width() - 2.0 * f.pad).max(0.0);
            while label.chars().count() > 3 && paint::pill_width(ui,false,&label,f.s) > available { label.pop(); }
            let (rect, hit) = screens::button(bp, ui, f, row, pos2(left, y), 0.0, None, &label, Kind::Secondary, None);
            let visible = clip.contains_rect(rect);
            if base && visible { page.painted.push((i,rect)); }
            if base && visible && prior.contains(&(i,rect)) &&
                press_pos.is_some_and(|p| rect.contains(p)) {
                page.press = Some((i,rect));
            }
            let click = hit.response.as_ref().is_some_and(|r| r.clicked());
            let contact_matches = !click || (page.press == Some((i,rect)) &&
                ui.input(|input| input.pointer.interact_pos().is_some_and(|p| rect.contains(p))));
            if pick.is_none() && entry_row_accepts(page.frame,frame,base,visible,
                prior.contains(&(i,rect)),hit.activated,contact_matches) {
                pick = Some(i);
            }
            y += 76.0 * f.s;
        }
        if !ui.input(|input| input.pointer.primary_down()) ||
            page.press.is_some_and(|p| !page.painted.contains(&p)) { page.press = None; }
        page.frame = base.then_some(frame);
        let back_id = Id::unique(("detail-entry-back",page.epoch));
        let (rect, back) = screens::button(bp,ui,f,back_id,pos2(left,y),0.0,None,t!("Back"),Kind::Secondary,None);
        if base && back.activated && clip.contains_rect(rect) { dismissed = true; }
        if dismissed || pick.is_some() {
            ui.ctx().data_mut(|d| d.remove::<DetailEntryPage>(key));
            bp.back(f.now);
            let same_parent = bp.page() == Page::Game(page.id);
            if same_parent { bp.focus.current = Some(detail_play_id(page.id)); }
            if let Some(i) = entry_after_back(dismissed,same_parent,pick) {
                let (_, receipt) = page.choices.remove(i);
                screens::submit_detail_entry(bp,ui,f,page.id,receipt);
            }
            ui.ctx().request_repaint();
        } else {
            ui.ctx().data_mut(|d| d.insert_temp(key,page));
        }
    } else {
        // An empty, externally named, expired, or switched-owner route never
        // opens an entry, dispatches, silently chooses row zero, or reads disk.
        ui.ctx().data_mut(|d| d.remove::<DetailEntryPage>(key));
        let back = Id::unique(("detail-entry-empty",bp.page_focus_epoch));
        let (rect, hit) = screens::button(bp,ui,f,back,
            pos2(left,y), 0.0,None,t!("Back"),Kind::Secondary,None);
        if base && hit.activated && clip.contains_rect(rect) { bp.back(f.now); }
    }
    y - top + 90.0 * f.s
}

const HEADER_FADE_SCROLL_PX: f32 = 140.0;
// ---------- Official Lower 4-Tab Enumeration ----------

/// Official SteamOS Game Detail lower 4 tabs (`sp.js` `Je()` exact order).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub(crate) enum DetailTab {
    #[default]
    Activity,
    YourStuff,
    Community,
    GameInfo,
}

impl DetailTab {
    pub(crate) const ALL: [Self; 4] = [
        Self::Activity,
        Self::YourStuff,
        Self::Community,
        Self::GameInfo,
    ];

    pub(crate) const fn index(self) -> usize {
        match self {
            Self::Activity => 0,
            Self::YourStuff => 1,
            Self::Community => 2,
            Self::GameInfo => 3,
        }
    }

    pub(crate) const fn from_index(idx: usize) -> Self {
        match idx % 4 {
            0 => Self::Activity,
            1 => Self::YourStuff,
            2 => Self::Community,
            _ => Self::GameInfo,
        }
    }

    pub(crate) const fn step(self, delta: isize) -> Self {
        let len = Self::ALL.len() as isize;
        let next = (self.index() as isize + delta).rem_euclid(len) as usize;
        Self::from_index(next)
    }

    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Activity => t!("Activity"),
            Self::YourStuff => t!("Your stuff"),
            Self::Community => t!("Community"),
            Self::GameInfo => t!("Game Info"),
        }
    }

    pub(in crate::bigpicture) fn reader_selection(self)->super::super::focus::reader::DetailSelection{
        use super::super::focus::reader::DetailSelection as T;
        match self {
            Self::Activity=>T::Activity,
            Self::YourStuff=>T::YourStuff,
            Self::Community=>T::Community,
            Self::GameInfo=>T::GameInfo,
        }
    }

    pub(crate) fn official_label(self) -> String {
        self.reader_selection().label()
    }

    pub(crate) fn id(self) -> Id {
        match self {
            Self::Activity => Id::unique("bp-steam-detail-tab-activity"),
            Self::YourStuff => Id::unique("bp-steam-detail-tab-your-stuff"),
            Self::Community => Id::unique("bp-steam-detail-tab-community"),
            Self::GameInfo => Id::unique("bp-steam-detail-tab-game-info"),
        }
    }
}

// ---------- Read-Only Presentation View-Models ----------

/// Primary CTA mode for the left `218×48px` Game Detail button.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum PrimaryCtaKind {
    Play,
    Install,
    Update,
    Downloading { progress: f32, label: String },
    /// In the actual download queue: clock, never a misleading zero-percent bar.
    Queued,
    /// Actual preparing-to-launch state, preserving the existing cancel gate.
    Launching { label: String, cancelable: bool },
    /// Non-progress operations (e.g. sync, uninstall, held failure).
    Status { label: String, icon: &'static str },
    Running { can_resume: bool },
    /// The current instance has a real actor Closing receipt, not merely a submitted request.
    Exiting { label: String },
    /// Another game is active; this is that game's menu, not this game's Stop.
    CurrentGameMenu,
    /// Soundtracks strictly expose `Browse files` (or `Store Page` if not downloaded).
    SoundtrackBrowse { downloaded: bool },
}

/// Compatibility badge summary attached to the `Game Info` tab.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DetailCompatBadge {
    Verified,
    Playable,
    Unsupported,
    Unknown,
}

impl DetailCompatBadge {
    fn meta(self) -> (&'static str, &'static str, Color32) {
        match self {
            Self::Verified => (icons::CHECK, t!("Deck Verified"), SpPalette::PLAY_GREEN),
            Self::Playable => (icons::INFO, t!("Deck Playable"), SpPalette::AMBER),
            Self::Unsupported => (icons::WARNING, t!("Unsupported"), SpPalette::DESTRUCTIVE_RED),
            Self::Unknown => (icons::QUESTION, t!("Unknown"), SpPalette::GREYNEUTRAL_11),
        }
    }
}

/// Compact activity / news item rendered inside `DetailTab::Activity`.
#[derive(Clone, Debug)]
pub(crate) struct DetailActivityItem {
    pub title: String,
    pub subtitle: String,
    pub open_news_index: Option<usize>,
    /// Current visit/source/GID-derived identity, never current row ordinal.
    pub news_focus: Option<Id>,
    /// Timestamp from that same publisher event, never another cached ordinal lookup.
    pub event_time: Option<u64>,
    /// Publisher-provided art from the very same event, never a captured UI.
    pub image: Option<String>,
}

impl DetailActivityItem {
    fn news_focus_id(&self, _app: AppId, _ordinal: usize) -> Option<Id> {
        if self.news_focus.is_some() { return self.news_focus; }
        // Historical anonymous renderer fixtures have no network GID.
        #[cfg(test)]
        return Some(Id::unique(("bp-steam-detail-activity-post", _app, _ordinal)));
        #[cfg(not(test))]
        return None;
    }
}

/// Compact friend-playing entry rendered inside `DetailTab::Activity`.
#[derive(Clone, Debug)]
pub(crate) struct DetailFriendPlaying {
    pub name: String,
    pub in_game_now: bool,
    pub avatar: Option<String>,
}


#[derive(Clone, Debug)]
struct Re5Friend {
    steam_id: SteamId,
    name: String,
    avatar: Option<String>,
    recent_minutes: u64,
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
struct DetailActivityTarget {
    actor: SteamId,
    event: Id,
}

impl DetailActivityTarget {
    fn from_event(event: &AppUserNewsEvent) -> Self {
        // Steam does not supply a row ID. Use typed event identity, never the
        // displayed nickname, app title, locale string, sort index or avatar.
        let payload = match &event.kind {
            AppUserNewsKind::AchievementUnlocked(names) => Some(Id::new(names)),
            AppUserNewsKind::UserStatus(text) => Some(Id::new(text)),
            _ => None,
        };
        Self {
            actor: event.actor,
            event: Id::new((event.app_id, event.actor, event.time, std::mem::discriminant(&event.kind), payload)),
        }
    }
}

struct Re5Activity {
    target: DetailActivityTarget,
    item: DetailActivityItem,
    time: u64,
    avatar: Option<String>,
    // UTF-8 boundary at the actual localized game-name argument.
    inline_game_at: Option<usize>,
    user_status: bool,
    comments_snapshot: Option<u64>,
    comments_source_known: bool,
}

#[derive(Default)]
struct Re5Social {
    friends_read: Option<ActivityReadView>,
    in_game: Vec<DetailFriendPlaying>,
    recent: Vec<Re5Friend>,
    previous: Vec<Re5Friend>,
    wishlist: Vec<Re5Friend>,
    activity: Vec<Re5Activity>,

    game_icon: Option<String>,
    software: bool,
}

fn detail_language() -> &'static str {
    client::ipc::preferred_steam_ui_language().unwrap_or_else(|| i18n::language().steam_name())
}

/// A local draft and every UI intent are bound to the actual account, login,
/// selected surface and page visit. Only the reviewed text reaches the client.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) struct StatusScope {
    pub(crate) owner: SteamId,
    pub(crate) login: u64,
    pub(crate) app_id: Option<AppId>,
    pub(crate) visit: u64,
    pub(crate) language: &'static str,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct StatusDraftKey {
    owner: SteamId,
    login: u64,
    app_id: Option<AppId>,
    language: &'static str,
}

impl StatusScope {
    pub(crate) fn draft_key(self) -> StatusDraftKey {
        StatusDraftKey { owner: self.owner, login: self.login, app_id: self.app_id, language: self.language }
    }
}

impl StatusDraftKey {
    pub(crate) fn session(self) -> (SteamId, u64) { (self.owner, self.login) }
}

// Only text, its scalar selection and delivery uncertainty cross navigation. A page
// visit, gesture, review, or live request handle must not be rehydrated.
pub(crate) struct ParkedStatusDraft {
    text: String,
    cursor: Option<crate::bigpicture::osk::ActivityCursor>,
    uncertain: bool,
}

impl ParkedStatusDraft {
    pub(crate) fn reopen(self, scope: StatusScope, serial: u64) -> DetailStatusDraft {
        let mut draft = DetailStatusDraft::new(scope, serial);
        draft.text = self.text;
        draft.cursor = self.cursor;
        if self.uncertain {
            draft.editing = false;
            draft.feedback = StatusFeedback::Unknown;
        }
        draft
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum StatusAction { Open, Edit, Discard, Confirm }

#[derive(Clone, Copy)]
pub(crate) struct StatusIntent {
    pub(crate) scope: StatusScope,
    pub(crate) serial: u64,
    pub(crate) revision: u64,
    pub(crate) action: StatusAction,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum StatusFeedback { None, Sending, Rejected, Unknown }

pub(crate) struct DetailStatusDraft {
    pub(crate) scope: StatusScope,
    pub(crate) serial: u64,
    pub(crate) revision: u64,
    pub(crate) text: String,
    pub(crate) cursor: Option<crate::bigpicture::osk::ActivityCursor>,
    pub(crate) editing: bool,
    pub(crate) reviewed: bool,
    pub(crate) feedback: StatusFeedback,
    pub(crate) pending: Option<client::StatusPostPending>,
    pub(crate) submitted: Option<String>,
    pub(crate) reason: Option<String>,
}

impl DetailStatusDraft {
    pub(crate) const MAX_CHARS: usize = 1000;
    pub(crate) fn new(scope: StatusScope, serial: u64) -> Self {
        Self { scope, serial, revision: 0, text: String::new(), cursor: None, editing: true, reviewed: false,
            feedback: StatusFeedback::None, pending: None, submitted: None, reason: None }
    }
    pub(crate) fn submission_len(&self) -> usize { self.text.trim().chars().count() }
    pub(crate) fn valid(&self) -> bool {
        self.scope.owner != 0 && self.scope.login != 0 && self.scope.app_id != Some(0)
            && (1..=Self::MAX_CHARS).contains(&self.submission_len())
    }
    pub(crate) fn finish_edit(&mut self) -> bool {
        if !self.editing || !self.valid() { return false; }
        self.editing = false;
        self.reviewed = true;
        self.revision = self.revision.wrapping_add(1);
        true
    }
    pub(crate) fn hide_keyboard(&mut self) {
        self.editing = false;
        self.reviewed = false;
        self.revision = self.revision.wrapping_add(1);
    }
    // A disconnected composer is hidden, not discarded. A previous review
    // cannot be used after reconnect, even if the keyboard was already closed.
    // Pending delivery is uncertain; keep the original text and lock.
    pub(crate) fn suspend_for_disconnect(&mut self) -> bool {
        if self.pending.is_some() || self.feedback == StatusFeedback::Sending {
            self.editing = false;
            self.mark_unknown();
            true
        } else if self.editing || self.reviewed {
            self.hide_keyboard();
            true
        } else {
            false
        }
    }
    pub(crate) fn can_confirm(&self) -> bool {
        self.valid() && !self.editing && self.reviewed
            && self.pending.is_none() && self.feedback == StatusFeedback::None
    }
    pub(crate) fn matches(&self, intent: StatusIntent) -> bool {
        self.scope == intent.scope && self.serial == intent.serial && self.revision == intent.revision
    }
    pub(crate) fn park(self) -> Option<ParkedStatusDraft> {
        let uncertain = self.pending.is_some()
            || matches!(self.feedback, StatusFeedback::Sending | StatusFeedback::Unknown);
        // If there is a pending handle, dropping it revokes local delivery.
        // That does not prove an in-flight request did not reach Steam.
        (uncertain || !self.text.is_empty()).then(|| ParkedStatusDraft { text: self.text, cursor: if uncertain { None } else { self.cursor }, uncertain })
    }
    pub(crate) fn start_edit(&mut self, intent: StatusIntent) -> bool {
        if intent.action != StatusAction::Edit || !self.matches(intent) || self.editing
            || self.pending.is_some()
            || !matches!(self.feedback, StatusFeedback::None | StatusFeedback::Rejected) {
            return false;
        }
        self.editing = true;
        self.reviewed = false;
        self.feedback = StatusFeedback::None;
        self.reason = None;
        self.revision = self.revision.wrapping_add(1);
        true
    }
    pub(crate) fn take_reviewed_text(&mut self, intent: StatusIntent) -> Option<String> {
        if intent.action != StatusAction::Confirm || !self.matches(intent) || !self.can_confirm() {
            return None;
        }
        // Claim exactly once, before admission, even if the client cannot enqueue.
        self.reviewed = false;
        self.revision = self.revision.wrapping_add(1);
        Some(self.text.trim().to_owned())
    }
    pub(crate) fn receipt_matches(&self, current: StatusScope, issued: &client::StatusPostTicket,
        actual: &client::StatusPostTicket) -> bool {
        self.scope == current && issued == actual && actual.owner == current.owner
            && actual.launch_epoch == current.login && actual.app_id == current.app_id
            && actual.language == current.language
            && self.submitted.as_deref() == Some(self.text.as_str())
            && self.feedback == StatusFeedback::Sending && !self.editing
    }
    pub(crate) fn mark_unknown(&mut self) {
        if let Some(pending) = self.pending.take() { pending.revoke(); }
        self.submitted = None;
        self.feedback = StatusFeedback::Unknown;
        self.reason = None;
        self.reviewed = false;
        self.revision = self.revision.wrapping_add(1);
    }
}

pub(crate) fn status_editor_id(app_id:AppId)->Id {Id::unique(("re5-detail-share",app_id))}
pub(crate) fn status_scope_editor_id(app_id: Option<AppId>) -> Id {
    app_id.map(status_editor_id).unwrap_or_else(|| Id::unique("steam-home-status-editor"))
}

pub(crate) fn status_language(app: Option<AppId>) -> &'static str {
    if app.is_some() { detail_language() } else { i18n::language().steam_name() }
}

fn detail_wrapped_galley(p: &Painter, text: impl Into<String>, font: egui::FontId,
    ink: Color32, width: f32) -> std::sync::Arc<egui::Galley> {
    // The galley cache rounds wrap widths to whole points, and GUI rounding
    // allows another half point per line. Keep both inside the padded lane.
    let mut job = egui::text::LayoutJob::simple(text.into(), font, ink, width.floor().max(1.0));
    job.round_output_to_gui = false;
    job.wrap.break_anywhere = true;
    p.layout_job(job)
}

// Long reviewed text is a passive reading surface, not one impossible
// viewport-sized action. Register page stops with no pointer/A activation.
fn detail_read_slices(rect: Rect, s: f32) -> impl Iterator<Item = Rect> {
    let slice = (64.0 * s).max(paint::MIN_HIT_TARGET_PX);
    let count = if rect.is_positive() && primitives::rect_is_finite(rect) && rect.height() > 2.0 * slice {
        (rect.height() / slice).ceil() as usize
    } else { 0 };
    (0..count).map(move |i| {
        let offset = i as f32 * slice;
        Rect::from_min_size(pos2(rect.left(), rect.top() + offset),
            vec2(rect.width(), (rect.height() - offset).min(slice)))
    })
}

fn passive_detail_read_stop(bp: &mut BigPicture, ui: &Ui, id: Id, rect: Rect) {
    if bp.focus.current == Some(id) { bp.focus.take_press(); }
    if bp.focus.item(ui, id, rect, Rect::NOTHING, super::super::focus::Place::Page).focused {
        bp.focus.hide_ring();
    }
}

fn status_draft_read_id(scope: StatusScope, serial: u64, revision: u64, index: usize) -> Id {
    private_ui_id(("detail-status-draft-read", scope, serial, revision, index))
}

// A friends/feed refresh can move a stationary gamepad-focused control out
// from under the fixed tab strip. Follow only a control visible on the last
// real paint, never undo an intentional scroll or acquire a new draft/action.
#[derive(Clone, Copy)]
struct StatusRowPaint {
    frame: u64, binding: Id, clip: Rect, scroll: f32, scale: f32, visible: bool,
}

fn follow_refreshed_status_row(bp: &mut BigPicture, ui: &Ui, app: AppId, binding: Id, rect: Rect, clip: Rect) {
    let ctx = ui.ctx();
    let Some(view) = detail_reveal(ctx, &Page::Game(app), bp.page_focus_epoch) else { return; };
    if ctx.current_pass_index() != 0 || ctx.will_discard() { return; }
    let clip = clip.intersect(ui.clip_rect());
    let now = StatusRowPaint { frame: ctx.cumulative_frame_nr(), binding, clip,
        scroll: view.painted_scroll, scale: view.scale, visible: clip.contains_rect(rect) };
    let key = private_ui_id(("detail-focused-status-row-paint", ctx.viewport_id()));
    let displaced = ctx.data_mut(|d| {
        let previous = d.get_temp::<StatusRowPaint>(key);
        d.insert_temp(key, now);
        previous.is_some_and(|p| p.frame.checked_add(1) == Some(now.frame)
            && p.binding == now.binding && p.clip == now.clip && p.scale == now.scale
            && p.scroll == now.scroll && p.visible && !now.visible)
    });
    if displaced && ui.input(|i| i.smooth_scroll_delta.y == 0.0 && !i.pointer.any_down()
        && !i.pointer.any_pressed() && !i.pointer.any_released()) {
        // The root's existing DetailReveal measures and clamps this exact row.
        // This requests scrolling only; it never creates an activation.
        bp.focus.moved = true;
    }
}

/// Both surfaces render the same native draft/preview. Post is a separate row
/// below the full wrapped body, never the OSK submit key or the edit row.
/// Prior visible geometry and the non-content scope/revision bind every press.
pub(crate) fn draw_status_composer(
    bp: &mut BigPicture, ui: &Ui, area: Rect, clip: Rect, app_id: Option<AppId>,
    scope: Option<StatusScope>, entry_label: &str, s: f32,
) -> (f32, bool) {
    draw_status_composer_scoped(bp, ui, area, clip, app_id, scope, entry_label, s, true)
}

#[allow(clippy::too_many_arguments)]
fn draw_status_composer_scoped(
    bp: &mut BigPicture, ui: &Ui, area: Rect, clip: Rect, app_id: Option<AppId>,
    scope: Option<StatusScope>, entry_label: &str, s: f32, interactive: bool,
) -> (f32, bool) {
    let left = area.left();
    let width = area.width();
    let p = ui.painter().with_clip_rect(clip.intersect(ui.clip_rect()));
    let mut y = area.top();
    let opener = status_scope_editor_id(app_id);
    let draft = bp.detail_status.as_ref().filter(|d| Some(d.scope) == scope && d.scope.app_id == app_id);
    let state = draft.map(|d| (d.serial, d.revision, d.editing, d.reviewed, d.feedback, d.can_confirm(), d.submission_len()));
    let (serial, revision) = state.map_or((0,0), |d| (d.0,d.1));
    let mut next = None;
    let detail = app_id.is_some();
    // Home supplies its authenticated current Friends visit or no scope at
    // all. A covered/fading pass can still paint but must not register Home
    // destinations. A real scroll viewport may reveal offscreen geometry.
    let home_active = !detail && interactive && ui.is_enabled() && ui.is_visible()
        && ui.opacity() >= 0.99 && super::super::handoff::focused(ui.ctx())
        && !ui.ctx().will_discard()
        && clip.intersect(ui.clip_rect()).is_positive()
        && primitives::rect_is_finite(clip.intersect(ui.clip_rect()))
        && scope.is_some_and(|scope| scope.app_id.is_none() && scope.owner != 0 && scope.login != 0);
    let parked = scope.is_some_and(|scope| bp.status_parked.contains_key(&scope.draft_key()));
    let layout = |text: String, font, ink, width: f32| {
        if detail { detail_wrapped_galley(&p, text, font, ink, width) }
        else { p.layout(text, font, ink, width) }
    };
    let mut button = |bp: &mut BigPicture, id: Id, label: &str, top: f32, action: StatusAction, enabled: bool| {
        let enabled = enabled && scope.is_some();
        // The native detail opener is a textarea-shaped control that opens the
        // existing scoped OSK. Review and Publish are separate controls.
        let entry = detail && id == opener;
        let inset = if entry { (10.0 * s).min((width - paint::MIN_HIT_TARGET_PX).max(0.0) * 0.5) } else { 0.0 };
        let row_width = width - 2.0 * inset;
        let placeholder = entry && state.is_none() && !parked;
        let ink = if !enabled || placeholder { SpPalette::FIELD_LABEL } else { Color32::WHITE };
        let font_size = (if entry { 14.0 } else { 15.0 }) * s;
        let galley = layout(label.to_owned(), w::font(font_size), ink, (row_width - 24.0 * s).max(1.0));
        // Grow the same paint, focus and pointer rectangle for a wrapped locale.
        let min_height = if entry { paint::row_height(37.5, s) } else { 44.0 * s };
        let rect = Rect::from_min_size(pos2(left + inset, top),
            vec2(row_width, min_height.max(galley.size().y + 16.0 * s)));
        let full = interactive && enabled && (detail || home_active) && ui.is_enabled() && ui.is_visible()
            && ui.opacity() >= 0.99 && super::super::handoff::focused(ui.ctx())
            && !ui.ctx().will_discard() && clip.contains_rect(rect) && ui.clip_rect().contains_rect(rect);
        // item() consumes the A edge. Inspect its provenance before registering the row.
        let controller = detail_secondary_controller(bp, id);
        let hit = if enabled && (detail || home_active) {
            bp.focus.item(ui, id, rect, if full { clip } else { Rect::NOTHING }, super::super::focus::Place::Page)
        } else {
            // A disabled or covered Home control is not a D-pad destination.
            // Retire an edge from its previously focused frame instead of
            // passing it on. Detail keeps its existing disabled-row rule.
            if bp.focus.current == Some(id) { bp.focus.take_press(); }
            super::super::focus::Hit { focused: false, activated: false, glow: 0.0, response: None }
        };
        let binding = scope.map(|scope| Id::new((scope, serial, revision, id)));
        if detail && let Some(response) = &hit.response {
            // Only the visible, public command label. Never expose draft text.
            response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, enabled, label));
        }
        if let (Some(app), Some(binding)) = (app_id, binding)
            && hit.focused && !bp.focus.by_pointer && bp.focus.last_dir.is_none()
            && enabled && interactive && ui.is_enabled() && ui.is_visible() && ui.opacity() >= 0.99
            && super::super::handoff::focused(ui.ctx())
        {
            follow_refreshed_status_row(bp, ui, app, binding, rect, clip);
        }
        if rect.intersects(clip) {
            let focused = hit.focused && enabled;
            let radius = if entry { paint::radius(4.0 * s) } else { CornerRadius::ZERO };
            let fill = if entry { Color32::from_white_alpha(if focused { 44 } else { 25 }) }
                else if focused { SpPalette::GREYNEUTRAL_7 } else { SpPalette::GREYNEUTRAL_6 };
            p.rect_filled(rect, radius, fill);
            let label_top = rect.center().y - galley.size().y * 0.5;
            p.galley(pos2(rect.left() + 12.0 * s, label_top), galley, ink);
            if focused { bp.focus.ring_around(rect, if entry { 4.0 * s } else { 0.0 }); }
        }
        // A newly revealed row, old pointer press, focus move, occlusion or
        // previous draft generation can never authorize this action.
        let accepted = observe_detail_gesture(ui, ("status-action", id), binding, rect, clip, &hit,
            full && bp.focus.last_dir.is_none(), controller);
        if accepted && next.is_none() {
            next = scope.map(|scope| StatusIntent { scope, serial, revision, action });
        }
        rect.height() + 8.0*s
    };
    let editable = state.is_none_or(|d| !d.2 && d.4 != StatusFeedback::Sending && d.4 != StatusFeedback::Unknown);
    let label = if state.is_some() || parked { t!("Edit draft") } else if scope.is_none() {
        t!("Sign in or go online to post")
    } else { entry_label };
    y += button(bp, opener, label, y, if state.is_some() {StatusAction::Edit} else {StatusAction::Open}, editable);
    if let Some((_,_,editing,reviewed,feedback,confirm,count)) = state {
        let text = &bp.detail_status.as_ref().expect("current draft").text;
        let body = if reviewed || count <= DetailStatusDraft::MAX_CHARS {
            text.trim().chars().take(2000).collect::<String>()
        } else { text.chars().take(2000).collect::<String>() };
        let audience = if app_id.is_some() { t!("Audience: Friends · This game") } else { t!("Audience: Friends · No game") };
        let audience = layout(audience.to_owned(), w::font(15.0*s), Color32::WHITE, (width-16.0*s).max(1.0));
        let height = (24.0*s).max(audience.size().y + 6.0*s);
        p.galley(pos2(left+8.0*s,y), audience, Color32::WHITE);
        y += height;
        let shown = if body.is_empty() { t!("Write your status…").to_owned() } else { body };
        let galley = layout(shown, w::font(17.0*s), Color32::WHITE, (width-24.0*s).max(1.0));
        let body_height = galley.size().y.max(30.0*s)+20.0*s;
        let body_rect = Rect::from_min_size(pos2(left,y),vec2(width,body_height));
        p.rect_filled(body_rect, CornerRadius::ZERO, SpPalette::GREYNEUTRAL_6);
        p.galley(pos2(left+12.0*s,y+10.0*s),galley,Color32::WHITE);
        // A long Home draft uses the same passive slices as Detail. They
        // belong to this exact owner/login/visit/serial/revision; no new
        // action or touch hit is created, even for Sending or Unknown.
        if (detail && interactive && ui.is_enabled() || home_active) && !editing
            && let Some(scope) = scope {
            for (index, rect) in detail_read_slices(body_rect, s).enumerate() {
                passive_detail_read_stop(bp, ui, status_draft_read_id(scope, serial, revision, index), rect);
            }
        }
        y += body_height+8.0*s;
        let count_label = format!("{} / {}", count, DetailStatusDraft::MAX_CHARS);
        paint::line(&p, pos2(left+8.0*s,y), Align2::LEFT_TOP, &count_label, w::font(14.0*s),
            if count > DetailStatusDraft::MAX_CHARS {Color32::LIGHT_RED} else {Color32::WHITE},
            (width-16.0*s).max(1.0));
        y += 24.0*s;
        let message = match feedback {
            StatusFeedback::Sending => Some(t!("Posting…")),
            StatusFeedback::Rejected => Some(t!("Steam rejected this post. Edit the draft and try again.")),
            StatusFeedback::Unknown => Some(t!("Steam did not confirm whether this was posted. Check your activity before trying again.")),
            StatusFeedback::None if editing => Some(t!("Done opens review; it does not publish.")),
            StatusFeedback::None if reviewed => Some(t!("Review the text and audience before posting.")),
            _ => None,
        };
        if let Some(message) = message {
            let galley = layout(message.to_owned(), w::font(15.0*s), Color32::WHITE, (width-16.0*s).max(1.0));
            let h = galley.size().y;
            p.galley(pos2(left+8.0*s,y),galley,Color32::WHITE);
            y += h+12.0*s;
        }
        // C02 exposes only redacted, user-facing terminal reasons; never a
        // raw transport response or the status text in debug metadata.
        if let Some(reason) = bp.detail_status.as_ref().and_then(|d|d.reason.as_deref()).filter(|r|!r.is_empty()) {
            let galley = layout(reason.to_owned(), w::font(14.0*s), Color32::WHITE, (width-16.0*s).max(1.0));
            let h = galley.size().y;
            p.galley(pos2(left+8.0*s,y),galley,Color32::WHITE);
            y += h+12.0*s;
        }
        if !editing {
            if feedback == StatusFeedback::None {
                y += button(bp, Id::unique(("status-confirm",app_id)), t!("Post to friends"), y, StatusAction::Confirm, confirm);
            }
            y += button(bp, Id::unique(("status-discard",app_id)), if feedback == StatusFeedback::Sending {
                t!("Cancel waiting")
            } else {t!("Discard draft")}, y, StatusAction::Discard, true);
        }
    }
    let opened = next.is_some_and(|i| i.action == StatusAction::Open);
    if next.is_some() && bp.status_intent.is_none() { bp.status_intent = next; }
    (y-area.top()+4.0*s, opened)
}

fn local_activity_time(unix:u64)->u64 {
    // Retain the existing activity renderer's UTC fallback.
    local_activity_time_checked(unix).unwrap_or(unix)
}

pub(crate) fn local_activity_time_checked(unix:u64)->Option<u64> {
    #[cfg(target_os="linux")]
    {
        let clock=libc::time_t::try_from(unix).ok()?;
        let mut tm=std::mem::MaybeUninit::<libc::tm>::uninit();
        // SAFETY: localtime_r writes only the caller-owned initialized result on success.
        let offset=unsafe{if libc::localtime_r(&clock,tm.as_mut_ptr()).is_null(){return None;}else{tm.assume_init().tm_gmtoff as i64}};
        return unix.checked_add_signed(offset);
    }
    #[cfg(windows)]
    {
        use windows_sys::Win32::Foundation::SYSTEMTIME;
        // The OS resolves the DST rule for the event timestamp even when this
        // process is not currently in that rule. No registry edits or I/O.
        #[link(name="kernel32")]
        unsafe extern "system" {
            fn SystemTimeToTzSpecificLocalTimeEx(zone:*const std::ffi::c_void, utc:*const SYSTEMTIME, local:*mut SYSTEMTIME)->i32;
        }
        let (year,month,day)=ui::calendar_date(unix);
        let year=u16::try_from(year).ok()?;
        let wall=unix%86400;
        let utc=SYSTEMTIME{wYear:year,wMonth:month as u16,wDay:day as u16,wDayOfWeek:0,wHour:(wall/3600) as u16,wMinute:(wall/60%60) as u16,wSecond:(wall%60) as u16,wMilliseconds:0};
        let mut local=std::mem::MaybeUninit::<SYSTEMTIME>::uninit();
        // SAFETY: utc is initialized, and the OS writes local on a nonzero return.
        let result=unsafe{if SystemTimeToTzSpecificLocalTimeEx(std::ptr::null(),&utc,local.as_mut_ptr())==0{return None;}local.assume_init()};
        for delta in [-1_i64,0,1] {
            let Some(daytime)=(unix/86400*86400).checked_add_signed(delta*86400) else{continue;};
            if ui::calendar_date(daytime)==(i64::from(result.wYear),u32::from(result.wMonth),u32::from(result.wDay)) {
                return daytime.checked_add(u64::from(result.wHour)*3600+u64::from(result.wMinute)*60+u64::from(result.wSecond));
            }
        }
        None
    }
    #[cfg(not(any(target_os="linux",windows)))]
    { let _=unix; None }
}

// Use the same local-calendar conversion for both the event and the current
// date; the current year is the user's local year, not UTC's.
fn activity_calendar_date(local_event:u64, local_now:Option<u64>) -> String {
    let (year,month,day)=ui::calendar_date(local_event);
    let include_year=local_now.is_none_or(|now|ui::calendar_date(now).0!=year);
    super::library::format_recent_calendar_date(year,month,day,include_year)
}

fn activity_now() -> Option<u64> {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).ok()
        .map(|d|local_activity_time(d.as_secs()))
}

fn activity_date(unix:u64, local_now:Option<u64>) -> String {
    activity_calendar_date(local_activity_time(unix),local_now)
}

fn recent_playtime_minutes(minutes:u64) -> String {
    i18n::steam_loc_args("#Playtime_TwoWeeks_Minutes","%1$s mins played recently",&[&minutes.to_string()])
}

fn bounded_activity_status(text: &str, max_chars: usize) -> String {
    let Some((end, _)) = text.char_indices().nth(max_chars) else { return text.to_owned(); };
    let mut preview = text[..end].to_owned();
    preview.push('…');
    preview
}

fn activity_title(kind:&model::detail_social::AppUserNewsKind, game:&str,time:u64)->String {
    use model::detail_social::AppUserNewsKind::*;
    match kind {
        PlayedGameFirstTime=>i18n::steam_loc_args("#AppActivity_PlayedGameFirstTime","played %1$s for the first time",&[game]),
        ReceivedNewGame=>i18n::steam_loc_args("#AppActivity_ReceivedNewGame","added %1$s thing to their library",&["1"]),
        AddedGameToWishlist=>i18n::steam_loc_args("#AppActivity_AddedGameToWishlist","added %1$s to their %2$s",&[game,&i18n::steam_loc_or("#AppActivity_Wishlist","wishlist")]),
        AchievementUnlocked(names)=>{
            let label=i18n::steam_loc_args("#AppActivity_AchievedRollupAlt","earned achievements in %1$s",&[game]);
            if names.is_empty(){label}else{format!("{} · {}",label,names.join(", "))}
        }
        RecommendedGame=>i18n::steam_loc_or("#AppActivity_RecommendedGame","reviewed this game"),
        PostedScreenshot=>i18n::steam_loc_or("#AppActivity_PostedScreenshot"," shared a screenshot"),
        PostedVideo=>i18n::steam_loc_or("#AppActivity_PostedVideo"," shared a video"),
        PostedAnnouncement=>i18n::steam_loc_or("#AppActivity_EventType_GameUpdate","Game Update"),
        UserStatus(text)=>{
            let wall=local_activity_time(time)%86400;
            let label=i18n::steam_loc_args("#AppActivity_UserStatus_Time","posted a status update at %1$s",&[&format!("{:02}:{:02}",wall/3600,wall/60%60)]);
            format!("{} · {}", label,
                bounded_activity_status(text, DetailStatusDraft::MAX_CHARS))
        }
    }
}

fn activity_row_title(kind:&model::detail_social::AppUserNewsKind, name:&str, game:&str,time:u64) -> (String,Option<usize>) {
    use model::detail_social::AppUserNewsKind::*;
    let action=activity_title(kind,game,time);
    // The author's display name and the localized action must not eat into
    // the valid status body budget. Cap each separately for the offline reader.
    let title = if matches!(kind, UserStatus(_)) {
        format!("{} {}", bounded_activity_status(name, 128), action.trim())
    } else {
        format!("{} {}", name, action.trim()).chars().take(1100).collect()
    };
    // Only events with a real game-name parameter can have inline game art.
    // Locate the parameter using the very same localized template; do not
    // mistake an actor/name or user-supplied status mentioning the game for it.
    let inline_game_at=if !game.is_empty() && matches!(kind,PlayedGameFirstTime|AddedGameToWishlist|AchievementUnlocked(_)) {
        const MARKER:&str="\u{e000}";
        let template=activity_title(kind,MARKER,time);
        template.trim().split_once(MARKER).and_then(|(before,after)| {
            if after.contains(MARKER) || format!("{before}{game}{after}")!=action.trim() {return None;}
            let at=name.len()+1+before.len();
            title.get(at..).filter(|suffix|suffix.starts_with(game)).map(|_|at)
        })
    }else{None};
    (title,inline_game_at)
}

fn inline_activity_icon_rect(left:f32,right:f32,y:f32,prefix_width:f32,s:f32)->Option<Rect> {
    let x=left+prefix_width+4.0*s;
    // Keep room for at least a few visible title pixels. Otherwise preserve
    // the original single text run rather than forcing the icon off-screen.
    // The inline image is 20 CSS px (about 28 physical px at Steam's 1.42 DPR).
    let side=20.0*s;
    (x+side+4.0*s+12.0*s<=right).then(||Rect::from_min_size(pos2(x,y-side*0.5),vec2(side,side)))
}

fn detail_visible_activity(
    state: &client::State,
    app_id: AppId,
) -> impl Iterator<Item = (DetailActivityTarget, &str, &AppUserNewsEvent)> {
    let owner = crate::offline_ui::session_owner(state)
        .filter(|_| state.online() && app_id != 0);
    let mut seen = std::collections::HashSet::new();
    state.app_user_news.get(&(app_id, detail_language().to_owned()))
        .and_then(|r| r.as_ref()).and_then(|r| r.as_ref().ok())
        .into_iter().flatten().filter_map(move |event| {
            let owner = owner?;
            if event.actor == 0 || event.app_id != app_id { return None; }
            let name = if event.actor == owner {
                state.persona_name.as_str()
            } else {
                if state.friends.get(&event.actor) != Some(&model::Relationship::Friend) { return None; }
                let persona = state.personas.get(&event.actor)?;
                persona.nickname.as_deref().filter(|name| !name.trim().is_empty()).unwrap_or(&persona.name)
            };
            let target = DetailActivityTarget::from_event(event);
            (!name.trim().is_empty() && seen.insert(target)).then_some((target, name, event))
        }).take(20)
}

/// Map only the already-attested current CM playing projection. A cached
/// FriendsGameplay history / in_game row never grants live presence.
fn re5_live_friend_rows<'a>(friends: impl IntoIterator<Item = &'a model::Persona>)
    -> (Vec<DetailFriendPlaying>, std::collections::HashSet<SteamId>) {
    let mut seen = std::collections::HashSet::new();
    let rows = friends.into_iter().filter_map(|p| {
        if p.steam_id == 0 || !seen.insert(p.steam_id) { return None; }
        let mut row = DetailFriendPlaying::from_cached(p);
        row.name = p.nickname.as_deref().filter(|n| !n.trim().is_empty()).unwrap_or(&p.name).to_owned();
        // Raw display metadata may be an unrelated partial persona response.
        // The caller's current authenticated Steam AppID witness owns this bit.
        row.in_game_now = true;
        Some(row)
    }).collect();
    (rows, seen)
}

fn re5_social(state: &client::State, app_id: AppId) -> Re5Social {
    use model::detail_social::FriendGameplay;
    let mut result = Re5Social::default();
    if app_id == 0 || !state.online() || crate::offline_ui::session_owner(state).is_none() { return result; }
    result.friends_read = Some(ActivityReadView {
        read: friends_gameplay_read_state(state, app_id),
        retry: None,
    });
    let visible_friend=|id|id!=0 && state.friends.get(&id)==Some(&model::Relationship::Friend);
    let friend_row=|row:&FriendGameplay| {
        if !visible_friend(row.steam_id){return None;}
        let p=state.personas.get(&row.steam_id)?;
        if p.name.trim().is_empty(){return None;}
        let name=p.nickname.as_deref().filter(|n|!n.trim().is_empty()).unwrap_or(&p.name).to_owned();
        Some(Re5Friend{steam_id:row.steam_id,name,avatar:DetailFriendPlaying::from_cached(p).avatar,recent_minutes:u64::from(row.minutes_played)})
    };
    let (in_game, mut seen) = re5_live_friend_rows(state.friends_playing(app_id));
    result.in_game = in_game;
    if let Some(Some(Ok(groups)))=state.friends_gameplay.get(&app_id){
        // Gameplay readback still supplies historical rows/wishlist and its
        // own read/retry state. Its old "in_game" list is not a live witness.
        for row in &groups.played_recently {if let Some(p)=friend_row(row).filter(|_|seen.insert(row.steam_id)){result.recent.push(p);}}
        for row in &groups.played_ever {if let Some(p)=friend_row(row).filter(|_|seen.insert(row.steam_id)){result.previous.push(p);}}
        let mut wishlist=std::collections::HashSet::new();
        for row in &groups.in_wishlist {if let Some(p)=friend_row(row).filter(|_|wishlist.insert(row.steam_id)){result.wishlist.push(p);}}
        result.recent.sort_by_key(|p|std::cmp::Reverse(p.recent_minutes));
    }
    let app=state.apps.as_ref().and_then(|a|a.get(&app_id));
    result.software=app.is_some_and(|a|matches!(a.kind.as_str(),"application"|"tool"));
    result.game_icon=app.and_then(|a|a.icon.as_deref()).filter(|h|valid_avatar_hash(h)).map(|h|art::icon(app_id,h));
    let game=state.app_name(app_id).filter(|n|!n.is_empty()).unwrap_or("");
    let now = activity_now();
    for (target, name, n) in detail_visible_activity(state, app_id) {
        let avatar = state.personas.get(&target.actor).and_then(|p| DetailFriendPlaying::from_cached(p).avatar);
        let (title, inline_game_at) = activity_row_title(&n.kind, name, game, n.time);
        result.activity.push(Re5Activity {
            target, time: n.time, avatar, inline_game_at,
            user_status: matches!(&n.kind, AppUserNewsKind::UserStatus(_)),
            comments_snapshot: state.playing.is_none()
                .then(|| client::DetailFriendThreadVisit::source_revision(state, n, detail_language())).flatten(),
            comments_source_known: state.playing.is_none()
                && client::DetailFriendThreadVisit::has_current_source(state, n, detail_language()),
            item: DetailActivityItem {
                title, subtitle: activity_date(n.time, now), open_news_index: None,
                news_focus: None, event_time: None, image: None,
            },
        });
    }
    result.activity.sort_by_key(|e| std::cmp::Reverse(e.time));
    result
}


pub(crate) fn valid_avatar_hash(hash: &str) -> bool {
    hash.len() == 40 && hash.bytes().all(|c| c.is_ascii_hexdigit())
        && hash.bytes().any(|c| c != b'0')
}

impl DetailFriendPlaying {
    pub(crate) fn from_cached(p: &model::Persona) -> Self {
        Self {
            name: p.name.clone(),
            in_game_now: p.in_game(),
            avatar: p.avatar_hash.as_deref().filter(|hash| valid_avatar_hash(hash))
                .map(|hash| art::avatar(Some(hash))),
        }
    }
}

fn clean_achievement_text(raw: &str) -> String {
    raw.chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

/// Compact achievement entry rendered inside `DetailTab::YourStuff`.
#[derive(Clone, Debug)]
pub(crate) struct DetailAchievementItem {
    pub name: String,
    pub description: String,
    pub unlocked: bool,
    pub hidden: bool,
    pub unlock_time: Option<u64>,
    pub global_percent: Option<f32>,
    pub icon: Option<String>,
}

impl DetailAchievementItem {
    pub(crate) fn from_cached(app: AppId, a: &model::Achievement, online: bool) -> Self {
        let hidden = a.hidden && !a.unlocked;
        let asset = |url: &str| -> Option<String> {
            // Player.GetGameAchievements supplies filenames. Only load this
            // app's public image; never load an arbitrary/credentialed URL.
            let stem = format!("https://cdn.akamai.steamstatic.com/steamcommunity/public/images/apps/{app}/");
            let file = url.strip_prefix(&stem)?;
            let (name, ext) = file.rsplit_once('.')?;
            if name.is_empty() || name.len() > 128
                || !name.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_' || c == b'-')
                || !["png", "jpg", "jpeg", "webp"].iter().any(|e| ext.eq_ignore_ascii_case(e))
            {
                return None;
            }
            Some(if online { url.to_owned() } else {
                format!("{}{url}", crate::image_cache::CACHED_ART_PREFIX)
            })
        };
        let icon = if hidden || app == 0 {
            None
        } else if a.unlocked {
            asset(&a.icon).or_else(|| asset(&a.icon_gray))
        } else {
            asset(&a.icon_gray)
        };
        let name = if hidden {
            t!("Hidden achievement").to_string()
        } else {
            let cleaned = clean_achievement_text(&a.name);
            if cleaned.is_empty() { a.name.clone() } else { cleaned }
        };
        let description = if hidden {
            t!("Details are revealed once unlocked.").to_string()
        } else {
            clean_achievement_text(&a.description)
        };
        Self {
            name,
            description,
            unlocked: a.unlocked,
            hidden,
            unlock_time: achievement_unlock_date(a),
            global_percent: if hidden || !online {
                None
            } else {
                model_global_percent(a.global_percent)
            },
            icon,
        }
    }
}

// Use only known PICS category values, not the existence of a launch action,
// a local install, or a template image. An unknown category adds no badge.
pub(crate) fn detail_category_badges(categories: &[u32]) -> Vec<&'static str> {
    [
        (2, t!("Single-player")), (1, t!("Multi-player")), (9, t!("Co-op")),
        (24, t!("Shared/split screen")), (28, t!("Full controller support")),
        (18, t!("Partial controller support")), (22, t!("Achievements")),
        (23, t!("Steam Cloud")), (29, t!("Steam Trading Cards")), (30, t!("Workshop")),
        (44, t!("Remote Play Together")),
    ].into_iter().filter_map(|(id, label)| categories.contains(&id).then_some(label)).collect()
}

/// Complete read-only presentation model built by `screens::build_game_detail_model`.
/// A verified current installed native Game Info may carry a read-only
/// local route preview. No refresh or other launch action belongs here.
#[derive(Clone, Debug)]
pub(crate) struct GameDetailModel {
    pub app_id: AppId,
    pub name: String,
    pub is_soundtrack: bool,
    pub full_game: Option<(AppId, String)>,
    pub favorite: bool,
    pub active_tab: DetailTab,
    pub primary_cta: PrimaryCtaKind,
    /// Current instance's observed refusal/failure, independent of Resume.
    pub exit_problem: Option<String>,
    pub cloud_status: String,
    /// Live per-AppID CloudSyncing event only, not historical report counts.
    pub cloud_syncing: bool,
    /// Only live synchronization, a retained conflict or confirmed offline
    /// needs a leading Cloud column on the full Steam-style action rail.
    pub cloud_requires_attention: bool,
    pub last_played: String,
    /// Uses the same account-scoped history that produces the relative label.
    pub last_played_unix: Option<u64>,
    pub play_time: String,
    pub compat_badge: DetailCompatBadge,
    pub compat_summary: String,
    pub install_launch_preview: Option<String>,
    pub game_info_features: [bool; 3],
    pub achievements_unlocked: usize,
    pub achievements_total: usize,
    pub achievements: Vec<DetailAchievementItem>,
    pub dlc_count: usize,
    pub collections: Vec<String>,
    pub category_badges: Vec<&'static str>,
    pub friends_playing: Vec<DetailFriendPlaying>,
    pub activities: Vec<DetailActivityItem>,
    pub has_media_page: bool,
    pub has_workshop_page: bool,
    pub has_community_news_page: bool,
    pub controller_summary: String,
    pub developer_publisher: String,
    pub game_info_summary: Option<DetailGameInfoSummary>,
}

/// Current already-authorized same-App store summary, no new network art.
#[derive(Clone, Debug)]
pub(crate) struct DetailGameInfoSummary {
    pub description: String,
    pub cover: String,
}

/// Pure user intent returned by [`draw`] and executed by `screens::apply_game_detail_action`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum GameDetailAction {
    PrimaryCta,
    StopRunning,
    OpenController,
    OpenGearMenu,
    ToggleFavorite,
    SelectTab(DetailTab),
    OpenInfoFeature(GameInfoFeature),
    OpenCompatibilityDetails,
    OpenStorePage,
    OpenFullGameStore,
    OpenMedia,
    OpenStoreShot(StoreShot),
    OpenWorkshop,
    OpenCommunityNews,
    OpenNewsPost(usize),
    OpenCommunityHub,
    OpenGuides,
    OpenDiscussions,
}

/// Game Info routes never borrow the Family/primary CTA's receipt.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum GameInfoFeature { Store, Support, Properties }

impl GameInfoFeature {
    pub(crate) const ALL: [Self;3] = [Self::Store,Self::Support,Self::Properties];
    fn index(self) -> usize { match self { Self::Store=>0,Self::Support=>1,Self::Properties=>2 } }
    fn focus_id(self, app: AppId) -> Id {
        let key=match self {Self::Store=>"bp-steam-detail-info-store",
            Self::Support=>"bp-steam-detail-info-support",Self::Properties=>"bp-steam-detail-info-properties"};
        Id::unique((key,app))
    }
}

pub(crate) fn game_info_feature_allowed(app:&SteamApp,id:AppId,soundtrack:bool,route:GameInfoFeature)->bool {
    let state=&app.state;
    if app.demo || app.exiting || id==0 || state.launch_epoch==0 || !state.online()
        || super::super::identity::viewer(state).is_none() {return false;}
    match route {
        GameInfoFeature::Store | GameInfoFeature::Support => !model::art::is_shortcut_app_id(id),
        GameInfoFeature::Properties => !soundtrack && state.has_current_catalog_license(id),
    }
}

#[derive(Clone,Copy,Debug,PartialEq,Eq)]
struct GameInfoRelease {
    route:GameInfoFeature,
    scope:Id,
    viewport:egui::ViewportId,
    frame:u64,
    pass:u64,
}

fn game_info_release_id(ui:&Ui)->Id { Id::unique(("detail-game-info-release",ui.ctx().viewport_id())) }

fn take_game_info_release(ui:&Ui)->Option<GameInfoRelease> {
    let key=game_info_release_id(ui);
    ui.ctx().data_mut(|d| { let value=d.get_temp::<GameInfoRelease>(key);d.remove::<GameInfoRelease>(key);value })
}

fn current_game_info_scope(bp:&BigPicture,ui:&Ui,f:&Frame,id:AppId,route:GameInfoFeature)->Option<Id> {
    let soundtrack=crate::builtin::is_soundtrack_app(&f.app.state,&f.app.local,id);
    (bp.page()==Page::Game(id) && bp.steam_detail_tab==DetailTab::GameInfo
        && detail_retry_input(bp,ui,f) && bp.menu.is_none() && bp.quick_access.is_none()
        && !bp.launch_modal_owns_input() && !bp.pin_modal_open() && !bp.is_lock_screen_active()
        && !bp.cloud_conflict.is_open() && !f.app.overlay.is_visible()
        && ui.ctx().viewport_id()==egui::ViewportId::ROOT && ui.ctx().current_pass_index()==0
        && !ui.ctx().will_discard() && super::super::handoff::focused(ui.ctx())
        && game_info_feature_allowed(f.app,id,soundtrack,route))
        .then(|| detail_tab_view_key(bp,f.app,id,DetailTab::GameInfo).with((route,ui.ctx().pixels_per_point().to_bits())))
}

/// Actual dispatcher checks exactly this one-shot body ticket. No callback
/// with a stale AppID/tab/owner/frame can substitute a hero Store receipt.
pub(crate) fn consume_game_info_feature(bp:&BigPicture,ui:&Ui,f:&Frame,id:AppId,route:GameInfoFeature)->bool {
    let Some(receipt)=take_game_info_release(ui) else {return false;};
    let ctx=ui.ctx();
    receipt.route==route && receipt.viewport==ctx.viewport_id()
        && receipt.frame==ctx.cumulative_frame_nr() && receipt.pass==ctx.cumulative_pass_nr()
        && Some(receipt.scope)==current_game_info_scope(bp,ui,f,id,route)
}

// ---------- Pure Hero & Action Row Geometry (headlessly unit-testable) ----------

/// Compute exact Game Detail Hero (`406px` max, extending behind `40px` top bar) and single Action Row layout.
pub(crate) fn compute_detail_hero_layout(
    viewport: Rect,
    top_y: f32,
    header_h: f32,
    is_soundtrack: bool,
    show_stop_square: bool,
    scale: f32,
) -> GameDetailHeroLayout {
    detail_hero_layout(viewport, top_y, header_h, is_soundtrack, show_stop_square, scale, false)
}

fn detail_hero_layout(
    viewport: Rect, top_y: f32, header_h: f32, is_soundtrack: bool,
    show_stop_square: bool, scale: f32, native_rail: bool,
) -> GameDetailHeroLayout {
    detail_hero_layout_scoped(viewport,top_y,header_h,is_soundtrack,show_stop_square,scale,native_rail,false)
}

/// Dynamic Game Detail Top Bar opacity (`0.0` at scroll top -> `DEFAULT_HEADER_BG_OPACITY` at `>= 140px * s`).
pub(crate) fn detail_header_bg_opacity(scroll_y: f32, scale: f32) -> f32 {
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

// ---------- Canonical Focus IDs ----------

pub(crate) fn detail_play_id(id: AppId) -> Id {
    Id::unique(("bp-steam-detail-play", id))
}

pub(crate) fn detail_controller_id(id: AppId) -> Id {
    Id::unique(("bp-steam-detail-controller", id))
}

#[cfg(test)]
fn detail_info_id(id: AppId) -> Id {
    Id::unique(("bp-steam-detail-info", id))
}

pub(crate) fn detail_gear_id(id: AppId) -> Id {
    Id::unique(("bp-steam-detail-gear", id))
}

fn detail_stop_id(id: AppId) -> Id {
    Id::unique(("bp-steam-detail-stop", id))
}

fn detail_favorite_id(id: AppId) -> Id {
    Id::unique(("bp-steam-detail-favorite", id))
}

fn detail_family_recheck_id(id: AppId) -> Id {
    Id::unique(("bp-steam-detail-family-recheck", id))
}

// ---------- Authoritative SteamOS Game Detail Renderer ----------

type DetailArtRoot<'a> = (&'a Path, &'a tokio::runtime::Handle);

struct DetailDrawInput<'a> {
    view: Rect,
    top: f32,
    scale: f32,
    lb: bool,
    rb: bool,
    start: bool,
    glyph_family: GlyphFamily,
    logo_anchor: Option<LibraryLogoAnchor>,
    interface_high_contrast: Option<bool>,
    steam_launcher: bool,
    standard_text_scale: bool,
    steam_art: Option<DetailArtRoot<'a>>,
    store_shots: Vec<StoreShot>,
    social: Option<&'a Re5Social>,
    share: Option<&'a mut bool>,
    family: Option<&'a FamilyDetail>,
    primary_scope: Option<super::super::screens::DetailPrimaryScope>,
    secondary_scope: Option<Id>,
}

#[derive(Clone, Copy)]
struct DetailPaintStyle {
    scale: f32,
    high_contrast: bool,
    native_rail: bool,
    native_ambient: bool,
    action_hit_floor: f32,
}

impl DetailPaintStyle {
    fn for_frame(ui: &Ui, scale: f32, interface_high_contrast: Option<bool>) -> Self {
        Self {
            scale,
            high_contrast: interface_high_contrast.unwrap_or_else(|| detail_high_contrast(ui)),
            native_rail: false,
            native_ambient: false,
            action_hit_floor: paint::MIN_HIT_TARGET_PX,
        }
    }

    fn with_odin_rail(mut self, steam_launcher: bool, soundtrack: bool, view: Rect, uncovered: Option<bool>) -> Self {
        // Full layouts only: high zoom, narrow and short windows keep the old safe row.
        self.native_rail = steam_launcher && !soundtrack && primitives::rect_is_finite(view)
            && view.width() >= 760.0 * self.scale && view.height() >= 330.0 * self.scale;
        // The geometry is stable behind a menu. Only the uncovered, ordinary
        // page adopts the longer ambient tint; W22's overlay/contrast fallback stays.
        self.native_ambient = self.native_rail && uncovered == Some(false) && !self.high_contrast;
        self
    }
}

// One presentation entry per egui context, never one per game in a large library.
// Cache only inert paint data: artwork readiness, focus routing and mutations remain live.
type CtaPaint = (Option<&'static str>, String, SpButtonKind, Option<f32>);
struct FactPaint {
    label: String,
    value: String,
    progress: Option<f32>,
    cloud: bool,
}

impl FactPaint {
    fn new(label: String, value: String, progress: Option<f32>) -> Self {
        Self { label, value, progress, cloud: false }
    }
}

struct DetailTabItem {
    id: Id,
    label: String,
    count: Option<usize>,
    unread_dot: bool,
}

impl DetailTabItem {
    fn as_sp(&self) -> SpTabItem<'_> {
        SpTabItem {
            id: self.id,
            label: self.label.as_str(),
            count: self.count,
            unread_dot: self.unread_dot,
        }
    }
}

struct DetailPaintModel {
    title: String,
    cta: CtaPaint,
    facts: Vec<FactPaint>,
    tabs: [DetailTabItem; 4],
}

fn detail_paint_version(model: &GameDetailModel, view: Rect, style: DetailPaintStyle,
    steam: bool, ppp: f32, focus: Option<Id>, gear_owns_input: bool, date: DetailDateContext) -> Id {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    (1u8, model.app_id, &model.name, model.is_soundtrack, model.active_tab, model.favorite,
        model.compat_badge as u8, model.cloud_requires_attention, model.cloud_syncing).hash(&mut h);
    std::mem::discriminant(&model.primary_cta).hash(&mut h);
    match &model.primary_cta {
        PrimaryCtaKind::Downloading { progress, label } => (progress.to_bits(), label).hash(&mut h),
        PrimaryCtaKind::Launching { label, cancelable } => (label, cancelable).hash(&mut h),
        PrimaryCtaKind::Status { label, icon } => (label, icon).hash(&mut h),
        PrimaryCtaKind::Exiting { label } => label.hash(&mut h),
        PrimaryCtaKind::Running { can_resume } => can_resume.hash(&mut h),
        PrimaryCtaKind::SoundtrackBrowse { downloaded } => downloaded.hash(&mut h),
        _ => {}
    }
    (&model.exit_problem, &model.cloud_status, &model.last_played, model.last_played_unix, &model.play_time,
        &model.developer_publisher, model.achievements_unlocked, model.achievements_total,
        model.friends_playing.len(), model.activities.is_empty()).hash(&mut h);
    // The same converted snapshot is used for the label and the cache. Local
    // day/year and both event/current offsets matter (DST and timezone changes).
    // A future raw timestamp becoming eligible also changes this snapshot.
    (date, i18n::language() as u8, focus, gear_owns_input, steam).hash(&mut h);
    (view.width().to_bits(), view.height().to_bits(), style.scale.to_bits(), ppp.to_bits(),
        style.native_rail, style.native_ambient, style.high_contrast).hash(&mut h);
    // Scroll translation is deliberately absent: it moves geometry but does not change labels.
    Id::unique(("sp-detail-model-version", h.finish()))
}

fn detail_paint_model(ui: &Ui, model: &GameDetailModel, view: Rect, style: DetailPaintStyle,
    steam: bool, focus: Option<Id>, gear: bool, now: Option<u64>) -> std::sync::Arc<DetailPaintModel> {
    let date = DetailDateContext::from_times(model.last_played_unix, style.native_rail, now,
        local_activity_time_checked);
    detail_paint_model_with_date(ui, model, view, style, steam, focus, gear, date)
}

fn detail_paint_model_with_date(ui: &Ui, model: &GameDetailModel, view: Rect, style: DetailPaintStyle,
    steam: bool, focus: Option<Id>, gear: bool, date: DetailDateContext) -> std::sync::Arc<DetailPaintModel> {
    let version = detail_paint_version(model, view, style, steam, ui.ctx().pixels_per_point(), focus, gear, date);
    let slot = Id::unique("sp-detail-draw-model-v1");
    type Cached = (Id, std::sync::Arc<DetailPaintModel>);
    if let Some((_, hit)) = ui.ctx().data(|d| d.get_temp::<Cached>(slot)).filter(|(v, _)| *v == version) {
        return hit;
    }
    let built = std::sync::Arc::new(DetailPaintModel {
        title: model.name.clone(), cta: resolve_primary_cta(model),
        facts: detail_metadata_entries_with_date(model, style.native_rail, date),
        tabs: detail_tab_items(model, style.native_rail),
    });
    ui.ctx().data_mut(|d| d.insert_temp(slot, (version, built.clone())));
    built
}

/// Authoritative SteamOS Game Mode Game Detail renderer invoked from `screens::game()`.
/// Returns `(total_content_height, Option<GameDetailAction>)`.
pub(crate) fn draw(
    bp: &mut BigPicture,
    ui: &mut Ui,
    f: &mut Frame<'_>,
    top: f32,
    model: &GameDetailModel,
) -> (f32, Option<GameDetailAction>) {
    let presented_key = detail_tab_presented_key();
    let geometry_key = resume_geometry_slot(ui.ctx());
    ui.ctx().data_mut(|d| {
        d.remove::<PresentedDetailTab>(presented_key);
        d.remove::<TabReadGeometry>(geometry_key);
    });
    // A real scoped comments visit owns the whole detail body, not a fake
    // Home post or a drawer over actionable underlying rows.
    if let Some(height) = status_thread::page(bp, ui, f, top, model) {
        return (height, None);
    }
    // The model's original cancelable result comes from copy authorization.
    // Present the actual shared admission readback while that turn remains
    // pending; neither rejection nor timeout means the game was cancelled.
    let waiting_model = if matches!(model.primary_cta, PrimaryCtaKind::Launching { cancelable: true, .. }) {
        f.app.state.pending_launch_cancel_scope(model.app_id)
            .and_then(|scope| f.app.launch_progress.cancel_turn_feedback(&scope, f.now))
            .map(|label| {
                let mut waiting = model.clone();
                waiting.primary_cta = PrimaryCtaKind::Launching { label: label.into(), cancelable: false };
                waiting
            })
    } else { None };
    let model = waiting_model.as_ref().unwrap_or(model);
    let pad_mode = bp.effective_pad_mode(f.app.prefs.bigpicture_hints);
    let glyph_family = bp.active_glyph_family(pad_mode);
    let steam_surface = bp.is_steam_skin();
    let steam_launcher = steam_surface && !bp.in_game();
    let standard_text_scale = bp.settings.ensure_accessibility_loaded().ui_text_scale_pct == 100;
    let view_scale = bp.settings.cached_view_scale_preference(f.app.prefs.bigpicture_scale);
    let interface_high_contrast = super::chrome::launcher_detail_high_contrast(bp, ui, steam_surface);
    // The existing age-filtered store gallery is shown as store media only;
    // the account's typed UserNews stream belongs to the separate Activity tab.
    let (store_shots, gallery_notice) = if model.active_tab == DetailTab::Community && steam_launcher
        && !model.is_soundtrack && !f.app.demo && model.app_id != 0 {
        detail_store_gallery(super::super::screens::store_shot_feed(bp, f, model.app_id), model.app_id)
    } else { (Vec::new(), None) };
    let (workshop_entry, workshop_notice) = if model.active_tab == DetailTab::Community && steam_launcher && !model.is_soundtrack {
        super::super::screens::detail_workshop_source(bp, f, model.app_id)
    } else { (None, None) };
    let logo_anchor = f.app.state.apps.as_ref()
        .and_then(|apps| apps.get(&model.app_id))
        .and_then(|app| app.logo_anchor);
    let personal = !f.app.demo && !model.is_soundtrack && model.app_id != 0
        && f.app.state.online() && crate::offline_ui::session_owner(&f.app.state).is_some();
    let activity_enabled = steam_launcher && model.active_tab == DetailTab::Activity
        && !f.app.demo && !model.is_soundtrack && model.app_id != 0;
    if personal && activity_enabled && ui.is_enabled() && bp.game_gear_menu.is_none() {
        for command in f.app.state.request_detail_social(model.app_id, detail_language()) {
            f.app.client.send(command);
        }
    }
    // Independent publisher-feed receipt, rechecking the same-frame library
    // snapshot rather than the social AppUserNews read. This does not fetch.
    let publisher_read = activity_enabled.then(|| {
        let read = super::super::screens::with_library(f.app, f.actions, |lib, ctx|
            lib.detail_news_receipt(ctx.state, model.app_id)).unwrap_or(Err(()));
        PublisherNewsRead::from_receipt(read, model.activities.iter().any(|item|
            item.open_news_index.is_some() && item.news_focus.is_some()))
    });
    let mut activity_read = activity_enabled.then(|| {
        if !personal { return DetailRead::NotRequested; }
        activity_read_state(&f.app.state, model.app_id, detail_language())
    });
    let social = (personal && steam_launcher && model.active_tab == DetailTab::Activity)
        .then(|| {
            let mut social = re5_social(&f.app.state, model.app_id);
            if let Some(read) = &mut social.friends_read {
                if friend_gameplay_retry_surface(bp, ui, f) {
                    read.retry = detail_friends_retry_binding(bp, &f.app.state, model,
                        f.app.demo, f.app.qam_identity_epochs().0);
                }
            }
            social
        });
    if activity_read == Some(DetailRead::Ready) && social.as_ref().is_some_and(|social| social.activity.is_empty()) {
        activity_read = Some(DetailRead::Empty);
    }
    let activity_read = activity_read.map(|read| ActivityReadView {
        read,
        retry: (read == DetailRead::Failed)
            .then(|| detail_activity_retry_binding(bp, f, model, detail_language()))
            .flatten(),
    });
    // Per-viewport cache carries only the current verified scope's negative
    // AppId guard; current ownership and occupancy are always re-inspected.
    let family_key = Id::unique(("detail-family-recheck", ui.ctx().viewport_id()));
    let (mut family, family_display_deadline) =
        if steam_launcher && !f.app.demo && !model.is_soundtrack && model.app_id != 0 {
            current_family_detail(ui, &f.app.state, model.app_id)
        } else {
            ui.ctx().data_mut(|d| d.remove::<FamilyRecheck>(family_key));
            (None, None)
        };
    let can_share = activity_enabled && model.full_game.is_none();
    let mut open_share = false;
    super::compat_feedback::prepare(bp, ui, f, model.app_id,
        steam_launcher && !model.is_soundtrack && model.full_game.is_none()
            && model.active_tab == DetailTab::Activity);
    let mut qa_detail = qa_tool_detail::begin(bp, ui, f, model);
    let primary_scope = super::super::screens::detail_primary_scope(bp, f, model.app_id);
    // The current live primary binding already contains account/login, app,
    // visit and runtime action generation. Secondary actions are not primary
    // launches; preserve their separate permissions, but bind the same view.
    let secondary_scope = (bp.page() == Page::Game(model.app_id)
        && model.app_id != 0 && detail_retry_input(bp, ui, f)
        && !bp.launch_modal_owns_input() && !bp.pin_modal_open() && !bp.is_lock_screen_active()
        && !bp.cloud_conflict.is_open() && !f.app.overlay.is_visible()
        && super::super::handoff::focused(ui.ctx()))
        .then(|| detail_secondary_scope_key(primary_scope.legacy_key, bp, f, model));
    let family_review_witness = family.as_ref()
        .filter(|detail| detail.remedy == Some(FamilyRemedy::ReviewCopies) && detail.review_available)
        .and_then(|_| super::super::identity::copy_review_witness(&f.app.state, model.app_id));
    let family_review_binding = observe_family_review_binding(
        ui, secondary_scope, family_review_witness.clone(),
    );
    // A real Play/Install/Update NoAction face can offer a specific read-only
    // recheck when the current catalogue is proved. Multi-copy ReviewCopies
    // with unresolved occupancy also exposes a separate scoped non-launch
    // recheck while keeping View copies and personal-license primary intact.
    let family_retry_visit = secondary_scope.and_then(|_|family_availability_visit(bp,ui,f));
    let family_remedy_kind = family_primary_remedy(&model.primary_cta,family.as_ref());
    // A known preference read failure cannot be repaired by occupancy-only
    // RecheckFamilyCopies. Only on the native route with real Refresh support
    // and an installed, blocked borrowed Play face, offer local Properties.
    let preference_witness = (cfg!(all(target_os = "linux", target_arch = "aarch64"))
        && family_retry_visit.is_some() && !model.is_soundtrack
        && matches!(model.primary_cta, PrimaryCtaKind::Play)
        && family_remedy_kind == Some(FamilyRemedy::NoAction))
        .then(|| super::game_menus::FamilyPreferenceRecovery::current(&f.app.state, model.app_id))
        .flatten();
    let family_preference_recovery = observe_family_preference_binding(
        ui, secondary_scope, preference_witness.clone());
    let family_retry_offer = (family_preference_recovery.is_none() && matches!(
            family_remedy_kind,
            Some(FamilyRemedy::NoAction | FamilyRemedy::ReviewCopies)
        )
        && family_retry_visit.is_some())
        .then(||client::family::FamilyRecheckOffer::current_availability(&f.app.state,model.app_id)).flatten();
    let family_availability_retry = observe_family_availability(ui,family_retry_visit,family_retry_offer);
    if family_availability_retry.is_some_and(|p|p.phase==FamilyAvailabilityPhase::Failed) {
        if let Some(detail)=family.as_mut(){
            detail.occupancy=format!("{} · {}",detail.occupancy,t!("Copy availability recheck failed."));
        }
    }
    let achievement = detail_achievement_view(bp, ui, f, model, primary_scope.legacy_key);
    let expanded_achievements: Option<Vec<DetailAchievementItem>> = if achievement.is_some()
        && (detail_achievements_expanded(ui.ctx(), model.app_id, bp.page_focus_epoch)
            || (achievement.is_some_and(|view| view.read == AchievementRead::Ready)
                && f.app.state.online()))
    {
        f.app.state.achievement_list.get(&model.app_id)
            .and_then(|res| res.as_ref().ok())
            .map(|rows| {
                let online = f.app.state.online();
                ordered_disclosed_achievements(rows)
                    .into_iter()
                    .map(|a| DetailAchievementItem::from_cached(model.app_id, a, online))
                    .collect()
            })
    } else {
        None
    };
    let note_scope = (steam_launcher && !model.is_soundtrack && model.active_tab == DetailTab::YourStuff
        && !(f.lb ^ f.rb)).then(|| game_notes::game_notes_scope(bp, f.app, model.app_id, true)).flatten();
    let notes = game_notes::observe_game_notes(ui, note_scope);
    game_notes::begin_game_note_back_paint(ui.ctx());
    let notes_interact = detail_retry_input(bp, ui, f);
    let recent_playtime = if !model.is_soundtrack && model.full_game.is_none()
        && !f.app.demo && !f.app.exiting && bp.page() == Page::Game(model.app_id)
        && model.active_tab == DetailTab::YourStuff
    {
        super::super::screens::with_library(f.app, f.actions, |library, ctx|
            library.recent_playtime_label(ui.ctx(), ctx.state, model.app_id)).flatten()
    } else { None };
    let navigation = DetailNavView {
        publisher_read,
        community_read: DetailCommunityRead { gallery_notice, workshop_notice, workshop_entry,
            reader: Some(game_notes::detail_community_reader_entry(&f.app.state,f.app.demo,model.app_id,model.is_soundtrack)),
            compact_gallery: interface_high_contrast != Some(false) || !super::gap2_wide(f.view, f.s) },
        family_review_binding,
        recent_playtime: recent_playtime.as_deref(),
        expanded_achievements: expanded_achievements.as_deref(),
        achievement_stick_scrolling: f.stick_scroll != 0.0,
        achievement_body_geometry: None,
        family_availability_retry,
        family_preference_recovery,
        tab_scope: (secondary_scope.is_some() && bp.menu.is_none() && bp.quick_access.is_none())
            .then(|| detail_tab_view_scope(bp, f, model)),
        scope: detail_nav_scope(bp, f, model),
        achievement_scope: detail_achievement_nav_scope(bp, f, model),
        interactive: notes_interact,
        cards: detail_has_cards(f, model, steam_launcher),
        dlc: detail_has_dlc(f, model, steam_launcher),
        family_display_deadline: if !f.app.exiting && bp.page() == Page::Game(model.app_id) {
            // Unknown preference masks availability in the launch projection,
            // but its independently verified occupancy still has a deadline.
            if family_preference_recovery.is_some() {
                super::super::identity::family_display_deadline(&f.app.state, model.app_id)
            } else { family_display_deadline }
        } else { None },
        soundtrack: SoundtrackDetailNotice::for_model(
            model,
            cfg!(target_os = "linux")
                && steam_launcher
                && bp.page() == Page::Game(model.app_id)
                && !f.app.demo
                && !f.app.exiting
                && crate::offline_ui::session_owner(&f.app.state).is_some()
                && f.app.state.has_current_catalog_license(model.app_id),
            pad_mode,
        ),
    };
    // A different tab or an uncovered/authorized surface disappearing must
    // not keep a previous friend's disclosure alive in this viewport.
    if social.is_none() || friend_overflow_scope(navigation, model.app_id).is_none() {
        revoke_friend_overflow(ui.ctx());
    }
    let (height, mut action, auxiliary, selected_label_painted) = draw_inner_observed(
        bp,
        ui,
        DetailDrawInput {
            view: f.view,
            top,
            scale: f.s,
            lb: f.lb,
            rb: f.rb,
            start: f.start,
            glyph_family,
            logo_anchor,
            interface_high_contrast,
            steam_launcher,
            standard_text_scale,
            steam_art: (!f.app.demo).then_some((
                f.app.local.steam_root.as_path(),
                f.app._rt.handle(),
            )),
            store_shots, social: social.as_ref(),
            share: can_share.then_some(&mut open_share), family: family.as_ref(),
            primary_scope: Some(primary_scope), secondary_scope,
        },
        model,
        qa_detail.as_mut(),
        activity_read,
        achievement,
        notes.as_ref().map(|notes| (notes, notes_interact)),
        navigation,
        view_scale,
    );

    // Revoke the primary row receipt if its final presentation no longer owns input.
    let row_surface_current = secondary_scope.is_some()
        && bp.page() == Page::Game(model.app_id) && detail_retry_input(bp, ui, f)
        && !bp.launch_modal_owns_input() && !bp.pin_modal_open() && !bp.is_lock_screen_active()
        && !bp.cloud_conflict.is_open() && !f.app.overlay.is_visible()
        && ui.ctx().current_pass_index() == 0 && !ui.ctx().will_discard()
        && super::super::handoff::focused(ui.ctx());
    if action.as_ref().is_some_and(|a| matches!(a, GameDetailAction::PrimaryCta | GameDetailAction::OpenStorePage))
        && !row_surface_current
    {
        let _ = take_primary_release(ui);
        action = None;
    }

    // Tab navigation does not require a launch/transfer permission. It does
    // require the same live detail surface; shoulder navigation deliberately
    // does not use detail_retry_input, which rejects shoulder edges themselves.
    if matches!(action, Some(GameDetailAction::SelectTab(_))) {
        let current_tab_surface = bp.page() == Page::Game(model.app_id)
            && bp.steam_detail_tab == model.active_tab
            && ui.is_enabled() && ui.is_visible() && ui.opacity() >= 0.99
            && !f.app.exiting && bp.game_gear_menu.is_none()
            && bp.menu.is_none() && bp.quick_access.is_none()
            && !bp.launch_modal_owns_input() && !bp.pin_modal_open() && !bp.is_lock_screen_active()
            && !bp.cloud_conflict.is_open() && !f.app.overlay.is_visible()
            && ui.ctx().current_pass_index() == 0 && !ui.ctx().will_discard()
            && super::super::handoff::focused(ui.ctx());
        let pointer_or_a_current = row_surface_current
            && navigation.tab_scope == Some(detail_tab_view_scope(bp, f, model));
        if !current_tab_surface || (!(f.lb ^ f.rb) && !pointer_or_a_current) {
            action = None;
        }
    }

    // Personal media and compatibility are body routes, not launch actions.
    // A tab/visit or outer input owner can change after body layout.
    if matches!(&action, Some(GameDetailAction::OpenCompatibilityDetails | GameDetailAction::OpenMedia)) {
        let tab_ok = match &action {
            Some(GameDetailAction::OpenCompatibilityDetails) => model.active_tab == DetailTab::GameInfo,
            _ => model.has_media_page && matches!(model.active_tab, DetailTab::YourStuff | DetailTab::Community),
        };
        if !tab_ok || !row_surface_current || bp.menu.is_some() || bp.quick_access.is_some()
            || bp.steam_detail_tab != model.active_tab
            || navigation.tab_scope != Some(detail_tab_view_scope(bp, f, model)) {
            action = None;
        }
    }

    if let Some(GameDetailAction::OpenInfoFeature(route)) = &action {
        if !row_surface_current || current_game_info_scope(bp,ui,f,model.app_id,*route).is_none() {
            let _=take_game_info_release(ui);
            action=None;
        }
    }

    // Community routes are not launch actions, but must still belong to the
    // exact uncovered app/tab receipt at return. In particular a late store
    // shot cannot become another app's screenshot.
    if model.active_tab == DetailTab::Community
        && action.as_ref().and_then(community_route_action).is_some() {
        let current = row_surface_current && bp.menu.is_none() && bp.quick_access.is_none()
            && bp.steam_detail_tab == model.active_tab
            && navigation.tab_scope == Some(detail_tab_view_scope(bp, f, model));
        let shot_current = !matches!(&action, Some(GameDetailAction::OpenStoreShot(shot))
            if shot.scope.app != model.app_id);
        let workshop_current = !matches!(&action, Some(GameDetailAction::OpenWorkshop))
            || workshop_entry.is_some() && super::super::screens::detail_workshop_source(bp, f, model.app_id).0 == workshop_entry;
        if current && !workshop_current {
            f.actions.push(extensions::Action::Toast(t!("Unavailable").into()));
        }
        let reader_current = !action.as_ref().is_some_and(is_community_reader_action)
            || navigation.community_read.reader.is_some_and(|old|old.reason().is_none()
                && old==game_notes::detail_community_reader_entry(&f.app.state,f.app.demo,model.app_id,model.is_soundtrack));
        if !current || !shot_current || !workshop_current || !reader_current { action = None; }
    }

    // The row receipt is visit-local. Recheck the live binding immediately
    // before returning to the dispatching host; Start/F9 is a separate entry.
    if action.as_ref().is_some_and(|action| matches!(action,
        GameDetailAction::StopRunning | GameDetailAction::OpenController
        | GameDetailAction::ToggleFavorite | GameDetailAction::OpenGearMenu)
        && !(f.start && matches!(action, GameDetailAction::OpenGearMenu)))
    {
        let still_current = row_surface_current && {
                let current = super::super::screens::detail_primary_scope(bp, f, model.app_id);
                Some(detail_secondary_scope_key(current.legacy_key, bp, f, model)) == secondary_scope
            };
        let same_favorite = still_current && (!matches!(action.as_ref(), Some(GameDetailAction::ToggleFavorite))
            || (model.is_soundtrack && super::super::screens::with_library(f.app, f.actions,
                |lib, _| lib.is_favorite(model.app_id)) == Some(model.favorite)));
        if !still_current || !same_favorite { action = None; }
    }

    // An offscreen/occluded retry must not keep a pending read on behalf of
    // a detail surface which ceased to paint its real control.
    if family_availability_retry.is_some() && !family_availability_painted(ui.ctx()) {
        clear_family_availability(ui.ctx());
    }
    let feedback_competing = action.is_some() || open_share || auxiliary.is_some();
    super::compat_feedback::finish(bp, ui, f,
        row_surface_current && !feedback_competing, feedback_competing);
    if action.is_none() && !open_share && auxiliary.is_none() {
        if let Some(q) = qa_detail { q.finish(ui, bp); }
    }
    // The common renderer emits only a local intent; the frame host validates
    // the current painted page, login and surface before creating the draft.
    if open_share && can_share { ui.ctx().request_repaint(); }
    if action.is_none() && !open_share {
        match auxiliary {
            Some(DetailAuxiliary::ReviewFamilyCopies)
                if take_primary_release(ui) == Some(super::super::screens::detail_primary_scope(bp, f, model.app_id).legacy_key)
                    && row_surface_current
                    && family.as_ref().is_some_and(|detail| {
                        detail.remedy == Some(FamilyRemedy::ReviewCopies) && detail.review_available
                    }) && family_review_binding.is_some()
                    && family_review_witness.as_ref().is_some_and(|witness|
                        witness.get(&f.app.state) == Some(&model.app_id)
                        && super::super::identity::copy_review_witness(&f.app.state, model.app_id).as_ref() == Some(witness)) =>
            {
                // Remember the real opener for both touch and pad. Existing
                // GameManage saves/restores the parent focus and never grants
                // a copy or performs a network operation here.
                bp.focus.current = Some(detail_play_id(model.app_id));
                super::game_menus::open_family_copy_review(bp, ui, &f.app.state, model.app_id, f.now);
            }
            Some(DetailAuxiliary::RecoverFamilyPreference(binding))
                if take_primary_release(ui) == Some(super::super::screens::detail_primary_scope(bp,f,model.app_id).legacy_key)
                    && row_surface_current && family_preference_recovery == Some(binding)
                    && family_availability_visit(bp,ui,f) == family_retry_visit
                    && family_retry_visit.is_some()
                    && matches!(model.primary_cta, PrimaryCtaKind::Play)
                    && family_primary_remedy(&model.primary_cta, current_family_detail(ui,&f.app.state,model.app_id).0.as_ref())
                        == Some(FamilyRemedy::NoAction)
                    && preference_witness.as_ref().is_some_and(|witness|
                        super::game_menus::FamilyPreferenceRecovery::current(&f.app.state, model.app_id).as_ref() == Some(witness)) =>
            {
                bp.focus.current = Some(detail_play_id(model.app_id));
                super::game_menus::open_family_preference_recovery(
                    bp, ui, &f.app.state, model.app_id, preference_witness.as_ref().unwrap(), f.now);
            }
            Some(DetailAuxiliary::RetryFamilyAvailability)
                if take_primary_release(ui) == Some(super::super::screens::detail_primary_scope(bp,f,model.app_id).legacy_key)
                    && row_surface_current && family_availability_retry.is_some()
                    && family_availability_painted(ui.ctx()) =>
            {
                issue_family_availability(bp,ui,f,&model.primary_cta,family_availability_retry.unwrap(),model.app_id);
            }
            Some(DetailAuxiliary::RecheckFamilyAvailability(paint))
                if row_surface_current && family_availability_retry == Some(paint)
                    && family_availability_painted(ui.ctx()) =>
            {
                issue_family_availability(bp,ui,f,&model.primary_cta,paint,model.app_id);
            }
            Some(DetailAuxiliary::RetryAchievements(key)) => {
                retry_detail_achievements(bp, ui, f, model, key);
            }
            Some(DetailAuxiliary::OpenThread(intent, snapshot)) => {
                if row_surface_current && activity_enabled
                    && bp.focus.current == Some(intent.scope.focus_id(intent.target))
                    && detail_nav_scope(bp, f, model) == Some(intent.scope)
                    && let DetailNavTarget::Comments(target) = intent.target
                {
                    status_thread::open(bp, ui, f, intent.scope, target, snapshot);
                }
            }
            Some(DetailAuxiliary::Navigate(intent)) => {
                let scope_current = if intent.target == DetailNavTarget::Achievements {
                    navigation.achievement_scope == Some((intent.scope, f.app.state.online()))
                        && detail_achievement_nav_scope(bp, f, model) == navigation.achievement_scope
                } else { detail_nav_scope(bp, f, model) == Some(intent.scope) };
                if detail_retry_input(bp, ui, f)
                    && bp.focus.current == Some(intent.scope.focus_id(intent.target))
                    && scope_current
                {
                    let destination = match intent.target {
                        DetailNavTarget::Activity(target) if activity_enabled
                            && detail_visible_activity(&f.app.state, model.app_id)
                                .any(|(visible, _, _)| visible == target) =>
                        {
                            Some(Page::Profile(target.actor))
                        }
                        DetailNavTarget::Achievements if row_surface_current && bp.menu.is_none() && bp.quick_access.is_none()
                            && navigation.tab_scope == Some(detail_tab_view_scope(bp, f, model))
                            && achievement.is_some_and(AchievementView::has_destination) =>
                            intent.achievement_page(),
                        DetailNavTarget::Cards if detail_has_cards(f, model, steam_launcher) =>
                            Some(Page::ProfileCards(intent.scope.owner, model.app_id, false)),
                        DetailNavTarget::Dlc if detail_has_dlc(f, model, steam_launcher) => {
                            // The exact current detail opener owns a destination token,
                            // not the stale Properties state that refresh will reset.
                            game_notes::clear_game_notes(ui.ctx());
                            super::game_menus::open_detail_dlc_properties(
                                bp, ui, intent.scope.owner, intent.scope.epoch, model.app_id,
                                intent.scope.visit, intent.scope.arrived, f.now,
                            );
                            None
                        },
                        _ => None,
                    };
                    if let Some(page) = destination {
                        game_notes::clear_game_notes(ui.ctx());
                        // The stable row ID remains the opener remembered by B.
                        bp.open(page, f.now);
                        ui.ctx().request_repaint();
                    }
                }
            }
            Some(DetailAuxiliary::RetryFriendsGameplay(observed)) => {
                if row_surface_current && personal && activity_enabled
                    && friend_gameplay_retry_surface(bp, ui, f)
                {
                    // Recompute from the current owner, login, detail visit and
                    // failed receipt, before making just this game read pending.
                    let identity_epoch = f.app.qam_identity_epochs().0;
                    let demo = f.app.demo;
                    if let Some(command) = retry_detail_friends_gameplay(bp, &mut f.app.state,
                        model, demo, identity_epoch, observed)
                    {
                        f.app.client.send(command);
                        ui.ctx().request_repaint();
                    }
                }
            }
            Some(DetailAuxiliary::RetryActivity(observed)) => {
                let language = detail_language();
                // As with achievement retries, revalidate immediately before
                // resetting only the same failed feed. Do not rearm on Back,
                // a tab switch, or a new account/visit with the same AppID.
                if personal && activity_enabled && detail_retry_input(bp, ui, f)
                    && super::super::handoff::focused(ui.ctx())
                    && ui.ctx().current_pass_index() == 0 && !ui.ctx().will_discard()
                    && detail_activity_retry_binding(bp, f, model, language) == Some(observed)
                {
                    if let Some(command) = f.app.state.refresh_app_user_news(model.app_id, language) {
                        f.app.client.send(command);
                        ui.ctx().request_repaint();
                    }
                }
            }
            _ => {}
        }
    }
    // Record the actual selected label only after all return-time checks.
    // A genuine accepted input changes the host after this paint; it is a
    // switching witness, deliberately not a newly painted selection.
    if super::detail_body_paint::presented_detail_label(selected_label_painted,ui)
        && detail_tab_public_surface(bp,f.app,ui.ctx())
        && steam_launcher && !model.is_soundtrack && model.app_id!=0
        && bp.page()==Page::Game(model.app_id) && bp.steam_detail_tab==model.active_tab
        && !open_share && auxiliary.is_none()
        && (action.is_none() || matches!(action,Some(GameDetailAction::SelectTab(_))))
    {
        let switching_to=match action {
            Some(GameDetailAction::SelectTab(tab)) if tab!=model.active_tab=>Some(tab),
            _=>None,
        };
        let proof=PresentedDetailTab{viewport:ui.ctx().viewport_id(),frame:ui.ctx().cumulative_frame_nr(),
            pass:ui.ctx().cumulative_pass_nr(),visit:detail_tab_view_key(bp,f.app,model.app_id,DetailTab::Activity),
            selected:model.active_tab,switching_to};
        ui.ctx().data_mut(|d|d.insert_temp(detail_tab_presented_key(),proof));
        if action.is_none(){observe_detail_tab_read(bp,ui,f,model);}
    }
    finish_detail_tab_resume(bp,ui,f,model);
    (height, action)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DetailAuxiliary {
    ReviewFamilyCopies,
    RecoverFamilyPreference(Id),
    RetryFamilyAvailability,
    RecheckFamilyAvailability(FamilyAvailabilityPaint),
    RetryActivity(Id),
    RetryFriendsGameplay(Id),
    RetryAchievements(Id),
    Navigate(DetailNavIntent),
    OpenThread(DetailNavIntent, u64),
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
enum DetailNavTarget {
    Activity(DetailActivityTarget),
    Cards,
    Achievements,
    Dlc,
    Comments(DetailActivityTarget),
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
struct DetailNavScope {
    owner: SteamId,
    epoch: u64,
    app: AppId,
    visit: u64,
    arrived: u64,
    tab: DetailTab,
    language: &'static str,
}

impl DetailNavScope {
    fn focus_id(self, target: DetailNavTarget) -> Id {
        // On B, the same row must be restorable even though the visit changed.
        Id::unique(("detail-personal-row", self.owner, self.epoch, self.app, target))
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct DetailNavIntent {
    scope: DetailNavScope,
    target: DetailNavTarget,
}

impl DetailNavIntent {
    fn achievement_page(self) -> Option<Page> {
        (self.target == DetailNavTarget::Achievements && self.scope.tab == DetailTab::YourStuff
            && self.scope.app != 0 && self.scope.owner != 0 && self.scope.epoch != 0)
            .then(|| Page::Embedded("achievements".into(), Some(self.scope.app.to_string())))
    }
}

#[derive(Clone, Copy, Default)]
struct DetailNavView<'a> {
    publisher_read: Option<PublisherNewsRead>,
    community_read: DetailCommunityRead,
    recent_playtime: Option<&'a str>,
    expanded_achievements: Option<&'a [DetailAchievementItem]>,
    achievement_stick_scrolling: bool,
    // Current unpinned Your Stuff body, supplied only by its real painter.
    achievement_body_geometry: Option<DetailReveal>,
    // Only the achievement Hub can use this receipt offline. Other personal
    // destinations keep their existing online scope.
    achievement_scope: Option<(DetailNavScope, bool)>,
    scope: Option<DetailNavScope>,
    tab_scope: Option<Id>,
    interactive: bool,
    cards: bool,
    dlc: bool,
    soundtrack: Option<SoundtrackDetailNotice>,
    family_display_deadline: Option<Instant>,
    family_review_binding: Option<Id>,
    family_availability_retry: Option<FamilyAvailabilityPaint>,
    family_preference_recovery: Option<Id>,
}

// Unlike the primary CTA, a tab never commands the transfer/launch actor.
// Its view identity is stable across progress counters, catalog revisions
// and permission changes of that separate CTA; its exact hit geometry is
// checked separately, as is the currently uncovered surface.
fn detail_tab_view_scope(bp: &BigPicture, f: &Frame<'_>, model: &GameDetailModel) -> Id {
    detail_tab_view_key(bp, f.app, model.app_id, model.active_tab)
}

fn detail_tab_view_key(bp: &BigPicture, app: &SteamApp, id: AppId, tab: DetailTab) -> Id {
    let state = &app.state;
    private_ui_id((state.steam_id, state.launch_epoch, app.qam_identity_epochs().0,
        std::mem::discriminant(&state.phase), app.demo, id, bp.page_since.to_bits(),
        bp.page_focus_epoch, tab, bp.in_game()))
}

#[derive(Clone,Copy,Debug,PartialEq,Eq)]
pub(in crate::bigpicture) struct PresentedDetailTab {
    viewport:egui::ViewportId,
    frame:u64,
    pass:u64,
    visit:Id,
    pub(in crate::bigpicture) selected:DetailTab,
    pub(in crate::bigpicture) switching_to:Option<DetailTab>,
}
impl PresentedDetailTab {
    pub(in crate::bigpicture) fn visit(self)->Id {self.visit}
    fn current(self,viewport:egui::ViewportId,frame:u64,pass:u64,visit:Id,selected:DetailTab)->bool{
        self.viewport==viewport && self.frame==frame && self.pass==pass && self.visit==visit
            && selected==self.switching_to.unwrap_or(self.selected)
    }
}

fn detail_tab_presented_key()->Id{Id::new("w52-detail-tab-presented-root")}

fn detail_tab_public_surface(bp:&BigPicture, app:&SteamApp,ctx:&egui::Context)->bool {
    ctx.viewport_id()==egui::ViewportId::ROOT && !ctx.will_discard()
        && super::super::handoff::focused(ctx)
        && bp.active && bp.is_steam_skin() && !bp.in_game() && !app.demo && !app.exiting
        && bp.menu.is_none() && bp.quick_access.is_none() && bp.game_gear_menu.is_none()
        && !bp.reader_private_owner(ctx,app) && !app.overlay.is_visible()
        && bp.focus_arbitrator.active_layer()==super::super::focus_arbitrator::ForegroundLayer::LauncherBase
        && crate::offline_ui::session_owner(&app.state).is_some()
        && app.state.launch_epoch!=0
}

pub(in crate::bigpicture) fn current_presented_tab(bp:&BigPicture,app:&SteamApp,
    ctx:&egui::Context)->Option<PresentedDetailTab>{
    if !detail_tab_public_surface(bp,app,ctx){return None;}
    let Page::Game(id)=bp.page() else{return None;};
    if id==0{return None;}
    let proof=ctx.data(|d|d.get_temp::<PresentedDetailTab>(detail_tab_presented_key()))?;
    proof.current(ctx.viewport_id(),ctx.cumulative_frame_nr(),ctx.cumulative_pass_nr(),
        detail_tab_view_key(bp,app,id,DetailTab::Activity),bp.steam_detail_tab).then_some(proof)
}

// One account/visit-local set of four explicit read positions, never a
// second page scroller. Scope changes retire all old anchors. Pending entry
// changes only the existing page scroller before its real body paint.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct DetailResumeShape {
    width:u32,height:u32,scale:u32,dpr:u32,text:u8,language:Id,
}
fn detail_resume_shape(_bp:&BigPicture,ctx:&egui::Context,view:Rect,s:f32)->DetailResumeShape{
    DetailResumeShape{width:view.width().to_bits(),height:view.height().to_bits(),
        scale:s.to_bits(),dpr:ctx.pixels_per_point().to_bits(),
        text:super::settings_paint::native_text_scale_pct(ctx),
        language:Id::new(i18n::language().steam_name())}
}
#[derive(Clone, Copy, Debug)]
struct TabReadPoint {pos:f32,anchor:Option<Id>}
#[derive(Clone, Copy, Debug)]
struct TabLanding {tab:DetailTab, point:TabReadPoint, fallback:f32, revisit:bool}
#[derive(Clone)]
struct DetailTabResume {
    scope:Id, app:AppId, shape:DetailResumeShape,
    points:[Option<TabReadPoint>;4],
    waiting:Option<TabLanding>, validating:Option<(u64,TabLanding)>,
}
impl DetailTabResume{
    fn new(scope:Id,app:AppId,shape:DetailResumeShape)->Self{
        Self{scope,app,shape,points:[None;4],waiting:None,validating:None}
    }
    fn switch(&mut self,from:DetailTab,to:DetailTab,paint:TabReadPoint,title:f32){
        let saved=self.points[from.index()].filter(|p|(p.pos-paint.pos).abs()<1.0);
        self.points[from.index()]=Some(TabReadPoint{anchor:paint.anchor.or(saved.and_then(|p|p.anchor)),..paint});
        let revisit=self.points[to.index()].is_some();
        let point=self.points[to.index()].unwrap_or(TabReadPoint{pos:title,anchor:None});
        self.waiting=Some(TabLanding{tab:to,point,fallback:title,revisit});
    }
    fn take_landing(&mut self,scope:Id,shape:DetailResumeShape,tab:DetailTab)->Option<TabLanding>{
        let mut landing=self.waiting.take()?;
        if landing.tab!=tab{return None;}
        if self.scope!=scope || self.shape!=shape {
            self.scope=scope;self.shape=shape;self.points=[None;4];
            landing.point=TabReadPoint{pos:0.0,anchor:None};
            landing.fallback=0.0;
            landing.revisit=false;
        }
        Some(landing)
    }
}
#[derive(Clone,Copy)]
struct TabReadGeometry{
    app:AppId,tab:DetailTab,epoch:u64,frame:u64,pass:u64,
    scroll:f32,title:f32,body:Rect,
}
fn mark_detail_tab_transition(bp:&BigPicture, ctx:&egui::Context, app:AppId){
    let key=Id::new(("m29v-detail-tab-transition",ctx.viewport_id()));
    let stamp=(app,bp.page_focus_epoch,ctx.cumulative_frame_nr(),ctx.cumulative_pass_nr());
    ctx.data_mut(|d|d.insert_temp(key,stamp));
}

/// The existing root post-paint scroll consumer must not feed the retired
/// tab's reveal/clamp into the destination. This proof has no next-frame life.
pub(in crate::bigpicture) fn detail_tab_transition_frame(bp:&BigPicture,ctx:&egui::Context)->bool{
    let Page::Game(app)=bp.page() else{return false;};
    let key=Id::new(("m29v-detail-tab-transition",ctx.viewport_id()));
    let stamp=(app,bp.page_focus_epoch,ctx.cumulative_frame_nr(),ctx.cumulative_pass_nr());
    ctx.data(|d|d.get_temp::<(AppId,u64,u64,u64)>(key))==Some(stamp)
}
fn resume_slot(ctx:&egui::Context)->Id{Id::new(("m29v-detail-tab-resume",ctx.viewport_id()))}
fn resume_geometry_slot(ctx:&egui::Context)->Id{Id::new(("m29v-detail-tab-geometry",ctx.viewport_id()))}
fn resume_geometry(bp:&BigPicture,ctx:&egui::Context,app:AppId,tab:DetailTab)->Option<TabReadGeometry>{
    let key=resume_geometry_slot(ctx);
    ctx.data(|d|d.get_temp::<TabReadGeometry>(key)).filter(|g|
        g.app==app&&g.tab==tab&&g.epoch==bp.page_focus_epoch&&g.frame==ctx.cumulative_frame_nr()
        &&g.pass==ctx.cumulative_pass_nr()&&g.scroll.is_finite()&&g.title.is_finite()&&g.body.is_finite())
}
fn current_tab_readpoint(bp:&BigPicture,g:TabReadGeometry)->TabReadPoint{
    let anchor=bp.focus.current.filter(|id|
        !DetailTab::ALL.iter().any(|tab|tab.id()==*id)
        && ![detail_play_id(g.app),detail_stop_id(g.app),detail_controller_id(g.app),detail_gear_id(g.app),detail_favorite_id(g.app)].contains(id)
        &&bp.focus.focused().is_some_and(|(r,place)|place==super::super::focus::Place::Page
            &&r.is_positive()&&g.body.contains_rect(r)));
    TabReadPoint{pos:g.scroll.max(0.0),anchor}
}
fn observe_detail_tab_read(bp:&BigPicture,ui:&Ui,f:&Frame<'_>,model:&GameDetailModel){
    let Some(g)=resume_geometry(bp,ui.ctx(),model.app_id,model.active_tab)else{return;};
    let scope=detail_tab_view_key(bp,f.app,model.app_id,DetailTab::Activity);
    let shape=detail_resume_shape(bp,ui.ctx(),f.view,f.s);
    let key=resume_slot(ui.ctx());
    let mut memory=ui.ctx().data(|d|d.get_temp::<DetailTabResume>(key))
        .filter(|m|m.scope==scope&&m.shape==shape)
        .unwrap_or_else(||DetailTabResume::new(scope,model.app_id,shape));
    memory.points[model.active_tab.index()]=Some(current_tab_readpoint(bp,g));
    ui.ctx().data_mut(|d|d.insert_temp(key,memory));
}

pub(in crate::bigpicture) fn save_detail_tab_switch(bp:&mut BigPicture,ui:&Ui,f:&Frame<'_>,app:AppId,to:DetailTab){
    let from=bp.steam_detail_tab;
    let ctx=ui.ctx();
    let scope=detail_tab_view_key(bp,f.app,app,DetailTab::Activity);
    let proof=ctx.data(|d|d.get_temp::<PresentedDetailTab>(detail_tab_presented_key()));
    if from==to || !proof.is_some_and(|p|p.selected==from&&p.switching_to==Some(to)
        &&p.current(ctx.viewport_id(),ctx.cumulative_frame_nr(),ctx.cumulative_pass_nr(),scope,to)){
        return;
    }
    let Some(g)=resume_geometry(bp,ctx,app,from)else{return;};
    let shape=detail_resume_shape(bp,ctx,f.view,f.s);
    let key=resume_slot(ctx);
    let mut memory=ctx.data(|d|d.get_temp::<DetailTabResume>(key))
        .filter(|m|m.scope==scope&&m.shape==shape)
        .unwrap_or_else(||DetailTabResume::new(scope,app,shape));
    memory.switch(from,to,current_tab_readpoint(bp,g),g.title.max(0.0));
    mark_detail_tab_transition(bp,ctx,app);
    ctx.data_mut(|d|d.insert_temp(key,memory));
    // The preceding tab's geometry and remaining contacts cannot own a
    // confirmation after the accepted tab action.
    bp.focus.clear_page_geometry();
    bp.focus.current=Some(to.id());
    ctx.request_repaint();
}

/// Called by screens::draw before deriving its actual body top. Both the
/// current Scroller and the value consumed by the native renderer change
/// together. No other page's scroll key or actor permission changes.
pub(in crate::bigpicture) fn prepare_detail_tab_resume(bp:&mut BigPicture,ui:&mut Ui,f:&mut Frame<'_>,pos:f32)->f32{
    let ctx=ui.ctx().clone();
    let key=resume_slot(&ctx);
    let Page::Game(app)=bp.page() else{ctx.data_mut(|d|d.remove::<DetailTabResume>(key));return pos;};
    if !bp.is_steam_skin()||bp.in_game()||app==0||f.app.demo||f.app.exiting {
        ctx.data_mut(|d|d.remove::<DetailTabResume>(key));return pos;
    }
    let scope=detail_tab_view_key(bp,f.app,app,DetailTab::Activity);
    let shape=detail_resume_shape(bp,&ctx,f.view,f.s);
    let Some(mut memory)=ctx.data(|d|d.get_temp::<DetailTabResume>(key)) else{return pos;};
    if memory.app!=app{ctx.data_mut(|d|d.remove::<DetailTabResume>(key));return pos;}
    if ctx.will_discard()||ctx.current_pass_index()!=0||!ui.is_enabled()||!detail_tab_public_surface(bp,f.app,&ctx){
        // No private/covered frame can apply a new anchor.
        if memory.scope!=scope{ctx.data_mut(|d|d.remove::<DetailTabResume>(key));}
        return pos;
    }
    let tab=bp.steam_detail_tab;
    if memory.scope!=scope||memory.shape!=shape {
        // Changed account/scale invalidates even a pending old tab row.
        memory=DetailTabResume::new(scope,app,shape);
        memory.waiting=Some(TabLanding{tab,point:TabReadPoint{pos:0.0,anchor:None},fallback:0.0,revisit:false});
    }
    let Some(landing)=memory.take_landing(scope,shape,tab)else{
        ctx.data_mut(|d|d.insert_temp(key,memory));return pos;
    };
    let scroll=if landing.point.pos.is_finite(){landing.point.pos.max(0.0)}else{0.0};
    let sc=bp.scroller("page");sc.pos=scroll;sc.target=scroll;
    memory.validating=Some((ctx.cumulative_frame_nr(),landing));
    mark_detail_tab_transition(bp,&ctx,app);
    ctx.data_mut(|d|d.insert_temp(key,memory));
    bp.focus.clear_page_geometry();
    bp.focus.current=Some(landing.point.anchor.unwrap_or(tab.id()));
    // No old A, pointer release, or body shortcut may cross this frame.
    bp.focus.moved=true;
    (f.x,f.y,f.lt,f.rt,f.lb,f.rb,f.start)=(false,false,false,false,false,false,false);
    f.stick_scroll=0.0;
    ui.disable();
    ctx.request_repaint();
    scroll
}

fn finish_detail_tab_resume(bp:&mut BigPicture,ui:&Ui,f:&Frame<'_>,model:&GameDetailModel){
    let ctx=ui.ctx();let key=resume_slot(ctx);
    let Some(mut memory)=ctx.data(|d|d.get_temp::<DetailTabResume>(key))else{return;};
    let Some((frame,landing))=memory.validating.take()else{return;};
    if frame!=ctx.cumulative_frame_nr()||memory.scope!=detail_tab_view_key(bp,f.app,model.app_id,DetailTab::Activity)
        ||landing.tab!=model.active_tab{
        ctx.data_mut(|d|d.remove::<DetailTabResume>(key));return;
    }
    if let Some(g)=resume_geometry(bp,ctx,model.app_id,model.active_tab){
        let anchor_live=landing.point.anchor.is_some_and(|id|bp.focus.current==Some(id)
            &&bp.focus.exists(id)&&bp.focus.focused().is_some_and(|(r,_)|g.body.contains_rect(r)));
        if !anchor_live {
            let target=g.title.max(0.0);
            let sc=bp.scroller("page");sc.pos=target;sc.target=target;
            bp.focus.current=Some(model.active_tab.id());
        }
    }else{
        // No real destination body was painted. Never keep an unproved row.
        let sc=bp.scroller("page");sc.pos=landing.fallback.max(0.0);sc.target=sc.pos;
        bp.focus.current=Some(model.active_tab.id());
    }
    ctx.data_mut(|d|d.insert_temp(key,memory));
    ctx.request_repaint();
}

#[test]
fn m29v_detail_tab_return_restores_same_visit_only(){
    let scope=Id::new("same visit");
    let shape=DetailResumeShape{width:1,height:2,scale:3,dpr:4,text:100,language:Id::new("en")};
    let mut memory=DetailTabResume::new(scope,7,shape);
    let anchor=Id::new("activity exact row");
    memory.switch(DetailTab::Activity,DetailTab::Community,TabReadPoint{pos:1450.0,anchor:Some(anchor)},470.0);
    assert_eq!(memory.take_landing(scope,shape,DetailTab::Community).unwrap().point.pos,470.0);
    memory.switch(DetailTab::Community,DetailTab::GameInfo,TabReadPoint{pos:480.0,anchor:None},470.0);
    assert_eq!(memory.take_landing(scope,shape,DetailTab::GameInfo).unwrap().point.pos,470.0);
    memory.switch(DetailTab::GameInfo,DetailTab::Activity,TabReadPoint{pos:500.0,anchor:None},470.0);
    let saved=memory.take_landing(scope,shape,DetailTab::Activity).unwrap();
    assert_eq!((saved.point.pos,saved.point.anchor),(1450.0,Some(anchor)));
    assert!(saved.revisit);
    memory.switch(DetailTab::Activity,DetailTab::Community,saved.point,470.0);
    let fresh=memory.take_landing(Id::new("new account"),shape,DetailTab::Community).unwrap();
    assert_eq!((fresh.point.pos,fresh.point.anchor),(0.0,None));
    assert!(!fresh.revisit);
    assert!(memory.points.iter().all(Option::is_none));
}

fn detail_nav_scope(bp: &BigPicture, f: &Frame<'_>, model: &GameDetailModel) -> Option<DetailNavScope> {
    if !f.app.state.online() { return None; }
    detail_personal_scope(bp, f, model)
}

fn detail_achievement_nav_scope(bp: &BigPicture, f: &Frame<'_>, model: &GameDetailModel)
    -> Option<(DetailNavScope, bool)> {
    if model.active_tab != DetailTab::YourStuff { return None; }
    Some((detail_personal_scope(bp, f, model)?, achievement_entry_receipt(&f.app.state, model.app_id)?))
}

fn achievement_entry_receipt(state: &client::State, app: AppId) -> Option<bool> {
    if app == 0 || (!state.online() && !matches!(state.link, client::Link::Offline))
        || !state.achievement_list.get(&app).is_some_and(|rows| matches!(rows, Ok(rows) if !rows.is_empty()))
    { return None; }
    Some(state.online())
}

fn detail_personal_scope(bp: &BigPicture, f: &Frame<'_>, model: &GameDetailModel) -> Option<DetailNavScope> {
    let state = &f.app.state;
    let owner = crate::offline_ui::session_owner(state)?;
    if !bp.is_steam_skin() || bp.in_game() || f.app.demo
        || state.launch_epoch == 0 || model.app_id == 0 || model.is_soundtrack
        || model.full_game.is_some() || bp.page() != Page::Game(model.app_id)
        || bp.steam_detail_tab != model.active_tab
        || !matches!(model.active_tab, DetailTab::Activity | DetailTab::YourStuff)
    {
        return None;
    }
    Some(DetailNavScope {
        owner, epoch: state.launch_epoch, app: model.app_id, visit: bp.page_focus_epoch,
        arrived: bp.page_since.to_bits(), tab: model.active_tab, language: detail_language(),
    })
}

fn detail_has_cards(f: &Frame<'_>, model: &GameDetailModel, steam_launcher: bool) -> bool {
    const STEAM_TRADING_CARDS: u32 = 29;
    steam_launcher && model.active_tab == DetailTab::YourStuff
        && !f.app.demo && !model.is_soundtrack && model.full_game.is_none() && model.app_id != 0
        && f.app.state.apps.as_ref().and_then(|apps| apps.get(&model.app_id))
            .is_some_and(|app| app.categories.contains(&STEAM_TRADING_CARDS))
}

// Parent and at least one real owned child must be in the current account
// catalogue. An old model count is not authority to enter an editable panel.
fn detail_has_dlc(f: &Frame<'_>, model: &GameDetailModel, steam_launcher: bool) -> bool {
    steam_launcher && model.active_tab == DetailTab::YourStuff && !f.app.demo
        && !model.is_soundtrack && model.full_game.is_none() && model.app_id != 0 && model.dlc_count != 0
        && crate::offline_ui::session_owner(&f.app.state).is_some() && f.app.state.online()
        && f.app.state.apps.as_ref().is_some_and(|apps|
            apps.get(&model.app_id).is_some_and(|app| app.app_id == model.app_id && !app.is_dlc())
            && apps.iter().any(|(&id, child)| id != 0 && child.app_id == id
                && child.is_dlc() && child.parent == Some(model.app_id)))
}

fn detail_nav_row(
    bp: &mut BigPicture, ui: &Ui, intent: DetailNavIntent, rect: Rect, clip: Rect, interactive: bool,
) -> (super::super::focus::Hit, bool) {
    let id = intent.scope.focus_id(intent.target);
    // Register page geometry even when clipped (scroll-to-focus), but never
    // turn that A press into a navigation or a click through the sticky strip.
    let hit_rect = Rect::from_center_size(rect.center(), vec2(
        rect.width().max(paint::MIN_HIT_TARGET_PX),
        rect.height().max(paint::MIN_HIT_TARGET_PX),
    ));
    let visible = interactive && primitives::rect_is_finite(hit_rect)
        && clip.contains_rect(hit_rect) && ui.clip_rect().contains_rect(hit_rect);
    let hit = bp.focus.item(ui, id, rect, if visible { clip } else { Rect::NOTHING },
        super::super::focus::Place::Page);
    let binding = Id::new((intent.scope, intent.target));
    let activated = observe_detail_gesture(ui, ("detail-personal-row", id), Some(binding), rect, clip,
        &hit, visible, hit.focused);
    (hit, activated)
}

const DETAIL_ACHIEVEMENT_TIMEOUT: f64 = 10.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AchievementCache {
    Missing,
    Failed,
    Ready { empty: bool, refresh_failed: bool },
}

impl AchievementCache {
    fn keep_summary(self) -> bool {
        !matches!(self, Self::Ready { empty: true, .. })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AchievementRead {
    Unavailable,
    Initial,
    Offline,
    Loading,
    Refreshing,
    Failed,
    CachedFailure,
    Ready,
    Empty,
    TimedOut,
}

impl AchievementRead {
    fn of(cache: AchievementCache, online: bool, remaining: Option<f64>) -> Self {
        if online {
            match remaining {
                Some(left) if left <= 0.0 => return Self::TimedOut,
                Some(_) if matches!(cache, AchievementCache::Ready { .. }) => {
                    return Self::Refreshing;
                }
                Some(_) => return Self::Loading,
                None => {}
            }
        }
        match cache {
            AchievementCache::Missing | AchievementCache::Failed if !online => Self::Offline,
            AchievementCache::Missing => Self::Initial,
            AchievementCache::Failed => Self::Failed,
            AchievementCache::Ready { refresh_failed: true, .. } => Self::CachedFailure,
            AchievementCache::Ready { empty: true, .. } => Self::Empty,
            AchievementCache::Ready { .. } => Self::Ready,
        }
    }

    fn retryable(self) -> bool {
        matches!(self, Self::Failed | Self::CachedFailure | Self::TimedOut)
    }
}

#[derive(Clone, Copy)]
struct AchievementView {
    read: AchievementRead,
    keep_summary: bool,
    retry: Option<Id>,
    show_rarity: bool,
    hidden_locked_count: usize,
    disclosed_total: Option<usize>,
}

impl AchievementView {
    fn has_destination(self) -> bool {
        // Keep pending/failed/empty receipts on their existing read/retry path.
        self.read == AchievementRead::Ready && self.disclosed_total.is_some_and(|n| n > 0)
    }
}

const DETAIL_ACHIEVEMENT_PREVIEW_LIMIT: usize = 6;

#[derive(Clone, Copy, PartialEq, Eq)]
struct DetailAchievementExpand {
    app: AppId,
    epoch: u64,
    expanded: bool,
}

fn detail_achievement_expand_key(ctx: &egui::Context) -> Id {
    Id::unique(("bp-detail-achievement-expand", ctx.viewport_id()))
}

fn detail_achievements_expanded(ctx: &egui::Context, app: AppId, epoch: u64) -> bool {
    let key = detail_achievement_expand_key(ctx);
    ctx.data(|d| d.get_temp::<DetailAchievementExpand>(key))
        .is_some_and(|s| s.app == app && s.epoch == epoch && s.expanded)
}

fn set_detail_achievements_expanded(ctx: &egui::Context, app: AppId, epoch: u64, expanded: bool) {
    let key = detail_achievement_expand_key(ctx);
    if expanded {
        ctx.data_mut(|d| d.insert_temp(key, DetailAchievementExpand { app, epoch, expanded: true }));
    } else {
        ctx.data_mut(|d| d.remove::<DetailAchievementExpand>(key));
    }
}

// Do not reveal the toggle's old rectangle on the activation frame.
// Only the next real paint of this visit may choose a reading anchor.
#[derive(Clone, Copy)]
struct DetailAchievementShift {
    app: AppId,
    epoch: u64,
    visit: Option<Id>,
    frame: u64,
    expanded: bool,
    first_new: usize,
}

fn detail_achievement_shift_key(ctx: &egui::Context) -> Id {
    private_ui_id(("detail-achievement-shift", ctx.viewport_id()))
}

fn take_detail_achievement_shift(
    ctx: &egui::Context, app: AppId, epoch: u64, visit: Option<Id>,
) -> Option<DetailAchievementShift> {
    if ctx.will_discard() {
        return None;
    }
    let (key, frame) = (detail_achievement_shift_key(ctx), ctx.cumulative_frame_nr());
    ctx.data_mut(|d| {
        let shift = d.get_temp::<DetailAchievementShift>(key)?;
        if shift.frame == frame {
            return None;
        }
        d.remove::<DetailAchievementShift>(key);
        (shift.frame.checked_add(1) == Some(frame)
            && shift.app == app && shift.epoch == epoch && shift.visit == visit)
            .then_some(shift)
    })
}

fn detail_achievement_toggle_id(app: AppId) -> Id {
    Id::unique(("bp-steam-detail-ach-expand", app))
}

fn restore_detail_achievement_stop(bp: &mut BigPicture, ui: &Ui, id: Id, rect: Rect, clip: Rect) {
    bp.focus.current = Some(id);
    bp.focus.by_pointer = false;
    // The host uses DetailReveal with this pass's body clip, including the
    // pinned tab, not the preceding Show more/less position.
    bp.focus.moved = !clip.intersect(ui.clip_rect()).contains_rect(rect);
    if bp.focus.moved {
        ui.ctx().request_repaint();
    }
}

#[derive(Clone, Copy, Default)]
struct AchievementAttempt {
    observed: Option<(Id, f64)>,
}

impl AchievementAttempt {
    fn observe(&mut self, scope: Option<Id>, asked: bool, now: f64) -> Option<f64> {
        // BigPicture removes this app from asked on an actual eligible
        // Event::Achievements. Do not clear or fabricate a cache receipt here.
        let Some(key) = scope.filter(|_| asked) else {
            self.observed = None;
            return None;
        };
        let since = match self.observed {
            Some((current, since)) if current == key => since,
            _ => {
                self.observed = Some((key, now));
                now
            }
        };
        Some(DETAIL_ACHIEVEMENT_TIMEOUT - (now - since).max(0.0))
    }
}

fn detail_achievement_binding(
    bp: &BigPicture, f: &Frame<'_>, model: &GameDetailModel, language: &str,
) -> Option<Id> {
    if !bp.is_steam_skin() || bp.in_game() || f.app.demo || model.is_soundtrack
        || model.app_id == 0 || model.active_tab != DetailTab::YourStuff
        || bp.page() != super::super::Page::Game(model.app_id)
    {
        return None;
    }
    let state = &f.app.state;
    let owner = crate::offline_ui::session_owner(state)?;
    Some(Id::unique((
        "detail-achievement-owner",
        owner,
        state.account.as_str(),
        state.playing_revision,
        model.app_id,
        bp.page_since.to_bits(),
        bp.page_focus_epoch,
        language,
    )))
}

fn detail_retry_input(bp: &BigPicture, ui: &Ui, f: &Frame<'_>) -> bool {
    ui.is_enabled() && ui.is_visible() && ui.opacity() >= 0.99 && !f.app.exiting
        && bp.game_gear_menu.is_none() && !f.lb && !f.rb && !f.start
}

fn detail_achievement_view(
    bp: &BigPicture, ui: &Ui, f: &Frame<'_>, model: &GameDetailModel, primary: Id,
) -> Option<AchievementView> {
    if !bp.is_steam_skin() || bp.in_game() || model.is_soundtrack
        || model.active_tab != DetailTab::YourStuff
    {
        return None;
    }
    let key = detail_achievement_binding(bp, f, model, i18n::language().steam_name());
    let marker = Id::unique(("detail-achievement-attempt", ui.ctx().viewport_id()));
    let remaining = ui.ctx().data_mut(|data| {
        let mut attempt = data.get_temp::<AchievementAttempt>(marker).unwrap_or_default();
        let remaining = attempt.observe(key, bp.asked.contains(&model.app_id), f.now);
        data.insert_temp(marker, attempt);
        remaining
    });
    let Some(key) = key else {
        return Some(AchievementView {
            read: AchievementRead::Unavailable,
            keep_summary: false,
            retry: None,
            show_rarity: false,
            hidden_locked_count: 0,
            disclosed_total: None,
        });
    };
    let state = &f.app.state;
    let refresh_failed = state.achievement_refresh_failed.contains(&model.app_id);
    let (cache, hidden_locked_count, disclosed_total) = match state.achievement_list.get(&model.app_id) {
        None => (AchievementCache::Missing, 0, None),
        Some(Err(_)) => (AchievementCache::Failed, 0, None),
        Some(Ok(rows)) => {
            let hidden_locked = rows.iter().filter(|a| a.hidden && !a.unlocked).count();
            let disclosed = rows.len().saturating_sub(hidden_locked);
            (
                AchievementCache::Ready {
                    empty: rows.is_empty(),
                    refresh_failed,
                },
                hidden_locked,
                Some(disclosed),
            )
        }
    };
    let online = state.online();
    if let Some(left) = remaining.filter(|left| online && left.is_finite() && *left > 0.0) {
        ui.ctx().request_repaint_after(Duration::from_secs_f64(left));
    }
    let read = AchievementRead::of(cache, online, remaining);
    Some(AchievementView {
        read,
        keep_summary: cache.keep_summary(),
        // The shared primary scope carries the live login epoch; only the
        // input intent depends on it, not the timeout for this observed read.
        retry: (online && read.retryable() && detail_retry_input(bp, ui, f))
            .then(|| key.with(primary)),
        show_rarity: online && !refresh_failed,
        hidden_locked_count,
        disclosed_total,
    })
}

fn retry_detail_achievements(
    bp: &mut BigPicture, ui: &Ui, f: &mut Frame<'_>, model: &GameDetailModel, observed: Id,
) {
    if ui.ctx().current_pass_index() != 0 || ui.ctx().will_discard() {
        return;
    }
    let language = i18n::language().steam_name();
    let Some(scope) = detail_achievement_binding(bp, f, model, language) else {
        return;
    };
    let primary = super::super::screens::detail_primary_scope(bp, f, model.app_id).legacy_key;
    if detail_achievement_view(bp, ui, f, model, primary).and_then(|view| view.retry) != Some(observed) {
        return;
    }
    // First/refresh failures require the real event to release asked. An
    // expired request may be replaced only by an explicit fresh activation.
    let app_id = model.app_id;
    bp.asked.insert(app_id);
    let marker = Id::unique(("detail-achievement-attempt", ui.ctx().viewport_id()));
    ui.ctx().data_mut(|data| {
        data.insert_temp(marker, AchievementAttempt { observed: Some((scope, f.now)) });
    });
    f.app.client.send(client::Command::LoadAchievements { app_id, language: language.to_owned() });
    ui.ctx().request_repaint();
}

fn paint_achievement_empty_card(
    p: &Painter,
    left: f32,
    top: f32,
    width: f32,
    clip: Rect,
    s: f32,
) -> f32 {
    let pad_x = (14.0 * s).min((width * 0.1).max(4.0));
    let pad_y = 12.0 * s;
    let inner = (width - 2.0 * pad_x).max(1.0);
    let title_txt = format!("{}  {}", icons::TROPHY, t!("No achievements"));
    let desc_txt = t!("This game has no achievements.");
    let title = detail_wrapped_galley(
        p,
        title_txt,
        w::font_bold(SpTypography::FIELD_DESC * s),
        SpPalette::FIELD_LABEL,
        inner,
    );
    let desc = detail_wrapped_galley(
        p,
        desc_txt,
        w::font(SpTypography::FIELD_DESC * s),
        SpPalette::GREYNEUTRAL_11,
        inner,
    );
    let h = (pad_y * 2.0 + title.size().y + 5.0 * s + desc.size().y).max(64.0 * s);
    let card = Rect::from_min_size(pos2(left, top), vec2(width, h));
    let clipped = clip.intersect(card);
    if clipped.is_positive() {
        let p = p.with_clip_rect(clipped);
        p.rect_filled(card, CornerRadius::ZERO, SpPalette::GREYNEUTRAL_10.gamma_multiply(0.20));
        let title_y = card.top() + pad_y;
        let desc_y = title_y + title.size().y + 5.0 * s;
        p.galley(pos2(card.left() + pad_x, title_y), title, SpPalette::FIELD_LABEL);
        p.galley(pos2(card.left() + pad_x, desc_y), desc, SpPalette::GREYNEUTRAL_11);
    }
    h
}

fn draw_detail_achievement_read(
    bp: &mut BigPicture, ui: &Ui, rect: Rect, clip: Rect, view: AchievementView, s: f32,
) -> (f32, bool) {
    if view.read == AchievementRead::Empty {
        let h = paint_achievement_empty_card(ui.painter(), rect.left(), rect.top(), rect.width(), clip, s);
        return (h, false);
    }
    let label = match view.read {
        AchievementRead::Unavailable => t!("Achievements are unavailable."),
        AchievementRead::Initial => t!("Achievements have not been loaded."),
        AchievementRead::Offline => t!("Achievements are unavailable offline."),
        AchievementRead::Loading => t!("Loading achievements…"),
        AchievementRead::Refreshing => t!("Refreshing achievements…"),
        AchievementRead::Failed => t!("Could not load achievements."),
        AchievementRead::CachedFailure => t!("Could not refresh achievements. Showing saved results."),
        AchievementRead::TimedOut => t!("The achievement request timed out."),
        AchievementRead::Empty | AchievementRead::Ready => return (0.0, false),
    };
    if let Some(key) = view.retry {
        let row = key.with("retry-row");
        let retry_txt = t!("Retry");
        let wrapped = photo_meta_wrap(ui.painter(), rect.width(), label, retry_txt, s);
        let h = wrapped.as_ref().map_or(rect.height(), |(title_g, hint_g)| {
            rect.height().max(title_g.size().y + 4.0 * s + hint_g.size().y + 18.0 * s)
        });
        let row_rect = Rect::from_min_size(rect.min, vec2(rect.width(), h));
        // A controller confirm must already own this row; a pointer hover or
        // directional move in the same frame must not turn it into a retry.
        let controller_eligible = bp.focus.current == Some(row)
            && !bp.focus.by_pointer && !bp.focus.moved;
        let hit = if let Some((title_g, hint_g)) = wrapped {
            let hit = bp.focus.item(ui, row, row_rect, clip, super::super::focus::Place::Page);
            let visible = clip.intersect(row_rect);
            if visible.is_positive() {
                let p = ui.painter().with_clip_rect(visible);
                let bg = if hit.focused { SpPalette::FOCUS_BG } else { SpPalette::GREYNEUTRAL_6.gamma_multiply(0.55) };
                p.rect_filled(row_rect, CornerRadius::ZERO, bg);
                let ink = if hit.focused { SpPalette::FOCUS_INK } else { SpPalette::GREYNEUTRAL_12 };
                let hint_ink = if hit.focused { SpPalette::FOCUS_INK } else { SpPalette::BLUE_8 };
                let pad_x = (14.0 * s).min((row_rect.width() * 0.1).max(4.0));
                let origin = pos2(row_rect.left() + pad_x, row_rect.top() + 9.0 * s);
                let hint_y = origin.y + title_g.size().y + 4.0 * s;
                p.galley(origin, title_g, ink);
                p.galley(pos2(origin.x, hint_y), hint_g, hint_ink);
                p.line_segment([row_rect.left_bottom(), row_rect.right_bottom()],
                    Stroke::new(s.max(1.0), SpPalette::FIELD_SEPARATOR));
            }
            hit
        } else {
            primitives::sp_row_action(
                ui, &mut bp.focus, row, row_rect, clip, label,
                None, Some(retry_txt), false, s,
            )
        };
        let accepted = observe_detail_gesture(
            ui, "detail-achievement-retry-gesture", Some(key), row_rect, clip, &hit,
            ui.is_visible() && ui.opacity() >= 0.99, controller_eligible,
        );
        (h, accepted)
    } else {
        let h = draw_photo_meta_row(ui, rect, clip, t!("Achievements"), label, None, s);
        (h, false)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DetailRead { NotRequested, InFlight, Empty, Ready, Failed }

/// Publisher feed has its own verified-read receipt and no input authority.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PublisherNewsRead { Pending, Unavailable, ConfirmedEmpty, Ready }

impl PublisherNewsRead {
    fn from_receipt(read: Result<Option<usize>, ()>, has_rows: bool) -> Self {
        match read {
            Ok(None) => Self::Pending,
            Err(()) => Self::Unavailable,
            Ok(Some(0)) => Self::ConfirmedEmpty,
            Ok(Some(_)) if has_rows => Self::Ready,
            // Verified nonempty raw data with no admissible visible GID
            // is not an authoritative empty publication.
            Ok(Some(_)) => Self::Unavailable,
        }
    }

    fn label(self) -> Option<String> {
        let text = match self {
            Self::Pending => t!("Loading…"),
            Self::Unavailable => t!("Unavailable"),
            Self::ConfirmedEmpty => t!("No news for this game yet."),
            Self::Ready => return None,
        };
        // Existing translated keys, independent of any friend/social label.
        Some(format!("{} · {}: {text}", t!("Publisher"), t!("News")))
    }
}

fn paint_publisher_news_receipt(ui: &Ui, area: Rect, clip: Rect,
    read: Option<PublisherNewsRead>, s: f32) -> f32
{
    let Some(label) = read.and_then(PublisherNewsRead::label) else { return 0.0; };
    let p = ui.painter();
    let pad = 8.0 * s;
    let ink = SpPalette::FIELD_LABEL;
    let mut job = egui::text::LayoutJob::simple(label, w::font(14.0 * s), ink,
        (area.width() - 2.0 * pad).max(1.0));
    job.wrap.break_anywhere = true;
    let galley = p.layout_job(job);
    let height = galley.size().y + 2.0 * pad;
    let rect = Rect::from_min_size(area.min, vec2(area.width(), height));
    let visible = rect.intersect(clip).intersect(ui.clip_rect());
    if visible.is_positive() {
        p.with_clip_rect(visible).galley(rect.min + vec2(pad, pad), galley, ink);
    }
    // Always contribute full measured height, even while scrolled offscreen.
    // No interact(), focus registration, read stop, retry or open target.
    height
}

fn activity_read_state(state: &client::State, app_id: AppId, language: &str) -> DetailRead {
    match state.app_user_news.get(&(app_id, language.to_owned())) {
        None => DetailRead::NotRequested,
        Some(None) => DetailRead::InFlight,
        Some(Some(Err(_))) => DetailRead::Failed,
        Some(Some(Ok(rows))) if rows.is_empty() => DetailRead::Empty,
        Some(Some(Ok(_))) => DetailRead::Ready,
    }
}

fn friends_gameplay_read_state(state: &client::State, app_id: AppId) -> DetailRead {
    match state.friends_gameplay.get(&app_id) {
        None => DetailRead::NotRequested,
        Some(None) => DetailRead::InFlight,
        Some(Some(Err(_))) => DetailRead::Failed,
        Some(Some(Ok(groups))) if groups.in_game.is_empty() && groups.played_recently.is_empty()
            && groups.played_ever.is_empty() && groups.owns.is_empty()
            && groups.in_wishlist.is_empty() => DetailRead::Empty,
        Some(Some(Ok(_))) => DetailRead::Ready,
    }
}

#[derive(Clone, Copy)]
struct ActivityReadView {
    read: DetailRead,
    retry: Option<Id>,
}

// Gameplay information is its own read, not a language-specific news feed.
fn detail_friends_retry_binding(bp: &BigPicture, state: &client::State,
    model: &GameDetailModel, demo: bool, identity_epoch: u64) -> Option<Id> {
    let owner = crate::offline_ui::session_owner(state)?;
    if !bp.is_steam_skin() || bp.in_game() || demo || model.is_soundtrack
        || model.app_id == 0 || !state.online() || state.launch_epoch == 0
        || bp.page() != Page::Game(model.app_id) || bp.steam_detail_tab != DetailTab::Activity
        || model.active_tab != DetailTab::Activity
        || friends_gameplay_read_state(state, model.app_id) != DetailRead::Failed
    {
        return None;
    }
    Some(private_ui_id(("detail-friends-gameplay-retry", owner, state.launch_epoch, identity_epoch,
        model.app_id, bp.page_focus_epoch, bp.page_since.to_bits(), detail_language())))
}

fn friend_gameplay_retry_surface(bp: &BigPicture, ui: &Ui, f: &Frame<'_>) -> bool {
    detail_retry_input(bp, ui, f) && bp.menu.is_none() && bp.quick_access.is_none()
        && !bp.launch_modal_owns_input() && !bp.pin_modal_open() && !bp.is_lock_screen_active()
        && !bp.cloud_conflict.is_open() && !f.app.overlay.is_visible()
        && super::super::handoff::focused(ui.ctx())
        && ui.ctx().current_pass_index() == 0 && !ui.ctx().will_discard()
}

fn retry_detail_friends_gameplay(bp: &BigPicture, state: &mut client::State,
    model: &GameDetailModel, demo: bool, identity_epoch: u64, observed: Id)
    -> Option<client::Command> {
    if detail_friends_retry_binding(bp, state, model, demo, identity_epoch) != Some(observed) {
        return None;
    }
    // Set pending before dispatch; another activation cannot retry the same
    // failed read, and neither news nor any other game's cache is touched.
    state.friends_gameplay.insert(model.app_id, None);
    Some(client::Command::LoadFriendsGameplayInfo { app_id: model.app_id })
}

fn detail_friends_retry_id(app_id: AppId) -> Id {
    Id::unique(("bp-detail-retry-friends-gameplay", app_id))
}

fn draw_detail_friends_receipt(bp: &mut BigPicture, ui: &Ui, area: Rect, clip: Rect,
    app_id: AppId, state: Option<ActivityReadView>, s: f32, interactive: bool)
    -> (f32, Option<Id>) {
    let Some(state) = state else { return (0.0, None); };
    let label = match state.read {
        DetailRead::InFlight => t!("Loading friends…").to_owned(),
        DetailRead::Failed => format!("{} · {}", t!("Friends"), t!("Failed")),
        // Preserve the ordinary successful/empty stock friend layout.
        _ => return (0.0, None),
    };
    let row_h = paint::row_height(SpMetrics::FIELD_ROW_HEIGHT, s).max(paint::MIN_HIT_TARGET_PX);
    let rect = Rect::from_min_size(area.min, vec2(area.width(), row_h));
    let retry = if let Some(binding) = state.retry.filter(|_| state.read == DetailRead::Failed) {
        let id = detail_friends_retry_id(app_id);
        let controller = detail_secondary_controller(bp, id);
        let clean_projection = ui.input(|i| {
            let projection = super::super::input::primary_projection(&i.raw.events, i.pointer.primary_down());
            projection.retired.is_none() && !(projection.down_edge && projection.up_edge)
                && i.raw.focused && i.viewport().focused != Some(false)
                && i.viewport().minimized != Some(true)
                && !i.raw.events.iter().any(|event| matches!(event, egui::Event::WindowFocused(false)))
        });
        let hit_clip = if interactive && clean_projection { detail_action_slot_clip(ui, rect, clip) }
            else { Rect::NOTHING };
        let hit = primitives::sp_row_action(ui, &mut bp.focus, id, rect, hit_clip, &label,
            None, Some(t!("Retry")), false, s);
        let accepted = observe_detail_gesture(ui, ("detail-friends-gameplay-retry", id),
            Some(binding), rect, clip, &hit, interactive && clean_projection && hit_clip.is_positive(), controller);
        if accepted { bp.focus.take_press(); }
        accepted.then_some(binding)
    } else {
        let p = ui.painter().with_clip_rect(clip.intersect(rect));
        paint::line(&p, rect.left_center(), Align2::LEFT_CENTER, &label,
            w::font(SpTypography::FIELD_DESC * s), SpPalette::GREYNEUTRAL_11, rect.width());
        None
    };
    (row_h + 8.0 * s, retry)
}

fn detail_activity_retry_binding(
    bp: &BigPicture, f: &Frame<'_>, model: &GameDetailModel, language: &str,
) -> Option<Id> {
    let state = &f.app.state;
    let owner = crate::offline_ui::session_owner(state)?;
    if !bp.is_steam_skin() || bp.in_game() || f.app.demo || model.is_soundtrack
        || model.app_id == 0 || !state.online() || state.launch_epoch == 0
        || bp.page() != Page::Game(model.app_id) || bp.steam_detail_tab != DetailTab::Activity
        || model.active_tab != DetailTab::Activity
        || activity_read_state(state, model.app_id, language) != DetailRead::Failed
    {
        return None;
    }
    Some(private_ui_id(("detail-activity-retry", owner, state.launch_epoch, model.app_id,
        bp.page_focus_epoch, bp.page_since.to_bits(), language)))
}

fn detail_activity_retry_id(app_id: AppId) -> Id {
    Id::unique(("bp-detail-retry-activity", app_id))
}

fn draw_detail_activity_receipt(
    bp: &mut BigPicture, ui: &Ui, area: Rect, clip: Rect,
    app_id: AppId, state: Option<ActivityReadView>, s: f32, interactive: bool,
) -> (f32, Option<Id>) {
    let Some(state) = state else { return (0.0, None); };
    let label = match state.read {
        DetailRead::NotRequested => t!("Activity has not been loaded."),
        DetailRead::InFlight => t!("Loading activity…"),
        DetailRead::Empty => t!("No activity yet"),
        DetailRead::Failed => t!("Could not load activity."),
        DetailRead::Ready => return (0.0, None),
    };
    let row_h = paint::row_height(SpMetrics::FIELD_ROW_HEIGHT, s);
    let rect = Rect::from_min_size(area.min, vec2(area.width(), row_h));
    let retry = if let Some(binding) = state.retry.filter(|_| state.read == DetailRead::Failed) {
        let id = detail_activity_retry_id(app_id);
        let controller = detail_secondary_controller(bp, id);
        // Keep the logical focus row so scrolling can uncover it. Focus::item
        // can consume A while fully clipped; that is a reveal, not a retry.
        let hit_clip = if interactive { detail_secondary_hit_clip(ui, rect, clip) } else { Rect::NOTHING };
        let hit = primitives::sp_row_action(ui, &mut bp.focus, id, rect, hit_clip, label,
            None, Some(t!("Retry")), false, s);
        observe_detail_gesture(ui, ("detail-activity-retry", id), Some(binding), rect, clip,
            &hit, interactive && hit_clip.is_positive(), controller).then_some(binding)
    } else {
        let p = ui.painter().with_clip_rect(clip.intersect(rect));
        paint::line(&p, rect.left_center(), Align2::LEFT_CENTER, label,
            w::font(SpTypography::FIELD_DESC * s), SpPalette::GREYNEUTRAL_11, rect.width());
        None
    };
    (row_h + 8.0 * s, retry)
}

#[test]
fn detail_achievement_reads_distinguish_receipts_and_keep_cached_success() {
    use AchievementCache::{Failed, Missing, Ready};
    use AchievementRead as Read;
    let list = Ready { empty: false, refresh_failed: false };
    let stale = Ready { empty: false, refresh_failed: true };
    let empty = Ready { empty: true, refresh_failed: false };
    assert_eq!(Read::of(Missing, true, None), Read::Initial);
    assert_eq!(Read::of(Missing, true, Some(1.0)), Read::Loading);
    assert_eq!(Read::of(Missing, false, Some(-1.0)), Read::Offline);
    assert_eq!(Read::of(Failed, true, None), Read::Failed);
    assert_eq!(Read::of(list, true, None), Read::Ready);
    assert_eq!(Read::of(empty, true, None), Read::Empty);
    assert_eq!(Read::of(empty, false, None), Read::Empty);
    assert_eq!(Read::of(stale, true, None), Read::CachedFailure);
    assert_eq!(Read::of(stale, true, Some(1.0)), Read::Refreshing);
    assert_eq!(Read::of(stale, true, Some(0.0)), Read::TimedOut);
    assert_eq!(Read::of(stale, false, Some(-1.0)), Read::CachedFailure);
    assert!(stale.keep_summary() && list.keep_summary() && Failed.keep_summary());
    assert!(!empty.keep_summary());
    assert_eq!(Read::of(Ready { empty: true, refresh_failed: true }, true, None), Read::CachedFailure);
    assert!(!Read::Loading.retryable() && !Read::Refreshing.retryable());
    assert!(Read::Failed.retryable() && Read::CachedFailure.retryable() && Read::TimedOut.retryable());
}

#[test]
fn detail_achievement_attempt_uses_asked_receipt_and_scoped_timeout() {
    let old = Id::new((1_u64, 2_u64, 570_u32, 3_u64, "english"));
    let mut attempt = AchievementAttempt::default();
    assert_eq!(attempt.observe(Some(old), true, 1.0), Some(10.0));
    assert_eq!(attempt.observe(Some(old), true, 10.0), Some(1.0));
    assert_eq!(attempt.observe(Some(old), true, 11.0), Some(0.0));
    assert_eq!(attempt.observe(Some(old), false, 11.0), None);
    assert_eq!(attempt.observe(Some(old), true, 12.0), Some(10.0));
    for new in [
        Id::new((4_u64, 2_u64, 570_u32, 3_u64, "english")),
        Id::new((1_u64, 5_u64, 570_u32, 3_u64, "english")),
        Id::new((1_u64, 2_u64, 571_u32, 3_u64, "english")),
        Id::new((1_u64, 2_u64, 570_u32, 6_u64, "english")),
        Id::new((1_u64, 2_u64, 570_u32, 3_u64, "schinese")),
    ] {
        let _ = attempt.observe(Some(old), true, 0.0);
        assert!(attempt.observe(Some(old), true, 30.0).is_some_and(|left| left <= 0.0));
        assert_eq!(attempt.observe(Some(new), true, 31.0), Some(10.0));
        assert_eq!(attempt.observe(None, true, 32.0), None);
    }
}

#[test]
fn detail_achievement_retry_mixed_input_does_not_adopt_stale_row() {
    let before = Id::new(("retry", 1));
    let after = Id::new(("retry", 2));
    let mut gesture = DetailPrimaryGesture::default();
    assert!(!gesture.observe(1, Some(before), true, false, true, false, false, true));
    assert!(!gesture.observe(2, Some(before), false, true, true, false, false, true));
    assert!(!gesture.observe(3, Some(before), false, true, false, true, false, true));
    assert!(!gesture.observe(4, Some(before), true, true, true, false, false, false));
    assert!(!gesture.observe(5, Some(after), false, true, false, true, true, true));
    assert!(!gesture.observe(6, None, false, false, false, false, false, true));
    assert!(!gesture.observe(7, Some(after), false, false, false, false, false, true));
    assert!(gesture.observe(8, Some(after), false, false, false, false, false, true));
}

fn family_display_area_visible(clip: Rect, note: Rect, primary: Rect) -> bool {
    note.intersect(clip).is_positive() || primary.intersect(clip).is_positive()
}

#[test]
fn w49_detail_family_deadline_uses_visible_content_not_visit_alone() {
    let rect = |left, top, right, bottom| Rect::from_min_max(pos2(left, top), pos2(right, bottom));
    let clip = rect(0.0, 40.0, 200.0, 160.0);
    let beyond = rect(5.0, 160.0, 80.0, 179.0);
    let visible = rect(5.0, 128.0, 80.0, 181.0);
    let scrolled_above = rect(5.0, 0.0, 80.0, 40.0);
    assert!(family_display_area_visible(clip, visible, beyond));
    assert!(family_display_area_visible(clip, beyond, visible));
    assert!(!family_display_area_visible(clip, beyond, scrolled_above));
    assert!(!family_display_area_visible(Rect::NOTHING, visible, visible));
}

// The painter and final dispatch must sample the identical visit-local
// negative guard. Nothing in this projection grants or reserves a copy.
fn current_family_detail(ui: &Ui, state: &client::State, app: AppId) -> (Option<FamilyDetail>, Option<Instant>) {
    let key = Id::unique(("detail-family-recheck", ui.ctx().viewport_id()));
    let mut cache = ui.ctx().data(|d| d.get_temp::<FamilyRecheck>(key)).unwrap_or_default();
    let detail = super::super::identity::family_detail_with_display_deadline(state, app, &mut cache);
    ui.ctx().data_mut(|d| d.insert_temp(key, cache));
    detail
}

fn family_primary_release_admitted(family: Option<&FamilyDetail>, opens_store: bool) -> bool {
    let remedy = family.and_then(|detail| detail.remedy);
    if opens_store { remedy == Some(FamilyRemedy::ViewStore) } else { remedy.is_none() }
}

/// Final admission for an ordinary start/transfer CTA or its Store remedy.
/// The existing client-side launch and catalogue checks still own permission.
pub(in crate::bigpicture) fn family_primary_release_current(
    bp: &BigPicture, ui: &Ui, f: &Frame<'_>, app: AppId, opens_store: bool,
) -> bool {
    if !bp.is_steam_skin() || bp.in_game() || f.app.demo || app == 0 { return true; }
    let (family, _) = current_family_detail(ui, &f.app.state, app);
    family_primary_release_admitted(family.as_ref(), opens_store)
}

fn family_primary_remedy(cta: &PrimaryCtaKind, family: Option<&FamilyDetail>) -> Option<FamilyRemedy> {
    if matches!(cta, PrimaryCtaKind::Play | PrimaryCtaKind::Install | PrimaryCtaKind::Update) {
        family.and_then(|evidence| evidence.remedy)
    } else {
        None // In particular, do not confiscate Cancel, Stop or an already-running local game.
    }
}

// A detail-specific availability retry owns only a bounded read lease. The
// roster RPC acknowledgement cannot stand in for a running-app observation.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum FamilyAvailabilityPhase { Idle, Waiting, Failed }

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct FamilyAvailabilityPaint {
    binding: Id,
    phase: FamilyAvailabilityPhase,
}

impl FamilyAvailabilityPaint {
    fn waiting(self) -> bool { self.phase == FamilyAvailabilityPhase::Waiting }
}

struct FamilyAvailabilityPending {
    _lease: client::family::FamilyRecheckLease,
    receipt: Option<tokio::sync::oneshot::Receiver<client::family::FamilyRecheckResult>>,
    deadline: Instant,
}

#[derive(Default)]
struct FamilyAvailabilityAttempt {
    current: Option<(Id, client::family::FamilyRecheckOffer)>,
    frame: u64,
    painted: Option<u64>,
    serial: u64,
    failed: bool,
    pending: Option<FamilyAvailabilityPending>,
}

impl FamilyAvailabilityAttempt {
    fn change_binding(&mut self) {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        self.serial = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        // A failed/no-queue request can rotate inside the same frame. Old ink
        // never witnesses the newly enabled Retry, even with the same visit.
        self.painted = None;
    }

    fn paint(&self) -> Option<FamilyAvailabilityPaint> {
        let (visit, _) = self.current.as_ref()?;
        Some(FamilyAvailabilityPaint {
            binding: private_ui_id(("detail-family-availability", *visit, self.serial)),
            phase: if self.pending.is_some() { FamilyAvailabilityPhase::Waiting }
                else if self.failed { FamilyAvailabilityPhase::Failed }
                else { FamilyAvailabilityPhase::Idle },
        })
    }

    fn observe(&mut self, next: Option<(Id, client::family::FamilyRecheckOffer)>,
        frame: u64, now: Instant) -> Option<FamilyAvailabilityPaint> {
        if self.current != next || (self.frame != frame && self.frame.checked_add(1) != Some(frame)) {
            self.pending = None;
            self.failed = false;
            self.current = next;
            self.painted = None;
            self.change_binding();
        }
        self.frame = frame;
        let failed = if let Some(pending) = self.pending.as_mut() {
            if now >= pending.deadline { true }
            else if let Some(receipt) = pending.receipt.as_mut() {
                use client::family::FamilyRecheckResult;
                match receipt.try_recv() {
                    // The request was acknowledged, not a copy readback.
                    // Keep waiting only for the normal independent reducer.
                    Ok(FamilyRecheckResult::Requested) => { pending.receipt = None; false }
                    Ok(FamilyRecheckResult::Failed) |
                    Err(tokio::sync::oneshot::error::TryRecvError::Closed) => true,
                    Err(tokio::sync::oneshot::error::TryRecvError::Empty) => false,
                }
            } else { false }
        } else { false };
        if failed {
            self.pending = None;
            self.failed = true;
            self.change_binding();
        }
        self.paint()
    }

    fn mark_painted(&mut self, frame: u64, paint: FamilyAvailabilityPaint) {
        if self.frame == frame && self.paint() == Some(paint) { self.painted = Some(frame); }
    }

    fn may_issue(&self, frame:u64, paint:FamilyAvailabilityPaint, visit:Id,
        offer:&client::family::FamilyRecheckOffer) -> bool {
        self.frame == frame && self.painted == Some(frame) && self.pending.is_none()
            && self.paint() == Some(paint) && self.current.as_ref().is_some_and(|(v,o)| *v == visit && o == offer)
    }

    fn start(&mut self, receipt: Option<(client::family::FamilyRecheckLease,
        tokio::sync::oneshot::Receiver<client::family::FamilyRecheckResult>)>, now:Instant) {
        self.failed=receipt.is_none();
        self.pending=receipt.map(|(lease,receipt)|FamilyAvailabilityPending{
            _lease:lease, receipt:Some(receipt), deadline:now+Duration::from_secs(15)});
        self.change_binding();
    }
}

type FamilyAvailabilityCell = std::sync::Arc<std::sync::Mutex<FamilyAvailabilityAttempt>>;

fn family_availability_key(ctx:&egui::Context) -> Id {
    Id::unique(("detail-family-availability-attempt",ctx.viewport_id()))
}

fn family_availability_visit(bp:&BigPicture,ui:&Ui,f:&Frame<'_>) -> Option<Id> {
    let Page::Game(app)=bp.page() else {return None;};
    if app==0 || !bp.active || !bp.is_steam_skin() || bp.in_game()
        || f.app.demo || f.app.exiting || !f.app.state.online()
        || !detail_retry_input(bp,ui,f) || !super::super::handoff::focused(ui.ctx())
        || bp.menu.is_some() || bp.quick_access.is_some() || bp.osk_open()
        || bp.launch_modal_owns_input() || bp.pin_modal_open() || bp.is_lock_screen_active()
        || bp.cloud_conflict.is_open() || bp.activate_product.is_open()
        || bp.guide_chord_sheet || f.app.overlay.is_visible()
    {return None;}
    Some(private_ui_id((ui.ctx().viewport_id(),f.app.state.steam_id,f.app.state.launch_epoch,
        f.app.qam_identity_epochs().0,app,bp.page_focus_epoch,bp.page_since.to_bits())))
}

fn family_availability_cell(ctx:&egui::Context, create:bool)->Option<FamilyAvailabilityCell> {
    let key=family_availability_key(ctx); // outside egui data lock
    ctx.data_mut(|d| {
        if let Some(cell)=d.get_temp::<FamilyAvailabilityCell>(key){Some(cell)}
        else if create {let cell=FamilyAvailabilityCell::default();d.insert_temp(key,cell.clone());Some(cell)}
        else{None}
    })
}

fn clear_family_availability(ctx:&egui::Context) {
    let key=family_availability_key(ctx);
    ctx.data_mut(|d|d.remove::<FamilyAvailabilityCell>(key));
}

/// The all-page owner retires a prior family-specific lease before drawing
/// another route. A previously authorized read may already have reached
/// Steam; dropping its lease neither rolls back nor claims a new result.
pub(in crate::bigpicture) fn retire_family_availability_elsewhere(bp:&BigPicture,ui:&Ui,f:&Frame<'_>) {
    let visit=family_availability_visit(bp,ui,f);
    let Some(cell)=family_availability_cell(ui.ctx(),false) else{return;};
    let live=cell.lock().is_ok_and(|state|state.current.as_ref().is_some_and(|(v,offer)|
        Some(*v)==visit && offer.matches(&f.app.state)
        && (state.frame==ui.ctx().cumulative_frame_nr()
            || state.frame.checked_add(1)==Some(ui.ctx().cumulative_frame_nr()))));
    if !live {clear_family_availability(ui.ctx());}
}

fn observe_family_availability(ui:&Ui,visit:Option<Id>,
    offer:Option<client::family::FamilyRecheckOffer>)->Option<FamilyAvailabilityPaint> {
    let next=visit.zip(offer);
    if next.is_none(){clear_family_availability(ui.ctx());return None;}
    let cell=family_availability_cell(ui.ctx(),true)?;
    let mut state=cell.lock().ok()?;
    let paint=state.observe(next,ui.ctx().cumulative_frame_nr(),Instant::now());
    if paint.is_some_and(FamilyAvailabilityPaint::waiting) {
        ui.ctx().request_repaint_after(Duration::from_millis(100));
    }
    paint
}

fn note_family_availability_paint(ctx:&egui::Context,paint:FamilyAvailabilityPaint) {
    if let Some(cell)=family_availability_cell(ctx,false) {
        if let Ok(mut state)=cell.lock(){state.mark_painted(ctx.cumulative_frame_nr(),paint);}
    }
}

fn family_availability_painted(ctx:&egui::Context)->bool {
    family_availability_cell(ctx,false).is_some_and(|cell|cell.lock().is_ok_and(|state|
        state.painted==Some(ctx.cumulative_frame_nr())))
}

fn issue_family_availability(bp:&BigPicture,ui:&Ui,f:&Frame<'_>,
    cta:&PrimaryCtaKind,paint:FamilyAvailabilityPaint,app:AppId) {
    let Some(visit)=family_availability_visit(bp,ui,f) else{return;};
    if bp.page()!=Page::Game(app) || ui.ctx().current_pass_index()!=0 || ui.ctx().will_discard(){return;}
    // A painted Retry/Recheck may have become Play, a fresh conflict, or a
    // non-launchable CTA before release. Recheck the same live projection;
    // do not forward this contact to its replacement or dispatch a stale read.
    let (detail, _) = current_family_detail(ui, &f.app.state, app);
    if !matches!(family_primary_remedy(cta, detail.as_ref()),
        Some(FamilyRemedy::NoAction | FamilyRemedy::ReviewCopies))
    {
        clear_family_availability(ui.ctx());
        return;
    }
    if cfg!(all(target_os = "linux", target_arch = "aarch64"))
        && matches!(cta, PrimaryCtaKind::Play)
        && family_primary_remedy(cta, detail.as_ref()) == Some(FamilyRemedy::NoAction)
        && super::game_menus::FamilyPreferenceRecovery::current(&f.app.state, app).is_some()
    {
        clear_family_availability(ui.ctx());
        return;
    }
    let Some(offer)=client::family::FamilyRecheckOffer::current_availability(&f.app.state,app) else{
        clear_family_availability(ui.ctx());
        return;
    };
    let Some(cell)=family_availability_cell(ui.ctx(),false) else{return;};
    let Ok(mut state)=cell.lock() else{return;};
    if state.may_issue(ui.ctx().cumulative_frame_nr(),paint,visit,&offer) {
        // This existing actor API independently revalidates the exact
        // read-only catalogue/connection; no occupancy is updated here.
        state.start(f.app.client.try_recheck_family_copies(offer),Instant::now());
        ui.ctx().request_repaint();
    }
}

fn detail_family_remedy(cta:&PrimaryCtaKind,family:Option<&FamilyDetail>,
    retry:Option<FamilyAvailabilityPaint>)->Option<FamilyRemedy> {
    let original=family_primary_remedy(cta,family);
    if original==Some(FamilyRemedy::NoAction) && retry.is_some(){
        Some(FamilyRemedy::RetryAvailability)
    } else {original}
}

/// Keep the gesture key stable only while the actual review scope is
/// unchanged. The opaque ScopedValue compares the existing connection,
/// family incarnation/role/mutation/catalogue revision and exact app; none
/// of that private identity is serialized or added to the public label.
#[derive(Clone)]
struct FamilyReviewPaintBinding<W = client::family::ScopedValue<AppId>> {
    current: Option<(Id, W)>,
    turn: u64,
}

impl<W> Default for FamilyReviewPaintBinding<W> {
    fn default() -> Self { Self { current: None, turn: 0 } }
}

impl<W: Eq> FamilyReviewPaintBinding<W> {
    fn observe(&mut self, view: Option<Id>, witness: Option<W>) -> Option<Id> {
        let next = view.zip(witness);
        if self.current != next {
            self.current = next;
            self.turn = self.turn.wrapping_add(1).max(1);
        }
        self.current.as_ref().map(|(view, _)| private_ui_id(("detail-family-review-turn", *view, self.turn)))
    }
}

fn observe_family_review_binding(
    ui: &Ui, view: Option<Id>, witness: Option<client::family::ScopedValue<AppId>>,
) -> Option<Id> {
    let key = Id::unique(("detail-family-review-presentation", ui.ctx().viewport_id()));
    ui.ctx().data_mut(|d| {
        let mut state = d.get_temp::<FamilyReviewPaintBinding>(key).unwrap_or_default();
        let binding = state.observe(view, witness);
        d.insert_temp(key, state);
        binding
    })
}

fn observe_family_preference_binding(
    ui: &Ui, view: Option<Id>, witness: Option<super::game_menus::FamilyPreferenceRecovery>,
) -> Option<Id> {
    let key = Id::unique(("detail-family-preference-presentation", ui.ctx().viewport_id()));
    ui.ctx().data_mut(|d| {
        let mut state = d.get_temp::<FamilyReviewPaintBinding<super::game_menus::FamilyPreferenceRecovery>>(key)
            .unwrap_or_default();
        let binding = state.observe(view, witness).map(|binding| binding.with("preference-recovery"));
        d.insert_temp(key, state);
        binding
    })
}

#[derive(Clone, Copy, Default)]
struct DetailPrimaryGesture {
    // Frame zero is a real presentation. None alone means never observed.
    frame: Option<u64>,
    visible: Option<Id>,
    pressed: Option<Id>,
}

impl DetailPrimaryGesture {
    fn has_preceding_visible_frame(self, frame: u64) -> bool {
        self.visible.is_some()
            && self.frame.is_some_and(|last| last.checked_add(1) == Some(frame))
    }

    fn observe(&mut self, frame: u64, visible: Option<Id>, press: bool,
        inside: bool, down: bool, release: bool, clicked: bool, activation: bool) -> bool {
        if self.frame.is_some_and(|last| frame > last.saturating_add(1)) {
            self.visible = None;
            self.pressed = None;
        }
        // A changed/covered/absent action retires both witnesses, even if the
        // old action returns before button-up. No re-arm on a held press.
        if self.pressed != visible { self.pressed = None; }
        if press {
            self.pressed = if inside { visible } else { None };
        }
        let accepted = if release || clicked {
            activation && release && clicked && visible.is_some() && self.pressed == visible
        } else {
            activation && !down && !press && visible.is_some() && self.visible == visible
        };
        if release || !down { self.pressed = None; }
        self.visible = visible;
        self.frame = Some(frame);
        accepted
    }

    // Exact presented hit binding, not merely the current paint. Opening,
    // geometry changes, navigation and repeated egui passes cannot adopt an
    // input edge intended for a previous action.
    fn observe_presented(&mut self, frame: u64, visible: Option<Id>, press: bool,
        inside: bool, down: bool, release: bool, clicked: bool, activation: bool,
        navigation_batch: bool) -> bool
    {
        let stable = self.has_preceding_visible_frame(frame) && self.visible == visible;
        if !stable || navigation_batch { self.pressed = None; }
        if self.frame == Some(frame) {
            self.visible = None;
            self.pressed = None;
            return false;
        }
        self.observe(frame, visible, press, inside && stable && !navigation_batch,
            down, release, clicked, stable && !navigation_batch && activation)
    }
}

#[test]
fn w53_m29rl_frame_zero_witness_and_wrong_scope_release() {
    let a = Some(Id::new("held-primary-a"));
    let b = Some(Id::new("replacement-primary-b"));
    let mut g = DetailPrimaryGesture::default();
    // Opening input cannot act, but the first real paint can witness a later down.
    assert!(!g.observe_presented(0, a, false, false, false, false, false, true, false));
    assert!(!g.observe_presented(1, a, true, true, true, false, false, false, false));
    assert!(!g.observe_presented(2, a, false, true, true, false, false, false, false));
    assert!(g.observe_presented(3, a, false, true, false, true, true, true, false));
    assert!(!g.observe_presented(3, a, false, true, false, true, true, true, false));
    assert!(!g.observe_presented(4, a, false, false, false, false, false, false, false));
    assert!(!g.observe_presented(5, a, true, true, true, false, false, false, false));
    assert!(!g.observe_presented(6, b, false, true, false, true, true, true, false));
}

#[test]
fn w53_m31b_detail_primary_gesture_preceding_visible_frame_witness() {
    let a = Some(Id::new("detail-secondary-a"));
    // None frame (default or unframed) is never a preceding witness.
    assert!(!DetailPrimaryGesture::default().has_preceding_visible_frame(0));
    assert!(!DetailPrimaryGesture::default().has_preceding_visible_frame(1));
    assert!(!(DetailPrimaryGesture { frame: None, visible: a, pressed: None })
        .has_preceding_visible_frame(1));

    // Frame zero is a real presentation: it witnesses frame 1, not frame 0 or 2.
    let mut g = DetailPrimaryGesture::default();
    assert!(!g.observe_presented(0, a, false, false, false, false, false, true, false));
    assert!(!g.has_preceding_visible_frame(0));
    assert!(g.has_preceding_visible_frame(1));
    assert!(!g.has_preceding_visible_frame(2));

    // Non-visible observation at frame 0 or later cannot witness the next frame.
    let mut hidden = DetailPrimaryGesture::default();
    assert!(!hidden.observe_presented(0, None, false, false, false, false, false, true, false));
    assert!(!hidden.has_preceding_visible_frame(1));
    assert!(!hidden.observe_presented(1, None, false, false, false, false, false, true, false));
    assert!(!hidden.has_preceding_visible_frame(2));

    // u64::MAX cannot overflow or wrap to frame 0.
    let mut max_frame = DetailPrimaryGesture::default();
    assert!(!max_frame.observe_presented(u64::MAX, a, false, false, false, false, false, true, false));
    assert!(!max_frame.has_preceding_visible_frame(0));
    assert!(!max_frame.has_preceding_visible_frame(u64::MAX));
    assert!(!max_frame.observe_presented(0, a, false, false, false, false, false, true, false));
    assert!(!max_frame.observe_presented(u64::MAX, a, false, false, false, false, false, true, false));

    // Only the exact adjacent next frame passes; earlier, same, or skipped frames fail.
    let mut mid = DetailPrimaryGesture::default();
    assert!(!mid.observe_presented(5, a, false, false, false, false, false, true, false));
    assert!(!mid.has_preceding_visible_frame(4));
    assert!(!mid.has_preceding_visible_frame(5));
    assert!(mid.has_preceding_visible_frame(6));
    assert!(!mid.has_preceding_visible_frame(7));
}

fn primary_release_id(ui: &Ui) -> Id {
    Id::unique(("detail-primary-release", ui.ctx().viewport_id()))
}

pub(in crate::bigpicture) fn take_primary_release(ui: &Ui) -> Option<Id> {
    let key = primary_release_id(ui);
    ui.ctx().data_mut(|d| {
        let receipt = d.get_temp::<Id>(key);
        d.remove::<Id>(key);
        receipt
    })
}

fn detail_gesture_geometry(binding: Id, hit_rect: Rect, clip: Rect) -> Id {
    let geometry = |r: Rect| [r.left().to_bits(), r.top().to_bits(), r.right().to_bits(), r.bottom().to_bits()];
    private_ui_id((binding, geometry(hit_rect), geometry(clip)))
}

fn observe_detail_gesture(ui: &Ui, gesture: impl std::hash::Hash, binding: Option<Id>, rect: Rect, clip: Rect,
    hit: &super::super::focus::Hit, eligible: bool, controller_eligible: bool) -> bool {
    let hit_rect = detail_secondary_hit_rect(rect);
    let clip = clip.intersect(ui.clip_rect());
    let visible = if eligible && ui.is_enabled() && ui.is_visible() && ui.opacity() >= 0.99
        && super::super::handoff::focused(ui.ctx())
        && ui.ctx().current_pass_index() == 0 && !ui.ctx().will_discard()
        && primitives::rect_is_finite(hit_rect) && hit_rect.is_positive() && clip.contains_rect(hit_rect) {
        binding.map(|binding| detail_gesture_geometry(binding, hit_rect, clip))
    } else { None };
    let key = private_ui_id((gesture, ui.ctx().viewport_id()));
    let (press, inside, down, release) = ui.input(|i| (
        i.pointer.primary_pressed(),
        i.pointer.press_origin().or_else(|| i.pointer.interact_pos()).is_some_and(|p| hit_rect.contains(p)),
        i.pointer.primary_down(), i.pointer.primary_released(),
    ));
    let clicked = hit.response.as_ref().is_some_and(|r| r.clicked_by(egui::PointerButton::Primary));
    let frame = ui.ctx().cumulative_frame_nr();
    ui.ctx().data_mut(|d| {
        let mut gesture = d.get_temp::<DetailPrimaryGesture>(key).unwrap_or_default();
        let stable = gesture.has_preceding_visible_frame(frame) && gesture.visible == visible;
        let accepted = gesture.observe(frame, visible, press, inside && stable, down,
            release, clicked, stable && hit.activated && (clicked || controller_eligible));
        d.insert_temp(key, gesture);
        accepted
    })
}

#[derive(Clone, Copy, Hash)]
enum DetailSecondaryAction {
    Primary,
    RecheckFamilyAvailability,
    Stop,
    Controller,
    Gear { soundtrack: bool },
    Favorite { was_favorite: bool },
    Workshop,
    Compatibility,
    Achievements,
    GameInfoFeature(GameInfoFeature),
    Community(CommunityRoute),
    Tab { active: usize, target: usize },
}

#[derive(Clone, Copy, Hash)]
enum CommunityRoute { Hub, Guides, Discussions, Media, StoreShot }

#[derive(Clone, Copy)]
struct CommunityAdmission {
    scope: Option<Id>,
    workshop_scope: Option<Id>,
}

fn community_route_action(action: &GameDetailAction) -> Option<DetailSecondaryAction> {
    Some(match action {
        GameDetailAction::OpenCommunityHub => DetailSecondaryAction::Community(CommunityRoute::Hub),
        GameDetailAction::OpenGuides => DetailSecondaryAction::Community(CommunityRoute::Guides),
        GameDetailAction::OpenDiscussions => DetailSecondaryAction::Community(CommunityRoute::Discussions),
        GameDetailAction::OpenMedia => DetailSecondaryAction::Community(CommunityRoute::Media),
        GameDetailAction::OpenStoreShot(_) => DetailSecondaryAction::Community(CommunityRoute::StoreShot),
        GameDetailAction::OpenWorkshop => DetailSecondaryAction::Workshop,
        _ => return None,
    })
}

#[allow(clippy::too_many_arguments)]
fn community_route_hit(ui: &Ui, id: Id, admission: Option<CommunityAdmission>,
    action: DetailSecondaryAction, rect: Rect, clip: Rect, hit: &super::super::focus::Hit,
    eligible: bool, controller: bool, navigated: bool) -> bool {
    let Some(admission) = admission else {
        // The existing unscoped unit fixtures never reach actual dispatch;
        // keep their semantic ID/geometry tests separate from live admission.
        return cfg!(test) && !matches!(action, DetailSecondaryAction::Workshop) && hit.activated;
    };
    let scope = if matches!(action, DetailSecondaryAction::Workshop) {
        admission.workshop_scope
    } else { admission.scope };
    observe_detail_secondary(ui, id, scope, action, rect, clip, hit, eligible && scope.is_some(),
        controller, navigated)
}

// A gallery key alone is not the actual store snapshot receipt. Retire the
// old contact if same URL reappears under a new locale/account/generation.
fn community_shot_current(ui: &Ui, id: Id, shot: &StoreShot) -> bool {
    let key = private_ui_id(("detail-community-shot-receipt", id, ui.ctx().viewport_id()));
    ui.ctx().data_mut(|d| {
        let prior = d.get_temp::<crate::builtin::store::StoreShotScope>(key);
        let stable = prior.as_ref() == Some(&shot.scope);
        d.insert_temp(key, shot.scope.clone());
        stable
    })
}

fn detail_hit_rect_with_floor(rect: Rect, min: f32) -> Rect {
    Rect::from_center_size(rect.center(), vec2(rect.width().max(min), rect.height().max(min)))
}

fn detail_secondary_hit_rect(rect: Rect) -> Rect {
    detail_hit_rect_with_floor(rect, paint::MIN_HIT_TARGET_PX)
}

fn detail_secondary_hit_clip(ui: &Ui, rect: Rect, clip: Rect) -> Rect {
    let hit_rect = detail_secondary_hit_rect(rect);
    if primitives::rect_is_finite(hit_rect) && clip.contains_rect(hit_rect)
        && ui.clip_rect().contains_rect(hit_rect) { clip } else { Rect::NOTHING }
}

// The compact layout can paint individual slots narrower than the minimum
// touch target on an exceptionally small viewport. Do not let the focus
// system expand those slots into a neighboring action's hit region.
fn detail_action_slot_clip(ui: &Ui, rect: Rect, clip: Rect) -> Rect {
    detail_action_slot_clip_with_floor(ui, rect, clip, paint::MIN_HIT_TARGET_PX)
}

fn detail_action_slot_clip_with_floor(ui: &Ui, rect: Rect, clip: Rect, min: f32) -> Rect {
    let hit_rect = detail_hit_rect_with_floor(rect, min);
    if detail_action_slot_can_host_hit_with_floor(rect, min)
        && primitives::rect_is_finite(hit_rect) && clip.contains_rect(hit_rect) && ui.clip_rect().contains_rect(hit_rect) {
        clip
    } else { Rect::NOTHING }
}

fn detail_action_slot_can_host_hit(rect: Rect) -> bool {
    detail_action_slot_can_host_hit_with_floor(rect, paint::MIN_HIT_TARGET_PX)
}

fn detail_action_slot_can_host_hit_with_floor(rect: Rect, min: f32) -> bool {
    primitives::rect_is_finite(rect) && rect.is_positive()
        && rect.expand(0.01).contains_rect(detail_hit_rect_with_floor(rect, min))
}

fn detail_secondary_scope_key(primary: Id, bp: &BigPicture, f: &Frame<'_>, model: &GameDetailModel) -> Id {
    private_ui_id((primary, f.app.state.steam_id, f.app.state.launch_epoch,
        model.app_id, bp.page_focus_epoch, model.active_tab.index()))
}

fn detail_secondary_controller(bp: &BigPicture, id: Id) -> bool {
    // Use the host's actual fresh A/keyboard edge, not a repeated Enter or
    // synthetic footer confirmation, and never a moved/revealing focus.
    bp.recording_fresh_a && bp.focus.controller_press_on(id)
        && bp.focus.last_dir.is_none() && !bp.focus.moved
}

/// This applies only to the canonical action row. Its Select prompt may
/// describe the real hardware edge, not synthesize a future unbound press.
pub(super) fn action_row_footer_select(bp: &BigPicture, ctx: &egui::Context, app: AppId) -> Option<bool> {
    let Some(id) = bp.focus.current else { return Some(false); };
    if ![detail_play_id(app), detail_family_recheck_id(app), detail_stop_id(app),
        detail_controller_id(app), detail_gear_id(app), detail_favorite_id(app)].contains(&id)
    {
        // A body or tab target retains its own bindings. An absent old
        // target, including another app's row, cannot advertise Select.
        return (!bp.focus.exists(id)).then_some(false);
    }
    if ctx.current_pass_index() != 0 || ctx.will_discard()
        || bp.focus.reader_visible_focus(ctx) != Some(id)
    {
        return Some(false);
    }
    let viewport = ctx.viewport_id();
    let key = private_ui_id(("detail-secondary-gesture", id, viewport));
    let frame = ctx.cumulative_frame_nr_for(viewport);
    Some(ctx.data(|d| d.get_temp::<DetailPrimaryGesture>(key).is_some_and(|receipt|
        receipt.frame == Some(frame) && receipt.visible.is_some())))
}

// Like the primary CTA, an intent needs a live visible witness. A secondary
// control also seals its exact action value and geometry, including a pointer
// press's previous fully visible frame. Moving/scrolled/covered controls lose
// both witnesses; they can still register focus geometry for page reveal.
#[allow(clippy::too_many_arguments)]
fn observe_detail_secondary(ui: &Ui, id: Id, scope: Option<Id>, action: DetailSecondaryAction,
    rect: Rect, clip: Rect, hit: &super::super::focus::Hit, eligible: bool,
    controller_eligible: bool, navigation_batch: bool) -> bool {
    observe_detail_secondary_with_floor(ui,id,scope,action,rect,clip,hit,eligible,
        controller_eligible,navigation_batch,paint::MIN_HIT_TARGET_PX)
}

#[allow(clippy::too_many_arguments)]
fn observe_detail_secondary_with_floor(ui: &Ui, id: Id, scope: Option<Id>, action: DetailSecondaryAction,
    rect: Rect, clip: Rect, hit: &super::super::focus::Hit, eligible: bool,
    controller_eligible: bool, navigation_batch: bool, min_hit_points: f32) -> bool {
    let hit_rect = detail_hit_rect_with_floor(rect, min_hit_points);
    let geometry = |r: Rect| [r.left().to_bits(), r.top().to_bits(), r.right().to_bits(), r.bottom().to_bits()];
    let action_clip = if matches!(action,
        DetailSecondaryAction::Workshop | DetailSecondaryAction::RecheckFamilyAvailability)
    {
        detail_secondary_hit_clip(ui, rect, clip)
    } else {
        detail_action_slot_clip_with_floor(ui, rect, clip, min_hit_points)
    };
    let visible = if eligible && ui.is_enabled() && ui.is_visible() && ui.opacity() >= 0.99
        && ui.ctx().current_pass_index() == 0 && !ui.ctx().will_discard()
        && super::super::handoff::focused(ui.ctx()) && action_clip.is_positive()
    {
        scope.map(|scope| private_ui_id((scope, id, action, geometry(hit_rect),
            geometry(clip.intersect(ui.clip_rect())))))
    } else { None };
    let key = private_ui_id(("detail-secondary-gesture", id, ui.ctx().viewport_id()));
    let (press, inside, down, release) = ui.input(|i| (
        i.pointer.primary_pressed(),
        i.pointer.press_origin().or_else(|| i.pointer.interact_pos()).is_some_and(|p| hit_rect.contains(p)),
        i.pointer.primary_down(), i.pointer.primary_released(),
    ));
    let clicked = hit.response.as_ref().is_some_and(|r| r.clicked_by(egui::PointerButton::Primary));
    let frame = ui.ctx().cumulative_frame_nr();
    ui.ctx().data_mut(|d| {
        let mut gesture = d.get_temp::<DetailPrimaryGesture>(key).unwrap_or_default();
        let accepted = gesture.observe_presented(frame, visible, press, inside, down,
            release, clicked, hit.activated && (clicked || controller_eligible), navigation_batch);
        d.insert_temp(key, gesture);
        accepted
    })
}

#[test]
fn w52_detail_footer_select_uses_only_current_focus_and_painted_action() {
    use super::super::focus::Place;
    let ctx = egui::Context::default();
    let mut textures = crate::test_textures::FrameTextures::default();
    ctx.options_mut(|o| o.max_passes = 1.try_into().unwrap());
    let mut bp = BigPicture::default();
    let app = 12;
    let id = detail_stop_id(app);
    let screen = Rect::from_min_size(Pos2::ZERO, vec2(400.0, 240.0));
    let face = Rect::from_min_size(pos2(26.0, 30.0), vec2(60.0, 60.0));
    bp.focus.current = Some(id);
    // Force a nonzero real pass before inspecting a default gesture slot.
    let mut initial = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |_| {});
    textures.finish(&mut initial);
    let root = egui::ViewportId::ROOT;
    let detached = egui::ViewportId::from_hash_of("w52-detached-action");
    let mut frame = |bp: &mut BigPicture, viewport: egui::ViewportId, bind: bool, draw: bool| {
        let mut input = egui::RawInput {
            viewport_id: viewport, screen_rect: Some(screen), focused: true, ..Default::default()
        };
        if viewport != root {
            input.viewports.entry(viewport).or_default().parent = Some(root);
        }
        let mut out = ctx.run_ui(input, |ui| {
            assert_eq!(ui.ctx().viewport_id(), viewport);
            bp.focus.begin(ui, None, false);
            // No promise from the previous frame, even with the same ID.
            assert_eq!(action_row_footer_select(bp, ui.ctx(), app), Some(false));
            if draw {
                let hit = bp.focus.item(ui, id, face, screen, Place::Page);
                let scope = bind.then(|| Id::new(("w52-detail-footer", app)));
                assert!(!observe_detail_secondary(ui, id, scope, DetailSecondaryAction::Stop,
                    face, screen, &hit, true, false, false));
            }
            assert_eq!(action_row_footer_select(bp, ui.ctx(), app), Some(bind && draw));
            if draw {
                // Switch to a different canonical row and lose this one.
                bp.focus.current = Some(detail_play_id(app + 1));
                assert_eq!(action_row_footer_select(bp, ui.ctx(), app + 1), Some(false));
                bp.focus.current = Some(id);
            }
        });
        textures.finish(&mut out);
    };
    frame(&mut bp, root, true, true);
    frame(&mut bp, detached, false, false);
    frame(&mut bp, detached, true, true);
    frame(&mut bp, root, false, true);
    frame(&mut bp, root, false, false);
}

#[test]
fn w41_detail_primary_requires_presented_hit_across_actual_stage_matrix() {
    // The actual renderer supplies scope generations, not display labels or
    // per-frame download percentages.
    let stages = [("install", 1), ("download", 2), ("pause", 3), ("verify", 4),
        ("prepare", 5), ("running", 6), ("exit", 7)];
    let mut g = DetailPrimaryGesture::default();
    let mut frame = 1;
    for (stage, generation) in stages {
        let key = Id::new((10_u32, stage, generation, 1_u64, "full-hit"));
        assert!(!g.observe_presented(frame, Some(key), true, true, true, false, false, false, false));
        assert!(!g.observe_presented(frame+1, Some(key), false, true, false, true, true, true, false));
        assert!(!g.observe_presented(frame+2, Some(key), true, true, true, false, false, false, false));
        assert!(g.observe_presented(frame+3, Some(key), false, true, false, true, true, true, false));
        assert!(!g.observe_presented(frame+3, Some(key), false, false, false, false, false, true, false));
        frame += 4;
    }
    let old = Id::new((10_u32, "stop", 6, 1_u64, "full-hit"));
    let new = Id::new((11_u32, "stop", 8, 1_u64, "full-hit"));
    assert!(!g.observe_presented(frame, Some(old), false, false, false, false, false, false, false));
    assert!(!g.observe_presented(frame+1, Some(old), true, true, true, false, false, false, false));
    assert!(!g.observe_presented(frame+2, Some(new), false, true, false, true, true, true, false));
    assert!(!g.observe_presented(frame+3, Some(new), false, false, false, false, false, true, true));
    assert!(g.observe_presented(frame+4, Some(new), false, false, false, false, false, true, false));
    let moved = Id::new((11_u32, "stop", 8, 1_u64, "moved-hit"));
    assert!(!g.observe_presented(frame+5, Some(new), true, true, true, false, false, false, false));
    assert!(!g.observe_presented(frame+6, Some(moved), false, true, false, true, true, true, false));
    assert!(!g.observe_presented(frame+7, None, false, false, false, false, false, true, false));
    assert!(!g.observe_presented(frame+8, Some(moved), false, false, false, false, false, true, false));
    assert!(g.observe_presented(frame+9, Some(moved), false, false, false, false, false, true, false));
}

#[test]
fn detail_primary_gesture_keeps_pressed_semantics_and_requires_fresh_controller_view() {
    let cancel = Id::new("cancel-generation1");
    let play = Id::new("play-generation1");
    let later = Id::new("play-generation2");
    let mut g = DetailPrimaryGesture::default();
    assert!(!g.observe(1, Some(cancel), false, false, false, false, false, true));
    assert!(!g.observe(2, Some(cancel), true, true, true, false, false, false));
    assert!(!g.observe(3, Some(play), false, true, true, false, false, false));
    assert!(!g.observe(4, Some(cancel), false, true, false, true, true, true));
    assert!(!g.observe(5, Some(play), false, false, false, false, false, true));
    assert!(g.observe(6, Some(play), false, false, false, false, false, true));
    assert!(!g.observe(7, Some(play), true, true, true, false, false, false));
    assert!(g.observe(8, Some(play), false, true, false, true, true, true));
    assert!(!g.observe(9, Some(play), true, true, true, false, false, false));
    assert!(!g.observe(10, None, false, true, true, false, false, false));
    assert!(!g.observe(11, Some(play), false, true, false, true, true, true));
    assert!(!g.observe(12, Some(play), true, true, true, false, false, false));
    assert!(!g.observe(13, Some(later), false, true, false, true, true, true));
    assert!(!g.observe(16, Some(later), false, false, false, false, false, true));

    // The same semantic target and geometry may still release after a
    // repaint. Moving its hit rectangle must retire the held pointer.
    let clip = Rect::from_min_size(Pos2::ZERO, vec2(400.0, 300.0));
    let bounds = Rect::from_min_size(pos2(20.0, 20.0), vec2(210.0, 48.0));
    let presented = detail_gesture_geometry(later, bounds, clip);
    let moved = detail_gesture_geometry(later, bounds.translate(vec2(10.0, 0.0)), clip);
    let mut painted = DetailPrimaryGesture::default();
    assert!(!painted.observe_presented(1, Some(presented), false, false, false, false, false, false, false));
    assert!(!painted.observe_presented(2, Some(presented), true, true, true, false, false, false, false));
    assert!(!painted.observe_presented(3, Some(presented), false, true, true, false, false, false, false));
    assert!(painted.observe_presented(4, Some(presented), false, true, false, true, true, true, false));
    assert!(!painted.observe_presented(4, Some(presented), false, true, false, true, true, true, false));
    assert!(!painted.observe_presented(5, Some(presented), false, false, false, false, false, false, false));
    assert!(!painted.observe_presented(6, Some(presented), true, true, true, false, false, false, false));
    assert!(!painted.observe_presented(7, Some(moved), false, true, false, true, true, true, false));
}

fn detail_action_header_height(screen: Rect, view: Rect, frame_scale: f32, calibrated: bool) -> f32 {
    // The view already excludes the reserved chrome. Recomputing its height
    // from the raw page scale subtracts the standard launcher calibration a
    // second time and places the Hero and action faces above their CSS anchors.
    let reserved = view.top() - screen.top();
    if calibrated && reserved.is_finite() && reserved >= 0.0 {
        reserved
    } else {
        super::chrome::header_height(view, frame_scale)
    }
}

/// Shared-library note in the Detail action stack (library.detail.default, node 51).
fn detail_family_note_rect(view: Rect, play_btn: Rect, s: f32) -> Rect {
    Rect::from_min_size(
        pos2(view.left() + 38.0 * s, play_btn.bottom() + 8.0 * s),
        vec2((view.width() - 76.0 * s).max(0.0), 48.0 * s),
    )
}

// Retain the official short two-column layout; route its narrow/large-text
// overflow through the same measured full-width stack as blocked reasons.
fn family_evidence_columns_fit(p: &Painter, row: Rect, source: &str, occupancy: &str, s: f32) -> bool {
    if !row.is_positive() || !row.is_finite() || !s.is_finite() || s <= 0.0 { return false; }
    let font = w::font(16.0 * s);
    let source_width = paint::text_width(p, source, font.clone());
    let occupancy_width = paint::text_width(p, occupancy, font);
    let gap = (18.0 * s).min(row.width() * 0.10);
    occupancy_width <= row.width() * 0.52 && source_width + occupancy_width + gap <= row.width()
}

// A blocked family action is a readable status face, never a button.
// Measure the complete localized reason against the real slot. When it
// cannot fit at this scale, show the shorter existing "Unavailable" label
// and put the complete reason in the note, not an ellipsized duplicate.
struct FamilyStatusText<'a> {
    text: &'a str,
    galley: std::sync::Arc<egui::Galley>,
}

fn family_status_text<'a>(
    p: &Painter, text: &'a str, font: egui::FontId, ink: Color32, width: f32,
) -> FamilyStatusText<'a> {
    let mut job = egui::text::LayoutJob::simple(text.to_owned(), font, ink, width.max(1.0));
    job.wrap.break_anywhere = true;
    FamilyStatusText { text, galley: p.layout_job(job) }
}

fn blocked_family_face<'a>(
    p: &Painter, rect: Rect, reason: &'a str, s: f32,
) -> (Option<FamilyStatusText<'a>>, bool) {
    if !primitives::rect_is_finite(rect) || !rect.is_positive() || !s.is_finite() || s <= 0.0 {
        return (None, false);
    }
    let size = vec2((rect.width() - 16.0*s).max(1.0), (rect.height() - 8.0*s).max(1.0));
    let layout = |text: &'a str| family_status_text(p, text, w::font_medium(15.0*s), SpPalette::HIGH_EMPHASIS, size.x);
    let fits = |g: &FamilyStatusText<'_>| !g.text.is_empty()
        && g.galley.size().x <= size.x + 0.01 && g.galley.size().y <= size.y + 0.01;
    let full = layout(reason);
    if fits(&full) { return (Some(full), true); }
    let short = layout(t!("Unavailable"));
    (fits(&short).then_some(short), false)
}

fn paint_blocked_family_face(
    p: &Painter, rect: Rect, clip: Rect, text: Option<FamilyStatusText<'_>>, style: DetailPaintStyle,
) {
    if !primitives::rect_is_finite(rect) || !rect.is_positive() || !rect.intersect(clip).is_positive() { return; }
    let p = p.with_clip_rect(rect.intersect(clip));
    // No enabled/hover/focus treatment; no second disabled-Ui opacity pass.
    // An opaque dark status surface with bright ink remains legible over art.
    p.rect_filled(rect, 2.0*style.scale,
        if style.high_contrast { SpPalette::GREYNEUTRAL_6 } else { Color32::from_rgb(0x32, 0x37, 0x3d) });
    if let Some(text) = text {
        paint::line_galley(&p, rect.center(), Align2::CENTER_CENTER,
            text.text, text.galley, SpPalette::HIGH_EMPHASIS);
    }
}

struct BlockedFamilyNote<'a> {
    source: FamilyStatusText<'a>,
    reason: Option<FamilyStatusText<'a>>,
}

impl BlockedFamilyNote<'_> {
    fn height(&self, s: f32) -> f32 {
        self.source.galley.size().y + self.reason.as_ref().map_or(0.0, |r| 4.0*s + r.galley.size().y) + 8.0*s
    }
    fn paint(self, p: &Painter, row: Rect, s: f32, manage_focused: bool) {
        let clipped = row.intersect(p.clip_rect());
        if !clipped.is_positive() { return; }
        let p = p.with_clip_rect(clipped);
        let height = self.height(s);
        let top = row.center().y - height*0.5 + 4.0*s;
        let next = top + self.source.galley.size().y + 4.0*s;
        // The existing footer exposes the actual Select / Options / Back
        // keys. When its real Gear target owns focus, clarify that target
        // with the existing Manage caption (no new button or shortcut).
        if manage_focused && self.reason.is_none() {
            let label = t!("Manage");
            let font = w::font_medium(15.0*s);
            let width = paint::text_width(&p, label, font.clone());
            if self.source.galley.size().x + width + 16.0*s <= row.width() {
                paint::line(&p, row.right_center(), Align2::RIGHT_CENTER,
                    label, font, SpPalette::HIGH_EMPHASIS, width + 1.0);
            }
        }
        paint::line_galley(&p, pos2(row.left(), top), Align2::LEFT_TOP,
            self.source.text, self.source.galley, Color32::from_rgb(137, 149, 154));
        if let Some(reason) = self.reason {
            paint::line_galley(&p, pos2(row.left(), next), Align2::LEFT_TOP,
                reason.text, reason.galley, SpPalette::HIGH_EMPHASIS);
        }
    }
}

fn detail_calibrated_activity_area(view: Rect, flow_strip: Rect, s: f32) -> Rect {
    let area = detail_activity_body_area(flow_strip, s);
    // BasicUI Activity uses full viewport width minus 38 CSS px on each
    // side, not the centered max-width tab span inherited by other panels.
    let gutter = 38.0 * s;
    Rect::from_min_size(
        pos2(view.left() + gutter, area.top()),
        vec2(view.width() - 2.0 * gutter, area.height()),
    )
}

fn detail_hero_paint_clip(page_clip: Rect, view: Rect, hero: Rect, header_h: f32) -> Rect {
    let top = (view.top() - header_h).max(page_clip.top() - header_h);
    hero.intersect(Rect::from_min_max(pos2(page_clip.left(), top), page_clip.max))
}

// The native launcher deliberately allows the hero/background to extend
// behind the Header. The scrolled gameplay action row and body must never
// inherit that full-bleed clip, even when the caller's clip starts at y=0.
fn detail_body_paint_clip(page_clip: Rect, view: Rect, steam_launcher: bool) -> Rect {
    if steam_launcher {
        page_clip.intersect(Rect::from_min_max(
            pos2(page_clip.left(), view.top()), pos2(page_clip.right(), view.bottom()),
        ))
    } else {
        page_clip
    }
}

/// Same-frame native Detail focus geometry. Keep the ordinary content extent;
/// only the reveal coordinate system is narrowed by the fixed strip.
#[derive(Clone, Copy)]
pub(crate) struct DetailReveal {
    app: AppId,
    pass: u64,
    viewport: egui::ViewportId,
    epoch: u64,
    foreground: Rect,
    body: Rect,
    // The strip may become pinned by the *target* scroll, not just the paint
    // position. Reserve its exact painted height for lower-body reveals.
    pinned_body_top: f32,
    pinned: bool,
    painted_scroll: f32,
    scale: f32,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum RevealRegion { Action, Tab, Body }

impl DetailReveal {
    fn region(self, id: Id) -> RevealRegion {
        if DetailTab::ALL.into_iter().any(|tab| tab.id() == id) {
            RevealRegion::Tab
        } else if [
            detail_play_id(self.app), detail_family_recheck_id(self.app), detail_stop_id(self.app),
            detail_favorite_id(self.app), detail_controller_id(self.app),
            detail_gear_id(self.app),
        ].contains(&id) {
            RevealRegion::Action
        } else {
            RevealRegion::Body
        }
    }

    pub(crate) fn ring_clip(self, id: Id) -> Rect {
        if self.region(id) == RevealRegion::Body { self.body } else { self.foreground }
    }

    fn target_clip(self, id: Id) -> Rect {
        let mut clip = self.ring_clip(id);
        if self.region(id) == RevealRegion::Body {
            clip.min.y = clip.top().max(self.pinned_body_top);
        }
        clip
    }

    pub(crate) fn reveal(self, sc: &mut super::super::focus::Scroller, id: Id, rect: Rect) {
        // A pinned tab is already in view. Treating its fixed rect as flow
        // content would scroll on a Left/Right focus move between the tabs.
        if self.pinned && self.region(id) == RevealRegion::Tab { return; }
        let clip = self.target_clip(id);
        if !clip.is_positive() || !primitives::rect_is_finite(rect) { return; }
        let top = rect.top() - clip.top() + self.painted_scroll;
        if self.region(id) == RevealRegion::Body {
            sc.reveal(top, top + rect.height(), clip.height(), 8.0 * self.scale);
        } else {
            // Preserve the existing native action-row and flowing-tab
            // framing; only the occluded lower body needs the smaller margin.
            sc.reveal(top, top + rect.height(), clip.height(), clip.height() * 0.2);
            if super::super::qa_reveal_may_snap_to_top(sc.target, top, rect.height(), clip.height(), self.scale) {
                sc.target = 0.0;
            }
        }
    }

    pub(crate) fn edge_delta(self, target: f32, id: Id, rect: Rect, delta: f32) -> f32 {
        if self.region(id) != RevealRegion::Body || delta == 0.0 { return delta; }
        let clip = self.target_clip(id);
        if !clip.is_positive() || !primitives::rect_is_finite(rect) || !target.is_finite() {
            return 0.0;
        }
        // At the last focus, preserve the visible row instead of scrolling it
        // back under the strip/footer on a further D-pad repeat. Manual wheel
        // and right-stick scrolling remain independent of this cap.
        if rect.height() > clip.height() { return delta; }
        if delta > 0.0 {
            let max = self.painted_scroll + rect.top() - clip.top();
            delta.min((max - target).max(0.0))
        } else {
            let min = self.painted_scroll + rect.bottom() - clip.bottom();
            delta.max((min - target).min(0.0))
        }
    }
}

pub(crate) fn detail_reveal(ctx: &egui::Context, page: &super::super::Page, epoch: u64) -> Option<DetailReveal> {
    let super::super::Page::Game(app) = page else { return None; };
    ctx.data(|d| d.get_temp::<DetailReveal>(Id::unique("native-detail-reveal")))
        .filter(|g| g.app == *app && g.pass == ctx.cumulative_pass_nr()
            && g.viewport == ctx.viewport_id() && g.epoch == epoch)
}

fn detail_hero_ui(ui: &mut Ui, view: Rect, hero: Rect, header_h: f32) -> Ui {
    let clip = detail_hero_paint_clip(ui.clip_rect(), view, hero, header_h);
    super::super::menu::clipped_child(ui, hero, clip)
}

#[cfg(test)]
fn draw_inner(
    bp: &mut BigPicture,
    ui: &mut Ui,
    input: DetailDrawInput<'_>,
    model: &GameDetailModel,
) -> (f32, Option<GameDetailAction>) {
    let (height, action, _, _) = draw_inner_observed(bp, ui, input, model, None, None, None, None, DetailNavView::default(), None);
    (height, action)
}

fn draw_inner_observed(
    bp: &mut BigPicture,
    ui: &mut Ui,
    input: DetailDrawInput<'_>,
    model: &GameDetailModel,
    mut qa_detail: Option<&mut qa_tool_detail::Draw>,
    activity_read: Option<ActivityReadView>,
    achievement: Option<AchievementView>,
    notes: Option<(&GameNotesSnapshot, bool)>,
    navigation: DetailNavView,
    view_scale: Option<ViewScalePreference>,
) -> (f32, Option<GameDetailAction>, Option<DetailAuxiliary>, bool) {
    // A disabled background still draws egui controls. Keep its logical opener
    // for Back, but never paint or consume the detail focus behind the Gear drawer.
    let gear_owns_input = bp.game_gear_menu.as_ref().is_some_and(|g| g.app_id == model.app_id);
    let opener = if gear_owns_input { bp.focus.current.take() } else { None };
    let frame_scale = primitives::sanitize_scale(input.scale);
    let view = input.view;
    let screen = ui.ctx().content_rect();
    let standard_142 = input.steam_launcher
        && !model.is_soundtrack
        && input.standard_text_scale
        && input.interface_high_contrast == Some(false)
        && primitives::rect_is_finite(view)
        && view.width() >= 760.0 * frame_scale.min(1.42)
        && view.height() >= 330.0 * frame_scale.min(1.42);
    let pixels_per_point = ui.ctx().pixels_per_point();
    let root = super::detail_body_paint::standard_auto_root_scale(
        screen, view, pixels_per_point, standard_142, view_scale.is_some_and(ViewScalePreference::is_auto),
        super::chrome::root_launcher_geometry_scale(ui.ctx()),
    );
    // A manual frame already includes the requested view multiplier and DPI.
    // Never apply that multiplier twice or shrink it back to the Auto CSS rail.
    // Unknown preferences keep the legacy calibration; Auto alone can use ROOT.
    let manual_view = matches!(view_scale, Some(ViewScalePreference::Manual(_)));
    let use_css_reference = standard_142 && !manual_view;
    let s = root.unwrap_or_else(||
        detail_reference_scale(screen, view, frame_scale, pixels_per_point, use_css_reference));
    let mut style = DetailPaintStyle::for_frame(ui, s, input.interface_high_contrast)
        .with_odin_rail(input.steam_launcher, model.is_soundtrack, view, input.interface_high_contrast);
    let now_unix = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).ok()
        .map(|d| d.as_secs());
    let prepared = detail_paint_model(ui, model, view, style, input.steam_launcher,
        bp.focus.current, gear_owns_input, now_unix);
    let top = input.top;
    let clip = ui.clip_rect();

    bp.bg_want = Some(model.app_id);

    // 1. Dynamic scroll-fading transparent Top Bar (`0.0` at top -> `0.90` at `>= 140px * s`).
    bp.set_header_bg_opacity(detail_header_bg_opacity(view.top() - top, s));

    let mut auxiliary = None;

    // Native gamepad shortcuts: `☰` (`start`) opens Gear Menu; `LB`/`RB` steps lower 4 tabs.
    let mut action = if input.start {
        Some(GameDetailAction::OpenGearMenu)
    } else if input.lb && !input.rb {
        Some(GameDetailAction::SelectTab(model.active_tab.step(-1)))
    } else if input.rb && !input.lb {
        Some(GameDetailAction::SelectTab(model.active_tab.step(1)))
    } else {
        None
    };

    // Anchor to the reserved header, leaving the existing page scroll offset
    // in input.top. The fallback keeps the old overlay/accessibility geometry.
    let calibrated = standard_142 && style.native_rail;
    // Manual uses the already reserved header as well; scrolling is represented
    // by input.top, never by a second scale or the scrolled child Ui's origin.
    let anchor = root.or_else(|| (calibrated && manual_view).then_some(s));
    let header_h = super::detail_body_paint::reserved_root_top(screen, view, anchor)
        .unwrap_or_else(|| detail_action_header_height(ui.max_rect(), view, frame_scale, calibrated));
    let show_stop_square =
        !model.is_soundtrack && matches!(model.primary_cta, PrimaryCtaKind::Running { .. });
    let layout = if calibrated {
        detail_hero_layout_golden(view, top, header_h, model.is_soundtrack, show_stop_square, s, pixels_per_point)
    } else if style.native_rail {
        let install = matches!(model.primary_cta, PrimaryCtaKind::Install) && !model.is_soundtrack
            && super::gap2_wide(view,s);
        detail_hero_layout_scoped(view, top, header_h, model.is_soundtrack, show_stop_square, s, true, install)
    } else {
        compute_detail_hero_layout(view, top, header_h, model.is_soundtrack, show_stop_square, s)
    };
    // The exact same layout floor is used by the live action row's clip,
    // focus registration, shared button and gesture receipt (no conversion here).
    style.action_hit_floor = layout.action_hit_floor;

    // BasicUI fixes its glass to the launcher viewport. Keep the original
    // canvas for overlaid, high-contrast and non-launcher Detail states.
    if style.native_ambient && !gear_owns_input {
        let screen = ui.ctx().content_rect();
        let viewport = Rect::from_min_max(pos2(view.left(), screen.top()), pos2(view.right(), screen.bottom()));
        paint_detail_canvas(ui.painter(), viewport);
    } else {
        let min_canvas_h = (view.height() + header_h).max(760.0 * s);
        let canvas = Rect::from_min_size(
            pos2(view.left(), layout.hero_rect.top()),
            vec2(view.width(), min_canvas_h),
        );
        ui.painter().rect_filled(canvas, CornerRadius::ZERO, SpPalette::GREYNEUTRAL_2);
    }

    // 2. Full-bleed Hero (`406px` max) + `75px` `.TopGradient` + smooth bottom blend + Logo.
    // The scrolling page Ui is clipped below chrome. Paint the same hero
    // texture and gradient through the reserved header strip only; keep
    // all actions and the rest of the page in the original clipped Ui.
    let hero_ui = detail_hero_ui(ui, view, layout.hero_rect, header_h);
    let behind_gear = !model.is_soundtrack
        && bp.game_gear_menu.as_ref().is_some_and(|gear| gear.app_id == model.app_id);
    let body = paint_hero_banner(
        &hero_ui, &layout, model, input.logo_anchor, behind_gear, clip, style, input.steam_art,
    );
    let caption_below_cover = body.caption_below_cover;
    paint_detail_body_material(ui.painter(), layout.hero_rect, clip, body, style);

    // Keep the full-bleed paint above, but clip every subsequent foreground
    // painter (including the stats and unscrolled/pinned tab strip) and hit
    // region to the reserved header boundary. Restore the caller's clip below.
    let page_clip = ui.clip_rect();
    let clip = detail_body_paint_clip(page_clip, view, input.steam_launcher);
    ui.set_clip_rect(clip);

    // The action-row PlayBar and the pinned surface use one visit-local 210ms
    // background extent. Resolve their geometry before any controls are painted.
    let (content_left, content_w) = super::tab_band_paint::detail_tab_content_span(view, s);
    let mut strip_top = layout.action_row_rect.bottom() + 4.0 * s;
    let family_anchor = if style.native_rail { layout.play_btn_rect } else { layout.action_row_rect };
    let preference_recovery = navigation.family_preference_recovery.filter(|_|
        family_primary_remedy(&model.primary_cta,input.family)==Some(FamilyRemedy::NoAction)
            && matches!(model.primary_cta,PrimaryCtaKind::Play));
    // Reuse the neutral, non-launch action-row geometry. A distinct typed
    // paint/release binding prevents this contact becoming View copies,
    // occupancy Retry, or Play on a replacement frame.
    let remedy = if preference_recovery.is_some() { Some(FamilyRemedy::ReviewCopies) }
        else { detail_family_remedy(&model.primary_cta,input.family,navigation.family_availability_retry) };
    let retry_waiting = remedy==Some(FamilyRemedy::RetryAvailability)
        && navigation.family_availability_retry.is_some_and(FamilyAvailabilityPaint::waiting);
    let scope = input.primary_scope;
    // Unscoped fixtures test only geometry/intents and never reach dispatch.
    let fixture = cfg!(test) && scope.is_none();
    let family_available = match remedy {
        Some(FamilyRemedy::ReviewCopies) => preference_recovery.is_some()
            || (input.family.is_some_and(|detail| detail.review_available)
                && (fixture || navigation.family_review_binding.is_some())),
        Some(FamilyRemedy::NoAction) => false,
        Some(FamilyRemedy::RetryAvailability) => navigation.family_availability_retry.is_some(),
        _ => true,
    };
    let mut family_rect = detail_family_note_rect(view, family_anchor, s);
    let blocked_reason = (!family_available)
        .then(|| input.family.map_or(t!("Unavailable"), |detail| detail.occupancy.as_str()));
    let (blocked_face, reason_in_face) = blocked_reason.map_or((None, false), |reason|
        blocked_family_face(ui.painter(), layout.play_btn_rect, reason, s));
    let note_reason = blocked_reason.or_else(|| input.family.and_then(|detail| {
        (remedy == Some(FamilyRemedy::RetryAvailability) || preference_recovery.is_some()
            || !family_evidence_columns_fit(ui.painter(), family_rect, &detail.source, &detail.occupancy, s))
            .then_some(detail.occupancy.as_str())
    }));
    let blocked_note = note_reason.and_then(|reason| input.family.map(|detail| {
        let font = w::font(16.0*s);
        let source = family_status_text(ui.painter(), &detail.source, font.clone(),
            Color32::from_rgb(137, 149, 154), family_rect.width());
        let reason = (!reason_in_face).then(|| family_status_text(ui.painter(), reason, font,
            SpPalette::HIGH_EMPHASIS, family_rect.width()));
        let note = BlockedFamilyNote { source, reason };
        family_rect.max.y = family_rect.min.y + family_rect.height().max(note.height(s));
        note
    }));
    let family_note = input.family.map(|_| family_rect);
    let family_recheck_rect = (remedy == Some(FamilyRemedy::ReviewCopies)
        && navigation.family_availability_retry.is_some())
        .then(|| {
            let top = family_note.map_or(layout.action_row_rect.bottom() + 8.0 * s, |row| row.bottom() + 8.0 * s);
            Rect::from_min_size(
                pos2(family_rect.left(), top),
                vec2(family_rect.width(), paint::row_height(SpMetrics::FIELD_ROW_HEIGHT, s)),
            )
        });
    // The same view's evidence and CTA must age without another navigation
    // event. Clipped pages don't initiate any new expiry wake.
    if navigation.family_display_deadline.is_some()
        && family_display_area_visible(clip, family_rect, layout.play_btn_rect)
    {
        super::super::identity::request_family_display_at(ui.ctx(), navigation.family_display_deadline);
    }
    if let Some(row) = family_note {
        strip_top = strip_top.max(row.bottom() + 16.0 * s);
    }
    if let Some(row) = family_recheck_rect {
        strip_top = strip_top.max(row.bottom() + 16.0 * s);
    }
    // A named native game can need the fallback after its artwork resolves.
    // Reserve its strip before the first paint, independent of the current
    // art result. Otherwise a late logo result moves the natural tabs and
    // reading point under an unchanged page scroller (even when tabs pin).
    // Presentation below still requires current, positively missing logo art.
    let caption_slot = (caption_below_cover
        || (input.steam_launcher && !model.is_soundtrack && !model.name.trim().is_empty()))
        .then(|| Rect::from_min_size(pos2(content_left, strip_top), vec2(content_w, 53.0 * s)));
    if let Some(slot) = caption_slot {
        strip_top = slot.bottom();
    }
    let caption = caption_slot.filter(|_| caption_below_cover);
    let flow_strip = super::tab_band_paint::detail_tab_flow(content_left, strip_top, content_w, s);
    let native_playbar = style.native_rail && input.interface_high_contrast.is_some();
    let sticky_tabs = native_playbar && super::gap2_wide(view, s);
    let gap2 = style.native_ambient && sticky_tabs && matches!(model.active_tab, DetailTab::Activity | DetailTab::Community);
    // Pin the stock band, leaving the body at its natural scroll origin.
    let natural_band = if sticky_tabs {
        super::tab_band_paint::detail_stock_tab_band(flow_strip, s)
    } else {
        flow_strip
    };
    let (tab_bar_rect, body_clip) = gap2_strip_and_clip(natural_band, clip, view, sticky_tabs);
    let pinned = sticky_tabs && tab_bar_rect.top() > natural_band.top();
    if input.steam_launcher && !fixture {
        let g=TabReadGeometry{app:model.app_id,tab:model.active_tab,epoch:bp.page_focus_epoch,
            frame:ui.ctx().cumulative_frame_nr(),pass:ui.ctx().cumulative_pass_nr(),
            scroll:view.top()-top,title:natural_band.top()-top,body:body_clip};
        let geometry_key=resume_geometry_slot(ui.ctx());
        ui.ctx().data_mut(|d|d.insert_temp(geometry_key,g));
    }
    let band = Rect::from_min_max(pos2(view.left(), tab_bar_rect.top()), pos2(view.right(), tab_bar_rect.bottom()));
    let live_surface = input.steam_launcher && input.interface_high_contrast.is_some()
        && !gear_owns_input && ui.is_enabled() && ui.opacity() >= 0.999
        && super::super::handoff::focused(ui.ctx());
    let live_glass = live_surface && !style.high_contrast && sticky_tabs && band.intersect(clip).is_positive();
    let reduced_motion = paint::is_reduced_motion_ctx(ui.ctx());
    let motion_scope = Id::unique((ui.ctx().viewport_id(), model.app_id, bp.page_focus_epoch, bp.page_since.to_bits()));
    let glass = sticky_glass_alpha(ui.ctx(), motion_scope, pinned, live_glass && !reduced_motion);
    if native_playbar && !style.high_contrast && !gear_owns_input {
        paint_detail_playbar_background(
            ui.painter(), layout.action_row_rect, s, glass, DetailPlayBarSurface::Inline,
        );
    }

    // 3. One action row: primary CTA, optional Stop, metadata and two icon squares.
    let play_id = detail_play_id(model.app_id);
    let gear_id = detail_gear_id(model.app_id);
    let stop_id = detail_stop_id(model.app_id);
    let secondary_id = if model.is_soundtrack {
        detail_favorite_id(model.app_id)
    } else {
        detail_controller_id(model.app_id)
    };
    let slots = [
        (play_id, Some(layout.play_btn_rect)),
        (stop_id, layout.stop_btn_rect),
        (secondary_id, layout.icon_btn_rects[0]),
        (gear_id, layout.icon_btn_rects[1]),
    ];
    let usable = |slot: Option<Rect>| slot.is_some_and(|r| detail_action_slot_can_host_hit_with_floor(r, style.action_hit_floor));
    let enabled = usable(slots[0].1) && family_available && !retry_waiting && match remedy {
        Some(_) => scope.is_some() || fixture,
        // A current running AppID can outlive its local copy. The library
        // fallback may then admit Downloads or Store, but this particular
        // face says "Playing now", not that other action. Stop is separate.
        None => (model.is_soundtrack || !matches!(model.primary_cta,
            PrimaryCtaKind::Running { can_resume: false } | PrimaryCtaKind::Exiting { .. }))
            && (scope.is_some_and(|scope| scope.actionable) || fixture),
    } && !gear_owns_input && ui.is_enabled() && (fixture || input.secondary_scope.is_some());
    let release_key = scope.map(|scope| {
        if remedy.is_none() { scope.key } else { scope.legacy_key }
    });
    let binding = scope.zip(release_key).zip(input.secondary_scope).map(|((scope, release_key), view_scope)| {
        // Secondary scope remains the surface admission gate. Its global
        // refresh counters must not re-enter the ordinary primary witness.
        let view_scope = if scope.ordinary && remedy.is_none() {
            private_ui_id((scope.key, model.active_tab.index()))
        } else {
            view_scope
        };
        private_ui_id((release_key, view_scope, match remedy {
            Some(FamilyRemedy::ReviewCopies) if preference_recovery.is_some() => 5u8,
            Some(FamilyRemedy::ReviewCopies) => 1u8,
            Some(FamilyRemedy::ViewStore) => 2,
            Some(FamilyRemedy::NoAction) => 3,
            Some(FamilyRemedy::RetryAvailability) => 4,
            None => 0,
        }, if let Some(binding) = preference_recovery { Some(binding) }
        else if remedy == Some(FamilyRemedy::ReviewCopies) { navigation.family_review_binding }
        else if remedy==Some(FamilyRemedy::RetryAvailability) {navigation.family_availability_retry.map(|paint|paint.binding)}
        else {None}))
    });
    let primary_controller = detail_secondary_controller(bp, play_id);
    let primary_navigation = input.start || input.lb || input.rb
        || bp.focus.last_dir.is_some() || bp.focus.moved;
    let primary_clip = clip.intersect(view);
    let primary_hit_clip = detail_action_slot_clip_with_floor(ui, layout.play_btn_rect, primary_clip, style.action_hit_floor);
    // An offscreen but adequately sized control may still be revealed.
    // A retired operation (including Stop after exit) or physically
    // undersized slot cannot own A, even as the preferred logical focus.
    // An already-selected retry remains a real logical focus while its
    // request is pending; Consume A and never dispatch a second read.
    let waiting_focus = retry_waiting && usable(slots[0].1) && !gear_owns_input
        && ui.is_enabled() && input.secondary_scope.is_some();
    if waiting_focus && bp.focus.current==Some(play_id) { bp.focus.take_press(); }
    bp.preferred = Some(if enabled || waiting_focus { play_id }
        else if usable(slots[3].1) { gear_id }
        else { model.active_tab.id() });
    if !gear_owns_input && ui.is_enabled() && (fixture || input.secondary_scope.is_some())
        && bp.focus.current.is_some_and(|focus|
            slots.iter().any(|&(id, rect)| focus == id && (!usable(rect) || (id == play_id && !enabled && !waiting_focus)))
            || (focus == detail_family_recheck_id(model.app_id) && family_recheck_rect.is_none()))
    {
        bp.focus.take_press();
        bp.focus.current = bp.preferred;
    }
    let mut inert_focus = super::super::focus::Focus::default();
    let focus = if enabled || waiting_focus { &mut bp.focus } else { &mut inert_focus };
    let hit = if !family_available {
        // The cause is painted as an inert status, not inside an artificially
        // disabled control. Existing Gear focus recovery consumes the old A.
        paint_blocked_family_face(ui.painter(), layout.play_btn_rect, clip, blocked_face, style);
        super::super::focus::Hit { focused: false, activated: false, glow: 0.0, response: None }
    } else { ui.add_enabled_ui(enabled, |ui| {
        if let Some(remedy) = remedy {
            let label = match remedy {
                FamilyRemedy::ReviewCopies if preference_recovery.is_some() => t!("Properties"),
                FamilyRemedy::ReviewCopies => t!("View copies"),
                FamilyRemedy::ViewStore => t!("Store Page"),
                FamilyRemedy::NoAction => input.family.map_or(t!("Unavailable"), |family| family.occupancy.as_str()),
                FamilyRemedy::RetryAvailability => if retry_waiting {t!("Checking…")}else{t!("Retry")},
            };
            primitives::sp_button_with_hit_floor(ui, focus, play_id, layout.play_btn_rect, primary_hit_clip,
                Some(icons::INFO), label, SpButtonKind::Neutral, None, s, style.action_hit_floor)
        } else {
            paint_model_cta(ui, focus, play_id, layout.play_btn_rect, primary_clip, model, style, &prepared.cta)
        }
    }).inner };
    if remedy==Some(FamilyRemedy::RetryAvailability) && !fixture
        && (enabled||waiting_focus) && primary_clip.contains_rect(layout.play_btn_rect)
        && ui.clip_rect().contains_rect(layout.play_btn_rect) && ui.is_visible()
        && ui.ctx().current_pass_index()==0 && !ui.ctx().will_discard()
        && let Some(paint)=navigation.family_availability_retry {
        note_family_availability_paint(ui.ctx(),paint);
    }
    let _ = take_primary_release(ui);
    let _ = take_game_info_release(ui);
    let accepted = if fixture {
        enabled && hit.activated
    } else {
        observe_detail_secondary_with_floor(ui, play_id, binding, DetailSecondaryAction::Primary,
            layout.play_btn_rect, primary_clip, &hit, enabled && action.is_none() && bp.focus.last_dir.is_none(),
            primary_controller, primary_navigation, style.action_hit_floor)
    };
    if accepted && action.is_none() && auxiliary.is_none()
        && (remedy.is_none() || !bp.focus.moved)
    {
        if let Some(release_key) = release_key {
            let receipt_key = primary_release_id(ui);
            ui.ctx().data_mut(|d| d.insert_temp(receipt_key, release_key));
        }
        match remedy {
            Some(FamilyRemedy::ReviewCopies) if preference_recovery.is_some() =>
                auxiliary = preference_recovery.map(DetailAuxiliary::RecoverFamilyPreference),
            Some(FamilyRemedy::ReviewCopies) => auxiliary = Some(DetailAuxiliary::ReviewFamilyCopies),
            Some(FamilyRemedy::RetryAvailability) => auxiliary = Some(DetailAuxiliary::RetryFamilyAvailability),
            Some(FamilyRemedy::ViewStore) => action = Some(GameDetailAction::OpenStorePage),
            Some(FamilyRemedy::NoAction) => {}
            None => action = Some(GameDetailAction::PrimaryCta),
        }
    }

    let secondary_clip = clip.intersect(view);
    let secondary_eligible = !gear_owns_input && input.secondary_scope.is_some();
    let secondary_navigation = bp.focus.last_dir.is_some();
    if let Some(stop_rect) = layout.stop_btn_rect {
        let id = detail_stop_id(model.app_id);
        let controller = detail_secondary_controller(bp, id);
        let usable = detail_action_slot_can_host_hit_with_floor(stop_rect, style.action_hit_floor);
        let mut inert_stop_focus = super::super::focus::Focus::default();
        let stop_focus = if usable { &mut bp.focus } else { &mut inert_stop_focus };
        let stop_hit = ui.add_enabled_ui(usable, |ui| primitives::sp_button_with_hit_floor(
            ui,
            stop_focus,
            id,
            stop_rect,
            detail_action_slot_clip_with_floor(ui, stop_rect, secondary_clip, style.action_hit_floor),
            Some(icons::STOP),
            "",
            SpButtonKind::Danger,
            None,
            s,
            style.action_hit_floor,
        )).inner;
        if observe_detail_secondary_with_floor(ui, id, input.secondary_scope, DetailSecondaryAction::Stop,
            stop_rect, secondary_clip, &stop_hit, secondary_eligible, controller, secondary_navigation, style.action_hit_floor)
            && action.is_none() {
            action = Some(GameDetailAction::StopRunning);
        }
    }

    // Middle inline metadata on the same horizontal row.
    let cloud_motion = (model.cloud_syncing && live_surface && !style.high_contrast && !reduced_motion)
        .then_some(motion_scope);
    paint_detail_facts(ui.painter(), layout.stats_rect, &prepared.facts, style, cloud_motion);

    // Right-aligned `48×48px` icon-only squares (strictly ZERO text pills).
    if model.is_soundtrack {
        if let Some(fav_rect) = layout.icon_btn_rects[0] {
            let id = detail_favorite_id(model.app_id);
            let controller = detail_secondary_controller(bp, id);
            let fav_hit = detail_icon_button(
                ui, &mut bp.focus, id, fav_rect, secondary_clip, icons::STAR,
                if model.favorite { t!("Remove from Favorites") } else { t!("Add to Favorites") }, if model.favorite { SpPalette::AMBER } else { SpPalette::HIGH_EMPHASIS }, style,
            );
            if observe_detail_secondary_with_floor(ui, id, input.secondary_scope,
                DetailSecondaryAction::Favorite { was_favorite: model.favorite },
                fav_rect, secondary_clip, &fav_hit, secondary_eligible, controller, secondary_navigation, style.action_hit_floor)
                && action.is_none() {
                action = Some(GameDetailAction::ToggleFavorite);
            }
        }
        if let Some(gear_rect) = layout.icon_btn_rects[1] {
            let id = detail_gear_id(model.app_id);
            let controller = detail_secondary_controller(bp, id);
            let gear_hit = detail_icon_button(
                ui, &mut bp.focus, id, gear_rect, secondary_clip, icons::GEAR,
                t!("Manage"), SpPalette::HIGH_EMPHASIS, style,
            );
            if observe_detail_secondary_with_floor(ui, id, input.secondary_scope,
                DetailSecondaryAction::Gear { soundtrack: model.is_soundtrack },
                gear_rect, secondary_clip, &gear_hit, secondary_eligible, controller, secondary_navigation, style.action_hit_floor)
                && action.is_none() {
                action = Some(GameDetailAction::OpenGearMenu);
            }
        }
    } else {
        if let Some(ctrl_rect) = layout.icon_btn_rects[0] {
            let id = detail_controller_id(model.app_id);
            let controller = detail_secondary_controller(bp, id);
            let ctrl_hit = detail_icon_button(
                ui, &mut bp.focus, id, ctrl_rect, secondary_clip, icons::CONTROLLER,
                t!("Controller layout"), SpPalette::HIGH_EMPHASIS, style,
            );
            if observe_detail_secondary_with_floor(ui, id, input.secondary_scope, DetailSecondaryAction::Controller,
                ctrl_rect, secondary_clip, &ctrl_hit, secondary_eligible, controller, secondary_navigation, style.action_hit_floor)
                && action.is_none() {
                action = Some(GameDetailAction::OpenController);
            }
        }
        if let Some(gear_rect) = layout.icon_btn_rects[1] {
            let qa_start = qa_detail.as_ref().map(|_| qa_tool_detail::cursor(ui));
            let id = detail_gear_id(model.app_id);
            let controller = detail_secondary_controller(bp, id);
            let gear_hit = detail_icon_button(
                ui, &mut bp.focus, id, gear_rect, secondary_clip, icons::GEAR,
                t!("Manage"), SpPalette::HIGH_EMPHASIS, style,
            );
            if let (Some(q), Some(first)) = (qa_detail.as_deref_mut(), qa_start) {
                q.gear(ui, first, gear_rect, clip, detail_gear_id(model.app_id), &gear_hit);
            }
            if observe_detail_secondary_with_floor(ui, id, input.secondary_scope,
                DetailSecondaryAction::Gear { soundtrack: model.is_soundtrack },
                gear_rect, secondary_clip, &gear_hit, secondary_eligible, controller, secondary_navigation, style.action_hit_floor)
                && action.is_none() {
                action = Some(GameDetailAction::OpenGearMenu);
            }
        }
    }

    // 4. Lower 4 Official Tabs (`Activity`, `Your stuff`, `Community`, `Game Info`) flanked by `[LB]`/`[RB]`.
    if let (Some(row), Some(evidence)) = (family_note.filter(|r| r.intersects(clip)), input.family) {
        if let Some(note) = blocked_note {
            // The full reason appears in exactly one role. The source row
            // remains separate; an overlong reason gets the full note width.
            let manage_focused = secondary_eligible && ui.is_enabled()
                && bp.focus.current == Some(detail_gear_id(model.app_id))
                && layout.icon_btn_rects[1].is_some_and(|rect|
                    detail_action_slot_clip_with_floor(ui, rect, secondary_clip, style.action_hit_floor).is_positive());
            note.paint(ui.painter(), row, s, manage_focused);
        } else {
            super::detail_body_paint::paint_detail_family_evidence(ui.painter(), row,
                &evidence.source, &evidence.occupancy, s);
        }
    }
    if let (Some(recheck_rect), Some(paint)) = (family_recheck_rect, navigation.family_availability_retry) {
        let recheck_id = detail_family_recheck_id(model.app_id);
        let recheck_waiting = paint.waiting();
        let recheck_hit_clip = detail_secondary_hit_clip(ui, recheck_rect, secondary_clip);
        let recheck_usable = primitives::rect_is_finite(recheck_rect) && recheck_rect.is_positive();
        let recheck_enabled = recheck_usable && !recheck_waiting && (scope.is_some() || fixture)
            && !gear_owns_input && ui.is_enabled() && (fixture || input.secondary_scope.is_some());
        let recheck_waiting_focus = recheck_waiting && recheck_usable
            && !gear_owns_input && ui.is_enabled() && input.secondary_scope.is_some();
        if recheck_waiting_focus && bp.focus.current == Some(recheck_id) {
            bp.focus.take_press();
        }
        if !gear_owns_input && ui.is_enabled() && (fixture || input.secondary_scope.is_some())
            && bp.focus.current == Some(recheck_id) && !recheck_enabled && !recheck_waiting_focus
        {
            bp.focus.take_press();
            bp.focus.current = bp.preferred;
        }
        // sp_row_action consumes the focused edge. Sample its owner first,
        // then require both the widget activation and the painted lease below.
        let recheck_controller = detail_secondary_controller(bp, recheck_id);
        let mut inert_recheck_focus = super::super::focus::Focus::default();
        let recheck_focus = if recheck_enabled || recheck_waiting_focus {
            &mut bp.focus
        } else {
            &mut inert_recheck_focus
        };
        let label = if recheck_waiting { t!("Checking…") } else { t!("Check family copy availability") };
        let value = (!recheck_waiting).then(|| t!("Retry"));
        let recheck_hit = ui.add_enabled_ui(recheck_enabled, |ui| {
            primitives::sp_row_action(
                ui,
                recheck_focus,
                recheck_id,
                recheck_rect,
                if recheck_enabled || recheck_waiting_focus { recheck_hit_clip } else { Rect::NOTHING },
                label,
                None,
                value,
                false,
                s,
            )
        }).inner;
        if !fixture && (recheck_enabled || recheck_waiting_focus) && recheck_hit_clip.is_positive()
            && ui.is_visible() && ui.ctx().current_pass_index() == 0 && !ui.ctx().will_discard()
        {
            note_family_availability_paint(ui.ctx(), paint);
        }
        let recheck_binding = input.secondary_scope.map(|view_scope| private_ui_id((view_scope, paint.binding)));
        let recheck_accepted = if fixture {
            recheck_enabled && recheck_hit.activated
        } else {
            observe_detail_secondary(
                ui,
                recheck_id,
                recheck_binding,
                DetailSecondaryAction::RecheckFamilyAvailability,
                recheck_rect,
                secondary_clip,
                &recheck_hit,
                recheck_enabled && action.is_none() && auxiliary.is_none() && bp.focus.last_dir.is_none(),
                recheck_controller,
                primary_navigation,
            )
        };
        if recheck_accepted && action.is_none() && auxiliary.is_none() && !bp.focus.moved {
            auxiliary = Some(DetailAuxiliary::RecheckFamilyAvailability(paint));
        }
    }
    if let Some(caption) = caption.filter(|caption| caption.intersect(clip).is_positive()) {
        let painter = ui.painter().with_clip_rect(caption.intersect(clip));
        paint::wrapped(&painter, caption.min, &prepared.title, w::font_bold(20.0 * s),
            SpPalette::HIGH_EMPHASIS, content_w, 2);
    }
    // Retire even an earlier pass for the same app when disabled/covered.
    let reveal_key = Id::unique("native-detail-reveal");
    ui.ctx().data_mut(|d| d.remove::<DetailReveal>(reveal_key));
    if sticky_tabs && input.steam_launcher && !gear_owns_input && ui.is_enabled() {
        let geometry = DetailReveal {
            app: model.app_id, pass: ui.ctx().cumulative_pass_nr(), viewport: ui.ctx().viewport_id(),
            epoch: bp.page_focus_epoch, foreground: clip, body: body_clip,
            pinned_body_top: view.top() + natural_band.height(),
            pinned, painted_scroll: view.top() - top, scale: s,
        };
        ui.ctx().data_mut(|d| d.insert_temp(reveal_key, geometry));
    }
    if sticky_tabs && glass > 0.0 && band.intersect(clip).is_positive() {
        let p = ui.painter().with_clip_rect(band.intersect(clip));
        // Real same-frame Glow sampling with the bounded 8px kernel.
        // Do not accidentally claim QAM-specific diagnostic probes from Detail.
        static QAM_TRACE_ACTIVE: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        let trace = *QAM_TRACE_ACTIVE.get_or_init(|| std::env::var_os("AURORA_QAM_BACKDROP_TRACE")
            .is_some_and(|v| matches!(v.to_str(), Some("1" | "sample-once" | "roi-once" | "stages-once"))));
        let blur = if live_glass && !trace {
            // If this viewport lacks a Glow callback, use the explicit solid
            // low-perf fallback; don't pretend that a translucent fill blurs.
            let count = || p.ctx().graphics(|g| g.get(p.layer_id()).map_or(0, |l| l.next_idx().0));
            let before = count();
            super::modal_backdrop_gl::paint_launcher_side_drawer_blur(&p, band, 8.0, s, glass);
            count() > before
        } else { false };
        paint_detail_playbar_background(
            &p, band, s, glass,
            DetailPlayBarSurface::Sticky { blurred: blur, high_contrast: style.high_contrast },
        );
    }


    let compat_addon = detail_game_info_addon(model.compat_badge, model.is_soundtrack, style.native_rail);
    let sp_tabs = [
        prepared.tabs[0].as_sp(),
        prepared.tabs[1].as_sp(),
        prepared.tabs[2].as_sp(),
        prepared.tabs[3].as_sp(),
    ];
    let qa_tab_start = qa_detail.as_ref().map(|_| qa_tool_detail::cursor(ui));
    // Preserve the canonical navigation IDs; only their activation witness
    // is visit-local. A relayout, transfer-driven action-row change, account/
    // game switch or hidden pass cannot inherit an earlier tap on the same ID.
    let tab_admission = (!fixture || input.secondary_scope.is_some()).then_some(DetailTabAdmission {
        scope: if fixture { input.secondary_scope } else { navigation.tab_scope },
        fresh_a: bp.recording_fresh_a,
        inhibit: action.is_some() || auxiliary.is_some() || gear_owns_input
            || input.lb || input.rb || input.start || bp.focus.last_dir.is_some(),
    });
    let (tab_intent,selected_label_painted)=detail_tab_strip_observed(
        ui,
        &mut bp.focus,
        tab_bar_rect,
        clip,
        &sp_tabs,
        model.active_tab.index(),
        if style.native_rail { GlyphFamily::Keyboard } else { input.glyph_family },
        style,
        compat_addon,
        tab_admission,
    );
    if let Some(idx)=tab_intent && action.is_none() {
        action=Some(GameDetailAction::SelectTab(DetailTab::from_index(idx)));
    }
    if let (Some(q), Some(first)) = (qa_detail.as_deref_mut(), qa_tab_start) {
        q.tabs(ui, first, tab_bar_rect);
    }

    if pinned {
        re5_tab_edge_shoulders(ui.painter(),tab_bar_rect,view,clip,input.glyph_family,s);
    }

    // 5. Active Lower Tab Content.
    let panel_area = if calibrated && model.active_tab == DetailTab::Activity {
        detail_calibrated_activity_area(view, flow_strip, s)
    } else {
        detail_activity_body_area(flow_strip, s)
    };
    let switching_tab = matches!(action, Some(GameDetailAction::SelectTab(tab)) if tab != model.active_tab);
    let retire_old_body = switching_tab && !fixture;
    let body_ui = (sticky_tabs || retire_old_body).then(|| {
        let mut body = ui.new_child(egui::UiBuilder::new().max_rect(ui.max_rect()));
        body.set_clip_rect(body_clip);
        if retire_old_body { body.disable(); }
        body
    });
    let content_ui = body_ui.as_ref().unwrap_or(ui);
    // Keep the question in the actual Activity scroller, before its original
    // content. Hidden/unqualified visits contribute no geometry or focus.
    let feedback_h = if model.active_tab == DetailTab::Activity {
        if let Some(mut visit) = bp.detail_compat_feedback.take() {
            let active = navigation.interactive && !gear_owns_input && !retire_old_body
                && action.is_none() && auxiliary.is_none() && !input.lb && !input.rb && !input.start
                && content_ui.is_enabled();
            let height = visit.paint(bp, content_ui, model.app_id, panel_area, body_clip, s, active);
            bp.detail_compat_feedback = Some(visit);
            height
        } else { 0.0 }
    } else { 0.0 };
    let panel_area = panel_area.translate(vec2(0.0, feedback_h));
    let (panel_h, panel_action) = match model.active_tab {
        DetailTab::Activity => {
            let retry_interactive = navigation.interactive && !gear_owns_input
                && action.is_none() && auxiliary.is_none();
            let (receipt_h, retry) = draw_detail_activity_receipt(
                bp, content_ui, panel_area, body_clip, model.app_id, activity_read, s, retry_interactive,
            );
            if let Some(binding) = retry {
                auxiliary = Some(DetailAuxiliary::RetryActivity(binding));
            }
            let allow_generic_empty = activity_read.is_none_or(|state| state.read == DetailRead::Ready);
            let (body_h, event) = draw_activity_tab_observed(
                bp, content_ui, panel_area.translate(vec2(0.0, receipt_h)), body_clip, model, s, gap2,
                style.native_rail && !style.high_contrast, input.social, input.share, allow_generic_empty,
                DetailNavView {
                    interactive: navigation.interactive && !gear_owns_input && action.is_none() && auxiliary.is_none(),
                    ..navigation
                },
                &mut auxiliary,
            );
            (receipt_h + body_h, event)
        },
        DetailTab::YourStuff => {
            let achievement_body_geometry = (live_surface && !sticky_tabs).then(|| DetailReveal {
                app: model.app_id, pass: ui.ctx().cumulative_pass_nr(), viewport: ui.ctx().viewport_id(),
                epoch: bp.page_focus_epoch, foreground: clip, body: body_clip,
                pinned_body_top: body_clip.top(), pinned: false, painted_scroll: view.top() - top, scale: s,
            });
            let (mut height, event, retry) = draw_your_stuff_tab(
                bp, content_ui, panel_area, body_clip, model, s,
                style.native_rail && !style.high_contrast, achievement,
                DetailNavView {
                    interactive:navigation.interactive && !gear_owns_input && action.is_none() && auxiliary.is_none(),
                    achievement_body_geometry,
                    ..navigation
                },
                &mut auxiliary,
            );
            if action.is_none() && auxiliary.is_none() && event.is_none() {
                auxiliary = retry.map(DetailAuxiliary::RetryAchievements);
            }
            if navigation.cards {
                let rect = Rect::from_min_size(
                    pos2(panel_area.left(), panel_area.top() + height + 10.0 * s),
                    vec2(panel_area.width(), paint::row_height(52.0, s)),
                );
                let title = t!("Card collection");
                if let Some(scope) = navigation.scope {
                    let intent = DetailNavIntent { scope, target: DetailNavTarget::Cards };
                    let available = navigation.interactive && !gear_owns_input && action.is_none() && auxiliary.is_none();
                    let (hit, open) = detail_nav_row(bp, content_ui, intent, rect, body_clip, available);
                    paint_detail_profile_entry(content_ui, rect, body_clip, title, t!("Open"), hit.focused, hit.glow, s);
                    if open && action.is_none() && auxiliary.is_none() && event.is_none() {
                        auxiliary = Some(DetailAuxiliary::Navigate(intent));
                    }
                } else {
                    primitives::sp_row_info(content_ui.painter(), rect, title, t!("This page needs a connection to Steam."), s);
                }
                height += 10.0 * s + rect.height();
            }
            if let Some((snapshot, interact)) = notes
                && !matches!(action.as_ref(), Some(GameDetailAction::SelectTab(tab)) if *tab != DetailTab::YourStuff)
            {
                let notes_gap = 14.0 * s;
                // Private text stays in this paint path; it is not included in
                // qa_detail's structured observations or any telemetry.
                height += notes_gap + draw_detail_game_notes(
                    bp, content_ui, panel_area.translate(vec2(0.0, height + notes_gap)), body_clip, s,
                    style.native_rail && !style.high_contrast, snapshot,
                    interact && !gear_owns_input && action.is_none() && auxiliary.is_none() && event.is_none(),
                );
            }
            (height, event)
        },
        DetailTab::Community => {
            let eligible = secondary_eligible && action.is_none() && auxiliary.is_none()
                && !retire_old_body && !input.lb && !input.rb && !input.start;
            let admission = (!fixture || input.secondary_scope.is_some()).then_some(CommunityAdmission {
                scope: (if fixture { input.secondary_scope } else { navigation.tab_scope }).filter(|_| eligible),
                workshop_scope: input.secondary_scope.filter(|_| eligible).and_then(|scope|
                    if fixture { Some(scope) } else {
                        navigation.tab_scope.and_then(|tab| navigation.community_read.workshop_entry.map(|entry| scope.with((tab, entry))))
                    }),
            });
            draw_community_tab_observed(bp, content_ui, panel_area, body_clip, model, s, gap2, &input.store_shots,
                style.native_rail && !style.high_contrast, admission, navigation.community_read)
        },
        DetailTab::GameInfo => draw_game_info_tab(
            bp, content_ui, panel_area, body_clip, model, s, style.native_rail && !style.high_contrast,
            navigation.tab_scope.filter(|_| secondary_eligible && !retire_old_body
                && action.is_none() && auxiliary.is_none() && !input.start && !input.lb && !input.rb),
        ),
    };
    if action.is_none() {
        action = panel_action;
    }

    let total_height = (panel_area.top() + panel_h - top + 36.0 * s).max(view.height());
    ui.set_clip_rect(page_clip);
    if gear_owns_input {
        bp.focus.current = opener;
        bp.focus.hide_ring();
        (total_height, None, None, false)
    } else if auxiliary.is_some() && !gear_owns_input
        && (!matches!(auxiliary, Some(DetailAuxiliary::Navigate(_))) || action.is_none()) {
        (total_height, None, auxiliary, false)
    } else {
        (total_height, action, None, selected_label_painted)
    }
}


/// Only the small legacy presentation uses cached activity as an ornament.
/// On the native rail a cached post or achievement is not an unread flag.
/// The real counts still appear in the existing properties/content.
fn detail_tab_items(
    model: &GameDetailModel, native_rail: bool,
) -> [DetailTabItem; 4] {
    let reference = native_rail && !model.is_soundtrack;
    DetailTab::ALL.map(|tab| {
        let label = if reference {
            tab.official_label()
        } else {
            tab.label().to_owned()
        };
        DetailTabItem {
            id: tab.id(),
            label,
            count: match tab {
                DetailTab::Activity if !reference && !model.is_soundtrack && !model.friends_playing.is_empty() => {
                    Some(model.friends_playing.len())
                }
                DetailTab::YourStuff if !reference && !model.is_soundtrack && model.achievements_total > 0 => {
                    Some(model.achievements_unlocked)
                }
                _ => None,
            },
            // Cached activity/achievements are not a confirmed unread receipt.
            // Until the shared event-read projection supplies one, omit the dot
            // in both native and compact rails.
            unread_dot: false,
        }
    })
}

fn detail_game_info_addon(status: DetailCompatBadge, soundtrack: bool, native_rail: bool) -> Option<SpTabAddon> {
    (!soundtrack && (native_rail || status != DetailCompatBadge::Unknown)).then(|| {
        let (icon, _, color) = status.meta();
        SpTabAddon { index: DetailTab::GameInfo.index(), icon, color }
    })
}


#[derive(Clone, Copy)]
struct DetailTabAdmission {
    scope: Option<Id>,
    fresh_a: bool,
    inhibit: bool,
}

// Legacy paint fixtures test navigation geometry without a dispatching host.
#[cfg(test)]
#[allow(clippy::too_many_arguments)]
fn detail_tab_strip(
    ui: &Ui, focus: &mut super::super::focus::Focus, strip: Rect, clip: Rect,
    tabs: &[SpTabItem<'_>; 4], active_idx: usize, family: GlyphFamily, style: DetailPaintStyle,
    addon: Option<SpTabAddon>,
) -> Option<usize> {
    detail_tab_strip_scoped(ui, focus, strip, clip, tabs, active_idx, family, style, addon, None)
}

#[cfg(test)]
#[allow(clippy::too_many_arguments)]
fn detail_tab_strip_scoped(
    ui: &Ui, focus: &mut super::super::focus::Focus, strip: Rect, clip: Rect,
    tabs: &[SpTabItem<'_>; 4], active_idx: usize, family: GlyphFamily, style: DetailPaintStyle,
    addon: Option<SpTabAddon>, admission: Option<DetailTabAdmission>,
) -> Option<usize> {
    detail_tab_strip_observed(ui,focus,strip,clip,tabs,active_idx,family,style,addon,admission).0
}

#[allow(clippy::too_many_arguments)]
fn detail_tab_strip_observed(
    ui: &Ui, focus: &mut super::super::focus::Focus, strip: Rect, clip: Rect,
    tabs: &[SpTabItem<'_>; 4], active_idx: usize, family: GlyphFamily, style: DetailPaintStyle,
    addon: Option<SpTabAddon>, admission: Option<DetailTabAdmission>,
) -> (Option<usize>,bool) {
    use super::super::focus::Place;
    let mut activated = None;
    let selected_label_painted=super::tab_band_paint::paint_detail_tab_strip(
        ui.painter(),
        strip,
        clip.intersect(ui.clip_rect()),
        tabs,
        active_idx,
        family,
        super::tab_band_paint::DetailTabStyle {
            scale: style.scale,
            high_contrast: style.high_contrast,
            native_rail: style.native_rail,
        },
        addon,
        |i, hit_rect, clipped| {
            let controller = admission.is_some_and(|a| a.fresh_a && focus.controller_press_on(tabs[i].id)
                && !focus.moved && focus.last_dir.is_none());
            let hit = focus.item(ui, tabs[i].id, hit_rect, clipped, Place::Page);
            let accepted = if let Some(a) = admission {
                observe_detail_secondary(ui, tabs[i].id, a.scope,
                    DetailSecondaryAction::Tab { active: active_idx, target: i },
                    hit_rect, clipped, &hit, !a.inhibit && activated.is_none(),
                    controller && !focus.moved, a.inhibit || focus.moved)
            } else {
                hit.activated
            };
            if accepted { activated = Some(i); }
            if let Some(response) = hit.response {
                if clipped.contains_rect(hit_rect) && ui.is_visible()
                    && ui.opacity()>=0.99 && ui.is_enabled() {
                    response.widget_info(||egui::WidgetInfo::selected(
                        egui::WidgetType::Button,true,i==active_idx,tabs[i].label));
                }
                response.on_hover_cursor(egui::CursorIcon::PointingHand);
            }
            if hit.focused {
                focus.hide_ring();
            }
            super::tab_band_paint::TabState { focused: hit.focused, glow: hit.glow }
        },
    );
    (activated,selected_label_painted)
}

// ---------- Hero & Action Row Painting Helpers ----------

#[derive(Clone, Copy)]
struct StickyGlass {
    scope: Id,
    last_frame: u64,
    from: f32,
    target: bool,
    start: f64,
}

// CSS ease-in-out B(.42,0,.58,1). Invert the x coordinate.
fn sticky_glass_curve(t: f32) -> f32 {
    if t <= 0.0 { return 0.0; }
    if t >= 1.0 { return 1.0; }
    let (mut lo, mut hi) = (0.0, 1.0);
    for _ in 0..16 {
        let u = (lo+hi)*0.5;
        let v = 1.0-u;
        let x = 3.0*v*v*u*0.42+3.0*v*u*u*0.58+u*u*u;
        if x < t { lo=u; } else { hi=u; }
    }
    let u=(lo+hi)*0.5;
    u*u*(3.0-2.0*u)
}

impl StickyGlass {
    fn value(self, now: f64) -> f32 {
        let target = if self.target { 1.0 } else { 0.0 };
        let phase = ((now-self.start)/0.210).clamp(0.0,1.0) as f32;
        self.from + (target-self.from)*sticky_glass_curve(phase)
    }
}

/// Single owner/visit-scoped animation slot; covered/offscreen/low-motion
/// snaps immediately and never schedules a new animation wake.
fn sticky_glass_alpha(ctx: &egui::Context, scope: Id, pinned: bool, animate: bool) -> f32 {
    let key = Id::new("mt18-detail-sticky-glass");
    let target = if pinned { 1.0 } else { 0.0 };
    let now = ctx.input(|i| i.time);
    if !animate || !now.is_finite() {
        ctx.data_mut(|d| d.remove::<StickyGlass>(key));
        return target;
    }
    let frame = ctx.cumulative_frame_nr();
    let previous = ctx.data(|d| d.get_temp::<StickyGlass>(key));
    let mut state = previous.filter(|p| p.scope==scope && frame>=p.last_frame
        && frame.saturating_sub(p.last_frame)<=1 && now>=p.start)
        .unwrap_or(StickyGlass { scope, last_frame: frame, from: target, target: pinned, start: now });
    if state.target != pinned {
        state.from = state.value(now);
        state.target = pinned;
        state.start = now;
    }
    let alpha=state.value(now);
    state.last_frame=frame;
    let remaining=0.210-(now-state.start);
    if remaining > 0.0 && (state.from-target).abs()>0.0001 {
        ctx.request_repaint_after(std::time::Duration::from_secs_f64(remaining.min(0.016)));
    }
    ctx.data_mut(|d| d.insert_temp(key,state));
    alpha
}

fn resolve_primary_cta(model: &GameDetailModel) -> (Option<&'static str>, String, SpButtonKind, Option<f32>) {
    // Hard Soundtrack safety guard: never render Play / Install / Update / Resume for a soundtrack.
    if model.is_soundtrack {
        let downloaded = matches!(
            model.primary_cta,
            PrimaryCtaKind::SoundtrackBrowse { downloaded: true }
        );
        return if downloaded {
            (
                Some(icons::FOLDER),
                t!("Browse files").to_uppercase(),
                SpButtonKind::Neutral,
                None,
            )
        } else {
            (
                Some(icons::STORE),
                t!("Store Page").to_uppercase(),
                SpButtonKind::Neutral,
                None,
            )
        };
    }

    match &model.primary_cta {
        PrimaryCtaKind::Play => (
            Some(icons::PLAY),
            t!("Play").to_string(),
            SpButtonKind::PlayGreen,
            None,
        ),
        PrimaryCtaKind::Install => (
            Some(icons::DOWNLOAD),
            t!("Install").to_uppercase(),
            SpButtonKind::InstallBlue,
            None,
        ),
        PrimaryCtaKind::Update => (
            Some(icons::REFRESH),
            t!("Update").to_uppercase(),
            SpButtonKind::InstallBlue,
            None,
        ),
        PrimaryCtaKind::Queued => (
            Some(icons::CLOCK),
            format!("{} · {}", t!("View Downloads"), t!("Queued")).to_uppercase(),
            SpButtonKind::Neutral,
            None,
        ),
        PrimaryCtaKind::Launching { label, cancelable } => (
            Some(if *cancelable { icons::X } else { icons::CLOCK }),
            label.to_uppercase(),
            SpButtonKind::Neutral,
            None,
        ),
        PrimaryCtaKind::Status { label, icon } => (
            Some(*icon), label.to_uppercase(), SpButtonKind::Neutral, None,
        ),
        PrimaryCtaKind::Downloading { progress, label } => {
            let frac = if progress.is_finite() {
                progress.clamp(0.0, 1.0)
            } else {
                0.0
            };
            let text = if label.is_empty() {
                format!("{}%", (frac * 100.0).round() as u32)
            } else {
                label.to_uppercase()
            };
            (
                Some(icons::DOWNLOAD),
                text,
                SpButtonKind::InstallBlue,
                Some(frac),
            )
        }
        PrimaryCtaKind::Exiting { label } => (
            Some(icons::CLOCK), label.to_uppercase(), SpButtonKind::Neutral, None,
        ),
        PrimaryCtaKind::CurrentGameMenu => (
            Some(icons::LIST), t!("Current game menu").to_uppercase(), SpButtonKind::Neutral, None,
        ),
        PrimaryCtaKind::Running { can_resume } => {
            let text = if *can_resume {
                t!("Resume").to_uppercase()
            } else {
                t!("Playing now").to_uppercase()
            };
            // A process that is already playing without a resumable surface
            // is status, not a second Play action.
            if *can_resume {
                (Some(icons::PLAY), text, SpButtonKind::PlayGreen, None)
            } else {
                (Some(icons::INFO), text, SpButtonKind::Neutral, None)
            }
        }
        PrimaryCtaKind::SoundtrackBrowse { downloaded } => {
            if *downloaded {
                (
                    Some(icons::FOLDER),
                    t!("Browse files").to_uppercase(),
                    SpButtonKind::Neutral,
                    None,
                )
            } else {
                (
                    Some(icons::STORE),
                    t!("Store Page").to_uppercase(),
                    SpButtonKind::Neutral,
                    None,
                )
            }
        }
    }
}

#[cfg(test)]
fn detail_primary_cta_button(
    ui: &Ui, focus: &mut super::super::focus::Focus, id: Id, rect: Rect, clip: Rect,
    model: &GameDetailModel, style: DetailPaintStyle,
) -> super::super::focus::Hit {
    paint_model_cta(ui, focus, id, rect, clip, model, style, &resolve_primary_cta(model))
}

fn paint_model_cta(
    ui: &Ui, focus: &mut super::super::focus::Focus, id: Id, rect: Rect, clip: Rect,
    model: &GameDetailModel, style: DetailPaintStyle, (icon, label, kind, progress): &CtaPaint,
) -> super::super::focus::Hit {
    let hit_clip = detail_action_slot_clip_with_floor(ui, rect, clip, style.action_hit_floor);
    if !model.is_soundtrack && matches!(model.primary_cta, PrimaryCtaKind::Play) {
        detail_installed_play_button(ui, focus, id, rect, hit_clip, label, style)
    } else if !model.is_soundtrack && matches!(model.primary_cta, PrimaryCtaKind::Install)
        && style.native_ambient && !style.high_contrast
    {
        detail_native_install_button(ui, focus, id, rect, hit_clip, clip, label, style.scale, style.action_hit_floor)
    } else if let Some((command, phase)) = detail_transfer_copy(model) {
        paint_detail_transfer_cta(ui, focus, id, rect, hit_clip, command, phase, label, *icon, *progress, style)
    } else {
        primitives::sp_button_with_hit_floor(ui, focus, id, rect, hit_clip, *icon, label, *kind, *progress, style.scale, style.action_hit_floor)
    }
}

/// Split the explicitly composed Detail transfer label into its two paint
/// roles. This is presentation-only: state/authorization still come from the
/// exact copy, phase and job sealed by DetailPrimaryScope.
fn detail_transfer_copy(model: &GameDetailModel) -> Option<(&str, &str)> {
    if model.is_soundtrack {
        return None;
    }
    let command = t!("View Downloads");
    let tail = |label: &str| label.starts_with(command) && label[command.len()..].starts_with(" · ");
    let phase = match &model.primary_cta {
        // Queued opens the same Downloads destination, without a gauge.
        PrimaryCtaKind::Queued => t!("Queued"),
        // Busy uses the formatted action/phase pair. Moving and backup
        // also use Downloading for the determinate face, but never this copy.
        PrimaryCtaKind::Downloading { label, .. } if tail(label) => &label[command.len() + " · ".len()..],
        // Busy without a denominator has the pair but no gauge. Held or
        // failed downloads retain their real reason without inventing one.
        PrimaryCtaKind::Status { label, icon } if *icon == icons::DOWNLOAD => {
            // An app-level pending operation without a matching installation
            // owns a destination only. It is not a second progress/phase label.
            if label == command { return None; }
            if tail(label) { &label[command.len() + " · ".len()..] } else { label.as_str() }
        }
        _ => return None,
    };
    (!phase.is_empty()).then_some((command, phase))
}

#[allow(clippy::too_many_arguments)]
fn paint_detail_transfer_cta(
    ui: &Ui, focus: &mut super::super::focus::Focus, id: Id, rect: Rect, clip: Rect,
    command: &str, phase: &str, qa_label: &str, icon: Option<&'static str>,
    progress: Option<f32>, style: DetailPaintStyle,
) -> super::super::focus::Hit {
    use super::super::focus::{Hit, Place};
    if !primitives::rect_is_finite(rect) || !rect.is_positive() {
        return Hit { focused: false, activated: false, glow: 0.0, response: None };
    }
    let s = primitives::sanitize_scale(style.scale);
    let mut hit = focus.item(ui, id, detail_hit_rect_with_floor(rect, style.action_hit_floor), clip, Place::Page);
    let mut pressed = false;
    if let Some(response) = hit.response.take() {
        pressed = response.is_pointer_button_down_on();
        hit.response = Some(response.on_hover_cursor(egui::CursorIcon::PointingHand)
            .on_hover_text(format!("{command} · {phase}")));
    }
    if hit.focused {
        focus.hide_ring();
    }
    let painter = ui.painter();
    paint::qa_record_control(painter, rect, qa_label);
    let radius = primitives::corner_radius(SpMetrics::RADIUS_SM * s);
    let has_progress = progress.filter(|frac| frac.is_finite());
    let neutral_focus = hit.focused && has_progress.is_none();
    let bg = if neutral_focus {
        SpPalette::FOCUS_BG
    } else if pressed {
        SpPalette::GREYNEUTRAL_7
    } else if has_progress.is_some() {
        SpPalette::GREYNEUTRAL_6
    } else {
        SpPalette::GREYNEUTRAL_7
    };
    painter.rect_filled(rect, radius, bg);
    if let Some(frac) = has_progress.filter(|frac| *frac > 0.001) {
        let fill = Rect::from_min_size(rect.min, vec2(rect.width() * frac.clamp(0.0, 1.0), rect.height()));
        painter.with_clip_rect(fill.intersect(painter.clip_rect()))
            .rect_filled(rect, radius, SpPalette::BLUE_8);
    }
    if hit.focused && (!neutral_focus || style.high_contrast) {
        let outline = if neutral_focus { SpPalette::BLUE_8 } else { SpPalette::FOCUS_BG };
        painter.rect_stroke(rect.expand(1.5 * s), radius,
            Stroke::new((2.0 * s).max(1.5), outline), StrokeKind::Outside);
    }
    let p = painter.with_clip_rect(rect.intersect(painter.clip_rect()));
    let ink = if neutral_focus { SpPalette::FOCUS_INK } else { SpPalette::HIGH_EMPHASIS };
    let inset = (12.0 * s).min(rect.width() * 0.12);
    let width = (rect.width() - 2.0 * inset).max(1.0);
    let text_scale = s.min(rect.height() / 42.0);
    let command_font = w::font_bold(16.0 * text_scale);
    let phase_font = w::font_medium(14.0 * text_scale);
    let glyph_width = 26.0 * text_scale;
    let fits_glyph = icon.is_some() && width - glyph_width >= paint::text_width(&p, command, command_font.clone())
        .max(paint::text_width(&p, phase, phase_font.clone()));
    let used_glyph = if fits_glyph { glyph_width } else { 0.0 };
    if let Some(glyph) = icon.filter(|_| fits_glyph) {
        paint::line(&p, pos2(rect.left() + inset + 0.38 * glyph_width, rect.center().y),
            Align2::CENTER_CENTER, glyph, w::font(18.0 * text_scale), ink, glyph_width);
    }
    let x = rect.center().x + used_glyph * 0.5;
    paint::line(&p, pos2(x, rect.top() + rect.height() * 0.29),
        Align2::CENTER_CENTER, command, command_font, ink, width - used_glyph);
    // Reserve the producer's measured number before ellipsizing a long
    // localized phase. Held/indeterminate states never get a number here.
    let lower = rect.top() + rect.height() * 0.71;
    let lower_width = width - used_glyph;
    let split = has_progress.and_then(|frac| {
        let (phase, number) = phase.rsplit_once(' ')?;
        let expected = (100.0 * frac.clamp(0.0, 1.0)).round() as u32;
        let measured = number.strip_suffix('%')?.parse::<u32>().ok()?;
        (!phase.is_empty() && measured == expected).then_some((phase, number))
    });
    if let Some((phase, number)) = split {
        let number_w = paint::text_width(&p, number, phase_font.clone()) + 2.0 * text_scale;
        let gap = 6.0 * text_scale;
        if lower_width >= number_w {
            // The measured suffix is independently legible even if the
            // phase cannot fit a full ellipsis at the smallest viewport.
            // Full command and phase remain in the existing hover readout.
            let phase_width = (lower_width - number_w - gap).max(0.0);
            if phase_width > 0.0 {
                paint::line(&p, pos2(x - lower_width * 0.5, lower), Align2::LEFT_CENTER,
                    phase, phase_font.clone(), ink, phase_width);
            }
            paint::line(&p, pos2(x + lower_width * 0.5, lower), Align2::RIGHT_CENTER,
                number, phase_font, ink, number_w);
            return hit;
        }
    }
    paint::line(&p, pos2(x, lower), Align2::CENTER_CENTER, phase, phase_font, ink, lower_width);
    hit
}


/// The ordinary Odin install CTA keeps its action and hit target. Its focused
/// shell is flat blue with the glyph and label in the leading action slots.
fn detail_native_install_button(
    ui: &Ui, focus: &mut super::super::focus::Focus, id: Id, rect: Rect, clip: Rect,
    paint_clip: Rect, label: &str, scale: f32, min_hit_points: f32,
) -> super::super::focus::Hit {
    use super::super::focus::{Hit, Place};
    if !primitives::rect_is_finite(rect) {
        return Hit { focused: false, activated: false, glow: 0.0, response: None };
    }
    let s = primitives::sanitize_scale(scale);
    let hit_rect = detail_hit_rect_with_floor(rect, min_hit_points);
    let mut hit = focus.item(ui, id, hit_rect, clip, Place::Page);
    hit.response = hit.response.map(|r| r.on_hover_cursor(egui::CursorIcon::PointingHand));
    let p = ui.painter();
    let radius = primitives::corner_radius(SpMetrics::RADIUS_SM * s);
    if hit.focused {
        focus.hide_ring();
        p.rect_filled(rect, radius, SpPalette::BLUE_8);
    } else {
        // We have a focused official reference. Keep the established idle face.
        primitives::sp_horizontal_gradient(p, rect, radius, SpPalette::INSTALL_GRADIENT_START,
            SpPalette::INSTALL_GRADIENT_END);
    }

    let p = p.with_clip_rect(rect.intersect(paint_clip).intersect(p.clip_rect()));
    let pad = (18.0 * s).min(rect.width() * 0.14);
    let ico_w = (23.0 * s).min(rect.width() * 0.20);
    let ico_h = (22.0 * s).min(rect.height() * 0.52);
    let logo = Rect::from_min_size(
        pos2(rect.left() + pad, rect.center().y - ico_h * 0.5 - s),
        vec2(ico_w, ico_h),
    );
    let at = |x, y| pos2(logo.left() + x * ico_w, logo.top() + y * ico_h);
    let ink = SpPalette::HIGH_EMPHASIS;
    let line = Stroke::new((3.1 * s).min(ico_w * 0.20).max(1.0), ink);
    p.line_segment([at(0.50, 0.02), at(0.50, 0.55)], line);
    p.line_segment([at(0.24, 0.36), at(0.50, 0.62)], line);
    p.line_segment([at(0.76, 0.36), at(0.50, 0.62)], line);
    for (x0, y0, x1, y1) in [(0.0, 0.68, 0.15, 1.0), (0.85, 0.68, 1.0, 1.0), (0.0, 0.84, 1.0, 1.0)] {
        p.rect_filled(Rect::from_min_max(at(x0, y0), at(x1, y1)), CornerRadius::ZERO, ink);
    }
    let label_x = logo.right() + (18.0 * s).min(rect.width() * 0.12);
    let _ = paint::line(&p, pos2(label_x, rect.center().y), Align2::LEFT_CENTER, label,
        w::font((SpTypography::PLAY_BUTTON - 3.0) * s), ink, (rect.right() - pad - label_x).max(1.0));
    hit
}

fn detail_high_contrast(ui: &Ui) -> bool {
    ui.ctx().data(|d| {
        d.get_temp::<bool>(Id::unique("aurora_decky_live_high_contrast")).unwrap_or(false)
    })
}

/// The installed, non-running Play CTA uses the face of the actual focused state.
/// Keep this treatment local: downloads, Resume, soundtracks and all other
/// Steam-skin buttons still render through the shared primitive unchanged.
fn detail_installed_play_button(
    ui: &Ui, focus: &mut super::super::focus::Focus, id: Id, rect: Rect, clip: Rect,
    label: &str, style: DetailPaintStyle,
) -> super::super::focus::Hit {
    use super::super::focus::{Hit, Place};
    let DetailPaintStyle { scale: s, high_contrast, .. } = style;
    if !primitives::rect_is_finite(rect) {
        return Hit { focused: false, activated: false, glow: 0.0, response: None };
    }
    let hit_rect = detail_hit_rect_with_floor(rect, style.action_hit_floor);
    let mut hit = focus.item(ui, id, hit_rect, clip, Place::Page);
    hit.response = hit.response.map(|r| r.on_hover_cursor(egui::CursorIcon::PointingHand));

    if hit.focused {
        focus.hide_ring();
    }
    paint_detail_installed_play_face(ui.painter(), rect, label, s, hit.focused, high_contrast);
    hit
}

/// Keep these exact glyph metrics local to the game action strip; the
/// 40px controller toolbar and the AuroraDefault button renderer are separate.
fn detail_icon_button(
    ui: &Ui, focus: &mut super::super::focus::Focus, id: Id, rect: Rect, clip: Rect,
    icon: &str, hint: &str, normal_ink: Color32, style: DetailPaintStyle,
) -> super::super::focus::Hit {
    use super::super::focus::{Hit, Place};
    let DetailPaintStyle { scale: s, high_contrast, .. } = style;
    if !primitives::rect_is_finite(rect) {
        return Hit { focused: false, activated: false, glow: 0.0, response: None };
    }
    let hit_rect = detail_hit_rect_with_floor(rect, style.action_hit_floor);
    let mut hit = if detail_action_slot_can_host_hit_with_floor(rect, style.action_hit_floor) {
        focus.item(ui, id, hit_rect, detail_action_slot_clip_with_floor(ui, rect, clip, style.action_hit_floor), Place::Page)
    } else {
        Hit { focused: false, activated: false, glow: 0.0, response: None }
    };
    if hit.focused {
        focus.hide_ring();
    }
    paint_detail_icon_face(
        ui.painter(), rect, ui.clip_rect().intersect(clip), icon, normal_ink, s,
        hit.focused, high_contrast, style.native_rail,
    );
    if let Some(response) = hit.response.take() {
        hit.response = Some(response.on_hover_cursor(egui::CursorIcon::PointingHand).on_hover_text(hint));
    }
    hit
}

/// Place publisher art in its own per-app slot without relocating fallback text.
fn detail_logo_slot(
    layout: &GameDetailHeroLayout, anchor: Option<LibraryLogoAnchor>, local_override: bool,
) -> (Rect, Align2) {
    use LibraryLogoAnchor::*;
    let anchor = if local_override { BottomLeft } else { anchor.unwrap_or(BottomLeft) };
    if anchor == BottomLeft {
        return (layout.logo_rect, Align2::LEFT_BOTTOM);
    }
    let band = layout.logo_band;
    let size = layout.logo_rect.size();
    let x = band.center().x - size.x * 0.5;
    let (y, alignment) = match anchor {
        CenterTop => (band.top(), Align2::CENTER_TOP),
        CenterCenter => (band.center().y - size.y * 0.5, Align2::CENTER_CENTER),
        CenterBottom => (band.bottom() - size.y, Align2::CENTER_BOTTOM),
        BottomLeft => unreachable!("handled above"),
    };
    (Rect::from_min_size(pos2(x, y), size), alignment)
}

#[derive(Default)]
struct DetailBodyMaterial {
    caption_below_cover: bool,
    texture: Option<egui::load::SizedTexture>,
    reflection: Option<egui::TextureId>,
    wash: Option<DetailWash>,
}

/// Retired local URIs must never use a previously resident texture.
fn detail_product_art<'a>(ui: &Ui, size: egui::Vec2, selected: &'a str, stock: &'a str,
    cover: bool) -> (w::CoverStatus, Option<(&'a str, egui::load::SizedTexture)>) {
    use w::CoverStatus;
    let custom = selected != stock && !selected.is_empty() && crate::local_art::is_registered_uri(selected);
    let mut pending = false;
    for url in [custom.then_some(selected), Some(stock)].into_iter().flatten() {
        if url.is_empty() { continue; }
        let (status, texture) = if cover {
            w::cover_texture_first_for_size(ui, size, &[url])
        } else {
            let texture = w::load_contained_texture(ui, url, size);
            let status = if texture.is_some() { CoverStatus::Ready }
                else if w::image_state(ui, url) == w::ImageState::Missing { CoverStatus::Missing }
                else { CoverStatus::Loading };
            (status, texture)
        };
        if let Some(texture) = texture.filter(|t| t.size.x.is_finite() && t.size.y.is_finite()
            && t.size.x > 0.0 && t.size.y > 0.0) {
            return (CoverStatus::Ready, Some((url, texture)));
        }
        pending |= status == CoverStatus::Loading;
    }
    (if pending { CoverStatus::Loading } else { CoverStatus::Missing }, None)
}

fn paint_hero_banner(
    ui: &Ui, layout: &GameDetailHeroLayout, model: &GameDetailModel,
    logo_anchor: Option<LibraryLogoAnchor>, behind_gear: bool, page_clip: Rect, style: DetailPaintStyle,
    steam_art: Option<DetailArtRoot<'_>>,
) -> DetailBodyMaterial {
    let selected_hero = crate::builtin::library::game_art_hero(model.app_id);
    let selected_logo = crate::builtin::library::game_art_logo(model.app_id);
    paint_hero_banner_with_art(ui, layout, model, logo_anchor, behind_gear, page_clip, style,
        steam_art, &selected_hero, &selected_logo)
}

fn paint_hero_banner_with_art(
    ui: &Ui, layout: &GameDetailHeroLayout, model: &GameDetailModel,
    logo_anchor: Option<LibraryLogoAnchor>, behind_gear: bool, page_clip: Rect, style: DetailPaintStyle,
    steam_art: Option<DetailArtRoot<'_>>, selected_hero: &str, selected_logo: &str,
) -> DetailBodyMaterial {
    let DetailPaintStyle { scale: s, high_contrast, .. } = style;
    let hero_rect = layout.hero_rect;
    if !primitives::rect_is_finite(hero_rect) {
        return DetailBodyMaterial::default();
    }

    let stock_hero = art::hero(model.app_id);
    let header_url = art::header(model.app_id);
    let (hero_status, hero) = detail_product_art(ui, hero_rect.size(), selected_hero, &stock_hero, true);
    let hero_ready = hero.is_some();
    let (front, backdrop) = if let Some((url, texture)) = hero {
        (Some(texture), Some(url))
    } else if hero_status == w::CoverStatus::Missing {
        let header = w::cover_texture_first(ui, hero_rect, &[header_url.as_str()]);
        let source = header.as_ref().map(|_| header_url.as_str());
        (header, source)
    } else {
        (None, None)
    };
    let hero_visible = hero_rect.intersect(ui.clip_rect()).is_positive();
    let body_visible = detail_ambient_band(hero_rect, style).intersect(page_clip).is_positive();
    let blur = if style.native_ambient && hero_ready && !behind_gear && !high_contrast
        && detail_blur_reflection_rect(hero_rect).is_some_and(|r| r.intersect(page_clip).is_positive())
    {
        steam_art.and_then(|(root, runtime)| {
            backdrop.and_then(|url| detail_real_blur_texture(ui.ctx(), root, runtime, model.app_id, url))
        })
    } else {
        None
    };
    let reflection = front.and_then(|art| {
        paint_detail_hero_art(ui.painter(), hero_rect, ui.clip_rect(), art, blur.map(|tex| tex.id))
    });
    let wants_underlay = !model.is_soundtrack && !high_contrast && (hero_visible || body_visible);
    // Only the separately sourced publisher image can be the native reflection.
    // Pending, missing and unsupported pairs keep the original soft fallback.
    let soft_hero = ((wants_underlay && reflection.is_none()) || (behind_gear && hero_visible))
        .then(|| backdrop.and_then(|url| detail_soft_art_texture(ui, hero_rect, url, false)))
        .flatten();
    if behind_gear && let Some(art) = soft_hero {
        paint_detail_art(ui, hero_rect, art, None);
    }
    super::chrome::remember_detail_backdrop(ui, model.app_id, hero_rect, backdrop.map(str::to_owned));
    if backdrop.is_none() {
        primitives::sp_vertical_gradient(
            ui.painter(),
            hero_rect,
            SpPalette::GREYNEUTRAL_6,
            SpPalette::GREYNEUTRAL_2,
        );
    }

    // Layer 1: artwork-only top veil behind the transparent chrome.
    paint_detail_top_veil(ui.painter(), layout, style, backdrop.unwrap_or(""), hero_ready, behind_gear);

    let underlay = if wants_underlay { soft_hero } else { None };
    let wash = if style.native_ambient && reflection.is_none() && body_visible && !behind_gear && !high_contrast {
        if !hero_ready {
            // A previously drawn page/artwork cannot color a pending or missing Hero.
            ui.ctx().data_mut(|data| data.remove::<DetailWashCache>(detail_wash_cache_id()));
            None
        } else if underlay.is_none() {
            backdrop.and_then(|url| ready_detail_wash(ui, model.app_id, hero_rect, url))
        } else {
            None
        }
    } else {
        None
    };
    // When the real same-game `hero_blur` 0.2 reflection is active on the native
    // ambient surface, SteamOS renders the sharp Hero cleanly right to the
    // `350.5 CSS px` seam (`library.detail.default.png` y=497/498) without a
    // dark bottom gradient band. Retain the protective edge shade for missing
    // blur, fallback headers, high-contrast, and Soundtracks.
    if !(style.native_ambient && reflection.is_some()) {
        let native_edge = hero_ready && !model.is_soundtrack && !high_contrast;
        let (edge, shade) = detail_hero_edge_shade(hero_rect, native_edge);
        primitives::sp_vertical_gradient(ui.painter(), edge, Color32::TRANSPARENT, shade);
    }

    // Resolve before choosing the anchor. Pending art cannot displace stock
    // with a title or force the local left-bottom preference.
    let stock_logo = art::logo(model.app_id);
    let (logo_status, logo) = detail_product_art(ui, layout.logo_rect.size(), selected_logo, &stock_logo, false);
    let local_override = backdrop.is_some_and(|url| url.starts_with("file://"))
        || logo.as_ref().is_some_and(|(url, _)| url.starts_with("file://"));
    let (slot, align) = detail_logo_slot(layout, logo_anchor, local_override);
    if let Some((url, logo)) = logo {
        let blurred_logo = behind_gear && detail_soft_art_texture(ui, slot, url, true)
            .is_some_and(|art| paint_detail_art(ui, slot, art, Some(align)));
        if !blurred_logo {
            paint_detail_logo(ui.painter(), slot, align, logo.id, logo.size);
        }
    }
    let missing_logo = logo_status == w::CoverStatus::Missing;
    if missing_logo && show_detail_title_fallback(backdrop.is_some(), &model.name) {
        paint_hero_title(ui.painter(), layout.logo_rect, &model.name, s);
    }
    DetailBodyMaterial { texture: underlay, reflection, wash,
        caption_below_cover: missing_logo && backdrop.is_some() && !model.name.trim().is_empty() }
}


/// Keep the measured artwork-space 75 CSS px veil on the uncovered native Hero.
/// The shared painter owns its extent and clip, independently of control zoom.
/// Do not rescale artwork or change fallback, focus/readability or modal paths.
fn paint_detail_top_veil(
    p: &Painter, layout: &GameDetailHeroLayout, style: DetailPaintStyle,
    hero_url: &str, hero_ready: bool, behind_gear: bool,
) {
    let native_sharp = style.native_ambient && !style.high_contrast && hero_ready && !behind_gear
        && !hero_url.starts_with("file://");
    paint_detail_hero_veil(p, layout.hero_rect, layout.top_gradient_rect, native_sharp);
}

fn detail_hero_cover_uv(art: egui::load::SizedTexture, rect: Rect) -> Option<Rect> {
    detail_cover_uv(art.size, rect)
}

fn detail_ambient_band(hero: Rect, style: DetailPaintStyle) -> Rect {
    let height = if style.native_ambient { 330.0 } else { 222.0 };
    Rect::from_min_size(pos2(hero.left(), hero.bottom()), vec2(hero.width(), height * style.scale))
}

#[derive(Clone)]
struct DetailWashCache {
    app: AppId,
    uri: String,
    aspect_bucket: u32,
    wash: DetailWash,
}

fn detail_wash_cache_id() -> Id {
    Id::unique("sp-detail-current-body-wash")
}

/// One viewport-local value. The URI must be exactly the sized source used
/// for the sharp Hero; never start a new decode when CPU pixels are gone.
fn ready_detail_wash(ui: &Ui, app: AppId, hero: Rect, hero_url: &str) -> Option<DetailWash> {
    let uri = w::sized_url(hero_url, hero.size() * ui.ctx().pixels_per_point(), true);
    if uri == hero_url { return None; }
    detail_cached_wash(ui.ctx(), app, hero, &uri, || {
        crate::sized_images::with_existing_sized_image(&uri, |image| detail_sample_wash(image, hero)).flatten()
    })
}

fn detail_cached_wash(
    ctx: &egui::Context, app: AppId, hero: Rect, uri: &str, sample: impl FnOnce() -> Option<DetailWash>,
) -> Option<DetailWash> {
    if !primitives::rect_is_finite(hero) { return None; }
    let aspect = hero.width() / hero.height();
    if !aspect.is_finite() || aspect <= 0.0 { return None; }
    let aspect_bucket = (aspect * 4096.0).round() as u32;
    let slot = detail_wash_cache_id();
    if let Some(wash) = ctx.data_mut(|data| {
        let old = data.get_temp::<DetailWashCache>(slot)?;
        if old.app == app && old.uri == uri && old.aspect_bucket == aspect_bucket {
            Some(old.wash)
        } else {
            data.remove::<DetailWashCache>(slot);
            None
        }
    }) { return Some(wash); }
    let wash = sample()?;
    ctx.data_mut(|data| data.insert_temp(slot, DetailWashCache { app, uri: uri.to_owned(), aspect_bucket, wash }));
    Some(wash)
}

/// Six overlapping means across the lower visible crop. Sample a bounded
/// grid (<=288 pixels total) of the existing raster, not a picture or copied
/// capture. Transparent placeholders do not contribute a false color.
fn paint_detail_body_material(
    p: &Painter, hero: Rect, page_clip: Rect, body: DetailBodyMaterial, style: DetailPaintStyle,
) {
    if style.native_ambient && !style.high_contrast && let Some(blur) = body.reflection {
        paint_detail_reflected_body(p, hero, page_clip, Some(blur));
        return;
    }
    let paint_native_tint = |p: &Painter| {
        if style.native_ambient && !style.high_contrast {
            // Apply the same BasicUI .25 dark body veil (`rgba(14,20,27,0.25)`)
            // used by `paint_detail_reflected_body` so fallback/pending blur never
            // renders +15..20 RGB brighter than SteamOS.
            paint_detail_reflected_body(p, hero, page_clip, None);
        }
    };
    if let Some(art) = body.texture {
        paint_detail_art_underlay(p, hero, page_clip, art, style);
        paint_native_tint(p);
        return;
    }
    if !style.native_ambient || style.high_contrast { return; }
    if let Some(wash) = body.wash {
        let band = detail_ambient_band(hero, style);
        paint_detail_sampled_wash(p, band, page_clip, wash);
    }
    paint_native_tint(p);
}

/// Ambient color behind the action/tabs, not a second copy of the visible hero.
/// The same bounded real artwork supplies a longer color field on Odin; no
/// new decode, full-screen fill, interaction or user/account data is needed.
fn paint_detail_art_underlay(
    p: &Painter, hero: Rect, clip: Rect, art: egui::load::SizedTexture, style: DetailPaintStyle,
) {
    let Some(uv) = detail_hero_cover_uv(art, hero) else { return; };
    let band = detail_ambient_band(hero, style);
    let h = band.height();
    let clipped = band.intersect(clip).intersect(p.clip_rect());
    if !clipped.is_positive() { return; }
    let stops: &[(f32, u8)] = if style.native_ambient {
        &[(0.0, 56), (0.42, 48), (0.84, 40), (1.0, 0)]
    } else {
        &[(0.0, 76), (0.42, 56), (1.0, 0)]
    };
    let mut mesh = egui::Mesh::with_texture(art.id);
    for &(t, opacity) in stops {
        let py = band.top() + t * h;
        let sy = uv.bottom() - 0.44 * uv.height() * t;
        let color = Color32::WHITE.gamma_multiply(opacity as f32 / 255.0);
        for (x, sx) in [(band.left(), uv.left()), (band.right(), uv.right())] {
            mesh.vertices.push(egui::epaint::Vertex { pos: pos2(x, py), uv: pos2(sx, sy), color });
        }
    }
    for row in 0..stops.len() as u32 - 1 {
        let i = 2 * row;
        mesh.add_triangle(i, i + 1, i + 2);
        mesh.add_triangle(i + 1, i + 3, i + 2);
    }
    p.with_clip_rect(clipped).add(egui::Shape::mesh(mesh));
}

// The exact default Hero is the only verified pairing here. A custom Hero,
// a fallback header, or a catalog/locale candidate chain does not attest
// which publisher/project image drew. Never guess a blur for those sources.
fn detail_is_default_hero(app: AppId, uri: &str) -> bool {
    app != 0 && uri.strip_prefix("https://cdn.akamai.steamstatic.com/steam/apps/")
        .or_else(|| uri.strip_prefix("https://shared.akamai.steamstatic.com/store_item_assets/steam/apps/"))
        .is_some_and(|path| path == format!("{app}/library_hero.jpg"))
}

/// Check the bounded PNG chunk framing before handing bytes to the decoder.
/// A reflection is one image, not an animated APNG or a partial payload. The
/// decoder still performs its normal image validation; this gate only restricts
/// the admitted media contract.
fn detail_blur_static_png(bytes: &[u8]) -> Option<()> {
    if !bytes.starts_with(b"\x89PNG\r\n\x1a\n") { return None; }
    let mut offset = 8usize;
    loop {
        let header = bytes.get(offset..offset.checked_add(8)?)?;
        let length = u32::from_be_bytes(header[..4].try_into().ok()?) as usize;
        let end = offset.checked_add(12)?.checked_add(length)?;
        if end > bytes.len() { return None; }
        let kind = &header[4..];
        if offset == 8 {
            if kind != b"IHDR" || length != 13 { return None; }
            let dim = bytes.get(offset+8..offset+16)?;
            let w = u32::from_be_bytes(dim[..4].try_into().ok()?);
            let h = u32::from_be_bytes(dim[4..].try_into().ok()?);
            if !detail_blur_dimensions_allowed(w, h) { return None; }
        }
        if kind == b"acTL" || kind == b"fcTL" || kind == b"fdAT" {
            return None;
        }
        if kind == b"IEND" {
            return (length == 0 && end == bytes.len()).then_some(());
        }
        offset = end;
    }
}

fn detail_decode_blur_bytes(bytes: &[u8]) -> Option<egui::ColorImage> {
    if bytes.len() > DETAIL_BLUR_MAX_BYTES { return None; }
    // Steam cache .jpg names are slot metadata, not an encoding guarantee.
    let format = if bytes.starts_with(b"\xff\xd8\xff") {
        image::ImageFormat::Jpeg
    } else {
        detail_blur_static_png(bytes)?;
        image::ImageFormat::Png
    };
    let reader = || {
        let mut reader = image::ImageReader::with_format(std::io::Cursor::new(bytes), format);
        let mut limits = image::Limits::default();
        limits.max_image_width = Some(DETAIL_BLUR_MAX_WIDTH);
        limits.max_image_height = Some(DETAIL_BLUR_MAX_HEIGHT);
        limits.max_alloc = Some(16 * 1024 * 1024);
        reader.limits(limits);
        reader
    };
    // Reject wrong orientation or excessive dimensions before full raster
    // allocation; preserve the same bounded decoder on the actual decode.
    let (w, h) = reader().into_dimensions().ok()?;
    if !detail_blur_dimensions_allowed(w, h) { return None; }
    let image = reader().decode().ok()?.into_rgba8();
    if image.dimensions() != (w,h) { return None; }
    Some(egui::ColorImage::from_rgba_unmultiplied(
        [w as usize, h as usize], image.as_raw(),
    ))
}

fn detail_real_blur_image(root: &Path, app: AppId) -> Option<egui::ColorImage> {
    use std::io::Read;
    if app == 0 || !root.is_absolute() { return None; }
    let plain_dir = |path: &Path| path.symlink_metadata().is_ok_and(|meta| {
        meta.is_dir() && !local::is_symlink_or_reparse(&meta)
    });
    let appcache = root.join("appcache");
    let cache = appcache.join("librarycache");
    if !plain_dir(&appcache) || !plain_dir(&cache) { return None; }
    let app_dir = cache.join(app.to_string());
    let regular_bounded = |meta: &std::fs::Metadata| {
        meta.is_file() && !local::is_symlink_or_reparse(meta)
            && meta.len() <= DETAIL_BLUR_MAX_BYTES as u64
    };
    let decode = |path: &Path| {
        if !regular_bounded(&path.symlink_metadata().ok()?) { return None; }
        let file = std::fs::File::open(path).ok()?;
        // Recheck the opened handle. A changed file cannot bypass the cap.
        let opened = file.metadata().ok()?;
        if !regular_bounded(&opened) { return None; }
        let mut bytes = Vec::with_capacity(opened.len() as usize);
        file.take(DETAIL_BLUR_MAX_BYTES as u64 + 1).read_to_end(&mut bytes).ok()?;
        detail_decode_blur_bytes(&bytes)
    };
    plain_dir(&app_dir)
        .then(|| {
            decode(&app_dir.join("library_hero_blur.jpg")).or_else(|| {
                // Modern Steam librarycache stores hashed asset subfolders:
                // appcache/librarycache/<appid>/<40-hex>/library_hero_blur.jpg.
                let entries = std::fs::read_dir(&app_dir).ok()?;
                for entry in entries.take(16).flatten() {
                    let name = entry.file_name();
                    let Some(s) = name.to_str() else { continue; };
                    if s.len() != 40 || !s.bytes().all(|b| b.is_ascii_hexdigit()) {
                        continue;
                    }
                    let sub = entry.path();
                    if plain_dir(&sub)
                        && let Some(img) = decode(&sub.join("library_hero_blur.jpg"))
                    {
                        return Some(img);
                    }
                }
                None
            })
        })
        .flatten()
        .or_else(|| decode(&cache.join(format!("{app}_library_hero_blur.jpg"))))
}

fn detail_real_blur_texture(
    ctx: &egui::Context, root: &Path, runtime: &tokio::runtime::Handle, app: AppId, hero: &str,
) -> Option<egui::load::SizedTexture> {
    if !root.is_absolute() || !detail_is_default_hero(app, hero) { return None; }
    // One checked/pending asset and one bounded worker; never retain a page
    // of textures or display a previous game's result after a page switch.
    type Lookup = (Id, Instant, Option<egui::TextureHandle>);
    let slot = Id::new("sp-detail-native-hero-blur");
    let key = Id::new((root, app, hero));
    if let Some((_, _, texture)) = ctx.data(|d| d.get_temp::<Lookup>(slot))
        .filter(|(saved, started, _)| *saved == key && started.elapsed() < Duration::from_secs(180))
    {
        return texture.as_ref().map(egui::load::SizedTexture::from_handle);
    }
    let worker = ctx.data_mut(|d| {
        d.get_temp_mut_or_insert_with(Id::new("sp-detail-native-hero-blur-worker"), || {
            std::sync::Arc::new(tokio::sync::Semaphore::new(1))
        }).clone()
    });
    let Ok(permit) = worker.try_acquire_owned() else { return None; };
    let started = Instant::now();
    ctx.data_mut(|d| d.insert_temp::<Lookup>(slot, (key, started, None)));
    let root = root.to_owned();
    let ctx = ctx.clone();
    runtime.spawn_blocking(move || {
        let texture = detail_real_blur_image(&root, app).map(|image| {
            ctx.load_texture(format!("detail-hero-blur-{app}"), image, egui::TextureOptions::LINEAR)
        });
        ctx.data_mut(|d| {
            if d.get_temp::<Lookup>(slot).is_some_and(|(saved, at, _)| saved == key && at == started) {
                d.insert_temp::<Lookup>(slot, (key, Instant::now(), texture));
            }
        });
        drop(permit);
        ctx.request_repaint();
    });
    None
}

fn detail_gear_art_uri(url: &str, size: egui::Vec2, pixels_per_point: f32) -> Option<String> {
    if !size.x.is_finite() || !size.y.is_finite() || size.x <= 0.0 || size.y <= 0.0
        || !pixels_per_point.is_finite() || pixels_per_point <= 0.0 {
        return None;
    }
    let px = size * pixels_per_point;
    let px = (px * (512.0 / px.x.max(px.y)).min(0.3)).max(vec2(16.0, 16.0));
    let mut uri = w::sized_url(url, px, false);
    if uri == url { return None; } // Local/animated or unsupported formats retain regular art.
    uri.push_str(w::BLUR_SUFFIX);
    Some(uri)
}

fn detail_gear_art_shape(
    art: egui::load::SizedTexture, rect: Rect, contain: Option<Align2>,
) -> Option<egui::Shape> {
    let cover_uv = detail_hero_cover_uv(art, rect)?;
    let (rect, uv) = if let Some(align) = contain {
        let fit = rect.size() / art.size;
        let full_uv = Rect::from_min_max(Pos2::ZERO, pos2(1.0, 1.0));
        (align.align_size_within_rect(art.size * fit.x.min(fit.y), rect), full_uv)
    } else {
        (rect, cover_uv)
    };
    Some(egui::Shape::image(art.id, rect, uv, Color32::WHITE))
}

fn detail_soft_art_texture(
    ui: &Ui, rect: Rect, url: &str, is_logo: bool,
) -> Option<egui::load::SizedTexture> {
    let uri = detail_gear_art_uri(url, rect.size(), ui.ctx().pixels_per_point())?;
    // Share one cached backdrop between detail/gear and a separate logo
    // variant; browsing many games must not pin one texture per app.
    let slot = Id::unique(("sp-detail-gear-soft-art", is_logo));
    let old = ui.ctx().data_mut(|data| {
        let previous = data.get_temp::<String>(slot);
        if previous.as_deref() == Some(uri.as_str()) { return None; }
        data.insert_temp(slot, uri.clone());
        previous
    });
    if let Some(old) = old {
        ui.ctx().forget_image(&old);
    }
    match ui.ctx().try_load_texture(&uri, egui::TextureOptions::LINEAR, egui::load::SizeHint::default()) {
        Ok(egui::load::TexturePoll::Ready { texture }) => Some(texture),
        _ => None,
    }
}

fn paint_detail_art(ui: &Ui, rect: Rect, art: egui::load::SizedTexture, contain: Option<Align2>) -> bool {
    let Some(shape) = detail_gear_art_shape(art, rect, contain) else { return false; };
    ui.painter().with_clip_rect(rect.intersect(ui.clip_rect())).add(shape);
    true
}

/// Anchor the measured galley, not a one-line font estimate: a wrapped
/// title must remain in the same bottom-left safe area as transparent artwork.
fn show_detail_title_fallback(has_cover: bool, name: &str) -> bool {
    !has_cover && !name.trim().is_empty()
}

fn paint_hero_title(p: &Painter, safe: Rect, title: &str, s: f32) -> Rect {
    let size = (SpTypography::PAGE_TITLE * 1.85 * s).clamp(24.0 * s, 44.0 * s);
    let ink = SpPalette::HIGH_EMPHASIS;
    if !safe.is_positive() { return Rect::from_min_size(safe.min, egui::Vec2::ZERO); }
    let shape_title = |size: f32, rows: usize| {
        let mut job = egui::text::LayoutJob::simple(title.to_owned(), w::font_bold(size), ink, safe.width());
        job.wrap.max_rows = rows;
        job.wrap.break_anywhere = true;
        job.wrap.overflow_character = Some('…');
        p.layout_job(job)
    };
    let mut galley = shape_title(size, 2);
    // A short hero can have width for only part of a second line. Re-shape
    // rather than clipping off the first line of the name above its safe area.
    if galley.size().y > safe.height() {
        galley = shape_title(size, 1);
        if galley.size().y > safe.height() {
            let fitted = (size * safe.height() / galley.size().y).min(size);
            galley = shape_title(fitted.max(1.0), 1);
        }
    }
    let bounds = Align2::LEFT_BOTTOM.anchor_size(safe.left_bottom(), galley.size());
    p.with_clip_rect(safe.intersect(p.clip_rect())).galley(bounds.min, galley, ink);
    bounds.intersect(safe)
}

/// The localization is for display only; never match the localized Cloud
/// text or infer synchronization success from the presence of an install.
pub(crate) fn detail_cloud_needs_attention(syncing: bool, conflict: bool, online: bool) -> bool {
    syncing || conflict || !online
}


type DetailCalendarDay = (i64, u32, u32);

// Offsets for the two instants are independent: a player may have last played
// under a different DST rule. Keep the offsets in the cache identity even if
// the day labels happen to remain identical after a timezone change.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
struct DetailDateContext {
    today: Option<(DetailCalendarDay, i64)>,
    played: Option<(DetailCalendarDay, i64)>,
    absolute: Option<DetailCalendarDay>,
}

impl DetailDateContext {
    fn from_times(played: Option<u64>, native: bool, now: Option<u64>,
        local: impl Fn(u64) -> Option<u64>) -> Self {
        let Some(now) = now.filter(|_| native) else { return Self::default(); };
        let context = |t: u64| {
            let shifted = local(t)?;
            let offset = i64::try_from(i128::from(shifted) - i128::from(t)).ok()?;
            Some((ui::calendar_date(shifted), offset))
        };
        let today = context(now);
        // Validate chronological order before applying a timezone/DST offset.
        // Keep the local day cache stamp even with missing/ineligible history.
        let Some(played) = played.filter(|&t| t > 0 && t <= now) else {
            return Self { today, ..Self::default() };
        };
        Self { today, played: context(played), absolute: Some(ui::calendar_date(played)) }
    }

    /// Local "Today" and current-year compact dates require two successful
    /// local conversions. Otherwise show an absolute date (never a false
    /// relative label based on UTC), while invalid/missing history remains
    /// owned by the existing model fallback.
    fn last_played_date(self) -> Option<String> {
        let absolute = self.absolute?;
        if let (Some((date,_)), Some((today,_))) = (self.played, self.today) {
            if date == today {
                return Some(i18n::steam_loc_or("#Time_Today", t!("Today")));
            }
            return Some(super::library::format_recent_calendar_date(date.0, date.1, date.2, date.0 != today.0));
        }
        // If only the current-time conversion failed, still retain the
        // successfully converted event date; year is no longer relative.
        let date = self.played.map(|(day,_)| day).unwrap_or(absolute);
        Some(super::library::format_recent_calendar_date(date.0, date.1, date.2, true))
    }
}

fn detail_last_played_label(native: bool) -> String {
    if native {
        i18n::steam_loc_or("#AppDetails_SectionTitle_LastPlayed", t!("Last played"))
    } else {
        t!("Last played").to_owned()
    }
}

#[cfg(test)]
fn detail_metadata_entries(
    model: &GameDetailModel, native_rail: bool, now_unix: Option<u64>,
) -> Vec<FactPaint> {
    let date = DetailDateContext::from_times(model.last_played_unix, native_rail, now_unix,
        local_activity_time_checked);
    detail_metadata_entries_with_date(model, native_rail, date)
}

fn detail_metadata_entries_with_date(
    model: &GameDetailModel, native_rail: bool, date: DetailDateContext,
) -> Vec<FactPaint> {
    let mut entries = Vec::with_capacity(4);
    if model.is_soundtrack {
        entries.push(FactPaint::new(
            t!("Soundtracks").to_uppercase(),
            if model.developer_publisher.is_empty() {
                t!("Details").to_string()
            } else {
                model.developer_publisher.clone()
            },
            None,
        ));
    } else {
        // A failed exit does not turn a real Resume button into a status
        // button. The current readback leads the status strip instead.
        if let Some(problem) = &model.exit_problem {
            entries.push(FactPaint::new(t!("Status").to_uppercase(), problem.clone(), None));
        }
        if model.cloud_syncing || (!model.cloud_status.is_empty() && (!native_rail || model.cloud_requires_attention)) {
            let label = if native_rail {
                i18n::steam_loc_or("#AppDetails_SectionTitle_CloudStatus", t!("Steam Cloud"))
            } else {
                t!("Steam Cloud").to_owned()
            };
            entries.push(FactPaint {
                label: label.to_uppercase(),
                // CloudSyncing is AppID-only. The stock Uploading/Downloading
                // tokens imply a direction the live event does not resolve.
                // Keep other official status labels from the model intact.
                value: if model.cloud_syncing && native_rail {
                    i18n::steam_loc_or("#LaunchApp_Action_SynchronizingCloud", t!("Syncing…"))
                } else if model.cloud_syncing {
                    t!("Syncing…").to_owned()
                } else {
                    model.cloud_status.clone()
                },
                progress: None,
                cloud: true,
            });
        }
        if let Some(last) = date.last_played_date().or_else(|| (!model.last_played.is_empty()).then(|| model.last_played.clone())) {
            entries.push(FactPaint::new(detail_last_played_label(native_rail).to_uppercase(), last, None));
        }
        if !model.play_time.is_empty() {
            entries.push(FactPaint::new(
                t!("Play time").to_uppercase(),
                model.play_time.clone(),
                None,
            ));
        }
        if let Some((unlocked, fraction)) = inline_achievement_progress(model.achievements_unlocked, model.achievements_total) {
            entries.push(FactPaint::new(
                t!("Achievements").to_uppercase(),
                format!("{unlocked}/{}", model.achievements_total),
                Some(fraction),
            ));
        }
    }

    entries
}

#[cfg(test)]
fn paint_inline_metadata(
    p: &Painter, stats_rect: Rect, model: &GameDetailModel, style: DetailPaintStyle, now_unix: Option<u64>,
) {
    let facts = detail_metadata_entries(model, style.native_rail, now_unix);
    paint_detail_facts(p, stats_rect, &facts, style, None);
}

fn paint_detail_facts(p: &Painter, stats_rect: Rect, entries: &[FactPaint], style: DetailPaintStyle,
    cloud_motion: Option<Id>) {
    let DetailPaintStyle { scale: s, native_rail, high_contrast, .. } = style;
    if !primitives::rect_is_finite(stats_rect) || stats_rect.width() < 60.0 * s {
        return;
    }
    if !stats_rect.intersect(p.clip_rect()).is_positive() { return; }
    if entries.is_empty() { return; }

    // dsh44 detail.{default,manage-focus}: real history labels are
    // 12px/700 at 70% white; values are 16px/500 white. Use local UI
    // scale, not the capture DPR, and preserve high-contrast/legacy styles.
    let (label_font, value_font, label_ink, value_ink) = match (native_rail, high_contrast) {
        (true, false) => (
            w::font_bold(SpTypography::FIELD_DESC * s),
            w::font_medium(SpTypography::FIELD_LABEL * s),
            Color32::from_rgba_unmultiplied_const(255, 255, 255, 179),
            SpPalette::HIGH_EMPHASIS,
        ),
        (true, true) => (
            w::font_bold(13.5 * s),
            w::font_semibold(17.0 * s),
            SpPalette::GREYNEUTRAL_12,
            SpPalette::HIGH_EMPHASIS,
        ),
        (false, _) => (
            w::font_bold(SpTypography::FIELD_DESC * s),
            w::font_semibold(SpTypography::ACTIVITY_META * s),
            SpPalette::GREYNEUTRAL_11,
            SpPalette::FIELD_LABEL,
        ),
    };
    let col_gap = STATS_GAP_PX * s;
    let label_y = stats_rect.center().y - (if native_rail { 12.0 } else { 9.0 }) * s;
    let value_y = stats_rect.center().y + (if native_rail { 9.0 } else { 10.0 }) * s;
    let clipped = p.with_clip_rect(stats_rect.intersect(p.clip_rect()));
    let mut x = stats_rect.left();
    for (i, FactPaint { label, value, progress, cloud }) in entries.iter().enumerate() {
        let remaining = stats_rect.right() - x;
        if remaining < 56.0 * s {
            break;
        }
        let lw = paint::text_width(p, label, label_font.clone());
        let vw = paint::text_width(p, value, value_font.clone());
        let is_cloud = *cloud;
        // Before painting a long status/date, reserve readable slots for all
        // following facts, including when play time is absent. Never fabricate a
        // positive column when the strip cannot actually fit another one.
        let following = entries.len() - i - 1;
        let hi = inline_metadata_cap(remaining, following, col_gap, s);
        let lo = (64.0 * s).min(hi);
        let desired = if progress.is_some() { vw.ceil() + 72.0 * s + 1.0 } else { vw };
        let badge_w = if is_cloud { 16.0 * s } else { 0.0 };
        let col_w = (lw + badge_w).max(desired).clamp(lo, hi);
        // Bound the glyph ink to its own fact; a fractional wrap width can
        // round up in the galley cache even when the strip's clip is exact.
        let column = Rect::from_min_max(pos2(x, stats_rect.top()), pos2(x + col_w, stats_rect.bottom()));
        let fact_painter = clipped.with_clip_rect(column.intersect(clipped.clip_rect()));
        let meter = progress.and_then(|frac| inline_progress_columns(vw, col_w, s)
            .map(|(value_w, track_w)| (frac, value_w, track_w)));

        let _ = paint::line(
            &fact_painter,
            pos2(x, label_y),
            Align2::LEFT_CENTER,
            label,
            label_font.clone(),
            label_ink,
            col_w,
        );
        if is_cloud && lw + 16.0 * s <= col_w {
            let center = pos2(x + lw + 8.0 * s, label_y);
            let base = if native_rail { SpPalette::AMBER } else { SpPalette::BLUE_8 };
            let visible = Rect::from_center_size(center, vec2(12.0*s, 12.0*s))
                .intersect(fact_painter.clip_rect()).is_positive();
            let elapsed = detail_cloud_pulse_elapsed(p.ctx(), cloud_motion.filter(|_| visible));
            let ink = elapsed.map_or(base, |t| cloud_sync_color(base, t));
            paint_detail_cloud_badge(&fact_painter, center, s, ink);
        }
        let _ = paint::line(
            &fact_painter,
            pos2(x, value_y),
            Align2::LEFT_CENTER,
            value,
            value_font.clone(),
            value_ink,
            meter.map_or(col_w, |(_, value_w, _)| value_w),
        );
        if let Some((frac, _, track_w)) = meter {
            let h = (4.5 * s).min(stats_rect.height() * 0.25);
            let track = Rect::from_min_size(pos2(x + col_w - track_w, value_y - h * 0.5), vec2(track_w, h));
            let round = primitives::corner_radius(h * 0.5);
            clipped.rect_filled(track, round, SpPalette::GREYNEUTRAL_8);
            if frac > 0.0 {
                let fill = Rect::from_min_size(track.min, vec2(achievement_fill_width(track.width(), frac, 0.0), h));
                let color = if frac >= 1.0 { SpPalette::PLAY_GREEN } else { SpPalette::BLUE_8 };
                clipped.rect_filled(fill, primitives::corner_radius(h.min(fill.width()) * 0.5), color);
            }
        }
        x += col_w + col_gap;
    }
}

#[derive(Clone, Copy)]
struct DetailCloudPulse {
    owner: Id,
    frame: u64,
    began_at: f64,
}

fn detail_cloud_pulse_elapsed(ctx: &egui::Context, owner: Option<Id>) -> Option<f64> {
    let key = Id::unique("w120-detail-cloud-pulse");
    let now = ctx.input(|i| i.time);
    let Some(owner) = owner.filter(|_| now.is_finite()) else {
        ctx.data_mut(|d| d.remove::<DetailCloudPulse>(key));
        return None;
    };
    let frame = ctx.cumulative_frame_nr();
    let began_at = ctx.data(|d| d.get_temp::<DetailCloudPulse>(key))
        .filter(|p| p.owner == owner && now >= p.began_at
            && (p.frame..=p.frame.saturating_add(1)).contains(&frame))
        .map_or(now, |p| p.began_at);
    ctx.data_mut(|d| d.insert_temp(key, DetailCloudPulse { owner, frame, began_at }));
    ctx.request_repaint_after(std::time::Duration::from_millis(32));
    Some(now - began_at)
}

/// MT-19 SyncAnim: each admitted 1.5s cycle reaches #3d4450 at 750 ms.
/// Only a visible, actively syncing icon requests another bounded wake.
fn cloud_sync_color(base: Color32, now: f64) -> Color32 {
    let amount = if now.is_finite() {
        ((1.0 - (now.rem_euclid(1.5) / 1.5 * std::f64::consts::TAU).cos()) * 0.5) as f32
    } else { 0.0 };
    let target = [0x3d, 0x44, 0x50];
    let channel = |a: u8, b: u8| (a as f32 + (b as f32 - a as f32)*amount).round() as u8;
    Color32::from_rgb(channel(base.r(),target[0]),channel(base.g(),target[1]),channel(base.b(),target[2]))
}

/// Compact vector Steam Cloud sync glyph drawn beside the Steam Cloud metadata header.
fn paint_detail_cloud_badge(p: &Painter, center: Pos2, s: f32, color: Color32) {
    let r = 2.4 * s;
    p.circle_filled(center + vec2(-2.2 * s, 0.8 * s), r, color);
    p.circle_filled(center + vec2(0.2 * s, -0.8 * s), r * 1.25, color);
    p.circle_filled(center + vec2(2.8 * s, 0.8 * s), r * 0.95, color);
    p.rect_filled(
        Rect::from_min_max(
            center + vec2(-2.2 * s, 0.2 * s),
            center + vec2(2.8 * s, 0.8 * s + r),
        ),
        CornerRadius::ZERO,
        color,
    );
}

fn inline_metadata_cap(remaining: f32, following: usize, gap: f32, scale: f32) -> f32 {
    let min_column = 56.0 * scale;
    let fit = ((remaining - min_column).max(0.0) / (min_column + gap)).floor() as usize;
    let reserved = following.min(fit) as f32 * (min_column + gap);
    (remaining - reserved).max(0.0).min(180.0 * scale)
}

/// Unknown / absent achievements are not modeled as a zero-percent bar.
fn inline_achievement_progress(unlocked: usize, total: usize) -> Option<(usize, f32)> {
    if total == 0 {
        return None;
    }
    let (unlocked, _, _, ratio) = completion_stats(unlocked, total);
    Some((unlocked, ratio))
}

/// Keep a visible unfilled end for genuinely incomplete progress even when
/// the true deficit is smaller than a display point. Never change the count.
fn achievement_fill_width(width: f32, fraction: f32, minimum_fill: f32) -> f32 {
    if !fraction.is_finite() || !width.is_finite() || fraction <= 0.0 || width <= 0.0 {
        return 0.0;
    }
    if fraction >= 1.0 {
        return width;
    }
    let max_partial = width - 1.0_f32.min(width * 0.5);
    (width * fraction).max(minimum_fill).min(max_partial)
}

/// Keep the count readable first. If the current column can't fit both,
/// leave the existing count-only presentation instead of clipping the bar.
fn inline_progress_columns(value_width: f32, column_width: f32, s: f32) -> Option<(f32, f32)> {
    if !value_width.is_finite() || !column_width.is_finite() || !s.is_finite()
        || value_width < 0.0 || column_width <= 0.0 || s <= 0.0
    {
        return None;
    }
    let value_w = value_width.ceil() + 1.0;
    let track_w = (column_width - value_w - 8.0 * s).min(64.0 * s);
    (track_w >= 32.0 * s).then_some((value_w, track_w))
}

// ---------- Lower 4 Tab Content Renderers ----------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SoundtrackDetailNotice {
    DownloadInSteam,
    PlaybackUnavailable,
    SelectTrack { pad: bool },
}

impl SoundtrackDetailNotice {
    fn for_model(model: &GameDetailModel, can_choose_track: bool, pad: bool) -> Option<Self> {
        if !model.is_soundtrack {
            return None;
        }
        Some(match &model.primary_cta {
            PrimaryCtaKind::SoundtrackBrowse { downloaded: false } => Self::DownloadInSteam,
            PrimaryCtaKind::SoundtrackBrowse { downloaded: true } if can_choose_track => {
                Self::SelectTrack { pad }
            }
            _ => Self::PlaybackUnavailable,
        })
    }

    fn caption(self) -> &'static str {
        match self {
            Self::DownloadInSteam => t!("Download this soundtrack in Steam."),
            Self::PlaybackUnavailable => t!("Soundtrack playback is unavailable here."),
            Self::SelectTrack { pad: true } => t!("Highlight an available track below and press Select."),
            Self::SelectTrack { pad: false } => t!("Choose an available track below."),
        }
    }
}

fn draw_soundtrack_detail_notice(
    ui: &Ui,
    area: Rect,
    clip: Rect,
    model: &GameDetailModel,
    navigation: DetailNavView,
    s: f32,
) -> Option<f32> {
    let notice = navigation.soundtrack.or_else(|| SoundtrackDetailNotice::for_model(model, false, false))?;
    // This caption is never an action. The scoped track rows in screens::game
    // own both selection and backend readback, including loading and no tracks.
    // In particular, an installed manifest is not a positive playback receipt.
    Some(paint_detail_soundtrack_notice(ui.painter(), area, clip, notice.caption(), s) + 12.0 * s)
}

fn paint_notice_box(p: &Painter, left: f32, top: f32, width: f32, text: &str, s: f32) -> f32 {
    let h = 76.0 * s;
    let rect = Rect::from_min_size(pos2(left, top), vec2(width, h));
    let cr = primitives::corner_radius(SpMetrics::RADIUS_SM * s);
    p.rect_filled(rect, cr, SpPalette::GREYNEUTRAL_6.gamma_multiply(0.55));
    p.rect_stroke(
        rect,
        cr,
        Stroke::new(1.0, SpPalette::GREYNEUTRAL_8.gamma_multiply(0.45)),
        StrokeKind::Inside,
    );
    let _ = paint::line(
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

// The body keeps its natural scroll origin even when the tab strip is pinned.
// Never register a second tab hit target or add the pin distance to content height.
fn gap2_strip_and_clip(flow: Rect, clip: Rect, view: Rect, enabled: bool) -> (Rect, Rect) {
    if !enabled || flow.top() >= view.top() { return (flow, clip); }
    let pinned = flow.translate(vec2(0.0, view.top() - flow.top()));
    let body = Rect::from_min_max(pos2(clip.left(), clip.top().max(pinned.bottom())), clip.max);
    (pinned, body)
}

fn community_columns(area: Rect, scale: f32) -> usize {
    let gap = 10.0 * scale;
    let min_tile = (120.0 * scale).max(paint::MIN_HIT_TARGET_PX);
    [3usize, 2, 1].into_iter().find(|&count|
        (area.width() - (count - 1) as f32 * gap) / count as f32 >= min_tile).unwrap_or(1)
}

fn gap2_community_tile(area: Rect, index: usize, scale: f32) -> Rect {
    let gap = 10.0 * scale;
    let columns = community_columns(area, scale);
    let w = ((area.width() - (columns - 1) as f32 * gap) / columns as f32).max(1.0);
    let h = w * (9.0 / 16.0) + 36.0 * scale;
    Rect::from_min_size(pos2(area.left() + (index % columns) as f32 * (w + gap),
        area.top() + (index / columns) as f32 * (h + gap)), vec2(w, h))
}

struct CommunityTile {
    rect: Rect,
    caption: std::sync::Arc<egui::Galley>,
    footer: f32,
}

fn community_tiles(p: &Painter, area: Rect, labels: &[String], s: f32) -> Vec<CommunityTile> {
    let columns = community_columns(area, s);
    let base = gap2_community_tile(area, 0, s);
    let w = base.width();
    let gap = 10.0 * s;
    let mut y = area.top();
    let mut tiles = Vec::with_capacity(labels.len());
    for row in labels.chunks(columns) {
        let captions: Vec<_> = row.iter().map(|label| detail_wrapped_galley(p, label.as_str(),
            w::font_semibold(16.0 * s), Color32::PLACEHOLDER, w - 20.0 * s)).collect();
        let footer = captions.iter().fold(36.0 * s, |height, caption|
            height.max(caption.size().y + 12.0 * s));
        let h = w * (9.0 / 16.0) + footer;
        for (i, caption) in captions.into_iter().enumerate() {
            tiles.push(CommunityTile { rect: Rect::from_min_size(
                pos2(area.left() + i as f32 * (w + gap), y), vec2(w, h)), caption, footer });
        }
        y += h + gap;
    }
    tiles
}

// The media card registers the same semantic ID as the legacy row. Download
// art only when visible. Missing/network-failed art gets a neutral icon, never
// a borrowed image. Pointer, D-pad and scrolling all share this one rectangle.
#[allow(clippy::too_many_arguments)]
fn gap2_card(bp: &mut BigPicture, ui: &Ui, rect: Rect, clip: Rect, id: Id, title: &str,
    subtitle: Option<&str>, icon: &str, image: Option<&str>, s: f32) -> bool {
    gap2_card_hit(bp, ui, rect, clip, id, title, subtitle, icon, image, s).activated
}

#[allow(clippy::too_many_arguments)]
fn gap2_card_hit(bp: &mut BigPicture, ui: &Ui, rect: Rect, clip: Rect, id: Id, title: &str,
    subtitle: Option<&str>, icon: &str, image: Option<&str>, s: f32) -> super::super::focus::Hit {
    gap2_card_painted(bp, ui, rect, clip, id, title, subtitle, icon, image, s, None)
}

#[allow(clippy::too_many_arguments)]
fn gap2_card_painted(bp: &mut BigPicture, ui: &Ui, rect: Rect, clip: Rect, id: Id, title: &str,
    subtitle: Option<&str>, icon: &str, image: Option<&str>, s: f32,
    caption: Option<(&std::sync::Arc<egui::Galley>, f32)>) -> super::super::focus::Hit {
    use super::super::focus::Place;
    let hit = bp.focus.item(ui, id, rect, clip, Place::Page);
    if hit.focused { bp.focus.hide_ring(); }
    if !rect.intersects(clip) { return hit; }
    let pad = 10.0 * s;
    let footer = caption.map_or(if subtitle.is_some() { 54.0 } else { 36.0 } * s, |(_, height)| height);
    let split = (rect.bottom() - footer).max(rect.top());
    let visual = Rect::from_min_max(rect.min, pos2(rect.right(), split));
    let p = ui.painter().with_clip_rect(clip.intersect(rect));
    let radius = primitives::corner_radius(2.0 * s);
    let (face, ink) = if hit.focused {
        (SpPalette::FOCUS_BG, SpPalette::FOCUS_INK)
    } else { (SpPalette::GREYNEUTRAL_6, SpPalette::HIGH_EMPHASIS) };
    p.rect_filled(rect, radius, face);
    if visual.intersects(clip) {
        p.rect_filled(visual, radius, Color32::from_rgb(27, 33, 40));
        if !image.is_some_and(|url| w::paint_cover(ui, visual, url, radius)) {
            p.text(visual.center(), Align2::CENTER_CENTER, icon, w::font(32.0 * s), SpPalette::GREYNEUTRAL_11);
        }
    }
    // Fit the horizontal intersection only. Scrolling vertically must not
    // pin the caption to the viewport or slide it out of its metadata band.
    let visible = p.clip_rect().intersect(rect);
    let left = (rect.left() + pad).max(visible.left());
    let right = (rect.right() - pad).min(visible.right());
    if let Some((caption, _)) = caption {
        // Community action labels are measured against the full tile.
        // Clipping must never relocate the actual text or shorten its hit.
        p.galley(pos2(rect.left() + pad, split + (footer - caption.size().y) * 0.5),
            caption.clone(), ink);
    } else if right > left {
        paint::line(&p, pos2(left, split + 17.0*s), Align2::LEFT_CENTER,
            title, w::font_semibold(16.0*s), ink, right - left);
        if let Some(text) = subtitle {
            paint::line(&p, pos2(left, split + 38.0*s), Align2::LEFT_CENTER,
                text, w::font(13.0*s), ink, right - left);
        }
    }
    if hit.focused {
        p.rect_stroke(rect, radius, Stroke::new(2.0*s, SpPalette::FOCUS_BG), StrokeKind::Inside);
    }
    hit
}

fn photo_meta_wrap(p: &Painter, width: f32, label: &str, value: &str, s: f32)
    -> Option<(std::sync::Arc<egui::Galley>, std::sync::Arc<egui::Galley>)> {
    // Same ordinary single-line column limits as sp_row_info.
    let inner = (width - 28.0 * s).max(1.0);
    let title_font = w::font(SpTypography::FIELD_LABEL * s);
    let value_font = w::font(SpTypography::ACTIVITY_META * s);
    let value_width = paint::text_width(p, value, value_font.clone());
    let reserved = if value.is_empty() { 0.0 } else { value_width + 12.0 * s };
    if !label.contains('\n') && !value.contains('\n') && value_width <= inner * 0.55
        && paint::text_width(p, label, title_font.clone()) <= (inner - reserved).max(1.0) {
        return None;
    }
    Some((detail_wrapped_galley(p, label, title_font, Color32::PLACEHOLDER, inner),
        detail_wrapped_galley(p, value, value_font, Color32::PLACEHOLDER, inner)))
}

fn draw_photo_meta_row(
    ui: &Ui, row: Rect, clip: Rect, label: &str, value: &str, asset: Option<&str>, s: f32,
) -> f32 {
    let side = if asset.is_some() && row.width() >= 136.0 * s {
        (28.0 * s).min(row.height() - 4.0 * s).max(0.0)
    } else { 0.0 };
    let art_offset = if side > 0.0 { side + 8.0 * s } else { 0.0 };
    let wrapped = photo_meta_wrap(ui.painter(), row.width() - art_offset, label, value, s);
    let h = wrapped.as_ref().map_or(row.height(), |(title, value_g)| row.height().max(
        title.size().y + if value.is_empty() { 0.0 } else { 4.0 * s + value_g.size().y } + 16.0 * s));
    let row = Rect::from_min_size(row.min, vec2(row.width(), h));
    let p = ui.painter().with_clip_rect(clip.intersect(row));
    if side > 0.0 && let Some(url) = asset {
        let art = Rect::from_center_size(pos2(row.left() + 14.0 * s + side * 0.5, row.center().y),
            vec2(side, side));
        if clip.contains_rect(art) {
            // Same actual asset key, only when visible.
            w::paint_cover(ui, art, url, primitives::corner_radius(3.0 * s));
        }
    }
    let text = Rect::from_min_max(pos2(row.left() + art_offset, row.top()), row.max);
    if let Some((title, value_g)) = wrapped {
        let origin = pos2(text.left() + 14.0 * s, row.top() + 8.0 * s);
        let y = origin.y + title.size().y + 4.0 * s;
        p.galley(origin, title, SpPalette::GREYNEUTRAL_12);
        if !value.is_empty() {
            p.galley(pos2(origin.x, y), value_g, SpPalette::HIGH_EMPHASIS);
        }
        p.line_segment([row.left_bottom(), row.right_bottom()],
            Stroke::new(s.max(1.0), SpPalette::FIELD_SEPARATOR));
    } else {
        if side > 0.0 {
            p.line_segment([row.left_bottom(), text.left_bottom()],
                Stroke::new(s.max(1.0), SpPalette::FIELD_SEPARATOR));
        }
        primitives::sp_row_info(&p, text, label, value, s);
    }
    h
}

// dsh44 library.detail.default and scrolled1: the Friends block uses
// a normal-case 18px medium white heading, not the generic 12px small
// uppercase section label. Preserve the existing row/scroll extent.
fn paint_detail_friends_heading(p: &Painter, rect: Rect, title: &str, s: f32, stock: bool) {
    if stock && primitives::rect_is_finite(rect) && rect.is_positive() {
        paint_detail_stock_friends_heading(p, rect, title, s);
    } else {
        primitives::sp_section_header(p, rect, title, s);
    }
}


fn re5_friend_avatar(ui: &Ui, p: &Painter, row: &Re5Friend, art: Rect, clip: Rect, s: f32) {
    if !art.intersects(clip) { return; }
    let p = p.with_clip_rect(clip.intersect(art));
    if let Some(url) = row.avatar.as_deref()
        && let Some(texture) = w::cover_texture_first(ui, art, &[url])
        && let Some(uv) = detail_cover_uv(texture.size, art)
    {
        p.image(texture.id, art, uv, Color32::WHITE);
    } else {
        // The real nickname is still useful when its avatar is unavailable.
        paint::line(&p, art.center(), Align2::CENTER_CENTER, &row.name,
            w::font(11.0*s), SpPalette::GREYNEUTRAL_11, art.width());
    }
}

fn detail_friends_recent_id(app_id: AppId) -> Id {
    Id::unique(("re5-detail-friends-recent", app_id))
}

fn detail_friends_previous_id(app_id: AppId) -> Id {
    Id::unique(("re5-detail-friends-previous", app_id))
}

fn detail_friends_wishlist_id(app_id: AppId) -> Id {
    Id::unique(("re5-detail-friends-wishlist", app_id))
}

fn paint_re5_history_focus_frame(p: &Painter, rect: Rect, clip: Rect, s: f32) {
    let ring = rect.expand(SpMetrics::FOCUS_RING_OFFSET * s);
    if !ring.intersects(clip) {
        return;
    }
    p.rect_stroke(
        ring,
        CornerRadius::ZERO,
        Stroke::new((1.5 * s).clamp(1.5, 3.0), SpPalette::FOCUS_BG.gamma_multiply(0.60)),
        StrokeKind::Middle,
    );
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
enum FriendOverflowGroup { Previous, Wishlist }

impl FriendOverflowGroup {
    fn origin(self, app: AppId) -> Id {
        match self {
            Self::Previous => detail_friends_previous_id(app),
            Self::Wishlist => detail_friends_wishlist_id(app),
        }
    }
    fn label(self) -> String {
        let (token, fallback) = match self {
            Self::Previous => ("#AppDetails_FriendsPlayed_Short", "Played previously"),
            Self::Wishlist => ("#AppDetails_FriendsWishlisted_Short", "On their wishlist"),
        };
        i18n::steam_loc_or(token, fallback).into()
    }
    fn rows(self, social: &Re5Social) -> &[Re5Friend] {
        match self {
            Self::Previous => &social.previous,
            Self::Wishlist => &social.wishlist,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
struct FriendOverflowScope {
    nav: DetailNavScope,
    tab_binding: Id,
}

fn friend_overflow_scope(navigation: DetailNavView, app: AppId) -> Option<FriendOverflowScope> {
    let nav = navigation.scope?;
    let tab_binding = navigation.tab_scope?;
    (navigation.interactive && nav.owner != 0 && nav.epoch != 0
        && nav.app == app && app != 0 && nav.tab == DetailTab::Activity)
        .then_some(FriendOverflowScope { nav, tab_binding })
}

fn friend_overflow_members(rows: &[Re5Friend]) -> Option<Vec<SteamId>> {
    let mut seen = std::collections::HashSet::new();
    (!rows.is_empty() && rows.iter().all(|row| row.steam_id != 0 && seen.insert(row.steam_id)))
        .then(|| rows.iter().map(|row| row.steam_id).collect())
}

fn friend_overflow_member_id(scope: FriendOverflowScope, group: FriendOverflowGroup, member: SteamId) -> Id {
    private_ui_id(("detail-friend-overflow-member", scope, group, member))
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct FriendOverflowOpen {
    group: FriendOverflowGroup,
    members: Vec<SteamId>,
}

impl FriendOverflowOpen {
    fn owns_focus(&self, scope: FriendOverflowScope, focus: Option<Id>) -> bool {
        focus.is_some_and(|id| id == self.group.origin(scope.nav.app)
            || self.members.iter().any(|&member| id == friend_overflow_member_id(scope, self.group, member)))
    }
}

#[derive(Clone, Default)]
struct FriendOverflowState {
    scope: Option<FriendOverflowScope>,
    open: Option<FriendOverflowOpen>,
    frame: Option<u64>,
    painted: Option<(u64, Rect)>,
    restore: Option<FriendOverflowGroup>,
    consumed: Option<(FriendOverflowScope, u64)>,
    keyboard_back_held: bool,
}

impl FriendOverflowState {
    fn observe(&mut self, scope: Option<FriendOverflowScope>, frame: u64,
        social: &Re5Social, focus: Option<Id>) {
        if scope.is_none() || self.scope != scope
            || self.frame.is_none_or(|old| frame != old && old.checked_add(1) != Some(frame))
        {
            *self = Self::default();
        }
        self.scope = scope;
        self.frame = Some(frame);
        self.consumed = self.consumed.filter(|(_, consumed)| *consumed == frame);
        if let Some(open) = self.open.as_ref()
            && friend_overflow_members(open.group.rows(social)).as_ref() != Some(&open.members)
        {
            // A changed projection is not the same disclosure, even if the
            // displayed names or row count coincide with the previous roster.
            self.restore = scope.filter(|scope| open.owns_focus(*scope, focus)).map(|_| open.group);
            self.open = None;
            self.painted = None;
        }
    }

    fn toggle(&mut self, group: FriendOverflowGroup, members: Vec<SteamId>) -> Option<SteamId> {
        self.painted = None;
        if self.open.as_ref().is_some_and(|open| open.group == group) {
            self.open = None;
            self.restore = Some(group);
            None
        } else {
            let first = members.first().copied()?;
            self.open = Some(FriendOverflowOpen { group, members });
            self.restore = None;
            Some(first)
        }
    }

    fn consume_back(&mut self, scope: FriendOverflowScope, frame: u64, viewport: Rect,
        focus: Option<Id>, members: Option<&[SteamId]>) -> Option<FriendOverflowBack> {
        if self.scope != Some(scope) { return None; }
        if self.consumed == Some((scope, frame)) { return Some(FriendOverflowBack::Duplicate); }
        let open = self.open.as_ref()?;
        if !self.painted.is_some_and(|(paint, view)| paint.checked_add(1) == Some(frame) && view == viewport)
            || members != Some(open.members.as_slice()) || !open.owns_focus(scope, focus)
        {
            return None;
        }
        let group = open.group;
        self.open = None;
        self.painted = None;
        self.restore = Some(group);
        self.frame = Some(frame);
        self.consumed = Some((scope, frame));
        Some(FriendOverflowBack::Collapsed(group.origin(scope.nav.app)))
    }
}

fn friend_overflow_slot(ctx: &egui::Context) -> Id {
    Id::unique(("detail-friend-overflow", ctx.viewport_id()))
}

fn revoke_friend_overflow(ctx: &egui::Context) {
    let key = friend_overflow_slot(ctx);
    ctx.data_mut(|data| data.remove_temp::<FriendOverflowState>(key));
}

pub(in crate::bigpicture) enum FriendOverflowBack { Collapsed(Id), Duplicate }

/// Only the launcher pre-paint Back owner calls this, after its existing
/// higher-priority input gates. No profile/chat route or network operation.
pub(in crate::bigpicture) fn consume_friend_overflow_back(
    bp: &mut BigPicture, ctx: &egui::Context, app: &SteamApp, from_keys: bool, scale: f32,
) -> Option<FriendOverflowBack> {
    if let Some(back) = status_thread::consume_back(bp, ctx, app, from_keys, scale) {
        return Some(back);
    }
    let Page::Game(id) = bp.page() else { return None; };
    let state = &app.state;
    let owner = crate::offline_ui::session_owner(state)?;
    if app.demo || app.exiting || !state.online() || state.launch_epoch == 0
        || !bp.is_steam_skin() || bp.in_game() || id == 0 || bp.steam_detail_tab != DetailTab::Activity
    {
        return None;
    }
    let scope = FriendOverflowScope {
        nav: DetailNavScope { owner, epoch: state.launch_epoch, app: id,
            visit: bp.page_focus_epoch, arrived: bp.page_since.to_bits(),
            tab: DetailTab::Activity, language: detail_language() },
        tab_binding: detail_tab_view_key(bp, app, id, DetailTab::Activity),
    };
    let key = friend_overflow_slot(ctx);
    let mut overflow = ctx.data(|data| data.get_temp::<FriendOverflowState>(key))?;
    let frame = ctx.cumulative_frame_nr();
    if overflow.scope != Some(scope)
        || overflow.frame.is_none_or(|old| old != frame && old.checked_add(1) != Some(frame))
    {
        return None;
    }
    if from_keys {
        let fresh = ctx.input(|i| i.raw.events.iter().any(|event| matches!(event,
            egui::Event::Key { key: egui::Key::Escape, pressed: true, repeat: false, modifiers, .. }
                if modifiers.matches_logically(egui::Modifiers::NONE))));
        if !fresh {
            return overflow.keyboard_back_held.then_some(FriendOverflowBack::Duplicate);
        }
    }
    let members = overflow.open.as_ref().and_then(|open|
        friend_overflow_members(open.group.rows(&re5_social(state, id))));
    let back = overflow.consume_back(scope, frame, ctx.content_rect(),
        bp.focus.current, members.as_deref())?;
    overflow.keyboard_back_held |= from_keys;
    ctx.data_mut(|data| data.insert_temp(key, overflow));
    Some(back)
}

/// Per-frame retirement on leaving the real Detail surface, and suppression
/// of unrelated appended content while a reader owns the body.
pub(in crate::bigpicture) fn retire_status_reader_elsewhere(bp: &mut BigPicture, ui: &Ui, f: &mut Frame) -> Option<f32> {
    status_thread::retire_elsewhere(bp, ui, f)
}

pub(in crate::bigpicture) fn status_reader_editor_open(ctx: &egui::Context) -> bool {
    status_thread::editor_open(ctx)
}

pub(in crate::bigpicture) fn capture_status_reader_editor(
    bp: &mut BigPicture, ctx: &egui::Context, app: &crate::app::SteamApp,
    presses: &mut Vec<(crate::bigpicture::input::Press, bool)>, allowed: bool,
) {
    status_thread::capture_editor(bp, ctx, app, presses, allowed);
}

pub(in crate::bigpicture) fn status_reader_open(bp: &BigPicture, ctx: &egui::Context) -> bool {
    status_thread::owns_page(bp, ctx)
}

fn friend_band_shown(count: usize, width: f32, s: f32) -> usize {
    let cap = (((width - 20.0 * s) / (40.0 * s)).floor() as usize).max(1);
    if count > cap { cap.saturating_sub(1) } else { count }
}

// Preserve existing anonymous geometry tests; only the observed real route
// can grant a disclosure scope.
#[cfg(test)]
#[allow(clippy::too_many_arguments)]
fn re5_history_groups(bp: &mut BigPicture, ui: &Ui, area: Rect, clip: Rect, app_id: AppId,
    social: &Re5Social, show_title: bool, s: f32) -> f32 {
    re5_history_groups_observed(bp, ui, area, clip, app_id, social, show_title, s, DetailNavView::default())
}

#[allow(clippy::too_many_arguments)]
fn re5_history_groups_observed(bp: &mut BigPicture, ui: &Ui, area: Rect, clip: Rect, app_id: AppId,
    social: &Re5Social, show_title: bool, s: f32, navigation: DetailNavView) -> f32 {
    let scope = friend_overflow_scope(navigation, app_id);
    let key = friend_overflow_slot(ui.ctx());
    let frame = ui.ctx().cumulative_frame_nr();
    let mut overflow = ui.ctx().data(|data| data.get_temp::<FriendOverflowState>(key)).unwrap_or_default();
    overflow.observe(scope, frame, social, bp.focus.current);
    overflow.keyboard_back_held &= ui.input(|i| i.key_down(egui::Key::Escape));
    // A discarded paint cannot authorize a following Back. Its final active
    // repaint can register the same current read-only list without replaying A.
    overflow.painted = None;
    if social.recent.is_empty() && social.previous.is_empty() && social.wishlist.is_empty() {
        revoke_friend_overflow(ui.ctx());
        return 0.0;
    }
    let p = ui.painter().with_clip_rect(clip.intersect(ui.painter().clip_rect()));
    let left = area.left();
    let width = area.width();
    let mut y = area.top();
    let bg = Color32::from_rgba_unmultiplied(61,68,80,89);
    let focus_lift = Color32::from_rgba_unmultiplied(172,178,201,64);
    let meta = Color32::from_rgb(139,146,154);
    if show_title {
        paint_detail_stock_friends_heading(&p, Rect::from_min_size(pos2(left,y),vec2(width,22.0*s)), t!("Friends"), s);
        y += 32.0*s;
    }
    if !social.recent.is_empty() {
        let count=social.recent.len().to_string();
        let title = i18n::steam_loc_args("#AppDetails_FriendsPlayedRecently","%1$s friend has played recently",&[&count]);
        paint::line(&p, pos2(left,y+11.0*s), Align2::LEFT_CENTER, &title, w::font(14.0*s), meta, width);
        y += 22.0*s;
        let cards = super::detail_body_paint::detail_friend_card_rects(
            Rect::from_min_size(pos2(left,y),vec2(width,1.0)), social.recent.len(), s);
        if let Some(last) = cards.last() {
            let panel = Rect::from_min_max(pos2(left,y),pos2(area.right(),last.bottom()+10.0*s));
            let hit = bp.focus.item(ui, detail_friends_recent_id(app_id), panel, clip, super::super::focus::Place::Page);
            if hit.focused {
                bp.focus.hide_ring();
            }
            if panel.intersects(clip) {
                let fill = if hit.focused { w::mix(bg, focus_lift, (hit.glow * 0.25).clamp(0.0, 0.25)) } else { bg };
                p.rect_filled(panel, 0, fill);
            }
            for (card, friend) in cards.iter().zip(&social.recent) {
                if !card.intersects(clip) { continue; }
                let side = (36.0*s).min(card.width().max(0.0));
                let art = Rect::from_center_size(pos2(card.left()+side*0.5,card.center().y),vec2(side,side));
                re5_friend_avatar(ui,&p,friend,art,clip,s);
                let x = art.right()+8.0*s;
                let remaining = (card.right()-x).max(0.0);
                let pp = p.with_clip_rect(clip.intersect(*card));
                paint::line(&pp,pos2(x,card.center().y-8.0*s),Align2::LEFT_CENTER,&friend.name,
                    w::font_medium(15.0*s),SpPalette::HIGH_EMPHASIS,remaining);
                let time = recent_playtime_minutes(friend.recent_minutes);
                paint::line(&pp,pos2(x,card.center().y+10.0*s),Align2::LEFT_CENTER,&time,
                    w::font(12.0*s),meta,remaining);
            }
            if hit.focused {
                paint_re5_history_focus_frame(&p, panel, clip, s);
            }
            y = panel.bottom()+18.0*s;
        }
    }
    let both = !social.previous.is_empty() && !social.wishlist.is_empty();
    let two_col_w = (width - 24.0*s).max(0.0)*0.5;
    // Never expand a tiny hit into its neighboring group. Stack the two
    // strips only when their real horizontal slots cannot hold a native hit.
    let stacked = both && two_col_w < (52.0*s).max(paint::MIN_HIT_TARGET_PX);
    let col_w = if both && !stacked { two_col_w } else { width };
    let heading_h = [FriendOverflowGroup::Previous, FriendOverflowGroup::Wishlist].into_iter()
        .filter(|group| !group.rows(social).is_empty())
        .map(|group| detail_wrapped_galley(&p, group.label(), w::font(14.0*s), meta, col_w))
        .fold(22.0*s, |height, galley| height.max(galley.size().y + 4.0*s));
    let strip_h = heading_h + 52.0*s + 18.0*s;
    let mut columns = 0;
    for group in [FriendOverflowGroup::Previous, FriendOverflowGroup::Wishlist] {
        let id = group.origin(app_id);
        let rows = group.rows(social);
        if rows.is_empty() { continue; }
        let x = left + if columns == 0 || stacked {0.0} else {col_w+24.0*s};
        let strip_y = y + if stacked { columns as f32 * strip_h } else { 0.0 };
        columns += 1;
        let label = group.label();
        let galley = detail_wrapped_galley(&p, &label, w::font(14.0*s), meta, col_w);
        if galley.rows.len() > 1 {
            p.galley(pos2(x, strip_y + (heading_h - galley.size().y)*0.5), galley, meta);
        } else {
            paint::line(&p,pos2(x,strip_y+11.0*s),Align2::LEFT_CENTER,&label,w::font(14.0*s),meta,col_w);
        }
        let band = Rect::from_min_size(pos2(x,strip_y+heading_h),vec2(col_w,52.0*s));
        if overflow.restore == Some(group) && scope.is_some() {
            bp.focus.take_press();
            bp.focus.redirect_direction(id);
            overflow.restore = None;
        }
        let members = friend_overflow_members(rows);
        let binding = scope.zip(members.as_ref()).map(|(scope, ids)|
            private_ui_id(("detail-friend-overflow-strip", scope, group, ids)));
        let clean_projection = ui.input(|i| {
            let projection = super::super::input::primary_projection(&i.raw.events, i.pointer.primary_down());
            projection.retired.is_none() && !(projection.down_edge && projection.up_edge)
                && i.raw.focused && i.viewport().focused != Some(false)
                && i.viewport().minimized != Some(true)
                && !i.raw.events.iter().any(|event| matches!(event, egui::Event::WindowFocused(false)))
        });
        let visible = binding.is_some() && clean_projection && detail_action_slot_can_host_hit(band)
            && detail_news_visible_hit(band, clip.intersect(ui.clip_rect()));
        let controller = detail_secondary_controller(bp, id);
        let hit = bp.focus.item(ui, id, band, if visible { clip } else { Rect::NOTHING },
            super::super::focus::Place::Page);
        let activated = observe_detail_gesture(ui, ("detail-friend-overflow-strip", id),
            binding, band, clip, &hit, visible, controller);
        if activated && let Some((scope, members)) = scope.zip(members) {
            bp.focus.take_press();
            if let Some(first) = overflow.toggle(group, members) {
                bp.focus.redirect_direction(friend_overflow_member_id(scope, group, first));
            }
            ui.ctx().request_repaint();
        }
        if hit.focused {
            bp.focus.hide_ring();
        }
        if band.intersects(clip) {
            let pp = p.with_clip_rect(clip.intersect(band));
            let fill = if hit.focused { w::mix(bg, focus_lift, (hit.glow * 0.25).clamp(0.0, 0.25)) } else { bg };
            pp.rect_filled(band,0,fill);
            let shown = friend_band_shown(rows.len(), col_w, s);
            for (i,friend) in rows.iter().take(shown).enumerate() {
                let art = Rect::from_min_size(pos2(x+(10.0+40.0*i as f32)*s,band.top()+10.0*s),vec2(32.0*s,32.0*s));
                re5_friend_avatar(ui,&pp,friend,art,clip,s);
            }
            if shown<rows.len() {
                let tail = Rect::from_min_size(pos2(x+(10.0+40.0*shown as f32)*s,band.top()+10.0*s),vec2(32.0*s,32.0*s));
                paint::line(&pp,tail.center(),Align2::CENTER_CENTER,&format!("+{}",rows.len()-shown),
                    w::font(14.0*s),meta,tail.width());
            }
        }
        if hit.focused {
            paint_re5_history_focus_frame(&p, band, clip, s);
        }
    }
    if columns>0 { y += strip_h * if stacked { columns as f32 } else { 1.0 }; }
    if let Some((scope, open)) = scope.zip(overflow.open.as_ref()) {
        // Read-only full list on the parent detail's existing page scroller.
        // Every row has a semantic focus stop; no A/touch action can open a
        // friend profile, chat, or external link. Load avatar paint only for
        // visible rows, never hidden/foreign names in the collapsed bands.
        let rows = open.group.rows(social);
        paint::line(&p, pos2(left, y + 11.0*s), Align2::LEFT_CENTER,
            &open.group.label(), w::font(14.0*s), meta, width);
        y += 24.0*s;
        let base_h = (64.0 * s).max(paint::MIN_HIT_TARGET_PX);
        let pad = (10.0*s).min(width.max(0.0)*0.1);
        let side = (40.0*s).min((width - 3.0*pad).max(0.0)*0.35);
        let lane = (width - 3.0*pad - side).max(1.0);
        for friend in rows {
            let id = friend_overflow_member_id(scope, open.group, friend.steam_id);
            // Full nickname wraps in the same row geometry used by page
            // focus/scroll. Only explicit open lists measure member text;
            // egui reuses cached galleys without owning another profile store.
            let galley = detail_wrapped_galley(&p, &friend.name, w::font(15.0*s),
                SpPalette::HIGH_EMPHASIS, lane);
            let row_h = base_h.max(galley.size().y + 2.0*pad);
            let rect = Rect::from_min_size(pos2(left, y), vec2(width, row_h));
            if bp.focus.current == Some(id) { bp.focus.take_press(); }
            let hit = bp.focus.item(ui, id, rect, Rect::NOTHING, super::super::focus::Place::Page);
            if hit.focused { bp.focus.hide_ring(); }
            if rect.intersects(clip) {
                let pp = p.with_clip_rect(clip.intersect(rect));
                pp.rect_filled(rect, 0, if hit.focused { w::mix(bg, focus_lift, 0.25) } else { bg });
                let art = Rect::from_center_size(pos2(rect.left() + pad + side*0.5, rect.center().y),
                    vec2(side, side));
                if art.is_positive() { re5_friend_avatar(ui, &pp, friend, art, clip, s); }
                if width > 0.0 {
                    pp.galley(pos2(art.right() + pad, rect.center().y - galley.size().y * 0.5),
                        galley, SpPalette::HIGH_EMPHASIS);
                }
                if hit.focused { paint_re5_history_focus_frame(&p, rect, clip, s); }
            }
            y += row_h;
        }
        y += 18.0*s;
        if width > 0.0 && !ui.ctx().will_discard() && ui.is_enabled() && ui.is_visible()
            && super::super::handoff::focused(ui.ctx())
        {
            overflow.painted = Some((frame, ui.ctx().content_rect()));
        }
    }
    // Never restore a missing group's stale focus on a later unrelated pass.
    overflow.restore = None;
    if scope.is_some() {
        ui.ctx().data_mut(|data| data.insert_temp(key, overflow));
    } else {
        revoke_friend_overflow(ui.ctx());
    }
    y-area.top()
}

fn re5_tab_edge_shoulders(p: &Painter, strip: Rect, view: Rect, clip: Rect, family: GlyphFamily, s: f32) {
    use super::glyphs::{self, SteamGlyph, GlyphStyle};
    if family == GlyphFamily::Keyboard || view.width() < 760.0*s { return; }
    let band=Rect::from_min_max(pos2(view.left(),strip.top()),pos2(view.right(),strip.bottom()));
    let p=p.with_clip_rect(p.clip_rect().intersect(clip).intersect(band));
    let h=20.5*s;
    for (glyph,right) in [(SteamGlyph::Lb,false),(SteamGlyph::Rb,true)] {
        let w=glyphs::measure_glyph(&p,glyph,family,h,s);
        let x=if right {view.right()-38.0*s-w} else {view.left()+38.0*s};
        glyphs::paint_glyph(&p,Rect::from_min_size(pos2(x,strip.center().y-h*0.5),vec2(w,h)),
            glyph,family,GlyphStyle::TabFlank,s);
    }
}


/// Preserve the complete supplied status text on the Activity page. The
/// profile action does not open a post reader, so truncation would lose it.
fn activity_status_galley(ui: &Ui, title: &str, width: f32, s: f32) -> std::sync::Arc<egui::Galley> {
    detail_wrapped_galley(ui.painter(), title, w::font(15.0 * s), Color32::PLACEHOLDER,
        width - 24.0 * s)
}

fn activity_status_needs_wrap(ui: &Ui, title: &str, width: f32, s: f32, avatar: bool) -> bool {
    let hint_width = paint::text_width(ui.painter(), t!("Open profile"),
        w::font(SpTypography::ACTIVITY_META * s)) + 12.0 * s;
    let available = (width - 24.0 * s - hint_width - if avatar { 42.0 * s } else { 0.0 }).max(1.0);
    title.contains('\n') || paint::text_width(ui.painter(), title, w::font(15.0 * s)) > available
}

fn activity_status_read_id(app: AppId, visit: u64, target: DetailActivityTarget, index: usize) -> Id {
    private_ui_id(("detail-activity-status-read", app, visit, target, index))
}

/// A long status has one real profile opener and as many non-activating
/// reading stops as the measured body needs. No body-sized fake button whose
/// full hit can never fit between the pinned tabs and footer.
#[allow(clippy::too_many_arguments)]
fn draw_long_activity_status(
    bp: &mut BigPicture, ui: &Ui, app: AppId, target: DetailActivityTarget,
    area: Rect, clip: Rect, title: &str, avatar: Option<&str>, s: f32,
    intent: Option<DetailNavIntent>, interactive: bool,
) -> (f32, bool) {
    let galley = activity_status_galley(ui, title, area.width(), s);
    let hint = t!("Open profile");
    let mut hint_job = egui::text::LayoutJob::simple(hint.to_owned(),
        w::font(SpTypography::ACTIVITY_META * s), Color32::PLACEHOLDER,
        (area.width() - 24.0 * s - if avatar.is_some() { 42.0 * s } else { 0.0 }).max(1.0));
    hint_job.wrap.break_anywhere = true;
    let hint_galley = ui.painter().layout_job(hint_job);
    let header_h = if intent.is_some() {
        (44.0 * s).max(paint::MIN_HIT_TARGET_PX).max(hint_galley.size().y + 16.0 * s)
    } else { 0.0 };
    let header = Rect::from_min_size(area.min, vec2(area.width(), header_h));
    let body_top = area.top() + header_h + 12.0 * s;
    let body_height = galley.size().y.max(1.0);
    let height = header_h + body_height + 24.0 * s;
    let card = Rect::from_min_size(area.min, vec2(area.width(), height));

    let hit = intent.map(|intent| detail_nav_row(bp, ui, intent, header, clip, interactive));
    let focused = hit.as_ref().is_some_and(|(hit, _)| hit.focused);
    let glow = hit.as_ref().map_or(0.0, |(hit, _)| hit.glow);
    let opened = hit.as_ref().is_some_and(|(_, open)| *open);
    if card.intersects(clip) {
        let p = ui.painter().with_clip_rect(clip.intersect(card));
        let ink = paint_detail_activity_event_surface(&p, card, focused, glow);
        if header_h > 0.0 {
            if let Some(url) = avatar {
                let photo = Rect::from_center_size(pos2(header.left() + 28.0 * s, header.center().y),
                    vec2(32.0 * s, 32.0 * s));
                if photo.intersects(clip) && let Some(tex) = w::cover_texture_first(ui, photo, &[url]) {
                    p.image(tex.id, photo, Rect::from_min_max(Pos2::ZERO, pos2(1.0, 1.0)), Color32::WHITE);
                }
            }
            // The only actionable header remains the same scoped profile
            // opener. No status content is included in QA/debug metadata.
            let pos = pos2(header.right() - 12.0 * s - hint_galley.size().x,
                header.center().y - hint_galley.size().y * 0.5);
            p.galley(pos, hint_galley, ink);
        }
        p.galley(pos2(area.left() + 12.0 * s, body_top), galley, ink);
    }
    // Fixed slices depend on text/scale, not the moving sticky clip. A long
    // body can be read to the bottom using D-pad without issuing a profile
    // action, including when its entire height exceeds today's viewport.
    let slice = (64.0 * s).max(paint::MIN_HIT_TARGET_PX);
    let mut offset = 0.0;
    let mut index = 0;
    while offset < body_height {
        let h = (body_height - offset).min(slice);
        let id = activity_status_read_id(app, bp.page_focus_epoch, target, index);
        let r = Rect::from_min_size(pos2(area.left(), body_top + offset), vec2(area.width(), h));
        if bp.focus.current == Some(id) { bp.focus.take_press(); }
        if bp.focus.item(ui, id, r, Rect::NOTHING, super::super::focus::Place::Page).focused {
            bp.focus.hide_ring();
        }
        offset += slice;
        index += 1;
    }
    (height, opened)
}

// Register geometric reading stops, not fake buttons. The D-pad can reveal
// them using normal page focus; there is no pointer hit, A action or ring.
fn register_activity_read_stop(
    bp: &mut BigPicture, ui: &Ui, app: AppId, ordinal: usize, time: Option<u64>, rect: Rect,
) {
    if !rect.is_positive() || !primitives::rect_is_finite(rect) { return; }
    let id = Id::new(("detail-activity-read-stop", app, bp.page_focus_epoch, ordinal, time));
    if bp.focus.current == Some(id) {
        bp.focus.take_press();
    }
    if bp.focus.item(ui, id, rect, Rect::NOTHING, super::super::focus::Place::Page).focused {
        bp.focus.hide_ring();
    }
}

// Offscreen-below activation while a new target is being revealed stays
// unchanged. A parked news item scrolled above its actual clip is not actionable.
fn retire_news_press_above_tail(
    bp: &mut BigPicture, id: Id, rect: Rect, clip: Rect, has_read_tail: bool,
) {
    if has_read_tail && clip.is_positive() && rect.bottom() <= clip.top()
        && bp.focus.current == Some(id)
    {
        bp.focus.take_press();
    }
}

// A News action has a stable source/GID-derived focus ID. Continue to
// register offscreen page geometry for reveal, but a fresh action requires
// the same current full hit and consecutive paint/contact witness.
fn detail_news_hit(bp: &mut BigPicture, ui: &Ui, app: AppId, id: Id, rect: Rect, clip: Rect,
    navigation: DetailNavView) -> (super::super::focus::Hit, bool) {
    let visible = navigation.interactive && navigation.tab_scope.is_some()
        && detail_news_visible_hit(rect,clip.intersect(ui.clip_rect()));
    let controller = detail_secondary_controller(bp,id);
    let binding = Id::new(("detail-news-current",app,bp.page_focus_epoch,navigation.tab_scope,id));
    let hit = bp.focus.item(ui,id,rect,if visible {clip}else{Rect::NOTHING},super::super::focus::Place::Page);
    let opened = observe_detail_gesture(ui,("detail-news-current",id),Some(binding),rect,clip,&hit,visible,controller);
    (hit,opened)
}

#[cfg(test)]
fn draw_activity_tab(
    bp: &mut BigPicture,
    ui: &Ui,
    area: Rect,
    clip: Rect,
    model: &GameDetailModel,
    s: f32,
    gap2: bool,
    stock_friends_heading: bool,
    social: Option<&Re5Social>, share: Option<&mut bool>,
    allow_generic_empty: bool,
) -> (f32, Option<GameDetailAction>) {
    draw_activity_tab_observed(bp, ui, area, clip, model, s, gap2, stock_friends_heading,
        social, share, allow_generic_empty, DetailNavView { interactive: true, tab_scope: Some(Id::new("fixture-news-tab")), ..Default::default() }, &mut None)
}

fn draw_activity_tab_observed(
    bp: &mut BigPicture, ui: &Ui, area: Rect, clip: Rect, model: &GameDetailModel,
    s: f32, gap2: bool, stock_friends_heading: bool, social: Option<&Re5Social>,
    share: Option<&mut bool>, allow_generic_empty: bool, navigation: DetailNavView,
    auxiliary: &mut Option<DetailAuxiliary>,
) -> (f32, Option<GameDetailAction>) {
    let left = area.left();
    let width = area.width();
    let mut y = area.top();
    let mut action = None;
    let header_h = 28.0 * s;
    let row_h = paint::row_height(SpMetrics::FIELD_ROW_HEIGHT, s);
    let sub_row_h = paint::row_height(SpMetrics::FIELD_ROW_HEIGHT + 16.0, s);

    if let Some(height) = draw_soundtrack_detail_notice(ui, area, clip, model, navigation, s) {
        return (height, None);
    }

    // The gap14 activity states came from a real demo's detail tab, not the community news reader.
    // Without a known full-game relationship, keep the prior activity layout unchanged.
    let demo_unit = (gap2 && model.full_game.is_some() && s.is_finite() && s > 0.0)
        .then_some(s * 0.55);
    if let (Some((parent, name)), Some(u)) = (&model.full_game, demo_unit) {
        let (h, open) = super::gap14::full_game(bp, ui, area, clip, model.app_id, *parent, name, u);
        y += h + 28.0*u;
        if open { action = Some(GameDetailAction::OpenFullGameStore); }
    }

    // A failed gameplay read is not a successful empty friend list. It owns
    // a separate row and command, even when the news feed is also failed.
    let (friend_read_h, friend_retry) = draw_detail_friends_receipt(bp, ui,
        Rect::from_min_size(pos2(left, y), vec2(width, 1.0)), clip, model.app_id,
        social.and_then(|social| social.friends_read), s,
        navigation.interactive && action.is_none() && auxiliary.is_none());
    y += friend_read_h;
    if let Some(binding) = friend_retry {
        *auxiliary = Some(DetailAuxiliary::RetryFriendsGameplay(binding));
    }
    // The accepted gesture cannot also open a news item or another friend
    // disclosure farther down this same layout pass.
    let navigation = DetailNavView {
        interactive: navigation.interactive && friend_retry.is_none(), ..navigation
    };

    // The stock social block paints only proven rows; no section for a
    // successful empty result. Keep the established M15A disclosure intact.
    if stock_friends_heading {
        let native_friends=social.map_or(model.friends_playing.as_slice(),|data|data.in_game.as_slice());
        let playing_label=if social.is_some() {
            i18n::steam_loc_args("#AppDetails_FriendsInGameNow","%1$s friend is playing right now",&[&native_friends.len().to_string()])
        } else { t!("Playing now").to_owned() };
        let friends: Vec<_> = native_friends.iter().map(|friend| DetailFriendCard {
            name: &friend.name,
            in_game_now: friend.in_game_now,
            avatar: friend.avatar.as_deref(),
        }).collect();
        let friends_area = Rect::from_min_size(pos2(left, y), vec2(width, 1.0));
        y += paint_detail_activity_friends(
            ui.painter(), friends_area, clip, &friends,
            DetailFriendSectionText {
                friends: t!("Friends"), playing_now: &playing_label, in_game: t!("In-Game"),
            },
            s, |url, art| w::cover_texture_first(ui, art, &[*url]),
        );
    } else if !model.friends_playing.is_empty() {
        paint_detail_friends_heading(
            ui.painter(), Rect::from_min_size(pos2(left, y), vec2(width, header_h)),
            t!("Friends"), s, false,
        );
        y += header_h + 4.0 * s;
        for friend in model.friends_playing.iter().take(6) {
            let status = if friend.in_game_now { t!("In-Game") } else { "" };
            y += draw_photo_meta_row(
                ui, Rect::from_min_size(pos2(left, y), vec2(width, row_h)),
                clip, &friend.name, status, friend.avatar.as_deref(), s,
            );
        }
        y += 14.0 * s;
    }

    if stock_friends_heading && let Some(social) = social {
        y += re5_history_groups_observed(bp, ui, Rect::from_min_size(pos2(left,y),vec2(width,1.0)),
            clip, model.app_id, social, social.in_game.is_empty(), s, navigation);
    }

    // In the native timeline use SteamOS's 18px medium white section heading
    // (matching `scrolled1` Node 198); preserve legacy uppercase header elsewhere.
    let feed_title = if demo_unit.is_some() || stock_friends_heading {
        t!("Activity")
    } else {
        t!("Updates")
    };
    if stock_friends_heading {
        paint_detail_stock_friends_heading(
            ui.painter(),
            Rect::from_min_size(pos2(left, y), vec2(width, 22.0 * s)),
            &i18n::steam_loc_or("#AppDetails_SectionTitle_Activity", feed_title),
            s,
        );
        y += 32.0 * s;
    } else {
        primitives::sp_section_header(
            ui.painter(),
            Rect::from_min_size(pos2(left, y), vec2(width, header_h)),
            &i18n::steam_loc_or("#AppDetails_SectionTitle_Activity", feed_title),
            s,
        );
        y += header_h + 4.0 * s;
    }

    // The native Steam Activity scope, not the decorative friends-heading
    // variant, owns the composer. Compact/large-text/high-contrast still draw it.
    if let Some(share) = share {
        let scope = navigation.scope.filter(|scope| scope.tab == DetailTab::Activity)
            .map(|scope| StatusScope { owner: scope.owner, login: scope.epoch,
                app_id: Some(model.app_id), visit: scope.visit, language: detail_language() });
        let label = i18n::steam_loc_or(if social.is_some_and(|s|s.software) {
            "#AppActivity_StatusUpdate_Software_Post"
        } else {"#AppActivity_StatusUpdate_Post"}, "Say something about this game to your friends...");
        if stock_friends_heading { y += 10.0 * s; }
        let (height, opened) = draw_status_composer_scoped(bp, ui,
            Rect::from_min_size(pos2(left,y),vec2(width,1.0)), clip, Some(model.app_id), scope, &label, s,
            navigation.interactive && action.is_none());
        *share = opened;
        y += height;
    }
    // Register all model-provided posts in page coordinates, including those outside today's clip.
    // Focus::item clips pointer interaction only; Page scrolling then reveals the focused row.
    let mut timeline:Vec<_>=model.activities.iter().filter(|item| {
        // A replacement may arrive between builder and painter. Do not
        // resurrect an old publisher row or its focus/ordinal on that frame.
        item.open_news_index.is_none()
            || navigation.publisher_read.is_none_or(|read| read == PublisherNewsRead::Ready)
    }).map(|item| {
        let time = item.event_time;
        (false, item, time, None::<&str>, None, None, false, None, false)
    }).chain(social.into_iter().flat_map(|s|s.activity.iter()).map(|r| {
        (true, &r.item, Some(r.time), r.avatar.as_deref(), r.inline_game_at, Some(r.target), r.user_status, r.comments_snapshot, r.comments_source_known)
    })).collect();
    if social.is_some(){
        timeline.sort_by(|a,b| {
            let a_timeless = !a.0 && a.1.open_news_index.is_none();
            let b_timeless = !b.0 && b.1.open_news_index.is_none();
            b_timeless.cmp(&a_timeless).then_with(||b.2.cmp(&a.2))
        });
    }
    let native_read_stops = ui.is_enabled()
        && detail_reveal(ui.ctx(), &super::super::Page::Game(model.app_id), bp.page_focus_epoch).is_some()
        // In the demo layout a real News link comes after the timeline.
        && !(demo_unit.is_some() && model.has_community_news_page);
    let first_tail = timeline.iter().enumerate().rfind(|(idx, row)|
        row.1.open_news_index.is_some() && row.1.news_focus_id(model.app_id, *idx).is_some()
    ).map_or(0, |(index, _)| index + 1);
    let has_read_tail = native_read_stops && first_tail < timeline.len();
    let news_link = |bp: &mut BigPicture, y| {
        let id = Id::unique(("bp-steam-detail-activity-news", model.app_id));
        if stock_friends_heading {
            let label=i18n::steam_loc_or("#AppActivity_ViewLatestNews","View Latest News");
            let button_w=width.min(244.0*s);
            let galley=detail_news_wrapped_galley(ui.painter(),&label,w::font(14.0*s),button_w);
            let h=row_h.max(galley.size().y+4.0*s);
            let rect=Rect::from_min_size(pos2(left+(width-button_w).max(0.0),y),vec2(button_w,h));
            retire_news_press_above_tail(bp, id, rect, clip, has_read_tail);
            let (hit,opened)=detail_news_hit(bp,ui,model.app_id,id,rect,clip,navigation);
            if rect.intersects(clip) {
                let p=ui.painter().with_clip_rect(clip.intersect(rect));
                p.galley(pos2(rect.right()-galley.size().x,rect.center().y-galley.size().y*0.5),
                    galley,SpPalette::HIGH_EMPHASIS);
                if hit.focused {
                    p.rect_stroke(rect,CornerRadius::ZERO,Stroke::new((1.5*s).max(1.0),SpPalette::FOCUS_BG),StrokeKind::Inside);
                }
            }
            return (h,opened);
        }
        let rect = Rect::from_min_size(pos2(left, y), vec2(width, row_h));
        retire_news_press_above_tail(bp, id, rect, clip, has_read_tail);
        let visible=navigation.interactive && navigation.tab_scope.is_some() && detail_news_visible_hit(rect,clip.intersect(ui.clip_rect()));
        let controller=detail_secondary_controller(bp,id);
        let hit=primitives::sp_row_action(ui,&mut bp.focus,id,rect,clip,
            t!("News"),None,Some(t!("Open")),false,s);
        let binding=Id::new(("detail-news-current",model.app_id,bp.page_focus_epoch,navigation.tab_scope,id));
        let opened=observe_detail_gesture(ui,("detail-news-current",id),Some(binding),rect,clip,&hit,visible,controller);
        (row_h,opened)
    };
    if model.has_community_news_page && demo_unit.is_none() {
        let (height,opened)=news_link(bp,y);
        if opened && action.is_none() {
            action = Some(GameDetailAction::OpenCommunityNews);
        }
        y += height + if stock_friends_heading { 10.0 * s } else { 0.0 };
    }

    y += paint_publisher_news_receipt(ui,
        Rect::from_min_size(pos2(left, y), vec2(width, 1.0)),
        clip, navigation.publisher_read, s);
    let mut previous_news = None;
    let mut last_native_date:Option<String>=None;
    let now=activity_now();
    for (idx, (from_friend, item, time, avatar, inline_game_at, target, user_status, comments_snapshot, comments_source_known)) in timeline.into_iter().enumerate() {
        let intent = navigation.scope.zip(target).map(|(scope, target)| DetailNavIntent {
            scope, target: DetailNavTarget::Activity(target),
        });
        let comments = intent.zip(comments_snapshot).filter(|_| user_status)
            .and_then(|(intent, revision)| target.map(|target| (
                DetailNavIntent { target: DetailNavTarget::Comments(target), ..intent }, revision)));
        let comments_unavailable = intent.is_some() && comments_source_known && comments_snapshot.is_none();
        let readonly_stop = has_read_tail && idx >= first_tail && intent.is_none();
        let row_top = y;
        if let Some(u) = demo_unit {
            let id = item.open_news_index.and_then(|_| item.news_focus_id(model.app_id, idx));
            let context = super::gap14::activity_context(&item.subtitle, id.is_some(), &mut previous_news);
            let (h, open) = super::gap14::activity_entry(bp, ui, Rect::from_min_size(pos2(left,y),area.size()),
                clip, &item.title, context, id, item.image.as_deref(), u);
            if open && id.is_some() && action.is_none()
                && (!has_read_tail || !clip.is_positive() || y + h > clip.top())
            {
                action = item.open_news_index.map(GameDetailAction::OpenNewsPost);
            }
            y += h;
            if readonly_stop {
                let rect = Rect::from_min_size(pos2(left, row_top), vec2(width, y - row_top));
                register_activity_read_stop(bp, ui, model.app_id, idx, time, rect);
            }
            continue;
        }
        let native_date=time.map(|t|activity_date(t,now));
        let sub = native_date.as_deref().or_else(||(!item.subtitle.is_empty()).then_some(item.subtitle.as_str()));
        if stock_friends_heading && (sub!=last_native_date.as_deref() || (!from_friend && item.open_news_index.is_none())) {
            if let Some(date_hdr)=sub {
                let hdr=Rect::from_min_size(pos2(left,y),vec2(width,21.0*s));
                paint_detail_activity_date_header(ui.painter(),hdr,date_hdr,s);
                y=hdr.bottom()+4.0*s;
            }
            last_native_date=sub.map(str::to_owned);
        }
        if user_status && let Some(target) = target
            && activity_status_needs_wrap(ui, &item.title, width, s, avatar.is_some())
        {
            let (h, open) = draw_long_activity_status(bp, ui, model.app_id, target,
                Rect::from_min_size(pos2(left, y), vec2(width, 1.0)), clip,
                &item.title, avatar, s, intent, navigation.interactive);
            if open && action.is_none() && auxiliary.is_none() && let Some(intent) = intent {
                *auxiliary = Some(DetailAuxiliary::Navigate(intent));
            }
            y += h + 12.0 * s;
            if let Some((comments, snapshot)) = comments {
                let (h, open) = status_thread::opener(bp, ui, comments, snapshot,
                    Rect::from_min_size(pos2(left, y), vec2(width, 1.0)), clip, s, navigation.interactive);
                if open && action.is_none() && auxiliary.is_none() {
                    *auxiliary = Some(DetailAuxiliary::OpenThread(comments, snapshot));
                }
                y += h + 12.0 * s;
            } else if comments_unavailable {
                y += status_thread::unavailable(ui, Rect::from_min_size(pos2(left, y), vec2(width, 1.0)), clip, s);
            }
            continue;
        }
        if let (Some(news_idx), Some(news_focus)) = (item.open_news_index, item.news_focus_id(model.app_id, idx)) {
            if gap2 && let Some(url) = item.image.as_deref().filter(|url| !url.is_empty()) {
                let card_w = (width * (2.0 / 3.0)).min(620.0 * s);
                let art_h = card_w * (9.0 / 16.0);
                let footer = if sub.is_some() {54.0*s}else{36.0*s};
                let h = art_h + footer;
                let text_w=(card_w-20.0*s).max(1.0);
                let long = item.title.contains('\n')
                    || paint::text_width(ui.painter(),&item.title,w::font_semibold(16.0*s))>text_w
                    || sub.is_some_and(|text|text.contains('\n')||paint::text_width(ui.painter(),text,w::font(13.0*s))>text_w)
                    || h > clip.height();
                if long {
                    // Preserve the same publisher art as passive paint and
                    // expose a measured headline/Open target independent of
                    // an image or title taller than the reading viewport.
                    let art=Rect::from_min_size(pos2(left,y),vec2(card_w,art_h));
                    if art.intersects(clip) {
                        let p=ui.painter().with_clip_rect(clip.intersect(art));
                        p.rect_filled(art,primitives::corner_radius(2.0*s),Color32::from_rgb(27,33,40));
                        if !w::paint_cover(ui,art,url,primitives::corner_radius(2.0*s)) {
                            p.text(art.center(),Align2::CENTER_CENTER,icons::IMAGE,w::font(32.0*s),SpPalette::GREYNEUTRAL_11);
                        }
                    }
                    let title=if let Some(sub)=sub {format!("{}\n{sub}",item.title)}else{item.title.clone()};
                    let row=detail_news_label_layout(ui.painter(),Rect::from_min_size(art.left_bottom(),vec2(card_w,row_h)),
                        &title,t!("Open"),s);
                    if let Some(reading)=row.reading {
                        for (i,r) in detail_read_slices(reading,s).enumerate() {
                            passive_detail_read_stop(bp,ui,news_focus.with(("headline-read",i)),r);
                        }
                    }
                    retire_news_press_above_tail(bp,news_focus,row.action,clip,has_read_tail);
                    let (hit,opened)=detail_news_hit(bp,ui,model.app_id,news_focus,row.action,clip,navigation);
                    paint_detail_news_label_row(ui.painter(),&row,clip,hit.focused,hit.glow);
                    if opened && action.is_none(){action=Some(GameDetailAction::OpenNewsPost(news_idx));}
                    y=row.card.bottom()+10.0*s;
                } else {
                    let r=Rect::from_min_size(pos2(left,y),vec2(card_w,h));
                    retire_news_press_above_tail(bp,news_focus,r,clip,has_read_tail);
                    let visible=navigation.interactive&&navigation.tab_scope.is_some()&&detail_news_visible_hit(r,clip.intersect(ui.clip_rect()));
                    let controller=detail_secondary_controller(bp,news_focus);
                    let hit=gap2_card_hit(bp,ui,r,clip,news_focus,&item.title,sub,icons::IMAGE,Some(url),s);
                    let binding=Id::new(("detail-news-current",model.app_id,bp.page_focus_epoch,navigation.tab_scope,news_focus));
                    if observe_detail_gesture(ui,("detail-news-current",news_focus),Some(binding),r,clip,&hit,visible,controller)
                        && action.is_none(){action=Some(GameDetailAction::OpenNewsPost(news_idx));}
                    y+=h+10.0*s;
                }
                continue;
            }
            if stock_friends_heading {
                let card_h=(44.0*s).max(paint::MIN_HIT_TARGET_PX);
                let row=detail_news_label_layout(ui.painter(),Rect::from_min_size(pos2(left,y),vec2(width,card_h)),
                    &item.title,t!("Open"),s);
                if let Some(reading)=row.reading {
                    for (i,r) in detail_read_slices(reading,s).enumerate() {
                        passive_detail_read_stop(bp,ui,news_focus.with(("headline-read",i)),r);
                    }
                }
                retire_news_press_above_tail(bp,news_focus,row.action,clip,has_read_tail);
                let (hit,opened)=detail_news_hit(bp,ui,model.app_id,news_focus,row.action,clip,navigation);
                if hit.focused {bp.focus.hide_ring();}
                paint_detail_news_label_row(ui.painter(),&row,clip,hit.focused,hit.glow);
                if opened && action.is_none(){action=Some(GameDetailAction::OpenNewsPost(news_idx));}
                y=row.card.bottom()+12.0*s;
                continue;
            }
            let h = if sub.is_some() { sub_row_h } else { row_h };
            let rect = Rect::from_min_size(pos2(left, y), vec2(width, h));
            retire_news_press_above_tail(bp, news_focus, rect, clip, has_read_tail);
            let title=if let Some(sub)=sub{format!("{}\n{sub}",item.title)}else{item.title.clone()};
            let measured=detail_news_label_layout(ui.painter(),rect,&title,t!("Open"),s);
            if measured.reading.is_some() && (item.title.contains('\n')
                || paint::text_width(ui.painter(),&item.title,w::font(15.0*s))>width-60.0*s
                || sub.is_some_and(|text|paint::text_width(ui.painter(),text,w::font(13.0*s))>width-60.0*s)) {
                if let Some(reading)=measured.reading {
                    for (i,r) in detail_read_slices(reading,s).enumerate() {
                        passive_detail_read_stop(bp,ui,news_focus.with(("headline-read",i)),r);
                    }
                }
                let (hit,opened)=detail_news_hit(bp,ui,model.app_id,news_focus,measured.action,clip,navigation);
                paint_detail_news_label_row(ui.painter(),&measured,clip,hit.focused,hit.glow);
                if opened && action.is_none(){action=Some(GameDetailAction::OpenNewsPost(news_idx));}
                y=measured.card.bottom();
            } else {
                let visible=navigation.interactive&&navigation.tab_scope.is_some()&&detail_news_visible_hit(rect,clip.intersect(ui.clip_rect()));
                let controller=detail_secondary_controller(bp,news_focus);
                let hit=primitives::sp_row_action(ui,&mut bp.focus,news_focus,rect,
                    clip,&item.title,sub,Some(t!("Open")),false,s);
                let binding=Id::new(("detail-news-current",model.app_id,bp.page_focus_epoch,navigation.tab_scope,news_focus));
                if observe_detail_gesture(ui,("detail-news-current",news_focus),Some(binding),rect,clip,&hit,visible,controller)
                    && action.is_none(){action=Some(GameDetailAction::OpenNewsPost(news_idx));}
                y+=h;
            }
        } else if stock_friends_heading {
            let card_h = if intent.is_some() { (44.0 * s).max(paint::MIN_HIT_TARGET_PX) } else { 44.0 * s };
            let card_rect = Rect::from_min_size(pos2(left, y), vec2(width, card_h));
            let hit = intent.map(|intent| {
                let (hit, open) = detail_nav_row(bp, ui, intent, card_rect, clip, navigation.interactive);
                if open && action.is_none() && auxiliary.is_none() {
                    *auxiliary = Some(DetailAuxiliary::Navigate(intent));
                }
                hit
            });
            if card_rect.intersects(clip) {
                let p = ui.painter().with_clip_rect(clip.intersect(card_rect));
                let focused = hit.as_ref().is_some_and(|h| h.focused);
                let ink = paint_detail_activity_event_surface(&p, card_rect, focused, hit.as_ref().map_or(0.0, |h| h.glow));
                let mut text_left=card_rect.left()+12.0*s;
                let open_w = if focused {
                    let label = t!("Open profile");
                    let font = w::font(SpTypography::ACTIVITY_META * s);
                    let width = paint::text_width(&p, label, font.clone()) + 12.0 * s;
                    paint::line(&p, pos2(card_rect.right() - 12.0 * s, card_rect.center().y),
                        Align2::RIGHT_CENTER, label, font, ink, width);
                    width
                } else { 0.0 };
                let text_right=card_rect.right()-12.0*s-open_w;
                if from_friend {
                    if let Some(url)=avatar {
                        let photo=Rect::from_center_size(pos2(text_left+16.0*s,card_rect.center().y),vec2(32.0*s,32.0*s));
                        if let Some(tex)=w::cover_texture_first(ui,photo,&[url]) {
                            p.image(tex.id,photo,Rect::from_min_max(Pos2::ZERO,pos2(1.0,1.0)),Color32::WHITE);
                        }
                        text_left=photo.right()+10.0*s;
                    }
                }
                let font=w::font(15.0*s);
                let mut painted_inline=false;
                if from_friend
                    && let Some(at)=inline_game_at
                    && let (Some(prefix),Some(suffix))=(item.title.get(..at),item.title.get(at..))
                    && let Some(url)=social.and_then(|social|social.game_icon.as_deref())
                {
                    let prefix=prefix.trim_end();
                    let prefix_width=paint::text_width(&p,prefix,font.clone());
                    if let Some(art)=inline_activity_icon_rect(text_left,text_right,card_rect.center().y,prefix_width,s)
                        && let Some(tex)=w::cover_texture_first(ui,art,&[url])
                    {
                        paint::line(&p,pos2(text_left,card_rect.center().y),Align2::LEFT_CENTER,prefix,
                            font.clone(),ink,prefix_width+1.0);
                        p.image(tex.id,art,Rect::from_min_max(Pos2::ZERO,pos2(1.0,1.0)),Color32::WHITE);
                        let x=art.right()+4.0*s;
                        paint::line(&p,pos2(x,card_rect.center().y),Align2::LEFT_CENTER,suffix,
                            font.clone(),ink,(text_right-x).max(1.0));
                        painted_inline=true;
                    }
                }
                if !painted_inline {
                    paint::line(&p,pos2(text_left,card_rect.center().y),Align2::LEFT_CENTER,&item.title,
                        font,ink,(text_right-text_left).max(1.0));
                }
            }
            y += card_h + 12.0 * s;
        } else if let Some(intent) = intent {
            let rect = Rect::from_min_size(pos2(left, y), vec2(width, row_h));
            let (hit, open) = detail_nav_row(bp, ui, intent, rect, clip, navigation.interactive);
            paint_detail_profile_entry(ui, rect, clip, &item.title, t!("Open profile"), hit.focused, hit.glow, s);
            if open && action.is_none() && auxiliary.is_none() {
                *auxiliary = Some(DetailAuxiliary::Navigate(intent));
            }
            y += row_h;
        } else {
            primitives::sp_row_info(
                ui.painter(),
                Rect::from_min_size(pos2(left, y), vec2(width, row_h)),
                &item.title,
                &item.subtitle,
                s,
            );
            y += row_h;
        }
        if let Some((comments, snapshot)) = comments {
            let (h, open) = status_thread::opener(bp, ui, comments, snapshot,
                Rect::from_min_size(pos2(left, y), vec2(width, 1.0)), clip, s, navigation.interactive);
            if open && action.is_none() && auxiliary.is_none() {
                *auxiliary = Some(DetailAuxiliary::OpenThread(comments, snapshot));
            }
            y += h + 12.0 * s;
        } else if comments_unavailable {
            y += status_thread::unavailable(ui, Rect::from_min_size(pos2(left, y), vec2(width, 1.0)), clip, s);
        }
        if readonly_stop {
            let rect = Rect::from_min_size(pos2(left, row_top), vec2(width, y - row_top));
            register_activity_read_stop(bp, ui, model.app_id, idx, time, rect);
        }
    }

    if model.has_community_news_page && demo_unit.is_some() {
        let (height,opened)=news_link(bp,y);
        if opened && action.is_none() {
            action=Some(GameDetailAction::OpenCommunityNews);
        }
        y+=height;
    }

    if allow_generic_empty && model.activities.is_empty()
        && social.is_none_or(|s| s.activity.is_empty()) && !model.has_community_news_page {
        if !model.play_time.is_empty() {
            primitives::sp_row_info(
                ui.painter(),
                Rect::from_min_size(pos2(left, y), vec2(width, row_h)),
                t!("Play time"),
                &model.play_time,
                s,
            );
            y += row_h + 10.0 * s;
        }
        y += paint_notice_box(ui.painter(), left, y, width, t!("Nothing here yet"), s);
    }

    (y - area.top(), action)
}

fn paint_detail_profile_entry(ui: &Ui, rect: Rect, clip: Rect, title: &str, hint: &str,
    focused: bool, glow: f32, s: f32,
) {
    if !rect.intersects(clip) { return; }
    let p = ui.painter().with_clip_rect(clip.intersect(rect));
    let ink = paint_detail_activity_event_surface(&p, rect, focused, glow);
    let pad = 12.0 * s;
    let font = w::font(SpTypography::ACTIVITY_META * s);
    let hint_w = paint::text_width(&p, hint, font.clone()) + pad;
    paint::line(&p, pos2(rect.left() + pad, rect.center().y), Align2::LEFT_CENTER,
        title, w::font(15.0 * s), ink, (rect.width() - 2.0 * pad - hint_w).max(1.0));
    paint::line(&p, pos2(rect.right() - pad, rect.center().y), Align2::RIGHT_CENTER,
        hint, font, ink, hint_w);
}

// A narrow summary must never trade measured counts for an ellipsis or
// overlap its label. Keep the stock single-line dimensions when both fit.
fn achievement_summary_galleys(p: &Painter, width: f32, s: f32, title: &str, summary: &str)
    -> (std::sync::Arc<egui::Galley>, std::sync::Arc<egui::Galley>, bool)
{
    let font = w::font_bold(SpTypography::FIELD_DESC * s);
    let ink = SpPalette::FIELD_LABEL;
    let available = (width - 28.0 * s).max(1.0);
    let a = p.layout_no_wrap(title.to_owned(), font.clone(), ink);
    let b = p.layout_no_wrap(summary.to_owned(), font.clone(), ink);
    if a.size().x + b.size().x + 8.0 * s <= available {
        return (a, b, false);
    }
    let wrapped = |text: &str| {
        let mut job = egui::text::LayoutJob::simple(text.to_owned(), font.clone(), ink, available);
        job.wrap.break_anywhere = true;
        p.layout_job(job)
    };
    (wrapped(title), wrapped(summary), true)
}

fn detail_achievement_card_progress(unlocked: usize, total: usize) -> Option<(String, f32)> {
    if total == 0 {
        return None;
    }
    let (done, total, pct, ratio) = completion_stats(unlocked, total);
    Some((format!("{done} / {total} ({pct}%)"), ratio))
}

fn detail_achievement_perfect_badge(unlocked: usize, total: usize) -> Option<&'static str> {
    if total == 0 || unlocked < total {
        return None;
    }
    Some(match i18n::language() {
        i18n::Lang::SimplifiedChinese => PERFECT_GAME_BADGE_ZH,
        _ => PERFECT_GAME_BADGE_EN,
    })
}

struct AchievementRowLayout {
    title: std::sync::Arc<egui::Galley>,
    description: Option<std::sync::Arc<egui::Galley>>,
    meta: std::sync::Arc<egui::Galley>,
    art_side: f32,
    art_offset: f32,
    pad_x: f32,
    pad_y: f32,
    text_width: f32,
    height: f32,
}

fn achievement_item_status_text(item: &DetailAchievementItem, show_rarity: bool) -> String {
    let hidden = item.hidden && !item.unlocked;
    let status = if item.unlocked {
        match item.unlock_time.filter(|&ts| ts != 0) {
            Some(ts) => t!("Unlocked {date}", date = ui::date(ts)),
            None => t!("Unlocked").to_string(),
        }
    } else if hidden {
        format!("{} · {}", t!("Hidden"), t!("Locked"))
    } else {
        t!("Locked").to_string()
    };
    let rarity = if show_rarity && !hidden {
        item.global_percent
            .and_then(model_global_percent)
            .map(|pct| t!("{pct}% of players", pct = achievement_rarity_number(pct)))
    } else {
        None
    };
    match rarity {
        Some(r) => format!("{status} · {r}"),
        None => status,
    }
}

fn achievement_detail_row_layout(
    p: &Painter,
    width: f32,
    min_row_h: f32,
    item: &DetailAchievementItem,
    show_rarity: bool,
    has_icon: bool,
    s: f32,
) -> AchievementRowLayout {
    let hidden = item.hidden && !item.unlocked;
    let title_text = if hidden {
        if item.name.trim().is_empty() {
            t!("Hidden achievement").to_string()
        } else {
            item.name.clone()
        }
    } else if item.name.trim().is_empty() {
        t!("Achievements").to_string()
    } else {
        item.name.clone()
    };
    let desc_text = if hidden {
        if item.description.trim().is_empty() {
            t!("Details are revealed once unlocked.").to_string()
        } else {
            item.description.clone()
        }
    } else {
        item.description.trim().to_string()
    };
    let meta_text = achievement_item_status_text(item, show_rarity);
    let pad_x = (14.0 * s).min((width * 0.1).max(4.0));
    let pad_y = 10.0 * s;
    let art_side = if has_icon && !hidden && width >= 136.0 * s {
        (36.0 * s).min(width * 0.22).max(0.0)
    } else {
        0.0
    };
    let art_offset = if art_side > 0.0 { art_side + 10.0 * s } else { 0.0 };
    let text_width = (width - art_offset - 2.0 * pad_x).max(1.0);
    let title = detail_wrapped_galley(
        p,
        title_text,
        w::font_semibold(SpTypography::FIELD_LABEL * s),
        Color32::PLACEHOLDER,
        text_width,
    );
    let description = (!desc_text.is_empty()).then(|| {
        detail_wrapped_galley(
            p,
            desc_text,
            w::font(SpTypography::FIELD_DESC * s),
            Color32::PLACEHOLDER,
            text_width,
        )
    });
    let meta = detail_wrapped_galley(
        p,
        meta_text,
        w::font(SpTypography::FIELD_DESC * s),
        Color32::PLACEHOLDER,
        text_width,
    );
    let mut content_h = title.size().y;
    if let Some(desc) = &description {
        content_h += 3.0 * s + desc.size().y;
    }
    content_h += 4.0 * s + meta.size().y;
    let height = (content_h + 2.0 * pad_y).max(min_row_h).max(art_side + 2.0 * pad_y);
    AchievementRowLayout {
        title,
        description,
        meta,
        art_side,
        art_offset,
        pad_x,
        pad_y,
        text_width,
        height,
    }
}

fn draw_achievement_detail_row(
    ui: &Ui,
    origin: Pos2,
    width: f32,
    min_row_h: f32,
    clip: Rect,
    item: &DetailAchievementItem,
    show_rarity: bool,
    s: f32,
) -> f32 {
    let layout = achievement_detail_row_layout(
        ui.painter(),
        width,
        min_row_h,
        item,
        show_rarity,
        item.icon.is_some(),
        s,
    );
    let row = Rect::from_min_size(origin, vec2(width, layout.height));
    let visible = clip.intersect(ui.clip_rect()).intersect(row);
    if visible.is_positive() {
        let p = ui.painter().with_clip_rect(visible);
        if layout.art_side > 0.0 && let Some(url) = item.icon.as_deref() {
            let art = Rect::from_center_size(
                pos2(row.left() + layout.pad_x + layout.art_side * 0.5, row.center().y),
                vec2(layout.art_side, layout.art_side),
            );
            // Keep the decode size, center-crop UVs and rounded destination
            // unchanged. Only the painter's scissor follows the live body.
            let art_clip = visible.intersect(art);
            if art_clip.is_positive()
                && let Some(texture) = w::cover_texture_first(ui, art, &[url])
                && let Some(uv) = detail_cover_uv(texture.size, art)
            {
                p.with_clip_rect(art_clip).add(
                    egui::epaint::RectShape::filled(
                        art, primitives::corner_radius(3.0 * s), Color32::WHITE,
                    ).with_texture(texture.id, uv),
                );
            }
        }
        let text_x = row.left() + layout.pad_x + layout.art_offset;
        let mut ty = row.top() + layout.pad_y;
        let title_ink = if item.unlocked { SpPalette::HIGH_EMPHASIS } else { SpPalette::GREYNEUTRAL_12 };
        let title_h = layout.title.size().y;
        p.galley(pos2(text_x, ty), layout.title, title_ink);
        ty += title_h;
        if let Some(desc) = layout.description {
            ty += 3.0 * s;
            let desc_h = desc.size().y;
            p.galley(pos2(text_x, ty), desc, SpPalette::GREYNEUTRAL_11);
            ty += desc_h;
        }
        ty += 4.0 * s;
        let meta_ink = if item.unlocked { SpPalette::PLAY_GREEN } else { SpPalette::FIELD_LABEL };
        p.galley(pos2(text_x, ty), layout.meta, meta_ink);
        p.line_segment(
            [row.left_bottom(), row.right_bottom()],
            Stroke::new(s.max(1.0), SpPalette::FIELD_SEPARATOR),
        );
    }
    layout.height
}

fn register_achievement_read_stops(bp: &mut BigPicture, ui: &Ui, base_id: Id, rect: Rect, s: f32) {
    let mut had_slice = false;
    for (slice, stop) in detail_read_slices(rect, s).enumerate() {
        had_slice = true;
        passive_detail_read_stop(bp, ui, base_id.with(slice), stop);
    }
    if !had_slice && rect.is_positive() && primitives::rect_is_finite(rect) {
        passive_detail_read_stop(bp, ui, base_id.with(0usize), rect);
    }
}

#[derive(Clone)]
struct DetailAchievementReadPaint {
    scope: DetailNavScope,
    visit: Id,
    language: &'static str,
    frame: u64,
    id: Id,
    name: String,
    description: String,
    index: usize,
    slice: usize,
    scroll: f32,
    scale: f32,
    width: f32,
    dpr: f32,
    text_scale: u8,
}

fn achievement_public_identity(item: &DetailAchievementItem) -> Option<(&str, &str)> {
    (!item.hidden || item.unlocked)
        .then_some((item.name.as_str(), item.description.as_str()))
        .filter(|(name, _)| !name.trim().is_empty())
}

fn achievement_public_index(items: &[DetailAchievementItem])
    -> std::collections::HashMap<(&str, &str), Option<usize>>
{
    let mut index = std::collections::HashMap::new();
    for (i, item) in items.iter().enumerate() {
        if let Some(fields) = achievement_public_identity(item) {
            index.entry(fields).and_modify(|entry| *entry = None).or_insert(Some(i));
        }
    }
    index
}

fn achievement_read_reorder_key(ctx: &egui::Context) -> Id {
    private_ui_id(("detail-achievement-reorder-read", ctx.viewport_id()))
}

fn achievement_read_list_generation(items: &[DetailAchievementItem]) -> Id {
    // Ambiguous rows are not stable identities after a changed list. The
    // sorting metadata can retire a generation, never disambiguate a row.
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    for item in items {
        let fields = achievement_public_identity(item);
        fields.hash(&mut h);
        if fields.is_some() {
            item.unlocked.hash(&mut h);
            item.unlock_time.hash(&mut h);
        }
    }
    private_ui_id(("detail-achievement-read-generation", h.finish()))
}

fn achievement_read_row_id(
    app: AppId, epoch: u64, scope: Option<(DetailNavScope, Id)>, index: usize,
    item: &DetailAchievementItem, unique: bool, generation: Id,
) -> Id {
    if let Some((scope, visit)) = scope {
        private_ui_id(("detail-achievement-scoped-read", scope, visit, i18n::language().steam_name(),
            index, achievement_public_identity(item), (!unique).then_some(generation)))
    } else {
        private_ui_id(("detail-achievement-read", app, epoch, index, &item.name))
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_achievement_expand_toggle(
    bp: &mut BigPicture,
    ui: &Ui,
    origin: Pos2,
    width: f32,
    min_row_h: f32,
    clip: Rect,
    app_id: AppId,
    expanded: bool,
    shown_count: usize,
    total_count: usize,
    interactive: bool,
    anchor: bool,
    visit: Option<Id>,
    s: f32,
) -> (f32, bool) {
    let label = if expanded { t!("Show less") } else { t!("Show more") };
    let hint = if expanded {
        format!("{shown_count} / {total_count}")
    } else {
        t!("+{n} more", n = total_count.saturating_sub(shown_count))
    };
    let (label_g, hint_g, stacked) = achievement_summary_galleys(ui.painter(), width, s, label, &hint);
    let pad_x = (14.0 * s).min((width * 0.1).max(4.0));
    let pad_y = 10.0 * s;
    let h = if stacked {
        (pad_y * 2.0 + label_g.size().y + 4.0 * s + hint_g.size().y).max(min_row_h)
    } else {
        (pad_y * 2.0 + label_g.size().y.max(hint_g.size().y)).max(min_row_h)
    };
    let rect = Rect::from_min_size(origin, vec2(width, h));
    let toggle_id = detail_achievement_toggle_id(app_id);
    if anchor {
        restore_detail_achievement_stop(bp, ui, toggle_id, detail_secondary_hit_rect(rect), clip);
    }
    let controller = detail_secondary_controller(bp, toggle_id);
    let hit_clip = if interactive { detail_secondary_hit_clip(ui, rect, clip) } else { Rect::NOTHING };
    let hit = bp.focus.item(ui, toggle_id, rect, hit_clip, super::super::focus::Place::Page);
    let visible = clip.intersect(rect);
    if visible.is_positive() {
        let p = ui.painter().with_clip_rect(visible);
        let bg = if hit.focused { SpPalette::FOCUS_BG } else { SpPalette::GREYNEUTRAL_10.gamma_multiply(0.16) };
        p.rect_filled(rect, CornerRadius::ZERO, bg);
        let ink = if hit.focused { SpPalette::FOCUS_INK } else { SpPalette::HIGH_EMPHASIS };
        let hint_ink = if hit.focused { SpPalette::FOCUS_INK } else { SpPalette::FIELD_LABEL };
        if stacked {
            let ly = rect.top() + pad_y;
            let hy = ly + label_g.size().y + 4.0 * s;
            p.galley(pos2(rect.left() + pad_x, ly), label_g, ink);
            p.galley(pos2(rect.left() + pad_x, hy), hint_g, hint_ink);
        } else {
            let cy = rect.center().y;
            p.galley(pos2(rect.left() + pad_x, cy - label_g.size().y * 0.5), label_g, ink);
            p.galley(pos2(rect.right() - pad_x - hint_g.size().x, cy - hint_g.size().y * 0.5), hint_g, hint_ink);
        }
        p.line_segment([rect.left_bottom(), rect.right_bottom()],
            Stroke::new(s.max(1.0), SpPalette::FIELD_SEPARATOR));
    }
    let binding = private_ui_id(("detail-achievement-expand-binding", app_id, bp.page_focus_epoch, visit, expanded));
    let toggled = observe_detail_gesture(
        ui,
        ("detail-achievement-expand", toggle_id),
        Some(binding),
        rect,
        clip,
        &hit,
        interactive && hit_clip.is_positive(),
        controller,
    );
    (h, toggled)
}

fn draw_your_stuff_tab(
    bp: &mut BigPicture,
    ui: &Ui,
    area: Rect,
    clip: Rect,
    model: &GameDetailModel,
    s: f32,
    stock_heading: bool,
    achievement: Option<AchievementView>,
    navigation: DetailNavView,
    auxiliary: &mut Option<DetailAuxiliary>,
) -> (f32, Option<GameDetailAction>, Option<Id>) {
    let left = area.left();
    let width = area.width();
    let mut y = area.top();
    let mut action = None;
    let header_h = if stock_heading { 22.0 * s } else { 28.0 * s };
    let header_gap = if stock_heading { 10.0 * s } else { 4.0 * s };
    let row_h = paint::row_height(SpMetrics::FIELD_ROW_HEIGHT, s);
    let sub_row_h = paint::row_height(SpMetrics::FIELD_ROW_HEIGHT + 16.0, s);

    let toggle_id = detail_achievement_toggle_id(model.app_id);
    let shift = take_detail_achievement_shift(ui.ctx(), model.app_id, bp.page_focus_epoch, navigation.tab_scope);
    if shift.is_some() && bp.focus.current == Some(toggle_id) {
        // A queued confirm still belongs to the retired face, even if the
        // same ID happens to fit in the new frame. A fresh presented face
        // gets its own controller or pointer gesture below on a later frame.
        bp.focus.take_press();
    }
    // Only the immediately preceding real paint can provide a reading anchor.
    let ctx = ui.ctx();
    let reorder_key = achievement_read_reorder_key(ctx);
    let reorder_frame = ctx.cumulative_frame_nr();
    let previous_read = if !ctx.will_discard() {
        ctx.data_mut(|d| {
            let old = d.get_temp::<DetailAchievementReadPaint>(reorder_key);
            d.remove::<DetailAchievementReadPaint>(reorder_key);
            old.filter(|record| record.frame.checked_add(1) == Some(reorder_frame))
        })
    } else { None };
    if let Some(height) = draw_soundtrack_detail_notice(ui, area, clip, model, navigation, s) {
        return (height, None, None);
    }

    if let Some(recent) = navigation.recent_playtime {
        let row = Rect::from_min_size(pos2(left, y), vec2(width, row_h));
        let painter = ui.painter().with_clip_rect(clip.intersect(row));
        primitives::sp_row_info(&painter, row, t!("Play time"), recent, s);
        y += row_h + header_gap;
    }

    // Achievements progress & shelf (tb1d1.detail.tabs.yourstuff: 18px medium white heading).
    paint_detail_friends_heading(
        ui.painter(),
        Rect::from_min_size(pos2(left, y), vec2(width, header_h)),
        t!("Achievements"),
        s,
        stock_heading,
    );
    y += header_h + header_gap;

    let show_rarity = achievement.map_or(true, |view| view.show_rarity);
    if achievement.is_none_or(|view| view.keep_summary)
        && let Some((summary_txt, frac)) = detail_achievement_card_progress(
            model.achievements_unlocked, model.achievements_total,
        )
    {
        // Official tb1d1.detail.achievements.layout.json Nodes 17-20:
        // 70 CSS px translucent rgba(103,112,123,0.20) card, 12px bold #dcdedf summary,
        // and 8px pill track in rgb(61,68,80) (#3d4450) with #1a9fff / #59bf40 fill.
        let title_txt = format!("{}  {}", icons::TROPHY, t!("Achievements"));
        let (title_galley, summary_galley, stacked) =
            achievement_summary_galleys(ui.painter(), width, s, &title_txt, &summary_txt);
        let pad_x = 14.0 * s;
        let inner_w = (width - pad_x * 2.0).max(1.0);
        let perfect_galley = detail_achievement_perfect_badge(
            model.achievements_unlocked, model.achievements_total,
        ).map(|badge| {
            detail_wrapped_galley(
                ui.painter(),
                format!("{}  {badge}", icons::CHECK),
                w::font_bold(SpTypography::FIELD_DESC * s),
                SpPalette::PLAY_GREEN,
                inner_w,
            )
        });
        let header_bottom = if stacked {
            12.0 * s + title_galley.size().y + 5.0 * s + summary_galley.size().y
        } else {
            21.0 * s + title_galley.size().y.max(summary_galley.size().y) * 0.5
        };
        let badge_gap = if perfect_galley.is_some() { 6.0 * s } else { 0.0 };
        let badge_h = perfect_galley.as_ref().map_or(0.0, |g| g.size().y);
        let bar_y = if stacked || perfect_galley.is_some() {
            (header_bottom + badge_gap + badge_h + 10.0 * s).max(39.0 * s)
        } else {
            39.0 * s
        };
        let card_h = bar_y + 31.0 * s;
        let card = Rect::from_min_size(pos2(left, y), vec2(width, card_h));
        let p = ui.painter().with_clip_rect(clip.intersect(card));
        p.rect_filled(card, CornerRadius::ZERO, SpPalette::GREYNEUTRAL_10.gamma_multiply(0.20));
        if stacked {
            let title_y = card.top() + 12.0 * s;
            let summary_y = title_y + title_galley.size().y + 5.0 * s;
            p.galley(pos2(card.left() + pad_x, title_y), title_galley, SpPalette::FIELD_LABEL);
            p.galley(pos2(card.left() + pad_x, summary_y), summary_galley, SpPalette::FIELD_LABEL);
        } else {
            let top_y = card.top() + 21.0 * s;
            p.galley(pos2(card.left() + pad_x, top_y - title_galley.size().y * 0.5),
                title_galley, SpPalette::FIELD_LABEL);
            p.galley(pos2(card.right() - pad_x - summary_galley.size().x,
                top_y - summary_galley.size().y * 0.5), summary_galley, SpPalette::FIELD_LABEL);
        }
        if let Some(badge) = perfect_galley {
            p.galley(pos2(card.left() + pad_x, card.top() + header_bottom + badge_gap), badge, SpPalette::PLAY_GREEN);
        }
        let bar_h = 8.0 * s;
        let bar_rect = Rect::from_min_size(
            pos2(card.left() + pad_x, card.top() + bar_y),
            vec2(inner_w, bar_h),
        );
        let bar_cr = primitives::corner_radius(bar_h * 0.5);
        p.rect_filled(bar_rect, bar_cr, SpPalette::GREYNEUTRAL_8);
        if frac > 0.0 {
            let fill_w = achievement_fill_width(bar_rect.width(), frac, bar_h);
            let fill_col = if frac >= 1.0 {
                SpPalette::PLAY_GREEN
            } else {
                SpPalette::BLUE_8
            };
            p.rect_filled(
                Rect::from_min_size(bar_rect.min, vec2(fill_w, bar_rect.height())),
                bar_cr,
                fill_col,
            );
        }
        if navigation.interactive && ui.is_enabled() {
            register_achievement_read_stops(
                bp,
                ui,
                private_ui_id(("detail-achievement-summary-read", model.app_id, bp.page_focus_epoch)),
                card,
                s,
            );
        }
        y = card.bottom() + 8.0 * s;

        let items = navigation.expanded_achievements.unwrap_or(&model.achievements);
        let total_disclosed = achievement
            .and_then(|view| view.disclosed_total)
            .unwrap_or(items.len())
            .max(items.len());
        let expandable = total_disclosed > DETAIL_ACHIEVEMENT_PREVIEW_LIMIT;
        let expanded = expandable && detail_achievements_expanded(ui.ctx(), model.app_id, bp.page_focus_epoch);
        let shown_count = if expanded {
            items.len()
        } else {
            items.len().min(DETAIL_ACHIEVEMENT_PREVIEW_LIMIT)
        };
        let mut anchor = shift.filter(|shift| expandable && shift.expanded == expanded
            && bp.focus.current == Some(toggle_id) && bp.focus.last_dir.is_none()
            && navigation.interactive && !navigation.achievement_stick_scrolling
            && clip.intersect(ui.clip_rect()).is_positive()
            && ui.is_enabled() && ui.is_visible() && ui.opacity() >= 0.99
            && super::super::handoff::focused(ui.ctx())
            && ui.input(|i| i.smooth_scroll_delta.y == 0.0 && !i.pointer.any_down()
                && !i.pointer.any_pressed() && !i.pointer.any_released()));
        let read_scope = navigation.achievement_scope
            .filter(|(scope, online)| *online && scope.app == model.app_id
                && scope.visit == bp.page_focus_epoch && scope.tab == DetailTab::YourStuff)
            .and_then(|(scope, _)| navigation.tab_scope.map(|visit| (scope, visit)));
        let complete_public_list = read_scope.is_some()
            && achievement.is_some_and(|view| view.read == AchievementRead::Ready
                && view.disclosed_total == Some(items.len()));
        let public_index = complete_public_list.then(|| achievement_public_index(items));
        let generation = read_scope.map_or(Id::new("legacy-achievement-read"), |_| achievement_read_list_generation(items));
        let real_body = detail_reveal(ctx, &Page::Game(model.app_id), bp.page_focus_epoch)
            .or(navigation.achievement_body_geometry);
        let language = i18n::language().steam_name();
        let dpr = ctx.pixels_per_point();
        let text_scale = super::settings_paint::native_text_scale_pct(ctx);
        let active_read = complete_public_list && navigation.interactive
            && ui.is_enabled() && ui.is_visible() && ui.opacity() >= 0.99
            && super::super::handoff::focused(ctx) && !ctx.will_discard()
            && real_body.is_some() && clip.intersect(ui.clip_rect()).is_positive()
            && !bp.focus.by_pointer;
        let pointer_or_scroll = navigation.achievement_stick_scrolling
            || ui.input(|i| i.smooth_scroll_delta.y != 0.0 || i.pointer.any_down()
                || i.pointer.any_pressed() || i.pointer.any_released());
        let recover = previous_read.as_ref().filter(|old| active_read
            && read_scope == Some((old.scope, old.visit)) && language == old.language
            && bp.focus.current == Some(old.id) && bp.focus.last_dir.is_none()
            && shift.is_none() && old.scale == s && old.width == width
            && old.dpr == dpr && old.text_scale == text_scale)
            .and_then(|old| public_index.as_ref()?.get(&(old.name.as_str(), old.description.as_str()))
                .copied().flatten().filter(|index| *index < shown_count).map(|index| (old, index)));
        let mut next_read = None;
        let mut listed_hidden = 0usize;
        for (index, item) in items.iter().take(shown_count).enumerate() {
            if item.hidden && !item.unlocked {
                listed_hidden += 1;
            }
            let h = draw_achievement_detail_row(ui, pos2(left, y), width, row_h, clip, item, show_rarity, s);
            let row_rect = Rect::from_min_size(pos2(left, y), vec2(width, h));
            if navigation.interactive && ui.is_enabled() {
                let public = achievement_public_identity(item);
                let unique = public_index.as_ref().is_some_and(|map|
                    public.is_some_and(|fields| map.get(&fields) == Some(&Some(index))));
                let read_id = achievement_read_row_id(model.app_id, bp.page_focus_epoch,
                    read_scope, index, item, unique, generation);
                if let Some((old, target)) = recover.filter(|(_, target)| *target == index) {
                    let mut slices = detail_read_slices(row_rect, s);
                    let rect = if old.slice == 0 {
                        Some(slices.next().unwrap_or(row_rect))
                    } else { slices.nth(old.slice) };
                    if let Some(rect) = rect {
                        let id = read_id.with(old.slice);
                        let body = clip.intersect(ui.clip_rect());
                        // Manual scrolling owns this viewport. Keep the verified
                        // passive target without requesting an automatic reveal.
                        let reveal = !pointer_or_scroll && real_body.is_some_and(|g|
                            g.painted_scroll == old.scroll) && !body.contains_rect(rect);
                        if old.index != target || old.id != id || reveal {
                            bp.focus.take_press();
                            bp.focus.current = Some(id);
                            bp.focus.by_pointer = false;
                            bp.focus.moved = reveal;
                            if reveal {
                                if let Some(flow) = navigation.achievement_body_geometry {
                                    ctx.data_mut(|d| d.insert_temp(Id::unique("native-detail-reveal"), flow));
                                }
                                ctx.request_repaint();
                            }
                        }
                    }
                }
                if anchor.is_some_and(|shift| shift.expanded && shift.first_new == index) {
                    // Prefer what the player just disclosed, not the toggle
                    // now far below. Long rows use the first real read slice.
                    let slice = detail_read_slices(row_rect, s).next().unwrap_or(row_rect);
                    restore_detail_achievement_stop(bp, ui, read_id.with(0usize), slice, clip);
                    anchor = None;
                }
                register_achievement_read_stops(bp, ui, read_id, row_rect, s);
                if active_read && unique && !pointer_or_scroll
                    && let (Some((scope, visit)), Some((name, description)), Some(g)) =
                        (read_scope, public, real_body)
                {
                    let mut had_slice = false;
                    // Same passive slice geometry as registration. The fallback
                    // for short rows is ordinal zero.
                    let mut seen = None;
                    for (slice, rect) in detail_read_slices(row_rect, s).enumerate() {
                        had_slice = true;
                        if bp.focus.current == Some(read_id.with(slice))
                            && bp.focus.exists(read_id.with(slice)) {
                            seen = Some((slice, rect));
                            break;
                        }
                    }
                    if !had_slice && bp.focus.current == Some(read_id.with(0usize))
                        && bp.focus.exists(read_id.with(0usize)) {
                        seen = Some((0, row_rect));
                    }
                    if seen.is_some() && let Some(flow) = navigation.achievement_body_geometry {
                        // The narrow unpinned body uses its actual clip for this
                        // passive target only, not other page controls.
                        ctx.data_mut(|d| d.insert_temp(Id::unique("native-detail-reveal"), flow));
                    }
                    if let Some((slice, _)) = seen.filter(|(_, r)| clip.intersect(ui.clip_rect()).contains_rect(*r)) {
                        next_read = Some(DetailAchievementReadPaint {
                            scope, visit, language, frame: reorder_frame, id: read_id.with(slice),
                            name: name.to_owned(), description: description.to_owned(), index, slice,
                            scroll: g.painted_scroll, scale: s, width, dpr, text_scale,
                        });
                    }
                }
            }
            y += h;
        }
        if let Some(record) = next_read {
            ctx.data_mut(|d| d.insert_temp(reorder_key, record));
        }
        let extra_hidden = achievement
            .map_or(0, |view| view.hidden_locked_count)
            .saturating_sub(listed_hidden);
        if extra_hidden > 0 {
            let hidden_item = DetailAchievementItem {
                name: if extra_hidden == 1 {
                    t!("Hidden achievement").to_string()
                } else {
                    format!("{} ({extra_hidden})", t!("Hidden achievement"))
                },
                description: t!("Details are revealed once unlocked.").to_string(),
                unlocked: false,
                hidden: true,
                unlock_time: None,
                global_percent: None,
                icon: None,
            };
            let h = draw_achievement_detail_row(ui, pos2(left, y), width, row_h, clip, &hidden_item, false, s);
            let row_rect = Rect::from_min_size(pos2(left, y), vec2(width, h));
            if navigation.interactive && ui.is_enabled() {
                register_achievement_read_stops(
                    bp,
                    ui,
                    private_ui_id(("detail-achievement-hidden-read", model.app_id, bp.page_focus_epoch, extra_hidden)),
                    row_rect,
                    s,
                );
            }
            y += h;
        }
        if expandable {
            let (toggle_h, toggled) = draw_achievement_expand_toggle(
                bp,
                ui,
                pos2(left, y),
                width,
                row_h,
                clip,
                model.app_id,
                expanded,
                shown_count,
                total_disclosed,
                navigation.interactive && ui.is_enabled(),
                anchor.is_some(),
                navigation.tab_scope,
                s,
            );
            if toggled {
                let ctx = ui.ctx();
                set_detail_achievements_expanded(ctx, model.app_id, bp.page_focus_epoch, !expanded);
                let shift = DetailAchievementShift {
                    app: model.app_id, epoch: bp.page_focus_epoch, visit: navigation.tab_scope,
                    frame: ctx.cumulative_frame_nr(), expanded: !expanded, first_new: shown_count,
                };
                let key = detail_achievement_shift_key(ctx);
                ctx.data_mut(|d| d.insert_temp(key, shift));
                ctx.request_repaint();
            }
            y += toggle_h;
        }
    } else if achievement.is_none() {
        let h = paint_achievement_empty_card(ui.painter(), left, y, width, clip, s);
        let card = Rect::from_min_size(pos2(left, y), vec2(width, h));
        if navigation.interactive && ui.is_enabled() {
            register_achievement_read_stops(
                bp,
                ui,
                private_ui_id(("detail-achievement-empty-read", model.app_id, bp.page_focus_epoch)),
                card,
                s,
            );
        }
        y += h;
    }
    let mut retry = None;
    if let Some(view) = achievement.filter(|view| view.read != AchievementRead::Ready) {
        let row = Rect::from_min_size(pos2(left, y), vec2(width, row_h));
        let (h, triggered) = draw_detail_achievement_read(bp, ui, row, clip, view, s);
        if triggered {
            retry = view.retry;
        }
        if view.retry.is_none() && h > 0.0 && navigation.interactive && ui.is_enabled() {
            register_achievement_read_stops(
                bp,
                ui,
                private_ui_id(("detail-achievement-status-read", model.app_id, bp.page_focus_epoch)),
                Rect::from_min_size(row.min, vec2(width, h)),
                s,
            );
        }
        y += h;
    }

    if let Some((scope, online)) = navigation.achievement_scope.filter(|_| achievement.is_some_and(AchievementView::has_destination)) {
        let intent = DetailNavIntent { scope, target: DetailNavTarget::Achievements };
        let id = scope.focus_id(intent.target);
        let rect = Rect::from_min_size(pos2(left, y), vec2(width, row_h.max(paint::MIN_HIT_TARGET_PX)));
        let controller = detail_secondary_controller(bp, id);
        let navigated = bp.focus.last_dir.is_some();
        let hit = bp.focus.item(ui, id, rect, clip, super::super::focus::Place::Page);
        let open = body_detail_hit(bp, ui, id, navigation.tab_scope.map(|tab| tab.with((scope, online))),
            DetailSecondaryAction::Achievements, rect, clip, &hit, navigation.interactive && retry.is_none(),
            controller, navigated);
        paint_detail_profile_entry(ui, rect, clip, t!("Achievements"), t!("Open"), hit.focused, hit.glow, s);
        if open && action.is_none() && auxiliary.is_none() {
            *auxiliary = Some(DetailAuxiliary::Navigate(intent));
        }
        y += rect.height();
    }

    // DLC summary.
    if model.dlc_count > 0 {
        y += 14.0 * s;
        paint_detail_friends_heading(
            ui.painter(),
            Rect::from_min_size(pos2(left, y), vec2(width, header_h)),
            t!("DLC"),
            s,
            stock_heading,
        );
        y += header_h + header_gap;
        let dlc_val = model.dlc_count.to_string();
        let rect = Rect::from_min_size(pos2(left,y),vec2(width,row_h));
        if let Some(scope) = navigation.scope.filter(|_| navigation.dlc) {
            let intent = DetailNavIntent { scope,target:DetailNavTarget::Dlc };
            let (hit, open) = detail_nav_row(bp,ui,intent,rect,clip,navigation.interactive);
            let label = i18n::steam_loc_or("#AppDetails_ManageDLC","Manage DLC");
            paint_detail_profile_entry(ui,rect,clip,&label,&dlc_val,hit.focused,hit.glow,s);
            if open && action.is_none() && auxiliary.is_none() {
                *auxiliary = Some(DetailAuxiliary::Navigate(intent));
            }
        } else {
            primitives::sp_row_info(ui.painter(),rect,t!("DLC"),&dlc_val,s);
        }
        y += row_h;
    }

    // Screenshots / Media shortcut.
    if model.has_media_page {
        y += 14.0 * s;
        paint_detail_friends_heading(
            ui.painter(),
            Rect::from_min_size(pos2(left, y), vec2(width, header_h)),
            t!("Media"),
            s,
            stock_heading,
        );
        y += header_h + header_gap;
        let id = Id::unique(("bp-steam-detail-media", model.app_id));
        let rect = Rect::from_min_size(pos2(left, y), vec2(width, sub_row_h));
        let controller = detail_secondary_controller(bp, id);
        let navigated = bp.focus.last_dir.is_some();
        let hit = primitives::sp_row_action(
            ui,
            &mut bp.focus,
            id,
            rect,
            clip,
            t!("Screenshots"),
            Some(t!("Media")),
            Some(t!("Open")),
            false,
            s,
        );
        if body_detail_hit(bp, ui, id, navigation.tab_scope, DetailSecondaryAction::Community(CommunityRoute::Media),
            rect, clip, &hit, navigation.interactive && auxiliary.is_none(), controller, navigated) && action.is_none() {
            action = Some(GameDetailAction::OpenMedia);
        }
        y += sub_row_h;
    }

    (y - area.top(), action, retry)
}

fn detail_note_body(ui: &Ui, clip: Rect, left: f32, top: f32, width: f32, s: f32, body: &str) -> f32 {
    let pad = (12.0 * s).min(width * 0.15);
    let inner = (width - 2.0 * pad).max(1.0);
    let galley = ui.painter().layout(body.to_owned(), w::font(SpTypography::FIELD_DESC * s), SpPalette::FIELD_LABEL, inner);
    let height = (galley.size().y + 2.0 * pad).max(1.0);
    let rect = Rect::from_min_size(pos2(left, top), vec2(width, height));
    let pane = clip.intersect(rect);
    if pane.is_positive() {
        let p = ui.painter().with_clip_rect(pane);
        p.rect_filled(rect, CornerRadius::ZERO, SpPalette::GREYNEUTRAL_10.gamma_multiply(0.2));
        p.galley(pos2(left + pad, top + pad), galley, SpPalette::FIELD_LABEL);
    }
    height
}

fn draw_detail_game_notes(
    bp: &mut BigPicture, ui: &Ui, area: Rect, clip: Rect, s: f32,
    stock_heading: bool, snapshot: &GameNotesSnapshot, interact: bool,
) -> f32 {
    let left = area.left();
    let width = area.width();
    let mut y = area.top();
    let header_h = if stock_heading { 22.0 * s } else { 28.0 * s };
    let header_gap = if stock_heading { 10.0 * s } else { 4.0 * s };
    let row_h = paint::row_height(SpMetrics::FIELD_ROW_HEIGHT + 16.0, s);
    let clip = clip.intersect(ui.clip_rect());
    let p = ui.painter().with_clip_rect(clip);
    paint_detail_friends_heading(&p, Rect::from_min_size(area.min, vec2(width, header_h)), t!("Notes"), s, stock_heading);
    y += header_h + header_gap;
    let row = |y| Rect::from_min_size(pos2(left, y), vec2(width, row_h));
    match &snapshot.read {
        GameNotesRead::Loading | GameNotesRead::Empty => {
            let label = match &snapshot.read {
                GameNotesRead::Loading => t!("Loading…"),
                _ => t!("Nothing here yet"),
            };
            primitives::sp_row_info(&p, row(y), t!("Notes"), label, s);
            y += row_h;
        }
        GameNotesRead::Failed => {
            let rect = row(y);
            let retry = primitives::sp_row_action(
                ui, &mut bp.focus, private_ui_id(("bp-detail-notes-retry", snapshot.ticket)),
                rect, clip, t!("Unavailable"), None, Some(t!("Try again")), !interact, s,
            );
            if retry.activated && interact && clip.contains_rect(rect) {
                game_notes::retry_game_notes(ui, snapshot.ticket);
            }
            y += row_h;
        }
        GameNotesRead::Ready(doc) => {
            for note in game_notes::game_notes_ordered_rows(doc) {
                let rect = row(y);
                let open = snapshot.open_note == Some(note.id);
                let title = game_notes::game_note_summary(&note.title);
                let title = if title.is_empty() { t!("Notes") } else { title.as_str() };
                let preview = game_notes::game_note_summary(&note.body);
                let row_id = detail_note_row_id(snapshot.ticket, note.id);
                let hit = primitives::sp_row_action(
                    ui, &mut bp.focus, row_id,
                    rect, clip, title, (!preview.is_empty()).then_some(preview.as_str()),
                    Some(if open { t!("Close") } else { t!("Open") }), !interact, s,
                );
                if hit.activated && interact && clip.contains_rect(rect) {
                    game_notes::select_game_note(ui, snapshot.ticket, (!open).then_some(note.id));
                }
                y += row_h;
                if open {
                    y += detail_note_body(ui, clip, left, y, width, s, &note.body);
                    let close_rect = row(y);
                    let close_id = private_ui_id(("bp-detail-note-close", snapshot.ticket, note.id));
                    let close = primitives::sp_row_action(
                        ui, &mut bp.focus, close_id,
                        close_rect, clip, t!("Close"), None, None, !interact, s,
                    );
                    // A long body's viewport can show neither button. The
                    // same note still owns the row/close focus and visible body.
                    let open_bounds = Rect::from_min_max(rect.min, close_rect.max);
                    if interact && ui.is_enabled() && ui.is_visible()
                        && detail_note_back_visible(open_bounds, clip)
                    {
                        game_notes::record_game_note_back_paint(
                            ui.ctx(), snapshot.ticket, note.id, row_id, close_id,
                        );
                    }
                    if close.activated && interact && clip.contains_rect(close_rect) {
                        game_notes::select_game_note(ui, snapshot.ticket, None);
                        bp.focus.current = Some(row_id);
                        bp.focus.moved = true;
                    }
                    y += row_h;
                }
            }
        }
    }
    y - area.top()
}

fn detail_note_row_id(ticket: game_notes::GameNotesTicket, note_id: u64) -> Id {
    private_ui_id(("bp-detail-read-note", ticket, note_id))
}

fn detail_note_back_visible(open_bounds: Rect, clip: Rect) -> bool {
    primitives::rect_is_finite(open_bounds) && primitives::rect_is_finite(clip)
        && open_bounds.is_positive() && clip.is_positive()
        && open_bounds.intersect(clip).is_positive()
}

#[test]
fn detail_note_short_view_keeps_unclipped_reading_height() {
    let context = egui::Context::default();
    let mut textures = crate::test_textures::FrameTextures::default();
    let short = Rect::from_min_size(pos2(0.0, 0.0), vec2(190.0, 72.0));
    let synthetic = "Synthetic line for scroll geometry.\n".repeat(90);
    let mut out = context.run_ui(egui::RawInput {
        screen_rect: Some(short), ..Default::default()
    }, |ui| {
        let height = detail_note_body(ui, short, short.left(), short.top(), short.width(), 1.0, &synthetic);
        let clipped = detail_note_body(ui, short, short.left(), short.bottom() + 10.0, short.width(), 1.0, &synthetic);
        assert!(height > short.height() * 5.0);
        assert_eq!(height, clipped);
        // Midway down a long note, both buttons can be out of view. Its
        // visible body still owns Back, unlike an entirely offscreen note.
        let source = Rect::from_min_size(pos2(short.left(), -230.0), vec2(short.width(), 34.0));
        let end = source.bottom() + height + 34.0;
        assert!(!source.intersect(short).is_positive());
        assert!(end - 34.0 > short.bottom());
        let open_bounds = Rect::from_min_max(source.min, pos2(source.right(), end));
        assert!(detail_note_back_visible(open_bounds, short));
        assert!(!detail_note_back_visible(open_bounds.translate(vec2(0.0, short.height() + 231.0)), short));
        assert!(!detail_note_back_visible(open_bounds, Rect::NOTHING));

        let id = Id::unique("synthetic-note-return-row");
        let mut focus = super::super::focus::Focus::default();
        focus.begin(ui, None, false);
        focus.current = Some(id);
        let hit = primitives::sp_row_action(ui, &mut focus, id, source, short,
            "Synthetic", None, None, false, 1.0);
        assert!(hit.focused && hit.response.is_none());
        let (row, place) = focus.focused().unwrap();
        assert_eq!(place, super::super::focus::Place::Page);
        let mut sc = super::super::focus::Scroller::default();
        sc.pos = 450.0;
        sc.target = sc.pos;
        let reveal = DetailReveal {
            app: 570, pass: ui.ctx().cumulative_pass_nr(), viewport: ui.ctx().viewport_id(), epoch: 1,
            foreground: short, body: short, pinned_body_top: short.top(), pinned: true,
            painted_scroll: sc.pos, scale: 1.0,
        };
        reveal.reveal(&mut sc, id, row);
        let content_top = row.top() - short.top() + sc.pos;
        assert!(sc.target <= content_top);
        assert!(content_top + row.height() <= sc.target + short.height());
    });
    textures.finish(&mut out);
}

#[allow(clippy::too_many_arguments)]
fn body_detail_hit(bp: &mut BigPicture, ui: &Ui, id: Id, scope: Option<Id>, action: DetailSecondaryAction,
    rect: Rect, clip: Rect, hit: &super::super::focus::Hit, eligible: bool, controller: bool, navigated: bool) -> bool {
    // Preserve the first clipped press as a reveal (including touch); never
    // turn an edge that started outside the complete row into a route.
    if eligible && scope.is_some() && hit.activated && hit.focused && !detail_secondary_hit_clip(ui, rect, clip).is_positive() {
        bp.focus.moved = true;
    }
    observe_detail_secondary(ui,id,scope,action,rect,clip,hit,eligible,controller,navigated)
}

fn community_row_hit(bp: &mut BigPicture, ui: &Ui, id: Id, row: Rect, clip: Rect,
    label: &str, hint: &str, s: f32) -> (Rect, super::super::focus::Hit) {
    let Some((title, value)) = photo_meta_wrap(ui.painter(), row.width(), label, hint, s) else {
        let hit = primitives::sp_row_action(ui, &mut bp.focus, id, row, clip,
            label, None, Some(hint), false, s);
        return (row, hit);
    };
    let height = row.height().max(title.size().y + value.size().y + 20.0 * s);
    let rect = Rect::from_min_size(row.min, vec2(row.width(), height));
    let hit = primitives::sp_row_action(ui, &mut bp.focus, id, rect, clip,
        "", None, None, false, s);
    if let Some(response) = &hit.response {
        response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, ui.is_enabled(), label));
    }
    if rect.intersects(clip) {
        let p = ui.painter().with_clip_rect(clip.intersect(rect));
        let ink = if hit.focused { SpPalette::FOCUS_INK } else { SpPalette::HIGH_EMPHASIS };
        let origin = pos2(rect.left() + 14.0 * s, rect.top() + 8.0 * s);
        let y = origin.y + title.size().y + 4.0 * s;
        p.galley(origin, title, ink);
        p.galley(pos2(origin.x, y), value, ink);
    }
    (rect, hit)
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum GalleryNotice { Waiting, Empty, Failed, Unavailable }

impl GalleryNotice {
    fn label(self) -> &'static str {
        match self {
            Self::Waiting => t!("Loading…"),
            Self::Empty => t!("No screenshots"),
            Self::Failed => t!("Failed"),
            Self::Unavailable => t!("Unavailable"),
        }
    }
}

#[derive(Clone, Copy, Default)]
struct DetailCommunityRead {
    workshop_entry: Option<(SteamId, bool)>,
    gallery_notice: Option<GalleryNotice>,
    workshop_notice: Option<&'static str>,
    compact_gallery: bool,
    reader: Option<game_notes::DetailCommunityEntry>,
}

fn is_community_reader_action(action:&GameDetailAction)->bool{
    matches!(action,GameDetailAction::OpenCommunityHub|GameDetailAction::OpenGuides|GameDetailAction::OpenDiscussions)
}

fn community_reader_row(admission:Option<CommunityAdmission>, read:DetailCommunityRead, action:&GameDetailAction)
    ->(Option<CommunityAdmission>,Option<&'static str>){
    if !is_community_reader_action(action){return (admission,None);}
    // None is retained only for the pre-existing isolated geometry fixtures.
    let Some(entry)=read.reader else{return (admission,None);};
    let scope=match entry{
        game_notes::DetailCommunityEntry::Ready{owner,generation}=>admission.and_then(|a|a.scope).map(|s|s.with((owner,generation))),
        _=>None,
    };
    (admission.map(|a|CommunityAdmission{scope,..a}),entry.reason())
}

fn detail_store_gallery(feed: StoreShotFeed, app: AppId) -> (Vec<StoreShot>, Option<GalleryNotice>) {
    let notice = match feed {
        StoreShotFeed::Waiting => GalleryNotice::Waiting,
        StoreShotFeed::Empty => GalleryNotice::Empty,
        StoreShotFeed::Failed => GalleryNotice::Failed,
        StoreShotFeed::Unavailable => GalleryNotice::Unavailable,
        StoreShotFeed::Ready(shots) => {
            let shots: Vec<_> = shots.into_iter().filter(|shot| shot.scope.app == app && app != 0).take(3).collect();
            if !shots.is_empty() { return (shots, None); }
            GalleryNotice::Unavailable
        }
    };
    (Vec::new(), Some(notice))
}

#[cfg(test)]
#[allow(clippy::too_many_arguments)]
fn draw_community_tab(bp: &mut BigPicture, ui: &Ui, area: Rect, clip: Rect, model: &GameDetailModel,
    s: f32, gap2: bool, store_shots: &[StoreShot], stock_heading: bool, admission: Option<CommunityAdmission>)
    -> (f32, Option<GameDetailAction>) {
    draw_community_tab_observed(bp, ui, area, clip, model, s, gap2, store_shots, stock_heading, admission,
        DetailCommunityRead::default())
}

#[allow(clippy::too_many_arguments)]
fn draw_community_tab_observed(
    bp: &mut BigPicture,
    ui: &Ui,
    area: Rect,
    clip: Rect,
    model: &GameDetailModel,
    s: f32,
    gap2: bool,
    store_shots: &[StoreShot],
    stock_heading: bool,
    admission: Option<CommunityAdmission>,
    read: DetailCommunityRead,
) -> (f32, Option<GameDetailAction>) {
    let left = area.left();
    let width = area.width();
    let mut y = area.top();
    let mut action = None;
    let header_h = if stock_heading { 22.0 * s } else { 28.0 * s };
    let header_gap = if stock_heading { 10.0 * s } else { 4.0 * s };
    let row_h = paint::row_height(SpMetrics::FIELD_ROW_HEIGHT, s);

    paint_detail_friends_heading(
        ui.painter(),
        Rect::from_min_size(pos2(left, y), vec2(width, header_h)),
        t!("Community"),
        s,
        stock_heading,
    );
    y += header_h + header_gap;

    let mut rows: Vec<(Id, &'static str, GameDetailAction)> = vec![
        (
            Id::unique(("bp-steam-detail-comm-hub", model.app_id)),
            t!("Community Hub"),
            GameDetailAction::OpenCommunityHub,
        ),
        (
            Id::unique(("bp-steam-detail-comm-guides", model.app_id)),
            t!("Guides"),
            GameDetailAction::OpenGuides,
        ),
    ];
    if model.has_workshop_page && !model.is_soundtrack {
        rows.push((
            Id::unique(("bp-steam-detail-comm-workshop", model.app_id)),
            t!("Workshop"),
            GameDetailAction::OpenWorkshop,
        ));
    }
    rows.push((
        Id::unique(("bp-steam-detail-comm-discussions", model.app_id)),
        t!("Discussions"),
        GameDetailAction::OpenDiscussions,
    ));

    let shots: Vec<_> = store_shots.iter().filter(|shot| read.gallery_notice.is_none() && shot.scope.app == model.app_id)
        .take(3).collect();
    let shot_id = |shot: &StoreShot| Id::unique(("bp-steam-detail-store-shot", model.app_id, &shot.key));
    let ids: Vec<_> = shots.iter().map(|shot| shot_id(shot)).collect();
    let key = private_ui_id(("detail-community-gallery-focus", ui.ctx().viewport_id()));
    let retired = ui.ctx().data_mut(|data| {
        let old = data.get_temp::<Vec<Id>>(key).unwrap_or_default();
        let retired = bp.focus.current.is_some_and(|id| old.contains(&id) && !ids.contains(&id));
        data.insert_temp(key, ids);
        retired
    });
    if retired {
        bp.focus.current = Some(Id::unique(("bp-steam-detail-comm-hub", model.app_id)));
        bp.focus.moved = true;
    }

    if let Some(reason)=read.reader.and_then(|reader|reader.reason()) {
        y += detail_note_body(ui,clip,left,y,width,s,reason);
    }
    if let Some(label) = read.workshop_notice {
        let notice = format!("{}: {}", t!("Workshop"), label);
        y += detail_note_body(ui, clip, left, y, width, s, &notice);
    }
    let title = t!("Store screenshots");
    if let Some(notice) = read.gallery_notice {
        let text = format!("{}: {}", title, notice.label());
        // A wrapped, content-sized status, not a skeleton, hit target or old tile.
        y += detail_note_body(ui, clip, left, y, width, s, &text);
    } else if !shots.is_empty() {
        paint_detail_friends_heading(ui.painter(), Rect::from_min_size(pos2(left, y),
            vec2(width, header_h)), title, s, stock_heading);
        y += header_h + header_gap;
        let labels: Vec<_> = shots.iter().map(|shot| format!("{} {}", title, shot.ordinal + 1)).collect();
        let tiles = (gap2 && !read.compact_gallery).then(|| community_tiles(ui.painter(),
            Rect::from_min_size(pos2(left, y), vec2(width, 1.0)), &labels, s));
        for (idx, (shot, label)) in shots.into_iter().zip(&labels).enumerate() {
            let id = shot_id(shot);
            let controller = detail_secondary_controller(bp, id);
            let navigated = bp.focus.last_dir.is_some();
            let (rect, hit) = if let Some(tile) = tiles.as_ref().and_then(|t| t.get(idx)) {
                let rect = tile.rect;
                (rect, gap2_card_painted(bp, ui, rect, clip, id, label, None, icons::CAMERA,
                    Some(&shot.key.thumb), s, Some((&tile.caption, tile.footer))))
            } else {
                community_row_hit(bp, ui, id, Rect::from_min_size(pos2(left, y), vec2(width, row_h)), clip, label, t!("Open"), s)
            };
            let current = admission.is_none() || community_shot_current(ui, id, shot);
            if community_route_hit(ui, id, admission, DetailSecondaryAction::Community(CommunityRoute::StoreShot),
                rect, clip, &hit, current && action.is_none(), controller, navigated) && current && action.is_none() {
                action = Some(GameDetailAction::OpenStoreShot(shot.clone()));
            }
            y = rect.bottom();
        }
        y += 10.0 * s;
    }
    if gap2 {
        if model.has_media_page {
            rows.push((Id::unique(("bp-steam-detail-comm-media", model.app_id)), t!("Screenshots"),
                GameDetailAction::OpenMedia));
        }
        let grid = Rect::from_min_size(pos2(left, y), vec2(width, 1.0));
        let labels: Vec<_> = rows.iter().map(|(_, label, _)| (*label).to_owned()).collect();
        let tiles = community_tiles(ui.painter(), grid, &labels, s);
        for ((id, label, act), tile) in rows.into_iter().zip(tiles) {
            let rect = tile.rect;
            let icon = match act {
                GameDetailAction::OpenCommunityHub => icons::USERS,
                GameDetailAction::OpenGuides => icons::BOOKS,
                GameDetailAction::OpenWorkshop => icons::PUZZLE,
                GameDetailAction::OpenMedia => icons::CAMERA,
                _ => icons::CHATS,
            };
            let controller = detail_secondary_controller(bp, id);
            let navigated = bp.focus.last_dir.is_some();
            let (row_admission,reason)=community_reader_row(admission,read,&act);
            let hit = gap2_card_painted(bp, ui, rect, clip, id, label, reason, icon, None, s,
                Some((&tile.caption, tile.footer)));
            let activated = community_route_action(&act).is_some_and(|route|
                community_route_hit(ui, id, row_admission, route, rect, clip, &hit,
                    action.is_none() && reason.is_none(), controller, navigated));
            if activated && action.is_none() { action = Some(act); }
            y = rect.bottom();
        }
        return (y - area.top(), action);
    }

    for (id, label, act) in rows {
        let rect = Rect::from_min_size(pos2(left, y), vec2(width, row_h));
        let controller = detail_secondary_controller(bp, id);
        let navigated = bp.focus.last_dir.is_some();
        let (row_admission,reason)=community_reader_row(admission,read,&act);
        let (rect, hit) = community_row_hit(bp, ui, id, rect, clip, label, reason.unwrap_or_else(||t!("Open")), s);
        let activated = community_route_action(&act).is_some_and(|route|
            community_route_hit(ui, id, row_admission, route, rect, clip, &hit,
                action.is_none() && reason.is_none(), controller, navigated));
        if activated && action.is_none() { action = Some(act); }
        y = rect.bottom();
    }

    (y - area.top(), action)
}

fn paint_game_info_badges(ui:&Ui,clip:Rect,left:f32,y:f32,width:f32,s:f32,badges:&[&str],cols:usize)->f32{
        let p = ui.painter().with_clip_rect(clip);
        let col_gap = 16.0 * s;
        let col_w = ((width - col_gap * (cols - 1) as f32) / cols as f32).max(1.0);
        let item_h = 26.0 * s;
        let icon_col = SpPalette::GREYNEUTRAL_11;
        let pad_x = 12.0 * s;
        for (idx, &label) in badges.iter().enumerate() {
            let col = idx % cols;
            let row = idx / cols;
            let cell = Rect::from_min_size(
                pos2(left + col as f32 * (col_w + col_gap), y + row as f32 * item_h),
                vec2(col_w, item_h),
            );
            let icon = if label == t!("Full controller support") || label == t!("Partial controller support") {
                icons::CONTROLLER
            } else if label == t!("Achievements") {
                icons::TROPHY
            } else if label == t!("Steam Cloud") {
                icons::CLOUD_CHECK
            } else if label == t!("Single-player") {
                icons::USER
            } else if label == t!("Workshop") {
                icons::PUZZLE
            } else if label == t!("Steam Trading Cards") {
                icons::TAG
            } else {
                icons::USERS
            };
            let cy = cell.center().y;
            p.text(
                pos2(cell.left() + pad_x + 8.0 * s, cy),
                Align2::CENTER_CENTER,
                icon,
                w::font(14.0 * s),
                icon_col,
            );
            let _ = paint::line(
                &p,
                pos2(cell.left() + pad_x + 24.0 * s, cy),
                Align2::LEFT_CENTER,
                label,
                w::font(13.0 * s),
                icon_col,
                (cell.width() - pad_x - 28.0 * s).max(1.0),
            );
        }
        badges.len().div_ceil(cols) as f32 * item_h
}

fn paint_game_info_summary(ui:&Ui,area:Rect,clip:Rect,model:&GameDetailModel,s:f32)->(f32,bool){
    let Some(summary)=model.game_info_summary.as_ref() else{return (0.0,false);};
    let badges=if model.is_soundtrack{&[][..]}else{model.category_badges.as_slice()};
    let Some(layout)=super::detail_body_paint::game_info_summary_layout(ui.painter(),area,&summary.description,s,badges.len()) else{return (0.0,false);};
    if layout.cover.intersect(clip).is_positive(){
        let p=ui.painter().with_clip_rect(clip.intersect(layout.cover));
        p.rect_filled(layout.cover,CornerRadius::ZERO,SpPalette::GREYNEUTRAL_5);
        if summary.cover.starts_with(crate::image_cache::CACHED_ART_PREFIX) &&
            w::paint_contain(ui,layout.cover,&summary.cover,Align2::CENTER_CENTER) {
            // The real cached source supplied a decoded portrait.
        } else {
            let status=if summary.cover.starts_with(crate::image_cache::CACHED_ART_PREFIX)
                && w::image_state(ui,&summary.cover)==w::ImageState::Loading {t!("Loading…")}else{t!("Unavailable")};
            let _=paint::line(&p,layout.cover.center(),Align2::CENTER_CENTER,status,w::font(13.0*s),
                SpPalette::GREYNEUTRAL_11,(layout.cover.width()-8.0*s).max(1.0));
        }
    }
    if layout.text.intersect(clip).is_positive(){
        ui.painter().with_clip_rect(clip.intersect(layout.text)).galley(layout.text.min,layout.galley,SpPalette::HIGH_EMPHASIS);
    }
    if let Some(rect)=layout.badges{
        paint_game_info_badges(ui,clip,rect.left(),rect.top(),rect.width(),s,badges,1);
    }
    (layout.height,layout.badges.is_some())
}

/// One passive local readback, separate from the official Deck seal and its
/// Details control. Measure all text before the next section; no new target.
fn paint_game_info_launch_preview(ui:&Ui,clip:Rect,left:f32,y:f32,width:f32,s:f32,text:&str)->f32 {
    let p=ui.painter();
    let pad=(14.0*s).min(width*0.10);
    let text_width=(width-2.0*pad).max(1.0);
    let title=detail_wrapped_galley(p,t!("Launch preview"),w::font_medium(SpTypography::FIELD_LABEL*s),
        SpPalette::HIGH_EMPHASIS,text_width);
    let detail=detail_wrapped_galley(p,text,w::font(SpTypography::FIELD_DESC*s),SpPalette::GREYNEUTRAL_11,text_width);
    let gap=6.0*s;
    let h=2.0*pad+title.size().y+gap+detail.size().y;
    let card=Rect::from_min_size(pos2(left,y),vec2(width,h));
    if card.intersects(clip) {
        let p=p.with_clip_rect(clip.intersect(ui.clip_rect()).intersect(card));
        p.rect_filled(card,primitives::corner_radius(SpMetrics::RADIUS_SM*s),SpPalette::GREYNEUTRAL_6);
        let origin=card.min+vec2(pad,pad);
        let next=origin+vec2(0.0,title.size().y+gap);
        p.galley(origin,title,SpPalette::HIGH_EMPHASIS);
        p.galley(next,detail,SpPalette::GREYNEUTRAL_11);
    }
    h
}

/// A passive metadata row: preserve the stock two-column geometry when the
/// name fits; otherwise measure and wrap the full list into the body extent.
fn paint_game_info_developer_row(
    ui: &Ui,
    row: Rect,
    clip: Rect,
    label: &str,
    value: &str,
    s: f32,
) -> f32 {
    if value.is_empty() {
        return 0.0;
    }
    draw_photo_meta_row(ui, row, clip.intersect(ui.clip_rect()), label, value, None, s)
}

fn draw_game_info_tab(
    bp: &mut BigPicture,
    ui: &Ui,
    area: Rect,
    clip: Rect,
    model: &GameDetailModel,
    s: f32,
    stock_heading: bool,
    tab_scope: Option<Id>,
) -> (f32, Option<GameDetailAction>) {
    let left = area.left();
    let width = area.width();
    let mut y = area.top();
    let mut action = None;
    let header_h = if stock_heading { 22.0 * s } else { 28.0 * s };
    let header_gap = if stock_heading { 10.0 * s } else { 4.0 * s };
    let row_h = paint::row_height(SpMetrics::FIELD_ROW_HEIGHT, s);
    let sub_row_h = paint::row_height(SpMetrics::FIELD_ROW_HEIGHT + 16.0, s);
    let _ = take_game_info_release(ui);

    let (summary_h,summary_badges)=paint_game_info_summary(ui,area,clip,model,s);
    y+=summary_h;

    // Compatibility section (STRICTLY hidden on Soundtracks).
    if !model.is_soundtrack {
        paint_detail_friends_heading(
            ui.painter(),
            Rect::from_min_size(pos2(left, y), vec2(width, header_h)),
            t!("Compatibility"),
            s,
            stock_heading,
        );
        y += header_h + header_gap;

        let (badge_icon, badge_label, badge_color) = model.compat_badge.meta();
        let compat_sub = (!model.compat_summary.is_empty()).then_some(model.compat_summary.as_str());
        let h = if compat_sub.is_some() { sub_row_h } else { row_h };
        let compat_rect = Rect::from_min_size(pos2(left, y), vec2(width, h));
        let id = Id::unique(("bp-steam-detail-info-compat", model.app_id));
        let controller = detail_secondary_controller(bp, id);
        let navigated = bp.focus.last_dir.is_some();
        let hit = bp.focus.item(
            ui,
            id,
            compat_rect,
            clip,
            super::super::focus::Place::Page,
        );
        let activated = body_detail_hit(bp, ui, id, tab_scope, DetailSecondaryAction::Compatibility,
            compat_rect, clip, &hit, true, controller, navigated);
        if hit.focused {
            bp.focus.hide_ring();
        }
        if let Some(resp) = hit.response {
            resp.on_hover_cursor(egui::CursorIcon::PointingHand);
        }
        if compat_rect.intersects(clip) {
            let p = ui.painter().with_clip_rect(clip.intersect(compat_rect));
            let card_cr = primitives::corner_radius(SpMetrics::RADIUS_SM * s);
            let fill = if hit.focused {
                SpPalette::FOCUS_BG
            } else {
                SpPalette::GREYNEUTRAL_6
            };
            p.rect_filled(compat_rect, card_cr, fill);
            let title_ink = if hit.focused { SpPalette::FOCUS_INK } else { SpPalette::HIGH_EMPHASIS };
            let sub_ink = if hit.focused { SpPalette::GREYNEUTRAL_6 } else { SpPalette::GREYNEUTRAL_11 };
            let pad_x = 14.0 * s;
            let seal_r = 10.0 * s;
            let seal_center = pos2(compat_rect.left() + pad_x + seal_r, compat_rect.center().y);
            p.circle_filled(seal_center, seal_r, badge_color);
            let glyph_ink = if badge_color == SpPalette::AMBER {
                SpPalette::FOCUS_INK
            } else {
                SpPalette::HIGH_EMPHASIS
            };
            p.text(seal_center, Align2::CENTER_CENTER, badge_icon, w::font_bold(11.5 * s), glyph_ink);
            let details_txt = t!("Details");
            let details_w = paint::text_width(&p, details_txt, w::font(SpTypography::ACTIVITY_META * s)) + 16.0 * s;
            let text_x = seal_center.x + seal_r + 12.0 * s;
            let text_w = (compat_rect.right() - pad_x - details_w - text_x).max(1.0);
            let cy = compat_rect.center().y;
            let _ = paint::line(
                &p,
                pos2(text_x, if compat_sub.is_some() { cy - 9.0 * s } else { cy }),
                Align2::LEFT_CENTER,
                badge_label,
                w::font_medium(SpTypography::FIELD_LABEL * s),
                title_ink,
                text_w,
            );
            if let Some(sub) = compat_sub {
                let _ = paint::line(
                    &p,
                    pos2(text_x, cy + 10.0 * s),
                    Align2::LEFT_CENTER,
                    sub,
                    w::font(SpTypography::FIELD_DESC * s),
                    sub_ink,
                    text_w,
                );
            }
            let _ = paint::line(
                &p,
                pos2(compat_rect.right() - pad_x, cy),
                Align2::RIGHT_CENTER,
                details_txt,
                w::font(SpTypography::ACTIVITY_META * s),
                if hit.focused { SpPalette::FOCUS_INK } else { SpPalette::GREYNEUTRAL_11 },
                details_w,
            );
        }
        if activated && action.is_none() {
            action = Some(GameDetailAction::OpenCompatibilityDetails);
        }
        y += h + 14.0 * s;
        if let Some(preview)=model.install_launch_preview.as_deref() {
            y += paint_game_info_launch_preview(ui,clip,left,y,width,s,preview)+14.0*s;
        }
    }

    // Game details, controller support (games only), and collections membership.
    paint_detail_friends_heading(
        ui.painter(),
        Rect::from_min_size(pos2(left, y), vec2(width, header_h)),
        t!("Details"),
        s,
        stock_heading,
    );
    y += header_h + header_gap;

    if !model.is_soundtrack && !model.controller_summary.is_empty() {
        primitives::sp_row_info(
            ui.painter(),
            Rect::from_min_size(pos2(left, y), vec2(width, row_h)),
            t!("Controller"),
            &model.controller_summary,
            s,
        );
        y += row_h;
    }
    y += paint_game_info_developer_row(
        ui,
        Rect::from_min_size(pos2(left, y), vec2(width, row_h)),
        clip,
        t!("Developer"),
        &model.developer_publisher,
        s,
    );
    if !model.collections.is_empty() {
        let joined = model.collections.join(", ");
        primitives::sp_row_info(
            ui.painter(),
            Rect::from_min_size(pos2(left, y), vec2(width, row_h)),
            t!("Collections"),
            &joined,
            s,
        );
        y += row_h;
    }

    if !model.is_soundtrack && !model.category_badges.is_empty() && !summary_badges {
        y += 6.0*s;
        let cols=if width>=480.0*s{2}else{1};
        y += paint_game_info_badges(ui,clip,left,y,width,s,&model.category_badges,cols)+6.0*s;
    }

    // Quick links (`Store Page`, `Support`, and `Properties` for non-soundtracks only).
    y += 14.0 * s;
    paint_detail_friends_heading(
        ui.painter(),
        Rect::from_min_size(pos2(left, y), vec2(width, header_h)),
        t!("Features"),
        s,
        stock_heading,
    );
    y += header_h + header_gap;

    for (route,label) in [(GameInfoFeature::Store,t!("Store Page")),
        (GameInfoFeature::Support,t!("Support")),(GameInfoFeature::Properties,t!("Properties"))] {
        if model.is_soundtrack && route==GameInfoFeature::Properties {continue;}
        let id=route.focus_id(model.app_id);
        let r=Rect::from_min_size(pos2(left,y),vec2(width,row_h));
        if !model.game_info_features[route.index()] {
            primitives::sp_row_info(&ui.painter().with_clip_rect(clip),r,label,t!("Unavailable"),s);
            y+=row_h;
            continue;
        }
        // The same native body reveal/wrap/gesture policy used by existing
        // compatible destinations. The independent typed Feature seals the
        // action, the current tab/visit and this row's real clip and geometry.
        let controller=detail_secondary_controller(bp,id);
        let navigated=bp.focus.last_dir.is_some();
        let (rect,hit)=community_row_hit(bp,ui,id,r,clip,label,t!("Open"),s);
        let scope=tab_scope.map(|tab|tab.with((route,ui.ctx().pixels_per_point().to_bits())));
        if body_detail_hit(bp,ui,id,scope,DetailSecondaryAction::GameInfoFeature(route),
            rect,clip,&hit,true,controller,navigated) && action.is_none()
            && let Some(scope)=scope
        {
            let ctx=ui.ctx();
            let receipt=GameInfoRelease{route,scope,viewport:ctx.viewport_id(),
                frame:ctx.cumulative_frame_nr(),pass:ctx.cumulative_pass_nr()};
            let key=game_info_release_id(ui);
            ctx.data_mut(|d|d.insert_temp(key,receipt));
            action=Some(GameDetailAction::OpenInfoFeature(route));
        }
        y += rect.height();
    }

    (y - area.top(), action)
}

#[cfg(test)]
mod tests {
    #[test]
    fn detail_entry_requires_a_fully_presented_current_row_and_cancel_never_executes() {
        for flags in 0u8..32 {
            let yes = |n| flags & (1u8 << n) != 0u8;
            for (previous,now) in [(None,1),(Some(10),10),(Some(10),11),(Some(10),12),(Some(u64::MAX),0)] {
                assert_eq!(super::entry_row_accepts(previous,now,yes(0),yes(1),yes(2),yes(3),yes(4)),
                    flags == 31 && previous == Some(10) && now == 11);
            }
        }
        for picked in [None,Some(0),Some(7)] {
            assert_eq!(super::entry_after_back(true,true,picked),None);
            assert_eq!(super::entry_after_back(false,false,picked),None);
            assert_eq!(super::entry_after_back(false,true,picked),picked);
        }
    }

    #[test]
    fn w105_detail_recent_playtime_preserves_exact_minutes_and_official_token() {
        // Source: official #Playtime_TwoWeeks_Minutes; not generic rounded hours.
        crate::builtin::with_language(i18n::Lang::SimplifiedChinese, || {
            assert_eq!(recent_playtime_minutes(115), "最近游戏时间：115 分钟");
            assert_eq!(recent_playtime_minutes(0), "最近游戏时间：0 分钟");
        });
        crate::builtin::with_language(i18n::Lang::English, || {
            assert_eq!(recent_playtime_minutes(115), "115 mins played recently");
        });
    }

    #[test]
    fn w105_detail_activity_heading_omits_only_current_local_year() {
        let date=1_797_379_200; // local 2026-12-16
        let now=date+3*86_400;
        let previous=1_767_225_599; // local 2025-12-31 23:59:59
        let next_year=previous+1+365*86_400;
        assert_eq!(ui::calendar_date(date),(2026,12,16));
        assert_eq!(ui::calendar_date(next_year),(2027,1,1));
        crate::builtin::with_language(i18n::Lang::SimplifiedChinese, || {
            assert_eq!(activity_calendar_date(date,Some(now)),"12月16日");
            assert_eq!(activity_calendar_date(previous,Some(now)),"2025年12月31日");
            assert_eq!(activity_calendar_date(date,Some(next_year)),"2026年12月16日");
            assert_eq!(activity_calendar_date(date,None),"2026年12月16日");
        });
        crate::builtin::with_language(i18n::Lang::English, || {
            assert_eq!(activity_calendar_date(date,Some(now)),"16 Dec");
            assert_eq!(activity_calendar_date(previous,Some(now)),"31 Dec 2025");
        });
    }

    #[test]
    fn w107_activity_media_and_announcement_titles_have_no_inline_game() {
        use model::detail_social::AppUserNewsKind::*;
        for (lang, screenshot, video, announcement) in [
            (i18n::Lang::English, "shared a screenshot", "shared a video", "Game Update"),
            (i18n::Lang::SimplifiedChinese, "分享了 1 张截图", "分享了 1 个视频", "游戏更新"),
        ] {
            crate::builtin::with_language(lang, || {
                for (kind, action) in [(PostedScreenshot, screenshot), (PostedVideo, video),
                                       (PostedAnnouncement, announcement)] {
                    assert_eq!(activity_row_title(&kind, "TUNIC fan", "TUNIC", 1),
                               (format!("TUNIC fan {action}"), None));
                }
            });
        }
    }

    #[test]
    fn w105_detail_activity_icon_is_inline_at_localized_game_argument() {
        use model::detail_social::AppUserNewsKind::*;
        crate::builtin::with_language(i18n::Lang::English, || {
            let (title,at)=activity_row_title(&PlayedGameFirstTime,"TUNIC fan","TUNIC",1);
            let at=at.expect("official game parameter");
            assert_eq!(&title[..at],"TUNIC fan played ");
            assert!(title[at..].starts_with("TUNIC"));
            assert_eq!(activity_row_title(&UserStatus("TUNIC".into()),"TUNIC fan","TUNIC",1).1,None);
        });
        // 20 CSS px at the text prefix, not at the opposite edge of a wider card.
        let a=inline_activity_icon_rect(40.0,600.0,100.0,80.0,1.0).unwrap();
        let b=inline_activity_icon_rect(40.0,800.0,100.0,80.0,1.0).unwrap();
        assert_eq!(a,b);
        assert_eq!((a.left(),a.width(),a.height()),(124.0,20.0,20.0));
        assert!(inline_activity_icon_rect(40.0,150.0,100.0,80.0,1.0).is_none());
    }

    #[test]
    fn w108_detail_family_band_and_inline_art_match_dom_in_css_and_physical_pixels() {
        let close = |a: f32, b: f32| assert!((a-b).abs() < 0.02, "{a} != {b}");
        for s in [1.0, 1.42] {
            let origin = pos2(23.0, 17.0);
            let viewport = Rect::from_min_size(origin, vec2(1353.5*s, 761.5*s));
            let view = Rect::from_min_max(pos2(viewport.left(), viewport.top()+40.0*s), viewport.max);
            let layout = detail_hero_layout_golden(view, view.top(), 40.0*s, false, false, s, 1.0);
            let note = detail_family_note_rect(view, layout.play_btn_rect, s);
            close(note.left()-origin.x, 38.0*s);
            close(note.top()-origin.y, 422.5*s);
            close(note.width(), 1277.5*s);
            close(note.height(), 48.0*s);
            close(note.center().y-origin.y, 446.5*s);

            let flow_top = (layout.action_row_rect.bottom()+4.0*s).max(note.bottom()+16.0*s);
            let flow = super::super::tab_band_paint::detail_tab_flow(view.left(), flow_top, view.width(), s);
            let natural = super::super::tab_band_paint::detail_stock_tab_band(flow, s);
            close(natural.top()-note.bottom(), 16.0*s);
            close(natural.height(), 58.0*s);
            let first_row = detail_activity_body_area(flow, s);
            close(first_row.top()-natural.bottom(), 8.0*s);
            let scroll = natural.top()-view.top()+1.0*s;
            let (pinned, body_clip) = gap2_strip_and_clip(natural.translate(vec2(0.0,-scroll)), view, view, true);
            close(pinned.top(), view.top());
            close(pinned.center().y-17.0*s-origin.y, 52.0*s);
            close(pinned.center().y+17.0*s-origin.y, 86.0*s);
            close(body_clip.top(), pinned.bottom());
            assert!(first_row.top()-scroll > body_clip.top());

            let icon = inline_activity_icon_rect(40.0*s, 600.0*s, 100.0*s, 80.0*s, s).unwrap();
            close(icon.width(), 20.0*s);
            close(icon.height(), 20.0*s);
            close(icon.center().y, 100.0*s);
            if s > 1.0 { assert_eq!(icon.width().round(), 28.0); }
        }
    }

    #[test]
    fn w12_activity_unrequested_pending_empty_and_failed_are_distinct_per_app_and_language() {
        let mut s = client::State::default();
        let keys = [(1_u32, "english"), (1, "schinese"), (2, "english")];
        let current = |state: &client::State, index: usize| activity_read_state(state, keys[index].0, keys[index].1);
        assert_eq!(current(&s, 0), DetailRead::NotRequested);
        s.app_user_news.insert((keys[0].0, keys[0].1.into()), None);
        s.app_user_news.insert((keys[1].0, keys[1].1.into()), Some(Ok(Vec::new())));
        s.app_user_news.insert((keys[2].0, keys[2].1.into()), Some(Err("fixture only".into())));
        assert_eq!(current(&s, 0), DetailRead::InFlight);
        assert_eq!(current(&s, 1), DetailRead::Empty);
        assert_eq!(current(&s, 2), DetailRead::Failed);
    }

    #[test]
    fn w42_activity_retry_requires_a_fresh_visible_intent_at_both_scales() {
        let app = 42;
        let row = detail_activity_retry_id(app);
        let a = Id::new(("w42-activity-fixture", 1));
        let b = Id::new(("w42-activity-fixture", 2));
        for scale in [1.0, 1.5] {
            let ctx = egui::Context::default();
            let mut textures = crate::test_textures::FrameTextures::default();
            ctx.options_mut(|o| o.max_passes = 1.try_into().unwrap());
            ui::install_fonts(&ctx);
            paint::set_reduced_motion_ctx(&ctx, true);
            let screen = Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 720.0));
            let area = Rect::from_min_size(pos2(30.0, 100.0), vec2(900.0, 1.0));
            let shown = Rect::from_min_max(pos2(0.0, 90.0), screen.max);
            let partly_clipped = Rect::from_min_max(pos2(0.0, 107.0), screen.max);
            let hidden = Rect::from_min_max(pos2(0.0, 300.0), screen.max);
            let mut bp = BigPicture::default();
            let mut frame = |read, retry, clip, interactive, press, events| {
                let mut accepted = None;
                let mut out = ctx.run_ui(egui::RawInput {
                    screen_rect: Some(screen), focused: true, events, ..Default::default()
                }, |ui| {
                    ui.set_clip_rect(clip);
                    bp.focus.current = Some(row);
                    bp.focus.by_pointer = false;
                    bp.recording_fresh_a = press;
                    bp.focus.begin(ui, None, press);
                    accepted = draw_detail_activity_receipt(&mut bp, ui, area, clip, app,
                        Some(ActivityReadView { read, retry }), scale, interactive).1;
                    assert_eq!(bp.focus.exists(row), read == DetailRead::Failed && retry.is_some());
                });
                textures.finish(&mut out);
                accepted
            };
            let failed = DetailRead::Failed;
            assert_eq!(frame(failed, Some(a), shown, true, false, vec![]), None);
            assert_eq!(frame(failed, Some(a), partly_clipped, true, true, vec![]), None);
            assert_eq!(frame(failed, Some(a), hidden, true, true, vec![]), None);
            assert_eq!(frame(failed, Some(a), shown, true, true, vec![]), None);
            assert_eq!(frame(failed, Some(a), shown, true, false, vec![]), None);
            assert_eq!(frame(failed, Some(a), shown, true, true, vec![]), Some(a));
            assert_eq!(frame(DetailRead::InFlight, None, shown, true, true, vec![]), None);
            assert_eq!(frame(DetailRead::Empty, None, shown, true, true, vec![]), None);
            assert_eq!(frame(failed, Some(a), shown, false, true, vec![]), None);
            assert_eq!(frame(failed, Some(a), shown, true, false, vec![]), None);
            let at = pos2(100.0, 111.0);
            let button = |pressed| egui::Event::PointerButton {
                pos: at, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE,
            };
            assert_eq!(frame(failed, Some(a), shown, true, false,
                vec![egui::Event::PointerMoved(at), button(true)]), None);
            assert_eq!(frame(failed, Some(b), shown, true, false, vec![button(false)]), None);
            assert_eq!(frame(failed, Some(b), shown, true, false, vec![button(true)]), None);
            assert_eq!(frame(failed, Some(b), shown, true, false, vec![button(false)]), Some(b));
        }
    }

    #[test]
    fn w52_friends_gameplay_retry_only_rearms_current_failed_app() {
        use client::{Command, Event, Link};
        use model::detail_social::{FriendGameplay, FriendsGameplayInfo};
        let mut state = client::State::default();
        state.phase = client::state::Phase::LoggedIn;
        state.link = Link::Online;
        state.steam_id = 101;
        state.account = "synthetic-viewer".into();
        state.launch_epoch = 7;
        let mut model = sample_game_model(DetailTab::Activity);
        let app = model.app_id;
        let other = app + 1;
        let news = (app, detail_language().to_owned());
        let mut bp = BigPicture::default();
        bp.tab = crate::bigpicture::Tab::Library;
        bp.open(Page::Game(app), 1.0);
        bp.steam_detail_tab = DetailTab::Activity;
        let epoch = 3;

        assert_eq!(re5_social(&state, app).friends_read.unwrap().read, DetailRead::NotRequested);
        state.friends_gameplay.insert(app, None);
        assert_eq!(re5_social(&state, app).friends_read.unwrap().read, DetailRead::InFlight);
        state.friends_gameplay.insert(app, Some(Ok(FriendsGameplayInfo::default())));
        assert_eq!(re5_social(&state, app).friends_read.unwrap().read, DetailRead::Empty);
        state.apply(&Event::DetailFriendsGameplay { owner: 101, app_id: app,
            result: Err("synthetic gameplay error".into()) });
        state.friends_gameplay.insert(other, Some(Err("independent game".into())));
        state.app_user_news.insert(news.clone(), Some(Err("independent news".into())));
        assert_eq!(re5_social(&state, app).friends_read.unwrap().read, DetailRead::Failed);
        let bound = detail_friends_retry_binding(&bp, &state, &model, false, epoch).unwrap();
        assert_ne!(detail_friends_retry_id(app), detail_activity_retry_id(app));
        assert!(retry_detail_friends_gameplay(&bp, &mut state, &model, /* demo */ true, epoch, bound).is_none());
        assert!(retry_detail_friends_gameplay(&bp, &mut state, &model, false, epoch + 1, bound).is_none());
        state.launch_epoch = 8;
        assert!(retry_detail_friends_gameplay(&bp, &mut state, &model, false, epoch, bound).is_none());
        state.launch_epoch = 7;
        bp.steam_detail_tab = DetailTab::YourStuff;
        assert!(retry_detail_friends_gameplay(&bp, &mut state, &model, false, epoch, bound).is_none());
        bp.steam_detail_tab = DetailTab::Activity;
        model.app_id = other;
        assert!(retry_detail_friends_gameplay(&bp, &mut state, &model, false, epoch, bound).is_none());
        model.app_id = app;
        let old_visit = bp.page_focus_epoch;
        bp.page_focus_epoch = old_visit + 1;
        assert!(retry_detail_friends_gameplay(&bp, &mut state, &model, false, epoch, bound).is_none());
        bp.page_focus_epoch = old_visit;
        assert!(matches!(retry_detail_friends_gameplay(&bp, &mut state, &model, false, epoch, bound),
            Some(Command::LoadFriendsGameplayInfo { app_id }) if app_id == app));
        assert_eq!(friends_gameplay_read_state(&state, app), DetailRead::InFlight);
        assert_eq!(friends_gameplay_read_state(&state, other), DetailRead::Failed);
        assert_eq!(activity_read_state(&state, app, detail_language()), DetailRead::Failed);
        assert!(retry_detail_friends_gameplay(&bp, &mut state, &model, false, epoch, bound).is_none());
        assert!(state.request_detail_social(app, detail_language()).is_empty());

        state.friends.insert(201, model::Relationship::Friend);
        state.personas.insert(201, model::Persona { steam_id: 201, name: "Synthetic friend".into(), ..Default::default() });
        state.apply(&Event::DetailFriendsGameplay { owner: 101, app_id: app, result: Ok(FriendsGameplayInfo {
            played_ever: vec![FriendGameplay { steam_id: 201, minutes_played: 0, minutes_played_forever: 120 }],
            ..Default::default()
        }) });
        let social = re5_social(&state, app);
        assert_eq!(social.friends_read.unwrap().read, DetailRead::Ready);
        assert_eq!(social.previous.len(), 1); // real M15A gameplay group resumes
        assert_eq!(social.previous[0].steam_id, 201);
        assert!(retry_detail_friends_gameplay(&bp, &mut state, &model, false, epoch, bound).is_none());

        state.apply(&Event::Link(Link::Offline));
        assert!(re5_social(&state, app).friends_read.is_none());
        assert!(retry_detail_friends_gameplay(&bp, &mut state, &model, false, epoch, bound).is_none());
        state.apply(&Event::Link(Link::Online));
        state.apply(&Event::LoggedIn { steam_id: 102, account: "other-synthetic-viewer".into() });
        state.launch_epoch = 8;
        state.apply(&Event::DetailFriendsGameplay { owner: 101, app_id: app,
            result: Err("late previous owner".into()) });
        assert_eq!(friends_gameplay_read_state(&state, app), DetailRead::NotRequested);
        state.apply(&Event::DetailFriendsGameplay { owner: 102, app_id: app,
            result: Err("new owner failure".into()) });
        let next = detail_friends_retry_binding(&bp, &state, &model, false, epoch + 1).unwrap();
        assert_ne!(next, bound);
        assert!(retry_detail_friends_gameplay(&bp, &mut state, &model, false, epoch + 1, bound).is_none());
        assert_eq!(friends_gameplay_read_state(&state, app), DetailRead::Failed);
        assert!(matches!(retry_detail_friends_gameplay(&bp, &mut state, &model, false, epoch + 1, next),
            Some(Command::LoadFriendsGameplayInfo { app_id }) if app_id == app));
    }

    #[test]
    fn w52_friends_gameplay_retry_visible_gesture_and_dynamic_read_are_independent() {
        let mut model = sample_game_model(DetailTab::Activity);
        model.friends_playing.clear();
        model.activities.clear();
        model.full_game = None;
        model.has_community_news_page = false;
        let app = model.app_id;
        let row = detail_friends_retry_id(app);
        let old = Id::new(("fixture-friends-retry", 1));
        let next = Id::new(("fixture-friends-retry", 2));
        for scale in [1.0_f32, 1.5] {
            let ctx = egui::Context::default();
            let mut textures = crate::test_textures::FrameTextures::default();
            ctx.options_mut(|o| o.max_passes = 1.try_into().unwrap());
            ui::install_fonts(&ctx);
            paint::set_reduced_motion_ctx(&ctx, true);
            let screen = Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 720.0));
            let area = Rect::from_min_size(pos2(30.0, 100.0), vec2(900.0, 1.0));
            let shown = Rect::from_min_max(pos2(0.0, 90.0), screen.max);
            let clipped = Rect::from_min_max(pos2(0.0, 107.0), screen.max);
            let hidden = Rect::from_min_max(pos2(0.0, 300.0), screen.max);
            let mut bp = BigPicture::default();
            let mut frame = |read, retry, clip, interactive, press, events| {
                let mut aux = None;
                let mut out = ctx.run_ui(egui::RawInput {
                    screen_rect: Some(screen), focused: true, events, ..Default::default()
                }, |ui| {
                    ui.set_clip_rect(clip);
                    bp.focus.current = Some(row);
                    bp.focus.by_pointer = false;
                    bp.recording_fresh_a = press;
                    bp.focus.begin(ui, None, press);
                    let social = Re5Social { friends_read: Some(ActivityReadView { read, retry }),
                        ..Default::default() };
                    let (_, action) = draw_activity_tab_observed(&mut bp, ui, area, clip, &model,
                        scale, false, true, Some(&social), None, false,
                        DetailNavView { interactive, ..Default::default() }, &mut aux);
                    assert!(action.is_none());
                    assert_eq!(bp.focus.exists(row), read == DetailRead::Failed && retry.is_some());
                    assert!(!bp.focus.exists(detail_activity_retry_id(app)));
                });
                textures.finish(&mut out);
                aux
            };
            let failed = DetailRead::Failed;
            let intent = |id| Some(DetailAuxiliary::RetryFriendsGameplay(id));
            assert_eq!(frame(failed, Some(old), shown, true, false, vec![]), None);
            assert_eq!(frame(failed, Some(old), clipped, true, true, vec![]), None);
            assert_eq!(frame(failed, Some(old), hidden, true, true, vec![]), None);
            assert_eq!(frame(failed, Some(old), shown, true, true, vec![]), None);
            assert_eq!(frame(failed, Some(old), shown, true, false, vec![]), None);
            assert_eq!(frame(failed, Some(old), shown, true, true, vec![]), intent(old));
            assert_eq!(frame(DetailRead::InFlight, None, shown, true, true, vec![]), None);
            assert_eq!(frame(DetailRead::Ready, None, shown, true, true, vec![]), None);
            assert_eq!(frame(DetailRead::Empty, None, shown, true, true, vec![]), None);
            assert_eq!(frame(failed, Some(old), shown, false, true, vec![]), None);
            assert_eq!(frame(failed, Some(old), shown, true, false, vec![]), None);
            let at = pos2(100.0, 111.0);
            let button = |pressed| egui::Event::PointerButton {
                pos: at, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE,
            };
            assert_eq!(frame(failed, Some(old), shown, true, false,
                vec![egui::Event::PointerMoved(at), button(true)]), None);
            assert_eq!(frame(failed, Some(next), shown, true, false, vec![button(false)]), None);
            assert_eq!(frame(failed, Some(next), shown, true, false, vec![button(true)]), None);
            assert_eq!(frame(failed, Some(next), shown, true, false, vec![button(false)]), intent(next));
        }
    }

    #[test]
    fn w12_family_remedy_only_intercepts_the_launch_actions() {
        let review = FamilyDetail { source: String::new(), occupancy: String::new(),
            remedy: Some(FamilyRemedy::ReviewCopies), needs_family: true, review_available: true };
        for cta in [PrimaryCtaKind::Play, PrimaryCtaKind::Install, PrimaryCtaKind::Update] {
            assert_eq!(family_primary_remedy(&cta, Some(&review)), Some(FamilyRemedy::ReviewCopies));
            assert_eq!(family_primary_remedy(&cta, None), None);
        }
    }

    #[test]
    fn re5_detail_social_uses_only_real_viewer_scoped_friend_data() {
        use model::detail_social::{AppUserNewsEvent,AppUserNewsKind,FriendGameplay,FriendsGameplayInfo};
        let mut state=client::State::default();
        state.phase=client::state::Phase::LoggedIn;state.account="fixture-owner".into();state.steam_id=100;state.link=client::Link::Online;
        let app_id=12;
        for (id,presence,relationship) in [(2,model::PersonaState::Online,model::Relationship::Friend),
            (3,model::PersonaState::Offline,model::Relationship::Friend),(4,model::PersonaState::Invisible,model::Relationship::Friend),
            (5,model::PersonaState::Online,model::Relationship::Friend),(6,model::PersonaState::Online,model::Relationship::Blocked),
            (7,model::PersonaState::Offline,model::Relationship::Friend)] {
            state.friends.insert(id,relationship);
            state.personas.insert(id,model::Persona{steam_id:id,name:format!("Friend {id}"),state:presence,..Default::default()});
        }
        let f=|id,mins|FriendGameplay{steam_id:id,minutes_played:mins,minutes_played_forever:120};
        assert!(re5_social(&state,app_id).recent.is_empty());
        state.friends_gameplay.insert(app_id,Some(Ok(FriendsGameplayInfo{in_game:vec![f(5,20)],played_recently:vec![f(2,18),f(4,12),f(5,20),f(6,22)],played_ever:vec![f(3,0),f(4,12)],in_wishlist:vec![f(7,0),f(6,0)],..Default::default()})));
        let n=|actor,app_id,kind|AppUserNewsEvent{actor,app_id,time:1700000000,kind};
        state.app_user_news.insert((app_id,detail_language().to_owned()),Some(Ok(vec![
            n(4,app_id,AppUserNewsKind::PlayedGameFirstTime),
            n(6,app_id,AppUserNewsKind::PostedScreenshot), // blocked actor
            n(2,99,AppUserNewsKind::PostedVideo),         // other app
            n(98,app_id,AppUserNewsKind::PostedAnnouncement), // not friend or viewer
        ])));
        let result=re5_social(&state,app_id);
        // This fixture has raw cached friends and an API in_game row, but no
        // authenticated current CM playing receipt. Do not present that row live.
        assert!(result.in_game.is_empty());
        // Its separate recent history is real and remains visible, deduplicated
        // from the previous group, ordered by real minutes as before.
        assert_eq!(result.recent.len(),3);
        assert_eq!(result.recent[0].recent_minutes,20);
        assert_eq!(result.recent[1].recent_minutes,18);
        assert_eq!(result.previous[0].name,"Friend 3");assert_eq!(result.wishlist[0].name,"Friend 7");
        assert_eq!(result.activity.len(),1);assert!(result.activity[0].item.title.contains("Friend 4"));
        state.account="demo".into();let unavailable=re5_social(&state,app_id);
        assert!(unavailable.in_game.is_empty() && unavailable.recent.is_empty() && unavailable.previous.is_empty() && unavailable.wishlist.is_empty() && unavailable.activity.is_empty());
    }


    #[test]
    fn w52_re5_live_friends_projection_keeps_attested_playing_and_dedups_only_peer() {
        // Positive row mapping for the State::friends_playing output.
        // The client regression exercises the actual scoped State receipt.
        let first = model::Persona { steam_id: 5, name: "Same name".into(),
            nickname: Some("Alias".into()), ..Default::default() };
        let second = model::Persona { steam_id: 6, name: "Alias".into(), ..Default::default() };
        let (rows, seen) = re5_live_friend_rows([&first, &first, &second]);
        assert_eq!(rows.len(), 2);
        assert_eq!(seen, std::collections::HashSet::from([5,6]));
        assert_eq!(rows[0].name, "Alias");
        assert_eq!(rows[1].name, "Alias");
        assert!(rows.iter().all(|row| row.in_game_now));
        let (empty, seen) = re5_live_friend_rows(std::iter::empty());
        assert!(empty.is_empty() && seen.is_empty());
    }

    #[test]
    fn w26_activity_targets_keep_actor_and_event_when_same_names_reorder() {
        let mut state = client::State::default();
        state.phase = client::state::Phase::LoggedIn;
        state.account = "viewer".into();
        state.steam_id = 100;
        state.link = client::Link::Online;
        for actor in [2, 3] {
            state.friends.insert(actor, model::Relationship::Friend);
            state.personas.insert(actor, model::Persona { steam_id: actor, name: "Same name".into(), ..Default::default() });
        }
        let feed = (12, detail_language().to_owned());
        let event = |actor, kind| AppUserNewsEvent { actor, app_id: 12, time: 99, kind };
        let a = event(2, AppUserNewsKind::UserStatus("A".into()));
        let b = event(3, AppUserNewsKind::UserStatus("B".into()));
        let another_a = event(2, AppUserNewsKind::UserStatus("Another".into()));
        let first = DetailActivityTarget::from_event(&a);
        assert_ne!(first, DetailActivityTarget::from_event(&b));
        assert_ne!(first, DetailActivityTarget::from_event(&another_a));
        state.app_user_news.insert(feed.clone(), Some(Ok(vec![a.clone(), b.clone(), a.clone()])));
        assert_eq!(detail_visible_activity(&state, 12).count(), 2);
        state.app_user_news.insert(feed, Some(Ok(vec![b, a])));
        assert_eq!(detail_visible_activity(&state, 12).nth(1).unwrap().0, first);
        state.friends.insert(2, model::Relationship::Blocked);
        assert!(!detail_visible_activity(&state, 12).any(|(target, _, _)| target == first));
    }

    #[test]
    fn w26_activity_a_requires_visible_fresh_visit_and_b_keeps_opener() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let mut bp = BigPicture::new(&ctx);
        bp.open(Page::Game(12), 1.0);
        let mut intent = DetailNavIntent {
            scope: DetailNavScope { owner: 100, epoch: 8, app: 12, visit: bp.page_focus_epoch,
                arrived: bp.page_since.to_bits(), tab: DetailTab::Activity, language: detail_language() },
            target: DetailNavTarget::Activity(DetailActivityTarget { actor: 9, event: Id::new("fixture-event") }),
        };
        let view = Rect::from_min_size(Pos2::ZERO, vec2(900.0, 600.0));
        let row = Rect::from_min_size(pos2(100.0, 140.0), vec2(500.0, 52.0));
        let focus = intent.scope.focus_id(intent.target);
        bp.focus.current = Some(focus);
        let mut tick = |bp: &mut BigPicture, intent, rect, press| {
            let mut accepted = false;
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(view), ..Default::default() }, |ui| {
                bp.focus.begin(ui, None, press);
                accepted = detail_nav_row(bp, ui, intent, rect, view, true).1;
            });
            textures.finish(&mut out);
            accepted
        };
        assert!(!tick(&mut bp, intent, row, false));
        assert!(!tick(&mut bp, intent, row.translate(vec2(0.0, 900.0)), true));
        assert!(!tick(&mut bp, intent, row, true), "first visible frame cannot replay A");
        assert!(tick(&mut bp, intent, row, true));
        bp.open(Page::Profile(9), 2.0);
        bp.back(3.0);
        assert_eq!(bp.page(), Page::Game(12));
        assert_eq!(bp.focus.current, Some(focus));
        intent.scope.visit = bp.page_focus_epoch;
        intent.scope.arrived = bp.page_since.to_bits();
        assert!(!tick(&mut bp, intent, row, true), "B cannot replay the previous visit's witness");
        assert!(tick(&mut bp, intent, row, true));

        let cards = DetailNavIntent {
            scope: DetailNavScope { tab: DetailTab::YourStuff, ..intent.scope },
            target: DetailNavTarget::Cards,
        };
        let card_focus = cards.scope.focus_id(cards.target);
        bp.focus.current = Some(card_focus);
        bp.open(Page::ProfileCards(100, 12, false), 4.0);
        bp.back(5.0);
        assert_eq!(bp.page(), Page::Game(12));
        assert_eq!(bp.focus.current, Some(card_focus));

        let dlc = DetailNavIntent {
            scope: DetailNavScope { tab: DetailTab::YourStuff, ..intent.scope },
            target: DetailNavTarget::Dlc,
        };
        let dlc_focus = dlc.scope.focus_id(dlc.target);
        assert_ne!(dlc_focus, card_focus);
        bp.focus.current = Some(dlc_focus);
        bp.manage.property_tab = super::super::game_menus::GamePropertiesTab::Dlc;
        bp.open(Page::GameManage(12), 6.0);
        bp.back(7.0);
        assert_eq!(bp.page(), Page::Game(12));
        assert_eq!(bp.focus.current, Some(dlc_focus));
    }

    #[test]
    fn w103_detail_reads_deduplicate_and_retire_on_account_or_transport_change() {
        use client::{Command,Event,Link};
        let mut state=client::State::default();
        assert!(state.request_detail_social(12,"schinese").is_empty());
        state.apply(&Event::LoggedIn{steam_id:100,account:"fixture".into()});
        state.apply(&Event::LaunchEpoch { owner: 100, epoch: 1 });
        let first=state.request_detail_social(12,"schinese");
        assert!(matches!(first.as_slice(),[Command::LoadFriendsGameplayInfo{app_id:12},Command::LoadAppUserNews{app_id:12,language,..}] if language=="schinese"));
        assert!(state.request_detail_social(12,"schinese").is_empty());
        assert!(matches!(state.request_detail_social(12,"french").as_slice(),[Command::LoadAppUserNews{app_id:12,language,..}] if language=="french"));
        state.apply(&Event::Link(Link::Offline));
        state.apply(&Event::DetailFriendsGameplay{owner:100,app_id:12,result:Ok(Default::default())});
        assert!(!state.friends_gameplay.contains_key(&12));
        state.apply(&Event::LaunchEpoch { owner: 100, epoch: 2 });
        state.apply(&Event::Link(Link::Online));
        assert_eq!(state.request_detail_social(12,"schinese").len(),2);
        state.apply(&Event::LoggedIn{steam_id:101,account:"another".into()});
        state.apply(&Event::LaunchEpoch { owner: 101, epoch: 3 });
        state.apply(&Event::DetailFriendsGameplay{owner:100,app_id:12,result:Ok(Default::default())});
        assert!(!state.friends_gameplay.contains_key(&12));
        assert_eq!(state.request_detail_social(12,"schinese").len(),2);
    }

    fn status_fixture(app_id: Option<AppId>) -> StatusScope {
        StatusScope {owner:100,login:2,app_id,visit:3,language:"schinese"}
    }
    #[test]
    fn ui_w31_status_oversized_physical_paste_survives_review_and_recovers() {
        use crate::bigpicture::osk::{edit_physical, OskState};
        let mut draft = DetailStatusDraft::new(status_fixture(Some(12)), 1);
        let mut keyboard = OskState::default();
        let ctx = egui::Context::default();
        let paste = "界".repeat(1001);
        keyboard.sync_target(status_editor_id(12), &draft.text);
        ctx.input_mut(|i| i.events = vec![egui::Event::Paste(paste.clone())]);
        assert!(edit_physical(&mut keyboard, &mut draft.text, &ctx, false, false, true));
        assert!(!draft.finish_edit() && draft.editing && draft.text == paste);
        ctx.input_mut(|i| i.events = vec![egui::Event::Key {
            key: egui::Key::Backspace, physical_key: None, pressed: true, repeat: false, modifiers: egui::Modifiers::NONE,
        }]);
        assert!(edit_physical(&mut keyboard, &mut draft.text, &ctx, false, false, true));
        assert!(draft.finish_edit() && draft.can_confirm() && draft.submission_len() == 1000);
    }

    #[test]
    fn ui_w31_status_review_and_scope_exclude_old_ticket_new_edit_and_unknown() {
        let scope = status_fixture(None);
        let mut d = DetailStatusDraft::new(scope, 7);
        assert!(!d.finish_edit());
        d.text = "  fixture 界  ".into();
        assert!(!d.can_confirm() && d.finish_edit() && d.can_confirm());
        let old = StatusIntent {scope,serial:7,revision:0,action:StatusAction::Confirm};
        assert!(!d.matches(old));
        assert!(!d.matches(StatusIntent {scope:status_fixture(Some(12)),revision:d.revision,..old}));
        let ticket = client::StatusPostTicket {owner:100,launch_epoch:2,app_id:None,language:"schinese".into(),attempt:91};
        d.submitted = Some(d.text.clone());
        d.feedback = StatusFeedback::Sending;
        assert!(!d.can_confirm() && d.receipt_matches(scope,&ticket,&ticket));
        assert!(!d.receipt_matches(StatusScope{login:4,..scope},&ticket,&ticket));
        assert!(!d.receipt_matches(StatusScope{owner:101,..scope},&ticket,&ticket));
        assert!(!d.receipt_matches(StatusScope{visit:4,..scope},&ticket,&ticket));
        assert!(!d.receipt_matches(StatusScope{language:"english",..scope},&ticket,&ticket));
        assert!(!d.receipt_matches(scope,&ticket,&client::StatusPostTicket{attempt:92,..ticket.clone()}));
        d.text.push('x');
        assert!(!d.receipt_matches(scope,&ticket,&ticket));
        d.mark_unknown();
        assert!(!d.can_confirm() && d.feedback == StatusFeedback::Unknown && d.text.ends_with('x'));
        assert!(!DetailStatusDraft::new(status_fixture(Some(0)),8).valid());
    }
    #[test]
    fn ui_w31_status_cancel_review_and_new_draft_never_reuse_confirm_gesture() {
        let scope = status_fixture(Some(12));
        let mut bp = BigPicture::default();
        let mut d = DetailStatusDraft::new(scope,10);
        d.text = "fixture".into();
        assert!(d.finish_edit());
        let old = StatusIntent{scope,serial:10,revision:d.revision,action:StatusAction::Confirm};
        assert!(d.matches(old));
        bp.detail_status = Some(d);
        assert!(bp.cancel_status_draft());
        assert!(bp.detail_status.is_none());
        assert_eq!(bp.focus.current,Some(status_editor_id(12)));
        let mut new = DetailStatusDraft::new(scope,11);
        new.text = "fixture".into();
        assert!(new.finish_edit() && !new.matches(old));
        new.feedback = StatusFeedback::Sending;
        bp.detail_status=Some(new);
        assert!(bp.cancel_status_draft());
        assert!(bp.detail_status.as_ref().is_some_and(|d|d.feedback==StatusFeedback::Unknown && !d.can_confirm()));
    }

    #[test]
    fn w52_hidden_offline_status_back_does_not_consume_or_discard_and_reconnect_needs_fresh_review() {
        let scope=status_fixture(Some(12));
        let mut bp=BigPicture::default();
        bp.stack.push(Page::Game(12));
        bp.page_focus_epoch=scope.visit;
        bp.steam_detail_tab=DetailTab::Activity;
        assert!(bp.open_status_draft(scope));
        let draft=bp.detail_status.as_mut().unwrap();
        draft.text="synthetic unsent draft".into();
        assert!(draft.finish_edit() && draft.can_confirm());
        let old=StatusIntent {scope,serial:draft.serial,revision:draft.revision,action:StatusAction::Confirm};
        assert!(draft.suspend_for_disconnect());
        let hidden_revision=draft.revision;
        assert!(!draft.can_confirm() && !draft.matches(old));
        for link in [client::Link::Reconnecting {attempt:1,retry_in:0},client::Link::Offline] {
            // Even though the authenticated source and visit remain current,
            // the actual offline painter has no action scope.
            assert!(!bp.back_status_draft(Some(scope),link));
            let d=bp.detail_status.as_mut().unwrap();
            assert!(!d.suspend_for_disconnect());
            assert_eq!(d.revision,hidden_revision);
            assert_eq!(d.text,"synthetic unsent draft");
            assert!(!d.can_confirm());
            let ctx=egui::Context::default();
            let mut textures = crate::test_textures::FrameTextures::default();
            ui::install_fonts(&ctx);
            let screen=Rect::from_min_size(Pos2::ZERO,vec2(960.0,720.0));
            let mut out = ctx.run_ui(egui::RawInput{screen_rect:Some(screen),..Default::default()},|ui|{
                bp.focus.begin(ui,None,false);
                draw_status_composer(&mut bp,ui,Rect::from_min_size(pos2(16.0,20.0),vec2(480.0,1.0)),
                    screen,Some(12),None,"Fixture",1.25);
                assert!(!bp.focus.exists(Id::unique(("status-confirm",Some(12u32)))));
                assert!(!bp.focus.exists(Id::unique(("status-discard",Some(12u32)))));
                assert!(bp.status_intent.is_none());
            });
            textures.finish(&mut out);
        }
        // Reconnect in the same visit: text remains, and no old approval.
        let d=bp.detail_status.as_mut().unwrap();
        assert!(d.take_reviewed_text(old).is_none());
        let edit=StatusIntent {scope,serial:d.serial,revision:d.revision,action:StatusAction::Edit};
        assert!(d.start_edit(edit) && d.finish_edit() && d.can_confirm());
        // A normal B on a visible draft closes the editor without an implicit
        // Discard; the same-source opener may restore it with a fresh serial.
        assert!(bp.back_status_draft(Some(scope),client::Link::Online));
        assert!(bp.detail_status.is_none());
        assert!(bp.open_status_draft(scope));
        let d=bp.detail_status.as_ref().unwrap();
        assert_eq!(d.text,"synthetic unsent draft");
        assert!(!d.matches(old) && !d.can_confirm());
        // Explicit Discard remains intentionally destructive to the local draft.
        assert!(bp.cancel_status_draft());
        assert!(bp.open_status_draft(scope));
        assert!(bp.detail_status.as_ref().unwrap().text.is_empty());
    }

    #[test]
    fn w52_hidden_sending_draft_back_routes_real_navigation_and_preserves_unknown_lock() {
        use crate::bigpicture::Tab;
        let scope=status_fixture(Some(12));
        let mut bp=BigPicture::default();
        bp.tab=Tab::Library;
        bp.stack.push(Page::Game(12));
        bp.page_focus_epoch=scope.visit;
        bp.steam_detail_tab=DetailTab::Activity;
        assert!(bp.open_status_draft(scope));
        let d=bp.detail_status.as_mut().unwrap();
        d.text="synthetic uncertain draft".into();
        assert!(d.finish_edit());
        d.feedback=StatusFeedback::Sending;
        d.submitted=Some(d.text.clone());
        assert!(d.suspend_for_disconnect());
        assert_eq!(d.feedback,StatusFeedback::Unknown);
        assert!(!d.can_confirm());
        assert!(!bp.back_status_draft(Some(scope),client::Link::Offline));
        assert!(!bp.back_status_draft(Some(StatusScope {visit:scope.visit+1,..scope}),client::Link::Online));
        assert_eq!(bp.page(),Page::Game(12));
        // This is the real existing page Back path, not a mock cancellation.
        bp.back(2.0);
        assert_eq!(bp.page(),Page::Tab(Tab::Library));
        assert!(bp.detail_status.is_none());
        let revisit=StatusScope {visit:bp.page_focus_epoch+1,..scope};
        assert!(bp.open_status_draft(revisit));
        let d=bp.detail_status.as_mut().unwrap();
        assert_eq!(d.text,"synthetic uncertain draft");
        assert_eq!(d.feedback,StatusFeedback::Unknown);
        assert!(!d.start_edit(StatusIntent {scope:revisit,serial:d.serial,revision:d.revision,action:StatusAction::Edit}));
        assert!(!d.can_confirm());
        assert!(bp.back_status_draft(Some(revisit),client::Link::Online));
        assert!(bp.open_status_draft(revisit));
        assert_eq!(bp.detail_status.as_ref().unwrap().feedback,StatusFeedback::Unknown);
        bp.retire_status_draft();
        let other=StatusScope {owner:scope.owner+1,login:scope.login+1,..revisit};
        assert!(bp.open_status_draft(other));
        assert!(bp.detail_status.as_ref().unwrap().text.is_empty());
        assert!(bp.status_parked.is_empty());
    }

    #[test]
    fn w38_status_safe_drafts_only_resume_same_login_source_and_language() {
        let mut bp = BigPicture::default();
        let a = status_fixture(Some(12));
        let home = status_fixture(None);
        assert!(bp.open_status_draft(a));
        let first = bp.detail_status.as_mut().unwrap();
        first.text = "first draft".into();
        assert!(first.finish_edit());
        let old = StatusIntent {
            scope: a, serial: first.serial, revision: first.revision, action: StatusAction::Confirm,
        };
        bp.park_status_draft();
        assert!(bp.open_status_draft(home));
        bp.detail_status.as_mut().unwrap().text = "home draft".into();
        bp.park_status_draft();

        for foreign in [
            StatusScope { owner: 101, ..a },
            StatusScope { login: 5, ..a },
            StatusScope { app_id: Some(13), ..a },
            StatusScope { language: "english", ..a },
        ] {
            assert!(bp.open_status_draft(foreign));
            assert!(bp.detail_status.as_ref().unwrap().text.is_empty());
            bp.park_status_draft();
        }
        let revisit = StatusScope { visit: a.visit + 1, ..a };
        assert!(bp.open_status_draft(revisit));
        let resumed = bp.detail_status.as_mut().unwrap();
        assert_eq!(resumed.text, "first draft");
        assert_ne!(resumed.serial, old.serial);
        assert!(resumed.editing && !resumed.reviewed && resumed.pending.is_none());
        assert!(resumed.take_reviewed_text(old).is_none());
        assert!(bp.cancel_status_draft());
        assert!(bp.open_status_draft(StatusScope { visit: 7, ..a }));
        assert!(bp.detail_status.as_ref().unwrap().text.is_empty());
        bp.park_status_draft();

        assert!(bp.open_status_draft(StatusScope { visit: 8, ..home }));
        assert_eq!(bp.detail_status.as_ref().unwrap().text, "home draft");
        bp.park_status_draft();
        bp.retire_status_draft();
        assert!(bp.open_status_draft(StatusScope { visit: 9, ..home }));
        assert!(bp.detail_status.as_ref().unwrap().text.is_empty());
    }

    #[test]
    fn w38_status_wait_abandonment_is_unknown_and_late_receipt_spares_new_text() {
        let mut bp = BigPicture::default();
        let scope = status_fixture(Some(12));
        let old = client::StatusPostTicket {
            owner: scope.owner, launch_epoch: scope.login, app_id: scope.app_id,
            language: scope.language.into(), attempt: 71,
        };
        assert!(bp.open_status_draft(scope));
        let sending = bp.detail_status.as_mut().unwrap();
        sending.text = "old attempt".into();
        sending.feedback = StatusFeedback::Sending;
        sending.editing = false;
        sending.submitted = Some(sending.text.clone());
        assert!(sending.receipt_matches(scope, &old, &old));
        bp.park_status_draft();
        assert_eq!(bp.status_retired_notice, Some((scope.owner, scope.login)));

        let live = StatusScope { visit: scope.visit + 1, ..scope };
        assert!(bp.open_status_draft(live));
        let uncertain = bp.detail_status.as_mut().unwrap();
        assert_eq!(uncertain.text, "old attempt");
        assert_eq!(uncertain.feedback, StatusFeedback::Unknown);
        let edit = StatusIntent {
            scope: live, serial: uncertain.serial, revision: uncertain.revision, action: StatusAction::Edit,
        };
        assert!(!uncertain.start_edit(edit) && !uncertain.can_confirm());
        assert!(!uncertain.receipt_matches(live, &old, &old));
        assert!(bp.cancel_status_draft());
        assert!(bp.open_status_draft(live));
        let current = bp.detail_status.as_mut().unwrap();
        current.text = "fresh text".into();
        assert!(!current.receipt_matches(live, &old, &old));
        assert_eq!(current.text, "fresh text");
        assert!(current.finish_edit());
        let now = client::StatusPostTicket { attempt: 72, ..old.clone() };
        current.feedback = StatusFeedback::Sending;
        current.submitted = Some(current.text.clone());
        assert!(!current.receipt_matches(live, &now, &old));
        assert!(current.receipt_matches(live, &now, &now));
    }

    #[test]
    fn w38_status_osk_submit_only_prepares_review_and_confirm_is_one_use() {
        let scope = status_fixture(Some(12));
        let page = Page::Game(12);
        let mut bp = BigPicture::default();
        bp.stack.push(page.clone());
        bp.page_focus_epoch = scope.visit;
        bp.steam_detail_tab = DetailTab::Activity;
        let before_open = bp.status_osk_target(&page);
        assert!(bp.open_status_draft(scope));
        let opening_target = bp.status_osk_target(&page);
        assert!(before_open.is_none() && opening_target.is_some());
        let draft = bp.detail_status.as_mut().unwrap();
        draft.text = "  fixture review  ".into();
        let old_confirm = StatusIntent {
            scope, serial: draft.serial, revision: draft.revision, action: StatusAction::Confirm,
        };

        // The real status-overlay input router, backed by an isolated channel,
        // only enters Review on Submit. No backend service is called.
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let client = client::Client::from_sender(tx);
        let ctx = egui::Context::default();
        let effect = crate::bigpicture::apply_field_overlay_action(
            &mut bp, &page, crate::bigpicture::osk::OverlayAction::Submit,
            &ctx, scope.owner, &client, 720.0,
        ).unwrap();
        assert!(effect.submitted);
        assert!(bp.status_intent.is_none() && rx.try_recv().is_err());
        assert!(bp.status_osk_target(&page).is_none());
        let draft = bp.detail_status.as_mut().unwrap();
        assert!(draft.can_confirm() && draft.pending.is_none());
        assert!(draft.take_reviewed_text(old_confirm).is_none());
        let confirmation = StatusIntent { revision: draft.revision, ..old_confirm };
        assert_eq!(draft.take_reviewed_text(confirmation).as_deref(), Some("fixture review"));
        assert!(draft.take_reviewed_text(confirmation).is_none());
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn w50_status_keyboard_back_restores_exact_opener_without_post_or_cross_app_draft() {
        let scope = status_fixture(Some(12));
        let page = Page::Game(12);
        let mut bp = BigPicture::default();
        bp.stack.push(page.clone());
        bp.page_focus_epoch = scope.visit;
        bp.steam_detail_tab = DetailTab::Activity;
        assert!(bp.open_status_draft(scope));
        let original = bp.status_osk_target(&page).expect("status keyboard");
        bp.detail_status.as_mut().unwrap().text = "synthetic draft".into();
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let client = client::Client::from_sender(tx);
        let ctx = egui::Context::default();
        let effect = crate::bigpicture::apply_field_overlay_action(
            &mut bp, &page, crate::bigpicture::osk::OverlayAction::Hide,
            &ctx, scope.owner, &client, 300.0,
        ).unwrap();
        assert!(effect.hide && !effect.submitted);
        assert_eq!(bp.focus.current, Some(status_editor_id(12)));
        assert!(bp.status_osk_target(&page).is_none());
        let d = bp.detail_status.as_ref().expect("hidden, not posted");
        assert_eq!(d.text, "synthetic draft");
        assert!(!d.can_confirm() && !d.editing && bp.status_intent.is_none());
        assert!(rx.try_recv().is_err());

        bp.park_status_draft();
        let other = StatusScope { app_id: Some(13), visit: scope.visit + 1, ..scope };
        bp.stack.push(Page::Game(13));
        bp.page_focus_epoch = other.visit;
        assert!(bp.open_status_draft(other));
        assert!(bp.detail_status.as_ref().unwrap().text.is_empty());
        assert_ne!(bp.status_osk_target(&Page::Game(13)), Some(original));
        assert_eq!(bp.focus.current, Some(status_editor_id(13)));
    }

    #[test]
    fn w38_status_rejected_needs_fresh_edit_review_and_explicit_retry() {
        let scope = status_fixture(Some(12));
        let mut draft = DetailStatusDraft::new(scope, 5);
        draft.text = "fixture retry".into();
        assert!(draft.finish_edit());
        let first = StatusIntent {
            scope, serial: draft.serial, revision: draft.revision, action: StatusAction::Confirm,
        };
        assert_eq!(draft.take_reviewed_text(first).as_deref(), Some("fixture retry"));
        draft.feedback = StatusFeedback::Rejected;
        draft.reason = Some("fixture refusal".into());
        let rejected_confirm = StatusIntent { revision: draft.revision, ..first };
        assert!(draft.take_reviewed_text(rejected_confirm).is_none());
        let edit = StatusIntent { action: StatusAction::Edit, ..rejected_confirm };
        assert!(draft.start_edit(edit));
        assert!(!draft.start_edit(edit));
        assert!(draft.reason.is_none() && !draft.can_confirm());
        assert_eq!(draft.text, "fixture retry");
        assert!(draft.finish_edit());
        assert!(draft.take_reviewed_text(rejected_confirm).is_none());
        let retry = StatusIntent { revision: draft.revision, ..first };
        assert_eq!(draft.take_reviewed_text(retry).as_deref(), Some("fixture retry"));
        assert!(draft.take_reviewed_text(retry).is_none());
    }

    #[test]
    fn ui_w31_status_preview_keeps_all_fitted_text_and_registers_separate_actions_at_scale() {
        let scope=status_fixture(None);
        for scale in [1.0_f32,1.42,1.5] {
            let ctx=egui::Context::default();
            let mut textures = crate::test_textures::FrameTextures::default();
            ui::install_fonts(&ctx);
            let screen=Rect::from_min_size(Pos2::ZERO,vec2(960.0,720.0));
            let mut bp=BigPicture::default();
            let mut d=DetailStatusDraft::new(scope,20);
            d.text="界".repeat(1000);
            assert!(d.finish_edit());
            bp.detail_status=Some(d);
            let mut height=0.0;
            let mut out=ctx.run_ui(egui::RawInput{screen_rect:Some(screen),..Default::default()},|ui|{
                bp.focus.begin(ui,None,false);
                (height,_)=draw_status_composer(&mut bp,ui,
                    Rect::from_min_size(pos2(16.0,20.0),vec2(480.0,1.0)),
                    screen,None,Some(scope),"Fixture",scale);
                assert!(bp.focus.exists(status_scope_editor_id(None)));
                assert!(bp.focus.exists(Id::unique(("status-confirm",None::<AppId>))));
                assert!(bp.focus.exists(Id::unique(("status-discard",None::<AppId>))));
                assert!(bp.status_intent.is_none());
            });
            textures.finish(&mut out);
            assert!(height>300.0 && bp.detail_status.as_ref().unwrap().submission_len()==1000);
        }
    }

    #[test]
    fn w52_detail_status_long_mixed_review_remains_scoped_after_scroll() {
        let scope = status_fixture(Some(620));
        for scale in [1.0_f32, 1.5] {
            let ctx = egui::Context::default();
            let mut textures = crate::test_textures::FrameTextures::default();
            ui::install_fonts(&ctx);
            let screen = Rect::from_min_size(Pos2::ZERO, vec2(480.0, 300.0));
            let mut bp = BigPicture::default();
            let mut draft = DetailStatusDraft::new(scope, 21);
            let text = "Long synthetic English \u{4e2d}\u{6587}\u{1f680} ".repeat(32);
            draft.text = text.clone();
            assert!(draft.finish_edit());
            let serial = draft.serial;
            let revision = draft.revision;
            bp.detail_status = Some(draft);
            let mut height = 0.0;
            for top in [20.0, -200.0] {
                let mut out = ctx.run_ui(egui::RawInput {
                    screen_rect: Some(screen), focused: true, ..Default::default()
                }, |ui| {
                    ui.set_clip_rect(screen);
                    bp.focus.begin(ui, None, false);
                    (height,_) = draw_status_composer(&mut bp,ui,
                        Rect::from_min_size(pos2(10.0,top),vec2(260.0,1.0)),
                        screen,scope.app_id,Some(scope),"Fixture",scale);
                    assert!(bp.focus.exists(status_draft_read_id(scope,serial,revision,0)));
                    assert!(bp.focus.exists(Id::unique(("status-confirm",scope.app_id))));
                    assert!(bp.focus.exists(Id::unique(("status-discard",scope.app_id))));
                    assert!(bp.status_intent.is_none());
                });
                textures.finish(&mut out);
                assert!(height > screen.height());
                assert_eq!(bp.detail_status.as_ref().unwrap().text, text);
            }
            let other = StatusScope {app_id:Some(621), ..scope};
            let mut out = ctx.run_ui(egui::RawInput {
                screen_rect:Some(screen), focused:true, ..Default::default()
            }, |ui| {
                bp.focus.begin(ui,None,false);
                draw_status_composer(&mut bp,ui,Rect::from_min_size(pos2(10.0,0.0),vec2(260.0,1.0)),
                    screen,other.app_id,Some(other),"Fixture",scale);
                assert!(!bp.focus.exists(Id::unique(("status-confirm",other.app_id))));
                assert!(bp.status_intent.is_none());
            });
            textures.finish(&mut out);
        }
    }

    #[test]
    fn w52_home_status_long_draft_passive_stops_follow_dpad_and_scroll_without_intent() {
        use super::super::super::focus::{Dir, Place};
        let scope = status_fixture(None);
        let opener = status_scope_editor_id(None);
        let publish = Id::unique(("status-confirm", None::<AppId>));
        let discard = Id::unique(("status-discard", None::<AppId>));
        for scale in [1.0_f32, 1.25, 1.5] {
            let ctx = egui::Context::default();
            let mut textures = crate::test_textures::FrameTextures::default();
            ctx.options_mut(|o| o.max_passes = 1.try_into().unwrap());
            ui::install_fonts(&ctx);
            let screen = Rect::from_min_size(Pos2::ZERO, vec2(620.0, 360.0));
            let mut bp = BigPicture::default();
            let mut d = DetailStatusDraft::new(scope, 40);
            d.text = "Synthetic reading fixture · 界\n".repeat(22);
            d.hide_keyboard(); // unreviewed, but real local text is readable
            let serial = d.serial;
            let revision = d.revision;
            let read = |index| status_draft_read_id(scope, serial, revision, index);
            bp.detail_status = Some(d);
            bp.focus.current = Some(opener);
            let mut step = |bp: &mut BigPicture, dir, press, top: f32, events: Vec<egui::Event>| {
                let mut result = (0usize, None);
                let mut out = ctx.run_ui(egui::RawInput {
                    screen_rect: Some(screen), focused: true, events, ..Default::default()
                }, |ui| {
                    ui.set_clip_rect(screen);
                    bp.recording_fresh_a = press;
                    bp.focus.begin(ui, dir, press);
                    let (height, opened) = draw_status_composer(bp, ui,
                        Rect::from_min_size(pos2(20.0, top), vec2(280.0, 1.0)),
                        screen, None, Some(scope), "Fixture", scale);
                    assert!(!opened && height > screen.height());
                    assert!(bp.focus.exists(opener) && bp.focus.exists(discard));
                    assert!(!bp.focus.exists(publish)); // painted, not actionable
                    let count = (0..200).take_while(|index| bp.focus.exists(read(*index))).count();
                    assert!(count > 3 && count < 200);
                    assert!(!bp.focus.exists(read(count)));
                    bp.focus.end(&[opener], opener);
                    result = (count, bp.focus.focused());
                    assert!(bp.status_intent.is_none());
                });
                textures.finish(&mut out);
                result
            };
            let (count, _) = step(&mut bp, None, false, 20.0, vec![]);
            let mut previous: Option<Rect> = None;
            for i in 0..count {
                let (_, focused) = step(&mut bp, Some(Dir::Down), false, 20.0, vec![]);
                assert_eq!(bp.focus.current, Some(read(i)));
                let (rect, place) = focused.expect("read stop");
                assert!(matches!(place, Place::Page));
                if let Some(prev) = previous {
                    assert!((prev.bottom() - rect.top()).abs() < 0.01);
                }
                previous = Some(rect);
            }
            step(&mut bp, Some(Dir::Down), false, 20.0, vec![]);
            assert_eq!(bp.focus.current, Some(discard));
            for i in (0..count).rev() {
                step(&mut bp, Some(Dir::Up), false, 20.0, vec![]);
                assert_eq!(bp.focus.current, Some(read(i)));
            }
            // A on a passive stop is retired without publishing or opening.
            let (_, before) = step(&mut bp, None, true, 20.0, vec![]);
            assert!(!bp.focus.take_press());
            let before = before.unwrap().0;
            // Simulate the outer scroll owner moving the composer during a
            // touch swipe: the passive slices move, with no pointer hit/intent.
            let start = before.center();
            let end = start - vec2(0.0, 96.0);
            let touch = |phase, pos| egui::Event::Touch {
                device_id: egui::TouchDeviceId(41), id: egui::TouchId(7),
                phase, pos, force: None,
            };
            let button = |pos, pressed| egui::Event::PointerButton {
                pos, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE,
            };
            step(&mut bp, None, false, 20.0, vec![
                egui::Event::PointerMoved(start), button(start, true), touch(egui::TouchPhase::Start, start),
            ]);
            step(&mut bp, None, false, -76.0, vec![
                egui::Event::PointerMoved(end), touch(egui::TouchPhase::Move, end),
            ]);
            let (_, after) = step(&mut bp, None, false, -76.0, vec![
                button(end, false), touch(egui::TouchPhase::End, end),
            ]);
            assert_eq!(bp.focus.current, Some(read(0)));
            assert!((after.unwrap().0.top() - before.top() + 96.0).abs() < 0.01);
            assert!(bp.status_intent.is_none());
            assert!(!bp.detail_status.as_ref().unwrap().can_confirm());
        }
    }

    #[test]
    fn w52_home_status_read_stops_and_disabled_rows_obey_scope_and_cover() {
        let scope = status_fixture(None);
        let opener = status_scope_editor_id(None);
        let publish = Id::unique(("status-confirm", None::<AppId>));
        let discard = Id::unique(("status-discard", None::<AppId>));
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        ctx.options_mut(|o| o.max_passes = 1.try_into().unwrap());
        ui::install_fonts(&ctx);
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(620.0, 360.0));
        let mut bp = BigPicture::default();
        // Long/short, editing, reviewed, sending, unknown and rejection;
        // only the existing actual confirmation gate determines Publish.
        for (index, (long, editing, reviewed, feedback)) in [
            (false, false, false, StatusFeedback::None),
            (true, true, false, StatusFeedback::None),
            (true, false, false, StatusFeedback::None),
            (true, false, true, StatusFeedback::None),
            (true, false, false, StatusFeedback::Sending),
            (true, false, false, StatusFeedback::Unknown),
            (true, false, false, StatusFeedback::Rejected),
        ].into_iter().enumerate() {
            let mut d = DetailStatusDraft::new(scope, 100 + index as u64);
            d.text = if long { "Synthetic line 界\n".repeat(24) } else { "Short".into() };
            d.editing = editing;
            d.reviewed = reviewed;
            d.feedback = feedback;
            let read_id = status_draft_read_id(scope, d.serial, d.revision, 0);
            let can_confirm = d.can_confirm();
            bp.detail_status = Some(d);
            let edit_enabled = !editing && !matches!(feedback, StatusFeedback::Sending | StatusFeedback::Unknown);
            // A aimed at a now-disabled Publish (or a passive stop) must
            // never become an intent when the projection changes.
            bp.focus.current = Some(if can_confirm { read_id } else { publish });
            let mut out = ctx.run_ui(egui::RawInput {
                screen_rect: Some(screen), focused: true, ..Default::default()
            }, |ui| {
                ui.set_clip_rect(screen);
                bp.recording_fresh_a = true;
                bp.focus.begin(ui, None, true);
                draw_status_composer(&mut bp, ui,
                    Rect::from_min_size(pos2(20.0, 20.0), vec2(280.0, 1.0)),
                    screen, None, Some(scope), "Fixture", 1.5);
                assert_eq!(bp.focus.exists(opener), edit_enabled);
                assert_eq!(bp.focus.exists(publish), can_confirm);
                assert_eq!(bp.focus.exists(discard), !editing);
                assert_eq!(bp.focus.exists(read_id), long && !editing);
                bp.focus.end(&[opener], opener);
                assert!(bp.status_intent.is_none());
                assert!(!bp.focus.take_press());
            });
            textures.finish(&mut out);
        }
        let d = bp.detail_status.as_ref().unwrap();
        let old_read = status_draft_read_id(scope, d.serial, d.revision, 0);
        // Scope removal/replacement or cover/opacity must not expose the
        // old body or read IDs, and stale A is retired at reconciliation.
        for (incoming, clip, opacity, enabled) in [
            (None, screen, 1.0, true),
            (Some(StatusScope { owner: scope.owner + 1, ..scope }), screen, 1.0, true),
            (Some(StatusScope { visit: scope.visit + 1, ..scope }), screen, 1.0, true),
            (Some(scope), Rect::NOTHING, 1.0, true),
            (Some(scope), screen, 0.5, true),
            (Some(scope), screen, 1.0, false),
        ] {
            bp.focus.current = Some(old_read);
            let mut out = ctx.run_ui(egui::RawInput {
                screen_rect: Some(screen), focused: true, ..Default::default()
            }, |ui| {
                ui.set_clip_rect(screen);
                ui.set_opacity(opacity);
                if !enabled { ui.disable(); }
                bp.focus.begin(ui, None, true);
                draw_status_composer(&mut bp, ui,
                    Rect::from_min_size(pos2(20.0, 20.0), vec2(280.0, 1.0)),
                    clip, None, incoming, "Fixture", 1.5);
                assert!(!bp.focus.exists(old_read) && !bp.focus.exists(discard) && !bp.focus.exists(publish));
                if incoming.is_none() || opacity < 0.99 || !clip.is_positive() || !enabled {
                    assert!(!bp.focus.exists(opener));
                }
                bp.focus.end(&[opener], opener);
                assert!(bp.status_intent.is_none());
                assert!(!bp.focus.take_press());
            });
            textures.finish(&mut out);
        }
        assert_eq!(bp.detail_status.as_ref().unwrap().scope, scope);

        // A contact begun on the real editable row, then covered, cannot
        // complete editing when the same geometry reappears on release.
        bp.focus.current = Some(opener);
        let mut paint_contact = |bp: &mut BigPicture, clip, events| {
            let mut rect = None;
            let mut out = ctx.run_ui(egui::RawInput {
                screen_rect: Some(screen), focused: true, events, ..Default::default()
            }, |ui| {
                ui.set_clip_rect(screen);
                bp.recording_fresh_a = false;
                bp.focus.begin(ui, None, false);
                draw_status_composer(bp, ui,
                    Rect::from_min_size(pos2(20.0, 20.0), vec2(280.0, 1.0)),
                    clip, None, Some(scope), "Fixture", 1.5);
                bp.focus.end(&[opener], opener);
                rect = bp.focus.focused().map(|(r, _)| r);
                assert!(bp.status_intent.is_none());
            });
            textures.finish(&mut out);
            rect
        };
        let at = paint_contact(&mut bp, screen, vec![]).expect("opener").center();
        let click = |pressed| egui::Event::PointerButton {
            pos: at, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE,
        };
        paint_contact(&mut bp, screen, vec![egui::Event::PointerMoved(at), click(true)]);
        paint_contact(&mut bp, Rect::NOTHING, vec![]);
        paint_contact(&mut bp, screen, vec![click(false)]);
        assert!(bp.status_intent.is_none());
        assert!(!bp.detail_status.as_ref().unwrap().editing);
    }

    #[test]
    fn w52_friend_status_entry_matches_field_and_retires_unreviewed_publish_focus() {
        use super::super::super::focus::Place;
        let app = 12;
        let page = Page::Game(app);
        let scope = status_fixture(Some(app));
        let opener = status_editor_id(app);
        let publish = Id::unique(("status-confirm", Some(app)));
        let discard = Id::unique(("status-discard", Some(app)));
        for scale in [1.0_f32, 1.25, 1.5] {
            let mut bp = BigPicture::default();
            bp.stack.push(page.clone());
            bp.page_focus_epoch = scope.visit;
            bp.steam_detail_tab = DetailTab::Activity;
            bp.focus.current = Some(opener);
            let ctx = egui::Context::default();
            let mut textures = crate::test_textures::FrameTextures::default();
            ui::install_fonts(&ctx);
            let screen = Rect::from_min_size(Pos2::ZERO, vec2(720.0, 720.0));
            let area = Rect::from_min_size(pos2(20.0, 30.0), vec2(620.0, 1.0));
            let input = || egui::RawInput { screen_rect: Some(screen), focused: true, ..Default::default() };
            let mut field_rect = Rect::NOTHING;
            let mut output = ctx.run_ui(input(), |ui| {
                ui.set_clip_rect(screen);
                bp.focus.begin(ui, None, false);
                let (_, opened) = draw_status_composer(&mut bp, ui, area, screen,
                    Some(app), Some(scope), "Fixture entry · 界", scale);
                assert!(!opened && bp.status_intent.is_none());
                let (rect, place) = bp.focus.focused().expect("registered native field");
                assert!(matches!(place, Place::Page));
                assert!((rect.left() - (area.left() + 10.0 * scale)).abs() < 0.01);
                assert!((rect.right() - (area.right() - 10.0 * scale)).abs() < 0.01);
                assert!(rect.height() >= paint::MIN_HIT_TARGET_PX);
                field_rect = rect;
                bp.focus.end(&[opener], opener);
            });
            textures.finish(&mut output);
            assert!(output.shapes.iter().any(|shape| matches!(&shape.shape, egui::Shape::Rect(r)
                if r.rect == field_rect && r.corner_radius == paint::radius(4.0 * scale))));

            assert!(bp.open_status_draft(scope));
            bp.detail_status.as_mut().unwrap().text = "Synthetic draft 界".into();
            assert!(bp.close_osk());
            assert_eq!(bp.focus.current, Some(opener));
            assert!(bp.status_osk_target(&page).is_none());
            assert!(!bp.detail_status.as_ref().unwrap().can_confirm());
            // An A edge aimed at the previous Publish focus must not act
            // on the disabled row, open the OSK, or escape to another row.
            bp.focus.current = Some(publish);
            bp.recording_fresh_a = true;
            let mut output = ctx.run_ui(input(), |ui| {
                ui.set_clip_rect(screen);
                bp.focus.begin(ui, None, true);
                draw_status_composer(&mut bp, ui, area, screen, Some(app), Some(scope), "Fixture entry", scale);
                assert!(!bp.focus.exists(publish));
                assert!(bp.focus.exists(opener) && bp.focus.exists(discard));
                assert!(bp.status_intent.is_none() && !bp.focus.take_press());
                bp.focus.end(&[opener], opener);
            });
            textures.finish(&mut output);
            assert_eq!(bp.detail_status.as_ref().unwrap().text, "Synthetic draft 界");
        }
    }

    #[test]
    fn m27y_detail_draft_follows_refresh_not_manual_scroll_at_edit_and_discard() {
        use super::super::super::focus::Scroller;
        let app = 42;
        let scope = StatusScope { language: detail_language(), ..status_fixture(Some(app)) };
        let page = Page::Game(app);
        let opener = status_editor_id(app);
        let discard = Id::unique(("status-discard", Some(app)));
        for scale in [1.0, 1.5] {
            for focus in [opener, discard] {
                let ctx = egui::Context::default();
                let mut textures = crate::test_textures::FrameTextures::default();
                ui::install_fonts(&ctx);
                let screen = Rect::from_min_size(Pos2::ZERO, vec2(680.0, 360.0));
                let clip = Rect::from_min_max(pos2(0.0, 54.0), pos2(680.0, 302.0));
                let mut bp = BigPicture::default();
                bp.stack.push(page.clone());
                bp.page_focus_epoch = scope.visit;
                bp.steam_detail_tab = DetailTab::Activity;
                assert!(bp.open_status_draft(scope));
                let text = "Synthetic mixed 文本 / long note.\n".repeat(24);
                bp.detail_status.as_mut().unwrap().text.clone_from(&text);
                assert!(bp.close_osk()); // B from the OSK preserves the text, not a publish permission.
                assert_eq!(bp.focus.current, Some(opener));
                bp.focus.current = Some(focus);
                let mut paint = |document_top: f32, scroll: f32| {
                    let mut sample = None;
                    let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), focused: true, ..Default::default() }, |ui| {
                        ui.set_clip_rect(clip);
                        let g = DetailReveal { app, pass: ctx.cumulative_pass_nr(), viewport: ctx.viewport_id(),
                            epoch: scope.visit, foreground: screen, body: clip, pinned_body_top: clip.top(),
                            pinned: true, painted_scroll: scroll, scale };
                        ctx.data_mut(|d| d.insert_temp(Id::unique("native-detail-reveal"), g));
                        bp.focus.begin(ui, None, false);
                        let area = Rect::from_min_size(pos2(16.0, document_top - scroll), vec2(254.0, 1.0));
                        let (height, opened) = draw_status_composer(&mut bp, ui, area, clip, Some(app),
                            Some(scope), "Fixture field", scale);
                        let (rect, _) = bp.focus.focused().expect("real scoped composer row");
                        let mut sc = Scroller::default();
                        sc.pos = scroll;
                        sc.target = scroll;
                        if bp.focus.moved { g.reveal(&mut sc, focus, rect); }
                        // A long real feed continues below the draft.
                        sc.clamp(document_top + height + 1200.0, screen.height());
                        sample = Some((rect, bp.focus.moved, sc.target));
                        assert!(!opened && bp.status_intent.is_none());
                        bp.focus.end(&[opener], opener);
                    });
                    textures.finish(&mut out);
                    sample.unwrap()
                };
                let top = 172.0;
                let (first, _, _) = paint(top, 0.0);
                let at_row = first.top() - clip.top() - 22.0;
                let (visible, _, _) = paint(top, at_row);
                assert!(clip.contains_rect(visible));
                let (hidden, followed, _) = paint(top, at_row + 480.0);
                assert!(!hidden.intersects(clip) && !followed, "manual scroll is not undone");
                let (back, followed, _) = paint(top, at_row);
                assert!(clip.contains_rect(back) && !followed);
                let (displaced, followed, target) = paint(top + 510.0, at_row);
                assert!(!displaced.intersects(clip) && followed && target > at_row);
                let (restored, _, _) = paint(top + 510.0, target);
                assert!(clip.contains_rect(restored), "same focused command is usable after refresh");
                assert_eq!(bp.focus.current, Some(focus));
                let draft = bp.detail_status.as_ref().unwrap();
                assert_eq!(draft.text, text);
                assert!(!draft.editing && !draft.can_confirm());
            }
        }
    }

    #[test]
    fn w52_friend_status_preserves_mixed_body_budget_independent_of_display_name() {
        use model::detail_social::AppUserNewsKind::UserStatus;
        let body = format!("{}末尾⚙界", "界A🦀é".repeat(249));
        assert_eq!(body.chars().count(), DetailStatusDraft::MAX_CHARS);
        let name = "Synthetic名".repeat(20);
        let (shown, inline_game) = activity_row_title(&UserStatus(body.clone()), &name, "Club", 1_000);
        assert!(shown.ends_with(&body));
        assert!(shown.starts_with(&bounded_activity_status(&name, 128)));
        assert_eq!(inline_game, None);

        let (bounded, _) = activity_row_title(&UserStatus(format!("{body}界")), &name, "Club", 1_000);
        assert!(bounded.ends_with(&format!("{body}…")));
    }

    #[test]
    fn w37_compact_activity_composer_consumes_only_fresh_uncovered_confirm() {
        let model = sample_game_model(DetailTab::Activity);
        let app = model.app_id;
        // The live Activity composer binds its scope to detail_language(),
        // not the fixed language used by the isolated reducer fixtures.
        let scope = StatusScope { language: detail_language(), ..status_fixture(Some(app)) };
        let nav = DetailNavScope {
            owner: scope.owner, epoch: scope.login, app, visit: scope.visit,
            arrived: 0, tab: DetailTab::Activity, language: scope.language,
        };
        let opener = status_editor_id(app);
        for scale in [1.0_f32, 1.25, 1.5] {
            let ctx = egui::Context::default();
            let mut textures = crate::test_textures::FrameTextures::default();
            ui::install_fonts(&ctx);
            let clip = Rect::from_min_max(pos2(15.0, 25.0), pos2(710.0, 670.0));
            let mut bp = BigPicture::default();
            for (press, interactive, expected) in [
                (false, true, false), (true, true, true), (false, true, false), (true, false, false),
            ] {
                bp.status_intent = None;
                bp.focus.current = Some(opener);
                bp.focus.by_pointer = false;
                let mut opened = false;
                let mut out = ctx.run_ui(egui::RawInput {
                    screen_rect: Some(clip), focused: true,
                    events: vec![egui::Event::Key { key: egui::Key::Enter, physical_key: None,
                        pressed: press, repeat: false, modifiers: egui::Modifiers::NONE }],
                    ..Default::default()
                }, |ui| {
                    ui.set_clip_rect(clip);
                    let fresh = crate::bigpicture::input::keyboard(ui.ctx(), false)
                        .contains(&crate::bigpicture::Press::A);
                    assert_eq!(fresh, press);
                    bp.recording_fresh_a = fresh;
                    bp.focus.begin(ui, None, fresh);
                    draw_activity_tab_observed(&mut bp, ui, clip, clip, &model, scale,
                        false, false, None, Some(&mut opened), false,
                        DetailNavView { scope: Some(nav), interactive, ..Default::default() }, &mut None);
                    assert!(bp.focus.exists(opener));
                    bp.focus.end(&[opener], opener);
                });
                textures.finish(&mut out);
                assert_eq!(opened, expected);
                assert_eq!(bp.status_intent.is_some_and(|intent|
                    intent.scope == scope && intent.action == StatusAction::Open), expected);
            }
        }
    }

    #[test]
    fn w50_long_activity_status_reading_reaches_footer_without_profile_activation() {
        use super::super::super::focus::{Place, Scroller};
        let app = 42;
        let scope = DetailNavScope {
            owner: 101, epoch: 7, app, visit: 8, arrived: 0,
            tab: DetailTab::Activity, language: detail_language(),
        };
        let target = DetailActivityTarget { actor: 102, event: Id::new("synthetic-long-status") };
        let intent = DetailNavIntent { scope, target: DetailNavTarget::Activity(target) };
        let text = "Synthetic long status text with a readable tail. ".repeat(19);
        for s in [1.0, 1.25, 1.5] {
            let ctx = egui::Context::default();
            let mut textures = crate::test_textures::FrameTextures::default();
            ui::install_fonts(&ctx);
            let screen = Rect::from_min_size(Pos2::ZERO, vec2(640.0, 360.0));
            let clip = Rect::from_min_max(pos2(0.0, 64.0), pos2(640.0, 308.0));
            let area = Rect::from_min_size(pos2(24.0, 76.0), vec2(300.0, 1.0));
            let mut bp = BigPicture::default();
            bp.page_focus_epoch = scope.visit;
            let mut out = ctx.run_ui(egui::RawInput {
                screen_rect: Some(screen), focused: true, ..Default::default()
            }, |ui| {
                ui.set_clip_rect(clip);
                assert!(activity_status_needs_wrap(ui, &text, area.width(), s, false));
                let galley = activity_status_galley(ui, &text, area.width(), s);
                assert!(!galley.elided && galley.job.text == text);
                let slice = (64.0 * s).max(paint::MIN_HIT_TARGET_PX);
                let count = (galley.size().y.max(1.0) / slice).ceil() as usize;
                assert!(count > 1);
                let last = activity_status_read_id(app, scope.visit, target, count - 1);
                bp.focus.current = Some(last);
                bp.focus.begin(ui, None, true);
                let (height, opened) = draw_long_activity_status(&mut bp, ui, app, target,
                    area, clip, &text, None, s, Some(intent), true);
                assert!(!opened);
                assert!(bp.focus.exists(scope.focus_id(intent.target)));
                let (r, Place::Page) = bp.focus.focused().expect("last reading stop")
                    else { panic!("reading stop is on the page") };
                let g = DetailReveal { app, pass: ui.ctx().cumulative_pass_nr(),
                    viewport: ui.ctx().viewport_id(), epoch: scope.visit, foreground: clip,
                    body: clip, pinned_body_top: clip.top(), pinned: true,
                    painted_scroll: 0.0, scale: s };
                let mut scroll = Scroller::default();
                g.reveal(&mut scroll, last, r);
                scroll.clamp(height + area.top() - clip.top() + 36.0 * s, clip.height());
                assert!(scroll.target > 0.0);
                assert!(clip.expand(0.1).contains_rect(r.translate(vec2(0.0, -scroll.target))));
                assert_ne!(last, activity_status_read_id(app, scope.visit + 1, target, count - 1));
            });
            textures.finish(&mut out);
        }
    }

    #[test]
    fn w37_review_row_scrolls_below_pinned_tabs_and_retires_on_tab_switch_at_scale() {
        use super::super::super::focus::{Place, Scroller};
        let tab = DetailTab::Activity;
        let mut model = sample_game_model(tab);
        let app = model.app_id;
        // Keep the long multilingual draft, but bind it to the actual
        // current locale so the production composer can expose its review.
        let scope = StatusScope { language: detail_language(), ..status_fixture(Some(app)) };
        let nav = DetailNavScope {
            owner: scope.owner, epoch: scope.login, app, visit: scope.visit,
            arrived: 0, tab, language: scope.language,
        };
        let post = Id::unique(("status-confirm", Some(app)));
        for scale in [1.0_f32, 1.25, 1.5] {
            model.active_tab = tab;
            let ctx = egui::Context::default();
            let mut textures = crate::test_textures::FrameTextures::default();
            ui::install_fonts(&ctx);
            let screen = Rect::from_min_max(Pos2::ZERO, pos2(1920.0, 1080.0));
            let view = Rect::from_min_max(pos2(0.0, 74.0), pos2(1920.0, 1008.0));
            let mut bp = BigPicture::default();
            let mut draft = DetailStatusDraft::new(scope, 2);
            draft.text = "Langue étendue · 界\n".repeat(46);
            assert!(draft.finish_edit());
            bp.detail_status = Some(draft);
            let page = Page::Game(app);
            let mut scroll = 0.0;
            for (press, switch) in [(false, false), (true, true), (false, false)] {
                let active = model.active_tab;
                let mut share = false;
                let mut out = ctx.run_ui(egui::RawInput {
                    screen_rect: Some(screen), focused: true,
                    events: vec![
                        egui::Event::Key { key: egui::Key::Enter, physical_key: None,
                            pressed: press, repeat: false, modifiers: egui::Modifiers::NONE },
                        egui::Event::Key { key: egui::Key::PageDown, physical_key: None,
                            pressed: switch, repeat: false, modifiers: egui::Modifiers::NONE },
                    ],
                    ..Default::default()
                }, |ui| {
                    ui.set_clip_rect(screen);
                    bp.focus.current = Some(if active == tab { post } else { active.id() });
                    bp.focus.by_pointer = false;
                    let presses = crate::bigpicture::input::keyboard(ui.ctx(), false);
                    let fresh = presses.contains(&crate::bigpicture::Press::A);
                    let rb = presses.contains(&crate::bigpicture::Press::Rb);
                    assert_eq!((fresh, rb), (press, switch));
                    bp.recording_fresh_a = fresh;
                    bp.focus.begin(ui, None, fresh);
                    let (height, action, _, _) = draw_inner_observed(&mut bp, ui, DetailDrawInput {
                        view, top: view.top() - scroll, scale, lb: false, rb, start: false,
                        glyph_family: GlyphFamily::SteamDeck, logo_anchor: None,
                        interface_high_contrast: Some(false), steam_launcher: true,
                        standard_text_scale: false, steam_art: None, store_shots: Vec::new(), social: None,
                        share: (active == tab).then_some(&mut share), family: None,
                        primary_scope: None, secondary_scope: None,
                    }, &model, None, None, None, None,
                        DetailNavView { scope: Some(nav), interactive: true, ..Default::default() }, None);
                    assert!(bp.status_intent.is_none() && !share);
                    if active == tab {
                        let (rect, Place::Page) = bp.focus.focused().expect("real review row") else {
                            panic!("expected page focus");
                        };
                        let reveal = detail_reveal(ui.ctx(), &page, bp.page_focus_epoch).expect("native body");
                        if !switch {
                            assert!(rect.bottom() > reveal.body.bottom());
                            let mut sc = Scroller::default();
                            reveal.reveal(&mut sc, post, rect);
                            sc.clamp(height, view.height());
                            assert!(sc.target > 0.0);
                            let shown = rect.translate(vec2(0.0, -sc.target));
                            assert!(reveal.target_clip(post).contains_rect(shown));
                            scroll = sc.target;
                        } else {
                            assert!(reveal.pinned && reveal.body.contains_rect(rect));
                            assert_eq!(action, Some(GameDetailAction::SelectTab(DetailTab::YourStuff)));
                        }
                    } else {
                        assert!(!bp.focus.exists(post));
                    }
                    bp.focus.end(&[active.id()], active.id());
                });
                textures.finish(&mut out);
                if switch { model.active_tab = DetailTab::YourStuff; }
            }
        }
    }

    #[test]
    fn w37_runtime_routes_keep_visual_kind_while_gesture_retires_on_changed_bounds() {
        let mut model = sample_game_model(DetailTab::Activity);
        for label in ["View Downloads · Downloading 30%", "View Downloads · Paused 30%",
            "View Downloads · Verifying 30%"] {
            model.primary_cta = PrimaryCtaKind::Downloading { progress: 0.30, label: label.into() };
            let (icon, _, _, fraction) = resolve_primary_cta(&model);
            assert_eq!((icon, fraction), (Some(icons::DOWNLOAD), Some(0.30)));
        }
        model.primary_cta = PrimaryCtaKind::Status { label: "Syncing".into(), icon: icons::CLOUD_CHECK };
        assert_eq!(resolve_primary_cta(&model).0, Some(icons::CLOUD_CHECK));
        assert!(resolve_primary_cta(&model).3.is_none());

        let scope = Id::new("fixture-download-action");
        for scale in [1.0_f32, 1.25, 1.5] {
            let hit = Rect::from_min_size(pos2(24.0, 80.0), vec2(218.0, 48.0) * scale);
            let clip = Rect::from_min_max(pos2(0.0, 50.0), pos2(800.0, 510.0));
            let original = detail_gesture_geometry(scope, hit, clip);
            for changed in [
                detail_gesture_geometry(scope, hit.translate(vec2(0.0, -4.0)), clip),
                detail_gesture_geometry(scope, hit, Rect::from_min_max(pos2(0.0, 55.0), clip.max)),
            ] {
                let mut gesture = DetailPrimaryGesture::default();
                assert_ne!(original, changed);
                assert!(!gesture.observe(1, Some(original), false, false, false, false, false, false));
                assert!(!gesture.observe(2, Some(original), true, true, true, false, false, false));
                assert!(!gesture.observe(3, Some(changed), false, true, true, false, false, false));
                assert!(!gesture.observe(4, Some(original), false, true, false, true, true, true));
                assert!(!gesture.observe(5, Some(original), true, true, true, false, false, false));
                assert!(gesture.observe(6, Some(original), false, true, false, true, true, true));
            }
        }
    }

    #[test]
    fn w52_detail_auto_root_real_frame_uses_142_for_action_hits_not_raw_138() {
        use crate::bigpicture::system::display_ergonomics::ViewScalePreference;
        let screen=Rect::from_min_size(Pos2::ZERO,vec2(1920.0,1080.0));
        let view=Rect::from_min_max(pos2(0.0,56.8),pos2(1920.0,1021.0));
        let ctx=egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        ui::install_fonts(&ctx);
        let mut bp=BigPicture::default();
        let model=sample_game_model(DetailTab::Activity);
        let id=detail_gear_id(model.app_id);
        let mut out=ctx.run_ui(egui::RawInput{screen_rect:Some(screen),..Default::default()},|ui|{
            super::super::chrome::publish_root_launcher_geometry(ui.ctx(),screen,
                Some(ViewScalePreference::Auto{restore:1.3}),1.38);
            ui.set_clip_rect(screen);
            bp.focus.current=Some(id);
            bp.focus.begin(ui,None,false);
            let (_,action,_,_)=draw_inner_observed(&mut bp,ui,DetailDrawInput{
                view,top:view.top(),scale:1.38,lb:false,rb:false,start:false,
                glyph_family:GlyphFamily::SteamDeck,logo_anchor:None,
                interface_high_contrast:Some(false),steam_launcher:true,
                standard_text_scale:true,steam_art:None,store_shots:Vec::new(),social:None,
                share:None,family:None,primary_scope:None,secondary_scope:None,
            },&model,None,None,None,None,DetailNavView::default(),Some(ViewScalePreference::Auto { restore: 1.3 }));
            assert!(action.is_none());
            let expected=detail_hero_layout_golden(view,view.top(),56.8,false,false,1.42,ui.ctx().pixels_per_point())
                .icon_btn_rects[1].unwrap();
            let actual=ui.ctx().read_response(id).expect("real gear target").interact_rect;
            assert!((actual.width()-68.16).abs()<0.5 && (actual.height()-68.16).abs()<0.5);
            assert!((actual.center()-expected.center()).length()<0.5);
            assert!(actual.contains(expected.center()));
            assert!(!actual.contains(actual.right_center()+vec2(1.0,0.0)));
        });
        textures.finish(&mut out);
        let mut out = ctx.run_ui(egui::RawInput{screen_rect:Some(screen),..Default::default()},|ui|{
            assert!(super::super::chrome::root_launcher_geometry_scale(ui.ctx()).is_none());
        });
        textures.finish(&mut out);
    }

    #[test]
    fn w99_detail_action_uses_reserved_chrome_and_activity_uses_css_gutter() {
        let close = |actual: f32, expected: f32| {
            assert!((actual - expected).abs() < 0.02, "{actual} != {expected}");
        };
        // The same physical 1080p frame in native points and in CSS viewport units.
        for (ppp, frame_scale) in [(1.0, 1.76), (1.42, 1.3)] {
            let screen = Rect::from_min_size(pos2(23.0, 17.0), vec2(1920.0 / ppp, 1080.0 / ppp));
            let reserved = 56.8 / ppp;
            let view = Rect::from_min_max(
                pos2(screen.left(), screen.top() + reserved),
                pos2(screen.right(), screen.bottom() - 59.0 / ppp),
            );
            let s = detail_reference_scale(screen, view, frame_scale, ppp, true);
            let actual_header = detail_action_header_height(screen, view, frame_scale, true);
            close(actual_header, reserved);
            let old_header = super::super::chrome::header_height(view, frame_scale);
            assert_eq!(
                detail_action_header_height(screen, view, frame_scale, false),
                old_header,
            );
            assert!(old_header > reserved);
            let top = view.top();
            let layout = detail_hero_layout_golden(view, top, actual_header, false, true, s, ppp);
            close((layout.hero_rect.top() - screen.top()) * ppp, 0.0);
            for rect in [Some(layout.play_btn_rect), layout.stop_btn_rect,
                layout.icon_btn_rects[0], layout.icon_btn_rects[1]].into_iter().flatten() {
                close((rect.top() - screen.top()) * ppp, 520.43);
                close(rect.height() * ppp, 68.16);
            }
            let scrolled = detail_hero_layout_golden(view, top - 21.0, actual_header, false, true, s, ppp);
            close(scrolled.play_btn_rect.top(), layout.play_btn_rect.top() - 21.0);
            let (left, width) = super::super::tab_band_paint::detail_tab_content_span(view, s);
            let strip = super::super::tab_band_paint::detail_tab_flow(
                left, layout.action_row_rect.bottom() + 4.0 * s, width, s,
            );
            let activity = detail_calibrated_activity_area(view, strip, s);
            close((left - screen.left()) * ppp, 179.0);
            close((activity.left() - screen.left()) * ppp, 53.96);
            close((screen.right() - activity.right()) * ppp, 53.96);
            close((activity.top() - screen.top()) * ppp, 784.55);
        }
    }

    #[test]
    fn w194_install_and_gear_keep_live_hit_regions_below_center_cropped_hero() {
        let view=Rect::from_min_size(pos2(0.,72.),vec2(1920.,936.));
        let layout=detail_hero_layout_scoped(view,72.,72.,false,false,1.8,true,true);
        assert!((layout.hero_rect.height()-536.).abs()<0.1);
        assert!(((620.-layout.hero_rect.height())*0.5-42.).abs()<0.1);
        assert!(layout.play_btn_rect.is_positive());
        assert!(layout.icon_btn_rects.iter().flatten().all(|r| r.is_positive() && !r.intersects(layout.play_btn_rect)));
        // At 1920x936 the landscape-ratio cap already gives 536 on the legacy
        // path too (preferred 604.8 is capped to 536), so the reference
        // condition must never shrink the hero below the fallback height.
        let fallback=detail_hero_layout(view,72.,72.,false,false,1.8,true);
        assert!(layout.hero_rect.height()>=fallback.hero_rect.height());
    }


    #[test]
    fn w30_odin_install_has_a_solid_focused_face_and_unchanged_real_action_target() {
        use super::super::super::focus::Focus;
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        ui::install_fonts(&ctx);
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0));
        let view = Rect::from_min_max(pos2(0.0, 72.0), pos2(1920.0, 1008.0));
        let rect = Rect::from_min_size(pos2(54.0, 566.6), vec2(399.6, 90.9));
        let mut model = sample_game_model(DetailTab::Activity);
        model.primary_cta = PrimaryCtaKind::Install;
        let id = detail_play_id(model.app_id);
        let mut draw = |model: &GameDetailModel, native, contrast, press| {
            let mut focus = Focus::default();
            let mut activated = false;
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                focus.current = Some(id);
                focus.begin(ui, None, press);
                let style = DetailPaintStyle::for_frame(ui, 1.8, Some(contrast))
                    .with_odin_rail(native, model.is_soundtrack, view, Some(contrast));
                let hit = detail_primary_cta_button(ui, &mut focus, id, rect, view, model, style);
                assert!(hit.focused);
                let response = ui.ctx().read_response(id).expect("same real primary target");
                assert_eq!(response.interact_rect, rect);
                activated = hit.activated;
            });
            textures.finish(&mut out);
            let mut fill = false;
            let mut white_outline = false;
            let mut label_x = None;
            let mut progress_clip = None;
            let label = resolve_primary_cta(model).1;
            for shape in &out.shapes {
                match &shape.shape {
                    egui::Shape::Rect(r) => {
                        if r.rect == rect && r.fill == SpPalette::BLUE_8 {
                            let painted = shape.clip_rect.intersect(rect);
                            fill |= painted == rect;
                            if painted.is_positive() && painted != rect {
                                progress_clip = Some(painted.width() / rect.width());
                            }
                        }
                        white_outline |= r.stroke.width > 0.0 && r.stroke.color == SpPalette::FOCUS_BG
                            && r.rect.contains_rect(rect);
                    }
                    egui::Shape::Text(t) if t.galley.job.text == label => label_x = Some(t.pos.x),
                    _ => {}
                }
            }
            (fill, white_outline, label_x, activated, progress_clip)
        };
        let regular = draw(&model, true, false, true);
        assert!(regular.0 && !regular.1 && regular.3);
        assert!((regular.2.unwrap() - 160.2).abs() < 0.1);
        let high_contrast = draw(&model, true, true, false);
        assert!(!high_contrast.0 && high_contrast.1 && !high_contrast.3);
        let other = draw(&model, false, false, false);
        assert!(!other.0 && other.1);
        model.primary_cta = PrimaryCtaKind::Update;
        assert!(!draw(&model, true, false, false).0, "do not restyle an update");
        model.primary_cta = PrimaryCtaKind::Downloading { progress: 0.4, label: "Fixture download".into() };
        let progress = draw(&model, true, false, false);
        assert!(!progress.0 && (progress.4.unwrap() - 0.4).abs() < 0.01,
            "existing download fill is clipped to the real progress");
        model.is_soundtrack = true;
        model.primary_cta = PrimaryCtaKind::SoundtrackBrowse { downloaded: false };
        assert!(!draw(&model, true, false, false).0, "soundtrack must never gain Install");
    }



    #[test]
    fn w29_odin_detail_top_veil_extends_only_for_an_uncovered_ready_product_hero() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0));
        let view = Rect::from_min_max(pos2(0.0, 72.0), pos2(1920.0, 1008.0));
        let layout = detail_hero_layout(view, view.top(), 72.0, false, false, 1.8, true);
        let origin = layout.hero_rect.top();
        let mut observe = |native, contrast, covered, path, ready, behind_gear, sample: &GameDetailHeroLayout| {
            let mut frame = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                let style = DetailPaintStyle::for_frame(ui, 1.8, Some(contrast)).with_odin_rail(
                    native, false, view, if covered { None } else { Some(contrast) },
                );
                paint_detail_top_veil(ui.painter(), sample, style, path, ready, behind_gear);
            });
            textures.finish(&mut frame);
            let meshes = frame.shapes.into_iter().filter_map(|shape| match shape.shape {
                egui::Shape::Mesh(mesh) => Some(mesh),
                _ => None,
            }).collect::<Vec<_>>();
            assert_eq!(meshes.len(), 1, "one native or legacy gradient, never both");
            let mesh = &meshes[0];
            assert_eq!(mesh.vertices.len(), 4);
            assert_eq!(mesh.indices.len(), 6);
            assert_eq!(mesh.vertices[0].color, SpPalette::BAR_TRANSLUCENT_BG);
            assert_eq!(mesh.vertices[2].color, Color32::TRANSPARENT);
            assert_eq!(mesh.vertices[0].pos, sample.top_gradient_rect.min);
            assert_eq!(mesh.vertices[1].pos.x, sample.top_gradient_rect.right());
            assert!(mesh.vertices[2].pos.y <= sample.hero_rect.bottom());
            mesh.vertices[2].pos.y
        };
        let remote = "https://example.invalid/hero.png";
        // QA113: 75 CSS pixels at DPR 1.42, not 75 enlarged control units.
        assert!((observe(true, false, false, remote, true, false, &layout) - origin - 106.5).abs() < 0.25);
        for (native, hc, covered, url, ready, gear) in [
            (false, false, false, remote, true, false),
            (true, true, false, remote, true, false),
            (true, false, true, remote, true, false),
            (true, false, false, remote, false, false),
            (true, false, false, remote, true, true),
            (true, false, false, "file:///user-art/hero.png", true, false),
        ] {
            assert!((observe(native, hc, covered, url, ready, gear, &layout) - origin - 135.0).abs() < 0.01);
        }
        // Same artwork, lower control zoom: the old 75px control-scaled
        // rectangle must not shorten the measured 106.5px native fade.
        let mut lower_zoom = layout;
        lower_zoom.top_gradient_rect.max.y = origin + 75.0;
        assert!((observe(true, false, false, remote, true, false, &lower_zoom) - origin - 106.5).abs() < 0.25);
        assert!((observe(false, false, false, remote, true, false, &lower_zoom) - origin - 75.0).abs() < 0.01);
        let mut short = layout;
        short.hero_rect.max.y = origin + 28.0;
        short.top_gradient_rect.max.y = short.hero_rect.bottom();
        assert_eq!(observe(true, false, false, remote, true, false, &short), short.hero_rect.bottom());
    }



    #[test]
    fn w194_gap2_pin_preserves_flow_offsets_and_clips_under_fixed_strip() {
        let view = Rect::from_min_max(pos2(0.0, 72.0), pos2(1920.0, 1008.0));
        let initial = Rect::from_min_size(pos2(54.0, 100.0), vec2(1812.0, 79.0));
        assert!(super::super::gap2_wide(view, 1.8));
        for (w, h, s) in [(800.0, 936.0, 1.8), (1920.0, 300.0, 1.8),
            (1920.0, 936.0, 3.0), (1920.0, 936.0, f32::NAN)] {
            assert!(!super::super::gap2_wide(Rect::from_min_size(Pos2::ZERO, vec2(w,h)), s));
        }
        for delta in [0.0, 133.0, 224.0, 364.0, 595.0] {
            let natural = initial.translate(vec2(0.0, -delta));
            let (shown, body) = gap2_strip_and_clip(natural, view, view, true);
            assert_eq!(shown.top(), natural.top().max(view.top()));
            assert_eq!(shown.size(), natural.size());
            assert_eq!(body.bottom(), view.bottom());
            if delta > 0.0 { assert_eq!(body.top(), shown.bottom()); }
            assert_eq!(gap2_strip_and_clip(natural, view, view, false), (natural, view));
        }
    }

    #[test]
    fn w194_gap2_community_grid_wraps_without_overlapping_hit_rects() {
        let grid = Rect::from_min_size(pos2(54.0, 200.0), vec2(1812.0, 1.0));
        let tiles = (0..5).map(|i| gap2_community_tile(grid, i, 1.8)).collect::<Vec<_>>();
        assert_eq!(tiles[0].left(), grid.left());
        assert!((tiles[2].right() - grid.right()).abs() < 0.01);
        assert_eq!(tiles[3].left(), tiles[0].left());
        assert_eq!(tiles[3].top()-tiles[0].bottom(), 18.0);
        for (i,r) in tiles.iter().enumerate() {
            assert!(r.is_positive());
            assert!(tiles[i+1..].iter().all(|other| !r.intersects(*other)));
        }
    }

    #[test]
    fn w52_detail_hub_long_achievement_metadata_and_community_cards_keep_measured_text() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        ui::install_fonts(&ctx);
        let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
            let title = "ОченьДлинноеНазвание_超长成就名称".repeat(5);
            let value = "Unlocked fixture value";
            let labels = vec![title.clone(), "Community Hub".into(), "Guides".into(), "Discussions".into()];
            for s in [1.0, 1.42, 1.5] {
                for width in [180.0, 254.0, 1100.0] {
                    let area = Rect::from_min_size(pos2(20.0, 30.0), vec2(width, 1.0));
                    let tiles = community_tiles(ui.painter(), area, &labels, s);
                    assert_eq!(tiles.len(), labels.len());
                    for (i, tile) in tiles.iter().enumerate() {
                        assert_eq!(tile.caption.text(), labels[i]);
                        assert!(!tile.caption.elided);
                        let inner = (tile.rect.width() - 20.0 * s).max(1.0);
                        assert!(tile.caption.job.wrap.max_width <= inner + 0.1, "scale {s}, width {width}, tile {i}");
                        assert!(tile.caption.size().x <= inner + 0.1);
                        assert!(tile.caption.rows.iter().all(|row| row.rect().right() <= inner + 0.1));
                        assert!(tile.caption.size().y + 12.0 * s <= tile.footer + 0.1);
                        assert!(tile.rect.left() >= area.left() && tile.rect.right() <= area.right() + 0.1);
                        assert!(tiles[i+1..].iter().all(|other| !tile.rect.intersects(other.rect)));
                    }
                }
                let (name, state) = photo_meta_wrap(ui.painter(), 180.0, &title, value, s).unwrap();
                assert_eq!(name.text(), title);
                assert_eq!(state.text(), value);
                assert!(!name.elided && !state.elided);
                for text in [&name, &state] {
                    let inner = 180.0 - 28.0 * s;
                    assert!(text.size().x <= inner + 0.1);
                    assert!(text.rows.iter().all(|row| row.rect().right() <= inner + 0.1));
                }
                let row = Rect::from_min_size(pos2(0.0,0.0), vec2(180.0, 44.0*s));
                assert!(draw_photo_meta_row(ui, row, Rect::NOTHING, &title, value, None, s) > row.height());
            }
        });
        textures.finish(&mut out);
    }

    #[test]
    fn w52_detail_hub_status_passive_read_stops_keep_current_scope_and_consume_no_action() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let mut bp = BigPicture::default();
        let scope = StatusScope { owner: 41, login: 1, app_id: Some(570), visit: 7, language: "english" };
        let rect = Rect::from_min_size(pos2(30.0, 300.0), vec2(180.0, 720.0));
        let stops: Vec<_> = detail_read_slices(rect, 1.5).collect();
        assert!(stops.len() > 2);
        assert_eq!(stops.first().unwrap().top(), rect.top());
        assert!((stops.last().unwrap().bottom() - rect.bottom()).abs() < 0.01);
        for (i, stop) in stops.iter().enumerate() {
            assert!(rect.contains_rect(*stop));
            if let Some(next) = stops.get(i+1) { assert_eq!(stop.bottom(), next.top()); }
        }
        let id = status_draft_read_id(scope, 4, 3, 2);
        assert_ne!(id, status_draft_read_id(StatusScope { app_id: Some(571), ..scope }, 4, 3, 2));
        assert_ne!(id, status_draft_read_id(scope, 4, 4, 2));
        let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
            bp.focus.current = Some(id);
            bp.focus.begin(ui, None, true);
            passive_detail_read_stop(&mut bp, ui, id, stops[2]);
            assert!(!bp.focus.controller_press_on(id));
            assert!(bp.status_intent.is_none());
        });
        textures.finish(&mut out);
    }

    #[test]
    fn m29g_achievement_entry_uses_successful_app_readback_not_summary_or_connection() {
        let mut state = client::State::default();
        state.link = client::Link::Offline;
        assert_eq!(achievement_entry_receipt(&state, 11), None);
        state.achievement_list.insert(11, Err("synthetic failure".into()));
        assert_eq!(achievement_entry_receipt(&state, 11), None);
        state.achievement_list.insert(11, Ok(vec![]));
        assert_eq!(achievement_entry_receipt(&state, 11), None);
        state.achievement_list.insert(11, Ok(vec![model::Achievement { name: "Synthetic".into(), ..Default::default() }]));
        assert_eq!(achievement_entry_receipt(&state, 11), Some(false));
        assert_eq!(achievement_entry_receipt(&state, 12), None);
        state.link = client::Link::Reconnecting { attempt: 1, retry_in: 2 };
        assert_eq!(achievement_entry_receipt(&state, 11), None);
        state.link = client::Link::Online;
        assert_eq!(achievement_entry_receipt(&state, 11), Some(true));
    }

    #[test]
    fn m29g_detail_body_routes_require_full_genuine_input_and_restore_opener() {
        use egui::{Event, Modifiers, PointerButton};
        for kind in 0..3 {
            let ctx = egui::Context::default();
            ctx.options_mut(|o| o.max_passes = 1.try_into().unwrap());
            ui::install_fonts(&ctx);
            let mut bp = BigPicture::new(&ctx);
            let tab = if kind == 0 { DetailTab::GameInfo } else { DetailTab::YourStuff };
            let mut model = sample_game_model(tab);
            model.achievements.clear();
            model.achievements_total = 0;
            model.achievements_unlocked = 0;
            model.dlc_count = 0;
            bp.open(Page::Game(model.app_id), 1.0);
            bp.steam_detail_tab = tab;
            let scope = DetailNavScope { owner: 41, epoch: 3, app: model.app_id,
                visit: bp.page_focus_epoch, arrived: bp.page_since.to_bits(), tab, language: detail_language() };
            let id = match kind {
                0 => Id::unique(("bp-steam-detail-info-compat", model.app_id)),
                1 => Id::unique(("bp-steam-detail-media", model.app_id)),
                _ => scope.focus_id(DetailNavTarget::Achievements),
            };
            let screen = Rect::from_min_size(Pos2::ZERO, vec2(960.0, 1500.0));
            let area = Rect::from_min_size(pos2(40.0, 50.0), vec2(680.0, 1.0));
            let view = AchievementView { read: AchievementRead::Ready, keep_summary: false,
                retry: None, show_rarity: false, hidden_locked_count: 0, disclosed_total: Some(1) };
            let step = |bp: &mut BigPicture, clip, tab_scope, scope: DetailNavScope, press,
                events, view: AchievementView| {
                let mut opened = false;
                let mut rect = None;
                let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), focused: true,
                    events, ..Default::default() }, |ui| {
                    bp.recording_fresh_a = press;
                    bp.focus.begin(ui, None, press);
                    if kind == 0 {
                        opened = draw_game_info_tab(bp, ui, area, clip, &model, 1.25,
                            false, tab_scope).1 == Some(GameDetailAction::OpenCompatibilityDetails);
                    } else {
                        let mut aux = None;
                        let nav = DetailNavView { scope: Some(scope), achievement_scope: Some((scope, false)), tab_scope,
                            interactive: true, ..Default::default() };
                        let (_, action, _) = draw_your_stuff_tab(bp, ui, area, clip, &model, 1.25, false,
                            Some(view), nav, &mut aux);
                        opened = if kind == 1 { action == Some(GameDetailAction::OpenMedia) }
                            else { matches!(aux, Some(DetailAuxiliary::Navigate(intent))
                                if intent.achievement_page() == Some(Page::Embedded("achievements".into(), Some(model.app_id.to_string())))) };
                    }
                    rect = ui.ctx().read_response(id).map(|r| r.rect);
                });
                crate::test_textures::finish_frame(&ctx, &mut out);
                (opened, rect)
            };
            let a = Some(Id::new(("tab", 3, tab)));
            let b = Some(Id::new(("tab", 4, tab)));
            bp.focus.current = Some(id);
            let (_, r) = step(&mut bp, screen, a, scope, false, vec![], view);
            let row = r.expect("actual painted body control");
            assert!(!step(&mut bp, Rect::NOTHING, a, scope, true, vec![], view).0);
            assert!(bp.focus.moved);
            let partial = Rect::from_min_max(pos2(screen.left(), row.center().y), screen.max);
            let point = pos2(row.center().x, row.center().y + 3.0);
            let contact = |pressed| vec![Event::PointerMoved(point), Event::PointerButton {
                pos: point, button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE },
                Event::Touch { device_id: egui::TouchDeviceId(1), id: egui::TouchId(1), pos: point,
                    phase: if pressed { egui::TouchPhase::Start } else { egui::TouchPhase::End }, force: None }];
            assert!(!step(&mut bp, partial, a, scope, false, vec![], view).0);
            assert!(!step(&mut bp, partial, a, scope, false, contact(true), view).0);
            assert!(!step(&mut bp, partial, a, scope, false, contact(false), view).0);
            assert!(!step(&mut bp, screen, None, scope, true, vec![], view).0);
            bp.focus.by_pointer = false;
            assert!(!step(&mut bp, screen, a, scope, true, vec![], view).0);
            assert!(step(&mut bp, screen, a, scope, true, vec![], view).0);
            assert!(!step(&mut bp, screen, a, scope, false, contact(true), view).0);
            assert!(!step(&mut bp, screen, b, scope, false, contact(false), view).0, "old held contact");
            assert!(!step(&mut bp, screen, b, scope, false, vec![], view).0);
            assert!(!step(&mut bp, screen, b, scope, false, contact(true), view).0);
            assert!(step(&mut bp, screen, b, scope, false, contact(false), view).0);
            assert!(!step(&mut bp, screen, b, scope, false, vec![], view).0);
            if kind == 2 {
                let intent = DetailNavIntent { scope, target: DetailNavTarget::Achievements };
                bp.open(intent.achievement_page().unwrap(), 2.0);
                bp.back(3.0);
                assert_eq!(bp.page(), Page::Game(model.app_id));
                assert_eq!(bp.steam_detail_tab, tab);
                assert_eq!(bp.focus.current, Some(id));
                let current = DetailNavScope { epoch: 4, ..scope };
                assert!(!step(&mut bp, screen, b, current, true, vec![], view).0);
                for read in [AchievementRead::Empty, AchievementRead::Unavailable, AchievementRead::Loading] {
                    assert!(!AchievementView { read, ..view }.has_destination());
                    assert!(!step(&mut bp, screen, a, scope, true, vec![], AchievementView { read, ..view }).0);
                    assert!(!bp.focus.exists(id));
                }
            }
        }
    }

    #[test]
    fn w52_detail_community_guides_only_accept_fresh_visible_current_surface() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        ctx.options_mut(|o| o.max_passes = 1.try_into().unwrap());
        ui::install_fonts(&ctx);
        let mut bp = BigPicture::default();
        let view = Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 720.0));
        let area = Rect::from_min_size(pos2(54.0, 100.0), vec2(580.0, 1.0));
        let model = sample_game_model(DetailTab::Community);
        let id = Id::unique(("bp-steam-detail-comm-guides", model.app_id));
        let a = Id::new(("community-fixture", model.app_id, 7u64));
        let b = Id::new(("community-fixture", model.app_id, 8u64));
        bp.focus.current = Some(id);
        let root = egui::ViewportId::ROOT;
        let mut step_in = |bp: &mut BigPicture, viewport: egui::ViewportId, scope, clip, press, fresh| {
            let mut result = None;
            let mut input = egui::RawInput { viewport_id: viewport, screen_rect: Some(view), focused: true, ..Default::default() };
            if viewport != root {
                input.viewports.entry(viewport).or_default().parent = Some(root);
            }
            let mut out = ctx.run_ui(input, |ui| {
                bp.recording_fresh_a = fresh;
                bp.focus.begin(ui, None, press);
                result = draw_community_tab(bp, ui, area, clip, &model, 1.5, false, &[], false,
                    Some(CommunityAdmission { scope, workshop_scope: None })).1;
            });
            textures.finish(&mut out);
            assert_eq!(bp.focus.current, Some(id));
            assert!(bp.focus.exists(id));
            result
        };
        let mut step = |bp: &mut BigPicture, scope, clip, press, fresh| step_in(bp, root, scope, clip, press, fresh);
        // Frame zero is a real presentation. Its witness belongs to this
        // exact visit: accept a new edge here but not on either change of visit.
        assert_eq!(step(&mut bp, Some(a), view, false, false), None);
        assert_eq!(step(&mut bp, Some(a), view, true, true), Some(GameDetailAction::OpenGuides));
        assert_eq!(step(&mut bp, Some(b), view, true, true), None);
        assert_eq!(step(&mut bp, Some(a), view, true, true), None);
        assert_eq!(step(&mut bp, Some(a), view, true, false), None);
        assert_eq!(step(&mut bp, Some(a), view, true, true), Some(GameDetailAction::OpenGuides));
        bp.focus.pause_frame();
        assert_eq!(step(&mut bp, Some(a), view, true, true), None);
        assert_eq!(step(&mut bp, Some(a), view, true, true), Some(GameDetailAction::OpenGuides));
        assert_eq!(step(&mut bp, Some(b), view, true, true), None);
        assert_eq!(step(&mut bp, Some(b), Rect::NOTHING, true, true), None);
        assert!(bp.focus.moved, "offscreen confirm requests reveal");
        assert_eq!(step(&mut bp, Some(b), view, true, true), None);
        assert_eq!(step(&mut bp, Some(b), view, true, true), Some(GameDetailAction::OpenGuides));
        assert_eq!(step(&mut bp, None, view, true, true), None);

        // Same app, scope and row bounds on another window are not a
        // transferable presentation. Both switches need a real local paint.
        let other = egui::ViewportId::from_hash_of("community-guides-detached");
        assert_eq!(step(&mut bp, Some(b), view, false, false), None);
        assert_eq!(step_in(&mut bp, other, Some(b), view, true, true), None);
        assert_eq!(step_in(&mut bp, other, Some(b), view, true, true), Some(GameDetailAction::OpenGuides));
        assert_eq!(step_in(&mut bp, root, Some(b), view, true, true), None);
        assert_eq!(step_in(&mut bp, root, Some(b), view, true, true), Some(GameDetailAction::OpenGuides));
    }

    #[test]
    fn store_screenshot_header_uses_the_active_catalog() {
        // Isolate the process-wide language setting from other UI tests.
        const CHILD: &str = "AURORA_TEST_STORE_SCREENSHOT_HEADER_LOCALES";
        if std::env::var_os(CHILD).is_none() {
            let thread = std::thread::current();
            let name = thread.name().expect("named test thread");
            let result = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", name]).env(CHILD, "1").output().unwrap();
            let stdout = String::from_utf8_lossy(&result.stdout);
            assert!(result.status.success() && stdout.contains("1 passed"),
                "{stdout}{}", String::from_utf8_lossy(&result.stderr));
            return;
        }

        let model = sample_game_model(DetailTab::Community);
        let shots = [StoreShot::fixture(model.app_id, 0, crate::builtin::store::StoreShotKey {
            full: String::new(), thumb: String::new(),
        })];
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0));
        for lang in i18n::Lang::ALL {
            i18n::set_language(lang);
            let expected = t!("Store screenshots");
            assert!(!expected.trim().is_empty(), "{lang:?}: empty gallery title");
            let mut bp = BigPicture::default();
            let ctx = egui::Context::default();
            let mut textures = crate::test_textures::FrameTextures::default();
            ui::install_fonts(&ctx);
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                // An empty card clip suppresses artwork requests; headers paint on the panel.
                bp.focus.begin(ui, None, false);
                let _ = draw_community_tab(&mut bp, ui, screen, Rect::NOTHING, &model, 1.0, true, &shots, false, None);
            });
            textures.finish(&mut out);
            let header = expected.to_uppercase();
            assert!(flatten_clipped_shapes(&out.shapes).iter().any(|shape|
                matches!(shape, Shape::Text(text) if text.galley.text() == header.as_str())
            ), "{lang:?}: missing gallery header {expected:?}");
        }
    }

    #[test]
    fn m29g_detail_gallery_keeps_passive_states_and_retires_old_focus() {
        let ctx = egui::Context::default();
        ctx.options_mut(|o| o.max_passes = 1.try_into().unwrap());
        ui::install_fonts(&ctx);
        let mut bp = BigPicture::default();
        let model = sample_game_model(DetailTab::Community);
        let view = Rect::from_min_size(Pos2::ZERO, vec2(300.0, 1100.0));
        let rect = Rect::from_min_size(pos2(14.0, 45.0), vec2(251.0, 1.0));
        let shot = StoreShot::fixture(model.app_id, 7, crate::builtin::store::StoreShotKey {
            full: "https://example.invalid/shot/full.png".into(), thumb: "https://example.invalid/shot/thumb.png".into(),
        });
        let id = Id::unique(("bp-steam-detail-store-shot", model.app_id, &shot.key));
        let hub = Id::unique(("bp-steam-detail-comm-hub", model.app_id));
        let allowed = Some(CommunityAdmission { scope: Some(Id::new("same-tab")), workshop_scope: None });
        let tick = |bp: &mut BigPicture, feed, app, press| {
            let (shots, notice) = detail_store_gallery(feed, app);
            let mut result = None;
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(view), focused: true, ..Default::default() }, |ui| {
                bp.recording_fresh_a = press;
                bp.focus.begin(ui, None, press);
                let (h, act) = draw_community_tab_observed(bp, ui, rect, view, &model, 1.20, false, &shots,
                    false, allowed, DetailCommunityRead { compact_gallery: true, gallery_notice: notice, ..Default::default() });
                assert!(h.is_finite() && h > 0.0 && h < view.height(), "wrapped compact layout");
                result = act;
            });
            crate::test_textures::finish_frame(&ctx, &mut out);
            if let Some(notice) = notice {
                let expected = format!("{}: {}", t!("Store screenshots"), notice.label());
                assert!(flatten_clipped_shapes(&out.shapes).iter().any(|shape|
                    matches!(shape, Shape::Text(t) if t.galley.text() == expected)));
                assert!(!bp.focus.exists(id), "notice is not a photo control");
            }
            (result, notice)
        };
        let ready = || StoreShotFeed::Ready(vec![shot.clone()]);
        bp.focus.current = Some(id);
        assert!(tick(&mut bp, ready(), model.app_id, false).0.is_none());
        assert!(tick(&mut bp, ready(), model.app_id, false).0.is_none());
        assert_eq!(tick(&mut bp, ready(), model.app_id, true).0, Some(GameDetailAction::OpenStoreShot(shot.clone())));
        for (feed, expected) in [(StoreShotFeed::Waiting, GalleryNotice::Waiting), (StoreShotFeed::Empty, GalleryNotice::Empty),
            (StoreShotFeed::Failed, GalleryNotice::Failed), (StoreShotFeed::Unavailable, GalleryNotice::Unavailable)] {
            assert_eq!(tick(&mut bp, feed, model.app_id, false), (None, Some(expected)));
            assert_eq!(bp.focus.current, Some(hub));
        }
        assert_eq!(tick(&mut bp, ready(), model.app_id + 1, false).1, Some(GalleryNotice::Unavailable));
        bp.focus.current = Some(id);
        assert!(tick(&mut bp, ready(), model.app_id, true).0.is_none());
        assert_eq!(tick(&mut bp, ready(), model.app_id, true).0, Some(GameDetailAction::OpenStoreShot(shot)));
    }

    #[test]
    fn w194_gap2_gallery_opens_original_filtered_shot_not_grid_position() {
        let mut bp = BigPicture::default();
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let view = Rect::from_min_size(Pos2::ZERO, vec2(1920.0,1080.0));
        let model = sample_game_model(DetailTab::Community);
        let sources = [2, 5].map(|n| StoreShot::fixture(
            model.app_id, n, crate::builtin::store::StoreShotKey {
                full: format!("https://example.invalid/full/{n}.png"),
                thumb: format!("https://example.invalid/thumb/{n}.png"),
            },
        ));
        let mut result = None;
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(view), ..Default::default() }, |ui| {
            let rect = Rect::from_min_size(pos2(54.0,200.0), vec2(1812.0,1.0));
            bp.focus.current = Some(Id::unique(("bp-steam-detail-store-shot", model.app_id, &sources[1].key)));
            bp.focus.begin(ui, None, true);
            // Offscreen target retains pad activation without initiating a fetch.
            result = draw_community_tab(&mut bp, ui, rect, Rect::NOTHING, &model, 1.8, true, &sources, false, None).1;
        });
        textures.finish(&mut out);
        assert_eq!(result, Some(GameDetailAction::OpenStoreShot(sources[1].clone())));
    }

    #[test]
    fn w195_gap14_demo_card_and_real_post_keep_separate_focus_and_actions() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let mut bp = BigPicture::default();
        let view = Rect::from_min_size(Pos2::ZERO, vec2(1920.,1080.));
        let area = Rect::from_min_size(pos2(54.,200.),vec2(1812.,1.));
        let mut model = sample_game_model(DetailTab::Activity);
        model.full_game = Some((142,"Parent fixture".into()));
        model.activities[0].open_news_index = Some(9);
        for (id, action) in [
            (Id::unique(("w195-full-game-store",model.app_id,142u32)),GameDetailAction::OpenFullGameStore),
            (Id::unique(("bp-steam-detail-activity-post",model.app_id,0usize)),GameDetailAction::OpenNewsPost(9)),
        ] {
            let mut actual = None;
            let mut out = ctx.run_ui(egui::RawInput { screen_rect:Some(view), ..Default::default() }, |ui| {
                bp.focus.current=Some(id);bp.focus.begin(ui,None,true);
                actual=draw_activity_tab(&mut bp,ui,area,Rect::NOTHING,&model,1.8,true,false, None, None, true).1;
            });
            textures.finish(&mut out);
            assert_eq!(actual,Some(action));
        }
    }

    #[test]
    fn w53_publisher_receipt_paints_independently_without_focus_or_stale_gid() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        ctx.options_mut(|o| o.max_passes = 1.try_into().unwrap());
        ui::install_fonts(&ctx);
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 960.0));
        let mut model = sample_game_model(DetailTab::Activity);
        model.friends_playing.clear();
        model.full_game = None;
        model.has_community_news_page = false;
        let stale = Id::new("m34n-stale-publisher");
        model.activities = vec![DetailActivityItem {
            title: "Old publisher post".into(), subtitle: String::new(),
            open_news_index: Some(7), news_focus: Some(stale), event_time: Some(100), image: None,
        }];
        let social = Re5Social {
            activity: vec![Re5Activity {
                target: DetailActivityTarget { actor: 41, event: Id::new("fixture-social") },
                item: DetailActivityItem {
                    title: "Social row".into(), subtitle: String::new(), open_news_index: None,
                    news_focus: None, event_time: Some(101), image: None,
                },
                time: 101, avatar: None, inline_game_at: None, user_status: false,
                comments_snapshot: None, comments_source_known: false,
            }], ..Default::default()
        };
        for lang in [i18n::Lang::SimplifiedChinese, i18n::Lang::English] {
            crate::builtin::with_language(lang, || {
                for s in [1.0_f32, 1.42, 1.5] {
                    let mut bp = BigPicture::default();
                    let area = Rect::from_min_size(pos2(32.0, 60.0), vec2(840.0, 1.0));
                    let mut frame = |read, clip: Rect, area: Rect, press| {
                        let mut drawn = None;
                        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen),
                            ..Default::default() }, |ui| {
                            bp.focus.begin(ui, None, press);
                            let mut aux = None;
                            let (height, action) = draw_activity_tab_observed(&mut bp, ui, area, clip,
                                &model, s, false, true, Some(&social), None, false,
                                DetailNavView { publisher_read: Some(read), interactive: true,
                                    tab_scope: Some(Id::new("fixture-news-tab")), ..Default::default() }, &mut aux);
                            drawn = Some((height, action, aux.is_some(), bp.focus.exists(stale)));
                        });
                        textures.finish(&mut out);
                        let labels: Vec<_> = flatten_clipped_shapes(&out.shapes).iter().filter_map(|shape|
                            match shape { egui::Shape::Text(t) => Some(t.galley.job.text.clone()), _ => None }).collect();
                        (drawn.unwrap(), labels)
                    };
                    for (receipt, expected) in [
                        (Ok(None), PublisherNewsRead::Pending),
                        (Err(()), PublisherNewsRead::Unavailable),
                        (Ok(Some(0)), PublisherNewsRead::ConfirmedEmpty),
                    ] {
                        let read = PublisherNewsRead::from_receipt(receipt, true);
                        assert_eq!(read, expected);
                        let label = read.label().unwrap();
                        let ((height, action, aux, focus), labels) = frame(read, screen, area, false);
                        assert!(height > 0.0 && action.is_none() && !aux && !focus);
                        assert!(labels.iter().any(|text| text == &label));
                        assert!(labels.iter().any(|text| text.contains("Social row")));
                        assert!(!labels.iter().any(|text| text.contains("Old publisher post")));
                        let ((hidden_height, action, aux, focus), labels) =
                            frame(read, Rect::NOTHING, area, true);
                        assert_eq!(hidden_height, height);
                        assert!(action.is_none() && !aux && !focus);
                        assert!(!labels.iter().any(|text| text == &label));
                        // Read-only receipt measured in narrow geometry even
                        // when translated text wraps, without action authority.
                        let narrow = Rect::from_min_size(area.min, vec2(150.0, 1.0));
                        let ((narrow_h, action, aux, focus), _) = frame(read, screen, narrow, true);
                        assert!(narrow_h > 0.0 && action.is_none() && !aux && !focus);
                    }
                    assert_eq!(PublisherNewsRead::from_receipt(Ok(Some(4)), false), PublisherNewsRead::Unavailable);
                    assert!(PublisherNewsRead::Ready.label().is_none());
                    let ((_, _, _, focus), labels) = frame(PublisherNewsRead::Ready, screen, area, false);
                    assert!(focus);
                    assert!(labels.iter().any(|text| text.contains("Old publisher post")));
                    assert!(labels.iter().any(|text| text.contains("Social row")));
                }
            });
        }
    }

    #[test]
    fn w53_publisher_pending_receipt_preserves_real_activity_bottom_and_return() {
        use super::super::super::focus::{Dir, Place, Scroller};
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let view = Rect::from_min_size(Pos2::ZERO, vec2(960.0, 235.0));
        let clip = Rect::from_min_max(pos2(0.0, 60.0), view.max);
        let mut model = sample_game_model(DetailTab::Activity);
        model.friends_playing.clear();
        model.full_game = None;
        model.has_community_news_page = true;
        let news = Id::unique(("bp-steam-detail-activity-news", model.app_id));
        let stale = Id::new("m34n-retired-publisher");
        let readonly = DetailActivityItem {
            title: "Synthetic activity".into(), subtitle: String::new(),
            open_news_index: None, news_focus: None, event_time: None, image: None,
        };
        model.activities = vec![DetailActivityItem {
            title: "Stale publisher".into(), open_news_index: Some(9), news_focus: Some(stale),
            ..readonly.clone()
        }];
        model.activities.extend(std::iter::repeat_n(readonly, 20));
        let mut bp = BigPicture::default();
        let mut sc = Scroller::default();
        let mut frame = |bp: &mut BigPicture, sc: &mut Scroller, dir, press| {
            let mut input = Some((dir, press));
            let mut result = None;
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(view), ..Default::default() }, |ui| {
                let Some((dir, press)) = input.take() else { return; };
                let g = DetailReveal { app: model.app_id, pass: ui.ctx().cumulative_pass_nr(),
                    viewport: ui.ctx().viewport_id(), epoch: bp.page_focus_epoch, foreground: view,
                    body: clip, pinned_body_top: clip.top(), pinned: true, painted_scroll: sc.pos, scale: 1.5 };
                ui.ctx().data_mut(|d| d.insert_temp(Id::unique("native-detail-reveal"), g));
                bp.focus.begin(ui, dir, press);
                let area = Rect::from_min_size(pos2(32.0, 60.0 - sc.pos), vec2(840.0, 1.0));
                let mut aux = None;
                let (height, action) = draw_activity_tab_observed(bp, ui, area, clip, &model,
                    1.5, true, true, None, None, false, DetailNavView {
                        publisher_read: Some(PublisherNewsRead::Pending), interactive: true,
                        tab_scope: Some(Id::new("fixture-news-tab")), ..Default::default()
                    }, &mut aux);
                if bp.focus.moved && let (Some(id), Some((rect, Place::Page))) = (bp.focus.current, bp.focus.focused()) {
                    g.reveal(sc, id, rect);
                }
                sc.clamp(height + 60.0, view.height());
                sc.pos = sc.target;
                result = Some((action, aux.is_some(), bp.focus.exists(stale)));
            });
            textures.finish(&mut out);
            let (action, aux, stale_focus) = result.unwrap();
            assert!(!aux && !stale_focus);
            action
        };
        bp.focus.current = Some(news);
        assert!(frame(&mut bp, &mut sc, None, false).is_none());
        for ordinal in 0usize..20 {
            assert!(frame(&mut bp, &mut sc, Some(Dir::Down), false).is_none());
            assert_eq!(bp.focus.current, Some(Id::new(("detail-activity-read-stop", model.app_id,
                bp.page_focus_epoch, ordinal, None::<u64>))));
        }
        assert!(sc.pos > view.height() * 5.0);
        assert!(frame(&mut bp, &mut sc, None, true).is_none());
        // A parked old article or offscreen real link cannot own the press.
        bp.focus.current = Some(news);
        assert!(frame(&mut bp, &mut sc, None, true).is_none());
        bp.focus.current = Some(Id::new(("detail-activity-read-stop", model.app_id,
            bp.page_focus_epoch, 19usize, None::<u64>)));
        for _ in 0..20 {
            assert!(frame(&mut bp, &mut sc, Some(Dir::Up), false).is_none());
        }
        assert_eq!(bp.focus.current, Some(news));
        assert!(sc.pos < view.height());
    }

    #[test]
    fn w19_activity_read_tail_reaches_bottom_and_returns_to_real_news() {
        use super::super::super::focus::{Dir, Place, Scroller};
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let view = Rect::from_min_size(Pos2::ZERO, vec2(960.0, 235.0));
        let clip = Rect::from_min_max(pos2(0.0, 60.0), view.max);
        let mut model = sample_game_model(DetailTab::Activity);
        model.friends_playing.clear();
        model.full_game = None;
        model.has_community_news_page = false;
        let news = Id::new("w19-real-post");
        let read_only = DetailActivityItem {
            title: "Synthetic activity".into(), subtitle: String::new(),
            open_news_index: None, news_focus: None, event_time: None, image: None,
        };
        model.activities = vec![DetailActivityItem {
            title: "Synthetic article".into(), open_news_index: Some(7), news_focus: Some(news),
            ..read_only.clone()
        }];
        model.activities.extend(std::iter::repeat_n(read_only.clone(), 20));
        let mut bp = BigPicture::default();
        let mut sc = Scroller::default();
        let mut make_frame = |bp: &mut BigPicture, sc: &mut Scroller, model: &GameDetailModel, dir, press| {
            let mut input = Some((dir, press));
            let mut result = None;
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(view), ..Default::default() }, |ui| {
                let Some((dir, press)) = input.take() else { return; };
                let ctx = ui.ctx();
                let g = DetailReveal { app: model.app_id, pass: ctx.cumulative_pass_nr(),
                    viewport: ctx.viewport_id(), epoch: bp.page_focus_epoch, foreground: view,
                    body: clip, pinned_body_top: clip.top(), pinned: true, painted_scroll: sc.pos, scale: 1.5 };
                ctx.data_mut(|d| d.insert_temp(Id::unique("native-detail-reveal"), g));
                bp.focus.begin(ui, dir, press);
                let area = Rect::from_min_size(pos2(32.0, 60.0 - sc.pos), vec2(840.0, 1.0));
                let (height, outcome) = draw_activity_tab(bp, ui, area, clip, model, 1.5, true, true, None, None, false);
                result = outcome;
                if bp.focus.moved && let (Some(id), Some((rect, Place::Page))) = (bp.focus.current, bp.focus.focused()) {
                    g.reveal(sc, id, rect);
                }
                sc.clamp(height + 60.0, view.height());
                sc.pos = sc.target; // Settle each step without a timer or visible device.
            });
            textures.finish(&mut out);
            result
        };
        bp.focus.current = Some(news);
        assert!(make_frame(&mut bp, &mut sc, &model, None, false).is_none());
        for ordinal in 1usize..=20 {
            assert!(make_frame(&mut bp, &mut sc, &model, Some(Dir::Down), false).is_none());
            assert_eq!(bp.focus.current, Some(Id::new(("detail-activity-read-stop", model.app_id,
                bp.page_focus_epoch, ordinal, None::<u64>))));
        }
        assert!(sc.pos > view.height() * 5.0);
        assert!(make_frame(&mut bp, &mut sc, &model, None, true).is_none());
        bp.focus.current = Some(news); // a parked original action is above the real clip
        assert!(make_frame(&mut bp, &mut sc, &model, None, true).is_none());
        bp.focus.current = Some(Id::new(("detail-activity-read-stop", model.app_id, bp.page_focus_epoch, 20usize, None::<u64>)));
        for _ in 0..20 {
            assert!(make_frame(&mut bp, &mut sc, &model, Some(Dir::Up), false).is_none());
        }
        assert_eq!(bp.focus.current, Some(news));
        assert!(sc.pos < view.height());
        model.activities.truncate(1);
        assert!(make_frame(&mut bp, &mut sc, &model, None, false).is_none());
        assert!(make_frame(&mut bp, &mut sc, &model, Some(Dir::Down), false).is_none());
        assert_eq!(bp.focus.current, Some(news)); // an empty suffix adds no stop
        bp.focus = Default::default();
        model.activities = vec![read_only; 20];
        sc = Default::default();
        assert!(make_frame(&mut bp, &mut sc, &model, None, false).is_none());
        assert!(make_frame(&mut bp, &mut sc, &model, Some(Dir::Down), false).is_none());
        assert_eq!(bp.focus.current, Some(Id::new(("detail-activity-read-stop", model.app_id,
            bp.page_focus_epoch, 0usize, None::<u64>))));
        assert!(make_frame(&mut bp, &mut sc, &model, None, true).is_none());
    }

    #[test]
    fn a_late_offscreen_activity_keeps_focus_without_opening_until_visible() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let view = Rect::from_min_size(Pos2::ZERO,vec2(1280.0,800.0));
        let mut model = sample_game_model(DetailTab::Activity);
        model.friends_playing.clear();
        model.full_game = None;
        let item = DetailActivityItem { title: "Article".into(), subtitle: String::new(),
            open_news_index: Some(13), news_focus: None, event_time: None, image: None };
        model.activities = vec![item; 12];
        let id = Id::unique(("bp-steam-detail-activity-post",model.app_id,11usize));
        let mut bp = BigPicture::default();
        let mut frame = ctx.run_ui(egui::RawInput { screen_rect:Some(view), ..Default::default() },|ui|{
            bp.focus.current = Some(id);
            bp.focus.begin(ui,None,true);
            let (_,action) = draw_activity_tab(&mut bp,ui,view.translate(vec2(0.,900.)),view,&model,1.,true,false, None, None, true);
            assert_eq!(action,None);
            assert!(bp.focus.focused().is_some_and(|(r,_)| !r.intersects(view)));
        });
        textures.finish(&mut frame);
    }

    #[test]
    fn w52_news_visible_current_target_requires_fresh_confirm() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        ui::install_fonts(&ctx);
        let view = Rect::from_min_size(Pos2::ZERO,vec2(960.0,740.0));
        let area = Rect::from_min_size(pos2(50.0,120.0),vec2(860.0,1.0));
        let mut model = sample_game_model(DetailTab::Activity);
        model.friends_playing.clear();
        model.full_game = None;
        model.has_community_news_page = false;
        let id=Id::new("w52-current-public-news");
        model.activities=vec![DetailActivityItem { title:"Synthetic local headline".into(),
            subtitle:String::new(),open_news_index:Some(13),news_focus:Some(id),event_time:None,image:None }];
        let mut bp=BigPicture::default();
        let mut draw=|bp:&mut BigPicture,area:Rect,clip:Rect,press:bool| {
            let mut result=None;
            let mut frame=ctx.run_ui(egui::RawInput{screen_rect:Some(view),..Default::default()},|ui| {
                bp.focus.current=Some(id);
                bp.focus.begin(ui,None,press);
                bp.recording_fresh_a=press;
                result=draw_activity_tab(bp,ui,area,clip,&model,1.0,false,true,None,None,true).1;
                assert_eq!(bp.focus.current,Some(id));
            });
            textures.finish(&mut frame);
            result
        };
        assert_eq!(draw(&mut bp,area.translate(vec2(0.0,900.0)),view,true),None);
        assert_eq!(draw(&mut bp,area,view,true),None);
        assert_eq!(draw(&mut bp,area,view,false),None);
        assert_eq!(draw(&mut bp,area,view,true),Some(GameDetailAction::OpenNewsPost(13)));
        assert_eq!(draw(&mut bp,area.translate(vec2(0.0,8.0)),view,true),None);
        bp.page_focus_epoch=bp.page_focus_epoch.wrapping_add(1);
        assert_eq!(draw(&mut bp,area,view,true),None);
        assert_eq!(draw(&mut bp,area,view,false),None);
        assert_eq!(draw(&mut bp,area,view,true),Some(GameDetailAction::OpenNewsPost(13)));
    }

    #[test]
    fn w201_activity_news_navigation_respects_demo_post_grouping() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let view = Rect::from_min_size(Pos2::ZERO, vec2(1920., 1080.));
        let area = Rect::from_min_size(pos2(54., 200.), vec2(1812., 1.));
        let mut model = sample_game_model(DetailTab::Activity);
        model.full_game = Some((142, "Parent fixture".into()));
        model.friends_playing.clear();
        model.has_community_news_page = true;
        model.activities[0].open_news_index = Some(9);
        let news = Id::unique(("bp-steam-detail-activity-news", model.app_id));
        let post = Id::unique(("bp-steam-detail-activity-post", model.app_id, 0usize));
        for group_demo_posts in [false, true] {
            let mut positions = Vec::new();
            for (id, expected) in [(post, GameDetailAction::OpenNewsPost(9)),
                                    (news, GameDetailAction::OpenCommunityNews)] {
                let mut bp = BigPicture::default();
                let mut position = None;
                let mut frame = ctx.run_ui(egui::RawInput { screen_rect: Some(view), ..Default::default() }, |ui| {
                    bp.focus.current = Some(id);
                    bp.focus.begin(ui, None, true);
                    let (_, action) = draw_activity_tab(&mut bp, ui, area, Rect::NOTHING, &model, 1.8, group_demo_posts, false, None, None, true);
                    // Demo-specific full-game card remains its separate legacy route.
                    if group_demo_posts && matches!(expected,GameDetailAction::OpenNewsPost(_)) {
                        assert_eq!(action.as_ref(),Some(&expected));
                    } else {
                        assert_eq!(action,None);
                    }
                    position = bp.focus.focused().map(|(rect, _)| rect);
                });
                textures.finish(&mut frame);
                positions.push(position.expect("registered focus target"));
            }
            if group_demo_posts { assert!(positions[0].bottom() <= positions[1].top()); }
            else { assert!(positions[1].bottom() <= positions[0].top()); }
        }
    }

    #[test]
    fn w32_detail_story_caption_elides_at_both_parent_edges() {
        let title = "超长活动标题 LongUnbrokenEventTitle".repeat(8);
        for (physical, density) in [(vec2(1920.0, 1080.0), 1.5), (vec2(1280.0, 720.0), 1.0)] {
            let screen = Rect::from_min_size(Pos2::ZERO, physical / density);
            let rect = Rect::from_min_size(pos2(42.0, 160.0), vec2(280.0, 180.0));
            let mut clip = rect;
            clip.min.x += 40.0;
            clip.max.x -= 76.0;
            let ctx = egui::Context::default();
            let mut textures = crate::test_textures::FrameTextures::default();
            let mut bp = BigPicture::default();
            let mut input = egui::RawInput { screen_rect: Some(screen), ..Default::default() };
            input.viewports.get_mut(&egui::ViewportId::ROOT).unwrap().native_pixels_per_point = Some(density);
            let mut out = ctx.run_ui(input, |ui| {
                bp.focus.begin(ui, None, false);
                gap2_card(&mut bp, ui, rect, clip, Id::unique("w32-story"), &title, None, "", None, 1.0);
            });
            textures.finish(&mut out);
            assert!(flatten_clipped_shapes(&out.shapes).iter().any(|s| matches!(s, Shape::Text(t)
                if t.galley.text() == title.as_str() && t.galley.elided
                && clip.expand(0.5).contains_rect(t.galley.rect.translate(t.pos.to_vec2())))));
        }
    }

    #[test]
    fn w194_gap2_live_cards_return_the_original_news_and_community_actions() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let mut bp = BigPicture::default();
        let view = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0));
        let area = Rect::from_min_size(pos2(54.0, 200.0), vec2(1812.0, 1.0));
        let mut model = sample_game_model(DetailTab::Community);
        model.friends_playing.clear(); model.has_community_news_page = false;
        model.activities[0].open_news_index = Some(7);
        // An offscreen art test must not initiate image loading.
        model.activities[0].image = Some("https://example.invalid/event.png".into());
        for (community, source, wanted) in [
            (true, Id::unique(("bp-steam-detail-comm-guides", model.app_id)), GameDetailAction::OpenGuides),
            (false, Id::unique(("bp-steam-detail-activity-post", model.app_id, 0usize)), GameDetailAction::OpenNewsPost(7)),
        ] {
            let mut result = None;
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(view), ..Default::default() }, |ui| {
                bp.focus.current = Some(source);
                bp.focus.begin(ui, None, true);
                result = if community { draw_community_tab(&mut bp, ui, area, view, &model, 1.8, true, &[], false, None).1 }
                    else { draw_activity_tab(&mut bp, ui, area, Rect::NOTHING, &model, 1.8, true, false, None, None, true).1 };
            });
            textures.finish(&mut out);
            assert_eq!(result, if community {Some(wanted)} else {None});
        }
    }

    #[test]
    fn w28_odin_detail_tabs_hide_unverified_ornaments_and_keep_real_pointer_activation() {
        use super::super::super::focus::Focus;
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        ui::install_fonts(&ctx);
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0));
        let view = Rect::from_min_max(pos2(0.0, 72.0), pos2(1920.0, 1008.0));
        let strip = Rect::from_min_size(pos2(54.0, 696.0), vec2(1812.0, 79.2));
        let mut model = sample_game_model(DetailTab::Activity);
        model.friends_playing = vec![DetailFriendPlaying { name: "Fixture".into(), in_game_now: true, avatar: None }];
        model.achievements_unlocked = 1;
        model.achievements_total = 2;
        model.activities = vec![DetailActivityItem {
            title: "Old activity fixture".into(), subtitle: String::new(), open_news_index: None, news_focus: None, event_time: None, image: None,
        }];
        let (tabs, compact) = crate::builtin::with_language(i18n::Lang::SimplifiedChinese, || {
            let tabs = detail_tab_items(&model, true);
            let compact = detail_tab_items(&model, false);
            assert_eq!(tabs[0].label, "活动");
            (tabs, compact)
        });
        assert_eq!(tabs.each_ref().map(|tab| tab.id), DetailTab::ALL.map(DetailTab::id));
        assert!(tabs.iter().all(|tab| tab.count.is_none() && !tab.unread_dot));
        crate::builtin::with_language(i18n::Lang::English, || {
            assert_eq!(detail_tab_items(&model, true)[0].label, "Activity");
        });
        assert_eq!(compact[0].count, Some(1));
        assert_eq!(compact[1].count, Some(1));
        assert_eq!(model.friends_playing.len(), 1);
        assert_eq!(inline_achievement_progress(model.achievements_unlocked, model.achievements_total), Some((1, 0.5)));
        let badge = detail_game_info_addon(DetailCompatBadge::Verified, model.is_soundtrack, true).unwrap();
        assert_eq!(badge.index, DetailTab::GameInfo.index());
        let mut focus = Focus::default();
        let sp_tabs = [tabs[0].as_sp(), tabs[1].as_sp(), tabs[2].as_sp(), tabs[3].as_sp()];
        let mut frame = |focus: &mut Focus, time, events| {
            let mut result = (None, Rect::NOTHING);
            let mut out = ctx.run_ui(egui::RawInput {
                screen_rect: Some(screen), time: Some(time), events, ..Default::default()
            }, |ui| {
                focus.begin(ui, None, false);
                let style = DetailPaintStyle::for_frame(ui, 1.8, Some(false))
                    .with_odin_rail(true, false, view, Some(false));
                let live_addon = detail_game_info_addon(DetailCompatBadge::Verified, model.is_soundtrack, true);
                result.0 = detail_tab_strip(ui, focus, strip, view, &sp_tabs, 0, GlyphFamily::Keyboard, style, live_addon);
                for tab in &tabs {
                    let rect = ui.ctx().read_response(tab.id).expect("real tab hit").interact_rect;
                    assert!(rect.width() >= paint::MIN_HIT_TARGET_PX && rect.height() >= paint::MIN_HIT_TARGET_PX);
                }
                result.1 = ui.ctx().read_response(DetailTab::YourStuff.id()).unwrap().interact_rect;
                focus.end(&[DetailTab::Activity.id()], DetailTab::Activity.id());
            });
            textures.finish(&mut out);
            result
        };
        let p = frame(&mut focus, 1.0, vec![]).1.center();
        frame(&mut focus, 1.1, vec![egui::Event::PointerMoved(p)]);
        let edge = |pressed| egui::Event::PointerButton {
            pos: p, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE,
        };
        assert_eq!(frame(&mut focus, 1.2, vec![edge(true)]).0, None);
        assert_eq!(frame(&mut focus, 1.3, vec![edge(false)]).0, Some(DetailTab::YourStuff.index()));
    }



    #[test]
    fn w52_detail_last_played_uses_each_local_day_and_rejects_future_utc() {
        let jan1 = 1_767_225_600u64; // 2026-01-01 00:00 UTC
        let today = || i18n::steam_loc_or("#Time_Today", t!("Today"));
        let calendar = super::super::library::format_recent_calendar_date;
        for offset in [8*3600i64, -8*3600] {
            let midnight = jan1.checked_add_signed(-offset).unwrap();
            let played = midnight - 300;
            let before = midnight - 60;
            let after = midnight + 300;
            let read = |now| DetailDateContext::from_times(Some(played), true, Some(now),
                |t| t.checked_add_signed(offset));
            assert_eq!(before/86400, after/86400, "local rollover is not UTC rollover");
            assert_eq!(read(before).last_played_date(), Some(today()));
            assert_eq!(read(after).last_played_date(), Some(calendar(2025,12,31,true)));
            assert_ne!(read(before), read(after));
        }
        // Before the spring change, 04:30 UTC was still the preceding
        // local day; applying the later -4h offset would falsely say Today.
        let spring = jan1 + 66*86400;
        let played = spring + 4*3600 + 1800;
        let now = spring + 7*3600 + 1800;
        let from_spring = |t: u64| t.checked_add_signed(if t < spring + 7*3600 { -5*3600 } else { -4*3600 });
        let state = DetailDateContext::from_times(Some(played), true, Some(now), from_spring);
        assert_eq!(state.played, Some(((2026,3,7),-5*3600)));
        assert_eq!(state.today, Some(((2026,3,8),-4*3600)));
        assert_eq!(state.last_played_date(), Some(calendar(2026,3,7,false)));
        // Fall-back can have the inverse error: 04:30 under -4h and the
        // later 06:30 under -5h both belong to November 1 locally.
        let fall = jan1 + 304*86400;
        let played = fall + 4*3600 + 1800;
        let now = fall + 6*3600 + 1800;
        let state = DetailDateContext::from_times(Some(played), true, Some(now),
            |t| t.checked_add_signed(if t < fall + 6*3600 { -4*3600 } else { -5*3600 }));
        assert_eq!(state.played, Some(((2026,11,1),-4*3600)));
        assert_eq!(state.today, Some(((2026,11,1),-5*3600)));
        assert_eq!(state.last_played_date(), Some(today()));
        for (played, native, now) in [(Some(now+1),true,Some(now)), (Some(0),true,Some(now)),
            (Some(played),false,Some(now)), (Some(played),true,None), (None,true,Some(now))] {
            assert!(DetailDateContext::from_times(played,native,now,Some).last_played_date().is_none());
        }
        let unavailable = DetailDateContext::from_times(Some(played),true,Some(now), |_| None);
        assert_eq!(unavailable.last_played_date(), Some(calendar(2026,11,1,true)));
        let event = jan1-300;
        let partial = DetailDateContext::from_times(Some(event),true,Some(jan1+300),
            |t| (t==event).then(|| t+8*3600));
        assert_eq!(partial.last_played_date(), Some(calendar(2026,1,1,true)));
    }

    #[test]
    fn w52_detail_paint_cache_retires_local_midnight_offsets_and_future_eligibility() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let midnight = 1_767_225_600u64 - 8*3600;
        let played = midnight-300;
        let mut model = sample_game_model(DetailTab::Activity);
        model.last_played_unix = Some(played);
        model.last_played.clear();
        let date = |now,offset| DetailDateContext::from_times(Some(played),true,Some(now),
            |t| t.checked_add_signed(offset));
        let mut results = None;
        let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
            let view = Rect::from_min_size(Pos2::ZERO,vec2(1000.,800.));
            let style = DetailPaintStyle { native_rail: true, ..DetailPaintStyle::for_frame(ui,1.0,None) };
            let read = |date| detail_paint_model_with_date(ui,&model,view,style,true,None,false,date);
            let future = read(date(played-1,8*3600));
            let a = read(date(midnight-60,8*3600));
            let hit = read(date(midnight-30,8*3600));
            let b = read(date(midnight+300,8*3600));
            let changed_offset = read(date(midnight+300,8*3600+60));
            let shifted = read(date(midnight+300,-8*3600));
            results = Some((future,a,hit,b,changed_offset,shifted));
        });
        textures.finish(&mut out);
        let (future,a,hit,b,changed_offset,shifted) = results.unwrap();
        assert!(!std::sync::Arc::ptr_eq(&future,&a));
        assert!(std::sync::Arc::ptr_eq(&a,&hit));
        assert!(!std::sync::Arc::ptr_eq(&a,&b));
        assert!(!std::sync::Arc::ptr_eq(&b,&changed_offset));
        assert!(!std::sync::Arc::ptr_eq(&changed_offset,&shifted));
        let label = detail_last_played_label(true).to_uppercase();
        let history = |model: &DetailPaintModel| model.facts.iter().find(|f|f.label==label).map(|f|f.value.clone());
        let today = i18n::steam_loc_or("#Time_Today",t!("Today"));
        assert!(history(&future).is_none());
        assert_eq!(history(&a),Some(today.clone()));
        assert_eq!(history(&b),Some(super::super::library::format_recent_calendar_date(2025,12,31,true)));
        assert_eq!(history(&b),history(&changed_offset), "offset invalidates even with the same calendar text");
        assert_eq!(history(&shifted),Some(today));
    }

    #[test]
    fn w27_odin_detail_history_compacts_only_current_year_cn() {
        let last = 1_797_465_600; // 2026-12-17 00:00 UTC
        let now = last + 3 * 86_400;
        let previous = 1_767_225_599; // 2025-12-31 23:59 UTC
        assert_eq!(ui::calendar_date(last), (2026, 12, 17));
        let detail_last_played_date = |unix, native, now|
            DetailDateContext::from_times(Some(unix), native, now, Some).last_played_date();
        crate::builtin::with_language(i18n::Lang::SimplifiedChinese, || {
            assert_eq!(detail_last_played_date(last, true, Some(now)).as_deref(), Some("12月17日"));
            assert_eq!(detail_last_played_label(true), "最后运行日期");
            assert_eq!(detail_last_played_date(previous, true, Some(now)).as_deref(), Some("2025年12月31日"));
            assert_eq!(detail_last_played_date(last, false, Some(now)), None);
            assert_eq!(detail_last_played_date(now + 1, true, Some(now)), None);
            assert_eq!(detail_last_played_date(0, true, Some(now)), None);
            assert_eq!(detail_last_played_date(last, true, None), None);
            assert_eq!(detail_last_played_label(false), t!("Last played"));
        });
        crate::builtin::with_language(i18n::Lang::English, || {
            assert_eq!(detail_last_played_date(last, true, Some(now)).as_deref(), Some("17 Dec"));
            assert_eq!(detail_last_played_label(true), "Last Played");
        });
    }


    use super::*;
    use egui::Shape;

    fn contrasting_detail_pixels() -> egui::ColorImage {
        const WIDTH: usize = 72;
        const HEIGHT: usize = 32;
        let pixels = (0..WIDTH * HEIGHT).map(|n| {
            if n / WIDTH < 8 {
                Color32::WHITE
            } else if n % WIDTH < WIDTH / 2 {
                Color32::from_rgb(165, 50, 22)
            } else {
                Color32::from_rgb(22, 50, 165)
            }
        }).collect();
        egui::ColorImage::new([WIDTH, HEIGHT], pixels)
    }

    #[test]
    fn w25_detail_body_fallback_uses_only_current_decoded_crop_without_pinning_pixels() {
        let ctx = egui::Context::default();
        let hero = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 536.0));
        let src = contrasting_detail_pixels();
        let red = Color32::from_rgb(165, 50, 22);
        let blue = Color32::from_rgb(22, 50, 165);
        let pixels = detail_sample_wash(&src, hero).expect("opaque source");
        assert_eq!(pixels.first(), Some(&red));
        assert_eq!(pixels.last(), Some(&blue));
        assert!(!pixels.contains(&Color32::WHITE), "band is from the same visible lower crop");
        assert!(pixels[2].r() > pixels[3].r() && pixels[2].b() < pixels[3].b(),
                "neighboring samples blend genuine colors, not fabricated stops");
        let decoded = std::sync::Arc::new(src);
        let count = std::sync::Arc::strong_count(&decoded);
        let first = detail_cached_wash(&ctx, 41, hero, "one", || detail_sample_wash(&decoded, hero));
        assert_eq!(first, Some(pixels));
        assert_eq!(std::sync::Arc::strong_count(&decoded), count, "only the tiny colors survive");
        assert_eq!(detail_cached_wash(&ctx, 41, hero.translate(vec2(0.0, -24.0)), "one",
            || panic!("same app, exact source and crop should not resample")), first);
        let narrower = Rect::from_min_size(hero.min, vec2(1600.0, hero.height()));
        assert!(detail_cached_wash(&ctx, 41, narrower, "one", || None).is_none());
        assert_eq!(detail_cached_wash(&ctx, 41, hero, "one", || Some(pixels)), first);
        assert!(detail_cached_wash(&ctx, 42, hero, "one", || None).is_none(), "cannot reuse another app's pixels");
        assert_eq!(detail_cached_wash(&ctx, 41, hero, "one", || Some(pixels)), first);
        assert!(detail_cached_wash(&ctx, 41, hero, "different-sized-uri", || None).is_none());
        let invisible = egui::ColorImage::new([4, 4], vec![Color32::TRANSPARENT; 16]);
        assert!(detail_sample_wash(&invisible, hero).is_none());
    }

    #[test]
    fn w52af_native_scrolled_detail_tabs_dispatch_only_the_selected_real_intent() {
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0));
        let view = Rect::from_min_max(pos2(0.0, 72.0), pos2(1920.0, 1008.0));
        for active in DetailTab::ALL {
            let ctx = egui::Context::default();
            let mut textures = crate::test_textures::FrameTextures::default();
            ui::install_fonts(&ctx);
            let mut bp = BigPicture::default();
            let mut model = sample_game_model(active);
            // No personal rows or real external action in this unit test.
            model.friends_playing.clear();
            model.activities.clear();
            let target = active.step(1);
            bp.focus.current = Some(target.id());
            let mut result = None;
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                ui.set_clip_rect(view);
                bp.focus.begin(ui, None, true);
                result = draw_inner(&mut bp, ui, DetailDrawInput {
                    view, top: view.top() - 880.0, scale: 1.8, lb: false, rb: false, start: false,
                    glyph_family: GlyphFamily::SteamDeck, logo_anchor: None,
                    interface_high_contrast: Some(false), steam_launcher: true,
                    standard_text_scale: false, steam_art: None,
                    store_shots: Vec::new(), social: None, share: None, family: None, primary_scope: None, secondary_scope: None,
                }, &model).1;
                let rect = ui.ctx().read_response(target.id()).expect("single real pinned tab").interact_rect;
                assert!(rect.is_positive() && rect.top() >= view.top() && rect.bottom() <= view.bottom());
            });
            textures.finish(&mut out);
            assert_eq!(result, Some(GameDetailAction::SelectTab(target)));
        }
    }

    #[test]
    fn w52ai_activity_draw_never_invents_friend_group_status_or_profile_intent() {
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1200.0, 900.0));
        let area = Rect::from_min_size(pos2(40.0, 100.0), vec2(1100.0, 1.0));
        let s = 1.0;
        // Test-only anonymous markers; no names, IDs, avatars or statuses
        // from an actual account, fixture manifest, or captured screenshot.
        let friend = |name: &str, active| DetailFriendPlaying {
            name: name.into(), in_game_now: active, avatar: None,
        };
        for (records, known_active, group_heading) in [
            (Vec::new(), 0usize, false),
            (vec![friend("unit_friend_unknown", false)], 0, false),
            (vec![friend("unit_friend_active", true), friend("unit_friend_unknown", false)], 1, false),
            (vec![friend("unit_friend_active", true)], 1, true),
        ] {
            let count = records.len();
            let ctx = egui::Context::default();
            let mut textures = crate::test_textures::FrameTextures::default();
            ui::install_fonts(&ctx);
            let mut bp = BigPicture::default();
            let mut model = sample_game_model(DetailTab::Activity);
            model.friends_playing = records;
            model.activities.clear();
            model.has_community_news_page = false;
            model.play_time.clear();
            // A passive friend card is not an invented profile action.
            bp.focus.current = Some(Id::new("w52ai-unbound-friend-action"));
            let mut result = None;
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                bp.focus.begin(ui, None, true);
                result = draw_activity_tab(&mut bp, ui, area, screen, &model, s, true, true, None, None, true).1;
            });
            textures.finish(&mut out);
            assert_eq!(result, None);
            assert!(!bp.focus.exists(status_editor_id(model.app_id)),"no share action without a native editor bridge");
            let shapes = flatten_clipped_shapes(&out.shapes);
            let matching = |label: &str, font: egui::FontId| {
                shapes.iter().filter(|shape| matches!(shape, Shape::Text(t)
                    if t.galley.text() == label
                    && t.galley.job.sections.first().is_some_and(|sec| sec.format.font_id == font)
                )).count()
            };
            assert_eq!(matching(t!("Friends"), w::font_medium(18.0*s)), usize::from(count>0));
            // Distinguish the group header from individual status even if a
            // particular translation uses the same words for both.
            assert_eq!(matching(&t!("Playing now").to_uppercase(), w::font_bold(SpTypography::FIELD_DESC*s)),
                usize::from(group_heading));
            assert_eq!(matching(t!("In-Game"), w::font(12.0*s)), known_active);
            let marker_count = shapes.iter().filter(|shape| matches!(shape, Shape::Text(t)
                if t.galley.text().starts_with("unit_friend_"))).count();
            assert_eq!(marker_count, count, "no invented or lost anonymous rows");
            let panel_count = shapes.iter().filter(|shape| matches!(shape, Shape::Rect(r)
                if r.fill == SpPalette::GREYNEUTRAL_10.gamma_multiply(0.20))).count();
            assert_eq!(panel_count, usize::from(count>0), "empty section must contribute no band");
        }
    }

    #[test]
    fn w52af_detail_friend_card_flow_uses_only_supplied_entries_and_available_width() {
        let area = Rect::from_min_size(pos2(24.0, 80.0), vec2(960.0, 1.0));
        assert!(detail_friend_card_rects(area, 0, 1.0).is_empty());
        assert_eq!(detail_friend_card_rects(area, 1, 1.0).len(), 1);
        let cards = detail_friend_card_rects(area, 5, 1.0);
        assert_eq!(cards.len(), 5);
        assert_eq!(cards[0].top(), cards[1].top());
        assert!(cards[4].top() > cards[0].bottom());
        for (i, card) in cards.iter().enumerate() {
            assert!(card.left() >= area.left() && card.right() <= area.right());
            assert!(cards[i+1..].iter().all(|next| !card.intersects(*next)));
        }
        let narrow = Rect::from_min_size(area.min, vec2(150.0, 1.0));
        let cards = detail_friend_card_rects(narrow, 2, 1.0);
        assert_eq!(cards.len(), 2);
        assert!(cards[1].top() > cards[0].bottom());
        assert!(cards.iter().all(|card| card.right() <= narrow.right()));
        assert!(detail_friend_card_rects(area, 6, f32::NAN).is_empty());
    }

    // Minimal in-memory codec samples and per-test temporary files only.
    // None of these pixels are a visual fixture or ever enter the publisher
    // asset manifest, golden renderer, or an actual Steam cache.
    fn detail_blur_codec_sample(w: u32, h: u32, format: image::ImageFormat) -> Vec<u8> {
        let mut out = std::io::Cursor::new(Vec::new());
        image::RgbImage::new(w,h).write_to(&mut out, format).unwrap();
        out.into_inner()
    }

    #[test]
    fn w52ag_blur_codec_gate_rejects_animation_damage_orientation_and_limits() {
        let png = detail_blur_codec_sample(8, 3, image::ImageFormat::Png);
        let jpeg = detail_blur_codec_sample(8, 3, image::ImageFormat::Jpeg);
        assert_eq!(detail_decode_blur_bytes(&png).unwrap().size, [8,3]);
        assert_eq!(detail_decode_blur_bytes(&jpeg).unwrap().size, [8,3]);
        assert!(detail_decode_blur_bytes(b"not an image").is_none());
        assert!(detail_decode_blur_bytes(&png[..png.len()-1]).is_none());
        assert!(detail_decode_blur_bytes(&jpeg[..3]).is_none());
        let mut trailing = png.clone();
        trailing.push(0);
        assert!(detail_decode_blur_bytes(&trailing).is_none());
        for format in [image::ImageFormat::Png,image::ImageFormat::Jpeg] {
            for (w,h) in [(3,8),(8,8),(DETAIL_BLUR_MAX_WIDTH+1,2),
                          (DETAIL_BLUR_MAX_WIDTH,DETAIL_BLUR_MAX_HEIGHT+1)] {
                assert!(detail_decode_blur_bytes(&detail_blur_codec_sample(w,h,format)).is_none());
            }
        }
        assert!(!detail_blur_dimensions_allowed(9,0));
        let mut oversized = png.clone();
        oversized.resize(DETAIL_BLUR_MAX_BYTES+1,0);
        assert!(detail_decode_blur_bytes(&oversized).is_none());

        // An APNG control marker in an otherwise correctly framed PNG is
        // rejected by the slot gate before the decoder is even invoked.
        let mut animated = png.clone();
        let marker = [0,0,0,8,b'a',b'c',b'T',b'L',0,0,0,2,0,0,0,0,0,0,0,0];
        let first_chunk_end = 8 + 12 + 13; // signature + IHDR frame
        drop(animated.splice(first_chunk_end..first_chunk_end, marker));
        assert!(detail_blur_static_png(&animated).is_none());
        assert!(detail_decode_blur_bytes(&animated).is_none());
    }

    #[test]
    fn w52ah_blur_png_invalid_chunk_frames_are_rejected_before_decode() {
        // Incomplete structural codec bytes only: not a decodable image,
        // actual asset, or visual fixture. The framing gate must reject
        // malformed chunk tables without needing a raster allocation.
        fn chunk(bytes: &mut Vec<u8>, name: &[u8;4], data: &[u8]) {
            bytes.extend_from_slice(&(data.len() as u32).to_be_bytes());
            bytes.extend_from_slice(name);
            bytes.extend_from_slice(data);
            bytes.extend_from_slice(&[0;4]); // CRC is the decoder's job.
        }
        fn header() -> Vec<u8> {
            let mut bytes = b"\x89PNG\r\n\x1a\n".to_vec();
            let mut ihdr = Vec::new();
            ihdr.extend_from_slice(&192u32.to_be_bytes());
            ihdr.extend_from_slice(&62u32.to_be_bytes());
            ihdr.extend_from_slice(&[8,2,0,0,0]);
            chunk(&mut bytes,b"IHDR",&ihdr);
            bytes
        }
        let mut wrong_first = b"\x89PNG\r\n\x1a\n".to_vec();
        chunk(&mut wrong_first,b"IDAT",&[0]);
        chunk(&mut wrong_first,b"IEND",&[]);
        assert!(detail_blur_static_png(&wrong_first).is_none());

        let mut overrun = header();
        overrun.extend_from_slice(&u32::MAX.to_be_bytes());
        overrun.extend_from_slice(b"IDAT");
        assert!(detail_blur_static_png(&overrun).is_none());

        let mut nonempty_end = header();
        chunk(&mut nonempty_end,b"IEND",&[1]);
        assert!(detail_blur_static_png(&nonempty_end).is_none());
        assert!(detail_blur_static_png(&header()).is_none());
    }

    #[test]
    fn w52ag_blur_slot_never_reads_another_app_or_the_clear_hero() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let cache = root.join("appcache/librarycache");
        let app = cache.join("553420");
        let other = cache.join("70300");
        std::fs::create_dir_all(&app).unwrap();
        std::fs::create_dir_all(&other).unwrap();
        let small = detail_blur_codec_sample(8,3,image::ImageFormat::Png);
        let modern = detail_blur_codec_sample(16,6,image::ImageFormat::Jpeg);
        std::fs::write(app.join("library_hero.jpg"), &small).unwrap();
        std::fs::write(other.join("library_hero_blur.jpg"), &modern).unwrap();
        std::fs::write(cache.join("70300_library_hero_blur.jpg"), &small).unwrap();
        assert!(detail_real_blur_image(root,553420).is_none());
        assert!(detail_real_blur_image(root,0).is_none());
        assert!(detail_real_blur_image(Path::new("relative-cache"),553420).is_none());

        // Only the selected AppID's explicit independent legacy slot wins.
        std::fs::write(cache.join("553420_library_hero_blur.jpg"), &small).unwrap();
        assert_eq!(detail_real_blur_image(root,553420).unwrap().size,[8,3]);
        std::fs::write(app.join("library_hero_blur.jpg"), b"corrupt").unwrap();
        assert_eq!(detail_real_blur_image(root,553420).unwrap().size,[8,3]);
        std::fs::write(app.join("library_hero_blur.jpg"), &modern).unwrap();
        assert_eq!(detail_real_blur_image(root,553420).unwrap().size,[16,6]);
        // Hashed librarycache/<appid>/<40-hex>/library_hero_blur.jpg resolves when top-level is absent.
        std::fs::remove_file(app.join("library_hero_blur.jpg")).unwrap();
        std::fs::remove_file(cache.join("553420_library_hero_blur.jpg")).unwrap();
        let hashed = app.join("0123456789abcdef0123456789abcdef01234567");
        std::fs::create_dir_all(&hashed).unwrap();
        std::fs::write(hashed.join("library_hero_blur.jpg"), &modern).unwrap();
        assert_eq!(detail_real_blur_image(root, 553420).unwrap().size, [16, 6]);
    }

    #[test]
    fn w115_detail_reveal_tracks_four_pinned_tab_hits_and_body_clip_from_real_draw() {
        use super::super::super::{Page, focus::{Place, Scroller}};
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        ui::install_fonts(&ctx);
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0));
        let view = Rect::from_min_max(pos2(0.0, 74.0), pos2(1920.0, 1008.0));
        let mut bp = BigPicture::default();
        let social = Re5Social {
            recent: vec![Re5Friend { steam_id: 101, name: "Fixture friend".into(), avatar: None, recent_minutes: 15 }],
            ..Default::default()
        };
        let mut model = sample_game_model(DetailTab::Activity);

        for active in DetailTab::ALL {
            model.active_tab = active;
            bp.focus.current = Some(if active == DetailTab::Activity {
                detail_friends_recent_id(model.app_id)
            } else { active.id() });
            let mut checked = false;
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                ui.set_clip_rect(screen);
                bp.focus.begin(ui, None, false);
                let painted_pos = 900.0;
                let (height, _) = draw_inner(&mut bp, ui, DetailDrawInput {
                    view, top: view.top() - painted_pos, scale: 1.8, lb: false, rb: false, start: false,
                    glyph_family: GlyphFamily::SteamDeck, logo_anchor: None,
                    interface_high_contrast: Some(false), steam_launcher: true,
                    standard_text_scale: true, steam_art: None, store_shots: Vec::new(),
                    social: Some(&social), share: None, family: None, primary_scope: None, secondary_scope: None,
                }, &model);
                let page = Page::Game(model.app_id);
                let g = detail_reveal(ui.ctx(), &page, bp.page_focus_epoch).expect("actual current native Detail paint");
                assert!(g.pinned);
                assert_eq!(g.foreground.top(), 74.0);
                assert!(g.body.top() > g.foreground.top() && g.body.bottom() == view.bottom());
                assert!((g.body.top() - g.pinned_body_top).abs() < 0.01);
                assert!(detail_reveal(ui.ctx(), &Page::Game(model.app_id + 1), bp.page_focus_epoch).is_none());
                assert!(detail_reveal(ui.ctx(), &page, bp.page_focus_epoch.wrapping_add(1)).is_none());
                assert_eq!(ui.clip_rect(), screen);

                for tab in DetailTab::ALL {
                    let response = ui.ctx().read_response(tab.id()).expect("all four tabs are hit targets");
                    let r = response.interact_rect;
                    assert!(r.is_positive() && r.top() >= g.foreground.top() - 0.01
                        && r.bottom() <= g.body.top() + 0.01, "pinned tab hit {tab:?} outside band: {r:?}");
                    let mut sc = Scroller::default();
                    sc.pos = painted_pos;
                    sc.target = painted_pos;
                    g.reveal(&mut sc, tab.id(), response.rect);
                    assert_eq!(sc.target, painted_pos, "pinned tab focus must not scroll");
                }
                if active == DetailTab::Activity {
                    let id = detail_friends_recent_id(model.app_id);
                    let (r, Place::Page) = bp.focus.focused().expect("actual friends body focus") else { panic!("friends on page") };
                    assert_eq!(g.ring_clip(id), g.body);
                    let mut sc = Scroller::default();
                    // The host may have already stepped current position after
                    // painting. The actual focus geometry is still at 900.
                    sc.pos = painted_pos - 24.0;
                    sc.target = painted_pos;
                    g.reveal(&mut sc, id, r);
                    sc.clamp(height, view.height());
                    let settled = r.translate(vec2(0.0, painted_pos - sc.target));
                    assert!(settled.top() >= g.target_clip(id).top() - 0.01,
                        "focus hidden under pinned strip: {settled:?}, {:?}", g.target_clip(id));
                    assert!(settled.bottom() <= view.bottom() + 0.01);
                    assert!(sc.target <= (height - view.height()).max(0.0));
                }
                checked = true;
            });
            textures.finish(&mut out);
            assert!(checked);
        }
    }

    #[test]
    fn w115_detail_final_focus_edge_caps_at_body_not_outer_view() {
        use super::super::super::focus::Scroller;
        let view = Rect::from_min_max(pos2(0.0, 74.0), pos2(1920.0, 1008.0));
        let body = Rect::from_min_max(pos2(0.0, 156.0), view.max);
        let g = DetailReveal {
            app: 1, pass: 0, viewport: egui::ViewportId::ROOT, epoch: 0,
            foreground: view, body, pinned_body_top: body.top(), pinned: true,
            painted_scroll: 400.0, scale: 1.42,
        };
        let id = Id::unique("last-detail-fixture");
        let r = Rect::from_min_size(pos2(200.0, body.top() + 18.0), vec2(300.0, 80.0));
        assert_eq!(g.edge_delta(400.0, id, r, 120.0), 18.0);
        assert_eq!(g.edge_delta(418.0, id, r, 120.0), 0.0);
        let mut sc = Scroller::default();
        sc.pos = 420.0;
        sc.target = 442.0;
        g.reveal(&mut sc, id, r);
        assert!(sc.target < 418.0);
        // The action row is not incorrectly treated as being behind its
        // following sticky band, and the unpinned future body reserves it.
        assert_eq!(g.ring_clip(detail_play_id(1)), view);
        let unpinned = DetailReveal { pinned: false, body: view, ..g };
        assert_eq!(unpinned.ring_clip(id), view);
        assert_eq!(unpinned.target_clip(id), body);
    }

    #[test]
    fn w103_scrolled_detail_action_and_facts_never_paint_through_header() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        ui::install_fonts(&ctx);
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0));
        let view = Rect::from_min_max(pos2(0.0, 56.8), pos2(1920.0, 1020.0));
        let mut bp = BigPicture::default();
        let model = sample_game_model(DetailTab::Activity);
        // Simulate the actual full-bleed caller: the action row straddles
        // the reserved Header while the hero intentionally extends above it.
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            ui.set_clip_rect(screen);
            bp.focus.begin(ui, None, false);
            // Derive the halfway-clipped action from the same native
            // geometry, not an old fixed scroll distance.
            let scale = detail_reference_scale(ctx.content_rect(), view, 1.8,
                ctx.pixels_per_point(), true);
            let header = detail_action_header_height(ui.max_rect(), view, 1.8, true);
            let nominal = detail_hero_layout_golden(view, view.top(), header, false, false, scale, ctx.pixels_per_point());
            let top = view.top() - (nominal.play_btn_rect.center().y - view.top());
            let visible = detail_hero_layout_golden(view, top, header, false, false, scale, ctx.pixels_per_point());
            assert!(visible.play_btn_rect.top() < view.top() && visible.play_btn_rect.bottom() > view.top());
            let (_, action) = draw_inner(&mut bp, ui, DetailDrawInput {
                view, top, scale: 1.8, lb: false, rb: false, start: false,
                glyph_family: GlyphFamily::SteamDeck, logo_anchor: None,
                interface_high_contrast: Some(false), steam_launcher: true,
                standard_text_scale: true, steam_art: None, store_shots: Vec::new(), social: None, share: None, family: None, primary_scope: None, secondary_scope: None,
            }, &model);
            assert_eq!(ui.clip_rect(), screen, "the foreground clip must not leak to the caller");
            // New exact-slot admission deliberately has NO pointer
            // target for a partially clipped CTA. Still paint the card and
            // facts below the header; no action can reach through it.
            assert!(ui.ctx().read_response(detail_play_id(model.app_id)).is_none());
            assert!(action.is_none());
        });
        textures.finish(&mut out);
        let mut play_clipped = false;
        let mut facts_clipped = false;
        for item in &out.shapes {
            let mut flat = Vec::new();
            collect_shapes(&item.shape, &mut flat);
            for shape in flat {
                if let Shape::Text(text) = shape {
                    let label = text.galley.text();
                    if label == t!("Play") {
                        assert!(item.clip_rect.top() >= view.top() - 0.01, "Play leaks into Header");
                        play_clipped = true;
                    } else if label == model.play_time.as_str() {
                        assert!(item.clip_rect.top() >= view.top() - 0.01, "stats leak into Header");
                        facts_clipped = true;
                    }
                }
            }
        }
        assert!(play_clipped && facts_clipped, "actual painted CTA and facts required");
        let mut visible = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            ui.set_clip_rect(screen);
            bp.focus.begin(ui, None, false);
            let (_, action) = draw_inner(&mut bp, ui, DetailDrawInput {
                view, top: view.top(), scale: 1.8, lb: false, rb: false, start: false,
                glyph_family: GlyphFamily::SteamDeck, logo_anchor: None,
                interface_high_contrast: Some(false), steam_launcher: true,
                standard_text_scale: true, steam_art: None, store_shots: Vec::new(),
                social: None, share: None, family: None, primary_scope: None, secondary_scope: None,
            }, &model);
            let hit = ui.ctx().read_response(detail_play_id(model.app_id)).expect("fully visible CTA has a real pointer target");
            assert!(hit.interact_rect.is_positive() && view.contains_rect(hit.interact_rect));
            assert!(action.is_none());
            assert_eq!(ui.clip_rect(), screen);
        });
        textures.finish(&mut visible);
        // Preserve the non-launcher/AuroraDefault caller's clip contract.
        assert_eq!(detail_body_paint_clip(screen, view, false), screen);
        assert_eq!(detail_body_paint_clip(screen, view, true).top(), view.top());
    }

    #[test]
    fn w89_detail_activity_body_info_strip_reflection_and_142_layout() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        ui::install_fonts(&ctx);
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0));
        let view = Rect::from_min_max(pos2(0.0, 72.0), pos2(1920.0, 1008.0));

        // 1. Standard 100% text scale launcher locks to 1.42x (Hero bottom ~498, Play ~298x68, icons ~68x68)
        //    even when frame scale arrives inflated at 1.8 and view.top() is 72px.
        let mut bp = BigPicture::default();
        let mut model = sample_game_model(DetailTab::Activity);
        model.friends_playing.clear();
        model.cloud_requires_attention = true;
        let now_unix = 1_797_465_600 + 3600;
        model.last_played_unix = Some(1_797_465_600);
        assert_eq!(
            DetailDateContext::from_times(Some(1_797_465_600), true, Some(now_unix), Some)
                .last_played_date().as_deref(),
            Some(i18n::steam_loc_or("#Time_Today", t!("Today")).as_str()),
        );
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            ui.set_clip_rect(view);
            bp.focus.begin(ui, None, false);
            let _ = draw_inner(&mut bp, ui, DetailDrawInput {
                view, top: view.top(), scale: 1.8, lb: false, rb: false, start: false,
                glyph_family: GlyphFamily::SteamDeck, logo_anchor: None,
                interface_high_contrast: Some(false), steam_launcher: true,
                standard_text_scale: true, steam_art: None, store_shots: Vec::new(), social: None, share: None, family: None, primary_scope: None, secondary_scope: None,
            }, &model);
            let play = ui.ctx().read_response(detail_play_id(model.app_id)).unwrap().interact_rect;
            let ctrl = ui.ctx().read_response(detail_controller_id(model.app_id)).unwrap().interact_rect;
            let gear = ui.ctx().read_response(detail_gear_id(model.app_id)).unwrap().interact_rect;
            assert!((play.width() - 298.2).abs() < 1.0, "play w={}", play.width());
            assert!((play.height() - 68.16).abs() < 1.0, "play h={}", play.height());
            assert!((play.top() - 520.4).abs() < 1.0, "play top={}", play.top());
            assert!((ctrl.width() - 68.16).abs() < 1.0 && (gear.width() - 68.16).abs() < 1.0);
        });
        textures.finish(&mut out);
        let shapes = flatten_clipped_shapes(&out.shapes);
        // No Friends panel for empty data; .25 dark body veil and cloud badges remain.
        assert!(!shapes.iter().any(|s| matches!(s, Shape::Rect(r)
            if r.fill == SpPalette::GREYNEUTRAL_10.gamma_multiply(0.20))));
        assert!(shapes.iter().any(|s| matches!(s, Shape::Rect(r)
            if r.fill == Color32::from_rgba_unmultiplied(14, 20, 27, 64))));
        assert!(shapes.iter().filter(|s| matches!(s, Shape::Circle(c)
            if c.fill == SpPalette::AMBER)).count() >= 3, "cloud badge vector circles");

        // 2. Scrolled Activity feed reveals date header + SteamOS ICON_BTN_BG event card surface.
        let mut out_scrolled = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            ui.set_clip_rect(view);
            bp.focus.begin(ui, None, false);
            let _ = draw_inner(&mut bp, ui, DetailDrawInput {
                view, top: view.top() - 240.0, scale: 1.8, lb: false, rb: false, start: false,
                glyph_family: GlyphFamily::SteamDeck, logo_anchor: None,
                interface_high_contrast: Some(false), steam_launcher: true,
                standard_text_scale: true, steam_art: None, store_shots: Vec::new(), social: None, share: None, family: None, primary_scope: None, secondary_scope: None,
            }, &model);
        });
        textures.finish(&mut out_scrolled);
        let scrolled_shapes = flatten_clipped_shapes(&out_scrolled.shapes);
        assert!(scrolled_shapes.iter().any(|s| matches!(s, Shape::Rect(r)
            if r.fill == SpPalette::ICON_BTN_BG && r.rect.top() > 600.0)));
        assert!(scrolled_shapes.iter().any(|s| matches!(s, Shape::LineSegment { stroke, .. }
            if stroke.color == SpPalette::FIELD_SEPARATOR)));
    }

    #[test]
    fn w52ae_detail_reflection_uses_only_the_same_app_default_hero() {
        let legacy = "https://cdn.akamai.steamstatic.com/steam/apps/553420/library_hero.jpg";
        let modern = "https://shared.akamai.steamstatic.com/store_item_assets/steam/apps/553420/library_hero.jpg";
        assert!(detail_is_default_hero(553420, legacy));
        assert!(detail_is_default_hero(553420, modern));
        assert!(!detail_is_default_hero(553421, legacy));
        assert!(!detail_is_default_hero(0, legacy));
        for wrong in [
            "file:///custom/library_hero.jpg",
            "https://cdn.akamai.steamstatic.com/steam/apps/553420/header.jpg",
            "https://cdn.akamai.steamstatic.com/steam/apps/553420/library_hero_blur.jpg",
            "https://shared.akamai.steamstatic.com/store_item_assets/steam/apps/553420/library_hero.jpg?aurora_art=schinese",
        ] {
            assert!(!detail_is_default_hero(553420, wrong), "{wrong}");
        }
    }

    #[test]
    fn w52ae_detail_reflection_scrolls_from_hero_seam_without_escaping_ancestor() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0));
        let ancestor = Rect::from_min_max(pos2(22.0, 58.0), pos2(1870.0, 1020.0));
        let id = egui::TextureId::User(52);
        for offset in [0.0, 240.0, 530.0] {
            let hero = Rect::from_min_size(pos2(0.0, -offset), vec2(1920.0, 498.0));
            let reflection = detail_blur_reflection_rect(hero).unwrap();
            assert_eq!(reflection.top(), hero.bottom());
            assert_eq!(reflection.center().x, hero.center().x);
            assert_eq!(reflection.size(), hero.size() * 2.0);
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                paint_detail_blur_reflection(ui.painter(), hero, ancestor, id);
            });
            textures.finish(&mut out);
            let (clip, mesh) = out.shapes.iter().find_map(|row| match &row.shape {
                Shape::Mesh(mesh) if mesh.texture_id == id => Some((row.clip_rect, mesh)),
                _ => None,
            }).expect("same reflection survives ancestor clipping while visible");
            assert_eq!(clip, ancestor.intersect(reflection));
            assert_eq!(mesh.vertices[0].uv, pos2(0.0, 1.0));
            assert_eq!(mesh.vertices[2].uv, pos2(0.0, 0.0));
            assert_eq!(mesh.vertices[0].color.a(), 51);
            assert_eq!(mesh.vertices[1].color.a(), 51);
            assert_eq!(mesh.vertices[2].color.a(), 0);
            assert_eq!(mesh.vertices[3].color.a(), 0);
        }
    }

    #[test]
    fn w25_detail_body_material_uses_real_wash_only_until_soft_texture_is_ready() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0));
        let view = Rect::from_min_max(pos2(0.0, 72.0), pos2(1920.0, 1008.0));
        let hero = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 536.0));
        let clip = Rect::from_min_max(pos2(20.0, 550.0), pos2(1900.0, 1004.0));
        let decoded = contrasting_detail_pixels();
        let wash = detail_sample_wash(&decoded, hero);
        let soft = egui::load::SizedTexture::new(egui::TextureId::User(512), vec2(512.0, 200.0));
        let mut frame = |when: f64, loaded: bool, contrast: Option<bool>, os: bool, supplied: bool| {
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), time: Some(when),
                ..Default::default() }, |ui| {
                let style = DetailPaintStyle::for_frame(ui, 1.8, contrast)
                    .with_odin_rail(os, false, view, contrast);
                let material = DetailBodyMaterial { caption_below_cover: false, texture: loaded.then_some(soft), reflection: None, wash: supplied.then_some(wash).flatten() };
                paint_detail_body_material(ui.painter(), hero, clip, material, style);
            });
            textures.finish(&mut out);
            out.shapes.into_iter().filter_map(|row| match row.shape {
                Shape::Mesh(mesh) => Some((row.clip_rect, mesh)),
                _ => None,
            }).collect::<Vec<_>>()
        };
        let pending = frame(1.0, false, Some(false), true, true);
        assert_eq!(pending.len(), 1, "a ready sharp source should not fall back to a flat black body");
        let (used_clip, material) = &pending[0];
        assert_eq!(*used_clip, clip);
        assert_ne!(material.texture_id, soft.id);
        assert_eq!(material.vertices.len(), 4 * DETAIL_BODY_WASH_COLUMNS);
        assert!(material.is_valid());
        assert!(material.vertices[0].color.r() > material.vertices[0].color.b());
        let right = &material.vertices[DETAIL_BODY_WASH_COLUMNS - 1];
        assert!(right.color.r() < right.color.b());
        assert!(material.vertices.iter().any(|v| v.pos.y > 1004.0 && v.color.a() > 32));
        assert_eq!(material.vertices.last().unwrap().color.a(), 0);
        let ready = frame(1.1, true, Some(false), true, true);
        assert_eq!(ready.len(), 1, "never paint both textures");
        assert_eq!(ready[0].1.texture_id, soft.id);
        for (i, (mode, odin, supplied)) in [
            (Some(true), true, true), (None, true, true),
            (Some(false), false, true), (Some(false), true, false),
        ].into_iter().enumerate() {
            assert!(frame(2.0 + i as f64, false, mode, odin, supplied).is_empty(),
                "protected, other-platform and no-source frames must retain their old surface");
        }
    }

    #[test]
    fn tb2_detail_friends_heading_uses_golden_type_only_for_stock_presentation() {
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(800.0, 480.0));
        let s = 1.5;
        let row = Rect::from_min_size(pos2(40.0, 70.0), vec2(300.0, 28.0 * s));
        for stock in [false, true] {
            let ctx = egui::Context::default();
            let mut textures = crate::test_textures::FrameTextures::default();
            ui::install_fonts(&ctx);
            let mut frame = ctx.run_ui(egui::RawInput {
                screen_rect: Some(screen), ..Default::default()
            }, |ui| paint_detail_friends_heading(ui.painter(), row, "Friends", s, stock));
            textures.finish(&mut frame);
            let expected = if stock { "Friends" } else { "FRIENDS" };
            let shape = frame.shapes.iter().find_map(|clipped| match &clipped.shape {
                Shape::Text(text) if text.galley.text() == expected => Some(text),
                _ => None,
            }).expect("painted friends heading");
            let format = &shape.galley.job.sections[0].format;
            let (font, color) = if stock {
                (w::font_medium(18.0 * s), SpPalette::HIGH_EMPHASIS)
            } else {
                (w::font_bold(SpTypography::FIELD_DESC * s), SpPalette::LABEL_SUBTEXT)
            };
            assert_eq!(format.font_id, font);
            assert_eq!(format.color, color);
            assert!(row.expand(0.02).contains_rect(Rect::from_min_size(shape.pos, shape.galley.size())));
        }
    }

    #[test]
    fn tb2_detail_fact_type_matches_golden_without_affecting_high_contrast_or_legacy() {
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(920.0, 520.0));
        let facts = [
            FactPaint::new("LAST PLAYED".into(), "Today".into(), None),
            FactPaint::new("PLAY TIME".into(), "15.7 hours".into(), None),
        ];
        for s in [1.0, 1.8] {
            let stats = Rect::from_min_size(pos2(180.0, 96.0), vec2(520.0, 60.0 * s));
            for (native_rail, high_contrast) in [(true, false), (true, true), (false, false), (false, true)] {
                let ctx = egui::Context::default();
                let mut textures = crate::test_textures::FrameTextures::default();
                ui::install_fonts(&ctx);
                let mut frame = ctx.run_ui(egui::RawInput {
                    screen_rect: Some(screen), ..Default::default()
                }, |ui| paint_detail_facts(ui.painter(), stats, &facts, DetailPaintStyle {
                    scale: s, native_rail, high_contrast, native_ambient: false,
                    action_hit_floor: paint::MIN_HIT_TARGET_PX,
                }, None));
                textures.finish(&mut frame);
                let find = |label: &str| frame.shapes.iter().find_map(|item| match &item.shape {
                    Shape::Text(t) if t.galley.text() == label => Some((t, item.clip_rect)),
                    _ => None,
                }).expect("painted fact");
                let (caption, clip) = find("LAST PLAYED");
                let (value, value_clip) = find("Today");
                let (other, other_clip) = find("PLAY TIME");
                let (label_font, value_font, label_ink, value_ink) = match (native_rail, high_contrast) {
                    (true, false) => (w::font_bold(12.0 * s), w::font_medium(16.0 * s),
                       Color32::from_rgba_unmultiplied_const(255, 255, 255, 179), Color32::WHITE),
                    (true, true) => (w::font_bold(13.5 * s), w::font_semibold(17.0 * s),
                        SpPalette::GREYNEUTRAL_12, Color32::WHITE),
                    _ => (w::font_bold(12.0 * s), w::font_semibold(SpTypography::ACTIVITY_META * s),
                        SpPalette::GREYNEUTRAL_11, SpPalette::FIELD_LABEL),
                };
                let label_format = &caption.galley.job.sections[0].format;
                let value_format = &value.galley.job.sections[0].format;
                assert_eq!(label_format.font_id, label_font);
                assert_eq!(value_format.font_id, value_font);
                assert_eq!(label_format.color, label_ink);
                assert_eq!(value_format.color, value_ink);
                assert_eq!(caption.pos.x, stats.left());
                assert_eq!(value.pos.x, stats.left());
                assert_eq!(clip, value_clip);
                assert!(stats.contains_rect(clip) && stats.contains_rect(other_clip));
                assert!(clip.right() <= other.pos.x);
                assert!(caption.pos.y + caption.galley.size().y <= value.pos.y);
            }
        }
    }

    #[test]
    fn w24_odin_detail_facts_hide_idle_cloud_and_show_only_account_history() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        ui::install_fonts(&ctx);
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0));
        let view = Rect::from_min_max(pos2(0.0, 72.0), pos2(1920.0, 1008.0));
        let stats = Rect::from_min_size(pos2(484.0, 566.6), vec2(1040.0, 90.9));
        let mut model = sample_game_model(DetailTab::Activity);
        let then = 1_767_225_599;
        let now = 1_767_485_000;
        model.cloud_status = "quiet-cloud-fixture".into();
        model.last_played = "relative-history-fixture".into();
        model.last_played_unix = Some(then);
        model.play_time = "actual-play-time-fixture".into();
        model.achievements_total = 0;
        let mut paint = |model: &GameDetailModel, native| {
            let mut frame = ctx.run_ui(egui::RawInput {
                screen_rect: Some(screen), ..Default::default()
            }, |ui| {
                let style = DetailPaintStyle::for_frame(ui, 1.8, Some(false))
                    .with_odin_rail(native, false, view, Some(false));
                let date = DetailDateContext::from_times(model.last_played_unix, style.native_rail, Some(now), Some);
                let facts = detail_metadata_entries_with_date(model, style.native_rail, date);
                paint_detail_facts(ui.painter(), stats, &facts, style, None);
            });
            textures.finish(&mut frame);
            flatten_clipped_shapes(&frame.shapes).into_iter().filter_map(|s| match s {
                Shape::Text(text) => Some((text.galley.job.text.clone(), text.pos,
                    text.galley.job.sections[0].format.font_id.size)),
                _ => None,
            }).collect::<Vec<_>>()
        };
        let legacy = paint(&model, false);
        assert!(legacy.iter().any(|r| r.0 == model.cloud_status));
        assert!(legacy.iter().any(|r| r.0 == model.last_played));
        let normal = paint(&model, true);
        assert!(!normal.iter().any(|r| r.0 == model.cloud_status), "quiet install is not a verified sync");
        let date = normal.iter().find(|r| r.0 == ui::date(then)).expect("account's real last-played date");
        let played = normal.iter().find(|r| r.0 == model.play_time).expect("real play time");
        assert!((date.1.x - stats.left()).abs() < 0.001 && date.1.x < played.1.x);
        assert!((date.2 - SpTypography::FIELD_LABEL * 1.8).abs() < 0.001);
        for (time, use_relative) in [(None, true), (Some(0), true), (Some(now + 1), true)] {
            model.last_played_unix = time;
            assert_eq!(paint(&model, true).iter().any(|r| r.0 == model.last_played), use_relative);
        }
        for (sync, conflict, online, status) in [
            (true, false, true, "actual-sync-fixture"), (false, true, true, "actual-conflict-fixture"),
            (false, false, false, "confirmed-offline-fixture"),
        ] {
            model.cloud_status = status.into();
            model.cloud_requires_attention = detail_cloud_needs_attention(sync, conflict, online);
            assert!(model.cloud_requires_attention);
            let observed = paint(&model, true);
            assert!((observed.iter().find(|r| r.0 == status).unwrap().1.x - stats.left()).abs() < 0.001);
            assert!(observed.iter().any(|r| r.0 == model.play_time));
        }
        assert!(!detail_cloud_needs_attention(false, false, true));
    }

    #[test]
    fn w24_odin_detail_compatibility_badge_keeps_real_states_without_new_focus() {
        use super::super::super::focus::Focus;
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        ui::install_fonts(&ctx);
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0));
        let view = Rect::from_min_max(pos2(0.0, 72.0), pos2(1920.0, 1008.0));
        let strip = Rect::from_min_size(pos2(54.0, 696.0), vec2(1812.0, 79.2));
        let tabs = DetailTab::ALL.map(|tab| SpTabItem {
            id: tab.id(), label: tab.label(), count: None, unread_dot: false,
        });
        for (idx, (status, native, hc, has_blue, has_question)) in [
            (DetailCompatBadge::Verified, true, false, true, false),
            (DetailCompatBadge::Playable, true, false, false, false),
            (DetailCompatBadge::Unsupported, true, false, false, false),
            (DetailCompatBadge::Unknown, true, false, false, true),
            (DetailCompatBadge::Verified, true, true, false, false),
            (DetailCompatBadge::Verified, false, false, false, false),
            (DetailCompatBadge::Unknown, false, false, false, false),
        ].into_iter().enumerate() {
            let mut focus = Focus::default();
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), time: Some(1.0 + idx as f64 * 0.1),
                ..Default::default() }, |ui| {
                focus.begin(ui, None, false);
                let style = DetailPaintStyle::for_frame(ui, 1.8, Some(hc))
                    .with_odin_rail(native, false, view, Some(hc));
                assert!(detail_game_info_addon(status, true, native).is_none(), "soundtrack remains passive");
                let addon = detail_game_info_addon(status, false, style.native_rail);
                assert_eq!(detail_tab_strip(ui, &mut focus, strip, view, &tabs, 0, GlyphFamily::Keyboard, style, addon), None);
                for tab in &tabs {
                    assert!(ui.ctx().read_response(tab.id).is_some(), "the same real tab must remain clickable");
                }
            });
            textures.finish(&mut out);
            let shapes = flatten_clipped_shapes(&out.shapes);
            let blue_badge = shapes.iter().any(|s| matches!(s, Shape::Circle(c)
                if c.fill == SpPalette::BLUE_8 && c.radius > 16.0 && (c.center.y - strip.center().y).abs() < 0.001));
            assert_eq!(blue_badge, has_blue, "only the true native Verified state paints a blue seal");
            assert_eq!(shapes.iter().any(|s| matches!(s, Shape::Text(text) if text.galley.job.text == "?")),
                has_question, "unknown must never look like verified");
        }
    }

    #[test]
    fn w23_odin_detail_action_and_tab_band_match_measured_reference_without_moving_hero() {
        let screen = Rect::from_min_max(pos2(0.0, 72.0), pos2(1920.0, 1008.0));
        let layout = detail_hero_layout(screen, 72.0, 72.0, false, false, 1.8, true);
        let legacy = compute_detail_hero_layout(screen, 72.0, 72.0, false, false, 1.8);
        let near = |actual: f32, expected: f32| assert!((actual - expected).abs() < 1.0,
            "{actual} is not within 1px of {expected}");
        assert_eq!(layout.hero_rect, legacy.hero_rect);
        assert_eq!(layout.logo_rect, legacy.logo_rect);
        assert_eq!(layout.action_row_rect.top(), 536.0);
        near(layout.play_btn_rect.left(), 54.0);
        near(layout.play_btn_rect.right(), 453.0);
        near(layout.play_btn_rect.top(), 567.0);
        near(layout.play_btn_rect.bottom(), 658.0);
        near(layout.stats_rect.left(), 484.0);
        near(layout.action_row_rect.bottom() + 26.0 * 1.8, 743.5);
        let [Some(pad), Some(gear), None] = layout.icon_btn_rects else { panic!("two actual icon slots"); };
        near(pad.left(), 1666.0);
        near(pad.right(), 1757.0);
        near(gear.left(), 1776.0);
        near(gear.right(), 1867.0);
        for b in [layout.play_btn_rect, pad, gear] {
            near(b.center().y, 612.5);
            assert!(b.height() >= paint::MIN_HIT_TARGET_PX && b.width() >= paint::MIN_HIT_TARGET_PX);
            assert!(screen.contains_rect(b));
        }
        let running = detail_hero_layout(screen, 72.0, 72.0, false, true, 1.8, true);
        let stop = running.stop_btn_rect.expect("real Stop when running");
        assert!(stop.left() > running.play_btn_rect.right() && stop.right() < running.stats_rect.left());
        assert!(running.stats_rect.right() < running.icon_btn_rects[0].unwrap().left());
        let scrolled = detail_hero_layout(screen, 32.0, 72.0, false, false, 1.8, true);
        assert_eq!(scrolled.play_btn_rect, layout.play_btn_rect.translate(vec2(0.0, -40.0)));
    }

    #[test]
    fn w52_detail_narrow_action_row_keeps_each_canonical_target_reachable() {
        let min = paint::MIN_HIT_TARGET_PX;
        for scale in [1.0, 1.15, 1.25, 1.42, 1.5] {
            for width in [104.0, 136.0, 172.0, 192.0, 1280.0] {
                for running in [false, true] {
                    let view = Rect::from_min_size(pos2(0.0, 40.0), vec2(width, 680.0));
                    let scoped = detail_hero_layout_scoped(view, view.top(), 40.0, false, running, scale, true, false);
                    let golden = detail_hero_layout_golden(view, view.top(), 40.0, false, running, scale, 1.0);
                    for layout in [scoped, golden] {
                        let targets = [Some(layout.play_btn_rect), layout.stop_btn_rect,
                            layout.icon_btn_rects[0], layout.icon_btn_rects[1]];
                        assert_eq!(targets.iter().flatten().count(), if running { 4 } else { 3 });
                        for (i, face) in targets.iter().flatten().enumerate() {
                            assert!(detail_action_slot_can_host_hit(*face), "{face:?} at {width}/{scale}");
                            assert!(layout.action_row_rect.expand(0.01).contains_rect(*face));
                            assert!(!face.intersect(layout.stats_rect).is_positive());
                            assert!(targets.iter().flatten().skip(i + 1)
                                .all(|other| !face.intersect(*other).is_positive()));
                        }
                        if width < min * 3.0 {
                            assert!(layout.icon_btn_rects[0].unwrap().top() >= layout.play_btn_rect.bottom());
                            assert!(layout.icon_btn_rects[1].unwrap().top() >= layout.icon_btn_rects[0].unwrap().bottom());
                        }
                        if width == 1280.0 {
                            assert!((layout.icon_btn_rects[0].unwrap().center().y - layout.play_btn_rect.center().y).abs() < 0.01);
                        }
                    }
                }
            }
        }
    }


    #[test]
    fn w52_detail_golden_native_action_registry_uses_real_ppp_and_no_auto_leak() {
        use crate::bigpicture::system::display_ergonomics::ViewScalePreference;
        // Actual production Play, Resume, Stop, Controller and Gear registry.
        // At 2x the face is 34.08 points, not the old 44 points/88 pixels.
        for ppp in [1.0,1.42,2.0] {
            let auto = Some(ViewScalePreference::Auto { restore: 1.3 });
            let manual = |factor| Some(ViewScalePreference::Manual(factor));
            // Root stamp and committed choice are independent. The same frame
            // at 2.07 must give 2.07 for Manual and 1.42 for Auto/unknown.
            for (stamp, choice, frame, css) in [
                (auto, auto, 1.38, 1.42),
                (None, auto, 1.38, 1.38),
                (auto, None, 1.38, 1.38),
                (None, None, 2.07, 1.42),
                (auto, auto, 2.07, 1.42),
                (manual(0.85), manual(0.85), 1.38 * 0.85, 1.38 * 0.85),
                (manual(1.0), manual(1.0), 1.38, 1.38),
                (manual(1.15), manual(1.15), 1.38 * 1.15, 1.38 * 1.15),
                (manual(1.25), manual(1.25), 1.38 * 1.25, 1.38 * 1.25),
                (manual(1.3), manual(1.3), 1.38 * 1.3, 1.38 * 1.3),
                (auto, manual(1.5), 2.07, 2.07),
            ] {
                for running in [false,true] {
                    let screen=Rect::from_min_size(Pos2::ZERO,vec2(1920.0/ppp,1080.0/ppp));
                    let chrome=if matches!(choice,Some(ViewScalePreference::Manual(_))) {frame} else {1.42};
                    let view=Rect::from_min_max(pos2(0.0,40.0*chrome/ppp),
                        pos2(1920.0/ppp,(1080.0-41.5*chrome)/ppp));
                    let ctx=egui::Context::default();
                    let mut textures = crate::test_textures::FrameTextures::default();
                    ui::install_fonts(&ctx);
                    let mut bp=BigPicture::default();
                    let mut model=sample_game_model(DetailTab::Activity);
                    model.primary_cta=if running {PrimaryCtaKind::Running{can_resume:true}} else {PrimaryCtaKind::Play};
                    let mut raw=egui::RawInput{screen_rect:Some(screen),..Default::default()};
                    raw.viewports.get_mut(&egui::ViewportId::ROOT).unwrap().native_pixels_per_point=Some(ppp);
                    let mut out=ctx.run_ui(raw,|ui|{
                        assert!((ui.ctx().pixels_per_point()-ppp).abs()<0.001);
                        super::super::chrome::publish_root_launcher_geometry(ui.ctx(),screen,stamp,frame/ppp);
                        ui.set_clip_rect(screen);
                        let gear_id=detail_gear_id(model.app_id);
                        bp.focus.current=Some(gear_id);
                        bp.focus.begin(ui,None,false);
                        let anchored=matches!(choice, Some(ViewScalePreference::Manual(_)))
                            || (stamp == auto && choice == auto);
                        let header=if anchored {view.top()-screen.top()}
                            else {detail_action_header_height(ui.max_rect(),view,frame/ppp,true)};
                        let top=view.top()-if running {73.0/ppp} else {0.0};
                        let (_,action,_,_)=draw_inner_observed(&mut bp,ui,DetailDrawInput{
                            view,top,scale:frame/ppp,lb:false,rb:false,start:false,
                            glyph_family:GlyphFamily::SteamDeck,logo_anchor:None,
                            interface_high_contrast:Some(false),steam_launcher:true,
                            standard_text_scale:true,steam_art:None,store_shots:Vec::new(),social:None,share:None,
                            family:None,primary_scope:None,secondary_scope:None,
                        },&model,None,None,None,None,DetailNavView::default(),choice);
                        assert!(action.is_none());
                        let reveal=detail_reveal(ui.ctx(),&Page::Game(model.app_id),bp.page_focus_epoch)
                            .expect("registered detail reveal geometry");
                        assert!((reveal.scale*ppp-css).abs()<0.01);
                        assert!((reveal.painted_scroll-(view.top()-top)).abs()<0.01);
                        let layout=detail_hero_layout_golden(view,top,header,false,running,css/ppp,ppp);
                        let ids=[detail_play_id(model.app_id),detail_stop_id(model.app_id),
                            detail_controller_id(model.app_id),gear_id];
                        let faces=[Some(layout.play_btn_rect),layout.stop_btn_rect,layout.icon_btn_rects[0],layout.icon_btn_rects[1]];
                        let mut seen=Vec::new();
                        for (i,(id,face)) in ids.into_iter().zip(faces).enumerate() {
                            let actual=ui.ctx().viewport(|v|v.this_pass.widgets.get(id).map(|r|r.interact_rect));
                            if let Some(face)=face {
                                let hit=actual.expect("actual same-pass action target");
                                let registered=ui.ctx().read_response(id).expect("actual response").rect;
                                let expected_w=(if i==0 {210.0}else{48.0})*css;
                                assert!(view.contains_rect(hit));
                                assert!((hit.width()*ppp-expected_w).abs()<0.05);
                                assert!((hit.height()*ppp-48.0*css).abs()<0.05);
                                assert!(((hit.center()-face.center()).length()*ppp)<0.05);
                                assert!(((registered.width()-face.width())*ppp).abs()<0.05);
                                assert!(((registered.height()-face.height())*ppp).abs()<0.05);
                                assert!(!hit.contains(hit.right_center()+vec2(1.0/ppp,0.0)));
                                assert!(seen.iter().all(|r: &Rect|!r.intersect(hit).is_positive()));
                                seen.push(hit);
                            } else {
                                assert!(actual.is_none(),"no stale Stop registry in a non-running game");
                            }
                        }
                        assert_eq!(seen.len(),if running{4}else{3});
                    });
                    textures.finish(&mut out);
                }
            }
        }
    }

    #[test]
    fn w52_detail_physical_button_floor_keeps_legacy_and_clipped_slots_distinct() {
        let ctx=egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let screen=Rect::from_min_size(Pos2::ZERO,vec2(960.0,540.0));
        let mut raw=egui::RawInput{screen_rect:Some(screen),..Default::default()};
        raw.viewports.get_mut(&egui::ViewportId::ROOT).unwrap().native_pixels_per_point=Some(2.0);
        let mut out=ctx.run_ui(raw,|ui|{
            ui.set_clip_rect(screen);
            let min=super::super::detail_body_paint::golden_action_hit_floor(ui.ctx().pixels_per_point());
            let small=Rect::from_min_size(pos2(100.0,160.0),vec2(34.08,34.08));
            let legacy=small.translate(vec2(100.0,0.0));
            let invalid=Rect::from_min_size(pos2(100.0,250.0),vec2(21.0,34.08));
            assert!(detail_action_slot_can_host_hit_with_floor(small,min));
            assert!(!detail_action_slot_can_host_hit(small));
            assert!(!detail_action_slot_can_host_hit_with_floor(invalid,min));
            let clipped=Rect::from_min_max(screen.min,pos2(small.right()-0.5,screen.bottom()));
            assert!(!detail_action_slot_clip_with_floor(ui,small,clipped,min).is_positive());
            assert!(detail_action_slot_clip_with_floor(ui,small,screen,min).is_positive());
            let mut focus=super::super::super::focus::Focus::default();
            focus.begin(ui,None,false);
            let a=Id::new("golden-physical-stop");
            let b=Id::new("generic-legacy");
            primitives::sp_button_with_hit_floor(ui,&mut focus,a,small,screen,Some(icons::STOP),"",
                SpButtonKind::Danger,None,0.71,min);
            primitives::sp_button(ui,&mut focus,b,legacy,screen,Some(icons::STOP),"",
                SpButtonKind::Danger,None,0.71);
            let got=ui.ctx().viewport(|v|v.this_pass.widgets.get(a).unwrap().interact_rect);
            let old=ui.ctx().viewport(|v|v.this_pass.widgets.get(b).unwrap().interact_rect);
            assert!((got.height()*2.0-68.16).abs()<0.05);
            assert!((got.width()*2.0-68.16).abs()<0.05);
            assert!((old.height()-paint::MIN_HIT_TARGET_PX).abs()<0.01);
            assert!((old.width()-paint::MIN_HIT_TARGET_PX).abs()<0.01);
            assert!(!got.intersect(old).is_positive());
        });
        textures.finish(&mut out);
    }

    #[test]
    fn w52_detail_retired_stop_consumes_old_a_before_ready_primary() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        ctx.options_mut(|o| o.max_passes = 1.try_into().unwrap());
        ui::install_fonts(&ctx);
        paint::set_reduced_motion_ctx(&ctx, true);
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 720.0));
        let view = Rect::from_min_max(pos2(0.0, 40.0), pos2(1280.0, 680.0));
        let mut bp = BigPicture::default();
        let mut model = sample_game_model(DetailTab::Activity);
        let play = detail_play_id(model.app_id);
        let stop = detail_stop_id(model.app_id);
        bp.focus.current = Some(stop);
        let mut frame = |bp: &mut BigPicture, model: &GameDetailModel, press| {
            let mut intent = None;
            let mut out = ctx.run_ui(egui::RawInput {
                screen_rect: Some(screen), focused: true, ..Default::default()
            }, |ui| {
                ui.set_clip_rect(view);
                bp.recording_fresh_a = press;
                bp.focus.begin(ui, None, press);
                intent = draw_inner(bp, ui, DetailDrawInput {
                    view, top: view.top(), scale: 1.0, lb: false, rb: false, start: false,
                    glyph_family: GlyphFamily::SteamDeck, logo_anchor: None,
                    interface_high_contrast: Some(false), steam_launcher: true, standard_text_scale: false,
                    steam_art: None, store_shots: Vec::new(), social: None, share: None, family: None,
                    primary_scope: None, secondary_scope: Some(Id::new(("stop-fixture", model.app_id))),
                }, model).1;
            });
            textures.finish(&mut out);
            intent
        };
        model.primary_cta = PrimaryCtaKind::Running { can_resume: false };
        assert_eq!(frame(&mut bp, &model, false), None);
        assert!(bp.focus.exists(stop));
        model.primary_cta = PrimaryCtaKind::Play;
        assert_eq!(frame(&mut bp, &model, true), None, "retired Stop A must not launch the ready app");
        assert!(!bp.focus.exists(stop));
        assert!(bp.focus.exists(play));
        assert_eq!(bp.focus.current, Some(play));
        assert!(!bp.focus.take_press());
        assert_eq!(frame(&mut bp, &model, true), Some(GameDetailAction::PrimaryCta));
    }

    #[test]
    fn w23_odin_detail_icon_silhouettes_keep_true_focus_pointer_and_knockouts() {
        use super::super::super::focus::Focus;
        let view = Rect::from_min_max(pos2(0.0, 72.0), pos2(1920.0, 1008.0));
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0));
        let layout = detail_hero_layout(view, 72.0, 72.0, false, false, 1.8, true);
        let ids = [detail_controller_id(440), detail_gear_id(440)];
        let rects = [layout.icon_btn_rects[0].unwrap(), layout.icon_btn_rects[1].unwrap()];
        let icons = [icons::CONTROLLER, icons::GEAR];
        let in_mesh = |mesh: &egui::Mesh, point: Pos2| mesh.indices.chunks_exact(3).any(|ix| {
            let a = mesh.vertices[ix[0] as usize].pos;
            let b = mesh.vertices[ix[1] as usize].pos;
            let c = mesh.vertices[ix[2] as usize].pos;
            let cross = |o: Pos2, x: Pos2, y: Pos2| {
                let p = x - o;
                let q = y - o;
                p.x * q.y - p.y * q.x
            };
            if cross(a, b, c).abs() < 1e-5 { return false; }
            let v = [cross(a, b, point), cross(b, c, point), cross(c, a, point)];
            v.iter().all(|x| *x >= -1e-4) || v.iter().all(|x| *x <= 1e-4)
        });
        for i in 0..2 {
            let ctx = egui::Context::default();
            let mut textures = crate::test_textures::FrameTextures::default();
            ui::install_fonts(&ctx);
            paint::set_reduced_motion_ctx(&ctx, true);
            let mut focus = Focus::default();
            focus.current = Some(ids[i]);
            let mut active = [false; 2];
            let mut frame = |t, accept, events| {
                let mut out = ctx.run_ui(egui::RawInput {
                    screen_rect: Some(screen), time: Some(t), events, ..Default::default()
                }, |ui| {
                    focus.begin(ui, None, accept);
                    let style = DetailPaintStyle::for_frame(ui, 1.8, Some(false))
                        .with_odin_rail(true, false, view, Some(false));
                    for j in 0..2 {
                        let hit = detail_icon_button(ui, &mut focus, ids[j], rects[j], screen,
                            icons[j], "diagnostic", SpPalette::HIGH_EMPHASIS, style);
                        let actual = hit.response.unwrap().interact_rect;
                        // Re-centering can move an edge by one f32 ULP. The
                        // entire visible face must still be the click target.
                        assert!(actual.min.distance(rects[j].min) < 0.001);
                        assert!(actual.max.distance(rects[j].max) < 0.001);
                        assert!(actual.width() >= paint::MIN_HIT_TARGET_PX);
                        active[j] = hit.activated;
                    }
                    focus.end(&ids, ids[i]);
                });
                textures.finish(&mut out);
                (out.shapes, active)
            };
            let (shapes, hits) = frame(1.0, true, vec![]);
            assert!(hits[i] && !hits[1 - i]);
            for j in 0..2 {
                let glyph = shapes.iter().filter_map(|row| match &row.shape {
                    Shape::Mesh(mesh) if !mesh.vertices.is_empty() && mesh.vertices.iter()
                        .all(|v| rects[j].contains(v.pos)) => Some(mesh),
                    _ => None,
                }).next().expect("the bound action must paint a filled mesh, not an outline glyph");
                assert!(glyph.is_valid() && glyph.indices.len() < 1200);
                let ink = if i == j { SpPalette::FOCUS_INK } else { SpPalette::HIGH_EMPHASIS };
                assert!(glyph.vertices.iter().all(|v| v.color == ink));
                let c = rects[j].center();
                let (hole, body) = if j == 0 {
                    (c + vec2(-9.5, -5.2), c + vec2(-15.5, -4.5))
                } else {
                    (c, c + vec2(10.5, 1.0))
                };
                assert!(!in_mesh(glyph, hole), "icon opening must expose the actual face");
                assert!(in_mesh(glyph, body));
                let face = if i == j { SpPalette::FOCUS_BG } else { SpPalette::ICON_BTN_BG };
                assert!(shapes.iter().any(|row| matches!(&row.shape, Shape::Rect(r)
                    if r.rect == rects[j] && r.fill == face)));
            }
            let pos = rects[i].center();
            let button = |pressed| egui::Event::PointerButton {
                pos, pressed, button: egui::PointerButton::Primary, modifiers: egui::Modifiers::NONE,
            };
            assert_eq!(frame(1.2, false, vec![egui::Event::PointerMoved(pos)]).1, [false, false]);
            assert_eq!(frame(1.3, false, vec![button(true)]).1, [false, false]);
            let (_, released) = frame(1.4, false, vec![button(false)]);
            assert!(released[i] && !released[1 - i]);
        }
    }

    #[test]
    fn w23_odin_detail_ambient_reaches_lower_body_without_changing_covered_or_high_contrast_modes() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0));
        let view = Rect::from_min_max(pos2(0.0, 72.0), pos2(1920.0, 1008.0));
        let hero = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 536.0));
        let clip = Rect::from_min_max(pos2(20.0, 940.0), pos2(1900.0, 1004.0));
        let art = egui::load::SizedTexture::new(egui::TextureId::User(512), vec2(512.0, 200.0));
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            for (odin, sound, viewport, contrast, rail, ambient) in [
                (true, false, view, Some(false), true, true),
                (true, false, view, Some(true), true, false),
                (true, false, view, None, true, false),
                (false, false, view, Some(false), false, false),
                (true, true, view, Some(false), false, false),
                (true, false, Rect::from_min_size(view.min, vec2(640.0, 360.0)), Some(false), false, false),
            ] {
                let style = DetailPaintStyle::for_frame(ui, 1.8, contrast)
                    .with_odin_rail(odin, sound, viewport, contrast);
                assert_eq!(style.native_rail, rail);
                assert_eq!(style.native_ambient, ambient);
                paint_detail_art_underlay(ui.painter(), hero, clip, art, style);
            }
        });
        textures.finish(&mut out);
        let mut meshes = out.shapes.iter().filter_map(|row| match &row.shape {
            Shape::Mesh(mesh) if mesh.texture_id == art.id => Some((row.clip_rect, mesh)),
            _ => None,
        });
        let (bounds, mesh) = meshes.next().expect("the native material must reach below the old band");
        assert!(meshes.next().is_none(), "covered/contrast/legacy material must not reach the lower band");
        assert_eq!(bounds, clip);
        assert!(mesh.is_valid() && mesh.vertices.len() == 8);
        assert!(mesh.vertices.iter().any(|v| v.pos.y > 1004.0 && v.color.a() >= 40));
        assert_eq!(mesh.vertices.last().unwrap().color.a(), 0);
        let uv = detail_hero_cover_uv(art, hero).unwrap();
        assert!(mesh.vertices.iter().all(|v| uv.expand(1e-5).contains(v.uv)));
    }

    #[test]
    fn w18_detail_native_pill_keeps_same_order_and_real_pointer_selection() {
        use super::super::super::focus::{Dir, Focus};
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let mut focus = Focus::default();
        let strip = Rect::from_min_size(pos2(40.0, 80.0), vec2(720.0, 84.0));
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(800.0, 360.0));
        let tabs = DetailTab::ALL.map(|tab| SpTabItem {
            id: tab.id(), label: tab.label(), count: (tab == DetailTab::YourStuff).then_some(7),
            unread_dot: tab == DetailTab::Activity,
        });
        let badge = || Some(SpTabAddon { index: 3, icon: icons::CHECK, color: SpPalette::PLAY_GREEN });
        let mut state = (None, [Rect::ZERO; 4]);
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), time: Some(0.0), ..Default::default() }, |ui| {
            focus.begin(ui, None, false);
            state.0 = detail_tab_strip(ui, &mut focus, strip, screen, &tabs, 0, GlyphFamily::Xbox, DetailPaintStyle::for_frame(ui, 1.9, None), badge());
            assert_eq!(state.0, None);
            state.1 = tabs.map(|tab| ui.ctx().read_response(tab.id).unwrap().interact_rect);
        });
        textures.finish(&mut out);
        assert!(state.1.windows(2).all(|r| r[0].right() < r[1].left()));
        assert!((state.1[0].left() + state.1[3].right() - 2.0 * strip.center().x).abs() < 0.01);
        assert!(out.shapes.iter().any(|x| matches!(&x.shape, Shape::Rect(fill)
            if fill.fill == SpPalette::SURFACE_TRANSLUCENT_15 && fill.rect.center() == state.1[0].center()
                && fill.corner_radius.nw > 20)));
        let point = state.1[2].center();
        let button = |pressed| egui::Event::PointerButton {
            pos: point, pressed, button: egui::PointerButton::Primary, modifiers: egui::Modifiers::NONE,
        };
        for (i, events) in [vec![egui::Event::PointerMoved(point)], vec![button(true)], vec![button(false)]].into_iter().enumerate() {
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), time: Some((i + 1) as f64 / 60.0),
                events, ..Default::default() }, |ui| {
                focus.begin(ui, None, false);
                state.0 = detail_tab_strip(ui, &mut focus, strip, screen, &tabs, 0, GlyphFamily::Xbox, DetailPaintStyle::for_frame(ui, 1.9, None), badge());
            });
            textures.finish(&mut out);
        }
        assert_eq!(state.0, Some(DetailTab::Community.index()));
        focus.current = Some(DetailTab::Community.id());
        focus.by_pointer = false;
        for (i, (dir, accept)) in [(Some(Dir::Right), false), (None, true)].into_iter().enumerate() {
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), time: Some((i + 4) as f64 / 60.0),
                ..Default::default() }, |ui| {
                focus.begin(ui, dir, accept);
                state.0 = detail_tab_strip(ui, &mut focus, strip, screen, &tabs, 0, GlyphFamily::Xbox, DetailPaintStyle::for_frame(ui, 1.9, None), badge());
            });
            textures.finish(&mut out);
        }
        assert_eq!(state.0, Some(DetailTab::GameInfo.index()));
    }

    #[test]
    fn tb2_detail_tab_pill_matches_dom_metrics_without_shrinking_hit_height() {
        use super::super::super::focus::Focus;
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1008.0));
        let s = 1.5;
        let strip = Rect::from_min_size(pos2(54.0, 700.0), vec2(1812.0, 44.0 * s));
        let labels = ["Activity", "Your content", "Community", "Game info"];
        let tabs = DetailTab::ALL.map(|tab| SpTabItem {
            id: tab.id(),
            label: labels[tab.index()],
            count: None,
            unread_dot: false,
        });
        for (native, contrast, gap, pad, height) in [
            (true, false, 2.0, 16.0, 34.0),
            (true, true, 5.0, 14.0, 36.0),
            (false, false, 5.0, 14.0, 34.0),
        ] {
            let ctx = egui::Context::default();
            let mut textures = crate::test_textures::FrameTextures::default();
            ui::install_fonts(&ctx);
            let mut focus = Focus::default();
            let mut hits = [Rect::NOTHING; 4];
            let mut out = ctx.run_ui(
                egui::RawInput { screen_rect: Some(screen), ..Default::default() },
                |ui| {
                    focus.begin(ui, None, false);
                    let style = DetailPaintStyle::for_frame(ui, s, Some(contrast))
                        .with_odin_rail(native, false, screen, Some(false));
                    assert_eq!(
                        detail_tab_strip(ui, &mut focus, strip, screen, &tabs, 0, GlyphFamily::Keyboard, style, None),
                        None,
                    );
                    hits = tabs.map(|tab| ui.ctx().read_response(tab.id).unwrap().interact_rect);
                },
            );
            textures.finish(&mut out);
            assert!(hits.iter().all(|hit| (hit.height() - strip.height()).abs() < 0.01));
            assert!(hits.windows(2).all(|pair| (pair[1].left() - pair[0].right() - gap * s).abs() < 0.01));
            let face = out.shapes.iter().find_map(|item| match &item.shape {
                Shape::Rect(rect) if rect.fill == SpPalette::SURFACE_TRANSLUCENT_15 => Some(rect.rect),
                _ => None,
            }).expect("active tab face");
            assert!(hits[0].expand(0.01).contains_rect(face));
            assert!((face.height() - height * s).abs() < 0.01);
            let title = out.shapes.iter().find_map(|item| match &item.shape {
                Shape::Text(t) if t.galley.text() == "ACTIVITY" => Some(t),
                _ => None,
            }).expect("painted active label");
            let size = 12.0 * s;
            let font = if native && !contrast { w::font_bold(size) } else { w::font_semibold(size) };
            let format = &title.galley.job.sections[0].format;
            assert_eq!(format.font_id, font);
            assert_eq!(format.extra_letter_spacing, if native && !contrast { 0.5 * s } else { 0.0 });
            assert!((face.width() - title.galley.size().x - pad * 2.0 * s).abs() < 0.02);
        }
    }

    #[test]
    fn w18_detail_tab_strip_handles_localized_labels_at_narrow_zoom() {
        use super::super::super::focus::Focus;
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let mut focus = Focus::default();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(640.0, 360.0));
        let strip = Rect::from_min_size(pos2(36.0, 48.0), vec2(202.0, 64.0));
        let tabs = ["Actividad detallada", "Deine gespeicherten Inhalte", "Une communauté très longue",
            "Sous-titres et informations de compatibilité"].map(|label| SpTabItem {
                id: Id::unique(label), label, count: Some(999), unread_dot: true,
            });
        let mut hits = [Rect::ZERO; 4];
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            focus.begin(ui, None, false);
            assert_eq!(detail_tab_strip(ui, &mut focus, strip, screen, &tabs, 2, GlyphFamily::Xbox, DetailPaintStyle::for_frame(ui, 2.6, None),
                Some(SpTabAddon { index: 3, icon: icons::CHECK, color: SpPalette::PLAY_GREEN })), None);
            hits = tabs.map(|t| ui.ctx().read_response(t.id).unwrap().interact_rect);
        });
        textures.finish(&mut out);
        assert!(hits.iter().all(|r| r.width() >= paint::MIN_HIT_TARGET_PX - 0.01 && strip.expand(0.01).contains_rect(*r)));
        assert!(hits.windows(2).all(|r| r[0].right() < r[1].left()));
    }

    #[test]
    fn w18_detail_does_not_paint_shoulders_in_keyboard_mode() {
        use super::super::super::focus::Focus;
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(960.0, 360.0));
        let strip = Rect::from_min_size(pos2(40.0, 40.0), vec2(880.0, 66.0));
        for (family, expect) in [(GlyphFamily::Keyboard, false), (GlyphFamily::Xbox, true)] {
            let ctx = egui::Context::default();
            let mut textures = crate::test_textures::FrameTextures::default();
            let mut focus = Focus::default();
            let tabs = DetailTab::ALL.map(|tab| SpTabItem {
                id: tab.id(), label: tab.label(), count: None, unread_dot: false,
            });
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                focus.begin(ui, None, false);
                assert_eq!(detail_tab_strip(ui, &mut focus, strip, screen, &tabs, 0, family, DetailPaintStyle::for_frame(ui, 1.5, None), None), None);
            });
            textures.finish(&mut out);
            for label in ["LB", "RB"] {
                assert_eq!(out.shapes.iter().any(|c| matches!(&c.shape,
                    Shape::Text(t) if t.galley.text() == label)), expect);
            }
        }
    }

    #[test]
    fn w18_detail_gear_art_keeps_crop_anchor_and_bounds_decode_size() {
        let rect = Rect::from_min_size(pos2(10.0, 20.0), vec2(1000.0, 200.0));
        let texture = egui::load::SizedTexture::new(egui::TextureId::User(43), vec2(400.0, 200.0));
        let Shape::Mesh(cover) = detail_gear_art_shape(texture, rect, None).unwrap() else { panic!("image quad") };
        let Shape::Mesh(logo) = detail_gear_art_shape(texture, rect, Some(Align2::LEFT_BOTTOM)).unwrap() else { panic!("image quad") };
        assert!(cover.vertices.iter().all(|v| rect.contains(v.pos) && v.uv.y >= 0.29 && v.uv.y <= 0.71));
        assert!(logo.vertices.iter().all(|v| v.pos.x < 411.0 && rect.contains(v.pos)));
        assert!(detail_gear_art_uri("file:///local-art.png", rect.size(), 1.0).is_none());
        assert!(detail_gear_art_uri("https://example.invalid/hero.webp", rect.size(), f32::NAN).is_none());
        let uri = detail_gear_art_uri("https://example.invalid/hero.webp", rect.size(), 2.0).unwrap();
        assert!(uri.ends_with(",blur"));
        assert_eq!(w::parse_sized(uri.strip_suffix(w::BLUR_SUFFIX).unwrap()),
            Some(("https://example.invalid/hero.webp", false, 512, 128)));
    }


    #[test]
    fn w53_detail_product_art_fallback_draws_stock_and_waits_for_pending_logo() {
        use std::sync::{Arc, Mutex, atomic::{AtomicU8, Ordering}};
        use egui::load::{LoadError, TexturePoll, SizedTexture};
        const CUSTOM_HERO: &str = "file:///synthetic-detail-hero.png";
        const CUSTOM_LOGO: &str = "file:///synthetic-detail-logo.png";
        const RETIRED_HERO: &str = "file:///aurora-local-art/w53-retired-hero.png";
        const RETIRED_LOGO: &str = "file:///aurora-local-art/w53-retired-logo.png";
        struct ArtFixture {
            phase: Arc<AtomicU8>,
            requests: Arc<Mutex<Vec<String>>>,
            hero: String,
            logo: String,
            header: String,
        }
        impl egui::load::TextureLoader for ArtFixture {
            fn id(&self) -> &str { "w53-detail-product-art" }
            fn load(&self, _: &egui::Context, uri: &str, _: egui::TextureOptions,
                _: egui::load::SizeHint) -> egui::load::TextureLoadResult {
                self.requests.lock().unwrap().push(uri.to_owned());
                let phase = self.phase.load(Ordering::Relaxed);
                let ready = |id, size| Ok(TexturePoll::Ready {
                    texture: SizedTexture::new(egui::TextureId::User(id), size),
                });
                let pending = || Ok(TexturePoll::Pending { size: None });
                if uri.starts_with(RETIRED_HERO) || uri.starts_with(RETIRED_LOGO) {
                    // A retired, resident texture deliberately answers Ready.
                    return ready(907, vec2(1200.0, 400.0));
                }
                if uri.starts_with(CUSTOM_HERO) || uri.starts_with(CUSTOM_LOGO) {
                    return if phase == 2 || phase == 5 { pending() }
                        else if phase == 6 { ready(if uri.starts_with(CUSTOM_HERO) { 908 } else { 909 }, vec2(1200.0, 400.0)) }
                        else { Err(LoadError::NotSupported) };
                }
                if uri.starts_with(&self.hero) {
                    return if phase == 3 || phase == 4 || phase == 5 || phase == 6 { Err(LoadError::NotSupported) }
                        else if uri.ends_with(w::BLUR_SUFFIX) { ready(906, vec2(512.0, 128.0)) }
                        else { ready(901, vec2(1920.0, 622.0)) };
                }
                if uri.starts_with(&self.logo) {
                    return if phase == 2 { pending() }
                        else if (3..=7).contains(&phase) { Err(LoadError::NotSupported) }
                        else { ready(902, vec2(600.0, 240.0)) };
                }
                if uri.starts_with(&self.header) && phase != 4 {
                    return ready(903, vec2(460.0, 215.0));
                }
                Err(LoadError::NotSupported)
            }
            fn forget(&self, _: &str) {}
            fn forget_all(&self) {}
            fn byte_size(&self) -> usize { 0 }
        }
        assert!(!crate::local_art::is_registered_uri(RETIRED_HERO));
        assert!(!crate::local_art::is_registered_uri(RETIRED_LOGO));
        let mut model = sample_game_model(DetailTab::Activity);
        model.app_id = 28_984_211;
        model.name = "Synthetic W53 Product".into();
        let phase = Arc::new(AtomicU8::new(0));
        let requests = Arc::new(Mutex::new(Vec::new()));
        let hero = art::hero(model.app_id);
        let logo = art::logo(model.app_id);
        let header = art::header(model.app_id);
        let ctx = egui::Context::default();
        ctx.add_texture_loader(Arc::new(ArtFixture { phase: phase.clone(), requests: requests.clone(),
            hero: hero.clone(), logo: logo.clone(), header: header.clone() }));
        let mut textures = crate::test_textures::FrameTextures::default();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0));
        let view = Rect::from_min_max(pos2(0.0, 72.0), pos2(1920.0, 1008.0));
        let layout = detail_hero_layout(view, view.top(), 72.0, false, false, 1.8, true);
        for mode in 0..=6 {
            phase.store(mode, Ordering::Relaxed);
            requests.lock().unwrap().clear();
            let (chosen_hero, chosen_logo) = if mode == 1 { (RETIRED_HERO, RETIRED_LOGO) }
                else { (CUSTOM_HERO, CUSTOM_LOGO) };
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                let child = super::super::super::menu::clipped_child(ui, layout.hero_rect, screen);
                let style = DetailPaintStyle::for_frame(&child, 1.8, Some(false))
                    .with_odin_rail(true, false, view, Some(false));
                let body = paint_hero_banner_with_art(&child, &layout, &model, Some(LibraryLogoAnchor::CenterCenter),
                    false, view, style, None, chosen_hero, chosen_logo);
                assert_eq!(body.caption_below_cover, mode == 3);
                if mode <= 2 {
                    assert_eq!(body.texture.map(|t| t.id), Some(egui::TextureId::User(906)),
                        "stock hero's real soft material must follow the drawn source");
                }
            });
            textures.finish(&mut out);
            let shapes = flatten_clipped_shapes(&out.shapes);
            let painted = |id: u64| shapes.iter().any(|s| match s {
                Shape::Mesh(m) => m.texture_id == egui::TextureId::User(id),
                Shape::Rect(r) => r.brush.as_ref().is_some_and(|b| b.fill_texture_id == egui::TextureId::User(id)),
                _ => false,
            });
            assert_eq!(painted(901), mode <= 2, "stock hero");
            assert_eq!(painted(902), mode <= 1, "stock logo");
            assert_eq!(painted(903), mode == 3, "header only after both heroes missing");
            assert!(!painted(907), "retired cache must not draw");
            assert_eq!(painted(908), mode == 6, "valid custom hero");
            assert_eq!(painted(909), mode == 6, "valid custom logo");
            assert_eq!(shapes.iter().any(|s| matches!(s, Shape::Text(t) if t.galley.text() == model.name)),
                mode == 4, "title only when both logos missing and hero absent");
            let asked = requests.lock().unwrap();
            assert!(!asked.iter().any(|uri| uri.starts_with(RETIRED_HERO) || uri.starts_with(RETIRED_LOGO)));
            if mode <= 2 {
                assert!(asked.iter().any(|uri| uri.starts_with(&hero) && uri.ends_with(w::BLUR_SUFFIX)));
                assert!(!asked.iter().any(|uri| uri.starts_with(&header)));
                let end = layout.hero_rect.top() + layout.hero_rect.width() * (SpMetrics::DETAIL_TOP_GRADIENT_HEIGHT / 1353.5);
                assert!(shapes.iter().any(|s| matches!(s, Shape::Mesh(m) if
                    m.vertices.iter().any(|v| v.color == SpPalette::BAR_TRANSLUCENT_BG && v.pos == layout.hero_rect.min)
                    && m.vertices.iter().any(|v| v.color == Color32::TRANSPARENT && (v.pos.y-end).abs()<0.25)
                )), "native veil bound to actual stock hero");
            }
            if mode <= 1 || mode == 6 {
                let expected = detail_logo_slot(&layout, Some(LibraryLogoAnchor::CenterCenter), mode == 6).0;
                let id = egui::TextureId::User(if mode == 6 { 909 } else { 902 });
                assert!(shapes.iter().any(|s| matches!(s, Shape::Mesh(m) if m.texture_id == id
                    && m.vertices.iter().all(|v| expected.expand(1.0).contains(v.pos)))),
                    "actual local image, not the failed custom URI, selects the anchor");
            }
        }

        // Follow the real Detail layout and painter, not just the artwork
        // classifier above. A ready cover stays live while the same logo goes
        // Pending -> Missing -> Ready. Each route shares the same texture
        // consumer as the initial art frames, including viewport changes.
        ui::install_fonts(&ctx);
        let mut bp = BigPicture::default();
        model.friends_playing.clear();
        model.has_community_news_page = false;
        model.activities[0].subtitle.clear();
        let article = model.activities[0].title.clone();
        bp.focus.current = Some(DetailTab::Activity.id());
        for (lang, title, width, scale, preference) in [
            (i18n::Lang::English, "Synthetic caption for an unusually long title", 1280.0, 1.0, ViewScalePreference::Manual(1.0)),
            (i18n::Lang::SimplifiedChinese, "用于回归测试的合成长标题游戏", 1360.0, 1.42, ViewScalePreference::Auto { restore: 1.0 }),
            (i18n::Lang::English, "Synthetic caption for an unusually long title", 960.0, 1.5, ViewScalePreference::Manual(1.5)),
        ] {
            model.name = title.to_owned();
            let screen = Rect::from_min_size(Pos2::ZERO, vec2(width, 1080.0));
            let view = Rect::from_min_max(pos2(0.0, 72.0), pos2(width, 1008.0));
            crate::builtin::with_language(lang, || {
                let mut frame = |mode: u8, scroll: f32| {
                    phase.store(mode, Ordering::Relaxed);
                    let mut result = (0.0, None);
                    let mut tabs = None;
                    let mut body_clip = None;
                    let mut out = ctx.run_ui(egui::RawInput {
                        screen_rect: Some(screen), focused: true, ..Default::default()
                    }, |ui| {
                        ui.set_clip_rect(view);
                        bp.focus.begin(ui, None, false);
                        let (height, action, _, _) = draw_inner_observed(&mut bp, ui, DetailDrawInput {
                            view, top: view.top() - scroll, scale, lb: false, rb: false, start: false,
                            glyph_family: GlyphFamily::SteamDeck, logo_anchor: None,
                            interface_high_contrast: Some(false), steam_launcher: true,
                            standard_text_scale: true, steam_art: None, store_shots: Vec::new(),
                            social: None, share: None, family: None, primary_scope: None,
                            secondary_scope: None,
                        }, &model, None, None, None, None, DetailNavView::default(), Some(preference));
                        result = (height, action);
                        tabs = ui.ctx().read_response(DetailTab::Activity.id()).map(|r| r.rect);
                        body_clip = detail_reveal(ui.ctx(), &Page::Game(model.app_id), bp.page_focus_epoch)
                            .map(|g| (g.body, g.pinned));
                    });
                    textures.finish(&mut out);
                    assert!(result.1.is_none(), "art readback is not navigation");
                    assert_eq!(bp.focus.current, Some(DetailTab::Activity.id()));
                    let text = |label: &str| out.shapes.iter().find_map(|row| match &row.shape {
                        Shape::Text(t) if t.galley.text() == label => Some((t.pos, row.clip_rect)),
                        _ => None,
                    });
                    (result.0, tabs, body_clip, text(&article), text(title))
                };
                let top_pending = frame(2, 0.0);
                let top_missing = frame(7, 0.0);
                let top_ready = frame(8, 0.0);
                assert!(top_pending.4.is_none() && top_ready.4.is_none(),
                    "never render fallback title for pending or ready logo");
                assert!(top_missing.4.is_some(), "known missing logo with live cover draws the title");
                let top_row = top_pending.3.expect("actual Activity headline in the production paint");
                let tab = top_pending.1.expect("Activity tab at top");
                // Measure the real top frame. Probe just before the pin and
                // with the headline reading point shortly below the pinned clip.
                let near = (tab.top() - view.top() - 10.0).max(0.0);
                let deep = (top_row.0.y - view.top() - tab.height() - 14.0).max(near);
                for scroll in [0.0, near, deep] {
                    let pending = frame(2, scroll);
                    for after in [frame(7, scroll), frame(8, scroll)] {
                        assert_eq!(pending.0, after.0, "natural page extent changed at scale {scale}");
                        assert_eq!(pending.1, after.1, "tab geometry changed at scroll {scroll}");
                        assert_eq!(pending.2, after.2, "body clip/ownership changed");
                        assert_eq!(pending.3, after.3, "reading point changed without input");
                        assert!(after.3.is_some(), "test cannot pass with a clipped-away headline");
                    }
                }
                if top_pending.2.is_some() {
                    assert!(frame(2, deep).2.is_some_and(|(_, pinned)| pinned),
                        "the wide case must exercise genuinely pinned tabs");
                }
                // A fresh scroll distance still translates the same body row.
                let y = frame(8, near).3.unwrap().0.y;
                let moved = frame(7, near + 8.0).3.unwrap().0.y;
                assert!((y - moved - 8.0).abs() < 0.5, "art transition must not consume user scroll");
            });
        }
    }

    #[test]
    fn w21_ready_sharp_hero_keeps_edge_when_the_ambient_decode_cannot_draw() {
        struct HeroFixture {
            sharp_uri: String,
            art: egui::load::SizedTexture,
        }
        impl egui::load::TextureLoader for HeroFixture {
            fn id(&self) -> &str { "w21-ready-detail-hero" }
            fn load(
                &self, _: &egui::Context, uri: &str, _: egui::TextureOptions, _: egui::load::SizeHint,
            ) -> egui::load::TextureLoadResult {
                use egui::load::{LoadError, TexturePoll};
                if uri == self.sharp_uri || uri.strip_prefix(self.sharp_uri.as_str())
                    .is_some_and(|suffix| suffix.starts_with("#sir-fit="))
                {
                    if uri.ends_with(w::BLUR_SUFFIX) {
                        return Ok(TexturePoll::Pending { size: None });
                    }
                    return Ok(TexturePoll::Ready { texture: self.art });
                }
                Err(LoadError::NotSupported)
            }
            fn forget(&self, _: &str) {}
            fn forget_all(&self) {}
            fn byte_size(&self) -> usize { 0 }
        }

        let mut model = sample_game_model(DetailTab::Activity);
        model.app_id = 21_704_183;
        let url = crate::builtin::library::game_art_hero(model.app_id);
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0));
        let view = Rect::from_min_max(pos2(0.0, 72.0), pos2(1920.0, 1008.0));
        let layout = compute_detail_hero_layout(view, 72.0, 72.0, false, false, 1.8);
        let art = egui::load::SizedTexture::new(egui::TextureId::User(217), vec2(1920.0, 622.0));

        for (ready, high_contrast, interface_high_contrast, wants_native_edge) in [
            (true, false, None, true),
            (true, true, None, false),
            (false, false, None, false),
            (true, true, Some(false), true),
            (true, true, Some(true), false),
        ] {
            let ctx = egui::Context::default();
            let mut textures = crate::test_textures::FrameTextures::default();
            if ready {
                ctx.add_texture_loader(std::sync::Arc::new(HeroFixture { sharp_uri: url.clone(), art }));
            }
            ctx.data_mut(|d| d.insert_temp(Id::unique("aurora_decky_live_high_contrast"), high_contrast));
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                let child = super::super::super::menu::clipped_child(ui, layout.hero_rect, screen);
                let style = DetailPaintStyle::for_frame(&child, 1.8, interface_high_contrast);
                let body = paint_hero_banner(&child, &layout, &model, None, false, view, style, None);
                assert!(body.texture.is_none() && body.wash.is_none(),
                    "there is no soft texture in the fixture");
            });
            textures.finish(&mut out);
            let (edge, shade) = detail_hero_edge_shade(layout.hero_rect, wants_native_edge);
            let shapes = flatten_clipped_shapes(&out.shapes);
            let painted_hero = shapes.iter().any(|s| match s {
                Shape::Mesh(mesh) => mesh.texture_id == art.id,
                Shape::Rect(rect) => rect.brush.as_ref().is_some_and(|brush| brush.fill_texture_id == art.id),
                _ => false,
            });
            assert_eq!(painted_hero, ready, "the normal texture must really be painted");
            assert!(shapes.iter().any(|s| matches!(s, Shape::Mesh(mesh)
                if mesh.vertices.iter().any(|v| v.pos == edge.left_top() && v.color == Color32::TRANSPARENT)
                    && mesh.vertices.iter().any(|v| v.pos == edge.right_bottom() && v.color == shade))),
                "sharp-ready / inherited / interface = {ready}/{high_contrast}/{interface_high_contrast:?}");
        }
    }

    #[test]
    fn w21_installed_play_paints_native_leading_triangle_and_keeps_accessible_focus() {
        use super::super::super::focus::Focus;
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        ui::install_fonts(&ctx);
        paint::set_reduced_motion_ctx(&ctx, true);
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0));
        let id = detail_play_id(21_704_183);
        let rect = Rect::from_min_size(pos2(54.0, 567.0), vec2(399.0, 91.0));
        let s = 1.9;
        let (px, label_x) = (rect.left() + 19.7 * s, rect.left() + 56.0 * s);
        for (at, label, high_contrast) in [(1.0, "Play", false), (1.1, "Iniciar el juego", false),
            (1.2, "Play", true)]
        {
            ctx.data_mut(|d| d.insert_temp(Id::unique("aurora_decky_live_high_contrast"), high_contrast));
            let mut focus = Focus::default();
            focus.current = Some(id);
            let mut out = ctx.run_ui(egui::RawInput {
                screen_rect: Some(screen), time: Some(at), ..Default::default()
            }, |ui| {
                focus.begin(ui, None, false);
                let hit = detail_installed_play_button(ui, &mut focus, id, rect, screen, label, DetailPaintStyle::for_frame(ui, s, None));
                assert!(hit.focused && !hit.activated);
                assert_eq!(hit.response.unwrap().interact_rect, rect);
                focus.end(&[id], id);
            });
            textures.finish(&mut out);
            let shapes = flatten_clipped_shapes(&out.shapes);
            assert!(shapes.iter().any(|s| matches!(s, Shape::Path(path)
                if path.closed && path.fill == SpPalette::HIGH_EMPHASIS && path.points.len() == 15
                    && (path.points[0].x - px).abs() < 0.001
                    && (path.points[7].y - rect.center().y).abs() < 0.001
                    && path.points[7].x > px && path.points[7].x < label_x)));
            assert!(shapes.iter().any(|shape| matches!(shape, Shape::Text(text)
                if text.galley.text() == label && (text.pos.x - label_x).abs() < 0.001
                    && text.galley.job.sections[0].format.font_id
                        == w::font_medium(SpTypography::FIELD_LABEL * s))));
            assert!(shapes.iter().any(|s| matches!(s, Shape::Rect(r)
                if r.rect == rect && r.fill == SpPalette::PLAY_GREEN)));
            assert_eq!(shapes.iter().any(|s| matches!(s, Shape::Rect(r)
                if r.rect.width() > rect.width() && r.stroke.color == SpPalette::FOCUS_BG)), high_contrast);
        }
    }


    #[test]
    fn w22_detail_icon_preserves_real_focus_without_borrowing_fps_outline() {
        use super::super::super::focus::Focus;
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        ui::install_fonts(&ctx);
        paint::set_reduced_motion_ctx(&ctx, true);
        let inherited = Id::unique("aurora_decky_live_high_contrast");
        ctx.data_mut(|d| d.insert_temp(inherited, true));
        let icon_id = detail_gear_id(440);
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(960.0, 540.0));
        let rect = Rect::from_min_size(pos2(80.0, 100.0), vec2(48.0, 48.0));
        for (at, interface, has_rim) in [(1.0, Some(false), false), (1.1, Some(true), true), (1.2, None, true)] {
            let mut focus = Focus::default();
            focus.current = Some(icon_id);
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), time: Some(at),
                ..Default::default() }, |ui| {
                focus.begin(ui, None, true);
                let style = DetailPaintStyle::for_frame(ui, 1.0, interface);
                let hit = detail_icon_button(ui, &mut focus, icon_id, rect, screen,
                    icons::GEAR, "Manage", SpPalette::HIGH_EMPHASIS, style);
                assert!(hit.focused && hit.activated);
                assert_eq!(hit.response.unwrap().interact_rect, rect);
                assert_eq!(ui.ctx().data(|d| d.get_temp::<bool>(inherited)), Some(true),
                           "never modify the shared Decky/FPS preference");
                focus.end(&[icon_id], icon_id);
            });
            textures.finish(&mut out);
            let shapes = flatten_clipped_shapes(&out.shapes);
            assert!(shapes.iter().any(|s| matches!(s, Shape::Rect(r)
                if r.rect == rect && r.fill == SpPalette::FOCUS_BG)));
            assert_eq!(shapes.iter().any(|s| matches!(s, Shape::Rect(r)
                if r.rect.width() > rect.width() && r.stroke.color == SpPalette::BLUE_8)), has_rim);
        }
    }

    #[test]
    fn w19_ready_detail_hero_keeps_scenery_at_the_edge_with_the_original_missing_art_fallback() {
        let hero = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 536.0));
        let (ready, shade) = detail_hero_edge_shade(hero, true);
        let (fallback, opaque) = detail_hero_edge_shade(hero, false);
        assert!(ready.top() > hero.height() * 0.8);
        assert!(shade.a() < 64);
        assert!((fallback.top() - hero.height() * 0.42).abs() < 0.001);
        assert_eq!(opaque, SpPalette::GREYNEUTRAL_2);
        assert_eq!(ready.bottom(), hero.bottom());
    }

    #[test]
    fn w19_detail_ambient_mesh_uses_the_real_hero_texture_inside_body_clip_only() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0));
        let hero = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 536.0));
        let body_clip = Rect::from_min_max(pos2(20.0, 76.0), pos2(1900.0, 840.0));
        let art = egui::load::SizedTexture::new(egui::TextureId::User(109), vec2(400.0, 200.0));
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            let painter = ui.painter().with_clip_rect(screen);
            let above_only = Rect::from_min_max(screen.min, pos2(screen.right(), hero.bottom() - 1.0));
            let style = DetailPaintStyle::for_frame(ui, 1.9, None);
            paint_detail_art_underlay(&painter, hero, above_only, art, style);
            paint_detail_art_underlay(&painter, hero, body_clip, art, style);
        });
        textures.finish(&mut out);
        let mut quads = out.shapes.iter().filter_map(|item| match &item.shape {
            Shape::Mesh(mesh) if mesh.texture_id == art.id => Some((item.clip_rect, mesh)),
            _ => None,
        });
        let (clip, mesh) = quads.next().expect("one real textured underlay");
        assert!(quads.next().is_none());
        assert_eq!(clip.min, pos2(body_clip.left(), hero.bottom()));
        assert_eq!(clip.max, body_clip.max);
        assert!(mesh.is_valid() && mesh.vertices.len() == 6 && mesh.indices.len() == 12);
        let uv = detail_hero_cover_uv(art, hero).unwrap();
        assert_eq!(mesh.vertices[0].uv, uv.left_bottom());
        assert_eq!(mesh.vertices[1].uv, uv.right_bottom());
        assert!(mesh.vertices.iter().all(|v| uv.expand(1e-5).contains(v.uv)));
        assert!(mesh.vertices[4].uv.y < mesh.vertices[0].uv.y);
        assert!(mesh.vertices[0].color.a() > mesh.vertices[2].color.a());
        assert_eq!(mesh.vertices[4].color.a(), 0);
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
    fn w36a_detail_model_hits_across_scroll_and_retires_on_visual_changes() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
            let view = Rect::from_min_size(Pos2::ZERO, vec2(800.0, 600.0));
            let mut model = sample_game_model(DetailTab::Activity);
            let style = DetailPaintStyle::for_frame(ui, 1.0, Some(false));
            let read = |m: &GameDetailModel, v: Rect, s, steam, focus|
                detail_paint_model(ui, m, v, s, steam, focus, false, Some(200));
            let a = read(&model, view, style, true, None);
            let b = read(&model, view.translate(vec2(0.0, -180.0)), style, true, None);
            assert!(std::sync::Arc::ptr_eq(&a, &b));
            let changed = |old: &std::sync::Arc<DetailPaintModel>, new: std::sync::Arc<DetailPaintModel>| {
                assert!(!std::sync::Arc::ptr_eq(old, &new)); new
            };
            model.app_id += 1;
            let b = changed(&a, read(&model, view, style, true, None));
            model.primary_cta = PrimaryCtaKind::Install;
            let b = changed(&b, read(&model, view, style, true, None));
            model.primary_cta = PrimaryCtaKind::Downloading { progress: 0.25, label: String::new() };
            let b = changed(&b, read(&model, view, style, true, None));
            assert_eq!(b.cta.3, Some(0.25));
            let focus = Some(detail_play_id(model.app_id));
            let b = changed(&b, read(&model, view, style, true, focus));
            let narrow = view.shrink(16.0);
            let b = changed(&b, read(&model, narrow, style, true, focus));
            model.name.push('!');
            model.play_time.push('!');
            let b = changed(&b, read(&model, narrow, style, true, focus));
            assert_eq!(b.title, model.name);
            assert!(b.facts.iter().any(|fact| fact.value == model.play_time));
            changed(&b, read(&model, narrow, style, false, focus));
        });
        textures.finish(&mut out);
    }

    #[test]
    fn cached_detail_achievement_art_matches_game_lock_and_visibility() {
        let base = "https://cdn.akamai.steamstatic.com/steamcommunity/public/images/apps/12/";
        let color = format!("{base}color.jpg");
        let gray = format!("{base}gray.jpg");
        let mut a = model::Achievement {
            icon: color.clone(), icon_gray: gray.clone(), name: "real unlock".into(),
            ..Default::default()
        };
        assert_eq!(DetailAchievementItem::from_cached(12, &a, true).icon, Some(gray.clone()));
        a.hidden = true;
        let item = DetailAchievementItem::from_cached(12, &a, true);
        assert!(item.icon.is_none());
        assert_ne!(item.name, a.name);
        a.unlocked = true;
        assert_eq!(DetailAchievementItem::from_cached(12, &a, true).icon, Some(color.clone()));
        assert_eq!(
            DetailAchievementItem::from_cached(12, &a, false).icon,
            Some(format!("{}{color}", crate::image_cache::CACHED_ART_PREFIX)),
        );
        assert!(DetailAchievementItem::from_cached(13, &a, true).icon.is_none());
        a.icon = format!("{base}color.jpg?credential=fixture");
        assert_eq!(DetailAchievementItem::from_cached(12, &a, true).icon, Some(gray));
        a.icon_gray = "https://example.invalid/gray.jpg".into();
        assert!(DetailAchievementItem::from_cached(12, &a, true).icon.is_none());
    }

    #[test]
    fn cached_detail_avatar_replaces_only_its_own_valid_hash() {
        let mut p = model::Persona {
            avatar_hash: Some("1234567890abcdef1234567890abcdef12345678".into()),
            ..Default::default()
        };
        let first = DetailFriendPlaying::from_cached(&p).avatar.unwrap();
        p.avatar_hash = Some("ffffffffffffffffffffffffffffffffffffffff".into());
        assert_ne!(DetailFriendPlaying::from_cached(&p).avatar.as_deref(), Some(first.as_str()));
        for bad in ["", "https://example.invalid/img", "0000000000000000000000000000000000000000"] {
            p.avatar_hash = Some(bad.into());
            assert!(DetailFriendPlaying::from_cached(&p).avatar.is_none());
        }
        p.avatar_hash = None;
        assert!(DetailFriendPlaying::from_cached(&p).avatar.is_none());
    }

    #[test]
    fn detail_category_badges_only_include_known_present_metadata() {
        assert!(detail_category_badges(&[0, 9999]).is_empty());
        assert_eq!(detail_category_badges(&[30, 2, 2, 9999]), vec![t!("Single-player"), t!("Workshop")]);
    }

    #[test]
    fn w44_detail_transfer_keeps_command_phase_and_measurement_separate() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        ui::install_fonts(&ctx);
        let view = Rect::from_min_size(Pos2::ZERO, vec2(400.0, 360.0));
        let mut model = sample_game_model(DetailTab::Activity);
        let id = detail_play_id(model.app_id);
        let command = t!("View Downloads");
        for (scale, phase, progress) in [(1.0, "Paused 63%", Some(0.63)), (1.5, "校验中 27%", Some(0.27)),
            (1.5, "Preparing", None)] {
            let label = format!("{command} · {phase}");
            model.primary_cta = match progress {
                Some(progress) => PrimaryCtaKind::Downloading { progress, label },
                None => PrimaryCtaKind::Status { label, icon: icons::DOWNLOAD },
            };
            assert_eq!(detail_transfer_copy(&model), Some((command, phase)));
            let rect = Rect::from_min_size(pos2(20.0, 90.0), vec2(170.0, 48.0 * scale));
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(view), ..Default::default() }, |ui| {
                let mut focus = super::super::super::focus::Focus::default();
                let style = DetailPaintStyle::for_frame(ui, scale, None);
                assert!(!detail_primary_cta_button(ui, &mut focus, id, rect, view, &model, style).activated);
                let too_narrow = Rect::from_min_size(rect.min, vec2(26.0, rect.height()));
                assert!(!detail_action_slot_clip(ui, too_narrow, view).is_positive());
            });
            textures.finish(&mut out);
            let (phase_text, measured) = if progress.is_some() {
                let (state, percent) = phase.rsplit_once(' ').expect("measured test label");
                (state, Some(percent))
            } else { (phase, None) };
            let text: Vec<_> = out.shapes.iter().filter_map(|paint| match &paint.shape {
                egui::Shape::Text(text) if [Some(command), Some(phase_text), measured]
                    .into_iter().flatten().any(|label| text.galley.job.text == label) => {
                    assert!(rect.contains_rect(paint.clip_rect));
                    Some((text.galley.job.text.as_str(), text.pos.y))
                }
                _ => None,
            }).collect();
            assert_eq!(text.len(), if measured.is_some() { 3 } else { 2 });
            assert_eq!(text[0].0, command);
            assert_eq!(text[1].0, phase_text);
            assert!(text[0].1 < text[1].1, "command may not occupy phase line");
            if let Some(percent) = measured { assert_eq!(text[2].0, percent); }

        }
        model.primary_cta = PrimaryCtaKind::Status { label: "Paused".into(), icon: icons::DOWNLOAD };
        assert_eq!(detail_transfer_copy(&model), Some((command, "Paused")));
        assert!(resolve_primary_cta(&model).3.is_none(), "held pause has no measured gauge");
        model.primary_cta = PrimaryCtaKind::Status { label: "—".into(), icon: icons::CLOUD_CHECK };
        assert!(detail_transfer_copy(&model).is_none());
        assert!(resolve_primary_cta(&model).3.is_none(), "unknown Cloud is not progress");
    }

    #[test]
    fn w51_detail_transfer_narrow_measured_suffix_is_not_ellipsized() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        ui::install_fonts(&ctx);
        let view = Rect::from_min_size(Pos2::ZERO, vec2(400.0, 240.0));
        let mut model = sample_game_model(DetailTab::Activity);
        let label = format!("{} · Verifying a long localized phase 63%", t!("View Downloads"));
        model.primary_cta = PrimaryCtaKind::Downloading { progress: 0.63, label };
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(view), ..Default::default() }, |ui| {
            let mut focus = super::super::super::focus::Focus::default();
            let style = DetailPaintStyle::for_frame(ui, 1.5, None);
            let scale = primitives::sanitize_scale(style.scale);
            let height = 72.0;
            let text_scale = scale.min(height / 42.0);
            let number_w = paint::text_width(ui.painter(), "63%",
                w::font_medium(14.0 * text_scale)) + 2.0 * text_scale;
            // Choose from real font metrics: the number fits but not the old
            // minimum phase width. This does not depend on a particular font.
            let target_width = ((number_w + 8.0 * text_scale) / 0.76)
                .min(number_w + 8.0 * text_scale + 24.0 * scale);
            let actual_width = target_width - 2.0 * (12.0 * scale).min(target_width * 0.12);
            assert!(actual_width >= number_w && actual_width < number_w + 24.0 * text_scale);
            let rect = Rect::from_min_size(pos2(20.0, 90.0), vec2(target_width, height));
            assert!(!detail_primary_cta_button(ui, &mut focus, detail_play_id(model.app_id),
                rect, view, &model, style).activated);
        });
        textures.finish(&mut out);
        let measured = out.shapes.iter().filter_map(|p| match &p.shape {
            egui::Shape::Text(text) if text.galley.job.text == "63%" => Some(text),
            _ => None,
        }).count();
        assert_eq!(measured, 1, "the actual measured suffix must remain legible");
    }

    #[test]
    fn re9_detail_queued_and_launching_have_no_fake_progress() {
        let mut model = sample_game_model(DetailTab::Activity);
        model.primary_cta = PrimaryCtaKind::Queued;
        let queued = resolve_primary_cta(&model);
        assert_eq!(queued.0, Some(icons::CLOCK));
        assert_eq!(queued.1, format!("{} · {}", t!("View Downloads"), t!("Queued")).to_uppercase());
        assert_eq!(detail_transfer_copy(&model), Some((t!("View Downloads"), t!("Queued"))));
        assert!(matches!(queued.2, SpButtonKind::Neutral) && queued.3.is_none());
        model.primary_cta = PrimaryCtaKind::Running { can_resume: false };
        let playing = resolve_primary_cta(&model);
        assert_eq!(playing.0, Some(icons::INFO));
        assert_eq!(playing.1, t!("Playing now").to_uppercase());
        assert!(matches!(playing.2, SpButtonKind::Neutral) && playing.3.is_none());
        model.primary_cta = PrimaryCtaKind::Running { can_resume: true };
        let resume = resolve_primary_cta(&model);
        assert_eq!(resume.0, Some(icons::PLAY));
        assert!(matches!(resume.2, SpButtonKind::PlayGreen) && resume.3.is_none());
        for cancelable in [false,true] {
            model.primary_cta = PrimaryCtaKind::Launching { label: "Fixture".into(), cancelable };
            let cta = resolve_primary_cta(&model);
            assert_eq!(cta.0, Some(if cancelable { icons::X } else { icons::CLOCK }));
            assert!(cta.3.is_none());
        }
        model.is_soundtrack=true;
        assert_eq!(resolve_primary_cta(&model).0, Some(icons::STORE));
    }

    #[test]
    fn re9_cloud_and_sticky_motion_exact_endpoints() {
        let base = SpPalette::AMBER;
        assert_eq!(cloud_sync_color(base,0.0),base);
        assert_eq!(cloud_sync_color(base,0.75),Color32::from_rgb(0x3d,0x44,0x50));
        assert_eq!(cloud_sync_color(base,1.5),base);
        assert_eq!(cloud_sync_color(base,f64::NAN),base);
        let glass=StickyGlass { scope: Id::new("test"), last_frame: 0, from:0.0,target:true,start:0.0 };
        assert_eq!(glass.value(0.0),0.0);
        assert!((glass.value(0.105)-0.5).abs()<0.0001);
        assert_eq!(glass.value(0.210),1.0);
        assert_eq!(glass.value(1.0),1.0);
        let reverse=StickyGlass { from:1.0,target:false,..glass };
        assert_eq!(reverse.value(0.210),0.0);
    }

    #[test]
    fn w52_detail_playing_status_retires_the_fallback_primary_not_stop() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        ctx.options_mut(|o| o.max_passes = 1.try_into().unwrap());
        ui::install_fonts(&ctx);
        paint::set_reduced_motion_ctx(&ctx, true);
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 720.0));
        let view = Rect::from_min_max(pos2(0.0, 40.0), pos2(1280.0, 680.0));
        let mut bp = BigPicture::default();
        let mut model = sample_game_model(DetailTab::GameInfo);
        model.primary_cta = PrimaryCtaKind::Running { can_resume: false };
        model.cloud_status = "无法同步云存档".into();
        model.cloud_requires_attention = true;
        let play = detail_play_id(model.app_id);
        let gear = detail_gear_id(model.app_id);
        let stop = detail_stop_id(model.app_id);
        bp.focus.current = Some(play);
        let mut out = ctx.run_ui(
            egui::RawInput { screen_rect: Some(screen), focused: true, ..Default::default() },
            |ui| {
                ui.set_clip_rect(view);
                bp.recording_fresh_a = true;
                bp.focus.begin(ui, None, true);
                let (_, intent) = draw_inner(&mut bp, ui, DetailDrawInput {
                    view, top: view.top(), scale: 1.0, lb: false, rb: false, start: false,
                    glyph_family: GlyphFamily::SteamDeck, logo_anchor: None,
                    interface_high_contrast: Some(false), steam_launcher: true,
                    standard_text_scale: false, steam_art: None, store_shots: Vec::new(),
                    social: None, share: None, family: None,
                    // The fixture supplies an otherwise admissible primary.
                    // Assert on renderer intents only, never dispatch any command.
                    primary_scope: None, secondary_scope: Some(Id::new(("w52-running", model.app_id))),
                }, &model);
                assert_eq!(intent, None, "an old A is neither a transfer nor a fresh Gear press");
                assert!(!bp.focus.exists(play), "a running status has no live primary target");
                assert!(bp.focus.exists(stop), "the separate Stop target remains present");
                assert_eq!(bp.focus.current, Some(gear));
                assert!(!bp.focus.take_press());
            },
        );
        textures.finish(&mut out);
        let status = t!("Playing now").to_uppercase();
        assert!(flatten_clipped_shapes(&out.shapes).iter().any(|shape|
            matches!(shape, Shape::Text(text) if text.galley.job.text == status)));
    }

    #[test]
    fn w52_detail_transfer_phase_and_cloud_recovery_follow_the_current_app() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        ctx.options_mut(|o| o.max_passes = 1.try_into().unwrap());
        ui::install_fonts(&ctx);
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(400.0, 240.0));
        let rect = Rect::from_min_size(pos2(20.0, 90.0), vec2(142.0, 72.0));
        let command = t!("View Downloads");
        // Exercise long CJK, Cyrillic and accented Latin copy without changing
        // the process-global locale. The command still uses the live catalog.
        let localized = [
            ("已暂停游戏更新", "正在校验游戏安装文件完整性并检查暂存内容",
                "无法同步云存档", "已同步", 0.63, 0.27),
            ("Обновление игры приостановлено", "Проверка целостности файлов игры и временных данных",
                "Не удалось синхронизировать сохранения", "Синхронизировано", 0.625, 0.274),
            ("Mise à jour du jeu suspendue", "Vérification de l’intégrité des fichiers et du contenu temporaire",
                "Échec de synchronisation des sauvegardes", "Synchronisé", 0.625, 0.274),
        ];
        for (tab, (paused_phase, verify_phase, failed, synced, paused_progress, verify_progress)) in
            DetailTab::ALL.into_iter().flat_map(|tab| localized.into_iter().map(move |copy| (tab, copy)))
        {
            let mut model = sample_game_model(tab);
            model.app_id = 41;
            model.cloud_status = failed.into();
            model.cloud_requires_attention = true;
            model.primary_cta = PrimaryCtaKind::Downloading {
                progress: paused_progress, label: format!("{command} · {paused_phase} 63%"),
            };
            let mut verifying = model.clone();
            verifying.app_id = 42;
            verifying.cloud_status.clear();
            verifying.cloud_syncing = true;
            verifying.primary_cta = PrimaryCtaKind::Downloading {
                progress: verify_progress, label: format!("{command} · {verify_phase} 27%"),
            };
            let mut recovered = verifying.clone();
            recovered.primary_cta = PrimaryCtaKind::Play;
            recovered.cloud_syncing = false;
            recovered.cloud_requires_attention = false;
            recovered.cloud_status = synced.into();
            let old_id = detail_play_id(model.app_id);
            let syncing = i18n::steam_loc_or("#LaunchApp_Action_SynchronizingCloud", t!("Syncing…"));
            for (model, transfer, expected_fact) in [
                // Keep fixed expected numbers independent of the renderer:
                // exact 62.5% rounds up to 63%, and 27.4% rounds down to 27%.
                (&model, Some((paused_phase, "63%", paused_progress)), Some(failed)),
                (&verifying, Some((verify_phase, "27%", verify_progress)), Some(syncing.as_str())),
                (&recovered, None, None),
            ] {
                // The copy helper keeps the measured suffix; paint checks
                // the phase and number as separate clipped shapes below.
                let transfer_tail = transfer.map(|(phase, number, _)| format!("{phase} {number}"));
                let mut out = ctx.run_ui(
                    egui::RawInput { screen_rect: Some(screen), focused: true, ..Default::default() },
                    |ui| {
                        let style = DetailPaintStyle { native_rail: true,
                            ..DetailPaintStyle::for_frame(ui, 1.5, None) };
                        let id = detail_play_id(model.app_id);
                        let mut focus = super::super::super::focus::Focus::default();
                        focus.current = Some(id);
                        focus.begin(ui, None, false);
                        let prepared = detail_paint_model(ui, model, screen, style, true,
                            focus.current, false, None);
                        assert_eq!(prepared.cta.3, transfer.map(|(_, _, fraction)| fraction));
                        assert_eq!(detail_transfer_copy(model),
                            transfer_tail.as_deref().map(|tail| (command, tail)));
                        let cloud = prepared.facts.iter().find(|fact| fact.cloud);
                        assert_eq!(cloud.map(|fact| fact.value.as_str()), expected_fact);
                        assert!(cloud.is_none_or(|fact| fact.progress.is_none()));
                        let hit = paint_model_cta(ui, &mut focus, id, rect, screen, model, style, &prepared.cta);
                        assert!(hit.focused && !hit.activated);
                        if model.app_id == 42 {
                            assert!(!focus.exists(old_id));
                        }
                    },
                );
                textures.finish(&mut out);
                let mut commands = 0;
                let mut numbers = Vec::new();
                let mut phases = Vec::new();
                for shape in &out.shapes {
                    if let Shape::Text(text) = &shape.shape {
                        let label = text.galley.job.text.as_str();
                        if label == command {
                            assert!(rect.contains_rect(shape.clip_rect));
                            commands += 1;
                        }
                        if let Some(tail) = transfer_tail.as_deref() {
                            assert_ne!(label, tail, "the painted phase must not duplicate the number");
                        }
                        if matches!(label, "63%" | "27%") {
                            assert!(rect.contains_rect(shape.clip_rect));
                            assert!(!text.galley.elided, "the measured suffix must remain readable");
                            numbers.push(label);
                        }
                        if label == paused_phase || label == verify_phase {
                            assert!(rect.contains_rect(shape.clip_rect), "long phase must not spill");
                            phases.push(label);
                        }
                    }
                }
                assert_eq!(commands, if transfer.is_some() { 1 } else { 0 });
                assert_eq!(phases, transfer.map(|(phase, _, _)| phase).into_iter().collect::<Vec<_>>());
                assert_eq!(numbers, transfer.map(|(_, number, _)| number).into_iter().collect::<Vec<_>>());
            }
        }
    }

    #[test]
    fn w120_detail_cloud_status_is_typed_and_never_infers_transfer_direction() {
        let mut model = sample_game_model(DetailTab::Activity);
        model.cloud_status.clear();
        model.cloud_syncing = true;
        for native in [false, true] {
            let facts = detail_metadata_entries(&model, native, None);
            let badge = &facts[0];
            assert!(badge.cloud);
            let expected = if native {
                i18n::steam_loc_or("#LaunchApp_Action_SynchronizingCloud", t!("Syncing…"))
            } else {
                t!("Syncing…").to_owned()
            };
            assert_eq!(badge.value, expected);
            assert!(badge.progress.is_none());
            assert_eq!(facts.iter().filter(|fact| fact.cloud).count(), 1);
        }

        model.cloud_syncing = false;
        assert!(detail_metadata_entries(&model, true, None).iter().all(|fact| !fact.cloud));
        model.cloud_requires_attention = true;
        model.cloud_status = i18n::steam_loc_or("#AppDetails_CloudStatus_Conflict", t!("Cloud conflict"));
        let facts = detail_metadata_entries(&model, true, None);
        assert_eq!(facts[0].value, model.cloud_status);
        assert_eq!(facts[0].label, i18n::steam_loc_or("#AppDetails_SectionTitle_CloudStatus", t!("Steam Cloud")).to_uppercase());
    }

    #[test]
    fn w120_detail_cloud_pulse_starts_at_the_visible_icon_and_resets_when_covered() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        ui::install_fonts(&ctx);
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(300.0, 180.0));
        let stats = Rect::from_min_size(pos2(10.0, 45.0), vec2(180.0, 60.0));
        let value_only = Rect::from_min_max(pos2(10.0, 82.0), stats.max);
        let mut fact = FactPaint::new("Cloud".into(), "Syncing".into(), None);
        fact.cloud = true;
        let visit = Id::unique("w120-cloud-visit");
        let key = Id::unique("w120-detail-cloud-pulse");

        for (time, clip, live, begin) in [
            (5.0, value_only, true, None),
            (7.0, screen, true, Some(7.0)),
            (7.75, screen, true, Some(7.0)),
            (8.0, screen, false, None),
            (8.75, screen, true, Some(8.75)),
        ] {
            let mut out = ctx.run_ui(egui::RawInput {
                screen_rect: Some(screen), time: Some(time), ..Default::default()
            }, |ui| {
                let p = ui.painter().with_clip_rect(clip);
                paint_detail_facts(&p, stats, std::slice::from_ref(&fact),
                    DetailPaintStyle::for_frame(ui, 1.0, Some(false)), live.then_some(visit));
            });
            textures.finish(&mut out);
            assert_eq!(ctx.data(|d| d.get_temp::<DetailCloudPulse>(key)).map(|state| state.began_at), begin);
            if time == 7.75 {
                let midpoint = Color32::from_rgb(0x3d, 0x44, 0x50);
                let shapes: Vec<_> = out.shapes.iter().map(|s| &s.shape).collect();
                assert!(shapes.iter().any(|shape| matches!(shape, Shape::Circle(c) if c.fill == midpoint)));
            }
        }
    }

    #[test]
    fn w120_detail_playbar_transition_reaches_210ms_and_snaps_when_motion_is_off() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let visit = Id::unique("w120-visible-detail");
        for (time, pinned, animate, expected) in [
            (10.0, false, true, 0.0),
            (10.05, true, true, 0.0),
            (10.155, true, true, 0.5),
            (10.2601, true, true, 1.0),
            (10.27, false, false, 0.0),
            (10.28, true, false, 1.0),
        ] {
            let mut amount = -1.0;
            let mut out = ctx.run_ui(egui::RawInput { time: Some(time), ..Default::default() }, |_| {
                amount = sticky_glass_alpha(&ctx, visit, pinned, animate);
            });
            textures.finish(&mut out);
            assert!((amount - expected).abs() < 0.0002, "at {time}: {amount} vs {expected}");
        }
        assert!(ctx.data(|d| d.get_temp::<StickyGlass>(Id::new("mt18-detail-sticky-glass"))).is_none());
    }

    fn sample_game_model(active_tab: DetailTab) -> GameDetailModel {
        GameDetailModel {
            app_id: 1145360,
            name: "Hades".into(),
            full_game: None,
            is_soundtrack: false,
            favorite: false,
            active_tab,
            primary_cta: PrimaryCtaKind::Play,
            exit_problem: None,
            cloud_status: "Up to date".into(),
            cloud_syncing: false,
            cloud_requires_attention: false,
            last_played: "Today".into(),
            last_played_unix: None,
            play_time: "42.5 hours".into(),
            compat_badge: DetailCompatBadge::Verified,
            compat_summary: "Runs great on SteamOS".into(),
            install_launch_preview: None,
            game_info_features: [true;3],
            achievements_unlocked: 24,
            achievements_total: 49,
            achievements: vec![
                DetailAchievementItem {
                    name: "Escaped Tartarus".into(),
                    description: "Clear Tartarus for the first time.".into(),
                    unlocked: true,
                    hidden: false,
                    unlock_time: Some(1_735_603_200),
                    global_percent: Some(42.5),
                    icon: None,
                },
                DetailAchievementItem {
                    name: "Godlike".into(),
                    description: "Defeat the final boss without taking damage.".into(),
                    unlocked: false,
                    hidden: false,
                    unlock_time: None,
                    global_percent: Some(3.2),
                    icon: None,
                },
            ],
            dlc_count: 1,
            collections: vec!["Favorites".into(), "Roguelikes".into()],
            category_badges: Vec::new(),
            friends_playing: vec![DetailFriendPlaying {
                name: "Alex".into(),
                in_game_now: true,
                avatar: None,
            }],
            activities: vec![DetailActivityItem {
                title: "Balance Update 1.38".into(),
                subtitle: "Update · Yesterday".into(),
                open_news_index: Some(0), news_focus: None, event_time: None,
                image: None,
            }],
            has_media_page: true,
            has_workshop_page: true,
            has_community_news_page: true,
            controller_summary: "Full controller support".into(),
            developer_publisher: "Supergiant Games".into(),
            game_info_summary: None,
        }
    }

    fn sample_soundtrack_model(active_tab: DetailTab, downloaded: bool) -> GameDetailModel {
        GameDetailModel {
            app_id: 1234560,
            name: "Hollow Knight Original Soundtrack".into(),
            full_game: None,
            is_soundtrack: true,
            favorite: true,
            active_tab,
            primary_cta: PrimaryCtaKind::SoundtrackBrowse { downloaded },
            exit_problem: None,
            cloud_status: String::new(),
            cloud_syncing: false,
            cloud_requires_attention: false,
            last_played: String::new(),
            last_played_unix: None,
            play_time: String::new(),
            compat_badge: DetailCompatBadge::Unknown,
            compat_summary: String::new(),
            install_launch_preview: None,
            game_info_features: [true,true,false],
            achievements_unlocked: 0,
            achievements_total: 0,
            achievements: Vec::new(),
            dlc_count: 0,
            collections: vec!["Audio".into()],
            category_badges: Vec::new(),
            friends_playing: Vec::new(),
            activities: Vec::new(),
            has_media_page: false,
            has_workshop_page: false,
            has_community_news_page: false,
            controller_summary: String::new(),
            developer_publisher: "Team Cherry".into(),
            game_info_summary: None,
        }
    }

    fn run_detail_frame(
        bp: &mut BigPicture,
        model: &GameDetailModel,
        lb: bool,
        rb: bool,
        start: bool,
        press: bool,
    ) -> (Vec<Shape>, Option<GameDetailAction>) {
        run_detail_frame_surface(bp, model, lb, rb, start, press, false)
    }

    fn run_detail_frame_surface(
        bp: &mut BigPicture, model: &GameDetailModel, lb: bool, rb: bool, start: bool,
        press: bool, steam_launcher: bool,
    ) -> (Vec<Shape>, Option<GameDetailAction>) {
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 720.0));
        let view = Rect::from_min_max(pos2(0.0, 40.0), pos2(1280.0, 680.0));
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        ctx.options_mut(|o| o.max_passes = 1.try_into().unwrap());
        if steam_launcher { ui::install_fonts(&ctx); }
        ctx.data_mut(|d| {
            d.insert_temp(
                Id::unique("aurora_active_skin"),
                crate::bigpicture::steam_skin_switch::ActiveSkin::SteamGameMode,
            );
        });
        paint::set_reduced_motion_ctx(&ctx, true);

        let mut action = None;
        // Scoped tabs use the same preceding-frame admission as the icons,
        // including on the compact (non-launcher) surface.
        let secondary_target = bp.focus.current.filter(|id| DetailTab::ALL.iter().any(|tab| tab.id() == *id) || [
            detail_gear_id(model.app_id), detail_controller_id(model.app_id),
            detail_favorite_id(model.app_id), detail_stop_id(model.app_id),
        ].contains(id));
        let mut run = |press: bool| ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(screen), focused: true,
                events: if press { vec![egui::Event::Key { key: egui::Key::Enter, physical_key: None,
                    pressed: true, repeat: false, modifiers: egui::Modifiers::NONE }] } else { Vec::new() },
                ..Default::default()
            },
            |ui| {
                if steam_launcher { ui.set_clip_rect(view); }
                let fresh = crate::bigpicture::input::keyboard(ui.ctx(), false).contains(&crate::bigpicture::Press::A);
                assert_eq!(fresh, press);
                bp.recording_fresh_a = fresh;
                bp.focus.begin(ui, None, fresh);
                if let Some(id) = secondary_target.filter(|_| fresh && !start) {
                    let frame = ui.ctx().cumulative_frame_nr();
                    let key = private_ui_id(("detail-secondary-gesture", id, ui.ctx().viewport_id()));
                    assert!(ui.ctx().data(|d| d.get_temp::<DetailPrimaryGesture>(key)).is_some_and(|g|
                        g.has_preceding_visible_frame(frame)),
                        "secondary action requires a genuinely observed preceding visible frame");
                }
                let (_, act) = draw_inner(
                    bp,
                    ui,
                    DetailDrawInput {
                        view,
                        top: view.top(),
                        scale: 1.0,
                        lb,
                        rb,
                        start,
                        glyph_family: GlyphFamily::SteamDeck,
                        logo_anchor: None,
                        interface_high_contrast: steam_launcher.then_some(false),
                        steam_launcher, standard_text_scale: false, steam_art: None, store_shots: Vec::new(), social: None, share: None, family: None, primary_scope: None,
                        secondary_scope: Some(Id::new(("detail-action-row-fixture", model.app_id))),
                    },
                    model,
                );
                action = act;
            },
        );
        if press && !start && (secondary_target.is_some() || steam_launcher) {
            // At frame zero a default DetailPrimaryGesture intentionally
            // cannot publish a same-frame witness. Complete two actual
            // neutral draws before the later fresh physical confirmation.
            for _ in 0..2 {
                let mut warmup = run(false);
                textures.finish(&mut warmup);
            }
        }
        let mut out = run(press);
        textures.finish(&mut out);
        (flatten_clipped_shapes(&out.shapes), action)
    }

    #[test]
    fn wave21b_detail_gear_is_the_only_owner_and_keeps_the_underlying_opener() {
        let model = sample_game_model(DetailTab::Activity);
        let mut bp = BigPicture::default();
        let gear = detail_gear_id(model.app_id);
        bp.focus.current = Some(gear);
        bp.open_game_gear_menu(model.app_id, 1.0);
        let (shapes, action) = run_detail_frame(&mut bp, &model, false, false, true, true);
        assert!(action.is_none());
        assert_eq!(bp.focus.current, Some(gear));
        let view = Rect::from_min_max(pos2(0.0, 40.0), pos2(1280.0, 680.0));
        let face = compute_detail_hero_layout(view, view.top(), 40.0, false, false, 1.0).icon_btn_rects[1].unwrap();
        assert!(!shapes.iter().any(|s| matches!(s, Shape::Rect(r)
            if r.rect == face && r.fill == SpPalette::FOCUS_BG)));
        bp.close_game_gear_menu();
        assert_eq!(bp.focus.current, Some(gear));
    }

    #[test]
    fn inline_metadata_paints_narrow_first_and_following_columns_within_clip() {
        let mut model = sample_game_model(DetailTab::Activity);
        // Force the first column to its 180-point cap when the strip is wide
        // enough, so after the 20-point gap the following budget is exact.
        model.cloud_status = "W".repeat(64);
        model.last_played = "Now".into();
        model.play_time.clear();
        model.achievements_total = 0;
        model.compat_badge = DetailCompatBadge::Unknown;

        let screen = Rect::from_min_size(Pos2::ZERO, vec2(720.0, 240.0));
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        ui::install_fonts(&ctx);
        for s in [1.0, 1.5] {
            for (width, first_width, second_width) in [
                (60.0_f32, 60.0_f32, None),
                (63.99, 63.99, None),
                (56.0 + 20.0 + 55.99, 131.99, None),
                (56.0 + 20.0 + 56.0, 56.0, Some(56.0)),
                (200.0 + 55.5, 179.5, Some(56.0)),
                (200.0 + 56.0, 180.0, Some(56.0)),
                (200.0 + 64.0, 180.0, Some(64.0)),
            ] {
                let stats = Rect::from_min_size(pos2(32.0, 48.0), vec2(width * s, 48.0 * s));
                let parent_clip = Rect::from_min_max(
                    pos2(8.0, stats.top() + 2.0 * s),
                    pos2(screen.right() - 8.0, stats.bottom() - 2.0 * s),
                );
                let expected_clip = stats.intersect(parent_clip);
                let mut out = ctx.run_ui(
                    egui::RawInput {
                        screen_rect: Some(screen),
                        ..Default::default()
                    },
                    |ui| {
                        let painter = ui.painter().with_clip_rect(parent_clip);
                        paint_inline_metadata(&painter, stats, &model, DetailPaintStyle::for_frame(ui, s, None), None);
                    },
                );
                textures.finish(&mut out);
                let mut texts = Vec::new();
                for clipped in &out.shapes {
                    let mut shapes = Vec::new();
                    collect_shapes(&clipped.shape, &mut shapes);
                    for shape in shapes {
                        if let Shape::Text(text) = shape {
                            texts.push((clipped.clip_rect, text));
                        }
                    }
                }
                assert_eq!(texts.len(), if second_width.is_some() { 4 } else { 2 }, "{width}px at {s}x");
                assert_eq!(texts[1].1.galley.job.text, model.cloud_status);
                assert!(texts[1].1.galley.elided, "wide value must elide, not overflow");
                if second_width.is_some() {
                    assert_eq!(texts[3].1.galley.job.text, model.last_played);
                }

                for (idx, (clip, text)) in texts.into_iter().enumerate() {
                    let (expected_x, expected_width) = if idx < 2 {
                        (stats.left(), first_width * s)
                    } else {
                        (stats.left() + (first_width + 20.0) * s, second_width.unwrap() * s)
                    };
                    let column = Rect::from_min_max(pos2(expected_x, stats.top()),
                        pos2(expected_x + expected_width, stats.bottom()));
                    assert_eq!(clip, expected_clip.intersect(column), "{width}px at {s}x, text {idx}");
                    assert!((text.pos.x - expected_x).abs() < 0.01, "{width}px at {s}x, text {idx}");
                    // The galley cache rounds the wrap budget to integer points.
                    // The clip and column positions still use the unrounded layout.
                    assert_eq!(
                        text.galley.job.wrap.max_width,
                        expected_width.round(),
                        "{width}px at {s}x, text {idx}: cached wrap width"
                    );
                    let bounds = Rect::from_min_size(text.pos, text.galley.size());
                    // Epaint allows up to half a point of wrapping slack and
                    // then rounds the galley size; the actual clip stays exact.
                    assert!(
                        bounds.is_positive() && clip.expand(1.0).contains_rect(bounds),
                        "{width}px at {s}x, text {idx}: text {bounds:?} outside clip {clip:?}"
                    );
                    assert!(
                        text.visual_bounding_rect().intersect(clip).is_positive(),
                        "{width}px at {s}x, text {idx}: no visible glyphs inside {clip:?}"
                    );
                }
            }
        }
    }

    #[test]
    fn wave35a_loaded_cover_does_not_gain_a_duplicate_title_when_logo_is_missing() {
        assert!(!show_detail_title_fallback(true, "长中文标题"));
        assert!(show_detail_title_fallback(false, "长中文标题"));
        assert!(!show_detail_title_fallback(false, " "));
    }

    #[test]
    fn wave25_detail_long_title_and_playtime_budget_survive_fractional_scale() {
        for s in [0.8, 1.0, 1.25, 1.5, 2.0] {
            let gap = STATS_GAP_PX * s;
            for w in [56.0, 60.0, 130.0, 154.0, 208.0, 360.0, 900.0] {
                let remaining = w * s;
                let cap = inline_metadata_cap(remaining, 3, gap, s);
                assert!(cap > 0.0 && cap <= remaining);
                if remaining >= 112.0*s + gap {
                    assert!(remaining - cap - gap >= 56.0*s - 0.01);
                }
            }
            let ctx = egui::Context::default();
            let mut textures = crate::test_textures::FrameTextures::default();
            let safe = Rect::from_min_size(pos2(8.0, 4.0), vec2(136.0*s, 35.0*s));
            let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
                let r = paint_hero_title(ui.painter(), safe, "Long Game Title 这是游戏名称 ".repeat(6).as_str(), s);
                assert!(r.is_positive() && safe.contains_rect(r));
                assert!((r.bottom() - safe.bottom()).abs() < 0.01);
            });
            textures.finish(&mut out);
        }
    }

    #[test]
    fn multiline_fallback_title_stays_inside_the_hero_safe_area() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let safe = Rect::from_min_size(pos2(18.0, 10.0), vec2(180.0, 180.0));
        let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
            let one = paint_hero_title(ui.painter(), safe, "Game", 1.0);
            let two = paint_hero_title(ui.painter(), safe, "First\nSecond", 1.0);
            assert!(two.height() > one.height());
            for r in [one, two] {
                assert!(safe.contains_rect(r));
                assert!((r.bottom() - safe.bottom()).abs() < 0.001);
                assert!((r.left() - safe.left()).abs() < 0.001);
            }
        });
        textures.finish(&mut out);
    }

    #[test]
    fn w11_publisher_logo_uses_its_declared_anchor_without_moving_fallback_or_actions() {
        use LibraryLogoAnchor::*;
        let nearly = |a: f32,b: f32| (a - b).abs() < 1e-3;
        for (w, h, s) in [(640.0, 360.0, 1.0), (1280.0, 720.0, 1.0), (1920.0, 1080.0, 1.5)] {
            let header = 40.0 * s;
            let vp = Rect::from_min_max(pos2(0.0, header), pos2(w, h - header));
            let layout = compute_detail_hero_layout(vp, header, header, false, false, s);
            assert_eq!(layout.hero_rect.top(), 0.0);
            assert_eq!(layout.hero_rect.bottom(), layout.action_row_rect.top());
            assert_eq!(detail_logo_slot(&layout, None, false), (layout.logo_rect, Align2::LEFT_BOTTOM));
            assert_eq!(detail_logo_slot(&layout, Some(BottomLeft), false), (layout.logo_rect, Align2::LEFT_BOTTOM));
            assert_eq!(detail_logo_slot(&layout, Some(CenterCenter), true), (layout.logo_rect, Align2::LEFT_BOTTOM));
            for (anchor, align) in [
                (CenterTop, Align2::CENTER_TOP), (CenterCenter, Align2::CENTER_CENTER),
                (CenterBottom, Align2::CENTER_BOTTOM),
            ] {
                let (rect, used) = detail_logo_slot(&layout, Some(anchor), false);
                assert_eq!(used, align);
                assert!(layout.logo_band.expand(1e-3).contains_rect(rect));
                assert!(nearly(rect.center().x, layout.hero_rect.center().x));
                assert!(nearly(rect.width(), layout.logo_rect.width()));
                assert!(nearly(rect.height(), layout.logo_rect.height()));
                match anchor {
                    CenterTop => assert!(nearly(rect.top(), layout.logo_band.top())),
                    CenterCenter => assert!(nearly(rect.center().y, layout.logo_band.center().y)),
                    CenterBottom => assert!(nearly(rect.bottom(), layout.logo_band.bottom())),
                    BottomLeft => unreachable!(),
                }
            }
        }
    }

    #[test]
    fn hero_is_406px_behind_header_and_scroll_fades_top_bar() {
        let vp_1280 = Rect::from_min_max(pos2(0.0, 40.0), pos2(1280.0, 680.0));
        let layout_1280 = compute_detail_hero_layout(vp_1280, 40.0, 40.0, false, false, 1.0);
        assert_eq!(layout_1280.hero_rect.top(), 0.0);
        assert!(layout_1280.hero_rect.height() >= 336.0);
        assert!(layout_1280.hero_rect.height() <= SpMetrics::DETAIL_HERO_HEIGHT);
        assert_eq!(layout_1280.top_gradient_rect.top(), layout_1280.hero_rect.top());
        assert!(
            (layout_1280.top_gradient_rect.height() - SpMetrics::DETAIL_TOP_GRADIENT_HEIGHT).abs()
                < 1e-4
        );

        let vp_1920 = Rect::from_min_max(pos2(0.0, 40.0), pos2(1920.0, 1040.0));
        let layout_1920 = compute_detail_hero_layout(vp_1920, 40.0, 40.0, false, false, 1.0);
        assert_eq!(layout_1920.hero_rect.top(), 0.0);
        assert!((layout_1920.hero_rect.height() - SpMetrics::DETAIL_HERO_HEIGHT).abs() < 1e-4);
        assert!(
            (layout_1920.top_gradient_rect.height() - SpMetrics::DETAIL_TOP_GRADIENT_HEIGHT).abs()
                < 1e-4
        );

        // Dynamic scroll-fading Top Bar opacity: 0.0 at top -> DEFAULT_HEADER_BG_OPACITY.
        assert_eq!(detail_header_bg_opacity(0.0, 1.0), 0.0);
        assert_eq!(detail_header_bg_opacity(-24.0, 1.0), 0.0);
        assert!((detail_header_bg_opacity(70.0, 1.0) - DEFAULT_HEADER_BG_OPACITY * 0.5).abs() < 1e-4);
        assert!((detail_header_bg_opacity(140.0, 1.0) - DEFAULT_HEADER_BG_OPACITY).abs() < 1e-5);
        assert!((detail_header_bg_opacity(320.0, 1.0) - DEFAULT_HEADER_BG_OPACITY).abs() < 1e-5);
        assert!(detail_header_bg_opacity(140.0, 1.5) < DEFAULT_HEADER_BG_OPACITY);
        assert!((detail_header_bg_opacity(210.0, 1.5) - DEFAULT_HEADER_BG_OPACITY).abs() < 1e-5);

        // Non-finite guards.
        assert_eq!(detail_header_bg_opacity(f32::NAN, 1.0), 0.0);
        assert_eq!(detail_header_bg_opacity(f32::NEG_INFINITY, 1.0), 0.0);
        assert_eq!(detail_header_bg_opacity(f32::INFINITY, 1.0), DEFAULT_HEADER_BG_OPACITY);

        let nan_layout = compute_detail_hero_layout(
            Rect::from_min_size(pos2(f32::NAN, 0.0), vec2(f32::INFINITY, 720.0)),
            f32::NAN,
            f32::NAN,
            false,
            false,
            f32::NAN,
        );
        assert!(primitives::rect_is_finite(nan_layout.hero_rect));
        assert!(primitives::rect_is_finite(nan_layout.top_gradient_rect));
        assert!(primitives::rect_is_finite(nan_layout.play_btn_rect));
    }

    #[test]
    fn w17_detail_landscape_hero_matches_reference_and_keeps_native_two_squares() {
        let clip = Rect::from_min_max(pos2(0.0, 72.0), pos2(1920.0, 1008.0));
        let layout = compute_detail_hero_layout(clip, 72.0, 72.0, false, false, 1.8);
        assert_eq!(layout.hero_rect.top(), 0.0);
        assert!((layout.hero_rect.bottom() - 536.0).abs() < 1e-3);
        assert!((layout.play_btn_rect.top() - 564.8).abs() < 1e-3);
        assert_eq!(layout.icon_btn_rects.iter().flatten().count(), 2);
        assert!(layout.stats_rect.right() < layout.icon_btn_rects[0].unwrap().left());
        assert!(layout.stop_btn_rect.is_none());
        let small = Rect::from_min_max(pos2(0.0, 45.0), pos2(640.0, 315.0));
        let compact = compute_detail_hero_layout(small, 45.0, 45.0, true, true, 1.8);
        assert!(compact.hero_rect.height() <= 180.0);
        assert!(compact.stop_btn_rect.is_none());
        assert_eq!(compact.icon_btn_rects.iter().flatten().count(), 2);
    }

    #[test]
    fn w17_detail_hero_ui_extends_only_to_the_reserved_header() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0));
        let view = Rect::from_min_max(pos2(20.0, 72.0), pos2(1900.0, 1008.0));
        let layout = compute_detail_hero_layout(view, 72.0, 72.0, false, false, 1.8);
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            let mut body = super::super::super::menu::clipped_child(ui, view, view);
            let hero = detail_hero_ui(&mut body, view, layout.hero_rect, 72.0);
            assert_eq!(body.clip_rect(), view);
            assert_eq!(hero.clip_rect().top(), 0.0);
            assert_eq!(hero.clip_rect().left(), view.left());
            assert!(hero.clip_rect().bottom() < view.bottom());
            hero.painter().rect_filled(layout.hero_rect, 0.0, Color32::GREEN);
        });
        textures.finish(&mut out);
        assert!(out.shapes.iter().any(|s| matches!(&s.shape, egui::Shape::Rect(r)
            if r.fill == Color32::GREEN && s.clip_rect.top() == 0.0 && s.clip_rect.left() == 20.0)));
    }

    #[test]
    fn w50_detail_copy_blocked_face_long_text_once_no_focus_and_safe_layout() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        ctx.options_mut(|o| o.max_passes = 1.try_into().unwrap());
        ui::install_fonts(&ctx);
        for scale in [1.0, 1.42, 1.8] {
            for reason in ["Copy availability unknown".to_string(),
                "The selected family copy has not been verified for this connection. ".repeat(8)] {
                let screen = Rect::from_min_size(Pos2::ZERO, vec2(1000.0*scale, 650.0*scale));
                let face = Rect::from_min_size(pos2(30.0*scale, 20.0*scale), vec2(218.0*scale, 48.0*scale));
                let row_start = pos2(face.left(), face.bottom() + 8.0*scale);
                let mut reason_in_face = false;
                let mut row = Rect::NOTHING;
                let mut out = ctx.run_ui(egui::RawInput {
                    screen_rect: Some(screen), focused: true, ..Default::default()
                }, |ui| {
                    let (text, inside) = blocked_family_face(ui.painter(), face, &reason, scale);
                    reason_in_face = inside;
                    if let Some(text) = &text {
                        assert!(!text.galley.elided);
                        assert!(text.galley.size().x <= face.width() - 16.0*scale + 0.02);
                        assert!(text.galley.size().y <= face.height() - 8.0*scale + 0.02);
                    }
                    if reason.len() > 200 { assert!(!inside); }
                    paint_blocked_family_face(ui.painter(), face, screen, text,
                        DetailPaintStyle::for_frame(ui, scale, Some(false)));
                    let source = family_status_text(ui.painter(), "Steam Family", w::font(16.0*scale),
                        Color32::from_rgb(137,149,154), 600.0*scale);
                    let note_reason = (!inside).then(|| family_status_text(ui.painter(), &reason,
                        w::font(16.0*scale), SpPalette::HIGH_EMPHASIS, 600.0*scale));
                    let note = BlockedFamilyNote { source, reason: note_reason };
                    row = Rect::from_min_size(row_start, vec2(600.0*scale, note.height(scale).max(48.0*scale)));
                    assert!(screen.contains_rect(row));
                    note.paint(ui.painter(), row, scale, false);
                    assert!(ui.ctx().read_response(detail_play_id(42)).is_none());
                });
                textures.finish(&mut out);
                let mut observed = 0;
                for item in &out.shapes {
                    if let egui::Shape::Text(text) = &item.shape
                        && text.galley.text() == reason.as_str() {
                        observed += 1;
                        assert!(!text.galley.elided);
                        let box_rect = text.galley.rect.translate(text.pos.to_vec2());
                        let intended = if reason_in_face { face } else { row };
                        assert!(intended.expand(0.1).contains_rect(box_rect));
                        assert!(intended.expand(0.1).contains_rect(item.clip_rect));
                    }
                }
                assert_eq!(observed, 1, "the complete reason is painted exactly once");
            }
        }
    }

    #[test]
    fn w50_detail_copy_review_binding_revokes_old_press_and_back_keeps_opener() {
        use client::{Event, Link};
        use model::{Family, FamilyMember, FamilyRole, FamilyStatus, SharedApp};
        let review = FamilyDetail { source: "Steam Family".into(), occupancy: "Copy availability unknown".into(),
            remedy: Some(FamilyRemedy::ReviewCopies), needs_family: true, review_available: true };
        for cta in [
            PrimaryCtaKind::Status { label: "Syncing fixture".into(), icon: icons::REFRESH },
            PrimaryCtaKind::Launching { label: "Preparing fixture".into(), cancelable: true },
            PrimaryCtaKind::Downloading { progress: 0.5, label: "Transfer fixture".into() },
            PrimaryCtaKind::Queued,
            PrimaryCtaKind::Running { can_resume: true },
            PrimaryCtaKind::CurrentGameMenu,
        ] {
            assert_eq!(family_primary_remedy(&cta, Some(&review)), None);
        }
        let app = 42;
        let mut state = client::State::default();
        state.apply(&Event::LoggedIn { steam_id: 7, account: "fixture".into() });
        state.apply(&Event::LaunchEpoch { owner: 7, epoch: 11 });
        state.apply(&Event::Link(Link::Online));
        state.apply(&Event::InventoryAccess { owner: 7, key: std::sync::Arc::new(()) });
        let mut status = FamilyStatus { role: FamilyRole::Adult, family: Some(Family {
            id: 1, shared_available: true, members: [7, 8, 9].map(|steam_id|
                FamilyMember { steam_id, role: FamilyRole::Adult, ..Default::default() }).to_vec(),
            shared: vec![SharedApp { app_id: app, owners: vec![8, 9], ..Default::default() }],
            ..Default::default()
        }), ..Default::default() };
        state.apply(&Event::Family { steam_id: 7, result: Ok(status.clone()) });
        let old = super::super::super::identity::copy_review_witness(&state, app).unwrap();
        let view = Id::new(("synthetic-family-view", app));
        let mut binding = FamilyReviewPaintBinding::default();
        let first = binding.observe(Some(view), Some(old.clone()));
        assert!(first.is_some());
        assert_eq!(first, binding.observe(Some(view), Some(old.clone())));
        let mut gesture = DetailPrimaryGesture::default();
        assert!(!gesture.observe_presented(1, first, false, false, false, false, false, false, false));
        assert!(!gesture.observe_presented(2, first, true, true, true, false, false, false, false));
        status.family.as_mut().unwrap().preferred.push((app, 8));
        state.apply(&Event::Family { steam_id: 7, result: Ok(status) });
        assert!(old.get(&state).is_none());
        let current = super::super::super::identity::copy_review_witness(&state, app).unwrap();
        let second = binding.observe(Some(view), Some(current.clone()));
        assert_ne!(first, second);
        assert!(!gesture.observe_presented(3, second, false, true, false, true, true, true, false));
        assert_eq!(binding.observe(Some(view), None), None);
        assert_ne!(binding.observe(Some(view), Some(current)), second);
        let mut bp = BigPicture::default();
        bp.open(Page::Game(app), 1.0);
        let play = detail_play_id(app);
        bp.focus.current = Some(play);
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let mut output = ctx.run_ui(egui::RawInput { focused: true, ..Default::default() }, |ui| {
            super::super::game_menus::open_family_copy_review(&mut bp, ui, &state, app, 2.0);
            assert_eq!(bp.page(), Page::GameManage(app));
        });
        textures.finish(&mut output);
        bp.back(3.0);
        assert_eq!(bp.page(), Page::Game(app));
        assert_eq!(bp.focus.current, Some(play));
    }

    #[test]
    fn w10_family_cta_routes_recoverable_actions_for_pad_and_pointer() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        ctx.options_mut(|o| o.max_passes = 1.try_into().unwrap());
        ui::install_fonts(&ctx);
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 720.0));
        let view = Rect::from_min_max(pos2(0.0, 40.0), pos2(1280.0, 680.0));
        let mut bp = BigPicture::default();
        let model = sample_game_model(DetailTab::Activity);
        use super::super::super::focus::Dir;
        let play = detail_play_id(model.app_id);
        let gear = detail_gear_id(model.app_id);
        let controller = detail_controller_id(model.app_id);
        bp.focus.current = Some(play);
        let mut frame = |remedy, available, press, events, selected: Option<Id>, dir: Option<Dir>| {
            let mut result = (None, None);
            let mut center = Pos2::ZERO;
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), focused: true, events, ..Default::default() }, |ui| {
                if let Some(id) = selected { bp.focus.current = Some(id); }
                bp.recording_fresh_a = press && dir.is_none();
                bp.focus.begin(ui, dir, press);
                let retired_play_focus = bp.focus.current == Some(play);
                let evidence = FamilyDetail { source: "Family fixture".into(), occupancy: "Synthetic report".into(),
                    remedy, needs_family: true, review_available: available };
                let (_, action, auxiliary, _) = draw_inner_observed(&mut bp, ui, DetailDrawInput {
                    view, top: view.top(), scale: 1.0, lb: false, rb: false, start: false,
                    glyph_family: GlyphFamily::SteamDeck, logo_anchor: None,
                    interface_high_contrast: Some(false), steam_launcher: true, standard_text_scale: true,
                    steam_art: None, store_shots: Vec::new(), social: None, share: None, family: Some(&evidence), primary_scope: None,
                    secondary_scope: Some(Id::new(("w10-family-secondary", model.app_id))),
                }, &model, None, None, None, None, DetailNavView::default(), None);
                result = (action, auxiliary);
                let blocked = remedy == Some(FamilyRemedy::NoAction)
                    || (remedy == Some(FamilyRemedy::ReviewCopies) && !available);
                if blocked {
                    assert!(!bp.focus.exists(play), "unavailable primary cannot register a focus/hit target");
                    assert_ne!(bp.preferred, Some(play));
                    if retired_play_focus {
                        assert_eq!(bp.focus.current, Some(gear));
                        assert!(!bp.focus.take_press(), "retired Play A cannot survive focus recovery");
                    }
                } else {
                    center = ui.ctx().read_response(play).expect("available primary must publish a real hit target").interact_rect.center();
                }
            });
            textures.finish(&mut out);
            (result, center, bp.focus.current)
        };
        let review = Some(FamilyRemedy::ReviewCopies);
        let store = Some(FamilyRemedy::ViewStore);
        let (_, at, _) = frame(review, true, false, vec![], None, None);
        assert_eq!(frame(review, true, true, vec![], None, None).0, (None, Some(DetailAuxiliary::ReviewFamilyCopies)));
        let pointer = |pressed| egui::Event::PointerButton {
            pos: at, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE,
        };
        frame(store, true, false, vec![egui::Event::PointerMoved(at), pointer(true)], None, None);
        assert_eq!(frame(store, true, false, vec![pointer(false)], None, None).0, (Some(GameDetailAction::OpenStorePage), None));
        assert_eq!(frame(None, true, true, vec![], None, None).0, (Some(GameDetailAction::PrimaryCta), None));
        // A lost scope cannot make Play actionable or emit a review intent,
        // including the exact transition frame even though Gear now has focus.
        let lost = frame(review, false, true, vec![], None, None);
        assert_eq!(lost.0, (None, None));
        assert_eq!(lost.2, Some(gear));
        frame(review, false, false, vec![egui::Event::PointerMoved(at), pointer(true)], None, None);
        assert_eq!(frame(review, false, false, vec![pointer(false)], None, None).0, (None, None));
        let no_action = Some(FamilyRemedy::NoAction);
        // Simulate a separately restored stale Play focus for this independent
        // blocked CTA case, rather than pressing the real, recovered Gear.
        assert_eq!(frame(no_action, true, true, vec![], Some(play), None).0, (None, None));
        frame(no_action, true, false, vec![egui::Event::PointerMoved(at), pointer(true)], None, None);
        assert_eq!(frame(no_action, true, false, vec![pointer(false)], None, None).0, (None, None));
        // A deliberate subsequent D-pad move from Controller to Gear, and a
        // new A, must still work despite the primary remaining unavailable.
        let moved = frame(no_action, true, false, vec![], Some(controller), Some(Dir::Right));
        assert_eq!(moved.0, (None, None));
        assert_eq!(moved.2, Some(gear));
        assert_eq!(frame(no_action, true, true, vec![], None, None).0, (Some(GameDetailAction::OpenGearMenu), None));
    }

    // Real reducer publications, not a FamilyDetail constructed to grant a copy.
    fn w16_owned_detail_login(s: &mut client::State, app: AppId, epoch: u64) {
        use client::{Event, Link};
        use model::{Family, FamilyMember, FamilyRole, FamilyStatus, SharedApp};
        s.apply(&Event::LoggedIn { steam_id: 7, account: "w16-synthetic-owner".into() });
        s.apply(&Event::Link(Link::Online));
        s.apply(&Event::LaunchEpoch { owner: 7, epoch });
        s.apply(&Event::InventoryAccess { owner: 7, key: std::sync::Arc::new(()) });
        s.apply(&Event::Family { steam_id: 7, result: Ok(FamilyStatus {
            role: FamilyRole::Adult,
            family: Some(Family {
                id: 1, shared_available: true,
                members: [7, 8].map(|steam_id| FamilyMember {
                    steam_id, role: FamilyRole::Adult, ..Default::default()
                }).to_vec(),
                shared: vec![SharedApp { app_id: app, owners: vec![7], ..Default::default() }],
                ..Default::default()
            }),
            ..Default::default()
        }) });
        s.apply(&Event::Apps(vec![model::OwnedApp { app_id: app, ..Default::default() }]));
    }

    fn w16_detail_catalog(owner: u64, epoch: u64, turn: u64, apps: Option<&[AppId]>) -> client::Event {
        client::Event::CurrentCatalogLicense(client::CurrentCatalogLicense {
            owner, epoch, turn,
            apps: apps.map(|ids| std::sync::Arc::new(ids.iter().copied().collect())),
        })
    }


    #[test]
    fn w53_family_preference_recovery_requires_exact_current_borrowed_and_known_occupancy() {
        use client::Event;
        use model::{FamilyMember, FamilyPlayingMember, FamilyRole, FamilyRunningApp, PreferredLendersStatus};
        use super::super::game_menus::FamilyPreferenceRecovery;
        let app = 10;
        let mut state = client::State::default();
        w16_owned_detail_login(&mut state, app, 41);
        let mut failed = state.family.as_ref().unwrap().as_ref().unwrap().clone();
        let group = failed.family.as_mut().unwrap();
        group.members.push(FamilyMember { steam_id: 9, role: FamilyRole::Adult, ..Default::default() });
        group.shared[0].owners = vec![8, 9];
        group.preferred_status = PreferredLendersStatus::Unverified;
        let publish = |state: &mut client::State, family: &model::FamilyStatus| {
            state.apply(&Event::Family { steam_id: 7, result: Ok(family.clone()) });
        };
        let report = |state: &mut client::State, players: Vec<FamilyPlayingMember>| {
            state.apply(&Event::FamilyRunningApps { steam_id: 7, family_id: 1,
                apps: vec![FamilyRunningApp { app_id: app, playing_members: players }] });
        };
        publish(&mut state, &failed);
        assert!(FamilyPreferenceRecovery::current(&state, app).is_none(), "omitted running row is still ordinary Retry");
        assert!(client::family::FamilyRecheckOffer::current_availability(&state, app).is_some());
        report(&mut state, vec![FamilyPlayingMember { member: 8, owner: 0 }]);
        assert!(FamilyPreferenceRecovery::current(&state, app).is_none(), "anonymous occupation is still unknown");
        report(&mut state, vec![]);
        let first = FamilyPreferenceRecovery::current(&state, app).expect("failed preference, exact free pool");
        assert!(FamilyPreferenceRecovery::current(&state, app + 1).is_none());
        assert!(super::super::super::identity::copy_review_witness(&state, app).is_none(),
            "read-only recovery is not writable copy review authority");
        assert!(FamilyPreferenceRecovery::current(&state, app).as_ref() == Some(&first));
        report(&mut state, vec![FamilyPlayingMember { member: 8, owner: 8 }]);
        assert!(FamilyPreferenceRecovery::current(&state, app).as_ref() != Some(&first),
            "replacement occupancy cannot resurrect an old contact");
        report(&mut state, vec![FamilyPlayingMember { member: 8, owner: 8 },
            FamilyPlayingMember { member: 9, owner: 9 }]);
        assert!(FamilyPreferenceRecovery::current(&state, app).is_none(), "real busy remedy retained");
        report(&mut state, vec![]);
        let again = FamilyPreferenceRecovery::current(&state, app).unwrap();
        assert!(again != first, "empty report ABA is a new witness");

        let mut malformed = failed.clone();
        malformed.family.as_mut().unwrap().preferred.push((app, 77));
        publish(&mut state, &malformed);
        report(&mut state, vec![]);
        assert!(FamilyPreferenceRecovery::current(&state, app).is_none(), "contradictory raw selection");
        let mut incomplete = failed.clone();
        incomplete.family.as_mut().unwrap().shared_available = false;
        publish(&mut state, &incomplete);
        assert!(FamilyPreferenceRecovery::current(&state, app).is_none(), "incomplete catalogue");
        let mut personal = failed.clone();
        personal.family.as_mut().unwrap().shared[0].owners = vec![7, 8];
        publish(&mut state, &personal);
        report(&mut state, vec![]);
        assert!(FamilyPreferenceRecovery::current(&state, app).is_none(), "personal copy is not recovery");
        publish(&mut state, &failed);
        report(&mut state, vec![]);
        assert!(FamilyPreferenceRecovery::current(&state, app).is_some());
        state.apply(&Event::Link(client::Link::Offline));
        assert!(FamilyPreferenceRecovery::current(&state, app).is_none());
        state.apply(&Event::LoggedIn { steam_id: 77, account: "other-fixture".into() });
        assert!(FamilyPreferenceRecovery::current(&state, app).is_none());
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    #[test]
    fn w53_family_detail_retry_routes_unverified_preference_to_real_refresh() {
        use super::super::super::{Frame, PictureSurface, steam_skin_switch::ActiveSkin};
        use client::{Command, Event};
        use model::{FamilyMember, FamilyPlayingMember, FamilyRole, FamilyRunningApp, PreferredLendersStatus};
        const CHILD: &str = "AURORA_W53_M33M_FAMILY_PREF_CHILD";
        const DONE: &str = "W53_M33M_FAMILY_PREF_OK";
        if std::env::var_os(CHILD).is_none() {
            let home = tempfile::tempdir().unwrap();
            let module = module_path!().split_once("::").unwrap().1;
            let test = format!("{module}::w53_family_detail_retry_routes_unverified_preference_to_real_refresh");
            let mut child = std::process::Command::new(std::env::current_exe().unwrap());
            child.args(["--exact", &test, "--nocapture", "--skip", "--demo",
                "--skip", "--no-local", "--skip", "--no-auto-login"])
                .env(CHILD, "1").env("AURORA_WAYLAND_PROBE", "1").env("RUST_MIN_STACK", "8388608");
            for key in ["HOME", "USERPROFILE", "APPDATA", "LOCALAPPDATA", "XDG_CONFIG_HOME",
                "XDG_DATA_HOME", "XDG_CACHE_HOME", "XDG_STATE_HOME", "STEAM_ROOT"] {
                child.env(key, home.path());
            }
            let out = child.output().unwrap();
            assert!(out.status.success() && String::from_utf8_lossy(&out.stdout).contains(DONE), "{out:?}");
            return;
        }
        let _profile = client::store::begin_demo_preview(std::env::args_os()).unwrap().unwrap();
        store::disable_for_preview().unwrap();
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        ctx.options_mut(|o| o.max_passes = 1.try_into().unwrap());
        ui::install_fonts(&ctx);
        paint::set_reduced_motion_ctx(&ctx, true);
        let mut app = crate::app::SteamApp::new(&eframe::CreationContext::_new_kittest(ctx.clone()), None);
        assert!(app.demo && app.local.games.is_empty());
        app.demo = false;
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<Command>();
        app.client = client::Client::from_sender(tx);
        const APP: AppId = 4_000_083;
        const OWNER: u64 = 7;
        let play = detail_play_id(APP);
        let family_row = Id::unique(("family-source", (OWNER, APP)));
        let refresh = Id::unique(("family-refresh", (OWNER, APP)));
        let mut model = sample_game_model(DetailTab::Activity);
        model.app_id = APP;
        model.name = "M33M synthetic borrowed fixture".into();
        model.achievements.clear();
        model.activities.clear();
        model.friends_playing.clear();
        let root = app.local.steam_root.clone();
        let copy = model::InstalledGame {
            app_id: APP, name: model.name.clone(), library: root.clone(),
            install_dir: root.join("steamapps").join("common").join("m33m-family-fixture"),
            state: model::InstallState::Installed, size_on_disk: 1, last_updated: None,
            last_update_bytes: None, last_played: None, playtime_minutes: None,
        };
        app.local.games = vec![copy.clone()];
        app.local.installations = vec![copy];
        let _skin_guard = super::super::super::SteamSkinFrameGuard::enter(true);

        fn collect_text(shape: &egui::Shape, out: &mut Vec<String>) {
            match shape {
                egui::Shape::Text(text) => out.push(text.galley.job.text.clone()),
                egui::Shape::Vec(children) => for child in children { collect_text(child, out); },
                _ => {}
            }
        }
        let mut epoch = 40;
        for lang in [i18n::Lang::SimplifiedChinese, i18n::Lang::English] {
            crate::builtin::with_language(lang, || {
                for scale in [1.0_f32, 1.5_f32] {
                    epoch += 1;
                    app.state = client::State::default();
                    w16_owned_detail_login(&mut app.state, APP, epoch);
                    let mut bp = BigPicture::default();
                    bp.active = true;
                    bp.surface = PictureSurface::Launcher;
                    bp.skin.set_skin(ActiveSkin::SteamGameMode);
                    bp.sync_skin_with_ctx(&ctx);
                    // A tall synthetic viewport keeps both the native action
                    // row and the real Properties Family section in clip.
                    let screen = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1600.0));
                    let view = screen.shrink2(vec2(0.0, 40.0));
                    bp.open(Page::Game(APP), 1.0 + ctx.cumulative_frame_nr() as f64);
                    bp.focus.current = Some(play);
                    let mut failed = app.state.family.as_ref().unwrap().as_ref().unwrap().clone();
                    let group = failed.family.as_mut().unwrap();
                    group.members.push(FamilyMember { steam_id: 9, role: FamilyRole::Adult, ..Default::default() });
                    group.shared[0].owners = vec![8, 9];
                    group.preferred_status = PreferredLendersStatus::Unverified;
                    let deliver = |app: &mut SteamApp, bp: &mut BigPicture, family: &model::FamilyStatus| {
                        let event = Event::Family { steam_id: OWNER, result: Ok(family.clone()) };
                        app.state.apply(&event);
                        bp.manage.family_event(&event, OWNER);
                    };
                    let running = |app: &mut SteamApp, players: Vec<FamilyPlayingMember>| {
                        app.state.apply(&Event::FamilyRunningApps { steam_id: OWNER, family_id: 1,
                            apps: vec![FamilyRunningApp { app_id: APP, playing_members: players }] });
                    };
                    deliver(&mut app, &mut bp, &failed);

                    // mode 0 = real detail draw, 1 = real Properties entry, 2 =
                    // the same Properties Family section at a revealed scroll
                    // position. No fake reducer, RPC, or fabricated hit.
                    let mut frame = |app: &mut SteamApp, bp: &mut BigPicture, mode: u8,
                        press: bool, events: Vec<egui::Event>, selected: Option<Id>| {
                        let now = 2.0 + ctx.cumulative_frame_nr() as f64;
                        let mut action = None;
                        let mut actions = Vec::new();
                        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen),
                            focused: true, time: Some(now), events, ..Default::default() }, |ui| {
                            ui.set_clip_rect(view);
                            if let Some(id) = selected { bp.focus.current = Some(id); }
                            bp.recording_fresh_a = press;
                            bp.focus.begin(ui, None, press);
                            let mut f = Frame { app, actions: &mut actions, t: ui::Theme::default(),
                                s: scale, view, pad: 24.0, now,
                                x: false, y: false, lb: false, rb: false, lt: false, rt: false,
                                start: false, stick_scroll: 0.0 };
                            match mode {
                                0 => { action = draw(bp, ui, &mut f, view.top(), &model).1; }
                                1 => {
                                    if let Page::GameManage(id) = bp.page() {
                                        super::super::game_menus::draw_properties(bp, ui, &mut f, view.top(), id);
                                    }
                                }
                                _ => {
                                    let mut y = view.top();
                                    super::super::super::manage::family_copy_show(bp, ui, &mut f,
                                        (OWNER, APP), &mut y, view.left()+24.0, view.width()-48.0);
                                }
                            }
                            let pref = bp.preferred.unwrap_or(if mode == 0 { play } else { refresh });
                            bp.focus.end(&[pref], pref);
                        });
                        textures.finish(&mut out);
                        assert!(actions.is_empty(), "isolated read-only fixture emitted host action");
                        let mut text = Vec::new();
                        for clipped in &out.shapes { collect_text(&clipped.shape, &mut text); }
                        let cmds: Vec<_> = std::iter::from_fn(|| rx.try_recv().ok()).collect();
                        assert!(cmds.iter().all(|c| !matches!(c, Command::Launch { .. }
                            | Command::LaunchSelected { .. } | Command::LaunchWithoutCloud { .. }
                            | Command::Install(_) | Command::SetPreferredLender { .. })),
                            "recovery must not launch/install/select any copy: {cmds:?}");
                        let reads = cmds.iter().filter(|c| matches!(c, Command::LoadFamily { .. })).count();
                        let rechecks = cmds.iter().filter(|c| matches!(c, Command::RecheckFamilyCopies(_))).count();
                        let rect = ctx.read_response(play).map(|response| response.interact_rect);
                        (action, text, reads, rechecks, rect)
                    };
                    let initial = frame(&mut app, &mut bp, 0, false, vec![], Some(play));
                    assert_eq!((initial.0, initial.2, initial.3), (None, 0, 0));
                    assert!(initial.1.iter().any(|t| t == t!("Retry")), "missing occupancy remains Retry");
                    running(&mut app, vec![]);
                    let painted = frame(&mut app, &mut bp, 0, false, vec![], Some(play));
                    assert!(painted.1.iter().any(|t| t == t!("Properties")), "known preference failure opens Properties");
                    assert!(painted.1.iter().all(|t| t != t!("Retry")));
                    assert_eq!(bp.focus.current, Some(play));
                    let at = painted.4.expect("painted real primary contact").center();
                    let edge = |pressed| vec![egui::Event::PointerMoved(at),
                        egui::Event::PointerButton { pos: at, pressed, button: egui::PointerButton::Primary,
                            modifiers: egui::Modifiers::NONE }];
                    let down = frame(&mut app, &mut bp, 0, false, edge(true), Some(play));
                    assert_eq!((down.0, down.2, down.3), (None, 0, 0));
                    // Retire the old contact: a truly unknown occupancy comes
                    // back at the identical CTA rectangle, but it isn't the
                    // old preference operation.
                    running(&mut app, vec![FamilyPlayingMember { member: 8, owner: 0 }]);
                    let released = frame(&mut app, &mut bp, 0, false, edge(false), Some(play));
                    assert_eq!((released.0, released.2, released.3), (None, 0, 0));
                    assert_eq!(bp.page(), Page::Game(APP));
                    assert!(released.1.iter().any(|t| t == t!("Retry")));
                    running(&mut app, vec![]);
                    frame(&mut app, &mut bp, 0, false, vec![], Some(play));
                    let open = frame(&mut app, &mut bp, 0, true, vec![], Some(play));
                    assert_eq!((open.0, open.2, open.3), (None, 0, 0));
                    assert_eq!(bp.page(), Page::GameManage(APP));
                    let arrived = frame(&mut app, &mut bp, 1, true, vec![], None);
                    assert_eq!((arrived.2, arrived.3), (0, 0), "opening/held A cannot refresh");
                    assert_eq!(bp.family_copy_panel_key(), Some((OWNER, APP)));
                    assert!(!super::super::super::manage::family_block_sheet_open(&bp));
                    assert!(bp.focus.exists(family_row));
                    assert_eq!(bp.family_copy_panel_key(), Some((OWNER, APP)));
                    let fresh = frame(&mut app, &mut bp, 2, false, vec![], Some(refresh));
                    assert!(fresh.1.iter().any(|t| t == t!("Refresh family copies")));
                    assert_eq!(bp.focus.current, Some(refresh));
                    assert_eq!((fresh.2, fresh.3), (0, 0));
                    let explicit = frame(&mut app, &mut bp, 2, true, vec![], Some(refresh));
                    assert_eq!((explicit.2, explicit.3), (1, 0), "only real Refresh rereads preferences");
                    let held = frame(&mut app, &mut bp, 2, true, vec![], Some(refresh));
                    assert_eq!((held.2, held.3), (0, 0), "pending Refresh not repeated");

                    let mut verified = failed.clone();
                    let group = verified.family.as_mut().unwrap();
                    group.preferred_status = PreferredLendersStatus::Verified;
                    // Verified empty is not failure/unknown.
                    deliver(&mut app, &mut bp, &verified);
                    running(&mut app, vec![]);
                    assert_eq!(client::family::verified_family(&app.state).unwrap().1.preferred_copy_state(APP),
                        model::PreferredCopyState::Absent);
                    // Let the real Properties host retire the now-replaced
                    // FamilyPanelScope; never call the subsection with an
                    // old scope after the catalogue changed.
                    let neutral = frame(&mut app, &mut bp, 1, false, vec![], Some(refresh));
                    assert_eq!((neutral.2, neutral.3), (0, 0));
                    // A later exact owner read is also no longer recovery.
                    verified.family.as_mut().unwrap().preferred = vec![(APP, 8)];
                    deliver(&mut app, &mut bp, &verified);
                    running(&mut app, vec![]);
                    assert_eq!(client::family::verified_family(&app.state).unwrap().1.preferred_copy_state(APP),
                        model::PreferredCopyState::Owner(8));
                    assert!(super::super::game_menus::FamilyPreferenceRecovery::current(&app.state, APP).is_none());
                    bp.back(3.0 + ctx.cumulative_frame_nr() as f64);
                    assert_eq!(bp.page(), Page::Game(APP));
                    let restored = frame(&mut app, &mut bp, 0, false, vec![], Some(play));
                    assert_eq!((restored.0, restored.2, restored.3), (None, 0, 0));
                    assert!(restored.1.iter().all(|t| t != t!("Properties") && t != t!("Retry")));

                    // A held contact from the failed preference cannot be
                    // applied to the newly verified Play face.
                    deliver(&mut app, &mut bp, &failed);
                    running(&mut app, vec![]);
                    let pre_contact = frame(&mut app, &mut bp, 0, false, vec![], Some(play));
                    let at = pre_contact.4.expect("recovery contact").center();
                    let edge = |pressed| vec![egui::Event::PointerMoved(at),
                        egui::Event::PointerButton { pos: at, pressed, button: egui::PointerButton::Primary,
                            modifiers: egui::Modifiers::NONE }];
                    frame(&mut app, &mut bp, 0, false, edge(true), Some(play));
                    deliver(&mut app, &mut bp, &verified);
                    running(&mut app, vec![]);
                    let stale = frame(&mut app, &mut bp, 0, false, edge(false), Some(play));
                    assert_eq!((stale.0, stale.2, stale.3), (None, 0, 0));
                    assert_eq!(bp.page(), Page::Game(APP));

                    // Departure before the handoff can never auto-expand
                    // another AppID's Properties page.
                    deliver(&mut app, &mut bp, &failed);
                    running(&mut app, vec![]);
                    frame(&mut app, &mut bp, 0, false, vec![], Some(play));
                    frame(&mut app, &mut bp, 0, true, vec![], Some(play));
                    assert_eq!(bp.page(), Page::GameManage(APP));
                    bp.open(Page::GameManage(APP + 1), 4.0 + ctx.cumulative_frame_nr() as f64);
                    let other = frame(&mut app, &mut bp, 1, false, vec![], None);
                    assert_eq!((other.2, other.3), (0, 0));
                    assert!(bp.family_copy_panel_key().is_none());

                    // A fresh original visit can open again, but disconnect or
                    // identity replacement before destination paint revokes it.
                    bp.open(Page::Game(APP), 5.0 + ctx.cumulative_frame_nr() as f64);
                    frame(&mut app, &mut bp, 0, false, vec![], Some(play));
                    frame(&mut app, &mut bp, 0, true, vec![], Some(play));
                    assert_eq!(bp.page(), Page::GameManage(APP));
                    app.state.apply(&Event::Link(client::Link::Offline));
                    let disconnected = frame(&mut app, &mut bp, 1, true, vec![], None);
                    assert_eq!((disconnected.2, disconnected.3), (0, 0));
                    assert!(bp.family_copy_panel_key().is_none());
                    assert!(disconnected.1.iter().all(|t| t != t!("Refresh family copies")));
                }
            });
        }
        println!("{DONE}");
    }

    #[test]
    fn w52_family_availability_detail_retry_uses_real_unknown_gate_without_primary_launch() {
        let app=10;
        let mut state=client::State::default();
        w16_owned_detail_login(&mut state,app,41);
        // A personal game without current catalogue licence is still blocked.
        let detail=super::super::super::identity::family_detail(&state,app,&mut FamilyRecheck::default()).unwrap();
        assert_eq!(detail.remedy,Some(FamilyRemedy::NoAction));
        let offer=client::family::FamilyRecheckOffer::current_availability(&state,app).unwrap();
        let now=Instant::now();
        let visit=Id::new("synthetic-family-detail-visit");
        let mut attempt=FamilyAvailabilityAttempt::default();
        let paint=attempt.observe(Some((visit,offer.clone())),1,now).unwrap();
        assert!(!attempt.may_issue(1,paint,visit,&offer),"not actually painted");
        attempt.mark_painted(1,paint);
        assert!(attempt.may_issue(1,paint,visit,&offer));
        assert_eq!(detail_family_remedy(&PrimaryCtaKind::Play,Some(&detail),Some(paint)),
            Some(FamilyRemedy::RetryAvailability));
        assert_eq!(detail_family_remedy(&PrimaryCtaKind::Install,Some(&detail),Some(paint)),
            Some(FamilyRemedy::RetryAvailability));
        assert_eq!(detail_family_remedy(&PrimaryCtaKind::Update,Some(&detail),Some(paint)),
            Some(FamilyRemedy::RetryAvailability));
        assert_eq!(detail_family_remedy(&PrimaryCtaKind::Running { can_resume: false },Some(&detail),Some(paint)),
            None);
        assert_eq!(detail_family_remedy(&PrimaryCtaKind::Play,Some(&detail),None),
            Some(FamilyRemedy::NoAction));

        // The real detail renderer emits only the read retry intent. Its
        // fixture must never dispatch the actual client or primary action.
        let ctx=egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        ctx.options_mut(|o|o.max_passes=1.try_into().unwrap());
        ui::install_fonts(&ctx);
        let screen=Rect::from_min_size(Pos2::ZERO,vec2(1280.0,720.0));
        let view=Rect::from_min_max(pos2(0.0,40.0),pos2(1280.0,680.0));
        let mut bp=BigPicture::default();
        let mut model=sample_game_model(DetailTab::Activity);
        model.app_id=app;model.primary_cta=PrimaryCtaKind::Play;
        bp.focus.current=Some(detail_play_id(app));
        let mut frame=|retry:Option<FamilyAvailabilityPaint>,press:bool| {
            let mut result=(None,None);
            let mut out=ctx.run_ui(egui::RawInput{screen_rect:Some(screen),focused:true,..Default::default()},|ui|{
                bp.recording_fresh_a=press;
                bp.focus.begin(ui,None,press);
                let (_,action,auxiliary,_)=draw_inner_observed(&mut bp,ui,DetailDrawInput{
                    view,top:view.top(),scale:1.0,lb:false,rb:false,start:false,
                    glyph_family:GlyphFamily::SteamDeck,logo_anchor:None,
                    interface_high_contrast:Some(false),steam_launcher:true,standard_text_scale:true,
                    steam_art:None,store_shots:Vec::new(),social:None,share:None,family:Some(&detail),
                    primary_scope:None,secondary_scope:Some(visit),
                },&model,None,None,None,None,DetailNavView{
                    family_availability_retry:retry,..Default::default()
                },None);
                result=(action,auxiliary);
            });
            textures.finish(&mut out);
            result
        };
        assert_eq!(frame(Some(paint),false),(None,None));
        assert_eq!(frame(Some(paint),true),(None,Some(DetailAuxiliary::RetryFamilyAvailability)));
        let waiting=FamilyAvailabilityPaint{phase:FamilyAvailabilityPhase::Waiting,..paint};
        assert_eq!(frame(Some(waiting),true),(None,None));
        assert_eq!(frame(None,true),(None,None),"revocation eats the old A, not a launch or Gear activation");

        // Simulate the exact no-queue failure then a fresh intent, never an
        // optimistic grant. New visit/reconnect invalidates the old offer.
        attempt.start(None,now);
        let same_frame_failure=attempt.paint().unwrap();
        assert!(!attempt.may_issue(1,same_frame_failure,visit,&offer),"the old painted slot cannot authorize a new failed retry in that frame");
        let failed=attempt.observe(Some((visit,offer.clone())),2,now).unwrap();
        assert_eq!(failed.phase,FamilyAvailabilityPhase::Failed);
        assert!(!attempt.may_issue(2,paint,visit,&offer));
        assert!(!attempt.may_issue(2,failed,visit,&offer),"binding change retired prior paint even at the same frame");
        attempt.mark_painted(2,failed);
        assert!(attempt.may_issue(2,failed,visit,&offer));
        let new_visit=Id::new("new-detail-visit");
        let next=attempt.observe(Some((new_visit,offer.clone())),3,now).unwrap();
        assert_ne!(next.binding,failed.binding);
        assert!(!attempt.may_issue(3,failed,visit,&offer));
        assert!(attempt.observe(None,4,now).is_none());
        state.apply(&client::Event::Link(client::Link::Offline));
        assert!(client::family::FamilyRecheckOffer::current_availability(&state,app).is_none());
    }

    #[test]
    fn w53_m29p_detail_multicopy_and_install_update_availability_recheck() {
        use client::Event;
        use model::{FamilyMember, FamilyPlayingMember, FamilyRole, FamilyRunningApp};
        let app = 10;
        let mut state = client::State::default();
        w16_owned_detail_login(&mut state, app, 41);

        // 1. Multi-copy borrowed game (owners.len() >= 2).
        let mut catalogue = state.family.as_ref().unwrap().as_ref().unwrap().clone();
        let group = catalogue.family.as_mut().unwrap();
        group.members.push(FamilyMember { steam_id: 9, role: FamilyRole::Adult, ..Default::default() });
        group.shared[0].owners = vec![8, 9];
        state.apply(&Event::Family { steam_id: 7, result: Ok(catalogue.clone()) });
        assert!(client::family::inspect(&state, app).is_borrowed());

        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        ctx.options_mut(|o| o.max_passes = 1.try_into().unwrap());
        ui::install_fonts(&ctx);
        paint::set_reduced_motion_ctx(&ctx, true);
        let mut bp = BigPicture::default();
        let mut model = sample_game_model(DetailTab::Activity);
        model.app_id = app;
        model.primary_cta = PrimaryCtaKind::Play;
        let play = detail_play_id(app);
        let recheck = detail_family_recheck_id(app);
        let visit = Id::new(("w53-m29p-multicopy-visit", app));

        let draw_frame = std::cell::Cell::new(0_u64);
        let mut run_frame = |state: &client::State,
                             model: &GameDetailModel,
                             screen: Rect,
                             view: Rect,
                             top: f32,
                             scale: f32,
                             events: Vec<egui::Event>,
                             press: bool,
                             selected: Option<Id>| {
            let mut result = (
                None,
                None,
                None,
                None,
                None,
                None,
                None,
                false,
                false,
                None,
                None,
                None,
            );
            let mut out = ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(screen),
                    focused: true,
                    events,
                    ..Default::default()
                },
                |ui| {
                    draw_frame.set(ui.ctx().cumulative_frame_nr());
                    ui.set_clip_rect(view);
                    if let Some(id) = selected {
                        bp.focus.current = Some(id);
                    }
                    bp.recording_fresh_a = press;
                    bp.focus.begin(ui, None, press);
                    let (family, deadline) = current_family_detail(ui, state, app);
                    let scope = super::super::super::screens::synthetic_family_detail_scope(state, app);
                    let secondary = Some(scope.key.with(visit));
                    let witness = family
                        .as_ref()
                        .filter(|detail| {
                            detail.remedy == Some(FamilyRemedy::ReviewCopies) && detail.review_available
                        })
                        .and_then(|_| super::super::super::identity::copy_review_witness(state, app));
                    let review = observe_family_review_binding(ui, secondary, witness);
                    let remedy_kind = family_primary_remedy(&model.primary_cta, family.as_ref());
                    let offer = matches!(
                        remedy_kind,
                        Some(FamilyRemedy::NoAction | FamilyRemedy::ReviewCopies)
                    )
                    .then(|| client::family::FamilyRecheckOffer::current_availability(state, app))
                    .flatten();
                    let retry = observe_family_availability(ui, Some(visit), offer);
                    let remedy = detail_family_remedy(&model.primary_cta, family.as_ref(), retry);
                    let (_, action, auxiliary, _) = draw_inner_observed(
                        &mut bp,
                        ui,
                        DetailDrawInput {
                            view,
                            top,
                            scale,
                            lb: false,
                            rb: false,
                            start: false,
                            glyph_family: GlyphFamily::SteamDeck,
                            logo_anchor: None,
                            interface_high_contrast: Some(false),
                            steam_launcher: true,
                            standard_text_scale: true,
                            steam_art: None,
                            store_shots: Vec::new(),
                            social: None,
                            share: None,
                            family: family.as_ref(),
                            primary_scope: Some(scope),
                            secondary_scope: secondary,
                        },
                        model,
                        None,
                        None,
                        None,
                        None,
                        DetailNavView {
                            family_review_binding: review,
                            family_availability_retry: retry,
                            family_display_deadline: deadline,
                            ..Default::default()
                        },
                        None,
                    );
                    let painted = family_availability_painted(ui.ctx());
                    if retry.is_some() && !painted {
                        clear_family_availability(ui.ctx());
                    }
                    let play_rect = ui.ctx().read_response(play).map(|r| r.interact_rect);
                    let recheck_rect = ui.ctx().read_response(recheck).map(|r| r.interact_rect);
                    let receipt = take_primary_release(ui);
                    let footer_select = action_row_footer_select(&bp, ui.ctx(), app);
                    result = (
                        action,
                        auxiliary,
                        remedy,
                        retry,
                        play_rect,
                        recheck_rect,
                        bp.focus.current,
                        painted,
                        family_primary_release_admitted(family.as_ref(), false),
                        receipt,
                        Some(scope.key),
                        footer_select,
                    );
                },
            );
            textures.finish(&mut out);
            result
        };

        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 720.0));
        let view = Rect::from_min_max(pos2(0.0, 40.0), pos2(1280.0, 680.0));

        // Fresh conflict on multi-copy borrowed game: ReviewCopies only, NO recheck row.
        state.apply(&Event::FamilyRunningApps {
            steam_id: 7,
            family_id: 1,
            apps: vec![FamilyRunningApp {
                app_id: app,
                playing_members: vec![
                    FamilyPlayingMember { member: 8, owner: 8 },
                    FamilyPlayingMember { member: 9, owner: 9 },
                ],
            }],
        });
        assert!(client::family::FamilyRecheckOffer::current_availability(&state, app).is_none());
        let fresh_conflict = run_frame(&state, &model, screen, view, view.top(), 1.0, vec![], false, Some(play));
        assert_eq!(fresh_conflict.2, Some(FamilyRemedy::ReviewCopies));
        assert!(fresh_conflict.3.is_none());
        assert!(fresh_conflict.5.is_none(), "fresh conflict must not show availability recheck row");
        assert!(!fresh_conflict.8);

        // Switching preferred lender clears occupancy to Unknown while remedy stays ReviewCopies.
        state.apply(&Event::PreferredCopyChanged {
            request_id: 1,
            steam_id: 7,
            family_id: 1,
            app_id: app,
            lender: 9,
            result: Ok(()),
        });
        let offer = client::family::FamilyRecheckOffer::current_availability(&state, app)
            .expect("multi-copy Unknown must expose current_availability offer");
        let unknown_multi = run_frame(&state, &model, screen, view, view.top(), 1.0, vec![], false, Some(play));
        assert_eq!(unknown_multi.2, Some(FamilyRemedy::ReviewCopies), "primary stays View copies");
        let paint = unknown_multi.3.expect("availability retry paint must be observed");
        assert!(unknown_multi.7, "visible Recheck row must mark family_availability_painted");
        assert!(!unknown_multi.8, "Recheck must never admit primary launch");
        let play_rect = unknown_multi.4.expect("View copies button hit rect");
        let recheck_rect = unknown_multi.5.expect("Recheck availability row hit rect");
        assert!(recheck_rect.top() > play_rect.bottom(), "Recheck row must sit below primary row");

        // Primary CTA (View copies) remains intact with primary_release_id receipt.
        let view_copies = run_frame(&state, &model, screen, view, view.top(), 1.0, vec![], true, Some(play));
        assert_eq!((view_copies.0, view_copies.1), (None, Some(DetailAuxiliary::ReviewFamilyCopies)));
        assert_eq!(view_copies.9, view_copies.10, "ReviewCopies keeps primary release receipt");

        // Scoped non-launch Recheck row activates via controller A without primary release receipt.
        let focus_recheck = run_frame(&state, &model, screen, view, view.top(), 1.0, vec![], false, Some(recheck));
        assert_eq!(focus_recheck.11, Some(true), "footer select advertises active Recheck row");
        let press_recheck = run_frame(&state, &model, screen, view, view.top(), 1.0, vec![], true, Some(recheck));
        assert_eq!(press_recheck.0, None, "Recheck must never emit PrimaryCta");
        assert_eq!(press_recheck.1, Some(DetailAuxiliary::RecheckFamilyAvailability(paint)));
        assert_eq!(press_recheck.9, None, "Recheck must not claim primary_release_id");
        let cell = family_availability_cell(&ctx, false).expect("availability cell exists");
        {
            let lease = cell.lock().unwrap();
            let frame = draw_frame.get();
            assert!(lease.may_issue(frame, paint, visit, &offer),
                "painted multi-copy Recheck row satisfies may_issue fence");
            assert!(!lease.may_issue(frame, paint, visit.with("other-detail-visit"), &offer));
            assert!(!lease.may_issue(frame + 1, paint, visit, &offer));
        }

        // Pointer press on Recheck row is retired by license-ABA turn change before release.
        let at = recheck_rect.center();
        let ptr = |pressed| egui::Event::PointerButton {
            pos: at,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        };
        let _ = run_frame(&state, &model, screen, view, view.top(), 1.0, vec![egui::Event::PointerMoved(at), ptr(true)], false, Some(recheck));
        state.apply(&w16_detail_catalog(7, 41, 1, None));
        let aba_release = run_frame(&state, &model, screen, view, view.top(), 1.0, vec![ptr(false)], false, Some(recheck));
        assert_eq!((aba_release.0, aba_release.1), (None, None), "license-ABA must retire held Recheck pointer");
        let post_aba_paint = aba_release.3.expect("new offer after license turn");
        assert_ne!(post_aba_paint.binding, paint.binding);

        // Fresh pointer click after ABA succeeds.
        let _ = run_frame(&state, &model, screen, view, view.top(), 1.0, vec![egui::Event::PointerMoved(at), ptr(true)], false, Some(recheck));
        let clicked = run_frame(&state, &model, screen, view, view.top(), 1.0, vec![ptr(false)], false, Some(recheck));
        assert_eq!(clicked.0, None);
        assert_eq!(clicked.1, Some(DetailAuxiliary::RecheckFamilyAvailability(post_aba_paint)));

        // Offscreen/clipped Recheck row retires the availability lease.
        let scrolled = run_frame(&state, &model, screen, view, view.top() - 700.0, 1.0, vec![], false, Some(recheck));
        assert!(!scrolled.7, "clipped Recheck row must not mark painted");
        assert!(family_availability_cell(&ctx, false).is_none(), "offscreen Recheck must clear lease");

        // Narrow/scaled layout keeps Recheck row finite and non-overlapping below primary row.
        let narrow_screen = Rect::from_min_size(Pos2::ZERO, vec2(720.0, 760.0));
        let narrow_view = Rect::from_min_max(pos2(0.0, 40.0), pos2(720.0, 720.0));
        let narrow = run_frame(&state, &model, narrow_screen, narrow_view, narrow_view.top(), 1.25, vec![], false, Some(recheck));
        let narrow_play = narrow.4.expect("narrow play rect");
        let narrow_recheck = narrow.5.expect("narrow recheck rect");
        assert!(narrow_recheck.top() > narrow_play.bottom());
        assert!(narrow_recheck.width() > 0.0 && narrow_recheck.height() >= paint::MIN_HIT_TARGET_PX);

        // When occupancy resolves to free + valid license, Recheck disappears and stale focus recovers to Play eating A.
        state.apply(&w16_detail_catalog(7, 41, 2, Some(&[app])));
        state.apply(&Event::FamilyRunningApps {
            steam_id: 7,
            family_id: 1,
            apps: vec![FamilyRunningApp { app_id: app, playing_members: vec![] }],
        });
        let resolved = run_frame(&state, &model, screen, view, view.top(), 1.0, vec![], true, Some(recheck));
        assert_eq!((resolved.0, resolved.1), (None, None), "disappearing Recheck consumes stale A without launching");
        assert_eq!(resolved.2, None);
        assert_eq!(resolved.6, Some(play));

        // 2. Install & Update CTAs with NoAction + Unknown expose RetryAvailability; Running/Cancel do not.
        let mut single_state = client::State::default();
        w16_owned_detail_login(&mut single_state, app, 42);
        let mut single_cat = single_state.family.as_ref().unwrap().as_ref().unwrap().clone();
        single_cat.family.as_mut().unwrap().shared[0].owners = vec![8];
        single_state.apply(&Event::Family { steam_id: 7, result: Ok(single_cat) });
        for cta in [PrimaryCtaKind::Install, PrimaryCtaKind::Update] {
            let mut m = model.clone();
            m.primary_cta = cta.clone();
            let warm = run_frame(&single_state, &m, screen, view, view.top(), 1.0, vec![], false, Some(play));
            assert_eq!(warm.2, Some(FamilyRemedy::RetryAvailability));
            assert!(warm.7, "Install/Update RetryAvailability must mark painted");
            assert!(!warm.8, "Install/Update RetryAvailability must not admit launch/transfer");
            let fired = run_frame(&single_state, &m, screen, view, view.top(), 1.0, vec![], true, Some(play));
            assert_eq!(fired.0, None);
            assert_eq!(fired.1, Some(DetailAuxiliary::RetryFamilyAvailability));
        }
        for non_launch in [
            PrimaryCtaKind::Running { can_resume: false },
            PrimaryCtaKind::Launching { label: "Launching".into(), cancelable: true },
            PrimaryCtaKind::Exiting { label: "Stopping".into() },
            PrimaryCtaKind::Queued,
        ] {
            let mut m = model.clone();
            m.primary_cta = non_launch;
            let keep = run_frame(&single_state, &m, screen, view, view.top(), 1.0, vec![], false, Some(play));
            assert_eq!(keep.2, None, "non-Play/Install/Update CTA must not be confiscated");
            assert!(keep.3.is_none());
        }
    }


    #[test]
    fn m29h_unrelated_catalogue_refresh_preserves_held_primary() {
        // Reuse the real app/Library but only behind the isolated demo transport.
        // The sink consumes the real rendered receipt; it never calls Play/Install.
        const CHILD: &str = "AURORA_M29H_DETAIL_PRIMARY_CHILD";
        const DONE: &str = "M29H_DETAIL_PRIMARY_OK";
        if std::env::var_os(CHILD).is_none() {
            let home = tempfile::tempdir().unwrap();
            let module = module_path!().split_once("::").unwrap().1;
            let test = format!("{module}::m29h_unrelated_catalogue_refresh_preserves_held_primary");
            let mut child = std::process::Command::new(std::env::current_exe().unwrap());
            child.args(["--exact", &test, "--nocapture", "--skip", "--demo",
                "--skip", "--no-local", "--skip", "--no-auto-login"])
                .env(CHILD, "1").env("AURORA_WAYLAND_PROBE", "1").env("RUST_MIN_STACK", "8388608");
            for key in ["HOME", "USERPROFILE", "APPDATA", "LOCALAPPDATA", "XDG_CONFIG_HOME",
                "XDG_DATA_HOME", "XDG_CACHE_HOME", "STEAM_ROOT"] {
                child.env(key, home.path());
            }
            let out = child.output().unwrap();
            assert!(out.status.success() && String::from_utf8_lossy(&out.stdout).contains(DONE), "{out:?}");
            return;
        }

        use super::super::super::{Frame, PictureSurface, screens, steam_skin_switch::ActiveSkin};
        const A: AppId = 4_000_010;
        const B: AppId = 4_000_011;
        const OWNER: u64 = 7;
        const EPOCH: u64 = 41;
        let _profile = client::store::begin_demo_preview(std::env::args_os()).unwrap().unwrap();
        store::disable_for_preview().unwrap();

        for installed in [false, true] {
            let ctx = egui::Context::default();
            ctx.options_mut(|o| o.max_passes = 1.try_into().unwrap());
            ui::install_fonts(&ctx);
            paint::set_reduced_motion_ctx(&ctx, true);
            let mut app = crate::app::SteamApp::new(&eframe::CreationContext::_new_kittest(ctx.clone()), None);
            assert!(app.demo && app.local.games.is_empty());
            // Exercise the live route checks on a fabricated account, without
            // replacing the demo transport or enabling any outgoing command.
            app.demo = false;
            app.state = client::State::default();
            w16_owned_detail_login(&mut app.state, A, EPOCH);
            app.state.apply(&client::Event::FamilyRunningApps { steam_id: OWNER, family_id: 1,
                apps: vec![model::FamilyRunningApp { app_id: A, playing_members: vec![] }] });
            let row = |app_id, name: &str, dir: &str| model::OwnedApp {
                app_id, name: name.into(), kind: "game".into(), install_dir: dir.into(), ..Default::default()
            };
            let update_rows = |app: &mut crate::app::SteamApp, dir_a, name_b| {
                app.state.apply(&client::Event::Apps(vec![row(A, "Synthetic A", dir_a), row(B, name_b, "b")]));
                app.apps_rev = app.apps_rev.wrapping_add(1);
            };
            update_rows(&mut app, "a", "Initial B");
            app.state.apply(&w16_detail_catalog(OWNER, EPOCH, 1, None));
            app.state.apply(&w16_detail_catalog(OWNER, EPOCH, 1, Some(&[A, B])));
            assert!(app.state.has_current_catalog_license(A));
            let root = app.local.steam_root.clone();
            if installed {
                let copy = model::InstalledGame {
                    app_id: A, name: "Synthetic A".into(), library: root.clone(),
                    install_dir: root.join("steamapps").join("common").join("a"),
                    state: model::InstallState::Installed, size_on_disk: 1, last_updated: Some(20),
                    last_update_bytes: None, last_played: None, playtime_minutes: None,
                };
                #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                {
                    app.local.installations = vec![copy.clone()];
                }
                app.local.games = vec![copy];
            }
            let mut bp = BigPicture::default();
            bp.active = true;
            bp.surface = PictureSurface::Launcher;
            bp.skin.set_skin(ActiveSkin::SteamGameMode);
            bp.open(Page::Game(A), 1.0);
            let screen = Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 720.0));
            let view = Rect::from_min_max(pos2(0.0, 40.0), pos2(1280.0, 680.0));
            let mut model = sample_game_model(DetailTab::Activity);
            model.app_id = A;
            model.primary_cta = if installed { PrimaryCtaKind::Play } else { PrimaryCtaKind::Install };
            let play = detail_play_id(A);
            bp.focus.current = Some(play);
            let frame = |bp: &mut BigPicture, app: &mut crate::app::SteamApp, events| {
                let now = 1.0 + ctx.cumulative_frame_nr() as f64 / 60.0;
                let mut receipt = None;
                let mut center = None;
                let mut secondary = None;
                let mut dispatched = 0;
                let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), focused: true,
                    time: Some(now), events, ..Default::default() }, |ui| {
                    ui.set_clip_rect(view);
                    bp.focus.begin(ui, None, false);
                    let mut actions = Vec::new();
                    let mut f = Frame { app, actions: &mut actions, t: ui::Theme::default(),
                        s: 1.0, view, pad: 24.0, now, x: false, y: false, lb: false, rb: false,
                        lt: false, rt: false, start: false, stick_scroll: 0.0 };
                    let scope = screens::detail_primary_scope(bp, &mut f, A);
                    assert!(scope.ordinary && scope.actionable);
                    let (family, _) = current_family_detail(ui, &f.app.state, A);
                    let view_scope = detail_secondary_scope_key(scope.legacy_key, bp, &f, &model);
                    let (_, action, auxiliary, _) = draw_inner_observed(bp, ui, DetailDrawInput {
                        view, top: view.top(), scale: 1.0, lb: false, rb: false, start: false,
                        glyph_family: GlyphFamily::SteamDeck, logo_anchor: None,
                        interface_high_contrast: Some(false), steam_launcher: true, standard_text_scale: true,
                        steam_art: None, store_shots: Vec::new(), social: None, share: None, family: family.as_ref(),
                        primary_scope: Some(scope), secondary_scope: Some(view_scope),
                    }, &model, None, None, None, None, DetailNavView::default(), None);
                    assert!(auxiliary.is_none());
                    let release = take_primary_release(ui);
                    assert_eq!(take_primary_release(ui), None, "a release receipt only exists once");
                    let live = screens::detail_primary_scope(bp, &mut f, A);
                    if action == Some(GameDetailAction::PrimaryCta) {
                        assert!(screens::detail_primary_release_matches(release, live.key, live.actionable));
                        assert!(family_primary_release_current(bp, ui, &f, A, false));
                        dispatched += 1;
                    } else {
                        assert_eq!((action, release), (None, None));
                    }
                    assert!(f.actions.is_empty(), "synthetic sink emits no real command");
                    receipt = Some(live.key);
                    secondary = Some(view_scope);
                    center = ui.ctx().read_response(play).map(|r| r.interact_rect.center());
                });
                crate::test_textures::finish_frame(&ctx, &mut out);
                (receipt.unwrap(), secondary.unwrap(), center, dispatched)
            };

            let initial = frame(&mut bp, &mut app, vec![]);
            let at = initial.2.expect("real visible CTA");
            let button = |pressed| egui::Event::PointerButton {
                pos: at, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE,
            };
            let down = || vec![egui::Event::PointerMoved(at), button(true)];
            let up = || vec![button(false)];

            assert_eq!(frame(&mut bp, &mut app, down()).3, 0);
            update_rows(&mut app, "a", "Only B changed");
            let held = frame(&mut bp, &mut app, vec![]);
            assert_eq!((held.0, held.2, held.3), (initial.0, Some(at), 0));
            assert_ne!(held.1, initial.1, "secondary keeps the original catalogue fence");
            app.local_rev = app.local_rev.wrapping_add(1); // unchanged rescan publication
            let released = frame(&mut bp, &mut app, up());
            assert_eq!((released.0, released.2, released.3), (initial.0, Some(at), 1));
            assert_eq!(frame(&mut bp, &mut app, vec![]).3, 0);

            assert_eq!(frame(&mut bp, &mut app, down()).3, 0);
            update_rows(&mut app, "moved-a", "Only B changed");
            let retired = frame(&mut bp, &mut app, up());
            assert_ne!(retired.0, initial.0, "same-game install/launch metadata retargets the receipt");
            assert_eq!((retired.2, retired.3), (Some(at), 0));

            if installed {
                assert_eq!(frame(&mut bp, &mut app, down()).3, 0);
                app.local.games[0].install_dir = root.join("steamapps").join("common").join("other-a");
                #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                {
                    app.local.installations[0] = app.local.games[0].clone();
                }
                app.local_rev = app.local_rev.wrapping_add(1);
                let replaced = frame(&mut bp, &mut app, up());
                assert_ne!(replaced.0, retired.0, "the same Play label cannot act on a replacement copy");
                assert_eq!((replaced.2, replaced.3), (Some(at), 0));
            }
            let current = frame(&mut bp, &mut app, vec![]);
            assert_eq!(frame(&mut bp, &mut app, down()).3, 0);
            app.state.apply(&w16_detail_catalog(OWNER, EPOCH, 2, None));
            app.state.apply(&w16_detail_catalog(OWNER, EPOCH, 2, Some(&[B])));
            assert!(!app.state.has_current_catalog_license(A));
            let withdrawn = frame(&mut bp, &mut app, up());
            assert_ne!(withdrawn.0, current.0, "withdrawn A entitlement retires the held receipt");
            assert_eq!(withdrawn.3, 0);
        }
        println!("{DONE}");
    }

    #[test]
    fn w53_m30zg_detail_draw_clears_resume_geometry_without_context_reentry() {
        const CHILD: &str = "AURORA_W53_M30ZG_DETAIL_DRAW_CHILD";
        const DONE: &str = "W53_M30ZG_DETAIL_DRAW_OK";
        if std::env::var_os(CHILD).is_none() {
            let home = tempfile::tempdir().unwrap();
            let module = module_path!().split_once("::").unwrap().1;
            let test = format!("{module}::w53_m30zg_detail_draw_clears_resume_geometry_without_context_reentry");
            let mut child = std::process::Command::new(std::env::current_exe().unwrap());
            child.args(["--exact", &test, "--nocapture", "--skip", "--demo",
                "--skip", "--no-local", "--skip", "--no-auto-login"])
                .env(CHILD, "1").env("AURORA_WAYLAND_PROBE", "1").env("RUST_MIN_STACK", "8388608");
            for key in ["HOME", "USERPROFILE", "APPDATA", "LOCALAPPDATA", "XDG_CONFIG_HOME",
                "XDG_DATA_HOME", "XDG_CACHE_HOME", "STEAM_ROOT"] {
                child.env(key, home.path());
            }
            let out = child.output().unwrap();
            assert!(out.status.success() && String::from_utf8_lossy(&out.stdout).contains(DONE), "{out:?}");
            return;
        }

        use super::super::super::{Frame, PictureSurface, steam_skin_switch::ActiveSkin};
        const APP: AppId = 4_000_021;
        const EPOCH: u64 = 41;
        let _profile = client::store::begin_demo_preview(std::env::args_os()).unwrap().unwrap();
        store::disable_for_preview().unwrap();

        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        ctx.options_mut(|o| o.max_passes = 1.try_into().unwrap());
        ui::install_fonts(&ctx);
        paint::set_reduced_motion_ctx(&ctx, true);

        let mut app = crate::app::SteamApp::new(&eframe::CreationContext::_new_kittest(ctx.clone()), None);
        assert!(app.demo);
        app.demo = false;
        app.state = client::State::default();
        w16_owned_detail_login(&mut app.state, APP, EPOCH);

        let mut bp = BigPicture::default();
        bp.active = true;
        bp.surface = PictureSurface::Launcher;
        bp.skin.set_skin(ActiveSkin::SteamGameMode);
        bp.open(Page::Game(APP), 1.0);

        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 720.0));
        let view = Rect::from_min_max(pos2(0.0, 40.0), pos2(1280.0, 680.0));
        let mut model = sample_game_model(DetailTab::Activity);
        model.app_id = APP;
        model.primary_cta = PrimaryCtaKind::Launching { label: "Launching".into(), cancelable: true };
        let play = detail_play_id(APP);
        bp.focus.current = Some(play);

        let presented_key = detail_tab_presented_key();
        let geometry_key = resume_geometry_slot(&ctx);
        let stale_geometry = TabReadGeometry {
            app: APP + 1,
            tab: DetailTab::Community,
            epoch: bp.page_focus_epoch.wrapping_add(1),
            frame: 0,
            pass: 0,
            scroll: 123.0,
            title: 45.0,
            body: view,
        };
        let stale_presented = PresentedDetailTab {
            viewport: ctx.viewport_id(),
            frame: 0,
            pass: 0,
            visit: Id::new("stale-detail-visit"),
            selected: DetailTab::Community,
            switching_to: None,
        };
        ctx.data_mut(|d| {
            d.insert_temp(presented_key, stale_presented);
            d.insert_temp(geometry_key, stale_geometry);
        });

        let mut run_draw = |bp: &mut BigPicture, app: &mut crate::app::SteamApp, expect_launcher: bool| {
            let now = 1.0 + ctx.cumulative_frame_nr() as f64 / 60.0;
            let mut result = (0.0, None);
            let mut out = ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(screen),
                    focused: true,
                    time: Some(now),
                    ..Default::default()
                },
                |ui| {
                    ui.set_clip_rect(view);
                    bp.focus.begin(ui, None, false);
                    let mut actions = Vec::new();
                    let mut f = Frame {
                        app,
                        actions: &mut actions,
                        t: ui::Theme::default(),
                        s: 1.0,
                        view,
                        pad: 24.0,
                        now,
                        x: false,
                        y: false,
                        lb: false,
                        rb: false,
                        lt: false,
                        rt: false,
                        start: false,
                        stick_scroll: 0.0,
                    };
                    result = draw(bp, ui, &mut f, view.top(), &model);
                    assert!(f.actions.is_empty(), "synthetic sink emits no real command");
                    if expect_launcher {
                        let live = resume_geometry(bp, ui.ctx(), APP, DetailTab::Activity)
                            .expect("launcher draw must publish fresh resume geometry");
                        assert_eq!((live.app, live.tab, live.epoch), (APP, DetailTab::Activity, bp.page_focus_epoch));
                        assert!(live.body.is_positive());
                        assert_eq!(
                            current_presented_tab(bp, f.app, ui.ctx()).map(|p| p.selected),
                            Some(DetailTab::Activity),
                        );
                    } else {
                        assert!(ui.ctx().data(|d| d.get_temp::<TabReadGeometry>(geometry_key)).is_none());
                        assert!(ui.ctx().data(|d| d.get_temp::<PresentedDetailTab>(presented_key)).is_none());
                    }
                },
            );
            textures.finish(&mut out);
            result
        };

        let (height, action) = run_draw(&mut bp, &mut app, true);
        assert!(height > 0.0 && action.is_none());
        assert_eq!(bp.focus.current, Some(play));

        bp.surface = PictureSurface::Pages;
        let (overlay_height, overlay_action) = run_draw(&mut bp, &mut app, false);
        assert!(overlay_height > 0.0 && overlay_action.is_none());
        assert_eq!(bp.focus.current, Some(play));
        println!("{DONE}");
    }

    #[test]
    fn w52_m20_family_focus_live_reducer_retires_retry_play_contacts_and_focus() {
        use client::Event;
        use model::{FamilyPlayingMember, FamilyRunningApp};
        let app = 10;
        let mut state = client::State::default();
        w16_owned_detail_login(&mut state, app, 41);
        // Use a verified synthetic family with one borrowed (not personal)
        // copy. The existing personal-copy exception gets its own tests below.
        let mut catalogue = state.family.as_ref().unwrap().as_ref().unwrap().clone();
        catalogue.family.as_mut().unwrap().shared[0].owners = vec![8];
        state.apply(&Event::Family { steam_id: 7, result: Ok(catalogue) });
        assert!(client::family::inspect(&state, app).is_borrowed());
        let report = |state: &mut client::State, occupied: bool| {
            state.apply(&Event::FamilyRunningApps { steam_id: 7, family_id: 1, apps: vec![
                FamilyRunningApp { app_id: app, playing_members: if occupied {
                    vec![FamilyPlayingMember { member: 8, owner: 8 }]
                } else { vec![] } }
            ] });
        };
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        ctx.options_mut(|o| o.max_passes = 1.try_into().unwrap());
        ui::install_fonts(&ctx);
        paint::set_reduced_motion_ctx(&ctx, true);
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 720.0));
        let view = Rect::from_min_max(pos2(0.0, 40.0), pos2(1280.0, 680.0));
        let mut bp = BigPicture::default();
        let mut model = sample_game_model(DetailTab::Activity);
        model.app_id = app;
        model.primary_cta = PrimaryCtaKind::Play;
        let play = detail_play_id(app);
        let gear = detail_gear_id(app);
        bp.focus.current = Some(play);
        let visit = Id::new(("w52-m20-family-detail-visit", app));
        // No app host, command channel, Steam account, or launch is reached.
        // Actual reducer projection, retry ownership, renderer and gesture
        // receipt are used, rather than constructing an available FamilyDetail.
        let mut frame = |state: &client::State, events, press: bool, selected: Option<Id>| {
            let mut result = (None, None, None, None, None, false, None, false);
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), focused: true,
                events, ..Default::default() }, |ui| {
                ui.set_clip_rect(view);
                if let Some(id) = selected { bp.focus.current = Some(id); }
                bp.recording_fresh_a = press;
                bp.focus.begin(ui, None, press);
                let (family, deadline) = current_family_detail(ui, state, app);
                let scope = super::super::super::screens::synthetic_family_detail_scope(state, app);
                let secondary = Some(scope.key.with(visit));
                let witness = family.as_ref().filter(|detail|
                    detail.remedy == Some(FamilyRemedy::ReviewCopies) && detail.review_available)
                    .and_then(|_| super::super::super::identity::copy_review_witness(state, app));
                let review = observe_family_review_binding(ui, secondary, witness);
                let offer = (family_primary_remedy(&model.primary_cta, family.as_ref()) == Some(FamilyRemedy::NoAction))
                    .then(|| client::family::FamilyRecheckOffer::current_availability(state, app)).flatten();
                let retry = observe_family_availability(ui, Some(visit), offer);
                let remedy = detail_family_remedy(&model.primary_cta, family.as_ref(), retry);
                let (_, action, auxiliary, _) = draw_inner_observed(&mut bp, ui, DetailDrawInput {
                    view, top: view.top(), scale: 1.0, lb: false, rb: false, start: false,
                    glyph_family: GlyphFamily::SteamDeck, logo_anchor: None,
                    interface_high_contrast: Some(false), steam_launcher: true, standard_text_scale: true,
                    steam_art: None, store_shots: Vec::new(), social: None, share: None, family: family.as_ref(),
                    primary_scope: Some(scope), secondary_scope: secondary,
                }, &model, None, None, None, None, DetailNavView {
                    family_review_binding: review, family_availability_retry: retry,
                    family_display_deadline: deadline, ..Default::default()
                }, None);
                let hit = ui.ctx().read_response(play).map(|r| r.interact_rect.center());
                let receipt = take_primary_release(ui);
                if receipt.is_some() { assert_eq!(receipt, Some(scope.key)); }
                result = (action, auxiliary, bp.focus.current, bp.preferred, hit,
                    bp.focus.exists(play), remedy, family_primary_release_admitted(family.as_ref(), false));
            });
            textures.finish(&mut out);
            result
        };
        let initial = frame(&state, vec![], false, None);
        assert_eq!(initial.6, Some(FamilyRemedy::RetryAvailability));
        assert_eq!(initial.2, Some(play));
        assert!(!initial.7, "Retry is not a launch grant");
        let at = initial.4.expect("actual retry hit");
        let pointer = |pressed| egui::Event::PointerButton {
            pos: at, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE
        };
        let down = || vec![egui::Event::PointerMoved(at), pointer(true)];
        let up = || vec![pointer(false)];
        assert_eq!(frame(&state, down(), false, None).0, None);
        // The open page receives real occupancy while Retry is held.
        report(&mut state, true);
        let occupied = frame(&state, up(), false, None);
        assert_eq!((occupied.0, occupied.1), (None, None));
        assert_eq!(occupied.6, Some(FamilyRemedy::NoAction));
        assert_eq!(occupied.2, Some(gear));
        assert_eq!(occupied.3, Some(gear));
        assert!(!occupied.5 && !occupied.7);
        // Real license + exact free row restore Play, but do not steal a
        // deliberate Gear focus or promote the previous retry contact.
        state.apply(&w16_detail_catalog(7, 41, 1, None));
        state.apply(&w16_detail_catalog(7, 41, 1, Some(&[app])));
        assert!(state.has_current_catalog_license(app));
        report(&mut state, false);
        let ready = frame(&state, vec![], false, None);
        assert_eq!(ready.6, None);
        assert!(ready.5 && ready.7);
        assert_eq!(ready.3, Some(play));
        assert_eq!(ready.2, Some(gear));
        assert_eq!(frame(&state, vec![], false, Some(play)).0, None);
        assert_eq!(frame(&state, vec![], true, None).0, Some(GameDetailAction::PrimaryCta));

        // Real occupancy changes between pointer-down and release.
        assert_eq!(frame(&state, down(), false, None).0, None);
        report(&mut state, true);
        let blocked = frame(&state, up(), false, None);
        assert_eq!((blocked.0, blocked.1), (None, None));
        assert!(!blocked.7);
        assert_eq!(blocked.2, Some(gear));
        report(&mut state, false);
        // A controller edge on the newly returned CTA cannot use the old
        // paint even when the opener ID has been restored.
        assert_eq!(frame(&state, vec![], true, Some(play)).0, None);
        assert_eq!(frame(&state, vec![], true, None).0, Some(GameDetailAction::PrimaryCta));
        assert_eq!(frame(&state, down(), false, None).0, None);
        // ABA between paints: the same Play label returns, but the two real
        // reducer publications retire the old running-report generation.
        report(&mut state, true);
        report(&mut state, false);
        assert_eq!(frame(&state, up(), false, None).0, None);
        assert_eq!(frame(&state, down(), false, None).0, None);
        assert_eq!(frame(&state, up(), false, None).0, Some(GameDetailAction::PrimaryCta));
    }

    #[test]
    fn m24j_same_detail_source_tracks_catalogue_then_copy_report_without_launching() {
        use client::{Event, Link};
        use model::{FamilyPlayingMember, FamilyRunningApp};
        let app = 10;
        let mut state = client::State::default();
        w16_owned_detail_login(&mut state, app, 41);
        let report = |state: &mut client::State, rows| {
            state.apply(&Event::FamilyRunningApps { steam_id: 7, family_id: 1,
                apps: vec![FamilyRunningApp { app_id: app, playing_members: rows }] });
        };
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        ctx.options_mut(|o| o.max_passes = 1.try_into().unwrap());
        ui::install_fonts(&ctx);
        let mut bp = BigPicture::default();
        let mut model = sample_game_model(DetailTab::Activity);
        model.app_id = app;
        model.primary_cta = PrimaryCtaKind::Play;
        let view = Rect::from_min_max(pos2(0.0, 40.0), pos2(1280.0, 680.0));
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 720.0));
        let visit = Id::new(("m24j-one-detail", app));
        let mut frame = |state: &client::State| {
            let mut result = (None, None, false);
            let mut output = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), focused: true,
                ..Default::default() }, |ui| {
                ui.set_clip_rect(view);
                bp.focus.begin(ui, None, false);
                let (family, deadline) = current_family_detail(ui, state, app);
                let scope = super::super::super::screens::synthetic_family_detail_scope(state, app);
                let secondary = Some(scope.key.with(visit));
                let witness = family.as_ref().filter(|detail| detail.remedy == Some(FamilyRemedy::ReviewCopies)
                    && detail.review_available)
                    .and_then(|_| super::super::super::identity::copy_review_witness(state, app));
                let review = observe_family_review_binding(ui, secondary, witness);
                let offer = (family_primary_remedy(&model.primary_cta, family.as_ref()) == Some(FamilyRemedy::NoAction))
                    .then(|| client::family::FamilyRecheckOffer::current_availability(state, app)).flatten();
                let retry = observe_family_availability(ui, Some(visit), offer);
                let remedy = detail_family_remedy(&model.primary_cta, family.as_ref(), retry);
                let (_, action, auxiliary, _) = draw_inner_observed(&mut bp, ui, DetailDrawInput {
                    view, top: view.top(), scale: 1.0, lb: false, rb: false, start: false,
                    glyph_family: GlyphFamily::SteamDeck, logo_anchor: None,
                    interface_high_contrast: Some(false), steam_launcher: true, standard_text_scale: true,
                    steam_art: None, store_shots: Vec::new(), social: None, share: None, family: family.as_ref(),
                    primary_scope: Some(scope), secondary_scope: secondary,
                }, &model, None, None, None, None, DetailNavView {
                    family_review_binding: review, family_availability_retry: retry,
                    family_display_deadline: deadline, ..Default::default()
                }, None);
                assert_eq!((action, auxiliary), (None, None));
                assert_eq!(take_primary_release(ui), None);
                let admitted = family_primary_release_admitted(family.as_ref(), false);
                result = (family, remedy, admitted);
            });
            textures.finish(&mut output);
            result
        };

        let cold = frame(&state);
        assert_eq!(cold.1, Some(FamilyRemedy::RetryAvailability));
        assert!(!cold.2);
        let cold = cold.0.unwrap();
        assert_eq!(cold.occupancy, t!("Copy availability unknown"));
        let own = t!("Owned by {names}", names = t!("You"));
        assert_ne!(cold.source, own, "catalogue without the current license must not label the title owned");

        // The rendered read-only row really failed to queue. A new licence
        // turn may still render Retry on this same page, but must not inherit
        // that obsolete failure or allow the old painted contact to act.
        let cell = family_availability_cell(&ctx, false).expect("rendered availability attempt");
        let failed = {
            let mut attempt = cell.lock().unwrap();
            attempt.start(None, Instant::now());
            attempt.paint().unwrap()
        };
        assert_eq!(failed.phase, FamilyAvailabilityPhase::Failed);
        assert!(!frame(&state).2);
        assert_eq!(cell.lock().unwrap().paint(), Some(failed));
        state.apply(&w16_detail_catalog(7, 41, 1, None));
        assert!(!frame(&state).2);
        let fresh = cell.lock().unwrap().paint().unwrap();
        assert_eq!(fresh.phase, FamilyAvailabilityPhase::Idle);
        assert_ne!(fresh.binding, failed.binding);
        state.apply(&w16_detail_catalog(7, 41, 1, Some(&[app])));
        let known = frame(&state);
        assert_eq!(known.0.as_ref().unwrap().source, own);
        assert_eq!(known.0.as_ref().unwrap().occupancy, t!("Copy availability unknown"));
        assert_eq!(known.1, None, "the existing current personal exception is unchanged");

        // A later catalogue may add an explicit preferred owner to this same
        // sole personal copy. It changes neither the licence nor occupancy.
        // Before the fix this exact painted face regressed to Retry + Unknown.
        state.apply(&Event::PreferredCopyChanged { request_id: 1, steam_id: 7, family_id: 1,
            app_id: app, lender: 7, result: Ok(()) });
        let retained = frame(&state);
        assert!(retained.2 && retained.1.is_none());
        assert_eq!(retained.0.as_ref().unwrap().occupancy, t!("Copy availability unknown"));
        assert_eq!(client::family::inspect(&state, app).copy_counts(), None);

        // The same open detail receives a changed verified Family catalogue.
        let mut catalogue = state.family.as_ref().unwrap().as_ref().unwrap().clone();
        let group = catalogue.family.as_mut().unwrap();
        group.shared[0].owners = vec![8];
        group.preferred.clear(); // new catalogue no longer lists our withdrawn copy
        state.apply(&Event::Family { steam_id: 7, result: Ok(catalogue) });
        let pending = frame(&state);
        assert!(!pending.2 && pending.0.as_ref().unwrap().source != own);
        assert!(!pending.0.as_ref().unwrap().source.contains("#8"));
        state.apply(&w16_detail_catalog(7, 41, 2, None));
        state.apply(&w16_detail_catalog(7, 41, 2, Some(&[app])));
        report(&mut state, vec![]);
        let borrowed = frame(&state);
        assert!(borrowed.0.as_ref().unwrap().source.contains("#8"));
        assert_eq!(borrowed.1, None);

        report(&mut state, vec![FamilyPlayingMember { member: 8, owner: 8 }]);
        let occupied = frame(&state);
        assert!(!occupied.2 && occupied.1.is_some());
        state.apply(&Event::Link(Link::Offline));
        let offline = frame(&state);
        assert!(!offline.2 && offline.1.is_some());
        let offline = offline.0.unwrap();
        assert_eq!(offline.source, t!("Steam offline"));
        assert!(!offline.source.contains("#8"));
    }

    #[test]
    fn m24j_long_available_evidence_uses_measured_nonoverlapping_rows() {
        for s in [1.0, 1.5] {
            let ctx = egui::Context::default();
            let mut textures = crate::test_textures::FrameTextures::default();
            ui::install_fonts(&ctx);
            let screen = Rect::from_min_size(Pos2::ZERO, vec2(900.0, 720.0));
            let mut output = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                let mut row = Rect::from_min_size(pos2(30.0, 80.0), vec2(250.0, 48.0*s));
                let source = "Bibliothèque familiale Steam : emprunté à un membre de la famille au nom particulièrement long";
                let occupancy = "Copies disponibles / Доступно копий: 1/12";
                assert!(!family_evidence_columns_fit(ui.painter(), row, source, occupancy, s));
                let font = w::font(16.0*s);
                let note = BlockedFamilyNote {
                    source: family_status_text(ui.painter(), source, font.clone(), Color32::GRAY, row.width()),
                    reason: Some(family_status_text(ui.painter(), occupancy, font, SpPalette::HIGH_EMPHASIS, row.width())),
                };
                assert!(note.source.galley.rows.len()>1);
                row.max.y = row.min.y + row.height().max(note.height(s));
                assert!(row.height()>48.0*s);
                note.paint(ui.painter(), row, s, false);
            });
            textures.finish(&mut output);
        }
    }

    #[test]
    fn w16_owned_detail_missing_row_keeps_original_primary_kind_and_button_focus() {
        use super::super::super::focus::{Focus, Place};
        use client::family::{self, Availability, Ownership};
        let mut model = sample_game_model(DetailTab::GameInfo);
        model.app_id = 10;
        let app = model.app_id;
        let mut s = client::State::default();
        w16_owned_detail_login(&mut s, app, 41);
        s.apply(&w16_detail_catalog(7, 41, 1, None));
        s.apply(&w16_detail_catalog(7, 41, 1, Some(&[app])));
        assert_eq!(family::viewer(&s), Some(7));
        assert!(s.has_current_catalog_license(app));
        assert!(family::owned_app_missing_running_row(&s, app));
        let status = family::inspect(&s, app);
        assert!(matches!(&status.ownership, Ownership::Owned { .. }));
        assert_eq!(status.availability, Availability::Unknown);
        assert_eq!(status.copy_counts(), None, "missing occupancy is not a free copy");
        let mut recheck = FamilyRecheck::default();
        let detail = super::super::super::identity::family_detail(&s, app, &mut recheck)
            .expect("the unknown occupancy remains visible");
        assert_eq!(detail.occupancy, t!("Copy availability unknown"));
        assert!(!detail.review_available);

        for (mode, glyph, label) in [
            (PrimaryCtaKind::Play, icons::PLAY, t!("Play").to_string()),
            (PrimaryCtaKind::Install, icons::DOWNLOAD, t!("Install").to_uppercase()),
            (PrimaryCtaKind::Update, icons::REFRESH, t!("Update").to_uppercase()),
        ] {
            model.primary_cta = mode;
            assert_eq!(family_primary_remedy(&model.primary_cta, Some(&detail)), None);
            let cta = resolve_primary_cta(&model);
            assert_eq!(cta.0, Some(glyph));
            assert_eq!(cta.1, label);
            assert!(cta.3.is_none());
            // Exercise the real button painter and real focus container, not
            // the unscoped draw_inner test bypass. This checks the control
            // only; screen scope/dispatch still require the real app Frame.
            let ctx = egui::Context::default();
            let mut textures = crate::test_textures::FrameTextures::default();
            ctx.options_mut(|o| o.max_passes = 1.try_into().unwrap());
            ui::install_fonts(&ctx);
            paint::set_reduced_motion_ctx(&ctx, true);
            let screen = Rect::from_min_size(Pos2::ZERO, vec2(720.0, 210.0));
            let button = Rect::from_min_size(pos2(30.0, 62.0), vec2(218.0, 48.0));
            let gear = Rect::from_min_size(pos2(602.0, 62.0), vec2(48.0, 48.0));
            let play_id = detail_play_id(app);
            let gear_id = detail_gear_id(app);
            let mut focus = Focus::default();
            for (focused, press) in [(false, false), (true, false), (true, true)] {
                let mut out = ctx.run_ui(egui::RawInput {
                    screen_rect: Some(screen), ..Default::default()
                }, |ui| {
                    focus.begin(ui, None, press);
                    let hit = paint_model_cta(ui, &mut focus, play_id, button, screen, &model,
                        DetailPaintStyle::for_frame(ui, 1.0, None), &cta);
                    assert_eq!(hit.focused, focused);
                    assert_eq!(hit.activated, press);
                    assert_eq!(take_primary_release(ui), None, "button hit is not a dispatch receipt");
                    assert!(hit.response.is_some());
                    assert!(focus.exists(play_id));
                    focus.item(ui, gear_id, gear, screen, Place::Page);
                    focus.end(&[play_id], gear_id);
                    assert_eq!(focus.current, Some(play_id));
                });
                textures.finish(&mut out);
            }
        }
    }

    #[test]
    fn w16_owned_detail_stale_revoked_or_busy_publication_retires_original_cta() {
        use client::family::{self, Availability};
        use client::{Event, Link};
        use model::{FamilyPlayingMember, FamilyRunningApp};
        let app = 10;
        let ctas = [PrimaryCtaKind::Play, PrimaryCtaKind::Install, PrimaryCtaKind::Update];
        let mut s = client::State::default();
        w16_owned_detail_login(&mut s, app, 41);
        let mut recheck = FamilyRecheck::default();
        // A wrong generation's completion cannot turn display-list ownership
        // into a live licence. In each negative phase the actual projection
        // must retire all three original CTA semantics.
        let mut blocked = |s: &client::State| {
            let detail = super::super::super::identity::family_detail(s, app, &mut recheck)
                .expect("the unavailable copy needs a reason");
            assert!(!detail.review_available);
            for cta in &ctas {
                assert_eq!(family_primary_remedy(cta, Some(&detail)), Some(FamilyRemedy::NoAction));
            }
        };
        s.apply(&w16_detail_catalog(7, 40, 1, None));
        s.apply(&w16_detail_catalog(7, 40, 1, Some(&[app])));
        assert!(!s.has_current_catalog_license(app));
        blocked(&s);
        s.apply(&w16_detail_catalog(7, 41, 2, None));
        s.apply(&w16_detail_catalog(7, 41, 2, Some(&[app])));
        assert!(s.has_current_catalog_license(app));

        // A new catalogue turn withdraws the old completion immediately.
        s.apply(&w16_detail_catalog(7, 41, 3, None));
        assert!(!s.has_current_catalog_license(app));
        blocked(&s);
        s.apply(&w16_detail_catalog(7, 41, 2, Some(&[app])));
        s.apply(&w16_detail_catalog(8, 41, 3, Some(&[app])));
        assert!(!s.has_current_catalog_license(app));
        blocked(&s);
        s.apply(&w16_detail_catalog(7, 41, 3, Some(&[])));
        assert!(!s.has_current_catalog_license(app));
        blocked(&s);
        s.apply(&w16_detail_catalog(7, 41, 4, None));
        s.apply(&w16_detail_catalog(7, 41, 4, Some(&[app])));
        assert!(s.has_current_catalog_license(app));

        // A same-turn error explicitly retires a once accepted publication;
        // the original worker cannot revive its old completion.
        s.apply(&w16_detail_catalog(7, 41, 4, None));
        assert!(!s.has_current_catalog_license(app));
        blocked(&s);
        s.apply(&w16_detail_catalog(7, 41, 4, Some(&[app])));
        assert!(!s.has_current_catalog_license(app));
        blocked(&s);
        s.apply(&w16_detail_catalog(7, 41, 5, None));
        s.apply(&w16_detail_catalog(7, 41, 5, Some(&[app])));
        assert!(s.has_current_catalog_license(app));

        // Even an accepted licence cannot make an actually occupied copy free.
        s.apply(&Event::FamilyRunningApps { steam_id: 7, family_id: 1, apps: vec![
            FamilyRunningApp { app_id: app, playing_members: vec![
                FamilyPlayingMember { member: 8, owner: 7 }
            ] }
        ] });
        assert!(s.has_current_catalog_license(app));
        assert!(matches!(family::inspect(&s, app).availability, Availability::Conflict(_)));
        blocked(&s);
        s.apply(&Event::Link(Link::Offline));
        assert!(!s.has_current_catalog_license(app));
        blocked(&s);

        // A fresh login with the same numeric owner also cannot inherit the
        // previous generation's licence, even on the very same reducer.
        w16_owned_detail_login(&mut s, app, 42);
        s.apply(&w16_detail_catalog(7, 41, 6, None));
        s.apply(&w16_detail_catalog(7, 41, 6, Some(&[app])));
        assert!(!s.has_current_catalog_license(app));
        blocked(&s);

        // Separate real gesture-state unit, deliberately no fabricated
        // screens::DetailPrimaryScope or release receipt. A retired visible
        // binding cannot accept a held pointer release or a stale controller A,
        // and the returning binding requires a newly observed stable frame.
        let binding = Id::new("w16-isolated-prior-primary-gesture");
        let mut g = DetailPrimaryGesture::default();
        assert!(!g.observe(1, Some(binding), false, false, false, false, false, false));
        assert!(!g.observe(2, Some(binding), true, true, true, false, false, false));
        assert!(!g.observe(3, None, false, true, true, false, false, false));
        assert!(!g.observe(4, None, false, true, false, true, true, true));
        assert!(!g.observe(5, None, false, false, false, false, false, true));
        assert!(!g.observe(6, Some(binding), false, false, false, false, false, true));
        assert!(g.observe(7, Some(binding), false, false, false, false, false, true));
    }


    #[test]
    fn w53_game_info_developer_row_reveals_full_suffix_inside_body_clip() {
        for (scale, dpr, width, label, studio) in [
            (1.0_f32, 1.0, 260.0, "Developer", "LongSyntheticStudioName"),
            (1.25, 1.42, 220.0, "\u{5f00}\u{53d1}\u{8005}", "\u{672c}\u{5730}\u{5408}\u{6210}\u{5f00}\u{53d1}\u{7ec4}"),
            (1.5, 1.0, 220.0, "Developer", "LongUnbrokenPublisherName"),
        ] {
            let ctx = egui::Context::default();
            let mut textures = crate::test_textures::FrameTextures::default();
            let screen = Rect::from_min_size(Pos2::ZERO, vec2(360.0, 220.0));
            let body = Rect::from_min_max(pos2(12.0, 32.0), pos2(330.0, 208.0));
            let parent = Rect::from_min_max(pos2(20.0, 44.0), pos2(350.0, 194.0));
            let row_h = paint::row_height(SpMetrics::FIELD_ROW_HEIGHT, scale);
            let value = format!("{}StudioSuffix2026", studio.repeat(40));
            let mut frame = |top, value: &str| {
                let mut raw = egui::RawInput { screen_rect: Some(screen), ..Default::default() };
                raw.viewports.entry(egui::ViewportId::ROOT).or_default()
                    .native_pixels_per_point = Some(dpr);
                let mut height = 0.0;
                let mut out = ctx.run_ui(raw, |ui| {
                    ui.set_clip_rect(parent);
                    let row = Rect::from_min_size(pos2(24.0, top), vec2(width, row_h));
                    height = paint_game_info_developer_row(ui, row, body, label, value, scale);
                });
                textures.finish(&mut out);
                (height, out.shapes)
            };

            let top = 58.0;
            let (empty_h, empty_shapes) = frame(top, "");
            assert_eq!(empty_h, 0.0);
            assert!(!empty_shapes.iter().any(|shape| matches!(&shape.shape,
                Shape::Text(text) if text.galley.text() == label)));

            let (short_h, short_shapes) = frame(top, "Co");
            assert_eq!(short_h, row_h);
            let short = short_shapes.iter().find_map(|shape| match &shape.shape {
                Shape::Text(text) if text.galley.text() == "Co" => Some(text),
                _ => None,
            }).expect("stock right-aligned short value");
            assert_eq!(short.galley.rows.len(), 1);
            assert!(!short.galley.elided);
            assert!(short.pos.x > 24.0 + width * 0.55);

            let (height, initial) = frame(top, &value);
            assert!(height > row_h && height > body.height(), "layout must expand to fit the full text");
            let last_line = |shapes: &[egui::epaint::ClippedShape]| {
                let shape = shapes.iter().find(|shape| matches!(&shape.shape,
                    Shape::Text(text) if text.galley.text() == value.as_str()))
                    .expect("production value galley");
                let Shape::Text(text) = &shape.shape else { unreachable!() };
                assert!(!text.galley.elided, "the actual value must not be ellipsized");
                assert!(text.galley.rows.len() > 1);
                assert!(body.contains_rect(shape.clip_rect));
                assert!(parent.contains_rect(shape.clip_rect));
                let line = text.galley.rows.last().expect("wrapped tail").rect()
                    .translate(text.pos.to_vec2());
                assert!(line.left() >= 24.0 && line.right() <= 24.0 + width);
                (line, shape.clip_rect)
            };
            let (last, clip) = last_line(&initial);
            assert!(!clip.contains_rect(last), "initial viewport must hide the tail");

            let scrolled_top = top - (last.bottom() - parent.bottom() + 4.0);
            let (scrolled_h, scrolled) = frame(scrolled_top, &value);
            assert_eq!(scrolled_h, height);
            let (last, clip) = last_line(&scrolled);
            assert!(clip.contains_rect(last), "scrolling to the measured tail must reveal it");
            assert!(last.bottom() < scrolled_top + scrolled_h, "tail must fit before the next row");
        }
    }

    #[test]
    fn w53_game_info_features_own_distinct_presented_route_receipts() {
        const CHILD:&str="AURORA_M33K_FEATURES_FIXTURE";
        const DONE:&str="M33K-FEATURES-OK";
        if std::env::var_os(CHILD).is_none(){
            let home=tempfile::tempdir().unwrap();
            let thread=std::thread::current();
            let name=thread.name().unwrap();
            let mut child=std::process::Command::new(std::env::current_exe().unwrap());
            child.args(["--exact",name,"--nocapture","--skip","--demo","--skip","--no-local","--skip","--no-auto-login"])
                .env(CHILD,"1").env("AURORA_WAYLAND_PROBE","1").env("RUST_MIN_STACK","8388608");
            for key in ["HOME","USERPROFILE","APPDATA","LOCALAPPDATA","XDG_CONFIG_HOME",
                "XDG_DATA_HOME","XDG_CACHE_HOME","STEAM_ROOT"]{child.env(key,home.path());}
            let out=child.output().unwrap();
            assert!(out.status.success()&&String::from_utf8_lossy(&out.stdout).contains(DONE),"{out:?}");
            return;
        }

        use super::super::super::{Frame,PictureSurface,steam_skin_switch::ActiveSkin,screens};
        use egui::{Event,Modifiers,PointerButton};
        let _profile=client::store::begin_demo_preview(std::env::args_os()).unwrap().unwrap();
        store::disable_for_preview().unwrap();
        const APP:AppId=4_000_033;
        let login=|state:&mut client::State,owner:u64,epoch:u64|{
            *state=client::State::default();
            state.apply(&client::Event::LoggedIn{steam_id:owner,account:"synthetic-feature".into()});
            state.apply(&client::Event::Link(client::Link::Online));
            state.apply(&client::Event::LaunchEpoch{owner,epoch});
            state.apply(&client::Event::Apps(vec![model::OwnedApp{app_id:APP,kind:"game".into(),..Default::default()}]));
            state.apply(&w16_detail_catalog(owner,epoch,1,None));
            state.apply(&w16_detail_catalog(owner,epoch,1,Some(&[APP])));
        };
        for (route,scale,lang) in [
            (GameInfoFeature::Store,1.0,i18n::Lang::English),
            (GameInfoFeature::Support,1.25,i18n::Lang::SimplifiedChinese),
            (GameInfoFeature::Properties,1.5,i18n::Lang::English)
        ]{
            i18n::set_language(lang);
            let ctx=egui::Context::default();
            ctx.options_mut(|o|o.max_passes=1.try_into().unwrap());
            ui::install_fonts(&ctx);
            let mut textures=crate::test_textures::FrameTextures::default();
            let mut app=crate::app::SteamApp::new(&eframe::CreationContext::_new_kittest(ctx.clone()),None);
            assert!(app.demo);
            app.demo=false;
            app.registry=extensions::Registry::default();
            let (tx,mut commands)=tokio::sync::mpsc::unbounded_channel();
            app.client=client::Client::from_sender(tx);
            login(&mut app.state,7,41);
            assert!(app.state.has_current_catalog_license(APP));
            let mut bp=BigPicture::default();
            bp.active=true;bp.surface=PictureSurface::Launcher;bp.skin.set_skin(ActiveSkin::SteamGameMode);
            bp.open(Page::Game(APP),1.0);bp.steam_detail_tab=DetailTab::GameInfo;
            let screen=Rect::from_min_size(Pos2::ZERO,vec2(1100.,1800.));
            let area=Rect::from_min_size(pos2(40.,50.),vec2(360.,1.));
            let paint_scale=std::cell::Cell::new(scale);
            let mut model=sample_game_model(DetailTab::GameInfo);
            model.app_id=APP;
            model.game_info_summary=None;
            model.collections.clear();
            model.category_badges.clear();
            model.developer_publisher="SyntheticStudioWithoutSpaces".repeat(12)+"StudioSuffix2026";
            let id=route.focus_id(APP);
            let expected=match route {
                GameInfoFeature::Store=>Page::StoreApp(APP),
                GameInfoFeature::Support=>Page::Support(7,Some(APP)),
                GameInfoFeature::Properties=>Page::GameManage(APP),
            };
            let mut frame=|bp:&mut BigPicture,app:&mut crate::app::SteamApp,clip:Rect,press:bool,
                events:Vec<Event>,late_offline:bool,wrong_route:bool| {
                let paint_scale=paint_scale.get();
                let now=2.0+ctx.cumulative_frame_nr() as f64*0.1;
                let mut raw=egui::RawInput{screen_rect:Some(screen),focused:true,time:Some(now),events,..Default::default()};
                raw.viewports.entry(egui::ViewportId::ROOT).or_default().native_pixels_per_point=Some(if scale==1.25{1.42}else{1.0});
                let mut result=(None,None,None,None);
                let mut actions=Vec::new();
                let mut out=ctx.run_ui(raw,|ui|{
                    ui.set_clip_rect(clip.intersect(screen));
                    bp.recording_fresh_a=press;
                    bp.focus.current=Some(id);
                    bp.focus.by_pointer=false;
                    bp.focus.begin(ui,None,press);
                    let mut f=Frame{app,actions:&mut actions,t:ui::Theme::default(),s:paint_scale,view:screen,pad:24.,now,
                        x:false,y:false,lt:false,rt:false,lb:false,rb:false,start:false,stick_scroll:0.};
                    model.game_info_features=GameInfoFeature::ALL.map(|r|game_info_feature_allowed(f.app,APP,false,r));
                    let scope=(bp.steam_detail_tab==DetailTab::GameInfo).then(||detail_tab_view_scope(bp,&f,&model));
                    let (_,action)=draw_game_info_tab(bp,ui,area,clip,&model,paint_scale,false,scope);
                    result.0=action.clone();
                    result.1=ui.ctx().read_response(id).map(|r|r.rect);
                    result.2=take_primary_release(ui);
                    if let Some(action)=action {
                        if late_offline {f.app.state.apply(&client::Event::Link(client::Link::Offline));}
                        if wrong_route {
                            let other=if route==GameInfoFeature::Store{GameInfoFeature::Support}else{GameInfoFeature::Store};
                            screens::apply_game_detail_action(bp,ui,&mut f,APP,GameDetailAction::OpenInfoFeature(other));
                        }
                        screens::apply_game_detail_action(bp,ui,&mut f,APP,action.clone());
                        result.3=Some(bp.page());
                        screens::apply_game_detail_action(bp,ui,&mut f,APP,action);
                    }
                });
                textures.finish(&mut out);
                assert!(actions.is_empty());
                assert!(commands.try_recv().is_err());
                assert!(result.2.is_none(),"Features never mint the hero Store token");
                if let Some(ref after)=result.3 {assert_eq!(&bp.page(),after,"ticket cannot dispatch twice");}
                (result.0,result.1)
            };
            let row=frame(&mut bp,&mut app,screen,false,vec![],false,false).1.expect("fully painted feature");
            let partial=Rect::from_min_max(pos2(screen.left(),row.center().y),screen.max);
            assert!(frame(&mut bp,&mut app,partial,true,vec![],false,false).0.is_none());
            assert_eq!(bp.page(),Page::Game(APP));
            let pt=pos2(row.center().x,row.center().y+2.);
            let touch=|pressed|vec![Event::PointerMoved(pt),
                Event::PointerButton{pos:pt,button:PointerButton::Primary,pressed,modifiers:Modifiers::NONE},
                Event::Touch{device_id:egui::TouchDeviceId(1),id:egui::TouchId(1),pos:pt,force:None,
                    phase:if pressed{egui::TouchPhase::Start}else{egui::TouchPhase::End}}];
            assert!(frame(&mut bp,&mut app,partial,false,touch(true),false,false).0.is_none());
            assert!(frame(&mut bp,&mut app,screen,false,touch(false),false,false).0.is_none());
            frame(&mut bp,&mut app,screen,false,vec![],false,false);
            frame(&mut bp,&mut app,screen,false,touch(true),false,false);
            paint_scale.set(scale+0.20);
            assert!(frame(&mut bp,&mut app,screen,false,touch(false),false,false).0.is_none(),
                "a touch from before metadata reflow must not reach a Feature");
            paint_scale.set(scale);
            frame(&mut bp,&mut app,screen,false,vec![],false,false);
            frame(&mut bp,&mut app,screen,false,touch(true),false,false);
            bp.steam_detail_tab=DetailTab::Activity;
            assert!(frame(&mut bp,&mut app,screen,false,touch(false),false,false).0.is_none());
            bp.steam_detail_tab=DetailTab::GameInfo;
            frame(&mut bp,&mut app,screen,false,vec![],false,false);
            frame(&mut bp,&mut app,screen,false,touch(true),false,false);
            login(&mut app.state,8,42);
            assert!(frame(&mut bp,&mut app,screen,false,touch(false),false,false).0.is_none());
            assert_eq!(bp.page(),Page::Game(APP));
            login(&mut app.state,7,43);
            frame(&mut bp,&mut app,screen,false,vec![],false,false);
            frame(&mut bp,&mut app,screen,false,touch(true),false,false);
            assert_eq!(frame(&mut bp,&mut app,screen,false,touch(false),true,false).0,Some(GameDetailAction::OpenInfoFeature(route)));
            assert_eq!(bp.page(),Page::Game(APP),"late offline invalidates real receipt");
            assert!(frame(&mut bp,&mut app,screen,true,vec![],false,false).0.is_none());
            login(&mut app.state,7,44);
            frame(&mut bp,&mut app,screen,false,vec![],false,false);
            frame(&mut bp,&mut app,screen,false,touch(true),false,false);
            assert_eq!(frame(&mut bp,&mut app,screen,false,touch(false),false,true).0,Some(GameDetailAction::OpenInfoFeature(route)));
            assert_eq!(bp.page(),Page::Game(APP),"another route cannot consume this receipt");
            frame(&mut bp,&mut app,screen,false,vec![],false,false);
            if route==GameInfoFeature::Store {
                frame(&mut bp,&mut app,screen,false,touch(true),false,false);
                assert_eq!(frame(&mut bp,&mut app,screen,false,touch(false),false,false).0,Some(GameDetailAction::OpenInfoFeature(route)));
            } else {
                assert_eq!(frame(&mut bp,&mut app,screen,true,vec![],false,false).0,Some(GameDetailAction::OpenInfoFeature(route)));
            }
            assert_eq!(bp.page(),expected);
            bp.back(99.);
            assert_eq!(bp.page(),Page::Game(APP));
            assert_eq!(bp.focus.current,Some(id),"return to the actual independent opener");
        }
        println!("{DONE}");
    }

    #[test]
    fn w52_game_info_requires_presentation_and_a_complete_touch_to_enter_and_return() {
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 720.0));
        let view = Rect::from_min_max(pos2(0.0, 40.0), pos2(1280.0, 680.0));
        for steam_launcher in [false, true] {
            let ctx = egui::Context::default();
            let mut textures = crate::test_textures::FrameTextures::default();
            ctx.options_mut(|o| o.max_passes = 1.try_into().unwrap());
            if steam_launcher { ui::install_fonts(&ctx); }
            paint::set_reduced_motion_ctx(&ctx, true);
            let mut bp = BigPicture::default();
            bp.focus.current = Some(DetailTab::GameInfo.id());
            let mut model = sample_game_model(DetailTab::Activity);
            let mut frame = |active: DetailTab, target: DetailTab, events, press| {
                model.active_tab = active;
                let mut result = (None, Rect::NOTHING, None);
                let mut out = ctx.run_ui(egui::RawInput {
                    screen_rect: Some(screen), focused: true, events, ..Default::default()
                }, |ui| {
                    ui.set_clip_rect(view);
                    bp.recording_fresh_a = press;
                    bp.focus.begin(ui, None, press);
                    result.0 = draw_inner(&mut bp, ui, DetailDrawInput {
                        view, top: view.top(), scale: 1.0, lb: false, rb: false, start: false,
                        glyph_family: GlyphFamily::SteamDeck, logo_anchor: None,
                        interface_high_contrast: steam_launcher.then_some(false),
                        steam_launcher, standard_text_scale: false, steam_art: None,
                        store_shots: Vec::new(), social: None, share: None, family: None,
                        primary_scope: None,
                        secondary_scope: Some(Id::new(("detail-action-row-fixture", model.app_id))),
                    }, &model).1;
                    result.1 = ui.ctx().read_response(target.id()).expect("visible tab").interact_rect;
                    result.2 = bp.focus.current;
                });
                textures.finish(&mut out);
                assert!(result.1.is_positive() && view.contains_rect(result.1));
                result
            };
            use DetailTab::{Activity, GameInfo};
            assert_eq!(frame(Activity, GameInfo, vec![], true).0, None, "no first-frame A");
            for (active, target) in [(Activity, GameInfo), (GameInfo, Activity)] {
                let (idle, rect, _) = frame(active, target, vec![], false);
                assert_eq!(idle, None);
                let pos = rect.center();
                let edge = |pressed| vec![
                    egui::Event::Touch {
                        device_id: egui::TouchDeviceId(1), id: egui::TouchId(1), pos, force: None,
                        phase: if pressed { egui::TouchPhase::Start } else { egui::TouchPhase::End },
                    },
                    egui::Event::PointerMoved(pos),
                    egui::Event::PointerButton {
                        pos, pressed, button: egui::PointerButton::Primary, modifiers: egui::Modifiers::NONE,
                    },
                ];
                assert_eq!(frame(active, target, edge(true), false).0, None);
                let (action, _, focus) = frame(active, target, edge(false), false);
                assert_eq!(action, Some(GameDetailAction::SelectTab(target)));
                assert_eq!(focus, Some(target.id()));
            }
            assert_eq!(frame(Activity, GameInfo, vec![], false).0, None);
        }
    }

    #[test]
    fn action_row_has_one_primary_and_two_icons_with_game_info_on_its_tab() {
        let view = Rect::from_min_max(pos2(0.0, 40.0), pos2(1280.0, 680.0));
        let layout = compute_detail_hero_layout(view, view.top(), 40.0, false, false, 1.0);

        // (a) Strictly 3 focusable controls on ONE horizontal row: Play 218×48px + 2×48×48px icons.
        assert!((layout.play_btn_rect.width() - SpMetrics::DETAIL_PLAY_MIN_WIDTH).abs() < 1e-3);
        assert!((layout.play_btn_rect.height() - SpMetrics::DETAIL_PLAY_HEIGHT).abs() < 1e-3);
        assert!(layout.stop_btn_rect.is_none());
        let icon_rects: Vec<Rect> = layout.icon_btn_rects.into_iter().flatten().collect();
        assert_eq!(icon_rects.len(), 2, "idle game must have strictly two right icon squares");
        for r in &icon_rects {
            assert!((r.width() - SpMetrics::DETAIL_ICON_BTN_SIZE).abs() < 1e-3);
            assert!((r.height() - SpMetrics::DETAIL_ICON_BTN_SIZE).abs() < 1e-3);
            assert!(
                (r.center().y - layout.play_btn_rect.center().y).abs() < 1e-3,
                "all action-row controls must sit on strictly ONE horizontal row"
            );
        }

        let model = sample_game_model(DetailTab::Activity);
        let mut bp = BigPicture::default();
        let (shapes, _) = run_detail_frame(&mut bp, &model, false, false, false, false);

        // Verify all three canonical action-row focus IDs exist and zero Stop/Favorite IDs exist.
        assert!(bp.focus.exists(detail_play_id(model.app_id)));
        assert!(bp.focus.exists(detail_controller_id(model.app_id)));
        assert!(!bp.focus.exists(detail_info_id(model.app_id)));
        assert!(bp.focus.exists(DetailTab::GameInfo.id()));
        assert!(bp.focus.exists(detail_gear_id(model.app_id)));
        assert!(!bp.focus.exists(detail_stop_id(model.app_id)));
        assert!(!bp.focus.exists(detail_favorite_id(model.app_id)));

        // Verify each of the three action-row controls + Start button emit the right intent.
        for (target_id, expected) in [
            (detail_play_id(model.app_id), GameDetailAction::PrimaryCta),
            (detail_controller_id(model.app_id), GameDetailAction::OpenController),
            (DetailTab::GameInfo.id(), GameDetailAction::SelectTab(DetailTab::GameInfo)),
            (detail_gear_id(model.app_id), GameDetailAction::OpenGearMenu),
        ] {
            for steam_launcher in [false, true] {
                let mut bp_act = BigPicture::default();
                bp_act.focus.current = Some(target_id);
                let (_, act) = run_detail_frame_surface(&mut bp_act, &model, false, false, false, true, steam_launcher);
                assert_eq!(act, Some(expected.clone()));
            }
        }
        let mut bp_start = BigPicture::default();
        let (_, start_act) = run_detail_frame(&mut bp_start, &model, false, false, true, false);
        assert_eq!(start_act, Some(GameDetailAction::OpenGearMenu));

        // (c) ZERO Aurora 9-button text pills inside the action row.
        for shape in &shapes {
            let Shape::Text(ts) = shape else {
                continue;
            };
            let text_rect = Rect::from_min_size(ts.pos, ts.galley.size());
            if text_rect.intersect(layout.action_row_rect).is_positive() {
                let lower = ts.galley.job.text.to_lowercase();
                for forbidden in [
                    "manage",
                    "favorite",
                    "store",
                    "compatibility",
                    "controller",
                    "support",
                    "screenshots",
                    "news",
                ] {
                    assert!(
                        !lower.contains(forbidden),
                        "forbidden Aurora button pill {forbidden:?} found in action row: {:?}",
                        ts.galley.job.text
                    );
                }
            }
        }

        // (b) ZERO "Launch preview" / "Refresh launch preview" text shapes across ALL 4 tabs.
        for tab in DetailTab::ALL {
            let tab_model = sample_game_model(tab);
            let mut bp_tab = BigPicture::default();
            let (tab_shapes, _) = run_detail_frame(&mut bp_tab, &tab_model, false, false, false, false);
            for shape in &tab_shapes {
                let Shape::Text(ts) = shape else {
                    continue;
                };
                let lower = ts.galley.job.text.to_lowercase();
                assert!(
                    !lower.contains("launch preview") && !lower.contains("refresh launch"),
                    "forbidden Launch Preview text found on tab {tab:?}: {:?}",
                    ts.galley.job.text
                );
            }
        }
    }

    #[test]
    fn w10_detail_installed_play_uses_live_focus_and_preserves_real_activation() {
        use super::super::super::focus::{Dir, Focus, Place};
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        ui::install_fonts(&ctx);
        paint::set_reduced_motion_ctx(&ctx, true);
        let model = sample_game_model(DetailTab::Activity);
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(720.0, 210.0));
        let button = Rect::from_min_size(pos2(30.0, 62.0), vec2(218.0, 48.0));
        let gear = Rect::from_min_size(pos2(602.0, 62.0), vec2(48.0, 48.0));
        let play_id = detail_play_id(model.app_id);
        let gear_id = detail_gear_id(model.app_id);
        let mut focus = Focus::default();
        focus.current = Some(gear_id);
        let mut frame = |time, dir, accept, events| {
            let mut hit = None;
            let mut out = ctx.run_ui(egui::RawInput {
                screen_rect: Some(screen), time: Some(time), events, ..Default::default()
            }, |ui| {
                focus.begin(ui, dir, accept);
                hit = Some(detail_primary_cta_button(ui, &mut focus, play_id, button, screen, &model, DetailPaintStyle::for_frame(ui, 1.0, None)));
                let _ = focus.item(ui, gear_id, gear, screen, Place::Page);
                focus.end(&[play_id], play_id);
            });
            textures.finish(&mut out);
            let hit = hit.unwrap();
            let fill = flatten_clipped_shapes(&out.shapes).iter().find_map(|shape| match shape {
                Shape::Rect(r) if r.rect == button && r.fill != Color32::TRANSPARENT => Some(r.fill),
                _ => None,
            });
            let mouse_clicked = hit.response.is_some_and(|r| r.clicked_by(egui::PointerButton::Primary));
            (fill, hit.focused, hit.activated, mouse_clicked, focus.current)
        };
        let neutral = (Some(DETAIL_PLAY_IDLE_FACE), false, false, false, Some(gear_id));
        let focused = (Some(SpPalette::PLAY_GREEN), true, false, false, Some(play_id));
        assert_eq!(frame(1.0, None, false, vec![egui::Event::PointerMoved(gear.center())]), neutral);
        assert_eq!(frame(1.02, Some(Dir::Left), false, vec![]), focused);
        assert_eq!(frame(1.04, None, true, vec![]), (Some(SpPalette::PLAY_GREEN), true, true, false, Some(play_id)));
        assert_eq!(frame(1.06, Some(Dir::Right), false, vec![]), neutral);
        assert_eq!(frame(1.70, None, false, vec![egui::Event::PointerMoved(button.center())]), focused);
        let pointer = |pressed| egui::Event::PointerButton {
            pos: button.center(), button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE,
        };
        assert_eq!(frame(1.72, None, false, vec![pointer(true)]), focused);
        assert_eq!(frame(1.76, None, false, vec![pointer(false)]), (Some(SpPalette::PLAY_GREEN), true, true, true, Some(play_id)));
    }

    #[test]
    fn w10_detail_play_face_does_not_recolor_downloads_resume_or_soundtracks() {
        use super::super::super::focus::Focus;
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        ui::install_fonts(&ctx);
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(400.0, 210.0));
        let button = Rect::from_min_size(pos2(30.0, 62.0), vec2(218.0, 48.0));
        for (mode, soundtrack, expected) in [
            (PrimaryCtaKind::Install, false, SpPalette::INSTALL_GRADIENT_START),
            (PrimaryCtaKind::Update, false, SpPalette::INSTALL_GRADIENT_START),
            (PrimaryCtaKind::Downloading { progress: 0.5, label: String::new() }, false, SpPalette::BLUE_8),
            (PrimaryCtaKind::Running { can_resume: true }, false, SpPalette::PLAY_GRADIENT_START),
            (PrimaryCtaKind::Play, true, SpPalette::GREYNEUTRAL_7),
        ] {
            let mut model = sample_game_model(DetailTab::Activity);
            model.is_soundtrack = soundtrack;
            model.primary_cta = mode;
            let mut focus = Focus::default();
            let mut out = ctx.run_ui(egui::RawInput {
                screen_rect: Some(screen), ..Default::default()
            }, |ui| {
                focus.begin(ui, None, false);
                let hit = detail_primary_cta_button(ui, &mut focus, Id::new("test-cta"), button, screen, &model, DetailPaintStyle::for_frame(ui, 1.0, None));
                assert!(!hit.focused && !hit.activated);
            });
            textures.finish(&mut out);
            let flat = flatten_clipped_shapes(&out.shapes);
            assert!(flat.iter().any(|shape| match shape {
                Shape::Rect(r) => r.rect == button && r.fill == expected,
                Shape::Mesh(m) => m.vertices.iter().any(|v| button.contains(v.pos) && v.color == expected),
                _ => false,
            }), "visual style changed for {:?}, soundtrack={soundtrack}", model.primary_cta);
            assert!(!flat.iter().any(|shape| matches!(shape,
                Shape::Rect(r) if r.rect == button && r.fill == DETAIL_PLAY_IDLE_FACE
            )));
        }
    }

    #[test]
    fn w07_inline_achievement_counts_never_invent_progress() {
        assert_eq!(inline_achievement_progress(2, 0), None);
        assert_eq!(inline_achievement_progress(0, 2), Some((0, 0.0)));
        assert_eq!(inline_achievement_progress(1, 2), Some((1, 0.5)));
        assert_eq!(inline_achievement_progress(10, 2), Some((2, 1.0)));
        assert_eq!(inline_achievement_progress(199, 200), Some((199, 0.995)));
        let (done, ratio) = inline_achievement_progress(usize::MAX - 1, usize::MAX).unwrap();
        assert_eq!(done, usize::MAX - 1);
        assert!(ratio < 1.0);
    }

    #[test]
    fn w52_achievement_card_counts_never_round_incomplete_to_full() {
        assert_eq!(detail_achievement_card_progress(17, 0), None);
        assert_eq!(detail_achievement_card_progress(0, 200), Some(("0 / 200 (0%)".into(), 0.0)));
        assert_eq!(detail_achievement_card_progress(199, 200), Some(("199 / 200 (99%)".into(), 0.995)));
        assert_eq!(detail_achievement_card_progress(200, 200), Some(("200 / 200 (100%)".into(), 1.0)));
        assert_eq!(detail_achievement_card_progress(201, 200), Some(("200 / 200 (100%)".into(), 1.0)));
        assert_eq!(detail_achievement_card_progress(1, 10_000).unwrap().0, "1 / 10000 (0%)");
        let (label, ratio) = detail_achievement_card_progress(usize::MAX - 1, usize::MAX).unwrap();
        assert_eq!(label, format!("{} / {} (99%)", usize::MAX - 1, usize::MAX));
        assert!(ratio < 1.0);
        for scale in [0.85, 1.0, 1.42, 1.5] {
            let width = 64.0 * scale;
            for minimum in [0.0, 8.0 * scale] {
                assert_eq!(achievement_fill_width(width, 1.0, minimum), width);
                assert_eq!(achievement_fill_width(width, 0.0, minimum), 0.0);
                assert!(achievement_fill_width(width, 0.0001, minimum) > 0.0);
                assert!(achievement_fill_width(width, 0.995, minimum) <= width - 1.0);
                assert!(achievement_fill_width(width, ratio, minimum) <= width - 1.0);
            }
        }
        assert_eq!(achievement_fill_width(1.0, 0.995, 8.0), 0.5);
    }

    #[test]
    fn w07_inline_progress_keeps_the_count_readable_at_compact_width() {
        assert_eq!(inline_progress_columns(24.1, 65.99, 1.0), None);
        assert_eq!(inline_progress_columns(24.1, 66.0, 1.0), Some((26.0, 32.0)));
        assert_eq!(inline_progress_columns(24.1, 160.0, 1.0), Some((26.0, 64.0)));
        assert_eq!(inline_progress_columns(35.5, 96.99, 1.5), None);
        assert_eq!(inline_progress_columns(35.5, 97.0, 1.5), Some((37.0, 48.0)));
        assert_eq!(inline_progress_columns(f32::NAN, 100.0, 1.0), None);
        assert_eq!(inline_progress_columns(25.0, 100.0, 0.0), None);
    }

    #[test]
    fn w07_detail_actions_paint_achievement_fill_only_when_it_fits() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        ui::install_fonts(&ctx);
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(400.0, 180.0));
        for (unlocked, total, width, is_soundtrack, expected) in [
            (1, 2, 120.0, false, Some(0.5)),
            (0, 2, 120.0, false, Some(0.0)),
            (8, 2, 120.0, false, Some(1.0)),
            (199, 200, 180.0, false, Some(0.995)),
            (200, 200, 180.0, false, Some(1.0)),
            (150, 200, 60.0, false, None),
            (5, 0, 120.0, false, None),
            (1, 2, 120.0, true, None),
        ] {
            let stats = Rect::from_min_size(pos2(32.0, 48.0), vec2(width, 48.0));
            let mut model = sample_game_model(DetailTab::Activity);
            model.cloud_status.clear();
            model.last_played.clear();
            model.play_time.clear();
            model.is_soundtrack = is_soundtrack;
            model.achievements_unlocked = unlocked;
            model.achievements_total = total;
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                paint_inline_metadata(ui.painter(), stats, &model, DetailPaintStyle::for_frame(ui, 1.0, None), None);
            });
            textures.finish(&mut out);
            let shapes = flatten_clipped_shapes(&out.shapes);
            let rectangles = |color| shapes.iter().filter_map(move |shape| match shape {
                Shape::Rect(r) if r.fill == color => Some(r.rect),
                _ => None,
            }).collect::<Vec<_>>();
            let tracks = rectangles(SpPalette::GREYNEUTRAL_8);
            let blue = rectangles(SpPalette::BLUE_8);
            let green = rectangles(SpPalette::PLAY_GREEN);
            assert_eq!(tracks.len(), expected.is_some() as usize);
            if total > 0 && !is_soundtrack {
                let count = format!("{}/{}", unlocked.min(total), total);
                assert!(shapes.iter().any(|shape| matches!(shape,
                    Shape::Text(text) if text.galley.text() == count.as_str())));
            }
            if let Some(frac) = expected {
                let track = tracks[0];
                assert!(stats.contains_rect(track));
                let fills = if frac == 1.0 { &green } else { &blue };
                assert_eq!(fills.len(), (frac > 0.0) as usize);
                if let [fill] = fills.as_slice() {
                    assert_eq!(fill.min, track.min);
                    if unlocked == 199 && total == 200 {
                        assert!(green.is_empty());
                        assert!(fill.width() <= track.width() - 0.99);
                        assert!((fill.width() - (track.width() * frac).min(track.width() - 1.0)).abs() < 0.001);
                    } else {
                        assert!((fill.width() - track.width() * frac).abs() < 0.001);
                    }
                }
            } else {
                assert!(blue.is_empty() && green.is_empty());
            }
        }
    }

    #[test]
    fn compatibility_badge_is_drawn_inside_clickable_game_info_pill() {
        let mut model = sample_game_model(DetailTab::Activity);
        model.app_id = u32::MAX - 9;
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let mut bp = BigPicture::default();
        paint::set_reduced_motion_ctx(&ctx, true);
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 720.0));
        let view = Rect::from_min_max(pos2(0.0, 40.0), pos2(1280.0, 680.0));
        let mut frame = |time, events| {
            let mut intent = None;
            let mut out = ctx.run_ui(egui::RawInput {
                screen_rect: Some(screen), time: Some(time), events, ..Default::default()
            }, |ui| {
                bp.focus.begin(ui, None, false);
                intent = draw_inner(&mut bp, ui, DetailDrawInput {
                    view, top: view.top(), scale: 1.0, lb: false, rb: false, start: false,
                    glyph_family: GlyphFamily::SteamDeck,
                    logo_anchor: None,
                    interface_high_contrast: None,
                    steam_launcher: false, standard_text_scale: false, steam_art: None, store_shots: Vec::new(), social: None, share: None, family: None, primary_scope: None, secondary_scope: None,
                }, &model).1;
            });
            textures.finish(&mut out);
            (flatten_clipped_shapes(&out.shapes), intent)
        };
        let (shapes, _) = frame(1.0, vec![]);
        let texts: Vec<_> = shapes.iter().filter_map(|shape| match shape {
            Shape::Text(text) => Some(text),
            _ => None,
        }).collect();
        let tab = texts.iter().find(|text| {
            text.galley.text() == DetailTab::GameInfo.label().to_uppercase()
        }).expect("Game Info tab label");
        let marks: Vec<_> = texts.iter().filter(|text| {
            text.galley.text() == icons::CHECK && (text.pos.y - tab.pos.y).abs() < 6.0
        }).collect();
        assert_eq!(marks.len(), 1, "exactly one compatibility mark on the tab strip");
        let mark = marks[0];
        assert!(mark.pos.x >= tab.pos.x + tab.galley.size().x);
        assert!(texts.iter().all(|text| !text.galley.text().contains(t!("Deck Verified"))));
        let click = mark.pos + mark.galley.size() * 0.5;
        let button = |pressed| egui::Event::PointerButton {
            pos: click, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE,
        };
        assert_eq!(frame(1.04, vec![egui::Event::PointerMoved(click), button(true)]).1, None);
        assert_eq!(frame(1.09, vec![button(false)]).1, Some(GameDetailAction::SelectTab(DetailTab::GameInfo)));

        let mut unknown = sample_game_model(DetailTab::Activity);
        unknown.compat_badge = DetailCompatBadge::Unknown;
        let (shapes, _) = run_detail_frame(&mut BigPicture::default(), &unknown, false, false, false, false);
        assert!(shapes.iter().all(|shape| !matches!(shape,
            Shape::Text(text) if text.galley.text() == icons::CHECK && (text.pos.y - tab.pos.y).abs() < 6.0
        )));
    }

    #[test]
    fn w52_detail_shoulder_intent_preserves_main_focus_and_old_painted_selection(){
        let screen=Rect::from_min_size(Pos2::ZERO,vec2(1920.0,1080.0));
        let view=Rect::from_min_max(pos2(0.0,72.0),pos2(1920.0,1008.0));
        for tab in DetailTab::ALL{
            for delta in [-1,1] {
                let ctx=egui::Context::default();
                let mut textures = crate::test_textures::FrameTextures::default();
                ui::install_fonts(&ctx);
                let mut bp=BigPicture::default();
                let mut model=sample_game_model(tab);
                model.friends_playing.clear();
                model.activities.clear();
                let play=detail_play_id(model.app_id);
                bp.focus.current=Some(play);
                let mut out=ctx.run_ui(egui::RawInput{screen_rect:Some(screen),..Default::default()},|ui|{
                    ui.set_clip_rect(view);
                    bp.focus.begin(ui,None,false);
                    let (_,action,_,painted)=draw_inner_observed(&mut bp,ui,DetailDrawInput{
                        view,top:view.top(),scale:1.42,lb:delta<0,rb:delta>0,start:false,
                        glyph_family:GlyphFamily::SteamDeck,logo_anchor:None,interface_high_contrast:Some(false),
                        steam_launcher:true,standard_text_scale:true,steam_art:None,store_shots:Vec::new(),
                        social:None,share:None,family:None,primary_scope:None,secondary_scope:None,
                    },&model,None,None,None,None,DetailNavView::default(),None);
                    assert_eq!(action,Some(GameDetailAction::SelectTab(tab.step(delta))));
                    assert!(painted,"old selected label, not the requested target, has actually painted");
                    assert_eq!(model.active_tab,tab);
                    assert_eq!(bp.focus.current,Some(play));
                });
                textures.finish(&mut out);
            }
        }
    }

    #[test]
    fn w52_detail_presented_stamp_rejects_same_frame_old_tab_and_old_visit(){
        let scope=Id::new("synthetic-detail-visit");
        let proof=PresentedDetailTab{viewport:egui::ViewportId::ROOT,frame:10,pass:20,visit:scope,
            selected:DetailTab::Activity,switching_to:None};
        assert!(proof.current(egui::ViewportId::ROOT,10,20,scope,DetailTab::Activity));
        assert!(!proof.current(egui::ViewportId::ROOT,10,21,scope,DetailTab::Activity));
        assert!(!proof.current(egui::ViewportId::ROOT,11,20,scope,DetailTab::Activity));
        assert!(!proof.current(egui::ViewportId::ROOT,10,20,scope,DetailTab::Community));
        assert!(!proof.current(egui::ViewportId::ROOT,10,20,Id::new("new-owner-visit"),DetailTab::Activity));
        let switching=PresentedDetailTab{switching_to:Some(DetailTab::Community),..proof};
        assert!(switching.current(egui::ViewportId::ROOT,10,20,scope,DetailTab::Community));
        assert!(switching.switching_to.is_some(),"transition is never a new selected paint");
        let next=PresentedDetailTab{selected:DetailTab::Community,switching_to:None,frame:11,pass:21,..proof};
        assert!(next.current(egui::ViewportId::ROOT,11,21,scope,DetailTab::Community));
    }

    #[test]
    fn w51_active_detail_tab_contact_does_not_follow_a_new_game_or_relayout() {
        use super::super::super::focus::Focus;
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        ctx.options_mut(|o| o.max_passes = 1.try_into().unwrap());
        ui::install_fonts(&ctx);
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 720.0));
        let tabs = DetailTab::ALL.map(|tab| SpTabItem {
            id: tab.id(), label: tab.label(), count: None, unread_dot: false,
        });
        let mut focus = Focus::default();
        let a = Id::new(("synthetic-detail", 1u64, 4u64, 10u32));
        let b = Id::new(("synthetic-detail", 1u64, 4u64, 11u32));
        for scale in [1.0, 1.42, 1.5] {
            let mut frame = |scope, offset: f32, inhibit, events| {
                let mut result = (None, Rect::NOTHING);
                let mut out = ctx.run_ui(egui::RawInput {
                    screen_rect: Some(screen), focused: true, events, ..Default::default()
                }, |ui| {
                    focus.begin(ui, None, false);
                    let strip = Rect::from_min_size(pos2(60.0, 280.0 + offset), vec2(960.0, 64.0 * scale));
                    let style = DetailPaintStyle::for_frame(ui, scale, Some(false));
                    let (intent,painted)=detail_tab_strip_observed(ui,&mut focus,strip,screen,&tabs,
                        0,GlyphFamily::Keyboard,style,None,
                        Some(DetailTabAdmission{scope:Some(scope),fresh_a:false,inhibit}));
                    assert!(painted,"the old actual selected tab remains painted even when a different pointer intent is accepted");
                    result.0=intent;
                    result.1 = ui.ctx().read_response(DetailTab::Community.id()).unwrap().interact_rect;
                    focus.end(&[DetailTab::Activity.id()], DetailTab::Activity.id());
                });
                textures.finish(&mut out);
                result
            };
            frame(a, 0.0, false, vec![]);
            let p = frame(a, 0.0, false, vec![]).1.center();
            let edge = |pressed| egui::Event::PointerButton {
                pos: p, pressed, button: egui::PointerButton::Primary, modifiers: egui::Modifiers::NONE,
            };
            assert_eq!(frame(a, 0.0, false, vec![egui::Event::PointerMoved(p), edge(true)]).0, None);
            assert_eq!(frame(b, 0.0, false, vec![edge(false)]).0, None);
            frame(b, 0.0, false, vec![]);
            assert_eq!(frame(b, 0.0, false, vec![edge(true)]).0, None);
            assert_eq!(frame(b, 2.0, false, vec![edge(false)]).0, None);
            frame(b, 0.0, false, vec![]);
            assert_eq!(frame(b, 0.0, false, vec![edge(true)]).0, None);
            assert_eq!(frame(b, 0.0, true, vec![edge(false)]).0, None);
            frame(b, 0.0, false, vec![]);
            assert_eq!(frame(b, 0.0, false, vec![edge(true)]).0, None);
            assert_eq!(frame(b, 0.0, false, vec![edge(false)]).0, Some(2));
        }
    }

    #[test]
    fn w51_active_detail_achievement_counts_keep_full_text_at_narrow_scale() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        ui::install_fonts(&ctx);
        let title = "Достижения и полная коллекция";
        let near = detail_achievement_card_progress(999998, 999999).unwrap().0;
        assert_eq!(near, "999998 / 999999 (99%)");
        let mut out = ctx.run_ui(Default::default(), |ui| {
            for summary in ["100000 / 999999 (10%)", near.as_str()] {
                for s in [1.0, 1.42, 1.5] {
                    let (a,b,stacked) = achievement_summary_galleys(ui.painter(), 180.0, s, title, summary);
                    assert!(stacked && !a.elided && !b.elided);
                    assert_eq!(a.text(), title);
                    assert_eq!(b.text(), summary);
                    assert!(a.size().x <= 180.0 - 28.0*s + 0.1);
                    assert!(b.size().x <= 180.0 - 28.0*s + 0.1);
                    let (_,_,stacked) = achievement_summary_galleys(ui.painter(), 1000.0, s, title, summary);
                    assert!(!stacked);
                }
            }
        });
        textures.finish(&mut out);
    }

    #[test]
    fn w52_m28j_achievement_detail_metadata_hidden_unlock_and_zoom_wrap() {
        let ctx = egui::Context::default();
        ui::install_fonts(&ctx);
        let base = "https://cdn.akamai.steamstatic.com/steamcommunity/public/images/apps/42/";
        let unlocked_raw = model::Achievement {
            name: "超长成就标题_VeryLongAchievementTitleWithoutSpaces_0123456789".repeat(2),
            description: "在单次流程中收集全部古代遗物并在不消耗治疗药水的情况下通关最终神殿。".repeat(2),
            icon: format!("{base}u.png"),
            icon_gray: format!("{base}g.png"),
            hidden: false,
            unlocked: true,
            unlock_time: 1_735_603_200,
            global_percent: 0.04,
        };
        let unlocked = DetailAchievementItem::from_cached(42, &unlocked_raw, true);
        assert_eq!(unlocked.unlock_time, Some(1_735_603_200));
        assert_eq!(unlocked.global_percent, Some(0.04));
        assert!(!unlocked.hidden);
        let status_online = achievement_item_status_text(&unlocked, true);
        assert!(status_online.contains(&ui::date(1_735_603_200)));
        assert!(status_online.contains("<0.1"));
        let status_offline = achievement_item_status_text(&unlocked, false);
        assert!(status_offline.contains(&ui::date(1_735_603_200)));
        assert!(!status_offline.contains("<0.1"));

        let hidden_raw = model::Achievement {
            name: "Secret Boss Name".into(),
            description: "Spoiler ending detail".into(),
            icon: format!("{base}secret.png"),
            icon_gray: format!("{base}secret_gray.png"),
            hidden: true,
            unlocked: false,
            unlock_time: 1_735_603_200,
            global_percent: 1.5,
        };
        let hidden = DetailAchievementItem::from_cached(42, &hidden_raw, true);
        assert!(hidden.hidden && !hidden.unlocked);
        assert!(hidden.icon.is_none());
        assert!(hidden.unlock_time.is_none());
        assert!(hidden.global_percent.is_none());
        assert_eq!(hidden.name, t!("Hidden achievement"));
        assert_eq!(hidden.description, t!("Details are revealed once unlocked."));
        let hidden_status = achievement_item_status_text(&hidden, true);
        assert!(hidden_status.contains(t!("Hidden")) && hidden_status.contains(t!("Locked")));
        assert!(!hidden_status.contains("1.5"));

        let mut out = ctx.run_ui(Default::default(), |ui| {
            for s in [1.0, 1.42, 1.5, 2.0] {
                for width in [180.0, 260.0, 480.0, 1100.0] {
                    for item in [&unlocked, &hidden] {
                        let layout = achievement_detail_row_layout(
                            ui.painter(),
                            width,
                            paint::row_height(SpMetrics::FIELD_ROW_HEIGHT, s),
                            item,
                            true,
                            item.icon.is_some(),
                            s,
                        );
                        assert!(!layout.title.elided, "scale {s} width {width}");
                        assert!(!layout.meta.elided, "scale {s} width {width}");
                        assert!(layout.title.size().x <= layout.text_width + 0.1);
                        assert!(layout.meta.size().x <= layout.text_width + 0.1);
                        assert!(layout.title.rows.iter().all(|r| r.rect().right() <= layout.text_width + 0.1));
                        assert!(layout.meta.rows.iter().all(|r| r.rect().right() <= layout.text_width + 0.1));
                        if let Some(desc) = &layout.description {
                            assert!(!desc.elided);
                            assert!(desc.size().x <= layout.text_width + 0.1);
                            assert!(desc.rows.iter().all(|r| r.rect().right() <= layout.text_width + 0.1));
                        }
                        assert!(layout.height >= layout.pad_y * 2.0 + layout.title.size().y + layout.meta.size().y);
                    }
                }
            }
        });
        crate::test_textures::finish_frame(&ctx, &mut out);
    }

    #[test]
    fn w52_m28j_achievement_states_expand_and_page_bottom_focus_reachable() {
        let ctx = egui::Context::default();
        ctx.options_mut(|o| o.max_passes = 1.try_into().unwrap());
        ui::install_fonts(&ctx);
        let view = Rect::from_min_size(Pos2::ZERO, vec2(480.0, 360.0));
        let area = Rect::from_min_size(pos2(20.0, 20.0), vec2(440.0, 1.0));

        // 1. No achievements state card renders positive height and registers focus stop.
        let mut empty_model = sample_game_model(DetailTab::YourStuff);
        empty_model.achievements_unlocked = 0;
        empty_model.achievements_total = 0;
        empty_model.achievements.clear();
        empty_model.dlc_count = 0;
        empty_model.has_media_page = false;
        let mut bp_empty = BigPicture::default();
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(view), ..Default::default() }, |ui| {
            bp_empty.focus.begin(ui, None, true);
            let (h, action, retry) = draw_your_stuff_tab(
                &mut bp_empty, ui, area, view, &empty_model, 1.5, false, None,
                DetailNavView { interactive: true, ..Default::default() }, &mut None,
            );
            assert!(h > 64.0 * 1.5);
            assert!(action.is_none() && retry.is_none());
            assert!(bp_empty.focus.exists(private_ui_id(("detail-achievement-empty-read", empty_model.app_id, bp_empty.page_focus_epoch)).with(0usize)));
        });
        crate::test_textures::finish_frame(&ctx, &mut out);

        // 2. Perfect game badge + 10 achievements: collapsed shows 6 + toggle, expanded shows all 10,
        // and the last row at the bottom of the page registers a reachable focus stop.
        let mut full_model = sample_game_model(DetailTab::YourStuff);
        full_model.achievements_unlocked = 10;
        full_model.achievements_total = 10;
        full_model.dlc_count = 0;
        full_model.has_media_page = false;
        full_model.achievements = (0..10).map(|i| DetailAchievementItem {
            name: format!("Achievement #{i} — Long Milestone Title"),
            description: format!("Complete trial {i} in record time."),
            unlocked: true,
            hidden: false,
            unlock_time: Some(1_735_603_200 + i as u64 * 86_400),
            global_percent: Some(12.5 + i as f32),
            icon: None,
        }).collect();
        assert!(detail_achievement_perfect_badge(10, 10).is_some());
        assert!(detail_achievement_perfect_badge(9, 10).is_none());
        assert!(detail_achievement_perfect_badge(0, 0).is_none());

        let mut bp = BigPicture::default();
        let toggle_id = Id::unique(("bp-steam-detail-ach-expand", full_model.app_id));
        let mut collapsed_h = 0.0;
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(view), ..Default::default() }, |ui| {
            bp.focus.begin(ui, None, true);
            let (h, _, _) = draw_your_stuff_tab(
                &mut bp, ui, area, view, &full_model, 1.5, false, None,
                DetailNavView { interactive: true, ..Default::default() }, &mut None,
            );
            collapsed_h = h;
            assert!(bp.focus.exists(toggle_id), "expand toggle must be registered when > 6 achievements");
            let last_collapsed = private_ui_id(("detail-achievement-read", full_model.app_id, bp.page_focus_epoch, 5usize, &full_model.achievements[5].name)).with(0usize);
            assert!(bp.focus.exists(last_collapsed), "row 5 must register a passive read stop");
            let row_9 = private_ui_id(("detail-achievement-read", full_model.app_id, bp.page_focus_epoch, 9usize, &full_model.achievements[9].name)).with(0usize);
            assert!(!bp.focus.exists(row_9), "row 9 must not render while collapsed");
        });
        crate::test_textures::finish_frame(&ctx, &mut out);

        // Expand for this app/epoch and verify all 10 rows render and the page-bottom row is focus-reachable.
        set_detail_achievements_expanded(&ctx, full_model.app_id, bp.page_focus_epoch, true);
        let mut expanded_h = 0.0;
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(view), ..Default::default() }, |ui| {
            bp.focus.begin(ui, None, true);
            let (h, _, _) = draw_your_stuff_tab(
                &mut bp, ui, area, view, &full_model, 1.5, false, None,
                DetailNavView { interactive: true, ..Default::default() }, &mut None,
            );
            expanded_h = h;
            assert!(bp.focus.exists(toggle_id));
            let row_9 = private_ui_id(("detail-achievement-read", full_model.app_id, bp.page_focus_epoch, 9usize, &full_model.achievements[9].name)).with(0usize);
            assert!(bp.focus.exists(row_9), "last expanded achievement row at page bottom must be focus-reachable");
        });
        crate::test_textures::finish_frame(&ctx, &mut out);
        assert!(expanded_h > collapsed_h + 100.0, "expanding must increase content height");

        // Navigating to a new page_focus_epoch automatically resets expansion state.
        assert!(!detail_achievements_expanded(&ctx, full_model.app_id, bp.page_focus_epoch + 1));
        assert!(!detail_achievements_expanded(&ctx, full_model.app_id + 1, bp.page_focus_epoch));
    }


    #[test]
    fn w53_m33x_achievement_reveal_follows_real_expand_collapse_paint() {
        use super::super::super::focus::{Dir, Place, Scroller};
        use egui::{Event, Modifiers, PointerButton, TouchDeviceId, TouchId, TouchPhase};

        for (scale, chinese) in [(1.0, false), (1.42, true), (1.5, false)] {
            let ctx = egui::Context::default();
            ctx.options_mut(|o| o.max_passes = 1.try_into().unwrap());
            ui::install_fonts(&ctx);
            paint::set_reduced_motion_ctx(&ctx, true);
            let mut textures = crate::test_textures::FrameTextures::default();
            let mut bp = BigPicture::default();
            let screen = Rect::from_min_size(Pos2::ZERO, vec2(1184.0, 704.0));
            let view = Rect::from_min_max(pos2(0.0, 48.0), pos2(1184.0, 656.0));
            let mut model = sample_game_model(DetailTab::YourStuff);
            model.achievements_unlocked = 4;
            model.achievements_total = 12;
            model.dlc_count = 0;
            model.has_media_page = false;
            model.achievements = (0..12).map(|i| DetailAchievementItem {
                name: if chinese { format!("长成就名称与说明 {i}") } else { format!("Long achievement text and rule {i}") },
                description: if chinese {
                    "在单次挑战中收集遗物，再原路返回，确认没有丢失目标。".repeat(14)
                } else {
                    "Collect the remaining samples without losing the first checkpoint. ".repeat(16)
                },
                unlocked: i < 4, hidden: false, unlock_time: None, global_percent: None, icon: None,
            }).collect();
            let app = model.app_id;
            let epoch = bp.page_focus_epoch;
            let toggle = detail_achievement_toggle_id(app);
            let read_stop = |index: usize| private_ui_id(("detail-achievement-read", app, epoch,
                index, &model.achievements[index].name)).with(0usize);
            let first_new = read_stop(6);
            let sub = |pos, down| vec![
                Event::PointerMoved(pos),
                Event::PointerButton { pos, button: PointerButton::Primary, pressed: down, modifiers: Modifiers::NONE },
                Event::Touch { device_id: TouchDeviceId(1), id: TouchId(1), pos,
                    phase: if down { TouchPhase::Start } else { TouchPhase::End }, force: None },
            ];
            let mut sc = Scroller::default();
            let mut step = |bp: &mut BigPicture, sc: &mut Scroller, model: &GameDetailModel,
                dir: Option<Dir>, a: bool, events: Vec<Event>, stick: f32|
            {
                let mut observation = None;
                let mut out = ctx.run_ui(egui::RawInput {
                    screen_rect: Some(screen), focused: true, events, ..Default::default()
                }, |ui| {
                    ui.set_clip_rect(view);
                    bp.recording_fresh_a = a;
                    bp.focus.begin(ui, dir, a);
                    let painted_scroll = sc.pos;
                    let visit = private_ui_id(("m33x-achievement-fixture", model.app_id,
                        bp.page_focus_epoch, model.active_tab));
                    let (height, action, aux, _) = draw_inner_observed(bp, ui, DetailDrawInput {
                        view, top: view.top() - painted_scroll, scale,
                        lb: false, rb: false, start: false, glyph_family: GlyphFamily::SteamDeck,
                        logo_anchor: None, interface_high_contrast: Some(false), steam_launcher: true,
                        standard_text_scale: false, steam_art: None, store_shots: vec![], social: None,
                        share: None, family: None, primary_scope: None, secondary_scope: None,
                    }, model, None, None, None, None, DetailNavView {
                        interactive: true, tab_scope: Some(visit),
                        achievement_stick_scrolling: stick != 0.0, ..Default::default()
                    }, None);
                    let reveal = detail_reveal(&ctx, &Page::Game(model.app_id), bp.page_focus_epoch);
                    let focus = bp.focus.focused();
                    sc.target += stick;
                    if let (true, Some(g), Some(id), Some((rect, Place::Page))) =
                        (bp.focus.moved, reveal, bp.focus.current, focus)
                    {
                        g.reveal(sc, id, rect);
                    }
                    sc.clamp(height, view.height());
                    sc.pos = sc.target; // deterministically settle the real host target between paints
                    let toggle_paint = ui.ctx().read_response(toggle).map(|hit| hit.rect);
                    observation = Some((height, reveal, focus.map(|(r, _)| r), toggle_paint,
                        bp.focus.moved, action.is_none() && aux.is_none()));
                });
                textures.finish(&mut out);
                let (height, reveal, focus, toggle_paint, moved, no_action) = observation.unwrap();
                assert!(no_action, "gesture must not leave the Detail body");
                (height, reveal.unwrap().body, focus, toggle_paint, moved)
            };
            let expanded = |bp: &BigPicture| detail_achievements_expanded(&ctx, app, bp.page_focus_epoch);
            let bottom = |sc: &mut Scroller, height: f32| {
                sc.pos = (height - view.height()).max(0.0);
                sc.target = sc.pos;
            };

            bp.focus.current = Some(read_stop(5));
            let (short, _, _, _, _) = step(&mut bp, &mut sc, &model, None, false, vec![], 0.0);
            bottom(&mut sc, short);
            step(&mut bp, &mut sc, &model, None, false, vec![], 0.0);
            for _ in 0..24 {
                if bp.focus.current == Some(toggle) { break; }
                step(&mut bp, &mut sc, &model, Some(Dir::Down), false, vec![], 0.0);
            }
            assert_eq!(bp.focus.current, Some(toggle), "D-pad reaches painted Show more at {scale}");
            let (_, body, _, r, _) = step(&mut bp, &mut sc, &model, None, false, vec![], 0.0);
            assert!(body.contains_rect(r.expect("collapsed toggle presented")));
            let before = sc.pos;
            let (during, _, _, _, moved) = step(&mut bp, &mut sc, &model, None, true, vec![], 0.0);
            assert!(expanded(&bp), "fresh A expands the actual face");
            assert!((during - short).abs() < 0.1, "activation paint still uses the short lane");
            assert!(!moved && (sc.pos - before).abs() < 0.01, "old rectangle must not drive a reveal");
            assert!(!bp.focus.exists(first_new));

            let (long, _, _, _, _) = step(&mut bp, &mut sc, &model, None, true, vec![], 0.0);
            assert!(expanded(&bp) && long > short + view.height(), "old A cannot collapse");
            assert_eq!(bp.focus.current, Some(first_new), "next real paint anchors the first new row");
            let (_, body, focused, _, _) = step(&mut bp, &mut sc, &model, None, false, vec![], 0.0);
            assert!(body.contains_rect(focused.unwrap()), "reading stop above footer and below pinned tabs");

            bottom(&mut sc, long);
            let (_, body, _, r, _) = step(&mut bp, &mut sc, &model, None, false, vec![], 0.0);
            let show_less = r.expect("expanded toggle at bottom");
            assert!(body.contains_rect(show_less));
            step(&mut bp, &mut sc, &model, None, false, sub(show_less.center(), true), 0.0);
            assert!(expanded(&bp), "touch down cannot collapse");
            step(&mut bp, &mut sc, &model, None, false, sub(show_less.center(), false), 0.0);
            assert!(!expanded(&bp), "actual Show less release collapses");
            step(&mut bp, &mut sc, &model, None, false, vec![], 0.0);
            let (_, body, _, r, _) = step(&mut bp, &mut sc, &model, None, false, vec![], 0.0);
            let show_more = r.expect("collapsed toggle revealed");
            assert!(body.contains_rect(show_more));
            assert_eq!(bp.focus.current, Some(toggle));
            assert!(!bp.focus.exists(first_new));

            // A touch begun on this face cannot survive a real other-tab
            // paint, not even when it releases at the same old coordinates.
            let mut elsewhere = model.clone();
            elsewhere.active_tab = DetailTab::Community;
            step(&mut bp, &mut sc, &model, None, false, sub(show_more.center(), true), 0.0);
            step(&mut bp, &mut sc, &elsewhere, None, false, vec![], 0.0);
            bottom(&mut sc, short);
            step(&mut bp, &mut sc, &model, None, false, sub(show_more.center(), false), 0.0);
            assert!(!expanded(&bp), "release from a retired paint must not expand");
            let (_, _, _, r, _) = step(&mut bp, &mut sc, &model, None, false, vec![], 0.0);
            let point = r.expect("fresh collapsed face").center();
            step(&mut bp, &mut sc, &model, None, false, sub(point, true), 0.0);
            step(&mut bp, &mut sc, &model, None, false, sub(point, false), 0.0);
            assert!(expanded(&bp), "a new touch still expands");

            if scale == 1.0 {
                let before = sc.pos;
                let (_, _, _, _, moved) = step(&mut bp, &mut sc, &model, None, false, vec![], 18.0);
                assert!(!moved);
                assert!((sc.pos - before - 18.0).abs() < 0.01, "manual stick owns the new scroll");
                step(&mut bp, &mut sc, &model, None, false, vec![], 0.0);
                assert_ne!(bp.focus.current, Some(first_new), "abandoned anchor cannot reappear");
            } else if chinese {
                step(&mut bp, &mut sc, &elsewhere, None, false, vec![], 0.0);
                step(&mut bp, &mut sc, &model, None, false, vec![], 0.0);
                assert_ne!(bp.focus.current, Some(first_new), "tab roundtrip expires the anchor");
            } else {
                bp.page_focus_epoch = epoch.wrapping_add(1);
                let mut another = model.clone();
                another.app_id += 1;
                step(&mut bp, &mut sc, &another, None, false, vec![], 0.0);
                assert!(!detail_achievements_expanded(&ctx, another.app_id, bp.page_focus_epoch));
                assert_ne!(bp.focus.current, Some(first_new), "another game/visit cannot inherit the anchor");
            }
        }
    }

    #[test]
    fn m34n_achievement_public_index_rejects_ambiguous_and_secret_rows() {
        let row = |name: &str, description: &str, hidden| DetailAchievementItem {
            name: name.into(), description: description.into(),
            unlocked: false, hidden, unlock_time: None, global_percent: None, icon: None,
        };
        let mut rows = vec![row("same", "first", false), row("same", "second", false),
            row("same", "second", false), row("secret", "not disclosed", true), row("", "", false)];
        let index = achievement_public_index(&rows);
        assert_eq!(index.get(&("same", "first")), Some(&Some(0)));
        assert_eq!(index.get(&("same", "second")), Some(&None));
        assert!(!index.contains_key(&("secret", "not disclosed")));
        assert!(!index.contains_key(&("", "")));
        drop(index);
        rows.swap(0, 1);
        assert_eq!(achievement_public_index(&rows).get(&("same", "first")), Some(&Some(1)));
        rows[1].hidden = true;
        assert!(!achievement_public_index(&rows).contains_key(&("same", "first")));
    }

    #[test]
    fn m34n_achievement_live_reorder_follows_visible_passive_slice() {
        use super::super::super::focus::{Dir, Place, Scroller};
        for (scale, chinese, expanded, start) in
            [(1.0, false, false, 1usize), (1.42, true, true, 4usize), (1.5, false, false, 4usize)]
        {
            let lang = if chinese { i18n::Lang::SimplifiedChinese } else { i18n::Lang::English };
            crate::builtin::with_language(lang, || {
                let ctx = egui::Context::default();
                ctx.options_mut(|o| o.max_passes = 1.try_into().unwrap());
                ui::install_fonts(&ctx);
                paint::set_reduced_motion_ctx(&ctx, true);
                let mut textures = crate::test_textures::FrameTextures::default();
                let mut bp = BigPicture::default();
                let mut sc = Scroller::default();
                let width = if chinese { 1360.0 } else { 960.0 };
                let screen = Rect::from_min_size(Pos2::ZERO, vec2(width, 704.0));
                let view = Rect::from_min_max(pos2(0.0, 48.0), pos2(width, 656.0));
                let scale_pref = if chinese { ViewScalePreference::Auto { restore: 1.3 } }
                    else { ViewScalePreference::Manual(scale) };
                let mut model = sample_game_model(DetailTab::YourStuff);
                model.achievements_unlocked = 1;
                model.achievements_total = 8;
                model.dlc_count = 0;
                let title = if chinese { "同名成就" } else { "Same name" };
                model.achievements = (0..8).map(|i| DetailAchievementItem {
                    name: title.into(),
                    description: format!("{i} {}", if chinese {
                        "收集所有样本并返回检查点。".repeat(56)
                    } else {
                        "Collect the remaining samples without losing the first checkpoint. ".repeat(24)
                    }),
                    unlocked: i == 0, hidden: false, unlock_time: None, global_percent: None, icon: None,
                }).collect();
                let app = model.app_id;
                let epoch = bp.page_focus_epoch;
                let scope = DetailNavScope { owner: 101, epoch: 7, app, visit: epoch,
                    arrived: 4, tab: DetailTab::YourStuff, language: lang.steam_name() };
                let visit = private_ui_id(("m34n-achievement-live", scope));
                set_detail_achievements_expanded(&ctx, app, epoch, expanded);
                let id_at = |items: &[DetailAchievementItem], index| achievement_read_row_id(
                    app, epoch, Some((scope, visit)), index, &items[index], true,
                    achievement_read_list_generation(items)).with(1usize);
                let source = id_at(&model.achievements, start);
                let first_slice = achievement_read_row_id(app, epoch, Some((scope, visit)), start,
                    &model.achievements[start], true, achievement_read_list_generation(&model.achievements)).with(0usize);
                let read_key = achievement_read_reorder_key(&ctx);
                let direction = std::cell::Cell::new(None::<Dir>);
                let mut frame = |bp: &mut BigPicture, sc: &mut Scroller, model: &GameDetailModel,
                    scope: DetailNavScope, interactive: bool, press: bool, stick: f32| {
                    let mut observation = None;
                    let mut out = ctx.run_ui(egui::RawInput {
                        screen_rect: Some(screen), focused: true, ..Default::default()
                    }, |ui| {
                        ui.set_clip_rect(view);
                        bp.recording_fresh_a = press;
                        bp.focus.begin(ui, direction.take(), press);
                        let read = AchievementView {
                            read: AchievementRead::Ready, keep_summary: true, retry: None,
                            show_rarity: true, hidden_locked_count: 0,
                            disclosed_total: Some(model.achievements.len()),
                        };
                        let (height, action, aux, _) = draw_inner_observed(bp, ui, DetailDrawInput {
                            view, top: view.top() - sc.pos, scale, lb: false, rb: false, start: false,
                            glyph_family: GlyphFamily::SteamDeck, logo_anchor: None,
                            interface_high_contrast: Some(false), steam_launcher: true,
                            standard_text_scale: false, steam_art: None, store_shots: vec![], social: None,
                            share: None, family: None, primary_scope: None, secondary_scope: None,
                        }, model, None, None, Some(read), None, DetailNavView {
                            interactive, tab_scope: Some(visit), scope: Some(scope),
                            achievement_scope: Some((scope, true)),
                            expanded_achievements: Some(&model.achievements),
                            achievement_stick_scrolling: stick != 0.0, ..Default::default()
                        }, Some(scale_pref));
                        let g = detail_reveal(&ctx, &Page::Game(model.app_id), bp.page_focus_epoch);
                        let focused = bp.focus.focused().map(|(r, _)| r);
                        let moved = bp.focus.moved;
                        let id = bp.focus.current;
                        sc.target += stick;
                        if let (true, Some(g), Some(id), Some((rect, Place::Page))) =
                            (moved, g, id, bp.focus.focused()) {
                            g.reveal(sc, id, rect);
                        }
                        sc.clamp(height, view.height());
                        sc.pos = sc.target;
                        observation = Some((g, focused, id, moved, action.is_none() && aux.is_none()));
                    });
                    textures.finish(&mut out);
                    let result = observation.unwrap();
                    assert!(result.4, "passive reading must not produce a page action");
                    result
                };

                let other = start + 1;
                bp.focus.current = Some(first_slice);
                let (g, r, _, _, _) = frame(&mut bp, &mut sc, &model, scope, true, false, 0.0);
                let g = g.expect("real native body geometry");
                g.reveal(&mut sc, first_slice, r.expect("actual first slice"));
                sc.pos = sc.target;
                frame(&mut bp, &mut sc, &model, scope, true, false, 0.0);
                direction.set(Some(Dir::Down));
                let (_, _, id, _, _) = frame(&mut bp, &mut sc, &model, scope, true, false, 0.0);
                assert_eq!(id, Some(source), "D-pad enters the actual second reading slice");
                let (g, r, id, _, _) = frame(&mut bp, &mut sc, &model, scope, true, false, 0.0);
                assert_eq!(id, Some(source));
                assert!(g.unwrap().body.contains_rect(r.unwrap()), "source slice fully presented");
                assert!(ctx.data(|d| d.get_temp::<DetailAchievementReadPaint>(read_key)).is_some());
                // The newer unlock is first, pushing the stationary public
                // item down one row, as ordered_disclosed_achievements does.
                let mut newly_unlocked = model.achievements.remove(7);
                newly_unlocked.unlocked = true;
                newly_unlocked.unlock_time = Some(50);
                model.achievements.insert(0, newly_unlocked);
                model.achievements_unlocked += 1;
                let target = id_at(&model.achievements, other);
                let (_, _, id, moved, _) = frame(&mut bp, &mut sc, &model, scope, true, true, 0.0);
                assert_eq!(id, Some(target), "same public description, not same-name neighboring row");
                assert!(moved, "distant row requires a real body reveal");
                let (g, r, id, _, _) = frame(&mut bp, &mut sc, &model, scope, true, false, 0.0);
                assert_eq!(id, Some(target));
                assert!(g.unwrap().body.contains_rect(r.unwrap()), "new slice fully presented");

                // A live second reorder during manual scrolling keeps the
                // passive identity but cannot take over the user's viewport.
                let before = sc.pos;
                let mut second_unlock = model.achievements.remove(7);
                second_unlock.unlocked = true;
                second_unlock.unlock_time = Some(100);
                model.achievements.insert(0, second_unlock);
                model.achievements_unlocked += 1;
                let moved_index = other + 1;
                let (_, _, id, moved, _) = frame(&mut bp, &mut sc, &model, scope, true, false, 12.0);
                if moved_index < DETAIL_ACHIEVEMENT_PREVIEW_LIMIT || expanded {
                    assert_eq!(id, Some(id_at(&model.achievements, moved_index)));
                } else {
                    // It left the preview. The old focus is not restored to a
                    // guessed row and normal navigation reconciliation owns it.
                    assert_eq!(id, Some(target));
                    assert!(!bp.focus.exists(target));
                }
                assert!(!moved);
                assert!((sc.pos - before - 12.0).abs() < 0.1);
                assert!(ctx.data(|d| d.get_temp::<DetailAchievementReadPaint>(read_key)).is_none());

                // Re-establish a fully presented read before every retirement
                // negative so they cannot pass merely because no anchor existed.
                for retirement in 0..4 {
                    let index = 2usize;
                    let old_id = id_at(&model.achievements, index);
                    bp.focus.current = Some(old_id);
                    let (g, r, _, _, _) = frame(&mut bp, &mut sc, &model, scope, true, false, 0.0);
                    g.unwrap().reveal(&mut sc, old_id, r.unwrap());
                    sc.pos = sc.target;
                    frame(&mut bp, &mut sc, &model, scope, true, false, 0.0);
                    assert!(ctx.data(|d| d.get_temp::<DetailAchievementReadPaint>(read_key)).is_some());
                    let mut new_model = model.clone();
                    new_model.achievements.swap(index, index + 1);
                    let mut changed_scope = scope;
                    let interactive = retirement != 0;
                    if retirement == 1 {
                        changed_scope.language = if chinese { "english" } else { "schinese" };
                    } else if retirement == 2 {
                        new_model.app_id += 1;
                        changed_scope.app = new_model.app_id;
                    } else if retirement == 3 {
                        new_model.active_tab = DetailTab::Community;
                        changed_scope.tab = DetailTab::Community;
                    }
                    let (_, _, id, moved, _) = frame(&mut bp, &mut sc, &new_model, changed_scope,
                        interactive, false, 0.0);
                    let new_id = achievement_read_row_id(new_model.app_id, epoch,
                        Some((changed_scope, visit)), index + 1, &new_model.achievements[index + 1],
                        true, achievement_read_list_generation(&new_model.achievements)).with(1usize);
                    assert_ne!(id, Some(new_id));
                    assert!(!moved);
                    // The re-entry frame may not resurrect the unconsumed prior
                    // anchor after covered / other-tab / other identity paint.
                    let (_, _, id, moved, _) = frame(&mut bp, &mut sc, &new_model,
                        changed_scope, interactive, false, 0.0);
                    assert_ne!(id, Some(new_id));
                    assert!(!moved);
                }

                // A prior unique public item becoming ambiguous at the same
                // numeric index must not keep the old usable focus ID.
                let index = 2usize;
                let clean = id_at(&model.achievements, index);
                bp.focus.current = Some(clean);
                let (g, r, _, _, _) = frame(&mut bp, &mut sc, &model, scope, true, false, 0.0);
                g.unwrap().reveal(&mut sc, clean, r.unwrap());
                sc.pos = sc.target;
                frame(&mut bp, &mut sc, &model, scope, true, false, 0.0);
                assert!(ctx.data(|d| d.get_temp::<DetailAchievementReadPaint>(read_key)).is_some());
                model.achievements[3].description = model.achievements[index].description.clone();
                let (_, _, _, moved, _) = frame(&mut bp, &mut sc, &model, scope, true, true, 0.0);
                assert!(!bp.focus.exists(clean) && !moved);
                assert!(ctx.data(|d| d.get_temp::<DetailAchievementReadPaint>(read_key)).is_none());

                // Re-establish a different real visible read slice; hiding it
                // or taking the row out of the list cannot restore it.
                let source_index = 1usize;
                let read_id = id_at(&model.achievements, source_index);
                bp.focus.current = Some(read_id);
                let (g, r, _, _, _) = frame(&mut bp, &mut sc, &model, scope, true, false, 0.0);
                g.unwrap().reveal(&mut sc, read_id, r.unwrap());
                sc.pos = sc.target;
                frame(&mut bp, &mut sc, &model, scope, true, false, 0.0);
                // Retired row absent from the newly projected public list.
                model.achievements.remove(source_index);
                let (_, _, _, moved, _) = frame(&mut bp, &mut sc, &model, scope, true, true, 0.0);
                assert!(!bp.focus.exists(read_id) && !moved);
                assert!(ctx.data(|d| d.get_temp::<DetailAchievementReadPaint>(read_key)).is_none());
            });
        }
    }

    #[test]
    fn w53_m33x_achievement_ready_brush_scissors_full_uv_for_fractional_row_edges() {
        use egui::load::{LoadError, SizeHint, SizedTexture, TextureLoadResult, TextureLoader, TexturePoll};
        use std::sync::{Arc, Mutex, atomic::{AtomicU8, Ordering}};

        struct Artwork {
            state: AtomicU8,
            unlocked: SizedTexture,
            locked: SizedTexture,
            calls: Mutex<Vec<String>>,
        }
        impl TextureLoader for Artwork {
            fn id(&self) -> &str { "m33x-offline-achievement-artwork" }
            fn load(&self, _: &egui::Context, uri: &str, _: egui::TextureOptions, _: SizeHint) -> TextureLoadResult {
                if !uri.starts_with("https://cdn.akamai.steamstatic.com/steamcommunity/public/images/apps/42/m33x-") {
                    return Err(LoadError::NotSupported);
                }
                self.calls.lock().unwrap().push(uri.to_owned());
                match self.state.load(Ordering::Relaxed) {
                    0 => Ok(TexturePoll::Pending { size: None }),
                    1 => Ok(TexturePoll::Ready { texture: if uri.contains("m33x-gray") { self.locked } else { self.unlocked } }),
                    _ => Err(LoadError::Loading("HTTP 404 Not Found".into())),
                }
            }
            fn forget(&self, _: &str) {}
            fn forget_all(&self) {}
            fn byte_size(&self) -> usize { 0 }
        }
        let ctx = egui::Context::default();
        ctx.options_mut(|o| o.max_passes = 1.try_into().unwrap());
        ui::install_fonts(&ctx);
        let mut textures = crate::test_textures::FrameTextures::default();
        let (color, gray) = (Color32::from_rgb(40, 180, 240), Color32::from_gray(124));
        let dimensions = [48, 24];
        let upload = |name, ink| ctx.load_texture(name, egui::ColorImage::filled(dimensions, ink),
            egui::TextureOptions::LINEAR);
        let unlocked_tex = upload("m33x-ready-colored", color);
        let locked_tex = upload("m33x-ready-gray", gray);
        let size = vec2(48.0, 24.0);
        let loader = Arc::new(Artwork {
            state: AtomicU8::new(0), unlocked: SizedTexture::new(unlocked_tex.id(), size),
            locked: SizedTexture::new(locked_tex.id(), size), calls: Mutex::new(Vec::new()),
        });
        ctx.add_texture_loader(loader.clone());
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(345.0, 830.0));
        let raw = model::Achievement {
            name: "超长成就标题 Long bilingual objective".repeat(3),
            description: "将进度移到顶部或底部，仍保留可见图像。 Narrow layout should keep the whole crop. ".repeat(5),
            icon: "https://cdn.akamai.steamstatic.com/steamcommunity/public/images/apps/42/m33x-colored.png".into(),
            icon_gray: "https://cdn.akamai.steamstatic.com/steamcommunity/public/images/apps/42/m33x-gray.png".into(),
            hidden: false, unlocked: true, unlock_time: 1_735_603_200, global_percent: 64.0,
        };
        let unlocked = DetailAchievementItem::from_cached(42, &raw, true);
        let locked = DetailAchievementItem::from_cached(42, &model::Achievement { unlocked: false, ..raw.clone() }, true);
        let hidden = DetailAchievementItem::from_cached(42, &model::Achievement {
            unlocked: false, hidden: true, ..raw
        }, true);
        assert_eq!(unlocked.icon.as_deref(), Some(raw_icon_for_test(false)));
        assert_eq!(locked.icon.as_deref(), Some(raw_icon_for_test(true)));
        assert!(hidden.icon.is_none());

        for scale in [1.0, 1.42, 1.5] {
            for (mode, state, edge, item, request, ready) in [
                ("cold-top", 0, 0, &unlocked, Some(false), None),
                ("ready-top", 1, 0, &unlocked, Some(false), Some((unlocked_tex.id(), color))),
                ("ready-bottom", 1, 1, &locked, Some(true), Some((locked_tex.id(), gray))),
                ("body-disjoint", 1, 2, &unlocked, None, None),
                ("ancestor-disjoint", 1, 3, &unlocked, None, None),
                ("missing", 2, 0, &unlocked, Some(false), None),
                ("hidden", 1, 4, &hidden, None, None),
            ] {
                loader.state.store(state, Ordering::Relaxed);
                loader.calls.lock().unwrap().clear();
                let mut expected_art = Rect::NOTHING;
                let mut expected_clip = Rect::NOTHING;
                let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                    let origin = pos2(20.0, 42.0);
                    let (width, min_h) = (252.0, paint::row_height(SpMetrics::FIELD_ROW_HEIGHT, scale));
                    let layout = achievement_detail_row_layout(ui.painter(), width, min_h, item, true,
                        item.icon.is_some(), scale);
                    expected_art = Rect::from_min_size(
                        pos2(origin.x + layout.pad_x, origin.y + (layout.height - layout.art_side) * 0.5),
                        egui::Vec2::splat(layout.art_side),
                    );
                    let mut body = screen;
                    let mut ancestor = screen;
                    match edge {
                        0 => body.min.y = expected_art.top() + 0.75,
                        1 => {
                            body.max.y = expected_art.bottom() - 0.75;
                            ancestor.min.x = expected_art.left() + 1.25;
                        }
                        2 => body.max.y = expected_art.top() - 0.25,
                        3 => ancestor.max.x = expected_art.left() - 0.25,
                        _ => {}
                    }
                    ui.set_clip_rect(ancestor);
                    expected_clip = body.intersect(ancestor).intersect(expected_art);
                    draw_achievement_detail_row(ui, origin, width, min_h, body, item, true, scale);
                });
                textures.with_frame(&mut out, |atlas, out| {
                    let calls = loader.calls.lock().unwrap();
                    match request {
                        Some(gray) => {
                            assert_eq!(calls.len(), 1, "{mode} at {scale}");
                            assert!(calls[0].starts_with(raw_icon_for_test(gray)), "source provenance");
                        }
                        None => assert!(calls.is_empty(), "{mode} must not request an image"),
                    }
                    let rects: Vec<_> = out.shapes.iter().filter_map(|c| match &c.shape {
                        egui::Shape::Rect(r) => r.brush.as_ref().filter(|b|
                            b.fill_texture_id == unlocked_tex.id() || b.fill_texture_id == locked_tex.id())
                            .map(|b| (r, b, c.clip_rect)),
                        _ => None,
                    }).collect();
                    let prims = ctx.tessellate(out.shapes.clone(), out.pixels_per_point);
                    let meshes: Vec<_> = prims.iter().filter_map(|p| match &p.primitive {
                        egui::epaint::Primitive::Mesh(m) if m.texture_id == unlocked_tex.id()
                            || m.texture_id == locked_tex.id() => Some((m, p.clip_rect)),
                        _ => None,
                    }).collect();
                    if let Some((id, ink)) = ready {
                        assert_eq!(rects.len(), 1, "{mode} at {scale}");
                        let (r, brush, clip) = rects[0];
                        assert!((r.rect.min - expected_art.min).length() < 0.01);
                        assert!((r.rect.max - expected_art.max).length() < 0.01);
                        assert_eq!(brush.fill_texture_id, id);
                        assert!((brush.uv.min - pos2(0.25, 0.0)).length() < 0.0001);
                        assert!((brush.uv.max - pos2(0.75, 1.0)).length() < 0.0001);
                        assert!((clip.min - expected_clip.min).length() < 0.01);
                        assert!((clip.max - expected_clip.max).length() < 0.01);
                        assert!(clip.is_positive() && !clip.contains_rect(r.rect));
                        assert!(meshes.iter().any(|(m, c)| m.texture_id == id
                            && m.calc_bounds().intersect(*c).is_positive()
                            && expected_clip.expand(0.01).contains_rect(*c)));
                        let image = atlas.image(id).expect("real synthetic upload");
                        assert_eq!(image.size, dimensions);
                        assert!(image.pixels.iter().all(|p| *p == ink));
                    } else {
                        assert!(rects.is_empty() && meshes.is_empty(), "{mode} painted false artwork");
                    }
                });
            }
        }
    }

    fn raw_icon_for_test(gray: bool) -> &'static str {
        if gray {
            "https://cdn.akamai.steamstatic.com/steamcommunity/public/images/apps/42/m33x-gray.png"
        } else {
            "https://cdn.akamai.steamstatic.com/steamcommunity/public/images/apps/42/m33x-colored.png"
        }
    }

    #[test]
    fn lb_rb_cycles_official_four_detail_tabs() {
        assert_eq!(
            DetailTab::ALL,
            [
                DetailTab::Activity,
                DetailTab::YourStuff,
                DetailTab::Community,
                DetailTab::GameInfo,
            ]
        );
        assert_eq!(DetailTab::Activity.step(1), DetailTab::YourStuff);
        assert_eq!(DetailTab::YourStuff.step(1), DetailTab::Community);
        assert_eq!(DetailTab::Community.step(1), DetailTab::GameInfo);
        assert_eq!(DetailTab::GameInfo.step(1), DetailTab::Activity);
        assert_eq!(DetailTab::Activity.step(-1), DetailTab::GameInfo);
        assert_eq!(DetailTab::GameInfo.step(-1), DetailTab::Community);

        for (i, tab) in DetailTab::ALL.iter().enumerate() {
            assert_eq!(tab.index(), i);
            assert_eq!(DetailTab::from_index(i), *tab);
            assert!(!tab.label().is_empty());
        }

        let model = sample_game_model(DetailTab::Activity);
        let mut bp_rb = BigPicture::default();
        let (_, rb_act) = run_detail_frame(&mut bp_rb, &model, false, true, false, false);
        assert_eq!(rb_act, Some(GameDetailAction::SelectTab(DetailTab::YourStuff)));

        let mut bp_lb = BigPicture::default();
        let (_, lb_act) = run_detail_frame(&mut bp_lb, &model, true, false, false, false);
        assert_eq!(lb_act, Some(GameDetailAction::SelectTab(DetailTab::GameInfo)));
    }

    #[test]
    fn w34_detail_soundtrack_secondary_requires_same_visible_fresh_action() {
        use super::super::super::focus::Dir;
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        ctx.options_mut(|o| o.max_passes = 1.try_into().unwrap());
        ui::install_fonts(&ctx);
        paint::set_reduced_motion_ctx(&ctx, true);
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 720.0));
        let view = Rect::from_min_max(pos2(0.0, 40.0), pos2(1280.0, 680.0));
        let mut model = sample_soundtrack_model(DetailTab::Activity, true);
        let star = detail_favorite_id(model.app_id);
        let gear = detail_gear_id(model.app_id);
        let mut bp = BigPicture::default();
        bp.focus.current = Some(star);
        // Explicit synthetic owner/login/visit tickets exercise the real
        // secondary gesture, never the unscoped primary fixture bypass.
        let before = private_ui_id(("w34-detail-test", 7_u64, 41_u64, model.app_id, 1_u64));
        let later = private_ui_id(("w34-detail-test", 7_u64, 42_u64, model.app_id, 2_u64));
        let mut frame = |bp: &mut BigPicture, model: &GameDetailModel, scope: Option<Id>,
                         scroll: f32, dir: Option<Dir>, press: bool, events: Vec<egui::Event>| {
            let mut action = None;
            let mut out = ctx.run_ui(egui::RawInput {
                screen_rect: Some(screen), focused: true, events, ..Default::default()
            }, |ui| {
                ui.set_clip_rect(view);
                // The production page host converts wheel/page scroll to top;
                // replicate that scroller state, keeping the real focus item.
                let page = bp.scroller("page");
                page.pos = scroll;
                page.target = scroll;
                bp.recording_fresh_a = press && dir.is_none();
                bp.focus.begin(ui, dir, press);
                let (_, intent) = draw_inner(bp, ui, DetailDrawInput {
                    view, top: view.top() - scroll, scale: 1.0,
                    lb: false, rb: false, start: false, glyph_family: GlyphFamily::SteamDeck,
                    logo_anchor: None, interface_high_contrast: Some(false),
                    steam_launcher: true, standard_text_scale: true, steam_art: None,
                    store_shots: Vec::new(), social: None, share: None, family: None,
                    primary_scope: None, secondary_scope: scope,
                }, model);
                action = intent;
                assert!(bp.focus.exists(star), "clipped star keeps real focus geometry for reveal");
            });
            textures.finish(&mut out);
            (action, bp.focus.current, bp.focus.moved, bp.focus.focused().map(|(rect, _)| rect))
        };
        let first = frame(&mut bp, &model, Some(before), 0.0, None, false, vec![]);
        assert_eq!(first.0, None);
        assert_eq!(first.1, Some(star));
        assert!(view.contains_rect(first.3.expect("visible real star")));
        // Simulate manual page scrolling while the star remains the owner.
        let wheel = egui::Event::MouseWheel { unit: egui::MouseWheelUnit::Point,
            delta: vec2(0.0, -900.0), phase: egui::TouchPhase::Move,
            source: egui::MouseWheelSource::Unknown, modifiers: egui::Modifiers::NONE };
        let hidden = frame(&mut bp, &model, Some(before), 900.0, None, false, vec![wheel]);
        assert_eq!(hidden.0, None);
        assert_eq!(hidden.1, Some(star));
        assert!(!hidden.3.expect("registered offscreen star").intersect(view).is_positive());
        let reveal = frame(&mut bp, &model, Some(before), 900.0, None, true, vec![]);
        assert_eq!(reveal.0, None, "offscreen A is only a reveal, not a toggle");
        assert_eq!(reveal.1, Some(star));
        assert!(reveal.2, "focus requests the production scroll reveal");
        assert!(model.favorite);
        // Re-entering/changed geometry with A cannot reuse the old view.
        assert_eq!(frame(&mut bp, &model, Some(before), 0.0, None, true, vec![]).0, None);
        assert_eq!(frame(&mut bp, &model, Some(before), 0.0, None, false, vec![]).0, None);
        let fresh = frame(&mut bp, &model, Some(before), 0.0, None, true, vec![]);
        assert_eq!(fresh.0, Some(GameDetailAction::ToggleFavorite));
        // Only the actual emitted intent may update this synthetic model.
        model.favorite = !model.favorite;
        assert!(!model.favorite);
        // A new favorite value retires the previous action binding.
        assert_eq!(frame(&mut bp, &model, Some(before), 0.0, None, true, vec![]).0, None);

        // Direction+A cannot open the adjacent Gear; a later fresh A in its
        // settled target remains valid, including after the favorite change.
        let direction = frame(&mut bp, &model, Some(before), 0.0, Some(Dir::Right), true, vec![]);
        assert_eq!(direction.1, Some(gear));
        assert_eq!(direction.0, None);
        assert_eq!(frame(&mut bp, &model, Some(before), 0.0, None, false, vec![]).0, None);
        assert_eq!(frame(&mut bp, &model, Some(before), 0.0, None, true, vec![]).0,
            Some(GameDetailAction::OpenGearMenu));
        let moved_back = frame(&mut bp, &model, Some(before), 0.0, Some(Dir::Left), false, vec![]);
        assert_eq!(moved_back.1, Some(star));
        let at = moved_back.3.expect("actual star rect").center();
        let pointer = |pressed| egui::Event::PointerButton { pos: at,
            button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE };
        assert_eq!(frame(&mut bp, &model, Some(before), 0.0, None, false,
            vec![egui::Event::PointerMoved(at), pointer(true)]).0, None);
        assert_eq!(frame(&mut bp, &model, Some(later), 0.0, None, false, vec![]).0, None);
        assert_eq!(frame(&mut bp, &model, Some(later), 0.0, None, false, vec![pointer(false)]).0,
            None, "old-login pointer release cannot mutate the new view");
        assert!(!model.favorite);
        // Retire the old ticket and re-arm only from a new fully visible frame.
        assert_eq!(frame(&mut bp, &model, None, 0.0, None, true, vec![]).0, None);
        assert_eq!(frame(&mut bp, &model, Some(later), 0.0, None, true, vec![]).0, None);
        assert_eq!(frame(&mut bp, &model, Some(later), 0.0, None, false, vec![]).0, None);
        assert_eq!(frame(&mut bp, &model, Some(later), 0.0, None, true, vec![]).0,
            Some(GameDetailAction::ToggleFavorite));
        // A fresh pointer gesture on the same current, settled action is
        // still legal; it cannot be mistaken for an old controller A.
        assert_eq!(frame(&mut bp, &model, Some(later), 0.0, None, false,
            vec![egui::Event::PointerMoved(at), pointer(true)]).0, None);
        assert_eq!(frame(&mut bp, &model, Some(later), 0.0, None, false, vec![pointer(false)]).0,
            Some(GameDetailAction::ToggleFavorite));
    }

    #[test]
    fn w52_detail_unmatched_download_has_one_destination_and_no_phase() {
        let command = t!("View Downloads");
        let mut model = sample_game_model(DetailTab::Activity);
        model.primary_cta = PrimaryCtaKind::Status { label: command.into(), icon: icons::DOWNLOAD };
        assert_eq!(detail_transfer_copy(&model), None);
        let (icon, label, _, gauge) = resolve_primary_cta(&model);
        assert_eq!(icon, Some(icons::DOWNLOAD));
        assert_eq!(label, command.to_uppercase());
        assert_eq!(gauge, None);
    }

    #[test]
    fn w52_detail_operation_row_retires_old_focus_and_measurements_in_the_full_view() {
        use super::super::super::screens::synthetic_detail_operation_scope;
        let app = 42;
        let other = 43;
        // Use the same context, focus stack and live row registration for every
        // transition. New/per-stage contexts would hide stale hits or paint.
        for scale in [1.0, 1.42, 1.5] {
            let ctx = egui::Context::default();
            let mut textures = crate::test_textures::FrameTextures::default();
            ctx.options_mut(|o| o.max_passes = 1.try_into().unwrap());
            ui::install_fonts(&ctx);
            paint::set_reduced_motion_ctx(&ctx, true);
            let view = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0));
            let mut bp = BigPicture::default();
            let download = format!("{} · Downloading 91%", t!("View Downloads"));
            let verify = format!("{} · Vérification des fichiers de l’installation en cours 13%", t!("View Downloads"));
            let mut frame = |id: AppId, stage: u8, online: bool, cta: PrimaryCtaKind, actionable: bool,
                             measured: Option<f32>, focused: Id, press: bool, expect_stop: bool| {
                let mut model = sample_game_model(DetailTab::Activity);
                model.app_id = id;
                model.primary_cta = cta;
                model.exit_problem = (stage == 8).then(|| "Exit failed (current instance)".into());
                model.cloud_syncing = stage == 3 && online;
                model.cloud_requires_attention = model.cloud_syncing || !online;
                model.cloud_status = if !online { t!("Offline") } else { "" }.into();
                let key = Id::new(("w52-detail-full-flow", id, online, stage));
                let play = detail_play_id(id);
                let stop = detail_stop_id(id);
                let mut result = None;
                bp.focus.current = Some(focused);
                let mut out = ctx.run_ui(egui::RawInput {
                    screen_rect: Some(view), focused: true, ..Default::default()
                }, |ui| {
                    bp.recording_fresh_a = press;
                    bp.focus.begin(ui, None, press);
                    let style = DetailPaintStyle::for_frame(ui, scale, Some(false));
                    let prepared = detail_paint_model(ui, &model, view, style, true, bp.focus.current, false, None);
                    assert_eq!(prepared.cta.3, measured);
                    assert!(!prepared.facts.iter().any(|fact| fact.cloud && fact.progress.is_some()));
                    assert_eq!(prepared.facts.iter().any(|fact| fact.value == "Exit failed (current instance)"), stage == 8);
                    if stage == 8 {
                        assert_eq!(prepared.cta.1, t!("Resume").to_uppercase());
                    }
                    let (_, actual) = draw_inner(&mut bp, ui, DetailDrawInput {
                        view, top: 0.0, scale, lb: false, rb: false, start: false, glyph_family: GlyphFamily::SteamDeck,
                        logo_anchor: None, interface_high_contrast: Some(false),
                        steam_launcher: true, standard_text_scale: false, steam_art: None,
                        store_shots: Vec::new(), social: None, share: None, family: None,
                        primary_scope: Some(synthetic_detail_operation_scope(key, actionable)), secondary_scope: Some(key),
                    }, &model);
                    result = actual;
                    assert_eq!(bp.focus.exists(stop), expect_stop);
                    assert_eq!(bp.focus.exists(play), actionable);
                    if !actionable { assert_ne!(bp.focus.current, Some(play)); }
                    if matches!(stage, 6 | 10 | 13) {
                        assert_ne!(bp.focus.current, Some(stop));
                        assert!(bp.focus.current.is_some_and(|focus| bp.focus.exists(focus)));
                        assert_eq!(action_row_footer_select(&bp, ui.ctx(), id), Some(true),
                            "Select belongs to the visible fallback, not the retired Stop");
                        bp.focus.current = Some(stop);
                        assert_eq!(action_row_footer_select(&bp, ui.ctx(), id), Some(false));
                    }
                    if id == other {
                        assert!(!bp.focus.exists(detail_play_id(app)) && !bp.focus.exists(detail_stop_id(app)));
                    }
                });
                textures.finish(&mut out);
                // A phase presentation never borrows the previous fraction.
                if let Some((_, expected)) = detail_transfer_copy(&model).and_then(|(_, phase)| phase.rsplit_once(' ')) {
                    assert!(out.shapes.iter().any(|s| matches!(&s.shape, egui::Shape::Text(t) if t.galley.job.text == expected)));
                }
                result
            };
            let play = detail_play_id(app);
            let stop = detail_stop_id(app);
            assert_eq!(frame(app, 1, true, PrimaryCtaKind::Downloading { progress: 0.91, label: download },
                true, Some(0.91), play, false, false), None);
            assert_eq!(frame(app, 2, true, PrimaryCtaKind::Downloading { progress: 0.13, label: verify },
                true, Some(0.13), play, true, false), None, "old transfer press cannot act on Verify");
            assert_eq!(frame(app, 3, true, PrimaryCtaKind::Status { label: t!("Syncing Steam Cloud…").into(), icon: icons::CLOUD_CHECK },
                false, None, play, true, false), None);
            assert_eq!(frame(app, 4, false, PrimaryCtaKind::Play, true, None, play, true, false), None);
            assert_eq!(frame(app, 5, true, PrimaryCtaKind::Running { can_resume: true },
                true, None, stop, false, true), None);
            assert_eq!(frame(app, 6, true, PrimaryCtaKind::Exiting { label: t!("Exiting game...").into() },
                false, None, stop, true, false), None, "retired Stop must not turn into another command");
            assert_eq!(frame(other, 7, false, PrimaryCtaKind::Play, true, None, detail_play_id(other), true, false),
                None, "first paint after a game change cannot launch");
            assert_eq!(frame(app, 8, true, PrimaryCtaKind::Running { can_resume: true },
                true, None, play, true, true), None, "current failure restores Resume but cannot spend an old press");
            assert_eq!(frame(app, 9, true, PrimaryCtaKind::Running { can_resume: true },
                true, None, play, true, true), None, "new same-AppID instance must repaint before accepting Resume");
            assert_eq!(frame(app, 9, true, PrimaryCtaKind::Running { can_resume: true },
                true, None, play, true, true), Some(GameDetailAction::PrimaryCta), "fresh input after repaint resumes once");
            assert_eq!(frame(app, 10, true, PrimaryCtaKind::Exiting { label: t!("Exiting game...").into() },
                false, None, stop, true, false), None, "second Closing has no Stop or Resume");
            assert_eq!(frame(app, 11, true, PrimaryCtaKind::Status { label: "Verification fixture".into(), icon: icons::INFO },
                false, None, play, true, false), None, "ended instance reveals inert Verify, not a control");
            assert_eq!(frame(app, 12, true, PrimaryCtaKind::Play,
                true, None, play, true, false), None, "first idle frame may not launch");
            assert_eq!(frame(app, 13, true, PrimaryCtaKind::Play,
                true, None, stop, true, false), None, "a stale Stop focus cannot trigger Play");
        }
    }


    #[test]
    fn w34_detail_game_secondary_controls_reveal_before_dispatch() {
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 720.0));
        let view = Rect::from_min_max(pos2(0.0, 40.0), pos2(1280.0, 680.0));
        let mut model = sample_game_model(DetailTab::Activity);
        model.primary_cta = PrimaryCtaKind::Running { can_resume: false };
        let scope = private_ui_id(("w34-running-fixture", 7_u64, 41_u64, model.app_id, 1_u64));
        for (id, expected) in [
            (detail_stop_id(model.app_id), GameDetailAction::StopRunning),
            (detail_controller_id(model.app_id), GameDetailAction::OpenController),
            (detail_gear_id(model.app_id), GameDetailAction::OpenGearMenu),
        ] {
            let ctx = egui::Context::default();
            let mut textures = crate::test_textures::FrameTextures::default();
            ctx.options_mut(|o| o.max_passes = 1.try_into().unwrap());
            ui::install_fonts(&ctx);
            paint::set_reduced_motion_ctx(&ctx, true);
            let mut bp = BigPicture::default();
            bp.focus.current = Some(id);
            let mut frame = |scroll: f32, press: bool| {
                let mut action = None;
                let mut out = ctx.run_ui(egui::RawInput {
                    screen_rect: Some(screen), focused: true, ..Default::default()
                }, |ui| {
                    ui.set_clip_rect(view);
                    bp.recording_fresh_a = press;
                    bp.focus.begin(ui, None, press);
                    let (_, intent) = draw_inner(&mut bp, ui, DetailDrawInput {
                        view, top: view.top() - scroll, scale: 1.0,
                        lb: false, rb: false, start: false, glyph_family: GlyphFamily::SteamDeck,
                        logo_anchor: None, interface_high_contrast: Some(false),
                        steam_launcher: true, standard_text_scale: false, steam_art: None,
                        store_shots: Vec::new(), social: None, share: None, family: None,
                        primary_scope: None, secondary_scope: Some(scope),
                    }, &model);
                    action = intent;
                    assert!(bp.focus.exists(id));
                });
                textures.finish(&mut out);
                (action, bp.focus.moved, bp.focus.current)
            };
            assert_eq!(frame(0.0, false).0, None);
            let hidden = frame(900.0, true);
            assert_eq!(hidden.0, None);
            assert!(hidden.1, "offscreen A moves only the reveal for {expected:?}");
            assert_eq!(hidden.2, Some(id));
            assert_eq!(frame(0.0, true).0, None);
            assert_eq!(frame(0.0, false).0, None);
            assert_eq!(frame(0.0, true).0, Some(expected));
        }
    }

    #[test]
    fn w45_soundtrack_detail_notice_fails_closed_without_current_selection_access() {
        use SoundtrackDetailNotice as Notice;
        for tab in [DetailTab::Activity, DetailTab::YourStuff] {
            let mut model = sample_soundtrack_model(tab, false);
            assert_eq!(Notice::for_model(&model, false, true), Some(Notice::DownloadInSteam));
            assert_eq!(Notice::for_model(&model, true, false), Some(Notice::DownloadInSteam));
            assert_eq!(resolve_primary_cta(&model).1, t!("Store Page").to_uppercase());
            model.primary_cta = PrimaryCtaKind::SoundtrackBrowse { downloaded: true };
            assert_eq!(resolve_primary_cta(&model).1, t!("Browse files").to_uppercase());
            assert_eq!(Notice::for_model(&model, false, true), Some(Notice::PlaybackUnavailable));
            assert_eq!(Notice::for_model(&model, true, true), Some(Notice::SelectTrack { pad: true }));
            assert_eq!(Notice::for_model(&model, true, false), Some(Notice::SelectTrack { pad: false }));
            model.primary_cta = PrimaryCtaKind::Play;
            assert_eq!(Notice::for_model(&model, true, true), Some(Notice::PlaybackUnavailable));
            model.is_soundtrack = false;
            assert_eq!(Notice::for_model(&model, true, true), None);
        }
    }

    #[test]
    fn w45_soundtrack_detail_notice_wraps_at_zoom_and_remains_passive() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let view = Rect::from_min_size(Pos2::ZERO, vec2(300.0, 700.0));
        let mut out = ctx.run_ui(
            egui::RawInput { screen_rect: Some(view), ..Default::default() },
            |ui| {
                let text = "A synthetic local track can be highlighted in the list. ".repeat(12);
                let main = Rect::from_min_size(pos2(20.0, 30.0), vec2(250.0, 520.0));
                let narrow = Rect::from_min_size(main.min, vec2(132.0, main.height()));
                let h_wide = paint_detail_soundtrack_notice(ui.painter(), main, view, &text, 1.5);
                let h_narrow = paint_detail_soundtrack_notice(ui.painter(), narrow, view, &text, 1.5);
                assert!(h_narrow > h_wide && h_wide > 76.0 * 1.5);

                let mut bp = BigPicture::default();
                let model = sample_soundtrack_model(DetailTab::Activity, true);
                bp.focus.begin(ui, None, true);
                let (h, action) = draw_activity_tab_observed(
                    &mut bp, ui, main, view, &model, 1.5, false, false, None, None, true,
                    DetailNavView { soundtrack: Some(SoundtrackDetailNotice::SelectTrack { pad: true }),
                        ..Default::default() },
                    &mut None,
                );
                assert!(h >= 88.0 * 1.5);
                assert!(action.is_none(), "A on explanatory text cannot dispatch anything");
                let (_, next, retry) = draw_your_stuff_tab(
                    &mut bp, ui, main, view, &model, 1.5, false, None,
                    DetailNavView { soundtrack: Some(SoundtrackDetailNotice::SelectTrack { pad: true }),
                        ..Default::default() },
                    &mut None,
                );
                assert!(next.is_none() && retry.is_none());
            },
        );
        textures.finish(&mut out);
    }

    #[test]
    fn soundtrack_detail_never_exposes_play_uninstall_compat_or_controller() {
        let view = Rect::from_min_max(pos2(0.0, 40.0), pos2(1280.0, 680.0));
        let layout = compute_detail_hero_layout(view, view.top(), 40.0, true, true, 1.0);
        assert!(layout.stop_btn_rect.is_none(), "soundtrack must never show Stop button");
        assert!(layout.icon_btn_rects[0].is_some(), "soundtrack must have Favorite icon square");
        assert!(layout.icon_btn_rects[1].is_some(), "soundtrack must have Gear icon square");
        assert!(layout.icon_btn_rects[2].is_none(), "soundtrack must never expose 3rd icon square");

        for downloaded in [true, false] {
            for tab in DetailTab::ALL {
                let mut model = sample_soundtrack_model(tab, downloaded);
                // Even if an upstream caller passes a non-soundtrack CTA, the soundtrack guard must override it.
                if !downloaded && tab == DetailTab::GameInfo {
                    model.primary_cta = PrimaryCtaKind::Play;
                }
                let mut bp = BigPicture::default();
                let (shapes, action) = run_detail_frame(&mut bp, &model, false, false, false, false);
                assert!(action.is_none(), "passive soundtrack notice is not an action");
                let (icon, actual_cta, kind, progress) = resolve_primary_cta(&model);
                assert_eq!(icon, Some(if downloaded { icons::FOLDER } else { icons::STORE }));
                assert!(matches!(kind, SpButtonKind::Neutral) && progress.is_none());
                assert_eq!(actual_cta, if downloaded { t!("Browse files") } else { t!("Store Page") }.to_uppercase());

                assert!(bp.focus.exists(detail_play_id(model.app_id)));
                assert!(bp.focus.exists(detail_favorite_id(model.app_id)));
                assert!(bp.focus.exists(detail_gear_id(model.app_id)));
                assert!(!bp.focus.exists(detail_controller_id(model.app_id)));
                assert!(!bp.focus.exists(detail_info_id(model.app_id)));
                assert!(!bp.focus.exists(detail_stop_id(model.app_id)));

                let mut saw_expected_cta = false;
                let mut saw_notice = false;
                let inert_caption = SoundtrackDetailNotice::for_model(&model, false, false)
                    .expect("soundtrack has a read-only explanation").caption();
                let expected_cta = if downloaded {
                    t!("Browse files").to_lowercase()
                } else {
                    t!("Store Page").to_lowercase()
                };
                for shape in &shapes {
                    let Shape::Text(ts) = shape else {
                        continue;
                    };
                    let lower = ts.galley.job.text.to_lowercase();
                    if lower == expected_cta {
                        saw_expected_cta = true;
                    }
                    // The actual resolved, non-interactive sentence
                    // says "playback unavailable", not a Play control.
                    // Exempt only this exact known notice; retain every
                    // forbidden action check for all other painted text.
                    if ts.galley.job.text == inert_caption {
                        saw_notice = true;
                        continue;
                    }
                    for forbidden in [
                        "play",
                        "install",
                        "uninstall",
                        "controller",
                        "compatibility",
                        "properties",
                        "launch preview",
                    ] {
                        assert!(
                            !lower.contains(forbidden),
                            "soundtrack tab {tab:?} (downloaded={downloaded}) must NEVER expose {forbidden:?}, found {:?}",
                            ts.galley.job.text
                        );
                    }
                }
                assert!(
                    saw_expected_cta,
                    "soundtrack tab {tab:?} (downloaded={downloaded}) must render {expected_cta:?}"
                );
                if matches!(tab, DetailTab::Activity | DetailTab::YourStuff) {
                    assert!(saw_notice, "soundtrack still paints the real read-only availability notice");
                }
            }
        }
    }

    #[test]
    fn w94_b2_detail_idle_play_face_and_stock_headings_align_to_steamos_goldens() {
        // Idle Play CTA matches sp.css:277:3014 / library.detail.manage-focus.layout.json Node 32.
        assert_eq!(DETAIL_PLAY_IDLE_FACE, Color32::from_rgba_unmultiplied_const(220, 222, 223, 43));

        // Native Community & Game Info stock headings use 18px medium #ffffff (not uppercase 12px).
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        ui::install_fonts(&ctx);
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0));
        let area = Rect::from_min_size(pos2(54.0, 780.0), vec2(1812.0, 1.0));
        let model = sample_game_model(DetailTab::GameInfo);
        let mut bp = BigPicture::default();
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            bp.focus.begin(ui, None, false);
            let _ = draw_game_info_tab(&mut bp, ui, area, screen, &model, 1.42, true, None);
        });
        textures.finish(&mut out);
        let shapes = flatten_clipped_shapes(&out.shapes);
        assert!(shapes.iter().any(|sh| matches!(sh, Shape::Text(ts)
            if ts.galley.job.text == t!("Compatibility")
                && ts.galley.job.sections.first().is_some_and(|s| s.format.color == SpPalette::HIGH_EMPHASIS))));
    }

    fn w52_friend_overflow_scope() -> FriendOverflowScope {
        FriendOverflowScope {
            nav: DetailNavScope { owner: 10, epoch: 20, app: 30, visit: 40,
                arrived: 50, tab: DetailTab::Activity, language: "english" },
            tab_binding: Id::new("synthetic-friend-overflow-tab"),
        }
    }

    fn w52_friend_overflow_fixture() -> Re5Social {
        let friend = |steam_id, name: String| Re5Friend {
            steam_id, name, avatar: None, recent_minutes: 0,
        };
        Re5Social {
            previous: (101..125).map(|id| friend(id, format!("Synthetic member {id} {}", "long name ".repeat(5)))).collect(),
            wishlist: vec![friend(101, "Same synthetic member".into()), friend(201, "Wishlist member".into())],
            ..Default::default()
        }
    }

    #[test]
    fn w52_friend_overflow_scope_members_back_and_group_are_independent() {
        use FriendOverflowGroup::{Previous, Wishlist};
        let scope = w52_friend_overflow_scope();
        let social = w52_friend_overflow_fixture();
        let view = Rect::from_min_size(Pos2::ZERO, vec2(200.0, 320.0));
        let members = friend_overflow_members(&social.previous).unwrap();
        assert_eq!(friend_band_shown(members.len(), 73.0, 1.0), 0, "cap=1 is only the overflow count");
        assert_ne!(friend_overflow_member_id(scope, Previous, 101),
            friend_overflow_member_id(scope, Wishlist, 101));
        let mut state = FriendOverflowState::default();
        state.observe(Some(scope), 10, &social, None);
        assert_eq!(state.toggle(Previous, members.clone()), Some(101));
        let focused = Some(friend_overflow_member_id(scope, Previous, 124));
        state.painted = Some((10, view));
        for nav in [
            DetailNavScope { owner: 11, ..scope.nav },
            DetailNavScope { epoch: 21, ..scope.nav },
            DetailNavScope { app: 31, ..scope.nav },
            DetailNavScope { visit: 41, ..scope.nav },
            DetailNavScope { arrived: 51, ..scope.nav },
            DetailNavScope { tab: DetailTab::YourStuff, ..scope.nav },
        ] {
            assert!(state.clone().consume_back(FriendOverflowScope { nav, ..scope }, 11,
                view, focused, Some(&members)).is_none());
        }
        assert!(state.clone().consume_back(scope, 12, view, focused, Some(&members)).is_none());
        assert!(state.clone().consume_back(scope, 11, view, Some(friend_overflow_member_id(scope, Wishlist, 101)),
            Some(&members)).is_none());
        assert!(state.clone().consume_back(scope, 11, view, focused, Some(&members[..5])).is_none());
        assert!(matches!(state.consume_back(scope, 11, view, focused, Some(&members)),
            Some(FriendOverflowBack::Collapsed(row)) if row == Previous.origin(scope.nav.app)));
        assert!(matches!(state.consume_back(scope, 11, view, Some(Previous.origin(scope.nav.app)), None),
            Some(FriendOverflowBack::Duplicate)));
        assert!(state.consume_back(scope, 12, view, focused, None).is_none());
        assert_eq!(state.toggle(Wishlist, friend_overflow_members(&social.wishlist).unwrap()), Some(101));
        assert_eq!(state.open.as_ref().unwrap().group, Wishlist);
        let mut changed = w52_friend_overflow_fixture();
        changed.wishlist.swap(0, 1);
        state.observe(Some(scope), 12, &changed,
            Some(friend_overflow_member_id(scope, Wishlist, 201)));
        assert!(state.open.is_none());
        assert_eq!(state.restore, Some(Wishlist));
        state.observe(None, 13, &social, None);
        assert!(state.open.is_none() && state.scope.is_none() && state.restore.is_none());
        let mut invalid = w52_friend_overflow_fixture();
        invalid.wishlist[1].steam_id = invalid.wishlist[0].steam_id;
        assert!(friend_overflow_members(&invalid.wishlist).is_none());
        invalid.wishlist[1].steam_id = 0;
        assert!(friend_overflow_members(&invalid.wishlist).is_none());
    }

    #[test]
    fn w52_friend_overflow_cap_one_native_a_long_list_and_back_restore() {
        use FriendOverflowGroup::{Previous, Wishlist};
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        ctx.options_mut(|options| options.max_passes = 1.try_into().unwrap());
        ui::install_fonts(&ctx);
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(200.0, 320.0));
        let scope = w52_friend_overflow_scope();
        let social = w52_friend_overflow_fixture();
        let nav = DetailNavView { scope: Some(scope.nav), tab_scope: Some(scope.tab_binding),
            interactive: true, ..Default::default() };
        let origin = Previous.origin(scope.nav.app);
        let mut bp = BigPicture::default();
        bp.focus.current = Some(origin);
        let frame = |bp: &mut BigPicture, textures: &mut crate::test_textures::FrameTextures, top: f32, press: bool| {
            let mut height = 0.0;
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), focused: true,
                ..Default::default() }, |ui| {
                bp.recording_fresh_a = press;
                bp.focus.begin(ui, None, press);
                height = re5_history_groups_observed(bp, ui,
                    Rect::from_min_size(pos2(15.0, top), vec2(170.0, 1.0)), screen,
                    scope.nav.app, &social, false, 1.0, nav);
            });
            textures.finish(&mut out);
            height
        };
        let closed = frame(&mut bp, &mut textures, 20.0, false);
        assert!(bp.focus.exists(origin));
        assert!(!bp.focus.exists(friend_overflow_member_id(scope, Previous, 101)));
        let opened = frame(&mut bp, &mut textures, 20.0, true);
        assert!(opened > closed + 20.0 * 64.0);
        assert_eq!(bp.focus.current, Some(friend_overflow_member_id(scope, Previous, 101)));
        let last = friend_overflow_member_id(scope, Previous, 124);
        assert!(bp.focus.exists(last), "long offscreen members remain reachable by page focus");
        assert!(!bp.focus.exists(friend_overflow_member_id(scope, Wishlist, 201)));
        bp.focus.current = Some(last);
        let scrolled_top = screen.bottom() - opened - 10.0;
        frame(&mut bp, &mut textures, scrolled_top, false);
        assert!(screen.contains_rect(bp.focus.focused().unwrap().0), "last long-name member can be fully revealed");
        let mut backed = false;
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), focused: true, ..Default::default() }, |ui| {
            let key = friend_overflow_slot(ui.ctx());
            let mut state = ui.ctx().data(|data| data.get_temp::<FriendOverflowState>(key)).unwrap();
            let members = friend_overflow_members(&social.previous).unwrap();
            backed = matches!(state.consume_back(scope, ui.ctx().cumulative_frame_nr(), ui.ctx().content_rect(),
                bp.focus.current, Some(&members)), Some(FriendOverflowBack::Collapsed(id)) if id == origin);
            ui.ctx().data_mut(|d| d.insert_temp(key, state));
            bp.focus.begin(ui, None, false);
            re5_history_groups_observed(&mut bp, ui,
                Rect::from_min_size(pos2(15.0, scrolled_top), vec2(170.0, 1.0)), screen,
                scope.nav.app, &social, false, 1.0, nav);
        });
        textures.finish(&mut out);
        assert!(backed);
        assert_eq!(bp.focus.current, Some(origin));
        assert!(bp.focus.moved, "offscreen collapsed origin asks existing host scroll to reveal it");
        assert!(!bp.focus.exists(last));
        frame(&mut bp, &mut textures, 20.0, false);
        bp.focus.current = Some(Wishlist.origin(scope.nav.app));
        bp.focus.by_pointer = false;
        frame(&mut bp, &mut textures, 20.0, true);
        assert!(bp.focus.exists(friend_overflow_member_id(scope, Wishlist, 201)));
        assert!(!bp.focus.exists(friend_overflow_member_id(scope, Previous, 124)));
    }

    #[test]
    fn w52_friend_overflow_old_contact_cannot_open_after_login_change() {
        use egui::{Event, Modifiers, PointerButton};
        use FriendOverflowGroup::Previous;
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        ctx.options_mut(|options| options.max_passes = 1.try_into().unwrap());
        ui::install_fonts(&ctx);
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(200.0, 320.0));
        let scope = w52_friend_overflow_scope();
        let changed = FriendOverflowScope { nav: DetailNavScope { epoch: 21, ..scope.nav }, ..scope };
        let social = w52_friend_overflow_fixture();
        let mut bp = BigPicture::default();
        bp.focus.current = Some(Previous.origin(scope.nav.app));
        let mut frame = |scope: FriendOverflowScope, events: Vec<Event>| {
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), focused: true,
                events, ..Default::default() }, |ui| {
                bp.focus.begin(ui, None, false);
                re5_history_groups_observed(&mut bp, ui,
                    Rect::from_min_size(pos2(15.0, 20.0), vec2(170.0, 1.0)), screen, scope.nav.app,
                    &social, false, 1.0, DetailNavView { scope: Some(scope.nav),
                        tab_scope: Some(scope.tab_binding), interactive: true, ..Default::default() });
            });
            textures.finish(&mut out);
            let key = friend_overflow_slot(&ctx);
            let open = ctx.data(|data| data.get_temp::<FriendOverflowState>(key))
                .and_then(|state| state.open).map(|open| open.group);
            (open, bp.focus.focused().map(|(rect, _)| rect))
        };
        let (open, rect) = frame(scope, vec![]);
        assert!(open.is_none());
        let point = rect.unwrap().center();
        let button = |pressed| Event::PointerButton { pos: point, button: PointerButton::Primary,
            pressed, modifiers: Modifiers::NONE };
        assert_eq!(frame(scope, vec![Event::PointerMoved(point), button(true)]).0, None);
        assert_eq!(frame(changed, vec![button(false)]).0, None, "old release cannot open replacement login");
        assert_eq!(frame(changed, vec![button(true)]).0, None);
        assert_eq!(frame(changed, vec![button(false)]).0, Some(Previous));
        assert_eq!(frame(changed, vec![]).0, Some(Previous));
    }

    #[test]
    fn re5_history_groups_registers_focusable_strips_only_when_populated() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        ui::install_fonts(&ctx);
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0));
        let area = Rect::from_min_size(pos2(54.0, 200.0), vec2(1812.0, 1.0));
        let app_id = 553420;
        let friend = |steam_id, name: &str, mins| Re5Friend { steam_id, name: name.into(), avatar: None, recent_minutes: mins };

        // Empty social data registers 0 focus items and contributes 0 height.
        let mut bp = BigPicture::default();
        let mut h = -1.0;
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            bp.focus.begin(ui, None, false);
            h = re5_history_groups(&mut bp, ui, area, screen, app_id, &Re5Social::default(), true, 1.42);
        });
        textures.finish(&mut out);
        assert_eq!(h, 0.0);
        assert!(!bp.focus.exists(detail_friends_recent_id(app_id)));
        assert!(!bp.focus.exists(detail_friends_previous_id(app_id)));
        assert!(!bp.focus.exists(detail_friends_wishlist_id(app_id)));

        // Previous-only and wishlist-only register only their own strip.
        for (has_prev, has_wish) in [(true, false), (false, true)] {
            let mut bp = BigPicture::default();
            let social = Re5Social {
                previous: if has_prev { vec![friend(102, "PrevFriend", 0)] } else { Vec::new() },
                wishlist: if has_wish { vec![friend(103, "WishFriend", 0)] } else { Vec::new() },
                ..Default::default()
            };
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                bp.focus.begin(ui, None, false);
                let _ = re5_history_groups(&mut bp, ui, area, screen, app_id, &social, true, 1.42);
            });
            textures.finish(&mut out);
            assert!(!bp.focus.exists(detail_friends_recent_id(app_id)));
            assert_eq!(bp.focus.exists(detail_friends_previous_id(app_id)), has_prev);
            assert_eq!(bp.focus.exists(detail_friends_wishlist_id(app_id)), has_wish);
        }

        // Populated recent + previous + wishlist register all 3 (even when below the fold)
        // and paint a crisp SteamOS white focus border when focused.
        let social = Re5Social {
            recent: vec![friend(101, "RecentFriend", 115)],
            previous: vec![friend(102, "PrevFriendA", 0), friend(104, "PrevFriendB", 0)],
            wishlist: vec![friend(103, "WishFriendA", 0)],
            ..Default::default()
        };
        let mut bp = BigPicture::default();
        bp.focus.current = Some(detail_friends_previous_id(app_id));
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            bp.focus.begin(ui, None, false);
            let _ = re5_history_groups(&mut bp, ui, area, screen, app_id, &social, true, 1.42);
        });
        textures.finish(&mut out);
        assert!(bp.focus.exists(detail_friends_recent_id(app_id)));
        assert!(bp.focus.exists(detail_friends_previous_id(app_id)));
        assert!(bp.focus.exists(detail_friends_wishlist_id(app_id)));
        assert_eq!(bp.focus.current_place(), Some(super::super::super::focus::Place::Page));
        let shapes = flatten_clipped_shapes(&out.shapes);
        assert!(shapes.iter().any(|sh| matches!(sh, Shape::Rect(r)
            if r.stroke.width > 0.0 && r.stroke.color == SpPalette::FOCUS_BG.gamma_multiply(0.60))));

        // Off-screen below the clip fold still registers focusable strips so D-pad DOWN reaches them.
        let mut bp_offscreen = BigPicture::default();
        let below_fold = Rect::from_min_size(pos2(54.0, 1400.0), vec2(1812.0, 1.0));
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            bp_offscreen.focus.begin(ui, None, false);
            let _ = re5_history_groups(&mut bp_offscreen, ui, below_fold, screen, app_id, &social, true, 1.42);
        });
        textures.finish(&mut out);
        assert!(bp_offscreen.focus.exists(detail_friends_recent_id(app_id)));
        assert!(bp_offscreen.focus.exists(detail_friends_previous_id(app_id)));
        assert!(bp_offscreen.focus.exists(detail_friends_wishlist_id(app_id)));
    }

    #[test]
    fn re5_detail_activity_dpad_steps_through_history_strips_before_status_and_news() {
        use super::super::super::focus::{Dir, Place, Scroller};

        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        ctx.options_mut(|options| options.max_passes = 1.try_into().unwrap());
        ui::install_fonts(&ctx);
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0));
        let view = Rect::from_min_max(pos2(0.0, 56.8), pos2(1920.0, 1021.0));
        let mut model = sample_game_model(DetailTab::Activity);
        model.app_id = 553420;
        model.has_community_news_page = true;
        model.friends_playing.clear();
        model.activities = vec![DetailActivityItem {
            title: "Official Anniversary Patch".into(),
            subtitle: "2024-03-16".into(),
            open_news_index: Some(0), news_focus: None, event_time: None,
            image: None,
        }];
        let friend = |steam_id, name: &str, mins| Re5Friend { steam_id, name: name.into(), avatar: None, recent_minutes: mins };
        let social = Re5Social {
            recent: vec![friend(101, "RecentFriend", 115)],
            previous: vec![friend(102, "PrevFriend", 0)],
            wishlist: vec![friend(103, "WishFriend", 0)],
            ..Default::default()
        };

        let app = model.app_id;
        let page = Page::Game(app);
        let play = detail_play_id(app);
        let composer = status_editor_id(app);
        let news = Id::unique(("bp-steam-detail-activity-news", app));
        let post = Id::unique(("bp-steam-detail-activity-post", app, 0usize));
        let status = StatusScope { language: detail_language(), ..status_fixture(Some(app)) };
        // draw() supplies this current online Activity scope to the renderer.
        // draw_inner() supplies none: its native placeholder cannot take focus.
        let navigation = DetailNavScope {
            owner: status.owner, epoch: status.login, app, visit: status.visit,
            arrived: 0, tab: DetailTab::Activity, language: status.language,
        };
        let mut bp = BigPicture::default();
        bp.stack.push(page.clone());
        bp.steam_detail_tab = DetailTab::Activity;
        bp.page_focus_epoch = status.visit;
        bp.focus.current = Some(play);
        let mut frame = |bp: &mut BigPicture, dir: Option<Dir>, press: bool, scroll: f32,
                     scope: Option<DetailNavScope>| {
            let mut open_share = false;
            let mut field = None;
            let mut out = ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(screen), focused: true,
                    events: vec![egui::Event::Key {
                        key: egui::Key::Enter, physical_key: None,
                        pressed: press, repeat: false, modifiers: egui::Modifiers::NONE,
                    }],
                    ..Default::default()
                },
                |ui| {
                    ui.set_clip_rect(view);
                    let fresh = crate::bigpicture::input::keyboard(ui.ctx(), false)
                        .contains(&crate::bigpicture::Press::A);
                    assert_eq!(fresh, press);
                    bp.recording_fresh_a = fresh;
                    bp.focus.begin(ui, dir, fresh);
                    let (height, action, auxiliary, _) = draw_inner_observed(bp, ui, DetailDrawInput {
                        view, top: view.top() - scroll, scale: 1.76, lb: false, rb: false, start: false,
                        glyph_family: GlyphFamily::SteamDeck, logo_anchor: None,
                        interface_high_contrast: Some(false), steam_launcher: true,
                        standard_text_scale: true, steam_art: None,
                        store_shots: Vec::new(), social: Some(&social),
                        share: Some(&mut open_share), family: Some(&FamilyDetail { source: "Fixture source".into(), occupancy: "1/1".into(), remedy: None, needs_family: true, review_available: false }),
                        primary_scope: None, secondary_scope: None,
                    }, &model, None, None, None, None, DetailNavView {
                        scope, tab_scope: Some(Id::new(navigation)), interactive: true, ..Default::default()
                    }, None);
                    assert!(action.is_none() && auxiliary.is_none(), "movement or composing is not a news action");
                    assert_eq!(bp.focus.exists(composer), scope.is_some(), "only a scoped status field takes focus");
                    if bp.focus.current == Some(composer) && scope.is_some() {
                        let (rect, place) = bp.focus.focused().expect("registered status field");
                        assert!(matches!(place, Place::Page));
                        let reveal = detail_reveal(ui.ctx(), &page, bp.page_focus_epoch).expect("native Activity body");
                        let mut scroller = Scroller::default();
                        scroller.pos = scroll;
                        scroller.target = scroll;
                        reveal.reveal(&mut scroller, composer, rect);
                        scroller.clamp(height, view.height());
                        field = Some((reveal.body.contains_rect(rect), scroller.target));
                    }
                    bp.focus.end(&[play], play);
                },
            );
            textures.finish(&mut out);
            let intent = bp.status_intent.take();
            assert_eq!(open_share, intent.is_some_and(|intent| intent.action == StatusAction::Open));
            (bp.focus.current, field, intent)
        };

        let mut step = |dir| {
            let (focus, _, intent) = frame(&mut bp, dir, false, 0.0, Some(navigation));
            assert!(intent.is_none(), "direction alone never edits or posts");
            focus
        };
        assert_eq!(step(None), Some(play));
        assert_eq!(step(Some(Dir::Down)), Some(detail_friends_recent_id(app)));
        assert_eq!(step(Some(Dir::Down)), Some(detail_friends_previous_id(app)));
        assert_eq!(step(Some(Dir::Right)), Some(detail_friends_wishlist_id(app)));
        assert_eq!(step(Some(Dir::Left)), Some(detail_friends_previous_id(app)));
        assert_eq!(step(Some(Dir::Down)), Some(composer));
        assert_eq!(step(Some(Dir::Down)), Some(news));
        assert_eq!(step(Some(Dir::Down)), Some(post));
        assert_eq!(step(Some(Dir::Up)), Some(news));
        assert_eq!(step(Some(Dir::Up)), Some(composer));

        // Settle the real reveal, observe one fully painted frame, then use a
        // fresh A (Enter) on the same field. No synthetic Publish or network.
        let (_, before_reveal, _) = frame(&mut bp, None, false, 0.0, Some(navigation));
        let (already_visible, target) = before_reveal.expect("composer remains the focus");
        let scroll = if already_visible { 0.0 } else { target };
        let (focus, shown, intent) = frame(&mut bp, None, false, scroll, Some(navigation));
        assert_eq!(focus, Some(composer));
        assert!(shown.is_some_and(|(visible, _)| visible) && intent.is_none());
        let (focus, _, intent) = frame(&mut bp, None, true, scroll, Some(navigation));
        assert_eq!(focus, Some(composer));
        let intent = intent.expect("fresh A opens the visible composer");
        assert_eq!((intent.scope, intent.action, intent.serial, intent.revision),
            (status, StatusAction::Open, 0, 0));
        assert!(bp.open_status_draft(intent.scope));
        assert!(bp.status_osk_target(&page).is_some());
        assert!(bp.close_osk());
        assert_eq!(bp.focus.current, Some(composer), "closing the local editor restores its exact opener");
        assert!(bp.status_osk_target(&page).is_none());
        assert!(!bp.detail_status.as_ref().unwrap().can_confirm());
        let (focus, _, intent) = frame(&mut bp, None, false, scroll, Some(navigation));
        assert_eq!(focus, Some(composer));
        assert!(intent.is_none());

        // Losing the current account/visit authorization retires the old
        // opener even when the previous frame had a fully visible hit.
        let (focus, _, intent) = frame(&mut bp, None, true, scroll, None);
        assert_ne!(focus, Some(composer));
        assert!(intent.is_none());
    }
}

#[test]
fn detail_news_focus_survives_insert_and_never_targets_new_ordinal() {
    let id = Id::unique(("bp-detail-publisher-news", 42u64, 3u64, "fixture-gid"));
    let row = DetailActivityItem { title: "Synthetic".into(), subtitle: String::new(), open_news_index: Some(7), news_focus: Some(id), event_time: None, image: None };
    assert_eq!(row.news_focus_id(19, 1), row.news_focus_id(19, 4));
    let other = DetailActivityItem { news_focus: Some(Id::unique(("bp-detail-publisher-news", 42u64, 3u64, "other-gid"))), event_time: None, ..row.clone() };
    assert_ne!(row.news_focus_id(19, 1), other.news_focus_id(19, 1));
}
