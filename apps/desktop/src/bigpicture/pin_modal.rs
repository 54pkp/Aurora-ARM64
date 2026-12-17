//! Big Picture native gamepad Family View / Lock Screen PIN modal.
//!
//! Safety & UX invariants:
//! - Styled with [`SteamModalPalette`] under `ActiveSkin::SteamGameMode` and
//!   Aurora's theme tokens under `ActiveSkin::AuroraDefault`.
//! - Consumes `system::family_pin::{PinLockController, PinCode, PinInputKey,
//!   PinLockState, PinVerifyOutcome}` with salted SHA-256 verification and
//!   exponential cooldown backoff.
//! - Masked 4-6 dot entry indicator (vector circles, zero glyph tofu).
//! - Gamepad 3x4 numeric keypad (`1-9`, `Backspace`, `0`, `Cancel`) plus
//!   full-width `Confirm` button, all with `>= 48px` hit targets.
//! - `B` / `Esc` backspaces when digits are entered, or cancels cleanly when
//!   the entry buffer is empty.
//! - Opening-frame guard prevents a stale `A` / `Enter` press from activating
//!   a key on the frame the modal opens.
//! - Zero plaintext PIN retention: drafts are wiped on submit, cancel, close,
//!   and `Drop`, and `Debug` output is redacted.

use super::{
    BigPicture, Dir, Frame, Press,
    nav_sound::{self, Cue},
    paint,
    steam_skin_modals::SteamModalPalette,
    system::family_pin::{
        MAX_PIN_LEN, MIN_PIN_LEN, PinCode, PinInputKey, PinLockController, PinVerifyOutcome,
    },
};
use egui::{Align2, Color32, CornerRadius, Id, Rect, Sense, Stroke, StrokeKind, Ui, pos2, vec2};
use i18n::t;
use std::fmt;
use ui::{icons, widgets as w};

/// Minimum interactive keypad cell dimension in logical pixels.
pub(crate) const MIN_KEYPAD_CELL_PX: f32 = 48.0;

/// Purpose for opening the Family View PIN modal.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PinModalPurpose {
    Unlock,
    ConfigureNew,
    VerifyToDisable,
}

/// Outcome returned each frame by [`PinLockModal::show`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PinModalOutcome {
    Pending,
    Unlocked,
    Configured,
    Disabled,
    Cancelled,
}

/// Two-step state for [`PinModalPurpose::ConfigureNew`].
#[derive(Clone, PartialEq, Eq)]
enum ConfigureStage {
    EnterFirst,
    ConfirmSecond { first_digits: Vec<PinInputKey> },
}

/// Focusable cell in the 3x4 numeric keypad + Confirm row.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum KeypadCell {
    Digit(u8), // 0..=9
    Backspace,
    Cancel,
    Confirm,
}

impl KeypadCell {
    const GRID: [[Self; 3]; 4] = [
        [Self::Digit(1), Self::Digit(2), Self::Digit(3)],
        [Self::Digit(4), Self::Digit(5), Self::Digit(6)],
        [Self::Digit(7), Self::Digit(8), Self::Digit(9)],
        [Self::Backspace, Self::Digit(0), Self::Cancel],
    ];

    fn coords(self) -> (usize, usize) {
        match self {
            Self::Digit(1) => (0, 0),
            Self::Digit(2) => (0, 1),
            Self::Digit(3) => (0, 2),
            Self::Digit(4) => (1, 0),
            Self::Digit(5) => (1, 1),
            Self::Digit(6) => (1, 2),
            Self::Digit(7) => (2, 0),
            Self::Digit(8) => (2, 1),
            Self::Digit(9) => (2, 2),
            Self::Backspace => (3, 0),
            Self::Digit(0) => (3, 1),
            Self::Cancel => (3, 2),
            Self::Confirm => (4, 1),
            Self::Digit(_) => (0, 0),
        }
    }

    fn move_dir(self, dir: Dir) -> Self {
        let (row, col) = self.coords();
        match (self, dir) {
            (Self::Confirm, Dir::Up) => Self::Digit(0),
            (Self::Confirm, Dir::Left) => Self::Backspace,
            (Self::Confirm, Dir::Right) => Self::Cancel,
            (Self::Confirm, Dir::Down) => Self::Confirm,
            (_, Dir::Up) => {
                if row == 0 {
                    Self::GRID[0][col]
                } else {
                    Self::GRID[row - 1][col]
                }
            }
            (_, Dir::Down) => {
                if row >= 3 {
                    Self::Confirm
                } else {
                    Self::GRID[row + 1][col]
                }
            }
            (_, Dir::Left) => {
                if col == 0 {
                    Self::GRID[row][2]
                } else {
                    Self::GRID[row][col - 1]
                }
            }
            (_, Dir::Right) => {
                if col >= 2 {
                    Self::GRID[row][0]
                } else {
                    Self::GRID[row][col + 1]
                }
            }
        }
    }

    fn id(self) -> Id {
        Id::unique(("bp-pin-cell", self.coords()))
    }
}

/// Inline status message shown below the masked PIN dots.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PinFeedback {
    WrongAttempts { remaining: u32 },
    Cooldown { remaining_secs: u64 },
    ConfirmStepPrompt,
    ConfirmMismatch,
}

/// Native fullscreen gamepad PIN entry modal for Family View / Lock Screen.
pub(crate) struct PinLockModal {
    purpose: PinModalPurpose,
    stage: ConfigureStage,
    digits: Vec<PinInputKey>,
    focus: KeypadCell,
    opened_at_secs: u64,
    opened_frame: Option<u64>,
    pending_presses: Vec<(Press, bool)>,
    feedback: Option<PinFeedback>,
}

impl fmt::Debug for PinLockModal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PinLockModal")
            .field("purpose", &self.purpose)
            .field("digits_len", &self.digits.len())
            .field("digits", &"<redacted>")
            .field("confirm_stage", &matches!(self.stage, ConfigureStage::ConfirmSecond { .. }))
            .field("focus", &self.focus)
            .field("opened_at_secs", &self.opened_at_secs)
            .field("feedback", &self.feedback)
            .finish()
    }
}

impl Drop for PinLockModal {
    fn drop(&mut self) {
        self.wipe_draft();
    }
}

impl PinLockModal {
    /// Open a fresh Family View PIN modal for `purpose` at `now_secs`.
    pub(crate) fn open(purpose: PinModalPurpose, now_secs: u64) -> Self {
        Self {
            purpose,
            stage: ConfigureStage::EnterFirst,
            digits: Vec::with_capacity(MAX_PIN_LEN),
            focus: KeypadCell::Digit(1),
            opened_at_secs: now_secs,
            opened_frame: None,
            pending_presses: Vec::new(),
            feedback: None,
        }
    }

    /// Record the frame number when the modal was opened so stale `A` / `Enter`
    /// presses on that same frame cannot immediately activate a keypad cell.
    pub(crate) fn set_opened_frame(&mut self, frame: u64) {
        self.opened_frame = Some(frame);
    }

    /// Queue controller/keyboard [`Press`] events captured by `BigPicture::frame`.
    pub(crate) fn feed_presses(&mut self, presses: &[(Press, bool)], frame: u64) {
        let opened = *self.opened_frame.get_or_insert(frame);
        let armed = frame > opened;
        for &(press, from_keys) in presses {
            if !armed && matches!(press, Press::A) {
                continue;
            }
            self.pending_presses.push((press, from_keys));
        }
    }

    pub(crate) fn purpose(&self) -> PinModalPurpose {
        self.purpose
    }

    pub(crate) fn entered_len(&self) -> usize {
        self.digits.len()
    }

    pub(crate) fn focused_cell(&self) -> KeypadCell {
        self.focus
    }

    /// Overwrite and clear all buffered PIN digits so no plaintext remains in memory.
    pub(crate) fn wipe_draft(&mut self) {
        for slot in &mut self.digits {
            *slot = PinInputKey::Digit(0);
        }
        self.digits.clear();
        if let ConfigureStage::ConfirmSecond { first_digits } = &mut self.stage {
            for slot in first_digits.iter_mut() {
                *slot = PinInputKey::Digit(0);
            }
            first_digits.clear();
        }
        self.stage = ConfigureStage::EnterFirst;
    }

    fn wipe_current_digits(&mut self) {
        for slot in &mut self.digits {
            *slot = PinInputKey::Digit(0);
        }
        self.digits.clear();
    }

    /// Push a numeric digit (`0..=9`) into the entry buffer if below [`MAX_PIN_LEN`].
    pub(crate) fn push_digit(&mut self, digit: u8, ctrl: &PinLockController, now_secs: u64) -> bool {
        if digit > 9 || self.is_in_cooldown(ctrl, now_secs) {
            return false;
        }
        if self.digits.len() >= MAX_PIN_LEN {
            return false;
        }
        if let Some(key) = PinInputKey::digit(digit) {
            self.digits.push(key);
            if matches!(
                self.feedback,
                Some(PinFeedback::WrongAttempts { .. } | PinFeedback::ConfirmMismatch)
            ) {
                self.feedback = None;
            }
            if self.digits.len() == MAX_PIN_LEN {
                self.focus = KeypadCell::Confirm;
            }
            true
        } else {
            false
        }
    }

    /// Remove the last entered digit. Returns `true` if a digit was removed.
    pub(crate) fn backspace(&mut self) -> bool {
        if let Some(last) = self.digits.last_mut() {
            *last = PinInputKey::Digit(0);
            self.digits.pop();
            true
        } else {
            false
        }
    }

    /// Handle `B` / `Esc`: backspace if digits are present, otherwise cancel cleanly.
    pub(crate) fn handle_back(&mut self) -> PinModalOutcome {
        if self.backspace() {
            PinModalOutcome::Pending
        } else {
            self.wipe_draft();
            PinModalOutcome::Cancelled
        }
    }

    fn is_in_cooldown(&self, ctrl: &PinLockController, now_secs: u64) -> bool {
        !matches!(self.purpose, PinModalPurpose::ConfigureNew)
            && ctrl.remaining_cooldown_secs(now_secs) > 0
    }

    /// Submit the currently buffered 4..=6 digit PIN against `ctrl` at `now_secs`.
    pub(crate) fn submit(
        &mut self,
        ctrl: &mut PinLockController,
        now_secs: u64,
    ) -> PinModalOutcome {
        ctrl.tick(now_secs);
        if self.is_in_cooldown(ctrl, now_secs) {
            let remaining_secs = ctrl.remaining_cooldown_secs(now_secs).max(1);
            self.feedback = Some(PinFeedback::Cooldown { remaining_secs });
            self.wipe_current_digits();
            return PinModalOutcome::Pending;
        }
        if self.digits.len() < MIN_PIN_LEN {
            return PinModalOutcome::Pending;
        }
        let Ok(code) = PinCode::new(self.digits.clone()) else {
            self.wipe_current_digits();
            return PinModalOutcome::Pending;
        };

        match self.purpose {
            PinModalPurpose::Unlock => {
                self.wipe_draft();
                match ctrl.verify_pin(&code, now_secs) {
                    PinVerifyOutcome::Unlocked | PinVerifyOutcome::NotConfigured => {
                        self.feedback = None;
                        PinModalOutcome::Unlocked
                    }
                    PinVerifyOutcome::WrongPin {
                        attempts_until_cooldown,
                        ..
                    } => {
                        self.feedback = Some(PinFeedback::WrongAttempts {
                            remaining: attempts_until_cooldown,
                        });
                        PinModalOutcome::Pending
                    }
                    PinVerifyOutcome::WrongPinCooldown { cooldown_secs, .. } => {
                        self.feedback = Some(PinFeedback::Cooldown {
                            remaining_secs: cooldown_secs.max(1),
                        });
                        PinModalOutcome::Pending
                    }
                    PinVerifyOutcome::CooldownActive { remaining_secs } => {
                        self.feedback = Some(PinFeedback::Cooldown {
                            remaining_secs: remaining_secs.max(1),
                        });
                        PinModalOutcome::Pending
                    }
                }
            }
            PinModalPurpose::VerifyToDisable => {
                self.wipe_draft();
                match ctrl.verify_pin(&code, now_secs) {
                    PinVerifyOutcome::Unlocked | PinVerifyOutcome::NotConfigured => {
                        ctrl.clear_pin();
                        self.feedback = None;
                        PinModalOutcome::Disabled
                    }
                    PinVerifyOutcome::WrongPin {
                        attempts_until_cooldown,
                        ..
                    } => {
                        self.feedback = Some(PinFeedback::WrongAttempts {
                            remaining: attempts_until_cooldown,
                        });
                        PinModalOutcome::Pending
                    }
                    PinVerifyOutcome::WrongPinCooldown { cooldown_secs, .. } => {
                        self.feedback = Some(PinFeedback::Cooldown {
                            remaining_secs: cooldown_secs.max(1),
                        });
                        PinModalOutcome::Pending
                    }
                    PinVerifyOutcome::CooldownActive { remaining_secs } => {
                        self.feedback = Some(PinFeedback::Cooldown {
                            remaining_secs: remaining_secs.max(1),
                        });
                        PinModalOutcome::Pending
                    }
                }
            }
            PinModalPurpose::ConfigureNew => match &self.stage {
                ConfigureStage::EnterFirst => {
                    let first_digits = self.digits.clone();
                    self.wipe_current_digits();
                    self.stage = ConfigureStage::ConfirmSecond { first_digits };
                    self.feedback = Some(PinFeedback::ConfirmStepPrompt);
                    self.focus = KeypadCell::Digit(1);
                    PinModalOutcome::Pending
                }
                ConfigureStage::ConfirmSecond { first_digits } => {
                    let matched = *first_digits == self.digits;
                    if matched {
                        ctrl.set_pin(&code);
                        self.wipe_draft();
                        self.feedback = None;
                        PinModalOutcome::Configured
                    } else {
                        self.wipe_draft();
                        self.feedback = Some(PinFeedback::ConfirmMismatch);
                        self.focus = KeypadCell::Digit(1);
                        PinModalOutcome::Pending
                    }
                }
            },
        }
    }

    /// Process a single controller/keyboard [`Press`] against `ctrl` at `now_secs`.
    pub(crate) fn apply_press(
        &mut self,
        press: Press,
        ctrl: &mut PinLockController,
        now_secs: u64,
    ) -> (PinModalOutcome, Option<Cue>) {
        match press {
            Press::Move(dir) => {
                self.focus = self.focus.move_dir(dir);
                (PinModalOutcome::Pending, Some(Cue::FocusMove))
            }
            Press::B => {
                let outcome = self.handle_back();
                (outcome, Some(Cue::Back))
            }
            Press::X => {
                let removed = self.backspace();
                (
                    PinModalOutcome::Pending,
                    if removed { Some(Cue::Back) } else { None },
                )
            }
            Press::Y => {
                if self.digits.len() >= MIN_PIN_LEN {
                    let outcome = self.submit(ctrl, now_secs);
                    let cue = match outcome {
                        PinModalOutcome::Pending => Cue::Back,
                        _ => Cue::Confirm,
                    };
                    (outcome, Some(cue))
                } else {
                    (PinModalOutcome::Pending, None)
                }
            }
            Press::A => self.activate_cell(self.focus, ctrl, now_secs),
            _ => (PinModalOutcome::Pending, None),
        }
    }

    fn activate_cell(
        &mut self,
        cell: KeypadCell,
        ctrl: &mut PinLockController,
        now_secs: u64,
    ) -> (PinModalOutcome, Option<Cue>) {
        match cell {
            KeypadCell::Digit(d) => {
                let ok = self.push_digit(d, ctrl, now_secs);
                (
                    PinModalOutcome::Pending,
                    Some(if ok { Cue::Confirm } else { Cue::Back }),
                )
            }
            KeypadCell::Backspace => {
                let removed = self.backspace();
                (
                    PinModalOutcome::Pending,
                    if removed { Some(Cue::Back) } else { None },
                )
            }
            KeypadCell::Cancel => {
                self.wipe_draft();
                (PinModalOutcome::Cancelled, Some(Cue::Back))
            }
            KeypadCell::Confirm => {
                if self.digits.len() >= MIN_PIN_LEN {
                    let outcome = self.submit(ctrl, now_secs);
                    let cue = match outcome {
                        PinModalOutcome::Pending => Cue::Back,
                        _ => Cue::Confirm,
                    };
                    (outcome, Some(cue))
                } else {
                    (PinModalOutcome::Pending, Some(Cue::Back))
                }
            }
        }
    }

    /// Render the fullscreen PIN modal, handle gamepad/keyboard/pointer input,
    /// and return the current [`PinModalOutcome`].
    pub(crate) fn show(
        &mut self,
        bp: &mut super::BigPicture,
        ui: &mut Ui,
        f: &Frame,
        ctrl: &mut PinLockController,
        now_secs: u64,
    ) -> PinModalOutcome {
        ctrl.tick(now_secs);
        let ctx = ui.ctx().clone();
        let frame_nr = ctx.cumulative_frame_nr();
        let opened_frame = *self.opened_frame.get_or_insert(frame_nr);
        let armed = frame_nr > opened_frame;

        // Refresh cooldown countdown feedback and request 1 Hz repaint while cooling down.
        let cooldown_secs = if matches!(self.purpose, PinModalPurpose::ConfigureNew) {
            0
        } else {
            ctrl.remaining_cooldown_secs(now_secs)
        };
        if cooldown_secs > 0 {
            self.feedback = Some(PinFeedback::Cooldown {
                remaining_secs: cooldown_secs,
            });
            ctx.request_repaint_after(std::time::Duration::from_millis(500));
        } else if matches!(self.feedback, Some(PinFeedback::Cooldown { .. })) {
            self.feedback = None;
        }

        let nav_policy = ctx
            .data(|d| d.get_temp::<nav_sound::PlaybackPolicy>(Id::unique("aurora_nav_sound_policy")))
            .unwrap_or(nav_sound::PlaybackPolicy {
                ui_nav_sounds: f.app.prefs.ui_nav_sounds,
                do_not_disturb: f.app.prefs.do_not_disturb,
                system_muted: bp.sys_status.volume_muted,
                volume_percent: bp.sys_status.volume_percent,
            });

        // 1. Process queued controller/keyboard directional/button presses.
        let presses = std::mem::take(&mut self.pending_presses);
        for (press, _) in presses {
            let (outcome, cue) = self.apply_press(press, ctrl, now_secs);
            if let Some(c) = cue {
                nav_sound::play_with_policy(c, nav_policy);
            }
            if outcome != PinModalOutcome::Pending {
                ctx.request_repaint();
                return outcome;
            }
        }

        // 2. Also accept direct physical keyboard digits (0-9) and Backspace when armed.
        if armed {
            let mut key_digits = Vec::new();
            let mut key_backspace = false;
            ctx.input(|i| {
                for ev in &i.events {
                    let egui::Event::Key {
                        key,
                        pressed: true,
                        repeat: false,
                        modifiers,
                        ..
                    } = *ev
                    else {
                        continue;
                    };
                    if modifiers.ctrl || modifiers.alt || modifiers.command {
                        continue;
                    }
                    let digit = match key {
                        egui::Key::Num0 => Some(0),
                        egui::Key::Num1 => Some(1),
                        egui::Key::Num2 => Some(2),
                        egui::Key::Num3 => Some(3),
                        egui::Key::Num4 => Some(4),
                        egui::Key::Num5 => Some(5),
                        egui::Key::Num6 => Some(6),
                        egui::Key::Num7 => Some(7),
                        egui::Key::Num8 => Some(8),
                        egui::Key::Num9 => Some(9),
                        egui::Key::Backspace => {
                            key_backspace = true;
                            None
                        }
                        _ => None,
                    };
                    if let Some(d) = digit {
                        key_digits.push(d);
                    }
                }
            });
            for d in key_digits {
                let ok = self.push_digit(d, ctrl, now_secs);
                nav_sound::play_with_policy(if ok { Cue::Confirm } else { Cue::Back }, nav_policy);
                ctx.request_repaint();
            }
            if key_backspace && self.backspace() {
                nav_sound::play_with_policy(Cue::Back, nav_policy);
                ctx.request_repaint();
            }
        }

        // 3. Paint modal card & 3x4 keypad + Confirm button.
        let screen = ui.max_rect();
        let s = sanitize_scale(f.s);
        let steam = bp.is_steam_skin();
        let palette = SteamModalPalette::steam_deck();
        let t_theme = &f.t;

        let backdrop_col = if steam {
            palette.backdrop
        } else {
            Color32::from_rgba_unmultiplied(6, 10, 14, 196)
        };
        let card_bg = if steam { palette.card_surface } else { t_theme.surface };
        let card_border = if steam { palette.card_border } else { t_theme.border };
        let header_fg = if steam { palette.header_text } else { t_theme.text };
        let body_fg = if steam { palette.body_text } else { t_theme.text_dim };
        let btn_fill = if steam { palette.button_fill } else { t_theme.raised };
        let btn_fg = if steam { palette.button_text } else { t_theme.text };
        let focus_fill = if steam { palette.button_focused_fill } else { Color32::WHITE };
        let focus_fg = if steam { palette.button_focused_text } else { Color32::from_rgb(0x0e, 0x14, 0x1b) };
        let accent = if steam { palette.accent_blue } else { t_theme.accent };
        let danger = if steam { palette.destructive_accent } else { t_theme.danger };
        let disabled_fill = if steam { palette.disabled_fill } else { t_theme.bg };
        let disabled_fg = if steam { palette.disabled_text } else { t_theme.text_dim };

        let p = ui.painter().with_clip_rect(screen);
        p.rect_filled(screen, CornerRadius::ZERO, backdrop_col);

        let cell_h = (52.0 * s).max(MIN_KEYPAD_CELL_PX);
        let gap = (10.0 * s).max(6.0);
        let pad = (24.0 * s).max(16.0);
        let max_card_w = (screen.width() - pad * 2.0).max(260.0);
        let card_w = (440.0 * s).min(max_card_w);
        let keypad_h = cell_h * 4.0 + gap * 3.0;
        let confirm_h = (50.0 * s).max(MIN_KEYPAD_CELL_PX);
        let header_block_h = 132.0 * s;
        let desired_h = pad * 2.0 + header_block_h + keypad_h + gap * 1.5 + confirm_h;
        let max_card_h = (screen.height() - pad * 2.0).max(240.0);
        let card_h = desired_h.min(max_card_h);
        let card = Rect::from_center_size(screen.center(), vec2(card_w, card_h));

        let card_radius = CornerRadius::same(if steam { 8 } else { 14 });
        p.rect_filled(card, card_radius, card_bg);
        p.rect_stroke(card, card_radius, Stroke::new(1.0, card_border), StrokeKind::Inside);

        let inner = card.shrink(pad);
        let mut y = inner.top();

        // Title row with Lock icon.
        let title_text = match self.purpose {
            PinModalPurpose::Unlock => t!("Unlock Family View"),
            PinModalPurpose::ConfigureNew => t!("Set Family View PIN"),
            PinModalPurpose::VerifyToDisable => t!("Family View PIN"),
        };
        let title_line = format!("{}  {}", icons::LOCK, title_text);
        paint::line(
            &p,
            pos2(inner.center().x, y + 14.0 * s),
            Align2::CENTER_CENTER,
            &title_line,
            w::font_bold(22.0 * s),
            header_fg,
            inner.width(),
        );
        y += 34.0 * s;

        // Subtitle prompt.
        let subtitle = match (self.purpose, &self.stage) {
            (PinModalPurpose::ConfigureNew, ConfigureStage::ConfirmSecond { .. }) => {
                t!("Confirm")
            }
            _ => t!("Enter your 4-6 digit PIN to unlock"),
        };
        paint::line(
            &p,
            pos2(inner.center().x, y + 10.0 * s),
            Align2::CENTER_CENTER,
            subtitle,
            w::font(15.0 * s),
            body_fg,
            inner.width(),
        );
        y += 28.0 * s;

        // Masked 4-6 dot entry indicator (vector circles, zero glyph tofu).
        let dot_r = (8.0 * s).clamp(5.0, 14.0);
        let dot_stride = (32.0 * s).clamp(20.0, 44.0);
        let total_dots_w = dot_stride * (MAX_PIN_LEN.saturating_sub(1) as f32);
        let dots_start_x = inner.center().x - total_dots_w * 0.5;
        let dots_y = y + dot_r + 6.0 * s;
        for idx in 0..MAX_PIN_LEN {
            let cx = dots_start_x + idx as f32 * dot_stride;
            let center = pos2(cx, dots_y);
            let filled = idx < self.digits.len();
            if filled {
                p.circle_filled(center, dot_r, accent);
            } else {
                let stroke_col = if idx < MIN_PIN_LEN {
                    body_fg
                } else {
                    card_border
                };
                p.circle_stroke(center, dot_r, Stroke::new(1.5, stroke_col));
            }
        }
        y = dots_y + dot_r + 12.0 * s;

        // Feedback line (wrong attempts remaining / cooldown countdown / confirm mismatch).
        let feedback_text: Option<(String, Color32)> = match self.feedback {
            Some(PinFeedback::WrongAttempts { remaining }) => Some((
                t!("Incorrect PIN. {n} attempts remaining.", n = remaining),
                danger,
            )),
            Some(PinFeedback::Cooldown { remaining_secs }) => Some((
                t!(
                    "Too many incorrect attempts. Try again in {secs}s.",
                    secs = remaining_secs.max(1)
                ),
                danger,
            )),
            Some(PinFeedback::ConfirmMismatch) => {
                Some((t!("Incorrect PIN. {n} attempts remaining.", n = 0), danger))
            }
            Some(PinFeedback::ConfirmStepPrompt) => {
                Some((t!("Enter your 4-6 digit PIN to unlock").to_owned(), accent))
            }
            None => None,
        };
        if let Some((msg, col)) = feedback_text {
            paint::line(
                &p,
                pos2(inner.center().x, y + 10.0 * s),
                Align2::CENTER_CENTER,
                &msg,
                w::font_semibold(14.0 * s),
                col,
                inner.width(),
            );
        }
        y += 28.0 * s;

        // 3x4 numeric keypad grid (>= 48px cells).
        let available_keypad_h = (inner.bottom() - y - confirm_h - gap * 1.5).max(cell_h * 2.0);
        let eff_cell_h = ((available_keypad_h - gap * 3.0) / 4.0)
            .min(cell_h)
            .max(MIN_KEYPAD_CELL_PX);
        let cell_w = ((inner.width() - gap * 2.0) / 3.0).max(MIN_KEYPAD_CELL_PX);
        let cell_radius = CornerRadius::same(if steam { 6 } else { 10 });
        let locked_out = cooldown_secs > 0;

        let mut clicked_cell: Option<KeypadCell> = None;
        for (r_idx, row) in KeypadCell::GRID.iter().enumerate() {
            for (c_idx, &cell) in row.iter().enumerate() {
                let rect = Rect::from_min_size(
                    pos2(
                        inner.left() + c_idx as f32 * (cell_w + gap),
                        y + r_idx as f32 * (eff_cell_h + gap),
                    ),
                    vec2(cell_w, eff_cell_h),
                );
                let enabled = match cell {
                    KeypadCell::Digit(_) => !locked_out && self.digits.len() < MAX_PIN_LEN,
                    KeypadCell::Backspace => !self.digits.is_empty(),
                    KeypadCell::Cancel => true,
                    KeypadCell::Confirm => !locked_out && self.digits.len() >= MIN_PIN_LEN,
                };
                let resp = ui.interact(rect, cell.id(), Sense::click());
                if resp.hovered() && enabled {
                    self.focus = cell;
                }
                if resp.clicked() && armed {
                    self.focus = cell;
                    clicked_cell = Some(cell);
                }
                let focused = self.focus == cell;
                let (fill, fg) = if !enabled && !focused {
                    (disabled_fill, disabled_fg)
                } else if focused {
                    (focus_fill, focus_fg)
                } else {
                    (btn_fill, btn_fg)
                };
                p.rect_filled(rect, cell_radius, fill);
                if focused {
                    p.rect_stroke(
                        rect,
                        cell_radius,
                        Stroke::new(2.0, accent),
                        StrokeKind::Outside,
                    );
                }
                let label: &str = match cell {
                    KeypadCell::Digit(d) => PinInputKey::Digit(d).label(),
                    KeypadCell::Backspace => icons::ARROW_LEFT,
                    KeypadCell::Cancel => t!("Cancel"),
                    KeypadCell::Confirm => t!("Confirm"),
                };
                let font = match cell {
                    KeypadCell::Digit(_) => w::font_bold(22.0 * s),
                    KeypadCell::Backspace => w::font(20.0 * s),
                    _ => w::font_semibold(16.0 * s),
                };
                paint::line(
                    &p,
                    rect.center(),
                    Align2::CENTER_CENTER,
                    label,
                    font,
                    fg,
                    rect.width() - 8.0 * s,
                );
            }
        }

        // Full-width Confirm button below the 3x4 keypad (>= 48px height).
        let confirm_y = y + 4.0 * eff_cell_h + 3.0 * gap + gap * 1.25;
        let confirm_rect = Rect::from_min_size(
            pos2(inner.left(), confirm_y),
            vec2(inner.width(), confirm_h),
        );
        let confirm_enabled = !locked_out && self.digits.len() >= MIN_PIN_LEN;
        let confirm_resp = ui.interact(confirm_rect, KeypadCell::Confirm.id(), Sense::click());
        if confirm_resp.hovered() && confirm_enabled {
            self.focus = KeypadCell::Confirm;
        }
        if confirm_resp.clicked() && armed {
            self.focus = KeypadCell::Confirm;
            clicked_cell = Some(KeypadCell::Confirm);
        }
        let confirm_focused = self.focus == KeypadCell::Confirm;
        let (c_fill, c_fg) = if !confirm_enabled {
            (disabled_fill, disabled_fg)
        } else if confirm_focused {
            (focus_fill, focus_fg)
        } else {
            (accent, Color32::WHITE)
        };
        p.rect_filled(confirm_rect, cell_radius, c_fill);
        if confirm_focused {
            p.rect_stroke(
                confirm_rect,
                cell_radius,
                Stroke::new(2.0, accent),
                StrokeKind::Outside,
            );
        }
        let confirm_label = format!("{}  {}", icons::CHECK, t!("Confirm"));
        paint::line(
            &p,
            confirm_rect.center(),
            Align2::CENTER_CENTER,
            &confirm_label,
            w::font_bold(17.0 * s),
            c_fg,
            confirm_rect.width() - 12.0 * s,
        );

        if let Some(cell) = clicked_cell {
            let (outcome, cue) = self.activate_cell(cell, ctrl, now_secs);
            if let Some(c) = cue {
                nav_sound::play_with_policy(c, nav_policy);
            }
            ctx.request_repaint();
            return outcome;
        }

        if armed
            && ctx.input(|i| {
                i.pointer.primary_clicked()
                    && i.pointer
                        .interact_pos()
                        .is_some_and(|pos| screen.contains(pos) && !card.contains(pos))
            })
        {
            self.wipe_draft();
            nav_sound::play_with_policy(Cue::Back, nav_policy);
            ctx.request_repaint();
            return PinModalOutcome::Cancelled;
        }

        PinModalOutcome::Pending
    }
}

fn sanitize_scale(scale: f32) -> f32 {
    if scale.is_finite() && scale > 0.0 {
        scale.clamp(0.5, 3.0)
    } else {
        1.0
    }
}

/// Current wall-clock seconds since UNIX epoch for PIN cooldown tracking.
pub(crate) fn current_unix_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bigpicture::system::family_pin::{LockScreenPolicy, PinLockRecord, PinLockState};

    fn configured_controller(pin: &str) -> PinLockController {
        let code = PinCode::from_digits(pin).expect("valid pin");
        let rec = PinLockRecord::with_salt(&code, "0011223344556677", LockScreenPolicy::default());
        PinLockController::from_record(rec)
    }

    #[test]
    fn digit_entry_caps_at_six_and_moves_focus_to_confirm() {
        let ctrl = configured_controller("1234");
        let mut modal = PinLockModal::open(PinModalPurpose::Unlock, 100);
        for d in 1..=6 {
            assert!(modal.push_digit(d, &ctrl, 100));
        }
        assert_eq!(modal.entered_len(), MAX_PIN_LEN);
        assert_eq!(modal.focused_cell(), KeypadCell::Confirm);
        // 7th digit is rejected cleanly.
        assert!(!modal.push_digit(7, &ctrl, 100));
        assert_eq!(modal.entered_len(), MAX_PIN_LEN);
    }

    #[test]
    fn backspace_and_cancel_behave_cleanly_with_zero_retention() {
        let ctrl = configured_controller("1234");
        let mut modal = PinLockModal::open(PinModalPurpose::Unlock, 100);
        assert!(modal.push_digit(1, &ctrl, 100));
        assert!(modal.push_digit(2, &ctrl, 100));
        assert_eq!(modal.entered_len(), 2);

        // First B backspaces instead of cancelling.
        assert_eq!(modal.handle_back(), PinModalOutcome::Pending);
        assert_eq!(modal.entered_len(), 1);
        assert_eq!(modal.handle_back(), PinModalOutcome::Pending);
        assert_eq!(modal.entered_len(), 0);
        // B when empty cancels cleanly.
        assert_eq!(modal.handle_back(), PinModalOutcome::Cancelled);
        assert_eq!(modal.entered_len(), 0);
        assert!(modal.digits.is_empty());
    }

    #[test]
    fn wrong_pin_decrements_attempts_and_engages_cooldown_with_zero_retention() {
        let mut ctrl = configured_controller("2468");
        let mut modal = PinLockModal::open(PinModalPurpose::Unlock, 1_000);

        // Attempt 1 (wrong): 2 attempts remaining before cooldown.
        for d in [1, 1, 1, 1] {
            assert!(modal.push_digit(d, &ctrl, 1_000));
        }
        assert_eq!(modal.submit(&mut ctrl, 1_000), PinModalOutcome::Pending);
        assert_eq!(modal.entered_len(), 0, "draft must be cleared after submit");
        assert_eq!(
            modal.feedback,
            Some(PinFeedback::WrongAttempts { remaining: 2 })
        );

        // Attempt 2 (wrong): 1 attempt remaining.
        for d in [2, 2, 2, 2] {
            assert!(modal.push_digit(d, &ctrl, 1_001));
        }
        assert_eq!(modal.submit(&mut ctrl, 1_001), PinModalOutcome::Pending);
        assert_eq!(
            modal.feedback,
            Some(PinFeedback::WrongAttempts { remaining: 1 })
        );

        // Attempt 3 (wrong): triggers 5s cooldown.
        for d in [3, 3, 3, 3] {
            assert!(modal.push_digit(d, &ctrl, 1_002));
        }
        assert_eq!(modal.submit(&mut ctrl, 1_002), PinModalOutcome::Pending);
        assert_eq!(
            modal.feedback,
            Some(PinFeedback::Cooldown { remaining_secs: 5 })
        );
        assert!(matches!(ctrl.state(), PinLockState::CooldownUntil(1_007)));

        // Digits are rejected during active cooldown.
        assert!(!modal.push_digit(2, &ctrl, 1_004));

        // After cooldown expires, correct PIN unlocks cleanly.
        for d in [2, 4, 6, 8] {
            assert!(modal.push_digit(d, &ctrl, 1_008));
        }
        assert_eq!(modal.submit(&mut ctrl, 1_008), PinModalOutcome::Unlocked);
        assert_eq!(modal.entered_len(), 0);
        assert_eq!(ctrl.state(), PinLockState::Unlocked);
    }

    #[test]
    fn configure_new_requires_matching_confirmation_and_wipes_draft() {
        let mut ctrl = PinLockController::unconfigured();
        let mut modal = PinLockModal::open(PinModalPurpose::ConfigureNew, 500);

        // Enter 4-digit PIN first time.
        for d in [4, 3, 2, 1] {
            assert!(modal.push_digit(d, &ctrl, 500));
        }
        assert_eq!(modal.submit(&mut ctrl, 500), PinModalOutcome::Pending);
        assert_eq!(modal.entered_len(), 0);
        assert!(matches!(modal.stage, ConfigureStage::ConfirmSecond { .. }));

        // Mismatch resets to EnterFirst and wipes draft.
        for d in [9, 9, 9, 9] {
            assert!(modal.push_digit(d, &ctrl, 501));
        }
        assert_eq!(modal.submit(&mut ctrl, 501), PinModalOutcome::Pending);
        assert_eq!(modal.entered_len(), 0);
        assert!(matches!(modal.stage, ConfigureStage::EnterFirst));
        assert!(!ctrl.is_configured());

        // Matching 6-digit PIN configures controller.
        for d in [1, 2, 3, 4, 5, 6] {
            assert!(modal.push_digit(d, &ctrl, 502));
        }
        assert_eq!(modal.submit(&mut ctrl, 502), PinModalOutcome::Pending);
        for d in [1, 2, 3, 4, 5, 6] {
            assert!(modal.push_digit(d, &ctrl, 503));
        }
        assert_eq!(modal.submit(&mut ctrl, 503), PinModalOutcome::Configured);
        assert!(ctrl.is_configured());
        assert_eq!(modal.entered_len(), 0);
        assert!(matches!(modal.stage, ConfigureStage::EnterFirst));
    }

    #[test]
    fn verify_to_disable_clears_pin_and_redacts_debug() {
        let mut ctrl = configured_controller("9876");
        let mut modal = PinLockModal::open(PinModalPurpose::VerifyToDisable, 200);
        for d in [9, 8, 7, 6] {
            assert!(modal.push_digit(d, &ctrl, 200));
        }
        let dbg = format!("{modal:?}");
        assert!(dbg.contains("<redacted>"));
        assert!(!dbg.contains("9876"));

        assert_eq!(modal.submit(&mut ctrl, 200), PinModalOutcome::Disabled);
        assert!(!ctrl.is_configured());
        assert_eq!(ctrl.state(), PinLockState::Unlocked);
        assert_eq!(modal.entered_len(), 0);
    }
}
