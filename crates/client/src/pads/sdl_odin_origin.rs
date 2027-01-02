//! Host inventory only. A physical SDL event can match the InputPlumber composite's
//! actual source; its virtual Deck target is a different node. Neither is a guest route.
use std::sync::{Arc, Weak};
use std::time::{Duration, Instant};

const TTL: Duration = Duration::from_millis(1800);

/// Reusable host-side observation for this exact detected controller. A snapshot
/// cannot keep the proof alive after disconnect, reprobe, worker exit or expiry.
#[derive(Clone, Debug)]
pub struct SdlOdinSourceObservation {
    owner: Weak<()>,
    checked: Instant,
}

impl PartialEq for SdlOdinSourceObservation {
    fn eq(&self, other: &Self) -> bool {
        self.checked == other.checked && self.owner.ptr_eq(&other.owner)
    }
}

impl SdlOdinSourceObservation {
    pub fn is_current(&self) -> bool {
        self.at(Instant::now())
    }

    fn at(&self, now: Instant) -> bool {
        self.owner.strong_count() != 0
            && now
                .checked_duration_since(self.checked)
                .is_some_and(|age| age < TTL)
    }
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
#[derive(Default)]
struct Grant(Option<(Arc<()>, Instant)>);

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
impl Grant {
    fn update(&mut self, proven: bool, checked: Instant, now: Instant) {
        let fresh = |sample| {
            now.checked_duration_since(sample)
                .is_some_and(|age| age < TTL)
        };
        if !proven || !fresh(checked) {
            self.0 = None;
            return;
        }
        // The Tracker retires this grant before a selection changes. On a
        // successful refresh of the same live connection, keep existing
        // snapshots usable until their own deadline, not the new sample's.
        if let Some((_, previous)) = &mut self.0
            && fresh(*previous)
            && *previous <= checked
        {
            *previous = checked;
        } else {
            self.0 = Some((Arc::new(()), checked));
        }
    }

    fn observation(&self, now: Instant) -> Option<SdlOdinSourceObservation> {
        let (token, checked) = self.0.as_ref()?;
        let observation = SdlOdinSourceObservation {
            owner: Arc::downgrade(token),
            checked: *checked,
        };
        observation.at(now).then_some(observation)
    }
}


/// A Deck target or a backend name does not prove that SDL's joystick inputs
/// are physical. Never use this display-only classification to route input.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LocalButtonOrigin { OdinHandheld, PhysicalController }

pub fn local_button_origin(odin: Option<&SdlOdinSourceObservation>,
    transport: Option<super::transport_origin::Observation>) -> Option<LocalButtonOrigin> {
    let now=Instant::now();
    local_origin_kind(odin.is_some_and(|p|p.at(now)), transport.map(|p|p.current_at(now)))
}

fn local_origin_kind(signed: bool, transport: Option<super::transport_origin::TransportOrigin>)
    -> Option<LocalButtonOrigin> {
    use super::transport_origin::TransportOrigin::*;
    match (signed, transport) {
        // Inconsistent sources do not combine into a new capability.
        (_, Some(Virtual)) => None,
        (true, _) => Some(LocalButtonOrigin::OdinHandheld),
        (false, Some(Usb|Bluetooth)) => Some(LocalButtonOrigin::PhysicalController),
        _ => None,
    }
}

#[cfg(test)]
#[test]
fn local_layout_requires_positive_physical_evidence_not_a_guest_or_unknown_transport() {
    use super::transport_origin::TransportOrigin::*;
    for t in [None,Some(Unknown),Some(Virtual)] {assert_eq!(local_origin_kind(false,t),None);}
    for t in [Usb,Bluetooth] {assert_eq!(local_origin_kind(false,Some(t)),Some(LocalButtonOrigin::PhysicalController));}
    assert_eq!(local_origin_kind(true,Some(Unknown)),Some(LocalButtonOrigin::OdinHandheld));
    assert_eq!(local_origin_kind(true,Some(Virtual)),None);
}

// Observe the same kernel endpoint on the enumerated instance before SDL_OpenGamepad
// and on the returned, connected SDL handle afterwards. A path string alone is not
// evidence if eventN or the SDL instance changed during open.
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
pub(super) fn fenced_open<E: Eq>(
    expected: u32,
    actual: Option<u32>,
    connected: bool,
    before: Option<&E>,
    after: Option<&E>,
) -> bool {
    expected != 0 && actual == Some(expected) && connected && before.is_some() && before == after
}

// Put both exact SourceDevicePaths queries inside the same before/after
// TargetDevices and unique-owner fence already enforced by deck_target_with.
// No object suffix or target name is interpreted as an event or hidraw path.
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn proven<E: Eq>(
    current: &E,
    endpoints: impl Fn() -> Option<(E, E, String, String)>,
    query: impl Fn(&[&str]) -> Option<String>,
) -> bool {
    use std::cell::Cell;
    const COMPOSITE: &str = "/org/shadowblip/InputPlumber/CompositeDevice0";
    const IFACE: &str = "org.shadowblip.Input.CompositeDevice";
    let Some(before) = endpoints() else {
        return false;
    };
    if current != &before.0 || before.0 == before.1 {
        return false;
    }
    let reads = Cell::new(0usize);
    let verified = super::deck_uhid_identity::deck_target_with(|args| {
        let result = query(args)?;
        if let ["get-property", owner, COMPOSITE, IFACE, "TargetDevices"] = args {
            let paths = query(&["get-property", owner, COMPOSITE, IFACE, "SourceDevicePaths"])?;
            if !super::odin_gyro::evidence::matched_sources(&paths, &before.2, &before.3) {
                return None;
            }
            reads.set(reads.get() + 1);
        }
        Some(result)
    });
    verified.is_some() && reads.get() == 2 && endpoints().as_ref() == Some(&before)
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
pub(super) mod native {
    use super::*;
    use crate::pads::{
        platform::{inputplumber_read, named_platform_event},
        transport_origin::{EventEndpoint, event_endpoint},
    };
    use std::path::Path;

    fn endpoints() -> Option<(EventEndpoint, EventEndpoint, String, String)> {
        let node = |name| {
            let (event, input) =
                named_platform_event(Path::new("/sys/class/input"), Path::new("/dev/input"), name)?;
            Some((event_endpoint(&event, &input)?, event.to_str()?.to_owned()))
        };
        let (pad, pad_path) = node("AYN Odin3 Gamepad")?;
        let (paddles, paddles_path) = node("gpio-keys-paddles")?;
        Some((pad, paddles, pad_path, paddles_path))
    }

    pub(in crate::pads) fn verify(endpoint: EventEndpoint) -> bool {
        proven(&endpoint, endpoints, inputplumber_read)
    }
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
mod tracking {
    use super::*;
    use std::sync::mpsc::{self, Receiver, TryRecvError};
    type Key<E> = (u32, u32, E);

    pub(in crate::pads) struct Tracker<E> {
        selected: Option<Key<E>>,
        grant: Grant,
        last: Option<Instant>,
        pending: Option<(Receiver<bool>, Instant, bool)>,
    }

    impl<E> Default for Tracker<E> {
        fn default() -> Self {
            Self {
                selected: None,
                grant: Grant::default(),
                last: None,
                pending: None,
            }
        }
    }

    impl<E: Clone + Eq + Send + 'static> Tracker<E> {
        pub(in crate::pads) fn clear(&mut self) {
            self.selected = None;
            self.grant = Grant::default();
            self.last = None;
            // Drain an old worker instead of spawning unbounded probes on hotplug.
            // It may finish but can never assign an old answer to a new connection.
            if let Some((_, _, eligible)) = &mut self.pending {
                *eligible = false;
            }
        }

        pub(in crate::pads) fn disconnect(&mut self, instance: u32, connection: u32) {
            if self
                .selected
                .as_ref()
                .is_some_and(|k| (k.0, k.1) == (instance, connection))
            {
                self.clear();
            }
        }

        pub(in crate::pads) fn scan(
            &mut self,
            candidate: Option<Key<E>>,
            now: Instant,
            verify: impl FnOnce(E) -> bool + Send + 'static,
        ) {
            if self.selected != candidate {
                self.clear();
                self.selected = candidate;
            }
            if let Some((rx, started, eligible)) = &self.pending {
                let result = match rx.try_recv() {
                    Ok(result) => result,
                    Err(TryRecvError::Disconnected) => false,
                    Err(TryRecvError::Empty) => return,
                };
                if *eligible {
                    self.grant.update(result, *started, now);
                }
                self.pending = None;
            }
            let Some((_, _, event)) = &self.selected else {
                return;
            };
            if self
                .last
                .is_some_and(|last| now.saturating_duration_since(last) < Duration::from_secs(1))
            {
                return;
            }
            self.last = Some(now);
            let endpoint = event.clone();
            let (tx, rx) = mpsc::channel();
            if std::thread::Builder::new()
                .name("odin-sdl-source-proof".into())
                .spawn(move || {
                    let _ = tx.send(verify(endpoint));
                })
                .is_ok()
            {
                self.pending = Some((rx, now, true));
            } else {
                self.grant = Grant::default();
            }
        }

        pub(in crate::pads) fn observation(
            &self,
            instance: u32,
            connection: u32,
        ) -> Option<SdlOdinSourceObservation> {
            let key = self.selected.as_ref()?;
            if (instance, connection) != (key.0, key.1) {
                return None;
            }
            self.grant.observation(Instant::now())
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        #[test]
        fn m57f_same_named_external_and_odin_replug_keep_independent_origin_and_button_rows() {
            use crate::pads::sdl_mapping::{LocalButtonReader, opened_button_rows, fenced_button_read};
            use crate::pads::transport_origin::TransportOrigin;
            let now = Instant::now();
            let mut odin = Tracker::default();
            odin.selected = Some((7, 41, 3u64));
            odin.grant.update(true, now, now);
            let source = odin.observation(7, 41).unwrap();
            assert_eq!(local_origin_kind(source.at(now), None), Some(LocalButtonOrigin::OdinHandheld));
            assert_eq!(local_origin_kind(odin.observation(8, 42).is_some(), Some(TransportOrigin::Usb)),
                Some(LocalButtonOrigin::PhysicalController));
            let a = "03000000790000000600000010010000,Synthetic Same Name,south:b1,east:b0,west:b3,north:b2,leftshoulder:b5,rightshoulder:b4,";
            let b = "03000000790000000700000010010000,Synthetic Same Name,a:b0,b:b1,x:b2,y:b3,leftshoulder:b4,rightshoulder:b5,";
            let a_rows = opened_button_rows(a, |_| true);
            let b_rows = opened_button_rows(b, |_| true);
            let mut a_reader = LocalButtonReader::default();
            let mut b_reader = LocalButtonReader::default();
            // Enumeration is external-first; no ordinal or name is supplied
            // to source issuance or either opened handle read.
            let rb = b_reader.sample("external:8",42,now,||fenced_button_read(8,||Some(8),||Some(b_rows.clone()))).unwrap();
            let ra = a_reader.sample("odin:7",41,now,||fenced_button_read(7,||Some(7),||Some(a_rows.clone()))).unwrap();
            assert_eq!(ra.buttons(), Some(a_rows.as_slice()));
            assert_eq!(rb.buttons(), Some(b_rows.as_slice()));
            assert!(!ra.belongs_to("external:8"));
            assert!(!rb.belongs_to("odin:7"));

            // Actual disconnect retires the origin and drops its reader; the
            // same SDL ID may reappear but receives an independent connection.
            odin.disconnect(7,41);
            drop(a_reader);
            assert!(!source.at(now));
            assert!(ra.buttons().is_none());
            assert_eq!(rb.buttons(), Some(b_rows.as_slice()));
            odin.selected=Some((7,43,3));
            odin.grant.update(true, now, now);
            assert!(odin.observation(7,41).is_none());
            assert!(odin.observation(7,43).unwrap().at(now));
            let mut anew = LocalButtonReader::default();
            let fresh = anew.sample("odin:7",43,now,||fenced_button_read(7,||Some(7),||Some(a_rows.clone()))).unwrap();
            assert!(fresh.matches("odin:7",43) && !fresh.matches("odin:7",41));
            assert_eq!(fresh.buttons(), Some(a_rows.as_slice()));
            assert_eq!(rb.buttons(), Some(b_rows.as_slice()));
            assert_eq!(local_origin_kind(true,Some(TransportOrigin::Virtual)),None);
        }

        #[test]
        fn m48x_same_endpoint_refresh_preserves_only_the_original_snapshot_lifetime() {
            use crate::pads::transport_origin::TransportOrigin;
            let at = Instant::now();
            let key = (7, 41, 3u64);
            let mut t = Tracker::default();
            t.selected = Some(key);
            t.grant.update(true, at, at);
            let before = t.grant.observation(at).unwrap();

            let checked = at + Duration::from_secs(1);
            let published = checked + Duration::from_millis(25);
            let (tx, rx) = mpsc::channel();
            tx.send(true).unwrap();
            t.pending = Some((rx, checked, true));
            t.last = Some(checked);
            t.scan(Some(key), published, |_| unreachable!());
            let refreshed = t.grant.observation(published).unwrap();
            assert_eq!(
                local_origin_kind(before.at(published), Some(TransportOrigin::Unknown)),
                Some(LocalButtonOrigin::OdinHandheld),
                "a successful probe must not revoke an unexpired snapshot of the same source"
            );
            assert!(before.at(at + TTL - Duration::from_millis(1)));
            assert!(!before.at(at + TTL), "refresh does not renew old snapshots");
            assert!(refreshed.at(at + TTL));
            assert_eq!(local_origin_kind(refreshed.at(published), Some(TransportOrigin::Virtual)), None);

            let (tx, rx) = mpsc::channel();
            tx.send(false).unwrap();
            let revoked = published + Duration::from_millis(50);
            t.pending = Some((rx, revoked, true));
            t.last = Some(revoked);
            t.scan(Some(key), revoked, |_| unreachable!());
            assert!(!before.at(revoked));
            assert!(!refreshed.at(revoked));
            assert!(t.grant.observation(revoked).is_none());
        }

        #[test]
        fn m48x_ambiguous_enumeration_does_not_restore_inflight_proof_when_the_same_key_returns() {
            let at = Instant::now();
            let key = (7, 41, 3u64);
            let mut t = Tracker::default();
            t.selected = Some(key);
            t.grant.update(true, at, at);
            let before = t.grant.observation(at).unwrap();
            let (old_tx, old_rx) = mpsc::channel();
            t.pending = Some((old_rx, at, true));

            // The enumeration call passes None when two entries point to the
            // same source path; losing uniqueness invalidates the old worker.
            let later = at + Duration::from_millis(500);
            t.scan(None, later, |_| unreachable!());
            assert!(!before.at(later));
            t.scan(Some(key), later, |_| unreachable!());
            assert!(t.grant.observation(later).is_none());
            old_tx.send(true).unwrap();
            t.last = Some(later);
            t.scan(Some(key), later, |_| unreachable!());
            assert!(t.grant.observation(later).is_none(), "late answer cannot re-sign the reselected key");

            let (new_tx, new_rx) = mpsc::channel();
            new_tx.send(true).unwrap();
            t.pending = Some((new_rx, later, true));
            t.scan(Some(key), later, |_| unreachable!());
            let new = t.grant.observation(later).unwrap();
            assert!(new.at(later));
            assert!(!before.at(later));
            t.disconnect(key.0, key.1);
            assert!(!new.at(later));
        }

        #[test]
        fn w52_sdl_odin_source_disconnect_and_inflight_replug_are_fail_closed() {
            let at = Instant::now();
            let mut t = Tracker::default();
            t.selected = Some((7, 41, 3u64));
            t.grant.update(true, at, at);
            let before = t.observation(7, 41).unwrap();
            assert!(t.observation(7, 42).is_none());
            let (tx, rx) = mpsc::channel();
            t.pending = Some((rx, at, true));
            // Reuse the SDL id and event; the allocated connection is new.
            // A late true result from the old worker must not revive either.
            t.scan(Some((7, 42, 3)), at, |_| unreachable!());
            assert!(!before.at(at));
            tx.send(true).unwrap();
            t.last = Some(at);
            t.scan(Some((7, 42, 3)), at, |_| unreachable!());
            assert!(t.observation(7, 42).is_none());
            t.grant.update(true, at, at);
            let new = t.observation(7, 42).unwrap();
            t.disconnect(7, 41);
            assert!(new.at(at));
            t.disconnect(7, 42);
            assert!(!new.at(at));
        }
    }
}
#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
pub(super) use tracking::Tracker;

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;
    const OWNER: &str = ":1.27";
    const C: &str = "/org/shadowblip/InputPlumber/CompositeDevice0";
    const O: &str = "/org/shadowblip/InputPlumber/";
    const PAD: &str = "/dev/input/event17";
    const PADDLES: &str = "/dev/input/event39";

    fn query(args: &[&str]) -> Option<String> {
        match args {
            ["call", ..] => Some(format!("s \"{OWNER}\"")),
            ["get-property", OWNER, C, _, "Name"] => Some(r#"s "AYN Odin 3""#.into()),
            ["get-property", OWNER, C, _, "TargetDevices"] => {
                Some(format!(r#"ao 3 "{O}k" "{O}m" "{O}g""#))
            }
            ["get-property", OWNER, C, _, "SourceDevicePaths"] => Some(format!(
                r#"as 3 "{PAD}" "{PADDLES}" "/dev/fastrpc-adsp-secure""#
            )),
            ["get-property", OWNER, object, _, "DeviceType"] => match object.strip_prefix(O)? {
                "k" => Some(r#"s "keyboard""#.into()),
                "m" => Some(r#"s "mouse""#.into()),
                "g" => Some(r#"s "deck-uhid""#.into()),
                _ => None,
            },
            _ => None,
        }
    }

    #[test]
    fn w52_sdl_odin_source_requires_same_open_instance_and_kernel_endpoint() {
        assert!(fenced_open(3, Some(3), true, Some(&11), Some(&11)));
        assert!(!fenced_open(3, Some(3), true, Some(&11), Some(&12)));
        assert!(!fenced_open(3, Some(4), true, Some(&11), Some(&11)));
        assert!(!fenced_open(3, None, true, Some(&11), Some(&11)));
        assert!(!fenced_open(3, Some(3), false, Some(&11), Some(&11)));
        assert!(!fenced_open::<u64>(3, Some(3), true, None, None));
    }

    fn fixture() -> Option<(u64, u64, String, String)> {
        Some((11, 15, PAD.into(), PADDLES.into()))
    }

    #[test]
    fn w52_sdl_odin_source_requires_actual_endpoint_and_same_owner_target_set() {
        assert!(proven(&11, fixture, query));
        assert!(!proven(&15, fixture, query)); // a paddle is not the physical gamepad
        assert!(!proven(&99, fixture, query)); // a virtual target is not the physical source
        let asks = Cell::new(0);
        assert!(!proven(&11, fixture, |args| {
            if args.last() == Some(&"SourceDevicePaths") {
                asks.set(asks.get() + 1);
                if asks.get() == 2 {
                    return Some(r#"as 0"#.into());
                }
            }
            query(args)
        }));
        assert!(!proven(&11, fixture, |args| {
            if args.last() == Some(&"TargetDevices") {
                Some(format!(r#"ao 3 "{O}m" "{O}g" "{O}g""#))
            } else {
                query(args)
            }
        }));
        let reads = Cell::new(0);
        assert!(!proven(&11, fixture, |args| {
            if args[0] == "call" {
                reads.set(reads.get() + 1);
                if reads.get() == 2 {
                    return Some(r#"s ":1.28""#.into());
                }
            }
            query(args)
        }));
    }

    #[test]
    fn w52_sdl_odin_source_rejects_recycled_nodes_and_retires_snapshots() {
        let n = Cell::new(0);
        assert!(!proven(
            &11,
            || {
                let mut e = fixture()?;
                n.set(n.get() + 1);
                if n.get() == 2 {
                    e.0 = 12;
                }
                Some(e)
            },
            query
        ));
        let t = Instant::now();
        let mut grant = Grant::default();
        grant.update(true, t, t);
        let old = grant.observation(t).unwrap();
        assert!(old.at(t));
        assert!(!old.at(t + TTL));
        assert!(!old.at(t - Duration::from_millis(1)));
        grant.update(false, t, t);
        assert!(!old.at(t));
        grant.update(true, t, t);
        assert!(!old.at(t)); // previous connection cannot resurrect
        let live = grant.observation(t).unwrap();
        drop(grant);
        assert!(!live.at(t));
    }
}
