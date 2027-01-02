//! Edit your profile in the app, like Steam's Edit Profile pages: name,
//! real name, custom URL, location and summary; avatar (upload, animated
//! avatars, frames); profile and mini profile backgrounds; theme; featured
//! badge; and privacy settings.
//!
//! Adapted from upstream SteamInRust PR #74 / #101 by madonchik123.
//! Item, theme and badge choices are previewed first and sent to Steam with
//! Save; Cancel puts back what Steam has. Privacy settings save as you change them.

use super::themes::{self, SteamTheme};
use super::{Profile, panel};
use client::Command;
use egui::{Align, Align2, Color32, CornerRadius, Layout, Rect, Sense, Stroke, Ui, pos2, vec2};
use extensions::Ctx;
use i18n::t;
use model::{ProfileEdit, ProfileItemChoice, ProfilePrivacy, ProfileSave, art};
use ui::widgets::EditMenu;
use ui::{Theme, icons, widgets as w};

#[derive(Clone, Copy, PartialEq, Eq, Default, Debug)]
pub(super) enum Section {
    #[default]
    General,
    Avatar,
    Background,
    MiniProfile,
    Theme,
    Badge,
    Privacy,
}

impl Section {
    pub fn from_arg(s: &str) -> Section {
        match s {
            "avatar" => Section::Avatar,
            "background" => Section::Background,
            "miniprofile" => Section::MiniProfile,
            "theme" => Section::Theme,
            "badge" | "favoritebadge" => Section::Badge,
            "privacy" | "settings" => Section::Privacy,
            _ => Section::General,
        }
    }
}

#[derive(Default)]
pub(super) struct EditState {
    pub section: Section,
    /// What's being edited (a copy of Steam's values until saved).
    draft: Option<ProfileEdit>,
    base: Option<ProfileEdit>,
    /// Whether Steam's current values have been asked for.
    asked: bool,
    /// Waiting for a fresh `ProfileEdit` after saving so stale state isn't re-cloned.
    reloading: bool,
    batch: SaveBatch,
    general: GeneralFlight,
    privacy: PrivacyFlight,
    /// Location lists asked for.
    asked_locations: std::collections::HashSet<(Option<String>, Option<String>)>,
    /// Filter text for background / mini-profile lists.
    filter: String,
    /// "See all" toggled on animated avatars and avatar frames.
    see_all: [bool; 2],
    badge_request: BadgeRequest,
    /// Non-blocking native avatar image picker bound to owner/session/page.
    avatar_picker: AvatarPicker,
    picker_epoch: u64,
}

impl EditState {
    fn saving(&self) -> bool {
        self.batch.active() || self.reloading || self.privacy.pending()
    }

    fn cancel_avatar_picker(&mut self) {
        if self.avatar_picker.pending() {
            self.avatar_picker.cancel();
            self.picker_epoch = self.picker_epoch.wrapping_add(1);
        }
    }
}

/// Binding ticket for an asynchronous native avatar file picker.
/// A late portal reply is accepted only for the exact owner, login epoch,
/// page instance, and avatar-editor visit that launched it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct AvatarPickerScope {
    pub owner: model::SteamId,
    pub epoch: u64,
    pub page_epoch: u64,
    pub edit_epoch: u64,
}

impl AvatarPickerScope {
    pub(crate) fn current(state: &client::State, page_epoch: u64, edit_epoch: u64) -> Option<Self> {
        (state.online() && state.phase == client::state::Phase::LoggedIn && state.steam_id != 0)
            .then_some(Self { owner: state.steam_id, epoch: state.launch_epoch, page_epoch, edit_epoch })
    }
}

/// Non-blocking avatar file picker shared by desktop and Big Picture editors.
#[derive(Default)]
pub(crate) struct AvatarPicker {
    scope: Option<AvatarPickerScope>,
    rx: Option<std::sync::mpsc::Receiver<Option<std::path::PathBuf>>>,
    last_frame: Option<u64>,
}

impl AvatarPicker {
    pub(crate) fn pending(&self) -> bool {
        self.rx.is_some()
    }

    pub(crate) fn cancel(&mut self) {
        self.scope = None;
        self.rx = None;
        self.last_frame = None;
    }

    pub(crate) fn start_with(
        &mut self,
        scope: AvatarPickerScope,
        frame_nr: u64,
        rx: std::sync::mpsc::Receiver<Option<std::path::PathBuf>>,
    ) -> bool {
        if self.rx.is_some() {
            return false;
        }
        self.scope = Some(scope);
        self.rx = Some(rx);
        self.last_frame = Some(frame_nr);
        true
    }

    pub(crate) fn open_native(
        &mut self,
        scope: AvatarPickerScope,
        frame_nr: u64,
        filter_label: String,
        egui_ctx: egui::Context,
    ) -> bool {
        if self.rx.is_some() {
            return false;
        }
        let (tx, rx) = std::sync::mpsc::sync_channel(1);
        if std::thread::Builder::new()
            .name("avatar-picker".into())
            .spawn(move || {
                let path = rfd::FileDialog::new()
                    .add_filter(filter_label, &["jpg", "jpeg", "png"])
                    .pick_file();
                let _ = tx.send(path);
                egui_ctx.request_repaint();
            })
            .is_err()
        {
            return false;
        }
        self.start_with(scope, frame_nr, rx)
    }

    pub(crate) fn poll(
        &mut self,
        current_scope: Option<AvatarPickerScope>,
        frame_nr: u64,
    ) -> Option<std::path::PathBuf> {
        let expected = self.scope?;
        let continuous = self
            .last_frame
            .is_some_and(|prev| frame_nr.checked_sub(prev).is_some_and(|gap| gap <= 1));
        if !continuous || current_scope != Some(expected) {
            self.cancel();
            return None;
        }
        self.last_frame = Some(frame_nr);
        let rx = self.rx.as_ref()?;
        match rx.try_recv() {
            Ok(Some(path)) => {
                self.cancel();
                Some(path)
            }
            Ok(None) | Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                self.cancel();
                None
            }
            Err(std::sync::mpsc::TryRecvError::Empty) => None,
        }
    }
}

#[derive(Default)]
struct BadgeRequest(Option<model::SteamId>);

impl BadgeRequest {
    fn pending(&self, owner: model::SteamId) -> bool { self.0 == Some(owner) }

    fn start(&mut self, online: bool, owner: model::SteamId) -> Option<Command> {
        if !online || owner == 0 || self.pending(owner) { return None; }
        self.0 = Some(owner);
        Some(Command::LoadBadges { steam_id: owner })
    }

    fn observe(&mut self, event: &client::Event) {
        match event {
            client::Event::LoggedIn { .. }
            | client::Event::Link(client::Link::Offline | client::Link::Reconnecting { .. }) => self.0 = None,
            client::Event::Badges { steam_id, .. } if self.pending(*steam_id) => self.0 = None,
            _ => {}
        }
    }
}

fn lang() -> String {
    i18n::language().steam_name().to_string()
}

/// Only revert the fields sent by save_info. Other sections own their drafts.
pub(crate) fn cancel_general(d: &mut ProfileEdit, base: &ProfileEdit) {
    d.persona_name.clone_from(&base.persona_name);
    d.real_name.clone_from(&base.real_name);
    d.custom_url.clone_from(&base.custom_url);
    d.country.clone_from(&base.country);
    d.state.clone_from(&base.state);
    d.city.clone_from(&base.city);
    d.location_text.clone_from(&base.location_text);
    d.summary.clone_from(&base.summary);
    d.hide_awards = base.hide_awards;
}

/// Both editors receive the same snapshots. Carry over only locally edited
/// fields, never another section's stale privacy or the old item catalog.
pub(crate) fn refresh_draft(base: &mut Option<ProfileEdit>, draft: &mut Option<ProfileEdit>, fresh: &ProfileEdit) {
    let mut next = fresh.clone();
    if let (Some(old), Some(d)) = (base.as_ref(), draft.as_ref()) {
        if d.persona_name != old.persona_name { next.persona_name.clone_from(&d.persona_name); }
        if d.real_name != old.real_name { next.real_name.clone_from(&d.real_name); }
        if d.custom_url != old.custom_url { next.custom_url.clone_from(&d.custom_url); }
        if d.summary != old.summary { next.summary.clone_from(&d.summary); }
        if d.hide_awards != old.hide_awards { next.hide_awards = d.hide_awards; }
        if (&d.country, &d.state, &d.city) != (&old.country, &old.state, &old.city) {
            next.country.clone_from(&d.country);
            next.state.clone_from(&d.state);
            next.city.clone_from(&d.city);
            next.location_text.clone_from(&d.location_text);
        }
        for k in 0..4 {
            if d.equipped[k] != old.equipped[k] { next.equipped[k] = d.equipped[k]; }
        }
        if d.background_full != old.background_full { next.background_full = d.background_full; }
        if d.theme != old.theme { next.theme.clone_from(&d.theme); }
        if d.favorite_badge != old.favorite_badge { next.favorite_badge = d.favorite_badge; }
    }
    *base = Some(fresh.clone());
    *draft = Some(next);
}

/// Only an explicit restriction of a parent can narrow its children.
/// Painting a row or editing comments must never widen playtime or gifts.
pub(crate) fn restrict_children(before: ProfilePrivacy, p: &mut ProfilePrivacy) {
    if p.profile < before.profile {
        p.games = p.games.min(p.profile);
        p.friends = p.friends.min(p.profile);
        p.inventory = p.inventory.min(p.profile);
    }
    if p.games < before.games { p.playtime = p.playtime.min(p.games); }
    if p.inventory < before.inventory { p.gifts = p.gifts.min(p.inventory); }
}

fn desktop_restrict_children(before: ProfilePrivacy, p: &mut ProfilePrivacy) {
    restrict_children(before, p);
    // Widen only an unchanged child that was already following its nonprivate
    // parent. An explicit private checkbox change in this frame wins as well.
    if (before.games, p.games, before.playtime, p.playtime) == (2, 3, 2, 2) {
        p.playtime = 3;
    }
    if (before.inventory, p.inventory, before.gifts, p.gifts) == (2, 3, 2, 2) {
        p.gifts = 3;
    }
}

pub(crate) fn save_kind(command: &Command) -> ProfileSave {
    match command {
        Command::UploadAvatar { .. } => ProfileSave::Avatar,
        Command::SaveProfileInfo(_) => ProfileSave::Info,
        Command::EquipProfileItem { .. } => ProfileSave::Item,
        Command::SetBackgroundFullScreen { .. } => ProfileSave::BackgroundFlags,
        Command::SetProfileTheme(_) => ProfileSave::Theme,
        Command::SetFavoriteBadge { .. } => ProfileSave::Badge,
        _ => unreachable!("unexpected profile save-bar command"),
    }
}

pub(crate) fn acknowledge(pending: &mut Vec<ProfileSave>, what: ProfileSave) -> bool {
    let Some(i) = pending.iter().position(|kind| *kind == what) else { return false };
    pending.swap_remove(i);
    true
}

/// Both editors consume the same kind-only receipts. Reserve the whole batch
/// before sending anything, including the second step of a background change.
#[derive(Default)]
pub(crate) struct SaveBatch {
    lease: Option<Lease>,
    pending: Vec<ProfileSave>,
    after: Vec<Command>,
    failed: bool,
}

use client::profile_edit::{GeneralOutcome, GeneralTicket, GeneralValues};

#[derive(Default)]
pub(crate) struct GeneralFlight {
    pending: Option<GeneralPending>,
    lease: Option<Lease>,
    // A completed read can arrive before this editor opens its draft.
    seed: Option<(GeneralTicket, GeneralValues)>,
}

struct GeneralPending {
    write: GeneralTicket,
    snapshot: GeneralValues,
    acknowledged: Option<bool>,
    read: Option<GeneralTicket>,
    disconnected: bool,
}

fn general_ticket(scope: (model::SteamId, u64)) -> Option<GeneralTicket> {
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT: AtomicU64 = AtomicU64::new(1);
    let serial = NEXT.fetch_update(Ordering::Relaxed, Ordering::Relaxed, |n| n.checked_add(1)).ok()?;
    Some(GeneralTicket { owner: scope.0, epoch: scope.1, serial })
}

fn same_scope(ticket: GeneralTicket, scope: Option<(model::SteamId, u64)>) -> bool {
    scope == Some((ticket.owner, ticket.epoch)) && ticket.serial != 0
}

impl GeneralFlight {
    pub(crate) fn active(&self) -> bool { self.pending.is_some() }

    pub(crate) fn admitted_base(state: &client::State, base: Option<&ProfileEdit>) -> bool {
        state.account == "demo" || (state.phase == client::state::Phase::LoggedIn
            && base.is_some_and(|e| profile_edit_matches_scope(e,privacy_scope(state))))
    }

    pub(crate) fn shared_busy(state: &client::State) -> bool {
        state.profile_write.load(std::sync::atomic::Ordering::Acquire)
    }

    pub(crate) fn begin(&mut self, state: &client::State, draft: &ProfileEdit) -> Option<Command> {
        if self.active() || draft.persona_name.trim().is_empty() { return None; }
        let write = general_ticket(privacy_scope(state)?)?;
        self.lease = Some(Lease::acquire(state)?);
        let snapshot = GeneralValues::read(draft);
        self.pending = Some(GeneralPending { write, snapshot: snapshot.clone(), acknowledged: None, read: None, disconnected: false });
        Some(Command::SaveGeneralProfile { ticket: write, values: snapshot })
    }

    pub(crate) fn bind(&mut self, scope: Option<(model::SteamId, u64)>) {
        if self.seed.as_ref().is_some_and(|(ticket,_)| !same_scope(*ticket,scope)) { self.seed = None; }
        let Some(p) = self.pending.as_mut() else { return; };
        let Some(scope) = scope else {
            p.disconnected = true; p.read = None; return;
        };
        if scope.0 != p.write.owner { *self = Self::default(); return; }
        if !same_scope(p.write, Some(scope)) || p.disconnected {
            if self.lease.is_none() { *self = Self::default(); return; }
            // Only a fresh GET on the replacement transport is possible.
            // Keep this draft but never call it an ACK of the old write.
            let Some(anchor) = general_ticket(scope) else { return; };
            p.write = anchor; p.read = None; p.disconnected = false;
            p.acknowledged = Some(false);
        }
    }

    pub(crate) fn retry_label(&self) -> &'static str {
        if self.pending.as_ref().is_some_and(|p|p.acknowledged == Some(true)) { t!("Couldn't load your profile settings") }
        else { t!("Could not confirm the write. Check the saved value before trying again.") }
    }

    pub(crate) fn retryable(&self, scope: Option<(model::SteamId, u64)>) -> bool {
        self.lease.is_some() && self.pending.as_ref().is_some_and(|p| !p.disconnected &&
            same_scope(p.write, scope) && p.acknowledged.is_some() && p.read.is_none())
    }

    pub(crate) fn read(&mut self, scope: Option<(model::SteamId, u64)>) -> Option<Command> {
        if !self.retryable(scope) { return None; }
        let attempt = general_ticket(scope?)?;
        let p = self.pending.as_mut()?;
        p.read = Some(attempt);
        Some(Command::ReadGeneralProfile { write: p.write, attempt })
    }

    // The other editor listens to the same receipt but does not send a read,
    // acquire a lease, or mark its independent local edits as submitted.
    pub(crate) fn saved(&mut self, ticket: GeneralTicket, values: &GeneralValues, outcome: &GeneralOutcome,
        scope: Option<(model::SteamId, u64)>, send: impl FnOnce(Command)) -> Option<&'static str> {
        if !same_scope(ticket, scope) { return None; }
        let owner = self.lease.is_some();
        if owner && !self.pending.as_ref().is_some_and(|p| p.write == ticket && p.snapshot == *values
            && !p.disconnected && p.acknowledged.is_none()) { return None; }
        if matches!(outcome, GeneralOutcome::Rejected(_)) {
            if owner { *self = Self::default(); return Some("Steam rejected these changes."); }
            return None;
        }
        let ack = matches!(outcome, GeneralOutcome::Accepted);
        if !owner {
            self.pending = Some(GeneralPending { write: ticket, snapshot: values.clone(), acknowledged: Some(ack), read: None, disconnected: false });
            return None;
        }
        self.pending.as_mut()?.acknowledged = Some(ack);
        if let Some(cmd) = self.read(scope) { send(cmd); }
        Some(if ack { "Changes submitted. Checking the saved profile." }
            else { "Could not confirm the write. Check the saved value before trying again." })
    }

    pub(crate) fn finish(&mut self, write: GeneralTicket, attempt: GeneralTicket, result: &Result<GeneralValues,String>,
        scope: Option<(model::SteamId, u64)>, base: &mut Option<ProfileEdit>, draft: &mut Option<ProfileEdit>) -> Option<&'static str> {
        let owner = self.lease.is_some();
        let p = self.pending.as_mut()?;
        if !same_scope(write, scope) || !same_scope(attempt, scope) || write == attempt || p.write != write
            || p.disconnected || p.acknowledged.is_none() || (owner && p.read != Some(attempt)) { return None; }
        let Ok(fresh) = result else {
            p.read = None;
            return owner.then_some("Could not read back the saved profile. Retry only refreshes the profile.");
        };
        let ack = p.acknowledged == Some(true);
        if let (Some(b), Some(d)) = (base.as_mut(), draft.as_mut()) {
            let old = GeneralValues::read(b);
            let mut local = GeneralValues::read(d);
            macro_rules! merge { ($field:ident) => {
                if (ack && local.$field == p.snapshot.$field) || ((!owner || !ack) && local.$field == old.$field) {
                    local.$field.clone_from(&fresh.$field);
                }
            }; }
            merge!(name); merge!(real); merge!(url); merge!(summary); merge!(hide); merge!(location);
            local.apply(d);
            fresh.apply(b);
        }
        *self = Self::default();
        if draft.is_none() { self.seed = Some((write, fresh.clone())); }
        owner.then_some(if ack { "Profile changes verified." } else { "Profile refreshed. Review your changes before saving." })
    }

    pub(crate) fn seed(&mut self, scope: Option<(model::SteamId,u64)>, base: &mut Option<ProfileEdit>, draft: &mut Option<ProfileEdit>, cached: &ProfileEdit) {
        refresh_draft(base,draft,cached);
        if let Some((ticket, fresh)) = self.seed.take() && same_scope(ticket, scope) {
            if let Some(b) = base { fresh.apply(b); }
            if let Some(d) = draft { fresh.apply(d); }
        }
    }

    // Generic fetches, including an already queued initial read, cannot
    // alter the comparison boundary or satisfy this post-write read.
    pub(crate) fn refresh(&self, base: &mut Option<ProfileEdit>, draft: &mut Option<ProfileEdit>, fresh: &ProfileEdit) {
        let before = self.active().then(|| base.as_ref().zip(draft.as_ref())
            .map(|(b,d)| (GeneralValues::read(b), GeneralValues::read(d)))).flatten();
        refresh_draft(base, draft, fresh);
        if let Some((b,d)) = before {
            if let Some(dest) = base { b.apply(dest); }
            if let Some(dest) = draft { d.apply(dest); }
        }
    }
}

pub(crate) struct Lease(std::sync::Arc<std::sync::atomic::AtomicBool>);

impl Lease {
    pub(crate) fn acquire(state: &client::State) -> Option<Self> {
        use std::sync::atomic::Ordering;
        state.profile_write.compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed)
            .ok().map(|_| Self(state.profile_write.clone()))
    }
}

// Keep a profile privacy write tied to a current authenticated editor.
// Save receipts are kind-only and are not proof of the resulting settings.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum PrivacyPhase {
    #[default]
    NeedsRead,
    Ready,
    Refreshing(std::time::Instant),
    Saving(ProfilePrivacy, std::time::Instant),
    Reading(ProfilePrivacy, std::time::Instant),
}

#[derive(Default)]
struct PrivacyFlight {
    scope: Option<(model::SteamId, u64)>,
    phase: PrivacyPhase,
    lease: Option<Lease>,
}

pub(crate) fn privacy_scope(state: &client::State) -> Option<(model::SteamId, u64)> {
    (state.online() && state.steam_id != 0 && state.launch_epoch != 0 && state.account != "demo")
        .then_some((state.steam_id, state.launch_epoch))
}

pub(crate) use client::profile_edit::complete_privacy;

fn profile_edit_matches_scope(edit: &ProfileEdit, scope: Option<(model::SteamId, u64)>) -> bool {
    // This stamp comes from the actor's profile edit request. A missing
    // startup-items owner is independent of the profile settings response.
    scope.is_some_and(|(owner, epoch)| edit.startup_movies_epoch == epoch
        && (edit.startup_movies_owner == 0 || edit.startup_movies_owner == owner))
}

pub(crate) fn observed_privacy(edit: &ProfileEdit, scope: Option<(model::SteamId, u64)>) -> Option<ProfilePrivacy> {
    (profile_edit_matches_scope(edit, scope) && complete_privacy(edit.privacy)).then_some(edit.privacy)
}

impl PrivacyFlight {
    fn bind(&mut self, scope: Option<(model::SteamId, u64)>) -> bool {
        if self.scope == scope { return false; }
        *self = Self { scope, ..Self::default() };
        true
    }

    fn ready(&self) -> bool { self.scope.is_some() && self.phase == PrivacyPhase::Ready }

    fn write_pending(&self) -> bool {
        matches!(self.phase, PrivacyPhase::Saving(..) | PrivacyPhase::Reading(..))
    }

    fn pending(&self) -> bool {
        self.write_pending() || matches!(self.phase, PrivacyPhase::Refreshing(_))
    }

    fn begin_refresh(&mut self, scope: Option<(model::SteamId, u64)>, now: std::time::Instant) -> bool {
        if self.scope.is_none() || self.scope != scope || self.pending() { return false; }
        self.phase = PrivacyPhase::Refreshing(now);
        true
    }

    fn accepts_profile_edit(&self, result: &Result<ProfileEdit, String>) -> bool {
        !matches!(self.phase, PrivacyPhase::Refreshing(_))
            || result.as_ref().map_or(true, |edit| profile_edit_matches_scope(edit, self.scope))
    }

    fn observe(&mut self, privacy: Option<ProfilePrivacy>) -> Option<bool> {
        if self.scope.is_none() || matches!(self.phase, PrivacyPhase::Saving(..)) { return None; }
        let desired = match self.phase { PrivacyPhase::Reading(desired, _) => Some(desired), _ => None };
        let observed = privacy.filter(|p| complete_privacy(*p));
        self.phase = if observed.is_some() { PrivacyPhase::Ready } else { PrivacyPhase::NeedsRead };
        self.lease = None;
        desired.map(|wanted| observed == Some(wanted))
    }

    fn expire(&mut self, now: std::time::Instant) -> bool {
        let since = match self.phase {
            PrivacyPhase::Refreshing(since) | PrivacyPhase::Saving(_, since) | PrivacyPhase::Reading(_, since) => since,
            _ => return false,
        };
        if now.saturating_duration_since(since) < std::time::Duration::from_secs(30) { return false; }
        self.phase = PrivacyPhase::NeedsRead;
        self.lease = None;
        true
    }

    fn begin(&mut self, state: &client::State, desired: ProfilePrivacy) -> bool {
        if !self.ready() || self.scope != privacy_scope(state) || !complete_privacy(desired) { return false; }
        let Some(lease) = Lease::acquire(state) else { return false; };
        self.lease = Some(lease);
        self.phase = PrivacyPhase::Saving(desired, std::time::Instant::now());
        true
    }

    fn received_save(&mut self) -> bool {
        let PrivacyPhase::Saving(desired, _) = self.phase else { return false; };
        self.phase = PrivacyPhase::Reading(desired, std::time::Instant::now());
        true
    }
}

impl Drop for Lease {
    fn drop(&mut self) {
        self.0.store(false, std::sync::atomic::Ordering::Release);
    }
}

impl SaveBatch {
    pub(crate) fn active(&self) -> bool {
        self.lease.is_some()
    }

    pub(crate) fn begin(
        &mut self,
        state: &client::State,
        now: &[Command],
        after: Vec<Command>,
    ) -> Result<(), &'static str> {
        if !state.online() || state.steam_id == 0 {
            return Err("Reconnect before saving your profile.");
        }
        if now.is_empty() || self.active() {
            return Err("Another save is in progress. Try again later.");
        }
        self.lease = Some(Lease::acquire(state).ok_or("Another save is in progress. Try again later.")?);
        self.pending.extend(now.iter().map(save_kind));
        self.after = after;
        Ok(())
    }

    /// None covers a foreign receipt, a partial batch or a prior failure.
    pub(crate) fn finish<'a>(
        &mut self,
        what: ProfileSave,
        result: &'a Result<(), String>,
        mut send: impl FnMut(Command),
    ) -> Option<Result<(), &'a str>> {
        if !acknowledge(&mut self.pending, what) {
            return None;
        }
        self.failed |= result.is_err();
        if self.pending.is_empty() && !self.failed {
            for cmd in std::mem::take(&mut self.after) {
                self.pending.push(save_kind(&cmd));
                send(cmd);
            }
        }
        let done = self.pending.is_empty() && !self.failed;
        if self.pending.is_empty() {
            *self = Self::default();
        }
        match result {
            Err(e) => Some(Err(e)),
            Ok(()) if done => Some(Ok(())),
            Ok(()) => None,
        }
    }

    pub(crate) fn interrupt(&mut self) -> bool {
        let active = self.active();
        *self = Self::default();
        active
    }
}

impl Profile {
    pub(super) fn edit_page(&mut self, ui: &mut Ui, t: &Theme, ctx: &mut Ctx) {
        let me = ctx.state.steam_id;
        if me == 0 { return; }
        self.bind_privacy(ctx);
        let now = std::time::Instant::now();
        let write_pending = self.edit.privacy.write_pending();
        if self.edit.privacy.expire(now) {
            if write_pending {
                self.edit.asked = false;
                self.edit.reloading = false;
                ctx.toast(t!("Could not confirm the write. Check the saved value before trying again."));
            } else {
                ctx.toast(t!("Couldn't load your profile settings"));
            }
        }
        if !self.edit.asked && ctx.state.online() && !self.edit.privacy.pending() {
            self.edit.asked = true;
            if self.edit.privacy.begin_refresh(privacy_scope(ctx.state), now) {
                ui.ctx().request_repaint_after(std::time::Duration::from_secs(30));
            }
            ctx.send(Command::LoadProfileEdit { language: lang() });
        }
        if self.edit.draft.is_none() && !self.edit.reloading {
            if let Some(Ok(e)) = &ctx.state.profile_edit {
                self.edit.general.seed(privacy_scope(ctx.state), &mut self.edit.base, &mut self.edit.draft, e);
                // The cache can seed ordinary profile fields but cannot unlock
                // the editor or populate privacy across editor sessions.
                if let Some(d) = &mut self.edit.draft { d.privacy = ProfilePrivacy::default(); }
                if let Some(base) = &mut self.edit.base { base.privacy = ProfilePrivacy::default(); }
            }
        }
        ui.horizontal(|ui| {
            if w::button(ui, t, Some(icons::ARROW_LEFT), t!("Back to profile"), w::Kind::Ghost, w::Size::Sm).clicked() {
                self.edit.cancel_avatar_picker();
                ctx.navigate("profile", None);
            }
            ui.add_space(6.0);
            ui.label(w::text_bold(t!("Edit profile"), 22.0, t.text));
        });
        ui.add_space(12.0);
        if let (None, Some(Err(e))) = (&self.edit.draft, &ctx.state.profile_edit) {
            panel(ui, t, |ui| {
                w::empty(ui, t, icons::WARNING, t!("Couldn't load your profile settings"), &i18n::tr_dyn(e));
                ui.add_space(10.0);
                ui.vertical_centered(|ui| {
                    if !self.edit.privacy.pending()
                        && w::button(ui, t, Some(icons::REFRESH), t!("Retry"), w::Kind::Secondary, w::Size::Sm).clicked()
                    {
                        self.edit.asked = false;
                    }
                });
            });
            return;
        }
        let side = 220.0;
        let preview = Preview::of(ctx, self.edit.draft.as_ref());
        ui.horizontal_top(|ui| {
            ui.allocate_ui_with_layout(vec2(side, 0.0), Layout::top_down(Align::Min), |ui| {
                ui.set_width(side);
                panel(ui, t, |ui| {
                    ui.horizontal(|ui| {
                        let (r, _) = ui.allocate_exact_size(vec2(36.0, 36.0), Sense::hover());
                        if !w::paint_cover(ui, r, &preview.avatar, CornerRadius::same(4)) {
                            w::skeleton(ui, t, r, CornerRadius::same(4));
                        }
                        if let Some(f) = &preview.frame {
                            w::paint_cover(ui, r, f, CornerRadius::ZERO);
                        }
                        ui.add(egui::Label::new(w::text_semibold(&preview.name, 14.0, t.text)).truncate());
                    });
                    ui.add_space(10.0);
                    w::menu_spacing(ui);
                    for (s, icon, label) in [
                        (Section::General, icons::USER_CIRCLE, t!("General")),
                        (Section::Avatar, icons::IMAGE, t!("Avatar")),
                        (Section::Background, icons::IMAGE, t!("Profile background")),
                        (Section::MiniProfile, icons::IMAGE, t!("Mini profile")),
                        (Section::Theme, icons::PALETTE, t!("Theme")),
                        (Section::Badge, icons::MEDAL, t!("Featured badge")),
                    ] {
                        let on = self.edit.section == s;
                        if w::menu_item_tinted(ui, t, icon, label, on.then_some(t.accent)).clicked() {
                            if self.edit.section != s {
                                self.edit.cancel_avatar_picker();
                                self.edit.filter.clear();
                            }
                            self.edit.section = s;
                        }
                    }
                    w::menu_separator(ui, t);
                    let priv_on = self.edit.section == Section::Privacy;
                    if w::menu_item_tinted(ui, t, icons::EYE_SLASH, t!("Privacy settings"), priv_on.then_some(t.accent)).clicked() {
                        if self.edit.section != Section::Privacy {
                            self.edit.cancel_avatar_picker();
                        }
                        self.edit.section = Section::Privacy;
                    }
                    if w::menu_item(ui, t, icons::STOREFRONT, t!("Points Shop")).clicked() {
                        crate::links::open_http("https://store.steampowered.com/points/shop");
                    }
                });
            });
            ui.add_space(16.0);
            ui.allocate_ui_with_layout(vec2(ui.available_width(), 0.0), Layout::top_down(Align::Min), |ui| {
                ui.set_width(ui.available_width());
                panel(ui, t, |ui| {
                    if self.edit.draft.is_none() {
                        for _ in 0..5 {
                            let (r, _) = ui.allocate_exact_size(vec2(ui.available_width(), 44.0), Sense::hover());
                            w::skeleton(ui, t, r.shrink2(vec2(0.0, 5.0)), t.corner_small());
                        }
                        return;
                    }
                    if self.edit.section != Section::Avatar {
                        self.edit.cancel_avatar_picker();
                    }
                    match self.edit.section {
                        Section::General => self.edit_general(ui, t, ctx),
                        Section::Avatar => self.edit_avatar(ui, t, ctx, me),
                        Section::Background => self.edit_background(ui, t, ctx, &preview),
                        Section::MiniProfile => self.edit_mini(ui, t, ctx, &preview),
                        Section::Theme => self.edit_theme(ui, t, ctx, &preview),
                        Section::Badge => self.edit_badge(ui, t, ctx, me),
                        Section::Privacy => self.edit_privacy(ui, t, ctx),
                    }
                });
            });
        });
    }

    fn send_saves(&mut self, ctx: &mut Ctx, now: Vec<Command>, after: Vec<Command>) {
        if let Err(reason) = self.edit.batch.begin(ctx.state, &now, after) {
            ctx.toast(i18n::tr(reason));
            return;
        }
        for c in now {
            ctx.send(c);
        }
    }

    fn edit_general(&mut self, ui: &mut Ui, t: &Theme, ctx: &mut Ctx) {
        let scope = privacy_scope(ctx.state);
        self.edit.general.bind(scope);
        let saving = self.edit.saving() || self.edit.general.active() || GeneralFlight::shared_busy(ctx.state);
        if self.edit.general.retryable(scope) {
            ui.label(w::text(self.edit.general.retry_label(), 13.0, t.text_dim));
            if w::button(ui, t, Some(icons::REFRESH), t!("Retry"), w::Kind::Secondary, w::Size::Md).clicked()
                && let Some(read) = self.edit.general.read(scope) { ctx.send(read); }
        }
        let Some(d) = self.edit.draft.as_mut() else { return };
        section_title(ui, t, t!("About"), t!("Set your profile name and details. Providing additional information like your real name can help friends find you on the Steam Community."));
        // A readback failure inserts Retry above these fields. Keep caret,
        // undo and focus attached to the same field within this edit visit.
        let field = |ui: &mut Ui, key: &str, label: &str, note: &str, value: &mut String, hint: &str| {
            ui.label(w::text_semibold(label, 13.0, t.text_dim));
            if !note.is_empty() {
                ui.add(egui::Label::new(w::text(note, 12.0, t.text_faint)).wrap());
            }
            let id = ui.make_persistent_id(("profile-general", key));
            ui.add(egui::TextEdit::singleline(value).id(id).hint_text(hint).desired_width(ui.available_width().min(520.0)).margin(vec2(10.0, 8.0))).with_edit_menu();
            ui.add_space(10.0);
        };
        field(ui, "persona-name", &format!("{} *", t!("Profile name")), t!("The name everyone sees on your profile and in chat."), &mut d.persona_name, "");
        field(ui, "real-name", t!("Real name"), "", &mut d.real_name, t!("Optional"));
        ui.label(w::text_semibold(t!("Custom URL"), 13.0, t.text_dim));
        let url_id = ui.make_persistent_id(("profile-general", "custom-url"));
        ui.horizontal_wrapped(|ui| {
            ui.label(w::text("steamcommunity.com/id/", 13.0, t.text_faint));
            ui.add(egui::TextEdit::singleline(&mut d.custom_url).id(url_id).desired_width(240.0).margin(vec2(10.0, 8.0))).with_edit_menu();
        });
        let slug = d.custom_url.trim();
        if !slug.is_empty() {
            ui.horizontal_wrapped(|ui| {
                ui.label(w::text(t!("Your profile will be available at:"), 12.0, t.text_faint));
                let link = format!("https://steamcommunity.com/id/{slug}/");
                if ui.link(w::text(&link, 12.0, t.accent)).clicked() {
                    crate::links::open_http(&link);
                }
            });
        }
        ui.add_space(14.0);

        // Location: country, then its state, then the state's city.
        section_title(ui, t, t!("Location"), "");
        let countries = ctx.state.locations.get(&(None, None)).cloned();
        let states = (!d.country.is_empty()).then(|| ctx.state.locations.get(&(Some(d.country.clone()), None)).cloned()).flatten();
        let cities = (!d.country.is_empty() && !d.state.is_empty())
            .then(|| ctx.state.locations.get(&(Some(d.country.clone()), Some(d.state.clone()))).cloned())
            .flatten();
        let mut want = vec![(None, None)];
        if !d.country.is_empty() {
            want.push((Some(d.country.clone()), None));
        }
        if !d.country.is_empty() && !d.state.is_empty() {
            want.push((Some(d.country.clone()), Some(d.state.clone())));
        }
        for key in want {
            if self.edit.asked_locations.insert(key.clone()) {
                ctx.send(Command::LoadLocations { country: key.0, state: key.1 });
            }
        }
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing = vec2(10.0, 8.0);
            if pick(ui, t, "loc-country", t!("Country"), &countries, &mut d.country) {
                d.state.clear();
                d.city.clear();
            }
            if states.as_ref().is_some_and(|s| !s.is_empty()) && pick(ui, t, "loc-state", t!("State or region"), &states, &mut d.state) {
                d.city.clear();
            }
            if cities.as_ref().is_some_and(|c| !c.is_empty()) {
                pick(ui, t, "loc-city", t!("City"), &cities, &mut d.city);
            }
        });
        ui.add_space(14.0);

        section_title(ui, t, t!("Summary"), t!("A few words about you, shown under your name."));
        let summary_w = ui.available_width();
        let summary_id = ui.make_persistent_id(("profile-general", "summary"));
        egui::Frame::new()
            .fill(t.raised)
            .stroke(Stroke::new(1.0, t.border))
            .corner_radius(t.corner_small())
            .show(ui, |ui| {
                ui.set_width(summary_w);
                egui::ScrollArea::vertical().id_salt("profile-edit-summary").max_height(190.0).auto_shrink([false, true]).show(ui, |ui| {
                    ui.add(
                        egui::TextEdit::multiline(&mut d.summary)
                            .id(summary_id)
                            .desired_rows(5)
                            .desired_width(summary_w)
                            .frame(egui::Frame::NONE)
                            .margin(vec2(10.0, 8.0)),
                    )
                    .with_edit_menu();
                });
            });
        ui.add_space(10.0);
        w::check(ui, t, &mut d.hide_awards, w::text(t!("Hide the awards you've been given on your profile"), 13.5, t.text));
        ui.add_space(14.0);

        let orig = self.edit.base.clone();
        let changed = orig.as_ref().is_some_and(|orig| {
            (&orig.persona_name, &orig.real_name, &orig.custom_url, &orig.country, &orig.state, &orig.city, &orig.summary, orig.hide_awards)
                != (&d.persona_name, &d.real_name, &d.custom_url, &d.country, &d.state, &d.city, &d.summary, d.hide_awards)
        });
        let valid = !d.persona_name.trim().is_empty() && GeneralFlight::admitted_base(ctx.state, orig.as_ref());
        let (save, cancel) = save_bar(ui, t, changed, saving, valid);
        if cancel {
            if let Some(base) = orig { cancel_general(d, &base); }
            self.edit_epoch = self.edit_epoch.wrapping_add(1);
        } else if save {
            if ctx.state.account == "demo" {
                let cmd = Command::SaveProfileInfo(Box::new(d.clone()));
                self.send_saves(ctx, vec![cmd], vec![]);
            } else if let Some(cmd) = self.edit.general.begin(ctx.state, d) {
                ctx.send(cmd);
            }
        }
    }

    fn edit_avatar(&mut self, ui: &mut Ui, t: &Theme, ctx: &mut Ctx, me_id: model::SteamId) {
        let frame_nr = ui.ctx().cumulative_frame_nr();
        let picker_scope = AvatarPickerScope::current(ctx.state, self.surface_generation, self.edit.picker_epoch);
        if let Some(path) = self.edit.avatar_picker.poll(picker_scope, frame_nr) {
            self.send_saves(ctx, vec![Command::UploadAvatar { path }], vec![]);
        }
        let me = ctx.state.persona(me_id);
        let saving = self.edit.saving();
        let picking = self.edit.avatar_picker.pending();
        let still = art::avatar_full(me.avatar_hash.as_deref());
        let Some(d) = self.edit.draft.as_mut() else { return };
        let animated = d.animated_avatars.iter().find(|i| i.id == d.equipped[3]).map(|i| i.image.clone());
        let frame = d.frames.iter().find(|i| i.id == d.equipped[2]).map(|i| i.image.clone());
        let shown = animated.unwrap_or_else(|| still.clone());

        section_title(ui, t, t!("Avatar"), t!("Choose a picture for your profile. It's shown at 184×184."));
        let mut start_picker = false;
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing.x = 14.0;
            for size in [128.0, 64.0, 32.0] {
                ui.vertical(|ui| {
                    let (r, _) = ui.allocate_exact_size(vec2(size, size), Sense::hover());
                    avatar_with_frame(ui, t, r, &shown, frame.as_deref());
                    ui.label(w::text(format!("{size:.0} px"), 11.5, t.text_faint));
                });
            }
            ui.vertical(|ui| {
                if saving || picking {
                    ui.add(egui::Spinner::new().size(18.0));
                } else if w::button(ui, t, Some(icons::IMAGE), t!("Upload your avatar"), w::Kind::Primary, w::Size::Md).clicked() {
                    start_picker = true;
                }
                ui.add_space(4.0);
                ui.add(egui::Label::new(w::text(t!("JPEG or PNG. Steam crops it to a square. An upload is saved right away."), 12.0, t.text_faint)).wrap());
            });
        });
        if start_picker {
            if let Some(scope) = picker_scope {
                self.edit.avatar_picker.open_native(scope, frame_nr, t!("Images").to_string(), ui.ctx().clone());
            } else {
                ctx.toast(i18n::tr("Reconnect before saving your profile."));
            }
        }

        let tile = vec2(88.0, 88.0);
        let per_row = (((ui.available_width() + 10.0) / (tile.x + 10.0)).floor() as usize).max(1);
        ui.add_space(18.0);
        section_header_more(ui, t, t!("Animated avatar"), t!("Animated avatars you own (from the Points Shop)."), &mut self.edit.see_all[0], d.animated_avatars.len() + 1 > per_row);
        if let Some(id) = item_grid(
            ui,
            t,
            &d.animated_avatars,
            d.equipped[3],
            "",
            tile,
            false,
            self.edit.see_all[0],
            &|ui, r, it| {
                if !w::paint_contain(ui, r.shrink(4.0), &it.image, Align2::CENTER_CENTER) {
                    w::skeleton(ui, t, r.shrink(4.0), t.corner_small());
                }
            },
            &|ui, r| {
                if !w::paint_cover(ui, r.shrink(4.0), &still, t.corner_small()) {
                    ui.painter().rect_filled(r.shrink(4.0), t.corner_small(), t.raised);
                }
            },
        ) {
            d.equipped[3] = id;
        }

        ui.add_space(18.0);
        section_header_more(ui, t, t!("Avatar frame"), t!("Frames you own go around your avatar everywhere on Steam."), &mut self.edit.see_all[1], d.frames.len() + 1 > per_row);
        if let Some(id) = item_grid(
            ui,
            t,
            &d.frames,
            d.equipped[2],
            "",
            tile,
            false,
            self.edit.see_all[1],
            &|ui, r, it| {
                avatar_with_frame(ui, t, r.shrink(4.0), &shown, Some(&it.image));
            },
            &|ui, r| {
                avatar_with_frame(ui, t, r.shrink(4.0), &shown, None);
            },
        ) {
            d.equipped[2] = id;
        }

        ui.add_space(14.0);
        let o = self.edit.base.as_ref().map(|o| o.equipped).unwrap_or_default();
        let changed = o[2] != d.equipped[2] || o[3] != d.equipped[3];
        let (save, cancel) = save_bar(ui, t, changed, saving, true);
        let now: Vec<Command> = [3usize, 2].into_iter().filter(|k| o[*k] != d.equipped[*k]).map(|k| Command::EquipProfileItem { kind: k as u8, id: d.equipped[k] }).collect();
        if cancel {
            d.equipped[2] = o[2];
            d.equipped[3] = o[3];
        }
        if save {
            self.send_saves(ctx, now, vec![]);
        }
    }

    fn edit_background(&mut self, ui: &mut Ui, t: &Theme, ctx: &mut Ctx, preview: &Preview) {
        let saving = self.edit.saving();
        let filter = &mut self.edit.filter;
        let Some(d) = self.edit.draft.as_mut() else { return };
        section_title(ui, t, t!("Profile background"), t!("Backgrounds you own, shown behind your profile."));
        let chosen = d.backgrounds.iter().find(|i| i.id == d.equipped[0]).cloned();
        let width = ui.available_width();
        let (r, _) = ui.allocate_exact_size(vec2(width, (width * 0.36).clamp(180.0, 290.0)), Sense::hover());
        profile_preview(ui, t, r, chosen.as_ref(), d.background_full, themes::get(&d.theme), preview);
        ui.add_space(10.0);
        ui.horizontal(|ui| {
            ui.add_enabled_ui(chosen.is_some(), |ui| {
                if w::chip(ui, t, t!("Full screen"), d.background_full).clicked() {
                    d.background_full = true;
                }
                if w::chip(ui, t, t!("Original size"), !d.background_full).clicked() {
                    d.background_full = false;
                }
            });
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                w::search(ui, t, filter, t!("Filter"), 240.0);
            });
        });
        ui.add_space(10.0);
        let tile = vec2(192.0, 108.0);
        if let Some(id) = item_grid(
            ui,
            t,
            &d.backgrounds,
            d.equipped[0],
            filter,
            tile,
            true,
            true,
            &|ui, r, it| {
                let src = if it.large.is_empty() { &it.image } else { &it.large };
                if !w::paint_cover(ui, r, src, t.corner_small()) {
                    w::skeleton(ui, t, r, t.corner_small());
                }
                if !it.movie.is_empty() {
                    animated_mark(ui, t, r);
                }
            },
            &|ui, r| {
                ui.painter().rect_filled(r, t.corner_small(), t.raised);
            },
        ) {
            d.equipped[0] = id;
        }
        ui.add_space(14.0);
        let orig = self.edit.base.clone();
        let (o, o_full) = orig.as_ref().map(|o| (o.equipped[0], o.background_full)).unwrap_or_default();
        let changed = o != d.equipped[0] || (d.equipped[0] != 0 && o_full != d.background_full);
        let (save, cancel) = save_bar(ui, t, changed, saving, true);
        if cancel {
            d.equipped[0] = o;
            d.background_full = o_full;
        }
        if save {
            let (id, full) = (d.equipped[0], d.background_full);
            let flags = (id != 0 && (o != id || o_full != full)).then_some(Command::SetBackgroundFullScreen { id, full });
            if o != id {
                self.send_saves(ctx, vec![Command::EquipProfileItem { kind: 0, id }], flags.into_iter().collect());
            } else {
                self.send_saves(ctx, flags.into_iter().collect(), vec![]);
            }
        }
    }

    fn edit_mini(&mut self, ui: &mut Ui, t: &Theme, ctx: &mut Ctx, preview: &Preview) {
        let saving = self.edit.saving();
        let filter = &mut self.edit.filter;
        let Some(d) = self.edit.draft.as_mut() else { return };
        section_title(ui, t, t!("Mini profile"), t!("The background people see when they hover over your name."));
        let chosen = d.mini_backgrounds.iter().find(|i| i.id == d.equipped[1]).cloned();
        let card_w = ui.available_width().min(360.0);
        let (r, _) = ui.allocate_exact_size(vec2(card_w, 210.0), Sense::hover());
        mini_preview(ui, t, r, chosen.as_ref(), preview);
        ui.add_space(10.0);
        w::search(ui, t, filter, t!("Filter"), 240.0);
        ui.add_space(10.0);
        let tile = vec2(192.0, 108.0);
        if let Some(id) = item_grid(
            ui,
            t,
            &d.mini_backgrounds,
            d.equipped[1],
            filter,
            tile,
            true,
            true,
            &|ui, r, it| {
                let src = if it.large.is_empty() { &it.image } else { &it.large };
                if !w::paint_cover(ui, r, src, t.corner_small()) {
                    w::skeleton(ui, t, r, t.corner_small());
                }
                if !it.movie.is_empty() {
                    animated_mark(ui, t, r);
                }
            },
            &|ui, r| {
                ui.painter().rect_filled(r, t.corner_small(), t.raised);
            },
        ) {
            d.equipped[1] = id;
        }
        ui.add_space(14.0);
        let o = self.edit.base.clone().map(|o| o.equipped[1]).unwrap_or_default();
        let (save, cancel) = save_bar(ui, t, o != d.equipped[1], saving, true);
        if cancel {
            d.equipped[1] = o;
        }
        if save {
            let cmd = Command::EquipProfileItem { kind: 1, id: d.equipped[1] };
            self.send_saves(ctx, vec![cmd], vec![]);
        }
    }

    fn edit_theme(&mut self, ui: &mut Ui, t: &Theme, ctx: &mut Ctx, preview: &Preview) {
        let saving = self.edit.saving();
        let Some(d) = self.edit.draft.as_mut() else { return };
        section_title(ui, t, t!("Theme"), t!("The colors of your profile page on Steam."));
        let background = d.backgrounds.iter().find(|i| i.id == d.equipped[0]).cloned();
        let width = ui.available_width();
        let (r, _) = ui.allocate_exact_size(vec2(width, (width * 0.36).clamp(180.0, 290.0)), Sense::hover());
        ui.add_space(14.0);

        if d.themes.is_empty() {
            ui.label(w::text(t!("No themes available."), 13.0, t.text_faint));
        } else {
            let mut list: Vec<(String, String)> = vec![(String::new(), String::new())];
            let mut seen = std::collections::HashSet::new();
            for (id, title) in &d.themes {
                if !id.is_empty() && !id.eq_ignore_ascii_case("Default") && seen.insert(id) {
                    list.push((id.clone(), title.clone()));
                }
            }
            let (known, extra): (Vec<_>, Vec<_>) = list.into_iter().partition(|(id, _)| themes::get(id).is_some());
            let cols = if ui.available_width() < 420.0 { 2 } else { 3 };
            let cell = (ui.available_width() / cols as f32).floor();
            for row in known.chunks(cols) {
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 0.0;
                    for (id, title) in row {
                        let Some(colors) = themes::get(id) else { continue };
                        let on = id == &d.theme || (id.is_empty() && d.theme.eq_ignore_ascii_case("Default"));
                        let picked = ui.push_id(("profile-theme-choice", id), |ui| {
                            swatch(ui, t, &themes::name(id, title), colors, on, cell)
                        }).inner;
                        if picked { d.theme = id.clone(); }
                    }
                });
                ui.add_space(10.0);
            }
            if !extra.is_empty() {
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing = vec2(8.0, 8.0);
                    for (id, title) in &extra {
                        let label = themes::name(id, title);
                        let picked = ui.push_id(("profile-theme-choice", id), |ui| {
                            w::chip(ui, t, &label, *id == d.theme).clicked()
                        }).inner;
                        if picked { d.theme = id.clone(); }
                    }
                });
            }
        }
        ui.add_space(14.0);
        let o = self.edit.base.clone().map(|o| o.theme).unwrap_or_default();
        let changed = o != d.theme && !(o.is_empty() && d.theme.eq_ignore_ascii_case("Default")) && !(d.theme.is_empty() && o.eq_ignore_ascii_case("Default"));
        let (save, cancel) = save_bar(ui, t, changed, saving, true);
        if cancel {
            d.theme = o;
        }
        // Paint after choice/cancel so the current draft and preview agree in
        // the same frame. Unknown local colors must not look like Default or
        // reuse a previously selected overlay.
        if let Some(colors) = themes::get(&d.theme) {
            profile_preview(ui, t, r, background.as_ref(), d.background_full, Some(colors), preview);
        } else {
            let painter = ui.painter_at(r);
            painter.rect_filled(r, t.corner(), t.chrome);
            painter.text(r.center(), Align2::CENTER_CENTER, t!("Preview unavailable"), w::font(13.0), t.text_dim);
        }
        if save {
            let cmd = Command::SetProfileTheme(d.theme.clone());
            self.send_saves(ctx, vec![cmd], vec![]);
        }
    }

    fn edit_badge(&mut self, ui: &mut Ui, t: &Theme, ctx: &mut Ctx, me: model::SteamId) {
        let saving = self.edit.saving();
        let badges = ctx.state.badges.get(&me).cloned();
        let online = ctx.state.online();
        if badges.is_none() {
            if let Some(command) = self.edit.badge_request.start(online, me) {
                ctx.send(command);
            }
        }
        let Some(d) = self.edit.draft.as_mut() else { return };
        section_title(
            ui,
            t,
            t!("Featured badge"),
            t!("The badge shown next to your level on your profile and mini profile. Community badges can be featured here; game badges from Steam's own page."),
        );
        match &badges {
            None if !online => {
                ui.label(w::text(t!("Offline"), 13.0, t.text_dim));
            }
            None => {
                for _ in 0..2 {
                    let (r, _) = ui.allocate_exact_size(vec2(ui.available_width(), 80.0), Sense::hover());
                    w::skeleton(ui, t, r.shrink2(vec2(0.0, 4.0)), t.corner_small());
                }
            }
            Some(Err(e)) => {
                if self.edit.badge_request.pending(me) {
                    ui.label(w::text(t!("Pending"), 13.0, t.text_dim));
                } else {
                    ui.label(w::text(i18n::tr_dyn(e), 13.0, t.text_dim));
                    if online && w::button(ui, t, Some(icons::REFRESH), t!("Retry"), w::Kind::Secondary, w::Size::Sm).clicked() {
                        if let Some(command) = self.edit.badge_request.start(online, me) {
                            ctx.send(command);
                        }
                    }
                }
            }
            Some(Ok(b)) => {
                let list: Vec<(u32, &model::Badge)> = b.items.iter().filter_map(|x| community_badge_id(&x.url).map(|id| (id, x))).collect();
                if list.is_empty() {
                    ui.label(w::text(t!("No badges yet."), 13.5, t.text_faint));
                } else {
                    let tile = vec2(124.0, 124.0);
                    let gap = 10.0;
                    let cols = (((ui.available_width() + gap) / (tile.x + gap)).floor() as usize).max(1);
                    let mut options: Vec<(u32, Option<&model::Badge>)> = vec![(0, None)];
                    options.extend(list.iter().map(|(id, b)| (*id, Some(*b))));
                    for row in options.chunks(cols) {
                        let subtitle = row.iter().any(|(_, badge)| badge.is_some_and(|b| !b.detail.is_empty()));
                        if w::skip_offscreen_row(ui, tile.y + 22.0 + if subtitle { 15.0 } else { 0.0 }) {
                            ui.add_space(6.0);
                            continue;
                        }
                        ui.horizontal_top(|ui| {
                            ui.spacing_mut().item_spacing.x = gap;
                            for (id, badge) in row {
                                let label = badge.map(|b| b.title.as_str()).unwrap_or(t!("None"));
                                let sub = badge.map(|b| b.detail.as_str()).unwrap_or("");
                                if tile_button(ui, t, tile, label, sub, *id == d.favorite_badge, |ui, r| match badge.and_then(|b| b.icon.as_deref()) {
                                    Some(u) => {
                                        if !w::paint_contain(ui, r.shrink(10.0), u, Align2::CENTER_CENTER) {
                                            w::skeleton(ui, t, r.shrink(10.0), t.corner_small());
                                        }
                                    }
                                    None => {
                                        ui.painter().rect_filled(r, t.corner_small(), t.raised);
                                        if badge.is_some() {
                                            ui.painter().text(r.center(), Align2::CENTER_CENTER, icons::MEDAL, w::font(28.0), t.accent);
                                        }
                                    }
                                }) {
                                    d.favorite_badge = *id;
                                }
                            }
                        });
                        ui.add_space(6.0);
                    }
                }
            }
        }
        ui.add_space(14.0);
        let o = self.edit.base.clone().map(|o| o.favorite_badge).unwrap_or_default();
        let (save, cancel) = save_bar(ui, t, o != d.favorite_badge, saving, true);
        if cancel {
            d.favorite_badge = o;
        }
        if save {
            let cmd = Command::SetFavoriteBadge { badge: d.favorite_badge };
            self.send_saves(ctx, vec![cmd], vec![]);
        }
    }

    fn edit_privacy(&mut self, ui: &mut Ui, t: &Theme, ctx: &mut Ctx) {
        let Some(d) = self.edit.draft.as_ref() else { return };
        let before = d.privacy;
        let pending = self.edit.privacy.pending();
        let ready = self.edit.privacy.ready() && complete_privacy(before);
        let note = if pending { t!("Pending") }
            else if !ctx.state.online() { t!("Offline") }
            else if ready { t!("Choose who can see your profile and its parts. Changes are saved right away.") }
            else { t!("Could not confirm the write. Check the saved value before trying again.") };
        section_title(ui, t, t!("Privacy settings"), note);
        let scope = privacy_scope(ctx.state);
        if !ready && !self.edit.saving() && scope.is_some() {
            if w::button(ui, t, Some(icons::REFRESH), t!("Refresh"), w::Kind::Secondary, w::Size::Sm).clicked()
                && self.edit.privacy.begin_refresh(scope, std::time::Instant::now())
            {
                self.edit.asked = true;
                ctx.send(Command::LoadProfileEdit { language: lang() });
                ui.ctx().request_repaint_after(std::time::Duration::from_secs(30));
            }
        }
        // Keep rendering the last verified settings, not the proposed values.
        // Missing values have no privacy choice and cannot be sent back.
        if !complete_privacy(before) { return; }
        let mut desired = before;
        ui.add_enabled_ui(ready && !self.edit.saving(), |ui| privacy_rows(ui, t, &mut desired));
        desktop_restrict_children(before, &mut desired);
        if desired != before {
            if self.edit.privacy.begin(ctx.state, desired) {
                ctx.send(Command::SaveProfilePrivacy(desired));
                ui.ctx().request_repaint_after(std::time::Duration::from_secs(30));
            } else {
                ctx.toast(i18n::tr("Another save is in progress. Try again later."));
            }
        }
    }

    fn bind_privacy(&mut self, ctx: &mut Ctx) {
        self.edit.general.bind(privacy_scope(ctx.state));
        let pending = self.edit.privacy.write_pending();
        if self.edit.privacy.bind(privacy_scope(ctx.state)) {
            self.edit.asked = false;
            self.edit.reloading = false;
            if pending {
                ctx.toast(t!("Could not confirm the write. Check the saved value before trying again."));
            }
        }
    }

    pub(super) fn edit_event(&mut self, event: &client::Event, ctx: &mut Ctx) {
        self.bind_privacy(ctx);
        self.edit.badge_request.observe(event);
        if matches!(
            event,
            client::Event::Connecting
                | client::Event::LoggedIn { .. }
                | client::Event::LoggedOut { .. }
                | client::Event::LoginFailed(_)
                | client::Event::LoginCancelled
                | client::Event::ConnectionError { .. }
                | client::Event::LaunchEpoch { .. }
                | client::Event::Link(client::Link::Offline | client::Link::Reconnecting { .. })
        ) {
            self.edit.cancel_avatar_picker();
        }
        if matches!(event, client::Event::LoggedIn { .. } | client::Event::Link(client::Link::Offline | client::Link::Reconnecting { .. })) {
            self.edit.asked = false;
            self.edit.reloading = false;
            if self.edit.batch.interrupt() {
                ctx.toast(t!("Could not confirm the write. Check the saved value before trying again."));
            }
        }
        let scope = privacy_scope(ctx.state);
        match event {
            client::Event::GeneralProfileSaved { ticket, values, outcome } => {
                if let Some(message) = self.edit.general.saved(*ticket, values, outcome, scope, |c| ctx.send(c)) {
                    ctx.toast(i18n::tr(message));
                }
                return;
            }
            client::Event::GeneralProfileRead { write, attempt, result } => {
                if let Some(message) = self.edit.general.finish(*write, *attempt, result, scope,
                    &mut self.edit.base, &mut self.edit.draft) {
                    ctx.toast(i18n::tr(message));
                    if result.is_ok() {
                        ctx.send(Command::LoadProfile { steam_id: write.owner });
                        self.requested.remove(&write.owner);
                    }
                }
                return;
            }
            _ => {}
        }
        if let client::Event::ProfileEdit(res) = event {
            if self.edit.asked && self.edit.privacy.accepts_profile_edit(res) {
                self.edit.reloading = false;
                let previous = self.edit.draft.as_ref().map(|d| d.privacy);
                let saving = matches!(self.edit.privacy.phase, PrivacyPhase::Saving(..));
                let observed = res.as_ref().ok().and_then(|edit| observed_privacy(edit, self.edit.privacy.scope));
                if let Ok(e) = res {
                    self.edit.general.refresh(&mut self.edit.base, &mut self.edit.draft, e);
                    if saving || observed.is_none() {
                        let privacy = previous.unwrap_or_default();
                        if let Some(d) = &mut self.edit.draft { d.privacy = privacy; }
                        if let Some(b) = &mut self.edit.base { b.privacy = privacy; }
                    }
                }
                if self.edit.privacy.observe(observed) == Some(false) {
                    ctx.toast(t!("Could not confirm the write. Check the saved value before trying again."));
                }
            }
            return;
        }
        let client::Event::ProfileSaved { what, result } = event else { return };
        if *what == ProfileSave::Privacy {
            if self.edit.asked && self.edit.privacy.received_save() {
                if let Err(e) = result {
                    ctx.toast(t!("Steam didn't save it: {error}", error = i18n::tr_dyn(e)));
                }
                // A receipt, successful or not, only prompts a new read.
                ctx.send(Command::LoadProfileEdit { language: lang() });
            }
            return;
        }
        match self.edit.batch.finish(*what, result, |c| ctx.send(c)) {
            None => return,
            Some(Ok(())) => {
                ctx.toast(t!("Profile changes submitted from the desktop were saved."));
                self.edit.reloading = true;
                ctx.send(Command::LoadProfileEdit { language: lang() });
                ctx.send(Command::LoadProfile { steam_id: ctx.state.steam_id });
                self.requested.remove(&ctx.state.steam_id);
            }
            Some(Err(e)) => {
                ctx.toast(t!("Steam didn't save it: {error}", error = i18n::tr_dyn(e)));
            }
        }
    }
}

fn privacy_rows(ui: &mut Ui, t: &Theme, p: &mut ProfilePrivacy) {
    let opts = [(3u8, t!("Public")), (2u8, t!("Friends only")), (1u8, t!("Private"))];
    let row = |ui: &mut Ui, label: &str, help: &str, value: &mut u8, max: u8| {
        ui.horizontal(|ui| {
            ui.vertical(|ui| {
                ui.set_width((ui.available_width() - 340.0).max(200.0));
                ui.label(w::text_semibold(label, 14.0, t.text));
                if !help.is_empty() {
                    ui.add(egui::Label::new(w::text(help, 12.0, t.text_faint)).wrap());
                }
            });
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let list: Vec<(u8, &str)> = opts.iter().filter(|(v, _)| *v <= max).map(|(v, l)| (*v, &**l)).collect();
                w::segmented(ui, t, value, &list);
            });
        });
        ui.add_space(10.0);
    };
    row(ui, t!("My profile"), t!("Your level, badges, friends, groups and summary."), &mut p.profile, 3);
    let top = p.profile;
    row(ui, t!("Game details"), t!("The games you own, your playtime and achievements."), &mut p.games, top);
    let mut hide_time = p.playtime == 1;
    if p.games > 1 && w::check(ui, t, &mut hide_time, w::text(t!("Always keep my total playtime private"), 13.5, t.text)).changed() {
        p.playtime = if hide_time { 1 } else { p.games };
    }
    ui.add_space(6.0);
    row(ui, t!("Friends list"), t!("Who can see your friends."), &mut p.friends, top);
    row(ui, t!("Inventory"), t!("Your items, trading cards and gifts."), &mut p.inventory, top);
    let mut hide_gifts = p.gifts == 1;
    if p.inventory > 1 && w::check(ui, t, &mut hide_gifts, w::text(t!("Always keep Steam Gifts private"), 13.5, t.text)).changed() {
        p.gifts = if hide_gifts { 1 } else { p.inventory };
    }
    ui.add_space(6.0);
    // Comments: 1 everyone, 0 friends, 2 nobody.
    ui.horizontal(|ui| {
        ui.vertical(|ui| {
            ui.set_width((ui.available_width() - 340.0).max(200.0));
            ui.label(w::text_semibold(t!("Can post comments on my profile"), 14.0, t.text));
        });
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            w::segmented(ui, t, &mut p.comments, &[(1, t!("Public")), (0, t!("Friends only")), (2, t!("Private"))]);
        });
    });
}

fn section_title(ui: &mut Ui, t: &Theme, title: &str, body: &str) {
    ui.label(w::text_bold(title, 17.0, t.text));
    if !body.is_empty() {
        ui.add(egui::Label::new(w::text(body, 12.5, t.text_dim)).wrap());
    }
    ui.add_space(10.0);
}

fn section_header_more(ui: &mut Ui, t: &Theme, title: &str, body: &str, all: &mut bool, more: bool) {
    ui.horizontal(|ui| {
        ui.label(w::text_bold(title, 17.0, t.text));
        if more {
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if ui.link(w::text(if *all { t!("Show less") } else { t!("See all") }, 12.5, t.accent)).clicked() {
                    *all = !*all;
                }
            });
        }
    });
    if !body.is_empty() {
        ui.add(egui::Label::new(w::text(body, 12.5, t.text_dim)).wrap());
    }
    ui.add_space(10.0);
}

fn save_bar(ui: &mut Ui, t: &Theme, changed: bool, saving: bool, valid: bool) -> (bool, bool) {
    let (mut save, mut cancel) = (false, false);
    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
        ui.spacing_mut().item_spacing.x = 8.0;
        if saving {
            ui.add(egui::Spinner::new().size(18.0));
        } else if ui.add_enabled_ui(changed && valid, |ui| w::button(ui, t, Some(icons::CHECK), t!("Save"), w::Kind::Primary, w::Size::Md)).inner.clicked() {
            save = true;
        }
        if ui.add_enabled_ui(changed && !saving, |ui| w::button(ui, t, None, t!("Cancel"), w::Kind::Ghost, w::Size::Md)).inner.clicked() {
            cancel = true;
        }
        if changed && !saving {
            ui.label(w::text(t!("Preview: not saved yet"), 12.5, t.away));
        }
    });
    (save && !cancel, cancel)
}

/// A dropdown of (code, name); true if the choice changed.
fn pick(ui: &mut Ui, t: &Theme, id: &str, label: &str, list: &Option<Vec<(String, String)>>, value: &mut String) -> bool {
    let shown = list
        .as_ref()
        .and_then(|l| l.iter().find(|(c, _)| c == value))
        .map(|(_, n)| n.clone())
        .unwrap_or_else(|| if value.is_empty() { t!("Not set").to_string() } else { value.clone() });
    let mut changed = false;
    ui.vertical(|ui| {
        ui.label(w::text_semibold(label, 12.5, t.text_dim));
        egui::ComboBox::from_id_salt(id).selected_text(shown).width(220.0).height(360.0).show_ui(ui, |ui| {
            if ui.selectable_label(value.is_empty(), t!("Not set")).clicked() && !value.is_empty() {
                value.clear();
                changed = true;
            }
            for (code, name) in list.iter().flatten() {
                if ui.selectable_label(code == value, name).clicked() && code != value {
                    *value = code.clone();
                    changed = true;
                }
            }
        });
    });
    changed
}

/// A community badge's id from its link (`.../badges/2`); game badges have none.
pub(crate) fn community_badge_id(url: &str) -> Option<u32> {
    let rest = url.split("/badges/").nth(1)?;
    rest.trim_end_matches('/').split(['/', '?']).next()?.parse().ok()
}

fn tile_button(ui: &mut Ui, t: &Theme, size: egui::Vec2, name: &str, sub: &str, on: bool, pic: impl FnOnce(&Ui, Rect)) -> bool {
    let line = 16.0;
    let small = if sub.is_empty() { 0.0 } else { 15.0 };
    let (rect, resp) = ui.allocate_exact_size(vec2(size.x, size.y + 6.0 + line + small), Sense::click());
    if !ui.is_rect_visible(rect) {
        return resp.clicked();
    }
    let img = Rect::from_min_size(rect.min, size);
    pic(ui, img);
    let hover = resp.hovered();
    let stroke = if on {
        Stroke::new(2.0, t.accent)
    } else if hover {
        Stroke::new(1.0, t.text_faint)
    } else {
        Stroke::new(1.0, t.border)
    };
    ui.painter().rect_stroke(img, t.corner_small(), stroke, egui::StrokeKind::Inside);
    if on {
        let c = pos2(img.right() - 12.0, img.top() + 12.0);
        ui.painter().circle_filled(c, 9.0, t.accent);
        ui.painter().text(c, Align2::CENTER_CENTER, icons::CHECK, w::font(11.0), t.on_accent);
    }
    let draw_line = |s: &str, font: egui::FontId, color: Color32, y: f32| {
        let mut job = egui::text::LayoutJob::simple_singleline(s.to_string(), font, color);
        job.wrap = egui::text::TextWrapping::truncate_at_width(size.x);
        let g = ui.painter().layout_job(job);
        ui.painter().galley(pos2(img.left(), y), g, color);
    };
    draw_line(name, w::font_medium(12.5), if on { t.accent } else { t.text }, img.bottom() + 4.0);
    if !sub.is_empty() {
        draw_line(sub, w::font(11.5), t.text_faint, img.bottom() + 4.0 + line);
    }
    let tip = if sub.is_empty() { name.to_string() } else { format!("{name}\n{sub}") };
    resp.on_hover_text(tip).on_hover_cursor(egui::CursorIcon::PointingHand).clicked()
}

#[allow(clippy::too_many_arguments)]
fn item_grid(
    ui: &mut Ui,
    t: &Theme,
    items: &[ProfileItemChoice],
    chosen: u64,
    filter: &str,
    tile: egui::Vec2,
    with_game: bool,
    all: bool,
    pic: &dyn Fn(&Ui, Rect, &ProfileItemChoice),
    none_pic: &dyn Fn(&Ui, Rect),
) -> Option<u64> {
    if items.is_empty() {
        ui.label(w::text(t!("You don't own any yet. They're in the Points Shop."), 13.0, t.text_faint));
        if ui.link(w::text(t!("Open the Points Shop"), 12.5, t.accent)).clicked() {
            crate::links::open_http("https://store.steampowered.com/points/shop");
        }
        return None;
    }
    let f = filter.trim().to_lowercase();
    let gap = 10.0;
    let cols = (((ui.available_width() + gap) / (tile.x + gap)).floor() as usize).max(1);
    let mut picked = None;
    if f.is_empty() {
        let total = if all { items.len() + 1 } else { (items.len() + 1).min(cols) };
        let total_rows = total.div_ceil(cols);
        if !with_game {
            let row_h = tile.y + 22.0;
            let row_step = row_h + 6.0 + ui.spacing().item_spacing.y;
            let clip = ui.clip_rect();
            let top_y = ui.next_widget_position().y;
            let (first_row, end_row) = if clip.is_positive() && top_y.is_finite() && row_step > 0.0 {
                let first = (((clip.top() - clip.height() - top_y) / row_step).floor().max(0.0) as usize).min(total_rows);
                let end = (((clip.bottom() + clip.height() - top_y) / row_step).ceil().max(0.0) as usize).min(total_rows);
                (first, end.max(first))
            } else {
                (0, total_rows)
            };
            if first_row > 0 {
                ui.allocate_space(vec2(ui.available_width(), first_row as f32 * row_step));
            }
            for row_i in first_row..end_row {
                let start = row_i * cols;
                let end = (start + cols).min(total);
                ui.horizontal_top(|ui| {
                    ui.spacing_mut().item_spacing.x = gap;
                    for idx in start..end {
                        let cell = idx.checked_sub(1).and_then(|i| items.get(i));
                        let clicked = match cell {
                            None => tile_button(ui, t, tile, t!("None"), "", chosen == 0, |ui, r| none_pic(ui, r)),
                            Some(it) => tile_button(ui, t, tile, &it.name, "", it.id == chosen, |ui, r| pic(ui, r, it)),
                        };
                        if clicked {
                            picked = Some(cell.map(|i| i.id).unwrap_or(0));
                        }
                    }
                });
                ui.add_space(6.0);
            }
            if end_row < total_rows {
                ui.allocate_space(vec2(ui.available_width(), (total_rows - end_row) as f32 * row_step));
            }
            return picked;
        }
        for row_i in 0..total_rows {
            let start = row_i * cols;
            let end = (start + cols).min(total);
            let subtitle = (start..end).any(|idx| idx.checked_sub(1).and_then(|i| items.get(i)).is_some_and(|item| !item.app_name.is_empty()));
            if w::skip_offscreen_row(ui, tile.y + 22.0 + if subtitle { 15.0 } else { 0.0 }) {
                ui.add_space(6.0);
                continue;
            }
            ui.horizontal_top(|ui| {
                ui.spacing_mut().item_spacing.x = gap;
                for idx in start..end {
                    let cell = idx.checked_sub(1).and_then(|i| items.get(i));
                    let clicked = match cell {
                        None => tile_button(ui, t, tile, t!("None"), "", chosen == 0, |ui, r| none_pic(ui, r)),
                        Some(it) => tile_button(ui, t, tile, &it.name, it.app_name.as_str(), it.id == chosen, |ui, r| pic(ui, r, it)),
                    };
                    if clicked {
                        picked = Some(cell.map(|i| i.id).unwrap_or(0));
                    }
                }
            });
            ui.add_space(6.0);
        }
        return picked;
    }
    let shown: Vec<&ProfileItemChoice> = items
        .iter()
        .filter(|i| i.name.to_lowercase().contains(&f) || i.app_name.to_lowercase().contains(&f))
        .collect();
    if shown.is_empty() {
        ui.label(w::text(t!("Nothing matches the filter."), 13.0, t.text_faint));
        return None;
    }
    let limit = if all { shown.len() } else { shown.len().min(cols) };
    for row in shown[..limit].chunks(cols) {
        let subtitle = with_game && row.iter().any(|item| !item.app_name.is_empty());
        if w::skip_offscreen_row(ui, tile.y + 22.0 + if subtitle { 15.0 } else { 0.0 }) {
            ui.add_space(6.0);
            continue;
        }
        ui.horizontal_top(|ui| {
            ui.spacing_mut().item_spacing.x = gap;
            for it in row {
                let game = if with_game { it.app_name.as_str() } else { "" };
                if tile_button(ui, t, tile, &it.name, game, it.id == chosen, |ui, r| pic(ui, r, it)) {
                    picked = Some(it.id);
                }
            }
        });
        ui.add_space(6.0);
    }
    picked
}

fn animated_mark(ui: &Ui, t: &Theme, r: Rect) {
    let c = pos2(r.right() - 14.0, r.top() + 14.0);
    ui.painter().circle_filled(c, 9.0, Color32::from_black_alpha(175));
    ui.painter().text(c, Align2::CENTER_CENTER, icons::PLAY, w::font(10.0), t.text);
}

fn avatar_with_frame(ui: &Ui, t: &Theme, r: Rect, avatar: &str, frame: Option<&str>) {
    let inner = if frame.is_some() { r.shrink(r.width() * 0.09) } else { r };
    if !w::paint_cover(ui, inner, avatar, CornerRadius::same(4)) {
        w::skeleton(ui, t, inner, CornerRadius::same(4));
    }
    match frame {
        Some(f) => {
            w::paint_cover(ui, r, f, CornerRadius::ZERO);
        }
        None => {
            ui.painter().rect_stroke(r, CornerRadius::same(4), Stroke::new(1.5, t.border), egui::StrokeKind::Inside);
        }
    }
}

struct Preview {
    name: String,
    status: String,
    avatar: String,
    frame: Option<String>,
    level: Option<u32>,
    badge: Option<model::Badge>,
}

impl Preview {
    fn of(ctx: &Ctx, d: Option<&ProfileEdit>) -> Self {
        let me = ctx.state.persona(ctx.state.steam_id);
        let name = d
            .map(|d| d.persona_name.trim())
            .filter(|n| !n.is_empty())
            .map(String::from)
            .unwrap_or_else(|| if ctx.state.persona_name.is_empty() { me.name.clone() } else { ctx.state.persona_name.clone() });
        let still = art::avatar_full(me.avatar_hash.as_deref());
        let avatar = d
            .and_then(|d| d.animated_avatars.iter().find(|i| i.id == d.equipped[3]))
            .map(|i| i.image.clone())
            .unwrap_or(still);
        let frame = d.and_then(|d| d.frames.iter().find(|i| i.id == d.equipped[2])).map(|i| i.image.clone());
        let badges = ctx.state.badges.get(&ctx.state.steam_id).and_then(|b| b.as_ref().ok());
        let featured = d.map(|d| d.favorite_badge).unwrap_or(0);
        let badge = badges.and_then(|b| b.items.iter().find(|x| featured != 0 && community_badge_id(&x.url) == Some(featured)).cloned());
        let level = ctx.state.level.or_else(|| badges.map(|b| b.level));
        Self { name, status: crate::shell::status_text(ctx.state, &me), avatar, frame, level, badge }
    }
}

fn profile_preview(ui: &mut Ui, t: &Theme, r: Rect, bg: Option<&ProfileItemChoice>, full: bool, theme: Option<SteamTheme>, p: &Preview) {
    let painter = ui.painter_at(r);
    painter.rect_filled(r, t.corner(), t.chrome);
    let still = bg.map(|b| if b.large.is_empty() { b.image.as_str() } else { b.large.as_str() });
    if let Some(url) = still {
        let area = if full { r } else { Rect::from_center_size(r.center(), vec2(r.width() * 0.78, r.height())) };
        let child = ui.new_child(egui::UiBuilder::new().max_rect(r));
        w::paint_cover(&child, area, url, t.corner());
    }
    let panel_rect = Rect::from_center_size(pos2(r.center().x, r.center().y + r.height() * 0.05), vec2(r.width() * 0.66, r.height() * 0.82));
    painter.rect_filled(panel_rect, CornerRadius::same(4), t.surface.gamma_multiply(0.92));
    if let Some(s) = theme {
        painter.add(s.preview_overlay(panel_rect));
    }
    let pad = panel_rect.width() * 0.04;
    let av = Rect::from_min_size(panel_rect.min + vec2(pad, pad), egui::Vec2::splat(panel_rect.height() * 0.30));
    avatar_with_frame(ui, t, av, &p.avatar, p.frame.as_deref());
    let x = av.right() + pad;
    painter.text(pos2(x, av.top()), Align2::LEFT_TOP, &p.name, w::font_bold(15.0), t.text);
    painter.text(pos2(x, av.top() + 20.0), Align2::LEFT_TOP, &p.status, w::font(12.0), t.accent);
    if let Some(level) = p.level {
        let c = pos2(panel_rect.right() - pad - 15.0, av.top() + 15.0);
        painter.circle_stroke(c, 13.0, Stroke::new(1.8, t.text_dim));
        painter.text(c, Align2::CENTER_CENTER, level.to_string(), w::font_bold(11.5), t.text);
    }
    let top = av.bottom() + pad;
    let main = Rect::from_min_max(pos2(panel_rect.left() + pad, top), pos2(panel_rect.left() + panel_rect.width() * 0.68, panel_rect.bottom() - pad));
    let side = Rect::from_min_max(pos2(main.right() + pad, top), pos2(panel_rect.right() - pad, panel_rect.bottom() - pad));
    for (i, h) in [0.42f32, 0.30].iter().enumerate() {
        let y = main.top() + main.height() * if i == 0 { 0.0 } else { 0.52 };
        let section = Rect::from_min_size(pos2(main.left(), y), vec2(main.width(), main.height() * h));
        painter.rect_filled(section, t.corner_small(), Color32::from_black_alpha(70));
        let bar = Rect::from_min_size(section.min, vec2(section.width(), (section.height() * 0.28).min(16.0)));
        painter.rect_filled(bar, t.corner_small(), t.raised);
    }
    let step = side.height() / 5.5;
    for i in 0..5 {
        let y = side.top() + step * i as f32;
        painter.rect_filled(Rect::from_min_size(pos2(side.left(), y), vec2(side.width(), step * 0.7)), t.corner_small(), t.raised);
    }
    painter.rect_stroke(r, t.corner(), Stroke::new(1.0, t.border), egui::StrokeKind::Inside);
}

fn mini_preview(ui: &mut Ui, t: &Theme, r: Rect, bg: Option<&ProfileItemChoice>, p: &Preview) {
    let painter = ui.painter_at(r);
    painter.rect_filled(r, t.corner(), t.raised);
    let still = bg.map(|b| if b.large.is_empty() { b.image.as_str() } else { b.large.as_str() });
    let top = Rect::from_min_size(r.min, vec2(r.width(), r.height() * 0.58));
    if let Some(s) = still {
        let child = ui.new_child(egui::UiBuilder::new().max_rect(top));
        if w::paint_cover(&child, top, s, CornerRadius::ZERO) {
            painter.rect_filled(top, CornerRadius::ZERO, Color32::from_black_alpha(95));
        }
    }
    let pad = 12.0;
    let av = Rect::from_min_size(pos2(r.left() + pad, top.bottom() - 62.0 - pad), egui::Vec2::splat(62.0));
    avatar_with_frame(ui, t, av, &p.avatar, p.frame.as_deref());
    let x = av.right() + pad;
    painter.text(pos2(x, av.center().y - 3.0), Align2::LEFT_BOTTOM, &p.name, w::font_bold(15.0), t.text);
    painter.text(pos2(x, av.center().y + 3.0), Align2::LEFT_TOP, &p.status, w::font(12.5), t.accent);
    let y = top.bottom() + (r.bottom() - top.bottom()) / 2.0;
    if let Some(level) = p.level {
        let c = pos2(r.left() + pad + 15.0, y);
        painter.circle_stroke(c, 14.0, Stroke::new(2.0, t.text_dim));
        painter.text(c, Align2::CENTER_CENTER, level.to_string(), w::font_bold(12.0), t.text);
        painter.text(pos2(c.x + 22.0, y), Align2::LEFT_CENTER, t!("Steam Level"), w::font(12.5), t.text_dim);
    }
    if let Some(b) = &p.badge {
        let size = 36.0;
        let br = Rect::from_center_size(pos2(r.right() - pad - size / 2.0, y), egui::Vec2::splat(size));
        if let Some(u) = &b.icon {
            w::paint_contain(ui, br, u, Align2::CENTER_CENTER);
        } else {
            painter.text(br.center(), Align2::CENTER_CENTER, icons::MEDAL, w::font(22.0), t.accent);
        }
        let mut job = egui::text::LayoutJob::simple_singleline(b.title.clone(), w::font(12.0), t.text_dim);
        job.wrap = egui::text::TextWrapping::truncate_at_width(r.width() * 0.38);
        let g = ui.painter().layout_job(job);
        let at = pos2(br.left() - 8.0 - g.size().x, y - g.size().y / 2.0);
        ui.painter().galley(at, g, t.text_dim);
    }
    painter.rect_stroke(r, t.corner(), Stroke::new(1.0, t.border), egui::StrokeKind::Inside);
}

fn swatch(ui: &mut Ui, t: &Theme, name: &str, s: SteamTheme, on: bool, width: f32) -> bool {
    let d = (width * 0.56).clamp(56.0, 112.0);
    let (rect, resp) = ui.allocate_exact_size(vec2(width, d + 28.0), Sense::click());
    let c = pos2(rect.center().x, rect.top() + d / 2.0 + 4.0);
    let p = ui.painter();
    p.add(s.swatch_shape(c, d / 2.0));
    let ring = if on {
        Stroke::new(3.0, t.accent)
    } else if resp.hovered() {
        Stroke::new(2.5, t.text_dim)
    } else {
        Stroke::new(2.0, t.border)
    };
    p.circle_stroke(c, d / 2.0 + 1.5, ring);
    let mut job = egui::text::LayoutJob::simple_singleline(name.to_string(), w::font_medium(12.5), if on { t.accent } else { t.text_dim });
    job.wrap = egui::text::TextWrapping::truncate_at_width(width - 8.0);
    let g = p.layout_job(job);
    p.galley(pos2(c.x - g.size().x / 2.0, rect.bottom() - g.size().y), g, t.text);
    resp.on_hover_text(name).on_hover_cursor(egui::CursorIcon::PointingHand).clicked()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn general_fixture() -> (client::State, ProfileEdit) {
        let mut state=client::State::default();
        for ev in [client::Event::LoggedIn{steam_id:17, account:"fixture".into()},
            client::Event::LaunchEpoch{owner:17,epoch:4},client::Event::Link(client::Link::Online)] { state.apply(&ev); }
        (state, ProfileEdit { persona_name:"Original".into(), summary:"unchanged".into(), ..Default::default() })
    }

    #[test]
    fn profile_general_ack_read_failure_retry_never_reposts() {
        let (state,old)=general_fixture();
        let scope=privacy_scope(&state);
        let mut writer=GeneralFlight::default();
        let mut other=GeneralFlight::default();
        let mut draft=Some(ProfileEdit{ persona_name:"  Example  ".into(), ..old.clone() }); let mut base=Some(old.clone());
        let mut commands=Vec::new();
        commands.push(writer.begin(&state,draft.as_ref().unwrap()).unwrap());
        let Command::SaveGeneralProfile{ticket,values}= &commands[0] else {panic!("wrong first command")};
        let (ticket,values)=(*ticket,values.clone());
        assert!(other.begin(&state,&old).is_none());
        assert!(writer.saved(ticket,&values,&GeneralOutcome::Accepted,scope,|c|commands.push(c)).is_some());
        other.saved(ticket,&values,&GeneralOutcome::Accepted,scope,|_|panic!("follower must not read"));
        let Command::ReadGeneralProfile{attempt,..}=commands[1] else {panic!("missing read")};
        writer.refresh(&mut base,&mut draft,&old);
        assert!(writer.active() && GeneralFlight::shared_busy(&state));
        let err=Err("fixture read failed".to_owned());
        assert!(writer.finish(ticket,attempt,&err,scope,&mut base,&mut draft).is_some());
        assert!(writer.retryable(scope) && !other.retryable(scope));
        assert!(writer.begin(&state,draft.as_ref().unwrap()).is_none());
        commands.push(writer.read(scope).unwrap());
        let Command::ReadGeneralProfile{attempt:retry,..}=commands[2] else {panic!("Retry must be read only")};
        assert_ne!(attempt,retry); assert!(writer.read(scope).is_none());
        let mut fresh=values.clone(); fresh.name="Example".into();
        assert!(writer.finish(ticket,attempt,&Ok(fresh.clone()),scope,&mut base,&mut draft).is_none());
        assert!(writer.active());
        assert!(writer.finish(ticket,retry,&Ok(fresh),scope,&mut base,&mut draft).is_some());
        assert!(!writer.active() && !GeneralFlight::shared_busy(&state));
        assert_eq!(base,draft);
        assert_eq!(commands.iter().filter(|c| matches!(c,Command::SaveGeneralProfile{..})).count(),1);
        assert_eq!(commands.iter().filter(|c| matches!(c,Command::ReadGeneralProfile{..})).count(),2);
    }

    #[test]
    fn profile_general_normalized_readback_keeps_only_new_delta() {
        let (state,old)=general_fixture(); let scope=privacy_scope(&state);
        let mut w=GeneralFlight::default(); let mut follower=GeneralFlight::default();
        let mut base=Some(old.clone()); let mut follower_base=base.clone();
        let submitted=ProfileEdit{persona_name:"  New  ".into(),summary:"submitted".into(),..old.clone()};
        let Command::SaveGeneralProfile{ticket,values}=w.begin(&state,&submitted).unwrap() else {unreachable!()};
        let mut cmd=None; w.saved(ticket,&values,&GeneralOutcome::Accepted,scope,|c|cmd=Some(c));
        follower.saved(ticket,&values,&GeneralOutcome::Accepted,scope,|_|panic!());
        let Command::ReadGeneralProfile{attempt,..}=cmd.unwrap() else {unreachable!()};
        let mut cur=Some(ProfileEdit{summary:old.summary.clone(),theme:"independent theme".into(),..submitted});
        let mut separate=Some(ProfileEdit{summary:"other editor draft".into(),theme:"other theme".into(),..old});
        let mut fresh=values.clone();fresh.name="New".into();fresh.summary="canonical".into();
        w.finish(ticket,attempt,&Ok(fresh.clone()),scope,&mut base,&mut cur);
        follower.finish(ticket,attempt,&Ok(fresh),scope,&mut follower_base,&mut separate);
        let d=cur.as_mut().unwrap();
        assert_eq!((&*d.persona_name,&*d.summary,&*d.theme),("New","unchanged","independent theme"));
        let other=separate.unwrap();
        assert_eq!((&*other.persona_name,&*other.summary,&*other.theme),("New","other editor draft","other theme"));
        cancel_general(d,base.as_ref().unwrap());
        assert_eq!((&*d.summary,&*d.theme),("canonical","independent theme"));
    }

    #[test]
    fn profile_general_rejected_vs_unknown_and_stale_epoch() {
        let (mut state,old)=general_fixture();let mut w=GeneralFlight::default();
        let scope=privacy_scope(&state);
        let Command::SaveGeneralProfile{ticket,values}=w.begin(&state,&old).unwrap() else {unreachable!()};
        w.saved(ticket,&values,&GeneralOutcome::Rejected("fixture denial".into()),scope,|_|panic!("no read or repeat on explicit rejection"));
        assert!(!w.active());
        let Command::SaveGeneralProfile{ticket,values}=w.begin(&state,&old).unwrap() else {unreachable!()};
        let mut read=None;
        assert!(w.saved(ticket,&values,&GeneralOutcome::Unconfirmed,scope,|cmd| read=Some(cmd)).unwrap().contains("Could not confirm"));
        let Command::ReadGeneralProfile{attempt,..}=read.unwrap() else {unreachable!()};
        w.bind(None);
        state.apply(&client::Event::LaunchEpoch{owner:17,epoch:5});
        let replacement=privacy_scope(&state); w.bind(replacement);
        let mut base=Some(old.clone());let mut draft=Some(old);
        assert!(w.finish(ticket,attempt,&Ok(values.clone()),replacement,&mut base,&mut draft).is_none());
        assert!(w.saved(ticket,&values,&GeneralOutcome::Accepted,replacement,|_|panic!("stale ACK")).is_none());
        assert!(w.retryable(replacement));
        assert!(matches!(w.read(replacement),Some(Command::ReadGeneralProfile{attempt,..}) if attempt.epoch==5));
    }

    #[test]
    fn profile_general_desktop_retry_button_only_reads_actual_frames() {
        // Locale is process-global. Isolate this real translated UI replay.
        const CHILD:&str="AURORA_M30U_DESKTOP_GENERAL_TEST";
        if std::env::var_os(CHILD).is_none() {
            let test=std::thread::current();let output=std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact",test.name().unwrap(),"--nocapture"]).env(CHILD,"1").output().unwrap();
            assert!(output.status.success() && String::from_utf8_lossy(&output.stdout).contains("M30U-general-buttons"),"{output:?}");
            return;
        }
        i18n::set_language(i18n::Lang::SimplifiedChinese);
        for scale in [1.0,1.5] {
            let (state,mut old)=general_fixture();
            old.startup_movies_owner=17;old.startup_movies_epoch=4;
            let (tx,mut rx)=tokio::sync::mpsc::unbounded_channel();
            let client=client::Client::from_sender(tx);
            let theme=Theme::default();let local=local::LocalState::default();let mut registry=extensions::Registry::default();
            let mut actions=Vec::new();let mut cx=Ctx::new(&state,&local,&theme,scale,&client,&mut registry,&mut actions);
            let mut profile=Profile::default();
            profile.edit.privacy.bind(privacy_scope(&state));profile.edit.asked=true;
            profile.edit.base=Some(old.clone());profile.edit.draft=Some(ProfileEdit{persona_name:" Edited ".into(),..old});
            let ctx=egui::Context::default();ctx.options_mut(|o|o.max_passes=1.try_into().unwrap());
            let mut textures=crate::test_textures::FrameTextures::default();
            let mut now=1.0;
            let mut render=|p:&mut Profile,c:&mut Ctx,events:Vec<egui::Event>|{
                now+=0.12;
                let mut input=egui::RawInput{focused:true,screen_rect:Some(Rect::from_min_size(pos2(0.,0.),vec2(1250.,1650.))),time:Some(now),events,..Default::default()};
                input.viewports.entry(egui::ViewportId::ROOT).or_default().native_pixels_per_point=Some(scale);
                let mut out=ctx.run_ui(input,|ui|p.edit_general(ui,&theme,c));
                textures.with_frame(&mut out,|_,out|out.shapes.iter().filter_map(|s|match &s.shape{
                    egui::Shape::Text(t)=>Some((t.galley.job.text.clone(),t.pos+t.galley.rect.center().to_vec2())), _=>None
                }).collect::<Vec<_>>())
            };
            // w::button paints an icon and its label as one text job.
            let locate=|labels:&[(String,egui::Pos2)],label:&str|labels.iter()
                .find(|(s,_)|s==label || s.rsplit_once("  ").is_some_and(|(_,l)|l==label)).map(|(_,p)|*p);
            let click=|pos,down|vec![egui::Event::PointerMoved(pos),egui::Event::PointerButton{pos,button:egui::PointerButton::Primary,pressed:down,modifiers:egui::Modifiers::NONE}];
            render(&mut profile,&mut cx,vec![]);
            let labels=render(&mut profile,&mut cx,vec![]);
            let save=locate(&labels,t!("Save")).expect("visible Save");
            render(&mut profile,&mut cx,click(save,true));render(&mut profile,&mut cx,click(save,false));
            let mut capture=||{let mut v=Vec::new();while let Ok(c)=rx.try_recv(){v.push(c)}v};
            let mut sent=capture();
            let i=sent.iter().position(|c|matches!(c,Command::SaveGeneralProfile{..})).expect("button posts");
            let Command::SaveGeneralProfile{ticket,values}=sent.remove(i) else{unreachable!()};
            assert!(!sent.iter().any(|c|matches!(c,Command::SaveProfileInfo(..)|Command::SaveGeneralProfile{..})));
            profile.edit_event(&client::Event::GeneralProfileSaved{ticket,values:values.clone(),outcome:GeneralOutcome::Accepted},&mut cx);
            let sent=capture();assert_eq!(sent.len(),1);
            let Command::ReadGeneralProfile{attempt,..}=sent[0] else{panic!()};
            // A pending read must not steal focus from someone continuing to edit.
            let labels=render(&mut profile,&mut cx,vec![]);
            let name=locate(&labels," Edited ").expect("visible draft name");
            render(&mut profile,&mut cx,click(name,true));render(&mut profile,&mut cx,click(name,false));
            let focused=ctx.memory(|m| m.focused()).expect("draft name focused");
            profile.edit.draft.as_mut().unwrap().theme = "independent draft".into();
            profile.edit_event(&client::Event::GeneralProfileRead{write:ticket,attempt,result:Err("fixture offline".into())},&mut cx);
            let labels=render(&mut profile,&mut cx,vec![]);
            assert!(locate(&labels,t!("Save")).is_none());
            assert_eq!(ctx.memory(|m|m.focused()),Some(focused),"read failure must preserve text focus");
            assert_eq!(profile.edit.base.as_ref().unwrap().persona_name,"Original");
            assert_eq!(profile.edit.draft.as_ref().unwrap().persona_name," Edited ");
            render(&mut profile,&mut cx,vec![egui::Event::Text("_more_".into())]);
            assert!(profile.edit.draft.as_ref().unwrap().persona_name.contains("_more_"),"typing still edits name");
            assert_eq!(profile.edit.draft.as_ref().unwrap().real_name,"");
            let retry=locate(&labels,t!("Retry")).expect("read-only retry beside existing draft");
            render(&mut profile,&mut cx,click(retry,true));render(&mut profile,&mut cx,click(retry,false));
            let sent=capture();assert!(matches!(&sent[..],[Command::ReadGeneralProfile{write,..}] if *write==ticket));
            let Command::ReadGeneralProfile{attempt:retry_attempt,..}=sent[0] else{unreachable!()};
            let mut canonical=values;
            canonical.name="Canonical".into();
            profile.edit_event(&client::Event::GeneralProfileRead{write:ticket,attempt:retry_attempt,result:Ok(canonical)},&mut cx);
            assert_eq!(profile.edit.base.as_ref().unwrap().persona_name,"Canonical");
            assert!(profile.edit.draft.as_ref().unwrap().persona_name.contains("_more_"),"new delta survives readback");
            capture(); // The successful read can refresh the profile preview.
            render(&mut profile,&mut cx,vec![]);
            let labels=render(&mut profile,&mut cx,vec![]);
            let cancel=locate(&labels,t!("Cancel")).expect("Cancel after verified read");
            render(&mut profile,&mut cx,click(cancel,true));render(&mut profile,&mut cx,click(cancel,false));
            let draft=profile.edit.draft.as_ref().unwrap();
            assert_eq!((&*draft.persona_name,&*draft.theme),("Canonical","independent draft"));
            assert!(!capture().iter().any(|c|matches!(c,Command::SaveGeneralProfile{..}|Command::SaveProfileInfo(..))));
        }
        println!("M30U-general-buttons");
    }

    #[test]
    fn cancelled_preview_rebases_only_untouched_fields_on_delayed_refresh() {
        let committed = ProfileEdit {
            summary: "saved \u{65e5}\u{672c}\u{8a9e}".into(),
            persona_name: "Original".into(),
            theme: "base theme".into(),
            privacy: ProfilePrivacy { profile: 1, ..Default::default() },
            ..Default::default()
        };
        let mut base = Some(committed.clone());
        let mut draft = committed.clone();
        draft.summary = "discarded \u{1f31f}".into();
        draft.persona_name = "discarded name".into();
        draft.theme = "independent draft".into();
        cancel_general(&mut draft, &committed);
        assert_eq!(draft.summary, committed.summary);
        assert_eq!(draft.persona_name, committed.persona_name);
        assert_eq!(draft.theme, "independent draft");
        draft.summary = "new \u{7e41}\u{9ad4} \u{1f469}\u{200d}\u{1f4bb}".into();
        let mut draft = Some(draft);
        let mut fresh = committed;
        fresh.summary = "delayed prior summary \u{65e7}".into();
        fresh.persona_name = "Fresh untouched name".into();
        fresh.favorite_badge = 7;
        refresh_draft(&mut base, &mut draft, &fresh);
        assert_eq!(base.as_ref(), Some(&fresh));
        let mut draft = draft.unwrap();
        assert_eq!(draft.summary, "new \u{7e41}\u{9ad4} \u{1f469}\u{200d}\u{1f4bb}");
        assert_eq!(draft.persona_name, "Fresh untouched name");
        assert_eq!(draft.theme, "independent draft");
        assert_eq!(draft.favorite_badge, 7);
        assert_eq!(draft.privacy.profile, 1);
        cancel_general(&mut draft, base.as_ref().unwrap());
        assert_eq!(draft.summary, fresh.summary);
        assert_eq!(draft.theme, "independent draft");
    }

    #[test]
    fn cancel_only_restores_general_and_refresh_keeps_other_drafts() {
        let old = ProfileEdit { summary: "old".into(), ..Default::default() };
        let mut base = Some(old.clone());
        let mut d = old.clone();
        d.summary = "unsaved".into();
        d.real_name = "fixture".into();
        d.country = "AA".into();
        d.theme = "draft".into();
        d.equipped[1] = 42;
        d.privacy.games = 1;
        cancel_general(&mut d, &old);
        assert_eq!(d.summary, "old");
        assert!(d.country.is_empty() && d.real_name.is_empty());
        assert_eq!(d.privacy.games, 1);
        let mut draft = Some(d);
        let fresh = ProfileEdit { summary: "fresh".into(), favorite_badge: 7, ..Default::default() };
        refresh_draft(&mut base, &mut draft, &fresh);
        let d = draft.unwrap();
        assert_eq!(base.as_ref(), Some(&fresh));
        assert_eq!((d.theme.as_str(), d.equipped[1]), ("draft", 42));
        assert_eq!((d.summary.as_str(), d.favorite_badge), ("fresh", 7));
    }

    #[test]
    fn privacy_render_and_unrelated_edits_do_not_widen_visibility() {
        let before = ProfilePrivacy { profile: 3, games: 3, inventory: 3, gifts: 2, playtime: 2, friends: 3, comments: 1 };
        let mut p = before;
        restrict_children(before, &mut p);
        assert_eq!(p, before);
        p.comments = 2;
        restrict_children(before, &mut p);
        assert_eq!(p, ProfilePrivacy { comments: 2, ..before });
        p.profile = 1;
        restrict_children(before, &mut p);
        assert_eq!((p.games, p.playtime, p.friends, p.inventory, p.gifts), (1, 1, 1, 1, 1));
        let private = p;
        p.profile = 3;
        restrict_children(private, &mut p);
        assert_eq!(p, ProfilePrivacy { profile: 3, ..private });
    }

    #[test]
    fn profile_batch_two_views_and_reconnect() {
        let mut state = client::State::default();
        state.steam_id = 7;
        let mut desktop = SaveBatch::default();
        let mut big = SaveBatch::default();
        let item = || Command::EquipProfileItem { kind: 0, id: 11 };
        let flags = || Command::SetBackgroundFullScreen { id: 11, full: true };
        desktop.begin(&state, &[item()], vec![flags()]).unwrap();
        assert!(big.begin(&state.clone(), &[item()], vec![flags()]).is_err());
        let mut sent = Vec::new();
        assert_eq!(big.finish(ProfileSave::Item, &Ok(()), |c| sent.push(c)), None);
        assert_eq!(desktop.finish(ProfileSave::Theme, &Ok(()), |c| sent.push(c)), None);
        assert!(sent.is_empty());
        assert_eq!(desktop.finish(ProfileSave::Item, &Ok(()), |c| sent.push(c)), None);
        assert!(matches!(&sent[..], [Command::SetBackgroundFullScreen { id: 11, full: true }]));
        assert!(big.begin(&state, &[item()], vec![]).is_err());
        assert_eq!(desktop.finish(ProfileSave::BackgroundFlags, &Ok(()), |_| panic!()), Some(Ok(())));
        big.begin(&state, &[item()], vec![flags()]).unwrap();
        state.link = client::Link::Offline;
        assert!(big.interrupt());
        assert_eq!(big.finish(ProfileSave::Item, &Ok(()), |_| panic!()), None);
        assert!(desktop.begin(&state, &[item()], vec![]).is_err());
        state.link = client::Link::Online;
        desktop.begin(&state, &[item()], vec![]).unwrap();
        assert_eq!(desktop.finish(ProfileSave::Item, &Err("failed".into()), |_| panic!()), Some(Err("failed")));
        assert!(!desktop.active());
    }

    #[test]
    fn profile_batch_partial_failure_never_reports_success() {
        let mut state = client::State::default();
        state.steam_id = 7;
        let mut batch = SaveBatch::default();
        for first_fails in [true, false] {
            let now = [2, 3].map(|kind| Command::EquipProfileItem { kind, id: 22 });
            batch.begin(&state, &now, vec![]).unwrap();
            for failed in [first_fails, !first_fails] {
                let result = if failed { Err("failed".to_owned()) } else { Ok(()) };
                let ack = batch.finish(ProfileSave::Item, &result, |_| panic!());
                assert_eq!(ack, failed.then_some(Err("failed")));
            }
            assert!(!batch.active());
        }
    }

    #[test]
    fn profile_batch_fresh_snapshot_preserves_other_view_same_field() {
        let old = ProfileEdit { summary: "base".into(), ..Default::default() };
        let mut desktop = Some(ProfileEdit { summary: "desktop".into(), ..old.clone() });
        let mut big = Some(ProfileEdit { summary: "big".into(), ..old.clone() });
        let mut base_a = Some(old.clone());
        let mut base_b = Some(old.clone());
        let mut fresh = desktop.clone().unwrap();
        fresh.privacy.games = 1;
        refresh_draft(&mut base_a, &mut desktop, &fresh);
        refresh_draft(&mut base_b, &mut big, &fresh);
        assert_eq!(base_a, desktop);
        assert_eq!(base_b.as_ref(), Some(&fresh));
        assert_eq!(big.as_ref().unwrap().summary, "big");
        assert_eq!(big.as_ref().unwrap().privacy.games, 1);
        assert_ne!(big, base_b);
        // A reconnect refresh must not turn the unsent draft into a saved base.
        refresh_draft(&mut base_b, &mut big, &fresh);
        assert_ne!(big, base_b);
    }

    #[test]
    fn unrelated_reply_cannot_release_a_background_followup() {
        let mut pending = vec![ProfileSave::Item];
        assert!(!acknowledge(&mut pending, ProfileSave::Privacy));
        assert!(!acknowledge(&mut pending, ProfileSave::Theme));
        assert!(acknowledge(&mut pending, ProfileSave::Item));
        assert!(!acknowledge(&mut pending, ProfileSave::Item));
    }

    #[test]
    fn m26e_privacy_receipt_needs_current_matching_read_and_releases_lease() {
        use std::time::{Duration, Instant};
        let before = ProfilePrivacy { profile: 3, games: 2, playtime: 1, friends: 2,
            inventory: 2, gifts: 1, comments: 0 };
        let desired = ProfilePrivacy { games: 1, ..before };
        let current = Some((42, 9));
        let mut flight = PrivacyFlight::default();
        assert!(flight.bind(current));
        assert!(!flight.ready());
        assert_eq!(flight.observe(Some(before)), None);
        assert!(flight.ready());
        let now = Instant::now();
        let latch = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(true));
        flight.lease = Some(Lease(latch.clone()));
        flight.phase = PrivacyPhase::Saving(desired, now);
        assert_eq!(flight.observe(Some(desired)), None);
        assert!(flight.pending());
        assert!(flight.received_save());
        assert!(!flight.received_save());
        assert_eq!(flight.observe(Some(before)), Some(false));
        assert!(!latch.load(std::sync::atomic::Ordering::Relaxed));
        flight.phase = PrivacyPhase::Saving(desired, now);
        assert!(flight.expire(now + Duration::from_secs(30)));
        assert!(!flight.received_save());
        assert!(flight.bind(Some((42, 10))));
        let stale = ProfileEdit { privacy: desired, startup_movies_epoch: 9, ..Default::default() };
        assert_eq!(observed_privacy(&stale, flight.scope), None);
        let other_owner = ProfileEdit { startup_movies_epoch: 10, startup_movies_owner: 99, ..stale.clone() };
        assert_eq!(observed_privacy(&other_owner, flight.scope), None);
        let current_read = ProfileEdit { startup_movies_epoch: 10, ..stale };
        assert_eq!(observed_privacy(&current_read, flight.scope), Some(desired));
        assert!(!flight.ready());
        flight.observe(observed_privacy(&current_read, flight.scope));
        assert!(flight.ready());
    }

    #[test]
    fn m29c_badges_single_flight_retries_and_resets() {
        use client::{Event, Link};
        let mut request = BadgeRequest::default();
        let mut state = client::State::default();
        state.steam_id = 42;
        state.link = Link::Offline;
        assert!(request.start(state.online(), state.steam_id).is_none());

        state.link = Link::Online;
        assert!(matches!(request.start(state.online(), state.steam_id),
            Some(Command::LoadBadges { steam_id: 42 })));
        assert!(request.start(state.online(), state.steam_id).is_none());

        request.observe(&Event::Badges { steam_id: 66, result: Err("other owner".into()) });
        assert!(request.pending(42));
        request.observe(&Event::Badges { steam_id: 42, result: Err("fixture failure".into()) });
        assert!(!request.pending(42));
        assert!(request.start(state.online(), state.steam_id).is_some());
        assert!(request.start(state.online(), state.steam_id).is_none());

        for link in [Link::Offline, Link::Reconnecting { attempt: 1, retry_in: 1 }] {
            state.link = link;
            request.observe(&Event::Link(link));
            assert!(!request.pending(42));
            assert!(request.start(state.online(), state.steam_id).is_none());
            state.link = Link::Online;
            assert!(request.start(state.online(), state.steam_id).is_some());
        }

        request.observe(&Event::LoggedIn { steam_id: 84, account: "fixture".into() });
        assert!(!request.pending(42));
        state.steam_id = 84;
        assert!(matches!(request.start(state.online(), state.steam_id),
            Some(Command::LoadBadges { steam_id: 84 })));
        request.observe(&Event::Badges { steam_id: 42, result: Err("late".into()) });
        assert!(request.pending(84));
    }

    #[test]
    fn m29c_privacy_refresh_waits_for_authenticated_readback() {
        use std::time::{Duration, Instant};
        let mut flight = PrivacyFlight::default();
        let now = Instant::now();
        let mut state = client::State::default();
        state.steam_id = 42;
        state.launch_epoch = 9;
        state.account = "demo".into();
        assert!(!flight.begin_refresh(privacy_scope(&state), now));

        state.account = "fixture".into();
        let scope = privacy_scope(&state);
        assert_eq!(scope, Some((42, 9)));
        assert!(flight.bind(scope));
        assert!(!flight.begin_refresh(Some((42, 8)), now));
        assert!(flight.begin_refresh(scope, now));
        assert!(flight.pending());
        assert!(!flight.ready());
        assert!(!flight.begin_refresh(scope, now));
        assert!(!flight.received_save());
        assert!(!flight.expire(now + Duration::from_secs(29)));

        let before = ProfilePrivacy { profile: 3, games: 2, playtime: 2, friends: 2,
            inventory: 2, gifts: 1, comments: 0 };
        assert!(!flight.begin(&state, before));
        let prior = ProfileEdit { privacy: before, startup_movies_epoch: 8, startup_movies_owner: 42, ..Default::default() };
        assert!(!flight.accepts_profile_edit(&Ok(prior.clone())));
        let foreign = ProfileEdit { startup_movies_epoch: 9, startup_movies_owner: 84, ..prior.clone() };
        assert!(!flight.accepts_profile_edit(&Ok(foreign)));
        assert!(flight.pending());

        let read = ProfileEdit { startup_movies_epoch: 9, ..prior };
        assert!(flight.accepts_profile_edit(&Ok(read.clone())));
        assert_eq!(flight.observe(observed_privacy(&read, scope)), None);
        assert!(flight.ready() && !flight.pending());

        assert!(flight.begin_refresh(scope, now));
        assert!(flight.accepts_profile_edit(&Err("fixture failure".into())));
        assert_eq!(flight.observe(None), None);
        assert!(!flight.ready() && !flight.pending());
        assert!(flight.begin_refresh(scope, now));
        assert!(flight.expire(now + Duration::from_secs(30)));
        assert!(!flight.ready() && !flight.pending());
        assert!(flight.begin_refresh(scope, now));
        assert!(flight.bind(None));
        assert!(!flight.ready() && !flight.pending());
    }

    #[test]
    fn m29c_desktop_widens_only_inherited_nonprivate_children() {
        let before = ProfilePrivacy { profile: 3, games: 2, playtime: 2, friends: 2,
            inventory: 2, gifts: 2, comments: 0 };
        let mut all_public_parents = ProfilePrivacy { games: 3, inventory: 3, ..before };
        let mut big_picture = all_public_parents;
        restrict_children(before, &mut big_picture);
        assert_eq!((big_picture.playtime, big_picture.gifts), (2, 2));

        desktop_restrict_children(before, &mut all_public_parents);
        assert_eq!((all_public_parents.playtime, all_public_parents.gifts), (3, 3));

        let private_child = ProfilePrivacy { playtime: 1, ..before };
        let mut changed = ProfilePrivacy { games: 3, inventory: 3, ..private_child };
        desktop_restrict_children(private_child, &mut changed);
        assert_eq!((changed.playtime, changed.gifts), (1, 3));
        let mut made_private = ProfilePrivacy { games: 3, inventory: 3, gifts: 1, ..before };
        desktop_restrict_children(before, &mut made_private);
        assert_eq!((made_private.playtime, made_private.gifts), (3, 1));

        let private_parents = ProfilePrivacy { games: 1, playtime: 1, inventory: 1, gifts: 1, ..before };
        let mut changed = ProfilePrivacy { games: 3, inventory: 3, ..private_parents };
        desktop_restrict_children(private_parents, &mut changed);
        assert_eq!((changed.playtime, changed.gifts), (1, 1));
        changed = ProfilePrivacy { comments: 1, ..before };
        desktop_restrict_children(before, &mut changed);
        assert_eq!(changed, ProfilePrivacy { comments: 1, ..before });
        changed = ProfilePrivacy { profile: 1, ..before };
        desktop_restrict_children(before, &mut changed);
        assert_eq!((changed.games, changed.playtime, changed.inventory, changed.gifts), (1, 1, 1, 1));
    }

    #[test]
    fn maps_edit_sections_and_badge_ids() {
        assert_eq!(Section::from_arg(""), Section::General);
        assert_eq!(Section::from_arg("avatar"), Section::Avatar);
        assert_eq!(Section::from_arg("background"), Section::Background);
        assert_eq!(Section::from_arg("miniprofile"), Section::MiniProfile);
        assert_eq!(Section::from_arg("theme"), Section::Theme);
        assert_eq!(Section::from_arg("badge"), Section::Badge);
        assert_eq!(Section::from_arg("favoritebadge"), Section::Badge);
        assert_eq!(Section::from_arg("privacy"), Section::Privacy);
        assert_eq!(Section::from_arg("settings"), Section::Privacy);

        assert_eq!(community_badge_id("https://steamcommunity.com/profiles/76561197960265729/badges/2"), Some(2));
        assert_eq!(community_badge_id("https://steamcommunity.com/id/x/badges/13/"), Some(13));
        assert_eq!(community_badge_id("https://steamcommunity.com/profiles/1/gamecards/413150/"), None);
    }

    #[test]
    fn avatar_editor_large_inventory_and_late_picker_desktop() {
        use std::cell::Cell;
        use std::path::PathBuf;
        use std::sync::mpsc;

        let items: Vec<ProfileItemChoice> = (1..=5_000)
            .map(|i| ProfileItemChoice {
                id: i as u64,
                name: format!("Frame #{i}"),
                image: format!("fixture://frame/{i}.png"),
                app_id: 0,
                large: String::new(),
                movie: String::new(),
                app_name: String::new(),
            })
            .collect();
        let theme = Theme::default();
        let tile = vec2(88.0, 88.0);
        let screen = Rect::from_min_max(pos2(0.0, 0.0), pos2(800.0, 600.0));

        // Collapsed grid visits only the first row, never the full 5,000-item catalog.
        let collapsed_draws = Cell::new(0usize);
        let ctx = egui::Context::default();
        let mut output = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            item_grid(
                ui,
                &theme,
                &items,
                0,
                "",
                tile,
                false,
                false,
                &|_ui, _r, _it| {
                    collapsed_draws.set(collapsed_draws.get() + 1);
                },
                &|_ui, _r| {},
            );
        });
        crate::test_textures::finish_frame(&ctx, &mut output);
        assert!(collapsed_draws.get() <= 10, "collapsed item_grid drew {} items", collapsed_draws.get());

        // Expanded grid virtualizes to visible + prefetch rows only.
        let expanded_draws = Cell::new(0usize);
        let mut output = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            item_grid(
                ui,
                &theme,
                &items,
                0,
                "",
                tile,
                false,
                true,
                &|_ui, _r, _it| {
                    expanded_draws.set(expanded_draws.get() + 1);
                },
                &|_ui, _r| {},
            );
        });
        crate::test_textures::finish_frame(&ctx, &mut output);
        assert!(expanded_draws.get() > 0 && expanded_draws.get() < 200, "expanded item_grid drew {} of 5000 items", expanded_draws.get());

        // Delayed picker: leaving page (frame gap > 1) or account switch drops late reply; same scope confirms once.
        let mut state = client::State::default();
        state.apply(&client::Event::LoggedIn { steam_id: 77, account: "desktop-one".into() });
        state.apply(&client::Event::LaunchEpoch { owner: 77, epoch: 3 });
        state.apply(&client::Event::Link(client::Link::Online));
        let scope = AvatarPickerScope::current(&state, 1, 0).unwrap();

        let mut picker = AvatarPicker::default();
        let (tx_gap, rx_gap) = mpsc::sync_channel(1);
        assert!(picker.start_with(scope, 10, rx_gap));
        tx_gap.send(Some(PathBuf::from("synthetic/left-page.png"))).unwrap();
        assert_eq!(picker.poll(Some(scope), 12), None, "frame gap (left edit page) must drop late reply");
        assert!(!picker.pending());

        let (tx_acct, rx_acct) = mpsc::sync_channel(1);
        assert!(picker.start_with(scope, 20, rx_acct));
        tx_acct.send(Some(PathBuf::from("synthetic/old-account.png"))).unwrap();
        state.apply(&client::Event::LoggedIn { steam_id: 88, account: "desktop-two".into() });
        state.apply(&client::Event::LaunchEpoch { owner: 88, epoch: 4 });
        state.apply(&client::Event::Link(client::Link::Online));
        let scope_two = AvatarPickerScope::current(&state, 1, 0).unwrap();
        assert_eq!(picker.poll(Some(scope_two), 21), None, "account switch must drop late reply");

        let (tx_ok, rx_ok) = mpsc::sync_channel(1);
        assert!(picker.start_with(scope_two, 30, rx_ok));
        assert_eq!(picker.poll(Some(scope_two), 31), None);
        tx_ok.send(Some(PathBuf::from("synthetic/ok.png"))).unwrap();
        assert_eq!(picker.poll(Some(scope_two), 32), Some(PathBuf::from("synthetic/ok.png")));
        assert_eq!(picker.poll(Some(scope_two), 33), None);
    }
}
