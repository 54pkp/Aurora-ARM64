//! Presentation-only provenance of an already open Linux gamepad.
//! Never changes ConnectionKind, ordering, calibration or routing. No raw
//! input reads, new device opens, private serials or extra polling.
use std::time::{Duration, Instant};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum TransportOrigin {
    #[default]
    Unknown,
    Virtual,
    Usb,
    Bluetooth,
}

// Larger than the existing 500/800 ms discovery intervals, but bounded even
// if the worker stops while a cached UI snapshot survives.
const MAX_AGE: Duration = Duration::from_millis(1200);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Observation {
    origin: TransportOrigin,
    checked_at: Instant,
}

impl Observation {
    pub fn current_at(self, now: Instant) -> TransportOrigin {
        if now.checked_duration_since(self.checked_at).is_some_and(|age| age < MAX_AGE) {
            self.origin
        } else {
            TransportOrigin::Unknown
        }
    }
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn numbered(name: &str, prefix: &str) -> bool {
    name.strip_prefix(prefix).is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn classify(input: &std::path::Path, bus: Option<u16>, usb_parent: bool, bt_parent: bool) -> TransportOrigin {
    use std::path::Path;
    if input.parent() == Some(Path::new("/sys/devices/virtual/input"))
        && input.file_name().and_then(|n| n.to_str()).is_some_and(|n| numbered(n, "input"))
    {
        // This exact kernel virtual input endpoint is authoritative even
        // when a creator advertises BUS_USB, the name or a vendor/product.
        return TransportOrigin::Virtual;
    }
    if !input.starts_with("/sys/devices") || input.starts_with("/sys/devices/virtual") {
        return TransportOrigin::Unknown;
    }
    match (bus, usb_parent, bt_parent) {
        (Some(5), _, true) => TransportOrigin::Bluetooth,
        (Some(3), true, false) => TransportOrigin::Usb,
        _ => TransportOrigin::Unknown,
    }
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
mod native {
    use super::*;
    use std::{
        fs::{self, File, Metadata},
        io::Read,
        os::unix::fs::{FileTypeExt, MetadataExt},
        path::{Path, PathBuf},
    };

    #[derive(Clone, Debug, PartialEq, Eq)]
    struct Identity {
        node: (u64, u64, u64),
        event: PathBuf,
        event_stamp: (u64, u64),
        input: PathBuf,
        input_stamp: (u64, u64),
    }

    fn char_stamp(meta: Metadata) -> Option<(u64, u64, u64)> {
        meta.file_type().is_char_device().then(|| (meta.dev(), meta.ino(), meta.rdev()))
    }

    fn small_text(path: &Path) -> Option<String> {
        let mut text = String::new();
        File::open(path).ok()?.take(128).read_to_string(&mut text).ok()?;
        (text.len() < 128).then_some(text)
    }

    fn witness(path: &Path, input_at_open: &Path, opened_fd: Option<&File>) -> Option<Identity> {
        let name = path.file_name()?.to_str()?;
        if path.parent()? != Path::new("/dev/input") || !numbered(name, "event") {
            return None;
        }
        let node = char_stamp(fs::symlink_metadata(path).ok()?)?;
        if let Some(file) = opened_fd
            && char_stamp(file.metadata().ok()?)? != node
        {
            return None;
        }
        let class = Path::new("/sys/class/input").join(name);
        let event = class.canonicalize().ok()?;
        let input = class.join("device").canonicalize().ok()?;
        if input.as_path() != input_at_open || !input.starts_with("/sys/devices")
            || event.parent()? != input.as_path() || event.file_name()?.to_str()? != name
            || !numbered(input.file_name()?.to_str()?, "input")
        {
            return None;
        }
        let event_meta = fs::metadata(&event).ok()?;
        let input_meta = fs::metadata(&input).ok()?;
        if !event_meta.is_dir() || !input_meta.is_dir() { return None; }
        let number = small_text(&class.join("dev"))?;
        let (major, minor) = number.trim().split_once(':')?;
        if major.parse::<u32>().ok()? != libc::major(node.2)
            || minor.parse::<u32>().ok()? != libc::minor(node.2)
        {
            return None;
        }
        Some(Identity {
            node, event, event_stamp: (event_meta.dev(), event_meta.ino()),
            input, input_stamp: (input_meta.dev(), input_meta.ino()),
        })
    }

    fn inspect(path: &Path, input_at_open: Option<&Path>, opened_fd: Option<&File>) -> Option<(Identity, TransportOrigin)> {
        let input_at_open = input_at_open?;
        let first = witness(path, input_at_open, opened_fd)?;
        // Only the public input bus ID and bounded subsystem ancestry, not
        // name/phys/uniq/serial, event contents or any HID/USB device open.
        let bus = small_text(&first.input.join("id/bustype"))
            .and_then(|s| u16::from_str_radix(s.trim(), 16).ok());
        let mut usb = false;
        let mut bt = false;
        if !first.input.starts_with("/sys/devices/virtual") {
            for ancestor in first.input.ancestors().take(24)
                .take_while(|p| p.starts_with("/sys/devices"))
            {
                if let Ok(subsystem) = ancestor.join("subsystem").canonicalize() {
                    usb |= subsystem == Path::new("/sys/bus/usb");
                    bt |= subsystem == Path::new("/sys/class/bluetooth")
                        || subsystem == Path::new("/sys/bus/bluetooth");
                }
            }
        }
        let origin = classify(&first.input, bus, usb, bt);
        // Recheck complete node and sysfs identity after classification.
        (witness(path, input_at_open, opened_fd)? == first).then_some((first, origin))
    }

    /// An inventory witness only. Never opens an input device, reads events,
    /// exposes its path/stamps, or grants an input/output capability.
    #[derive(Clone, PartialEq, Eq)]
    pub(crate) struct EventEndpoint(Identity);

    pub(crate) fn event_endpoint(path: &Path, input: &Path) -> Option<EventEndpoint> {
        let before = witness(path, input, None)?;
        (witness(path, input, None)? == before).then_some(EventEndpoint(before))
    }

    #[derive(Default)]
    pub(crate) struct Binding {
        identity: Option<Identity>,
        observation: Option<Observation>,
        // Some SDL inventory bindings only have a verified path, not an open
        // evdev fd. They remain valid presentation provenance, never a
        // confirmed source-reader match.
        fd_backed: bool,
    }

    impl Clone for Binding {
        fn clone(&self) -> Self {
            // Inventory snapshots keep the presentation observation. They
            // must not clone the independent proof of an owning open fd.
            Self { identity:self.identity.clone(),observation:self.observation,fd_backed:false }
        }
    }

    impl std::fmt::Debug for Binding {
        fn fmt(&self,f:&mut std::fmt::Formatter<'_>)->std::fmt::Result {
            f.debug_struct("Binding").field("observation",&self.observation)
                .field("fd_backed",&self.fd_backed).finish_non_exhaustive()
        }
    }

    impl Binding {
        /// Called inside an existing scan, after successful real input open.
        pub(crate) fn opened(path: &Path, input: Option<&Path>, fd: Option<&File>, now: Instant) -> Self {
            let Some((identity, origin)) = inspect(path, input, fd) else { return Self::default(); };
            Self { identity: Some(identity), observation: Some(Observation { origin, checked_at: now }),
                fd_backed: fd.is_some() }
        }

        pub(crate) fn refresh(&mut self, path: &Path, input: Option<&Path>, fd: Option<&File>, now: Instant) {
            // An uncertain/missing or recycled endpoint cannot acquire a new
            // identity on a stale handle. Only a new real open may rebind.
            if self.identity.is_none() { return; }
            // An inventory-only handle cannot acquire a descriptor witness
            // on refresh; loss likewise retires the stronger proof.
            self.fd_backed &= fd.is_some();
            self.accept(inspect(path, input, fd), now);
        }

        fn accept(&mut self, next: Option<(Identity, TransportOrigin)>, now: Instant) {
            let Some((current, origin)) = next else { self.retire(); return; };
            if self.identity.as_ref() != Some(&current) { self.retire(); return; }
            self.observation = Some(Observation { origin, checked_at: now });
        }

        pub(crate) fn retire(&mut self) {
            self.identity = None;
            self.observation = None;
            self.fd_backed = false;
        }

        pub(crate) fn observation(&self) -> Option<Observation> { self.observation }

        /// A live SDL handle with an exact event path can prove inventory
        /// identity, not evdev fd ownership. Recycled bindings stay retired.
        pub(crate) fn sdl_platform_event(&self, path: &Path, now: Instant) -> Option<EventEndpoint> {
            let identity = self.identity.as_ref()?;
            let age = now.checked_duration_since(self.observation?.checked_at)?;
            (age < MAX_AGE && path.parent() == Some(Path::new("/dev/input"))
                && path.file_name() == identity.event.file_name()
                && identity.input.starts_with("/sys/devices/platform"))
                .then(|| EventEndpoint(identity.clone()))
        }

        /// Compare a currently FD-backed input binding against an opaque
        /// source inventory witness. No new I/O or identity disclosure.
        pub(crate) fn matches_open_endpoint(&self, endpoint: &EventEndpoint, now: Instant) -> bool {
            self.fd_backed && self.identity.as_ref() == Some(&endpoint.0)
                && self.observation.is_some_and(|seen|
                    now.checked_duration_since(seen.checked_at).is_some_and(|age| age < MAX_AGE))
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        #[test]
        fn w50_transport_recycled_event_and_missing_identity_retire_irreversibly() {
            let at = Instant::now();
            let identity = Identity {
                node: (1, 2, 3), event: "/sys/devices/virtual/input/input9/event9".into(),
                event_stamp: (4, 5), input: "/sys/devices/virtual/input/input9".into(),
                input_stamp: (4, 6),
            };
            let make = || Binding { identity: Some(identity.clone()), observation: None, fd_backed: true };
            let mut b = make();
            b.accept(Some((identity.clone(), TransportOrigin::Virtual)), at);
            let witnessed = EventEndpoint(identity.clone());
            assert!(b.matches_open_endpoint(&witnessed, at));
            // A path-only SDL inventory witness must not become an fd receipt.
            let physical_input = PathBuf::from("/sys/devices/platform/test/input/input9");
            let mut physical = identity.clone();
            physical.event = physical_input.join("event9");
            physical.input = physical_input;
            let mut sdl = Binding { identity: Some(physical.clone()), observation: None, fd_backed: false };
            sdl.accept(Some((physical.clone(), TransportOrigin::Unknown)), at);
            let node = EventEndpoint(physical);
            assert!(sdl.sdl_platform_event(Path::new("/dev/input/event9"), at).as_ref() == Some(&node));
            assert!(!sdl.matches_open_endpoint(&node, at));
            assert!(sdl.sdl_platform_event(Path::new("/dev/input/event8"), at).is_none());
            assert!(sdl.sdl_platform_event(Path::new("/dev/hidraw9"), at).is_none());
            assert!(sdl.sdl_platform_event(Path::new("/dev/input/event9"), at + MAX_AGE).is_none());
            assert!(b.sdl_platform_event(Path::new("/dev/input/event9"), at).is_none()); // virtual
            sdl.retire();
            assert!(sdl.sdl_platform_event(Path::new("/dev/input/event9"), at).is_none());

            let copied=b.clone();
            assert_eq!(copied.observation(),b.observation());
            assert!(!copied.matches_open_endpoint(&witnessed,at),"inventory copy owns no fd");
            assert!(!format!("{b:?}").contains("/sys/"));
            assert!(!b.matches_open_endpoint(&witnessed, at + MAX_AGE));
            assert!(!b.matches_open_endpoint(&witnessed, at - Duration::from_millis(1)));
            let mut only_metadata = make();
            only_metadata.fd_backed = false;
            only_metadata.accept(Some((identity.clone(), TransportOrigin::Virtual)), at);
            assert!(!only_metadata.matches_open_endpoint(&witnessed, at));
            assert_eq!(b.observation().unwrap().current_at(at), TransportOrigin::Virtual);
            // Same event number and path but a different kernel inode.
            let recycled = Identity { event_stamp: (4, 7), ..identity.clone() };
            b.accept(Some((recycled, TransportOrigin::Virtual)), at);
            assert!(b.observation().is_none());
            b.accept(Some((identity.clone(), TransportOrigin::Virtual)), at);
            assert!(b.observation().is_none(), "retired receipt cannot resurrect");
            assert!(!b.matches_open_endpoint(&witnessed, at));
            let mut b = make();
            b.accept(None, at);
            assert!(b.observation().is_none());
            b.accept(Some((identity, TransportOrigin::Virtual)), at);
            assert!(b.observation().is_none());
        }

        #[test]
        fn w50_invalid_event_paths_never_read_sysfs_or_rebind() {
            let at = Instant::now();
            let fake = Path::new("/dev/input/event-other");
            let kernel = Path::new("/sys/devices/virtual/input/input9");
            let mut b = Binding::opened(fake, Some(kernel), None, at);
            assert!(b.observation().is_none());
            b.refresh(Path::new("/dev/input/event9"), Some(kernel), None, at);
            assert!(b.observation().is_none(), "retired binding cannot gain another endpoint");
        }
    }
}
#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
pub(super) use native::{Binding, EventEndpoint, event_endpoint};

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    #[test]
    fn w50_virtual_provenance_requires_exact_kernel_parent_not_reported_bus() {
        let virtual_input = Path::new("/sys/devices/virtual/input/input27");
        assert_eq!(classify(virtual_input, Some(3), false, false), TransportOrigin::Virtual);
        assert_eq!(classify(virtual_input, Some(5), false, false), TransportOrigin::Virtual);
        assert_eq!(classify(virtual_input, None, false, false), TransportOrigin::Virtual);
        for fake in ["/sys/devices/virtual/input/input",
            "/sys/devices/virtual/input/input27/event3", "/sys/devices/virtual/misc/uhid/input27",
            "/sys/devices/platform/input27", "/sys/devices/virtual/input_fake/input27"] {
            assert_eq!(classify(Path::new(fake), Some(3), false, false), TransportOrigin::Unknown);
        }
        let physical = Path::new("/sys/devices/platform/usb1/controller/input/input2");
        assert_eq!(classify(physical, Some(3), false, false), TransportOrigin::Unknown);
        assert_eq!(classify(physical, Some(3), true, false), TransportOrigin::Usb);
        assert_eq!(classify(physical, Some(3), true, true), TransportOrigin::Unknown);
        assert_eq!(classify(physical, Some(5), true, false), TransportOrigin::Unknown);
        assert_eq!(classify(physical, Some(5), true, true), TransportOrigin::Bluetooth);
        assert_eq!(classify(physical, None, true, false), TransportOrigin::Unknown);
    }

    #[test]
    fn w50_transport_receipt_ages_out_and_rejects_future_clock() {
        let start = Instant::now();
        let proof = Observation { origin: TransportOrigin::Virtual, checked_at: start };
        assert_eq!(proof.current_at(start), TransportOrigin::Virtual);
        assert_eq!(proof.current_at(start+Duration::from_millis(1199)), TransportOrigin::Virtual);
        assert_eq!(proof.current_at(start+MAX_AGE), TransportOrigin::Unknown);
        assert_eq!(proof.current_at(start-Duration::from_millis(1)), TransportOrigin::Unknown);
    }
}
