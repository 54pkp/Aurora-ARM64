//! A press must not reach the game and a menu. Guide and Quick are separate
//! D-Bus-only mappings. The rest of the pad is diverted for the shortest
//! possible time, from the first down edge until the last release.
use crate::bigpicture::quick_access::chord_bridge::{
    CAPTURE_ACK_LIMIT, CHORD_DEBOUNCE, ChordDebouncer, ChordTrigger, GUIDE_CHORD_WINDOW, RELEASE_DRAIN_LIMIT,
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
    // Internal chords only. Never accepted as an external D-Bus action.
    Keyboard,
    Screenshot,
    SaveClip,
    // Transport-only freshness for physical horizontal edges. Repeats
    // keep the original direction packets and ordinary navigation.
    FreshLeft,
    FreshRight,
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

    fn is_down(self, value: f64, held: u32) -> bool {
        // RT picks a Pinyin candidate, then submits on the next press.
        // Keep the current press threshold, but require the same return
        // to neutral as the Big Picture pad before allowing another press.
        if self == Self::R2 && held & self.mask() != 0 {
            value > 0.20
        } else {
            value >= 0.5
        }
    }
}

/// Minimum interval between repeated `Back` (`ui_back`) activations within an
/// open overlay to reject microswitch bounce without delaying intentional taps.
const BACK_BOUNCE_GUARD: Duration = Duration::from_millis(80);

/// G10.04 chord window: a simultaneous Guide+X press can lose X to the game
/// before InterceptMode=3 takes effect, and the profile's `ui_osk` (or a late
/// `ui_action`) then arrives just after Guide is released. Defer a short Guide
/// tap's menu emission so a late chord partner wins instead of opening the plain
/// menu. Near the hold boundary, keep the remaining transport grace instead
/// of letting which ready input stream was polled first decide the action.
const GUIDE_CHORD_HOLD: Duration = Duration::from_millis(300);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Step {
    Ignore,
    Acquire,
    Key(Key),
    Release,
}

#[derive(Default, Debug)]
pub(super) struct Gate {
    held: u32,
    // Physical edges still owned after close; never count them as live UI input.
    drain_held: u32,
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
    last_back: Option<Instant>,
    guide_down_at: Option<Instant>,
    pending_guide: Option<Instant>,
    // A verified profile action, distinct from a shadow edge (which a rebind cancels).
    pending_action: Option<Key>,
    direct_keyboard_until: Option<Instant>,
    // Raw X may repeat after the same late edge opened and mapped the OSK.
    late_keyboard_until: Option<Instant>,
    target_held: u32,
    target_down_at: [Option<Instant>; 3],
    capture_by: Option<Instant>,
    pending_shadow: Option<Key>,
    // Suppress the delayed D-Bus twin of the same consumed virtual press.
    shadow_echo: Option<(Key, Instant)>,
    shadow_rb_drain: bool,
}

impl Gate {
    /// Cancel every deadline, including the long-Guide escape and pending
    /// mapping ACK. A release from this generation must never open a drawer.
    pub fn invalidate(&mut self) {
        let blocked = self.blocked | self.held | self.drain_held;
        // The same target fd can outlive a sleep edge. Preserve sampled levels
        // only as a neutral-first baseline, never its pre-press or ACK latch.
        let target_held = self.target_held;
        *self = Self { blocked, target_held, ..Self::default() };
    }

    /// Account for releases while dropping pre-resume and paused signals.
    pub fn discard(&mut self, action: &str, value: f64) {
        if let Some(key) = Key::from_action(action).or_else(|| (action == "ui_osk").then_some(Key::Keyboard))
            && (0.0..=1.0).contains(&value)
        {
            if key.is_down(value, self.blocked) {
                self.blocked |= key.mask();
            } else {
                self.blocked &= !key.mask();
            }
        }
    }

    /// Only for the unique-owner InputEvent stream of the verified temporary
    /// profile. A device-level keyboard capability is already a complete chord;
    /// unlike a bare West it may acquire capture before an overlay is mapped.
    pub fn profile_event(&mut self, action: &str, value: f64, now: Instant) -> Step {
        if action != "ui_osk" || !(0.0..=1.0).contains(&value) {
            return self.event(action, value, now);
        }
        let bit = Key::Keyboard.mask();
        if self.draining {
            return self.drain_edge(Key::Keyboard, value >= 0.5);
        }
        if value < 0.5 {
            self.blocked &= !bit;
            self.held &= !bit;
            return Step::Ignore;
        }
        if self.held & bit != 0 || self.blocked & (bit | Key::Guide.mask()) != 0 {
            return Step::Ignore;
        }
        if !self.captured {
            if !self.debouncer.can_accept(ChordTrigger::Keyboard, now) { return Step::Ignore; }
            self.held = bit;
            self.captured = true;
            self.guide_chord = true;
            self.pending_action = Some(Key::Keyboard);
            self.capture_by = Some(now + CAPTURE_ACK_LIMIT);
            self.direct_keyboard_until = Some(now + GUIDE_CHORD_WINDOW);
            self.opening = Some(now + Duration::from_secs(4));
            return Step::Acquire;
        }
        if self.guide_chord && self.held & Key::Guide.mask() != 0 { return Step::Ignore; }
        self.held |= bit;
        if self.late_keyboard_until.is_some_and(|until| now < until) {
            return Step::Ignore; // Don't move the deadline for the same physical X.
        }
        self.guide_chord = true;
        self.send_chord(ChordTrigger::Keyboard, Key::Keyboard, now)
    }

    /// Replace levels after rebind/drop. A level is not an edge; it must not
    /// become either a pre-press or an action waiting for capture confirmation.
    pub fn reset_target_chords(&mut self, (x, south, tr): (bool, bool, bool)) {
        self.target_held = u32::from(x) * Key::West.mask()
            | u32::from(south) * Key::South.mask()
            | u32::from(tr) * Key::R1.mask();
        self.target_down_at = [None; 3];
        self.pending_shadow = None;
        self.shadow_rb_drain &= tr;
    }

    pub fn target_x_shadow(&mut self, down: bool, now: Instant) -> Step {
        self.target_shadow(0, Key::West, down, now)
    }

    pub fn target_south_shadow(&mut self, down: bool, now: Instant) -> Step {
        self.target_shadow(1, Key::South, down, now)
    }

    pub fn target_tr_shadow(&mut self, down: bool, now: Instant) -> Step {
        self.target_shadow(2, Key::R1, down, now)
    }

    fn target_shadow(&mut self, slot: usize, partner: Key, down: bool, now: Instant) -> Step {
        let mask = partner.mask();
        if (self.target_held & mask != 0) == down {
            return Step::Ignore;
        }
        if !down {
            self.target_held &= !mask;
            if partner == Key::R1 && std::mem::take(&mut self.shadow_rb_drain)
                && self.draining && self.drain_held == 0
            {
                return self.release();
            }
            return Step::Ignore;
        }
        self.target_held |= mask;
        if self.blocked & (Key::Guide.mask() | mask) != 0 {
            // The previous generation owns this edge. A later fresh Guide
            // may not borrow it as an X/A pre-press until physical neutral.
            self.target_down_at[slot] = None;
            return Step::Ignore;
        }
        self.target_down_at[slot] = Some(now);
        let guide_pending = self.held & Key::Guide.mask() != 0
            || self.pending_guide.is_some_and(|deadline| now < deadline);
        if !self.captured || self.draining || self.guide_chord || !guide_pending {
            return Step::Ignore;
        }
        if self.capture_by.is_some() {
            if self.pending_action.is_none() {
                self.pending_shadow.get_or_insert(partner); // one winner per Guide
            }
            Step::Ignore
        } else {
            self.emit_shadow(partner, now)
        }
    }

    fn emit_shadow(&mut self, partner: Key, now: Instant) -> Step {
        self.guide_chord = true;
        // Keep physical levels but do not borrow this chord's pre-press again.
        self.target_down_at = [None; 3];
        self.shadow_echo = Some((partner, now + GUIDE_CHORD_WINDOW));
        let step = self.guide_partner(partner, now);
        if partner == Key::R1 && self.draining && self.target_held & partner.mask() != 0 {
            self.shadow_rb_drain = true;
        }
        step
    }

    /// A newly sampled level may precede its unread evdev edge. Known steady
    /// holds are not new presses, and a finished ordinary A/RB tap is never
    /// borrowed for a later Guide. Preserve the existing X pre-press window.
    pub fn profile_event_with_target_chords(
        &mut self, action: &str, value: f64, now: Instant, snapshot: Option<(bool, bool, bool)>,
    ) -> Step {
        let fresh_guide = action == "ui_guide" && (0.5..=1.0).contains(&value)
            && (self.held | self.blocked) & Key::Guide.mask() == 0;
        let step = self.profile_event(action, value, now);
        if step == Step::Acquire {
            self.capture_by = Some(now + CAPTURE_ACK_LIMIT);
        }
        // An already mapped drawer owns mode 3: a face-button edge may still
        // precede Guide there. Duplicated Guide levels are not new chords.
        if !fresh_guide || !self.captured || self.draining || self.guide_chord {
            return step;
        }
        let levels = snapshot.map(|(x, south, tr)| [x, south, tr]);
        for (i, key) in [Key::West, Key::South, Key::R1].into_iter().enumerate() {
            let level = levels.map(|v| v[i]);
            let known = self.target_held & key.mask() != 0;
            let recent = self.target_down_at[i].is_some_and(|at| {
                now.checked_duration_since(at).is_some_and(|age| age <= GUIDE_CHORD_WINDOW)
            });
            if level == Some(false) {
                self.target_held &= !key.mask();
            }
            if self.blocked & key.mask() != 0 {
                // The outgoing drawer still owns this partner. Remember a
                // sampled high level without treating it as a new chord edge.
                if level == Some(true) {
                    self.target_held |= key.mask();
                }
                self.target_down_at[i] = None;
                continue;
            }
            if (level == Some(true) && !known)
                || (recent && (key == Key::West || (known && level != Some(false))))
            {
                if level == Some(true) {
                    self.target_held |= key.mask();
                }
                if self.capture_by.is_none() {
                    return self.emit_shadow(key, now);
                }
                self.pending_shadow.get_or_insert(key);
            }
        }
        step
    }

    /// Only called after verified InterceptMode=3. Until then a shadow can
    /// remember an edge but cannot open a drawer or issue a screenshot.
    pub fn captured_chord(&mut self, now: Instant) -> Step {
        let Some(by) = self.capture_by.take() else { return Step::Ignore };
        if now >= by {
            return self.release();
        }
        let shadow = self.pending_shadow.take();
        match self.pending_action.take() {
            Some(Key::Keyboard) => self.send_chord(ChordTrigger::Keyboard, Key::Keyboard, now),
            Some(Key::Quick) => self.send_chord(ChordTrigger::QuickAccess, Key::Quick, now),
            Some(Key::Screenshot) => self.send_screenshot_chord(now),
            Some(Key::SaveClip) => self.send_save_clip_chord(now),
            _ => match shadow {
                Some(key) => self.emit_shadow(key, now),
                None => self.due(now), // an already released Guide still gets exactly one turn
            },
        }
    }

    // Existing X-only fixtures exercise the same generalized production path.
    #[cfg(test)]
    pub fn reset_target_x(&mut self, held: bool) {
        self.reset_target_chords((held, false, false));
    }
    #[cfg(test)]
    pub fn profile_event_with_target_x(
        &mut self, action: &str, value: f64, now: Instant, x: Option<bool>,
    ) -> Step {
        self.profile_event_with_target_chords(action, value, now, x.map(|x| (x, false, false)))
    }
    #[cfg(test)]
    pub fn captured_keyboard(&mut self, now: Instant) -> Option<Key> {
        match self.captured_chord(now) {
            Step::Key(key) => Some(key),
            _ => None,
        }
    }

    pub fn event(&mut self, action: &str, value: f64, now: Instant) -> Step {
        if !value.is_finite() || !(0.0..=1.0).contains(&value) {
            return Step::Ignore;
        }
        // InputPlumber profiles can emit `ui_osk` directly for a Guide+X chord
        // once capture is active. Never accept it while idle (no Guide hold),
        // so play inputs or stray D-Bus signals cannot acquire capture.
        // The deadline belongs to the physical Guide release, not to which
        // ready branch the input loop happens to poll first.
        let within_guide_window = self.pending_guide.is_some_and(|at| now < at);
        if action == "ui_osk" {
            if self.captured
                && !self.draining
                && within_guide_window
                && value >= 0.5
                && !self.guide_chord
            {
                self.guide_chord = true;
                return self.send_chord(ChordTrigger::Keyboard, Key::Keyboard, now);
            }
            if self.captured
                && !self.draining
                && self.held & Key::Guide.mask() != 0
                && value >= 0.5
                && !self.guide_chord
            {
                self.guide_chord = true;
                return self.send_chord(ChordTrigger::Keyboard, Key::Keyboard, now);
            }
            return Step::Ignore;
        }
        let Some(key) = Key::from_action(action) else {
            return Step::Ignore;
        };
        let down = key.is_down(value, self.held | self.drain_held | self.blocked);
        let mask = key.mask();
        if self.draining {
            return self.drain_edge(key, down);
        }
        if down
            && self.blocked & Key::Guide.mask() != 0
            && matches!(key, Key::South | Key::East | Key::West | Key::North | Key::R1 | Key::Select)
        {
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
                self.guide_down_at = Some(now);
            }
            return Step::Acquire;
        }
        if down {
            self.held |= mask;
            if matches!(key, Key::Guide | Key::Quick | Key::East) {
                self.repeat = None;
            }
        } else {
            self.held &= !mask;
            if self.repeat.is_some_and(|(held, _)| held == key) {
                self.repeat = None;
            }
        }
        if let Some((partner, until)) = self.shadow_echo {
            if now >= until || (key == partner && !down) {
                self.shadow_echo = None;
            } else if key == partner {
                return Step::Ignore;
            }
        }
        if key == Key::Guide {
            if down {
                self.escape = Some(now + Duration::from_secs(3));
                self.guide_down_at = Some(now);
                // A contact bounce must not postpone the first release's menu deadline.
                if !within_guide_window {
                    self.pending_guide = None;
                }
                self.guide_chord = self.held & (Key::Quick.mask() | Key::Keyboard.mask()) != 0
                    || self.direct_keyboard_until.is_some_and(|until| now < until)
                    || self.late_keyboard_until.is_some_and(|until| now < until);
                return Step::Ignore;
            }
            self.escape = None;
            let held_for = self
                .guide_down_at
                .take()
                .map(|at| now.saturating_duration_since(at));
            if std::mem::take(&mut self.guide_chord) || self.held & Key::Quick.mask() != 0 {
                return Step::Ignore;
            }
            // A mapped menu receives the same out-of-order face-button reports
            // as an unmapped one. Do not dispatch its Guide/close action until
            // an intentional short tap can be distinguished from Guide+X/A.
            if !self.open_sent && let Some(held) = held_for {
                // Below 300ms a short tap gets the full transport window.
                // From 300ms on the remaining grace shrinks continuously:
                // a release at 300/301ms does not beat a concurrent X/A, but
                // a deliberate hold past hold+window still opens immediately.
                let grace = GUIDE_CHORD_WINDOW.saturating_sub(held.saturating_sub(GUIDE_CHORD_HOLD));
                if !grace.is_zero() {
                    self.pending_guide.get_or_insert(now + grace);
                    return Step::Ignore;
                }
            }
            if self.capture_by.is_some() {
                self.pending_guide = Some(now);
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
        // Back owns this still-unsent Guide tap even after physical Guide up.
        // Retire its deadline through the existing bounded release drain;
        // mapped or already-dispatched drawers retain their Back semantics.
        if down && key == Key::East && within_guide_window && !self.visible && !self.open_sent {
            self.guide_chord = true;
            return self.closed(now);
        }
        // The D-Bus partner may follow a short Guide release by one packet.
        // Consume exactly one partner, including A/RB, before the menu timer.
        if down && within_guide_window && !self.guide_chord
            && matches!(key, Key::South | Key::West | Key::North | Key::R1)
        {
            self.guide_chord = true;
            return self.guide_partner(key, now);
        }
        if !down || self.held & Key::Quick.mask() != 0 {
            return Step::Ignore;
        }
        if self.held & Key::Guide.mask() != 0 {
            if !self.guide_chord && matches!(key, Key::South | Key::West | Key::North | Key::R1) {
                self.guide_chord = true;
                return self.guide_partner(key, now);
            }
            if !self.guide_chord && key == Key::Select {
                self.guide_chord = true;
                return self.send_save_clip_chord(now);
            }
            // Pressing Back (East) while holding Guide before an overlay opens
            // cancels the pending hotkey cleanly so releasing Guide restores mode 0.
            if key == Key::East && !self.visible && !self.open_sent {
                self.guide_chord = true;
                return self.closed(now);
            }
            return Step::Ignore;
        }
        // Do not accept a button a player was pressing before the drawer
        // appeared. This includes the confirm input used by a Guide+A chord.
        if !self.visible {
            return Step::Ignore;
        }
        if matches!(key, Key::West | Key::North)
            && self.late_keyboard_until.is_some_and(|until| now < until)
        {
            return Step::Ignore;
        }
        if matches!(key, Key::Up | Key::Down | Key::Left | Key::Right) {
            self.repeat = Some((key, now + Duration::from_millis(380)));
        } else if key == Key::East {
            if self.last_back.is_some_and(|prev| now.saturating_duration_since(prev) < BACK_BOUNCE_GUARD) {
                return Step::Ignore;
            }
            self.last_back = Some(now);
            // Back is already admitted, but the UI may not have sent CLOSED
            // yet. The pending tap belongs to the pre-Back drawer and can
            // otherwise fire while that acknowledgement is still in flight.
            self.pending_guide = None;
        }
        self.send(match key {
            Key::Left => Key::FreshLeft,
            Key::Right => Key::FreshRight,
            other => other,
        }, now)
    }

    fn guide_partner(&mut self, key: Key, now: Instant) -> Step {
        if key == Key::R1 {
            self.pending_guide = None;
        }
        match key {
            Key::South => self.send_chord(ChordTrigger::QuickAccess, Key::Quick, now),
            Key::West | Key::North => self.send_chord(ChordTrigger::Keyboard, Key::Keyboard, now),
            Key::R1 => self.send_screenshot_chord(now),
            _ => Step::Ignore,
        }
    }

    // Only the capture ACK can dispatch a latched action. The first actual
    // partner wins, whether the profile or the virtual target reported it.
    fn defer_until_capture(&mut self, key: Key) -> bool {
        if self.capture_by.is_none() { return false; }
        if self.pending_shadow.is_none() {
            self.pending_action.get_or_insert(key);
        }
        true
    }

    fn send_chord(&mut self, trigger: ChordTrigger, key: Key, now: Instant) -> Step {
        if trigger == ChordTrigger::Keyboard {
            let until = now + GUIDE_CHORD_WINDOW;
            // A late X from any transport owns the entire physical shortcut,
            // including an out-of-order duplicate Guide or X after mapping.
            if self.pending_guide.is_some() {
                self.late_keyboard_until = Some(now + CHORD_DEBOUNCE);
            }
            self.direct_keyboard_until = Some(until);
        }
        if trigger != ChordTrigger::Guide {
            self.pending_guide = None;
        }
        if self.defer_until_capture(key) { return Step::Ignore; }
        // Before the first frame maps, never let a duplicate chord bounce
        // queue a close right behind the initial open trigger. Update the
        // debounce window so a bounce right after map cannot slip through.
        if !self.visible && self.open_sent {
            let _ = self.debouncer.try_accept(trigger, now);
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

    fn send_screenshot_chord(&mut self, now: Instant) -> Step {
        if self.defer_until_capture(Key::Screenshot) { return Step::Ignore; }
        if !self.debouncer.try_accept(ChordTrigger::Screenshot, now) {
            if !self.visible && !self.open_sent {
                return self.closed(now);
            }
            return Step::Ignore;
        }
        if !self.visible && !self.open_sent {
            // Screenshot does not open an interactive drawer: emit Key::Screenshot
            // and immediately enter drain so releasing Guide+RB restores InterceptMode = 0.
            self.begin_drain(now);
            return Step::Key(Key::Screenshot);
        }
        self.send(Key::Screenshot, now)
    }

    fn send_save_clip_chord(&mut self, now: Instant) -> Step {
        if self.defer_until_capture(Key::SaveClip) { return Step::Ignore; }
        if !self.debouncer.try_accept(ChordTrigger::SaveClip, now) {
            if !self.visible && !self.open_sent {
                return self.closed(now);
            }
            return Step::Ignore;
        }
        if !self.visible && !self.open_sent {
            // SaveClip does not open an interactive drawer: emit Key::SaveClip
            // and immediately enter drain so releasing Guide+Select restores InterceptMode = 0.
            self.begin_drain(now);
            return Step::Key(Key::SaveClip);
        }
        self.send(Key::SaveClip, now)
    }

    fn send(&mut self, key: Key, now: Instant) -> Step {
        self.awaiting.get_or_insert(now + Duration::from_secs(4));
        Step::Key(key)
    }

    pub fn mapped(&mut self) {
        if self.captured && !self.draining && self.capture_by.is_none() {
            self.opening = None;
            self.open_sent = false;
            self.visible = true;
            self.awaiting = None;
        }
    }

    /// Programmatically acquire gamepad interception for a host-initiated
    /// overlay (such as Steamworks `ISteamUtils::ShowGamepadTextInput`).
    ///
    /// Moves any currently held buttons to `blocked` until released so their
    /// key-up cannot synthesize a stale chord, arms a bounded 4s map timeout,
    /// and returns `Step::Acquire` when transitioning from idle (or
    /// `Step::Ignore` when interception is already active).
    pub fn acquire(&mut self, now: Instant) -> Step {
        let was_captured = self.captured;
        self.blocked |= self.held | std::mem::take(&mut self.drain_held);
        self.held = 0;
        self.captured = true;
        self.draining = false;
        self.guide_chord = false;
        self.open_sent = true;
        self.visible = false;
        self.opening = Some(now + Duration::from_secs(4));
        self.escape = None;
        // A host-opened overlay starts a new input generation. Do not let
        // a queued keyboard ACK or a shadow edge from its predecessor open it.
        self.pending_action = None;
        self.direct_keyboard_until = None;
        self.late_keyboard_until = None;
        self.pending_shadow = None;
        self.capture_by = None;
        self.shadow_echo = None;
        self.shadow_rb_drain = false;
        self.target_down_at = [None; 3];
        self.pending_guide = None;
        self.guide_down_at = None;
        self.awaiting = None;
        self.repeat = None;
        if was_captured {
            Step::Ignore
        } else {
            Step::Acquire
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
        self.begin_drain(now);
        Step::Ignore
    }

    fn begin_drain(&mut self, now: Instant) {
        self.drain_held = std::mem::take(&mut self.held);
        self.repeat = None;
        self.opening = None;
        self.escape = None;
        self.pending_guide = None;
        self.guide_down_at = None;
        self.capture_by = None;
        self.pending_shadow = None;
        self.pending_action = None;
        self.open_sent = false;
        self.visible = false;
        self.draining = true;
        self.awaiting = Some(now + RELEASE_DRAIN_LIMIT);
    }

    // Continue consuming releases, but never dispatch a UI action, extend the
    // bounded drain deadline or let a late ACK recreate the retired capture.
    fn drain_edge(&mut self, key: Key, down: bool) -> Step {
        if !down {
            return self.cancel_held_keys(key.mask());
        }
        self.drain_held |= key.mask();
        Step::Ignore
    }

    pub fn draining(&self) -> bool {
        self.draining
    }

    pub fn is_captured(&self) -> bool {
        self.captured
    }

    #[cfg(test)]
    pub fn held_mask(&self) -> u32 {
        self.held
    }

    /// Immediately release grab on abnormal overlay exit or compositor fault.
    /// Any buttons still physically held are moved to `blocked` so their later
    /// release never triggers a stale chord or re-acquires capture.
    #[cfg(test)]
    pub fn force_release(&mut self) -> Step {
        if !self.captured {
            self.blocked |= self.held;
            self.held = 0;
            self.repeat = None;
            return Step::Ignore;
        }
        self.release()
    }

    /// Retire removed controller levels or physical releases during a grab
    /// drain. Neither can synthesize Guide/Quick; the last level restores pass.
    pub fn cancel_held_keys(&mut self, released_mask: u32) -> Step {
        if released_mask == 0 {
            return Step::Ignore;
        }
        self.held &= !released_mask;
        self.drain_held &= !released_mask;
        self.blocked &= !released_mask;
        if released_mask & Key::Guide.mask() != 0 {
            self.escape = None;
            self.guide_down_at = None;
            self.pending_guide = None;
            self.guide_chord = false;
            self.pending_shadow = None;
            self.pending_action = None;
            self.target_down_at = [None; 3];
        }
        if released_mask & Key::R1.mask() != 0 && std::mem::take(&mut self.shadow_rb_drain) {
            // Mode changes can move the physical release from evdev to D-Bus.
            self.target_held &= !Key::R1.mask();
        }
        if self.repeat.is_some_and(|(held, _)| released_mask & held.mask() != 0) {
            self.repeat = None;
        }
        if self.captured && self.held == 0 && self.drain_held == 0 && !self.shadow_rb_drain
            && (self.draining || (!self.visible && !self.open_sent)) {
            return self.release();
        }
        Step::Ignore
    }

    fn release(&mut self) -> Step {
        *self = Self {
            blocked: self.blocked | self.held | self.drain_held,
            debouncer: self.debouncer,
            // The same fd survives drawer close: retain levels, not edges.
            target_held: self.target_held,
            ..Self::default()
        };
        Step::Release
    }

    pub fn deadline(&self) -> Option<Instant> {
        [
            self.opening,
            self.escape,
            self.awaiting,
            self.capture_by,
            self.pending_guide.filter(|_| self.capture_by.is_none()),
            self.repeat.map(|(_, t)| t),
        ]
            .into_iter()
            .flatten()
            .min()
    }

    pub fn due(&mut self, now: Instant) -> Step {
        if self.capture_by.is_some_and(|t| t <= now)
            || self.escape.is_some_and(|t| t <= now)
            || self.opening.is_some_and(|t| t <= now)
            || self.awaiting.is_some_and(|t| t <= now)
        {
            // Recoverable escape / timeout: release InputPlumber InterceptMode
            // back to PASS (0) immediately and block any still-held buttons so
            // their release never triggers a stale tap. Keeping the guard alive
            // lets the next Guide/QAM press reopen cleanly.
            return self.release();
        }
        if self.capture_by.is_none() && self.pending_guide.is_some_and(|t| t <= now) {
            self.pending_guide = None;
            if self.captured && !self.draining && !self.guide_chord {
                // If a bounced Guide level is still high, its later release
                // belongs to the tap being emitted now, not a second menu.
                self.guide_chord = self.held & Key::Guide.mask() != 0;
                return self.send_chord(ChordTrigger::Guide, Key::Guide, now);
            }
            return Step::Ignore;
        }
        if let Some((key, at)) = self.repeat
            && at <= now
            && self.visible
            && self.held & key.mask() != 0
        {
            self.repeat = Some((key, now + Duration::from_millis(95)));
            return self.send(key, now);
        }
        Step::Ignore
    }
}

/// Physical controller stream descriptor for multi-controller hotplug routing.
/// Multiple InputPlumber virtual targets (for example `deck-uhid` + `xb360`
/// backed by the same `CompositeDevice0`) share one `physical_id` so only one
/// active stream emits actions per physical pad.
#[cfg(test)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct PadStream {
    pub stream_id: String,
    pub physical_id: String,
    pub target_kind: String,
    pub builtin: bool,
}

#[cfg(test)]
pub(super) fn canonical_physical_id(composite_path: Option<&str>, transport_id: &str) -> String {
    if let Some(composite) = composite_path.map(str::trim).filter(|s| !s.is_empty()) {
        format!("composite:{composite}")
    } else {
        format!("device:{}", transport_id.trim())
    }
}

#[cfg(test)]
fn stream_priority(target_kind: &str) -> u8 {
    match target_kind.trim().to_ascii_lowercase().as_str() {
        "deck-uhid" | "deck" => 3,
        "native" | "usb" | "bt" | "bluetooth" | "ds5" | "ds5-edge" | "ds4" | "switch-pro" => 2,
        "xb360" | "xbox-360" | "xbox360" => 1,
        _ => 0,
    }
}

#[cfg(test)]
#[derive(Debug)]
struct PhysicalPad {
    physical_id: String,
    builtin: bool,
    streams: Vec<PadStream>,
    active_stream_id: String,
    held: u32,
}

#[cfg(test)]
impl PhysicalPad {
    fn best_stream_id(&self) -> Option<&str> {
        self.streams
            .iter()
            .enumerate()
            .max_by(|(idx_a, a), (idx_b, b)| {
                stream_priority(&a.target_kind)
                    .cmp(&stream_priority(&b.target_kind))
                    .then_with(|| idx_b.cmp(idx_a))
            })
            .map(|(_, s)| s.stream_id.as_str())
    }
}

/// Multi-controller hotplug coordinator wrapping [`Gate`].
///
/// Guarantees:
/// - Physical device deduplication: when InputPlumber exposes both `deck-uhid`
///   and `xb360` for the same composite pad, only the highest-priority stream
///   drives the gate (zero double input).
/// - Clean unplug recovery: disconnecting a pad clears all of its held buttons
///   immediately (zero stuck keys or runaway repeats) and releases grab if the
///   gate was draining on those buttons.
/// - Stable controller ordering: built-in pad stays slot 0 when connected and
///   external USB/BT pads retain relative connection order across hotplugs.
#[cfg(test)]
#[derive(Default, Debug)]
pub(super) struct MultiPadRouter {
    pads: Vec<PhysicalPad>,
    gate: Gate,
}

#[cfg(test)]
impl MultiPadRouter {
    pub fn connect(&mut self, stream: PadStream) -> bool {
        let stream_id = stream.stream_id.trim();
        let physical_id = stream.physical_id.trim();
        if stream_id.is_empty() || physical_id.is_empty() {
            return false;
        }
        let normalized = PadStream {
            stream_id: stream_id.to_owned(),
            physical_id: physical_id.to_owned(),
            target_kind: stream.target_kind.trim().to_owned(),
            builtin: stream.builtin,
        };
        if let Some(pad) = self.pads.iter_mut().find(|p| p.physical_id == normalized.physical_id) {
            if pad.streams.iter().any(|s| s.stream_id == normalized.stream_id) {
                return false;
            }
            pad.builtin |= normalized.builtin;
            pad.streams.push(normalized);
            // Only switch the primary stream while idle so a hot-added mirror
            // never splits a held button press and its release across streams.
            if pad.held == 0
                && let Some(best) = pad.best_stream_id()
            {
                pad.active_stream_id = best.to_owned();
            }
            return true;
        }
        let active_stream_id = normalized.stream_id.clone();
        let builtin = normalized.builtin;
        let entry = PhysicalPad {
            physical_id: normalized.physical_id.clone(),
            builtin,
            streams: vec![normalized],
            active_stream_id,
            held: 0,
        };
        if builtin && self.pads.first().is_none_or(|first| !first.builtin) {
            self.pads.insert(0, entry);
        } else {
            self.pads.push(entry);
        }
        true
    }

    pub fn disconnect(&mut self, stream_id: &str) -> Step {
        let stream_id = stream_id.trim();
        let Some(pad_idx) = self
            .pads
            .iter()
            .position(|p| p.streams.iter().any(|s| s.stream_id == stream_id))
        else {
            return Step::Ignore;
        };
        let was_active = self.pads[pad_idx].active_stream_id == stream_id;
        self.pads[pad_idx].streams.retain(|s| s.stream_id != stream_id);

        let mut step = Step::Ignore;
        if was_active {
            let dropped = std::mem::take(&mut self.pads[pad_idx].held);
            let still_held_elsewhere = self.other_pads_held_mask(pad_idx);
            let cleared = dropped & !still_held_elsewhere;
            if cleared != 0 {
                step = self.gate.cancel_held_keys(cleared);
            }
            if let Some(next_primary) = self.pads[pad_idx].best_stream_id() {
                self.pads[pad_idx].active_stream_id = next_primary.to_owned();
            }
        }
        if self.pads[pad_idx].streams.is_empty() {
            self.pads.remove(pad_idx);
        }
        step
    }

    pub fn event(&mut self, stream_id: &str, action: &str, value: f64, now: Instant) -> Step {
        let stream_id = stream_id.trim();
        let Some(pad_idx) = self.pads.iter().position(|p| p.active_stream_id == stream_id) else {
            return Step::Ignore;
        };
        if !value.is_finite() || !(0.0..=1.0).contains(&value) {
            return Step::Ignore;
        }
        if action == "ui_osk" {
            if self.pads[pad_idx].held & Key::Guide.mask() != 0 {
                return self.gate.event(action, value, now);
            }
            return Step::Ignore;
        }
        let Some(key) = Key::from_action(action) else {
            return Step::Ignore;
        };
        let down = key.is_down(value, self.pads[pad_idx].held);
        let mask = key.mask();
        let other_held = self.other_pads_held_mask(pad_idx);

        if down {
            if self.pads[pad_idx].held & mask != 0 {
                return Step::Ignore;
            }
            self.pads[pad_idx].held |= mask;
            if other_held & mask != 0 {
                return Step::Ignore;
            }
            self.gate.event(action, value, now)
        } else {
            let had_bit = self.pads[pad_idx].held & mask != 0;
            self.pads[pad_idx].held &= !mask;
            // Re-elect the highest-priority stream once this pad returns to idle
            // (for example if `deck-uhid` attached while `xb360` had a button held).
            if self.pads[pad_idx].held == 0
                && let Some(best) = self.pads[pad_idx].best_stream_id()
                && best != self.pads[pad_idx].active_stream_id
            {
                self.pads[pad_idx].active_stream_id = best.to_owned();
            }
            if !had_bit || other_held & mask != 0 {
                return Step::Ignore;
            }
            self.gate.event(action, value, now)
        }
    }

    fn other_pads_held_mask(&self, skip_idx: usize) -> u32 {
        self.pads
            .iter()
            .enumerate()
            .filter(|(idx, _)| *idx != skip_idx)
            .fold(0, |acc, (_, pad)| acc | pad.held)
    }

    pub fn ordered_pads(&self) -> Vec<&str> {
        self.pads.iter().map(|p| p.physical_id.as_str()).collect()
    }

    pub fn active_stream(&self, physical_id: &str) -> Option<&str> {
        self.pads
            .iter()
            .find(|p| p.physical_id == physical_id)
            .map(|p| p.active_stream_id.as_str())
    }

    pub fn pad_held_mask(&self, physical_id: &str) -> u32 {
        self.pads
            .iter()
            .find(|p| p.physical_id == physical_id)
            .map_or(0, |p| p.held)
    }

    pub fn total_held_mask(&self) -> u32 {
        self.pads.iter().fold(0, |acc, pad| acc | pad.held)
    }

    pub fn gate(&self) -> &Gate {
        &self.gate
    }

    pub fn gate_mut(&mut self) -> &mut Gate {
        &mut self.gate
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn w53_blocked_qam_partner_snapshot_cannot_cross_into_host_popup() {
        for (action, snapshot, plain, chord) in [
            ("ui_action", (true, false, false), Key::West, Key::Keyboard),
            ("ui_accept", (false, true, false), Key::South, Key::Quick),
            ("ui_r1", (false, false, true), Key::R1, Key::Screenshot),
        ] {
            for timeout_before_host in [false, true] {
                let t = Instant::now();
                let at = |ms| t + Duration::from_millis(ms);
                let mut g = Gate::default();
                assert_eq!(g.profile_event("ui_quick", 1.0, at(0)), Step::Acquire);
                assert_eq!(g.profile_event("ui_quick", 0.0, at(1)), Step::Key(Key::Quick));
                g.mapped();
                // The ordered profile reports the press while its raw twin
                // has not been consumed. It belongs to the outgoing QAM.
                assert_eq!(g.profile_event(action, 1.0, at(2)), Step::Key(plain));
                g.ack();
                assert_eq!(g.closed(at(3)), Step::Ignore);
                assert!(g.draining());

                let host = if timeout_before_host {
                    let end = at(3) + RELEASE_DRAIN_LIMIT;
                    assert_eq!(g.due(end), Step::Release);
                    end + Duration::from_millis(1)
                } else {
                    at(4)
                };
                assert_eq!(g.acquire(host), if timeout_before_host { Step::Acquire } else { Step::Ignore });
                g.mapped();
                assert!(!g.draining());

                // A fresh Guide obtains a synchronized high level for the old
                // partner before the raw twin. The level is not a new shortcut.
                let now = host + Duration::from_millis(1);
                assert_eq!(
                    g.profile_event_with_target_chords("ui_guide", 1.0, now, Some(snapshot)),
                    Step::Ignore,
                    "{action}, timeout={timeout_before_host}"
                );
                assert_eq!(g.profile_event(action, 1.0, now), Step::Ignore);
                assert_eq!(g.profile_event("ui_guide", 0.0, now), Step::Ignore);
                assert_eq!(g.due(now + GUIDE_CHORD_WINDOW), Step::Key(Key::Guide));
                g.ack();

                // A complete neutral-to-press transition still allows the chord.
                let fresh = now + Duration::from_secs(1);
                assert_eq!(g.profile_event(action, 0.0, fresh), Step::Ignore);
                let shadow = |g: &mut Gate, down, at| match action {
                    "ui_action" => g.target_x_shadow(down, at),
                    "ui_accept" => g.target_south_shadow(down, at),
                    _ => g.target_tr_shadow(down, at),
                };
                assert_eq!(shadow(&mut g, false, fresh), Step::Ignore);
                assert_eq!(g.profile_event_with_target_chords(
                    "ui_guide", 1.0, fresh, Some((false, false, false)),
                ), Step::Ignore);
                assert_eq!(shadow(&mut g, true, fresh), Step::Key(chord));
            }
        }
    }

    #[test]
    fn g10_guide_release_before_x_in_chord_window_upgrades_once_without_menu_leak() {
        let t = Instant::now();
        let at = |ms| t + Duration::from_millis(ms);
        for source in ["ui_action", "ui_context", "ui_osk", "shadow"] {
            let mut g = Gate::default();
            assert_eq!(g.profile_event_with_target_chords("ui_guide", 1., t, None), Step::Acquire);
            assert_eq!(g.captured_chord(at(4)), Step::Ignore);
            assert_eq!(g.profile_event("ui_guide", 0., at(10)), Step::Ignore);
            // The partner beats the original release deadline by just 1 ms.
            let step = if source == "shadow" { g.target_x_shadow(true, at(129)) }
                else { g.profile_event(source, 1., at(129)) };
            assert_eq!(step, Step::Key(Key::Keyboard), "{source}");
            g.mapped();
            if source == "shadow" {
                assert_eq!(g.target_x_shadow(false, at(130)), Step::Ignore);
            } else {
                assert_eq!(g.profile_event(source, 0., at(130)), Step::Ignore);
            }
            assert_eq!(g.due(at(130)), Step::Ignore);
            for (edge, level, ms) in [("ui_guide", 1., 134), ("ui_guide", 0., 135),
                ("ui_action", 1., 140), ("ui_action", 0., 141), ("ui_osk", 1., 150),
                ("ui_osk", 0., 151), ("ui_guide", 1., 302), ("ui_guide", 0., 303),
                ("ui_action", 1., 304), ("ui_action", 0., 305)] {
                assert_eq!(g.profile_event(edge, level, at(ms)), Step::Ignore, "{source}: {edge}");
            }
            assert_eq!(g.due(at(430)), Step::Ignore);
            assert_eq!(g.profile_event("ui_action", 1., at(431)), Step::Key(Key::West));
            assert_eq!(g.profile_event("ui_action", 0., at(432)), Step::Ignore);
            assert_eq!(g.closed(at(433)), Step::Release);
        }

        let mut solo = Gate::default();
        assert_eq!(solo.event("ui_guide", 1., t), Step::Acquire);
        assert_eq!(solo.event("ui_guide", 0., at(10)), Step::Ignore);
        assert_eq!(solo.event("ui_guide", 1., at(127)), Step::Ignore);
        assert_eq!(solo.due(at(129)), Step::Ignore);
        assert_eq!(solo.due(at(130)), Step::Key(Key::Guide));
        assert_eq!(solo.event("ui_guide", 0., at(135)), Step::Ignore);
        assert_eq!(solo.due(at(300)), Step::Ignore);
        assert_eq!(solo.closed(at(300)), Step::Release);
    }

    #[test]
    fn mapped_guide_waits_for_the_late_partner_and_close_drains_once() {
        let t = Instant::now();
        for (action, expected) in [("ui_action", Key::Keyboard), ("ui_accept", Key::Quick)] {
            let mut g = Gate::default();
            assert_eq!(g.acquire(t), Step::Acquire);
            g.mapped();
            assert_eq!(g.profile_event_with_target_chords("ui_guide", 1., t, None), Step::Ignore);
            let up = t + Duration::from_millis(35);
            assert_eq!(g.profile_event("ui_guide", 0., up), Step::Ignore);
            let edge = up + GUIDE_CHORD_WINDOW - Duration::from_millis(1);
            assert_eq!(g.profile_event(action, 1., edge), Step::Key(expected));
            assert_eq!(g.due(up + GUIDE_CHORD_WINDOW), Step::Ignore);
            assert_eq!(g.closed(edge), Step::Ignore);
            assert_eq!(g.profile_event(action, 0., edge + GUIDE_CHORD_WINDOW), Step::Release);
            assert_eq!(g.held_mask(), 0);
            assert_eq!(g.deadline(), None);
        }
        let mut g = Gate::default();
        assert_eq!(g.acquire(t), Step::Acquire);
        g.mapped();
        assert_eq!(g.profile_event("ui_guide", 1., t), Step::Ignore);
        assert_eq!(g.profile_event("ui_guide", 0., t), Step::Ignore);
        assert_eq!(g.due(t + GUIDE_CHORD_WINDOW), Step::Key(Key::Guide));
        assert_eq!(g.closed(t + GUIDE_CHORD_WINDOW), Step::Release);
    }

    #[test]
    fn mapped_prepress_uses_established_grab_not_a_second_capture() {
        let t = Instant::now();
        let mut g = Gate::default();
        assert_eq!(g.acquire(t), Step::Acquire);
        g.mapped();
        assert_eq!(g.target_x_shadow(true, t), Step::Ignore);
        let edge = t + Duration::from_millis(8);
        assert_eq!(g.profile_event_with_target_chords("ui_guide", 1., edge, Some((true, false, false))), Step::Key(Key::Keyboard));
        assert_eq!(g.profile_event_with_target_chords("ui_guide", 1., edge, None), Step::Ignore);
        assert_eq!(g.captured_chord(edge), Step::Ignore);
        assert_eq!(g.profile_event("ui_action", 1., edge), Step::Ignore);
        assert_eq!(g.closed(edge), Step::Ignore);
        assert_eq!(g.held_mask(), 0);
        assert_eq!(g.profile_event("ui_guide", 0., edge), Step::Ignore);
        assert_eq!(g.profile_event("ui_action", 0., edge), Step::Release);
        assert_eq!(g.due(edge + GUIDE_CHORD_WINDOW), Step::Ignore);
        assert_eq!(g.deadline(), None);
    }

    #[test]
    fn unplug_during_mapped_short_guide_never_dispatches_stale_menu() {
        let t = Instant::now();
        let mut g = Gate::default();
        assert_eq!(g.acquire(t), Step::Acquire);
        g.mapped();
        assert_eq!(g.event("ui_guide", 1., t), Step::Ignore);
        assert_eq!(g.event("ui_guide", 0., t), Step::Ignore);
        assert_eq!(g.cancel_held_keys(Key::Guide.mask()), Step::Ignore);
        assert_eq!(g.due(t + GUIDE_CHORD_WINDOW), Step::Ignore);
        assert_eq!(g.closed(t + GUIDE_CHORD_WINDOW), Step::Release);
    }

    #[test]
    fn w20a_keyboard_edge_on_either_side_of_ack_owns_the_short_tap() {
        for before_ack in [true, false] {
            for source in ["shadow", "ui_action", "ui_context", "ui_osk"] {
                let t = Instant::now();
                let at = |ms| t + Duration::from_millis(ms);
                let mut g = Gate::default();
                assert_eq!(g.profile_event_with_target_chords("ui_guide", 1.0, t, None), Step::Acquire);
                assert_eq!(g.profile_event("ui_guide", 0.0, at(10)), Step::Ignore);
                let edge = |g: &mut Gate, pressed, when| if source == "shadow" {
                    g.target_x_shadow(pressed, when)
                } else {
                    g.profile_event(source, if pressed { 1.0 } else { 0.0 }, when)
                };
                if before_ack {
                    assert_eq!(edge(&mut g, true, at(50)), Step::Ignore);
                    assert_eq!(edge(&mut g, false, at(53)), Step::Ignore);
                    // The timer runs first; the valid in-window tap survives a long RTT.
                    assert_eq!(g.due(at(150)), Step::Ignore);
                    assert_eq!(g.deadline(), Some(t + CAPTURE_ACK_LIMIT));
                    assert_eq!(g.captured_chord(at(200)), Step::Key(Key::Keyboard));
                } else {
                    assert_eq!(g.captured_chord(at(20)), Step::Ignore);
                    assert_eq!(edge(&mut g, true, at(50)), Step::Key(Key::Keyboard));
                    assert_eq!(edge(&mut g, false, at(53)), Step::Ignore);
                }
                assert_eq!(g.captured_chord(at(201)), Step::Ignore);
                assert_eq!(g.due(at(202)), Step::Ignore);
                g.mapped();
                assert_eq!(g.closed(at(203)), Step::Release);
            }
        }
    }

    #[test]
    fn w20a_missing_and_boundary_ack_drop_latches_and_rearm_plain_guide() {
        for ack_at_expiry in [false, true] {
            let mut g = Gate::default();
            let t = Instant::now();
            assert_eq!(g.profile_event_with_target_chords("ui_guide", 1.0, t, None), Step::Acquire);
            assert_eq!(g.target_x_shadow(true, t), Step::Ignore);
            assert_eq!(g.profile_event("ui_guide", 0.0, t), Step::Ignore);
            g.ack();    // UI traffic is not an InterceptMode=3 acknowledgement.
            g.mapped();
            assert_eq!(g.due(t + GUIDE_CHORD_WINDOW), Step::Ignore);
            let by = t + CAPTURE_ACK_LIMIT;
            let release = if ack_at_expiry { g.captured_chord(by) } else { g.due(by) };
            assert_eq!(release, Step::Release);
            assert!(!g.is_captured() && !g.draining() && g.deadline().is_none());
            assert_eq!(g.captured_chord(by), Step::Ignore);
            assert_eq!(g.target_x_shadow(false, by), Step::Ignore);
            assert_eq!(g.profile_event_with_target_chords("ui_guide", 1.0, by, None), Step::Acquire);
            assert_eq!(g.profile_event("ui_guide", 0.0, by), Step::Ignore);
            assert_eq!(g.due(by + GUIDE_CHORD_WINDOW), Step::Ignore);
            assert_eq!(g.captured_chord(by + GUIDE_CHORD_WINDOW), Step::Key(Key::Guide));
            assert_eq!(g.due(by + GUIDE_CHORD_WINDOW), Step::Ignore);
        }
    }

    #[test]
    fn w20a_closing_pending_capture_does_not_resurrect_action_or_extend_drain() {
        let t = Instant::now();
        let mut g = Gate::default();
        assert_eq!(g.profile_event_with_target_chords("ui_guide", 1.0, t, Some((true, false, false))), Step::Acquire);
        assert_eq!(g.closed(t), Step::Ignore);
        assert_eq!(g.captured_chord(t), Step::Ignore);
        g.ack();
        g.mapped();
        assert_eq!(g.deadline(), Some(t + RELEASE_DRAIN_LIMIT));
        assert_eq!(g.due(t + RELEASE_DRAIN_LIMIT), Step::Release);
        assert_eq!(g.profile_event("ui_guide", 0.0, t + RELEASE_DRAIN_LIMIT), Step::Ignore);
        assert!(!g.is_captured());
    }

    #[test]
    fn w9a_late_guide_partners_only_fire_once_and_drain() {
        for (alias, key) in [("ui_action", Key::Keyboard), ("ui_context", Key::Keyboard),
                             ("ui_accept", Key::Quick), ("ui_r1", Key::Screenshot)] {
            for skew in [0, 12, 119] {
                let t = Instant::now();
                let mut g = Gate::default();
                assert_eq!(g.event("ui_guide", 1.0, t), Step::Acquire);
                let released = t + Duration::from_millis(12);
                assert_eq!(g.event("ui_guide", 0.0, released), Step::Ignore);
                let at = released + Duration::from_millis(skew);
                assert_eq!(g.event(alias, 1.0, at), Step::Key(key));
                assert_eq!(g.event(alias, 1.0, at), Step::Ignore);
                if key != Key::Screenshot {
                    g.mapped();
                    assert_eq!(g.closed(at), Step::Ignore);
                }
                assert_eq!(g.event(alias, 0.0, at), Step::Release);
                assert_eq!(g.due(released + GUIDE_CHORD_WINDOW), Step::Ignore);
            }
        }
    }

    #[test]
    fn w11a_short_south_during_rtt_is_quick_only_after_the_confirm_and_only_once() {
        let t = Instant::now();
        let mut g = Gate::default();
        let ms = |n| t + Duration::from_millis(n);
        assert_eq!(g.profile_event_with_target_chords("ui_guide", 1.0, t, None), Step::Acquire);
        // A complete press and release while mode 3 is outstanding.
        assert_eq!(g.target_south_shadow(true, ms(5)), Step::Ignore);
        assert_eq!(g.target_south_shadow(true, ms(6)), Step::Ignore);
        assert_eq!(g.target_south_shadow(false, ms(8)), Step::Ignore);
        assert_eq!(g.captured_chord(ms(20)), Step::Key(Key::Quick));
        assert_eq!(g.captured_chord(ms(21)), Step::Ignore);
        assert_eq!(g.profile_event("ui_guide", 0.0, ms(23)), Step::Ignore);
        g.mapped();
        // A delayed D-Bus echo cannot accept a menu item after the map.
        assert_eq!(g.profile_event("ui_accept", 1.0, ms(24)), Step::Ignore);
        assert_eq!(g.profile_event("ui_accept", 0.0, ms(25)), Step::Ignore);
        assert_eq!(g.due(ms(24) + GUIDE_CHORD_WINDOW), Step::Ignore);
        assert_eq!(g.profile_event("ui_accept", 1.0, ms(200)), Step::Key(Key::South));
    }

    #[test]
    fn w11a_plain_a_and_rb_taps_do_not_acquire_or_poison_a_later_guide() {
        let t = Instant::now();
        let mut g = Gate::default();
        for down in [true, true, false] {
            assert_eq!(g.target_south_shadow(down, t), Step::Ignore);
            assert_eq!(g.target_tr_shadow(down, t), Step::Ignore);
            assert!(!g.is_captured());
            assert_eq!(g.deadline(), None);
        }
        assert_eq!(g.profile_event_with_target_chords("ui_guide", 1.0, t, Some((false, false, false))), Step::Acquire);
        assert_eq!(g.captured_chord(t), Step::Ignore);
        assert_eq!(g.profile_event("ui_guide", 0.0, t), Step::Ignore);
        assert_eq!(g.due(t + GUIDE_CHORD_WINDOW), Step::Key(Key::Guide));
    }

    #[test]
    fn w11a_only_one_shadow_partner_per_guide_and_db_first_suppresses_evdev() {
        let t = Instant::now();
        for db_first in [false, true] {
            let mut g = Gate::default();
            assert_eq!(g.profile_event_with_target_chords("ui_guide", 1.0, t, None), Step::Acquire);
            if db_first {
                assert_eq!(g.captured_chord(t), Step::Ignore);
                assert_eq!(g.profile_event("ui_accept", 1.0, t), Step::Key(Key::Quick));
                assert_eq!(g.target_south_shadow(true, t), Step::Ignore);
            } else {
                assert_eq!(g.target_south_shadow(true, t), Step::Ignore);
                assert_eq!(g.target_tr_shadow(true, t), Step::Ignore);
                assert_eq!(g.captured_chord(t), Step::Key(Key::Quick));
                assert_eq!(g.profile_event("ui_r1", 1.0, t), Step::Ignore);
            }
            assert_eq!(g.target_south_shadow(false, t), Step::Ignore);
            assert_eq!(g.target_south_shadow(true, t + Duration::from_millis(250)), Step::Ignore);
        }
    }

    #[test]
    fn w11a_rb_waits_for_ack_and_drains_regardless_of_release_source() {
        let t = Instant::now();
        for db_release in [false, true] {
            let mut g = Gate::default();
            assert_eq!(g.profile_event_with_target_chords("ui_guide", 1.0, t, Some((false, false, true))), Step::Acquire);
            assert_eq!(g.target_tr_shadow(true, t), Step::Ignore);
            assert_eq!(g.captured_chord(t), Step::Key(Key::Screenshot));
            assert!(g.draining());
            assert_eq!(g.profile_event("ui_guide", 0.0, t), Step::Ignore);
            let release = if db_release { g.profile_event("ui_r1", 0.0, t) } else { g.target_tr_shadow(false, t) };
            assert_eq!(release, Step::Release);
            assert_eq!(g.deadline(), None);
        }
    }

    #[test]
    fn w11a_baseline_drop_cancels_latched_tap_without_synthesizing_action() {
        let t = Instant::now();
        let mut g = Gate::default();
        assert_eq!(g.profile_event_with_target_chords("ui_guide", 1.0, t, None), Step::Acquire);
        assert_eq!(g.target_south_shadow(true, t), Step::Ignore);
        g.reset_target_chords((false, false, false));
        g.reset_target_chords((false, true, true));
        assert_eq!(g.captured_chord(t), Step::Ignore);
        assert_eq!(g.target_south_shadow(true, t), Step::Ignore);
        assert_eq!(g.target_tr_shadow(true, t), Step::Ignore);
        assert_eq!(g.target_south_shadow(false, t), Step::Ignore);
        assert_eq!(g.target_south_shadow(true, t), Step::Key(Key::Quick));
    }

    #[test]
    fn w11a_post_guide_release_edges_respect_strict_existing_window() {
        let t = Instant::now();
        for rb in [false, true] {
            for on_time in [false, true] {
                let mut g = Gate::default();
                assert_eq!(g.profile_event_with_target_chords("ui_guide", 1.0, t, None), Step::Acquire);
                assert_eq!(g.captured_chord(t), Step::Ignore);
                assert_eq!(g.profile_event("ui_guide", 0.0, t), Step::Ignore);
                let deadline = t + GUIDE_CHORD_WINDOW;
                let edge = if on_time { deadline - Duration::from_millis(1) } else { deadline };
                let step = if rb { g.target_tr_shadow(true, edge) } else { g.target_south_shadow(true, edge) };
                if on_time {
                    assert_eq!(step, Step::Key(if rb { Key::Screenshot } else { Key::Quick }));
                    assert_eq!(g.due(deadline), Step::Ignore);
                    if rb { assert_eq!(g.target_tr_shadow(false, deadline), Step::Release); }
                } else {
                    assert_eq!(step, Step::Ignore);
                    assert_eq!(g.due(deadline), Step::Key(Key::Guide));
                }
            }
        }
    }

    #[test]
    fn w9a_held_shadow_is_not_a_new_press_on_next_guide_or_host_acquire() {
        let mut g = Gate::default();
        let t = Instant::now();
        assert_eq!(g.target_x_shadow(true, t), Step::Ignore);
        assert_eq!(g.profile_event_with_target_x("ui_guide", 1.0, t, Some(true)), Step::Acquire);
        assert_eq!(g.captured_keyboard(t), Some(Key::Keyboard));
        g.mapped();
        assert_eq!(g.event("ui_guide", 0.0, t), Step::Ignore);
        assert_eq!(g.closed(t), Step::Release);
        let later = t + Duration::from_secs(1);
        assert_eq!(g.profile_event_with_target_x("ui_guide", 1.0, later, Some(true)), Step::Acquire);
        assert_eq!(g.captured_keyboard(later), None);
        assert_eq!(g.target_x_shadow(false, later), Step::Ignore);
        assert_eq!(g.target_x_shadow(true, later), Step::Key(Key::Keyboard));

        let mut pending = Gate::default();
        assert_eq!(pending.profile_event_with_target_x("ui_guide", 1.0, t, Some(true)), Step::Acquire);
        assert_eq!(pending.acquire(t), Step::Ignore);
        assert_eq!(pending.captured_keyboard(t), None);
    }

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
        assert_eq!(gate.event("ui_guide", 0.0, now), Step::Ignore);
        assert_eq!(gate.due(now + GUIDE_CHORD_WINDOW), Step::Key(Key::Guide));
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
        // Short tap: menu emission waits out the G10.04 chord window.
        assert_eq!(g.event("ui_guide", 0.0, t), Step::Ignore);
        assert_eq!(g.due(t + GUIDE_CHORD_WINDOW), Step::Key(Key::Guide));
        g.mapped();
        assert_eq!(g.deadline(), None);
    }

    #[test]
    fn held_rt_cannot_confirm_in_a_reopened_drawer_until_neutral() {
        let t = Instant::now();
        let mut gate = Gate::default();
        open(&mut gate, t);
        assert_eq!(gate.event("ui_r2", 1.0, t), Step::Key(Key::R2));
        gate.invalidate();
        gate.discard("ui_r2", 0.49);
        open(&mut gate, t);
        for value in [0.52, 0.21, 0.8, 0.20, 0.49] {
            assert_eq!(gate.event("ui_r2", value, t), Step::Ignore);
        }
        assert_eq!(gate.event("ui_r2", 0.5, t), Step::Key(Key::R2));
    }

    #[test]
    fn partially_released_rt_stays_owned_by_its_pad_until_disconnect() {
        let t = Instant::now();
        let mut router = MultiPadRouter::default();
        assert!(router.connect(PadStream {
            stream_id: "pad".into(),
            physical_id: "builtin".into(),
            target_kind: "native".into(),
            builtin: true,
        }));
        open(router.gate_mut(), t);
        assert_eq!(router.event("pad", "ui_r2", 0.6, t), Step::Key(Key::R2));
        assert_eq!(router.event("pad", "ui_r2", 0.4, t), Step::Ignore);
        assert_eq!(router.pad_held_mask("builtin"), Key::R2.mask());
        assert_eq!(router.gate_mut().closed(t), Step::Ignore);
        assert_eq!(router.disconnect("pad"), Step::Release);
        assert!(router.gate().deadline().is_none());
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
        assert_eq!(g.due(t + Duration::from_secs(5)), Step::Release);
        assert_eq!(g.event("ui_quick", 0.0, t + Duration::from_secs(5)), Step::Ignore);
        let t1 = t + Duration::from_secs(6);
        open(&mut g, t1);
        g.event("ui_accept", 1.0, t1);
        assert_eq!(g.due(t1 + Duration::from_secs(5)), Step::Release);
        assert_eq!(g.event("ui_accept", 0.0, t1 + Duration::from_secs(5)), Step::Ignore);
        let t2 = t1 + Duration::from_secs(6);
        open(&mut g, t2);
        g.event("ui_guide", 1.0, t2);
        assert_eq!(g.due(t2 + Duration::from_secs(3)), Step::Release);
        assert_eq!(g.event("ui_guide", 0.0, t2 + Duration::from_secs(3)), Step::Ignore);
        let t3 = t2 + Duration::from_secs(4);
        open(&mut g, t3);
        g.event("ui_back", 1.0, t3);
        g.closed(t3);
        assert_eq!(g.due(t3 + Duration::from_secs(1)), Step::Release);
    }

    #[test]
    fn emergency_3s_guide_hold_resets_to_pass_and_allows_subsequent_qam_reopen() {
        let mut g = Gate::default();
        let t0 = Instant::now();

        // 1. Hold Guide for 3 s from idle (before any overlay maps):
        //    must immediately emit Step::Release (InterceptMode = PASS) instead of Abort.
        assert_eq!(g.event("ui_guide", 1.0, t0), Step::Acquire);
        assert!(g.is_captured());
        let t_escape = t0 + Duration::from_secs(3);
        assert_eq!(g.due(t_escape), Step::Release);
        assert!(!g.is_captured());
        assert!(!g.draining());
        assert_eq!(g.held_mask(), 0);
        assert_eq!(g.deadline(), None);

        // Releasing the still-held Guide button must be absorbed (no stale Guide tap).
        assert_eq!(g.event("ui_guide", 0.0, t_escape + Duration::from_millis(50)), Step::Ignore);
        assert!(!g.is_captured());

        // Subsequent QAM press reopens cleanly.
        let t_qam = t_escape + Duration::from_millis(200);
        assert_eq!(g.event("ui_quick", 1.0, t_qam), Step::Acquire);
        assert_eq!(g.event("ui_quick", 0.0, t_qam + Duration::from_millis(20)), Step::Key(Key::Quick));
        g.mapped();
        assert_eq!(g.deadline(), None);

        // 2. Hold Guide for 3 s while QAM is mapped:
        //    must also reset cleanly to PASS and allow another QAM reopen afterwards.
        let t_hold2 = t_qam + Duration::from_secs(1);
        assert_eq!(g.event("ui_guide", 1.0, t_hold2), Step::Ignore);
        let t_escape2 = t_hold2 + Duration::from_secs(3);
        assert_eq!(g.due(t_escape2), Step::Release);
        assert!(!g.is_captured());
        assert_eq!(g.deadline(), None);
        assert_eq!(g.event("ui_guide", 0.0, t_escape2 + Duration::from_millis(50)), Step::Ignore);

        let t_qam2 = t_escape2 + Duration::from_millis(200);
        assert_eq!(g.event("ui_guide", 1.0, t_qam2), Step::Acquire);
        assert_eq!(g.event("ui_accept", 1.0, t_qam2 + Duration::from_millis(10)), Step::Key(Key::Quick));
        g.mapped();
        assert_eq!(g.event("ui_accept", 0.0, t_qam2 + Duration::from_millis(20)), Step::Ignore);
        assert_eq!(g.event("ui_guide", 0.0, t_qam2 + Duration::from_millis(25)), Step::Ignore);
        assert_eq!(g.closed(t_qam2 + Duration::from_millis(30)), Step::Release);
        assert!(!g.is_captured());
    }
    #[test]
    fn m29zt_horizontal_transport_marks_only_new_edges() {
        let mut gate = Gate::default();
        let now = Instant::now();
        open(&mut gate, now);
        assert_eq!(gate.event("ui_right", 1.0, now), Step::Key(Key::FreshRight));
        gate.ack();
        assert_eq!(gate.due(now + Duration::from_millis(380)), Step::Key(Key::Right));
        gate.ack();
        assert_eq!(gate.event("ui_right", 0.0, now + Duration::from_millis(400)), Step::Ignore);
        assert_eq!(gate.event("ui_right", 1.0, now + Duration::from_millis(410)),
            Step::Key(Key::FreshRight));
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
        assert_eq!(g.event("ui_guide", 0.0, t_guide), Step::Ignore);
        assert_eq!(g.due(t_guide + GUIDE_CHORD_WINDOW), Step::Key(Key::Guide));
        assert_eq!(g.closed(t_guide + GUIDE_CHORD_WINDOW), Step::Release);
        assert_eq!(g.event("ui_guide", 1.0, t_guide + Duration::from_millis(40)), Step::Acquire);
        assert_eq!(g.event("ui_guide", 0.0, t_guide + Duration::from_millis(45)), Step::Ignore);
        assert_eq!(
            g.due(t_guide + Duration::from_millis(45) + GUIDE_CHORD_WINDOW),
            Step::Release
        );
        assert_eq!(g.deadline(), None);
    }

    #[test]
    fn w52_admitted_back_retires_pending_guide_before_closed_ack() {
        for bouncing_back in [false, true] {
            let mut g = Gate::default();
            let t = Instant::now();
            let ms = |n| t + Duration::from_millis(n);
            assert_eq!(g.event("ui_quick", 1.0, ms(0)), Step::Acquire);
            assert_eq!(g.event("ui_quick", 0.0, ms(1)), Step::Key(Key::Quick));
            g.mapped();
            g.ack();

            if bouncing_back {
                // This earlier Back navigated inside the still-mapped drawer.
                assert_eq!(g.event("ui_back", 1.0, ms(5)), Step::Key(Key::East));
                g.ack();
                assert_eq!(g.event("ui_back", 0.0, ms(6)), Step::Ignore);
            }
            assert_eq!(g.event("ui_guide", 1.0, ms(12)), Step::Ignore);
            assert_eq!(g.event("ui_guide", 0.0, ms(28)), Step::Ignore);
            let old_deadline = ms(28) + GUIDE_CHORD_WINDOW;
            assert_eq!(g.deadline(), Some(old_deadline));
            assert_eq!(
                g.event("ui_back", 1.0, ms(35)),
                if bouncing_back { Step::Ignore } else { Step::Key(Key::East) },
            );
            // The real timer path runs before CLOSED. A rejected Back bounce
            // must not discard a tap, but an admitted Back retires it.
            assert_eq!(
                g.due(old_deadline),
                if bouncing_back { Step::Key(Key::Guide) } else { Step::Ignore },
            );
            assert_eq!(g.event("ui_back", 0.0, ms(149)), Step::Ignore);
            assert_eq!(g.closed(ms(150)), Step::Release);

            assert_eq!(g.event("ui_guide", 1.0, ms(400)), Step::Acquire);
            assert_eq!(g.event("ui_guide", 0.0, ms(430)), Step::Ignore);
            let fresh_deadline = ms(430) + GUIDE_CHORD_WINDOW;
            assert_eq!(g.due(fresh_deadline), Step::Key(Key::Guide));
            assert_eq!(g.due(fresh_deadline), Step::Ignore);
        }
    }

    #[test]
    fn guide_chords_rapid_repeat_back_bounce_and_no_leaked_face_buttons() {
        use crate::bigpicture::quick_access::chord_bridge::CHORD_DEBOUNCE;
        let mut g = Gate::default();
        let t0 = Instant::now();

        // 1. Guide+A opens QAM once; repeated A or X during the same Guide hold never double-triggers.
        assert_eq!(g.event("ui_guide", 1.0, t0), Step::Acquire);
        assert_eq!(g.event("ui_accept", 1.0, t0), Step::Key(Key::Quick));
        assert_eq!(g.event("ui_accept", 0.0, t0 + Duration::from_millis(10)), Step::Ignore);
        assert_eq!(g.event("ui_accept", 1.0, t0 + Duration::from_millis(15)), Step::Ignore);
        assert_eq!(g.event("ui_action", 1.0, t0 + Duration::from_millis(20)), Step::Ignore);
        g.mapped();
        assert_eq!(g.event("ui_action", 0.0, t0 + Duration::from_millis(25)), Step::Ignore);
        assert_eq!(g.event("ui_accept", 0.0, t0 + Duration::from_millis(30)), Step::Ignore);
        assert_eq!(g.event("ui_guide", 0.0, t0 + Duration::from_millis(35)), Step::Ignore);

        // 2. Back microswitch bounce (< 80ms) never double-triggers, and pressing Back stops held D-pad repeat.
        let t_nav = t0 + Duration::from_millis(50);
        assert_eq!(g.event("ui_down", 1.0, t_nav), Step::Key(Key::Down));
        g.ack();
        assert_eq!(g.event("ui_back", 1.0, t_nav + Duration::from_millis(10)), Step::Key(Key::East));
        g.ack();
        // Repeat for held Down was cancelled by Back press.
        assert_eq!(g.due(t_nav + Duration::from_millis(500)), Step::Ignore);
        assert_eq!(g.event("ui_down", 0.0, t_nav + Duration::from_millis(15)), Step::Ignore);
        assert_eq!(g.event("ui_back", 0.0, t_nav + Duration::from_millis(20)), Step::Ignore);
        // Rapid bounce 25ms after first Back is suppressed.
        assert_eq!(g.event("ui_back", 1.0, t_nav + Duration::from_millis(35)), Step::Ignore);
        assert_eq!(g.event("ui_back", 0.0, t_nav + Duration::from_millis(40)), Step::Ignore);
        // Intentional Back at >= BACK_BOUNCE_GUARD succeeds.
        let t_back2 = t_nav + Duration::from_millis(10) + BACK_BOUNCE_GUARD;
        assert_eq!(g.event("ui_back", 1.0, t_back2), Step::Key(Key::East));
        assert_eq!(g.closed(t_back2), Step::Ignore);
        assert_eq!(g.event("ui_back", 0.0, t_back2 + Duration::from_millis(5)), Step::Release);
        assert!(!g.is_captured());

        // 3. Rapid Guide+A retry inside CHORD_DEBOUNCE drains cleanly without leaking A to the game.
        let t_bounce = t0 + Duration::from_millis(120);
        assert_eq!(g.event("ui_guide", 1.0, t_bounce), Step::Acquire);
        assert_eq!(g.event("ui_accept", 1.0, t_bounce), Step::Ignore);
        assert!(g.draining());
        assert_eq!(g.event("ui_guide", 0.0, t_bounce + Duration::from_millis(5)), Step::Ignore);
        assert_eq!(g.event("ui_accept", 0.0, t_bounce + Duration::from_millis(10)), Step::Release);
        assert!(!g.is_captured());

        // 4. Guide+X opens OSK once, and a rapid Guide+X bounce drains cleanly without leaking X.
        let t_osk = t0 + CHORD_DEBOUNCE + Duration::from_millis(50);
        assert_eq!(g.event("ui_guide", 1.0, t_osk), Step::Acquire);
        assert_eq!(g.event("ui_action", 1.0, t_osk), Step::Key(Key::Keyboard));
        g.mapped();
        assert_eq!(g.closed(t_osk + Duration::from_millis(10)), Step::Ignore);
        assert_eq!(g.event("ui_guide", 0.0, t_osk + Duration::from_millis(15)), Step::Ignore);
        assert_eq!(g.event("ui_action", 0.0, t_osk + Duration::from_millis(20)), Step::Release);

        let t_osk_bounce = t_osk + Duration::from_millis(60);
        assert_eq!(g.event("ui_guide", 1.0, t_osk_bounce), Step::Acquire);
        assert_eq!(g.event("ui_action", 1.0, t_osk_bounce), Step::Ignore);
        assert!(g.draining());
        assert_eq!(g.event("ui_action", 0.0, t_osk_bounce + Duration::from_millis(5)), Step::Ignore);
        assert_eq!(g.event("ui_guide", 0.0, t_osk_bounce + Duration::from_millis(10)), Step::Release);
        assert_eq!(g.deadline(), None);
    }

    #[test]
    fn abnormal_overlay_exit_immediately_releases_grab_and_blocks_held_chord_releases() {
        use crate::bigpicture::quick_access::chord_bridge::CHORD_DEBOUNCE;
        let mut g = Gate::default();
        let t = Instant::now();

        // Idle force_release is a no-op.
        assert_eq!(g.force_release(), Step::Ignore);

        // Open via Guide+A, then simulate abnormal overlay crash while Guide & A are still held.
        assert_eq!(g.event("ui_guide", 1.0, t), Step::Acquire);
        assert_eq!(g.event("ui_accept", 1.0, t), Step::Key(Key::Quick));
        assert!(g.is_captured());
        assert_eq!(g.force_release(), Step::Release);
        assert!(!g.is_captured());
        assert!(!g.draining());
        assert_eq!(g.held_mask(), 0);
        assert_eq!(g.deadline(), None);

        // Releasing the still-held Guide and A after fault never triggers a Guide tap or leaks.
        assert_eq!(g.event("ui_guide", 0.0, t + Duration::from_millis(10)), Step::Ignore);
        assert_eq!(g.event("ui_accept", 0.0, t + Duration::from_millis(15)), Step::Ignore);
        assert!(!g.is_captured());

        // After debounce, a fresh Guide tap works cleanly again.
        let t_next = t + CHORD_DEBOUNCE + Duration::from_millis(10);
        assert_eq!(g.event("ui_guide", 1.0, t_next), Step::Acquire);
        assert_eq!(g.event("ui_guide", 0.0, t_next + Duration::from_millis(5)), Step::Ignore);
        assert_eq!(
            g.due(t_next + Duration::from_millis(5) + GUIDE_CHORD_WINDOW),
            Step::Key(Key::Guide)
        );
        g.mapped();
        assert_eq!(g.closed(t_next + Duration::from_millis(10)), Step::Release);
    }

    #[test]
    fn multi_controller_deduplicates_inputplumber_deck_and_xb360_targets() {
        let mut router = MultiPadRouter::default();
        let t = Instant::now();
        let composite = canonical_physical_id(Some("/org/shadowblip/InputPlumber/CompositeDevice0"), "ev0");

        // Built-in Odin 3 pad exposes deck-uhid and xb360 from the same CompositeDevice0.
        assert!(router.connect(PadStream {
            stream_id: "ip:CompositeDevice0:deck-uhid".into(),
            physical_id: composite.clone(),
            target_kind: "deck-uhid".into(),
            builtin: true,
        }));
        assert!(router.connect(PadStream {
            stream_id: "ip:CompositeDevice0:xb360".into(),
            physical_id: composite.clone(),
            target_kind: "xb360".into(),
            builtin: true,
        }));
        // Duplicate connect of the same stream is idempotent.
        assert!(!router.connect(PadStream {
            stream_id: "ip:CompositeDevice0:xb360".into(),
            physical_id: composite.clone(),
            target_kind: "xb360".into(),
            builtin: true,
        }));

        assert_eq!(router.ordered_pads(), vec![composite.as_str()]);
        assert_eq!(router.active_stream(&composite), Some("ip:CompositeDevice0:deck-uhid"));

        // Pressing Guide+A on both mirrored streams yields exactly ONE Acquire and ONE Key::Quick.
        assert_eq!(router.event("ip:CompositeDevice0:deck-uhid", "ui_guide", 1.0, t), Step::Acquire);
        assert_eq!(router.event("ip:CompositeDevice0:xb360", "ui_guide", 1.0, t), Step::Ignore);
        assert_eq!(router.event("ip:CompositeDevice0:deck-uhid", "ui_accept", 1.0, t), Step::Key(Key::Quick));
        assert_eq!(router.event("ip:CompositeDevice0:xb360", "ui_accept", 1.0, t), Step::Ignore);
        router.gate_mut().mapped();
        assert_eq!(router.event("ip:CompositeDevice0:deck-uhid", "ui_accept", 0.0, t), Step::Ignore);
        assert_eq!(router.event("ip:CompositeDevice0:xb360", "ui_accept", 0.0, t), Step::Ignore);
        assert_eq!(router.event("ip:CompositeDevice0:deck-uhid", "ui_guide", 0.0, t), Step::Ignore);
        assert_eq!(router.event("ip:CompositeDevice0:xb360", "ui_guide", 0.0, t), Step::Ignore);

        // D-pad Down duplicated across deck-uhid + xb360 produces only ONE Down press.
        assert_eq!(router.event("ip:CompositeDevice0:deck-uhid", "ui_down", 1.0, t), Step::Key(Key::Down));
        assert_eq!(router.event("ip:CompositeDevice0:xb360", "ui_down", 1.0, t), Step::Ignore);
        router.gate_mut().ack();

        // If deck-uhid disconnects while Down is held, held state clears (zero stuck keys)
        // and xb360 seamlessly takes over without changing controller order.
        assert_eq!(router.disconnect("ip:CompositeDevice0:deck-uhid"), Step::Ignore);
        assert_eq!(router.ordered_pads(), vec![composite.as_str()]);
        assert_eq!(router.active_stream(&composite), Some("ip:CompositeDevice0:xb360"));
        assert_eq!(router.pad_held_mask(&composite), 0);
        assert_eq!(router.gate().held_mask(), 0);
        assert_eq!(router.gate().deadline(), None);

        // Now xb360 drives Back and closes cleanly.
        assert_eq!(router.event("ip:CompositeDevice0:xb360", "ui_back", 1.0, t), Step::Key(Key::East));
        assert_eq!(router.gate_mut().closed(t), Step::Ignore);
        assert_eq!(router.event("ip:CompositeDevice0:xb360", "ui_back", 0.0, t), Step::Release);

        // Reattaching deck-uhid while idle promotes it back to primary with no duplicate slot.
        assert!(router.connect(PadStream {
            stream_id: "ip:CompositeDevice0:deck-uhid".into(),
            physical_id: composite.clone(),
            target_kind: "deck-uhid".into(),
            builtin: true,
        }));
        assert_eq!(router.ordered_pads(), vec![composite.as_str()]);
        assert_eq!(router.active_stream(&composite), Some("ip:CompositeDevice0:deck-uhid"));
    }

    #[test]
    fn multi_controller_hotplug_disconnect_reconnect_clears_stuck_keys_and_preserves_order() {
        let mut router = MultiPadRouter::default();
        let t = Instant::now();
        let odin = canonical_physical_id(Some("CompositeDevice0"), "builtin");
        let usb = canonical_physical_id(None, "usb-1-2.1");
        let bt = canonical_physical_id(None, "bt-aa:bb:cc:dd:ee:ff");

        assert!(router.connect(PadStream {
            stream_id: "odin-deck".into(),
            physical_id: odin.clone(),
            target_kind: "deck-uhid".into(),
            builtin: true,
        }));
        assert!(router.connect(PadStream {
            stream_id: "usb-ds5".into(),
            physical_id: usb.clone(),
            target_kind: "ds5".into(),
            builtin: false,
        }));
        assert!(router.connect(PadStream {
            stream_id: "bt-switch".into(),
            physical_id: bt.clone(),
            target_kind: "switch-pro".into(),
            builtin: false,
        }));
        assert_eq!(router.ordered_pads(), vec![odin.as_str(), usb.as_str(), bt.as_str()]);

        // Open overlay from Odin pad, then hold Down on USB pad and yank USB mid-hold.
        assert_eq!(router.event("odin-deck", "ui_guide", 1.0, t), Step::Acquire);
        assert_eq!(router.event("odin-deck", "ui_guide", 0.0, t), Step::Ignore);
        assert_eq!(router.gate_mut().due(t + GUIDE_CHORD_WINDOW), Step::Key(Key::Guide));
        router.gate_mut().mapped();
        assert_eq!(router.event("usb-ds5", "ui_down", 1.0, t), Step::Key(Key::Down));
        router.gate_mut().ack();
        assert_ne!(router.gate().deadline(), None);

        assert_eq!(router.disconnect("usb-ds5"), Step::Ignore);
        assert_eq!(router.ordered_pads(), vec![odin.as_str(), bt.as_str()]);
        assert_eq!(router.total_held_mask(), 0);
        assert_eq!(router.gate().held_mask(), 0);
        assert_eq!(router.gate().deadline(), None);

        // Close overlay while BT pad holds Back; unplugging BT immediately releases grab to game!
        assert_eq!(router.event("bt-switch", "ui_back", 1.0, t), Step::Key(Key::East));
        assert_eq!(router.gate_mut().closed(t), Step::Ignore);
        assert!(router.gate().draining());
        assert_eq!(router.disconnect("bt-switch"), Step::Release);
        assert!(!router.gate().is_captured());
        assert_eq!(router.ordered_pads(), vec![odin.as_str()]);

        // Reconnect USB, hold Guide on USB (transient capture before tap), and unplug USB:
        // must release grab immediately WITHOUT emitting a spurious Key::Guide tap!
        assert!(router.connect(PadStream {
            stream_id: "usb-ds5".into(),
            physical_id: usb.clone(),
            target_kind: "ds5".into(),
            builtin: false,
        }));
        assert_eq!(router.ordered_pads(), vec![odin.as_str(), usb.as_str()]);
        let t2 = t + Duration::from_millis(250);
        assert_eq!(router.event("usb-ds5", "ui_guide", 1.0, t2), Step::Acquire);
        assert_eq!(router.disconnect("usb-ds5"), Step::Release);
        assert!(!router.gate().is_captured());
        assert_eq!(router.total_held_mask(), 0);

        // Reconnect USB, then unplug and reconnect Odin 3 built-in pad:
        // built-in pad cleanly returns to slot 0 while USB remains intact.
        assert!(router.connect(PadStream {
            stream_id: "usb-ds5".into(),
            physical_id: usb.clone(),
            target_kind: "ds5".into(),
            builtin: false,
        }));
        assert_eq!(router.disconnect("odin-deck"), Step::Ignore);
        assert_eq!(router.ordered_pads(), vec![usb.as_str()]);
        assert!(router.connect(PadStream {
            stream_id: "odin-deck".into(),
            physical_id: odin.clone(),
            target_kind: "deck-uhid".into(),
            builtin: true,
        }));
        assert_eq!(router.ordered_pads(), vec![odin.as_str(), usb.as_str()]);
    }

    #[test]
    fn guide_a_and_guide_x_pre_map_repress_and_drain_timeout_never_duplicate_or_trap_focus() {
        use crate::bigpicture::quick_access::chord_bridge::CHORD_DEBOUNCE;

        for (partner_action, expected_key) in [("ui_accept", Key::Quick), ("ui_action", Key::Keyboard)] {
            let mut g = Gate::default();
            let t0 = Instant::now();

            // 1. Open via Guide+A / Guide+X, release both before map, then repress chord
            //    past CHORD_DEBOUNCE while still unmapped: must stay ignored AND refresh debounce.
            assert_eq!(g.event("ui_guide", 1.0, t0), Step::Acquire);
            assert_eq!(g.event(partner_action, 1.0, t0), Step::Key(expected_key));
            assert_eq!(g.event("ui_guide", 0.0, t0 + Duration::from_millis(10)), Step::Ignore);
            assert_eq!(g.event(partner_action, 0.0, t0 + Duration::from_millis(15)), Step::Ignore);

            let t_premap = t0 + CHORD_DEBOUNCE + Duration::from_millis(10);
            assert_eq!(g.event("ui_guide", 1.0, t_premap), Step::Ignore);
            assert_eq!(g.event(partner_action, 1.0, t_premap), Step::Ignore);
            assert_eq!(g.event(partner_action, 0.0, t_premap + Duration::from_millis(5)), Step::Ignore);
            assert_eq!(g.event("ui_guide", 0.0, t_premap + Duration::from_millis(10)), Step::Ignore);

            // 2. Immediately after mapped(), a trailing bounce within CHORD_DEBOUNCE of t_premap
            //    must NOT close the freshly mapped overlay.
            g.mapped();
            let t_postmap_bounce = t_premap + Duration::from_millis(40);
            assert_eq!(g.event("ui_guide", 1.0, t_postmap_bounce), Step::Ignore);
            assert_eq!(g.event(partner_action, 1.0, t_postmap_bounce), Step::Ignore);
            assert_eq!(g.event("ui_guide", 0.0, t_postmap_bounce + Duration::from_millis(5)), Step::Ignore);
            assert_eq!(g.event(partner_action, 0.0, t_postmap_bounce + Duration::from_millis(10)), Step::Ignore);

            // 3. Intentional chord after CHORD_DEBOUNCE closes menu and drains held keys cleanly
            //    back to game focus (Step::Release).
            let t_close = t_premap + CHORD_DEBOUNCE;
            assert_eq!(g.event("ui_guide", 1.0, t_close), Step::Ignore);
            assert_eq!(g.event(partner_action, 1.0, t_close), Step::Key(expected_key));
            assert_eq!(g.closed(t_close), Step::Ignore);
            assert!(g.draining());
            // If key-up events are lost, RELEASE_DRAIN_LIMIT forces release AND blocks still-held keys
            // so their delayed release never re-triggers or leaks.
            assert_eq!(g.due(t_close + RELEASE_DRAIN_LIMIT), Step::Release);
            assert!(!g.is_captured());
            assert!(!g.draining());
            assert_eq!(g.event("ui_guide", 0.0, t_close + RELEASE_DRAIN_LIMIT + Duration::from_millis(10)), Step::Ignore);
            assert_eq!(g.event(partner_action, 0.0, t_close + RELEASE_DRAIN_LIMIT + Duration::from_millis(15)), Step::Ignore);
            assert!(!g.is_captured());
            assert_eq!(g.deadline(), None);
        }
    }

    #[test]
    fn guide_x_triggers_osk_for_ui_action_ui_context_and_ui_osk_without_opening_guide_menu() {
        for chord_action in ["ui_action", "ui_context", "ui_osk"] {
            let mut g = Gate::default();
            let t = Instant::now();
            // Idle press before Guide never acquires capture.
            assert_eq!(g.event(chord_action, 1.0, t), Step::Ignore);
            assert!(!g.is_captured());

            // Guide + X opens OSK (Key::Keyboard), and releasing Guide never falls back to Key::Guide.
            assert_eq!(g.event("ui_guide", 1.0, t), Step::Acquire);
            assert_eq!(g.event(chord_action, 1.0, t), Step::Key(Key::Keyboard));
            g.mapped();
            assert_eq!(g.event(chord_action, 0.0, t), Step::Ignore);
            assert_eq!(g.event("ui_guide", 0.0, t), Step::Ignore);
            assert_eq!(g.closed(t), Step::Release);
            assert!(!g.is_captured());
        }
    }

    #[test]
    fn wave1a_verified_osk_precedes_guide_and_never_emits_a_menu_tap() {
        let now = Instant::now();
        let mut gate = Gate::default();
        assert_eq!(gate.event("ui_osk", 1.0, now), Step::Ignore);
        assert_eq!(gate.profile_event("ui_osk", 1.0, now), Step::Acquire);
        assert_eq!(gate.captured_keyboard(now), Some(Key::Keyboard));
        assert_eq!(gate.captured_keyboard(now), None);
        assert_eq!(gate.profile_event("ui_osk", 1.0, now), Step::Ignore);
        gate.mapped();
        assert_eq!(gate.profile_event("ui_guide", 1.0, now), Step::Ignore);
        assert_eq!(gate.profile_event("ui_osk", 0.0, now), Step::Ignore);
        assert_eq!(gate.profile_event("ui_guide", 0.0, now), Step::Ignore);
        assert_eq!(gate.due(now + GUIDE_CHORD_WINDOW), Step::Ignore);
        assert_eq!(gate.closed(now), Step::Release);
    }

    #[test]
    fn simultaneous_guide_x_late_chord_partner_wins_over_plain_menu() {
        // G10.04: Guide+X pressed together, X lost to the game before capture
        // took effect, profile emits ui_osk / late ui_action just after Guide
        // release. The chord partner inside the window must open the OSK and
        // the plain Guide menu must never fire.
        for late in ["ui_osk", "ui_action", "ui_context"] {
            let mut g = Gate::default();
            let t = Instant::now();
            assert_eq!(g.event("ui_guide", 1.0, t), Step::Acquire);
            let release = t + Duration::from_millis(60);
            assert_eq!(g.event("ui_guide", 0.0, release), Step::Ignore);
            assert_eq!(g.deadline(), Some(release + GUIDE_CHORD_WINDOW));
            assert_eq!(
                g.event(late, 1.0, release + Duration::from_millis(40)),
                Step::Key(Key::Keyboard)
            );
            // Window expiry after the chord won emits nothing.
            assert_eq!(g.due(release + GUIDE_CHORD_WINDOW), Step::Ignore);
            g.mapped();
            assert_eq!(g.event(late, 0.0, release + Duration::from_millis(80)), Step::Ignore);
            assert_eq!(g.closed(release + Duration::from_millis(90)), Step::Release);
        }
        // No late partner: plain menu opens once the window expires.
        let mut g = Gate::default();
        let t = Instant::now();
        assert_eq!(g.event("ui_guide", 1.0, t), Step::Acquire);
        let release = t + Duration::from_millis(60);
        assert_eq!(g.event("ui_guide", 0.0, release), Step::Ignore);
        assert_eq!(g.due(release + Duration::from_millis(119)), Step::Ignore);
        assert_eq!(g.due(release + GUIDE_CHORD_WINDOW), Step::Key(Key::Guide));
    }

    #[test]
    fn late_keyboard_aliases_observe_guide_deadline_independent_of_poll_order() {
        for alias in ["ui_context", "ui_action", "ui_osk"] {
            for offset in [119, 120, 121] {
                for timer_first in [false, true] {
                    let mut g = Gate::default();
                    let press = Instant::now();
                    let release = press + Duration::from_millis(60);
                    let at = release + Duration::from_millis(offset);
                    assert_eq!(g.event("ui_guide", 1.0, press), Step::Acquire);
                    assert_eq!(g.event("ui_guide", 0.0, release), Step::Ignore);

                    let (timer_step, button_step) = if timer_first {
                        let timer = g.due(at);
                        (timer, g.event(alias, 1.0, at))
                    } else {
                        let button = g.event(alias, 1.0, at);
                        (g.due(at), button)
                    };
                    let expected = if offset < 120 {
                        (Step::Ignore, Step::Key(Key::Keyboard))
                    } else {
                        (Step::Key(Key::Guide), Step::Ignore)
                    };
                    assert_eq!((timer_step, button_step), expected, "{alias} {offset} {timer_first}");
                    assert_eq!(g.event(alias, 1.0, at), Step::Ignore);
                    assert_eq!(g.event(alias, 0.0, at), Step::Ignore);
                    assert_eq!(g.due(at.max(release + GUIDE_CHORD_WINDOW)), Step::Ignore);
                }
            }
        }
    }

    #[test]
    fn host_acquire_discards_a_previous_guide_tap_before_mapping() {
        let mut g = Gate::default();
        let t = Instant::now();
        assert_eq!(g.event("ui_guide", 1.0, t), Step::Acquire);
        let release = t + Duration::from_millis(60);
        assert_eq!(g.event("ui_guide", 0.0, release), Step::Ignore);
        let old_deadline = release + GUIDE_CHORD_WINDOW;
        assert_eq!(g.deadline(), Some(old_deadline));

        let host = release + Duration::from_millis(10);
        assert_eq!(g.acquire(host), Step::Ignore);
        g.mapped();

        assert_eq!(g.due(old_deadline), Step::Ignore);
        assert_eq!(g.deadline(), None);
        assert_eq!(g.event("ui_action", 1.0, old_deadline), Step::Key(Key::West));
    }

    #[test]
    fn guide_hold_past_transport_grace_opens_menu_immediately_on_release() {
        // A long Guide held for the hold threshold plus the transport
        // allowance has already exhausted the chord grace at release.
        let mut g = Gate::default();
        let t = Instant::now();
        assert_eq!(g.event("ui_guide", 1.0, t), Step::Acquire);
        assert_eq!(
            g.event("ui_guide", 0.0, t + GUIDE_CHORD_HOLD + GUIDE_CHORD_WINDOW),
            Step::Key(Key::Guide)
        );
        assert!(g.pending_guide.is_none());
    }

    #[test]
    fn hold_boundary_partners_win_in_both_delivery_orders_without_a_plain_menu() {
        for ms in [299, 300, 301] {
            for (partner, expected) in [("ui_action", Key::Keyboard), ("ui_accept", Key::Quick)] {
                for guide_up_first in [false, true] {
                    let t = Instant::now();
                    let edge = t + Duration::from_millis(ms);
                    let mut gate = Gate::default();
                    assert_eq!(gate.profile_event_with_target_chords("ui_guide", 1., t, None), Step::Acquire);
                    assert_eq!(gate.captured_chord(t), Step::Ignore);
                    if guide_up_first {
                        assert_eq!(gate.profile_event("ui_guide", 0., edge), Step::Ignore);
                    }
                    assert_eq!(gate.profile_event(partner, 1., edge), Step::Key(expected));
                    if !guide_up_first {
                        assert_eq!(gate.profile_event("ui_guide", 0., edge), Step::Ignore);
                    }
                    assert_eq!(gate.profile_event(partner, 1., edge), Step::Ignore);
                    assert_eq!(gate.due(edge + GUIDE_CHORD_WINDOW), Step::Ignore);
                    assert_eq!(gate.closed(edge + GUIDE_CHORD_WINDOW), Step::Ignore);
                    assert_eq!(gate.profile_event(partner, 0., edge + GUIDE_CHORD_WINDOW), Step::Release);
                }
            }
        }
    }

    #[test]
    fn raw_target_and_ack_racing_a_boundary_release_do_not_lose_the_shortcut() {
        let t = Instant::now();
        for x in [false, true] {
            for ack_first in [false, true] {
                let mut g = Gate::default();
                let edge = t + GUIDE_CHORD_HOLD;
                assert_eq!(g.profile_event_with_target_chords("ui_guide", 1., t, None), Step::Acquire);
                if ack_first { assert_eq!(g.captured_chord(t), Step::Ignore); }
                assert_eq!(g.profile_event("ui_guide", 0., edge), Step::Ignore);
                let shadow = |g: &mut Gate, down| if x {
                    g.target_x_shadow(down, edge)
                } else {
                    g.target_south_shadow(down, edge)
                };
                let expected = Step::Key(if x { Key::Keyboard } else { Key::Quick });
                assert_eq!(shadow(&mut g, true), if ack_first { expected } else { Step::Ignore });
                if !ack_first { assert_eq!(g.captured_chord(edge), expected); }
                assert_eq!(g.profile_event(if x { "ui_action" } else { "ui_accept" }, 1., edge), Step::Ignore);
                assert_eq!(g.due(edge + GUIDE_CHORD_WINDOW), Step::Ignore);
            }
        }
    }

    #[test]
    fn invalidation_discards_pending_chords_and_never_borrows_a_held_target() {
        for (x, expected) in [(true, Key::Keyboard), (false, Key::Quick)] {
            let t = Instant::now();
            let levels = (x, !x, false);
            let shadow = |g: &mut Gate, down, at| if x {
                g.target_x_shadow(down, at)
            } else {
                g.target_south_shadow(down, at)
            };
            let mut g = Gate::default();
            assert_eq!(g.profile_event_with_target_chords("ui_guide", 1., t, None), Step::Acquire);
            assert_eq!(shadow(&mut g, true, t), Step::Ignore);
            g.invalidate();
            assert_eq!(g.captured_chord(t), Step::Ignore);
            assert_eq!(g.due(t + GUIDE_CHORD_HOLD), Step::Ignore);
            assert_eq!(g.profile_event("ui_guide", 0., t + GUIDE_CHORD_HOLD), Step::Ignore);
            let wake = t + Duration::from_secs(1);
            assert_eq!(g.profile_event_with_target_chords("ui_guide", 1., wake, Some(levels)), Step::Acquire);
            assert_eq!(g.captured_chord(wake), Step::Ignore);
            assert_eq!(shadow(&mut g, true, wake), Step::Ignore);
            assert_eq!(shadow(&mut g, false, wake), Step::Ignore);
            assert_eq!(shadow(&mut g, true, wake), Step::Key(expected));
            assert_eq!(g.profile_event("ui_guide", 0., wake + GUIDE_CHORD_HOLD), Step::Ignore);
        }
    }

    #[test]
    fn interrupted_guide_chord_cancels_cleanly_and_restores_ungrabbed_state() {
        let mut g = Gate::default();
        let t0 = Instant::now();

        // Guide held -> acquires capture, then user interrupts with Back (ui_back) before opening.
        assert_eq!(g.event("ui_guide", 1.0, t0), Step::Acquire);
        assert!(g.is_captured());
        assert_eq!(g.event("ui_back", 1.0, t0 + Duration::from_millis(20)), Step::Ignore);
        assert!(g.draining());

        // Releasing Guide and Back must NOT open a menu and must release grab cleanly.
        assert_eq!(g.event("ui_guide", 0.0, t0 + Duration::from_millis(40)), Step::Ignore);
        assert_eq!(g.event("ui_back", 0.0, t0 + Duration::from_millis(60)), Step::Release);
        assert!(!g.is_captured());
        assert!(!g.draining());
        assert_eq!(g.deadline(), None);

        // Next Guide tap works normally after recovery.
        let t1 = t0 + Duration::from_millis(400);
        assert_eq!(g.event("ui_guide", 1.0, t1), Step::Acquire);
        assert_eq!(g.event("ui_guide", 0.0, t1 + Duration::from_millis(20)), Step::Ignore);
        assert_eq!(
            g.due(t1 + Duration::from_millis(20) + GUIDE_CHORD_WINDOW),
            Step::Key(Key::Guide)
        );
        assert_eq!(g.closed(t1 + Duration::from_millis(30)), Step::Release);
        assert!(!g.is_captured());
    }

    #[test]
    fn abnormal_menu_crash_invalidate_releases_held_chord_without_stuck_grab() {
        let mut g = Gate::default();
        let t0 = Instant::now();

        // Menu opens and maps, user holds Down + Guide when the menu process crashes.
        assert_eq!(g.event("ui_guide", 1.0, t0), Step::Acquire);
        assert_eq!(g.event("ui_guide", 0.0, t0 + Duration::from_millis(10)), Step::Ignore);
        assert_eq!(
            g.due(t0 + Duration::from_millis(10) + GUIDE_CHORD_WINDOW),
            Step::Key(Key::Guide)
        );
        g.mapped();
        assert_eq!(g.event("ui_down", 1.0, t0 + Duration::from_millis(20)), Step::Key(Key::Down));
        assert_eq!(g.event("ui_guide", 1.0, t0 + Duration::from_millis(30)), Step::Ignore);

        // Crash recovery invalidates the gate immediately (blocking held keys).
        g.invalidate();
        assert!(!g.is_captured());
        assert!(!g.draining());
        assert_eq!(g.deadline(), None);

        // Delayed releases of previously held keys must be ignored and never re-acquire grab.
        assert_eq!(g.event("ui_guide", 0.0, t0 + Duration::from_millis(50)), Step::Ignore);
        assert_eq!(g.event("ui_down", 0.0, t0 + Duration::from_millis(60)), Step::Ignore);
        assert!(!g.is_captured());
        assert_eq!(g.held_mask(), 0);
    }

    #[test]
    fn guide_rb_triggers_screenshot_and_drains_immediately_without_opening_menu() {
        use crate::bigpicture::quick_access::chord_bridge::CHORD_DEBOUNCE;
        let t0 = Instant::now();

        for (first, last) in [("ui_r1", "ui_guide"), ("ui_guide", "ui_r1")] {
            let mut g = Gate::default();
            // Idle RB never acquires capture.
            assert_eq!(g.event("ui_r1", 1.0, t0), Step::Ignore);
            assert!(!g.is_captured());

            // Guide + RB emits Key::Screenshot and enters draining immediately.
            assert_eq!(g.event("ui_guide", 1.0, t0), Step::Acquire);
            assert_eq!(g.event("ui_r1", 1.0, t0 + Duration::from_millis(5)), Step::Key(Key::Screenshot));
            assert!(g.draining());
            // A subsequent closed() from UI is an idempotent no-op while draining.
            assert_eq!(g.closed(t0 + Duration::from_millis(6)), Step::Ignore);
            // Releasing both keys in either order immediately restores InterceptMode = 0.
            assert_eq!(g.event(first, 0.0, t0 + Duration::from_millis(15)), Step::Ignore);
            assert_eq!(g.event(last, 0.0, t0 + Duration::from_millis(25)), Step::Release);
            assert!(!g.is_captured());
            assert!(!g.draining());
            assert_eq!(g.deadline(), None);

            // Rapid bounce inside CHORD_DEBOUNCE drains cleanly without a second screenshot.
            let t_bounce = t0 + Duration::from_millis(60);
            assert_eq!(g.event("ui_guide", 1.0, t_bounce), Step::Acquire);
            assert_eq!(g.event("ui_r1", 1.0, t_bounce + Duration::from_millis(5)), Step::Ignore);
            assert!(g.draining());
            assert_eq!(g.event(first, 0.0, t_bounce + Duration::from_millis(10)), Step::Ignore);
            assert_eq!(g.event(last, 0.0, t_bounce + Duration::from_millis(15)), Step::Release);
            assert!(!g.is_captured());

            // After CHORD_DEBOUNCE, Guide+RB works again cleanly.
            let t_next = t0 + CHORD_DEBOUNCE + Duration::from_millis(10);
            assert_eq!(g.event("ui_guide", 1.0, t_next), Step::Acquire);
            assert_eq!(g.event("ui_r1", 1.0, t_next + Duration::from_millis(5)), Step::Key(Key::Screenshot));
            assert_eq!(g.event("ui_r1", 0.0, t_next + Duration::from_millis(10)), Step::Ignore);
            assert_eq!(g.event("ui_guide", 0.0, t_next + Duration::from_millis(15)), Step::Release);
        }

        // Guide+RB while a drawer is already open emits Key::Screenshot without closing/draining the drawer.
        let mut g = Gate::default();
        open(&mut g, t0);
        let t_guide_down = t0 + Duration::from_millis(20);
        assert_eq!(g.event("ui_guide", 1.0, t_guide_down), Step::Ignore);
        assert_eq!(g.event("ui_r1", 1.0, t0 + Duration::from_millis(25)), Step::Key(Key::Screenshot));
        assert!(!g.draining());
        g.ack();
        // While Guide remains held, the 3s Guide emergency-release escape deadline stays armed.
        assert_eq!(g.deadline(), Some(t_guide_down + Duration::from_secs(3)));
        assert_eq!(g.event("ui_r1", 0.0, t0 + Duration::from_millis(30)), Step::Ignore);
        assert_eq!(g.event("ui_guide", 0.0, t0 + Duration::from_millis(35)), Step::Ignore);
        assert_eq!(g.deadline(), None);
        // Drawer stays interactive afterwards.
        assert_eq!(g.event("ui_r1", 1.0, t0 + Duration::from_millis(40)), Step::Key(Key::R1));
    }

    #[test]
    fn guide_rb_screenshot_drain_timeout_and_open_drawer_edge_cases() {
        use crate::bigpicture::quick_access::chord_bridge::CHORD_DEBOUNCE;
        let t0 = Instant::now();

        // 1. Idle Guide+RB with lost key-up events: stale ack/mapped must not cancel drain,
        //    and RELEASE_DRAIN_LIMIT forces Step::Release while blocking still-held Guide+RB.
        let mut g = Gate::default();
        assert_eq!(g.event("ui_guide", 1.0, t0), Step::Acquire);
        let t_rb = t0 + Duration::from_millis(5);
        assert_eq!(g.event("ui_r1", 1.0, t_rb), Step::Key(Key::Screenshot));
        assert!(g.draining());
        assert_eq!(g.deadline(), Some(t_rb + RELEASE_DRAIN_LIMIT));
        g.ack();
        g.mapped();
        assert!(g.draining());
        assert_eq!(g.deadline(), Some(t_rb + RELEASE_DRAIN_LIMIT));
        assert_eq!(g.due(t_rb + RELEASE_DRAIN_LIMIT - Duration::from_millis(1)), Step::Ignore);
        assert_eq!(g.due(t_rb + RELEASE_DRAIN_LIMIT), Step::Release);
        assert!(!g.is_captured());
        assert!(!g.draining());
        assert_eq!(g.deadline(), None);

        // Late releases and any extra RB tap while Guide is still blocked must be ignored.
        assert_eq!(g.event("ui_r1", 0.0, t_rb + RELEASE_DRAIN_LIMIT + Duration::from_millis(10)), Step::Ignore);
        assert_eq!(g.event("ui_r1", 1.0, t_rb + RELEASE_DRAIN_LIMIT + Duration::from_millis(15)), Step::Ignore);
        assert_eq!(g.event("ui_r1", 0.0, t_rb + RELEASE_DRAIN_LIMIT + Duration::from_millis(20)), Step::Ignore);
        assert_eq!(g.event("ui_guide", 0.0, t_rb + RELEASE_DRAIN_LIMIT + Duration::from_millis(25)), Step::Ignore);
        assert!(!g.is_captured());

        // 2. While a drawer is open, Guide+RB inside CHORD_DEBOUNCE is ignored without draining,
        //    and repressing RB during the same Guide hold never fires a second screenshot,
        //    while keeping the 3s Guide emergency release armed.
        let mut g2 = Gate::default();
        open(&mut g2, t0);
        let t_g1 = t0 + Duration::from_millis(10);
        assert_eq!(g2.event("ui_guide", 1.0, t_g1), Step::Ignore);
        assert_eq!(g2.event("ui_r1", 1.0, t0 + Duration::from_millis(15)), Step::Key(Key::Screenshot));
        g2.ack();
        // Re-pressing RB during the same Guide hold is ignored even past CHORD_DEBOUNCE.
        assert_eq!(g2.event("ui_r1", 0.0, t0 + Duration::from_millis(20)), Step::Ignore);
        assert_eq!(g2.event("ui_r1", 1.0, t0 + CHORD_DEBOUNCE + Duration::from_millis(30)), Step::Ignore);
        assert_eq!(g2.event("ui_r1", 0.0, t0 + CHORD_DEBOUNCE + Duration::from_millis(40)), Step::Ignore);
        assert!(!g2.draining());
        assert!(g2.is_captured());
        // Still holding Guide past 3s triggers emergency Step::Release cleanly.
        assert_eq!(g2.due(t_g1 + Duration::from_secs(3) - Duration::from_millis(1)), Step::Ignore);
        assert_eq!(g2.due(t_g1 + Duration::from_secs(3)), Step::Release);
        assert!(!g2.is_captured());
        assert_eq!(g2.event("ui_guide", 0.0, t_g1 + Duration::from_secs(3) + Duration::from_millis(10)), Step::Ignore);

        // 3. Debounced Guide+RB while a drawer is open stays in the open drawer without draining.
        let mut g3 = Gate::default();
        open(&mut g3, t0);
        assert_eq!(g3.event("ui_guide", 1.0, t0 + Duration::from_millis(10)), Step::Ignore);
        assert_eq!(g3.event("ui_r1", 1.0, t0 + Duration::from_millis(15)), Step::Key(Key::Screenshot));
        g3.ack();
        assert_eq!(g3.event("ui_r1", 0.0, t0 + Duration::from_millis(20)), Step::Ignore);
        assert_eq!(g3.event("ui_guide", 0.0, t0 + Duration::from_millis(25)), Step::Ignore);
        assert_eq!(g3.event("ui_guide", 1.0, t0 + Duration::from_millis(50)), Step::Ignore);
        assert_eq!(g3.event("ui_r1", 1.0, t0 + Duration::from_millis(55)), Step::Ignore);
        assert!(!g3.draining());
        assert!(g3.is_captured());
        assert_eq!(g3.event("ui_r1", 0.0, t0 + Duration::from_millis(60)), Step::Ignore);
        assert_eq!(g3.event("ui_guide", 0.0, t0 + Duration::from_millis(65)), Step::Ignore);
        assert_eq!(g3.deadline(), None);
        assert_eq!(g3.event("ui_r1", 1.0, t0 + Duration::from_millis(70)), Step::Key(Key::R1));
    }

    #[test]
    fn emergency_3s_guide_escape_boundary_and_multi_button_recovery() {
        let mut g = Gate::default();
        let t0 = Instant::now();

        // Open drawer, hold Down (arming repeat), then hold Guide for 3s emergency release.
        open(&mut g, t0);
        assert_eq!(g.event("ui_down", 1.0, t0 + Duration::from_millis(10)), Step::Key(Key::Down));
        g.ack();
        let t_hold = t0 + Duration::from_millis(20);
        assert_eq!(g.event("ui_guide", 1.0, t_hold), Step::Ignore);
        // Pressing Guide cancels D-pad repeat; only the 3s escape deadline remains.
        assert_eq!(g.deadline(), Some(t_hold + Duration::from_secs(3)));
        assert_eq!(g.due(t_hold + Duration::from_millis(2999)), Step::Ignore);
        assert!(g.is_captured());
        assert_eq!(g.due(t_hold + Duration::from_secs(3)), Step::Release);
        assert!(!g.is_captured());
        assert!(!g.draining());
        assert_eq!(g.held_mask(), 0);
        assert_eq!(g.deadline(), None);

        // Any face/R1 button pressed while Guide is still blocked is absorbed, and releasing
        // Down + Guide never triggers a stale tap or re-acquires capture.
        let t_after = t_hold + Duration::from_secs(3) + Duration::from_millis(10);
        assert_eq!(g.event("ui_accept", 1.0, t_after), Step::Ignore);
        assert_eq!(g.event("ui_accept", 0.0, t_after + Duration::from_millis(5)), Step::Ignore);
        assert_eq!(g.event("ui_down", 0.0, t_after + Duration::from_millis(10)), Step::Ignore);
        assert_eq!(g.event("ui_guide", 0.0, t_after + Duration::from_millis(15)), Step::Ignore);
        assert!(!g.is_captured());

        // Subsequent Guide+RB screenshot works cleanly right after recovery.
        let t_next = t_after + Duration::from_millis(250);
        assert_eq!(g.event("ui_guide", 1.0, t_next), Step::Acquire);
        assert_eq!(g.event("ui_r1", 1.0, t_next + Duration::from_millis(5)), Step::Key(Key::Screenshot));
        assert!(g.draining());
        assert_eq!(g.event("ui_r1", 0.0, t_next + Duration::from_millis(10)), Step::Ignore);
        assert_eq!(g.event("ui_guide", 0.0, t_next + Duration::from_millis(15)), Step::Release);
        assert!(!g.is_captured());
        assert_eq!(g.deadline(), None);
    }

    #[test]
    fn programmatic_acquire_enters_capture_routes_keys_and_releases_on_close_or_timeout() {
        let t0 = Instant::now();
        let mut g = Gate::default();

        // 1. Idle -> programmatic acquire enters capture with bounded 4s map timeout.
        assert_eq!(g.acquire(t0), Step::Acquire);
        assert!(g.is_captured());
        assert!(!g.draining());
        assert_eq!(g.deadline(), Some(t0 + Duration::from_secs(4)));

        // Buttons before MAPPED are ignored; duplicate acquire is a NoOp.
        assert_eq!(g.event("ui_down", 1.0, t0 + Duration::from_millis(10)), Step::Ignore);
        assert_eq!(g.event("ui_down", 0.0, t0 + Duration::from_millis(20)), Step::Ignore);
        assert_eq!(g.acquire(t0 + Duration::from_millis(30)), Step::Ignore);

        // Once MAPPED arrives, navigation keys flow and RETIRE/CLOSED releases immediately when idle.
        g.mapped();
        assert_eq!(g.deadline(), None);
        assert_eq!(g.event("ui_down", 1.0, t0 + Duration::from_millis(40)), Step::Key(Key::Down));
        g.ack();
        assert_eq!(g.event("ui_down", 0.0, t0 + Duration::from_millis(50)), Step::Ignore);
        assert_eq!(g.closed(t0 + Duration::from_millis(60)), Step::Release);
        assert!(!g.is_captured());
        assert_eq!(g.deadline(), None);

        // 2. Programmatic acquire while a previous drawer is draining cancels drain and blocks held Guide.
        let t1 = t0 + Duration::from_secs(1);
        assert_eq!(g.event("ui_guide", 1.0, t1), Step::Acquire);
        assert_eq!(g.closed(t1 + Duration::from_millis(10)), Step::Ignore);
        assert!(g.draining());
        assert_eq!(g.acquire(t1 + Duration::from_millis(20)), Step::Ignore);
        assert!(g.is_captured());
        assert!(!g.draining());
        g.mapped();
        // Releasing the previously held Guide button must not synthesize a Guide tap.
        assert_eq!(g.event("ui_guide", 0.0, t1 + Duration::from_millis(30)), Step::Ignore);
        assert_eq!(g.event("ui_accept", 1.0, t1 + Duration::from_millis(40)), Step::Key(Key::South));
        assert_eq!(g.closed(t1 + Duration::from_millis(50)), Step::Ignore);
        assert!(g.draining());
        assert_eq!(g.event("ui_accept", 0.0, t1 + Duration::from_millis(60)), Step::Release);
        assert!(!g.is_captured());

        // 3. Unmapped programmatic acquire releases cleanly at the 4s deadline.
        let t2 = t1 + Duration::from_secs(1);
        assert_eq!(g.acquire(t2), Step::Acquire);
        assert_eq!(g.due(t2 + Duration::from_secs(4) - Duration::from_millis(1)), Step::Ignore);
        assert_eq!(g.due(t2 + Duration::from_secs(4)), Step::Release);
        assert!(!g.is_captured());
        assert_eq!(g.deadline(), None);
    }

    #[test]
    fn guide_select_save_clip_drains_immediately_debounces_and_preserves_other_chords() {
        let t0 = Instant::now();
        let mut g = Gate::default();

        // 1. Guide + Select emits Key::SaveClip and enters drain immediately without opening a drawer.
        assert_eq!(g.event("ui_guide", 1.0, t0), Step::Acquire);
        assert_eq!(g.event("ui_select", 1.0, t0 + Duration::from_millis(5)), Step::Key(Key::SaveClip));
        assert!(g.draining());
        assert_eq!(g.event("ui_select", 0.0, t0 + Duration::from_millis(10)), Step::Ignore);
        assert_eq!(g.event("ui_guide", 0.0, t0 + Duration::from_millis(15)), Step::Release);
        assert!(!g.is_captured());
        assert_eq!(g.deadline(), None);

        // 2. Rapid repeat within CHORD_DEBOUNCE is suppressed and releases cleanly.
        let t_bounce = t0 + Duration::from_millis(40);
        assert_eq!(g.event("ui_guide", 1.0, t_bounce), Step::Acquire);
        assert_eq!(g.event("ui_select", 1.0, t_bounce + Duration::from_millis(5)), Step::Ignore);
        assert!(g.draining());
        assert_eq!(g.event("ui_select", 0.0, t_bounce + Duration::from_millis(10)), Step::Ignore);
        assert_eq!(g.event("ui_guide", 0.0, t_bounce + Duration::from_millis(15)), Step::Release);
        assert!(!g.is_captured());

        // 3. Guide + North (Y) still triggers OSK (Key::Keyboard) with zero conflict.
        let t_osk = t0 + Duration::from_millis(80);
        assert_eq!(g.event("ui_guide", 1.0, t_osk), Step::Acquire);
        assert_eq!(g.event("ui_context", 1.0, t_osk + Duration::from_millis(5)), Step::Key(Key::Keyboard));
        assert!(!g.draining());
        assert_eq!(g.closed(t_osk + Duration::from_millis(10)), Step::Ignore);
        assert_eq!(g.event("ui_context", 0.0, t_osk + Duration::from_millis(15)), Step::Ignore);
        assert_eq!(g.event("ui_guide", 0.0, t_osk + Duration::from_millis(20)), Step::Release);
        assert!(!g.is_captured());

        // 4. After CHORD_DEBOUNCE elapses, Guide + Select is accepted again.
        let t_ok = t0 + Duration::from_millis(250);
        assert_eq!(g.event("ui_guide", 1.0, t_ok), Step::Acquire);
        assert_eq!(g.event("ui_select", 1.0, t_ok + Duration::from_millis(5)), Step::Key(Key::SaveClip));
        assert!(g.draining());
        assert_eq!(g.event("ui_select", 0.0, t_ok + Duration::from_millis(10)), Step::Ignore);
        assert_eq!(g.event("ui_guide", 0.0, t_ok + Duration::from_millis(15)), Step::Release);
        assert!(!g.is_captured());

        // 5. Blocked Guide absorbs Select presses cleanly after invalidate().
        let t_inv = t_ok + Duration::from_millis(300);
        assert_eq!(g.event("ui_guide", 1.0, t_inv), Step::Acquire);
        g.invalidate();
        assert_eq!(g.event("ui_select", 1.0, t_inv + Duration::from_millis(5)), Step::Ignore);
        assert_eq!(g.event("ui_select", 0.0, t_inv + Duration::from_millis(10)), Step::Ignore);
        assert_eq!(g.event("ui_guide", 0.0, t_inv + Duration::from_millis(15)), Step::Ignore);
        assert!(!g.is_captured());
    }
}
