//! Native Big Picture profile pages: profile view, games, badges, card sets,
//! reviews, groups, and full profile editor (feature parity with desktop).

use super::focus::{Dir, Place, Scroller};
use super::osk;
use super::paint::{self, Kind};
use super::screens::{button, empty, heading};
use super::steam_skin::{SpPalette, SpTypography};
use super::steam_ui::modals::zoo;
use super::{BigPicture, ChatTarget, Frame, Page, Tab};
use crate::builtin::profile::{
    card_set_of, edit::community_badge_id, profile_persona, project_profile_presence, themes,
};
use crate::builtin::profile::{ProfileContentAccess, current_profile_info, profile_subject_access};
use crate::builtin::profile::edit::{
    AvatarPicker, AvatarPickerScope, GeneralFlight, Lease, SaveBatch, cancel_general, complete_privacy,
    observed_privacy, privacy_scope, refresh_draft, restrict_children,
};
use client::{Command, Event};
use client::social::{CommentPageRead, comment_pagination, next_comment_start};
use egui::{Align2, Color32, CornerRadius, Id, Rect, Stroke, Ui, pos2, vec2};
use extensions::Action;
use i18n::t;
use model::{AppId, ProfileEdit, ProfileItemChoice, ProfilePrivacy, ProfileSave, Relationship, SteamId, art};
#[cfg(test)]
use model::Visibility;
use std::collections::{HashMap, HashSet};
use ui::{Theme, icons, widgets as w};

const REVIEWS_PER_PAGE: u32 = 10;

/// Exact SteamOS Game Mode neutral-grey & presence palette (`SpPalette`).
const STEAM_BG_VIEWPORT: Color32 = SpPalette::GREYNEUTRAL_3;
const STEAM_BG_ELEVATED: Color32 = SpPalette::GREYNEUTRAL_4;
const STEAM_BG_HOVER: Color32 = SpPalette::GREYNEUTRAL_7;
const STEAM_BORDER: Color32 = SpPalette::GREYNEUTRAL_8;
const STEAM_ACCENT_BLUE: Color32 = SpPalette::BLUE_8;
const STEAM_FRIEND_IN_GAME: Color32 = SpPalette::FRIEND_IN_GAME;
const STEAM_FRIEND_ONLINE: Color32 = SpPalette::FRIEND_ONLINE;
const STEAM_FRIEND_OFFLINE: Color32 = SpPalette::FRIEND_OFFLINE;
const STEAM_TEXT_PRIMARY: Color32 = SpPalette::HIGH_EMPHASIS;

#[inline]
fn is_steam_skin(ctx: &egui::Context) -> bool {
    crate::bigpicture::steam_skin_switch::is_steam_skin_ctx(ctx)
}

fn profile_presence_color(persona: &model::Persona, t: &Theme, steam_skin: bool) -> Color32 {
    if !steam_skin {
        return crate::shell::status_color(t, persona);
    }
    if persona.in_game() {
        STEAM_FRIEND_IN_GAME
    } else if matches!(persona.state, model::PersonaState::Offline | model::PersonaState::Invisible) {
        STEAM_FRIEND_OFFLINE
    } else {
        STEAM_FRIEND_ONLINE
    }
}

#[inline]
fn surface_card_fill(t: &Theme, steam_skin: bool, aurora_alpha: f32) -> Color32 {
    if steam_skin {
        STEAM_BG_ELEVATED
    } else {
        t.chrome.gamma_multiply(aurora_alpha)
    }
}

#[inline]
fn surface_row_fill(t: &Theme, steam_skin: bool, aurora_alpha: f32, glow: f32) -> Color32 {
    if steam_skin {
        w::mix(STEAM_BG_ELEVATED, STEAM_BG_HOVER, glow)
    } else {
        w::mix(t.chrome.gamma_multiply(aurora_alpha), t.raised, glow)
    }
}

#[inline]
fn surface_border(steam_skin: bool, aurora_alpha: u8) -> Stroke {
    if steam_skin {
        Stroke::new(1.0, STEAM_BORDER)
    } else {
        Stroke::new(1.0, Color32::from_white_alpha(aurora_alpha))
    }
}

#[inline]
fn surface_radius(aurora_px: f32, steam_skin: bool, s: f32) -> f32 {
    if steam_skin { 2.0 * s } else { aurora_px * s }
}

/// SteamGameMode flat sharp focus (suppresses Aurora cyan rounded glow ring);
/// AuroraDefault preserves the exact original `focus.ring_around*` path.
fn apply_profile_focus_ring(
    bp: &mut BigPicture,
    ui: &Ui,
    rect: Rect,
    aurora_radius: f32,
    clip: Option<Rect>,
    steam_skin: bool,
    s: f32,
) {
    if steam_skin {
        bp.focus.hide_ring();
        let target_clip = clip.unwrap_or_else(|| ui.clip_rect());
        if rect.intersects(target_clip) {
            let p = ui.painter().with_clip_rect(target_clip);
            p.rect_stroke(
                rect,
                paint::radius(2.0 * s),
                Stroke::new((2.0 * s).max(1.5), super::steam_skin::SpPalette::FOCUS_BG),
                egui::StrokeKind::Inside,
            );
        }
    } else if let Some(c) = clip {
        bp.focus.ring_around_clipped(rect, aurora_radius, c);
    } else {
        bp.focus.ring_around(rect, aurora_radius);
    }
}

/// Reduced-motion caret timestamp: steady solid caret (`now = 0.0`) when
/// `bigpicture_instant_menus` is enabled.
#[inline]
fn osk_caret_time(f: &Frame) -> f64 {
    if f.app.prefs.bigpicture_instant_menus { 0.0 } else { f.now }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CommentPostGuard {
    Ready,
    Offline,
    EmptyDraft,
    TooLong,
}

fn evaluate_comment_post(online: bool, draft: &str) -> CommentPostGuard {
    if !online {
        CommentPostGuard::Offline
    } else {
        let trimmed = draft.trim();
        if !super::chat_drafts::has_visible_content(trimmed) {
            CommentPostGuard::EmptyDraft
        } else if trimmed.chars().count() > 1000 {
            CommentPostGuard::TooLong
        } else {
            CommentPostGuard::Ready
        }
    }
}

fn comment_guard_feedback(guard: CommentPostGuard, state: &client::State) -> Option<&'static str> {
    match guard {
        CommentPostGuard::Ready => None,
        CommentPostGuard::Offline => Some(offline_status_label(state)),
        CommentPostGuard::EmptyDraft => Some(t!("Write a comment before posting")),
        CommentPostGuard::TooLong => Some(t!("Comment must be 1000 characters or fewer")),
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Default, Debug)]
pub(crate) enum ProfileGameSort {
    #[default]
    Recent,
    Playtime,
    Name,
}

impl ProfileGameSort {
    pub(crate) fn next(self) -> Self {
        match self {
            Self::Recent => Self::Playtime,
            Self::Playtime => Self::Name,
            Self::Name => Self::Recent,
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Recent => t!("Recently played"),
            Self::Playtime => t!("Playtime"),
            Self::Name => t!("Name"),
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Default, Debug)]
pub(crate) enum EditSection {
    #[default]
    General,
    Avatar,
    Background,
    MiniProfile,
    Theme,
    Badge,
    Privacy,
}

impl EditSection {
    pub(crate) const ALL: [Self; 7] = [
        Self::General,
        Self::Avatar,
        Self::Background,
        Self::MiniProfile,
        Self::Theme,
        Self::Badge,
        Self::Privacy,
    ];

    pub(crate) fn from_arg(s: &str) -> Self {
        match s {
            "avatar" => Self::Avatar,
            "background" => Self::Background,
            "miniprofile" => Self::MiniProfile,
            "theme" => Self::Theme,
            "badge" | "favoritebadge" => Self::Badge,
            "privacy" | "settings" => Self::Privacy,
            _ => Self::General,
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::General => t!("General"),
            Self::Avatar => t!("Avatar"),
            Self::Background => t!("Profile background"),
            Self::MiniProfile => t!("Mini profile"),
            Self::Theme => t!("Theme"),
            Self::Badge => t!("Featured badge"),
            Self::Privacy => t!("Privacy settings"),
        }
    }

    fn icon(self) -> &'static str {
        match self {
            Self::General => icons::USER_CIRCLE,
            Self::Avatar | Self::Background | Self::MiniProfile => icons::IMAGE,
            Self::Theme => icons::PALETTE,
            Self::Badge => icons::MEDAL,
            Self::Privacy => icons::EYE_SLASH,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum EditField {
    PersonaName,
    RealName,
    CustomUrl,
    Summary,
    Filter,
}

/// An edit command sends intent; it never replaces the last observed choices.
#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum ProfilePrivacyWrite {
    #[default]
    Ready,
    AwaitingSave { desired: ProfilePrivacy, since: std::time::Instant },
    AwaitingRead { desired: Option<ProfilePrivacy>, since: std::time::Instant },
    NeedsRead,
}

impl ProfilePrivacyWrite {
    fn is_pending(self) -> bool {
        matches!(self, Self::AwaitingSave { .. } | Self::AwaitingRead { .. })
    }

    fn received_save(&mut self, now: std::time::Instant) -> bool {
        let Self::AwaitingSave { desired, .. } = *self else { return false; };
        *self = Self::AwaitingRead { desired: Some(desired), since: now };
        true
    }

    fn received_read(&mut self, observed: Option<ProfilePrivacy>) -> Option<bool> {
        let desired = match *self {
            Self::AwaitingRead { desired, .. } => desired,
            Self::NeedsRead => None,
            _ => return None,
        };
        *self = if observed.is_some() { Self::Ready } else { Self::NeedsRead };
        Some(observed.is_some_and(|value| desired.is_none_or(|intent| value == intent)))
    }

    fn expire(&mut self, now: std::time::Instant) -> bool {
        let since = match *self {
            Self::AwaitingSave { since, .. } | Self::AwaitingRead { since, .. } => since,
            _ => return false,
        };
        if now.saturating_duration_since(since) < std::time::Duration::from_secs(30) { return false; }
        *self = Self::NeedsRead;
        true
    }
}

#[derive(Default)]
pub(crate) struct EditState {
    pub section: EditSection,
    pub draft: Option<ProfileEdit>,
    base: Option<ProfileEdit>,
    asked: bool,
    reloading: bool,
    // A state snapshot from a previous login is not a new editor response.
    awaiting_current_read: bool,
    privacy_write: ProfilePrivacyWrite,
    privacy_binding: Option<(SteamId, u64)>,
    privacy_lease: Option<Lease>,
    batch: SaveBatch,
    general: GeneralFlight,
    asked_locations: HashSet<(Option<String>, Option<String>)>,
    pub active_field: Option<EditField>,
    pub filter: String,
    see_all: [bool; 2],
    badges_asked: Option<(SteamId, u64)>,
    avatar_picker: AvatarPicker,
    avatar_picker_epoch: u64,
    focused_grid_item: Option<(Id, usize)>,
    pub rail_scroll: Scroller,
    pub body_scroll: Scroller,
}

impl EditState {
    fn saving(&self) -> bool {
        self.batch.active() || self.reloading || self.privacy_write.is_pending()
    }

    fn privacy_choices_enabled(&self, online: bool) -> bool {
        online && self.privacy_write == ProfilePrivacyWrite::Ready && !self.saving()
    }

    fn request_badges(&mut self, state: &client::State, client: &client::Client, owner: SteamId) -> bool {
        let Some(scope) = editor_badge_scope(state, owner) else { return false };
        if self.badges_asked == Some(scope) { return false; }
        self.badges_asked = Some(scope);
        client.send(Command::LoadBadges { steam_id: owner });
        true
    }

    fn cancel_avatar_picker(&mut self) {
        if self.avatar_picker.pending() {
            self.avatar_picker.cancel();
            self.avatar_picker_epoch = self.avatar_picker_epoch.wrapping_add(1);
        }
    }

    fn bind_privacy(&mut self, scope: Option<(SteamId, u64)>) -> bool {
        self.general.bind(scope);
        if self.privacy_binding == scope { return false; }
        let interrupted = self.privacy_write.is_pending();
        self.privacy_binding = scope;
        self.privacy_lease = None;
        self.privacy_write = ProfilePrivacyWrite::NeedsRead;
        self.awaiting_current_read = true;
        self.asked = false;
        interrupted
    }

    fn cached<'a>(&self, state: &'a client::State) -> Option<&'a Result<ProfileEdit, String>> {
        state.profile_edit.as_ref().filter(|_| !self.awaiting_current_read)
    }
}

#[derive(Clone, Copy, Default)]
struct SeenPresence { status: Option<model::PersonaState>, app: Option<AppId> }

impl SeenPresence {
    fn observe(&mut self, delta: &client::state::LibraryFriendPresenceDelta) {
        use client::state::LibraryFriendGameDelta;
        use model::PersonaState::{Offline, Invisible};
        if let Some(status) = delta.status {
            if matches!(self.status, None | Some(Offline | Invisible)) || status.is_none() { self.app = None; }
            self.status = status;
        }
        if matches!(self.status, None | Some(Offline | Invisible)) { self.app = None; }
        else {
            match delta.game {
                LibraryFriendGameDelta::Known(app) => self.app = app.filter(|id| *id != 0),
                LibraryFriendGameDelta::Unknown => self.app = None,
                LibraryFriendGameDelta::Unchanged => {}
            }
        }
    }
}

fn badge_retryable(error: &str) -> bool {
    // Stable categories only: unknown, permissions and malformed pages are
    // never retry authority. Do not inspect arbitrary server prose for words.
    matches!(error, "Badge service temporarily unavailable" | "operation timed out")
}

type BadgeVisit = (SteamId, u64, SteamId, u64);

type CardReadKey = (SteamId, AppId, bool);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct CardReadScope {
    owner: SteamId,
    epoch: u64,
    key: CardReadKey,
}

impl CardReadScope {
    fn current(state: &client::State, key: CardReadKey) -> Option<Self> {
        let owner = crate::offline_ui::session_owner(state)?;
        (can_fetch(state) && state.launch_epoch != 0 && key.0 != 0 && key.1 != 0)
            .then_some(Self { owner, epoch: state.launch_epoch, key })
    }
    fn binding(self) -> (SteamId, u64) { (self.owner, self.epoch) }

    fn projected(self, state: &client::State) -> Option<&Result<model::CardSet, String>> {
        if Self::current(state, self.key) != Some(self) { return None; }
        state.card_sets.get(&self.key)
    }
}

const CARD_RETRY_COOLDOWN_SECS: f64 = 12.0;

enum CardAttempt {
    Requested,
    Retrying { previous_error: String, until: f64 },
}

#[derive(Default)]
struct CardReads {
    owner_epoch: Option<(SteamId, u64)>,
    attempts: HashMap<CardReadKey, CardAttempt>,
}

impl CardReads {
    fn bind(&mut self, binding: Option<(SteamId, u64)>) {
        if self.owner_epoch != binding {
            self.attempts.clear();
            self.owner_epoch = binding;
        }
    }

    fn initial(&mut self, scope: CardReadScope, cached: bool) -> bool {
        if self.owner_epoch != Some(scope.binding()) || cached || self.attempts.contains_key(&scope.key) {
            return false;
        }
        self.attempts.insert(scope.key, CardAttempt::Requested);
        true
    }

    fn retry_wait(&self, scope: CardReadScope, error: &str, now: f64) -> Option<bool> {
        if self.owner_epoch != Some(scope.binding()) { return None; }
        match self.attempts.get(&scope.key)? {
            CardAttempt::Retrying { previous_error, until } if previous_error == error => Some(now < *until),
            _ => None,
        }
    }

    fn retry(&mut self, scope: CardReadScope, error: &str, now: f64) -> bool {
        if self.owner_epoch != Some(scope.binding()) || error == "private" || !now.is_finite()
            || self.retry_wait(scope, error, now) == Some(true)
        {
            return false;
        }
        self.attempts.insert(scope.key, CardAttempt::Retrying {
            previous_error: error.to_owned(), until: now + CARD_RETRY_COOLDOWN_SECS,
        });
        true
    }

    fn result_changed(&mut self, scope: CardReadScope, result: &Result<model::CardSet, String>) {
        if self.owner_epoch == Some(scope.binding())
            && let Some(CardAttempt::Retrying { previous_error, .. }) = self.attempts.get(&scope.key)
            && !matches!(result, Err(current) if current == previous_error)
        {
            self.attempts.insert(scope.key, CardAttempt::Requested);
        }
    }
}

// The current view belongs to the account that entered it, not to an ID
// retained in State during account selection or a connecting phase.
#[derive(Clone, Copy)]
struct ProfileVisit {
    page_epoch: u64,
    viewer: SteamId,
    visible_subject: SteamId,
    session_revision: u64,
}

// A focus epoch changes on Back, but the parent stack entry was not
// opened again. Keep the original viewer separately from the paint epoch.
struct ProfileStackVisit {
    page: Page,
    viewer: SteamId,
    session_revision: u64,
}

#[derive(Default)]
pub(crate) struct ProfileState {
    visit: Option<ProfileVisit>,
    stack_visits: HashMap<usize, ProfileStackVisit>,
    session_revision: u64,
    access_frame: Option<(u64, SteamId, ProfileContentAccess, bool)>,
    requested: HashSet<SteamId>,
    games_requested: HashSet<SteamId>,
    /// (steam_id, list_tag, key): tag 1=Badges, 2=Reviews, 3=Groups.
    lists_requested: HashSet<(SteamId, u8, u32)>,
    review_demo_viewer: Option<SteamId>,
    card_reads: CardReads,
    // Only the stamped CM packet conveys a nonfriend's status; the raw
    // Personas map also contains name-only, cached and search results.
    presence_scope: Option<(SteamId, u64)>,
    presence: client::read_cache::ReadCache<SteamId, SeenPresence, 512>,
    showcase_requested: HashSet<SteamId>,
    social_requested: HashSet<SteamId>,
    pub games_search: String,
    pub games_search_open: bool,
    pub games_sort: ProfileGameSort,
    pub review_page: u32,
    pub comment_draft: String,
    pub comment_open: bool,
    comment_scope: Option<(SteamId, SteamId)>,
    comment_start: HashMap<SteamId, u32>,
    comment_read: Option<CommentPageRead>,
    pub edit: EditState,
}

impl ProfileState {
    fn bind_access_frame(
        &mut self, page_epoch: u64, subject: SteamId, access: ProfileContentAccess, online: bool,
    ) -> bool {
        let prior = self.access_frame.replace((page_epoch, subject, access, online));
        prior.is_some_and(|(visit, id, old_access, old_online)| {
            visit == page_epoch && id == subject && (old_access != access || old_online != online)
        })
    }

    fn visit_viewer(&self, page_epoch: u64, viewer: SteamId) -> SteamId {
        self.visit.filter(|visit| visit.page_epoch == page_epoch && visit.viewer != 0)
            .map_or(viewer, |visit| visit.viewer)
    }

    fn visit_subject(&self, page_epoch: u64, viewer: SteamId, raw: SteamId) -> SteamId {
        if viewer == 0 || viewer != self.visit_viewer(page_epoch, viewer) {
            0
        } else if raw == 0 {
            viewer
        } else {
            raw
        }
    }

    pub(super) fn backdrop_subject(&self, page_epoch: u64, state: &client::State, raw: SteamId) -> Option<SteamId> {
        let visit = self.visit.filter(|visit|
            visit.page_epoch == page_epoch && visit.session_revision == self.session_revision)?;
        let id = self.visit_subject(page_epoch, profile_viewer(state), raw);
        // The backdrop paints before the body binds the new epoch. It must
        // not use a raw subject (including a former self ID) on that frame.
        (id != 0 && id == visit.visible_subject && native_profile_access(state, id) == ProfileContentAccess::Open
            && current_profile_info(state, id).is_some()).then_some(id)
    }

    #[allow(clippy::too_many_arguments)]
    fn bind_stacked_visit(
        &mut self, page_epoch: u64, depth: usize, page: &Page, returning: bool,
        viewer: SteamId, raw: SteamId, interactive: bool,
    ) -> (SteamId, bool) {
        let new_epoch = self.visit.is_none_or(|visit| visit.page_epoch != page_epoch);
        if interactive && new_epoch {
            self.stack_visits.retain(|&index, _| index <= depth);
            if !returning {
                self.stack_visits.insert(depth, ProfileStackVisit {
                    page: page.clone(), viewer, session_revision: self.session_revision,
                });
            }
        }
        let admitted = viewer != 0 && self.stack_visits.get(&depth).is_some_and(|entry| {
            &entry.page == page && entry.viewer == viewer && entry.session_revision == self.session_revision
        });
        let (subject, retired) = self.bind_visit(page_epoch, if admitted { viewer } else { 0 }, raw, interactive);
        (subject, retired || (interactive && new_epoch && !admitted))
    }

    // Only the real active paint may bind a visit to a viewer. A covered
    // paint can still hide expired content without claiming a new visit.
    fn bind_visit(
        &mut self, page_epoch: u64, viewer: SteamId, raw: SteamId, interactive: bool,
    ) -> (SteamId, bool) {
        let prior = self.visit.filter(|visit| visit.page_epoch == page_epoch);
        let entrance = self.visit_viewer(page_epoch, viewer);
        let subject = self.visit_subject(page_epoch, viewer, raw);
        if !interactive {
            return (subject, false);
        }
        let retired = prior.is_some_and(|visit| {
            visit.visible_subject != subject || visit.session_revision != self.session_revision
        });
        if prior.is_none() || retired { self.comment_read = None; }
        self.visit = Some(ProfileVisit {
            page_epoch,
            viewer: entrance,
            visible_subject: subject,
            session_revision: self.session_revision,
        });
        (subject, retired)
    }

    fn retire_session(&mut self, actions: &mut Vec<Action>) {
        if self.edit.batch.interrupt() {
            actions.push(Action::Toast(t!("Could not confirm the write. Check the saved value before trying again.").into()));
        }
        self.session_revision = self.session_revision.wrapping_add(1);
        self.edit = EditState { awaiting_current_read: true, ..Default::default() };
        self.bind_comment_scope(0, 0);
        self.comment_start.clear();
        self.comment_read = None;
        self.games_search.clear();
        self.games_search_open = false;
        self.games_sort = ProfileGameSort::default();
        self.review_page = 1;
        self.requested.clear();
        self.games_requested.clear();
        self.lists_requested.clear();
        self.showcase_requested.clear();
        self.social_requested.clear();
        self.card_reads.bind(None);
        self.presence_scope = None;
        self.presence.clear();
    }

    fn bind_comment_scope(&mut self, owner: SteamId, subject: SteamId) {
        let scope = (owner != 0 && subject != 0).then_some((owner, subject));
        if self.comment_scope != scope || scope.is_none() {
            self.comment_scope = scope;
            self.comment_read = None;
            self.comment_open = false;
            self.comment_draft.clear();
        }
    }

    pub(crate) fn active_text_open(&self, page: &Page) -> bool {
        match page {
            Page::Profile(_) => self.comment_open,
            Page::ProfileGames(_) => self.games_search_open,
            Page::ProfileEdit => self.edit.active_field.is_some(),
            _ => false,
        }
    }

    pub(crate) fn active_target_id(&self, page: &Page) -> Option<Id> {
        match page {
            Page::Profile(id) if self.comment_open => Some(Id::unique(("bp-osk-prof-c", *id))),
            Page::ProfileGames(id) if self.games_search_open => Some(Id::unique(("bp-osk-prof-g", *id))),
            Page::ProfileEdit => self.edit.active_field.map(|f| Id::unique(("bp-osk-prof-e", f as usize))),
            _ => None,
        }
    }

    pub(crate) fn active_text_mut(&mut self, page: &Page) -> Option<&mut String> {
        match page {
            Page::Profile(_) if self.comment_open => Some(&mut self.comment_draft),
            Page::ProfileGames(_) if self.games_search_open => Some(&mut self.games_search),
            Page::ProfileEdit => match self.edit.active_field? {
                EditField::Filter => Some(&mut self.edit.filter),
                EditField::PersonaName => self.edit.draft.as_mut().map(|d| &mut d.persona_name),
                EditField::RealName => self.edit.draft.as_mut().map(|d| &mut d.real_name),
                EditField::CustomUrl => self.edit.draft.as_mut().map(|d| &mut d.custom_url),
                EditField::Summary => self.edit.draft.as_mut().map(|d| &mut d.summary),
            },
            _ => None,
        }
    }

    pub(crate) fn cycle_edit_field(&mut self, dir: i8) -> bool {
        if dir == 0 || self.edit.draft.is_none() {
            return false;
        }
        const GENERAL_FIELDS: [EditField; 4] = [
            EditField::PersonaName,
            EditField::RealName,
            EditField::CustomUrl,
            EditField::Summary,
        ];
        let Some(cur) = self.edit.active_field else {
            return false;
        };
        let Some(idx) = GENERAL_FIELDS.iter().position(|f| *f == cur) else {
            return false;
        };
        let len = GENERAL_FIELDS.len();
        let next = if dir > 0 { (idx + 1) % len } else { (idx + len - 1) % len };
        self.edit.active_field = Some(GENERAL_FIELDS[next]);
        true
    }

    pub(crate) fn close_osk(&mut self, page: &Page) -> bool {
        match page {
            Page::Profile(_) if self.comment_open => {
                self.comment_open = false;
                true
            }
            Page::ProfileGames(_) if self.games_search_open => {
                self.games_search_open = false;
                true
            }
            Page::ProfileEdit if self.edit.active_field.is_some() => {
                self.edit.active_field = None;
                true
            }
            _ => false,
        }
    }

    pub(crate) fn on_open_page(&mut self, page: &Page) {
        self.edit.cancel_avatar_picker();
        match page {
            Page::Profile(_) => {
                self.comment_open = false;
            }
            Page::ProfileGames(_) => {
                self.games_search.clear();
                self.games_search_open = false;
            }
            Page::ProfileReviews(_) => {
                self.review_page = 1;
            }
            Page::ProfileEdit => {
                self.edit.active_field = None;
                self.edit.filter.clear();
            }
            _ => {}
        }
    }

    pub(crate) fn on_event(&mut self, event: &Event, client: &client::Client, my_id: SteamId, actions: &mut Vec<Action>) {
        match event {
            Event::Connecting | Event::LoggedIn { .. } | Event::LoggedOut { .. }
            | Event::LoginFailed(_) | Event::LoginCancelled | Event::ConnectionError { .. } => {
                self.retire_session(actions);
                self.review_demo_viewer=match event{
                    Event::LoggedIn{steam_id,account} if account=="demo"=>Some(*steam_id),
                    _=>None,
                };
            }
            Event::Link(client::Link::Offline | client::Link::Reconnecting { .. }) => {
                self.card_reads.bind(None);
                self.presence_scope = None;
                self.presence.clear();
            }
            Event::LibraryFriendPresence { owner, epoch, deltas }
                if self.presence_scope == Some((*owner, *epoch)) && my_id == *owner => {
                for entry in deltas.iter().filter(|d| d.peer != 0 && d.peer != *owner) {
                    self.presence.get_or_default(entry.peer).observe(entry);
                }
            }
            Event::Badges { steam_id, .. } => { self.lists_requested.remove(&(*steam_id, 1, 0)); }
            Event::LaunchEpoch { owner, epoch } => {
                let binding = (*owner != 0 && *owner == my_id && *epoch != 0).then_some((*owner, *epoch));
                if binding != self.presence_scope {
                    self.presence.clear();
                    self.presence_scope = binding;
                    // The current State retired ordinary Profile reads on
                    // the new connection/login epoch; keep other list lanes.
                    self.lists_requested.retain(|(_, tag, _)| *tag != 1 && *tag != 2);
                }
                self.edit.cancel_avatar_picker();
                if self.card_reads.owner_epoch.is_some_and(|binding| binding != (*owner, *epoch)) {
                    self.card_reads.bind(None);
                }
                if self.edit.badges_asked.is_some_and(|binding| binding != (*owner, *epoch)) {
                    self.edit.badges_asked = None;
                }
                if self.edit.privacy_binding.is_some_and(|binding| binding != (*owner, *epoch))
                    && self.edit.bind_privacy(None) {
                    actions.push(Action::Toast(t!("Could not confirm the write. Check the saved value before trying again.").into()));
                }
            }
            _ => {}
        }
        match event {
            Event::Profile(p) => {
                self.requested.remove(&p.steam_id);
            }
            Event::PlayerGames { steam_id, .. } => {
                self.games_requested.remove(steam_id);
            }
            Event::Reviews { steam_id, page, .. } if self.review_demo_viewer==Some(my_id) => {
                self.lists_requested.remove(&(*steam_id, 2, *page));
            }
            Event::ProfileReviewsCurrent(read) => {
                // State's exact accepted terminal marker is attached to
                // this event, not an arbitrary ordinary/old sidebar result.
                if let Some((_,_,subject,page))=read.terminal_scope_for(my_id){
                    self.lists_requested.remove(&(subject,2,page));
                }
            }
            Event::CommentPosted { steam_id, result: Ok(()) }
                if self.comment_scope == Some((my_id, *steam_id)) => {
                self.comment_draft.clear();
                self.comment_open = false;
            }
            Event::Link(client::Link::Online) => {
                self.requested.clear();
                self.games_requested.clear();
                self.lists_requested.clear();
                self.showcase_requested.clear();
                self.social_requested.clear();
                self.edit.asked_locations.clear();
                self.edit.badges_asked = None;
            }
            Event::Link(client::Link::Offline | client::Link::Reconnecting { .. }) => {
                self.comment_read = None;
                self.edit.badges_asked = None;
                self.edit.cancel_avatar_picker();
                self.edit.asked = false;
                self.edit.reloading = false;
                let privacy_interrupted = self.edit.bind_privacy(None);
                if self.edit.draft.is_some() {
                    self.edit.privacy_write = ProfilePrivacyWrite::NeedsRead;
                    self.edit.awaiting_current_read = true;
                }
                if self.edit.batch.interrupt() || privacy_interrupted {
                    actions.push(Action::Toast(t!("Could not confirm the write. Check the saved value before trying again.").into()));
                }
            }
            Event::Badges { steam_id, .. }
                if *steam_id == my_id && self.edit.badges_asked.is_some_and(|(owner, _)| owner == *steam_id) => {
                self.edit.badges_asked = None;
            }
            Event::GeneralProfileSaved { ticket, values, outcome } => {
                if let Some(message) = self.edit.general.saved(*ticket, values, outcome, self.edit.privacy_binding.or(self.presence_scope), |c| client.send(c)) {
                    actions.push(Action::Toast(i18n::tr(message).into()));
                }
            }
            Event::GeneralProfileRead { write, attempt, result } => {
                if let Some(message) = self.edit.general.finish(*write, *attempt, result, self.edit.privacy_binding.or(self.presence_scope),
                    &mut self.edit.base, &mut self.edit.draft) {
                    actions.push(Action::Toast(i18n::tr(message).into()));
                    if result.is_ok() {
                        client.send(Command::LoadProfile { steam_id: write.owner });
                        self.requested.remove(&write.owner);
                    }
                }
            }
            Event::ProfileEdit(res) => {
                if self.edit.asked {
                    self.edit.reloading = false;
                    self.edit.awaiting_current_read = false;
                    let prior_privacy = self.edit.draft.as_ref().map(|draft| draft.privacy);
                    let awaiting_ack = matches!(self.edit.privacy_write, ProfilePrivacyWrite::AwaitingSave { .. });
                    let observed = res.as_ref().ok().and_then(|edit| observed_privacy(edit, self.edit.privacy_binding));
                    if let Ok(e) = res {
                        self.edit.general.refresh(&mut self.edit.base, &mut self.edit.draft, e);
                        // Don't show an early result, a different session, or
                        // incomplete privacy settings as the observed choices.
                        if awaiting_ack || observed.is_none() {
                            let prior = prior_privacy.unwrap_or_default();
                            if let Some(draft) = &mut self.edit.draft { draft.privacy = prior; }
                            if let Some(base) = &mut self.edit.base { base.privacy = prior; }
                        }
                    }
                    if !awaiting_ack { self.edit.privacy_lease = None; }
                    if self.edit.privacy_write.received_read(observed) == Some(false) {
                        actions.push(Action::Toast(t!("Could not confirm the write. Check the saved value before trying again.").into()));
                    }
                }
            }
            Event::ProfileSaved { what, result } => {
                if *what == ProfileSave::Privacy {
                    // Both success and failure need a readback. The server
                    // may have applied a write whose response was lost.
                    if self.edit.asked && self.edit.privacy_binding.is_some()
                        && self.edit.privacy_write.received_save(std::time::Instant::now()) {
                        client.send(Command::LoadProfileEdit { language: lang() });
                    }
                    return;
                }
                match self.edit.batch.finish(*what, result, |c| client.send(c)) {
                    None => return,
                    Some(Ok(())) => {
                        actions.push(Action::Toast(t!("Profile changes submitted from Big Picture were saved.").into()));
                        self.edit.reloading = true;
                        client.send(Command::LoadProfileEdit { language: lang() });
                        if my_id != 0 {
                            client.send(Command::LoadProfile { steam_id: my_id });
                            self.requested.remove(&my_id);
                        }
                    }
                    Some(Err(e)) => {
                        actions.push(Action::Toast(t!("Steam didn't save it: {error}", error = i18n::tr_dyn(e))));
                    }
                }
            }
            _ => {}
        }
    }

    fn send_saves(&mut self, f: &mut Frame, now: Vec<Command>, after: Vec<Command>) {
        if let Err(reason) = self.edit.batch.begin(&f.app.state, &now, after) {
            f.actions.push(Action::Toast(i18n::tr(reason).into()));
            return;
        }
        for c in now {
            f.app.client.send(c);
        }
    }

    fn badge_visit(&self, state: &client::State, page_epoch: u64, id: SteamId) -> Option<BadgeVisit> {
        let (owner, epoch) = privacy_scope(state)?;
        let visit = self.visit?;
        (visit.page_epoch == page_epoch && visit.viewer == owner && visit.visible_subject == id
            && visit.session_revision == self.session_revision && native_profile_access(state, id) == ProfileContentAccess::Open)
            .then_some((owner, epoch, id, page_epoch))
    }

    fn retry_badges(&mut self, state: &client::State, client: &client::Client, key: BadgeVisit, page_epoch: u64) -> bool {
        let id = key.2;
        if self.badge_visit(state, page_epoch, id) != Some(key)
            || !matches!(state.badges.get(&id), Some(Err(e)) if badge_retryable(e))
            || !self.lists_requested.insert((id, 1, 0)) { return false; }
        client.send(Command::LoadBadges { steam_id: id });
        true
    }

    fn initial_badges(&mut self, state: &client::State, client: &client::Client, id: SteamId) {
        if native_profile_access(state, id) == ProfileContentAccess::Open && can_fetch(state)
            && !state.badges.contains_key(&id) && self.lists_requested.insert((id, 1, 0)) {
            client.send(Command::LoadBadges { steam_id: id });
        }
    }

    fn observed_presence(&self, state: &client::State, id: SteamId) -> Option<model::Persona> {
        if !can_fetch(state) || native_profile_access(state, id) != ProfileContentAccess::Open { return None; }
        if id == state.steam_id {
            let (_, me) = super::settings::account_avatar_snapshot(state, state.account == "demo", false)?;
            return Some(project_profile_presence(state, me?.clone()));
        }
        if state.account == "demo" || state.friends.get(&id) == Some(&Relationship::Friend) {
            return state.personas.get(&id).filter(|p| p.steam_id == id).cloned().map(|p| project_profile_presence(state, p));
        }
        if self.presence_scope.is_none() || self.presence_scope != privacy_scope(state) { return None; }
        let seen = self.presence.get(&id)?;
        Some(project_profile_presence(state, model::Persona {
            steam_id: id, state: seen.status?, game_app_id: seen.app, ..Default::default()
        }))
    }

    fn request_review_page(&mut self, state: &client::State, client: &client::Client, id: SteamId, page: u32) {
        // An accepted terminal releases the in-flight marker. Both a result
        // and an error still belong to this page until State retires them.
        if id != 0 && page != 0 && can_fetch(state) && !state.reviews.contains_key(&(id, page))
            && self.lists_requested.insert((id, 2, page))
        {
            client.send(Command::LoadReviews { steam_id: id, page });
        }
    }

    fn read_comments(&mut self, state: &client::State, client: &client::Client, id: SteamId, start: u32) {
        if state.account == "demo" {
            self.comment_start.insert(id, start);
            client.send(Command::LoadComments { steam_id: id, start });
        } else if let Some(scope) = state.comment_page_scope() {
            let read = CommentPageRead::next(self.comment_read, scope, id, start);
            if client.try_load_profile_comments(state, read) {
                self.comment_read = Some(read);
            }
        }
    }

    fn visible_comments<'a>(&self, state: &'a client::State, id: SteamId)
        -> Option<&'a Result<model::Comments, String>>
    {
        if state.account == "demo" { return state.comments.get(&id); }
        let read = self.comment_read.filter(|read| read.matches(state.comment_page_scope(), id))?;
        state.comment_page(read)
    }

    fn request_social(&mut self, state: &client::State, client: &client::Client, id: SteamId) {
        if id == 0 || !can_fetch(state) {
            return;
        }
        self.initial_badges(state, client, id);
        if state.account == "demo" {
            if state.comments.contains_key(&id) {
                self.social_requested.remove(&id);
            } else if self.social_requested.insert(id) {
                client.send(Command::LoadComments { steam_id: id, start: 0 });
            }
        }
        self.request_review_page(state, client, id, 1);
        if self.lists_requested.insert((id, 3, 0)) {
            client.send(Command::LoadGroups { steam_id: id });
        }
    }
}

fn can_fetch(state: &client::State) -> bool {
    state.online() && state.phase == client::state::Phase::LoggedIn && state.steam_id != 0
}

fn editor_badge_scope(state: &client::State, owner: SteamId) -> Option<(SteamId, u64)> {
    if !can_fetch(state) || owner != state.steam_id { return None; }
    privacy_scope(state)
}

fn offline_status_label(state: &client::State) -> &'static str {
    if state.phase == client::state::Phase::LoggedIn
        && state.steam_id != 0
        && matches!(state.link, client::Link::Reconnecting { .. })
    {
        t!("Reconnecting…")
    } else {
        t!("You're offline")
    }
}

fn safe_unit_progress(value: f32) -> f32 {
    if value.is_finite() {
        value.clamp(0.0, 1.0)
    } else {
        0.0
    }
}

fn clamp_achievement_percent(pct: f32) -> f32 {
    if pct.is_finite() {
        pct.clamp(0.0, 100.0)
    } else {
        0.0
    }
}

fn achievement_unlock_pct(unlocked: u32, total: u32) -> u8 {
    if total == 0 {
        return 0;
    }
    let done = unlocked.min(total);
    ((u64::from(done) * 100) / u64::from(total)).min(100) as u8
}

fn achievement_progress_ratio(unlocked: u32, total: u32) -> f32 {
    if total == 0 {
        return 0.0;
    }
    safe_unit_progress(unlocked.min(total) as f32 / total as f32)
}

#[derive(Debug, Clone, PartialEq)]
struct AchievementLabel {
    title: String,
    description: String,
    rarity_pct: f32,
    hidden: bool,
}

fn format_achievement_label(a: &model::Achievement) -> AchievementLabel {
    let hidden = a.hidden && !a.unlocked;
    let rarity_pct = clamp_achievement_percent(a.global_percent);
    if hidden {
        return AchievementLabel {
            title: t!("Hidden achievement").to_string(),
            description: t!("Hidden until you unlock it").to_string(),
            rarity_pct,
            hidden: true,
        };
    }
    let trimmed = a.name.trim();
    let title = if trimmed.is_empty() {
        t!("Achievements").to_string()
    } else {
        trimmed.to_string()
    };
    AchievementLabel {
        title,
        description: a.description.trim().to_string(),
        rarity_pct,
        hidden: false,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ProfileAchievementSummary {
    games: usize,
    unlocked: u32,
    total: u32,
    pct: u8,
}

fn summarize_achievements(state: &client::State) -> Option<ProfileAchievementSummary> {
    let mut games = 0usize;
    let mut unlocked = 0u32;
    let mut total = 0u32;
    for &(got, all) in state.achievements.values() {
        if all == 0 {
            continue;
        }
        games += 1;
        unlocked = unlocked.saturating_add(got.min(all));
        total = total.saturating_add(all);
    }
    if total == 0 {
        return None;
    }
    Some(ProfileAchievementSummary {
        games,
        unlocked,
        total,
        pct: achievement_unlock_pct(unlocked, total),
    })
}

fn profile_viewer(state: &client::State) -> SteamId {
    if state.phase == client::state::Phase::LoggedIn { state.steam_id } else { 0 }
}

fn profile_surface_subject(
    bp: &mut BigPicture, ui: &Ui, f: &mut Frame, page: Page, raw: SteamId,
) -> SteamId {
    let interactive = bp.page() == page && ui.is_enabled() && ui.is_visible();
    let backdrop_unbound = interactive
        && bp.profile.visit.is_none_or(|visit| visit.page_epoch != bp.page_focus_epoch);
    let (subject, retired_visit) = bp.profile.bind_stacked_visit(
        bp.page_focus_epoch, bp.stack.len(), &page, bp.slide < 0.0,
        profile_viewer(&f.app.state), raw, interactive,
    );
    if backdrop_unbound && subject != 0
        && native_profile_access(&f.app.state, subject) == ProfileContentAccess::Open
        && current_profile_info(&f.app.state, subject).is_some_and(|info| info.background.is_some())
    {
        ui.ctx().request_repaint();
    }
    let retired_access = interactive && bp.profile.bind_access_frame(
        bp.page_focus_epoch, subject, native_profile_access(&f.app.state, subject), can_fetch(&f.app.state),
    );
    if retired_visit || retired_access {
        bp.profile.comment_read = None;
        // Retire both a pending A/Enter and a held pointer from the preceding
        // owner or from a profile whose access changed on this frame. Let the next real frame select from the new registrations.
        bp.focus.current = None;
        bp.preferred = None;
        bp.focus.clear_page_geometry();
        f.x = false;
        f.y = false;
        f.rb = false;
        ui.memory_mut(|m| {
            if let Some(focus) = m.focused() { m.surrender_focus(focus); }
        });
        ui.ctx().request_repaint();
    }
    subject
}

fn profile_unavailable_reason(state: &client::State) -> &'static str {
    if profile_viewer(state) == 0 {
        t!("This page needs a connection to Steam.")
    } else {
        t!("The active account changed. Open this profile again.")
    }
}

fn set_focus(bp: &mut BigPicture, id: Id) {
    bp.focus.current = Some(id);
    bp.focus.by_pointer = false;
    bp.focus.moved = true;
    bp.preferred = Some(id);
}

fn boundary_pagination_focus(prev_id: Id, next_id: Id, fallback: Id, page: u32, pages: u32, went_prev: bool) -> Id {
    if went_prev {
        if page > 1 {
            prev_id
        } else if pages > 1 {
            next_id
        } else {
            fallback
        }
    } else if page < pages {
        next_id
    } else if page > 1 {
        prev_id
    } else {
        fallback
    }
}

fn back_empty(bp: &mut BigPicture, ui: &Ui, f: &Frame, y: f32, icon: &str, title: &str, body: &str) -> bool {
    bp.preferred = Some(Id::unique(("bp-empty", title)));
    empty(bp, ui, f, y, icon, title, body, Some((icons::CARET_LEFT, t!("Back")))) == Some(true)
}

fn local_player_games(state: &client::State, local: &local::LocalState) -> Vec<model::PlayerGame> {
    crate::offline_ui::personal_games(state, local)
        .iter()
        .map(|g| model::PlayerGame {
            app_id: g.app_id,
            name: g.name.clone(),
            playtime_minutes: g.playtime_minutes.unwrap_or(0),
            playtime_2weeks: 0,
            last_played: g.last_played,
            icon: None,
        })
        .collect()
}

enum ProfileGamesData {
    Loaded(Vec<model::PlayerGame>),
    Loading,
    Offline,
    Error(String),
}

fn resolve_profile_games(state: &client::State, local: &local::LocalState, id: SteamId, mine: bool) -> ProfileGamesData {
    // A previously loaded list is not proof of current disclosure. Check
    // the same visibility/friend relation as the parent before any cache.
    match native_profile_access(state, id) {
        ProfileContentAccess::Open => {}
        ProfileContentAccess::Offline => return ProfileGamesData::Offline,
        ProfileContentAccess::Unconfirmed => return ProfileGamesData::Loading,
        ProfileContentAccess::Private | ProfileContentAccess::FriendsOnly =>
            return ProfileGamesData::Error("private".into()),
    }
    if mine && current_profile_info(state, id).is_none() {
        let local_games = local_player_games(state, local);
        return if !can_fetch(state) || !local_games.is_empty() {
            ProfileGamesData::Loaded(local_games)
        } else {
            ProfileGamesData::Loading
        };
    }
    match state.player_games.get(&id) {
        Some(Ok(g)) if mine && g.is_empty() => ProfileGamesData::Loaded(local_player_games(state, local)),
        Some(Ok(g)) => ProfileGamesData::Loaded(g.clone()),
        Some(Err(e)) => ProfileGamesData::Error(e.clone()),
        None => ProfileGamesData::Loading,
    }
}

#[inline]
fn profile_button_height(s: f32, steam_skin: bool) -> f32 {
    if steam_skin {
        (zoo::BUTTON_HEIGHT_CSS * s).max(paint::MIN_HIT_TARGET_PX)
    } else {
        72.0 * s
    }
}

fn profile_button_width(ui: &Ui, icon: Option<&str>, label: &str, s: f32, steam_skin: bool) -> f32 {
    if steam_skin {
        let text = match icon.filter(|i| !i.is_empty()) {
            Some(ic) if !label.is_empty() => format!("{ic}  {label}"),
            Some(ic) => ic.to_owned(),
            None => label.to_owned(),
        };
        (paint::text_width(ui.painter(), &text, w::font(16.0 * s)) + zoo::BUTTON_PAD_X_CSS * 2.0 * s)
            .max(88.0 * s)
    } else {
        paint::pill_width(ui, icon.is_some(), label, s)
    }
}

/// Unified profile action button: crisp SteamOS `r=2px` `zoo::zoo_focus_button`
/// (white-inversion focus + `hide_ring()`) when `SteamGameMode` is active;
/// preserves exact Aurora `screens::button` pills when `AuroraDefault` is active.
#[allow(clippy::too_many_arguments)]
fn profile_button(
    bp: &mut BigPicture,
    ui: &Ui,
    f: &Frame,
    id: Id,
    at: egui::Pos2,
    min_w: f32,
    icon: Option<&str>,
    label: &str,
    kind: Kind,
) -> (Rect, super::focus::Hit) {
    if is_steam_skin(ui.ctx()) {
        let s = f.s;
        let h = profile_button_height(s, true);
        let wdt = profile_button_width(ui, icon, label, s, true).max(min_w);
        let rect = Rect::from_min_size(at, vec2(wdt, h));
        let hit = profile_steam_action_button(bp, ui, id, rect, ui.clip_rect(), icon, label, kind, s);
        return (rect, hit);
    }
    button(bp, ui, f, id, at, min_w, icon, label, kind, None)
}

#[allow(clippy::too_many_arguments)]
fn profile_steam_action_button(
    bp: &mut BigPicture, ui: &Ui, id: Id, rect: Rect, clip: Rect,
    icon: Option<&str>, label: &str, kind: Kind, scale: f32,
) -> super::focus::Hit {
    let (idle_state, destructive) = match kind {
        Kind::Primary => (zoo::ZooButtonState::PrimaryBlue, false),
        Kind::Play => (zoo::ZooButtonState::PrimaryGreen, false),
        Kind::Danger => (zoo::ZooButtonState::Idle, true),
        Kind::Muted => (zoo::ZooButtonState::MutedSecondary, false),
        Kind::Secondary => (zoo::ZooButtonState::Idle, false),
    };
    zoo::zoo_focus_button(ui, &mut bp.focus, id, rect, clip, icon, label, idle_state, destructive, true, scale)
}

fn profile_progress_bar(ui: &Ui, t: &Theme, rect: Rect, fraction: f32, steam_skin: bool, s: f32) {
    if steam_skin {
        zoo::paint_zoo_progress_bar(ui.painter(), rect, Some(fraction), 0.0, s);
    } else {
        paint::bar(ui, t, rect, fraction, false);
    }
}

// Keep the normal right-aligned action; when it crowds the title, place the
// action on its own line. The button's painter can wrap an oversized label.
fn steam_profile_section_header(at: egui::Pos2, width: f32, natural_button: f32, s: f32) -> (Rect, Rect) {
    let button_w = natural_button.min(width);
    let row_h = profile_button_height(s, true);
    let title_w = width - button_w - 24.0 * s;
    let stacked = title_w < 80.0 * s;
    let title = Rect::from_min_size(at, vec2(if stacked { width } else { title_w }, row_h));
    let button_y = if stacked { title.bottom() + 6.0 * s } else { at.y };
    let button_h = if natural_button > width { row_h.max(60.0 * s) } else { row_h };
    let button = Rect::from_min_size(pos2(at.x + width - button_w, button_y), vec2(button_w, button_h));
    (title, button)
}

/// Section heading with an optional right-aligned button.
#[allow(clippy::too_many_arguments)]
fn section_header_button(
    bp: &mut BigPicture,
    ui: &mut Ui,
    f: &Frame,
    left: f32,
    y: &mut f32,
    width: f32,
    title: &str,
    btn: Option<(Id, Option<&str>, &str)>,
) -> bool {
    let s = f.s;
    let steam_skin = is_steam_skin(ui.ctx());
    if let Some((id, icon, label)) = btn {
        let bw = profile_button_width(ui, icon, label, s, steam_skin);
        if steam_skin {
            if width <= 0.0 { return false; }
            let (lane, action) = steam_profile_section_header(pos2(left, *y), width, bw, s);
            let panel_clip = if action.width() < paint::MIN_HIT_TARGET_PX {
                ui.clip_rect().intersect(lane.union(action))
            } else {
                ui.clip_rect()
            };
            let hit = profile_steam_action_button(bp, ui, id, action, panel_clip, icon, label, Kind::Secondary, s);
            let p = ui.painter().with_clip_rect(lane);
            paint::line(&p, pos2(lane.left(), lane.center().y), Align2::LEFT_CENTER, title,
                w::font_bold(SpTypography::PAGE_TITLE * s), SpPalette::HIGH_EMPHASIS, lane.width());
            ui.painter().hline(left..=(left + width), action.bottom() + 8.0 * s,
                Stroke::new((1.0 * s).max(1.0), SpPalette::FIELD_SEPARATOR));
            *y = action.bottom() + 18.0 * s;
            return hit.activated;
        }
        let (r, hit) = profile_button(bp, ui, f, id, pos2(left + width - bw, *y), bw, icon, label, Kind::Secondary);
        paint::line(ui.painter(), pos2(left, r.center().y), Align2::LEFT_CENTER, title,
            w::font_bold(30.0 * s), f.t.text, (width - bw - 24.0 * s).max(80.0 * s));
        *y = r.bottom() + 18.0 * s;
        hit.activated
    } else {
        heading(ui, f, y, title);
        false
    }
}

fn lang() -> String {
    i18n::language().steam_name().to_string()
}

/// Parse a desktop `"profile"` navigation argument into a native Big Picture page.
pub(crate) fn parse_route(my_id: SteamId, arg: Option<&str>) -> (Page, Option<EditSection>) {
    if let Some(rest) = arg.and_then(|a| a.strip_prefix("edit"))
        && (rest.is_empty() || rest.starts_with('/'))
    {
        return (Page::ProfileEdit, Some(EditSection::from_arg(rest.trim_start_matches('/'))));
    }
    let mut parts = arg.unwrap_or_default().split('/').peekable();
    let parsed_id: Option<SteamId> = parts.peek().and_then(|a| a.parse().ok());
    if parsed_id.is_some() || parts.peek() == Some(&"") {
        parts.next();
    }
    let id = parsed_id.filter(|id| *id != 0).unwrap_or(my_id);
    let page = match parts.next() {
        Some("games") => Page::ProfileGames(id),
        Some("badges") => Page::ProfileBadges(id),
        Some("reviews") => Page::ProfileReviews(id),
        Some("groups") => Page::ProfileGroups(id),
        Some("cards") => {
            let app = parts.next().and_then(|a| a.parse().ok()).unwrap_or(0);
            let foil = parts.next() == Some("foil");
            Page::ProfileCards(id, app, foil)
        }
        _ => Page::Profile(id),
    };
    (page, None)
}

fn open_game(bp: &mut BigPicture, f: &Frame, app: AppId) {
    let owned = f.app.state.apps.as_ref().is_some_and(|a| a.contains_key(&app));
    bp.open(if owned { Page::Game(app) } else { Page::StoreApp(app) }, f.now);
}

fn profile_link_feedback(
    raw: &str, blocked: bool, open: impl FnOnce(&str) -> bool, copy: impl FnOnce(String),
) -> Option<Action> {
    let Some(url) = crate::links::safe_web_target(raw) else {
        return Some(Action::Toast(t!("This web link is invalid or not allowed.").into()));
    };
    if blocked {
        copy(url.to_string());
        return Some(Action::Toast(t!("Copy link").into()));
    }
    (!open(url.as_str())).then(|| Action::Toast(t!("Couldn't open the browser. Check your default browser and try again.").into()))
}

fn open_profile_link(ctx: &egui::Context, actions: &mut Vec<Action>, url: &str) {
    actions.extend(profile_link_feedback(url, crate::links::external_browser_blocked_in_session(), crate::links::open_http, |text| ctx.copy_text(text)));
}

fn open_badge(bp: &mut BigPicture, ctx: &egui::Context, id: SteamId, badge: &model::Badge, now: f64, actions: &mut Vec<Action>) {
    match card_set_of(&badge.url) {
        Some((app, foil)) => bp.open(Page::ProfileCards(id, app, foil), now),
        None if !badge.url.is_empty() => {
            open_profile_link(ctx, actions, &badge.url);
        }
        None => {
            let title = badge.title.trim();
            let detail = badge.detail.trim();
            let msg = if !title.is_empty() && !detail.is_empty() {
                format!("{title} · {detail}")
            } else if !title.is_empty() {
                title.to_owned()
            } else {
                t!("No additional badge details available").to_owned()
            };
            actions.push(Action::Toast(msg));
        }
    }
}

/// Steam-style level ring; color steps every 10 levels.
fn paint_level_badge(p: &egui::Painter, t: &Theme, center: egui::Pos2, level: u32, s: f32, steam_skin: bool) {
    let colors = [0x9B9B9B, 0xC02942, 0xD95B43, 0xFECC23, 0x467A3C, 0x4E8DDB, 0x7652C9, 0xC252C9, 0x542437, 0x997C52];
    let c = colors[(level as usize / 10) % colors.len()];
    let color = Color32::from_rgb((c >> 16) as u8, (c >> 8) as u8, c as u8);
    let fill = if steam_skin { STEAM_BG_VIEWPORT } else { t.chrome.gamma_multiply(0.85) };
    let text_col = if steam_skin { STEAM_TEXT_PRIMARY } else { t.text };
    p.circle_filled(center, 22.0 * s, fill);
    p.circle_stroke(center, 22.0 * s, Stroke::new(3.0 * s, color));
    p.text(center, Align2::CENTER_CENTER, level.to_string(), w::font_bold(17.0 * s), text_col);
}

/// Strip Steam HTML/BBCode tags into readable plain text for Big Picture painter.
fn plain_markup(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut in_tag = false;
    let mut tag = String::new();
    for ch in raw.chars() {
        match ch {
            '<' => {
                in_tag = true;
                tag.clear();
            }
            '>' if in_tag => {
                in_tag = false;
                let low = tag.trim().to_ascii_lowercase();
                if low == "br" || low == "br/" || low == "br /" || low == "/p" || low == "/div" {
                    out.push('\n');
                }
            }
            _ if in_tag => tag.push(ch),
            _ => out.push(ch),
        }
    }
    out.replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&nbsp;", " ")
        .trim()
        .to_string()
}

fn native_profile_access(state: &client::State, id: SteamId) -> ProfileContentAccess {
    let viewer = profile_viewer(state);
    profile_subject_access(state, (viewer != 0).then_some(viewer), id, can_fetch(state))
}

fn ensure_profile_loaded(bp: &mut BigPicture, f: &Frame, id: SteamId) -> (bool, ProfileContentAccess) {
    let mine = id != 0 && id == profile_viewer(&f.app.state);
    let access = native_profile_access(&f.app.state, id);
    let online = can_fetch(&f.app.state);
    if id != 0 && online && current_profile_info(&f.app.state, id).is_none()
        && bp.profile.requested.insert(id)
    {
        f.app.client.send(Command::LoadProfile { steam_id: id });
    }
    if online && access == ProfileContentAccess::Open && current_profile_info(&f.app.state, id).is_some()
        && !f.app.state.player_games.contains_key(&id) && bp.profile.games_requested.insert(id)
    {
        f.app.client.send(Command::LoadPlayerGames { steam_id: id, language: lang() });
    }
    (mine, access)
}

fn profile_access_back(
    bp: &mut BigPicture, ui: &Ui, f: &Frame, y: f32, id: SteamId, access: ProfileContentAccess,
) {
    use ProfileContentAccess::*;
    let (icon, title, body) = match access {
        FriendsOnly => (icons::LOCK_SIMPLE, t!("This profile is visible to friends only"),
            t!("Games, inventory and friends are hidden by its owner.")),
        Private => (icons::LOCK_SIMPLE, t!("This profile is private"),
            t!("Games, inventory and friends are hidden by its owner.")),
        Offline => (icons::PLUGS, offline_status_label(&f.app.state),
            t!("This page needs a connection to Steam.")),
        Unconfirmed if bp.profile.requested.contains(&id) =>
            (icons::USER_CIRCLE, t!("Loading…"), ""),
        Unconfirmed => (icons::USER_CIRCLE, t!("Couldn't open this profile"), ""),
        Open => return,
    };
    if back_empty(bp, ui, f, y, icon, title, body) {
        bp.back(f.now);
        return;
    }
    if access == Unconfirmed && current_profile_info(&f.app.state, id).is_some()
        && !bp.profile.requested.contains(&id)
        && can_fetch(&f.app.state) && ui.is_enabled() && ui.is_visible()
    {
        let retry = Id::unique(("bp-prof-retry", id));
        let (_, hit) = profile_button(bp, ui, f, retry,
            pos2(f.view.left() + f.pad, y + 300.0 * f.s),
            140.0 * f.s, None, t!("Retry"), Kind::Secondary);
        if hit.activated && bp.profile.requested.insert(id) {
            f.app.client.send(Command::LoadProfile { steam_id: id });
        }
    }
}

fn profile_identity_persona(state: &client::State, id: SteamId) -> model::Persona {
    if id != 0 && id == state.steam_id && super::settings::account_avatar_snapshot(
        state, state.account == "demo", false,
    ).and_then(|(_, me)| me).is_none() {
        return model::Persona { steam_id: id, ..Default::default() };
    }
    profile_persona(state, id)
}

fn profile_avatar_motion(state: &client::State, id: SteamId) -> Option<(Option<&str>, Option<&str>)> {
    // The preview fixture has no CM epoch. Preserve its explicitly synthetic
    // assets without letting it serve as a fallback for a real login.
    if state.account == "demo" && profile_viewer(state) != 0 && id != 0 {
        let p = state.profiles.get(&id).filter(|p| p.steam_id == id)?;
        return Some((p.animated_avatar.as_deref(), p.avatar_frame.as_deref()));
    }
    state.current_profile_avatar_motion(id)
}

fn profile_display_name(state: &client::State, id: SteamId) -> String {
    if id == 0 {
        return t!("Unknown").to_string();
    }
    let persona = profile_identity_persona(state, id);
    // An unscoped AccountInfo string / a contact's local alias is not the
    // confirmed public profile name of the current account.
    let display = if id == state.steam_id { persona.name } else { persona.display_name() };
    let trimmed = display.trim();
    if id == state.steam_id && !trimmed.is_empty() && trimmed.eq_ignore_ascii_case(state.account.trim()) {
        return t!("Unknown").to_string();
    }
    if !trimmed.is_empty() && trimmed != "0" && trimmed != id.to_string() {
        trimmed.to_string()
    } else {
        t!("Friend {id}", id = id)
    }
}

// ============================================================================
// Main Native Profile Page (`Page::Profile(SteamId)`)
// ============================================================================

// The header and grid are separate geometry groups. A layout/scroll change must
// not turn their controller edge into a jump to a banner or the shell chrome.
fn own_profile_edge(id: SteamId, src: Option<Id>, dir: Option<Dir>, rb: bool, cols: usize) -> Option<Id> {
    let edit = Id::unique(("bp-prof-edit", id));
    let copy = Id::unique(("bp-prof-copy", id));
    let link = |key: &str| Id::unique(("bp-prof-link", id, key));
    let header = src.is_none() || src == Some(edit) || src == Some(copy);
    if header && (rb || dir == Some(Dir::Down)) { return Some(link("inventory")); }
    if dir == Some(Dir::Right) && (src.is_none() || src == Some(edit)) { return Some(copy); }
    if dir == Some(Dir::Right) && src == Some(copy) { return Some(link("inventory")); }
    if dir == Some(Dir::Left) && src == Some(copy) { return Some(edit); }
    if dir == Some(Dir::Up) && ["inventory", "badges", "reviews"].iter().take(cols)
        .any(|key| src == Some(link(key))) { return Some(edit); }
    None
}

fn sync_profile_focus(hit: &super::focus::Hit, controller: bool) {
    if controller && hit.focused && let Some(response) = &hit.response && response.enabled() {
        response.request_focus();
    }
}

#[derive(Clone, Copy)]
struct ProfileHeroGeometry {
    card: Rect,
    avatar: Rect,
    text_left: f32,
    text_right: f32,
    title_y: f32,
    detail_y: f32,
    title_width: f32,
    compact_level: Option<(egui::Pos2, f32)>,
}

impl ProfileHeroGeometry {
    fn measure(origin: egui::Pos2, width: f32, scale: f32, summary_lines: usize, level: bool) -> Self {
        let width = width.max(0.0);
        let badge_reserve = if level { 64.0 * scale } else { 0.0 };
        let side_text = width - (26.0 + 156.0 + 24.0 + 28.0) * scale;
        let (avatar, text_left, text_right, title_y, detail_y, title_width, compact_level) =
            if side_text >= 112.0 * scale + badge_reserve {
                let avatar = Rect::from_min_size(origin + vec2(26.0 * scale, 26.0 * scale), vec2(156.0 * scale, 156.0 * scale));
                let text_left = avatar.right() + 24.0 * scale;
                (avatar, text_left, origin.x + width - 28.0 * scale,
                    origin.y + 28.0 * scale, origin.y + 74.0 * scale, side_text - badge_reserve, None)
            } else {
                let pad = (26.0 * scale).min(width * 0.14);
                let text_left = origin.x + pad;
                let text_right = origin.x + width - pad;
                let text_width = (text_right - text_left).max(0.0);
                let badge_scale = if level { (text_width / 80.0).min(scale) } else { 0.0 };
                let avatar_side = (text_width - 56.0 * badge_scale).max(0.0).min(124.0 * scale);
                let row_top = origin.y + 26.0 * scale;
                let row_height = avatar_side.max(48.0 * badge_scale);
                let avatar = Rect::from_min_size(pos2(text_left, row_top), vec2(avatar_side, avatar_side));
                let compact_level = (badge_scale > 0.0)
                    .then_some((pos2(text_right - 24.0 * badge_scale, row_top + row_height * 0.5), badge_scale));
                let title_y = row_top + row_height + 16.0 * scale;
                (avatar, text_left, text_right, title_y, title_y + 46.0 * scale, text_width, compact_level)
            };
        let h = (224.0 + summary_lines.saturating_sub(1) as f32 * 24.0) * scale
            + (detail_y - origin.y - 74.0 * scale).max(0.0);
        Self { card: Rect::from_min_size(origin, vec2(width, h)), avatar,
            text_left, text_right, title_y, detail_y, title_width, compact_level }
    }
}

/// A name-only presence is informative, not a game link. Include the actual
/// app in focus identity so a replacement cannot inherit the old target.
fn profile_running_game_target(subject: SteamId, persona: &model::Persona) -> Option<(AppId, Id)> {
    if subject == 0 || persona.steam_id != subject {
        return None;
    }
    let app = persona.game_app_id.filter(|app| *app != 0)?;
    Some((app, Id::unique(("bp-prof-ingame", subject, app))))
}

pub(super) fn profile_page(bp: &mut BigPicture, ui: &mut Ui, f: &mut Frame, top: f32, raw_id: SteamId) -> f32 {
    // The overlay owns input and identity while a PIN/authentication transition
    // covers this card. Do not rebind the original visit or request anything.
    if bp.pin_modal_open() || f.app.login.cancelling || f.app.login.signing_in.is_some() {
        return 360.0 * f.s;
    }
    let id = profile_surface_subject(bp, ui, f, Page::Profile(raw_id), raw_id);
    let s = f.s;
    if id == 0 {
        if back_empty(bp, ui, f, top + 24.0 * s, icons::USER_CIRCLE, t!("Couldn't open this profile"), profile_unavailable_reason(&f.app.state)) {
            bp.back(f.now);
        }
        return 360.0 * s;
    }
    let (mine, access) = ensure_profile_loaded(bp, f, id);
    let open = access == ProfileContentAccess::Open;
    let online = can_fetch(&f.app.state);
    let left = f.view.left() + f.pad;
    let width = (f.view.width() - 2.0 * f.pad).min(1380.0 * s);
    let mut y = top + 24.0 * s;

    let persona = profile_identity_persona(&f.app.state, id);
    let observed = bp.profile.observed_presence(&f.app.state, id);
    let info = open.then(|| current_profile_info(&f.app.state, id)).flatten().cloned();
    let name = profile_display_name(&f.app.state, id);
    let level = if f.app.demo && mine {
        f.app.state.level
    } else if open && info.is_some() {
        f.app.state.badges.get(&id).and_then(|r| r.as_ref().ok()).map(|b| b.level)
    } else {
        None
    };

    // ---- Hero Identity Card ----
    let steam_skin = is_steam_skin(ui.ctx());
    let skin_t = steam_skin.then(|| super::steam_skin_modals::steam_surface_theme(&f.t));
    let semantic = mine && open && online && steam_skin && !bp.profile.comment_open;
    if semantic {
        let dir = bp.focus.last_dir;
        let source = if dir.is_some() { bp.focus.direction_source_id() } else { bp.focus.current };
        let cols = if width >= 920.0 * s { 3 } else { 2 };
        if let Some(next) = own_profile_edge(id, source, dir, f.rb, cols) {
            bp.focus.redirect_direction(next);
        }
    }
    let summary_text = info.as_ref().map(|i| plain_markup(&i.summary));
    let summary_lines = summary_text
        .as_deref()
        .filter(|s| !s.is_empty())
        .map(|s| ((s.len() as f32 / 68.0).ceil() as usize).clamp(1, 3))
        .unwrap_or(1);
    let hero = ProfileHeroGeometry::measure(pos2(left, y), width, s, summary_lines, level.is_some());
    let hero_rect = hero.card;
    if hero_rect.is_positive() && hero_rect.intersects(ui.clip_rect()) {
        let pt = skin_t.as_ref().unwrap_or(&f.t);
        let p = ui.painter().with_clip_rect(hero_rect);
        let hero_rad = paint::radius(surface_radius(18.0, steam_skin, s));
        p.rect_filled(hero_rect, hero_rad, surface_card_fill(&f.t, steam_skin, 0.84));
        p.rect_stroke(hero_rect, hero_rad, surface_border(steam_skin, 26), egui::StrokeKind::Inside);

        let av_outer = hero.avatar;
        let av_inner = av_outer.shrink((12.0 * s).min(av_outer.width() * 0.12));
        let (animated, frame) = open.then(|| profile_avatar_motion(&f.app.state, id)).flatten().unwrap_or_default();
        let still = persona.avatar_hash.as_deref()
            .filter(|hash| !hash.is_empty() && !hash.bytes().all(|b| b == b'0'))
            .map(|hash| art::avatar_full(Some(hash)));
        let avatar_url = animated.or(still.as_deref());
        let av_rad = paint::radius(surface_radius(10.0, steam_skin, s));
        if !avatar_url.is_some_and(|url| w::paint_cover(ui, av_inner, url, av_rad)) {
            paint::skeleton(ui, pt, av_inner, av_rad);
        }
        let status_col = observed.as_ref().map_or(pt.text_faint, |p| profile_presence_color(p, &f.t, steam_skin));
        if let Some(frame) = frame {
            w::paint_cover(ui, av_outer, frame, CornerRadius::ZERO);
        } else {
            ui.painter().rect_stroke(
                av_inner.expand(1.5 * s),
                paint::radius(if steam_skin { 2.0 * s } else { 11.0 * s }),
                Stroke::new(3.0 * s, status_col),
                egui::StrokeKind::Outside,
            );
        }

        let tx = hero.text_left;
        let tw = hero.text_right - tx;
        let p = &p;
        let name_font = w::font_bold(34.0 * s);
        let name_galley = paint::layout_line(p, &name, name_font, SpPalette::HIGH_EMPHASIS, hero.title_width);
        let nw = name_galley.size().x.min(hero.title_width);
        paint::line_galley(p, pos2(tx, hero.title_y), Align2::LEFT_TOP, &name, name_galley, SpPalette::HIGH_EMPHASIS);
        if let Some(lvl) = level {
            let (center, badge_scale) = hero.compact_level.unwrap_or((pos2(tx + nw + 32.0 * s, hero_rect.top() + 47.0 * s), s));
            paint_level_badge(p, pt, center, lvl, badge_scale, steam_skin);
        }

        let mut ty = hero.detail_y;
        if let Some(i) = &info {
            let sub: Vec<&str> = [i.real_name.as_str(), i.location.as_str()].into_iter().filter(|x| !x.is_empty()).collect();
            if !sub.is_empty() {
                paint::line(p, pos2(tx, ty), Align2::LEFT_TOP, &sub.join("  ·  "), w::font(18.0 * s), pt.text_dim, tw);
                ty += 26.0 * s;
            }
        }
        let status_str = if online && open {
            observed.as_ref().map_or_else(|| t!("Unknown").to_string(), |p| {
                if !mine && f.app.state.friends.get(&id) != Some(&Relationship::Friend)
                    && p.state == model::PersonaState::Offline { t!("Offline").to_string() }
                else { crate::shell::status_text(&f.app.state, p) }
            })
        } else if !online {
            offline_status_label(&f.app.state).to_string()
        } else {
            String::new()
        };
        paint::line(p, pos2(tx, ty), Align2::LEFT_TOP, &status_str, w::font_semibold(18.5 * s), status_col, tw);
        ty += 30.0 * s;

        match summary_text.as_deref() {
            Some(s_txt) if !s_txt.is_empty() => {
                let wr = paint::wrapped(p, pos2(tx, ty), s_txt, w::font(17.5 * s), pt.text, tw, 3);
                ty = wr.bottom() + 8.0 * s;
            }
            Some(_) => {
                paint::line(p, pos2(tx, ty), Align2::LEFT_TOP, t!("No profile summary yet."), w::font(17.0 * s), pt.text_faint, tw);
                ty += 24.0 * s;
            }
            None if !online => {
                paint::line(p, pos2(tx, ty), Align2::LEFT_TOP, offline_status_label(&f.app.state), w::font(17.0 * s), pt.away, tw);
                ty += 24.0 * s;
            }
            None if !open => {}
            None => {
                paint::skeleton(ui, pt, Rect::from_min_size(pos2(tx, ty + 4.0 * s), vec2((tw * 0.65).min(420.0 * s), 14.0 * s)), paint::radius(surface_radius(4.0, steam_skin, s)));
                ty += 26.0 * s;
            }
        }
        if let Some(since) = info.as_ref().and_then(|i| i.member_since) {
            paint::line(
                p,
                pos2(tx, ty.min(hero_rect.bottom() - 28.0 * s)),
                Align2::LEFT_TOP,
                &t!("Member since {date}", date = ui::date(since)),
                w::font(15.5 * s),
                pt.text_faint,
                tw,
            );
        }
    }
    y = hero_rect.bottom() + 18.0 * s;

    // ---- Action buttons row ----
    let mut bx = left;
    let mut row_bottom = y;
    let relationship = client::chat_delivery::current_peer_relationship(&f.app.state, f.app.state.steam_id, id);
    let can_message = relationship.is_ok();
    let first_id = if mine {
        Id::unique(("bp-prof-edit", id))
    } else if can_message {
        Id::unique(("bp-prof-msg", id))
    } else {
        Id::unique(("bp-prof-web", id))
    };
    if !mine && !can_message && bp.focus.current == Some(Id::unique(("bp-prof-msg", id))) {
        // A relationship disappearing under focus must not apply the old A
        // press to the action that now occupies this position.
        let _ = bp.focus.take_press();
        bp.focus.redirect_direction(first_id);
    }
    bp.preferred.get_or_insert(first_id);
    if mine {
        let (r, hit) = profile_button(bp, ui, f, first_id, pos2(bx, y), 0.0, Some(icons::NOTE), t!("Edit profile"), Kind::Primary);
        sync_profile_focus(&hit, semantic && !bp.focus.by_pointer && (bp.focus.moved || ui.memory(|m| m.focused().is_none())));
        if hit.activated {
            bp.profile.edit.section = EditSection::General;
            bp.open(Page::ProfileEdit, f.now);
        }
        bx = r.right() + 14.0 * s;
        row_bottom = row_bottom.max(r.bottom());
    } else {
        if can_message {
            let (r, hit) = profile_button(bp, ui, f, first_id, pos2(bx, y), 0.0, Some(icons::CHAT), t!("Send a message"), Kind::Primary);
            if hit.activated {
                bp.open(Page::Chat(ChatTarget::Friend(id)), f.now);
            }
            bx = r.right() + 14.0 * s;
            row_bottom = row_bottom.max(r.bottom());
        }
        let web_w = profile_button_width(ui, Some(icons::EXTERNAL), t!("View on Steam"), s, steam_skin);
        if bx + web_w > left + width {
            bx = left;
            y = row_bottom + 14.0 * s;
        }
        let (r, hit) = profile_button(bp, ui, f, Id::unique(("bp-prof-web", id)), pos2(bx, y), 0.0, Some(icons::EXTERNAL), t!("View on Steam"), Kind::Secondary);
        if hit.activated {
            crate::links::open_page(ui.ctx(), &format!("https://steamcommunity.com/profiles/{id}"));
        }
        bx = r.right() + 14.0 * s;
        row_bottom = row_bottom.max(r.bottom());
    }
    let copy_w = profile_button_width(ui, Some(icons::COPY), t!("Copy SteamID"), s, steam_skin);
    if bx + copy_w > left + width {
        bx = left;
        y = row_bottom + 14.0 * s;
    }
    let (r, copy_hit) = profile_button(bp, ui, f, Id::unique(("bp-prof-copy", id)), pos2(bx, y), 0.0, Some(icons::COPY), t!("Copy SteamID"), Kind::Secondary);
    sync_profile_focus(&copy_hit, semantic && !bp.focus.by_pointer && (bp.focus.moved || ui.memory(|m| m.focused().is_none())));
    if copy_hit.activated {
        ui.ctx().copy_text(id.to_string());
        f.actions.push(Action::Toast(t!("SteamID copied").into()));
    }
    y = row_bottom.max(r.bottom()) + 24.0 * s;
    if !mine && let Err(reason) = relationship {
        paint::line(ui.painter(), pos2(left, y - 12.0 * s), Align2::LEFT_TOP,
            &t!("Messaging unavailable: {reason}", reason = reason.label()),
            w::font(16.0 * s), skin_t.as_ref().unwrap_or(&f.t).text_dim, width);
        y += 24.0 * s;
    }

    // ---- Currently in game banner ----
    if let Some(persona) = observed.as_ref().filter(|p| p.in_game()) {
        let game = persona
            .game_name
            .clone()
            .or_else(|| persona.game_app_id.and_then(|g| f.app.state.app_name(g).map(String::from)))
            .unwrap_or_default();
        let rect = Rect::from_min_size(pos2(left, y), vec2(width, 98.0 * s));
        let target = profile_running_game_target(id, persona);
        let hit = target.map(|(_, focus_id)| bp.focus.item(ui, focus_id, rect, ui.clip_rect(), Place::Page));
        let ingame_rad = surface_radius(14.0, steam_skin, s);
        let ingame_col = if steam_skin { SpPalette::FRIEND_IN_GAME } else { f.t.in_game };
        if rect.intersects(ui.clip_rect()) {
            let pt = skin_t.as_ref().unwrap_or(&f.t);
            let p = ui.painter();
            let glow = hit.as_ref().map_or(0.0, |hit| hit.glow);
            p.rect_filled(rect, paint::radius(ingame_rad), surface_row_fill(&f.t, steam_skin, 0.84, glow));
            p.rect_stroke(rect, paint::radius(ingame_rad), Stroke::new(1.5 * s, ingame_col.gamma_multiply(0.55)), egui::StrokeKind::Inside);
            let mut tx = rect.left() + 20.0 * s;
            // Do not let an optional cover consume the title lane at high zoom.
            if let Some((app, _)) = target && rect.width() >= 361.0 * s {
                let img = Rect::from_center_size(pos2(rect.left() + 106.0 * s, rect.center().y), vec2(170.0 * s, 72.0 * s));
                let img_rad = paint::radius(surface_radius(8.0, steam_skin, s));
                if !w::paint_cover(ui, img, &art::header(app), img_rad) {
                    paint::skeleton(ui, pt, img, img_rad);
                }
                tx = img.right() + 22.0 * s;
            }
            let p = ui.painter();
            paint::line(p, pos2(tx, rect.top() + 22.0 * s), Align2::LEFT_TOP, &w::sentence_case(t!("CURRENTLY IN GAME")), w::font_semibold(15.5 * s), ingame_col, rect.right() - tx - 20.0 * s);
            paint::line(p, pos2(tx, rect.bottom() - 22.0 * s), Align2::LEFT_BOTTOM, &game, w::font_bold(24.0 * s), pt.text, rect.right() - tx - 20.0 * s);
        }
        if let (Some(hit), Some((app, _))) = (hit, target) {
            if hit.focused {
                apply_profile_focus_ring(bp, ui, rect, ingame_rad, None, steam_skin, s);
            }
            if hit.activated {
                open_game(bp, f, app);
            }
        }
        y += 116.0 * s;
    }

    if !open {
        profile_access_back(bp, ui, f, y, id, access);
        return y - top + 340.0 * s;
    }
    if !online || info.is_none() {
        // This is the authenticated owner's local-only readout; no remote
        // card, counters or actionable cloud links survive the link drop.
        y = profile_links_grid(bp, ui, f, left, y, width, id, true, false);
        y = profile_achievements(bp, ui, f, left, y, width, id);
        y = profile_recent_games(bp, ui, f, left, y, width, id, true);
        return y - top + 48.0 * s;
    }

    bp.profile.request_social(&f.app.state, &f.app.client, id);
    if online && bp.profile.showcase_requested.insert(id) {
        f.app.client.send(Command::LoadInventory { steam_id: id, app_id: 753, context_id: 6, language: lang() });
    }

    // ---- Profile Quick Links / Stats Grid ----
    y = profile_links_grid(bp, ui, f, left, y, width, id, mine, true);
    y += 28.0 * s;

    // ---- Level & Badges Preview ----
    y = profile_badges_strip(bp, ui, f, left, y, width, id);

    // ---- Achievements Summary (own profile, works offline from cache) ----
    if mine {
        y = profile_achievements(bp, ui, f, left, y, width, id);
    }

    // ---- Recent Activity ----
    y = profile_recent_games(bp, ui, f, left, y, width, id, mine);

    // ---- Item Showcase ----
    y = profile_showcase(bp, ui, f, left, y, width, id);

    // ---- Most Played ----
    y = profile_most_played(bp, ui, f, left, y, width, id);

    // ---- Friends Preview (own profile) ----
    if mine {
        y = profile_friends_preview(bp, ui, f, left, y, width);
    }

    // ---- Comments ----
    let comment_input = bp.page() == Page::Profile(raw_id) && ui.is_enabled() && ui.is_visible();
    y = profile_comments(bp, ui, f, left, y, width, id, mine, comment_input);

    y - top + 48.0 * s
}

fn profile_links_grid(bp: &mut BigPicture, ui: &mut Ui, f: &mut Frame, left: f32, mut y: f32, width: f32, id: SteamId, mine: bool, online: bool) -> f32 {
    let s = f.s;
    let owned = f.app.state.apps.as_ref().map(|a| a.values().filter(|a| !a.is_dlc()).count());
    let local_fallback = if mine {
        let n = crate::offline_ui::personal_games(&f.app.state, &f.app.local).len();
        (n > 0).then(|| n.to_string())
    } else {
        None
    };
    let games = if !online {
        local_fallback.clone().unwrap_or_default()
    } else { match f.app.state.player_games.get(&id) {
        Some(Ok(g)) if mine && g.is_empty() => owned.map(|n| n.to_string()).or(local_fallback).unwrap_or_default(),
        Some(Ok(g)) => g.len().to_string(),
        Some(Err(_)) if mine => owned.map(|n| n.to_string()).or(local_fallback).unwrap_or_else(|| "—".into()),
        Some(Err(_)) => "—".into(),
        None if mine => owned.map(|n| n.to_string()).or(local_fallback).unwrap_or_default(),
        None => String::new(),
    }};
    let items: u64 = match f.app.state.inventory_apps.get(&id) {
        Some(Ok(apps)) => apps
            .iter()
            .flat_map(|a| a.contexts.iter())
            .fold(0u64, |acc, c| acc.saturating_add(c.2 as u64)),
        _ => f.app.state.inventories
            .iter()
            .filter(|(k, _)| k.0 == id)
            .fold(0u64, |acc, (_, v)| acc.saturating_add(v.total as u64)),
    };
    let badges = match f.app.state.badges.get(&id) {
        Some(Ok(b)) if !b.items.is_empty() => b.items.len().to_string(),
        _ => String::new(),
    };
    let reviews = match f.app.state.reviews.get(&(id, 1)) {
        Some(Ok(r)) if r.total > 0 => r.total.to_string(),
        _ => String::new(),
    };
    let groups = match f.app.state.groups.get(&id) {
        Some(Ok(g)) if !g.is_empty() => g.len().to_string(),
        _ => String::new(),
    };
    let friends_count = if mine { f.app.state.friend_count().to_string() } else { String::new() };

    enum Target {
        Page(Page),
        Tab(Tab),
        Web(String),
    }

    let mut entries = [
        ("games", icons::BOOKS, t!("Games"), games, Target::Page(Page::ProfileGames(id))),
        ("badges", icons::MEDAL, t!("Badges"), badges, Target::Page(Page::ProfileBadges(id))),
        ("reviews", icons::THUMBS_UP, t!("Reviews"), reviews, Target::Page(Page::ProfileReviews(id))),
        ("groups", icons::USERS_THREE, t!("Groups"), groups, Target::Page(Page::ProfileGroups(id))),
        ("inventory", icons::BACKPACK, t!("Inventory"), if items > 0 { items.to_string() } else { String::new() }, Target::Page(Page::Embedded("inventory".into(), Some(id.to_string())))),
        ("friends", icons::USERS, t!("Friends"), friends_count, if mine { Target::Tab(Tab::Friends) } else { Target::Web(format!("https://steamcommunity.com/profiles/{id}/friends/")) }),
        ("screenshots", icons::CAMERA, t!("Screenshots"), String::new(), Target::Page(Page::Embedded("user_files".into(), Some(format!("{id}/screenshots"))))),
        ("workshop", icons::CUBE, t!("Workshop items"), String::new(), Target::Page(Page::Embedded("user_files".into(), Some(format!("{id}/workshop"))))),
        ("guides", icons::BOOKS, t!("Guides"), String::new(), Target::Page(Page::Embedded("user_files".into(), Some(format!("{id}/guides"))))),
    ];

    let cols = if width >= 920.0 * s { 3 } else { 2 };
    let gap = 14.0 * s;
    let cell_w = (width - gap * (cols - 1) as f32) / cols as f32;
    let cell_h = 66.0 * s;
    let steam_skin = is_steam_skin(ui.ctx());
    let cell_rad = surface_radius(12.0, steam_skin, s);
    if steam_skin && mine && online { entries.swap(0, 4); } // Inventory is the online controller entry tile.
    let shown = if online { &entries[..] } else { &entries[..1] };
    for row in shown.chunks(cols) {
        for (c, (key, icon, label, count, target)) in row.iter().enumerate() {
            let rect = Rect::from_min_size(pos2(left + c as f32 * (cell_w + gap), y), vec2(cell_w, cell_h));
            let hit = bp.focus.item(ui, Id::unique(("bp-prof-link", id, *key)), rect, ui.clip_rect(), Place::Page);
            sync_profile_focus(&hit, steam_skin && mine && !bp.profile.comment_open && !bp.focus.by_pointer
                && (bp.focus.moved || ui.memory(|m| m.focused().is_none())));
            if rect.intersects(ui.clip_rect()) {
                let p = ui.painter();
                let steam_foc = steam_skin && hit.focused;
                let cell_bg = if steam_foc {
                    SpPalette::FOCUS_BG
                } else {
                    surface_row_fill(&f.t, steam_skin, 0.80, hit.glow)
                };
                let icon_col = if steam_foc {
                    SpPalette::FOCUS_INK
                } else if steam_skin {
                    SpPalette::BLUE_8
                } else {
                    f.t.accent
                };
                let lbl_col = if steam_foc {
                    SpPalette::FOCUS_INK
                } else if steam_skin {
                    SpPalette::HIGH_EMPHASIS
                } else {
                    f.t.text
                };
                let cnt_col = if steam_foc {
                    SpPalette::GREYNEUTRAL_6
                } else if steam_skin {
                    SpPalette::GREYNEUTRAL_12
                } else {
                    f.t.text_dim
                };
                let trail_col = if steam_foc {
                    SpPalette::FOCUS_INK
                } else if steam_skin {
                    SpPalette::GREYNEUTRAL_11
                } else {
                    f.t.text_faint
                };
                p.rect_filled(rect, paint::radius(cell_rad), cell_bg);
                if !steam_foc {
                    p.rect_stroke(rect, paint::radius(cell_rad), surface_border(steam_skin, 20), egui::StrokeKind::Inside);
                }
                p.text(pos2(rect.left() + 24.0 * s, rect.center().y), Align2::CENTER_CENTER, *icon, w::font(22.0 * s), icon_col);
                let right_pad = if !count.is_empty() { 76.0 * s } else { 36.0 * s };
                paint::line(p, pos2(rect.left() + 48.0 * s, rect.center().y), Align2::LEFT_CENTER, label, w::font_semibold(19.5 * s), lbl_col, rect.width() - 48.0 * s - right_pad);
                if !count.is_empty() {
                    p.text(pos2(rect.right() - 18.0 * s, rect.center().y), Align2::RIGHT_CENTER, count, w::font_bold(19.0 * s), cnt_col);
                } else if matches!(target, Target::Web(_)) {
                    p.text(pos2(rect.right() - 18.0 * s, rect.center().y), Align2::RIGHT_CENTER, icons::EXTERNAL, w::font(16.0 * s), trail_col);
                } else {
                    p.text(pos2(rect.right() - 18.0 * s, rect.center().y), Align2::RIGHT_CENTER, icons::CARET_RIGHT, w::font(16.0 * s), trail_col);
                }
            }
            if hit.focused {
                if steam_skin {
                    bp.focus.hide_ring();
                } else {
                    bp.focus.ring_around(rect, cell_rad);
                }
            }
            if hit.activated {
                match target {
                    Target::Page(p) => bp.open(p.clone(), f.now),
                    Target::Tab(tab) => bp.switch_tab(*tab, f.now, true),
                    Target::Web(url) => {
                        crate::links::open_page(ui.ctx(), url);
                    }
                }
            }
        }
        y += cell_h + gap;
    }
    y
}

fn profile_badges_strip(bp: &mut BigPicture, ui: &mut Ui, f: &mut Frame, left: f32, mut y: f32, width: f32, id: SteamId) -> f32 {
    let badges = f.app.state.badges.get(&id).cloned();
    if let Some(Err(error)) = &badges {
        if section_header_button(bp, ui, f, left, &mut y, width, t!("Badges"),
            Some((Id::unique(("bp-prof-all-badges", id)), None, t!("See all")))) {
            bp.open(Page::ProfileBadges(id), f.now);
        }
        let reason = if error == "private" { t!("These badges are hidden") } else { t!("Unavailable") };
        paint::line(ui.painter(), pos2(left, y), Align2::LEFT_TOP, reason, w::font(18.0 * f.s), f.t.text_dim, width);
        return y + 40.0 * f.s;
    }
    let Some(Ok(b)) = badges else { return y; };
    let s = f.s;
    if section_header_button(
        bp,
        ui,
        f,
        left,
        &mut y,
        width,
        t!("Badges"),
        Some((Id::unique(("bp-prof-all-badges", id)), None, t!("See all"))),
    ) {
        bp.open(Page::ProfileBadges(id), f.now);
    }

    // Level + XP progress card
    let steam_skin = is_steam_skin(ui.ctx());
    let skin_t = steam_skin.then(|| super::steam_skin_modals::steam_surface_theme(&f.t));
    let pt = skin_t.as_ref().unwrap_or(&f.t);
    let card_rad = surface_radius(14.0, steam_skin, s);
    let card = Rect::from_min_size(pos2(left, y), vec2(width, 94.0 * s));
    if card.intersects(ui.clip_rect()) {
        let p = ui.painter();
        p.rect_filled(card, paint::radius(card_rad), surface_card_fill(&f.t, steam_skin, 0.82));
        if steam_skin {
            p.rect_stroke(card, paint::radius(card_rad), Stroke::new(1.0, STEAM_BORDER), egui::StrokeKind::Inside);
        }
        paint_level_badge(p, pt, pos2(card.left() + 42.0 * s, card.center().y), b.level, s, steam_skin);
        let tx = card.left() + 82.0 * s;
        let sub = [b.xp.as_str(), b.next.as_str()].into_iter().filter(|x| !x.is_empty()).collect::<Vec<_>>().join("  ·  ");
        paint::line(p, pos2(tx, card.top() + 18.0 * s), Align2::LEFT_TOP, &t!("Level {n}", n = b.level), w::font_bold(22.0 * s), pt.text, card.right() - tx - 24.0 * s);
        if !sub.is_empty() {
            paint::line(p, pos2(tx, card.top() + 46.0 * s), Align2::LEFT_TOP, &sub, w::font(16.0 * s), pt.text_dim, card.right() - tx - 24.0 * s);
        }
        if !b.next.is_empty() {
            let track = Rect::from_min_size(pos2(tx, card.bottom() - 18.0 * s), vec2((card.right() - tx - 28.0 * s).min(460.0 * s), 6.0 * s));
            profile_progress_bar(ui, pt, track, safe_unit_progress(b.progress), steam_skin, s);
        }
    }
    y += 108.0 * s;

    if !b.items.is_empty() {
        let gap = 14.0 * s;
        let tile = 92.0 * s;
        let tile_rad = surface_radius(12.0, steam_skin, s);
        let inner_rad = paint::radius(surface_radius(8.0, steam_skin, s));
        let cols = (((width + gap) / (tile + gap)).floor() as usize).clamp(4, 10);
        for (i, badge) in b.items.iter().take(cols).enumerate() {
            let r = Rect::from_min_size(pos2(left + i as f32 * (tile + gap), y), vec2(tile, tile));
            let hit = bp.focus.item(ui, Id::unique(("bp-prof-badge-top", id, i)), r, ui.clip_rect(), Place::Page);
            if r.intersects(ui.clip_rect()) {
                ui.painter().rect_filled(r, paint::radius(tile_rad), surface_row_fill(&f.t, steam_skin, 0.82, hit.glow));
                if steam_skin {
                    ui.painter().rect_stroke(r, paint::radius(tile_rad), surface_border(true, 0), egui::StrokeKind::Inside);
                }
                if let Some(u) = &badge.icon {
                    if !w::paint_contain(ui, r.shrink(10.0 * s), u, Align2::CENTER_CENTER) {
                        paint::skeleton(ui, pt, r.shrink(10.0 * s), inner_rad);
                    }
                } else {
                    ui.painter().text(r.center(), Align2::CENTER_CENTER, icons::MEDAL, w::font(32.0 * s), pt.accent);
                }
            }
            if hit.focused {
                apply_profile_focus_ring(bp, ui, r, tile_rad, None, steam_skin, s);
            }
            if hit.activated {
                open_badge(bp, ui.ctx(), id, badge, f.now, f.actions);
            }
        }
        y += tile + 32.0 * s;
    } else {
        y += 20.0 * s;
    }
    y
}

fn profile_achievements(bp: &mut BigPicture, ui: &mut Ui, f: &mut Frame, left: f32, mut y: f32, width: f32, id: SteamId) -> f32 {
    let Some(summary) = summarize_achievements(&f.app.state) else {
        return y;
    };
    let s = f.s;
    let steam_skin = is_steam_skin(ui.ctx());
    let skin_t = steam_skin.then(|| super::steam_skin_modals::steam_surface_theme(&f.t));
    let pt = skin_t.as_ref().unwrap_or(&f.t);
    let card_r = surface_radius(14.0, steam_skin, s);
    let row_r = surface_radius(12.0, steam_skin, s);
    heading(ui, f, &mut y, t!("Achievements"));

    let card = Rect::from_min_size(pos2(left, y), vec2(width, 92.0 * s));
    if card.intersects(ui.clip_rect()) {
        let p = ui.painter();
        p.rect_filled(card, paint::radius(card_r), surface_card_fill(&f.t, steam_skin, 0.82));
        if steam_skin {
            p.rect_stroke(card, paint::radius(card_r), surface_border(true, 0), egui::StrokeKind::Inside);
        }
        p.text(pos2(card.left() + 38.0 * s, card.center().y), Align2::CENTER_CENTER, icons::TROPHY, w::font(32.0 * s), pt.away);
        let tx = card.left() + 74.0 * s;
        let tw = (card.right() - tx - 24.0 * s).max(120.0 * s);
        let headline = t!("{done} of {all} ({pct}%)", done = summary.unlocked, all = summary.total, pct = summary.pct);
        let games_label = t!("{n} games", n = summary.games);
        paint::line(p, pos2(tx, card.top() + 18.0 * s), Align2::LEFT_TOP, &headline, w::font_bold(22.0 * s), pt.text, tw);
        paint::line(p, pos2(tx, card.top() + 46.0 * s), Align2::LEFT_TOP, &games_label, w::font(16.0 * s), pt.text_dim, tw);
        let track = Rect::from_min_size(pos2(tx, card.bottom() - 16.0 * s), vec2(tw.min(460.0 * s), 6.0 * s));
        profile_progress_bar(ui, pt, track, achievement_progress_ratio(summary.unlocked, summary.total), steam_skin, s);
    }
    y += 104.0 * s;

    let mut highlights: Vec<(AppId, usize, model::Achievement)> = Vec::new();
    for (&app_id, res) in f.app.state.achievement_list.iter() {
        if let Ok(list) = res {
            for (ordinal, a) in list.iter().enumerate() {
                highlights.push((app_id, ordinal, a.clone()));
            }
        }
    }
    highlights.sort_by(|(app_a, ordinal_a, a), (app_b, ordinal_b, b)| {
        b.unlocked
            .cmp(&a.unlocked)
            .then(b.unlock_time.cmp(&a.unlock_time))
            .then(clamp_achievement_percent(a.global_percent).total_cmp(&clamp_achievement_percent(b.global_percent)))
            .then(app_a.cmp(app_b))
            .then(ordinal_a.cmp(ordinal_b))
    });
    for (app_id, ordinal, a) in highlights.into_iter().take(4) {
        let label = format_achievement_label(&a);
        let rect = Rect::from_min_size(pos2(left, y), vec2(width, 76.0 * s));
        let hit = bp.focus.item(ui, Id::unique(("bp-prof-ach", id, app_id, ordinal)), rect, ui.clip_rect(), Place::Page);
        if rect.intersects(ui.clip_rect()) {
            ui.painter().rect_filled(rect, paint::radius(row_r), surface_row_fill(&f.t, steam_skin, 0.80, hit.glow));
            if steam_skin {
                ui.painter().rect_stroke(rect, paint::radius(row_r), surface_border(true, 0), egui::StrokeKind::Inside);
            }
            let icon_r = Rect::from_center_size(pos2(rect.left() + 40.0 * s, rect.center().y), vec2(52.0 * s, 52.0 * s));
            let icon_rad = paint::radius(surface_radius(8.0, steam_skin, s));
            let url = if a.unlocked { &a.icon } else { &a.icon_gray };
            if label.hidden || url.is_empty() || !w::paint_cover(ui, icon_r, url, icon_rad) {
                ui.painter().rect_filled(icon_r, icon_rad, if steam_skin { STEAM_BG_VIEWPORT } else { f.t.raised });
                ui.painter().text(
                    icon_r.center(),
                    Align2::CENTER_CENTER,
                    if label.hidden { icons::LOCK_SIMPLE } else { icons::TROPHY },
                    w::font(24.0 * s),
                    if a.unlocked { pt.away } else { pt.text_faint },
                );
            }
            let tx = icon_r.right() + 16.0 * s;
            let tw = (rect.right() - tx - 20.0 * s).max(100.0 * s);
            let p = ui.painter();
            let rarity = t!("{pct}% of players have this", pct = format!("{:.1}", label.rarity_pct));
            let detail = if label.description.is_empty() {
                rarity
            } else {
                format!("{rarity}  ·  {}", label.description)
            };
            paint::line(p, pos2(tx, rect.top() + 14.0 * s), Align2::LEFT_TOP, &label.title, w::font_semibold(19.0 * s), pt.text, tw);
            paint::line(p, pos2(tx, rect.bottom() - 14.0 * s), Align2::LEFT_BOTTOM, &detail, w::font(15.5 * s), pt.text_dim, tw);
        }
        if hit.focused {
            apply_profile_focus_ring(bp, ui, rect, row_r, None, steam_skin, s);
        }
        if hit.activated {
            open_game(bp, f, app_id);
        }
        y += 86.0 * s;
    }
    y + 20.0 * s
}

fn profile_recent_games(bp: &mut BigPicture, ui: &mut Ui, f: &mut Frame, left: f32, mut y: f32, width: f32, id: SteamId, mine: bool) -> f32 {
    let s = f.s;
    let steam_skin = is_steam_skin(ui.ctx());
    let skin_t = steam_skin.then(|| super::steam_skin_modals::steam_surface_theme(&f.t));
    let pt = skin_t.as_ref().unwrap_or(&f.t);
    heading(ui, f, &mut y, t!("Recent activity"));
    let mut games = match resolve_profile_games(&f.app.state, &f.app.local, id, mine) {
        ProfileGamesData::Loading => {
            let skel_rad = paint::radius(surface_radius(12.0, steam_skin, s));
            for _ in 0..3 {
                paint::skeleton(ui, pt, Rect::from_min_size(pos2(left, y), vec2(width, 76.0 * s)), skel_rad);
                y += 88.0 * s;
            }
            return y + 16.0 * s;
        }
        ProfileGamesData::Offline => {
            paint::line(ui.painter(), pos2(left, y), Align2::LEFT_TOP, offline_status_label(&f.app.state), w::font(18.0 * s), pt.away, width);
            return y + 42.0 * s;
        }
        ProfileGamesData::Error(_) => return y,
        ProfileGamesData::Loaded(games) => games,
    };
    let total_hours: u64 = games.iter().fold(0u64, |acc, g| acc.saturating_add(g.playtime_minutes)) / 60;
    let recent_minutes: u64 = games.iter().fold(0u64, |acc, g| acc.saturating_add(g.playtime_2weeks));
    let stats = t!(
        "{hours} hours past 2 weeks · {total} hours total",
        hours = format!("{:.1}", recent_minutes as f64 / 60.0),
        total = total_hours
    );
    paint::line(ui.painter(), pos2(left, y - 4.0 * s), Align2::LEFT_TOP, &stats, w::font(17.5 * s), pt.text_dim, width);
    y += 30.0 * s;

    games.sort_by_key(|g| std::cmp::Reverse((g.playtime_2weeks, g.last_played)));
    let shown: Vec<_> = games.iter().filter(|g| g.last_played.is_some() || g.playtime_2weeks > 0).take(4).collect();
    if shown.is_empty() {
        paint::line(ui.painter(), pos2(left, y), Align2::LEFT_TOP, t!("No recent games."), w::font(18.0 * s), pt.text_faint, width);
        y += 38.0 * s;
    } else {
        for g in shown {
            y = profile_game_row(bp, ui, f, left, y, width, g, "recent", mine);
        }
    }
    let (all_r, all_hit) = profile_button(bp, ui, f, Id::unique(("bp-prof-all-games", id)), pos2(left, y + 6.0 * s), 0.0, Some(icons::BOOKS), &t!("See all {n} games", n = games.len()), Kind::Secondary);
    if all_hit.activated {
        bp.open(Page::ProfileGames(id), f.now);
    }
    all_r.bottom() + 34.0 * s
}

#[allow(clippy::too_many_arguments)]
fn profile_game_row(bp: &mut BigPicture, ui: &mut Ui, f: &mut Frame, left: f32, y: f32, width: f32, g: &model::PlayerGame, salt: &str, show_achievements: bool) -> f32 {
    let s = f.s;
    let steam_skin = is_steam_skin(ui.ctx());
    let skin_t = steam_skin.then(|| super::steam_skin_modals::steam_surface_theme(&f.t));
    let pt = skin_t.as_ref().unwrap_or(&f.t);
    let row_rad = surface_radius(12.0, steam_skin, s);
    let img_rad = paint::radius(surface_radius(8.0, steam_skin, s));
    let rect = Rect::from_min_size(pos2(left, y), vec2(width, 84.0 * s));
    let hit = bp.focus.item(ui, Id::unique(("bp-prof-game", salt, g.app_id)), rect, ui.clip_rect(), Place::Page);
    if rect.intersects(ui.clip_rect()) {
        ui.painter().rect_filled(rect, paint::radius(row_rad), surface_row_fill(&f.t, steam_skin, 0.80, hit.glow));
        if steam_skin {
            ui.painter().rect_stroke(rect, paint::radius(row_rad), Stroke::new(1.0, STEAM_BORDER), egui::StrokeKind::Inside);
        }
        let img = Rect::from_center_size(pos2(rect.left() + 86.0 * s, rect.center().y), vec2(142.0 * s, 66.0 * s));
        if !w::paint_cover(ui, img, &art::header(g.app_id), img_rad) {
            paint::skeleton(ui, pt, img, img_rad);
        }
        let owned = f.app.state.apps.as_ref().is_some_and(|a| a.contains_key(&g.app_id));
        let tx = img.right() + 18.0 * s;
        let right_reserve = if owned { 210.0 * s } else { 24.0 * s };
        let p = ui.painter();
        paint::line(p, pos2(tx, rect.top() + 17.0 * s), Align2::LEFT_TOP, &g.name, w::font_semibold(20.5 * s), pt.text, rect.right() - tx - right_reserve);
        let mut sub = t!("{time} on record", time = ui::playtime(g.playtime_minutes));
        if g.playtime_2weeks > 0 {
            sub = format!("{sub} · {}", t!("{time} past 2 weeks", time = ui::playtime(g.playtime_2weeks)));
        }
        if let Some(when) = g.last_played {
            sub = format!("{sub} · {}", t!("last played {when}", when = ui::ago(when)));
        }
        if show_achievements
            && let Some(&(got, total)) = f.app.state.achievements.get(&g.app_id)
            && total > 0
        {
            let pct = achievement_unlock_pct(got, total);
            sub = format!("{sub} · {}", t!("{done} of {all} ({pct}%)", done = got.min(total), all = total, pct = pct));
        }
        paint::line(p, pos2(tx, rect.bottom() - 17.0 * s), Align2::LEFT_BOTTOM, &sub, w::font(16.0 * s), pt.text_dim, rect.right() - tx - right_reserve);
        if owned {
            p.text(
                pos2(rect.right() - 20.0 * s, rect.center().y),
                Align2::RIGHT_CENTER,
                format!("{}  {}", icons::CHECK, t!("In your library")),
                w::font_semibold(16.0 * s),
                pt.online,
            );
        }
    }
    if hit.focused {
        apply_profile_focus_ring(bp, ui, rect, 12.0 * s, None, steam_skin, s);
    }
    if hit.activated {
        open_game(bp, f, g.app_id);
    }
    y + 96.0 * s
}

fn profile_showcase(bp: &mut BigPicture, ui: &mut Ui, f: &mut Frame, left: f32, mut y: f32, width: f32, id: SteamId) -> f32 {
    let Some(inv) = f.app.state.inventories.get(&(id, 753, 6)).cloned() else {
        return y;
    };
    if inv.items.is_empty() || inv.error.is_some() {
        return y;
    }
    let s = f.s;
    if section_header_button(
        bp,
        ui,
        f,
        left,
        &mut y,
        width,
        t!("Item showcase"),
        Some((Id::unique(("bp-prof-inv-open", id)), Some(icons::BACKPACK), t!("Open inventory"))),
    ) {
        bp.open(Page::Embedded("inventory".into(), Some(id.to_string())), f.now);
    }

    let mut items: Vec<&model::InventoryItem> = inv.items.iter().collect();
    items.sort_by_key(|i| std::cmp::Reverse((i.kind.to_lowercase().contains("background") as u8, i.marketable as u8)));
    let steam_skin = is_steam_skin(ui.ctx());
    let skin_t = steam_skin.then(|| super::steam_skin_modals::steam_surface_theme(&f.t));
    let pt = skin_t.as_ref().unwrap_or(&f.t);
    let tile_r = surface_radius(12.0, steam_skin, s);
    let inner_r = paint::radius(surface_radius(8.0, steam_skin, s));
    let size = 112.0 * s;
    let gap = 14.0 * s;
    let cols = (((width + gap) / (size + gap)).floor() as usize).clamp(3, 10);
    for (i, item) in items.iter().take(cols).enumerate() {
        let r = Rect::from_min_size(pos2(left + i as f32 * (size + gap), y), vec2(size, size));
        let hit = bp.focus.item(ui, Id::unique(("bp-prof-showcase", id, i)), r, ui.clip_rect(), Place::Page);
        if r.intersects(ui.clip_rect()) {
            ui.painter().rect_filled(r, paint::radius(tile_r), surface_row_fill(&f.t, steam_skin, 0.82, hit.glow));
            if steam_skin {
                ui.painter().rect_stroke(r, paint::radius(tile_r), surface_border(true, 0), egui::StrokeKind::Inside);
            }
            if !w::paint_contain(ui, r.shrink(10.0 * s), &art::econ(&item.icon, 192), Align2::CENTER_CENTER) {
                paint::skeleton(ui, pt, r.shrink(10.0 * s), inner_r);
            }
            if let Some(c) = crate::builtin::inventory::rarity_color(item) {
                let bar = Rect::from_min_max(pos2(r.left() + 12.0 * s, r.bottom() - 7.0 * s), pos2(r.right() - 12.0 * s, r.bottom() - 3.5 * s));
                ui.painter().rect_filled(bar, paint::radius(2.0 * s), c);
            }
        }
        if hit.focused {
            apply_profile_focus_ring(bp, ui, r, tile_r, None, steam_skin, s);
        }
        if hit.activated {
            bp.open(Page::Embedded("inventory".into(), Some(format!("{id}/753"))), f.now);
        }
    }
    y + size + 36.0 * s
}

fn profile_most_played(bp: &mut BigPicture, ui: &mut Ui, f: &mut Frame, left: f32, mut y: f32, width: f32, id: SteamId) -> f32 {
    let mut games: Vec<(AppId, String, u64)> = match f.app.state.player_games.get(&id) {
        Some(Ok(g)) if !g.is_empty() => g.iter().map(|g| (g.app_id, g.name.clone(), g.playtime_minutes)).collect(),
        _ if id == f.app.state.steam_id => crate::offline_ui::personal_games(&f.app.state, &f.app.local)
            .iter().map(|g| (g.app_id, g.name.clone(), g.playtime_minutes.unwrap_or(0))).collect(),
        _ => return y,
    };
    games.retain(|g| g.2 > 0);
    if games.is_empty() {
        return y;
    }
    games.sort_by_key(|g| std::cmp::Reverse(g.2));
    let max = games[0].2.max(1) as f32;
    let s = f.s;
    let steam_skin = is_steam_skin(ui.ctx());
    let skin_t = steam_skin.then(|| super::steam_skin_modals::steam_surface_theme(&f.t));
    let pt = skin_t.as_ref().unwrap_or(&f.t);
    let row_rad = surface_radius(10.0, steam_skin, s);
    let img_rad = paint::radius(surface_radius(6.0, steam_skin, s));
    heading(ui, f, &mut y, t!("Most played"));
    for (app, name, minutes) in games.iter().take(6) {
        let rect = Rect::from_min_size(pos2(left, y), vec2(width, 66.0 * s));
        let hit = bp.focus.item(ui, Id::unique(("bp-prof-most", id, *app)), rect, ui.clip_rect(), Place::Page);
        if rect.intersects(ui.clip_rect()) {
            ui.painter().rect_filled(rect, paint::radius(row_rad), surface_row_fill(&f.t, steam_skin, 0.80, hit.glow));
            if steam_skin {
                ui.painter().rect_stroke(rect, paint::radius(row_rad), surface_border(true, 0), egui::StrokeKind::Inside);
            }
            let img = Rect::from_center_size(pos2(rect.left() + 62.0 * s, rect.center().y), vec2(102.0 * s, 46.0 * s));
            if !w::paint_cover(ui, img, &art::header(*app), img_rad) {
                paint::skeleton(ui, pt, img, img_rad);
            }
            let tx = img.right() + 16.0 * s;
            let tw = (rect.right() - tx - 20.0 * s).max(80.0);
            let p = ui.painter();
            paint::line(p, pos2(tx, rect.top() + 12.0 * s), Align2::LEFT_TOP, name, w::font_semibold(18.5 * s), pt.text, tw - 140.0 * s);
            p.text(pos2(rect.right() - 20.0 * s, rect.top() + 14.0 * s), Align2::RIGHT_TOP, ui::playtime(*minutes), w::font_medium(16.5 * s), pt.text_dim);
            let bar = Rect::from_min_size(pos2(tx, rect.bottom() - 18.0 * s), vec2(tw, 6.0 * s));
            profile_progress_bar(ui, pt, bar, safe_unit_progress(*minutes as f32 / max), steam_skin, s);
        }
        if hit.focused {
            apply_profile_focus_ring(bp, ui, rect, row_rad, None, steam_skin, s);
        }
        if hit.activated {
            open_game(bp, f, *app);
        }
        y += 76.0 * s;
    }
    y + 24.0 * s
}

fn profile_friend_columns(width: f32, scale: f32) -> usize {
    if width >= (2.0 * 250.0 + 14.0) * scale { 2 } else { 1 }
}

fn profile_friends_preview(bp: &mut BigPicture, ui: &mut Ui, f: &mut Frame, left: f32, mut y: f32, width: f32) -> f32 {
    let friends: Vec<_> = f.app.state.friend_list().into_iter()
        .map(|p| project_profile_presence(&f.app.state, p)).collect();
    if friends.is_empty() {
        return y;
    }
    let s = f.s;
    let online = friends.iter().filter(|p| !matches!(p.state, model::PersonaState::Offline | model::PersonaState::Invisible)).count();
    let title = format!("{}  ·  {}", t!("Friends"), t!("{n} online", n = online));
    let all_label = t!("See all {n} friends", n = friends.len());
    let btn = (friends.len() > 8).then_some((Id::unique("bp-prof-all-friends"), Some(icons::USERS), all_label.as_str()));
    if section_header_button(bp, ui, f, left, &mut y, width, &title, btn) {
        bp.switch_tab(Tab::Friends, f.now, true);
    }
    let cols = profile_friend_columns(width, s);
    let gap = 14.0 * s;
    let cell_w = (width - gap * (cols - 1) as f32) / cols as f32;
    let cell_h = 74.0 * s;
    let steam_skin = is_steam_skin(ui.ctx());
    let skin_t = steam_skin.then(|| super::steam_skin_modals::steam_surface_theme(&f.t));
    let pt = skin_t.as_ref().unwrap_or(&f.t);
    let cell_rad = surface_radius(12.0, steam_skin, s);
    for row in friends.iter().take(8).collect::<Vec<_>>().chunks(cols) {
        for (c, fr) in row.iter().enumerate() {
            let rect = Rect::from_min_size(pos2(left + c as f32 * (cell_w + gap), y), vec2(cell_w, cell_h));
            let hit = bp.focus.item(ui, Id::unique(("bp-prof-fr", fr.steam_id)), rect, ui.clip_rect(), Place::Page);
            if rect.intersects(ui.clip_rect()) {
                let col = profile_presence_color(fr, &f.t, steam_skin);
                ui.painter().rect_filled(rect, paint::radius(cell_rad), surface_row_fill(&f.t, steam_skin, 0.80, hit.glow));
                if steam_skin {
                    ui.painter().rect_stroke(rect, paint::radius(cell_rad), Stroke::new(1.0, STEAM_BORDER), egui::StrokeKind::Inside);
                }
                let av = Rect::from_center_size(pos2(rect.left() + 38.0 * s, rect.center().y), vec2(48.0 * s, 48.0 * s));
                super::menu::avatar(ui, pt, av, fr.avatar_hash.as_deref(), col, s);
                let tx = av.right() + 14.0 * s;
                let p = ui.painter();
                paint::line(p, pos2(tx, rect.top() + 14.0 * s), Align2::LEFT_TOP, &fr.display_name(), w::font_semibold(19.0 * s), pt.text, rect.right() - tx - 16.0 * s);
                paint::line(p, pos2(tx, rect.bottom() - 14.0 * s), Align2::LEFT_BOTTOM, &crate::shell::status_text(&f.app.state, fr), w::font(15.5 * s), col, rect.right() - tx - 16.0 * s);
            }
            if hit.focused {
                apply_profile_focus_ring(bp, ui, rect, cell_rad, None, steam_skin, s);
            }
            if hit.activated {
                bp.open(Page::Profile(fr.steam_id), f.now);
            }
        }
        y += cell_h + gap;
    }
    y + 24.0 * s
}

fn comment_composer_layout(width: f32, post: f32, scale: f32) -> (f32, bool) {
    let remaining = width - post - 16.0 * scale;
    if remaining >= 200.0 * scale { (remaining, false) } else { (width.max(0.0), true) }
}

fn profile_comments(bp: &mut BigPicture, ui: &mut Ui, f: &mut Frame, left: f32, mut y: f32,
    width: f32, id: SteamId, mine: bool, interactive: bool,
) -> f32 {
    let s = f.s;
    let steam_skin = is_steam_skin(ui.ctx());
    let skin_t = steam_skin.then(|| super::steam_skin_modals::steam_surface_theme(&f.t));
    let pt = skin_t.as_ref().unwrap_or(&f.t);
    let online = can_fetch(&f.app.state);
    if interactive {
        bp.profile.bind_comment_scope(f.app.state.steam_id, id);
        if let Some(scope) = f.app.state.comment_page_scope() {
            let current = bp.profile.comment_read.filter(|read| read.matches(Some(scope), id));
            let start = current.map_or(Some(0), |read| next_comment_start(&f.app.state, read));
            if let Some(start) = start {
                bp.profile.read_comments(&f.app.state, &f.app.client, id, start);
            }
        }
    }
    let total = match bp.profile.visible_comments(&f.app.state, id) {
        Some(Ok(c)) => c.total,
        _ => 0,
    };
    let title = if total > 0 { format!("{}  ({total})", t!("Comments")) } else { t!("Comments").to_string() };
    let refresh_btn = online.then_some((Id::unique(("bp-prof-c-refresh", id)), Some(icons::REFRESH), t!("Refresh")));
    if section_header_button(bp, ui, f, left, &mut y, width, &title, refresh_btn) && interactive {
        bp.profile.read_comments(&f.app.state, &f.app.client, id, 0);
    }

    let comp_rad = surface_radius(12.0, steam_skin, s);
    let data = match bp.profile.visible_comments(&f.app.state, id).cloned() {
        None if !online => {
            paint::line(ui.painter(), pos2(left, y), Align2::LEFT_TOP, offline_status_label(&f.app.state), w::font(18.0 * s), pt.away, width);
            return y + 42.0 * s;
        }
        None => {
            for _ in 0..2 {
                paint::skeleton(ui, pt, Rect::from_min_size(pos2(left, y), vec2(width, 72.0 * s)), paint::radius(comp_rad));
                y += 84.0 * s;
            }
            return y;
        }
        Some(Err(e)) => {
            let why = if e.to_lowercase().contains("private") {
                t!("This profile's comments are private.").to_string()
            } else {
                t!("Comments aren't available on this profile: {reason}", reason = i18n::tr_dyn(&e))
            };
            let r = Rect::from_min_size(pos2(left, y), vec2(width, 66.0 * s));
            ui.painter().rect_filled(r, paint::radius(comp_rad), surface_card_fill(&f.t, steam_skin, 0.8));
            if steam_skin {
                ui.painter().rect_stroke(r, paint::radius(comp_rad), surface_border(true, 0), egui::StrokeKind::Inside);
            }
            ui.painter().text(pos2(left + 22.0 * s, r.center().y), Align2::LEFT_CENTER, icons::LOCK_SIMPLE, w::font(22.0 * s), pt.text_faint);
            paint::line(ui.painter(), pos2(left + 58.0 * s, r.center().y), Align2::LEFT_CENTER, &why, w::font(18.0 * s), pt.text_dim, width - 80.0 * s);
            return y + 84.0 * s;
        }
        Some(Ok(c)) => c,
    };

    // Comment composer toggle (overlay OSK opens on A/click or X when focused)
    let hint = if mine { t!("Write a comment on your profile…") } else { t!("Add a comment…") };
    let post_w = profile_button_width(ui, Some(icons::SEND), t!("Post comment"), s, steam_skin);
    let (composer_w, stacked) = comment_composer_layout(width, post_w, s);
    let composer_r = Rect::from_min_size(pos2(left, y), vec2(composer_w, 64.0 * s));
    if bp.profile.comment_open {
        bp.osk.field_rect = Some(composer_r);
    }
    let comp_hit = bp.focus.item(ui, Id::unique(("bp-prof-c-input", id)), composer_r, ui.clip_rect(), Place::Page);
    if composer_r.intersects(ui.clip_rect()) {
        let p = ui.painter();
        p.rect_filled(composer_r, paint::radius(comp_rad), surface_row_fill(&f.t, steam_skin, 0.86, comp_hit.glow));
        let border = if bp.profile.comment_open {
            Stroke::new(1.5 * s, if steam_skin { STEAM_ACCENT_BLUE } else { f.t.accent })
        } else {
            surface_border(steam_skin, 28)
        };
        p.rect_stroke(composer_r, paint::radius(comp_rad), border, egui::StrokeKind::Inside);
        let inner = Rect::from_min_max(
            pos2(composer_r.left() + 18.0 * s, composer_r.top() + 8.0 * s),
            pos2(composer_r.right() - 88.0 * s, composer_r.bottom() - 8.0 * s),
        );
        osk::paint_single_line_field(
            p,
            inner,
            &bp.profile.comment_draft,
            hint,
            w::font(18.5 * s),
            pt,
            osk_caret_time(f),
            bp.profile.comment_open || comp_hit.focused,
            if bp.profile.comment_open { bp.osk.caret } else { bp.profile.comment_draft.chars().count() },
            bp.profile.comment_open && bp.osk.selected_all,
        );
        p.text(pos2(composer_r.right() - 16.0 * s, composer_r.center().y), Align2::RIGHT_CENTER, format!("{}/1000", bp.profile.comment_draft.chars().count()), w::font(14.5 * s), pt.text_faint);
    }
    if comp_hit.focused {
        apply_profile_focus_ring(bp, ui, composer_r, comp_rad, None, steam_skin, s);
    }
    if comp_hit.activated || (comp_hit.focused && f.x && !bp.profile.comment_open) {
        bp.profile.comment_open = !bp.profile.comment_open;
        if bp.profile.comment_open {
            bp.osk.reset_focus();
        }
    }

    let post_guard = evaluate_comment_post(online, &bp.profile.comment_draft);
    let can_post = post_guard == CommentPostGuard::Ready;
    let btn_h = profile_button_height(s, steam_skin);
    let post_at = if stacked {
        pos2(left, composer_r.bottom() + 8.0 * s)
    } else if steam_skin {
        pos2(composer_r.right() + 16.0 * s, composer_r.center().y - btn_h * 0.5)
    } else {
        pos2(composer_r.right() + 16.0 * s, y)
    };
    let (post_r, post_hit) = profile_button(
        bp,
        ui,
        f,
        Id::unique(("bp-prof-c-post", id)),
        post_at,
        post_w,
        Some(icons::SEND),
        t!("Post comment"),
        if can_post { Kind::Primary } else { Kind::Secondary },
    );
    if post_hit.activated {
        if can_post {
            let trimmed = bp.profile.comment_draft.trim().to_string();
            f.app.client.send(Command::PostComment { steam_id: id, text: trimmed });
        } else if let Some(msg) = comment_guard_feedback(post_guard, &f.app.state) {
            set_focus(bp, Id::unique(("bp-prof-c-input", id)));
            f.actions.push(Action::Toast(msg.into()));
        }
    }
    y = composer_r.bottom().max(post_r.bottom()) + 18.0 * s;

    if data.items.is_empty() {
        paint::line(ui.painter(), pos2(left, y + 6.0 * s), Align2::LEFT_TOP, t!("No comments yet."), w::font(18.0 * s), pt.text_faint, width);
        y += 48.0 * s;
    }

    let my_id = f.app.state.steam_id;
    let del_w = profile_button_width(ui, Some(icons::TRASH), t!("Delete"), s, steam_skin);
    let av_rad = paint::radius(surface_radius(8.0, steam_skin, s));
    let composer_id = Id::unique(("bp-prof-c-input", id));
    for c in data.items.iter().take(model::COMMENTS_PER_PAGE as usize) {
        let can_del = online && (mine || c.author == my_id);
        let body = plain_markup(&c.html);
        let est_lines = ((body.len() as f32 / 78.0).ceil() as usize).clamp(1, 5);
        let card_h = ((64.0 + est_lines as f32 * 25.0) * s).max(94.0 * s);
        let card = Rect::from_min_size(pos2(left, y), vec2(width, card_h));
        let author_w = if can_del { (width - del_w - 28.0 * s).max(200.0 * s) } else { width };
        let author_rect = Rect::from_min_size(card.min, vec2(author_w, card_h));
        let hit = bp.focus.item(ui, Id::unique(("bp-prof-comment", c.id)), author_rect, ui.clip_rect(), Place::Page);
        if card.intersects(ui.clip_rect()) {
            ui.painter().rect_filled(card, paint::radius(comp_rad), surface_row_fill(&f.t, steam_skin, 0.80, hit.glow));
            if steam_skin {
                ui.painter().rect_stroke(card, paint::radius(comp_rad), surface_border(true, 0), egui::StrokeKind::Inside);
            }
            let av = Rect::from_min_size(card.min + vec2(16.0 * s, 16.0 * s), vec2(44.0 * s, 44.0 * s));
            match &c.avatar {
                Some(u) if w::paint_cover(ui, av, u, av_rad) => {}
                _ => paint::skeleton(ui, pt, av, av_rad),
            }
            let tx = av.right() + 14.0 * s;
            let p = ui.painter();
            let nw = paint::text_width(p, &c.name, w::font_semibold(18.5 * s)).min(author_w - 180.0 * s);
            paint::line(p, pos2(tx, card.top() + 16.0 * s), Align2::LEFT_TOP, &c.name, w::font_semibold(18.5 * s), pt.accent, nw);
            if c.time > 0 {
                paint::line(p, pos2(tx + nw + 14.0 * s, card.top() + 19.0 * s), Align2::LEFT_TOP, &ui::ago(c.time), w::font(14.5 * s), pt.text_faint, 160.0 * s);
            }
            paint::wrapped(p, pos2(tx, card.top() + 44.0 * s), &body, w::font(17.5 * s), pt.text, author_w - (tx - card.left()) - 14.0 * s, 5);
        }
        if hit.focused {
            apply_profile_focus_ring(bp, ui, card, comp_rad, None, steam_skin, s);
        }
        if hit.activated {
            bp.open(Page::Profile(c.author), f.now);
        }
        if can_del {
            let del_y = if steam_skin { card.center().y - btn_h * 0.5 } else { card.center().y - 32.0 * s };
            let (_, del_hit) = profile_button(
                bp,
                ui,
                f,
                Id::unique(("bp-prof-c-del", c.id)),
                pos2(card.right() - del_w - 14.0 * s, del_y),
                del_w,
                Some(icons::TRASH),
                t!("Delete"),
                Kind::Danger,
            );
            if del_hit.activated {
                set_focus(bp, composer_id);
                f.app.client.send(Command::DeleteComment { steam_id: id, comment_id: c.id });
            }
        }
        y += card_h + 12.0 * s;
    }

    let start = if f.app.state.account == "demo" {
        bp.profile.comment_start.get(&id).copied().unwrap_or(0)
    } else { bp.profile.comment_read.map_or(0, |read| read.start) };
    let menu = comment_pagination(start, data.total);
    if menu.pages > 1 && menu.correction.is_none() {
        y += 8.0 * s;
        let mut bx = left;
        let newer_id = Id::unique(("bp-prof-c-newer", id));
        let older_id = Id::unique(("bp-prof-c-older", id));
        let mut go = None;
        if let Some(next) = menu.newer {
            let (r, hit) = profile_button(bp, ui, f, newer_id, pos2(bx, y), 0.0, Some(icons::CARET_LEFT), t!("Newer"), Kind::Secondary);
            if hit.activated { go = Some((next, true)); }
            bx = r.right() + 16.0 * s;
        }
        let label = t!("Page {page} of {pages}", page = menu.page, pages = menu.pages);
        let lw = paint::text_width(ui.painter(), &label, w::font_medium(18.0 * s));
        let label_cy = if steam_skin { y + btn_h * 0.5 } else { y + 30.0 * s };
        ui.painter().text(pos2(bx, label_cy), Align2::LEFT_CENTER, &label, w::font_medium(18.0 * s), pt.text_dim);
        bx += lw + 18.0 * s;
        if let Some(next) = menu.older {
            let (_, hit) = profile_button(bp, ui, f, older_id, pos2(bx, y), 0.0, Some(icons::CARET_RIGHT), t!("Older"), Kind::Secondary);
            if hit.activated { go = Some((next, false)); }
        }
        if online && interactive && let Some((next, newer)) = go {
            let next_page = comment_pagination(next, data.total).page;
            set_focus(bp, boundary_pagination_focus(newer_id, older_id, composer_id, next_page, menu.pages, newer));
            bp.profile.read_comments(&f.app.state, &f.app.client, id, next);
        }
        y += btn_h + 12.0 * s;
    }
    y
}

// ============================================================================
// Profile Games Subpage (`Page::ProfileGames(SteamId)`)
// ============================================================================

pub(super) fn games_page(bp: &mut BigPicture, ui: &mut Ui, f: &mut Frame, top: f32, raw_id: SteamId) -> f32 {
    let id = profile_surface_subject(bp, ui, f, Page::ProfileGames(raw_id), raw_id);
    let s = f.s;
    let steam_skin = is_steam_skin(ui.ctx());
    let skin_t = steam_skin.then(|| super::steam_skin_modals::steam_surface_theme(&f.t));
    let left = f.view.left() + f.pad;
    let width = (f.view.width() - 2.0 * f.pad).min(1380.0 * s);
    let mut y = top + 24.0 * s;

    if id == 0 {
        if back_empty(bp, ui, f, y, icons::USER_CIRCLE, t!("Couldn't open this profile"), profile_unavailable_reason(&f.app.state)) {
            bp.back(f.now);
        }
        return y - top + 340.0 * s;
    }

    let (mine, access) = ensure_profile_loaded(bp, f, id);
    if access != ProfileContentAccess::Open {
        profile_access_back(bp, ui, f, y, id, access);
        return y - top + 340.0 * s;
    }
    let name = profile_display_name(&f.app.state, id);

    if f.y && !bp.profile.games_search_open {
        bp.profile.games_sort = bp.profile.games_sort.next();
    }

    let title = if mine { t!("Your games").to_string() } else { t!("{name}'s games", name = name) };
    heading(ui, f, &mut y, &title);

    let games = match resolve_profile_games(&f.app.state, &f.app.local, id, mine) {
        ProfileGamesData::Loading => {
            let pt = skin_t.as_ref().unwrap_or(&f.t);
            let skel_r = paint::radius(surface_radius(12.0, steam_skin, s));
            for _ in 0..7 {
                paint::skeleton(ui, pt, Rect::from_min_size(pos2(left, y), vec2(width, 84.0 * s)), skel_r);
                y += 96.0 * s;
            }
            return y - top + 32.0 * s;
        }
        ProfileGamesData::Offline => {
            if back_empty(bp, ui, f, y, icons::PLUGS, offline_status_label(&f.app.state), t!("This page needs a connection to Steam.")) {
                bp.back(f.now);
            }
            return y - top + 340.0 * s;
        }
        ProfileGamesData::Error(e) => {
            let body = if e == "private" { t!("Its owner has chosen not to show their games.").to_string() } else { e };
            if back_empty(bp, ui, f, y, icons::LOCK_SIMPLE, t!("These games are hidden"), &body) {
                bp.back(f.now);
            }
            return y - top + 340.0 * s;
        }
        ProfileGamesData::Loaded(g) => g,
    };

    let hours: u64 = games.iter().fold(0u64, |acc, g| acc.saturating_add(g.playtime_minutes)) / 60;
    let shared = if mine { 0 } else { games.iter().filter(|g| f.app.state.apps.as_ref().is_some_and(|a| a.contains_key(&g.app_id))).count() };
    let mut sub = t!("{n} games · {hours} hours on record", n = games.len(), hours = hours);
    if !mine && shared > 0 {
        sub = format!("{sub} · {}", t!("{n} in common with you", n = shared));
    }
    paint::line(ui.painter(), pos2(left, y - 4.0 * s), Align2::LEFT_TOP, &sub, w::font(18.0 * s), skin_t.as_ref().unwrap_or(&f.t).text_dim, width);
    y += 34.0 * s;

    // Search + Sort bar
    let search_id = Id::unique(("bp-prof-games-search", id));
    bp.preferred = Some(search_id);
    let search_label = if bp.profile.games_search.is_empty() {
        t!("Search games").to_string()
    } else {
        format!("\"{}\"", bp.profile.games_search)
    };
    let (sr, shit) = profile_button(
        bp,
        ui,
        f,
        search_id,
        pos2(left, y),
        340.0 * s,
        Some(icons::SEARCH),
        &search_label,
        if bp.profile.games_search_open || !bp.profile.games_search.is_empty() { Kind::Primary } else { Kind::Secondary },
    );
    if shit.activated || (shit.focused && f.x && !bp.profile.games_search_open) {
        bp.profile.games_search_open = !bp.profile.games_search_open;
        if bp.profile.games_search_open {
            bp.osk.reset_focus();
        }
    }
    let sort_label = format!("{}  {}", t!("Sort"), bp.profile.games_sort.label());
    let (sor, sohit) = profile_button(bp, ui, f, Id::unique(("bp-prof-games-sort", id)), pos2(sr.right() + 14.0 * s, y), 0.0, Some(icons::SLIDERS), &sort_label, Kind::Secondary);
    if sohit.activated {
        bp.profile.games_sort = bp.profile.games_sort.next();
    }
    let mut bar_bottom = sr.bottom().max(sor.bottom());
    if !bp.profile.games_search.is_empty() {
        let clr_w = profile_button_width(ui, Some(icons::X), t!("Clear"), s, steam_skin);
        let (cx, cy) = if sor.right() + 14.0 * s + clr_w > left + width {
            (left, bar_bottom + 12.0 * s)
        } else {
            (sor.right() + 14.0 * s, y)
        };
        let (cr, clr) = profile_button(bp, ui, f, Id::unique(("bp-prof-games-clear", id)), pos2(cx, cy), 0.0, Some(icons::X), t!("Clear"), Kind::Secondary);
        bar_bottom = bar_bottom.max(cr.bottom());
        if clr.activated {
            bp.profile.games_search.clear();
            set_focus(bp, search_id);
        }
    }
    y = bar_bottom + 18.0 * s;

    if bp.profile.games_search_open {
        let pt = skin_t.as_ref().unwrap_or(&f.t);
        let field = Rect::from_min_size(pos2(left, y), vec2(width.min(720.0 * s), 58.0 * s));
        bp.osk.field_rect = Some(field);
        let field_rad = paint::radius(surface_radius(29.0, steam_skin, s));
        let field_fill = if steam_skin {
            super::steam_skin::SpPalette::GREYNEUTRAL_5
        } else {
            Color32::from_black_alpha(120)
        };
        let p = ui.painter();
        p.rect_filled(field, field_rad, field_fill);
        p.rect_stroke(field, field_rad, Stroke::new(2.0 * s, pt.accent.gamma_multiply(0.8)), egui::StrokeKind::Inside);
        p.text(pos2(field.left() + 24.0 * s, field.center().y), Align2::LEFT_CENTER, icons::SEARCH, w::font(22.0 * s), pt.text_dim);
        let inner = Rect::from_min_max(pos2(field.left() + 60.0 * s, field.top() + 8.0 * s), pos2(field.right() - 24.0 * s, field.bottom() - 8.0 * s));
        osk::paint_single_line_field(p, inner, &bp.profile.games_search, t!("Search games"), w::font_semibold(21.0 * s), pt, osk_caret_time(f), true, bp.osk.caret, bp.osk.selected_all);
        y += 74.0 * s;
    }

    let q = bp.profile.games_search.trim().to_lowercase();
    let mut list: Vec<_> = games.iter().filter(|g| q.is_empty() || g.name.to_lowercase().contains(&q)).collect();
    match bp.profile.games_sort {
        ProfileGameSort::Recent => list.sort_by_key(|g| std::cmp::Reverse(g.last_played.unwrap_or(0))),
        ProfileGameSort::Playtime => list.sort_by_key(|g| std::cmp::Reverse(g.playtime_minutes)),
        ProfileGameSort::Name => list.sort_by(|a, b| model::cmp_ignore_case(&a.name, &b.name)),
    }
    if list.is_empty() {
        paint::line(ui.painter(), pos2(left, y + 10.0 * s), Align2::LEFT_TOP, t!("No games match your search."), w::font(19.0 * s), skin_t.as_ref().unwrap_or(&f.t).text_faint, width);
        return y - top + 80.0 * s;
    }
    for g in list {
        y = profile_game_row(bp, ui, f, left, y, width, g, "list", mine);
    }
    y - top + 36.0 * s
}

// ============================================================================
// Profile Badges Subpage (`Page::ProfileBadges(SteamId)`)
// ============================================================================

pub(super) fn badges_page(bp: &mut BigPicture, ui: &mut Ui, f: &mut Frame, top: f32, raw_id: SteamId) -> f32 {
    let id = profile_surface_subject(bp, ui, f, Page::ProfileBadges(raw_id), raw_id);
    let s = f.s;
    let steam_skin = is_steam_skin(ui.ctx());
    let skin_t = steam_skin.then(|| super::steam_skin_modals::steam_surface_theme(&f.t));
    let left = f.view.left() + f.pad;
    let width = (f.view.width() - 2.0 * f.pad).min(1380.0 * s);
    let mut y = top + 24.0 * s;

    if id == 0 {
        if back_empty(bp, ui, f, y, icons::USER_CIRCLE, t!("Couldn't open this profile"), profile_unavailable_reason(&f.app.state)) {
            bp.back(f.now);
        }
        return y - top + 340.0 * s;
    }

    let (mine, access) = ensure_profile_loaded(bp, f, id);
    if access != ProfileContentAccess::Open || !can_fetch(&f.app.state) {
        profile_access_back(bp, ui, f, y, id, if access == ProfileContentAccess::Open { ProfileContentAccess::Offline } else { access });
        return y - top + 340.0 * s;
    }
    // The badges page never re-arms unrelated comments, reviews or groups.
    bp.profile.initial_badges(&f.app.state, &f.app.client, id);
    let name = profile_display_name(&f.app.state, id);

    let title = if mine { t!("Your badges").to_string() } else { t!("{name}'s badges", name = name) };
    heading(ui, f, &mut y, &title);

    let b = match f.app.state.badges.get(&id).cloned() {
        None => {
            let pt = skin_t.as_ref().unwrap_or(&f.t);
            let skel_r = paint::radius(surface_radius(12.0, steam_skin, s));
            for _ in 0..6 {
                paint::skeleton(ui, pt, Rect::from_min_size(pos2(left, y), vec2(width, 84.0 * s)), skel_r);
                y += 96.0 * s;
            }
            return y - top + 32.0 * s;
        }
        Some(Err(e)) => {
            let pending = bp.profile.lists_requested.contains(&(id, 1, 0));
            let (icon, title, body) = if e == "private" {
                (icons::LOCK_SIMPLE, t!("These badges are hidden"), t!("Its owner has chosen to keep it private."))
            } else {
                (icons::PLUGS, t!("Unavailable"), if pending { t!("Retry requested. Waiting for Steam.") } else { "" })
            };
            if back_empty(bp, ui, f, y, icon, title, body) {
                bp.back(f.now);
                return y - top + 420.0 * s;
            }
            if !pending && badge_retryable(&e) && bp.page() == Page::ProfileBadges(raw_id)
                && ui.is_enabled() && ui.is_visible() && !f.app.exiting
                && let Some(key) = bp.profile.badge_visit(&f.app.state, bp.page_focus_epoch, id) {
                let retry = Id::unique(("bp-prof-retry-badges", key));
                let (rect, hit) = profile_button(bp, ui, f, retry, pos2(left, y + 310.0 * s),
                    150.0 * s, Some(icons::REFRESH), t!("Retry"), Kind::Secondary);
                if hit.activated && ui.clip_rect().contains_rect(rect) {
                    bp.profile.retry_badges(&f.app.state, &f.app.client, key, bp.page_focus_epoch);
                }
            }
            return y - top + 420.0 * s;
        }
        Some(Ok(b)) => b,
    };

    // Level card
    let card_rad = surface_radius(14.0, steam_skin, s);
    let card = Rect::from_min_size(pos2(left, y), vec2(width, 98.0 * s));
    if card.intersects(ui.clip_rect()) {
        let pt = skin_t.as_ref().unwrap_or(&f.t);
        let p = ui.painter();
        p.rect_filled(card, paint::radius(card_rad), surface_card_fill(&f.t, steam_skin, 0.84));
        if steam_skin {
            p.rect_stroke(card, paint::radius(card_rad), Stroke::new(1.0, STEAM_BORDER), egui::StrokeKind::Inside);
        }
        paint_level_badge(p, pt, pos2(card.left() + 44.0 * s, card.center().y), b.level, s, steam_skin);
        let tx = card.left() + 86.0 * s;
        paint::line(p, pos2(tx, card.top() + 18.0 * s), Align2::LEFT_TOP, &t!("Level {n}", n = b.level), w::font_bold(23.0 * s), pt.text, card.right() - tx - 24.0 * s);
        let sub = [b.xp.as_str(), b.next.as_str()].into_iter().filter(|x| !x.is_empty()).collect::<Vec<_>>().join("  ·  ");
        if !sub.is_empty() {
            paint::line(p, pos2(tx, card.top() + 48.0 * s), Align2::LEFT_TOP, &sub, w::font(16.5 * s), pt.text_dim, card.right() - tx - 24.0 * s);
        }
        if !b.next.is_empty() {
            let track = Rect::from_min_size(pos2(tx, card.bottom() - 18.0 * s), vec2((card.right() - tx - 28.0 * s).min(480.0 * s), 6.0 * s));
            profile_progress_bar(ui, pt, track, safe_unit_progress(b.progress), steam_skin, s);
        }
    }
    y += 116.0 * s;
    paint::line(ui.painter(), pos2(left, y), Align2::LEFT_TOP, &t!("{n} badges", n = b.items.len()), w::font_semibold(18.0 * s), skin_t.as_ref().unwrap_or(&f.t).text_dim, width);
    y += 34.0 * s;

    if b.items.is_empty() {
        if back_empty(bp, ui, f, y, icons::MEDAL, t!("No badges yet."), "") {
            bp.back(f.now);
        }
        return y - top + 340.0 * s;
    }

    // Retain the same visual row when a refreshed badge list is reordered.
    // Only truly indistinguishable duplicates need a relative occurrence number.
    let mut occurrences = HashMap::<Id, usize>::new();
    let row_rad = surface_radius(12.0, steam_skin, s);
    let icon_rad = surface_radius(8.0, steam_skin, s);
    for (i, badge) in b.items.iter().enumerate() {
        let rect = Rect::from_min_size(pos2(left, y), vec2(width, 92.0 * s));
        let identity = Id::unique(("bp-prof-badge", id, badge.url.as_str(), badge.title.as_str()));
        let occurrence = occurrences.entry(identity).or_default();
        let row_id = Id::unique((identity, *occurrence));
        *occurrence += 1;
        if i == 0 { bp.preferred = Some(row_id); }
        let hit = bp.focus.item(ui, row_id, rect, ui.clip_rect(), Place::Page);
        if rect.intersects(ui.clip_rect()) {
            let pt = skin_t.as_ref().unwrap_or(&f.t);
            ui.painter().rect_filled(rect, paint::radius(row_rad), surface_row_fill(&f.t, steam_skin, 0.80, hit.glow));
            if steam_skin {
                ui.painter().rect_stroke(rect, paint::radius(row_rad), surface_border(true, 0), egui::StrokeKind::Inside);
            }
            let icon_r = Rect::from_center_size(pos2(rect.left() + 48.0 * s, rect.center().y), vec2(68.0 * s, 68.0 * s));
            if let Some(u) = &badge.icon {
                if !w::paint_contain(ui, icon_r, u, Align2::CENTER_CENTER) {
                    paint::skeleton(ui, pt, icon_r, paint::radius(icon_rad));
                }
            } else {
                ui.painter().text(icon_r.center(), Align2::CENTER_CENTER, icons::MEDAL, w::font(32.0 * s), pt.accent);
            }
            let tx = icon_r.right() + 20.0 * s;
            let cards = card_set_of(&badge.url).is_some();
            let right_w = if cards { 230.0 * s } else { 44.0 * s };
            let p = ui.painter();
            paint::line(p, pos2(tx, rect.top() + 14.0 * s), Align2::LEFT_TOP, &badge.title, w::font_semibold(20.0 * s), pt.text, rect.right() - tx - right_w);
            paint::line(p, pos2(tx, rect.center().y), Align2::LEFT_CENTER, &badge.detail, w::font(16.5 * s), pt.accent, rect.right() - tx - right_w);
            paint::line(p, pos2(tx, rect.bottom() - 12.0 * s), Align2::LEFT_BOTTOM, &badge.unlocked, w::font(14.5 * s), pt.text_faint, rect.right() - tx - right_w);
            if cards {
                p.text(pos2(rect.right() - 18.0 * s, rect.center().y), Align2::RIGHT_CENTER, format!("{}  {}", t!("Card collection"), icons::CARET_RIGHT), w::font_medium(16.5 * s), pt.text_dim);
            } else if !badge.url.is_empty() {
                p.text(pos2(rect.right() - 18.0 * s, rect.center().y), Align2::RIGHT_CENTER, icons::EXTERNAL, w::font(16.0 * s), pt.text_faint);
            }
        }
        if hit.focused {
            apply_profile_focus_ring(bp, ui, rect, row_rad, None, steam_skin, s);
        }
        if hit.activated {
            open_badge(bp, ui.ctx(), id, badge, f.now, f.actions);
        }
        y += 104.0 * s;
    }
    y - top + 36.0 * s
}

// ============================================================================
// Profile Card Collection Subpage (`Page::ProfileCards(SteamId, AppId, bool)`)
// ============================================================================

pub(super) fn cards_page(bp: &mut BigPicture, ui: &mut Ui, f: &mut Frame, top: f32, raw_id: SteamId, app: AppId, foil: bool) -> f32 {
    let id = profile_surface_subject(bp, ui, f, Page::ProfileCards(raw_id, app, foil), raw_id);
    let key = (id, app, foil);
    let scope = (!f.app.demo).then(|| CardReadScope::current(&f.app.state, key)).flatten();
    bp.profile.card_reads.bind(scope.map(CardReadScope::binding));
    let s = f.s;
    let steam_skin = is_steam_skin(ui.ctx());
    let skin_t = steam_skin.then(|| super::steam_skin_modals::steam_surface_theme(&f.t));
    let left = f.view.left() + f.pad;
    let width = (f.view.width() - 2.0 * f.pad).min(1380.0 * s);
    let mut y = top + 24.0 * s;

    if id == 0 || app == 0 {
        heading(ui, f, &mut y, t!("Card collection"));
        let reason = if id == 0 { profile_unavailable_reason(&f.app.state) }
            else { t!("This page needs a connection to Steam.") };
        if back_empty(bp, ui, f, y, icons::USER_CIRCLE, t!("Couldn't open this profile"), reason) {
            bp.back(f.now);
        }
        return y - top + 340.0 * s;
    }

    let (_, access) = ensure_profile_loaded(bp, f, id);
    if access != ProfileContentAccess::Open {
        bp.profile.card_reads.bind(None);
        heading(ui, f, &mut y, t!("Card collection"));
        profile_access_back(bp, ui, f, y, id, access);
        return y - top + 370.0 * s;
    }
    let Some(scope) = scope else {
        heading(ui, f, &mut y, t!("Card collection"));
        let title = if can_fetch(&f.app.state) { t!("Couldn't open this profile") }
            else { offline_status_label(&f.app.state) };
        if back_empty(bp, ui, f, y, icons::PLUGS, title, t!("This page needs a connection to Steam.")) {
            bp.back(f.now);
        }
        return y - top + 370.0 * s;
    };

    let active_page = Page::ProfileCards(raw_id, app, foil);
    let interact = ui.is_enabled() && ui.is_visible() && !f.app.exiting && bp.page() == active_page;
    // The backend owns invalidation at the login boundary. A value in the
    // matching public projection can be displayed, but is not a fresh retry
    // receipt; an unchanged error doesn't prove the retry completed.
    let cached = scope.projected(&f.app.state).cloned();
    if interact && bp.profile.card_reads.initial(scope, cached.is_some()) {
        f.app.client.send(Command::LoadCardSet { steam_id: id, app_id: app, foil });
    }
    if let Some(result) = &cached {
        bp.profile.card_reads.result_changed(scope, result);
    }
    let set = match cached {
        None => {
            heading(ui, f, &mut y, t!("Card collection"));
            let pt = skin_t.as_ref().unwrap_or(&f.t);
            let skel_r = paint::radius(surface_radius(12.0, steam_skin, s));
            for _ in 0..4 {
                paint::skeleton(ui, pt, Rect::from_min_size(pos2(left, y), vec2(width, 96.0 * s)), skel_r);
                y += 108.0 * s;
            }
            return y - top + 32.0 * s;
        }
        Some(Err(e)) => {
            let private = e == "private";
            let retry_wait = bp.profile.card_reads.retry_wait(scope, &e, f.now);
            let (icon, title, body) = if private {
                (icons::LOCK_SIMPLE, t!("This card collection is hidden"), t!("Its owner has chosen to keep it private."))
            } else {
                let body = match retry_wait {
                    Some(true) => t!("Retry requested. Waiting for Steam."),
                    Some(false) => t!("No updated result from Steam yet."),
                    None => e.as_str(),
                };
                (icons::PLUGS, t!("Couldn't load the card collection"), body)
            };
            heading(ui, f, &mut y, t!("Card collection"));
            if back_empty(bp, ui, f, y, icon, title, body) {
                bp.back(f.now);
                return y - top + 430.0 * s;
            }
            if retry_wait == Some(true) {
                ui.ctx().request_repaint_after(std::time::Duration::from_secs(1));
            } else if !private && interact {
                let retry_id = Id::unique(("bp-cards-retry", scope.owner, scope.epoch, key));
                let (rect, hit) = profile_button(bp, ui, f, retry_id, pos2(left, y + 336.0 * s),
                    150.0 * s, None, t!("Try again"), Kind::Primary);
                bp.preferred = Some(retry_id);
                if hit.activated && ui.clip_rect().contains_rect(rect) && bp.page() == active_page
                    && matches!(scope.projected(&f.app.state), Some(Err(current)) if current == &e)
                    && bp.profile.card_reads.retry(scope, &e, f.now)
                {
                    f.app.client.send(Command::LoadCardSet { steam_id: id, app_id: app, foil });
                    ui.ctx().request_repaint();
                }
            }
            return y - top + 430.0 * s;
        }
        Some(Ok(s)) => s,
    };

    // Game header row
    let header_id = Id::unique(("bp-cards-game", app));
    bp.preferred = Some(header_id);
    let hdr_rad = surface_radius(14.0, steam_skin, s);
    let img_rad = surface_radius(8.0, steam_skin, s);
    let header_r = Rect::from_min_size(pos2(left, y), vec2(width, 108.0 * s));
    let h_hit = bp.focus.item(ui, header_id, header_r, ui.clip_rect(), Place::Page);
    if header_r.intersects(ui.clip_rect()) {
        let pt = skin_t.as_ref().unwrap_or(&f.t);
        ui.painter().rect_filled(header_r, paint::radius(hdr_rad), surface_row_fill(&f.t, steam_skin, 0.84, h_hit.glow));
        if steam_skin {
            ui.painter().rect_stroke(header_r, paint::radius(hdr_rad), surface_border(true, 0), egui::StrokeKind::Inside);
        }
        let img = Rect::from_center_size(pos2(header_r.left() + 114.0 * s, header_r.center().y), vec2(196.0 * s, 82.0 * s));
        if !w::paint_cover(ui, img, &art::header(app), paint::radius(img_rad)) {
            paint::skeleton(ui, pt, img, paint::radius(img_rad));
        }
        let tx = img.right() + 22.0 * s;
        let p = ui.painter();
        paint::line(p, pos2(tx, header_r.top() + 22.0 * s), Align2::LEFT_TOP, &set.title, w::font_bold(26.0 * s), pt.text, header_r.right() - tx - 24.0 * s);
        let sub = [set.playtime.as_str(), set.drops.as_str()].into_iter().filter(|x| !x.is_empty()).collect::<Vec<_>>().join("  ·  ");
        if !sub.is_empty() {
            paint::line(p, pos2(tx, header_r.bottom() - 24.0 * s), Align2::LEFT_BOTTOM, &sub, w::font(17.0 * s), pt.text_dim, header_r.right() - tx - 24.0 * s);
        }
    }
    if h_hit.focused {
        apply_profile_focus_ring(bp, ui, header_r, hdr_rad, None, steam_skin, s);
    }
    if h_hit.activated {
        open_game(bp, f, app);
    }
    y += 126.0 * s;

    // Normal / Foil switcher
    let normal_id = Id::unique(("bp-cards-normal", app));
    let foil_id = Id::unique(("bp-cards-foil", app));
    let (nr, nhit) = profile_button(bp, ui, f, normal_id, pos2(left, y), 150.0 * s, None, t!("Normal"), if !foil { Kind::Primary } else { Kind::Secondary });
    let (fr, fhit) = profile_button(bp, ui, f, foil_id, pos2(nr.right() + 14.0 * s, y), 150.0 * s, None, t!("Foil"), if foil { Kind::Primary } else { Kind::Secondary });
    if nhit.activated && foil {
        bp.replace_top(Page::ProfileCards(id, app, false), f.now);
        set_focus(bp, normal_id);
    } else if fhit.activated && !foil {
        bp.replace_top(Page::ProfileCards(id, app, true), f.now);
        set_focus(bp, foil_id);
    }
    y = nr.bottom().max(fr.bottom()) + 20.0 * s;

    let tile_rad = surface_radius(12.0, steam_skin, s);
    // Crafted badge
    if let Some(b) = &set.badge {
        let br = Rect::from_min_size(pos2(left, y), vec2(width, 88.0 * s));
        if br.intersects(ui.clip_rect()) {
            let pt = skin_t.as_ref().unwrap_or(&f.t);
            ui.painter().rect_filled(br, paint::radius(tile_rad), surface_card_fill(&f.t, steam_skin, 0.8));
            if steam_skin {
                ui.painter().rect_stroke(br, paint::radius(tile_rad), surface_border(true, 0), egui::StrokeKind::Inside);
            }
            let ir = Rect::from_center_size(pos2(br.left() + 48.0 * s, br.center().y), vec2(66.0 * s, 66.0 * s));
            if let Some(u) = &b.icon {
                if !w::paint_contain(ui, ir, u, Align2::CENTER_CENTER) {
                    paint::skeleton(ui, pt, ir, paint::radius(img_rad));
                }
            }
            let tx = ir.right() + 18.0 * s;
            let p = ui.painter();
            paint::line(p, pos2(tx, br.top() + 14.0 * s), Align2::LEFT_TOP, &b.name, w::font_bold(19.5 * s), pt.text, br.right() - tx - 20.0 * s);
            paint::line(p, pos2(tx, br.center().y), Align2::LEFT_CENTER, &b.level, w::font(16.0 * s), pt.accent, br.right() - tx - 20.0 * s);
            paint::line(p, pos2(tx, br.bottom() - 12.0 * s), Align2::LEFT_BOTTOM, &b.unlocked, w::font(14.5 * s), pt.text_faint, br.right() - tx - 20.0 * s);
        }
        y += 104.0 * s;
    } else {
        paint::line(ui.painter(), pos2(left, y), Align2::LEFT_TOP, t!("No badge crafted yet."), w::font(18.0 * s), skin_t.as_ref().unwrap_or(&f.t).text_faint, width);
        y += 34.0 * s;
    }

    let have = set.cards.iter().filter(|c| c.count > 0).count();
    let total = set.cards.len();
    {
        let pt = skin_t.as_ref().unwrap_or(&f.t);
        paint::line(ui.painter(), pos2(left, y), Align2::LEFT_TOP, &t!("Collected {n} of {total} cards", n = have, total = total), w::font_bold(20.0 * s), pt.text, width);
        y += 30.0 * s;
        profile_progress_bar(ui, pt, Rect::from_min_size(pos2(left, y), vec2(width.min(520.0 * s), 8.0 * s)), safe_unit_progress(have as f32 / total.max(1) as f32), steam_skin, s);
        y += 18.0 * s;
        if have == total && total > 0 {
            paint::line(ui.painter(), pos2(left, y), Align2::LEFT_TOP, t!("Every card is collected: the next badge level can be crafted on Steam."), w::font(16.5 * s), pt.online, width);
            y += 28.0 * s;
        }
    }
    y += 12.0 * s;

    let tile_w = 172.0 * s;
    let tile_h = 264.0 * s;
    let gap = 16.0 * s;
    let cols = (((width + gap) / (tile_w + gap)).floor() as usize).max(2);
    for (row_i, row) in set.cards.chunks(cols).enumerate() {
        for (c_i, c) in row.iter().enumerate() {
            let r = Rect::from_min_size(pos2(left + c_i as f32 * (tile_w + gap), y), vec2(tile_w, tile_h));
            let hit = bp.focus.item(ui, Id::unique(("bp-card-tile", app, foil, row_i * cols + c_i)), r, ui.clip_rect(), Place::Page);
            if r.intersects(ui.clip_rect()) {
                let pt = skin_t.as_ref().unwrap_or(&f.t);
                ui.painter().rect_filled(r, paint::radius(tile_rad), surface_row_fill(&f.t, steam_skin, 0.82, hit.glow));
                if steam_skin {
                    ui.painter().rect_stroke(r, paint::radius(tile_rad), surface_border(true, 0), egui::StrokeKind::Inside);
                }
                let img = Rect::from_min_size(r.min + vec2(8.0 * s, 8.0 * s), vec2(tile_w - 16.0 * s, 196.0 * s));
                if !w::paint_cover(ui, img, &c.image, paint::radius(img_rad)) {
                    paint::skeleton(ui, pt, img, paint::radius(img_rad));
                }
                let p = ui.painter();
                if c.count == 0 {
                    p.rect_filled(img, paint::radius(img_rad), pt.bg.gamma_multiply(0.65));
                }
                if c.count > 1 {
                    paint::badge(p, img.right_top() + vec2(-8.0 * s, 8.0 * s), Align2::RIGHT_TOP, &format!("×{}", c.count), s * 0.85, pt.accent, pt.on_accent);
                }
                let col = if c.count > 0 { pt.text } else { pt.text_faint };
                paint::line(p, pos2(r.left() + 10.0 * s, img.bottom() + 14.0 * s), Align2::LEFT_TOP, &c.name, w::font_semibold(16.0 * s), col, tile_w - 20.0 * s);
                paint::line(p, pos2(r.left() + 10.0 * s, img.bottom() + 36.0 * s), Align2::LEFT_TOP, &c.series, w::font(14.0 * s), pt.text_faint, tile_w - 20.0 * s);
            }
            if hit.focused {
                apply_profile_focus_ring(bp, ui, r, tile_rad, None, steam_skin, s);
            }
        }
        y += tile_h + gap;
    }
    y - top + 36.0 * s
}

// ============================================================================
// Profile Reviews Subpage (`Page::ProfileReviews(SteamId)`)
// ============================================================================

struct ProfileReviewText {
    origin: egui::Pos2,
    galley: std::sync::Arc<egui::Galley>,
}

impl ProfileReviewText {
    fn bottom(&self) -> f32 {
        self.origin.y + self.galley.size().y
    }

    fn paint(self, p: &egui::Painter, text: &str, color: Color32) {
        paint::line_galley(p, self.origin, Align2::LEFT_TOP, text, self.galley, color);
    }
}

fn profile_review_text(
    p: &egui::Painter, origin: egui::Pos2, width: f32, text: &str,
    font: egui::FontId, color: Color32, rows: usize,
) -> Option<ProfileReviewText> {
    if text.is_empty() {
        return None;
    }
    let mut job = egui::text::LayoutJob::simple(text.to_owned(), font, color, width.max(1.0));
    job.wrap.max_rows = rows;
    job.wrap.overflow_character = Some('…');
    Some(ProfileReviewText { origin, galley: p.layout_job(job) })
}

struct ProfileReviewCardLayout {
    rect: Rect,
    art: Rect,
    text: [Option<ProfileReviewText>; 4],
}

// The measured galleys are also what gets painted. The preview retains its six
// line cap, but small screens and long Unicode markup don't allocate height by
// byte count or let the next card/helpful footnote overwrite those lines.
fn profile_review_card_layout(
    p: &egui::Painter, top: egui::Pos2, width: f32, s: f32,
    copy: [&str; 4], colors: [Color32; 4],
) -> ProfileReviewCardLayout {
    let pad = (20.0 * s).min(width * 0.15);
    let inner = (width - 2.0 * pad).max(1.0);
    let left = top.x + pad;
    let gap = 14.0 * s;
    let art_w = (180.0 * s).min(inner);
    let art = Rect::from_min_size(pos2(left, top.y + pad), vec2(art_w, art_w * (76.0 / 180.0)));
    let stacked = inner < 392.0 * s;
    let (title_x, title_top, title_width) = if stacked {
        (left, art.bottom() + gap, inner)
    } else {
        (art.right() + gap, art.top(), inner - art_w - gap)
    };
    let [title, meta, body, helpful] = copy;
    let title_line = profile_review_text(p, pos2(title_x, title_top), title_width, title,
        w::font_bold(20.5 * s), colors[0], 2);
    let meta_top = title_line.as_ref().map_or(title_top, |line| line.bottom() + 5.0 * s);
    let meta_line = profile_review_text(p, pos2(title_x, meta_top), title_width, meta,
        w::font(16.0 * s), colors[1], 2);
    let top_end = art.bottom().max(meta_line.as_ref().map_or_else(
        || title_line.as_ref().map_or(title_top, ProfileReviewText::bottom),
        ProfileReviewText::bottom,
    ));
    let body_line = profile_review_text(p, pos2(left, top_end + gap), inner, body,
        w::font(17.5 * s), colors[2], 6);
    let helpful_top = body_line.as_ref().map_or(top_end, ProfileReviewText::bottom) + gap;
    let helpful_line = profile_review_text(p, pos2(left, helpful_top), inner, helpful,
        w::font(14.5 * s), colors[3], 2);
    let bottom = helpful_line.as_ref().map_or_else(
        || body_line.as_ref().map_or(top_end, ProfileReviewText::bottom),
        ProfileReviewText::bottom,
    );
    ProfileReviewCardLayout {
        rect: Rect::from_min_max(top, pos2(top.x + width, bottom + pad)),
        art,
        text: [title_line, meta_line, body_line, helpful_line],
    }
}

// A row activates a game route, not its current array index. Keep duplicate
// same-game previews distinguishable, while a changed app can't claim old A.
fn profile_review_row_id(owner: SteamId, page: u32, app: AppId, occurrence: usize) -> Id {
    Id::unique(("bp-prof-rev", owner, page, app, occurrence))
}

fn first_profile_review_row(owner: SteamId, page: u32, reviews: &model::UserReviews) -> Option<Id> {
    reviews.items.first().map(|r| profile_review_row_id(owner, page, r.app_id, 0))
}

pub(super) fn reviews_page(bp: &mut BigPicture, ui: &mut Ui, f: &mut Frame, top: f32, raw_id: SteamId) -> f32 {
    let id = profile_surface_subject(bp, ui, f, Page::ProfileReviews(raw_id), raw_id);
    let s = f.s;
    let steam_skin = is_steam_skin(ui.ctx());
    let skin_t = steam_skin.then(|| super::steam_skin_modals::steam_surface_theme(&f.t));
    let inset = f.pad.min(f.view.width() * 0.22).max(0.0);
    let left = f.view.left() + inset;
    let width = (f.view.width() - 2.0 * inset).min(1380.0 * s).max(1.0);
    let mut y = top + 24.0 * s;

    if id == 0 {
        if back_empty(bp, ui, f, y, icons::USER_CIRCLE, t!("Couldn't open this profile"), profile_unavailable_reason(&f.app.state)) {
            bp.back(f.now);
        }
        return y - top + 340.0 * s;
    }

    let online = can_fetch(&f.app.state);
    let (mine, access) = ensure_profile_loaded(bp, f, id);
    if access != ProfileContentAccess::Open || !online {
        profile_access_back(bp, ui, f, y, id, if access == ProfileContentAccess::Open { ProfileContentAccess::Offline } else { access });
        return y - top + 340.0 * s;
    }
    let page = bp.profile.review_page.max(1);
    bp.profile.request_review_page(&f.app.state, &f.app.client, id, page);
    let name = profile_display_name(&f.app.state, id);

    let title = if mine { t!("Your reviews").to_string() } else { t!("{name}'s reviews", name = name) };
    heading(ui, f, &mut y, &title);

    let reviews = match f.app.state.reviews.get(&(id, page)).cloned() {
        None => {
            let pt = skin_t.as_ref().unwrap_or(&f.t);
            let skel_r = paint::radius(surface_radius(12.0, steam_skin, s));
            for _ in 0..4 {
                paint::skeleton(ui, pt, Rect::from_min_size(pos2(left, y), vec2(width, 148.0 * s)), skel_r);
                y += 164.0 * s;
            }
            return y - top + 32.0 * s;
        }
        Some(Err(e)) => {
            let body = if e == "private" { t!("Its owner has chosen to keep it private.").to_string() } else { e };
            if back_empty(bp, ui, f, y, icons::LOCK_SIMPLE, t!("These reviews are hidden"), &body) {
                bp.back(f.now);
            }
            return y - top + 340.0 * s;
        }
        Some(Ok(r)) => r,
    };

    paint::line(ui.painter(), pos2(left, y - 4.0 * s), Align2::LEFT_TOP, &t!("{n} reviews", n = reviews.total), w::font(18.0 * s), skin_t.as_ref().unwrap_or(&f.t).text_dim, width);
    y += 34.0 * s;

    if reviews.items.is_empty() {
        if back_empty(bp, ui, f, y, icons::THUMBS_UP, t!("No reviews yet"), "") {
            bp.back(f.now);
        }
        return y - top + 340.0 * s;
    }

    bp.preferred = first_profile_review_row(id, page, &reviews);
    let card_rad = surface_radius(14.0, steam_skin, s);
    let img_rad = surface_radius(8.0, steam_skin, s);
    let mut occurrences = HashMap::<AppId, usize>::new();
    for r in &reviews.items {
        let count = occurrences.entry(r.app_id).or_default();
        let row_id = profile_review_row_id(id, page, r.app_id, *count);
        *count += 1;
        let pt = skin_t.as_ref().unwrap_or(&f.t);
        let (icon, verdict, color) = if r.recommended {
            (icons::THUMBS_UP, t!("Recommended|review"), pt.online)
        } else {
            (icons::THUMBS_DOWN, t!("Not Recommended"), pt.danger)
        };
        let head = match f.app.state.app_name(r.app_id) {
            Some(gname) => format!("{icon}  {verdict}  ·  {gname}"),
            None => format!("{icon}  {verdict}"),
        };
        let meta = [r.hours.as_str(), r.posted.as_str()].into_iter().filter(|x| !x.is_empty()).collect::<Vec<_>>().join("  ·  ");
        let copy = [head.as_str(), meta.as_str(), r.text.as_str(), r.helpful.as_str()];
        let colors = [color, pt.text_dim, pt.text, pt.text_faint];
        let layout = profile_review_card_layout(ui.painter(), pos2(left, y), width, s, copy, colors);
        let card = layout.rect;
        let hit = bp.focus.item(ui, row_id, card, ui.clip_rect(), Place::Page);
        if card.intersects(ui.clip_rect()) {
            ui.painter().rect_filled(card, paint::radius(card_rad), surface_row_fill(&f.t, steam_skin, 0.82, hit.glow));
            if steam_skin {
                ui.painter().rect_stroke(card, paint::radius(card_rad), surface_border(true, 0), egui::StrokeKind::Inside);
            }
            let art_url = r.capsule.clone().unwrap_or_else(|| art::header(r.app_id));
            if !w::paint_cover(ui, layout.art, &art_url, paint::radius(img_rad)) {
                paint::skeleton(ui, pt, layout.art, paint::radius(img_rad));
            }
            let p = ui.painter().with_clip_rect(ui.clip_rect().intersect(card));
            for ((line, text), ink) in layout.text.into_iter().zip(copy).zip(colors) {
                if let Some(line) = line {
                    line.paint(&p, text, ink);
                }
            }
        }
        if hit.focused {
            apply_profile_focus_ring(bp, ui, card, card_rad, None, steam_skin, s);
        }
        if hit.activated {
            open_game(bp, f, r.app_id);
        }
        y = card.bottom() + 16.0 * s;
    }

    let pages = reviews.total.div_ceil(REVIEWS_PER_PAGE).max(1);
    if pages > 1 {
        y += 8.0 * s;
        let btn_h = profile_button_height(s, steam_skin);
        let mut bx = left;
        let prev_id = Id::unique(("bp-prof-rev-prev", id));
        let next_id = Id::unique(("bp-prof-rev-next", id));
        if page > 1 {
            let (r, hit) = profile_button(bp, ui, f, prev_id, pos2(bx, y), 0.0, Some(icons::CARET_LEFT), t!("Previous"), Kind::Secondary);
            if hit.activated && (online || f.app.state.reviews.contains_key(&(id, page - 1))) {
                let target_page = page - 1;
                let target_first = f.app.state.reviews.get(&(id, target_page))
                    .and_then(|result| result.as_ref().ok())
                    .and_then(|target| first_profile_review_row(id, target_page, target))
                    .unwrap_or(prev_id);
                bp.profile.review_page = target_page;
                set_focus(bp, boundary_pagination_focus(prev_id, next_id, target_first, target_page, pages, true));
            }
            bx = r.right() + 16.0 * s;
        }
        let label = t!("Page {n} of {total}", n = page, total = pages);
        let lw = paint::text_width(ui.painter(), &label, w::font_medium(18.5 * s));
        let label_cy = if steam_skin { y + btn_h * 0.5 } else { y + 30.0 * s };
        ui.painter().text(pos2(bx, label_cy), Align2::LEFT_CENTER, &label, w::font_medium(18.5 * s), skin_t.as_ref().unwrap_or(&f.t).text_dim);
        bx += lw + 18.0 * s;
        if page < pages {
            let (_, hit) = profile_button(bp, ui, f, next_id, pos2(bx, y), 0.0, Some(icons::CARET_RIGHT), t!("Next"), Kind::Secondary);
            if hit.activated && (online || f.app.state.reviews.contains_key(&(id, page + 1))) {
                let target_page = page + 1;
                let target_first = f.app.state.reviews.get(&(id, target_page))
                    .and_then(|result| result.as_ref().ok())
                    .and_then(|target| first_profile_review_row(id, target_page, target))
                    .unwrap_or(next_id);
                bp.profile.review_page = target_page;
                set_focus(bp, boundary_pagination_focus(prev_id, next_id, target_first, target_page, pages, false));
            }
        }
        y += btn_h + 14.0 * s;
    }
    y - top + 36.0 * s
}

// ============================================================================
// Profile Groups Subpage (`Page::ProfileGroups(SteamId)`)
// ============================================================================

pub(super) fn groups_page(bp: &mut BigPicture, ui: &mut Ui, f: &mut Frame, top: f32, raw_id: SteamId) -> f32 {
    let id = profile_surface_subject(bp, ui, f, Page::ProfileGroups(raw_id), raw_id);
    let s = f.s;
    let steam_skin = is_steam_skin(ui.ctx());
    let skin_t = steam_skin.then(|| super::steam_skin_modals::steam_surface_theme(&f.t));
    let left = f.view.left() + f.pad;
    let width = (f.view.width() - 2.0 * f.pad).min(1380.0 * s);
    let mut y = top + 24.0 * s;

    if id == 0 {
        if back_empty(bp, ui, f, y, icons::USER_CIRCLE, t!("Couldn't open this profile"), profile_unavailable_reason(&f.app.state)) {
            bp.back(f.now);
        }
        return y - top + 340.0 * s;
    }

    let online = can_fetch(&f.app.state);
    let (mine, access) = ensure_profile_loaded(bp, f, id);
    if access != ProfileContentAccess::Open || !online {
        profile_access_back(bp, ui, f, y, id, if access == ProfileContentAccess::Open { ProfileContentAccess::Offline } else { access });
        return y - top + 340.0 * s;
    }
    if bp.profile.lists_requested.insert((id, 3, 0)) {
        f.app.client.send(Command::LoadGroups { steam_id: id });
    }
    let name = profile_display_name(&f.app.state, id);

    let title = if mine { t!("Your groups").to_string() } else { t!("{name}'s groups", name = name) };
    heading(ui, f, &mut y, &title);

    let groups = match f.app.state.groups.get(&id).cloned() {
        None => {
            let pt = skin_t.as_ref().unwrap_or(&f.t);
            let skel_r = paint::radius(surface_radius(12.0, steam_skin, s));
            for _ in 0..6 {
                paint::skeleton(ui, pt, Rect::from_min_size(pos2(left, y), vec2(width, 82.0 * s)), skel_r);
                y += 94.0 * s;
            }
            return y - top + 32.0 * s;
        }
        Some(Err(e)) => {
            let body = if e == "private" { t!("Its owner has chosen to keep it private.").to_string() } else { e };
            if back_empty(bp, ui, f, y, icons::LOCK_SIMPLE, t!("These groups are hidden"), &body) {
                bp.back(f.now);
            }
            return y - top + 340.0 * s;
        }
        Some(Ok(g)) => g,
    };

    paint::line(ui.painter(), pos2(left, y - 4.0 * s), Align2::LEFT_TOP, &t!("{n} groups", n = groups.len()), w::font(18.0 * s), skin_t.as_ref().unwrap_or(&f.t).text_dim, width);
    y += 34.0 * s;

    if groups.is_empty() {
        if back_empty(bp, ui, f, y, icons::USERS_THREE, t!("Not in any groups"), "") {
            bp.back(f.now);
        }
        return y - top + 340.0 * s;
    }

    bp.preferred = Some(Id::unique(("bp-prof-group", id, 0usize)));
    let row_rad = surface_radius(12.0, steam_skin, s);
    let img_rad = surface_radius(8.0, steam_skin, s);
    for (i, g) in groups.iter().enumerate() {
        let rect = Rect::from_min_size(pos2(left, y), vec2(width, 84.0 * s));
        let hit = bp.focus.item(ui, Id::unique(("bp-prof-group", id, i)), rect, ui.clip_rect(), Place::Page);
        if rect.intersects(ui.clip_rect()) {
            let pt = skin_t.as_ref().unwrap_or(&f.t);
            ui.painter().rect_filled(rect, paint::radius(row_rad), surface_row_fill(&f.t, steam_skin, 0.80, hit.glow));
            if steam_skin {
                ui.painter().rect_stroke(rect, paint::radius(row_rad), surface_border(true, 0), egui::StrokeKind::Inside);
            }
            let img = Rect::from_center_size(pos2(rect.left() + 44.0 * s, rect.center().y), vec2(60.0 * s, 60.0 * s));
            if let Some(u) = &g.avatar {
                if !w::paint_cover(ui, img, u, paint::radius(img_rad)) {
                    paint::skeleton(ui, pt, img, paint::radius(img_rad));
                }
            } else {
                ui.painter().rect_filled(img, paint::radius(img_rad), pt.raised);
            }
            let tx = img.right() + 18.0 * s;
            let sub = [g.members.as_str(), g.online.as_str()].into_iter().filter(|x| !x.is_empty()).collect::<Vec<_>>().join("  ·  ");
            let p = ui.painter();
            paint::line(p, pos2(tx, rect.top() + 17.0 * s), Align2::LEFT_TOP, &g.name, w::font_semibold(20.0 * s), pt.text, rect.right() - tx - 48.0 * s);
            paint::line(p, pos2(tx, rect.bottom() - 17.0 * s), Align2::LEFT_BOTTOM, &sub, w::font(16.0 * s), pt.text_dim, rect.right() - tx - 48.0 * s);
            p.text(pos2(rect.right() - 18.0 * s, rect.center().y), Align2::RIGHT_CENTER, icons::EXTERNAL, w::font(16.0 * s), pt.text_faint);
        }
        if hit.focused {
            apply_profile_focus_ring(bp, ui, rect, row_rad, None, steam_skin, s);
        }
        if hit.activated && !g.url.is_empty() {
            crate::links::open_page(ui.ctx(), &g.url);
        }
        y += 96.0 * s;
    }
    y - top + 36.0 * s
}

// ============================================================================
// Native Big Picture Edit Profile (`Page::ProfileEdit`)
// ============================================================================

pub(super) fn edit_page(bp: &mut BigPicture, ui: &mut Ui, f: &mut Frame) -> f32 {
    let s = f.s;
    let me = profile_surface_subject(bp, ui, f, Page::ProfileEdit, 0);
    if me == 0 {
        if back_empty(bp, ui, f, f.view.top() + 24.0 * s, icons::USER_CIRCLE, t!("Couldn't open this profile"), profile_unavailable_reason(&f.app.state)) {
            bp.back(f.now);
        }
        return f.view.height();
    }
    let online = can_fetch(&f.app.state);
    let privacy_interrupted = bp.profile.edit.bind_privacy(privacy_scope(&f.app.state));
    let privacy_expired = bp.profile.edit.privacy_write.expire(std::time::Instant::now());
    if privacy_expired {
        bp.profile.edit.privacy_lease = None;
        bp.profile.edit.asked = false;
    }
    if privacy_interrupted || privacy_expired {
        f.actions.push(Action::Toast(t!("Could not confirm the write. Check the saved value before trying again.").into()));
    }
    if bp.profile.edit.privacy_write.is_pending() {
        ui.ctx().request_repaint_after(std::time::Duration::from_millis(250));
    }
    bp.preferred = Some(Id::unique(("bp-pedit-sec", bp.profile.edit.section as usize)));
    if online && !bp.profile.edit.asked {
        bp.profile.edit.asked = true;
        f.app.client.send(Command::LoadProfileEdit { language: lang() });
    }
    if bp.profile.edit.draft.is_none() && !bp.profile.edit.reloading {
        if let Some(Ok(e)) = bp.profile.edit.cached(&f.app.state) {
            bp.profile.edit.general.seed(privacy_scope(&f.app.state), &mut bp.profile.edit.base, &mut bp.profile.edit.draft, e);
            if let Some(d) = &mut bp.profile.edit.draft { d.privacy = ProfilePrivacy::default(); }
            if let Some(base) = &mut bp.profile.edit.base { base.privacy = ProfilePrivacy::default(); }
        }
    }

    let left = f.view.left() + f.pad;
    let total_w = f.view.width() - 2.0 * f.pad;
    let rail_w = (260.0 * s).min(total_w * 0.25);
    let gap = 28.0 * s;
    let body_left = left + rail_w + gap;
    let body_w = (total_w - rail_w - gap).max(320.0 * s);

    let top = f.view.top() + 8.0 * s - 88.0 * s * bp.bar_hide;
    let bottom = f.view.bottom() - 10.0 * s;
    let rail_view = Rect::from_min_max(pos2(left - 10.0 * s, top), pos2(left + rail_w + 10.0 * s, bottom));
    let body_view = Rect::from_min_max(pos2(body_left - 10.0 * s, top), pos2(body_left + body_w + 10.0 * s, bottom));
    let steam_skin = is_steam_skin(ui.ctx());
    let skin_t = steam_skin.then(|| super::steam_skin_modals::steam_surface_theme(&f.t));
    if steam_skin {
        let p = ui.painter();
        p.rect_filled(rail_view, CornerRadius::ZERO, zoo::RAIL_BG);
        p.rect_filled(body_view, CornerRadius::ZERO, zoo::PANE_BG);
        p.rect_stroke(rail_view, CornerRadius::ZERO, Stroke::new(1.0, SpPalette::FIELD_SEPARATOR), egui::StrokeKind::Inside);
        p.rect_stroke(body_view, CornerRadius::ZERO, Stroke::new(1.0, SpPalette::FIELD_SEPARATOR), egui::StrokeKind::Inside);
    }

    // ---- Left section rail ----
    let rail_clip = rail_view.intersect(ui.clip_rect());
    let mut rail_ui = ui.new_child(egui::UiBuilder::new().max_rect(rail_view));
    rail_ui.set_clip_rect(rail_clip);
    let mut ry = rail_view.top() + 4.0 * s - bp.profile.edit.rail_scroll.pos;
    let mut rail_focused = None;

    // Header
    let rail_title_col = if steam_skin { SpPalette::HIGH_EMPHASIS } else { f.t.text };
    paint::line(rail_ui.painter(), pos2(left + 6.0 * s, ry + 2.0 * s), Align2::LEFT_TOP, t!("Edit profile"), w::font_bold(24.0 * s), rail_title_col, rail_w - 12.0 * s);
    ry += 40.0 * s;

    let nav_h = 42.0 * s;
    let nav_step = 48.0 * s;
    for sec in EditSection::ALL {
        let id = Id::unique(("bp-pedit-sec", sec as usize));
        let r = Rect::from_min_size(pos2(left, ry), vec2(rail_w, nav_h));
        let hit = bp.focus.item(&rail_ui, id, r, rail_clip, Place::Bar);
        let selected = bp.profile.edit.section == sec;
        if r.intersects(rail_clip) {
            let p = rail_ui.painter();
            if steam_skin {
                let (fill, icon_col, text_col) = if hit.focused {
                    (SpPalette::FOCUS_BG, SpPalette::FOCUS_INK, SpPalette::FOCUS_INK)
                } else if selected {
                    (SpPalette::ACTIVE_TAB_BLUE_22, SpPalette::HIGH_EMPHASIS, SpPalette::HIGH_EMPHASIS)
                } else {
                    (Color32::TRANSPARENT, SpPalette::GREYNEUTRAL_11, SpPalette::GREYNEUTRAL_12)
                };
                if fill != Color32::TRANSPARENT {
                    p.rect_filled(r, CornerRadius::ZERO, fill);
                }
                if selected && !hit.focused {
                    let bar = Rect::from_min_size(pos2(r.left(), r.top()), vec2(3.0 * s, r.height()));
                    p.rect_filled(bar, CornerRadius::ZERO, SpPalette::BLUE_8);
                }
                p.text(pos2(r.left() + 22.0 * s, r.center().y), Align2::CENTER_CENTER, sec.icon(), w::font(18.0 * s), icon_col);
                paint::line(p, pos2(r.left() + 42.0 * s, r.center().y), Align2::LEFT_CENTER, sec.label(), w::font_semibold(16.5 * s), text_col, rail_w - 52.0 * s);
            } else {
                let fill = if selected {
                    f.t.accent.gamma_multiply(0.26 + 0.18 * hit.glow)
                } else {
                    w::mix(Color32::TRANSPARENT, Color32::from_white_alpha(20), hit.glow)
                };
                p.rect_filled(r, paint::radius(9.0 * s), fill);
                if selected {
                    let bar = Rect::from_min_size(pos2(r.left() + 3.0 * s, r.top() + 9.0 * s), vec2(3.5 * s, r.height() - 18.0 * s));
                    p.rect_filled(bar, paint::radius(2.0 * s), f.t.accent);
                }
                let col = if selected { f.t.accent } else { f.t.text_dim };
                p.text(pos2(r.left() + 22.0 * s, r.center().y), Align2::CENTER_CENTER, sec.icon(), w::font(18.0 * s), col);
                paint::line(p, pos2(r.left() + 42.0 * s, r.center().y), Align2::LEFT_CENTER, sec.label(), w::font_semibold(16.5 * s), if selected { f.t.text } else { f.t.text_dim }, rail_w - 52.0 * s);
            }
        }
        if hit.focused {
            if steam_skin {
                bp.focus.hide_ring();
            } else {
                bp.focus.ring_around_clipped(r, 9.0 * s, rail_clip);
            }
            rail_focused = Some(r);
            if !bp.focus.by_pointer && bp.profile.edit.section != sec {
                bp.profile.edit.cancel_avatar_picker();
                bp.profile.edit.section = sec;
                bp.profile.edit.active_field = None;
                bp.profile.edit.filter.clear();
                bp.profile.edit.body_scroll = Scroller::default();
            }
        }
        if hit.activated {
            if bp.profile.edit.section != sec {
                bp.profile.edit.cancel_avatar_picker();
                bp.profile.edit.section = sec;
                bp.profile.edit.active_field = None;
                bp.profile.edit.filter.clear();
                bp.profile.edit.body_scroll = Scroller::default();
            }
        }
        ry += nav_step;
    }

    // Points Shop: native read-only catalog or explicit legacy external shortcut
    ry += 8.0 * s;
    let ps_r = Rect::from_min_size(pos2(left, ry), vec2(rail_w, nav_h));
    let ps_hit = bp.focus.item(&rail_ui, Id::unique("bp-pedit-points"), ps_r, rail_clip, Place::Bar);
    if ps_r.intersects(rail_clip) {
        let p = rail_ui.painter();
        if steam_skin {
            let (fill, ic, tc, ext) = if ps_hit.focused {
                (SpPalette::FOCUS_BG, SpPalette::FOCUS_INK, SpPalette::FOCUS_INK, SpPalette::FOCUS_INK)
            } else {
                (Color32::TRANSPARENT, SpPalette::BLUE_8, SpPalette::GREYNEUTRAL_12, SpPalette::GREYNEUTRAL_11)
            };
            if fill != Color32::TRANSPARENT {
                p.rect_filled(ps_r, CornerRadius::ZERO, fill);
            }
            p.text(pos2(ps_r.left() + 22.0 * s, ps_r.center().y), Align2::CENTER_CENTER, icons::STOREFRONT, w::font(18.0 * s), ic);
            paint::line(p, pos2(ps_r.left() + 42.0 * s, ps_r.center().y), Align2::LEFT_CENTER, t!("Points Shop"), w::font_semibold(16.5 * s), tc, rail_w - 72.0 * s);
            p.text(pos2(ps_r.right() - 14.0 * s, ps_r.center().y), Align2::RIGHT_CENTER, icons::CARET_RIGHT, w::font(14.0 * s), ext);
        } else {
            p.rect_filled(ps_r, paint::radius(9.0 * s), w::mix(Color32::TRANSPARENT, Color32::from_white_alpha(20), ps_hit.glow));
            p.text(pos2(ps_r.left() + 22.0 * s, ps_r.center().y), Align2::CENTER_CENTER, icons::STOREFRONT, w::font(18.0 * s), f.t.accent);
            paint::line(p, pos2(ps_r.left() + 42.0 * s, ps_r.center().y), Align2::LEFT_CENTER, t!("Points Shop"), w::font_semibold(16.5 * s), f.t.text_dim, rail_w - 72.0 * s);
            p.text(pos2(ps_r.right() - 14.0 * s, ps_r.center().y), Align2::RIGHT_CENTER, icons::EXTERNAL, w::font(14.0 * s), f.t.text_faint);
        }
    }
    if ps_hit.focused {
        if steam_skin {
            bp.focus.hide_ring();
        } else {
            bp.focus.ring_around_clipped(ps_r, 9.0 * s, rail_clip);
        }
        rail_focused = Some(ps_r);
    }
    if ps_hit.activated {
        if steam_skin {
            let pointer=ps_hit.response.as_ref().is_some_and(|r|r.clicked_by(egui::PointerButton::Primary));
            if ps_r.is_positive() && rail_clip.contains_rect(ps_r) && (pointer||!bp.focus.moved)
                && bp.focus.last_dir.is_none() && super::handoff::focused(ui.ctx())
                && !f.app.exiting && !f.app.demo && !bp.in_game()
                && f.app.state.phase==client::state::Phase::LoggedIn
                && f.app.state.steam_id!=0 && f.app.state.launch_epoch!=0
            {
                // open_page is the real Store Family PIN gate; it retains
                // this exact profile rail focus on the native stack.
                bp.open(Page::Embedded("store".into(),Some("points".into())),f.now);
                if matches!(bp.page(),Page::Embedded(ref name,ref arg) if name=="store"&&arg.as_deref()==Some("points")) {
                    // The entry frame has no prior points input. Publish
                    // only its cleared scope, not the profile's A edge.
                    crate::builtin::store::Store::route_native_points_input(ui.ctx(),f.app.state.steam_id,
                        f.app.state.launch_epoch,bp.page_focus_epoch,true,false,&mut Vec::new());
                }
            }
        } else {
            open_profile_link(ui.ctx(), f.actions, "https://store.steampowered.com/points/shop");
        }
    }
    ry += nav_step;

    let rail_h = ry - (rail_view.top() - bp.profile.edit.rail_scroll.pos) + 12.0 * s;
    if ui.rect_contains_pointer(rail_view) {
        let wheel = ui.input(|i| i.smooth_scroll_delta.y);
        if wheel != 0.0 {
            bp.profile.edit.rail_scroll.target -= wheel;
        }
    }
    if bp.focus.moved && let Some(r) = rail_focused {
        let rtop = r.top() - (rail_view.top() - bp.profile.edit.rail_scroll.pos);
        bp.profile.edit.rail_scroll.reveal(rtop, rtop + r.height(), rail_view.height(), 20.0 * s);
    }
    bp.profile.edit.rail_scroll.clamp(rail_h, rail_view.height());
    bp.profile.edit.rail_scroll.step(ui);

    // ---- Right content pane ----
    let body_clip = body_view.intersect(ui.clip_rect());
    let mut body_ui = ui.new_child(egui::UiBuilder::new().max_rect(body_view));
    body_ui.set_clip_rect(body_clip);
    let body_top = body_view.top() - bp.profile.edit.body_scroll.pos;
    let mut y = body_top + 6.0 * s;

    if let (None, Some(Err(e))) = (&bp.profile.edit.draft, bp.profile.edit.cached(&f.app.state)) {
        let pt = skin_t.as_ref().unwrap_or(&f.t);
        paint::line(body_ui.painter(), pos2(body_left, y), Align2::LEFT_TOP, t!("Couldn't load your profile settings"), w::font_bold(24.0 * s), pt.text, body_w);
        y += 38.0 * s;
        paint::wrapped(body_ui.painter(), pos2(body_left, y), &i18n::tr_dyn(e), w::font(18.0 * s), pt.text_dim, body_w, 3);
        y += 66.0 * s;
        let (_, retry) = profile_button(bp, &body_ui, f, Id::unique("bp-pedit-retry"), pos2(body_left, y), 180.0 * s, Some(icons::REFRESH), t!("Retry"), if online { Kind::Primary } else { Kind::Secondary });
        if retry.activated && online {
            bp.profile.edit.asked = false;
        }
        return f.view.height();
    }

    if bp.profile.edit.draft.is_none() && !online {
        let pt = skin_t.as_ref().unwrap_or(&f.t);
        paint::line(body_ui.painter(), pos2(body_left, y), Align2::LEFT_TOP, offline_status_label(&f.app.state), w::font_bold(24.0 * s), pt.text, body_w);
        y += 38.0 * s;
        paint::wrapped(body_ui.painter(), pos2(body_left, y), t!("This page needs a connection to Steam."), w::font(18.0 * s), pt.text_dim, body_w, 3);
        y += 66.0 * s;
        let (_, back_hit) = profile_button(bp, &body_ui, f, Id::unique("bp-pedit-back"), pos2(body_left, y), 180.0 * s, Some(icons::CARET_LEFT), t!("Back"), Kind::Primary);
        if back_hit.activated {
            bp.back(f.now);
        }
        return f.view.height();
    }

    if bp.profile.edit.draft.is_none() {
        let pt = skin_t.as_ref().unwrap_or(&f.t);
        let skel_rad = paint::radius(surface_radius(10.0, steam_skin, s));
        for _ in 0..5 {
            paint::skeleton(&body_ui, pt, Rect::from_min_size(pos2(body_left, y), vec2(body_w, 60.0 * s)), skel_rad);
            y += 72.0 * s;
        }
        return f.view.height();
    }

    let sec = bp.profile.edit.section;
    if sec != EditSection::Avatar {
        bp.profile.edit.cancel_avatar_picker();
    }
    y = match sec {
        EditSection::General => edit_general(bp, &mut body_ui, f, body_left, y, body_w, body_clip),
        EditSection::Avatar => edit_avatar(bp, &mut body_ui, f, body_left, y, body_w, body_clip, me),
        EditSection::Background => edit_background(bp, &mut body_ui, f, body_left, y, body_w, body_clip),
        EditSection::MiniProfile => edit_mini(bp, &mut body_ui, f, body_left, y, body_w, body_clip),
        EditSection::Theme => edit_theme(bp, &mut body_ui, f, body_left, y, body_w, body_clip),
        EditSection::Badge => edit_badge(bp, &mut body_ui, f, body_left, y, body_w, body_clip, me),
        EditSection::Privacy => edit_privacy(bp, &mut body_ui, f, body_left, y, body_w, body_clip),
    };

    let body_h = y - body_top + 32.0 * s;
    if ui.rect_contains_pointer(body_view) {
        let wheel = ui.input(|i| i.smooth_scroll_delta.y);
        if wheel != 0.0 {
            bp.profile.edit.body_scroll.target -= wheel;
        }
    }
    if f.stick_scroll != 0.0 {
        bp.profile.edit.body_scroll.target += f.stick_scroll;
    }
    if bp.focus.moved
        && let Some((r, Place::Page)) = bp.focus.focused()
    {
        let rtop = r.top() - body_top;
        bp.profile.edit.body_scroll.reveal(rtop, rtop + r.height(), body_view.height(), 36.0 * s);
    }
    if !ui.is_enabled() && let Some(field) = bp.osk.take_field_reveal() {
        let top = field.top() - body_top;
        bp.profile.edit.body_scroll.reveal(top, top + field.height(), body_view.height(), 16.0 * s);
    }
    bp.profile.edit.body_scroll.clamp(body_h, body_view.height());
    bp.profile.edit.body_scroll.step(ui);
    if let Some((r, Place::Page)) = bp.focus.focused() {
        if steam_skin {
            bp.focus.hide_ring();
        } else {
            bp.focus.ring_around_clipped(r, 12.0 * s, body_clip);
        }
    }
    f.view.height()
}

fn edit_section_header(ui: &Ui, f: &Frame, left: f32, y: &mut f32, width: f32, title: &str, body: &str) {
    let s = f.s;
    let steam_skin = is_steam_skin(ui.ctx());
    let (title_col, body_col) = if steam_skin {
        (STEAM_TEXT_PRIMARY, super::steam_skin::SpPalette::GREYNEUTRAL_12)
    } else {
        (f.t.text, f.t.text_dim)
    };
    paint::line(ui.painter(), pos2(left, *y), Align2::LEFT_TOP, title, w::font_bold(26.0 * s), title_col, width);
    *y += 38.0 * s;
    if !body.is_empty() {
        let r = paint::wrapped(ui.painter(), pos2(left, *y), body, w::font(17.0 * s), body_col, width, 3);
        *y = r.bottom() + 18.0 * s;
    } else {
        *y += 8.0 * s;
    }
}

fn edit_text_row(
    bp: &mut BigPicture,
    ui: &mut Ui,
    f: &mut Frame,
    left: f32,
    y: &mut f32,
    width: f32,
    clip: Rect,
    field: EditField,
    label: &str,
    hint: &str,
    value: &mut String,
) {
    let s = f.s;
    let steam_skin = is_steam_skin(ui.ctx());
    let row_r = if steam_skin { 2.0 * s } else { 10.0 * s };
    let active = bp.profile.edit.active_field == Some(field);
    let r = Rect::from_min_size(pos2(left, *y), vec2(width, 56.0 * s));
    if active {
        bp.osk.field_rect = Some(r);
    }
    let hit = bp.focus.item(ui, Id::unique(("bp-pedit-field", field as usize)), r, clip, Place::Page);
    if r.intersects(clip) {
        let p = ui.painter();
        let steam_foc = steam_skin && (hit.focused || active);
        let fill = if steam_foc {
            super::steam_skin::SpPalette::FOCUS_BG
        } else {
            surface_row_fill(&f.t, steam_skin, 0.84, hit.glow)
        };
        p.rect_filled(r, paint::radius(row_r), fill);
        if active && !steam_skin {
            p.rect_stroke(r, paint::radius(row_r), Stroke::new(2.0 * s, f.t.accent), egui::StrokeKind::Inside);
        } else if steam_skin && !steam_foc {
            p.rect_stroke(r, paint::radius(row_r), surface_border(true, 0), egui::StrokeKind::Inside);
        }
        let skin_t = if steam_foc {
            let mut t = super::steam_skin_modals::steam_surface_theme(&f.t);
            t.text = super::steam_skin::SpPalette::FOCUS_INK;
            t.text_dim = super::steam_skin::SpPalette::GREYNEUTRAL_6;
            t.text_faint = super::steam_skin::SpPalette::GREYNEUTRAL_10;
            t.accent = super::steam_skin::SpPalette::BLUE_8;
            Some(t)
        } else if steam_skin {
            Some(super::steam_skin_modals::steam_surface_theme(&f.t))
        } else {
            None
        };
        let pt = skin_t.as_ref().unwrap_or(&f.t);
        paint::line(p, pos2(r.left() + 16.0 * s, r.top() + 8.0 * s), Align2::LEFT_TOP, label, w::font_semibold(13.5 * s), pt.text_dim, width - 32.0 * s);
        let inner = Rect::from_min_max(pos2(r.left() + 16.0 * s, r.top() + 26.0 * s), pos2(r.right() - 16.0 * s, r.bottom() - 4.0 * s));
        osk::paint_single_line_field(
            p,
            inner,
            value,
            hint,
            w::font_medium(17.5 * s),
            pt,
            osk_caret_time(f),
            active,
            if active { bp.osk.caret } else { value.chars().count() },
            active && bp.osk.selected_all,
        );
    }
    if hit.focused {
        if steam_skin {
            bp.focus.hide_ring();
        } else {
            bp.focus.ring_around_clipped(r, row_r, clip);
        }
    }
    if hit.activated || (hit.focused && f.x && !active) {
        bp.profile.edit.active_field = if active { None } else { Some(field) };
        if !active {
            bp.osk.reset_focus();
        }
    }
    *y += 64.0 * s;
}

fn edit_choice_row(
    bp: &mut BigPicture,
    ui: &Ui,
    f: &Frame,
    left: f32,
    y: &mut f32,
    width: f32,
    clip: Rect,
    id: Id,
    label: &str,
    sub: &str,
    value: &str,
) -> i32 {
    paint_edit_choice_row(bp, ui, f, left, y, width, clip, id, label, sub, value, true, false)
}

fn paint_edit_choice_row(
    bp: &mut BigPicture,
    ui: &Ui,
    f: &Frame,
    left: f32,
    y: &mut f32,
    width: f32,
    clip: Rect,
    id: Id,
    label: &str,
    sub: &str,
    value: &str,
    enabled: bool,
    privacy: bool,
) -> i32 {
    let s = f.s;
    let steam_skin = is_steam_skin(ui.ctx());
    let row_r = if steam_skin { 2.0 * s } else { 10.0 * s };
    let h = if sub.is_empty() { 50.0 } else { 68.0 } * s;
    let r = Rect::from_min_size(pos2(left, *y), vec2(width, h));
    // An unavailable privacy choice retains its readback but is not registered
    // for mouse, keyboard, or gamepad focus and cannot consume their gestures.
    let hit = enabled.then(|| bp.focus.item(ui, id, r, clip, Place::Page));
    let focused = hit.as_ref().is_some_and(|hit| hit.focused);
    let activated = hit.as_ref().is_some_and(|hit| hit.activated);
    let glow = hit.as_ref().map_or(0.0, |hit| hit.glow);
    if r.intersects(clip) {
        let p = ui.painter();
        let steam_foc = steam_skin && focused;
        let fill = if steam_foc {
            super::steam_skin::SpPalette::FOCUS_BG
        } else {
            surface_row_fill(&f.t, steam_skin, 0.84, glow)
        };
        p.rect_filled(r, paint::radius(row_r), fill);
        if steam_skin && !steam_foc {
            p.rect_stroke(r, paint::radius(row_r), surface_border(true, 0), egui::StrokeKind::Inside);
        }
        let val = if enabled {
            format!("{}  {value}  {}", icons::CARET_LEFT, icons::CARET_RIGHT)
        } else {
            value.to_owned()
        };
        let vw = paint::text_width(p, &val, w::font_semibold(16.5 * s)).min(width * 0.44);
        let lw = (width - vw - 44.0 * s).max(120.0 * s);
        let title_col = if !enabled {
            if steam_skin { SpPalette::GREYNEUTRAL_12 } else { f.t.text_dim }
        } else if steam_foc {
            super::steam_skin::SpPalette::FOCUS_INK
        } else if steam_skin {
            STEAM_TEXT_PRIMARY
        } else {
            f.t.text
        };
        let val_col = if !enabled {
            if steam_skin { SpPalette::GREYNEUTRAL_12 } else { f.t.text_dim }
        } else if steam_foc {
            super::steam_skin::SpPalette::FOCUS_INK
        } else if steam_skin {
            STEAM_ACCENT_BLUE
        } else {
            f.t.accent
        };
        let sub_col = if steam_foc {
            super::steam_skin::SpPalette::GREYNEUTRAL_6
        } else if steam_skin {
            super::steam_skin::SpPalette::GREYNEUTRAL_12
        } else {
            f.t.text_dim
        };
        if sub.is_empty() {
            paint::line(p, pos2(r.left() + 16.0 * s, r.center().y), Align2::LEFT_CENTER, label, w::font_semibold(17.5 * s), title_col, lw);
        } else {
            paint::line(p, pos2(r.left() + 16.0 * s, r.top() + 12.0 * s), Align2::LEFT_TOP, label, w::font_semibold(17.5 * s), title_col, lw);
            paint::line(p, pos2(r.left() + 16.0 * s, r.bottom() - 11.0 * s), Align2::LEFT_BOTTOM, sub, w::font(14.0 * s), sub_col, lw);
        }
        paint::line(p, pos2(r.right() - 16.0 * s, r.center().y), Align2::RIGHT_CENTER, &val, w::font_semibold(16.5 * s), val_col, vw);
    }
    if focused {
        if steam_skin {
            bp.focus.hide_ring();
        } else {
            bp.focus.ring_around_clipped(r, row_r, clip);
        }
    }
    *y += h + 8.0 * s;
    let visible = !privacy || r.intersect(clip).intersect(ui.clip_rect()).is_positive();
    if !visible {
        // Keep the logical row so focus can reveal it on a short screen,
        // but never commit a privacy gesture to a completely clipped row.
        if focused && (activated || bp.focus.last_dir.is_some()) { bp.focus.moved = true; }
    }
    edit_choice_delta(enabled, visible, focused, activated, bp.focus.last_dir)
}

fn edit_choice_delta(enabled: bool, visible: bool, focused: bool, activated: bool, dir: Option<Dir>) -> i32 {
    if !enabled || !visible { return 0; }
    if focused && dir == Some(Dir::Left) {
        -1
    } else if focused && dir == Some(Dir::Right) {
        1
    } else if activated {
        2
    } else {
        0
    }
}

fn edit_save_bar(bp: &mut BigPicture, ui: &mut Ui, f: &Frame, left: f32, y: &mut f32, changed: bool, saving: bool, valid: bool, salt: &str) -> (bool, bool) {
    let s = f.s;
    *y += 8.0 * s;
    let mut save = false;
    let mut cancel = false;
    let save_label = if saving { t!("Saving…") } else { t!("Save") };
    let (sr, shit) = profile_button(
        bp,
        ui,
        f,
        Id::unique(("bp-pedit-save", salt)),
        pos2(left, *y),
        170.0 * s,
        Some(icons::CHECK),
        save_label,
        if changed && valid && !saving { Kind::Primary } else { Kind::Secondary },
    );
    if shit.activated && changed && valid && !saving {
        save = true;
    }
    let (cr, chit) = profile_button(bp, ui, f, Id::unique(("bp-pedit-cancel", salt)), pos2(sr.right() + 14.0 * s, *y), 150.0 * s, Some(icons::X), t!("Cancel"), Kind::Secondary);
    if chit.activated && changed && !saving {
        cancel = true;
    }
    *y = sr.bottom().max(cr.bottom()) + 18.0 * s;
    (save && !cancel, cancel)
}

fn cycle_location(list: &[(String, String)], current: &mut String, delta: i32) -> bool {
    let mut codes: Vec<&str> = vec![""];
    codes.extend(list.iter().map(|(c, _)| c.as_str()));
    let idx = codes.iter().position(|c| *c == current.as_str()).unwrap_or(0);
    let next = super::settings::step_index(codes.len(), idx, delta, true);
    if next != idx {
        *current = codes[next].to_string();
        true
    } else {
        false
    }
}

fn edit_general(bp: &mut BigPicture, ui: &mut Ui, f: &mut Frame, left: f32, mut y: f32, width: f32, clip: Rect) -> f32 {
    let scope = privacy_scope(&f.app.state);
    bp.profile.edit.general.bind(scope);
    let saving = bp.profile.edit.saving() || bp.profile.edit.general.active() || GeneralFlight::shared_busy(&f.app.state);
    if bp.profile.edit.general.retryable(scope) {
        paint::line(ui.painter(), pos2(left, y), Align2::LEFT_TOP,
            bp.profile.edit.general.retry_label(), w::font(16.0 * f.s), f.t.text_dim, width);
        y += 32.0 * f.s;
        let (row, hit) = profile_button(bp, ui, f, Id::unique(("bp-general-read-retry", scope, bp.page_focus_epoch)),
            pos2(left,y), 0.0, Some(icons::REFRESH), t!("Retry"), Kind::Secondary);
        if hit.activated && bp.page() == Page::ProfileEdit && ui.is_enabled() && ui.is_visible() && ui.clip_rect().contains_rect(row)
            && let Some(cmd) = bp.profile.edit.general.read(scope) { f.app.client.send(cmd); }
        y = row.bottom() + 12.0 * f.s;
    }
    edit_section_header(
        ui,
        f,
        left,
        &mut y,
        width,
        t!("About"),
        t!("Set your profile name and details. Providing additional information like your real name can help friends find you on the Steam Community."),
    );

    let mut d = match bp.profile.edit.draft.clone() {
        Some(d) => d,
        None => return y,
    };

    edit_text_row(bp, ui, f, left, &mut y, width, clip, EditField::PersonaName, &format!("{} *", t!("Profile name")), "", &mut d.persona_name);
    edit_text_row(bp, ui, f, left, &mut y, width, clip, EditField::RealName, t!("Real name"), t!("Optional"), &mut d.real_name);
    edit_text_row(bp, ui, f, left, &mut y, width, clip, EditField::CustomUrl, t!("Custom URL"), "steamcommunity.com/id/…", &mut d.custom_url);
    edit_text_row(bp, ui, f, left, &mut y, width, clip, EditField::Summary, t!("Summary"), t!("A few words about you, shown under your name."), &mut d.summary);

    // Location pickers
    let mut want = vec![(None, None)];
    if !d.country.is_empty() {
        want.push((Some(d.country.clone()), None));
    }
    if !d.country.is_empty() && !d.state.is_empty() {
        want.push((Some(d.country.clone()), Some(d.state.clone())));
    }
    if can_fetch(&f.app.state) {
        for key in want {
            if bp.profile.edit.asked_locations.insert(key.clone()) {
                f.app.client.send(Command::LoadLocations { country: key.0, state: key.1 });
            }
        }
    }
    let countries = f.app.state.locations.get(&(None, None)).cloned();
    let states = (!d.country.is_empty()).then(|| f.app.state.locations.get(&(Some(d.country.clone()), None)).cloned()).flatten();
    let cities = (!d.country.is_empty() && !d.state.is_empty())
        .then(|| f.app.state.locations.get(&(Some(d.country.clone()), Some(d.state.clone()))).cloned())
        .flatten();

    let name_of = |list: &Option<Vec<(String, String)>>, code: &str| -> String {
        if code.is_empty() {
            return t!("None").to_string();
        }
        list.as_ref()
            .and_then(|v| v.iter().find(|(c, _)| c == code).map(|(_, n)| n.clone()))
            .unwrap_or_else(|| code.to_string())
    };
    let delta = edit_choice_row(bp, ui, f, left, &mut y, width, clip, Id::unique("bp-pedit-country"), t!("Country"), "", &name_of(&countries, &d.country));
    if delta != 0 && let Some(list) = &countries && cycle_location(list, &mut d.country, delta) {
        d.state.clear();
        d.city.clear();
    }
    if let Some(list) = states.filter(|v| !v.is_empty()) {
        let delta = edit_choice_row(bp, ui, f, left, &mut y, width, clip, Id::unique("bp-pedit-state"), t!("State or region"), "", &name_of(&Some(list.clone()), &d.state));
        if delta != 0 && cycle_location(&list, &mut d.state, delta) {
            d.city.clear();
        }
    }
    if let Some(list) = cities.filter(|v| !v.is_empty()) {
        let delta = edit_choice_row(bp, ui, f, left, &mut y, width, clip, Id::unique("bp-pedit-city"), t!("City"), "", &name_of(&Some(list.clone()), &d.city));
        if delta != 0 {
            cycle_location(&list, &mut d.city, delta);
        }
    }

    let delta = edit_choice_row(
        bp,
        ui,
        f,
        left,
        &mut y,
        width,
        clip,
        Id::unique("bp-pedit-awards"),
        t!("Hide the awards you've been given on your profile"),
        "",
        if d.hide_awards { t!("On") } else { t!("Off") },
    );
    if delta != 0 {
        d.hide_awards = !d.hide_awards;
    }

    let orig = bp.profile.edit.base.clone();
    let changed = orig.as_ref().is_some_and(|orig| {
        (&orig.persona_name, &orig.real_name, &orig.custom_url, &orig.country, &orig.state, &orig.city, &orig.summary, orig.hide_awards)
            != (&d.persona_name, &d.real_name, &d.custom_url, &d.country, &d.state, &d.city, &d.summary, d.hide_awards)
    });
    let valid = !d.persona_name.trim().is_empty() && GeneralFlight::admitted_base(&f.app.state, orig.as_ref());
    let (save, cancel) = edit_save_bar(bp, ui, f, left, &mut y, changed, saving, valid, "general");
    if cancel {
        if let Some(base) = orig { cancel_general(&mut d, &base); }
        bp.profile.edit.active_field = None;
        bp.osk.reset_focus();
    } else if save {
        if f.app.demo {
            bp.profile.send_saves(f, vec![Command::SaveProfileInfo(Box::new(d.clone()))], vec![]);
        } else if let Some(cmd) = bp.profile.edit.general.begin(&f.app.state, &d) {
            f.app.client.send(cmd);
        }
    }
    bp.profile.edit.draft = Some(d);
    y
}

fn edit_avatar(bp: &mut BigPicture, ui: &mut Ui, f: &mut Frame, left: f32, mut y: f32, width: f32, clip: Rect, me_id: SteamId) -> f32 {
    let s = f.s;
    let steam_skin = is_steam_skin(ui.ctx());
    let skin_t = steam_skin.then(|| super::steam_skin_modals::steam_surface_theme(&f.t));
    let frame_nr = ui.ctx().cumulative_frame_nr();
    let picker_scope = AvatarPickerScope::current(&f.app.state, bp.page_focus_epoch, bp.profile.edit.avatar_picker_epoch);
    if let Some(path) = bp.profile.edit.avatar_picker.poll(picker_scope, frame_nr) {
        bp.profile.send_saves(f, vec![Command::UploadAvatar { path }], vec![]);
    }
    let saving = bp.profile.edit.saving();
    let picking = bp.profile.edit.avatar_picker.pending();
    let me = f.app.state.persona(me_id);
    let still = art::avatar_full(me.avatar_hash.as_deref());
    // Move draft out and restore at the end to avoid deep-copying large item catalogs per frame.
    let mut d = match bp.profile.edit.draft.take() {
        Some(d) => d,
        None => return y,
    };

    edit_section_header(ui, f, left, &mut y, width, t!("Avatar"), t!("Choose a picture for your profile. It's shown at 184×184."));

    let animated = d.animated_avatars.iter().find(|i| i.id == d.equipped[3]).map(|i| i.image.as_str());
    let frame = d.frames.iter().find(|i| i.id == d.equipped[2]).map(|i| i.image.as_str());
    let shown = animated.unwrap_or(still.as_str());

    // Preview + Upload
    let preview_r = Rect::from_min_size(pos2(left, y), vec2(128.0 * s, 128.0 * s));
    if preview_r.intersects(clip) {
        let pt = skin_t.as_ref().unwrap_or(&f.t);
        paint_avatar_with_frame(ui, pt, preview_r, shown, frame, s, steam_skin);
    }
    let upload_kind = if saving || picking { Kind::Secondary } else { Kind::Primary };
    let (up_r, up_hit) = profile_button(bp, ui, f, Id::unique("bp-pedit-upload"), pos2(preview_r.right() + 24.0 * s, y + 6.0 * s), 0.0, Some(icons::IMAGE), t!("Upload your avatar"), upload_kind);
    if up_hit.activated && !saving && !picking {
        if let Some(scope) = picker_scope {
            bp.profile.edit.avatar_picker.open_native(scope, frame_nr, t!("Images").to_string(), ui.ctx().clone());
        } else {
            f.actions.push(Action::Toast(t!("Reconnect before saving your profile.").into()));
        }
    }
    let note_r = paint::wrapped(
        ui.painter(),
        pos2(preview_r.right() + 24.0 * s, up_r.bottom() + 10.0 * s),
        t!("JPEG or PNG. Steam crops it to a square. An upload is saved right away."),
        w::font(15.0 * s),
        skin_t.as_ref().unwrap_or(&f.t).text_faint,
        width - 160.0 * s,
        2,
    );
    y = preview_r.bottom().max(note_r.bottom()) + 24.0 * s;

    let item_rad = paint::radius(surface_radius(8.0, steam_skin, s));
    // Animated avatars
    let mut see_anim = bp.profile.edit.see_all[0];
    y = edit_item_section(bp, ui, f, left, y, width, clip, "anim-av", t!("Animated avatar"), &d.animated_avatars, &mut d.equipped[3], vec2(104.0 * s, 104.0 * s), &mut see_anim, |ui, r, it| {
        let pt = skin_t.as_ref().unwrap_or(&f.t);
        match it {
            Some(item) => {
                if !w::paint_contain(ui, r.shrink(6.0 * s), &item.image, Align2::CENTER_CENTER) {
                    paint::skeleton(ui, pt, r.shrink(6.0 * s), item_rad);
                }
            }
            None => {
                if !w::paint_cover(ui, r.shrink(6.0 * s), &still, item_rad) {
                    ui.painter().rect_filled(r.shrink(6.0 * s), item_rad, pt.raised);
                }
            }
        }
    });
    bp.profile.edit.see_all[0] = see_anim;

    // Avatar frames
    let shown_for_frames = d.animated_avatars.iter().find(|i| i.id == d.equipped[3]).map(|i| i.image.as_str()).unwrap_or(still.as_str());
    let mut see_frames = bp.profile.edit.see_all[1];
    y = edit_item_section(bp, ui, f, left, y, width, clip, "av-frame", t!("Avatar frame"), &d.frames, &mut d.equipped[2], vec2(104.0 * s, 104.0 * s), &mut see_frames, |ui, r, it| {
        let pt = skin_t.as_ref().unwrap_or(&f.t);
        paint_avatar_with_frame(ui, pt, r.shrink(6.0 * s), shown_for_frames, it.map(|i| i.image.as_str()), s, steam_skin);
    });
    bp.profile.edit.see_all[1] = see_frames;

    let o = bp.profile.edit.base.as_ref().map(|o| o.equipped).unwrap_or_default();
    let changed = o[2] != d.equipped[2] || o[3] != d.equipped[3];
    let (save, cancel) = edit_save_bar(bp, ui, f, left, &mut y, changed, saving, true, "avatar");
    if cancel {
        d.equipped[2] = o[2];
        d.equipped[3] = o[3];
    }
    if save {
        let now: Vec<Command> = [3usize, 2]
            .into_iter()
            .filter(|k| o[*k] != d.equipped[*k])
            .map(|k| Command::EquipProfileItem { kind: k as u8, id: d.equipped[k] })
            .collect();
        bp.profile.send_saves(f, now, vec![]);
    }
    bp.profile.edit.draft = Some(d);
    y
}

fn edit_background(bp: &mut BigPicture, ui: &mut Ui, f: &mut Frame, left: f32, mut y: f32, width: f32, clip: Rect) -> f32 {
    let s = f.s;
    let steam_skin = is_steam_skin(ui.ctx());
    let skin_t = steam_skin.then(|| super::steam_skin_modals::steam_surface_theme(&f.t));
    let saving = bp.profile.edit.saving();
    let mut d = match bp.profile.edit.draft.clone() {
        Some(d) => d,
        None => return y,
    };

    edit_section_header(ui, f, left, &mut y, width, t!("Profile background"), t!("Backgrounds you own, shown behind your profile."));

    let chosen = d.backgrounds.iter().find(|i| i.id == d.equipped[0]);
    let prev_r = Rect::from_min_size(pos2(left, y), vec2(width, (width * 0.30).clamp(160.0 * s, 250.0 * s)));
    if prev_r.intersects(clip) {
        let pt = skin_t.as_ref().unwrap_or(&f.t);
        paint_profile_preview(ui, pt, prev_r, chosen, d.background_full, themes::get(&d.theme), &f.app.state, &d, s, steam_skin);
    }
    y += prev_r.height() + 14.0 * s;

    if chosen.is_some() {
        let delta = edit_choice_row(
            bp,
            ui,
            f,
            left,
            &mut y,
            width,
            clip,
            Id::unique("bp-pedit-bg-full"),
            t!("Profile background"),
            "",
            if d.background_full { t!("Full screen") } else { t!("Original size") },
        );
        if delta != 0 {
            d.background_full = !d.background_full;
        }
    }

    let mut filter = std::mem::take(&mut bp.profile.edit.filter);
    edit_text_row(bp, ui, f, left, &mut y, width, clip, EditField::Filter, t!("Filter"), "", &mut filter);
    let q = filter.trim().to_lowercase();
    let filtered: Vec<ProfileItemChoice> = d
        .backgrounds
        .iter()
        .filter(|i| q.is_empty() || i.name.to_lowercase().contains(&q) || i.app_name.to_lowercase().contains(&q))
        .cloned()
        .collect();
    bp.profile.edit.filter = filter;

    let item_rad = paint::radius(surface_radius(8.0, steam_skin, s));
    let mut all = true;
    y = edit_item_section(bp, ui, f, left, y, width, clip, "bg", "", &filtered, &mut d.equipped[0], vec2(210.0 * s, 118.0 * s), &mut all, |ui, r, it| {
        let pt = skin_t.as_ref().unwrap_or(&f.t);
        match it {
            Some(item) => {
                let src = if item.large.is_empty() { &item.image } else { &item.large };
                if !w::paint_cover(ui, r, src, item_rad) {
                    paint::skeleton(ui, pt, r, item_rad);
                }
            }
            None => {
                ui.painter().rect_filled(r, item_rad, pt.raised);
            }
        }
    });

    let orig = bp.profile.edit.base.clone();
    let (o, o_full) = orig.as_ref().map(|o| (o.equipped[0], o.background_full)).unwrap_or_default();
    let changed = o != d.equipped[0] || (d.equipped[0] != 0 && o_full != d.background_full);
    let (save, cancel) = edit_save_bar(bp, ui, f, left, &mut y, changed, saving, true, "bg");
    if cancel {
        d.equipped[0] = o;
        d.background_full = o_full;
    }
    if save {
        let (id, full) = (d.equipped[0], d.background_full);
        let flags = (id != 0 && (o != id || o_full != full)).then_some(Command::SetBackgroundFullScreen { id, full });
        if o != id {
            bp.profile.send_saves(f, vec![Command::EquipProfileItem { kind: 0, id }], flags.into_iter().collect());
        } else {
            bp.profile.send_saves(f, flags.into_iter().collect(), vec![]);
        }
    }
    bp.profile.edit.draft = Some(d);
    y
}

fn edit_mini(bp: &mut BigPicture, ui: &mut Ui, f: &mut Frame, left: f32, mut y: f32, width: f32, clip: Rect) -> f32 {
    let s = f.s;
    let steam_skin = is_steam_skin(ui.ctx());
    let skin_t = steam_skin.then(|| super::steam_skin_modals::steam_surface_theme(&f.t));
    let saving = bp.profile.edit.saving();
    let mut d = match bp.profile.edit.draft.clone() {
        Some(d) => d,
        None => return y,
    };

    edit_section_header(ui, f, left, &mut y, width, t!("Mini profile"), t!("The background people see when they hover over your name."));

    let chosen = d.mini_backgrounds.iter().find(|i| i.id == d.equipped[1]);
    let prev_r = Rect::from_min_size(pos2(left, y), vec2(width.min(420.0 * s), 190.0 * s));
    if prev_r.intersects(clip) {
        let pt = skin_t.as_ref().unwrap_or(&f.t);
        paint_profile_preview(ui, pt, prev_r, chosen, true, None, &f.app.state, &d, s, steam_skin);
    }
    y += prev_r.height() + 16.0 * s;

    let mut filter = std::mem::take(&mut bp.profile.edit.filter);
    edit_text_row(bp, ui, f, left, &mut y, width, clip, EditField::Filter, t!("Filter"), "", &mut filter);
    let q = filter.trim().to_lowercase();
    let filtered: Vec<ProfileItemChoice> = d
        .mini_backgrounds
        .iter()
        .filter(|i| q.is_empty() || i.name.to_lowercase().contains(&q) || i.app_name.to_lowercase().contains(&q))
        .cloned()
        .collect();
    bp.profile.edit.filter = filter;

    let item_rad = paint::radius(surface_radius(8.0, steam_skin, s));
    let mut all = true;
    y = edit_item_section(bp, ui, f, left, y, width, clip, "mini", "", &filtered, &mut d.equipped[1], vec2(210.0 * s, 118.0 * s), &mut all, |ui, r, it| {
        let pt = skin_t.as_ref().unwrap_or(&f.t);
        match it {
            Some(item) => {
                let src = if item.large.is_empty() { &item.image } else { &item.large };
                if !w::paint_cover(ui, r, src, item_rad) {
                    paint::skeleton(ui, pt, r, item_rad);
                }
            }
            None => {
                ui.painter().rect_filled(r, item_rad, pt.raised);
            }
        }
    });

    let o = bp.profile.edit.base.clone().map(|o| o.equipped[1]).unwrap_or_default();
    let (save, cancel) = edit_save_bar(bp, ui, f, left, &mut y, o != d.equipped[1], saving, true, "mini");
    if cancel {
        d.equipped[1] = o;
    }
    if save {
        bp.profile.send_saves(f, vec![Command::EquipProfileItem { kind: 1, id: d.equipped[1] }], vec![]);
    }
    bp.profile.edit.draft = Some(d);
    y
}

fn editor_theme_choices(offers: &[(String, String)]) -> Vec<(&str, &str)> {
    let mut seen = HashSet::new();
    let mut choices = vec![("", "")];
    for (id, title) in offers {
        let id = id.as_str();
        if !id.is_empty() && !id.eq_ignore_ascii_case("Default") && seen.insert(id) {
            choices.push((id, title.as_str()));
        }
    }
    choices
}

fn paint_theme_preview(ui: &Ui, t: &Theme, r: Rect, state: &client::State, d: &ProfileEdit, s: f32, steam_skin: bool) {
    if let Some(theme) = themes::get(&d.theme) {
        let bg = d.backgrounds.iter().find(|i| i.id == d.equipped[0]);
        paint_profile_preview(ui, t, r, bg, d.background_full, Some(theme), state, d, s, steam_skin);
    } else {
        let rad = paint::radius(surface_radius(12.0, steam_skin, s));
        ui.painter().rect_filled(r, rad, surface_card_fill(t, steam_skin, 0.82));
        ui.painter().rect_stroke(r, rad, surface_border(steam_skin, 28), egui::StrokeKind::Inside);
        paint::line(ui.painter(), r.center(), Align2::CENTER_CENTER, t!("Preview unavailable"),
            w::font_semibold(18.0 * s), t.text_dim, (r.width() - 24.0 * s).max(0.0));
    }
}

fn edit_theme(bp: &mut BigPicture, ui: &mut Ui, f: &mut Frame, left: f32, mut y: f32, width: f32, clip: Rect) -> f32 {
    let s = f.s;
    let steam_skin = is_steam_skin(ui.ctx());
    let skin_t = steam_skin.then(|| super::steam_skin_modals::steam_surface_theme(&f.t));
    let saving = bp.profile.edit.saving();
    let mut d = match bp.profile.edit.draft.clone() {
        Some(d) => d,
        None => return y,
    };

    edit_section_header(ui, f, left, &mut y, width, t!("Theme"), t!("The colors of your profile page on Steam."));

    // Reserve the preview above the tiles, but paint only after this frame's
    // selection and Cancel have resolved the draft.
    let prev_r = Rect::from_min_size(pos2(left, y), vec2(width, (width * 0.30).clamp(160.0 * s, 250.0 * s)));
    y += prev_r.height() + 18.0 * s;

    if d.themes.is_empty() {
        paint::line(ui.painter(), pos2(left, y), Align2::LEFT_TOP, t!("No themes available."), w::font(18.0 * s), skin_t.as_ref().unwrap_or(&f.t).text_faint, width);
        y += 38.0 * s;
    } else {
        let list = editor_theme_choices(&d.themes);
        let tile_r = surface_radius(12.0, steam_skin, s);
        let accent = if steam_skin { STEAM_ACCENT_BLUE } else { f.t.accent };
        let cols = if width >= 720.0 * s { 4 } else { 3 };
        let gap = 14.0 * s;
        let cell_w = (width - gap * (cols - 1) as f32) / cols as f32;
        let cell_h = 114.0 * s;
        for row in list.chunks(cols) {
            for (c, &(tid, title)) in row.iter().enumerate() {
                let r = Rect::from_min_size(pos2(left + c as f32 * (cell_w + gap), y), vec2(cell_w, cell_h));
                let on = tid == d.theme.as_str() || (tid.is_empty() && d.theme.eq_ignore_ascii_case("Default"));
                let hit = bp.focus.item(ui, Id::unique(("bp-pedit-theme", tid)), r, clip, Place::Page);
                if r.intersects(clip) {
                    let pt = skin_t.as_ref().unwrap_or(&f.t);
                    let p = ui.painter();
                    p.rect_filled(r, paint::radius(tile_r), surface_row_fill(&f.t, steam_skin, 0.82, hit.glow));
                    if on {
                        p.rect_stroke(r, paint::radius(tile_r), Stroke::new(2.5 * s, accent), egui::StrokeKind::Inside);
                    } else if steam_skin {
                        p.rect_stroke(r, paint::radius(tile_r), surface_border(true, 0), egui::StrokeKind::Inside);
                    }
                    let center = pos2(r.center().x, r.top() + 42.0 * s);
                    if let Some(st) = themes::get(tid) {
                        p.add(st.swatch_shape(center, 26.0 * s));
                    } else {
                        p.circle_filled(center, 26.0 * s, if steam_skin { STEAM_BG_VIEWPORT } else { f.t.raised });
                    }
                    p.circle_stroke(
                        center,
                        26.0 * s,
                        Stroke::new(
                            if on { 2.5 * s } else { 1.0 },
                            if on { accent } else if steam_skin { STEAM_BORDER } else { Color32::from_white_alpha(40) },
                        ),
                    );
                    paint::line(p, pos2(r.center().x, r.bottom() - 16.0 * s), Align2::CENTER_BOTTOM, &themes::name(tid, title), w::font_semibold(16.0 * s), if on { pt.text } else { pt.text_dim }, cell_w - 16.0 * s);
                }
                if hit.focused {
                    apply_profile_focus_ring(bp, ui, r, tile_r, Some(clip), steam_skin, s);
                }
                if hit.activated {
                    d.theme = tid.to_owned();
                }
            }
            y += cell_h + gap;
        }
    }

    let o = bp.profile.edit.base.clone().map(|o| o.theme).unwrap_or_default();
    let changed = o != d.theme && !(o.is_empty() && d.theme.eq_ignore_ascii_case("Default")) && !(d.theme.is_empty() && o.eq_ignore_ascii_case("Default"));
    let (save, cancel) = edit_save_bar(bp, ui, f, left, &mut y, changed, saving, true, "theme");
    if cancel {
        d.theme = o;
    }
    if save {
        bp.profile.send_saves(f, vec![Command::SetProfileTheme(d.theme.clone())], vec![]);
    }
    if prev_r.intersects(clip) {
        let pt = skin_t.as_ref().unwrap_or(&f.t);
        paint_theme_preview(ui, pt, prev_r, &f.app.state, &d, s, steam_skin);
    }
    bp.profile.edit.draft = Some(d);
    y
}

fn edit_badge(bp: &mut BigPicture, ui: &mut Ui, f: &mut Frame, left: f32, mut y: f32, width: f32, clip: Rect, me: SteamId) -> f32 {
    let s = f.s;
    let steam_skin = is_steam_skin(ui.ctx());
    let skin_t = steam_skin.then(|| super::steam_skin_modals::steam_surface_theme(&f.t));
    let pt = skin_t.as_ref().unwrap_or(&f.t);
    let saving = bp.profile.edit.saving();
    let mut d = match bp.profile.edit.draft.clone() {
        Some(d) => d,
        None => return y,
    };
    let scope = editor_badge_scope(&f.app.state, me);
    let badges = f.app.state.badges.get(&me).cloned();
    if badges.is_none() {
        bp.profile.edit.request_badges(&f.app.state, &f.app.client, me);
    }
    let pending = scope.is_some() && bp.profile.edit.badges_asked == scope;

    edit_section_header(
        ui,
        f,
        left,
        &mut y,
        width,
        t!("Featured badge"),
        t!("The badge shown next to your level on your profile and mini profile. Community badges can be featured here; game badges from Steam's own page."),
    );

    match &badges {
        None if scope.is_none() => {
            let status = if can_fetch(&f.app.state) { t!("Pending") } else { offline_status_label(&f.app.state) };
            paint::line(ui.painter(), pos2(left, y), Align2::LEFT_TOP, status, w::font(18.0 * s), pt.text_dim, width);
            y += 38.0 * s;
        }
        None => {
            let skel_r = paint::radius(surface_radius(12.0, steam_skin, s));
            for _ in 0..2 {
                paint::skeleton(ui, pt, Rect::from_min_size(pos2(left, y), vec2(width, 90.0 * s)), skel_r);
                y += 102.0 * s;
            }
        }
        Some(Err(e)) => {
            let message = if pending { t!("Retry requested. Waiting for Steam.").to_owned() } else { i18n::tr_dyn(e) };
            paint::line(ui.painter(), pos2(left, y), Align2::LEFT_TOP, &message, w::font(18.0 * s), pt.text_dim, width);
            y += 38.0 * s;
            if scope.is_some() && !pending {
                let (row, hit) = profile_button(bp, ui, f, Id::unique(("bp-pedit-badge-retry", scope)),
                    pos2(left, y), 0.0, Some(icons::REFRESH), t!("Retry"), Kind::Secondary);
                y = row.bottom() + 8.0 * s;
                if hit.activated && row.intersect(clip).intersect(ui.clip_rect()).is_positive() {
                    bp.profile.edit.request_badges(&f.app.state, &f.app.client, me);
                }
            }
        }
        Some(Ok(b)) => {
            let list: Vec<(u32, &model::Badge)> = b.items.iter().filter_map(|x| community_badge_id(&x.url).map(|id| (id, x))).collect();
            if list.is_empty() {
                paint::line(ui.painter(), pos2(left, y), Align2::LEFT_TOP, t!("No badges yet."), w::font(18.0 * s), pt.text_faint, width);
                y += 38.0 * s;
            } else {
                let tile_r = surface_radius(12.0, steam_skin, s);
                let accent = if steam_skin { STEAM_ACCENT_BLUE } else { f.t.accent };
                let tile = 140.0 * s;
                let gap = 14.0 * s;
                let cols = (((width + gap) / (tile + gap)).floor() as usize).max(2);
                let mut opts: Vec<(u32, Option<&model::Badge>)> = vec![(0, None)];
                opts.extend(list.iter().map(|(id, b)| (*id, Some(*b))));
                for row in opts.chunks(cols) {
                    for (c, (bid, badge)) in row.iter().enumerate() {
                        let r = Rect::from_min_size(pos2(left + c as f32 * (tile + gap), y), vec2(tile, tile + 32.0 * s));
                        let on = *bid == d.favorite_badge;
                        let hit = bp.focus.item(ui, Id::unique(("bp-pedit-badge", *bid)), r, clip, Place::Page);
                        if r.intersects(clip) {
                            ui.painter().rect_filled(r, paint::radius(tile_r), surface_row_fill(&f.t, steam_skin, 0.82, hit.glow));
                            if on {
                                ui.painter().rect_stroke(r, paint::radius(tile_r), Stroke::new(2.5 * s, accent), egui::StrokeKind::Inside);
                            } else if steam_skin {
                                ui.painter().rect_stroke(r, paint::radius(tile_r), surface_border(true, 0), egui::StrokeKind::Inside);
                            }
                            let ir = Rect::from_min_size(r.min + vec2(18.0 * s, 12.0 * s), vec2(tile - 36.0 * s, tile - 36.0 * s));
                            let ir_rad = paint::radius(surface_radius(8.0, steam_skin, s));
                            if let Some(u) = badge.and_then(|b| b.icon.as_deref()) {
                                if !w::paint_contain(ui, ir, u, Align2::CENTER_CENTER) {
                                    paint::skeleton(ui, pt, ir, ir_rad);
                                }
                            } else {
                                ui.painter().rect_filled(ir, ir_rad, if steam_skin { STEAM_BG_VIEWPORT } else { f.t.raised });
                                if badge.is_some() {
                                    ui.painter().text(ir.center(), Align2::CENTER_CENTER, icons::MEDAL, w::font(30.0 * s), accent);
                                }
                            }
                            let label = badge.map(|b| b.title.as_str()).unwrap_or(t!("None"));
                            paint::line(ui.painter(), pos2(r.center().x, r.bottom() - 12.0 * s), Align2::CENTER_BOTTOM, label, w::font_semibold(15.0 * s), if on { pt.text } else { pt.text_dim }, tile - 16.0 * s);
                        }
                        if hit.focused {
                            apply_profile_focus_ring(bp, ui, r, tile_r, Some(clip), steam_skin, s);
                        }
                        if hit.activated {
                            d.favorite_badge = *bid;
                        }
                    }
                    y += tile + 32.0 * s + gap;
                }
            }
        }
    }

    let o = bp.profile.edit.base.clone().map(|o| o.favorite_badge).unwrap_or_default();
    let (save, cancel) = edit_save_bar(bp, ui, f, left, &mut y, o != d.favorite_badge, saving, true, "badge");
    if cancel {
        d.favorite_badge = o;
    }
    if save {
        bp.profile.send_saves(f, vec![Command::SetFavoriteBadge { badge: d.favorite_badge }], vec![]);
    }
    bp.profile.edit.draft = Some(d);
    y
}

// Project only the last confirmed snapshot. The raw choices remain the
// editing and write/readback baseline, even under a stricter profile cap.
#[derive(Clone, Copy)]
struct ProfilePrivacyPresentation {
    games: u8,
    inventory: u8,
    friends: u8,
}

impl ProfilePrivacyPresentation {
    fn from_confirmed(p: ProfilePrivacy) -> Self {
        Self {
            games: p.games.min(p.profile),
            inventory: p.inventory.min(p.profile),
            friends: p.friends.min(p.profile),
        }
    }
}

fn privacy_focus_return(current: Id, privacy: Option<ProfilePrivacy>, refresh: bool, enabled: bool) -> Option<Id> {
    let id = |key| Id::unique(key);
    let fields = ["bp-priv-profile", "bp-priv-games", "bp-priv-playtime", "bp-priv-friends",
        "bp-priv-inv", "bp-priv-gifts", "bp-priv-comments"];
    let rail = Id::unique(("bp-pedit-sec", EditSection::Privacy as usize));
    if current == id("bp-priv-refresh") && !refresh {
        return Some(if enabled && privacy.is_some() { id("bp-priv-profile") } else { rail });
    }
    if !enabled || privacy.is_none() {
        return fields.into_iter().any(|field| current == id(field))
            .then_some(if refresh { id("bp-priv-refresh") } else { rail });
    }
    if let Some(p) = privacy.map(ProfilePrivacyPresentation::from_confirmed) {
        if current == id("bp-priv-playtime") && p.games <= 1 { return Some(id("bp-priv-games")); }
        if current == id("bp-priv-gifts") && p.inventory <= 1 { return Some(id("bp-priv-inv")); }
    }
    None
}

fn edit_privacy(bp: &mut BigPicture, ui: &mut Ui, f: &mut Frame, left: f32, mut y: f32, width: f32, clip: Rect) -> f32 {
    let mut d = match bp.profile.edit.draft.clone() {
        Some(d) => d,
        None => return y,
    };
    let write = bp.profile.edit.privacy_write;
    let online = can_fetch(&f.app.state);
    let observed = complete_privacy(d.privacy).then_some(d.privacy);
    let refresh = (write == ProfilePrivacyWrite::NeedsRead || observed.is_none())
        && online && !bp.profile.edit.saving();
    let enabled = bp.profile.edit.privacy_choices_enabled(online) && observed.is_some();
    let retarget = bp.focus.current.and_then(|current| privacy_focus_return(current, observed, refresh, enabled));
    if let Some(target) = retarget {
        // Do not transfer the same input edge to the row exposed by a
        // refresh, or to the parent of a privacy child that just disappeared.
        bp.focus.take_press();
        bp.focus.current = Some(target);
        bp.focus.by_pointer = false;
        bp.focus.moved = true;
        bp.preferred = Some(target);
    }
    let note = if !online { t!("Offline") }
        else if bp.profile.edit.saving() { t!("Pending") }
        else if enabled {
            t!("Choose who can see your profile and its parts. Changes are saved right away.")
        } else { t!("Could not confirm the write. Check the saved value before trying again.") };
    edit_section_header(ui, f, left, &mut y, width, t!("Privacy settings"), note);
    if refresh {
        let (row, hit) = profile_button(bp, ui, f, Id::unique("bp-priv-refresh"), pos2(left, y),
            0.0, None, t!("Refresh"), Kind::Secondary);
        y = row.bottom() + 8.0 * f.s;
        if retarget.is_none() && hit.activated && row.intersects(clip) {
            bp.profile.edit.asked = true;
            bp.profile.edit.privacy_write = ProfilePrivacyWrite::AwaitingRead {
                desired: None, since: std::time::Instant::now(),
            };
            f.app.client.send(Command::LoadProfileEdit { language: lang() });
        }
    }
    let Some(before) = observed else { return y };
    let presentation = ProfilePrivacyPresentation::from_confirmed(before);
    let p: &mut ProfilePrivacy = &mut d.privacy;

    let vis_label = |v: u8| match v {
        3 => t!("Public"),
        2 => t!("Friends only"),
        _ => t!("Private"),
    };
    let step_vis = |val: &mut u8, max: u8, delta: i32| {
        let opts: Vec<u8> = [3u8, 2, 1].into_iter().filter(|v| *v <= max).collect();
        if opts.is_empty() { return; }
        let idx = opts.iter().position(|v| *v == *val).unwrap_or(0);
        let next = super::settings::step_index(opts.len(), idx, delta, delta > 1);
        *val = opts[next];
    };

    let d1 = paint_edit_choice_row(bp, ui, f, left, &mut y, width, clip, Id::unique("bp-priv-profile"), t!("My profile"), t!("Your level, badges, friends, groups and summary."), vis_label(p.profile), enabled, true);
    if d1 != 0 {
        step_vis(&mut p.profile, 3, d1);
    }
    let top = p.profile;

    let d2 = paint_edit_choice_row(bp, ui, f, left, &mut y, width, clip, Id::unique("bp-priv-games"), t!("Game details"), t!("The games you own, your playtime and achievements."), vis_label(presentation.games), enabled, true);
    if d2 != 0 {
        step_vis(&mut p.games, top, d2);
    }
    let mut hide_time = p.playtime == 1;
    if presentation.games > 1 {
        let dt = paint_edit_choice_row(bp, ui, f, left, &mut y, width, clip, Id::unique("bp-priv-playtime"), t!("Always keep my total playtime private"), "", if hide_time { t!("On") } else { t!("Off") }, enabled, true);
        if dt != 0 && p.games > 1 {
            hide_time = !hide_time;
            p.playtime = if hide_time { 1 } else { p.games };
        }
    }

    let d3 = paint_edit_choice_row(bp, ui, f, left, &mut y, width, clip, Id::unique("bp-priv-friends"), t!("Friends list"), t!("Who can see your friends."), vis_label(presentation.friends), enabled, true);
    if d3 != 0 {
        step_vis(&mut p.friends, top, d3);
    }

    let d4 = paint_edit_choice_row(bp, ui, f, left, &mut y, width, clip, Id::unique("bp-priv-inv"), t!("Inventory"), t!("Your items, trading cards and gifts."), vis_label(presentation.inventory), enabled, true);
    if d4 != 0 {
        step_vis(&mut p.inventory, top, d4);
    }
    let mut hide_gifts = p.gifts == 1;
    if presentation.inventory > 1 {
        let dg = paint_edit_choice_row(bp, ui, f, left, &mut y, width, clip, Id::unique("bp-priv-gifts"), t!("Always keep Steam Gifts private"), "", if hide_gifts { t!("On") } else { t!("Off") }, enabled, true);
        if dg != 0 && p.inventory > 1 {
            hide_gifts = !hide_gifts;
            p.gifts = if hide_gifts { 1 } else { p.inventory };
        }
    }

    let comment_opts = [(1u8, t!("Public")), (0u8, t!("Friends only")), (2u8, t!("Private"))];
    let c_idx = comment_opts.iter().position(|(v, _)| *v == p.comments).unwrap_or(0);
    let dc = paint_edit_choice_row(bp, ui, f, left, &mut y, width, clip, Id::unique("bp-priv-comments"), t!("Can post comments on my profile"), "", comment_opts[c_idx].1, enabled, true);
    if dc != 0 {
        let next = super::settings::step_index(comment_opts.len(), c_idx, dc, dc > 1);
        p.comments = comment_opts[next].0;
    }

    if !enabled { return y; }
    restrict_children(before, &mut d.privacy);
    if retarget.is_none() && d.privacy != before && complete_privacy(d.privacy)
        && bp.profile.edit.privacy_write == ProfilePrivacyWrite::Ready && !bp.profile.edit.saving() {
        if !online || bp.profile.edit.privacy_binding != privacy_scope(&f.app.state) {
            f.actions.push(Action::Toast(t!("Reconnect before saving your profile.").into()));
        } else if let Some(lease) = Lease::acquire(&f.app.state) {
            bp.profile.edit.privacy_lease = Some(lease);
            bp.profile.edit.privacy_write = ProfilePrivacyWrite::AwaitingSave {
                desired: d.privacy, since: std::time::Instant::now(),
            };
            f.app.client.send(Command::SaveProfilePrivacy(d.privacy));
        } else {
            f.actions.push(Action::Toast(i18n::tr("Another save is in progress. Try again later.").into()));
        }
    }
    // Keep the last verified options and switches until the read returns.
    d.privacy = before;
    bp.profile.edit.draft = Some(d);
    y
}

fn edit_item_row_ranges(
    total_rows: usize,
    grid_top: f32,
    row_step: f32,
    clip: Rect,
    focused_row: Option<usize>,
) -> [std::ops::Range<usize>; 4] {
    if total_rows == 0 {
        return [0..0, 0..0, 0..0, 0..0];
    }
    let visible = if clip.is_positive() && grid_top.is_finite() && row_step > 0.0 {
        let grid_bottom = grid_top + total_rows as f32 * row_step;
        if grid_bottom <= clip.top() || grid_top >= clip.bottom() {
            0..0
        } else {
            let start = (((clip.top() - grid_top) / row_step).floor().max(0.0) as usize)
                .saturating_sub(1)
                .min(total_rows);
            let end = (((clip.bottom() - grid_top) / row_step).ceil().max(0.0) as usize + 1)
                .min(total_rows);
            start..end.max(start)
        }
    } else {
        0..0
    };
    let first = 0..1.min(total_rows);
    let last = total_rows.saturating_sub(1)..total_rows;
    let focused = focused_row
        .filter(|&r| r < total_rows)
        .map_or(0..0, |r| r.saturating_sub(1)..(r + 2).min(total_rows));
    [first, visible, focused, last]
}

#[allow(clippy::too_many_arguments)]
fn edit_item_section(
    bp: &mut BigPicture,
    ui: &mut Ui,
    f: &Frame,
    left: f32,
    mut y: f32,
    width: f32,
    clip: Rect,
    salt: &str,
    title: &str,
    items: &[ProfileItemChoice],
    selected: &mut u64,
    tile: egui::Vec2,
    see_all: &mut bool,
    draw_pic: impl Fn(&Ui, Rect, Option<&ProfileItemChoice>),
) -> f32 {
    let s = f.s;
    let steam_skin = is_steam_skin(ui.ctx());
    let title_col = if steam_skin { STEAM_TEXT_PRIMARY } else { f.t.text };
    let dim_col = if steam_skin { super::steam_skin::SpPalette::GREYNEUTRAL_12 } else { f.t.text_dim };
    let gap = 14.0 * s;
    let cols = (((width + gap) / (tile.x + gap)).floor() as usize).max(2);
    if !title.is_empty() {
        if items.len() + 1 > cols {
            let label = if *see_all { t!("Show less") } else { t!("See all") };
            let bw = profile_button_width(ui, None, label, s, steam_skin);
            let (r, hit) = profile_button(bp, ui, f, Id::unique(("bp-pedit-more", salt)), pos2(left + width - bw, y), bw, None, label, Kind::Secondary);
            paint::line(ui.painter(), pos2(left, r.center().y), Align2::LEFT_CENTER, title, w::font_bold(21.0 * s), title_col, (width - bw - 20.0 * s).max(80.0 * s));
            if hit.activated {
                *see_all = !*see_all;
            }
            y = r.bottom() + 14.0 * s;
        } else {
            paint::line(ui.painter(), pos2(left, y), Align2::LEFT_TOP, title, w::font_bold(21.0 * s), title_col, width);
            y += 38.0 * s;
        }
    }
    let tile_r = if steam_skin { 2.0 * s } else { 10.0 * s };
    let accent = if steam_skin { STEAM_ACCENT_BLUE } else { f.t.accent };
    let total_entries = items.len() + 1;
    let limit = if *see_all { total_entries } else { total_entries.min(cols) };
    let total_rows = limit.div_ceil(cols);
    let card_h = tile.y + 34.0 * s;
    let row_step = card_h + gap;
    let grid_top = y;
    let focused_row = bp.profile.edit.focused_grid_item.and_then(|(saved_id, saved_idx)| {
        (bp.focus.current == Some(saved_id)
            && saved_idx < limit
            && Id::unique(("bp-pedit-item", salt, saved_idx)) == saved_id)
            .then_some(saved_idx / cols)
    });
    let mut ranges = edit_item_row_ranges(total_rows, grid_top, row_step, clip, focused_row);
    ranges.sort_unstable_by_key(|r| r.start);
    let mut next_row = 0usize;
    for range in ranges {
        let start = range.start.max(next_row);
        if start >= range.end {
            continue;
        }
        for row_i in start..range.end {
            let row_y = grid_top + row_i as f32 * row_step;
            let row_start = row_i * cols;
            let row_end = (row_start + cols).min(limit);
            for idx in row_start..row_end {
                let c_i = idx - row_start;
                let entry = idx.checked_sub(1).and_then(|i| items.get(i));
                let r = Rect::from_min_size(pos2(left + c_i as f32 * (tile.x + gap), row_y), vec2(tile.x, card_h));
                let id_val = entry.map_or(0, |i| i.id);
                let on = id_val == *selected;
                let item_id = Id::unique(("bp-pedit-item", salt, idx));
                let hit = bp.focus.item(ui, item_id, r, clip, Place::Page);
                if r.intersects(clip) {
                    ui.painter().rect_filled(r, paint::radius(tile_r), surface_row_fill(&f.t, steam_skin, 0.82, hit.glow));
                    if on {
                        ui.painter().rect_stroke(r, paint::radius(tile_r), Stroke::new(2.5 * s, accent), egui::StrokeKind::Inside);
                    } else if steam_skin {
                        ui.painter().rect_stroke(r, paint::radius(tile_r), surface_border(true, 0), egui::StrokeKind::Inside);
                    }
                    let pic = Rect::from_min_size(r.min + vec2(4.0 * s, 4.0 * s), vec2(tile.x - 8.0 * s, tile.y - 8.0 * s));
                    draw_pic(ui, pic, entry);
                    let label = entry.map(|i| i.name.as_str()).unwrap_or(t!("None"));
                    paint::line(ui.painter(), pos2(r.center().x, r.bottom() - 10.0 * s), Align2::CENTER_BOTTOM, label, w::font_medium(14.5 * s), if on { title_col } else { dim_col }, tile.x - 14.0 * s);
                }
                if hit.focused {
                    bp.profile.edit.focused_grid_item = Some((item_id, idx));
                    apply_profile_focus_ring(bp, ui, r, tile_r, Some(clip), steam_skin, s);
                }
                if hit.activated {
                    *selected = id_val;
                }
            }
        }
        next_row = range.end;
    }
    grid_top + total_rows as f32 * row_step + 10.0 * s
}

fn paint_avatar_with_frame(ui: &Ui, t: &Theme, r: Rect, avatar: &str, frame: Option<&str>, s: f32, steam_skin: bool) {
    let inner = if frame.is_some() { r.shrink(r.width() * 0.085) } else { r };
    let rad = paint::radius(surface_radius(8.0, steam_skin, s));
    if !w::paint_cover(ui, inner, avatar, rad) {
        paint::skeleton(ui, t, inner, rad);
    }
    if let Some(f) = frame {
        w::paint_cover(ui, r, f, CornerRadius::ZERO);
    }
}

#[allow(clippy::too_many_arguments)]
fn paint_profile_preview(
    ui: &Ui,
    t: &Theme,
    r: Rect,
    bg: Option<&ProfileItemChoice>,
    full: bool,
    theme: Option<themes::SteamTheme>,
    state: &client::State,
    d: &ProfileEdit,
    s: f32,
    steam_skin: bool,
) {
    let rad = paint::radius(surface_radius(12.0, steam_skin, s));
    ui.painter().rect_filled(r, rad, if steam_skin { SpPalette::GREYNEUTRAL_3 } else { Color32::from_rgb(20, 24, 32) });
    if let Some(item) = bg {
        let src = if item.large.is_empty() { &item.image } else { &item.large };
        let img = if full { r } else { r.shrink2(vec2(r.width() * 0.14, 0.0)) };
        w::paint_cover(ui, img, src, rad);
    }
    let panel = r.shrink2(vec2(r.width() * 0.16, 12.0 * s));
    if let Some(st) = theme {
        ui.painter().with_clip_rect(panel).add(st.preview_overlay(panel));
    } else {
        ui.painter().rect_filled(panel, paint::radius(surface_radius(8.0, steam_skin, s)), if steam_skin { SpPalette::GREYNEUTRAL_6.gamma_multiply(0.85) } else { t.chrome.gamma_multiply(0.75) });
    }
    let me = state.persona(state.steam_id);
    let av_url = d
        .animated_avatars
        .iter()
        .find(|i| i.id == d.equipped[3])
        .map(|i| i.image.clone())
        .unwrap_or_else(|| art::avatar_full(me.avatar_hash.as_deref()));
    let frame = d.frames.iter().find(|i| i.id == d.equipped[2]).map(|i| i.image.as_str());
    let av = Rect::from_min_size(panel.min + vec2(16.0 * s, 16.0 * s), vec2(68.0 * s, 68.0 * s));
    paint_avatar_with_frame(ui, t, av, &av_url, frame, s, steam_skin);
    let name = if d.persona_name.is_empty() { &state.persona_name } else { &d.persona_name };
    paint::line(ui.painter(), pos2(av.right() + 14.0 * s, av.top() + 12.0 * s), Align2::LEFT_TOP, name, w::font_bold(20.0 * s), SpPalette::HIGH_EMPHASIS, (panel.right() - av.right() - 26.0 * s).max(40.0));
    ui.painter().rect_stroke(r, rad, surface_border(steam_skin, 28), egui::StrokeKind::Inside);
}

#[cfg(test)]
mod tests {
    use super::*;

    // Exercise production Page/Focus/command paths in a child with a private
    // demo bootstrap. Once constructed, replace the client with a sink. The
    // rendering contexts below have no network image loader.
    fn native_profile_receipts(badges_case: bool) {
        const CHILD:&str="AURORA_M30U_PROFILE_FIXTURE";
        if std::env::var_os(CHILD).is_none() {
            let home=tempfile::tempdir().unwrap();
            let t=std::thread::current(); let mut c=std::process::Command::new(std::env::current_exe().unwrap());
            c.args(["--exact",t.name().unwrap(),"--nocapture","--skip","--demo","--skip","--no-local","--skip","--no-auto-login"]);
            for key in ["HOME","USERPROFILE","APPDATA","LOCALAPPDATA","XDG_CONFIG_HOME","XDG_DATA_HOME","XDG_CACHE_HOME","STEAM_ROOT"] {
                c.env(key,home.path());
            }
            let o=c.env(CHILD,"1").env("RUST_MIN_STACK","8388608").output().unwrap();
            assert!(o.status.success() && String::from_utf8_lossy(&o.stdout).contains("M30U-profile-frames-complete"),"{o:?}");
            return;
        }
        let _preview=client::store::begin_demo_preview(std::env::args_os()).unwrap().unwrap();
        store::disable_for_preview().unwrap();
        let mut app=crate::app::SteamApp::new(&eframe::CreationContext::_new_kittest(egui::Context::default()),None);
        assert!(app.demo);
        let (tx,mut rx)=tokio::sync::mpsc::unbounded_channel();
        app.client=client::Client::from_sender(tx); app.demo=false;
        let owner=76_561_198_000_000_011_u64; let peer=owner+1; let epoch=4;
        struct FrameText {
            labels: Vec<String>,
            fully_painted_retry: usize,
        }
        fn frame(ctx:&egui::Context, textures:&mut crate::test_textures::FrameTextures,
            bp:&mut BigPicture, app:&mut crate::app::SteamApp, scale:f32, now:&mut f64, press:bool) -> FrameText {
            *now+=0.3;
            let screen=Rect::from_min_size(pos2(0.,0.),vec2(1600.*scale,1300.*scale));
            let mut out=ctx.run_ui(egui::RawInput{focused:true,time:Some(*now),screen_rect:Some(screen),..Default::default()},|ui|{
                bp.focus.begin(ui,None,press);
                let mut actions=Vec::new();
                let mut f=Frame { app,actions:&mut actions,t:Theme::default(),s:scale,view:screen,pad:24.*scale,now:*now,
                    x:false,y:false,lt:false,rt:false,lb:false,rb:false,start:false,stick_scroll:0. };
                match bp.page() {
                    Page::Profile(id)=>{ profile_page(bp,ui,&mut f,0.,id); }
                    Page::ProfileBadges(id)=>{ badges_page(bp,ui,&mut f,0.,id); }
                    Page::Tab(Tab::Friends)=>{ super::super::screens::draw(bp,ui,&mut f,0.); }
                    other=>panic!("unexpected {other:?}"),
                }
                let first:Vec<_>=bp.preferred.into_iter().collect();
                bp.focus.end(&first,Id::NULL);
            });
            textures.with_frame(&mut out, |_, out| {
                // Steam's Zoo button paints its icon and localised caption as
                // one galley. Demand the exact, fully visible action, not a
                // bare label or a substring from some other status text.
                let caption = format!("{}  {}", icons::REFRESH, t!("Retry"));
                let mut observed = FrameText { labels: Vec::new(), fully_painted_retry: 0 };
                for entry in &out.shapes {
                    if let egui::Shape::Text(text) = &entry.shape {
                        let label = &text.galley.job.text;
                        if label == &caption && !text.galley.elided
                            && entry.clip_rect.contains_rect(text.visual_bounding_rect())
                        {
                            observed.fully_painted_retry += 1;
                        }
                        observed.labels.push(label.clone());
                    }
                }
                observed
            })
        }
        for lang in [i18n::Lang::English,i18n::Lang::SimplifiedChinese] { for scale in [1.,1.5] {
            i18n::set_language(lang);
            let ctx=egui::Context::default();ctx.options_mut(|o|o.max_passes=1.try_into().unwrap());
            let mut textures=crate::test_textures::FrameTextures::default();
            let mut now=1.;
            let mut bp=BigPicture{active:true,..Default::default()};
            super::super::steam_skin_switch::publish_active_skin(&ctx, super::super::steam_skin_switch::ActiveSkin::SteamGameMode);
            bp.sync_skin_with_ctx(&ctx);
            app.state=client::State::default();
            let observe=|bp:&mut BigPicture,app:&mut crate::app::SteamApp,e:Event|{
                app.state.apply(&e); bp.profile.on_event(&e,&app.client,app.state.steam_id,&mut Vec::new());
            };
            for e in [Event::LoggedIn{steam_id:owner,account:"fixture".into()},Event::LaunchEpoch{owner,epoch},Event::Link(client::Link::Online),
                Event::Profile(model::ProfileInfo{steam_id:peer, visibility:Visibility::Public,..Default::default()})] {
                observe(&mut bp,&mut app,e);
            }
            let err=|s:&str|Event::Badges{steam_id:peer,result:Err(s.to_string())};
            observe(&mut bp,&mut app,err("Badge service temporarily unavailable"));
            app.state.recent_players=Some(Ok(vec![model::RecentPlayer{steam_id:peer,name:"Synthetic peer".into(),avatar:String::new(),
                app_id:Some(17),game_name:"Fixture".into(),played_at:String::new()}]));
            let row=Id::unique(("bp-recent-player-row",peer));
            bp.switch_tab(Tab::Friends,now,true); ctx.data_mut(|d|d.insert_temp(Id::unique("bp-friends-steam-tab"),2_usize));
            for _ in 0..2 { frame(&ctx,&mut textures,&mut bp,&mut app,scale,&mut now,false); }
            assert!(bp.focus.exists(row)); bp.focus.current=Some(row);
            frame(&ctx,&mut textures,&mut bp,&mut app,scale,&mut now,true);
            assert_eq!(bp.page(),Page::Profile(peer));
            let labels=frame(&ctx,&mut textures,&mut bp,&mut app,scale,&mut now,false);
            if badges_case {
                let tile=Id::unique(("bp-prof-link",peer,"badges"));
                assert!(bp.focus.exists(tile)); bp.focus.current=Some(tile);
                frame(&ctx,&mut textures,&mut bp,&mut app,scale,&mut now,true);
                assert_eq!(bp.page(),Page::ProfileBadges(peer));
                let shown=frame(&ctx,&mut textures,&mut bp,&mut app,scale,&mut now,false);
                assert_eq!(shown.fully_painted_retry, 1);
                let caption = format!("{}  {}", icons::REFRESH, t!("Retry"));
                while let Ok(command) = rx.try_recv() {
                    assert!(!matches!(command, Command::LoadBadges { .. }), "a cached failure must not auto-retry");
                }
                let key=bp.profile.badge_visit(&app.state,bp.page_focus_epoch,peer).unwrap();
                let retry_id = Id::unique(("bp-prof-retry-badges", key));
                assert!(bp.focus.exists(retry_id));
                bp.focus.current=Some(retry_id);
                frame(&ctx,&mut textures,&mut bp,&mut app,scale,&mut now,true);
                let waiting=frame(&ctx,&mut textures,&mut bp,&mut app,scale,&mut now,true);
                assert!(!waiting.labels.iter().any(|s|s==&caption));
                assert!(matches!(rx.try_recv(),Ok(Command::LoadBadges{steam_id}) if steam_id==peer));
                assert!(rx.try_recv().is_err(),"no duplicate, comments, reviews or other target read");

                // An unrelated peer's late failure cannot re-arm this action.
                observe(&mut bp,&mut app,Event::Badges {
                    steam_id: peer + 1, result: Err("operation timed out".into()),
                });
                let waiting=frame(&ctx,&mut textures,&mut bp,&mut app,scale,&mut now,false);
                assert!(!waiting.labels.iter().any(|s|s==&caption));
                assert!(rx.try_recv().is_err(), "no implicit retry for either peer");

                observe(&mut bp,&mut app,err("private"));
                bp.focus.current=Some(retry_id); // Deliberately replay the retired target, not Back.
                let hidden=frame(&ctx,&mut textures,&mut bp,&mut app,scale,&mut now,true);
                assert!(hidden.labels.iter().any(|s|s==t!("These badges are hidden")));
                assert!(!hidden.labels.iter().any(|s|s==t!("Retry") || s==&caption));
                assert!(!bp.focus.exists(retry_id));
                assert!(rx.try_recv().is_err(), "private result cannot inherit the old Retry action");
                observe(&mut bp,&mut app,Event::Badges{steam_id:peer,result:Ok(model::Badges{level:0,..Default::default()})});
                let success=frame(&ctx,&mut textures,&mut bp,&mut app,scale,&mut now,false);
                assert!(success.labels.iter().any(|s|s==&t!("Level {n}",n=0)));
                assert!(!success.labels.iter().any(|s|s==&caption));
                bp.back(now+0.1);assert_eq!(bp.page(),Page::Profile(peer));assert_eq!(bp.focus.current,Some(tile));
                // Reintroduce an otherwise retryable failure after leaving the old visit.
                observe(&mut bp,&mut app,err("operation timed out"));
                assert!(!bp.profile.retry_badges(&app.state,&app.client,key,bp.page_focus_epoch));
                observe(&mut bp,&mut app,Event::LoggedIn{steam_id:owner+10,account:"fixture-next".into()});
                assert!(!bp.profile.retry_badges(&app.state,&app.client,key,bp.page_focus_epoch));
                assert!(rx.try_recv().is_err(), "back and owner change retire the retry ticket");
            } else {
                assert!(labels.labels.iter().any(|s|s==t!("Unknown")));
                let stamp=|status,game| Event::LibraryFriendPresence{owner,epoch,deltas:vec![client::state::LibraryFriendPresenceDelta{
                    peer,status:Some(Some(status)),game:client::state::LibraryFriendGameDelta::Known(game)}]};
                observe(&mut bp,&mut app,stamp(model::PersonaState::Offline,None));
                assert!(frame(&ctx,&mut textures,&mut bp,&mut app,scale,&mut now,false).labels.iter().any(|s|s==t!("Offline")));
                observe(&mut bp,&mut app,stamp(model::PersonaState::Online,Some(17)));
                frame(&ctx,&mut textures,&mut bp,&mut app,scale,&mut now,false);
                assert!(bp.focus.exists(Id::unique(("bp-prof-ingame",peer,17_u32))));
                observe(&mut bp,&mut app,Event::Profile(model::ProfileInfo{steam_id:peer,visibility:Visibility::Private,..Default::default()}));
                frame(&ctx,&mut textures,&mut bp,&mut app,scale,&mut now,false);
                assert!(!bp.focus.exists(Id::unique(("bp-prof-ingame",peer,17_u32))));
                bp.back(now+0.1);assert_eq!(bp.page(),Page::Tab(Tab::Friends));
                frame(&ctx,&mut textures,&mut bp,&mut app,scale,&mut now,false);
                assert_eq!(bp.focus.current,Some(row));
                observe(&mut bp,&mut app,Event::Link(client::Link::Offline));
                assert!(bp.profile.observed_presence(&app.state,peer).is_none());
            }
        }}
        println!("M30U-profile-frames-complete");
    }

    #[test] fn w53_native_profile_badges_retry_is_explicit_and_scope_bound(){native_profile_receipts(true)}
    #[test] fn w53_native_recent_nonfriend_profile_presence_requires_observation(){native_profile_receipts(false)}

    #[test]
    fn m29c_theme_editor_deduplicates_ids_and_paints_unavailable_without_avatar() {
        let offers = [
            ("Summer".into(), "First label".into()),
            ("".into(), "Default alias".into()),
            ("DEFAULT".into(), "Default duplicate".into()),
            ("Summer".into(), "Duplicate label".into()),
            ("FutureFixture".into(), "Future theme".into()),
        ];
        let choices = editor_theme_choices(&offers);
        assert_eq!(choices, vec![("", ""), ("Summer", "First label"), ("FutureFixture", "Future theme")]);
        let focus_ids: HashSet<_> = choices.iter().map(|(id, _)| Id::unique(("bp-pedit-theme", id))).collect();
        assert_eq!(focus_ids.len(), choices.len());

        let ctx = egui::Context::default(); // No application image/network loaders.
        let theme = Theme::default();
        let state = client::State::default();
        let avatar = "Synthetic preview owner";
        let mut draft = ProfileEdit { persona_name: avatar.into(), ..Default::default() };
        for (scale, steam_skin) in [(1.0, false), (1.42, true)] {
            let view = Rect::from_min_size(pos2(0.0, 0.0), vec2(720.0 * scale, 260.0 * scale));
            for id in ["Summer", "FutureFixture", ""] {
                draft.theme = id.into();
                let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(view), ..Default::default() }, |ui| {
                    paint_theme_preview(ui, &theme, view.shrink(12.0 * scale), &state, &draft, scale, steam_skin);
                });
                crate::test_textures::finish_frame(&ctx, &mut out);
                let has = |label: &str| out.shapes.iter().any(|shape| {
                    matches!(&shape.shape, egui::Shape::Text(text) if text.galley.job.text == label)
                });
                assert_eq!(has(t!("Preview unavailable")), id == "FutureFixture");
                assert_eq!(has(avatar), id != "FutureFixture");
            }
        }
    }

    #[test]
    fn m29c_badge_editor_retry_is_own_scoped_read_and_rearms_after_failed_reply() {
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let client = client::Client::from_sender(tx);
        let mut state = client::State::default();
        let mut profile = ProfileState::default();
        let mut actions = Vec::new();
        let me = 42;
        let other = 43;
        assert!(!profile.edit.request_badges(&state, &client, me));
        state.apply(&Event::LoggedIn { steam_id: me, account: "fixture-one".into() });
        state.apply(&Event::Link(client::Link::Online));
        assert!(!profile.edit.request_badges(&state, &client, me), "no launch scope yet");
        state.apply(&Event::LaunchEpoch { owner: me, epoch: 9 });
        assert!(!profile.edit.request_badges(&state, &client, other));

        assert!(profile.edit.request_badges(&state, &client, me));
        assert!(matches!(rx.try_recv(), Ok(Command::LoadBadges { steam_id: 42 })));
        let failed = |steam_id| Event::Badges { steam_id, result: Err("synthetic read failed".into()) };
        profile.on_event(&failed(other), &client, me, &mut actions);
        assert!(!profile.edit.request_badges(&state, &client, me));
        let response = failed(me);
        state.apply(&response);
        profile.on_event(&response, &client, me, &mut actions);
        assert!(rx.try_recv().is_err(), "error must not auto-retry");
        assert!(profile.edit.request_badges(&state, &client, me));
        assert!(matches!(rx.try_recv(), Ok(Command::LoadBadges { steam_id: 42 })));
        assert!(!profile.edit.request_badges(&state, &client, me), "stale error cannot queue repeated reads");

        let offline = Event::Link(client::Link::Offline);
        state.apply(&offline);
        profile.on_event(&offline, &client, me, &mut actions);
        assert_eq!(profile.edit.badges_asked, None);
        assert!(!profile.edit.request_badges(&state, &client, me));
        assert!(rx.try_recv().is_err(), "no write and no read while offline");
    }

    #[test]
    fn m29c_privacy_controls_reject_arrows_and_activation_until_ready() {
        let mut edit = EditState::default();
        let since = std::time::Instant::now();
        let observed = ProfilePrivacy { profile: 3, games: 3, inventory: 3, ..Default::default() };
        let locked = [
            (false, ProfilePrivacyWrite::Ready, false),
            (true, ProfilePrivacyWrite::NeedsRead, false),
            (true, ProfilePrivacyWrite::AwaitingRead { desired: None, since }, false),
            (true, ProfilePrivacyWrite::AwaitingSave { desired: observed, since }, false),
            (true, ProfilePrivacyWrite::Ready, true),
        ];
        for (online, write, reloading) in locked {
            edit.privacy_write = write;
            edit.reloading = reloading;
            let enabled = edit.privacy_choices_enabled(online);
            assert!(!enabled);
            assert_eq!(edit_choice_delta(enabled, true, true, true, None), 0);
            for dir in [Dir::Left, Dir::Right] {
                assert_eq!(edit_choice_delta(enabled, true, true, false, Some(dir)), 0);
            }
            let rail = Id::unique(("bp-pedit-sec", EditSection::Privacy as usize));
            assert_eq!(privacy_focus_return(Id::unique("bp-priv-games"), Some(observed), false, enabled), Some(rail));
            assert_eq!(privacy_focus_return(Id::unique("bp-priv-games"), Some(observed), true, enabled),
                Some(Id::unique("bp-priv-refresh")));
        }
        edit.reloading = false;
        let enabled = edit.privacy_choices_enabled(true);
        assert!(enabled);
        assert_eq!(edit_choice_delta(enabled, true, true, true, None), 2);
        assert_eq!(edit_choice_delta(enabled, true, true, false, Some(Dir::Left)), -1);
        assert_eq!(edit_choice_delta(enabled, true, true, false, Some(Dir::Right)), 1);
        assert_eq!(edit_choice_delta(enabled, false, true, true, Some(Dir::Right)), 0);
    }

    #[test]
    fn w52_profile_visit_retires_identity_art_and_actions_across_account_switch() {
        let mut state = client::State::default();
        state.apply(&Event::LoggedIn { steam_id: 10, account: "fixture-one".into() });
        state.apply(&Event::Link(client::Link::Online));
        let long_name = "Synthetic long profile name ".repeat(14);
        for (id, name, avatar) in [(20, long_name.as_str(), "old-avatar"), (30, "Current friend", "new-avatar")] {
            state.apply(&Event::Personas(vec![model::Persona {
                steam_id: id,
                name: name.into(),
                avatar_hash: Some(avatar.into()),
                state: model::PersonaState::Online,
                game_app_id: Some(17),
                ..Default::default()
            }]));
            state.apply(&Event::Profile(model::ProfileInfo {
                steam_id: id,
                animated_avatar: Some(format!("fixture://{avatar}")),
                ..Default::default()
            }));
        }
        let mut profile = ProfileState::default();
        let (old, retired) = profile.bind_visit(1, profile_viewer(&state), 20, true);
        assert!(!retired);
        assert_eq!(profile_display_name(&state, old), long_name.trim());
        assert_eq!(profile_persona(&state, old).avatar_hash.as_deref(), Some("old-avatar"));
        assert_eq!(state.profiles.get(&old).and_then(|p| p.animated_avatar.as_deref()), Some("fixture://old-avatar"));
        let old_action = profile_running_game_target(old, &profile_persona(&state, old)).unwrap();

        let (current, retired) = profile.bind_visit(2, profile_viewer(&state), 30, true);
        assert!(!retired, "a fresh navigation must keep its own opener/input");
        assert_eq!(profile_display_name(&state, current), "Current friend");
        assert_eq!(profile_persona(&state, current).avatar_hash.as_deref(), Some("new-avatar"));
        assert_ne!(profile_running_game_target(current, &profile_persona(&state, current)).unwrap().1, old_action.1);

        state.apply(&Event::Connecting);
        assert_eq!(state.steam_id, 10, "the connecting snapshot still has the old ID");
        assert_eq!(profile.bind_visit(2, profile_viewer(&state), 30, false), (0, false));
        assert_eq!(profile.bind_visit(2, profile_viewer(&state), 30, true), (0, true));
        state.apply(&Event::LoggedIn { steam_id: 40, account: "fixture-two".into() });
        assert_eq!(profile.bind_visit(2, profile_viewer(&state), 30, true), (0, false));
        assert_eq!(profile.bind_visit(3, profile_viewer(&state), 0, true), (40, false));
        assert_ne!(profile_display_name(&state, 40), long_name);
        assert!(profile_persona(&state, 40).avatar_hash.is_none());
        assert!(profile_running_game_target(40, &profile_persona(&state, 40)).is_none());
    }

    #[test]
    fn w52_account_avatar_header_and_hero_use_the_same_admitted_self_persona() {
        use super::super::settings::{SettingsState, account_avatar_snapshot};
        use client::Link;
        let mut state = client::State::default();
        let mut settings = SettingsState::default();
        let apply = |state: &mut client::State, settings: &mut SettingsState, event: Event| {
            state.apply(&event);
            settings.observe_family_event(state, &event, None);
        };
        let login = |id| Event::LoggedIn { steam_id: id, account: format!("fixture-{id}") };
        let persona = |id, name: &str, hash: &str| Event::Personas(vec![model::Persona {
            steam_id: id, name: name.into(), avatar_hash: Some(hash.into()), ..Default::default()
        }]);
        let art = |id| Event::Profile(model::ProfileInfo {
            steam_id: id, animated_avatar: Some("fixture://motion".into()),
            avatar_frame: Some("fixture://frame".into()), ..Default::default()
        });
        let shown = |s: &client::State| account_avatar_snapshot(s, false, false)
            .map(|((owner,_), p)| (owner, p.and_then(|p| p.avatar_hash.clone())));
        let long_name = "Synthetic 昵称 ".repeat(80);
        assert_eq!(shown(&state), None);
        apply(&mut state, &mut settings, login(7));
        apply(&mut state, &mut settings, Event::LaunchEpoch { owner: 7, epoch: 4 });
        apply(&mut state, &mut settings, Event::Link(Link::Online));
        apply(&mut state, &mut settings, persona(7, &long_name, "first-avatar"));
        apply(&mut state, &mut settings, art(7));
        state.persona_name = "retained account-info".into();
        assert_eq!(shown(&state), Some((7, Some("first-avatar".into()))));
        assert_eq!(profile_display_name(&state,7), long_name.trim());
        assert_eq!(profile_avatar_motion(&state,7), Some((Some("fixture://motion"), Some("fixture://frame"))));
        assert!(account_avatar_snapshot(&state, false, true).is_none(), "covered card has no route");
        assert!(account_avatar_snapshot(&state, true, false).is_none(), "demo cannot adopt real owner");
        apply(&mut state, &mut settings, login(7));
        assert!(state.me().is_some() && state.profiles.contains_key(&7), "legacy caches really survived");
        assert_eq!(shown(&state), None, "same owner before fresh login epoch is not a current target");
        assert!(profile_identity_persona(&state,7).avatar_hash.is_none());
        assert_ne!(profile_display_name(&state,7), "retained account-info");
        assert_eq!(profile_avatar_motion(&state,7), None);
        apply(&mut state, &mut settings, Event::LaunchEpoch { owner: 7, epoch: 5 });
        assert_eq!(shown(&state), Some((7,None)), "known route, neutral portrait");
        apply(&mut state, &mut settings, persona(8, "Other", "other"));
        assert_eq!(shown(&state), Some((7,None)));
        apply(&mut state, &mut settings, persona(7,"Fresh owner","fresh"));
        apply(&mut state, &mut settings, Event::Link(Link::Offline));
        assert_eq!(shown(&state), Some((7,Some("fresh".into()))), "confirmed same owner offline");
        apply(&mut state, &mut settings, Event::Link(Link::Reconnecting {attempt:1,retry_in:1}));
        assert_eq!(shown(&state), None);
        apply(&mut state, &mut settings, Event::Link(Link::Online));
        assert_eq!(shown(&state), Some((7,None)), "transport alone must not restore a picture");
        apply(&mut state, &mut settings, login(8));
        apply(&mut state, &mut settings, Event::LaunchEpoch { owner: 8, epoch: 6 });
        apply(&mut state, &mut settings, persona(7,"Late old name","old"));
        assert_eq!(shown(&state), Some((8,None)));
        apply(&mut state, &mut settings, persona(8, "Second owner","second"));
        assert_eq!(shown(&state), Some((8,Some("second".into()))));
        assert_eq!(profile_display_name(&state,8),"Second owner");
        assert!(profile_avatar_motion(&state,7).is_none());
    }

    #[test]
    fn m24l_profile_game_visibility_requires_readback_and_retains_old_settings() {
        use std::time::{Duration, Instant};
        let now = Instant::now();
        let before = ProfilePrivacy { games: 3, playtime: 1, ..Default::default() };
        let desired = ProfilePrivacy { games: 2, ..before };
        let mut write = ProfilePrivacyWrite::AwaitingSave { desired, since: now };
        assert_eq!(write.received_read(Some(desired)), None);
        assert!(write.received_save(now));
        assert!(!write.received_save(now));
        assert_eq!(write.received_read(Some(before)), Some(false));
        assert!(write == ProfilePrivacyWrite::Ready);
        write = ProfilePrivacyWrite::AwaitingSave { desired, since: now };
        assert!(write.received_save(now));
        assert_eq!(write.received_read(None), Some(false));
        assert!(write == ProfilePrivacyWrite::NeedsRead);
        assert_eq!(write.received_read(Some(before)), Some(true));
        write = ProfilePrivacyWrite::AwaitingSave { desired, since: now };
        assert!(!write.expire(now));
        assert!(write.expire(now + Duration::from_secs(30)));
        assert!(!write.received_save(now));
        assert_eq!(write.received_read(Some(desired)), Some(true));
    }

    #[test]
    fn m58n_privacy_presentation_caps_only_effective_child_visibility() {
        let raw = ProfilePrivacy {
            profile: 2, games: 3, inventory: 1, friends: 3,
            playtime: 3, gifts: 1, comments: 0,
        };
        let display = ProfilePrivacyPresentation::from_confirmed(raw);
        assert_eq!((display.games, display.inventory, display.friends), (2, 1, 2));
        assert_eq!((raw.games, raw.inventory, raw.friends), (3, 1, 3));
    }

    #[test]
    fn m58n_privacy_focus_falls_back_only_for_hidden_confirmed_children() {
        let private = ProfilePrivacy {
            profile: 1, games: 3, inventory: 3, friends: 3,
            playtime: 3, gifts: 3, comments: 0,
        };
        let playtime = Id::unique("bp-priv-playtime");
        let gifts = Id::unique("bp-priv-gifts");
        assert_eq!(privacy_focus_return(playtime, Some(private), false, true),
            Some(Id::unique("bp-priv-games")));
        assert_eq!(privacy_focus_return(gifts, Some(private), false, true),
            Some(Id::unique("bp-priv-inv")));
        assert_eq!(privacy_focus_return(playtime, Some(private), true, false),
            Some(Id::unique("bp-priv-refresh")));
        let friends_only = ProfilePrivacy { profile: 2, ..private };
        assert_eq!(privacy_focus_return(playtime, Some(friends_only), false, true), None);
        assert_eq!(privacy_focus_return(gifts, Some(friends_only), false, true), None);
    }

    #[test]
    fn m26e_privacy_focus_returns_to_current_parent_or_refresh() {
        let p = ProfilePrivacy { games: 1, inventory: 1, ..Default::default() };
        assert_eq!(privacy_focus_return(Id::unique("bp-priv-playtime"), Some(p), false, true),
            Some(Id::unique("bp-priv-games")));
        assert_eq!(privacy_focus_return(Id::unique("bp-priv-gifts"), Some(p), false, true),
            Some(Id::unique("bp-priv-inv")));
        assert_eq!(privacy_focus_return(Id::unique("bp-priv-refresh"), Some(p), false, true),
            Some(Id::unique("bp-priv-profile")));
        assert_eq!(privacy_focus_return(Id::unique("bp-priv-games"), None, true, false),
            Some(Id::unique("bp-priv-refresh")));
        assert_eq!(privacy_focus_return(Id::unique("bp-priv-games"), None, false, false),
            Some(Id::unique(("bp-pedit-sec", EditSection::Privacy as usize))));
        assert_eq!(privacy_focus_return(Id::unique("unrelated"), None, true, false), None);
    }

    #[test]
    fn m24l_profile_privacy_ack_and_rejected_read_do_not_replace_observed_switches() {
        let mut profile = ProfileState::default();
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let client = client::Client::from_sender(tx);
        let mut actions = Vec::new();
        let before = ProfilePrivacy { profile: 3, games: 3, playtime: 1, friends: 2,
            inventory: 2, gifts: 1, comments: 0 };
        let desired = ProfilePrivacy { games: 2, ..before };
        let edit = |privacy| ProfileEdit { privacy, startup_movies_epoch: 9, ..Default::default() };
        profile.edit.privacy_binding = Some((42, 9));
        profile.edit.asked = true;
        profile.edit.draft = Some(edit(before));
        profile.edit.base = Some(edit(before));
        profile.edit.privacy_write = ProfilePrivacyWrite::AwaitingSave {
            desired, since: std::time::Instant::now(),
        };
        // A response queued before the write receipt cannot change the controls.
        profile.on_event(&Event::ProfileEdit(Ok(edit(desired))), &client, 42, &mut actions);
        assert_eq!(profile.edit.draft.as_ref().unwrap().privacy, before);
        profile.on_event(&Event::ProfileSaved { what: ProfileSave::Privacy,
            result: Err("synthetic timeout".into()) }, &client, 42, &mut actions);
        assert!(matches!(rx.try_recv(), Ok(Command::LoadProfileEdit { .. })));
        assert_eq!(profile.edit.draft.as_ref().unwrap().privacy, before);
        profile.on_event(&Event::ProfileEdit(Err("synthetic unavailable".into())), &client, 42, &mut actions);
        assert_eq!(profile.edit.draft.as_ref().unwrap().privacy, before);
        assert!(profile.edit.privacy_write == ProfilePrivacyWrite::NeedsRead);

        profile.on_event(&Event::Link(client::Link::Offline), &client, 42, &mut actions);
        profile.on_event(&Event::ProfileEdit(Ok(edit(desired))), &client, 42, &mut actions);
        assert_eq!(profile.edit.draft.as_ref().unwrap().privacy, before);
        profile.edit.bind_privacy(Some((42, 10)));
        profile.edit.asked = true;
        profile.on_event(&Event::ProfileEdit(Ok(edit(desired))), &client, 42, &mut actions);
        assert_eq!(profile.edit.draft.as_ref().unwrap().privacy, before); // old epoch is not proof
        let fresh = ProfileEdit { startup_movies_epoch: 10, ..edit(desired) };
        profile.on_event(&Event::ProfileEdit(Ok(fresh)), &client, 42, &mut actions);
        assert_eq!(profile.edit.draft.as_ref().unwrap().privacy, desired);
        assert!(profile.edit.privacy_write == ProfilePrivacyWrite::Ready);
        assert!(rx.try_recv().is_err()); // no auto-retry of the write
    }

    #[test]
    fn m55r_bigpicture_comments_requests_and_projects_one_exact_offset() {
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let client = client::Client::from_sender(tx);
        let mut state = client::State::default();
        state.apply(&Event::LoggedIn { steam_id: 10, account: "fixture".into() });
        state.apply(&Event::LaunchEpoch { owner: 10, epoch: 3 });
        state.apply(&Event::Link(client::Link::Online));
        let mut profile = ProfileState::default();
        profile.bind_comment_scope(10, 30);
        profile.read_comments(&state, &client, 30, 0);
        let Ok(Command::LoadCommentsForVisit { read: first }) = rx.try_recv()
            else { panic!("first page request") };
        state.apply(&Event::CommentPageStarted { read: first });
        state.apply(&Event::CommentPageFinished {
            read: first, result: Ok(model::Comments { total: 13, items: vec![] }),
        });
        let Some(Ok(page)) = profile.visible_comments(&state, 30) else { panic!("first page") };
        let next = comment_pagination(first.start, page.total).older.unwrap();
        profile.read_comments(&state, &client, 30, next);
        let Ok(Command::LoadCommentsForVisit { read: second }) = rx.try_recv()
            else { panic!("second page request") };
        assert_eq!(second.start, model::COMMENTS_PER_PAGE);
        assert!(profile.visible_comments(&state, 30).is_none());
        state.apply(&Event::CommentPageStarted { read: second });
        state.apply(&Event::CommentPageFinished { read: first, result: Err("stale page".into()) });
        assert!(profile.visible_comments(&state, 30).is_none());
        state.apply(&Event::CommentPageFinished {
            read: second, result: Ok(model::Comments { total: 7, items: vec![] }),
        });
        assert!(matches!(profile.visible_comments(&state, 30), Some(Ok(page)) if page.total == 7));
        profile.bind_comment_scope(10, 31);
        assert!(profile.visible_comments(&state, 30).is_none());
    }

    #[test]
    fn w52_profile_editor_and_comment_drafts_require_current_account_data() {
        let mut profile = ProfileState::default();
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let client = client::Client::from_sender(tx);
        let mut actions = Vec::new();
        let old = ProfileEdit { persona_name: "Private synthetic old draft".into(), ..Default::default() };
        let mut cached = client::State::default();
        cached.profile_edit = Some(Ok(old.clone()));
        profile.edit.draft = Some(old.clone());
        profile.edit.base = Some(old.clone());
        profile.edit.asked = true;
        profile.edit.active_field = Some(EditField::PersonaName);
        profile.bind_comment_scope(10, 30);
        profile.comment_open = true;
        profile.comment_draft = "Synthetic old comment".into();
        profile.comment_start.insert(30, 20);
        profile.comment_read = Some(CommentPageRead::next(None, (10, 3), 30, 6));
        profile.games_search = "synthetic search".into();
        profile.games_search_open = true;
        profile.review_page = 4;
        assert!(profile.edit.cached(&cached).is_some());

        // A direct login replacement need not be preceded by LoggedOut.
        profile.on_event(&Event::LoggedIn { steam_id: 40, account: "fixture-two".into() }, &client, 40, &mut actions);
        assert!(profile.edit.draft.is_none() && profile.edit.base.is_none() && profile.edit.active_field.is_none());
        assert!(profile.edit.cached(&cached).is_none());
        assert!(profile.comment_draft.is_empty() && !profile.comment_open && profile.comment_start.is_empty());
        assert!(profile.comment_read.is_none());
        assert!(profile.games_search.is_empty() && !profile.games_search_open);
        assert_eq!(profile.review_page, 1);
        profile.on_event(&Event::ProfileEdit(Ok(old)), &client, 40, &mut actions);
        profile.on_event(&Event::ProfileSaved { what: ProfileSave::Privacy, result: Err("synthetic late result".into()) }, &client, 40, &mut actions);
        assert!(profile.edit.draft.is_none() && !profile.edit.reloading && rx.try_recv().is_err());

        profile.edit.asked = true;
        profile.on_event(&Event::ProfileEdit(Ok(ProfileEdit {
            persona_name: "Current fixture".into(), ..Default::default()
        })), &client, 40, &mut actions);
        assert_eq!(profile.edit.draft.as_ref().map(|d| d.persona_name.as_str()), Some("Current fixture"));
        assert!(!profile.edit.awaiting_current_read);
    }

    fn bind_profile_test_page(bp: &mut BigPicture, state: &client::State, raw: SteamId, active: bool) -> (SteamId, bool) {
        let page = bp.page();
        bp.profile.bind_stacked_visit(bp.page_focus_epoch, bp.stack.len(), &page, bp.slide < 0.0,
            profile_viewer(state), raw, active)
    }

    #[test]
    fn w52_profile_backdrop_uses_the_current_authenticated_viewer() {
        let mut bp = BigPicture::default();
        let mut state = client::State::default();
        state.apply(&client::Event::LoggedIn { steam_id: 10, account: "fixture-one".into() });
        bp.open(Page::ProfileGames(30), 1.0);
        assert_eq!(bp.profile_backdrop_subject(&state), None);
        assert_eq!(bind_profile_test_page(&mut bp, &state, 30, false), (0, false));
        assert_eq!(bp.profile_backdrop_subject(&state), None);
        assert_eq!(bind_profile_test_page(&mut bp, &state, 30, true), (30, false));
        assert_eq!(bp.profile_backdrop_subject(&state), None);
        state.apply(&Event::Link(client::Link::Online));
        state.apply(&Event::LaunchEpoch { owner: 10, epoch: 1 });
        state.apply(&Event::Profile(model::ProfileInfo {
            steam_id: 30, visibility: Visibility::Public, ..Default::default()
        }));
        assert_eq!(bp.profile_backdrop_subject(&state), Some(30));
        state.apply(&client::Event::Connecting);
        assert_eq!(state.steam_id, 10);
        assert_eq!(bp.profile_backdrop_subject(&state), None);
        state.apply(&client::Event::LoggedIn { steam_id: 40, account: "fixture-two".into() });
        assert_eq!(bp.profile_backdrop_subject(&state), None);
        bp.open(Page::Profile(0), 2.0);
        assert_eq!(bp.profile_backdrop_subject(&state), None);
        assert_eq!(bind_profile_test_page(&mut bp, &state, 0, true), (40, false));
        state.apply(&Event::LaunchEpoch { owner: 40, epoch: 2 });
        state.apply(&Event::Profile(model::ProfileInfo { steam_id: 40, ..Default::default() }));
        assert_eq!(bp.profile_backdrop_subject(&state), Some(40));
        bp.back(3.0);
        assert_eq!(bp.profile_backdrop_subject(&state), None);
        assert_eq!(bind_profile_test_page(&mut bp, &state, 30, true), (0, true));
        bp.back(4.0);
        assert_eq!(bp.profile_backdrop_subject(&state), None);
    }

    #[test]
    fn w52_profile_back_keeps_same_owner_opener_and_retires_old_ancestor() {
        let mut bp = BigPicture::default();
        let mut state = client::State::default();
        state.apply(&Event::LoggedIn { steam_id: 10, account: "fixture-one".into() });
        state.apply(&Event::Link(client::Link::Online));
        bp.open(Page::Profile(10), 1.0);
        assert_eq!(bind_profile_test_page(&mut bp, &state, 10, true), (10, false));
        let opener = Id::unique(("bp-prof-link", 10_u64, "games"));
        set_focus(&mut bp, opener);
        bp.open(Page::ProfileGames(10), 2.0);
        assert_eq!(bind_profile_test_page(&mut bp, &state, 10, true), (10, false));
        state.apply(&Event::Link(client::Link::Offline));
        bp.back(3.0);
        assert_eq!(bp.profile_backdrop_subject(&state), None);
        assert_eq!(bind_profile_test_page(&mut bp, &state, 10, true), (10, false));
        assert_eq!(bp.focus.current, Some(opener));
        assert_eq!(bp.profile_backdrop_subject(&state), None);

        // A second friend route and a late previous profile cannot rebind
        // the parent to another account or make the old backdrop eligible.
        bp.open(Page::Profile(30), 4.0);
        state.apply(&Event::Profile(model::ProfileInfo {
            steam_id: 10, background: Some("fixture://previous".into()), ..Default::default()
        }));
        assert_eq!(bind_profile_test_page(&mut bp, &state, 30, true), (30, false));
        assert_eq!(bp.profile_backdrop_subject(&state), None);
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let client = client::Client::from_sender(tx);
        let login = Event::LoggedIn { steam_id: 40, account: "fixture-two".into() };
        state.apply(&login);
        bp.profile.on_event(&login, &client, 40, &mut Vec::new());
        bp.back(5.0);
        assert_eq!(bp.profile_backdrop_subject(&state), None);
        assert_eq!(bind_profile_test_page(&mut bp, &state, 10, false), (0, false));
        assert_eq!(bind_profile_test_page(&mut bp, &state, 10, true), (0, true));
        assert_eq!(bp.profile_backdrop_subject(&state), None);

        // Even the original numeric account ID on a new signed-in session
        // cannot revive the prior entry, but an explicit new visit can.
        let relogin = Event::LoggedIn { steam_id: 10, account: "fixture-one".into() };
        state.apply(&relogin);
        bp.profile.on_event(&relogin, &client, 10, &mut Vec::new());
        assert_eq!(bind_profile_test_page(&mut bp, &state, 10, true), (0, true));
        bp.back(6.0);
        bp.open(Page::Profile(10), 7.0);
        assert_eq!(bind_profile_test_page(&mut bp, &state, 10, true), (10, false));
    }

    #[test]
    fn w53_m28v_profile_access_retires_friend_art_and_old_focus_on_reconnect() {
        use ProfileContentAccess::*;
        let mut state = client::State::default();
        state.apply(&Event::LoggedIn { steam_id: 10, account: "fixture".into() });
        state.apply(&Event::Link(client::Link::Online));
        state.apply(&Event::LaunchEpoch { owner: 10, epoch: 1 });
        let mut bp = BigPicture::default();
        bp.open(Page::Profile(30), 1.0);
        let epoch = bp.page_focus_epoch;
        bind_profile_test_page(&mut bp, &state, 30, true);
        assert_eq!(native_profile_access(&state, 30), Unconfirmed);
        state.friends.insert(30, Relationship::Friend);
        let info = model::ProfileInfo {
            steam_id: 30, visibility: Visibility::FriendsOnly,
            background: Some("synthetic-background".into()), ..Default::default()
        };
        state.apply(&Event::Profile(info.clone()));
        assert_eq!(native_profile_access(&state, 30), Open);
        assert!(!bp.profile.bind_access_frame(epoch, 30, Open, true));
        assert_eq!(bp.profile.backdrop_subject(epoch, &state, 30), Some(30));

        state.apply(&Event::Link(client::Link::Reconnecting { attempt: 1, retry_in: 1 }));
        assert!(state.profiles.contains_key(&30));
        assert_eq!(native_profile_access(&state, 30), Offline);
        assert!(bp.profile.bind_access_frame(epoch, 30, Offline, false));
        assert!(!bp.profile.bind_access_frame(epoch, 30, Offline, false));
        assert_eq!(bp.profile.backdrop_subject(epoch, &state, 30), None);
        assert_eq!(native_profile_access(&state, 10), Open);

        state.apply(&Event::Link(client::Link::Online));
        assert!(state.profiles.contains_key(&30), "old cache deliberately retained");
        assert_eq!(native_profile_access(&state, 30), Unconfirmed);
        assert!(bp.profile.bind_access_frame(epoch, 30, Unconfirmed, true));
        assert_eq!(bp.profile.backdrop_subject(epoch, &state, 30), None);
        state.apply(&Event::LaunchEpoch { owner: 10, epoch: 2 });
        assert_eq!(native_profile_access(&state, 30), Unconfirmed);
        state.apply(&Event::Profile(info));
        assert_eq!(native_profile_access(&state, 30), Open);
        state.friends.insert(30, Relationship::Blocked);
        assert_eq!(native_profile_access(&state, 30), FriendsOnly);
        assert_eq!(bp.profile.backdrop_subject(epoch, &state, 30), None);
    }

    #[test]
    fn w52_profile_games_never_projects_cached_rows_after_visibility_is_revoked() {
        let mut state = client::State::default();
        let local = local::LocalState::default();
        state.apply(&Event::LoggedIn { steam_id: 10, account: "fixture-one".into() });
        state.apply(&Event::Link(client::Link::Online));
        state.apply(&Event::LaunchEpoch { owner: 10, epoch: 1 });
        let friend = 30;
        state.friends.insert(friend, Relationship::Friend);
        state.apply(&Event::Profile(model::ProfileInfo {
            steam_id: friend, visibility: Visibility::FriendsOnly, ..Default::default()
        }));
        state.player_games.insert(friend, Ok(vec![model::PlayerGame {
            app_id: 17, name: "Synthetic row".into(), playtime_minutes: 0,
            playtime_2weeks: 0, last_played: None, icon: None,
        }]));
        assert!(matches!(resolve_profile_games(&state, &local, friend, false),
            ProfileGamesData::Loaded(games) if games.len() == 1));
        state.friends.insert(friend, Relationship::Blocked);
        assert!(client::chat_delivery::current_peer_relationship(&state, state.steam_id, friend).is_err());
        assert!(matches!(resolve_profile_games(&state, &local, friend, false),
            ProfileGamesData::Error(reason) if reason == "private"));
        state.friends.insert(friend, Relationship::Friend);
        state.apply(&Event::Profile(model::ProfileInfo {
            steam_id: friend, visibility: Visibility::Private, ..Default::default()
        }));
        assert!(matches!(resolve_profile_games(&state, &local, friend, false),
            ProfileGamesData::Error(reason) if reason == "private"));
        state.apply(&Event::Link(client::Link::Offline));
        assert!(!state.profiles.contains_key(&friend) && state.player_games.contains_key(&friend));
        assert!(matches!(resolve_profile_games(&state, &local, friend, false), ProfileGamesData::Offline));
        assert!(matches!(resolve_profile_games(&state, &local, 10, true), ProfileGamesData::Loaded(_)));
    }

    #[test]
    fn m54d_same_name_profile_replacement_does_not_adopt_the_previous_visit() {
        use ProfileContentAccess::*;
        let (owner, first, second) = (10, 20, 30);
        let mut state = client::State::default();
        state.apply(&Event::LoggedIn { steam_id: owner, account: "fixture".into() });
        state.apply(&Event::Link(client::Link::Online));
        state.apply(&Event::LaunchEpoch { owner, epoch: 1 });
        let shared_name = "Très long · 同名好友 · synthetic nickname ".repeat(12);
        for (steam_id, public) in [(first, "First fixture"), (second, "Second fixture")] {
            state.personas.insert(steam_id, model::Persona {
                steam_id, name: public.into(), nickname: Some(shared_name.trim_end().into()),
                ..Default::default()
            });
        }
        let first_name = profile_display_name(&state, first);
        let second_name = profile_display_name(&state, second);
        assert_eq!(first_name, shared_name.trim_end());
        assert_eq!(second_name, first_name);
        let result = |steam_id, visibility, label: &str| Event::Profile(model::ProfileInfo {
            steam_id, visibility, background: Some(format!("fixture://{label}")), ..Default::default()
        });
        let mut surface = ProfileState::default();
        let viewer = profile_viewer(&state);
        let visit = |surface: &mut ProfileState, epoch, depth, raw, returning| {
            surface.bind_stacked_visit(epoch, depth, &Page::Profile(raw), returning, viewer, raw, true)
        };

        assert_eq!(visit(&mut surface, 1, 1, first, false), (first, false));
        state.apply(&result(first, Visibility::Unknown, "failed-first"));
        assert_eq!(native_profile_access(&state, first), Unconfirmed);
        assert_eq!(surface.backdrop_subject(1, &state, first), None);
        assert!(!surface.bind_access_frame(1, first, Unconfirmed, true));
        // Navigate before the first request's eventual public receipt.
        assert_eq!(visit(&mut surface, 2, 2, second, false), (second, false));
        state.apply(&result(first, Visibility::Public, "late-first"));
        assert_eq!(native_profile_access(&state, second), Unconfirmed);
        assert!(current_profile_info(&state, second).is_none());
        assert_eq!(surface.backdrop_subject(2, &state, first), None);
        assert!(!surface.bind_access_frame(2, second, Unconfirmed, true));
        state.apply(&result(second, Visibility::Private, "private-second"));
        assert_eq!(native_profile_access(&state, second), Private);
        assert!(surface.bind_access_frame(2, second, Private, true));
        assert_eq!(surface.backdrop_subject(2, &state, second), None);
        assert!(!surface.bind_access_frame(2, second, Private, true));

        assert_eq!(visit(&mut surface, 3, 3, 0, false), (owner, false));
        state.apply(&result(owner, Visibility::Public, "self"));
        assert_eq!(surface.backdrop_subject(3, &state, 0), Some(owner));
        assert_eq!(surface.backdrop_subject(3, &state, first), None);
        assert_eq!(visit(&mut surface, 4, 2, second, true), (second, false));
        assert_eq!(surface.backdrop_subject(4, &state, second), None);
        assert_eq!(visit(&mut surface, 5, 1, first, true), (first, false));
        assert_eq!(surface.backdrop_subject(5, &state, first), Some(first));
        state.apply(&Event::Link(client::Link::Offline));
        assert_eq!(native_profile_access(&state, first), Offline);
        assert_eq!(surface.backdrop_subject(5, &state, first), None);

        // The two names intentionally have identical rendered labels. Back must
        // restore the focused opener by route identity, not by that label.
        let mut bp = BigPicture::default();
        let first_opener = Id::unique(("m54d-profile-opener", first));
        let second_opener = Id::unique(("m54d-profile-opener", second));
        bp.open(Page::Profile(first), 1.0);
        set_focus(&mut bp, first_opener);
        bp.open(Page::Profile(second), 2.0);
        set_focus(&mut bp, second_opener);
        bp.open(Page::Profile(owner), 3.0);
        bp.back(4.0);
        assert_eq!(bp.page(), Page::Profile(second));
        assert_eq!(bp.focus.current, Some(second_opener));
        bp.back(5.0);
        assert_eq!(bp.page(), Page::Profile(first));
        assert_eq!(bp.focus.current, Some(first_opener));

        let ctx = egui::Context::default();
        let mut frame = ctx.run_ui(egui::RawInput::default(), |ui| {
            for (scale, displayed) in [(1.0, &first_name), (1.5, &second_name)] {
                let hero = ProfileHeroGeometry::measure(pos2(20.0, 20.0), 550.0, scale, 1, true);
                let name = paint::layout_line(ui.painter(), displayed, w::font_bold(34.0 * scale),
                    Color32::WHITE, hero.title_width);
                let title = Rect::from_min_size(pos2(hero.text_left, hero.title_y), name.size());
                assert!(name.elided && name.rows.len() == 1);
                assert!(title.right() <= hero.text_left + hero.title_width + 0.1);
                assert!(!hero.avatar.intersects(title));
            }
        });
        crate::test_textures::finish_frame(&ctx, &mut frame);
    }

    #[test]
    fn w52_profile_hero_keeps_long_name_and_level_in_their_lanes() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
            for scale in [1.0, 1.25, 1.42, super::super::settings::clamp_bp_scale(f32::MAX)] {
                for width in [240.0, 364.0, 550.0, 940.0] {
                    for level in [false, true] {
                        let g = ProfileHeroGeometry::measure(pos2(20.0, 30.0), width, scale, 3, level);
                        let text = "很长的离线昵称 · Sehr langer Name · synthetic name".repeat(5);
                        let name = paint::layout_line(ui.painter(), &text, w::font_bold(34.0 * scale), Color32::WHITE, g.title_width);
                        assert!(g.card.expand(0.1).contains_rect(g.avatar));
                        assert!(g.card.left() <= g.text_left && g.text_right <= g.card.right());
                        assert!(g.title_width > 0.0 && g.text_left + g.title_width <= g.text_right + 0.1);
                        assert!(name.size().x <= g.title_width + 0.1);
                        let title = Rect::from_min_size(pos2(g.text_left, g.title_y), name.size());
                        assert!(g.card.expand(0.1).contains_rect(title));
                        assert!(!title.intersects(g.avatar));
                        if level {
                            let (center, badge_scale) = g.compact_level.unwrap_or((
                                pos2(title.right() + 32.0 * scale, g.card.top() + 47.0 * scale), scale));
                            let badge = Rect::from_center_size(center, vec2(48.0 * badge_scale, 48.0 * badge_scale));
                            assert!(g.card.expand(0.1).contains_rect(badge));
                            assert!(!title.intersects(badge));
                            assert!(!g.avatar.intersects(badge));
                        }
                    }
                }
            }
        });
        textures.finish(&mut out);
    }

    #[test]
    fn w52_profile_section_action_does_not_overlap_the_title_at_narrow_scales() {
        let at = pos2(17.0, 23.0);
        for s in [1.42, 1.42 * 1.25, 1.42 * 1.5] {
            let (title, action) = steam_profile_section_header(at, 480.0 * s, 180.0 * s, s);
            assert_eq!(title.top(), action.top());
            assert!(title.right() < action.left());
            let (title, action) = steam_profile_section_header(at, 230.0 * s, 180.0 * s, s);
            assert!(title.bottom() < action.top(), "the 80px minimum title must not cover the action");
            assert!((action.right() - (at.x + 230.0 * s)).abs() < 0.01);
            let (title, action) = steam_profile_section_header(at, 150.0 * s, 180.0 * s, s);
            assert!(title.bottom() < action.top() && action.height() >= 59.0 * s);
            assert!((action.width() - title.width()).abs() < 0.01);
        }
    }

    #[test]
    fn w52_running_profile_focus_requires_the_current_subject_and_a_real_app() {
        let mut persona = model::Persona { steam_id: 7, game_name: Some("Synthetic session".into()), ..Default::default() };
        assert!(persona.in_game());
        assert!(profile_running_game_target(7, &persona).is_none());
        persona.game_app_id = Some(0);
        assert!(profile_running_game_target(7, &persona).is_none());
        persona.game_app_id = Some(42);
        let (app, focus) = profile_running_game_target(7, &persona).unwrap();
        assert_eq!(app, 42);
        assert!(profile_running_game_target(9, &persona).is_none());
        assert!(profile_running_game_target(0, &persona).is_none());
        persona.steam_id = 9;
        assert_ne!(profile_running_game_target(9, &persona).unwrap().1, focus);
        persona.steam_id = 7;
        persona.game_app_id = Some(43);
        assert_ne!(profile_running_game_target(7, &persona).unwrap().1, focus);
    }

    #[test]
    fn w43_profile_review_cards_measure_wrapping_and_keep_all_lanes_inside() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let title = "Recommended · Longer game title with several parts";
        let body = "这是离线示例。 This preview has multiple lines and should not touch its footnote. ".repeat(7);
        let copy = [title, "Posted at the time · 1,000 hours on record", body.as_str(), "63 people found this helpful"];
        let colors = [Color32::WHITE; 4];
        let mut output = ctx.run_ui(egui::RawInput::default(), |ui| {
            for scale in [1.0, 1.5] {
                for width in [240.0, 940.0] {
                    let g = profile_review_card_layout(ui.painter(), pos2(20.0, 30.0), width, scale, copy, colors);
                    let [heading, meta, body, helpful] = g.text.each_ref().map(|line| line.as_ref().unwrap());
                    assert_eq!(g.rect.width(), width);
                    assert!(g.rect.contains_rect(g.art));
                    for line in [heading, meta, body, helpful] {
                        assert!(g.rect.expand(0.1).contains_rect(Rect::from_min_size(line.origin, line.galley.size())));
                    }
                    assert!(meta.origin.y >= heading.bottom());
                    assert!(body.origin.y >= g.art.bottom().max(meta.bottom()));
                    assert!(helpful.origin.y >= body.bottom());
                    assert!(body.galley.rows.len() > 1 && body.galley.rows.len() <= 6);
                    if width == 240.0 {
                        assert!(heading.origin.y > g.art.bottom());
                    } else {
                        assert!(heading.origin.x > g.art.right());
                    }
                }
            }
        });
        textures.finish(&mut output);
    }

    #[test]
    fn w43_profile_review_focus_follows_game_not_page_index() {
        let review = |app_id| model::UserReview { app_id, ..Default::default() };
        let first = model::UserReviews { items: vec![review(42), review(44)], total: 2 };
        let reordered = model::UserReviews { items: vec![review(44), review(42)], total: 2 };
        let anchor = first_profile_review_row(7, 1, &first).unwrap();
        assert_ne!(first_profile_review_row(7, 1, &reordered), Some(anchor));
        assert_eq!(profile_review_row_id(7, 1, reordered.items[1].app_id, 0), anchor);
        assert_ne!(profile_review_row_id(7, 1, 42, 1), anchor);
        assert_ne!(profile_review_row_id(8, 1, 42, 0), anchor);
    }

    #[test]
    fn w26_card_reads_throttle_exact_subject_app_foil_and_do_not_fetch_on_cache_hit() {
        let mut book = CardReads::default();
        let normal = CardReadScope { owner: 100, epoch: 5, key: (9, u32::MAX, false) };
        let foil = CardReadScope { key: (9, u32::MAX, true), ..normal };
        let other_app = CardReadScope { key: (9, 21, false), ..normal };
        let other_subject = CardReadScope { key: (13, u32::MAX, false), ..normal };
        assert!(!book.initial(normal, false));
        book.bind(Some(normal.binding()));
        assert!(!book.initial(normal, true));
        assert!(book.initial(normal, false));
        assert!(!book.initial(normal, false));
        assert!(book.initial(foil, false));
        assert!(book.initial(other_app, false));
        assert!(book.initial(other_subject, false));
        assert!(!book.initial(CardReadScope { owner: 101, ..normal }, false));
        assert!(!book.initial(CardReadScope { epoch: 6, ..normal }, false));
    }

    #[test]
    fn w26_card_projection_does_not_display_wrong_foil_or_a_retired_viewer() {
        let mut state = client::State::default();
        state.phase = client::state::Phase::LoggedIn;
        state.account = "fixture-owner".into();
        state.steam_id = 100;
        state.link = client::Link::Online;
        state.launch_epoch = 5;
        let normal = (100, 12, false);
        let scope = CardReadScope::current(&state, normal).unwrap();
        state.card_sets.insert((100, 12, true), Ok(model::CardSet { title: "foil".into(), ..Default::default() }));
        assert!(scope.projected(&state).is_none());
        state.card_sets.insert(normal, Ok(model::CardSet { title: "normal".into(), ..Default::default() }));
        assert!(matches!(scope.projected(&state), Some(Ok(set)) if set.title == "normal"));
        state.link = client::Link::Offline;
        assert!(scope.projected(&state).is_none());
        state.link = client::Link::Online;
        state.launch_epoch = 6;
        assert!(scope.projected(&state).is_none());
        state.launch_epoch = 5;
        state.steam_id = 101;
        assert!(scope.projected(&state).is_none());
    }

    #[test]
    fn w26_card_reads_offline_retirement_and_unchanged_failure_do_not_confirm_retry() {
        let mut book = CardReads::default();
        let scope = CardReadScope { owner: 100, epoch: 5, key: (100, 12, false) };
        book.bind(Some(scope.binding()));
        assert!(book.initial(scope, false));
        book.bind(None);
        assert!(!book.initial(scope, false));
        assert!(!book.retry(scope, "transient", 10.0));
        book.bind(Some(scope.binding()));
        assert!(book.initial(scope, false));
        assert!(book.retry(scope, "transient", 10.0));
        assert!(!book.retry(scope, "transient", 10.0));
        book.result_changed(scope, &Err("transient".into()));
        assert_eq!(book.retry_wait(scope, "transient", 11.0), Some(true));
        assert_eq!(book.retry_wait(scope, "transient", 23.0), Some(false));
        assert!(book.retry(scope, "transient", 23.0));
        book.result_changed(scope, &Ok(Default::default()));
        assert_eq!(book.retry_wait(scope, "transient", 24.0), None);
        assert!(!book.retry(scope, "private", 25.0));
    }

    #[test]
    fn controller_profile_header_grid_round_trip_has_semantic_egui_focus() {
        let id = 7u64;
        let edit = Id::unique(("bp-prof-edit", id));
        let copy = Id::unique(("bp-prof-copy", id));
        let inventory = Id::unique(("bp-prof-link", id, "inventory"));
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let mut focus = super::super::focus::Focus::default();
        for (src, dir, rb, dest) in [(None, Some(Dir::Down), false, inventory),
            (Some(edit), Some(Dir::Right), false, copy), (Some(copy), None, true, inventory),
            (Some(inventory), Some(Dir::Up), false, edit)] {
            let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
                focus.current = src;
                focus.begin(ui, dir, false);
                let source = if dir.is_some() { focus.direction_source_id() } else { focus.current };
                focus.redirect_direction(own_profile_edge(id, source, dir, rb, 2).unwrap());
                for (n, target) in [edit, copy, inventory].into_iter().enumerate() {
                    let rect = Rect::from_min_size(pos2(5.0, 5.0 + 32.0 * n as f32), vec2(80.0, 25.0));
                    let hit = focus.item(ui, target, rect, ui.clip_rect(), Place::Page);
                    sync_profile_focus(&hit, true);
                }
                assert_eq!(focus.current, Some(dest));
                assert_eq!(ui.memory(|m| m.focused()), Some(dest));
            });
            textures.finish(&mut out);
        }
        assert_eq!(own_profile_edge(id, Some(Id::unique(("bp-prof-edit", 8u64))), Some(Dir::Down), false, 3), None);
    }

    #[test]
    fn parses_native_profile_routes() {
        let me = 76561198000000001;
        assert_eq!(parse_route(me, None), (Page::Profile(me), None));
        assert_eq!(parse_route(me, Some("edit")), (Page::ProfileEdit, Some(EditSection::General)));
        assert_eq!(parse_route(me, Some("edit/privacy")), (Page::ProfileEdit, Some(EditSection::Privacy)));
        assert_eq!(parse_route(me, Some("edit/theme")), (Page::ProfileEdit, Some(EditSection::Theme)));
        assert_eq!(parse_route(me, Some("badges")), (Page::ProfileBadges(me), None));
        assert_eq!(parse_route(me, Some("76561198000000002/games")), (Page::ProfileGames(76561198000000002), None));
        assert_eq!(parse_route(me, Some("76561198000000002/cards/570/foil")), (Page::ProfileCards(76561198000000002, 570, true), None));
        assert_eq!(parse_route(me, Some("76561198000000002/reviews")), (Page::ProfileReviews(76561198000000002), None));
        assert_eq!(parse_route(me, Some("76561198000000002/groups")), (Page::ProfileGroups(76561198000000002), None));
    }

    #[test]
    fn strips_basic_html_markup_cleanly() {
        assert_eq!(plain_markup("Hello <b>world</b><br>Line 2 &amp; more"), "Hello world\nLine 2 & more");
    }

    #[test]
    fn achievement_percentages_and_progress_are_bounded_to_0_to_100() {
        assert_eq!(achievement_unlock_pct(0, 0), 0);
        assert_eq!(achievement_unlock_pct(5, 10), 50);
        assert_eq!(achievement_unlock_pct(55, 50), 100);
        assert_eq!(achievement_unlock_pct(u32::MAX, u32::MAX), 100);
        assert_eq!(achievement_unlock_pct(u32::MAX, 10), 100);

        assert_eq!(achievement_progress_ratio(0, 0), 0.0);
        assert!((achievement_progress_ratio(3, 4) - 0.75).abs() < 1e-6);
        assert_eq!(achievement_progress_ratio(99, 10), 1.0);

        assert_eq!(clamp_achievement_percent(f32::NAN), 0.0);
        assert_eq!(clamp_achievement_percent(f32::NEG_INFINITY), 0.0);
        assert_eq!(clamp_achievement_percent(f32::INFINITY), 0.0);
        assert_eq!(clamp_achievement_percent(-12.5), 0.0);
        assert_eq!(clamp_achievement_percent(142.0), 100.0);
        assert!((clamp_achievement_percent(37.5) - 37.5).abs() < 1e-6);

        assert_eq!(safe_unit_progress(f32::NAN), 0.0);
        assert_eq!(safe_unit_progress(f32::INFINITY), 0.0);
        assert_eq!(safe_unit_progress(-0.25), 0.0);
        assert_eq!(safe_unit_progress(1.75), 1.0);

        let mut state = client::State::default();
        assert_eq!(summarize_achievements(&state), None);
        // Zero-total games are ignored, and per-game overflow is clamped before summing.
        state.achievements.insert(10, (5, 0));
        state.achievements.insert(20, (15, 10));
        state.achievements.insert(30, (5, 10));
        let summary = summarize_achievements(&state).expect("summary should exist");
        assert_eq!(summary, ProfileAchievementSummary { games: 2, unlocked: 15, total: 20, pct: 75 });
    }

    #[test]
    fn hidden_achievements_mask_locked_details_and_reveal_when_unlocked() {
        let locked_hidden = model::Achievement {
            name: "Secret Boss".into(),
            description: "Defeat the hidden final boss.".into(),
            hidden: true,
            unlocked: false,
            global_percent: 185.0,
            ..Default::default()
        };
        let masked = format_achievement_label(&locked_hidden);
        assert!(masked.hidden);
        assert_eq!(masked.title, t!("Hidden achievement"));
        assert_eq!(masked.description, t!("Hidden until you unlock it"));
        assert_eq!(masked.rarity_pct, 100.0);

        let unlocked_hidden = model::Achievement {
            unlocked: true,
            global_percent: f32::NAN,
            ..locked_hidden
        };
        let revealed = format_achievement_label(&unlocked_hidden);
        assert!(!revealed.hidden);
        assert_eq!(revealed.title, "Secret Boss");
        assert_eq!(revealed.description, "Defeat the hidden final boss.");
        assert_eq!(revealed.rarity_pct, 0.0);

        let blank_public = model::Achievement {
            name: "   ".into(),
            description: "  Complete stage 1  ".into(),
            hidden: false,
            unlocked: false,
            global_percent: -4.0,
            ..Default::default()
        };
        let public_label = format_achievement_label(&blank_public);
        assert!(!public_label.hidden);
        assert_eq!(public_label.title, t!("Achievements"));
        assert_eq!(public_label.description, "Complete stage 1");
        assert_eq!(public_label.rarity_pct, 0.0);
    }

    #[test]
    fn m37a_native_review_pages_keep_terminal_results_until_retirement() {
        let (viewer, subject, other) = (11, 22, 33);
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let client = client::Client::from_sender(tx);
        let mut state = client::State::default();
        let mut profile = ProfileState::default();
        let apply = |state: &mut client::State, profile: &mut ProfileState, event: &Event| {
            state.apply(event);
            profile.on_event(event, &client, viewer, &mut Vec::new());
        };
        apply(&mut state, &mut profile, &Event::LoggedIn { steam_id: viewer, account: "fixture".into() });
        apply(&mut state, &mut profile, &Event::LaunchEpoch { owner: viewer, epoch: 7 });
        apply(&mut state, &mut profile, &Event::Link(client::Link::Online));
        for result in [Ok(model::UserReviews { total: 1, ..Default::default() }), Err("private".into())] {
            for _ in 0..3 { profile.request_review_page(&state, &client, subject, 1); }
            assert!(matches!(rx.try_recv(), Ok(Command::LoadReviews { steam_id, page: 1 }) if steam_id == subject));
            assert!(rx.try_recv().is_err());
            let (_connection, started, terminal) =
                client.test_profile_review_receipts(&state, subject, 1, result.clone()).unwrap();
            apply(&mut state, &mut profile, &started);
            apply(&mut state, &mut profile, &terminal);
            assert!(!profile.lists_requested.contains(&(subject, 2, 1)));
            for _ in 0..3 { profile.request_review_page(&state, &client, subject, 1); }
            assert_eq!(state.reviews.get(&(subject, 1)), Some(&result));
            assert!(rx.try_recv().is_err());
            for (id, page) in [(subject, 2), (other, 1)] {
                profile.request_review_page(&state, &client, id, page);
                profile.request_review_page(&state, &client, subject, 1);
                assert!(matches!(rx.try_recv(), Ok(Command::LoadReviews { steam_id, page: p }) if (steam_id, p) == (id, page)));
                assert!(rx.try_recv().is_err());
            }
            apply(&mut state, &mut profile, &Event::Link(client::Link::Offline));
            profile.request_review_page(&state, &client, subject, 1);
            assert!(rx.try_recv().is_err());
            apply(&mut state, &mut profile, &Event::Link(client::Link::Online));
            apply(&mut state, &mut profile, &terminal);
            assert!(!state.reviews.contains_key(&(subject, 1)));
        }
    }

    #[test]
    fn missing_and_offline_profile_stats_degrade_cleanly_and_retry_on_reconnect() {
        let me = 76561198000000010;
        let friend = 76561198000000020;

        let mut state = client::State::default();
        assert_eq!(profile_display_name(&state, 0), t!("Unknown"));
        assert_eq!(offline_status_label(&state), t!("You're offline"));

        state.apply(&Event::LoggedIn { steam_id: me, account: "handheld".into() });
        state.persona_name = "   ".into();
        assert_eq!(profile_display_name(&state, me), t!("Friend {id}", id = me));

        state.apply(&Event::Link(client::Link::Reconnecting { attempt: 1, retry_in: 5 }));
        assert!(!can_fetch(&state));
        assert_eq!(offline_status_label(&state), t!("Reconnecting…"));

        state.apply(&Event::Link(client::Link::Offline));
        assert_eq!(offline_status_label(&state), t!("You're offline"));

        let mut local = local::LocalState::default();
        local.accounts.push(model::LocalAccount {
            steam_id: me,
            account_name: "handheld".into(),
            persona_name: "Player".into(),
            most_recent: true,
            last_login: None,
        });
        local.games.push(model::InstalledGame {
            app_id: 620,
            name: "Portal 2".into(),
            install_dir: Default::default(),
            library: Default::default(),
            size_on_disk: 0,
            last_updated: None,
            last_update_bytes: None,
            last_played: Some(1_700_000_000),
            playtime_minutes: Some(120),
            state: model::InstallState::Installed,
        });

        match resolve_profile_games(&state, &local, me, true) {
            ProfileGamesData::Loaded(games) => {
                assert_eq!(games.len(), 1);
                assert_eq!(games[0].app_id, 620);
                assert_eq!(games[0].playtime_minutes, 120);
            }
            _ => panic!("offline own profile should fall back to local installed games"),
        }
        assert!(matches!(resolve_profile_games(&state, &local, friend, false), ProfileGamesData::Offline));

        state.apply(&Event::Link(client::Link::Online));
        assert!(can_fetch(&state));
        assert!(matches!(resolve_profile_games(&state, &local, friend, false), ProfileGamesData::Loading));

        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let client = client::Client::from_sender(tx);
        let mut prof = ProfileState::default();
        prof.requested.insert(friend);
        prof.games_requested.insert(friend);
        prof.lists_requested.insert((friend, 2, 1));
        prof.showcase_requested.insert(friend);
        prof.social_requested.insert(friend);
        prof.edit.badges_asked = Some((me, 1));
        prof.edit.asked_locations.insert((None, None));
        let mut actions = Vec::new();
        prof.on_event(&Event::Link(client::Link::Online), &client, me, &mut actions);
        assert!(prof.requested.is_empty());
        assert!(prof.games_requested.is_empty());
        assert!(prof.lists_requested.is_empty());
        assert!(prof.showcase_requested.is_empty());
        assert!(prof.social_requested.is_empty());
        assert_eq!(prof.edit.badges_asked, None);
        assert!(prof.edit.asked_locations.is_empty());
    }

    #[test]
    fn n06_profile_pagination_and_comment_guard_preserve_focus_across_offline_and_switch() {
        assert_eq!(profile_friend_columns(600.0, 1.0), 2);
        assert_eq!(profile_friend_columns(600.0, 1.5), 1);
        assert_eq!(comment_composer_layout(440.0, 165.0, 1.5), (440.0, true));
        assert_eq!(comment_composer_layout(700.0, 165.0, 1.5), (511.0, false));
        let mut profile = ProfileState::default();
        profile.bind_comment_scope(11, 42);
        profile.comment_draft = "fixture".into();
        profile.comment_open = true;
        assert_eq!(evaluate_comment_post(false, &profile.comment_draft), CommentPostGuard::Offline);
        profile.bind_comment_scope(11, 42);
        assert_eq!(profile.comment_draft, "fixture");
        assert!(profile.comment_open);
        profile.bind_comment_scope(12, 42);
        assert!(profile.comment_draft.is_empty() && !profile.comment_open);
        assert_eq!(evaluate_comment_post(true, "\u{2060}\t"), CommentPostGuard::EmptyDraft);
        let me = 76561198000000001;
        let mut bp = BigPicture::default();
        bp.open(Page::Profile(me), 1.0);
        let games_link = Id::unique(("bp-prof-link", me, "games"));
        set_focus(&mut bp, games_link);
        assert_eq!(bp.focus.current, Some(games_link));
        assert_eq!(bp.preferred, Some(games_link));
        assert!(bp.focus.moved);
        assert!(!bp.focus.by_pointer);

        bp.open(Page::ProfileGames(me), 2.0);
        assert_eq!(bp.page(), Page::ProfileGames(me));
        bp.back(3.0);
        assert_eq!(bp.page(), Page::Profile(me));
        assert_eq!(bp.focus.current, Some(games_link));

        let edit_btn = Id::unique(("bp-prof-edit", me));
        set_focus(&mut bp, edit_btn);
        bp.open(Page::ProfileEdit, 4.0);
        assert_eq!(bp.page(), Page::ProfileEdit);
        bp.back(5.0);
        assert_eq!(bp.page(), Page::Profile(me));
        assert_eq!(bp.focus.current, Some(edit_btn));

        let prev = Id::unique("prev");
        let next = Id::unique("next");
        let fallback = Id::unique("fallback");
        assert_eq!(boundary_pagination_focus(prev, next, fallback, 2, 3, true), prev);
        assert_eq!(boundary_pagination_focus(prev, next, fallback, 1, 3, true), next);
        assert_eq!(boundary_pagination_focus(prev, next, fallback, 2, 3, false), next);
        assert_eq!(boundary_pagination_focus(prev, next, fallback, 3, 3, false), prev);
        assert_eq!(boundary_pagination_focus(prev, next, fallback, 1, 1, true), fallback);
        assert_eq!(boundary_pagination_focus(prev, next, fallback, 1, 1, false), fallback);
    }

    #[test]
    fn steam_skin_profile_presence_colors_and_skin_detection() {
        let theme = Theme::default();
        let in_game = model::Persona {
            steam_id: 1,
            state: model::PersonaState::Online,
            game_app_id: Some(440),
            ..Default::default()
        };
        let online = model::Persona {
            steam_id: 2,
            state: model::PersonaState::Online,
            ..Default::default()
        };
        let offline = model::Persona {
            steam_id: 3,
            state: model::PersonaState::Offline,
            ..Default::default()
        };
        assert_eq!(profile_presence_color(&in_game, &theme, true), STEAM_FRIEND_IN_GAME);
        assert_eq!(profile_presence_color(&online, &theme, true), STEAM_FRIEND_ONLINE);
        assert_eq!(profile_presence_color(&offline, &theme, true), STEAM_FRIEND_OFFLINE);
        assert_eq!(profile_presence_color(&in_game, &theme, false), crate::shell::status_color(&theme, &in_game));
        assert_eq!(profile_presence_color(&online, &theme, false), crate::shell::status_color(&theme, &online));
        assert_eq!(profile_presence_color(&offline, &theme, false), crate::shell::status_color(&theme, &offline));

        let ctx = egui::Context::default();
        assert!(is_steam_skin(&ctx));
        crate::bigpicture::steam_skin_switch::publish_active_skin(
            &ctx, crate::bigpicture::steam_skin_switch::ActiveSkin::AuroraDefault,
        );
        assert!(!is_steam_skin(&ctx));
        ctx.data_mut(|d| {
            d.insert_temp(
                egui::Id::unique("aurora_active_skin"),
                crate::bigpicture::steam_skin_switch::ActiveSkin::SteamGameMode,
            );
        });
        assert!(is_steam_skin(&ctx));
    }

    #[test]
    fn empty_comment_guard_and_badge_dead_click_emit_clear_feedback() {
        let state = client::State::default();
        assert_eq!(evaluate_comment_post(false, "hello"), CommentPostGuard::Offline);
        assert_eq!(comment_guard_feedback(CommentPostGuard::Offline, &state), Some(offline_status_label(&state)));
        assert_eq!(evaluate_comment_post(true, ""), CommentPostGuard::EmptyDraft);
        assert_eq!(evaluate_comment_post(true, "   \t\n "), CommentPostGuard::EmptyDraft);
        assert_eq!(comment_guard_feedback(CommentPostGuard::EmptyDraft, &state), Some(t!("Write a comment before posting")));
        let too_long = "a".repeat(1001);
        assert_eq!(evaluate_comment_post(true, &too_long), CommentPostGuard::TooLong);
        assert_eq!(comment_guard_feedback(CommentPostGuard::TooLong, &state), Some(t!("Comment must be 1000 characters or fewer")));
        assert_eq!(evaluate_comment_post(true, "Nice profile!"), CommentPostGuard::Ready);
        assert_eq!(comment_guard_feedback(CommentPostGuard::Ready, &state), None);

        // open_badge with no card set and empty URL emits a toast instead of a silent dead click.
        let mut bp = BigPicture::default();
        let mut actions = Vec::new();
        let badge = model::Badge {
            title: "Years of Service".into(),
            detail: "500 XP".into(),
            unlocked: String::new(),
            icon: None,
            url: String::new(),
        };
        open_badge(&mut bp, &egui::Context::default(), 1, &badge, 1.0, &mut actions);
        assert_eq!(actions.len(), 1);
        assert!(matches!(&actions[0], Action::Toast(msg) if msg.contains("Years of Service")));

        actions.clear();
        let empty = model::Badge { title: String::new(), detail: String::new(), ..badge };
        open_badge(&mut bp, &egui::Context::default(), 1, &empty, 1.0, &mut actions);
        assert!(matches!(actions.as_slice(), [Action::Toast(msg)] if msg == t!("No additional badge details available")));
    }

    #[test]
    fn sh5_profile_focus_ring_suppressed_in_steam_skin_and_preserved_in_aurora_default() {
        use super::super::steam_skin::SpPalette;
        let screen = Rect::from_min_max(pos2(0.0, 0.0), pos2(800.0, 400.0));
        let card = Rect::from_min_size(pos2(40.0, 40.0), vec2(260.0, 88.0));
        let theme = Theme::default();
        let id = Id::unique("sh5-profile-focus-test");

        let measure = |steam_skin: bool, clip: Option<Rect>, paint_ring: bool| -> (usize, bool) {
            let ctx = egui::Context::default();
            let mut textures = crate::test_textures::FrameTextures::default();
            let mut bp = BigPicture::default();
            bp.focus.current = Some(id);
            let mut out = ctx.run_ui(
                egui::RawInput { screen_rect: Some(screen), ..Default::default() },
                |ui| {
                    bp.focus.begin(ui, None, false);
                    let hit = bp.focus.item(ui, id, card, clip.unwrap_or(screen), Place::Page);
                    assert!(hit.focused);
                    apply_profile_focus_ring(&mut bp, ui, card, 12.0, clip, steam_skin, 1.0);
                    if paint_ring {
                        bp.focus.paint_ring(ui, &theme, 1.0, 4.0, screen);
                    }
                },
            );
            textures.with_frame(&mut out, |_, out| {
                let strokes = out.shapes.iter().filter(|s| matches!(&s.shape, egui::Shape::Rect(r) if r.stroke.width > 0.0)).count();
                let has_white_stroke = out.shapes.iter().any(|s| matches!(&s.shape, egui::Shape::Rect(r) if r.stroke.color == SpPalette::FOCUS_BG && r.stroke.width >= 1.5));
                (strokes, has_white_stroke)
            })
        };

        for clip in [None, Some(screen)] {
            let (steam_wo, steam_white) = measure(true, clip, false);
            let (steam_w, _) = measure(true, clip, true);
            assert_eq!(steam_w - steam_wo, 0, "SteamGameMode profile focus must suppress cyan ring_around");
            assert!(steam_white, "SteamGameMode profile focus must paint crisp #FFFFFF inside stroke");

            let (aurora_wo, _) = measure(false, clip, false);
            let (aurora_w, _) = measure(false, clip, true);
            assert!(aurora_w > aurora_wo, "AuroraDefault profile focus must preserve focus.ring_around");
        }
    }

    #[test]
    fn w95_profile_button_uses_zoo_flat_inversion_in_steam_skin_and_preserves_aurora_pill() {
        assert_eq!(profile_button_height(1.0, true), paint::MIN_HIT_TARGET_PX);
        assert_eq!(profile_button_height(1.0, false), 72.0);
        assert_eq!(surface_radius(14.0, true, 1.0), 2.0);
        assert_eq!(surface_radius(14.0, false, 1.0), 14.0);

        let screen = Rect::from_min_max(pos2(0.0, 0.0), pos2(640.0, 240.0));
        let theme = Theme::daylight();
        let id = Id::unique("w95-profile-btn-test");

        let measure = |steam_skin: bool| -> (Rect, usize, bool) {
            let ctx = egui::Context::default();
            let mut textures = crate::test_textures::FrameTextures::default();
            if !steam_skin {
                crate::bigpicture::steam_skin_switch::publish_active_skin(
                    &ctx, crate::bigpicture::steam_skin_switch::ActiveSkin::AuroraDefault,
                );
            }
            let mut bp = BigPicture::default();
            bp.focus.current = Some(id);
            let mut btn_rect = Rect::ZERO;
            let mut out = ctx.run_ui(
                egui::RawInput { screen_rect: Some(screen), ..Default::default() },
                |ui| {
                    bp.focus.begin(ui, None, false);
                    let w = profile_button_width(ui, Some(icons::NOTE), "Edit profile", 1.0, steam_skin);
                    let h = profile_button_height(1.0, steam_skin);
                    btn_rect = Rect::from_min_size(pos2(24.0, 40.0), vec2(w, h));
                    if steam_skin {
                        let hit = zoo::zoo_focus_button(
                            ui,
                            &mut bp.focus,
                            id,
                            btn_rect,
                            screen,
                            Some(icons::NOTE),
                            "Edit profile",
                            zoo::ZooButtonState::PrimaryBlue,
                            false,
                            true,
                            1.0,
                        );
                        assert!(hit.focused);
                    } else {
                        let hit = bp.focus.item(ui, id, btn_rect, screen, Place::Page);
                        let shown = paint::pill(ui, &theme, btn_rect, Some(icons::NOTE), "Edit profile", Kind::Primary, &hit, 1.0, None);
                        if hit.focused {
                            bp.focus.ring_around(shown, shown.height() / 2.0);
                        }
                    }
                    bp.focus.paint_ring(ui, &theme, 1.0, 4.0, screen);
                },
            );
            textures.with_frame(&mut out, |_, out| {
                let strokes = out.shapes.iter().filter(|s| matches!(&s.shape, egui::Shape::Rect(r) if r.stroke.width > 0.0)).count();
                let has_white_fill = out.shapes.iter().any(|s| matches!(&s.shape, egui::Shape::Rect(r) if r.fill == SpPalette::FOCUS_BG));
                (btn_rect, strokes, has_white_fill)
            })
        };

        let (steam_rect, steam_strokes, steam_white) = measure(true);
        assert_eq!(steam_rect.height(), paint::MIN_HIT_TARGET_PX);
        assert_eq!(steam_strokes, 0, "SteamGameMode profile_button must suppress outer focus ring");
        assert!(steam_white, "SteamGameMode focused profile_button must use SpPalette::FOCUS_BG white inversion");

        let (aurora_rect, aurora_strokes, _) = measure(false);
        assert_eq!(aurora_rect.height(), 72.0);
        assert!(aurora_strokes > 0, "AuroraDefault button must preserve outer focus ring");
    }

    #[test]
    fn avatar_editor_large_inventory_and_late_picker() {
        use std::path::PathBuf;
        use std::sync::mpsc;

        // 1. Large synthetic inventory: 5,000 animated avatars + 5,000 frames.
        let make_items = |prefix: &str, count: usize| -> Vec<ProfileItemChoice> {
            (1..=count)
                .map(|i| ProfileItemChoice {
                    id: i as u64,
                    name: format!("{prefix} #{i}"),
                    image: format!("fixture://{prefix}/{i}.png"),
                    app_id: 0,
                    large: String::new(),
                    movie: String::new(),
                    app_name: String::new(),
                })
                .collect()
        };
        let draft = ProfileEdit {
            animated_avatars: make_items("anim", 5_000),
            frames: make_items("frame", 5_000),
            equipped: [0, 0, 42, 7],
            ..Default::default()
        };
        let mut bp = BigPicture::default();
        bp.profile.edit.draft = Some(draft.clone());
        bp.profile.edit.base = Some(draft);
        let anim_ptr = bp.profile.edit.draft.as_ref().unwrap().animated_avatars.as_ptr();
        let frame_ptr = bp.profile.edit.draft.as_ref().unwrap().frames.as_ptr();
        let base_ptr = bp.profile.edit.base.as_ref().unwrap().animated_avatars.as_ptr();

        // Moving draft out & borrowing base never deep-copies the catalog Vecs.
        {
            let mut d = bp.profile.edit.draft.take().unwrap();
            let o = bp.profile.edit.base.as_ref().map(|b| b.equipped).unwrap_or_default();
            assert_eq!(o[2], 42);
            d.equipped[3] = 99;
            bp.profile.edit.draft = Some(d);
        }
        assert_eq!(bp.profile.edit.draft.as_ref().unwrap().animated_avatars.as_ptr(), anim_ptr);
        assert_eq!(bp.profile.edit.draft.as_ref().unwrap().frames.as_ptr(), frame_ptr);
        assert_eq!(bp.profile.edit.base.as_ref().unwrap().animated_avatars.as_ptr(), base_ptr);

        // Collapsed section only enumerates 1 row (cols items); expanded only visits visible + boundary + focused rows.
        let cols = 6usize;
        let total_entries = bp.profile.edit.draft.as_ref().unwrap().animated_avatars.len() + 1;
        let collapsed_rows = total_entries.min(cols).div_ceil(cols);
        assert_eq!(collapsed_rows, 1);

        let expanded_rows = total_entries.div_ceil(cols);
        let row_step = 152.0f32;
        let clip = Rect::from_min_max(pos2(0.0, 0.0), pos2(1280.0, 720.0));
        let grid_top = -300.0 * row_step; // Scrolled to row ~300
        let mut ranges = edit_item_row_ranges(expanded_rows, grid_top, row_step, clip, Some(302));
        ranges.sort_unstable_by_key(|r| r.start);
        let mut visited_rows = Vec::new();
        let mut next_row = 0usize;
        for range in ranges {
            let start = range.start.max(next_row);
            for r in start..range.end {
                visited_rows.push(r);
            }
            next_row = next_row.max(range.end);
        }
        assert!(visited_rows.len() <= 16, "expanded grid must process visible window only, visited {}", visited_rows.len());
        assert!(visited_rows.contains(&0), "first row kept for D-pad entry from above");
        assert!(visited_rows.contains(&302), "focused row kept");
        assert!(visited_rows.contains(&(expanded_rows - 1)), "last row kept for D-pad entry from below");

        // 2. Delayed portal lifecycle: non-blocking, page-switchable, bound to owner/session/page.
        let (cmd_tx, _cmd_rx) = tokio::sync::mpsc::unbounded_channel();
        let client = client::Client::from_sender(cmd_tx);
        let mut state = client::State::default();
        state.apply(&Event::LoggedIn { steam_id: 100, account: "acct-one".into() });
        state.apply(&Event::LaunchEpoch { owner: 100, epoch: 1 });
        state.apply(&Event::Link(client::Link::Online));
        let mut actions = Vec::new();
        let mut uploads: Vec<PathBuf> = Vec::new();

        // Case A: Page switch while picker is open -> zero upload on late portal reply.
        bp.page_focus_epoch = 10;
        let scope_a = AvatarPickerScope::current(&state, bp.page_focus_epoch, bp.profile.edit.avatar_picker_epoch).unwrap();
        let (tx_a, rx_a) = mpsc::sync_channel(1);
        assert!(bp.profile.edit.avatar_picker.start_with(scope_a, 1, rx_a));
        assert!(bp.profile.edit.avatar_picker.pending());
        // User can navigate away immediately while portal is pending.
        bp.profile.on_open_page(&Page::Profile(100));
        assert!(!bp.profile.edit.avatar_picker.pending());
        let _ = tx_a.send(Some(PathBuf::from("synthetic/late-page-switch.png")));
        bp.page_focus_epoch = 11;
        let scope_after_nav = AvatarPickerScope::current(&state, bp.page_focus_epoch, bp.profile.edit.avatar_picker_epoch);
        if let Some(p) = bp.profile.edit.avatar_picker.poll(scope_after_nav, 3) {
            uploads.push(p);
        }
        assert!(uploads.is_empty(), "late picker after page switch must emit zero uploads");

        // Case B: Portal cancel (None) -> zero upload.
        let scope_b = AvatarPickerScope::current(&state, bp.page_focus_epoch, bp.profile.edit.avatar_picker_epoch).unwrap();
        let (tx_b, rx_b) = mpsc::sync_channel(1);
        assert!(bp.profile.edit.avatar_picker.start_with(scope_b, 10, rx_b));
        assert_eq!(bp.profile.edit.avatar_picker.poll(Some(scope_b), 11), None);
        tx_b.send(None).unwrap();
        if let Some(p) = bp.profile.edit.avatar_picker.poll(Some(scope_b), 12) {
            uploads.push(p);
        }
        assert!(!bp.profile.edit.avatar_picker.pending());
        assert!(uploads.is_empty(), "cancelled picker must emit zero uploads");

        // Case C: Account switch while picker is open -> zero upload on late portal reply.
        let scope_c = AvatarPickerScope::current(&state, bp.page_focus_epoch, bp.profile.edit.avatar_picker_epoch).unwrap();
        let (tx_c, rx_c) = mpsc::sync_channel(1);
        assert!(bp.profile.edit.avatar_picker.start_with(scope_c, 20, rx_c));
        let login_two = Event::LoggedIn { steam_id: 200, account: "acct-two".into() };
        state.apply(&login_two);
        state.apply(&Event::LaunchEpoch { owner: 200, epoch: 2 });
        state.apply(&Event::Link(client::Link::Online));
        bp.profile.on_event(&login_two, &client, 200, &mut actions);
        let _ = tx_c.send(Some(PathBuf::from("synthetic/wrong-account.png")));
        let scope_two = AvatarPickerScope::current(&state, bp.page_focus_epoch, bp.profile.edit.avatar_picker_epoch);
        if let Some(p) = bp.profile.edit.avatar_picker.poll(scope_two, 21) {
            uploads.push(p);
        }
        assert!(uploads.is_empty(), "account switch must emit zero uploads");

        // Case D: Same page, same account, same session -> delayed confirm emits exactly one upload.
        let scope_d = AvatarPickerScope::current(&state, bp.page_focus_epoch, bp.profile.edit.avatar_picker_epoch).unwrap();
        let (tx_d, rx_d) = mpsc::sync_channel(1);
        assert!(bp.profile.edit.avatar_picker.start_with(scope_d, 30, rx_d));
        assert_eq!(bp.profile.edit.avatar_picker.poll(Some(scope_d), 31), None);
        assert!(bp.profile.edit.avatar_picker.pending());
        tx_d.send(Some(PathBuf::from("synthetic/confirmed-avatar.png"))).unwrap();
        if let Some(path) = bp.profile.edit.avatar_picker.poll(Some(scope_d), 32) {
            let cmd = Command::UploadAvatar { path: path.clone() };
            bp.profile.edit.batch.begin(&state, std::slice::from_ref(&cmd), vec![]).unwrap();
            uploads.push(path);
        }
        assert!(!bp.profile.edit.avatar_picker.pending());
        assert_eq!(bp.profile.edit.avatar_picker.poll(Some(scope_d), 33), None);
        assert_eq!(uploads, vec![PathBuf::from("synthetic/confirmed-avatar.png")]);
    }
}

#[cfg(test)]
mod odin_profile_link_tests {
    use super::*;

    #[test]
    fn blocked_profile_link_copies_only_safe_url_and_never_opens() {
        let url = "https://store.steampowered.com/points/shop";
        let mut copied = None;
        let action = profile_link_feedback(url, true, |_| panic!("browser opened"), |s| copied = Some(s));
        assert_eq!(copied.as_deref(), Some(url));
        assert!(matches!(action, Some(Action::Toast(_))));
        for bad in ["file:///bad", "https://user:pw@example.org/"] {
            assert!(profile_link_feedback(bad, true, |_| panic!("opened"), |_| panic!("copied")).is_some());
        }
        assert!(profile_link_feedback(url, false, |s| s == url, |_| panic!("copied")).is_none());
    }
}
