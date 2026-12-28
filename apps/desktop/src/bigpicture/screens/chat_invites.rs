//! Render structured game invites, including invitations without a text body.
//! Only navigate locally. The existing friend page owns explicit join actions.
use super::{AppId, BigPicture, ChatTarget, Frame, Id, Page, Ui, compact_row, icons};
use crate::bigpicture::steam_skin::SpPalette;
use crate::bigpicture::steam_ui::modals::zoo;
use egui::{Rect, pos2, vec2};
use i18n::t;
use model::{GameInvite, InstallState, PersonaState, Relationship, SteamId};

/// Game lobby/session invitations older than 30 minutes are treated as expired.
const INVITE_MAX_AGE_SECS: u64 = 30 * 60;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct Card {
    from: SteamId,
    app: AppId,
    time: u64,
    ordinal: u32,
    // Direct invites can target different lobbies in the same second.
    destination: u64,
    friend: bool,
}

fn caption(state: &client::State, app: AppId) -> String {
    let name = state.app_name(app).map(str::trim).filter(|name| !name.is_empty())
        .map(str::to_owned).unwrap_or_else(|| t!("App {id}", id = app));
    t!("Game invitation · {game}", game = name)
}

const RUN_LINK: &str = "steam://run/";

// Only structured invites use this path. Normalize ASCII scheme markers
// before calling the shared, case-sensitive argument redactor.
fn normalize_run_links(text: &str) -> std::borrow::Cow<'_, str> {
    let mut out = std::borrow::Cow::Borrowed(text);
    for (at, word) in text.as_bytes().windows(RUN_LINK.len()).enumerate() {
        if word != RUN_LINK.as_bytes() && word.eq_ignore_ascii_case(RUN_LINK.as_bytes()) {
            out.to_mut()[at..at + word.len()].make_ascii_lowercase();
        }
    }
    out
}

fn bare_link(text: &str, app: AppId) -> Option<(&str, &str)> {
    let id = app.to_string();
    let mut rest = text;
    while let Some((_, link)) = rest.split_once(RUN_LINK) {
        let end = link.find(char::is_whitespace).unwrap_or(link.len());
        if let Some(after) = link.strip_prefix(&id)
            && after.starts_with(|ch: char| !ch.is_ascii() && !ch.is_whitespace())
            && !link[..end].contains("//")
        {
            return Some((&text[..text.len() - link.len() - RUN_LINK.len()], after));
        }
        // A protocol marker inside another link's payload is not a second invitation.
        rest = &link[end..];
    }
    None
}

pub(super) fn body(state: &client::State, text: &str, invite: Option<&GameInvite>) -> String {
    let display = super::chat_history::sanitize_display_text;
    let Some(invite) = invite else {
        return display(text);
    };
    let normalized = normalize_run_links(text);
    let text = normalized.as_ref();
    // A parsed zero AppID is not actionable. Do not fall back to displaying
    // its raw launch arguments in either a direct or a group conversation.
    if invite.app_id == 0 {
        let out = crate::builtin::chat_render::replace_game_links(text, t!("Unavailable"))
            .unwrap_or_else(|| text.to_owned());
        return display(&out);
    }
    let label = caption(state, invite.app_id);
    // The model parses decimal AppID digits, then an optional "//" payload.
    // Chinese prose often starts immediately after a bare AppID. Preserve it,
    // but keep payload-bearing links on the existing redaction path.
    let out = if invite.connect.is_empty() && let Some((before, after)) = bare_link(text, invite.app_id) {
        let prefix = crate::builtin::chat_render::replace_game_links(before, "");
        let suffix = crate::builtin::chat_render::replace_game_links(after, "");
        format!("{}{label}{}", prefix.as_deref().unwrap_or(before), suffix.as_deref().unwrap_or(after))
    } else if let Some(body) = crate::builtin::chat_render::replace_game_links(text, &label) {
        body
    } else if text.trim().is_empty() {
        label
    } else {
        format!("{text}\n{label}")
    };
    display(&out)
}

/// Previews are not the transcript. Fail closed before looking up the game or
/// formatting an invite payload, even for a structured invite with empty text.
pub(super) fn redacted_preview(
    state: &client::State, text: &str, invite: Option<&GameInvite>, hide_chat_previews: bool,
) -> String {
    if hide_chat_previews {
        return if invite.is_some() { t!("Message preview hidden").to_owned() }
            else { super::chat_history::preview_text(text, true) };
    }
    if invite.is_none() { return super::chat_history::preview_text(text, false); }
    super::chat_history::preview_text(&body(state, text, invite), false)
}

pub(super) fn visible(m: &model::GroupMessage) -> bool {
    !m.deleted && (super::chat_history::has_display_text(&m.text)
        || m.invite.as_ref().is_some_and(|inv| inv.app_id != 0)
        || m.group_invite.is_some())
}

pub(super) fn group_body(state: &client::State, text: &str, game: Option<&GameInvite>,
    group: Option<&model::GroupInviteRef>, private: bool) -> String
{
    let Some(group) = group else { return body(state, text, game); };
    if private { return t!("Message preview hidden").to_owned(); }
    // The reference is never a generic clickable URL, clipboard code or raw
    // invite markup. Preserve non-invite prose while removing invite links
    // and the exact opaque code, including a code repeated outside the URL.
    let mut clean = body(state, text, game);
    let mut prose = String::new();
    for word in clean.split_inclusive(char::is_whitespace) {
        let lower = word.to_ascii_lowercase();
        if lower.contains("s.team/chat/") || lower.contains("steamcommunity.com/chat/invite/")
            || lower.contains("[invite") || lower.contains("invitecode=")
            || lower.contains("chatgroupid=") { continue; }
        prose.push_str(word);
    }
    clean = prose;
    if let model::GroupInviteRef::Link { code } = group {
        if !code.is_empty() { clean = clean.replace(code, ""); }
    }
    let clean = super::chat_history::sanitize_display_text(&clean);
    let label = t!("GROUP CHAT INVITE");
    if clean.trim().is_empty() { label.to_owned() } else { format!("{clean}\n{label}") }
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct GroupInviteLogin { owner: SteamId, login: u64, epoch: u64 }

impl std::fmt::Debug for GroupInviteLogin {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // Widget IDs still hash the full identity; diagnostic text must not expose it.
        f.write_str("GroupInviteLogin { .. }")
    }
}

impl GroupInviteLogin {
    fn from_frame(f: &Frame<'_>) -> Option<Self> {
        let owner = f.app.state.steam_id;
        let login = f.app.qam_identity_epochs().0;
        let epoch = f.app.state.launch_epoch;
        (!f.app.demo && !f.app.exiting && f.app.state.online()
            && f.app.state.phase == client::state::Phase::LoggedIn
            && owner != 0 && login != 0 && epoch != 0).then_some(Self { owner, login, epoch })
    }
}

#[derive(Clone, PartialEq, Eq)]
pub(super) struct GroupInviteTicket {
    login: GroupInviteLogin,
    target: ChatTarget,
    from: SteamId,
    time: u64,
    ordinal: u32,
    index: usize,
    text_identity: u64,
    reference: model::GroupInviteRef,
}
impl GroupInviteTicket {
    fn new(login: Option<GroupInviteLogin>, target: ChatTarget, from: SteamId, time: u64,
        ordinal: u32, index: usize, text: &str, reference: Option<&model::GroupInviteRef>) -> Option<Self>
    {
        let login = login?;
        let reference = reference?.clone();
        if from == 0 || from == login.owner || time == 0 { return None; }
        match &reference {
            model::GroupInviteRef::Direct { group_id, .. } if *group_id != 0 => {}
            model::GroupInviteRef::Link { code } if !code.is_empty() => {}
            _ => return None,
        }
        Some(Self { login, target, from, time, ordinal, index,
            text_identity: crate::builtin::chat_render::invite_tag(text), reference })
    }

    pub(super) fn widget_id(&self, phase: u8) -> Id {
        Id::unique(("bp-group-invite", self.login, self.target, self.from, self.time,
            self.ordinal, self.index, self.text_identity, self.ref_id(), phase))
    }

    fn ref_id(&self) -> u64 { crate::builtin::chat_render::invite_tag(&self.reference.key()) }

    fn live(&self, state: &client::State, login: Option<GroupInviteLogin>) -> bool {
        if login != Some(self.login) || state.steam_id != self.login.owner || state.launch_epoch != self.login.epoch
            || !state.online() || state.phase != client::state::Phase::LoggedIn || matches!(state.friends.get(&self.from),
            Some(Relationship::Blocked | Relationship::Ignored)) { return false; }
        let found = match self.target {
            ChatTarget::Friend(friend) => state.chats.get(&friend).and_then(|v| v.get(self.index))
                .and_then(|m| (m.friend == friend && friend == self.from && m.from == self.from)
                    .then(|| Self::new(login, self.target, m.from, m.time, 0, self.index, &m.text, m.group_invite.as_ref())))
                .flatten(),
            ChatTarget::Group(group, room) => state.chat_groups.get(&group)
                .filter(|g| g.id == group && g.channel(room).is_some_and(|c| !c.voice_allowed))
                .and_then(|_| state.group_messages.get(&(group, room)))
                .and_then(|v| v.get(self.index))
                .and_then(|m| (!m.deleted && m.server_msg.is_none() && m.group_id == group && m.chat_id == room)
                    .then(|| Self::new(login, self.target, m.from, m.time, m.ordinal, self.index, &m.text, m.group_invite.as_ref())))
                .flatten(),
        };
        found.as_ref() == Some(self)
    }

    fn matches_preview(&self, info: &model::GroupInviteInfo, now: u64) -> bool {
        now != 0 && info.key == self.reference.key() && info.group_id != 0 && info.chat_id != 0
            && !info.banned && (info.expires == 0 || now < u64::from(info.expires))
            && (info.kick_expires == 0 || now >= u64::from(info.kick_expires))
            && match &self.reference {
                model::GroupInviteRef::Direct { group_id, chat_id } =>
                    info.group_id == *group_id && (*chat_id == 0 || info.chat_id == *chat_id),
                model::GroupInviteRef::Link { .. } => true,
            }
    }
}

#[derive(Clone)]
enum GroupReviewPhase { Waiting, Preview(model::GroupInviteInfo), Denied, Sent(model::GroupInviteInfo) }
#[derive(Clone)]
struct GroupReview { ticket: GroupInviteTicket, at: std::time::Instant, phase: GroupReviewPhase,
    fence: Option<client::chat_groups::GroupInviteResolveFence> }
#[derive(Default, Clone)]
pub(super) struct GroupInviteUi {
    login: Option<GroupInviteLogin>,
    // Result API has only the reference key, not a per-message request nonce.
    // Never reuse a cached, abandoned, denied or already-issued reference this
    // login, nor overwrite another pending ticket. Bound memory fail-closed.
    used: Vec<u64>,
    review: Option<GroupReview>,
    frame: Option<u64>,
    presented: Option<(Id, u64)>,
}
const GROUP_INVITE_LOOKUP_WAIT: std::time::Duration = std::time::Duration::from_secs(30);

impl GroupInviteUi {
    fn key(_in_game: bool) -> Id { Id::unique("bp-group-invite-ui") }

    pub(super) fn begin(bp: &BigPicture, ui: &Ui, f: &Frame<'_>, target: ChatTarget, active: bool) -> Self {
        let login = GroupInviteLogin::from_frame(f);
        let frame = ui.ctx().cumulative_frame_nr();
        let mut this = ui.ctx().data(|d| d.get_temp::<Self>(Self::key(bp.in_game()))).unwrap_or_default();
        if login.is_some() && this.login != login {
            // Do not resurrect state or use a cache from another login. An
            // offline gap alone must not enable reissuance of the same ref.
            this = Self { login, ..Default::default() };
        }
        let active = active && login.is_some();
        let continuous = this.frame.is_some_and(|prev| prev == frame || prev.checked_add(1) == Some(frame));
        if !active || !continuous || this.review.as_ref().is_some_and(|r|
            r.ticket.target != target || !r.ticket.live(&f.app.state, login)) {
            this.review = None;
            this.presented = None;
        }
        this.frame = active.then_some(frame);
        if let Some(review) = this.review.as_mut() {
            if matches!(review.phase, GroupReviewPhase::Waiting) {
                let age = review.at.elapsed();
                use client::chat_groups::GroupInviteResolveStatus as Status;
                let status = review.fence.map(|f| f.observe()).unwrap_or(Status::Ambiguous);
                if age >= GROUP_INVITE_LOOKUP_WAIT || status == Status::Ambiguous {
                    review.phase = GroupReviewPhase::Denied;
                } else if status == Status::Ready
                    && let Some(receipt) = f.app.state.group_invite_previews.get(&review.ticket.reference.key()) {
                    review.phase = match receipt {
                        Ok(info) if review.ticket.matches_preview(info, super::now_unix()) => GroupReviewPhase::Preview(info.clone()),
                        _ => GroupReviewPhase::Denied,
                    };
                } else {
                    ui.ctx().request_repaint_after(std::time::Duration::from_millis(100)
                        .min(GROUP_INVITE_LOOKUP_WAIT.saturating_sub(age)));
                }
            } else if let GroupReviewPhase::Sent(info) = &review.phase {
                if Self::open_member(&f.app.state, info) && Self::info_is_current(&f.app.state, &review.ticket, info, super::now_unix()) {
                    // A current membership publication, not queue admission, enables navigation.
                    review.phase = GroupReviewPhase::Preview(info.clone());
                } else if review.at.elapsed() >= GROUP_INVITE_LOOKUP_WAIT {
                    review.phase = GroupReviewPhase::Denied;
                } else {
                    ui.ctx().request_repaint_after(GROUP_INVITE_LOOKUP_WAIT.saturating_sub(review.at.elapsed()));
                }
            }
        }
        this
    }

    pub(super) fn store(mut self, bp: &BigPicture, ui: &Ui) {
        if self.presented.is_some_and(|(id, _)| bp.focus.current != Some(id)) {
            self.presented = None;
        }
        ui.ctx().data_mut(|d| d.insert_temp(Self::key(bp.in_game()), self));
    }

    fn new_operation(&mut self, id: Id, frame: u64, focused: bool, hit: bool) -> bool {
        let stable = self.presented.is_some_and(|(key, first)| key == id && first < frame);
        // A focus/action transition needs a neutral, visible frame before a
        // fresh activation. A pressed/released pointer on the old action
        // cannot arm the new Join/Open action.
        if focused && !hit && !stable && self.presented.is_none_or(|(key, _)| key != id) {
            self.presented = Some((id, frame));
        }
        focused && hit && stable
    }

    pub(super) fn ticket(&self, target: ChatTarget, from: SteamId, time: u64,
        ordinal: u32, index: usize, text: &str, reference: Option<&model::GroupInviteRef>) -> Option<GroupInviteTicket>
    {
        GroupInviteTicket::new(self.login, target, from, time, ordinal, index, text, reference)
    }

    fn info_is_current(state: &client::State, ticket: &GroupInviteTicket,
        info: &model::GroupInviteInfo, now: u64) -> bool
    {
        ticket.matches_preview(info, now)
            && state.group_invite_previews.get(&ticket.reference.key()).and_then(|r| r.as_ref().ok())
                .is_some_and(|current| ticket.matches_preview(current, now)
                    && current.group_id == info.group_id && current.chat_id == info.chat_id
                    && current.expires == info.expires && current.kick_expires == info.kick_expires
                    && current.already_member == info.already_member)
            && state.chat_groups.get(&info.group_id).is_none_or(|g| {
                let perms = g.effective_permissions(model::steam_id_to_account(state.steam_id));
                g.id == info.group_id && g.channel(info.chat_id).is_some_and(|c| !c.voice_allowed)
                    && (perms.can_chat || perms.can_view_history)
            })
    }

    fn open_member(state: &client::State, info: &model::GroupInviteInfo) -> bool {
        state.chat_groups.get(&info.group_id).is_some_and(|g| {
            let perms = g.effective_permissions(model::steam_id_to_account(state.steam_id));
            g.id == info.group_id && g.channel(info.chat_id).is_some_and(|c| !c.voice_allowed)
                && (perms.can_chat || perms.can_view_history)
        })
    }

    // The label and focus id change between preview and join; an old press
    // cannot perform the new action. A group name is sanitized and never a code.
    pub(super) fn presentation(&self, state: &client::State, ticket: &GroupInviteTicket,
        active: bool) -> (u8, String)
    {
        if !active || !ticket.live(state, self.login) { return (0, t!("Unavailable").into()); }
        if let Some(r) = self.review.as_ref().filter(|r| &r.ticket == ticket) {
            return match &r.phase {
                GroupReviewPhase::Waiting => (2, t!("Loading invite…").into()),
                GroupReviewPhase::Denied => (0, t!("Group invitation unavailable").into()),
                GroupReviewPhase::Sent(_) => (0, t!("Join request pending").into()),
                GroupReviewPhase::Preview(info) if r.fence.is_some_and(|f|
                    f.observe() == client::chat_groups::GroupInviteResolveStatus::Ready)
                    && Self::info_is_current(state, ticket, info, super::now_unix()) => {
                    let name = super::chat_history::sanitize_display_text(&info.name);
                    let name = match &ticket.reference {
                        model::GroupInviteRef::Link { code } if !code.is_empty() => name.replace(code, ""),
                        _ => name,
                    };
                    if Self::open_member(state, info) { (4, format!("{name}\n{}", t!("Open group"))) }
                    else if info.already_member || state.chat_groups.contains_key(&info.group_id) {
                        (0, t!("Group membership or text permission not verified").into())
                    }
                    else { (3, format!("{name}\n{}", t!("Join group"))) }
                }
                _ => (0, t!("Group invitation expired").into()),
            };
        }
        if self.used.len() >= 256 || self.used.contains(&ticket.ref_id())
            || state.group_invite_previews.contains_key(&ticket.reference.key())
            || self.review.as_ref().is_some_and(|r| matches!(r.phase, GroupReviewPhase::Waiting | GroupReviewPhase::Sent(_))) {
            return (0, t!("Group invitation unavailable; review cannot be verified").into());
        }
        (1, t!("Preview invitation").into())
    }

    pub(super) fn activate(&mut self, bp: &mut BigPicture, ui: &Ui, f: &mut Frame<'_>,
        ticket: &GroupInviteTicket, phase: u8, id: Id, focused: bool, hit: bool, active: bool)
    {
        let frame = ui.ctx().cumulative_frame_nr();
        if !active || !self.new_operation(id, frame, focused, hit) || bp.focus.moved || ui.ctx().current_pass_index() != 0
            || ui.ctx().will_discard() || !bp.chat_visible(ticket.target, ui.ctx())
            || !ticket.live(&f.app.state, GroupInviteLogin::from_frame(f))
            || self.presentation(&f.app.state, ticket, active).0 != phase { return; }
        match phase {
            1 => {
                // A first explicit operation; no render-time resolution or join.
                self.used.push(ticket.ref_id());
                let fence = client::chat_groups::group_invite_resolve_fence(ticket.login.owner, &ticket.reference);
                self.review = Some(GroupReview { ticket: ticket.clone(), at: std::time::Instant::now(),
                    phase: if fence.is_some() { GroupReviewPhase::Waiting } else { GroupReviewPhase::Denied }, fence });
                if fence.is_some() {
                    f.app.client.send(client::Command::ResolveGroupInvite { invite: ticket.reference.clone() });
                }
            }
            3 | 4 => {
                let Some(review) = self.review.as_mut().filter(|r| &r.ticket == ticket) else { return; };
                let GroupReviewPhase::Preview(info) = &review.phase else { return; };
                let info = info.clone();
                if !Self::info_is_current(&f.app.state, ticket, &info, super::now_unix()) { return; }
                let member = Self::open_member(&f.app.state, &info);
                if phase == 4 && member {
                    self.review = None;
                    bp.open(Page::Chat(ChatTarget::Group(info.group_id, info.chat_id)), f.now);
                } else if phase == 3 && !member && !info.already_member {
                    // A group-wide direct invite is narrowed to the displayed
                    // text room; Link retains its exact code for server recheck.
                    let invite_code = match &ticket.reference {
                        model::GroupInviteRef::Link { code } => Some(code.clone()),
                        model::GroupInviteRef::Direct { .. } => None,
                    };
                    review.phase = GroupReviewPhase::Sent(info.clone());
                    review.at = std::time::Instant::now();
                    f.app.client.send(client::Command::JoinChatGroup {
                        group_id: Some(info.group_id), chat_id: Some(info.chat_id), invite_code,
                    });
                }
            }
            _ => {}
        }
        self.presented = None;
        ui.ctx().request_repaint();
    }
}

fn is_expired(invite_time: u64, now_unix: u64) -> bool {
    // A missing local clock or future-dated record cannot prove freshness.
    invite_time == 0 || now_unix.checked_sub(invite_time).is_none_or(|age| age > INVITE_MAX_AGE_SECS)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum GameAccess {
    Ready,
    NotInstalled,
    Unowned,
}

fn game_access(state: &client::State, local: &local::LocalState, app: AppId) -> GameAccess {
    if app == 0 {
        return GameAccess::Unowned;
    }
    let owned = state
        .apps
        .as_ref()
        .and_then(|apps| apps.get(&app))
        .is_some_and(|a| !a.is_dlc() && !local::is_music_kind(&a.kind));
    if !owned {
        return GameAccess::Unowned;
    }
    let installed = local
        .games
        .iter()
        .any(|g| g.app_id == app && g.state == InstallState::Installed);
    if installed {
        GameAccess::Ready
    } else {
        GameAccess::NotInstalled
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum InviteStatus {
    Joinable,
    NeedsInstall,
    NotOwned,
    ViewGame,
}

fn invite_status(card: &Card, access: GameAccess) -> InviteStatus {
    match access {
        GameAccess::Unowned => InviteStatus::NotOwned,
        GameAccess::NotInstalled => InviteStatus::NeedsInstall,
        GameAccess::Ready if card.friend => InviteStatus::Joinable,
        GameAccess::Ready => InviteStatus::ViewGame,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum InviteTarget {
    Friend(SteamId),
    Game(AppId),
    Store(AppId),
}

fn invite_destination(card: &Card, status: InviteStatus) -> InviteTarget {
    match status {
        InviteStatus::Joinable => InviteTarget::Friend(card.from),
        InviteStatus::NeedsInstall | InviteStatus::ViewGame => InviteTarget::Game(card.app),
        InviteStatus::NotOwned => InviteTarget::Store(card.app),
    }
}

fn primary_action_label(status: InviteStatus, decision: InviteDecision) -> &'static str {
    match status {
        InviteStatus::Joinable if decision == InviteDecision::Accepted => t!("View friend"),
        InviteStatus::Joinable => t!("Accept"),
        InviteStatus::NeedsInstall => t!("Not installed"),
        InviteStatus::NotOwned => t!("Store page"),
        InviteStatus::ViewGame => t!("Game details"),
    }
}

fn secondary_action_label(status: InviteStatus, decision: InviteDecision) -> &'static str {
    if status == InviteStatus::Joinable && decision == InviteDecision::Pending {
        t!("Decline")
    } else {
        t!("Dismiss")
    }
}

fn raw_tail(state: &client::State, target: ChatTarget) -> Option<(SteamId, u64, u32, &GameInvite)> {
    if state.steam_id == 0 || state.account == "demo" {
        return None;
    }
    // Only the current tail gets a shortcut. Older invitations remain readable.
    let (from, time, ordinal, invite) = match target {
        ChatTarget::Friend(id) => {
            let m = state.chats.get(&id)?.last()?;
            if m.friend != id || m.from != id { return None; }
            (m.from, m.time, 0, m.invite.as_ref()?)
        }
        ChatTarget::Group(group, room) => {
            let stored = state.chat_groups.get(&group)?;
            if room == 0 || group == 0 || stored.id != group { return None; }
            let channel = stored.channel(room).filter(|c| !c.voice_allowed)?;
            let m = state.group_messages.get(&(group, room))?.last()?;
            if !super::chat_history::group_history_current(
                Some((m.time, m.from)), channel.time_last_message, channel.accountid_last_message,
            ) {
                return None;
            }
            if m.deleted || m.server_msg.is_some() || (m.group_id, m.chat_id) != (group, room) { return None; }
            (m.from, m.time, m.ordinal, m.invite.as_ref()?)
        }
    };
    if from == 0 || from == state.steam_id || invite.app_id == 0 || time == 0 { return None; }
    Some((from, time, ordinal, invite))
}

fn invite_id(state: &client::State, target: ChatTarget) -> Option<Id> {
    let (from, time, ordinal, invite) = raw_tail(state, target)?;
    let destination = crate::builtin::chat_render::invite_tag(&invite.connect);
    Some(Id::unique(("bp-invite-id", state.steam_id, target, from, invite.app_id, time, ordinal, destination)))
}

fn latest_at(state: &client::State, target: ChatTarget, now_unix: Option<u64>) -> Option<Card> {
    if !state.online() || state.phase != client::state::Phase::LoggedIn {
        return None;
    }
    let (from, time, ordinal, invite) = raw_tail(state, target)?;
    if matches!(state.friends.get(&from), Some(Relationship::Blocked | Relationship::Ignored))
        || state.personas.get(&from).is_some_and(|p| p.steam_id != from || matches!(p.state, PersonaState::Offline | PersonaState::Invisible))
    {
        return None;
    }
    if now_unix.is_some_and(|now| is_expired(time, now)) {
        return None;
    }
    let friend = state.friends.get(&from) == Some(&Relationship::Friend)
        && state.personas.get(&from).is_some_and(|p| {
            p.steam_id == from && p.game_app_id == Some(invite.app_id)
                && !matches!(p.state, PersonaState::Offline | PersonaState::Invisible)
                && !invite.connect.is_empty() && p.join_args().as_deref() == Some(invite.connect.as_str())
        });
    let destination = crate::builtin::chat_render::invite_tag(&invite.connect);
    Some(Card { from, app: invite.app_id, time, ordinal, destination, friend })
}

#[cfg(test)]
fn latest(state: &client::State, target: ChatTarget) -> Option<Card> {
    latest_at(state, target, None)
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum InviteDecision {
    #[default]
    Pending,
    Accepted,
    Declined,
    Dismissed,
}

// Track only opaque hashes per surface so a same-account reconnect cannot act
// on an invite that was already at the tail before disconnecting, and
// declined/dismissed invites stay hidden until a fresh invite or account switch.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct InviteGuard {
    scope: Option<Id>,
    retired: Option<Id>,
    last_online: Option<Id>,
    // A re-ordered tail must not re-offer a previously dismissed lobby.
    // Bounded per-surface state contains only opaque IDs, never connect strings.
    decisions: [Option<(Id, InviteDecision)>; 16],
    focus_keys: Option<(Id, Id)>,
    presented: Option<(Id, u64)>,
    history_focus: Option<Id>,
    feedback: Option<(Id, std::time::Instant)>,
}

impl InviteGuard {
    fn allow(&mut self, scope: Id, online: bool, current: Option<Id>) -> bool {
        if self.scope != Some(scope) {
            *self = Self { scope: Some(scope), ..Self::default() };
        }
        if !online {
            self.retired = current.or(self.last_online).or(self.retired);
            self.last_online = None;
            return false;
        }
        let Some(id) = current else {
            // A refresh can temporarily empty the list. A cached tail returning
            // after that gap is not a new invitation or a new decision.
            return false;
        };
        if self.retired == Some(id) {
            return false;
        }
        if matches!(self.decision(id), InviteDecision::Declined | InviteDecision::Dismissed) {
            return false;
        }
        self.retired = None;
        self.last_online = Some(id);
        true
    }

    // A release from the previous card must not accept a different game/lobby
    // or a new action after ownership, account or live presence changed.
    fn already_presented(&mut self, action: Id, frame: u64) -> bool {
        if let Some((previous, first_frame)) = self.presented
            && previous == action && frame >= first_frame
        {
            return frame > first_frame;
        }
        self.presented = Some((action, frame));
        false
    }

    fn decision(&self, id: Id) -> InviteDecision {
        self.decisions.iter().flatten().find_map(|(key, decision)| (*key == id).then_some(*decision))
            .unwrap_or(InviteDecision::Pending)
    }

    fn record(&mut self, id: Id, decision: InviteDecision) {
        let end = self.decisions.iter().position(|entry| entry.is_some_and(|(key, _)| key == id))
            .unwrap_or(self.decisions.len() - 1);
        self.decisions[..=end].rotate_right(1);
        self.decisions[0] = Some((id, decision));
        self.feedback = matches!(decision, InviteDecision::Declined | InviteDecision::Dismissed)
            .then(|| (id, std::time::Instant::now()));
    }

    fn local_feedback(&self, current: Option<Id>, now: std::time::Instant) -> Option<(&'static str, std::time::Duration)> {
        let (id, start) = self.feedback?;
        if current != Some(id) { return None; }
        let remaining = std::time::Duration::from_secs(3).saturating_sub(now.saturating_duration_since(start));
        if remaining.is_zero() { return None; }
        let text = match self.decision(id) {
            InviteDecision::Declined => t!("Invitation declined on this device"),
            InviteDecision::Dismissed => t!("Invitation hidden on this device"),
            _ => return None,
        };
        Some((text, remaining))
    }

    fn owns_focus(&self, current: Option<Id>) -> bool {
        let Some(cur) = current else { return false };
        self.focus_keys.is_some_and(|(main, secondary)| cur == main || cur == secondary)
    }
}

fn guard_key(in_game: bool) -> Id {
    Id::unique(("bp-chat-invite-guard", in_game))
}

fn anchor_invite(bp: &mut BigPicture, key: Id) {
    bp.focus.current = Some(key);
    bp.focus.by_pointer = false;
}

fn restore_focus_after_invite(bp: &mut BigPicture, has_history: bool, prior: Option<Id>) {
    let target = if let Some(id) = prior.filter(|_| has_history) { id } else if !bp.chat_follow && has_history {
        super::chat_history_id()
    } else {
        super::chat_input_id()
    };
    bp.focus.current = Some(target);
    bp.focus.by_pointer = false;
    bp.focus.moved = true;
    bp.preferred = Some(target);
}

// "View friend" → "Send a message" may revisit the same direct chat.
// Collapse only that exact round trip before opening the friend again.
// B still returns to this chat; a group, another friend or a game is a boundary.
fn fold_invite_loop(stack: &mut Vec<Page>, from: SteamId) {
    let chat = Page::Chat(ChatTarget::Friend(from));
    let cycle = [chat.clone(), Page::Friend(from), chat];
    while stack.ends_with(&cycle) {
        stack.truncate(stack.len() - 2);
    }
}

// Only opaque widget and scope IDs, plus the local scroll offsets. A bookmark
// is consumed once; an unrelated room/account/surface must never inherit it.
#[derive(Clone, Copy, Debug, PartialEq)]
struct ReaderReturn {
    scope: Id,
    via: Id,
    focus: Id,
    follow: bool,
    position: f32,
    target_position: f32,
}

fn return_key(in_game: bool) -> Id {
    Id::unique(("bp-chat-invite-return", in_game))
}

fn take_reader(ctx: &egui::Context, in_game: bool, scope: Id, current: Option<Id>) -> Option<ReaderReturn> {
    ctx.data_mut(|d| {
        let key = return_key(in_game);
        let saved = d.get_temp::<ReaderReturn>(key);
        d.remove::<ReaderReturn>(key);
        saved
    })
        .filter(|saved| saved.scope == scope && Some(saved.via) == current)
}

fn remember_history_focus(bp: &BigPicture, target: ChatTarget, guard: &mut InviteGuard) {
    let Some(current) = bp.focus.current else { return };
    if guard.owns_focus(Some(current)) { return; }
    if current == super::chat_history_id() || current == super::chat_input_id()
        || bp.chat_layout_cache.as_ref().is_some_and(|cache| cache.target == target &&
            cache.laid.iter().any(|(at, _, _, _, time)|
                Id::unique(("bp-message", target, *time, at.to_bits())) == current))
    {
        guard.history_focus = Some(current);
    }
}

pub(super) fn returned_to_history(bp: &mut BigPicture, ui: &Ui, owner: SteamId, target: ChatTarget) {
    let Some(saved) = take_reader(ui.ctx(), bp.in_game(), Id::unique((owner, target)), bp.focus.current)
        else { return };
    restore_reader_state(bp, target, saved);
}

fn restore_reader_state(bp: &mut BigPicture, target: ChatTarget, saved: ReaderReturn) {
    bp.chat_follow = saved.follow;
    if !saved.follow {
        let scroller = bp.scroller(&format!("chat-{target:?}"));
        scroller.pos = saved.position;
        scroller.target = saved.target_position;
    }
    restore_focus_after_invite(bp, true, Some(saved.focus));
}

fn steam_invite_row_colors(
    focused: bool,
    glow: f32,
    accent: egui::Color32,
) -> (egui::Color32, egui::Color32, egui::Color32, egui::Color32, egui::Color32) {
    if focused {
        (
            SpPalette::FOCUS_BG,
            SpPalette::FOCUS_INK,
            SpPalette::FOCUS_INK,
            SpPalette::FOCUS_INK,
            SpPalette::FOCUS_BG,
        )
    } else {
        (
            super::w::mix(
                super::chat_history::STEAM_ROSTER_BG,
                super::chat_history::STEAM_BUBBLE_INCOMING,
                glow,
            ),
            SpPalette::HIGH_EMPHASIS,
            accent,
            accent,
            SpPalette::GREYNEUTRAL_8,
        )
    }
}

fn suppress_outer_ring_if_steam(bp: &mut BigPicture, steam_skin: bool, focused: bool) {
    if steam_skin && focused {
        bp.focus.hide_ring();
    }
}

// Never remove Decline/Dismiss merely because zoom or a small viewport leaves
// insufficient room for two side-by-side buttons. Both remain real targets.
fn invite_buttons(last_row: Rect, s: f32, preferred: f32) -> (Rect, Rect) {
    let gap = 10.0 * s;
    if last_row.width() < 360.0 * s {
        return (last_row.translate(vec2(0.0, -last_row.height() - gap)), last_row);
    }
    let secondary_w = preferred.clamp(130.0 * s, (last_row.width() * 0.32).max(130.0 * s));
    let secondary = Rect::from_min_max(pos2(last_row.right() - secondary_w, last_row.top()), last_row.max);
    let main = Rect::from_min_max(last_row.min, pos2(secondary.left() - gap, last_row.bottom()));
    (main, secondary)
}

// Between the input and history so a single Up reaches the row even in a long chat.
pub(super) fn shortcut(bp: &mut BigPicture, ui: &Ui, f: &Frame, target: ChatTarget, area: &mut Rect) -> bool {
    let s = f.s;
    let state = &f.app.state;
    let online = !f.app.demo
        && state.online()
        && state.steam_id != 0
        && state.phase == client::state::Phase::LoggedIn
        && state.account != "demo";
    let scope = Id::unique((state.steam_id, target));
    let tail_id = invite_id(state, target);
    let mut guard = ui.ctx().data(|d| d.get_temp::<InviteGuard>(guard_key(bp.in_game()))).unwrap_or_default();
    let allowed = guard.allow(scope, online, tail_id);
    if online { remember_history_focus(bp, target, &mut guard); }
    let has_history = area.height() >= 40.0 * s;
    let hide = |bp: &mut BigPicture, guard: &mut InviteGuard| {
        guard.presented = None;
        if guard.owns_focus(bp.focus.current) {
            guard.focus_keys = None;
            restore_focus_after_invite(bp, has_history, guard.history_focus);
        } else {
            guard.focus_keys = None;
            if !bp.chat_follow && !bp.chat_keys && has_history {
                bp.preferred = Some(super::chat_history_id());
            }
        }
    };
    if !allowed || f.app.demo || f.app.exiting || bp.chat_keys || area.height() < 180.0 * s {
        hide(bp, &mut guard);
        if online && !bp.chat_keys && !f.app.exiting && !f.app.demo && area.height() >= 80.0 * s
            && let Some((text, remaining)) = guard.local_feedback(tail_id, std::time::Instant::now())
        {
            // Local acknowledgement only: declining never sends or launches anything.
            let feedback_col = if super::chat_history::is_steam_skin(ui.ctx()) {
                SpPalette::GREYNEUTRAL_12
            } else {
                f.t.text_dim
            };
            let at = pos2(area.left(), area.bottom() - 16.0 * s);
            super::paint::line(ui.painter(), at, egui::Align2::LEFT_CENTER, text,
                super::w::font_medium(17.0 * s), feedback_col, area.width());
            area.max.y = (area.bottom() - 32.0 * s).max(area.top());
            ui.ctx().request_repaint_after(remaining);
        }
        ui.ctx().data_mut(|d| d.insert_temp(guard_key(bp.in_game()), guard));
        return false;
    }
    let Some(card) = latest_at(state, target, Some(super::now_unix())) else {
        hide(bp, &mut guard);
        ui.ctx().data_mut(|d| d.insert_temp(guard_key(bp.in_game()), guard));
        return false;
    };
    let Some(id) = tail_id else {
        hide(bp, &mut guard);
        ui.ctx().data_mut(|d| d.insert_temp(guard_key(bp.in_game()), guard));
        return false;
    };
    let decision = guard.decision(id);
    let access = game_access(state, &f.app.local, card.app);
    let status = invite_status(&card, access);
    let row_rect = Rect::from_min_size(area.left_bottom() - vec2(0.0, 62.0 * s), vec2(area.width(), 62.0 * s));
    let key = Id::unique(("bp-invite", state.steam_id, target, card));
    let secondary_key = Id::unique(("bp-invite-dismiss", state.steam_id, target, card));
    guard.focus_keys = Some((key, secondary_key));

    // Both skins draw the same preview string. The open transcript remains readable.
    let preview = raw_tail(state, target).map(|(_, _, _, invite)|
        redacted_preview(state, "", Some(invite), f.app.prefs.hide_chat_previews)).unwrap_or_default();
    let action = primary_action_label(status, decision);
    let secondary_label = secondary_action_label(status, decision);
    let preferred_w = super::paint::text_width(ui.painter(), secondary_label, super::w::font_semibold(21.0 * s)) + 72.0 * s;
    let (main_rect, secondary_rect) = invite_buttons(row_rect, s, preferred_w);
    area.max.y = (main_rect.top() - 12.0 * s).max(area.top());
    let steam_skin = super::chat_history::is_steam_skin(ui.ctx());
    let (hit, secondary_hit) = if steam_skin {
        let accent = match status {
            InviteStatus::Joinable => super::chat_history::STEAM_FRIEND_IN_GAME,
            InviteStatus::NotOwned => super::chat_history::STEAM_FRIEND_ONLINE,
            InviteStatus::NeedsInstall | InviteStatus::ViewGame => super::chat_history::STEAM_ACCENT_BLUE,
        };
        let paint_steam_row = |bp: &mut BigPicture,
                               id: Id,
                               rect: Rect,
                               icon: &str,
                               label: &str,
                               value: &str,
                               accent_bar: Option<egui::Color32>| {
            let hit = bp.focus.item(ui, id, rect, ui.clip_rect(), super::Place::Page);
            suppress_outer_ring_if_steam(bp, true, hit.focused);
            let p = ui.painter();
            let rad = super::paint::radius(zoo::CARD_RADIUS_CSS * s);
            let (fill, text_col, val_col, icon_col, border_col) =
                steam_invite_row_colors(hit.focused, hit.glow, accent);
            p.rect_filled(rect, rad, fill);
            p.rect_stroke(
                rect,
                rad,
                egui::Stroke::new(
                    if hit.focused { 2.0 * s } else { 1.0 },
                    border_col,
                ),
                egui::StrokeKind::Inside,
            );
            if let Some(bar_col) = accent_bar {
                let bar = Rect::from_min_size(rect.min, vec2(3.0 * s, rect.height()));
                p.rect_filled(bar, rad, bar_col);
            }
            let text_x = rect.left() + 49.0 * s;
            p.text(pos2(rect.left() + 26.0 * s, rect.center().y), egui::Align2::CENTER_CENTER, icon, super::w::font(22.0 * s), icon_col);
            let val_w = if value.is_empty() {
                0.0
            } else {
                super::paint::text_width(p, value, super::w::font_semibold(19.0 * s)).min(rect.width() * 0.42)
            };
            let label_w = (rect.right() - text_x - val_w - if value.is_empty() { 18.0 * s } else { 34.0 * s }).max(1.0);
            super::paint::line(p, pos2(text_x, rect.center().y), egui::Align2::LEFT_CENTER, label, super::w::font_semibold(20.0 * s), text_col, label_w);
            if !value.is_empty() {
                super::paint::line(p, pos2(rect.right() - 18.0 * s, rect.center().y), egui::Align2::RIGHT_CENTER, value, super::w::font_semibold(19.0 * s), val_col, val_w);
            }
            hit
        };
        let main_hit = paint_steam_row(bp, key, main_rect, icons::CONTROLLER, &preview, action, Some(accent));
        let sec_hit = paint_steam_row(bp, secondary_key, secondary_rect, icons::X, secondary_label, "", None);
        (main_hit, sec_hit)
    } else {
        let main_hit = compact_row(bp, ui, f, key, main_rect, icons::CONTROLLER, &preview, action);
        let sec_hit = compact_row(bp, ui, f, secondary_key, secondary_rect, icons::X, secondary_label, "");
        (main_hit, sec_hit)
    };

    if !bp.chat_follow && bp.focus.current != Some(key) && bp.focus.current != Some(secondary_key) && area.height() >= 40.0 * s {
        bp.preferred = Some(super::chat_history_id());
    }
    let stable = guard.already_presented(Id::unique((key, status as u8)), ui.ctx().cumulative_frame_nr());
    let can_act = !bp.focus.moved
        && !bp.osk.composing()
        && ui.ctx().current_pass_index() == 0
        && bp.chat_visible(target, ui.ctx())
        && super::super::handoff::focused(ui.ctx());
    if can_act && secondary_hit.activated {
        let next_decision = if status == InviteStatus::Joinable && decision == InviteDecision::Pending {
            InviteDecision::Declined
        } else {
            InviteDecision::Dismissed
        };
        guard.record(id, next_decision);
        guard.focus_keys = None;
        bp.drafts.cancel_confirmation();
        restore_focus_after_invite(bp, area.height() >= 40.0 * s, guard.history_focus);
        ui.ctx().data_mut(|d| d.insert_temp(guard_key(bp.in_game()), guard));
        ui.ctx().request_repaint();
        return false;
    }
    if can_act && stable && hit.activated {
        guard.record(id, InviteDecision::Accepted);
        ui.ctx().data_mut(|d| d.insert_temp(guard_key(bp.in_game()), guard));
        bp.drafts.cancel_confirmation();
        anchor_invite(bp, key);
        let follow = bp.chat_follow;
        let focus = guard.history_focus.unwrap_or(if follow { key } else { super::chat_history_id() });
        let sc = bp.scroller(&format!("chat-{target:?}"));
        let reader = ReaderReturn { scope, via: key, focus, follow, position: sc.pos, target_position: sc.target };
        ui.ctx().data_mut(|d| d.insert_temp(return_key(bp.in_game()), reader));
        match invite_destination(&card, status) {
            InviteTarget::Friend(from) => {
                fold_invite_loop(&mut bp.stack, from);
                bp.open(Page::Friend(from), f.now);
            }
            InviteTarget::Game(app) => bp.open(Page::Game(app), f.now),
            InviteTarget::Store(app) => bp.open(Page::StoreApp(app), f.now),
        }
        return true;
    }
    ui.ctx().data_mut(|d| d.insert_temp(guard_key(bp.in_game()), guard));
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn w31_structured_group_invite_empty_and_private_text() {
        let state = client::State::default();
        let invite = model::GroupInviteRef::Link { code: "fixtureCode".into() };
        let mut m = model::GroupMessage {
            group_id: 3, chat_id: 4, from: 2, text: String::new(), time: 9, ordinal: 1,
            invite: None, group_invite: Some(invite.clone()), deleted: false, server_msg: None,
            reactions: vec![], mentioned_me: false, media: vec![],
        };
        assert!(visible(&m));
        let shown = group_body(&state, "hello https://s.team/chat/fixtureCode\nfixtureCode world", None, Some(&invite), false);
        assert!(shown.contains("hello") && shown.contains("world") && !shown.contains("fixtureCode") && !shown.contains("s.team/chat/"));
        assert_eq!(group_body(&state, "private body fixtureCode", None, Some(&invite), true), t!("Message preview hidden"));
        assert_eq!(group_body(&state, "", None, Some(&invite), false), t!("GROUP CHAT INVITE"));
        m.deleted = true;
        assert!(!visible(&m));
    }

    fn group_ticket_fixture() -> (client::State, GroupInviteLogin, Vec<GroupInviteTicket>) {
        let mut state = client::State::default();
        state.phase = client::state::Phase::LoggedIn;
        state.link = client::Link::Online;
        state.steam_id = 1;
        state.launch_epoch = 7;
        state.chat_groups.insert(3, model::ChatGroup { id: 3,
            rooms: vec![model::ChatRoomChannel { id: 4, ..Default::default() }], ..Default::default() });
        let login = GroupInviteLogin { owner: 1, login: 11, epoch: 7 };
        let target = ChatTarget::Group(3, 4);
        let mut tickets = Vec::new();
        for ordinal in 1..=2 {
            let invite = model::GroupInviteRef::Link { code: format!("fixture{ordinal}") };
            let m = model::GroupMessage {
                group_id: 3, chat_id: 4, from: 2, text: String::new(), time: 9, ordinal,
                invite: None, group_invite: Some(invite.clone()), deleted: false, server_msg: None,
                reactions: vec![], mentioned_me: false, media: vec![],
            };
            state.group_messages.get_or_default((3, 4)).push(m);
            tickets.push(GroupInviteTicket::new(Some(login), target, 2, 9, ordinal,
                (ordinal - 1) as usize, "", Some(&invite)).unwrap());
        }
        (state, login, tickets)
    }

    #[test]
    fn w31_group_invite_login_debug_redacts_identity_without_collapsing_widget_ids() {
        let (_, login, tickets) = group_ticket_fixture();
        let mut ticket = tickets[0].clone();
        let id = ticket.widget_id(1);
        for distinct in [
            GroupInviteLogin { owner: 91, ..login },
            GroupInviteLogin { login: 92, ..login },
            GroupInviteLogin { epoch: 93, ..login },
        ] {
            assert_eq!(format!("{distinct:?}"), "GroupInviteLogin { .. }");
            ticket.login = distinct;
            assert_ne!(ticket.widget_id(1), id);
        }
    }

    #[test]
    fn w31_group_message_tickets_separate_same_second_and_fail_on_retraction_or_login() {
        let (mut state, login, tickets) = group_ticket_fixture();
        let a = &tickets[0];
        let b = &tickets[1];
        assert_ne!(a.widget_id(1), b.widget_id(1));
        assert_ne!(a.widget_id(1), a.widget_id(3));
        assert!(a.live(&state, Some(login)) && b.live(&state, Some(login)));
        state.group_messages.get_mut(&(3, 4)).unwrap()[0].deleted = true;
        assert!(!a.live(&state, Some(login)) && b.live(&state, Some(login)));
        assert!(!b.live(&state, Some(GroupInviteLogin { login: 12, ..login })));
        state.steam_id = 5;
        assert!(!b.live(&state, Some(login)));
    }

    #[test]
    fn w31_group_preview_original_reference_denial_and_expiry() {
        let (_, _, tickets) = group_ticket_fixture();
        let a = &tickets[0];
        let b = &tickets[1];
        let mut info = model::GroupInviteInfo { key: a.reference.key(), group_id: 5, chat_id: 6,
            name: "fixture".into(), avatar_url: None, member_count: 1, banned: false,
            kick_expires: 0, expires: 20, already_member: false };
        assert!(a.matches_preview(&info, 19));
        assert!(!b.matches_preview(&info, 19));
        assert!(!a.matches_preview(&info, 20));
        info.banned = true;
        assert!(!a.matches_preview(&info, 19));
        info.banned = false;
        info.kick_expires = 20;
        assert!(!a.matches_preview(&info, 19));
        info.kick_expires = 0;
        let direct = GroupInviteTicket { reference: model::GroupInviteRef::Direct { group_id: 5, chat_id: 7 }, ..a.clone() };
        info.key = direct.reference.key();
        assert!(!direct.matches_preview(&info, 19));
        info.chat_id = 7;
        assert!(direct.matches_preview(&info, 19));
    }

    #[test]
    fn w31_group_invite_requires_new_neutral_frame_and_never_reuses_cached_or_seen_key() {
        let (mut state, login, tickets) = group_ticket_fixture();
        let a = &tickets[0];
        let b = &tickets[1];
        let mut ui = GroupInviteUi { login: Some(login), ..Default::default() };
        assert_eq!(ui.presentation(&state, a, true).0, 1);
        let pre = a.widget_id(1);
        let join = a.widget_id(3);
        assert!(!ui.new_operation(pre, 1, true, true));
        assert!(!ui.new_operation(pre, 2, true, false));
        assert!(!ui.new_operation(pre, 2, true, true));
        assert!(ui.new_operation(pre, 3, true, true));
        assert!(!ui.new_operation(join, 4, true, true));
        assert!(!ui.new_operation(join, 5, true, false));
        assert!(ui.new_operation(join, 6, true, true));
        ui.used.push(a.ref_id());
        assert_eq!(ui.presentation(&state, a, true).0, 0);
        assert_eq!(ui.presentation(&state, b, true).0, 1);
        state.group_invite_previews.insert(b.reference.key(), Err("fixture late".into()));
        assert_eq!(ui.presentation(&state, b, true).0, 0);
    }

    #[test]
    fn invite_keeps_multiline_context_without_launch_arguments() {
        let state = client::State::default();
        let invite = GameInvite { app_id: 42, connect: "+connect_lobby 5".into() };
        let text = format!("等我一下🙂\n{}\n第二行", invite.link());
        assert_eq!(body(&state, &text, Some(&invite)), format!("等我一下🙂\n{}\n第二行", caption(&state, 42)));
    }

    #[test]
    fn invalid_invite_redacts_arguments_and_blank_names_use_the_app_id() {
        let mut state = client::State::default();
        let invite = GameInvite { app_id: 0, connect: "+test 123".into() };
        let text = format!("说明\n{}\n下一行", invite.link());
        assert_eq!(body(&state, &text, Some(&invite)), format!("说明\n{}\n下一行", t!("Unavailable")));
        assert_eq!(body(&state, "普通文字", Some(&invite)), "普通文字");
        let fallback = caption(&state, 42);
        state.app_names.insert(42, "　 ".into());
        assert_eq!(caption(&state, 42), fallback);
    }

    #[test]
    fn bare_invite_preserves_adjacent_chinese_without_exposing_later_arguments() {
        let state = client::State::default();
        let invite = GameInvite { app_id: 42, connect: String::new() };
        let text = "开始steam://run/42，进游戏后等我🙂\n下一行 steam://run/42//+test%20123 结束";
        assert_eq!(body(&state, text, Some(&invite)),
            format!("开始{}，进游戏后等我🙂\n下一行  结束", caption(&state, 42)));
        assert_eq!(body(&state, "steam://run/42//+test%20123", Some(&invite)), caption(&state, 42));
        assert_eq!(body(&state, "steam://run/42，//+test%20123", Some(&invite)), caption(&state, 42));
    }

    #[test]
    fn mixed_case_invite_preserves_adjacent_prose_and_hides_all_payloads() {
        let state = client::State::default();
        let invite = GameInvite { app_id: 42, connect: String::new() };
        let text = "A Steam://Run/8//+private B STEAM://RUN/42\u{ff0c}\u{8fdb}\u{6e38}\u{620f} SteAm://run/9//+secret";
        assert_eq!(body(&state, text, Some(&invite)), format!("A  B {}\u{ff0c}\u{8fdb}\u{6e38}\u{620f} ", caption(&state, 42)));
        assert_eq!(body(&state, text, None), text);
        assert_eq!(body(&state, "steam://run/7//Steam://run/42\u{8fdb}secret", Some(&invite)), caption(&state, 42));
        let zero = GameInvite { app_id: 0, connect: String::new() };
        assert_eq!(body(&state, "STEAM://RUN/0//+secret", Some(&zero)), t!("Unavailable"));
    }

    #[test]
    fn invite_back_preserves_reading_position_once_for_the_matching_surface() {
        let ctx = egui::Context::default();
        let old = Id::unique(("invite", 1_u64, 7_u64));
        let other = Id::unique(("invite", 2_u64, 7_u64));
        let room = Id::unique((1_u64, ChatTarget::Group(3, 7)));
        let wrong_room = Id::unique((1_u64, ChatTarget::Friend(7)));
        let wrong_owner = Id::unique((2_u64, ChatTarget::Group(3, 7)));
        let saved = ReaderReturn { scope: room, via: old, focus: Id::unique("exact-fixture-row"),
            follow: false, position: 152.5, target_position: 160.0 };
        ctx.data_mut(|d| d.insert_temp(return_key(true), saved));
        assert!(take_reader(&ctx, false, room, Some(old)).is_none());
        assert_eq!(take_reader(&ctx, true, room, Some(old)), Some(saved));
        assert!(take_reader(&ctx, true, room, Some(old)).is_none());
        for (scope, via) in [(wrong_room, Some(old)), (wrong_owner, Some(old)), (room, Some(other)), (room, None)] {
            ctx.data_mut(|d| d.insert_temp(return_key(true), saved));
            assert!(take_reader(&ctx, true, scope, via).is_none());
            assert!(take_reader(&ctx, true, room, Some(old)).is_none());
        }
    }

    #[test]
    fn wave24_restore_exact_reader_id_and_fractional_scroll_for_friend_and_group() {
        for target in [ChatTarget::Friend(9), ChatTarget::Group(9, 1)] {
            let mut bp = BigPicture::default();
            let id = Id::unique(("fixture history item", target));
            let saved = ReaderReturn { scope: Id::unique((7_u64,target)), via: Id::unique("fixture invite"),
                focus: id, follow: false, position: 217.5, target_position: 240.25 };
            restore_reader_state(&mut bp, target, saved);
            assert_eq!(bp.focus.current, Some(id));
            assert_eq!(bp.preferred, Some(id));
            assert!(bp.focus.moved && !bp.focus.by_pointer && !bp.chat_follow);
            let scroll = bp.scroller(&format!("chat-{target:?}"));
            assert_eq!((scroll.pos, scroll.target), (217.5, 240.25));
        }
    }

    #[test]
    fn repeat_invite_returns_to_chat_then_original_game() {
        let chat = Page::Chat(ChatTarget::Friend(2));
        let mut stack = vec![Page::Game(42), chat.clone()];
        for _ in 0..4 {
            fold_invite_loop(&mut stack, 2);
            stack.push(Page::Friend(2));
            assert_eq!(stack.len(), 3);
            stack.push(chat.clone());
        }
        fold_invite_loop(&mut stack, 2);
        stack.push(Page::Friend(2));
        assert_eq!(stack.pop(), Some(Page::Friend(2)));
        assert_eq!(stack.pop(), Some(chat.clone()));
        assert_eq!(stack.pop(), Some(Page::Game(42)));
        for previous in [Page::Chat(ChatTarget::Group(2, 3)), Page::Chat(ChatTarget::Friend(7))] {
            let mut stack = vec![previous, Page::Friend(2), chat.clone()];
            let before = stack.clone();
            fold_invite_loop(&mut stack, 2);
            assert_eq!(stack, before);
        }
    }

    #[test]
    fn wave9b_replaced_invite_needs_its_own_presented_frame() {
        let mut guard = InviteGuard::default();
        let a = Id::unique(("friend", 7, 42, 5));
        let b = Id::unique(("friend", 7, 42, 6));
        assert!(!guard.already_presented(a, 1));
        assert!(!guard.already_presented(a, 1)); // same-frame layout replay
        assert!(guard.already_presented(a, 2));
        assert!(!guard.already_presented(b, 2));
        assert_eq!(guard.decision(b), InviteDecision::Pending);
        assert!(guard.already_presented(b, 3));
        let other = Id::unique(("account", 8));
        guard.allow(other, true, Some(b));
        assert!(!guard.already_presented(b, 4));
        // The outbound chooser is read-only and must track the *currently* running title.
        let mut state = client::State::default();
        state.steam_id = 7;
        state.link = client::Link::Online;
        state.phase = client::state::Phase::LoggedIn;
        state.playing = Some(42);
        let first = crate::shell::invite_options(&state).remove(0).0;
        state.playing = Some(43);
        assert!(!crate::shell::invite_options(&state).iter().any(|(live, _)| *live == first));
        state.playing = None;
        assert!(crate::shell::invite_options(&state).is_empty());
    }

    #[test]
    fn n04_09_chat_invites_dedup_same_second_lobbies_and_restore_focus_on_back() {
        let mut state = client::State::default();
        state.phase = client::state::Phase::LoggedIn;
        state.steam_id = 1;
        state.link = client::Link::Online;
        state.friends.insert(2, Relationship::Friend);
        state.personas.insert(2, model::Persona {
            steam_id: 2, game_app_id: Some(42), lobby: Some(5),
            state: PersonaState::Online, ..Default::default()
        });
        let target = ChatTarget::Friend(2);
        state.chats.get_or_default(2).push(model::ChatMessage {
            friend: 2, from: 2, time: 9, text: String::new(),
            invite: Some(GameInvite { app_id: 42, connect: "+connect_lobby 5".into() }),
            group_invite: None, media: vec![],
        });
        let first_id = invite_id(&state, target).unwrap();
        let first = latest(&state, target).unwrap();
        assert!(first.friend);
        state.personas.get_mut(&2).unwrap().lobby = Some(6);
        assert!(!latest(&state, target).unwrap().friend);
        // A replacement with the same sender, app, second and action must not inherit focus.
        let mut next = state.chats.get(&2).unwrap()[0].clone();
        next.invite.as_mut().unwrap().connect = "+connect_lobby 6".into();
        state.chats.get_or_default(2).push(next);
        let second = latest(&state, target).unwrap();
        assert!(second.friend);
        let key = |card| Id::unique(("bp-invite", state.steam_id, target, card));
        assert_ne!(key(first), key(second));
        let second_id = invite_id(&state, target).unwrap();
        let scope = Id::unique((state.steam_id, target));
        let mut guard = InviteGuard::default();
        assert!(guard.allow(scope, true, Some(first_id)));
        guard.record(first_id, InviteDecision::Dismissed);
        assert!(guard.allow(scope, true, Some(second_id)));
        guard.record(second_id, InviteDecision::Accepted);
        assert!(!guard.allow(scope, true, Some(first_id)));
        assert_eq!(guard.decision(second_id), InviteDecision::Accepted);
        let origin = Id::unique(("fixture-history-row", target));
        let saved = ReaderReturn { scope, via: second_id, focus: origin, follow: false,
            position: 60.5, target_position: 90.25 };
        let ctx = egui::Context::default();
        ctx.data_mut(|d| d.insert_temp(return_key(false), saved));
        let mut bp = BigPicture::default();
        restore_reader_state(&mut bp, target, take_reader(&ctx, false, scope, Some(second_id)).unwrap());
        assert_eq!(bp.focus.current, Some(origin));
        assert!(take_reader(&ctx, false, scope, Some(second_id)).is_none());
        for presence in [PersonaState::Offline, PersonaState::Invisible] {
            state.personas.get_mut(&2).unwrap().state = presence;
            assert!(latest(&state, target).is_none());
        }
        state.personas.get_mut(&2).unwrap().state = PersonaState::Online;
        state.link = client::Link::Offline;
        assert!(latest(&state, target).is_none());
        state.link = client::Link::Online;
        state.chats.get_or_default(2).last_mut().unwrap().from = 1;
        assert!(latest(&state, target).is_none());
    }

    #[test]
    fn group_invites_without_text_are_readable_but_deleted_ones_are_hidden() {
        let mut m = model::GroupMessage {
            group_id: 3, chat_id: 4, from: 2, text: String::new(), time: 9, ordinal: 1,
            invite: Some(GameInvite { app_id: 42, connect: String::new() }),
            group_invite: None, deleted: false, server_msg: None,
            reactions: vec![], mentioned_me: false, media: vec![],
        };
        assert!(visible(&m));
        let mut state = client::State::default();
        state.phase = client::state::Phase::LoggedIn;
        state.link = client::Link::Online;
        state.steam_id = 1;
        state.chat_groups.insert(3, model::ChatGroup {
            id: 3, rooms: vec![model::ChatRoomChannel {
                id: 4, time_last_message: 9, ..Default::default()
            }], ..Default::default()
        });
        state.group_messages.get_or_default((3, 4)).push(m.clone());
        let target = ChatTarget::Group(3, 4);
        assert!(latest(&state, target).is_some());
        // Another member's message can supersede the invitation within one second.
        state.chat_groups.get_mut(&3).unwrap().rooms[0].accountid_last_message = 7;
        assert!(latest(&state, target).is_none());
        assert!(visible(&m));
        state.chat_groups.get_mut(&3).unwrap().rooms[0].accountid_last_message = 2;
        assert!(latest(&state, target).is_some());
        state.chat_groups.get_mut(&3).unwrap().rooms[0].time_last_message = 10;
        assert!(latest(&state, target).is_none());
        assert!(visible(&m));
        m.deleted = true;
        assert!(!visible(&m));
    }

    #[test]
    fn reconnect_retires_stale_invite_until_a_fresh_invite_or_account_switch() {
        let mut guard = InviteGuard::default();
        let scope_a = Id::unique((1_u64, ChatTarget::Friend(2)));
        let scope_b = Id::unique((9_u64, ChatTarget::Friend(2)));
        let stale = Id::unique(("invite", 1_u64, 42_u32, 9_u64));
        let fresh = Id::unique(("invite", 1_u64, 42_u32, 10_u64));

        assert!(guard.allow(scope_a, true, Some(stale)));
        // Disconnect retires the pre-disconnect tail invite.
        assert!(!guard.allow(scope_a, false, Some(stale)));
        // Same-account reconnect must not immediately re-enable the stale invite.
        assert!(!guard.allow(scope_a, true, Some(stale)));
        // A newer invite after reconnect is accepted.
        assert!(guard.allow(scope_a, true, Some(fresh)));

        // An invite already cached when opening offline is also retired across reconnect.
        let mut offline_open = InviteGuard::default();
        assert!(!offline_open.allow(scope_a, false, Some(stale)));
        assert!(!offline_open.allow(scope_a, true, Some(stale)));
        // Switching accounts resets scope cleanly.
        assert!(offline_open.allow(scope_b, true, Some(stale)));
    }

    #[test]
    fn demo_session_and_voice_channels_never_offer_invite_shortcuts() {
        let mut state = client::State::default();
        state.phase = client::state::Phase::LoggedIn;
        state.link = client::Link::Online;
        state.steam_id = 1;
        state.account = "demo".into();
        state.chats.get_or_default(2).push(model::ChatMessage {
            friend: 2, from: 2, time: 9, text: String::new(),
            invite: Some(GameInvite { app_id: 42, connect: "+connect_lobby 5".into() }),
            group_invite: None, media: vec![],
        });
        assert!(latest(&state, ChatTarget::Friend(2)).is_none());

        state.account = "real".into();
        state.chat_groups.insert(3, model::ChatGroup {
            id: 3,
            rooms: vec![model::ChatRoomChannel {
                id: 4, time_last_message: 9, voice_allowed: true, ..Default::default()
            }],
            ..Default::default()
        });
        state.group_messages.get_or_default((3, 4)).push(model::GroupMessage {
            group_id: 3, chat_id: 4, from: 2, text: String::new(), time: 9, ordinal: 1,
            invite: Some(GameInvite { app_id: 42, connect: String::new() }),
            group_invite: None, deleted: false, server_msg: None,
            reactions: vec![], mentioned_me: false, media: vec![],
        });
        let target = ChatTarget::Group(3, 4);
        assert!(latest(&state, target).is_none());
        state.chat_groups.get_mut(&3).unwrap().rooms[0].voice_allowed = false;
        assert!(latest(&state, target).is_some());
        state.link = client::Link::Offline;
        assert!(latest(&state, target).is_none());
        state.link = client::Link::Online;
        state.chat_groups.get_mut(&3).unwrap().id = 99;
        assert!(invite_id(&state, target).is_none());
    }

    #[test]
    fn expired_or_zero_timestamp_invites_are_rejected() {
        let mut state = client::State::default();
        state.phase = client::state::Phase::LoggedIn;
        state.link = client::Link::Online;
        state.steam_id = 1;
        let target = ChatTarget::Friend(2);
        state.chats.get_or_default(2).push(model::ChatMessage {
            friend: 2, from: 2, time: 0, text: String::new(),
            invite: Some(GameInvite { app_id: 42, connect: "+connect_lobby 5".into() }),
            group_invite: None, media: vec![],
        });
        assert!(latest_at(&state, target, Some(1_000)).is_none());

        state.chats.get_or_default(2)[0].time = 10_000;
        assert!(latest_at(&state, target, Some(10_000 + INVITE_MAX_AGE_SECS)).is_some());
        assert!(latest_at(&state, target, Some(10_000 + INVITE_MAX_AGE_SECS + 1)).is_none());
        assert!(is_expired(0, 10_000));
        assert!(is_expired(10_001, 10_000));
        assert!(is_expired(10_000, 0));
        assert!(!is_expired(10_000, 10_000 + INVITE_MAX_AGE_SECS));
        assert!(is_expired(10_000, 10_000 + INVITE_MAX_AGE_SECS + 1));
    }

    #[test]
    fn invite_guards_unowned_uninstalled_dlc_and_soundtrack_games() {
        let mut state = client::State::default();
        let mut local = local::LocalState::default();
        let card = Card { from: 2, app: 42, time: 100, ordinal: 0, destination: 7, friend: true };

        // Catalog not loaded -> treated as unowned, routes to Store page.
        assert_eq!(game_access(&state, &local, 42), GameAccess::Unowned);
        assert_eq!(invite_status(&card, GameAccess::Unowned), InviteStatus::NotOwned);
        assert_eq!(invite_destination(&card, InviteStatus::NotOwned), InviteTarget::Store(42));
        assert_eq!(primary_action_label(InviteStatus::NotOwned, InviteDecision::Pending), t!("Store page"));

        // Owned DLC or soundtrack is never joinable.
        state.apps = Some([
            (42, model::OwnedApp { app_id: 42, kind: "dlc".into(), ..Default::default() }),
            (43, model::OwnedApp { app_id: 43, kind: "music".into(), ..Default::default() }),
            (44, model::OwnedApp { app_id: 44, kind: "game".into(), ..Default::default() }),
        ].into_iter().collect());
        assert_eq!(game_access(&state, &local, 42), GameAccess::Unowned);
        assert_eq!(game_access(&state, &local, 43), GameAccess::Unowned);

        // Owned game but not installed -> routes to Game page (install), never Friend join.
        assert_eq!(game_access(&state, &local, 44), GameAccess::NotInstalled);
        let owned_card = Card { app: 44, ..card };
        assert_eq!(invite_status(&owned_card, GameAccess::NotInstalled), InviteStatus::NeedsInstall);
        assert_eq!(invite_destination(&owned_card, InviteStatus::NeedsInstall), InviteTarget::Game(44));
        assert_eq!(primary_action_label(InviteStatus::NeedsInstall, InviteDecision::Pending), t!("Not installed"));

        // Downloading manifest is not ready yet.
        local.games.push(model::InstalledGame {
            app_id: 44, name: "Game".into(), install_dir: "/tmp/g".into(), library: "/tmp".into(),
            size_on_disk: 1024, last_updated: None, last_update_bytes: None, last_played: None,
            playtime_minutes: None, state: InstallState::Downloading,
        });
        assert_eq!(game_access(&state, &local, 44), GameAccess::NotInstalled);

        // Installed + owned + live friend match -> Joinable (Accept -> Friend page).
        local.games[0].state = InstallState::Installed;
        assert_eq!(game_access(&state, &local, 44), GameAccess::Ready);
        assert_eq!(invite_status(&owned_card, GameAccess::Ready), InviteStatus::Joinable);
        assert_eq!(invite_destination(&owned_card, InviteStatus::Joinable), InviteTarget::Friend(2));
        assert_eq!(primary_action_label(InviteStatus::Joinable, InviteDecision::Pending), t!("Accept"));
        assert_eq!(primary_action_label(InviteStatus::Joinable, InviteDecision::Accepted), t!("View friend"));
        assert_eq!(secondary_action_label(InviteStatus::Joinable, InviteDecision::Pending), t!("Decline"));
        assert_eq!(secondary_action_label(InviteStatus::Joinable, InviteDecision::Accepted), t!("Dismiss"));
    }

    #[test]
    fn wave3_narrow_invite_keeps_both_actions_and_decision_survives_a_refresh() {
        let compact = Rect::from_min_size(pos2(10.0, 150.0), vec2(320.0, 62.0));
        let (main, secondary) = invite_buttons(compact, 1.0, 200.0);
        assert_eq!(secondary, compact);
        assert!(main.bottom() < secondary.top() && main.width() == 320.0);
        let wide = Rect::from_min_size(compact.min, vec2(620.0, 62.0));
        let (main, secondary) = invite_buttons(wide, 1.0, 150.0);
        assert!(main.right() < secondary.left() && secondary.right() == wide.right());
        let (scope, id) = (Id::unique("scope"), Id::unique("invite"));
        let mut g = InviteGuard::default();
        assert!(g.allow(scope, true, Some(id)));
        g.record(id, InviteDecision::Declined);
        assert!(!g.allow(scope, true, None));
        assert!(!g.allow(scope, true, Some(id)));
        let (_, start) = g.feedback.unwrap();
        assert!(g.local_feedback(Some(id), start).is_some());
        assert!(g.local_feedback(None, start).is_none());
        assert!(g.local_feedback(Some(id), start + std::time::Duration::from_secs(3)).is_none());
    }

    #[test]
    fn accept_decline_dismiss_states_and_focus_preservation_work_cleanly() {
        let mut guard = InviteGuard::default();
        let scope = Id::unique((1_u64, ChatTarget::Friend(2)));
        let other_scope = Id::unique((9_u64, ChatTarget::Friend(2)));
        let inv_a = Id::unique(("inv", 1_u64));
        let inv_b = Id::unique(("inv", 2_u64));

        assert!(guard.allow(scope, true, Some(inv_a)));
        assert_eq!(guard.decision(inv_a), InviteDecision::Pending);

        // Accept keeps invite visible (returning via Back stays anchored) until dismissed.
        guard.record(inv_a, InviteDecision::Accepted);
        assert!(guard.allow(scope, true, Some(inv_a)));
        assert_eq!(guard.decision(inv_a), InviteDecision::Accepted);

        // Declining hides the invite until a new invite arrives or account switches.
        guard.record(inv_a, InviteDecision::Declined);
        assert!(!guard.allow(scope, true, Some(inv_a)));
        assert!(guard.allow(scope, true, Some(inv_b)));
        assert_eq!(guard.decision(inv_b), InviteDecision::Pending);

        // Dismissing hides inv_b too; switching accounts resets scope cleanly.
        guard.record(inv_b, InviteDecision::Dismissed);
        assert!(!guard.allow(scope, true, Some(inv_b)));
        assert!(guard.allow(other_scope, true, Some(inv_b)));

        // Gamepad focus restoration after decline/dismiss or invite disappearance.
        let mut bp = BigPicture::default();
        let main_key = Id::unique("bp-invite-main");
        let dismiss_key = Id::unique("bp-invite-dismiss");
        guard.focus_keys = Some((main_key, dismiss_key));
        bp.focus.current = Some(dismiss_key);
        assert!(guard.owns_focus(bp.focus.current));
        bp.chat_follow = true;
        restore_focus_after_invite(&mut bp, true, None);
        assert_eq!(bp.focus.current, Some(super::super::chat_input_id()));
        assert!(!bp.focus.by_pointer && bp.focus.moved);

        bp.chat_follow = false;
        restore_focus_after_invite(&mut bp, true, None);
        assert_eq!(bp.focus.current, Some(super::super::chat_history_id()));
    }

    #[test]
    fn plain_and_invite_bodies_sanitize_control_chars_and_clamp_oversized_text() {
        let state = client::State::default();
        assert_eq!(body(&state, "hi\0\x1b\u{202E}\r\nnext", None), "hi\nnext");
        let huge = "猫".repeat(super::super::chat_history::MAX_DISPLAY_CHARS + 50);
        let rendered = body(&state, &huge, None);
        assert_eq!(rendered.chars().count(), super::super::chat_history::MAX_DISPLAY_CHARS + 1);
        assert!(rendered.ends_with('…'));
    }

    #[test]
    fn blocked_and_ignored_senders_never_surface_invite_cards() {
        let mut state = client::State::default();
        state.phase = client::state::Phase::LoggedIn;
        state.link = client::Link::Online;
        state.steam_id = 1;
        state.personas.insert(2, model::Persona {
            steam_id: 2,
            game_app_id: Some(42),
            lobby: Some(5),
            state: PersonaState::Online,
            ..Default::default()
        });
        state.chats.get_or_default(2).push(model::ChatMessage {
            friend: 2,
            from: 2,
            time: 100,
            text: String::new(),
            invite: Some(GameInvite { app_id: 42, connect: "+connect_lobby 5".into() }),
            group_invite: None,
            media: vec![],
        });
        let direct = ChatTarget::Friend(2);

        for rel in [Relationship::Blocked, Relationship::Ignored] {
            state.friends.insert(2, rel);
            assert!(latest_at(&state, direct, Some(120)).is_none());
        }

        // Also blocked in group chats.
        state.chat_groups.insert(3, model::ChatGroup {
            id: 3,
            rooms: vec![model::ChatRoomChannel {
                id: 4,
                time_last_message: 100,
                accountid_last_message: 2,
                ..Default::default()
            }],
            ..Default::default()
        });
        state.group_messages.get_or_default((3, 4)).push(model::GroupMessage {
            group_id: 3,
            chat_id: 4,
            from: 2,
            text: String::new(),
            time: 100,
            ordinal: 1,
            invite: Some(GameInvite { app_id: 42, connect: "+connect_lobby 5".into() }),
            group_invite: None,
            deleted: false,
            server_msg: None,
            reactions: vec![],
            mentioned_me: false,
            media: vec![],
        });
        let group = ChatTarget::Group(3, 4);
        state.friends.insert(2, Relationship::Blocked);
        assert!(latest_at(&state, group, Some(120)).is_none());

        state.friends.insert(2, Relationship::Friend);
        assert!(latest_at(&state, direct, Some(120)).is_some_and(|c| c.friend));
        assert!(latest_at(&state, group, Some(120)).is_some_and(|c| c.friend));
    }

    #[test]
    fn invite_consent_boundary_only_navigates_locally_never_auto_launches() {
        let card = Card { from: 2, app: 42, time: 100, ordinal: 0, destination: 7, friend: true };
        // Every invite status maps strictly to a local UI destination (Friend/Game/Store),
        // requiring explicit user confirmation on the destination page before any launch.
        for (access, expected_status, expected_target) in [
            (GameAccess::Ready, InviteStatus::Joinable, InviteTarget::Friend(2)),
            (GameAccess::NotInstalled, InviteStatus::NeedsInstall, InviteTarget::Game(42)),
            (GameAccess::Unowned, InviteStatus::NotOwned, InviteTarget::Store(42)),
        ] {
            let status = invite_status(&card, access);
            assert_eq!(status, expected_status);
            assert_eq!(invite_destination(&card, status), expected_target);
        }
        let non_friend_card = Card { friend: false, ..card };
        assert_eq!(invite_status(&non_friend_card, GameAccess::Ready), InviteStatus::ViewGame);
        assert_eq!(invite_destination(&non_friend_card, InviteStatus::ViewGame), InviteTarget::Game(42));
    }

    #[test]
    fn wave24_preview_masks_both_kinds_before_format_and_keeps_open_transcript_readable() {
        let state = client::State::default();
        let inv = GameInvite { app_id: 42, connect: "+private_fixture".into() };
        let raw = "一句密语".repeat(80);
        for invite in [None, Some(&inv)] {
            let shown = redacted_preview(&state, &raw, invite, false);
            assert_eq!(shown.chars().count(), 160);
            assert!(shown.ends_with('…'));
            assert_eq!(redacted_preview(&state, &raw, invite, true), t!("Message preview hidden"));
            assert!(body(&state, &raw, invite).contains(&raw));
        }
        assert_eq!(redacted_preview(&state, "", Some(&inv), true), t!("Message preview hidden"));
        assert!(redacted_preview(&state, "\u{200f}\t", None, true).is_empty());
    }

    #[test]
    fn privacy_redacted_invite_preview_hides_body_and_launch_args() {
        let state = client::State::default();
        let invite = GameInvite { app_id: 42, connect: "+connect_lobby 999".into() };
        let text = format!("Join me now! {}", invite.link());
        let shown = redacted_preview(&state, &text, Some(&invite), false);
        assert!(shown.contains("Join me now!"));
        assert!(!shown.contains("+connect_lobby"));

        let hidden = redacted_preview(&state, &text, Some(&invite), true);
        assert!(!hidden.contains("Join me now!"));
        assert!(!hidden.contains("+connect_lobby"));
        assert!(!hidden.is_empty());
    }

    #[test]
    fn steam_skin_chat_invite_row_uses_sp_palette_and_suppresses_outer_ring_only_in_steam_skin() {
        assert_eq!(
            steam_invite_row_colors(true, 0.0, SpPalette::BLUE_8),
            (
                SpPalette::FOCUS_BG,
                SpPalette::FOCUS_INK,
                SpPalette::FOCUS_INK,
                SpPalette::FOCUS_INK,
                SpPalette::FOCUS_BG,
            )
        );
        assert_eq!(
            steam_invite_row_colors(false, 0.0, SpPalette::BLUE_8),
            (
                super::super::chat_history::STEAM_ROSTER_BG,
                SpPalette::HIGH_EMPHASIS,
                SpPalette::BLUE_8,
                SpPalette::BLUE_8,
                SpPalette::GREYNEUTRAL_8,
            )
        );

        let count_ring_shapes = |steam_skin: bool, focused_target: bool| -> usize {
            let ctx = egui::Context::default();
            if steam_skin {
                ctx.data_mut(|d| {
                    d.insert_temp(
                        Id::unique("aurora_active_skin"),
                        crate::bigpicture::steam_skin_switch::ActiveSkin::SteamGameMode,
                    );
                });
            }
            let screen = Rect::from_min_max(pos2(0.0, 0.0), pos2(320.0, 200.0));
            let id = Id::unique("chat-invite-row-ring-test");
            let bounds = Rect::from_min_size(pos2(16.0, 40.0), vec2(280.0, 62.0));
            let mut bp = BigPicture::default();
            bp.focus.current = Some(id);
            let mut output = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                bp.focus.begin(ui, None, false);
                let hit = bp.focus.item(ui, id, bounds, screen, super::super::Place::Page);
                suppress_outer_ring_if_steam(&mut bp, steam_skin, hit.focused && focused_target);
                bp.focus.paint_ring(ui, &ui::Theme::default(), 1.0, 8.0, screen);
            });
            output.textures_delta.clear();
            output
                .shapes
                .iter()
                .filter(|shape| matches!(&shape.shape, egui::Shape::Rect(r) if r.stroke.width > 0.0))
                .count()
        };

        assert_eq!(count_ring_shapes(true, true), 0);
        assert!(count_ring_shapes(false, true) > 0);
        assert!(count_ring_shapes(true, false) > 0);
    }
}
