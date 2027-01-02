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
//! - Physical B / Escape cancels before other input in the same frame. In
//!   Quick-PIN mode D-pad Right or the on-screen B enters a stored B symbol.
//! - Opening-frame guard prevents a stale `A` / `Enter` press from activating
//!   a key on the frame the modal opens.
//! - Zero plaintext PIN retention: drafts are wiped on submit, cancel, close,
//!   and `Drop`, and `Debug` output is redacted.

use super::{
    Dir, Frame, Press,
    nav_sound::{self, Cue},
    paint,
    steam_skin_modals::SteamModalPalette,
    system::family_pin::{
        MAX_PIN_LEN, MIN_PIN_LEN, MandatoryPinChallenge, PinCode, PinInputKey,
        LockScreenPolicy, PinLockController, PinSessionScope, PinVerifyOutcome,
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

/// Only the presentation identifies the mandatory device lock. The same
/// controller/challenge still owns all verification and dismissal rules.
pub(super) fn pin_modal_title(purpose: PinModalPurpose, mandatory: bool) -> &'static str {
    match purpose {
        PinModalPurpose::Unlock if mandatory => t!("Lock screen"),
        PinModalPurpose::Unlock => t!("Unlock Family View"),
        PinModalPurpose::ConfigureNew => t!("Set Family View PIN"),
        PinModalPurpose::VerifyToDisable => t!("Remove PIN"),
    }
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

/// Input mode for the Family View PIN modal.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum PinInputMode {
    /// Traditional 3x4 numeric keypad (`0..=9`).
    #[default]
    Numeric,
    /// Steam Deck Quick-PIN gamepad button sequence (`A/B/X/Y/LB/RB/LT/RT`).
    QuickPin,
}

impl PinInputMode {
    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Numeric => t!("Numeric keypad (0-9)"),
            Self::QuickPin => t!("Quick-PIN (Gamepad buttons)"),
        }
    }

    pub(crate) const fn toggled(self) -> Self {
        match self {
            Self::Numeric => Self::QuickPin,
            Self::QuickPin => Self::Numeric,
        }
    }
}

/// The same key closes ordinary modals but only clears a mandatory entry.
pub(in crate::bigpicture) fn pin_cancel_label(mandatory: bool) -> &'static str {
    if mandatory { t!("Clear") } else { t!("Cancel") }
}

/// Shared presentation only. Describe the actual purpose, stage and input
/// mode; never derive permission or PIN validity from this text.
pub(crate) fn pin_purpose_prompt(
    purpose: PinModalPurpose, confirm_second_stage: bool, mode: PinInputMode,
) -> &'static str {
    use PinInputMode::{Numeric, QuickPin};
    use PinModalPurpose::{ConfigureNew, Unlock, VerifyToDisable};

    match (purpose, confirm_second_stage, mode) {
        (ConfigureNew, false, Numeric) => t!("Choose a 4-6 digit PIN"),
        (ConfigureNew, false, QuickPin) => t!("Choose 4-6 controller buttons for your PIN"),
        (ConfigureNew, true, Numeric) => t!("Repeat the same digits to confirm"),
        (ConfigureNew, true, QuickPin) => t!("Repeat the same controller buttons to confirm"),
        (Unlock, _, Numeric) => t!("Enter your 4-6 digit PIN to unlock"),
        (Unlock, _, QuickPin) => t!("Enter your controller-button PIN to unlock"),
        (VerifyToDisable, _, Numeric) => t!("Enter your 4-6 digit PIN to remove it"),
        (VerifyToDisable, _, QuickPin) => t!("Enter your controller-button PIN to remove it"),
    }
}

/// Focusable cell in the 3x4 numeric keypad + mode switch + Confirm row.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum KeypadCell {
    SwitchMode,
    Digit(u8), // 0..=9
    Backspace,
    Cancel,
    Confirm,
}

impl KeypadCell {
    pub(in crate::bigpicture) const GRID: [[Self; 3]; 4] = [
        [Self::Digit(1), Self::Digit(2), Self::Digit(3)],
        [Self::Digit(4), Self::Digit(5), Self::Digit(6)],
        [Self::Digit(7), Self::Digit(8), Self::Digit(9)],
        [Self::Backspace, Self::Digit(0), Self::Cancel],
    ];

    const QUICK_PIN_GRID: [[PinInputKey; 4]; 2] = [
        [PinInputKey::A, PinInputKey::B, PinInputKey::X, PinInputKey::Y],
        [PinInputKey::Lb, PinInputKey::Rb, PinInputKey::Lt, PinInputKey::Rt],
    ];

    fn coords(self) -> (usize, usize) {
        match self {
            Self::SwitchMode => (5, 1),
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
            (Self::SwitchMode, Dir::Down) => Self::Digit(2),
            (Self::SwitchMode, Dir::Left) => Self::Digit(1),
            (Self::SwitchMode, Dir::Right) => Self::Digit(3),
            (Self::SwitchMode, Dir::Up) => Self::SwitchMode,
            (Self::Confirm, Dir::Up) => Self::Digit(0),
            (Self::Confirm, Dir::Left) => Self::Backspace,
            (Self::Confirm, Dir::Right) => Self::Cancel,
            (Self::Confirm, Dir::Down) => Self::Confirm,
            (_, Dir::Up) => {
                if row == 0 {
                    Self::SwitchMode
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

    fn is_recovery_action(self) -> bool {
        matches!(self, Self::Backspace | Self::Cancel)
    }

    fn focusable(self, mode: PinInputMode, entered: usize, cooldown: bool) -> bool {
        match self {
            Self::SwitchMode | Self::Cancel => true,
            Self::Digit(_) => mode == PinInputMode::Numeric && !cooldown && entered < MAX_PIN_LEN,
            Self::Backspace => entered > 0,
            Self::Confirm => !cooldown && entered >= MIN_PIN_LEN,
        }
    }

    fn move_to_focusable(self, dir: Dir, entered: usize, cooldown: bool) -> Self {
        if cooldown && self == Self::SwitchMode && matches!(dir, Dir::Down) {
            // The disabled central column cannot otherwise reach Cancel.
            return Self::Cancel;
        }
        let mut next = self;
        // The whole keypad has 14 cells; bound even a fully blocked cycle.
        for _ in 0..14 {
            let step = next.move_dir(dir);
            if step == next || step == self {
                break;
            }
            if step.focusable(PinInputMode::Numeric, entered, cooldown) {
                return step;
            }
            next = step;
        }
        self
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
    IncompleteEntry,
    ConfirmMismatch,
    ProtectionRetained,
}

/// A PIN record is device-local. A successful unlock, its draft and its input
/// queue are not portable to another signed-in session (even for the same ID).
pub(crate) fn retire_session(bp: &mut super::BigPicture) {
    let open = bp.pin_modal_open();
    bp.retire_pin_session();
    bp.pin_pending_toast = None;
    if open {
        bp.focus.current = None;
        bp.focus.by_pointer = false;
    }
}

/// A modal-owned Clear exclusively claims its input frame. If another primary
/// gesture was already down, discard that gesture through its release frame.
#[derive(Default)]
struct PinClearBatch {
    claimed_frame: Option<u64>,
    draining_pointer: bool,
    pointer_blocked_frame: Option<u64>,
}

impl PinClearBatch {
    fn claimed(&self, frame: u64) -> bool {
        self.claimed_frame == Some(frame)
    }

    fn accepts_input(&self, frame: u64, armed: bool) -> bool {
        armed && !self.claimed(frame)
    }

    fn claim(&mut self, frame: u64, primary_down: bool) -> bool {
        if self.claimed(frame) {
            return false;
        }
        self.claimed_frame = Some(frame);
        self.draining_pointer |= primary_down;
        true
    }

    fn blocks_pointer(&mut self, frame: u64, primary_down: bool) -> bool {
        if self.claimed(frame) || self.pointer_blocked_frame == Some(frame) {
            return true;
        }
        if !self.draining_pointer {
            return false;
        }
        self.draining_pointer = primary_down;
        self.pointer_blocked_frame = Some(frame);
        true
    }
}

/// The modal input owner tracks the actual visible surface independently of
/// painter/widget IDs. A geometry/DPR change can repaint the same widget
/// without making previously buffered symbols or controls current again.
#[derive(Clone, Copy, PartialEq)]
struct PinEntrySurface {
    body: Rect,
    footer: Rect,
    scale: f32,
    pixels_per_point: f32,
    steam: bool,
}

impl PinEntrySurface {
    fn new(body: Rect, footer: Rect, scale: f32, pixels_per_point: f32, steam: bool) -> Option<Self> {
        let valid_rect = |r: Rect| r.is_positive()
            && [r.min.x, r.min.y, r.max.x, r.max.y].into_iter().all(f32::is_finite);
        (valid_rect(body) && valid_rect(footer) && scale.is_finite() && scale > 0.0
            && pixels_per_point.is_finite() && pixels_per_point > 0.0)
            .then_some(Self { body, footer, scale, pixels_per_point, steam })
    }
}

/// Confirm is a review of the draft that was visible when the gesture began.
/// A separate edit while the pointer is held invalidates only pointer
/// Confirm, through the release frame, without taking away Back or Clear.
#[derive(Default)]
struct PinHeldConfirm {
    draining: bool,
    blocked_frame: Option<u64>,
}

impl PinHeldConfirm {
    fn reviewed(&mut self, frame: u64, primary_down: bool, other_edit: bool) -> bool {
        if self.blocked_frame == Some(frame) {
            return false;
        }
        self.draining |= primary_down && other_edit;
        if self.draining {
            self.draining = primary_down;
            self.blocked_frame = Some(frame);
            return false;
        }
        true
    }
}

/// Rendering can observe expiry between two input batches. Cooldown itself is
/// owned by the controller; this only requires a fresh presentation/gesture.
#[derive(Default)]
struct PinCooldownReentry {
    saw_cooldown: bool,
    awaiting_neutral: bool,
    neutral_frame: Option<u64>,
}

impl PinCooldownReentry {
    fn observe_cooldown(&mut self) {
        self.saw_cooldown = true;
        self.awaiting_neutral = true;
        self.neutral_frame = None;
    }

    /// (may enter on the repainted layout, rotate host input generation).
    fn present(&mut self, frame: u64, cooldown: bool, neutral: bool) -> (bool, bool) {
        if cooldown {
            self.observe_cooldown();
            // Keep ordinary Back/mode/focus navigation; the controller and
            // disabled presentation still reject all PIN entry.
            return (true, false);
        }
        let rotate = std::mem::take(&mut self.saw_cooldown);
        if self.awaiting_neutral && neutral {
            self.awaiting_neutral = false;
            self.neutral_frame = Some(frame);
        }
        (!self.awaiting_neutral && self.neutral_frame != Some(frame), rotate)
    }
}

/// A verified roster identity for the *return target* only. An unavailable
/// shared library must not make two different verified families look equal.
#[derive(Clone, Copy, PartialEq, Eq)]
struct PinFamilyView {
    family_id: Option<u64>,
    role: model::FamilyRole,
}

impl PinFamilyView {
    fn current(state: &client::State) -> Option<Self> {
        let owner = client::family::viewer(state)?;
        let status = state.family.as_ref()?.as_ref().ok()?;
        (state.online() && client::family::status_matches_viewer(owner, status)).then(|| Self {
            family_id: status.family.as_ref().map(|family| family.id),
            role: status.role,
        })
    }
}

/// Negative-only lease for the current entry draft. Cloud membership never
/// grants device unlocks or licenses; a changed target only invalidates input.
#[derive(Clone, PartialEq, Eq)]
struct PinDraftScope {
    family: Option<PinFamilyView>,
    connection: Option<client::family::FamilyGuardScope>,
    // Family discovery may be absent on both sides of a transport change.
    // This is an independent negative-only observation, never an unlock grant.
    online: bool,
    connection_attempt: Option<u64>,
    connection_attempt_floor: u64,
    roster: Vec<(model::SteamId, i32, u64)>,
    visit: u64,
    playing: Option<model::AppId>,
    playing_revision: u64,
    launching: Option<model::AppId>,
    policy: LockScreenPolicy,
    configured: bool,
}

impl PinDraftScope {
    fn current(state: &client::State, visit: u64, ctrl: &PinLockController) -> Self {
        let family = PinFamilyView::current(state);
        let mut roster = Vec::new();
        if family.is_some()
            && let Some(group) = state.family.as_ref().and_then(|status| status.as_ref().ok())
                .and_then(|status| status.family.as_ref())
        {
            roster.extend(group.members.iter().map(|member| {
                (member.steam_id, member.role.to_steam(), member.joined)
            }));
            roster.sort_unstable();
        }
        Self {
            family,
            connection: client::family::family_guard_scope(state),
            online: state.online(),
            connection_attempt: state.connection_attempt,
            connection_attempt_floor: state.connection_attempt_floor,
            roster,
            visit,
            playing: state.playing,
            playing_revision: state.playing_revision,
            launching: state.launching,
            policy: ctrl.policy(),
            configured: ctrl.is_configured(),
        }
    }
}

/// The covered launcher focus is safe to retain only in this exact visit.
#[derive(Clone, Copy)]
struct PinReturnOrigin {
    session: Option<PinSessionScope>,
    family: Option<PinFamilyView>,
    visit: u64,
    viewport: egui::ViewportId,
    focus: Option<Id>,
}

impl PinReturnOrigin {
    fn same_visit(self, current: Self) -> bool {
        self.session.is_some()
            && self.session == current.session
            && self.family == current.family
            && self.visit == current.visit
            && self.viewport == egui::ViewportId::ROOT
            && self.viewport == current.viewport
    }

    fn still_covers(self, current: Self) -> bool {
        self.same_visit(current) && self.focus.is_some() && self.focus == current.focus
    }
}

/// Display-only identity for the currently explained error/attempt. The
/// cooldown countdown text can tick without repositioning a user's reading.
#[derive(Clone, Copy, PartialEq, Eq)]
struct PinFeedbackPresentation {
    ready: bool,
    kind: Option<std::mem::Discriminant<PinFeedback>>,
    wrong_remaining: Option<u32>,
    error_started_at: Option<std::time::Instant>,
}

impl PinFeedbackPresentation {
    fn new(ready: bool, feedback: Option<PinFeedback>, error_started_at: Option<std::time::Instant>) -> Self {
        let wrong_remaining = match feedback {
            Some(PinFeedback::WrongAttempts { remaining }) => Some(remaining),
            _ => None,
        };
        Self {
            ready,
            kind: feedback.map(|value| std::mem::discriminant(&value)),
            wrong_remaining,
            error_started_at,
        }
    }

    // The Steam feedback painter owns this layer-local scroll cache. Its
    // geometry identity intentionally excludes the text and attempt. Reset
    // that presentation cache when the host retires or replaces an error,
    // rather than re-keying the keypad or granting any input.
    fn reset_if_replaced(
        self, previous: &mut Option<Self>, ctx: &egui::Context, layer: egui::LayerId,
    ) {
        if *previous != Some(self) {
            let key = Id::new(("bp-pin-feedback-offset", layer));
            ctx.data_mut(|data| data.remove::<(Id, f32)>(key));
            *previous = Some(self);
        }
    }
}

/// Native fullscreen gamepad PIN entry modal for Family View / Lock Screen.
pub(crate) struct PinLockModal {
    purpose: PinModalPurpose,
    input_mode: PinInputMode,
    stage: ConfigureStage,
    digits: Vec<PinInputKey>,
    focus: KeypadCell,
    opened_at_secs: u64,
    opened_frame: Option<u64>,
    pending_presses: Vec<(Press, bool)>,
    // The discarded batch is still evidence of input on this presentation.
    observed_press_frame: Option<u64>,
    clear_batch: PinClearBatch,
    held_confirm: PinHeldConfirm,
    entry_surface: Option<PinEntrySurface>,
    controller_count: Option<usize>,
    cooldown_reentry: PinCooldownReentry,
    feedback: Option<PinFeedback>,
    feedback_presentation: Option<PinFeedbackPresentation>,
    /// Display-only monotonic clock. Never used for PIN verification or cooldown.
    error_started_at: Option<std::time::Instant>,
    persist_to_disk: bool,
    persist_path: Option<std::path::PathBuf>,
    status_notice: Option<&'static str>,
    bound_owner: Option<model::SteamId>,
    /// Local presentation identity, not an unlock grant. Offline epoch zero
    /// remains usable, but a replacement login cannot reuse a shown draft.
    presented_login: Option<(model::SteamId, u64)>,
    mandatory: Option<MandatoryPinChallenge>,
    mandatory_input_fenced: bool,
    mandatory_release_frame: Option<u64>,
    // IDs only: never keep entered symbols, credentials or paths in the bookmark.
    opener: Option<(usize, Id, Id)>,
    guide_opener: Option<super::menu::GuidePinOpener>,
    guide_cancel_requested: bool,
    return_origin: Option<PinReturnOrigin>,
    draft_scope: Option<PinDraftScope>,
    last_visible_frame: Option<u64>,
    entry_inert: bool,
}

impl fmt::Debug for PinLockModal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PinLockModal")
            .field("purpose", &self.purpose)
            .field("input_mode", &self.input_mode)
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
    pub(super) fn remember_guide_opener(&mut self, opener: super::menu::GuidePinOpener) {
        // Only attach to the just-opened ordinary Unlock prompt, never to
        // settings configuration, a replacement challenge or stale UI.
        if self.purpose == PinModalPurpose::Unlock && self.mandatory.is_none()
            && self.opened_frame.is_none() && self.opener.is_none() && self.guide_opener.is_none()
        {
            self.guide_opener = Some(opener);
        }
    }

    fn take_cancelled_guide(&mut self, outcome: PinModalOutcome) -> Option<super::menu::GuidePinOpener> {
        if outcome == PinModalOutcome::Pending {
            return None;
        }
        let opener = self.guide_opener.take();
        let explicit_cancel = std::mem::take(&mut self.guide_cancel_requested);
        (outcome == PinModalOutcome::Cancelled && explicit_cancel && self.mandatory.is_none())
            .then_some(opener).flatten()
    }

    /// Open a fresh Family View PIN modal for `purpose` at `now_secs`.
    pub(crate) fn open(purpose: PinModalPurpose, now_secs: u64) -> Self {
        let initial_focus = match purpose {
            PinModalPurpose::VerifyToDisable => KeypadCell::Cancel,
            PinModalPurpose::Unlock | PinModalPurpose::ConfigureNew => KeypadCell::Digit(1),
        };
        Self {
            purpose,
            input_mode: PinInputMode::Numeric,
            stage: ConfigureStage::EnterFirst,
            digits: Vec::with_capacity(MAX_PIN_LEN),
            focus: initial_focus,
            opened_at_secs: now_secs,
            opened_frame: None,
            pending_presses: Vec::new(),
            observed_press_frame: None,
            clear_batch: PinClearBatch::default(),
            held_confirm: PinHeldConfirm::default(),
            entry_surface: None,
            controller_count: None,
            cooldown_reentry: PinCooldownReentry::default(),
            feedback: None,
            feedback_presentation: None,
            error_started_at: None,
            persist_to_disk: !cfg!(test),
            persist_path: None,
            status_notice: None,
            opener: None,
            guide_opener: None,
            guide_cancel_requested: false,
            return_origin: None,
            draft_scope: None,
            last_visible_frame: None,
            entry_inert: false,
            bound_owner: None,
            presented_login: None,
            mandatory: None,
            mandatory_input_fenced: true,
            mandatory_release_frame: None,
        }
    }

    pub(crate) fn open_mandatory(challenge: MandatoryPinChallenge, now_secs: u64) -> Self {
        let mut modal = Self::open(PinModalPurpose::Unlock, now_secs);
        modal.bound_owner = Some(challenge.scope.owner);
        modal.mandatory = Some(challenge);
        modal.mandatory_input_fenced = true;
        modal
    }

    pub(crate) fn mandatory_challenge(&self) -> Option<MandatoryPinChallenge> { self.mandatory }

    pub(crate) fn retire_entry(&mut self) {
        self.wipe_draft();
        self.feedback_presentation = None;
        // Attempt copy belongs to the retired draft. Keep policy feedback:
        // cooldown expiry still needs its prior witness after a skipped paint.
        self.feedback = self.feedback.filter(|&feedback| {
            matches!(
                feedback,
                PinFeedback::Cooldown { .. } | PinFeedback::ProtectionRetained
            )
        });
        self.pending_presses.clear();
        self.clear_batch = PinClearBatch::default();
        self.held_confirm = PinHeldConfirm::default();
        self.reset_entry_focus();
        self.return_origin = None;
        self.guide_opener = None;
        self.guide_cancel_requested = false;
        // Retirement is a fresh-input boundary for ordinary modals too.
        self.mandatory_input_fenced = true;
        self.mandatory_release_frame = None;
    }

    /// The host witnessed a real wake even if focus and frame numbers did
    /// not change. Retire the old presentation without deciding lock policy.
    pub(super) fn retire_entry_after_wake(&mut self) {
        self.retire_entry();
        self.opener = None;
        self.opened_frame = None;
    }

    fn replace_draft_scope(&mut self, current: PinDraftScope) -> bool {
        let changed = self.draft_scope.as_ref().is_some_and(|old| old != &current);
        self.draft_scope = Some(current);
        if changed {
            self.retire_entry();
        }
        changed
    }

    fn observe_entry_surface(&mut self, frame: u64, surface: PinEntrySurface) -> bool {
        let changed = self.entry_surface.replace(surface).is_some_and(|old| old != surface);
        if changed {
            // This is still the same visit. Retire the draft and its focus,
            // not the existing return bookmark, which is checked on Back.
            let origin = self.return_origin;
            self.retire_entry();
            self.return_origin = origin;
            self.observed_press_frame = Some(frame);
        }
        changed
    }

    /// A changed controller inventory is only a reason to discard input.
    /// It must never decide access or reset the controller's cooldown.
    fn observe_controller_count(&mut self, count: usize) -> bool {
        let changed = self.controller_count.replace(count).is_some_and(|old| old != count);
        if changed {
            self.retire_controller_entry(count);
        }
        changed
    }

    pub(super) fn retire_controller_entry(&mut self, count: usize) {
        self.controller_count = Some(count);
        // The same page's existing return target is still subject to its
        // normal owner/visit checks. Only the temporary entry is retired.
        let origin = self.return_origin;
        self.retire_entry();
        self.return_origin = origin;
    }

    /// A skipped ROOT frame, hidden/clipped view or focus loss may leave old
    /// input queued. Inert frames cannot retain either configuration step.
    fn observe_entry_visibility(&mut self, frame: u64, visible: bool) -> bool {
        let retire = if visible {
            let gap = self.last_visible_frame.is_some_and(|previous| {
                frame < previous || frame > previous.saturating_add(1)
            });
            self.last_visible_frame = Some(frame);
            self.entry_inert = false;
            gap
        } else {
            let first_loss = !self.entry_inert;
            self.last_visible_frame = None;
            self.entry_surface = None;
            self.entry_inert = true;
            first_loss
        };
        if retire {
            self.retire_entry();
        }
        retire
    }

    #[cfg(test)]
    pub(crate) fn input_mode(&self) -> PinInputMode {
        self.input_mode
    }

    /// Toggle between Numeric (`0-9`) and Steam Deck Quick-PIN (`A/B/X/Y/LB/RB/LT/RT`) modes.
    pub(crate) fn toggle_input_mode(&mut self) {
        self.input_mode = self.input_mode.toggled();
        self.focus = match self.input_mode {
            PinInputMode::Numeric => KeypadCell::Digit(1),
            PinInputMode::QuickPin => KeypadCell::SwitchMode,
        };
    }

    #[cfg(test)]
    pub(crate) fn set_input_mode(&mut self, mode: PinInputMode) {
        self.input_mode = mode;
        self.focus = KeypadCell::Digit(1);
    }

    /// Last localized status notice emitted by the modal (e.g. after saving a PIN).
    pub(crate) fn status_notice(&self) -> Option<&'static str> {
        self.status_notice
    }

    #[cfg(test)]
    pub(crate) fn set_persist_path(&mut self, path: std::path::PathBuf) {
        self.persist_path = Some(path);
        self.persist_to_disk = true;
    }

    fn persist_controller(&self, ctrl: &PinLockController) -> Option<std::io::Result<()>> {
        if let Some(path) = &self.persist_path {
            Some(ctrl.save_to_path(path))
        } else if self.persist_to_disk {
            Some(ctrl.save_to_disk())
        } else {
            None
        }
    }

    /// Keep verification, cooldown and the current session independent of I/O.
    /// The receipt carries only localized status; never log the record or error payload.
    fn persist_with_notice(&mut self, ctrl: &PinLockController, success: Option<&'static str>) {
        self.status_notice = match self.persist_controller(ctrl) {
            Some(Err(err)) => {
                tracing::warn!(kind = ?err.kind(), "failed to persist family PIN state");
                match self.purpose {
                    PinModalPurpose::ConfigureNew | PinModalPurpose::VerifyToDisable =>
                        Some(t!("Settings applied for this session, but failed to save to disk.")),
                    PinModalPurpose::Unlock => None,
                }
            }
            Some(Ok(())) | None => success,
        };
    }

    pub(crate) fn remember_settings_row(&mut self, owner: model::SteamId, section: usize, opener: Id, after_change: Id) {
        if self.mandatory.is_some() { return; }
        // Capture the click's authenticated owner before the first modal frame.
        self.bound_owner = Some(owner);
        self.opener = Some((section, opener, after_change));
    }

    fn return_row(&mut self, outcome: PinModalOutcome) -> Option<(usize, Id)> {
        if outcome == PinModalOutcome::Pending { return None }
        self.opener.take().map(|(section, opener, after_change)| {
            (section, if outcome == PinModalOutcome::Cancelled { opener } else { after_change })
        })
    }

    /// No key/pointer action on the old opening or neutral/release frame.
    fn mandatory_frame_armed(&mut self, frame: u64, mut armed: bool, neutral: bool) -> (bool, bool) {
        let mut released = false;
        if self.mandatory_input_fenced {
            if armed && neutral {
                self.mandatory_input_fenced = false;
                self.mandatory_release_frame = Some(frame);
                released = true;
            }
            armed = false;
        }
        if self.mandatory_release_frame == Some(frame) { armed = false; }
        (armed, released)
    }

    /// Queue controller/keyboard [`Press`] events captured by `BigPicture::frame`.
    pub(crate) fn feed_presses(&mut self, presses: &[(Press, bool)], frame: u64) {
        let opened = *self.opened_frame.get_or_insert(frame);
        // Record before the quarantine drops entries; an empty queue is not
        // proof that the controller was neutral on the current frame.
        if !presses.is_empty() { self.observed_press_frame = Some(frame); }
        let armed = frame > opened;
        if (self.mandatory.is_some() && !armed) || self.mandatory_input_fenced
            || self.mandatory_release_frame == Some(frame) {
            self.pending_presses.clear();
            return;
        }
        for &(press, from_keys) in presses {
            if !armed && matches!(press, Press::A) {
                continue;
            }
            self.pending_presses.push((press, from_keys));
        }
    }

    fn entry_neutral(&self, frame: u64, keyboard_pointer_neutral: bool) -> bool {
        keyboard_pointer_neutral && self.observed_press_frame != Some(frame)
            && self.pending_presses.is_empty()
    }

    #[cfg(test)]
    pub(crate) fn entered_len(&self) -> usize {
        self.digits.len()
    }

    #[cfg(test)]
    pub(crate) fn focused_cell(&self) -> KeypadCell {
        self.focus
    }

    /// Overwrite and clear all buffered PIN digits so no plaintext remains in memory.
    pub(crate) fn wipe_draft(&mut self) {
        self.error_started_at = None;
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

    /// Push any valid [`PinInputKey`] (numeric digit `0..=9` or Quick-PIN button)
    /// into the entry buffer if below [`MAX_PIN_LEN`].
    pub(crate) fn push_key(
        &mut self,
        key: PinInputKey,
        ctrl: &PinLockController,
        now_secs: u64,
    ) -> bool {
        if !key.is_valid() || self.is_in_cooldown(ctrl, now_secs) {
            return false;
        }
        if self.digits.len() >= MAX_PIN_LEN {
            return false;
        }
        self.digits.push(key);
        self.clear_entry_error();
        if self.digits.len() == MAX_PIN_LEN {
            self.focus = KeypadCell::Confirm;
        }
        true
    }

    /// Push a numeric digit (`0..=9`) into the entry buffer if below [`MAX_PIN_LEN`].
    pub(crate) fn push_digit(&mut self, digit: u8, ctrl: &PinLockController, now_secs: u64) -> bool {
        PinInputKey::digit(digit).is_some_and(|key| self.push_key(key, ctrl, now_secs))
    }

    /// Clear this attempt, not the first entry of a two-step setup, the
    /// controller, its retry allowance, or the modal itself.
    fn clear_current_entry(&mut self) -> (PinModalOutcome, Option<Cue>) {
        let changed = !self.digits.is_empty();
        self.wipe_current_digits();
        self.clear_entry_error();
        (PinModalOutcome::Pending, changed.then_some(Cue::Back))
    }

    fn apply_batch_clear(
        &mut self,
        frame: u64,
        requested: bool,
        reviewed: bool,
        cooldown_secs: u64,
        primary_down: bool,
    ) -> Option<Cue> {
        // A clear aimed at a moving or disabled layout is discarded, never
        // retried. Such a batch must not turn into an affirmative action.
        if requested && self.clear_batch.claim(frame, primary_down)
            && reviewed && cooldown_secs == 0
        {
            return self.clear_current_entry().1;
        }
        None
    }

    fn retained_notice() -> &'static str {
        t!("Could not save this change. Protection remains on.")
    }

    fn retain_after_save_error(&mut self, ctrl: &mut PinLockController, previous: PinLockController,
        error: &std::io::Error) -> PinModalOutcome {
        tracing::warn!(kind = ?error.kind(), "family protection change was not saved");
        *ctrl = previous;
        ctrl.lock();
        self.feedback = Some(PinFeedback::ProtectionRetained);
        self.status_notice = Some(Self::retained_notice());
        self.error_started_at = None;
        PinModalOutcome::Pending
    }

    fn record_entry_error(&mut self, status: PinFeedback) {
        self.feedback = Some(status);
        self.error_started_at = Some(std::time::Instant::now());
    }

    fn clear_entry_error(&mut self) {
        if matches!(self.feedback, Some(PinFeedback::WrongAttempts { .. } | PinFeedback::ConfirmMismatch | PinFeedback::IncompleteEntry)) {
            self.feedback = None;
        }
        self.error_started_at = None;
    }

    /// Remove the last entered digit. Returns `true` if a digit was removed.
    pub(crate) fn backspace(&mut self) -> bool {
        self.clear_entry_error();
        if let Some(last) = self.digits.last_mut() {
            *last = PinInputKey::Digit(0);
            self.digits.pop();
            true
        } else {
            false
        }
    }

    /// Cancel clears both setup stages; X/Backspace still edits one symbol.
    pub(crate) fn handle_back(&mut self) -> PinModalOutcome {
        self.wipe_draft();
        self.clear_entry_error();
        self.pending_presses.clear();
        self.guide_cancel_requested = self.mandatory.is_none() && self.guide_opener.is_some();
        if self.mandatory.is_some() { PinModalOutcome::Pending } else { PinModalOutcome::Cancelled }
    }

    /// The current attempt is over, even if its modal remains on screen.
    /// This is an input boundary, not a verification or policy decision:
    /// preserve the controller, cooldown, second-entry confirmation and status.
    fn fence_entry_after_action(&mut self, frame: u64, primary_down: bool) {
        self.pending_presses.clear();
        // A consumed pointer release is input too, not a neutral repaint.
        self.observed_press_frame = Some(frame);
        self.clear_batch.claim(frame, primary_down);
        self.mandatory_input_fenced = true;
        self.mandatory_release_frame = None;
        self.reset_entry_focus();
    }

    /// A different input mode has a different painted keypad. Keep the
    /// legitimate editable draft, but never carry a held gesture or another
    /// dispatch from the old surface into the replacement.
    fn fence_mode_switch(&mut self, before: PinInputMode, frame: u64, primary_down: bool) -> bool {
        if before == self.input_mode {
            return false;
        }
        self.fence_entry_after_action(frame, primary_down);
        true
    }

    // A generic IME/paste transaction belongs to a text surface, not this
    // private keypad. Keep the existing attempt and verification rules, but
    // retire the mixed action batch and any gesture already held on the card.
    fn fence_foreign_text_batch(
        &mut self, frame: u64, armed: bool, foreign_text: bool, primary_down: bool,
    ) -> bool {
        if !armed || !foreign_text {
            return false;
        }
        self.fence_entry_after_action(frame, primary_down);
        true
    }

    fn reset_entry_focus(&mut self) {
        self.focus = match (self.purpose, self.input_mode) {
            (PinModalPurpose::VerifyToDisable, _) => KeypadCell::Cancel,
            (_, PinInputMode::Numeric) => KeypadCell::Digit(1),
            (_, PinInputMode::QuickPin) => KeypadCell::SwitchMode,
        };
    }

    fn quick_pad_back(&self, press: Press) -> bool {
        self.input_mode == PinInputMode::QuickPin
            && (matches!(press, Press::R3 | Press::Guide)
                || (matches!(press, Press::L3) && self.digits.is_empty()))
    }

    fn back_batch(&mut self, frame: u64, primary_down: bool) -> PinModalOutcome {
        let outcome = self.handle_back();
        if outcome == PinModalOutcome::Pending {
            // Mandatory Back clears only. Retire the prior attempt and the
            // already-started gesture, but leave protective policy intact.
            self.fence_entry_after_action(frame, primary_down);
        }
        outcome
    }

    fn fence_pending_confirmation(
        &mut self, confirm: &PinConfirmOnPaint, outcome: PinModalOutcome,
        frame: u64, primary_down: bool,
    ) -> bool {
        if outcome != PinModalOutcome::Pending || !confirm.claimed {
            return false;
        }
        self.fence_entry_after_action(frame, primary_down);
        true
    }

    fn accepts_presented_login(&mut self, owner: Option<model::SteamId>, epoch: u64) -> bool {
        let Some(owner) = owner.filter(|owner| *owner != 0) else { return false };
        let current = (owner, epoch);
        *self.presented_login.get_or_insert(current) == current
    }

    fn accepts_session(&mut self, owner: Option<model::SteamId>, ctrl: &mut PinLockController) -> bool {
        if let Some(owner) = owner.filter(|id| *id != 0) && self.bound_owner.is_none_or(|bound| bound == owner) {
            ctrl.bind_session_owner(Some(owner));
            self.bound_owner = Some(owner);
            return true;
        }
        self.handle_back();
        self.opener = None;
        self.feedback = None;
        self.status_notice = None;
        ctrl.bind_session_owner(owner);
        false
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
        let required = ctrl.mandatory_challenge();
        if (ctrl.mandatory_required() && (self.mandatory.is_none() || self.mandatory != required))
            || (self.mandatory.is_some() && self.mandatory != required) {
            self.retire_entry();
            return if self.mandatory.is_some() { PinModalOutcome::Pending } else { PinModalOutcome::Cancelled };
        }
        // A setup modal opened while the owner was unlocked is not authority
        // to rotate an existing PIN after the screen has since relocked.
        if self.purpose == PinModalPurpose::ConfigureNew && ctrl.is_configured()
            && !matches!(ctrl.state(), super::system::family_pin::PinLockState::Unlocked) {
            self.wipe_draft();
            return PinModalOutcome::Cancelled;
        }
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
                let previous = ctrl.clone();
                let result = if let Some(challenge) = self.mandatory {
                    ctrl.verify_mandatory(challenge, &code, now_secs)
                } else { ctrl.verify_pin(&code, now_secs) };
                match result {
                    PinVerifyOutcome::Unlocked => {
                        if let Some(Err(error)) = self.persist_controller(ctrl) {
                            return self.retain_after_save_error(ctrl, previous, &error);
                        }
                        if let Some(challenge) = self.mandatory && !ctrl.finish_mandatory(challenge) {
                            ctrl.lock();
                            return PinModalOutcome::Pending;
                        }
                        self.status_notice = None;
                        self.feedback = None;
                        PinModalOutcome::Unlocked
                    }
                    PinVerifyOutcome::NotConfigured | PinVerifyOutcome::ChallengeRequired =>
                        if self.mandatory.is_some() { PinModalOutcome::Pending } else { PinModalOutcome::Cancelled },
                    PinVerifyOutcome::WrongPin {
                        attempts_until_cooldown,
                        ..
                    } => {
                        self.persist_with_notice(ctrl, None);
                        self.record_entry_error(PinFeedback::WrongAttempts {
                            remaining: attempts_until_cooldown,
                        });
                        PinModalOutcome::Pending
                    }
                    PinVerifyOutcome::WrongPinCooldown { cooldown_secs, .. } => {
                        self.persist_with_notice(ctrl, None);
                        self.record_entry_error(PinFeedback::Cooldown {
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
                let previous = ctrl.clone();
                match ctrl.verify_pin(&code, now_secs) {
                    PinVerifyOutcome::Unlocked => {
                        // A verified removal is still only a candidate until its
                        // save succeeds. Never publish an unlocked, empty record on I/O failure.
                        let mut candidate = ctrl.clone();
                        candidate.clear_pin();
                        if let Some(Err(error)) = self.persist_controller(&candidate) {
                            return self.retain_after_save_error(ctrl, previous, &error);
                        }
                        *ctrl = candidate;
                        self.status_notice = None;
                        self.feedback = None;
                        PinModalOutcome::Disabled
                    }
                    PinVerifyOutcome::NotConfigured | PinVerifyOutcome::ChallengeRequired => PinModalOutcome::Cancelled,
                    PinVerifyOutcome::WrongPin {
                        attempts_until_cooldown,
                        ..
                    } => {
                        self.persist_with_notice(ctrl, None);
                        self.record_entry_error(PinFeedback::WrongAttempts {
                            remaining: attempts_until_cooldown,
                        });
                        PinModalOutcome::Pending
                    }
                    PinVerifyOutcome::WrongPinCooldown { cooldown_secs, .. } => {
                        self.persist_with_notice(ctrl, None);
                        self.record_entry_error(PinFeedback::Cooldown {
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
                        if ctrl.is_configured() {
                            let mut candidate = ctrl.clone();
                            candidate.set_pin(&code);
                            if let Some(Err(error)) = self.persist_controller(&candidate) {
                                self.wipe_draft();
                                let previous = ctrl.clone();
                                return self.retain_after_save_error(ctrl, previous, &error);
                            }
                            *ctrl = candidate;
                            self.status_notice = Some(t!("PIN saved securely on this device"));
                        } else {
                            // Enabling for the first time remains protective in this session.
                            ctrl.set_pin(&code);
                            self.persist_with_notice(ctrl, Some(t!("PIN saved securely on this device")));
                        }
                        self.wipe_draft();
                        self.feedback = None;
                        PinModalOutcome::Configured
                    } else {
                        self.wipe_draft();
                        self.record_entry_error(PinFeedback::ConfirmMismatch);
                        self.focus = KeypadCell::Digit(1);
                        PinModalOutcome::Pending
                    }
                }
            },
        }
    }

    // Keep focus on a control the current presentation actually enables.
    // On cooldown expiry, leave the user's selected control in place.
    fn keep_focus_visible(&mut self, cooldown: bool) {
        let entered = self.digits.len();
        if self.focus.focusable(self.input_mode, entered, cooldown) {
            return;
        }
        self.focus = if cooldown || self.purpose == PinModalPurpose::VerifyToDisable {
            KeypadCell::Cancel
        } else if entered == MAX_PIN_LEN {
            KeypadCell::Confirm
        } else if self.input_mode == PinInputMode::Numeric {
            KeypadCell::Digit(1)
        } else {
            KeypadCell::SwitchMode
        };
    }

    // Match the Steam skin: a recovered focus must still be visible on the
    // equivalent native key in Quick-PIN mode, not only in Numeric mode.
    fn native_focus_visible(&self, cell: KeypadCell, locked_out: bool) -> bool {
        self.focus == cell && cell.focusable(self.input_mode, self.digits.len(), locked_out)
    }

    /// Process a single controller/keyboard [`Press`] against `ctrl` at `now_secs`.
    pub(crate) fn apply_press(
        &mut self,
        press: Press,
        ctrl: &mut PinLockController,
        now_secs: u64,
    ) -> (PinModalOutcome, Option<Cue>) {
        if matches!(press, Press::B) {
            return (self.handle_back(), Some(Cue::Back));
        }
        if matches!(press, Press::Select) {
            self.toggle_input_mode();
            return (PinModalOutcome::Pending, Some(Cue::FocusMove));
        }
        if self.input_mode == PinInputMode::QuickPin {
            return self.apply_quick_pin_press(press, ctrl, now_secs);
        }
        match press {
            Press::L3 => self.clear_current_entry(),
            Press::Move(dir) => {
                let cooldown = self.is_in_cooldown(ctrl, now_secs);
                let target = self.focus.move_to_focusable(dir, self.digits.len(), cooldown);
                let cue = (target != self.focus).then_some(Cue::FocusMove);
                self.focus = target;
                (PinModalOutcome::Pending, cue)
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

    fn apply_quick_pin_press(
        &mut self,
        press: Press,
        ctrl: &mut PinLockController,
        now_secs: u64,
    ) -> (PinModalOutcome, Option<Cue>) {
        let quick_key = match press {
            Press::A => Some(PinInputKey::A),
            // B is always Back. Right still allows entry of existing B-bearing codes.
            Press::Move(Dir::Right) => Some(PinInputKey::B),
            Press::X => Some(PinInputKey::X),
            Press::Y => Some(PinInputKey::Y),
            Press::Lb => Some(PinInputKey::Lb),
            Press::Rb => Some(PinInputKey::Rb),
            Press::Lt => Some(PinInputKey::Lt),
            Press::Rt => Some(PinInputKey::Rt),
            _ => None,
        };
        if let Some(key) = quick_key {
            let ok = self.push_key(key, ctrl, now_secs);
            return (
                PinModalOutcome::Pending,
                Some(if ok { Cue::Confirm } else { Cue::Back }),
            );
        }
        match press {
            Press::Start => {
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
            Press::Move(Dir::Left) => self.clear_current_entry(),
            Press::L3 => {
                if self.backspace() {
                    (PinModalOutcome::Pending, Some(Cue::Back))
                } else {
                    (self.handle_back(), Some(Cue::Back))
                }
            }
            Press::R3 | Press::Guide => (self.handle_back(), Some(Cue::Back)),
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
            KeypadCell::SwitchMode => {
                self.toggle_input_mode();
                (PinModalOutcome::Pending, Some(Cue::FocusMove))
            }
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
            KeypadCell::Cancel => (self.handle_back(), Some(Cue::Back)),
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

    fn error_animation(&self, now: std::time::Instant, reduced_motion: bool) -> Option<f32> {
        if reduced_motion { return None }
        super::steam_ui::modals::active_pin_error_secs(self.error_started_at, now, false)
    }

    fn pin_layout(&self) -> (PinInputMode, bool) {
        (self.input_mode, matches!(&self.stage, ConfigureStage::ConfirmSecond { .. }))
    }

    // These existing bindings only erase or cancel. A, Y, Start and Quick-PIN
    // face/direction tokens must not fall through while the card is moving.
    fn apply_presented_press(&mut self, press: Press, reviewed: bool, ctrl: &mut PinLockController,
        now_secs: u64) -> (PinModalOutcome, Option<Cue>)
    {
        let erase_or_cancel = match self.input_mode {
            PinInputMode::Numeric => matches!(press, Press::B | Press::X | Press::L3),
            PinInputMode::QuickPin => matches!(press,
                Press::B | Press::Move(Dir::Left) | Press::L3 | Press::R3 | Press::Guide),
        };
        if reviewed || erase_or_cancel { self.apply_press(press, ctrl, now_secs) }
        else { (PinModalOutcome::Pending, None) }
    }

    fn apply_reviewed_pin_press(
        &mut self, press: Press, reviewed: bool, confirm: &mut PinConfirmOnPaint,
        ctrl: &mut PinLockController, now_secs: u64,
    ) -> (PinModalOutcome, Option<Cue>) {
        if pin_pad_submits(self.input_mode, self.focus, press) && !confirm.claim_pad(reviewed) {
            if self.digits.len() < MIN_PIN_LEN && !self.is_in_cooldown(ctrl, now_secs)
                && confirm.claim_short_feedback(reviewed)
            {
                // Presentation only: the disabled shortcut cannot spend an
                // attempt, change a setup stage, or replace a real error.
                if matches!(self.feedback, None | Some(PinFeedback::ConfirmStepPrompt
                    | PinFeedback::IncompleteEntry)) {
                    self.feedback = Some(PinFeedback::IncompleteEntry);
                }
                return (PinModalOutcome::Pending, Some(Cue::Back));
            }
            return (PinModalOutcome::Pending, None);
        }
        self.apply_presented_press(press, reviewed, ctrl, now_secs)
    }

    // Fresh keyboard edit edges are applied in event order. The original
    // Cancel/Clear precedence is resolved by the host before calling this.
    fn apply_keyboard_edits(
        &mut self, events: &[egui::Event], reviewed: bool, ctrl: &PinLockController, now_secs: u64,
    ) -> Vec<Cue> {
        let keys = || events.iter().filter_map(pin_keyboard_key);
        let switch_mode = reviewed && keys().any(|key| key == egui::Key::Tab);
        let mut cues = Vec::new();
        if switch_mode {
            self.toggle_input_mode();
            cues.push(Cue::FocusMove);
        }
        for key in keys() {
            if key == egui::Key::Backspace {
                if self.backspace() {
                    cues.push(Cue::Back);
                }
            } else if reviewed && !switch_mode && let Some(digit) = pin_keyboard_digit(key) {
                let added = self.push_digit(digit, ctrl, now_secs);
                cues.push(if added { Cue::Confirm } else { Cue::Back });
            }
        }
        cues
    }

    /// Existing status copy shared by both skins; never contains PIN tokens.
    fn display_feedback(&self, danger: Color32, accent: Color32, body_fg: Color32) -> Option<(String, Color32)> {
        match self.feedback {
            Some(PinFeedback::ProtectionRetained) => Some((Self::retained_notice().to_owned(), danger)),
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
            Some(PinFeedback::IncompleteEntry) => Some((
                format!("{} ({}/{})", pin_purpose_prompt(self.purpose,
                    matches!(self.stage, ConfigureStage::ConfirmSecond { .. }), self.input_mode),
                    self.digits.len(), MIN_PIN_LEN),
                body_fg,
            )),
            Some(PinFeedback::ConfirmMismatch) => {
                Some((t!("The PINs do not match. Start again.").to_owned(), danger))
            }
            Some(PinFeedback::ConfirmStepPrompt) => {
                Some((t!("Confirm").to_owned(), accent))
            }
            None if matches!(self.purpose, PinModalPurpose::ConfigureNew) => {
                Some((self.status_notice.unwrap_or_else(|| t!("Set Family View PIN")).to_owned(), body_fg))
            }
            None => None,
        }
    }

    fn display_steam_feedback(
        &self, danger: Color32, accent: Color32, body_fg: Color32,
    ) -> Option<(String, Color32)> {
        // The setup prompt already explains both steps. Never say the PIN is
        // saved while the user is still choosing or confirming it.
        if self.purpose == PinModalPurpose::ConfigureNew
            && matches!(self.feedback, None | Some(PinFeedback::ConfirmStepPrompt))
        {
            return None;
        }
        self.display_feedback(danger, accent, body_fg)
    }

    fn paint_native_title(&self, p: &egui::Painter, rect: Rect, scale: f32, color: Color32) {
        let title = pin_modal_title(self.purpose, self.mandatory.is_some());
        let title_line = format!("{}  {}", icons::LOCK, title);
        super::steam_ui::modals::paint_pin_label(p, rect, &title_line, w::font_bold(22.0 * scale), color);
    }

    fn refresh_cooldown_feedback(
        &mut self, ctrl: &PinLockController, now_secs: u64, ctx: &egui::Context,
    ) -> u64 {
        let cooldown_secs = if matches!(self.purpose, PinModalPurpose::ConfigureNew) {
            0
        } else {
            ctrl.remaining_cooldown_secs(now_secs)
        };
        if cooldown_secs > 0 {
            self.feedback = Some(PinFeedback::Cooldown { remaining_secs: cooldown_secs });
            ctx.request_repaint_after(std::time::Duration::from_millis(500));
        } else if matches!(self.feedback, Some(PinFeedback::Cooldown { .. })) {
            // A cooldown can start during dispatch and expire before the
            // next paint (e.g. suspend). The old status is still a witness.
            self.cooldown_reentry.observe_cooldown();
            self.feedback = None;
        }
        cooldown_secs
    }

    pub(super) fn unlock_notice(&self) -> String {
        if self.mandatory.is_some() {
            format!("{} · {}", t!("Lock screen"), t!("Unlocked"))
        } else {
            t!("Unlock Family View").to_owned()
        }
    }

    fn feedback_for_paint(
        &self, now_secs: u64, danger: Color32, accent: Color32, body_fg: Color32, steam: bool,
    ) -> Option<(String, Color32)> {
        // Zero is the host's unavailable-clock sentinel. A running controller
        // timer can still be required even when its duration isn't readable.
        // Mirror Settings Security's presentation bound, not a separate timer.
        if self.mandatory.is_some()
            && let Some(PinFeedback::Cooldown { remaining_secs }) = self.feedback
            && (now_secs == 0 || !super::system::family_pin::cooldown_secs_for_failures(u32::MAX)
                .is_some_and(|max| remaining_secs > 0 && remaining_secs <= max))
        {
            return Some((format!("{} · {}: {}", t!("PIN configured · Locked"),
                t!("Countdown timer"), t!("Unavailable")), danger));
        }
        if steam {
            self.display_steam_feedback(danger, accent, body_fg)
        } else {
            self.display_feedback(danger, accent, body_fg)
        }
    }

    /// Only pointer intentions from the view are accepted here. The real
    /// controller queue, B semantics, cooldown and persistence stay in their
    /// original receiver. Discard the rest of a dismissed pointer frame.
    fn apply_steam_pin_pointer(
        &mut self,
        events: super::steam_ui::modals::PinModalDrawEvents,
        armed: bool,
        ctrl: &mut PinLockController,
        now_secs: u64,
    ) -> (PinModalOutcome, Option<Cue>) {
        if !armed {
            return (PinModalOutcome::Pending, None);
        }
        if events.dismissed_outside {
            return (self.handle_back(), Some(Cue::Back));
        }
        if let Some(cell) = events.hovered_cell {
            self.focus = cell;
        }
        if let Some(key) = events.clicked_quick_key {
            let ok = self.push_key(key, ctrl, now_secs);
            return (PinModalOutcome::Pending, Some(if ok { Cue::Confirm } else { Cue::Back }));
        }
        if let Some(cell) = events.clicked_cell {
            self.focus = cell;
            return self.activate_cell(cell, ctrl, now_secs);
        }
        (PinModalOutcome::Pending, None)
    }

    fn paint_native_pin_key_label(
        &self, p: &egui::Painter, rect: Rect, cell: KeypadCell, scale: f32, ink: Color32,
    ) {
        let label = match cell {
            KeypadCell::SwitchMode => t!("Switch input mode"),
            KeypadCell::Digit(d) => PinInputKey::Digit(d).label(),
            KeypadCell::Backspace => icons::ARROW_LEFT,
            KeypadCell::Cancel => pin_cancel_label(self.mandatory.is_some()),
            KeypadCell::Confirm => t!("Confirm"),
        };
        let font = match (self.input_mode, cell) {
            (PinInputMode::Numeric, KeypadCell::Digit(_)) => w::font_bold(22.0 * scale),
            (PinInputMode::Numeric, KeypadCell::Backspace) => w::font(20.0 * scale),
            _ => w::font_semibold(16.0 * scale),
        };
        super::steam_ui::modals::paint_pin_label(p, rect, label, font, ink);
    }

    fn steam_view_spec<'a>(
        &self, locked_out: bool, feedback: Option<(&'a str, Color32)>,
        error_shake_elapsed_secs: Option<f32>, family: paint::GlyphFamily,
    ) -> super::steam_ui::modals::PinModalViewSpec<'a> {
        super::steam_ui::modals::PinModalViewSpec {
            mandatory: self.mandatory.is_some(),
            purpose: self.purpose,
            confirm_second_stage: matches!(&self.stage, ConfigureStage::ConfirmSecond { .. }),
            input_mode: self.input_mode,
            entered_len: self.digits.len(),
            focused_cell: self.focus,
            locked_out,
            feedback,
            error_shake_elapsed_secs,
            family,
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
        let owner = crate::offline_ui::session_owner(&f.app.state);
        if ctrl.mandatory_required() {
            self.guide_opener = None;
            self.guide_cancel_requested = false;

            let required = ctrl.mandatory_challenge();
            if let Some(challenge) = required && self.mandatory != Some(challenge) {
                *self = Self::open_mandatory(challenge, now_secs);
                bp.retire_pin_input();
            }
            let scope = PinSessionScope::new(owner, f.app.state.launch_epoch);
            if !required.is_some_and(|challenge|
                self.mandatory == Some(challenge) && scope == Some(challenge.scope)) {
                // Never adopt another login/wake or apply its input. Keep
                // rendering a covered, inert prompt until the host rebinds.
                self.retire_entry();
                let outcome = self.show_inner(bp, ui, f, ctrl, now_secs, false);
                if outcome != PinModalOutcome::Pending {
                    bp.retire_pin_input();
                    ui.ctx().stop_dragging();
                    PinPointerAim::retire_modal(ui);
                }
                return outcome;
            }
        } else if self.mandatory.is_some() || !self.accepts_session(owner, ctrl)
            || !self.accepts_presented_login(owner, f.app.state.launch_epoch)
        {
            self.retire_entry();
            self.opener = None;
            self.feedback = None;
            self.status_notice = None;
            bp.retire_pin_input();
            ui.ctx().stop_dragging();
            PinPointerAim::retire_modal(ui);
            ui.ctx().request_repaint();
            bp.pin_pending_toast = None;
            bp.focus.current = None;
            bp.focus.by_pointer = false;
            return PinModalOutcome::Cancelled;
        }
        if ui.ctx().viewport_id() == egui::ViewportId::ROOT
            && self.replace_draft_scope(PinDraftScope::current(
                &f.app.state, bp.page_focus_epoch, ctrl))
        {
            self.opener = None;
            self.feedback = None;
            self.status_notice = None;
            bp.retire_pin_input();
            ui.ctx().stop_dragging();
            PinPointerAim::retire_modal(ui);
            ui.ctx().request_repaint();
            if self.mandatory.is_none() {
                bp.pin_pending_toast = None;
                bp.focus.current = None;
                bp.focus.by_pointer = false;
                return PinModalOutcome::Cancelled;
            }
            // Mandatory local policy remains covered: the same authorized
            // challenge requires a fresh entry rather than being dismissed.
        }
        if self.guide_opener.as_ref().is_some_and(|opener| !opener.still_covered(bp, ui, f)) {
            self.guide_opener = None;
        }
        let covered = PinReturnOrigin {
            session: PinSessionScope::new(owner, f.app.state.launch_epoch),
            // Roster identity may invalidate input/return focus, never grant
            // cloud access or override the controller's local PIN policy.
            family: PinFamilyView::current(&f.app.state),
            visit: bp.page_focus_epoch,
            viewport: ui.ctx().viewport_id(),
            focus: bp.focus.current,
        };
        if self.mandatory.is_none() && self.return_origin.is_none() {
            self.return_origin = Some(covered);
        }
        let outcome = self.show_inner(bp, ui, f, ctrl, now_secs, true);
        if outcome != PinModalOutcome::Pending {
            // Do not deliver a closing gesture to the revealed settings row
            // or a newly installed prompt. This does not alter return focus.
            bp.retire_pin_input();
            ui.ctx().stop_dragging();
            PinPointerAim::retire_modal(ui);
        }
        // The host already consumes status_notice for ConfigureNew. Its Disabled
        // branch uses a generic title, so deliver the failure via its toast queue.
        self.queue_disabled_notice(outcome, &mut bp.pin_pending_toast);
        let settings_origin = self.opener.is_some();
        let current = PinReturnOrigin {
            visit: bp.page_focus_epoch,
            focus: bp.focus.current,
            ..covered
        };
        let guide = self.take_cancelled_guide(outcome).filter(|_| {
            !ctrl.mandatory_required() && self.return_origin.is_some_and(|origin| origin.same_visit(current))
        });
        let restored = self.return_origin.is_some_and(|origin| origin.same_visit(current))
            && self.return_row(outcome).is_some_and(|(section, row)| {
                bp.restore_family_pin_focus(section, row, ctrl)
            });
        if !restored && outcome == PinModalOutcome::Cancelled {
            if settings_origin || !self.return_origin.take().is_some_and(|saved| saved.still_covers(current)) {
                // A vanished opener or a changed visit must not restore an old ID.
                bp.focus.current = None;
            }
            bp.focus.by_pointer = false;
        }
        if let Some(opener) = guide {
            opener.restore(bp, ui, f);
        }
        outcome
    }

    fn queue_disabled_notice(&self, outcome: PinModalOutcome, pending: &mut Option<String>) {
        if outcome == PinModalOutcome::Disabled && let Some(notice) = self.status_notice {
            *pending = Some(notice.to_owned());
        }
    }

    fn finish_back_batch(
        &mut self,
        bp: &mut super::BigPicture,
        ui: &Ui,
        frame_nr: u64,
        primary_down: bool,
    ) -> PinModalOutcome {
        let outcome = self.back_batch(frame_nr, primary_down);
        bp.retire_pin_input();
        ui.ctx().stop_dragging();
        PinPointerAim::retire_modal(ui);
        outcome
    }

    fn show_inner(
        &mut self,
        bp: &mut super::BigPicture,
        ui: &mut Ui,
        f: &Frame,
        ctrl: &mut PinLockController,
        now_secs: u64,
        scope_valid: bool,
    ) -> PinModalOutcome {
        ctrl.tick(now_secs);
        let ctx = ui.ctx().clone();
        let frame_nr = ctx.cumulative_frame_nr();
        let opened_frame = *self.opened_frame.get_or_insert(frame_nr);
        let s = sanitize_scale(f.s);
        let steam = bp.is_steam_skin();
        let cover = ui.max_rect().intersect(ctx.content_rect()).intersect(ui.clip_rect());
        let footer_scale = s * super::steam_ui::settings_paint::text_scale_factor(
            super::steam_ui::settings_paint::native_text_scale_pct(&ctx),
        );
        let (screen, footer) = pin_host_layout(cover, footer_scale, super::osk::painted_keyboard_rect(&ctx));
        let surface = PinEntrySurface::new(screen, footer, s, ctx.pixels_per_point(), steam);
        let covered_by_app_overlay = pin_app_surface_covered(
            f.app.exiting,
            f.app.launch_popup.is_some(),
            f.app.overlay.is_visible(),
        );
        // Final focus alone can hide a loss-and-regain in one input batch.
        // Observe the ownership edge before any host or PIN action is consumed.
        let (keyboard, controls_up) = ctx.input(|i| (
            PinKeyboardFrame::from_events(&i.events),
            i.keys_down.is_empty() && !i.pointer.any_down(),
        ));
        let visible = keyboard.presentation_visible(
            scope_valid && ctx.viewport_id() == egui::ViewportId::ROOT
                && !bp.chat_input_blocked && !covered_by_app_overlay
                && super::handoff::focused(&ctx)
                && ui.is_visible() && ui.is_enabled() && surface.is_some());
        let visibility_retired = self.observe_entry_visibility(frame_nr, visible);
        let surface_retired = surface.filter(|_| visible)
            .is_some_and(|surface| self.observe_entry_surface(frame_nr, surface));
        let controller_retired = ctx.viewport_id() == egui::ViewportId::ROOT
            && self.observe_controller_count(bp.pads);
        let retired = visibility_retired || surface_retired || controller_retired;
        if retired {
            bp.retire_pin_input();
            ctx.stop_dragging();
            PinPointerAim::retire_modal(ui);
            ctx.request_repaint();
        }
        let mut armed = visible && !retired && frame_nr > opened_frame && ctx.current_pass_index() == 0;
        let neutral = self.entry_neutral(frame_nr, keyboard.is_neutral(controls_up));
        let (current_armed, released) = self.mandatory_frame_armed(frame_nr, armed, neutral);
        armed = current_armed;
        // A release, completed tap or discarded pad batch may leave every
        // control up without being neutral. Paint once more to observe quiet
        // rather than making the user spend a new gesture on rearming.
        if released || frame_nr == opened_frame
            || (visible && controls_up && !neutral && self.mandatory_input_fenced)
        {
            ctx.request_repaint();
        }

        // Read the existing controller gate independently of the countdown copy.
        let cooldown_secs = self.refresh_cooldown_feedback(ctrl, now_secs, &ctx);

        let (entry_ready, rotate_input) = self.cooldown_reentry.present(
            frame_nr, cooldown_secs > 0, armed && neutral && self.pending_presses.is_empty(),
        );
        if rotate_input {
            bp.retire_pin_input();
        }
        if rotate_input || self.cooldown_reentry.neutral_frame == Some(frame_nr) {
            ctx.request_repaint();
        }
        let input_locked = cooldown_secs > 0 || !entry_ready;
        self.keep_focus_visible(input_locked);
        let nav_policy = ctx
            .data(|d| d.get_temp::<nav_sound::PlaybackPolicy>(Id::unique("aurora_nav_sound_policy")))
            .unwrap_or(nav_sound::PlaybackPolicy {
                ui_nav_sounds: f.app.prefs.ui_nav_sounds,
                do_not_disturb: f.app.prefs.do_not_disturb,
                system_muted: bp.sys_status.volume_muted,
                volume_percent: bp.sys_status.volume_percent,
            });

        // Cancel wins even if Confirm/input was queued earlier in this frame.
        let mut presses = std::mem::take(&mut self.pending_presses);
        if armed && pin_cancel_pressed(self.input_mode, &presses, keyboard.fresh_escape) {
            nav_sound::play_with_policy(Cue::Back, nav_policy);
            ctx.request_repaint();
            let outcome = self.finish_back_batch(bp, ui, frame_nr, ctx.input(|i| i.pointer.primary_down()));
            if outcome == PinModalOutcome::Cancelled { return outcome; }
            // Mandatory Back clears but never removes the cover.
            self.keep_focus_visible(input_locked);
            presses.clear();
            armed = false;
        }
        let primary_down = ctx.input(|i| i.pointer.primary_down());
        let pointer_blocked = self.clear_batch.blocks_pointer(frame_nr, primary_down);
        let pointer_armed = armed && !pointer_blocked;
        let pointer_active = ctx.input(|i| i.pointer.delta().length_sq() > 0.0 || i.pointer.any_pressed());
        let mandatory = self.mandatory.is_some();
        let (clear_target, back_target) = pin_footer_action_targets(footer, s, mandatory);
        let footer_id = Id::new(("bp-pin-footer", opened_frame,
            std::mem::discriminant(&self.input_mode), self.pin_layout().1,
            ctx.viewport_id(), ctx.pixels_per_point().to_bits(), mandatory));
        let aim = PinPointerAim::sample(ui, "bp-pin-host-contact",
            footer_id.with((pin_rect_key(screen), pin_rect_key(footer), s.to_bits(), steam)), pointer_armed);
        let clear_clicked = clear_target
            .is_some_and(|rect| pin_footer_clicked(ui, rect, footer_id.with("clear"), aim));
        let footer_back = back_target
            .is_some_and(|rect| pin_footer_clicked(ui, rect, footer_id.with("back"), aim));
        if footer_back {
            nav_sound::play_with_policy(Cue::Back, nav_policy);
            ctx.request_repaint();
            let outcome = self.finish_back_batch(bp, ui, frame_nr, primary_down);
            if outcome == PinModalOutcome::Cancelled { return outcome; }
            self.keep_focus_visible(input_locked);
            presses.clear();
            armed = false;
        }
        // Explicit Back above remains available. No other PIN intent may
        // share the batch with a delayed transaction from another text owner.
        if self.fence_foreign_text_batch(frame_nr, armed, keyboard.foreign_text, primary_down) {
            bp.retire_pin_input();
            ctx.stop_dragging();
            ctx.request_repaint();
            presses.clear();
            armed = false;
        }
        let clear_requested = ctx.input(|i| pin_clear_requested(armed, clear_clicked, &i.events));
        // Drawing may report an otherwise reviewed layout even with pointer
        // dispatch disabled. It never grants affirmative input to a clear batch.
        let pointer_armed = armed && pointer_armed && !clear_requested;
        let reduced_motion = paint::is_reduced_motion_ctx(&ctx) || f.app.prefs.bigpicture_instant_menus;
        let shake = self.error_animation(std::time::Instant::now(), reduced_motion);
        if shake.is_some() {
            ctx.request_repaint_after(std::time::Duration::from_millis(16));
        }
        let palette = SteamModalPalette::steam_deck();
        // Paint the actual Steam card before processing any affirmative input.
        // Only a completed, fully visible presentation can approve this layout.
        // The clear strip is outside that card and is never faded.
        let painted_layout = self.pin_layout();
        let painted_focus = self.focus;
        let feedback_scroll = if pointer_armed {
            presses.iter().filter_map(|(press, _)| match press {
                Press::Scroll(steps) => Some(f32::from(*steps)),
                _ => None,
            }).sum::<f32>().clamp(-6.0, 6.0) * 12.0
        } else { 0.0 };
        let steam_view = if steam {
            use super::steam_ui::modals::{PinHostEntrance, draw_pin_modal_in};
            // The next actual error starts at its beginning, even if the
            // modal has exactly the same geometry as the preceding attempt.
            PinFeedbackPresentation::new(entry_ready, self.feedback, self.error_started_at)
                .reset_if_replaced(&mut self.feedback_presentation, &ctx, ui.layer_id());
            let feedback = if entry_ready {
                self.feedback_for_paint(
                    now_secs, palette.destructive_accent, palette.accent_blue, palette.body_text, true,
                )
            } else {
                Some((t!("Release controls to continue.").to_owned(), palette.body_text))
            };
            let spec = self.steam_view_spec(
                input_locked, feedback.as_ref().map(|(text, color)| (text.as_str(), *color)),
                shake, bp.active_glyph_family(bp.effective_pad_mode(f.app.prefs.bigpicture_hints)),
            );
            Some(draw_pin_modal_in(ui, cover, screen, s, pointer_armed, &spec, PinHostEntrance {
                opened_frame, active: !bp.chat_input_blocked, allow_motion: !reduced_motion, feedback_scroll,
            }))
        } else { None };
        let native_layout = if steam { None } else { native_pin_layout(screen, s, painted_layout.0) };
        let painted_pad_cancel = armed && pin_pad_cancel_on_paint(
            painted_layout.0, painted_focus,
            steam_view.as_ref().map_or(native_layout.is_some(), |(_, ready)| *ready),
            &presses,
        );
        let pointer_cancel = steam_view.is_some_and(|(e, _)| {
            e.dismissed_outside || e.clicked_cell == Some(KeypadCell::Cancel)
        }) || (pointer_armed && native_layout.is_some_and(|layout| {
            ctx.input(|i| i.pointer.primary_clicked())
                && aim.released_outside(screen, layout.card)
        }));
        if pointer_cancel || painted_pad_cancel {
            nav_sound::play_with_policy(Cue::Back, nav_policy);
            ctx.request_repaint();
            let outcome = self.finish_back_batch(bp, ui, frame_nr, primary_down);
            if outcome == PinModalOutcome::Cancelled { return outcome; }
            // Mandatory Back clears but never removes the cover or footer.
            self.keep_focus_visible(input_locked);
            presses.clear();
            armed = false;
        }
        // Native input must also have room for a complete keypad. Recovery actions
        // retain their existing path when a keyboard leaves only the footer.
        let layout_reviewed = |modal: &Self| modal.pin_layout() == painted_layout
            && steam_view.as_ref().map_or(native_layout.is_some(), |(_, ready)| *ready);
        let reviewed = layout_reviewed(self);
        let raw_edit = ctx.input(|i| pin_keyboard_edits_draft(&i.events));
        // Retire a painted focus action on the first real navigation away,
        // even if the input batch would return to the same cell. Ordinary
        // navigation still preserves the draft and moves the focus.
        let pad_retargeted = pin_pad_retargets(
            painted_layout.0, painted_focus, self.digits.len(), input_locked, &presses,
        );
        let other_edit = raw_edit || pad_retargeted || presses.iter().any(|&(press, _)| {
            pin_pad_edits_draft(painted_layout.0, painted_focus, press)
        });
        let pointer_confirm_reviewed = self.held_confirm.reviewed(frame_nr, primary_down, armed && other_edit);
        let pointer_edit = steam_view.as_ref().is_some_and(|(events, _)| {
            events.clicked_quick_key.is_some()
                || events.clicked_cell.is_some_and(|cell| cell != KeypadCell::Confirm)
        });
        let mut confirm = PinConfirmOnPaint::new(
            !input_locked && self.digits.len() >= MIN_PIN_LEN,
            painted_layout.0, painted_focus, &presses, raw_edit || pointer_edit || pad_retargeted,
        );
        // The native view reports pointer intents after pad dispatch. It
        // cannot prove a simultaneous contact is not editing/cancelling the
        // entry. Keep the ordinary touch path, but defer pad Confirm.
        if !steam {
            confirm.block_pending_pointer(ctx.input(|i| native_pin_contact(i.pointer.primary_down(), &i.events)));
        }
        if let Some(cue) = self.apply_batch_clear(frame_nr, clear_requested, reviewed, cooldown_secs, primary_down) {
            nav_sound::play_with_policy(cue, nav_policy);
        }
        if clear_requested {
            ctx.request_repaint();
        }
        // All producers share the same claim: discard this already drained
        // controller queue and the raw keyboard batch rather than replaying
        // input onto the cleared draft or another stage on a repeated pass.
        let mut armed = self.clear_batch.accepts_input(frame_nr, armed);
        for (press, _) in presses {
            if !armed { break; }
            // In Numeric mode A acts on the displayed focused cell, not a
            // different one reached earlier in this drained input batch.
            let focus_reviewed = pin_focus_reviewed(press, self.input_mode, painted_focus, self.focus)
                && !(pad_retargeted && matches!((press, self.input_mode), (Press::A, PinInputMode::Numeric)));
            let reviewed = entry_ready && layout_reviewed(self) && focus_reviewed;
            if self.quick_pad_back(press) || (!steam && reviewed
                && matches!((press, self.input_mode, self.focus),
                    (Press::A, PinInputMode::Numeric, KeypadCell::Cancel)))
            {
                let outcome = self.finish_back_batch(bp, ui, frame_nr, primary_down);
                nav_sound::play_with_policy(Cue::Back, nav_policy);
                ctx.request_repaint();
                if outcome == PinModalOutcome::Cancelled { return outcome; }
                // Empty Quick-PIN L3 is Back, not a one-symbol edit. A
                // mandatory Back must also discard the rest of this batch.
                armed = false;
                break;
            }
            let before_mode = self.input_mode;
            let (outcome, cue) =
                self.apply_reviewed_pin_press(press, reviewed, &mut confirm, ctrl, now_secs);
            if steam || cue.is_some() { ctx.request_repaint(); }
            if let Some(c) = cue {
                nav_sound::play_with_policy(c, nav_policy);
            }
            if outcome != PinModalOutcome::Pending {
                bp.retire_pin_input();
                ctx.stop_dragging();
                PinPointerAim::retire_modal(ui);
                ctx.request_repaint();
                return outcome;
            }
            // A reviewed confirmation may leave the modal open (wrong PIN,
            // cooldown or setup step one). Do not let held/repeated controls
            // from that attempt start filling the next draft.
            if self.fence_mode_switch(before_mode, frame_nr, primary_down)
                || self.fence_pending_confirmation(&confirm, outcome, frame_nr, primary_down)
            {
                bp.retire_pin_input();
                ctx.stop_dragging();
                ctx.request_repaint();
                armed = false;
                break;
            }
        }

        // Delete was handled before any routing. Continue to ignore key
        // repeat and preserve standalone Backspace even while unreviewed.
        if armed {
            let reviewed = entry_ready && layout_reviewed(self);
            let before_mode = self.input_mode;
            let cues = ctx.input(|i| self.apply_keyboard_edits(&i.events, reviewed, ctrl, now_secs));
            if self.fence_mode_switch(before_mode, frame_nr, primary_down) {
                bp.retire_pin_input();
                ctx.stop_dragging();
                ctx.request_repaint();
                armed = false;
            }
            for cue in cues {
                nav_sound::play_with_policy(cue, nav_policy);
                ctx.request_repaint();
            }
        }
        self.keep_focus_visible(!entry_ready || self.is_in_cooldown(ctrl, now_secs));

        // Steam already painted its full veil; keep the native full veil behind
        // the recovery strip too, never over the Clear/Back labels.
        if !steam {
            ui.painter().rect_filled(cover, CornerRadius::ZERO, Color32::from_rgba_unmultiplied(6, 10, 14, 196));
        }
        ui.painter().rect_filled(footer, CornerRadius::ZERO, f.t.surface);
        if let Some(clear) = clear_target {
            let clear_hint = match painted_layout.0 {
                PinInputMode::Numeric => "L3 / Del",
                PinInputMode::QuickPin => "← / Del   → = B",
            };
            paint_pin_footer(ui, clear, t!("Clear"), clear_hint, s, f.t.text);
        }
        if let Some(cancel) = back_target {
            let hint = match (mandatory, painted_layout.0) {
                (false, _) => "B / Esc",
                (true, PinInputMode::Numeric) => "L3 / Del / B / Esc",
                (true, PinInputMode::QuickPin) => "← / Del / B / Esc   → = B",
            };
            paint_pin_footer(ui, cancel, pin_cancel_label(mandatory), hint, s, f.t.text);
        }
        // Neither a claimed batch nor the release of a pre-clear gesture may
        // act on the card, even if its geometry overlaps on a narrow screen.
        let armed = armed && pointer_armed;
        if let Some((events, _)) = steam_view {
            // Hardware may already have switched the page. A pointer intent
            // from that previous layout must not affect the new one.
            let mut events = if self.pin_layout() == painted_layout { events } else { Default::default() };
            if !pointer_active || self.focus != painted_focus || !entry_ready {
                events.hovered_cell = None;
            }
            if !entry_ready {
                events.clicked_quick_key = None;
                events.clicked_cell = events.clicked_cell.filter(|cell| cell.is_recovery_action());
            }
            confirm.filter_pointer(
                &mut events, armed && entry_ready && layout_reviewed(self) && pointer_confirm_reviewed,
            );
            let before_mode = self.input_mode;
            let (outcome, cue) = self.apply_steam_pin_pointer(events, armed, ctrl, now_secs);
            if outcome != PinModalOutcome::Pending
                || (armed && (self.fence_mode_switch(before_mode, frame_nr, primary_down)
                    || self.fence_pending_confirmation(&confirm, outcome, frame_nr, primary_down)))
            {
                bp.retire_pin_input();
                ctx.stop_dragging();
                PinPointerAim::retire_modal(ui);
                ctx.request_repaint();
            }
            if let Some(cue) = cue {
                nav_sound::play_with_policy(cue, nav_policy);
                ctx.request_repaint();
            }
            return outcome;
        }

        // A physical mode/stage change can replace the native keypad before
        // paint; do not rebind an old contact to its replacement controls.
        let aim = if self.pin_layout() == painted_layout && armed { aim } else { PinPointerAim::default() };
        let t_theme = &f.t;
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

        let native_layout = if self.input_mode == painted_layout.0 { native_layout }
            else { native_pin_layout(screen, s, self.input_mode) };
        let key_text_scale = super::steam_ui::modals::pin_key_text_scale(ui, s);
        let Some(NativePinLayout { card, inner, scale: s, gap, mode_h, cell_h, confirm_h, minimum, compact }) = native_layout else {
            if screen.is_positive() {
                super::steam_ui::modals::paint_pin_label(&p, screen, t!("Unavailable"), w::font(14.0), body_fg);
            }
            return PinModalOutcome::Pending;
        };

        let card_radius = CornerRadius::same(if steam { 8 } else { 14 });
        p.rect_filled(card, card_radius, card_bg);
        p.rect_stroke(card, card_radius, Stroke::new(1.0, card_border), StrokeKind::Inside);

        let mut y = inner.top();

        // Title row with Lock icon.
        self.paint_native_title(
            &p, Rect::from_min_size(pos2(inner.left(), y),
                vec2(inner.width(), compact.map_or(28.0 * s, |l| l.title_h))),
            key_text_scale, header_fg,
        );
        y += compact.map_or(34.0 * s, |l| l.title_h);

        // Subtitle prompt.
        let subtitle = pin_purpose_prompt(self.purpose,
            matches!(&self.stage, ConfigureStage::ConfirmSecond { .. }), self.input_mode);
        super::steam_ui::modals::paint_pin_label(
            &p, Rect::from_min_size(pos2(inner.left(), y), vec2(inner.width(), compact.map_or(26.0 * s, |l| l.prompt_h))),
            subtitle, w::font(15.0 * key_text_scale), body_fg,
        );
        y += compact.map_or(28.0 * s, |l| l.prompt_h);

        // Masked 4-6 dot entry indicator (vector circles, zero glyph tofu).
        let dot_r = (8.0 * s).clamp(5.0, 14.0);
        let dot_stride = (32.0 * s).clamp(20.0, 44.0);
        let dot_stride = if compact.is_some() {
            dot_stride.min((inner.width() - 2.0 * (dot_r + 10.0 * s)) / (MAX_PIN_LEN - 1) as f32)
        } else { dot_stride };
        let total_dots_w = dot_stride * (MAX_PIN_LEN.saturating_sub(1) as f32);
        let offset = shake.map_or(0.0, |elapsed| super::steam_ui::modals::pin_error_shake_offset_px(elapsed, reduced_motion) * s);
        let dots_start_x = inner.center().x - total_dots_w * 0.5 + offset;
        let dots_y = y + compact.map_or(dot_r + 6.0 * s, |l| l.dots_h * 0.5);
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
        y = compact.map_or(dots_y + dot_r + 12.0 * s, |l| y + l.dots_h);

        // Feedback line (wrong attempts remaining / cooldown countdown / confirm mismatch / saved notice).
        let feedback_text = if entry_ready { self.feedback_for_paint(now_secs, danger, accent, body_fg, false) }
            else { Some((t!("Release controls to continue.").to_owned(), body_fg)) };
        PinFeedbackPresentation::new(entry_ready, self.feedback, self.error_started_at)
            .reset_if_replaced(&mut self.feedback_presentation, &ctx, ui.layer_id());
        let feedback_h = compact.map_or(28.0 * s, |layout| layout.feedback_h);
        let feedback_blocked = if let Some((msg, col)) = feedback_text.as_ref() {
            let feedback_rect =
                Rect::from_min_size(pos2(inner.left(), y), vec2(inner.width(), feedback_h));
            paint_native_pin_feedback(
                ui, &p, feedback_rect, footer_id, msg, *col, s, armed, feedback_scroll,
            )
        } else {
            paint_native_pin_feedback(
                ui, &p, Rect::NOTHING, footer_id, "", body_fg, s, false, 0.0,
            )
        };
        let aim = if feedback_blocked {
            PinPointerAim::clear(ui, "bp-pin-host-contact");
            PinPointerAim::default()
        } else {
            aim
        };
        y += feedback_h;

        let cell_radius = CornerRadius::same(if steam { 6 } else { 10 });
        let locked_out = input_locked;
        let mut clicked_cell: Option<KeypadCell> = None;
        let mut clicked_quick_key: Option<PinInputKey> = None;

        // Input mode switcher bar (>= 48px height, toggles Numeric 0-9 <-> Quick-PIN gamepad buttons).
        let mode_rect = Rect::from_min_size(pos2(inner.left(), y), vec2(inner.width(), mode_h));
        let (mode_hover, mode_click) = aim.target(ui, screen, mode_rect, KeypadCell::SwitchMode.id(), true);
        if armed && pointer_active && self.focus == painted_focus && mode_hover
            && self.input_mode == PinInputMode::Numeric {
            self.focus = KeypadCell::SwitchMode;
        }
        if mode_click && armed {
            clicked_cell = Some(KeypadCell::SwitchMode);
        }
        let mode_focused = self.native_focus_visible(KeypadCell::SwitchMode, locked_out);
        let (m_fill, m_fg) = if mode_focused {
            (focus_fill, focus_fg)
        } else {
            (btn_fill, btn_fg)
        };
        p.rect_filled(mode_rect, cell_radius, m_fill);
        if mode_focused {
            p.rect_stroke(
                mode_rect,
                cell_radius,
                Stroke::new(2.0, accent),
                StrokeKind::Outside,
            );
        } else {
            p.rect_stroke(
                mode_rect,
                cell_radius,
                Stroke::new(1.0, card_border),
                StrokeKind::Inside,
            );
        }
        let mode_label = format!("{}  ·  {}", self.input_mode.label(), t!("Switch input mode"));
        super::steam_ui::modals::paint_pin_label(
            &p, mode_rect, &mode_label, w::font_semibold(14.5 * key_text_scale), m_fg,
        );
        y += compact.map_or(mode_h + gap, |l| l.mode_h);

        let confirm_y = match self.input_mode {
            PinInputMode::Numeric => {
                // 3x4 numeric keypad grid (>= 48px cells).
                let available_keypad_h =
                    (inner.bottom() - y - confirm_h - gap * 1.5).max(cell_h * 2.0);
                let eff_cell_h = compact.map_or(((available_keypad_h - gap * 3.0) / 4.0)
                    .min(cell_h).max(MIN_KEYPAD_CELL_PX), |l| l.cell_h);
                let cell_w = ((inner.width() - gap * 2.0) / 3.0).max(minimum);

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
                            KeypadCell::SwitchMode => true,
                            KeypadCell::Digit(_) => !locked_out && self.digits.len() < MAX_PIN_LEN,
                            KeypadCell::Backspace => !self.digits.is_empty(),
                            KeypadCell::Cancel => true,
                            KeypadCell::Confirm => !locked_out && self.digits.len() >= MIN_PIN_LEN,
                        };
                        let (hovered, clicked) = aim.target(ui, screen, rect, cell.id(), enabled);
                        if armed && pointer_active && self.focus == painted_focus && hovered && enabled {
                            self.focus = cell;
                        }
                        if clicked && armed {
                            self.focus = cell;
                            clicked_cell = Some(cell);
                        }
                        let focused = self.native_focus_visible(cell, locked_out);
                        let (fill, fg) = if !enabled {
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
                        self.paint_native_pin_key_label(&p, rect, cell, key_text_scale, fg);
                    }
                }
                y + 4.0 * eff_cell_h + 3.0 * gap + gap * 1.25
            }
            PinInputMode::QuickPin => {
                // 2x4 Steam Deck Quick-PIN button grid (A/B/X/Y, LB/RB/LT/RT) + utility row (>= 48px cells).
                let available_keypad_h =
                    (inner.bottom() - y - confirm_h - gap * 1.5).max(cell_h * 2.0);
                let eff_cell_h = compact.map_or(((available_keypad_h - gap * 2.0) / 3.0)
                    .min(cell_h).max(MIN_KEYPAD_CELL_PX), |l| l.cell_h);
                let q_cell_w = ((inner.width() - gap * 3.0) / 4.0).max(minimum);
                let can_push = !locked_out && self.digits.len() < MAX_PIN_LEN;

                for (r_idx, row) in KeypadCell::QUICK_PIN_GRID.iter().enumerate() {
                    for (c_idx, &key) in row.iter().enumerate() {
                        let rect = Rect::from_min_size(
                            pos2(
                                inner.left() + c_idx as f32 * (q_cell_w + gap),
                                y + r_idx as f32 * (eff_cell_h + gap),
                            ),
                            vec2(q_cell_w, eff_cell_h),
                        );
                        let (hovered, clicked) = aim.target(ui, screen, rect,
                            Id::unique(("bp-pin-quick", r_idx, c_idx)), can_push);
                        if clicked && armed && can_push {
                            clicked_quick_key = Some(key);
                        }
                        let (fill, fg) = if !can_push {
                            (disabled_fill, disabled_fg)
                        } else if hovered {
                            (focus_fill, focus_fg)
                        } else {
                            (btn_fill, btn_fg)
                        };
                        p.rect_filled(rect, cell_radius, fill);
                        p.rect_stroke(
                            rect,
                            cell_radius,
                            Stroke::new(if hovered { 2.0 } else { 1.0 }, if hovered { accent } else { card_border }),
                            StrokeKind::Inside,
                        );
                        super::steam_ui::modals::paint_pin_label(
                            &p,
                            rect,
                            key.label(),
                            w::font_bold(19.0 * key_text_scale),
                            fg,
                        );
                    }
                }

                // Utility row: Backspace + Cancel (>= 48px height).
                let util_y = y + 2.0 * (eff_cell_h + gap);
                let util_w = ((inner.width() - gap) * 0.5).max(minimum);
                for (idx, (cell, enabled)) in [
                    (KeypadCell::Backspace, !self.digits.is_empty()),
                    (KeypadCell::Cancel, true),
                ]
                .into_iter()
                .enumerate()
                {
                    let rect = Rect::from_min_size(
                        pos2(inner.left() + idx as f32 * (util_w + gap), util_y),
                        vec2(util_w, eff_cell_h),
                    );
                    let (hovered, clicked) = aim.target(ui, screen, rect, cell.id(), enabled);
                    if clicked && armed {
                        clicked_cell = Some(cell);
                    }
                    let focused = self.native_focus_visible(cell, locked_out);
                    let (fill, fg) = if !enabled {
                        (disabled_fill, disabled_fg)
                    } else if focused || hovered {
                        (focus_fill, focus_fg)
                    } else {
                        (btn_fill, btn_fg)
                    };
                    p.rect_filled(rect, cell_radius, fill);
                    if focused {
                        p.rect_stroke(rect, cell_radius, Stroke::new(2.0, accent), StrokeKind::Inside);
                    }
                    self.paint_native_pin_key_label(&p, rect, cell, key_text_scale, fg);
                }

                y + 3.0 * eff_cell_h + 2.0 * gap + gap * 1.25
            }
        };

        // Full-width Confirm button below the keypad (>= 48px height).
        let confirm_rect = compact.map_or_else(|| Rect::from_min_size(
            pos2(inner.left(), confirm_y), vec2(inner.width(), confirm_h),
        ), |l| l.confirm(card));
        let confirm_enabled = !locked_out && self.digits.len() >= MIN_PIN_LEN;
        let (confirm_hover, confirm_click) = aim.target(ui, screen, confirm_rect, KeypadCell::Confirm.id(), confirm_enabled);
        if armed && pointer_active && self.focus == painted_focus && confirm_hover && confirm_enabled {
            self.focus = KeypadCell::Confirm;
        }
        if confirm_click && armed {
            self.focus = KeypadCell::Confirm;
            clicked_cell = Some(KeypadCell::Confirm);
        }
        let confirm_focused = self.native_focus_visible(KeypadCell::Confirm, locked_out);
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
        super::steam_ui::modals::paint_pin_label(
            &p, confirm_rect, &confirm_label, w::font_bold(17.0 * key_text_scale), c_fg,
        );

        if let Some(key) = clicked_quick_key {
            let ok = self.push_key(key, ctrl, now_secs);
            nav_sound::play_with_policy(if ok { Cue::Confirm } else { Cue::Back }, nav_policy);
            ctx.request_repaint();
            return PinModalOutcome::Pending;
        }

        if let Some(cell) = clicked_cell.filter(|cell| entry_ready || cell.is_recovery_action()) {
            if cell == KeypadCell::Cancel {
                let outcome = self.finish_back_batch(bp, ui, frame_nr, primary_down);
                if outcome == PinModalOutcome::Pending {
                    self.keep_focus_visible(input_locked);
                }
                nav_sound::play_with_policy(Cue::Back, nav_policy);
                ctx.request_repaint();
                return outcome;
            }
            if cell == KeypadCell::Confirm && !confirm.claim(
                armed && entry_ready && layout_reviewed(self) && pointer_confirm_reviewed,
            ) {
                return PinModalOutcome::Pending;
            }
            let before_mode = self.input_mode;
            let (outcome, cue) = self.activate_cell(cell, ctrl, now_secs);
            if outcome != PinModalOutcome::Pending
                || self.fence_mode_switch(before_mode, frame_nr, primary_down)
                || self.fence_pending_confirmation(&confirm, outcome, frame_nr, primary_down)
            {
                bp.retire_pin_input();
                ctx.stop_dragging();
                PinPointerAim::retire_modal(ui);
            }
            if let Some(c) = cue {
                nav_sound::play_with_policy(c, nav_policy);
            }
            ctx.request_repaint();
            return outcome;
        }

        PinModalOutcome::Pending
    }
}

/// Only the already painted, unchanged entry may be submitted. Sources are
/// drained in different orders (pad, raw key edits, then pointer), so decide
/// before dispatch whether any of them proposes an edit in the same frame.
struct PinConfirmOnPaint {
    available: bool,
    claimed: bool,
    unchanged: bool,
    pending_pointer: bool,
    short_feedback: bool,
}

impl PinConfirmOnPaint {
    fn new(visible_enabled: bool, mode: PinInputMode, focus: KeypadCell,
        presses: &[(Press, bool)], other_edit: bool) -> Self {
        let unchanged = !other_edit && !presses.iter()
            .any(|&(press, _)| pin_pad_edits_draft(mode, focus, press));
        Self { available: visible_enabled && unchanged, claimed: false,
            unchanged, pending_pointer: false, short_feedback: false }
    }

    fn block_pending_pointer(&mut self, contact: bool) {
        self.pending_pointer |= contact;
    }

    fn claim_pad(&mut self, reviewed: bool) -> bool {
        !self.pending_pointer && self.claim(reviewed)
    }

    fn claim_short_feedback(&mut self, reviewed: bool) -> bool {
        let accepted = reviewed && self.unchanged && !self.pending_pointer
            && !self.claimed && !self.short_feedback;
        self.short_feedback |= accepted;
        accepted
    }

    fn claim(&mut self, reviewed: bool) -> bool {
        let accepted = reviewed && std::mem::take(&mut self.available);
        self.claimed |= accepted;
        accepted
    }

    fn filter_pointer(&mut self, events: &mut super::steam_ui::modals::PinModalDrawEvents, reviewed: bool) {
        if events.clicked_cell == Some(KeypadCell::Confirm) && !self.claim(reviewed) {
            events.clicked_cell = None;
        }
    }
}

fn native_pin_contact(primary_down: bool, events: &[egui::Event]) -> bool {
    primary_down || events.iter().any(|e| matches!(e,
        egui::Event::PointerButton { button: egui::PointerButton::Primary, .. }
            | egui::Event::Touch { .. }))
}

fn pin_pad_submits(mode: PinInputMode, focus: KeypadCell, press: Press) -> bool {
    matches!((mode, focus, press),
        (PinInputMode::Numeric, _, Press::Y)
        | (PinInputMode::Numeric, KeypadCell::Confirm, Press::A)
        | (PinInputMode::QuickPin, _, Press::Start))
}

fn pin_pad_edits_draft(mode: PinInputMode, focus: KeypadCell, press: Press) -> bool {
    match (mode, press) {
        (_, Press::Select | Press::L3 | Press::B) => true,
        (PinInputMode::Numeric, Press::A) => focus != KeypadCell::Confirm,
        (PinInputMode::Numeric, Press::X) => true,
        (PinInputMode::QuickPin, Press::A | Press::X | Press::Y | Press::Lb | Press::Rb
            | Press::Lt | Press::Rt | Press::Move(Dir::Left | Dir::Right) | Press::R3 | Press::Guide) => true,
        _ => false,
    }
}

fn pin_keyboard_edits_draft(events: &[egui::Event]) -> bool {
    events.iter().filter_map(pin_keyboard_key).any(|key| {
        matches!(key, egui::Key::Backspace | egui::Key::Tab) || pin_keyboard_digit(key).is_some()
    })
}

fn pin_pad_retargets(
    mode: PinInputMode, painted: KeypadCell, entered: usize, input_locked: bool,
    presses: &[(Press, bool)],
) -> bool {
    mode == PinInputMode::Numeric && presses.iter().any(|&(press, _)| {
        matches!(press, Press::Move(dir) if painted.move_to_focusable(dir, entered, input_locked) != painted)
    })
}

fn pin_focus_reviewed(press: Press, mode: PinInputMode, painted: KeypadCell, current: KeypadCell) -> bool {
    !matches!((press, mode), (Press::A, PinInputMode::Numeric)) || painted == current
}

fn pin_cancel_pressed(mode: PinInputMode, presses: &[(Press, bool)], escape_pressed: bool) -> bool {
    escape_pressed || presses.iter().any(|(press, _)| {
        matches!(press, Press::B)
            || (mode == PinInputMode::QuickPin && matches!(press, Press::R3 | Press::Guide))
    })
}

// Confirm on the visibly focused Cancel is a negative action. Do not let
// another input from the same batch relocate the focus before interpreting A.
fn pin_pad_cancel_on_paint(
    mode: PinInputMode,
    painted: KeypadCell,
    reviewed: bool,
    presses: &[(Press, bool)],
) -> bool {
    reviewed && mode == PinInputMode::Numeric && painted == KeypadCell::Cancel
        && presses.iter().any(|(press, _)| matches!(press, Press::A))
}

#[derive(Default)]
struct PinKeyboardFrame {
    fresh_escape: bool,
    foreign_text: bool,
    entry_edge: bool,
    focus_lost: bool,
}

impl PinKeyboardFrame {
    fn from_events(events: &[egui::Event]) -> Self {
        let mut frame = Self::default();
        for event in events {
            frame.fresh_escape |= pin_keyboard_key(event) == Some(egui::Key::Escape);
            // Never inspect or retain the payload. Plain Text may accompany a
            // normal direct number key; it is not itself a PIN input source.
            frame.foreign_text |= matches!(event, egui::Event::Ime(_) | egui::Event::Paste(_));
            // Release and same-frame taps are events even when the final
            // keys_down and pointer state are empty. Only a quiet frame can
            // separate a retired draft from its successor.
            frame.entry_edge |= matches!(event,
                egui::Event::Key { .. } | egui::Event::PointerButton { .. }
                    | egui::Event::Touch { .. } | egui::Event::Text(_)
                    | egui::Event::PointerGone | egui::Event::WindowFocused(_));
            frame.focus_lost |= matches!(event, egui::Event::WindowFocused(false));
        }
        frame
    }

    fn presentation_visible(&self, current_visible: bool) -> bool {
        current_visible && !self.focus_lost
    }

    fn is_neutral(&self, controls_up: bool) -> bool {
        controls_up && !self.entry_edge && !self.foreign_text
    }
}

fn pin_keyboard_key(event: &egui::Event) -> Option<egui::Key> {
    match *event {
        egui::Event::Key { key, pressed: true, repeat: false, modifiers, .. }
            if !modifiers.ctrl && !modifiers.alt && !modifiers.command => Some(key),
        _ => None,
    }
}

fn pin_keyboard_digit(key: egui::Key) -> Option<u8> {
    Some(match key {
        egui::Key::Num0 => 0,
        egui::Key::Num1 => 1,
        egui::Key::Num2 => 2,
        egui::Key::Num3 => 3,
        egui::Key::Num4 => 4,
        egui::Key::Num5 => 5,
        egui::Key::Num6 => 6,
        egui::Key::Num7 => 7,
        egui::Key::Num8 => 8,
        egui::Key::Num9 => 9,
        _ => return None,
    })
}

fn pin_clear_requested(armed: bool, footer_clicked: bool, events: &[egui::Event]) -> bool {
    armed && (footer_clicked || events.iter().any(|event| {
        pin_keyboard_key(event) == Some(egui::Key::Delete)
            && matches!(event, egui::Event::Key { physical_key: None | Some(egui::Key::Delete), .. })
    }))
}

#[derive(Clone, Copy)]
struct NativePinLayout {
    card: Rect,
    inner: Rect,
    scale: f32,
    gap: f32,
    mode_h: f32,
    cell_h: f32,
    confirm_h: f32,
    minimum: f32,
    compact: Option<super::steam_ui::modals::PinCardLayout>,
}

fn native_pin_layout(screen: Rect, s: f32, mode: PinInputMode) -> Option<NativePinLayout> {
    let cell_h = (52.0 * s).max(MIN_KEYPAD_CELL_PX);
    let mode_h = (48.0 * s).max(MIN_KEYPAD_CELL_PX);
    let gap = (10.0 * s).max(6.0);
    let pad = (24.0 * s).max(16.0);
    let max_card_w = (screen.width() - pad * 2.0).max(260.0);
    let card_w = (440.0 * s).min(max_card_w);
    let keypad_h = match mode {
        PinInputMode::Numeric => cell_h * 4.0 + gap * 3.0,
        PinInputMode::QuickPin => cell_h * 3.0 + gap * 2.0,
    };
    let confirm_h = (50.0 * s).max(MIN_KEYPAD_CELL_PX);
    let header_block_h = 132.0 * s;
    let desired_h = pad * 2.0 + header_block_h + mode_h + gap + keypad_h + gap * 1.5 + confirm_h;
    let max_card_h = (screen.height() - pad * 2.0).max(240.0);
    let card_h = desired_h.min(max_card_h);
    let columns = if mode == PinInputMode::Numeric { 3.0 } else { 4.0 };
    let needs_reflow = desired_h > screen.height() - 2.0 * pad
        || card_w > screen.width() - 2.0 * pad
        || card_w - 2.0 * pad < columns * MIN_KEYPAD_CELL_PX + (columns - 1.0) * gap;
    // Keep the normal native card unchanged. On a short/OSK surface use the
    // same anchored rows as Steam rather than expanding key hit boxes past the clip.
    let compact = if needs_reflow { Some(super::steam_ui::modals::pin_card_layout(screen, s, mode)?) } else { None };
    let card = compact.map_or_else(|| Rect::from_center_size(screen.center(), vec2(card_w, card_h)), |l| l.card);
    let s = compact.map_or(s, |l| l.scale);
    let gap = compact.map_or(gap, |l| l.gap);
    let mode_h = compact.map_or(mode_h, |l| l.switch_h);
    let minimum = if compact.is_some() { 0.0 } else { MIN_KEYPAD_CELL_PX };

    let inner = compact.map_or_else(|| card.shrink(pad), |l| Rect::from_min_max(
        pos2(l.confirm(card).left(), card.top() + l.pad_y),
        pos2(l.confirm(card).right(), card.bottom() - l.pad_y),
    ));
    Some(NativePinLayout { card, inner, scale: s, gap, mode_h, cell_h, confirm_h, minimum, compact })
}

// The keypad and full-width recovery strip must share one keyboard-free band.
// Only the current pass's measured reservation counts, never an inferred OSK size.
fn pin_keyboard_aperture(bounds: Rect, keyboard: Option<Rect>) -> Rect {
    let Some(keyboard) = keyboard else { return bounds; };
    let occupied = bounds.intersect(keyboard);
    if !occupied.is_positive() { return bounds; }
    let above = Rect::from_min_max(bounds.min, pos2(bounds.right(), occupied.top()));
    let below = Rect::from_min_max(pos2(bounds.left(), occupied.bottom()), bounds.max);
    if above.height() >= below.height() { above } else { below }
}

/// Fit the host's recovery strip to the same visible surface as the Steam card.
/// Keeping it against the uncut window bottom hid both touch targets whenever
/// a shorter safe clip was active, even though the card had already refitted.
fn pin_host_layout(bounds: Rect, scale: f32, keyboard: Option<Rect>) -> (Rect, Rect) {
    clear_control_layout(pin_keyboard_aperture(bounds, keyboard), scale)
}

fn clear_control_layout(full: Rect, scale: f32) -> (Rect, Rect) {
    let available = full.height().max(0.0);
    // Reserve a whole Clear target on normal viewports without letting raw
    // high-density spacing starve the keypad on shorter logical surfaces.
    let cap = (available * 0.15).max(MIN_KEYPAD_CELL_PX.min(available * 0.25));
    let height = (48.0 * scale).max(MIN_KEYPAD_CELL_PX).min(cap);
    let y = full.bottom() - height;
    (Rect::from_min_max(full.min, pos2(full.right(), y)),
     Rect::from_min_max(pos2(full.left(), y), full.max))
}

fn pin_footer_targets(footer: Rect, scale: f32) -> Option<(Rect, Rect)> {
    let gap = (8.0 * scale).clamp(4.0, 16.0);
    if !footer.is_positive() || footer.width() < 2.0 * MIN_KEYPAD_CELL_PX + gap {
        return None;
    }
    let x = footer.center().x;
    Some((
        Rect::from_min_max(footer.min, pos2(x - gap * 0.5, footer.bottom())),
        Rect::from_min_max(pos2(x + gap * 0.5, footer.top()), footer.max),
    ))
}

/// When clipping leaves room for one real hit target but not the usual pair,
/// retain the recovery route rather than hiding both. The host still maps
/// this target to Clear (never dismissal) for a mandatory challenge.
fn pin_footer_action_targets(footer: Rect, scale: f32, mandatory: bool) -> (Option<Rect>, Option<Rect>) {
    if ![footer.left(), footer.top(), footer.right(), footer.bottom()]
        .into_iter().all(f32::is_finite)
    {
        return (None, None);
    }
    if mandatory {
        // Both footer intents clear the same draft. Expose one real hit target
        // through the mandatory Back route, without adding a dismissal path.
        return (None, (footer.width() >= MIN_KEYPAD_CELL_PX && footer.height() >= 34.0)
            .then_some(footer));
    }
    match pin_footer_targets(footer, scale) {
        Some((clear, back)) => (Some(clear), Some(back)),
        None if footer.width() >= MIN_KEYPAD_CELL_PX && footer.height() >= 34.0 => {
            (None, Some(footer))
        }
        None => (None, None),
    }
}

/// Egui deliberately offers nearby widgets a click in the gutter. A PIN action
/// needs the entire primary gesture inside the actual painted key instead.
#[derive(Clone, Copy, Default)]
pub(in crate::bigpicture) struct PinPointerAim {
    hover: Option<egui::Pos2>,
    release: Option<Rect>,
}

// Keep one live bounding box and one optional touch identity for a pending
// primary press. A brief excursion into a gutter still invalidates a click
// even if the pointer returns. The touch identity retires with the press.
#[derive(Clone, Copy)]
struct PinPrimaryContact {
    path: Rect,
    touch: Option<(egui::TouchDeviceId, egui::TouchId)>,
}

fn pin_release_path(held: &mut Option<PinPrimaryContact>, events: &[egui::Event], primary_down: bool) -> Option<Rect> {
    let mut release = None;
    let mut ambiguous = false;
    let mut touch = held.as_ref().and_then(|hold| hold.touch);
    for event in events {
        // multi_touch() describes only the final active touches. A second
        // contact can start and finish before that sample, even in the
        // primary release frame. Neither that mixed gesture nor its tail
        // is a reviewed key press. Ordinary paired Touch/Pointer events
        // with the same identity still represent exactly one contact.
        if let egui::Event::Touch { device_id, id, .. } = *event {
            let identity = (device_id, id);
            ambiguous |= touch.is_some_and(|previous| previous != identity);
            touch.get_or_insert(identity);
        }
        match *event {
            egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed: true, .. } => {
                ambiguous |= held.is_some() || release.is_some();
                *held = Some(PinPrimaryContact { path: Rect::from_min_max(pos, pos), touch: None });
            }
            egui::Event::PointerMoved(pos) |
            egui::Event::Touch { pos, phase: egui::TouchPhase::Move, .. } => {
                if let Some(hold) = held.as_mut() { hold.path.extend_with(pos); }
            }
            egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed: false, .. } => {
                ambiguous |= release.is_some();
                release = held.take().map(|mut hold| { hold.path.extend_with(pos); hold.path });
            }
            egui::Event::Touch { phase: egui::TouchPhase::Cancel, .. } |
            egui::Event::WindowFocused(false) => { *held = None; ambiguous = true; }
            egui::Event::PointerGone => { *held = None; }
            _ => {}
        }
    }
    if !primary_down || ambiguous { *held = None; }
    else if let Some(hold) = held.as_mut() { hold.touch = touch; }
    release.filter(|_| !ambiguous)
}

impl PinPointerAim {
    pub(in crate::bigpicture) fn sample(ui: &Ui, domain: &'static str, surface: Id, armed: bool) -> Self {
        let ctx = ui.ctx();
        let frame = ctx.cumulative_frame_nr();
        if ctx.current_pass_index() != 0 { return Self::default(); }
        let key = Id::new((domain, ctx.viewport_id(), ui.layer_id()));
        // One live bounding box and optional touch identity per painter,
        // never a sequence of keys, values or positions. Do not retain a
        // released gesture in egui memory.
        type Hold = (u64, Id, PinPrimaryContact);
        let mut held = ctx.data(|d| d.get_temp::<Hold>(key))
            .filter(|(last, view, _)| last.checked_add(1) == Some(frame) && *view == surface)
            .map(|(_, _, path)| path);
        let aim = ctx.input(|i| {
            if !armed || !i.focused || i.multi_touch().is_some() {
                held = None;
                return Self::default();
            }
            let release = pin_release_path(&mut held, &i.events, i.pointer.primary_down());
            Self { hover: i.pointer.hover_pos(), release }
        });
        ctx.data_mut(|d| match held {
            Some(path) => { d.insert_temp(key, (frame, surface, path)); },
            None => d.remove::<Hold>(key),
        });
        aim
    }

    pub(in crate::bigpicture) fn clear(ui: &Ui, domain: &'static str) {
        let ctx = ui.ctx();
        let key = Id::new((domain, ctx.viewport_id(), ui.layer_id()));
        type Hold = (u64, Id, PinPrimaryContact);
        ctx.data_mut(|d| d.remove::<Hold>(key));
    }

    fn retire_modal(ui: &Ui) {
        Self::clear(ui, "bp-pin-steam-contact");
        Self::clear(ui, "bp-pin-host-contact");
    }

    fn released_outside(self, screen: Rect, card: Rect) -> bool {
        self.release.is_some_and(|path| screen.contains_rect(path)
            && (path.right() < card.left() || path.left() > card.right()
                || path.bottom() < card.top() || path.top() > card.bottom()))
    }

    pub(in crate::bigpicture) fn target(self, ui: &Ui, clip: Rect, rect: Rect, id: Id, enabled: bool) -> (bool, bool) {
        if !enabled || !rect.is_positive() || !clip.contains_rect(rect) || !ui.clip_rect().contains_rect(rect) {
            return (false, false);
        }
        let hit = ui.interact(rect, id, Sense::click());
        let hover = hit.hovered() && self.hover.is_some_and(|pos| rect.contains(pos));
        if hover { hit.clone().on_hover_cursor(egui::CursorIcon::PointingHand); }
        (hover, hit.clicked_by(egui::PointerButton::Primary)
            && self.release.is_some_and(|path| rect.contains_rect(path)))
    }
}

fn pin_rect_key(rect: Rect) -> [u32; 4] {
    [rect.left().to_bits(), rect.top().to_bits(), rect.right().to_bits(), rect.bottom().to_bits()]
}

// Use the wrapped/scrollable feedback region on both native card sizes.
// Long translations can overflow even when all keypad rows fit without reflow.
#[allow(clippy::too_many_arguments)]
fn paint_native_pin_feedback(
    ui: &Ui,
    painter: &egui::Painter,
    rect: Rect,
    modal_id: Id,
    text: &str,
    color: Color32,
    scale: f32,
    armed: bool,
    scroll: f32,
) -> bool {
    let id = modal_id.with(("native-feedback", pin_rect_key(rect), scale.to_bits()));
    super::steam_ui::modals::paint_pin_feedback(
        ui, painter, rect, id, text, color, scale, armed, scroll,
    )
}

fn pin_footer_clicked(ui: &Ui, rect: Rect, id: Id, aim: PinPointerAim) -> bool {
    aim.target(ui, ui.clip_rect(), rect, id.with(pin_rect_key(rect)), true).1
}

fn pin_footer_galley(
    p: &egui::Painter, rect: Rect, label: &str, hint: &str, scale: f32, ink: Color32,
) -> std::sync::Arc<egui::Galley> {
    let job = |text: &str, size: f32| {
        let mut job = egui::text::LayoutJob::simple(
            text.to_owned(), w::font_semibold(size), ink, rect.width().max(1.0),
        );
        job.wrap.break_anywhere = true;
        job.halign = egui::Align::Center;
        job
    };
    let fits = |galley: &egui::Galley| {
        galley.size().y <= rect.height() && galley.size().x <= rect.width() + 0.5
    };
    let text_factor = super::steam_ui::settings_paint::text_scale_factor(
        super::steam_ui::settings_paint::native_text_scale_pct(p.ctx()),
    );
    let mut size = (16.0 * scale * text_factor).max(10.0);
    loop {
        let action = p.layout_job(job(label, size));
        if fits(&action) {
            if hint.is_empty() {
                return action;
            }
            // Keep the recovery action readable first. A shortcut is helpful,
            // but must not force an otherwise full-size label down to tiny
            // type on the clipped/short surface. Allow one ordinary fitting
            // step, rather than shrinking both lines all the way to the floor.
            let combined = format!("{label}\n{hint}");
            for combined_size in [size, (size * 0.88).max(8.0)] {
                let galley = p.layout_job(job(&combined, combined_size));
                if fits(&galley) {
                    return galley;
                }
            }
            return action;
        }
        if size <= 8.0 {
            let mut compact = job(label, 8.0);
            compact.wrap.max_rows = 1;
            return p.layout_job(compact);
        }
        size = (size * 0.88).max(8.0);
    }
}

fn paint_pin_footer(ui: &Ui, rect: Rect, label: &str, hint: &str, scale: f32, ink: Color32) {
    let clip = ui.clip_rect().intersect(rect);
    if !clip.is_positive() {
        return;
    }
    let text = rect.shrink2(vec2(4.0, 1.0));
    let p = ui.painter().with_clip_rect(clip);
    let galley = pin_footer_galley(&p, text, label, hint, scale, ink);
    // Center alignment gives the galley a nonzero local origin.
    // Anchor the real text rectangle, not its unshifted paint origin.
    let pos = Align2::CENTER_CENTER.anchor_size(text.center(), galley.size()).min
        - galley.rect.min.to_vec2();
    p.galley(pos, galley, ink);
}

fn pin_app_surface_covered(exiting: bool, launch_popup: bool, ingame_overlay: bool) -> bool {
    exiting || launch_popup || ingame_overlay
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
    fn synthetic_guide_opener() -> super::super::menu::GuidePinOpener {
        super::super::menu::GuidePinOpener::synthetic_for_test()
    }

    #[test]
    fn w52_guide_bookmark_is_consumed_only_by_one_explicit_ordinary_back() {
        let mut modal = PinLockModal::open(PinModalPurpose::Unlock, 1);
        modal.remember_guide_opener(synthetic_guide_opener());
        assert!(modal.take_cancelled_guide(PinModalOutcome::Pending).is_none());
        assert!(modal.guide_opener.is_some());
        assert_eq!(modal.back_batch(2, false), PinModalOutcome::Cancelled);
        assert!(modal.take_cancelled_guide(PinModalOutcome::Cancelled).is_some());
        assert!(modal.take_cancelled_guide(PinModalOutcome::Cancelled).is_none());

        for outcome in [PinModalOutcome::Cancelled, PinModalOutcome::Unlocked] {
            let mut replacement = PinLockModal::open(PinModalPurpose::Unlock, 1);
            replacement.remember_guide_opener(synthetic_guide_opener());
            // An implicit cancellation or success may close PIN, but is not Back.
            assert!(replacement.take_cancelled_guide(outcome).is_none());
            assert!(replacement.guide_opener.is_none());
        }
    }

    #[test]
    fn w52_rebuilt_pin_or_mandatory_challenge_cannot_return_to_old_guide() {
        use super::super::system::family_pin::MandatoryPinTrigger;
        let mut ordinary = PinLockModal::open(PinModalPurpose::Unlock, 1);
        ordinary.remember_guide_opener(synthetic_guide_opener());
        assert!(!ordinary.observe_entry_visibility(1, true));
        assert!(ordinary.observe_entry_visibility(2, false));
        assert_eq!(ordinary.handle_back(), PinModalOutcome::Cancelled);
        assert!(ordinary.take_cancelled_guide(PinModalOutcome::Cancelled).is_none());

        let mut ctrl = configured_controller("7391"); // synthetic local fixture only
        let scope = PinSessionScope::new(Some(101), 3).unwrap();
        assert!(ctrl.engage_mandatory(MandatoryPinTrigger::Wake, Some(scope)));
        let mut forced = PinLockModal::open_mandatory(ctrl.mandatory_challenge().unwrap(), 2);
        forced.remember_guide_opener(synthetic_guide_opener());
        assert!(forced.guide_opener.is_none());
        assert_eq!(forced.handle_back(), PinModalOutcome::Pending);
        assert!(forced.take_cancelled_guide(PinModalOutcome::Cancelled).is_none());
        assert!(ctrl.mandatory_required());

        let mut existing = PinLockModal::open(PinModalPurpose::Unlock, 1);
        existing.feed_presses(&[], 1);
        existing.remember_guide_opener(synthetic_guide_opener());
        assert!(existing.guide_opener.is_none(), "never attach to an existing modal");
    }

    use super::*;
    use crate::bigpicture::system::family_pin::{LockScreenPolicy, PinLockRecord, PinLockState};

    fn configured_controller(pin: &str) -> PinLockController {
        let code = PinCode::from_digits(pin).expect("valid pin");
        let rec = PinLockRecord::with_salt(&code, "0011223344556677", LockScreenPolicy::default());
        PinLockController::from_record(rec)
    }

    #[test]
    fn switching_owner_discards_grants_drafts_and_focus_but_keeps_the_cooldown() {
        let mut ctrl = configured_controller("1234");
        let mut modal = PinLockModal::open(PinModalPurpose::Unlock, 1);
        assert!(modal.accepts_session(Some(7), &mut ctrl));
        for d in [1, 2, 3, 4] { assert!(modal.push_digit(d, &ctrl, 1)); }
        assert_eq!(modal.submit(&mut ctrl, 1), PinModalOutcome::Unlocked);
        assert_eq!(ctrl.state(), PinLockState::Unlocked);
        modal.remember_settings_row(7, 2, Id::unique("old-row"), Id::unique("old-next"));
        assert!(modal.push_digit(1, &ctrl, 2));
        modal.feed_presses(&[(Press::Y, false)], 2);
        assert!(!modal.accepts_session(Some(8), &mut ctrl));
        assert_eq!(ctrl.state(), PinLockState::Locked);
        assert!(modal.digits.is_empty() && modal.pending_presses.is_empty() && modal.opener.is_none());

        let mut modal = PinLockModal::open(PinModalPurpose::Unlock, 10);
        assert!(modal.accepts_session(Some(8), &mut ctrl));
        for now in [10, 11, 12] {
            for _ in 0..4 { assert!(modal.push_digit(9, &ctrl, now)); }
            assert_eq!(modal.submit(&mut ctrl, now), PinModalOutcome::Pending);
        }
        let before = ctrl.state();
        assert!(matches!(before, PinLockState::CooldownUntil(_)));
        assert!(!modal.accepts_session(None, &mut ctrl));
        assert_eq!(ctrl.state(), before);
        assert!(!modal.push_digit(1, &ctrl, 13));
    }

    #[test]
    fn settings_opener_cannot_transfer_a_pending_setup_before_the_first_frame() {
        let mut ctrl = PinLockController::unconfigured();
        let mut modal = PinLockModal::open(PinModalPurpose::ConfigureNew, 0);
        modal.remember_settings_row(7, 2, Id::unique("open"), Id::unique("next"));
        for _ in 0..4 { assert!(modal.push_digit(1, &ctrl, 1)); }
        assert_eq!(modal.submit(&mut ctrl, 1), PinModalOutcome::Pending);
        modal.feed_presses(&[(Press::Y, false)], 1);
        assert!(!modal.accepts_session(Some(9), &mut ctrl));
        assert!(modal.digits.is_empty() && modal.pending_presses.is_empty() && modal.opener.is_none());
        assert!(matches!(modal.stage, ConfigureStage::EnterFirst));
        assert!(!ctrl.is_configured());
    }

    #[test]
    fn fresh_modal_never_inherits_another_accounts_unlock_or_resets_device_backoff() {
        let mut ctrl = configured_controller("1234");
        let mut first = PinLockModal::open(PinModalPurpose::Unlock, 1);
        assert!(first.accepts_session(Some(7), &mut ctrl));
        for d in [1, 2, 3, 4] { assert!(first.push_digit(d, &ctrl, 1)); }
        assert_eq!(first.submit(&mut ctrl, 1), PinModalOutcome::Unlocked);
        let mut second = PinLockModal::open(PinModalPurpose::Unlock, 2);
        assert!(second.accepts_session(Some(8), &mut ctrl));
        assert_eq!(ctrl.state(), PinLockState::Locked);
        for now in [2, 3, 4] {
            for _ in 0..4 { assert!(second.push_digit(9, &ctrl, now)); }
            assert_eq!(second.submit(&mut ctrl, now), PinModalOutcome::Pending);
        }
        let blocked = ctrl.remaining_cooldown_secs(4);
        assert!(blocked > 0);
        assert!(!second.accepts_session(Some(0), &mut ctrl));
        let mut returning = PinLockModal::open(PinModalPurpose::Unlock, 4);
        assert!(returning.accepts_session(Some(7), &mut ctrl));
        assert_eq!(ctrl.remaining_cooldown_secs(4), blocked);
    }

    #[test]
    fn same_owner_reauthentication_also_retires_the_entire_pin_modal() {
        let mut bp = crate::bigpicture::BigPicture::default();
        let mut ctrl = configured_controller("1234");
        let mut modal = PinLockModal::open(PinModalPurpose::Unlock, 1);
        for d in [1, 2, 3, 4] { assert!(modal.push_digit(d, &ctrl, 1)); }
        assert_eq!(modal.submit(&mut ctrl, 1), PinModalOutcome::Unlocked);
        bp.pin_controller = Some(ctrl);
        bp.pin_modal = Some(modal);
        bp.pin_pending_toast = Some("old session".into());
        retire_session(&mut bp);
        assert!(!bp.pin_modal_open() && bp.pin_pending_toast.is_none());
        assert_eq!(bp.pin_controller.as_ref().unwrap().state(), PinLockState::Locked);
    }

    #[test]
    fn explicit_clear_preserves_confirmation_and_the_two_b_modes_stay_distinct() {
        let mut ctrl = PinLockController::unconfigured();
        let mut modal = PinLockModal::open(PinModalPurpose::ConfigureNew, 100);
        for _ in 0..MIN_PIN_LEN { assert!(modal.push_digit(1, &ctrl, 100)); }
        assert_eq!(modal.submit(&mut ctrl, 100), PinModalOutcome::Pending);
        assert!(matches!(&modal.stage, ConfigureStage::ConfirmSecond { first_digits } if first_digits.len() == MIN_PIN_LEN));
        assert!(modal.push_digit(2, &ctrl, 101));
        assert!(modal.push_digit(3, &ctrl, 101));
        assert_eq!(modal.apply_press(Press::X, &mut ctrl, 101).0, PinModalOutcome::Pending);
        assert_eq!(modal.entered_len(), 1);
        assert_eq!(modal.apply_press(Press::L3, &mut ctrl, 101).0, PinModalOutcome::Pending);
        assert_eq!(modal.entered_len(), 0);
        assert!(matches!(&modal.stage, ConfigureStage::ConfirmSecond { first_digits } if first_digits.len() == MIN_PIN_LEN));
        assert_eq!(modal.apply_press(Press::L3, &mut ctrl, 101).0, PinModalOutcome::Pending);
        assert_eq!(modal.apply_press(Press::B, &mut ctrl, 101).0, PinModalOutcome::Cancelled);
        assert!(matches!(&modal.stage, ConfigureStage::EnterFirst));
        assert!(!ctrl.is_configured());

        let mut quick = PinLockModal::open(PinModalPurpose::ConfigureNew, 102);
        quick.set_input_mode(PinInputMode::QuickPin);
        assert_eq!(quick.apply_press(Press::Move(Dir::Right), &mut ctrl, 102).0, PinModalOutcome::Pending);
        assert_eq!(quick.entered_len(), 1);
        assert_eq!(quick.apply_press(Press::Move(Dir::Left), &mut ctrl, 102).0, PinModalOutcome::Pending);
        assert_eq!(quick.entered_len(), 0);
        assert_eq!(quick.apply_press(Press::Move(Dir::Right), &mut ctrl, 102).0, PinModalOutcome::Pending);
        assert_eq!(quick.entered_len(), 1);
        assert!(!ctrl.is_configured());
    }

    #[test]
    fn cancel_return_is_one_shot_and_only_success_can_select_the_successor() {
        let mut modal = PinLockModal::open(PinModalPurpose::VerifyToDisable, 0);
        let origin = Id::unique("synthetic-remove");
        let successor = Id::unique("synthetic-setup");
        modal.remember_settings_row(7, 2, origin, successor);
        assert_eq!(modal.return_row(PinModalOutcome::Pending), None);
        assert_eq!(modal.return_row(PinModalOutcome::Cancelled), Some((2, origin)));
        assert_eq!(modal.return_row(PinModalOutcome::Cancelled), None);
        modal.remember_settings_row(7, 2, origin, successor);
        assert_eq!(modal.return_row(PinModalOutcome::Disabled), Some((2, successor)));
    }

    #[test]
    fn clear_hit_target_does_not_overlap_the_modal_body() {
        for (width, height, scale) in [(1280., 800., 1.), (800., 480., 1.5), (300., 100., 2.)] {
            let full = Rect::from_min_size(pos2(5., 7.), vec2(width, height));
            let (body, footer) = clear_control_layout(full, scale);
            assert_eq!(body.top(), full.top());
            assert_eq!(body.bottom(), footer.top());
            assert_eq!(footer.bottom(), full.bottom());
            assert!(footer.height() > 0. && body.height() > 0.);
            assert!(!body.contains(footer.center()));
        }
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
    fn w23_mandatory_back_and_old_prompt_never_release_overlay() {
        use super::super::system::family_pin::{LockScreenPolicy, MandatoryPinTrigger, PinLockRecord, PinSessionScope, PinLockState};
        let code = PinCode::from_digits("1234").unwrap(); // anonymous synthetic fixture
        let mut ctrl = PinLockController::from_record(PinLockRecord::with_salt(
            &code, "synthetic-w23-modal", LockScreenPolicy::default()));
        let scope = PinSessionScope::new(Some(17), 9).unwrap();
        assert!(ctrl.engage_mandatory(MandatoryPinTrigger::Wake, Some(scope)));
        let old = ctrl.mandatory_challenge().unwrap();
        let mut modal = PinLockModal::open_mandatory(old, 100);
        modal.feed_presses(&[(Press::A, false), (Press::B, false)], 1);
        assert!(modal.pending_presses.is_empty());
        assert_eq!(modal.mandatory_frame_armed(2, true, false), (false, false));
        modal.feed_presses(&[(Press::A, false)], 2);
        assert!(modal.pending_presses.is_empty(), "held old input stays retired");
        assert_eq!(modal.mandatory_frame_armed(3, true, true), (false, true));
        modal.feed_presses(&[(Press::A, false)], 3);
        assert!(modal.pending_presses.is_empty(), "neutral release frame stays retired");
        assert_eq!(modal.mandatory_frame_armed(4, true, true), (true, false));
        assert!(modal.push_digit(1, &mut ctrl, 101));
        assert_eq!(modal.apply_press(Press::B, &mut ctrl, 101).0, PinModalOutcome::Pending);
        assert_eq!(modal.entered_len(), 0);
        assert_eq!(modal.activate_cell(KeypadCell::Cancel, &mut ctrl, 101).0, PinModalOutcome::Pending);
        assert_eq!(ctrl.state(), PinLockState::Locked);
        for d in [1, 2, 3, 4] { assert!(modal.push_digit(d, &mut ctrl, 101)); }
        assert!(ctrl.engage_mandatory(MandatoryPinTrigger::Wake, Some(scope)));
        let next = ctrl.mandatory_challenge().unwrap();
        assert_ne!(old, next);
        assert_eq!(modal.submit(&mut ctrl, 102), PinModalOutcome::Pending);
        assert_eq!(ctrl.state(), PinLockState::Locked);
        assert_eq!(modal.entered_len(), 0);
        let mut fresh = PinLockModal::open_mandatory(next, 102);
        for d in [1, 2, 3, 4] { assert!(fresh.push_digit(d, &mut ctrl, 103)); }
        assert_eq!(fresh.submit(&mut ctrl, 103), PinModalOutcome::Unlocked);
        assert!(!ctrl.mandatory_required());
        assert_eq!(ctrl.state(), PinLockState::Unlocked);
    }

    #[test]
    fn backspace_and_cancel_behave_cleanly_with_zero_retention() {
        let ctrl = configured_controller("1234");
        let mut modal = PinLockModal::open(PinModalPurpose::Unlock, 100);
        assert!(modal.push_digit(1, &ctrl, 100));
        assert!(modal.push_digit(2, &ctrl, 100));
        assert_eq!(modal.entered_len(), 2);

        assert!(modal.backspace());
        assert_eq!(modal.entered_len(), 1);
        // Back cancels in a single action, including with symbols still present.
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

        assert!(modal.error_started_at.is_some(), "wrong unlock starts a display-only pulse");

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
    fn confirmation_mismatch_uses_setup_copy_and_clears_the_same_error_as_backspace() {
        let mut ctrl = PinLockController::unconfigured();
        let mut modal = PinLockModal::open(PinModalPurpose::ConfigureNew, 10);
        for digits in [[1, 2, 3, 4], [4, 3, 2, 1]] {
            for digit in digits { assert!(modal.push_digit(digit, &ctrl, 10)); }
            assert_eq!(modal.submit(&mut ctrl, 10), PinModalOutcome::Pending);
        }
        assert_eq!(modal.feedback, Some(PinFeedback::ConfirmMismatch));
        let color = Color32::RED;
        assert_eq!(modal.display_feedback(color, color, color).unwrap().0, t!("The PINs do not match. Start again."));
        assert!(modal.error_started_at.is_some());
        assert!(!ctrl.is_configured());
        assert!(!modal.backspace());
        assert!(modal.feedback.is_none() && modal.error_started_at.is_none());
        modal.record_entry_error(PinFeedback::WrongAttempts { remaining: 1 });
        let wrong = modal.display_feedback(color, color, color).unwrap().0;
        assert_eq!(wrong, t!("Incorrect PIN. {n} attempts remaining.", n = 1));
        assert_ne!(wrong, t!("The PINs do not match. Start again."));
        let now = modal.error_started_at.unwrap();
        assert_eq!(modal.error_animation(now, true), None);
        assert_eq!(modal.error_animation(now, false), Some(0.0));
        assert!(modal.push_digit(1, &ctrl, 11));
        assert!(modal.feedback.is_none() && modal.error_started_at.is_none());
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
        // Default-Cancel focus prevents accidental confirmation when removing PIN.
        assert_eq!(modal.focused_cell(), KeypadCell::Cancel);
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

    #[test]
    fn quick_pin_mode_toggle_and_button_sequence_entry() {
        let mut ctrl = PinLockController::unconfigured();
        let mut modal = PinLockModal::open(PinModalPurpose::ConfigureNew, 1_000);
        assert_eq!(modal.input_mode(), PinInputMode::Numeric);

        // Navigate up from top keypad row to SwitchMode and press A to enter Quick-PIN mode.
        let (out, _) = modal.apply_press(Press::Move(Dir::Up), &mut ctrl, 1_000);
        assert_eq!(out, PinModalOutcome::Pending);
        assert_eq!(modal.focused_cell(), KeypadCell::SwitchMode);
        let (out, _) = modal.apply_press(Press::A, &mut ctrl, 1_000);
        assert_eq!(out, PinModalOutcome::Pending);
        assert_eq!(modal.input_mode(), PinInputMode::QuickPin);

        // Select toggles back to Numeric and again to QuickPin.
        let _ = modal.apply_press(Press::Select, &mut ctrl, 1_000);
        assert_eq!(modal.input_mode(), PinInputMode::Numeric);
        let _ = modal.apply_press(Press::Select, &mut ctrl, 1_000);
        assert_eq!(modal.input_mode(), PinInputMode::QuickPin);

        // Enter 4-button Quick-PIN sequence: LB, A, X, RT, then Start to advance.
        for p in [Press::Lb, Press::A, Press::X, Press::Rt] {
            let (outcome, _) = modal.apply_press(p, &mut ctrl, 1_001);
            assert_eq!(outcome, PinModalOutcome::Pending);
        }
        assert_eq!(modal.entered_len(), 4);
        let (outcome, _) = modal.apply_press(Press::Start, &mut ctrl, 1_001);
        assert_eq!(outcome, PinModalOutcome::Pending);
        assert!(matches!(modal.stage, ConfigureStage::ConfirmSecond { .. }));

        // Confirm with the exact same Quick-PIN button sequence (testing L3 backspace too).
        let _ = modal.apply_press(Press::Lb, &mut ctrl, 1_002);
        let _ = modal.apply_press(Press::Y, &mut ctrl, 1_002); // mistake
        let (back_out, _) = modal.apply_press(Press::L3, &mut ctrl, 1_002); // backspace
        assert_eq!(back_out, PinModalOutcome::Pending);
        assert_eq!(modal.entered_len(), 1);
        for p in [Press::A, Press::X, Press::Rt] {
            let _ = modal.apply_press(p, &mut ctrl, 1_002);
        }
        let (outcome, _) = modal.apply_press(Press::Start, &mut ctrl, 1_002);
        assert_eq!(outcome, PinModalOutcome::Configured);
        assert!(ctrl.is_configured());
        assert_eq!(
            modal.status_notice(),
            Some(t!("PIN saved securely on this device"))
        );

        // Lock and unlock using the configured Quick-PIN sequence.
        ctrl.lock();
        assert_eq!(ctrl.state(), PinLockState::Locked);
        let mut unlock = PinLockModal::open(PinModalPurpose::Unlock, 1_010);
        unlock.set_input_mode(PinInputMode::QuickPin);
        for p in [Press::Lb, Press::A, Press::X, Press::Rt] {
            let (o, _) = unlock.apply_press(p, &mut ctrl, 1_010);
            assert_eq!(o, PinModalOutcome::Pending);
        }
        let (outcome, _) = unlock.apply_press(Press::Start, &mut ctrl, 1_010);
        assert_eq!(outcome, PinModalOutcome::Unlocked);
        assert_eq!(ctrl.state(), PinLockState::Unlocked);

        // R3 cancels cleanly in Quick-PIN mode.
        let mut cancel_modal = PinLockModal::open(PinModalPurpose::Unlock, 1_020);
        cancel_modal.set_input_mode(PinInputMode::QuickPin);
        let _ = cancel_modal.apply_press(Press::B, &mut ctrl, 1_020);
        let (cancelled, _) = cancel_modal.apply_press(Press::R3, &mut ctrl, 1_020);
        assert_eq!(cancelled, PinModalOutcome::Cancelled);
        assert_eq!(cancel_modal.entered_len(), 0);
    }

    #[test]
    fn unwritable_pin_path_reports_session_only_and_preserves_verification() {
        let dir = tempfile::tempdir().unwrap();
        let blocker = dir.path().join("not-a-directory");
        std::fs::write(&blocker, b"unchanged").unwrap();
        let path = blocker.join("family_pin.json");
        let warning = t!("Settings applied for this session, but failed to save to disk.");
        let mut ctrl = PinLockController::unconfigured();
        let mut setup = PinLockModal::open(PinModalPurpose::ConfigureNew, 100);
        assert!(setup.persist_controller(&ctrl).is_none());
        assert_ne!(setup.display_feedback(Color32::RED, Color32::WHITE, Color32::WHITE)
            .unwrap().0, t!("PIN saved securely on this device"));
        setup.set_persist_path(path.clone());

        let enter = |modal: &mut PinLockModal, ctrl: &mut PinLockController, key: u8, now| {
            for _ in 0..MIN_PIN_LEN { assert!(modal.push_digit(key, ctrl, now)); }
            modal.submit(ctrl, now)
        };
        assert_eq!(enter(&mut setup, &mut ctrl, 1, 100), PinModalOutcome::Pending);
        assert_eq!(enter(&mut setup, &mut ctrl, 1, 101), PinModalOutcome::Configured);
        assert!(ctrl.is_configured());
        assert_eq!(setup.status_notice(), Some(warning));
        assert_eq!(setup.entered_len(), 0);

        ctrl.lock();
        let mut remove = PinLockModal::open(PinModalPurpose::VerifyToDisable, 102);
        remove.set_persist_path(path.clone());
        assert_eq!(enter(&mut remove, &mut ctrl, 2, 102), PinModalOutcome::Pending);
        assert!(ctrl.is_configured());
        assert_eq!(ctrl.failed_attempts(), 1);
        let mut pending = None;
        remove.queue_disabled_notice(PinModalOutcome::Pending, &mut pending);
        assert!(pending.is_none());

        let outcome = enter(&mut remove, &mut ctrl, 1, 103);
        assert_eq!(outcome, PinModalOutcome::Pending);
        assert!(ctrl.is_configured());
        assert_eq!(ctrl.state(), PinLockState::Locked);
        assert_eq!(remove.entered_len(), 0);
        assert_eq!(remove.status_notice(), Some(PinLockModal::retained_notice()));
        remove.queue_disabled_notice(outcome, &mut pending);
        assert!(pending.is_none());
        let mut unlock = PinLockModal::open(PinModalPurpose::Unlock, 104);
        unlock.set_persist_path(path);
        assert_eq!(enter(&mut unlock, &mut ctrl, 1, 104), PinModalOutcome::Pending);
        assert!(ctrl.is_configured());
        assert_eq!(ctrl.state(), PinLockState::Locked);
        assert_eq!(unlock.entered_len(), 0);
        assert_eq!(unlock.status_notice(), Some(PinLockModal::retained_notice()));
        assert!(!ctrl.can_access_surface(crate::bigpicture::system::family_pin::RestrictedSurface::Settings));
        // A modal must also refuse to rotate a pre-existing PIN after a
        // session relock; it must not treat either typing or failed I/O as an unlock.
        let mut rotation = PinLockModal::open(PinModalPurpose::ConfigureNew, 105);
        assert_eq!(enter(&mut rotation, &mut ctrl, 3, 105), PinModalOutcome::Cancelled);
        assert_eq!(ctrl.state(), PinLockState::Locked);
        assert!(ctrl.is_configured());
        assert_eq!(std::fs::read(blocker).unwrap(), b"unchanged");
    }

    #[test]
    fn pin_modal_persists_configure_disable_and_lockout_to_disk() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("aurora").join("family_pin.json");

        // 1. ConfigureNew auto-persists salted hash to disk.
        let mut ctrl = PinLockController::unconfigured();
        let mut cfg_modal = PinLockModal::open(PinModalPurpose::ConfigureNew, 2_000);
        cfg_modal.set_persist_path(path.clone());
        for d in [1, 3, 5, 7] {
            assert!(cfg_modal.push_digit(d, &ctrl, 2_000));
        }
        assert_eq!(cfg_modal.submit(&mut ctrl, 2_000), PinModalOutcome::Pending);
        for d in [1, 3, 5, 7] {
            assert!(cfg_modal.push_digit(d, &ctrl, 2_001));
        }
        assert_eq!(cfg_modal.submit(&mut ctrl, 2_001), PinModalOutcome::Configured);
        assert!(path.is_file());

        let mut reloaded = PinLockController::load_from_path(&path, 2_002);
        assert!(reloaded.is_configured());
        assert_eq!(reloaded.state(), PinLockState::Locked);

        // 2. Three failed unlock attempts auto-persist exponential cooldown lockout.
        let mut unlock_modal = PinLockModal::open(PinModalPurpose::Unlock, 2_002);
        unlock_modal.set_persist_path(path.clone());
        for attempt_t in [2_002u64, 2_003, 2_004] {
            for d in [0, 0, 0, 0] {
                assert!(unlock_modal.push_digit(d, &reloaded, attempt_t));
            }
            assert_eq!(
                unlock_modal.submit(&mut reloaded, attempt_t),
                PinModalOutcome::Pending
            );
        }
        assert!(matches!(reloaded.state(), PinLockState::CooldownUntil(2_009)));
        let after_lockout = PinLockController::load_from_path(&path, 2_005);
        assert_eq!(after_lockout.failed_attempts(), 3);
        assert_eq!(after_lockout.state(), PinLockState::CooldownUntil(2_009));

        // 3. VerifyToDisable after cooldown auto-persists cleared PIN.
        let mut disable_modal = PinLockModal::open(PinModalPurpose::VerifyToDisable, 2_010);
        disable_modal.set_persist_path(path.clone());
        for d in [1, 3, 5, 7] {
            assert!(disable_modal.push_digit(d, &reloaded, 2_010));
        }
        assert_eq!(
            disable_modal.submit(&mut reloaded, 2_010),
            PinModalOutcome::Disabled
        );
        let after_disable = PinLockController::load_from_path(&path, 2_011);
        assert!(!after_disable.is_configured());
        assert_eq!(after_disable.state(), PinLockState::Unlocked);
    }
    // Gate-only fixture: append inside pin_modal.rs::tests in the isolated candidate.
    // Does not call submit, persistence, real device input, or a credential store.

    #[test]
    fn steam_pin_setup_omits_premature_saved_feedback() {
        let mut modal = PinLockModal::open(PinModalPurpose::ConfigureNew, 100);
        let warning = Color32::RED;
        let body = Color32::WHITE;
        assert!(modal.display_feedback(warning, body, body).is_some(), "legacy skin unchanged");
        assert!(modal.display_steam_feedback(warning, body, body).is_none());
        modal.feedback = Some(PinFeedback::ConfirmStepPrompt);
        assert!(modal.display_steam_feedback(warning, body, body).is_none());
        modal.feedback = Some(PinFeedback::ConfirmMismatch);
        assert_eq!(modal.display_steam_feedback(warning, body, body).map(|(_, color)| color), Some(warning));
    }

    fn w21_pin_key_event(key: egui::Key, pressed: bool) -> egui::Event {
        egui::Event::Key {
            key,
            physical_key: Some(key),
            pressed,
            repeat: false,
            modifiers: egui::Modifiers::NONE,
        }
    }

    #[test]
    fn w21_pin_clear_claims_mixed_inputs_in_both_orders_modes_and_steps() {
        for mode in [PinInputMode::Numeric, PinInputMode::QuickPin] {
            let key = match mode {
                PinInputMode::Numeric => PinInputKey::Digit(2),
                PinInputMode::QuickPin => PinInputKey::X,
            };
            for second_step in [false, true] {
                // The first, second, and current values are anonymous in-memory fixtures.
                let first = vec![key; MIN_PIN_LEN];
                for (footer, delete) in [(true, false), (false, true), (true, true)] {
                    for reversed in [false, true] {
                        let mut ctrl = PinLockController::unconfigured();
                        let mut modal = PinLockModal::open(PinModalPurpose::ConfigureNew, 1);
                        modal.set_input_mode(mode);
                        modal.focus = KeypadCell::Confirm;
                        modal.digits = vec![key; MIN_PIN_LEN];
                        if second_step {
                            modal.stage = ConfigureStage::ConfirmSecond { first_digits: first.clone() };
                            modal.feedback = Some(PinFeedback::ConfirmStepPrompt);
                        }
                        let mut events = vec![
                            w21_pin_key_event(egui::Key::Num3, true),
                            w21_pin_key_event(egui::Key::Tab, true),
                        ];
                        if delete {
                            events.push(w21_pin_key_event(egui::Key::Delete, true));
                        }
                        let mut pad = [Press::A, Press::Y, Press::Start, Press::Select];
                        if reversed {
                            pad.reverse();
                            events.reverse();
                        }
                        assert!(matches!(
                            modal.apply_batch_clear(2, pin_clear_requested(true, footer, &events), true, 0, false),
                            Some(Cue::Back)
                        ));
                        if modal.clear_batch.accepts_input(2, true) {
                            for press in pad {
                                modal.apply_presented_press(press, true, &mut ctrl, 1);
                            }
                            modal.push_digit(3, &ctrl, 1);
                        }
                        assert_eq!(modal.entered_len(), 0);
                        assert_eq!(modal.pin_layout(), (mode, second_step));
                        assert_eq!(modal.focused_cell(), KeypadCell::Confirm);
                        if second_step {
                            assert!(matches!(&modal.stage, ConfigureStage::ConfirmSecond { first_digits } if first_digits == &first));
                            assert!(matches!(modal.feedback, Some(PinFeedback::ConfirmStepPrompt)));
                        }
                        assert!(!ctrl.is_configured());
                        assert_eq!(ctrl.remaining_cooldown_secs(1), 0);
                        assert_eq!(modal.status_notice(), None);
                        assert!(modal.apply_batch_clear(2, true, true, 0, false).is_none());
                        assert!(!modal.clear_batch.accepts_input(2, true));
                        assert!(modal.clear_batch.accepts_input(3, true));
                        modal.focus = KeypadCell::Digit(1);
                        modal.apply_presented_press(Press::A, true, &mut ctrl, 2);
                        assert_eq!(modal.entered_len(), 1);
                    }
                }
            }
        }
    }

    #[test]
    fn w21_pin_clear_physical_cancel_wins_without_claiming_clear() {
        let events = [w21_pin_key_event(egui::Key::Delete, true)];
        for (presses, escape) in [
            ([(Press::A, false), (Press::B, false)], false),
            ([(Press::B, false), (Press::A, false)], false),
            ([(Press::A, false), (Press::Y, false)], true),
        ] {
            let ctrl = PinLockController::unconfigured();
            let mut modal = PinLockModal::open(PinModalPurpose::ConfigureNew, 1);
            modal.stage = ConfigureStage::ConfirmSecond { first_digits: vec![PinInputKey::A; MIN_PIN_LEN] };
            modal.digits = vec![PinInputKey::A; MIN_PIN_LEN];
            assert!(pin_clear_requested(true, true, &events));
            assert!(pin_cancel_pressed(modal.input_mode, &presses, escape));
            assert_eq!(modal.handle_back(), PinModalOutcome::Cancelled);
            assert!(!modal.clear_batch.claimed(2));
            assert!(matches!(&modal.stage, ConfigureStage::EnterFirst));
            assert_eq!(modal.entered_len(), 0);
            assert!(!ctrl.is_configured());
        }
    }

    #[test]
    fn w21_pin_clear_does_not_spend_a_verification_attempt() {
        for purpose in [PinModalPurpose::Unlock, PinModalPurpose::VerifyToDisable] {
            let mut ctrl = configured_controller("4242"); // Anonymous test controller only.
            ctrl.lock();
            let state = ctrl.state();
            let failed_attempts = ctrl.failed_attempts();
            let mut modal = PinLockModal::open(purpose, 1);
            modal.focus = KeypadCell::Confirm;
            modal.digits = vec![PinInputKey::Digit(7); MIN_PIN_LEN];
            let events = [w21_pin_key_event(egui::Key::Delete, true)];
            assert!(matches!(
                modal.apply_batch_clear(2, pin_clear_requested(true, false, &events), true, 0, false),
                Some(Cue::Back)
            ));
            if modal.clear_batch.accepts_input(2, true) {
                modal.apply_presented_press(Press::A, true, &mut ctrl, 1);
            }
            assert_eq!(modal.entered_len(), 0);
            assert_eq!(ctrl.failed_attempts(), failed_attempts);
            assert_eq!(ctrl.state(), state);
            assert!(ctrl.is_configured());
            assert_eq!(modal.status_notice(), None);
        }
    }

    #[test]
    fn w21_pin_clear_discards_hidden_stale_and_cooling_batches() {
        let events = [w21_pin_key_event(egui::Key::Delete, true)];
        let mut modal = PinLockModal::open(PinModalPurpose::Unlock, 1);
        modal.digits = vec![PinInputKey::Digit(2); MIN_PIN_LEN];
        // First frame, repeated pass, hidden and wrong/focus-lost viewport
        // cannot authorize an event; old presentation and cooldown cannot clear.
        for (frame, armed, ready, cooling) in [(1, false, true, 0), (2, true, false, 0), (3, true, true, 4)] {
            assert!(modal.apply_batch_clear(frame, pin_clear_requested(armed, true, &events), ready, cooling, false).is_none());
            assert_eq!(modal.entered_len(), MIN_PIN_LEN);
            assert!(!modal.clear_batch.accepts_input(frame, armed));
            if armed {
                assert!(modal.apply_batch_clear(frame, true, true, 0, false).is_none());
                assert_eq!(modal.entered_len(), MIN_PIN_LEN);
            }
        }
        assert!(modal.apply_batch_clear(4, pin_clear_requested(true, false, &[]), true, 0, false).is_none());
        assert_eq!(modal.entered_len(), MIN_PIN_LEN);
        assert!(matches!(modal.apply_batch_clear(5, true, true, 0, false), Some(Cue::Back)));
        assert_eq!(modal.entered_len(), 0);
    }

    #[test]
    fn w21_pin_clear_drops_held_pointer_through_release_and_ignores_release_keys() {
        let mut guard = PinClearBatch::default();
        assert!(guard.claim(20, true));
        assert!(guard.blocks_pointer(20, true));
        assert!(guard.blocks_pointer(21, true));
        assert!(guard.blocks_pointer(22, false));
        assert!(guard.blocks_pointer(22, false), "same-frame repaint cannot replay release");
        assert!(!guard.blocks_pointer(23, false));
        assert!(guard.accepts_input(21, true), "new key/pad inputs need not wait for old pointer");
        let old_delete = w21_pin_key_event(egui::Key::Delete, false);
        let mut repeat = w21_pin_key_event(egui::Key::Delete, true);
        if let egui::Event::Key { repeat: held_repeat, .. } = &mut repeat {
            *held_repeat = true;
        }
        let mut remapped = w21_pin_key_event(egui::Key::Delete, true);
        if let egui::Event::Key { physical_key, .. } = &mut remapped {
            *physical_key = Some(egui::Key::Enter);
        }
        let mut modified = w21_pin_key_event(egui::Key::Delete, true);
        if let egui::Event::Key { modifiers, .. } = &mut modified {
            modifiers.ctrl = true;
        }
        assert!(!pin_clear_requested(true, false, &[old_delete, repeat, remapped, modified]));
        assert!(pin_clear_requested(true, false, &[w21_pin_key_event(egui::Key::Delete, true)]));
    }

    #[test]
    fn w120_pin_unreviewed_pad_drops_entry_and_submission_but_keeps_erase_and_cancel() {
        let mut ctrl = PinLockController::unconfigured();
        for mode in [PinInputMode::Numeric, PinInputMode::QuickPin] {
            let mut modal = PinLockModal::open(PinModalPurpose::ConfigureNew, 1);
            modal.input_mode = mode;
            modal.focus = KeypadCell::Digit(1);
            for _ in 0..4 { modal.apply_presented_press(Press::A, true, &mut ctrl, 1); }
            assert_eq!(modal.entered_len(), 4);
            modal.focus = KeypadCell::Confirm;
            for press in [Press::A, Press::Y, Press::Start, Press::Move(Dir::Right), Press::Select] {
                let (result, cue) = modal.apply_presented_press(press, false, &mut ctrl, 1);
                assert_eq!(result, PinModalOutcome::Pending);
                assert!(cue.is_none());
                assert_eq!(modal.entered_len(), 4);
                assert_eq!(modal.pin_layout(), (mode, false));
            }
            let erase = if mode == PinInputMode::Numeric { Press::X } else { Press::L3 };
            modal.apply_presented_press(erase, false, &mut ctrl, 1);
            assert_eq!(modal.entered_len(), 3);
            assert_eq!(modal.apply_presented_press(Press::B, false, &mut ctrl, 1).0, PinModalOutcome::Cancelled);
            assert_eq!(modal.entered_len(), 0);
        }
    }

    #[test]
    fn w36_pin_keyboard_edits_keep_fresh_edges_in_order_and_drop_repeat() {
        let ctrl = PinLockController::unconfigured();
        let mut modal = PinLockModal::open(PinModalPurpose::ConfigureNew, 1);
        for n in [1, 2, 3] {
            assert!(modal.push_digit(n, &ctrl, 1));
        }
        let mut held = w21_pin_key_event(egui::Key::Backspace, true);
        if let egui::Event::Key { repeat, .. } = &mut held {
            *repeat = true;
        }
        let events = [
            w21_pin_key_event(egui::Key::Backspace, true),
            w21_pin_key_event(egui::Key::Backspace, false),
            w21_pin_key_event(egui::Key::Num8, true),
            w21_pin_key_event(egui::Key::Backspace, true),
            held,
            w21_pin_key_event(egui::Key::Backspace, false),
            w21_pin_key_event(egui::Key::Backspace, true),
            w21_pin_key_event(egui::Key::Num9, true),
        ];
        assert_eq!(modal.apply_keyboard_edits(&events, true, &ctrl, 1).len(), 5);
        assert!(modal.digits == [PinInputKey::Digit(1), PinInputKey::Digit(9)]);
        modal.apply_keyboard_edits(
            &[w21_pin_key_event(egui::Key::Tab, true), w21_pin_key_event(egui::Key::Num4, true)],
            true, &ctrl, 1,
        );
        assert_eq!(modal.input_mode(), PinInputMode::QuickPin);
        assert_eq!(modal.entered_len(), 2, "no entry on the pre-switch layout");
        modal.apply_keyboard_edits(
            &[w21_pin_key_event(egui::Key::Num6, true), w21_pin_key_event(egui::Key::Backspace, true)],
            false, &ctrl, 1,
        );
        assert_eq!(modal.entered_len(), 1, "unreviewed input can only erase");
    }

    #[test]
    fn w52_pin_foreign_text_retires_mixed_input_until_neutral_without_spending_attempts() {
        let ctrl = PinLockController::unconfigured();
        let mut modal = PinLockModal::open(PinModalPurpose::ConfigureNew, 1);
        assert!(modal.push_digit(2, &ctrl, 1)); // anonymous single-token fixture
        let mut held_escape = w21_pin_key_event(egui::Key::Escape, true);
        if let egui::Event::Key { repeat, .. } = &mut held_escape {
            *repeat = true;
        }
        let raw = [
            held_escape,
            egui::Event::Ime(egui::ImeEvent::Commit("synthetic text".into())),
            w21_pin_key_event(egui::Key::Num3, true),
        ];
        let keyboard = PinKeyboardFrame::from_events(&raw);
        assert!(!keyboard.fresh_escape && keyboard.foreign_text);
        assert!(PinKeyboardFrame::from_events(&[egui::Event::Paste("fixture".into())]).foreign_text);
        assert!(PinKeyboardFrame::from_events(&[w21_pin_key_event(egui::Key::Escape, true)]).fresh_escape);
        assert!(!PinKeyboardFrame::from_events(&[
            w21_pin_key_event(egui::Key::Num3, true), egui::Event::Text("3".into()),
        ]).foreign_text);

        let attempts = ctrl.failed_attempts();
        modal.pending_presses.push((Press::A, false));
        assert!(modal.fence_foreign_text_batch(20, true, keyboard.foreign_text, true));
        assert!(modal.pending_presses.is_empty() && modal.clear_batch.claimed(20));
        assert_eq!(modal.entered_len(), 1);
        assert_eq!(ctrl.failed_attempts(), attempts);
        assert!(modal.clear_batch.blocks_pointer(21, false)); // stale pointer release
        assert_eq!(modal.mandatory_frame_armed(21, true, false), (false, false));
        assert_eq!(modal.mandatory_frame_armed(22, true, true), (false, true));
        assert_eq!(modal.mandatory_frame_armed(22, true, true), (false, false));
        assert_eq!(modal.mandatory_frame_armed(23, true, true), (true, false));
        assert_eq!(modal.handle_back(), PinModalOutcome::Cancelled);
        assert_eq!(modal.entered_len(), 0);
    }

    #[test]
    fn w36_pin_focus_never_lands_on_disabled_confirmation_and_cooldown_keeps_back() {
        let ctrl = PinLockController::unconfigured();
        let mut modal = PinLockModal::open(PinModalPurpose::Unlock, 1);
        modal.focus = KeypadCell::Confirm;
        modal.keep_focus_visible(false);
        assert_eq!(modal.focus, KeypadCell::Digit(1));
        modal.focus = KeypadCell::Backspace;
        modal.keep_focus_visible(false);
        assert_eq!(modal.focus, KeypadCell::Digit(1));
        for _ in 0..MIN_PIN_LEN {
            assert!(modal.push_digit(1, &ctrl, 1));
        }
        modal.focus = KeypadCell::Confirm;
        assert!(modal.backspace());
        modal.keep_focus_visible(false);
        assert_ne!(modal.focus, KeypadCell::Confirm);
        modal.keep_focus_visible(true);
        assert_eq!(modal.focus, KeypadCell::Cancel);
        let mode = modal.focus.move_to_focusable(Dir::Up, 0, true);
        assert_eq!(mode, KeypadCell::SwitchMode);
        assert_eq!(mode.move_to_focusable(Dir::Down, 0, true), KeypadCell::Cancel);
        modal.keep_focus_visible(false);
        assert_eq!(modal.focus, KeypadCell::Cancel, "expiry does not move focus to an affirmative action");
    }

    #[test]
    fn m27v_native_quick_pin_focus_is_visible_after_failure_and_recovery() {
        let mut ctrl = configured_controller("1234"); // synthetic; test modal never persists
        let mut modal = PinLockModal::open(PinModalPurpose::VerifyToDisable, 100);
        modal.toggle_input_mode();
        assert!(modal.native_focus_visible(KeypadCell::SwitchMode, false));

        for now in 100..103 {
            for _ in 0..MAX_PIN_LEN {
                assert!(modal.push_key(PinInputKey::A, &ctrl, now));
            }
            assert!(modal.native_focus_visible(KeypadCell::Confirm, false));
            assert_eq!(modal.submit(&mut ctrl, now), PinModalOutcome::Pending);
            modal.fence_entry_after_action(now, false);
            assert_eq!(modal.entered_len(), 0);
            assert!(modal.native_focus_visible(KeypadCell::Cancel, modal.is_in_cooldown(&ctrl, now)));
            assert!(!modal.native_focus_visible(KeypadCell::Confirm, true));
        }

        let remaining = ctrl.remaining_cooldown_secs(103);
        assert!(remaining > 0);
        assert!(!modal.push_key(PinInputKey::A, &ctrl, 103));
        assert_eq!(modal.back_batch(103, false), PinModalOutcome::Cancelled);
        assert_eq!(ctrl.remaining_cooldown_secs(103), remaining);
        assert_eq!(ctrl.failed_attempts(), 3);

        let mut reopened = PinLockModal::open(PinModalPurpose::VerifyToDisable, 104);
        reopened.toggle_input_mode();
        reopened.fence_entry_after_action(104, false);
        assert_eq!(reopened.entered_len(), 0);
        assert!(reopened.native_focus_visible(KeypadCell::Cancel, true));
        assert!(!reopened.native_focus_visible(KeypadCell::Backspace, true));

        // A compact 150% card keeps the same Quick-PIN utility target visible.
        let viewport = Rect::from_min_size(pos2(0.0, 0.0), vec2(310.0, 390.0));
        let (screen, footer) = pin_host_layout(viewport, 1.5, None);
        let layout = native_pin_layout(screen, 1.5, PinInputMode::QuickPin).unwrap();
        let compact = layout.compact.expect("short 150% card should reflow");
        let confirm = compact.confirm(layout.card);
        let right = Rect::from_min_max(
            pos2(layout.inner.center().x + layout.gap * 0.5, confirm.top() - layout.gap - compact.cell_h),
            pos2(layout.inner.right(), confirm.top() - layout.gap),
        );
        assert!(screen.contains_rect(right) && right.width() >= 34.0 && right.height() >= 34.0);
        assert!(!right.intersect(confirm).is_positive() && !right.intersect(footer).is_positive());

        // Move through the same visible recovery keys without reusing the draft
        // after the release fence and expiry.
        let retry_at = 103 + remaining;
        assert!(!reopened.is_in_cooldown(&ctrl, retry_at));
        reopened.toggle_input_mode();
        reopened.focus = KeypadCell::Cancel;
        assert!(reopened.native_focus_visible(KeypadCell::Cancel, false));
        assert_eq!(reopened.apply_press(Press::Move(Dir::Up), &mut ctrl, retry_at).0, PinModalOutcome::Pending);
        assert!(reopened.native_focus_visible(KeypadCell::Digit(9), false));
        assert_eq!(reopened.entered_len(), 0);
    }

    #[test]
    fn w36_pin_return_focus_is_limited_to_same_signed_visit_and_existing_row() {
        let origin = PinReturnOrigin {
            session: PinSessionScope::new(Some(7), 2),
            family: Some(PinFamilyView { family_id: Some(13), role: model::FamilyRole::Adult }),
            visit: 4,
            viewport: egui::ViewportId::ROOT,
            focus: Some(Id::new("synthetic-origin")),
        };
        assert!(origin.still_covers(origin));
        for other in [
            PinReturnOrigin { session: None, ..origin },
            PinReturnOrigin { session: PinSessionScope::new(Some(7), 3), ..origin },
            PinReturnOrigin { session: PinSessionScope::new(Some(8), 2), ..origin },
            PinReturnOrigin {
                family: Some(PinFamilyView { family_id: Some(14), role: model::FamilyRole::Child }),
                ..origin
            },
            PinReturnOrigin { visit: 5, ..origin },
            PinReturnOrigin { viewport: egui::ViewportId::from_hash_of("synthetic-secondary"), ..origin },
            PinReturnOrigin { focus: None, ..origin },
            PinReturnOrigin { focus: Some(Id::new("unrelated-row")), ..origin },
        ] {
            assert!(!origin.still_covers(other));
        }
    }

    #[test]
    fn w47_pin_discarded_controller_batch_is_not_a_neutral_open_or_resume_frame() {
        for purpose in [PinModalPurpose::Unlock, PinModalPurpose::ConfigureNew, PinModalPurpose::VerifyToDisable] {
            let mut modal = PinLockModal::open(purpose, 0);
            modal.feed_presses(&[(Press::A, false)], 10);
            assert!(modal.pending_presses.is_empty());
            assert!(!modal.entry_neutral(10, true));
            modal.feed_presses(&[(Press::B, false)], 11);
            assert!(modal.pending_presses.is_empty());
            assert_eq!(modal.mandatory_frame_armed(11, true, modal.entry_neutral(11, true)), (false, false));
            assert!(!modal.entry_neutral(12, false));
            assert_eq!(modal.mandatory_frame_armed(12, true, modal.entry_neutral(12, true)), (false, true));
            modal.feed_presses(&[(Press::A, false)], 12);
            assert!(modal.pending_presses.is_empty());
            modal.feed_presses(&[(Press::A, false)], 13);
            assert_eq!(modal.pending_presses, vec![(Press::A, false)]);
            modal.retire_entry();
            assert!(!modal.entry_neutral(13, true));
            modal.feed_presses(&[(Press::A, false)], 14);
            assert!(modal.pending_presses.is_empty());
            assert_eq!(modal.mandatory_frame_armed(14, true, modal.entry_neutral(14, true)), (false, false));
            assert_eq!(modal.mandatory_frame_armed(15, true, modal.entry_neutral(15, true)), (false, true));
        }
    }

    #[test]
    fn w41_pin_blur_erases_both_configuration_steps_and_rearms_only_after_neutral() {
        let mut modal = PinLockModal::open(PinModalPurpose::ConfigureNew, 1);
        assert!(!modal.observe_entry_visibility(10, true));
        modal.stage = ConfigureStage::ConfirmSecond { first_digits: vec![PinInputKey::Digit(1)] };
        modal.digits.push(PinInputKey::Digit(2));
        modal.feed_presses(&[(Press::A, false)], 11);
        assert!(modal.observe_entry_visibility(11, false));
        assert!(modal.digits.is_empty() && matches!(modal.stage, ConfigureStage::EnterFirst));
        assert!(modal.pending_presses.is_empty());
        modal.feed_presses(&[(Press::A, false)], 12);
        assert!(modal.pending_presses.is_empty());
        assert!(!modal.observe_entry_visibility(12, true));
        assert_eq!(modal.mandatory_frame_armed(12, true, false), (false, false));
        assert_eq!(modal.mandatory_frame_armed(13, true, true), (false, true));
        assert_eq!(modal.mandatory_frame_armed(13, true, true), (false, false));
        assert_eq!(modal.mandatory_frame_armed(14, true, false), (true, false));
        modal.digits.push(PinInputKey::Digit(3));
        assert!(!modal.observe_entry_visibility(12, true)); // duplicate pass
        assert!(modal.observe_entry_visibility(14, true)); // skipped presentation
        assert!(modal.digits.is_empty());
    }

    #[test]
    fn w53_pin_controller_count_boundary_clears_both_drafts_and_fences_recovery() {
        let mut modal = PinLockModal::open(PinModalPurpose::ConfigureNew, 1);
        assert!(!modal.observe_controller_count(1));
        modal.stage = ConfigureStage::ConfirmSecond {
            first_digits: vec![PinInputKey::Digit(1); MIN_PIN_LEN],
        };
        modal.digits.push(PinInputKey::Digit(2));
        modal.focus = KeypadCell::Confirm;
        modal.feed_presses(&[], 10);
        assert_eq!(modal.mandatory_frame_armed(11, true, true), (false, true));
        modal.feed_presses(&[(Press::A, false)], 12);
        assert!(!modal.pending_presses.is_empty());
        assert!(modal.observe_controller_count(0));
        assert!(modal.stage == ConfigureStage::EnterFirst && modal.digits.is_empty());
        assert_eq!(modal.focus, KeypadCell::Digit(1));
        assert!(modal.pending_presses.is_empty());
        assert!(modal.observe_controller_count(1));
        assert!(!modal.observe_controller_count(1));
        modal.feed_presses(&[(Press::A, false)], 13);
        assert!(modal.pending_presses.is_empty());
        assert!(!modal.entry_neutral(13, true));
        assert_eq!(modal.mandatory_frame_armed(13, true, false), (false, false));
        assert_eq!(modal.mandatory_frame_armed(14, true, true), (false, true));
        assert_eq!(modal.mandatory_frame_armed(14, true, true), (false, false));
        assert_eq!(modal.mandatory_frame_armed(15, true, false), (true, false));
    }

    #[test]
    fn w53_pin_host_disconnect_reconnect_in_one_batch_retires_draft() {
        use super::super::BigPicture;
        let mut bp = BigPicture::default();
        bp.active = true;
        bp.pads = 1;
        bp.pin_session_scope = PinSessionScope::new(Some(17), 3);
        bp.pin_controller = Some(PinLockController::unconfigured());
        bp.open_pin_modal(PinModalPurpose::ConfigureNew, 100);
        {
            let modal = bp.pin_modal.as_mut().unwrap();
            assert!(!modal.observe_controller_count(1));
            modal.stage = ConfigureStage::ConfirmSecond {
                first_digits: vec![PinInputKey::Digit(4); MIN_PIN_LEN],
            };
            modal.digits.push(PinInputKey::Digit(5));
            modal.focus = KeypadCell::Confirm;
        }
        // Same host batch: two observed topology receipts restore the
        // original numeric count before ROOT can paint.
        bp.queued.push(Press::A);
        bp.controllers_connected(0);
        assert!(bp.queued.is_empty());
        bp.queued.push(Press::Y);
        bp.controllers_connected(1);
        assert!(bp.queued.is_empty() && bp.pin_input_boundary);
        let modal = bp.pin_modal.as_mut().unwrap();
        assert!(modal.digits.is_empty() && modal.stage == ConfigureStage::EnterFirst);
        assert_eq!(modal.focus, KeypadCell::Digit(1));
        assert!(!modal.observe_controller_count(1));
        modal.feed_presses(&[(Press::A, false)], 11);
        assert!(modal.pending_presses.is_empty());
        assert!(!modal.entry_neutral(11, true));
        assert_eq!(modal.mandatory_frame_armed(11, true, false), (false, false));
        assert_eq!(modal.mandatory_frame_armed(12, true, true), (false, true));
        assert_eq!(modal.mandatory_frame_armed(13, true, false), (true, false));
        modal.digits.push(PinInputKey::Digit(7));

        // The input-boundary drain used to keep only the last count. Exercise
        // its actual ordered receipt channel without connecting any device.
        let (tx, rx) = std::sync::mpsc::channel();
        bp.pad = Some(rx);
        assert!(tx.send(super::super::input::PadEvent::Connected(0)).is_ok());
        assert!(tx.send(super::super::input::PadEvent::Press(Press::A)).is_ok());
        assert!(tx.send(super::super::input::PadEvent::Connected(1)).is_ok());
        bp.drain_pad_connection_receipts();
        assert_eq!(bp.pads, 1);
        assert!(bp.pin_modal.as_ref().unwrap().digits.is_empty());
        assert!(bp.pin_modal.as_ref().unwrap().mandatory_input_fenced);
        assert!(!bp.pin_controller.as_ref().unwrap().is_configured());
    }

    #[test]
    fn w53_pin_controller_boundary_never_retires_cooldown_or_lock() {
        let mut ctrl = configured_controller("1234"); // synthetic fixture, never persisted
        let mut modal = PinLockModal::open(PinModalPurpose::Unlock, 100);
        assert!(!modal.observe_controller_count(2));
        for now in 100..103 {
            for _ in 0..MIN_PIN_LEN {
                assert!(modal.push_digit(9, &ctrl, now));
            }
            assert_eq!(modal.submit(&mut ctrl, now), PinModalOutcome::Pending);
        }
        let remaining = ctrl.remaining_cooldown_secs(103);
        let attempts = ctrl.failed_attempts();
        let locked = ctrl.state();
        assert!(remaining > 0 && attempts == 3);
        assert!(modal.observe_controller_count(1));
        modal.keep_focus_visible(true);
        assert_eq!(modal.focus, KeypadCell::Cancel);
        assert_eq!(modal.entered_len(), 0);
        assert!(matches!(modal.feedback, Some(PinFeedback::Cooldown { .. })));
        assert_eq!(ctrl.remaining_cooldown_secs(103), remaining);
        assert_eq!(ctrl.failed_attempts(), attempts);
        assert_eq!(ctrl.state(), locked);
        assert_eq!(modal.handle_back(), PinModalOutcome::Cancelled);
        assert_eq!(ctrl.state(), locked);
    }

    #[test]
    fn w46_pin_overlay_restart_discards_only_attempt_feedback() {
        for (purpose, feedback, keep) in [
            (
                PinModalPurpose::Unlock,
                PinFeedback::WrongAttempts { remaining: 2 },
                false,
            ),
            (
                PinModalPurpose::ConfigureNew,
                PinFeedback::ConfirmMismatch,
                false,
            ),
            (
                PinModalPurpose::ConfigureNew,
                PinFeedback::ConfirmStepPrompt,
                false,
            ),
            (
                PinModalPurpose::Unlock,
                PinFeedback::Cooldown { remaining_secs: 12 },
                true,
            ),
            (
                PinModalPurpose::VerifyToDisable,
                PinFeedback::ProtectionRetained,
                true,
            ),
        ] {
            for (frame, visible) in [(12, false), (13, true)] {
                let mut modal = PinLockModal::open(purpose, 1);
                assert!(!modal.observe_entry_visibility(10, true));
                modal.feedback = Some(feedback);
                assert!(!modal.observe_entry_visibility(11, true));
                assert_eq!(modal.feedback, Some(feedback));

                // A hidden frame and a skipped ROOT presentation both retire.
                assert!(modal.observe_entry_visibility(frame, visible));
                assert!(!modal.observe_entry_visibility(frame + 1, true));
                assert_eq!(modal.feedback, keep.then_some(feedback));
                let ink = modal
                    .display_steam_feedback(Color32::RED, Color32::WHITE, Color32::GRAY)
                    .map(|(_, ink)| ink);
                assert_eq!(ink, keep.then_some(Color32::RED));
            }
        }
    }

    #[test]
    fn w41_pin_draft_cannot_follow_same_family_roster_game_or_policy_change() {
        let ctrl = PinLockController::unconfigured();
        let original = PinDraftScope::current(&client::State::default(), 3, &ctrl);
        for moved in [
            PinDraftScope { roster: vec![(9, 1, 1)], ..original.clone() },
            PinDraftScope { playing: Some(91), ..original.clone() },
            PinDraftScope { playing_revision: original.playing_revision.wrapping_add(1), ..original.clone() },
            PinDraftScope { visit: 4, ..original.clone() },
            PinDraftScope { policy: LockScreenPolicy {
                lock_on_login: !original.policy.lock_on_login, ..original.policy
            }, ..original.clone() },
        ] {
            let mut modal = PinLockModal::open(PinModalPurpose::Unlock, 1);
            assert!(!modal.replace_draft_scope(original.clone()));
            modal.digits.push(PinInputKey::Digit(1));
            assert!(!modal.replace_draft_scope(original.clone()));
            assert_eq!(modal.digits.len(), 1);
            assert!(modal.replace_draft_scope(moved));
            assert!(modal.digits.is_empty() && modal.mandatory_input_fenced);
        }
    }

    #[test]
    fn w52_pin_no_roster_still_retires_draft_at_transport_boundary() {
        let ctrl = PinLockController::unconfigured();
        let mut state = client::State::default();
        state.phase = client::state::Phase::LoggedIn;
        state.steam_id = 9;
        state.account = "synthetic".into();
        state.launch_epoch = 17;
        state.link = client::Link::Online;
        let original = PinDraftScope::current(&state, 3, &ctrl);
        assert!(original.family.is_none() && original.connection.is_none());
        let mut modal = PinLockModal::open(PinModalPurpose::ConfigureNew, 1);
        assert!(!modal.replace_draft_scope(original.clone()));
        // Exercise the empty confirmation stage without any actual PIN.
        modal.stage = ConfigureStage::ConfirmSecond { first_digits: Vec::new() };
        modal.feedback = Some(PinFeedback::ConfirmStepPrompt);
        modal.pending_presses.push((Press::A, false));
        modal.mandatory_input_fenced = false;
        state.link = client::Link::Offline;
        let offline = PinDraftScope::current(&state, 3, &ctrl);
        assert!(offline.family == original.family);
        assert!(offline.connection == original.connection);
        assert!(modal.replace_draft_scope(offline.clone()));
        assert!(matches!(modal.stage, ConfigureStage::EnterFirst));
        assert!(modal.pending_presses.is_empty() && modal.digits.is_empty());
        assert!(modal.feedback.is_none() && modal.mandatory_input_fenced);
        // An already offline, locally authorized presentation remains stable.
        assert!(!modal.replace_draft_scope(offline));
        state.link = client::Link::Online;
        state.connection_attempt_floor += 1;
        assert!(modal.replace_draft_scope(PinDraftScope::current(&state, 3, &ctrl)));
        // Even if no offline frame was painted, a new observed connection
        // attempt is not the old presentation with the same owner/epoch.
        state.connection_attempt = Some(23);
        assert!(modal.replace_draft_scope(PinDraftScope::current(&state, 3, &ctrl)));
        assert!(modal.mandatory_input_fenced);
    }

    #[test]
    fn w52_pin_feedback_scroll_is_attempt_owned_not_keypad_owned() {
        let ctx = egui::Context::default();
        let layer = egui::LayerId::new(egui::Order::Middle, Id::new("synthetic-feedback"));
        let key = Id::new(("bp-pin-feedback-offset", layer));
        let identity = Id::new("same-card-geometry");
        let seed = || ctx.data_mut(|d| d.insert_temp(key, (identity, 75.0_f32)));
        let read = || ctx.data(|d| d.get_temp::<(Id, f32)>(key));
        let now = std::time::Instant::now();
        let mut prior = None;
        let first = PinFeedbackPresentation::new(true, Some(PinFeedback::WrongAttempts { remaining: 3 }), Some(now));
        seed();
        first.reset_if_replaced(&mut prior, &ctx, layer);
        assert!(read().is_none(), "new modal must start at first error line");
        seed();
        first.reset_if_replaced(&mut prior, &ctx, layer);
        assert_eq!(read(), Some((identity, 75.0)));
        let next = PinFeedbackPresentation::new(true, Some(PinFeedback::WrongAttempts { remaining: 2 }),
            Some(now + std::time::Duration::from_millis(1)));
        next.reset_if_replaced(&mut prior, &ctx, layer);
        assert!(read().is_none());
        PinFeedbackPresentation::new(true, Some(PinFeedback::Cooldown { remaining_secs: 10 }), None)
            .reset_if_replaced(&mut prior, &ctx, layer);
        seed();
        PinFeedbackPresentation::new(true, Some(PinFeedback::Cooldown { remaining_secs: 9 }), None)
            .reset_if_replaced(&mut prior, &ctx, layer);
        assert_eq!(read(), Some((identity, 75.0)), "countdown tick must not reset a long message");
        PinFeedbackPresentation::new(false, Some(PinFeedback::Cooldown { remaining_secs: 9 }), None)
            .reset_if_replaced(&mut prior, &ctx, layer);
        assert!(read().is_none(), "release/retry prompt cannot inherit old scroll");
    }

    #[test]
    fn w38_pin_display_rearms_only_after_expiry_and_a_neutral_frame() {
        let mut gate = PinCooldownReentry::default();
        assert_eq!(gate.present(10, false, true), (true, false));
        assert_eq!(gate.present(11, true, false), (true, false));
        // First expired frame may have a held touch or queued keys.
        assert_eq!(gate.present(12, false, false), (false, true));
        assert_eq!(gate.present(13, false, true), (false, false));
        assert_eq!(gate.present(13, false, true), (false, false));
        assert_eq!(gate.present(14, false, false), (true, false));
        // No intermediate repaint if the controller cooled down in sleep.
        gate.observe_cooldown();
        assert_eq!(gate.present(90, false, true), (false, true));
        assert_eq!(gate.present(91, false, false), (true, false));
    }

    #[test]
    fn w38_pin_presentation_cannot_adopt_new_login_or_the_previous_family_bookmark() {
        let mut old = PinLockModal::open(PinModalPurpose::Unlock, 0);
        assert!(old.accepts_presented_login(Some(7), 3));
        assert!(old.accepts_presented_login(Some(7), 3));
        assert!(!old.accepts_presented_login(Some(7), 4));
        assert!(!old.accepts_presented_login(Some(9), 3));
        assert!(!old.accepts_presented_login(None, 3));
        let mut fresh = PinLockModal::open(PinModalPurpose::Unlock, 0);
        assert!(fresh.accepts_presented_login(Some(7), 4));
        assert!(!fresh.accepts_presented_login(Some(7), 3));

        let old = PinReturnOrigin {
            session: PinSessionScope::new(Some(7), 4),
            family: Some(PinFamilyView { family_id: Some(13), role: model::FamilyRole::Adult }),
            visit: 8,
            viewport: egui::ViewportId::ROOT,
            focus: None,
        };
        let moved = PinReturnOrigin {
            family: Some(PinFamilyView { family_id: Some(14), role: model::FamilyRole::Child }),
            ..old
        };
        assert!(old.same_visit(old));
        assert!(!old.same_visit(moved));
        assert!(!old.same_visit(PinReturnOrigin { visit: 9, ..old }));
        assert!(!old.same_visit(PinReturnOrigin {
            family: Some(PinFamilyView { family_id: Some(13), role: model::FamilyRole::Child }),
            ..old
        }));
    }

    #[test]
    fn w38_pin_footer_back_has_one_visible_hit_at_supported_scales() {
        let screen = Rect::from_min_size(pos2(0., 0.), vec2(560., 380.));
        for (scale, armed) in [(1.0, true), (1.25, true), (1.42, true), (1.5, true), (1.5, false)] {
            let ctx = egui::Context::default();
            let (_, footer) = clear_control_layout(screen, scale);
            let (clear, back) = pin_footer_targets(footer, scale).unwrap();
            let pos = back.center();
            let button = |pressed| egui::Event::PointerButton {
                pos, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE,
            };
            let frame = |events| {
                let mut hits = (false, false);
                let mut out = ctx.run_ui(egui::RawInput {
                    screen_rect: Some(screen), focused: true, events, ..Default::default()
                }, |ui| {
                    let aim = PinPointerAim::sample(ui, "test-pin-footer", Id::new(pin_rect_key(footer)), armed);
                    hits = (
                        pin_footer_clicked(ui, clear, Id::new("fixture-clear"), aim),
                        pin_footer_clicked(ui, back, Id::new("fixture-back"), aim),
                    )
                });
                crate::test_textures::finish_frame(&ctx, &mut out);
                hits
            };
            assert_eq!(frame(vec![]), (false, false));
            assert_eq!(frame(vec![egui::Event::PointerMoved(pos), button(true)]), (false, false));
            assert_eq!(frame(vec![button(false)]), (false, armed));
            assert_eq!(frame(vec![]), (false, false));
        }
    }

    #[test]
    fn m26e_pin_footer_keeps_one_real_recovery_target_under_narrow_clipping() {
        for scale in [1.0, 1.25, 1.5] {
            let narrow = Rect::from_min_size(pos2(25.0, 300.0), vec2(90.0, 40.0));
            assert_eq!(pin_footer_action_targets(narrow, scale, false), (None, Some(narrow)));
            let tiny = Rect::from_min_size(narrow.min, vec2(90.0, 20.0));
            assert_eq!(pin_footer_action_targets(tiny, scale, false), (None, None));
            let wide = Rect::from_min_size(narrow.min, vec2(260.0, 48.0));
            let (clear, back) = pin_footer_action_targets(wide, scale, false);
            let (clear, back) = (clear.unwrap(), back.unwrap());
            assert!(wide.contains_rect(clear) && wide.contains_rect(back));
            assert!(clear.right() < back.left());
        }
    }

    #[test]
    fn w36_pin_footer_large_text_uses_two_disjoint_fully_visible_targets() {
        let ctx = egui::Context::default();
        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(420.0, 360.0));
        let mut output = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            let scale = 1.5;
            let (body, footer) = clear_control_layout(screen, scale);
            let (clear, cancel) = pin_footer_targets(footer, scale).unwrap();
            assert!(footer.contains_rect(clear) && footer.contains_rect(cancel));
            assert!(clear.right() < cancel.left() && body.bottom() <= footer.top());
            for (rect, label, hint) in [
                (clear, "Eingabe für diese Bestätigung vollständig löschen", "← / Del   → = B"),
                (cancel, "Cancelar y volver a la vista que estaba restringida", "B / Esc"),
            ] {
                let text = rect.shrink2(vec2(4.0, 1.0));
                let galley = pin_footer_galley(ui.painter(), text, label, hint, scale, Color32::WHITE);
                assert!(galley.size().y <= text.height() && galley.size().x <= text.width() + 1.0);
                paint_pin_footer(ui, rect, label, hint, scale, Color32::WHITE);
            }
        });
        crate::test_textures::finish_frame(&ctx, &mut output);
    }

    #[test]
    fn w44_pin_footer_fits_the_real_clip_without_rebinding_a_touch() {
        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(960.0, 540.0));
        let clip = Rect::from_min_max(pos2(24.0, 12.0), pos2(828.0, 420.0));
        for scale in [1.38, 1.725, 1.42, 2.07] {
            let (_, old_footer) = clear_control_layout(screen, scale);
            assert!(!clip.contains_rect(old_footer), "old host puts recovery below the clip");
            let (body, footer) = pin_host_layout(screen.intersect(clip), scale, None);
            let (clear, back) = pin_footer_targets(footer, scale).unwrap();
            assert!(clip.contains_rect(body) && clip.contains_rect(clear) && clip.contains_rect(back));
            assert_eq!(footer.bottom(), clip.bottom());
            assert!(body.bottom() <= footer.top() && clear.right() < back.left());

            // Both clips contain the press position. A gesture that started on
            // the prior geometry must never become a Back on the new geometry.
            let before = clip.translate(vec2(0.0, 8.0));
            let (_, prior_footer) = pin_host_layout(screen.intersect(before), scale, None);
            let (_, prior_back) = pin_footer_targets(prior_footer, scale).unwrap();
            let pos = back.intersect(prior_back).center();
            let button = |pressed| egui::Event::PointerButton {
                pos, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE,
            };
            let ctx = egui::Context::default();
            let frame = |visible, events| {
                let mut hits = (false, false);
                let mut out = ctx.run_ui(egui::RawInput {
                    screen_rect: Some(screen), focused: true, events, ..Default::default()
                }, |ui| {
                    ui.set_clip_rect(visible);
                    let (_, footer) = pin_host_layout(screen.intersect(ui.clip_rect()), scale, None);
                    let (clear, back) = pin_footer_targets(footer, scale).unwrap();
                    let aim = PinPointerAim::sample(ui, "test-pin-footer", Id::new(pin_rect_key(footer)), true);
                    hits = (
                        pin_footer_clicked(ui, clear, Id::new("w44-pin-clear"), aim),
                        pin_footer_clicked(ui, back, Id::new("w44-pin-back"), aim),
                    );
                });
                crate::test_textures::finish_frame(&ctx, &mut out);
                hits
            };
            assert_eq!(frame(before, vec![]), (false, false));
            assert_eq!(frame(before, vec![egui::Event::PointerMoved(pos), button(true)]), (false, false));
            assert_eq!(frame(clip, vec![button(false)]), (false, false));
            assert_eq!(frame(clip, vec![button(true)]), (false, false));
            assert_eq!(frame(clip, vec![button(false)]), (false, true));
        }
    }

    #[test]
    fn w44_pin_compact_footer_prioritizes_its_action_label() {
        let ctx = egui::Context::default();
        let surface = Rect::from_min_size(pos2(0.0, 0.0), vec2(300.0, 180.0));
        let text = Rect::from_min_size(surface.min, vec2(76.0, 24.0));
        let mut output = ctx.run_ui(egui::RawInput { screen_rect: Some(surface), ..Default::default() }, |ui| {
            let label = "Go back";
            let hint = "A long synthetic key description that cannot fit inside this constrained strip";
            let galley = pin_footer_galley(ui.painter(), text, label, hint, 2.07, Color32::WHITE);
            assert_eq!(galley.text(), label);
            assert!(galley.size().y <= text.height() && galley.size().x <= text.width());
        });
        crate::test_textures::finish_frame(&ctx, &mut output);
    }

    #[test]
    fn w51_pin_footer_keeps_primary_label_legible_on_a_short_scaled_strip() {
        let ctx = egui::Context::default();
        let surface = Rect::from_min_size(pos2(0.0, 0.0), vec2(420.0, 180.0));
        let mut output = ctx.run_ui(egui::RawInput {
            screen_rect: Some(surface), ..Default::default()
        }, |ui| {
            for scale in [1.42, 1.5, 2.07] {
                let short = Rect::from_min_size(surface.min, vec2(160.0, 24.0));
                let roomy = Rect::from_min_size(surface.min, vec2(300.0, 110.0));
                let label = "Cancel";
                let hint = "B / Esc";
                let action = pin_footer_galley(ui.painter(), short, label, hint, scale, Color32::WHITE);
                let alone = pin_footer_galley(ui.painter(), short, label, "", scale, Color32::WHITE);
                assert_eq!(action.text(), label);
                assert_eq!(action.size(), alone.size(), "hint must not shrink the action");
                assert!(action.size().x <= short.width() + 0.5 && action.size().y <= short.height());
                let full = pin_footer_galley(ui.painter(), roomy, label, hint, scale, Color32::WHITE);
                assert_eq!(full.text(), "Cancel\nB / Esc");
                assert!(full.size().x <= roomy.width() + 0.5 && full.size().y <= roomy.height());
            }
        });
        crate::test_textures::finish_frame(&ctx, &mut output);
    }

    #[test]
    fn w32_pin_clear_strip_is_separate_and_bounds_short_height() {
        for (h, expected) in [(1080.0_f32, 99.36_f32), (375.0, 56.25), (200.0, 48.0), (120.0, 30.0)] {
            let full = Rect::from_min_size(pos2(7.0, 13.0), vec2(480.0, h));
            let (card_area, clear) = clear_control_layout(full, 2.07);
            assert_eq!(card_area.bottom(), clear.top());
            assert_eq!(clear.bottom(), full.bottom());
            assert!((clear.height() - expected).abs() < 0.01);
            assert!(!card_area.contains(clear.center()));
        }
    }

    #[test]
    fn w43_pin_gamepad_entry_or_erase_cannot_share_its_confirmation_paint() {
        for (start, edit) in [(MIN_PIN_LEN - 1, Press::A), (MIN_PIN_LEN + 1, Press::X)] {
            for reverse in [false, true] {
                let mut ctrl = PinLockController::unconfigured();
                let mut modal = PinLockModal::open(PinModalPurpose::ConfigureNew, 0);
                for _ in 0..start {
                    assert!(modal.push_digit(1, &ctrl, 0));
                }
                let mut presses = [(edit, false), (Press::Y, false)];
                if reverse {
                    presses.reverse();
                }
                let mut permit = PinConfirmOnPaint::new(
                    start >= MIN_PIN_LEN, modal.input_mode, modal.focus, &presses, false,
                );
                for (press, _) in presses {
                    assert_eq!(
                        modal.apply_reviewed_pin_press(press, true, &mut permit, &mut ctrl, 0).0,
                        PinModalOutcome::Pending,
                    );
                }
                assert_eq!(modal.entered_len(), MIN_PIN_LEN);
                assert!(!modal.pin_layout().1, "no step transition on the mixed paint");

                // A new painted draft and fresh shortcut still accept step one.
                let mut permit = PinConfirmOnPaint::new(
                    true, modal.input_mode, modal.focus, &[(Press::Y, false)], false,
                );
                modal.apply_reviewed_pin_press(Press::Y, true, &mut permit, &mut ctrl, 1);
                assert!(modal.pin_layout().1);
                assert!(!ctrl.is_configured(), "step one does not store a PIN");
            }
        }
    }

    #[test]
    fn w43_pin_quick_edits_and_negative_intents_win_over_shortcuts() {
        for edit in [Press::Move(Dir::Right), Press::L3, Press::R3, Press::Guide, Press::Select] {
            let mut permit = PinConfirmOnPaint::new(
                true,
                PinInputMode::QuickPin,
                KeypadCell::Confirm,
                &[(Press::Start, false), (edit, false)],
                false,
            );
            assert!(!permit.claim(true));
        }
        let presses = [(Press::Y, false), (Press::B, false), (Press::A, false)];
        assert!(pin_cancel_pressed(PinInputMode::Numeric, &presses, false));
        let mut permit = PinConfirmOnPaint::new(
            true, PinInputMode::Numeric, KeypadCell::Confirm, &presses, false,
        );
        assert!(!permit.claim(true));
    }

    #[test]
    fn w43_pin_scaled_painter_and_mixed_keyboard_pointer_confirmation() {
        use crate::bigpicture::steam_ui::modals::{
            PinHostEntrance, PinModalDrawEvents, PinModalViewSpec, draw_pin_modal,
        };
        for scale in [1.38, 2.07] {
            let ctx = egui::Context::default();
            let full = Rect::from_min_size(pos2(0.0, 0.0), vec2(960.0, 540.0));
            let (body, footer) = clear_control_layout(full, scale);
            let (clear, back) = pin_footer_targets(footer, scale).unwrap();
            assert!(body.bottom() <= clear.top() && clear.right() < back.left());
            let text = "\u{5f53}\u{524d}\u{53cd}\u{9988}\u{5fc5}\u{987b}\u{5728}\u{72ec}\u{7acb}\u{533a}\u{57df}\u{663e}\u{793a}".repeat(20);
            let spec = PinModalViewSpec {
                mandatory: false,
                purpose: PinModalPurpose::ConfigureNew,
                confirm_second_stage: false,
                input_mode: PinInputMode::Numeric,
                entered_len: MIN_PIN_LEN,
                focused_cell: KeypadCell::Confirm,
                locked_out: false,
                feedback: Some((text.as_str(), Color32::WHITE)),
                error_shake_elapsed_secs: None,
                family: paint::GlyphFamily::SteamDeck,
            };
            let mut reviewed = false;
            for frame in 0..3 {
                let mut output = ctx.run_ui(egui::RawInput {
                    screen_rect: Some(full),
                    time: Some(f64::from(frame) * 0.02),
                    focused: true,
                    ..Default::default()
                }, |ui| {
                    let (e, ready) = draw_pin_modal(ui, body, scale, true, &spec, PinHostEntrance {
                        opened_frame: 0, active: true, allow_motion: false, feedback_scroll: 0.0,
                    });
                    assert_eq!(e, PinModalDrawEvents::default());
                    reviewed = ready;
                });
                crate::test_textures::finish_frame(&ctx, &mut output);
            }
            assert!(reviewed, "the settled button remains present at both manual scales");

            let mut held = w21_pin_key_event(egui::Key::Backspace, true);
            if let egui::Event::Key { repeat, .. } = &mut held {
                *repeat = true;
            }
            assert!(!pin_keyboard_edits_draft(&[held]));
            let raw_edit = pin_keyboard_edits_draft(&[w21_pin_key_event(egui::Key::Backspace, true)]);
            let mut touch = PinModalDrawEvents {
                clicked_cell: Some(KeypadCell::Confirm), ..Default::default()
            };
            let mut mixed = PinConfirmOnPaint::new(true, spec.input_mode, spec.focused_cell, &[], raw_edit);
            mixed.filter_pointer(&mut touch, reviewed);
            assert_eq!(touch.clicked_cell, None, "do not submit after a raw edit");

            let mut fresh = PinConfirmOnPaint::new(true, spec.input_mode, spec.focused_cell, &[], false);
            assert!(fresh.claim(reviewed));
            touch.clicked_cell = Some(KeypadCell::Confirm);
            fresh.filter_pointer(&mut touch, reviewed);
            assert_eq!(touch.clicked_cell, None, "a shortcut and a pointer share one claim");
        }
    }

    #[test]
    fn w52_pin_pending_setup_confirmation_fences_old_gestures_in_both_modes() {
        for mode in [PinInputMode::Numeric, PinInputMode::QuickPin] {
            let mut ctrl = PinLockController::unconfigured();
            let mut modal = PinLockModal::open(PinModalPurpose::ConfigureNew, 0);
            modal.set_input_mode(mode);
            modal.feed_presses(&[], 1);
            assert_eq!(modal.mandatory_frame_armed(2, true, true), (false, true));
            assert_eq!(modal.mandatory_frame_armed(3, true, true), (true, false));
            let key = if mode == PinInputMode::Numeric { PinInputKey::Digit(2) } else { PinInputKey::A };
            for _ in 0..MIN_PIN_LEN { assert!(modal.push_key(key, &ctrl, 0)); }
            let shortcut = if mode == PinInputMode::Numeric { Press::Y } else { Press::Start };
            let mut permit = PinConfirmOnPaint::new(true, mode, modal.focus, &[(shortcut, false)], false);
            let outcome = modal.apply_reviewed_pin_press(shortcut, true, &mut permit, &mut ctrl, 1).0;
            assert_eq!(outcome, PinModalOutcome::Pending);
            assert!(modal.fence_pending_confirmation(&permit, outcome, 4, true));
            assert!(matches!(&modal.stage, ConfigureStage::ConfirmSecond { first_digits } if first_digits.as_slice() == vec![key; MIN_PIN_LEN].as_slice()));
            assert!(!ctrl.is_configured() && modal.entered_len() == 0);
            assert_eq!(modal.focus, if mode == PinInputMode::Numeric { KeypadCell::Digit(1) } else { KeypadCell::SwitchMode });
            assert!(!modal.clear_batch.accepts_input(4, true));
            assert!(!permit.claim(true), "duplicate shortcut cannot claim the same painted entry");
            assert!(!modal.entry_neutral(4, true), "the consumed action is not neutral");
            modal.feed_presses(&[(Press::A, false), (shortcut, false)], 5);
            assert!(modal.pending_presses.is_empty());
            assert_eq!(modal.mandatory_frame_armed(5, true, modal.entry_neutral(5, true)), (false, false));
            assert!(modal.clear_batch.blocks_pointer(5, true));
            assert!(modal.clear_batch.blocks_pointer(6, false), "old pointer release remains retired");
            assert_eq!(modal.mandatory_frame_armed(6, true, modal.entry_neutral(6, true)), (false, true));
            modal.feed_presses(&[(Press::A, false)], 6);
            assert!(modal.pending_presses.is_empty(), "no entry on neutral release frame");
            assert_eq!(modal.mandatory_frame_armed(7, true, false), (true, false));
            assert!(!modal.clear_batch.blocks_pointer(7, false));
            modal.feed_presses(&[(Press::A, false)], 7);
            let fresh = std::mem::take(&mut modal.pending_presses);
            assert_eq!(fresh, vec![(Press::A, false)]);
            let mut permit = PinConfirmOnPaint::new(false, mode, modal.focus, &fresh, false);
            assert_eq!(modal.apply_reviewed_pin_press(Press::A, true, &mut permit, &mut ctrl, 2).0, PinModalOutcome::Pending);
            assert_eq!(modal.entered_len(), 1, "fresh painted step-two entry still works");
            assert!(!ctrl.is_configured());
        }
    }

    #[test]
    fn w52_pin_pending_pointer_error_retires_repeated_submit_without_spending_extra_attempt() {
        use crate::bigpicture::steam_ui::modals::PinModalDrawEvents;
        let mut ctrl = configured_controller("1234"); // synthetic local fixture only
        let mut modal = PinLockModal::open(PinModalPurpose::Unlock, 100);
        modal.feed_presses(&[], 1);
        assert_eq!(modal.mandatory_frame_armed(2, true, true), (false, true));
        for _ in 0..MIN_PIN_LEN { assert!(modal.push_digit(9, &ctrl, 100)); }
        let mut denied = PinConfirmOnPaint::new(true, modal.input_mode, modal.focus, &[], true);
        let mut touch = PinModalDrawEvents { clicked_cell: Some(KeypadCell::Confirm), ..Default::default() };
        denied.filter_pointer(&mut touch, true);
        let outcome = modal.apply_steam_pin_pointer(touch, true, &mut ctrl, 100).0;
        assert_eq!(outcome, PinModalOutcome::Pending);
        assert!(!modal.fence_pending_confirmation(&denied, outcome, 3, false));
        assert_eq!(modal.entered_len(), MIN_PIN_LEN);
        assert_eq!(ctrl.failed_attempts(), 0);

        let mut reviewed = PinConfirmOnPaint::new(true, modal.input_mode, modal.focus, &[], false);
        let mut touch = PinModalDrawEvents { clicked_cell: Some(KeypadCell::Confirm), ..Default::default() };
        reviewed.filter_pointer(&mut touch, true);
        let outcome = modal.apply_steam_pin_pointer(touch, true, &mut ctrl, 101).0;
        assert_eq!(outcome, PinModalOutcome::Pending);
        assert!(modal.fence_pending_confirmation(&reviewed, outcome, 4, false));
        assert_eq!(ctrl.failed_attempts(), 1);
        assert_eq!(modal.entered_len(), 0);
        assert_eq!(modal.focus, KeypadCell::Digit(1));
        assert!(matches!(modal.feedback, Some(PinFeedback::WrongAttempts { .. })));
        assert!(!modal.entry_neutral(4, true), "clicked release cannot rearm the same presentation");
        modal.feed_presses(&[(Press::A, false), (Press::Y, false)], 5);
        assert!(modal.pending_presses.is_empty());
        assert_eq!(modal.mandatory_frame_armed(5, true, modal.entry_neutral(5, true)), (false, false));
        assert_eq!(ctrl.failed_attempts(), 1);
        assert_eq!(modal.mandatory_frame_armed(6, true, modal.entry_neutral(6, true)), (false, true));
        assert_eq!(modal.mandatory_frame_armed(7, true, true), (true, false));
        assert_eq!(ctrl.failed_attempts(), 1, "neither held nor neutral frames verify again");
    }

    #[test]
    fn w52_pin_mandatory_back_and_hidden_entry_keep_protection_and_reset_safe_focus() {
        use super::super::system::family_pin::{MandatoryPinTrigger, PinLockState};
        let mut ctrl = configured_controller("1234"); // synthetic local fixture only
        let scope = PinSessionScope::new(Some(17), 9).unwrap();
        assert!(ctrl.engage_mandatory(MandatoryPinTrigger::Wake, Some(scope)));
        let challenge = ctrl.mandatory_challenge().unwrap();
        let mut modal = PinLockModal::open_mandatory(challenge, 100);
        modal.feed_presses(&[], 1);
        assert_eq!(modal.mandatory_frame_armed(2, true, true), (false, true));
        assert!(modal.push_digit(9, &ctrl, 100));
        modal.focus = KeypadCell::Confirm;
        modal.feedback = Some(PinFeedback::ProtectionRetained);
        assert_eq!(modal.back_batch(3, true), PinModalOutcome::Pending);
        assert_eq!(modal.entered_len(), 0);
        assert_eq!(modal.focus, KeypadCell::Digit(1));
        assert_eq!(modal.feedback, Some(PinFeedback::ProtectionRetained));
        assert_eq!(ctrl.state(), PinLockState::Locked);
        assert_eq!(ctrl.mandatory_challenge(), Some(challenge));
        modal.feed_presses(&[(Press::A, false)], 4);
        assert!(modal.pending_presses.is_empty());
        assert!(modal.clear_batch.blocks_pointer(4, false));
        assert!(!modal.entry_neutral(4, true));
        assert_eq!(ctrl.failed_attempts(), 0);

        let mut removal = PinLockModal::open(PinModalPurpose::VerifyToDisable, 100);
        removal.focus = KeypadCell::Confirm;
        removal.retire_entry();
        assert_eq!(removal.focus, KeypadCell::Cancel);
        assert!(removal.mandatory_input_fenced);
        assert_eq!(ctrl.mandatory_challenge(), Some(challenge));
    }

    #[test]
    fn w52_pin_wake_and_owner_change_keep_release_edges_out_of_the_new_draft() {
        use super::super::BigPicture;

        let mut bp = BigPicture::default();
        bp.active = true;
        bp.pin_session_scope = PinSessionScope::new(Some(17), 3);
        bp.pin_controller = Some(PinLockController::unconfigured());
        bp.open_pin_modal(PinModalPurpose::ConfigureNew, 100);
        {
            let modal = bp.pin_modal.as_mut().unwrap();
            modal.remember_settings_row(17, 2, Id::new("test-pin-old-row"), Id::new("test-pin-next-row"));
            modal.stage = ConfigureStage::ConfirmSecond {
                first_digits: vec![PinInputKey::Digit(4); MIN_PIN_LEN],
            };
            modal.digits.push(PinInputKey::Digit(5));
            modal.focus = KeypadCell::Confirm;
            modal.feed_presses(&[], 10);
            assert_eq!(modal.mandatory_frame_armed(11, true, true), (false, true));
            modal.feed_presses(&[(Press::Y, false)], 12);
            assert!(!modal.pending_presses.is_empty());
        }

        assert!(!bp.on_wake_from_sleep(101));
        let modal = bp.pin_modal.as_mut().unwrap();
        assert!(matches!(modal.stage, ConfigureStage::EnterFirst));
        assert!(modal.digits.is_empty() && modal.pending_presses.is_empty());
        assert!(modal.opener.is_none());
        assert_eq!(modal.focus, KeypadCell::Digit(1));

        let pointer = |pressed| egui::Event::PointerButton {
            pos: pos2(80.0, 90.0),
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        };
        modal.feed_presses(&[], 13);
        for (offset, events) in [
            vec![w21_pin_key_event(egui::Key::Enter, false)],
            vec![pointer(false)],
            vec![pointer(true), pointer(false)],
        ].iter().enumerate() {
            let frame = 14 + offset as u64;
            let input = PinKeyboardFrame::from_events(events);
            let neutral = modal.entry_neutral(frame, input.is_neutral(true));
            assert!(!neutral, "all controls up is not proof of a quiet frame");
            assert_eq!(modal.mandatory_frame_armed(frame, true, neutral), (false, false));
        }
        let quiet = PinKeyboardFrame::from_events(&[egui::Event::PointerMoved(pos2(80.0, 90.0))]);
        assert!(quiet.is_neutral(true));
        assert_eq!(modal.mandatory_frame_armed(17, true, modal.entry_neutral(17, quiet.is_neutral(true))),
            (false, true));
        assert_eq!(modal.mandatory_frame_armed(18, true, false), (true, false));
        modal.digits.push(PinInputKey::Digit(7));
        modal.feed_presses(&[(Press::A, false)], 18);
        bp.queued.push(Press::A);

        bp.sync_pin_session_scope(PinSessionScope::new(Some(19), 4), 102);
        assert!(bp.pin_modal.is_none() && bp.queued.is_empty());
        bp.open_pin_modal(PinModalPurpose::ConfigureNew, 102);
        let replacement = bp.pin_modal.as_mut().unwrap();
        replacement.feed_presses(&[(Press::Y, false)], 19);
        assert!(replacement.digits.is_empty() && replacement.pending_presses.is_empty());
        assert!(replacement.opener.is_none() && replacement.mandatory_input_fenced);
        assert!(matches!(replacement.stage, ConfigureStage::EnterFirst));
        assert!(!bp.pin_controller.as_ref().unwrap().is_configured());
    }

    #[test]
    fn w52_pin_quick_back_and_painted_cancel_preempt_mixed_batches() {
        use super::super::system::family_pin::{MandatoryPinTrigger, PinLockState};

        let pressed = [(Press::Move(Dir::Up), false), (Press::Y, false), (Press::A, false)];
        for (mode, focus, reviewed, expected) in [
            (PinInputMode::Numeric, KeypadCell::Cancel, true, true),
            (PinInputMode::Numeric, KeypadCell::Cancel, false, false),
            (PinInputMode::Numeric, KeypadCell::Digit(1), true, false),
            (PinInputMode::QuickPin, KeypadCell::Cancel, true, false),
        ] {
            assert_eq!(pin_pad_cancel_on_paint(mode, focus, reviewed, &pressed), expected);
        }

        let mut ctrl = configured_controller("4852"); // Anonymous local fixture only.
        let scope = PinSessionScope::new(Some(17), 4).unwrap();
        assert!(ctrl.engage_mandatory(MandatoryPinTrigger::Wake, Some(scope)));
        let challenge = ctrl.mandatory_challenge().unwrap();
        for back in [Press::B, Press::R3, Press::Guide] {
            for presses in [
                [(Press::Start, false), (back, false)],
                [(back, false), (Press::Start, false)],
            ] {
                let mut ordinary = PinLockModal::open(PinModalPurpose::ConfigureNew, 100);
                ordinary.set_input_mode(PinInputMode::QuickPin);
                ordinary.stage = ConfigureStage::ConfirmSecond {
                    first_digits: vec![PinInputKey::A; MIN_PIN_LEN],
                };
                ordinary.digits = vec![PinInputKey::B; MIN_PIN_LEN];
                assert!(pin_cancel_pressed(ordinary.input_mode, &presses, false));
                assert_eq!(ordinary.back_batch(12, true), PinModalOutcome::Cancelled);
                assert!(ordinary.digits.is_empty() && matches!(ordinary.stage, ConfigureStage::EnterFirst));

                let mut modal = PinLockModal::open_mandatory(challenge, 100);
                modal.set_input_mode(PinInputMode::QuickPin);
                assert!(modal.push_key(PinInputKey::A, &ctrl, 100));
                assert!(!modal.quick_pad_back(Press::L3), "L3 edits a nonempty entry");
                assert!(modal.backspace());
                modal.record_entry_error(PinFeedback::WrongAttempts { remaining: 2 });
                assert!(modal.quick_pad_back(Press::L3));
                assert_eq!(modal.back_batch(12, true), PinModalOutcome::Pending);
                assert!(modal.digits.is_empty() && modal.feedback.is_none());
                assert_eq!(modal.focus, KeypadCell::SwitchMode);
                modal.feed_presses(&presses, 13);
                assert!(modal.pending_presses.is_empty());
                assert!(!modal.entry_neutral(13, true));
                assert!(modal.clear_batch.blocks_pointer(13, false));
                assert_eq!(ctrl.mandatory_challenge(), Some(challenge));
                assert_eq!(ctrl.state(), PinLockState::Locked);
                assert_eq!(ctrl.failed_attempts(), 0);
            }
        }
    }

    #[test]
    fn w52_pin_surface_change_retires_draft_but_not_same_visit_return() {
        let full = Rect::from_min_size(pos2(0.0, 0.0), vec2(1100.0, 700.0));
        let (body, footer) = clear_control_layout(full, 1.0);
        let first = PinEntrySurface::new(body, footer, 1.0, 1.42, true).unwrap();
        let (scaled_body, scaled_footer) = clear_control_layout(full, 1.5);
        let clip = full.shrink(8.0);
        let (clip_body, clip_footer) = pin_host_layout(full.intersect(clip), 1.0, None);
        for replacement in [
            PinEntrySurface::new(scaled_body, scaled_footer, 1.5, 1.42, true).unwrap(),
            PinEntrySurface::new(body, footer, 1.0, 1.5, true).unwrap(),
            PinEntrySurface::new(clip_body, clip_footer, 1.0, 1.42, true).unwrap(),
        ] {
            let mut modal = PinLockModal::open(PinModalPurpose::ConfigureNew, 0);
            modal.remember_settings_row(17, 2, Id::new("pin-scale-opener"), Id::new("pin-scale-next"));
            let origin = PinReturnOrigin {
                session: PinSessionScope::new(Some(17), 1),
                family: None,
                visit: 8,
                viewport: egui::ViewportId::ROOT,
                focus: Some(Id::new("pin-scale-opener")),
            };
            modal.return_origin = Some(origin);
            assert!(!modal.observe_entry_surface(1, first));
            assert_eq!(modal.mandatory_frame_armed(2, true, true), (false, true));
            assert_eq!(modal.mandatory_frame_armed(3, true, false), (true, false));
            modal.stage = ConfigureStage::ConfirmSecond { first_digits: vec![PinInputKey::A] };
            modal.digits.push(PinInputKey::X);
            modal.focus = KeypadCell::Confirm;
            modal.pending_presses.push((Press::Start, false));
            assert_eq!(modal.pending_presses.len(), 1);
            assert!(!modal.observe_entry_surface(3, first));
            assert_eq!(modal.entered_len(), 1);

            assert!(modal.observe_entry_surface(4, replacement));
            assert!(matches!(modal.stage, ConfigureStage::EnterFirst));
            assert!(modal.digits.is_empty() && modal.pending_presses.is_empty());
            assert_eq!(modal.focus, KeypadCell::Digit(1));
            assert!(modal.return_origin.is_some_and(|saved| saved.still_covers(origin)));
            assert!(modal.opener.is_some());
            assert!(!modal.entry_neutral(4, true));
            assert_eq!(modal.mandatory_frame_armed(4, true, false), (false, false));
            let old_release = egui::Event::PointerButton {
                pos: pos2(80.0, 90.0),
                button: egui::PointerButton::Primary, pressed: false,
                modifiers: egui::Modifiers::NONE,
            };
            let neutral = PinKeyboardFrame::from_events(&[old_release]).is_neutral(true);
            assert_eq!(modal.mandatory_frame_armed(5, true, neutral), (false, false));
            assert_eq!(modal.mandatory_frame_armed(6, true, true), (false, true));
            assert_eq!(modal.mandatory_frame_armed(7, true, false), (true, false));
        }
        assert!(PinEntrySurface::new(body, footer, 1.0, f32::NAN, true).is_none());
        assert!(PinEntrySurface::new(body, footer, 0.0, 1.42, true).is_none());
        assert!(PinEntrySurface::new(Rect::NOTHING, footer, 1.0, 1.42, true).is_none());
    }

    #[test]
    fn m46j_pin_osk_aperture_cancel_reopen_keeps_only_the_reviewed_return_row() {
        let bounds = Rect::from_min_size(pos2(0.0, 0.0), vec2(1100.0, 700.0));
        let keyboard = Rect::from_min_max(pos2(0.0, 443.0), bounds.max);
        let surface = |osk| {
            let (body, footer) = pin_host_layout(bounds, 1.0, osk);
            PinEntrySurface::new(body, footer, 1.0, 1.42, true).unwrap()
        };
        let opener = Id::unique("m46j-synthetic-pin-opener");
        let next = Id::unique("m46j-synthetic-pin-next");
        let origin = PinReturnOrigin {
            session: PinSessionScope::new(Some(7), 2),
            family: None,
            visit: 17,
            viewport: egui::ViewportId::ROOT,
            focus: Some(opener),
        };
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let mut modal = PinLockModal::open(PinModalPurpose::VerifyToDisable, 0);
        modal.remember_settings_row(7, 2, opener, next);
        modal.return_origin = Some(origin);
        assert!(!modal.observe_entry_surface(1, surface(None)));
        modal.feed_presses(&[], 1);
        assert_eq!(modal.mandatory_frame_armed(2, true, true), (false, true));
        assert_eq!(modal.mandatory_frame_armed(3, true, false), (true, false));
        // Presentation-only stand-in for a finished failed attempt. No PIN
        // verification, policy mutation, or credential data is needed here.
        modal.record_entry_error(PinFeedback::WrongAttempts { remaining: 2 });
        modal.feed_presses(&[(Press::A, false)], 4);
        assert!(modal.observe_entry_surface(4, surface(Some(keyboard))));
        assert!(modal.feedback.is_none() && modal.pending_presses.is_empty());
        assert!(!modal.entry_neutral(4, true));
        assert!(modal.return_origin.is_some_and(|saved| saved.still_covers(origin)));

        let repeated = egui::Event::Key {
            key: egui::Key::Enter,
            physical_key: Some(egui::Key::Enter),
            pressed: true,
            repeat: true,
            modifiers: egui::Modifiers::NONE,
        };
        assert_eq!(pin_keyboard_key(&repeated), None);
        let steps = [
            (5, vec![repeated, egui::Event::Text("synthetic".to_owned())], true, false),
            (6, vec![w21_pin_key_event(egui::Key::Enter, false)], false, false),
            (7, vec![], false, true),
        ];
        for (frame, events, held_pad, should_release) in steps {
            modal.feed_presses(
                if held_pad { &[(Press::A, false)] } else { &[] }, frame,
            );
            let mut out = ctx.run_ui(egui::RawInput {
                screen_rect: Some(bounds),
                time: Some(frame as f64 / 10.0),
                focused: true,
                events,
                ..Default::default()
            }, |ui| {
                let quiet = ui.input(|i| PinKeyboardFrame::from_events(&i.events)
                    .is_neutral(i.keys_down.is_empty() && !i.pointer.any_down()));
                let neutral = modal.entry_neutral(frame, quiet);
                assert_eq!(
                    modal.mandatory_frame_armed(frame, true, neutral),
                    (false, should_release),
                );
                ui.label("Synthetic PIN dialog input fence");
            });
            textures.finish(&mut out);
            assert!(modal.pending_presses.is_empty());
        }
        assert!(modal.observe_entry_surface(8, surface(None)));
        assert_eq!(modal.mandatory_frame_armed(9, true, true), (false, true));
        modal.feed_presses(&[(Press::B, false)], 10);
        assert_eq!(modal.mandatory_frame_armed(10, true, false), (true, false));
        assert!(pin_cancel_pressed(modal.input_mode, &modal.pending_presses, false));
        let outcome = modal.back_batch(10, false);
        assert_eq!(outcome, PinModalOutcome::Cancelled);
        assert_ne!(opener, next);
        assert!(modal.return_origin.is_some_and(|saved| saved.still_covers(origin)));
        assert_eq!(modal.return_row(outcome), Some((2, opener)));
        assert_eq!(modal.return_row(outcome), None);

        let mut reopened = PinLockModal::open(PinModalPurpose::VerifyToDisable, 0);
        reopened.feed_presses(&[(Press::A, false)], 11);
        assert!(reopened.feedback.is_none() && reopened.pending_presses.is_empty());
        assert!(reopened.return_origin.is_none());
        assert!(!reopened.entry_neutral(11, true));
        assert_eq!(reopened.mandatory_frame_armed(12, true, true), (false, true));
        assert_eq!(reopened.mandatory_frame_armed(13, true, false), (true, false));
    }

    #[test]
    fn w52_pin_held_confirm_is_not_rebound_across_a_separate_edit() {
        use super::super::steam_ui::modals::PinModalDrawEvents;

        let mut hold = PinHeldConfirm::default();
        assert!(hold.reviewed(10, true, false));
        // A separate keyboard edit lands while the pointer is still held.
        let edit = pin_keyboard_edits_draft(&[w21_pin_key_event(egui::Key::Backspace, true)]);
        assert!(edit);
        assert!(!hold.reviewed(11, true, edit));
        assert!(!hold.reviewed(12, true, false));
        let mut actions = PinModalDrawEvents {
            clicked_cell: Some(KeypadCell::Confirm), ..Default::default()
        };
        let mut permit = PinConfirmOnPaint::new(true, PinInputMode::Numeric, KeypadCell::Confirm, &[], false);
        permit.filter_pointer(&mut actions, hold.reviewed(13, false, false));
        assert_eq!(actions.clicked_cell, None);
        assert!(!hold.reviewed(13, false, false), "release stays retired on a repeated paint");
        assert!(hold.reviewed(14, true, false));
        assert!(hold.reviewed(15, false, false));
        actions.clicked_cell = Some(KeypadCell::Confirm);
        permit.filter_pointer(&mut actions, true);
        assert_eq!(actions.clicked_cell, Some(KeypadCell::Confirm));
    }

    #[test]
    fn w52_pin_steam_paint_shows_entry_not_confirmation_after_scale_retirement() {
        use super::super::steam_ui::modals::{PinHostEntrance, PinModalViewSpec, draw_pin_modal};

        let ctx = egui::Context::default();
        let full = Rect::from_min_size(pos2(0.0, 0.0), vec2(1100.0, 700.0));
        let mut modal = PinLockModal::open(PinModalPurpose::ConfigureNew, 0);
        let frame = |modal: &mut PinLockModal, scale: f32, time, should_retire| {
            let mut retired = false;
            let mut out = ctx.run_ui(egui::RawInput {
                screen_rect: Some(full), focused: true, time: Some(time), ..Default::default()
            }, |ui| {
                let (body, footer) = pin_host_layout(ui.max_rect().intersect(ctx.content_rect()).intersect(ui.clip_rect()), scale, None);
                let surface = PinEntrySurface::new(body, footer, scale, ctx.pixels_per_point(), true).unwrap();
                retired |= modal.observe_entry_surface(ctx.cumulative_frame_nr(), surface);
                let spec = PinModalViewSpec {
                    mandatory: false,
                    purpose: modal.purpose,
                    confirm_second_stage: modal.pin_layout().1,
                    input_mode: modal.input_mode,
                    entered_len: modal.entered_len(),
                    focused_cell: modal.focus,
                    locked_out: false,
                    feedback: None,
                    error_shake_elapsed_secs: None,
                    family: paint::GlyphFamily::SteamDeck,
                };
                let (events, _) = draw_pin_modal(ui, body, scale, false, &spec, PinHostEntrance {
                    opened_frame: 0, active: true, allow_motion: false, feedback_scroll: 0.0,
                });
                assert_eq!(events, Default::default());
            });
            crate::test_textures::finish_frame(&ctx, &mut out);
            assert_eq!(retired, should_retire);
            let expected = if should_retire { t!("Choose a 4-6 digit PIN") }
                else { t!("Repeat the same digits to confirm") };
            assert!(out.shapes.iter().any(|shape| matches!(&shape.shape, egui::Shape::Text(text)
                if text.galley.job.text == expected)));
        };
        modal.stage = ConfigureStage::ConfirmSecond { first_digits: vec![PinInputKey::A] };
        modal.digits.push(PinInputKey::X);
        modal.focus = KeypadCell::Confirm;
        frame(&mut modal, 1.0, 0.0, false);
        frame(&mut modal, 1.5, 0.04, true);
        assert!(modal.digits.is_empty());
        assert_eq!(modal.focus, KeypadCell::Digit(1));
    }



    #[test]
    fn w52_native_pin_reflows_only_under_pressure_and_uses_the_shared_action_rows() {
        let full = Rect::from_min_size(pos2(10., 20.), vec2(1280., 900.));
        let osk = Rect::from_min_max(pos2(full.left(), full.top() + 470.), full.max);
        for scale in [1.0, 1.25, 1.5] {
            for mode in [PinInputMode::Numeric, PinInputMode::QuickPin] {
                let large = native_pin_layout(full, scale, mode).unwrap();
                assert!(large.compact.is_none() && large.scale == scale);
                let (body, footer) = pin_host_layout(full, scale, Some(osk));
                let small = native_pin_layout(body, scale, mode).unwrap();
                let tight = small.compact.unwrap();
                let confirm = tight.confirm(tight.card);
                let rows = if mode == PinInputMode::Numeric { 4.0 } else { 3.0 };
                let grid_top = small.inner.top() + tight.title_h + tight.prompt_h + tight.dots_h
                    + tight.feedback_h + tight.mode_h;
                assert!((grid_top - (confirm.top() - rows * (tight.cell_h + small.gap))).abs() < 0.02);
                assert!(body.contains_rect(small.card) && body.contains_rect(confirm));
                assert!(confirm.bottom() < footer.top() && !osk.intersect(small.card).is_positive());
            }
        }
        assert!(native_pin_layout(Rect::ZERO, 1.5, PinInputMode::Numeric).is_none());
    }

    // A focused PIN cell is not just a white rectangle: the vector View
    // badge and other controller glyphs also use HIGH_EMPHASIS == FOCUS_BG.
    // paint_pin_cell paints the inside GREYNEUTRAL_8 outline at exactly the
    // same rectangle, corner geometry, clip and transform as its focus fill.
    // Pick the actual uniquely outlined key independently of its label clip
    // so a wrong label, clipping or hit geometry still fails the tests below.
    fn painted_pin_focus_rect(shapes: &[egui::epaint::ClippedShape]) -> Rect {
        use super::super::steam_skin::SpPalette;

        let mut focused = shapes.iter().filter_map(|filled| {
            let egui::Shape::Rect(fill) = &filled.shape else { return None; };
            if fill.fill != SpPalette::FOCUS_BG { return None; }
            let outlined = shapes.iter().any(|painted| {
                let egui::Shape::Rect(outline) = &painted.shape else { return false; };
                outline.rect == fill.rect
                    && outline.corner_radius == fill.corner_radius
                    && outline.stroke.color == SpPalette::GREYNEUTRAL_8
                    && outline.stroke.width > 0.0
                    && outline.stroke_kind == StrokeKind::Inside
                    && painted.clip_rect == filled.clip_rect
                    && painted.transform_after_tessellation == filled.transform_after_tessellation
            });
            outlined.then_some(fill.rect)
        });
        let rect = focused.next().expect("a focused PIN cell with its actual outline was painted");
        assert!(focused.next().is_none(), "more than one outlined PIN focus cell was painted");
        rect
    }

    #[test]
    fn m22u_pin_focus_fixture_rejects_earlier_white_glyph_fill() {
        use super::super::steam_skin::SpPalette;
        use egui::epaint::ClippedShape;
        let viewport = Rect::from_min_size(pos2(0., 0.), vec2(320., 240.));
        let glyph = Rect::from_min_size(pos2(18., 32.), vec2(28., 20.));
        let key = Rect::from_min_size(pos2(105., 116.), vec2(92., 48.));
        let shapes = [
            // Same colors and outlines as the View badge and paint_pin_cell.
            ClippedShape::new(viewport, egui::Shape::rect_filled(
                glyph, CornerRadius::same(10), SpPalette::HIGH_EMPHASIS)),
            ClippedShape::new(viewport, egui::Shape::rect_stroke(
                glyph, CornerRadius::same(10), Stroke::new(1., SpPalette::FOCUS_INK), StrokeKind::Middle)),
            // An unrelated matching-color line under a different clip cannot certify the badge.
            ClippedShape::new(glyph, egui::Shape::rect_stroke(
                glyph, CornerRadius::same(10), Stroke::new(1., SpPalette::GREYNEUTRAL_8), StrokeKind::Inside)),
            ClippedShape::new(viewport, egui::Shape::rect_filled(
                key, CornerRadius::same(2), SpPalette::FOCUS_BG)),
            ClippedShape::new(viewport, egui::Shape::rect_stroke(
                key, CornerRadius::same(2), Stroke::new(1., SpPalette::GREYNEUTRAL_8), StrokeKind::Inside)),
        ];
        assert_eq!(shapes.iter().find_map(|s| match &s.shape {
            egui::Shape::Rect(r) if r.fill == SpPalette::FOCUS_BG => Some(r.rect),
            _ => None,
        }), Some(glyph), "the original first-white selector must actually be ambiguous");
        assert_eq!(painted_pin_focus_rect(&shapes), key);
    }

    #[test]
    fn w52_pin_large_type_dock_and_drift_use_the_painted_pad_target() {
        use super::super::steam_ui::{modals::{draw_pin_modal_in, PinHostEntrance, PinModalViewSpec}, settings_paint};

        let full = Rect::from_min_size(pos2(0.0, 0.0), vec2(960.0, 720.0));
        let dock = Rect::from_min_max(pos2(0.0, 480.0), full.max);
        let edge = |pos, pressed| egui::Event::PointerButton {
            pos, pressed, button: egui::PointerButton::Primary, modifiers: egui::Modifiers::NONE,
        };
        let mut type_sizes = Vec::new();
        for pct in [100, 150] {
            let ctx = egui::Context::default();
            settings_paint::publish_native_text_scale(&ctx, pct); // isolated context, no preferences file
            let mut ctrl = PinLockController::unconfigured();
            let mut pad = PinLockModal::open(PinModalPurpose::Unlock, 10);
            assert!(pad.push_digit(0, &ctrl, 10)); // one synthetic token enables Backspace; never submit
            let paint = |focus, docked: bool, events| {
                let mut response = None;
                let mut out = ctx.run_ui(egui::RawInput {
                    screen_rect: Some(full), focused: true, events, ..Default::default()
                }, |ui| {
                    if docked { super::super::osk::reserve_keyboard_rect(ui.ctx(), dock); }
                    let (body, _) = pin_host_layout(full, 1.5, super::super::osk::painted_keyboard_rect(&ctx));
                    let spec = PinModalViewSpec {
                        mandatory: false,
                        purpose: PinModalPurpose::Unlock, confirm_second_stage: false,
                        input_mode: PinInputMode::Numeric, entered_len: 1, focused_cell: focus,
                        locked_out: false, feedback: None, error_shake_elapsed_secs: None,
                        family: paint::GlyphFamily::SteamDeck,
                    };
                    response = Some((body, draw_pin_modal_in(ui, full, body, 1.5, true, &spec,
                        PinHostEntrance { opened_frame: 0, active: true, allow_motion: false, feedback_scroll: 0.0 })));
                });
                crate::test_textures::finish_frame(&ctx, &mut out);
                let (body, (events, ready)) = response.unwrap();
                let selected = painted_pin_focus_rect(&out.shapes);
                let mut size = 0.0;
                for &cell in KeypadCell::GRID.iter().flatten() {
                    let label = match cell {
                        KeypadCell::Digit(d) => PinInputKey::Digit(d).label(),
                        KeypadCell::Backspace => icons::ARROW_LEFT,
                        KeypadCell::Cancel => t!("Cancel"),
                        _ => unreachable!(),
                    };
                    let (text, rect) = out.shapes.iter().find_map(|s| match &s.shape {
                        egui::Shape::Text(t) if t.galley.job.text == label => Some((t, s.clip_rect)),
                        _ => None,
                    }).expect("grid label");
                    assert!(body.contains_rect(rect) && (!docked || !rect.intersect(dock).is_positive()));
                    assert!(!text.galley.elided && rect.expand(0.5)
                        .contains_rect(text.galley.rect.translate(text.pos.to_vec2())));
                    if cell == focus {
                        assert!(rect.min.distance(selected.min) < 0.5 && rect.max.distance(selected.max) < 0.5);
                        size = text.galley.job.sections[0].format.font_id.size;
                    }
                }
                (events, ready, selected, size)
            };
            for docked in [false, true, false] {
                pad.focus = KeypadCell::Digit(7);
                paint(pad.focused_cell(), docked, vec![]);
                let (_, ready, _, size) = paint(pad.focused_cell(), docked, vec![]);
                assert!(ready);
                if docked { type_sizes.push(size); }
                for (motion, wanted) in [(None, KeypadCell::Digit(7)),
                    (Some(Dir::Down), KeypadCell::Backspace), (Some(Dir::Left), KeypadCell::Cancel)] {
                    if let Some(dir) = motion { pad.apply_press(Press::Move(dir), &mut ctrl, 10); }
                    assert_eq!(pad.focused_cell(), wanted);
                    let (_, _, cell, _) = paint(pad.focused_cell(), docked, vec![]);
                    let p = pos2(cell.right() - 1.0, cell.center().y);
                    let gap = pos2(cell.right() + 1.0, p.y);
                    paint(wanted, docked, vec![egui::Event::PointerMoved(p), edge(p, true)]);
                    paint(wanted, docked, vec![egui::Event::PointerMoved(gap)]);
                    assert_eq!(paint(wanted, docked, vec![egui::Event::PointerMoved(p), edge(p, false)]).0.clicked_cell, None,
                        "a small excursion outside the painted key must not type or cancel");
                    let middle = cell.center();
                    paint(wanted, docked, vec![egui::Event::PointerMoved(middle), edge(middle, true)]);
                    assert_eq!(paint(wanted, docked, vec![edge(middle, false)]).0.clicked_cell, Some(wanted));
                }
            }
        }
        assert_eq!(type_sizes.len(), 2);
        assert!(type_sizes[1] > type_sizes[0], "docking must not erase the independent text-size setting");
    }

    #[test]
    fn w52_pin_keyboard_touch_does_not_dismiss_or_rebind_on_undock() {
        use super::super::steam_ui::modals::{PinHostEntrance, PinModalViewSpec, draw_pin_modal_in};
        let full = Rect::from_min_size(pos2(0., 0.), vec2(960., 720.));
        let dock = Rect::from_min_max(pos2(0., 500.), full.max);
        let point = pos2(20., 550.); // Outside the card, inside only the keyboard.
        let touch = |down| egui::Event::PointerButton {
            pos: point, button: egui::PointerButton::Primary, pressed: down, modifiers: egui::Modifiers::NONE,
        };
        let ctx = egui::Context::default();
        let frame = |keyboard: Option<Rect>, events| {
            let mut outcome = None;
            let mut out = ctx.run_ui(egui::RawInput {
                screen_rect: Some(full), focused: true, events, ..Default::default()
            }, |ui| {
                if let Some(rect) = keyboard { super::super::osk::reserve_keyboard_rect(ui.ctx(), rect); }
                let cover = ui.max_rect().intersect(ctx.content_rect()).intersect(ui.clip_rect());
                let (body, _) = pin_host_layout(cover, 1.5, super::super::osk::painted_keyboard_rect(&ctx));
                let spec = PinModalViewSpec { mandatory: false, purpose: PinModalPurpose::Unlock, confirm_second_stage: false,
                    input_mode: PinInputMode::Numeric, entered_len: 0, focused_cell: KeypadCell::Cancel,
                    locked_out: false, feedback: None, error_shake_elapsed_secs: None, family: paint::GlyphFamily::SteamDeck };
                outcome = Some(draw_pin_modal_in(ui, cover, body, 1.5, true, &spec,
                    PinHostEntrance { opened_frame: 0, active: true, allow_motion: false, feedback_scroll: 0.0 }));
            });
            crate::test_textures::finish_frame(&ctx, &mut out);
            assert!(out.shapes.iter().any(|s| matches!(&s.shape, egui::Shape::Rect(r)
                if r.rect == full && r.fill == Color32::from_black_alpha(217))));
            outcome.unwrap()
        };
        frame(Some(dock), vec![]);
        frame(Some(dock), vec![egui::Event::PointerMoved(point), touch(true)]);
        assert_eq!(frame(Some(dock), vec![touch(false)]).0, Default::default());
        frame(Some(dock), vec![touch(true)]);
        assert_eq!(frame(None, vec![touch(false)]).0, Default::default());
        let (intents, ready) = frame(Some(full), vec![]);
        assert!(!ready && intents == Default::default());
    }

    #[test]
    fn w52_pin_painted_keyboard_moves_keypad_and_footer_not_the_veil() {
        use super::super::steam_ui::modals::{PinHostEntrance, PinModalViewSpec, draw_pin_modal_in};

        let full = Rect::from_min_size(pos2(0.0, 0.0), vec2(960.0, 720.0));
        let feedback = "Synthetic multiline status; no credential. ".repeat(24);
        for scale in [1.0_f32, 1.1, 1.2, 1.3, 1.4, 1.5] {
            for mode in [PinInputMode::Numeric, PinInputMode::QuickPin] {
                for at_top in [false, true] {
                    let ctx = egui::Context::default();
                    let keyboard = if at_top {
                        Rect::from_min_max(full.min, pos2(full.right(), 205.0))
                    } else {
                        Rect::from_min_max(pos2(full.left(), 515.0), full.max)
                    };
                    let mut stable = None;
                    for frame in 0..4 {
                        let mut outcome = None;
                        let mut body = Rect::ZERO;
                        let mut footer = Rect::ZERO;
                        let shake = if frame >= 2 { Some(0.04) } else { None };
                        let spec = PinModalViewSpec {
                            mandatory: false,
                            purpose: PinModalPurpose::Unlock, confirm_second_stage: false,
                            input_mode: mode, entered_len: MIN_PIN_LEN, focused_cell: KeypadCell::Confirm,
                            locked_out: false, feedback: Some((&feedback, Color32::RED)),
                            error_shake_elapsed_secs: shake, family: paint::GlyphFamily::SteamDeck,
                        };
                        let mut out = ctx.run_ui(egui::RawInput {
                            screen_rect: Some(full), focused: true, time: Some(0.02 * f64::from(frame)),
                            ..Default::default()
                        }, |ui| {
                            super::super::osk::reserve_keyboard_rect(ui.ctx(), keyboard);
                            let cover = ui.max_rect().intersect(ctx.content_rect()).intersect(ui.clip_rect());
                            (body, footer) = pin_host_layout(cover, scale, super::super::osk::painted_keyboard_rect(&ctx));
                            outcome = Some(draw_pin_modal_in(ui, cover, body, scale, true, &spec,
                                PinHostEntrance { opened_frame: 0, active: true, allow_motion: false,
                                    feedback_scroll: if frame >= 2 { 20.0 } else { 0.0 } }));
                        });
                        crate::test_textures::finish_frame(&ctx, &mut out);
                        let (events, ready) = outcome.expect("painted PIN frame");
                        assert_eq!(events, Default::default());
                        let (clear, back) = pin_footer_targets(footer, scale).unwrap();
                        for rect in [body, clear, back] {
                            assert!(full.contains_rect(rect) && !keyboard.intersect(rect).is_positive());
                        }
                        assert!(out.shapes.iter().any(|s| matches!(&s.shape, egui::Shape::Rect(r)
                            if r.rect == full && r.fill == Color32::from_black_alpha(217))));
                        if !ready { continue; }
                        let confirm = painted_pin_focus_rect(&out.shapes);
                        let label_clip = |label: &str| out.shapes.iter().find_map(|s| match &s.shape {
                            egui::Shape::Text(t) if t.galley.job.text == label => Some(s.clip_rect),
                            _ => None,
                        }).expect("visible control/status text");
                        let confirm_clip = label_clip(&format!("{}  {}", icons::CHECK, t!("Confirm")));
                        assert!(confirm.min.distance(confirm_clip.min) < 0.5 && confirm.max.distance(confirm_clip.max) < 0.5);
                        let status_clip = label_clip(&feedback);
                        let cancel_clip = label_clip(t!("Cancel"));
                        assert!(body.contains_rect(confirm) && body.contains_rect(status_clip));
                        assert!(status_clip.bottom() < cancel_clip.top() && cancel_clip.bottom() < confirm.top());
                        let key = (confirm, cancel_clip, clear, back);
                        assert_eq!(*stable.get_or_insert(key), key, "feedback scroll/shake moved a target");
                    }
                    assert!(stable.is_some());
                }
            }
        }

        // No double reduction when the owner already clipped off the dock. No targets
        // when the keyboard really covers the entire host.
        let half = Rect::from_min_max(full.min, pos2(full.right(), full.center().y));
        let lower = Rect::from_min_max(pos2(full.left(), full.center().y), full.max);
        assert_eq!(pin_host_layout(half, 1.5, Some(lower)), pin_host_layout(half, 1.5, None));
        let (body, footer) = pin_host_layout(full, 1.5, Some(full));
        assert!(!body.is_positive() && pin_footer_targets(footer, 1.5).is_none());
    }

    #[test]
    fn m24r_native_feedback_wraps_in_both_card_sizes_without_moving_keys() {
        let long_wrong = "Falsche PIN. Die verbleibenden Eingabeversuche werden nach dem nächsten Versuch aktualisiert. ".repeat(12);
        let long_cooldown = "Zu viele falsche Eingabeversuche; erneut versuchen nach Ablauf der Wartezeit. ".repeat(12);
        for (size, requested, compact) in [(vec2(640.0, 760.0), 1.0, false), (vec2(310.0, 390.0), 1.5, true)] {
            let ctx = egui::Context::default();
            let viewport = Rect::from_min_size(pos2(0.0, 0.0), size);
            let mut prior = None;
            let attempt = std::time::Instant::now();
            let mut first_text_y = None;
            let mut cooldown_text_y = None;
            let mut stable_keys = None;
            for frame in 0..5 {
                let text = if frame < 2 { &long_wrong } else { &long_cooldown };
                let feedback = if frame < 2 {
                    PinFeedback::WrongAttempts { remaining: 2 }
                } else {
                    PinFeedback::Cooldown { remaining_secs: 11 - frame as u64 }
                };
                let mut area = Rect::NOTHING;
                let mut output = ctx.run_ui(egui::RawInput {
                    screen_rect: Some(viewport), focused: true, ..Default::default()
                }, |ui| {
                    let (screen, footer) = pin_host_layout(ui.max_rect().intersect(ui.clip_rect()).intersect(viewport), requested, None);
                    let layout = native_pin_layout(screen, requested, PinInputMode::Numeric).unwrap();
                    assert_eq!(layout.compact.is_some(), compact);
                    let NativePinLayout { inner, compact, scale, mode_h, gap, cell_h, confirm_h, minimum, .. } = layout;
                    let dot_r = (8.0 * scale).clamp(5.0, 14.0);
                    let y = inner.top() + compact.map_or(62.0 * scale + 2.0 * dot_r + 18.0 * scale,
                        |l| l.title_h + l.prompt_h + l.dots_h);
                    let h = compact.map_or(28.0 * scale, |l| l.feedback_h);
                    area = Rect::from_min_size(pos2(inner.left(), y), vec2(inner.width(), h));
                    let grid_y = area.bottom() + compact.map_or(mode_h + gap, |l| l.mode_h);
                    let available_h = (inner.bottom() - grid_y - confirm_h - gap * 1.5).max(cell_h * 2.0);
                    let key_h = compact.map_or(((available_h - gap * 3.0) / 4.0).min(cell_h).max(MIN_KEYPAD_CELL_PX), |l| l.cell_h);
                    let key_w = ((inner.width() - 2.0 * gap) / 3.0).max(minimum);
                    let keys = std::array::from_fn::<_, 12, _>(|i| Rect::from_min_size(
                        pos2(inner.left() + (i % 3) as f32 * (key_w + gap), grid_y + (i / 3) as f32 * (key_h + gap)),
                        vec2(key_w, key_h),
                    ));
                    assert!(keys.iter().all(|r| r.is_positive() && screen.contains_rect(*r)
                        && !area.intersect(*r).is_positive() && !footer.intersect(*r).is_positive()));
                    assert_eq!(*stable_keys.get_or_insert(keys), keys);
                    // A new request can occupy exactly the old card geometry.
                    if frame == 4 { prior = None; }
                    PinFeedbackPresentation::new(true, Some(feedback), Some(attempt))
                        .reset_if_replaced(&mut prior, &ctx, ui.layer_id());
                    paint_native_pin_feedback(
                        ui, ui.painter(), area, Id::unique("same-native-card"), text, Color32::RED,
                        scale, true, if matches!(frame, 1 | 3) { 24.0 } else { 0.0 },
                    );
                });
                crate::test_textures::finish_frame(&ctx, &mut output);
                let (shape, clip) = output.shapes.iter().find_map(|clipped| {
                    let egui::Shape::Text(shape) = &clipped.shape else { return None };
                    (shape.galley.job.text == *text).then_some((shape, clipped.clip_rect))
                }).expect("unelided status must be available within the scroll region");
                assert_eq!(clip, area);
                assert!(!shape.galley.elided && shape.galley.rows.len() > 1);
                match frame {
                    0 => first_text_y = Some(shape.pos.y),
                    1 => assert!(shape.pos.y < first_text_y.unwrap()),
                    2 => { assert_eq!(shape.pos.y, area.top()); cooldown_text_y = Some(shape.pos.y); }
                    3 => assert!(shape.pos.y < cooldown_text_y.unwrap()),
                    _ => assert_eq!(shape.pos.y, cooldown_text_y.unwrap()),
                }
            }
        }
    }

    #[test]
    fn w52_pin_steam_feedback_and_cancel_focus_have_distinct_clips_at_large_scale() {
        use super::super::steam_skin::SpPalette;
        use super::super::steam_ui::modals::{PinHostEntrance, PinModalViewSpec, draw_pin_modal};

        let full = Rect::from_min_size(pos2(0.0, 0.0), vec2(960.0, 540.0));
        let feedback = "Synthetic long error copy stays in the status region. ".repeat(20);
        for scale in [1.42, 2.07] {
            for mode in [PinInputMode::Numeric, PinInputMode::QuickPin] {
                let ctx = egui::Context::default();
                let spec = PinModalViewSpec {
                    mandatory: false,
                    purpose: PinModalPurpose::VerifyToDisable,
                    confirm_second_stage: false,
                    input_mode: mode,
                    entered_len: 0,
                    focused_cell: KeypadCell::Cancel,
                    locked_out: true,
                    feedback: Some((feedback.as_str(), Color32::RED)),
                    error_shake_elapsed_secs: None,
                    family: paint::GlyphFamily::SteamDeck,
                };

                let mut stable_cancel = None;
                for frame in 0..3 {
                    let mut ready = false;
                    let mut body = Rect::NOTHING;
                    let mut footer = Rect::NOTHING;
                    let mut output = ctx.run_ui(egui::RawInput {
                        screen_rect: Some(full),
                        time: Some(f64::from(frame) * 0.02),
                        focused: true,
                        ..Default::default()
                    }, |ui| {
                        (body, footer) = pin_host_layout(ui.max_rect().intersect(ctx.content_rect()).intersect(ui.clip_rect()), scale, None);
                        let (events, reviewed) = draw_pin_modal(ui, body, scale, true, &spec, PinHostEntrance {
                            opened_frame: 0, active: true, allow_motion: false, feedback_scroll: 14.0,
                        });
                        assert_eq!(events, Default::default());
                        ready = reviewed;
                    });
                    crate::test_textures::finish_frame(&ctx, &mut output);
                    if !ready { continue; }

                    let find_text = |label: &str| output.shapes.iter().find_map(|shape| {
                        let egui::Shape::Text(text) = &shape.shape else { return None };
                        (text.galley.job.text == label).then_some((text, shape.clip_rect))
                    }).expect("painted label must be present");
                    let (_, feedback_clip) = find_text(&feedback);
                    let (cancel_text, cancel_clip) = find_text(t!("Cancel"));
                    let (footer_clear, footer_back) = pin_footer_targets(footer, scale).unwrap();
                    assert!(body.contains_rect(feedback_clip) && body.contains_rect(cancel_clip));
                    assert!(feedback_clip.is_positive() && feedback_clip.bottom() < cancel_clip.top());
                    assert!(cancel_clip.bottom() < footer_clear.top() && cancel_clip.bottom() < footer_back.top());
                    assert!(!cancel_text.galley.elided);
                    assert!(cancel_clip.expand(0.5)
                        .contains_rect(cancel_text.galley.rect.translate(cancel_text.pos.to_vec2())));
                    assert!(output.shapes.iter().any(|shape| matches!(&shape.shape,
                        egui::Shape::Rect(rect) if rect.fill == SpPalette::FOCUS_BG
                            && rect.rect.min.distance(cancel_clip.min) < 0.5
                            && rect.rect.max.distance(cancel_clip.max) < 0.5)));
                    assert_eq!(*stable_cancel.get_or_insert(cancel_clip), cancel_clip,
                        "scrolling feedback must not move the focused Cancel");
                }
                assert!(stable_cancel.is_some(), "Steam Cancel must paint on the settled layout");
            }
        }
    }

    #[test]
    fn m25h_native_and_steam_confirmation_claims_are_single_and_pointer_safe() {
        // Pure presentation witness: no credential or verification operation.
        for mode in [PinInputMode::Numeric, PinInputMode::QuickPin] {
            let focus = if mode == PinInputMode::Numeric { KeypadCell::Confirm } else { KeypadCell::SwitchMode };
            let shortcut = if mode == PinInputMode::Numeric { Press::Y } else { Press::Start };
            let presses = [(shortcut, false), (shortcut, false)];
            let mut pad = PinConfirmOnPaint::new(true, mode, focus, &presses, false);
            assert!(pad.claim_pad(true));
            assert!(!pad.claim_pad(true) && !pad.claim(true));
            let mut touch = PinConfirmOnPaint::new(true, mode, focus, &presses, false);
            touch.block_pending_pointer(true);
            assert!(!touch.claim_pad(true), "unclassified native contact precedes pad submit");
            assert!(!touch.claim_short_feedback(true));
            assert!(touch.claim(true), "ordinary reviewed pointer Confirm retains its own claim");
            assert!(!touch.claim(true));
            let mut changed = PinConfirmOnPaint::new(true, mode, focus, &presses, true);
            assert!(!changed.claim_pad(true) && !changed.claim(true));
            let mut short = PinConfirmOnPaint::new(false, mode, focus, &presses, false);
            assert!(!short.claim_pad(true));
            assert!(!short.claim_short_feedback(false));
            assert!(short.claim_short_feedback(true));
            assert!(!short.claim_short_feedback(true) && !short.claim(true));
        }
    }

    #[test]
    fn m25h_native_cancel_requires_a_current_wholly_outside_contact() {
        // Synthetic coordinates only. A release inside the veil must not
        // reinterpret a drag from the keypad as a Cancel.
        for scale in [1.0, 1.25, 1.5] {
            let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(600.0, 500.0) * scale);
            let card = Rect::from_min_size(pos2(100.0 * scale, 80.0 * scale), vec2(400.0, 320.0) * scale);
            let aim = |a, b| PinPointerAim { hover: None, release: Some(Rect::from_two_pos(a, b)) };
            assert!(aim(pos2(10.0 * scale, 20.0 * scale), pos2(90.0 * scale, 30.0 * scale)).released_outside(screen, card));
            assert!(!aim(card.center(), pos2(90.0 * scale, 30.0 * scale)).released_outside(screen, card));
            assert!(!aim(card.left_top(), pos2(90.0 * scale, 30.0 * scale)).released_outside(screen, card));
            assert!(!aim(pos2(-2.0, 20.0), pos2(30.0, 30.0)).released_outside(screen, card));
            assert!(!PinPointerAim::default().released_outside(screen, card));
        }
    }

    fn m42k_touch(id: u64, phase: egui::TouchPhase, pos: egui::Pos2) -> egui::Event {
        egui::Event::Touch { device_id: egui::TouchDeviceId(1), id: egui::TouchId(id), phase, pos, force: None }
    }
    fn m42k_pointer(pos: egui::Pos2, pressed: bool) -> egui::Event {
        egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE }
    }
    #[derive(Clone, Copy, PartialEq, Eq)]
    enum M42kSecondTouch { None, ReleaseFrame, EarlierFrame }

    fn m42k_contact_replay(secondary: M42kSecondTouch, touch_stream: bool) -> (bool, bool, bool) {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let screen = Rect::from_min_size(pos2(0., 0.), vec2(340., 420.));
        let key = Rect::from_min_size(pos2(40., 70.), vec2(48., 48.));
        let point = key.center();
        let mut tick = 0;
        let mut run = |events: Vec<egui::Event>| {
            tick += 1;
            let mut result = (false, false, false);
            let mut out = ctx.run_ui(egui::RawInput {
                screen_rect: Some(screen), focused: true, events,
                time: Some(tick as f64 * 0.02), ..Default::default()
            }, |ui| {
                let aim = PinPointerAim::sample(ui, "pin-isolated-contact", Id::new("surface"), true);
                let hit = aim.target(ui, screen, key, Id::new("key"), true).1;
                let (multi, clicked) = ui.ctx().input(|i| (i.multi_touch().is_some(), i.pointer.primary_clicked()));
                result = (hit, multi, clicked);
            });
            textures.finish(&mut out);
            result
        };
        run(vec![]);
        let mut down = vec![egui::Event::PointerMoved(point), m42k_pointer(point, true)];
        if touch_stream { down.push(m42k_touch(1, egui::TouchPhase::Start, point)); }
        assert!(!run(down).0);
        let other = point + vec2(2., 2.);
        let second_touch = || [
            m42k_touch(2, egui::TouchPhase::Start, other),
            m42k_touch(2, egui::TouchPhase::End, other),
        ];
        if secondary == M42kSecondTouch::EarlierFrame {
            // The primary remains down while the second touch disappears.
            // A final active-touch count alone cannot invalidate its later tail.
            let (hit, multi, clicked) = run(second_touch().to_vec());
            assert!(!hit && !multi && !clicked);
        }
        let mut up = vec![];
        if secondary == M42kSecondTouch::ReleaseFrame {
            up.extend(second_touch());
        }
        if touch_stream { up.push(m42k_touch(1, egui::TouchPhase::End, point)); }
        up.push(m42k_pointer(point, false));
        let result = run(up);
        // A delayed release cannot start a second action.
        assert!(!run(vec![m42k_pointer(point, false)]).0);
        let mut down = vec![egui::Event::PointerMoved(point), m42k_pointer(point, true)];
        if touch_stream { down.push(m42k_touch(3, egui::TouchPhase::Start, point)); }
        assert!(!run(down).0);
        let mut up = vec![];
        if touch_stream { up.push(m42k_touch(3, egui::TouchPhase::End, point)); }
        up.push(m42k_pointer(point, false));
        assert!(run(up).0, "fresh complete contact must still activate");
        result
    }
    #[test]
    fn m42k_pin_single_contact_and_pointer_interop() {
        let (hit, multi, clicked) = m42k_contact_replay(M42kSecondTouch::None, true);
        assert!(!multi && clicked && hit, "normal paired touch + pointer is exactly one click: {hit} {multi} {clicked}");
        let (hit, multi, clicked) = m42k_contact_replay(M42kSecondTouch::None, false);
        assert!(!multi && clicked && hit, "normal mouse remains one click");
    }
    #[test]
    fn m42k_pin_transient_second_touch_retires_contact() {
        let (hit, multi, clicked) = m42k_contact_replay(M42kSecondTouch::ReleaseFrame, true);
        assert!(!multi && clicked, "fixture must reach same final neutral touch count and primary click: {hit} {multi} {clicked}");
        assert!(!hit, "transient second touch must retire primary contact");
    }

    #[test]
    fn m42k_pin_transient_second_touch_earlier_frame_retires_tail() {
        let (hit, multi, clicked) = m42k_contact_replay(M42kSecondTouch::EarlierFrame, true);
        assert!(!multi && clicked, "fixture must retain a real primary release");
        assert!(!hit, "an earlier transient second touch must retire the later tail");
    }

    #[test]
    fn m42k_pin_transient_second_touch_does_not_select_painted_key() {
        use super::super::steam_ui::{
            modals::{draw_pin_modal_in, PinHostEntrance, PinModalViewSpec},
            settings_paint,
        };
        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(800.0, 600.0));
        for text_pct in [100, 150] {
            for dpr in [1.0, 1.42, 1.5] {
                let ctx = egui::Context::default();
                let mut textures = crate::test_textures::FrameTextures::default();
                ctx.set_pixels_per_point(dpr);
                ui::install_fonts(&ctx);
                paint::set_reduced_motion_ctx(&ctx, true);
                settings_paint::publish_native_text_scale(&ctx, text_pct);
                let (body, _) = pin_host_layout(screen, settings_paint::text_scale_factor(text_pct), None);
                let spec = PinModalViewSpec {
                    mandatory: false,
                    purpose: PinModalPurpose::ConfigureNew,
                    confirm_second_stage: false,
                    input_mode: PinInputMode::Numeric,
                    entered_len: 0,
                    focused_cell: KeypadCell::Digit(1),
                    locked_out: false,
                    feedback: None,
                    error_shake_elapsed_secs: None,
                    family: paint::GlyphFamily::SteamDeck,
                };
                let mut tick = 0;
                let mut run = |events| {
                    tick += 1;
                    let mut result = None;
                    let mut out = ctx.run_ui(egui::RawInput {
                        screen_rect: Some(screen), focused: true, events,
                        time: Some(tick as f64 * 0.02), ..Default::default()
                    }, |ui| {
                        result = Some(draw_pin_modal_in(ui, screen, body, 1.0, true, &spec,
                            PinHostEntrance { opened_frame: 0, active: true, allow_motion: false, feedback_scroll: 0.0 }));
                    });
                    textures.finish(&mut out);
                    (result.unwrap(), out)
                };
                run(vec![]);
                let ((_, ready), out) = run(vec![]);
                assert!(ready);
                let cell = painted_pin_focus_rect(&out.shapes);
                assert!(body.contains_rect(cell));
                let point = cell.center();
                let ((down, _), _) = run(vec![
                    egui::Event::PointerMoved(point), m42k_pointer(point, true),
                    m42k_touch(1, egui::TouchPhase::Start, point),
                ]);
                assert_eq!(down.clicked_cell, None);
                let other = point + vec2(2.0, 2.0);
                let ((ambiguous, _), _) = run(vec![
                    m42k_touch(2, egui::TouchPhase::Start, other),
                    m42k_touch(2, egui::TouchPhase::End, other),
                    m42k_touch(1, egui::TouchPhase::End, point),
                    m42k_pointer(point, false),
                ]);
                assert!(ambiguous.clicked_cell.is_none() && ambiguous.clicked_quick_key.is_none()
                    && !ambiguous.dismissed_outside, "{text_pct}% DPR {dpr}: transient second contact cannot select or dismiss");
                let ((tail, _), _) = run(vec![m42k_pointer(point, false)]);
                assert_eq!(tail.clicked_cell, None);
                let ((fresh_down, _), _) = run(vec![
                    egui::Event::PointerMoved(point), m42k_pointer(point, true),
                    m42k_touch(3, egui::TouchPhase::Start, point),
                ]);
                assert_eq!(fresh_down.clicked_cell, None);
                let ((fresh, _), _) = run(vec![
                    m42k_touch(3, egui::TouchPhase::End, point), m42k_pointer(point, false),
                ]);
                assert_eq!(fresh.clicked_cell, Some(KeypadCell::Digit(1)));
            }
        }
    }

    #[test]
    fn m25h_cooldown_retry_and_held_contact_require_fresh_ui_frame() {
        // Virtual frame numbers and an externally supplied cooldown flag.
        // No PIN, no controller verification, and no account operation.
        let mut reentry = PinCooldownReentry::default();
        let mut held = PinHeldConfirm::default();
        assert_eq!(reentry.present(10, true, false), (true, false));
        assert!(!held.reviewed(10, true, true));
        assert_eq!(reentry.present(11, false, false), (false, true));
        assert!(!held.reviewed(11, false, false), "the pre-expiry contact release is retired");
        assert_eq!(reentry.present(12, false, true), (false, false));
        assert_eq!(reentry.present(12, false, true), (false, false));
        assert_eq!(reentry.present(13, false, false), (true, false));
        assert!(held.reviewed(13, false, false));
        let mut permit = PinConfirmOnPaint::new(true, PinInputMode::Numeric,
            KeypadCell::Confirm, &[], true);
        assert!(!permit.claim(true));
        let mut fresh = PinConfirmOnPaint::new(true, PinInputMode::Numeric,
            KeypadCell::Confirm, &[], false);
        assert!(fresh.claim(true));
        assert!(!fresh.claim(true));
    }

    #[test]
    fn m25h_long_native_labels_stay_in_current_card_at_manual_scales() {
        let text = "A long public action title for the controller keypad";
        for requested in [1.0, 1.25, 1.5] {
            let ctx = egui::Context::default();
            // The production font id is the named bold family, not egui's default.
            ui::install_fonts(&ctx);
            let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(340.0, 420.0));
            let mut rects = None;
            let mut output = ctx.run_ui(egui::RawInput {
                screen_rect: Some(screen), focused: true, ..Default::default()
            }, |ui| {
                let (body, footer) = pin_host_layout(screen, requested, None);
                let layout = native_pin_layout(body, requested, PinInputMode::Numeric).unwrap();
                let NativePinLayout { card, inner, scale, compact, .. } = layout;
                let title = Rect::from_min_size(inner.min,
                    vec2(inner.width(), compact.map_or(28.0 * scale, |l| l.title_h)));
                let label = compact.map_or_else(|| Rect::from_min_size(
                    pos2(inner.left(), inner.bottom() - 48.0), vec2(inner.width(), 48.0)),
                    |l| l.confirm(card));
                assert!(body.contains_rect(title) && body.contains_rect(label));
                assert!(title.bottom() < label.top() && label.bottom() <= footer.top());
                let p = ui.painter().with_clip_rect(body);
                super::super::steam_ui::modals::paint_pin_label(
                    &p, title, text, w::font_bold(22.0 * requested), Color32::WHITE);
                super::super::steam_ui::modals::paint_pin_label(
                    &p, label, text, w::font_bold(17.0 * requested), Color32::WHITE);
                rects = Some([title, label]);
            });
            crate::test_textures::finish_frame(&ctx, &mut output);
            let rects = rects.unwrap();
            for rect in rects {
                assert!(output.shapes.iter().any(|shape| match &shape.shape {
                    egui::Shape::Text(t) => t.galley.job.text == text && !t.galley.elided
                        && t.galley.mesh_bounds.is_positive()
                        && rect.expand(0.5).contains_rect(shape.clip_rect)
                        && rect.expand(0.5).contains_rect(t.galley.rect.translate(t.pos.to_vec2()))
                        && shape.clip_rect.contains_rect(t.galley.mesh_bounds.translate(t.pos.to_vec2())),
                    _ => false,
                }), "full fitted label remains in its own clip at scale {requested}");
            }
        }
    }

    #[test]
    fn w32_pin_numeric_pad_activation_belongs_to_the_painted_focus() {
        let shown = KeypadCell::Digit(0);
        let moved = KeypadCell::Confirm;
        assert!(!pin_focus_reviewed(Press::A, PinInputMode::Numeric, shown, moved));
        assert!(pin_focus_reviewed(Press::A, PinInputMode::Numeric, moved, moved));
        assert!(pin_focus_reviewed(Press::B, PinInputMode::Numeric, shown, moved));
        assert!(pin_focus_reviewed(Press::A, PinInputMode::QuickPin, shown, moved));
    }

    #[test]
    fn m26s_pin_focus_round_trip_cannot_use_the_old_confirm() {
        let mut ctrl = configured_controller("1234"); // anonymous local fixture
        let mut modal = PinLockModal::open(PinModalPurpose::Unlock, 100);
        for _ in 0..MIN_PIN_LEN { assert!(modal.push_digit(9, &ctrl, 100)); }
        modal.focus = KeypadCell::Confirm;
        let painted = modal.focus;
        for presses in [
            [(Press::Move(Dir::Up), false), (Press::Move(Dir::Down), false), (Press::A, false)],
            [(Press::Y, false), (Press::Move(Dir::Up), false), (Press::Move(Dir::Down), false)],
        ] {
            let moved = pin_pad_retargets(modal.input_mode, painted, modal.digits.len(), false, &presses);
            assert!(moved);
            let mut permit = PinConfirmOnPaint::new(true, modal.input_mode, painted, &presses, moved);
            for (press, _) in presses {
                modal.apply_reviewed_pin_press(press, true, &mut permit, &mut ctrl, 100);
            }
            assert_eq!(modal.focus, painted);
            assert_eq!(modal.entered_len(), MIN_PIN_LEN);
            assert_eq!(ctrl.failed_attempts(), 0);
            assert!(!permit.claim(true), "pointer Confirm from this paint was retired too");
        }
        assert!(!pin_pad_retargets(modal.input_mode, painted, modal.digits.len(), false,
            &[(Press::Move(Dir::Down), false)]), "no-op movement is not a focus change");
        assert!(!pin_pad_retargets(PinInputMode::QuickPin, painted, modal.digits.len(), false,
            &[(Press::Move(Dir::Right), false)]), "Quick-PIN Right is the original B token");
        let mut fresh = PinConfirmOnPaint::new(true, modal.input_mode, painted, &[(Press::Y, false)], false);
        modal.apply_reviewed_pin_press(Press::Y, true, &mut fresh, &mut ctrl, 101);
        assert_eq!(ctrl.failed_attempts(), 1, "a fresh attempt still verifies normally");
    }

    #[test]
    fn m26s_pin_mode_edit_and_cancel_retire_old_gestures_without_resetting_cooldown() {
        let mut ctrl = configured_controller("1234"); // anonymous local fixture
        let mut modal = PinLockModal::open(PinModalPurpose::Unlock, 100);
        for now in 100..103 {
            for _ in 0..MIN_PIN_LEN { assert!(modal.push_digit(9, &ctrl, now)); }
            assert_eq!(modal.submit(&mut ctrl, now), PinModalOutcome::Pending);
        }
        assert_eq!(ctrl.failed_attempts(), 3);
        assert_eq!(ctrl.remaining_cooldown_secs(103), 4);
        modal.feed_presses(&[], 10);
        assert_eq!(modal.mandatory_frame_armed(11, true, true), (false, true));
        let old_mode = modal.input_mode;
        modal.apply_press(Press::Select, &mut ctrl, 103);
        assert!(modal.fence_mode_switch(old_mode, 12, true));
        modal.feed_presses(&[(Press::Start, false)], 13);
        assert!(modal.pending_presses.is_empty());
        assert!(modal.clear_batch.blocks_pointer(13, false), "the old release cannot enter the new mode");
        assert_eq!(modal.mandatory_frame_armed(13, true, modal.entry_neutral(13, true)), (false, false));
        assert_eq!(modal.mandatory_frame_armed(14, true, true), (false, true));
        assert_eq!(modal.back_batch(15, false), PinModalOutcome::Cancelled);
        assert_eq!(modal.entered_len(), 0);
        let mut reopened = PinLockModal::open(PinModalPurpose::Unlock, 104);
        reopened.feed_presses(&[(Press::Y, false), (Press::A, false)], 16);
        assert!(reopened.pending_presses.is_empty() && reopened.digits.is_empty());
        assert_eq!(ctrl.failed_attempts(), 3);
        assert_eq!(ctrl.remaining_cooldown_secs(104), 3);
        assert!(ctrl.is_configured());
    }

    #[test]
    fn steam_pin_host_numeric_b_cancels_without_verification() {
        let now = 100_u64;
        let mut controller = PinLockController::unconfigured();
        let mut modal = PinLockModal::open(PinModalPurpose::Unlock, now);
        assert!(modal.push_digit(1, &controller, now));
        assert!(modal.push_digit(2, &controller, now));

        let (outcome, _) = modal.apply_press(Press::B, &mut controller, now);
        assert_eq!(outcome, PinModalOutcome::Cancelled);
        assert_eq!(modal.entered_len(), 0);
        assert!(!controller.is_configured());
    }

    #[test]
    fn quick_pin_keeps_the_b_symbol_and_physical_b_always_cancels() {
        let now = 100_u64;
        let mut controller = PinLockController::unconfigured();
        let mut modal = PinLockModal::open(PinModalPurpose::Unlock, now);
        modal.set_input_mode(PinInputMode::QuickPin);

        let (outcome, _) = modal.apply_press(Press::Move(Dir::Right), &mut controller, now);
        assert_eq!(outcome, PinModalOutcome::Pending);
        assert_eq!(modal.digits.as_slice(), &[PinInputKey::B]);
        let (outcome, _) = modal.apply_press(Press::B, &mut controller, now);
        assert_eq!(outcome, PinModalOutcome::Cancelled);
        assert_eq!(modal.entered_len(), 0);
        assert!(!controller.is_configured());
    }

    #[test]
    fn steam_pin_host_outside_cancellation_takes_priority_and_unarmed_does_nothing() {
        use super::super::steam_ui::modals::PinModalDrawEvents;
        let mut ctrl = PinLockController::unconfigured();
        let mut modal = PinLockModal::open(PinModalPurpose::Unlock, 100);
        assert!(modal.push_digit(1, &ctrl, 100));
        let combined = PinModalDrawEvents {
            dismissed_outside: true,
            hovered_cell: Some(KeypadCell::Confirm),
            clicked_cell: Some(KeypadCell::Confirm),
            clicked_quick_key: Some(PinInputKey::B),
        };
        let (outcome, cue) = modal.apply_steam_pin_pointer(combined, false, &mut ctrl, 100);
        assert_eq!(outcome, PinModalOutcome::Pending);
        assert!(cue.is_none());
        assert_eq!(modal.entered_len(), 1);
        assert_ne!(modal.focus, KeypadCell::Confirm);

        let (outcome, cue) = modal.apply_steam_pin_pointer(combined, true, &mut ctrl, 100);
        assert_eq!(outcome, PinModalOutcome::Cancelled);
        assert!(matches!(cue, Some(Cue::Back)));
        assert_eq!(modal.entered_len(), 0);
        assert!(!ctrl.is_configured());
    }

    #[test]
    fn w52_m28o_app_overlay_cover_retires_draft_and_fences_repeated_input() {
        assert!(!pin_app_surface_covered(false, false, false));
        assert!(pin_app_surface_covered(true, false, false));
        assert!(pin_app_surface_covered(false, true, false));
        assert!(pin_app_surface_covered(false, false, true));

        let mut ctrl = PinLockController::unconfigured();
        let mut modal = PinLockModal::open(PinModalPurpose::ConfigureNew, 100);
        assert!(!modal.observe_entry_visibility(10, !pin_app_surface_covered(false, false, false)));
        modal.feed_presses(&[], 10);
        assert_eq!(modal.mandatory_frame_armed(11, true, true), (false, true));
        for d in [4, 3, 2, 1] {
            assert!(modal.push_digit(d, &ctrl, 100));
        }
        assert_eq!(modal.submit(&mut ctrl, 100), PinModalOutcome::Pending);
        assert!(matches!(modal.stage, ConfigureStage::ConfirmSecond { .. }));
        assert!(modal.push_digit(4, &ctrl, 101));

        // Covering the PIN modal with a top-level launch popup or overlay must
        // wipe both setup stages and fence repeated input until a quiet frame.
        assert!(modal.observe_entry_visibility(12, !pin_app_surface_covered(false, true, false)));
        assert_eq!(modal.entered_len(), 0);
        assert!(matches!(modal.stage, ConfigureStage::EnterFirst));
        assert!(modal.mandatory_input_fenced);

        modal.feed_presses(&[(Press::A, false), (Press::Y, false)], 13);
        assert!(modal.pending_presses.is_empty());
        assert!(!modal.observe_entry_visibility(13, !pin_app_surface_covered(false, true, false)));
        assert_eq!(modal.mandatory_frame_armed(13, false, false), (false, false));

        // Uncovering still keeps held/repeated presses fenced until neutral.
        assert!(!modal.observe_entry_visibility(14, !pin_app_surface_covered(false, false, false)));
        modal.feed_presses(&[(Press::A, false)], 14);
        assert!(modal.pending_presses.is_empty());
        assert_eq!(modal.mandatory_frame_armed(14, true, modal.entry_neutral(14, true)), (false, false));
        assert_eq!(modal.mandatory_frame_armed(15, true, modal.entry_neutral(15, true)), (false, true));
        assert_eq!(modal.mandatory_frame_armed(16, true, true), (true, false));
        assert!(!ctrl.is_configured());
    }

    #[test]
    fn w52_m28o_wrong_attempt_scroll_resets_even_on_same_clock_tick_but_cooldown_tick_keeps_scroll() {
        let ctx = egui::Context::default();
        let layer = egui::LayerId::new(egui::Order::Middle, Id::new("m28o-feedback"));
        let key = Id::new(("bp-pin-feedback-offset", layer));
        let same_tick = std::time::Instant::now();
        let mut prev = None;

        PinFeedbackPresentation::new(true, Some(PinFeedback::WrongAttempts { remaining: 2 }), Some(same_tick))
            .reset_if_replaced(&mut prev, &ctx, layer);
        ctx.data_mut(|d| d.insert_temp(key, (Id::new("attempt-1"), 42.0_f32)));

        // Next failed attempt on the same monotonic tick still resets scroll.
        PinFeedbackPresentation::new(true, Some(PinFeedback::WrongAttempts { remaining: 1 }), Some(same_tick))
            .reset_if_replaced(&mut prev, &ctx, layer);
        assert!(ctx.data(|d| d.get_temp::<(Id, f32)>(key)).is_none());

        // Cooldown countdown ticks preserve the user's scroll position.
        PinFeedbackPresentation::new(true, Some(PinFeedback::Cooldown { remaining_secs: 5 }), Some(same_tick))
            .reset_if_replaced(&mut prev, &ctx, layer);
        ctx.data_mut(|d| d.insert_temp(key, (Id::new("cooldown"), 36.0_f32)));
        PinFeedbackPresentation::new(true, Some(PinFeedback::Cooldown { remaining_secs: 4 }), Some(same_tick))
            .reset_if_replaced(&mut prev, &ctx, layer);
        assert_eq!(ctx.data(|d| d.get_temp::<(Id, f32)>(key)), Some((Id::new("cooldown"), 36.0_f32)));
    }

    #[test]
    fn m29r_pin_mandatory_paints_clear_and_cancel_keeps_the_challenge() {
        use super::super::steam_ui::modals::{PinHostEntrance, draw_pin_modal};
        use super::super::system::family_pin::MandatoryPinTrigger;

        let full = Rect::from_min_size(pos2(0.0, 0.0), vec2(1040.0, 630.0));
        let footer = Rect::from_min_size(pos2(0.0, 570.0), vec2(1040.0, 60.0));
        for mode in [PinInputMode::Numeric, PinInputMode::QuickPin] {
            for steam in [false, true] {
                for mandatory in [false, true] {
                    let mut ctrl = configured_controller("1234");
                    let scope = PinSessionScope::new(Some(17), 5).unwrap();
                    let mut modal = if mandatory {
                        assert!(ctrl.engage_mandatory(MandatoryPinTrigger::Wake, Some(scope)));
                        PinLockModal::open_mandatory(ctrl.mandatory_challenge().unwrap(), 100)
                    } else {
                        PinLockModal::open(PinModalPurpose::Unlock, 100)
                    };
                    let challenge = ctrl.mandatory_challenge();
                    if mode == PinInputMode::QuickPin { modal.toggle_input_mode(); }
                    modal.focus = KeypadCell::Cancel;
                    let key = if mode == PinInputMode::Numeric { PinInputKey::Digit(9) } else { PinInputKey::A };
                    assert!(modal.push_key(key, &ctrl, 100));
                    let spec = modal.steam_view_spec(false, None, None, paint::GlyphFamily::SteamDeck);
                    assert_eq!(spec.mandatory, mandatory);
                    assert_eq!(spec.input_mode, mode);
                    assert_eq!(spec.focused_cell, KeypadCell::Cancel);
                    let ctx = egui::Context::default();
                    let mut textures = crate::test_textures::FrameTextures::default();
                    let mut reviewed = false;
                    for frame in 0..3 {
                        let mut out = ctx.run_ui(egui::RawInput {
                            screen_rect: Some(full), time: Some(f64::from(frame) * 0.1),
                            focused: true, ..Default::default()
                        }, |ui| {
                            if steam {
                                let (_, drawn) = draw_pin_modal(ui, full, 1.42, false, &spec, PinHostEntrance {
                                    opened_frame: 0, active: true, allow_motion: false, feedback_scroll: 0.0,
                                });
                                reviewed = drawn;
                            } else {
                                let layout = native_pin_layout(full, 1.42, mode).unwrap();
                                let rect = Rect::from_center_size(layout.inner.center(), vec2(160.0, 48.0));
                                modal.paint_native_pin_key_label(ui.painter(), rect, KeypadCell::Cancel, 1.42, Color32::WHITE);
                                reviewed = true;
                            }
                        });
                        textures.with_frame(&mut out, |frame, output| {
                            for entry in ctx.tessellate(output.shapes.clone(), output.pixels_per_point) {
                                if let egui::epaint::Primitive::Mesh(mesh) = entry.primitive {
                                    let image = frame.image(mesh.texture_id).expect("rendered mesh needs a live texture");
                                    assert!(!image.pixels.is_empty());
                                }
                            }
                        });
                        if !reviewed { continue; }
                        let has_label = |label: &str| out.shapes.iter().any(|shape| {
                            matches!(&shape.shape, egui::Shape::Text(text) if text.galley.job.text == label)
                        });
                        assert_eq!(has_label(t!("Clear")), mandatory);
                        assert_eq!(has_label(t!("Cancel")), !mandatory);
                    }
                    assert!(reviewed, "must reach the real painter");
                    let (left, right) = pin_footer_action_targets(footer, 1.42, mandatory);
                    assert_eq!(left.is_none(), mandatory);
                    assert_eq!(right == Some(footer), mandatory);
                    let (outcome, _) = modal.activate_cell(KeypadCell::Cancel, &mut ctrl, 100);
                    assert_eq!(modal.entered_len(), 0);
                    assert_eq!(outcome, if mandatory { PinModalOutcome::Pending } else { PinModalOutcome::Cancelled });
                    assert_eq!(ctrl.mandatory_required(), mandatory);
                    assert_eq!(ctrl.mandatory_challenge(), challenge);
                    assert_eq!(ctrl.state(), PinLockState::Locked);
                }
            }
        }
    }

    #[test]
    fn w53_mandatory_pin_device_copy_and_clock_readback_in_real_modal() {
        use super::super::steam_ui::{modals, settings_paint};
        use super::super::system::family_pin::MandatoryPinTrigger;
        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(1280.0, 800.0));
        for lang in [i18n::Lang::English, i18n::Lang::SimplifiedChinese] {
            crate::builtin::with_language(lang, || {
                for pct in [100, 150] {
                    for steam in [false, true] {
                        let mut ctrl = configured_controller("1234"); // synthetic only
                        let scope = PinSessionScope::new(Some(17), 5).unwrap();
                        assert!(ctrl.engage_mandatory(MandatoryPinTrigger::Wake, Some(scope)));
                        let challenge = ctrl.mandatory_challenge().unwrap();
                        let mut modal = PinLockModal::open_mandatory(challenge, 100);
                        for now in [100, 101, 102] {
                            for _ in 0..MIN_PIN_LEN { assert!(modal.push_digit(9, &ctrl, now)); }
                            assert_eq!(modal.submit(&mut ctrl, now), PinModalOutcome::Pending);
                        }
                        let PinLockState::CooldownUntil(until) = ctrl.state() else { panic!("fixture must be cooling down"); };
                        let ctx = egui::Context::default();
                        let mut textures = crate::test_textures::FrameTextures::default();
                        ui::install_fonts(&ctx);
                        settings_paint::publish_native_text_scale(&ctx, pct);
                        let device_label = t!("Lock screen");
                        let family_label = t!("Unlock Family View");
                        assert_ne!(device_label, family_label);
                        let ordinary = PinLockModal::open(PinModalPurpose::Unlock, 100);
                        assert_eq!(ordinary.unlock_notice(), family_label);
                        assert_eq!(modal.unlock_notice(), format!("{device_label} · {}", t!("Unlocked")));

                        for (n, now) in [until - 3, 0, 1, until - 1].into_iter().enumerate() {
                            let expected = if now == 0 || now == 1 {
                                format!("{} · {}: {}", t!("PIN configured · Locked"),
                                    t!("Countdown timer"), t!("Unavailable"))
                            } else {
                                t!("Too many incorrect attempts. Try again in {secs}s.", secs = until - now)
                            };
                            let mut out = ctx.run_ui(egui::RawInput {
                                screen_rect: Some(screen), time: Some(n as f64 / 10.0),
                                focused: true, ..Default::default()
                            }, |ui| {
                                let remaining = modal.refresh_cooldown_feedback(&ctrl, now, ui.ctx());
                                assert!(remaining > 0);
                                let (msg, color) = modal.feedback_for_paint(
                                    now, Color32::RED, Color32::BLUE, Color32::WHITE, steam,
                                ).unwrap();
                                assert_eq!(msg, expected);
                                if steam {
                                    let spec = modal.steam_view_spec(remaining > 0, Some((&msg, color)),
                                        None, paint::GlyphFamily::SteamDeck);
                                    assert!(spec.locked_out);
                                    let (events, _) = modals::draw_pin_modal(ui, screen, 1.42, false, &spec,
                                        modals::PinHostEntrance { opened_frame: 0, active: true,
                                            allow_motion: false, feedback_scroll: 0.0 });
                                    assert!(events.clicked_cell.is_none() && events.clicked_quick_key.is_none());
                                } else {
                                    let layout = native_pin_layout(screen, 1.42, PinInputMode::Numeric).unwrap();
                                    let title = Rect::from_min_size(layout.inner.min, vec2(layout.inner.width(), 45.0));
                                    modal.paint_native_title(ui.painter(), title, 1.42, Color32::WHITE);
                                    ordinary.paint_native_title(ui.painter(), title.translate(vec2(0.0, 55.0)),
                                        1.42, Color32::WHITE);
                                    let feedback = Rect::from_min_size(title.min + vec2(0.0, 110.0),
                                        vec2(layout.inner.width(), 75.0));
                                    paint_native_pin_feedback(ui, ui.painter(), feedback,
                                        Id::new("w53-pin-clock"), &msg, color, 1.42, false, 0.0);
                                }
                            });
                            textures.finish(&mut out);
                            let has = |text: &str| out.shapes.iter().any(|shape|
                                matches!(&shape.shape, egui::Shape::Text(s) if s.galley.job.text.contains(text)));
                            assert!(has(device_label));
                            assert_eq!(has(family_label), !steam);
                            assert!(has(&expected));
                            assert!(!modal.push_digit(1, &ctrl, now));
                            assert_eq!(modal.back_batch(10 + n as u64, false), PinModalOutcome::Pending);
                            assert_eq!(ctrl.mandatory_challenge(), Some(challenge));
                            assert_eq!(ctrl.state(), PinLockState::CooldownUntil(until));
                        }
                    }
                }
            });
        }
    }

    #[test]
    fn w52_m28o_mandatory_cancel_during_cooldown_keeps_safe_cancel_focus() {
        use super::super::system::family_pin::{MandatoryPinTrigger, PinLockState};
        let mut ctrl = configured_controller("1234"); // synthetic local fixture only
        let scope = PinSessionScope::new(Some(17), 5).unwrap();
        assert!(ctrl.engage_mandatory(MandatoryPinTrigger::Wake, Some(scope)));
        let challenge = ctrl.mandatory_challenge().unwrap();
        let mut modal = PinLockModal::open_mandatory(challenge, 100);
        for now in [100, 101, 102] {
            for _ in 0..MIN_PIN_LEN {
                assert!(modal.push_digit(9, &ctrl, now));
            }
            assert_eq!(modal.submit(&mut ctrl, now), PinModalOutcome::Pending);
        }
        assert!(matches!(ctrl.state(), PinLockState::CooldownUntil(_)));
        assert_eq!(modal.back_batch(10, false), PinModalOutcome::Pending);
        modal.keep_focus_visible(true);
        assert_eq!(modal.focused_cell(), KeypadCell::Cancel);
        assert!(modal.mandatory_input_fenced);
        assert_eq!(ctrl.mandatory_challenge(), Some(challenge));
    }

    #[test]
    fn m29h_pin_modal_text_scale_touch_feedback_and_cancel_fence() {
        use super::super::BigPicture;
        use super::super::steam_ui::{
            modals::{PinHostEntrance, PinModalDrawEvents, PinModalViewSpec, draw_pin_modal_in},
            settings_paint,
        };

        let cases = [
            (
                "de",
                i18n::Lang::English,
                "Falsche PIN. Bitte prüfen Sie Ihre Eingabe und versuchen Sie es nach der Sperrzeit erneut. ".repeat(12),
                "Abbrechen",
                "Eingabe löschen",
            ),
            (
                "ja",
                i18n::Lang::English,
                "間違ったPINが入力されました。残り試行回数を確認して再度入力してください。".repeat(12),
                "キャンセル",
                "クリア",
            ),
            (
                "zh",
                i18n::Lang::SimplifiedChinese,
                "PIN 码不正确。请核对已输入的数字并在冷却结束后重试。".repeat(12),
                "取消",
                "清除",
            ),
        ];

        // 1. Unified native_text_scale_pct across title, prompt, mode bar, Confirm, and footer
        //    at 100%-150% across DE/JA/ZH and 800x600 / 1280x720.
        for vp_size in [vec2(800.0, 600.0), vec2(1280.0, 720.0)] {
            let full = Rect::from_min_size(pos2(0.0, 0.0), vp_size);
            for (tag, lang, feedback, cancel_lbl, clear_lbl) in &cases {
                crate::builtin::with_language(*lang, || {
                    let mut recorded: Vec<[f32; 5]> = Vec::new();
                    for pct in [100_u8, 125, 150] {
                        let ctx = egui::Context::default();
                        let mut textures = crate::test_textures::FrameTextures::default();
                        ui::install_fonts(&ctx);
                        paint::set_reduced_motion_ctx(&ctx, true);
                        settings_paint::publish_native_text_scale(&ctx, pct);
                        let footer_scale = settings_paint::text_scale_factor(pct);
                        let (body, footer) = pin_host_layout(full, footer_scale, None);
                        let (clear_rect, back_rect) = pin_footer_targets(footer, 1.0).unwrap();
                        let spec = PinModalViewSpec {
                            mandatory: false,
                            purpose: PinModalPurpose::Unlock,
                            confirm_second_stage: false,
                            input_mode: PinInputMode::Numeric,
                            entered_len: MIN_PIN_LEN,
                            focused_cell: KeypadCell::Confirm,
                            locked_out: false,
                            feedback: Some((feedback.as_str(), Color32::RED)),
                            error_shake_elapsed_secs: None,
                            family: paint::GlyphFamily::SteamDeck,
                        };
                        let mut settled_ready = false;
                        let mut footer_font_size = 0.0_f32;
                        let mut final_out = None;
                        for frame in 0..2 {
                            let mut out = ctx.run_ui(egui::RawInput {
                                screen_rect: Some(full),
                                time: Some(f64::from(frame) * 0.02),
                                focused: true,
                                ..Default::default()
                            }, |ui| {
                                let (_, ready) = draw_pin_modal_in(
                                    ui, full, body, 1.0, true, &spec,
                                    PinHostEntrance {
                                        opened_frame: 0,
                                        active: true,
                                        allow_motion: false,
                                        feedback_scroll: 0.0,
                                    },
                                );
                                settled_ready = ready;
                                let back_text_rect = back_rect.shrink2(vec2(4.0, 1.0));
                                let clear_text_rect = clear_rect.shrink2(vec2(4.0, 1.0));
                                let back_galley = pin_footer_galley(
                                    ui.painter(), back_text_rect, cancel_lbl, "B / Esc", 1.0, Color32::WHITE,
                                );
                                let clear_galley = pin_footer_galley(
                                    ui.painter(), clear_text_rect, clear_lbl, "L3 / Del", 1.0, Color32::WHITE,
                                );
                                assert!(
                                    back_galley.size().y <= back_text_rect.height()
                                        && back_galley.size().x <= back_text_rect.width() + 0.5,
                                    "{tag} @{vp_size:?} {pct}% back footer overflow"
                                );
                                assert!(
                                    clear_galley.size().y <= clear_text_rect.height()
                                        && clear_galley.size().x <= clear_text_rect.width() + 0.5,
                                    "{tag} @{vp_size:?} {pct}% clear footer overflow"
                                );
                                footer_font_size = back_galley.job.sections[0].format.font_id.size;
                            });
                            textures.finish(&mut out);
                            final_out = Some(out);
                        }
                        assert!(settled_ready, "PIN modal must settle on frame 1 ({tag} @{vp_size:?} {pct}%)");
                        let out = final_out.unwrap();
                        let find_text = |wanted: &str| {
                            out.shapes.iter().find_map(|s| match &s.shape {
                                egui::Shape::Text(t) if t.galley.job.text == wanted => Some((t, s.clip_rect)),
                                _ => None,
                            }).unwrap_or_else(|| panic!("missing `{wanted}` ({tag} @{vp_size:?} {pct}%)"))
                        };
                        let confirm_label = format!("{}  {}", icons::CHECK, t!("Confirm"));
                        let (title_t, title_clip) = find_text(t!("Unlock Family View"));
                        let (prompt_t, prompt_clip) = find_text(pin_purpose_prompt(
                            PinModalPurpose::Unlock, false, PinInputMode::Numeric,
                        ));
                        let (mode_t, mode_clip) = find_text(PinInputMode::Numeric.label());
                        let (confirm_t, confirm_clip) = find_text(&confirm_label);
                        let (fb_t, fb_clip) = find_text(feedback);
                        for (name, text, clip) in [
                            ("title", title_t, title_clip),
                            ("prompt", prompt_t, prompt_clip),
                            ("mode", mode_t, mode_clip),
                            ("confirm", confirm_t, confirm_clip),
                        ] {
                            assert!(!text.galley.elided, "{name} must not elide ({tag} @{vp_size:?} {pct}%)");
                            assert!(body.contains_rect(clip), "{name} clip outside body ({tag} @{vp_size:?} {pct}%)");
                            assert!(
                                clip.expand(0.5).contains_rect(text.galley.rect.translate(text.pos.to_vec2())),
                                "{name} text overflows clip ({tag} @{vp_size:?} {pct}%)"
                            );
                        }
                        assert!(body.contains_rect(fb_clip) && fb_t.galley.size().y > fb_clip.height());
                        assert!(fb_clip.bottom() < confirm_clip.top());
                        recorded.push([
                            title_t.galley.job.sections[0].format.font_id.size,
                            prompt_t.galley.job.sections[0].format.font_id.size,
                            mode_t.galley.job.sections[0].format.font_id.size,
                            confirm_t.galley.job.sections[0].format.font_id.size,
                            footer_font_size,
                        ]);
                    }
                    let labels = ["title", "prompt", "mode", "confirm", "footer"];
                    for (idx, name) in labels.into_iter().enumerate() {
                        assert!(
                            recorded[1][idx] > recorded[0][idx] && recorded[2][idx] > recorded[0][idx],
                            "{name} must scale up at 125%/150% vs 100% ({tag} @{vp_size:?}): {:?}",
                            recorded.iter().map(|r| r[idx]).collect::<Vec<_>>()
                        );
                    }
                });
            }
        }

        // 2. Native Event::Touch scrolling on paint_pin_feedback + PinPointerAim key-hit mutex.
        let touch_ev = |id: u64, phase: egui::TouchPhase, pos: egui::Pos2| egui::Event::Touch {
            device_id: egui::TouchDeviceId(1),
            id: egui::TouchId(id),
            phase,
            pos,
            force: None,
        };
        let ptr_ev = |pos: egui::Pos2, pressed: bool| egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        };
        for vp_size in [vec2(800.0, 600.0), vec2(1280.0, 720.0)] {
            let full = Rect::from_min_size(pos2(0.0, 0.0), vp_size);
            let feedback = &cases[0].2;
            let ctx = egui::Context::default();
            let mut textures = crate::test_textures::FrameTextures::default();
            ui::install_fonts(&ctx);
            paint::set_reduced_motion_ctx(&ctx, true);
            settings_paint::publish_native_text_scale(&ctx, 150);
            let (body, _) = pin_host_layout(full, 1.5, None);
            let spec = PinModalViewSpec {
                mandatory: false,
                purpose: PinModalPurpose::Unlock,
                confirm_second_stage: false,
                input_mode: PinInputMode::Numeric,
                entered_len: MIN_PIN_LEN,
                focused_cell: KeypadCell::Confirm,
                locked_out: false,
                feedback: Some((feedback.as_str(), Color32::RED)),
                error_shake_elapsed_secs: None,
                family: paint::GlyphFamily::SteamDeck,
            };
            let mut tick = 0_u32;
            let mut run_pin = |events: Vec<egui::Event>| {
                tick += 1;
                let mut drawn = (PinModalDrawEvents::default(), false);
                let mut offset = 0.0_f32;
                let mut out = ctx.run_ui(egui::RawInput {
                    screen_rect: Some(full),
                    time: Some(f64::from(tick) * 0.02),
                    focused: true,
                    events,
                    ..Default::default()
                }, |ui| {
                    drawn = draw_pin_modal_in(
                        ui, full, body, 1.0, true, &spec,
                        PinHostEntrance {
                            opened_frame: 0,
                            active: true,
                            allow_motion: false,
                            feedback_scroll: 0.0,
                        },
                    );
                    let key = Id::new(("bp-pin-feedback-offset", ui.layer_id()));
                    offset = ui.ctx().data(|d| d.get_temp::<(Id, f32)>(key)).map_or(0.0, |(_, y)| y);
                });
                textures.finish(&mut out);
                (drawn, offset, out)
            };
            let _ = run_pin(vec![]);
            let ((_, ready), initial_offset, settled_out) = run_pin(vec![]);
            assert!(ready && initial_offset == 0.0);
            let fb_clip = settled_out.shapes.iter().find_map(|s| match &s.shape {
                egui::Shape::Text(t) if t.galley.job.text == *feedback => Some(s.clip_rect),
                _ => None,
            }).expect("settled feedback clip");
            let confirm_rect = painted_pin_focus_rect(&settled_out.shapes);
            let fb_start = fb_clip.center();
            let fb_drag = pos2(fb_start.x, fb_start.y - 36.0);
            let confirm_c = confirm_rect.center();

            // Touch starts on feedback, swipes upward to scroll, drags onto Confirm and releases:
            // feedback must scroll and Confirm / outside dismiss must stay suppressed.
            let ((ev_start, _), _, _) = run_pin(vec![
                egui::Event::PointerMoved(fb_start),
                ptr_ev(fb_start, true),
                touch_ev(1, egui::TouchPhase::Start, fb_start),
            ]);
            assert_eq!(ev_start, PinModalDrawEvents::default());
            let ((ev_move, _), scrolled_offset, _) = run_pin(vec![
                egui::Event::PointerMoved(fb_drag),
                touch_ev(1, egui::TouchPhase::Move, fb_drag),
            ]);
            assert!(scrolled_offset > 0.0, "native Event::Touch must scroll PIN feedback @{vp_size:?}");
            assert_eq!(ev_move, PinModalDrawEvents::default());
            let ((ev_end, _), _, _) = run_pin(vec![
                egui::Event::PointerMoved(confirm_c),
                touch_ev(1, egui::TouchPhase::Move, confirm_c),
                touch_ev(1, egui::TouchPhase::End, confirm_c),
                ptr_ev(confirm_c, false),
            ]);
            assert_eq!(ev_end.clicked_cell, None, "feedback touch drag ending on Confirm must not click");
            assert!(!ev_end.dismissed_outside);
            // Delayed trailing primary release must also remain fenced.
            let ((ev_tail, _), _, _) = run_pin(vec![ptr_ev(confirm_c, false)]);
            assert_eq!(ev_tail.clicked_cell, None);
            // A fresh complete tap on Confirm still works afterwards.
            let ((ev_fresh_down, _), _, _) = run_pin(vec![
                egui::Event::PointerMoved(confirm_c),
                ptr_ev(confirm_c, true),
                touch_ev(2, egui::TouchPhase::Start, confirm_c),
            ]);
            assert_eq!(ev_fresh_down.clicked_cell, None);
            let ((ev_fresh_up, _), _, _) = run_pin(vec![
                touch_ev(2, egui::TouchPhase::End, confirm_c),
                ptr_ev(confirm_c, false),
            ]);
            assert_eq!(ev_fresh_up.clicked_cell, Some(KeypadCell::Confirm));

            // Feedback touch drag ending outside card on scrim must not dismiss modal.
            let outside = pos2(8.0, 8.0);
            let _ = run_pin(vec![
                egui::Event::PointerMoved(fb_start),
                ptr_ev(fb_start, true),
                touch_ev(3, egui::TouchPhase::Start, fb_start),
            ]);
            let ((ev_out, _), _, _) = run_pin(vec![
                egui::Event::PointerMoved(outside),
                touch_ev(3, egui::TouchPhase::Move, outside),
                touch_ev(3, egui::TouchPhase::End, outside),
                ptr_ev(outside, false),
            ]);
            assert!(!ev_out.dismissed_outside && ev_out.clicked_cell.is_none());
        }

        // 3. Cancelled exit path retires pending PIN input, clears PinPointerAim, and stops dragging.
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(800.0, 600.0));
        let drag_rect = Rect::from_min_size(pos2(40.0, 40.0), vec2(220.0, 120.0));
        let p0 = drag_rect.center();
        let p1 = pos2(p0.x, p0.y + 12.0);
        let p2 = pos2(p0.x, p0.y + 24.0);
        let mut bp = BigPicture::default();
        bp.queued.push(Press::A);
        bp.modal_keys.push((egui::Key::Enter, egui::Modifiers::NONE));
        bp.pin_input_boundary = false;
        let mut modal = PinLockModal::open(PinModalPurpose::Unlock, 100);
        let drag_id = Id::new("m29h-underlying-drag");
        let aim_surface = Id::new("m29h-cancel-fence-aim");

        // Warmup frame: register drag_rect in egui's hit-test tree before pointer down.
        let mut out = ctx.run_ui(egui::RawInput {
            screen_rect: Some(screen),
            time: Some(0.01),
            focused: true,
            ..Default::default()
        }, |ui| {
            let _ = ui.interact(drag_rect, drag_id, Sense::drag());
        });
        textures.finish(&mut out);

        // Frame 0: pointer down starts drag + arms PinPointerAim.
        let mut out = ctx.run_ui(egui::RawInput {
            screen_rect: Some(screen),
            time: Some(0.02),
            focused: true,
            events: vec![egui::Event::PointerMoved(p0), ptr_ev(p0, true)],
            ..Default::default()
        }, |ui| {
            let _ = ui.interact(drag_rect, drag_id, Sense::drag());
            let _ = PinPointerAim::sample(ui, "bp-pin-steam-contact", aim_surface, true);
        });
        textures.finish(&mut out);

        // Frame 1: pointer moves (drag is live), then Cancelled exit runs finish_back_batch.
        let mut was_dragged = false;
        let mut cancel_outcome = PinModalOutcome::Pending;
        let mut out = ctx.run_ui(egui::RawInput {
            screen_rect: Some(screen),
            time: Some(0.04),
            focused: true,
            events: vec![egui::Event::PointerMoved(p1)],
            ..Default::default()
        }, |ui| {
            was_dragged = ui.interact(drag_rect, drag_id, Sense::drag()).dragged();
            let _ = PinPointerAim::sample(ui, "bp-pin-steam-contact", aim_surface, true);
            let frame_nr = ui.ctx().cumulative_frame_nr();
            cancel_outcome = modal.finish_back_batch(&mut bp, ui, frame_nr, true);
        });
        textures.finish(&mut out);
        assert!(was_dragged, "fixture must establish an active drag before Cancel");
        assert_eq!(cancel_outcome, PinModalOutcome::Cancelled);
        assert!(bp.queued.is_empty() && bp.modal_keys.is_empty() && bp.pin_input_boundary);

        // Frame 2: release after Cancelled must not continue/finish drag or trigger stale aim release.
        let mut post_dragged = true;
        let mut post_stopped = true;
        let mut post_aim_clicked = true;
        let mut out = ctx.run_ui(egui::RawInput {
            screen_rect: Some(screen),
            time: Some(0.06),
            focused: true,
            events: vec![egui::Event::PointerMoved(p2), ptr_ev(p2, false)],
            ..Default::default()
        }, |ui| {
            let resp = ui.interact(drag_rect, drag_id, Sense::drag());
            post_dragged = resp.dragged();
            post_stopped = resp.drag_stopped();
            let aim = PinPointerAim::sample(ui, "bp-pin-steam-contact", aim_surface, true);
            post_aim_clicked = aim.target(ui, screen, drag_rect, Id::new("m29h-post-cancel-btn"), true).1;
        });
        textures.finish(&mut out);
        assert!(!post_dragged && !post_stopped, "stop_dragging on Cancelled must cancel active drag");
        assert!(!post_aim_clicked, "cleared PinPointerAim must not click after Cancelled release");
    }
}


#[cfg(test)]
mod m51o_pin_boundary_regression {
    use super::*;

    #[test]
    fn m51o_transient_focus_loss_retires_entry_while_final_focus_is_restored() {
        for purpose in [PinModalPurpose::Unlock, PinModalPurpose::ConfigureNew, PinModalPurpose::VerifyToDisable] {
            let ctx=egui::Context::default();
            let mut textures=crate::test_textures::FrameTextures::default();
            let mut modal=PinLockModal::open(purpose,0);
            assert!(!modal.observe_entry_visibility(10,true));
            modal.feed_presses(&[],10);
            assert_eq!(modal.mandatory_frame_armed(11,true,true),(false,true));
            // Synthetic single-symbol draft markers only; no PIN or controller verification.
            modal.digits.push(PinInputKey::Digit(1));
            if purpose==PinModalPurpose::ConfigureNew {
                modal.stage=ConfigureStage::ConfirmSecond {first_digits:vec![PinInputKey::Digit(2)]};
            }
            modal.feedback=Some(PinFeedback::WrongAttempts {remaining:2});
            modal.feed_presses(&[(Press::A,false),(Press::B,false)],12);
            let mut out=ctx.run_ui(egui::RawInput {focused:true,
                events:vec![egui::Event::WindowFocused(false),egui::Event::WindowFocused(true)],
                ..Default::default()}, |ui| {
                let keyboard=ui.input(|i| {assert!(i.focused);PinKeyboardFrame::from_events(&i.events)});
                let visible=keyboard.presentation_visible(true);
                assert!(!visible,"a focus loss within the batch must retire the draft despite final focus");
                assert!(modal.observe_entry_visibility(12,visible));
                assert!(modal.digits.is_empty() && matches!(modal.stage,ConfigureStage::EnterFirst));
                assert!(modal.pending_presses.is_empty() && modal.feedback.is_none());
                assert_eq!(modal.mandatory_frame_armed(12,false,false),(false,false));
            });
            textures.finish(&mut out);
            assert!(!modal.observe_entry_visibility(13,true));
            modal.feed_presses(&[(Press::A,false),(Press::B,false)],13);
            assert!(modal.pending_presses.is_empty());
            assert_eq!(modal.mandatory_frame_armed(13,true,modal.entry_neutral(13,true)),(false,false));
            assert_eq!(modal.mandatory_frame_armed(14,true,true),(false,true));
            modal.feed_presses(&[(Press::A,false)],14);
            assert!(modal.pending_presses.is_empty(),"release/rearm plane cannot spend the first new action");
            modal.feed_presses(&[(Press::B,false)],15);
            assert_eq!(modal.pending_presses,vec![(Press::B,false)]);
        }
    }

    #[test]
    fn m51o_pointer_gone_and_focus_gain_are_not_neutral_reentry_frames() {
        let ctx=egui::Context::default();
        let mut textures=crate::test_textures::FrameTextures::default();
        let mut modal=PinLockModal::open(PinModalPurpose::Unlock,0);
        // Old failure is local to the retired prompt, but policy copy remains.
        modal.feedback=Some(PinFeedback::Cooldown {remaining_secs:5});
        modal.retire_entry();
        assert_eq!(modal.feedback,Some(PinFeedback::Cooldown {remaining_secs:5}));
        for (frame,event) in [(20,egui::Event::PointerGone),(21,egui::Event::WindowFocused(true))] {
            let mut out=ctx.run_ui(egui::RawInput {focused:true,events:vec![event],..Default::default()}, |ui| {
                let (keyboard,controls_up)=ui.input(|i| (PinKeyboardFrame::from_events(&i.events),
                    i.keys_down.is_empty()&&!i.pointer.any_down()));
                assert!(controls_up);
                assert!(!keyboard.is_neutral(controls_up),"release/ownership tail is not a quiet new visit");
                assert_eq!(modal.mandatory_frame_armed(frame,true,keyboard.is_neutral(controls_up)),(false,false));
            });
            textures.finish(&mut out);
        }
        assert_eq!(modal.mandatory_frame_armed(22,true,true),(false,true));
        assert_eq!(modal.mandatory_frame_armed(23,true,true),(true,false));
    }

    #[test]
    fn m51o_pin_pointer_clear_preserves_no_contact_for_a_reopened_prompt() {
        use egui::{Event,Modifiers,PointerButton};
        let ctx=egui::Context::default();
        let mut textures=crate::test_textures::FrameTextures::default();
        let at=pos2(48.0,48.0);
        let rect=Rect::from_min_size(pos2(16.0,16.0),vec2(80.0,70.0));
        let surface=Id::new("synthetic same painted geometry");
        let click=|pressed| Event::PointerButton {pos:at,button:PointerButton::Primary,
            pressed,modifiers:Modifiers::NONE};
        for (domain,touch) in [("bp-pin-steam-contact",true),("bp-pin-host-contact",false)] {
            let contact=|pressed| {
                let mut events=Vec::new();
                if touch { events.push(Event::Touch {device_id:egui::TouchDeviceId(1),
                    id:egui::TouchId(2),phase:if pressed {egui::TouchPhase::Start} else {egui::TouchPhase::End},
                    pos:at,force:None}); }
                events.push(click(pressed));
                events
            };
            let mut frame=|events: Vec<Event>,clear:bool,armed:bool| {
                let mut released=false;
                let mut out=ctx.run_ui(egui::RawInput {events,..Default::default()}, |ui| {
                    let aim=PinPointerAim::sample(ui,domain,surface,armed);
                    released=aim.release.is_some_and(|path|rect.contains_rect(path));
                    if clear { PinPointerAim::retire_modal(ui); }
                });
                textures.finish(&mut out);
                released
            };
            assert!(!frame(contact(true),true,true)); // old prompt terminal retires contact
            assert!(!frame(contact(false),false,true)); // no old release belongs to reopened prompt
            assert!(!frame(contact(true),false,true));
            assert!(frame(contact(false),false,true)); // fresh exact same target still works
        }
    }
}

#[cfg(test)]
mod m53w_pin_footer_contact_regression {
    use super::*;

    #[test]
    fn touch_path_cannot_reassign_to_footer_recovery_and_fresh_back_still_works() {
        use egui::{Event, Modifiers, PointerButton, TouchDeviceId, TouchId, TouchPhase};

        // Exercise the actual footer registration, including the one-target
        // narrow fallback. No private value, challenge, or controller is used.
        for width in [650.0, 90.0] {
            let ctx = egui::Context::default();
            let mut textures = crate::test_textures::FrameTextures::default();
            let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(width, 430.0));
            let (body, footer) = pin_host_layout(screen, 1.5, None);
            let (clear, back) = pin_footer_action_targets(footer, 1.5, false);
            let back = back.expect("fixture must retain a real Back target");
            assert_eq!(clear.is_some(), width > 100.0);
            let point = back.center();
            let excursion = clear.map_or_else(|| body.center(), |r| r.center());
            let touch = |id, phase, pos| Event::Touch {
                device_id: TouchDeviceId(11), id: TouchId(id), phase, pos, force: None,
            };
            let primary = |pressed| Event::PointerButton {
                pos: point, button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE,
            };
            let mut tick = 0;
            let mut frame = |events, pad: &[(Press, bool)], retire: bool| {
                tick += 1;
                let mut result = (false, false, false, false);
                let mut out = ctx.run_ui(egui::RawInput {
                    screen_rect: Some(screen), focused: true, events,
                    time: Some(tick as f64 * 0.02), ..Default::default()
                }, |ui| {
                    let aim = PinPointerAim::sample(
                        ui, "bp-pin-host-contact", Id::unique(pin_rect_key(footer)), true,
                    );
                    let clear_hit = clear.is_some_and(|rect| {
                        pin_footer_clicked(ui, rect, Id::unique("m53w-clear"), aim)
                    });
                    let back_hit = pin_footer_clicked(ui, back, Id::unique("m53w-back"), aim);
                    let pad_cancel = pin_cancel_pressed(PinInputMode::Numeric, pad, false);
                    if retire && pad_cancel { PinPointerAim::retire_modal(ui); }
                    result = (clear_hit, back_hit, ui.input(|i| i.pointer.primary_clicked()), pad_cancel);
                });
                textures.finish(&mut out);
                result
            };
            frame(vec![], &[], false);
            // The paired pointer events still look like a clean click. The
            // actual touch path crosses another action before returning.
            frame(vec![Event::PointerMoved(point), primary(true),
                touch(1, TouchPhase::Start, point)], &[], false);
            frame(vec![touch(1, TouchPhase::Move, excursion),
                touch(1, TouchPhase::Move, point)], &[], false);
            let escaped = frame(vec![touch(1, TouchPhase::End, point), primary(false)], &[], false);
            assert!(escaped.2, "fixture must reach a real egui click");
            assert!(!escaped.0 && !escaped.1, "returning to Back cannot redeem a crossed path");

            // A physical B wins on the next held contact. The unchanged
            // footer may be painted immediately by a successor prompt.
            frame(vec![primary(true), touch(2, TouchPhase::Start, point)], &[], false);
            let cancelled = frame(vec![], &[(Press::Y, false), (Press::B, false)], true);
            assert!(cancelled.3 && !cancelled.0 && !cancelled.1);
            let late = frame(vec![touch(2, TouchPhase::End, point), primary(false)], &[], false);
            assert!(late.2 && !late.0 && !late.1, "the successor cannot inherit that release");

            frame(vec![primary(true), touch(3, TouchPhase::Start, point)], &[], false);
            let fresh = frame(vec![touch(3, TouchPhase::End, point), primary(false)], &[], false);
            assert_eq!(fresh, (false, true, true, false), "fresh Back remains independently usable");
        }
    }
}

#[cfg(test)]
mod m55k_pin_return_regression {
    use super::*;

    #[test]
    fn osk_dock_and_undock_cannot_restore_a_held_back_contact() {
        use egui::{Event, Modifiers, PointerButton};
        // The footer returns to exactly the same rectangle after undocking,
        // but the held gesture did not belong to a continuously visible Back.
        for (width, scale) in [(320.0, 1.0), (220.0, 1.5), (90.0, 1.5)] {
            let ctx = egui::Context::default();
            let mut textures = crate::test_textures::FrameTextures::default();
            let cover = Rect::from_min_size(pos2(0.0, 0.0), vec2(width, 420.0));
            let keyboard = Rect::from_min_max(pos2(0.0, 252.0), cover.max);
            let (screen, footer) = pin_host_layout(cover, scale, None);
            let back = pin_footer_action_targets(footer, scale, false).1.unwrap();
            let point = back.center();
            assert!(keyboard.contains(point));
            let button = |pressed| Event::PointerButton {
                pos: point,
                button: PointerButton::Primary,
                pressed,
                modifiers: Modifiers::NONE,
            };
            let mut tick = 0u32;
            let mut frame = |events, osk| {
                tick += 1;
                let mut result = (Rect::NOTHING, false, false, false, false);
                let mut out = ctx.run_ui(
                    egui::RawInput {
                        screen_rect: Some(cover),
                        focused: true,
                        events,
                        time: Some(f64::from(tick) * 0.02),
                        ..Default::default()
                    },
                    |ui| {
                        let (body, strip) =
                            pin_host_layout(cover.intersect(ui.clip_rect()), scale, osk);
                        let origin = Id::unique("m55k-ordinary-pin-footer");
                        let aim = PinPointerAim::sample(
                            ui,
                            "bp-pin-host-contact",
                            origin.with((
                                pin_rect_key(body),
                                pin_rect_key(strip),
                                scale.to_bits(),
                                true,
                            )),
                            true,
                        );
                        let (clear, back) = pin_footer_action_targets(strip, scale, false);
                        let back = back.expect("this viewport retains a Back target");
                        let clear_hit = clear.is_some_and(|rect| {
                            pin_footer_clicked(ui, rect, origin.with("clear"), aim)
                        });
                        let back_hit = pin_footer_clicked(ui, back, origin.with("back"), aim);
                        result = (
                            back,
                            clear_hit,
                            back_hit,
                            ui.input(|i| i.pointer.primary_clicked()),
                            aim.release.is_some(),
                        );
                    },
                );
                textures.finish(&mut out);
                result
            };
            assert!(screen.bottom() <= footer.top());
            assert_eq!(frame(vec![], None).0, back);
            assert_eq!(
                frame(vec![Event::PointerMoved(point), button(true)], None).0,
                back
            );
            let docked = frame(vec![], Some(keyboard));
            assert!(docked.0.bottom() <= keyboard.top() && !docked.0.contains(point));
            assert!(!docked.1 && !docked.2);
            assert_eq!(frame(vec![], None).0, back);
            let release = frame(vec![button(false)], None);
            assert_eq!(release.0, back);
            assert!(
                !release.1 && !release.2 && !release.4,
                "returning geometry cannot restore the retired contact"
            );
            frame(vec![button(true)], None);
            assert_eq!(
                frame(vec![button(false)], None),
                (back, false, true, true, true),
                "fresh contact can still cancel once after the keyboard leaves"
            );
            assert!(!frame(vec![], None).2);
        }
    }

    #[test]
    fn escape_cancel_uses_a_fresh_unmodified_press_not_ownership_tails() {
        use egui::{Event, Key, Modifiers};
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let key = |pressed, repeat, modifiers| Event::Key {
            key: Key::Escape,
            physical_key: Some(Key::Escape),
            pressed,
            repeat,
            modifiers,
        };
        let mut frame = |events| {
            let mut result = (false, false, false);
            let mut out = ctx.run_ui(
                egui::RawInput {
                    focused: true,
                    events,
                    ..Default::default()
                },
                |ui| {
                    let keys = ui.input(|i| PinKeyboardFrame::from_events(&i.events));
                    result = (
                        pin_cancel_pressed(PinInputMode::Numeric, &[], keys.fresh_escape),
                        pin_cancel_pressed(PinInputMode::QuickPin, &[], keys.fresh_escape),
                        keys.is_neutral(true),
                    );
                },
            );
            textures.finish(&mut out);
            result
        };
        assert_eq!(
            frame(vec![key(true, false, Modifiers::NONE)]),
            (true, true, false)
        );
        assert_eq!(
            frame(vec![key(true, true, Modifiers::NONE)]),
            (false, false, false)
        );
        assert_eq!(
            frame(vec![key(false, false, Modifiers::NONE)]),
            (false, false, false)
        );
        assert_eq!(
            frame(vec![key(true, false, Modifiers::CTRL)]),
            (false, false, false)
        );
        assert_eq!(
            frame(vec![key(false, false, Modifiers::CTRL)]),
            (false, false, false)
        );
        assert_eq!(
            frame(vec![Event::WindowFocused(true)]),
            (false, false, false)
        );
        assert_eq!(frame(vec![]), (false, false, true));
        assert_eq!(
            frame(vec![key(true, false, Modifiers::NONE)]),
            (true, true, false)
        );
    }
}

#[cfg(test)]
mod m57l_pin_back_regression {
    use super::*;
    use super::super::system::family_pin::{MandatoryPinTrigger, PinLockRecord, PinLockState};

    #[test]
    fn final_symbol_then_cancel_discards_confirmation_and_replacement_contact() {
        let code = PinCode::from_digits("246802").unwrap(); // generated anonymous fixture
        for mandatory in [false, true] {
            for reverse in [false, true] {
                let mut ctrl = PinLockController::from_record(PinLockRecord::with_salt(
                    &code, "0011223344556677", LockScreenPolicy::default()));
                let scope = PinSessionScope::new(Some(17), 9).unwrap();
                let mut modal = if mandatory {
                    assert!(ctrl.engage_mandatory(MandatoryPinTrigger::Wake, Some(scope)));
                    PinLockModal::open_mandatory(ctrl.mandatory_challenge().unwrap(), 10)
                } else {
                    PinLockModal::open(PinModalPurpose::VerifyToDisable, 10)
                };
                let before = ctrl.state();
                let challenge = ctrl.mandatory_challenge();
                let opener = Id::unique("m57l-open");
                let after = Id::unique("m57l-after");
                modal.remember_settings_row(17, 2, opener, after);
                modal.feed_presses(&[], 1);
                assert_eq!(modal.mandatory_frame_armed(2, true, true), (false, true));
                assert_eq!(modal.mandatory_frame_armed(3, true, false), (true, false));
                for digit in [2, 4, 6, 8, 0] {
                    assert!(modal.push_digit(digit, &ctrl, 10));
                }
                let last = egui::Event::Key { key: egui::Key::Num2, physical_key: Some(egui::Key::Num2),
                    pressed: true, repeat: false, modifiers: egui::Modifiers::NONE };
                let edits = [last];
                let mut permit = PinConfirmOnPaint::new(true, modal.input_mode, modal.focus,
                    &[(Press::Y, false)], pin_keyboard_edits_draft(&edits));
                assert!(!permit.claim_pad(true), "a final edit cannot share the previous confirmation paint");
                modal.apply_keyboard_edits(&edits, true, &ctrl, 10);
                assert_eq!(modal.entered_len(), MAX_PIN_LEN);
                assert_eq!(modal.focused_cell(), KeypadCell::Confirm);
                assert!(modal.native_focus_visible(KeypadCell::Confirm, false));
                assert!(!permit.claim(true), "same-frame pointer cannot submit the new draft");
                assert_eq!(ctrl.failed_attempts(), 0);
                let redacted = format!("{modal:?}");
                assert!(redacted.contains("<redacted>") && !redacted.contains("246802"));

                // Match the production host's pre-dispatch B priority, in both event orders.
                let mut events = [(Press::B, false), (Press::Y, false)];
                if reverse { events.reverse(); }
                modal.feed_presses(&events, 4);
                assert_eq!(modal.pending_presses, events);
                assert!(pin_cancel_pressed(modal.input_mode, &modal.pending_presses, false));
                let outcome = modal.back_batch(4, true);
                assert_eq!(outcome, if mandatory { PinModalOutcome::Pending } else { PinModalOutcome::Cancelled });
                assert_eq!(modal.entered_len(), 0);
                assert!(matches!(modal.stage, ConfigureStage::EnterFirst));
                assert!(modal.pending_presses.is_empty());
                assert_eq!(ctrl.state(), before);
                assert_eq!(ctrl.failed_attempts(), 0);
                assert_eq!(ctrl.mandatory_challenge(), challenge);
                if mandatory {
                    assert_eq!(modal.return_row(outcome), None);
                    assert!(modal.native_focus_visible(KeypadCell::Digit(1), false));
                    modal.feed_presses(&[(Press::Y, false)], 5);
                    assert!(modal.pending_presses.is_empty());
                    assert!(modal.clear_batch.blocks_pointer(5, true));
                    assert!(!modal.entry_neutral(5, true));
                    assert!(modal.clear_batch.blocks_pointer(6, false));
                    assert_eq!(modal.mandatory_frame_armed(6, true, modal.entry_neutral(6, true)), (false, true));
                    modal.feed_presses(&[(Press::A, false)], 6);
                    assert!(modal.pending_presses.is_empty());
                    assert_eq!(modal.mandatory_frame_armed(7, true, false), (true, false));
                    assert!(!modal.clear_batch.blocks_pointer(7, false));
                    assert!(modal.push_digit(7, &ctrl, 11));
                    assert_eq!(modal.entered_len(), 1);
                    assert_eq!(ctrl.mandatory_challenge(), challenge);
                } else {
                    assert_eq!(modal.return_row(outcome), Some((2, opener)));
                    assert_eq!(modal.return_row(outcome), None);
                    let mut replacement = PinLockModal::open(PinModalPurpose::Unlock, 11);
                    replacement.feed_presses(&[(Press::A, false), (Press::Y, false)], 5);
                    assert!(replacement.pending_presses.is_empty());
                    assert!(!replacement.entry_neutral(5, true));
                    assert_eq!(replacement.mandatory_frame_armed(6, true, true), (false, true));
                    assert_eq!(replacement.mandatory_frame_armed(7, true, false), (true, false));
                    assert!(replacement.push_digit(7, &ctrl, 11));
                    assert_eq!(replacement.entered_len(), 1);
                    assert!(replacement.native_focus_visible(KeypadCell::Digit(1), false));
                    assert_eq!(ctrl.state(), before);
                }
            }
        }
    }

    #[test]
    fn long_footer_replacement_purpose_never_redeems_old_touch() {
        let ctx = egui::Context::default();
        ui::install_fonts(&ctx);
        super::super::steam_ui::settings_paint::publish_native_text_scale(&ctx, 150);
        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(840.0, 540.0));
        let scale = 1.5;
        let (body, footer) = pin_host_layout(screen, scale, None);
        let (_, old_back) = pin_footer_action_targets(footer, scale, false);
        let (_, new_back) = pin_footer_action_targets(footer, scale, true);
        let pos = old_back.unwrap().intersect(new_back.unwrap()).center();
        let raw_edge = |pressed, finger| vec![
            egui::Event::PointerMoved(pos),
            egui::Event::Touch { device_id: egui::TouchDeviceId(11), id: egui::TouchId(finger),
                phase: if pressed { egui::TouchPhase::Start } else { egui::TouchPhase::End },
                pos, force: None },
            egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed,
                modifiers: egui::Modifiers::NONE }
        ];
        let mut textures = crate::test_textures::FrameTextures::default();
        let long = "Annuler la saisie actuelle";
        let clear = "Effacer la saisie actuelle";
        let mut hits = Vec::new();
        for (phase, events) in [vec![], raw_edge(true, 1), raw_edge(false, 1),
            vec![], raw_edge(true, 2), raw_edge(false, 2)].into_iter().enumerate() {
            let mandatory = phase >= 2;
            let back = if mandatory { new_back.unwrap() } else { old_back.unwrap() };
            let label = if mandatory { clear } else { long };
            let mut received = false;
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), focused: true,
                events, ..Default::default() }, |ui| {
                assert_eq!(body.bottom(), footer.top());
                assert!(footer.contains_rect(back) && !body.contains(back.center()));
                let surface = Id::unique(("m57l-purpose", mandatory, pin_rect_key(footer)));
                let aim = PinPointerAim::sample(ui, "bp-pin-host-contact", surface, true);
                received = pin_footer_clicked(ui, back, Id::unique("m57l-back"), aim);
                if phase == 1 {
                    assert!(pin_cancel_pressed(PinInputMode::Numeric, &[(Press::B, false)], false));
                    PinPointerAim::retire_modal(ui);
                }
                paint_pin_footer(ui, back, label, "B / Échap", scale, Color32::WHITE);
            });
            textures.finish(&mut out);
            let text_shape = out.shapes.iter().find_map(|s| match &s.shape {
                egui::Shape::Text(t) if t.galley.text().contains(label) => Some((t, s.clip_rect)),
                _ => None
            }).expect("current long action must be painted");
            assert!(back.contains_rect(text_shape.1));
            assert!(!text_shape.0.galley.elided);
            assert!(back.expand(0.5).contains_rect(text_shape.0.galley.rect.translate(text_shape.0.pos.to_vec2())), "phase {phase}: back={back:?} clip={:?} galley={:?} pos={:?} ink={:?}", text_shape.1, text_shape.0.galley.rect,text_shape.0.pos,text_shape.0.galley.mesh_bounds.translate(text_shape.0.pos.to_vec2()));
            assert!(text_shape.1.contains_rect(text_shape.0.galley.mesh_bounds.translate(text_shape.0.pos.to_vec2())));
            hits.push(received);
        }
        assert_eq!(hits, [false, false, false, false, false, true]);
    }
}
