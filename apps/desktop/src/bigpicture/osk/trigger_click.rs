//! Rising controller-edge arbitration for the existing dual-contact OSK.
use super::{KeyOp, OverlayAction};
use egui::{Id, ViewportId};

#[derive(Default)]
pub(super) struct TriggerClick {
    seen: [Option<(ViewportId, u64)>; 2],
    retired: [bool; 2],
    accepted: [bool; 2],
}

pub(super) fn valid_contact(finger: client::TouchpadFinger) -> bool {
    finger.down && finger.x.is_finite() && finger.y.is_finite()
        && (0.0..=1.0).contains(&finger.x) && (0.0..=1.0).contains(&finger.y)
}

impl TriggerClick {
    pub(super) fn observe(&mut self, pads: [client::TouchpadFinger; 2], accept: bool) {
        for (idx, finger) in pads.into_iter().enumerate() {
            if !finger.down && !finger.click { self.retired[idx] = false; }
            else if !accept { self.retired[idx] = true; }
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

    /// (Defer to live cap map, remove old shortcut). The existing physical
    /// input poller provides hysteretic rising edges; this additionally
    /// prevents an egui re-pass replay or a retired contact from sending.
    pub(super) fn plan(&mut self, frame: (ViewportId,u64), first_pass: bool,
        edges: [bool;2], pads: [client::TouchpadFinger;2]) -> ([bool;2],[bool;2]) {
        let mut defer = [false;2];
        let mut consume = [false;2];
        for idx in 0..2 {
            if !edges[idx] { continue; }
            let first = first_pass && self.seen[idx] != Some(frame);
            self.seen[idx] = Some(frame);
            if !first || (self.retired[idx] && (pads[idx].down || pads[idx].click)) {
                consume[idx] = true;
            } else if self.accepted[idx] && valid_contact(pads[idx]) {
                defer[idx] = true;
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
        if left == right { targets[1] = None; }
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
        gate.observe(Default::default(),false);
        assert_eq!(gate.plan(frame(3),true,[true;2],Default::default()), ([false;2],[false;2]));
        gate.observe(contacts,true);
        assert_eq!(gate.plan(frame(4),true,[true,false],contacts), ([true,false],[true,false]));
        let invalid = client::TouchpadFinger { x:f32::NAN,..contact };
        assert!(!valid_contact(invalid));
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
