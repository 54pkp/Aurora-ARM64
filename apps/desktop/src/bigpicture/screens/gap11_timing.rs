//! Pure geometry and scheduling for the R5 editor. This module never emits input.
pub(crate) const KEY_ROWS: [&[&str]; 6] = [
    &[
        "Esc", "F1", "F2", "F3", "F4", "F5", "F6", "F7", "F8", "F9", "F10", "F11", "F12",
    ],
    &[
        "~\n\x60",
        "!\n1",
        "@\n2",
        "#\n3",
        "$\n4",
        "%\n5",
        "^\n6",
        "&\n7",
        "*\n8",
        "(\n9",
        ")\n0",
        "_\n-",
        "+\n=",
        "Backspace",
    ],
    &[
        "Tab", "Q", "W", "E", "R", "T", "Y", "U", "I", "O", "P", "{\n[", "}\n]", "|\n\\",
    ],
    &[
        "CapsLock", "A", "S", "D", "F", "G", "H", "J", "K", "L", ":\n;", "\"\n'", "Enter",
    ],
    &[
        "Shift", "Z", "X", "C", "V", "B", "N", "M", "<\n,", ">\n.", "?\n/", "Shift",
    ],
    &["Ctrl", "Win", "Alt", "Space", "Alt", "Ctrl"],
];

fn weight(row: usize, col: usize) -> f32 {
    match (row, col) {
        (0, 0) => 1.1,
        (1, 0) => 0.55,
        (1, 13) | (3, 12) => 1.8,
        (2, 0) => 1.15,
        (3, 0) => 1.45,
        (4, 0 | 11) => 2.15,
        (5, 3) => 5.75,
        _ => 1.0,
    }
}

/// Fractions of the keyboard width; modifiers have separate identities even with the same cap.
pub(crate) fn key_space(row: usize, col: usize) -> Option<(f32, f32)> {
    let n = KEY_ROWS.get(row)?.len();
    if col >= n {
        return None;
    }
    let sum = |stop| (0..stop).map(|i| weight(row, i)).sum::<f32>();
    let total = sum(n);
    Some((sum(col) / total, sum(col + 1) / total))
}

// Same real activator contract as client::pads::action_layers::R5Press.
pub(crate) const LONG_HOLD_MS: u16 = 500;
pub(crate) const DOUBLE_WINDOW_MS: u16 = 300;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Gate {
    Held,
    Long,
    Start,
    Release,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Span {
    Bar(u16, u16),
    Pulse(u16),
}

/// Zero is physical down (the *second* down for a valid double press; LB already down for a chord).
/// A held activator stops immediately at physical release, even if its saved duration is longer.
pub(crate) fn preview(
    gate: Gate,
    hold: u16,
    commands: [(bool, u16, u16); 2],
) -> ([Option<Span>; 2], u16) {
    let hold = hold.clamp(50, 2000);
    let starts = match gate {
        Gate::Long if hold <= LONG_HOLD_MS => None,
        Gate::Long => Some(LONG_HOLD_MS),
        Gate::Release => Some(hold),
        _ => Some(0u16),
    };
    let edge = matches!(gate, Gate::Start | Gate::Release);
    let spans = commands.map(|(bound, delay, duration)| {
        if !bound {
            return None;
        }
        let start = starts?.saturating_add(delay.min(2000));
        if !edge && start >= hold {
            return None;
        }
        if edge && duration == 0 {
            return Some(Span::Pulse(start));
        }
        let end = if duration == 0 {
            hold
        } else {
            start.saturating_add(duration.min(2000))
        };
        Some(Span::Bar(start, if edge { end } else { end.min(hold) }))
    });
    let last = spans.iter().flatten().fold(hold.max(500), |n, s| {
        n.max(match *s {
            Span::Bar(_, end) | Span::Pulse(end) => end,
        })
    });
    (spans, last.div_ceil(250) * 250)
}

/// Convert an absolute preview handle back to the stored delay or duration, after the activator.
pub(crate) fn handle_ms(
    gate: Gate,
    hold: u16,
    delay: u16,
    absolute: u16,
    tail: bool,
    sub: bool,
) -> u16 {
    let origin = match gate {
        Gate::Long => LONG_HOLD_MS,
        Gate::Release => hold.clamp(50, 2000),
        _ => 0u16,
    };
    let start = origin.saturating_add(if tail { delay.min(2000) } else { 0 });
    let ms = absolute.saturating_sub(start).min(2000);
    ((ms + 25) / 50 * 50).clamp(if sub && tail { 50 } else { 0 }, 2000)
}

/// Translate actual horizontal displacement from the contact into a preview
/// handle position. Starting anywhere inside the hit box has zero offset.
pub(crate) fn drag_absolute(drawn: u16, delta_x: f32, width: f32, end: u16) -> u16 {
    if !delta_x.is_finite() || !width.is_finite() || width <= 0. { return drawn; }
    (f32::from(drawn) + delta_x / width * f32::from(end))
        .round().clamp(0., f32::from(end)) as u16
}

/// A clipped tail is not necessarily the persisted duration (notably when
/// zero means natural hold). A vertical drag or movement within the original
/// time bucket must never replace that saved duration.
pub(crate) fn moved_handle_ms(
    gate: Gate, hold: u16, delay: u16, old: u16, drawn: u16, absolute: u16,
    tail: bool, sub: bool,
) -> Option<u16> {
    let prior = handle_ms(gate, hold, delay, drawn, tail, sub);
    let next = handle_ms(gate, hold, delay, absolute, tail, sub);
    (next != prior && next != old).then_some(next)
}

pub(crate) fn pick_ms(t: f32, min: u16, max: u16) -> u16 {
    if !t.is_finite() || max <= min {
        return min;
    }
    (min + ((t.clamp(0., 1.) * f32::from(max - min) / 50.).round() as u16) * 50).min(max)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn w196_gap11_keyboard_is_six_normalized_rows_with_distinct_modifier_hits() {
        let mut n = 0;
        for (r, row) in KEY_ROWS.iter().enumerate() {
            let mut right = 0.;
            for c in 0..row.len() {
                let (a, b) = key_space(r, c).unwrap();
                assert_eq!(a, right);
                assert!(b > a);
                right = b;
                n += 1;
            }
            assert!((right - 1.).abs() < 1e-6);
            assert_eq!(key_space(r, row.len()), None);
        }
        assert_eq!(n, 72);
        assert_eq!(key_space(6, 0), None);
        assert_eq!(KEY_ROWS[4][0], KEY_ROWS[4][11]);
        assert!(key_space(4, 0).unwrap().1 < key_space(4, 11).unwrap().0);
        let (a, b) = key_space(5, 3).unwrap();
        assert!(b - a > 0.5);
    }
    #[test]
    fn w196_gap11_dual_windows_clip_on_release_and_unbound_is_not_a_bar() {
        use Span::Bar;
        assert_eq!(
            preview(Gate::Held, 200, [(true, 0, 0), (true, 150, 200)]),
            ([Some(Bar(0, 200)), Some(Bar(150, 200))], 500)
        );
        assert_eq!(
            preview(Gate::Held, 200, [(true, 200, 100), (false, 0, 200)]).0,
            [None, None]
        );
    }
    #[test]
    fn w196_gap11_start_and_release_pulses_keep_distinct_origins_and_can_outlast_hold() {
        use Span::*;
        let cmds = [(true, 50, 0), (true, 150, 300)];
        assert_eq!(
            preview(Gate::Start, 200, cmds),
            ([Some(Pulse(50)), Some(Bar(150, 450))], 500)
        );
        assert_eq!(
            preview(Gate::Release, 200, cmds),
            ([Some(Pulse(250)), Some(Bar(350, 650))], 750)
        );
        assert_eq!(
            preview(Gate::Release, 2000, [(true, 2000, 2000), (false, 0, 0)]).1,
            6000
        );
    }
    #[test]
    fn w196_gap11_drag_handles_convert_preview_time_back_to_real_offsets() {
        assert_eq!(handle_ms(Gate::Release, 200, 150, 357, false, true), 150);
        assert_eq!(handle_ms(Gate::Release, 200, 150, 552, true, true), 200);
        assert_eq!(handle_ms(Gate::Long, 1300, 50, 551, true, true), 50);
        assert_eq!(handle_ms(Gate::Start, 200, 0, 4, true, false), 0);
        assert_eq!(handle_ms(Gate::Held, 200, 0, u16::MAX, false, true), 2000);
    }
    #[test]
    fn w52_gap11_clipped_tail_no_horizontal_edit_preserves_saved_duration() {
        assert_eq!(drag_absolute(200, 0., 1000., 500), 200);
        assert_eq!(drag_absolute(200, -100., 1000., 500), 150);
        assert_eq!(drag_absolute(200, f32::NAN, 1000., 500), 200);
        // Natural hold and a finite duration longer than the simulated hold
        // share the visible tail, but must retain their distinct saved values.
        for old in [0, 1500] {
            assert_eq!(moved_handle_ms(Gate::Held, 200, 50, old, 200, 200, true, false), None);
            assert_eq!(moved_handle_ms(Gate::Held, 200, 50, old, 200, 208, true, false), None);
            assert_eq!(moved_handle_ms(Gate::Held, 200, 50, old, 200, 150, true, false), Some(100));
        }
        assert_eq!(moved_handle_ms(Gate::Long, 650, 50, 500, 650, 650, true, true), None);
        assert_eq!(moved_handle_ms(Gate::Long, 650, 50, 500, 650, 600, true, true), Some(50));
        assert_eq!(moved_handle_ms(Gate::Release, 250, 57, 57, 307, 309, false, false), None);
    }

    #[test]
    fn w52_gap11_gate_boundaries_match_real_activator_without_device() {
        use client::pads::action_layers::{ActivatorKind, ActivatorRuntime};
        let mut long = ActivatorRuntime::new(ActivatorKind::LongPress { hold_ms: u64::from(LONG_HOLD_MS) });
        assert!(!long.tick(true, 0));
        assert!(!long.tick(true, u64::from(LONG_HOLD_MS - 1)));
        assert!(long.tick(true, u64::from(LONG_HOLD_MS)));
        assert!(!long.tick(false, u64::from(LONG_HOLD_MS + 1)));
        for (gap, expected) in [(DOUBLE_WINDOW_MS, true), (DOUBLE_WINDOW_MS + 1, false)] {
            let mut double = ActivatorRuntime::new(ActivatorKind::DoublePress { window_ms: u64::from(DOUBLE_WINDOW_MS) });
            assert!(!double.tick(true, 0));
            assert!(!double.tick(false, 1));
            assert_eq!(double.tick(true, u64::from(gap)), expected);
        }
    }

    #[test]
    fn w196_gap11_long_is_not_active_before_threshold_and_slider_is_bounded() {
        let cmds = [(true, 0, 0), (true, 100, 50)];
        assert_eq!(preview(Gate::Long, 500, cmds).0, [None, None]);
        assert_eq!(
            preview(Gate::Long, 625, cmds).0,
            [Some(Span::Bar(500, 625)), Some(Span::Bar(600, 625))]
        );
        assert_eq!(pick_ms(f32::NAN, 50, 2000), 50);
        assert_eq!(pick_ms(2., 50, 2000), 2000);
        assert_eq!(pick_ms(0.51, 0, 2000), 1000);
        assert_eq!(pick_ms(-1., 0, 2000), 0);
    }
}
