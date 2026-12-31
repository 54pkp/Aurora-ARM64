//! The undocked "Friends & Chat" window, like Steam's. It keeps working while
//! the main window is hidden in the tray.

use crate::app::{SteamApp, chat_tab_restore::{Session, Target, Witness}};
use crate::builtin::group_chat::{self, ChatTarget, GroupUiState};
use egui::{Align, Layout, Margin, Ui};
use extensions::Action;
use i18n::t;
use model::{ChatRoomId, GroupChatId, PersonaState, SteamId, art};
use ui::{icons, widgets as w};

#[derive(Default)]
pub struct FriendsWindow {
    pub open: bool,
    pub chat: Option<ChatTarget>,
    pub group_ui: GroupUiState,
    notice_direct: Option<crate::app::VisibleChatReceipt>,
    notice_viewport: Option<egui::ViewportId>,
    notice_visit: u64,
    input: crate::builtin::community::ChatInputs<model::SteamId>,
    room_returns: Vec<Witness>,
    pending: Vec<Action>,
}

impl FriendsWindow {
    fn room_for_group(&self, group: GroupChatId) -> Option<ChatRoomId> {
        self.room_returns.iter().find_map(|witness| match witness.target {
            Target::Group(id, room) if id == group => Some(room),
            _ => None,
        })
    }

    fn remember_room(&mut self, group: GroupChatId, witness: Witness) {
        self.room_returns.retain(|old| !matches!(old.target, Target::Group(id, _) if id == group));
        self.room_returns.push(witness);
        if self.room_returns.len() > 16 { self.room_returns.remove(0); }
    }

    fn prune_rooms(&mut self, state: &client::State, session: &Session) {
        self.room_returns.retain(|witness| match witness.target {
            Target::Group(group, room) => session.window_room_witness(state, group, room) == Some(*witness),
            Target::Friend(_) => false,
        });
    }

    pub(crate) fn retire_notice(&mut self) {
        self.notice_direct = None;
        self.notice_viewport = None;
        self.group_ui.retire_notice();
    }

    pub(crate) fn notice_visible(&mut self, state: &client::State, ctx: &egui::Context,
        requested: crate::app::VisibleChatTarget, clear: bool) -> bool {
        let Some(viewport) = self.notice_viewport else { return false; };
        // Embedded eframe fallback still needs its actual painted layer in
        // the root viewport; a standalone proof may not cross the mode switch.
        let expected = egui::ViewportId::from_hash_of("friends-window");
        let same_view = viewport == expected
            || (ctx.embed_viewports() && viewport == egui::ViewportId::ROOT);
        let clear = clear && self.open && same_view;
        match self.chat {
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
}

struct AppPtr(*mut SteamApp);
// SAFETY: deferred viewport callbacks run on the UI thread in their own frame,
// never concurrently with `App::ui`, and `SteamApp` outlives all viewports.
unsafe impl Send for AppPtr {}
unsafe impl Sync for AppPtr {}
impl AppPtr {
    fn get(&self) -> *mut SteamApp {
        self.0
    }
}

const MIN_VIEWPORT_WIDTH: f32 = 300.0;
const MAX_VIEWPORT_WIDTH: f32 = 1280.0;
const MAX_LAYOUT_EXTENT: f32 = 4096.0;

pub(crate) fn clamp_finite_extent(value: f32, min: f32, max: f32) -> f32 {
    let lo = if min.is_finite() { min.max(0.0) } else { 0.0 };
    let hi = if max.is_finite() { max.max(lo) } else { lo };
    if value.is_finite() { value.clamp(lo, hi) } else { lo }
}

pub(crate) fn viewport_width(chat: Option<ChatTarget>, show_members: bool) -> f32 {
    let raw = match chat {
        None => 340.0,
        Some(ChatTarget::Friend(_)) => 820.0,
        Some(ChatTarget::Group(_)) => if show_members { 960.0 } else { 820.0 },
    };
    clamp_finite_extent(raw, MIN_VIEWPORT_WIDTH, MAX_VIEWPORT_WIDTH)
}

/// Skip rendering the standalone Friends viewport when closed, signed out, or
/// minimized so hidden/idle windows never burn CPU or trigger spurious repaints.
pub(crate) const fn should_render_viewport(open: bool, logged_in: bool, minimized: bool) -> bool {
    open && logged_in && !minimized
}

/// Only wake the root viewport when there are pending actions to forward or
/// when the Friends window just transitioned from open to closed.
pub(crate) const fn should_wake_root(
    was_open: bool,
    is_open: bool,
    has_pending_actions: bool,
) -> bool {
    has_pending_actions || (was_open && !is_open)
}

pub fn show(app: &mut SteamApp, ctx: &egui::Context, actions: &mut Vec<Action>) {
    actions.append(&mut app.friends_window.pending);
    if !app.friends_window.open {
        app.friends_window.retire_notice();
        return;
    }
    let width = viewport_width(app.friends_window.chat, app.friends_window.group_ui.show_members);
    // Our own title bar, like the main window (no Windows frame).
    let builder = egui::ViewportBuilder::default()
        .with_title(t!("Friends & Chat"))
        .with_inner_size([width, 720.0])
        .with_min_inner_size([MIN_VIEWPORT_WIDTH, 420.0])
        .with_decorations(false)
        .with_icon(std::sync::Arc::new(ui::brand::window_icon(64)));
    let viewport = egui::ViewportId::from_hash_of("friends-window");
    if !ctx.embed_viewports() {
        let ptr = AppPtr(app);
        ctx.show_viewport_deferred(viewport, builder, move |ui, _| {
            let app = unsafe { &mut *ptr.get() };
            let ctx = ui.ctx().clone();
            let was_open = app.friends_window.open;
            let mut local_actions = std::mem::take(&mut app.friends_window.pending);
            app.drain_events(&ctx, &mut local_actions);
            let (close_requested, minimized) = ui.input(|i| {
                let vp = i.viewport();
                (vp.close_requested(), vp.minimized == Some(true))
            });
            if close_requested {
                app.friends_window.open = false;
            }
            // This callback may itself have drained a sign-out or account switch,
            // or the OS may have minimized the window.
            let logged_in = app.state.phase == client::state::Phase::LoggedIn;
            if !should_render_viewport(app.friends_window.open, logged_in, minimized) {
                app.friends_window.retire_notice();
                app.friends_window.pending = local_actions;
                if should_wake_root(was_open, app.friends_window.open, !app.friends_window.pending.is_empty()) {
                    ctx.request_repaint_of(egui::ViewportId::ROOT);
                }
                return;
            }
            viewport_ui(app, ui, &mut local_actions);
            // Apply chat read marks directly so they don't wait for the main window.
            let mut deferred_for_root = Vec::new();
            for act in local_actions {
                match act {
                    Action::MarkRead(id) => {
                        apply_standalone_mark_read(app.demo, &mut app.state, &app.client, id);
                    }
                    Action::MarkGroupRead { group_id, chat_id } => {
                        if let Some(ts) = app.state.mark_group_read(group_id, chat_id) {
                            app.client.send(client::Command::AckGroupMessage { group_id, chat_id, timestamp: ts });
                        }
                    }
                    other => deferred_for_root.push(other),
                }
            }
            app.friends_window.pending = deferred_for_root;
            if should_wake_root(was_open, app.friends_window.open, !app.friends_window.pending.is_empty()) {
                ctx.request_repaint_of(egui::ViewportId::ROOT);
            }
        });
    } else {
        ctx.show_viewport_immediate(viewport, builder, |ui, _| {
            let (close_requested, minimized) = ui.input(|i| {
                let vp = i.viewport();
                (vp.close_requested(), vp.minimized == Some(true))
            });
            if close_requested {
                app.friends_window.open = false;
            }
            if should_render_viewport(
                app.friends_window.open,
                app.state.phase == client::state::Phase::LoggedIn,
                minimized,
            ) {
                viewport_ui(app, ui, actions);
            } else {
                app.friends_window.retire_notice();
            }
        });
    }
}

fn viewport_ui(app: &mut SteamApp, ui: &mut Ui, actions: &mut Vec<Action>) {
    app.friends_window.prune_rooms(&app.state, &app.chat_tab_restore_session);
    crate::builtin::chat_render::sync_inline_policy(ui.ctx(), app.prefs.chat_inline_policy());
    app.friends_window.retire_notice();
    app.friends_window.notice_visit = ui.ctx().cumulative_frame_nr();
    let viewport = ui.ctx().viewport_id();
    app.friends_window.notice_viewport = Some(viewport);
    let notice_modal_was_open = app.friends_window.group_ui.modal.is_some()
        || app.friend_dialog.as_ref().is_some_and(|(vp, _)| *vp == viewport);
    if ui.input(|i| i.viewport().close_requested()) {
        app.friends_window.open = false;
    }
    let t = app.prefs.theme.clone();
    // No title bar row, like Steam's friends window: the window buttons
    // sit in the header (top right), and the header drags the window.
    if let Some(target) = app.friends_window.chat {
        egui::Panel::left("fw-list")
            .exact_size(340.0)
            .resizable(false)
            .frame(egui::Frame::new().fill(t.chrome).inner_margin(Margin { left: 14, right: 10, top: 12, bottom: 8 }))
            .show(ui, |ui| list(app, ui, actions));
        egui::CentralPanel::default()
            .frame(egui::Frame::new().fill(t.bg).inner_margin(Margin { left: 16, right: 0, top: 0, bottom: 16 }))
            .show(ui, |ui| {
                // Window buttons on the top edge of the chat side.
                let top_w = clamp_finite_extent(ui.max_rect().width(), 0.0, MAX_LAYOUT_EXTENT);
                let top = egui::Rect::from_min_size(ui.max_rect().min, egui::vec2(top_w, 30.0));
                crate::chrome::drag_area(ui, top, true);
                ui.allocate_ui_with_layout(top.size(), Layout::right_to_left(Align::Min), |ui| crate::chrome::window_buttons(ui, &t, 30.0, true));
                ui.add_space(4.0);
                // The list above may already have activated a different typed
                // target. Neither the old composer nor its read/notice path
                // may run in this input pass; draw the new panel next pass.
                if app.friends_window.chat != Some(target) {
                    ui.ctx().request_repaint();
                    return;
                }
                egui::Frame::new().inner_margin(Margin { left: 0, right: 16, top: 0, bottom: 0 }).show(ui, |ui| match target {
                    ChatTarget::Friend(id) => chat(app, ui, actions, id),
                    ChatTarget::Group(gid) => group_panel(app, ui, actions, gid),
                });
            });
    } else {
        egui::CentralPanel::default()
            .frame(egui::Frame::new().fill(t.chrome).inner_margin(Margin { left: 14, right: 10, top: 12, bottom: 8 }))
            .show(ui, |ui| list(app, ui, actions));
    }
    crate::chrome::resize_edges(ui);
    let ctx = ui.ctx().clone();
    crate::chrome::border(&ctx, &t);
    crate::shell::friend_dialogs(app, &ctx);
    group_chat::modals(&ctx, &t, &app.state, &app.client, &mut app.friends_window.group_ui);
    crate::builtin::chat_render::show_lightbox(&ctx, &t);
    app.friends_window.group_ui.finish_notice_paint(&ctx);
    if !app.friends_window.open || notice_modal_was_open || app.friends_window.group_ui.modal.is_some()
        || app.friend_dialog.as_ref().is_some_and(|(vp, _)| *vp == viewport)
        || app.friends_window.notice_direct.is_some_and(|r| !r.uncovered(&ctx)) {
        app.friends_window.retire_notice();
    }
}

fn list(app: &mut SteamApp, ui: &mut Ui, actions: &mut Vec<Action>) {
    let t = app.prefs.theme.clone();
    let me = app.state.me().cloned().unwrap_or_default();
    // The header drags the window (widgets on top of it still get their clicks).
    let header_w = clamp_finite_extent(ui.max_rect().width() + 24.0, 140.0, MAX_LAYOUT_EXTENT);
    let header = egui::Rect::from_min_size(ui.max_rect().min - egui::vec2(14.0, 12.0), egui::vec2(header_w, 64.0));
    crate::chrome::drag_area(ui, header, true);
    // With no chat open, the window buttons live in this header's top right.
    if app.friends_window.chat.is_none() {
        let corner_left = (header.right() - 3.0 * 46.0).max(header.left());
        let corner = egui::Rect::from_min_max(egui::pos2(corner_left, header.top()), egui::pos2(header.right(), header.top() + 30.0));
        let mut c = ui.new_child(egui::UiBuilder::new().max_rect(corner).layout(Layout::right_to_left(Align::Min)));
        crate::chrome::window_buttons(&mut c, &t, 30.0, true);
    }
    ui.horizontal(|ui| {
        w::avatar(ui, &t, &art::avatar(me.avatar_hash.as_deref()), 40.0, Some(crate::shell::status_color(&t, &me)));
        let text_max_w = clamp_finite_extent(ui.available_width(), 96.0, MAX_LAYOUT_EXTENT);
        ui.vertical(|ui| {
            ui.set_max_width(text_max_w);
            ui.spacing_mut().item_spacing.y = 0.0;
            ui.add_space(2.0);
            ui.add(egui::Label::new(w::text_semibold(&app.state.persona_name, 15.0, t.text)).truncate());
            let combo_w = clamp_finite_extent(text_max_w, 96.0, 140.0);
            egui::ComboBox::from_id_salt("fw-status")
                .selected_text(w::text(i18n::tr_dyn(me.state.label()), 12.5, crate::shell::status_color(&t, &me)))
                .width(combo_w)
                .show_ui(ui, |ui| {
                    for s in PersonaState::SELECTABLE {
                        if ui.selectable_label(me.state == s, i18n::tr_dyn(s.label())).clicked() {
                            app.client.send(client::Command::SetPersonaState(s));
                        }
                    }
                });
        });
    });
    ui.add_space(10.0);
    let width = clamp_finite_extent(ui.available_width() - 4.0, 80.0, MAX_LAYOUT_EXTENT);
    w::search(ui, &t, &mut app.friend_filter, t!("Search friends & groups"), width);
    ui.add_space(8.0);
    let sel_group = match app.friends_window.chat {
        Some(ChatTarget::Group(gid)) => Some(gid),
        _ => None,
    };
    if let Some(gid) = group_chat::group_list_section(ui, &t, &app.state, &app.friend_filter, sel_group, &mut app.friends_window.group_ui, &app.client, actions) {
        if sel_group != Some(gid) {
            let room = app.friends_window.room_for_group(gid);
            app.friends_window.group_ui.chat_id = room;
            app.friends_window.chat = Some(ChatTarget::Group(gid));
        }
    }
    ui.add_space(6.0);
    let friends = app.state.friend_list();
    let sel_friend = match app.friends_window.chat {
        Some(ChatTarget::Friend(id)) => id,
        _ => 0,
    };
    // The shared list pushes OpenChat when nothing is selected; capture clicks here instead.
    let mut local_actions = Vec::new();
    if let Some(id) = crate::shell::desktop_friend_list(app, ui, &t, &mut local_actions, &friends, sel_friend)
        && sel_friend != id
    {
        select_friend_chat(&mut app.friends_window, &app.client, id);
    }
    actions.extend(local_actions.into_iter().filter(|a| !matches!(a, Action::OpenChat(_))));
}

fn apply_standalone_mark_read(
    demo: bool,
    state: &mut client::State,
    sender: &impl crate::builtin::community::Sender,
    id: SteamId,
) -> bool {
    if !demo && state.online() && id != 0 {
        state.unread.remove(&id);
        let ts = state
            .chats
            .get(&id)
            .and_then(|msgs| msgs.last())
            .map_or(0, |m| m.time as u32);
        sender.send(client::Command::AckFriendMessage { friend: id, timestamp: ts });
        true
    } else {
        false
    }
}

fn select_friend_chat(
    fw: &mut FriendsWindow,
    sender: &impl crate::builtin::community::Sender,
    id: SteamId,
) {
    fw.chat = Some(ChatTarget::Friend(id));
    sender.send(client::Command::LoadHistory { friend: id });
}

fn chat(app: &mut SteamApp, ui: &mut Ui, actions: &mut Vec<Action>, id: SteamId) {
    let t = app.prefs.theme.clone();
    let viewport = ui.ctx().viewport_id();
    let has_viewport_dialog = app.friend_dialog.as_ref().is_some_and(|(vp, _)| *vp == viewport);
    chat_panel(
        &mut app.friends_window,
        app.demo,
        has_viewport_dialog,
        &t,
        &app.state,
        &app.client,
        ui,
        actions,
        id,
    );
}

#[allow(clippy::too_many_arguments)]
fn chat_panel(
    fw: &mut FriendsWindow,
    demo: bool,
    has_viewport_dialog: bool,
    t: &ui::Theme,
    state: &client::State,
    sender: &impl crate::builtin::community::Sender,
    ui: &mut Ui,
    actions: &mut Vec<Action>,
    id: SteamId,
) {
    let p = state.persona(id);
    ui.horizontal(|ui| {
        // The close button is placed first (right side), so long game
        // statuses get cut off instead of covering it.
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            if w::icon_button(ui, t, icons::X, t!("Close"), false, 0).clicked() {
                fw.chat = None;
            }
            ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                let presence = crate::shell::remote_friend_presence(state, &p);
                w::avatar(ui, t, &art::avatar(p.avatar_hash.as_deref()), 36.0, Some(presence.color(t)));
                let text_max_w = clamp_finite_extent(ui.available_width(), 64.0, MAX_LAYOUT_EXTENT);
                ui.vertical(|ui| {
                    ui.set_max_width(text_max_w);
                    ui.spacing_mut().item_spacing.y = 0.0;
                    ui.add(egui::Label::new(w::text_semibold(p.display_name(), 15.0, t.text)).truncate());
                    let status = presence.text(state, &p);
                    let status_resp = ui.add(egui::Label::new(w::text(&status, 12.5, presence.color(t))).truncate());
                    if status_resp.hovered() {
                        status_resp.on_hover_text(&status);
                    }
                });
            });
        });
    });
    if fw.chat != Some(ChatTarget::Friend(id)) { return; }
    ui.separator();
    let h = clamp_finite_extent(ui.available_height(), 0.0, MAX_LAYOUT_EXTENT);
    let (action, proof) = crate::builtin::community::chat_body_visible(ui, t, state, sender,
        id, fw.input.select(state.steam_id, id), h, false);
    if fw.chat == Some(ChatTarget::Friend(id)) {
        fw.notice_direct = proof;
        let viewport_readable = ui.input(|i| {
            i.viewport().focused.unwrap_or(i.raw.focused) && i.viewport().minimized != Some(true)
        });
        if !demo
            && state.online()
            && state.phase == client::state::Phase::LoggedIn
            && viewport_readable
            && fw.group_ui.modal.is_none()
            && !has_viewport_dialog
            && proof.is_some_and(|r| r.uncovered(ui.ctx()))
            && state.chats.contains_key(&id)
            && state.unread.get(&id).is_some_and(|n| *n > 0)
        {
            actions.push(Action::MarkRead(id));
        }
    }
    actions.extend(action);
}

fn group_panel(app: &mut SteamApp, ui: &mut Ui, actions: &mut Vec<Action>, group_id: GroupChatId) {
    let t = app.prefs.theme.clone();
    let Some(g) = app.state.chat_groups.get(&group_id).cloned() else {
        app.friends_window.chat = None;
        return;
    };
    let name = app.state.group_display_name(&g);
    ui.horizontal(|ui| {
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            if w::icon_button(ui, &t, icons::X, t!("Close"), false, 0).clicked() {
                app.friends_window.chat = None;
            }
            if app.friends_window.chat != Some(ChatTarget::Group(group_id)) { return; }
            group_chat::header_actions(ui, &t, &app.state, &app.client, &g, &mut app.friends_window.group_ui, false);
            ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                group_chat::group_avatar(ui, &t, &g, &name, 36.0);
                let text_max_w = clamp_finite_extent(ui.available_width(), 64.0, MAX_LAYOUT_EXTENT);
                ui.vertical(|ui| {
                    ui.set_max_width(text_max_w);
                    ui.spacing_mut().item_spacing.y = 0.0;
                    ui.add(egui::Label::new(w::text_semibold(&name, 15.0, t.text)).truncate());
                    let sub = t!("{n} members", n = g.active_member_count.max(g.members.len() as u32));
                    ui.add(egui::Label::new(w::text(sub, 12.5, t.text_dim)).truncate());
                });
            });
        });
    });
    if app.friends_window.chat != Some(ChatTarget::Group(group_id)) { return; }
    ui.separator();
    let h = clamp_finite_extent(ui.available_height(), 0.0, MAX_LAYOUT_EXTENT);
    group_chat::group_view(ui, &t, &app.state, &app.client, group_id, &mut app.friends_window.group_ui, actions, false, h);
    if app.friends_window.chat != Some(ChatTarget::Group(group_id)) {
        app.friends_window.group_ui.retire_notice();
    } else if let Some(room) = app.friends_window.group_ui.chat_id
        && let Some(witness) = app.chat_tab_restore_session.window_room_witness(&app.state, group_id, room)
    {
        app.friends_window.remember_room(group_id, witness);
    }
}

#[cfg(test)]
mod friends_window_hygiene_tests {
    #[test]
    fn w52_friends_notice_minimize_close_and_same_target_reopen_need_fresh_paint() {
        use super::*;
        use crate::app::VisibleChatTarget as Target;
        struct NoSend;
        impl crate::builtin::community::Sender for NoSend {
            fn send(&self, _: client::Command) { panic!("unexpected command in empty synthetic transcript"); }
        }
        let owner = 76561197960265729;
        let peer = owner + 1;
        let mut state = client::State::default();
        state.apply(&client::Event::LoggedIn { steam_id: owner, account: "synthetic".into() });
        state.launch_epoch = 2;
        state.connection_attempt_floor = 3;
        state.link = client::Link::Online;
        state.friends.insert(peer, model::Relationship::Friend);
        state.chats.insert(peer, Vec::new());

        let viewport = egui::ViewportId::from_hash_of("friends-window");
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let mut raw = egui::RawInput { viewport_id: viewport, focused: true,
            screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(800.0, 600.0))),
            ..Default::default() };
        raw.viewports.insert(viewport, egui::ViewportInfo { focused: Some(true), minimized: Some(false), ..Default::default() });
        let mut fw = FriendsWindow { open: true, chat: Some(ChatTarget::Friend(peer)), ..Default::default() };
        let theme = ui::Theme::default();
        let mut text = String::new();
        let mut out = ctx.run_ui(raw.clone(), |ui| {
            fw.notice_visit = ui.ctx().cumulative_frame_nr();
            fw.notice_viewport = Some(ui.ctx().viewport_id());
            let (action, receipt) = crate::builtin::community::chat_body_visible(
                ui, &theme, &state, &NoSend, peer, &mut text, 400.0, false);
            assert!(action.is_none());
            fw.notice_direct = receipt;
            assert!(fw.notice_visible(&state, ui.ctx(), Target::Friend(peer), true));
            assert!(!fw.notice_visible(&state, ui.ctx(), Target::Friend(peer+1), true));
            assert!(fw.notice_visible(&state, ui.ctx(), Target::Friend(peer), true));
        });
        textures.finish(&mut out);
        raw.viewports.get_mut(&viewport).unwrap().minimized = Some(true);
        let mut out = ctx.run_ui(raw.clone(), |ui| {
            assert!(!fw.notice_visible(&state, ui.ctx(), Target::Friend(peer), true));
        });
        textures.finish(&mut out);
        raw.viewports.get_mut(&viewport).unwrap().minimized = Some(false);
        let mut out = ctx.run_ui(raw.clone(), |ui| {
            assert!(!fw.notice_visible(&state, ui.ctx(), Target::Friend(peer), true));
            fw.notice_visit = ui.ctx().cumulative_frame_nr();
            fw.notice_viewport = Some(ui.ctx().viewport_id());
            let (action, receipt) = crate::builtin::community::chat_body_visible(
                ui, &theme, &state, &NoSend, peer, &mut text, 400.0, false);
            assert!(action.is_none());
            fw.notice_direct = receipt;
            assert!(fw.notice_visible(&state, ui.ctx(), Target::Friend(peer), true));
            fw.open = false;
            assert!(!fw.notice_visible(&state, ui.ctx(), Target::Friend(peer), true));
            fw.open = true;
            assert!(!fw.notice_visible(&state, ui.ctx(), Target::Friend(peer), true));
        });
        textures.finish(&mut out);
    }
    use super::*;

    #[test]
    fn viewport_render_and_root_wake_gate_minimized_and_idle_windows() {
        assert!(should_render_viewport(true, true, false));
        assert!(!should_render_viewport(true, true, true));
        assert!(!should_render_viewport(false, true, false));
        assert!(!should_render_viewport(true, false, false));

        assert!(!should_wake_root(true, true, false));
        assert!(!should_wake_root(false, false, false));
        assert!(should_wake_root(true, true, true));
        assert!(should_wake_root(true, false, false));
    }

    #[test]
    fn layout_extents_and_viewport_widths_stay_finite_and_clamped() {
        assert_eq!(clamp_finite_extent(f32::NAN, 64.0, 4096.0), 64.0);
        assert_eq!(clamp_finite_extent(f32::INFINITY, 64.0, 4096.0), 64.0);
        assert_eq!(clamp_finite_extent(-20.0, 64.0, 4096.0), 64.0);
        assert_eq!(clamp_finite_extent(9999.0, 64.0, 4096.0), 4096.0);
        assert_eq!(clamp_finite_extent(320.0, 64.0, 4096.0), 320.0);

        assert_eq!(viewport_width(None, false), 340.0);
        assert_eq!(viewport_width(Some(ChatTarget::Friend(1)), false), 820.0);
        assert_eq!(viewport_width(Some(ChatTarget::Group(2)), false), 820.0);
        assert_eq!(viewport_width(Some(ChatTarget::Group(2)), true), 960.0);
    }

    #[test]
    fn w53_friends_window_mark_read_requires_online_focused_visible_chat_not_click_or_reconnect() {
        #[derive(Default)]
        struct RecordSender(std::cell::RefCell<Vec<client::Command>>);
        impl crate::builtin::community::Sender for RecordSender {
            fn send(&self, cmd: client::Command) {
                self.0.borrow_mut().push(cmd);
            }
        }

        let owner = 76561197960265729;
        let peer = owner + 1;
        let mut state = client::State::default();
        state.apply(&client::Event::LoggedIn { steam_id: owner, account: "synthetic".into() });
        state.launch_epoch = 2;
        state.connection_attempt_floor = 3;
        state.link = client::Link::Online;
        state.friends.insert(peer, model::Relationship::Friend);
        state.unread.insert(peer, 3);

        let sender = RecordSender::default();
        let mut fw = FriendsWindow { open: true, ..Default::default() };

        // 1. First list click switches target and requests history, never marks read.
        select_friend_chat(&mut fw, &sender, peer);
        assert_eq!(fw.chat, Some(ChatTarget::Friend(peer)));
        assert_eq!(state.unread.get(&peer), Some(&3));
        {
            let cmds = sender.0.borrow();
            assert_eq!(cmds.len(), 1);
            assert!(matches!(cmds[0], client::Command::LoadHistory { friend } if friend == peer));
        }
        sender.0.borrow_mut().clear();

        let viewport = egui::ViewportId::from_hash_of("friends-window");
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let theme = ui::Theme::default();
        let mut raw = egui::RawInput {
            viewport_id: viewport,
            focused: true,
            screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(820.0, 640.0))),
            ..Default::default()
        };
        raw.viewports.insert(
            viewport,
            egui::ViewportInfo { focused: Some(true), minimized: Some(false), ..Default::default() },
        );

        // 2. Online & focused before chat history arrives: must not emit MarkRead.
        let mut actions = Vec::new();
        let mut out = ctx.run_ui(raw.clone(), |ui| {
            chat_panel(&mut fw, false, false, &theme, &state, &sender, ui, &mut actions, peer);
        });
        textures.finish(&mut out);
        assert!(actions.is_empty());
        assert_eq!(state.unread.get(&peer), Some(&3));

        // Populate synthetic loaded history.
        state.chats.insert(
            peer,
            vec![model::ChatMessage {
                friend: peer,
                from: peer,
                text: "synthetic hello".into(),
                time: 1_700_000_123,
                invite: None,
                group_invite: None,
                media: Vec::new(),
            }],
        );

        // 3. Offline and reconnecting: neither chat_panel nor standalone consumer clears unread.
        for link in [client::Link::Offline, client::Link::Reconnecting { attempt: 1, retry_in: 5 }] {
            state.link = link;
            actions.clear();
            let mut out = ctx.run_ui(raw.clone(), |ui| {
                chat_panel(&mut fw, false, false, &theme, &state, &sender, ui, &mut actions, peer);
            });
            textures.finish(&mut out);
            assert!(actions.is_empty());
            assert!(!apply_standalone_mark_read(false, &mut state, &sender, peer));
            assert_eq!(state.unread.get(&peer), Some(&3));
            assert!(sender.0.borrow().is_empty());
        }
        state.link = client::Link::Online;

        // 4. Unfocused or minimized viewport: must not emit MarkRead.
        raw.focused = false;
        raw.viewports.get_mut(&viewport).unwrap().focused = Some(false);
        actions.clear();
        let mut out = ctx.run_ui(raw.clone(), |ui| {
            chat_panel(&mut fw, false, false, &theme, &state, &sender, ui, &mut actions, peer);
        });
        textures.finish(&mut out);
        assert!(actions.is_empty());
        assert_eq!(state.unread.get(&peer), Some(&3));

        raw.focused = true;
        raw.viewports.get_mut(&viewport).unwrap().focused = Some(true);
        raw.viewports.get_mut(&viewport).unwrap().minimized = Some(true);
        actions.clear();
        let mut out = ctx.run_ui(raw.clone(), |ui| {
            chat_panel(&mut fw, false, false, &theme, &state, &sender, ui, &mut actions, peer);
        });
        textures.finish(&mut out);
        assert!(actions.is_empty());
        assert_eq!(state.unread.get(&peer), Some(&3));
        raw.viewports.get_mut(&viewport).unwrap().minimized = Some(false);

        // 5. Modal occlusion (group modal or current-viewport friend_dialog): must not emit MarkRead.
        fw.group_ui.modal = Some(group_chat::GroupModal::JoinByLink { input: String::new() });
        actions.clear();
        let mut out = ctx.run_ui(raw.clone(), |ui| {
            chat_panel(&mut fw, false, false, &theme, &state, &sender, ui, &mut actions, peer);
        });
        textures.finish(&mut out);
        assert!(actions.is_empty());
        assert_eq!(state.unread.get(&peer), Some(&3));
        fw.group_ui.modal = None;

        actions.clear();
        let mut out = ctx.run_ui(raw.clone(), |ui| {
            chat_panel(&mut fw, false, true, &theme, &state, &sender, ui, &mut actions, peer);
        });
        textures.finish(&mut out);
        assert!(actions.is_empty());
        assert_eq!(state.unread.get(&peer), Some(&3));

        // 6. Demo mode: neither chat_panel nor standalone consumer clears unread.
        actions.clear();
        let mut out = ctx.run_ui(raw.clone(), |ui| {
            chat_panel(&mut fw, true, false, &theme, &state, &sender, ui, &mut actions, peer);
        });
        textures.finish(&mut out);
        assert!(actions.is_empty());
        assert!(!apply_standalone_mark_read(true, &mut state, &sender, peer));
        assert_eq!(state.unread.get(&peer), Some(&3));

        // 7. Online, focused, visible, uncovered with loaded history: emits one MarkRead(peer).
        actions.clear();
        let mut out = ctx.run_ui(raw.clone(), |ui| {
            chat_panel(&mut fw, false, false, &theme, &state, &sender, ui, &mut actions, peer);
        });
        textures.finish(&mut out);
        assert_eq!(
            actions.iter().filter(|a| matches!(a, Action::MarkRead(id) if *id == peer)).count(),
            1
        );
        assert!(apply_standalone_mark_read(false, &mut state, &sender, peer));
        assert!(!state.unread.contains_key(&peer));
        {
            let cmds = sender.0.borrow();
            assert_eq!(cmds.len(), 1);
            assert!(matches!(
                cmds[0],
                client::Command::AckFriendMessage { friend, timestamp }
                    if friend == peer && timestamp == 1_700_000_123
            ));
        }

        // Subsequent visible frame after unread is cleared emits no duplicate MarkRead.
        actions.clear();
        let mut out = ctx.run_ui(raw, |ui| {
            chat_panel(&mut fw, false, false, &theme, &state, &sender, ui, &mut actions, peer);
        });
        textures.finish(&mut out);
        assert!(actions.is_empty());
    }
}
