//! Big Picture native "Activate a Product on Steam" (CD-Key) modal.
//!
//! Safety invariants:
//! - `B` / `Esc` closes the on-screen keyboard first, or cancels the modal cleanly
//!   with ZERO `client::Command::ActivateKey` sent.
//! - On-screen keyboard Submit closes the OSK and moves focus to `Activate`
//!   (never auto-submits a CD key).
//! - Invalid drafts, input handoff frames, offline/demo sessions and outstanding requests cannot submit.
//! - Opening-frame guard (`frame > opened_frame`) prevents a stale `A`/`Enter`
//!   press from immediately submitting on the frame the modal opens.
//! - Account switches, `enter()`, `leave()`, and explicit `close()` wipe the draft.
//! - Uses `SteamModalPalette` under `ActiveSkin::SteamGameMode` and Aurora's
//!   theme tokens under `ActiveSkin::AuroraDefault`.

use super::{
    BigPicture, Dir, Frame, Press, handoff,
    nav_sound::{self, Cue},
    osk, paint,
    steam_skin::SpPalette,
    steam_skin_modals::SteamModalPalette,
    steam_ui::modals::zoo,
};
use egui::{Align2, Color32, Id, Rect, Sense, Stroke, StrokeKind, Ui, pos2, vec2};
use i18n::t;
use model::SteamId;
use ui::{icons, widgets as w};

/// Minimum trimmed character length before a product key may be submitted.
pub(crate) const MIN_KEY_LEN: usize = 5;

// A local syntax check only: the service, not the UI, determines entitlement.
// Do not assume a fixed number or width of groups (retail formats vary).
pub(crate) fn valid_key_draft(raw: &str) -> bool {
    let key = raw.trim();
    key.bytes().filter(u8::is_ascii_alphanumeric).count() >= MIN_KEY_LEN
        && key.split('-').all(|group| !group.is_empty() && group.bytes().all(|b| b.is_ascii_alphanumeric()))
}

/// Interpret only the service's stable key-error messages. Any other
/// transport or protocol text is unconfirmed and must not be shown verbatim
/// (or treated as permission to submit the same key again).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ActivationRejection {
    InvalidKey,
    Owned,
    Region,
    Used,
    MissingBase,
    RateLimited,
    ConflictingEntitlement,
    Unconfirmed,
}

impl ActivationRejection {
    pub(crate) fn from_receipt(error: &str) -> Self {
        match error {
            "That key isn't valid" => Self::InvalidKey,
            "You already own this product" => Self::Owned,
            "This product isn't available in your region" => Self::Region,
            "That key has already been used" => Self::Used,
            "This needs a game you don't own (for example, the base game)" => Self::MissingBase,
            "Too many attempts. Try again in an hour" => Self::RateLimited,
            "You own something that prevents this activation" => Self::ConflictingEntitlement,
            _ => Self::Unconfirmed,
        }
    }

    pub(crate) fn label(self) -> String {
        match self {
            Self::InvalidKey => t!("That key isn't valid"),
            Self::Owned => t!("You already own this product"),
            Self::Region => t!("This product isn't available in your region"),
            Self::Used => t!("That key has already been used"),
            Self::MissingBase => t!("This needs a game you don't own (for example, the base game)"),
            Self::RateLimited => t!("Too many attempts. Try again in an hour"),
            Self::ConflictingEntitlement => t!("You own something that prevents this activation"),
            Self::Unconfirmed => t!("Not confirmed"),
        }.to_string()
    }
}

pub(crate) fn activation_result_editable(result: Option<&Result<Vec<String>, String>>) -> bool {
    match result {
        None => true,
        Some(Err(error)) => ActivationRejection::from_receipt(error) == ActivationRejection::InvalidKey,
        Some(Ok(_)) => false,
    }
}

pub(crate) fn local_key_hint(raw: &str) -> Option<String> {
    let key = raw.trim();
    if key.is_empty() || valid_key_draft(key) { return None; }
    if key.split('-').all(|group| !group.is_empty() && group.bytes().all(|b| b.is_ascii_alphanumeric())) {
        Some(t!("Enter at least 5 characters.").to_string())
    } else {
        Some(format!("{}  (A–Z, 0–9, -)", t!("That key isn't valid")))
    }
}

/// Focusable control inside the Activate Product modal.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ModalControl {
    KeyField,
    Activate,
    Cancel,
}

/// Action returned by processing a single controller/keyboard press.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum ModalOutcome {
    None,
    Close,
    OpenOsk,
    Submit,
}

/// Active state for one open "Activate a product on Steam" modal session.
#[derive(Clone, Debug)]
struct Session {
    owner: SteamId,
    key: String,
    busy: bool,
    result: Option<Result<Vec<String>, String>>,
    focused: ModalControl,
    osk_open: bool,
    gap7_deferred_osk: bool,
    gap7_entry: bool,
    opened_frame: u64,
    return_focus: Option<Id>,
    back_frame: Option<u64>,
    submit_frame: Option<u64>,
    field_enter_frame: Option<u64>,
    connection: ActivationConnection,
}

// A disconnected event may arrive before the frame's link snapshot changes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ActivationConnection {
    Ready,
    AwaitOffline,
    SawOffline,
}

impl ActivationConnection {
    fn disconnect(&mut self) {
        if *self == Self::Ready { *self = Self::AwaitOffline; }
    }

    fn observe(&mut self, online: bool) -> bool {
        if !online { *self = Self::SawOffline; }
        else if *self == Self::SawOffline { *self = Self::Ready; }
        online && *self == Self::Ready
    }
}

impl Session {
    fn new(owner: SteamId, frame: u64) -> Self {
        Self {
            owner,
            key: String::new(),
            busy: false,
            result: None,
            focused: ModalControl::KeyField,
            osk_open: false,
            gap7_deferred_osk: false,
            gap7_entry: false,
            opened_frame: frame,
            return_focus: None,
            back_frame: None,
            submit_frame: None,
            field_enter_frame: None,
            connection: ActivationConnection::Ready,
        }
    }

    fn armed(&self, frame: u64) -> bool {
        frame > self.opened_frame
    }

    fn can_submit(&self, online: bool, demo: bool, frame: u64) -> bool {
        self.owner != 0
            && !self.busy
            && !self.osk_open
            && self.connection == ActivationConnection::Ready
            && self.submit_frame != Some(frame)
            && self.back_frame != Some(frame)
            && self.result.is_none()
            && self.field_enter_frame != Some(frame)
            && valid_key_draft(&self.key)
            && online
            && !demo
            && self.armed(frame)
    }

    fn can_edit_key(&self) -> bool {
        !self.busy && activation_result_editable(self.result.as_ref())
    }

    fn can_retry_entry(&self) -> bool {
        self.gap7_entry && self.can_edit_key() && self.result.is_some()
    }

    // Retry always means "edit"; it must never silently resubmit the old key.
    fn retry_entry(&mut self) -> bool {
        if !self.can_retry_entry() { return false }
        // Leave the rejection in place until a real draft edit. Merely
        // opening and closing the keyboard must not re-arm the rejected key.
        self.focused = ModalControl::KeyField;
        self.osk_open = true;
        true
    }

    fn move_focus(&mut self, dir: Dir) {
        if !self.can_edit_key() {
            self.focused = ModalControl::Cancel;
            return;
        }
        self.focused = match (self.focused, dir) {
            (ModalControl::KeyField, Dir::Down) => ModalControl::Activate,
            (ModalControl::Activate | ModalControl::Cancel, Dir::Up) => ModalControl::KeyField,
            (ModalControl::Activate, Dir::Right) => ModalControl::Cancel,
            (ModalControl::Cancel, Dir::Left) => ModalControl::Activate,
            (cur, _) => cur,
        };
    }

    fn handle_press(
        &mut self,
        press: Press,
        from_keys: bool,
        online: bool,
        demo: bool,
        frame: u64,
    ) -> ModalOutcome {
        match press {
            Press::B => ModalOutcome::Close,
            Press::Move(dir) => {
                self.move_focus(dir);
                ModalOutcome::None
            }
            Press::ToggleOsk => {
                if self.can_edit_key() {
                    self.focused = ModalControl::KeyField;
                    self.osk_open = true;
                    ModalOutcome::OpenOsk
                } else {
                    ModalOutcome::None
                }
            }
            Press::A => {
                if !self.armed(frame) {
                    return ModalOutcome::None;
                }
                match self.focused {
                    ModalControl::KeyField => {
                        if !self.can_edit_key() {
                            ModalOutcome::None
                        } else if from_keys {
                            // Physical Enter on the input moves focus to Activate; never auto-submits.
                            self.field_enter_frame = Some(frame);
                            self.focused = ModalControl::Activate;
                            ModalOutcome::None
                        } else {
                            self.osk_open = true;
                            ModalOutcome::OpenOsk
                        }
                    }
                    ModalControl::Activate => {
                        if online && !demo && self.retry_entry() { return ModalOutcome::OpenOsk; }
                        if self.can_submit(online, demo, frame) {
                            ModalOutcome::Submit
                        } else {
                            ModalOutcome::None
                        }
                    }
                    ModalControl::Cancel => ModalOutcome::Close,
                }
            }
            _ => ModalOutcome::None,
        }
    }
}

/// Controller for Big Picture's native "Activate a product on Steam" modal.
#[derive(Default)]
pub(crate) struct ActivateProductModal {
    session: Option<Session>,
    // KeyActivated has no request ID. Closing the editor cannot cancel an
    // already-dispatched command or let its response unlock a second submission.
    outstanding: bool,
}

impl ActivateProductModal {
    pub(crate) fn is_open(&self) -> bool {
        self.session.is_some()
    }

    pub(crate) fn is_busy(&self) -> bool {
        self.session.is_some() && self.outstanding
    }

    pub(crate) fn osk_open(&self) -> bool {
        self.session.as_ref().is_some_and(|s| s.osk_open && !s.busy)
    }

    pub(crate) fn field_focused(&self) -> bool {
        self.session
            .as_ref()
            .is_some_and(|s| s.focused == ModalControl::KeyField)
    }

    pub(crate) fn is_activated(&self) -> bool {
        self.session
            .as_ref()
            .is_some_and(|s| matches!(s.result, Some(Ok(_))))
    }

    /// Open a fresh product-key activation session for `owner` on `frame`.
    pub(crate) fn open(&mut self, owner: SteamId, frame: u64) {
        self.close(); // A replacement must wipe the old editor just like a Back action.
        let mut session = Session::new(owner, frame);
        if self.outstanding { session.focused = ModalControl::Cancel; }
        self.session = Some(session);
    }

    /// Close the modal and wipe any draft key / result state.
    pub(crate) fn close(&mut self) {
        if let Some(mut s) = self.session.take() {
            crate::login::wipe_secret(&mut s.key);
        }
    }

    /// Native input maps both physical Escape and gamepad B to Back. A cancel in the
    /// same batch wins over Enter/A and over the deferred opening of the keyboard.
    fn close_on_back(&mut self, presses: &[(Press, bool)], native_escape: bool, frame: u64) -> bool {
        let Some(s) = self.session.as_mut() else { return false };
        if s.back_frame == Some(frame) { return true; }
        if !native_escape && !presses.iter().any(|(press, _)| *press == Press::B) { return false; }
        s.back_frame = Some(frame);
        s.gap7_deferred_osk = false;
        if !self.close_osk() { self.close(); }
        true
    }

    pub(super) fn defer_gap7_osk(&mut self) {
        if let Some(s) = self.session.as_mut() { s.gap7_entry = true; s.gap7_deferred_osk = true; }
    }

    fn open_deferred_osk(&mut self, frame: u64) -> bool {
        // Do not consume a new visit entry while an older command owns the lock.
        if self.outstanding { return false; }
        let Some(s) = self.session.as_mut() else { return false };
        if !s.gap7_deferred_osk || !s.armed(frame) { return false }
        s.gap7_deferred_osk = false;
        self.open_osk()
    }

    pub(crate) fn open_osk(&mut self) -> bool {
        if self.outstanding { return false; }
        let Some(s) = self.session.as_mut() else {
            return false;
        };
        if !s.can_edit_key() {
            return false;
        }
        s.focused = ModalControl::KeyField;
        s.osk_open = true;
        true
    }

    pub(crate) fn close_osk(&mut self) -> bool {
        let Some(s) = self.session.as_mut() else {
            return false;
        };
        if !s.osk_open {
            return false;
        }
        s.osk_open = false;
        s.focused = ModalControl::KeyField;
        true
    }

    /// Handle OSK Submit: close the keyboard and focus `Activate` without auto-submitting.
    pub(crate) fn on_osk_submit(&mut self) {
        if let Some(s) = self.session.as_mut().filter(|s| s.can_edit_key()) {
            s.osk_open = false;
            s.focused = ModalControl::Activate;
        }
    }

    /// Clear a correctable rejection only after a real draft edit.
    pub(crate) fn on_key_edited(&mut self) {
        if let Some(s) = self.session.as_mut().filter(|s| s.can_edit_key()) {
            s.result = None;
        }
    }

    /// Mutable access to the key draft while open and not currently activating.
    pub(crate) fn key_mut(&mut self) -> Option<&mut String> {
        if self.outstanding { return None; }
        let s = self.session.as_mut()?;
        s.can_edit_key().then_some(&mut s.key)
    }

    /// Observe `client::Event::KeyActivated`.
    pub(crate) fn on_key_activated(&mut self, result: &Result<Vec<String>, String>) {
        if !std::mem::take(&mut self.outstanding) { return; }
        if let Some(s) = self.session.as_mut() {
            if !s.busy {
                // The dismissed request only unlocks this fresh visit. Restore
                // the entry focus without displaying anything from the old visit.
                s.focused = ModalControl::KeyField;
                return;
            }
            s.busy = false;
            s.result = Some(result.clone());
            if !s.can_edit_key() {
                crate::login::wipe_secret(&mut s.key);
                s.osk_open = false;
                s.focused = ModalControl::Cancel;
            } else if s.gap7_entry {
                s.focused = ModalControl::Activate; // the explicit editor action
            } else {
                s.focused = ModalControl::KeyField;
            }
        }
    }

    /// Handle connection loss or account/session change.
    pub(crate) fn on_disconnect_or_account_change(&mut self, account_changed: bool) {
        if account_changed {
            self.close();
            self.outstanding = false;
        } else if let Some(s) = self.session.as_mut() {
            s.connection.disconnect();
        }
        // Link loss alone is not a failed activation receipt. Keep an issued
        // request locked until its result or an actual login/account boundary.
    }

    /// Whether `Activate` is currently enabled and ready to submit.
    pub(crate) fn can_submit(&self, online: bool, demo: bool, frame: u64) -> bool {
        !self.outstanding && self.session
            .as_ref()
            .is_some_and(|s| s.can_submit(online, demo, frame))
    }

    /// Submit a key if allowed, marking the session busy and sending `Command::ActivateKey`.
    pub(crate) fn submit_with(
        &mut self,
        client: &client::Client,
        online: bool,
        demo: bool,
        frame: u64,
    ) -> bool {
        if self.outstanding { return false; }
        let Some(s) = self.session.as_mut() else {
            return false;
        };
        if !s.can_submit(online, demo, frame) {
            return false;
        }
        let key = s.key.trim().to_string();
        self.outstanding = true;
        s.busy = true;
        s.submit_frame = Some(frame);
        s.focused = ModalControl::Cancel;
        s.osk_open = false;
        s.result = None;
        client.send(client::Command::ActivateKey { key });
        true
    }

    fn handle_press(
        &mut self,
        press: Press,
        from_keys: bool,
        online: bool,
        demo: bool,
        frame: u64,
    ) -> ModalOutcome {
        let Some(s) = self.session.as_mut() else {
            return ModalOutcome::None;
        };
        if self.outstanding {
            // Dismiss only the modal, not the request being processed by Steam.
            return match press {
                Press::B => ModalOutcome::Close,
                Press::Move(_) => { s.focused = ModalControl::Cancel; ModalOutcome::None }
                Press::A if s.armed(frame) && s.focused == ModalControl::Cancel => ModalOutcome::Close,
                _ => ModalOutcome::None,
            };
        }
        s.handle_press(press, from_keys, online, demo, frame)
    }
}

pub(crate) fn key_field_id() -> Id {
    Id::unique("bp-activate-product-key")
}

fn activate_btn_id() -> Id {
    Id::unique("bp-activate-product-submit")
}

fn cancel_btn_id() -> Id {
    Id::unique("bp-activate-product-cancel")
}

fn sync_keyboard_layer(bp: &mut BigPicture) {
    use super::focus_arbitrator::{FocusEvent, ForegroundLayer};
    match (bp.activate_product.osk_open(), bp.focus_arbitrator.active_layer()) {
        (true, ForegroundLayer::ModalDialog) => { bp.apply_focus_event(FocusEvent::OpenOsk); }
        (false, ForegroundLayer::OnScreenKeyboard) => { bp.apply_focus_event(FocusEvent::CloseTopOverlay); }
        _ => {}
    }
}

fn finish_modal(bp: &mut BigPicture, focus: Option<Id>) {
    bp.activate_product.close();
    bp.osk.reset_focus();
    if let Some(id) = focus {
        bp.focus.current = Some(id);
        bp.focus.by_pointer = false;
        bp.focus.moved = true;
        bp.preferred = Some(id);
    }
    sync_keyboard_layer(bp);
    if bp.focus_arbitrator.active_layer() == super::focus_arbitrator::ForegroundLayer::ModalDialog {
        bp.apply_focus_event(super::focus_arbitrator::FocusEvent::CloseTopOverlay);
    }
}

/// Draw the Big Picture "Activate a product on Steam" modal overlay and handle
/// gamepad, keyboard, and pointer interactions.
pub(crate) fn show(
    bp: &mut BigPicture,
    ui: &mut Ui,
    f: &mut Frame,
    screen: Rect,
    presses: &[(Press, bool)],
) {
    if !bp.activate_product.is_open() {
        return;
    }
    sync_keyboard_layer(bp);
    let session = bp.activate_product.session.as_mut().expect("checked open");
    let owner = session.owner;
    if session.return_focus.is_none() { session.return_focus = bp.focus.current.or(bp.preferred); }
    let return_focus = session.return_focus;
    if f.app.state.steam_id != owner {
        // Never restore an account-specific focus id in a different account.
        bp.focus.current = None;
        bp.preferred = None;
        finish_modal(bp, None);
        f.actions.push(extensions::Action::Toast(t!("Product key entry closed because the account changed.").into()));
        return;
    }

    let frame = ui.ctx().cumulative_frame_nr();
    let live = owner != 0 && f.app.state.online() && f.app.state.phase == client::state::Phase::LoggedIn;
    let online = bp.activate_product.session.as_mut().is_some_and(|s| s.connection.observe(live));
    let demo = f.app.demo;
    let window_visible = handoff::focused(ui.ctx()) && ui.is_enabled()
        && !bp.launch_dialog && !f.app.exiting;
    let window_focused = window_visible && ui.ctx().current_pass_index() == 0;
    let nav_sounds = bp.nav_sound_policy(f.app);

    let native_escape = window_focused && ui.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Escape));
    if window_focused && bp.activate_product.close_on_back(presses, native_escape, frame) {
        if bp.activate_product.is_open() {
            bp.osk.reset_focus();
            sync_keyboard_layer(bp);
        } else {
            finish_modal(bp, return_focus);
        }
        nav_sound::play_with_policy(Cue::Back, nav_sounds);
        ui.ctx().request_repaint();
        return;
    }
    if window_focused && bp.activate_product.open_deferred_osk(frame) { bp.osk.reset_focus(); }
    let reference = super::settings::gap7_unit(bp, ui.ctx(), f);
    let mut outcome = ModalOutcome::None;
    // Steam D01 affirmative input is local to this frame, never queued.
    // Cancel/Back and navigation retain their existing paths.
    let mut controller_positive = None;
    if window_focused && !bp.activate_product.osk_open() {
        let initial_control = bp.activate_product.session.as_ref().map(|s| s.focused);
        for &(press, from_keys) in presses {
            let before = bp.activate_product.session.as_ref().map(|s| s.focused);
            if f.is_steam_skin() && press == Press::A
                && before.is_some_and(|control| control != ModalControl::Cancel) {
                if before == initial_control {
                    controller_positive = before.map(|control| (control, from_keys));
                }
                // A navigation-and-confirm batch must not target an as yet
                // unreviewed controller focus position.
                break;
            }
            let next = bp
                .activate_product
                .handle_press(press, from_keys, online, demo, frame);
            let after = bp.activate_product.session.as_ref().map(|s| s.focused);
            if matches!(press, Press::Move(_)) && before != after {
                nav_sound::play_with_policy(Cue::FocusMove, nav_sounds);
            }
            if next != ModalOutcome::None {
                outcome = next;
                break;
            }
        }
    }

    let mut controller_submit = outcome == ModalOutcome::Submit;
    match outcome {
        ModalOutcome::Close => {
            finish_modal(bp, return_focus);
            nav_sound::play_with_policy(Cue::Back, nav_sounds);
            ui.ctx().request_repaint();
            return;
        }
        ModalOutcome::OpenOsk => {
            bp.osk.reset_focus();
            nav_sound::play_with_policy(Cue::Confirm, nav_sounds);
            ui.ctx().request_repaint();
        }
        // Resolve only after checking pointer Cancel below. Never race a simultaneous close.
        ModalOutcome::Submit | ModalOutcome::None => {}
    }

    let Some(session) = bp.activate_product.session.as_ref() else {
        return;
    };
    let armed = session.armed(frame) && window_focused;
    if !session.armed(frame) {
        ui.ctx().request_repaint();
    }
    let can_submit = bp.activate_product.can_submit(online, demo, frame);
    let retry = online && !demo && session.can_retry_entry();
    let busy = bp.activate_product.is_busy();
    let editable = !busy && session.can_edit_key();
    let osk_is_open = session.osk_open && !busy;
    let focused = session.focused;
    let key_text = session.key.clone();
    let result_clone = session.result.clone();
    let is_activated = matches!(result_clone, Some(Ok(_)));

    let s = f.s;
    let t = &f.t;
    let steam_skin = f.is_steam_skin();
    let palette = SteamModalPalette::steam_deck();

    // Use the real free aperture. A minimum card estimate must never put
    // controls back underneath the docked keyboard.
    let osk_h = if osk_is_open { osk::overlay_height(screen, s, &bp.osk) } else { 0.0 };
    let bounds = screen.intersect(ui.clip_rect()).intersect(ui.ctx().content_rect());
    let avail_rect = Rect::from_min_max(
        bounds.min,
        pos2(bounds.right(), bounds.bottom().min(screen.bottom() - osk_h).max(bounds.top())),
    );
    if !avail_rect.is_positive() {
        return;
    }
    let compact = reference.filter(|&u| osk_is_open && avail_rect.height() >= 530.0*u
        && result_clone.is_none() && online && !demo && !busy);
    let card_w = if steam_skin {
        super::steam_ui::modals::confirm_card_width(avail_rect, s)
    } else {
        (avail_rect.width() - 2.0 * f.pad).max(320.0 * s).min(720.0 * s)
    }.min(avail_rect.width());
    let nominal_pad = compact.map_or(28.0*s, |u| 54.0*u);
    let pad_x = nominal_pad.min(card_w * 0.19);
    let inner_w = card_w - 2.0 * pad_x;
    let btn_gap = compact.map_or(14.0*s, |u| 53.0*u).min(inner_w * 0.12);
    let btn_w = (inner_w - btn_gap) * 0.5;
    let text_pct = super::steam_ui::settings_paint::native_text_scale_pct(ui.ctx());
    let ts = s * super::steam_ui::settings_paint::text_scale_factor(text_pct);
    let accent = if steam_skin { SpPalette::BLUE_8 } else { t.accent };
    let header_fg = if steam_skin { SpPalette::HIGH_EMPHASIS } else { t.text };
    let body_fg = if steam_skin { SpPalette::FIELD_LABEL } else { t.text_dim };
    let error_fg = if steam_skin { SpPalette::DESTRUCTIVE_RED } else { t.danger };
    let success_fg = if steam_skin { SpPalette::PLAY_GREEN } else { t.play };
    let title = if compact.is_some() { t!("Enter your product code") }
        else if retry { t!("Product activation failed") }
        else { t!("Activate a product on Steam") };
    let subtitle = compact.is_none().then(|| t!("Enter a product key from a retail box, a bundle or a gift email."));
    let mut status = Vec::new();
    let spinner = busy && online && !demo;
    if let Some(Ok(items)) = &result_clone {
        status.push((format!("{}  {}", icons::CHECK, t!("Activated!")), w::font_semibold(16.5 * ts), success_fg, 0.0, 28.0 * s));
        for item in items {
            status.push((format!("•  {item}"), w::font(15.0 * ts), header_fg, 12.0 * s, 22.0 * s));
        }
    } else if let Some(Err(err)) = &result_clone {
        let rejection = ActivationRejection::from_receipt(err);
        let color = if rejection == ActivationRejection::Unconfirmed { body_fg } else { error_fg };
        status.push((format!("{}  {}", icons::WARNING, rejection.label()), w::font_medium(15.5 * ts), color, 0.0, 44.0 * s));
    } else if busy {
        let message = if spinner { t!("Activating…") } else { t!("Not confirmed") };
        status.push((message.to_string(), w::font_medium(16.0 * ts), accent,
            if spinner { 30.0 * s } else { 0.0 }, 30.0 * s));
    } else if let Some(reason) = local_key_hint(&key_text) {
        status.push((reason, w::font(15.0 * ts), body_fg, 0.0, 28.0 * s));
    }
    // Connection availability is a separate fact from any issued receipt.
    if demo || !online {
        let unavailable = if demo { t!("Product key activation is unavailable in Demo mode.") }
            else { t!("Offline — connect to Steam to activate a product key.") };
        status.push((format!("{}  {}", icons::WARNING, unavailable), w::font_medium(15.5 * ts),
            error_fg, 0.0, 30.0 * s));
    }
    let title_x = if compact.is_some() { 0.0 } else { (42.0 * s).min(inner_w * 0.18) };
    let body = ActivationBody::measure(
        ui.painter(), &title, subtitle.as_deref(), status, inner_w, title_x, s, ts,
        steam_skin, compact, header_fg, body_fg,
    );
    let act_label = if retry { t!("Retry") } else if busy { t!("Activating…") } else { t!("Activate") };
    let cancel_label = if !busy && !editable { t!("Close") } else { t!("Cancel") };
    let button_base = compact.map_or(
        if steam_skin { zoo::BUTTON_HEIGHT_CSS * s } else { 52.0 * s },
        |u| 76.0*u,
    );
    let btn_h = if text_pct == 100 { button_base } else {
        activation_button_height(ui.painter(), [&act_label, &cancel_label], btn_w, s, ts, button_base)
    }.max(paint::MIN_HIT_TARGET_PX);
    let geometry = ActivationGeometry::new(avail_rect, card_w, nominal_pad, btn_h, body.height, s, compact);
    let card = geometry.card;
    let card_r = paint::radius(18.0 * s);
    let mut card = card;
    let _entrance;
    let mut d01_ready = !steam_skin;
    let modal_active = window_visible && !osk_is_open && bp.menu.is_none() && bp.quick_access.is_none();

    // Full-screen scrim + card surface.
    let dismissed_outside = if steam_skin {
        // Include reviewed geometry and affordance state, not the private key.
        let visit = Id::new(("activate", owner, session.opened_frame)).with((
            card.left().to_bits(), card.top().to_bits(), card.width().to_bits(),
            card.height().to_bits(), (btn_h.to_bits(), body.height.to_bits(), text_pct),
            can_submit, retry, busy, online, osk_is_open, is_activated,
        ));
        let (shown,chrome,entrance)=zoo::paint_d01_entrance_gated(ui,screen,card,s,
            modal_active,visit,true,1.0);
        card=shown;
        d01_ready=entrance.confirmation_allowed();
        _entrance=entrance;
        chrome.dismissed_outside
    } else {
        let p = ui.painter();
        p.rect_filled(screen, 0.0, Color32::from_black_alpha(204));
        paint::shadow(p, card, 18.0 * s, s, 0.55, Color32::BLACK);
        p.rect_filled(card, card_r, t.raised);
        p.rect_stroke(card, card_r, Stroke::new(1.5, t.border), StrokeKind::Inside);
        false
    };
    let body_clip = geometry.body_at(card, pad_x).intersect(bounds);
    let visit = Id::new(("activation-body", ui.ctx().viewport_id(), owner, session.opened_frame));
    let reveal_id = visit.with("field-reveal");
    let field_focused = focused == ModalControl::KeyField;
    let reveal_state = (field_focused, osk_is_open, text_pct,
        body_clip.width().round().to_bits(), body_clip.height().round().to_bits());
    let previous = ui.ctx().data(|data| data.get_temp::<(bool, bool, u8, u32, u32)>(reveal_id));
    let wants_reveal = (field_focused || osk_is_open) && previous != Some(reveal_state);
    if window_focused {
        ui.ctx().data_mut(|data| data.insert_temp(reveal_id, reveal_state));
    }
    let scroll_active = window_visible && bp.menu.is_none() && bp.quick_access.is_none();
    let stick_scroll = if window_focused && !osk_is_open { f.stick_scroll } else { 0.0 };
    let mut field_ready = false;
    bp.osk.field_rect = None;
    let (act_rect, cancel_rect) = geometry.buttons_at(card, pad_x, btn_gap, btn_w);
    activation_scroll_body(ui, body_clip, visit, scroll_active, stick_scroll, inner_w, body.height, |ui, origin| {
        let p = ui.painter().clone();
        body.paint_copy(&p, origin, s, accent, spinner, ui);
        let visible_clip = body_clip.intersect(ui.clip_rect());
        let field_y = origin.y + body.field_top;
        // ScrollArea rounds its content origin to pixels. Anchor a full-width
        // field to the actual left/right clip, not that rounded content x.
        let field_rect = Rect::from_min_max(pos2(visible_clip.left(), field_y),
            pos2(visible_clip.right(), field_y + body.field_h));
        let field_focused = focused == ModalControl::KeyField;
        let steam_field_white = steam_skin && (field_focused || osk_is_open || compact.is_some());
        if steam_skin {
            zoo::paint_zoo_text_input(&p, field_rect, "", "", steam_field_white, s);
        } else {
            let field_r = paint::radius(10.0 * s);
            let field_bg = if compact.is_some() { Color32::WHITE } else { t.surface };
            let field_border = if field_focused || osk_is_open { t.accent } else { t.border };
            let field_stroke_w = if field_focused || osk_is_open { 2.0 * s } else { 1.0 };
            p.rect_filled(field_rect, field_r, field_bg);
            p.rect_stroke(
                field_rect,
                field_r,
                Stroke::new(field_stroke_w, field_border),
                StrokeKind::Inside,
            );
        }

        // Keyboard icon on right side of field to hint OSK trigger.
        let icon_pad = (42.0 * s).min(field_rect.width() * 0.30);
        p.text(
            pos2(field_rect.right() - 18.0 * s, field_rect.center().y),
            Align2::RIGHT_CENTER,
            icons::KEYBOARD,
            w::font(20.0 * s),
            if steam_field_white {
                zoo::TEXT_INPUT_FOCUSED_INK
            } else if field_focused || osk_is_open {
                accent
            } else {
                body_fg
            },
        );

        let text_inner = Rect::from_min_max(
            pos2(field_rect.left() + (zoo::TEXT_INPUT_PAD_X_CSS * s).min(field_rect.width() * 0.18), field_rect.top() + 6.0 * s),
            pos2(field_rect.right() - icon_pad, field_rect.bottom() - 6.0 * s),
        );
        let mut field_theme = t.clone();
        if steam_skin {
            field_theme.text = if steam_field_white { zoo::TEXT_INPUT_FOCUSED_INK } else { SpPalette::FIELD_LABEL };
            field_theme.text_faint = if steam_field_white { SpPalette::GREYNEUTRAL_10 } else { zoo::TEXT_INPUT_PLACEHOLDER_INK };
            field_theme.accent = SpPalette::BLUE_8;
        }
        osk::paint_single_line_field(
            &p,
            text_inner,
            &key_text,
            "XXXXX-XXXXX-XXXXX",
            w::font_semibold(20.0 * ts),
            &field_theme,
            f.now,
            (field_focused || osk_is_open) && editable,
            bp.osk.caret,
            bp.osk.selected_all,
        );
        let visible_field = field_rect.intersect(visible_clip);
        bp.osk.field_rect = (editable && visible_field.is_positive()).then_some(visible_field);
        field_ready = affirmative_visible(editable && modal_active && d01_ready, field_rect, visible_clip);
        if wants_reveal && scroll_active && !visible_clip.contains_rect(field_rect) {
            ui.scroll_to_rect_animation(field_rect, Some(egui::Align::Center), egui::style::ScrollAnimation::none());
        }
        if editable && visible_field.is_positive() && !osk_is_open {
            let field_resp = ui.interact(visible_field, key_field_id(), Sense::click());
            if field_resp.hovered() && armed && field_ready {
                if let Some(sess) = bp.activate_product.session.as_mut() {
                    sess.focused = ModalControl::KeyField;
                }
            }
            if field_resp.clicked() && armed && !busy && field_ready && bp.activate_product.open_osk() {
                bp.osk.reset_focus();
                nav_sound::play_with_policy(Cue::Confirm, nav_sounds);
                ui.ctx().request_repaint();
            }
        }
    });
    // The body consumes its own scroll first. At its edge, or over the fixed
    // footer/scrim, do not let the modal's wheel gesture reach a parent scroller.
    if window_focused && scroll_active {
        ui.input_mut(|input| {
            input.smooth_scroll_delta = egui::Vec2::ZERO;
            input.events.retain(|event| !matches!(event, egui::Event::MouseWheel { .. }));
        });
    }
    let p = ui.painter().with_clip_rect(card.intersect(bounds));
    let act_focused = focused == ModalControl::Activate && !osk_is_open;
    let cancel_focused = focused == ModalControl::Cancel && !osk_is_open;

    paint_modal_button(
        &p,
        t,
        &palette,
        steam_skin,
        act_rect,
        act_label,
        true,
        act_focused,
        can_submit || retry,
        s,
        ts,
    );
    paint_modal_button(
        &p,
        t,
        &palette,
        steam_skin,
        cancel_rect,
        cancel_label,
        false,
        cancel_focused,
        true,
        s,
        ts,
    );

    let action_clip = card.intersect(bounds);
    let act_ready = activation_button_visible(modal_active && d01_ready, act_rect, action_clip);
    let cancel_ready = activation_button_visible(modal_active, cancel_rect, action_clip);
    let mut pointer_submit = false;
    let mut pointer_close = dismissed_outside && armed;
    if !osk_is_open && let Some(act_resp) = activation_button_hit(ui, act_rect, action_clip, activate_btn_id(), act_ready && (can_submit || retry)) {
        if act_resp.hovered() && armed && act_ready && (can_submit || retry) {
            if let Some(sess) = bp.activate_product.session.as_mut() {
                sess.focused = ModalControl::Activate;
            }
        }
        if act_resp.clicked() && armed && act_ready {
            if retry {
                if bp.activate_product.session.as_mut().is_some_and(Session::retry_entry) {
                    bp.osk.reset_focus();
                    ui.ctx().request_repaint();
                }
            } else if can_submit { pointer_submit = true; }
        }

    }
    if !osk_is_open && let Some(cancel_resp) = activation_button_hit(ui, cancel_rect, action_clip, cancel_btn_id(), cancel_ready) {
        if cancel_resp.hovered() && armed && cancel_ready {
            if let Some(sess) = bp.activate_product.session.as_mut() {
                sess.focused = ModalControl::Cancel;
            }
        }
        if cancel_resp.clicked() && armed && cancel_ready {
            pointer_close = true;
        }
    }

    // The press was drained before painting; evaluate only this frame's
    // affirmative after its reviewed geometry is known. A pointer or another
    // action changing the focused control does not redirect that old press.
    if let Some((control, from_keys)) = controller_positive
        && !pointer_close && !bp.activate_product.osk_open() && armed
        && bp.activate_product.session.as_ref().is_some_and(|sess| sess.focused == control)
        && match control {
            ModalControl::KeyField => field_ready,
            ModalControl::Activate => act_ready,
            ModalControl::Cancel => false,
        }
    {
        match bp.activate_product.handle_press(Press::A, from_keys, online, demo, frame) {
            ModalOutcome::Submit => controller_submit = true,
            ModalOutcome::OpenOsk => {
                bp.osk.reset_focus();
                nav_sound::play_with_policy(Cue::Confirm, nav_sounds);
                ui.ctx().request_repaint();
            }
            _ => {}
        }
    }
    if (controller_submit || pointer_submit) && !pointer_close && act_ready {
        if bp.activate_product.submit_with(&f.app.client, online, demo, frame) {
            nav_sound::play_with_policy(Cue::Confirm, nav_sounds);
            ui.ctx().request_repaint();
        }
    } else if pointer_close {
        finish_modal(bp, return_focus);
        nav_sound::play_with_policy(Cue::Back, nav_sounds);
        ui.ctx().request_repaint();
    }
    if bp.activate_product.is_open() { sync_keyboard_layer(bp); }
}

// A focus hit may be reported even for a clipped button. All Steam positive
// input (controller, keyboard and pointer) must target a fully shown control.
fn affirmative_visible(ready: bool, rect: Rect, clip: Rect) -> bool {
    ready && rect.is_positive() && clip.contains_rect(rect)
}

fn activation_button_visible(ready: bool, rect: Rect, clip: Rect) -> bool {
    rect.height() >= paint::MIN_HIT_TARGET_PX && rect.width() >= paint::MIN_HIT_TARGET_PX
        && affirmative_visible(ready, rect, clip)
}

fn activation_button_hit(ui: &Ui, rect: Rect, clip: Rect, id: Id, ready: bool) -> Option<egui::Response> {
    let hit = rect.intersect(clip);
    // Keep registration during Steam's entrance; the D01 gate independently
    // rejects held and released input until the current geometry is reviewed.
    hit.is_positive().then(|| ui.interact(hit, id, if ready { Sense::click() } else { Sense::hover() }))
}

struct ActivationGeometry {
    card: Rect,
    vertical_pad: f32,
    footer_h: f32,
    footer_gap: f32,
}

impl ActivationGeometry {
    fn new(aperture: Rect, width: f32, padding: f32, button_h: f32, body_h: f32, scale: f32, compact: Option<f32>) -> Self {
        let max_h = (aperture.height() - 28.0 * scale).max(aperture.height().min(260.0 * scale))
            .min(aperture.height());
        let footer_h = button_h.min(max_h);
        let vertical_pad = padding.min((max_h - footer_h).max(0.0) * 0.22);
        let footer_gap = compact.map_or(16.0 * scale, |u| 17.0 * u)
            .min((max_h - footer_h - 2.0 * vertical_pad).max(0.0) * 0.2);
        let height = (2.0 * vertical_pad + body_h + footer_gap + footer_h).min(max_h);
        let center_y = compact.map_or(aperture.center().y, |u| {
            (aperture.bottom() - 89.0 * u - height * 0.5).max(aperture.top() + height * 0.5)
        });
        Self {
            card: Rect::from_center_size(pos2(aperture.center().x, center_y), vec2(width, height)),
            vertical_pad, footer_h, footer_gap,
        }
    }

    fn body_at(&self, card: Rect, pad_x: f32) -> Rect {
        let top = card.top() + self.vertical_pad;
        let bottom = (card.bottom() - self.vertical_pad - self.footer_h - self.footer_gap).max(top);
        Rect::from_min_max(pos2(card.left() + pad_x, top), pos2(card.right() - pad_x, bottom))
    }

    fn buttons_at(&self, card: Rect, pad_x: f32, gap: f32, width: f32) -> (Rect, Rect) {
        let left = card.left() + pad_x;
        let y = card.bottom() - self.vertical_pad - self.footer_h;
        let size = vec2(width, self.footer_h);
        (Rect::from_min_size(pos2(left, y), size), Rect::from_min_size(pos2(left + width + gap, y), size))
    }
}

struct ActivationBody {
    title: std::sync::Arc<egui::Galley>,
    subtitle: Option<std::sync::Arc<egui::Galley>>,
    status: Vec<(f32, f32, std::sync::Arc<egui::Galley>)>,
    title_x: f32,
    header_h: f32,
    field_top: f32,
    field_h: f32,
    status_top: f32,
    height: f32,
}

impl ActivationBody {
    #[allow(clippy::too_many_arguments)]
    fn measure(
        p: &egui::Painter, title: &str, subtitle: Option<&str>,
        status: Vec<(String, egui::FontId, Color32, f32, f32)>,
        width: f32, title_x: f32, s: f32, ts: f32, steam_skin: bool, compact: Option<f32>,
        header_fg: Color32, body_fg: Color32,
    ) -> Self {
        let title = p.layout(title.to_string(), w::font_bold(if steam_skin { 22.0 * ts } else { 24.0 * ts }),
            header_fg, (width - title_x).max(1.0));
        let subtitle = subtitle.map(|text| p.layout(text.to_string(), w::font(16.0 * ts), body_fg, width.max(1.0)));
        let header_h = compact.map_or(56.0 * s, |u| 87.0 * u).max(title.size().y + 8.0 * s);
        let subtitle_h = subtitle.as_ref().map_or(0.0, |row| (46.0*s).max(row.size().y + 4.0*s));
        let field_top = header_h + subtitle_h + compact.map_or(10.0 * s, |_| 0.0);
        let field_h = compact.map_or(56.0*s, |u| 76.0*u).max(paint::MIN_HIT_TARGET_PX).max(32.0 * ts);
        let status_top = field_top + field_h + compact.map_or(14.0 * s, |u| 14.0 * u);
        let mut height = status_top;
        let status = status.into_iter().map(|(text, font, ink, dx, min_h)| {
            let galley = p.layout(text, font, ink, (width - dx).max(1.0));
            let y = height;
            height += min_h.max(galley.size().y + 4.0 * s);
            (dx, y, galley)
        }).collect();
        Self {title, subtitle, status, title_x, header_h, field_top, field_h, status_top, height}
    }

    fn paint_copy(&self, p: &egui::Painter, origin: egui::Pos2, s: f32, accent: Color32, spinner: bool, ui: &mut Ui) {
        let title_center = self.header_h * if self.title_x == 0.0 { 0.38 } else { 0.5 };
        if self.title_x > 0.0 {
            p.text(origin + vec2(0.0, title_center), Align2::LEFT_CENTER, icons::KEY, w::font(30.0 * s), accent);
        }
        p.galley(origin + vec2(self.title_x, (title_center - self.title.size().y * 0.5).max(0.0)),
            self.title.clone(), Color32::WHITE);
        if let Some(subtitle) = &self.subtitle {
            p.galley(origin + vec2(0.0, self.header_h), subtitle.clone(), Color32::WHITE);
        }
        if spinner {
            let spinner_rect = Rect::from_min_size(origin + vec2(0.0, self.status_top + 2.0 * s), vec2(22.0 * s, 22.0 * s));
            if ui.clip_rect().intersects(spinner_rect) {
                ui.scope_builder(egui::UiBuilder::new().max_rect(spinner_rect), |ui| {
                    ui.add(egui::Spinner::new().size(20.0 * s).color(accent));
                });
            }
        }
        for (x, y, galley) in &self.status {
            p.galley(origin + vec2(*x, *y), galley.clone(), Color32::WHITE);
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn activation_scroll_body(
    ui: &mut Ui, clip: Rect, id: Id, enabled: bool, stick: f32, width: f32, height: f32,
    paint_body: impl FnOnce(&mut Ui, egui::Pos2),
) {
    if !clip.is_positive() { return; }
    ui.scope_builder(egui::UiBuilder::new().max_rect(clip).layout(egui::Layout::top_down(egui::Align::Min)), |ui| {
        ui.set_clip_rect(clip);
        egui::ScrollArea::vertical()
            .id_salt(id)
            .max_width(clip.width())
            .max_height(clip.height())
            .auto_shrink([false, false])
            .scroll_bar_visibility(egui::scroll_area::ScrollBarVisibility::AlwaysHidden)
            .scroll_source(if enabled { egui::scroll_area::ScrollSource::ALL } else { egui::scroll_area::ScrollSource::NONE })
            .show(ui, |ui| {
                ui.set_clip_rect(ui.clip_rect().intersect(clip));
                let origin = pos2(clip.left(), ui.next_widget_position().y);
                ui.set_min_size(vec2(width, height));
                if enabled && stick.is_finite() && stick != 0.0 {
                    ui.scroll_with_delta_animation(vec2(0.0, -stick), egui::style::ScrollAnimation::none());
                }
                paint_body(ui, origin);
            });
    });
}

fn activation_button_height(p: &egui::Painter, labels: [&str; 2], width: f32, s: f32, ts: f32, minimum: f32) -> f32 {
    labels.into_iter().fold(minimum, |height, label| {
        let galley = p.layout(label.to_owned(), w::font_semibold(17.5 * ts), Color32::WHITE, (width - 20.0 * s).max(1.0));
        height.max(galley.size().y + 12.0 * s)
    })
}

#[allow(clippy::too_many_arguments)]
fn paint_modal_button(
    p: &egui::Painter,
    t: &ui::Theme,
    _palette: &SteamModalPalette,
    steam_skin: bool,
    rect: Rect,
    label: &str,
    primary: bool,
    focused: bool,
    enabled: bool,
    s: f32,
    ts: f32,
) {
    if steam_skin {
        let state = if !enabled {
            if focused {
                zoo::ZooButtonState::MutedSecondary
            } else {
                zoo::ZooButtonState::Disabled
            }
        } else if focused {
            zoo::ZooButtonState::Focused
        } else if primary {
            zoo::ZooButtonState::PrimaryBlue
        } else {
            zoo::ZooButtonState::Idle
        };
        if s == ts {
            zoo::paint_zoo_button(p, rect, label, state, s);
        } else {
            let ink = zoo::paint_zoo_button_face(p, rect, state, s);
            paint_scaled_button_label(p, rect, label, s, ts, ink);
        }
        if focused && !enabled {
            p.rect_stroke(
                rect,
                paint::radius(zoo::BUTTON_RADIUS_CSS * s),
                Stroke::new((1.5 * s).max(1.0), SpPalette::FOCUS_BG),
                StrokeKind::Inside,
            );
        }
        return;
    }

    let r = paint::radius(12.0 * s);
    let (fill, fg) = if !enabled {
        (t.surface, t.text_faint)
    } else if focused {
        (Color32::WHITE, Color32::from_rgb(0x0e, 0x14, 0x1b))
    } else if primary {
        (t.accent, t.on_accent)
    } else {
        (t.surface, t.text)
    };

    p.rect_filled(rect, r, fill);
    if focused && !enabled {
        p.rect_stroke(rect, r, Stroke::new(2.0 * s, t.border), StrokeKind::Inside);
    } else if focused {
        paint::focus_ring(p, t, rect, 12.0 * s, s, 1.0);
    } else if !primary {
        p.rect_stroke(rect, r, Stroke::new(1.0, t.border), StrokeKind::Inside);
    }
    if s == ts {
        paint::line(p, rect.center(), Align2::CENTER_CENTER, label,
            w::font_semibold(17.5 * s), fg, (rect.width() - 20.0 * s).max(16.0));
    } else {
        paint_scaled_button_label(p, rect, label, s, ts, fg);
    }
}

fn paint_scaled_button_label(p: &egui::Painter, rect: Rect, label: &str, s: f32, ts: f32, ink: Color32) {
    let galley = p.layout(label.to_owned(), w::font_semibold(17.5 * ts), ink, (rect.width() - 20.0 * s).max(1.0));
    p.with_clip_rect(p.clip_rect().intersect(rect)).galley(rect.center() - galley.size() * 0.5, galley, ink);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn w112_activation_d01_drops_held_pointer_and_requires_fresh_visible_click() {
        let ctx = egui::Context::default();
        crate::bigpicture::paint::set_reduced_motion_ctx(&ctx,true);
        let screen=Rect::from_min_size(egui::Pos2::ZERO,vec2(960.0,540.0));
        let card=Rect::from_center_size(screen.center(),vec2(500.0,220.0));
        let target=Rect::from_center_size(card.center(),vec2(140.0,54.0));
        let point=target.center();
        let event=|pressed| egui::Event::PointerButton {pos:point,button:egui::PointerButton::Primary,
            pressed,modifiers:egui::Modifiers::NONE};
        let mut textures = crate::test_textures::FrameTextures::default();
        let mut run=|time,active,events| {
            let mut accepted=false;
            let mut out=ctx.run_ui(egui::RawInput {screen_rect:Some(screen),time:Some(time),focused:true,events,..Default::default()},|ui| {
                let (shown,_,guard)=zoo::paint_d01_entrance_gated(ui,screen,card,1.0,active,Id::new("synthetic-activation"),true,1.0);
                let hit=ui.interact(target,activate_btn_id(),Sense::click());
                accepted=hit.clicked() && affirmative_visible(guard.confirmation_allowed(),target,shown.intersect(screen));
            });
            textures.finish(&mut out);
            accepted
        };
        assert!(!run(1.0,false,vec![]));
        assert!(!run(1.1,true,vec![egui::Event::PointerMoved(point),event(true)]));
        assert!(!run(1.5,true,vec![]));
        assert!(!run(1.516,true,vec![event(false)]));
        assert!(!run(1.533,true,vec![]));
        assert!(!run(1.55,true,vec![event(true)]));
        assert!(run(1.566,true,vec![event(false)]));
        let clipped = card.intersect(Rect::from_min_max(card.min, point));
        assert!(!affirmative_visible(true, target, clipped));
        assert!(!activation_button_visible(true, target, clipped));
        assert!(activation_button_visible(true, target, card));
    }


    #[test]
    fn w53_activate_modal_text_scale_scroll_keeps_actions_clickable() {
        use super::super::steam_ui::settings_paint::{native_text_scale_pct, publish_native_text_scale, text_scale_factor};

        for (title, description, error, submission, retry_label, cancel_label) in [
            (
                "在 Steam 上激活产品：在此处输入零售盒、捆绑包或礼品邮件中的产品代码",
                "这是测试用的长中文说明；输入框、详细信息与激活结果必须能独立滚动。",
                "无法完成模拟激活。请检查测试输入并返回，然后从原来的有效操作重新尝试。详细信息仅用于离线回归。",
                "激活", "重试", "取消",
            ),
            (
                "Ein Steam-Produkt aktivieren: Produktschlüssel aus einer Handelsverpackung eingeben",
                "Diese lange deutsche Beschreibung gehört zur synthetischen Layout-Prüfung des Dialogs.",
                "Die Aktivierung ist im synthetischen Test fehlgeschlagen. Bitte überprüfen Sie sämtliche Details, bevor Sie den Vorgang erneut versuchen.",
                "Aktivieren", "Erneut versuchen", "Abbrechen",
            ),
        ] {
            for pct in [100u8, 125, 150] {
                let ctx = egui::Context::default();
                crate::bigpicture::paint::set_reduced_motion_ctx(&ctx, true);
                publish_native_text_scale(&ctx, pct);
                let screen = Rect::from_min_size(egui::Pos2::ZERO, vec2(378.0, 540.0));
                // Short free space above a synthetic docked keyboard.
                let aperture = Rect::from_min_size(screen.min, vec2(screen.width(), 242.0));
                let width = 340.0;
                let pad = 28.0;
                let body_w = width - 2.0 * pad;
                let gap = 14.0;
                let btn_w = (body_w - gap) * 0.5;
                let mut textures = crate::test_textures::FrameTextures::default();
                let (client, mut commands) = fake_client();
                let mut modal = ActivateProductModal::default();
                modal.open(7, 0);
                *modal.key_mut().unwrap() = "FIXTURE-ONLY".into();
                let mut time = 1.0;

                let mut run = |state, stick, events| {
                    let mut sample = None;
                    let mut out = ctx.run_ui(egui::RawInput {
                        screen_rect: Some(screen), time: Some(time), focused: true, events,
                        ..Default::default()
                    }, |ui| {
                        let ts = text_scale_factor(native_text_scale_pct(ui.ctx()));
                        let primary = if state == 1 { retry_label } else { submission };
                        let status = match state {
                            0 => Vec::new(),
                            1 => vec![(error.repeat(3), w::font_medium(15.5 * ts), Color32::RED, 0.0, 44.0)],
                            _ => (0..=4).map(|n| (
                                format!("{n} — {description}"), w::font(15.0 * ts),
                                Color32::WHITE, 12.0, 22.0,
                            )).collect(),
                        };
                        let body = ActivationBody::measure(ui.painter(), title, Some(description), status,
                            body_w, 42.0, 1.0, ts, true, None, Color32::WHITE, Color32::WHITE);
                        let btn_h = activation_button_height(ui.painter(), [primary, cancel_label],
                            btn_w, 1.0, ts, 52.0).max(paint::MIN_HIT_TARGET_PX);
                        let layout = ActivationGeometry::new(aperture, width, pad, btn_h, body.height, 1.0, None);
                        let (card, _, guard) = zoo::paint_d01_entrance_gated(
                            ui, screen, layout.card, 1.0, true, Id::new(("long-product-modal", state, pct)), true, 1.0,
                        );
                        let clip = layout.body_at(card, pad).intersect(aperture);
                        let (act, cancel) = layout.buttons_at(card, pad, gap, btn_w);
                        let mut body_origin = clip.min;
                        let mut paint_clip = Rect::NOTHING;
                        activation_scroll_body(ui, clip, Id::new(("modal-fixture", state)), true, stick, body_w, body.height, |ui, origin| {
                            body_origin = origin;
                            paint_clip = ui.clip_rect();
                            let p = ui.painter().clone();
                            body.paint_copy(&p, origin, 1.0, Color32::WHITE, false, ui);
                            zoo::paint_zoo_text_input(&p, Rect::from_min_size(
                                origin + vec2(0.0, body.field_top), vec2(body_w, body.field_h)),
                                "FIXTURE-ONLY", "", true, 1.0,
                            );
                        });
                        let p = ui.painter().with_clip_rect(card.intersect(aperture));
                        let theme = ui::Theme::default();
                        let palette = SteamModalPalette::steam_deck();
                        paint_modal_button(&p, &theme, &palette, true, act, primary, true, true, state != 2, 1.0, ts);
                        paint_modal_button(&p, &theme, &palette, true, cancel, cancel_label, false, false, true, 1.0, ts);
                        let action_clip = card.intersect(aperture);
                        let (target, id, review) = if state == 2 { (cancel, cancel_btn_id(), true) }
                            else { (act, activate_btn_id(), guard.confirmation_allowed()) };
                        let ready = activation_button_visible(review, target, action_clip);
                        let clicked = activation_button_hit(ui, target, action_clip, id, ready)
                            .is_some_and(|hit| hit.clicked()) && ready;
                        sample = Some((card, clip, paint_clip, act, cancel, body_origin, body.height,
                            body.status.len(), body.status.first().map(|(_, _, row)| row.rows.len()), ready, clicked));
                    });
                    textures.finish(&mut out);
                    time += 0.05;
                    sample.expect("production body and footer painted")
                };

                let pointer = |pos, pressed| egui::Event::PointerButton {
                    pos, pressed, button: egui::PointerButton::Primary, modifiers: egui::Modifiers::NONE,
                };
                let touch = |pos, phase| egui::Event::Touch {
                    pos, phase, device_id: egui::TouchDeviceId(1), id: egui::TouchId(1), force: None,
                };
                for state in 0..3 {
                    let first = run(state, 0.0, vec![]);
                    let (card, clip, painted_clip, act, cancel, origin, content_h, row_count, first_rows, _, _) = first;
                    assert!(aperture.contains_rect(card) && card.contains_rect(act) && card.contains_rect(cancel));
                    assert!(clip.is_positive() && clip.contains_rect(painted_clip));
                    assert!(clip.bottom() < act.top() && clip.bottom() < cancel.top());
                    assert!(act.height() >= paint::MIN_HIT_TARGET_PX && cancel.height() >= paint::MIN_HIT_TARGET_PX);
                    let target = if state == 2 {cancel} else {act};
                    if state != 0 {
                        assert!(content_h > clip.height());
                        if state == 1 { assert!(first_rows.is_some_and(|rows| rows > 2)); }
                        if state == 2 { assert_eq!(row_count, 5); }
                        let wheel = egui::Event::MouseWheel {
                            unit: egui::MouseWheelUnit::Point, delta: vec2(0.0, -36.0),
                            phase: egui::TouchPhase::Move, source: egui::MouseWheelSource::Unknown,
                            modifiers: egui::Modifiers::NONE,
                        };
                        assert!(!run(state, 0.0, vec![egui::Event::PointerMoved(clip.center()), wheel]).10);
                        let after_wheel = run(state, 0.0, vec![]);
                        assert!(after_wheel.5.y < origin.y && after_wheel.3 == act);
                        assert!(!run(state, 72.0, vec![]).10);
                        let after_stick = run(state, 0.0, vec![]);
                        assert!(after_stick.5.y < after_wheel.5.y && after_stick.3 == act);
                        let finger_down = clip.center();
                        let finger_move = finger_down - vec2(0.0, 20.0);
                        let footer = target.center();
                        assert!(!run(state, 0.0, vec![egui::Event::PointerMoved(finger_down),
                            pointer(finger_down, true), touch(finger_down, egui::TouchPhase::Start)]).10);
                        assert!(!run(state, 0.0, vec![egui::Event::PointerMoved(finger_move),
                            touch(finger_move, egui::TouchPhase::Move)]).10);
                        assert!(!run(state, 0.0, vec![egui::Event::PointerMoved(footer),
                            pointer(footer, false), touch(footer, egui::TouchPhase::End)]).10);
                    }
                    for _ in 0..3 { run(state, 0.0, vec![]); }
                    assert!(run(state, 0.0, vec![egui::Event::PointerMoved(target.center())]).9);
                    assert!(!run(state, 0.0, vec![pointer(target.center(), true)]).10);
                    assert!(run(state, 0.0, vec![pointer(target.center(), false)]).10);
                    if state == 0 {
                        assert!(modal.submit_with(&client, true, false, 1));
                        assert!(matches!(commands.try_recv(), Ok(client::Command::ActivateKey { .. })));
                        // The Retry layout represents a definitive, correctable
                        // service rejection, not an unconfirmed transport failure.
                        modal.on_key_activated(&Err("That key isn't valid".into()));
                    } else if state == 1 {
                        let session = modal.session.as_mut().unwrap();
                        session.gap7_entry = true;
                        assert!(session.retry_entry());
                        assert!(session.osk_open && commands.try_recv().is_err());
                        modal.on_osk_submit();
                        assert!(!modal.can_submit(true, false, 2));
                        assert!(commands.try_recv().is_err());
                    }
                }
            }
        }
    }

    fn fake_client() -> (client::Client, tokio::sync::mpsc::UnboundedReceiver<client::Command>) {
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        (client::Client::from_sender(tx), rx)
    }


    #[test]
    fn m46u_cancel_pending_then_reopen_restores_fresh_input_after_old_receipt() {
        for old_receipt in [
            Ok(vec!["Synthetic old item".into()]),
            Err("That key isn't valid".into()),
            Err("Synthetic unconfirmed error".into()),
        ] {
            let (client, mut commands) = fake_client();
            let mut modal = ActivateProductModal::default();
            modal.open(7, 10);
            *modal.key_mut().unwrap() = "FIXTURE-OLD".into();
            assert!(modal.submit_with(&client, true, false, 11));
            assert!(matches!(
                commands.try_recv(),
                Ok(client::Command::ActivateKey { key }) if key == "FIXTURE-OLD"
            ));
            assert!(modal.close_on_back(&[(Press::B, false)], false, 12));
            modal.open(7, 13);
            let origin = Id::unique("synthetic-confirm-return");
            modal.session.as_mut().unwrap().return_focus = Some(origin);
            assert!(modal.is_busy() && !modal.field_focused());
            assert!(modal.key_mut().is_none() && !modal.open_osk());
            assert!(!modal.submit_with(&client, true, false, 14));

            modal.on_key_activated(&old_receipt);
            assert!(!modal.is_busy() && !modal.is_activated());
            let session = modal.session.as_ref().unwrap();
            assert!(session.result.is_none());
            assert_eq!(session.return_focus, Some(origin));
            assert!(modal.field_focused(), "the waiting-only Cancel focus must not strand the fresh visit");
            assert!(modal.key_mut().unwrap().is_empty());
            *modal.key_mut().unwrap() = "AB--CDE".into();
            assert!(!modal.submit_with(&client, true, false, 15));
            *modal.key_mut().unwrap() = "FIXTURE-NEW".into();
            assert_eq!(modal.handle_press(Press::A, true, true, false, 16), ModalOutcome::None);
            assert_eq!(modal.session.as_ref().unwrap().focused, ModalControl::Activate);
            assert!(!modal.submit_with(&client, true, false, 16));
            assert!(commands.try_recv().is_err());

            assert_eq!(modal.handle_press(Press::A, true, true, false, 17), ModalOutcome::Submit);
            assert!(modal.submit_with(&client, true, false, 17));
            assert!(matches!(
                commands.try_recv(),
                Ok(client::Command::ActivateKey { key }) if key == "FIXTURE-NEW"
            ));
            let new_receipt = Ok(vec!["Synthetic new item".into()]);
            modal.on_key_activated(&new_receipt);
            assert_eq!(modal.session.as_ref().unwrap().result.as_ref(), Some(&new_receipt));
            assert_eq!(modal.session.as_ref().unwrap().focused, ModalControl::Cancel);
            assert_eq!(modal.handle_press(Press::A, true, true, false, 18), ModalOutcome::Close);
            assert_eq!(modal.session.as_ref().unwrap().return_focus, Some(origin));
            assert!(commands.try_recv().is_err());
        }
    }

    #[test]
    fn m46u_deferred_entry_waits_for_old_receipt_and_never_reopens_after_back() {
        for cancel_while_waiting in [false, true] {
            let (client, mut commands) = fake_client();
            let mut modal = ActivateProductModal::default();
            modal.open(7, 20);
            *modal.key_mut().unwrap() = "FIXTURE-OLD".into();
            assert!(modal.submit_with(&client, true, false, 21));
            assert!(commands.try_recv().is_ok());
            assert!(modal.close_on_back(&[], true, 22));
            modal.open(7, 23);
            modal.defer_gap7_osk();
            assert!(!modal.open_deferred_osk(23));
            assert!(!modal.open_deferred_osk(24));
            assert!(!modal.osk_open() && !modal.can_submit(true, false, 24));
            if cancel_while_waiting {
                assert!(modal.close_on_back(&[(Press::A, true)], true, 25));
            }
            modal.on_key_activated(&Err("That key isn't valid".into()));
            assert!(!modal.is_busy());
            if cancel_while_waiting {
                assert!(!modal.is_open() && !modal.open_deferred_osk(26));
            } else {
                assert!(modal.open_deferred_osk(26), "the new visit's deferred keyboard must survive the old wait");
                assert!(!modal.open_deferred_osk(27));
                assert!(modal.key_mut().unwrap().is_empty());
                *modal.key_mut().unwrap() = "FIXTURE-NEW".into();
                modal.on_osk_submit();
                assert!(!modal.osk_open());
                assert_eq!(modal.session.as_ref().unwrap().focused, ModalControl::Activate);
            }
            assert!(commands.try_recv().is_err(), "recovery and editing must not dispatch");
        }
    }

    #[test]
    fn w53_activate_unconfirmed_receipt_stays_cancel_only() {
        let (client, mut commands) = fake_client();
        let mut modal = ActivateProductModal::default();
        modal.open(7, 0);
        modal.defer_gap7_osk();
        assert!(modal.open_deferred_osk(1));
        *modal.key_mut().unwrap() = "FIXTURE-ONLY".into();
        modal.on_osk_submit();
        assert!(modal.submit_with(&client, true, false, 2));
        assert!(matches!(commands.try_recv(), Ok(client::Command::ActivateKey { .. })));

        modal.on_key_activated(&Err("synthetic failure".into()));
        // Neither a duplicate nor a late correctable receipt can change the
        // terminal result when there is no request outstanding.
        for receipt in ["synthetic failure", "That key isn't valid"] {
            modal.on_key_activated(&Err(receipt.into()));
            let session = modal.session.as_mut().unwrap();
            assert_eq!(session.focused, ModalControl::Cancel);
            assert!(session.key.is_empty());
            assert!(!session.retry_entry());
            assert!(!modal.open_osk());
            assert!(modal.key_mut().is_none());
            assert!(!modal.submit_with(&client, true, false, 3));
            assert!(commands.try_recv().is_err());
        }
        assert_eq!(modal.handle_press(Press::A, false, true, false, 3), ModalOutcome::Close);
    }

    #[test]
    fn malformed_keys_and_duplicate_field_enter_never_enqueue() {
        let (client, mut rx) = fake_client();
        let mut modal = ActivateProductModal::default();
        modal.open(7, 1);
        for invalid in ["-----", "AB-CD", "ABCDE--FG", "-ABCDE", "ABCDE-", "AB CD E", "AB\nCDE", "ＡＢＣＤＥ"] {
            *modal.key_mut().unwrap() = invalid.into();
            assert!(!modal.submit_with(&client, true, false, 2));
        }
        *modal.key_mut().unwrap() = "SYNTHETIC-ONLY".into();
        for _ in 0..2 {
            assert_eq!(modal.handle_press(Press::A, true, true, false, 3), ModalOutcome::None);
        }
        assert!(!modal.submit_with(&client, true, false, 3));
        assert!(modal.can_submit(true, false, 4));
        modal.close();
        modal.open(7, 5);
        assert!(modal.key_mut().unwrap().is_empty());
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn wave9b_escape_and_back_beat_same_frame_confirm_and_deferred_osk() {
        for keyboard in [true, false] {
            for back_first in [true, false] {
                let (client, mut commands) = fake_client();
                let mut modal = ActivateProductModal::default();
                modal.open(17, 1);
                *modal.key_mut().unwrap() = "SYNTHETIC-ONLY".into();
                modal.session.as_mut().unwrap().focused = ModalControl::Activate;
                modal.defer_gap7_osk();
                let back = (Press::B, keyboard);
                let accept = (Press::A, keyboard);
                let batch = if back_first { [back, accept] } else { [accept, back] };
                assert!(modal.close_on_back(&batch, false, 2));
                assert!(modal.key_mut().is_none());
                assert!(!modal.open_deferred_osk(2));
                assert!(!modal.submit_with(&client, true, false, 2));
                assert!(commands.try_recv().is_err());
            }
        }
    }

    #[test]
    fn wave24_keyboard_back_is_two_stage_and_same_frame_inputs_cannot_submit() {
        for physical in [false, true] {
            let (client, mut commands) = fake_client();
            let mut modal = ActivateProductModal::default();
            modal.open(1, 1);
            *modal.key_mut().unwrap() = "FIXTURE-KEY".into();
            assert!(modal.open_osk());
            let batch = [(Press::A, physical), (Press::B, physical)];
            assert!(modal.close_on_back(&batch, physical, 2));
            assert!(modal.field_focused() && !modal.osk_open());
            assert_eq!(modal.key_mut().unwrap(), "FIXTURE-KEY");
            assert!(!modal.submit_with(&client, true, false, 2));
            assert!(modal.close_on_back(&batch, physical, 2));
            assert!(modal.is_open());
            assert!(modal.close_on_back(&batch, physical, 3));
            assert!(!modal.is_open());
            assert!(!modal.submit_with(&client, true, false, 3));
            assert!(commands.try_recv().is_err());

            modal.open(1, 4);
            *modal.key_mut().unwrap() = "FIXTURE-PENDING".into();
            assert!(modal.submit_with(&client, true, false, 5));
            assert!(modal.close_on_back(&batch, physical, 6));
            assert!(!modal.is_open() && !modal.submit_with(&client, true, false, 6));
            modal.on_key_activated(&Ok(vec!["Dismissed fixture".into()]));
            assert!(!modal.is_activated());
            assert!(matches!(commands.try_recv(), Ok(client::Command::ActivateKey { .. })));
            assert!(commands.try_recv().is_err());
        }
    }

    #[test]
    fn wave24_connection_edge_and_rejection_cannot_rearm_same_frame() {
        let (client, mut commands) = fake_client();
        let mut modal = ActivateProductModal::default();
        modal.open(1, 1);
        *modal.key_mut().unwrap() = "FIXTURE-KEY".into();
        modal.on_disconnect_or_account_change(false);
        assert!(!modal.submit_with(&client, true, false, 2));
        let session = modal.session.as_mut().unwrap();
        assert!(!session.connection.observe(true)); // stale snapshot
        assert!(!session.connection.observe(false));
        assert!(session.connection.observe(true));
        assert!(modal.submit_with(&client, true, false, 3));
        modal.on_key_activated(&Err("fixture".into()));
        assert!(!modal.submit_with(&client, true, false, 3));
        modal.on_disconnect_or_account_change(true);
        assert!(!modal.submit_with(&client, true, false, 4));
        assert!(commands.try_recv().is_ok() && commands.try_recv().is_err());
    }

    #[test]
    fn cancel_and_b_send_zero_activate_commands() {
        let (client, mut rx) = fake_client();
        let mut modal = ActivateProductModal::default();
        modal.open(42, 10);
        *modal.key_mut().unwrap() = "AAAAA-BBBBB-CCCCC".into();

        // B cancels cleanly on any frame without sending ActivateKey.
        assert_eq!(
            modal.handle_press(Press::B, false, true, false, 11),
            ModalOutcome::Close
        );
        modal.close();
        assert!(!modal.is_open());
        assert!(rx.try_recv().is_err());

        // Re-open, navigate to Cancel, confirm with A: also sends zero commands.
        modal.open(42, 20);
        *modal.key_mut().unwrap() = "AAAAA-BBBBB-CCCCC".into();
        modal.handle_press(Press::Move(Dir::Down), false, true, false, 21);
        modal.handle_press(Press::Move(Dir::Right), false, true, false, 21);
        assert_eq!(
            modal.handle_press(Press::A, false, true, false, 21),
            ModalOutcome::Close
        );
        modal.close();
        assert!(!modal.is_open());
        assert!(rx.try_recv().is_err());
        let _ = client;
    }

    #[test]
    fn raw_escape_beats_submit_and_reopening_cannot_duplicate_an_unresolved_command() {
        let (client, mut rx) = fake_client();
        let mut modal = ActivateProductModal::default();
        modal.open(7, 1);
        *modal.key_mut().unwrap() = "SYNTHETIC-ONE".into();
        assert!(modal.close_on_back(&[(Press::A, true)], true, 2));
        assert!(!modal.submit_with(&client, true, false, 2));
        assert!(rx.try_recv().is_err());
        modal.open(7, 3);
        *modal.key_mut().unwrap() = "SYNTHETIC-TWO".into();
        assert!(modal.submit_with(&client, true, false, 4));
        assert!(modal.close_on_back(&[(Press::B, false)], false, 4));
        modal.open(7, 5);
        modal.on_disconnect_or_account_change(false);
        assert!(modal.is_busy() && !modal.can_submit(true, false, 6));
        assert!(!modal.submit_with(&client, true, false, 6));
        modal.on_key_activated(&Ok(vec!["stale synthetic result".into()]));
        assert!(!modal.is_activated() && !modal.is_busy());
        assert!(modal.key_mut().unwrap().is_empty());
        assert!(matches!(rx.try_recv(), Ok(client::Command::ActivateKey { .. })));
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn w195_gap7_deferred_keyboard_does_not_redeem_or_reopen_after_back() {
        let (client, mut rx) = fake_client();
        let mut modal = ActivateProductModal::default();
        modal.open(7, 10);
        modal.defer_gap7_osk();
        assert!(!modal.open_deferred_osk(10));
        assert!(modal.open_deferred_osk(11));
        assert!(!modal.submit_with(&client, true, false, 11)); // empty input
        modal.key_mut().unwrap().push_str("SIMULATED");
        modal.on_osk_submit();
        assert!(!modal.open_deferred_osk(12));
        assert_eq!(modal.session.as_ref().unwrap().focused, ModalControl::Activate);
        assert!(rx.try_recv().is_err());
        modal.on_key_activated(&Err("stale rejection".into()));
        assert!(modal.session.as_ref().unwrap().result.is_none());
        assert!(modal.submit_with(&client, true, false, 13));
        assert!(matches!(rx.try_recv(), Ok(client::Command::ActivateKey { .. })));
        modal.on_key_activated(&Err("That key isn't valid".into()));
        assert!(matches!(modal.session.as_ref().unwrap().result, Some(Err(_))));
        assert_eq!(modal.handle_press(Press::A, false, true, false, 14), ModalOutcome::OpenOsk);
        assert!(modal.osk_open());
        assert!(modal.session.as_ref().unwrap().result.is_some());
        modal.on_osk_submit();
        assert!(!modal.can_submit(true, false, 15)); // same draft is not a retry
        assert!(modal.open_osk());
        modal.key_mut().unwrap().push('2');
        modal.on_key_edited();
        modal.on_osk_submit();
        assert!(modal.can_submit(true, false, 15));
        assert!(rx.try_recv().is_err()); // neither opening nor editing dispatches
        modal.close();
        assert!(modal.key_mut().is_none());
    }

    #[test]
    fn osk_submit_closes_osk_and_focuses_activate_without_auto_submitting() {
        let (_client, mut rx) = fake_client();
        let mut modal = ActivateProductModal::default();
        modal.open(7, 1);
        assert!(modal.open_osk());
        assert!(modal.osk_open());
        *modal.key_mut().unwrap() = "12345-67890-ABCDE".into();

        modal.on_osk_submit();
        assert!(!modal.osk_open());
        assert!(!modal.is_busy());
        assert_eq!(modal.session.as_ref().unwrap().focused, ModalControl::Activate);
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn activate_disabled_for_short_key_offline_demo_busy_and_opening_frame() {
        let (client, mut rx) = fake_client();
        let mut modal = ActivateProductModal::default();
        modal.open(9, 100);

        // Opening frame (frame <= 100): disabled even with valid key & online.
        *modal.key_mut().unwrap() = "AAAAA-BBBBB-CCCCC".into();
        assert!(!modal.can_submit(true, false, 100));
        assert!(!modal.submit_with(&client, true, false, 100));
        assert!(rx.try_recv().is_err());

        // Offline: disabled.
        assert!(!modal.can_submit(false, false, 101));
        assert!(!modal.submit_with(&client, false, false, 101));
        assert!(rx.try_recv().is_err());

        // Demo mode: disabled.
        assert!(!modal.can_submit(true, true, 101));
        assert!(!modal.submit_with(&client, true, true, 101));
        assert!(rx.try_recv().is_err());

        // Short key (< 5 trimmed chars): disabled.
        *modal.key_mut().unwrap() = "  1234  ".into();
        assert!(!modal.can_submit(true, false, 101));
        assert!(!modal.submit_with(&client, true, false, 101));
        assert!(rx.try_recv().is_err());

        // Valid key, online, non-demo, armed frame: submits once and becomes busy.
        *modal.key_mut().unwrap() = "  ABCDE-12345  ".into();
        assert!(modal.can_submit(true, false, 101));
        assert!(modal.submit_with(&client, true, false, 101));
        assert!(modal.is_busy());
        assert!(!modal.can_submit(true, false, 102));
        assert!(modal.key_mut().is_none());

        let cmd = rx.try_recv().expect("single ActivateKey command");
        assert!(matches!(cmd, client::Command::ActivateKey { key } if key == "ABCDE-12345"));
        assert!(rx.try_recv().is_err());

        // Receiving KeyActivated clears busy and stores result.
        modal.on_key_activated(&Ok(vec!["Test Product".into()]));
        assert!(!modal.is_busy());
        assert!(modal.is_activated());
        assert!(modal.key_mut().is_none());
        assert!(modal.session.as_ref().unwrap().key.is_empty());
        assert!(!modal.submit_with(&client, true, false, 103));
        modal.on_key_activated(&Err("late result".into()));
        assert!(modal.is_activated());
        assert!(rx.try_recv().is_err());
        assert_eq!(modal.session.as_ref().unwrap().focused, ModalControl::Cancel);
    }

    #[test]
    fn m29ye_activation_pending_cancel_and_confirmed_result_visibility() {
        let (client, mut commands) = fake_client();
        let mut modal = ActivateProductModal::default();
        modal.open(7, 10);
        *modal.key_mut().unwrap() = "FIXTURE-FIRST".into();
        assert!(modal.submit_with(&client, true, false, 11));
        assert!(matches!(commands.try_recv(), Ok(client::Command::ActivateKey { .. })));
        assert_eq!(modal.handle_press(Press::A, false, true, false, 12), ModalOutcome::Close);
        modal.close();
        modal.open(7, 13);
        assert!(modal.is_busy() && !modal.open_osk());
        assert!(!modal.submit_with(&client, true, false, 14));
        modal.on_key_activated(&Ok(vec!["Old fixture".into()]));
        assert!(!modal.is_activated());

        *modal.key_mut().unwrap() = "FIXTURE-SECOND".into();
        assert!(modal.submit_with(&client, true, false, 15));
        assert!(matches!(commands.try_recv(), Ok(client::Command::ActivateKey { .. })));
        let confirmed = Ok(vec!["Fixture A".into(), "Fixture B".into(), "Fixture C".into()]);
        modal.on_key_activated(&confirmed);
        modal.on_disconnect_or_account_change(false);
        modal.on_key_activated(&Err("late fixture".into()));
        assert_eq!(modal.session.as_ref().unwrap().result.as_ref(), Some(&confirmed));
        assert!(modal.key_mut().is_none() && !modal.open_osk());
        assert!(!modal.submit_with(&client, true, false, 16));
        assert!(commands.try_recv().is_err());
        modal.open(7, 17);
        assert!(modal.session.as_ref().unwrap().result.is_none());
        assert!(modal.key_mut().unwrap().is_empty());
    }

    #[test]
    fn m29ye_activation_status_and_buttons_fit_with_osk_at_large_text() {
        use super::super::steam_ui::settings_paint::{
            native_text_scale_pct, publish_native_text_scale, text_scale_factor,
        };
        for score in [vec2(960.0, 540.0), vec2(1920.0, 1080.0)] {
            let ctx = egui::Context::default();
            publish_native_text_scale(&ctx, 150);
            let screen = Rect::from_min_size(egui::Pos2::ZERO, score);
            let keyboard = Rect::from_min_max(pos2(0.0, score.y * 0.53), screen.max);
            let aperture = Rect::from_min_max(screen.min, pos2(score.x, keyboard.top()));
            let mut textures = crate::test_textures::FrameTextures::default();
            for detail in [
                "This synthetic product has a long localized display name.",
                "Cet article de test porte un nom long dans la liste des produits confirmes.",
                "\u{4ea7}\u{54c1}\u{6fc0}\u{6d3b}\u{786e}\u{8ba4}\u{6d4b}\u{8bd5}",
            ] {
                for row_count in [0, 4, 7] {
                    let mut measured = None;
                    let mut output = ctx.run_ui(egui::RawInput {
                        screen_rect: Some(screen), ..Default::default()
                    }, |ui| {
                        let s = 1.25;
                        let ts = s * text_scale_factor(native_text_scale_pct(ui.ctx()));
                        let width = 510.0 * s;
                        let pad = 24.0 * s;
                        let gap = 12.0 * s;
                        let inner = width - 2.0 * pad;
                        let button_w = (inner - gap) * 0.5;
                        let rows = (0..row_count).map(|index| (
                            format!("{index} {}", detail.repeat(3)),
                            w::font(15.0 * ts), Color32::WHITE, 0.0, 22.0 * s,
                        )).collect();
                        let body = ActivationBody::measure(ui.painter(), detail, Some(detail), rows,
                            inner, 29.0 * s, s, ts, true, None, Color32::WHITE, Color32::WHITE);
                        let footer = activation_button_height(ui.painter(), ["Activate", "Close"],
                            button_w, s, ts, 52.0 * s);
                        let geometry = ActivationGeometry::new(aperture, width, pad, footer, body.height, s, None);
                        let clip = geometry.body_at(geometry.card, pad);
                        let (primary, close) = geometry.buttons_at(geometry.card, pad, gap, button_w);
                        measured = Some((geometry.card, clip, primary, close, body.status.len(), body.height));
                    });
                    textures.finish(&mut output);
                    let (card, clip, primary, close, status_count, body_height) = measured.unwrap();
                    assert_eq!(status_count, row_count);
                    assert!(aperture.contains_rect(card));
                    assert!(activation_button_visible(true, primary, aperture));
                    assert!(activation_button_visible(true, close, aperture));
                    assert!(clip.bottom() <= primary.top() && clip.bottom() <= close.top());
                    assert!(close.bottom() <= keyboard.top());
                    if row_count == 7 && score.y == 540.0 {
                        assert!(body_height > clip.height(), "status has a real scroll range");
                    }
                }
            }
        }
    }

    #[test]
    fn m33c_only_definitive_invalid_receipt_allows_correcting_the_key() {
        use ActivationRejection::*;
        for (receipt, category) in [
            ("That key isn't valid", InvalidKey),
            ("You already own this product", Owned),
            ("That key has already been used", Used),
            ("Too many attempts. Try again in an hour", RateLimited),
            ("transport error containing fixture detail", Unconfirmed),
        ] {
            assert_eq!(ActivationRejection::from_receipt(receipt), category);
            let result = Err(receipt.to_owned());
            assert_eq!(activation_result_editable(Some(&result)), category == InvalidKey);
            if category == Unconfirmed { assert!(!category.label().contains("fixture detail")); }
        }
        for invalid in ["", "1234", "ABCDE!", "ABC DE", "-ABCDE", "ABCDE--12345"] {
            assert!(!valid_key_draft(invalid));
        }
        assert!(valid_key_draft("  ABCDE-12345  "));
    }

    #[test]
    fn close_and_account_change_wipe_draft() {
        let mut modal = ActivateProductModal::default();
        modal.open(1, 5);
        *modal.key_mut().unwrap() = "SECRET-KEY-12345".into();
        modal.on_disconnect_or_account_change(false);
        // Transient disconnect keeps modal open so offline banner is visible.
        assert!(modal.is_open());

        modal.on_disconnect_or_account_change(true);
        assert!(!modal.is_open());

        modal.open(2, 10);
        assert!(modal.key_mut().unwrap().is_empty());
    }

    #[test]
    fn m56n_invalid_receipt_same_frame_edit_then_back_cannot_spend_another_confirm() {
        // These words are deliberately not a product/license key. The
        // existing fixture's custom channel has no activation engine.
        let (client, mut commands) = fake_client();
        let mut modal = ActivateProductModal::default();
        modal.open(7, 10);
        modal.defer_gap7_osk();
        assert!(modal.open_deferred_osk(11));
        *modal.key_mut().unwrap() = "SYNTHETIC-NOT-A-PRODUCT-KEY".into();
        modal.on_osk_submit();
        assert!(commands.try_recv().is_err());
        assert!(modal.submit_with(&client, true, false, 12));
        assert!(matches!(commands.try_recv(), Ok(client::Command::ActivateKey { key })
            if key == "SYNTHETIC-NOT-A-PRODUCT-KEY"));
        assert!(commands.try_recv().is_err());

        // A local test receipt may arrive in the very same input frame.
        // Retry must retain the error until a real draft edit and must
        // not make that frame's already consumed activation reusable.
        let invalid = Err("That key isn't valid".into());
        modal.on_key_activated(&invalid);
        assert_eq!(modal.handle_press(Press::A, false, true, false, 12), ModalOutcome::OpenOsk);
        assert_eq!(modal.session.as_ref().unwrap().result.as_ref(), Some(&invalid));
        *modal.key_mut().unwrap() = "not a valid key!".into();
        modal.on_key_edited();
        modal.on_osk_submit();
        assert!(modal.session.as_ref().unwrap().result.is_none());
        assert!(!valid_key_draft(modal.key_mut().unwrap()));
        assert!(!modal.submit_with(&client, true, false, 12));
        // Use the same frame as the original command for the re-edited
        // locally syntax-eligible (still synthetic, not a real key) draft.
        assert!(modal.open_osk());
        *modal.key_mut().unwrap() = "SYNTHETIC-REPLACEMENT-NOT-A-KEY".into();
        modal.on_key_edited();
        modal.on_osk_submit();
        for _ in 0..3 {
            assert_eq!(modal.handle_press(Press::A, true, true, false, 12), ModalOutcome::None);
            assert!(!modal.submit_with(&client, true, false, 12));
        }
        assert!(modal.can_submit(true, false, 13), "only a distinct frame can offer confirm");
        assert!(commands.try_recv().is_err());

        // The user chooses B instead, not a second submission. Same-frame
        // Back repetition is still just one layer; even a stale confirm
        // cannot activate the now-closed keyboard's draft.
        assert!(modal.open_osk());
        let batch = [(Press::A, true), (Press::B, false), (Press::A, true)];
        assert!(modal.close_on_back(&batch, false, 13));
        assert!(modal.is_open() && !modal.osk_open());
        assert!(!modal.submit_with(&client, true, false, 13));
        assert!(modal.close_on_back(&batch, true, 13));
        assert!(modal.is_open());
        modal.on_key_activated(&Err("late synthetic failure".into()));
        assert!(modal.session.as_ref().unwrap().result.is_none());
        assert!(modal.close_on_back(&batch, false, 14));
        assert!(!modal.is_open());
        assert!(!modal.submit_with(&client, true, false, 14));
        modal.open(8, 15);
        assert!(modal.field_focused() && !modal.osk_open());
        assert!(modal.key_mut().unwrap().is_empty());
        assert!(modal.session.as_ref().unwrap().result.is_none());
        assert!(!modal.submit_with(&client, true, false, 16));
        assert!(commands.try_recv().is_err(), "only the original synthetic command reached the fake channel");
    }

    #[test]
    fn w53_activation_reject_edit_reconnect_keeps_draft_and_requires_fresh_confirm() {
        let (client, mut commands) = fake_client();
        let mut modal = ActivateProductModal::default();
        modal.open(7, 40);
        modal.defer_gap7_osk();
        assert!(modal.open_deferred_osk(41));
        *modal.key_mut().unwrap() = "SYNTHETIC-FIRST".into();
        modal.on_osk_submit();
        assert!(modal.submit_with(&client, true, false, 42));
        assert!(matches!(commands.try_recv(), Ok(client::Command::ActivateKey { key })
            if key == "SYNTHETIC-FIRST"));

        let invalid = Err("That key isn't valid".into());
        modal.on_key_activated(&invalid);
        assert_eq!(modal.handle_press(Press::A, false, true, false, 43), ModalOutcome::OpenOsk);
        assert_eq!(modal.session.as_ref().unwrap().result.as_ref(), Some(&invalid));
        assert_eq!(modal.key_mut().unwrap(), "SYNTHETIC-FIRST");

        modal.on_disconnect_or_account_change(false);
        modal.on_key_activated(&Ok(vec!["Old synthetic receipt".into()]));
        assert_eq!(modal.session.as_ref().unwrap().result.as_ref(), Some(&invalid));
        *modal.key_mut().unwrap() = "SYNTHETIC-SECOND".into();
        modal.on_key_edited();
        modal.on_osk_submit();

        let stale_online = modal.session.as_mut().unwrap().connection.observe(true);
        assert!(!stale_online, "disconnect must win over the stale online snapshot");
        assert!(!modal.can_submit(true, false, 44));
        assert!(!modal.session.as_mut().unwrap().connection.observe(false));
        assert_eq!(modal.key_mut().unwrap(), "SYNTHETIC-SECOND");
        assert!(modal.session.as_ref().unwrap().result.is_none());
        assert_eq!(modal.session.as_ref().unwrap().focused, ModalControl::Activate);
        assert!(modal.session.as_mut().unwrap().connection.observe(true));
        assert!(commands.try_recv().is_err(), "editing, retry and reconnect must not dispatch");

        assert_eq!(modal.handle_press(Press::A, false, true, false, 45), ModalOutcome::Submit);
        assert!(modal.submit_with(&client, true, false, 45));
        assert!(matches!(commands.try_recv(), Ok(client::Command::ActivateKey { key })
            if key == "SYNTHETIC-SECOND"));
        assert!(commands.try_recv().is_err());
    }

    #[test]
    fn w53_activation_closed_receipt_cannot_replace_fresh_visit_after_disconnect() {
        let (client, mut commands) = fake_client();
        let mut modal = ActivateProductModal::default();
        modal.open(7, 50);
        *modal.key_mut().unwrap() = "SYNTHETIC-PENDING".into();
        assert!(modal.submit_with(&client, true, false, 51));
        assert!(commands.try_recv().is_ok());

        modal.on_disconnect_or_account_change(false);
        assert!(modal.close_on_back(&[(Press::A, true), (Press::B, true)], true, 52));
        modal.open(7, 53);
        assert!(modal.is_busy() && modal.key_mut().is_none());
        modal.on_disconnect_or_account_change(false);
        modal.on_key_activated(&Ok(vec!["Old synthetic item".into()]));
        assert!(!modal.is_busy() && modal.field_focused());
        assert!(modal.session.as_ref().unwrap().result.is_none());
        assert!(modal.key_mut().unwrap().is_empty());

        *modal.key_mut().unwrap() = "SYNTHETIC-FRESH".into();
        modal.on_key_activated(&Err("That key isn't valid".into()));
        assert!(modal.session.as_ref().unwrap().result.is_none());
        assert_eq!(modal.key_mut().unwrap(), "SYNTHETIC-FRESH");
        assert!(!modal.session.as_mut().unwrap().connection.observe(false));
        assert!(modal.session.as_mut().unwrap().connection.observe(true));
        assert!(commands.try_recv().is_err(), "old receipts and reconnect must not dispatch");
        modal.on_disconnect_or_account_change(true);
        assert!(!modal.is_open() && !modal.is_busy());
        modal.open(8, 60);
        assert!(modal.field_focused());
        assert!(modal.key_mut().unwrap().is_empty());
    }
}
