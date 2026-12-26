//! A separate, per-surface navigation grant on the existing layer display.
//! The keyboard seat stays with the game. Only these twelve semantic actions
//! can cross this protocol; there is no generic keyboard or text input path.
use super::{Message, State, WorkerPhase};
use egui::{Event, Key, Modifiers};
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use wayland_client::{Connection, Dispatch, QueueHandle};

mod protocol {
    use wayland_client;
    use wayland_client::protocol::*;
    pub mod __interfaces {
        use wayland_client::protocol::__interfaces::*;
        wayland_scanner::generate_interfaces!("../../packaging/odin3/experiments/aurora-odin-menu-v1.xml");
    }
    use self::__interfaces::*;
    wayland_scanner::generate_client_code!("../../packaging/odin3/experiments/aurora-odin-menu-v1.xml");
}
pub(super) use protocol::aurora_odin_menu_v1::AuroraOdinMenuV1 as Menu;
use protocol::aurora_odin_menu_v1::Event as Notice;

#[derive(Clone)]
pub(crate) struct Navigation {
    pub(crate) game: (u64, u32, u64),
    capture: Arc<AtomicBool>,
    granted: Arc<AtomicBool>,
}

impl Navigation {
    pub(crate) fn new(game: (u64, u32, u64), capture: Arc<AtomicBool>) -> Self {
        Self {
            game,
            capture,
            granted: Arc::default(),
        }
    }

    pub(crate) fn live(&self) -> bool {
        self.game.0 != 0 && self.game.1 != 0 && self.capture.load(Ordering::Acquire)
    }

    // Latch provenance across unmap and worker teardown. Revocation never
    // turns a formerly nonexclusive menu into a focus restoration request.
    pub(crate) fn granted(&self) -> bool {
        self.granted.load(Ordering::Acquire)
    }
}

#[derive(Default)]
pub(super) struct Route {
    pub(super) binding: Option<(Menu, Navigation)>,
    denied: bool,
    revoked: bool,
    pressed: u16,
}

impl Route {
    pub(super) fn active(&self) -> bool {
        self.binding.as_ref().is_some_and(|(_, t)| t.granted())
    }
    pub(super) fn revoked(&self) -> bool {
        self.revoked || self.binding.as_ref().is_some_and(|(_, t)| t.granted() && !t.live())
    }
    pub(super) fn refusal(&self) -> &'static str {
        if self.denied { "compositor_denied" } else if self.revoked { "revoked" } else { "no_reply" }
    }
    pub(super) fn revoke(&mut self) {
        self.revoked = true;
    }
    pub(super) fn destroy(&mut self) {
        if let Some((proxy, _)) = self.binding.take() {
            proxy.destroy();
        }
        *self = Self::default();
    }
}

fn navigation_key(code: u32) -> Option<Key> {
    Some(match code {
        1 => Key::Escape,
        2 => Key::Enter,
        3 => Key::Space,
        4 => Key::F1,
        5 => Key::F2,
        6 => Key::Home,
        7 => Key::ArrowUp,
        8 => Key::PageUp,
        9 => Key::ArrowLeft,
        10 => Key::ArrowRight,
        11 => Key::ArrowDown,
        12 => Key::PageDown,
        _ => return None,
    })
}

impl Dispatch<Menu, u64> for State {
    fn event(state: &mut Self, proxy: &Menu, event: Notice, epoch: &u64, _: &Connection, _: &QueueHandle<Self>) {
        if state.phase != WorkerPhase::Active || state.surface_epoch != *epoch {
            return;
        }
        let route = &mut state.navigation;
        let Some((current, ticket)) = &route.binding else {
            return;
        };
        if proxy != current || route.revoked || route.denied {
            return;
        }
        match event {
            Notice::Denied if !ticket.granted() => route.denied = true,
            Notice::Granted if !ticket.granted() => {
                ticket.granted.store(true, Ordering::Release);
                if !ticket.live() {
                    route.revoked = true;
                }
            }
            Notice::Action { code, state: edge } if ticket.granted() && ticket.live() && edge <= 1 => {
                let Some(key) = navigation_key(code) else {
                    route.revoked = true;
                    return;
                };
                let mask = 1u16 << (code - 1);
                let pressed = edge == 1;
                if (route.pressed & mask != 0) == pressed {
                    return;
                }
                route.pressed ^= mask;
                state.send(Message::Input(Event::Key {
                    key,
                    physical_key: None,
                    pressed,
                    repeat: false,
                    modifiers: Modifiers::NONE,
                }));
            }
            _ => route.revoked = true,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn native_navigation_refusal_distinguishes_denial_from_missing_reply() {
        let mut route = Route::default();
        assert_eq!(route.refusal(), "no_reply");
        route.denied = true;
        assert_eq!(route.refusal(), "compositor_denied");
        route.destroy();
        route.revoke();
        assert_eq!(route.refusal(), "revoked");
        assert!(!route.active());
    }

    #[test]
    fn menu_navigation_only_decodes_twelve_actions_and_preserves_grant_history() {
        for code in [0, 13, 28, 96, 103, u32::MAX] {
            assert!(navigation_key(code).is_none());
        }
        for (idx, key) in [
            Key::Escape,
            Key::Enter,
            Key::Space,
            Key::F1,
            Key::F2,
            Key::Home,
            Key::ArrowUp,
            Key::PageUp,
            Key::ArrowLeft,
            Key::ArrowRight,
            Key::ArrowDown,
            Key::PageDown,
        ]
        .into_iter()
        .enumerate()
        {
            assert_eq!(navigation_key(idx as u32 + 1), Some(key));
        }
        let token = Arc::new(AtomicBool::new(true));
        let ticket = Navigation::new((1, 42, 3), token.clone());
        assert!(ticket.live() && !ticket.granted());
        ticket.clone().granted.store(true, Ordering::Release);
        token.store(false, Ordering::Release);
        assert!(!ticket.live() && ticket.granted());
    }
}
