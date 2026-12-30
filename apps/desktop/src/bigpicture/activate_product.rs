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
fn valid_key_draft(raw: &str) -> bool {
    let key = raw.trim();
    key.bytes().filter(u8::is_ascii_alphanumeric).count() >= MIN_KEY_LEN
        && key.split('-').all(|group| !group.is_empty() && group.bytes().all(|b| b.is_ascii_alphanumeric()))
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
            && !matches!(self.result.as_ref(), Some(Ok(_)))
            && self.field_enter_frame != Some(frame)
            && valid_key_draft(&self.key)
            && online
            && !demo
            && self.armed(frame)
    }

    fn can_retry_entry(&self) -> bool {
        self.gap7_entry && !self.busy && matches!(self.result.as_ref(), Some(Err(_)))
    }

    // Retry always means "edit"; it must never silently resubmit the old key.
    fn retry_entry(&mut self) -> bool {
        if !self.can_retry_entry() { return false }
        self.result = None;
        self.focused = ModalControl::KeyField;
        self.osk_open = true;
        true
    }

    fn move_focus(&mut self, dir: Dir) {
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
                if !self.busy {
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
                        if self.busy {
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
        self.session = Some(Session::new(owner, frame));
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
        if s.busy {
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
        if let Some(s) = self.session.as_mut() {
            s.osk_open = false;
            s.focused = ModalControl::Activate;
        }
    }

    /// Clear any previous error/result banner when the user edits the key text.
    pub(crate) fn on_key_edited(&mut self) {
        if let Some(s) = self.session.as_mut() {
            if !s.busy {
                s.result = None;
            }
        }
    }

    /// Mutable access to the key draft while open and not currently activating.
    pub(crate) fn key_mut(&mut self) -> Option<&mut String> {
        if self.outstanding { return None; }
        let s = self.session.as_mut()?;
        if s.busy {
            None
        } else {
            Some(&mut s.key)
        }
    }

    /// Observe `client::Event::KeyActivated`.
    pub(crate) fn on_key_activated(&mut self, result: &Result<Vec<String>, String>) {
        if !std::mem::take(&mut self.outstanding) { return; }
        if let Some(s) = self.session.as_mut().filter(|s| s.busy) {
            s.busy = false;
            s.result = Some(result.clone());
            if result.is_ok() {
                crate::login::wipe_secret(&mut s.key);
                s.focused = ModalControl::Cancel;
            } else if s.gap7_entry {
                s.focused = ModalControl::Activate; // the explicit "Retry" editor action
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
        if self.outstanding && press != Press::B { return ModalOutcome::None; }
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
    let osk_is_open = session.osk_open && !busy;
    let focused = session.focused;
    let key_text = session.key.clone();
    let result_clone = session.result.clone();
    let is_activated = matches!(result_clone, Some(Ok(_)));

    let s = f.s;
    let t = &f.t;
    let steam_skin = f.is_steam_skin();
    let palette = SteamModalPalette::steam_deck();

    // Compute available vertical area, lifting the card above the OSK when open.
    let osk_h = if osk_is_open {
        osk::overlay_height(screen, s, &bp.osk)
    } else {
        0.0
    };
    let avail_bottom = (screen.bottom() - osk_h).max(screen.top() + 260.0 * s);
    let avail_rect = Rect::from_min_max(screen.min, pos2(screen.right(), avail_bottom));

    // Measure card geometry.
    let max_card_w = (screen.width() - 2.0 * f.pad).max(320.0 * s);
    // Only use the compact sheet when the docked keyboard leaves room for all real controls.
    let compact = reference.filter(|&u| osk_is_open && avail_rect.height() >= 530.0*u
        && (screen.height()-osk_h) >= 530.0*u && result_clone.is_none() && online && !demo && !busy);
    let card_w = if steam_skin {
        super::steam_ui::modals::confirm_card_width(screen, s)
    } else { max_card_w.min(720.0 * s) };
    let inner_pad = compact.map_or(28.0*s, |u| 54.0*u);
    let inner_w = (card_w - inner_pad * 2.0).max(200.0 * s);

    let header_h = compact.map_or(56.0*s, |u| 87.0*u);
    let subtitle_h = compact.map_or(46.0*s, |_| 0.0);
    let before_field = compact.map_or(10.0*s, |_| 0.0);
    let after_field = compact.map_or(14.0*s, |u| 14.0*u);
    let field_h = compact.map_or(56.0*s, |u| 76.0*u).max(paint::MIN_HIT_TARGET_PX);
    let status_h = compute_status_height(&result_clone, online, demo, busy, &key_text, s);
    let btn_h = compact.map_or(if steam_skin { zoo::BUTTON_HEIGHT_CSS * s } else { 52.0 * s }, |u| 76.0*u)
        .max(paint::MIN_HIT_TARGET_PX);
    let total_h = (inner_pad * 2.0
        + header_h
        + subtitle_h
        + before_field
        + field_h
        + after_field
        + status_h
        + compact.map_or(16.0*s, |u| 17.0*u)
        + btn_h)
        .min((avail_rect.height() - 28.0 * s).max(260.0 * s));

    let center_y = compact.map_or(avail_rect.center().y, |u|
        (avail_rect.bottom() - 89.0*u - total_h*0.5).max(avail_rect.top()+total_h*0.5));
    let card = Rect::from_center_size(pos2(avail_rect.center().x,center_y), vec2(card_w, total_h));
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
            card.height().to_bits(), btn_h.to_bits(), status_h.to_bits(),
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
    let p = ui.painter().clone();

    let left_x = card.left() + inner_pad;
    let mut y = card.top() + inner_pad;

    let accent = if steam_skin { SpPalette::BLUE_8 } else { t.accent };
    let header_fg = if steam_skin { SpPalette::HIGH_EMPHASIS } else { t.text };
    let body_fg = if steam_skin { SpPalette::FIELD_LABEL } else { t.text_dim };
    let error_fg = if steam_skin { SpPalette::DESTRUCTIVE_RED } else { t.danger };
    let success_fg = if steam_skin { SpPalette::PLAY_GREEN } else { t.play };

    // Keep ordinary layouts intact; the compact key sheet has a single title and live input.
    if compact.is_some() {
        if steam_skin {
            zoo::paint_zoo_line(&p, pos2(left_x, y + header_h * 0.38), Align2::LEFT_CENTER, t!("Enter your product code"), zoo::ZooTypeStyle::HeadingEmphasis, inner_w, s);
        } else {
            paint::line(&p, pos2(left_x,y+header_h*0.38), Align2::LEFT_CENTER,
                t!("Enter your product code"), w::font_bold(24.0*s), header_fg, inner_w);
        }
    } else {
        p.text(
            pos2(left_x, y + header_h * 0.5),
            Align2::LEFT_CENTER,
            icons::KEY,
            w::font(30.0 * s),
            accent,
        );
        let title_str = if retry { t!("Product activation failed") } else { t!("Activate a product on Steam") };
        if steam_skin {
            zoo::paint_zoo_line(
                &p,
                pos2(left_x + 42.0 * s, y + header_h * 0.5),
                Align2::LEFT_CENTER,
                title_str,
                zoo::ZooTypeStyle::HeadingEmphasis,
                (inner_w - 42.0 * s).max(40.0),
                s,
            );
        } else {
            paint::line(
                &p,
                pos2(left_x + 42.0 * s, y + header_h * 0.5),
                Align2::LEFT_CENTER,
                title_str,
                w::font_bold(24.0 * s),
                header_fg,
                (inner_w - 42.0 * s).max(40.0),
            );
        }
    }
    y += header_h;

    // Subtitle.
    if compact.is_none() {
        paint::wrapped(
            &p,
            pos2(left_x, y),
            t!("Enter a product key from a retail box, a bundle or a gift email."),
            w::font(16.0 * s),
            body_fg,
            inner_w,
            2,
        );
    }
    y += subtitle_h + before_field;

    // Key input field.
    let field_rect = Rect::from_min_size(pos2(left_x, y), vec2(inner_w, field_h));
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
    let icon_pad = 42.0 * s;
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
        pos2(field_rect.left() + zoo::TEXT_INPUT_PAD_X_CSS * s, field_rect.top() + 6.0 * s),
        pos2((field_rect.right() - icon_pad).max(field_rect.left() + 24.0 * s), field_rect.bottom() - 6.0 * s),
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
        w::font_semibold(20.0 * s),
        &field_theme,
        f.now,
        (field_focused || osk_is_open) && !busy,
        bp.osk.caret,
        bp.osk.selected_all,
    );
    bp.osk.field_rect = Some(field_rect);

    let field_resp = ui.interact(field_rect, key_field_id(), Sense::click());
    let field_ready = !steam_skin || affirmative_visible(d01_ready, field_rect, card.intersect(ui.clip_rect()).intersect(screen));
    if field_resp.hovered() && armed && !osk_is_open && field_ready {
        if let Some(sess) = bp.activate_product.session.as_mut() {
            sess.focused = ModalControl::KeyField;
        }
    }
    if field_resp.clicked() && armed && !busy && field_ready {
        if bp.activate_product.open_osk() {
            bp.osk.reset_focus();
            nav_sound::play_with_policy(Cue::Confirm, nav_sounds);
            ui.ctx().request_repaint();
        }
    }

    y += field_h + after_field;

    // Inline status / validation / result area.
    if status_h > 0.0 {
        let status_y = y;
        if busy && online && !demo {
            let spinner_rect = Rect::from_min_size(pos2(left_x, status_y + 2.0 * s), vec2(22.0 * s, 22.0 * s));
            ui.scope_builder(egui::UiBuilder::new().max_rect(spinner_rect), |ui| {
                ui.add(egui::Spinner::new().size(20.0 * s).color(accent));
            });
            paint::line(
                &p,
                pos2(left_x + 30.0 * s, status_y + 13.0 * s),
                Align2::LEFT_CENTER,
                t!("Activating…"),
                w::font_medium(16.0 * s),
                accent,
                (inner_w - 30.0 * s).max(40.0),
            );
        } else if demo {
            paint::line(
                &p,
                pos2(left_x, status_y + 13.0 * s),
                Align2::LEFT_CENTER,
                &format!("{}  {}", icons::WARNING, t!("Product key activation is unavailable in Demo mode.")),
                w::font_medium(15.5 * s),
                error_fg,
                inner_w,
            );
        } else if !online {
            paint::line(
                &p,
                pos2(left_x, status_y + 13.0 * s),
                Align2::LEFT_CENTER,
                &format!("{}  {}", icons::WARNING, t!("Offline — connect to Steam to activate a product key.")),
                w::font_medium(15.5 * s),
                error_fg,
                inner_w,
            );
        } else if let Some(Ok(items)) = &result_clone {
            let mut ry = status_y;
            paint::line(
                &p,
                pos2(left_x, ry + 12.0 * s),
                Align2::LEFT_CENTER,
                &format!("{}  {}", icons::CHECK, t!("Activated!")),
                w::font_semibold(16.5 * s),
                success_fg,
                inner_w,
            );
            ry += 26.0 * s;
            for item in items.iter().take(4) {
                paint::line(
                    &p,
                    pos2(left_x + 12.0 * s, ry + 10.0 * s),
                    Align2::LEFT_CENTER,
                    &format!("•  {item}"),
                    w::font(15.0 * s),
                    header_fg,
                    (inner_w - 12.0 * s).max(40.0),
                );
                ry += 22.0 * s;
            }
        } else if let Some(Err(err)) = &result_clone {
            paint::wrapped(
                &p,
                pos2(left_x, status_y),
                &format!("{}  {}", icons::WARNING, i18n::tr_dyn(err)),
                w::font_medium(15.5 * s),
                error_fg,
                inner_w,
                2,
            );
        } else if !key_text.trim().is_empty() && !valid_key_draft(&key_text) {
            paint::line(
                &p,
                pos2(left_x, status_y + 13.0 * s),
                Align2::LEFT_CENTER,
                if key_text.trim().len() < MIN_KEY_LEN { t!("Enter at least 5 characters.") } else { t!("Enter a product key from a retail box, a bundle or a gift email.") },
                w::font(15.0 * s),
                body_fg,
                inner_w,
            );
        }
    }

    // Action buttons row pinned near the bottom of the card.
    let btn_y = (card.bottom() - inner_pad - btn_h).max(y + 8.0 * s);
    let btn_gap = compact.map_or(14.0*s, |u| 53.0*u);
    let btn_w = ((inner_w - btn_gap) * 0.5).max(110.0 * s);

    let act_rect = Rect::from_min_size(pos2(left_x, btn_y), vec2(btn_w, btn_h));
    let cancel_rect = Rect::from_min_size(pos2(left_x + btn_w + btn_gap, btn_y), vec2(btn_w, btn_h));

    let act_label = if retry { t!("Retry") } else if busy { t!("Activating…") } else { t!("Activate") };
    let cancel_label = if is_activated { t!("Close") } else { t!("Cancel") };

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
    );

    let act_ready = !steam_skin || affirmative_visible(d01_ready, act_rect, card.intersect(ui.clip_rect()).intersect(screen));
    let mut pointer_submit = false;
    let mut pointer_close = dismissed_outside && armed;
    if !osk_is_open {
        let act_resp = ui.interact(act_rect, activate_btn_id(), Sense::click());
        if act_resp.hovered() && armed && act_ready {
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

        let cancel_resp = ui.interact(cancel_rect, cancel_btn_id(), Sense::click());
        if cancel_resp.hovered() && armed {
            if let Some(sess) = bp.activate_product.session.as_mut() {
                sess.focused = ModalControl::Cancel;
            }
        }
        if cancel_resp.clicked() && armed {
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
    if (controller_submit || pointer_submit) && !pointer_close && (!steam_skin || act_ready) {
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

fn compute_status_height(
    result: &Option<Result<Vec<String>, String>>,
    online: bool,
    demo: bool,
    busy: bool,
    key: &str,
    s: f32,
) -> f32 {
    if busy || demo || !online {
        return 30.0 * s;
    }
    match result {
        Some(Ok(items)) => 28.0 * s + items.len().min(4) as f32 * 22.0 * s,
        Some(Err(_)) => 44.0 * s,
        None => {
            if !key.trim().is_empty() && !valid_key_draft(key) {
                28.0 * s
            } else {
                0.0
            }
        }
    }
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
        zoo::paint_zoo_button(p, rect, label, state, s);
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
    paint::line(
        p,
        rect.center(),
        Align2::CENTER_CENTER,
        label,
        w::font_semibold(17.5 * s),
        fg,
        (rect.width() - 20.0 * s).max(16.0),
    );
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
        assert!(!affirmative_visible(true,target,card.intersect(Rect::from_min_max(card.min,point))));
    }


    fn fake_client() -> (client::Client, tokio::sync::mpsc::UnboundedReceiver<client::Command>) {
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        (client::Client::from_sender(tx), rx)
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
        modal.on_key_activated(&Err("simulated rejection".into()));
        assert!(matches!(modal.session.as_ref().unwrap().result, Some(Err(_))));
        assert_eq!(modal.handle_press(Press::A, false, true, false, 14), ModalOutcome::OpenOsk);
        assert!(modal.osk_open());
        assert!(modal.session.as_ref().unwrap().result.is_none());
        assert!(rx.try_recv().is_err()); // the real error -> Retry action only edits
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
        assert!(modal.key_mut().unwrap().is_empty());
        assert!(!modal.submit_with(&client, true, false, 103));
        modal.on_key_activated(&Err("late result".into()));
        assert!(modal.is_activated());
        assert!(rx.try_recv().is_err());
        assert_eq!(modal.session.as_ref().unwrap().focused, ModalControl::Cancel);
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
}
