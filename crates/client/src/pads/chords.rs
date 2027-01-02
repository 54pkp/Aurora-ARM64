//! Steam Deck / Steam Game Mode Guide-button chord shortcuts and deterministic
//! chord recognizer state machine.
//!
//! Tracks Guide/Home button holds, one-shot and repeatable companion chords,
//! continuous hold chords (`Guide + B` force-close), bare Guide menu release
//! suppression after any chord fires, companion button swallowing so games do
//! not see chord inputs, and localized cheat-sheet entries (`en` / `zh-CN`).

/// Default hold duration (in milliseconds) before showing the Guide chord cheat sheet.
pub const DEFAULT_CHEAT_SHEET_HOLD_MS: u64 = 650;
/// Default continuous hold duration (in milliseconds) for `Guide + B` force-close.
pub const DEFAULT_FORCE_CLOSE_HOLD_MS: u64 = 1_500;
/// Default initial delay (in milliseconds) before brightness/volume chords start repeating.
pub const DEFAULT_REPEAT_INITIAL_DELAY_MS: u64 = 400;
/// Default repeat interval (in milliseconds) for held brightness/volume chords.
pub const DEFAULT_REPEAT_INTERVAL_MS: u64 = 120;
/// Default contact-bounce debounce window (in milliseconds) for one-shot chords and bare Guide taps.
pub const DEFAULT_CHORD_DEBOUNCE_MS: u64 = 30;

/// Logical gamepad buttons recognized by the Guide chord state machine.
#[derive(
    Debug,
    Clone,
    Copy,
    PartialEq,
    Eq,
    Hash,
    PartialOrd,
    Ord,
    serde::Serialize,
    serde::Deserialize,
)]
pub enum GamepadButton {
    Guide,
    A,
    B,
    X,
    Y,
    Lb,
    Rb,
    Start,
    Select,
    DpadUp,
    DpadDown,
    DpadLeft,
    DpadRight,
    L3,
    R3,
}

impl GamepadButton {
    /// All [`GamepadButton`] variants in canonical order.
    pub const ALL: [GamepadButton; 15] = [
        Self::Guide,
        Self::A,
        Self::B,
        Self::X,
        Self::Y,
        Self::Lb,
        Self::Rb,
        Self::Start,
        Self::Select,
        Self::DpadUp,
        Self::DpadDown,
        Self::DpadLeft,
        Self::DpadRight,
        Self::L3,
        Self::R3,
    ];

    /// Internal bitmask for compact `u16` button set storage.
    #[inline]
    pub const fn bit(self) -> u16 {
        match self {
            Self::DpadUp => 0x0001,
            Self::DpadDown => 0x0002,
            Self::DpadLeft => 0x0004,
            Self::DpadRight => 0x0008,
            Self::Start => 0x0010,
            Self::Select => 0x0020,
            Self::L3 => 0x0040,
            Self::R3 => 0x0080,
            Self::Lb => 0x0100,
            Self::Rb => 0x0200,
            Self::Guide => 0x0400,
            Self::A => 0x1000,
            Self::B => 0x2000,
            Self::X => 0x4000,
            Self::Y => 0x8000,
        }
    }

    /// Map a single XInput/SHM button bit (including `0x0400` for Guide) to a [`GamepadButton`].
    pub const fn from_xinput_bit(bit: u16) -> Option<Self> {
        match bit {
            0x0001 => Some(Self::DpadUp),
            0x0002 => Some(Self::DpadDown),
            0x0004 => Some(Self::DpadLeft),
            0x0008 => Some(Self::DpadRight),
            0x0010 => Some(Self::Start),
            0x0020 => Some(Self::Select),
            0x0040 => Some(Self::L3),
            0x0080 => Some(Self::R3),
            0x0100 => Some(Self::Lb),
            0x0200 => Some(Self::Rb),
            0x0400 => Some(Self::Guide),
            0x1000 => Some(Self::A),
            0x2000 => Some(Self::B),
            0x4000 => Some(Self::X),
            0x8000 => Some(Self::Y),
            _ => None,
        }
    }

    /// Whether this button acts as a companion key for any Guide chord shortcut.
    #[inline]
    pub const fn is_chord_companion(self) -> bool {
        matches!(
            self,
            Self::A
                | Self::B
                | Self::X
                | Self::Lb
                | Self::Rb
                | Self::Start
                | Self::DpadUp
                | Self::DpadDown
                | Self::DpadLeft
                | Self::DpadRight
        )
    }

    /// Whether this companion button supports key-repeat while held with Guide.
    #[inline]
    pub const fn is_repeatable_companion(self) -> bool {
        matches!(self, Self::DpadUp | Self::DpadDown | Self::DpadLeft | Self::DpadRight)
    }

    #[inline]
    const fn opposite_dpad(self) -> Option<Self> {
        match self {
            Self::DpadUp => Some(Self::DpadDown),
            Self::DpadDown => Some(Self::DpadUp),
            Self::DpadLeft => Some(Self::DpadRight),
            Self::DpadRight => Some(Self::DpadLeft),
            _ => None,
        }
    }
}

/// High-level Steam Game Mode actions triggered by Guide-button chords and holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub enum GuideChordAction {
    /// `Guide + A` — Toggle Quick Access Menu (QAM).
    ToggleQuickAccess,
    /// `Guide + X` — Toggle On-Screen Keyboard (OSK).
    ToggleOnScreenKeyboard,
    /// `Guide + RB` — Capture screenshot.
    CaptureScreenshot,
    /// `Guide + LB` — Toggle screen magnifier.
    ToggleMagnifier,
    /// `Guide + D-Pad Up` — Increase display brightness (repeatable).
    BrightnessUp,
    /// `Guide + D-Pad Down` — Decrease display brightness (repeatable).
    BrightnessDown,
    /// `Guide + D-Pad Right` — Increase system volume (repeatable).
    VolumeUp,
    /// `Guide + D-Pad Left` — Decrease system volume (repeatable).
    VolumeDown,
    /// `Guide + Start` — Cycle performance overlay level.
    CyclePerformanceOverlay,
    /// `Guide + B` held >= 1500 ms — Force close active game.
    ForceCloseActiveGame,
    /// Short bare `Guide` release with no chord triggered — Open Steam Menu.
    OpenSteamMenu,
    /// `Guide` held >= 650 ms with no companion key pressed yet — Show chord cheat sheet.
    ShowChordCheatSheet,
}

impl GuideChordAction {
    /// Whether this action supports key-repeat when its companion button is held.
    #[inline]
    pub const fn is_repeatable(self) -> bool {
        matches!(
            self,
            Self::BrightnessUp | Self::BrightnessDown | Self::VolumeUp | Self::VolumeDown
        )
    }
}

/// Timing thresholds for [`GuideChordRecognizer`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct GuideChordConfig {
    /// Continuous bare Guide hold duration before emitting [`GuideChordAction::ShowChordCheatSheet`].
    pub cheat_sheet_hold_ms: u64,
    /// Continuous `Guide + B` hold duration before emitting [`GuideChordAction::ForceCloseActiveGame`].
    pub force_close_hold_ms: u64,
    /// Initial delay before repeatable brightness/volume chords start repeating.
    pub repeat_initial_delay_ms: u64,
    /// Subsequent interval between repeated brightness/volume chord emissions.
    pub repeat_interval_ms: u64,
}

impl Default for GuideChordConfig {
    fn default() -> Self {
        Self {
            cheat_sheet_hold_ms: DEFAULT_CHEAT_SHEET_HOLD_MS,
            force_close_hold_ms: DEFAULT_FORCE_CLOSE_HOLD_MS,
            repeat_initial_delay_ms: DEFAULT_REPEAT_INITIAL_DELAY_MS,
            repeat_interval_ms: DEFAULT_REPEAT_INTERVAL_MS,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct RepeatState {
    button: GamepadButton,
    action: GuideChordAction,
    pressed_at_ms: u64,
    last_fired_at_ms: u64,
    repeated: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ForceCloseHold {
    started_at_ms: u64,
    fired: bool,
}

/// Deterministic Steam Game Mode Guide-button chord recognizer.
///
/// Feed button edge events via [`Self::on_button`] and periodic frame timestamps
/// via [`Self::tick`], or feed whole XInput/SHM button bitmasks via
/// [`Self::update_xinput_mask`].
#[derive(Debug, Clone)]
pub struct GuideChordRecognizer {
    config: GuideChordConfig,
    /// Bitmask of buttons currently held down.
    pressed_mask: u16,
    /// Bitmask of buttons that were already held before Guide was pressed.
    /// These are NOT swallowed so games still receive their release events.
    pre_guide_held_mask: u16,
    /// Bitmask of companion buttons currently swallowed because they were
    /// pressed while Guide was held. Remains set until the button is released,
    /// even if Guide is released first.
    swallowed_mask: u16,
    /// Timestamp when the current Guide hold began, if Guide is held.
    guide_pressed_at_ms: Option<u64>,
    /// True if any chord action fired during the current Guide hold.
    chord_fired_during_hold: bool,
    /// True if any chord companion button was pressed during the current Guide hold.
    companion_pressed_during_hold: bool,
    /// True once [`GuideChordAction::ShowChordCheatSheet`] has been emitted for the current hold.
    cheat_sheet_shown: bool,
    /// Active continuous `Guide + B` hold tracker for force-close.
    force_close_hold: Option<ForceCloseHold>,
    /// Active key-repeat tracker for held brightness/volume chords.
    active_repeat: Option<RepeatState>,
    /// Per-action switch-bounce timestamps; the mask distinguishes a fire at t=0 from no fire.
    one_shot_fired_at_ms: [u64; 6],
    one_shot_seen: u8,
    /// Whether the most recent [`Self::on_button`] event was swallowed.
    last_event_swallowed: bool,
}

impl Default for GuideChordRecognizer {
    fn default() -> Self {
        Self::new()
    }
}

impl GuideChordRecognizer {
    /// Create a recognizer with default Steam Deck timing thresholds.
    pub fn new() -> Self {
        Self::with_config(GuideChordConfig::default())
    }

    /// Create a recognizer with custom timing thresholds.
    pub fn with_config(config: GuideChordConfig) -> Self {
        Self {
            config,
            pressed_mask: 0,
            pre_guide_held_mask: 0,
            swallowed_mask: 0,
            guide_pressed_at_ms: None,
            chord_fired_during_hold: false,
            companion_pressed_during_hold: false,
            cheat_sheet_shown: false,
            force_close_hold: None,
            active_repeat: None,
            one_shot_fired_at_ms: [0; 6],
            one_shot_seen: 0,
            last_event_swallowed: false,
        }
    }

    /// Return the active timing configuration.
    pub const fn config(&self) -> GuideChordConfig {
        self.config
    }

    /// Reset all held button and chord state (e.g. on controller disconnect).
    pub fn reset(&mut self) {
        self.pressed_mask = 0;
        self.pre_guide_held_mask = 0;
        self.swallowed_mask = 0;
        self.guide_pressed_at_ms = None;
        self.chord_fired_during_hold = false;
        self.companion_pressed_during_hold = false;
        self.cheat_sheet_shown = false;
        self.force_close_hold = None;
        self.active_repeat = None;
        self.one_shot_seen = 0;
        self.last_event_swallowed = false;
    }

    /// Whether the Guide button is currently held.
    #[inline]
    pub const fn is_guide_held(&self) -> bool {
        self.guide_pressed_at_ms.is_some()
    }

    /// Whether the hold-Guide chord cheat sheet should currently be displayed.
    #[inline]
    pub const fn is_cheat_sheet_visible(&self) -> bool {
        self.guide_pressed_at_ms.is_some()
            && self.cheat_sheet_shown
            && !self.companion_pressed_during_hold
    }

    /// Progress (`0.0..=1.0`) of an active `Guide + B` force-close hold, if in progress.
    pub fn force_close_progress(&self, now_ms: u64) -> Option<f32> {
        let hold = self.force_close_hold?;
        if hold.fired {
            return Some(1.0);
        }
        if self.config.force_close_hold_ms == 0 {
            return Some(1.0);
        }
        let elapsed = now_ms.saturating_sub(hold.started_at_ms);
        let ratio = (elapsed as f64 / self.config.force_close_hold_ms as f64).clamp(0.0, 1.0);
        Some(ratio as f32)
    }

    /// Whether the most recent [`Self::on_button`] event was swallowed from the active game.
    #[inline]
    pub const fn last_event_swallowed(&self) -> bool {
        self.last_event_swallowed
    }

    /// Returns `true` if `button` should be swallowed (not forwarded to the active game).
    ///
    /// - `Guide` is always swallowed.
    /// - While `Guide` is held, all chord companion buttons (`A`, `B`, `X`, `LB`, `RB`,
    ///   `Start`, and D-Pad directions) are swallowed unless they were already held down
    ///   before `Guide` was pressed.
    /// - Any companion button pressed while `Guide` was held stays swallowed until that
    ///   button is released, even if `Guide` is released first.
    #[inline]
    pub const fn should_swallow_button(&self, button: GamepadButton) -> bool {
        if matches!(button, GamepadButton::Guide) {
            return true;
        }
        let bit = button.bit();
        if (self.swallowed_mask & bit) != 0 {
            return true;
        }
        self.guide_pressed_at_ms.is_some()
            && button.is_chord_companion()
            && (self.pre_guide_held_mask & bit) == 0
    }

    /// Process a single button press or release at monotonic timestamp `now_ms`.
    ///
    /// Returns an immediate [`GuideChordAction`] when triggered by this transition
    /// (or when a repeated held-state update crosses a repeat/hold threshold).
    pub fn on_button(
        &mut self,
        button: GamepadButton,
        pressed: bool,
        now_ms: u64,
    ) -> Option<GuideChordAction> {
        let bit = button.bit();
        let was_pressed = (self.pressed_mask & bit) != 0;

        if button == GamepadButton::Guide {
            self.last_event_swallowed = true;
            return self.handle_guide_button(pressed, was_pressed, now_ms);
        }

        if pressed {
            self.pressed_mask |= bit;
            let swallow = self.guide_pressed_at_ms.is_some()
                && button.is_chord_companion()
                && (self.pre_guide_held_mask & bit) == 0;
            if swallow {
                self.swallowed_mask |= bit;
            }
            self.last_event_swallowed = swallow || (self.swallowed_mask & bit) != 0;

            if !self.is_guide_held() || (self.pre_guide_held_mask & bit) != 0 {
                return None;
            }

            if !was_pressed {
                return self.handle_companion_press(button, now_ms);
            }

            // Duplicate `pressed == true` update while already held:
            // - One-shot chords (A/X/RB/LB/Start) must NEVER double-fire.
            // - Repeatable chords (D-Pad) respect initial delay and repeat interval.
            // - ForceClose (`B`) fires only once elapsed >= force_close_hold_ms.
            return self.poll_button_hold(button, now_ms);
        }

        // Button released.
        let was_swallowed = (self.swallowed_mask & bit) != 0
            || (self.guide_pressed_at_ms.is_some()
                && button.is_chord_companion()
                && (self.pre_guide_held_mask & bit) == 0);
        self.last_event_swallowed = was_swallowed;
        self.pressed_mask &= !bit;
        self.pre_guide_held_mask &= !bit;
        self.swallowed_mask &= !bit;

        if button == GamepadButton::B {
            // Early release of B cleanly cancels pending ForceCloseActiveGame.
            self.force_close_hold = None;
        }
        if let Some(rep) = self.active_repeat
            && rep.button == button
        {
            self.active_repeat = None;
        }
        None
    }

    /// Advance time-based chord states at monotonic timestamp `now_ms`.
    ///
    /// Call periodically (e.g. once per frame) to emit:
    /// - [`GuideChordAction::ShowChordCheatSheet`] after bare Guide hold >= 650 ms
    /// - [`GuideChordAction::ForceCloseActiveGame`] after continuous `Guide + B` hold >= 1500 ms
    /// - Repeated [`GuideChordAction::BrightnessUp`] / `BrightnessDown` / `VolumeUp` / `VolumeDown`
    pub fn tick(&mut self, now_ms: u64) -> Vec<GuideChordAction> {
        let mut actions = Vec::new();
        let Some(guide_since) = self.guide_pressed_at_ms else {
            return actions;
        };

        // 1. Check continuous Guide + B force-close hold.
        if let Some(action) = self.check_force_close(now_ms) {
            actions.push(action);
        }

        // 2. Check repeatable brightness/volume chord.
        if let Some(action) = self.check_repeat(now_ms) {
            actions.push(action);
        }

        // 3. Check bare Guide hold for cheat sheet (only if no companion key pressed yet).
        if !self.cheat_sheet_shown
            && !self.companion_pressed_during_hold
            && !self.chord_fired_during_hold
            && now_ms.saturating_sub(guide_since) >= self.config.cheat_sheet_hold_ms
        {
            self.cheat_sheet_shown = true;
            actions.push(GuideChordAction::ShowChordCheatSheet);
        }

        actions
    }

    /// Convenience helper to feed a full XInput/SHM button bitmask (`LauncherPadSample.buttons`)
    /// at monotonic timestamp `now_ms`, emitting all edge and time-based chord actions.
    pub fn update_xinput_mask(&mut self, buttons_mask: u16, now_ms: u64) -> Vec<GuideChordAction> {
        let mut actions = Vec::new();
        let guide_bit = GamepadButton::Guide.bit();
        let previous_mask = self.pressed_mask;
        let released = previous_mask & !buttons_mask;
        let pressed = buttons_mask & !previous_mask;
        let guide_is_down = (buttons_mask & guide_bit) != 0;

        // Retire old companions before arming edges in the new snapshot. This
        // keeps the release ownership of each old gesture and avoids treating
        // a D-pad replacement as two physically overlapping directions.
        for button in GamepadButton::ALL {
            if button != GamepadButton::Guide && released & button.bit() != 0 {
                let _ = self.on_button(button, false, now_ms);
            }
        }
        // A new simultaneous Guide + companion press is a chord; a newly
        // pressed companion in a snapshot with Guide already up is not.
        if (pressed | released) & guide_bit != 0
            && let Some(action) = self.on_button(GamepadButton::Guide, guide_is_down, now_ms)
        {
            actions.push(action);
        }

        // Detect simultaneous opposing D-pad presses while Guide is held so neither conflicting
        // direction fires.
        let vert_conflict = guide_is_down
            && (buttons_mask & (GamepadButton::DpadUp.bit() | GamepadButton::DpadDown.bit()))
                == (GamepadButton::DpadUp.bit() | GamepadButton::DpadDown.bit());
        let horiz_conflict = guide_is_down
            && (buttons_mask & (GamepadButton::DpadLeft.bit() | GamepadButton::DpadRight.bit()))
                == (GamepadButton::DpadLeft.bit() | GamepadButton::DpadRight.bit());

        for button in GamepadButton::ALL {
            let bit = button.bit();
            if button == GamepadButton::Guide || pressed & bit == 0 {
                continue;
            }
            let dpad_conflict = (vert_conflict
                && matches!(button, GamepadButton::DpadUp | GamepadButton::DpadDown))
                || (horiz_conflict && matches!(button, GamepadButton::DpadLeft | GamepadButton::DpadRight));
            // B is a continuous, exclusive hold. A competing fresh edge in this
            // snapshot cancels it regardless of the order of GamepadButton::ALL.
            // Do not arm B first: a zero-duration hold would already have fired.
            let competing_b = guide_is_down
                && button == GamepadButton::B
                && GamepadButton::ALL.into_iter().any(|peer| {
                    peer != GamepadButton::B
                        && peer.is_chord_companion()
                        && pressed & peer.bit() != 0
                });
            if dpad_conflict || competing_b {
                self.pressed_mask |= bit;
                self.swallowed_mask |= bit;
                self.companion_pressed_during_hold = true;
                self.last_event_swallowed = true;
                // A real new companion cancels pending Guide+B even when
                // conflicting directions suppress the replacement action.
                self.force_close_hold = None;
                if let Some(rep) = self.active_repeat
                    && (rep.button == button || rep.button.opposite_dpad() == Some(button))
                {
                    self.active_repeat = None;
                }
                continue;
            }
            if let Some(action) = self.on_button(button, true, now_ms) {
                actions.push(action);
            }
        }

        actions.extend(self.tick(now_ms));
        actions
    }

    fn handle_guide_button(
        &mut self,
        pressed: bool,
        was_pressed: bool,
        now_ms: u64,
    ) -> Option<GuideChordAction> {
        let guide_bit = GamepadButton::Guide.bit();
        if pressed {
            self.pressed_mask |= guide_bit;
            if !was_pressed {
                self.pre_guide_held_mask = self.pressed_mask & !guide_bit;
                self.guide_pressed_at_ms = Some(now_ms);
                self.chord_fired_during_hold = false;
                self.companion_pressed_during_hold = false;
                self.cheat_sheet_shown = false;
                self.force_close_hold = None;
                self.active_repeat = None;
                return None;
            }
            // Repeated Guide pressed update: check cheat-sheet threshold.
            if let Some(guide_since) = self.guide_pressed_at_ms
                && !self.cheat_sheet_shown
                && !self.companion_pressed_during_hold
                && !self.chord_fired_during_hold
                && now_ms.saturating_sub(guide_since) >= self.config.cheat_sheet_hold_ms
            {
                self.cheat_sheet_shown = true;
                return Some(GuideChordAction::ShowChordCheatSheet);
            }
            return None;
        }

        // Guide released.
        self.pressed_mask &= !guide_bit;
        self.pre_guide_held_mask = 0;
        self.force_close_hold = None;
        self.active_repeat = None;

        let guide_since = self.guide_pressed_at_ms.take();
        let chord_fired = self.chord_fired_during_hold;
        let companion_pressed = self.companion_pressed_during_hold;
        let cheat_sheet_shown = self.cheat_sheet_shown;

        self.chord_fired_during_hold = false;
        self.companion_pressed_during_hold = false;
        self.cheat_sheet_shown = false;

        let Some(since) = guide_since else {
            return None;
        };

        // Emit OpenSteamMenu ONLY on a short bare Guide release with NO chord
        // triggered, NO companion key pressed, and BEFORE the cheat-sheet threshold.
        if !chord_fired
            && !companion_pressed
            && !cheat_sheet_shown
            && now_ms.saturating_sub(since) < self.config.cheat_sheet_hold_ms
        {
            let action = GuideChordAction::OpenSteamMenu;
            self.admit_one_shot(action, now_ms).then_some(action)
        } else {
            None
        }
    }

    fn handle_companion_press(
        &mut self,
        button: GamepadButton,
        now_ms: u64,
    ) -> Option<GuideChordAction> {
        if !button.is_chord_companion() {
            return None;
        }
        self.companion_pressed_during_hold = true;

        if button == GamepadButton::B {
            self.active_repeat = None;
            self.force_close_hold = Some(ForceCloseHold {
                started_at_ms: now_ms,
                fired: false,
            });
            return self.check_force_close(now_ms);
        }

        // Pressing any other chord companion cancels a pending Guide + B force-close hold.
        self.force_close_hold = None;

        // Suppress conflicting opposing D-pad directions (e.g. Up while Down is held).
        if let Some(opposite) = button.opposite_dpad()
            && (self.pressed_mask & opposite.bit()) != 0
        {
            if let Some(rep) = self.active_repeat
                && (rep.button == opposite || rep.button == button)
            {
                self.active_repeat = None;
            }
            return None;
        }

        let action = match button {
            GamepadButton::A => GuideChordAction::ToggleQuickAccess,
            GamepadButton::X => GuideChordAction::ToggleOnScreenKeyboard,
            GamepadButton::Rb => GuideChordAction::CaptureScreenshot,
            GamepadButton::Lb => GuideChordAction::ToggleMagnifier,
            GamepadButton::Start => GuideChordAction::CyclePerformanceOverlay,
            GamepadButton::DpadUp => GuideChordAction::BrightnessUp,
            GamepadButton::DpadDown => GuideChordAction::BrightnessDown,
            GamepadButton::DpadRight => GuideChordAction::VolumeUp,
            GamepadButton::DpadLeft => GuideChordAction::VolumeDown,
            _ => return None,
        };

        self.chord_fired_during_hold = true;

        if button.is_repeatable_companion() {
            self.active_repeat = Some(RepeatState {
                button,
                action,
                pressed_at_ms: now_ms,
                last_fired_at_ms: now_ms,
                repeated: false,
            });
        } else {
            self.active_repeat = None;
            if !self.admit_one_shot(action, now_ms) {
                return None;
            }
        }

        Some(action)
    }

    fn admit_one_shot(&mut self, action: GuideChordAction, now_ms: u64) -> bool {
        use GuideChordAction::*;
        let slot = match action {
            ToggleQuickAccess => 0,
            ToggleOnScreenKeyboard => 1,
            CaptureScreenshot => 2,
            ToggleMagnifier => 3,
            CyclePerformanceOverlay => 4,
            OpenSteamMenu => 5,
            _ => return true,
        };
        let bit = 1 << slot;
        if self.one_shot_seen & bit != 0
            && now_ms.saturating_sub(self.one_shot_fired_at_ms[slot]) < DEFAULT_CHORD_DEBOUNCE_MS
        {
            return false;
        }
        self.one_shot_fired_at_ms[slot] = now_ms;
        self.one_shot_seen |= bit;
        true
    }

    fn poll_button_hold(
        &mut self,
        button: GamepadButton,
        now_ms: u64,
    ) -> Option<GuideChordAction> {
        if button == GamepadButton::B {
            return self.check_force_close(now_ms);
        }
        if let Some(rep) = self.active_repeat
            && rep.button == button
        {
            return self.check_repeat(now_ms);
        }
        None
    }

    fn check_force_close(&mut self, now_ms: u64) -> Option<GuideChordAction> {
        let hold = self.force_close_hold.as_mut()?;
        if hold.fired {
            return None;
        }
        if now_ms.saturating_sub(hold.started_at_ms) >= self.config.force_close_hold_ms {
            hold.fired = true;
            self.chord_fired_during_hold = true;
            return Some(GuideChordAction::ForceCloseActiveGame);
        }
        None
    }

    fn check_repeat(&mut self, now_ms: u64) -> Option<GuideChordAction> {
        let rep = self.active_repeat.as_mut()?;
        // The initial press already emitted at this timestamp. A snapshot's
        // tick or duplicate held edge must not emit a second pulse there.
        if now_ms <= rep.last_fired_at_ms {
            return None;
        }
        let interval_ms = self.config.repeat_interval_ms.max(1);
        let due = if !rep.repeated {
            now_ms.saturating_sub(rep.pressed_at_ms) >= self.config.repeat_initial_delay_ms
        } else {
            now_ms.saturating_sub(rep.last_fired_at_ms) >= interval_ms
        };
        if due {
            rep.repeated = true;
            rep.last_fired_at_ms = now_ms;
            self.chord_fired_during_hold = true;
            Some(rep.action)
        } else {
            None
        }
    }
}

/// One localized shortcut row for rendering the hold-Guide chord cheat sheet.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ChordHintEntry {
    pub action: GuideChordAction,
    pub companion: Option<GamepadButton>,
    /// Required continuous hold duration in milliseconds, if applicable (e.g. 1500 ms for `Guide + B`).
    pub hold_ms: Option<u64>,
    pub combo_en: &'static str,
    pub combo_zh_cn: &'static str,
    pub description_en: &'static str,
    pub description_zh_cn: &'static str,
}

impl ChordHintEntry {
    /// Return the localized key-combo label (`zh-CN` when `zh_cn` is `true`, otherwise `en`).
    #[inline]
    pub const fn combo(&self, zh_cn: bool) -> &'static str {
        if zh_cn { self.combo_zh_cn } else { self.combo_en }
    }

    /// Return the localized action description (`zh-CN` when `zh_cn` is `true`, otherwise `en`).
    #[inline]
    pub const fn description(&self, zh_cn: bool) -> &'static str {
        if zh_cn { self.description_zh_cn } else { self.description_en }
    }

    /// Return the localized key-combo label for a BCP-47 / POSIX locale tag (e.g. `"zh-CN"`, `"en-US"`).
    pub fn combo_for_locale(&self, locale: &str) -> &'static str {
        self.combo(is_zh_cn_locale(locale))
    }

    /// Return the localized action description for a BCP-47 / POSIX locale tag (e.g. `"zh-CN"`, `"en-US"`).
    pub fn description_for_locale(&self, locale: &str) -> &'static str {
        self.description(is_zh_cn_locale(locale))
    }
}

fn is_zh_cn_locale(locale: &str) -> bool {
    let lower = locale.trim().to_ascii_lowercase();
    lower == "zh" || lower.starts_with("zh-") || lower.starts_with("zh_")
}

/// Complete hold-Guide chord cheat sheet entries with `en` and `zh-CN` descriptions.
pub const CHORD_HINTS: &[ChordHintEntry] = &[
    ChordHintEntry {
        action: GuideChordAction::ToggleQuickAccess,
        companion: Some(GamepadButton::A),
        hold_ms: None,
        combo_en: "Guide + A",
        combo_zh_cn: "Guide + A",
        description_en: "Toggle Quick Access Menu",
        description_zh_cn: "打开 / 关闭快捷菜单",
    },
    ChordHintEntry {
        action: GuideChordAction::ToggleOnScreenKeyboard,
        companion: Some(GamepadButton::X),
        hold_ms: None,
        combo_en: "Guide + X",
        combo_zh_cn: "Guide + X",
        description_en: "Toggle On-Screen Keyboard",
        description_zh_cn: "打开 / 关闭屏幕键盘",
    },
    ChordHintEntry {
        action: GuideChordAction::CaptureScreenshot,
        companion: Some(GamepadButton::Rb),
        hold_ms: None,
        combo_en: "Guide + RB",
        combo_zh_cn: "Guide + RB",
        description_en: "Take Screenshot",
        description_zh_cn: "截取游戏画面",
    },
    ChordHintEntry {
        action: GuideChordAction::ToggleMagnifier,
        companion: Some(GamepadButton::Lb),
        hold_ms: None,
        combo_en: "Guide + LB",
        combo_zh_cn: "Guide + LB",
        description_en: "Toggle Screen Magnifier",
        description_zh_cn: "开启 / 关闭屏幕放大镜",
    },
    ChordHintEntry {
        action: GuideChordAction::BrightnessUp,
        companion: Some(GamepadButton::DpadUp),
        hold_ms: None,
        combo_en: "Guide + D-Pad Up",
        combo_zh_cn: "Guide + 方向键上",
        description_en: "Increase Brightness",
        description_zh_cn: "提高屏幕亮度",
    },
    ChordHintEntry {
        action: GuideChordAction::BrightnessDown,
        companion: Some(GamepadButton::DpadDown),
        hold_ms: None,
        combo_en: "Guide + D-Pad Down",
        combo_zh_cn: "Guide + 方向键下",
        description_en: "Decrease Brightness",
        description_zh_cn: "降低屏幕亮度",
    },
    ChordHintEntry {
        action: GuideChordAction::VolumeUp,
        companion: Some(GamepadButton::DpadRight),
        hold_ms: None,
        combo_en: "Guide + D-Pad Right",
        combo_zh_cn: "Guide + 方向键右",
        description_en: "Increase Volume",
        description_zh_cn: "提高音量",
    },
    ChordHintEntry {
        action: GuideChordAction::VolumeDown,
        companion: Some(GamepadButton::DpadLeft),
        hold_ms: None,
        combo_en: "Guide + D-Pad Left",
        combo_zh_cn: "Guide + 方向键左",
        description_en: "Decrease Volume",
        description_zh_cn: "降低音量",
    },
    ChordHintEntry {
        action: GuideChordAction::CyclePerformanceOverlay,
        companion: Some(GamepadButton::Start),
        hold_ms: None,
        combo_en: "Guide + Start",
        combo_zh_cn: "Guide + Start",
        description_en: "Cycle Performance Overlay",
        description_zh_cn: "切换性能监控浮层",
    },
    ChordHintEntry {
        action: GuideChordAction::ForceCloseActiveGame,
        companion: Some(GamepadButton::B),
        hold_ms: Some(DEFAULT_FORCE_CLOSE_HOLD_MS),
        combo_en: "Hold Guide + B (1.5s)",
        combo_zh_cn: "长按 Guide + B（1.5 秒）",
        description_en: "Force Close Active Game",
        description_zh_cn: "强制关闭当前游戏",
    },
    ChordHintEntry {
        action: GuideChordAction::OpenSteamMenu,
        companion: None,
        hold_ms: None,
        combo_en: "Tap Guide",
        combo_zh_cn: "短按 Guide",
        description_en: "Open Steam Menu",
        description_zh_cn: "打开 Steam 菜单",
    },
];

/// Return the static list of localized hold-Guide chord cheat sheet entries.
#[inline]
pub const fn chord_hints() -> &'static [ChordHintEntry] {
    CHORD_HINTS
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    #[test]
    fn every_immediate_chord_triggers_and_suppresses_steam_menu() {
        let cases = [
            (GamepadButton::A, GuideChordAction::ToggleQuickAccess),
            (GamepadButton::X, GuideChordAction::ToggleOnScreenKeyboard),
            (GamepadButton::Rb, GuideChordAction::CaptureScreenshot),
            (GamepadButton::Lb, GuideChordAction::ToggleMagnifier),
            (GamepadButton::DpadUp, GuideChordAction::BrightnessUp),
            (GamepadButton::DpadDown, GuideChordAction::BrightnessDown),
            (GamepadButton::DpadRight, GuideChordAction::VolumeUp),
            (GamepadButton::DpadLeft, GuideChordAction::VolumeDown),
            (GamepadButton::Start, GuideChordAction::CyclePerformanceOverlay),
        ];

        for (companion, expected) in cases {
            let mut rec = GuideChordRecognizer::new();
            assert_eq!(rec.on_button(GamepadButton::Guide, true, 100), None);
            assert_eq!(rec.on_button(companion, true, 150), Some(expected));
            assert_eq!(rec.on_button(companion, false, 200), None);
            // Releasing Guide well before 650 ms must NOT emit OpenSteamMenu
            // because a chord fired during this Guide hold.
            assert_eq!(
                rec.on_button(GamepadButton::Guide, false, 250),
                None,
                "Guide release must be suppressed after {expected:?}"
            );
        }
    }

    #[test]
    fn bare_short_guide_release_opens_steam_menu() {
        let mut rec = GuideChordRecognizer::new();
        assert_eq!(rec.on_button(GamepadButton::Guide, true, 1_000), None);
        assert!(rec.is_guide_held());
        assert_eq!(rec.tick(1_500), Vec::<GuideChordAction>::new());
        assert_eq!(
            rec.on_button(GamepadButton::Guide, false, 1_649),
            Some(GuideChordAction::OpenSteamMenu)
        );
        assert!(!rec.is_guide_held());
    }

    #[test]
    fn bare_long_guide_hold_shows_cheat_sheet_and_suppresses_menu_on_release() {
        let mut rec = GuideChordRecognizer::new();
        assert_eq!(rec.on_button(GamepadButton::Guide, true, 0), None);
        assert_eq!(rec.tick(649), Vec::<GuideChordAction>::new());
        assert!(!rec.is_cheat_sheet_visible());

        assert_eq!(rec.tick(650), vec![GuideChordAction::ShowChordCheatSheet]);
        assert!(rec.is_cheat_sheet_visible());

        // Subsequent ticks must not spam ShowChordCheatSheet.
        assert_eq!(rec.tick(900), Vec::<GuideChordAction>::new());
        assert!(rec.is_cheat_sheet_visible());

        // Releasing Guide after long hold must not open Steam Menu.
        assert_eq!(rec.on_button(GamepadButton::Guide, false, 1_000), None);
        assert!(!rec.is_cheat_sheet_visible());
    }

    #[test]
    fn cheat_sheet_then_chord_still_works_and_suppresses_menu() {
        let mut rec = GuideChordRecognizer::new();
        assert_eq!(rec.on_button(GamepadButton::Guide, true, 0), None);
        assert_eq!(rec.tick(700), vec![GuideChordAction::ShowChordCheatSheet]);
        assert!(rec.is_cheat_sheet_visible());

        // User sees cheat sheet and presses X for OSK.
        assert_eq!(
            rec.on_button(GamepadButton::X, true, 800),
            Some(GuideChordAction::ToggleOnScreenKeyboard)
        );
        assert!(!rec.is_cheat_sheet_visible());
        assert_eq!(rec.on_button(GamepadButton::X, false, 850), None);
        assert_eq!(rec.on_button(GamepadButton::Guide, false, 900), None);
    }

    #[test]
    fn one_shot_chords_do_not_double_fire_while_held() {
        let one_shots = [
            (GamepadButton::A, GuideChordAction::ToggleQuickAccess),
            (GamepadButton::X, GuideChordAction::ToggleOnScreenKeyboard),
            (GamepadButton::Rb, GuideChordAction::CaptureScreenshot),
            (GamepadButton::Lb, GuideChordAction::ToggleMagnifier),
            (GamepadButton::Start, GuideChordAction::CyclePerformanceOverlay),
        ];

        for (btn, expected) in one_shots {
            let mut rec = GuideChordRecognizer::new();
            assert_eq!(rec.on_button(GamepadButton::Guide, true, 0), None);
            assert_eq!(rec.on_button(btn, true, 50), Some(expected));

            // Holding for seconds with repeated pressed events and ticks must NOT double-fire.
            for t in [100_u64, 500, 700, 1_000, 2_000] {
                assert_eq!(rec.on_button(btn, true, t), None);
                assert_eq!(rec.tick(t), Vec::<GuideChordAction>::new());
            }

            // Releasing and pressing again intentionally fires a second time.
            assert_eq!(rec.on_button(btn, false, 2_100), None);
            assert_eq!(rec.on_button(btn, true, 2_200), Some(expected));
        }
    }

    #[test]
    fn force_close_requires_continuous_1500ms_hold() {
        let mut rec = GuideChordRecognizer::new();
        assert_eq!(rec.on_button(GamepadButton::Guide, true, 100), None);
        assert_eq!(rec.on_button(GamepadButton::B, true, 200), None);

        // Just before 1500 ms elapsed from B press (200 + 1499 = 1699).
        assert_eq!(rec.tick(1_699), Vec::<GuideChordAction>::new());
        let progress = rec.force_close_progress(1_699).expect("force close active");
        assert!(progress > 0.99 && progress < 1.0);

        // Exactly at 1500 ms elapsed (200 + 1500 = 1700).
        assert_eq!(
            rec.tick(1_700),
            vec![GuideChordAction::ForceCloseActiveGame]
        );
        assert_eq!(rec.force_close_progress(1_700), Some(1.0));

        // Must NOT fire again while still held.
        assert_eq!(rec.tick(3_000), Vec::<GuideChordAction>::new());
        assert_eq!(rec.on_button(GamepadButton::B, true, 3_200), None);

        // Releasing B and Guide does not emit OpenSteamMenu.
        assert_eq!(rec.on_button(GamepadButton::B, false, 3_300), None);
        assert_eq!(rec.on_button(GamepadButton::Guide, false, 3_400), None);
    }

    #[test]
    fn force_close_cancels_cleanly_on_early_b_release() {
        let mut rec = GuideChordRecognizer::new();
        assert_eq!(rec.on_button(GamepadButton::Guide, true, 0), None);
        assert_eq!(rec.on_button(GamepadButton::B, true, 100), None);
        assert_eq!(rec.tick(1_000), Vec::<GuideChordAction>::new());

        // Release B early at 1200 ms (elapsed = 1100 ms < 1500 ms).
        assert_eq!(rec.on_button(GamepadButton::B, false, 1_200), None);
        assert_eq!(rec.force_close_progress(1_200), None);

        // Even well past 1600 ms, ForceCloseActiveGame must NOT fire.
        assert_eq!(rec.tick(2_500), Vec::<GuideChordAction>::new());
        assert_eq!(rec.on_button(GamepadButton::Guide, false, 2_600), None);
    }

    #[test]
    fn force_close_cancels_cleanly_on_early_guide_release() {
        let mut rec = GuideChordRecognizer::new();
        assert_eq!(rec.on_button(GamepadButton::Guide, true, 0), None);
        assert_eq!(rec.on_button(GamepadButton::B, true, 100), None);
        assert_eq!(rec.tick(1_000), Vec::<GuideChordAction>::new());

        // Release Guide early while B is still held.
        assert_eq!(rec.on_button(GamepadButton::Guide, false, 1_200), None);
        assert_eq!(rec.force_close_progress(1_200), None);
        assert_eq!(rec.tick(2_500), Vec::<GuideChordAction>::new());
        assert_eq!(rec.on_button(GamepadButton::B, false, 2_600), None);
    }

    #[test]
    fn repeat_throttling_for_volume_and_brightness() {
        let repeatable = [
            (GamepadButton::DpadUp, GuideChordAction::BrightnessUp),
            (GamepadButton::DpadDown, GuideChordAction::BrightnessDown),
            (GamepadButton::DpadRight, GuideChordAction::VolumeUp),
            (GamepadButton::DpadLeft, GuideChordAction::VolumeDown),
        ];

        for (btn, expected) in repeatable {
            let mut rec = GuideChordRecognizer::new();
            assert_eq!(rec.on_button(GamepadButton::Guide, true, 0), None);
            // Immediate initial fire on press.
            assert_eq!(rec.on_button(btn, true, 100), Some(expected));

            // Before initial delay (400 ms): throttled.
            assert_eq!(rec.tick(200), Vec::<GuideChordAction>::new());
            assert_eq!(rec.tick(499), Vec::<GuideChordAction>::new());
            assert_eq!(rec.on_button(btn, true, 499), None);

            // At initial delay (100 + 400 = 500): first repeat fires.
            assert_eq!(rec.tick(500), vec![expected]);

            // Before repeat interval (120 ms): throttled.
            assert_eq!(rec.tick(550), Vec::<GuideChordAction>::new());
            assert_eq!(rec.tick(619), Vec::<GuideChordAction>::new());

            // At repeat interval (500 + 120 = 620): second repeat fires.
            assert_eq!(rec.tick(620), vec![expected]);

            // Release stops repeating.
            assert_eq!(rec.on_button(btn, false, 650), None);
            assert_eq!(rec.tick(1_000), Vec::<GuideChordAction>::new());
            assert_eq!(rec.on_button(GamepadButton::Guide, false, 1_050), None);
        }
    }

    #[test]
    fn swallows_companion_buttons_during_guide_hold_and_until_release() {
        let mut rec = GuideChordRecognizer::new();

        // When Guide is NOT held, companion buttons are not swallowed; Guide itself is.
        assert!(rec.should_swallow_button(GamepadButton::Guide));
        assert!(!rec.should_swallow_button(GamepadButton::A));
        assert!(!rec.should_swallow_button(GamepadButton::X));
        assert!(!rec.should_swallow_button(GamepadButton::Rb));
        assert!(!rec.should_swallow_button(GamepadButton::B));

        // Hold Guide: all chord companions are swallowed, non-companions (e.g. Y) are not.
        assert_eq!(rec.on_button(GamepadButton::Guide, true, 0), None);
        assert!(rec.should_swallow_button(GamepadButton::A));
        assert!(rec.should_swallow_button(GamepadButton::X));
        assert!(rec.should_swallow_button(GamepadButton::Rb));
        assert!(rec.should_swallow_button(GamepadButton::B));
        assert!(!rec.should_swallow_button(GamepadButton::Y));

        // Press A while Guide is held, then release Guide BEFORE releasing A.
        assert_eq!(
            rec.on_button(GamepadButton::A, true, 50),
            Some(GuideChordAction::ToggleQuickAccess)
        );
        assert!(rec.last_event_swallowed());
        assert_eq!(rec.on_button(GamepadButton::Guide, false, 100), None);

        // A must remain swallowed until released so the game never sees a stray A press/release,
        // while other companions (like X) are immediately un-swallowed.
        assert!(rec.should_swallow_button(GamepadButton::A));
        assert!(!rec.should_swallow_button(GamepadButton::X));

        assert_eq!(rec.on_button(GamepadButton::A, false, 150), None);
        assert!(rec.last_event_swallowed());
        assert!(!rec.should_swallow_button(GamepadButton::A));
    }

    #[test]
    fn button_held_before_guide_is_not_swallowed_and_does_not_fire_chord() {
        let mut rec = GuideChordRecognizer::new();

        // Player is already holding A in-game before pressing Guide.
        assert_eq!(rec.on_button(GamepadButton::A, true, 0), None);
        assert!(!rec.last_event_swallowed());

        // Pressing Guide must not trigger ToggleQuickAccess or swallow the pre-held A.
        assert_eq!(rec.on_button(GamepadButton::Guide, true, 100), None);
        assert!(!rec.should_swallow_button(GamepadButton::A));
        // Other companions (like X) ARE swallowed.
        assert!(rec.should_swallow_button(GamepadButton::X));

        // Releasing pre-held A is forwarded to the game (not swallowed).
        assert_eq!(rec.on_button(GamepadButton::A, false, 150), None);
        assert!(!rec.last_event_swallowed());

        // Pressing A again while Guide is still held IS now a chord and swallowed.
        assert_eq!(
            rec.on_button(GamepadButton::A, true, 200),
            Some(GuideChordAction::ToggleQuickAccess)
        );
        assert!(rec.last_event_swallowed());
    }

    #[test]
    fn update_xinput_mask_handles_simultaneous_guide_and_companion() {
        let mut rec = GuideChordRecognizer::new();
        let mask = GamepadButton::Guide.bit() | GamepadButton::Rb.bit();
        assert_eq!(
            rec.update_xinput_mask(mask, 100),
            vec![GuideChordAction::CaptureScreenshot]
        );
        // Releasing both on the same frame must not open Steam Menu.
        assert_eq!(rec.update_xinput_mask(0, 200), Vec::<GuideChordAction>::new());
    }

    #[test]
    fn chord_hints_localization_completeness() {
        let hints = chord_hints();
        assert_eq!(hints.len(), 11);

        let required_actions = [
            GuideChordAction::ToggleQuickAccess,
            GuideChordAction::ToggleOnScreenKeyboard,
            GuideChordAction::CaptureScreenshot,
            GuideChordAction::ToggleMagnifier,
            GuideChordAction::BrightnessUp,
            GuideChordAction::BrightnessDown,
            GuideChordAction::VolumeUp,
            GuideChordAction::VolumeDown,
            GuideChordAction::CyclePerformanceOverlay,
            GuideChordAction::ForceCloseActiveGame,
            GuideChordAction::OpenSteamMenu,
        ];

        let mut seen = HashSet::new();
        for entry in hints {
            assert!(
                seen.insert(entry.action),
                "duplicate hint entry for {:?}",
                entry.action
            );
            assert!(
                !entry.combo_en.trim().is_empty(),
                "empty combo_en for {:?}",
                entry.action
            );
            assert!(
                !entry.combo_zh_cn.trim().is_empty(),
                "empty combo_zh_cn for {:?}",
                entry.action
            );
            assert!(
                !entry.description_en.trim().is_empty(),
                "empty description_en for {:?}",
                entry.action
            );
            assert!(
                !entry.description_zh_cn.trim().is_empty(),
                "empty description_zh_cn for {:?}",
                entry.action
            );
            // Verify zh-CN description actually contains CJK characters (not untranslated English).
            assert!(
                entry
                    .description_zh_cn
                    .chars()
                    .any(|c| ('\u{4E00}'..='\u{9FFF}').contains(&c)),
                "description_zh_cn missing Chinese characters for {:?}: {}",
                entry.action,
                entry.description_zh_cn
            );
            // Verify locale lookup helpers return the right variant.
            assert_eq!(entry.description_for_locale("zh-CN"), entry.description_zh_cn);
            assert_eq!(entry.description_for_locale("zh_CN"), entry.description_zh_cn);
            assert_eq!(entry.description_for_locale("en-US"), entry.description_en);
            assert_eq!(entry.combo_for_locale("zh-CN"), entry.combo_zh_cn);
            assert_eq!(entry.combo_for_locale("en"), entry.combo_en);
        }

        for action in required_actions {
            assert!(
                seen.contains(&action),
                "missing cheat sheet entry for {action:?}"
            );
        }

        let force_close = hints
            .iter()
            .find(|h| h.action == GuideChordAction::ForceCloseActiveGame)
            .expect("ForceCloseActiveGame hint");
        assert_eq!(force_close.hold_ms, Some(DEFAULT_FORCE_CLOSE_HOLD_MS));
        assert_eq!(force_close.companion, Some(GamepadButton::B));
    }

    #[test]
    fn one_shot_chord_and_guide_menu_debounce_blocks_contact_bounce() {
        let mut rec = GuideChordRecognizer::new();
        assert_eq!(rec.on_button(GamepadButton::Guide, true, 100), None);
        assert_eq!(
            rec.on_button(GamepadButton::A, true, 120),
            Some(GuideChordAction::ToggleQuickAccess)
        );
        // Mechanical switch bounce 10 ms later must be debounced.
        assert_eq!(rec.on_button(GamepadButton::A, false, 125), None);
        assert_eq!(rec.on_button(GamepadButton::A, true, 130), None);
        // Different companion chord within the same window still fires immediately.
        assert_eq!(
            rec.on_button(GamepadButton::X, true, 135),
            Some(GuideChordAction::ToggleOnScreenKeyboard)
        );
        // Intentional re-press after debounce window fires cleanly.
        assert_eq!(rec.on_button(GamepadButton::A, false, 140), None);
        assert_eq!(
            rec.on_button(GamepadButton::A, true, 120 + DEFAULT_CHORD_DEBOUNCE_MS),
            Some(GuideChordAction::ToggleQuickAccess)
        );
        assert_eq!(rec.on_button(GamepadButton::Guide, false, 200), None);

        // Bare Guide menu tap bounce within DEFAULT_CHORD_DEBOUNCE_MS is suppressed.
        let mut menu_rec = GuideChordRecognizer::new();
        assert_eq!(menu_rec.on_button(GamepadButton::Guide, true, 100), None);
        assert_eq!(
            menu_rec.on_button(GamepadButton::Guide, false, 150),
            Some(GuideChordAction::OpenSteamMenu)
        );
        assert_eq!(menu_rec.on_button(GamepadButton::Guide, true, 155), None);
        assert_eq!(menu_rec.on_button(GamepadButton::Guide, false, 160), None);
        // Tap after debounce window fires normally.
        assert_eq!(menu_rec.on_button(GamepadButton::Guide, true, 200), None);
        assert_eq!(
            menu_rec.on_button(GamepadButton::Guide, false, 220),
            Some(GuideChordAction::OpenSteamMenu)
        );
    }


    #[test]
    fn overlapping_one_shots_cannot_overwrite_each_others_debounce() {
        use GamepadButton::*;
        use GuideChordAction::*;

        // Replay both ingress formats. Guide and A first share timestamp zero;
        // X overlaps A, then A bounces while X is still down.
        for snapshots in [false, true] {
            let mut rec = GuideChordRecognizer::new();
            let mut mask = 0;
            let mut edge = |rec: &mut GuideChordRecognizer, button: GamepadButton, down, at| {
                if !snapshots {
                    return rec.on_button(button, down, at).into_iter().collect::<Vec<_>>();
                }
                if down {
                    mask |= button.bit();
                } else {
                    mask &= !button.bit();
                }
                rec.update_xinput_mask(mask, at)
            };
            assert!(edge(&mut rec, Guide, true, 0).is_empty());
            assert_eq!(edge(&mut rec, A, true, 0), vec![ToggleQuickAccess]);
            assert_eq!(edge(&mut rec, X, true, 5), vec![ToggleOnScreenKeyboard]);
            assert!(edge(&mut rec, A, false, 8).is_empty());
            assert!(rec.last_event_swallowed());
            assert!(edge(&mut rec, A, true, 10).is_empty());
            assert!(rec.last_event_swallowed());
            assert!(edge(&mut rec, A, false, 12).is_empty());
            // A's own exact threshold, not the time of X or the suppressed bounce.
            assert_eq!(
                edge(&mut rec, A, true, DEFAULT_CHORD_DEBOUNCE_MS),
                vec![ToggleQuickAccess]
            );
            assert!(edge(&mut rec, Guide, false, 31).is_empty());
            assert!(rec.should_swallow_button(A) && rec.should_swallow_button(X));
            assert!(edge(&mut rec, A, false, 32).is_empty());
            assert!(rec.last_event_swallowed());
            assert!(edge(&mut rec, X, false, 33).is_empty());
            assert!(rec.last_event_swallowed());
            assert!(!rec.should_swallow_button(A) && !rec.should_swallow_button(X));
        }
    }

    #[test]
    fn bare_guide_debounce_survives_an_intervening_chord() {
        use GamepadButton::*;
        use GuideChordAction::*;

        let mut rec = GuideChordRecognizer::new();
        assert_eq!(rec.on_button(Guide, true, 100), None);
        assert_eq!(rec.on_button(Guide, false, 102), Some(OpenSteamMenu));
        assert_eq!(rec.on_button(Guide, true, 105), None);
        assert_eq!(rec.on_button(A, true, 106), Some(ToggleQuickAccess));
        assert_eq!(rec.on_button(Guide, false, 107), None);
        assert_eq!(rec.on_button(A, false, 108), None);
        assert_eq!(rec.on_button(Guide, true, 110), None);
        assert_eq!(rec.on_button(Guide, false, 113), None);
        assert_eq!(rec.on_button(Guide, true, 130), None);
        assert_eq!(rec.on_button(Guide, false, 132), Some(OpenSteamMenu));
    }

    #[test]
    fn disconnect_without_releases_resets_all_one_shot_debounce() {
        use GamepadButton::*;
        use GuideChordAction::*;

        let mut rec = GuideChordRecognizer::new();
        assert!(rec.update_xinput_mask(Guide.bit(), 100).is_empty());
        assert_eq!(
            rec.update_xinput_mask(Guide.bit() | A.bit() | X.bit(), 102),
            vec![ToggleQuickAccess, ToggleOnScreenKeyboard]
        );
        assert!(rec.should_swallow_button(A) && rec.should_swallow_button(X));
        // Disconnect delivers no key-up. A fresh sample for the next device
        // must not inherit the Guide hold or either action's debounce.
        rec.reset();
        assert!(!rec.is_guide_held());
        assert!(!rec.should_swallow_button(A) && !rec.should_swallow_button(X));
        assert!(rec.tick(103).is_empty());
        assert_eq!(
            rec.update_xinput_mask(Guide.bit() | A.bit() | X.bit(), 105),
            vec![ToggleQuickAccess, ToggleOnScreenKeyboard]
        );
        assert!(rec.update_xinput_mask(A.bit() | X.bit(), 106).is_empty());
        assert!(rec.update_xinput_mask(0, 107).is_empty());
        assert!(!rec.should_swallow_button(A) && !rec.should_swallow_button(X));
    }

    #[test]
    fn pressing_other_companion_cancels_pending_force_close_hold() {
        let mut rec = GuideChordRecognizer::new();
        assert_eq!(rec.on_button(GamepadButton::Guide, true, 0), None);
        assert_eq!(rec.on_button(GamepadButton::B, true, 100), None);
        assert!(rec.force_close_progress(500).is_some());

        // Pressing A mid-hold cancels the pending force-close countdown.
        assert_eq!(
            rec.on_button(GamepadButton::A, true, 600),
            Some(GuideChordAction::ToggleQuickAccess)
        );
        assert_eq!(rec.force_close_progress(600), None);
        assert_eq!(rec.tick(2_500), Vec::<GuideChordAction>::new());
    }

    #[test]
    fn opposing_dpad_conflict_is_suppressed_and_cancels_repeat() {
        let mut rec = GuideChordRecognizer::new();
        assert_eq!(rec.on_button(GamepadButton::Guide, true, 0), None);
        assert_eq!(
            rec.on_button(GamepadButton::DpadUp, true, 100),
            Some(GuideChordAction::BrightnessUp)
        );
        // Pressing opposing DpadDown while DpadUp is held must NOT fire and must cancel repeat.
        assert_eq!(rec.on_button(GamepadButton::DpadDown, true, 150), None);
        assert!(rec.last_event_swallowed());
        assert_eq!(rec.tick(1_000), Vec::<GuideChordAction>::new());

        // Simultaneous opposing D-pad bits in update_xinput_mask emit neither direction.
        let mut mask_rec = GuideChordRecognizer::new();
        let conflict_mask = GamepadButton::Guide.bit()
            | GamepadButton::DpadLeft.bit()
            | GamepadButton::DpadRight.bit();
        assert_eq!(
            mask_rec.update_xinput_mask(conflict_mask, 100),
            Vec::<GuideChordAction>::new()
        );
        assert!(mask_rec.should_swallow_button(GamepadButton::DpadLeft));
        assert!(mask_rec.should_swallow_button(GamepadButton::DpadRight));
        // Releasing all does not emit OpenSteamMenu.
        assert_eq!(mask_rec.update_xinput_mask(0, 200), Vec::<GuideChordAction>::new());
    }

    #[test]
    fn snapshot_dpad_replacement_is_independent_of_button_order() {
        use GamepadButton::*;
        use GuideChordAction::*;
        for (first, next, first_action, next_action) in [
            (DpadRight, DpadLeft, VolumeUp, VolumeDown),
            (DpadLeft, DpadRight, VolumeDown, VolumeUp),
            (DpadDown, DpadUp, BrightnessDown, BrightnessUp),
            (DpadUp, DpadDown, BrightnessUp, BrightnessDown),
        ] {
            let mut rec = GuideChordRecognizer::new();
            assert_eq!(rec.update_xinput_mask(Guide.bit() | first.bit(), 10), vec![first_action]);
            assert_eq!(rec.update_xinput_mask(Guide.bit() | next.bit(), 20), vec![next_action]);
            assert_eq!(rec.tick(420), vec![next_action]);
            assert!(rec.update_xinput_mask(next.bit(), 421).is_empty());
            assert!(rec.should_swallow_button(next));
            assert!(rec.update_xinput_mask(0, 422).is_empty());
            assert!(rec.last_event_swallowed());
            assert!(!rec.should_swallow_button(next));
        }
    }

    #[test]
    fn snapshot_guide_up_does_not_admit_a_new_partner_into_the_old_gesture() {
        use GamepadButton::*;
        let mut rec = GuideChordRecognizer::new();
        assert!(rec.update_xinput_mask(Guide.bit(), 10).is_empty());
        assert_eq!(rec.update_xinput_mask(A.bit(), 40), vec![GuideChordAction::OpenSteamMenu]);
        assert!(!rec.should_swallow_button(A));
        assert!(rec.update_xinput_mask(0, 50).is_empty());
        assert!(!rec.last_event_swallowed());
        assert_eq!(
            rec.update_xinput_mask(Guide.bit() | A.bit(), 90),
            vec![GuideChordAction::ToggleQuickAccess]
        );
        assert!(rec.update_xinput_mask(A.bit(), 100).is_empty());
        assert!(rec.should_swallow_button(A));
        assert!(rec.update_xinput_mask(0, 120).is_empty());
        assert!(rec.last_event_swallowed());
    }

    #[test]
    fn conflicting_snapshot_and_reset_do_not_replay_a_pending_long_chord() {
        use GamepadButton::*;
        let mut rec = GuideChordRecognizer::new();
        let hold = Guide.bit() | B.bit();
        assert!(rec.update_xinput_mask(hold, 100).is_empty());
        assert!(rec.force_close_progress(1599).is_some());
        assert!(rec.update_xinput_mask(hold | DpadUp.bit() | DpadDown.bit(), 1600).is_empty());
        assert!(rec.force_close_progress(1600).is_none());
        assert!(rec.update_xinput_mask(hold, 1700).is_empty());
        assert!(rec.update_xinput_mask(Guide.bit(), 1710).is_empty());
        assert!(rec.update_xinput_mask(hold, 1720).is_empty());
        rec.reset();
        assert!(rec.on_button(B, false, 1740).is_none());
        assert!(rec.on_button(Guide, false, 1750).is_none());
        assert!(rec.tick(3220).is_empty());
        assert_eq!(
            rec.update_xinput_mask(Guide.bit() | Rb.bit(), 3300),
            vec![GuideChordAction::CaptureScreenshot]
        );
    }

    #[test]
    fn m48x_guide_repeat_retains_release_owner_across_reentry_and_reset() {
        use GamepadButton::*;
        use GuideChordAction::*;

        for snapshots in [false, true] {
            let mut mask = 0;
            let mut rec = GuideChordRecognizer::new();
            let mut edge = |rec: &mut GuideChordRecognizer, button: GamepadButton, down, at| {
                if !snapshots {
                    return rec.on_button(button, down, at).into_iter().collect::<Vec<_>>();
                }
                if down {
                    mask |= button.bit();
                } else {
                    mask &= !button.bit();
                }
                rec.update_xinput_mask(mask, at)
            };

            assert!(edge(&mut rec, Y, true, 1).is_empty());
            assert!(edge(&mut rec, Guide, true, 10).is_empty());
            assert!(!rec.should_swallow_button(Y));
            assert!(edge(&mut rec, Y, false, 11).is_empty());
            assert!(!rec.last_event_swallowed());
            assert_eq!(edge(&mut rec, DpadRight, true, 20), vec![VolumeUp]);
            assert!(rec.last_event_swallowed());
            assert!(edge(&mut rec, DpadRight, true, 419).is_empty());
            assert_eq!(edge(&mut rec, DpadRight, true, 420), vec![VolumeUp]);
            assert!(rec.tick(420).is_empty(), "same instant cannot repeat twice");
            assert!(edge(&mut rec, Guide, false, 421).is_empty());
            assert!(rec.should_swallow_button(DpadRight));

            assert!(edge(&mut rec, Guide, true, 422).is_empty());
            assert!(edge(&mut rec, DpadRight, true, 423).is_empty());
            assert!(rec.should_swallow_button(DpadRight), "old gesture owns key-up");
            assert_eq!(edge(&mut rec, A, true, 424), vec![ToggleQuickAccess]);
            assert!(edge(&mut rec, A, true, 425).is_empty());
            assert!(edge(&mut rec, A, false, 426).is_empty());
            assert!(rec.last_event_swallowed());
            assert!(edge(&mut rec, DpadRight, false, 427).is_empty());
            assert!(rec.last_event_swallowed());
            assert_eq!(edge(&mut rec, DpadRight, true, 428), vec![VolumeUp]);

            // The caller's reset boundary has no key-up. It retires the old
            // repeater and consumption ownership without changing defaults.
            rec.reset();
            assert!(!rec.is_guide_held());
            assert!(!rec.should_swallow_button(DpadRight));
            assert!(!rec.last_event_swallowed());
            assert!(edge(&mut rec, Guide, false, 429).is_empty());
            assert!(edge(&mut rec, DpadRight, false, 430).is_empty());
            assert!(rec.tick(828).is_empty());
            assert!(edge(&mut rec, A, true, 829).is_empty());
            assert!(!rec.last_event_swallowed());
            assert!(edge(&mut rec, A, false, 830).is_empty());
            assert!(!rec.last_event_swallowed());
            assert!(edge(&mut rec, Guide, true, 831).is_empty());
            assert_eq!(edge(&mut rec, Guide, false, 832), vec![OpenSteamMenu]);
        }
    }

    #[test]
    fn m48x_guide_long_hold_uses_only_fresh_press_at_exact_boundary() {
        use GamepadButton::*;
        use GuideChordAction::*;

        for snapshots in [false, true] {
            let mut mask = 0;
            let mut rec = GuideChordRecognizer::new();
            let mut edge = |rec: &mut GuideChordRecognizer, button: GamepadButton, down, at| {
                if !snapshots {
                    return rec.on_button(button, down, at).into_iter().collect::<Vec<_>>();
                }
                if down {
                    mask |= button.bit();
                } else {
                    mask &= !button.bit();
                }
                rec.update_xinput_mask(mask, at)
            };

            assert!(edge(&mut rec, Guide, true, 10).is_empty());
            assert!(edge(&mut rec, B, true, 20).is_empty());
            assert!(rec.force_close_progress(1_519).is_some_and(|p| p < 1.0));
            assert!(edge(&mut rec, B, false, 1_520).is_empty());
            assert!(rec.last_event_swallowed());
            assert!(rec.force_close_progress(1_520).is_none());
            assert!(rec.tick(1_520).is_empty(), "released hold cannot mature");

            assert!(edge(&mut rec, B, true, 1_521).is_empty());
            assert!(edge(&mut rec, Guide, false, 1_522).is_empty());
            assert!(rec.should_swallow_button(B));
            assert!(edge(&mut rec, Guide, true, 1_523).is_empty());
            assert!(edge(&mut rec, B, true, 1_524).is_empty());
            assert!(edge(&mut rec, Y, true, 1_525).is_empty());
            assert!(!rec.should_swallow_button(Y));
            assert!(edge(&mut rec, Y, false, 1_526).is_empty());
            assert!(!rec.last_event_swallowed());
            assert!(rec.force_close_progress(1_526).is_none(), "old B must not rearm");
            assert!(edge(&mut rec, B, false, 1_527).is_empty());
            assert!(rec.last_event_swallowed());
            assert!(edge(&mut rec, B, true, 1_528).is_empty());
            assert!(rec.tick(3_027).is_empty());
            assert_eq!(rec.tick(3_028), vec![ForceCloseActiveGame]);
            assert!(edge(&mut rec, B, true, 3_028).is_empty());
            assert!(rec.tick(3_029).is_empty());
            assert!(edge(&mut rec, Guide, false, 3_030).is_empty());
            assert!(edge(&mut rec, B, false, 3_031).is_empty());
            assert!(rec.last_event_swallowed());
            assert!(!rec.should_swallow_button(B));
            assert!(edge(&mut rec, B, true, 3_032).is_empty());
            assert!(!rec.last_event_swallowed());
            assert!(edge(&mut rec, B, false, 3_033).is_empty());
            assert!(!rec.last_event_swallowed());
        }
    }

    #[test]
    fn zero_repeat_interval_is_clamped_to_prevent_same_ms_spam() {
        let mut rec = GuideChordRecognizer::with_config(GuideChordConfig {
            repeat_initial_delay_ms: 100,
            repeat_interval_ms: 0,
            ..GuideChordConfig::default()
        });
        assert_eq!(rec.on_button(GamepadButton::Guide, true, 0), None);
        assert_eq!(
            rec.on_button(GamepadButton::DpadRight, true, 50),
            Some(GuideChordAction::VolumeUp)
        );
        // First repeat fires at 50 + 100 = 150.
        assert_eq!(rec.tick(150), vec![GuideChordAction::VolumeUp]);
        // Calling tick again at the exact same millisecond must not spam.
        assert_eq!(rec.tick(150), Vec::<GuideChordAction>::new());
        // Next millisecond fires cleanly.
        assert_eq!(rec.tick(151), vec![GuideChordAction::VolumeUp]);
    }

    #[test]
    fn w53_m49s_replacement_on_repeat_deadline_has_only_new_action() {
        use GamepadButton::*;
        use GuideChordAction::*;

        let mut rec = GuideChordRecognizer::new();
        let held = Guide.bit();
        assert_eq!(rec.update_xinput_mask(held | DpadRight.bit(), 10), vec![VolumeUp]);
        assert!(rec.update_xinput_mask(held | DpadRight.bit(), 409).is_empty());
        // Release Right and press Left in the snapshot for Right's first
        // repeat. The old pulse must not escape before the replacement.
        assert_eq!(rec.update_xinput_mask(held | DpadLeft.bit(), 410), vec![VolumeDown]);
        assert!(rec.update_xinput_mask(held | DpadLeft.bit(), 410).is_empty());
        assert!(rec.pressed_mask & DpadRight.bit() == 0);
        assert!(rec.update_xinput_mask(held, 410).is_empty());
        assert!(rec.last_event_swallowed());

        // A real down/up pair with one timestamp cancels the long hold; a
        // later tick must emit neither the old D-pad repeat nor ForceClose.
        assert!(rec.update_xinput_mask(held | B.bit(), 410).is_empty());
        assert!(rec.update_xinput_mask(held, 410).is_empty());
        assert!(rec.last_event_swallowed());
        assert!(rec.force_close_progress(410).is_none());
        assert!(rec.update_xinput_mask(held, 1910).is_empty());
        assert!(rec.update_xinput_mask(0, 1910).is_empty());
        assert_eq!(rec.update_xinput_mask(held | X.bit(), 2000), vec![ToggleOnScreenKeyboard]);
        assert!(rec.update_xinput_mask(X.bit(), 2000).is_empty());
        assert!(rec.should_swallow_button(X));
        assert!(rec.update_xinput_mask(0, 2000).is_empty());
        assert!(rec.last_event_swallowed());
        assert!(!rec.should_swallow_button(X));
    }


    #[test]
    fn fresh_long_chord_cannot_arm_alongside_an_immediate_peer() {
        use GamepadButton::*;
        use GuideChordAction::*;

        for delay in [DEFAULT_FORCE_CLOSE_HOLD_MS, 0] {
            for (peer, action) in [
                (A, ToggleQuickAccess),
                (X, ToggleOnScreenKeyboard),
                (Lb, ToggleMagnifier),
                (Rb, CaptureScreenshot),
                (Start, CyclePerformanceOverlay),
            ] {
                for guide_was_down in [false, true] {
                    let mut rec = GuideChordRecognizer::with_config(GuideChordConfig {
                        force_close_hold_ms: delay,
                        ..GuideChordConfig::default()
                    });
                    let guide = Guide.bit();
                    let competing = guide | B.bit() | peer.bit();
                    if guide_was_down {
                        assert!(rec.update_xinput_mask(guide, 5).is_empty());
                    }
                    assert_eq!(rec.update_xinput_mask(competing, 10), vec![action]);
                    assert_eq!(rec.force_close_progress(10), None, "peer {peer:?}");

                    // The peer's release cannot turn the old B into a newly pressed B.
                    assert!(rec.update_xinput_mask(guide | B.bit(), 11).is_empty());
                    let after_deadline = DEFAULT_FORCE_CLOSE_HOLD_MS + 11;
                    assert!(rec.update_xinput_mask(guide | B.bit(), after_deadline).is_empty());
                    assert!(rec.update_xinput_mask(B.bit(), after_deadline + 1).is_empty());
                    assert!(rec.should_swallow_button(B));
                    assert!(rec.update_xinput_mask(0, after_deadline + 2).is_empty());
                    assert!(rec.last_event_swallowed(), "rejected chord still owns B's release");
                    assert!(!rec.should_swallow_button(B));

                    // A standalone B down/up is not consumed. A fresh Guide tap still works.
                    assert_eq!(rec.on_button(B, true, after_deadline + 3), None);
                    assert!(!rec.last_event_swallowed());
                    assert_eq!(rec.on_button(B, false, after_deadline + 4), None);
                    assert!(!rec.last_event_swallowed());
                    assert!(rec.update_xinput_mask(guide, after_deadline + 5).is_empty());
                    assert_eq!(rec.update_xinput_mask(0, after_deadline + 6), vec![OpenSteamMenu]);
                }
            }
        }
    }

    #[test]
    fn opposing_snapshot_peers_cancel_unscheduled_long_chord_without_poisoning_fresh_press() {
        use GamepadButton::*;
        use GuideChordAction::*;

        for pair in [DpadUp.bit() | DpadDown.bit(), DpadLeft.bit() | DpadRight.bit()] {
            let mut rec = GuideChordRecognizer::new();
            let guide = Guide.bit();
            assert!(rec.update_xinput_mask(guide | B.bit() | pair, 10).is_empty());
            assert_eq!(rec.force_close_progress(10), None);
            assert!(rec.update_xinput_mask(guide | B.bit(), 11).is_empty());
            assert!(rec.tick(1510).is_empty());
            assert!(rec.update_xinput_mask(guide, 1511).is_empty());
            assert!(rec.last_event_swallowed());

            // Y is not a Guide peer and must not suppress a genuinely new B press.
            assert!(rec.update_xinput_mask(guide | B.bit() | Y.bit(), 1512).is_empty());
            assert!(!rec.should_swallow_button(Y));
            assert!(rec.tick(3011).is_empty());
            assert_eq!(rec.tick(3012), vec![ForceCloseActiveGame]);
            assert!(rec.tick(3012).is_empty());
            assert!(rec.update_xinput_mask(0, 3013).is_empty());
        }
    }

    #[test]
    fn zero_initial_repeat_delay_cannot_emit_twice_at_the_press_timestamp() {
        use GamepadButton::*;
        use GuideChordAction::*;

        let config = GuideChordConfig {
            repeat_initial_delay_ms: 0,
            repeat_interval_ms: 0,
            ..GuideChordConfig::default()
        };
        for snapshots in [false, true] {
            let mut rec = GuideChordRecognizer::with_config(config);
            let guide = Guide.bit();
            let chord = guide | DpadRight.bit();
            if snapshots {
                assert_eq!(rec.update_xinput_mask(chord, 10), vec![VolumeUp]);
                assert!(rec.update_xinput_mask(chord, 10).is_empty());
            } else {
                assert_eq!(rec.on_button(Guide, true, 10), None);
                assert_eq!(rec.on_button(DpadRight, true, 10), Some(VolumeUp));
                assert_eq!(rec.on_button(DpadRight, true, 10), None);
            }
            assert!(rec.tick(10).is_empty());
            assert_eq!(rec.tick(11), vec![VolumeUp]);
            assert!(rec.tick(11).is_empty());
            assert!(rec.update_xinput_mask(DpadRight.bit(), 12).is_empty());
            assert!(rec.should_swallow_button(DpadRight));
            assert!(rec.update_xinput_mask(0, 13).is_empty());
            assert!(rec.last_event_swallowed());
            assert!(rec.tick(14).is_empty());
        }
    }
}
