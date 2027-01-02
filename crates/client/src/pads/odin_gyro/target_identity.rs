//! Identity and single-report source data from the already-open verified
//! managed HID reader. Neither grants a game-side output or analog arm.
use crate::pads::deck_uhid_identity::{DeckBinding, DeckHidraw, DeckTarget};
use super::evidence::StampedSameReport;
use crate::pads::gyro::GyroConfig;
use std::{collections::HashSet, sync::{Arc, Mutex, Weak, atomic::{AtomicBool, Ordering}}, time::Instant};

/// The exact *source* game lease under which the packet was drained. The
/// internal source grant epoch is not a compositor serial or an analog arm.
/// Keeping this alongside the packet cannot grant a downstream write.
#[derive(Clone, Copy, PartialEq)]
pub(super) struct GameReportScope {
    pub(super) launch: (u64, u64, u32, u64),
    pub(super) reader_generation: u64,
    pub(super) source_grant_epoch: u64,
    pub(super) source_revision: u64,
    pub(super) config: GyroConfig,
}

pub(super) struct ReaderSource {
    pub(super) generation: u64,
    raw: DeckHidraw,
    target: DeckTarget,
    live: AtomicBool,
    // Single private packet-local slot, never a trace, device input reader,
    // public UI sample, or queue. No downstream output caller yet.
    game_report: Mutex<Option<(GameReportScope, StampedSameReport, Instant)>>,
}

impl ReaderSource {
    // Only called after the managed Reader's existing exact native open and
    // metadata/owner checks. No new filesystem query or input observation.
    pub(super) fn new(generation: u64, raw: DeckHidraw, target: DeckTarget) -> Arc<Self> {
        Arc::new(Self { generation, raw, target, live: AtomicBool::new(true),
            game_report: Mutex::new(None) })
    }

    pub(super) fn same_target(&self, target: &DeckTarget) -> bool {
        &self.target == target
    }

    pub(super) fn is_live(&self, generation: u64) -> bool {
        generation != 0 && self.generation == generation && self.live.load(Ordering::Acquire)
    }

    pub(super) fn retire(&self) {
        self.live.store(false, Ordering::Release);
        self.clear_game_report();
    }

    pub(super) fn clear_game_report(&self) {
        if let Ok(mut slot) = self.game_report.lock() { *slot = None; }
    }

    /// Called only by the existing authorized game Lane after the real
    /// final foreground/reader check, and never by activity/passive reads.
    pub(super) fn publish_game_report(&self, scope: GameReportScope, mut report: StampedSameReport,
        owner_expires: Instant, now: Instant) {
        if let Ok(mut slot) = self.game_report.lock() {
            report.expires = report.expires.min(owner_expires);
            let (owner, login, app, launch) = scope.launch;
            let fields_valid = !report.fields.right.contains(&i16::MIN)
                && report.fields.raw_degrees_per_second.iter().all(|v| v.is_finite());
            *slot = (self.is_live(scope.reader_generation) && owner != 0 && login != 0
                && app != 0 && launch != 0 && scope.source_grant_epoch != 0 && scope.source_revision != 0
                && fields_valid && report.current(scope.reader_generation, now))
                .then_some((scope, report, now));
        }
    }

    // Future code must derive the current *source* lease independently at
    // the actual consumer boundary, not reuse a remembered epoch. The raw
    // right axes are not yet that consumer's post-calibration physical axes.
    fn take_game_report(&self, scope: GameReportScope, now: Instant) -> Option<StampedSameReport> {
        let mut slot = self.game_report.lock().ok()?;
        let (current, report, published_at) = slot.as_ref()?;
        if *current != scope || now < *published_at { return None; } // old scope/time cannot steal new report
        if !self.is_live(scope.reader_generation) || !report.current(scope.reader_generation, now) {
            *slot = None;
            return None;
        }
        Some(slot.take()?.1)
    }

    // Compare the independently proved consumer's actual open native pad
    // identity, never a device type, product name, roster count or VID/PID.
    // This by itself does NOT prove that the game accepts writes on that pad.
    pub(super) fn match_consumer(
        self: &Arc<Self>, generation: u64, binding: &DeckBinding, target: &DeckTarget,
        pad_generation: u32, witness: Weak<()>, now: Instant, expires: Instant,
    ) -> Option<ReaderMatch> {
        (self.is_live(generation) && now < expires && pad_generation != 0 && witness.strong_count() != 0
            && binding.instance != 0 && binding.connection != 0
            && self.raw == binding.raw && self.same_target(target))
            .then(|| ReaderMatch {
                source: self.clone(), instance: binding.instance, connection: binding.connection,
                pad_generation, witness, matched_at: now, expires,
            })
    }
}

// Opaque, process-local exact source match. No private path/owner exported or
// logged, no input values, no write capability. Expiry cannot be renewed by a
// consumer reusing these fields; get a new independent observation instead.
#[derive(Clone)]
pub(super) struct ReaderMatch {
    source: Arc<ReaderSource>,
    instance: u32,
    connection: u32,
    pub(super) pad_generation: u32,
    witness: Weak<()>,
    matched_at: Instant,
    expires: Instant,
}

impl PartialEq for ReaderMatch {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.source, &other.source) && self.instance == other.instance
            && self.connection == other.connection && self.pad_generation == other.pad_generation
            && self.witness.ptr_eq(&other.witness)
    }
}
impl Eq for ReaderMatch {}

impl ReaderMatch {
    /// Source-data handoff for the independently matched pad only. The
    /// caller must still prove the actual current game/foreground/arm, and
    /// apply that consumer's calibration/deadzone. Never build an output
    /// receipt merely from these returned Deck bytes. No producer opens an
    /// analog route; no existing relative lease is accepted as analog arm.
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    pub(super) fn take_same_game_report(
        &self, current: &Arc<ReaderSource>, scope: GameReportScope, now: Instant,
    ) -> Option<StampedSameReport> {
        self.take_same_game_report_with(current, scope, now, Instant::now)
    }

    fn take_same_game_report_with(
        &self, current: &Arc<ReaderSource>, scope: GameReportScope, now: Instant,
        after: impl FnOnce() -> Instant,
    ) -> Option<StampedSameReport> {
        // The only production caller holds the independently resolved source
        // arm and foreground guard for the take, reduction and final check.
        if !self.current(current, scope.reader_generation, now) { return None; }
        let packet = current.take_game_report(scope, now)?;
        let done = after();
        (done >= now && self.current(current, scope.reader_generation, done)
            && packet.current(scope.reader_generation, done))
            .then_some(packet)
    }

    pub(super) fn current(&self, current: &Arc<ReaderSource>, generation: u64, now: Instant) -> bool {
        self.matched_at <= now && now < self.expires && self.witness.strong_count() != 0
            && Arc::ptr_eq(&self.source, current) && current.is_live(generation)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pads::deck_uhid_identity::{DeckProof, deck_target_with};
    use std::time::Duration;

    fn binding() -> DeckBinding {
        DeckBinding {
            instance: 7, connection: 21,
            raw: DeckHidraw {
                device: "/dev/hidraw0".into(),
                parent: "/sys/devices/virtual/misc/uhid/0003:28DE:12F0.0001".into(),
                node_key: (1, 2, 3), parent_key: (4, 5),
            },
        }
    }

    // Actual production owner/path verifier invoked using independent
    // synthetic replies, not a real bus or device.
    fn target(owner: &str, deck: &str) -> DeckTarget {
        let p = "/org/shadowblip/InputPlumber/";
        deck_target_with(|args| {
            let scalar = |value: &str| Some(format!("s \"{value}\""));
            if args[0] == "call" { return scalar(owner); }
            assert_eq!(args[1], owner);
            match (args[2].strip_prefix(p)?, args[4]) {
                ("CompositeDevice0", "Name") => scalar("AYN Odin 3"),
                ("CompositeDevice0", "TargetDevices") =>
                    Some(format!("ao 3 \"{p}{deck}\" \"{p}Keys\" \"{p}Mouse\"")),
                (object, "DeviceType") if object == deck => scalar("deck-uhid"),
                ("Keys", "DeviceType") => scalar("keyboard"),
                ("Mouse", "DeviceType") => scalar("mouse"),
                _ => None,
            }
        }).unwrap()
    }

    #[test]
    fn w52_managed_reader_matches_actual_native_target_and_both_node_generations() {
        let now = Instant::now();
        let b = binding();
        let source = ReaderSource::new(1, b.raw.clone(), target(":1.7", "Deck0"));
        let deadline = now + Duration::from_millis(20);
        let proof_tag = Arc::new(());
        let witness = || Arc::downgrade(&proof_tag);
        let matched = source.match_consumer(1, &b, &target(":1.7", "Deck0"), 31, witness(), now, deadline).unwrap();
        assert!(matched.current(&source, 1, now));
        assert!(!matched.current(&source, 1, now - Duration::from_millis(1)));
        assert!(!matched.current(&source, 1, deadline));
        assert!(source.match_consumer(2, &b, &target(":1.7", "Deck0"), 31, witness(), now, deadline).is_none());
        assert!(source.match_consumer(1, &b, &target(":1.8", "Deck0"), 31, witness(), now, deadline).is_none());
        assert!(source.match_consumer(1, &b, &target(":1.7", "Deck1"), 31, witness(), now, deadline).is_none());
        assert!(source.match_consumer(1, &b, &target(":1.7", "Deck0"), 0, witness(), now, deadline).is_none());
        for i in 0..4 {
            let mut different = b.clone();
            match i {
                0 => different.raw.node_key.1 += 1, // same path, replacement inode
                1 => different.raw.parent_key.1 += 1,
                2 => different.instance = 0,
                3 => different.connection = 0,
                _ => unreachable!(),
            }
            assert!(source.match_consumer(1, &different, &target(":1.7", "Deck0"),31, witness(), now, deadline).is_none());
        }
        let mut reused = b.clone();
        reused.connection += 1;
        let fresh = source.match_consumer(1,&reused,&target(":1.7","Deck0"),32, witness(), now, deadline).unwrap();
        assert!(fresh != matched);
        // Even identical visible metadata plus a recycled numeric sequence
        // cannot reuse the old actual Reader allocation.
        let replacement = ReaderSource::new(1, b.raw.clone(), target(":1.7", "Deck0"));
        assert!(!matched.current(&replacement, 1, now));
        source.retire();
        assert!(!matched.current(&source, 1, now));
        assert!(source.match_consumer(1, &b, &target(":1.7", "Deck0"),31, witness(), now, deadline).is_none());
    }

    #[test]
    fn w52_same_report_source_slot_one_shot_scope_owner_expiry_and_retirement() {
        use super::super::evidence::SameReportFields;
        use crate::pads::gyro::{GyroBehavior, GyroTriggerState};
        let now = Instant::now();
        let b = binding();
        let source = ReaderSource::new(1,b.raw.clone(),target(":1.7","Deck0"));
        let scope = GameReportScope { launch:(1,2,3,4),reader_generation:1,source_grant_epoch:5,
            source_revision:1, config:GyroConfig{behavior:GyroBehavior::AsMouse,..Default::default()} };
        // Synthetic stamped packet for this slot's independent lifecycle;
        // the byte decoder itself is exercised separately in Reports tests.
        let report = StampedSameReport { generation:1,received_at:now,host_event_ns:11,
            delivery_sequence:1, expires:now+Duration::from_millis(20),
            fields:SameReportFields{transport_sequence:7,right:[-4,9],
                raw_degrees_per_second:[1.,2.,3.],trigger:GyroTriggerState::default(),motion_changed:true}};
        let owner = now+Duration::from_millis(8);
        let publish = now+Duration::from_millis(1);
        source.publish_game_report(scope,report,owner,publish);
        // A prior launch/grant/config/calibration revision may neither read
        // nor consume the current packet, or make a pre-publication read.
        assert!(source.take_game_report(GameReportScope{launch:(1,2,3,8),..scope},publish).is_none());
        assert!(source.take_game_report(GameReportScope{source_grant_epoch:6,..scope},publish).is_none());
        assert!(source.take_game_report(GameReportScope{source_revision:2,..scope},publish).is_none());
        assert!(source.take_game_report(GameReportScope{reader_generation:2,..scope},publish).is_none());
        assert!(source.take_game_report(scope,now).is_none());
        let delivered=source.take_game_report(scope,publish).unwrap();
        assert_eq!((delivered.fields.right,delivered.expires,delivered.host_event_ns),([-4,9],owner,11));
        assert!(source.take_game_report(scope,publish).is_none());
        source.publish_game_report(scope,report,owner,publish);
        assert!(source.take_game_report(scope,owner).is_none());
        source.publish_game_report(scope,report,owner,publish);
        source.clear_game_report(); // next quiet/activity/invalid poll
        assert!(source.take_game_report(scope,publish).is_none());
        source.publish_game_report(scope,report,owner,publish);
        source.retire(); // real Reader Drop/replace
        assert!(source.take_game_report(scope,publish).is_none());
        source.publish_game_report(scope,report,owner,publish);
        assert!(source.take_game_report(scope,publish).is_none());
    }

    #[test]
    fn w52_independent_consumer_proof_cannot_extend_owner_deadline_or_reuse_replacement() {
        let now = Instant::now();
        let b = binding();
        let source = ReaderSource::new(1, b.raw.clone(), target(":1.7","Deck0"));
        let mut proof = DeckProof::default();
        assert!(proof.current_binding(now).is_none());
        proof.select(Some(b.clone()));
        proof.observe(Some((target(":1.7","Deck0"),now)),now,||31);
        let (bound,consumer_target,pad_generation,expires,tag) = proof.current_binding(now).unwrap();
        let observed = source.match_consumer(1,bound,consumer_target,pad_generation,tag,now,expires).unwrap();
        let (_,_,_,again,_) = proof.current_binding(now + Duration::from_millis(17)).unwrap();
        assert_eq!(again,expires);
        assert!(observed.current(&source,1,now + Duration::from_millis(17)));
        assert!(proof.current_binding(expires).is_none());
        assert!(!observed.current(&source,1,expires));
        proof.observe(None,now,||32);
        assert!(proof.current_binding(now).is_none());
        assert!(!observed.current(&source,1,now + Duration::from_millis(1)),
            "independent consumer proof loss revokes even before original deadline");
        proof.observe(Some((target(":1.8","Deck0"),now)),now,||32);
        let (bound,target,pad_generation,expires,tag)=proof.current_binding(now).unwrap();
        assert!(source.match_consumer(1,bound,target,pad_generation,tag,now,expires).is_none());
    }

    #[test]
    fn m55e_recycled_native_handle_cannot_take_replacement_packet_after_interruption() {
        use super::super::{analog_consumer::{allow_native_right, finish_read}, evidence::SameReportFields};
        use crate::pads::gyro::{GyroActivation, GyroBehavior, GyroTriggerState};

        let origin = Instant::now();
        let at = |ms| origin + Duration::from_millis(ms);
        let binding = binding();
        let old = ReaderSource::new(1, binding.raw.clone(), target(":1.7", "Deck0"));
        let replacement = ReaderSource::new(1, binding.raw.clone(), target(":1.8", "Deck0"));
        let old_tag = Arc::new(());
        let new_tag = Arc::new(());
        let before = old.match_consumer(1, &binding, &target(":1.7", "Deck0"), 31,
            Arc::downgrade(&old_tag), at(0), at(20)).unwrap();
        let after = replacement.match_consumer(1, &binding, &target(":1.8", "Deck0"), 31,
            Arc::downgrade(&new_tag), at(2), at(500)).unwrap();
        assert!(before != after);
        let scope = GameReportScope {
            launch: (1, 2, 42, 10), reader_generation: 1, source_grant_epoch: 5, source_revision: 1,
            config: GyroConfig { behavior: GyroBehavior::AsRightStick,
                activation: GyroActivation::ButtonHold, activation_button_mask: 0x1000,
                ..Default::default() },
        };
        let report = |seq, ms, button_hold| StampedSameReport {
            generation: 1, received_at: at(ms), host_event_ns: seq * 1_000_000,
            delivery_sequence: seq, expires: at(ms + 20),
            fields: SameReportFields { transport_sequence: seq as u32, right: [0; 2],
                raw_degrees_per_second: [1., 2., 3.], motion_changed: true,
                trigger: GyroTriggerState { button_hold, observed_button_mask: 0x1000,
                    ..Default::default() } },
        };

        old.publish_game_report(scope, report(1, 1, true), at(20), at(1));
        replacement.publish_game_report(scope, report(2, 2, false), at(500), at(2));
        // The numeric handle, reader generation, pad generation and scope are
        // identical; only the actual independent allocation/owner changed.
        // A stale consumer must not consume the replacement's release packet.
        assert!(before.take_same_game_report_with(&replacement, scope, at(2), || at(2)).is_none());
        assert!(before.take_same_game_report_with(&old, scope, at(2), || {
            old.retire(); // prior owner disappears while a packet is in flight
            at(3)
        }).is_none());
        let release = after.take_same_game_report_with(&replacement, scope, at(3), || at(3)).unwrap();
        assert_eq!(release.delivery_sequence, 2);
        assert!(!scope.config.activation_active(release.fields.trigger));
        let mut floor = None;
        let mut released = true;
        assert!(!allow_native_right(&mut floor, &mut released, [0; 2], [0; 2], None, at(3)));
        assert!(!allow_native_right(&mut floor, &mut released, [0; 2], [0; 2],
            Some(release.received_at), at(4)));

        // A delayed read completing beyond the packet lifetime supplies no
        // current projection. The actual physical pair is still independent.
        replacement.publish_game_report(scope, report(3, 5, true), at(500), at(5));
        assert!(after.take_same_game_report_with(&replacement, scope, at(5), || at(250)).is_none());
        assert_eq!(finish_read([0; 2], at(5), at(250), Duration::from_millis(20), None), None);
        assert!(!allow_native_right(&mut floor, &mut released, [0; 2], [0; 2], None, at(250)));
        assert!(!allow_native_right(&mut floor, &mut released, [0; 2], [0; 2],
            Some(at(250)), at(251)));
        // Recovery is a new independently matched release observation; it
        // must never replay a cached packet or replace the real manual axes.
        replacement.publish_game_report(scope, report(4, 252, false), at(500), at(252));
        let fresh = after.take_same_game_report_with(&replacement, scope, at(252), || at(253)).unwrap();
        assert_eq!(fresh.delivery_sequence, 4);
        assert!(!scope.config.activation_active(fresh.fields.trigger));
        assert!(after.take_same_game_report_with(&replacement, scope, at(253), || at(253)).is_none());
        assert_eq!(finish_read([0, -17], at(253), at(253), Duration::from_millis(20), None), Some([0, -17]));
        assert!(!before.current(&replacement, 1, at(253)));
    }

    #[test]
    fn m29d_same_report_handoff_rejects_game_switch_time_regression_and_revocation() {
        use super::super::evidence::SameReportFields;
        use crate::pads::gyro::{GyroBehavior, GyroTriggerState};

        let now = Instant::now();
        let b = binding();
        let source = ReaderSource::new(1, b.raw.clone(), target(":1.7", "Deck0"));
        let proof_tag = Arc::new(());
        let matched = source
            .match_consumer(1, &b, &target(":1.7", "Deck0"), 31, Arc::downgrade(&proof_tag),
                now, now + Duration::from_millis(20))
            .unwrap();
        let scope = GameReportScope {
            launch: (1, 2, 42, 10),
            reader_generation: 1,
            source_grant_epoch: 5,
            source_revision: 1,
            config: GyroConfig { behavior: GyroBehavior::AsMouse, ..Default::default() },
        };
        let make_report = |seq, right, raw| StampedSameReport {
            generation: 1,
            received_at: now + Duration::from_millis(1),
            host_event_ns: seq * 1_000_000,
            delivery_sequence: seq,
            expires: now + Duration::from_millis(15),
            fields: SameReportFields {
                transport_sequence: seq as u32,
                right,
                raw_degrees_per_second: raw,
                trigger: GyroTriggerState::default(),
                motion_changed: true,
            },
        };
        let publish_at = now + Duration::from_millis(2);
        let owner_expires = now + Duration::from_millis(12);

        // Malformed right-stick or non-finite IMU rate is rejected before publication.
        source.publish_game_report(scope, make_report(1, [i16::MIN, 0], [1., 2., 3.]), owner_expires, publish_at);
        assert!(matched.take_same_game_report_with(&source, scope, publish_at, || publish_at).is_none());
        source.publish_game_report(scope, make_report(2, [0, 0], [f32::NAN, 0., 0.]), owner_expires, publish_at);
        assert!(matched.take_same_game_report_with(&source, scope, publish_at, || publish_at).is_none());

        // Game switch or revision/epoch mismatch neither receives nor consumes the current game's packet.
        source.publish_game_report(scope, make_report(3, [0, 0], [10., -20., 5.]), owner_expires, publish_at);
        for other in [
            GameReportScope { launch: (1, 2, 99, 10), ..scope },
            GameReportScope { launch: (1, 2, 42, 11), ..scope },
            GameReportScope { source_grant_epoch: 6, ..scope },
            GameReportScope { source_revision: 2, ..scope },
        ] {
            assert!(matched.take_same_game_report_with(&source, other, publish_at, || publish_at).is_none());
        }
        // Backdated read time cannot take the report; the live same-scope consumer still receives it once.
        assert!(matched.take_same_game_report_with(&source, scope, now + Duration::from_millis(1), || publish_at).is_none());
        let ok = matched.take_same_game_report_with(&source, scope, publish_at, || publish_at + Duration::from_millis(1)).unwrap();
        assert_eq!(ok.delivery_sequence, 3);
        assert!(matched.take_same_game_report_with(&source, scope, publish_at, || publish_at).is_none());

        // Backwards completion clock or expiry between take and completion fails closed.
        source.publish_game_report(scope, make_report(4, [0, 0], [1., 2., 3.]), owner_expires, publish_at);
        assert!(matched.take_same_game_report_with(&source, scope, publish_at, || publish_at - Duration::from_millis(1)).is_none());
        source.publish_game_report(scope, make_report(5, [0, 0], [1., 2., 3.]), owner_expires, publish_at);
        assert!(matched.take_same_game_report_with(&source, scope, publish_at, || owner_expires).is_none());

        // Witness drop (consumer proof loss) during handoff fails closed.
        source.publish_game_report(scope, make_report(6, [0, 0], [1., 2., 3.]), owner_expires, publish_at);
        let mut tag = Some(proof_tag);
        assert!(matched.take_same_game_report_with(&source, scope, publish_at, || {
            tag.take();
            publish_at
        }).is_none());
    }
}

/// Both source events are distinguished from the actual managed Deck raw
/// target. Keep kernel identity objects in memory only, never Debug/serialize.
#[derive(Clone, PartialEq, Eq)]
pub(super) struct Topology<R,E> {
    pub(super) raw: R,
    pub(super) gamepad: E,
    pub(super) paddles: E,
}

fn supports_motion_right_stick(value: &str) -> bool {
    let mut fields=value.split_ascii_whitespace();
    if fields.next()!=Some("as") {return false;}
    let Some(count)=fields.next().and_then(|n|n.parse::<usize>().ok())
        .filter(|n|(1..=512).contains(n)) else{return false;};
    let mut seen=HashSet::new();
    for field in fields {
        let Some(cap)=field.strip_prefix('"').and_then(|v|v.strip_suffix('"'))
            .filter(|v|!v.is_empty()&&v.bytes().all(|b|b.is_ascii_graphic()
                && b!=b'"'&&b!=b'\\')) else{return false;};
        if seen.len()>=count||!seen.insert(cap){return false;}
    }
    seen.len()==count&&seen.contains("Gyroscope:Center")&&seen.contains("Gamepad:Axis:RightStick")
}

pub(super) fn verified<R:Eq,E:Eq>(
    before:Topology<R,E>,after:&Topology<R,E>,same_target:bool,
    source_caps:&str,target_caps:&str,
)->Option<Topology<R,E>> {
    (same_target&&before==*after&&before.gamepad!=before.paddles
        &&supports_motion_right_stick(source_caps)&&supports_motion_right_stick(target_caps))
        .then_some(before)
}

pub(super) fn current(expected:u64,generation:Option<u64>,checked:Instant,expires:Instant,now:Instant)->bool {
    expected!=0&&generation==Some(expected)&&checked<=now&&now<expires
}

#[cfg(test)]
mod topology_tests {
    use super::*;
    use std::time::Duration;
    const CAPS:&str=r#"as 3 "Gyroscope:Center" "Gamepad:Axis:RightStick" "Accelerometer:Center""#;
    fn fixture()->Topology<(u64,u64),(u64,u64)> {
        Topology{raw:(1,2),gamepad:(3,4),paddles:(5,6)}
    }

    #[test]
    fn w52_odin_pad_identity_rejects_mixed_target_reused_nodes_and_capabilities() {
        let a=fixture();
        assert!(verified(a.clone(),&a,true,CAPS,CAPS).is_some());
        // A reused path/number is not the same device or sysfs parent.
        for b in [
            Topology{raw:(1,7),..a.clone()},
            Topology{gamepad:(3,7),..a.clone()},
            Topology{paddles:(5,7),..a.clone()},
        ] {assert!(verified(a.clone(),&b,true,CAPS,CAPS).is_none());}
        assert!(verified(a.clone(),&a,false,CAPS,CAPS).is_none());
        let alias=Topology{paddles:a.gamepad,..a.clone()};
        assert!(verified(alias.clone(),&alias,true,CAPS,CAPS).is_none());
        for caps in [
            r#"as 1 "Gyroscope:Center""#,
            r#"as 2 "Gyroscope:Center" "Gamepad:Axis:LeftStick""#,
            r#"as 3 "Gyroscope:Center" "Gamepad:Axis:RightStick""#,
            r#"as 3 "Gyroscope:Center" "Gamepad:Axis:RightStick" "Gyroscope:Center""#,
            r#"s "Gamepad:Axis:RightStick""#,
        ] {
            assert!(verified(a.clone(),&a,true,caps,CAPS).is_none());
            assert!(verified(a.clone(),&a,true,CAPS,caps).is_none());
        }
    }

    #[test]
    fn w52_odin_pad_identity_lease_never_matches_old_or_future_reader() {
        let at=Instant::now();let end=at+Duration::from_millis(200);
        assert!(current(7,Some(7),at,end,at));
        assert!(!current(7,Some(8),at,end,at));
        assert!(!current(7,None,at,end,at));
        assert!(!current(0,Some(0),at,end,at));
        assert!(!current(7,Some(7),at,end,end));
        assert!(!current(7,Some(7),at,end,at-Duration::from_millis(1)));
    }
}
