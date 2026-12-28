//! Aurora-owned slideshow timers. No display, suspend, or system action.
use serde::{Deserialize, Deserializer, Serialize};
use std::{
    io::{self, ErrorKind, Read},
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
    time::{Duration, Instant},
};

const FILENAME: &str = "game_saver_policy.json";
const VERSION: u8 = 1;
const MAX_MINS: u16 = 240;
const LIMIT: u64 = 64 * 1024;
const POLL: Duration = Duration::from_secs(5);
const MAX_AGE: Duration = Duration::from_secs(15);
pub(crate) const PRESETS: [u16; 6] = [0, 5, 10, 15, 30, 60];

fn version<'de, D: Deserializer<'de>>(d: D) -> Result<u8, D::Error> {
    let v = u8::deserialize(d)?;
    if v == VERSION { Ok(v) } else { Err(serde::de::Error::custom("unsupported screensaver preference version")) }
}

fn minutes<'de, D: Deserializer<'de>>(d: D) -> Result<u16, D::Error> {
    let v = u16::deserialize(d)?;
    if v <= MAX_MINS { Ok(v) } else { Err(serde::de::Error::custom("invalid screensaver timeout")) }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct Policy {
    #[serde(deserialize_with = "version")]
    version: u8,
    #[serde(deserialize_with = "minutes")]
    ac_minutes: u16,
    #[serde(deserialize_with = "minutes")]
    battery_minutes: u16,
}

impl Default for Policy {
    fn default() -> Self {
        Self { version: VERSION, ac_minutes: 0, battery_minutes: 0 }
    }
}

impl Policy {
    pub(crate) fn minutes(self, on_ac: bool) -> u16 {
        if on_ac { self.ac_minutes } else { self.battery_minutes }
    }

    fn edited(self, on_ac: bool, minutes: u16) -> Option<Self> {
        if !PRESETS.contains(&minutes) { return None; }
        let mut next = self;
        if on_ac { next.ac_minutes = minutes; } else { next.battery_minutes = minutes; }
        (next != self).then_some(next)
    }
}

fn read_at(path: &Path) -> io::Result<Policy> {
    let meta = match std::fs::symlink_metadata(path) {
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(Policy::default()),
        other => other?,
    };
    if !meta.is_file() || meta.len() > LIMIT {
        return Err(io::Error::new(ErrorKind::InvalidData, "invalid screensaver preference file"));
    }
    let mut opts = std::fs::OpenOptions::new();
    opts.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    let file = opts.open(path)?;
    if !file.metadata()?.is_file() {
        return Err(io::Error::new(ErrorKind::InvalidData, "screensaver preference changed type"));
    }
    let mut bytes = Vec::new();
    file.take(LIMIT + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > LIMIT {
        return Err(io::Error::new(ErrorKind::InvalidData, "screensaver preference oversized"));
    }
    let raw: serde_json::Value = serde_json::from_slice(&bytes).map_err(|e| io::Error::new(ErrorKind::InvalidData, e))?;
    if !raw.is_object() { return Err(io::Error::new(ErrorKind::InvalidData, "invalid screensaver preference document")); }
    serde_json::from_value(raw).map_err(|e| io::Error::new(ErrorKind::InvalidData, e))
}

#[derive(Clone, Copy, Debug)]
enum Work {
    Read,
    Save { before: Policy, after: Policy },
}

#[derive(Clone, Copy, Debug)]
struct Receipt {
    observed: Option<Policy>,
    failed: bool,
}

impl Receipt {
    fn unknown() -> Self { Self { observed: None, failed: true } }
}

fn perform_at(path: &Path, work: Work) -> Receipt {
    match work {
        Work::Read => match read_at(path) {
            Ok(actual) => Receipt { observed: Some(actual), failed: false },
            Err(_) => Receipt::unknown(),
        },
        Work::Save { before, after } => {
            // Existing field-level compare-and-merge preserves independent
            // AC/battery edits and unknown siblings. It serializes local
            // writers, compares the original bytes and verifies replacement.
            // The strict typed deserializer rejects future/invalid schemas.
            let saved = read_at(path).and_then(|_| {
                super::persist_preference_fields(path, &before, &after, Policy::default())
            });
            let observed = read_at(path).ok();
            let confirmed = saved.ok().is_some_and(|saved| Some(saved) == observed);
            Receipt { observed, failed: !confirmed }
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Snapshot {
    pub(crate) policy: Option<Policy>,
    pub(crate) busy: bool,
    pub(crate) saving: bool,
    pub(crate) failed: bool,
    revision: u64,
}

impl Snapshot {
    pub(crate) fn demo() -> Self {
        Self { policy: Some(Policy::default()), busy: false, saving: false, failed: false, revision: 0 }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Ticket {
    id: u64,
    saving: bool,
}

#[derive(Clone, Copy, Debug, Default)]
struct Cache {
    observed: Option<Policy>,
    sampled: Option<Instant>,
    last_attempt: Option<Instant>,
    pending: Option<Ticket>,
    revision: u64,
    failed: bool,
}

fn new_ticket(saving: bool) -> Ticket {
    static SEQ: AtomicU64 = AtomicU64::new(1);
    Ticket { id: SEQ.fetch_add(1, Ordering::Relaxed), saving }
}

impl Cache {
    fn snapshot(self, now: Instant) -> Snapshot {
        let fresh = self.sampled.is_some_and(|at| now.saturating_duration_since(at) < MAX_AGE);
        Snapshot {
            policy: self.observed.filter(|_| fresh),
            busy: self.pending.is_some(),
            saving: self.pending.is_some_and(|p| p.saving),
            failed: self.failed,
            revision: self.revision,
        }
    }

    fn begin_read(&mut self, now: Instant) -> Option<Ticket> {
        if self.pending.is_some()
            || self.last_attempt.is_some_and(|at| now.saturating_duration_since(at) < POLL)
        { return None; }
        let ticket = new_ticket(false);
        self.pending = Some(ticket);
        self.last_attempt = Some(now);
        Some(ticket)
    }

    fn begin_edit(&mut self, expected: Snapshot, on_ac: bool, mins: u16, now: Instant) -> Option<(Ticket, Work)> {
        let current = self.snapshot(now);
        if current.busy || current.revision != expected.revision || current.policy != expected.policy {
            return None;
        }
        let before = current.policy?;
        let after = before.edited(on_ac, mins)?;
        let ticket = new_ticket(true);
        self.pending = Some(ticket);
        self.last_attempt = Some(now);
        Some((ticket, Work::Save { before, after }))
    }

    fn finish(&mut self, ticket: Ticket, receipt: Receipt, now: Instant) -> bool {
        if self.pending != Some(ticket) { return false; }
        self.pending = None;
        self.observed = receipt.observed;
        self.sampled = receipt.observed.map(|_| now);
        self.failed = receipt.failed;
        self.last_attempt = Some(now);
        self.revision = ticket.id;
        true
    }
}

fn cache_id() -> egui::Id { egui::Id::unique("aurora-owned-game-saver-preference-1") }

fn complete(ctx: &egui::Context, ticket: Ticket, receipt: Receipt) {
    let now = Instant::now();
    let changed = ctx.data_mut(|d| {
        let Some(mut cache) = d.get_temp::<Cache>(cache_id()) else { return false; };
        if !cache.finish(ticket, receipt, now) { return false; }
        d.insert_temp(cache_id(), cache);
        true
    });
    if changed { ctx.request_repaint(); }
}

#[cfg(not(test))]
fn path() -> PathBuf {
    // config_dir may create a directory; it must run only on the worker.
    client::store::config_dir().join(FILENAME)
}

#[cfg(not(test))]
fn launch(ctx: &egui::Context, ticket: Ticket, work: Work) {
    let worker_ctx = ctx.clone();
    let spawn = std::thread::Builder::new().name("aurora-saver-preference".into()).spawn(move || {
        let receipt = std::panic::catch_unwind(|| perform_at(&path(), work))
            .unwrap_or_else(|_| Receipt::unknown());
        complete(&worker_ctx, ticket, receipt);
    });
    if spawn.is_err() { complete(ctx, ticket, Receipt::unknown()); }
}

#[cfg(test)]
fn launch(ctx: &egui::Context, ticket: Ticket, _work: Work) {
    // Desktop tests must never traverse a real profile. Pure tests exercise
    // perform_at with their own temporary path and inject receipts elsewhere.
    complete(ctx, ticket, Receipt::unknown());
}

fn poll(ctx: &egui::Context) {
    let now = Instant::now();
    let ticket = ctx.data_mut(|d| {
        let mut cache = d.get_temp::<Cache>(cache_id()).unwrap_or_default();
        let ticket = cache.begin_read(now);
        if ticket.is_some() { d.insert_temp(cache_id(), cache); }
        ticket
    });
    if let Some(ticket) = ticket { launch(ctx, ticket, Work::Read); }
}

fn snapshot_now(ctx: &egui::Context) -> Snapshot {
    let now = Instant::now();
    ctx.data(|d| d.get_temp::<Cache>(cache_id()).unwrap_or_default().snapshot(now))
}

/// Runtime contract: read only a cached confirmed independent preference.
/// Unknown, stale, failed read and the missing initial cache are all off.
pub(crate) fn saver_minutes(ctx: &egui::Context, on_ac: bool) -> u16 {
    poll(ctx);
    snapshot_now(ctx).policy.map_or(0, |p| p.minutes(on_ac))
}

/// Only the visible preference page requests periodic UI readback refreshes.
pub(crate) fn snapshot(ctx: &egui::Context) -> Snapshot {
    poll(ctx);
    ctx.request_repaint_after(POLL);
    snapshot_now(ctx)
}

pub(crate) fn update(ctx: &egui::Context, expected: Snapshot, on_ac: bool, mins: u16) -> bool {
    let now = Instant::now();
    let operation = ctx.data_mut(|d| {
        let mut cache = d.get_temp::<Cache>(cache_id())?;
        let operation = cache.begin_edit(expected, on_ac, mins, now)?;
        d.insert_temp(cache_id(), cache);
        Some(operation)
    });
    let Some((ticket, work)) = operation else { return false; };
    launch(ctx, ticket, work);
    ctx.request_repaint();
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn w49_saver_defaults_off_and_exact_confirmed_cache_never_predicts_a_write() {
        let now = Instant::now();
        let mut cache = Cache::default();
        assert_eq!(cache.snapshot(now).policy, None);
        assert!(cache.begin_edit(cache.snapshot(now), true, 5, now).is_none());
        let read = cache.begin_read(now).unwrap();
        assert!(cache.begin_read(now + Duration::from_millis(1)).is_none());
        assert!(cache.finish(read, Receipt { observed: Some(Policy::default()), failed: false }, now));
        let seen = cache.snapshot(now);
        assert_eq!(seen.policy.unwrap().minutes(true), 0);
        assert_eq!(seen.policy.unwrap().minutes(false), 0);
        let (edit, work) = cache.begin_edit(seen, true, 5, now).unwrap();
        assert!(cache.snapshot(now).saving);
        assert_eq!(cache.snapshot(now).policy, seen.policy);
        assert!(cache.begin_edit(seen, false, 15, now).is_none());
        assert!(!cache.finish(read, Receipt::unknown(), now));
        let Work::Save { after, .. } = work else { unreachable!() };
        assert!(cache.finish(edit, Receipt { observed: Some(after), failed: false }, now));
        assert_eq!(cache.snapshot(now).policy.unwrap().minutes(true), 5);
        assert_eq!(cache.snapshot(now).policy.unwrap().minutes(false), 0);
        assert!(cache.begin_edit(seen, false, 15, now).is_none());
        assert_eq!(cache.snapshot(now + MAX_AGE).policy, None);
        let ctx = egui::Context::default();
        ctx.data_mut(|d| d.insert_temp(cache_id(), cache));
        assert_eq!(saver_minutes(&ctx, true), 5);
        assert_eq!(saver_minutes(&ctx, false), 0);
    }

    #[test]
    fn w49_saver_private_fixture_cas_preserves_other_source_and_unknown_fields() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join(FILENAME);
        let before = read_at(&path).unwrap();
        assert_eq!(before, Policy::default());
        let ac = before.edited(true, 5).unwrap();
        let battery = before.edited(false, 15).unwrap();
        // A different source changed since the displayed snapshot.
        std::fs::write(&path, br#"{"version":1,"ac_minutes":0,"battery_minutes":15,"future":7}"#).unwrap();
        let result = perform_at(&path, Work::Save { before, after: ac });
        assert!(!result.failed);
        assert_eq!(result.observed.unwrap().minutes(true), 5);
        assert_eq!(result.observed.unwrap().minutes(false), 15);
        let raw: serde_json::Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        assert_eq!(raw["future"], 7);
        let unchanged = std::fs::read(&path).unwrap();
        let stale = perform_at(&path, Work::Save { before, after: before.edited(true, 30).unwrap() });
        assert!(stale.failed);
        assert_eq!(stale.observed, result.observed);
        assert_eq!(std::fs::read(&path).unwrap(), unchanged);
        assert_eq!(battery.minutes(true), 0);
        // Invalid future version is not silently overwritten or clamped.
        let bad = br#"{"version":2,"ac_minutes":5,"battery_minutes":15}"#;
        std::fs::write(&path, bad).unwrap();
        let failed = perform_at(&path, Work::Save { before, after: ac });
        assert!(failed.failed && failed.observed.is_none());
        assert_eq!(std::fs::read(&path).unwrap(), bad.as_slice());
        assert!(serde_json::from_str::<Policy>(r#"{"ac_minutes":241}"#).is_err());
    }

    #[test]
    fn w49_saver_refresh_failure_retires_authority_and_does_not_retry_a_write() {
        let now = Instant::now();
        let mut cache = Cache::default();
        let read = cache.begin_read(now).unwrap();
        assert!(cache.finish(read, Receipt { observed: Some(Policy::default()), failed: false }, now));
        let seen = cache.snapshot(now);
        let (edit, _) = cache.begin_edit(seen, false, 10, now).unwrap();
        assert!(cache.finish(edit, Receipt { observed: Some(Policy::default()), failed: true }, now));
        assert!(cache.snapshot(now).failed);
        assert_eq!(cache.snapshot(now).policy.unwrap().minutes(false), 0);
        assert!(cache.begin_read(now).is_none());
        let read = cache.begin_read(now + POLL).unwrap();
        assert!(cache.finish(read, Receipt::unknown(), now + POLL));
        assert_eq!(cache.snapshot(now + POLL).policy, None);
        assert!(cache.begin_edit(seen, false, 10, now + POLL).is_none());
        assert!(cache.begin_read(now + POLL).is_none());
    }
}
