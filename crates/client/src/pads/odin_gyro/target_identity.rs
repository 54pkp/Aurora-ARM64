//! Metadata from the already-open and verified managed HID reader. It is
//! neither a motion sample nor a game-side consumer/foreground grant.
use crate::pads::deck_uhid_identity::{DeckBinding, DeckHidraw, DeckTarget};
use std::{sync::{Arc, Weak, atomic::{AtomicBool, Ordering}}, time::Instant};

pub(super) struct ReaderSource {
    pub(super) generation: u64,
    raw: DeckHidraw,
    target: DeckTarget,
    live: AtomicBool,
}

impl ReaderSource {
    // Only called after the managed Reader's existing exact native open and
    // metadata/owner checks. No new filesystem query or input observation.
    pub(super) fn new(generation: u64, raw: DeckHidraw, target: DeckTarget) -> Arc<Self> {
        Arc::new(Self { generation, raw, target, live: AtomicBool::new(true) })
    }

    pub(super) fn same_target(&self, target: &DeckTarget) -> bool {
        &self.target == target
    }

    pub(super) fn is_live(&self, generation: u64) -> bool {
        generation != 0 && self.generation == generation && self.live.load(Ordering::Acquire)
    }

    pub(super) fn retire(&self) {
        self.live.store(false, Ordering::Release);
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
}
