//! Shared Group Chat UI: group list section, channel bar, message feed with
//! reactions/mentions/invites, member sidebar, and group management dialogs.
//! Reused across Community, the undocked Friends & Chat window, and the overlay.

use super::chat_image_picker::{
    AttachmentSurface, ImagePicker, LocalImageReview, PickerOutcome, clear_review_error, image_draft,
    observe_attachment_surface, replace_image_draft,
};
use super::community::{AttachmentChoice, AttachmentReview, Sender, attachment_menu_choice, attachment_offline_reason, attachment_review, chat_message_continuation, chat_message_group, format_time, game_invite_card};
use client::{ChatAttachment, ChatRecipient, Command, State};
use client::chat_delivery::{Receipt as SendReceipt, Status as SendStatus, Target as SendTarget};
use egui::{Align, Align2, Color32, CornerRadius, Key, Layout, Margin, Rect, Sense, Stroke, Ui, pos2, vec2};
use extensions::Action;
use i18n::t;
use model::{
    ChatGroup, ChatGroupMember, ChatRoomId, GroupChatId, GroupInviteRef, GroupMessage, GroupServerMessage, Persona, PersonaState, SteamId, art,
    account_to_steam_id, steam_id_to_account,
};
use std::collections::{HashMap, HashSet};
use ui::widgets::EditMenu;
use ui::{Theme, icons, widgets as w};

const QUICK_REACTIONS: &[&str] = &["👍", "❤️", "😂", "😮", "🎉", "🔥"];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChatTarget {
    Friend(SteamId),
    Group(GroupChatId),
}

/// Local, explicit notification edit; readback is never itself a write intent.
#[derive(Clone, Debug)]
pub struct GroupMuteDraft {
    observed: bool,
    checked: bool,
    intent: Option<bool>,
    needs_review: bool,
}

impl GroupMuteDraft {
    fn new(live: bool) -> Self {
        Self { observed: live, checked: live, intent: None, needs_review: false }
    }

    /// A changed readback retires the old intent, even if it reached the desired
    /// value. A later inverse readback must not revive that old edit.
    fn observe(&mut self, live: bool, eligible: bool) -> bool {
        let changed = self.observed != live;
        if changed || !eligible {
            if self.intent.take().is_some() {
                self.needs_review = true;
            }
            self.observed = live;
            self.checked = live;
        }
        changed
    }

    fn edit(&mut self, checked: bool) {
        if !self.needs_review {
            self.checked = checked;
            self.intent = (checked != self.observed).then_some(checked);
        }
    }

    fn review(&mut self) {
        // Only dismiss the notice; the user must make a fresh checkbox edit.
        self.needs_review = false;
    }

    fn take_command(&mut self, group_id: GroupChatId, live: bool, eligible: bool) -> Result<Option<Command>, ()> {
        self.observe(live, eligible);
        if !eligible || self.needs_review {
            return Err(());
        }
        Ok(self.intent.take().filter(|wanted| *wanted != live).map(|unread_muted|
            Command::SetGroupNotificationPrefs {
                group_id,
                unread_muted,
                // This dialog changes only unread mute; do not send a second
                // preference derived from a cached desktop-level readback.
                desktop_level: None,
            }))
    }
}

#[derive(Clone)]
pub enum GroupModal {
    CreateGroup { name: String, filter: String, selected: HashSet<SteamId> },
    JoinByLink { input: String },
    InviteFriends { group_id: GroupChatId, chat_id: Option<ChatRoomId>, filter: String },
    GroupSettings { group_id: GroupChatId, name: String, tagline: String, mute: GroupMuteDraft, links_requested: bool, bans_requested: bool },
    CreateChannel { group_id: GroupChatId, name: String, allow_voice: bool },
    RenameChannel { group_id: GroupChatId, chat_id: ChatRoomId, name: String },
    ConfirmLeave { group_id: GroupChatId, name: String },
    ConfirmKick { group_id: GroupChatId, steam_id: SteamId, name: String },
    ConfirmBan { group_id: GroupChatId, steam_id: SteamId, name: String },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum GroupSendFeedback {
    Offline,
    Reconnecting,
    Rejected,
    Unconfirmed,
}

impl GroupSendFeedback {
    fn label(self) -> &'static str {
        match self {
            Self::Offline => t!("You're offline"),
            Self::Reconnecting => t!("Reconnecting…"),
            Self::Rejected => t!("Not sent"),
            Self::Unconfirmed => t!("Message unconfirmed"),
        }
    }
}

fn check_group_send(
    state: &State,
    can_chat: bool,
    is_text_channel: bool,
    text: &str,
) -> Result<(), Option<GroupSendFeedback>> {
    if !can_chat || !is_text_channel || text.trim().is_empty() {
        return Err(None);
    }
    if !group_online(state) {
        return Err(Some(if matches!(state.link, client::Link::Reconnecting { .. }) {
            GroupSendFeedback::Reconnecting
        } else {
            GroupSendFeedback::Offline
        }));
    }
    Ok(())
}

/// The current painted group conversation, not merely the room number.
/// The generation also retires a same-room visit after leaving the view.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct AttachmentScope {
    owner: SteamId,
    login: u64,
    group: GroupChatId,
    room: ChatRoomId,
    viewport: egui::ViewportId,
}

impl AttachmentScope {
    fn current(state: &State, group: GroupChatId, room: ChatRoomId, viewport: egui::ViewportId) -> Option<Self> {
        (state.steam_id != 0 && state.launch_epoch != 0 && group != 0 && room != 0)
            .then_some(Self { owner: state.steam_id, login: state.launch_epoch, group, room, viewport })
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct AttachmentVisit {
    scope: AttachmentScope,
    generation: u64,
}

// egui stores the Debug form of the salt in debug builds. Keep the full
// visit in Hash/Eq, but do not expose any conversation identifiers.
impl std::fmt::Debug for AttachmentVisit {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("AttachmentVisit(REDACTED)")
    }
}

enum AttachmentStage {
    Picker(ImagePicker),
    Preview { attachment: ChatAttachment, selected_frame: u64 },
}

#[derive(Default)]
struct GroupAttachments {
    visit: Option<AttachmentVisit>,
    frame: Option<u64>,
    generation: u64,
    stage: Option<AttachmentStage>,
    image_review: Option<LocalImageReview>,
    menu_frame: Option<u64>,
}

impl GroupAttachments {
    fn observe(&mut self, scope: Option<AttachmentScope>, frame: u64) -> bool {
        let continuous = self.frame.is_some_and(|old| old == frame || old.checked_add(1) == Some(frame));
        let retained = continuous && self.visit.map(|visit| visit.scope) == scope && scope.is_some();
        if !retained {
            self.stage = None;
            self.image_review = None;
            self.menu_frame = None;
            self.visit = None;
            if let Some(scope) = scope && let Some(generation) = self.generation.checked_add(1) {
                self.generation = generation;
                self.visit = Some(AttachmentVisit { scope, generation });
            }
        }
        self.frame = Some(frame);
        retained
    }

    fn current(&self, visit: AttachmentVisit, frame: u64) -> bool {
        self.visit == Some(visit) && self.frame == Some(frame)
    }

    fn opened(&self) -> bool { self.stage.is_some() }

    /// File dialogs/pickers only stage a local candidate. Even a synchronous
    /// dialog's delayed result must not acquire authority for a later visit.
    fn stage_preview(&mut self, visit: AttachmentVisit, frame: u64, attachment: ChatAttachment) -> bool {
        if !self.current(visit, frame) { return false; }
        self.image_review = None;
        self.stage = Some(AttachmentStage::Preview { attachment, selected_frame: frame });
        true
    }

    fn stage_attachment(&mut self, ctx: &egui::Context, visit: AttachmentVisit, frame: u64,
        attachment: ChatAttachment,
    ) {
        let path = match &attachment {
            ChatAttachment::Image(path) => Some(path.clone()),
            _ => None,
        };
        if self.stage_preview(visit, frame, attachment) && let Some(path) = path {
            self.image_review = Some(LocalImageReview::stage(ctx, visit.scope.owner, visit.scope.login,
                ChatRecipient::Group { group_id: visit.scope.group, chat_id: visit.scope.room }, path));
        }
    }

    fn confirm(
        &mut self, visit: AttachmentVisit, frame: u64,
        online: bool, send: bool, dismiss: bool,
    ) -> Option<ChatAttachment> {
        if !self.current(visit, frame) { return None; }
        if dismiss {
            self.image_review = None;
            self.stage = None;
            return None;
        }
        // Keep the candidate for a new explicit confirmation after reconnect
        // within this same login/visit. Never use the selection frame as a send.
        if !send || !online { return None; }
        if matches!(&self.stage, Some(AttachmentStage::Preview { selected_frame, .. }) if frame > *selected_frame)
            && let Some(AttachmentStage::Preview { attachment, .. }) = self.stage.take()
        {
            self.image_review = None;
            return Some(attachment);
        }
        None
    }

    /// Own the picker and confirmation within this visit; only a local image
    /// path may survive separately, with no authority to send on return.
    fn show(&mut self, ui: &mut Ui, t: &Theme, scope: Option<AttachmentScope>, offline: Option<&'static str>, in_overlay: bool) -> Option<ChatAttachment> {
        let frame = ui.ctx().cumulative_frame_nr();
        let Some(visit) = self.visit.filter(|v| Some(v.scope) == scope && self.current(*v, frame)) else {
            ui.add_enabled_ui(false, |ui| {
                w::icon_button(ui, t, icons::PAPERCLIP, t!("Attachments"), false, 0)
            }).inner.on_hover_text(t!("Chat unavailable"));
            return None;
        };
        let id = ui.scope_id().with(("group-attachment", visit));
        let recipient = ChatRecipient::Group { group_id: visit.scope.group, chat_id: visit.scope.room };
        let (owner, login) = (visit.scope.owner, visit.scope.login);
        if self.opened() {
            ui.add_enabled_ui(false, |ui| w::icon_button(ui, t, icons::PAPERCLIP, t!("Attachments"), false, 0));
        }
        if matches!(&self.stage, Some(AttachmentStage::Picker(_))) {
            let Some(AttachmentStage::Picker(picker)) = self.stage.take() else { return None };
            match picker.draw(ui, t, id.with("picker")) {
                PickerOutcome::Pending(picker) => self.stage = Some(AttachmentStage::Picker(picker)),
                PickerOutcome::Picked(path) => {
                    self.stage_attachment(ui.ctx(), visit, frame, ChatAttachment::Image(path));
                    ui.ctx().request_repaint();
                }
                PickerOutcome::Canceled => {
                    ui.ctx().request_repaint();
                }
            }
            return None;
        }
        if let Some(AttachmentStage::Preview { attachment, selected_frame }) = &self.stage {
            let enabled = offline.is_none() && frame > *selected_frame;
            if let ChatAttachment::Image(path) = attachment {
                let current = self.image_review.as_ref().is_some_and(|image|
                    image.matches(ui.ctx(), owner, login, recipient, path));
                if !current {
                    self.image_review = Some(LocalImageReview::stage(ui.ctx(), owner, login, recipient, path.clone()));
                }
            } else {
                self.image_review = None;
            }
            let review = attachment_review(ui, t, id.with(("preview", *selected_frame)),
                attachment, self.image_review.as_mut(), enabled, offline);
            if review == AttachmentReview::PickAgain {
                self.image_review = None;
                self.stage = Some(AttachmentStage::Picker(ImagePicker::new()));
                ui.ctx().request_repaint();
                return None;
            }
            if matches!(review, AttachmentReview::Cancel | AttachmentReview::Submit) {
                ui.ctx().request_repaint();
            }
            return self.confirm(visit, frame, enabled, review == AttachmentReview::Submit, review == AttachmentReview::Cancel);
        }
        let pending_image = image_draft(ui.ctx(), owner, login, recipient);
        if let Some(choice) = attachment_menu_choice(ui, t, in_overlay, pending_image) {
            self.menu_frame = Some(frame);
            match choice {
                AttachmentChoice::Picker => self.stage = Some(AttachmentStage::Picker(ImagePicker::new())),
                AttachmentChoice::Preview(attachment) => {
                    self.stage_attachment(ui.ctx(), visit, frame, attachment);
                }
                AttachmentChoice::RemoveDraft => replace_image_draft(ui.ctx(), owner, login, recipient, None),
                AttachmentChoice::Canceled => {}
            }
            ui.ctx().request_repaint();
        }
        None
    }
}

type GroupRoom = (GroupChatId, ChatRoomId);
type ConfirmedRow = (u64, u32);

#[derive(Clone, Copy)]
struct ReadingAnchor {
    row: ConfirmedRow,
    y: f32,
    offset: f32,
    awaiting_history: bool,
}

impl ReadingAnchor {
    fn correction(self, row: ConfirmedRow, y: f32, offset: f32) -> Option<f32> {
        let delta = self.y - y;
        (self.row == row && (self.awaiting_history || (self.offset - offset).abs() <= 0.5)
            && delta.is_finite() && delta.abs() > 0.5).then_some(delta)
    }
}

#[derive(Clone, Copy)]
struct DesktopPrependAnchor {
    before: (u32, u32),
    previous: Option<u64>,
    row: (u64, u32, SteamId),
    inset: f32,
    requested: std::time::Instant,
}
impl DesktopPrependAnchor {
    fn delta(self, row: (u64, u32, SteamId), next_inset: f32) -> Option<f32> {
        (self.row == row && self.inset.is_finite() && next_inset.is_finite())
            .then_some(self.inset - next_inset)
    }
}


// Explicit pagination owns its scroll correction; a generic reading anchor
// cannot move the feed while that request is pending or being settled.
fn desktop_group_history_delta(
    restore: Option<DesktopPrependAnchor>, reading: Option<ReadingAnchor>,
    prepend_owns_frame: bool, row: (u64, u32, SteamId), y: f32, offset: f32,
) -> Option<(f32, bool)> {
    if let Some(anchor) = restore {
        return anchor.delta(row, y).map(|delta| (delta, true));
    }
    if prepend_owns_frame {
        return None;
    }
    reading.and_then(|anchor| anchor.correction((row.0, row.1), y, offset))
        .map(|delta| (delta, false))
}
pub struct GroupUiState {
    pub chat_id: Option<ChatRoomId>,
    notice_receipt: Option<crate::app::VisibleChatReceipt>,
    // Last actual painted visit, independent of the history fetch cache.
    history_visit: Option<(Option<(GroupChatId, ChatRoomId)>, u64)>,
    view_owner: Option<SteamId>,
    view_login: Option<u64>,
    input: super::community::ChatInputs<(GroupChatId, ChatRoomId)>,
    attachments: GroupAttachments,
    pub show_members: bool,
    pub member_filter: String,
    loaded_groups: HashMap<GroupChatId, std::time::Instant>,
    pub loaded_channels: HashMap<(GroupChatId, ChatRoomId), std::time::Instant>,
    // Immediate input latch until an actor receipt for the same cursor arrives.
    history_dispatches: HashMap<Option<(u32, u32)>, (std::time::Instant, Option<u64>)>,
    history_prepend: Option<DesktopPrependAnchor>,
    pub modal: Option<GroupModal>,
    member_scope: Option<(SteamId, GroupChatId)>,
    last_search: Option<String>,
    reading_anchors: HashMap<super::chat_render::GroupPreviewScope, ReadingAnchor>,
    feed_online: bool,
    send_pending: HashMap<GroupRoom, SendReceipt>,
    send_feedback: HashMap<GroupRoom, GroupSendFeedback>,
}

impl Default for GroupUiState {
    fn default() -> Self {
        Self {
            chat_id: None,
            notice_receipt: None,
            history_visit: None,
            view_owner: None,
            view_login: None,
            input: Default::default(),
            attachments: GroupAttachments::default(),
            show_members: true,
            member_filter: String::new(),
            loaded_groups: HashMap::new(),
            loaded_channels: HashMap::new(),
            history_dispatches: HashMap::new(),
            history_prepend: None,
            modal: None,
            member_scope: None,
            last_search: None,
            reading_anchors: HashMap::new(),
            feed_online: false,
            send_pending: HashMap::new(),
            send_feedback: HashMap::new(),
        }
    }
}

impl GroupUiState {
    pub(crate) fn retire_notice(&mut self) { self.notice_receipt = None; }

    pub(crate) fn finish_notice_paint(&mut self, ctx: &egui::Context) {
        if self.modal.is_some() || self.attachments.opened()
            || self.notice_receipt.is_some_and(|r| !r.uncovered(ctx)) {
            self.retire_notice();
        }
    }

    pub(crate) fn notice_visible(&mut self, state: &State, ctx: &egui::Context,
        group: GroupChatId, requested: crate::app::VisibleChatTarget,
        viewport: egui::ViewportId, visit: u64, clear: bool) -> bool {
        let actual = self.chat_id.map(|room| crate::app::VisibleChatTarget::Group(group, room));
        let valid = clear && self.modal.is_none() && !self.attachments.opened()
            && actual.is_some_and(|actual| self.notice_receipt.is_some_and(|r|
                r.current(state, actual, ctx, viewport, visit)));
        if !valid { self.retire_notice(); }
        valid && actual == Some(requested)
    }

    fn bind_view_owner(&mut self, owner: SteamId) {
        if self.view_owner.is_some_and(|old| old != owner) {
            // A pending invite or draft must not survive logout/account replacement.
            // A reconnect with the same owner, however, keeps the unsent text.
            *self = Self::default();
        }
        self.view_owner = Some(owner);
    }

    fn bind_view(&mut self, state: &State) {
        // A new login under the same account is a new authority too.
        // Only a reconnect that retains the epoch may keep its draft.
        if self.view_login.is_some_and(|old| old != state.launch_epoch) {
            *self = Self::default();
        }
        self.bind_view_owner(state.steam_id);
        self.view_login = Some(state.launch_epoch);
        let online = group_online(state);
        if self.feed_online && !online {
            // Re-fetch the recent page on reconnection, even when a readable
            // cache survives. Neither its anchor nor the unsent text is reset.
            self.loaded_channels.clear();
            for receipt in self.send_pending.values() {
                receipt.disconnect();
            }
        }
        self.feed_online = online;
    }

    fn observe_history_view(&mut self, state: &State, room: Option<(GroupChatId, ChatRoomId)>, frame: u64) {
        if let Some(revisit) = self.history_transition(room, frame) {
            self.history_dispatches.clear();
            self.history_prepend = None;
            client::chat_groups::observe_history_navigation(state.steam_id, state.launch_epoch, room, revisit);
        }
    }

    fn history_transition(&mut self, room: Option<(GroupChatId, ChatRoomId)>, frame: u64) -> Option<bool> {
        let prior = self.history_visit.replace((room, frame));
        let gap = prior.is_some_and(|(_, last)| last != frame && last.checked_add(1) != Some(frame));
        (gap || prior.map(|(target, _)| target) != Some(room)).then_some(gap)
    }

    fn history_pending(&mut self, state: &State, channel: (GroupChatId, ChatRoomId),
        before: Option<(u32, u32)>) -> bool {
        use client::GroupHistoryStatus::Loading;
        let status = state.group_history_status(channel.0, channel.1, before);
        let revision = status.map(|(revision, _)| revision);
        if let Some((at, previous)) = self.history_dispatches.get(&before).copied() {
            if revision != previous || at.elapsed() >= std::time::Duration::from_secs(15) {
                self.history_dispatches.remove(&before);
            } else if group_online(state) {
                return true;
            }
        }
        status.is_some_and(|(_, stage)| stage == Loading)
    }

    fn request_history(&mut self, state: &State, client: &impl Sender,
        channel: (GroupChatId, ChatRoomId), before: Option<(u32, u32)>) -> bool {
        if !group_online(state) || self.chat_id != Some(channel.1)
            || self.history_pending(state, channel, before) { return false; }
        let command = if let Some(before) = before {
            state.older_group_history(channel.0, channel.1, before)
        } else {
            Some(Command::LoadGroupHistory { group_id: channel.0, chat_id: channel.1, before: None })
        };
        if let Some(command) = command {
            let now = std::time::Instant::now();
            let revision = state.group_history_status(channel.0, channel.1, before).map(|(r, _)| r);
            self.history_dispatches.insert(before, (now, revision));
            if before.is_none() { self.loaded_channels.insert(channel, now); }
            client.send(command);
            return true;
        }
        false
    }

    fn bind_member_filter(&mut self, owner: SteamId, group: GroupChatId) {
        if self.member_scope != Some((owner, group)) {
            self.member_scope = Some((owner, group));
            self.member_filter.clear();
            self.last_search = None;
        }
    }

    pub fn open_create(&mut self) {
        self.modal = Some(GroupModal::CreateGroup { name: String::new(), filter: String::new(), selected: HashSet::new() });
    }

    pub fn open_join_link(&mut self) {
        self.modal = Some(GroupModal::JoinByLink { input: String::new() });
    }

    pub fn open_settings(&mut self, g: &ChatGroup) {
        self.modal = Some(GroupModal::GroupSettings {
            group_id: g.id,
            name: g.name.clone(),
            tagline: g.tagline.clone(),
            mute: GroupMuteDraft::new(g.unread_muted),
            links_requested: false,
            bans_requested: false,
        });
    }
}

/// Status text only: voice information has no join, launch or send action.
pub(crate) fn voice_summary(group: &ChatGroup) -> Option<String> {
    (group.active_voice_member_count != 0 || group.rooms.iter().any(|ch| ch.voice_allowed))
        .then(|| format!("{} · {} · {}", t!("Voice channel"),
            t!("{n} in voice", n = group.active_voice_member_count), t!("Read-only")))
}

fn unique_room(group: &ChatGroup, room: ChatRoomId) -> Option<&model::ChatRoomChannel> {
    if room == 0 { return None; }
    let mut matching = group.rooms.iter().filter(|r| r.id == room);
    let first = matching.next()?;
    matching.next().is_none().then_some(first)
}

fn selected_text_room(group: &ChatGroup, requested: Option<ChatRoomId>) -> Option<ChatRoomId> {
    requested.into_iter().chain([group.default_chat_id]).chain(group.rooms.iter().map(|r| r.id))
        .find(|id| unique_room(group, *id).is_some_and(|c| !c.voice_allowed))
}

fn session_ready(state: &State) -> bool {
    state.launch_epoch != 0 && crate::offline_ui::session_owner(state) == Some(state.steam_id)
        && state.steam_id != 0
}

fn current_group(state: &State, id: GroupChatId) -> Option<&ChatGroup> {
    state.chat_groups.get(&id).filter(|g| session_ready(state) && id != 0 && g.id == id && g.my_rank != 99)
}

fn group_permissions(state: &State, group: &ChatGroup) -> model::ChatRoleActions {
    // Rank 99 is explicitly denied by the real invite authority; it is
    // not an owner rank. The current room model has no separate private ACL.
    if !session_ready(state) || group.id == 0 || group.my_rank == 99 {
        return model::ChatRoleActions::default();
    }
    group.effective_permissions(steam_id_to_account(state.steam_id))
}

// Revalidate the exact live text-room membership and history permission at
// notification consumption, without changing any existing permission/read gate.
pub(crate) fn visible_text_history(state: &State, group: GroupChatId, room: ChatRoomId) -> bool {
    group_online(state) && current_group(state, group).is_some_and(|g|
        unique_room(g, room).is_some_and(|r| !r.voice_allowed) && group_permissions(state, g).can_view_history)
}

fn widget_scope(ui: &Ui, state: &State, group: GroupChatId, room: ChatRoomId) -> super::chat_render::GroupPreviewScope {
    super::chat_render::GroupPreviewScope {
        owner: state.steam_id, login: state.launch_epoch, group, room, viewport: ui.ctx().viewport_id(),
    }
}

#[derive(Clone, Hash, PartialEq, Eq)]
struct MessageWidgetKey {
    from: SteamId,
    time: u64,
    ordinal: u32,
    text: u64,
    media: Vec<(u8, u64, Option<u64>, bool)>,
    game_invite: Option<(model::AppId, u64)>,
    group_invite: Option<u64>,
}
impl std::fmt::Debug for MessageWidgetKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("MessageWidgetKey(REDACTED)")
    }
}

fn message_widget_id(parent: egui::Id, m: &GroupMessage) -> egui::Id {
    use super::chat_render::invite_tag;
    let key = MessageWidgetKey {
        from: m.from, time: m.time, ordinal: m.ordinal, text: invite_tag(&m.text),
        media: m.media.iter().map(|v| (v.kind as u8, invite_tag(&v.url),
            v.label.as_deref().map(invite_tag), v.trusted)).collect(),
        game_invite: m.invite.as_ref().map(|i| (i.app_id, invite_tag(&i.connect))),
        group_invite: m.group_invite.as_ref().map(|i| invite_tag(&i.key())),
    };
    parent.with(key)
}

fn same_message_group(previous: Option<(SteamId, u64)>, m: &GroupMessage) -> bool {
    previous.is_some_and(|(from, time)| from == m.from
        && m.time.checked_sub(time).is_some_and(|gap| gap <= 300))
}

/// Group avatar or colored initials square.
pub fn group_avatar(ui: &mut Ui, t: &Theme, g: &ChatGroup, name: &str, size: f32) {
    let (rect, _) = ui.allocate_exact_size(egui::Vec2::splat(size), Sense::hover());
    let radius = CornerRadius::same((size * 0.22).round() as u8);
    if let Some(url) = &g.avatar_url {
        if w::paint_cover(ui, rect, url, radius) {
            return;
        }
    }
    ui.painter().rect_filled(rect, radius, w::mix(t.raised, t.accent, 0.25));
    let initials: String = name
        .split_whitespace()
        .filter_map(|w| w.chars().next())
        .take(2)
        .collect::<String>()
        .to_uppercase();
    let label = if initials.is_empty() { icons::USERS_THREE.to_string() } else { initials };
    ui.painter().text(rect.center(), Align2::CENTER_CENTER, label, w::font_bold((size * 0.4).max(11.0)), t.accent);
}

/// Group chats list section shared across Community, Friends & Chat window, and the overlay.
/// Returns the clicked group ID (or `None`).
#[allow(clippy::too_many_arguments)]
pub fn group_list_section(
    ui: &mut Ui,
    t: &Theme,
    state: &State,
    filter: &str,
    selected: Option<GroupChatId>,
    ui_state: &mut GroupUiState,
    client: &impl Sender,
    actions: &mut Vec<Action>,
) -> Option<GroupChatId> {
    ui_state.bind_view(state);
    if !session_ready(state) {
        ui.label(w::text(t!("Chat unavailable"), 12.0, t.text_dim));
        return None;
    }
    let q = filter.trim().to_lowercase();
    let groups: Vec<(&ChatGroup, String)> = state
        .group_list()
        .into_iter()
        .filter(|g| current_group(state, g.id).is_some_and(|found| std::ptr::eq(found, *g)))
        .map(|g| (g, state.group_display_name(g)))
        .filter(|(_, name)| q.is_empty() || name.to_lowercase().contains(&q))
        .collect();

    ui.horizontal(|ui| {
        w::caption(ui, t, &format!("{} · {}", t!("Group chats"), groups.len()));
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            if w::icon_button_sized(ui, t, icons::PLUS, t!("Create group chat"), false, 0, 24.0).clicked() {
                ui_state.open_create();
            }
            if w::icon_button_sized(ui, t, icons::LINK, t!("Join group by link"), false, 0, 24.0).clicked() {
                ui_state.open_join_link();
            }
        });
    });
    ui.add_space(2.0);
    if groups.is_empty() {
        ui.label(w::text(t!("No group chats yet"), 12.0, t.text_faint));
        return None;
    }

    let mut clicked = None;
    egui::ScrollArea::vertical().id_salt(("gc-list", widget_scope(ui, state, 0, 0))).max_height(200.0).auto_shrink([false, true]).show(ui, |ui| {
        for (g, name) in groups {
            let is_selected = selected == Some(g.id);
            let unread = g.unread_count();
            let (_, rect) = ui.allocate_space(vec2(ui.available_width(), 48.0));
            let id = ui.id().with(("gc-group-row", widget_scope(ui, state, g.id, 0)));
            let resp = ui.interact(rect, id, Sense::click());
            let pointer_in = ui.rect_contains_pointer(rect) || resp.context_menu_opened();
            let hover = ui.ctx().animate_bool_with_time(resp.id, pointer_in, 0.1);
            if is_selected {
                ui.painter().rect_filled(rect, t.corner_small(), t.accent.gamma_multiply(0.18));
            } else if hover > 0.0 {
                ui.painter().rect_filled(rect, t.corner_small(), w::mix(Color32::TRANSPARENT, t.surface_hover, hover));
            }
            let inner = rect.shrink2(vec2(6.0, 6.0));
            let inner = if unread > 0 { Rect::from_min_max(inner.min, pos2(inner.right() - 26.0, inner.bottom())) } else { inner };
            let mut child = ui.new_child(egui::UiBuilder::new().max_rect(inner).layout(Layout::left_to_right(Align::Center)));
            group_avatar(&mut child, t, g, &name, 36.0);
            child.add_space(4.0);
            child.vertical(|ui| {
                ui.spacing_mut().item_spacing.y = 1.0;
                ui.add(egui::Label::new(w::text_medium(&name, 14.0, t.text)).truncate());
                let sub = if let Some(voice) = voice_summary(g) {
                    format!("{} {} · {}", icons::SPEAKER_HIGH, voice, t!("{n} members", n = g.active_member_count.max(g.members.len() as u32)))
                } else {
                    t!("{n} members", n = g.active_member_count.max(g.members.len() as u32))
                };
                ui.add(egui::Label::new(w::text(sub, 12.0, if g.active_voice_member_count > 0 { t.online } else { t.text_dim })).truncate());
            });
            if unread > 0 {
                let c = rect.right_center() - vec2(16.0, 0.0);
                ui.painter().circle_filled(c, 9.0, t.accent);
                ui.painter().text(c, Align2::CENTER_CENTER, unread.min(99).to_string(), w::font_bold(10.0), t.on_accent);
            }

            let g_clone = g.clone();
            let name_clone = name.clone();
            resp.context_menu(|ui| {
                if ui.button(format!("{}  {}", icons::CHAT, t!("Open group chat"))).clicked() {
                    actions.push(Action::OpenGroupChat { group_id: g_clone.id, chat_id: None });
                    ui.close();
                }
                if group_permissions(state, &g_clone).can_invite {
                    if ui.button(format!("{}  {}", icons::USER_PLUS, t!("Invite friends…"))).clicked() {
                        ui_state.modal = Some(GroupModal::InviteFriends { group_id: g_clone.id, chat_id: None, filter: String::new() });
                        ui.close();
                    }
                }
                let mute_label = if g_clone.unread_muted { t!("Unmute notifications") } else { t!("Mute notifications") };
                if ui.add_enabled(group_online(state), egui::Button::new(format!("{}  {mute_label}", icons::BELL))).clicked() {
                    client.send(Command::SetGroupNotificationPrefs {
                        group_id: g_clone.id,
                        unread_muted: !g_clone.unread_muted,
                        desktop_level: Some(g_clone.desktop_notification_level),
                    });
                    ui.close();
                }
                if ui.button(format!("{}  {}", icons::GEAR, t!("Group settings…"))).clicked() {
                    ui_state.open_settings(&g_clone);
                    ui.close();
                }
                ui.separator();
                if ui.button(w::text(t!("Leave group chat…"), 13.5, t.danger)).clicked() {
                    ui_state.modal = Some(GroupModal::ConfirmLeave { group_id: g_clone.id, name: name_clone.clone() });
                    ui.close();
                }
            });
            if resp.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                clicked = Some(g.id);
            }
        }
    });
    clicked
}

/// Header action buttons for an open group chat (Save ad-hoc, Invite, Members toggle, Settings menu).
pub fn header_actions(ui: &mut Ui, t: &Theme, state: &State, client: &impl Sender, g: &ChatGroup, ui_state: &mut GroupUiState, compact: bool) {
    ui_state.bind_view(state);
    if current_group(state, g.id).is_none() { return; }
    let perms = group_permissions(state, g);
    let name = state.group_display_name(g);
    let r = ui.push_id(("gc-header", widget_scope(ui, state, g.id, 0)), |ui|
        w::icon_button(ui, t, icons::GEAR, t!("Group settings"), false, 0)).inner;
    egui::Popup::menu(&r).show(|ui| {
        if w::menu_item(ui, t, icons::GEAR, t!("Group settings & links…")).clicked() {
            ui_state.open_settings(g);
        }
        let mute_label = if g.unread_muted { t!("Unmute notifications") } else { t!("Mute notifications") };
        if ui.add_enabled_ui(group_online(state), |ui| w::menu_item(ui, t, icons::BELL, mute_label)).inner.clicked() {
            client.send(Command::SetGroupNotificationPrefs {
                group_id: g.id,
                unread_muted: !g.unread_muted,
                desktop_level: Some(g.desktop_notification_level),
            });
        }
        if perms.can_create_rename_delete_channel {
            if w::menu_item(ui, t, icons::PLUS, t!("New channel…")).clicked() {
                ui_state.modal = Some(GroupModal::CreateChannel { group_id: g.id, name: String::new(), allow_voice: false });
            }
        }
        w::menu_separator(ui, t);
        if w::menu_item_tinted(ui, t, icons::SIGN_OUT, t!("Leave group chat…"), Some(t.danger)).clicked() {
            ui_state.modal = Some(GroupModal::ConfirmLeave { group_id: g.id, name: name.clone() });
        }
    });
    if !compact && ui.push_id(("gc-members", widget_scope(ui, state, g.id, 0)), |ui|
        w::icon_button(ui, t, icons::USERS, t!("Toggle member list"), ui_state.show_members, 0)).inner.clicked() {
        ui_state.show_members = !ui_state.show_members;
    }
    if perms.can_invite && ui.push_id(("gc-invite", widget_scope(ui, state, g.id, 0)), |ui|
        w::icon_button(ui, t, icons::USER_PLUS, t!("Invite friends"), false, 0)).inner.clicked() {
        ui_state.modal = Some(GroupModal::InviteFriends { group_id: g.id, chat_id: ui_state.chat_id, filter: String::new() });
    }
    if !g.is_saved() && ui.push_id(("gc-save", widget_scope(ui, state, g.id, 0)), |ui|
        w::button(ui, t, None, t!("Save group"), w::Kind::Secondary, w::Size::Sm)).inner.clicked() {
        ui_state.open_settings(g);
    }
}

/// Full group chat body: channel bar, message feed with reactions/invites/mentions,
/// composer, and optional right-hand member list.
#[allow(clippy::too_many_arguments)]
pub fn group_view(
    ui: &mut Ui,
    t: &Theme,
    state: &State,
    client: &impl Sender,
    group_id: GroupChatId,
    ui_state: &mut GroupUiState,
    actions: &mut Vec<Action>,
    in_overlay: bool,
    height: f32,
) {
    ui_state.bind_view(state);
    ui_state.retire_notice();
    let frame = ui.ctx().cumulative_frame_nr();
    if !observe_attachment_surface(ui.ctx(), AttachmentSurface::Group) {
        ui_state.attachments.observe(None, frame);
    }
    let Some(g) = current_group(state, group_id).cloned() else {
        if group_online(state) {
            ui_state.reading_anchors.retain(|scope, _| scope.group != group_id);
        }
        ui_state.observe_history_view(state, None, frame);
        ui_state.attachments.observe(None, frame);
        clear_review_error(ui.ctx());
        super::chat_render::observe_group_preview(ui.ctx(), None);
        w::empty(ui, t, icons::USERS_THREE, t!("Group chat closed"), t!("Pick a friend or group chat from the list."));
        return;
    };
    // Missing room data used to send OpenChatGroup every draw.
    if group_online(state) && ui_state.loaded_groups.get(&group_id).is_none_or(|at| {
        !g.full_loaded && g.members.is_empty() && at.elapsed() >= std::time::Duration::from_secs(15)
    }) {
        ui_state.loaded_groups.insert(group_id, std::time::Instant::now());
        client.send(Command::OpenChatGroup { group_id });
    }
    let selected = selected_text_room(&g, ui_state.chat_id);
    ui_state.chat_id = selected;
    let Some(active_chat_id) = selected else {
        ui_state.reading_anchors.retain(|scope, _| scope.group != group_id);
        ui_state.observe_history_view(state, None, frame);
        ui_state.attachments.observe(None, frame);
        clear_review_error(ui.ctx());
        super::chat_render::observe_group_preview(ui.ctx(), None);
        // A voice-only group is informational. Do not bind a text draft,
        // request history, or construct a composer for a voice destination.
        if let Some(summary) = voice_summary(&g) {
            ui.label(w::text(summary, 14.0, t.text_dim));
        } else {
            ui.label(w::text(t!("Chat unavailable"), 14.0, t.text_dim));
        }
        channel_bar(ui, t, state, &g, 0, false, ui_state, client);
        return;
    };

    let perms = group_permissions(state, &g);
    ui_state.reading_anchors.retain(|scope, _| scope.group != group_id
        || (perms.can_view_history && unique_room(&g, scope.room).is_some_and(|r| !r.voice_allowed)));
    let total_h = height.max(80.0);
    let top_y = ui.cursor().top();
    // Channel strip.
    channel_bar(ui, t, state, &g, active_chat_id,
        group_online(state) && perms.can_create_rename_delete_channel, ui_state, client);
    let painted = ui_state.chat_id.filter(|_| perms.can_view_history && group_online(state)).map(|id| (group_id, id));
    ui_state.observe_history_view(state, painted, frame);
    if ui_state.chat_id != Some(active_chat_id) {
        // Selection changed earlier in this same UI pass. Do not paint or
        // dispatch from the old composer. The next pass selects its own draft.
        ui_state.attachments.observe(None, frame);
        clear_review_error(ui.ctx());
        super::chat_render::observe_group_preview(ui.ctx(), None);
        ui.ctx().request_repaint();
        return;
    }
    // History and posting are separate real group role grants. Do not
    // request or reveal cached history when only chat permission survives.
    let media_visit = super::chat_render::observe_group_preview(ui.ctx(),
        (perms.can_view_history && group_online(state) && session_ready(state))
            .then(|| widget_scope(ui, state, group_id, active_chat_id)));
    let scope = perms.can_chat.then(|| AttachmentScope::current(state, group_id, active_chat_id, ui.ctx().viewport_id())).flatten();
    if !ui_state.attachments.observe(scope, frame) {
        clear_review_error(ui.ctx());
    }
    let channel = (group_id, active_chat_id);
    if group_online(state) && perms.can_view_history && active_chat_id != 0
        && state.group_history_status(group_id, active_chat_id, None).is_none()
        && (ui_state.loaded_channels.get(&channel).is_none_or(|at| {
            // A missing actor receipt is unknown. Do not retry a real failure
            // automatically; explicit Retry is offered in the message feed.
            !state.group_more_history.contains_key(&channel) && at.elapsed() > std::time::Duration::from_secs(15)
        }))
    {
        ui_state.request_history(state, client, channel, None);
    } else if !perms.can_view_history {
        ui_state.loaded_channels.remove(&channel);
    }
    ui.add_space(4.0);
    ui.separator();
    ui.add_space(4.0);

    let used_h = (ui.cursor().top() - top_y).max(0.0);
    let body_h = (total_h - used_h).floor().max(60.0);
    let show_members = !in_overlay && ui_state.show_members && ui.available_width() > 480.0;
    let member_w = if show_members { 200.0 } else { 0.0 };
    let feed_w = (ui.available_width() - if show_members { member_w + 12.0 } else { 0.0 }).max(160.0);

    ui.allocate_ui_with_layout(vec2(ui.available_width(), body_h), Layout::left_to_right(Align::Min), |ui| {
        ui.set_min_height(body_h);
        ui.set_max_height(body_h);
        ui.allocate_ui_with_layout(vec2(feed_w, body_h), Layout::top_down(Align::Min), |ui| {
            ui.set_min_height(body_h);
            ui.set_max_height(body_h);
            message_feed(ui, t, state, client, &g, active_chat_id, &perms, ui_state, actions, body_h,
                in_overlay, media_visit, |before| state.group_history_status(g.id, active_chat_id, Some(before)));
        });
        if show_members {
            ui.add_space(6.0);
            ui.separator();
            ui.add_space(6.0);
            ui.allocate_ui_with_layout(vec2(member_w - 8.0, body_h), Layout::top_down(Align::Min), |ui| {
                ui.set_min_height(body_h);
                ui.set_max_height(body_h);
                member_list(ui, t, state, client, &g, &perms, ui_state, actions, body_h);
            });
        }
    });
    ui_state.finish_notice_paint(ui.ctx());
}

fn channel_bar(
    ui: &mut Ui,
    t: &Theme,
    state: &State,
    g: &ChatGroup,
    active_chat_id: ChatRoomId,
    can_manage: bool,
    ui_state: &mut GroupUiState,
    client: &impl Sender,
) -> f32 {
    let mut rooms = g.rooms.clone();
    rooms.sort_by_key(|r| (r.voice_allowed, r.sort_order, r.id));
    let r = egui::ScrollArea::horizontal().id_salt(("gc-ch", widget_scope(ui, state, g.id, 0))).show(ui, |ui| {
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 6.0;
            for ch in &rooms {
                if unique_room(g, ch.id).is_none() { continue; }
                let ch_name = if ch.name.trim().is_empty() { "General" } else { ch.name.as_str() };
                if !ch.voice_allowed {
                    let selected = ch.id == active_chat_id;
                    let unread = ch.unread_badge();
                    let label = if unread > 0 { format!("# {ch_name} ({unread})") } else { format!("# {ch_name}") };
                    let resp = ui.push_id(("gc-room", widget_scope(ui, state, g.id, ch.id)), |ui|
                        w::chip(ui, t, &label, selected)).inner;
                    if resp.clicked() {
                        ui_state.chat_id = Some(ch.id);
                    }
                    if can_manage {
                        let gid = g.id;
                        let cid = ch.id;
                        let cname = ch_name.to_string();
                        resp.context_menu(|ui| {
                            if ui.button(t!("Rename channel…")).clicked() {
                                ui_state.modal = Some(GroupModal::RenameChannel { group_id: gid, chat_id: cid, name: cname.clone() });
                                ui.close();
                            }
                            if rooms.iter().filter(|r| !r.voice_allowed && unique_room(g, r.id).is_some()).count() > 1
                                && ui.button(w::text(t!("Delete channel"), 13.5, t.danger)).clicked() {
                                client.send(Command::DeleteChatChannel { group_id: gid, chat_id: cid });
                                ui.close();
                            }
                        });
                    }
                } else {
                    let n = ch.members_in_voice.len();
                    let label = if n > 0 { format!("{} {} ({n})", icons::SPEAKER_HIGH, ch_name) } else { format!("{} {}", icons::SPEAKER_HIGH, ch_name) };
                    // Plain hover-only text; not a button, tab stop or a call action.
                    ui.add(egui::Label::new(w::text(label, 13.0, if n > 0 { t.online } else { t.text_dim }))
                        .sense(Sense::hover())).on_hover_text(t!("Read-only"));
                }
            }
            if can_manage {
                if w::icon_button_sized(ui, t, icons::PLUS, t!("New channel"), false, 0, 28.0).clicked() {
                    ui_state.modal = Some(GroupModal::CreateChannel { group_id: g.id, name: String::new(), allow_voice: false });
                }
            }
        });
    });
    r.inner_rect.height()
}

#[allow(clippy::too_many_arguments)]
fn message_feed(
    ui: &mut Ui,
    t: &Theme,
    state: &State,
    client: &impl Sender,
    g: &ChatGroup,
    chat_id: ChatRoomId,
    perms: &model::ChatRoleActions,
    ui_state: &mut GroupUiState,
    actions: &mut Vec<Action>,
    height: f32,
    in_overlay: bool,
    media_visit: Option<super::chat_render::GroupPreviewVisit>,
    older_receipt: impl FnOnce((u32, u32)) -> Option<(u64, client::GroupHistoryStatus)>,
) -> egui::Id {
    let history = perms.can_view_history.then(|| state.group_messages.get(&(g.id, chat_id))).flatten();
    let msgs: Vec<_> = history.into_iter().flatten()
        .filter(|m| m.group_id == g.id && m.chat_id == chat_id).collect();
    let mut counts = HashMap::<(u64, u32), usize>::new();
    for m in &msgs {
        if m.ordinal != 0 { *counts.entry((m.time, m.ordinal)).or_default() += 1; }
    }
    let scope = widget_scope(ui, state, g.id, chat_id);
    let previous_anchor = ui_state.reading_anchors.get(&scope).copied();
    let composer_id = ui.scope_id().with(("gc-composer", scope));
    let composer_h = ui.data(|d| d.get_temp::<f32>(composer_id)).unwrap_or(46.0);
    let gap = 8.0;
    let spacing = ui.spacing().item_spacing.y;
    let list_h = (height - composer_h - gap - spacing).floor().max(40.0);

    // Keep a desktop prepend's existing reading position as well as
    // the native page's separate prepend-anchor machinery. Only a real
    // matching successful page can apply the one-shot offset correction.
    let current = group_online(state) && perms.can_view_history && ui_state.chat_id == Some(chat_id);
    if !current { ui_state.history_prepend = None; }
    let prepend_owned_frame = ui_state.history_prepend.is_some();
    let mut restore = None;
    if let Some(anchor) = ui_state.history_prepend {
        let result = older_receipt(anchor.before);
        if let Some((revision, status)) = result && Some(revision) != anchor.previous {
            match status {
                client::GroupHistoryStatus::Failed => { ui_state.history_prepend = None; }
                client::GroupHistoryStatus::Ready => {
                    if state.group_history_cursor(g.id,chat_id).is_some_and(|c|c < anchor.before) {
                        restore = Some(anchor);
                    } else { ui_state.history_prepend = None; }
                }
                client::GroupHistoryStatus::Loading => {}
            }
        }
        if restore.is_none() && anchor.requested.elapsed() > std::time::Duration::from_secs(20) {
            ui_state.history_prepend = None;
        }
    }

    let feed_id = ui.allocate_ui_with_layout(vec2(ui.available_width(), list_h), Layout::top_down(Align::Min), |ui| {
        ui.set_min_height(list_h);
        ui.set_max_height(list_h);
        let salt = ("gc-msgs", scope);
        let id = ui.make_persistent_id(egui::IdSalt::new(salt));
        let outer = ui.available_rect_before_wrap();
        let available = current && ui_state.modal.is_none() && !ui_state.attachments.opened()
            && ui.is_enabled() && ui.is_rect_visible(outer)
            && ui.memory(|m| m.allows_interaction(ui.layer_id()));
        // In pinned egui 0.37 these are ScrollArea's actual content and vertical-bar
        // drag responses. A sibling's drag (even across us) or a click is not ours.
        let captured = ui.ctx().dragged_id().filter(|_| available
            && ui.input(|i| i.pointer.press_origin()).is_some_and(|origin|
                ui.ctx().layer_id_at(origin) == Some(ui.layer_id())));
        let content_drag = captured == Some(id.with("area"));
        let dragging = (content_drag || captured == Some(id.with(1_usize)))
            && ui.input(|i| i.pointer.primary_down() && i.pointer.delta().y != 0.0);
        // The real scroll area can still consume a wheel outside its rect while
        // its background owns the drag, including a held-still drag frame.
        let wheel_over_feed = available && (ui.rect_contains_pointer(outer) || content_drag);
        let feed = egui::ScrollArea::vertical()
            .id_salt(salt)
            .max_height(list_h)
            .min_scrolled_height(list_h)
            .auto_shrink([false, false])
            .stick_to_bottom(ui_state.history_prepend.is_none())
            .show_viewport(ui, |ui, viewport| {
                let offset = viewport.top();
                let clip = ui.clip_rect();
                let mut correction = None;
                let mut first_visible = None;
                let mut tail_bottom = None;
                let last_ack = g.channel(chat_id).filter(|ch| ch.has_unread()).map(|ch| ch.time_last_ack);
                let mut unread_shown = false;
                use client::GroupHistoryStatus as ReadStatus;
                let mut capture = None;
                let channel = (g.id, chat_id);
                let frontier = state.group_history_cursor(g.id, chat_id);
                ui_state.history_dispatches.retain(|before, (at, previous)| {
                    (before.is_none() || *before == frontier)
                        && at.elapsed() < std::time::Duration::from_secs(15)
                        && state.group_history_status(g.id,chat_id,*before).map(|(r,_)|r) == *previous
                });
                let first = state.group_history_status(g.id, chat_id, None);
                let first_pending = ui_state.history_pending(state, channel, None);
                let first_failed = first.is_some_and(|(_, status)| status == ReadStatus::Failed) && !first_pending;
                if group_online(state) && perms.can_view_history && ui_state.chat_id == Some(chat_id) {
                    if first_pending {
                        ui.label(w::text(t!("Loading…"), 12.5, t.text_dim));
                    } else if first_failed {
                        ui.horizontal(|ui| {
                            ui.label(w::text(t!("Failed"), 12.5, t.text_dim));
                            if ui.link(w::text(t!("Retry"), 12.5, t.accent)).clicked() {
                                ui_state.request_history(state, client, channel, None);
                            }
                        });
                    } else if state.group_more_history.get(&channel) == Some(&true)
                        && let Some(before) = state.group_history_cursor(g.id, chat_id)
                    {
                        let pending = ui_state.history_pending(state, channel, Some(before));
                        let failed = state.group_history_status(g.id, chat_id, Some(before))
                            .is_some_and(|(_, status)| status == ReadStatus::Failed);
                        ui.horizontal(|ui| {
                            if pending {
                                ui.label(w::text(t!("Loading…"), 12.5, t.text_dim));
                            } else {
                                if failed { ui.label(w::text(t!("Failed"), 12.5, t.text_dim)); }
                                let label = if failed { t!("Retry") } else { t!("Load older messages") };
                                if ui.link(w::text(label, 12.5, t.accent)).clicked()
                                    && ui_state.request_history(state, client, channel, Some(before)) {
                                    // A new admitted request retires a preceding one-shot correction.
                                    restore = None;
                                    ui_state.history_prepend = None;
                                    capture = Some((before, state.group_history_status(g.id,chat_id,Some(before)).map(|(r,_)|r)));
                                }
                            }
                        });
                        ui.add_space(4.0);
                    }
                    if first_pending || !ui_state.history_dispatches.is_empty() {
                        ui.ctx().request_repaint_after(std::time::Duration::from_millis(250));
                    }
                }
                if !perms.can_view_history {
                    ui.label(w::text(t!("Chat unavailable"), 13.0, t.text_dim));
                } else if msgs.is_empty() {
                    // Live inserts and failed/unfinished reads do not prove
                    // an empty history. Retain the existing cached transcript.
                    let known = state.group_more_history.contains_key(&channel);
                    let (title, hint) = if group_online(state) && first_failed {
                        (t!("Failed"), "")
                    } else if group_online(state) && first_pending {
                        (t!("Loading…"), "")
                    } else {
                        empty_feed_labels(state.link, known && history.is_some())
                    };
                    w::empty(ui, t, icons::CHAT, title, hint);
                }
                let mut last: Option<(SteamId, u64)> = None;
                for (row_index, m) in msgs.iter().enumerate() {
                    // A duplicated confirmed wire key cannot identify one
                    // mutable message. Do not borrow another row's controls.
                    if m.ordinal != 0 && counts.get(&(m.time, m.ordinal)) != Some(&1) {
                        last = None;
                        continue;
                    }
                    if !visible_group_row(m) {
                        continue;
                    }
                    if !unread_shown && group_unread_boundary(last_ack, state.steam_id, m) {
                        ui.label(w::text_bold(t!("Unread"), 12.0, t.accent));
                        ui.separator();
                        last = None;
                        unread_shown = true;
                    }
                    let top = ui.next_widget_position().y;
                    'paint_row: {
                        if m.deleted {
                            ui.add_space(4.0);
                            ui.label(w::text(t!("(message deleted)"), 12.5, t.text_faint).italics());
                            last = None;
                            break 'paint_row;
                        }
                        if let Some(srv) = &m.server_msg {
                            ui.add_space(4.0);
                            ui.label(w::text(format!("{} · {}", server_message_text(state, m.from, srv), format_time(m.time)), 12.0, t.text_faint).italics());
                            last = None;
                            break 'paint_row;
                        }
                        let new_group = !same_message_group(last, m);
                        let message_id = message_widget_id(ui.id().with(scope).with(media_visit), m);
                        if new_group {
                            ui.add_space(10.0);
                            let p = state.persona(m.from);
                            let me = m.from == state.steam_id;
                            let name = if p.name.is_empty() {
                                if me { t!("You").to_string() } else { m.from.to_string() }
                            } else {
                                p.display_name()
                            };
                            let color = if me {
                                t.accent
                            } else if g.owner_id == m.from {
                                t.away
                            } else {
                                t.text
                            };
                            chat_message_group(ui, t, p.avatar_hash.as_deref(), (name, color, m.time), |ui| {
                                ui.push_id(message_id, |ui| group_message_body(ui, t, state, client, g, chat_id,
                                    perms, m, ui_state, actions, media_visit, message_id));
                            });
                        } else {
                            chat_message_continuation(ui, |ui| {
                                ui.push_id(message_id, |ui| group_message_body(ui, t, state, client, g, chat_id,
                                    perms, m, ui_state, actions, media_visit, message_id));
                            });
                        }
                        last = Some((m.from, m.time));
                    }

                    // Position is relative to the actually clipped feed; the
                    // confirmed row identity survives inserts and text edits.
                    let bottom = ui.next_widget_position().y - ui.spacing().item_spacing.y;
                    if m.ordinal != 0 {
                        let row = (m.time, m.ordinal);
                        let y = top - clip.top();
                        if first_visible.is_none() && top < clip.bottom() && bottom > clip.top() {
                            first_visible = Some(ReadingAnchor { row, y, offset, awaiting_history: false });
                        }
                        let accepted_pass = ui.ctx().current_pass_index() == 0 && !ui.ctx().will_discard();
                        let prepend_owns_frame = prepend_owned_frame || capture.is_some() || ui_state.history_prepend.is_some();
                        if let Some(delta) = desktop_group_history_delta(
                            if accepted_pass { restore } else { None }, previous_anchor,
                            prepend_owns_frame, (m.time, m.ordinal, m.from), y, offset,
                        ) {
                            correction = Some(delta);
                        }
                        if top < clip.bottom() && bottom > clip.top()
                            && let Some((before, previous)) = capture.take()
                        {
                            ui_state.history_prepend = Some(DesktopPrependAnchor {
                                before, previous, row: (m.time, m.ordinal, m.from),
                                inset: y, requested: std::time::Instant::now(),
                            });
                        }
                        if row_index + 1 == msgs.len() && top < clip.bottom() && bottom > clip.top() {
                            tail_bottom = Some(bottom);
                        }
                    }
                }
                // Sample *after* the children. The enclosing ScrollArea then consumes
                // its own wheel delta in end(); an inner scroller may have consumed it first.
                let wheel = ui.input(|i| i.smooth_scroll_delta().y);
                let defer = wheel_over_feed && wheel != 0.0;
                let restoring = !dragging && !defer && correction.is_some();
                if let Some((delta, explicit)) = correction.filter(|_| restoring) {
                    ui.scroll_with_delta_animation(vec2(0.0, delta), egui::style::ScrollAnimation::none());
                    if explicit {
                        restore = None;
                        ui_state.history_prepend = None;
                        ui.ctx().request_repaint();
                    }
                }
                (offset, first_visible, tail_bottom, restoring, wheel, defer)
            });
        debug_assert_eq!(feed.id, id);
        let (paint_offset, anchor, tail_bottom, restoring, wheel, defer) = feed.inner;
        let manual = dragging || (wheel_over_feed && wheel != 0.0 && ui.input(|i| i.smooth_scroll_delta().y == 0.0));
        if manual {
            ui_state.history_prepend = None;
            ui_state.reading_anchors.remove(&scope);
        } else if defer && (restore.is_some() || previous_anchor.is_some()) {
            // Edge-chained wheel: the feed didn't consume it. Retry the original
            // anchor on the next paint instead of mistaking it for a manual takeover.
            ui.ctx().request_repaint();
        }
        let offset = feed.state.clamped_offset().y;
        let offset_changed = (feed.state.unclamped_offset().y - paint_offset).abs() > 0.5;
        let at_tail = feed.content_size.y - offset - feed.inner_rect.height() <= 1.0;
        if offset_changed {
            // Offset updates are applied to geometry on the next paint.
            ui.ctx().request_repaint();
        }
        if !manual && !defer && msgs.is_empty() && perms.can_view_history {
            if let Some(anchor) = ui_state.reading_anchors.get_mut(&scope) {
                // The scroll area's offset can clamp while the scoped cache
                // is absent. Recover from the actual row if it returns.
                anchor.awaiting_history = true;
            }
        } else if !manual && !defer {
            if let Some(anchor) = anchor.filter(|_| !offset_changed && !at_tail && !restoring) {
                ui_state.reading_anchors.insert(scope, anchor);
            } else {
                ui_state.reading_anchors.remove(&scope);
            }
        }
        // A successful page without the original row cannot grant a later
        // frame authority to move this reader.
        if !defer && restore.is_some() && ui.ctx().current_pass_index() == 0 && !ui.ctx().will_discard() {
            ui_state.history_prepend = None;
        }
        // mark_group_read acknowledges the channel summary as well as the local tail.
        let visible = feed.inner_rect.intersect(ui.clip_rect());
        if !in_overlay && history.is_some() && perms.can_view_history
            && ui_state.chat_id == Some(chat_id) && visible_text_history(state, g.id, chat_id) {
            ui_state.notice_receipt = crate::app::VisibleChatReceipt::painted(state,
                crate::app::VisibleChatTarget::Group(g.id, chat_id), ui, visible, ui.ctx().cumulative_frame_nr());
        }
        if group_online(state) && perms.can_view_history && ui_state.chat_id == Some(chat_id)
            && !restoring && !offset_changed
            && ui.is_rect_visible(visible)
            && ui.input(|i| i.viewport().focused.unwrap_or(i.raw.focused) && i.viewport().minimized != Some(true))
            && let Some(ch) = g.channel(chat_id)
            && ch.has_unread()
            && let Some(last) = msgs.last()
            && last.ordinal != 0 && counts.get(&(last.time, last.ordinal)) == Some(&1)
            && last.time <= u64::from(u32::MAX)
            && last.group_id == g.id && last.chat_id == chat_id
            && tail_bottom.is_some_and(|bottom| group_tail_readable(
                last.time, last.from, ch.time_last_message, ch.accountid_last_message, bottom - visible.bottom()))
        {
            actions.push(Action::MarkGroupRead { group_id: g.id, chat_id });
        }
        feed.id
    }).inner;

    ui.add_space(gap);
    let r = egui::Frame::new()
        .fill(t.raised)
        .stroke(Stroke::new(1.0, t.border))
        .corner_radius(t.corner())
        .inner_margin(Margin::symmetric(12, 8))
        .show(ui, |ui| {
            let active_chat = ui_state.chat_id;
            let room = (g.id, chat_id);
            let send_feedback = &mut ui_state.send_feedback;
            let send_pending = &mut ui_state.send_pending;
            let attachments = &mut ui_state.attachments;
            let attachment_was_open = attachments.opened();
            let input = ui_state.input.select(state.steam_id, room);
            if let Some(status) = send_pending.get(&room).map(SendReceipt::status)
                && settle_group_send(status, input, send_feedback, room)
            {
                send_pending.remove(&room);
            }
            let awaiting_receipt = send_pending.contains_key(&room);
            // An attachment review or unresolved send cannot edit the draft.
            if !attachment_was_open && !awaiting_receipt {
                mention_suggestions(ui, t, state, g, perms.can_mention_all, input);
            }
            let ch_name = g
                .channel(chat_id)
                .map(|c| c.name.trim())
                .filter(|s| !s.is_empty())
                .unwrap_or("General");
            let hint = if perms.can_chat {
                t!("Message #{channel}", channel = ch_name)
            } else {
                t!("You don't have permission to chat here").to_string()
            };
            ui.horizontal(|ui| {
                ui.add_enabled_ui(perms.can_chat, |ui| {
                    let edit = ui
                        .add_enabled(
                            !attachment_was_open && !awaiting_receipt,
                            egui::TextEdit::singleline(input)
                                .id_salt(("room-input", scope))
                                .hint_text(w::text(hint, 14.0, t.text_faint))
                                .font(w::font(14.5))
                                .frame(egui::Frame::NONE)
                                .desired_width((ui.available_width() - 80.0).max(0.0)),
                        )
                        .with_edit_menu();
                    if edit.changed() || input.trim().is_empty() {
                        send_feedback.remove(&room);
                    }
                    let send = !attachment_was_open && edit.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter));
                    let attachment_scope = (active_chat == Some(chat_id) && perms.can_chat
                        && g.channel(chat_id).is_some_and(|ch| !ch.voice_allowed))
                        .then(|| AttachmentScope::current(state, g.id, chat_id, ui.ctx().viewport_id())).flatten();
                    if let Some(attachment) = attachments.show(ui, t, attachment_scope, attachment_offline_reason(state), in_overlay) {
                        // This is the existing actor request, not a delivery
                        // acknowledgement. Never dispatch after a stale review.
                        client.send(Command::SendChatAttachment {
                            recipient: ChatRecipient::Group { group_id: g.id, chat_id }, attachment,
                        });
                    }
                    if attachment_was_open && !attachments.opened() && perms.can_chat && !awaiting_receipt {
                        edit.request_focus();
                        ui.ctx().request_repaint();
                    }
                    let frame = ui.ctx().cumulative_frame_nr();
                    let text_enabled = !awaiting_receipt && !attachment_was_open && !attachments.opened()
                        && attachments.menu_frame != Some(frame);
                    let clicked = ui.add_enabled_ui(text_enabled, |ui| {
                        w::icon_button(ui, t, icons::SEND, t!("Send"), false, 0).clicked()
                    }).inner;
                    if text_enabled && (send || clicked) {
                        let is_text_channel = active_chat == Some(chat_id)
                            && g.channel(chat_id).is_some_and(|ch| !ch.voice_allowed);
                        match check_group_send(state, perms.can_chat, is_text_channel, input) {
                            Ok(()) => {
                                let member_names: Vec<(u32, String)> = g
                                    .members
                                    .iter()
                                    .filter_map(|m| {
                                        let p = state.persona(m.steam_id);
                                        (!p.name.is_empty()).then_some((m.account_id, p.name))
                                    })
                                    .collect();
                                let refs: Vec<(u32, &str)> = member_names.iter().map(|(id, n)| (*id, n.as_str())).collect();
                                let encoded = model::chat::encode_mentions(input.trim(), &refs);
                                let ctx = ui.ctx().clone();
                                if let Some(receipt) = client.track_group_text(
                                    state.steam_id, Command::SendGroupMessage { group_id: g.id, chat_id, text: encoded },
                                    Box::new(move || ctx.request_repaint()),
                                ).filter(|r| r.admitted() && r.matches(state.steam_id,
                                    SendTarget::Group { group: g.id, room: chat_id }))
                                {
                                    send_pending.insert(room, receipt);
                                    send_feedback.remove(&room);
                                    ui.ctx().request_repaint();
                                } else {
                                    send_feedback.insert(room, GroupSendFeedback::Rejected);
                                }
                            }
                            Err(Some(fb)) => {
                                send_feedback.insert(room, fb);
                            }
                            Err(None) => {}
                        }
                    }
                });
            });
            if send_pending.contains_key(&room) {
                ui.label(w::text(t!("Sending…"), 12.0, t.text_dim));
            } else if let Some(&feedback) = send_feedback.get(&room) {
                let color = if feedback == GroupSendFeedback::Rejected { t.danger } else { t.away };
                ui.label(w::text(feedback.label(), 12.0, color));
                if feedback == GroupSendFeedback::Unconfirmed {
                    ui.label(w::text(t!("Check the conversation before sending again."), 11.5, t.text_dim));
                }
            }
        });
    let measured = r.response.rect.height();
    if (measured - composer_h).abs() > 0.5 {
        ui.data_mut(|d| d.insert_temp(composer_id, measured));
        ui.ctx().request_repaint();
    }
    feed_id
}

fn settle_group_send(status: SendStatus, draft: &mut String,
    feedback: &mut HashMap<GroupRoom, GroupSendFeedback>, room: GroupRoom) -> bool {
    match status {
        SendStatus::Pending => return false,
        SendStatus::Accepted => {
            draft.clear();
            feedback.remove(&room);
        }
        SendStatus::Unconfirmed => { feedback.insert(room, GroupSendFeedback::Unconfirmed); }
    }
    true
}

fn visible_group_row(m: &GroupMessage) -> bool {
    m.deleted || m.server_msg.is_some() || !m.text.is_empty() || !m.media.is_empty()
        || m.invite.is_some() || m.group_invite.is_some()
}

fn group_unread_boundary(last_ack: Option<u32>, owner: SteamId, row: &GroupMessage) -> bool {
    // The summary watermark is a timestamp, not a row ordinal. Do not
    // guess which rows in the acknowledged second were individually read.
    row.from != owner && row.ordinal != 0 && !row.deleted && row.server_msg.is_none()
        && last_ack.is_some_and(|ack| row.time > u64::from(ack))
}

fn empty_feed_labels(link: client::Link, cached: bool) -> (&'static str, &'static str) {
    match link {
        client::Link::Offline => (t!("You're offline"), ""),
        client::Link::Reconnecting { .. } => (t!("Reconnecting…"), ""),
        client::Link::Online if !cached => (t!("Still waiting for chat history"), ""),
        client::Link::Online => (t!("No messages yet"), t!("Start the conversation!")),
    }
}

const fn group_tail_readable(last: u64, from: SteamId, summary: u32, sender: u32, remaining: f32) -> bool {
    remaining <= 1.0 && (last > summary as u64
        || (last == summary as u64 && (sender == 0 || steam_id_to_account(from) == sender)))
}

// A local nickname must not hide the public name or be sent as a mention.
fn matches_local_name(p: &Persona, query: &str) -> bool {
    query.is_empty()
        || model::contains_ignore_case(&p.name, query)
        || p.nickname.as_deref().is_some_and(|name| model::contains_ignore_case(name, query))
        || (query.bytes().all(|b| b.is_ascii_digit()) && p.steam_id.to_string().contains(query))
}

fn mention_suggestions(ui: &mut Ui, t: &Theme, state: &State, g: &ChatGroup, can_mention_all: bool, input: &mut String) {
    let Some(token) = input.rsplit(|c: char| c.is_whitespace()).next().and_then(|w| w.strip_prefix('@')) else {
        return;
    };
    let token_len = token.len();
    let q = token.to_lowercase();
    let mut candidates: Vec<(String, Option<String>)> = Vec::new();
    if can_mention_all {
        for kw in ["all", "here"] {
            if q.is_empty() || kw.starts_with(&q) {
                candidates.push((kw.to_string(), None));
            }
        }
    }
    for m in &g.members {
        if m.steam_id == state.steam_id {
            continue;
        }
        let p = state.persona(m.steam_id);
        if !p.name.is_empty() && matches_local_name(&p, &q) {
            candidates.push((p.name, p.avatar_hash));
        }
        if candidates.len() >= 5 {
            break;
        }
    }
    if candidates.is_empty() {
        return;
    }
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing = vec2(4.0, 4.0);
        for (name, _) in candidates {
            if w::chip(ui, t, &format!("@{name}"), false).clicked() {
                let keep = input.len().saturating_sub(token_len + 1);
                input.truncate(keep);
                input.push('@');
                input.push_str(&name);
                input.push(' ');
            }
        }
    });
    ui.add_space(4.0);
}

#[allow(clippy::too_many_arguments)]
fn group_message_body(
    ui: &mut Ui,
    t: &Theme,
    state: &State,
    client: &impl Sender,
    g: &ChatGroup,
    chat_id: ChatRoomId,
    perms: &model::ChatRoleActions,
    m: &GroupMessage,
    _ui_state: &mut GroupUiState,
    actions: &mut Vec<Action>,
    media_visit: Option<super::chat_render::GroupPreviewVisit>,
    message_id: egui::Id,
) {
    let current_wire = group_online(state) && session_ready(state) && perms.can_view_history
        && m.group_id == g.id && m.chat_id == chat_id && m.ordinal > 0
        && m.time <= u64::from(u32::MAX);
    let can_react = current_wire && perms.can_chat;
    let can_delete = current_wire && (m.from == state.steam_id || perms.can_kick);
    let prose = m.invite.as_ref().and_then(|_| super::chat_render::replace_game_links(&m.text, ""));
    let display = prose.as_deref().map(str::trim).unwrap_or(&m.text);
    let populate_menu = |ui: &mut Ui| {
        ui.horizontal(|ui| {
            for emoji in QUICK_REACTIONS {
                if can_react && ui.small_button(*emoji).clicked() {
                    let already = m.reactions.iter().any(|r| r.reaction == *emoji && r.reacted);
                    client.send(Command::UpdateGroupReaction {
                        group_id: g.id,
                        chat_id,
                        timestamp: m.time as u32,
                        ordinal: m.ordinal,
                        reaction_type: 1,
                        reaction: (*emoji).to_string(),
                        add: !already,
                    });
                    ui.close();
                }
            }
        });
        super::chat_render::context_menu_items(ui, t, &m.text, &m.media);
        if can_delete && ui.button(w::text(format!("{}  {}", icons::TRASH, t!("Delete message")), 13.5, t.danger)).clicked() {
            client.send(Command::DeleteGroupMessages { group_id: g.id, chat_id, messages: vec![(m.time as u32, m.ordinal)] });
            ui.close();
        }
    };
    let mut text_resp = None;
    let resp = egui::Frame::new()
        .fill(if m.mentioned_me { t.accent.gamma_multiply(0.10) } else { Color32::TRANSPARENT })
        .corner_radius(t.corner_small())
        .inner_margin(if m.mentioned_me { Margin::symmetric(6, 2) } else { Margin::ZERO })
        .show(ui, |ui| {
            if !display.is_empty() {
                text_resp = Some(super::chat_render::render_message_text(ui, t, display, &m.media, t.text));
            }
            // A pending local row has no server ordinal. Retain its text,
            // but never assign durable group image consent to that draft.
            if perms.can_view_history && session_ready(state) && m.group_id == g.id
                && m.chat_id == chat_id && m.ordinal != 0 {
                super::chat_render::render_group_media(ui, t, &m.text, &m.media, media_visit, message_id, current_wire);
            }
            if let Some(inv) = &m.invite {
                let mut join = None;
                game_invite_card(ui, t, state, m.from, m.time, inv, m.from == state.steam_id, &mut join);
                if let Some(a) = join {
                    actions.push(a);
                }
            }
            if let Some(ginv) = &m.group_invite {
                let mut act = None;
                invite_card(ui, t, state, client, ginv, m.from == state.steam_id, &mut act);
                if let Some(a) = act {
                    actions.push(a);
                }
            }
            if !m.reactions.is_empty() {
                ui.add_space(2.0);
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing = vec2(4.0, 4.0);
                    for rx in &m.reactions {
                        let label = format!("{} {}", rx.reaction, rx.count);
                        let hit = ui.push_id((rx.reaction_type, super::chat_render::invite_tag(&rx.reaction), rx.reacted), |ui|
                            ui.add_enabled_ui(can_react, |ui| w::chip(ui, t, &label, rx.reacted)).inner).inner;
                        if can_react && hit.clicked() {
                            client.send(Command::UpdateGroupReaction {
                                group_id: g.id,
                                chat_id,
                                timestamp: m.time as u32,
                                ordinal: m.ordinal,
                                reaction_type: rx.reaction_type,
                                reaction: rx.reaction.clone(),
                                add: !rx.reacted,
                            });
                        }
                    }
                });
            }
        })
        .response;

    if let Some(tr) = text_resp {
        tr.context_menu(populate_menu);
    }
    resp.context_menu(populate_menu);
}

#[derive(Clone, Copy)]
pub(super) struct PendingInvite(std::time::Instant);

#[derive(Debug, PartialEq, Eq)]
enum InviteLookup {
    Offline,
    Load,
    Wait(std::time::Duration),
    Retry,
}

fn invite_lookup(online: bool, pending: Option<PendingInvite>, now: std::time::Instant) -> InviteLookup {
    if !online {
        return InviteLookup::Offline;
    }
    let Some(PendingInvite(start)) = pending else { return InviteLookup::Load };
    let delay = std::time::Duration::from_secs(30).saturating_sub(now.saturating_duration_since(start));
    if delay.is_zero() { InviteLookup::Retry } else { InviteLookup::Wait(delay) }
}

const fn invite_expired(expires: u32, now: u64) -> bool {
    expires != 0 && now >= expires as u64
}

fn active_links(links: &[model::GroupInviteLink], now: u64) -> impl Iterator<Item = &model::GroupInviteLink> {
    links.iter().filter(move |link| !link.code.is_empty() && !invite_expired(link.expires, now))
}

/// Inline group chat invite card shared by 1:1 chat and group chat messages.
pub fn invite_card(
    ui: &mut Ui,
    t: &Theme,
    state: &State,
    client: &impl Sender,
    inv: &GroupInviteRef,
    mine: bool,
    out_action: &mut Option<Action>,
) {
    let key = inv.key();
    let ask_id = egui::Id::unique(("gc-inv-asked", state.steam_id, super::chat_render::invite_tag(&key)));
    let preview = state.group_invite_previews.get(&key);
    let online = group_online(state);
    if preview.is_some() || !online {
        ui.ctx().data_mut(|d| d.remove::<PendingInvite>(ask_id));
    }
    let width = ui.available_width().min(360.0);
    egui::Frame::new()
        .fill(t.raised)
        .stroke(Stroke::new(1.0, t.border))
        .corner_radius(t.corner())
        .inner_margin(Margin::same(10))
        .show(ui, |ui| {
            ui.set_width((width - 20.0).max(0.0));
            let head = if mine { t!("YOU SENT A GROUP INVITE") } else { t!("GROUP CHAT INVITE") };
            ui.label(w::text_bold(head, 10.5, t.text_faint));
            match preview {
                None => {
                    let now = std::time::Instant::now();
                    let pending = ui.ctx().data(|d| d.get_temp::<PendingInvite>(ask_id));
                    match invite_lookup(online, pending, now) {
                        InviteLookup::Offline => {
                            ui.label(w::text(t!("You're offline"), 13.0, t.text_dim));
                            return;
                        }
                        InviteLookup::Wait(delay) => ui.ctx().request_repaint_after(delay),
                        InviteLookup::Retry if !ui.link(t!("Retry")).clicked() => return,
                        InviteLookup::Load | InviteLookup::Retry => {
                            ui.ctx().data_mut(|d| d.insert_temp(ask_id, PendingInvite(now)));
                            client.send(Command::ResolveGroupInvite { invite: inv.clone() });
                            ui.ctx().request_repaint_after(std::time::Duration::from_secs(30));
                        }
                    }
                    ui.label(w::text(t!("Loading invite…"), 13.0, t.text_dim));
                }
                Some(Err(e)) => {
                    ui.label(w::text(e, 13.0, t.text_dim));
                }
                Some(Ok(info)) => {
                    ui.horizontal(|ui| {
                        let dummy = ChatGroup { avatar_url: info.avatar_url.clone(), id: info.group_id, ..Default::default() };
                        group_avatar(ui, t, &dummy, &info.name, 40.0);
                        ui.vertical(|ui| {
                            ui.spacing_mut().item_spacing.y = 2.0;
                            ui.add(egui::Label::new(w::text_bold(&info.name, 14.0, t.text)).truncate());
                            ui.label(w::text(t!("{n} members", n = info.member_count), 12.0, t.text_dim));
                            let in_group = state.chat_groups.contains_key(&info.group_id);
                            if info.banned {
                                ui.label(w::text(t!("You are banned from this group"), 12.0, t.danger));
                            } else if in_group {
                                if w::button(ui, t, Some(icons::CHAT), t!("Open group"), w::Kind::Secondary, w::Size::Sm).clicked() {
                                    *out_action = Some(Action::OpenGroupChat { group_id: info.group_id, chat_id: (info.chat_id != 0).then_some(info.chat_id) });
                                }
                            } else if !online {
                                ui.label(w::text(t!("You're offline"), 12.0, t.text_dim));
                            } else if info.expires != 0 && std::time::SystemTime::now()
                                .duration_since(std::time::UNIX_EPOCH)
                                .is_ok_and(|now| invite_expired(info.expires, now.as_secs()))
                            {
                                ui.label(w::text(t!("Group invite expired"), 12.0, t.text_dim));
                            } else if w::button(ui, t, Some(icons::USER_PLUS), t!("Join group"), w::Kind::Primary, w::Size::Sm).clicked() {
                                let code = match inv {
                                    GroupInviteRef::Link { code } => Some(code.clone()),
                                    GroupInviteRef::Direct { .. } => None,
                                };
                                *out_action = Some(Action::JoinGroupInvite {
                                    group_id: (info.group_id != 0).then_some(info.group_id),
                                    chat_id: (info.chat_id != 0).then_some(info.chat_id),
                                    code,
                                });
                            }
                        });
                    });
                }
            }
        });
}

#[allow(clippy::too_many_arguments)]
fn member_list(
    ui: &mut Ui,
    t: &Theme,
    state: &State,
    client: &impl Sender,
    g: &ChatGroup,
    perms: &model::ChatRoleActions,
    ui_state: &mut GroupUiState,
    actions: &mut Vec<Action>,
    height: f32,
) {
    // A query written in another group is not consent to search this one.
    ui_state.bind_member_filter(state.steam_id, g.id);
    let edited = ui.push_id(("gc-member-query", state.steam_id, g.id), |ui| {
        w::search_sized(ui, t, &mut ui_state.member_filter, t!("Search members"), ui.available_width(), 28.0)
    }).inner.changed();
    ui.add_space(6.0);
    let q = ui_state.member_filter.trim().to_lowercase();
    let remote = g.virtualized_members && !q.is_empty() && group_online(state);
    if !remote {
        ui_state.last_search = None;
    } else if ui_state.last_search.as_deref() != Some(q.as_str()) && edited {
        ui_state.last_search = Some(q.clone());
        client.send(Command::SearchGroupMembers { group_id: g.id, query: q.clone() });
    }
    let scroll_h = (height - 40.0).max(40.0);
    egui::ScrollArea::vertical().id_salt(("gc-members", state.steam_id, g.id)).max_height(scroll_h).auto_shrink([false, false]).show(ui, |ui| {
        // Continue local filtering after reconnect until the user explicitly resumes.
        if remote && ui_state.last_search.is_none() && ui.link(t!("Search")).clicked() {
            ui_state.last_search = Some(q.clone());
            client.send(Command::SearchGroupMembers { group_id: g.id, query: q.clone() });
        }
        if remote && ui_state.last_search.as_deref() == Some(q.as_str()) {
            let results = state.group_member_search.get(&g.id).cloned().unwrap_or_default();
            let mut seen = HashSet::new();
            for p in results.into_iter().filter(|p| p.steam_id != 0 && seen.insert(p.steam_id)) {
                member_row(ui, t, state, g, None, &p, perms, ui_state, actions);
            }
            return;
        }
        let mut seen = HashSet::new();
        let mut entries: Vec<(&ChatGroupMember, Persona)> = g
            .members
            .iter()
            .filter(|m| m.steam_id != 0 && seen.insert(m.steam_id))
            .map(|m| (m, state.persona(m.steam_id)))
            .filter(|(_, p)| matches_local_name(p, &q))
            .collect();
        entries.sort_by_cached_key(|(m, p)| (std::cmp::Reverse(m.rank), p.state == PersonaState::Offline, !p.in_game(), p.display_name().to_lowercase(), m.steam_id));

        let staff: Vec<_> = entries.iter().filter(|(m, _)| m.rank >= 30).cloned().collect();
        let in_game: Vec<_> = entries.iter().filter(|(m, p)| m.rank < 30 && p.in_game()).cloned().collect();
        let online: Vec<_> = entries.iter().filter(|(m, p)| m.rank < 30 && !p.in_game() && p.state != PersonaState::Offline).cloned().collect();
        let offline: Vec<_> = entries.iter().filter(|(m, p)| m.rank < 30 && !p.in_game() && p.state == PersonaState::Offline).cloned().collect();

        for (title, list) in [(t!("Staff"), &staff), (t!("In game"), &in_game), (t!("Online"), &online), (t!("Offline"), &offline)] {
            if list.is_empty() {
                continue;
            }
            w::caption(ui, t, &format!("{title} · {}", list.len()));
            for (m, p) in list {
                member_row(ui, t, state, g, Some(m), &p, perms, ui_state, actions);
            }
            ui.add_space(6.0);
        }
        if g.virtualized_members && state.online() {
            ui.label(w::text(t!("Showing {n} members · search for more", n = g.members.len()), 11.5, t.text_faint));
        }
    });
}

fn member_row_id(parent: egui::Id, owner: SteamId, epoch: u64, group: GroupChatId, member: SteamId) -> egui::Id {
    parent.with(("gc-member-row", owner, epoch, group, member))
}

#[allow(clippy::too_many_arguments)]
fn member_row(
    ui: &mut Ui,
    t: &Theme,
    state: &State,
    g: &ChatGroup,
    m: Option<&ChatGroupMember>,
    p: &Persona,
    perms: &model::ChatRoleActions,
    ui_state: &mut GroupUiState,
    actions: &mut Vec<Action>,
) {
    let (_, rect) = ui.allocate_space(vec2(ui.available_width(), 34.0));
    // Keep focus/context menus with the member rather than the rank/name-sorted slot.
    let id = member_row_id(ui.id(), state.steam_id, state.launch_epoch, g.id, p.steam_id);
    let resp = ui.interact(rect, id, Sense::click());
    if resp.hovered() || resp.context_menu_opened() {
        ui.painter().rect_filled(rect, t.corner_small(), t.surface_hover);
    }
    let mut c = ui.new_child(egui::UiBuilder::new().max_rect(rect.shrink2(vec2(4.0, 3.0))).layout(Layout::left_to_right(Align::Center)));
    w::avatar(&mut c, t, &art::avatar(p.avatar_hash.as_deref()), 26.0, Some(crate::shell::status_color(t, p)));
    let name = p.display_name();
    let rank = m.map(|m| m.rank).unwrap_or(20);
    let badge = if rank >= 50 { Some(icons::CROWN) } else if rank >= 30 { Some(icons::SHIELD) } else { None };
    let color = if p.in_game() {
        t.in_game
    } else if p.state == PersonaState::Offline {
        t.text_dim
    } else {
        t.text
    };
    let display = match badge {
        Some(b) => format!("{b} {name}"),
        None => name.clone(),
    };
    c.add(egui::Label::new(w::text_medium(display, 13.0, color)).truncate());

    let sid = p.steam_id;
    let is_me = sid == state.steam_id;
    let can_mod = !is_me && g.my_rank > rank;
    if resp.clicked() && !is_me {
        actions.push(Action::OpenChat(sid));
    }
    resp.context_menu(|ui| {
        if !is_me && ui.button(format!("{}  {}", icons::CHAT, t!("Send a message"))).clicked() {
            actions.push(Action::OpenChat(sid));
            ui.close();
        }
        if ui.button(format!("{}  {}", icons::USER_CIRCLE, t!("View profile"))).clicked() {
            actions.push(Action::Navigate { page: "profile".into(), arg: Some(sid.to_string()) });
            ui.close();
        }
        if can_mod && perms.can_kick {
            ui.separator();
            if ui.button(w::text(t!("Kick from group…"), 13.5, t.danger)).clicked() {
                ui_state.modal = Some(GroupModal::ConfirmKick { group_id: g.id, steam_id: sid, name: name.clone() });
                ui.close();
            }
        }
        if can_mod && perms.can_ban {
            if ui.button(w::text(t!("Ban from group…"), 13.5, t.danger)).clicked() {
                ui_state.modal = Some(GroupModal::ConfirmBan { group_id: g.id, steam_id: sid, name: name.clone() });
                ui.close();
            }
        }
    });
}

fn server_message_text(state: &State, sender: SteamId, srv: &GroupServerMessage) -> String {
    let who = || {
        let p = state.persona(sender);
        if p.name.is_empty() { sender.to_string() } else { p.display_name() }
    };
    let target = || {
        if srv.account_id_param != 0 {
            let sid = account_to_steam_id(srv.account_id_param);
            let p = state.persona(sid);
            if !p.name.is_empty() {
                return p.display_name();
            }
        }
        srv.string_param.clone()
    };
    match srv.kind {
        1 => t!("{name} renamed the channel to {target}", name = who(), target = srv.string_param),
        2 | 12 => t!("{name} joined the chat", name = who()),
        3 | 13 => t!("{name} left the chat", name = who()),
        4 => t!("{name} was kicked from the chat", name = target()),
        5 | 14 => t!("{name} invited {target}", name = who(), target = target()),
        8 => t!("Invite to {name} was dismissed", name = target()),
        9 => t!("{name} updated the group tagline", name = who()),
        10 => t!("{name} updated the group avatar", name = who()),
        _ => t!("{name} updated the chat", name = who()),
    }
}

/// Extract an invite code from `https://s.team/chat/<code>`, `steamcommunity.com/chat/invite/<code>`, or a raw code.
pub fn parse_invite_code(raw: &str) -> Option<String> {
    let value = raw.trim();
    let valid = |code: &str| {
        !code.is_empty() && code.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'-' || c == b'_')
    };
    if valid(value) {
        return Some(value.to_owned());
    }
    // Never extract a code from an arbitrary site's path, query or fragment.
    let url = match value.split_once("://") {
        Some((scheme, rest)) if scheme.eq_ignore_ascii_case("https") || scheme.eq_ignore_ascii_case("http") => rest,
        Some(_) => return None,
        None => value,
    };
    let (host, path) = url.split(['?', '#']).next()?.split_once('/')?;
    let path = path.trim_end_matches('/');
    let code = if host.eq_ignore_ascii_case("s.team") {
        path.strip_prefix("chat/")?
    } else if host.eq_ignore_ascii_case("steamcommunity.com") || host.eq_ignore_ascii_case("www.steamcommunity.com") {
        path.strip_prefix("chat/invite/")?
    } else {
        return None;
    };
    valid(code).then(|| code.to_owned())
}

fn invite_group(state: &State, id: GroupChatId, room: Option<ChatRoomId>) -> Option<&ChatGroup> {
    let group = state.chat_groups.get(&id)?;
    if group.id != id || id == 0 || !group.effective_permissions(steam_id_to_account(state.steam_id)).can_invite {
        return None;
    }
    if room.is_some_and(|room| unique_room(group, room).is_none_or(|ch| ch.voice_allowed)) {
        return None;
    }
    Some(group)
}

fn current_invitee(state: &State, id: SteamId) -> bool {
    id != 0 && id != state.steam_id && state.friends.get(&id) == Some(&model::Relationship::Friend)
}

fn group_modal_interrupted(events: &[egui::Event]) -> bool {
    events.iter().any(|e| matches!(e, egui::Event::WindowFocused(false)
        | egui::Event::Key { key: Key::Escape, pressed: true, .. }))
}

fn group_online(state: &State) -> bool {
    state.online() && state.steam_id != 0 && state.phase == client::state::Phase::LoggedIn
}

fn modal_target(modal: &GroupModal) -> (u8, GroupChatId, u64) {
    match modal {
        GroupModal::CreateGroup { .. } => (0, 0, 0),
        GroupModal::JoinByLink { .. } => (1, 0, 0),
        GroupModal::InviteFriends { group_id, chat_id, .. } => (2, *group_id, chat_id.unwrap_or(0)),
        GroupModal::GroupSettings { group_id, .. } => (3, *group_id, 0),
        GroupModal::CreateChannel { group_id, .. } => (4, *group_id, 0),
        GroupModal::RenameChannel { group_id, chat_id, .. } => (5, *group_id, *chat_id),
        GroupModal::ConfirmLeave { group_id, .. } => (6, *group_id, 0),
        GroupModal::ConfirmKick { group_id, steam_id, .. } => (7, *group_id, *steam_id),
        GroupModal::ConfirmBan { group_id, steam_id, .. } => (8, *group_id, *steam_id),
    }
}

fn modal_target_current(state: &State, modal: &GroupModal) -> bool {
    let (kind, group, _) = modal_target(modal);
    if kind <= 1 { return session_ready(state); }
    let Some(g) = current_group(state, group) else { return false };
    let perms = group_permissions(state, g);
    match modal {
        GroupModal::InviteFriends { chat_id, .. } => perms.can_invite
            && chat_id.is_none_or(|room| unique_room(g, room).is_some_and(|r| !r.voice_allowed)),
        GroupModal::CreateChannel { .. } => perms.can_create_rename_delete_channel,
        GroupModal::RenameChannel { chat_id, .. } => perms.can_create_rename_delete_channel
            && unique_room(g, *chat_id).is_some_and(|r| !r.voice_allowed),
        GroupModal::ConfirmKick { steam_id, .. } | GroupModal::ConfirmBan { steam_id, .. } => {
            let mut members = g.members.iter().filter(|m| m.steam_id == *steam_id);
            *steam_id != 0 && *steam_id != state.steam_id
                && members.next().is_some_and(|m| m.state == 2 && g.my_rank > m.rank)
                && members.next().is_none()
                && if kind == 7 { perms.can_kick } else { perms.can_ban }
        }
        GroupModal::GroupSettings { .. } | GroupModal::ConfirmLeave { .. } => true,
        _ => false,
    }
}

/// Render every target, but dispatch at most one unban per interaction.
fn unban_rows(
    can_ban: bool, group_id: GroupChatId, targets: impl Iterator<Item = SteamId>,
    client: &impl Sender, mut row_clicked: impl FnMut(SteamId) -> bool,
) {
    if !can_ban { return; }
    let mut selected = None;
    for target in targets {
        if row_clicked(target) && selected.is_none() {
            selected = Some(target);
        }
    }
    if let Some(steam_id) = selected {
        client.send(Command::BanGroupMember { group_id, steam_id, ban: false });
    }
}

/// Group chat modals (Create, Join by link, Invite friends, Settings/Links/Bans, Channels, Confirmations).
pub fn modals(ctx: &egui::Context, t: &Theme, state: &State, client: &impl Sender, ui_state: &mut GroupUiState) {
    ui_state.bind_view(state);
    let Some(mut modal) = ui_state.modal.clone() else { return };
    if !modal_target_current(state, &modal) {
        // A departed group, revoked role, deleted channel or old login
        // must not lend the pending dialog a new target.
        ui_state.modal = None;
        return;
    }
    let (kind, group, target) = modal_target(&modal);
    let scope = super::chat_render::GroupPreviewScope {
        owner: state.steam_id, login: state.launch_epoch, group, room: target, viewport: ctx.viewport_id(),
    };
    let mut close = false;
    let width = (ctx.content_rect().width() - 64.0).clamp(260.0, 460.0);

    // Decide before TextEdit consumes keys or a button sends a command.
    let interrupted = ctx.input(|i| group_modal_interrupted(&i.events));
    let response = ui::widgets::modal(ctx, egui::Id::unique(("group-chat-modal", kind, scope))).show(ctx, |ui| {
        if interrupted {
            ui.disable();
        }
        ui.set_width(width);
        match &mut modal {
            GroupModal::CreateGroup { name, filter, selected } => {
                ui.label(w::text_bold(t!("Create group chat"), 18.0, t.text));
                // A relationship can change while the selected row is hidden by a filter.
                let online = group_online(state);
                let previous = selected.len();
                if online {
                    selected.retain(|id| current_invitee(state, *id));
                } else {
                    ui.label(w::text(t!("You're offline"), 12.0, t.text_dim));
                }
                let removed = previous != selected.len();
                ui.add_space(6.0);
                ui.label(w::text(t!("Group name (optional)"), 12.5, t.text_dim));
                ui.add(egui::TextEdit::singleline(name).desired_width(f32::INFINITY).hint_text(t!("Leave blank for an ad-hoc group"))).with_edit_menu();
                ui.add_space(8.0);
                w::search(ui, t, filter, t!("Search friends to invite"), ui.available_width());
                ui.add_space(6.0);
                let q = filter.trim().to_lowercase();
                egui::ScrollArea::vertical().max_height(220.0).show(ui, |ui| {
                    for f in state.friend_list() {
                        if !matches_local_name(&f, &q) {
                            continue;
                        }
                        if !current_invitee(state, f.steam_id) {
                            continue;
                        }
                        let mut checked = selected.contains(&f.steam_id);
                        if ui.push_id(("create-invitee", state.steam_id, f.steam_id), |ui| {
                            w::check(ui, t, &mut checked, f.display_name())
                        }).inner.changed() {
                            if checked {
                                selected.insert(f.steam_id);
                            } else {
                                selected.remove(&f.steam_id);
                            }
                        }
                    }
                });
                ui.add_space(10.0);
                ui.horizontal(|ui| {
                    let ready = online && !removed && (!selected.is_empty() || !name.trim().is_empty());
                    if ui.add_enabled_ui(ready, |ui| w::button(ui, t, Some(icons::PLUS), t!("Create"), w::Kind::Primary, w::Size::Sm)).inner.clicked() {
                        client.send(Command::CreateChatGroup {
                            name: (!name.trim().is_empty()).then(|| name.trim().to_string()),
                            invitees: selected.iter().copied().collect(),
                        });
                        close = true;
                    }
                    if w::button(ui, t, None, t!("Cancel"), w::Kind::Ghost, w::Size::Sm).clicked() {
                        close = true;
                    }
                });
            }
            GroupModal::JoinByLink { input } => {
                ui.label(w::text_bold(t!("Join group chat"), 18.0, t.text));
                ui.label(w::text(t!("Paste an invite link (s.team/chat/…) or invite code."), 12.5, t.text_dim));
                ui.add_space(8.0);
                let r = ui.add(egui::TextEdit::singleline(input).desired_width(f32::INFINITY).hint_text("https://s.team/chat/…")).with_edit_menu();
                w::autofocus(&r, true);
                ui.add_space(10.0);
                let code = parse_invite_code(input);
                let ready = !interrupted && group_online(state) && code.is_some();
                if !group_online(state) {
                    ui.label(w::text(t!("You're offline"), 12.0, t.text_dim));
                }
                ui.horizontal(|ui| {
                    // Enter on Cancel or while committing an IME candidate is not a join.
                    let submit = r.lost_focus() && !r.changed() && ui.input(|i| {
                        !i.events.iter().any(|event| matches!(event, egui::Event::Ime(_)))
                            && i.events.iter().any(|event| matches!(event, egui::Event::Key {
                                key: Key::Enter, pressed: true, repeat: false, modifiers, ..
                            } if !modifiers.any()))
                    });
                    let clicked = ui.add_enabled_ui(ready, |ui| {
                        w::button(ui, t, Some(icons::USER_PLUS), t!("Join"), w::Kind::Primary, w::Size::Sm)
                    }).inner.clicked();
                    if ready && (clicked || submit) {
                        client.send(Command::JoinChatGroup { group_id: None, chat_id: None, invite_code: code });
                        close = true;
                    }
                    if w::button(ui, t, None, t!("Cancel"), w::Kind::Ghost, w::Size::Sm).clicked() {
                        close = true;
                    }
                });
            }
            GroupModal::InviteFriends { group_id, chat_id, filter } => {
                ui.label(w::text_bold(t!("Invite friends to group"), 18.0, t.text));
                // Recheck the original destination; never fall back to another room.
                let Some(group) = invite_group(state, *group_id, *chat_id) else {
                    ui.label(w::text(t!("Chat unavailable"), 13.0, t.text_dim));
                    close = w::button(ui, t, None, t!("Done"), w::Kind::Ghost, w::Size::Sm).clicked();
                    return;
                };
                let online = group_online(state);
                if !online {
                    ui.label(w::text(t!("You're offline"), 12.0, t.text_dim));
                }
                ui.add_space(6.0);
                w::search(ui, t, filter, t!("Search friends"), ui.available_width());
                ui.add_space(6.0);
                let q = filter.trim().to_lowercase();
                let members: HashSet<SteamId> = group.members.iter().map(|m| m.steam_id).collect();
                egui::ScrollArea::vertical().max_height(240.0).show(ui, |ui| {
                    for f in state.friend_list() {
                        if !current_invitee(state, f.steam_id) || members.contains(&f.steam_id) {
                            continue;
                        }
                        if !matches_local_name(&f, &q) {
                            continue;
                        }
                        ui.horizontal(|ui| {
                            w::avatar(ui, t, &art::avatar(f.avatar_hash.as_deref()), 26.0, None);
                            ui.label(w::text_medium(f.display_name(), 13.5, t.text));
                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                let key = ("invite-friend", state.steam_id, *group_id, *chat_id, f.steam_id);
                                if online && ui.push_id(key, |ui| {
                                    w::button(ui, t, None, t!("Invite"), w::Kind::Secondary, w::Size::Sm)
                                }).inner.clicked() {
                                    client.send(Command::InviteToChatGroup { owner: state.steam_id, group_id: *group_id, chat_id: *chat_id, friend: f.steam_id });
                                }
                            });
                        });
                    }
                });
                ui.add_space(8.0);
                if w::button(ui, t, None, t!("Done"), w::Kind::Ghost, w::Size::Sm).clicked() {
                    close = true;
                }
            }
            GroupModal::GroupSettings { group_id, name, tagline, mute, links_requested, bans_requested } => {
                let Some(g) = state.chat_groups.get(group_id).cloned() else {
                    close = true;
                    return;
                };
                let perms = g.effective_permissions(steam_id_to_account(state.steam_id));
                let online = group_online(state);
                if !online && !state.group_invite_links.contains_key(group_id) {
                    *links_requested = false;
                }
                if online && perms.can_invite && !*links_requested {
                    *links_requested = true;
                    client.send(Command::LoadGroupInviteLinks { group_id: *group_id });
                }
                if online && perms.can_ban && !*bans_requested {
                    *bans_requested = true;
                    client.send(Command::LoadGroupBanList { group_id: *group_id });
                }
                ui.label(w::text_bold(t!("Group settings"), 18.0, t.text));
                ui.add_space(6.0);
                if perms.can_change_tagline_avatar_name || !g.is_saved() {
                    ui.label(w::text(t!("Group name"), 12.5, t.text_dim));
                    ui.add(egui::TextEdit::singleline(name).desired_width(f32::INFINITY)).with_edit_menu();
                    ui.add_space(6.0);
                    ui.label(w::text(t!("Tagline"), 12.5, t.text_dim));
                    ui.add(egui::TextEdit::singleline(tagline).desired_width(f32::INFINITY)).with_edit_menu();
                    ui.add_space(6.0);
                }
                let eligible = online && !interrupted;
                let changed = mute.observe(g.unread_muted, eligible);
                let needs_review = mute.needs_review;
                // A readback change gets a passive frame: a click on the old
                // displayed checkbox must not act on a newly changed value.
                let can_edit = eligible && !changed && !needs_review;
                let mut checked = mute.checked;
                if ui.add_enabled_ui(can_edit, |ui| w::check(ui, t, &mut checked, t!("Mute unread notifications"))).inner.changed() && can_edit {
                    mute.edit(checked);
                }
                if needs_review {
                    ui.label(w::text(t!("Could not verify the notification settings. Review the current values."), 12.0, t.text_dim));
                    if ui.add_enabled_ui(eligible && !changed, |ui| w::button(ui, t, None, t!("Review changes"), w::Kind::Secondary, w::Size::Sm)).inner.clicked() && eligible && !changed {
                        mute.review();
                    }
                }
                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    // Review cannot also submit on the same frame.
                    let save_ready = eligible && !needs_review;
                    if ui.add_enabled_ui(save_ready, |ui| w::button(ui, t, None, t!("Save"), w::Kind::Primary, w::Size::Sm)).inner.clicked() && save_ready {
                        let Ok(mute_command) = mute.take_command(*group_id, g.unread_muted, eligible) else { return; };
                        let trimmed = name.trim();
                        if !trimmed.is_empty() && trimmed != g.name {
                            if !g.is_saved() {
                                client.send(Command::SaveChatGroup { group_id: *group_id, name: trimmed.to_string() });
                            } else if perms.can_change_tagline_avatar_name {
                                client.send(Command::RenameChatGroup { group_id: *group_id, name: trimmed.to_string() });
                            }
                        }
                        if perms.can_change_tagline_avatar_name && tagline.trim() != g.tagline {
                            client.send(Command::SetChatGroupTagline { group_id: *group_id, tagline: tagline.trim().to_string() });
                        }
                        if let Some(command) = mute_command {
                            client.send(command);
                        }
                        close = true;
                    }
                    if w::button(ui, t, None, t!("Close"), w::Kind::Ghost, w::Size::Sm).clicked() {
                        close = true;
                    }
                });
                if perms.can_invite {
                    ui.separator();
                    ui.horizontal(|ui| {
                        ui.label(w::caption_text(t, t!("Invite links")));
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            if !online {
                                ui.label(w::text(t!("You're offline"), 12.0, t.text_dim));
                            } else if w::button(ui, t, Some(icons::PLUS), t!("Create link"), w::Kind::Secondary, w::Size::Sm).clicked() {
                                client.send(Command::CreateGroupInviteLink { group_id: *group_id, chat_id: None, seconds_valid: 86_400 });
                            }
                        });
                    });
                    match state.group_invite_links.get(group_id) {
                        None if !online => {}
                        None => {
                            ui.label(w::text(t!("Loading…"), 12.0, t.text_faint));
                        }
                        Some(Err(e)) => {
                            ui.label(w::text(e, 12.0, t.text_dim));
                        }
                        Some(Ok(links)) => {
                            let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)
                                .map(|d| d.as_secs()).unwrap_or_default();
                            let mut links = active_links(links, now).peekable();
                            if links.peek().is_none() {
                                ui.label(w::text(t!("No active invite links."), 12.0, t.text_faint));
                            } else {
                                egui::ScrollArea::vertical()
                                    .id_salt(("invite-links", state.steam_id, *group_id))
                                    .max_height(180.0)
                                    .show(ui, |ui| {
                                        for link in links {
                                            let url = GroupInviteRef::link_url(&link.code);
                                            ui.push_id(super::chat_render::invite_tag(&link.code), |ui| {
                                                // Reserve both actions before the URL consumes the row on narrow screens.
                                                let row = vec2(ui.available_width(), 24.0);
                                                ui.allocate_ui_with_layout(row, Layout::right_to_left(Align::Center), |ui| {
                                                    let remove = ui.add_enabled_ui(online, |ui| {
                                                        w::icon_button_sized(ui, t, icons::TRASH, t!("Delete link"), false, 0, 24.0)
                                                    }).inner.clicked();
                                                    if online && remove {
                                                        client.send(Command::DeleteGroupInviteLink {
                                                            group_id: *group_id, code: link.code.clone(),
                                                        });
                                                    }
                                                    if w::icon_button_sized(ui, t, icons::COPY, t!("Copy link"), false, 0, 24.0).clicked() {
                                                        ui.ctx().copy_text(url.clone());
                                                    }
                                                    ui.add(egui::Label::new(w::text(&url, 12.5, t.text)).truncate());
                                                });
                                            });
                                        }
                                    });
                            }
                        }
                    }
                }
                if perms.can_ban {
                    if let Some(Ok(bans)) = state.group_bans.get(group_id).filter(|r| !matches!(r, Ok(v) if v.is_empty())) {
                        ui.separator();
                        ui.label(w::caption_text(t, t!("Banned users")));
                        egui::ScrollArea::vertical()
                            .id_salt(("group-bans", state.steam_id, *group_id))
                            .max_height(180.0)
                            .show(ui, |ui| {
                                unban_rows(online && perms.can_ban, *group_id, bans.iter().map(|b| b.steam_id), client, |target| {
                                    let bp = state.persona(target);
                                    let label = if bp.name.is_empty() { target.to_string() } else { bp.display_name() };
                                    ui.push_id(("group-ban", state.steam_id, *group_id, target), |ui| {
                                        ui.allocate_ui_with_layout(vec2(ui.available_width(), 24.0), Layout::right_to_left(Align::Center), |ui| {
                                            let unban = w::button(ui, t, None, t!("Unban"), w::Kind::Secondary, w::Size::Sm).clicked();
                                            ui.add(egui::Label::new(w::text(label, 12.5, t.text)).truncate());
                                            unban
                                        }).inner
                                    }).inner
                                });
                            });
                    }
                }
            }
            GroupModal::CreateChannel { group_id, name, allow_voice } => {
                ui.label(w::text_bold(t!("Create channel"), 18.0, t.text));
                ui.add_space(8.0);
                let r = ui.add(egui::TextEdit::singleline(name).desired_width(f32::INFINITY).hint_text(t!("Channel name"))).with_edit_menu();
                w::autofocus(&r, true);
                ui.add_space(6.0);
                w::check(ui, t, allow_voice, t!("Voice channel"));
                ui.add_space(10.0);
                ui.horizontal(|ui| {
                    let ok = group_online(state) && !name.trim().is_empty();
                    if ui.add_enabled_ui(ok, |ui| w::button(ui, t, None, t!("Create"), w::Kind::Primary, w::Size::Sm)).inner.clicked() {
                        client.send(Command::CreateChatChannel { group_id: *group_id, name: name.trim().to_string(), allow_voice: *allow_voice });
                        close = true;
                    }
                    if w::button(ui, t, None, t!("Cancel"), w::Kind::Ghost, w::Size::Sm).clicked() {
                        close = true;
                    }
                });
            }
            GroupModal::RenameChannel { group_id, chat_id, name } => {
                ui.label(w::text_bold(t!("Rename channel"), 18.0, t.text));
                ui.add_space(8.0);
                let r = ui.add(egui::TextEdit::singleline(name).desired_width(f32::INFINITY)).with_edit_menu();
                w::autofocus(&r, true);
                ui.add_space(10.0);
                ui.horizontal(|ui| {
                    let ok = group_online(state) && !name.trim().is_empty();
                    if ui.add_enabled_ui(ok, |ui| w::button(ui, t, None, t!("Save"), w::Kind::Primary, w::Size::Sm)).inner.clicked() {
                        client.send(Command::RenameChatChannel { group_id: *group_id, chat_id: *chat_id, name: name.trim().to_string() });
                        close = true;
                    }
                    if w::button(ui, t, None, t!("Cancel"), w::Kind::Ghost, w::Size::Sm).clicked() {
                        close = true;
                    }
                });
            }
            GroupModal::ConfirmLeave { group_id, name } => {
                ui.add(egui::Label::new(w::text_bold(t!("Leave {name}?", name = name), 17.0, t.text)).wrap());
                ui.add_space(10.0);
                ui.horizontal(|ui| {
                    if ui.add_enabled_ui(group_online(state), |ui| w::button(ui, t, None, t!("Leave group"), w::Kind::Danger, w::Size::Sm)).inner.clicked() {
                        client.send(Command::LeaveChatGroup { group_id: *group_id });
                        close = true;
                    }
                    if w::button(ui, t, None, t!("Cancel"), w::Kind::Ghost, w::Size::Sm).clicked() {
                        close = true;
                    }
                });
            }
            GroupModal::ConfirmKick { group_id, steam_id, name } => {
                ui.add(egui::Label::new(w::text_bold(t!("Kick {name} from this group?", name = name), 17.0, t.text)).wrap());
                ui.add_space(10.0);
                ui.horizontal(|ui| {
                    if ui.add_enabled_ui(group_online(state), |ui| w::button(ui, t, None, t!("Kick"), w::Kind::Danger, w::Size::Sm)).inner.clicked() {
                        client.send(Command::KickGroupMember { group_id: *group_id, steam_id: *steam_id, expiration_secs: 300 });
                        close = true;
                    }
                    if w::button(ui, t, None, t!("Cancel"), w::Kind::Ghost, w::Size::Sm).clicked() {
                        close = true;
                    }
                });
            }
            GroupModal::ConfirmBan { group_id, steam_id, name } => {
                ui.add(egui::Label::new(w::text_bold(t!("Ban {name} from this group?", name = name), 17.0, t.text)).wrap());
                ui.add_space(10.0);
                ui.horizontal(|ui| {
                    if ui.add_enabled_ui(group_online(state), |ui| w::button(ui, t, None, t!("Ban"), w::Kind::Danger, w::Size::Sm)).inner.clicked() {
                        client.send(Command::BanGroupMember { group_id: *group_id, steam_id: *steam_id, ban: true });
                        close = true;
                    }
                    if w::button(ui, t, None, t!("Cancel"), w::Kind::Ghost, w::Size::Sm).clicked() {
                        close = true;
                    }
                });
            }
        }
    });
    // The overlay reads Escape immediately after drawing chat. Cancel only
    // the top dialog and preserve the existing outside-click behavior.
    close |= response.is_top_modal && !response.any_popup_open
        && !super::chat_render::lightbox_open(ctx)
        && ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, Key::Escape));
    if close {
        ui_state.modal = None;
    } else {
        ui_state.modal = Some(modal);
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn w52_cached_room_switch_reports_one_local_visit_and_keeps_fetch_cache() {
        let mut view = super::GroupUiState::default();
        let a = (8, 9);
        let b = (8, 10);
        let at = std::time::Instant::now();
        view.loaded_channels.insert(a, at);
        view.loaded_channels.insert(b, at);
        assert_eq!(view.history_transition(Some(a), 1), Some(false));
        assert_eq!(view.history_transition(Some(a), 2), None);
        assert_eq!(view.history_transition(Some(b), 2), Some(false));
        assert_eq!(view.history_transition(Some(a), 3), Some(false));
        assert_eq!(view.history_transition(Some(a), 8), Some(true));
        assert_eq!(view.loaded_channels.get(&a), Some(&at));
        assert_eq!(view.loaded_channels.get(&b), Some(&at));
    }
    use super::*;

    struct NoSend;
    impl Sender for NoSend {
        fn send(&self, _: Command) {}
    }

    #[derive(Default)]
    struct BanRecorder(std::cell::RefCell<Vec<Command>>);

    impl Sender for BanRecorder {
        fn send(&self, cmd: Command) { self.0.borrow_mut().push(cmd); }
    }

    fn record_group_mute(draft: &mut GroupMuteDraft, live: bool, eligible: bool, recorder: &BanRecorder) -> bool {
        let Ok(command) = draft.take_command(42, live, eligible) else { return false; };
        if let Some(command) = command { recorder.send(command); }
        true
    }

    #[test]
    fn m47f_group_settings_untouched_readback_mute_is_not_overwritten() {
        let mut draft = GroupMuteDraft::new(false);
        let recorder = BanRecorder::default();
        assert!(draft.observe(true, true));
        assert!(draft.checked);
        assert!(record_group_mute(&mut draft, true, true, &recorder));
        assert!(recorder.0.borrow().is_empty());
    }

    #[test]
    fn m47f_group_settings_untouched_readback_unmute_is_not_overwritten() {
        let mut draft = GroupMuteDraft::new(true);
        let recorder = BanRecorder::default();
        assert!(draft.observe(false, true));
        assert!(!draft.checked);
        assert!(record_group_mute(&mut draft, false, true, &recorder));
        assert!(recorder.0.borrow().is_empty());
    }

    #[test]
    fn m47f_only_explicit_stable_mute_intent_dispatches_once() {
        for initial in [false, true] {
            let mut draft = GroupMuteDraft::new(initial);
            let recorder = BanRecorder::default();
            assert!(!draft.observe(initial, true));
            draft.edit(!initial);
            assert!(record_group_mute(&mut draft, initial, true, &recorder));
            assert!(record_group_mute(&mut draft, initial, true, &recorder));
            assert!(matches!(recorder.0.borrow().as_slice(),
                [Command::SetGroupNotificationPrefs { group_id: 42, unread_muted, desktop_level: None }]
                if *unread_muted == !initial));
        }
    }

    #[test]
    fn m47f_toggle_back_to_observed_cancels_intent() {
        for initial in [false, true] {
            let mut draft = GroupMuteDraft::new(initial);
            let recorder = BanRecorder::default();
            draft.edit(!initial);
            draft.edit(initial);
            assert!(record_group_mute(&mut draft, initial, true, &recorder));
            assert!(recorder.0.borrow().is_empty());
        }
    }

    #[test]
    fn m47f_changed_readback_retires_intent_and_requires_review_both_directions() {
        for initial in [false, true] {
            let mut draft = GroupMuteDraft::new(initial);
            let recorder = BanRecorder::default();
            draft.edit(!initial);
            assert!(draft.observe(!initial, true));
            assert!(draft.needs_review);
            assert!(!record_group_mute(&mut draft, !initial, true, &recorder));
            assert!(draft.observe(initial, true));
            assert_eq!(draft.checked, initial);
            assert!(!record_group_mute(&mut draft, initial, true, &recorder));
            draft.review();
            assert!(record_group_mute(&mut draft, initial, true, &recorder));
            assert!(recorder.0.borrow().is_empty());
            draft.edit(!initial);
            assert!(record_group_mute(&mut draft, initial, true, &recorder));
            assert!(matches!(recorder.0.borrow().as_slice(),
                [Command::SetGroupNotificationPrefs { group_id: 42, unread_muted, desktop_level: None }]
                if *unread_muted == !initial));
        }
    }

    #[test]
    fn m47f_save_boundary_rechecks_latest_even_without_prior_observation() {
        for initial in [false, true] {
            let mut draft = GroupMuteDraft::new(initial);
            let recorder = BanRecorder::default();
            draft.edit(!initial);
            assert!(!record_group_mute(&mut draft, !initial, true, &recorder));
            assert!(draft.needs_review);
            assert!(recorder.0.borrow().is_empty());
        }
    }

    #[test]
    fn m47f_offline_or_interruption_retires_edit_until_fresh_review() {
        let mut draft = GroupMuteDraft::new(false);
        let recorder = BanRecorder::default();
        draft.edit(true);
        assert!(!record_group_mute(&mut draft, false, false, &recorder));
        assert!(draft.needs_review);
        assert!(!record_group_mute(&mut draft, false, true, &recorder));
        draft.review();
        assert!(record_group_mute(&mut draft, false, true, &recorder));
        assert!(recorder.0.borrow().is_empty());
        draft.edit(true);
        assert!(record_group_mute(&mut draft, false, true, &recorder));
        assert!(matches!(recorder.0.borrow().as_slice(),
            [Command::SetGroupNotificationPrefs { group_id: 42, unread_muted: true, desktop_level: None }]));
    }

    #[test]
    fn seventh_ban_row_is_reachable_and_unbans_only_its_target() {
        let client = BanRecorder::default();
        let mut seen = Vec::new();
        unban_rows(true, 42, 101..=109, &client, |target| {
            seen.push(target);
            target == 107
        });
        assert_eq!(seen, (101..=109).collect::<Vec<_>>());
        assert!(matches!(client.0.borrow().as_slice(),
            [Command::BanGroupMember { group_id: 42, steam_id: 107, ban: false }]));
    }

    #[test]
    fn missing_ban_permission_draws_no_actions_and_sends_no_unban() {
        let client = BanRecorder::default();
        unban_rows(false, 42, 101..=109, &client, |_| panic!("unexpected action"));
        assert!(client.0.borrow().is_empty());
    }

    #[test]
    fn voice_status_keys_exist_in_all_shipped_translations() {
        // English is the literal fallback; do not mutate global locale in parallel tests.
        for table in [
            include_str!("../../../../crates/i18n/locales/es.toml"),
            include_str!("../../../../crates/i18n/locales/fr.toml"),
            include_str!("../../../../crates/i18n/locales/ru.toml"),
            include_str!("../../../../crates/i18n/locales/zh-CN.toml"),
        ] {
            for key in ["Voice channel", "{n} in voice", "Read-only"] {
                let prefix = format!("\"{key}\" = ");
                let translation = table.lines().find_map(|line| line.strip_prefix(&prefix)).unwrap();
                assert!(translation.trim_matches('"').trim().len() > 0);
                if key.contains("{n}") { assert_eq!(translation.matches("{n}").count(), 1); }
            }
        }
    }

    fn access_state(history: bool, chat: bool) -> State {
        let mut state = State::default();
        state.steam_id = 76561197960265729;
        state.phase = client::state::Phase::LoggedIn;
        state.launch_epoch = 9;
        state.link = client::Link::Online;
        state.chat_groups.insert(42, ChatGroup {
            id: 42, full_loaded: true, default_chat_id: 2, my_rank: 20,
            my_role_ids: vec![1], role_actions: vec![model::ChatRoleActions {
                role_id: 1, can_chat: chat, can_view_history: history, ..Default::default()
            }],
            rooms: vec![model::ChatRoomChannel { id: 2, time_last_message: 2,
                unread: 1, ..Default::default() }],
            ..Default::default()
        });
        state
    }

    #[test]
    fn w52_notice_receipt_requires_actual_group_feed_and_retires_on_selection() {
        use crate::app::VisibleChatTarget as Target;
        let mut state = access_state(true, true);
        state.connection_attempt_floor = 1;
        state.group_text_roster.entry(42).or_default().insert(2);
        state.group_messages.insert((42, 2), Vec::new());
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let t = Theme::default();
        let client = BanRecorder::default();
        let mut view = GroupUiState { show_members: false, ..Default::default() };
        let mut actions = Vec::new();
        let viewport = egui::ViewportId::ROOT;
        let mut raw = egui::RawInput {
            screen_rect: Some(Rect::from_min_size(pos2(0.0, 0.0), vec2(840.0, 600.0))),
            focused: true, ..Default::default()
        };
        raw.viewports.insert(viewport, egui::ViewportInfo { focused: Some(true), minimized: Some(false), ..Default::default() });
        let mut visit = 0;
        let mut out = ctx.run_ui(raw.clone(), |ui| {
            visit = ui.ctx().cumulative_frame_nr();
            group_view(ui, &t, &state, &client, 42, &mut view, &mut actions, false, 400.0);
        });
        textures.finish(&mut out);
        assert!(view.notice_visible(&state, &ctx, 42, Target::Group(42, 2), viewport, visit, true));
        assert!(!view.notice_visible(&state, &ctx, 42, Target::Group(42, 3), viewport, visit, true));
        assert!(view.notice_visible(&state, &ctx, 42, Target::Group(42, 2), viewport, visit, true));
        view.chat_id = Some(3); // changed before its own feed is ever painted
        assert!(!view.notice_visible(&state, &ctx, 42, Target::Group(42, 3), viewport, visit, true));
        view.chat_id = Some(2);
        assert!(!view.notice_visible(&state, &ctx, 42, Target::Group(42, 2), viewport, visit, true));
        state.chat_groups.get_mut(&42).unwrap().role_actions[0].can_view_history = false;
        let mut out = ctx.run_ui(raw, |ui| {
            visit = ui.ctx().cumulative_frame_nr();
            group_view(ui, &t, &state, &client, 42, &mut view, &mut actions, false, 400.0);
        });
        textures.finish(&mut out);
        assert!(!view.notice_visible(&state, &ctx, 42, Target::Group(42, 2), viewport, visit, true));
        assert!(!actions.iter().any(|a| matches!(a, Action::MarkGroupRead { .. })));
    }

    #[test]
    fn w52_access_chat_denied_history_never_loads_or_acknowledges_cached_room() {
        let mut state = access_state(false, true);
        let message = GroupMessage {
            group_id: 42, chat_id: 2, from: 76561197960265730, text: "synthetic hidden history".into(),
            time: 2, ordinal: 1, invite: None, group_invite: None, deleted: false, server_msg: None,
            reactions: vec![], mentioned_me: false, media: vec![],
        };
        state.group_messages.insert((42, 2), vec![message]);
        state.group_more_history.insert((42, 2), true);
        let perms = group_permissions(&state, state.chat_groups.get(&42).unwrap());
        assert!(perms.can_chat && !perms.can_view_history);
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let t = Theme::default();
        let client = BanRecorder::default();
        let mut view = GroupUiState { show_members: false, ..Default::default() };
        let mut actions = Vec::new();
        let mut out = ctx.run_ui(Default::default(), |ui| {
            group_view(ui, &t, &state, &client, 42, &mut view, &mut actions, true, 300.);
        });
        textures.finish(&mut out);
        assert!(view.loaded_channels.is_empty());
        assert!(!client.0.borrow().iter().any(|c| matches!(c, Command::LoadGroupHistory { .. })));
        assert!(!actions.iter().any(|a| matches!(a, Action::MarkGroupRead { .. })));
        // Chat and history are not equivalent. Upon an actual history
        // grant the normal history path is reachable, using the fake sender.
        state.chat_groups.get_mut(&42).unwrap().role_actions[0].can_view_history = true;
        let mut out = ctx.run_ui(Default::default(), |ui| {
            group_view(ui, &t, &state, &client, 42, &mut view, &mut actions, true, 300.);
        });
        textures.finish(&mut out);
        assert!(view.loaded_channels.contains_key(&(42, 2)));
        assert!(client.0.borrow().iter().any(|c| matches!(c, Command::LoadGroupHistory { group_id: 42, chat_id: 2, .. })));
    }

    #[test]
    fn w52_access_chat_same_owner_new_login_and_revoked_room_or_role_retire_old_actions() {
        let mut state = access_state(true, true);
        let mut view = GroupUiState::default();
        view.bind_view(&state);
        view.input.select(state.steam_id, (42, 2)).push_str("synthetic draft");
        view.open_join_link();
        view.bind_view(&state);
        assert!(view.modal.is_some());
        assert_eq!(view.input.select(state.steam_id, (42, 2)).as_str(), "synthetic draft");
        state.launch_epoch += 1;
        view.bind_view(&state);
        assert!(view.modal.is_none());
        assert!(view.input.select(state.steam_id, (42, 2)).is_empty());

        let leave = GroupModal::ConfirmLeave { group_id: 42, name: "Fixture".into() };
        assert!(modal_target_current(&state, &leave));
        let rename = GroupModal::RenameChannel { group_id: 42, chat_id: 2, name: "Fixture".into() };
        assert!(!modal_target_current(&state, &rename));
        state.chat_groups.get_mut(&42).unwrap().role_actions[0].can_create_rename_delete_channel = true;
        assert!(modal_target_current(&state, &rename));
        let group = state.chat_groups.get_mut(&42).unwrap();
        group.rooms.push(model::ChatRoomChannel { id: 2, voice_allowed: true, ..Default::default() });
        assert_eq!(selected_text_room(group, Some(2)), None);
        assert!(!modal_target_current(&state, &rename));
        state.chat_groups.remove(&42);
        assert!(!modal_target_current(&state, &leave));
    }

    #[test]
    fn w52_access_chat_message_identity_uses_source_not_position_and_never_groups_backwards() {
        let mut m = GroupMessage {
            group_id: 42, chat_id: 2, from: 11, text: "synthetic".into(), time: 500, ordinal: 3,
            invite: None, group_invite: None, deleted: false, server_msg: None,
            reactions: vec![], mentioned_me: false, media: vec![],
        };
        let parent = egui::Id::new("fixture-room");
        let id = message_widget_id(parent, &m);
        assert!(!same_message_group(Some((11, 501)), &m));
        assert!(same_message_group(Some((11, 200)), &m));
        assert!(!same_message_group(Some((11, 199)), &m));
        assert!(!same_message_group(Some((12, 500)), &m));
        m.text.push_str(" changed");
        assert_ne!(message_widget_id(parent, &m), id);
        m.text = "synthetic".into();
        m.ordinal = 4;
        assert_ne!(message_widget_id(parent, &m), id);
    }

    #[test]
    fn voice_rooms_never_bind_a_text_draft_or_fallback_to_a_voice_default() {
        let mut group = ChatGroup { id: 42, default_chat_id: 7,
            active_voice_member_count: 13, rooms: vec![
                model::ChatRoomChannel { id: 7, voice_allowed: true, ..Default::default() }
            ], ..Default::default() };
        assert!(voice_summary(&group).unwrap().contains("13"));
        assert_eq!(selected_text_room(&group, Some(7)), None);
        group.rooms.push(model::ChatRoomChannel { id: 2, ..Default::default() });
        assert_eq!(selected_text_room(&group, Some(7)), Some(2));
        let mut ui = GroupUiState::default();
        ui.bind_view_owner(10);
        ui.open_join_link();
        ui.input.select(10, (42, 2)).push_str("unsent");
        ui.bind_view_owner(10); // Same-owner reconnect keeps drafts.
        assert!(ui.input.select(10, (43, 2)).is_empty());
        assert_eq!(ui.input.select(10, (42, 2)).as_str(), "unsent");
        ui.bind_view_owner(11);
        assert!(ui.modal.is_none());
        assert!(ui.input.select(11, (42, 2)).is_empty());
    }

    fn group_feed_row(time: u64, ordinal: u32, text: &str) -> GroupMessage {
        GroupMessage {
            group_id: 42, chat_id: 2, from: 76561197960265730, time, ordinal,
            text: text.into(), invite: None, group_invite: None, deleted: false,
            server_msg: None, reactions: vec![], mentioned_me: false, media: vec![],
        }
    }

    #[test]
    fn w53_prepend_restores_confirmed_row_not_screen_offset() {
        let anchor = ReadingAnchor { row: (20, 2), y: -7.0, offset: 140.0, awaiting_history: false };
        assert_eq!(anchor.correction((19, 2), 23.0, 140.0), None);
        assert_eq!(anchor.correction((20, 2), 53.0, 140.0), Some(-60.0));
        assert_eq!(anchor.correction((20, 2), -7.0, 140.0), None);
        assert_eq!(anchor.correction((20, 2), 53.0, 145.0), None);
        assert_eq!(ReadingAnchor { awaiting_history: true, ..anchor }.correction((20, 2), 53.0, 0.0),
            Some(-60.0));
    }

    #[test]
    fn w53_unread_divider_needs_peer_row_beyond_confirmed_watermark() {
        let owner = 76561197960265729;
        let mut row = group_feed_row(20, 1, "synthetic row");
        assert!(!group_unread_boundary(None, owner, &row));
        assert!(!group_unread_boundary(Some(20), owner, &row));
        assert!(group_unread_boundary(Some(19), owner, &row));
        assert!(!group_unread_boundary(Some(19), row.from, &row));
        row.deleted = true;
        assert!(!group_unread_boundary(Some(19), owner, &row));
        row.deleted = false;
        row.ordinal = 0;
        assert!(!group_unread_boundary(Some(19), owner, &row));
    }

    #[test]
    fn w53_group_view_reconnect_reloads_recent_and_ack_requires_actual_tail() {
        let mut state = access_state(true, true);
        let room = (42, 2);
        state.group_text_roster.entry(room.0).or_default().insert(room.1);
        state.group_messages.insert(room, vec![group_feed_row(1, 1, "synthetic older row")]);
        let mut view = GroupUiState { show_members: false, ..Default::default() };
        let t = Theme::default();
        let ctx = egui::Context::default();
        let client = BanRecorder::default();
        let mut raw = egui::RawInput {
            screen_rect: Some(Rect::from_min_size(pos2(0.0, 0.0), vec2(840.0, 600.0))),
            focused: true, ..Default::default()
        };
        raw.viewports.insert(egui::ViewportId::ROOT, egui::ViewportInfo {
            focused: Some(true), minimized: Some(false), ..Default::default()
        });
        let paint = |state: &State, view: &mut GroupUiState| {
            let mut actions = Vec::new();
            for _ in 0..3 {
                actions.clear();
                let mut out = ctx.run_ui(raw.clone(), |ui| {
                    group_view(ui, &t, state, &client, 42, view, &mut actions, false, 400.0);
                });
                crate::test_textures::finish_frame(&ctx, &mut out);
            }
            actions.into_iter().any(|a| matches!(a, Action::MarkGroupRead { group_id: 42, chat_id: 2 }))
        };
        assert!(!paint(&state, &mut view));
        view.input.select(state.steam_id, room).push_str("retryable");
        state.link = client::Link::Reconnecting { attempt: 1, retry_in: 5 };
        assert!(!paint(&state, &mut view));
        assert_eq!(view.input.select(state.steam_id, room).as_str(), "retryable");
        assert!(view.loaded_channels.is_empty());
        state.link = client::Link::Online;
        state.group_messages.insert(room, vec![group_feed_row(1, 1, "older"), group_feed_row(2, 2, "")]);
        assert!(!paint(&state, &mut view)); // summary matches, but the tail was not drawn.
        let reads = client.0.borrow().iter().filter(|c| matches!(c,
            Command::LoadGroupHistory { group_id: 42, chat_id: 2, before: None })).count();
        assert_eq!(reads, 2);
        state.group_messages.insert(room, vec![group_feed_row(1, 1, "older"), group_feed_row(2, 2, "new")]);
        assert!(paint(&state, &mut view));
    }

    #[test]
    fn w53_group_draft_is_retained_until_matching_definitive_acceptance() {
        let mut view = GroupUiState::default();
        let state = access_state(true, true);
        view.bind_view(&state);
        let a = (42, 2);
        let b = (42, 3);
        let draft = view.input.select(state.steam_id, a);
        draft.push_str("retryable");
        assert!(!settle_group_send(SendStatus::Pending, draft, &mut view.send_feedback, a));
        assert_eq!(draft.as_str(), "retryable");
        assert!(settle_group_send(SendStatus::Unconfirmed, draft, &mut view.send_feedback, a));
        assert_eq!(view.send_feedback.get(&a), Some(&GroupSendFeedback::Unconfirmed));
        assert_eq!(view.send_feedback.get(&b), None);
        view.input.select(state.steam_id, b).push_str("other room");
        let draft = view.input.select(state.steam_id, a);
        assert_eq!(draft.as_str(), "retryable");
        assert!(settle_group_send(SendStatus::Accepted, draft, &mut view.send_feedback, a));
        assert!(draft.is_empty());
        assert_eq!(view.input.select(state.steam_id, b).as_str(), "other room");
    }

    #[test]
    fn reading_older_messages_does_not_acknowledge_the_unseen_tail() {
        assert!(!group_tail_readable(8, 2, 9, 0, 0.0));
        assert!(!group_tail_readable(9, 2, 9, 0, 50.0));
        assert!(group_tail_readable(9, 2, 9, 0, 0.0));
        assert!(group_tail_readable(9, 2, 9, 0, -20.0));
    }

    #[test]
    fn invite_lookup_never_polls_or_consumes_offline_open() {
        let start = std::time::Instant::now();
        let pending = Some(PendingInvite(start));
        assert_eq!(invite_lookup(false, None, start), InviteLookup::Offline);
        assert_eq!(invite_lookup(true, None, start), InviteLookup::Load);
        assert_eq!(invite_lookup(true, pending, start), InviteLookup::Wait(std::time::Duration::from_secs(30)));
        assert_eq!(invite_lookup(true, pending, start + std::time::Duration::from_secs(30)), InviteLookup::Retry);
    }

    #[test]
    fn group_invite_expiration_respects_unset_deadline() {
        assert!(!invite_expired(0, 200));
        assert!(!invite_expired(200, 199));
        assert!(invite_expired(200, 200));
        assert!(invite_expired(200, 201));
    }

    #[test]
    fn w43_group_member_widget_tracks_identity_not_position_or_name() {
        let panel = egui::Id::new("fixture-members");
        let old_order = [12, 40].map(|member| member_row_id(panel, 1, 2, 3, member));
        let new_order = [40, 10, 12].map(|member| member_row_id(panel, 1, 2, 3, member));
        assert_eq!(old_order[0], new_order[2]);
        assert_eq!(old_order[1], new_order[0]);
        assert_ne!(new_order[0], new_order[1]);
        assert_ne!(new_order[1], new_order[2]);
        assert_ne!(old_order[0], member_row_id(panel, 2, 2, 3, 12));
        assert_ne!(old_order[0], member_row_id(panel, 1, 3, 3, 12));
        assert_ne!(old_order[0], member_row_id(panel, 1, 2, 4, 12));
    }

    #[test]
    fn member_search_cannot_follow_a_group_or_owner_switch() {
        let mut ui = GroupUiState::default();
        for (owner, group) in [(1, 42), (1, 43), (2, 43)] {
            ui.bind_member_filter(owner, group);
            assert!(ui.member_filter.is_empty() && ui.last_search.is_none());
            ui.member_filter = "玩家".into();
            ui.last_search = Some("玩家".into());
            ui.bind_member_filter(owner, group);
            assert_eq!(ui.member_filter, "玩家");
            assert_eq!(ui.last_search.as_deref(), Some("玩家"));
        }
    }


    #[test]
    fn m29zt_group_same_second_ack_requires_summary_sender() {
        let ctx = egui::Context::default();
        let client = BanRecorder::default();
        let theme = Theme::default();
        let mut state = access_state(true, true);
        state.group_text_roster.entry(42).or_default().insert(2);
        state.group_more_history.insert((42, 2), false);
        let mut view = GroupUiState { show_members: false, ..Default::default() };
        let peer = steam_id_to_account(group_feed_row(2, 1, "fixture").from);
        let mut check = |sender: u32, time: u64, visible: bool, focused: bool| {
            state.chat_groups.get_mut(&42).unwrap().rooms[0].accountid_last_message = sender;
            state.group_messages.insert((42, 2), vec![group_feed_row(time, 1, "synthetic tail")]);
            let mut actions = Vec::new();
            for _ in 0..3 {
                let mut raw = egui::RawInput { focused,
                    screen_rect: Some(Rect::from_min_size(pos2(0.0, 0.0), vec2(800.0, 600.0))),
                    ..Default::default() };
                raw.viewports.insert(egui::ViewportId::ROOT, egui::ViewportInfo {
                    focused: Some(focused), minimized: Some(false), ..Default::default() });
                let mut out = ctx.run_ui(raw, |ui| {
                    actions.clear();
                    if !visible { ui.set_clip_rect(Rect::from_min_size(ui.min_rect().min, vec2(800.0, 1.0))); }
                    group_view(ui, &theme, &state, &client, 42, &mut view, &mut actions, false, 400.0);
                });
                crate::test_textures::finish_frame(&ctx, &mut out);
            }
            actions
        };
        assert!(check(peer + 1, 2, true, true).is_empty());
        for (sender, time) in [(peer, 2), (0, 2), (peer + 1, 3)] {
            assert!(matches!(check(sender, time, true, true).as_slice(),
                [Action::MarkGroupRead { group_id: 42, chat_id: 2 }]));
        }
        assert!(check(peer, 1, true, true).is_empty());
        assert!(check(peer, 2, false, true).is_empty());
        assert!(check(peer, 2, true, false).is_empty());
    }

    #[test]
    fn m29zt_group_prepend_respects_transcript_input_owner() {
        use egui::{Event, MouseWheelSource, MouseWheelUnit, PointerButton, TouchPhase};
        #[derive(Clone, Copy, Debug)]
        enum Input { MemberWheel, MemberDrag, ComposerClick, FeedClick, CoveredWheel, DisabledWheel, FeedWheel, ContentDragOut, BarDragOut }
        use Input::*;
        let button = |pos, pressed| Event::PointerButton { pos, button: PointerButton::Primary,
            pressed, modifiers: egui::Modifiers::NONE };
        let touch = |pos, phase| Event::Touch { device_id: egui::TouchDeviceId(7), id: egui::TouchId(1),
            phase, pos, force: None };
        let wheel = || Event::MouseWheel { unit: MouseWheelUnit::Point, delta: vec2(0.0, -6.0),
            phase: TouchPhase::Move, source: MouseWheelSource::Trackpad, modifiers: egui::Modifiers::NONE };

        for input in [MemberWheel, MemberDrag, ComposerClick, FeedClick, CoveredWheel, DisabledWheel, FeedWheel, ContentDragOut, BarDragOut] {
            let ctx = egui::Context::default();
            let client = BanRecorder::default();
            let theme = Theme::default();
            let mut state = access_state(true, true);
            let room = (42, 2);
            let before = (100u32, 1u32);
            state.group_text_roster.entry(42).or_default().insert(2);
            state.group_more_history.insert(room, false);
            state.group_history_frontiers.insert(room, (100, 1));
            state.group_messages.insert(room, (100..170).map(|n| group_feed_row(n, 1, "fixture row")).collect());
            state.chat_groups.get_mut(&42).unwrap().members = (10..45u32).map(|a|
                ChatGroupMember { steam_id: account_to_steam_id(a), rank: 10, state: 2, ..Default::default() }).collect();
            let mut view = GroupUiState { chat_id: Some(2), ..Default::default() };
            let mut frame_nr = 0u32;
            let disabled = std::cell::Cell::new(false);
            let cover = std::cell::Cell::new(None::<egui::Pos2>);
            let cover_id = egui::Id::new("fixture-transcript-cover");
            // Exercise the real feed/composer and member list. Only the actor's
            // scoped Ready receipt is injected; the actual frontier must advance.
            let mut paint = |state: &State, view: &mut GroupUiState, ready: bool, events: Vec<Event>| {
                frame_nr += 1;
                let raw = egui::RawInput { time: Some(f64::from(frame_nr) / 60.0), events,
                    screen_rect: Some(Rect::from_min_size(pos2(0.0, 0.0), vec2(860.0, 600.0))),
                    ..Default::default() };
                let mut feed_id = None;
                let mut out = ctx.run_ui(raw, |ui| {
                    let g = &state.chat_groups[&42];
                    let perms = group_permissions(state, g);
                    let mut actions = Vec::new();
                    ui.horizontal_top(|ui| {
                        ui.allocate_ui_with_layout(vec2(420., 370.), Layout::top_down(Align::Min), |ui| {
                            ui.set_width(420.);
                            if disabled.get() { ui.disable(); }
                            feed_id = Some(message_feed(ui, &theme, state, &client, g, 2, &perms, view,
                                &mut actions, 370., false, None, |cursor| {
                                    assert_eq!(cursor, before);
                                    ready.then_some((7, client::GroupHistoryStatus::Ready))
                                }));
                        });
                        ui.allocate_ui_with_layout(vec2(195., 370.), Layout::top_down(Align::Min), |ui| {
                            ui.set_width(195.);
                            member_list(ui, &theme, state, &client, g, &perms, view, &mut actions, 370.);
                        });
                    });
                    if let Some(at) = cover.get() {
                        egui::Area::new(cover_id).order(egui::Order::Foreground).movable(false)
                            .fixed_pos(at - vec2(24., 24.)).show(ui.ctx(), |ui| {
                                ui.allocate_exact_size(vec2(48., 48.), Sense::click_and_drag());
                            });
                    }
                });
                crate::test_textures::finish_frame(&ctx, &mut out);
                feed_id.unwrap()
            };
            // Advertise an actual touch source so egui's default touch-only
            // content drag is registered on the warm-up frames, without forcing capture.
            let seed = pos2(820., 540.);
            paint(&state, &mut view, false, vec![touch(seed, TouchPhase::Start)]);
            paint(&state, &mut view, false, vec![touch(seed, TouchPhase::End)]);
            let id = paint(&state, &mut view, false, vec![]);
            let bar = ctx.read_response(id.with(1_usize)).expect("visible vertical scrollbar").rect;
            let handle = bar.center();
            paint(&state, &mut view, false, vec![Event::PointerMoved(handle), button(handle, true)]);
            paint(&state, &mut view, false, vec![button(handle, false)]);
            for _ in 0..3 { paint(&state, &mut view, false, vec![]); }
            let saved = *view.reading_anchors.values().next().expect("settled mid-feed row");
            let peer = state.group_messages.get(&room).expect("synthetic chat room history")[0].from;
            assert!(saved.offset > 100. && saved.row.0 > 100, "{input:?}");
            view.history_prepend = Some(DesktopPrependAnchor { before, previous: None,
                row: (saved.row.0, saved.row.1, peer), inset: saved.y, requested: std::time::Instant::now() });
            let feed_pos = pos2(bar.left() - 36., bar.center().y);
            let member = pos2(bar.right() + 95., bar.center().y);
            let composer = pos2(feed_pos.x - 150., bar.bottom() + 26.);
            let origin = match input {
                MemberWheel | MemberDrag => member, ComposerClick => composer, BarDragOut => handle, _ => feed_pos,
            };
            if matches!(input, CoveredWheel) {
                cover.set(Some(origin));
                for _ in 0..2 { paint(&state, &mut view, false, vec![]); }
                assert_eq!(ctx.layer_id_at(origin).map(|layer| layer.id), Some(cover_id));
            }
            disabled.set(matches!(input, DisabledWheel));
            paint(&state, &mut view, false, vec![Event::PointerMoved(origin)]);
            if matches!(input, MemberDrag | ContentDragOut | BarDragOut | ComposerClick | FeedClick) {
                paint(&state, &mut view, false, vec![button(origin, true)]);
                assert!(view.history_prepend.is_some(), "press without vertical movement: {input:?}");
            }
            let manual = matches!(input, FeedWheel | ContentDragOut | BarDragOut);
            let mut earlier: Vec<_> = (70..100).map(|n| group_feed_row(n, 1, "fixture row")).collect();
            earlier.append(state.group_messages.get_mut(&room).unwrap());
            state.group_messages.insert(room, earlier);
            state.group_history_frontiers.insert(room, (70, 1));
            let events = match input {
                FeedWheel | MemberWheel | CoveredWheel | DisabledWheel => vec![wheel()],
                MemberDrag => vec![Event::PointerMoved(pos2(feed_pos.x, origin.y - 18.))],
                ContentDragOut | BarDragOut => vec![Event::PointerMoved(pos2(member.x, origin.y - 18.))],
                ComposerClick | FeedClick => vec![button(origin, false)],
            };
            paint(&state, &mut view, true, events);
            assert!(view.history_prepend.is_none(), "consume receipt or cede to feed: {input:?}");
            if matches!(input, ContentDragOut | BarDragOut) {
                let captured = if matches!(input, BarDragOut) { id.with(1_usize) } else { id.with("area") };
                assert_eq!(ctx.dragged_id(), Some(captured), "real capture across sidebar: {input:?}");
            }
            let offset = || egui::scroll_area::State::load(&ctx, id).unwrap().clamped_offset().y;
            let event_offset = offset();
            if !manual {
                // With egui 0.37's default animated ScrollArea, even a zero-duration
                // scroll_with_delta installs a target in end(); the next begin commits it.
                assert!((event_offset - saved.offset).abs() <= 1., "target is staged: {input:?}");
            }
            paint(&state, &mut view, true, vec![]);
            // User-owned motion is visible on its event. Prepend-owned motion is
            // visible at target commit. Retain the original three quiet paints in all.
            let once = if manual { event_offset } else { offset() };
            // Keep the held drag still; this isolates any second correction from
            // release velocity. The same actor receipt must never scroll twice.
            for _ in 0..2 { paint(&state, &mut view, true, vec![]); }
            let settled = *view.reading_anchors.values().next().expect("stable visible row");
            if manual {
                assert!((once - saved.offset).abs() > 0.5, "real user scroll was applied: {input:?}");
                assert!(settled.row.0 < saved.row.0, "must not jump to the old page anchor: {input:?}");
            } else {
                assert_eq!(settled.row, saved.row, "{input:?}");
                assert!((settled.y - saved.y).abs() <= 1., "old row inset: {input:?}");
                assert!(once > saved.offset + 50., "one real prepend compensation: {input:?}");
            }
            assert!((offset() - once).abs() <= 1., "no second correction: {input:?}");
        }
    }

    #[test]
    fn m29l_desktop_prepend_offset_targets_only_the_exact_row() {
        let anchor = DesktopPrependAnchor { before: (30, 2), previous: Some(1),
            row: (30, 2, 5), inset: 12.5, requested: std::time::Instant::now() };
        assert_eq!(anchor.delta((30,2,5),112.5),Some(-100.0));
        assert_eq!(anchor.delta((30,2,8),112.5),None);
        assert_eq!(anchor.delta((30,2,5),f32::NAN),None);
    }

    #[test]
    fn m29zg_history_prepend_owns_correction_without_double_scroll() {
        let read = ReadingAnchor { row: (30, 2), y: -5.0, offset: 80.0, awaiting_history: false };
        let page = DesktopPrependAnchor { before: (30, 2), previous: Some(1),
            row: (30, 2, 5), inset: -5.0, requested: std::time::Instant::now() };
        assert_eq!(desktop_group_history_delta(Some(page), Some(read), true, (30,2,5), 95.0, 80.0), Some((-100.0, true)));
        assert_eq!(desktop_group_history_delta(Some(page), Some(read), true, (30,2,8), 95.0, 80.0), None);
        assert_eq!(desktop_group_history_delta(None, Some(read), true, (30,2,5), 95.0, 80.0), None);
        assert_eq!(desktop_group_history_delta(None, Some(read), false, (30,2,5), 95.0, 80.0), Some((-100.0, false)));
    }

    #[test]
    fn m29l_local_history_click_wait_latches_until_receipt_or_visit_changes() {
        let mut view = GroupUiState::default();
        let mut state = State::default();
        state.phase = client::state::Phase::LoggedIn;
        state.link = client::Link::Online;
        state.steam_id = 7;
        view.chat_id = Some(9);
        let channel = (8, 9);
        view.history_dispatches.insert(None, (std::time::Instant::now(), None));
        assert!(view.history_pending(&state, channel, None));
        // A different painted visit retires pending UI input, not the
        // authenticated transcript or unsent draft.
        view.observe_history_view(&state, Some(channel), 1);
        assert!(!view.history_pending(&state, channel, None));
        state.link = client::Link::Offline;
        view.history_dispatches.insert(None, (std::time::Instant::now(), None));
        assert!(!view.history_pending(&state, channel, None));
    }

    #[test]
    fn group_history_distinguishes_missing_offline_and_empty() {
        use client::Link;
        assert_eq!(empty_feed_labels(Link::Online, false).0, t!("Still waiting for chat history"));
        assert_eq!(empty_feed_labels(Link::Online, true).0, t!("No messages yet"));
        assert_eq!(empty_feed_labels(Link::Offline, true).0, t!("You're offline"));
        assert_eq!(empty_feed_labels(Link::Reconnecting { attempt: 1, retry_in: 4 }, false).0, t!("Reconnecting…"));
    }

    #[test]
    fn group_cancel_precedes_join_in_same_frame() {
        let key = |key| egui::Event::Key {
            key, physical_key: None, pressed: true, repeat: false, modifiers: egui::Modifiers::NONE,
        };
        assert!(!group_modal_interrupted(&[key(Key::Enter)]));
        assert!(group_modal_interrupted(&[key(Key::Enter), key(Key::Escape)]));
        assert!(group_modal_interrupted(&[key(Key::Escape), key(Key::Enter)]));
        assert!(group_modal_interrupted(&[egui::Event::WindowFocused(false), egui::Event::WindowFocused(true), key(Key::Enter)]));
    }

    #[test]
    fn group_writes_require_current_online_identity() {
        let mut state = State::default();
        state.link = client::Link::Online;
        state.phase = client::state::Phase::LoggedIn;
        assert!(!group_online(&state));
        state.steam_id = 7;
        assert!(group_online(&state));
        state.link = client::Link::Offline;
        assert!(!group_online(&state));
        state.link = client::Link::Online;
        state.phase = client::state::Phase::LoggedOut;
        assert!(!group_online(&state));
    }

    #[test]
    fn creation_rechecks_filtered_invitees_after_relation_changes() {
        use model::Relationship;
        let mut state = State::default();
        state.steam_id = 7;
        let mut selected = HashSet::from([0, 7, 8, 9, 10]);
        for id in &selected {
            state.friends.insert(*id, Relationship::Friend);
        }
        state.friends.insert(9, Relationship::Blocked);
        state.friends.remove(&10);
        selected.retain(|id| current_invitee(&state, *id));
        assert_eq!(selected, HashSet::from([8]));
    }

    #[test]
    fn invite_target_is_rechecked_after_room_or_role_changes() {
        let mut state = State::default();
        state.steam_id = 7;
        state.chat_groups.insert(8, ChatGroup {
            id: 8, my_rank: 50, name: "sample".into(),
            rooms: vec![model::ChatRoomChannel { id: 9, ..Default::default() }],
            ..Default::default()
        });
        assert!(invite_group(&state, 8, Some(9)).is_some());
        state.chat_groups.get_mut(&8).unwrap().rooms.clear();
        assert!(invite_group(&state, 8, Some(9)).is_none());
        assert!(invite_group(&state, 8, None).is_some());
        state.chat_groups.get_mut(&8).unwrap().my_rank = 10;
        assert!(invite_group(&state, 8, None).is_none());
        state.chat_groups.remove(&8);
        assert!(invite_group(&state, 8, None).is_none());
    }

    #[test]
    fn invite_list_skips_expired_links_before_display() {
        let links: Vec<_> = (0..9).map(|n| model::GroupInviteLink {
            code: n.to_string(), creator: 7, chat_id: 0, expires: if n == 0 { 0 } else { n },
        }).collect();
        let codes: Vec<_> = active_links(&links, 6).map(|l| l.code.as_str()).collect();
        assert_eq!(codes, ["0", "7", "8"]);
    }

    #[test]
    fn local_member_lookup_accepts_nickname_and_public_name() {
        let p = Persona {
            steam_id: 908, name: "Player One".into(), nickname: Some("夜航🌙".into()),
            ..Default::default()
        };
        for q in ["夜航", "🌙", "player one", "908"] {
            assert!(matches_local_name(&p, q));
        }
        assert!(!matches_local_name(&p, "other"));
    }

    #[test]
    fn parses_invite_links() {
        assert_eq!(parse_invite_code("https://s.team/chat/AbCd1234"), Some("AbCd1234".into()));
        assert_eq!(parse_invite_code("https://steamcommunity.com/chat/invite/XyZ_99/"), Some("XyZ_99".into()));
        assert_eq!(parse_invite_code("AbCd1234"), Some("AbCd1234".into()));
        assert_eq!(parse_invite_code("   "), None);
        assert_eq!(parse_invite_code(" s.team/chat/A-b_1/?source=chat "), Some("A-b_1".into()));
        assert_eq!(parse_invite_code("HTTPS://SteamCommunity.com/chat/invite/Code#test"), Some("Code".into()));
        for unrelated in [
            "https://example.invalid/chat/Code",
            "https://s.team.example.invalid/chat/Code",
            "https://s.team@example.invalid/chat/Code",
            "https://s.team/?next=/chat/Code",
            "https://s.team/chat/Code/extra",
            "other://s.team/chat/Code",
        ] {
            assert_eq!(parse_invite_code(unrelated), None);
        }
    }

    #[test]
    fn group_view_keeps_window_size() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let t = Theme::default();
        let mut state = State::default();
        let me = 76561197960265729;
        let friend = 76561197960265730;
        state.steam_id = me;
        state.launch_epoch = 1;
        state.phase = client::state::Phase::LoggedIn;
        state.apply(&client::Event::ChatGroups(vec![ChatGroup {
            id: 42,
            name: "Co-op Squad".into(),
            default_chat_id: 1,
            full_loaded: true,
            rooms: vec![
                model::ChatRoomChannel { id: 1, name: "general".into(), ..Default::default() },
                model::ChatRoomChannel { id: 2, name: "Voice".into(), voice_allowed: true, ..Default::default() },
            ],
            ..Default::default()
        }]));
        for i in 0..25 {
            state.apply(&client::Event::GroupMessage(GroupMessage {
                group_id: 42,
                chat_id: 1,
                from: friend,
                text: format!("group line {i}"),
                time: 1_700_000_000 + i * 600,
                ordinal: i as u32 + 1,
                invite: None,
                group_invite: None,
                deleted: false,
                server_msg: None,
                reactions: Vec::new(),
                mentioned_me: false,
                media: Vec::new(),
            }));
        }
        let mut ui_state = GroupUiState::default();
        let mut heights = Vec::new();
        for frame in 0..30 {
            let raw = egui::RawInput { screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, vec2(1920.0, 1080.0))), time: Some(frame as f64 / 60.0), ..Default::default() };
            let mut out = ctx.run_ui(raw, |ui| {
                let r = egui::Window::new("group")
                    .title_bar(false)
                    .frame(egui::Frame::new().inner_margin(Margin::same(14)))
                    .default_pos(pos2(100.0, 100.0))
                    .default_size(vec2(520.0, 520.0))
                    .min_size(vec2(300.0, 200.0))
                    .resizable(true)
                    .show(ui.ctx(), |ui| {
                        let mut actions = Vec::new();
                        let h = ui.available_height();
                        group_view(ui, &t, &state, &NoSend, 42, &mut ui_state, &mut actions, false, h);
                    });
                heights.push(r.map(|r| r.response.rect.height()).unwrap_or(0.0));
            });
            textures.finish(&mut out);
        }
        let last = heights[heights.len() - 1];
        assert!((last - heights[5]).abs() < 0.5, "group window grew: {:?}", &heights[..]);
    }

    fn attachment_scope(group: GroupChatId, room: ChatRoomId, login: u64) -> AttachmentScope {
        AttachmentScope { owner: 7, login, group, room, viewport: egui::ViewportId::ROOT }
    }

    #[test]
    fn attachment_late_picker_cannot_cross_group_room_login_or_reopened_visit() {
        let mut flow = GroupAttachments::default();
        let a = attachment_scope(1, 2, 3);
        flow.observe(Some(a), 10);
        let old = flow.visit.unwrap();
        assert!(flow.stage_preview(old, 10, ChatAttachment::LastScreenshot));
        flow.observe(Some(attachment_scope(4, 2, 3)), 10);
        assert!(!flow.opened());
        assert!(!flow.stage_preview(old, 10, ChatAttachment::LastScreenshot));
        flow.observe(Some(a), 11);
        let reopened = flow.visit.unwrap();
        assert!(reopened != old && !flow.opened());
        assert!(!flow.stage_preview(old, 11, ChatAttachment::LastScreenshot));
        assert!(flow.stage_preview(reopened, 11, ChatAttachment::TradeOfferUrl));
        flow.observe(Some(attachment_scope(1, 8, 3)), 12);
        assert!(!flow.opened());
        flow.observe(Some(attachment_scope(1, 8, 4)), 13);
        assert!(!flow.stage_preview(reopened, 13, ChatAttachment::LastScreenshot));
        let current = flow.visit.unwrap();
        assert!(flow.stage_preview(current, 13, ChatAttachment::LastScreenshot));
        flow.observe(Some(attachment_scope(1, 8, 4)), 15); // left group view, then returned
        assert!(!flow.opened() && flow.visit != Some(current));
    }

    #[test]
    fn group_preview_cancel_wins_preserves_text_and_offline_requires_fresh_confirmation() {
        let mut view = GroupUiState::default();
        *view.input.select(7, (1, 2)) = "original draft".to_owned();
        let scope = attachment_scope(1, 2, 3);
        view.attachments.observe(Some(scope), 10);
        let visit = view.attachments.visit.unwrap();
        assert!(view.attachments.stage_preview(visit, 10, ChatAttachment::LastScreenshot));
        assert!(view.attachments.confirm(visit, 10, true, true, false).is_none());
        view.attachments.observe(Some(scope), 11);
        assert!(view.attachments.confirm(visit, 11, false, true, false).is_none());
        assert!(view.attachments.opened());
        view.attachments.observe(Some(scope), 12);
        assert!(view.attachments.confirm(visit, 12, true, true, true).is_none());
        assert!(!view.attachments.opened());
        assert_eq!(view.input.select(7, (1, 2)).as_str(), "original draft");
        assert!(view.attachments.stage_preview(visit, 12, ChatAttachment::TradeOfferUrl));
        view.attachments.observe(Some(scope), 13);
        assert!(view.attachments.confirm(visit, 13, true, false, false).is_none());
        assert!(view.attachments.opened());
        assert!(matches!(view.attachments.confirm(visit, 13, true, true, false), Some(ChatAttachment::TradeOfferUrl)));
        assert!(view.attachments.confirm(visit, 13, true, true, false).is_none());
        assert_eq!(view.input.select(7, (1, 2)).as_str(), "original draft");
    }

    #[test]
    fn offline_and_reconnecting_group_sends_report_explicit_feedback_without_losing_draft() {
        let mut state = State::default();
        state.steam_id = 7;
        state.phase = client::state::Phase::LoggedIn;
        state.link = client::Link::Offline;

        // Offline non-empty text reports Offline feedback instead of silently succeeding or hanging.
        assert_eq!(check_group_send(&state, true, true, "hello"), Err(Some(GroupSendFeedback::Offline)));
        assert_eq!(GroupSendFeedback::Offline.label(), t!("You're offline"));

        // Reconnecting reports Reconnecting feedback.
        state.link = client::Link::Reconnecting { attempt: 2, retry_in: 5 };
        assert_eq!(check_group_send(&state, true, true, "hello"), Err(Some(GroupSendFeedback::Reconnecting)));
        assert_eq!(GroupSendFeedback::Reconnecting.label(), t!("Reconnecting…"));
        assert_eq!(GroupSendFeedback::Rejected.label(), t!("Not sent"));

        // Empty/whitespace or voice-only or no-permission sends never produce spurious errors.
        assert_eq!(check_group_send(&state, true, true, "   \n "), Err(None));
        assert_eq!(check_group_send(&state, false, true, "hello"), Err(None));
        assert_eq!(check_group_send(&state, true, false, "hello"), Err(None));

        // Online + permitted + text channel allows dispatch.
        state.link = client::Link::Online;
        assert_eq!(check_group_send(&state, true, true, "hello"), Ok(()));
    }

    #[test]
    fn w53_chat_overlay_image_replace_cancel_preserves_prior_draft_and_preview_state_group() {
        use super::super::chat_image_picker::{assert_local_texture, local_texture_painted,
            review_send_center, test_click, test_key};
        struct Commands(std::cell::RefCell<Vec<ChatRecipient>>);
        impl Sender for Commands {
            fn send(&self, cmd: Command) {
                if let Command::SendChatAttachment { recipient, .. } = cmd {
                    self.0.borrow_mut().push(recipient);
                }
            }
        }
        let fixture = tempfile::tempdir().unwrap();
        let a = fixture.path().join("A.png");
        let b = fixture.path().join("B.png");
        let broken = fixture.path().join("broken.png");
        image::RgbaImage::from_pixel(24, 16, image::Rgba([40, 90, 150, 255])).save(&a).unwrap();
        image::RgbaImage::from_pixel(16, 20, image::Rgba([180, 20, 70, 255])).save(&b).unwrap();
        std::fs::write(&broken, b"invalid png").unwrap();
        for (lang, zoom, width) in [(i18n::Lang::English, 1.0, 700.0),
            (i18n::Lang::SimplifiedChinese, 1.5, 440.0)] {
            crate::builtin::with_language(lang, || {
                let ctx = egui::Context::default();
                ctx.set_zoom_factor(zoom);
                let mut textures = crate::test_textures::FrameTextures::default();
                let t = Theme::default();
                let mut state = State::default();
                let me = 76561197960265729;
                state.steam_id = me;
                state.account = "synthetic".into();
                state.launch_epoch = 4;
                state.phase = client::state::Phase::LoggedIn;
                state.link = client::Link::Online;
                state.apply(&client::Event::ChatGroups(vec![ChatGroup {
                    id: 42, name: "Synthetic".into(), default_chat_id: 1, full_loaded: true,
                    my_rank: 50,
                    rooms: vec![
                        model::ChatRoomChannel { id: 1, name: "general".into(), ..Default::default() },
                        model::ChatRoomChannel { id: 2, name: "random".into(), ..Default::default() },
                    ],
                    ..Default::default()
                }]));
                let mut view = GroupUiState::default();
                view.chat_id = Some(1);
                view.show_members = false;
                let recipient = ChatRecipient::Group { group_id: 42, chat_id: 1 };
                let commands = Commands(std::cell::RefCell::new(Vec::new()));
                let mut frame_no = 0_u64;
                let mut render = |state: &State, view: &mut GroupUiState,
                    selected: Option<&std::path::Path>, events: Vec<egui::Event>, color: Option<egui::Color32>| {
                    frame_no += 1;
                    let raw = egui::RawInput {
                        screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, vec2(width, 640.0))),
                        time: Some(frame_no as f64 * 0.05), focused: true, events, ..Default::default()
                    };
                    let mut texture = None;
                    let mut unavailable = false;
                    let mut out = ctx.run_ui(raw, |ui| {
                        if let Some(path) = selected {
                            if let (Some(visit), Some(frame)) = (view.attachments.visit, view.attachments.frame) {
                                view.attachments.stage_attachment(ui.ctx(), visit, frame,
                                    ChatAttachment::Image(path.to_path_buf()));
                            }
                        }
                        let mut actions = Vec::new();
                        group_view(ui, &t, state, &commands, 42, view, &mut actions, true, 360.0);
                        if let Some(review) = &view.attachments.image_review {
                            texture = review.texture().map(egui::TextureHandle::id);
                            unavailable = review.unavailable();
                        }
                    });
                    let painted = textures.with_frame(&mut out, |frame, output| {
                        texture.filter(|id| local_texture_painted(output, *id)).inspect(|id| {
                            if let Some(color) = color { assert_local_texture(&ctx, frame, output, *id, color); }
                        })
                    });
                    (painted, unavailable, view.attachments.opened(), review_send_center(&out))
                };
                let _ = render(&state, &mut view, None, vec![], None);
                *view.input.select(me, (42, 1)) = "room draft".to_owned();
                let ca = egui::Color32::from_rgb(40, 90, 150);
                let cb = egui::Color32::from_rgb(180, 20, 70);
                assert!(render(&state, &mut view, Some(&a), vec![], Some(ca)).2);
                view.chat_id = Some(2);
                assert!(!render(&state, &mut view, None, vec![], None).2);
                view.chat_id = Some(1);
                assert!(!render(&state, &mut view, None, vec![], None).2);
                assert_eq!(image_draft(&ctx, me, 4, recipient), Some(a.clone()));
                let _ = render(&state, &mut view, Some(&b), vec![], Some(cb));
                let mut b_pixels = None;
                for _ in 0..150 {
                    let (painted, _, _, _) = render(&state, &mut view, None, vec![], Some(cb));
                    if painted.is_some() { b_pixels = painted; break; }
                    std::thread::sleep(std::time::Duration::from_millis(10));
                }
                assert!(b_pixels.is_some(), "group replacement B must paint real local pixels");
                assert_eq!(image_draft(&ctx, me, 4, recipient), Some(a.clone()));
                assert!(!render(&state, &mut view, None,
                    vec![test_key(Key::Enter, true), test_key(Key::Escape, true)], None).2);
                let _ = render(&state, &mut view, None,
                    vec![test_key(Key::Enter, false), test_key(Key::Escape, false)], None);
                assert_eq!(view.input.select(me, (42, 1)).as_str(), "room draft");
                assert_eq!(image_draft(&ctx, me, 4, recipient), Some(a.clone()));

                let _ = render(&state, &mut view, Some(&broken), vec![], None);
                let mut failed = false;
                for _ in 0..150 {
                    if render(&state, &mut view, None, vec![], None).1 { failed = true; break; }
                    std::thread::sleep(std::time::Duration::from_millis(10));
                }
                assert!(failed);
                assert_eq!(image_draft(&ctx, me, 4, recipient), Some(a.clone()));
                assert!(!render(&state, &mut view, None, vec![test_key(Key::Escape, true)], None).2);
                let _ = render(&state, &mut view, None, vec![test_key(Key::Escape, false)], None);
                let _ = render(&state, &mut view, Some(&b), vec![], None);
                let _ = render(&state, &mut view, Some(&a), vec![], Some(ca));
                let _ = render(&state, &mut view, Some(&a), vec![], Some(ca));
                let mut send = None;
                for _ in 0..150 {
                    let (painted, _, _, pos) = render(&state, &mut view, None, vec![], Some(ca));
                    if let (Some(id), Some(pos)) = (painted, pos) {
                        assert_ne!(Some(id), b_pixels); send = Some(pos); break;
                    }
                    std::thread::sleep(std::time::Duration::from_millis(10));
                }
                assert!(commands.0.borrow().is_empty());
                let pos = send.expect("group Ready review should expose a fresh Send");
                // Let Ready own a distinct visible frame before accepting a click.
                let (_, _, _, stable) = render(&state, &mut view, None, vec![], Some(ca));
                let pos = stable.unwrap_or(pos);
                let _ = render(&state, &mut view, None, test_click(pos, true), Some(ca));
                let _ = render(&state, &mut view, None, test_click(pos, false), None);
                let _ = render(&state, &mut view, None, vec![], None);
                assert_eq!(&*commands.0.borrow(), &[recipient]);
                assert!(image_draft(&ctx, me, 4, recipient).is_none());
                assert_eq!(view.input.select(me, (42, 1)).as_str(), "room draft");
            });
        }
    }

    #[test]
    fn w53_m29yg_group_picker_and_review_cancel_repaint_focus_and_clear_stale_draft() {
        use super::super::chat_image_picker::review_error_id;

        fn find_text_center(shapes: &[egui::epaint::ClippedShape], wanted: &str) -> Option<egui::Pos2> {
            fn visit(shape: &egui::Shape, wanted: &str) -> Option<egui::Pos2> {
                match shape {
                    egui::Shape::Text(text) if text.galley.job.text == wanted => {
                        Some(text.galley.mesh_bounds.translate(text.pos.to_vec2()).center())
                    }
                    egui::Shape::Vec(items) => items.iter().find_map(|item| visit(item, wanted)),
                    _ => None,
                }
            }
            shapes.iter().find_map(|clipped| visit(&clipped.shape, wanted))
        }

        let ctx = egui::Context::default();
        let t = Theme::default();
        let mut state = State::default();
        let me = 76561197960265729;
        state.steam_id = me;
        state.account = "synthetic".into();
        state.launch_epoch = 4;
        state.phase = client::state::Phase::LoggedIn;
        state.link = client::Link::Online;
        state.apply(&client::Event::ChatGroups(vec![ChatGroup {
            id: 42,
            name: "Co-op Squad".into(),
            default_chat_id: 1,
            full_loaded: true,
            my_rank: 50,
            rooms: vec![
                model::ChatRoomChannel { id: 1, name: "general".into(), ..Default::default() },
                model::ChatRoomChannel { id: 2, name: "random".into(), ..Default::default() },
            ],
            ..Default::default()
        }]));
        let mut ui_state = GroupUiState::default();
        ui_state.chat_id = Some(1);
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, vec2(800.0, 600.0));
        let mut step = 0_u64;
        let mut raw = |events: Vec<egui::Event>| {
            step += 1;
            egui::RawInput {
                screen_rect: Some(screen),
                time: Some(step as f64 * 0.05),
                focused: true,
                events,
                ..Default::default()
            }
        };

        // 1. Prime group view so attachment visit is established, then open ImagePicker.
        let mut out = ctx.run_ui(raw(Vec::new()), |ui| {
            let mut actions = Vec::new();
            group_view(ui, &t, &state, &NoSend, 42, &mut ui_state, &mut actions, false, 400.0);
        });
        crate::test_textures::finish_frame(&ctx, &mut out);
        ui_state.attachments.stage = Some(AttachmentStage::Picker(ImagePicker::default()));

        let mut out = ctx.run_ui(raw(Vec::new()), |ui| {
            let mut actions = Vec::new();
            group_view(ui, &t, &state, &NoSend, 42, &mut ui_state, &mut actions, false, 400.0);
        });
        crate::test_textures::finish_frame(&ctx, &mut out);
        assert!(ui_state.attachments.opened());

        // Press Escape to cancel ImagePicker: must request immediate repaint and restore focus.
        let esc = egui::Event::Key {
            key: Key::Escape,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: egui::Modifiers::NONE,
        };
        let mut out = ctx.run_ui(raw(vec![esc.clone()]), |ui| {
            let mut actions = Vec::new();
            group_view(ui, &t, &state, &NoSend, 42, &mut ui_state, &mut actions, false, 400.0);
        });
        crate::test_textures::finish_frame(&ctx, &mut out);
        assert!(!ui_state.attachments.opened());
        assert!(out.viewport_output[&egui::ViewportId::ROOT].repaint_delay.is_zero());

        // Next frame: composer input must be editable and focused without clicking it.
        let mut out = ctx.run_ui(raw(vec![egui::Event::Text("hi".into())]), |ui| {
            let mut actions = Vec::new();
            group_view(ui, &t, &state, &NoSend, 42, &mut ui_state, &mut actions, false, 400.0);
        });
        crate::test_textures::finish_frame(&ctx, &mut out);
        assert_eq!(ui_state.input.select(me, (42, 1)).as_str(), "hi");

        // 2. Stage attachment_review and dismiss with Escape: must repaint and restore focus.
        let recipient = ChatRecipient::Group { group_id: 42, chat_id: 1 };
        let stale_path = std::path::PathBuf::from("nonexistent-m29yg-group.png");
        let visit = ui_state.attachments.visit.unwrap();
        let stage_frame = ui_state.attachments.frame.unwrap();
        assert!(ui_state.attachments.stage_preview(visit, stage_frame, ChatAttachment::Image(stale_path.clone())));
        replace_image_draft(&ctx, me, 4, recipient, Some(stale_path.clone()));

        let mut out = ctx.run_ui(raw(Vec::new()), |ui| {
            let mut actions = Vec::new();
            group_view(ui, &t, &state, &NoSend, 42, &mut ui_state, &mut actions, false, 400.0);
        });
        crate::test_textures::finish_frame(&ctx, &mut out);
        assert!(ui_state.attachments.opened());

        let mut out = ctx.run_ui(raw(vec![esc]), |ui| {
            let mut actions = Vec::new();
            group_view(ui, &t, &state, &NoSend, 42, &mut ui_state, &mut actions, false, 400.0);
        });
        crate::test_textures::finish_frame(&ctx, &mut out);
        assert!(!ui_state.attachments.opened());
        assert!(image_draft(&ctx, me, 4, recipient).is_none());
        assert!(out.viewport_output[&egui::ViewportId::ROOT].repaint_delay.is_zero());

        let mut out = ctx.run_ui(raw(vec![egui::Event::Text("!".into())]), |ui| {
            let mut actions = Vec::new();
            group_view(ui, &t, &state, &NoSend, 42, &mut ui_state, &mut actions, false, 400.0);
        });
        crate::test_textures::finish_frame(&ctx, &mut out);
        assert_eq!(ui_state.input.select(me, (42, 1)).as_str(), "hi!");

        // 3. Stale image Send fails validation: clears ImageDrafts immediately, never sends an
        //    attachment command, and switching rooms clears chat-image-review-error so returning
        //    has neither stale draft nor stale error.
        struct RejectAttachmentSend(std::cell::Cell<usize>);
        impl Sender for RejectAttachmentSend {
            fn send(&self, cmd: Command) {
                if matches!(cmd, Command::SendChatAttachment { .. }) {
                    self.0.set(self.0.get() + 1);
                }
            }
        }
        let sender = RejectAttachmentSend(std::cell::Cell::new(0));
        let visit = ui_state.attachments.visit.unwrap();
        let stage_frame = ui_state.attachments.frame.unwrap();
        assert!(ui_state.attachments.stage_preview(visit, stage_frame, ChatAttachment::Image(stale_path.clone())));
        replace_image_draft(&ctx, me, 4, recipient, Some(stale_path));

        let mut out = ctx.run_ui(raw(Vec::new()), |ui| {
            let mut actions = Vec::new();
            group_view(ui, &t, &state, &sender, 42, &mut ui_state, &mut actions, false, 400.0);
        });
        crate::test_textures::finish_frame(&ctx, &mut out);
        assert!(ui_state.attachments.opened());
        assert!(out.viewport_output[&egui::ViewportId::ROOT].repaint_delay.is_zero());

        // egui::Modal uses an anchored Area whose first pass is an invisible sizing pass;
        // paint the scheduled next frame so the modal and its Send button are visible and hit-testable.
        let mut out = ctx.run_ui(raw(Vec::new()), |ui| {
            let mut actions = Vec::new();
            group_view(ui, &t, &state, &sender, 42, &mut ui_state, &mut actions, false, 400.0);
        });
        crate::test_textures::finish_frame(&ctx, &mut out);
        assert!(ui_state.attachments.opened());
        let send_label = format!("{}  {}", icons::SEND, t!("Send"));
        let send_pos = find_text_center(&out.shapes, &send_label).expect("Send button in group review modal");

        let press = vec![
            egui::Event::PointerMoved(send_pos),
            egui::Event::PointerButton {
                pos: send_pos,
                button: egui::PointerButton::Primary,
                pressed: true,
                modifiers: egui::Modifiers::NONE,
            },
        ];
        let mut out = ctx.run_ui(raw(press), |ui| {
            let mut actions = Vec::new();
            group_view(ui, &t, &state, &sender, 42, &mut ui_state, &mut actions, false, 400.0);
        });
        crate::test_textures::finish_frame(&ctx, &mut out);

        let release = vec![
            egui::Event::PointerMoved(send_pos),
            egui::Event::PointerButton {
                pos: send_pos,
                button: egui::PointerButton::Primary,
                pressed: false,
                modifiers: egui::Modifiers::NONE,
            },
        ];
        let mut out = ctx.run_ui(raw(release), |ui| {
            let mut actions = Vec::new();
            group_view(ui, &t, &state, &sender, 42, &mut ui_state, &mut actions, false, 400.0);
        });
        crate::test_textures::finish_frame(&ctx, &mut out);
        assert_eq!(sender.0.get(), 0);
        assert!(ui_state.attachments.opened());
        assert!(image_draft(&ctx, me, 4, recipient).is_none());
        let error_id = review_error_id(&ctx);
        assert!(ctx.data(|d| d.get_temp::<egui::Id>(error_id).is_some()));

        // Switch to room 2 and back to room 1.
        for room in [2, 1] {
            ui_state.chat_id = Some(room);
            let mut out = ctx.run_ui(raw(Vec::new()), |ui| {
                let mut actions = Vec::new();
                group_view(ui, &t, &state, &sender, 42, &mut ui_state, &mut actions, false, 400.0);
            });
            crate::test_textures::finish_frame(&ctx, &mut out);
        }
        assert_eq!(sender.0.get(), 0);
        assert_eq!(ui_state.input.select(me, (42, 1)).as_str(), "hi!");
        assert!(!ui_state.attachments.opened());
        assert!(image_draft(&ctx, me, 4, recipient).is_none());
        assert!(ctx.data(|d| d.get_temp::<egui::Id>(error_id).is_none()));
    }

    #[test]
    fn muted_group_or_channel_suppresses_unread_badges() {
        let mut g = ChatGroup {
            id: 10,
            rooms: vec![
                model::ChatRoomChannel { id: 1, unread: 3, unread_muted: false, ..Default::default() },
                model::ChatRoomChannel { id: 2, unread: 5, unread_muted: true, ..Default::default() },
            ],
            unread_muted: false,
            ..Default::default()
        };
        assert_eq!(g.rooms[0].unread_badge(), 3);
        assert_eq!(g.rooms[1].unread_badge(), 0);
        assert_eq!(g.unread_count(), 3);

        g.unread_muted = true;
        assert_eq!(g.unread_count(), 0);
    }
}
