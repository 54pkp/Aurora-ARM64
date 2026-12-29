//! Read-only adapters for administrator-provisioned, independently signed sources.
use super::managed::{Contact, Lookup, Peer, ReadPort, Readback, Ticket, READER_CONTRACT};
use super::{Channel, ManagedStatus, Observation, Target, CACHE_MAX_AGE, TIMEOUT};
use std::sync::mpsc::{Receiver, TryRecvError};
use std::time::{Duration, Instant};

const PROBE_INTERVAL: Duration = Duration::from_secs(1);
const UNAVAILABLE_INTERVAL: Duration = Duration::from_secs(5);
const INSTALLED_OS_MAX_AGE: Duration = Duration::from_secs(20);

/// Facts observed from the running system, never a managed update receipt.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct InstalledOs {
    pub(super) version: String,
    pub(super) image: Option<InstalledImage>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct InstalledImage {
    pub(super) tag: String,
    pub(super) reference: String,
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
mod installed {
    use super::InstalledImage;

    pub(super) fn version(release: &str) -> Option<String> {
        fn field<'a>(release: &'a str, key: &str) -> Option<&'a str> {
            let mut matches = release.lines().filter_map(|line| {
                let (k, v) = line.split_once('=')?;
                (k == key).then_some(v)
            });
            let value = matches.next()?;
            if matches.next().is_some() { return None; }
            let value = if let Some(quoted) = value.strip_prefix('"') {
                quoted.strip_suffix('"')?
            } else { value };
            super::super::valid_version(value).then_some(value)
        }
        match (field(release, "VERSION_ID"), field(release, "IMAGE_VERSION")) {
            (Some(release), Some(image)) if release != image => Some(format!("{release} · {image}")),
            (Some(value), _) | (_, Some(value)) => Some(value.to_owned()),
            (None, None) => None,
        }
    }

    fn token(value: &str, limit: usize) -> bool {
        value.len() <= limit && value.as_bytes().first().is_some_and(u8::is_ascii_alphanumeric)
            && value.bytes().all(|b| b.is_ascii_alphanumeric() || b"_.-".contains(&b))
    }

    fn serial(value: &str) -> bool {
        value.parse::<u32>().is_ok_and(|n| n.to_string() == value)
    }

    fn checksum(value: &str) -> bool {
        value.len() == 64 && value.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    }

    pub(super) fn deployment_name(value: &str) -> bool {
        value.split_once('.').is_some_and(|(commit, number)| checksum(commit) && serial(number))
    }

    pub(super) fn boot_arg(cmdline: &str) -> Option<(&str, &str)> {
        let mut args = cmdline.split_whitespace().filter_map(|a| a.strip_prefix("ostree="));
        let path = args.next()?;
        if args.next().is_some() { return None; }
        let mut parts = path.strip_prefix("/ostree/")?.split('/');
        if !matches!(parts.next()?, "boot.0" | "boot.1") { return None; }
        let stateroot = parts.next()?;
        let boot_checksum = parts.next()?;
        let index = parts.next()?;
        (parts.next().is_none() && token(stateroot, 64) && checksum(boot_checksum) && serial(index))
            .then_some((path, stateroot))
    }

    pub(super) fn image(origin: &str) -> Option<InstalledImage> {
        let mut in_origin = false;
        let mut reference = None;
        for line in origin.lines().map(str::trim) {
            if line.starts_with('[') {
                in_origin = line == "[origin]";
            } else if in_origin
                && let Some((key, value)) = line.split_once('=')
                && key.trim() == "container-image-reference"
            {
                if reference.replace(value.trim()).is_some() {
                    return None; // ambiguous local origin
                }
            }
        }
        let value = reference?;
        let value = [
            "ostree-image-signed:docker://",
            "ostree-unverified-image:docker://",
            "ostree-unverified-registry:",
            "docker://",
        ].iter().find_map(|prefix| value.strip_prefix(*prefix)).unwrap_or(value);
        let provenance = value.strip_prefix("ghcr.io/armada-os/armada:")?;
        let tag = if let Some((tag, digest)) = provenance.split_once("@sha256:") {
            if !checksum(digest) { return None; }
            tag
        } else { provenance };
        token(tag, 64).then(|| InstalledImage { tag: tag.to_owned(), reference: value.to_owned() })
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn booted_os_version_is_not_an_update_candidate_or_guessed_channel() {
            assert_eq!(version("VERSION_ID=44\nIMAGE_VERSION=\"20261211.61f7c3c\"\n"),
                Some("44 · 20261211.61f7c3c".to_owned()));
            assert_eq!(version("VERSION_ID=\"44\"\n"), Some("44".to_owned()));
            assert_eq!(version("VERSION_ID=43\nVERSION_ID=44\nIMAGE_VERSION=$FAKE\n"), None);
            let origin = "[origin]\ncontainer-image-reference=ostree-unverified-registry:ghcr.io/armada-os/armada:testing\n";
            let observed = image(origin).unwrap();
            assert_eq!(observed.tag, "testing");
            assert_eq!(observed.reference, "ghcr.io/armada-os/armada:testing");
            assert!(image(&origin.replace("armada-os/armada", "armada-os/other")).is_none());
            assert!(image(&origin.replace("[origin]", "[next]")).is_none());
            assert!(image(&origin.replace(":testing", "@sha256:0123")).is_none());
            assert!(image(&format!("{origin}container-image-reference=ghcr.io/armada-os/armada:stable\n")).is_none());
        }

        #[test]
        fn ostree_boot_target_is_exact_and_cannot_be_replaced_by_a_default() {
            let hash = "e".repeat(64);
            let target = format!("/ostree/boot.1/default/{hash}/0");
            let args = format!("quiet ostree={target} rw");
            assert_eq!(boot_arg(&args), Some((target.as_str(), "default")));
            assert!(boot_arg(&format!("{args} ostree={target}")).is_none());
            assert!(boot_arg(&args.replace("/default/", "/../")).is_none());
            assert!(boot_arg(&args.replace("/0 rw", "/0/other rw")).is_none());
            assert!(deployment_name(&format!("{hash}.1")));
            assert!(!deployment_name("default.1"));
        }
    }
}

struct Verified {
    peer: Peer,
    revision: u64,
    expires: Instant,
    current: Channel,
    allowed: Vec<Channel>,
    candidate: Option<String>,
    deployment: String,
    source: String,
}

struct Inspection {
    signed: Result<Verified, Lookup>,
    installed_os: Option<InstalledOs>,
}

#[derive(Default)]
struct Source {
    verified: Option<Verified>,
    installed_os: Option<Observation<InstalledOs>>,
    absent: Option<Lookup>,
    scan: Option<(Instant, Receiver<Inspection>)>,
    retired_scan: bool,
    due: Option<Instant>,
    request: Option<Ticket>,
    reply: Option<Readback>,
}

impl Source {
    fn finish_scan(&mut self, result: Result<Verified, Lookup>, now: Instant) {
        self.due = now.checked_add(if result.is_ok() { PROBE_INTERVAL } else { UNAVAILABLE_INTERVAL });
        match result {
            Ok(verified) if now < verified.expires => {
                self.absent = None;
                self.verified = Some(verified);
            }
            Ok(_) => {
                self.absent = Some(Lookup::Expired);
                self.verified = None;
            }
            Err(reason) => {
                self.absent = Some(reason);
                self.verified = None;
            }
        }
        if let Some(ticket) = self.request.take() {
            self.reply = match &self.verified {
                Some(v) if ticket.peer == v.peer && now < v.expires => {
                    let expires = v.expires.min(ticket.issued + CACHE_MAX_AGE);
                    Some(Readback::Snapshot {
                        status: ManagedStatus {
                            origin: ticket.target.origin(),
                            peer: v.peer.clone(),
                            revision: v.revision,
                            expires,
                            current: Observation { seen: now, value: Some(v.current) },
                            allowed: Observation { seen: now, value: v.allowed.clone() },
                            candidate: Observation { seen: now, value: v.candidate.clone() },
                            deployment: Some(v.deployment.clone()),
                            source: Some(v.source.clone()),
                        },
                        ticket,
                    })
                }
                _ => Some(Readback::Denied { ticket }),
            };
        }
    }

    fn retire(&mut self) {
        self.verified = None;
        self.installed_os = None;
        self.request = None;
        self.reply = None;
        self.due = None;
        self.retired_scan = self.scan.is_some();
        self.absent = Some(Lookup::Paused);
    }

    fn discovery_pending(&self) -> bool {
        self.verified.is_none() && self.scan.is_some() && !self.retired_scan
            && self.absent == Some(Lookup::Checking)
    }

    fn refresh(&mut self, target: Target, now: Instant) {
        if self.verified.as_ref().is_some_and(|v| v.expires <= now) {
            self.verified = None;
            self.absent = Some(Lookup::Expired);
        }
        if let Some((start, rx)) = &self.scan {
            match rx.try_recv() {
                Ok(result) => {
                    let predated = self.request.as_ref().is_some_and(|ticket| *start < ticket.issued);
                    let expired = now.saturating_duration_since(*start) >= TIMEOUT;
                    self.scan = None;
                    if std::mem::take(&mut self.retired_scan) {
                        self.due = Some(now);
                    } else {
                        // Discovery that predates issuance cannot answer a new ticket.
                        let delayed = if predated { self.request.take() } else { None };
                        self.installed_os = if !expired && target == Target::Os {
                            result.installed_os.map(|value| Observation { seen: now, value })
                        } else { None };
                        self.finish_scan(if expired { Err(Lookup::TimedOut) } else { result.signed }, now);
                        if let Some(ticket) = delayed
                            && self.verified.as_ref().is_some_and(|v| v.peer == ticket.peer)
                        {
                            self.request = Some(ticket);
                            self.due = Some(now);
                        }
                    }
                }
                Err(TryRecvError::Disconnected) => {
                    self.scan = None;
                    if std::mem::take(&mut self.retired_scan) {
                        self.due = Some(now);
                    } else {
                        self.installed_os = None;
                        self.finish_scan(Err(Lookup::Refused), now);
                    }
                }
                Err(TryRecvError::Empty) => {
                    if !self.retired_scan && now.saturating_duration_since(*start) >= TIMEOUT
                        && self.absent != Some(Lookup::TimedOut)
                    {
                        // Leave the receiver attached until the one worker exits;
                        // repeated retries cannot fan out blocked workers.
                        self.installed_os = None;
                        self.finish_scan(Err(Lookup::TimedOut), now);
                    }
                }
            }
        }
        if self.retired_scan && self.scan.is_some() {
            // A focused revisit/recheck still owes a fresh observation, but
            // may not create a second read worker while the retired one runs.
            self.due.get_or_insert(now);
        }
        if self.scan.is_none() && self.due.is_none_or(|due| due <= now) {
            self.start_scan(target, now);
        }
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64", not(test)))]
    fn start_scan(&mut self, target: Target, now: Instant) {
        let (tx, rx) = std::sync::mpsc::channel();
        if std::thread::Builder::new().name(format!("aurora-read-provider-{}", target.index()))
            .spawn(move || {
                let installed_os = (target == Target::Os).then(linux::inspect_installed).flatten();
                let _ = tx.send(Inspection { signed: linux::inspect(target), installed_os });
            }).is_ok()
        {
            self.scan = Some((now, rx));
            if self.verified.is_none() { self.absent = Some(Lookup::Checking); }
        } else {
            self.installed_os = None;
            self.finish_scan(Err(Lookup::Refused), now);
        }
    }

    #[cfg(not(all(target_os = "linux", target_arch = "aarch64", not(test))))]
    fn start_scan(&mut self, _target: Target, _now: Instant) {}

    fn next_wake(&self, now: Instant) -> Option<Duration> {
        if self.scan.is_some() {
            Some(Duration::from_millis(150))
        } else {
            self.due.map(|due| due.saturating_duration_since(now))
        }
    }
}

#[derive(Default)]
pub(super) struct NativePort {
    sources: [Source; 2],
}

impl NativePort {
    pub(super) fn refresh(&mut self, now: Instant) {
        for target in [Target::Os, Target::Client] {
            self.sources[target.index()].refresh(target, now);
        }
    }

    pub(super) fn suspend(&mut self) {
        for source in &mut self.sources {
            // Keep any existing receiver to bound work, but discard every
            // outcome from that visit before re-adopting a source.
            source.retire();
        }
    }

    pub(super) fn installed_os(&self, now: Instant) -> Option<&InstalledOs> {
        let observed = self.sources[Target::Os.index()].installed_os.as_ref()?;
        super::fresh(now, observed.seen, INSTALLED_OS_MAX_AGE).then_some(&observed.value)
    }

    pub(super) fn still_observed(&self, target: Target, status: &ManagedStatus) -> bool {
        self.sources[target.index()].verified.as_ref().is_some_and(|v| {
            v.peer == status.peer && v.revision == status.revision
                && Some(v.current) == status.current.value && v.allowed == status.allowed.value
                && v.candidate == status.candidate.value
                && Some(&v.deployment) == status.deployment.as_ref()
                && Some(&v.source) == status.source.as_ref()
        })
    }

    pub(super) fn pending_phase(&self, target: Target) -> Option<Lookup> {
        let source = &self.sources[target.index()];
        if source.retired_scan && source.scan.is_some() && source.due.is_some() {
            Some(Lookup::WaitingForReader)
        } else {
            source.discovery_pending().then_some(Lookup::Checking)
        }
    }

    pub(super) fn reprobe(&mut self, target: Target, now: Instant) {
        let source = &mut self.sources[target.index()];
        // A manually requested recheck must obtain a later observation, not
        // publish the result or failure of the previous in-flight scan.
        source.retire();
        source.due = Some(now);
        source.refresh(target, now);
    }

    pub(super) fn next_wake(&self, now: Instant) -> Option<Duration> {
        self.sources.iter().filter_map(|source| source.next_wake(now)).min()
    }
}

impl ReadPort for NativePort {
    fn contact(&self, target: Target) -> Contact {
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        {
            let source = &self.sources[target.index()];
            if let Some(v) = &source.verified { return Contact::Bound(v.peer.clone()); }
            return Contact::Unavailable(source.absent.map(|lookup| {
                // Checking is a local UI phase, not an authenticated contact.
                if lookup == Lookup::Checking { Lookup::Paused } else { lookup }
            }).unwrap_or(match target {
                Target::Os => Lookup::NoOsAdapter,
                Target::Client => Lookup::ManualArchive,
            }));
        }
        #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
        { let _ = target; Contact::Unavailable(Lookup::Platform) }
    }

    fn begin_read(&mut self, ticket: Ticket) -> Result<(), Lookup> {
        let target = ticket.target;
        match self.contact(target) {
            Contact::Bound(peer) if peer == ticket.peer => {
                let now = ticket.issued;
                let source = &mut self.sources[target.index()];
                source.reply = None;
                source.request = Some(ticket);
                source.due = Some(now);
                source.refresh(target, now);
                Ok(())
            }
            Contact::Bound(_) => Err(Lookup::Invalid),
            Contact::Unavailable(reason) => Err(reason),
        }
    }

    fn take_readback(&mut self, target: Target) -> Option<Readback> {
        self.sources[target.index()].reply.take()
    }
}

#[cfg(test)]
mod lifecycle_tests {
    use super::*;

    #[test]
    fn retired_discovery_cannot_report_timeout_or_disconnect_to_next_visit() {
        let now = Instant::now();
        let (tx, rx) = std::sync::mpsc::channel();
        let mut source = Source {
            scan: Some((now, rx)), absent: Some(Lookup::Checking), ..Source::default()
        };
        assert!(source.discovery_pending());
        source.retire();
        let later = now + TIMEOUT;
        source.refresh(Target::Os, later);
        assert!(source.scan.is_some()); // bounded worker, no replacement yet
        assert_eq!(source.absent, Some(Lookup::Paused));
        assert!(!source.discovery_pending());
        drop(tx);
        source.refresh(Target::Os, later);
        assert!(source.scan.is_none());
        assert_eq!(source.absent, Some(Lookup::Paused));
        assert!(source.verified.is_none() && source.reply.is_none());
    }

    #[test]
    fn w52_recheck_shows_waiting_for_retiring_reader_without_claiming_another_lane() {
        let now = Instant::now();
        let (tx, rx) = std::sync::mpsc::channel::<Inspection>();
        let mut port = NativePort::default();
        let target = Target::Os;
        port.sources[target.index()].scan = Some((now, rx));
        port.sources[target.index()].absent = Some(Lookup::TimedOut);
        let retry = now + TIMEOUT;
        port.reprobe(target, retry);
        assert_eq!(port.pending_phase(target), Some(Lookup::WaitingForReader));
        assert_eq!(port.pending_phase(Target::Client), None);
        assert!(port.sources[target.index()].request.is_none());

        // Leaving clears the wait presentation. A focused revisit while the
        // same worker drains re-enters the wait, not a second request.
        port.suspend();
        assert_eq!(port.pending_phase(target), None);
        port.refresh(retry + Duration::from_millis(200));
        assert_eq!(port.pending_phase(target), Some(Lookup::WaitingForReader));
        assert_eq!(port.sources[target.index()].scan.as_ref().map(|(start, _)| *start), Some(now));
        tx.send(Inspection { signed: Err(Lookup::Invalid), installed_os: None }).map_err(|_| ()).unwrap();
        port.refresh(retry + Duration::from_millis(400));
        assert_eq!(port.pending_phase(target), None);
        let source = &port.sources[target.index()];
        assert_eq!(source.absent, Some(Lookup::Paused));
        assert!(source.scan.is_none() && source.verified.is_none() && source.reply.is_none());
    }

    #[test]
    fn retired_discovery_cannot_republish_success_after_recheck() {
        let now = Instant::now();
        let (tx, rx) = std::sync::mpsc::channel();
        let mut port = NativePort::default();
        let target = Target::Os;
        port.sources[target.index()].scan = Some((now, rx));
        port.reprobe(target, now + Duration::from_millis(10));
        tx.send(Inspection {
            signed: Ok(Verified {
                peer: super::super::managed::fake_peer(target, 1),
                revision: 1, expires: now + TIMEOUT, current: Channel::Beta,
                allowed: vec![Channel::Beta], candidate: Some("1.2.3".into()),
                deployment: "fixture".into(), source: "fixture".into(),
            }),
            installed_os: Some(InstalledOs { version: "fixture".into(), image: None }),
        }).map_err(|_| ()).unwrap();
        port.refresh(now + Duration::from_millis(20));
        let source = &port.sources[target.index()];
        assert_eq!(source.absent, Some(Lookup::Paused));
        assert!(source.verified.is_none() && source.reply.is_none());
        assert!(port.installed_os(now + Duration::from_millis(20)).is_none());
    }

    #[test]
    fn installed_only_scan_never_binds_a_verified_contact() {
        let now = Instant::now();
        let (tx, rx) = std::sync::mpsc::channel();
        let mut port = NativePort::default();
        let target = Target::Os;
        port.sources[target.index()].scan = Some((now, rx));
        tx.send(Inspection {
            signed: Err(Lookup::NoOsAdapter),
            installed_os: Some(InstalledOs { version: "44".into(), image: None }),
        }).map_err(|_| ()).unwrap();
        port.refresh(now + Duration::from_millis(20));
        assert_eq!(port.installed_os(now + Duration::from_millis(20)).unwrap().version, "44");
        assert!(matches!(port.contact(target), Contact::Unavailable(_)));
        assert!(port.take_readback(target).is_none());
        assert!(port.installed_os(now + Duration::from_secs(21)).is_none());
        port.suspend();
        assert!(port.installed_os(now + Duration::from_millis(21)).is_none());
    }
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
mod linux {
    use super::*;
    use crate::updater::{ManagedChannelOwner, managed_reader_config};
    use serde::Deserialize;
    use sha2::{Digest, Sha256};
    use std::fs::{File, OpenOptions};
    use std::io::{self, Read};
    use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
    use std::path::Path;
    use std::time::{SystemTime, UNIX_EPOCH};

    include!(concat!(env!("CARGO_MANIFEST_DIR"), "/../../packaging/odin3/aurora-release-reader"));

    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Envelope {
        payload: String,
        signature: String,
    }

    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Catalog {
        contract: u32,
        domain: String,
        source: String,
        provider_version: String,
        revision: u64,
        issued_unix: u64,
        expires_unix: u64,
        arch: String,
        current: Deployment,
        allowed: Vec<String>,
        candidate: Option<Candidate>,
        os_service: Option<OsService>,
    }

    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Deployment {
        version: String,
        channel: String,
        identity: String,
    }

    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Candidate {
        version: String,
        channel: String,
        arch: String,
        artifact: String,
        sha256: String,
    }

    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct OsService {
        boot_id: String,
        pid: u32,
        start_ticks: u64,
    }

    fn fixed_hex<const N: usize>(text: &str) -> Option<[u8; N]> {
        if text.len() != N * 2 || !text.is_ascii() { return None; }
        let mut bytes = [0; N];
        for (i, out) in bytes.iter_mut().enumerate() {
            *out = u8::from_str_radix(&text[i * 2..i * 2 + 2], 16).ok()?;
        }
        Some(bytes)
    }

    fn trusted_file(path: &Path, limit: u64) -> io::Result<String> {
        let denied = || io::Error::from(io::ErrorKind::PermissionDenied);
        // Every ancestor is root owned, immutable to unprivileged writers,
        // and not a symlink. The final checked descriptor is the one read.
        for parent in path.ancestors().skip(1) {
            let meta = std::fs::symlink_metadata(parent)?;
            if !meta.is_dir() || meta.uid() != 0 || meta.mode() & 0o022 != 0 {
                return Err(denied());
            }
        }
        let file = OpenOptions::new().read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC)
            .open(path)?;
        let meta = file.metadata()?;
        if !meta.is_file() || meta.uid() != 0 || meta.mode() & 0o022 != 0 || meta.len() > limit {
            return Err(denied());
        }
        let mut content = String::new();
        file.take(limit + 1).read_to_string(&mut content)?;
        if content.len() as u64 > limit { return Err(io::ErrorKind::InvalidData.into()); }
        Ok(content)
    }

    fn proc_text(path: &str) -> io::Result<String> {
        let mut content = String::new();
        File::open(path)?.take(16_385).read_to_string(&mut content)?;
        if content.len() > 16_384 { return Err(io::ErrorKind::InvalidData.into()); }
        Ok(content)
    }

    /// No commands, user overrides, sockets or bus activation. Follow only
    /// the kernel's boot-selected OSTree link, not the first/staged deployment.
    pub(super) fn inspect_installed() -> Option<InstalledOs> {
        const RELEASE: &str = "usr/lib/os-release";
        const RELEASE_LIMIT: u64 = 16_384;
        let release = trusted_file(&Path::new("/").join(RELEASE), RELEASE_LIMIT).ok()?;
        let version = installed::version(&release)?;
        let image = (|| {
            let cmdline = proc_text("/proc/cmdline").ok()?;
            let (arg, stateroot) = installed::boot_arg(&cmdline)?;
            let sysroot = Path::new("/sysroot");
            let boot_link = sysroot.join(arg.strip_prefix('/')?);
            let selected = || {
                // Check the link chain, then trusted_file checks the canonical
                // deployment ancestors and the exact opened files separately.
                for ancestor in boot_link.ancestors() {
                    let meta = std::fs::symlink_metadata(ancestor).ok()?;
                    if meta.uid() != 0 || (!meta.is_symlink() && (!meta.is_dir() || meta.mode() & 0o022 != 0)) {
                        return None;
                    }
                }
                std::fs::canonicalize(&boot_link).ok()
            };
            let root = selected()?;
            let deployments = sysroot.join("ostree/deploy").join(stateroot).join("deploy");
            let name = root.strip_prefix(deployments).ok()?.to_str()?;
            if !installed::deployment_name(name)
                || trusted_file(&root.join(RELEASE), RELEASE_LIMIT).ok()? != release
            {
                return None;
            }
            let origin = trusted_file(&root.with_file_name(format!("{name}.origin")), RELEASE_LIMIT).ok()?;
            if selected().as_ref() != Some(&root) { return None; }
            installed::image(&origin)
        })();
        Some(InstalledOs { version, image })
    }

    fn os_generation(service: &OsService) -> Option<u64> {
        if service.pid <= 1 || service.start_ticks == 0 { return None; }
        let boot = proc_text("/proc/sys/kernel/random/boot_id").ok()?;
        if service.boot_id != boot.trim() { return None; }
        let check_start = || {
            let s = proc_text(&format!("/proc/{}/stat", service.pid)).ok()?;
            let (_, rest) = s.rsplit_once(')')?;
            rest.split_whitespace().nth(19)?.parse::<u64>().ok()
        };
        if check_start()? != service.start_ticks { return None; }
        let status = proc_text(&format!("/proc/{}/status", service.pid)).ok()?;
        let uid = status.lines().find_map(|line| line.strip_prefix("Uid:"))?;
        if uid.split_whitespace().take(4).collect::<Vec<_>>() != ["0", "0", "0", "0"] {
            return None;
        }
        if check_start()? != service.start_ticks { return None; }
        let mut hash = Sha256::new();
        hash.update(boot.trim().as_bytes());
        hash.update(service.pid.to_le_bytes());
        hash.update(service.start_ticks.to_le_bytes());
        let digest = hash.finalize();
        let generation = u64::from_le_bytes(digest[..8].try_into().ok()?);
        (generation != 0).then_some(generation)
    }

    fn channel(value: &str) -> Option<Channel> {
        match value {
            "stable" => Some(Channel::Stable),
            "beta" => Some(Channel::Beta),
            "preview" => Some(Channel::Preview),
            _ => None,
        }
    }

    fn identifier(text: &str) -> bool {
        super::super::valid_version(text)
    }

    fn release_order(a: &str, b: &str) -> Option<std::cmp::Ordering> {
        use std::cmp::Ordering::*;
        fn split(s: &str) -> Option<([u64; 3], Vec<&str>)> {
            let valid = |s: &str| !s.is_empty() && s.split('.').all(|part| {
                !part.is_empty() && part.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'-')
            });
            let (body, build) = s.split_once('+').map_or((s, None), |(a,b)| (a,Some(b)));
            if build.is_some_and(|s| !valid(s)) { return None; }
            let (core, pre) = body.split_once('-').map_or((body, None), |(a,b)| (a,Some(b)));
            if pre.is_some_and(|s| !valid(s)) { return None; }
            let pre = pre.map_or_else(Vec::new, |s| s.split('.').collect::<Vec<_>>());
            if pre.iter().any(|s| s.len() > 1 && s.starts_with('0') && s.bytes().all(|b| b.is_ascii_digit())) {
                return None;
            }
            let mut terms = core.split('.');
            let mut out = [0; 3];
            for v in &mut out {
                let raw = terms.next()?;
                *v = raw.parse().ok()?;
                if raw != v.to_string() { return None; }
            }
            terms.next().is_none().then_some((out, pre))
        }
        let (a, aa) = split(a)?;
        let (b, bb) = split(b)?;
        if a != b { return Some(a.cmp(&b)); }
        match (aa.is_empty(), bb.is_empty()) {
            (true, false) => return Some(Greater),
            (false, true) => return Some(Less),
            _ => {}
        }
        for (lhs,rhs) in aa.iter().zip(&bb) {
            let cmp = match (lhs.bytes().all(|b| b.is_ascii_digit()), rhs.bytes().all(|b| b.is_ascii_digit())) {
                (true, true) => lhs.len().cmp(&rhs.len()).then_with(|| lhs.cmp(rhs)),
                (true, false) => Less,
                (false, true) => Greater,
                (false, false) => lhs.cmp(rhs),
            };
            if cmp != Equal { return Some(cmp); }
        }
        Some(aa.len().cmp(&bb.len()))
    }

    fn authenticated(key: &[u8; 32], raw: &str) -> Result<Catalog, Lookup> {
        let envelope: Envelope = serde_json::from_str(raw).map_err(|_| Lookup::Invalid)?;
        let signature = fixed_hex::<64>(&envelope.signature).ok_or(Lookup::Invalid)?;
        if !release_signature::verify(key, envelope.payload.as_bytes(), &signature) {
            return Err(Lookup::Invalid);
        }
        serde_json::from_str(&envelope.payload).map_err(|_| Lookup::Invalid)
    }

    fn validate_catalog(
        doc: Catalog, target: Target, expected_domain: &str, key: [u8; 32],
        now_unix: u64, now: Instant, running_version: &str,
        prove_os: impl FnOnce(&OsService) -> Option<u64>,
    ) -> Result<Verified, Lookup> {
        if doc.contract != READER_CONTRACT || doc.domain != expected_domain
            || doc.revision == 0 || doc.arch != "aarch64"
            || !identifier(&doc.source) || !identifier(&doc.provider_version)
            || !identifier(&doc.current.identity) || !identifier(&doc.current.version)
            || doc.issued_unix > now_unix || doc.expires_unix.saturating_sub(doc.issued_unix) > 3600
            || doc.expires_unix <= doc.issued_unix
        { return Err(Lookup::Invalid); }
        if doc.expires_unix <= now_unix { return Err(Lookup::Expired); }
        let current = channel(&doc.current.channel).ok_or(Lookup::Invalid)?;
        if doc.allowed.is_empty() || doc.allowed.len() > 3 { return Err(Lookup::Invalid); }
        let mut allowed = Vec::new();
        for name in &doc.allowed {
            let value = channel(name).ok_or(Lookup::Invalid)?;
            if allowed.contains(&value) { return Err(Lookup::Invalid); }
            allowed.push(value);
        }
        if !allowed.contains(&current) { return Err(Lookup::Invalid); }
        let instance = match (target, doc.os_service.as_ref()) {
            (Target::Os, Some(service)) => prove_os(service).ok_or(Lookup::ProviderGone)?,
            (Target::Client, None) if doc.current.version == running_version => 1,
            _ => return Err(Lookup::Invalid),
        };
        let candidate = if let Some(item) = doc.candidate {
            if !identifier(&item.version) || item.channel != doc.current.channel
                || item.arch != "aarch64"
                || fixed_hex::<32>(&item.sha256).is_none_or(|sum| sum == [0; 32])
                || match target {
                    Target::Client => item.artifact != "Aurora-Linux-aarch64.tar.gz"
                        || release_order(&item.version, &doc.current.version) != Some(std::cmp::Ordering::Greater),
                    Target::Os => !identifier(&item.artifact) || item.version == doc.current.version,
                }
            { return Err(Lookup::Invalid); }
            Some(item.version)
        } else { None };
        // Bind source identity independently of a payload's purported peer.
        // For a publisher, changing a metadata revision cannot reset its peer.
        let mut authority = Sha256::new();
        authority.update(expected_domain.as_bytes());
        authority.update([0]);
        authority.update(key);
        let peer = Peer {
            origin: target.origin(),
            authority: authority.finalize().into(),
            instance,
            contract_version: READER_CONTRACT,
            provider_version: match target {
                Target::Os => doc.provider_version,
                // Signed catalog label changes must not reset the revision watermark.
                Target::Client => "1.0.0".into(),
            },
        };
        let ttl = Duration::from_secs(doc.expires_unix - now_unix).min(CACHE_MAX_AGE);
        Ok(Verified {
            peer, revision: doc.revision, expires: now + ttl, current, allowed, candidate,
            deployment: format!("{} · {}", doc.current.version, doc.current.identity),
            source: doc.source,
        })
    }

    pub(super) fn inspect(target: Target) -> Result<Verified, Lookup> {
        let (owner, missing) = match target {
            Target::Os => (ManagedChannelOwner::Os, Lookup::NoOsAdapter),
            Target::Client => (ManagedChannelOwner::Aurora, Lookup::ManualArchive),
        };
        let config = managed_reader_config(owner);
        let raw = trusted_file(Path::new(config.snapshot), 65_536).map_err(|e| {
            if e.kind() == io::ErrorKind::NotFound { missing } else { Lookup::Invalid }
        })?;
        let key_text = trusted_file(Path::new(config.public_key), 128).map_err(|e| {
            if e.kind() == io::ErrorKind::NotFound { Lookup::MissingTrust } else { Lookup::Invalid }
        })?;
        let key = fixed_hex::<32>(key_text.trim()).filter(|value| *value != [0; 32])
            .ok_or(Lookup::Invalid)?;
        let other = managed_reader_config(match target {
            Target::Os => ManagedChannelOwner::Aurora, Target::Client => ManagedChannelOwner::Os,
        });
        if trusted_file(Path::new(other.public_key), 128).ok()
            .and_then(|text| fixed_hex::<32>(text.trim())) == Some(key)
        {
            return Err(Lookup::Invalid);
        }
        let doc = authenticated(&key, &raw)?;
        let now = Instant::now();
        let unix = SystemTime::now().duration_since(UNIX_EPOCH).map_err(|_| Lookup::Invalid)?;
        let signed_deadline = Duration::from_secs(doc.expires_unix).checked_sub(unix)
            .filter(|left| !left.is_zero()).ok_or(Lookup::Expired)?;
        let mut verified = validate_catalog(doc, target, config.domain, key, unix.as_secs(),
            now, env!("CARGO_PKG_VERSION"), os_generation)?;
        verified.expires = verified.expires.min(now + signed_deadline);
        Ok(verified)
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        // Public synthetic release fixture independently cross-checked with
        // the standard Node/OpenSSL Ed25519 signer; its key is never trusted
        // in production. Only public key, exact payload and signature remain.
        const TEST_KEY: &str = "9b5e50559f26d7643abca7e384db6d916920f8233f74d6112482840ce1b23803";
        const TEST_SIGNATURE: &str = "56f5f4c4f451802f18f0c2d552a513798ece5e50d3ddf1e9e8c77ad59990a2734658f03a02b9ca89a74cf4a00160e23a4c7360748798dbe019f3607f57c3b001";
        const TEST_PAYLOAD: &str = r#"{"contract":1,"domain":"aurora-publisher-release-v1","source":"fixture-publisher","provider_version":"1.0.0","revision":92,"issued_unix":1000,"expires_unix":1120,"arch":"aarch64","current":{"version":"1.2.3","channel":"beta","identity":"fixture-build"},"allowed":["stable","beta"],"candidate":{"version":"1.3.0-rc.2","channel":"beta","arch":"aarch64","artifact":"Aurora-Linux-aarch64.tar.gz","sha256":"1212121212121212121212121212121212121212121212121212121212121212"},"os_service":null}"#;

        fn fixture() -> Catalog {
            let raw = serde_json::json!({"payload": TEST_PAYLOAD, "signature": TEST_SIGNATURE}).to_string();
            authenticated(&fixed_hex(TEST_KEY).unwrap(), &raw).ok().unwrap()
        }

        #[test]
        fn w15_provider_signed_metadata_must_match_arch_channel_clock_and_install() {
            let key = fixed_hex(TEST_KEY).unwrap();
            let now = Instant::now();
            let domain = "aurora-publisher-release-v1";
            let validated = |doc, unix, installed| validate_catalog(
                doc, Target::Client, domain, key, unix, now, installed, |_| None,
            );
            let actual = validated(fixture(), 1010, "1.2.3").ok().unwrap();
            assert_eq!(actual.candidate.as_deref(), Some("1.3.0-rc.2"));
            assert_eq!(validated(fixture(), 1120, "1.2.3").err(), Some(Lookup::Expired));
            assert_eq!(validated(fixture(), 1010, "2.0.0").err(), Some(Lookup::Invalid));
            let mut doc = fixture();
            doc.arch = "x86_64".into();
            assert_eq!(validated(doc, 1010, "1.2.3").err(), Some(Lookup::Invalid));
            let mut doc = fixture();
            doc.candidate.as_mut().unwrap().channel = "stable".into();
            assert_eq!(validated(doc, 1010, "1.2.3").err(), Some(Lookup::Invalid));
            let tampered = serde_json::json!({"payload": TEST_PAYLOAD.replace("1.3.0-rc.2", "9.9.9"), "signature": TEST_SIGNATURE}).to_string();
            assert!(matches!(authenticated(&key, &tampered), Err(Lookup::Invalid)));
        }


        #[test]
        fn w15_provider_os_policy_rechecks_the_current_boot_and_service_generation() {
            let key = fixed_hex(TEST_KEY).unwrap();
            let now = Instant::now();
            // Pure policy fixture; no real /proc, deployment or service read.
            let os_fixture = || {
                let mut doc = fixture();
                doc.domain = "aurora-managed-os-v1".into();
                doc.candidate.as_mut().unwrap().artifact = "fixture-image".into();
                doc.os_service = Some(OsService { boot_id: "fixture-boot".into(), pid: 12, start_ticks: 34 });
                doc
            };
            let run = |proof| validate_catalog(os_fixture(), Target::Os,
                "aurora-managed-os-v1", key, 1010, now, "", |_| proof);
            assert_eq!(run(None).err(), Some(Lookup::ProviderGone));
            let first = run(Some(34)).ok().unwrap();
            let replacement = run(Some(35)).ok().unwrap();
            assert_eq!(first.peer.origin, Target::Os.origin());
            assert_ne!(first.peer, replacement.peer);
        }

        #[test]
        fn w15_provider_uses_real_ed25519_and_rejects_wrong_content_or_key() {
            // RFC 8032 §7.1 TEST 1, public vector only; no private key.
            let key = fixed_hex::<32>("d75a980182b10ab7d54bfed3c964073a0ee172f3daa62325af021a68f707511a").unwrap();
            let mut sig = fixed_hex::<64>(concat!(
                "e5564300c360ac729086e2cc806e828a84877f1eb8e5d974d873e06522490155",
                "5fb8821590a33bacc61e39701cf9b46bd25bf5f0595bbe24655141438e7a100b",
            )).unwrap();
            assert!(release_signature::verify(&key, b"", &sig));
            assert!(!release_signature::verify(&key, b"changed", &sig));
            assert!(!release_signature::verify(&[1; 32], b"", &sig));
            sig[0] ^= 1;
            assert!(!release_signature::verify(&key, b"", &sig));
        }
    }
}
