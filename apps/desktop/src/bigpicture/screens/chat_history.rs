//! One request window per chat view. The client only publishes successful
//! histories, so elapsed time permits retry but does not prove a server error.
use std::time::{Duration, Instant};

const RETRY_AFTER: Duration = Duration::from_secs(30);

#[derive(Clone, Copy, Default)]
struct History {
    requested: Option<Instant>,
}

#[derive(Debug, Eq, PartialEq)]
enum Step {
    Offline,
    Load,
    Wait(Duration),
    Ready,
}

impl History {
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

pub(super) fn header(
    bp: &mut super::BigPicture,
    ui: &super::Ui,
    f: &super::Frame,
    friend: model::SteamId,
    opened: bool,
    center: egui::Pos2,
) -> (f32, &'static str) {
    use super::{ChatTarget, Id, Kind, button, icons, paint, pos2};
    use i18n::t;

    let state = &f.app.state;
    let online =
        state.online() && state.phase == client::state::Phase::LoggedIn && state.steam_id != 0;
    let cached = state.chats.contains_key(&friend);
    let key = Id::unique(("bp-chat-history-request", bp.in_game()));
    let now = Instant::now();
    // arrive() and bind_chat_account() clear chat_for. No owner, id or text
    // is retained in the temporary timer across navigation.
    let mut history = ui
        .ctx()
        .data(|d| d.get_temp::<History>(key))
        .unwrap_or_default();
    let mut step = history.step(now, opened, online, false);
    let mut right = f.view.right() - f.pad;
    if step == Step::Ready {
        let s = f.s;
        let label = if cached { t!("Refresh") } else { t!("Retry") };
        let width = paint::pill_width(ui, true, label, s);
        let id = Id::unique(("bp-chat-refresh", friend));
        let at = pos2(right - width, center.y - 36.0 * s);
        let (_, hit) = button(
            bp,
            ui,
            f,
            id,
            at,
            width,
            Some(icons::REFRESH),
            label,
            Kind::Secondary,
            None,
        );
        right = at.x - 16.0 * s;
        if hit.activated
            && ui.ctx().current_pass_index() == 0
            && !bp.focus.moved
            && !bp.chat_keys
            && !bp.osk.composing()
            && bp.chat_visible(ChatTarget::Friend(friend), ui.ctx())
        {
            step = history.step(now, false, online, true);
            ui.ctx().request_repaint();
        }
    }
    let empty = match step {
        Step::Offline => match state.link {
            client::Link::Reconnecting { .. } => t!("Reconnecting…"),
            _ => t!("You're offline"),
        },
        Step::Load | Step::Wait(_) => {
            if let Step::Wait(delay) = step {
                ui.ctx().request_repaint_after(delay);
            } else {
                f.app.client.send(client::Command::LoadHistory { friend });
                ui.ctx().request_repaint_after(RETRY_AFTER);
            }
            if cached {
                t!("No messages yet")
            } else {
                t!("Loading…")
            }
        }
        Step::Ready if cached => t!("No messages yet"),
        Step::Ready => t!("Still waiting for chat history"),
    };
    ui.ctx().data_mut(|d| d.insert_temp(key, history));
    (right.max(center.x), empty)
}

#[cfg(test)]
mod tests {
    use super::*;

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
}
