//! A press must not reach the game and a menu. Guide and Quick are separate
//! D-Bus-only mappings. The rest of the pad is diverted for the shortest
//! possible time, from the first down edge until the last release.
use crate::bigpicture::quick_access::chord_bridge::{
    ChordDebouncer, ChordTrigger, RELEASE_DRAIN_LIMIT,
};
use std::time::{Duration, Instant};

#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Key {
    Guide = 1,
    Quick,
    South,
    East,
    North,
    West,
    Up,
    Down,
    Left,
    Right,
    L1,
    L2,
    L3,
    R1,
    R2,
    R3,
    Start,
    Select,
    // Internal chord only. Never accepted as an external D-Bus action.
    Keyboard,
}

impl Key {
    fn from_action(name: &str) -> Option<Self> {
        Some(match name {
            "ui_guide" => Self::Guide,
            "ui_quick" => Self::Quick,
            "ui_accept" => Self::South,
            "ui_back" => Self::East,
            "ui_context" => Self::North,
            "ui_action" => Self::West,
            "ui_up" => Self::Up,
            "ui_down" => Self::Down,
            "ui_left" => Self::Left,
            "ui_right" => Self::Right,
            "ui_l1" => Self::L1,
            "ui_l2" => Self::L2,
            "ui_l3" => Self::L3,
            "ui_r1" => Self::R1,
            "ui_r2" => Self::R2,
            "ui_r3" => Self::R3,
            "ui_option" => Self::Start,
            "ui_select" => Self::Select,
            _ => return None,
        })
    }

    fn mask(self) -> u32 {
        1 << (self as u8)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Step {
    Ignore,
    Acquire,
    Key(Key),
    Release,
    Abort,
}

#[derive(Default, Debug)]
pub(super) struct Gate {
    held: u32,
    blocked: u32,
    captured: bool,
    draining: bool,
    guide_chord: bool,
    open_sent: bool,
    visible: bool,
    debouncer: ChordDebouncer,
    opening: Option<Instant>,
    escape: Option<Instant>,
    awaiting: Option<Instant>,
    repeat: Option<(Key, Instant)>,
}

impl Gate {
    /// Cancel every deadline, including the long-Guide escape and pending
    /// mapping ACK. A release from this generation must never open a drawer.
    pub fn invalidate(&mut self) {
        let blocked = self.blocked | self.held;
        *self = Self { blocked, ..Self::default() };
    }

    /// Account for releases while dropping pre-resume and paused signals.
    pub fn discard(&mut self, action: &str, value: f64) {
        if let Some(key) = Key::from_action(action)
            && (0.0..=1.0).contains(&value)
        {
            if value >= 0.5 {
                self.blocked |= key.mask();
            } else {
                self.blocked &= !key.mask();
            }
        }
    }

    pub fn event(&mut self, action: &str, value: f64, now: Instant) -> Step {
        let Some(key) = Key::from_action(action) else {
            return Step::Ignore;
        };
        if !value.is_finite() || !(0.0..=1.0).contains(&value) {
            return Step::Ignore;
        }
        let down = value >= 0.5;
        let mask = key.mask();
        if down && self.blocked & Key::Guide.mask() != 0 && matches!(key, Key::South | Key::East | Key::West) {
            self.blocked |= mask;
        }
        if self.blocked & mask != 0 {
            if !down {
                self.blocked &= !mask;
            }
            return Step::Ignore;
        }
        if (self.held & mask != 0) == down {
            return Step::Ignore;
        }
        if !self.captured {
            if !down || !matches!(key, Key::Guide | Key::Quick) {
                return Step::Ignore;
            }
            // Reject post-close hardware microswitch bounce on QuickAccess
            // before touching InputPlumber InterceptMode so direct scanout
            // recovery is never interrupted.
            if key == Key::Quick && !self.debouncer.can_accept(ChordTrigger::QuickAccess, now) {
                self.blocked |= mask;
                return Step::Ignore;
            }
            self.captured = true;
            self.held = mask;
            self.opening = Some(now + Duration::from_secs(4));
            if key == Key::Guide {
                self.escape = Some(now + Duration::from_secs(3));
            }
            return Step::Acquire;
        }
        if down {
            self.held |= mask;
        } else {
            self.held &= !mask;
            if self.repeat.is_some_and(|(held, _)| held == key) {
                self.repeat = None;
            }
        }
        if self.draining {
            if self.held == 0 {
                return self.release();
            }
            return Step::Ignore;
        }
        if key == Key::Guide {
            if down {
                self.escape = Some(now + Duration::from_secs(3));
                self.guide_chord = self.held & Key::Quick.mask() != 0;
                return Step::Ignore;
            }
            self.escape = None;
            if std::mem::take(&mut self.guide_chord) || self.held & Key::Quick.mask() != 0 {
                return Step::Ignore;
            }
            return self.send_chord(ChordTrigger::Guide, Key::Guide, now);
        }
        if key == Key::Quick {
            if down {
                return Step::Ignore;
            }
            self.guide_chord = self.held & Key::Guide.mask() != 0;
            return self.send_chord(ChordTrigger::QuickAccess, Key::Quick, now);
        }
        if !down || self.held & Key::Quick.mask() != 0 {
            return Step::Ignore;
        }
        if self.held & Key::Guide.mask() != 0 {
            if !self.guide_chord && matches!(key, Key::South | Key::West) {
                self.guide_chord = true;
                let (trigger, emitted) = if key == Key::South {
                    (ChordTrigger::QuickAccess, Key::Quick)
                } else {
                    (ChordTrigger::Keyboard, Key::Keyboard)
                };
                return self.send_chord(trigger, emitted, now);
            }
            return Step::Ignore;
        }
        // Do not accept a button a player was pressing before the drawer
        // appeared. This includes the confirm input used by a Guide+A chord.
        if !self.visible {
            return Step::Ignore;
        }
        if matches!(key, Key::Up | Key::Down | Key::Left | Key::Right) {
            self.repeat = Some((key, now + Duration::from_millis(380)));
        }
        self.send(key, now)
    }

    fn send_chord(&mut self, trigger: ChordTrigger, key: Key, now: Instant) -> Step {
        // Before the first frame maps, never let a duplicate chord bounce
        // queue a close right behind the initial open trigger.
        if !self.visible && self.open_sent {
            return Step::Ignore;
        }
        if !self.debouncer.try_accept(trigger, now) {
            if !self.visible && !self.open_sent {
                // Transient capture for a bouncing Guide key: release without
                // opening an overlay or trapping focus.
                return self.closed(now);
            }
            return Step::Ignore;
        }
        if !self.visible {
            self.open_sent = true;
        }
        self.send(key, now)
    }

    fn send(&mut self, key: Key, now: Instant) -> Step {
        self.awaiting.get_or_insert(now + Duration::from_secs(4));
        Step::Key(key)
    }

    pub fn mapped(&mut self) {
        if self.captured && !self.draining {
            self.opening = None;
            self.open_sent = false;
            self.visible = true;
            self.awaiting = None;
        }
    }

    pub fn ack(&mut self) {
        // A late acknowledgement of the last handled press cannot cancel
        // the release deadline for a key-up that may never arrive.
        if !self.draining {
            self.awaiting = None;
        }
    }

    pub fn closed(&mut self, now: Instant) -> Step {
        if !self.captured || self.draining {
            return Step::Ignore;
        }
        if self.held == 0 {
            return self.release();
        }
        self.repeat = None;
        self.opening = None;
        self.escape = None;
        self.open_sent = false;
        self.visible = false;
        self.draining = true;
        self.awaiting = Some(now + RELEASE_DRAIN_LIMIT);
        Step::Ignore
    }

    pub fn draining(&self) -> bool {
        self.draining
    }

    fn release(&mut self) -> Step {
        *self = Self {
            blocked: self.blocked,
            debouncer: self.debouncer,
            ..Self::default()
        };
        Step::Release
    }

    pub fn deadline(&self) -> Option<Instant> {
        [self.opening, self.escape, self.awaiting, self.repeat.map(|(_, t)| t)]
            .into_iter()
            .flatten()
            .min()
    }

    pub fn due(&mut self, now: Instant) -> Step {
        if self.escape.is_some_and(|t| t <= now)
            || self.opening.is_some_and(|t| t <= now)
            || self.awaiting.is_some_and(|t| t <= now)
        {
            if self.draining {
                return self.release();
            }
            *self = Self::default();
            return Step::Abort;
        }
        if let Some((key, at)) = self.repeat
            && at <= now
            && self.visible
        {
            self.repeat = Some((key, now + Duration::from_millis(95)));
            return self.send(key, now);
        }
        Step::Ignore
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn invalidation_cancels_held_repeats_chords_and_stale_releases() {
        let now = Instant::now();
        let mut gate = Gate::default();
        assert_eq!(gate.event("ui_guide", 1.0, now), Step::Acquire);
        assert_eq!(gate.event("ui_accept", 1.0, now), Step::Key(Key::Quick));
        gate.invalidate();
        gate.mapped();
        gate.ack();
        assert_eq!(gate.deadline(), None);
        assert_eq!(gate.due(now + Duration::from_secs(10)), Step::Ignore);
        assert_eq!(gate.event("ui_guide", 1.0, now), Step::Ignore);
        assert_eq!(gate.event("ui_guide", 0.0, now), Step::Ignore);
        gate.discard("ui_accept", 0.0);
        gate.discard("ui_quick", 1.0);
        gate.invalidate();
        assert_eq!(gate.event("ui_quick", 0.0, now), Step::Ignore);
        assert_eq!(gate.event("ui_guide", 1.0, now), Step::Acquire);
        assert_eq!(gate.event("ui_guide", 0.0, now), Step::Key(Key::Guide));
        gate.mapped();
        assert_eq!(gate.event("ui_down", 1.0, now), Step::Key(Key::Down));
        gate.invalidate();
        assert_eq!(gate.deadline(), None);
        assert_eq!(gate.due(now + Duration::from_secs(5)), Step::Ignore);
    }
    #[test]
    fn never_consume_play_inputs_or_wake_a_timer_while_idle() {
        let now = Instant::now();
        let mut gate = Gate::default();
        for name in ["ui_up", "ui_accept", "ui_back", "ui_quick2", "ui_osk", "ui_start", "bad"] {
            assert_eq!(gate.event(name, 1.0, now), Step::Ignore);
        }
        assert_eq!(gate.event("ui_guide", f64::NAN, now), Step::Ignore);
        assert_eq!(gate.event("ui_quick", 0.0, now), Step::Ignore);
        assert!(gate.deadline().is_none());
        assert_eq!(gate.held, 0);
    }
    fn open(g: &mut Gate, t: Instant) {
        assert_eq!(g.event("ui_guide", 1.0, t), Step::Acquire);
        assert_eq!(g.event("ui_guide", 1.0, t), Step::Ignore);
        assert_eq!(g.event("ui_guide", 0.0, t), Step::Key(Key::Guide));
        g.mapped();
        assert_eq!(g.deadline(), None);
    }
    #[test]
    fn stale_ack_cannot_leave_the_controller_diverted() {
        let mut gate = Gate::default();
        let now = Instant::now();
        open(&mut gate, now);
        assert_eq!(gate.event("ui_back", 1.0, now), Step::Key(Key::East));
        assert_eq!(gate.closed(now), Step::Ignore);
        gate.ack();
        gate.mapped();
        assert!(gate.draining());
        assert_eq!(gate.closed(now + Duration::from_millis(840)), Step::Ignore);
        assert_eq!(gate.due(now + Duration::from_millis(850)), Step::Release);
        assert!(!gate.draining());
        assert_eq!(gate.deadline(), None);
    }
    #[test]
    fn guide_x_is_one_keyboard_event_and_drains_both_orders_without_backspace() {
        let t = Instant::now();
        for (first, last) in [("ui_action", "ui_guide"), ("ui_guide", "ui_action")] {
            let mut g = Gate::default();
            assert_eq!(g.event("ui_action", 1.0, t), Step::Ignore);
            assert_eq!(g.event("ui_guide", 1.0, t), Step::Acquire);
            assert_eq!(g.event("ui_action", 1.0, t), Step::Key(Key::Keyboard));
            assert_eq!(g.event("ui_action", 1.0, t), Step::Ignore);
            g.ack();
            g.mapped();
            assert_eq!(g.closed(t), Step::Ignore);
            assert_eq!(g.event(first, 0.0, t), Step::Ignore);
            assert_eq!(g.event(last, 0.0, t), Step::Release);
            assert!(g.deadline().is_none());
        }
        let mut g = Gate::default();
        open(&mut g, t);
        assert_eq!(g.event("ui_guide", 1.0, t), Step::Ignore);
        assert_eq!(g.event("ui_action", 1.0, t), Step::Key(Key::Keyboard));
        assert_eq!(g.event("ui_action", 0.0, t), Step::Ignore);
        assert_eq!(g.event("ui_guide", 0.0, t), Step::Ignore);
        assert_eq!(g.event("ui_action", 1.0, t), Step::Key(Key::West));
    }

    #[test]
    fn guide_a_is_one_quick_without_confirm_or_second_guide() {
        let mut g = Gate::default();
        let t = Instant::now();
        assert_eq!(g.event("ui_guide", 1.0, t), Step::Acquire);
        assert_eq!(g.event("ui_accept", 1.0, t), Step::Key(Key::Quick));
        g.mapped();
        assert_eq!(g.event("ui_guide", 0.0, t), Step::Ignore);
        assert_eq!(g.event("ui_accept", 0.0, t), Step::Ignore);
        assert_eq!(g.closed(t), Step::Release);
        assert_eq!(g.deadline(), None);
    }
    #[test]
    fn wait_for_release_before_game_receives_the_pad() {
        let mut g = Gate::default();
        let t = Instant::now();
        assert_eq!(g.event("ui_quick", 1.0, t), Step::Acquire);
        assert_eq!(g.event("ui_quick", 0.0, t), Step::Key(Key::Quick));
        assert_eq!(g.event("ui_accept", 1.0, t), Step::Ignore);
        g.mapped();
        assert_eq!(g.event("ui_accept", 0.0, t), Step::Ignore);
        assert_eq!(g.event("ui_back", 1.0, t), Step::Key(Key::East));
        assert_eq!(g.closed(t), Step::Ignore);
        assert_eq!(g.event("ui_back", 0.0, t), Step::Release);
        assert_eq!(g.event("ui_accept", 1.0, t), Step::Ignore);
    }
    #[test]
    fn missing_mapping_or_stuck_ui_has_a_bounded_escape() {
        let mut g = Gate::default();
        let t = Instant::now();
        g.event("ui_quick", 1.0, t);
        assert_eq!(g.due(t + Duration::from_secs(5)), Step::Abort);
        open(&mut g, t);
        g.event("ui_accept", 1.0, t);
        assert_eq!(g.due(t + Duration::from_secs(5)), Step::Abort);
        open(&mut g, t);
        g.event("ui_guide", 1.0, t);
        assert_eq!(g.due(t + Duration::from_secs(3)), Step::Abort);
        open(&mut g, t);
        g.event("ui_back", 1.0, t);
        g.closed(t);
        assert_eq!(g.due(t + Duration::from_secs(1)), Step::Release);
    }
    #[test]
    fn repeat_only_when_held_and_stop_after_release() {
        let mut g = Gate::default();
        let t = Instant::now();
        open(&mut g, t);
        assert_eq!(g.event("ui_down", 1.0, t), Step::Key(Key::Down));
        g.ack();
        assert_eq!(g.due(t + Duration::from_millis(275)), Step::Ignore);
        assert_eq!(g.due(t + Duration::from_millis(380)), Step::Key(Key::Down));
        g.ack();
        g.event("ui_down", 0.0, t);
        assert_eq!(g.deadline(), None);
    }

    #[test]
    fn quick_access_and_guide_chord_debounce_blocks_bounce_and_releases_cleanly() {
        use crate::bigpicture::quick_access::chord_bridge::CHORD_DEBOUNCE;
        let mut g = Gate::default();
        let t = Instant::now();

        // Pre-map bounce on QuickAccess must NOT queue a second Key::Quick.
        assert_eq!(g.event("ui_quick", 1.0, t), Step::Acquire);
        assert_eq!(g.event("ui_quick", 0.0, t), Step::Key(Key::Quick));
        assert_eq!(g.event("ui_quick", 1.0, t + Duration::from_millis(15)), Step::Ignore);
        assert_eq!(g.event("ui_quick", 0.0, t + Duration::from_millis(20)), Step::Ignore);

        // Once mapped, bounce inside CHORD_DEBOUNCE is still suppressed.
        g.mapped();
        assert_eq!(g.event("ui_quick", 1.0, t + Duration::from_millis(80)), Step::Ignore);
        assert_eq!(g.event("ui_quick", 0.0, t + Duration::from_millis(90)), Step::Ignore);

        // Intentional press at or after CHORD_DEBOUNCE dismisses cleanly.
        let t_close = t + CHORD_DEBOUNCE;
        assert_eq!(g.event("ui_quick", 1.0, t_close), Step::Ignore);
        assert_eq!(g.event("ui_quick", 0.0, t_close), Step::Key(Key::Quick));
        assert_eq!(g.closed(t_close), Step::Release);
        assert_eq!(g.deadline(), None);

        // Post-close QuickAccess microswitch bounce must NOT even trigger Acquire.
        assert_eq!(g.event("ui_quick", 1.0, t_close + Duration::from_millis(30)), Step::Ignore);
        assert_eq!(g.event("ui_quick", 0.0, t_close + Duration::from_millis(35)), Step::Ignore);
        assert_eq!(g.deadline(), None);

        // Guide+A after debounce opens QAM without leaking South/Guide.
        let t_reopen = t_close + CHORD_DEBOUNCE;
        assert_eq!(g.event("ui_guide", 1.0, t_reopen), Step::Acquire);
        assert_eq!(g.event("ui_accept", 1.0, t_reopen), Step::Key(Key::Quick));
        assert_eq!(g.event("ui_guide", 0.0, t_reopen), Step::Ignore);
        assert_eq!(g.event("ui_accept", 0.0, t_reopen), Step::Ignore);
        assert_eq!(g.closed(t_reopen), Step::Release);

        // Bouncing Guide immediately after closing Guide releases pad capture cleanly (no focus trap).
        let t_guide = t_reopen + CHORD_DEBOUNCE;
        assert_eq!(g.event("ui_guide", 1.0, t_guide), Step::Acquire);
        assert_eq!(g.event("ui_guide", 0.0, t_guide), Step::Key(Key::Guide));
        assert_eq!(g.closed(t_guide), Step::Release);
        assert_eq!(g.event("ui_guide", 1.0, t_guide + Duration::from_millis(40)), Step::Acquire);
        assert_eq!(g.event("ui_guide", 0.0, t_guide + Duration::from_millis(45)), Step::Release);
        assert_eq!(g.deadline(), None);
    }
}
