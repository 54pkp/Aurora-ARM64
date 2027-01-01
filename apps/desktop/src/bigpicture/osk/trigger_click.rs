//! Rising controller-edge arbitration for the existing dual-contact OSK.
use super::{KeyOp, OverlayAction};
use egui::{Id, ViewportId};

#[derive(Default)]
pub(super) struct TriggerClick {
    seen: [Option<(ViewportId, u64)>; 2],
    retired: [bool; 2],
    contact_active: [bool; 2],
    contact_lift: [bool; 2],
    accepted: [bool; 2],
    cancelled_batch: bool,
    positions_in_batch: [Option<(f32, f32)>; 2],
    moved_in_batch: [bool; 2],
    shortcut_badges: Option<((ViewportId, u64), [bool; 2])>,
}

pub(super) fn valid_contact(finger: client::TouchpadFinger) -> bool {
    finger.down && finger.x.is_finite() && finger.y.is_finite()
        && (0.0..=1.0).contains(&finger.x) && (0.0..=1.0).contains(&finger.y)
}

impl TriggerClick {
    pub(super) fn observe(&mut self, pads: [client::TouchpadFinger; 2], accept: bool) {
        // The producer clears both contacts on CancelTouchpads, before
        // forwarding unlabelled trigger edges from the same input batch.
        // That zeroed snapshot is not an ordinary, accepted lift.
        self.cancelled_batch |= !accept && pads.iter().all(|finger| !finger.down && !finger.click);
        for (idx, finger) in pads.into_iter().enumerate() {
            if !finger.down && !finger.click {
                // The poller queues unlabelled trigger edges before this
                // touch sample. Even an accepted lift may carry an edge
                // from the old contact. Do not let it become bare Submit
                // or borrow a replacement contact in the same batch.
                self.contact_lift[idx] |= self.contact_active[idx] || self.retired[idx];
                self.retired[idx] = false;
            } else if !accept || !valid_contact(finger) {
                // Even when clicks are accepted, a malformed active sample owns
                // that side's queued trigger until the neutral batch drains.
                self.retired[idx] = true;
            }
            if accept && valid_contact(finger) {
                // Trigger edges are queued without coordinates. Several
                // reports may be drained before this frame draws the cap
                // map, so the edge cannot be assigned to a later position.
                let pos = (finger.x, finger.y);
                if let Some(first) = self.positions_in_batch[idx] {
                    self.moved_in_batch[idx] |= first != pos;
                } else {
                    self.positions_in_batch[idx] = Some(pos);
                }
            }
            self.contact_active[idx] = finger.down || finger.click;
            self.accepted[idx] = accept;
        }
    }

    /// A touch still held across the owner/visibility boundary must return
    /// to neutral. Repeated samples of the old contact do not rearm it.
    pub(super) fn retire(&mut self, pads: [client::TouchpadFinger; 2]) {
        for (idx, finger) in pads.into_iter().enumerate() {
            self.retired[idx] |= finger.down || finger.click;
        }
    }

    /// Read the native shortcut labels from the very batch plan routed.
    /// A claimed side does not promise either a shortcut or a cap activation.
    pub(super) fn shortcut_badges(&self, frame: (ViewportId, u64)) -> [bool; 2] {
        self.shortcut_badges
            .filter(|(stamp, _)| *stamp == frame)
            .map_or([false; 2], |(_, visible)| visible)
    }

    /// (Defer to live cap map, remove old shortcut). The existing physical
    /// input poller provides hysteretic rising edges; this additionally
    /// prevents an egui re-pass replay or a retired contact from sending.
    pub(super) fn plan(&mut self, frame: (ViewportId,u64), first_pass: bool,
        edges: [bool;2], pads: [client::TouchpadFinger;2]) -> ([bool;2],[bool;2]) {
        let mut defer = [false;2];
        let mut consume = [false;2];
        // Drain the cancellation even on an idle frame. It does not
        // disable a genuinely new standalone trigger on the next frame.
        let cancelled = std::mem::take(&mut self.cancelled_batch);
        let contact_lift = std::mem::take(&mut self.contact_lift);
        let moved = std::mem::take(&mut self.moved_in_batch);
        self.positions_in_batch = [None; 2];
        // Observe the same cancel/lift fences even on an idle frame.
        // Repasses cannot turn the already-drained batch into a new hint.
        let prior = self.shortcut_badges
            .filter(|(stamp, _)| *stamp == frame)
            .map_or([true; 2], |(_, visible)| visible);
        self.shortcut_badges = Some((frame, std::array::from_fn(|idx| {
            prior[idx] && !cancelled && !contact_lift[idx] && !moved[idx] && !pads[idx].down && !pads[idx].click
        })));
        for idx in 0..2 {
            if !edges[idx] { continue; }
            let first = first_pass && self.seen[idx] != Some(frame);
            self.seen[idx] = Some(frame);
            let claimed = pads[idx].down || pads[idx].click;
            if !first || cancelled || contact_lift[idx] || moved[idx] {
                consume[idx] = true;
            } else if claimed {
                // A malformed or retired placement is not a cap or a
                // standalone shortcut. In particular, do not submit.
                defer[idx] = !self.retired[idx] && self.accepted[idx] && valid_contact(pads[idx]);
                consume[idx] = true;
            }
        }
        (defer, consume)
    }
}

/// One physical edge per side; overlapping reticles on the same cap
/// activate once. Distinct character keys can both type; never combine
/// a layout/submit/navigation command with another action in that batch.
pub(super) fn unique_targets(mut targets: [Option<(Id,KeyOp)>;2]) -> [Option<(Id,KeyOp)>;2] {
    if let [Some((left,a)), Some((right,b))] = targets {
        if matches!(a, KeyOp::Action(OverlayAction::Hide | OverlayAction::Escape)) { targets[1] = None; }
        else if matches!(b, KeyOp::Action(OverlayAction::Hide | OverlayAction::Escape)) { targets[0] = None; }
        else if left == right { targets[1] = None; }
        else if !matches!((a,b), (KeyOp::Action(OverlayAction::Char(_)), KeyOp::Action(OverlayAction::Char(_)))) {
            if matches!(a, KeyOp::Action(OverlayAction::Submit)) { targets[0] = None; }
            else { targets[1] = None; }
        }
    }
    targets
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn w53_cancel_precedes_a_character_on_either_trigger() {
        for cancel in [OverlayAction::Hide, OverlayAction::Escape] {
            let char_key = (Id::new("letter"), KeyOp::Action(OverlayAction::Char('a')));
            let exit = (Id::new("exit"), KeyOp::Action(cancel));
            for (left,right) in [(char_key,exit),(exit,char_key)] {
                let kept = unique_targets([Some(left),Some(right)]);
                let result: Vec<_> = kept.into_iter().flatten().collect();
                assert_eq!(result.len(),1);
                assert!(matches!(result[0].1,KeyOp::Action(op) if op==cancel));
            }
        }
    }

    #[test]
    fn w50_trigger_contact_replay_and_owner_retirement_require_fresh_neutral() {
        let contact = client::TouchpadFinger { down:true, x:0.5,y:0.5,click:false };
        let contacts = [contact;2];
        let mut gate = TriggerClick::default();
        let frame = |n| (ViewportId::ROOT,n);
        gate.observe(contacts,true);
        assert_eq!(gate.plan(frame(1),true,[true;2],contacts), ([true;2],[true;2]));
        assert_eq!(gate.plan(frame(1),false,[true;2],contacts), ([false;2],[true;2]));
        gate.retire(contacts);
        gate.observe(contacts,true);
        assert_eq!(gate.plan(frame(2),true,[true;2],contacts), ([false;2],[true;2]));
        gate.observe(Default::default(),true);
        // The neutral frame itself can carry the retired hold's trigger.
        assert_eq!(gate.plan(frame(3),true,[true;2],Default::default()), ([false;2],[true;2]));
        assert_eq!(gate.plan(frame(4),true,[true;2],Default::default()), ([false;2],[false;2]));
        gate.observe(contacts,true);
        assert_eq!(gate.plan(frame(5),true,[true,false],contacts), ([true,false],[true,false]));
        let invalid = client::TouchpadFinger { x:f32::NAN,..contact };
        assert!(!valid_contact(invalid));
    }

    #[test]
    fn w52_cancelled_touchpad_batch_cannot_fall_through_to_shift_or_submit() {
        let mut gate = TriggerClick::default();
        let frame = |n| (ViewportId::ROOT, n);
        let valid = client::TouchpadFinger { down: true, x: 0.5, y: 0.5, click: false };
        let neutral = [client::TouchpadFinger::default(); 2];
        let left = [valid, neutral[1]];
        gate.observe(left, true);
        assert_eq!(gate.plan(frame(1), true, [false; 2], left), ([false; 2], [false; 2]));

        // The producer may cancel because the trigger belongs to a different
        // pad. It emits no per-side trigger owner, so neither side may act.
        gate.observe(neutral, false);
        gate.observe(left, true); // A later sample in the same batch cannot revive it.
        assert_eq!(gate.plan(frame(2), true, [true; 2], left), ([false; 2], [true; 2]));
        assert_eq!(gate.plan(frame(2), false, [true; 2], left), ([false; 2], [true; 2]));
        gate.observe(neutral, true);
        let _ = gate.plan(frame(3), true, [false; 2], neutral);
        // A later standalone trigger is still allowed after the lift drained.
        assert_eq!(gate.plan(frame(4), true, [true; 2], neutral), ([false; 2], [false; 2]));

        // Cancel can also arrive before any touch from a competing controller.
        gate.observe(neutral, false);
        assert_eq!(gate.plan(frame(5), true, [false, true], neutral), ([false; 2], [false, true]));
        gate.observe(neutral, false);
        let _ = gate.plan(frame(6), true, [false; 2], neutral);
        assert_eq!(gate.shortcut_badges(frame(6)), [false; 2]);
        let _ = gate.plan(frame(6), false, [false; 2], neutral);
        assert_eq!(gate.shortcut_badges(frame(6)), [false; 2]);
        assert_eq!(gate.plan(frame(7), true, [false, true], neutral), ([false; 2], [false; 2]));
        assert_eq!(gate.shortcut_badges(frame(7)), [true; 2]);
    }

    #[test]
    fn w52_retired_trigger_lift_does_not_borrow_the_new_cap_or_block_the_other_side() {
        let frame = |n| (ViewportId::ROOT, n);
        let valid = client::TouchpadFinger { down: true, x: 0.5, y: 0.5, click: false };
        let neutral = client::TouchpadFinger::default();
        let mut gate = TriggerClick::default();
        gate.observe([valid, neutral], true);
        gate.retire([valid, neutral]);
        gate.observe([neutral, valid], true);
        // The old trigger can be queued even if this frame already has a
        // fresh sample on its side. Only the unrelated right cap can act.
        gate.observe([valid, valid], true);
        assert_eq!(gate.plan(frame(1), true, [true; 2], [valid; 2]),
            ([false, true], [true; 2]));
        assert_eq!(gate.plan(frame(1), false, [true; 2], [valid; 2]),
            ([false; 2], [true; 2]));
        assert_eq!(gate.plan(frame(2), true, [true, false], [valid; 2]),
            ([true, false], [true, false]));
        gate.retire([valid; 2]);
        gate.observe([neutral; 2], true);
        let _ = gate.plan(frame(3), true, [false; 2], [neutral; 2]);
        // A retirement that arrived with no trigger does not poison a
        // later genuine standalone RT, whose fallback is still allowed.
        assert_eq!(gate.plan(frame(4), true, [false, true], [neutral; 2]),
            ([false; 2], [false; 2]));
    }

    #[test]
    fn w52_invalid_active_contact_is_neither_a_cap_nor_a_shortcut() {
        let mut gate = TriggerClick::default();
        let invalid = client::TouchpadFinger { down: true, x: f32::NAN, y: 0.5, click: false };
        let click_only = client::TouchpadFinger { down: false, x: 0.5, y: 0.5, click: true };
        let contacts = [invalid, click_only];
        gate.observe(contacts, true);
        assert_eq!(gate.plan((ViewportId::ROOT, 1), true, [true; 2], contacts),
            ([false; 2], [true; 2]));
    }

    #[test]
    fn w52_invalid_contact_lift_quarantines_queued_rt_without_consuming_bare_lt() {
        let valid = client::TouchpadFinger { down: true, x: 0.5, y: 0.5, click: false };
        let neutral = [client::TouchpadFinger::default(); 2];
        let frame = |n| (ViewportId::ROOT, n);
        let invalid = [
            client::TouchpadFinger { x: f32::NAN, ..valid },
            client::TouchpadFinger { y: f32::INFINITY, ..valid },
            client::TouchpadFinger { x: -0.01, ..valid },
            client::TouchpadFinger { y: 1.01, ..valid },
            client::TouchpadFinger { down: false, click: true, ..valid },
        ];
        for malformed in invalid {
            let mut gate = TriggerClick::default();
            gate.observe([neutral[0], malformed], true);
            gate.observe(neutral, true);
            // The RT edge belongs to the invalid contact, not legacy Submit.
            // A simultaneous unclaimed LT still falls through to legacy Shift.
            assert_eq!(gate.plan(frame(1), true, [true; 2], neutral),
                ([false; 2], [false, true]), "{malformed_x:?}, {malformed_y:?}",
                malformed_x = malformed.x, malformed_y = malformed.y);
            assert_eq!(gate.plan(frame(1), false, [false, true], neutral),
                ([false; 2], [false, true]));
            assert_eq!(gate.plan(frame(2), true, [false, true], neutral),
                ([false; 2], [false; 2]));
        }
    }

    #[test]
    fn w52_invalid_rt_cannot_borrow_same_batch_replacement_or_block_valid_lt() {
        let left = client::TouchpadFinger { down: true, x: 0.0, y: 1.0, click: false };
        let right = client::TouchpadFinger { x: 1.0, y: 0.0, ..left };
        let invalid = client::TouchpadFinger { y: f32::NEG_INFINITY, ..right };
        let neutral = client::TouchpadFinger::default();
        let frame = |n| (ViewportId::ROOT, n);
        let mut gate = TriggerClick::default();

        gate.observe([left, invalid], true);
        gate.observe([left, right], true); // Coordinates alone cannot rearm a hold.
        assert_eq!(gate.plan(frame(1), true, [true; 2], [left, right]),
            ([true, false], [true; 2]));
        gate.observe([left, neutral], true);
        gate.observe([left, right], true); // Old RT must not select this new cap.
        assert_eq!(gate.plan(frame(2), true, [true; 2], [left, right]),
            ([true, false], [true; 2]));
        assert_eq!(gate.plan(frame(3), true, [false, true], [left, right]),
            ([false, true], [false, true]));

        gate.observe([left, invalid], true);
        gate.observe([neutral; 2], true);
        let _ = gate.plan(frame(4), true, [false; 2], [neutral; 2]);
        assert_eq!(gate.plan(frame(5), true, [false, true], [neutral; 2]),
            ([false; 2], [false; 2]));
    }

    #[test]
    fn valid_contact_lift_cannot_submit_or_borrow_a_replacement_cap_in_the_same_batch() {
        let frame = |n| (ViewportId::ROOT, n);
        let finger = client::TouchpadFinger { down: true, x: 0.25, y: 0.75, click: false };
        let neutral = client::TouchpadFinger::default();
        let mut gate = TriggerClick::default();
        gate.observe([neutral, finger], true);
        assert_eq!(gate.plan(frame(1), true, [false, true], [neutral, finger]),
            ([false, true], [false, true]));
        gate.observe([neutral; 2], true);
        assert_eq!(gate.plan(frame(2), true, [true; 2], [neutral; 2]),
            ([false; 2], [false, true]));
        assert_eq!(gate.plan(frame(3), true, [false, true], [neutral; 2]),
            ([false; 2], [false; 2]));

        gate.observe([finger; 2], true);
        gate.observe([finger, neutral], true);
        gate.observe([finger; 2], true);
        assert_eq!(gate.plan(frame(4), true, [true; 2], [finger; 2]),
            ([true, false], [true; 2]));
        assert_eq!(gate.plan(frame(4), false, [true; 2], [finger; 2]),
            ([false; 2], [true; 2]));
        assert_eq!(gate.plan(frame(5), true, [false, true], [finger; 2]),
            ([false, true], [false, true]));
    }

    #[test]
    fn m42m_trigger_cannot_borrow_moved_contact_in_the_same_input_batch() {
        let frame = |n| (ViewportId::ROOT, n);
        let left = client::TouchpadFinger { down: true, x: 0.9, y: 0.4, click: false };
        let right = client::TouchpadFinger { x: 0.1, ..left };
        let left_late = client::TouchpadFinger { x: 1.0, ..left };
        let right_late = client::TouchpadFinger { x: 0.0, ..right };
        let crossed = [left_late, right_late];
        let mut gate = TriggerClick::default();

        // The producer may enqueue LT before the left reticle moves across
        // the overlap, while the right reticle stays on a visible cap.
        gate.observe([left, right], true);
        gate.observe([left_late, right], true);
        assert_eq!(gate.plan(frame(1), true, [true; 2], [left_late, right]),
            ([false, true], [true; 2]));
        assert_eq!(gate.shortcut_badges(frame(1)), [false; 2]);
        assert_eq!(gate.plan(frame(1), false, [true; 2], [left_late, right]),
            ([false; 2], [true; 2]));
        // Not a retired hold: a genuinely fresh edge can use the current cap.
        assert_eq!(gate.plan(frame(2), true, [true, false], [left_late, right]),
            ([true, false], [true, false]));

        // When both reticles cross, neither old edge may borrow its final cap.
        gate.observe([left, right], true);
        gate.observe(crossed, true);
        assert_eq!(gate.plan(frame(3), true, [true; 2], crossed),
            ([false; 2], [true; 2]));
        // A neutral/replacement batch still drains its old edges independently.
        gate.observe([left_late, Default::default()], true);
        gate.observe(crossed, true);
        assert_eq!(gate.plan(frame(4), true, [true; 2], crossed),
            ([true, false], [true; 2]));
        // The visible side is chosen on its own when the other is clipped.
        let key = (Id::unique("visible"), KeyOp::Action(OverlayAction::Char('v')));
        assert_eq!(unique_targets([None, Some(key)])[1].map(|(id, _)| id), Some(key.0));
    }

    #[test]
    fn m42m_trigger_stable_latest_contact_and_later_edge_still_work() {
        let frame = |n| (ViewportId::ROOT, n);
        let left = client::TouchpadFinger { down: true, x: 0.2, y: 0.5, click: false };
        let right = client::TouchpadFinger { x: 0.8, ..left };
        let moved = client::TouchpadFinger { x: 0.4, ..left };
        let mut gate = TriggerClick::default();
        gate.observe([left, right], true);
        assert_eq!(gate.plan(frame(1), true, [true; 2], [left, right]),
            ([true; 2], [true; 2]));
        // One changed sample (even with an identical second observation)
        // has one usable coordinate in this batch, not a cross-cap ambiguity.
        gate.observe([moved, right], true);
        gate.observe([moved, right], true);
        assert_eq!(gate.plan(frame(2), true, [true; 2], [moved, right]),
            ([true; 2], [true; 2]));
        gate.observe([left, right], true);
        gate.observe([moved, right], true);
        gate.observe([left, right], true);
        assert_eq!(gate.plan(frame(3), true, [true; 2], [left, right]),
            ([false, true], [true; 2]), "move out and back is still ambiguous");
        gate.observe([left, right], true);
        gate.observe([moved, right], true);
        assert_eq!(gate.plan(frame(4), true, [false; 2], [moved, right]),
            ([false; 2], [false; 2]), "an idle frame drains the movement fence");
        assert_eq!(gate.plan(frame(5), true, [true; 2], [moved, right]),
            ([true; 2], [true; 2]));
    }

    #[test]
    fn w50_trigger_overlapping_caps_and_conflicting_submit_only_activate_once() {
        let a=Id::new("a"); let b=Id::new("b");
        let c=KeyOp::Action(OverlayAction::Char('x'));
        let submit=KeyOp::Action(OverlayAction::Submit);
        assert_eq!(unique_targets([Some((a,c)),Some((a,c))]).iter().flatten().count(),1);
        assert_eq!(unique_targets([Some((a,c)),Some((b,c))]).iter().flatten().count(),2);
        assert_eq!(unique_targets([Some((a,submit)),Some((b,c))])[1].unwrap().0,b);
        assert!(unique_targets([Some((a,submit)),Some((b,c))])[0].is_none());
    }
}

#[cfg(test)]
mod m48k_transition_tests {
    use super::*;

    #[test]
    fn m48k_layer_switch_retires_a_held_side_through_lift_and_repass() {
        for (held, free) in [(0, 1), (1, 0)] {
            let at_edge = client::TouchpadFinger { down: true, click: false,
                x: if held == 0 { 1.0 } else { 0.0 }, y: 0.5 };
            let moved = client::TouchpadFinger { y: 0.51, ..at_edge };
            let neutral = client::TouchpadFinger::default();
            let frame = |n| (ViewportId::ROOT, n);
            let mut plan = TriggerClick::default();
            let mut pads = [neutral; 2];
            pads[held] = at_edge;
            plan.observe(pads, true);
            let mut action = [false; 2];
            action[held] = true;
            assert_eq!(plan.plan(frame(1), true, action, pads), (action, action));

            // The same physical hold is still present as the new layer
            // publishes. Its old trigger must not act on a new visible key.
            plan.retire(pads);
            pads[free] = moved;
            plan.observe(pads, true);
            let mut fresh_only = [false; 2];
            fresh_only[free] = true;
            assert_eq!(plan.plan(frame(2), true, [true; 2], pads), (fresh_only, [true; 2]));
            assert_eq!(plan.plan(frame(2), false, [true; 2], pads), ([false; 2], [true; 2]));
            assert_eq!(plan.shortcut_badges(frame(2)), [false; 2]);

            // A queued release plus replacement in a single input batch
            // belongs to the old side. An independent new cap can still act.
            pads[held] = neutral;
            plan.observe(pads, true);
            pads[held] = moved;
            plan.observe(pads, true);
            assert_eq!(plan.plan(frame(3), true, [true; 2], pads), (fresh_only, [true; 2]));
            assert_eq!(plan.plan(frame(4), true, action, pads), (action, action));

            let cap = (Id::unique("current-new-layer"), KeyOp::Action(OverlayAction::Char('x')));
            assert_eq!(unique_targets([Some(cap); 2]).into_iter().flatten().count(), 1);
        }
    }
}
