//! Render structured game invites, including invitations without a text body.
//! Only navigate locally. The existing friend page owns explicit join actions.
use super::{AppId, BigPicture, ChatTarget, Frame, Id, Page, Ui, compact_row, icons};
use crate::bigpicture::steam_skin::SpPalette;
use crate::bigpicture::steam_ui::modals::zoo;
use egui::{Rect, pos2, vec2};
use i18n::t;
use model::{GameInvite, InstallState, PersonaState, Relationship, SteamId};
use std::borrow::Cow;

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
fn normalize_run_links(text: &str) -> Cow<'_, str> {
    let mut out = Cow::Borrowed(text);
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
    body_cow(state, text, invite).into_owned()
}

fn body_cow<'text>(
    state: &client::State, text: &'text str, invite: Option<&GameInvite>,
) -> Cow<'text, str> {
    let display = super::chat_history::sanitize_display_cow;
    let Some(invite) = invite else {
        return display(Cow::Borrowed(text));
    };
    let normalized = normalize_run_links(text);
    let text = normalized.as_ref();
    // A parsed zero AppID is not actionable. Do not fall back to displaying
    // its raw launch arguments in either a direct or a group conversation.
    if invite.app_id == 0 {
        let replacement = crate::builtin::chat_render::replace_game_links(text, t!("Unavailable"));
        return display(match replacement {
            Some(out) => Cow::Owned(out),
            None => normalized,
        });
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
    display(Cow::Owned(out))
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
    super::chat_history::preview_text(body_cow(state, text, invite).as_ref(), false)
}

pub(super) fn visible(m: &model::GroupMessage) -> bool {
    !m.deleted && (super::chat_history::has_display_text(&m.text)
        || m.invite.as_ref().is_some_and(|inv| inv.app_id != 0)
        || m.group_invite.is_some())
}

#[allow(dead_code)] // Preserve the existing owned projection interface.
pub(super) fn group_body(state: &client::State, text: &str, game: Option<&GameInvite>,
    group: Option<&model::GroupInviteRef>, private: bool) -> String
{
    if group.is_none() { return body(state, text, game); }
    group_body_cow(state, text, game, group, private).into_owned()
}

pub(super) fn group_body_cow<'text>(
    state: &client::State, text: &'text str, game: Option<&GameInvite>,
    group: Option<&model::GroupInviteRef>, private: bool,
) -> Cow<'text, str> {
    let Some(group) = group else { return body_cow(state, text, game); };
    if private { return Cow::Borrowed(t!("Message preview hidden")); }
    // The reference is never a generic clickable URL, clipboard code or raw
    // invite markup. Preserve non-invite prose while removing invite links
    // and the exact opaque code, including a code repeated outside the URL.
    let clean = body_cow(state, text, game);
    let mut prose = String::new();
    for word in clean.split_inclusive(char::is_whitespace) {
        let lower = word.to_ascii_lowercase();
        if lower.contains("s.team/chat/") || lower.contains("steamcommunity.com/chat/invite/")
            || lower.contains("[invite") || lower.contains("invitecode=")
            || lower.contains("chatgroupid=") { continue; }
        prose.push_str(word);
    }
    if let model::GroupInviteRef::Link { code } = group {
        if !code.is_empty() { prose = prose.replace(code, ""); }
    }
    let clean = super::chat_history::sanitize_display_cow(Cow::Owned(prose));
    let label = t!("GROUP CHAT INVITE");
    if clean.trim().is_empty() { Cow::Borrowed(label) } else { Cow::Owned(format!("{clean}\n{label}")) }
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
    fn identity(f: &Frame<'_>) -> Option<Self> {
        Self::identity_from_app(&*f.app)
    }

    fn identity_from_app(app: &crate::app::SteamApp) -> Option<Self> {
        let owner = app.state.steam_id;
        let login = app.qam_identity_epochs().0;
        let epoch = app.state.launch_epoch;
        (!app.demo && !app.exiting && owner != 0 && login != 0 && epoch != 0)
            .then_some(Self {owner,login,epoch})
    }

    fn from_frame(f: &Frame<'_>) -> Option<Self> {
        Self::from_app(&*f.app)
    }

    fn from_app(app: &crate::app::SteamApp) -> Option<Self> {
        Self::identity_from_app(app).filter(|_| app.state.online() && app.state.phase == client::state::Phase::LoggedIn)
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
fn group_text_channel(group: &model::ChatGroup, expected: u64, room: u64) -> bool {
    expected != 0 && group.id == expected
        && super::group_voice::unique_channel(group, room).is_some_and(|c| !c.voice_allowed)
}

// Both invitation routes act on an already received history row. The
// current history role, not a cached same-number room, authorizes it.
fn group_invite_history(group: &model::ChatGroup, expected: u64, room: u64, owner: SteamId) -> bool {
    group_text_channel(group, expected, room)
        && group.effective_permissions(model::steam_id_to_account(owner)).can_view_history
}

impl std::fmt::Debug for GroupInviteTicket {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("GroupInviteTicket { .. }")
    }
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
        // Group messages have a server ordering key; prepending older pages
        // must not change a live invitation's identity. Friend rows have no
        // ordinal, so keep the original conservative index binding there.
        let index = if matches!(target, ChatTarget::Group(..)) { 0 } else { index };
        Some(Self { login, target, from, time, ordinal, index,
            text_identity: crate::builtin::chat_render::invite_tag(text), reference })
    }

    pub(super) fn widget_id(&self, phase: u8) -> Id {
        Id::unique(("bp-group-invite", self.login, self.target, self.from, self.time,
            self.ordinal, self.index, self.text_identity, self.ref_id(), phase))
    }

    fn ref_id(&self) -> u64 { crate::builtin::chat_render::invite_tag(&self.reference.key()) }

    fn allowed(&self, state: &client::State, login: Option<GroupInviteLogin>) -> bool {
        client::chat_delivery::current_peer_relationship(state, self.login.owner, self.from).is_ok()
            && self.live(state, login)
    }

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
                .filter(|g| group_invite_history(g, group, room, self.login.owner))
                .and_then(|_| state.group_messages.get(&(group, room)))
                .and_then(|v| {
                    let mut same_key = v.iter().filter(|m| (m.group_id, m.chat_id, m.time, m.ordinal)
                        == (group, room, self.time, self.ordinal));
                    let m = same_key.next()?;
                    same_key.next().is_none().then_some(m)
                })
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
struct ScopedGroupPending {
    ticket: client::GroupRequestTicket,
    pending: std::sync::Arc<std::sync::Mutex<client::GroupPending>>,
}
impl ScopedGroupPending {
    fn new(pending: client::GroupPending, login: GroupInviteLogin, op: client::GroupOp) -> Option<Self> {
        let ticket = *pending.ticket();
        if ticket.owner != login.owner || ticket.launch_epoch != login.epoch || ticket.nonce == 0 || ticket.op != op {
            pending.revoke();
            return None;
        }
        Some(Self { ticket, pending: std::sync::Arc::new(std::sync::Mutex::new(pending)) })
    }
    fn revoke(&self) {
        if let Ok(pending) = self.pending.lock() { pending.revoke(); }
    }
    fn receive(&self) -> Option<client::GroupReceipt> {
        let mut pending = self.pending.lock().ok()?;
        let result = pending.try_recv()?;
        Some(group_matching_receipt(self.ticket,result))
    }
}
fn group_matching_receipt(expected: client::GroupRequestTicket, result: client::GroupCompletion) -> client::GroupReceipt {
    if result.ticket == expected {result.receipt}
    else {client::GroupReceipt::Unknown("Group request receipt mismatch")}
}
fn group_wake(ctx: &egui::Context) -> impl Fn() + Send + Sync + 'static {
    let ctx = ctx.clone();
    move || ctx.request_repaint()
}

#[derive(Clone)]
enum GroupReviewPhase {
    Waiting(ScopedGroupPending),
    Preview(model::GroupInviteInfo, u64),
    Denied,
    Joining(ScopedGroupPending, model::GroupInviteInfo, GroupJoinDestination),
    Unknown,
    Confirmed(model::GroupInviteInfo),
    ConfirmedRevoked,
}
// Joining can observe a usable destination before its private receipt arrives.
// If that exact destination is withdrawn, a late success confirms only the
// write; it must not authorize opening a later same-number group or room.
#[derive(Clone, Copy)]
enum GroupJoinDestination {
    Unobserved,
    Seen,
    Revoked,
}

impl GroupJoinDestination {
    fn observe(&mut self, member: bool) {
        *self = match (*self, member) {
            (Self::Unobserved, true) => Self::Seen,
            (Self::Seen, false) => Self::Revoked,
            (state, _) => state,
        };
    }

    fn confirmed(mut self, info: &model::GroupInviteInfo, member: bool) -> GroupReviewPhase {
        self.observe(member);
        match self {
            Self::Revoked => GroupReviewPhase::ConfirmedRevoked,
            _ => GroupReviewPhase::Confirmed(info.clone()),
        }
    }
}

#[derive(Clone)]
struct GroupReview {
    ticket: GroupInviteTicket,
    at: std::time::Instant,
    phase: GroupReviewPhase,
    destination_observed: bool,
}
impl GroupReview {
    // A transiently missing/denied destination must not resurrect an old
    // Resolve nonce or Open-group permission when that same number returns.
    fn revalidate_destination(&mut self, state: &client::State, now: u64) -> bool {
        match &mut self.phase {
            GroupReviewPhase::Preview(info, _) => {
                let member = GroupInviteUi::open_member(state, info);
                if !GroupInviteUi::info_is_current(state, &self.ticket, info, now)
                    || (self.destination_observed && !member) {
                    self.phase = GroupReviewPhase::Denied;
                    return true;
                }
                self.destination_observed |= member;
            }
            GroupReviewPhase::Joining(_, info, destination) => {
                destination.observe(GroupInviteUi::open_member(state, info));
            }
            GroupReviewPhase::Confirmed(info) => {
                let member = GroupInviteUi::open_member(state, info);
                if !member && (self.destination_observed || state.chat_groups.contains_key(&info.group_id)) {
                    // Keep the confirmed write outcome, but retire its local
                    // navigation authority. Only a fresh read-only resolve.
                    self.phase = GroupReviewPhase::ConfirmedRevoked;
                    return true;
                }
                self.destination_observed |= member;
            }
            _ => {}
        }
        false
    }
}

#[derive(Clone, Copy)]
struct GroupPresentation {
    id: Id,
    rect: Rect,
    first: u64,
    last: u64,
}

#[derive(Default, Clone)]
pub(super) struct GroupInviteUi {
    login: Option<GroupInviteLogin>,
    // Only writes with an uncertain result need a read-only membership
    // recheck. References themselves are not burnt: each new Resolve obtains
    // a non-reused actor nonce, including another message with the same ref.
    uncertain: Vec<u64>,
    review: Option<GroupReview>,
    // The last exact row (or passive history while that row has no action).
    // This is a focus bookmark only, never an input or preview permit.
    review_focus: Option<Id>,
    // A return is a visual bookmark, never a preview or input permit.
    return_ticket: Option<GroupInviteTicket>,
    view: Option<(ChatTarget, bool, u64)>,
    frame: Option<u64>,
    presented: Option<GroupPresentation>,
    tap: super::chat_emoticons::VisibleTap,
}
const GROUP_INVITE_LOOKUP_WAIT: std::time::Duration = std::time::Duration::from_secs(30);

fn current_group_invite_row(ui: &Ui, view: Rect, id: Id) -> Option<egui::Response> {
    let ctx = ui.ctx();
    let widget = ctx.viewport(|v| v.this_pass.widgets.get(id).copied())?;
    ctx.read_response(id).filter(|r| r.enabled() && widget.enabled
        && r.layer_id == ui.layer_id() && r.layer_id == widget.layer_id
        && r.rect == widget.rect && r.interact_rect == widget.interact_rect
        && r.rect == r.interact_rect
        && super::chat_emoticons::popup_fully_visible(r.interact_rect, ui.clip_rect().intersect(view)))
}

fn group_preview_expiry_delay(expires: u32, now: u64) -> Option<std::time::Duration> {
    let remaining = u64::from(expires).checked_sub(now)?;
    (now != 0 && remaining != 0).then(|| std::time::Duration::from_secs(remaining))
}

impl GroupInviteUi {
    fn key(_in_game: bool) -> Id { Id::unique("bp-group-invite-ui") }

    fn note_uncertain(&mut self, reference: u64) {
        if !self.uncertain.contains(&reference) && self.uncertain.len() < 256 {
            self.uncertain.push(reference);
        }
    }

    fn retire_review(&mut self) {
        self.review_focus = None;
        self.return_ticket = None;
        if let Some(r) = self.review.take() {
            match r.phase {
                GroupReviewPhase::Waiting(pending) => pending.revoke(),
                GroupReviewPhase::Joining(pending, _, _) => {
                    pending.revoke();
                    self.note_uncertain(r.ticket.ref_id());
                }
                _ => {}
            }
        }
        self.presented = None;
        self.tap = super::chat_emoticons::VisibleTap::default();
    }

    fn bind_view(&mut self, view: (ChatTarget, bool, u64)) {
        if self.view != Some(view) {
            self.retire_review();
            self.frame = None;
            self.view = Some(view);
        }
    }

    pub(super) fn begin(bp: &mut BigPicture, ui: &Ui, f: &Frame<'_>, target: ChatTarget, active: bool) -> Self {
        let login = GroupInviteLogin::from_frame(f);
        let frame = ui.ctx().cumulative_frame_nr();
        let mut this = ui.ctx().data(|d| d.get_temp::<Self>(Self::key(bp.in_game()))).unwrap_or_default();
        if login.is_some() && this.login != login {
            this.retire_review();
            this = Self { login, ..Default::default() };
        }
        this.bind_view((target, bp.in_game(), bp.page_focus_epoch));
        let active = active && login.is_some();
        let continuous = this.frame.is_some_and(|prev| prev == frame || prev.checked_add(1) == Some(frame));
        let lost_ticket = active && continuous && this.review.as_ref().is_some_and(|r|
            r.ticket.target != target || !r.ticket.allowed(&f.app.state, login));
        if !active || !continuous || lost_ticket {
            // Within the same live view, a withdrawn row falls back to its
            // passive reader, never to another invitation in that position.
            if lost_ticket {
                this.park_review_focus(bp);
            }
            this.retire_review();
        }
        this.frame = active.then_some(frame);
        this.update_return_focus(bp, ui.ctx(), &f.app.state, active);
        if let Some(mut review) = this.review.take() {
            let age = review.at.elapsed();
            match &review.phase {
                GroupReviewPhase::Waiting(pending) => {
                    if let Some(receipt) = pending.receive() {
                        review.phase = match receipt {
                            client::GroupReceipt::Resolved(info) if review.ticket.matches_preview(&info, super::now_unix()) => {
                                this.uncertain.retain(|r| *r != review.ticket.ref_id());
                                GroupReviewPhase::Preview(info, pending.ticket.nonce)
                            }
                            _ => GroupReviewPhase::Denied,
                        };
                        this.presented = None;
                    } else if age >= GROUP_INVITE_LOOKUP_WAIT {
                        pending.revoke();
                        review.phase = GroupReviewPhase::Denied;
                        this.presented = None;
                    } else { ui.ctx().request_repaint_after(GROUP_INVITE_LOOKUP_WAIT.saturating_sub(age)); }
                }
                GroupReviewPhase::Joining(pending, info, destination) => {
                    if let Some(receipt) = pending.receive() {
                        review.phase = match receipt {
                            client::GroupReceipt::Joined {group_id, chat_id, ..}
                                if group_id == info.group_id && chat_id == info.chat_id => destination.confirmed(
                                    info, Self::open_member(&f.app.state, info)),
                            client::GroupReceipt::Rejected(_) => GroupReviewPhase::Denied,
                            _ => {
                                this.note_uncertain(review.ticket.ref_id());
                                GroupReviewPhase::Unknown
                            }
                        };
                        this.presented = None;
                    } else if age >= GROUP_INVITE_LOOKUP_WAIT {
                        pending.revoke();
                        this.note_uncertain(review.ticket.ref_id());
                        review.phase = GroupReviewPhase::Unknown;
                        this.presented = None;
                    } else { ui.ctx().request_repaint_after(GROUP_INVITE_LOOKUP_WAIT.saturating_sub(age)); }
                }
                _ => {}
            }
            if review.revalidate_destination(&f.app.state, super::now_unix()) {
                this.presented = None;
                this.tap = super::chat_emoticons::VisibleTap::default();
            }
            if let GroupReviewPhase::Preview(info, _) = &review.phase
                && let Some(delay) = group_preview_expiry_delay(info.expires, super::now_unix())
            {
                // Make an idle review repaint at expiry, not only on the next input.
                ui.ctx().request_repaint_after(delay);
            }
            this.review = Some(review);
        }
        if this.sync_review_focus(bp, &f.app.state) {
            // An already-ready receipt may have consumed its wake in this frame.
            ui.ctx().request_repaint();
        }
        this
    }

    fn update_return_focus(&mut self, bp: &BigPicture, ctx: &egui::Context, state: &client::State,
        active: bool)
    {
        let key = return_focus_key(bp.in_game());
        let incoming = ctx.data_mut(|d| {
            let value = d.get_temp::<GroupReturnFocus>(key);
            d.remove::<GroupReturnFocus>(key);
            value
        });
        let at_history = bp.focus.current == Some(super::chat_history_id());
        if !active || !at_history {
            self.return_ticket = None;
        } else if let Some(incoming) = incoming.filter(|r| self.view == Some(r.view)) {
            // The header just parked this visit at history with moved=true.
            // The exact row may take focus only after a fresh, fully visible paint.
            self.return_ticket = Some(incoming.ticket);
        } else if bp.focus.moved {
            self.return_ticket = None;
        }
        // Focus alone grants no permission: activate_in_transcript still calls allowed.
        if self.return_ticket.as_ref().is_some_and(|ticket| !ticket.live(state, self.login)) {
            self.return_ticket = None;
        }
    }

    fn park_review_focus(&mut self, bp: &mut BigPicture) -> bool {
        let history = super::chat_history_id();
        if self.review_focus.is_some_and(|id| id != history && bp.focus.current == Some(id))
            && !bp.focus.moved
        {
            restore_focus_after_invite(bp, true, Some(history));
            self.review_focus = Some(history);
            return true;
        }
        false
    }

    fn sync_review_focus(&mut self, bp: &mut BigPicture, state: &client::State) -> bool {
        let Some(id) = self.review_focus else { return false; };
        if bp.focus.current != Some(id) || bp.focus.moved {
            self.review_focus = None;
            return false;
        }
        let Some(review) = &self.review else {
            self.review_focus = None;
            return false;
        };
        // begin() already checked the live relationship for this review.
        let phase = self.review_presentation(state, &review.ticket).0;
        // No actionable widget is registered during Waiting/Joining.
        // A changed phase also gets no activation on its replacement frame.
        (phase == 0 || id != review.ticket.widget_id(phase)) && self.park_review_focus(bp)
    }

    fn awaiting_review_focus(&self, bp: &BigPicture, ticket: &GroupInviteTicket) -> bool {
        let history = super::chat_history_id();
        bp.focus.current == Some(history) && !bp.focus.moved
            && (self.return_ticket.as_ref() == Some(ticket)
                || (self.review_focus == Some(history)
                    && self.review.as_ref().is_some_and(|r| &r.ticket == ticket)))
    }

    fn restore_review_focus_on_paint(&mut self, bp: &mut BigPicture, ticket: &GroupInviteTicket,
        id: Id, response: &egui::Response)
    {
        debug_assert!(self.awaiting_review_focus(bp, ticket));
        debug_assert_eq!(response.id, id);
        restore_focus_after_invite(bp, true, Some(id));
        if self.return_ticket.take().is_none() {
            self.review_focus = Some(id);
        }
        self.presented = None;
        self.tap = super::chat_emoticons::VisibleTap::default();
    }

    pub(super) fn store(mut self, bp: &BigPicture, ui: &Ui) {
        let frame = ui.ctx().cumulative_frame_nr();
        if self.presented.is_some_and(|p| bp.focus.current != Some(p.id) || p.last != frame) {
            self.presented = None;
            self.tap = super::chat_emoticons::VisibleTap::default();
        }
        ui.ctx().data_mut(|d| d.insert_temp(Self::key(bp.in_game()), self));
    }

    fn retire_operation(&mut self, id: Id) {
        // Other invite rows may be painted before/after the focused one.
        // They cannot retire that focused row's continuous presentation.
        if self.presented.is_some_and(|p| p.id == id) {
            self.presented = None;
            self.tap = super::chat_emoticons::VisibleTap::default();
        }
    }

    fn new_operation(&mut self, id: Id, rect: Rect, frame: u64, focused: bool, hit: bool) -> bool {
        if !focused || !rect.is_finite() || !rect.is_positive() {
            self.retire_operation(id);
            return false;
        }
        // The original neutral frame must still describe the same visible
        // target. A reflow or absent/clipped frame cannot loan its old consent.
        if let Some(p) = self.presented.as_mut()
            && p.id == id && p.rect == rect
            && (p.last == frame || p.last.checked_add(1) == Some(frame))
        {
            p.last = frame;
            return hit && p.first < frame;
        }
        self.presented = None;
        self.tap = super::chat_emoticons::VisibleTap::default();
        if !hit {
            self.presented = Some(GroupPresentation { id, rect, first: frame, last: frame });
        }
        false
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
            && state.chat_groups.get(&info.group_id).is_none_or(|g| {
                let perms = g.effective_permissions(model::steam_id_to_account(state.steam_id));
                group_text_channel(g, info.group_id, info.chat_id)
                    && (perms.can_chat || perms.can_view_history)
            })
    }

    fn open_member(state: &client::State, info: &model::GroupInviteInfo) -> bool {
        state.chat_groups.get(&info.group_id).is_some_and(|g| {
            let perms = g.effective_permissions(model::steam_id_to_account(state.steam_id));
            group_text_channel(g, info.group_id, info.chat_id)
                && (perms.can_chat || perms.can_view_history)
        })
    }

    pub(super) fn presentation(&self, state: &client::State, ticket: &GroupInviteTicket,
        active: bool) -> (u8, String)
    {
        if !active { return (0, t!("Unavailable").into()); }
        if let Err(reason) = client::chat_delivery::current_peer_relationship(state, ticket.login.owner, ticket.from) {
            return (0, t!("Invitation unavailable: {reason}", reason = reason.label()).into());
        }
        self.review_presentation(state, ticket)
    }

    fn review_presentation(&self, state: &client::State, ticket: &GroupInviteTicket) -> (u8, String) {
        if !ticket.live(state, self.login) { return (0, t!("Unavailable").into()); }
        if let Some(r) = self.review.as_ref().filter(|r| &r.ticket == ticket) {
            return match &r.phase {
                GroupReviewPhase::Waiting(_) => (0, t!("Loading invite…").into()),
                GroupReviewPhase::Denied => (1, t!("Invitation unavailable · Retry preview").into()),
                GroupReviewPhase::Joining(_, _, _) => (0, t!("Join request pending").into()),
                GroupReviewPhase::Unknown => (1, t!("Join not confirmed · Recheck membership").into()),
                GroupReviewPhase::ConfirmedRevoked => (1, t!("Membership confirmed · Recheck group").into()),
                GroupReviewPhase::Confirmed(info) => {
                    if Self::open_member(state, info) { (4, t!("Open group").into()) }
                    else { (1, t!("Membership confirmed · Recheck group").into()) }
                }
                GroupReviewPhase::Preview(info, _) if Self::info_is_current(state, ticket, info, super::now_unix()) => {
                    let name = super::chat_history::sanitize_display_text(&info.name);
                    let name = match &ticket.reference {
                        model::GroupInviteRef::Link { code } if !code.is_empty() => name.replace(code, ""),
                        _ => name,
                    };
                    if Self::open_member(state, info) { (4, format!("{name}\n{}", t!("Open group"))) }
                    else if info.already_member || state.chat_groups.contains_key(&info.group_id) {
                        (1, t!("Group membership or text permission not verified · Recheck").into())
                    }
                    else { (3, format!("{name}\n{}", t!("Join group"))) }
                }
                _ => (1, t!("Group invitation changed · Retry preview").into()),
            };
        }
        if self.uncertain.contains(&ticket.ref_id()) {
            (1, t!("Join not confirmed · Recheck membership").into())
        } else {
            (1, t!("Preview invitation").into())
        }
    }

    #[allow(dead_code)] // Preserve the prior Frame-based entrypoint.
    pub(super) fn activate(&mut self, bp: &mut BigPicture, ui: &Ui, f: &mut Frame<'_>,
        ticket: &GroupInviteTicket, phase: u8, id: Id, focused: bool, hit: bool, active: bool)
    {
        self.activate_in_transcript(bp, ui, &*f.app, f.view, f.now, &mut *f.actions,
            ticket, phase, id, focused, hit, active);
    }

    // The transcript borrows message text from app.state for this draw pass.
    // Keep it shared while writing the same separate frame action queue.
    pub(super) fn activate_in_transcript(
        &mut self, bp: &mut BigPicture, ui: &Ui, app: &crate::app::SteamApp,
        view: Rect, now: f64, actions: &mut Vec<super::Action>,
        ticket: &GroupInviteTicket, phase: u8, id: Id, focused: bool, hit: bool, active: bool,
    ) {
        let frame = ui.ctx().cumulative_frame_nr();
        if (!focused && !self.awaiting_review_focus(bp, ticket))
            || !active || ui.ctx().current_pass_index() != 0 || ui.ctx().will_discard()
            || !bp.chat_visible(ticket.target, ui.ctx())
            || !ticket.allowed(&app.state, GroupInviteLogin::from_app(app))
            || self.presentation(&app.state, ticket, active).0 != phase
            || bp.focus.moved || bp.osk.composing() || bp.drafts.reader_edge_retired() {
            self.retire_operation(id);
            return;
        }
        // The caller just registered this bubble in this pass. Both controller
        // and pointer need its actual fully visible response, not old geometry.
        let Some(r) = current_group_invite_row(ui, view, id)
        else {
            self.retire_operation(id);
            return;
        };
        if !focused {
            self.retire_operation(id);
            // The real row is fully registered, so this exact ticket may now
            // take visual focus back. The handoff drains input and never acts.
            self.restore_review_focus_on_paint(bp, ticket, id, &r);
            ui.ctx().request_repaint();
            return;
        }
        let held = ui.ctx().input(|i| i.pointer.any_down()
            || i.key_down(egui::Key::Enter) || i.key_down(egui::Key::Space));
        // A row first painted while an old confirmation is held cannot arm
        // the later release. A previously neutral presentation can still
        // accept its actual current controller/pointer activation.
        let new_operation = self.new_operation(id, r.interact_rect, frame, focused, hit || held);
        let released = self.tap.release(ui, &[(id, r.interact_rect)]);
        if !hit || !new_operation || (r.clicked_by(egui::PointerButton::Primary)
            && released != Some(id)) { return; }
        // Composer input is evaluated before the transcript. A reviewed
        // invitation owns this frame's confirmation, not the editable draft.
        bp.drafts.retire_chat_handoff();
        match phase {
            1 => {
                // A fresh explicit Resolve, including after an unknown write,
                // is read-only. An old command's cache/Event cannot satisfy it.
                self.retire_review();
                let pending = app.client.try_resolve_group_invite(ticket.login.owner, ticket.login.epoch,
                    ticket.reference.clone(), group_wake(ui.ctx()))
                    .and_then(|p| ScopedGroupPending::new(p, ticket.login, client::GroupOp::Resolve));
                self.review = Some(GroupReview { ticket: ticket.clone(), at: std::time::Instant::now(),
                    destination_observed: false, phase: pending.map(GroupReviewPhase::Waiting).unwrap_or(GroupReviewPhase::Denied) });
                self.review_focus = (bp.focus.current == Some(id)).then_some(id);
            }
            3 | 4 => {
                let Some(review) = self.review.as_mut().filter(|r| &r.ticket == ticket) else { return; };
                let (info, resolve_nonce) = match &review.phase {
                    GroupReviewPhase::Preview(info, nonce) => (info.clone(), Some(*nonce)),
                    GroupReviewPhase::Confirmed(info) => (info.clone(), None),
                    _ => return,
                };
                let member = Self::open_member(&app.state, &info);
                if phase == 4 && member {
                    self.review = None;
                    self.review_focus = None;
                    let destination = ChatTarget::Group(info.group_id, info.chat_id);
                    let origin = ticket.target;
                    let session = ticket.login;
                    if destination != origin {
                        anchor_invite(bp, id);
                        let follow = bp.chat_follow;
                        let sc = bp.scroller(&format!("chat-{origin:?}"));
                        let bookmark = ReaderReturn {
                            scope: super::chat_history::reader_scope(session.owner, session.login, session.epoch, origin),
                            through: Some(super::chat_history::reader_scope(session.owner, session.login, session.epoch, destination)),
                            via: id,
                            // Returning requires a fresh preview; the old Open
                            // action is retired, but the same message's row lives.
                            focus: ticket.widget_id(1),
                            group_ticket: Some(ticket.clone()),
                            follow, position: sc.pos, target_position: sc.target,
                        };
                        super::open_chat_reviewed_parts(bp, &app.state, now, actions, destination);
                        if matches!(bp.page(), Page::Chat(t) if t == destination) {
                            ui.ctx().data_mut(|d| d.insert_temp(return_key(bp.in_game()), bookmark));
                        }
                    } else {
                        super::open_chat_reviewed_parts(bp, &app.state, now, actions, destination);
                    }
                } else if phase == 3 && !member && !info.already_member
                    && !app.state.chat_groups.contains_key(&info.group_id)
                    && Self::info_is_current(&app.state, ticket, &info, super::now_unix())
                    && let Some(nonce) = resolve_nonce
                {
                    let pending = app.client.try_join_group_invite(ticket.login.owner, ticket.login.epoch, nonce,
                        ticket.reference.clone(), info.group_id, info.chat_id, group_wake(ui.ctx()))
                        .and_then(|p| ScopedGroupPending::new(p, ticket.login, client::GroupOp::Join));
                    review.at = std::time::Instant::now();
                    review.phase = pending.map(|p| GroupReviewPhase::Joining(p, info, GroupJoinDestination::Unobserved))
                        .unwrap_or(GroupReviewPhase::Denied);
                    self.review_focus = (bp.focus.current == Some(id)).then_some(id);
                }
            }
            _ => {}
        }
        self.presented = None;
        ui.ctx().request_repaint();
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) enum GroupManagePlace { Roster, Group(u64), Voice(u64) }
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum ManageKind { Create, Invite(u64), Voice(u64) }

#[derive(Clone, PartialEq, Eq, Hash)]
enum ManageIntent {
    Create { name: Option<String>, friends: Vec<SteamId> },
    Invite { group: u64, friend: SteamId },
    Voice { group: u64, name: String },
}
impl ManageIntent {
    fn op(&self) -> client::GroupOp {
        match self { Self::Create {..} => client::GroupOp::CreateGroup,
            Self::Invite {..} => client::GroupOp::InviteFriend, Self::Voice {..} => client::GroupOp::CreateVoiceChannel }
    }
    fn kind(&self) -> ManageKind {
        match self { Self::Create {..} => ManageKind::Create, Self::Invite {group,..} => ManageKind::Invite(*group),
            Self::Voice {group,..} => ManageKind::Voice(*group) }
    }
    fn valid(&self, state: &client::State, login: GroupInviteLogin) -> bool {
        if !manage_permitted(state, login, self.kind()) { return false; }
        match self {
            Self::Create { name, friends } => name.as_ref().is_none_or(|n| valid_group_name(n))
                && friends.len() <= 64 && friends.iter().enumerate().all(|(i,id)|
                    !friends[..i].contains(id) && eligible_friend(state, login, None, *id)),
            Self::Invite {group, friend} => eligible_friend(state, login, Some(*group), *friend),
            Self::Voice {name,..} => valid_group_name(name),
        }
    }
    fn admissible(&self, state: &client::State, login: GroupInviteLogin) -> bool {
        let verified_friend = |peer| client::chat_delivery::current_peer_relationship(
            state, login.owner, peer,
        ) == Ok(Relationship::Friend);
        self.valid(state, login) && match self {
            Self::Create { friends, .. } => friends.iter().copied().all(verified_friend),
            Self::Invite { friend, .. } => verified_friend(*friend),
            Self::Voice { .. } => true,
        }
    }

    fn dispatch(&self, f: &Frame<'_>, login: GroupInviteLogin, ctx: &egui::Context) -> Option<ScopedGroupPending> {
        if GroupInviteLogin::from_frame(f) != Some(login) || !self.admissible(&f.app.state, login) { return None; }
        let pending = match self {
            Self::Create {name, friends} => f.app.client.try_create_chat_group(login.owner, login.epoch, name.clone(), friends.clone(), group_wake(ctx)),
            Self::Invite {group,friend} => f.app.client.try_invite_to_chat_group(login.owner, login.epoch, *group, None, *friend, group_wake(ctx)),
            Self::Voice {group,name} => f.app.client.try_create_voice_channel(login.owner, login.epoch, *group, name.clone(), group_wake(ctx)),
        }?;
        ScopedGroupPending::new(pending, login, self.op())
    }
}

fn valid_group_name(name: &str) -> bool {
    !name.trim().is_empty() && name.trim().chars().count() <= 100
        && !name.chars().any(char::is_control)
}
fn manage_permitted(state: &client::State, login: GroupInviteLogin, kind: ManageKind) -> bool {
    if !state.online() || state.phase != client::state::Phase::LoggedIn
        || state.steam_id != login.owner || state.launch_epoch != login.epoch { return false; }
    match kind {
        ManageKind::Create => true,
        ManageKind::Invite(group) | ManageKind::Voice(group) => state.chat_groups.get(&group).is_some_and(|g| {
            let perms = g.effective_permissions(model::steam_id_to_account(login.owner));
            g.id == group && group != 0 && match kind {
                ManageKind::Invite(_) => perms.can_invite,
                ManageKind::Voice(_) => perms.can_create_rename_delete_channel,
                _ => false,
            }
        }),
    }
}
fn eligible_friend(state: &client::State, login: GroupInviteLogin, group: Option<u64>, id: SteamId) -> bool {
    id != 0 && id != login.owner && state.friends.get(&id) == Some(&Relationship::Friend)
        && group.is_none_or(|g| state.chat_groups.get(&g).is_some_and(|g| !g.members.iter().any(|m| m.steam_id == id)))
}

#[derive(Clone)]
enum ManageOutcome { Created(u64, bool), Invited(u64, SteamId), VoiceCreated(u64, u64), Rejected, Unknown }
fn manage_outcome(intent: &ManageIntent, receipt: client::GroupReceipt) -> ManageOutcome {
    match (intent, receipt) {
        (ManageIntent::Create {..}, client::GroupReceipt::GroupCreated {group_id,name_saved})
            if group_id != 0 => ManageOutcome::Created(group_id,name_saved),
        (ManageIntent::Invite {group,friend}, client::GroupReceipt::InviteAccepted {group_id,chat_id,friend: who})
            if *group == group_id && *friend == who && chat_id.is_none() => ManageOutcome::Invited(group_id,who),
        (ManageIntent::Voice {group,..}, client::GroupReceipt::VoiceChannelCreated {group_id,chat_id})
            if *group == group_id && chat_id != 0 => ManageOutcome::VoiceCreated(group_id,chat_id),
        (_, client::GroupReceipt::Rejected(_)) => ManageOutcome::Rejected,
        _ => ManageOutcome::Unknown,
    }
}
#[derive(Clone)]
enum ManagePhase {
    Edit,
    Review(ManageIntent),
    Pending(ManageIntent, ScopedGroupPending, std::time::Instant),
    Result(ManageIntent, ManageOutcome),
}
#[derive(Clone, Copy, PartialEq)]
struct VoiceManageLayout {
    clip: Rect,
    origin: egui::Pos2,
    width: f32,
    scale: f32,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ManageField { Name, Search }

const INVITE_PAGE_SIZE: usize = 8;

#[derive(Clone, Copy)]
enum InviteReveal { Search, Member(SteamId) }

#[derive(Clone, Default)]
struct InvitePicker {
    query: String,
    page: usize,
    last_choice: Option<SteamId>,
    reveal: Option<InviteReveal>,
}

impl InvitePicker {
    fn matches(needle: &str, id: SteamId, name: &str) -> bool {
        needle.is_empty() || name.to_lowercase().contains(needle) || id.to_string().contains(needle)
    }

    fn identity_fits(width: f32, scale: f32, measured: f32) -> bool {
        width.is_finite() && scale.is_finite() && scale > 0.0 && measured.is_finite()
            && measured > 0.0 && width - 28.0 * scale >= measured.ceil()
    }

    // Never restore a replacement by position. A surviving identity may have
    // crossed a page boundary when an earlier friend disappeared.
    fn restore(&mut self, sorted: &[SteamId], reveal: InviteReveal) -> Option<SteamId> {
        if let InviteReveal::Member(id) = reveal && let Ok(index) = sorted.binary_search(&id) {
            self.page = index / INVITE_PAGE_SIZE;
            Some(id)
        } else {
            self.page = 0;
            None
        }
    }
}

#[derive(Clone)]
struct ManageForm {
    kind: ManageKind,
    login: GroupInviteLogin,
    place: GroupManagePlace,
    visit: u64,
    name: String,
    selected: Vec<SteamId>,
    picker: InvitePicker,
    keyboard: Option<ManageField>,
    phase: ManagePhase,
    first: u64,
    armed: Option<(Id,u64)>,
    armed_rect: Option<(Id, Rect)>,
    tap: super::chat_emoticons::VisibleTap,
    voice_layout: Option<VoiceManageLayout>,
    return_focus: Id,
    status: Option<&'static str>,
    refreshed_unknown: bool,
}
impl ManageForm {
    fn intent(&self) -> Option<ManageIntent> {
        let name = self.name.trim().to_owned();
        match self.kind {
            ManageKind::Create => Some(ManageIntent::Create {name: (!name.is_empty()).then_some(name), friends:self.selected.clone()}),
            ManageKind::Invite(group) => (self.selected.len() == 1).then(|| ManageIntent::Invite {group, friend:self.selected[0]}),
            ManageKind::Voice(group) => valid_group_name(&name).then(|| ManageIntent::Voice {group,name}),
        }
    }
    fn key(&self, tag: &'static str, value: u64) -> Id {
        Id::unique(("bp-group-manage", self.login, self.place, self.visit, self.kind, tag, value))
    }
    fn stable(&mut self, key: Id, frame: u64, focus: bool, hit: bool) -> bool {
        if !focus {
            // A clipped row can retain logical focus; it no longer owns a
            // confirmation. Other rows laid out in this pass do not clear it.
            if self.armed.is_some_and(|(armed, _)| armed == key) {
                self.armed = None;
            }
            return false;
        }
        if !hit {
            self.armed = Some((key, frame));
            return false;
        }
        let ready = self.armed.is_some_and(|(id, at)| {
            id == key && at.checked_add(1) == Some(frame)
        });
        self.armed = None;
        ready && frame > self.first
    }
    fn stable_hit(&mut self, key: Id, frame: u64, hit: ManageHit, ui: &Ui) -> bool {
        if !hit.focused {
            if self.armed_rect.is_some_and(|(id, _)| id == key) {
                self.armed_rect = None;
                self.tap = super::chat_emoticons::VisibleTap::default();
            }
            return self.stable(key, frame, false, false);
        }
        if self.armed_rect != Some((key, hit.rect)) {
            self.armed = None;
            self.tap = super::chat_emoticons::VisibleTap::default();
        }
        let released = self.tap.release(ui, &[(key, hit.rect)]);
        let ready = self.stable(key, frame, true, hit.activated);
        self.armed_rect = (!hit.activated).then_some((key, hit.rect));
        ready && (!hit.pointer_click || released == Some(key))
    }

    fn reset(&mut self, frame: u64) {
        self.first = frame;
        self.armed = None;
        self.armed_rect = None;
        self.tap = super::chat_emoticons::VisibleTap::default();
    }

    // Keep drafts local, but a disappeared/now-ineligible selected identity
    // cannot remain a reviewed invitee when the same number reappears.
    fn revalidate_selection(&mut self, state: &client::State, frame: u64) -> bool {
        if !matches!(self.phase, ManagePhase::Edit | ManagePhase::Review(_)) { return false; }
        let group = if let ManageKind::Invite(g) = self.kind { Some(g) } else { None };
        let previous = self.selected.len();
        let login = self.login;
        self.selected.retain(|id| eligible_friend(state, login, group, *id));
        let invalid_review = matches!(&self.phase, ManagePhase::Review(intent)
            if !intent.valid(state, self.login) || self.intent().as_ref() != Some(intent));
        if self.selected.len() != previous || invalid_review {
            self.phase = ManagePhase::Edit;
            self.status = Some(t!("Check the name, selected friends, and current permissions before review"));
            self.reset(frame);
            true
        } else { false }
    }
    fn sync_voice_layout(&mut self, frame: u64, layout: VoiceManageLayout) {
        if matches!(self.kind, ManageKind::Voice(_)) && self.voice_layout != Some(layout) {
            // Preserve the exact logical focus ID, but not an arming witness
            // measured before resizing or before the content moved.
            self.voice_layout = Some(layout);
            self.reset(frame);
        }
    }
    fn retire(&mut self) {
        if let ManagePhase::Pending(intent,pending,_) = &self.phase {
            pending.revoke();
            // Revocation may produce a definitive no-write rejection, a
            // partial create receipt with the exact new ID, or unknown write.
            let outcome=pending.receive().map(|r|manage_outcome(intent,r)).unwrap_or(ManageOutcome::Unknown);
            self.phase = ManagePhase::Result(intent.clone(), outcome);
        }
        self.keyboard = None;
        self.armed = None;
        self.armed_rect = None;
        self.tap = super::chat_emoticons::VisibleTap::default();
    }
    fn poll(&mut self, ctx: &egui::Context, frame: u64) {
        let ManagePhase::Pending(intent,pending,at) = &self.phase else {return;};
        let outcome = if let Some(receipt) = pending.receive() {
            Some(manage_outcome(intent,receipt))
        } else if at.elapsed() >= GROUP_INVITE_LOOKUP_WAIT {
            pending.revoke();
            Some(pending.receive().map(|r|manage_outcome(intent,r)).unwrap_or(ManageOutcome::Unknown))
        } else { ctx.request_repaint_after(GROUP_INVITE_LOOKUP_WAIT.saturating_sub(at.elapsed())); None };
        if let Some(outcome) = outcome {
            let intent = intent.clone();
            if matches!(outcome, ManageOutcome::Rejected) {
                self.phase = ManagePhase::Edit;
                self.status = Some(t!("Request rejected; review and retry"));
            } else {
                self.phase = ManagePhase::Result(intent, outcome);
            }
            self.reset(frame);
        }
    }
}
#[derive(Default, Clone)]
struct ManageState {
    form: Option<ManageForm>, frame: Option<u64>, open: bool,
    entry_scope: Option<(GroupInviteLogin, bool, GroupManagePlace, u64)>,
    entry_paint: Option<(Id, Rect, u64)>,
    entry_tap: super::chat_emoticons::VisibleTap,
}
impl ManageState {
    fn existing_result(&self, identity: Option<GroupInviteLogin>, place: GroupManagePlace, kind: ManageKind) -> bool {
        self.form.as_ref().is_some_and(|form| identity == Some(form.login)
            && form.place == place && form.kind == kind && matches!(form.phase, ManagePhase::Result(..)))
    }

    fn unresolved_note(&self, identity: Option<GroupInviteLogin>) -> Option<&'static str> {
        let form = self.form.as_ref().filter(|form| identity == Some(form.login))?;
        match form.phase {
            ManagePhase::Pending(..) => Some(t!("Request pending")),
            ManagePhase::Result(_, ManageOutcome::Unknown) =>
                Some(t!("Outcome unknown. Recheck groups; do not repeat the write.")),
            _ => None,
        }
    }

    // A new editor must not silently replace the one exact uncertain write
    // receipt. This is checked both when drawing and when accepting entry;
    // only the existing result's original place and kind may reopen it.
    fn open_entry(&mut self, identity: Option<GroupInviteLogin>, login: Option<GroupInviteLogin>,
        place: GroupManagePlace, kind: ManageKind, permitted: bool, visit: u64, frame: u64) -> bool {
        if self.existing_result(identity, place, kind) {
            if let Some(form) = self.form.as_mut() {
                form.visit = visit;
                form.reset(frame);
                self.open = true;
                return true;
            }
        }
        if self.unresolved_note(identity).is_some() || !permitted { return false; }
        let Some(login) = login.filter(|id| Some(*id) == identity) else { return false; };
        self.form = Some(ManageForm {kind,login,place,visit,name:String::new(),
            selected:vec![],picker: Default::default(), keyboard: None,phase:ManagePhase::Edit,first:frame,armed:None,
            armed_rect:None,tap:Default::default(),voice_layout:None,return_focus:manage_entry(place,kind),
            status:None,refreshed_unknown:false});
        self.open = true;
        true
    }

    fn reset_entry(&mut self) {
        self.entry_paint = None;
        self.entry_tap = super::chat_emoticons::VisibleTap::default();
    }
    fn entry_hit(&mut self, id: Id, frame: u64, hit: ManageHit, ui: &Ui) -> bool {
        if !hit.focused {
            if self.entry_paint.is_some_and(|(old, _, _)| old == id) { self.reset_entry(); }
            return false;
        }
        let stable = self.entry_paint.is_some_and(|(old, rect, at)|
            old == id && rect == hit.rect && at.checked_add(1) == Some(frame));
        if !stable { self.entry_tap = super::chat_emoticons::VisibleTap::default(); }
        let released = self.entry_tap.release(ui, &[(id, hit.rect)]);
        self.entry_paint = (!hit.activated).then_some((id, hit.rect, frame));
        stable && hit.activated && (!hit.pointer_click || released == Some(id))
    }
}

fn manage_key() -> Id { Id::unique("bp-group-management") }
fn manage_entry(place: GroupManagePlace, kind: ManageKind) -> Id {
    Id::unique(("bp-group-manage-entry",place,kind))
}
fn place_on_page(place: GroupManagePlace, page: &Page) -> bool {
    match (place, page) {
        (GroupManagePlace::Roster, Page::Tab(super::Tab::Friends)) => true,
        (GroupManagePlace::Group(g), Page::Group(id)) => g == *id,
        (GroupManagePlace::Voice(g), Page::Voice(_, super::super::steam_ui::VoiceRoute::Group(id))) => g == *id,
        _ => false,
    }
}

pub(super) fn retire_group_surfaces(bp: &mut BigPicture, ui: &Ui, f: &Frame<'_>) {
    let page = bp.page();
    let login = GroupInviteLogin::from_frame(f);
    if let Some(mut invites) = ui.ctx().data(|d| d.get_temp::<GroupInviteUi>(GroupInviteUi::key(bp.in_game()))) {
        let mut changed = false;
        if let Some(review) = invites.review.as_mut() {
            let same_view = matches!(&page, Page::Chat(t) if *t == review.ticket.target);
            let same_login = login == Some(review.ticket.login);
            let owned_focus = (0..=4).any(|phase| bp.focus.current == Some(review.ticket.widget_id(phase)));
            let source_live = same_view && same_login && review.ticket.allowed(&f.app.state, login);
            if !source_live {
                if same_view && owned_focus {
                    let history = same_login && match review.ticket.target {
                        ChatTarget::Friend(_) => true,
                        ChatTarget::Group(group, room) => f.app.state.chat_groups.get(&group)
                            .is_some_and(|g| group_invite_history(g, group, room, review.ticket.login.owner)),
                    };
                    if history {
                        restore_focus_after_invite(bp, true, None);
                    } else {
                        // No guessed composer/history target after permission
                        // or login loss: let the current actual page reconcile.
                        bp.focus.take_press();
                        bp.focus.retire_drawer_pointer_for_repaint();
                        bp.focus.current = None; bp.preferred = None;
                        bp.focus.moved = true;
                    }
                }
                invites.retire_review();
                invites.frame = None;
                invites.view = None;
                changed = true;
            } else if review.revalidate_destination(&f.app.state, super::now_unix()) {
                if owned_focus {
                    // Same still-visible message, new read-only Preview.
                    let id = review.ticket.widget_id(1);
                    bp.focus.take_press();
                    bp.focus.retire_drawer_pointer_for_repaint();
                    bp.focus.current = Some(id); bp.preferred = Some(id);
                    bp.focus.by_pointer = false; bp.focus.moved = true;
                }
                invites.presented = None;
                invites.tap = super::chat_emoticons::VisibleTap::default();
                changed = true;
            }
        }
        if changed { invites.store(bp,ui); ui.ctx().request_repaint(); }
    }
    if let Some(mut state) = ui.ctx().data(|d| d.get_temp::<ManageState>(manage_key())) {
        let identity = GroupInviteLogin::identity(f);
        if !state.open && state.form.as_ref().is_some_and(|form| identity != Some(form.login)) {
            // Clear closed receipts at the same actual identity boundary even
            // when the replacement account is not visiting a management page.
            if let Some(form) = state.form.as_mut() { form.retire(); }
            state.form = None;
            state.frame = None;
            state.entry_scope = None;
            state.reset_entry();
            ui.ctx().data_mut(|d| d.insert_temp(manage_key(), state));
            return;
        }
        if state.open && let Some(form) = state.form.as_mut() {
            let session_ok = if matches!(form.phase, ManagePhase::Result(..)) {
                identity == Some(form.login)
            } else {
                login == Some(form.login)
            };
            if !session_ok || !place_on_page(form.place,&page) || form.visit != bp.page_focus_epoch {
                let keep = matches!(form.phase, ManagePhase::Pending(..) | ManagePhase::Result(..))
                    && identity == Some(form.login);
                form.retire();
                if !keep { state.form = None; }
                state.open = false;
                state.frame = None;
                bp.osk.reset_focus();
                ui.ctx().data_mut(|d| d.insert_temp(manage_key(), state));
            }
        }
    }
}

pub(super) fn close_group_management_tab(bp: &mut BigPicture, ui: &Ui) {
    if let Some(mut state) = ui.ctx().data(|d| d.get_temp::<ManageState>(manage_key())) {
        if state.open && let Some(form) = state.form.as_mut() {
            let keep = matches!(form.phase, ManagePhase::Pending(..) | ManagePhase::Result(..));
            form.retire();
            if !keep { state.form = None; }
            state.open = false;
            state.frame = None;
            bp.osk.reset_focus();
            ui.ctx().data_mut(|d| d.insert_temp(manage_key(),state));
        }
    }
}

fn manage_note(ui: &Ui, f: &Frame<'_>, left: f32, y: &mut f32, width: f32, s: f32, text: &str) {
    let g = ui.painter().layout(text.to_owned(), super::w::font_medium(17.0*s),
        f.t.text, (width-20.0*s).max(1.0));
    draw_manage_note(ui, left, y, s, g, f.t.text);
}
fn voice_manage_note(ui: &Ui, f: &Frame<'_>, left: f32, y: &mut f32, width: f32, s: f32, text: &str) {
    let g = voice_manage_galley(ui, width, s, text, f.t.text);
    draw_manage_note(ui, left, y, s, g, f.t.text);
}
fn draw_manage_note(ui: &Ui, left: f32, y: &mut f32, s: f32,
    g: std::sync::Arc<egui::Galley>, color: egui::Color32)
{
    let h = g.size().y + 12.0*s;
    ui.painter().galley(pos2(left+10.0*s,*y+4.0*s),g,color);
    *y += h;
}
fn voice_manage_galley(ui: &Ui, width: f32, scale: f32, text: &str, color: egui::Color32)
    -> std::sync::Arc<egui::Galley>
{
    let mut job = egui::text::LayoutJob::simple(text.to_owned(),
        super::w::font_medium(17.0 * scale), color, (width - 20.0 * scale).max(1.0));
    // A long unbroken channel name must use wrapping too, never elision.
    job.wrap.break_anywhere = true;
    ui.painter().layout_job(job)
}
fn voice_draft_label(name: &str) -> String {
    format!("{}: {}", t!("Channel name"), name)
}
#[derive(Clone, Copy)]
struct ManageHit { focused: bool, activated: bool, pointer_click: bool, rect: Rect }
fn manage_row(bp: &mut BigPicture, ui: &Ui, f: &Frame<'_>, id: Id, left: f32, y: &mut f32,
    width: f32, s: f32, label: &str, detail: Option<&str>, enabled: bool) -> ManageHit
{
    use super::super::steam_ui::primitives::sp_row_action;
    let h = (52.0*s).max(super::paint::MIN_HIT_TARGET_PX);
    let rect = Rect::from_min_size(pos2(left,*y), vec2(width,h));
    *y += h + 4.0*s;
    let clip = ui.clip_rect().intersect(f.view);
    let complete = rect.intersect(clip) == rect;
    if enabled && ui.is_enabled() {
        // Permit controller scrolling to an off-screen row, but never accept
        // it until the entire actual target is present.
        let hit = sp_row_action(ui,&mut bp.focus,id,rect,clip,label,detail,None,false,s);
        if let Some(r) = &hit.response {
            r.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true,
                detail.map_or_else(|| label.to_owned(), |detail| format!("{label}, {detail}"))));
        }
        return ManageHit { focused: complete && hit.focused, activated: complete && hit.activated,
            pointer_click: hit.response.as_ref().is_some_and(|r| r.clicked_by(egui::PointerButton::Primary)), rect };
    }
    ui.painter().rect_filled(rect,super::paint::radius(3.0*s),SpPalette::GREYNEUTRAL_6);
    super::paint::line(ui.painter(),pos2(rect.left()+12.0*s,rect.center().y),egui::Align2::LEFT_CENTER,
        label,super::w::font_medium(17.0*s),SpPalette::GREYNEUTRAL_11,(rect.width()-24.0*s).max(1.0));
    ManageHit { focused: false, activated: false, pointer_click: false, rect }
}

fn kind_label(kind: ManageKind) -> &'static str { match kind {
    ManageKind::Create => t!("Create group"), ManageKind::Invite(_) => t!("Invite friend"),
    ManageKind::Voice(_) => t!("Create voice channel"),
} }
fn group_name(state: &client::State, id: u64) -> String {
    state.chat_groups.get(&id).map(|g| super::chat_history::sanitize_display_text(&state.group_display_name(g)))
        .unwrap_or_else(||t!("Unavailable").into())
}
fn friend_name(state: &client::State, id: SteamId) -> String {
    super::chat_history::sanitize_display_text(&state.persona(id).display_name())
}

fn review_lines(intent: &ManageIntent, state: &client::State) -> Vec<String> {
    match intent {
        ManageIntent::Create {name,friends} => {
            let mut lines=vec![format!("{}: {}",t!("Group name"),name.as_deref().unwrap_or(t!("Default"))),
                t!("Invite selected friends: {n}",n=friends.len())];
            lines.extend(friends.iter().map(|&id| format!("#{id} · {}", friend_name(state,id))));
            lines
        }
        ManageIntent::Invite {group,friend} => vec![format!("{}: #{group} · {}",t!("Group"),group_name(state,*group)),
            format!("{}: #{friend} · {}",t!("Invite friend"),friend_name(state,*friend)), t!("A group invitation will be sent; it does not join them automatically.").into()],
        ManageIntent::Voice {group,name} => vec![format!("{}: {}",t!("Group"),group_name(state,*group)),
            format!("{}: {}",t!("Channel name"),name), t!("Creates a voice channel without joining or opening the microphone.").into()],
    }
}

fn group_manage_wheel_active(smooth_scroll_delta: egui::Vec2, raw_events: &[egui::Event]) -> bool {
    // A raw wheel step must still disarm actions if a scroll area consumed the delta.
    smooth_scroll_delta != egui::Vec2::ZERO
        || raw_events.iter().any(|event| matches!(
            event, egui::Event::MouseWheel { delta, .. } if *delta != egui::Vec2::ZERO
        ))
}

/// Draw native local draft/review and existing scoped actor receipt controls.
/// Returns (next y, expanded editor); the caller suppresses other page rows
/// when expanded. B/page departure never submits and retires the review.
pub(super) fn group_management(bp: &mut BigPicture, ui: &Ui, f: &mut Frame<'_>,
    place: GroupManagePlace, left: f32, mut y: f32, width: f32, s: f32, active: bool) -> (f32,bool)
{
    let login = GroupInviteLogin::from_frame(f);
    let identity = GroupInviteLogin::identity(f);
    let frame = ui.ctx().cumulative_frame_nr();
    let scrolling = ui.input(|i| group_manage_wheel_active(i.smooth_scroll_delta, &i.raw.events)
        || i.events.iter().any(|e| matches!(e,egui::Event::Touch{phase:egui::TouchPhase::Move | egui::TouchPhase::Cancel,..})))
        || f.stick_scroll != 0.0 || bp.scroll.get(&format!("{}/page",bp.page_state_key())).is_some_and(|sc|sc.pos != sc.target);
    let active = active && ui.is_enabled() && super::super::handoff::focused(ui.ctx())
        && !scrolling && ui.opacity() >= 0.99 && ui.ctx().current_pass_index() == 0 && !ui.ctx().will_discard();
    let mut state = ui.ctx().data(|d| d.get_temp::<ManageState>(manage_key())).unwrap_or_default();
    if let Some(form) = state.form.as_mut() {
        let session_ok = if matches!(form.phase, ManagePhase::Result(..)) {
            identity == Some(form.login)
        } else {
            login == Some(form.login)
        };
        if !session_ok || form.place != place || form.visit != bp.page_focus_epoch {
            form.retire();
            if identity != Some(form.login) || !matches!(form.phase,ManagePhase::Result(..)) {state.form=None;}
            state.open=false;
        }
    }
    let entry_login = login.or_else(|| identity.filter(|id| state.form.as_ref().is_some_and(|form|
        form.login == *id && form.place == place && matches!(form.phase, ManagePhase::Result(..)))));
    let entry_scope = entry_login.filter(|_| active)
        .map(|scope_login| (scope_login, login.is_some(), place, bp.page_focus_epoch));
    if state.entry_scope != entry_scope || entry_scope.is_none() {
        state.reset_entry();
        state.entry_scope = entry_scope;
    }
    if state.open && !state.frame.is_some_and(|prev|prev==frame || prev.checked_add(1)==Some(frame)) {
        if let Some(form)=state.form.as_mut() {form.retire();}
        state.open=false;
    }
    // Permission/target loss retires unsubmitted review instead of allowing
    // a same-number group to revive it later. Preserve uncertain writes as
    // exact Result receipts; never automatically retry.
    let lost_permission = state.open && state.form.as_ref().is_some_and(|form|
        !matches!(form.phase, ManagePhase::Result(..)) && !manage_permitted(&f.app.state, form.login, form.kind));
    if lost_permission {
        if let Some(form) = state.form.as_mut() { form.retire(); }
        if !state.form.as_ref().is_some_and(|form| matches!(form.phase, ManagePhase::Result(..))) {
            state.form = None;
        }
        state.open = false;
        state.reset_entry();
        bp.osk.reset_focus();
        bp.focus.take_press();
        bp.focus.retire_drawer_pointer_for_repaint();
        bp.focus.current = None; bp.preferred = None;
        bp.focus.moved = true;
        ui.ctx().request_repaint();
    }
    state.frame=Some(frame);
    if let GroupManagePlace::Voice(group) = place
        && login.is_some()
        && let Some(name) = super::group_voice::current_group_display_name(&f.app.state, group)
    {
        voice_manage_note(ui, f, left, &mut y, width, s, &format!("{}: {}", t!("Group"), name));
    }
    let kinds: Vec<_> = match place {
        GroupManagePlace::Roster=>vec![ManageKind::Create],
        GroupManagePlace::Group(g)=>vec![ManageKind::Invite(g),ManageKind::Voice(g)],
        GroupManagePlace::Voice(g)=>vec![ManageKind::Voice(g)],
    };
    if !state.open {
        let mut showed_unresolved_note = false;
        for kind in kinds {
            let group_permitted = login.is_some_and(|l|manage_permitted(&f.app.state,l,kind));
            let waiting_roster = matches!(kind, ManageKind::Invite(_))
                && !f.app.state.friend_request_roster_ready();
            let permitted = group_permitted && !waiting_roster;
            let existing = state.existing_result(identity, place, kind);
            let blocked_receipt = (!existing).then(|| state.unresolved_note(identity)).flatten();
            let entry=manage_entry(place,kind);
            let hit=manage_row(bp,ui,f,entry,left,&mut y,width,s,
                if existing {t!("Review previous group request")} else {kind_label(kind)},None,
                active && (existing || (permitted && blocked_receipt.is_none())));
            if let Some(note) = blocked_receipt {
                // No destination, member, draft or receipt details on another
                // group or tab; only the existing fixed action guidance.
                if !showed_unresolved_note {
                    manage_note(ui,f,left,&mut y,width,s,note);
                    showed_unresolved_note = true;
                }
            } else if !permitted && !existing {
                let reason = if group_permitted && waiting_roster {
                    client::chat_delivery::PeerRestriction::UnknownRelationship.label()
                } else { t!("Unavailable: current group permission or login required") };
                manage_note(ui,f,left,&mut y,width,s,reason);
            }
            if state.entry_hit(entry,frame,hit,ui) && !bp.focus.moved && !lost_permission
                && state.open_entry(identity,login,place,kind,permitted,bp.page_focus_epoch,frame)
            {
                state.reset_entry();
                if let Some(form)=state.form.as_ref() {bp.preferred=Some(form.key("cancel",0));}
                ui.ctx().request_repaint();
                break;
            }
        }
        if !state.open {
            ui.ctx().data_mut(|d|d.insert_temp(manage_key(),state));
            return (y,false);
        }
    }
    let Some(mut form)=state.form.take() else {return (y,false);};
    if !active { form.reset(frame); }
    let restricted_selection = if matches!(form.phase, ManagePhase::Edit | ManagePhase::Review(_)) {
        let login = form.login;
        let mut first = None;
        form.selected.retain(|&peer| {
            let restriction = client::chat_delivery::current_peer_relationship(&f.app.state, login.owner, peer).err();
            first = first.or(restriction);
            restriction.is_none()
        });
        first
    } else { None };
    if form.revalidate_selection(&f.app.state, frame) || restricted_selection.is_some() {
        if let Some(reason) = restricted_selection {
            form.phase = ManagePhase::Edit;
            form.status = Some(reason.label());
            form.reset(frame);
        }
        let cancel = form.key("cancel",0);
        bp.focus.take_press();
        bp.focus.retire_drawer_pointer_for_repaint();
        bp.focus.current = Some(cancel); bp.preferred = Some(cancel);
        bp.focus.moved = true;
        ui.ctx().request_repaint();
    }
    form.sync_voice_layout(frame, VoiceManageLayout { clip: ui.clip_rect().intersect(f.view),
        origin: pos2(left, y), width, scale: s });
    form.poll(ui.ctx(),frame);
    manage_note(ui,f,left,&mut y,width,s,kind_label(form.kind));
    let permitted = login == Some(form.login) && manage_permitted(&f.app.state,form.login,form.kind);
    let editable = active && permitted && form.keyboard.is_none();
    let cancel_id=form.key("cancel",0);
    if let Some(message)=form.status {manage_note(ui,f,left,&mut y,width,s,message);}
    if !permitted {manage_note(ui,f,left,&mut y,width,s,t!("Current permission lost; no request will be sent"));}
    if let Some(editing) = form.keyboard {
        // The search buffer is local to this visit, separate from the name
        // sent for explicit review. Done never selects a friend or submits.
        let field = form.key(match editing { ManageField::Name => "name", ManageField::Search => "search" }, 0);
        let draft = match editing { ManageField::Name => &mut form.name, ManageField::Search => &mut form.picker.query };
        let mut close = false;
        let nav=super::super::osk::OskInput{dir:bp.focus.last_dir, confirm:active && frame>form.first && bp.focus.take_press(),
            x:f.x,y:f.y,lt:f.lt,rt:f.rt,lb:f.lb,rb:f.rb,..Default::default()};
        bp.focus.pause_frame();
        bp.osk.sync_target(field, draft);
        if active && permitted && frame>form.first {
            super::super::osk::edit_physical_segment(&mut bp.osk, draft,ui.ctx(),true,false,true,false);
            let actions=super::super::osk::draw_overlay(&mut bp.osk,ui,&f.t,f.s,ui.max_rect(),f.now,t!("Done"),nav);
            for a in actions {
                let result=super::super::osk::apply_overlay_action(&mut bp.osk, draft,a,Some(100),false);
                if result.hide || result.submitted {
                    close = true; break;
                }
            }
        }
        manage_note(ui,f,left,&mut y,width,s,draft);
        if close {
            if editing == ManageField::Search {
                form.picker.page = 0;
                form.picker.reveal = Some(InviteReveal::Search);
            }
            form.keyboard = None;
            bp.osk.reset_focus();
            bp.focus.take_press();
            bp.focus.redirect_direction(field);
            bp.preferred = Some(field);
            form.reset(frame);
        }
        ui.ctx().request_repaint();
    } else {
        match form.phase.clone() {
            ManagePhase::Edit => {
                if matches!(form.kind,ManageKind::Create | ManageKind::Voice(_)) {
                    let name_id=form.key("name",0);
                    let label = if matches!(form.kind, ManageKind::Voice(_)) {
                        if !form.name.is_empty() {
                            // Disclosure scrolls with the page, but cannot make
                            // the actionable Edit card taller than the viewport.
                            voice_manage_note(ui, f, left, &mut y, width, s, &voice_draft_label(&form.name));
                        }
                        t!("Channel name").to_owned()
                    } else if form.name.is_empty() {
                        t!("Name").to_owned()
                    } else {
                        format!("{}: {}", t!("Name"), form.name)
                    };
                    let hit=manage_row(bp,ui,f,name_id,left,&mut y,width,s,&label,Some(t!("Edit")),editable);
                    if (matches!(form.kind,ManageKind::Voice(_)) || !form.name.trim().is_empty())
                        && !valid_group_name(form.name.trim()){
                        manage_note(ui,f,left,&mut y,width,s,t!("Enter a channel or group name of at most 100 characters"));
                    }
                    if form.stable_hit(name_id,frame,hit,ui) && !bp.focus.moved {
                        form.keyboard=Some(ManageField::Name);bp.osk.reset_focus();bp.focus.pause_frame();form.reset(frame);ui.ctx().request_repaint();
                    }
                }
                if matches!(form.kind,ManageKind::Create | ManageKind::Invite(_)) {
                    let group=match form.kind{ManageKind::Invite(g)=>Some(g),_=>None};
                    let search = form.key("search", 0);
                    let needle = form.picker.query.trim().to_lowercase();
                    let mut candidates: Vec<_> = f.app.state.friends.keys().copied()
                        .filter(|&id| eligible_friend(&f.app.state, form.login, group, id)
                            && client::chat_delivery::current_peer_relationship(&f.app.state, form.login.owner, id)
                                == Ok(Relationship::Friend))
                        .filter(|&id| needle.is_empty() || InvitePicker::matches(&needle, id, &friend_name(&f.app.state, id)))
                        .collect();
                    candidates.sort_unstable();
                    let pages = candidates.len().div_ceil(INVITE_PAGE_SIZE).max(1);
                    form.picker.page = form.picker.page.min(pages - 1);
                    if editable && let Some(reveal) = form.picker.reveal.take() {
                        let id = form.picker.restore(&candidates, reveal);
                        let focus = id.map_or(search, |id| form.key("friend", id));
                        bp.focus.take_press();
                        bp.focus.retire_drawer_pointer_for_repaint();
                        bp.focus.redirect_direction(focus);
                        bp.preferred = Some(focus);
                        form.reset(frame);
                    }
                    let query = (!needle.is_empty()).then_some(form.picker.query.as_str());
                    let hit = manage_row(bp, ui, f, search, left, &mut y, width, s, t!("Search friends"), query, editable);
                    if form.stable_hit(search, frame, hit, ui) && !bp.focus.moved {
                        form.keyboard = Some(ManageField::Search);
                        bp.osk.reset_focus(); bp.focus.pause_frame(); form.reset(frame);
                        ui.ctx().request_repaint();
                    }
                    manage_note(ui,f,left,&mut y,width,s,&t!("Selected: {n}",n=form.selected.len()));
                    if candidates.is_empty() {
                        manage_note(ui, f, left, &mut y, width, s, if needle.is_empty() {t!("No eligible friends")} else {t!("No results")});
                    }
                    for &id in candidates.iter().skip(form.picker.page * INVITE_PAGE_SIZE).take(INVITE_PAGE_SIZE) {
                        let key=form.key("friend",id);
                        let chosen=form.selected.contains(&id);
                        // Equal or truncated display names cannot substitute for identity.
                        // Give the entire second line to the same ID shown on review;
                        // eliding a trailing status could otherwise hide its last digit.
                        let identity = format!("#{id}");
                        let name = friend_name(&f.app.state, id);
                        let title = format!("{} · {name}", if chosen {t!("Selected")} else {t!("Select")});
                        let id_width = ui.painter().layout_no_wrap(identity.clone(),
                            super::w::font(super::super::steam_skin::SpTypography::FIELD_DESC * s), f.t.text).size().x;
                        let hit=manage_row(bp,ui,f,key,left,&mut y,width,s,&title,
                            Some(&identity),editable && InvitePicker::identity_fits(width, s, id_width));
                        if form.stable_hit(key,frame,hit,ui) && !bp.focus.moved {
                            form.picker.last_choice = Some(id);
                            if chosen{form.selected.retain(|old|*old!=id);}
                            else if matches!(form.kind,ManageKind::Invite(_)){form.selected=vec![id];}
                            else if form.selected.len()<64{form.selected.push(id);}
                            else{form.status=Some(t!("At most 64 invitees"));}
                            form.reset(frame);
                        }
                    }
                    for (tag,label,can,next) in [("previous",t!("Previous"),form.picker.page>0,form.picker.page.saturating_sub(1)),
                        ("next",t!("Next"),form.picker.page+1<pages,form.picker.page+1)] {
                        let key=form.key(tag,0);
                        let hit=manage_row(bp,ui,f,key,left,&mut y,width,s,label,None,editable&&can);
                        if form.stable_hit(key,frame,hit,ui) && !bp.focus.moved {
                            form.picker.page=next; form.reset(frame);
                            // These rows belonged to the old page. Reveal only
                            // during the next actual registration, after revalidation.
                            form.picker.reveal = Some(candidates.get(next * INVITE_PAGE_SIZE)
                                .copied().map_or(InviteReveal::Search, InviteReveal::Member));
                            ui.ctx().request_repaint();
                        }
                    }
                }
                let review=form.key("review",0);
                let intent=form.intent().filter(|i|i.admissible(&f.app.state,form.login));
                if intent.is_none(){manage_note(ui,f,left,&mut y,width,s,t!("Check the name, selected friends, and current permissions before review"));}
                let hit=manage_row(bp,ui,f,review,left,&mut y,width,s,t!("Review"),None,editable&&intent.is_some()&&form.keyboard.is_none());
                if form.keyboard.is_none() && form.stable_hit(review,frame,hit,ui) && !bp.focus.moved
                    && let Some(intent)=intent {form.phase=ManagePhase::Review(intent);form.reset(frame);bp.preferred=Some(cancel_id);}
            }
            ManagePhase::Review(intent) => {
                for line in review_lines(&intent,&f.app.state){manage_note(ui,f,left,&mut y,width,s,&line);}
                use std::hash::{Hash,Hasher};
                let mut digest=std::collections::hash_map::DefaultHasher::new();
                intent.hash(&mut digest);
                let key=form.key("confirm",digest.finish());
                let same=form.intent().as_ref()==Some(&intent);
                let hit=manage_row(bp,ui,f,key,left,&mut y,width,s,kind_label(form.kind),
                    Some(t!("Confirm")),editable&&same&&intent.admissible(&f.app.state,form.login));
                if form.stable_hit(key,frame,hit,ui) && !bp.focus.moved {
                    if let Some(pending)=intent.dispatch(f,form.login,ui.ctx()) {
                        form.refreshed_unknown=false;
                        form.phase=ManagePhase::Pending(intent,pending,std::time::Instant::now());
                    } else {form.phase=ManagePhase::Edit;form.status=Some(t!("Request not accepted; review and retry"));}
                    form.reset(frame);
                }
                let back=form.key("edit",0);
                let hit=manage_row(bp,ui,f,back,left,&mut y,width,s,t!("Edit"),None,active);
                if form.stable_hit(back,frame,hit,ui) && !bp.focus.moved {
                    form.phase = ManagePhase::Edit;
                    form.reset(frame);
                    if matches!(form.kind, ManageKind::Create | ManageKind::Invite(_)) {
                        form.picker.reveal = Some(form.picker.last_choice
                            .map_or(InviteReveal::Search, InviteReveal::Member));
                    } else {
                        let opener = form.key("review", 0);
                        bp.focus.redirect_direction(opener); bp.preferred = Some(opener);
                    }
                    ui.ctx().request_repaint();
                }
            }
            ManagePhase::Pending(..)=>manage_note(ui,f,left,&mut y,width,s,t!("Request pending")),
            ManagePhase::Result(intent,outcome)=>{
                for line in review_lines(&intent,&f.app.state){manage_note(ui,f,left,&mut y,width,s,&line);}
                let (label,open)=match outcome{
                    ManageOutcome::Created(gid,name_saved)=>{
                        let seen=f.app.state.chat_groups.get(&gid).is_some_and(|g|g.id==gid);
                        manage_note(ui,f,left,&mut y,width,s,&format!("{} #{} · {}",t!("Group"),gid,
                            if seen{group_name(&f.app.state,gid)}else{t!("Refresh groups").into()}));
                        (if name_saved{t!("Group created")}else{t!("Group created; name not confirmed")},seen.then_some(gid))
                    }
                    ManageOutcome::Invited(gid,friend) => {
                        manage_note(ui,f,left,&mut y,width,s,&format!("{} · {}",group_name(&f.app.state,gid),friend_name(&f.app.state,friend)));
                        (t!("Invitation accepted by service; friend has not necessarily joined"),None)
                    }
                    ManageOutcome::VoiceCreated(gid,cid)=>{
                        let channel=f.app.state.chat_groups.get(&gid).filter(|g|g.id==gid)
                            .and_then(|g|super::group_voice::unique_channel(g,cid))
                            .filter(|c|c.voice_allowed);
                        manage_note(ui,f,left,&mut y,width,s,&format!("{} #{} · {} #{} · {}",
                            t!("Group"),gid,t!("Voice channel"),cid,
                            channel.map(|c|super::chat_history::sanitize_display_text(&c.name)).unwrap_or_else(||t!("Refresh groups").into())));
                        (if channel.is_some(){t!("Voice channel created")}else{t!("Voice channel receipt; refresh group to verify channel")},None)
                    }
                    ManageOutcome::Unknown => (t!("Outcome unknown. Recheck groups; do not repeat the write."),None),
                    ManageOutcome::Rejected => (t!("Request rejected"),None),
                };
                manage_note(ui,f,left,&mut y,width,s,label);
                let refresh=form.key("refresh",0);
                let hit=manage_row(bp,ui,f,refresh,left,&mut y,width,s,t!("Refresh groups"),None,active&&login==Some(form.login));
                if form.stable_hit(refresh,frame,hit,ui)&&!bp.focus.moved{
                    f.app.client.send(client::Command::LoadChatGroups);form.refreshed_unknown=true;form.reset(frame);
                }
                if matches!(form.phase,ManagePhase::Result(_,ManageOutcome::Unknown)){
                    // Only explicit local dismissal after reviewing the group
                    // list can discard an unknown result. It sends no request
                    // and never retries the affected write.
                    let key=form.key("ack-unknown",0);
                    let hit=manage_row(bp,ui,f,key,left,&mut y,width,s,t!("I checked the result · Discard draft"),None,
                        active&&form.refreshed_unknown);
                    if form.stable_hit(key,frame,hit,ui)&&!bp.focus.moved {
                        state.open=false;
                        bp.focus.current=Some(form.return_focus);bp.preferred=Some(form.return_focus);
                        state.form=None;
                        ui.ctx().data_mut(|d|d.insert_temp(manage_key(),state));
                        return(y,true);
                    }
                }
                if let Some(gid)=open{
                    let key=form.key("open",gid);
                    let hit=manage_row(bp,ui,f,key,left,&mut y,width,s,t!("Open group"),None,active&&login==Some(form.login));
                    if form.stable_hit(key,frame,hit,ui)&&!bp.focus.moved{
                        bp.open(Page::Group(gid),f.now);state.open=false;
                    }
                }
            }
        }
        let hit=manage_row(bp,ui,f,cancel_id,left,&mut y,width,s,
            if matches!(form.phase,ManagePhase::Result(..)){t!("Close")}else{t!("Cancel")},None,active);
        if form.stable_hit(cancel_id,frame,hit,ui)&&!bp.focus.moved{
            let keep=matches!(form.phase,ManagePhase::Pending(..) | ManagePhase::Result(_,ManageOutcome::Unknown));
            form.retire();
            bp.osk.reset_focus();
            bp.focus.current=Some(form.return_focus);bp.preferred=Some(form.return_focus);
            state.open=false;
            if keep{state.form=Some(form);}
            ui.ctx().data_mut(|d|d.insert_temp(manage_key(),state));
            return(y,true);
        }
    }
    if form.armed.is_some_and(|(id,_)|bp.focus.current!=Some(id)) {
        form.armed = None; form.armed_rect = None;
        form.tap = super::chat_emoticons::VisibleTap::default();
    }
    state.form=Some(form);
    ui.ctx().data_mut(|d|d.insert_temp(manage_key(),state));
    (y,true)
}
fn is_expired(invite_time: u64, now_unix: u64) -> bool {
    // A missing local clock or future-dated record cannot prove freshness.
    invite_time == 0 || now_unix.checked_sub(invite_time).is_none_or(|age| age > INVITE_MAX_AGE_SECS)
}

fn invite_expiry_delay(invite_time: u64, now_unix: u64) -> Option<std::time::Duration> {
    if is_expired(invite_time, now_unix) { return None; }
    let remaining = (INVITE_MAX_AGE_SECS + 1).checked_sub(now_unix.checked_sub(invite_time)?)?;
    Some(std::time::Duration::from_secs(remaining))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum GameAccess {
    Ready,
    NotInstalled,
    Unknown,
    FamilyBlocked,
    NonGame,
}

// The family report is an opaque, equality-comparable current observation.
// Do not keep launch arguments or print raw local/source identities in debug.
#[derive(Clone, PartialEq, Eq)]
struct GameAccessProof {
    source: Id,
    family: Option<(client::family::FamilyGuardScope, client::family::CopyOccupancy)>,
}

impl std::fmt::Debug for GameAccessProof {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("GameAccessProof { .. }")
    }
}

struct GameAccessReadback {
    access: GameAccess,
    proof: Option<GameAccessProof>,
    refresh_after: Option<std::time::Duration>,
}

impl GameAccessReadback {
    fn neutral(access: GameAccess) -> Self {
        Self { access, proof: None, refresh_after: None }
    }
}

fn game_access_readback(state: &client::State, local: &local::LocalState,
    app: AppId, local_rev: u64) -> GameAccessReadback
{
    use client::family::{self, Availability, CopySource, CopyUse, Ownership};
    let unknown = || GameAccessReadback::neutral(GameAccess::Unknown);
    let Some(owner) = family::viewer(state).filter(|_| state.online() && state.launch_epoch != 0) else {
        return unknown();
    };
    let Some(row) = state.apps.as_ref().and_then(|apps| apps.get(&app))
        .filter(|row| app != 0 && row.app_id == app) else { return unknown(); };
    // This is a positive, authenticated PERSONAL receipt, not the cached
    // display catalogue. Its absence does not prove that the game is unowned.
    let personal = state.has_current_catalog_license(app);
    let turn = personal.then(|| state.current_catalog_license.as_ref().map(|p| p.turn)).flatten();
    if row.is_dlc() || local::is_music_kind(&row.kind) {
        return if personal {
            GameAccessReadback {
                access: GameAccess::NonGame,
                proof: Some(GameAccessProof {
                    source: Id::unique(("bp-invite-content", owner, state.launch_epoch, app, turn)),
                    family: None,
                }),
                refresh_after: None,
            }
        } else { unknown() };
    }
    let family_status = family::inspect(state, app);
    if family_status.conflict().is_some()
        || matches!(&family_status.ownership, Ownership::Excluded { owned_by_viewer: false })
    {
        return GameAccessReadback::neutral(GameAccess::FamilyBlocked);
    }

    // A personal licence without confirmed family availability is not proof
    // of a free family copy. A borrowed game needs its exact sole/preferred
    // lender and fresh, connection-scoped occupancy; never choose an alternate.
    let mut family_proof = None;
    let mut refresh_after = None;
    let source = match (&family_status.ownership, &family_status.availability) {
        (Ownership::NoFamily, Availability::NoFamily)
        | (Ownership::Excluded { owned_by_viewer: true }, Availability::Excluded) if personal => owner,
        (Ownership::Owned { .. }, Availability::Available { .. }) if personal => owner,
        (Ownership::Borrowed { lender: Some(lender), .. }, Availability::Available { .. })
            if !personal && *lender != 0 && *lender != owner
                && matches!(family_status.source, CopySource::Sole(id) | CopySource::Preferred(id) if id == *lender) => *lender,
        _ => return unknown(),
    };
    if matches!(family_status.availability, Availability::Available { .. }) {
        let Some(scope) = family::family_guard_scope(state).filter(|s| s.has_connection_identity()) else {
            return unknown();
        };
        let Some((occupancy, remaining)) = family::copy_occupancy_with_lifetime(state, app) else {
            return unknown();
        };
        if occupancy.copy_use(source) != CopyUse::NotInUseByOther {
            return unknown();
        }
        family_proof = Some((scope, occupancy));
        refresh_after = Some(remaining);
    }
    if state.fresh_other_device_playing().is_some_and(|(blocked, _)| blocked) {
        return unknown();
    }

    // On the managed platform games is folded by AppID. Use the complete
    // installed-copy projection, not a coincidental display-list winner.
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    let rows = {
        if !local.incomplete_scans.is_empty() { return unknown(); }
        &local.installations
    };
    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
    let rows = &local.games;
    if local.libraries.is_empty() { return unknown(); }
    let mut copies = rows.iter().filter(|g| g.app_id == app);
    let copy = copies.next();
    if copies.next().is_some() { return unknown(); }
    let (access, copy_id) = match copy {
        None => (GameAccess::NotInstalled, None),
        Some(copy) if local.libraries.contains(&copy.library) && !copy.install_dir.as_os_str().is_empty() => {
            let access = match copy.state {
                InstallState::Installed => GameAccess::Ready,
                InstallState::Downloading => GameAccess::NotInstalled,
                InstallState::Unknown | InstallState::UpdateRequired => GameAccess::Unknown,
            };
            (access, Some(Id::unique((&copy.library, &copy.install_dir))))
        }
        _ => return unknown(),
    };
    if access == GameAccess::Unknown { return unknown(); }
    GameAccessReadback {
        access,
        proof: Some(GameAccessProof {
            source: Id::unique(("bp-invite-access", owner, state.launch_epoch, app, turn, source, local_rev, copy_id)),
            family: family_proof,
        }),
        refresh_after,
    }
}

#[cfg(test)]
fn game_access(state: &client::State, local: &local::LocalState, app: AppId) -> GameAccess {
    game_access_readback(state, local, app, 0).access
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum InviteStatus {
    Joinable,
    NeedsInstall,
    NonGameStore,
    Unknown,
    FamilyBlocked,
    ViewGame,
}

fn invite_status(card: &Card, access: GameAccess) -> InviteStatus {
    match access {
        GameAccess::Unknown => InviteStatus::Unknown,
        GameAccess::FamilyBlocked => InviteStatus::FamilyBlocked,
        GameAccess::NonGame => InviteStatus::NonGameStore,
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
        InviteStatus::NeedsInstall | InviteStatus::Unknown | InviteStatus::FamilyBlocked | InviteStatus::ViewGame =>
            InviteTarget::Game(card.app),
        InviteStatus::NonGameStore => InviteTarget::Store(card.app),
    }
}

fn primary_action_label(status: InviteStatus, decision: InviteDecision) -> &'static str {
    match status {
        InviteStatus::Joinable if decision == InviteDecision::Accepted => t!("View friend"),
        InviteStatus::Joinable => t!("Accept"),
        InviteStatus::NeedsInstall => t!("Not installed"),
        InviteStatus::NonGameStore => t!("Store page"),
        InviteStatus::Unknown | InviteStatus::FamilyBlocked | InviteStatus::ViewGame => t!("Game details"),
    }
}

fn secondary_action_label(status: InviteStatus, decision: InviteDecision) -> &'static str {
    if status == InviteStatus::Joinable && decision == InviteDecision::Pending {
        t!("Decline")
    } else {
        t!("Dismiss")
    }
}

// Read the authoritative room tail even when it is a tombstone. Do not
// search older rows for a replacement or choose between duplicate ordinals.
fn current_group_game_message(state: &client::State, group: u64, room: u64) -> Option<&model::GroupMessage> {
    let stored = state.chat_groups.get(&group)?;
    if !group_invite_history(stored, group, room, state.steam_id) { return None; }
    let channel = super::group_voice::unique_channel(stored, room)?;
    let history = state.group_messages.get(&(group, room))?;
    let m = super::chat_history::newest_room_message(group, room, history)?;
    if !super::chat_history::group_history_current(
        Some((m.time, m.from)), channel.time_last_message, channel.accountid_last_message,
    ) || history.iter().filter(|row| (row.group_id, row.chat_id, row.time, row.ordinal)
        == (group, room, m.time, m.ordinal)).take(2).count() != 1 {
        return None;
    }
    Some(m)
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
            let m = current_group_game_message(state, group, room)?;
            if m.deleted || m.server_msg.is_some() { return None; }
            (m.from, m.time, m.ordinal, m.invite.as_ref()?)
        }
    };
    if from == 0 || from == state.steam_id || invite.app_id == 0 || time == 0 { return None; }
    Some((from, time, ordinal, invite))
}

fn invite_id(state: &client::State, target: ChatTarget) -> Option<Id> {
    let (from, time, ordinal, invite) = raw_tail(state, target)?;
    Some(invite_event_id(state.steam_id, target, from, time, ordinal, invite))
}

fn invite_event_id(owner: SteamId, target: ChatTarget, from: SteamId, time: u64,
                   ordinal: u32, invite: &GameInvite) -> Id {
    let destination = crate::builtin::chat_render::invite_tag(&invite.connect);
    Id::unique(("bp-invite-id", owner, target, from, invite.app_id, time, ordinal, destination))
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

// One timeline head per authenticated account and group room, shared by
// QAM and both chat surfaces. Only opaque identities and ordering are kept;
// a missing snapshot cannot erase a terminal decision or rewind a room.
#[derive(Clone, Copy)]
struct ObservedGroupGameInvite {
    login: GroupInviteLogin,
    position: (u64, u32),
    id: Option<Id>,
    retired: bool,
}

#[derive(Clone, Default)]
struct GroupGameInviteAvailability {
    rooms: std::collections::HashMap<Id, ObservedGroupGameInvite>,
}

impl GroupGameInviteAvailability {
    fn room_key(owner: SteamId, target: ChatTarget) -> Id {
        Id::unique(("group-game-invite-room", owner, target))
    }

    fn allows(&mut self, state: &client::State, login: GroupInviteLogin, target: ChatTarget, now: u64) -> bool {
        let ChatTarget::Group(group, room) = target else { return false; };
        if group == 0 || room == 0 || login.owner == 0 || login.login == 0 || login.epoch == 0
            || login.owner != state.steam_id || login.epoch != state.launch_epoch
            || !state.online() || state.phase != client::state::Phase::LoggedIn || state.account == "demo" {
            return false;
        }
        let Some(m) = current_group_game_message(state, group, room) else { return false; };
        let position = (m.time, m.ordinal);
        if m.time == 0 { return false; }
        let id = m.invite.as_ref()
            .filter(|i| m.from != 0 && m.from != login.owner && i.app_id != 0)
            .map(|i| invite_event_id(login.owner, target, m.from, m.time, m.ordinal, i));
        let retired = id.is_none() || m.deleted || m.server_msg.is_some()
            || now.checked_sub(m.time).is_some_and(|age| age > INVITE_MAX_AGE_SECS);
        let key = Self::room_key(login.owner, target);
        if let Some(seen) = self.rooms.get_mut(&key) {
            if position < seen.position { return false; }
            if position == seen.position {
                // The same server row cannot change identity or become actionable
                // again after a relogin, confirmed expiry, delete or local response.
                seen.retired |= retired || seen.id != id || seen.login != login;
                return !seen.retired && !is_expired(m.time, now);
            }
            *seen = ObservedGroupGameInvite { login, position, id, retired };
        } else {
            // Don't allocate for unrelated text-only chats. Under pressure,
            // withhold a new shortcut rather than evict earlier safety history.
            const MAX_TRACKED_ROOMS: usize = 1024;
            if id.is_none() || self.rooms.len() >= MAX_TRACKED_ROOMS { return false; }
            self.rooms.insert(key, ObservedGroupGameInvite { login, position, id, retired });
        }
        !retired && !is_expired(m.time, now)
    }

    fn respond(&mut self, login: GroupInviteLogin, target: ChatTarget, id: Id) {
        if let Some(seen) = self.rooms.get_mut(&Self::room_key(login.owner, target))
            && seen.login == login && seen.id == Some(id)
        {
            seen.retired = true;
        }
    }
}

fn with_group_game_invites<T>(ctx: &egui::Context, f: impl FnOnce(&mut GroupGameInviteAvailability) -> T) -> T {
    ctx.data_mut(|data| f(data.get_temp_mut_or_default::<GroupGameInviteAvailability>(
        Id::unique("bp-group-game-invite-availability"),
    )))
}

/// A QAM row is only a local link to an already managed chat card. Neither
/// the notification payload nor the chat prose can become a command.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::bigpicture) struct QamIncomingInvite {
    pub(in crate::bigpicture) target: ChatTarget,
    pub(in crate::bigpicture) identity: Id,
    pub(in crate::bigpicture) time: u64,
    from: SteamId,
    app: AppId,
}

impl QamIncomingInvite {
    pub(in crate::bigpicture) fn label(self, state: &client::State, private: bool) -> String {
        if private { t!("New chat messages").to_owned() } else { caption(state, self.app) }
    }
}

// Chat is a presentation/input scope; login provenance is intentionally not.
fn invite_login_scope(owner: SteamId, login: u64, epoch: u64) -> Id {
    Id::unique(("bp-chat-invite-login", owner, login, epoch))
}

fn qam_invite_at(state: &client::State, login: GroupInviteLogin, target: ChatTarget,
    now: u64, guard: &InviteGuard) -> Option<QamIncomingInvite>
{
    if state.steam_id != login.owner || state.launch_epoch != login.epoch { return None; }
    let card = latest_at(state, target, Some(now))?;
    let tail = invite_id(state, target)?;
    if guard.account_scope == Some(Id::unique(("bp-chat-invite-owner", state.steam_id)))
        && (guard.retired.contains(&Some(tail))
            || matches!(guard.decision(tail), InviteDecision::Dismissed | InviteDecision::Declined)
            || guard.observed_before_login(tail, Some(invite_login_scope(login.owner, login.login, login.epoch))))
    { return None; }
    // QAM opens the already managed chat, not the presence-gated action in
    // it. Keep the row identity stable if the same friend changes lobbies.
    // The tail ID still distinguishes two invitations within the same second.
    let identity = Id::unique(("qam-incoming-invite", login, tail));
    Some(QamIncomingInvite { target, identity, time: card.time, from: card.from, app: card.app })
}

fn qam_group_invite_at(state: &client::State, login: GroupInviteLogin, target: ChatTarget,
    now: u64, guard: &InviteGuard, availability: &mut GroupGameInviteAvailability,
) -> Option<QamIncomingInvite> {
    if !availability.allows(state, login, target, now) { return None; }
    qam_invite_at(state, login, target, now, guard)
}

fn collect_current_qam_invites(state: &client::State, login: GroupInviteLogin, now: u64,
    guard: &InviteGuard, availability: &mut GroupGameInviteAvailability,
) -> Vec<QamIncomingInvite> {
    let mut cards: Vec<_> = state.chats.iter().map(|(id, _)| ChatTarget::Friend(*id))
        .filter_map(|target| qam_invite_at(state, login, target, now, guard)).collect();
    cards.extend(state.group_messages.iter().filter_map(|(&(group, room), _)| {
        let target = ChatTarget::Group(group, room);
        qam_group_invite_at(state, login, target, now, guard, availability)
    }));
    // Both direct and group candidates still need this login's verified
    // relationship; the group room/row retirement is an additional gate.
    cards.retain(|card|
        client::chat_delivery::current_peer_relationship(state, login.owner, card.from).is_ok());
    cards
}

pub(in crate::bigpicture) fn qam_incoming(
    app: &crate::app::SteamApp, ctx: &egui::Context, in_game: bool,
) -> Vec<QamIncomingInvite> {
    let Some(login) = GroupInviteLogin::from_app(app) else { return Vec::new(); };
    let state = &app.state;
    let now = super::now_unix();
    let guard = ctx.data(|d| d.get_temp::<InviteGuard>(guard_key(in_game))).unwrap_or_default();
    let mut cards = with_group_game_invites(ctx, |availability|
        collect_current_qam_invites(state, login, now, &guard, availability));
    cards.sort_by_key(|c| (std::cmp::Reverse(c.time), c.identity.value()));
    if let Some(delay) = cards.iter().filter_map(|c| invite_expiry_delay(c.time, now)).min() {
        ctx.request_repaint_after(delay);
    }
    cards
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::bigpicture) enum QamInviteNotice {
    Ordinary,
    Card(QamIncomingInvite),
    Uncertain,
}

impl QamInviteNotice {
    pub(in crate::bigpicture) fn identity(self) -> Option<Id> {
        match self {
            Self::Ordinary => None,
            Self::Card(card) => Some(card.identity),
            Self::Uncertain => Some(Id::unique("qam-invite-uncertain")),
        }
    }
}

/// kind/from/time alone are insufficient to route a group notification.
/// Require an exact unique received message from the already typed history,
/// not an AppID guess, raw JSON link, invitation prose or nearby timestamp.
pub(in crate::bigpicture) struct QamInviteNoticeIndex {
    rows: std::collections::HashMap<(SteamId, u64), (usize, Option<(ChatTarget, AppId)>)>,
}

impl QamInviteNoticeIndex {
    pub(in crate::bigpicture) fn new<'a>(
        state: &client::State, notices: impl Iterator<Item = &'a model::Notification>,
    ) -> Self {
        // Build once per bounded notification view, not once per notice or
        // painted avatar. Only exact keys of kind13 are needed.
        let mut rows: std::collections::HashMap<_, (usize, Option<(ChatTarget, AppId)>)> = notices
            .filter(|n| n.kind == 13 && n.time != 0)
            .filter_map(|n| n.from.filter(|&id| id != 0 && id != state.steam_id)
                .map(|id| ((id, n.time), (0, None)))).collect();
        let has_keys = !rows.is_empty();
        let mut observe = |target, from, time, invite: Option<&GameInvite>| {
            if let Some((count, typed)) = rows.get_mut(&(from, time)) {
                *count = count.saturating_add(1);
                if let Some(invite) = invite { *typed = Some((target, invite.app_id)); }
            }
        };
        if has_keys {
            for (&id, history) in state.chats.iter() {
                for m in history.iter().filter(|m| m.friend == id && m.from == id) {
                    observe(ChatTarget::Friend(id), m.from, m.time, m.invite.as_ref());
                }
            }
            for (&(group, room), history) in state.group_messages.iter() {
                for m in history.iter().filter(|m| m.group_id == group && m.chat_id == room) {
                    // Even a retracted or inaccessible typed row prevents us
                    // from guessing that it was a direct-friend notification.
                    observe(ChatTarget::Group(group, room), m.from, m.time, m.invite.as_ref());
                }
            }
        }
        Self { rows }
    }

    pub(in crate::bigpicture) fn resolve(
        &self, notice: &model::Notification, cards: &[QamIncomingInvite],
    ) -> QamInviteNotice {
        use QamInviteNotice::*;
        if notice.kind != 13 { return Ordinary; }
        let Some(sender) = notice.from else { return Ordinary; };
        let Some(&(matches, Some((target, app)))) = self.rows.get(&(sender, notice.time))
            else { return Ordinary; };
        if matches != 1 || app == 0
            || notice.app_id.is_some_and(|id| id != 0 && id != 753 && id != app) { return Uncertain; }
        cards.iter().find(|c| c.target == target && c.time == notice.time && c.from == sender && c.app == app)
            .copied().map_or(Uncertain, Card)
    }
}

#[cfg(test)]
fn qam_invite_notice(
    state: &client::State, notice: &model::Notification, cards: &[QamIncomingInvite],
) -> QamInviteNotice {
    QamInviteNoticeIndex::new(state, std::iter::once(notice)).resolve(notice, cards)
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
#[derive(Clone, Debug, Default, PartialEq)]
struct InviteGuard {
    account_scope: Option<Id>,
    scope: Option<Id>,
    login_scope: Option<Id>,
    retired: [Option<Id>; 16],
    last_online: Option<Id>,
    // Keep login provenance for recent visible tails across conversation
    // changes. Opaque account-local IDs only, with no invitation payload.
    observed: [Option<(Id, Id)>; 32],
    // A re-ordered tail must not re-offer a previously dismissed lobby.
    // Bounded per-surface state contains only opaque IDs, never connect strings.
    decisions: [Option<(Id, InviteDecision)>; 16],
    focus_keys: Option<(Id, Id)>,
    presented: Option<(Id, u64, u64)>,
    access: Option<(GameAccess, Option<GameAccessProof>)>,
    tap: super::chat_emoticons::VisibleTap,
    history_focus: Option<Id>,
    feedback: Option<(Id, std::time::Instant)>,
}

impl InviteGuard {
    fn retire_tail(&mut self, id: Option<Id>) {
        let Some(id) = id else { return; };
        let end = self.retired.iter().position(|entry| *entry == Some(id))
            .unwrap_or(self.retired.len() - 1);
        self.retired[..=end].rotate_right(1);
        self.retired[0] = Some(id);
    }

    fn observed_before_login(&self, tail: Id, login: Option<Id>) -> bool {
        self.observed.iter().flatten().any(|&(id, seen)| id == tail && Some(seen) != login)
    }

    fn observe_online(&mut self, tail: Id) {
        let Some(login) = self.login_scope else { return; };
        let end = self.observed.iter().position(|entry| *entry == Some((tail, login)))
            .unwrap_or(self.observed.len() - 1);
        self.observed[..=end].rotate_right(1);
        self.observed[0] = Some((tail, login));
    }

    fn bind_session(&mut self, account_scope: Id, logical_scope: Id, login_scope: Id) {
        if self.account_scope != Some(account_scope) {
            *self = Self { account_scope: Some(account_scope), scope: Some(logical_scope), ..Self::default() };
        } else if self.scope != Some(logical_scope) {
            // A local decline/dismissal is not undone by reading another
            // conversation. Invite IDs already include viewer and chat.
            // Focus, feedback, and an in-progress press never cross chats.
            *self = Self {
                account_scope: Some(account_scope),
                scope: Some(logical_scope),
                retired: self.retired,
                decisions: self.decisions,
                observed: self.observed,
                ..Self::default()
            };
        }
        if self.login_scope != Some(login_scope) {
            // A relogin to the same account does not resurrect an old
            // cached invitation, but all old input/presentation is retired.
            self.retire_tail(self.last_online);
            self.last_online = None;
            self.reset_input();
            self.history_focus = None;
            self.feedback = None;
            self.login_scope = Some(login_scope);
        }
    }

    fn allow(&mut self, online: bool, current: Option<Id>) -> bool {
        if !online {
            self.retire_tail(self.last_online);
            self.retire_tail(current);
            self.last_online = None;
            self.reset_input();
            return false;
        }
        let Some(id) = current else {
            // A refresh can temporarily empty the list. A cached tail returning
            // after that gap is not a new invitation or a new decision.
            return false;
        };
        if self.retired.contains(&Some(id)) || self.observed_before_login(id, self.login_scope) {
            return false;
        }
        if matches!(self.decision(id), InviteDecision::Declined | InviteDecision::Dismissed) {
            return false;
        }
        // Only the current tail has an actionable shortcut. Once a different
        // eligible tail supersedes it in this conversation, a transient
        // reorder must not loan the old invitation a new presentation.
        if self.last_online != Some(id) {
            self.retire_tail(self.last_online);
            self.reset_input();
        }
        self.last_online = Some(id);
        self.observe_online(id);
        true
    }

    // A positively observed expiry cannot become a fresh invite after a
    // wall-clock correction. Missing/future clocks are not evidence of age.
    fn observe_expiry(&mut self, id: Id, time: u64, now: u64) {
        if now.checked_sub(time).is_some_and(|age| age > INVITE_MAX_AGE_SECS) {
            self.retire_tail(Some(id));
            if self.last_online == Some(id) { self.last_online = None; }
            self.reset_input();
        }
    }

    // A release from the previous card must not accept a different game/lobby
    // or a new action after ownership, account or live presence changed.
    fn presented_with_neutral(&mut self, action: Id, frame: u64, neutral: bool) -> bool {
        if let Some((previous, first, last)) = self.presented
            && previous == action && (frame == last || last.checked_add(1) == Some(frame))
        {
            self.presented = Some((action, first, frame));
            return frame > first;
        }
        self.tap = super::chat_emoticons::VisibleTap::default();
        self.presented = neutral.then_some((action, frame, frame));
        false
    }

    #[cfg(test)]
    fn already_presented(&mut self, action: Id, frame: u64) -> bool {
        self.presented_with_neutral(action, frame, true)
    }

    fn bind_access(&mut self, access: GameAccess, proof: Option<GameAccessProof>) {
        let current = Some((access, proof));
        if self.access != current {
            self.reset_input();
            self.access = current;
        }
    }

    fn reset_input(&mut self) {
        self.presented = None;
        self.access = None;
        self.tap = super::chat_emoticons::VisibleTap::default();
    }

    fn decision(&self, id: Id) -> InviteDecision {
        self.decisions.iter().flatten().find_map(|(key, decision)| (*key == id).then_some(*decision))
            .unwrap_or(InviteDecision::Pending)
    }

    fn record_navigation(&mut self, id: Id, status: InviteStatus) {
        // Read-only game/store details are not an acceptance of an invite.
        if status == InviteStatus::Joinable {
            self.record(id, InviteDecision::Accepted);
        }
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
    // The old invite's confirmation/pointer contact belongs to the retired
    // row, never the restored message/composer or a replacement invite.
    bp.drafts.retire_chat_handoff();
    bp.focus.take_press();
    bp.focus.retire_drawer_pointer_for_repaint();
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

// Local reader state only. Group navigation also carries the exact ticket
// (redacted in Debug) for live-row validation on the return visit.
// An unrelated room/account/surface must never inherit this bookmark.
#[derive(Clone, Debug, PartialEq)]
struct ReaderReturn {
    scope: Id,
    // Only the exact reviewed destination may retain a group-navigation
    // bookmark. Other chat/account/session transitions consume it.
    through: Option<Id>,
    via: Id,
    focus: Id,
    group_ticket: Option<GroupInviteTicket>,
    follow: bool,
    position: f32,
    target_position: f32,
}

#[derive(Clone)]
struct GroupReturnFocus {
    view: (ChatTarget, bool, u64),
    ticket: GroupInviteTicket,
}

fn return_focus_key(in_game: bool) -> Id {
    Id::unique(("bp-group-invite-return-focus", in_game))
}

fn return_key(in_game: bool) -> Id {
    Id::unique(("bp-chat-invite-return", in_game))
}

fn take_reader(ctx: &egui::Context, in_game: bool, scope: Id, current: Option<Id>) -> Option<ReaderReturn> {
    ctx.data_mut(|d| {
        let key = return_key(in_game);
        let saved = d.get_temp::<ReaderReturn>(key)?;
        if saved.scope != scope && saved.through == Some(scope) {
            return None;
        }
        d.remove::<ReaderReturn>(key);
        Some(saved)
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

pub(super) fn returned_to_history(bp: &mut BigPicture, ui: &Ui, scope: Id, target: ChatTarget) {
    let Some(saved) = take_reader(ui.ctx(), bp.in_game(), scope, bp.focus.current)
        else { return };
    if let Some(ticket) = saved.group_ticket.clone() {
        let in_game = bp.in_game();
        let key = return_focus_key(in_game);
        let view = (target, in_game, bp.page_focus_epoch);
        ui.ctx().data_mut(|d| d.insert_temp(key, GroupReturnFocus { view, ticket }));
        ui.ctx().request_repaint();
    }
    restore_reader_state(bp, target, saved);
}

fn restore_reader_state(bp: &mut BigPicture, target: ChatTarget, saved: ReaderReturn) {
    bp.chat_follow = saved.follow;
    if !saved.follow {
        let scroller = bp.scroller(&format!("chat-{target:?}"));
        scroller.pos = saved.position;
        scroller.target = saved.target_position;
    }
    let focus = if saved.group_ticket.is_some() { super::chat_history_id() } else { saved.focus };
    restore_focus_after_invite(bp, true, Some(focus));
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

// Measure the exact game invitation action captions. The primary preview may
// elide its long display title after two lines, but neither decision label
// can be elided or painted over the other at larger text scales.
struct InviteRowText {
    label: std::sync::Arc<egui::Galley>,
    action: Option<std::sync::Arc<egui::Galley>>,
    label_at: egui::Vec2,
    action_at: egui::Vec2,
    content_h: f32,
    height: f32,
    icon_x: f32,
}

impl InviteRowText {
    fn bounds(&self, rect: Rect) -> (Rect, Option<Rect>) {
        let origin = rect.min + vec2(0.0, (rect.height() - self.content_h) * 0.5);
        (Rect::from_min_size(origin + self.label_at, self.label.size()),
            self.action.as_ref().map(|g| Rect::from_min_size(origin + self.action_at, g.size())))
    }

    fn paint(&self, p: &egui::Painter, rect: Rect, label: egui::Color32, action: egui::Color32) {
        let (label_rect, action_rect) = self.bounds(rect);
        let p = p.with_clip_rect(rect.intersect(p.clip_rect()));
        p.galley(label_rect.min, self.label.clone(), label);
        if let (Some(g), Some(at)) = (&self.action, action_rect) {
            p.galley(at.min, g.clone(), action);
        }
    }
}

fn invite_galley(p: &egui::Painter, text: &str, font: egui::FontId, width: f32,
    max_rows: usize) -> std::sync::Arc<egui::Galley> {
    let mut job = egui::text::LayoutJob::simple(text.to_owned(), font, egui::Color32::PLACEHOLDER, width.max(1.0));
    job.wrap.max_rows = max_rows;
    job.wrap.break_anywhere = true;
    job.wrap.overflow_character = (max_rows != usize::MAX).then_some('…');
    p.layout_job(job)
}

fn measure_invite_row(p: &egui::Painter, width: f32, s: f32,
    label: &str, action: &str, preview_rows: usize) -> InviteRowText {
    let inset = (49.0 * s).min(width * 0.36);
    let pad = (18.0 * s).min(width * 0.13);
    let room = (width - inset - pad).max(1.0);
    let label_font = super::w::font_semibold(20.0 * s);
    let action_font = super::w::font_semibold(19.0 * s);
    let action_w = p.layout_no_wrap(action.to_owned(), action_font.clone(), egui::Color32::PLACEHOLDER).size().x;
    let has_action = !action.is_empty();
    let gap = 12.0 * s;
    let inline = has_action && action_w + gap + (88.0 * s).min(room * 0.38) <= room;
    let label_room = if inline { room - gap - action_w } else { room };
    let label = invite_galley(p, label, label_font, label_room, if has_action { preview_rows } else { usize::MAX });
    let action = has_action.then(|| invite_galley(p, action, action_font,
        if inline { action_w + 1.0 } else { room }, usize::MAX));
    let (content_h, label_y, action_y) = if let Some(value) = &action {
        if inline {
            let h = label.size().y.max(value.size().y);
            (h, (h - label.size().y) * 0.5, (h - value.size().y) * 0.5)
        } else {
            let action_y = label.size().y + 4.0 * s;
            (action_y + value.size().y, 0.0, action_y)
        }
    } else { (label.size().y, 0.0, 0.0) };
    let action_x = action.as_ref().map_or(inset, |g| width - pad - g.size().x);
    InviteRowText { label_at: vec2(inset, label_y), action_at: vec2(action_x, action_y),
        label, action, content_h, height: (62.0 * s).max(content_h + 16.0 * s),
        icon_x: (26.0 * s).min(inset * 0.55) }
}

struct SteamInviteLayout {
    primary: Rect,
    secondary: Rect,
    main_text: InviteRowText,
    secondary_text: InviteRowText,
}

fn steam_invite_layout(p: &egui::Painter, area: Rect, s: f32, preview: &str,
    action: &str, secondary_label: &str) -> Option<SteamInviteLayout> {
    let width = area.width();
    let gap = 10.0 * s;
    let secondary_w = (p.layout_no_wrap(secondary_label.to_owned(), super::w::font_semibold(20.0 * s),
        egui::Color32::PLACEHOLDER).size().x + 67.0 * s).max(130.0 * s);
    let side_possible = width >= 360.0 * s && secondary_w <= width * 0.42
        && width - secondary_w - gap >= 220.0 * s;
    let try_layout = |side: bool, preview_rows: usize| {
        let main_w = if side { width - secondary_w - gap } else { width };
        let secondary_w = if side { secondary_w } else { width };
        let main_text = measure_invite_row(p, main_w, s, preview, action, preview_rows);
        let secondary_text = measure_invite_row(p, secondary_w, s, secondary_label, "", usize::MAX);
        let (primary, secondary) = if side {
            let h = main_text.height.max(secondary_text.height);
            (Rect::from_min_size(area.left_bottom() - vec2(0.0,h), vec2(main_w,h)),
                Rect::from_min_size(area.right_bottom() - vec2(secondary_w,h), vec2(secondary_w,h)))
        } else {
            let secondary = Rect::from_min_size(area.left_bottom() - vec2(0.0,secondary_text.height),
                vec2(secondary_w,secondary_text.height));
            let primary = Rect::from_min_size(pos2(area.left(), secondary.top() - gap - main_text.height),
                vec2(main_w, main_text.height));
            (primary, secondary)
        };
        // Do not overlap the reading surface or authorize a partially-painted
        // choice at the smallest viewport. Both labels must actually fit.
        if primary.top() - 12.0 * s < area.top() + 40.0 * s { return None; }
        let fits = |rect: Rect, text: &InviteRowText| {
            let (label, action) = text.bounds(rect);
            rect.contains_rect(label) && action.is_none_or(|g| rect.contains_rect(g)
                && !label.intersect(g).is_positive())
        };
        if !fits(primary, &main_text) || !fits(secondary, &secondary_text) { return None; }
        Some(SteamInviteLayout { primary, secondary, main_text, secondary_text })
    };
    // Preserve the normal two-line presentation. A localized action may
    // need more vertical space in a narrow column; try the full-width row,
    // then compact only the preview title. Actions never truncate.
    side_possible.then(|| try_layout(true, 2)).flatten()
        .or_else(|| try_layout(false, 2))
        .or_else(|| side_possible.then(|| try_layout(true, 1)).flatten())
        .or_else(|| try_layout(false, 1))
}

fn invite_action_layout(key: Id, main: Rect, secondary: Rect) -> Id {
    let xy = |r: Rect| [r.min.x.to_bits(), r.min.y.to_bits(), r.max.x.to_bits(), r.max.y.to_bits()];
    Id::unique((key, xy(main), xy(secondary)))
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
    let logical_scope = Id::unique((state.steam_id, target));
    let scope = super::chat_history::reader_scope(state.steam_id, f.app.qam_identity_epochs().0, state.launch_epoch, target);
    let tail_id = invite_id(state, target);
    let mut guard = ui.ctx().data(|d| d.get_temp::<InviteGuard>(guard_key(bp.in_game()))).unwrap_or_default();
    let account_scope = Id::unique(("bp-chat-invite-owner", state.steam_id));
    let login_scope = invite_login_scope(state.steam_id, f.app.qam_identity_epochs().0, state.launch_epoch);
    guard.bind_session(account_scope, logical_scope, login_scope);
    let source_allowed = match target {
        ChatTarget::Friend(_) => true,
        ChatTarget::Group(group, room) => state.chat_groups.get(&group)
            .is_some_and(|g| group_invite_history(g, group, room, state.steam_id)),
    };
    let now = super::now_unix();
    if let (Some(id), Some((_, time, _, _))) = (tail_id, raw_tail(state, target)) {
        guard.observe_expiry(id, time, now);
    }
    // A candidate from cached history must still pass the current account's
    // relationship check. The reason is only text; it cannot arm an action.
    let relationship_denial = raw_tail(state, target).and_then(|(from, time, _, _)| {
        (!is_expired(time, now)).then(|| {
            client::chat_delivery::current_peer_relationship(state, state.steam_id, from).err()
        }).flatten()
    });
    let group_login = match target {
        ChatTarget::Group(..) => GroupInviteLogin::from_frame(f),
        ChatTarget::Friend(_) => None,
    };
    let group_allowed = matches!(target, ChatTarget::Friend(_)) || group_login.is_some_and(|login|
        with_group_game_invites(ui.ctx(), |availability| availability.allows(state, login, target, now)));
    // Membership/row continuity and relationship admission are independent.
    let card = (group_allowed && relationship_denial.is_none())
        .then(|| latest_at(state, target, Some(now))).flatten();
    // Offline/access-loss still retires the cached raw identity; a blocked,
    // expired or uncertain online candidate never replaces a live identity.
    let allowed = guard.allow(online && source_allowed,
        if online && source_allowed { tail_id.filter(|_| card.is_some()) } else { tail_id });
    let steam_skin = super::chat_history::is_steam_skin(ui.ctx());
    let url_open = steam_skin && ui.ctx().data(|d|
        d.get_temp::<Option<String>>(Id::unique(("bp-chat-pending-url", target))).flatten().is_some());
    let uncovered = ui.is_enabled() && ui.opacity() >= 0.99 && !url_open
        && !bp.chat_keys && !bp.chat_emoticon_picker && bp.chat_visible(target, ui.ctx())
        && super::super::handoff::focused(ui.ctx());
    if online && uncovered { remember_history_focus(bp, target, &mut guard); }
    let has_history = area.height() >= 40.0 * s;
    let hide = |bp: &mut BigPicture, guard: &mut InviteGuard| {
        guard.reset_input();
        if guard.owns_focus(bp.focus.current) {
            guard.focus_keys = None;
            restore_focus_after_invite(bp, has_history, guard.history_focus);
        } else {
            guard.focus_keys = None;
            if bp.focus.current.is_none() && !bp.chat_follow && !bp.chat_keys && has_history {
                bp.preferred = Some(super::chat_history_id());
            }
        }
    };
    let minimum = if steam_skin { 114.0 * s } else { 180.0 * s };
    if !allowed || f.app.demo || f.app.exiting || !uncovered || area.height() < minimum {
        hide(bp, &mut guard);
        let feedback = if online {
            guard.local_feedback(tail_id, std::time::Instant::now())
        } else { None };
        let reason = relationship_denial.filter(|_| source_allowed && !f.app.prefs.hide_chat_previews).map(|reason|
            t!("Invitation unavailable: {reason}", reason = reason.label()));
        if uncovered && !f.app.exiting && !f.app.demo && area.height() >= 80.0 * s
            && let Some(text) = feedback.map(|(text, _)| text.to_owned()).or(reason)
        {
            // No click target is registered for reasons or local acknowledgement.
            let feedback_col = if super::chat_history::is_steam_skin(ui.ctx()) {
                SpPalette::GREYNEUTRAL_12
            } else {
                f.t.text_dim
            };
            let at = pos2(area.left(), area.bottom() - 16.0 * s);
            super::paint::line(ui.painter(), at, egui::Align2::LEFT_CENTER, &text,
                super::w::font_medium(17.0 * s), feedback_col, area.width());
            area.max.y = (area.bottom() - 32.0 * s).max(area.top());
            if let Some((_, remaining)) = feedback {
                ui.ctx().request_repaint_after(remaining);
            }
        }
        ui.ctx().data_mut(|d| d.insert_temp(guard_key(bp.in_game()), guard));
        return false;
    }
    let Some(card) = card else {
        hide(bp, &mut guard);
        ui.ctx().data_mut(|d| d.insert_temp(guard_key(bp.in_game()), guard));
        return false;
    };
    let Some(id) = tail_id else {
        hide(bp, &mut guard);
        ui.ctx().data_mut(|d| d.insert_temp(guard_key(bp.in_game()), guard));
        return false;
    };
    if let Some(delay) = invite_expiry_delay(card.time, now) {
        ui.ctx().request_repaint_after(delay);
    }
    let decision = guard.decision(id);
    let readback = game_access_readback(state, &f.app.local, card.app, f.app.local_rev);
    if let Some(delay) = readback.refresh_after {
        ui.ctx().request_repaint_after(delay);
    }
    let status = invite_status(&card, readback.access);
    let source = readback.proof.as_ref().map(|proof| proof.source);
    guard.bind_access(readback.access, readback.proof);
    let row_rect = Rect::from_min_size(area.left_bottom() - vec2(0.0, 62.0 * s), vec2(area.width(), 62.0 * s));
    let visit = bp.page_focus_epoch;
    let key = Id::unique(("bp-invite", scope, visit, card, status as u8, decision as u8, source));
    let secondary_key = Id::unique(("bp-invite-dismiss", scope, visit, card, status as u8, decision as u8, source));
    if guard.owns_focus(bp.focus.current) && guard.focus_keys != Some((key, secondary_key)) {
        restore_focus_after_invite(bp, has_history, guard.history_focus);
    }
    guard.focus_keys = Some((key, secondary_key));

    // Both skins draw the same preview string. The open transcript remains readable.
    let preview = raw_tail(state, target).map(|(_, _, _, invite)|
        redacted_preview(state, "", Some(invite), f.app.prefs.hide_chat_previews)).unwrap_or_default();
    let action = primary_action_label(status, decision);
    let secondary_label = secondary_action_label(status, decision);
    let measured = if steam_skin {
        let Some(layout) = steam_invite_layout(ui.painter(), *area, s, &preview, action, secondary_label) else {
            hide(bp, &mut guard);
            ui.ctx().data_mut(|d| d.insert_temp(guard_key(bp.in_game()), guard));
            return false;
        };
        Some(layout)
    } else { None };
    let (main_rect, secondary_rect) = if let Some(layout) = &measured {
        (layout.primary, layout.secondary)
    } else {
        let preferred_w = super::paint::text_width(ui.painter(), secondary_label,
            super::w::font_semibold(21.0 * s)) + 72.0 * s;
        invite_buttons(row_rect, s, preferred_w)
    };
    let clip = ui.clip_rect().intersect(f.view).intersect(*area);
    if !super::chat_emoticons::popup_fully_visible(main_rect, clip)
        || !super::chat_emoticons::popup_fully_visible(secondary_rect, clip)
    {
        hide(bp, &mut guard);
        ui.ctx().data_mut(|d| d.insert_temp(guard_key(bp.in_game()), guard));
        return false;
    }
    area.max.y = (main_rect.top() - 12.0 * s).max(area.top());
    let (hit, secondary_hit) = if let Some(layout) = &measured {
        let accent = match status {
            InviteStatus::Joinable => super::chat_history::STEAM_FRIEND_IN_GAME,
            InviteStatus::NonGameStore => super::chat_history::STEAM_FRIEND_ONLINE,
            InviteStatus::NeedsInstall | InviteStatus::Unknown | InviteStatus::FamilyBlocked | InviteStatus::ViewGame =>
                super::chat_history::STEAM_ACCENT_BLUE,
        };
        let paint_steam_row = |bp: &mut BigPicture,
                               id: Id,
                               rect: Rect,
                               icon: &str,
                               text: &InviteRowText,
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
            p.text(pos2(rect.left() + text.icon_x, rect.center().y), egui::Align2::CENTER_CENTER,
                icon, super::w::font(22.0 * s), icon_col);
            text.paint(p, rect, text_col, val_col);
            hit
        };
        let main_hit = paint_steam_row(bp, key, main_rect, icons::CONTROLLER, &layout.main_text, Some(accent));
        let sec_hit = paint_steam_row(bp, secondary_key, secondary_rect, icons::X, &layout.secondary_text, None);
        (main_hit, sec_hit)
    } else {
        let main_hit = compact_row(bp, ui, f, key, main_rect, icons::CONTROLLER, &preview, action);
        let sec_hit = compact_row(bp, ui, f, secondary_key, secondary_rect, icons::X, secondary_label, "");
        (main_hit, sec_hit)
    };

    if !bp.chat_follow && bp.focus.current.is_none() && area.height() >= 40.0 * s {
        bp.preferred = Some(super::chat_history_id());
    }
    let first_pass = ui.ctx().current_pass_index() == 0 && !ui.ctx().will_discard();
    let can_act = first_pass && !bp.focus.moved && !bp.osk.composing()
        && !bp.drafts.reader_edge_retired();
    let held = ui.ctx().input(|i| i.pointer.any_down()
        || i.key_down(egui::Key::Enter) || i.key_down(egui::Key::Space));
    let neutral = can_act && !held && !hit.activated && !secondary_hit.activated;
    if first_pass && !can_act {
        guard.reset_input();
    }
    let stable = can_act && guard.presented_with_neutral(
        invite_action_layout(key, main_rect, secondary_rect), ui.ctx().cumulative_frame_nr(), neutral);
    let released = if can_act && stable {
        guard.tap.release(ui, &[(key, main_rect), (secondary_key, secondary_rect)])
    } else {
        if first_pass { guard.tap = super::chat_emoticons::VisibleTap::default(); }
        None
    };
    if can_act && stable && super::chat_emoticons::current_popup_activation(&secondary_hit, secondary_key, released) {
        let next_decision = if status == InviteStatus::Joinable && decision == InviteDecision::Pending {
            InviteDecision::Declined
        } else {
            InviteDecision::Dismissed
        };
        guard.record(id, next_decision);
        if let Some(login) = group_login {
            with_group_game_invites(ui.ctx(), |availability| availability.respond(login, target, id));
        }
        guard.focus_keys = None;
        guard.reset_input();
        restore_focus_after_invite(bp, area.height() >= 40.0 * s, guard.history_focus);
        ui.ctx().data_mut(|d| d.insert_temp(guard_key(bp.in_game()), guard));
        ui.ctx().request_repaint();
        return false;
    }
    if can_act && stable && super::chat_emoticons::current_popup_activation(&hit, key, released) {
        bp.drafts.retire_chat_handoff();
        guard.reset_input();
        anchor_invite(bp, key);
        let follow = bp.chat_follow;
        let focus = guard.history_focus.unwrap_or(if follow { super::chat_input_id() } else { super::chat_history_id() });
        let sc = bp.scroller(&format!("chat-{target:?}"));
        let reader = ReaderReturn { scope, through: None, via: key, focus, group_ticket: None, follow, position: sc.pos, target_position: sc.target };
        let destination = match invite_destination(&card, status) {
            InviteTarget::Friend(from) => Page::Friend(from),
            InviteTarget::Game(app) => Page::Game(app),
            InviteTarget::Store(app) => Page::StoreApp(app),
        };
        if let Page::Friend(from) = &destination {
            // The friend round trip changes stack depth, so keep the original
            // order (fold before open/remember/arrive), but only after the
            // real draft-parking gate permits leaving the current chat.
            if !bp.try_chat_navigation(None) {
                ui.ctx().data_mut(|d| d.insert_temp(guard_key(bp.in_game()), guard));
                return false;
            }
            fold_invite_loop(&mut bp.stack, *from);
        }
        bp.open(destination.clone(), f.now);
        let navigated = bp.page() == destination;
        if navigated {
            // Do not publish a false accepted decision or stale return
            // bookmark if PIN/navigation/draft parking denied the route.
            guard.record_navigation(id, status);
            if status == InviteStatus::Joinable && let Some(login) = group_login {
                with_group_game_invites(ui.ctx(), |availability| availability.respond(login, target, id));
            }
            ui.ctx().data_mut(|d| d.insert_temp(return_key(bp.in_game()), reader));
        }
        ui.ctx().data_mut(|d| d.insert_temp(guard_key(bp.in_game()), guard));
        return navigated;
    }
    ui.ctx().data_mut(|d| d.insert_temp(guard_key(bp.in_game()), guard));
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_textures::FrameTextures;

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
    fn w52_qam_invite_notice_requires_typed_unique_current_chat_and_hides_preview() {
        let (mut state, login, _) = group_ticket_fixture();
        let target = ChatTarget::Group(3, 4);
        let history = state.group_messages.get_or_default((3, 4));
        history.truncate(1);
        let invite = GameInvite { app_id: 42, connect: "+connect_lobby 5".into() };
        history[0].group_invite = None;
        history[0].invite = Some(invite.clone());
        let guard = InviteGuard::default();
        let card = qam_invite_at(&state, login, target, 9, &guard).expect("empty typed group invitation");
        assert_eq!(card.label(&state, true), t!("New chat messages"));
        assert!(!card.label(&state, false).contains("+connect_lobby"));
        let n = model::Notification { id: 7, kind: 13, time: 9, from: Some(2), ..Default::default() };
        assert_eq!(qam_invite_notice(&state, &n, &[card]), QamInviteNotice::Card(card));
        assert!(qam_invite_at(&state, login, target, 9 + INVITE_MAX_AGE_SECS + 1, &guard).is_none());
        assert_eq!(qam_invite_notice(&state, &n, &[]), QamInviteNotice::Uncertain);
        state.chats.get_or_default(2).push(model::ChatMessage {
            friend: 2, from: 2, time: 9, text: String::new(), invite: Some(invite.clone()),
            group_invite: None, media: vec![],
        });
        let direct = qam_invite_at(&state, login, ChatTarget::Friend(2), 9, &guard).unwrap();
        assert_ne!(card.identity, direct.identity);
        assert_eq!(qam_invite_notice(&state, &n, &[card, direct]), QamInviteNotice::Uncertain);
        state.group_messages.get_or_default((3,4))[0].deleted = true;
        assert!(qam_invite_at(&state, login, target, 9, &guard).is_none());
        assert_eq!(qam_invite_notice(&state, &n, &[direct]), QamInviteNotice::Uncertain);
        state.chats.get_or_default(2)[0].invite = None;
        state.chats.get_or_default(2)[0].text = "steam://run/42//fake".into();
        assert!(qam_invite_at(&state, login, ChatTarget::Friend(2), 9, &guard).is_none());
        assert_eq!(qam_invite_notice(&state, &n, &[]), QamInviteNotice::Uncertain);
    }

    #[test]
    fn w52_m27f_group_invite_room_continuity_never_replaces_current_relationship() {
        let (mut state, login, _) = group_ticket_fixture();
        let target = ChatTarget::Group(3, 4);
        let room = state.group_messages.get_or_default((3, 4));
        room.truncate(1);
        room[0].group_invite = None;
        room[0].invite = Some(GameInvite { app_id: 42, connect: "+connect_lobby 5".into() });
        let now = room[0].time;
        let id = invite_id(&state, target).unwrap();
        let mut availability = GroupGameInviteAvailability::default();
        let guard = InviteGuard::default();
        assert!(qam_group_invite_at(&state, login, target, now, &guard, &mut availability).is_some());
        assert!(collect_current_qam_invites(&state, login, now, &guard, &mut availability).is_empty(),
            "a valid current room row does not certify the sender relationship");
        state.apply(&client::Event::Friends(vec![(2, Relationship::Friend)]));
        assert!(!state.friend_request_roster_ready(), "raw friend rows are not an actor receipt");
        assert!(collect_current_qam_invites(&state, login, now, &guard, &mut availability).is_empty());
        availability.respond(login, target, id);
        assert!(qam_group_invite_at(&state, login, target, now, &guard, &mut availability).is_none(),
            "relationship gating cannot resurrect a locally retired row");
        assert!(collect_current_qam_invites(&state, login, now, &guard, &mut availability).is_empty());
    }

    #[test]
    fn m26w_group_game_notice_and_chat_share_terminal_invitation_state() {
        let (mut state, login, _) = group_ticket_fixture();
        let target = ChatTarget::Group(3, 4);
        let room = state.group_messages.get_or_default((3, 4));
        room.truncate(1);
        room[0].group_invite = None;
        room[0].invite = Some(GameInvite { app_id: 42, connect: "+connect_lobby 5".into() });
        let first = room[0].clone();
        let now = first.time;
        let fixture = model::Notification { id: 7, kind: 13, time: now, from: Some(2), ..Default::default() };
        let ctx = egui::Context::default();
        let guard = InviteGuard::default();
        let project = |state: &client::State, login, now| {
            with_group_game_invites(&ctx, |available|
                qam_group_invite_at(state, login, target, now, &guard, available))
        };
        let card = project(&state, login, now).expect("first exact invitation");
        let id = invite_id(&state, target).unwrap();
        assert_eq!(qam_invite_notice(&state, &fixture, &[card]), QamInviteNotice::Card(card));
        // Different local surface input guards still consume the same room row.
        with_group_game_invites(&ctx, |available| available.respond(login, target, id));
        assert!(project(&state, login, now).is_none());
        assert_eq!(qam_invite_notice(&state, &fixture, &[]), QamInviteNotice::Uncertain);

        let mut later = first.clone();
        later.ordinal += 1; // an actually distinct invitation in the same second
        state.group_messages.get_or_default((3, 4))[0] = later.clone();
        assert!(project(&state, login, now).is_some());
        state.apply(&client::Event::GroupMessageDeleted {
            group_id: 3, chat_id: 4, messages: vec![(u32::try_from(now).unwrap(), later.ordinal)],
        });
        assert!(state.group_messages.get(&(3, 4)).unwrap()[0].deleted);
        assert!(project(&state, login, now).is_none());
        state.group_messages.get_or_default((3, 4))[0] = later.clone();
        assert!(project(&state, login, now).is_none(), "cached row cannot undo a known tombstone");

        later.ordinal += 1;
        state.group_messages.get_or_default((3, 4))[0] = later.clone();
        assert!(project(&state, login, 0).is_none(), "unknown clock does not grant availability");
        assert!(project(&state, login, now + INVITE_MAX_AGE_SECS).is_some());
        assert!(project(&state, login, now + INVITE_MAX_AGE_SECS + 1).is_none());
        assert!(project(&state, login, now).is_none(), "clock rollback cannot undo confirmed expiry");
        state.group_messages.get_or_default((3, 4))[0] = first;
        assert!(project(&state, login, now).is_none(), "history reorder cannot rewind the room head");
    }

    #[test]
    fn m26w_group_game_invite_requires_current_owner_and_unique_room_row() {
        let (mut state, login, _) = group_ticket_fixture();
        let target = ChatTarget::Group(3, 4);
        let room = state.group_messages.get_or_default((3, 4));
        room.truncate(1);
        room[0].invite = Some(GameInvite { app_id: 42, connect: "+connect_lobby 5".into() });
        let first = room[0].clone();
        let now = first.time;
        room.push(first.clone());
        let mut available = GroupGameInviteAvailability::default();
        assert!(!available.allows(&state, login, target, now));
        let _ = state.group_messages.get_or_default((3, 4)).pop();
        assert!(available.allows(&state, login, target, now));

        state.steam_id = 99;
        assert!(!available.allows(&state, login, target, now), "old owner cannot act");
        state.steam_id = login.owner;
        state.launch_epoch += 1;
        let reconnect = GroupInviteLogin { login: login.login + 1, epoch: state.launch_epoch, ..login };
        assert!(!available.allows(&state, reconnect, target, now), "cached row cannot move to a new login");
        let mut later = first;
        later.ordinal += 1;
        state.group_messages.get_or_default((3, 4))[0] = later;
        assert!(available.allows(&state, reconnect, target, now), "new server row has its own identity");
    }


    #[test]
    fn m52d_cross_surface_old_response_cannot_retire_same_group_new_inviter() {
        let (mut state, login, _) = group_ticket_fixture();
        let target = ChatTarget::Group(3, 4);
        let room = state.group_messages.get_or_default((3, 4));
        room.truncate(1);
        room[0].group_invite = None;
        room[0].invite = Some(GameInvite { app_id: 42, connect: "+connect_lobby 5".into() });
        let first = room[0].clone();
        let mut next = first.clone();
        next.from = 8;
        next.ordinal += 1;
        for sender in [2, 8] {
            state.personas.insert(sender, model::Persona {
                steam_id: sender, name: "Same display name".into(),
                state: PersonaState::Online, game_app_id: Some(42),
                lobby: Some(5), ..Default::default()
            });
        }
        let ctx = egui::Context::default();
        let mut guard = InviteGuard::default();
        let account = Id::unique(("bp-chat-invite-owner", login.owner));
        let scope = Id::unique((login.owner, target));
        guard.bind_session(account, scope, invite_login_scope(login.owner, login.login, login.epoch));
        let project = |state: &client::State, login, guard: &InviteGuard| {
            with_group_game_invites(&ctx, |availability|
                qam_group_invite_at(state, login, target, first.time, guard, availability))
        };
        let original = project(&state, login, &guard).unwrap();
        let old = invite_id(&state, target).unwrap();
        assert!(guard.allow(true, Some(old)));
        let bounds = Rect::from_min_size(pos2(20.0, 20.0), vec2(150.0, 80.0));
        let new_login = GroupInviteLogin { login: login.login + 1, epoch: login.epoch + 1, ..login };
        let mut textures = FrameTextures::default();
        let mut commits = 0;
        for step in 0..6 {
            if step == 2 {
                // Withdraw the first invite and observe its tombstone on the other surface.
                state.apply(&client::Event::GroupMessageDeleted {
                    group_id: 3, chat_id: 4,
                    messages: vec![(first.time as u32, first.ordinal)],
                });
                assert!(project(&state, login, &guard).is_none());
                state.link = client::Link::Offline;
                assert!(project(&state, login, &guard).is_none());
                assert!(!guard.allow(false, None));
                state.link = client::Link::Online;
                state.launch_epoch = new_login.epoch;
                guard.bind_session(account, scope,
                    invite_login_scope(new_login.owner, new_login.login, new_login.epoch));
                state.group_messages.get_or_default((3, 4)).push(next.clone());
                let replacement = project(&state, new_login, &guard).unwrap();
                assert_ne!(replacement.identity, original.identity);
                let fresh = invite_id(&state, target).unwrap();
                assert_ne!(old, fresh);
                // Two stale responses: previous login and previous event in the current login.
                // Neither may retire the room's new invitation.
                with_group_game_invites(&ctx, |availability| {
                    availability.respond(login, target, old);
                    availability.respond(new_login, target, old);
                });
                assert_eq!(project(&state, new_login, &guard), Some(replacement));
                assert!(guard.allow(true, Some(fresh)));
            }
            let active = if step < 2 { login } else { new_login };
            let id = invite_id(&state, target).unwrap();
            let phase = match step { 1 | 4 => Some(egui::TouchPhase::Start),
                2 | 5 => Some(egui::TouchPhase::End), _ => None };
            let events = phase.into_iter().map(|phase| egui::Event::Touch {
                device_id: egui::TouchDeviceId(7), id: egui::TouchId(11),
                phase, pos: bounds.center(), force: None,
            }).collect();
            let mut out = ctx.run_ui(egui::RawInput { events, ..Default::default() }, |ui| {
                let stable = guard.presented_with_neutral(id, ui.ctx().cumulative_frame_nr(), phase.is_none());
                let released = if stable { guard.tap.release(ui, &[(id, bounds)]) } else { None };
                if released == Some(id) {
                    commits += 1;
                    guard.record(id, InviteDecision::Declined);
                }
            });
            textures.finish(&mut out);
            assert_eq!(commits, if step == 5 { 1 } else { 0 });
            if step == 5 {
                with_group_game_invites(&ctx, |a| a.respond(active, target, id));
                assert!(project(&state, active, &guard).is_none());
                assert!(!guard.allow(true, Some(id)));
            } else {
                assert!(project(&state, active, &guard).is_some());
            }
        }
    }

    #[test]
    fn m52d_old_return_bookmark_cannot_close_replacement_same_group_review() {
        let (mut state, login, _) = group_ticket_fixture();
        let target = ChatTarget::Group(3, 4);
        let reference = model::GroupInviteRef::Direct { group_id: 5, chat_id: 6 };
        let rows = state.group_messages.get_or_default((3, 4));
        rows[0].group_invite = Some(reference.clone());
        rows[1].group_invite = Some(reference.clone());
        rows[1].from = 8;
        let a = GroupInviteTicket::new(Some(login), target, 2, 9, 1, 0, "", Some(&reference)).unwrap();
        let b = GroupInviteTicket::new(Some(login), target, 8, 9, 2, 1, "", Some(&reference)).unwrap();
        let scope = Id::unique(("fixture-reader", target));
        let through = Id::unique("fixture-reviewed-group");
        let ctx = egui::Context::default();
        let bookmark = |t: &GroupInviteTicket| ReaderReturn {
            scope, through: Some(through), via: t.widget_id(4), focus: t.widget_id(1),
            group_ticket: Some(t.clone()), follow: false, position: 41.25, target_position: 43.5,
        };
        assert!(a.live(&state, Some(login)) && b.live(&state, Some(login)));
        state.group_messages.get_or_default((3,4))[0].deleted = true;
        assert!(!a.live(&state, Some(login)) && b.live(&state, Some(login)));
        ctx.data_mut(|d| d.insert_temp(return_key(false), bookmark(&a)));
        assert!(take_reader(&ctx, false, through, None).is_none());
        // B from the replacement's focused action must not apply A's saved return.
        assert!(take_reader(&ctx, false, scope, Some(b.widget_id(4))).is_none());
        assert!(take_reader(&ctx, false, scope, Some(a.widget_id(4))).is_none());
        // The genuinely new review's own return applies exactly once.
        ctx.data_mut(|d| d.insert_temp(return_key(false), bookmark(&b)));
        let returned = take_reader(&ctx, false, scope, Some(b.widget_id(4))).unwrap();
        assert_eq!(returned.group_ticket.as_ref(), Some(&b));
        assert_eq!((returned.position, returned.target_position), (41.25, 43.5));
        assert!(take_reader(&ctx, false, scope, Some(b.widget_id(4))).is_none());
    }

    #[test]
    fn m25l_qam_invite_identity_follows_the_received_event_not_friend_presence() {
        let (mut state, login, _) = group_ticket_fixture();
        let target = ChatTarget::Friend(2);
        state.friends.insert(2, Relationship::Friend);
        state.personas.insert(2, model::Persona {
            steam_id: 2, game_app_id: Some(42), lobby: Some(5),
            state: PersonaState::Online, ..Default::default()
        });
        let invite = |time, lobby| model::ChatMessage {
            friend: 2, from: 2, time, text: String::new(),
            invite: Some(GameInvite { app_id: 42, connect: format!("+connect_lobby {lobby}") }),
            group_invite: None, media: vec![],
        };
        let notice = |id, time, read| model::Notification {
            id, time, read, kind: 13, from: Some(2), ..Default::default()
        };
        let first_notice = notice(11, 100, false);
        state.chats.get_or_default(2).push(invite(100, 5));
        let guard = InviteGuard::default();
        let first = qam_invite_at(&state, login, target, 100, &guard).unwrap();
        assert!(latest_at(&state, target, Some(100)).unwrap().friend);

        state.personas.get_mut(&2).unwrap().lobby = Some(6);
        assert!(!latest_at(&state, target, Some(100)).unwrap().friend);
        assert_eq!(qam_invite_at(&state, login, target, 100, &guard), Some(first));
        let mut readback = first_notice.clone();
        readback.read = true;
        assert_eq!(qam_invite_notice(&state, &readback, &[first]), QamInviteNotice::Card(first));

        state.chats.get_or_default(2).push(invite(100, 6));
        let same_second = qam_invite_at(&state, login, target, 100, &guard).unwrap();
        assert_ne!(same_second.identity, first.identity);
        assert_eq!(qam_invite_notice(&state, &readback, &[same_second]), QamInviteNotice::Uncertain);

        state.chats.get_or_default(2).push(invite(101, 6));
        let newer = qam_invite_at(&state, login, target, 101, &guard).unwrap();
        let newer_notice = notice(12, 101, false);
        assert_ne!(newer.identity, same_second.identity);
        assert_eq!(qam_invite_notice(&state, &readback, &[newer]), QamInviteNotice::Uncertain);
        assert_eq!(qam_invite_notice(&state, &newer_notice, &[newer]), QamInviteNotice::Card(newer));
        assert!(qam_invite_at(&state, login, target, 102 + INVITE_MAX_AGE_SECS, &guard).is_none());
        assert_eq!(qam_invite_notice(&state, &newer_notice, &[]), QamInviteNotice::Uncertain);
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
    fn w36_group_ticket_survives_older_page_but_rejects_ambiguous_server_key() {
        let (mut state, login, tickets) = group_ticket_fixture();
        let ticket = &tickets[1];
        let list = state.group_messages.get_mut(&(3, 4)).unwrap();
        let older = model::GroupMessage {
            group_id: 3, chat_id: 4, from: 2, text: String::new(), time: 8, ordinal: 1,
            invite: None, group_invite: None, deleted: false, server_msg: None,
            reactions: vec![], mentioned_me: false, media: vec![],
        };
        list.insert(0, older);
        let message = &list[2];
        let moved = GroupInviteTicket::new(Some(login), ticket.target, message.from,
            message.time, message.ordinal, 2, &message.text, message.group_invite.as_ref()).unwrap();
        assert!(moved == *ticket);
        assert_eq!(moved.widget_id(1), ticket.widget_id(1));
        assert!(ticket.live(&state, Some(login)));
        let list = state.group_messages.get_mut(&(3, 4)).unwrap();
        let duplicate = list[2].clone();
        list.push(duplicate);
        assert!(!ticket.live(&state, Some(login)));
    }

    #[test]
    fn w36_group_reader_return_and_session_revoke_are_exact() {
        let ctx = egui::Context::default();
        let origin = ChatTarget::Friend(7);
        let destination = ChatTarget::Group(3, 4);
        let scope = super::super::chat_history::reader_scope(1, 2, 3, origin);
        let through = super::super::chat_history::reader_scope(1, 2, 3, destination);
        let next_login = super::super::chat_history::reader_scope(1, 4, 3, origin);
        let via = Id::unique("fixture-group-open");
        let row = Id::unique("fixture-group-preview");
        let saved = ReaderReturn { scope, through: Some(through), via, focus: row,
            group_ticket: None, follow: false, position: 93.25, target_position: 100.0 };
        ctx.data_mut(|d| d.insert_temp(return_key(false), saved.clone()));
        assert!(take_reader(&ctx, false, through, None).is_none());
        let mut bp = BigPicture::default();
        restore_reader_state(&mut bp, origin, take_reader(&ctx, false, scope, Some(via)).unwrap());
        assert_eq!(bp.focus.current, Some(row));
        assert!(!bp.chat_follow);
        assert_eq!(bp.scroller(&format!("chat-{origin:?}")).pos, 93.25);
        assert!(take_reader(&ctx, false, scope, Some(via)).is_none());
        ctx.data_mut(|d| d.insert_temp(return_key(false), saved.clone()));
        assert!(take_reader(&ctx, false, next_login, Some(via)).is_none());
        assert!(take_reader(&ctx, false, scope, Some(via)).is_none());

        let mut guard = InviteGuard::default();
        let logical = Id::unique((1_u64, origin));
        guard.bind_session(Id::unique(1_u64), logical, scope);
        assert!(guard.allow(true, Some(via)));
        assert!(!guard.already_presented(via, 1));
        assert!(guard.already_presented(via, 2));
        guard.bind_session(Id::unique(1_u64), logical, next_login);
        assert!(!guard.allow(true, Some(via)));
        assert!(!guard.already_presented(via, 3));

        let mut group_ui = GroupInviteUi::default();
        group_ui.bind_view((origin, false, 4));
        group_ui.presented = Some(GroupPresentation { id: via, rect: Rect::from_min_size(pos2(0.0, 0.0), vec2(10.0, 10.0)), first: 1, last: 1 });
        group_ui.frame = Some(2);
        group_ui.bind_view((origin, false, 4));
        assert_eq!(group_ui.presented.map(|p| (p.id, p.first, p.last)), Some((via, 1, 1)));
        group_ui.bind_view((origin, false, 5));
        assert!(group_ui.presented.is_none() && group_ui.frame.is_none());
    }

    #[test]
    fn w43_group_invite_requires_unique_text_room_and_repaints_at_expiry() {
        let (mut state, login, tickets) = group_ticket_fixture();
        let ticket = &tickets[0];
        let info = model::GroupInviteInfo {
            key: ticket.reference.key(), group_id: 5, chat_id: 6, name: "same name".into(),
            avatar_url: None, member_count: 1, banned: false, kick_expires: 0,
            expires: 20, already_member: true,
        };
        state.chat_groups.insert(5, model::ChatGroup {
            id: 5, my_rank: 50, rooms: vec![model::ChatRoomChannel {
                id: 6, name: "same name".into(), ..Default::default()
            }], ..Default::default()
        });
        assert!(ticket.live(&state, Some(login)));
        assert!(GroupInviteUi::info_is_current(&state, ticket, &info, 19));
        assert!(GroupInviteUi::open_member(&state, &info));
        assert_eq!(group_preview_expiry_delay(20, 19), Some(std::time::Duration::from_secs(1)));
        assert_eq!(group_preview_expiry_delay(20, 20), None);
        assert_eq!(group_preview_expiry_delay(0, 19), None);
        assert_eq!(group_preview_expiry_delay(20, 0), None);
        assert!(!GroupInviteUi::info_is_current(&state, ticket, &info, 20));

        state.chat_groups.get_mut(&5).unwrap().rooms.push(model::ChatRoomChannel {
            id: 6, voice_allowed: true, name: "same name".into(), ..Default::default()
        });
        assert!(!GroupInviteUi::info_is_current(&state, ticket, &info, 19));
        assert!(!GroupInviteUi::open_member(&state, &info));
        state.chat_groups.get_mut(&3).unwrap().rooms.push(model::ChatRoomChannel {
            id: 4, ..Default::default()
        });
        assert!(!ticket.live(&state, Some(login)));
    }

    #[test]
    fn w43_group_management_requires_visible_focus_again_after_clipping() {
        let (_, login, _) = group_ticket_fixture();
        let mut form = ManageForm {
            kind: ManageKind::Voice(3), login, place: GroupManagePlace::Voice(3), visit: 5,
            name: "fixture".into(), selected: vec![], picker: Default::default(), keyboard: None, phase: ManagePhase::Edit,
            first: 1, armed: None, armed_rect: None, tap: Default::default(), voice_layout: None,
            return_focus: Id::unique("fixture-entry"), status: None,
            refreshed_unknown: false,
        };
        let key = form.key("confirm", 42);
        let other = form.key("edit", 0);
        assert!(!form.stable(key, 2, true, false));
        assert!(!form.stable(other, 2, false, false));
        assert_eq!(form.armed, Some((key, 2)));
        assert!(!form.stable(key, 3, false, false));
        assert!(!form.stable(key, 4, true, true));
        assert!(!form.stable(key, 5, true, false));
        assert!(form.stable(key, 6, true, true));
        assert!(!form.stable(key, 6, true, true));
        assert!(!form.stable(key, 7, true, false));
        assert!(!form.stable(key, 9, true, true));

        let layout = VoiceManageLayout { clip: Rect::from_min_size(pos2(0.0, 0.0), vec2(320.0, 240.0)),
            origin: pos2(0.0, 12.0), width: 320.0, scale: 1.0 };
        form.sync_voice_layout(10, layout);
        assert!(!form.stable(key, 10, true, false));
        form.sync_voice_layout(11, VoiceManageLayout { scale: 1.5, ..layout });
        assert_eq!(key, form.key("confirm", 42), "reflow retains logical focus ID");
        assert!(!form.stable(key, 11, true, true), "old geometry cannot arm the resized row");
        assert!(!form.stable(key, 12, true, false));
        assert!(form.stable(key, 13, true, true));
    }

    #[test]
    fn w44_voice_manager_wraps_the_full_unbroken_name_in_scroll_content() {
        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        // Use egui's embedded synthetic font fixture for the production
        // family so this test never discovers system fonts or uses assets.
        let mut fonts = egui::FontDefinitions::default();
        let fallback = fonts.families[&egui::FontFamily::Proportional].clone();
        fonts.families.insert(super::super::w::font_medium(17.0).family, fallback);
        ctx.set_fonts(fonts);
        let name = "WideChannel".repeat(9);
        let label = voice_draft_label(&name);
        let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
            for scale in [1.0, 1.25, 1.5] {
                for width in [240.0, 320.0, 480.0] {
                    let galley = voice_manage_galley(ui, width, scale, &label, egui::Color32::WHITE);
                    assert!(galley.rows.len() > 1);
                    assert!(!galley.elided);
                    assert!(galley.size().x <= width);
                }
            }
        });
        textures.finish(&mut out);
    }

    #[test]
    fn w52_invite_revoke_history_permission_and_destination_reappearance_require_fresh_preview() {
        let (mut state, login, tickets) = group_ticket_fixture();
        let ticket = &tickets[0];
        assert!(ticket.live(&state, Some(login)));
        let group = state.chat_groups.get_mut(&3).unwrap();
        group.role_actions = vec![model::ChatRoleActions { role_id: 1, can_chat: true, ..Default::default() }];
        group.default_role_id = 1;
        assert!(!ticket.live(&state, Some(login)), "chat alone does not authorize the old history row");
        state.chat_groups.get_mut(&3).unwrap().role_actions[0].can_view_history = true;
        assert!(ticket.live(&state, Some(login)));
        let info = model::GroupInviteInfo { key: ticket.reference.key(), group_id: 5, chat_id: 6,
            name: "fixture".into(), avatar_url: None, member_count: 1, banned: false,
            kick_expires: 0, expires: 20, already_member: true };
        let destination = model::ChatGroup { id: 5, my_rank: 50,
            rooms: vec![model::ChatRoomChannel { id: 6, ..Default::default() }], ..Default::default() };
        state.chat_groups.insert(5, destination.clone());
        let mut preview = GroupReview { ticket: ticket.clone(), at: std::time::Instant::now(),
            phase: GroupReviewPhase::Preview(info.clone(), 99), destination_observed: false };
        assert!(!preview.revalidate_destination(&state, 19) && preview.destination_observed);
        state.chat_groups.remove(&5);
        assert!(preview.revalidate_destination(&state, 19));
        state.chat_groups.insert(5, destination.clone());
        assert!(!preview.revalidate_destination(&state, 19));
        assert!(matches!(preview.phase, GroupReviewPhase::Denied));
        let mut confirmed = GroupReview { ticket: ticket.clone(), at: std::time::Instant::now(),
            phase: GroupReviewPhase::Confirmed(info), destination_observed: false };
        assert!(!confirmed.revalidate_destination(&state, 19) && confirmed.destination_observed);
        state.chat_groups.remove(&5);
        assert!(confirmed.revalidate_destination(&state, 19));
        state.chat_groups.insert(5, destination);
        assert!(!confirmed.revalidate_destination(&state, 19));
        assert!(matches!(confirmed.phase, GroupReviewPhase::ConfirmedRevoked));
    }

    #[test]
    fn m46j_join_receipt_cannot_reopen_a_destination_withdrawn_while_waiting() {
        let (mut state, login, tickets) = group_ticket_fixture();
        let [ticket, second] = tickets.as_slice() else { panic!("two live invites"); };
        let info = model::GroupInviteInfo {
            key: ticket.reference.key(), group_id: 5, chat_id: 6, name: "fixture".into(),
            avatar_url: None, member_count: 1, banned: false, kick_expires: 0, expires: 20,
            already_member: false,
        };
        let destination = model::ChatGroup { id: 5, my_rank: 50,
            rooms: vec![model::ChatRoomChannel { id: 6, ..Default::default() }], ..Default::default() };
        let observe_member = |current: &client::State| GroupInviteUi::open_member(current, &info);
        let mut pending = GroupJoinDestination::Unobserved;
        pending.observe(observe_member(&state)); // Ordinary absent-before-first-readback.
        assert!(matches!(pending.confirmed(&info, false), GroupReviewPhase::Confirmed(_)));
        assert!(ticket.live(&state, Some(login)) && second.live(&state, Some(login)));
        state.chat_groups.insert(5, destination.clone());
        pending.observe(observe_member(&state));
        assert!(matches!(pending.confirmed(&info, true), GroupReviewPhase::Confirmed(_)));
        assert!(matches!(pending.confirmed(&info, false), GroupReviewPhase::ConfirmedRevoked),
            "the withdrawal and receipt may reach the UI on the same frame");

        state.chat_groups.remove(&5);
        pending.observe(observe_member(&state));
        state.chat_groups.insert(5, destination);
        pending.observe(observe_member(&state));
        let mut invites = GroupInviteUi { login: Some(login), ..Default::default() };
        invites.review = Some(GroupReview { ticket: ticket.clone(), at: std::time::Instant::now(),
            phase: pending.confirmed(&info, observe_member(&state)), destination_observed: false });
        assert!(matches!(invites.review.as_ref().unwrap().phase, GroupReviewPhase::ConfirmedRevoked));
        assert_eq!(invites.review_presentation(&state, ticket).0, 1, "fresh readback only");
        assert_eq!(invites.review_presentation(&state, second).0, 1, "peer has no old write result");
        assert_ne!(ticket.widget_id(1), second.widget_id(1));
        assert!(matches!(GroupJoinDestination::Unobserved.confirmed(&info, observe_member(&state)),
            GroupReviewPhase::Confirmed(_)), "a new separately confirmed attempt remains usable");
    }

    #[test]
    fn w52_invite_revoke_manage_row_requires_current_geometry_and_physical_tap() {
        let (_, login, _) = group_ticket_fixture();
        let mut form = ManageForm { kind: ManageKind::Invite(3), login, place: GroupManagePlace::Group(3),
            visit: 5, name: String::new(), selected: vec![2], picker: Default::default(), keyboard: None,
            phase: ManagePhase::Edit, first: 0, armed: None, armed_rect: None,
            tap: Default::default(), voice_layout: None, return_focus: Id::new("fixture-entry"),
            status: None, refreshed_unknown: false };
        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        let key = form.key("review", 0);
        let rect = Rect::from_min_size(pos2(10.0, 10.0), vec2(160.0, 40.0));
        let shifted = rect.translate(vec2(0.0, 60.0));
        let mouse = |pressed| egui::Event::PointerButton {
            pos: shifted.center(), button: egui::PointerButton::Primary, pressed,
            modifiers: egui::Modifiers::NONE,
        };
        // Synthetic input passes exercise the same arming code used by real
        // row hit responses; do not execute the dispatch or read any data.
        for (box_, activated, pointer_click, events, expected) in [
            (rect, false, false, vec![], false),
            (shifted, true, false, vec![], false), // old controller edge after reflow
            (shifted, false, false, vec![], false),
            (shifted, true, false, vec![], true), // fresh controller confirm
            (shifted, false, false, vec![], false),
            (shifted, true, true, vec![mouse(false)], false), // stale release only
            (shifted, false, false, vec![mouse(true)], false),
            (shifted, true, true, vec![mouse(false)], true),
        ] {
            let mut first = true;
            let mut out = ctx.run_ui(egui::RawInput { events, ..Default::default() }, |ui| {
                if !std::mem::take(&mut first) { return; }
                let hit = ManageHit { focused: true, activated, pointer_click, rect: box_ };
                assert_eq!(form.stable_hit(key, ui.ctx().cumulative_frame_nr(), hit, ui), expected);
            });
            textures.finish(&mut out);
            assert!(!first);
        }
    }

    #[test]
    fn m21_invite_search_returns_only_original_visible_member_after_reorder() {
        let owner = 76_561_000_000_000_000u64;
        let roster: Vec<_> = (1..=160).map(|n| owner + n).collect();
        let same = "联机邀请邀請".repeat(35) + " ΑΛΦΑ";
        assert!(InvitePicker::matches("αλφα", roster[88], &same));
        assert!(InvitePicker::matches("邀请", roster[0], &same));
        assert!(!InvitePicker::matches("absent", roster[88], &same));
        assert_eq!(roster.iter().filter(|&&id| InvitePicker::matches(&roster[88].to_string(), id, &same)).count(), 1);
        let mut picker = InvitePicker { query: "邀请".into(), page: 11, last_choice: Some(roster[88]), ..Default::default() };
        let target = InviteReveal::Member(picker.last_choice.unwrap());
        assert_eq!(picker.restore(&roster, target), Some(roster[88]));
        assert_eq!(picker.page, 11);
        // A preceding deletion moves the original row to the previous page.
        assert_eq!(picker.restore(&roster[1..], target), Some(roster[88]));
        assert_eq!(picker.page, 10);
        // A replaced/filtered-out contact does not transfer focus by ordinal.
        assert_eq!(picker.restore(&roster[89..], target), None);
        assert_eq!(picker.page, 0);
        assert_eq!(picker.restore(&[], target), None);
        assert_eq!(picker.restore(&roster, InviteReveal::Search), None);
        assert_eq!(picker.query, "邀请");
    }

    #[test]
    fn m21_invite_unique_id_must_fit_at_each_resolved_scale() {
        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        let mut fonts = egui::FontDefinitions::default();
        let fallback = fonts.families[&egui::FontFamily::Proportional].clone();
        fonts.families.insert(super::super::w::font(12.0).family, fallback);
        ctx.set_fonts(fonts);
        let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
            for scale in [1.0, 1.25, 1.42, 1.5] {
                let identity = "#76561198000000001".to_owned();
                let measured = ui.painter().layout_no_wrap(identity,
                    super::super::w::font(super::super::super::steam_skin::SpTypography::FIELD_DESC * scale),
                    egui::Color32::WHITE).size().x;
                let required = 28.0 * scale + measured.ceil();
                assert!(InvitePicker::identity_fits(required + 1.0, scale, measured));
                assert!(!InvitePicker::identity_fits(required - 1.0, scale, measured));
                assert!(!InvitePicker::identity_fits(f32::NAN, scale, measured));
            }
        });
        textures.finish(&mut out);
    }

    #[test]
    fn w52_invite_revoke_selected_friend_does_not_revive_same_number_review() {
        let (mut state, login, _) = group_ticket_fixture();
        state.chat_groups.get_mut(&3).unwrap().my_rank = 50;
        state.friends.insert(2, Relationship::Friend);
        let intent = ManageIntent::Invite { group: 3, friend: 2 };
        assert!(intent.valid(&state, login));
        let mut form = ManageForm { kind: ManageKind::Invite(3), login, place: GroupManagePlace::Group(3),
            visit: 5, name: String::new(), selected: vec![2], picker: Default::default(), keyboard: None,
            phase: ManagePhase::Review(intent), first: 1, armed: None, armed_rect: None,
            tap: Default::default(), voice_layout: None, return_focus: Id::new("fixture-entry"),
            status: None, refreshed_unknown: false };
        let confirm = form.key("confirm", 1);
        assert!(!form.stable(confirm, 2, true, false));
        state.friends.remove(&2);
        assert!(form.revalidate_selection(&state, 3));
        assert!(form.selected.is_empty() && form.armed.is_none() && matches!(form.phase, ManagePhase::Edit));
        state.friends.insert(2, Relationship::Friend);
        assert!(!form.revalidate_selection(&state, 4));
        assert!(form.intent().is_none() && !form.stable(confirm, 4, true, true));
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
    fn w32_group_invite_requires_new_neutral_frame_and_ignores_reference_cache() {
        let (mut state, login, tickets) = group_ticket_fixture();
        let a = &tickets[0];
        let b = &tickets[1];
        let mut ui = GroupInviteUi { login: Some(login), ..Default::default() };
        // Raw/unscoped roster cannot expose even the Preview action.
        assert_eq!(ui.presentation(&state, a, true).0, 0);
        // Exercise the review state machine separately from the peer gate.
        assert_eq!(ui.review_presentation(&state, a).0, 1);
        let pre = a.widget_id(1);
        let join = a.widget_id(3);
        let rect = Rect::from_min_size(pos2(10.0, 20.0), vec2(200.0, 70.0));
        assert!(!ui.new_operation(pre, rect, 1, true, true));
        assert!(!ui.new_operation(pre, rect, 2, true, false));
        assert!(!ui.new_operation(pre, rect, 2, true, true));
        assert!(ui.new_operation(pre, rect, 3, true, true));
        assert!(!ui.new_operation(join, rect, 4, true, true));
        assert!(!ui.new_operation(join, rect, 5, true, false));
        assert!(ui.new_operation(join, rect, 6, true, true));
        ui.uncertain.push(a.ref_id());
        assert_eq!(ui.review_presentation(&state, a).0, 1); // explicit read-only membership recheck, not Join
        assert_eq!(ui.review_presentation(&state, b).0, 1);
        state.group_invite_previews.insert(b.reference.key(), Err("fixture late".into()));
        assert_eq!(ui.review_presentation(&state, b).0, 1); // old cache cannot satisfy or prevent a fresh nonce
    }

    #[test]
    fn w53_m43c_review_focus_waits_for_the_exact_visible_invite() {
        let (state, login, tickets) = group_ticket_fixture();
        let [a, b] = tickets.as_slice() else { panic!("expected two invitations"); };
        let target = a.target;
        let mut bp = BigPicture::default();
        let scroller = format!("chat-{target:?}");
        bp.chat_follow = false;
        bp.scroller(&scroller).pos = 93.25;
        bp.scroller(&scroller).target = 100.0;
        let history = super::super::chat_history_id();
        let old = a.widget_id(3);
        let next = a.widget_id(1);
        let peer = b.widget_id(1);
        assert_ne!(peer, next);
        let info = model::GroupInviteInfo { key: a.reference.key(), group_id: 5, chat_id: 6,
            name: "Same title".into(), avatar_url: None, member_count: 1, banned: false,
            kick_expires: 0, expires: 20, already_member: false };
        let mut review = GroupReview { ticket: a.clone(), at: std::time::Instant::now(),
            phase: GroupReviewPhase::Preview(info, 7), destination_observed: false };
        let mut invites = GroupInviteUi { login: Some(login), ..Default::default() };
        invites.bind_view((target, false, 4));
        invites.review_focus = Some(old);
        bp.focus.current = Some(old);
        // The prior actionable preview expires. Its still-live source can
        // offer only a fresh preview, under a new phase-widget identity.
        assert!(review.revalidate_destination(&state, 20));
        invites.review = Some(review);
        assert!(invites.sync_review_focus(&mut bp, &state));
        assert_eq!(bp.focus.current, Some(history));
        assert!(!invites.awaiting_review_focus(&bp, b));

        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(300.0, 220.0));
        let rect = Rect::from_min_size(pos2(36.0, 40.0), vec2(180.0, 52.0));
        let mut restored = false;
        let mut rejected_peer_or_clip = false;
        for (ticket, id, view, register, expect) in [
            (b, peer, screen, true, false),
            (a, next, Rect::from_min_max(screen.min, pos2(screen.max.x, rect.top() + 2.0)), true, false),
            (a, next, screen, false, false), // previous response alone cannot lend geometry
            (a, next, screen, true, true),
        ] {
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                bp.focus.begin(ui, None, false);
                if register {
                    bp.focus.item(ui, id, rect, screen, super::super::Place::Page);
                }
                if invites.awaiting_review_focus(&bp, ticket)
                    && let Some(row) = current_group_invite_row(ui, view, id)
                {
                    invites.restore_review_focus_on_paint(&mut bp, ticket, id, &row);
                    restored = true;
                } else {
                    rejected_peer_or_clip |= bp.focus.current == Some(history);
                }
            });
            textures.finish(&mut out);
            assert_eq!(restored, expect);
        }
        assert!(rejected_peer_or_clip);
        assert_eq!(bp.focus.current, Some(next));
        assert_eq!(bp.scroller(&scroller).pos, 93.25);
        assert_eq!(bp.scroller(&scroller).target, 100.0);
        // Focus restoration must not arm the old press/release; the exact
        // replacement still needs its own neutral paint and fresh input.
        assert!(!invites.new_operation(next, rect, 8, true, true));
        assert!(!invites.new_operation(next, rect, 9, true, false));
        assert!(invites.new_operation(next, rect, 10, true, true));

        invites.review_focus = Some(history);
        bp.focus.current = Some(history);
        bp.focus.moved = false;
        assert!(invites.awaiting_review_focus(&bp, a));
        // Rapid category/visit return retires the old receipt and bookmark.
        invites.bind_view((target, false, 5));
        assert!(!invites.awaiting_review_focus(&bp, a));
        assert!(!invites.new_operation(next, rect, 11, true, true));
    }

    #[test]
    fn w53_m43n_group_back_waits_for_same_live_inviter_and_fresh_input() {
        let (mut state, login, _) = group_ticket_fixture();
        let target = ChatTarget::Group(3, 4);
        let reference = model::GroupInviteRef::Direct { group_id: 5, chat_id: 6 };
        let rows = state.group_messages.get_or_default((3, 4));
        rows[0].group_invite = Some(reference.clone());
        rows[1].group_invite = Some(reference.clone());
        rows[1].from = 8;
        let a = GroupInviteTicket::new(Some(login), target, 2, 9, 1, 0, "", Some(&reference)).unwrap();
        let b = GroupInviteTicket::new(Some(login), target, 8, 9, 2, 1, "", Some(&reference)).unwrap();
        assert_ne!(a.widget_id(1), b.widget_id(1));
        assert!(a.live(&state, Some(login)) && b.live(&state, Some(login)));

        let mut bp = BigPicture::default();
        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        let mut invites = GroupInviteUi { login: Some(login), ..Default::default() };
        let view = (target, bp.in_game(), bp.page_focus_epoch);
        invites.bind_view(view);
        let via = a.widget_id(4);
        let scope = Id::unique("fixture-original-reader");
        let through = Id::unique("fixture-reviewed-group");
        let bookmark = ReaderReturn { scope, through: Some(through), via, focus: a.widget_id(1),
            group_ticket: Some(a.clone()), follow: false, position: 41.25, target_position: 43.5 };
        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(300.0, 220.0));
        let rect = Rect::from_min_size(pos2(36.0, 40.0), vec2(181.0, 93.0));
        let clipped = Rect::from_min_max(screen.min, pos2(screen.max.x, rect.top() + 3.0));
        let key = return_key(bp.in_game());
        let history = super::super::chat_history_id();

        for withdrawn in [false, true] {
            state.group_messages.get_or_default((3, 4))[0].deleted = withdrawn;
            bp.focus.current = Some(via);
            ctx.data_mut(|d| d.insert_temp(key, bookmark.clone()));
            assert!(take_reader(&ctx, bp.in_game(), through, None).is_none());
            let mut out = ctx.run_ui(egui::RawInput {
                screen_rect: Some(screen), ..Default::default()
            }, |ui| {
                returned_to_history(&mut bp, ui, scope, target);
                invites.update_return_focus(&bp, ui.ctx(), &state, true);
            });
            textures.finish(&mut out);
            assert_eq!(bp.focus.current, Some(history), "no row drawn on the return frame");
            assert!(bp.focus.moved);
            assert_eq!(bp.scroller(&format!("chat-{target:?}")).pos, 41.25);
            assert_eq!(invites.return_ticket.as_ref(), (!withdrawn).then_some(&a));

            // A peer's invite to the same destination remains distinct even at
            // the same place, and a clipped original cannot reclaim the focus.
            // Reappearing after a witnessed retraction must not revive it.
            state.group_messages.get_or_default((3, 4))[0].deleted = false;
            for (ticket, clip, expect) in [(&b, screen, false), (&a, clipped, false), (&a, screen, !withdrawn)] {
                let id = ticket.widget_id(1);
                let mut restored = false;
                let mut out = ctx.run_ui(egui::RawInput {
                    screen_rect: Some(screen), ..Default::default()
                }, |ui| {
                    bp.focus.begin(ui, None, false);
                    invites.update_return_focus(&bp, ui.ctx(), &state, true);
                    bp.focus.item(ui, id, rect, screen, super::super::Place::Page);
                    if invites.awaiting_review_focus(&bp, ticket)
                        && let Some(row) = current_group_invite_row(ui, clip, id)
                    {
                        invites.restore_review_focus_on_paint(&mut bp, ticket, id, &row);
                        restored = true;
                    }
                });
                textures.finish(&mut out);
                assert_eq!(restored, expect);
                assert_eq!(bp.focus.current, Some(if expect { a.widget_id(1) } else { history }));
            }
            assert!(invites.return_ticket.is_none());
        }

        // No carried accept or decline becomes valid because navigation
        // returned the original visual focus. A fresh neutral frame is needed.
        let a = a.widget_id(1);
        let b = b.widget_id(1);
        assert!(!invites.new_operation(a, rect, 20, true, true));
        assert!(!invites.new_operation(a, rect, 21, true, false));
        assert!(!invites.new_operation(b, rect, 22, true, true));
        assert!(!invites.new_operation(b, rect, 23, true, false));
        assert!(invites.new_operation(b, rect, 24, true, true));
    }

    #[test]
    fn w53_m43n_same_group_touch_cannot_release_on_other_inviter() {
        let (_, login, _) = group_ticket_fixture();
        let reference = model::GroupInviteRef::Direct { group_id: 5, chat_id: 6 };
        let target = ChatTarget::Group(3, 4);
        let a = GroupInviteTicket::new(Some(login), target, 2, 9, 1, 0, "", Some(&reference)).unwrap().widget_id(3);
        let b = GroupInviteTicket::new(Some(login), target, 8, 9, 2, 1, "", Some(&reference)).unwrap().widget_id(3);
        let rect = Rect::from_min_size(pos2(12.0, 30.0), vec2(180.0, 94.0));
        let reflow = rect.translate(vec2(0.0, 7.0));
        let point = rect.center();
        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        let mut invites = GroupInviteUi::default();

        for (id, bounds, phase, hit, expected) in [
            (a, rect, None, false, None),
            (a, rect, Some(egui::TouchPhase::Start), false, None),
            (b, rect, Some(egui::TouchPhase::End), true, None),
            (b, rect, None, false, None),
            (b, rect, Some(egui::TouchPhase::Start), false, None),
            (b, reflow, Some(egui::TouchPhase::End), true, None),
            (b, reflow, None, false, None),
            (b, reflow, Some(egui::TouchPhase::Start), false, None),
            (b, reflow, Some(egui::TouchPhase::End), true, Some(b)),
        ] {
            let events = phase.into_iter().map(|phase| egui::Event::Touch {
                device_id: egui::TouchDeviceId(7), id: egui::TouchId(11), phase,
                pos: point, force: None,
            }).collect();
            let held = phase == Some(egui::TouchPhase::Start);
            let mut accepted = None;
            let mut out = ctx.run_ui(egui::RawInput { events, ..Default::default() }, |ui| {
                let frame = ui.ctx().cumulative_frame_nr();
                let armed = invites.new_operation(id, bounds, frame, true, hit || held);
                let release = invites.tap.release(ui, &[(id, bounds)]);
                accepted = release.filter(|r| hit && armed && *r == id);
            });
            textures.finish(&mut out);
            assert_eq!(accepted, expected);
        }
    }

    #[test]
    fn w51_group_review_reflows_and_absent_frames_retire_neutral_confirmation() {
        let mut ui = GroupInviteUi::default();
        let id = Id::unique("synthetic-group-invite");
        let other = Id::unique("synthetic-other-invite");
        let rect = Rect::from_min_size(pos2(10.0, 20.0), vec2(200.0, 70.0));
        let shifted = rect.translate(vec2(0.0, 32.0));
        assert!(!ui.new_operation(id, rect, 1, true, false));
        assert!(!ui.new_operation(other, rect, 1, false, false));
        assert!(!ui.new_operation(id, shifted, 2, true, true));
        assert!(!ui.new_operation(id, shifted, 3, true, false));
        assert!(ui.new_operation(id, shifted, 4, true, true));
        ui.retire_operation(id); // current invite became clipped or unavailable
        assert!(!ui.new_operation(id, shifted, 5, true, true));
        assert!(!ui.new_operation(id, shifted, 6, true, false));
        assert!(!ui.new_operation(id, shifted, 8, true, true)); // no presented frame at 7
        assert!(!ui.new_operation(id, shifted, 9, true, false));
        assert!(ui.new_operation(id, shifted, 10, true, true));
    }

    #[test]
    fn w32_group_receipt_is_exact_owner_epoch_nonce_and_operation() {
        use client::{GroupCompletion,GroupOp,GroupReceipt,GroupRequestTicket};
        let ticket=GroupRequestTicket{owner:7,launch_epoch:9,nonce:12,op:GroupOp::Resolve};
        let info=model::GroupInviteInfo{key:"fixture".into(),group_id:20,chat_id:21,name:"test".into(),
            avatar_url:None,member_count:0,banned:false,kick_expires:0,expires:0,already_member:false};
        for other in [GroupRequestTicket{nonce:11,..ticket},GroupRequestTicket{owner:8,..ticket},
            GroupRequestTicket{launch_epoch:10,..ticket},GroupRequestTicket{op:GroupOp::Join,..ticket}]{
            assert!(matches!(group_matching_receipt(ticket,GroupCompletion{ticket:other,receipt:GroupReceipt::Resolved(info.clone())}),GroupReceipt::Unknown(_)));
        }
        assert!(matches!(group_matching_receipt(ticket,GroupCompletion{ticket,receipt:GroupReceipt::Resolved(info)}),GroupReceipt::Resolved(_)));
    }

    #[test]
    fn m26l_invitee_admission_requires_the_current_typed_friends_roster() {
        // Reserved non-public synthetic identities (no live accounts or fixture exposure).
        let owner = 0x7f10_0001_0000_000b;
        let peer = 0x7f10_0001_0000_0063;

        // Release builds intentionally hide desktop_chat_restore_fixture; exercise
        // the real production admission gate against synthetic reducer states on
        // both debug and release without depending on the debug-only fixture.
        let mut state = client::State::default();
        let login_session = |state: &mut client::State, epoch| {
            state.apply(&client::Event::LoggedIn { steam_id: owner, account: "synthetic".into() });
            state.apply(&client::Event::LaunchEpoch { owner, epoch });
            state.apply(&client::Event::Link(client::Link::Online));
            GroupInviteLogin { owner: state.steam_id, login: 1, epoch: state.launch_epoch }
        };
        let login = login_session(&mut state, 7);
        state.chat_groups.insert(3, model::ChatGroup { id: 3, my_rank: 50, ..Default::default() });
        let create_with_peer = ManageIntent::Create { name: None, friends: vec![peer] };
        let create_solo = ManageIntent::Create { name: Some("synthetic".into()), friends: vec![] };
        let invite_peer = ManageIntent::Invite { group: 3, friend: peer };
        let voice = ManageIntent::Voice { group: 3, name: "voice".into() };

        assert!(!state.friend_request_roster_ready());
        assert!(!create_with_peer.admissible(&state, login));
        assert!(!invite_peer.admissible(&state, login));
        assert!(create_solo.admissible(&state, login));
        assert!(voice.admissible(&state, login));

        // Raw Event::Friends satisfies valid(), but never supplies the typed
        // FriendRequestRoster witness required by admissible().
        state.apply(&client::Event::Friends(vec![(peer, Relationship::Friend)]));
        assert!(!state.friend_request_roster_ready());
        assert!(create_with_peer.valid(&state, login));
        assert!(invite_peer.valid(&state, login));
        assert!(!create_with_peer.admissible(&state, login));
        assert!(!invite_peer.admissible(&state, login));
        assert_eq!(
            client::chat_delivery::current_peer_relationship(&state, owner, peer),
            Err(client::chat_delivery::PeerRestriction::UnknownRelationship),
        );

        state.apply(&client::Event::Link(client::Link::Offline));
        assert!(!create_with_peer.admissible(&state, login));
        assert!(!invite_peer.admissible(&state, login));
        assert!(!create_solo.admissible(&state, login));
        assert!(!voice.admissible(&state, login));
        assert_eq!(
            client::chat_delivery::current_peer_relationship(&state, owner, peer),
            Err(client::chat_delivery::PeerRestriction::Offline),
        );

        let reconnect = login_session(&mut state, 8);
        state.chat_groups.insert(3, model::ChatGroup { id: 3, my_rank: 50, ..Default::default() });
        assert!(!create_solo.admissible(&state, login));
        assert!(create_solo.admissible(&state, reconnect));
        assert!(voice.admissible(&state, reconnect));
        for raw in [
            vec![(peer, Relationship::Friend)],
            vec![(peer, Relationship::Blocked)],
            vec![(peer, Relationship::Ignored)],
            vec![],
            vec![(peer, Relationship::Friend)],
        ] {
            state.apply(&client::Event::Friends(raw));
            assert!(!state.friend_request_roster_ready());
            assert!(!create_with_peer.admissible(&state, reconnect));
            assert!(!invite_peer.admissible(&state, reconnect));
        }

        let wrong_owner = GroupInviteLogin { owner: owner + 1, ..reconnect };
        assert!(!create_solo.admissible(&state, wrong_owner));
        assert!(!create_with_peer.admissible(&state, wrong_owner));
        assert_eq!(
            client::chat_delivery::current_peer_relationship(&state, owner + 1, peer),
            Err(client::chat_delivery::PeerRestriction::WrongSession),
        );
        assert_eq!(
            client::chat_delivery::current_peer_relationship(&state, owner, owner),
            Err(client::chat_delivery::PeerRestriction::WrongSession),
        );

        #[cfg(debug_assertions)]
        {
            // Debug builds additionally replay the closed actor trace to verify
            // positive admission once Event::FriendRequestRoster attests the peer.
            let mut checked = 0;
            client::session::desktop_chat_restore_fixture::replay(|stage, state, _| {
                let expected = match stage {
                    "first-typed" | "reconnect-typed" | "readded-typed" => true,
                    "first-raw" | "offline" | "reconnect-raw" | "removed-typed" | "readded-raw" => false,
                    _ => return,
                };
                let login = GroupInviteLogin { owner: state.steam_id, login: 1, epoch: state.launch_epoch };
                let intent = ManageIntent::Create { name: None, friends: vec![peer] };
                assert_eq!(intent.admissible(state, login), expected, "{stage}");
                checked += 1;
            });
            assert_eq!(checked, 8);
        }
    }

    #[test]
    fn w32_group_management_live_permission_and_audience_are_exact() {
        let (mut state,login,_tickets)=group_ticket_fixture();
        state.friends.insert(2,Relationship::Friend);
        // Explicit owner rank supplies both permissions.
        let group=state.chat_groups.get_mut(&3).unwrap();
        group.my_rank=50;
        let create=ManageIntent::Create{name:Some("fixture".into()),friends:vec![2]};
        let invite=ManageIntent::Invite{group:3,friend:2};
        let voice=ManageIntent::Voice{group:3,name:"voice".into()};
        assert!(create.valid(&state,login) && invite.valid(&state,login) && voice.valid(&state,login));
        assert!(!ManageIntent::Invite{group:3,friend:99}.valid(&state,login));
        assert!(!ManageIntent::Create{name:None,friends:vec![2,2]}.valid(&state,login));
        assert!(!ManageIntent::Voice{group:3,name:String::new()}.valid(&state,login));
        state.chat_groups.get_mut(&3).unwrap().my_rank=0;
        state.chat_groups.get_mut(&3).unwrap().role_actions=vec![model::ChatRoleActions{role_id:1,..Default::default()}];
        state.chat_groups.get_mut(&3).unwrap().default_role_id=1;
        assert!(!invite.valid(&state,login) && !voice.valid(&state,login));
        state.steam_id=99;
        assert!(!create.valid(&state,login));
    }

    #[test]
    fn w32_group_management_partial_create_unknown_and_channel_readback_do_not_fake_success() {
        let create=ManageIntent::Create{name:Some("x".into()),friends:vec![]};
        let voice=ManageIntent::Voice{group:3,name:"x".into()};
        let invite=ManageIntent::Invite{group:3,friend:8};
        assert!(matches!(manage_outcome(&create,client::GroupReceipt::GroupCreated{group_id:44,name_saved:false}),ManageOutcome::Created(44,false)));
        assert!(matches!(manage_outcome(&create,client::GroupReceipt::Unknown("fixture")),ManageOutcome::Unknown));
        assert!(matches!(manage_outcome(&create,client::GroupReceipt::GroupCreated{group_id:0,name_saved:true}),ManageOutcome::Unknown));
        assert!(matches!(manage_outcome(&voice,client::GroupReceipt::VoiceChannelCreated{group_id:9,chat_id:42}),ManageOutcome::Unknown));
        assert!(matches!(manage_outcome(&voice,client::GroupReceipt::VoiceChannelCreated{group_id:3,chat_id:42}),ManageOutcome::VoiceCreated(3,42)));
        assert!(matches!(manage_outcome(&invite,client::GroupReceipt::InviteAccepted{group_id:3,chat_id:None,friend:8}),ManageOutcome::Invited(3,8)));
        assert!(matches!(manage_outcome(&invite,client::GroupReceipt::InviteAccepted{group_id:3,chat_id:Some(1),friend:8}),ManageOutcome::Unknown));
        assert!(matches!(manage_outcome(&voice,client::GroupReceipt::Rejected("fixture")),ManageOutcome::Rejected));
    }

    #[test]
    fn w32_group_manage_wheel_disarms_on_raw_step_and_smooth_motion() {
        let wheel = |delta| egui::Event::MouseWheel {
            unit: egui::MouseWheelUnit::Point,
            delta,
            phase: egui::TouchPhase::Move,
            source: egui::MouseWheelSource::Unknown,
            modifiers: egui::Modifiers::NONE,
        };
        let zero = egui::Vec2::ZERO;
        assert!(!group_manage_wheel_active(zero, &[]));
        assert!(!group_manage_wheel_active(zero, &[wheel(zero)]));
        assert!(group_manage_wheel_active(zero, &[wheel(vec2(3.0, 0.0))]));
        assert!(group_manage_wheel_active(vec2(0.0, -1.0), &[]));
    }

    #[test]
    fn m34j_group_manage_unknown_result_cannot_be_replaced_by_another_entry() {
        let (_,login,_)=group_ticket_fixture();
        let place = GroupManagePlace::Group(3);
        let kind = ManageKind::Invite(3);
        let intent = ManageIntent::Invite { group: 3, friend: 2 };
        let mut state = ManageState::default();
        assert!(state.open_entry(Some(login), Some(login), place, kind, true, 5, 1));
        state.form.as_mut().unwrap().phase = ManagePhase::Result(intent.clone(), ManageOutcome::Unknown);
        state.open = false;
        for (other, action) in [(place, ManageKind::Voice(3)),
            (GroupManagePlace::Voice(3), ManageKind::Voice(3)),
            (GroupManagePlace::Group(4), ManageKind::Invite(4)),
            (GroupManagePlace::Roster, ManageKind::Create)] {
            assert!(!state.open_entry(Some(login), Some(login), other, action, true, 6, 2));
            assert!(!state.open);
            assert!(matches!(&state.form.as_ref().unwrap().phase,
                ManagePhase::Result(saved, ManageOutcome::Unknown) if saved == &intent));
        }
        assert!(state.open_entry(Some(login), None, place, kind, false, 7, 3),
            "exact prior receipt is reviewable offline");
        assert_eq!(state.form.as_ref().unwrap().visit, 7);
        assert!(state.open);
    }

    #[test]
    fn w32_group_management_draft_reconfirmation_and_cancel_do_not_dispatch() {
        let (_,login,_tickets)=group_ticket_fixture();
        let mut form=ManageForm{kind:ManageKind::Voice(3),login,place:GroupManagePlace::Group(3),visit:5,
            name:"voice".into(),selected:vec![],picker: Default::default(), keyboard: None,phase:ManagePhase::Edit,first:1,
            armed:None,armed_rect:None,tap:Default::default(),voice_layout:None,return_focus:Id::unique("fixture-entry"),status:None,refreshed_unknown:false};
        let before=form.intent().unwrap();
        let review=form.key("review",0);
        let confirm=form.key("confirm",1);
        assert!(!form.stable(review,1,true,true));
        assert!(!form.stable(review,2,true,false));
        assert!(form.stable(review,3,true,true));
        form.phase=ManagePhase::Review(before.clone());form.reset(3);
        assert!(!form.stable(confirm,3,true,true) && !form.stable(confirm,4,true,true));
        assert!(!form.stable(confirm,5,true,false));
        assert!(form.stable(confirm,6,true,true));
        form.name="changed".into();
        assert!(form.intent().as_ref()!=Some(&before));
        form.retire();
        assert!(matches!(form.phase,ManagePhase::Review(_))); // no pending/write ever constructed
        assert!(!place_on_page(GroupManagePlace::Group(3),&Page::Group(4)));
    }

    #[test]
    fn plain_transcript_projection_borrows_without_changing_prose_or_links() {
        let state = client::State::default();
        for raw in ["A plain line", "说明 e\u{0301} 👩\u{200D}💻", "details https://example.invalid/read"] {
            let Cow::Borrowed(shown) = body_cow(&state, raw, None) else {
                panic!("plain direct projection must borrow");
            };
            assert_eq!(shown.as_ptr(), raw.as_ptr());
            for private in [false, true] {
                let Cow::Borrowed(group) = group_body_cow(&state, raw, None, None, private) else {
                    panic!("plain group projection must borrow");
                };
                assert_eq!(group, raw);
                assert_eq!(group.as_ptr(), raw.as_ptr());
                assert_eq!(group_body(&state, raw, None, None, private), raw);
            }
        }
    }

    #[test]
    fn borrowed_projection_still_redacts_the_same_structured_and_dirty_inputs() {
        let state = client::State::default();
        let dirty = group_body_cow(&state, "a\x1b\u{200F}\r\nb", None, None, false);
        assert!(matches!(&dirty, Cow::Owned(_)));
        assert_eq!(dirty.as_ref(), "a\nb");

        let game = GameInvite { app_id: 42, connect: "+fixture".into() };
        let raw = "a\r\nSTEAM://RUN/42//+fixture";
        let game_body = body_cow(&state, raw, Some(&game));
        assert_eq!(game_body.as_ref(), format!("a\n{}", caption(&state, 42)));
        assert!(!game_body.contains("+fixture"));

        let group = model::GroupInviteRef::Link { code: "fixtureCode".into() };
        let raw = "hello https://s.team/chat/fixtureCode\nfixtureCode world";
        let visible = group_body_cow(&state, raw, None, Some(&group), false);
        assert!(!visible.contains("fixtureCode") && !visible.contains("s.team/chat/"));
        assert!(visible.contains("hello") && visible.contains("world"));
        assert_eq!(group_body_cow(&state, raw, None, Some(&group), true).as_ref(),
            t!("Message preview hidden"));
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
        let saved = ReaderReturn { scope: room, through: None, via: old, focus: Id::unique("exact-fixture-row"),
            group_ticket: None, follow: false, position: 152.5, target_position: 160.0 };
        ctx.data_mut(|d| d.insert_temp(return_key(true), saved.clone()));
        assert!(take_reader(&ctx, false, room, Some(old)).is_none());
        assert_eq!(take_reader(&ctx, true, room, Some(old)), Some(saved.clone()));
        assert!(take_reader(&ctx, true, room, Some(old)).is_none());
        for (scope, via) in [(wrong_room, Some(old)), (wrong_owner, Some(old)), (room, Some(other)), (room, None)] {
            ctx.data_mut(|d| d.insert_temp(return_key(true), saved.clone()));
            assert!(take_reader(&ctx, true, scope, via).is_none());
            assert!(take_reader(&ctx, true, room, Some(old)).is_none());
        }
    }

    #[test]
    fn wave24_restore_exact_reader_id_and_fractional_scroll_for_friend_and_group() {
        for target in [ChatTarget::Friend(9), ChatTarget::Group(9, 1)] {
            let mut bp = BigPicture::default();
            let id = Id::unique(("fixture history item", target));
            let saved = ReaderReturn { scope: Id::unique((7_u64,target)), through: None, via: Id::unique("fixture invite"),
                focus: id, group_ticket: None, follow: false, position: 217.5, target_position: 240.25 };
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
        guard.bind_session(Id::unique(8_u64), other, other);
        guard.allow(true, Some(b));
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
        guard.bind_session(Id::unique(state.steam_id), scope, scope);
        assert!(guard.allow(true, Some(first_id)));
        guard.record(first_id, InviteDecision::Dismissed);
        assert!(guard.allow(true, Some(second_id)));
        guard.record(second_id, InviteDecision::Accepted);
        assert!(!guard.allow(true, Some(first_id)));
        assert_eq!(guard.decision(second_id), InviteDecision::Accepted);
        let origin = Id::unique(("fixture-history-row", target));
        let saved = ReaderReturn { scope, through: None, via: second_id, focus: origin, group_ticket: None, follow: false,
            position: 60.5, target_position: 90.25 };
        let ctx = egui::Context::default();
        ctx.data_mut(|d| d.insert_temp(return_key(false), saved.clone()));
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
    fn w53_relogin_retires_observed_tails_after_switching_chat() {
        let (mut state, old_login, _) = group_ticket_fixture();
        let a = ChatTarget::Friend(2);
        let b = ChatTarget::Friend(8);
        for peer in [2, 8] {
            state.friends.insert(peer, Relationship::Friend);
            state.personas.insert(peer, model::Persona {
                steam_id: peer, game_app_id: Some(42), lobby: Some(5),
                state: PersonaState::Online, ..Default::default()
            });
        }
        let invite = |peer, time, lobby| model::ChatMessage {
            friend: peer, from: peer, time, text: String::new(),
            invite: Some(GameInvite { app_id: 42, connect: format!("+connect_lobby {lobby}") }),
            group_invite: None, media: vec![],
        };
        state.chats.get_or_default(2).push(invite(2, 100, 5));
        state.chats.get_or_default(8).push(invite(8, 101, 5));
        let stale = invite_id(&state, a).unwrap();
        let other = invite_id(&state, b).unwrap();
        let account = Id::unique(("bp-chat-invite-owner", old_login.owner));
        let scope = |target| Id::unique((old_login.owner, target));
        let old = invite_login_scope(old_login.owner, old_login.login, old_login.epoch);
        let mut guard = InviteGuard::default();
        guard.bind_session(account, scope(a), old);
        assert!(guard.allow(true, Some(stale)));
        assert!(!guard.presented_with_neutral(stale, 1, true));
        assert!(guard.presented_with_neutral(stale, 2, false));
        guard.bind_session(account, scope(b), old);
        assert!(guard.allow(true, Some(other)));
        assert!(qam_invite_at(&state, old_login, a, 102, &guard).is_some());
        guard.bind_session(account, scope(a), old);
        assert!(guard.allow(true, Some(stale)), "same-login chat switch is not a retirement");
        guard.bind_session(account, scope(b), old);
        assert!(guard.allow(true, Some(other)));

        // Neither the old A card nor a disconnect frame in A was available
        // to the guard at the boundary. QAM can run before the chat binds.
        state.launch_epoch += 1;
        let new_login = GroupInviteLogin { login: old_login.login + 1, epoch: state.launch_epoch, ..old_login };
        let new = invite_login_scope(new_login.owner, new_login.login, new_login.epoch);
        assert!(qam_invite_at(&state, new_login, a, 102, &guard).is_none());
        guard.bind_session(account, scope(a), new);
        assert!(!guard.allow(true, Some(stale)));
        assert!(qam_invite_at(&state, new_login, a, 102, &guard).is_none());

        state.chats.get_or_default(2).push(invite(2, 103, 6));
        state.personas.get_mut(&2).unwrap().lobby = Some(6);
        let fresh = invite_id(&state, a).unwrap();
        assert_ne!(fresh, stale);
        assert!(qam_invite_at(&state, new_login, a, 103, &guard).is_some());
        assert!(guard.allow(true, Some(fresh)));
        assert!(!guard.presented_with_neutral(fresh, 3, false));
        assert!(!guard.presented_with_neutral(fresh, 4, true));
        assert!(guard.presented_with_neutral(fresh, 5, false));
    }

    #[test]
    fn reconnect_retires_stale_invite_until_a_fresh_invite_or_account_switch() {
        let mut guard = InviteGuard::default();
        let scope_a = Id::unique((1_u64, ChatTarget::Friend(2)));
        let scope_b = Id::unique((9_u64, ChatTarget::Friend(2)));
        let stale = Id::unique(("invite", 1_u64, 42_u32, 9_u64));
        let fresh = Id::unique(("invite", 1_u64, 42_u32, 10_u64));

        guard.bind_session(Id::unique(1_u64), scope_a, scope_a);
        assert!(guard.allow(true, Some(stale)));
        // Disconnect retires the pre-disconnect tail invite.
        assert!(!guard.allow(false, Some(stale)));
        // Same-account reconnect must not immediately re-enable the stale invite.
        assert!(!guard.allow(true, Some(stale)));
        // A newer invite after reconnect is accepted.
        assert!(guard.allow(true, Some(fresh)));
        assert!(!guard.allow(true, Some(stale)), "reordered old tail stays retired");
        let offline_tail = Id::unique(("invite", 1_u64, 42_u32, 11_u64));
        assert!(!guard.allow(false, Some(offline_tail)));
        assert!(!guard.allow(true, Some(fresh)), "last online is retired even when the cached tail changed");
        assert!(!guard.allow(true, Some(offline_tail)));
        guard.bind_session(Id::unique(9_u64), scope_b, scope_b);
        assert!(guard.allow(true, Some(stale)), "another account has its own scope");

        // An invite already cached when opening offline is also retired across reconnect.
        let mut offline_open = InviteGuard::default();
        offline_open.bind_session(Id::unique(1_u64), scope_a, scope_a);
        assert!(!offline_open.allow(false, Some(stale)));
        assert!(!offline_open.allow(true, Some(stale)));
        // Switching accounts resets scope cleanly.
        offline_open.bind_session(Id::unique(9_u64), scope_b, scope_b);
        assert!(offline_open.allow(true, Some(stale)));
    }

    #[test]
    fn w52_local_invite_decisions_survive_chat_round_trip_without_inheriting_input() {
        let account = Id::unique(1_u64);
        let direct = Id::unique((account, ChatTarget::Friend(2)));
        let room = Id::unique((account, ChatTarget::Group(3, 4)));
        let dismissed = Id::unique((direct, 42_u32, 5_u64));
        let retired = Id::unique((direct, 42_u32, 6_u64));
        let accepted = Id::unique((direct, 42_u32, 7_u64));
        let other = Id::unique((room, 42_u32, 5_u64));
        let mut guard = InviteGuard::default();

        guard.bind_session(account, direct, direct);
        assert!(guard.allow(true, Some(dismissed)));
        guard.record(dismissed, InviteDecision::Dismissed);
        assert!(guard.allow(true, Some(retired)));
        assert!(!guard.allow(false, Some(retired)));
        assert!(guard.allow(true, Some(accepted)));
        guard.record(accepted, InviteDecision::Accepted);
        guard.history_focus = Some(accepted);
        assert!(!guard.already_presented(accepted, 1));
        assert!(guard.already_presented(accepted, 2));

        guard.bind_session(account, room, room);
        assert!(guard.allow(true, Some(other)), "same game and timestamp is a different room");
        assert!(guard.history_focus.is_none() && guard.presented.is_none() && guard.feedback.is_none());
        guard.bind_session(account, direct, direct);
        assert!(!guard.allow(true, Some(dismissed)));
        assert!(!guard.allow(true, Some(retired)));
        assert!(guard.allow(true, Some(accepted)));
        assert_eq!(guard.decision(accepted), InviteDecision::Accepted);
        assert!(!guard.already_presented(accepted, 3), "return must present before acting again");

        guard.bind_session(Id::unique(9_u64), direct, direct);
        assert_eq!(guard.decision(accepted), InviteDecision::Pending);
        assert!(guard.allow(true, Some(dismissed)), "owner change clears the old decisions");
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
        assert_eq!(invite_expiry_delay(10_000, 10_000 + INVITE_MAX_AGE_SECS), Some(std::time::Duration::from_secs(1)));
        assert!(invite_expiry_delay(10_000, 10_000 + INVITE_MAX_AGE_SECS + 1).is_none());
        assert!(invite_expiry_delay(10_001, 10_000).is_none());
    }

    fn invite_access_fixture() -> client::State {
        let mut state = client::State::default();
        state.apply(&client::Event::LoggedIn { steam_id: 1, account: "fixture".into() });
        state.apply(&client::Event::Link(client::Link::Online));
        state.apply(&client::Event::LaunchEpoch { owner: 1, epoch: 1 });
        state.apply(&client::Event::Apps(vec![
            model::OwnedApp { app_id: 42, kind: "dlc".into(), ..Default::default() },
            model::OwnedApp { app_id: 43, kind: "music".into(), ..Default::default() },
            model::OwnedApp { app_id: 44, kind: "game".into(), ..Default::default() },
        ]));
        state.apply(&client::Event::Family { steam_id: 1, result: Ok(model::FamilyStatus::default()) });
        state
    }

    fn invite_license(state: &mut client::State, epoch: u64, turn: u64, apps: Option<&[AppId]>) {
        state.apply(&client::Event::CurrentCatalogLicense(client::CurrentCatalogLicense {
            owner: 1, epoch, turn,
            apps: apps.map(|ids| std::sync::Arc::new(ids.iter().copied().collect())),
        }));
    }

    fn invite_install_rows(local: &mut local::LocalState) -> &mut Vec<model::InstalledGame> {
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        { &mut local.installations }
        #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
        { &mut local.games }
    }

    fn invite_install_fixture(local: &mut local::LocalState, status: InstallState) {
        local.libraries.push("/tmp".into());
        invite_install_rows(local).push(model::InstalledGame {
            app_id: 44, name: "Game".into(), install_dir: "/tmp/g".into(), library: "/tmp".into(),
            size_on_disk: 1024, last_updated: None, last_update_bytes: None, last_played: None,
            playtime_minutes: None, state: status,
        });
    }

    #[test]
    fn invite_guards_unowned_uninstalled_dlc_and_soundtrack_games() {
        let mut state = invite_access_fixture();
        let mut local = local::LocalState::default();
        local.libraries.push("/tmp".into());
        let card = Card { from: 2, app: 42, time: 100, ordinal: 0, destination: 7, friend: true };

        // An absent or only cached catalogue is UNKNOWN, not disproved ownership.
        assert_eq!(game_access(&client::State::default(), &local, 42), GameAccess::Unknown);
        assert_eq!(game_access(&state, &local, 42), GameAccess::Unknown);
        assert_eq!(invite_status(&card, GameAccess::Unknown), InviteStatus::Unknown);
        assert_eq!(invite_destination(&card, InviteStatus::Unknown), InviteTarget::Game(42));
        assert_eq!(primary_action_label(InviteStatus::Unknown, InviteDecision::Pending), t!("Game details"));
        assert_eq!(game_access(&state, &local, 44), GameAccess::Unknown);

        // Confirmed DLC or soundtrack is never joinable. Keep its read-only
        // Store destination without declaring that the content is unowned.
        invite_license(&mut state, 1, 1, None);
        invite_license(&mut state, 1, 1, Some(&[42, 43, 44]));
        assert_eq!(game_access(&state, &local, 42), GameAccess::NonGame);
        assert_eq!(game_access(&state, &local, 43), GameAccess::NonGame);
        assert_eq!(invite_status(&card, GameAccess::NonGame), InviteStatus::NonGameStore);
        assert_eq!(invite_destination(&card, InviteStatus::NonGameStore), InviteTarget::Store(42));
        assert_eq!(primary_action_label(InviteStatus::NonGameStore, InviteDecision::Pending), t!("Store page"));

        // Confirmed game but not installed -> routes to Game details, never Friend join.
        assert_eq!(game_access(&state, &local, 44), GameAccess::NotInstalled);
        let owned_card = Card { app: 44, ..card };
        assert_eq!(invite_status(&owned_card, GameAccess::NotInstalled), InviteStatus::NeedsInstall);
        assert_eq!(invite_destination(&owned_card, InviteStatus::NeedsInstall), InviteTarget::Game(44));
        assert_eq!(primary_action_label(InviteStatus::NeedsInstall, InviteDecision::Pending), t!("Not installed"));

        // Downloading manifest is not ready yet.
        invite_install_fixture(&mut local, InstallState::Downloading);
        assert_eq!(game_access(&state, &local, 44), GameAccess::NotInstalled);

        // Installed + owned + live friend match -> Joinable (Accept -> Friend page).
        invite_install_rows(&mut local)[0].state = InstallState::Installed;
        assert_eq!(game_access(&state, &local, 44), GameAccess::Ready);
        assert_eq!(invite_status(&owned_card, GameAccess::Ready), InviteStatus::Joinable);
        assert_eq!(invite_destination(&owned_card, InviteStatus::Joinable), InviteTarget::Friend(2));
        assert_eq!(primary_action_label(InviteStatus::Joinable, InviteDecision::Pending), t!("Accept"));
        assert_eq!(primary_action_label(InviteStatus::Joinable, InviteDecision::Accepted), t!("View friend"));
        assert_eq!(secondary_action_label(InviteStatus::Joinable, InviteDecision::Pending), t!("Decline"));
        assert_eq!(secondary_action_label(InviteStatus::Joinable, InviteDecision::Accepted), t!("Dismiss"));
    }

    #[test]
    fn w52_game_invite_current_licence_copy_and_read_only_navigation() {
        let mut state = invite_access_fixture();
        let mut local = local::LocalState::default();
        invite_install_fixture(&mut local, InstallState::Installed);
        assert_eq!(game_access(&state, &local, 44), GameAccess::Unknown);
        invite_license(&mut state, 1, 1, Some(&[44])); // unsolicited receipt
        assert_eq!(game_access(&state, &local, 44), GameAccess::Unknown);
        invite_license(&mut state, 1, 1, None);
        invite_license(&mut state, 1, 1, Some(&[44]));
        assert_eq!(game_access(&state, &local, 44), GameAccess::Ready);
        let one = game_access_readback(&state, &local, 44, 10);
        let replaced = game_access_readback(&state, &local, 44, 11);
        assert_eq!(replaced.access, GameAccess::Ready);
        assert_ne!(one.proof, replaced.proof);

        let id = Id::unique("fixture-game-invite");
        let mut guard = InviteGuard::default();
        guard.bind_access(one.access, one.proof);
        assert!(!guard.presented_with_neutral(id, 1, true));
        assert!(guard.presented_with_neutral(id, 2, false));
        guard.bind_access(replaced.access, replaced.proof);
        assert!(!guard.presented_with_neutral(id, 3, false));
        assert!(!guard.presented_with_neutral(id, 4, false));
        assert!(!guard.presented_with_neutral(id, 5, true));
        assert!(guard.presented_with_neutral(id, 6, false));
        guard.record_navigation(id, InviteStatus::Unknown);
        guard.record_navigation(id, InviteStatus::FamilyBlocked);
        guard.record_navigation(id, InviteStatus::NonGameStore);
        assert_eq!(guard.decision(id), InviteDecision::Pending);
        guard.record_navigation(id, InviteStatus::Joinable);
        assert_eq!(guard.decision(id), InviteDecision::Accepted);

        let mut duplicate = invite_install_rows(&mut local)[0].clone();
        duplicate.install_dir = "/tmp/other".into();
        invite_install_rows(&mut local).push(duplicate);
        assert_eq!(game_access(&state, &local, 44), GameAccess::Unknown);
        invite_install_rows(&mut local).pop();
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        {
            local.incomplete_scans.push("/tmp/unknown".into());
            assert_eq!(game_access(&state, &local, 44), GameAccess::Unknown);
            local.incomplete_scans.clear();
        }
        invite_install_rows(&mut local)[0].state = InstallState::Unknown;
        assert_eq!(game_access(&state, &local, 44), GameAccess::Unknown);
        invite_install_rows(&mut local)[0].state = InstallState::Installed;
        invite_license(&mut state, 1, 2, None);
        invite_license(&mut state, 1, 1, Some(&[44])); // delayed old receipt
        assert_eq!(game_access(&state, &local, 44), GameAccess::Unknown);
        invite_license(&mut state, 1, 2, Some(&[])); // no positive current membership
        assert_eq!(game_access(&state, &local, 44), GameAccess::Unknown);
        invite_license(&mut state, 1, 3, None);
        invite_license(&mut state, 1, 3, Some(&[44]));
        assert_eq!(game_access(&state, &local, 44), GameAccess::Ready);
        state.apply(&client::Event::LoggedIn { steam_id: 1, account: "fixture".into() });
        state.apply(&client::Event::Link(client::Link::Online));
        state.apply(&client::Event::LaunchEpoch { owner: 1, epoch: 2 });
        invite_license(&mut state, 1, 3, Some(&[44]));
        assert_eq!(game_access(&state, &local, 44), GameAccess::Unknown);
        state.apply(&client::Event::Link(client::Link::Offline));
        assert_eq!(game_access(&state, &local, 44), GameAccess::Unknown);
    }

    #[test]
    fn w52_game_invite_family_requires_exact_available_copy_and_current_generation() {
        use model::{Family, FamilyMember, FamilyRole, FamilyStatus, SharedApp};
        let mut state = invite_access_fixture();
        let mut local = local::LocalState::default();
        invite_install_fixture(&mut local, InstallState::Installed);
        state.apply(&client::Event::InventoryAccess { owner: 1, key: std::sync::Arc::new(()) });
        state.apply(&client::Event::Family { steam_id: 1, result: Ok(FamilyStatus {
            role: FamilyRole::Adult,
            family: Some(Family {
                id: 21, shared_available: true,
                members: [1, 3, 4].into_iter().map(|steam_id| FamilyMember {
                    steam_id, role: FamilyRole::Adult, ..Default::default()
                }).collect(),
                shared: vec![SharedApp { app_id: 44, owners: vec![3], ..Default::default() }],
                ..Default::default()
            }), ..Default::default()
        }) });
        let report = |members: Vec<model::FamilyPlayingMember>| client::Event::FamilyRunningApps {
            steam_id: 1, family_id: 21,
            apps: vec![model::FamilyRunningApp { app_id: 44, playing_members: members }],
        };
        assert_eq!(game_access(&state, &local, 44), GameAccess::Unknown);
        state.apply(&report(vec![]));
        let available = game_access_readback(&state, &local, 44, 10);
        assert_eq!(available.access, GameAccess::Ready);
        assert!(available.refresh_after.is_some());
        state.apply(&report(vec![model::FamilyPlayingMember { member: 4, owner: 3 }]));
        let blocked = game_access_readback(&state, &local, 44, 10);
        assert_eq!(blocked.access, GameAccess::FamilyBlocked);
        let card = Card { from: 2, app: 44, time: 100, ordinal: 0, destination: 7, friend: true };
        assert_eq!(invite_destination(&card, invite_status(&card, blocked.access)), InviteTarget::Game(44));
        state.apply(&report(vec![]));
        let renewed = game_access_readback(&state, &local, 44, 10);
        assert_eq!(renewed.access, GameAccess::Ready);
        assert_ne!(available.proof, renewed.proof);
        state.apply(&client::Event::InventoryAccess { owner: 1, key: std::sync::Arc::new(()) });
        assert_eq!(game_access(&state, &local, 44), GameAccess::Unknown);
    }

    #[test]
    fn w39_invite_requires_a_fresh_frame_after_refresh_layout_and_frame_gap() {
        let area = Rect::from_min_size(pos2(12.0, 155.0), vec2(380.0, 93.0));
        let (main, dismiss) = invite_buttons(area, 1.5, 200.0);
        let pending = Id::unique("pending-invite");
        let owned = Id::unique("ownership-refreshed");
        let layout = invite_action_layout(pending, main, dismiss);
        let refreshed = invite_action_layout(owned, main, dismiss);
        let shifted = invite_action_layout(owned, main.translate(vec2(0.0, 8.0)), dismiss);
        let mut guard = InviteGuard::default();
        assert!(!guard.already_presented(layout, 1));
        assert!(guard.already_presented(layout, 2));
        assert!(!guard.already_presented(refreshed, 3));
        assert!(!guard.already_presented(shifted, 4));
        assert!(guard.already_presented(shifted, 5));
        assert!(!guard.already_presented(shifted, 7));
        guard.reset_input();
        assert!(!guard.already_presented(shifted, 7));
    }

    #[test]
    fn w52_quick_voice_output_reflow_requires_actual_neutral_presentation() {
        let old = Id::unique("synthetic-old-invite");
        let next = Id::unique("synthetic-new-invite");
        let mut guard = InviteGuard::default();
        assert!(!guard.presented_with_neutral(old, 1, false));
        assert!(!guard.presented_with_neutral(old, 2, false));
        assert!(!guard.presented_with_neutral(old, 3, true));
        assert!(!guard.presented_with_neutral(old, 3, false));
        assert!(guard.presented_with_neutral(old, 4, false));
        assert!(!guard.presented_with_neutral(next, 4, false));
        assert!(!guard.presented_with_neutral(next, 5, false));
        assert!(!guard.presented_with_neutral(next, 6, true));
        assert!(guard.presented_with_neutral(next, 7, false));
        guard.reset_input();
        assert!(!guard.presented_with_neutral(next, 8, false));
    }

    #[test]
    fn w52_quick_voice_output_narrow_localized_invitation_keeps_decisions_separate() {
        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        ui::install_fonts(&ctx);
        let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
            for (scale, label, action, decline) in [
                (1.0, "Fixture invitation with a very long title", "View game details", "Decline"),
                (1.25, "合成游戏邀请：很长的显示名称与消息", "查看游戏详情", "忽略邀请"),
                (1.5, "Синтетическое приглашение с длинным названием", "Просмотреть сведения об игре", "Отклонить приглашение"),
            ] {
                let title = label.repeat(6);
                let area = Rect::from_min_size(pos2(10.0, 10.0), vec2(320.0, 740.0));
                let layout = steam_invite_layout(ui.painter(), area, scale, &title, action, decline)
                    .expect("both decisions fit the tall, narrow reader");
                let (preview, Some(decision)) = layout.main_text.bounds(layout.primary)
                    else { panic!("primary decision missing") };
                assert!(area.contains_rect(layout.primary) && area.contains_rect(layout.secondary));
                assert!(!layout.primary.intersect(layout.secondary).is_positive());
                assert!(layout.primary.contains_rect(preview) && layout.primary.contains_rect(decision));
                assert!(!preview.intersect(decision).is_positive());
                let action_text = layout.main_text.action.as_ref().unwrap();
                assert_eq!(action_text.job.text, action);
                assert!(!action_text.elided);
                assert_eq!(layout.secondary_text.label.job.text, decline);
                assert!(!layout.secondary_text.label.elided);
            }
        });
        textures.finish(&mut out);
    }

    #[test]
    fn w51_steam_invite_measures_both_localized_decisions_at_100_to_150_percent() {
        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        ui::install_fonts(&ctx);
        let title = "Fixture invitation — very long display title ".repeat(8);
        let action = "Просмотреть сведения об игре и приглашении";
        let dismiss = "Отклонить это приглашение на устройстве";
        let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
            let wide = Rect::from_min_size(pos2(10.0, 10.0), vec2(880.0, 420.0));
            let normal = steam_invite_layout(ui.painter(), wide, 1.0, "Invitation", "Accept", "Decline").unwrap();
            assert!(normal.primary.right() < normal.secondary.left());
            for (width, s) in [(600.0, 1.0), (440.0, 1.25), (360.0, 1.5)] {
                let area = Rect::from_min_size(pos2(10.0, 10.0), vec2(width, 580.0));
                let layout = steam_invite_layout(ui.painter(), area, s, &title, action, dismiss).unwrap();
                assert!(area.contains_rect(layout.primary) && area.contains_rect(layout.secondary));
                assert!(!layout.primary.intersect(layout.secondary).is_positive());
                assert_eq!(layout.main_text.action.as_ref().unwrap().job.text, action);
                assert!(!layout.main_text.action.as_ref().unwrap().elided);
                assert_eq!(layout.secondary_text.label.job.text, dismiss);
                assert!(!layout.secondary_text.label.elided);
                let (preview, caption) = layout.main_text.bounds(layout.primary);
                let caption = caption.unwrap();
                assert!(layout.primary.contains_rect(preview) && layout.primary.contains_rect(caption));
                assert!(!preview.intersect(caption).is_positive());
                assert!(layout.secondary.contains_rect(layout.secondary_text.bounds(layout.secondary).0));
                assert!(layout.primary.top() - 12.0 * s >= area.top() + 40.0 * s);
            }
            let tiny = Rect::from_min_size(pos2(10.0, 10.0), vec2(360.0, 80.0));
            assert!(steam_invite_layout(ui.painter(), tiny, 1.5, &title, action, dismiss).is_none());
        });
        textures.finish(&mut out);
    }

    #[test]
    fn m24p_invite_tail_replacement_expiry_and_return_never_reuse_old_input() {
        let account = Id::unique(1_u64);
        let scope = Id::unique((account, ChatTarget::Friend(2)));
        let first = Id::unique((scope, 42_u32, 100_u64, 5_u64));
        let second = Id::unique((scope, 42_u32, 100_u64, 6_u64));
        let third = Id::unique((scope, 42_u32, 101_u64, 7_u64));
        let mut guard = InviteGuard::default();
        guard.bind_session(account, scope, scope);
        assert!(guard.allow(true, Some(first)));
        assert!(!guard.presented_with_neutral(first, 1, true));
        assert!(guard.presented_with_neutral(first, 2, false));
        assert!(guard.allow(true, Some(second)));
        assert!(!guard.presented_with_neutral(second, 3, false));
        assert!(!guard.allow(true, Some(first)), "superseded same-second lobby is retired");
        assert!(!guard.presented_with_neutral(second, 4, true));
        assert!(guard.presented_with_neutral(second, 5, false));
        guard.observe_expiry(second, 100, 100 + INVITE_MAX_AGE_SECS);
        assert!(guard.allow(true, Some(second)), "exact existing expiry boundary remains valid");
        guard.observe_expiry(second, 100, 101 + INVITE_MAX_AGE_SECS);
        assert!(!guard.allow(true, Some(second)), "observed expiry survives a clock correction");
        assert!(guard.presented.is_none());
        assert!(guard.allow(true, Some(third)));
        assert!(!guard.presented_with_neutral(third, 6, false));
        assert!(!guard.presented_with_neutral(third, 7, true));
        assert!(guard.presented_with_neutral(third, 8, false));
        let room = Id::unique((account, ChatTarget::Group(3, 4)));
        guard.bind_session(account, room, room);
        guard.bind_session(account, scope, scope);
        assert!(!guard.allow(true, Some(first)) && !guard.allow(true, Some(second)));
        assert!(guard.allow(true, Some(third)));
        assert!(!guard.presented_with_neutral(third, 9, true));
    }

    #[test]
    fn m24p_same_conversation_expired_replacement_retains_history_not_new_card_focus() {
        let mut state = client::State::default();
        state.phase = client::state::Phase::LoggedIn;
        state.steam_id = 1;
        state.link = client::Link::Online;
        let target = ChatTarget::Friend(2);
        state.chats.get_or_default(2).push(model::ChatMessage {
            friend: 2, from: 2, time: 100, text: "Fixture \u{6d4b}\u{8bd5}".into(),
            invite: Some(GameInvite { app_id: 42, connect: "+connect_lobby 5".into() }),
            group_invite: None, media: vec![],
        });
        let old = invite_id(&state, target).unwrap();
        let first = latest_at(&state, target, Some(101)).unwrap();
        let mut guard = InviteGuard::default();
        let scope = Id::unique((state.steam_id, target));
        guard.bind_session(Id::unique(state.steam_id), scope, scope);
        assert!(guard.allow(true, Some(old)));
        let old_keys = (Id::unique(("main", first)), Id::unique(("secondary", first)));
        guard.focus_keys = Some(old_keys);
        let mut next = state.chats.get(&2).unwrap()[0].clone();
        next.time = 101;
        next.invite.as_mut().unwrap().connect = "+connect_lobby 6".into();
        state.chats.get_or_default(2).push(next);
        let current = invite_id(&state, target).unwrap();
        let second = latest_at(&state, target, Some(102)).unwrap();
        assert_ne!(first, second);
        assert!(guard.allow(true, Some(current)));
        let new_keys = (Id::unique(("main", second)), Id::unique(("secondary", second)));
        let mut bp = BigPicture::default();
        bp.chat_follow = false;
        bp.focus.current = Some(old_keys.1);
        assert!(guard.owns_focus(bp.focus.current));
        assert_ne!(guard.focus_keys, Some(new_keys));
        restore_focus_after_invite(&mut bp, true, None);
        guard.focus_keys = Some(new_keys);
        assert_eq!(bp.focus.current, Some(super::super::chat_history_id()));
        assert!(bp.focus.moved && !guard.owns_focus(bp.focus.current));
        let now = 102 + INVITE_MAX_AGE_SECS;
        assert!(latest_at(&state, target, Some(now)).is_none());
        guard.observe_expiry(current, second.time, now);
        state.chats.get_or_default(2).pop();
        assert!(latest_at(&state, target, Some(102)).is_some(), "synthetic clock rollback exposes old row again");
        assert!(!guard.allow(true, invite_id(&state, target)));
        assert!(!guard.allow(true, Some(current)));
    }

    #[test]
    fn m24p_invite_mixed_text_compact_height_preserves_actions_at_three_scales() {
        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        ui::install_fonts(&ctx);
        let title = "Fixture invitation \u{6e38}\u{623f} e\u{301} \u{0418}\u{0433}\u{0440}\u{0430} ".repeat(24);
        let action = "View game details \u{67e5}\u{770b} \u{0418}\u{0433}\u{0440}\u{0430}";
        let decline = "Decline \u{62d2}\u{7edd}";
        let key = Id::unique("m24p-fixture-invite");
        let mut guard = InviteGuard::default();
        let mut previous_layout = None;
        for (i, scale) in [1.0, 1.42, 1.5].into_iter().enumerate() {
            let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
                let width = 350.0 * scale;
                let tall = Rect::from_min_size(pos2(10.0, 10.0), vec2(width, 600.0 * scale));
                let normal = steam_invite_layout(ui.painter(), tall, scale, &title, action, decline).unwrap();
                assert_eq!(normal.main_text.label.rows.len(), 2);
                let required = tall.bottom() - normal.primary.top() + 52.0 * scale;
                let small = Rect::from_min_size(tall.min, vec2(width, required - 3.0 * scale));
                let fitted = steam_invite_layout(ui.painter(), small, scale, &title, action, decline)
                    .expect("compact preview retains both explicit actions");
                assert_eq!(fitted.main_text.label.rows.len(), 1);
                let (preview, decision) = fitted.main_text.bounds(fitted.primary);
                assert!(small.contains_rect(fitted.primary) && small.contains_rect(fitted.secondary));
                assert!(!fitted.primary.intersect(fitted.secondary).is_positive());
                assert!(!preview.intersect(decision.unwrap()).is_positive());
                assert_eq!(fitted.main_text.action.as_ref().unwrap().job.text, action);
                assert!(!fitted.main_text.action.as_ref().unwrap().elided);
                assert_eq!(fitted.secondary_text.label.job.text, decline);
                assert!(!fitted.secondary_text.label.elided);
                assert!(fitted.primary.top() - small.top() >= 52.0 * scale - 0.01, "frame {i}");
                let layout = invite_action_layout(key, fitted.primary, fitted.secondary);
                assert_ne!(previous_layout, Some(layout));
                let frame = i as u64 * 3 + 1;
                assert!(!guard.presented_with_neutral(layout, frame, false), "old held action cannot cross reflow");
                assert!(!guard.presented_with_neutral(layout, frame + 1, true));
                assert!(guard.presented_with_neutral(layout, frame + 2, false));
                previous_layout = Some(layout);
            });
            textures.finish(&mut out);
        }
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
        g.bind_session(Id::unique(1_u64), scope, scope);
        assert!(g.allow(true, Some(id)));
        g.record(id, InviteDecision::Declined);
        assert!(!g.allow(true, None));
        assert!(!g.allow(true, Some(id)));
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

        guard.bind_session(Id::unique(1_u64), scope, scope);
        assert!(guard.allow(true, Some(inv_a)));
        assert_eq!(guard.decision(inv_a), InviteDecision::Pending);

        // Accept keeps invite visible (returning via Back stays anchored) until dismissed.
        guard.record(inv_a, InviteDecision::Accepted);
        assert!(guard.allow(true, Some(inv_a)));
        assert_eq!(guard.decision(inv_a), InviteDecision::Accepted);

        // Declining hides the invite until a new invite arrives or account switches.
        guard.record(inv_a, InviteDecision::Declined);
        assert!(!guard.allow(true, Some(inv_a)));
        assert!(guard.allow(true, Some(inv_b)));
        assert_eq!(guard.decision(inv_b), InviteDecision::Pending);

        // Dismissing hides inv_b too; switching accounts resets scope cleanly.
        guard.record(inv_b, InviteDecision::Dismissed);
        assert!(!guard.allow(true, Some(inv_b)));
        guard.bind_session(Id::unique(9_u64), other_scope, other_scope);
        assert!(guard.allow(true, Some(inv_b)));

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
            (GameAccess::NonGame, InviteStatus::NonGameStore, InviteTarget::Store(42)),
            (GameAccess::Unknown, InviteStatus::Unknown, InviteTarget::Game(42)),
            (GameAccess::FamilyBlocked, InviteStatus::FamilyBlocked, InviteTarget::Game(42)),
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
            let mut textures = FrameTextures::default();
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
            textures.finish(&mut output);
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

    #[test]
    fn w53_group_manage_offline_result_review_opens_and_closes_without_network() {
        const CHILD: &str = "AURORA_W53_M32G_GROUP_OFFLINE_RESULT_CHILD";
        const DONE: &str = "W53_M32G_GROUP_OFFLINE_RESULT_OK";
        if std::env::var_os(CHILD).is_none() {
            let home = tempfile::tempdir().unwrap();
            let module = module_path!().split_once("::").unwrap().1;
            let test = format!("{module}::w53_group_manage_offline_result_review_opens_and_closes_without_network");
            let mut command = std::process::Command::new(std::env::current_exe().unwrap());
            command
                .args([
                    "--exact",
                    &test,
                    "--nocapture",
                    "--skip",
                    "--demo",
                    "--skip",
                    "--no-local",
                    "--skip",
                    "--no-auto-login",
                ])
                .env(CHILD, "1")
                .env("AURORA_WAYLAND_PROBE", "1")
                .env("RUST_MIN_STACK", "8388608");
            for key in [
                "HOME",
                "USERPROFILE",
                "APPDATA",
                "LOCALAPPDATA",
                "XDG_CONFIG_HOME",
                "XDG_DATA_HOME",
                "XDG_CACHE_HOME",
                "XDG_STATE_HOME",
                "STEAM_ROOT",
            ] {
                command.env(key, home.path());
            }
            let out = command.output().expect("run isolated offline group management receipt test");
            let stdout = String::from_utf8_lossy(&out.stdout);
            assert!(
                out.status.success() && stdout.contains(DONE),
                "isolated offline group management receipt test exited {}: {stdout}\n{}",
                out.status,
                String::from_utf8_lossy(&out.stderr)
            );
            return;
        }

        let _profile = client::store::begin_demo_preview(std::env::args_os())
            .unwrap()
            .expect("isolated demo preview profile");
        store::disable_for_preview().unwrap();

        fn collect_texts(shapes: &[egui::epaint::ClippedShape]) -> Vec<String> {
            fn visit(shape: &egui::Shape, out: &mut Vec<String>) {
                match shape {
                    egui::Shape::Text(text) => out.push(text.galley.job.text.clone()),
                    egui::Shape::Vec(children) => {
                        for child in children {
                            visit(child, out);
                        }
                    }
                    _ => {}
                }
            }
            let mut out = Vec::new();
            for clipped in shapes {
                visit(&clipped.shape, &mut out);
            }
            out
        }

        let ctx = egui::Context::default();
        ctx.options_mut(|o| o.max_passes = 1.try_into().unwrap());
        let mut textures = FrameTextures::default();
        let cc = eframe::CreationContext::_new_kittest(ctx.clone());
        let mut app = crate::app::SteamApp::new(&cc, None);
        assert!(app.demo);
        app.demo = false;
        let (cmd_tx, mut cmd_rx) = tokio::sync::mpsc::unbounded_channel();
        app.client = client::Client::from_sender(cmd_tx);
        app.state = client::State::default();

        let owner: SteamId = 76_561_000_000_000_042;
        let created_gid: u64 = 777;
        app.state.phase = client::state::Phase::LoggedIn;
        app.state.link = client::Link::Online;
        app.state.steam_id = owner;
        app.state.launch_epoch = 9;
        app.state.account = "synthetic".into();
        app.state.chat_groups.insert(created_gid, model::ChatGroup {
            id: created_gid,
            name: "Fixture Group".into(),
            my_rank: 50,
            ..Default::default()
        });

        let login = GroupInviteLogin::from_app(&app).expect("authenticated online session");
        let place = GroupManagePlace::Roster;
        let kind = ManageKind::Create;
        let entry = manage_entry(place, kind);
        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(960.0, 900.0));
        let view = screen;

        let mut bp = BigPicture { active: true, ..Default::default() };
        bp.tab = super::super::Tab::Friends;
        bp.stack.clear();
        bp.page_focus_epoch = 5;

        let make_result_form = |visit: u64, outcome: ManageOutcome| ManageForm {
            kind,
            login,
            place,
            visit,
            name: "Fixture Group".into(),
            selected: vec![],
            picker: Default::default(),
            keyboard: None,
            phase: ManagePhase::Result(
                ManageIntent::Create { name: Some("Fixture Group".into()), friends: vec![] },
                outcome,
            ),
            first: 0,
            armed: None,
            armed_rect: None,
            tap: Default::default(),
            voice_layout: None,
            return_focus: entry,
            status: None,
            refreshed_unknown: false,
        };

        let sample_form = make_result_form(bp.page_focus_epoch, ManageOutcome::Created(created_gid, true));
        let refresh_id = sample_form.key("refresh", 0);
        let open_id = sample_form.key("open", created_gid);
        let cancel_id = sample_form.key("cancel", 0);

        // Seed a closed Result from an earlier visit (visit 4 -> current visit 5)
        // and go offline on the same account/epoch identity.
        let seeded = ManageState {
            form: Some(make_result_form(4, ManageOutcome::Created(created_gid, true))),
            open: false,
            ..Default::default()
        };
        ctx.data_mut(|d| d.insert_temp(manage_key(), seeded));
        app.state.link = client::Link::Offline;
        assert_eq!(GroupInviteLogin::identity_from_app(&app), Some(login));
        assert!(GroupInviteLogin::from_app(&app).is_none());

        let mut now = 1.0;
        let painted_place = std::cell::Cell::new(place);
        let mut run_frame = |bp: &mut BigPicture, app: &mut crate::app::SteamApp, pressed: bool, reconcile: bool| {
            now += 0.02;
            let mut actions = Vec::new();
            let mut info = None;
            let mut out = ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(screen),
                    focused: true,
                    time: Some(now),
                    ..Default::default()
                },
                |ui| {
                    let frame_nr = ui.ctx().cumulative_frame_nr();
                    bp.preferred = None;
                    bp.focus.begin(ui, None, pressed);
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
                        lt: false,
                        rt: false,
                        lb: false,
                        rb: false,
                        start: false,
                        stick_scroll: 0.0,
                    };
                    retire_group_surfaces(bp, ui, &f);
                    let (_, expanded) = group_management(bp, ui, &mut f, painted_place.get(), 24.0, 24.0, 560.0, 1.0, true);
                    let entry_enabled = bp.focus.exists(entry);
                    let refresh_enabled = bp.focus.exists(refresh_id);
                    let open_enabled = bp.focus.exists(open_id);
                    let cancel_enabled = bp.focus.exists(cancel_id);
                    let focus_after = bp.focus.current;
                    let preferred_after = bp.preferred;
                    if reconcile {
                        let first: Vec<Id> = bp.preferred.into_iter().collect();
                        bp.focus.end(&first, entry);
                    }
                    info = Some((
                        frame_nr,
                        expanded,
                        (entry_enabled, refresh_enabled, open_enabled, cancel_enabled),
                        focus_after,
                        preferred_after,
                    ));
                },
            );
            textures.finish(&mut out);
            let texts = collect_texts(&out.shapes);
            let state = ctx.data(|d| d.get_temp::<ManageState>(manage_key())).unwrap_or_default();
            let (frame_nr, expanded, flags, focus_after, preferred_after) = info.unwrap();
            (frame_nr, expanded, flags, focus_after, preferred_after, state, texts)
        };

        // 1. Offline same-identity 'Review previous group request' arms on neutral frame
        //    and opens ManagePhase::Result on explicit confirm.
        bp.focus.current = Some(entry);
        let (_, expanded, (entry_en, _, _, _), _, _, state, texts) =
            run_frame(&mut bp, &mut app, false, true);
        assert!(!expanded);
        assert!(entry_en, "Review previous group request must be enabled offline");
        assert!(!state.open && state.form.is_some());
        assert!(texts.iter().any(|text| text.as_str() == t!("Review previous group request")));

        let (_, expanded, (_, refresh_en, open_en, cancel_en), _, preferred_after, state, _) =
            run_frame(&mut bp, &mut app, true, true);
        assert!(expanded);
        assert!(state.open && state.form.is_some());
        assert!(!refresh_en && !open_en && cancel_en);
        assert_eq!(preferred_after, Some(cancel_id));

        // 2. Open Result persists offline across retire_group_surfaces + group_management,
        //    Refresh groups and Open group stay disabled, and Focus::end lands on Close.
        let (_, expanded, (entry_en, refresh_en, open_en, cancel_en), _, _, state, texts) =
            run_frame(&mut bp, &mut app, false, true);
        assert!(expanded && state.open);
        assert!(!entry_en && !refresh_en && !open_en && cancel_en);
        assert_eq!(bp.focus.current, Some(cancel_id));
        assert!(texts.iter().any(|text| text.as_str() == t!("Group created")));
        assert!(texts.iter().any(|text| text.as_str() == t!("Refresh groups")));
        assert!(texts.iter().any(|text| text.as_str() == t!("Open group")));
        assert!(texts.iter().any(|text| text.as_str() == t!("Close")));

        // Pressing Refresh groups or Open group offline does nothing and sends no commands.
        for blocked in [refresh_id, open_id] {
            bp.focus.current = Some(blocked);
            let _ = run_frame(&mut bp, &mut app, false, false);
            bp.focus.current = Some(blocked);
            let (_, expanded, (_, refresh_en, open_en, _), _, _, state, _) =
                run_frame(&mut bp, &mut app, true, false);
            assert!(expanded && state.open);
            assert!(!refresh_en && !open_en);
            assert_eq!(bp.page(), Page::Tab(super::super::Tab::Friends));
            assert!(cmd_rx.try_recv().is_err());
        }

        // 3. Local Close works offline, clears definitive Created form, and returns focus to return_focus.
        bp.focus.current = Some(cancel_id);
        let (_, expanded, _, _, _, state, _) = run_frame(&mut bp, &mut app, false, false);
        assert!(expanded && state.open);
        let (closed_frame, expanded, _, focus_after, preferred_after, state, _) =
            run_frame(&mut bp, &mut app, true, false);
        assert!(expanded);
        assert!(!state.open && state.form.is_none());
        assert_eq!(focus_after, Some(entry));
        assert_eq!(preferred_after, Some(entry));
        assert!(cmd_rx.try_recv().is_err());

        // 4. Without an existing Result, offline Create group stays disabled and cannot open a new draft.
        bp.focus.current = Some(entry);
        let (_, expanded, (entry_en, _, _, _), _, _, state, _) =
            run_frame(&mut bp, &mut app, false, false);
        assert!(!expanded && !entry_en && !state.open && state.form.is_none());
        let (last_frame, expanded, (entry_en, _, _, _), _, _, state, _) =
            run_frame(&mut bp, &mut app, true, false);
        assert!(!expanded && !entry_en && !state.open && state.form.is_none());

        // 5. Open Unknown Result persists across online -> offline disconnect; local Close keeps
        //    the Unknown receipt for later review; identity change clears state.form.
        assert!(last_frame >= closed_frame);
        let open_unknown = ManageState {
            form: Some(make_result_form(bp.page_focus_epoch, ManageOutcome::Unknown)),
            frame: Some(last_frame),
            open: true,
            ..Default::default()
        };
        app.state.link = client::Link::Online;
        ctx.data_mut(|d| d.insert_temp(manage_key(), open_unknown));
        let (_, expanded, _, _, _, state, _) = run_frame(&mut bp, &mut app, false, false);
        assert!(expanded && state.open);

        // Disconnect while Result is open on the same page/visit -> stays open offline.
        app.state.link = client::Link::Offline;
        bp.focus.current = Some(cancel_id);
        let (_, expanded, (_, refresh_en, open_en, cancel_en), _, _, state, _) =
            run_frame(&mut bp, &mut app, false, false);
        assert!(expanded && state.open);
        assert!(!refresh_en && !open_en && cancel_en);

        // Local Close on Unknown returns focus to form.return_focus and preserves state.form.
        let (_, _, _, focus_after, preferred_after, state, _) =
            run_frame(&mut bp, &mut app, true, false);
        assert!(!state.open && state.form.is_some());
        assert_eq!(focus_after, Some(entry));
        assert_eq!(preferred_after, Some(entry));

        // 6. An uncertain already handed-off invite receipt must survive
        // attempts to open Voice, Create, or another group's editor.
        // The sender is only an in-memory fixture; no invitation is sent.
        app.state.link = client::Link::Online;
        let group_place = GroupManagePlace::Group(created_gid);
        let invite_kind = ManageKind::Invite(created_gid);
        let invite_entry = manage_entry(group_place, invite_kind);
        let voice_entry = manage_entry(group_place, ManageKind::Voice(created_gid));
        assert!(manage_permitted(&app.state, login, ManageKind::Voice(created_gid)));
        assert!(manage_permitted(&app.state, login, ManageKind::Create));
        let intent = ManageIntent::Invite { group: created_gid, friend: owner + 8 };
        let receipt = manage_outcome(&intent, client::GroupReceipt::Unknown("synthetic"));
        let invite_form = ManageForm { kind: invite_kind, place: group_place, return_focus: invite_entry,
            phase: ManagePhase::Result(intent.clone(), receipt),
            ..make_result_form(bp.page_focus_epoch, ManageOutcome::Unknown) };
        ctx.data_mut(|d| d.insert_temp(manage_key(), ManageState {
            form: Some(invite_form), open: false, ..Default::default()
        }));
        painted_place.set(group_place);
        bp.stack = vec![Page::Group(created_gid)];
        bp.page_focus_epoch += 1;
        for pressed in [false, true] {
            bp.focus.current = Some(voice_entry);
            let (_, expanded, _, _, _, state, texts) = run_frame(&mut bp, &mut app, pressed, false);
            assert!(!expanded && !state.open);
            assert!(!bp.focus.exists(voice_entry));
            assert!(bp.focus.exists(invite_entry));
            assert!(texts.iter().any(|text| text.as_str() == t!("Outcome unknown. Recheck groups; do not repeat the write.")));
            assert!(state.existing_result(Some(login), group_place, invite_kind));
            assert!(matches!(&state.form.as_ref().unwrap().phase,
                ManagePhase::Result(saved, ManageOutcome::Unknown) if saved == &intent));
        }
        // The actual roster Create row remains unavailable; another group
        // cannot show the original receipt's details or override its form.
        painted_place.set(place);
        bp.stack.clear();
        bp.page_focus_epoch += 1;
        for pressed in [false, true] {
            bp.focus.current = Some(entry);
            let (_, expanded, (entry_en, _, _, _), _, _, state, texts) = run_frame(&mut bp, &mut app, pressed, false);
            assert!(!expanded && !entry_en && !state.open);
            assert!(state.existing_result(Some(login), group_place, invite_kind));
            assert!(!texts.iter().any(|text| text.as_str() == t!("Review previous group request")));
        }
        let other_gid = created_gid + 1;
        app.state.chat_groups.insert(other_gid, model::ChatGroup { id: other_gid, my_rank: 50, ..Default::default() });
        let other_place = GroupManagePlace::Group(other_gid);
        assert!(manage_permitted(&app.state, login, ManageKind::Voice(other_gid)));
        painted_place.set(other_place);
        bp.stack = vec![Page::Group(other_gid)];
        bp.page_focus_epoch += 1;
        for pressed in [false, true] {
            let other = manage_entry(other_place, ManageKind::Voice(other_gid));
            bp.focus.current = Some(other);
            let (_, expanded, _, _, _, state, texts) = run_frame(&mut bp, &mut app, pressed, false);
            assert!(!expanded && !state.open && !bp.focus.exists(other));
            assert!(state.existing_result(Some(login), group_place, invite_kind));
            assert!(!texts.iter().any(|text| text.as_str() == t!("Review previous group request")));
        }
        // Return to the exact original entry to see the same Unknown receipt,
        // acknowledge only after the existing explicit checked-result gate.
        painted_place.set(group_place);
        bp.stack = vec![Page::Group(created_gid)];
        bp.page_focus_epoch += 1;
        bp.focus.current = Some(invite_entry);
        let (_, expanded, _, _, _, state, _) = run_frame(&mut bp, &mut app, false, false);
        assert!(!expanded && state.existing_result(Some(login),group_place,invite_kind));
        let (_, expanded, _, _, _, state, _) = run_frame(&mut bp, &mut app, true, false);
        assert!(expanded && state.open);
        let mut checked = state;
        let form = checked.form.as_mut().unwrap();
        let ack = form.key("ack-unknown", 0);
        bp.focus.current = Some(ack);
        let (_, _, _, _, _, state, _) = run_frame(&mut bp, &mut app, false, false);
        assert!(state.open && !bp.focus.exists(ack));
        checked = state;
        // Seed only the existing explicit local checked-result state; no
        // transport refresh or invitation is issued by this fixture.
        checked.form.as_mut().unwrap().refreshed_unknown = true;
        ctx.data_mut(|d| d.insert_temp(manage_key(), checked));
        bp.focus.current = Some(ack);
        let _ = run_frame(&mut bp, &mut app, false, false);
        bp.focus.current = Some(ack);
        let (_, _, _, _, _, state, _) = run_frame(&mut bp, &mut app, true, false);
        assert!(!state.open && state.form.is_none());
        assert!(cmd_rx.try_recv().is_err());
        // With no unresolved receipt, a fresh permitted editor can open.
        painted_place.set(place);
        bp.stack.clear();
        bp.page_focus_epoch += 1;
        bp.focus.current = Some(entry);
        let _ = run_frame(&mut bp, &mut app, false, false);
        let (_, expanded, _, _, _, state, _) = run_frame(&mut bp, &mut app, true, false);
        assert!(expanded && matches!(state.form.as_ref().map(|f| &f.phase), Some(ManagePhase::Edit)));
        let draft_cancel = state.form.as_ref().unwrap().key("cancel", 0);
        bp.focus.current = Some(draft_cancel);
        let _ = run_frame(&mut bp, &mut app, false, false);
        let (_, _, _, _, _, state, _) = run_frame(&mut bp, &mut app, true, false);
        assert!(!state.open && state.form.is_none());
        assert!(cmd_rx.try_recv().is_err());
        // Preserve the previous identity-retirement regression with the
        // original exact roster receipt and offline same identity.
        let last_frame = ctx.cumulative_frame_nr();
        ctx.data_mut(|d| d.insert_temp(manage_key(), ManageState {
            form: Some(make_result_form(bp.page_focus_epoch, ManageOutcome::Unknown)),
            frame: Some(last_frame), open: false, ..Default::default()
        }));
        app.state.link = client::Link::Offline;

        // Identity mismatch (launch_epoch bump) clears closed state.form offline.
        app.state.launch_epoch += 1;
        let (epoch_frame, expanded, (entry_en, _, _, _), _, _, state, texts) =
            run_frame(&mut bp, &mut app, false, false);
        assert!(!expanded && !entry_en && !state.open && state.form.is_none());
        assert!(!texts.iter().any(|text| text.as_str() == t!("Review previous group request")));

        // Identity mismatch (account switch) clears open Result via retire_group_surfaces.
        app.state.launch_epoch = login.epoch;
        let open_for_switch = ManageState {
            form: Some(make_result_form(bp.page_focus_epoch, ManageOutcome::Unknown)),
            frame: Some(epoch_frame),
            open: true,
            ..Default::default()
        };
        ctx.data_mut(|d| d.insert_temp(manage_key(), open_for_switch));
        app.state.steam_id = owner + 1;
        let (_, expanded, _, _, _, state, _) = run_frame(&mut bp, &mut app, false, false);
        assert!(!expanded && !state.open && state.form.is_none());
        assert!(cmd_rx.try_recv().is_err());

        println!("{DONE}");
    }

    #[test]
    fn m55q_batched_invitations_keep_exact_selection_after_independent_retirement() {
        let mut state = client::State::default();
        state.phase = client::state::Phase::LoggedIn;
        state.link = client::Link::Online;
        state.steam_id = 1;
        state.launch_epoch = 7;
        state.account = "synthetic".into();
        let login = GroupInviteLogin { owner: 1, login: 11, epoch: 7 };
        let direct = |peer, time, app| model::ChatMessage {
            friend: peer, from: peer, time, text: String::new(),
            invite: Some(GameInvite { app_id: app, connect: String::new() }),
            group_invite: None, media: vec![],
        };
        let notice = |id, peer, time, app| model::Notification {
            id, kind: 13, time, from: Some(peer), app_id: Some(app), ..Default::default()
        };
        let a = ChatTarget::Friend(2);
        let b = ChatTarget::Friend(8);
        let c = ChatTarget::Group(3, 4);
        state.chats.get_or_default(2).push(direct(2, 100, 42));
        state.chats.get_or_default(8).push(direct(8, 100, 42));
        state.chat_groups.insert(3, model::ChatGroup { id: 3,
            rooms: vec![model::ChatRoomChannel { id: 4, ..Default::default() }], ..Default::default() });
        state.group_messages.get_or_default((3, 4)).push(model::GroupMessage {
            group_id: 3, chat_id: 4, from: 9, text: String::new(), time: 101, ordinal: 1,
            invite: Some(GameInvite { app_id: 42, connect: String::new() }),
            group_invite: None, deleted: false, server_msg: None,
            reactions: vec![], mentioned_me: false, media: vec![],
        });
        let na = notice(11, 2, 100, 42);
        let nb = notice(12, 8, 100, 42);
        let nc = notice(13, 9, 101, 42);
        let mut availability = GroupGameInviteAvailability::default();
        let mut guard = InviteGuard::default();
        let account = Id::unique(("bp-chat-invite-owner", login.owner));
        let scope = |t| Id::unique((login.owner, t));
        let login_scope = invite_login_scope(login.owner, login.login, login.epoch);
        guard.bind_session(account, scope(a), login_scope);
        let ca = qam_invite_at(&state, login, a, 101, &guard).unwrap();
        let cb = qam_invite_at(&state, login, b, 101, &guard).unwrap();
        let cc = qam_group_invite_at(&state, login, c, 101, &guard, &mut availability).unwrap();
        let aid = invite_id(&state, a).unwrap();
        let bid = invite_id(&state, b).unwrap();
        let cid = invite_id(&state, c).unwrap();
        assert_ne!(ca.identity, cb.identity);
        assert_ne!(cc.identity, cb.identity);
        let resolve = |state: &client::State, ns: &[&model::Notification], cards: &[QamIncomingInvite], n: &model::Notification| {
            QamInviteNoticeIndex::new(state, ns.iter().copied()).resolve(n, cards)
        };
        // A batched index, not the single-notice test helper. Cards arrive in a different order.
        let order = [&nb, &nc, &na];
        assert_eq!(resolve(&state, &order, &[cc, cb, ca], &na), QamInviteNotice::Card(ca));
        assert_eq!(resolve(&state, &order, &[ca, cc, cb], &nb), QamInviteNotice::Card(cb));
        assert_eq!(resolve(&state, &order, &[cb, ca, cc], &nc), QamInviteNotice::Card(cc));

        // A first press establishes only A's presentation. The selection is replaced
        // before release, so B cannot borrow the prior frame, even at the identical box.
        assert!(guard.allow(true, Some(aid)));
        assert!(!guard.presented_with_neutral(aid, 1, true));
        assert!(guard.presented_with_neutral(aid, 2, false));
        guard.record(aid, InviteDecision::Declined);
        assert!(qam_invite_at(&state, login, a, 101, &guard).is_none());
        guard.bind_session(account, scope(b), login_scope);
        assert!(guard.allow(true, Some(bid)));
        assert!(!guard.presented_with_neutral(bid, 3, false));
        assert_eq!(guard.decision(bid), InviteDecision::Pending);
        assert!(!guard.presented_with_neutral(bid, 4, true));
        assert!(guard.presented_with_neutral(bid, 5, false));

        // Exact group row gets withdrawn while B is still presented.
        availability.respond(login, c, cid);
        state.group_messages.get_or_default((3, 4))[0].deleted = true;
        assert!(qam_group_invite_at(&state, login, c, 101, &guard, &mut availability).is_none());
        assert_eq!(resolve(&state, &order, &[cb], &nc), QamInviteNotice::Uncertain);
        assert_eq!(resolve(&state, &order, &[cb], &na), QamInviteNotice::Uncertain);
        assert_eq!(resolve(&state, &order, &[cb], &nb), QamInviteNotice::Card(cb));

        // The fresh A event is distinct even though the same game was invited.
        state.chats.get_or_default(2).push(direct(2, 102, 42));
        let nd = notice(14, 2, 102, 42);
        let cd = qam_invite_at(&state, login, a, 102, &guard).unwrap();
        let did = invite_id(&state, a).unwrap();
        assert_ne!(ca.identity, cd.identity);
        let order2 = [&nc, &nd, &na, &nb];
        assert_eq!(resolve(&state, &order2, &[cd, cb], &na), QamInviteNotice::Uncertain);
        assert_eq!(resolve(&state, &order2, &[cd, cb], &nd), QamInviteNotice::Card(cd));
        guard.observe_expiry(bid, 100, 101 + INVITE_MAX_AGE_SECS);
        assert!(qam_invite_at(&state, login, b, 100 + INVITE_MAX_AGE_SECS, &guard).is_none(),
            "observed expiry survives a clock correction");
        guard.bind_session(account, scope(a), login_scope);
        assert!(guard.allow(true, Some(did)));
        assert!(!guard.presented_with_neutral(did, 6, false));
        assert_eq!(guard.decision(aid), InviteDecision::Declined);
        assert_eq!(guard.decision(did), InviteDecision::Pending);

        // Physical events on a shared slot: an old release after the slot
        // changes from B to D cannot operate D, whose fresh contact can release.
        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        let rect = Rect::from_min_size(pos2(12.0, 30.0), vec2(180.0, 94.0));
        let point = rect.center();
        let mut tap = super::super::chat_emoticons::VisibleTap::default();
        for (id, phase, expected) in [
            (cb.identity, Some(egui::TouchPhase::Start), None),
            (cd.identity, Some(egui::TouchPhase::End), None),
            (cd.identity, None, None),
            (cd.identity, Some(egui::TouchPhase::Start), None),
            (cd.identity, Some(egui::TouchPhase::End), Some(cd.identity)),
        ] {
            let events = phase.into_iter().map(|phase| egui::Event::Touch {
                device_id: egui::TouchDeviceId(1), id: egui::TouchId(5),
                phase, pos: point, force: None,
            }).collect();
            let mut released = None;
            let mut out = ctx.run_ui(egui::RawInput { events, ..Default::default() }, |ui| {
                released = tap.release(ui, &[(id, rect)]);
            });
            textures.finish(&mut out);
            assert_eq!(released, expected);
        }
    }
}
