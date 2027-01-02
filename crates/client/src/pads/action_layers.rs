//! Stage-2 Steam Input Controller Configurator Engine.
//!
//! Models Steam Input [`ActionSet`]s, LIFO [`ActionLayer`] stacks, [`ModeShift`]
//! modifier remappings, [`ActivatorKind`] definitions, and the deterministic
//! [`ActivatorRuntime`] / [`ActionLayerEngine`] state machines with clean reset
//! semantics on controller disconnect or action-set switch (zero stuck outputs).

use std::collections::{BTreeMap, BTreeSet};

/// Logical game action name (e.g. `"Jump"`, `"Fire"`, `"MenuConfirm"`).
pub type ActionId = String;

/// Physical controller input identifier (e.g. `"button_a"`, `"left_bumper"`, `"dpad_up"`).
pub type InputId = String;

/// Name of an [`ActionLayer`] within an [`ActionSet`].
pub type LayerId = String;

/// Name of an [`ActionSet`] within an [`ActionLayerEngine`].
pub type ActionSetId = String;

/// Maximum number of simultaneously active [`ActionLayer`]s in an [`ActionLayerStack`].
pub const MAX_LAYER_STACK_DEPTH: usize = 32;

/// Steam Input activator behavior attached to a binding.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, serde::Serialize, serde::Deserialize)]
pub enum ActivatorKind {
    /// Fires continuously while the physical input is held down.
    #[default]
    RegularPress,
    /// Fires once the physical input has been held for at least `hold_ms` milliseconds
    /// and remains active until released.
    LongPress { hold_ms: u64 },
    /// Fires when the physical input is pressed a second time within `window_ms`
    /// milliseconds of the first press, remaining active while the second press is held.
    DoublePress { window_ms: u64 },
    /// Fires a single-tick pulse on the pressed-to-released transition.
    ReleasePress,
    /// Rapid-fires on/off every `interval_ms` milliseconds while held.
    /// An `interval_ms` of `0` is clamped to `1` ms.
    Turbo { interval_ms: u64 },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DoublePressState {
    Idle,
    FirstPressDown { press_ms: u64 },
    AwaitingSecondPress { first_press_ms: u64 },
    Active,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ActivatorState {
    Regular,
    LongPress { press_start_ms: Option<u64> },
    DoublePress(DoublePressState),
    ReleasePress { was_down: bool },
    Turbo { press_start_ms: Option<u64> },
}

impl ActivatorState {
    fn initial(kind: ActivatorKind) -> Self {
        match kind {
            ActivatorKind::RegularPress => Self::Regular,
            ActivatorKind::LongPress { .. } => Self::LongPress { press_start_ms: None },
            ActivatorKind::DoublePress { .. } => Self::DoublePress(DoublePressState::Idle),
            ActivatorKind::ReleasePress => Self::ReleasePress { was_down: false },
            ActivatorKind::Turbo { .. } => Self::Turbo { press_start_ms: None },
        }
    }
}

/// Deterministic per-binding activator state machine.
///
/// Driven by [`ActivatorRuntime::tick`] with monotonic millisecond timestamps.
/// Call [`ActivatorRuntime::reset`] on controller disconnect or action-set switch
/// to guarantee zero stuck outputs and suppress spurious release pulses.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActivatorRuntime {
    kind: ActivatorKind,
    state: ActivatorState,
    last_output: bool,
}

impl ActivatorRuntime {
    pub fn new(kind: ActivatorKind) -> Self {
        Self {
            kind,
            state: ActivatorState::initial(kind),
            last_output: false,
        }
    }

    pub fn kind(&self) -> ActivatorKind {
        self.kind
    }

    /// Returns the output produced by the most recent [`Self::tick`] (or `false` after [`Self::reset`]).
    pub fn is_active(&self) -> bool {
        self.last_output
    }

    /// Clear all internal timing/edge state and force output low (`false`).
    pub fn reset(&mut self) {
        self.state = ActivatorState::initial(self.kind);
        self.last_output = false;
    }

    /// Advance the activator state machine for the current frame.
    ///
    /// Returns `true` when the bound action should be asserted on this tick.
    pub fn tick(&mut self, input_down: bool, now_ms: u64) -> bool {
        let out = match (self.kind, &mut self.state) {
            (ActivatorKind::RegularPress, ActivatorState::Regular) => input_down,

            (ActivatorKind::LongPress { hold_ms }, ActivatorState::LongPress { press_start_ms }) => {
                if input_down {
                    let start = *press_start_ms.get_or_insert(now_ms);
                    now_ms.saturating_sub(start) >= hold_ms
                } else {
                    *press_start_ms = None;
                    false
                }
            }

            (ActivatorKind::DoublePress { window_ms }, ActivatorState::DoublePress(dp)) => {
                match *dp {
                    DoublePressState::Idle => {
                        if input_down {
                            *dp = DoublePressState::FirstPressDown { press_ms: now_ms };
                        }
                        false
                    }
                    DoublePressState::FirstPressDown { press_ms } => {
                        if !input_down {
                            *dp = DoublePressState::AwaitingSecondPress { first_press_ms: press_ms };
                        }
                        false
                    }
                    DoublePressState::AwaitingSecondPress { first_press_ms } => {
                        if input_down {
                            if now_ms.saturating_sub(first_press_ms) <= window_ms {
                                *dp = DoublePressState::Active;
                                true
                            } else {
                                *dp = DoublePressState::FirstPressDown { press_ms: now_ms };
                                false
                            }
                        } else {
                            if now_ms.saturating_sub(first_press_ms) > window_ms {
                                *dp = DoublePressState::Idle;
                            }
                            false
                        }
                    }
                    DoublePressState::Active => {
                        if input_down {
                            true
                        } else {
                            *dp = DoublePressState::Idle;
                            false
                        }
                    }
                }
            }

            (ActivatorKind::ReleasePress, ActivatorState::ReleasePress { was_down }) => {
                if input_down {
                    *was_down = true;
                    false
                } else if *was_down {
                    *was_down = false;
                    true
                } else {
                    false
                }
            }

            (ActivatorKind::Turbo { interval_ms }, ActivatorState::Turbo { press_start_ms }) => {
                if input_down {
                    let start = *press_start_ms.get_or_insert(now_ms);
                    let step = interval_ms.max(1);
                    let phase = (now_ms.saturating_sub(start) / step) % 2;
                    phase == 0
                } else {
                    *press_start_ms = None;
                    false
                }
            }

            // Unreachable: `state` is always initialized from `kind`.
            _ => {
                self.state = ActivatorState::initial(self.kind);
                false
            }
        };

        self.last_output = out;
        out
    }
}

/// A local per-title R5 program. Only real virtual-pad outputs are offered.
/// The parent command fires on its activator; a second command has a bounded timeline.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum R5Press {
    Regular,
    Double,
    Long,
    Start,
    Release,
    ChordLb,
}

impl R5Press {
    fn activator(self) -> ActivatorKind {
        match self {
            Self::Double => ActivatorKind::DoublePress { window_ms: 300 },
            Self::Long => ActivatorKind::LongPress { hold_ms: 500 },
            Self::Release => ActivatorKind::ReleasePress,
            _ => ActivatorKind::RegularPress,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum R5Button {
    Unbound,
    A,
    B,
    X,
    Y,
    L3,
    R3,
    LB,
    RB,
    Start,
    Back,
    Up,
    Down,
    Left,
    Right,
}

impl R5Button {
    pub const ALL: [Self; 15] = [
        Self::Unbound,
        Self::A,
        Self::B,
        Self::X,
        Self::Y,
        Self::L3,
        Self::R3,
        Self::LB,
        Self::RB,
        Self::Start,
        Self::Back,
        Self::Up,
        Self::Down,
        Self::Left,
        Self::Right,
    ];
    pub fn label(self) -> &'static str {
        match self {
            Self::Unbound => "Unbound",
            Self::A => "A",
            Self::B => "B",
            Self::X => "X",
            Self::Y => "Y",
            Self::L3 => "L3",
            Self::R3 => "R3",
            Self::LB => "LB",
            Self::RB => "RB",
            Self::Start => "Start",
            Self::Back => "Back",
            Self::Up => "D-pad Up",
            Self::Down => "D-pad Down",
            Self::Left => "D-pad Left",
            Self::Right => "D-pad Right",
        }
    }
    pub fn from_legacy(label: &str) -> Self {
        let label = label.trim();
        match label.to_ascii_lowercase().as_str() {
            "l1" => Self::LB,
            "r1" => Self::RB,
            "select" => Self::Back,
            "up" | "dpad_up" => Self::Up,
            "down" | "dpad_down" => Self::Down,
            "left" | "dpad_left" => Self::Left,
            "right" | "dpad_right" => Self::Right,
            _ => Self::ALL
                .into_iter()
                .find(|b| b.label().eq_ignore_ascii_case(label))
                .unwrap_or(Self::Unbound),
        }
    }
    fn mask(self) -> u16 {
        match self {
            Self::Unbound => 0,
            Self::A => 0x1000,
            Self::B => 0x2000,
            Self::X => 0x4000,
            Self::Y => 0x8000,
            Self::L3 => 0x0040,
            Self::R3 => 0x0080,
            Self::LB => 0x0100,
            Self::RB => 0x0200,
            Self::Start => 0x0010,
            Self::Back => 0x0020,
            Self::Up => 1,
            Self::Down => 2,
            Self::Left => 4,
            Self::Right => 8,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct R5Program {
    pub main: R5Button,
    pub press: R5Press,
    pub sub: R5Button,
    pub main_delay_ms: u16,
    /// Zero keeps the activator's natural hold (or single edge pulse).
    pub main_duration_ms: u16,
    pub delay_ms: u16,
    pub duration_ms: u16,
}
impl Default for R5Program {
    fn default() -> Self {
        Self {
            main: R5Button::Y,
            press: R5Press::Regular,
            sub: R5Button::Unbound,
            main_delay_ms: 0,
            main_duration_ms: 0,
            delay_ms: 0,
            duration_ms: 200,
        }
    }
}
impl R5Program {
    pub const MAX_MS: u16 = 2_000;
    pub fn bounded(mut self) -> Self {
        self.main_delay_ms = self.main_delay_ms.min(Self::MAX_MS);
        if self.main_duration_ms != 0 {
            self.main_duration_ms = self.main_duration_ms.clamp(50, Self::MAX_MS);
        }
        self.delay_ms = self.delay_ms.min(Self::MAX_MS);
        self.duration_ms = self.duration_ms.clamp(50, Self::MAX_MS);
        self
    }
}

/// A per-device neutral barrier for extended-button preference changes.
/// The default preserves the legacy behavior, including no per-game config.
/// Turning off releases extended outputs immediately. When enabled again or a new game
/// becomes active, held paddles stay blocked independently until actual release.
#[derive(Default)]
pub(crate) struct ExtendedButtonsGate {
    disabled: bool,
    waiting_release: [bool; 4],
}
impl ExtendedButtonsGate {
    pub(crate) fn sample(&mut self, enabled: bool, physical: [bool; 4]) -> [bool; 4] {
        if !enabled {
            self.disabled = true;
            self.waiting_release = physical;
            return [false; 4];
        }
        if self.disabled {
            self.disabled = false;
            self.waiting_release = physical;
        }
        std::array::from_fn(|i| {
            self.waiting_release[i] &= physical[i];
            physical[i] && !self.waiting_release[i]
        })
    }
}

/// One state machine per SDL device. App, action set and config changes discard pending
/// commands; a held paddle must return to neutral after a change or reconnect.
#[derive(Default)]
pub(crate) struct R5Runtime {
    scope: Option<(u32, usize, R5Program)>,
    gate: Option<ActivatorRuntime>,
    armed: bool,
    down_last: bool,
    gate_last: bool,
    main_fired: bool,
    began: Option<u64>,
}
impl R5Runtime {
    pub(crate) fn tick(
        &mut self,
        app: u32,
        set: usize,
        program: Option<R5Program>,
        down: bool,
        buttons: u16,
        now: u64,
    ) -> u16 {
        let Some(p) = program.map(R5Program::bounded).filter(|_| app != 0) else {
            *self = Self::default();
            return 0;
        };
        if self.scope != Some((app, set, p)) {
            *self = Self {
                scope: Some((app, set, p)),
                gate: Some(ActivatorRuntime::new(p.press.activator())),
                armed: !down,
                ..Default::default()
            };
        }
        if !self.armed {
            self.armed = !down;
            return 0;
        }
        let physical_gate =
            down && (p.press != R5Press::ChordLb || buttons & R5Button::LB.mask() != 0);
        let active = self
            .gate
            .as_mut()
            .is_some_and(|g| g.tick(physical_gate, now))
            && (p.press != R5Press::Start || !self.down_last);
        self.down_last = down;
        if active && !self.gate_last {
            self.began = Some(now);
            self.main_fired = false;
        }
        self.gate_last = active;
        let edge = matches!(p.press, R5Press::Start | R5Press::Release);
        if !active && !edge {
            self.began = None;
        }
        let Some(t0) = self.began else { return 0 };
        let age = now.saturating_sub(t0);
        let main_start = u64::from(p.main_delay_ms);
        let main_end = main_start + u64::from(p.main_duration_ms);
        let sub_start = u64::from(p.delay_ms);
        let sub_end = sub_start + u64::from(p.duration_ms);
        let main_on = age >= main_start
            && if p.main_duration_ms != 0 {
                age < main_end
            } else if edge {
                !self.main_fired
            } else {
                active
            };
        self.main_fired |= main_on;
        let sub_on = age >= sub_start && age < sub_end;
        if edge && age >= sub_end && age >= main_end {
            self.began = None;
        }
        (if main_on { p.main.mask() } else { 0 }) | (if sub_on { p.sub.mask() } else { 0 })
    }
}

/// A deliberate per-action-set choice. Old banks have no override marker and
/// retain exactly the same legacy precedence, including their saved R5 entry.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum R5BankOverride {
    #[default]
    Inherit,
    Unbound,
    Program(#[serde(deserialize_with = "deserialize_r5_bank_program")] R5Program),
}

fn deserialize_r5_bank_program<'de, D>(deserializer: D) -> Result<R5Program, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let value = <serde_json::Value as serde::Deserialize>::deserialize(deserializer)?;
    // A new scoped Program must name its main action. Legacy R5Program's
    // permissive empty-object default would otherwise implicitly bind Y.
    if value.get("main").is_none() {
        return Err(serde::de::Error::missing_field("main"));
    }
    serde_json::from_value(value).map_err(serde::de::Error::custom)
}

impl R5BankOverride {
    pub(crate) fn is_inherit(&self) -> bool {
        matches!(self, Self::Inherit)
    }

    pub(crate) fn is_valid(self) -> bool {
        match self {
            Self::Program(p) => p.bounded() == p,
            _ => true,
        }
    }

    pub(crate) fn runtime_program(self) -> Option<R5Program> {
        match self {
            Self::Inherit => None,
            // Own the input but produce no events. None would let the
            // legacy paddle binding or source reorder take over.
            Self::Unbound => Some(R5Program {
                main: R5Button::Unbound,
                sub: R5Button::Unbound,
                ..Default::default()
            }),
            Self::Program(program) => Some(program),
        }
    }
}

/// Advanced virtual-pad programs in physical SDL order R4, L4, R5, L5.
/// A missing entry does not own its input; legacy/reorder mappings may use it.
/// An explicitly configured program owns the source even while it emits zero.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct RearPrograms {
    pub r4: Option<R5Program>,
    pub l4: Option<R5Program>,
    pub r5: Option<R5Program>,
    pub l5: Option<R5Program>,
}

impl RearPrograms {
    /// Old profiles keep their original `r5_program` authoritative.
    pub fn with_legacy_r5(mut self, legacy: Option<R5Program>) -> Self {
        self.r5 = legacy.or(self.r5);
        self
    }

    pub const fn in_sdl_order(self) -> [Option<R5Program>; 4] {
        [self.r4, self.l4, self.r5, self.l5]
    }

    /// Only filter physical sources. Never clear another physical button's output.
    pub fn unowned(self, physical: [bool; 4]) -> [bool; 4] {
        let programs = self.in_sdl_order();
        std::array::from_fn(|i| physical[i] && programs[i].is_none())
    }
}

/// Suppress a program-owned source at the legacy/reorder projection. On
/// revocation or a bank switch, a held source cannot become a new legacy
/// press until an actual valid neutral sample. Missing capability is not neutral.
#[derive(Default)]
pub(crate) struct RearLegacyGate {
    owned: [bool; 4],
    waiting_release: [bool; 4],
}
impl RearLegacyGate {
    pub(crate) fn sample(&mut self, programs: RearPrograms, physical: [bool;4],
        effective: [bool;4], valid: bool) -> [bool;4] {
        if !valid {
            for i in 0..4 { self.waiting_release[i] |= self.owned[i]; }
            return std::array::from_fn(|i| effective[i] && !self.owned[i] && !self.waiting_release[i]);
        }
        let owned = programs.in_sdl_order().map(|entry| entry.is_some());
        let output = std::array::from_fn(|i| {
            self.waiting_release[i] = (self.waiting_release[i] || (self.owned[i] && !owned[i])) && physical[i];
            effective[i] && !owned[i] && !self.waiting_release[i]
        });
        self.owned = owned;
        output
    }
}

/// Keep each producer separate until the final mask is emitted so another
/// rear key cannot provide a legacy R5-only receipt, including same-bit collisions.
#[derive(Default, Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct RearFrame {
    outputs: [u16; 4],
}

impl RearFrame {
    pub(crate) fn mask(self) -> u16 {
        self.outputs.into_iter().fold(0, |all, p| all | p)
    }

    pub(crate) fn exclusive_r5(self) -> u16 {
        let [r4, l4, r5, l5] = self.outputs;
        r5 & !(r4 | l4 | l5)
    }
}

/// Per connected device. Discard this bank on identity, focus or sink loss.
/// Each program has its own neutral barrier, activator, main and child clocks.
#[derive(Default)]
pub(crate) struct RearRuntime {
    keys: [R5Runtime; 4],
    identity: Option<String>,
    last_sample_ms: Option<u64>,
}

impl RearRuntime {
    // Match the native command gate's observation timeout. An unobserved
    // interval cannot prove that a rear key stayed held or was released.
    const MAX_SAMPLE_GAP_MS: u64 = 250;

    /// A changed physical connection never inherits pending actions or armed keys.
    pub(crate) fn bind(&mut self, identity: &str) {
        if self.identity.as_deref() != Some(identity) {
            *self = Self { identity: Some(identity.to_owned()), ..Self::default() };
        }
    }

    pub(crate) fn tick(
        &mut self,
        app: u32,
        set: usize,
        programs: RearPrograms,
        sampled: [bool; 4],
        buttons: u16,
        now_ms: u64,
    ) -> RearFrame {
        if self.last_sample_ms.is_some_and(|last| {
            now_ms.checked_sub(last).is_none_or(|gap| gap > Self::MAX_SAMPLE_GAP_MS)
        }) {
            // Keep the connection identity but drop all pending gestures and
            // commands. Each held key must see a fresh neutral before re-arming.
            self.keys = Default::default();
        }
        self.last_sample_ms = Some(now_ms);
        let programs = programs.in_sdl_order();
        RearFrame { outputs: std::array::from_fn(|i| {
            self.keys[i].tick(app, set, programs[i], sampled[i], buttons, now_ms)
        }) }
    }
}

#[cfg(test)]
mod w42_independent_rear_tests {
    use super::{RearLegacyGate, RearPrograms, RearRuntime, R5Button, R5Press, R5Program};

    #[test]
    fn w43_rear_revocation_needs_valid_neutral_before_legacy_remap() {
        let mut gate = RearLegacyGate::default();
        let bank = RearPrograms { r4:Some(program(R5Button::A,R5Button::X)),
            l5:Some(program(R5Button::B,R5Button::Y)), ..Default::default() };
        let all=[true;4];
        assert_eq!(gate.sample(bank,all,all,true),[false,true,true,false]);
        assert_eq!(gate.sample(RearPrograms::default(),all,all,false),[false,true,true,false]);
        assert_eq!(gate.sample(RearPrograms::default(),all,all,true),[false,true,true,false]);
        assert_eq!(gate.sample(RearPrograms::default(),[false,true,true,true],[false,true,true,true],true),
            [false,true,true,false]);
        assert_eq!(gate.sample(RearPrograms::default(),all,all,true),[true,true,true,false]);
        assert_eq!(gate.sample(RearPrograms::default(),[true,true,true,false],[true,true,true,false],true),
            [true,true,true,false]);
        assert_eq!(gate.sample(RearPrograms::default(),all,all,true),all);
    }

    fn program(main: R5Button, sub: R5Button) -> R5Program {
        R5Program { main, sub, delay_ms: 70, duration_ms: 80, ..R5Program::default() }
    }

    #[test]
    fn slots_own_only_their_physical_source_and_have_independent_timing() {
        use R5Button::*;
        let cfg = RearPrograms {
            r4: Some(program(A, B)),
            l4: Some(program(X, Y)),
            l5: Some(program(Start, Back)),
            ..RearPrograms::default()
        };
        assert_eq!(cfg.unowned([true; 4]), [false, false, true, false]);
        let mut rt = RearRuntime::default();
        let mut tick = |down, now| rt.tick(12, 0, cfg, down, 0, now);
        assert_eq!(tick([false; 4], 0).mask(), 0);
        assert_eq!(tick([true, false, false, false], 1).outputs, [0x1000, 0, 0, 0]);
        assert_eq!(tick([true, true, false, false], 31).outputs, [0x1000, 0x4000, 0, 0]);
        assert_eq!(tick([true, true, false, true], 71).outputs, [0x3000, 0x4000, 0, 0x10]);
        assert_eq!(tick([false, true, false, true], 101).outputs, [0, 0xc000, 0, 0x10]);
        assert_eq!(tick([false, false, false, true], 141).outputs, [0, 0, 0, 0x30]);
        assert_eq!(tick([false; 4], 142).mask(), 0);
    }

    #[test]
    fn legacy_r5_receipt_never_comes_from_another_paddle_or_same_bit_collision() {
        use R5Button::*;
        let legacy = program(A, Unbound);
        let cfg = RearPrograms {
            l4: Some(program(A, Unbound)),
            r5: Some(program(B, Unbound)),
            ..RearPrograms::default()
        }.with_legacy_r5(Some(legacy));
        assert_eq!(cfg.r5, Some(legacy));
        let mut rt = RearRuntime::default();
        let mut tick = |down, now| rt.tick(12, 1, cfg, down, 0, now);
        assert_eq!(tick([false; 4], 0).mask(), 0);
        assert_eq!(tick([false,true,false,false], 10).exclusive_r5(), 0);
        let collision = tick([false,true,true,false], 11);
        assert_eq!(collision.mask(), 0x1000);
        assert_eq!(collision.exclusive_r5(), 0);
        assert_eq!(tick([false,false,true,false], 12).exclusive_r5(), 0x1000);
        assert_eq!(tick([false; 4], 13).mask(), 0);
    }

    #[test]
    fn cancellation_discards_pending_children_and_requires_a_fresh_physical_release() {
        use R5Button::*;
        let mut cfg = RearPrograms {
            l5: Some(R5Program { press: R5Press::Release, ..program(X, Y) }),
            ..RearPrograms::default()
        };
        let mut rt = RearRuntime::default();
        let held=[false,false,false,true]; let up=[false; 4];
        assert_eq!(rt.tick(1,0,cfg,up,0,0).mask(),0);
        assert_eq!(rt.tick(1,0,cfg,held,0,1).mask(),0);
        assert_eq!(rt.tick(1,0,cfg,up,0,2).mask(),0x4000);
        assert_eq!(rt.tick(1,1,cfg,held,0,72).mask(),0);
        assert_eq!(rt.tick(1,1,cfg,up,0,73).mask(),0);
        assert_eq!(rt.tick(2,1,cfg,held,0,200).mask(),0);
        assert_eq!(rt.tick(2,1,cfg,up,0,201).mask(),0);
        assert_eq!(rt.tick(2,1,cfg,held,0,202).mask(),0);
        assert_eq!(rt.tick(2,1,cfg,up,0,203).mask(),0x4000);
        cfg.l5=None;
        assert_eq!(rt.tick(2,1,cfg,up,0,273).mask(),0);
        assert_eq!(rt.tick(2,1,cfg,up,0,2000).mask(),0);
    }

    #[test]
    fn identity_change_and_sink_reset_never_synthesize_a_release() {
        use R5Button::*;
        let cfg = RearPrograms {
            l4: Some(R5Program { press: R5Press::Release, ..program(A, B) }),
            ..RearPrograms::default()
        };
        let held=[false,true,false,false]; let up=[false;4];
        let mut rt=RearRuntime::default();
        rt.bind("device-a");
        assert_eq!(rt.tick(1,0,cfg,up,0,0).mask(),0);
        assert_eq!(rt.tick(1,0,cfg,held,0,1).mask(),0);
        rt.bind("device-b");
        assert_eq!(rt.tick(1,0,cfg,held,0,2).mask(),0);
        assert_eq!(rt.tick(1,0,cfg,up,0,3).mask(),0);
        assert_eq!(rt.tick(1,0,cfg,held,0,4).mask(),0);
        assert_eq!(rt.tick(1,0,cfg,up,0,5).mask(),0x1000);
        rt=RearRuntime::default(); // output lease/focus lost, pending helper discarded
        rt.bind("device-b");
        assert_eq!(rt.tick(1,0,cfg,up,0,75).mask(),0);
    }

    #[test]
    fn w53_rear_clock_gap_cannot_complete_held_long_or_delayed_release() {
        use R5Button::*;
        let up = [false; 4];
        let down = [false, false, true, false];
        let cfg = |press| RearPrograms {
            r5: Some(R5Program {
                main: A,
                press,
                sub: B,
                delay_ms: 300,
                duration_ms: 80,
                ..Default::default()
            }),
            ..Default::default()
        };
        let mut first = RearRuntime::default();
        let mut second = RearRuntime::default();
        let tick = |rt: &mut RearRuntime, press, sample, ms| rt.tick(42, 1, cfg(press), sample, 0, ms).mask();

        first.bind("synthetic-first");
        second.bind("synthetic-second");
        for bank in [&mut first, &mut second] {
            assert_eq!(tick(bank, R5Press::Long, up, 0), 0);
            assert_eq!(tick(bank, R5Press::Long, down, 10), 0);
        }
        assert_eq!(tick(&mut second, R5Press::Long, down, 260), 0);
        assert_eq!(tick(&mut first, R5Press::Long, down, 510), 0);
        assert_eq!(tick(&mut second, R5Press::Long, down, 510), A.mask());
        assert_eq!(tick(&mut first, R5Press::Long, down, 511), 0);
        assert_eq!(tick(&mut first, R5Press::Long, up, 512), 0);
        assert_eq!(tick(&mut first, R5Press::Long, down, 520), 0);
        assert_eq!(tick(&mut first, R5Press::Long, down, 770), 0);
        assert_eq!(tick(&mut first, R5Press::Long, down, 1020), A.mask());

        first.bind("synthetic-release");
        assert_eq!(tick(&mut first, R5Press::Release, up, 0), 0);
        assert_eq!(tick(&mut first, R5Press::Release, down, 10), 0);
        assert_eq!(tick(&mut first, R5Press::Release, up, 310), 0);
        assert_eq!(tick(&mut first, R5Press::Release, down, 311), 0);
        assert_eq!(tick(&mut first, R5Press::Release, up, 312), A.mask());
        assert_eq!(tick(&mut first, R5Press::Release, up, 612), 0);
        assert_eq!(tick(&mut first, R5Press::Release, down, 613), 0);
        assert_eq!(tick(&mut first, R5Press::Release, up, 614), A.mask());
        assert_eq!(tick(&mut first, R5Press::Release, up, 864), 0);
        assert_eq!(tick(&mut first, R5Press::Release, up, 914), B.mask());
    }

    #[test]
    fn w53_rear_double_press_requires_two_fresh_presses_after_sample_gap() {
        use R5Button::*;
        let cfg = RearPrograms {
            r5: Some(R5Program { press: R5Press::Double, ..program(A, Unbound) }),
            ..Default::default()
        };
        let mut rt = RearRuntime::default();
        let up = [false; 4];
        let down = [false, false, true, false];
        let mut tick = |sample, now| rt.tick(42, 0, cfg, sample, 0, now).mask();
        assert_eq!(tick(up, 0), 0);
        assert_eq!(tick(down, 10), 0);
        assert_eq!(tick(up, 20), 0);
        // Still within the double-press window, but not continuously observed.
        assert_eq!(tick(down, 280), 0);
        assert_eq!(tick(down, 281), 0);
        assert_eq!(tick(up, 282), 0);
        assert_eq!(tick(down, 290), 0);
        assert_eq!(tick(up, 300), 0);
        assert_eq!(tick(down, 310), A.mask());
        assert_eq!(tick(up, 311), 0);
    }

    #[test]
    fn w53_rear_override_fast_release_and_same_title_reentry_drop_old_gestures() {
        use R5Button::*;
        let base = RearPrograms {
            r4: Some(program(A, Unbound)),
            ..RearPrograms::default()
        };
        let override_bank = RearPrograms {
            l4: Some(R5Program {
                press: R5Press::Release,
                ..program(X, Y)
            }),
            ..base
        };
        let up = [false; 4];
        let r4 = [true, false, false, false];
        let l4 = [false, true, false, false];
        let held = [true, true, false, true];
        let l5 = [false, false, false, true];
        let mut runtime = RearRuntime::default();
        let mut legacy = RearLegacyGate::default();
        runtime.bind("synthetic-controller");
        // Match the virtual-pad projection: run the selected local rear
        // programs and suppress just their physical sources at the legacy sink.
        let mut frame = |app, bank, keys, valid, ms| {
            let bank = if valid { bank } else { RearPrograms::default() };
            (
                runtime.tick(app, 2, bank, keys, 0, ms).mask(),
                legacy.sample(bank, keys, keys, valid),
            )
        };
        assert_eq!(frame(42, override_bank, up, true, 0), (0, up));
        assert_eq!(frame(42, override_bank, held, true, 10), (A.mask(), l5));

        // Pop just L4's override between samples. Neither R4 nor the unrelated
        // legacy L5 is retired, and a still-held L4 cannot become a legacy press.
        assert_eq!(frame(42, base, held, true, 11), (A.mask(), l5));
        assert_eq!(frame(42, override_bank, held, true, 12), (A.mask(), l5));
        let l4_up = [true, false, false, true];
        assert_eq!(frame(42, override_bank, l4_up, true, 13), (A.mask(), l5));
        assert_eq!(frame(42, override_bank, r4, true, 14), (A.mask(), up));

        assert_eq!(frame(42, override_bank, l4, true, 15), (0, up));
        assert_eq!(frame(42, override_bank, up, true, 16), (X.mask(), up));
        // Leave before the delayed child is due, then enter the exact same title
        // and set. No sampled release or delayed child survives the title exit.
        assert_eq!(frame(0, override_bank, up, false, 20), (0, up));
        assert_eq!(frame(42, override_bank, up, true, 86), (0, up));

        // Positive control: the same binding fires only after a fresh press
        // and fast release; its delayed child starts and expires on schedule.
        assert_eq!(frame(42, override_bank, l4, true, 87), (0, up));
        assert_eq!(frame(42, override_bank, up, true, 88), (X.mask(), up));
        assert_eq!(frame(42, override_bank, up, true, 157), (0, up));
        assert_eq!(frame(42, override_bank, up, true, 158), (Y.mask(), up));
        assert_eq!(frame(42, override_bank, up, true, 238), (0, up));
    }

    #[test]
    fn never_sampled_missing_paddles_cannot_run_a_configured_command() {
        use R5Button::*;
        let cfg = RearPrograms {
            r4: Some(program(A, B)), l4: Some(program(X, Y)),
            r5: Some(program(L3, R3)), l5: Some(program(LB, RB)),
        };
        let mut rt = RearRuntime::default();
        for now in [0, 1, 71, 500, 2_000] {
            assert_eq!(rt.tick(12, 0, cfg, [false; 4], 0, now).mask(), 0);
        }
        let stock_two=[true,true,false,false];
        assert_eq!(rt.tick(12,0,cfg,stock_two,0,2_001).outputs,[0x1000,0x4000,0,0]);
        assert_eq!(rt.tick(12,0,cfg,stock_two,0,2_071).outputs,[0x3000,0xc000,0,0]);
    }
}

/// Binding of a physical input to a logical action with an [`ActivatorKind`].
#[derive(Debug, Clone, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub struct ActionBinding {
    pub action: ActionId,
    #[serde(default)]
    pub activator: ActivatorKind,
}

impl ActionBinding {
    pub fn new(action: impl Into<ActionId>, activator: ActivatorKind) -> Self {
        Self {
            action: action.into(),
            activator,
        }
    }

    pub fn regular(action: impl Into<ActionId>) -> Self {
        Self::new(action, ActivatorKind::RegularPress)
    }
}

/// Temporarily remaps target inputs while `modifier` is held, reverting cleanly on release.
#[derive(Debug, Clone, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
pub struct ModeShift {
    pub name: String,
    pub modifier: InputId,
    #[serde(default)]
    pub bindings: BTreeMap<InputId, ActionBinding>,
}

impl ModeShift {
    pub fn new(name: impl Into<String>, modifier: impl Into<InputId>) -> Self {
        Self {
            name: name.into(),
            modifier: modifier.into(),
            bindings: BTreeMap::new(),
        }
    }

    pub fn with_binding(mut self, input: impl Into<InputId>, binding: ActionBinding) -> Self {
        self.bind(input, binding);
        self
    }

    pub fn bind(&mut self, input: impl Into<InputId>, binding: ActionBinding) {
        self.bindings.insert(input.into(), binding);
    }
}

/// An overlay layer that overrides a subset of bindings/mode-shifts in its parent [`ActionSet`].
#[derive(Debug, Clone, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
pub struct ActionLayer {
    pub name: LayerId,
    #[serde(default)]
    pub bindings: BTreeMap<InputId, ActionBinding>,
    #[serde(default)]
    pub mode_shifts: Vec<ModeShift>,
}

impl ActionLayer {
    pub fn new(name: impl Into<LayerId>) -> Self {
        Self {
            name: name.into(),
            bindings: BTreeMap::new(),
            mode_shifts: Vec::new(),
        }
    }

    pub fn with_binding(mut self, input: impl Into<InputId>, binding: ActionBinding) -> Self {
        self.bind(input, binding);
        self
    }

    pub fn with_mode_shift(mut self, shift: ModeShift) -> Self {
        self.add_mode_shift(shift);
        self
    }

    pub fn bind(&mut self, input: impl Into<InputId>, binding: ActionBinding) {
        self.bindings.insert(input.into(), binding);
    }

    pub fn add_mode_shift(&mut self, shift: ModeShift) {
        self.mode_shifts.push(shift);
    }
}

/// Base Steam Input action set containing default bindings, mode shifts, and named layers.
#[derive(Debug, Clone, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
pub struct ActionSet {
    pub name: ActionSetId,
    #[serde(default)]
    pub bindings: BTreeMap<InputId, ActionBinding>,
    #[serde(default)]
    pub mode_shifts: Vec<ModeShift>,
    #[serde(default)]
    pub layers: BTreeMap<LayerId, ActionLayer>,
}

impl ActionSet {
    pub fn new(name: impl Into<ActionSetId>) -> Self {
        Self {
            name: name.into(),
            bindings: BTreeMap::new(),
            mode_shifts: Vec::new(),
            layers: BTreeMap::new(),
        }
    }

    pub fn with_binding(mut self, input: impl Into<InputId>, binding: ActionBinding) -> Self {
        self.bind(input, binding);
        self
    }

    pub fn with_mode_shift(mut self, shift: ModeShift) -> Self {
        self.add_mode_shift(shift);
        self
    }

    pub fn with_layer(mut self, layer: ActionLayer) -> Self {
        self.add_layer(layer);
        self
    }

    pub fn bind(&mut self, input: impl Into<InputId>, binding: ActionBinding) {
        self.bindings.insert(input.into(), binding);
    }

    pub fn add_mode_shift(&mut self, shift: ModeShift) {
        self.mode_shifts.push(shift);
    }

    pub fn add_layer(&mut self, layer: ActionLayer) {
        self.layers.insert(layer.name.clone(), layer);
    }
}

/// LIFO stack of active [`ActionLayer`] names.
///
/// The last pushed layer sits at the top of the stack and has the highest override
/// precedence. Pushing a layer that is already active promotes it to the top without
/// creating duplicate entries.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ActionLayerStack {
    layers: Vec<LayerId>,
}

impl ActionLayerStack {
    pub fn new() -> Self {
        Self { layers: Vec::new() }
    }

    /// Push `layer` onto the top of the stack (or promote it to the top if already present).
    ///
    /// Bounded by [`MAX_LAYER_STACK_DEPTH`]: pushing a new layer when already at capacity
    /// is ignored to preserve existing stack state.
    pub fn push(&mut self, layer: impl Into<LayerId>) {
        let _ = self.try_push(layer);
    }

    /// Push `layer` onto the top of the stack (or promote it to the top if already present).
    ///
    /// Returns `false` without mutating the stack if adding a new layer would exceed
    /// [`MAX_LAYER_STACK_DEPTH`].
    pub fn try_push(&mut self, layer: impl Into<LayerId>) -> bool {
        let name = layer.into();
        if let Some(pos) = self.layers.iter().position(|existing| existing == &name) {
            self.layers.remove(pos);
            self.layers.push(name);
            return true;
        }
        if self.layers.len() >= MAX_LAYER_STACK_DEPTH {
            return false;
        }
        self.layers.push(name);
        true
    }

    /// Roll back the stack to at most `depth` active layers (no-op if `depth >= self.len()`).
    pub fn truncate(&mut self, depth: usize) {
        self.layers.truncate(depth);
    }

    /// Pop the topmost (highest-precedence) layer from the stack.
    pub fn pop(&mut self) -> Option<LayerId> {
        self.layers.pop()
    }

    /// Remove a specific layer anywhere in the stack. Returns `true` if it was active.
    pub fn remove(&mut self, layer: &str) -> bool {
        if let Some(pos) = self.layers.iter().position(|existing| existing == layer) {
            self.layers.remove(pos);
            true
        } else {
            false
        }
    }

    /// Deactivate all layers.
    pub fn clear(&mut self) {
        self.layers.clear();
    }

    pub fn contains(&self, layer: &str) -> bool {
        self.layers.iter().any(|existing| existing == layer)
    }

    /// Active layers ordered from bottom (lowest precedence) to top (highest precedence).
    pub fn as_slice(&self) -> &[LayerId] {
        &self.layers
    }

    /// Iterate active layers in LIFO order (highest precedence first).
    pub fn iter_lifo(&self) -> impl Iterator<Item = &str> {
        self.layers.iter().rev().map(String::as_str)
    }

    pub fn len(&self) -> usize {
        self.layers.len()
    }

    pub fn is_empty(&self) -> bool {
        self.layers.is_empty()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct BindingOwner {
    layer: Option<LayerId>,
    shift: Option<usize>,
}

/// Complete Stage-2 Steam Input configurator runtime.
///
/// Evaluates active [`ActionSet`] bindings, LIFO [`ActionLayer`] overrides, active
/// [`ModeShift`] remappings, and per-input [`ActivatorRuntime`] state machines.
#[derive(Debug, Clone, Default)]
pub struct ActionLayerEngine {
    action_sets: BTreeMap<ActionSetId, ActionSet>,
    active_set: Option<ActionSetId>,
    layer_stack: ActionLayerStack,
    runtimes: BTreeMap<InputId, RoutedActivator>,
    last_active_actions: BTreeSet<ActionId>,
    last_physical_inputs: BTreeSet<InputId>,
    blocked_until_up: BTreeSet<InputId>,
    seed_reconnect_barrier: bool,
}

#[derive(Debug, Clone)]
struct RoutedActivator {
    owner: BindingOwner,
    binding: ActionBinding,
    machine: ActivatorRuntime,
    wait_for_neutral: bool,
    active: bool,
}

impl ActionLayerEngine {
    pub fn new() -> Self {
        Self::default()
    }

    /// Register an [`ActionSet`]. If no set is active yet, this set becomes active.
    ///
    /// If replacing the currently active set, any stacked layers no longer present
    /// in the updated set are pruned to maintain stack consistency.
    pub fn register_action_set(&mut self, set: ActionSet) {
        let name = set.name.clone();
        let is_active = self.active_set.as_deref() == Some(name.as_str());
        let changed_config = is_active && self.action_sets.get(&name).is_some_and(|old| old != &set);
        self.action_sets.insert(name.clone(), set);
        if self.active_set.is_none() {
            self.active_set = Some(name);
            // The pre-set controller sample may already contain held inputs.
            // The first active set owns no edge from that previous scope.
            self.retire_current_inputs();
        } else if is_active
            && let Some(active) = self.action_sets.get(&name)
        {
            self.layer_stack
                .layers
                .retain(|layer_name| active.layers.contains_key(layer_name));
        }
        if changed_config {
            self.retire_current_inputs();
        }
    }

    /// Switch to another registered [`ActionSet`].
    ///
    /// Clears the active layer stack and resets all activator runtimes and outputs
    /// so no actions can remain stuck across the transition.
    pub fn switch_action_set(&mut self, set_name: &str) -> bool {
        if !self.action_sets.contains_key(set_name) {
            return false;
        }
        self.active_set = Some(set_name.to_string());
        self.layer_stack.clear();
        self.retire_current_inputs();
        true
    }

    pub fn active_action_set_name(&self) -> Option<&str> {
        self.active_set.as_deref()
    }

    pub fn active_action_set(&self) -> Option<&ActionSet> {
        self.active_set.as_deref().and_then(|name| self.action_sets.get(name))
    }

    /// Push a named layer defined on the currently active [`ActionSet`].
    /// Returns `false` without mutating the stack if no set is active, the layer
    /// is not defined on it, or the stack is already at [`MAX_LAYER_STACK_DEPTH`].
    pub fn push_layer(&mut self, layer_name: &str) -> bool {
        let exists = self
            .active_action_set()
            .is_some_and(|set| set.layers.contains_key(layer_name));
        if !exists || !self.layer_stack.try_push(layer_name) {
            return false;
        }
        // Stack commands may arrive more than once between physical samples.
        // Retire superseded owners now, so removing the override before the
        // next tick cannot restore an old hold timer or pending release.
        let admitted;
        let pressed = if self.blocked_until_up.is_empty() {
            &self.last_physical_inputs
        } else {
            admitted = self.last_physical_inputs.difference(&self.blocked_until_up)
                .cloned().collect();
            &admitted
        };
        let mut runtimes = std::mem::take(&mut self.runtimes);
        runtimes.retain(|input, r| {
            self.resolve_binding_owner(input, pressed).is_some_and(|(binding, layer, shift)| {
                r.owner.layer.as_deref() == layer && r.owner.shift == shift && &r.binding == binding
            })
        });
        self.runtimes = runtimes;
        self.refresh_active_actions();
        true
    }

    /// Roll back the active layer stack to at most `depth` layers.
    pub fn rollback_layers_to(&mut self, depth: usize) {
        self.layer_stack.truncate(depth);
        self.retire_removed_layer_runtimes();
    }

    pub fn pop_layer(&mut self) -> Option<LayerId> {
        let popped = self.layer_stack.pop()?;
        self.retire_removed_layer_runtimes();
        Some(popped)
    }

    pub fn remove_layer(&mut self, layer_name: &str) -> bool {
        if !self.layer_stack.remove(layer_name) {
            return false;
        }
        self.retire_removed_layer_runtimes();
        true
    }

    pub fn clear_layers(&mut self) {
        self.layer_stack.clear();
        self.retire_removed_layer_runtimes();
    }

    pub fn layer_stack(&self) -> &ActionLayerStack {
        &self.layer_stack
    }

    /// Reset all activator state machines and clear active outputs (e.g. on controller disconnect).
    ///
    /// Configured action sets and the selected set remain intact for reconnection.
    pub fn on_disconnect(&mut self) {
        self.reset_runtimes();
        self.last_physical_inputs.clear();
        self.blocked_until_up.clear();
        self.seed_reconnect_barrier = true;
    }

    /// Outputs produced by the most recent [`Self::tick`] (empty after disconnect or set switch).
    pub fn active_actions(&self) -> &BTreeSet<ActionId> {
        &self.last_active_actions
    }

    /// Resolve the effective [`ActionBinding`] for `input` given the currently pressed inputs.
    ///
    /// Precedence (highest to lowest):
    /// 1. Active [`ActionLayer`]s in LIFO order (top of stack first):
    ///    a. Active [`ModeShift`]s on that layer (later-registered shift wins)
    ///    b. Direct bindings on that layer
    /// 2. Active base [`ActionSet`]:
    ///    a. Active [`ModeShift`]s on the base set (later-registered shift wins)
    ///    b. Direct bindings on the base set
    pub fn resolve_binding(
        &self,
        input: &str,
        pressed_inputs: &BTreeSet<InputId>,
    ) -> Option<&ActionBinding> {
        self.resolve_binding_owner(input, pressed_inputs).map(|(binding, _, _)| binding)
    }

    // Equal action names and activator values do not make two physical routes
    // the same owner of a hold or pending release.
    fn resolve_binding_owner(
        &self,
        input: &str,
        pressed_inputs: &BTreeSet<InputId>,
    ) -> Option<(&ActionBinding, Option<&str>, Option<usize>)> {
        let set = self.active_action_set()?;

        for layer_name in self.layer_stack.iter_lifo() {
            let Some(layer) = set.layers.get(layer_name) else {
                continue;
            };
            if let Some((index, binding)) = resolve_mode_shifts(&layer.mode_shifts, input, pressed_inputs) {
                return Some((binding, Some(layer_name), Some(index)));
            }
            if let Some(binding) = layer.bindings.get(input) {
                return Some((binding, Some(layer_name), None));
            }
        }

        if let Some((index, binding)) = resolve_mode_shifts(&set.mode_shifts, input, pressed_inputs) {
            return Some((binding, None, Some(index)));
        }
        set.bindings.get(input).map(|binding| (binding, None, None))
    }

    /// Evaluate one deterministic frame against `pressed_inputs` at timestamp `now_ms`.
    ///
    /// Returns the set of logical [`ActionId`]s active on this tick.
    pub fn tick(
        &mut self,
        pressed_inputs: &BTreeSet<InputId>,
        now_ms: u64,
    ) -> BTreeSet<ActionId> {
        if self.seed_reconnect_barrier {
            self.blocked_until_up.clone_from(pressed_inputs);
            self.seed_reconnect_barrier = false;
        } else {
            self.blocked_until_up.retain(|input| pressed_inputs.contains(input));
        }
        let physical_inputs = pressed_inputs;
        let admitted;
        let pressed_inputs = if self.blocked_until_up.is_empty() {
            pressed_inputs
        } else {
            admitted = pressed_inputs.difference(&self.blocked_until_up).cloned().collect();
            &admitted
        };
        let mut candidate_inputs: BTreeSet<InputId> = self.runtimes.keys().cloned().collect();

        if let Some(set) = self.active_action_set() {
            collect_inputs_from_bindings(&set.bindings, &mut candidate_inputs);
            collect_inputs_from_shifts(&set.mode_shifts, &mut candidate_inputs);
            for layer_name in self.layer_stack.as_slice() {
                if let Some(layer) = set.layers.get(layer_name) {
                    collect_inputs_from_bindings(&layer.bindings, &mut candidate_inputs);
                    collect_inputs_from_shifts(&layer.mode_shifts, &mut candidate_inputs);
                }
            }
        }

        let mut active_actions = BTreeSet::new();

        for input in candidate_inputs {
            let resolved = self.resolve_binding_owner(&input, pressed_inputs).map(|(binding, layer, shift)| {
                (BindingOwner { layer: layer.map(str::to_owned), shift }, binding.clone())
            });
            match resolved {
                Some((owner, binding)) => {
                    let needs_reset = self
                        .runtimes
                        .get(&input)
                        .is_none_or(|r| r.owner != owner || r.binding != binding);
                    let down = pressed_inputs.contains(&input);
                    if needs_reset {
                        // Continuous mappings follow a held control, but a release/double tap
                        // must start with a down edge owned by THIS binding. A release in the
                        // next frame must not arm the base just exposed by lifting a modifier.
                        let edge_only = matches!(binding.activator,
                            ActivatorKind::ReleasePress | ActivatorKind::DoublePress { .. });
                        self.runtimes.insert(input.clone(), RoutedActivator {
                            owner, machine: ActivatorRuntime::new(binding.activator),
                            wait_for_neutral: edge_only && down && self.last_physical_inputs.contains(&input),
                            binding, active: false,
                        });
                    }
                    if let Some(r) = self.runtimes.get_mut(&input) {
                        r.wait_for_neutral &= down;
                        r.active = !r.wait_for_neutral && r.machine.tick(down, now_ms);
                        if r.active { active_actions.insert(r.binding.action.clone()); }
                    }
                }
                None => {
                    self.runtimes.remove(&input);
                }
            }
        }

        self.last_physical_inputs.clone_from(physical_inputs);
        self.last_active_actions = active_actions.clone();
        active_actions
    }

    fn retire_removed_layer_runtimes(&mut self) {
        let stack = &self.layer_stack;
        self.runtimes.retain(|_, r| r.owner.layer.as_deref().is_none_or(|layer| stack.contains(layer)));
        self.refresh_active_actions();
    }

    fn refresh_active_actions(&mut self) {
        // Report withdrawal immediately, even between ticks. Another held input
        // can legitimately still own the same logical action.
        self.last_active_actions = self.runtimes.values().filter(|r| r.active)
            .map(|r| r.binding.action.clone()).collect();
    }

    fn retire_current_inputs(&mut self) {
        self.blocked_until_up.extend(self.last_physical_inputs.iter().cloned());
        self.reset_runtimes();
    }

    fn reset_runtimes(&mut self) {
        self.runtimes.clear();
        self.last_active_actions.clear();
    }
}

fn resolve_mode_shifts<'a>(
    shifts: &'a [ModeShift],
    input: &str,
    pressed_inputs: &BTreeSet<InputId>,
) -> Option<(usize, &'a ActionBinding)> {
    for (index, shift) in shifts.iter().enumerate().rev() {
        if pressed_inputs.contains(&shift.modifier)
            && let Some(binding) = shift.bindings.get(input)
        {
            return Some((index, binding));
        }
    }
    None
}

fn collect_inputs_from_bindings(
    bindings: &BTreeMap<InputId, ActionBinding>,
    out: &mut BTreeSet<InputId>,
) {
    for input in bindings.keys() {
        out.insert(input.clone());
    }
}

fn collect_inputs_from_shifts(shifts: &[ModeShift], out: &mut BTreeSet<InputId>) {
    for shift in shifts {
        collect_inputs_from_bindings(&shift.bindings, out);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn inputs(list: &[&str]) -> BTreeSet<InputId> {
        list.iter().map(|s| (*s).to_string()).collect()
    }

    fn actions(list: &[&str]) -> BTreeSet<ActionId> {
        list.iter().map(|s| (*s).to_string()).collect()
    }

    #[test]
    fn ui_w06_rear14_gate_requires_independent_neutral_after_off_and_scope_change() {
        let mut gate = ExtendedButtonsGate::default();
        assert_eq!(gate.sample(true, [true; 4]), [true; 4]); // true/legacy/no config
        assert_eq!(gate.sample(false, [true; 4]), [false; 4]);
        assert_eq!(gate.sample(false, [true, false, true, false]), [false; 4]);
        // A new game (or no config) is enabled, but the old hold is not a new press.
        assert_eq!(gate.sample(true, [true, false, true, true]), [false; 4]);
        assert_eq!(gate.sample(true, [true, true, false, true]), [false, true, false, false]);
        assert_eq!(gate.sample(true, [true, true, true, false]), [false, true, true, false]);
        assert_eq!(gate.sample(true, [false; 4]), [false; 4]);
        assert_eq!(gate.sample(true, [true; 4]), [true; 4]);
    }

    #[test]
    fn w183_r5_timeline_is_distinct_from_main_and_cancels_on_release() {
        let p = R5Program {
            main: R5Button::A,
            sub: R5Button::X,
            delay_ms: 100,
            duration_ms: 200,
            ..Default::default()
        };
        let mut r = R5Runtime::default();
        let mut sample = |down, t| r.tick(42, 0, Some(p), down, 0, t);
        assert_eq!(sample(false, 0), 0);
        assert_eq!(sample(true, 10), 0x1000);
        assert_eq!(sample(true, 109), 0x1000);
        assert_eq!(sample(true, 110), 0x5000);
        assert_eq!(sample(true, 310), 0x1000);
        assert_eq!(sample(false, 311), 0);
        assert_eq!(sample(true, 400), 0x1000);
        assert_eq!(sample(false, 450), 0);
        assert_eq!(sample(false, 550), 0);
    }

    #[test]
    fn w183_r5_release_pulse_runs_delayed_sub_without_leaking_across_titles() {
        let p = R5Program {
            press: R5Press::Release,
            main: R5Button::B,
            sub: R5Button::LB,
            delay_ms: 100,
            duration_ms: 200,
            ..Default::default()
        };
        let mut r = R5Runtime::default();
        assert_eq!(r.tick(1, 0, Some(p), false, 0, 0), 0);
        assert_eq!(r.tick(1, 0, Some(p), true, 0, 10), 0);
        assert_eq!(r.tick(1, 0, Some(p), false, 0, 20), 0x2000);
        assert_eq!(r.tick(1, 0, Some(p), false, 0, 120), 0x0100);
        assert_eq!(r.tick(2, 0, Some(p), false, 0, 121), 0);
        assert_eq!(r.tick(2, 0, Some(p), false, 0, 301), 0);
    }

    #[test]
    fn w183_r5_primary_and_sub_timing_have_separate_starts_and_durations() {
        let p = R5Program {
            main: R5Button::A,
            press: R5Press::Start,
            sub: R5Button::Right,
            main_delay_ms: 100,
            main_duration_ms: 200,
            delay_ms: 0,
            duration_ms: 50,
        };
        let mut r = R5Runtime::default();
        for (down, t, expected) in [
            (false, 0, 0),
            (true, 10, 8),
            (false, 60, 0),
            (false, 109, 0),
            (false, 110, 0x1000),
            (false, 309, 0x1000),
            (false, 310, 0),
        ] {
            assert_eq!(r.tick(5, 0, Some(p), down, 0, t), expected);
        }
        let pulse = R5Program {
            main_duration_ms: 0,
            ..p
        };
        for (down, t, expected) in [
            (false, 400, 0),
            (true, 410, 8),
            (false, 520, 0x1000),
            (false, 521, 0),
        ] {
            assert_eq!(r.tick(5, 0, Some(pulse), down, 0, t), expected);
        }
    }

    #[test]
    fn w183_r5_press_modes_and_neutral_after_rebind() {
        for (press, samples) in [
            (
                R5Press::Double,
                vec![(true, 0, 5, 0), (false, 0, 10, 0), (true, 0, 250, 0x8000)],
            ),
            (
                R5Press::Long,
                vec![(true, 0, 5, 0), (true, 0, 504, 0), (true, 0, 505, 0x8000)],
            ),
            (
                R5Press::Start,
                vec![(true, 0, 5, 0x8000), (true, 0, 10, 0), (false, 0, 11, 0)],
            ),
            (
                R5Press::ChordLb,
                vec![(true, 0, 5, 0), (true, 0x100, 10, 0x8000), (true, 0, 11, 0)],
            ),
        ] {
            let p = R5Program {
                press,
                ..Default::default()
            };
            let mut r = R5Runtime::default();
            assert_eq!(r.tick(42, 0, Some(p), false, 0, 0), 0);
            for (down, mask, t, expected) in samples {
                assert_eq!(r.tick(42, 0, Some(p), down, mask, t), expected);
            }
            assert_eq!(r.tick(42, 1, Some(p), true, 0x100, 600), 0);
            assert_eq!(r.tick(42, 1, Some(p), false, 0, 601), 0);
        }
    }

    #[test]
    fn regular_press_activator() {
        let mut rt = ActivatorRuntime::new(ActivatorKind::RegularPress);
        assert!(!rt.is_active());
        assert!(!rt.tick(false, 0));
        assert!(rt.tick(true, 10));
        assert!(rt.is_active());
        assert!(rt.tick(true, 50));
        assert!(!rt.tick(false, 60));
        assert!(!rt.is_active());
    }

    #[test]
    fn long_press_activator_threshold_and_release() {
        let mut rt = ActivatorRuntime::new(ActivatorKind::LongPress { hold_ms: 400 });
        assert!(!rt.tick(true, 100));
        assert!(!rt.tick(true, 499));
        assert!(rt.tick(true, 500));
        assert!(rt.tick(true, 750));
        assert!(!rt.tick(false, 760));
        // A new short tap after release must not immediately trigger.
        assert!(!rt.tick(true, 800));
        assert!(!rt.tick(false, 900));
    }

    #[test]
    fn double_press_activator_within_and_outside_window() {
        let mut rt = ActivatorRuntime::new(ActivatorKind::DoublePress { window_ms: 300 });
        // First tap
        assert!(!rt.tick(true, 100));
        assert!(!rt.tick(false, 150));
        // Second tap within 300 ms of first press (350 - 100 = 250 <= 300)
        assert!(rt.tick(true, 350));
        assert!(rt.tick(true, 420));
        assert!(!rt.tick(false, 450));

        // Next tap outside window: first tap at 1000, second at 1400 (> 300 ms)
        assert!(!rt.tick(true, 1000));
        assert!(!rt.tick(false, 1050));
        assert!(!rt.tick(true, 1400)); // Starts a fresh first press
        assert!(!rt.tick(false, 1450));
        // Follow-up within 300 ms of 1400 succeeds
        assert!(rt.tick(true, 1650));
        assert!(!rt.tick(false, 1700));
    }

    #[test]
    fn release_press_activator_fires_single_pulse_on_release() {
        let mut rt = ActivatorRuntime::new(ActivatorKind::ReleasePress);
        assert!(!rt.tick(false, 0));
        assert!(!rt.tick(true, 10));
        assert!(!rt.tick(true, 50));
        // Single-tick pulse on release
        assert!(rt.tick(false, 60));
        // Subsequent released ticks stay low
        assert!(!rt.tick(false, 70));
    }

    #[test]
    fn turbo_activator_alternates_deterministically() {
        let mut rt = ActivatorRuntime::new(ActivatorKind::Turbo { interval_ms: 50 });
        assert!(rt.tick(true, 100)); // [0..50) -> on
        assert!(rt.tick(true, 149));
        assert!(!rt.tick(true, 150)); // [50..100) -> off
        assert!(!rt.tick(true, 199));
        assert!(rt.tick(true, 200)); // [100..150) -> on
        assert!(!rt.tick(true, 250)); // [150..200) -> off
        assert!(!rt.tick(false, 260));
        // Re-pressing restarts phase cleanly at on
        assert!(rt.tick(true, 270));
    }

    #[test]
    fn turbo_zero_interval_does_not_divide_by_zero() {
        let mut rt = ActivatorRuntime::new(ActivatorKind::Turbo { interval_ms: 0 });
        assert!(rt.tick(true, 0));
        assert!(!rt.tick(true, 1));
        assert!(rt.tick(true, 2));
    }

    #[test]
    fn m57f_first_set_admission_blocks_carried_controls_without_losing_fresh_input() {
        let mut engine = ActionLayerEngine::new();
        let carried = inputs(&["old", "release", "modifier"]);
        assert!(engine.tick(&carried, 1).is_empty());
        let layer = ActionLayer::new("Temporary")
            .with_binding("old", ActionBinding::regular("Overlay action"))
            .with_binding("release", ActionBinding::new("Overlay release", ActivatorKind::ReleasePress));
        engine.register_action_set(ActionSet::new("Game")
            .with_binding("old", ActionBinding::regular("Base action"))
            .with_binding("release", ActionBinding::new("Base release", ActivatorKind::ReleasePress))
            .with_binding("fresh", ActionBinding::regular("Fresh"))
            .with_mode_shift(ModeShift::new("Shift", "modifier")
                .with_binding("fresh", ActionBinding::regular("Shifted fresh")))
            .with_layer(layer));
        // A controller sample may precede the first game/set. Its held
        // buttons and modifier must not be newly owned by the first set.
        assert_eq!(engine.tick(&inputs(&["old","release","modifier","fresh"]), 2), actions(&["Fresh"]));
        assert!(engine.push_layer("Temporary"));
        assert!(engine.active_actions().contains("Fresh"));
        assert_eq!(engine.tick(&inputs(&["old","modifier","fresh"]), 3), actions(&["Fresh"]));
        assert_eq!(engine.tick(&inputs(&["old","fresh"]), 4), actions(&["Fresh"]));
        assert!(engine.tick(&inputs(&[]), 5).is_empty());
        assert_eq!(engine.tick(&inputs(&["old","release","modifier","fresh"]), 6),
            actions(&["Overlay action","Shifted fresh"]));
        assert!(engine.remove_layer("Temporary"));
        assert_eq!(engine.tick(&inputs(&["old","fresh"]), 7), actions(&["Base action","Fresh"]));
        assert!(engine.tick(&inputs(&[]), 8).is_empty(), "old overlay release cannot fire in base");
        assert!(engine.tick(&inputs(&["release"]), 9).is_empty());
        assert_eq!(engine.tick(&inputs(&[]), 10), actions(&["Base release"]));
    }

    #[test]
    fn m57f_nested_layer_releases_restore_below_and_retire_only_old_routes() {
        let mut engine = ActionLayerEngine::new();
        let release = |s: &str| ActionBinding::new(s, ActivatorKind::ReleasePress);
        let regular = |s: &str| ActionBinding::regular(s);
        let lower = ActionLayer::new("Lower")
            .with_binding("trigger", regular("Lower"))
            .with_binding("edge", release("Lower release"))
            .with_binding("left", regular("Shared"))
            .with_binding("right", regular("Shared"))
            .with_mode_shift(ModeShift::new("One", "lb").with_binding("trigger", regular("Shift")))
            .with_mode_shift(ModeShift::new("Two", "rb").with_binding("trigger", regular("Shift")));
        let upper = ActionLayer::new("Upper").with_binding("trigger", regular("Upper"))
            .with_binding("edge", release("Upper release"));
        engine.register_action_set(ActionSet::new("Game")
            .with_binding("trigger", regular("Base"))
            .with_binding("edge", release("Base release"))
            .with_layer(lower).with_layer(upper));
        engine.register_action_set(ActionSet::new("Menu")
            .with_binding("trigger", regular("Menu"))
            .with_binding("edge", release("Menu release"))
            .with_binding("independent", regular("Independent"))
            .with_layer(ActionLayer::new("Lower").with_binding("trigger", regular("Menu lower"))));
        assert!(engine.push_layer("Lower"));
        assert!(engine.push_layer("Upper"));
        assert_eq!(engine.tick(&inputs(&["trigger","edge","lb","rb","left","right"]), 0),
            actions(&["Upper","Shared"]));
        assert_eq!(engine.pop_layer().as_deref(), Some("Upper"));
        assert_eq!(engine.active_actions(), &actions(&["Shared"]));
        assert_eq!(engine.tick(&inputs(&["trigger","edge","rb","right"]), 1), actions(&["Shift","Shared"]));
        // A release after an intervening held sample must not arm the lower edge.
        assert_eq!(engine.tick(&inputs(&["trigger","lb","right"]), 2), actions(&["Shift","Shared"]));
        assert_eq!(engine.tick(&inputs(&["trigger","right"]), 3), actions(&["Lower","Shared"]));
        assert_eq!(engine.tick(&inputs(&["trigger"]), 4), actions(&["Lower"]));
        assert!(engine.remove_layer("Lower"));
        assert!(engine.active_actions().is_empty());
        assert_eq!(engine.tick(&inputs(&["trigger"]), 5), actions(&["Base"]));
        assert_eq!(engine.tick(&inputs(&["trigger","edge"]), 6), actions(&["Base"]));
        assert!(engine.push_layer("Lower"));
        assert_eq!(engine.tick(&inputs(&["trigger","edge"]), 6), actions(&["Lower"]));
        assert!(engine.switch_action_set("Menu"));
        assert!(engine.layer_stack().is_empty());
        assert!(engine.active_actions().is_empty());
        assert_eq!(engine.tick(&inputs(&["trigger","edge","independent"]), 7), actions(&["Independent"]));
        assert_eq!(engine.tick(&inputs(&["independent"]), 8), actions(&["Independent"]));
        assert_eq!(engine.tick(&inputs(&["trigger","independent"]), 9), actions(&["Menu","Independent"]));
        engine.on_disconnect();
        assert!(engine.active_actions().is_empty());
        assert!(engine.tick(&inputs(&["trigger","edge","independent"]), 10).is_empty());
        assert!(engine.tick(&inputs(&[]), 11).is_empty());
        assert!(engine.tick(&inputs(&["edge"]), 12).is_empty());
        assert_eq!(engine.tick(&inputs(&[]), 13), actions(&["Menu release"]));
    }


    #[test]
    fn action_layer_stack_lifo_precedence_and_operations() {
        let base = ActionSet::new("Gameplay")
            .with_binding("a", ActionBinding::regular("Jump"))
            .with_binding("b", ActionBinding::regular("Crouch"))
            .with_binding("x", ActionBinding::regular("Reload"))
            .with_layer(
                ActionLayer::new("Driving")
                    .with_binding("a", ActionBinding::regular("Accelerate"))
                    .with_binding("b", ActionBinding::regular("Brake")),
            )
            .with_layer(
                ActionLayer::new("Turret")
                    .with_binding("a", ActionBinding::regular("FireCannon")),
            );

        let mut engine = ActionLayerEngine::new();
        engine.register_action_set(base);

        // Base set only
        assert_eq!(engine.tick(&inputs(&["a", "b", "x"]), 0), actions(&["Jump", "Crouch", "Reload"]));

        // Push Driving: overrides a and b, leaves x untouched
        assert!(engine.push_layer("Driving"));
        assert_eq!(
            engine.tick(&inputs(&["a", "b", "x"]), 10),
            actions(&["Accelerate", "Brake", "Reload"])
        );

        // Push Turret on top: LIFO overrides a, Driving still overrides b, base handles x
        assert!(engine.push_layer("Turret"));
        assert_eq!(
            engine.tick(&inputs(&["a", "b", "x"]), 20),
            actions(&["FireCannon", "Brake", "Reload"])
        );

        // Promoting Driving moves it above Turret without duplicating
        assert!(engine.push_layer("Driving"));
        assert_eq!(engine.layer_stack().len(), 2);
        assert_eq!(
            engine.tick(&inputs(&["a", "b", "x"]), 30),
            actions(&["Accelerate", "Brake", "Reload"])
        );

        // Pop Driving -> Turret is back on top
        assert_eq!(engine.pop_layer().as_deref(), Some("Driving"));
        assert_eq!(
            engine.tick(&inputs(&["a", "b", "x"]), 40),
            actions(&["FireCannon", "Crouch", "Reload"])
        );

        // Clear all layers -> back to base
        engine.clear_layers();
        assert!(engine.layer_stack().is_empty());
        assert_eq!(engine.tick(&inputs(&["a", "b", "x"]), 50), actions(&["Jump", "Crouch", "Reload"]));

        // Unknown layer rejected
        assert!(!engine.push_layer("NonExistent"));
    }

    #[test]
    fn mode_shift_activates_while_modifier_held_and_reverts_cleanly() {
        let base = ActionSet::new("Combat")
            .with_binding("a", ActionBinding::regular("Jump"))
            .with_binding("x", ActionBinding::regular("LightAttack"))
            .with_mode_shift(
                ModeShift::new("AltSkills", "lb")
                    .with_binding("a", ActionBinding::regular("Dash"))
                    .with_binding("x", ActionBinding::regular("HeavyAttack")),
            );

        let mut engine = ActionLayerEngine::new();
        engine.register_action_set(base);

        // Without modifier: base bindings fire
        assert_eq!(engine.tick(&inputs(&["a"]), 0), actions(&["Jump"]));

        // Hold modifier lb while pressing a + x: remapped cleanly, Jump is NOT stuck
        assert_eq!(
            engine.tick(&inputs(&["lb", "a", "x"]), 10),
            actions(&["Dash", "HeavyAttack"])
        );

        // Release modifier lb while still holding a: reverts cleanly to Jump, Dash is NOT stuck
        assert_eq!(engine.tick(&inputs(&["a"]), 20), actions(&["Jump"]));

        // Release all
        assert!(engine.tick(&inputs(&[]), 30).is_empty());
    }

    #[test]
    fn disconnect_and_action_set_switch_reset_without_stuck_outputs() {
        let combat = ActionSet::new("Combat")
            .with_binding("a", ActionBinding::regular("Jump"))
            .with_binding("b", ActionBinding::new("ThrowGrenade", ActivatorKind::ReleasePress))
            .with_binding("rt", ActionBinding::new("Fire", ActivatorKind::Turbo { interval_ms: 50 }))
            .with_layer(
                ActionLayer::new("Aiming")
                    .with_binding("a", ActionBinding::new("HoldBreath", ActivatorKind::LongPress { hold_ms: 200 })),
            );
        let menu = ActionSet::new("Menu")
            .with_binding("a", ActionBinding::regular("Confirm"));

        let mut engine = ActionLayerEngine::new();
        engine.register_action_set(combat);
        engine.register_action_set(menu);
        assert!(engine.push_layer("Aiming"));

        // Hold a (LongPress), b (ReleasePress), rt (Turbo)
        assert_eq!(engine.tick(&inputs(&["a", "b", "rt"]), 0), actions(&["Fire"]));
        assert_eq!(engine.tick(&inputs(&["a", "b", "rt"]), 200), actions(&["HoldBreath", "Fire"]));

        // Controller disconnects mid-hold: zero stuck outputs and no spurious ReleasePress pulse!
        engine.on_disconnect();
        assert!(engine.active_actions().is_empty());
        assert!(engine.tick(&inputs(&[]), 210).is_empty());

        // Reconnect and hold again, then switch ActionSet mid-hold
        assert_eq!(engine.tick(&inputs(&["a", "b", "rt"]), 300), actions(&["Fire"]));
        assert_eq!(engine.tick(&inputs(&["a", "b", "rt"]), 500), actions(&["HoldBreath", "Fire"]));

        assert!(engine.switch_action_set("Menu"));
        assert_eq!(engine.active_action_set_name(), Some("Menu"));
        assert!(engine.layer_stack().is_empty());
        assert!(engine.active_actions().is_empty());

        // Next tick with empty inputs has zero stuck outputs and no ReleasePress pulse from Combat
        assert!(engine.tick(&inputs(&[]), 510).is_empty());
        // Menu bindings work cleanly
        assert_eq!(engine.tick(&inputs(&["a"]), 520), actions(&["Confirm"]));
    }

    #[test]
    fn serde_roundtrip_action_set() {
        let set = ActionSet::new("Default")
            .with_binding("a", ActionBinding::new("Jump", ActivatorKind::DoublePress { window_ms: 250 }))
            .with_mode_shift(
                ModeShift::new("Shift", "lb")
                    .with_binding("a", ActionBinding::new("SuperJump", ActivatorKind::LongPress { hold_ms: 300 })),
            )
            .with_layer(
                ActionLayer::new("Overlay")
                    .with_binding("x", ActionBinding::new("Rapid", ActivatorKind::Turbo { interval_ms: 40 })),
            );

        let json = serde_json::to_string(&set).expect("serialize ActionSet");
        let decoded: ActionSet = serde_json::from_str(&json).expect("deserialize ActionSet");
        assert_eq!(decoded, set);
    }

    #[test]
    fn layer_stack_enforces_max_depth_and_allows_promotion_at_cap() {
        let mut base = ActionSet::new("Gameplay");
        for i in 0..=MAX_LAYER_STACK_DEPTH {
            base.add_layer(
                ActionLayer::new(format!("L{i}"))
                    .with_binding("a", ActionBinding::regular(format!("Act{i}"))),
            );
        }

        let mut engine = ActionLayerEngine::new();
        engine.register_action_set(base);

        for i in 0..MAX_LAYER_STACK_DEPTH {
            assert!(engine.push_layer(&format!("L{i}")));
        }
        assert_eq!(engine.layer_stack().len(), MAX_LAYER_STACK_DEPTH);

        // Pushing a brand new layer beyond MAX_LAYER_STACK_DEPTH is rejected without mutating stack.
        assert!(!engine.push_layer(&format!("L{MAX_LAYER_STACK_DEPTH}")));
        assert_eq!(engine.layer_stack().len(), MAX_LAYER_STACK_DEPTH);
        let expected_top = format!("L{}", MAX_LAYER_STACK_DEPTH - 1);
        assert_eq!(
            engine.layer_stack().iter_lifo().next(),
            Some(expected_top.as_str())
        );

        // Promoting an already-active layer at cap succeeds without increasing depth.
        assert!(engine.push_layer("L0"));
        assert_eq!(engine.layer_stack().len(), MAX_LAYER_STACK_DEPTH);
        assert_eq!(engine.layer_stack().iter_lifo().next(), Some("L0"));
        assert_eq!(engine.tick(&inputs(&["a"]), 0), actions(&["Act0"]));
    }

    #[test]
    fn layer_stack_rollback_and_unknown_set_switch_preserve_state() {
        let base = ActionSet::new("Gameplay")
            .with_binding("a", ActionBinding::regular("BaseA"))
            .with_layer(ActionLayer::new("L1").with_binding("a", ActionBinding::regular("L1A")))
            .with_layer(ActionLayer::new("L2").with_binding("a", ActionBinding::regular("L2A")))
            .with_layer(ActionLayer::new("L3").with_binding("a", ActionBinding::regular("L3A")));

        let mut engine = ActionLayerEngine::new();
        engine.register_action_set(base);

        assert!(engine.push_layer("L1"));
        let checkpoint = engine.layer_stack().len();
        assert!(engine.push_layer("L2"));
        assert!(engine.push_layer("L3"));
        assert_eq!(engine.tick(&inputs(&["a"]), 0), actions(&["L3A"]));

        // Switching to a non-existent ActionSet fails atomically without losing layers or actions.
        assert!(!engine.switch_action_set("DoesNotExist"));
        assert_eq!(engine.active_action_set_name(), Some("Gameplay"));
        assert_eq!(engine.layer_stack().len(), 3);
        assert_eq!(engine.active_actions(), &actions(&["L3A"]));

        // Roll back to checkpoint -> restores L1 cleanly.
        engine.rollback_layers_to(checkpoint);
        assert_eq!(engine.layer_stack().as_slice(), &["L1".to_string()]);
        assert_eq!(engine.tick(&inputs(&["a"]), 10), actions(&["L1A"]));
    }

    #[test]
    fn replacing_active_action_set_prunes_removed_layers() {
        let v1 = ActionSet::new("Main")
            .with_binding("a", ActionBinding::regular("BaseA"))
            .with_layer(ActionLayer::new("Keep").with_binding("a", ActionBinding::regular("KeepA")))
            .with_layer(ActionLayer::new("Drop").with_binding("a", ActionBinding::regular("DropA")));

        let mut engine = ActionLayerEngine::new();
        engine.register_action_set(v1);
        assert!(engine.push_layer("Keep"));
        assert!(engine.push_layer("Drop"));
        assert_eq!(engine.layer_stack().len(), 2);

        let v2 = ActionSet::new("Main")
            .with_binding("a", ActionBinding::regular("BaseA"))
            .with_layer(ActionLayer::new("Keep").with_binding("a", ActionBinding::regular("KeepA")));
        engine.register_action_set(v2);

        assert_eq!(engine.layer_stack().as_slice(), &["Keep".to_string()]);
        assert_eq!(engine.tick(&inputs(&["a"]), 0), actions(&["KeepA"]));
    }

    #[test]
    fn equal_bindings_do_not_move_hold_or_release_across_mode_owners() {
        let hold = ActionBinding::new("Charged", ActivatorKind::LongPress { hold_ms: 100 });
        let release = ActionBinding::new("Release", ActivatorKind::ReleasePress);
        let set = ActionSet::new("Play")
            .with_binding("a", hold.clone())
            .with_binding("b", release.clone())
            .with_mode_shift(ModeShift::new("L", "lb")
                .with_binding("a", hold.clone())
                .with_binding("b", release.clone()))
            .with_mode_shift(ModeShift::new("R", "rb")
                .with_binding("a", hold)
                .with_binding("b", release));
        let mut engine = ActionLayerEngine::new();
        engine.register_action_set(set);

        assert!(engine.tick(&inputs(&["a", "b", "lb"]), 0).is_empty());
        assert!(engine.tick(&inputs(&["a", "b", "lb", "rb"]), 90).is_empty());
        // Both routes have equal values, but the lower shift did not own
        // this release. Returning to it starts its own hold from 110 ms.
        assert!(engine.tick(&inputs(&["a", "lb"]), 110).is_empty());
        assert!(engine.tick(&inputs(&["a", "lb"]), 209).is_empty());
        assert_eq!(engine.tick(&inputs(&["a", "lb"]), 210), actions(&["Charged"]));
        assert!(engine.tick(&inputs(&[]), 211).is_empty());
        assert!(engine.tick(&inputs(&["b"]), 220).is_empty());
        assert_eq!(engine.tick(&inputs(&[]), 221), actions(&["Release"]));
    }

    #[test]
    fn explicitly_removed_layer_cannot_reclaim_its_old_press_after_same_tick_repush() {
        let layer = ActionLayer::new("Overlay")
            .with_binding("b", ActionBinding::new("Fire", ActivatorKind::ReleasePress));
        let mut engine = ActionLayerEngine::new();
        engine.register_action_set(ActionSet::new("Play").with_layer(layer));
        assert!(engine.push_layer("Overlay"));
        assert!(engine.tick(&inputs(&["b"]), 0).is_empty());
        assert_eq!(engine.pop_layer().as_deref(), Some("Overlay"));
        assert!(engine.push_layer("Overlay"));
        assert!(engine.tick(&inputs(&[]), 1).is_empty());
        assert!(engine.tick(&inputs(&["b"]), 5).is_empty());
        assert_eq!(engine.tick(&inputs(&[]), 6), actions(&["Fire"]));
    }

    #[test]
    fn set_switch_reload_and_reconnect_wait_for_neutral_per_physical_input() {
        let adjust = |label: &str| ActionSet::new("New")
            .with_binding("b", ActionBinding::new(label, ActivatorKind::ReleasePress))
            .with_binding("a", ActionBinding::regular("Jump"))
            .with_mode_shift(ModeShift::new("Layer", "lb")
                .with_binding("a", ActionBinding::regular("ShiftJump")));
        let mut engine = ActionLayerEngine::new();
        engine.register_action_set(ActionSet::new("Old"));
        engine.register_action_set(adjust("Release"));
        assert!(engine.tick(&inputs(&["b", "lb"]), 0).is_empty());
        assert!(engine.switch_action_set("New"));
        assert_eq!(engine.tick(&inputs(&["a", "b", "lb"]), 1), actions(&["Jump"]));
        assert_eq!(engine.tick(&inputs(&["a", "lb"]), 2), actions(&["Jump"]));
        assert!(engine.tick(&inputs(&["b"]), 3).is_empty());
        engine.register_action_set(adjust("NewRelease"));
        assert!(engine.active_actions().is_empty());
        assert!(engine.tick(&inputs(&["b"]), 4).is_empty());
        assert!(engine.tick(&inputs(&[]), 5).is_empty());

        assert_eq!(engine.tick(&inputs(&["a", "b", "lb"]), 6), actions(&["ShiftJump"]));
        engine.on_disconnect();
        assert!(engine.active_actions().is_empty());
        assert!(engine.tick(&inputs(&["a", "b", "lb"]), 7).is_empty());
        assert!(engine.tick(&inputs(&["a", "lb"]), 8).is_empty());
        assert!(engine.tick(&inputs(&[]), 9).is_empty());
        assert_eq!(engine.tick(&inputs(&["a", "lb"]), 10), actions(&["ShiftJump"]));
        assert_eq!(engine.tick(&inputs(&["a"]), 11), actions(&["Jump"]));
        assert!(engine.tick(&inputs(&[]), 12).is_empty());
        assert!(engine.tick(&inputs(&["b"]), 13).is_empty());
        assert_eq!(engine.tick(&inputs(&[]), 14), actions(&["NewRelease"]));
    }

    #[test]
    fn rear_bank_chord_and_long_press_release_independently_after_scope_changes() {
        let programs = RearPrograms {
            r4: Some(R5Program { main: R5Button::A, press: R5Press::ChordLb, ..Default::default() }),
            r5: Some(R5Program { main: R5Button::X, press: R5Press::Long, ..Default::default() }),
            ..Default::default()
        };
        let down = [true, false, true, false];
        let up = [false; 4];
        let lb = R5Button::LB.mask();
        let a = R5Button::A.mask();
        let x = R5Button::X.mask();
        let mut bank = RearRuntime::default();
        bank.bind("synthetic-old");
        assert_eq!(bank.tick(42, 0, programs, up, 0, 0).mask(), 0);
        assert_eq!(bank.tick(42, 0, programs, down, lb, 10).mask(), a);
        assert_eq!(bank.tick(42, 0, programs, down, lb, 260).mask(), a);
        assert_eq!(bank.tick(42, 0, programs, down, lb, 510).mask(), a | x);
        assert_eq!(bank.tick(42, 0, programs, down, 0, 511).mask(), x);
        assert_eq!(bank.tick(42, 0, programs, [true, false, false, false], 0, 512).mask(), 0);

        assert_eq!(bank.tick(42, 1, programs, down, lb, 513).mask(), 0);
        assert_eq!(bank.tick(42, 0, programs, down, lb, 850).mask(), 0);
        bank.bind("synthetic-new");
        assert_eq!(bank.tick(42, 0, programs, down, lb, 1000).mask(), 0);
        assert_eq!(bank.tick(42, 0, programs, up, 0, 1001).mask(), 0);
        assert_eq!(bank.tick(42, 0, programs, down, lb, 1010).mask(), a);
        assert_eq!(bank.tick(42, 0, programs, down, lb, 1260).mask(), a);
        assert_eq!(bank.tick(42, 0, programs, down, lb, 1510).mask(), a | x);
        assert_eq!(bank.tick(42, 0, programs, [true, false, false, false], lb, 1511).mask(), a);
        assert_eq!(bank.tick(42, 0, programs, up, lb, 1512).mask(), 0);
    }

    #[test]
    fn release_of_hold_layer_never_arms_exposed_edge_only_binding() {
        let mut engine = ActionLayerEngine::new();
        engine.register_action_set(ActionSet::new("Play")
            .with_binding("a", ActionBinding::new("BaseRelease", ActivatorKind::ReleasePress))
            .with_binding("b", ActionBinding::new("Double", ActivatorKind::DoublePress { window_ms: 80 }))
            .with_binding("x", ActionBinding::regular("Shared"))
            .with_layer(ActionLayer::new("Hold")
                .with_binding("a", ActionBinding::regular("Temporary"))
                .with_binding("b", ActionBinding::regular("Shared"))));
        assert!(engine.push_layer("Hold"));
        assert_eq!(engine.tick(&inputs(&["a","b","x"]), 1), actions(&["Temporary","Shared"]));
        assert!(engine.remove_layer("Hold"));
        assert_eq!(engine.active_actions(), &actions(&["Shared"])); // x still owns it
        assert_eq!(engine.tick(&inputs(&["a","b","x"]), 2), actions(&["Shared"]));
        assert!(engine.tick(&inputs(&[]), 3).is_empty()); // no unowned BaseRelease
        assert!(engine.tick(&inputs(&["a","b"]), 4).is_empty()); // first real tap
        assert_eq!(engine.tick(&inputs(&[]), 5), actions(&["BaseRelease"]));
        assert_eq!(engine.tick(&inputs(&["b"]), 6), actions(&["Double"]));
    }

    #[test]
    fn m43h_held_override_retires_only_superseded_outputs_between_samples() {
        let mut engine = ActionLayerEngine::new();
        engine.register_action_set(
            ActionSet::new("Play")
                .with_binding("a", ActionBinding::regular("BaseA"))
                .with_binding("x", ActionBinding::regular("Shared"))
                .with_binding("y", ActionBinding::regular("Shared"))
                .with_layer(ActionLayer::new("Hold")
                    .with_binding("a", ActionBinding::regular("OverrideA"))
                    .with_binding("x", ActionBinding::regular("OverrideX"))),
        );
        let held = inputs(&["a", "x", "y"]);
        assert_eq!(engine.tick(&held, 1), actions(&["BaseA", "Shared"]));
        assert!(engine.push_layer("Hold"));
        // No fabricated press for the new owner before a real sample.
        // The other physical owner of Shared must survive.
        assert_eq!(engine.active_actions(), &actions(&["Shared"]));
        assert_eq!(engine.tick(&held, 2), actions(&["OverrideA", "OverrideX", "Shared"]));
        assert!(engine.remove_layer("Hold"));
        assert!(!engine.remove_layer("Hold"));
        assert_eq!(engine.active_actions(), &actions(&["Shared"]));
        assert_eq!(engine.tick(&held, 3), actions(&["BaseA", "Shared"]));
        assert!(engine.tick(&inputs(&[]), 4).is_empty());
    }

    #[test]
    fn m43h_promote_and_release_between_samples_cannot_resurrect_old_edge() {
        let edge = ActionBinding::new("Release", ActivatorKind::ReleasePress);
        let base = ActionSet::new("Play")
            .with_binding("side", ActionBinding::new("SideRelease", ActivatorKind::ReleasePress))
            .with_layer(ActionLayer::new("Hold").with_binding("a", edge.clone()))
            .with_layer(ActionLayer::new("Custom").with_binding("a", edge));
        let mut engine = ActionLayerEngine::new();
        engine.register_action_set(base.clone());
        assert!(engine.push_layer("Hold"));
        assert!(engine.push_layer("Custom"));
        assert!(engine.tick(&inputs(&["a", "side"]), 1).is_empty());

        // A held-layer promotion wins even when commands resolve to identical values.
        assert!(engine.push_layer("Hold"));
        assert_eq!(engine.layer_stack().len(), 2);
        assert!(engine.remove_layer("Hold"));
        assert!(!engine.remove_layer("Hold"));
        assert_eq!(engine.layer_stack().as_slice(), &["Custom".to_owned()]);
        assert_eq!(engine.tick(&inputs(&[]), 2), actions(&["SideRelease"]));

        // An explicit reload retires a press and a reconnect requires neutral.
        assert!(engine.tick(&inputs(&["a"]), 3).is_empty());
        let updated = base.with_binding("a", ActionBinding::regular("NewBase"));
        engine.register_action_set(updated);
        assert!(engine.active_actions().is_empty());
        assert_eq!(engine.layer_stack().as_slice(), &["Custom".to_owned()]);
        assert!(engine.tick(&inputs(&["a"]), 4).is_empty());
        assert!(engine.tick(&inputs(&[]), 5).is_empty());
        assert!(engine.tick(&inputs(&["a"]), 6).is_empty());
        engine.on_disconnect();
        assert!(engine.active_actions().is_empty());
        assert!(engine.tick(&inputs(&["a"]), 7).is_empty());
        assert!(engine.tick(&inputs(&[]), 8).is_empty());
        assert!(engine.tick(&inputs(&["a"]), 9).is_empty());
        assert_eq!(engine.tick(&inputs(&[]), 10), actions(&["Release"]));
    }

    #[test]
    fn popping_layer_mid_hold_prevents_spurious_release_press_and_stuck_outputs() {
        let base = ActionSet::new("Combat")
            .with_binding("a", ActionBinding::regular("Jump"))
            .with_layer(
                ActionLayer::new("Grenade")
                    .with_binding("a", ActionBinding::new("Throw", ActivatorKind::ReleasePress))
                    .with_binding("x", ActionBinding::regular("PinPull")),
            );

        let mut engine = ActionLayerEngine::new();
        engine.register_action_set(base);
        assert!(engine.push_layer("Grenade"));

        // Hold both a (ReleasePress) and x (layer-only binding).
        assert_eq!(engine.tick(&inputs(&["a", "x"]), 0), actions(&["PinPull"]));

        // Pop layer while buttons are still held -> Throw must not fire spuriously, PinPull must not stick.
        assert_eq!(engine.pop_layer().as_deref(), Some("Grenade"));
        assert_eq!(engine.tick(&inputs(&["a", "x"]), 10), actions(&["Jump"]));
        assert!(engine.tick(&inputs(&[]), 20).is_empty());
    }

    #[test]
    fn m54g_same_action_survives_layer_toggle_and_opposite_release_orders() {
        let regular = |name: &str| ActionBinding::regular(name);
        let edge = |name: &str| ActionBinding::new(name, ActivatorKind::ReleasePress);

        for held in ["left", "right"] {
            let mut engine = ActionLayerEngine::new();
            engine.register_action_set(
                ActionSet::new("First")
                    .with_layer(
                        ActionLayer::new("Aim")
                            .with_binding("left", regular("Shared"))
                            .with_binding("right", regular("Shared"))
                            .with_binding("edge", edge("First release")),
                    )
                    .with_layer(ActionLayer::new("Toggle").with_binding("left", regular("Shared"))),
            );
            engine.register_action_set(
                ActionSet::new("Second")
                    .with_binding("left", regular("Second base"))
                    .with_binding("new", regular("Independent"))
                    .with_layer(
                        ActionLayer::new("Aim")
                            .with_binding("left", regular("Second overlay"))
                            .with_binding("right", regular("Second overlay"))
                            .with_binding("edge", edge("Second release")),
                    ),
            );

            assert!(engine.push_layer("Aim"));
            let old = inputs(&["left", "right", "edge"]);
            assert_eq!(engine.tick(&old, 1), actions(&["Shared"]));
            assert!(engine.push_layer("Toggle"));
            // Identical binding values do not transfer the left input's owner.
            // The right input, which was not overridden, keeps Shared alive.
            assert_eq!(engine.active_actions(), &actions(&["Shared"]));
            assert_eq!(engine.tick(&old, 2), actions(&["Shared"]));
            assert!(engine.remove_layer("Toggle"));
            assert_eq!(engine.active_actions(), &actions(&["Shared"]));
            assert_eq!(engine.tick(&inputs(&[held, "edge"]), 3), actions(&["Shared"]));
            assert!(engine.tick(&inputs(&["edge"]), 4).is_empty());

            assert_eq!(engine.tick(&old, 5), actions(&["Shared"]));
            assert!(engine.push_layer("Toggle"));
            assert!(engine.switch_action_set("Second"));
            assert!(engine.layer_stack().is_empty(), "a same-named layer is not portable");
            assert!(engine.active_actions().is_empty());
            let carried = inputs(&["left", "right", "edge", "new"]);
            assert_eq!(engine.tick(&carried, 6), actions(&["Independent"]));
            assert_eq!(
                engine.tick(&inputs(&["right", "edge", "new"]), 7),
                actions(&["Independent"]),
            );
            assert_eq!(engine.tick(&carried, 8), actions(&["Independent", "Second base"]));
            assert!(engine.push_layer("Aim"));
            assert_eq!(engine.tick(&carried, 9), actions(&["Independent", "Second overlay"]));

            // Exercise the engine's actual disconnect/reconnect barrier, not an OS focus event.
            engine.on_disconnect();
            assert!(engine.active_actions().is_empty());
            assert!(engine.tick(&carried, 10).is_empty(), "first held sample must not fire");
            assert!(engine.tick(&inputs(&["right", "edge", "new"]), 11).is_empty());
            assert_eq!(engine.tick(&carried, 12), actions(&["Second overlay"]));
            assert!(engine.tick(&inputs(&[]), 13).is_empty(), "no stale release pulse");
            assert!(engine.tick(&inputs(&["edge"]), 14).is_empty());
            assert_eq!(engine.tick(&inputs(&[]), 15), actions(&["Second release"]));
        }
    }
}
