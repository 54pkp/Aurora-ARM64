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
    // A physical held bit is tracked even while State::send is fenced.
    // A release is input only when the matching press was actually published
    // in the same input generation; never promote a pre-map hold on a repeat.
    pressed: u16,
    published: u16,
    published_epoch: Option<u64>,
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
        if state.phase != WorkerPhase::Active || state.closed || state.surface_epoch != *epoch {
            return;
        }
        let publish_epoch = state.input_current().then_some(state.input_epoch);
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
                if route.published_epoch != publish_epoch {
                    route.published = 0;
                    route.published_epoch = publish_epoch;
                }
                if (route.pressed & mask != 0) == pressed {
                    return;
                }
                route.pressed ^= mask;
                if pressed {
                    if publish_epoch.is_none() { return; }
                    route.published |= mask;
                } else {
                    if route.published & mask == 0 { return; }
                    route.published &= !mask;
                }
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

    // No live compositor/device: bind local proxy objects on an isolated
    // connection and let the real navigation dispatch stamp every key edge.
    impl Dispatch<wayland_client::protocol::wl_registry::WlRegistry, ()> for State {
        fn event(
            _: &mut Self,
            _: &wayland_client::protocol::wl_registry::WlRegistry,
            _: wayland_client::protocol::wl_registry::Event,
            _: &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {}
    }

    fn local_navigation_fixture(
        epoch: u64,
        input_epoch: u64,
    ) -> (Connection, wayland_client::EventQueue<State>, wayland_client::protocol::wl_registry::WlRegistry,
          Menu, State, std::sync::mpsc::Receiver<Message>) {
        let (client, _peer) = std::os::unix::net::UnixStream::pair().unwrap();
        let conn = Connection::from_socket(client).unwrap();
        let queue = conn.new_event_queue::<State>();
        let q = queue.handle();
        let registry = conn.display().get_registry(&q, ());
        let menu: Menu = registry.bind(1, 1, &q, epoch);
        let (sender, events) = std::sync::mpsc::channel();
        let state = State {
            trace: false, sender, commit_latch: Default::default(),
            repaint: super::super::Wake::new(&egui::Context::default()),
            phase: WorkerPhase::Active, surface_epoch: epoch, input_epoch,
            navigation: Route::default(), navigation_first_frame_pending: false,
            first_menu_callback: false, menu_keyboard_entered: Default::default(),
            menu_keyboard_revoked: Default::default(), closed: false, size: Some([640, 480]),
            exact_size: Some([640, 480]), watch_outputs: false, watch_managed_output: false,
            placement_outputs: Vec::new(), output_epoch: 1, clock_id: None, shortcut_hud: None,
            shortcut_hud_drawn: false, seat: Default::default(), text: None, clipboard: Default::default(),
        };
        (conn, queue, registry, menu, state, events)
    }

    #[test]
    fn closed_layer_discards_buffered_navigation_press_and_release() {
        let epoch = 1;
        let (conn, queue, registry, menu, mut state, events) = local_navigation_fixture(epoch, 17);
        let q = queue.handle();
        let capture = Arc::new(AtomicBool::new(true));
        let ticket = Navigation::new((1, 42, 3), capture);
        state.navigation.binding = Some((menu.clone(), ticket.clone()));
        let action = |state: &mut State, menu: &Menu, epoch: u64, event: Notice| {
            <State as Dispatch<Menu, u64>>::event(state, menu, event, &epoch, &conn, &q);
        };
        action(&mut state, &menu, epoch, Notice::Granted);
        let stale: Menu = registry.bind(2, 1, &q, epoch);
        action(&mut state, &stale, epoch, Notice::Action { code: 7, state: 1 });
        action(&mut state, &menu, epoch + 1, Notice::Action { code: 7, state: 1 });
        // Repeated held edges only emit one direction movement; a complete
        // release followed by a fresh tap is still a distinct movement.
        for (code, edge) in [(7, 1), (7, 1), (7, 0), (7, 1), (11, 1)] {
            action(&mut state, &menu, epoch, Notice::Action { code, state: edge });
        }
        for (key, pressed) in [
            (Key::ArrowUp, true), (Key::ArrowUp, false), (Key::ArrowUp, true), (Key::ArrowDown, true),
        ] {
            assert!(matches!(
                events.try_recv().unwrap(),
                Message::InputStamped(17, Event::Key {
                    key: actual, pressed: down, repeat: false, physical_key: None,
                    modifiers,
                }) if (actual, down) == (key, pressed) && modifiers == Modifiers::NONE
            ));
        }
        assert!(events.try_recv().is_err());
        // A layer-shell Closed receipt sets this bit within dispatch_pending;
        // the phase can still be Active until the entire queue is drained.
        state.closed = true;
        action(&mut state, &menu, epoch, Notice::Action { code: 7, state: 0 });
        action(&mut state, &menu, epoch, Notice::Action { code: 2, state: 1 });
        assert!(events.try_recv().is_err(), "retired surface produced a menu input edge");
        assert!(ticket.granted(), "retired surface lost exclusion provenance");

        // A new visible menu visit cannot inherit the previous held keys.
        state.navigation.destroy();
        state.closed = false;
        state.surface_epoch = epoch + 1;
        state.input_epoch = 18;
        let next: Menu = registry.bind(3, 1, &q, epoch + 1);
        state.navigation.binding = Some((
            next.clone(), Navigation::new((1, 42, 3), Arc::new(AtomicBool::new(true))),
        ));
        action(&mut state, &next, epoch + 1, Notice::Granted);
        action(&mut state, &menu, epoch, Notice::Action { code: 11, state: 0 });
        action(&mut state, &next, epoch + 1, Notice::Action { code: 11, state: 0 });
        assert!(events.try_recv().is_err());
        action(&mut state, &next, epoch + 1, Notice::Action { code: 11, state: 1 });
        assert!(matches!(events.try_recv().unwrap(),
            Message::InputStamped(18, Event::Key { key: Key::ArrowDown, pressed: true, .. })));
    }

    #[test]
    fn simultaneous_menu_edges_do_not_survive_a_revoked_visit() {
        let epoch = 21;
        let (conn, queue, registry, menu, mut state, events) = local_navigation_fixture(epoch, 31);
        let q = queue.handle();
        let capture = Arc::new(AtomicBool::new(true));
        let ticket = Navigation::new((1, 42, 3), Arc::clone(&capture));
        state.navigation.binding = Some((menu.clone(), ticket.clone()));
        let dispatch = |state: &mut State, menu: &Menu, epoch: u64, event: Notice| {
            <State as Dispatch<Menu, u64>>::event(state, menu, event, &epoch, &conn, &q);
        };
        let edge = |state: &mut State, menu: &Menu, epoch: u64, code, down| {
            dispatch(state, menu, epoch, Notice::Action { code, state: down });
        };
        let expected = |input_epoch, key, pressed| {
            assert!(matches!(events.try_recv().unwrap(),
                Message::InputStamped(stamp, Event::Key {
                    key: actual, pressed: down, repeat: false, physical_key: None, modifiers,
                }) if (stamp, actual, down) == (input_epoch, key, pressed)
                    && modifiers == Modifiers::NONE));
        };
        let empty = || assert!(events.try_recv().is_err(), "unexpected navigation edge");

        dispatch(&mut state, &menu, epoch, Notice::Granted);
        // Home (left drawer) and F2 (quick access) may arrive in one dispatch
        // batch. Each uses its own held bit; releases do not rearm its sibling.
        for (code, down) in [(6, 1), (5, 1), (6, 1), (5, 1), (6, 0), (5, 1), (1, 1)] {
            edge(&mut state, &menu, epoch, code, down);
        }
        expected(31, Key::Home, true);
        expected(31, Key::F2, true);
        expected(31, Key::Home, false);
        expected(31, Key::Escape, true);
        empty();

        // Still Active, neither Closed nor a new epoch: a protocol revocation
        // must fence all later buffered edges, without erasing grant history.
        dispatch(&mut state, &menu, epoch, Notice::Revoked);
        assert!(state.navigation.revoked());
        assert!(ticket.granted());
        edge(&mut state, &menu, epoch, 5, 0);
        edge(&mut state, &menu, epoch, 1, 0);
        edge(&mut state, &menu, epoch, 2, 1);
        empty();

        state.navigation.destroy();
        state.surface_epoch = epoch + 1;
        state.input_epoch = 32;
        let next: Menu = registry.bind(2, 1, &q, epoch + 1);
        state.navigation.binding = Some((next.clone(), Navigation::new((2, 43, 4), capture)));
        dispatch(&mut state, &next, epoch + 1, Notice::Granted);
        edge(&mut state, &menu, epoch, 5, 0);
        edge(&mut state, &menu, epoch + 1, 5, 1);
        edge(&mut state, &next, epoch, 5, 1);
        edge(&mut state, &next, epoch + 1, 5, 0);
        empty();
        edge(&mut state, &next, epoch + 1, 5, 1);
        expected(32, Key::F2, true);
        edge(&mut state, &next, epoch + 1, 5, 0);
        expected(32, Key::F2, false);
        edge(&mut state, &next, epoch + 1, 6, 1);
        expected(32, Key::Home, true);
        empty();
    }

    #[test]
    fn first_painted_frame_retires_unpublished_back_and_axis_contacts() {
        let epoch = 41;
        let (conn, queue, registry, menu, mut state, events) = local_navigation_fixture(epoch, 51);
        let q = queue.handle();
        let capture = Arc::new(AtomicBool::new(true));
        let ticket = Navigation::new((1, 42, 3), capture.clone());
        state.navigation.binding = Some((menu.clone(), ticket.clone()));
        state.navigation_first_frame_pending = true;
        let dispatch = |state: &mut State, menu: &Menu, epoch: u64, event: Notice| {
            <State as Dispatch<Menu, u64>>::event(state, menu, event, &epoch, &conn, &q);
        };
        let edge = |state: &mut State, menu: &Menu, epoch: u64, code, down| {
            dispatch(state, menu, epoch, Notice::Action { code, state: down });
        };
        let expected = |input_epoch, key, pressed| {
            assert!(matches!(events.try_recv().unwrap(),
                Message::InputStamped(stamp, Event::Key {
                    key: actual, pressed: down, repeat: false, physical_key: None, modifiers,
                }) if (stamp, actual, down) == (input_epoch, key, pressed)
                    && modifiers == Modifiers::NONE));
        };
        let empty = || assert!(events.try_recv().is_err(), "unpublished/retired contact escaped");

        dispatch(&mut state, &menu, epoch, Notice::Granted);
        // B, QAM and a stick direction can be held while the real first-frame
        // barrier blocks State::send. Never publish a release for a press
        // that did not reach the current input generation.
        for code in [1, 5, 7] {
            edge(&mut state, &menu, epoch, code, 1);
            edge(&mut state, &menu, epoch, code, 1);
        }
        empty();
        state.navigation_first_frame_pending = false;
        for code in [1, 5, 7] { edge(&mut state, &menu, epoch, code, 1); }
        empty();
        for code in [7, 1, 5] { edge(&mut state, &menu, epoch, code, 0); }
        empty();

        // Fresh post-neutral B is exactly one logical press, not one for each
        // active QAM/OSK layer; a second physical tap is a distinct press.
        for (code, key) in [(1, Key::Escape), (7, Key::ArrowUp), (5, Key::F2), (1, Key::Escape)] {
            edge(&mut state, &menu, epoch, code, 1);
            edge(&mut state, &menu, epoch, code, 1);
            expected(51, key, true);
            empty();
            edge(&mut state, &menu, epoch, code, 0);
            edge(&mut state, &menu, epoch, code, 0);
            expected(51, key, false);
            empty();
        }

        // An actual capture retirement marks the grant historical, not live.
        // Old B and axis tails cannot reach a replacement controller visit.
        edge(&mut state, &menu, epoch, 1, 1);
        expected(51, Key::Escape, true);
        capture.store(false, Ordering::Release);
        edge(&mut state, &menu, epoch, 1, 0);
        edge(&mut state, &menu, epoch, 7, 1);
        empty();
        assert!(state.navigation.revoked() && ticket.granted());
        state.navigation.destroy();
        state.surface_epoch = epoch + 1;
        state.input_epoch = 52;
        let next: Menu = registry.bind(2, 1, &q, epoch + 1);
        let fresh = Navigation::new((2, 43, 4), Arc::new(AtomicBool::new(true)));
        state.navigation.binding = Some((next.clone(), fresh));
        dispatch(&mut state, &next, epoch + 1, Notice::Granted);
        edge(&mut state, &menu, epoch + 1, 1, 1);
        edge(&mut state, &next, epoch, 1, 1);
        edge(&mut state, &next, epoch + 1, 1, 0);
        edge(&mut state, &next, epoch + 1, 7, 0);
        empty();
        edge(&mut state, &next, epoch + 1, 1, 1);
        edge(&mut state, &next, epoch + 1, 1, 1);
        edge(&mut state, &next, epoch + 1, 1, 0);
        expected(52, Key::Escape, true);
        expected(52, Key::Escape, false);
        empty();
    }

    #[test]
    fn release_cannot_cross_an_unpublished_input_generation() {
        let epoch = 61;
        let (conn, queue, _registry, menu, mut state, events) = local_navigation_fixture(epoch, 71);
        let q = queue.handle();
        state.navigation.binding = Some((menu.clone(),
            Navigation::new((1, 42, 3), Arc::new(AtomicBool::new(true)))));
        let event = |state: &mut State, event: Notice| {
            <State as Dispatch<Menu, u64>>::event(state, &menu, event, &epoch, &conn, &q);
        };
        let edge = |state: &mut State, code, down| event(state, Notice::Action { code, state: down });
        event(&mut state, Notice::Granted);
        edge(&mut state, 1, 1);
        assert!(matches!(events.try_recv().unwrap(), Message::InputStamped(71,
            Event::Key { key: Key::Escape, pressed: true, .. })));
        // Defensive same-route input-generation transition. Configure normally
        // revokes the granted surface; even if the consumer stamp changes
        // first, an old published key release cannot be relabelled as new.
        state.input_epoch = 72;
        edge(&mut state, 1, 0);
        assert!(events.try_recv().is_err(), "old B release received new input stamp");
        edge(&mut state, 1, 1);
        edge(&mut state, 1, 0);
        assert!(matches!(events.try_recv().unwrap(), Message::InputStamped(72,
            Event::Key { key: Key::Escape, pressed: true, .. })));
        assert!(matches!(events.try_recv().unwrap(), Message::InputStamped(72,
            Event::Key { key: Key::Escape, pressed: false, .. })));
        assert!(events.try_recv().is_err());
    }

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
