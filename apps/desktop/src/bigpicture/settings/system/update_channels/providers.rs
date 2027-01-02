//! Read-only adapters for administrator-provisioned, independently signed sources.
use super::native_os_status::NativeCachedHint;
use super::managed::{Contact, Lookup, Peer, ReadPort, Readback, Ticket, READER_CONTRACT};
use super::{Channel, ManagedStatus, Observation, Target, CACHE_MAX_AGE, TIMEOUT};
use std::sync::mpsc::{Receiver, TryRecvError};
use std::time::{Duration, Instant};

const PROBE_INTERVAL: Duration = Duration::from_secs(1);
const UNAVAILABLE_INTERVAL: Duration = Duration::from_secs(5);
const INSTALLED_OS_MAX_AGE: Duration = Duration::from_secs(20);
// The package marker is a local selection, not a signed provider receipt.
// Piggyback only on the existing Client worker, and at most once per interval.
const STEAM_CHANNEL_INTERVAL: Duration = Duration::from_secs(3);
const STEAM_CHANNEL_MAX_AGE: Duration = Duration::from_secs(7);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum SteamClientChannel { Stable }

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn confirmed_steam_channel(marker: &[u8], pair_regular: [bool; 2]) -> Option<SteamClientChannel> {
    // Only the observed native ARM64 marker and named matching pair are
    // proven. No substring, trim, filename inference or guessed beta mapping.
    (marker == b"steamdeck_stable" && pair_regular == [true, true])
        .then_some(SteamClientChannel::Stable)
}

#[derive(Default)]
struct SteamReadback {
    generation: u64,
    due: Option<Instant>,
    chosen: Option<Observation<SteamClientChannel>>,
}
impl SteamReadback {
    fn begin(&mut self, now: Instant) -> Option<u64> {
        if self.generation == u64::MAX || self.due.is_some_and(|due| now < due) { return None; }
        self.due = now.checked_add(STEAM_CHANNEL_INTERVAL);
        Some(self.generation)
    }
    fn finish(&mut self, generation: Option<u64>, started: Instant, now: Instant,
              value: Option<SteamClientChannel>) {
        if generation != Some(self.generation) || self.generation == u64::MAX { return; }
        self.chosen = if super::fresh(now, started, STEAM_CHANNEL_MAX_AGE) {
            value.map(|value| Observation { seen: started, value })
        } else { None };
    }
    fn retire(&mut self) {
        self.generation = self.generation.saturating_add(1);
        self.chosen = None;
        self.due = None;
    }
    fn chosen(&self, now: Instant) -> Option<SteamClientChannel> {
        let observed = self.chosen.as_ref()?;
        super::fresh(now, observed.seen, STEAM_CHANNEL_MAX_AGE).then_some(observed.value)
    }
    fn next_expiry(&self, now: Instant) -> Option<Duration> {
        self.chosen.as_ref()?.seen.checked_add(STEAM_CHANNEL_MAX_AGE)?
            .checked_duration_since(now).filter(|left| !left.is_zero())
    }
}

/// Facts observed from the running system, never a managed update receipt.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct InstalledOs {
    pub(super) version: String,
    pub(super) image: Option<InstalledImage>,
    pub(super) cached_hint: Option<NativeCachedHint>,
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
    steam_channel: Option<SteamClientChannel>,
}

#[derive(Default)]
struct Source {
    verified: Option<Verified>,
    installed_os: Option<Observation<InstalledOs>>,
    installed_generation: u64,
    installed_scan: Option<u64>,
    steam: SteamReadback,
    steam_scan: Option<u64>,
    absent: Option<Lookup>,
    scan: Option<(Instant, Receiver<Inspection>)>,
    // Capture request ownership at launch, not from the result or a
    // timestamp comparison: two reads can be scheduled in the same tick.
    scan_request: Option<Ticket>,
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

    fn clear_native_cached_hint(&mut self) {
        if let Some(observed) = self.installed_os.as_mut() { observed.value.cached_hint = None; }
    }

    fn retire_installed(&mut self) {
        self.installed_generation = self.installed_generation.saturating_add(1);
        self.installed_os = None;
    }

    fn retire(&mut self) {
        self.retire_signed();
        self.retire_installed();
        self.steam.retire();
    }

    fn retire_signed(&mut self) {
        self.verified = None;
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

    fn scan_predates_request(&self) -> bool {
        self.request.as_ref().is_some_and(|ticket| self.scan_request.as_ref() != Some(ticket))
    }

    fn refresh(&mut self, target: Target, now: Instant) {
        if self.verified.as_ref().is_some_and(|v| v.expires <= now) {
            self.verified = None;
            self.absent = Some(Lookup::Expired);
        }
        if let Some((start, rx)) = &self.scan {
            match rx.try_recv() {
                Ok(result) => {
                    let started = *start;
                    let predated = self.scan_predates_request();
                    let expired = !super::fresh(now, started, TIMEOUT);
                    let installed_generation = self.installed_scan.take();
                    let steam_generation = self.steam_scan.take();
                    self.scan = None;
                    self.scan_request = None;
                    if std::mem::take(&mut self.retired_scan) {
                        self.due = Some(now);
                    } else {
                        let installed_current = target == Target::Os
                            && installed_generation == Some(self.installed_generation)
                            && self.installed_generation != u64::MAX;
                        if !expired && installed_current {
                            // Local observations have their own generation and
                            // freshness clock, separate from the signed ticket.
                            self.installed_os = result.installed_os.map(|value| Observation { seen: started, value });
                        } else if expired && installed_current {
                            self.clear_native_cached_hint();
                        }
                        if target == Target::Client {
                            self.steam.finish(steam_generation, started, now,
                                if expired { None } else { result.steam_channel });
                        }
                        if predated {
                            // Neither success nor failure from a worker started
                            // before the ticket can replace its bound source or
                            // answer it. Drain once, then read for this ticket.
                            self.due = Some(now);
                        } else {
                            self.finish_scan(if expired { Err(Lookup::TimedOut) } else { result.signed }, now);
                        }
                        if target == Target::Os && !installed_current && self.installed_generation != u64::MAX {
                            self.due = Some(now);
                        }
                    }
                }
                Err(TryRecvError::Disconnected) => {
                    let started = *start;
                    let predated = self.scan_predates_request();
                    let installed_generation = self.installed_scan.take();
                    let steam_generation = self.steam_scan.take();
                    self.scan = None;
                    self.scan_request = None;
                    let retired = std::mem::take(&mut self.retired_scan);
                    if !retired && target == Target::Os
                        && installed_generation == Some(self.installed_generation)
                    {
                        self.clear_native_cached_hint();
                    }
                    if retired || predated {
                        self.due = Some(now);
                    } else {
                        self.steam.finish(steam_generation, started, now, None);
                        self.finish_scan(Err(Lookup::Refused), now);
                        if target == Target::Os && installed_generation != Some(self.installed_generation)
                            && self.installed_generation != u64::MAX {
                            self.due = Some(now);
                        }
                    }
                }
                Err(TryRecvError::Empty) => {
                    let started = *start;
                    let scan_expired = !self.retired_scan
                        && now.saturating_duration_since(started) >= TIMEOUT;
                    // A newer managed ticket does not change ownership of
                    // the current passive OS read. Retire only its cache hint;
                    // keep the last installed version and its original age.
                    if scan_expired
                        && target == Target::Os && self.installed_scan == Some(self.installed_generation)
                    {
                        self.clear_native_cached_hint();
                    }
                    if scan_expired && !self.scan_predates_request()
                        && self.absent != Some(Lookup::TimedOut)
                    {
                        // Leave the receiver attached until the one worker exits;
                        // repeated retries cannot fan out blocked workers.
                        // No current local read returned. The last actual
                        // local observation remains independent and ages out.
                        self.steam.finish(self.steam_scan.take(), started, now, None);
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
        let installed_generation = (target == Target::Os && self.installed_generation != u64::MAX)
            .then_some(self.installed_generation);
        let steam_generation = (target == Target::Client).then(|| self.steam.begin(now)).flatten();
        if std::thread::Builder::new().name(format!("aurora-read-provider-{}", target.index()))
            .spawn(move || {
                let installed_os = installed_generation.is_some().then(linux::inspect_installed).flatten();
                let signed = linux::inspect(target);
                let steam_channel = steam_generation.is_some()
                    .then(steam_package::inspect).flatten();
                let _ = tx.send(Inspection { signed, installed_os, steam_channel });
            }).is_ok()
        {
            self.scan = Some((now, rx));
            self.scan_request = self.request.clone();
            self.installed_scan = installed_generation;
            self.steam_scan = steam_generation;
            if self.verified.is_none() { self.absent = Some(Lookup::Checking); }
        } else {
            if installed_generation.is_some() { self.clear_native_cached_hint(); }
            self.steam.finish(steam_generation, now, now, None);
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

    pub(super) fn retire_installed_os(&mut self, now: Instant) {
        let source = &mut self.sources[Target::Os.index()];
        // Only the passive local version/image read is invalidated on wake.
        // The signed lane retains its separate verification/watermark rules.
        source.retire_installed();
        if source.scan.is_none() { source.due = Some(now); }
    }

    pub(super) fn steam_client_channel(&self, now: Instant) -> Option<SteamClientChannel> {
        self.sources[Target::Client.index()].steam.chosen(now)
    }

    pub(super) fn retire_steam_channel(&mut self, now: Instant) {
        let source = &mut self.sources[Target::Client.index()];
        // Do not invalidate or replace the signed OS/Aurora readback. A
        // pending package read from before wake cannot publish in the new visit.
        source.steam.retire();
        if source.scan.is_none() { source.due = Some(now); }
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
        // Manual refresh retires only the signed target's probe and response.
        // The installed OS and selected Steam track have independent clocks;
        // neither a signed check nor its failure can grant or erase those facts.
        source.retire_signed();
        source.due = Some(now);
        source.refresh(target, now);
    }

    pub(super) fn next_wake(&self, now: Instant) -> Option<Duration> {
        let local_expiry = self.sources[Target::Os.index()].installed_os.as_ref()
            .and_then(|entry| entry.seen.checked_add(INSTALLED_OS_MAX_AGE))
            .and_then(|expiry| expiry.checked_duration_since(now))
            .filter(|left| !left.is_zero());
        self.sources.iter().filter_map(|source| source.next_wake(now))
            .chain(local_expiry)
            .chain(self.sources[Target::Client.index()].steam.next_expiry(now)).min()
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
        tx.send(Inspection { signed: Err(Lookup::Invalid), installed_os: None, steam_channel: None }).map_err(|_| ()).unwrap();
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
            installed_os: Some(InstalledOs { version: "fixture".into(), image: None, cached_hint: None }),
            steam_channel: None,
        }).map_err(|_| ()).unwrap();
        port.refresh(now + Duration::from_millis(20));
        let source = &port.sources[target.index()];
        assert_eq!(source.absent, Some(Lookup::Paused));
        assert!(source.verified.is_none() && source.reply.is_none());
        assert!(port.installed_os(now + Duration::from_millis(20)).is_none());
    }

    #[test]
    fn m25d_predated_scan_cannot_publish_or_revoke_a_newer_ticket() {
        use super::super::managed::fake_ticket;
        for target in [Target::Os, Target::Client] {
            // A background scan may finish with a stale positive, source loss,
            // disconnect, or remain blocked across its own timeout.
            for old_outcome in 0..5 {
                let start = Instant::now();
                let same_tick = old_outcome == 4;
                let issued = if same_tick { start } else { start + Duration::from_secs(2) };
                let drain = if same_tick { issued + Duration::from_millis(10) } else { start + TIMEOUT };
                let ticket = fake_ticket(target, 2, issued);
                let verified = |rev, peer: Peer| Verified {
                    peer, revision: rev, expires: issued + CACHE_MAX_AGE,
                    current: Channel::Stable, allowed: vec![Channel::Stable],
                    candidate: Some(format!("1.0.{rev}")),
                    deployment: "deployment".into(), source: "fixture".into(),
                };
                let (old_tx, old_rx) = std::sync::mpsc::channel();
                let mut source = Source {
                    scan: Some((start, old_rx)), request: Some(ticket.clone()),
                    verified: Some(verified(3, ticket.peer.clone())),
                    ..Source::default()
                };
                match old_outcome {
                    0 | 1 | 4 => {
                        let signed = if old_outcome == 0 {
                            Ok(verified(4, super::super::managed::fake_peer(target, 9)))
                        } else {
                            Err(Lookup::ProviderGone)
                        };
                        old_tx.send(Inspection { signed, installed_os: None, steam_channel: None })
                            .ok().unwrap();
                        // Cover a timely older success and an expired older error.
                        source.refresh(target, if old_outcome == 0 { issued } else { drain });
                    }
                    2 => { drop(old_tx); source.refresh(target, drain); }
                    _ => {
                        source.refresh(target, drain);
                        assert!(source.scan.is_some());
                        assert_eq!(source.request.as_ref(), Some(&ticket));
                        assert!(source.verified.is_some());
                        assert!(source.reply.is_none());
                        drop(old_tx);
                        source.refresh(target, drain);
                    }
                }
                assert!(source.scan.is_none() && source.reply.is_none());
                assert_eq!(source.request.as_ref(), Some(&ticket));
                assert_eq!(source.verified.as_ref().map(|v| (&v.peer, v.revision)), Some((&ticket.peer, 3)));
                assert!(source.absent.is_none());

                // The next scan, issued for this ticket, is the only one
                // eligible to publish. No older candidate survives it.
                let (new_tx, new_rx) = std::sync::mpsc::channel();
                source.scan = Some((drain, new_rx));
                source.scan_request = Some(ticket.clone());
                new_tx.send(Inspection {
                    signed: Ok(verified(5, ticket.peer.clone())),
                    installed_os: None, steam_channel: None,
                }).ok().unwrap();
                source.refresh(target, drain + Duration::from_millis(10));
                assert!(source.request.is_none());
                assert!(matches!(source.reply.take(),
                    Some(Readback::Snapshot { ticket: reported, status })
                        if reported == ticket && status.revision == 5
                            && status.candidate.value.as_deref() == Some("1.0.5")));
            }
        }
    }

    #[test]
    fn w52_steam_channel_marker_requires_exact_supported_selection_and_pair() {
        let marker = b"steamdeck_stable";
        assert_eq!(confirmed_steam_channel(marker, [true, true]), Some(SteamClientChannel::Stable));
        for bytes in [b"".as_slice(), b"steamdeck_beta", b"steamdeck_stable\n", b"steam_stable",
                      b"xsteamdeck_stable", b"STEAMDECK_STABLE"] {
            assert_eq!(confirmed_steam_channel(bytes, [true, true]), None);
        }
        for pair in [[false, true], [true, false], [false, false]] {
            assert_eq!(confirmed_steam_channel(marker, pair), None);
        }
    }

    #[test]
    fn w52_steam_channel_short_age_and_switch_revoke_not_os_reader() {
        let now = Instant::now();
        let mut port = NativePort::default();
        let os = Target::Os.index();
        let client = Target::Client.index();
        port.sources[os].installed_os = Some(Observation {
            seen: now, value: InstalledOs { version: "fixture-os".into(), image: None, cached_hint: None },
        });
        let initial_generation = port.sources[client].steam.begin(now);
        assert!(initial_generation.is_some());
        assert_eq!(port.sources[client].steam.begin(now + STEAM_CHANNEL_INTERVAL - Duration::from_millis(1)), None);
        port.sources[client].steam.finish(initial_generation, now, now + Duration::from_millis(20), Some(SteamClientChannel::Stable));
        assert_eq!(port.steam_client_channel(now + STEAM_CHANNEL_MAX_AGE - Duration::from_millis(1)), Some(SteamClientChannel::Stable));
        assert_eq!(port.steam_client_channel(now + STEAM_CHANNEL_MAX_AGE), None);
        assert_eq!(port.steam_client_channel(now - Duration::from_millis(1)), None);
        let next = now + STEAM_CHANNEL_INTERVAL;
        let same_gen = port.sources[client].steam.begin(next);
        // Read failed (missing, changed selection, or permission denied).
        port.sources[client].steam.finish(same_gen, next, next, None);
        assert_eq!(port.steam_client_channel(next), None);

        // Feed a real Source::refresh receiver result, not an OS/Aurora
        // receipt. A wake invalidates the already issued Steam read only.
        let started = next + STEAM_CHANNEL_INTERVAL;
        let old_gen = port.sources[client].steam.begin(started);
        let (tx, rx) = std::sync::mpsc::channel();
        port.sources[client].scan = Some((started, rx));
        port.sources[client].steam_scan = old_gen;
        port.retire_steam_channel(started + Duration::from_millis(1));
        tx.send(Inspection {
            signed: Err(Lookup::ManualArchive), installed_os: None,
            steam_channel: Some(SteamClientChannel::Stable),
        }).ok().unwrap();
        let after = started + Duration::from_millis(2);
        port.refresh(after);
        assert_eq!(port.steam_client_channel(after), None);
        assert_eq!(port.installed_os(after).unwrap().version, "fixture-os");
        assert!(port.take_readback(Target::Client).is_none());

        let fresh_gen = port.sources[client].steam.begin(after);
        assert_ne!(fresh_gen, old_gen);
        let (tx, rx) = std::sync::mpsc::channel();
        port.sources[client].scan = Some((after, rx));
        port.sources[client].steam_scan = fresh_gen;
        tx.send(Inspection {
            signed: Err(Lookup::ManualArchive), installed_os: None,
            steam_channel: Some(SteamClientChannel::Stable),
        }).ok().unwrap();
        port.refresh(after + Duration::from_millis(1));
        assert_eq!(port.steam_client_channel(after + Duration::from_millis(1)), Some(SteamClientChannel::Stable));
        assert!(port.take_readback(Target::Client).is_none());
        assert_eq!(port.installed_os(after).unwrap().version, "fixture-os");
        port.suspend();
        assert!(port.steam_client_channel(after + Duration::from_millis(2)).is_none());
    }

    fn os_fixture(version: &str) -> InstalledOs {
        InstalledOs { version:version.into(), image:None, cached_hint: None }
    }

    fn begin_local_fixture(port:&mut NativePort, now:Instant) -> std::sync::mpsc::Sender<Inspection> {
        let source=&mut port.sources[Target::Os.index()];
        assert!(source.scan.is_none());
        let (tx,rx)=std::sync::mpsc::channel();
        source.scan=Some((now,rx));
        source.installed_scan=Some(source.installed_generation);
        tx
    }

    #[test]
    fn w52_cached_native_hint_is_independent_and_retires_on_failed_read_timeout_and_wake() {
        let now = Instant::now();
        let mut port = NativePort::default();
        let mut fixture = os_fixture("44.fixture");
        fixture.cached_hint = Some(NativeCachedHint { version: "45.cached".into() });
        let publish = |port: &mut NativePort, t: Instant, value: InstalledOs| {
            begin_local_fixture(port, t).send(Inspection {
                signed: Err(Lookup::NoOsAdapter), installed_os: Some(value),
                steam_channel: None,
            }).ok().unwrap();
            port.refresh(t);
        };
        publish(&mut port, now, fixture.clone());
        assert_eq!(port.installed_os(now).unwrap().cached_hint.as_ref().unwrap().version, "45.cached");
        assert!(port.take_readback(Target::Os).is_none());
        let next = now + Duration::from_millis(10);
        publish(&mut port, next, os_fixture("44.fixture"));
        assert!(port.installed_os(next).unwrap().cached_hint.is_none());
        publish(&mut port, next, fixture.clone());
        let started = next + Duration::from_millis(10);
        let outstanding = begin_local_fixture(&mut port, started);
        let expired = started + TIMEOUT;
        port.refresh(expired);
        assert_eq!(port.installed_os(expired).unwrap().version, "44.fixture");
        assert!(port.installed_os(expired).unwrap().cached_hint.is_none());
        outstanding.send(Inspection {
            signed: Err(Lookup::NoOsAdapter), installed_os: Some(fixture.clone()),
            steam_channel: None,
        }).ok().unwrap();
        port.refresh(expired + Duration::from_millis(1));
        assert!(port.installed_os(expired).unwrap().cached_hint.is_none());
        let latest = expired + Duration::from_millis(2);
        publish(&mut port, latest, fixture);
        assert!(port.installed_os(latest).unwrap().cached_hint.is_some());
        port.suspend();
        assert!(port.installed_os(latest).is_none());
    }

    #[test]
    fn w52_installed_version_ttl_is_issue_time_and_signed_failure_does_not_erase_it() {
        let now=Instant::now();
        let mut port=NativePort::default();
        let tx=begin_local_fixture(&mut port,now);
        tx.send(Inspection { signed:Err(Lookup::NoOsAdapter),
            installed_os:Some(os_fixture("44.fixture")), steam_channel:None }).ok().unwrap();
        let read_at=now+Duration::from_secs(4);
        port.refresh(read_at);
        assert_eq!(port.installed_os(read_at).unwrap().version,"44.fixture");
        assert_eq!(port.sources[Target::Os.index()].installed_os.as_ref().unwrap().seen,now);
        assert_eq!(port.sources[Target::Os.index()].absent,Some(Lookup::NoOsAdapter));
        assert!(port.take_readback(Target::Os).is_none());
        let started=read_at+Duration::from_millis(1);
        let tx=begin_local_fixture(&mut port,started);
        // A blocked reader neither refreshes nor destroys the local fact.
        port.refresh(started+TIMEOUT);
        assert_eq!(port.installed_os(started+TIMEOUT).unwrap().version,"44.fixture");
        tx.send(Inspection { signed:Err(Lookup::Invalid),
            installed_os:Some(os_fixture("stale-late")), steam_channel:None }).ok().unwrap();
        port.refresh(started+TIMEOUT+Duration::from_millis(1));
        assert_eq!(port.installed_os(now+INSTALLED_OS_MAX_AGE-Duration::from_millis(1)).unwrap().version,"44.fixture");
        assert!(port.installed_os(now+INSTALLED_OS_MAX_AGE).is_none());
        assert!(port.installed_os(now-Duration::from_millis(1)).is_none());
        // A successful actual new local read is independent of signed error.
        let new=now+INSTALLED_OS_MAX_AGE;
        let tx=begin_local_fixture(&mut port,new);
        tx.send(Inspection { signed:Err(Lookup::ProviderGone),
            installed_os:Some(os_fixture("45.fixture")), steam_channel:None }).ok().unwrap();
        port.refresh(new+Duration::from_millis(1));
        assert_eq!(port.installed_os(new+Duration::from_millis(1)).unwrap().version,"45.fixture");
        let newer=new+Duration::from_secs(1);
        let tx=begin_local_fixture(&mut port,newer);
        tx.send(Inspection { signed:Err(Lookup::NoOsAdapter), installed_os:None,
            steam_channel:None }).ok().unwrap();
        port.refresh(newer+Duration::from_millis(1));
        assert!(port.installed_os(newer+Duration::from_millis(1)).is_none());
    }

    #[test]
    fn w52_installed_and_steam_passive_facts_survive_targeted_signed_rechecks_but_not_wake() {
        let now=Instant::now();
        let mut port=NativePort::default();
        let os=Target::Os.index();
        let client=Target::Client.index();
        port.sources[os].installed_os=Some(Observation{seen:now,value:os_fixture("44.fixture")});
        let steam_generation=port.sources[client].steam.begin(now);
        port.sources[client].steam.finish(steam_generation,now,now,Some(SteamClientChannel::Stable));
        let later=now+Duration::from_millis(50);
        port.reprobe(Target::Os,later);
        assert_eq!(port.installed_os(later).unwrap().version,"44.fixture");
        assert_eq!(port.steam_client_channel(later),Some(SteamClientChannel::Stable));
        port.reprobe(Target::Client,later);
        assert_eq!(port.installed_os(later).unwrap().version,"44.fixture");
        assert_eq!(port.steam_client_channel(later),Some(SteamClientChannel::Stable));
        let tx=begin_local_fixture(&mut port,later);
        let wake=later+Duration::from_millis(1);
        port.retire_installed_os(wake);
        assert!(port.installed_os(wake).is_none());
        assert_eq!(port.steam_client_channel(wake),Some(SteamClientChannel::Stable));
        tx.send(Inspection { signed:Err(Lookup::NoOsAdapter),
            installed_os:Some(os_fixture("pre-wake")), steam_channel:None }).ok().unwrap();
        port.refresh(wake+Duration::from_millis(1));
        assert!(port.installed_os(wake+Duration::from_millis(1)).is_none());
        let tx=begin_local_fixture(&mut port,wake+Duration::from_millis(2));
        tx.send(Inspection { signed:Err(Lookup::NoOsAdapter),
            installed_os:Some(os_fixture("post-wake")), steam_channel:None }).ok().unwrap();
        port.refresh(wake+Duration::from_millis(3));
        assert_eq!(port.installed_os(wake+Duration::from_millis(3)).unwrap().version,"post-wake");
        port.suspend();
        assert!(port.installed_os(wake+Duration::from_millis(4)).is_none());
        assert!(port.steam_client_channel(wake+Duration::from_millis(4)).is_none());
    }


    #[test]
    fn m54i_native_status_retry_retires_failed_local_hint_without_consuming_signed_ticket() {
        use super::super::{os_update_readout, UpdateReadout};

        for failure in ["waiting past deadline", "expired completion", "disconnected"] {
            let now = Instant::now();
            let target = Target::Os;
            let os = target.index();
            let mut port = NativePort::default();
            let local = |version: &str, hint: &str| InstalledOs {
                version: installed::version(&format!("VERSION_ID={version}\n")).unwrap(),
                image: None,
                cached_hint: Some(NativeCachedHint { version: hint.into() }),
            };

            begin_local_fixture(&mut port, now).send(Inspection {
                signed: Err(Lookup::NoOsAdapter),
                installed_os: Some(local("44.fixture", "45.previous")),
                steam_channel: None,
            }).ok().unwrap();
            port.refresh(now);
            assert_eq!(port.installed_os(now).unwrap().cached_hint.as_ref().unwrap().version,
                "45.previous");
            assert!(matches!(os_update_readout(None, Lookup::ProviderGone, now),
                UpdateReadout::Unavailable(Lookup::ProviderGone)));

            let start = now + PROBE_INTERVAL;
            let tx = begin_local_fixture(&mut port, start);
            let issued = start + Duration::from_millis(50);
            let ticket = super::super::managed::fake_ticket(target, 9, issued);
            port.sources[os].request = Some(ticket.clone());
            port.refresh(issued);
            assert!(port.installed_os(issued).unwrap().cached_hint.is_some(),
                "starting a signed check does not revoke current passive facts");
            assert!(matches!(os_update_readout(None, Lookup::Checking, issued),
                UpdateReadout::Checking(Lookup::Checking)));

            let when = if failure == "disconnected" { issued } else { start + TIMEOUT };
            if failure == "waiting past deadline" {
                port.refresh(when);
                assert!(port.sources[os].scan.is_some(), "must not fan out stalled reads");
                assert!(port.installed_os(when).unwrap().cached_hint.is_none(), "{failure}");
                drop(tx);
            } else if failure == "expired completion" {
                tx.send(Inspection {
                    signed: Err(Lookup::ProviderGone),
                    installed_os: Some(local("stale.local", "stale.hint")),
                    steam_channel: None,
                }).ok().unwrap();
            } else {
                drop(tx);
            }
            port.refresh(when);
            let observed = port.installed_os(when).unwrap();
            assert_eq!(observed.version, "44.fixture", "{failure}");
            assert_eq!(port.sources[os].installed_os.as_ref().unwrap().seen, now);
            assert!(observed.cached_hint.is_none(), "{failure}");
            assert_eq!(port.sources[os].request.as_ref(), Some(&ticket), "{failure}");
            assert!(port.take_readback(target).is_none());
            assert!(matches!(os_update_readout(None, Lookup::Ready, when),
                UpdateReadout::Unavailable(Lookup::Invalid)), "unknown is not current");

            let recover = when + Duration::from_millis(1);
            begin_local_fixture(&mut port, recover).send(Inspection {
                signed: Err(Lookup::ProviderGone),
                installed_os: Some(local("44.fixture", "46.previous")),
                steam_channel: None,
            }).ok().unwrap();
            port.sources[os].scan_request = Some(ticket.clone());
            port.refresh(recover);
            assert_eq!(port.installed_os(recover).unwrap().cached_hint.as_ref().unwrap().version,
                "46.previous");
            assert!(matches!(port.take_readback(target),
                Some(Readback::Denied { ticket: denied }) if denied == ticket));
            assert!(matches!(os_update_readout(None, Lookup::ProviderGone, recover),
                UpdateReadout::Unavailable(Lookup::ProviderGone)));

            // Even after the local passive version becomes visible again,
            // only a fresh matching signed read can say that a new version
            // is available (or that no update was reported).
            for available in [Some("47.available"), None] {
                let read_at = recover + Duration::from_millis(1);
                let new_ticket = super::super::managed::fake_ticket(target, 10, read_at);
                let current_tx = begin_local_fixture(&mut port, read_at);
                port.sources[os].request = Some(new_ticket.clone());
                port.sources[os].scan_request = Some(new_ticket.clone());
                current_tx.send(Inspection {
                    signed: Ok(Verified {
                        peer: new_ticket.peer.clone(), revision: 2,
                        expires: read_at + CACHE_MAX_AGE, current: Channel::Stable,
                        allowed: vec![Channel::Stable], candidate: available.map(str::to_owned),
                        deployment: "fixture".into(), source: "fixture".into(),
                    }),
                    installed_os: Some(local("44.fixture", "46.previous")),
                    steam_channel: None,
                }).ok().unwrap();
                port.refresh(read_at);
                let Some(Readback::Snapshot { ticket, status }) = port.take_readback(target)
                    else { panic!("expected current receipt") };
                assert_eq!(ticket, new_ticket);
                match (available, os_update_readout(Some(&status), Lookup::Ready, read_at)) {
                    (Some(want), UpdateReadout::Available(_, actual)) => assert_eq!(actual, want),
                    (None, UpdateReadout::NoUpdateReported) => {}
                    _ => panic!("expected an authenticated current readout"),
                }
                assert!(matches!(os_update_readout(Some(&status), Lookup::ProviderGone, read_at),
                    UpdateReadout::Unavailable(Lookup::ProviderGone)));
            }
        }
    }

    #[test]
    fn m49b_os_retry_rejects_retired_and_late_receipts_until_current_channel_recovers() {
        use super::super::managed::fake_ticket;

        let now = Instant::now();
        let target = Target::Os;
        let os = target.index();
        let mut port = NativePort::default();
        let local = |release: &str, tag: &str, cached: Option<&str>| InstalledOs {
            version: installed::version(&format!("VERSION_ID={release}\n")).unwrap(),
            image: installed::image(&format!(
                "[origin]\ncontainer-image-reference=ghcr.io/armada-os/armada:{tag}\n"
            )),
            cached_hint: cached.map(|version| NativeCachedHint { version: version.into() }),
        };
        let signed = |ticket: &Ticket, revision, current, candidate: &str| Verified {
            peer: ticket.peer.clone(), revision, expires: ticket.issued + CACHE_MAX_AGE,
            current, allowed: vec![Channel::Stable, Channel::Beta],
            candidate: Some(candidate.into()), deployment: "fixture".into(), source: "fixture".into(),
        };
        let publish = |tx: std::sync::mpsc::Sender<Inspection>, ticket: &Ticket, revision,
                       channel, candidate, local| {
            tx.send(Inspection {
                signed: Ok(signed(ticket, revision, channel, candidate)),
                installed_os: Some(local), steam_channel: None,
            }).ok().unwrap();
        };

        let initial_ticket = fake_ticket(target, 1, now);
        let initial = begin_local_fixture(&mut port, now);
        publish(initial, &initial_ticket, 1, Channel::Stable, "44.1", local("44", "image-v44", Some("44.1")));
        port.refresh(now);
        assert_eq!(port.installed_os(now).unwrap().version, "44");

        // Retire an in-flight worker even though the retry was issued in the
        // same tick. Its successful update/channel and local facts are inert.
        let retry = now + Duration::from_millis(1);
        let retired_ticket = fake_ticket(target, 2, retry);
        let retired = begin_local_fixture(&mut port, retry);
        port.reprobe(target, retry);
        assert_eq!(port.pending_phase(target), Some(Lookup::WaitingForReader));
        publish(retired, &retired_ticket, 2, Channel::Beta, "40.1", local("40", "image-v40", Some("40.1")));
        port.refresh(retry);
        assert_eq!(port.pending_phase(target), None);
        assert_eq!(port.installed_os(retry).unwrap().version, "44");
        assert!(port.sources[os].verified.is_none());
        assert!(port.take_readback(target).is_none());

        // Timeout loses the stale cache hint, not the current installed
        // version. A success arriving after the timeout is still ineligible.
        let attempt = retry + Duration::from_millis(1);
        let attempted_ticket = fake_ticket(target, 3, attempt);
        let late = begin_local_fixture(&mut port, attempt);
        port.sources[os].request = Some(attempted_ticket.clone());
        port.sources[os].scan_request = Some(attempted_ticket.clone());
        let timeout = attempt + TIMEOUT;
        port.refresh(timeout);
        assert_eq!(port.sources[os].absent, Some(Lookup::TimedOut));
        assert_eq!(port.installed_os(timeout).unwrap().version, "44");
        assert!(port.installed_os(timeout).unwrap().cached_hint.is_none());
        assert!(matches!(port.take_readback(target),
            Some(Readback::Denied { ticket }) if ticket == attempted_ticket));
        publish(late, &attempted_ticket, 3, Channel::Stable, "41.1", local("41", "image-v41", Some("41.1")));
        let drained = timeout + Duration::from_millis(1);
        port.refresh(drained);
        assert_eq!(port.installed_os(drained).unwrap().version, "44");
        assert!(port.installed_os(drained).unwrap().cached_hint.is_none());
        assert!(port.sources[os].verified.is_none() && port.take_readback(target).is_none());

        // A new bound request is the only positive control. The native
        // image tag is passive and is not the selected managed channel.
        let recover = drained + Duration::from_millis(1);
        port.reprobe(target, recover);
        let recovered_ticket = fake_ticket(target, 4, recover);
        let fresh = begin_local_fixture(&mut port, recover);
        port.sources[os].request = Some(recovered_ticket.clone());
        port.sources[os].scan_request = Some(recovered_ticket.clone());
        publish(fresh, &recovered_ticket, 4, Channel::Beta, "46.0", local("45", "image-v45", None));
        port.refresh(recover);
        let installed = port.installed_os(recover).unwrap();
        assert_eq!(installed.version, "45");
        assert_eq!(installed.image.as_ref().unwrap().tag, "image-v45");
        assert!(installed.cached_hint.is_none());
        assert!(matches!(port.take_readback(target),
            Some(Readback::Snapshot { ticket, status }) if ticket == recovered_ticket
                && status.revision == 4 && status.current(recover) == Some(Channel::Beta)
                && status.candidate(recover) == Some("46.0") && port.still_observed(target, &status)));
        assert!(port.take_readback(target).is_none());
        assert!(port.take_readback(Target::Client).is_none());
    }

    #[test]
    fn installed_only_scan_never_binds_a_verified_contact() {
        let now = Instant::now();
        let (tx, rx) = std::sync::mpsc::channel();
        let mut port = NativePort::default();
        let target = Target::Os;
        port.sources[target.index()].scan = Some((now, rx));
        let installed_generation = port.sources[target.index()].installed_generation;
        port.sources[target.index()].installed_scan = Some(installed_generation);
        tx.send(Inspection {
            signed: Err(Lookup::NoOsAdapter),
            installed_os: Some(InstalledOs { version: "44".into(), image: None, cached_hint: None }),
            steam_channel: None,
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

// No update action, directory enumeration, manifest contents, account
// configuration or network. Resolve the same Steam root as the actual client.
#[cfg(all(target_os = "linux", any(target_arch = "aarch64", test)))]
mod steam_package {
    use super::*;
    use std::ffi::CStr;
    use std::fs::{File, Metadata, OpenOptions};
    use std::io::{self, Read};
    use std::os::fd::{AsRawFd, FromRawFd};
    use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
    use std::path::Path;

    const MARKER_LIMIT: u64 = 96;
    const INSTALLED: &CStr = c"steam_client_steamdeck_stable_linuxarm64.installed";
    const MANIFEST: &CStr = c"steam_client_steamdeck_stable_linuxarm64.manifest";

    fn open_at(parent: &File, name: &CStr, flags: i32) -> io::Result<File> {
        // Fixed relative names, descriptor-pinned parent. No creation or
        // write flags. Pair paths use O_PATH, so contents are never opened.
        let fd = unsafe { libc::openat(parent.as_raw_fd(), name.as_ptr(), flags | libc::O_CLOEXEC) };
        if fd < 0 { return Err(io::Error::last_os_error()); }
        Ok(unsafe { File::from_raw_fd(fd) })
    }
    fn open_root(root: &Path) -> io::Result<File> {
        // The existing root selector may return a legitimate Steam root
        // alias. Pin its resolved directory; package and marker never follow.
        if !root.is_absolute() { return Err(io::ErrorKind::InvalidInput.into()); }
        OpenOptions::new().read(true).custom_flags(libc::O_PATH | libc::O_DIRECTORY | libc::O_CLOEXEC).open(root)
    }
    fn package(root: &File) -> io::Result<File> {
        open_at(root, c"package", libc::O_PATH | libc::O_DIRECTORY | libc::O_NOFOLLOW)
    }
    type Stamp = (u64, u64, u64, u32, i64, i64, i64, i64);
    fn stamp(meta: &Metadata) -> Stamp {
        (meta.dev(), meta.ino(), meta.len(), meta.mode(), meta.mtime(), meta.mtime_nsec(),
            meta.ctime(), meta.ctime_nsec())
    }
    fn regular_stamp(dir: &File, name: &CStr) -> io::Result<Stamp> {
        let meta = open_at(dir, name, libc::O_PATH | libc::O_NOFOLLOW)?.metadata()?;
        if !meta.is_file() { return Err(io::ErrorKind::InvalidData.into()); }
        Ok(stamp(&meta))
    }
    fn same_directory(a: &File, b: &File) -> io::Result<bool> {
        let (a, b) = (a.metadata()?, b.metadata()?);
        Ok(a.is_dir() && b.is_dir() && a.dev() == b.dev() && a.ino() == b.ino())
    }

    fn open_beta(dir: &File) -> io::Result<File> {
        // First pin and check the regular inode without opening a FIFO or
        // device for reading. Reopen only this process's pinned descriptor.
        let pinned = open_at(dir, c"beta", libc::O_PATH | libc::O_NOFOLLOW)?;
        let meta = pinned.metadata()?;
        if !meta.is_file() || meta.len() > MARKER_LIMIT { return Err(io::ErrorKind::InvalidData.into()); }
        let beta = OpenOptions::new().read(true).custom_flags(libc::O_NONBLOCK | libc::O_CLOEXEC)
            .open(format!("/proc/self/fd/{}", pinned.as_raw_fd()))?;
        if stamp(&beta.metadata()?) != stamp(&meta) { return Err(io::ErrorKind::InvalidData.into()); }
        Ok(beta)
    }
    fn read_selected(root_path: &Path) -> Option<SteamClientChannel> {
        read_selected_with(root_path, open_beta)
    }
    fn read_selected_with(root_path: &Path, open_marker: impl FnOnce(&File) -> io::Result<File>)
        -> Option<SteamClientChannel>
    {
        let root = open_root(root_path).ok()?;
        // Match the real root rule; do not accept a package-only arbitrary path.
        let _steamapps = open_at(&root, c"steamapps", libc::O_PATH | libc::O_DIRECTORY).ok()?;
        let dir = package(&root).ok()?;
        let beta = open_marker(&dir).ok()?;
        let before = beta.metadata().ok()?;
        if !before.is_file() || before.len() > MARKER_LIMIT { return None; }
        let mut marker = Vec::new();
        (&beta).take(MARKER_LIMIT).read_to_end(&mut marker).ok()?;
        if marker.len() as u64 != before.len() || stamp(&beta.metadata().ok()?) != stamp(&before) {
            return None;
        }
        // Exact whitelist before even looking at two specifically named files.
        confirmed_steam_channel(&marker, [true, true])?;
        let installed = regular_stamp(&dir, INSTALLED).ok()?;
        let manifest = regular_stamp(&dir, MANIFEST).ok()?;
        // Reject replacement or a mixed observation, including same-name
        // symlink substitution, rather than applying the prior selection.
        if regular_stamp(&dir, c"beta").ok()? != stamp(&before)
            || regular_stamp(&dir, INSTALLED).ok()? != installed
            || regular_stamp(&dir, MANIFEST).ok()? != manifest
            || !same_directory(&dir, &package(&root).ok()?).ok()?
            || !same_directory(&root, &open_root(root_path).ok()?).ok()?
        { return None; }
        confirmed_steam_channel(&marker, [true, true])
    }
    #[cfg(all(target_arch = "aarch64", not(test)))]
    pub(super) fn inspect() -> Option<SteamClientChannel> {
        if client::store::preview_root().is_some() || client::store::qa_transfers_active() { return None; }
        let root = local::find_steam_root()?;
        let channel = read_selected(&root)?;
        (local::find_steam_root().as_ref() == Some(&root)).then_some(channel)
    }

    #[cfg(test)]
    #[test]
    fn w52_steam_channel_reads_only_exact_regular_package_evidence() {
        use std::fs;
        use std::os::unix::fs::symlink;
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let package = root.join("package");
        fs::create_dir(root.join("steamapps")).unwrap();
        fs::create_dir(&package).unwrap();
        let beta = package.join("beta");
        let installed = package.join(INSTALLED.to_str().unwrap());
        let manifest = package.join(MANIFEST.to_str().unwrap());
        fs::write(&installed, b"synthetic").unwrap();
        fs::write(&manifest, b"synthetic").unwrap();
        assert_eq!(read_selected(root), None); // paired filenames alone are not evidence
        for value in [b"".as_slice(), b"steamdeck_stable\n", b"steamdeck_beta",
            b"xsteamdeck_stable", &[b'x'; 97]] {
            fs::write(&beta, value).unwrap();
            assert_eq!(read_selected(root), None);
        }
        fs::write(&beta, b"steamdeck_stable").unwrap();
        assert_eq!(read_selected(root), Some(SteamClientChannel::Stable));
        assert_eq!(read_selected_with(root, |_| Err(io::ErrorKind::PermissionDenied.into())), None);
        fs::remove_file(&manifest).unwrap();
        assert_eq!(read_selected(root), None);
        symlink(&installed, &manifest).unwrap();
        assert_eq!(read_selected(root), None);
        fs::remove_file(&manifest).unwrap();
        fs::write(&manifest, b"synthetic").unwrap();
        fs::remove_file(&beta).unwrap();
        symlink(&installed, &beta).unwrap();
        assert_eq!(read_selected(root), None);
        fs::remove_file(&beta).unwrap();
        fs::create_dir(&beta).unwrap();
        assert_eq!(read_selected(root), None);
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

    /// No commands, user overrides or bus activation. Follow only
    /// the kernel's boot-selected OSTree link, not the first/staged deployment.
    pub(super) fn inspect_installed() -> Option<InstalledOs> {
        const RELEASE: &str = "usr/lib/os-release";
        const RELEASE_LIMIT: u64 = 16_384;
        let release = trusted_file(&Path::new("/").join(RELEASE), RELEASE_LIMIT).ok()?;
        let version = installed::version(&release)?;
        #[cfg(not(test))]
        let boot_id = proc_text("/proc/sys/kernel/random/boot_id").ok();
        let read_deployment = || {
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
            let checksum = name.split_once('.')?.0.to_owned();
            let image = installed::image(&origin);
            Some((stateroot.to_owned(), checksum, origin, image))
        };
        let booted = read_deployment();
        let image = booted.as_ref().and_then(|(_, _, _, image)| image.clone());
        #[cfg(not(test))]
        let cached_hint = (|| {
            use super::super::native_os_status::{BootIdentity, inspect};
            let boot_id = boot_id.as_deref()?.trim();
            let (stateroot, checksum, _, _) = booted.as_ref()?;
            let identity = BootIdentity::new(boot_id, stateroot, checksum)?;
            let hint = inspect(&identity)?;
            let after = proc_text("/proc/sys/kernel/random/boot_id").ok()?;
            (after.trim() == boot_id && read_deployment() == booted
                && trusted_file(&Path::new("/").join(RELEASE), RELEASE_LIMIT).ok()? == release)
                .then_some(hint)
        })();
        #[cfg(test)]
        let cached_hint = None;
        Some(InstalledOs { version, image, cached_hint })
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
