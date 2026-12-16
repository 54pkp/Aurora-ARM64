//! One request window per chat view. The client only publishes successful
//! histories, so elapsed time permits retry but does not prove a server error.
use std::time::{Duration, Instant};

const RETRY_AFTER: Duration = Duration::from_secs(30);
pub(super) const MAX_DISPLAY_CHARS: usize = 4096;

pub(super) fn is_stripped_control(ch: char) -> bool {
    (ch.is_control() && ch != '\n' && ch != '\t')
        || matches!(ch, '\u{FEFF}' | '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}')
}

pub(super) fn has_display_text(text: &str) -> bool {
    text.chars().any(|ch| !is_stripped_control(ch))
}

/// Sanitize incoming or formatted chat text for Big Picture layout:
/// normalize CR/CRLF line endings, strip unsafe control/bidi characters,
/// and clamp oversized payloads to `MAX_DISPLAY_CHARS` scalars with an ellipsis.
pub(super) fn sanitize_display_text(raw: &str) -> String {
    let mut needs_clean = false;
    let mut count = 0usize;
    for ch in raw.chars() {
        if ch == '\r' || is_stripped_control(ch) {
            needs_clean = true;
            break;
        }
        count += 1;
        if count > MAX_DISPLAY_CHARS {
            needs_clean = true;
            break;
        }
    }
    if !needs_clean {
        return raw.to_owned();
    }
    let mut out = String::with_capacity(raw.len().min(MAX_DISPLAY_CHARS.saturating_mul(4)));
    let mut written = 0usize;
    let mut truncated = false;
    let mut chars = raw.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '\r' {
            if chars.peek() == Some(&'\n') {
                chars.next();
            }
            if written >= MAX_DISPLAY_CHARS {
                truncated = true;
                break;
            }
            out.push('\n');
            written += 1;
        } else if !is_stripped_control(ch) {
            if written >= MAX_DISPLAY_CHARS {
                truncated = true;
                break;
            }
            out.push(ch);
            written += 1;
        }
    }
    if truncated {
        out.push('…');
    }
    out
}

#[derive(Clone, Copy, Default)]
struct History {
    scope: Option<super::Id>,
    requested: Option<Instant>,
    initial: Option<Cursor>,
    older: Option<(Cursor, Instant)>,
}

type Cursor = (u32, u32);

fn oldest_cursor(group: u64, room: u64, more: bool, first: Option<&model::GroupMessage>) -> Option<Cursor> {
    let m = first?;
    if !more || (m.group_id, m.chat_id) != (group, room) || m.time == 0 {
        return None;
    }
    Some((u32::try_from(m.time).ok()?, m.ordinal))
}

fn room_tail(group: u64, room: u64, messages: &[model::GroupMessage]) -> Option<(u64, model::SteamId)> {
    messages
        .iter()
        .rev()
        .find(|m| (m.group_id, m.chat_id) == (group, room))
        .map(|m| (m.time, m.from))
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Earlier {
    Hidden,
    Pending(Duration),
    Available(Cursor),
}

#[derive(Debug, Eq, PartialEq)]
enum Step {
    Offline,
    Load,
    Wait(Duration),
    Ready,
}

impl History {
    // Scope changes reset timing and cursors even if a caller misses `opened`.
    fn bind_scope(&mut self, scope: super::Id) -> bool {
        if self.scope == Some(scope) {
            return false;
        }
        *self = Self { scope: Some(scope), ..Self::default() };
        true
    }

    // Opening/reloading replaces the current page. Do not race a prepend
    // against it when we still see the same cached first message.
    fn earlier(&mut self, now: Instant, step: &Step, cursor: Option<Cursor>) -> Earlier {
        if matches!(step, Step::Offline | Step::Load) {
            self.initial = cursor;
            self.older = None;
            return Earlier::Hidden;
        }
        if let Some((before, start)) = self.older {
            let left = RETRY_AFTER.saturating_sub(now.saturating_duration_since(start));
            if cursor == Some(before) && !left.is_zero() {
                return Earlier::Pending(left);
            }
            self.older = None;
        }
        if matches!(step, Step::Wait(_)) && cursor == self.initial {
            return Earlier::Hidden;
        }
        cursor.map_or(Earlier::Hidden, Earlier::Available)
    }

    fn step(&mut self, now: Instant, opened: bool, online: bool, retry: bool) -> Step {
        if opened || !online {
            self.requested = None;
        }
        if !online {
            return Step::Offline;
        }
        if let Some(start) = self.requested {
            let remaining = RETRY_AFTER.saturating_sub(now.saturating_duration_since(start));
            if !remaining.is_zero() {
                return Step::Wait(remaining);
            }
            if !retry {
                return Step::Ready;
            }
        }
        self.requested = Some(now);
        Step::Load
    }
}

fn request(target: super::ChatTarget) -> client::Command {
    match target {
        super::ChatTarget::Friend(friend) => client::Command::LoadHistory { friend },
        super::ChatTarget::Group(group_id, chat_id) => client::Command::LoadGroupHistory { group_id, chat_id, before: None },
    }
}

pub(super) fn unavailable(bp: &mut super::BigPicture, ui: &super::Ui, f: &super::Frame, top: f32) -> f32 {
    use super::{Id, compact_row, icons, pos2, vec2};
    use i18n::t;
    bp.chat_for = None;
    bp.chat_keys = false;
    if !f.app.demo && bp.stack.last().is_some_and(|page| page.chat_target().is_some()) {
        bp.drafts.suspend(bp.osk.caret);
        bp.osk.reset_focus();
        bp.osk.cancel_confirm();
    } else {
        bp.drafts.cancel_confirmation();
    }
    let s = f.s;
    let rect = egui::Rect::from_min_size(pos2(f.view.left() + f.pad, top + 16.0 * s), vec2(f.view.width() - 2.0 * f.pad, 64.0 * s));
    // A room and its parent group can disappear together. A release on the
    // old room's Back row must not also pop the group below it.
    let id = Id::unique(("bp-chat-unavailable", f.app.state.steam_id, bp.page().key()));
    let hit = compact_row(bp, ui, f, id, rect, icons::CARET_LEFT, t!("Chat unavailable"), t!("Back"));
    ui.ctx().data_mut(|d| d.insert_temp(Id::unique(("bp-chat-history-request", bp.in_game())), History::default()));
    if hit.activated && !bp.focus.moved && ui.ctx().current_pass_index() == 0 {
        bp.back(f.now);
    } else if bp.focus.current == Some(super::chat_history_id()) {
        bp.focus.current = Some(id);
        bp.focus.moved = true;
    }
    96.0 * s
}

// A room summary has seconds but no ordinal. A different known sender at
// the very same second means the cached tail cannot identify that message.
pub(super) fn group_history_current(last: Option<(u64, model::SteamId)>, summary: u32, sender: u32) -> bool {
    let Some((time, from)) = last else { return summary == 0 && sender == 0 };
    time > u64::from(summary)
        || (time == u64::from(summary) && (sender == 0 || model::steam_id_to_account(from) == sender))
}

// History text is only painted for an empty list. With existing messages
// reserve part of the header for the local connection state instead.
fn notice_width(available: f32, text: f32) -> f32 {
    if !available.is_finite() || !text.is_finite() || available <= 0.0 || text <= 0.0 {
        return 0.0;
    }
    text.min(available * 0.5)
}

// Stacked CJK notices need smaller type and wider center spacing to avoid
// vertical glyph collisions inside the 72-point header.
fn notice_layout(rejected: bool, show_link: bool, scale: f32) -> (f32, f32) {
    let scale = if scale.is_finite() && scale > 0.0 { scale } else { 1.0 };
    if rejected && show_link {
        (16.0 * scale, 14.0 * scale)
    } else {
        (20.0 * scale, 0.0)
    }
}

fn notice_budget(room: f32, text: f32, rejected_online: bool, scale: f32) -> f32 {
    if !room.is_finite() || !text.is_finite() || !scale.is_finite() || room <= 0.0 || text <= 0.0 {
        return 0.0;
    }
    let scale = scale.max(0.0);
    if rejected_online {
        text.min((room - 80.0 * scale).max(room * 0.5))
    } else {
        notice_width(room, text)
    }
}

// Keep the participant name visible even when both actions are translated.
fn action_width(available: f32, preferred: f32, two: bool, scale: f32) -> f32 {
    if !available.is_finite() || !preferred.is_finite() || !scale.is_finite() || available <= 0.0 || preferred <= 0.0 {
        return 0.0;
    }
    let slots = if two { 2.0 } else { 1.0 };
    let budget = available * 0.76 / slots - 16.0 * scale.max(0.0);
    preferred.min(budget.max(0.0))
}

// Keep both 60-point actions reachable when the rejection notice appears.
// 200 * 0.76 leaves two buttons and their 16-point gaps.
fn action_area(total: f32, scale: f32, notice: f32) -> f32 {
    if !total.is_finite() || total <= 0.0 {
        return 0.0;
    }
    let scale = if scale.is_finite() && scale > 0.0 { scale } else { 0.0 };
    let notice = if notice.is_finite() && notice > 0.0 { notice } else { 0.0 };
    (total - notice).max(200.0 * scale).min(total)
}

fn is_signed_in(state: &client::State) -> bool {
    state.phase == client::state::Phase::LoggedIn && state.steam_id != 0
}

fn has_visible_messages(state: &client::State, target: super::ChatTarget) -> bool {
    match target {
        super::ChatTarget::Friend(id) => state.chats.get(&id).is_some_and(|messages| !messages.is_empty()),
        super::ChatTarget::Group(group, room) => state
            .group_messages
            .get(&(group, room))
            .is_some_and(|messages| messages.iter().any(super::chat_invites::visible)),
    }
}

fn show_connection_notice(online: bool, has_messages: bool) -> bool {
    !online && has_messages
}

fn empty_history_label(step: &Step, cached: bool, link: client::Link, signed_in: bool) -> &'static str {
    use i18n::t;
    match step {
        Step::Offline => {
            if signed_in && matches!(link, client::Link::Reconnecting { .. }) {
                t!("Reconnecting…")
            } else {
                t!("You're offline")
            }
        }
        Step::Load | Step::Wait(_) => {
            if cached {
                t!("No messages yet")
            } else {
                t!("Loading…")
            }
        }
        Step::Ready if cached => t!("No messages yet"),
        Step::Ready => t!("Still waiting for chat history"),
    }
}

pub(super) fn header(
    bp: &mut super::BigPicture,
    ui: &super::Ui,
    f: &super::Frame,
    target: super::ChatTarget,
    opened: bool,
    center: egui::Pos2,
) -> (f32, &'static str) {
    use super::{ChatTarget, Id, Kind, button, compact_row, icons, paint, pos2};
    use i18n::t;

    if opened {
        super::chat_invites::returned_to_history(bp, ui);
    }
    if let Some(caret) = bp.drafts.resume() {
        bp.osk.reset_focus();
        bp.osk.caret = caret;
    }
    let state = &f.app.state;
    let signed_in = is_signed_in(state);
    let online = state.online() && signed_in;
    let (cached, cursor) = match target {
        ChatTarget::Friend(id) => (state.chats.contains_key(&id), None),
        ChatTarget::Group(group, room) => {
            let messages = state.group_messages.get(&(group, room));
            let channel = state.chat_groups.get(&group).and_then(|g| g.channel(room));
            let current = messages.zip(channel).is_some_and(|(messages, ch)| {
                group_history_current(room_tail(group, room, messages), ch.time_last_message, ch.accountid_last_message)
            });
            let more = online && state.group_more_history.get(&(group, room)) == Some(&true);
            (current, oldest_cursor(group, room, more, messages.and_then(|items| items.first())))
        }
    };
    let key = Id::unique(("bp-chat-history-request", bp.in_game()));
    let scope = Id::unique((state.steam_id, target));
    let now = Instant::now();
    // arrive() and bind_chat_account() clear chat_for. A new view resets
    // timing and cursor data. No raw account, room or text lives in this timer.
    let mut history = ui
        .ctx()
        .data(|d| d.get_temp::<History>(key))
        .unwrap_or_default();
    let fresh_view = history.bind_scope(scope) || opened;
    let mut step = history.step(now, fresh_view, online, false);
    let rejected = bp.drafts.not_sent(target);
    let pending = history.older;
    let earlier = history.earlier(now, &step, cursor);
    let mut right = f.view.right() - f.pad;
    let s = f.s;
    let warning = t!("Not sent");
    let show_link = show_connection_notice(online, has_visible_messages(state, target));
    let (notice_size, notice_offset) = notice_layout(rejected, show_link, s);
    let reserved = if rejected {
        paint::text_width(ui.painter(), warning, super::w::font_semibold(notice_size))
    } else {
        0.0
    };
    let available = action_area(right - center.x, s, reserved);
    if let Earlier::Pending(delay) = earlier {
        ui.ctx().request_repaint_after(delay);
        let loading_font = super::w::font_medium(20.0 * s);
        let loading_width = notice_width(available, paint::text_width(ui.painter(), t!("Loading…"), loading_font.clone()));
        if loading_width > 0.0 {
            let bounds = paint::line(ui.painter(), pos2(right, center.y), egui::Align2::RIGHT_CENTER,
                t!("Loading…"), loading_font, f.t.text_dim, loading_width);
            right = bounds.left() - 16.0 * s;
        }
    } else {
        if !fresh_view && online && bp.chat_edges.0 && pending.is_some_and(|(before, _)| cursor != Some(before)) {
            // A short first page used to fit entirely. Keep the earlier
            // messages in view instead of following the newly extended tail.
            bp.chat_follow = false;
        }
        let show_older = bp.chat_edges.0 && matches!(earlier, Earlier::Available(_));
        let refresh = step == Step::Ready;
        for (older, shown) in [(false, refresh), (true, show_older)] {
            if !shown {
                continue;
            }
            let (label, icon) = if older {
                (t!("Load older messages"), icons::CARET_UP)
            } else {
                // Make it clear that retrying history cannot resend a draft.
                let label = if rejected { t!("Refresh chat history") } else if cached { t!("Refresh") } else { t!("Retry") };
                (label, icons::REFRESH)
            };
            let preferred = paint::pill_width(ui, true, label, s);
            let width = action_width(available, preferred, refresh && show_older, s);
            if width < 60.0 * s {
                continue;
            }
            let id = if older {
                Id::unique(("bp-chat-older", state.steam_id, target, cursor))
            } else {
                Id::unique(("bp-chat-refresh", state.steam_id, target, cached, rejected))
            };
            let at = pos2(right - width, center.y - 36.0 * s);
            let hit = if width < preferred {
                let rect = egui::Rect::from_min_size(at, egui::vec2(width, 72.0 * s));
                let short = if older { t!("Older") } else if rejected { t!("Refresh") } else { label };
                compact_row(bp, ui, f, id, rect, icon, short, "")
            } else {
                button(bp, ui, f, id, at, width, Some(icon), label, Kind::Secondary, None).1
            };
            right = at.x - 16.0 * s;
            if hit.activated && ui.ctx().current_pass_index() == 0
                && !bp.focus.moved && !bp.chat_keys && !bp.osk.composing()
                && bp.chat_visible(target, ui.ctx()) && super::super::handoff::focused(ui.ctx())
            {
                if older {
                    if let (ChatTarget::Group(group_id, chat_id), Earlier::Available(before)) = (target, earlier) {
                        history.older = Some((before, now));
                        f.app.client.send(client::Command::LoadGroupHistory { group_id, chat_id, before: Some(before) });
                    }
                } else {
                    step = history.step(now, false, online, true);
                    history.initial = cursor;
                    history.older = None;
                }
                // Retire the button press with this page, never on Send.
                bp.drafts.cancel_confirmation();
                bp.focus.current = Some(super::chat_history_id());
                ui.ctx().request_repaint();
                break;
            }
        }
    }
    match step {
        Step::Wait(delay) => ui.ctx().request_repaint_after(delay),
        Step::Load => {
            f.app.client.send(request(target));
            ui.ctx().request_repaint_after(RETRY_AFTER);
        }
        Step::Offline | Step::Ready => {}
    }
    let empty = empty_history_label(&step, cached, state.link, signed_in);
    if rejected || show_link {
        let painter = ui.painter();
        let font = super::w::font_semibold(notice_size);
        let mut used = 0.0_f32;
        for (show, label, y, color) in [
            (rejected, warning, center.y - notice_offset, f.t.danger),
            (show_link, empty, center.y + notice_offset, f.t.away),
        ] {
            if show {
                let room = right - center.x;
                let text_width = if label == warning && rejected { reserved } else { paint::text_width(painter, label, font.clone()) };
                let width = notice_budget(room, text_width, rejected && online, s);
                if width > 0.0 {
                    paint::line(painter, pos2(right, y), egui::Align2::RIGHT_CENTER, label, font.clone(), color, width);
                    used = used.max(width);
                }
            }
        }
        if used > 0.0 {
            right -= used + 16.0 * s;
        }
    }
    ui.ctx().data_mut(|d| d.insert_temp(key, history));
    (right.max(center.x), empty)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn earlier_pages_use_the_oldest_room_ordinal_even_when_deleted() {
        let mut first = model::GroupMessage {
            group_id: 3, chat_id: 4, from: 2, text: String::new(), time: 7, ordinal: 9,
            invite: None, group_invite: None, deleted: true, server_msg: None,
            reactions: vec![], mentioned_me: false, media: vec![],
        };
        assert_eq!(oldest_cursor(3, 4, true, Some(&first)), Some((7, 9)));
        assert_eq!(oldest_cursor(3, 5, true, Some(&first)), None);
        assert_eq!(oldest_cursor(3, 4, false, Some(&first)), None);
        first.time = u64::from(u32::MAX) + 1;
        assert_eq!(oldest_cursor(3, 4, true, Some(&first)), None);
        first.time = 0;
        assert_eq!(oldest_cursor(3, 4, true, Some(&first)), None);
    }

    #[test]
    fn earlier_page_wait_revokes_on_reopen_disconnect_and_cursor_change() {
        let mut h = History::default();
        let t = Instant::now();
        let cursor = (20, 3);
        let wait = Step::Wait(RETRY_AFTER);
        assert_eq!(h.earlier(t, &Step::Load, None), Earlier::Hidden);
        assert_eq!(h.earlier(t, &wait, Some(cursor)), Earlier::Available(cursor));
        h.older = Some((cursor, t));
        assert_eq!(h.earlier(t, &wait, Some(cursor)), Earlier::Pending(RETRY_AFTER));
        assert_eq!(h.earlier(t, &wait, Some((20, 1))), Earlier::Available((20, 1)));
        assert!(h.older.is_none());
        h.older = Some((cursor, t));
        assert_eq!(h.earlier(t, &Step::Offline, None), Earlier::Hidden);
        assert!(h.older.is_none());
        h.older = Some((cursor, t));
        assert_eq!(h.earlier(t, &Step::Load, Some(cursor)), Earlier::Hidden);
        assert_eq!(h.earlier(t, &wait, Some(cursor)), Earlier::Hidden);
        assert!(h.older.is_none());
        h.older = Some((cursor, t));
        assert_eq!(h.earlier(t + RETRY_AFTER, &Step::Ready, Some(cursor)), Earlier::Available(cursor));
        assert!(h.older.is_none());
    }

    #[test]
    fn rejected_draft_leaves_both_history_actions_reachable() {
        let s = 1.25;
        let small = action_area(350.0, s, 210.0);
        assert!(action_width(small, 450.0, true, s) >= 60.0 * s);
        let available = action_area(620.0, s, 190.0);
        let used = (action_width(available, 450.0, true, s) + 16.0 * s) * 2.0;
        assert!(620.0 - used >= 190.0 + 80.0 * s);
    }

    #[test]
    fn long_translated_actions_still_leave_name_space() {
        let width = action_width(620.0, 540.0, true, 1.25);
        assert!(width > 100.0 && (width + 20.0) * 2.0 < 500.0);
        assert_eq!(action_width(900.0, 180.0, false, 1.0), 180.0);
    }

    #[test]
    fn offline_notice_leaves_room_for_the_chat_name() {
        assert_eq!(notice_width(580.0, 144.0), 144.0);
        assert_eq!(notice_width(220.0, 380.0), 110.0);
        assert_eq!(notice_width(-1.0, 380.0), 0.0);
    }

    #[test]
    fn newer_summary_keeps_history_retry_available() {
        assert!(group_history_current(None, 0, 0));
        assert!(!group_history_current(None, 9, 0));
        assert!(!group_history_current(Some((8, 2)), 9, 2));
        assert!(group_history_current(Some((9, 2)), 9, 0));
        let from = (1_u64 << 32) | 2;
        assert!(group_history_current(Some((9, from)), 9, 2));
        assert!(!group_history_current(Some((9, from)), 9, 3));
        assert!(group_history_current(Some((10, from)), 9, 3));
    }

    #[test]
    fn group_retry_targets_only_the_current_channel() {
        use super::super::ChatTarget;
        assert!(matches!(request(ChatTarget::Group(8, 9)),
            client::Command::LoadGroupHistory { group_id: 8, chat_id: 9, before: None }));
        assert!(matches!(request(ChatTarget::Friend(7)), client::Command::LoadHistory { friend: 7 }));
    }

    #[test]
    fn timeout_offers_manual_retry_without_a_poll_loop() {
        let mut h = History::default();
        let t = Instant::now();
        assert_eq!(h.step(t, true, true, false), Step::Load);
        assert_eq!(h.step(t, false, true, true), Step::Wait(RETRY_AFTER));
        let due = t + RETRY_AFTER;
        let tick = Duration::from_millis(1);
        assert_eq!(h.step(due - tick, false, true, true), Step::Wait(tick));
        for _ in 0..100 {
            assert_eq!(h.step(due, false, true, false), Step::Ready);
        }
        assert_eq!(h.step(due, false, true, true), Step::Load);
        assert_eq!(h.step(due, false, true, true), Step::Wait(RETRY_AFTER));
    }

    #[test]
    fn disconnected_open_and_reconnect_load_once_per_online_period() {
        let mut h = History::default();
        let t = Instant::now();
        for opened in [true, false] {
            assert_eq!(h.step(t, opened, false, true), Step::Offline);
            assert_eq!(h.step(t, false, false, false), Step::Offline);
            assert_eq!(h.step(t, false, true, false), Step::Load);
            assert_eq!(h.step(t, false, true, false), Step::Wait(RETRY_AFTER));
        }
    }

    #[test]
    fn another_friend_or_reopened_view_never_inherits_timeout() {
        let mut h = History::default();
        let t = Instant::now();
        assert_eq!(h.step(t, true, true, false), Step::Load);
        let due = t + RETRY_AFTER;
        assert_eq!(h.step(due, false, true, false), Step::Ready);
        assert_eq!(h.step(due, true, true, true), Step::Load);
        assert_eq!(h.step(due, false, true, false), Step::Wait(RETRY_AFTER));
    }

    #[test]
    fn switching_account_or_target_scope_resets_history_timer_and_cursor() {
        use super::super::{ChatTarget, Id};
        let mut h = History::default();
        let t = Instant::now();
        let scope_a = Id::unique((7_u64, ChatTarget::Group(1, 2)));
        let scope_b = Id::unique((7_u64, ChatTarget::Group(1, 3)));
        let scope_c = Id::unique((8_u64, ChatTarget::Group(1, 3)));
        assert!(h.bind_scope(scope_a));
        assert_eq!(h.step(t, true, true, false), Step::Load);
        h.initial = Some((10, 1));
        h.older = Some(((10, 1), t));
        assert!(!h.bind_scope(scope_a));
        assert!(h.older.is_some());

        assert!(h.bind_scope(scope_b));
        assert!(h.requested.is_none() && h.initial.is_none() && h.older.is_none());
        assert_eq!(h.step(t, true, true, false), Step::Load);

        assert!(h.bind_scope(scope_c));
        assert!(h.requested.is_none() && h.initial.is_none() && h.older.is_none());
    }

    #[test]
    fn room_tail_ignores_foreign_room_messages() {
        let msg = |group_id, chat_id, from, time| model::GroupMessage {
            group_id, chat_id, from, text: String::new(), time, ordinal: 1,
            invite: None, group_invite: None, deleted: false, server_msg: None,
            reactions: vec![], mentioned_me: false, media: vec![],
        };
        assert_eq!(room_tail(3, 4, &[msg(3, 4, 2, 20), msg(3, 5, 9, 50)]), Some((20, 2)));
        assert_eq!(room_tail(3, 4, &[msg(3, 5, 9, 50)]), None);
    }

    #[test]
    fn stacked_cjk_notices_separate_lines_and_respect_zero_room() {
        let (single_font, single_offset) = notice_layout(true, false, 1.25);
        assert_eq!((single_font, single_offset), (25.0, 0.0));
        let (stacked_font, stacked_offset) = notice_layout(true, true, 1.25);
        assert!(stacked_font < single_font);
        assert!(stacked_offset * 2.0 > stacked_font * 1.5);
        assert_eq!(notice_budget(0.0, 160.0, true, 1.0), 0.0);
        assert_eq!(notice_budget(-12.0, 160.0, false, 1.0), 0.0);
        assert_eq!(notice_budget(200.0, 300.0, false, 1.0), 100.0);
        assert_eq!(notice_width(f32::NAN, 100.0), 0.0);
        assert_eq!(notice_budget(f32::INFINITY, 100.0, true, 1.0), 0.0);
        assert_eq!(action_area(-50.0, 1.0, 20.0), 0.0);
        assert_eq!(action_area(f32::NAN, 1.0, 20.0), 0.0);
        assert_eq!(action_width(f32::NAN, 120.0, true, 1.0), 0.0);
    }

    #[test]
    fn empty_offline_and_reconnect_history_labels_are_clear() {
        use i18n::t;
        let reconnecting = client::Link::Reconnecting { attempt: 1, retry_in: 5 };
        assert_eq!(empty_history_label(&Step::Offline, false, client::Link::Offline, true), t!("You're offline"));
        assert_eq!(empty_history_label(&Step::Offline, true, reconnecting, true), t!("Reconnecting…"));
        // Signed-out session never claims to be reconnecting.
        assert_eq!(empty_history_label(&Step::Offline, false, reconnecting, false), t!("You're offline"));
        assert_eq!(empty_history_label(&Step::Load, false, client::Link::Online, true), t!("Loading…"));
        assert_eq!(empty_history_label(&Step::Wait(RETRY_AFTER), true, client::Link::Online, true), t!("No messages yet"));
        assert_eq!(empty_history_label(&Step::Ready, true, client::Link::Online, true), t!("No messages yet"));
        assert_eq!(empty_history_label(&Step::Ready, false, client::Link::Online, true), t!("Still waiting for chat history"));
    }

    #[test]
    fn connection_notice_only_appears_offline_with_visible_messages() {
        use super::super::ChatTarget;
        let mut state = client::State::default();
        let friend = ChatTarget::Friend(2);
        let group = ChatTarget::Group(3, 4);
        assert!(!has_visible_messages(&state, friend));
        assert!(!show_connection_notice(false, has_visible_messages(&state, friend)));
        state.chats.get_or_default(2).push(model::ChatMessage {
            friend: 2, from: 2, time: 10, text: "hi".into(),
            invite: None, group_invite: None, media: vec![],
        });
        assert!(has_visible_messages(&state, friend));
        assert!(show_connection_notice(false, has_visible_messages(&state, friend)));
        assert!(!show_connection_notice(true, has_visible_messages(&state, friend)));

        // Deleted or control-only group messages do not count as visible history.
        state.group_messages.get_or_default((3, 4)).push(model::GroupMessage {
            group_id: 3, chat_id: 4, from: 2, text: "\0\x07\x1b".into(), time: 10, ordinal: 1,
            invite: None, group_invite: None, deleted: false, server_msg: None,
            reactions: vec![], mentioned_me: false, media: vec![],
        });
        assert!(!has_visible_messages(&state, group));
    }

    #[test]
    fn display_text_strips_controls_normalizes_newlines_and_clamps_utf8() {
        assert!(!has_display_text("\0\x07\x1b\u{FEFF}\u{202E}"));
        assert!(has_display_text("a"));
        assert_eq!(sanitize_display_text("hello\r\n\0\x1bworld\r\t\u{202E}ok"), "hello\nworld\n\tok");
        let huge = "星🌙".repeat(MAX_DISPLAY_CHARS);
        let clamped = sanitize_display_text(&huge);
        assert_eq!(clamped.chars().count(), MAX_DISPLAY_CHARS + 1);
        assert!(clamped.ends_with('…'));
    }
}
