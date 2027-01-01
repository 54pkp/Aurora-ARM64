//! Community: friends, 1:1 chat, and group chats.

use super::chat_image_picker::{
    AttachmentSurface, IMAGE_EXTENSIONS, ImagePicker, PickerResult, image_draft,
    observe_attachment_surface, replace_image_draft, review_error_id,
};
// Visit-owned local preview, reusable by the native launcher without any send API.
pub(crate) use super::chat_image_picker::LocalImageReview;
use super::group_chat::{self, ChatTarget, GroupUiState};
use ui::widgets::EditMenu;
use i18n::t;
use client::{ChatAttachment, ChatRecipient, Client, Command, Event, State};
use egui::{Align, Align2, CornerRadius, Key, Layout, Margin, Rect, Sense, Stroke, Ui, pos2, vec2};
use extensions::{Action, Ctx, Extension, Manifest, PageSpec};
use model::{GroupChatId, PersonaState, SteamId, art};
use std::collections::HashSet;
use ui::{Theme, icons, widgets as w};

// Park non-empty drafts in this window only. Never serialize input or index
// the editor by row number (the list can change under the pointer).
#[derive(Default)]
pub(crate) struct ChatInputs<K> {
    owner: SteamId,
    active: Option<K>,
    text: String,
    saved: std::collections::HashMap<K, String>,
}

impl<K: Copy + Eq + std::hash::Hash> ChatInputs<K> {
    pub(crate) fn select(&mut self, owner: SteamId, key: K) -> &mut String {
        if self.owner != owner {
            self.clear();
            self.owner = owner;
        }
        if self.active != Some(key) {
            let old = std::mem::take(&mut self.text);
            if let Some(previous) = self.active && self.owner != 0 && !old.is_empty() {
                self.saved.insert(previous, old);
            }
            self.active = Some(key);
            self.text = self.saved.remove(&key).unwrap_or_default();
        }
        &mut self.text
    }

    pub(crate) fn clear(&mut self) {
        self.owner = 0;
        self.active = None;
        self.text.clear();
        self.saved.clear();
    }
}

#[cfg(test)]
mod chat_input_tests {
    use super::ChatInputs;

    #[test]
    fn direct_and_room_drafts_do_not_follow_selection() {
        let mut direct = ChatInputs::default();
        direct.select(1, 7).push_str(" 你好 ");
        assert!(direct.select(1, 9).is_empty());
        direct.select(1, 9).push_str("乙");
        assert_eq!(direct.select(1, 7).as_str(), " 你好 ");
        assert!(direct.select(2, 7).is_empty());
        assert!(direct.select(1, 9).is_empty());

        let mut rooms = ChatInputs::default();
        rooms.select(1, (3, 1)).push_str("@甲");
        assert!(rooms.select(1, (4, 1)).is_empty());
        assert!(rooms.select(1, (3, 2)).is_empty());
        assert_eq!(rooms.select(1, (3, 1)).as_str(), "@甲");
        rooms.clear();
        assert!(rooms.select(1, (3, 1)).is_empty());
    }
}

#[derive(Default)]
pub struct Community {
    account: Option<SteamId>,
    selected: Option<ChatTarget>,
    notice_direct: Option<crate::app::VisibleChatReceipt>,
    notice_visit: u64,
    filter: String,
    input: ChatInputs<SteamId>,
    history: Option<(SteamId, std::time::Instant)>,
    group_ui: GroupUiState,
    /// Friends page: which section, its search, the "add a friend" box.
    tab: FriendsTab,
    search: String,
    add: String,
    remove_confirm: Option<SteamId>,
    players_loaded: bool,
    friend_request_receipts: std::collections::BTreeMap<SteamId, FriendRequestUiReceipt>,
    friend_request_repaint: Option<egui::Context>,
}

struct FriendRequestUiReceipt {
    receipt: client::FriendRequestReceipt,
    reported: Option<client::FriendRequestStatus>,
}

fn friend_request_status_text(status: client::FriendRequestStatus) -> &'static str {
    use client::FriendRequestStatus::*;
    match status {
        Queued => t!("Queued"),
        Submitted => t!("Waiting for confirmation"),
        Confirmed => t!("Completed"),
        Rejected => t!("Request rejected"),
        TransportFailed => t!("Failed"),
        Unconfirmed => t!("Not confirmed"),
    }
}

fn friend_request_action_text(action: client::FriendRequestDecision) -> &'static str {
    use client::FriendRequestDecision::*;
    match action {
        Accept => t!("Accept"),
        Ignore => t!("Ignore"),
        Cancel => t!("Cancel invite"),
    }
}

fn friend_request_button_allowed(witness: Option<client::FriendRequestWitness>,
    previous: Option<&FriendRequestUiReceipt>, action: client::FriendRequestDecision) -> bool
{
    // A fresh witness still needs an explicit press. Do not let that press
    // replace a terminal receipt before the frame's global tick reports it.
    witness.is_some_and(|w| w.permits(action)
        && previous.is_none_or(|r| r.reported.is_some() && r.receipt.witness() != w))
}

#[derive(Clone, Copy, PartialEq, Eq, Default)]
enum FriendsTab {
    #[default]
    Friends,
    Groups,
    Players,
    Add,
    Invites,
    Blocked,
}

impl Extension for Community {
    fn manifest(&self) -> Manifest {
        Manifest {
            id: "community",
            name: "Community",
            author: "Aurora",
            description: "Friends and chat",
            core: true,
            ..Manifest::DEFAULT
        }
    }

    fn pages(&self) -> Vec<PageSpec> {
        vec![PageSpec::new("community", "Friends", icons::USERS).hidden().order(35)]
    }

    fn on_navigate(&mut self, _page: &str, arg: Option<&str>) {
        self.retire_notice();
        if let Some(arg) = arg {
            if arg == "invites" {
                self.selected = None;
                self.tab = FriendsTab::Invites;
                return;
            }
            if arg == "players" {
                self.selected = None;
                self.tab = FriendsTab::Players;
                self.players_loaded = false;
                return;
            }
            if let Some(rest) = arg.strip_prefix("group:") {
                let (gid_s, cid_s) = rest.split_once(':').unwrap_or((rest, ""));
                if let Ok(gid) = gid_s.parse::<GroupChatId>() {
                    self.selected = Some(ChatTarget::Group(gid));
                    self.group_ui.chat_id = cid_s.parse().ok();
                    return;
                }
            }
            if let Ok(id) = arg.parse::<SteamId>() {
                self.selected = Some(ChatTarget::Friend(id));
            }
        }
    }

    fn tick(&mut self, ctx: &mut Ctx) {
        // Runs even when no Community widgets were built this frame.
        let state = ctx.state;
        let mut waiting = false;
        self.friend_request_receipts.retain(|&target, entry| {
            let witness = entry.receipt.witness();
            if !state.friend_request_login_current(witness) {
                return false;
            }
            if entry.reported.is_none() {
                let status = entry.receipt.status();
                if status.pending() {
                    waiting = true;
                    return true;
                }
                let persona = state.persona(target);
                let peer = if persona.name.is_empty() { target.to_string() } else { persona.name };
                ctx.toast(format!("{}: {} · {}", friend_request_action_text(entry.receipt.decision()),
                    friend_request_status_text(status), peer));
                entry.reported = Some(status);
            }
            state.friend_request_witness(target) == Some(witness)
        });
        if waiting {
            // The actor wakes the app for roster events, but a shared receipt
            // can also fail or time out with no event to wake an idle page.
            if let Some(egui) = &self.friend_request_repaint {
                egui.request_repaint_after_for(std::time::Duration::from_millis(250),
                    egui::ViewportId::ROOT);
            }
        } else {
            self.friend_request_repaint = None;
        }
    }

    fn on_event(&mut self, event: &Event, _ctx: &mut Ctx) {
        if matches!(event, Event::Connecting | Event::LoggedIn { .. } | Event::LoggedOut { .. }
            | Event::LoginCancelled | Event::LoginFailed(_) | Event::ConnectionError { .. }
            | Event::LaunchEpoch { .. } | Event::Link(_) | Event::GroupJoined(_) | Event::ChatGroupRemoved(_)) {
            self.retire_notice();
        }
        // Retire only these request receipts, including while another tab is open.
        if matches!(event, Event::Connecting | Event::LoggedIn { .. } | Event::LoggedOut { .. }
            | Event::LoginCancelled | Event::LoginFailed(_) | Event::ConnectionError { .. })
            || matches!(event, Event::Link(link) if *link != client::Link::Online)
        {
            self.friend_request_receipts.clear();
            self.friend_request_repaint = None;
        }
        if let Event::LaunchEpoch { owner, epoch } = event {
            self.friend_request_receipts.retain(|_, entry| entry.receipt.witness().matches_login(*owner, *epoch));
        }
        match event {
            Event::LoggedOut { .. } | Event::LoginFailed(_) | Event::ConnectionError { .. } => *self = Self::default(),
            Event::LoggedIn { steam_id, .. } => {
                if self.account.is_some_and(|owner| owner != *steam_id) {
                    *self = Self::default();
                }
                self.account = Some(*steam_id);
            }
            Event::Link(_) => self.history = None,
            Event::GroupJoined(gid) => {
                self.selected = Some(ChatTarget::Group(*gid));
                self.group_ui.chat_id = None;
            }
            Event::ChatGroupRemoved(gid) if self.selected == Some(ChatTarget::Group(*gid)) => {
                self.selected = None;
            }
            _ => {}
        }
    }

    fn page(&mut self, _page: &str, ui: &mut Ui, ctx: &mut Ctx) {
        self.retire_notice();
        self.notice_visit = ui.ctx().cumulative_frame_nr();
        let notice_modal_was_open = self.group_ui.modal.is_some();
        let t = ctx.theme.clone();
        if !matches!(self.selected, Some(ChatTarget::Friend(_))) {
            self.history = None;
        }

        let mut actions = Vec::new();
        egui::Panel::left("community-friends")
            .exact_size(300.0)
            .resizable(false)
            .frame(egui::Frame::new().fill(t.chrome).inner_margin(Margin { left: 16, right: 10, top: 18, bottom: 10 }))
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 8.0;
                    ui.label(w::text(icons::USERS, 20.0, t.text_dim));
                    ui.label(w::text_bold(t!("Friends"), 20.0, t.text));
                });
                ui.add_space(8.0);
                let width = ui.available_width() - 4.0;
                w::search(ui, &t, &mut self.filter, t!("Search friends & groups"), width);
                ui.add_space(8.0);
                let sel_group = match self.selected {
                    Some(ChatTarget::Group(gid)) => Some(gid),
                    _ => None,
                };
                let sender = client_of(ctx);
                if let Some(gid) = group_chat::group_list_section(ui, &t, ctx.state, &self.filter, sel_group, &mut self.group_ui, &sender, &mut actions) {
                    self.selected = Some(ChatTarget::Group(gid));
                    self.group_ui.chat_id = None;
                }
                ui.add_space(6.0);
                w::caption(ui, &t, &format!("{} · {}", t!("Friends"), ctx.state.friend_count()));
                let sel_friend = match self.selected {
                    Some(ChatTarget::Friend(id)) => Some(id),
                    _ => None,
                };
                if let Some(id) = friend_list(ui, &t, ctx.state, &self.filter, sel_friend) {
                    self.selected = Some(ChatTarget::Friend(id));
                }
            });

        egui::CentralPanel::default().frame(egui::Frame::new().fill(t.bg)).show(ui, |ui| match self.selected {
            Some(ChatTarget::Friend(id)) => self.conversation(ui, &t, ctx, id),
            Some(ChatTarget::Group(gid)) => self.group_conversation(ui, &t, ctx, gid, &mut actions),
            None => self.overview(ui, &t, ctx),
        });
        for a in actions {
            ctx.act(a);
        }
        group_chat::modals(ui.ctx(), &t, ctx.state, &client_of(ctx), &mut self.group_ui);
        self.group_ui.finish_notice_paint(ui.ctx());
        if notice_modal_was_open || self.group_ui.modal.is_some()
            || self.notice_direct.is_some_and(|r| !r.uncovered(ui.ctx())) {
            self.retire_notice();
        }
    }
}

impl Community {
    pub(crate) fn retire_notice(&mut self) {
        self.notice_direct = None;
        self.group_ui.retire_notice();
    }

    pub(crate) fn notice_visible(&mut self, state: &State, ctx: &egui::Context,
        requested: crate::app::VisibleChatTarget, clear: bool) -> bool {
        let viewport = egui::ViewportId::ROOT;
        match self.selected {
            Some(ChatTarget::Group(group)) => self.group_ui.notice_visible(state, ctx, group,
                requested, viewport, self.notice_visit, clear),
            Some(ChatTarget::Friend(peer)) => {
                let actual = crate::app::VisibleChatTarget::Friend(peer);
                let valid = clear && self.group_ui.modal.is_none() && self.notice_direct.is_some_and(|r|
                    r.current(state, actual, ctx, viewport, self.notice_visit));
                if !valid { self.retire_notice(); }
                valid && actual == requested
            }
            None => { self.retire_notice(); false }
        }
    }

    fn group_conversation(&mut self, ui: &mut Ui, t: &Theme, ctx: &mut Ctx, group_id: GroupChatId, actions: &mut Vec<Action>) {
        let Some(g) = ctx.state.chat_groups.get(&group_id).cloned() else {
            self.selected = None;
            return;
        };
        let name = ctx.state.group_display_name(&g);
        let sender = client_of(ctx);
        egui::Frame::new().fill(t.chrome).inner_margin(Margin::symmetric(24, 14)).show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 10.0;
                group_chat::group_avatar(ui, t, &g, &name, 44.0);
                ui.vertical(|ui| {
                    ui.spacing_mut().item_spacing.y = 1.0;
                    ui.add_space(3.0);
                    ui.label(w::text_bold(&name, 18.0, t.text));
                    let sub = if !g.tagline.is_empty() {
                        format!("{} · {}", g.tagline, t!("{n} members", n = g.active_member_count.max(g.members.len() as u32)))
                    } else {
                        t!("{n} members", n = g.active_member_count.max(g.members.len() as u32))
                    };
                    ui.label(w::text(sub, 13.0, t.text_dim));
                });
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if w::icon_button(ui, t, icons::X, t!("Close conversation"), false, 0).clicked() {
                        self.selected = None;
                    }
                    group_chat::header_actions(ui, t, ctx.state, &sender, &g, &mut self.group_ui, false);
                });
            });
        });
        let rect = ui.max_rect();
        ui.painter().hline(rect.x_range(), ui.cursor().top(), Stroke::new(1.0, t.border));
        egui::Frame::new().inner_margin(Margin::symmetric(24, 12)).show(ui, |ui| {
            let h = ui.available_height();
            group_chat::group_view(ui, t, ctx.state, &sender, group_id, &mut self.group_ui, actions, false, h);
        });
        if self.selected != Some(ChatTarget::Group(group_id)) {
            self.group_ui.retire_notice();
        }
    }

    fn conversation(&mut self, ui: &mut Ui, t: &Theme, ctx: &mut Ctx, id: SteamId) {
        // The list can change selection earlier in this same frame.
        let online = ctx.state.online() && ctx.state.steam_id != 0;
        if !online {
            self.history = None;
        } else if self.history.is_none_or(|(target, _)| target != id) {
            ctx.send(Command::LoadHistory { friend: id });
            self.history = Some((id, std::time::Instant::now()));
        }
        let p = ctx.state.persona(id);
        egui::Frame::new().fill(t.chrome).inner_margin(Margin::symmetric(24, 14)).show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 10.0;
                w::avatar(ui, t, &art::avatar(p.avatar_hash.as_deref()), 44.0, Some(crate::shell::status_color(t, &p)));
                ui.vertical(|ui| {
                    ui.spacing_mut().item_spacing.y = 1.0;
                    ui.add_space(3.0);
                    ui.label(w::text_bold(if p.name.is_empty() { id.to_string() } else { p.name.clone() }, 18.0, t.text));
                    let r = ui.add(egui::Label::new(w::text(crate::shell::status_text(ctx.state, &p), 13.0, crate::shell::status_color(t, &p))).sense(Sense::click()));
                    if let Some(game) = p.game_app_id.filter(|_| p.in_game()) {
                        if r.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                            ctx.act(crate::shell::game_page(ctx.state, game));
                        }
                    }
                });
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    ui.spacing_mut().item_spacing.x = 4.0;
                    if w::icon_button(ui, t, icons::X, t!("Close conversation"), false, 0).clicked() {
                        self.selected = None;
                    }
                    if let Some((_, sent)) = self.history {
                        if let Some(delay) = std::time::Duration::from_secs(30).checked_sub(sent.elapsed()) {
                            ui.ctx().request_repaint_after(delay);
                        } else if w::icon_button(ui, t, icons::REFRESH, t!("Refresh chat history"), false, 0).clicked() {
                            ctx.send(Command::LoadHistory { friend: id });
                            self.history = Some((id, std::time::Instant::now()));
                        }
                    }
                    if w::icon_button(ui, t, icons::COPY, t!("Copy SteamID"), false, 0).clicked() {
                        ui.ctx().copy_text(id.to_string());
                        ctx.toast(t!("SteamID copied"));
                    }
                });
            });
        });
        let rect = ui.max_rect();
        ui.painter().hline(rect.x_range(), ui.cursor().top(), Stroke::new(1.0, t.border));
        egui::Frame::new().inner_margin(Margin::symmetric(24, 12)).show(ui, |ui| {
            let h = ui.available_height();
            let (action, proof) = chat_body_visible(ui, t, ctx.state, &client_of(ctx), id,
                self.input.select(ctx.state.steam_id, id), h, false);
            if self.selected == Some(ChatTarget::Friend(id)) {
                self.notice_direct = proof;
                let viewport_readable = ui.input(|i| {
                    i.viewport().focused.unwrap_or(i.raw.focused) && i.viewport().minimized != Some(true)
                });
                if online
                    && ctx.state.phase == client::state::Phase::LoggedIn
                    && viewport_readable
                    && self.group_ui.modal.is_none()
                    && !super::chat_render::lightbox_open(ui.ctx())
                    && proof.is_some_and(|r| r.uncovered(ui.ctx()))
                    && ctx.state.chats.contains_key(&id)
                    && ctx.state.unread.get(&id).is_some_and(|n| *n > 0)
                {
                    ctx.act(Action::MarkRead(id));
                }
            }
            if let Some(a) = action { ctx.act(a); }
        });
    }
}

/// Extensions reach the client through `Ctx::send`; chat_body takes a
/// `Client` so the overlay can share it. This adapter wraps `Ctx`.
fn client_of<'a, 'b>(ctx: &'a Ctx<'b>) -> CtxSender<'a, 'b> {
    CtxSender(ctx)
}

pub struct CtxSender<'a, 'b>(&'a Ctx<'b>);

pub trait Sender {
    fn send(&self, cmd: Command);
    fn queue_text(&self, _owner: SteamId, _cmd: Command) -> bool { false }
    fn track_group_text(&self, _owner: SteamId, _cmd: Command, _wake: Box<dyn Fn() + Send + Sync>)
        -> Option<client::chat_delivery::Receipt> { None }
}
impl Sender for CtxSender<'_, '_> {
    fn queue_text(&self, owner: SteamId, cmd: Command) -> bool {
        self.0.state.steam_id == owner && self.0.queue_chat_text(cmd)
    }
    fn track_group_text(&self, owner: SteamId, cmd: Command, wake: Box<dyn Fn() + Send + Sync>)
        -> Option<client::chat_delivery::Receipt>
    {
        self.0.track_group_chat_text(owner, cmd, wake)
    }
    fn send(&self, cmd: Command) {
        self.0.send(cmd);
    }
}
impl Sender for Client {
    fn queue_text(&self, owner: SteamId, cmd: Command) -> bool {
        self.queue_chat_text(owner, cmd)
    }
    fn track_group_text(&self, owner: SteamId, cmd: Command, wake: Box<dyn Fn() + Send + Sync>)
        -> Option<client::chat_delivery::Receipt>
    {
        matches!(cmd, Command::SendGroupMessage { .. }).then(|| self.send_chat_tracked(owner, cmd, wake))
    }
    fn send(&self, cmd: Command) {
        Client::send(self, cmd);
    }
}

pub(super) enum AttachmentChoice {
    Picker,
    Preview(ChatAttachment),
    RemoveDraft,
    Canceled,
}

/// The actual shared paperclip menu. Choosing a file never grants send authority.
pub(super) fn attachment_menu_choice(
    ui: &mut Ui, t: &Theme, in_overlay: bool, draft: Option<std::path::PathBuf>,
) -> Option<AttachmentChoice> {
    let button = w::icon_button(ui, t, icons::PAPERCLIP, t!("Attachments"), false, 0);
    egui::Popup::menu(&button).show(|ui| {
        if let Some(path) = draft {
            let name = path.file_name().unwrap_or_default().to_string_lossy();
            ui.label(w::text(name.as_ref(), 12.0, t.text_dim));
            if w::button(ui, t, None, t!("Preview"), w::Kind::Ghost, w::Size::Sm).clicked() {
                ui.close();
                return Some(AttachmentChoice::Preview(ChatAttachment::Image(path)));
            }
            if w::button(ui, t, None, t!("Remove"), w::Kind::Ghost, w::Size::Sm).clicked() {
                ui.close();
                return Some(AttachmentChoice::RemoveDraft);
            }
            ui.separator();
        }
        if w::button(ui, t, Some(icons::IMAGE), t!("Upload an image"), w::Kind::Ghost, w::Size::Sm).clicked() {
            ui.close();
            if in_overlay { return Some(AttachmentChoice::Picker); }
            return Some(rfd::FileDialog::new()
                .add_filter(t!("Images").to_string(), IMAGE_EXTENSIONS)
                .pick_file().map(|path| AttachmentChoice::Preview(ChatAttachment::Image(path)))
                .unwrap_or(AttachmentChoice::Canceled));
        }
        if w::button(ui, t, Some(icons::CAMERA), t!("Upload last screenshot"), w::Kind::Ghost, w::Size::Sm).clicked() {
            ui.close();
            return Some(AttachmentChoice::Preview(ChatAttachment::LastScreenshot));
        }
        if w::button(ui, t, Some(icons::LINK), t!("Share your trade offer URL"), w::Kind::Ghost, w::Size::Sm).clicked() {
            ui.close();
            return Some(AttachmentChoice::Preview(ChatAttachment::TradeOfferUrl));
        }
        None
    }).and_then(|r| r.inner)
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum AttachmentReview {
    Keep,
    Unavailable,
    PickAgain,
    Cancel,
    Submit,
}

fn review_decision(can_submit: bool, send: bool, cancel: bool, dismissed: bool) -> AttachmentReview {
    if cancel || dismissed { AttachmentReview::Cancel }
    else if can_submit && send { AttachmentReview::Submit }
    else { AttachmentReview::Keep }
}

/// Shared confirmation UI. Escape, outside dismissal and Cancel win even if
/// a stale Send response occurs in the same pass.
pub(crate) fn attachment_review(
    ui: &mut Ui, t: &Theme, id: egui::Id, attachment: &ChatAttachment,
    mut image: Option<&mut LocalImageReview>, can_submit: bool, offline: Option<&'static str>,
) -> AttachmentReview {
    let description = match attachment {
        ChatAttachment::Image(path) => {
            let name = path.file_name().unwrap_or_default().to_string_lossy();
            t!("Send {name} to this chat?", name = name)
        }
        ChatAttachment::LastScreenshot => t!("Send your most recent local Steam or Aurora screenshot to this chat?").to_string(),
        ChatAttachment::TradeOfferUrl => t!("Share your Steam trade offer URL with this chat?").to_string(),
    };
    let ctx = ui.ctx().clone();
    let error_id = review_error_id(&ctx);
    let is_image = matches!(attachment, ChatAttachment::Image(_));
    // Even the shared launcher-facing helper fails closed if supplied an
    // unrelated candidate. Only the visit owner may review this exact path.
    if let ChatAttachment::Image(path) = attachment {
        image = image.filter(|review| review.owns_path(&ctx, path));
    } else {
        image = None;
    }
    // A decode becoming Ready in this pass does not inherit a pointer/key
    // edge from an earlier Loading frame.
    let already_ready = image.as_deref().is_some_and(|image| image.texture().is_some());
    if let Some(image) = image.as_deref_mut() { image.poll(&ctx); }
    let unavailable = is_image && image.as_deref().is_none_or(LocalImageReview::unavailable);
    let can_submit = can_submit && (!is_image || (already_ready && !unavailable));
    let mut send = false;
    let mut cancel = false;
    let mut pick_again = false;
    let modal = w::modal(&ctx, id).show(&ctx, |ui| {
        ui.set_max_width((ctx.content_rect().width() - 48.0).clamp(160.0, 340.0));
        ui.label(w::text_bold(t!("Send attachment"), 18.0, t.text));
        ui.label(w::text(description, 13.0, t.text_dim));
        if let Some(reason) = offline { ui.label(w::text(reason, 12.0, t.text_dim)); }
        if is_image {
            if let Some(texture) = image.as_deref().and_then(LocalImageReview::texture) {
                let max = vec2(ui.available_width().clamp(80.0, 300.0),
                    (ctx.content_rect().height() - 190.0).clamp(40.0, 200.0));
                let original = texture.size_vec2();
                let scale = (max.x / original.x).min(max.y / original.y).min(1.0);
                ui.add(egui::Image::new((texture.id(), original * scale)));
            } else if unavailable {
                ui.label(w::text(t!("Image is no longer available"), 12.0, t.text_dim));
            } else {
                ui.label(w::text(t!("Loading…"), 12.0, t.text_dim));
            }
        }
        ui.horizontal_wrapped(|ui| {
            send = ui.add_enabled_ui(can_submit, |ui| {
                w::button(ui, t, Some(icons::SEND), t!("Send"), w::Kind::Primary, w::Size::Sm).clicked()
            }).inner;
            cancel = w::button(ui, t, None, t!("Cancel"), w::Kind::Ghost, w::Size::Sm).clicked();
            if is_image {
                pick_again = w::button(ui, t, None, t!("Upload an image"), w::Kind::Ghost, w::Size::Sm).clicked();
            }
        });
    });
    let decision = review_decision(can_submit, send && !pick_again, cancel, modal.should_close());
    if decision == AttachmentReview::Cancel {
        if let Some(image) = image { image.rollback(&ctx); }
        ctx.data_mut(|d| d.remove::<egui::Id>(error_id));
        return decision;
    }
    if pick_again && is_image {
        if let Some(image) = image { image.rollback(&ctx); }
        ctx.data_mut(|d| d.remove::<egui::Id>(error_id));
        return AttachmentReview::PickAgain;
    }
    if unavailable || (decision == AttachmentReview::Submit && is_image
        && !image.as_deref_mut().is_some_and(LocalImageReview::recheck)) {
        if let Some(image) = image { image.rollback(&ctx); }
        let newly_unavailable = ctx.data_mut(|d| {
            let changed = d.get_temp::<egui::Id>(error_id) != Some(id);
            d.insert_temp(error_id, id);
            changed
        });
        if newly_unavailable { ctx.request_repaint(); }
        return AttachmentReview::Unavailable;
    }
    if decision == AttachmentReview::Submit {
        if let Some(image) = image { image.submitted(&ctx); }
        ctx.data_mut(|d| d.remove::<egui::Id>(error_id));
    }
    decision
}

pub(super) fn attachment_offline_reason(state: &State) -> Option<&'static str> {
    (!state.online() || state.steam_id == 0).then(|| {
        if matches!(state.link, client::Link::Reconnecting { .. }) { t!("Reconnecting…") }
        else { t!("You're offline") }
    })
}

fn direct_attachment_id(ui: &Ui, state: &State, recipient: ChatRecipient) -> egui::Id {
    ui.scope_id().with(("chat-attachment", state.steam_id, state.launch_epoch, recipient, ui.ctx().viewport_id()))
}

fn direct_attachment_open(ui: &Ui, id: egui::Id) -> bool {
    ui.data(|d| d.get_temp::<ImagePicker>(id.with("image-picker")).is_some()
        || d.get_temp::<ChatAttachment>(id).is_some())
}

// Used by both picker selection edges. Replacing the stage never reuses the
// previous job, texture, or selection-frame confirmation gate.
fn stage_direct_attachment(ctx: &egui::Context, id: egui::Id, state: &State,
    recipient: ChatRecipient, attachment: ChatAttachment, frame: u64,
) {
    let image = match &attachment {
        ChatAttachment::Image(path) => Some(LocalImageReview::stage(
            ctx, state.steam_id, state.launch_epoch, recipient, path.clone())),
        _ => None,
    };
    ctx.data_mut(|d| {
        d.remove::<LocalImageReview>(id.with("local-image-review"));
        if let Some(image) = image { d.insert_temp(id.with("local-image-review"), image); }
        d.insert_temp(id, attachment);
        d.insert_temp(id.with("selected-frame"), frame);
    });
}

fn chat_attachment_menu(ui: &mut Ui, t: &Theme, state: &State, client: &impl Sender, recipient: ChatRecipient, in_overlay: bool, draft_id: egui::Id) -> bool {
    let ctx = ui.ctx().clone();
    let frame = ctx.cumulative_frame_nr();
    let picker_id = draft_id.with("image-picker");
    let selected_id = draft_id.with("selected-frame");
    let pending_image = image_draft(&ctx, state.steam_id, state.launch_epoch, recipient);
    let image_review_id = draft_id.with("local-image-review");
    if state.steam_id == 0 || state.launch_epoch == 0 {
        ui.add_enabled_ui(false, |ui| w::icon_button(ui, t, icons::PAPERCLIP, t!("Attachments"), false, 0));
        return false;
    }
    if direct_attachment_open(ui, draft_id) {
        ui.add_enabled_ui(false, |ui| w::icon_button(ui, t, icons::PAPERCLIP, t!("Attachments"), false, 0));
    } else if let Some(choice) = attachment_menu_choice(ui, t, in_overlay, pending_image) {
        match choice {
            AttachmentChoice::Picker => {
                let picker = ImagePicker::new();
                ctx.data_mut(|d| d.insert_temp(picker_id, picker));
            }
            AttachmentChoice::Preview(attachment) => {
                stage_direct_attachment(&ctx, draft_id, state, recipient, attachment, frame);
            }
            AttachmentChoice::RemoveDraft => {
                replace_image_draft(&ctx, state.steam_id, state.launch_epoch, recipient, None);
            }
            AttachmentChoice::Canceled => {}
        }
        ctx.request_repaint();
        return true; // require a fresh confirmation frame after either selection path
    }
    if let Some(picker) = ctx.data_mut(|d| d.remove_temp::<ImagePicker>(picker_id)) {
        match picker.show(ui, t, picker_id) {
            PickerResult::Pending => {}
            PickerResult::Picked(path) => {
                stage_direct_attachment(&ctx, draft_id, state, recipient, ChatAttachment::Image(path), frame);
                ctx.request_repaint();
            }
            PickerResult::Canceled => {
                ctx.request_repaint();
            }
        }
        return true;
    }
    let Some((attachment, selected_frame)) = ctx.data(|d| d.get_temp::<ChatAttachment>(draft_id).zip(d.get_temp::<u64>(selected_id))) else { return false };
    let offline = attachment_offline_reason(state);
    // Take the visit-owned review as-is; there is no valid default review.
    let old = ctx.data_mut(|d| {
        let key = egui::util::id_type_map::RawKey::new::<LocalImageReview>(image_review_id);
        d.remove_temp_raw(key)
            .and_then(|value| value.downcast::<LocalImageReview>().ok())
            .map(|value| *value)
    });
    let mut image = match &attachment {
        ChatAttachment::Image(path) => old.filter(|image|
            image.matches(&ctx, state.steam_id, state.launch_epoch, recipient, path))
            .or_else(|| Some(LocalImageReview::stage(&ctx, state.steam_id, state.launch_epoch, recipient, path.clone()))),
        _ => None,
    };
    let result = attachment_review(ui, t, draft_id.with(("review", selected_frame)), &attachment,
        image.as_mut(), offline.is_none() && frame > selected_frame, offline);
    if result == AttachmentReview::Submit {
        client.send(Command::SendChatAttachment { recipient, attachment });
    }
    if matches!(result, AttachmentReview::Cancel | AttachmentReview::Submit | AttachmentReview::PickAgain) {
        let picker = (result == AttachmentReview::PickAgain).then(ImagePicker::new);
        ctx.data_mut(|d| {
            d.remove::<ChatAttachment>(draft_id);
            d.remove::<u64>(selected_id);
            if let Some(picker) = picker { d.insert_temp(picker_id, picker); }
        });
        ctx.request_repaint();
    } else if let Some(image) = image {
        ctx.data_mut(|d| d.insert_temp(image_review_id, image));
    }
    true // even a dismissed modal owns this frame's input
}

#[cfg(test)]
mod attachment_review_tests {
    use super::*;

    #[test]
    fn cancel_and_dismiss_win_over_submit_and_offline_keeps_review() {
        assert_eq!(review_decision(true, true, true, false), AttachmentReview::Cancel);
        assert_eq!(review_decision(true, true, false, true), AttachmentReview::Cancel);
        assert_eq!(review_decision(false, true, false, false), AttachmentReview::Keep);
        assert_eq!(review_decision(true, false, false, false), AttachmentReview::Keep);
        assert_eq!(review_decision(true, true, false, false), AttachmentReview::Submit);
    }
}

/// Message list plus composer. Used by Community, the Friends window and
/// the overlay. Returns a game invite the user chose to join.
pub fn chat_body(ui: &mut Ui, t: &Theme, state: &State, client: &impl Sender, friend: SteamId, input: &mut String, height: f32, in_overlay: bool) -> Option<Action> {
    chat_body_visible(ui, t, state, client, friend, input, height, in_overlay).0
}

pub(crate) fn chat_body_visible(ui: &mut Ui, t: &Theme, state: &State, client: &impl Sender,
    friend: SteamId, input: &mut String, height: f32, in_overlay: bool)
    -> (Option<Action>, Option<crate::app::VisibleChatReceipt>) {
    let recipient = ChatRecipient::Friend(friend);
    // The composer is drawn in child Ui scopes. Its modal and the visit
    // observer must use the same ID or switching peers retires the wrong key.
    let attachment_id = direct_attachment_id(ui, state, recipient);
    let attachment_visit_continues =
        observe_attachment_surface(ui.ctx(), AttachmentSurface::Direct(attachment_id));
    let notice_attachment_was_open = direct_attachment_open(ui, attachment_id);
    let empty = Vec::new();
    let msgs = state.chats.get(&friend).unwrap_or(&empty);
    let visit = super::chat_render::observe_direct_preview(ui.ctx(), state.steam_id, state.launch_epoch,
        friend, state.online() && state.phase == client::state::Phase::LoggedIn
            && crate::offline_ui::session_owner(state) == Some(state.steam_id));
    let mut join = None;
    // The messages get exactly what the composer (measured last frame)
    // leaves, so the whole thing never needs more than `height`. Inside a
    // resizable window, needing even a little more made it grow every frame.
    let composer_id = ui.scope_id().with(("chat-composer", friend));
    let composer = ui.data(|d| d.get_temp::<f32>(composer_id)).unwrap_or(46.0);
    let gap = 8.0;
    let spacing = ui.spacing().item_spacing.y;
    let list = (height - composer - gap - spacing).floor().max(40.0);
    let feed = egui::ScrollArea::vertical()
        .id_salt(("chat", friend))
        .max_height(list)
        .min_scrolled_height(list)
        .auto_shrink([false, false])
        .stick_to_bottom(true)
        .show(ui, |ui| {
            if msgs.is_empty() {
                w::empty(ui, t, icons::CHAT, t!("No messages yet"), t!("Say hi!"));
            }
            let mut last: Option<(SteamId, u64)> = None;
            // Nothing to show (e.g. markup we don't draw): skip it.
            for (index, m) in msgs.iter().enumerate().filter(|(_, m)| !m.text.is_empty() || !m.media.is_empty() || m.invite.is_some() || m.group_invite.is_some()) {
                // Hash private message identity without feeding raw data to
                // egui's debug-ID cache.
                use std::hash::{BuildHasher, Hash, Hasher, RandomState};
                static HASHER: std::sync::LazyLock<RandomState> = std::sync::LazyLock::new(RandomState::new);
                let mut hash = HASHER.build_hasher();
                (index, m.from, m.time, &m.text).hash(&mut hash);
                for item in &m.media {
                    (item.kind as u8, &item.url, &item.label, item.trusted).hash(&mut hash);
                }
                let message_id = egui::Id::new(("direct-preview", hash.finish()));
                let new_group = last.is_none_or(|(from, time)| from != m.from || m.time.saturating_sub(time) > 300);
                if new_group {
                    ui.add_space(10.0);
                    let p = state.persona(m.from);
                    let name = if p.name.is_empty() { t!("You").to_string() } else { p.name };
                    let color = if m.from == state.steam_id { t.accent } else { t.text };
                    chat_message_group(ui, t, p.avatar_hash.as_deref(), (name, color, m.time), |ui| {
                        message(ui, t, state, client, m, &mut join, visit, message_id);
                    });
                } else {
                    chat_message_continuation(ui, |ui| {
                        message(ui, t, state, client, m, &mut join, visit, message_id);
                    });
                }
                last = Some((m.from, m.time));
            }
            if state.is_typing(friend) {
                ui.add_space(6.0);
                ui.label(w::text(t!("{name} is typing…", name = state.persona(friend).name), 12.5, t.text_faint).italics());
                ui.ctx().request_repaint_after(std::time::Duration::from_secs(1));
            }
        });
    ui.add_space(gap);
    let r = egui::Frame::new()
        .fill(t.raised)
        .stroke(Stroke::new(1.0, t.border))
        .corner_radius(t.corner())
        .inner_margin(Margin::symmetric(12, 8))
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                let recipient = ChatRecipient::Friend(friend);
                let attachment_was_open = direct_attachment_open(ui, attachment_id);
                let draft_editor = ui.make_persistent_id(("friend-input", state.steam_id, friend));
                let focus_return = attachment_id.with("return-draft-focus");
                let frame = ui.ctx().cumulative_frame_nr();
                if let Some(closed_at) = ui.data(|d| d.get_temp::<u64>(focus_return)) {
                    let abandoned = !attachment_visit_continues || attachment_was_open
                        || frame > closed_at.saturating_add(2) || !ui.input(|i| i.focused);
                    let unblocked = frame > closed_at
                        && ui.memory(|mem| mem.allows_interaction(ui.layer_id()));
                    if abandoned || unblocked {
                        ui.data_mut(|d| d.remove::<u64>(focus_return));
                        if !abandoned && !ui.input(|i| i.pointer.any_pressed() || i.key_pressed(Key::Tab)) {
                            ui.memory_mut(|mem| {
                                if mem.focused().is_none() {
                                    mem.request_focus(draft_editor);
                                }
                            });
                        }
                    } else {
                        // The dismissed modal still masks the first pass below it.
                        ui.ctx().request_repaint();
                    }
                }
                let before = input.len();
                let r = ui.add_enabled(
                    !attachment_was_open,
                    egui::TextEdit::singleline(input)
                        .id(draft_editor)
                        .interactive(!attachment_was_open)
                        .hint_text(w::text(t!("Message {name}", name = state.persona(friend).name), 14.0, t.text_faint))
                        .font(w::font(14.5))
                        .frame(egui::Frame::NONE)
                        .desired_width((ui.available_width() - 80.0).max(0.0)),
                ).with_edit_menu();
                if !attachment_was_open && state.online() && input.len() > before && before == 0 {
                    client.send(Command::Typing { to: friend });
                }
                let send = !attachment_was_open && r.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter));
                let attachment_owns_frame = chat_attachment_menu(ui, t, state, client, recipient, in_overlay, attachment_id);
                if attachment_was_open && !direct_attachment_open(ui, attachment_id) {
                    // Keep first-frame input, then finish the handoff after egui
                    // retires the old modal layer and can retain composer focus.
                    r.request_focus();
                    ui.data_mut(|d| d.insert_temp(focus_return, frame));
                    ui.ctx().request_repaint();
                }
                let text_enabled = !attachment_was_open && !attachment_owns_frame;
                let clicked = ui.add_enabled_ui(text_enabled, |ui| {
                    w::icon_button(ui, t, icons::SEND, t!("Send"), false, 0).clicked()
                }).inner;
                if text_enabled && state.online() && (send || clicked) && !input.trim().is_empty()
                    && client.queue_text(state.steam_id, Command::SendMessage { to: friend, text: input.trim().to_string() })
                {
                    input.clear();
                    r.request_focus();
                }
            });
        });
    let measured = r.response.rect.height();
    if (measured - composer).abs() > 0.5 {
        ui.data_mut(|d| d.insert_temp(composer_id, measured));
        ui.ctx().request_repaint();
    }
    let proof = if !in_overlay && state.chats.contains_key(&friend) && !notice_attachment_was_open
        && !direct_attachment_open(ui, attachment_id) {
        crate::app::VisibleChatReceipt::painted(state, crate::app::VisibleChatTarget::Friend(friend),
            ui, feed.inner_rect, ui.ctx().cumulative_frame_nr())
    } else { None };
    (join, proof)
}

const CHAT_AVATAR_SIZE: i8 = 34;
const CHAT_AVATAR_GAP: i8 = 10;

pub(super) fn chat_message_group(
    ui: &mut Ui,
    t: &Theme,
    avatar_hash: Option<&str>,
    (name, color, time): (String, egui::Color32, u64),
    body: impl FnOnce(&mut Ui),
) {
    ui.horizontal_top(|ui| {
        ui.spacing_mut().item_spacing.x = f32::from(CHAT_AVATAR_GAP);
        w::avatar(ui, t, &art::avatar(avatar_hash), f32::from(CHAT_AVATAR_SIZE), None);
        ui.vertical(|ui| {
            ui.spacing_mut().item_spacing.y = 4.0;
            egui::Frame::new().inner_margin(Margin { top: 2, ..Margin::ZERO }).show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 8.0;
                    ui.label(w::text_semibold(name, 14.0, color));
                    ui.label(w::text(format_time(time), 11.5, t.text_faint));
                });
            });
            body(ui);
        });
    });
}

pub(super) fn chat_message_continuation(ui: &mut Ui, body: impl FnOnce(&mut Ui)) {
    egui::Frame::new()
        .inner_margin(Margin { left: CHAT_AVATAR_SIZE + CHAT_AVATAR_GAP, ..Margin::ZERO })
        .show(ui, body);
}

/// One message: its text, media previews, plus any game invite or group chat invite card.
fn message(ui: &mut Ui, t: &Theme, state: &State, client: &impl Sender, m: &model::ChatMessage, join: &mut Option<Action>,
    visit: Option<super::chat_render::GroupPreviewVisit>, message_id: egui::Id) {
    if !m.text.is_empty() && !(m.invite.is_some() && m.text.contains("steam://run/")) {
        let resp = super::chat_render::render_message_text(ui, t, &m.text, &m.media, t.text);
        resp.context_menu(|ui| super::chat_render::context_menu_items(ui, t, &m.text, &m.media));
    }
    super::chat_render::render_direct_media(ui, t, &m.text, &m.media, visit, message_id);
    if m.text.is_empty() && !m.media.is_empty() {
        let (_, filler) = ui.allocate_exact_size(vec2(1.0, 1.0), Sense::click());
        filler.context_menu(|ui| super::chat_render::context_menu_items(ui, t, &m.text, &m.media));
    }
    if let Some(inv) = &m.invite {
        game_invite_card(ui, t, state, m.from, m.time, inv, m.from == state.steam_id, join);
    }
    if let Some(ginv) = &m.group_invite {
        group_chat::invite_card(ui, t, state, client, ginv, m.from == state.steam_id, join);
    }
}

/// Tracks desktop chat invite session scope across disconnects, reconnects, and
/// account switches so stale pre-disconnect lobby invites cannot be joined.
#[derive(Clone, Debug, Default)]
pub(crate) struct InviteSessionGuard {
    account: SteamId,
    epoch: u64,
    was_online: bool,
    seen_online: HashSet<u64>,
    retired: HashSet<u64>,
}

impl InviteSessionGuard {
    pub(crate) fn sync_session(&mut self, account: SteamId, online: bool) {
        if account != self.account {
            self.account = account;
            self.epoch = self.epoch.wrapping_add(1).max(1);
            self.was_online = online;
            self.seen_online.clear();
            self.retired.clear();
            return;
        }
        if !online && self.was_online {
            self.was_online = false;
            self.retired.extend(self.seen_online.drain());
        } else if online && !self.was_online {
            self.was_online = true;
            self.epoch = self.epoch.wrapping_add(1).max(1);
        }
    }

    pub(crate) fn fingerprint(account: SteamId, from: SteamId, time: u64, inv: &model::GameInvite) -> u64 {
        use std::hash::{Hash, Hasher};
        let mut h = std::collections::hash_map::DefaultHasher::new();
        account.hash(&mut h);
        from.hash(&mut h);
        time.hash(&mut h);
        inv.app_id.hash(&mut h);
        inv.connect.hash(&mut h);
        h.finish()
    }

    pub(crate) fn allow(&mut self, fp: u64, online: bool) -> bool {
        if !online || self.account == 0 {
            self.retired.insert(fp);
            return false;
        }
        if self.retired.contains(&fp) {
            return false;
        }
        self.seen_online.insert(fp);
        true
    }
}

pub(crate) fn invite_joinable(state: &State, from: SteamId, inv: &model::GameInvite) -> bool {
    if state.steam_id == 0
        || state.phase != client::state::Phase::LoggedIn
        || !state.online()
        || from == 0
        || from == state.steam_id
        || inv.app_id == 0
    {
        return false;
    }
    if matches!(
        state.friends.get(&from),
        Some(model::Relationship::Blocked | model::Relationship::Ignored)
    ) {
        return false;
    }
    if !inv.connect.is_empty() {
        if inv.connect.len() >= 256 {
            return false;
        }
        let Ok(args) = model::safe_connect_tokens(&inv.connect) else {
            return false;
        };
        if args.is_empty() {
            return false;
        }
        if args[0] == "+connect_lobby" {
            let lobby_id = args.get(1).and_then(|s| s.parse::<u64>().ok()).unwrap_or(0);
            if lobby_id == 0 {
                return false;
            }
        }
        if state.friends.get(&from) == Some(&model::Relationship::Friend) {
            let live_match = state.personas.get(&from).is_some_and(|p| {
                p.steam_id == from
                    && p.game_app_id == Some(inv.app_id)
                    && !matches!(p.state, PersonaState::Offline | PersonaState::Invisible)
                    && p.join_args().as_deref() == Some(inv.connect.as_str())
            });
            if !live_match {
                return false;
            }
        }
    }
    true
}

pub(crate) fn game_invite_card(
    ui: &mut Ui,
    t: &Theme,
    state: &State,
    from: SteamId,
    time: u64,
    inv: &model::GameInvite,
    mine: bool,
    join: &mut Option<Action>,
) {
    let name = state.app_name(inv.app_id).map(String::from).unwrap_or_else(|| t!("App {id}", id = inv.app_id).to_string());
    let width = ui.available_width().min(380.0);
    let can_join = if !mine {
        let online = state.steam_id != 0
            && state.phase == client::state::Phase::LoggedIn
            && state.online();
        let guard_id = egui::Id::unique("desktop-game-invite-guard");
        let mut guard = ui
            .ctx()
            .data(|d| d.get_temp::<InviteSessionGuard>(guard_id))
            .unwrap_or_default();
        guard.sync_session(state.steam_id, online);
        let fp = InviteSessionGuard::fingerprint(state.steam_id, from, time, inv);
        let allowed = guard.allow(fp, online) && invite_joinable(state, from, inv);
        ui.ctx().data_mut(|d| d.insert_temp(guard_id, guard));
        allowed
    } else {
        false
    };
    egui::Frame::new()
        .fill(t.raised)
        .stroke(Stroke::new(1.0, t.border))
        .corner_radius(t.corner())
        .inner_margin(Margin::same(8))
        .show(ui, |ui| {
            ui.set_width((width - 16.0).max(0.0));
            ui.horizontal(|ui| {
                let (r, _) = ui.allocate_exact_size(vec2(107.0, 50.0), Sense::hover());
                w::image_or_title(ui, t, r, &art::header(inv.app_id), &name, t.corner_small());
                ui.add_space(4.0);
                ui.vertical(|ui| {
                    ui.spacing_mut().item_spacing.y = 2.0;
                    let head = if mine { t!("YOU SENT A GAME INVITE") } else { t!("INVITED YOU TO PLAY") };
                    ui.label(w::text_bold(head, 10.5, t.text_faint));
                    ui.add(egui::Label::new(w::text_bold(&name, 14.0, t.text)).truncate());
                    if !mine {
                        if can_join {
                            let label = if inv.connect.is_empty() { t!("Play") } else { t!("Join game") };
                            if w::button(ui, t, Some(icons::PLAY), label, w::Kind::Primary, w::Size::Sm).clicked() {
                                *join = Some(Action::JoinGame { app_id: inv.app_id, connect: inv.connect.clone() });
                            }
                        } else {
                            ui.label(w::text(t!("Unavailable"), 12.0, t.text_faint));
                        }
                    }
                });
            });
        });
}

pub(crate) fn format_time(unix: u64) -> String {
    if unix == 0 {
        return String::new();
    }
    ui::ago(unix)
}

/// Compact friend list for the Community sidebar.
fn friend_list(ui: &mut Ui, t: &Theme, state: &State, filter: &str, selected: Option<SteamId>) -> Option<SteamId> {
    let f = filter.to_lowercase();
    let mut list = state.friend_list();
    list.retain(|p| f.is_empty() || p.name.to_lowercase().contains(&f));
    // Unread first, then in game, online, offline.
    list.sort_by_key(|p| {
        let unread = state.unread.get(&p.steam_id).copied().unwrap_or(0);
        (unread == 0, !p.in_game(), p.state == PersonaState::Offline, p.name.to_lowercase())
    });
    let mut clicked = None;
    egui::ScrollArea::vertical().id_salt("community-list").auto_shrink([false, false]).show(ui, |ui| {
        if list.is_empty() {
            ui.label(w::text(t!("No friends to show"), 13.0, t.text_faint));
        }
        for p in &list {
            let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 50.0), Sense::click());
            let hover = ui.ctx().animate_bool_with_time(resp.id, resp.hovered(), 0.1);
            if selected == Some(p.steam_id) {
                ui.painter().rect_filled(rect, t.corner_small(), t.surface_hover);
            } else if hover > 0.0 {
                ui.painter().rect_filled(rect, t.corner_small(), w::mix(egui::Color32::TRANSPARENT, t.surface, hover));
            }
            let mut c = ui.new_child(egui::UiBuilder::new().max_rect(rect.shrink2(vec2(6.0, 6.0))).layout(Layout::left_to_right(Align::Center)));
            w::avatar(&mut c, t, &art::avatar(p.avatar_hash.as_deref()), 36.0, Some(crate::shell::status_color(t, p)));
            c.add_space(8.0);
            c.vertical(|ui| {
                ui.spacing_mut().item_spacing.y = 1.0;
                ui.add_space(2.0);
                let off = p.state == PersonaState::Offline;
                ui.add(egui::Label::new(w::text_medium(&p.name, 14.0, if off { t.text_faint } else { t.text })).truncate());
                let status = if state.is_typing(p.steam_id) {
                    t!("typing…").to_string()
                } else if let Some(m) = state.chats.get(&p.steam_id).and_then(|c| c.last()) {
                    super::chat_render::toast_preview(&m.text, &m.media)
                } else {
                    crate::shell::status_text(state, p)
                };
                ui.add(egui::Label::new(w::text(status, 12.0, t.text_dim)).truncate());
            });
            if let Some(n) = state.unread.get(&p.steam_id).filter(|n| **n > 0) {
                let cc = rect.right_center() - vec2(16.0, 0.0);
                ui.painter().circle_filled(cc, 9.0, t.accent);
                ui.painter().text(cc, egui::Align2::CENTER_CENTER, n.min(&99).to_string(), w::font_bold(10.0), t.on_accent);
            }
            if resp.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                clicked = Some(p.steam_id);
            }
        }
    });
    clicked
}

impl Community {
    /// The friends page, laid out like Steam's: a menu on the left and the
    /// friends in a grid, grouped by in game / online / offline.
    fn overview(&mut self, ui: &mut Ui, t: &Theme, ctx: &mut Ctx) {
        let state = ctx.state;
        let count = |rel: model::Relationship| state.friends.values().filter(|r| **r == rel).count();
        let (friends_n, invites_n) = (count(model::Relationship::Friend), count(model::Relationship::RequestRecipient));
        let blocked_n = state.friends.values().filter(|r| matches!(r, model::Relationship::Blocked | model::Relationship::Ignored)).count();
        egui::Frame::new().inner_margin(Margin::same(28)).show(ui, |ui| {
            ui.horizontal_top(|ui| {
                // Left menu.
                ui.allocate_ui_with_layout(vec2(220.0, ui.available_height()), Layout::top_down(Align::Min), |ui| {
                    ui.set_width(220.0);
                    ui.label(w::caption_text(&t, &format!("{}  {}", icons::USERS, w::sentence_case(t!("FRIENDS")))));
                    ui.add_space(4.0);
                    let players_n = {
                        let mut seen = HashSet::new();
                        for (id, _, _) in &state.session_coplay {
                            seen.insert(*id);
                        }
                        if let Some(Ok(list)) = &state.recent_players {
                            for p in list {
                                seen.insert(p.steam_id);
                            }
                        }
                        seen.len()
                    };
                    let items = [
                        (FriendsTab::Friends, icons::USER, t!("Your friends"), friends_n),
                        (FriendsTab::Groups, icons::USERS_THREE, t!("Group chats"), state.chat_groups.len()),
                        (FriendsTab::Players, icons::CLOCK, t!("Players"), players_n),
                        (FriendsTab::Add, icons::USER_PLUS, t!("Add a friend"), 0),
                        (FriendsTab::Invites, icons::BELL, t!("Invites"), invites_n),
                        (FriendsTab::Blocked, icons::LOCK_SIMPLE, t!("Blocked"), blocked_n),
                    ];
                    for (tab, icon, label, n) in items {
                        let (r, resp) = ui.allocate_exact_size(vec2(220.0, 34.0), Sense::click());
                        let on = self.tab == tab;
                        let hover = resp.hovered();
                        if on || hover {
                            ui.painter().rect_filled(r, t.corner_small(), if on { w::active_fill(t) } else { t.raised });
                        }
                        let c = if on { t.accent } else if hover { t.text } else { t.text_dim };
                        ui.painter().text(pos2(r.left() + 18.0, r.center().y), Align2::CENTER_CENTER, icon, w::font(16.0), c);
                        ui.painter().text(pos2(r.left() + 40.0, r.center().y), Align2::LEFT_CENTER, label, w::font_medium(13.5), c);
                        if n > 0 {
                            let highlight = tab == FriendsTab::Invites;
                            let txt = n.to_string();
                            let g = ui.painter().layout_no_wrap(txt, w::font_bold(11.0), if highlight { t.on_accent } else { t.text_faint });
                            let pill = Rect::from_center_size(pos2(r.right() - 10.0 - g.size().x / 2.0 - 4.0, r.center().y), g.size() + vec2(10.0, 4.0));
                            if highlight {
                                ui.painter().rect_filled(pill, CornerRadius::same(8), t.accent);
                            }
                            ui.painter().galley(pill.center() - g.size() / 2.0, g, t.text);
                        }
                        if resp.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                            self.tab = tab;
                        }
                    }
                    ui.add_space(14.0);
                    if w::button(ui, t, Some(icons::LIGHTNING), t!("Friends activity"), w::Kind::Secondary, w::Size::Sm).clicked() {
                        ctx.navigate(super::community_home::PAGE, None);
                    }
                });
                ui.add_space(24.0);
                // Main area.
                ui.vertical(|ui| {
                    egui::ScrollArea::vertical().id_salt("friends-page").auto_shrink([false, false]).show(ui, |ui| match self.tab {
                        FriendsTab::Friends => self.friends_grid(ui, t, ctx, friends_n),
                        FriendsTab::Groups => self.groups_grid(ui, t, ctx),
                        FriendsTab::Players => self.recent_players_view(ui, t, ctx),
                        FriendsTab::Add => self.add_friend(ui, t, ctx),
                        FriendsTab::Invites => self.invites(ui, t, ctx),
                        FriendsTab::Blocked => self.blocked(ui, t, ctx),
                    });
                });
            });
        });
        self.remove_dialog(ui, t, ctx);
    }

    fn groups_grid(&mut self, ui: &mut Ui, t: &Theme, ctx: &mut Ctx) {
        let groups = ctx.state.group_list();
        ui.horizontal(|ui| {
            ui.label(w::text_bold(format!("{}  {}", icons::USERS_THREE, w::sentence_case(t!("GROUP CHATS"))), 15.0, t.text));
            ui.label(w::text_bold(groups.len().to_string(), 13.0, t.accent));
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if w::button(ui, t, Some(icons::PLUS), t!("Create group chat"), w::Kind::Primary, w::Size::Sm).clicked() {
                    self.group_ui.open_create();
                }
                if w::button(ui, t, Some(icons::LINK), t!("Join by invite link"), w::Kind::Secondary, w::Size::Sm).clicked() {
                    self.group_ui.open_join_link();
                }
            });
        });
        ui.add_space(12.0);
        if groups.is_empty() {
            w::empty(ui, t, icons::USERS_THREE, t!("No group chats yet"), t!("Start a group chat with friends or join via an invite link."));
            return;
        }
        for g in groups {
            let name = ctx.state.group_display_name(g);
            let unread = g.unread_count();
            egui::Frame::new().fill(t.raised).corner_radius(t.corner_small()).inner_margin(Margin::symmetric(14, 10)).show(ui, |ui| {
                ui.set_width(ui.available_width().min(720.0));
                ui.horizontal(|ui| {
                    group_chat::group_avatar(ui, t, g, &name, 42.0);
                    ui.add_space(4.0);
                    ui.vertical(|ui| {
                        ui.spacing_mut().item_spacing.y = 2.0;
                        ui.label(w::text_semibold(&name, 14.5, t.text));
                        let members = t!("{n} members", n = g.active_member_count.max(g.members.len() as u32));
                        let channels = t!("{n} channels", n = g.rooms.len());
                        let sub = if g.tagline.is_empty() { format!("{members} · {channels}") } else { format!("{} · {members}", g.tagline) };
                        ui.label(w::text(sub, 12.5, t.text_dim));
                    });
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if w::button(ui, t, Some(icons::CHAT), t!("Open"), w::Kind::Primary, w::Size::Sm).clicked() {
                            self.selected = Some(ChatTarget::Group(g.id));
                            self.group_ui.chat_id = None;
                        }
                        if unread > 0 {
                            w::pill(ui, &t!("{n} unread", n = unread), t.on_accent, t.accent);
                        }
                    });
                });
            });
            ui.add_space(8.0);
        }
    }

    fn friends_grid(&mut self, ui: &mut Ui, t: &Theme, ctx: &mut Ctx, total: usize) {
        ui.horizontal(|ui| {
            ui.label(w::text_bold(format!("{}  {}", icons::USER, w::sentence_case(t!("YOUR FRIENDS"))), 15.0, t.text));
            ui.label(w::text_bold(total.to_string(), 13.0, t.accent));
        });
        ui.add_space(8.0);
        w::search(ui, t, &mut self.search, &t!("Search friends by name or game"), 420.0);
        ui.add_space(14.0);
        let all = community_friends_filtered(ctx.state, &self.search);
        let in_game: Vec<_> = all.iter().filter(|p| p.in_game()).cloned().collect();
        let online: Vec<_> = all.iter().filter(|p| !p.in_game() && p.state != PersonaState::Offline).cloned().collect();
        let offline: Vec<_> = all.iter().filter(|p| !p.in_game() && p.state == PersonaState::Offline).cloned().collect();
        if all.is_empty() {
            ui.label(w::text(t!("No friends match."), 13.5, t.text_faint));
        }
        for (title, list) in [(t!("IN GAME"), in_game), (t!("ONLINE"), online), (t!("OFFLINE"), offline)] {
            if list.is_empty() {
                continue;
            }
            ui.label(w::caption_text(t, &format!("{title} · {}", list.len())));
            ui.add_space(8.0);
            // Cards fill the row edge to edge, like the library's shelves.
            let gap = 10.0;
            let avail = ui.available_width();
            let cols = (((avail + gap) / (280.0 + gap)).floor() as usize).max(1);
            let card = vec2(((avail - gap * (cols - 1) as f32) / cols as f32).floor(), 56.0);
            for row in list.chunks(cols) {
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = gap;
                    for p in row {
                        self.friend_card(ui, t, ctx, p, card);
                    }
                });
                ui.add_space(gap);
            }
            ui.add_space(10.0);
        }
    }

    fn friend_card(&mut self, ui: &mut Ui, t: &Theme, ctx: &mut Ctx, p: &model::Persona, size: egui::Vec2) {
        let (r, resp) = ui.allocate_exact_size(size, Sense::click());
        let hover = ui.ctx().animate_bool_with_time(resp.id, resp.hovered(), 0.1);
        let color = crate::shell::status_color(t, p);
        let offline = p.state == PersonaState::Offline;
        // NEVKO card: one flat fill, the avatar inset with a status dot (no
        // colored stripe down the side).
        let fill = w::mix(t.raised, t.surface_hover, hover);
        ui.painter().rect_filled(r, t.corner_small(), fill);
        let side = size.y - 16.0;
        let av = Rect::from_min_size(r.min + vec2(8.0, 8.0), vec2(side, side));
        let ar = CornerRadius::same(6);
        if !w::paint_cover(ui, av, &art::avatar(p.avatar_hash.as_deref()), ar) {
            w::skeleton(ui, t, av, ar);
        }
        if offline {
            ui.painter().rect_filled(av, ar, egui::Color32::from_black_alpha(110));
        }
        let dot = av.right_bottom() - vec2(1.0, 1.0);
        ui.painter().circle_filled(dot, 6.0, fill);
        ui.painter().circle_filled(dot, 4.0, color);
        let x = av.right() + 12.0;
        let max_w = r.right() - x - 8.0;
        let fit = |text: String, font: egui::FontId, c: egui::Color32| {
            let mut job = egui::text::LayoutJob::simple_singleline(text, font, c);
            job.wrap = egui::text::TextWrapping::truncate_at_width(max_w);
            ui.painter().layout_job(job)
        };
        let name_color = if p.in_game() { t.in_game } else if offline { t.text_dim } else { t.accent };
        let name = fit(community_friend_display_name(p, false), w::font_semibold(14.0), name_color);
        let status = fit(crate::shell::status_text(ctx.state, p), w::font(12.0), if offline { t.text_faint } else { color });
        ui.painter().galley(pos2(x, r.top() + 10.0), name, name_color);
        ui.painter().galley(pos2(x, r.top() + 30.0), status, color);
        let resp = resp.on_hover_cursor(egui::CursorIcon::PointingHand);
        if resp.clicked() {
            ctx.act(Action::OpenChat(p.steam_id));
        }
        resp.context_menu(|ui| {
            if ui.button(format!("{}   {}", icons::CHAT, t!("Send a message"))).clicked() {
                ctx.act(Action::OpenChat(p.steam_id));
                ui.close();
            }
            if ui.button(format!("{}   {}", icons::USER_CIRCLE, t!("View profile"))).clicked() {
                ctx.navigate("profile", Some(p.steam_id.to_string()));
                ui.close();
            }
            if ui.button(format!("{}   {}", icons::BACKPACK, t!("Inventory"))).clicked() {
                ctx.navigate("inventory", Some(p.steam_id.to_string()));
                ui.close();
            }
            ui.separator();
            if ui.button(format!("{}   {}", icons::X, t!("Remove friend…"))).clicked() {
                self.remove_confirm = Some(p.steam_id);
                ui.close();
            }
        });
    }

    fn remove_dialog(&mut self, ui: &mut Ui, t: &Theme, ctx: &mut Ctx) {
        let Some(id) = self.remove_confirm else { return };
        let name = ctx.state.persona(id).name;
        let mut done = false;
        ui::widgets::modal(ui.ctx(), egui::Id::unique(("remove-friend", id))).show(ui.ctx(), |ui| {
            ui.set_width(360.0);
            ui.label(w::text_bold(t!("Remove {name} from friends?", name = name), 17.0, t.text));
            ui.add_space(10.0);
            ui.horizontal(|ui| {
                if w::button(ui, t, Some(icons::X), t!("Remove friend"), w::Kind::Danger, w::Size::Md).clicked() {
                    ctx.send(client::Command::RemoveFriend { steam_id: id });
                    done = true;
                }
                if w::button(ui, t, None, t!("Cancel"), w::Kind::Ghost, w::Size::Md).clicked() {
                    done = true;
                }
            });
        });
        if done {
            self.remove_confirm = None;
        }
    }

    fn add_friend(&mut self, ui: &mut Ui, t: &Theme, ctx: &mut Ctx) {
        ui.label(w::text_bold(t!("Add a friend"), 20.0, t.text));
        ui.add_space(10.0);
        let code = (ctx.state.steam_id & 0xFFFF_FFFF).to_string();
        w::panel(t).show(ui, |ui| {
            ui.set_width(ui.available_width().min(620.0));
            ui.label(w::caption_text(&t, t!("YOUR FRIEND CODE")));
            ui.horizontal(|ui| {
                ui.label(w::text_bold(&code, 24.0, t.text));
                if w::button(ui, t, Some(icons::COPY), t!("Copy"), w::Kind::Secondary, w::Size::Sm).clicked() {
                    ui.ctx().copy_text(code.clone());
                    ctx.toast(t!("Friend code copied"));
                }
            });
            ui.label(w::text(t!("Share it with a friend so they can add you."), 12.5, t.text_dim));
        });
        ui.add_space(12.0);
        w::panel(t).show(ui, |ui| {
            ui.set_width(ui.available_width().min(620.0));
            ui.label(w::caption_text(&t, t!("ADD BY FRIEND CODE OR PROFILE LINK")));
            ui.add_space(4.0);
            let target = parse_friend(&self.add);
            ui.horizontal(|ui| {
                ui.add(egui::TextEdit::singleline(&mut self.add).hint_text(t!("e.g. 836957442 or steamcommunity.com/profiles/…")).desired_width(380.0).margin(vec2(10.0, 8.0))).with_edit_menu();
                ui.add_enabled_ui(target.is_some(), |ui| {
                    if w::button(ui, t, Some(icons::USER_PLUS), t!("Send invite"), w::Kind::Primary, w::Size::Md).clicked() {
                        if let Some(id) = target {
                            ctx.send(client::Command::AddFriend { steam_id: id });
                            ctx.toast(t!("Friend invite sent"));
                            self.add.clear();
                        }
                    }
                });
            });
            if !self.add.trim().is_empty() && target.is_none() {
                ui.label(w::text(t!("Enter a friend code (numbers) or a link like steamcommunity.com/profiles/7656…"), 12.0, t.away));
            }
        });
    }

    fn invites(&mut self, ui: &mut Ui, t: &Theme, ctx: &mut Ctx) {
        use client::FriendRequestDecision as Decision;
        let pick = |rel: model::Relationship| -> Vec<model::Persona> { ctx.state.friends.iter().filter(|(_, r)| **r == rel).map(|(id, _)| ctx.state.persona(*id)).collect() };
        let received = pick(model::Relationship::RequestRecipient);
        let sent = pick(model::Relationship::RequestInitiator);
        ui.label(w::text_bold(t!("Invites"), 20.0, t.text));
        ui.add_space(10.0);
        if !ctx.state.friend_request_roster_ready() {
            ui.label(w::text(t!("Not confirmed"), 13.5, t.text_faint));
        } else if received.is_empty() && sent.is_empty() {
            ui.label(w::text(t!("No pending invites."), 13.5, t.text_faint));
        }
        for (title, list, incoming) in [(t!("RECEIVED"), received, true), (t!("SENT"), sent, false)] {
            if list.is_empty() {
                continue;
            }
            ui.label(w::text_bold(format!("{title}  ·  {}", list.len()), 11.5, t.text_faint));
            ui.add_space(6.0);
            for p in &list {
                let witness = ctx.state.friend_request_witness(p.steam_id);
                let previous = self.friend_request_receipts.get(&p.steam_id).filter(|entry|
                    ctx.state.friend_request_login_current(entry.receipt.witness()));
                // Exact stable row scope and revision-bound action IDs prevent
                // a press on an old row/relationship from becoming a new action.
                let row_scope = ("friend-request", ctx.state.steam_id, ctx.state.launch_epoch, p.steam_id, incoming);
                let mut picked = None;
                ui.push_id(row_scope, |ui| {
                    egui::Frame::new().fill(t.surface).corner_radius(CornerRadius::same(4)).inner_margin(Margin::symmetric(10, 8)).show(ui, |ui| {
                        ui.set_width(ui.available_width().min(720.0));
                        ui.horizontal(|ui| {
                            w::avatar(ui, t, &art::avatar(p.avatar_hash.as_deref()), 36.0, None);
                            let name = if p.name.is_empty() { p.steam_id.to_string() } else { p.name.clone() };
                            ui.label(w::text_semibold(name, 14.0, t.text));
                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                let mut decide = |ui: &mut Ui, decision, icon, kind| {
                                    let allowed = friend_request_button_allowed(witness, previous, decision);
                                    ui.push_id((witness, decision), |ui| {
                                        ui.add_enabled_ui(allowed, |ui| {
                                            let clicked = w::button(ui, t, Some(icon), friend_request_action_text(decision),
                                                kind, w::Size::Sm).clicked();
                                            if allowed && clicked { picked = Some(decision); }
                                        });
                                    });
                                };
                                if incoming {
                                    decide(ui, Decision::Ignore, icons::X, w::Kind::Ghost);
                                    decide(ui, Decision::Accept, icons::CHECK, w::Kind::Primary);
                                } else {
                                    decide(ui, Decision::Cancel, icons::X, w::Kind::Ghost);
                                }
                                if w::button(ui, t, Some(icons::USER_CIRCLE), t!("Profile"), w::Kind::Secondary, w::Size::Sm).clicked() {
                                    ctx.navigate("profile", Some(p.steam_id.to_string()));
                                }
                            });
                        });
                        if let Some(previous) = previous {
                            let status = previous.reported.unwrap_or_else(|| previous.receipt.status());
                            ui.label(w::text(friend_request_status_text(status), 12.0, t.text_dim));
                        } else if witness.is_none() {
                            ui.label(w::text(t!("Not confirmed"), 12.0, t.text_faint));
                        }
                    });
                });
                if let (Some(witness), Some(decision)) = (witness, picked) {
                    if self.friend_request_receipts.len() >= 64
                        && !self.friend_request_receipts.contains_key(&p.steam_id)
                    {
                        ctx.toast(t!("Request rejected"));
                    } else if let Some(receipt) = ctx.try_friend_request_decision(witness, decision) {
                        self.friend_request_receipts.insert(p.steam_id, FriendRequestUiReceipt { receipt, reported: None });
                        self.friend_request_repaint = Some(ui.ctx().clone());
                        ui.ctx().request_repaint();
                    } else {
                        ctx.toast(t!("Request rejected"));
                    }
                }
                ui.add_space(6.0);
            }
            ui.add_space(10.0);
        }
    }

    fn blocked(&mut self, ui: &mut Ui, t: &Theme, ctx: &mut Ctx) {
        ui.label(w::text_bold(t!("Blocked"), 20.0, t.text));
        ui.label(w::text(t!("They can't message you or send invites."), 13.0, t.text_dim));
        ui.add_space(10.0);
        let list: Vec<model::Persona> = ctx.state.friends.iter().filter(|(_, r)| matches!(r, model::Relationship::Blocked | model::Relationship::Ignored)).map(|(id, _)| ctx.state.persona(*id)).collect();
        if list.is_empty() {
            ui.label(w::text(t!("You haven't blocked anyone."), 13.5, t.text_faint));
        }
        for p in &list {
            ui.horizontal(|ui| {
                w::avatar(ui, t, &art::avatar(p.avatar_hash.as_deref()), 32.0, None);
                let name = if p.name.is_empty() { p.steam_id.to_string() } else { p.name.clone() };
                ui.label(w::text_semibold(name, 13.5, t.text));
                if ui.link(w::text(t!("Profile"), 12.5, t.accent)).clicked() {
                    ctx.navigate("profile", Some(p.steam_id.to_string()));
                }
            });
            ui.add_space(4.0);
        }
    }

    fn recent_players_view(&mut self, ui: &mut Ui, t: &Theme, ctx: &mut Ctx) {
        if !self.players_loaded && ctx.state.online() {
            self.players_loaded = true;
            ctx.send(Command::LoadRecentPlayers);
        }
        ui.horizontal(|ui| {
            ui.label(w::text_bold(t!("Players"), 20.0, t.text));
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if w::button(ui, t, Some(icons::REFRESH), t!("Refresh"), w::Kind::Secondary, w::Size::Sm).clicked() && ctx.state.online() {
                    ctx.send(Command::LoadRecentPlayers);
                }
            });
        });
        ui.label(w::text(t!("People you've recently played multiplayer games with."), 13.0, t.text_dim));
        ui.add_space(10.0);

        let mut rows: Vec<model::RecentPlayer> = Vec::new();
        let mut seen = HashSet::new();
        for (steam_id, app_id, ts) in &ctx.state.session_coplay {
            if !seen.insert(*steam_id) {
                continue;
            }
            let p = ctx.state.persona(*steam_id);
            let game_name = ctx.state.app_name(*app_id).map(String::from).unwrap_or_else(|| format!("App {app_id}"));
            rows.push(model::RecentPlayer {
                steam_id: *steam_id,
                name: if p.name.is_empty() { steam_id.to_string() } else { p.name },
                avatar: art::avatar(p.avatar_hash.as_deref()),
                app_id: Some(*app_id),
                game_name,
                played_at: if *ts > 0 { ui::date(*ts) } else { t!("Current session").to_string() },
            });
        }
        if let Some(Ok(list)) = &ctx.state.recent_players {
            for r in list {
                if seen.insert(r.steam_id) {
                    rows.push(r.clone());
                }
            }
        }

        if let Some(Err(e)) = &ctx.state.recent_players
            && rows.is_empty()
        {
            ui.label(w::text(i18n::tr_dyn(e), 13.5, t.danger));
            return;
        }
        if rows.is_empty() {
            let msg = if ctx.state.recent_players.is_none() && ctx.state.online() {
                t!("Loading recent players…")
            } else {
                t!("No recent co-op or multiplayer players recorded yet.")
            };
            ui.label(w::text(msg, 13.5, t.text_faint));
            return;
        }

        for r in &rows {
            let is_friend = ctx.state.friends.get(&r.steam_id).is_some_and(|rel| *rel == model::Relationship::Friend);
            let p = ctx.state.persona(r.steam_id);
            let avatar = p.avatar_hash.as_deref().map(|h| art::avatar(Some(h))).unwrap_or_else(|| r.avatar.clone());
            let display = if !p.name.is_empty() { &p.name } else if !r.name.is_empty() { &r.name } else { &r.steam_id.to_string() };
            egui::Frame::new()
                .fill(t.raised)
                .corner_radius(t.corner_small())
                .inner_margin(Margin::symmetric(12, 8))
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.horizontal(|ui| {
                        w::avatar(ui, t, &avatar, 36.0, None);
                        ui.add_space(6.0);
                        ui.vertical(|ui| {
                            ui.label(w::text_semibold(display, 13.5, t.text));
                            let mut sub = Vec::new();
                            if !r.game_name.is_empty() {
                                sub.push(r.game_name.clone());
                            }
                            if !r.played_at.is_empty() {
                                sub.push(r.played_at.clone());
                            }
                            if !sub.is_empty() {
                                ui.label(w::text(sub.join(" · "), 12.0, t.text_dim));
                            }
                        });
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            if w::button(ui, t, Some(icons::USER_CIRCLE), t!("Profile"), w::Kind::Ghost, w::Size::Sm).clicked() {
                                ctx.navigate("profile", Some(r.steam_id.to_string()));
                            }
                            if is_friend {
                                if w::button(ui, t, Some(icons::CHAT), t!("Message"), w::Kind::Secondary, w::Size::Sm).clicked() {
                                    ctx.act(Action::OpenChat(r.steam_id));
                                }
                            } else if w::button(ui, t, Some(icons::USER_PLUS), t!("Add friend"), w::Kind::Secondary, w::Size::Sm).clicked() {
                                ctx.send(Command::AddFriend { steam_id: r.steam_id });
                            }
                        });
                    });
                });
            ui.add_space(6.0);
        }
    }
}

/// A friend code (account id), SteamID64, or profile link -> SteamID64.
fn parse_friend(input: &str) -> Option<SteamId> {
    let s = input.trim().trim_end_matches('/');
    let s = s.rsplit_once("/profiles/").map(|x| x.1).unwrap_or(s);
    let n: u64 = s.trim_end_matches('/').parse().ok()?;
    match n {
        1..=0xFFFF_FFFF => Some(n + 76561197960265728),
        76561197960265729..=76561202255233023 => Some(n),
        _ => None,
    }
}

fn community_friend_matches(p: &model::Persona, lowercase_query: &str) -> bool {
    lowercase_query.is_empty()
        || model::contains_ignore_case(&p.name, lowercase_query)
        || p.nickname
            .as_deref()
            .map(str::trim)
            .filter(|n| !n.is_empty())
            .is_some_and(|n| model::contains_ignore_case(n, lowercase_query))
        || p.game_name
            .as_deref()
            .is_some_and(|g| model::contains_ignore_case(g, lowercase_query))
}

fn community_friends_filtered(state: &State, query: &str) -> Vec<model::Persona> {
    let q = query.trim().to_lowercase();
    state
        .friend_list()
        .into_iter()
        .filter(|p| community_friend_matches(p, &q))
        .collect()
}

fn community_friend_display_name(persona: &model::Persona, show_nickname_parens: bool) -> String {
    let profile = Some(persona.name.as_str()).filter(|name| !name.trim().is_empty());
    let nickname = persona
        .nickname
        .as_deref()
        .filter(|name| !name.trim().is_empty());
    match (profile, nickname) {
        (Some(name), Some(alias)) if show_nickname_parens && name.trim() != alias.trim() => {
            format!("{name} ({alias})")
        }
        (_, Some(alias)) => alias.to_owned(),
        (Some(name), None) => name.to_owned(),
        (None, None) => persona.steam_id.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn w53_invite_cancel_terminal_receipt_survives_tab_exit() {
        use client::FriendRequestStatus::{Confirmed, TransportFailed, Unconfirmed};

        let local = local::LocalState::default();
        let theme = Theme::default();
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let client = Client::from_sender(tx);
        let mut registry = extensions::Registry::default();
        let mut community = Community::default();
        let mut toasts = Vec::new();

        client::session::replay_invite_cancel(|stage, state, receipts, event| {
            let mut actions = Vec::new();
            {
                let mut ctx = Ctx::new(state, &local, &theme, 1.0, &client, &mut registry, &mut actions);
                if let Some(event) = event {
                    community.on_event(event, &mut ctx);
                }
                match stage {
                    "pending" => {
                        community.on_navigate("community", Some("invites"));
                        for receipt in receipts {
                            let target = receipt.witness().target();
                            assert!(receipt.status().pending());
                            community.friend_request_receipts.insert(target,
                                FriendRequestUiReceipt { receipt: receipt.clone(), reported: None });
                        }
                        community.tab = FriendsTab::Friends;
                        community.friend_request_repaint = Some(egui::Context::default());
                    }
                    "terminal-away" => {
                        assert!(community.tab == FriendsTab::Friends);
                        assert!(state.friend_request_witness(receipts[0].witness().target()).is_none());
                        community.tab = FriendsTab::Blocked;
                    }
                    "reopen" => community.on_navigate("community", Some("invites")),
                    "relogin" if matches!(event, Some(Event::Link(client::Link::Online))) => {
                        // Simulate a stale shared ticket arriving after the same account reauthenticates.
                        let old = &receipts[3];
                        assert!(!state.friend_request_login_current(old.witness()));
                        community.friend_request_receipts.insert(old.witness().target(),
                            FriendRequestUiReceipt { receipt: old.clone(), reported: None });
                    }
                    "other-account" => {
                        let old = &receipts[0];
                        assert!(!state.friend_request_login_current(old.witness()));
                        community.friend_request_receipts.insert(old.witness().target(),
                            FriendRequestUiReceipt { receipt: old.clone(), reported: None });
                    }
                    _ => {}
                }
                // The same hook the app calls, with no Community UI frame.
                community.tick(&mut ctx);
            }
            if stage == "terminal-away" {
                let expected = [Confirmed, TransportFailed, Unconfirmed];
                assert_eq!(actions.len(), expected.len());
                for ((action, receipt), status) in actions.into_iter().zip(receipts).zip(expected) {
                    assert_eq!(receipt.status(), status);
                    let Action::Toast(text) = action else { panic!("unexpected non-toast action") };
                    assert!(text.contains(&receipt.witness().target().to_string()));
                    assert!(text.contains(&format!(": {} · ", friend_request_status_text(status))));
                    toasts.push(text);
                }
            } else {
                assert!(actions.is_empty(), "a pending, replayed or foreign ticket reported at {stage}");
            }
            match stage {
                "pending" | "terminal-away" | "reopen" => {
                    assert!(community.friend_request_repaint.is_some());
                }
                _ => {
                    assert!(community.friend_request_receipts.is_empty());
                    assert!(community.friend_request_repaint.is_none());
                }
            }
        });
        assert_eq!(toasts.len(), 3);
        assert!(matches!(rx.try_recv(), Err(tokio::sync::mpsc::error::TryRecvError::Empty)));
    }

    struct NoSend;
    impl Sender for NoSend {
        fn send(&self, _: Command) {}
    }

    #[test]
    fn chat_follow_up_messages_share_the_first_messages_left_edge() {
        let ctx = egui::Context::default();
        let t = Theme::default();
        for spacing in [0.0, 8.0] {
            let mut output = ctx.run_ui(egui::RawInput::default(), |ui| {
                egui::CentralPanel::default().show(ui, |ui| {
                    ui.spacing_mut().item_spacing.x = spacing;
                    let mut first = 0.0;
                    chat_message_group(ui, &t, None, ("sender".into(), t.text, 1_700_000_000), |ui| {
                        first = ui.label("first").rect.left();
                    });
                    for line in ["second", "third"] {
                        chat_message_continuation(ui, |ui| {
                            assert_eq!(first, ui.label(line).rect.left());
                        });
                    }
                });
            });
            crate::test_textures::finish_frame(&ctx, &mut output);
        }
    }

    #[test]
    fn w53_m28v_direct_composer_cancels_and_retires_its_own_attachment_keys() {
        let ctx = egui::Context::default();
        let t = Theme::default();
        let mut state = State::default();
        state.steam_id = 1;
        state.launch_epoch = 4;
        let peer = ChatRecipient::Friend(2);
        let mut input = String::new();

        let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
            let id = direct_attachment_id(ui, &state, peer);
            ui.data_mut(|data| data.insert_temp(id.with("image-picker"), ImagePicker::default()));
            // No picker initialization, file access, or network: paint an empty fixture.
            let _ = chat_body_visible(ui, &t, &state, &NoSend, 2, &mut input, 300.0, false);
            assert!(ui.data(|data| data.get_temp::<ImagePicker>(id.with("image-picker")).is_some()));
        });
        crate::test_textures::finish_frame(&ctx, &mut out);

        let escape = egui::RawInput {
            events: vec![egui::Event::Key {
                key: Key::Escape,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: egui::Modifiers::NONE,
            }],
            ..Default::default()
        };
        let mut out = ctx.run_ui(escape, |ui| {
            let id = direct_attachment_id(ui, &state, peer);
            let _ = chat_body_visible(ui, &t, &state, &NoSend, 2, &mut input, 300.0, false);
            assert!(!ui.input(|i| i.key_pressed(Key::Escape)));
            assert!(!direct_attachment_open(ui, id));
        });
        crate::test_textures::finish_frame(&ctx, &mut out);

        let fixture = tempfile::tempdir().unwrap();
        let path = fixture.path().join("synthetic.png");
        image::RgbaImage::from_pixel(4, 4, image::Rgba([20, 50, 90, 255])).save(&path).unwrap();
        let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
            let id = direct_attachment_id(ui, &state, peer);
            let frame = ui.ctx().cumulative_frame_nr();
            replace_image_draft(ui.ctx(), 1, 4, peer, Some(path.clone()));
            ui.data_mut(|data| {
                data.insert_temp(id, ChatAttachment::Image(path.clone()));
                data.insert_temp(id.with("selected-frame"), frame);
            });
            let _ = chat_body_visible(ui, &t, &state, &NoSend, 2, &mut input, 300.0, false);
            assert!(direct_attachment_open(ui, id));
        });
        crate::test_textures::finish_frame(&ctx, &mut out);

        for friend in [3, 2] {
            let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
                let id = direct_attachment_id(ui, &state, peer);
                let _ = chat_body_visible(ui, &t, &state, &NoSend, friend, &mut input, 300.0, false);
                assert!(!direct_attachment_open(ui, id));
                assert!(ui.data(|data| data.get_temp::<u64>(id.with("selected-frame")).is_none()));
                assert_eq!(image_draft(ui.ctx(), 1, 4, peer), Some(path.clone()));
                assert!(image_draft(ui.ctx(), 1, 4, ChatRecipient::Friend(3)).is_none());
            });
            crate::test_textures::finish_frame(&ctx, &mut out);
        }
    }

    #[test]
    fn w53_chat_overlay_image_replace_cancel_preserves_prior_draft_and_preview_state() {
        use super::super::chat_image_picker::{
            assert_local_texture, local_texture_painted, review_send_center, test_click, test_key,
        };
        struct LocalCommands(std::cell::RefCell<Vec<ChatRecipient>>);
        impl Sender for LocalCommands {
            fn send(&self, cmd: Command) {
                if let Command::SendChatAttachment { recipient, .. } = cmd {
                    self.0.borrow_mut().push(recipient);
                }
            }
        }
        let fixtures = tempfile::tempdir().unwrap();
        let a = fixtures.path().join("A.png");
        let b = fixtures.path().join("B.png");
        let broken = fixtures.path().join("broken.png");
        image::RgbaImage::from_pixel(16, 12, image::Rgba([70, 40, 20, 255])).save(&a).unwrap();
        image::RgbaImage::from_pixel(20, 16, image::Rgba([10, 80, 170, 255])).save(&b).unwrap();
        std::fs::write(&broken, b"not a decoded image").unwrap();
        for (lang, zoom, width) in [(i18n::Lang::English, 1.0, 640.0),
            (i18n::Lang::SimplifiedChinese, 1.5, 400.0)] {
            crate::builtin::with_language(lang, || {
                let ctx = egui::Context::default();
                ctx.set_zoom_factor(zoom);
                let mut textures = crate::test_textures::FrameTextures::default();
                let t = Theme::default();
                let mut state = State::default();
                state.steam_id = 1;
                state.launch_epoch = 4;
                state.phase = client::state::Phase::LoggedIn;
                state.link = client::Link::Online;
                let peer = ChatRecipient::Friend(2);
                let commands = LocalCommands(std::cell::RefCell::new(Vec::new()));
                let mut input = "draft".to_owned();
                let mut frame_no = 0_u64;
                let mut render = |state: &State, friend: SteamId, selected: Option<&std::path::Path>,
                    events: Vec<egui::Event>, color: Option<egui::Color32>, input: &mut String| {
                    frame_no += 1;
                    let raw = egui::RawInput {
                        screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, vec2(width, 620.0))),
                        time: Some(frame_no as f64 * 0.05), focused: true, events, ..Default::default()
                    };
                    let mut texture = None;
                    let mut unavailable = false;
                    let mut open = false;
                    let mut has_review = false;
                    let mut out = ctx.run_ui(raw, |ui| {
                        let id = direct_attachment_id(ui, state, ChatRecipient::Friend(friend));
                        if let Some(path) = selected {
                            stage_direct_attachment(&ctx, id, state, ChatRecipient::Friend(friend),
                                ChatAttachment::Image(path.to_path_buf()), ctx.cumulative_frame_nr());
                        }
                        let _ = chat_body_visible(ui, &t, state, &commands, friend, input, 300.0, true);
                        open = direct_attachment_open(ui, id);
                        if let Some(review) = ui.data(|d| d.get_temp::<LocalImageReview>(id.with("local-image-review"))) {
                            has_review = true;
                            texture = review.texture().map(egui::TextureHandle::id);
                            unavailable = review.unavailable();
                        }
                    });
                    let rendered = textures.with_frame(&mut out, |frame, output| {
                        if let Some(id) = texture.filter(|id| local_texture_painted(output, *id)) {
                            if let Some(color) = color { assert_local_texture(&ctx, frame, output, id, color); }
                            Some(id)
                        } else { None }
                    });
                    assert!(open || !has_review, "a closed attachment must retire its local review");
                    (rendered, unavailable, open, review_send_center(&out))
                };
                let color_a = egui::Color32::from_rgb(70, 40, 20);
                let color_b = egui::Color32::from_rgb(10, 80, 170);
                let _ = render(&state, 2, Some(&a), vec![], Some(color_a), &mut input);
                // Leave the visit; only the local draft survives, not the decode or send state.
                let _ = render(&state, 3, None, vec![], None, &mut input);
                assert!(!render(&state, 2, None, vec![], None, &mut input).2);
                assert_eq!(image_draft(&ctx, 1, 4, peer), Some(a.clone()));
                let _ = render(&state, 2, Some(&b), vec![], Some(color_b), &mut input);
                let mut ready_b = None;
                for _ in 0..150 {
                    let painted = render(&state, 2, None, vec![], Some(color_b), &mut input).0;
                    if painted.is_some() { ready_b = painted; break; }
                    std::thread::sleep(std::time::Duration::from_millis(10));
                }
                assert!(ready_b.is_some(), "replacement B never painted its decoded pixels");
                assert_eq!(image_draft(&ctx, 1, 4, peer), Some(a.clone()));
                let cancel = vec![test_key(Key::Enter, true), test_key(Key::Escape, true)];
                assert!(!render(&state, 2, None, cancel, None, &mut input).2);
                assert_eq!(image_draft(&ctx, 1, 4, peer), Some(a.clone()));
                let _ = render(&state, 2, None, vec![test_key(Key::Enter, false),
                    test_key(Key::Escape, false)], None, &mut input);
                assert_eq!(input, "draft");
                // Recovered focus must preserve a nonterminal cursor through
                // a second modal, not merely keep the string contents.
                let _ = render(&state, 2, None, vec![test_key(Key::Home, true)], None, &mut input);
                let _ = render(&state, 2, None, vec![test_key(Key::Home, false)], None, &mut input);

                let _ = render(&state, 2, Some(&broken), vec![], None, &mut input);
                let mut failed = false;
                for _ in 0..150 {
                    if render(&state, 2, None, vec![], None, &mut input).1 { failed = true; break; }
                    std::thread::sleep(std::time::Duration::from_millis(10));
                }
                assert!(failed, "corrupt replacement must become unavailable, not Ready");
                assert_eq!(image_draft(&ctx, 1, 4, peer), Some(a.clone()));
                assert!(!render(&state, 2, None, vec![test_key(Key::Escape, true)], None, &mut input).2);
                let _ = render(&state, 2, None, vec![test_key(Key::Escape, false),
                    egui::Event::Text("!".into())], None, &mut input);
                assert_eq!(input, "!draft");

                // Rapid B -> A -> A (same path) cannot inherit an old decoded
                // texture nor an old confirm input, even if the B worker is late.
                let _ = render(&state, 2, Some(&b), vec![], None, &mut input);
                let _ = render(&state, 2, Some(&a), vec![], Some(color_a), &mut input);
                state.link = client::Link::Offline;
                let _ = render(&state, 2, Some(&a), vec![], Some(color_a), &mut input);
                let mut send = None;
                for _ in 0..150 {
                    let (paint, _, _, pos) = render(&state, 2, None, vec![], Some(color_a), &mut input);
                    if let (Some(id), Some(pos)) = (paint, pos) {
                        assert_ne!(Some(id), ready_b);
                        send = Some(pos); break;
                    }
                    std::thread::sleep(std::time::Duration::from_millis(10));
                }
                let pos = send.expect("offline preview should show local decoded pixels");
                let _ = render(&state, 2, None, test_click(pos, true), Some(color_a), &mut input);
                let _ = render(&state, 2, None, test_click(pos, false), Some(color_a), &mut input);
                assert!(commands.0.borrow().is_empty());
                assert_eq!(image_draft(&ctx, 1, 4, peer), Some(a.clone()));
                state.link = client::Link::Online;
                let (_, _, _, send) = render(&state, 2, None, vec![], Some(color_a), &mut input);
                let pos = send.expect("online review Send");
                let _ = render(&state, 2, None, test_click(pos, true), Some(color_a), &mut input);
                let _ = render(&state, 2, None, test_click(pos, false), None, &mut input);
                let _ = render(&state, 2, None, vec![], None, &mut input);
                assert_eq!(&*commands.0.borrow(), &[peer]);
                assert!(image_draft(&ctx, 1, 4, peer).is_none());
                assert_eq!(input, "!draft");
                // Login changes retire drafts and the current review, never dispatch.
                let _ = render(&state, 2, Some(&a), vec![], None, &mut input);
                state.launch_epoch += 1;
                assert!(!render(&state, 2, None, vec![], None, &mut input).2);
                assert!(image_draft(&ctx, 1, 5, peer).is_none());
                assert_eq!(&*commands.0.borrow(), &[peer]);
            });
        }
    }

    #[test]
    fn w53_m29yg_direct_picker_and_review_cancel_repaint_focus_and_clear_stale_draft() {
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
        state.steam_id = 1;
        state.launch_epoch = 4;
        state.phase = client::state::Phase::LoggedIn;
        state.link = client::Link::Online;
        let peer = ChatRecipient::Friend(2);
        let mut input = String::new();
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

        // 1. Open ImagePicker and cancel via Escape: must repaint immediately and refocus composer.
        let mut out = ctx.run_ui(raw(Vec::new()), |ui| {
            let id = direct_attachment_id(ui, &state, peer);
            ui.data_mut(|data| data.insert_temp(id.with("image-picker"), ImagePicker::default()));
            let _ = chat_body_visible(ui, &t, &state, &NoSend, 2, &mut input, 300.0, false);
            assert!(direct_attachment_open(ui, id));
        });
        crate::test_textures::finish_frame(&ctx, &mut out);

        let esc = egui::Event::Key {
            key: Key::Escape,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: egui::Modifiers::NONE,
        };
        let mut out = ctx.run_ui(raw(vec![esc.clone()]), |ui| {
            let id = direct_attachment_id(ui, &state, peer);
            let _ = chat_body_visible(ui, &t, &state, &NoSend, 2, &mut input, 300.0, false);
            assert!(!direct_attachment_open(ui, id));
        });
        crate::test_textures::finish_frame(&ctx, &mut out);
        assert!(out.viewport_output[&egui::ViewportId::ROOT].repaint_delay.is_zero());

        // Next frame: composer input must be editable and focused without clicking it.
        let mut out = ctx.run_ui(raw(vec![egui::Event::Text("hi".into())]), |ui| {
            let _ = chat_body_visible(ui, &t, &state, &NoSend, 2, &mut input, 300.0, false);
        });
        crate::test_textures::finish_frame(&ctx, &mut out);
        assert_eq!(input, "hi");

        // 2. Stage attachment_review and cancel via Escape: must repaint immediately and refocus composer.
        let stale_path = std::path::PathBuf::from("nonexistent-m29yg-direct.png");
        let mut out = ctx.run_ui(raw(Vec::new()), |ui| {
            let id = direct_attachment_id(ui, &state, peer);
            let frame = ui.ctx().cumulative_frame_nr();
            replace_image_draft(ui.ctx(), 1, 4, peer, Some(stale_path.clone()));
            ui.data_mut(|data| {
                data.insert_temp(id, ChatAttachment::Image(stale_path.clone()));
                data.insert_temp(id.with("selected-frame"), frame);
            });
            let _ = chat_body_visible(ui, &t, &state, &NoSend, 2, &mut input, 300.0, false);
            assert!(direct_attachment_open(ui, id));
        });
        crate::test_textures::finish_frame(&ctx, &mut out);

        let mut out = ctx.run_ui(raw(vec![esc]), |ui| {
            let id = direct_attachment_id(ui, &state, peer);
            let _ = chat_body_visible(ui, &t, &state, &NoSend, 2, &mut input, 300.0, false);
            assert!(!direct_attachment_open(ui, id));
        });
        crate::test_textures::finish_frame(&ctx, &mut out);
        assert!(image_draft(&ctx, 1, 4, peer).is_none());
        assert!(out.viewport_output[&egui::ViewportId::ROOT].repaint_delay.is_zero());

        let mut out = ctx.run_ui(raw(vec![egui::Event::Text("!".into())]), |ui| {
            let _ = chat_body_visible(ui, &t, &state, &NoSend, 2, &mut input, 300.0, false);
        });
        crate::test_textures::finish_frame(&ctx, &mut out);
        assert_eq!(input, "hi!");

        // 3. Stale image Send fails validation: clears ImageDrafts immediately, never sends an
        //    attachment command, and switching chats clears chat-image-review-error so returning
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
        let mut out = ctx.run_ui(raw(Vec::new()), |ui| {
            let id = direct_attachment_id(ui, &state, peer);
            let frame = ui.ctx().cumulative_frame_nr();
            replace_image_draft(ui.ctx(), 1, 4, peer, Some(stale_path.clone()));
            ui.data_mut(|data| {
                data.insert_temp(id, ChatAttachment::Image(stale_path.clone()));
                data.insert_temp(id.with("selected-frame"), frame.saturating_sub(1));
            });
            let _ = chat_body_visible(ui, &t, &state, &sender, 2, &mut input, 300.0, false);
            assert!(direct_attachment_open(ui, id));
        });
        crate::test_textures::finish_frame(&ctx, &mut out);
        assert!(out.viewport_output[&egui::ViewportId::ROOT].repaint_delay.is_zero());

        // egui::Modal uses an anchored Area whose first pass is an invisible sizing pass;
        // paint the scheduled next frame so the modal and its Send button are visible and hit-testable.
        let mut out = ctx.run_ui(raw(Vec::new()), |ui| {
            let id = direct_attachment_id(ui, &state, peer);
            let _ = chat_body_visible(ui, &t, &state, &sender, 2, &mut input, 300.0, false);
            assert!(direct_attachment_open(ui, id));
        });
        crate::test_textures::finish_frame(&ctx, &mut out);
        let send_label = format!("{}  {}", icons::SEND, t!("Send"));
        let send_pos = find_text_center(&out.shapes, &send_label).expect("Send button in direct review modal");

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
            let _ = chat_body_visible(ui, &t, &state, &sender, 2, &mut input, 300.0, false);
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
            let id = direct_attachment_id(ui, &state, peer);
            let _ = chat_body_visible(ui, &t, &state, &sender, 2, &mut input, 300.0, false);
            assert!(direct_attachment_open(ui, id));
        });
        crate::test_textures::finish_frame(&ctx, &mut out);
        assert_eq!(sender.0.get(), 0);
        assert!(image_draft(&ctx, 1, 4, peer).is_none());
        let error_id = review_error_id(&ctx);
        assert!(ctx.data(|d| d.get_temp::<egui::Id>(error_id).is_some()));

        for friend in [3, 2] {
            let mut out = ctx.run_ui(raw(Vec::new()), |ui| {
                let id = direct_attachment_id(ui, &state, peer);
                let _ = chat_body_visible(ui, &t, &state, &sender, friend, &mut input, 300.0, false);
                assert!(!direct_attachment_open(ui, id));
            });
            crate::test_textures::finish_frame(&ctx, &mut out);
        }
        assert_eq!(sender.0.get(), 0);
        assert_eq!(input, "hi!");
        assert!(image_draft(&ctx, 1, 4, peer).is_none());
        assert!(ctx.data(|d| d.get_temp::<egui::Id>(error_id).is_none()));
    }

    #[test]
    fn w53_community_friend_filter_matches_current_local_nickname_and_not_removed_relationship() {
        let mut state = State::default();
        state.steam_id = 7;
        state.account = "synthetic".into();
        state.phase = client::state::Phase::LoggedIn;
        state.link = client::Link::Online;
        state.launch_epoch = 9;

        let persona = |steam_id, name: &str, nickname: Option<&str>, game: Option<&str>, online| model::Persona {
            steam_id,
            name: name.into(),
            nickname: nickname.map(str::to_owned),
            game_name: game.map(str::to_owned),
            state: if online { PersonaState::Online } else { PersonaState::Offline },
            ..Default::default()
        };

        // Two friends with the exact same public name "X" but distinct SteamIds; only 101 has nickname "松果".
        state.personas.insert(101, persona(101, "X", Some("松果"), Some("Dota 2"), true));
        state.friends.insert(101, model::Relationship::Friend);
        state.personas.insert(102, persona(102, "X", None, Some("Counter-Strike 2"), true));
        state.friends.insert(102, model::Relationship::Friend);
        state.personas.insert(103, persona(103, "Alpha", Some("PineCone"), None, false));
        state.friends.insert(103, model::Relationship::Friend);
        // Non-friend and blocked personas retain stale local nicknames in personas map but must never match.
        state.personas.insert(104, persona(104, "Removed", Some("松果"), None, true));
        state.personas.insert(105, persona(105, "Blocked", Some("松果"), None, true));
        state.friends.insert(105, model::Relationship::Blocked);

        let ids = |state: &State, query: &str| -> Vec<SteamId> {
            community_friends_filtered(state, query).into_iter().map(|p| p.steam_id).collect()
        };

        // Chinese nickname matches only the current friend with that nickname.
        assert_eq!(ids(&state, "松果"), vec![101]);
        // Case-insensitive ASCII nickname matches offline friend.
        assert_eq!(ids(&state, "pinecone"), vec![103]);
        // Public name matches both same-name friends, never removed/blocked entries.
        let mut x_matches = ids(&state, "x");
        x_matches.sort_unstable();
        assert_eq!(x_matches, vec![101, 102]);
        // Existing game name matching still works.
        assert_eq!(ids(&state, "dota"), vec![101]);
        assert_eq!(ids(&state, "counter-strike"), vec![102]);

        // Display label follows nickname policy without mutating real external profile name.
        let friend_101 = state.persona(101);
        assert_eq!(friend_101.name, "X");
        assert_eq!(community_friend_display_name(&friend_101, false), "松果");
        assert_eq!(community_friend_display_name(&friend_101, true), "X (松果)");

        // Category hide/restore prefs on desktop friends list never hide current friends from Community search.
        let mut prefs = crate::app::Prefs::default();
        for hide_categorized in [true, false] {
            let old = prefs.friend_category_prefs(Some(7));
            let _ = prefs.set_friend_category_pref(7, false, old.hide_categorized_in_main, hide_categorized);
            assert_eq!(ids(&state, "松果"), vec![101]);
        }

        // Removing the nickname stops nickname hits and restores public name display.
        state.personas.get_mut(&101).unwrap().nickname = None;
        assert!(ids(&state, "松果").is_empty());
        let mut x_after_clear = ids(&state, "X");
        x_after_clear.sort_unstable();
        assert_eq!(x_after_clear, vec![101, 102]);
        assert_eq!(community_friend_display_name(&state.persona(101), false), "X");

        // Re-adding nickname then removing relationship excludes the ex-friend immediately.
        state.personas.get_mut(&101).unwrap().nickname = Some("松果".into());
        assert_eq!(ids(&state, "松果"), vec![101]);
        state.friends.remove(&101);
        assert!(ids(&state, "松果").is_empty());
        assert_eq!(ids(&state, "X"), vec![102]);
    }

    /// The chat inside a resizable window (like the overlay's) must keep the
    /// window's size; it used to grow a little every frame.
    #[test]
    fn chat_keeps_window_size() {
        let ctx = egui::Context::default();
        let t = Theme::default();
        let mut state = State::default();
        let friend: SteamId = 76561197960287930;
        state.chats.insert(friend, (0..30).map(|i| model::ChatMessage { friend, from: friend, text: format!("message {i}"), time: 1_700_000_000 + i * 600, invite: (i % 7 == 0).then(|| model::GameInvite { app_id: 477160, connect: "+connect_lobby 1".into() }), group_invite: None, media: Vec::new() }).collect());
        let mut input = String::new();
        let mut heights = Vec::new();
        for frame in 0..40 {
            let raw = egui::RawInput { screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, vec2(1920.0, 1080.0))), time: Some(frame as f64 / 60.0), ..Default::default() };
            let mut out = ctx.run_ui(raw, |ui| {
                let r = egui::Window::new("chat")
                    .title_bar(false)
                    .frame(egui::Frame::new().inner_margin(Margin::same(14)))
                    .default_pos(pos2(100.0, 100.0))
                    .default_size(vec2(440.0, 520.0))
                    .min_size(vec2(260.0, 160.0))
                    .resizable(true)
                    .show(ui.ctx(), |ui| {
                        ui.horizontal(|ui| ui.label("title"));
                        ui.separator();
                        ui.horizontal(|ui| ui.label("status"));
                        ui.add_space(6.0);
                        let h = ui.available_height();
                        let _ = chat_body(ui, &t, &state, &NoSend, friend, &mut input, h, false);
                    });
                heights.push(r.map(|r| r.response.rect.height()).unwrap_or(0.0));
            });
            crate::test_textures::finish_frame(&ctx, &mut out);
        }
        let last = heights[heights.len() - 1];
        assert!((last - heights[5]).abs() < 0.5, "window grew: {:?}", &heights[..]);
    }

    #[test]
    fn invite_session_guard_retires_stale_invites_on_reconnect_and_resets_on_account_switch() {
        let mut guard = InviteSessionGuard::default();
        let inv_old = model::GameInvite { app_id: 440, connect: "+connect_lobby 55".into() };
        let inv_new = model::GameInvite { app_id: 440, connect: "+connect_lobby 56".into() };
        let fp_old = InviteSessionGuard::fingerprint(100, 200, 10, &inv_old);
        let fp_new = InviteSessionGuard::fingerprint(100, 200, 11, &inv_new);

        guard.sync_session(100, true);
        assert!(guard.allow(fp_old, true));

        // Going offline retires all invites seen in the prior connection epoch.
        guard.sync_session(100, false);
        assert!(!guard.allow(fp_old, false));

        // Same-account reconnect must keep the pre-disconnect invite retired,
        // while allowing a fresh invite received after reconnect.
        guard.sync_session(100, true);
        assert!(!guard.allow(fp_old, true));
        assert!(guard.allow(fp_new, true));

        // Account switch resets scope cleanly and binds fingerprints to the new account.
        let fp_other_acct = InviteSessionGuard::fingerprint(999, 200, 10, &inv_old);
        guard.sync_session(999, true);
        assert!(guard.allow(fp_other_acct, true));
    }

    #[test]
    fn invite_joinable_validates_online_presence_safe_tokens_and_lobby_match() {
        let mut state = State::default();
        state.phase = client::state::Phase::LoggedIn;
        state.steam_id = 100;
        state.link = client::Link::Online;
        state.friends.insert(200, model::Relationship::Friend);
        state.personas.insert(
            200,
            model::Persona {
                steam_id: 200,
                game_app_id: Some(440),
                lobby: Some(55),
                state: PersonaState::Online,
                ..Default::default()
            },
        );

        let valid = model::GameInvite { app_id: 440, connect: "+connect_lobby 55".into() };
        assert!(invite_joinable(&state, 200, &valid));

        // Wrong lobby or offline friend is rejected.
        let wrong_lobby = model::GameInvite { app_id: 440, connect: "+connect_lobby 99".into() };
        assert!(!invite_joinable(&state, 200, &wrong_lobby));
        let zero_lobby = model::GameInvite { app_id: 440, connect: "+connect_lobby 0".into() };
        assert!(!invite_joinable(&state, 200, &zero_lobby));
        let unsafe_tok = model::GameInvite { app_id: 440, connect: "+connect 1.2.3.4;evil".into() };
        assert!(!invite_joinable(&state, 200, &unsafe_tok));

        // Offline local session rejects all invites.
        state.link = client::Link::Offline;
        assert!(!invite_joinable(&state, 200, &valid));

        // Self-invite or blocked sender is rejected even when online.
        state.link = client::Link::Online;
        assert!(!invite_joinable(&state, 100, &valid));
        state.friends.insert(200, model::Relationship::Blocked);
        assert!(!invite_joinable(&state, 200, &valid));
    }

    #[test]
    fn w53_community_dm_mark_read_requires_online_focused_visible_transcript() {
        let owner = 76561197960265729;
        let peer = owner + 1;
        let mut state = State::default();
        state.apply(&Event::LoggedIn { steam_id: owner, account: "synthetic".into() });
        state.launch_epoch = 2;
        state.connection_attempt_floor = 3;
        state.friends.insert(peer, model::Relationship::Friend);
        state.unread.insert(peer, 2);

        let local = local::LocalState::default();
        let theme = Theme::default();
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let client = Client::from_sender(tx);
        let mut registry = extensions::Registry::default();
        let mut community = Community::default();
        community.selected = Some(ChatTarget::Friend(peer));

        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let viewport = egui::ViewportId::ROOT;
        let mut raw = egui::RawInput {
            viewport_id: viewport,
            focused: true,
            screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, vec2(900.0, 640.0))),
            ..Default::default()
        };
        raw.viewports.insert(
            viewport,
            egui::ViewportInfo { focused: Some(true), minimized: Some(false), ..Default::default() },
        );

        let has_mark_read = |actions: &[Action]| {
            actions.iter().filter(|a| matches!(a, Action::MarkRead(id) if *id == peer)).count()
        };

        // 1. Offline and reconnecting: clears history timer and never emits MarkRead.
        for link in [client::Link::Offline, client::Link::Reconnecting { attempt: 1, retry_in: 5 }] {
            state.link = link;
            let mut actions = Vec::new();
            let mut out = ctx.run_ui(raw.clone(), |ui| {
                let mut c = Ctx::new(&state, &local, &theme, 1.0, &client, &mut registry, &mut actions);
                community.conversation(ui, &theme, &mut c, peer);
            });
            textures.finish(&mut out);
            assert_eq!(has_mark_read(&actions), 0);
            assert!(community.history.is_none());
            assert!(rx.try_recv().is_err());
        }

        // 2. Online & focused before history is loaded: requests LoadHistory once, no MarkRead.
        state.link = client::Link::Online;
        let mut actions = Vec::new();
        let mut out = ctx.run_ui(raw.clone(), |ui| {
            let mut c = Ctx::new(&state, &local, &theme, 1.0, &client, &mut registry, &mut actions);
            community.conversation(ui, &theme, &mut c, peer);
        });
        textures.finish(&mut out);
        assert_eq!(has_mark_read(&actions), 0);
        assert!(community.history.is_some());
        assert!(matches!(rx.try_recv(), Ok(Command::LoadHistory { friend }) if friend == peer));
        assert!(rx.try_recv().is_err());

        // Populate synthetic loaded history.
        state.chats.insert(
            peer,
            vec![model::ChatMessage {
                friend: peer,
                from: peer,
                text: "synthetic ping".into(),
                time: 1_700_000_456,
                invite: None,
                group_invite: None,
                media: Vec::new(),
            }],
        );

        // 3. Unfocused or minimized window: must not emit MarkRead.
        raw.focused = false;
        raw.viewports.get_mut(&viewport).unwrap().focused = Some(false);
        actions.clear();
        let mut out = ctx.run_ui(raw.clone(), |ui| {
            let mut c = Ctx::new(&state, &local, &theme, 1.0, &client, &mut registry, &mut actions);
            community.conversation(ui, &theme, &mut c, peer);
        });
        textures.finish(&mut out);
        assert_eq!(has_mark_read(&actions), 0);

        raw.focused = true;
        raw.viewports.get_mut(&viewport).unwrap().focused = Some(true);
        raw.viewports.get_mut(&viewport).unwrap().minimized = Some(true);
        actions.clear();
        let mut out = ctx.run_ui(raw.clone(), |ui| {
            let mut c = Ctx::new(&state, &local, &theme, 1.0, &client, &mut registry, &mut actions);
            community.conversation(ui, &theme, &mut c, peer);
        });
        textures.finish(&mut out);
        assert_eq!(has_mark_read(&actions), 0);
        raw.viewports.get_mut(&viewport).unwrap().minimized = Some(false);

        // 4. Group modal open or direct attachment picker open: must not emit MarkRead.
        community.group_ui.modal = Some(group_chat::GroupModal::JoinByLink { input: String::new() });
        actions.clear();
        let mut out = ctx.run_ui(raw.clone(), |ui| {
            let mut c = Ctx::new(&state, &local, &theme, 1.0, &client, &mut registry, &mut actions);
            community.conversation(ui, &theme, &mut c, peer);
        });
        textures.finish(&mut out);
        assert_eq!(has_mark_read(&actions), 0);
        community.group_ui.modal = None;

        // Direct attachment picker suppresses visible proof so MarkRead cannot fire.
        let mut proof_while_picking = true;
        let mut out = ctx.run_ui(raw.clone(), |ui| {
            let attach_id = direct_attachment_id(ui, &state, ChatRecipient::Friend(peer));
            ui.data_mut(|d| d.insert_temp(attach_id.with("image-picker"), ImagePicker::default()));
            let mut draft = String::new();
            let (_, proof) = chat_body_visible(ui, &theme, &state, &NoSend, peer, &mut draft, 300.0, false);
            proof_while_picking = proof.is_some();
            ui.data_mut(|d| d.remove::<ImagePicker>(attach_id.with("image-picker")));
        });
        textures.finish(&mut out);
        assert!(!proof_while_picking);

        // Removing the picker payload does not retire its painted layer immediately.
        // egui still hit-tests the closing modal on the first conversation paint.
        actions.clear();
        let mut out = ctx.run_ui(raw.clone(), |ui| {
            let mut c = Ctx::new(&state, &local, &theme, 1.0, &client, &mut registry, &mut actions);
            community.conversation(ui, &theme, &mut c, peer);
            assert!(community.notice_direct.is_none_or(|proof| !proof.uncovered(ui.ctx())));
        });
        textures.finish(&mut out);
        assert_eq!(has_mark_read(&actions), 0, "the retiring picker must not acknowledge the DM");

        // 5. First uncovered paint with the same online, focused, loaded transcript.
        actions.clear();
        let mut out = ctx.run_ui(raw.clone(), |ui| {
            let mut c = Ctx::new(&state, &local, &theme, 1.0, &client, &mut registry, &mut actions);
            community.conversation(ui, &theme, &mut c, peer);
            assert!(community.notice_direct.is_some_and(|proof| proof.uncovered(ui.ctx())));
        });
        textures.finish(&mut out);
        assert_eq!(has_mark_read(&actions), 1);

        // The actor has applied that receipt; displaying the same transcript again
        // must not acknowledge an already-read DM a second time.
        state.unread.remove(&peer);
        actions.clear();
        let mut out = ctx.run_ui(raw, |ui| {
            let mut c = Ctx::new(&state, &local, &theme, 1.0, &client, &mut registry, &mut actions);
            community.conversation(ui, &theme, &mut c, peer);
        });
        textures.finish(&mut out);
        assert_eq!(has_mark_read(&actions), 0);
        assert!(rx.try_recv().is_err());
    }
}
