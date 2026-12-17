//! Per-invocation `zwp_input_method_v2` session plus atomic Wayland
//! `zwp_virtual_keyboard_v1` / `zwlr_data_control_v1` fallback commit for
//! XWayland / non-`text-input-v3` game windows.
//!
//! The game keeps keyboard focus. Zero InputPlumber `SendEvent` D-Bus calls
//! and zero external `/usr/bin/xdotool` invocations are ever made.
use super::{Message, State};
use crate::odin_sway::text_target::Guard;
use std::io::{Read, Seek, SeekFrom, Write};
use std::os::fd::{AsFd, AsRawFd, FromRawFd, OwnedFd};
use std::time::{Duration, Instant};
use wayland_client::{
    Connection, Dispatch, EventQueue, Proxy, QueueHandle, WEnum, delegate_noop,
    event_created_child, globals::GlobalList, protocol::wl_seat,
};
use wayland_protocols::wp::text_input::zv3::client::zwp_text_input_v3::{ContentHint, ContentPurpose};
use wayland_protocols_misc::{
    zwp_input_method_v2::client::{
        zwp_input_method_manager_v2::ZwpInputMethodManagerV2,
        zwp_input_method_v2::{self, ZwpInputMethodV2},
    },
    zwp_virtual_keyboard_v1::client::{
        zwp_virtual_keyboard_manager_v1::ZwpVirtualKeyboardManagerV1,
        zwp_virtual_keyboard_v1::ZwpVirtualKeyboardV1,
    },
};
use wayland_protocols_wlr::data_control::v1::client::{
    zwlr_data_control_device_v1::{self, ZwlrDataControlDeviceV1},
    zwlr_data_control_manager_v1::ZwlrDataControlManagerV1,
    zwlr_data_control_offer_v1::{self, ZwlrDataControlOfferV1},
    zwlr_data_control_source_v1::{self, ZwlrDataControlSourceV1},
};

#[derive(Default, Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Status {
    #[default]
    Waiting,
    Active,
    Unsupported,
    Busy,
    Protected,
    Lost,
}

#[derive(Default)]
pub(super) struct Session {
    method: Option<ZwpInputMethodV2>,
    state: Status,
    active: bool,
    blocked: bool,
    serial: u32,
    expecting_done: bool,
    synchronized: bool,
}

impl Session {
    pub(super) fn bind(globals: &GlobalList, seat: Option<&wl_seat::WlSeat>, q: &QueueHandle<State>) -> Self {
        let mut session = Self::default();
        if let Some(seat) = seat
            && let Ok(manager) = globals.bind::<ZwpInputMethodManagerV2, _, _>(q, 1..=1, ())
        {
            session.method = Some(manager.get_input_method(seat, q, ()));
            manager.destroy();
        } else {
            session.state = Status::Unsupported;
        }
        session
    }

    pub(super) fn status(&self) -> Status {
        self.state
    }

    fn activate(&mut self) {
        // A new activation could be a different field even in the same
        // process. Never reuse an earlier draft after a focus transition.
        if self.active || self.state != Status::Waiting {
            self.state = Status::Lost;
        } else {
            self.active = true;
            self.expecting_done = true;
        }
    }
    fn revoke(&mut self, reason: Status) {
        self.active = false;
        self.state = reason;
    }
    fn content_type(&mut self, hint: WEnum<ContentHint>, purpose: WEnum<ContentPurpose>) {
        self.expecting_done = true;
        let safe = matches!(hint,WEnum::Value(flags) if !flags.intersects(ContentHint::HiddenText|ContentHint::SensitiveData))
            && matches!(purpose,WEnum::Value(k) if !matches!(k,ContentPurpose::Password|ContentPurpose::Pin|ContentPurpose::Terminal));
        if !safe {
            self.blocked = true;
            self.revoke(Status::Protected);
        }
    }
    fn done(&mut self) {
        self.serial = self.serial.wrapping_add(1);
        self.expecting_done = false;
        if self.active && !self.blocked && self.state == Status::Waiting {
            self.state = Status::Active;
        }
    }

    fn can_send(&self, text: &str) -> bool {
        self.state == Status::Active
            && self.active
            && !self.blocked
            && !self.expecting_done
            && !text.is_empty()
            && text.len() <= 4000
            && !text.chars().any(char::is_control)
    }
    pub(super) fn commit(&mut self, text: String) -> bool {
        if !self.can_send(&text) {
            return false;
        }
        let Some(method) = self.method.as_ref() else {
            return false;
        };
        method.commit_string(text);
        method.commit(self.serial);
        self.revoke(Status::Lost);
        true
    }
}

struct Barrier;

impl Dispatch<wayland_client::protocol::wl_callback::WlCallback, Barrier> for State {
    fn event(
        state: &mut Self,
        _: &wayland_client::protocol::wl_callback::WlCallback,
        _: wayland_client::protocol::wl_callback::Event,
        _: &Barrier,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let Some(session) = &mut state.text {
            session.synchronized = true;
        }
    }
}

/// Drain changes to keyboard focus and the current field before the single
/// commit. Never block on a suspended display or ignore a cancelled drawer.
pub(super) fn synchronize(
    conn: &Connection,
    queue: &mut wayland_client::EventQueue<State>,
    state: &mut State,
    wake: &std::os::unix::net::UnixStream,
) -> super::Result<bool> {
    use std::{
        io,
        os::fd::{AsFd, AsRawFd},
        time::{Duration, Instant},
    };
    if !state
        .text
        .as_ref()
        .is_some_and(|t| t.state == Status::Active && !t.synchronized)
    {
        return Ok(false);
    }
    conn.display().sync(&queue.handle(), Barrier);
    queue.flush()?;
    let deadline = Instant::now() + Duration::from_millis(320);
    loop {
        queue.dispatch_pending(state)?;
        let Some(session) = state.text.as_ref() else {
            return Ok(false);
        };
        if state.closed || session.state != Status::Active || Instant::now() >= deadline {
            return Ok(false);
        }
        let complete = session.synchronized;
        let Some(guard) = queue.prepare_read() else { continue };
        let mut fds = [conn.as_fd().as_raw_fd(), wake.as_raw_fd()].map(|fd| libc::pollfd {
            fd,
            events: libc::POLLIN,
            revents: 0,
        });
        let timeout = if complete {
            0
        } else {
            deadline.saturating_duration_since(Instant::now()).as_millis() as i32
        };
        // SAFETY: both live descriptors are borrowed for this call. poll
        // only writes revents in this two-entry stack allocation.
        let ready = unsafe { libc::poll(fds.as_mut_ptr(), 2, timeout) };
        if ready < 0 {
            let e = io::Error::last_os_error();
            if e.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            return Err(e.into());
        }
        if ready == 0 {
            return Ok(complete);
        }
        if fds[1].revents != 0 || fds[0].revents != libc::POLLIN {
            return Ok(false);
        }
        guard.read()?;
    }
}

delegate_noop!(State: ignore ZwpInputMethodManagerV2);
delegate_noop!(State: ignore ZwpVirtualKeyboardManagerV1);
delegate_noop!(State: ignore ZwpVirtualKeyboardV1);
delegate_noop!(State: ignore ZwlrDataControlManagerV1);

const MOD_SHIFT: u32 = 1 << 0;
const MOD_CTRL: u32 = 1 << 2;
const EVDEV_KEY_V: u32 = 47;
const MAX_CLIPBOARD_RESTORE_BYTES: usize = 1 << 20;

const XKB_KEYMAP_US: &str = r#"xkb_keymap {
xkb_keycodes "evdev" {
    minimum = 8;
    maximum = 255;
    <ESC> = 9;
    <AE01> = 10; <AE02> = 11; <AE03> = 12; <AE04> = 13; <AE05> = 14;
    <AE06> = 15; <AE07> = 16; <AE08> = 17; <AE09> = 18; <AE10> = 19;
    <AE11> = 20; <AE12> = 21; <BKSP> = 22; <TAB> = 23;
    <AD01> = 24; <AD02> = 25; <AD03> = 26; <AD04> = 27; <AD05> = 28;
    <AD06> = 29; <AD07> = 30; <AD08> = 31; <AD09> = 32; <AD10> = 33;
    <AD11> = 34; <AD12> = 35; <RTRN> = 36; <LCTL> = 37;
    <AC01> = 38; <AC02> = 39; <AC03> = 40; <AC04> = 41; <AC05> = 42;
    <AC06> = 43; <AC07> = 44; <AC08> = 45; <AC09> = 46; <AC10> = 47;
    <AC11> = 48; <TLDE> = 49; <LFSH> = 50; <BKSL> = 51;
    <AB01> = 52; <AB02> = 53; <AB03> = 54; <AB04> = 55; <AB05> = 56;
    <AB06> = 57; <AB07> = 58; <AB08> = 59; <AB09> = 60; <AB10> = 61;
    <SPCE> = 65;
};
xkb_types "basic" {
    virtual_modifiers NumLock;
    type "ONE_LEVEL" { modifiers = none; level_name[Level1] = "Any"; };
    type "TWO_LEVEL" { modifiers = Shift; map[Shift] = Level2; level_name[Level1] = "Base"; level_name[Level2] = "Shift"; };
    type "ALPHABETIC" { modifiers = Shift+Lock; map[Shift] = Level2; map[Lock] = Level2; level_name[Level1] = "Base"; level_name[Level2] = "Caps"; };
};
xkb_compatibility "basic" {
    interpret Any+AnyOf(all) { action = SetMods(modifiers=modMapMods,clearLocks); };
};
xkb_symbols "us" {
    name[group1]="English (US)";
    key <ESC>  { [ Escape ] };
    key <AE01> { [ 1, exclam ] };
    key <AE02> { [ 2, at ] };
    key <AE03> { [ 3, numbersign ] };
    key <AE04> { [ 4, dollar ] };
    key <AE05> { [ 5, percent ] };
    key <AE06> { [ 6, asciicircum ] };
    key <AE07> { [ 7, ampersand ] };
    key <AE08> { [ 8, asterisk ] };
    key <AE09> { [ 9, parenleft ] };
    key <AE10> { [ 0, parenright ] };
    key <AE11> { [ minus, underscore ] };
    key <AE12> { [ equal, plus ] };
    key <BKSP> { [ BackSpace ] };
    key <TAB>  { [ Tab ] };
    key <AD01> { [ q, Q ] };
    key <AD02> { [ w, W ] };
    key <AD03> { [ e, E ] };
    key <AD04> { [ r, R ] };
    key <AD05> { [ t, T ] };
    key <AD06> { [ y, Y ] };
    key <AD07> { [ u, U ] };
    key <AD08> { [ i, I ] };
    key <AD09> { [ o, O ] };
    key <AD10> { [ p, P ] };
    key <AD11> { [ bracketleft, braceleft ] };
    key <AD12> { [ bracketright, braceright ] };
    key <RTRN> { [ Return ] };
    key <LCTL> { [ Control_L ] };
    key <AC01> { [ a, A ] };
    key <AC02> { [ s, S ] };
    key <AC03> { [ d, D ] };
    key <AC04> { [ f, F ] };
    key <AC05> { [ g, G ] };
    key <AC06> { [ h, H ] };
    key <AC07> { [ j, J ] };
    key <AC08> { [ k, K ] };
    key <AC09> { [ l, L ] };
    key <AC10> { [ semicolon, colon ] };
    key <AC11> { [ apostrophe, quotedbl ] };
    key <TLDE> { [ grave, asciitilde ] };
    key <LFSH> { [ Shift_L ] };
    key <BKSL> { [ backslash, bar ] };
    key <AB01> { [ z, Z ] };
    key <AB02> { [ x, X ] };
    key <AB03> { [ c, C ] };
    key <AB04> { [ v, V ] };
    key <AB05> { [ b, B ] };
    key <AB06> { [ n, N ] };
    key <AB07> { [ m, M ] };
    key <AB08> { [ comma, less ] };
    key <AB09> { [ period, greater ] };
    key <AB10> { [ slash, question ] };
    key <SPCE> { [ space ] };
    modifier_map Shift { <LFSH> };
    modifier_map Control { <LCTL> };
};
};
"#;

/// Map printable ASCII / Enter / Tab to `(evdev_keycode, shift)` for `zwp_virtual_keyboard_v1`.
pub(crate) fn evdev_key_for_ascii(ch: char) -> Option<(u32, bool)> {
    let pair = match ch {
        '1' => (2, false), '!' => (2, true),
        '2' => (3, false), '@' => (3, true),
        '3' => (4, false), '#' => (4, true),
        '4' => (5, false), '$' => (5, true),
        '5' => (6, false), '%' => (6, true),
        '6' => (7, false), '^' => (7, true),
        '7' => (8, false), '&' => (8, true),
        '8' => (9, false), '*' => (9, true),
        '9' => (10, false), '(' => (10, true),
        '0' => (11, false), ')' => (11, true),
        '-' => (12, false), '_' => (12, true),
        '=' => (13, false), '+' => (13, true),
        '\t' => (15, false),
        'q' => (16, false), 'Q' => (16, true),
        'w' => (17, false), 'W' => (17, true),
        'e' => (18, false), 'E' => (18, true),
        'r' => (19, false), 'R' => (19, true),
        't' => (20, false), 'T' => (20, true),
        'y' => (21, false), 'Y' => (21, true),
        'u' => (22, false), 'U' => (22, true),
        'i' => (23, false), 'I' => (23, true),
        'o' => (24, false), 'O' => (24, true),
        'p' => (25, false), 'P' => (25, true),
        '[' => (26, false), '{' => (26, true),
        ']' => (27, false), '}' => (27, true),
        '\n' | '\r' => (28, false),
        'a' => (30, false), 'A' => (30, true),
        's' => (31, false), 'S' => (31, true),
        'd' => (32, false), 'D' => (32, true),
        'f' => (33, false), 'F' => (33, true),
        'g' => (34, false), 'G' => (34, true),
        'h' => (35, false), 'H' => (35, true),
        'j' => (36, false), 'J' => (36, true),
        'k' => (37, false), 'K' => (37, true),
        'l' => (38, false), 'L' => (38, true),
        ';' => (39, false), ':' => (39, true),
        '\'' => (40, false), '"' => (40, true),
        '`' => (41, false), '~' => (41, true),
        '\\' => (43, false), '|' => (43, true),
        'z' => (44, false), 'Z' => (44, true),
        'x' => (45, false), 'X' => (45, true),
        'c' => (46, false), 'C' => (46, true),
        'v' => (47, false), 'V' => (47, true),
        'b' => (48, false), 'B' => (48, true),
        'n' => (49, false), 'N' => (49, true),
        'm' => (50, false), 'M' => (50, true),
        ',' => (51, false), '<' => (51, true),
        '.' => (52, false), '>' => (52, true),
        '/' => (53, false), '?' => (53, true),
        ' ' => (57, false),
        _ => return None,
    };
    Some(pair)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum FallbackInjectionPlan {
    /// Pure ASCII/control characters: direct `zwp_virtual_keyboard_v1` keystrokes.
    VirtualKeys(Vec<(u32, bool)>),
    /// Non-ASCII / CJK UTF-8: `zwlr_data_control_v1` clipboard set + `Ctrl+V` + restore.
    ClipboardPaste,
}

pub(crate) fn plan_fallback_injection(text: &str) -> Option<FallbackInjectionPlan> {
    if text.is_empty()
        || text.len() > 4000
        || text.chars().any(|c| c.is_control() && c != '\n' && c != '\r' && c != '\t')
    {
        return None;
    }
    let mut keys = Vec::with_capacity(text.len());
    for ch in text.chars() {
        let Some(k) = evdev_key_for_ascii(ch) else {
            return Some(FallbackInjectionPlan::ClipboardPaste);
        };
        keys.push(k);
    }
    Some(FallbackInjectionPlan::VirtualKeys(keys))
}

#[derive(Default)]
pub(super) struct ClipboardState {
    offers: Vec<(ZwlrDataControlOfferV1, Vec<String>)>,
    selection: Option<ZwlrDataControlOfferV1>,
    outbound: Vec<u8>,
    served: bool,
    cancelled: bool,
}

impl ClipboardState {
    fn reset(&mut self) {
        for (offer, _) in self.offers.drain(..) {
            offer.destroy();
        }
        self.selection = None;
        self.outbound.clear();
        self.served = false;
        self.cancelled = false;
    }

    fn preferred_text_mime(&self, offer: &ZwlrDataControlOfferV1) -> Option<String> {
        let mimes = self.offers.iter().find(|(o, _)| o.id() == offer.id()).map(|(_, m)| m)?;
        for wanted in ["text/plain;charset=utf-8", "UTF8_STRING", "text/plain"] {
            if mimes.iter().any(|m| m == wanted) {
                return Some(wanted.to_string());
            }
        }
        None
    }
}

impl Dispatch<ZwlrDataControlOfferV1, ()> for State {
    fn event(
        state: &mut Self,
        offer: &ZwlrDataControlOfferV1,
        event: zwlr_data_control_offer_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let zwlr_data_control_offer_v1::Event::Offer { mime_type } = event
            && let Some((_, mimes)) = state.clipboard.offers.iter_mut().find(|(o, _)| o.id() == offer.id())
        {
            mimes.push(mime_type);
        }
    }
}

impl Dispatch<ZwlrDataControlDeviceV1, ()> for State {
    fn event(
        state: &mut Self,
        _: &ZwlrDataControlDeviceV1,
        event: zwlr_data_control_device_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            zwlr_data_control_device_v1::Event::DataOffer { id } => {
                state.clipboard.offers.push((id, Vec::new()));
            }
            zwlr_data_control_device_v1::Event::Selection { id } => {
                state.clipboard.selection = id;
            }
            zwlr_data_control_device_v1::Event::Finished => {
                state.clipboard.cancelled = true;
            }
            _ => {}
        }
    }

    event_created_child!(State, ZwlrDataControlDeviceV1, [
        zwlr_data_control_device_v1::EVT_DATA_OFFER_OPCODE => (ZwlrDataControlOfferV1, ()),
    ]);
}

impl Dispatch<ZwlrDataControlSourceV1, ()> for State {
    fn event(
        state: &mut Self,
        _: &ZwlrDataControlSourceV1,
        event: zwlr_data_control_source_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            zwlr_data_control_source_v1::Event::Send { fd, .. } => {
                let mut file = std::fs::File::from(fd);
                let _ = file.write_all(&state.clipboard.outbound);
                state.clipboard.served = true;
            }
            zwlr_data_control_source_v1::Event::Cancelled => {
                state.clipboard.cancelled = true;
            }
            _ => {}
        }
    }
}

fn create_virtual_keyboard(
    globals: &GlobalList,
    seat: &wl_seat::WlSeat,
    q: &QueueHandle<State>,
) -> Option<ZwpVirtualKeyboardV1> {
    let manager = globals.bind::<ZwpVirtualKeyboardManagerV1, _, _>(q, 1..=1, ()).ok()?;
    let vkbd = manager.create_virtual_keyboard(seat, q, ());
    manager.destroy();
    let mut file = tempfile::tempfile().ok()?;
    let bytes = XKB_KEYMAP_US.as_bytes();
    file.write_all(bytes).ok()?;
    file.seek(SeekFrom::Start(0)).ok()?;
    // WL_KEYBOARD_KEYMAP_FORMAT_XKB_V1 = 1
    vkbd.keymap(1, file.as_fd(), bytes.len() as u32);
    Some(vkbd)
}

fn read_offer_utf8(
    conn: &Connection,
    offer: &ZwlrDataControlOfferV1,
    mime: String,
) -> Option<Vec<u8>> {
    let mut fds = [-1i32; 2];
    // SAFETY: `fds` is a valid 2-element stack array for `pipe2`.
    if unsafe { libc::pipe2(fds.as_mut_ptr(), libc::O_CLOEXEC | libc::O_NONBLOCK) } != 0 {
        return None;
    }
    // SAFETY: `pipe2` succeeded and returned two owned descriptors.
    let read_fd = unsafe { OwnedFd::from_raw_fd(fds[0]) };
    // SAFETY: `pipe2` succeeded and returned two owned descriptors.
    let write_fd = unsafe { OwnedFd::from_raw_fd(fds[1]) };
    offer.receive(mime, write_fd.as_fd());
    drop(write_fd);
    let _ = conn.flush();

    let mut out = Vec::new();
    let mut file = std::fs::File::from(read_fd);
    let mut chunk = [0u8; 4096];
    let deadline = Instant::now() + Duration::from_millis(120);
    while Instant::now() < deadline && out.len() < MAX_CLIPBOARD_RESTORE_BYTES {
        let mut pfd = libc::pollfd {
            fd: file.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        let rem = deadline.saturating_duration_since(Instant::now()).as_millis() as i32;
        // SAFETY: `pfd` points to a single valid `pollfd` on the stack.
        let rc = unsafe { libc::poll(&mut pfd, 1, rem.max(1)) };
        if rc <= 0 {
            break;
        }
        match file.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => {
                let take = n.min(MAX_CLIPBOARD_RESTORE_BYTES - out.len());
                out.extend_from_slice(&chunk[..take]);
            }
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => continue,
            Err(_) => break,
        }
    }
    Some(out)
}

fn pump_clipboard_events(
    conn: &Connection,
    queue: &mut EventQueue<State>,
    state: &mut State,
    budget: Duration,
) {
    let deadline = Instant::now() + budget;
    while Instant::now() < deadline && !state.clipboard.served && !state.clipboard.cancelled {
        let _ = queue.dispatch_pending(state);
        if state.clipboard.served || state.clipboard.cancelled {
            break;
        }
        let _ = queue.flush();
        let Some(guard) = queue.prepare_read() else { continue };
        let mut pfd = libc::pollfd {
            fd: conn.as_fd().as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        let rem = deadline.saturating_duration_since(Instant::now()).as_millis() as i32;
        // SAFETY: `pfd` points to a single valid `pollfd` on the stack.
        let rc = unsafe { libc::poll(&mut pfd, 1, rem.max(1)) };
        if rc > 0 && pfd.revents & libc::POLLIN != 0 {
            let _ = guard.read();
        } else {
            drop(guard);
            if rc == 0 {
                break;
            }
        }
    }
    let _ = queue.dispatch_pending(state);
}

/// Inject fallback text directly via live Wayland `zwp_virtual_keyboard_v1`
/// (ASCII/control) or `zwlr_data_control_v1` clipboard-set + `Ctrl+V` +
/// prior-clipboard restore (CJK/UTF-8), verifying `Guard::unchanged()` atomically
/// immediately before sending any keystrokes.
pub(super) fn commit_fallback(
    conn: &Connection,
    queue: &mut EventQueue<State>,
    globals: &GlobalList,
    seat: Option<&wl_seat::WlSeat>,
    state: &mut State,
    target: Option<&Guard>,
    text: String,
) -> bool {
    let Some(plan) = plan_fallback_injection(&text) else {
        return false;
    };
    let Some(seat) = seat else {
        return false;
    };
    if !target.is_some_and(Guard::unchanged) {
        return false;
    }
    let q = queue.handle();
    let Some(vkbd) = create_virtual_keyboard(globals, seat, &q) else {
        return false;
    };
    let _ = queue.roundtrip(state);

    let ok = match plan {
        FallbackInjectionPlan::VirtualKeys(keys) => {
            if !target.is_some_and(Guard::unchanged) {
                false
            } else {
                let mut time_ms: u32 = 1;
                for (keycode, shift) in keys {
                    if shift {
                        vkbd.modifiers(MOD_SHIFT, 0, 0, 0);
                    }
                    vkbd.key(time_ms, keycode, 1);
                    time_ms = time_ms.wrapping_add(4);
                    vkbd.key(time_ms, keycode, 0);
                    time_ms = time_ms.wrapping_add(4);
                    if shift {
                        vkbd.modifiers(0, 0, 0, 0);
                    }
                }
                let _ = conn.flush();
                let _ = queue.roundtrip(state);
                true
            }
        }
        FallbackInjectionPlan::ClipboardPaste => {
            let Ok(dc_mgr) = globals.bind::<ZwlrDataControlManagerV1, _, _>(&q, 1..=2, ()) else {
                vkbd.destroy();
                return false;
            };
            state.clipboard.reset();
            let device = dc_mgr.get_data_device(seat, &q, ());
            let _ = queue.roundtrip(state);

            // Snapshot prior UTF-8 clipboard so we can restore it after Ctrl+V.
            let prior = state
                .clipboard
                .selection
                .clone()
                .and_then(|offer| {
                    let mime = state.clipboard.preferred_text_mime(&offer)?;
                    read_offer_utf8(conn, &offer, mime)
                });

            let source = dc_mgr.create_data_source(&q, ());
            source.offer("text/plain;charset=utf-8".into());
            source.offer("UTF8_STRING".into());
            source.offer("text/plain".into());
            state.clipboard.outbound = text.into_bytes();
            state.clipboard.served = false;
            state.clipboard.cancelled = false;
            device.set_selection(Some(&source));
            let _ = queue.roundtrip(state);

            let sent = if target.is_some_and(Guard::unchanged) {
                vkbd.modifiers(MOD_CTRL, 0, 0, 0);
                vkbd.key(1, EVDEV_KEY_V, 1);
                vkbd.key(8, EVDEV_KEY_V, 0);
                vkbd.modifiers(0, 0, 0, 0);
                let _ = conn.flush();
                pump_clipboard_events(conn, queue, state, Duration::from_millis(160));
                true
            } else {
                false
            };

            // Restore prior clipboard if one existed.
            if let Some(prev_bytes) = prior {
                let restore = dc_mgr.create_data_source(&q, ());
                restore.offer("text/plain;charset=utf-8".into());
                restore.offer("UTF8_STRING".into());
                restore.offer("text/plain".into());
                state.clipboard.outbound = prev_bytes;
                state.clipboard.served = false;
                state.clipboard.cancelled = false;
                device.set_selection(Some(&restore));
                let _ = queue.roundtrip(state);
                pump_clipboard_events(conn, queue, state, Duration::from_millis(60));
                restore.destroy();
            }
            source.destroy();
            device.destroy();
            dc_mgr.destroy();
            state.clipboard.reset();
            sent
        }
    };

    vkbd.destroy();
    let _ = conn.flush();
    ok
}
impl Dispatch<ZwpInputMethodV2, ()> for State {
    fn event(
        s: &mut State,
        _: &ZwpInputMethodV2,
        event: zwp_input_method_v2::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let Some(session) = s.text.as_mut() else { return };
        let before = session.state;
        use zwp_input_method_v2::Event::*;
        match event {
            Activate => session.activate(),
            Deactivate => session.revoke(Status::Lost),
            Unavailable => session.revoke(Status::Busy),
            ContentType { hint, purpose } => session.content_type(hint, purpose),
            Done => session.done(),
            // Discard any surrounding text. It does not belong to the
            // keyboard editor, and is never forwarded into the frontend.
            SurroundingText { .. } | TextChangeCause { .. } => session.expecting_done = true,
            _ => {}
        }
        let after = session.state;
        if before != after {
            s.send(Message::Text(after));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn a_single_active_field_and_complete_safe_utf8_are_required() {
        let mut s = Session::default();
        s.activate();
        assert!(!s.can_send("字"));
        s.done();
        assert_eq!(s.serial, 1);
        assert!(s.can_send("你好"));
        for bad in ["", "bad\0name", "\n", "\t"] {
            assert!(!s.can_send(bad));
        }
        assert!(!s.can_send(&"字".repeat(1334)));
        s.content_type(WEnum::Value(ContentHint::empty()), WEnum::Value(ContentPurpose::Name));
        assert!(!s.can_send("名"));
        s.done();
        assert!(s.can_send("名"));
        s.revoke(Status::Lost);
        s.activate();
        s.done();
        assert!(!s.can_send("名"));
    }
    #[test]
    fn sensitive_or_replaced_fields_never_become_an_input_sink() {
        for (hint, purpose) in [
            (ContentHint::HiddenText, ContentPurpose::Normal),
            (ContentHint::SensitiveData, ContentPurpose::Name),
            (ContentHint::empty(), ContentPurpose::Password),
            (ContentHint::empty(), ContentPurpose::Pin),
            (ContentHint::empty(), ContentPurpose::Terminal),
        ] {
            let mut s = Session::default();
            s.activate();
            s.content_type(WEnum::Value(hint), WEnum::Value(purpose));
            s.done();
            assert_eq!(s.state, Status::Protected);
            assert!(!s.can_send("X"));
        }
        let mut s = Session::default();
        s.activate();
        s.done();
        s.activate();
        s.done();
        assert_eq!(s.state, Status::Lost);
    }

    #[test]
    fn fallback_injection_plan_routes_ascii_to_virtual_keys_and_cjk_to_clipboard_paste() {
        assert_eq!(plan_fallback_injection(""), None);
        assert_eq!(plan_fallback_injection("bad\0nul"), None);
        assert_eq!(
            plan_fallback_injection("Ab!"),
            Some(FallbackInjectionPlan::VirtualKeys(vec![(30, true), (48, false), (2, true)]))
        );
        assert_eq!(
            plan_fallback_injection("你好游戏"),
            Some(FallbackInjectionPlan::ClipboardPaste)
        );
        assert_eq!(
            plan_fallback_injection("Player 你好"),
            Some(FallbackInjectionPlan::ClipboardPaste)
        );
    }
}
