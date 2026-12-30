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
    pub(crate) revision: u64,
}

impl Snapshot {
    pub(crate) fn demo() -> Self {
        Self { policy: Some(Policy::default()), busy: false, saving: false, failed: false, revision: 0 }
    }

    pub(crate) fn editable_policy(self) -> Option<Policy> {
        self.policy.filter(|_| !self.saving)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Ticket {
    id: u64,
    saving: bool,
    requested: Instant,
}

impl Ticket {
    fn fresh(self, now: Instant) -> bool {
        now.checked_duration_since(self.requested).is_some_and(|age| age < MAX_AGE)
    }
}

#[derive(Clone, Copy, Debug, Default)]
struct Cache {
    observed: Option<Policy>,
    sampled: Option<Instant>,
    last_attempt: Option<Instant>,
    pending: Option<Ticket>,
    // A retired read has no authority but may still be blocked in the OS.
    // Bound recovery to one replacement rather than spawning on every expiry.
    retired_read: Option<Ticket>,
    revision: u64,
    failed: bool,
}

fn new_ticket(saving: bool, requested: Instant) -> Ticket {
    static SEQ: AtomicU64 = AtomicU64::new(1);
    Ticket { id: SEQ.fetch_add(1, Ordering::Relaxed), saving, requested }
}

impl Cache {
    fn snapshot(self, now: Instant) -> Snapshot {
        let fresh = self.sampled.is_some_and(|at| now.saturating_duration_since(at) < MAX_AGE);
        let active = self.pending.filter(|ticket| ticket.fresh(now));
        let overdue = self.pending.is_some() && active.is_none();
        Snapshot {
            policy: self.observed.filter(|_| fresh),
            busy: active.is_some(),
            saving: active.is_some_and(|p| p.saving),
            failed: self.failed || overdue,
            revision: self.revision,
        }
    }

    fn begin_read(&mut self, now: Instant) -> Option<Ticket> {
        if self.last_attempt.is_some_and(|at| now.saturating_duration_since(at) < POLL) {
            return None;
        }
        if let Some(pending) = self.pending {
            if pending.saving || pending.fresh(now) || self.retired_read.is_some() { return None; }
            self.retired_read = Some(pending);
        }
        let ticket = new_ticket(false, now);
        self.pending = Some(ticket);
        self.last_attempt = Some(now);
        Some(ticket)
    }

    fn begin_edit(&mut self, expected: Snapshot, on_ac: bool, mins: u16, now: Instant) -> Option<(Ticket, Work)> {
        if self.pending.is_some_and(|pending| pending.saving)
            || (self.pending.is_some() && self.retired_read.is_some())
        { return None; }
        let current = self.snapshot(now);
        let before = current.editable_policy()?;
        if current.revision != expected.revision || expected.editable_policy() != Some(before) {
            return None;
        }
        let after = before.edited(on_ac, mins)?;
        // A fresh, still-reviewed policy can supersede a passive read.
        // The save worker compares against disk; the old read ticket cannot
        // publish after this explicit edit claims the slot.
        self.retired_read = self.pending.take().or(self.retired_read);
        let ticket = new_ticket(true, now);
        self.pending = Some(ticket);
        self.last_attempt = Some(now);
        Some((ticket, Work::Save { before, after }))
    }

    fn finish(&mut self, ticket: Ticket, receipt: Receipt, now: Instant) -> bool {
        if self.retired_read == Some(ticket) {
            self.retired_read = None;
            return true; // Release capacity only; never publish this receipt.
        }
        if self.pending != Some(ticket) { return false; }
        self.pending = None;
        if !ticket.fresh(now) {
            // Especially for a timed-out save, completion says only that I/O
            // ended. A new passive read must establish any disk authority.
            self.observed = None;
            self.sampled = None;
            self.failed = true;
            self.revision = ticket.id;
            self.last_attempt = None;
            return true;
        }
        let unchanged_read = !ticket.saving && !self.failed && !receipt.failed
            && self.snapshot(now).policy.is_some_and(|policy| receipt.observed == Some(policy));
        self.observed = receipt.observed;
        self.sampled = receipt.observed.map(|_| ticket.requested);
        self.failed = receipt.failed;
        self.last_attempt = Some(now);
        if !unchanged_read {
            self.revision = ticket.id;
        }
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
    fn w52_saver_passive_refresh_keeps_a_fresh_review_and_yields_to_an_explicit_edit() {
        let at = Instant::now();
        let mut cache = Cache::default();
        let saved = Policy::default();
        let first = cache.begin_read(at).unwrap();
        let unchanged = Receipt { observed: Some(saved), failed: false };
        assert!(cache.finish(first, unchanged, at));
        let reviewed = cache.snapshot(at);

        let poll = at + POLL;
        let passive = cache.begin_read(poll).unwrap();
        let during = cache.snapshot(poll);
        assert!(during.busy && !during.saving);
        assert_eq!(during.editable_policy(), Some(saved));
        assert!(cache.finish(passive, unchanged, poll));
        assert_eq!(cache.snapshot(poll).revision, reviewed.revision);

        let next = poll + POLL;
        let pending_read = cache.begin_read(next).unwrap();
        let (ticket, work) = cache.begin_edit(reviewed, false, 15, next).unwrap();
        assert!(cache.snapshot(next).saving);
        assert_eq!(cache.snapshot(next).editable_policy(), None);
        assert!(cache.finish(pending_read, unchanged, next));
        assert!(cache.snapshot(next).saving);
        assert_eq!(cache.snapshot(next).policy, Some(saved));
        let Work::Save { before, after } = work else { unreachable!() };
        assert_eq!(before, saved);
        assert_eq!((after.minutes(true), after.minutes(false)), (saved.minutes(true), 15));
        assert!(cache.finish(ticket, Receipt { observed: Some(after), failed: false }, next));
        assert_eq!(cache.snapshot(next).policy, Some(after));
        assert!(cache.begin_edit(reviewed, true, 10, next).is_none());
    }

    #[test]
    fn w52_saver_expired_or_changed_readback_cannot_resurrect_a_review() {
        let at = Instant::now();
        let mut cache = Cache::default();
        let saved = Policy::default();
        let unchanged = Receipt { observed: Some(saved), failed: false };
        let first = cache.begin_read(at).unwrap();
        assert!(cache.finish(first, unchanged, at));
        let old = cache.snapshot(at);

        let pending = cache.begin_read(at + POLL).unwrap();
        let expired = at + MAX_AGE;
        assert_eq!(cache.snapshot(expired).editable_policy(), None);
        assert!(cache.begin_edit(old, false, 15, expired).is_none());
        assert!(cache.finish(pending, unchanged, expired));
        let refreshed = cache.snapshot(expired);
        assert_ne!(refreshed.revision, old.revision);
        assert!(cache.begin_edit(old, false, 15, expired).is_none());

        let changed_at = expired + POLL;
        let changed = cache.begin_read(changed_at).unwrap();
        let other = saved.edited(true, 5).unwrap();
        assert!(cache.finish(changed, Receipt { observed: Some(other), failed: false }, changed_at));
        let restored_at = changed_at + POLL;
        let restored = cache.begin_read(restored_at).unwrap();
        assert!(cache.finish(restored, unchanged, restored_at));
        assert_eq!(cache.snapshot(restored_at).policy, refreshed.policy);
        assert_ne!(cache.snapshot(restored_at).revision, refreshed.revision);
        assert!(cache.begin_edit(refreshed, false, 15, restored_at).is_none());
    }

    #[test]
    fn w53_saver_pending_window_cannot_renew_authority_from_late_completion() {
        let at = Instant::now();
        let mut cache = Cache::default();
        let initial = Policy::default().edited(true, 5).unwrap();
        let receipt = |policy| Receipt { observed: Some(policy), failed: false };
        let first = cache.begin_read(at).unwrap();
        assert!(cache.finish(first, receipt(initial), at));

        let start = at + POLL;
        let blocked = cache.begin_read(start).unwrap();
        assert_eq!(cache.snapshot(at + MAX_AGE - Duration::from_millis(1)).policy, Some(initial));
        assert_eq!(cache.snapshot(at + MAX_AGE).policy, None);
        let timeout = start + MAX_AGE;
        let view = cache.snapshot(timeout);
        assert!(!view.busy && !view.saving && view.failed);
        let replacement = cache.begin_read(timeout).unwrap();
        assert!(cache.begin_read(timeout + MAX_AGE).is_none());
        let fresh = initial.edited(false, 15).unwrap();
        assert!(cache.finish(replacement, receipt(fresh), timeout + POLL));
        assert!(cache.finish(blocked, receipt(initial), timeout + POLL));
        assert_eq!(cache.snapshot(timeout + POLL).policy, Some(fresh));

        let now = timeout + POLL;
        let review = cache.snapshot(now);
        let (edit, _) = cache.begin_edit(review, true, 30, now).unwrap();
        let late = now + MAX_AGE + POLL;
        let overdue = cache.snapshot(late);
        assert_eq!(overdue.policy, None);
        assert!(!overdue.busy && !overdue.saving && overdue.failed);
        assert!(cache.begin_read(late).is_none());
        assert!(cache.begin_edit(review, false, 60, late).is_none());
        let on_disk = fresh.edited(true, 30).unwrap();
        assert!(cache.finish(edit, receipt(on_disk), late));
        assert_eq!(cache.snapshot(late).policy, None);
        let readback = cache.begin_read(late).unwrap();
        assert!(cache.finish(readback, receipt(on_disk), late + POLL));
        assert_eq!(cache.snapshot(late + POLL).policy, Some(on_disk));
        assert_eq!(cache.snapshot(late + MAX_AGE).policy, None);
        assert!(cache.begin_edit(review, false, 60, late + POLL).is_none());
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

    #[test]
    fn m29d_saver_rejects_demo_invalid_presets_and_corrupt_documents_without_mutating_disk() {
        let now = Instant::now();
        let mut cache = Cache::default();
        let read = cache.begin_read(now).unwrap();
        let confirmed = Policy::default();
        assert!(cache.finish(read, Receipt { observed: Some(confirmed), failed: false }, now));
        let reviewed = cache.snapshot(now);

        // Start a passive read; invalid/no-op/demo edits must leave it undisturbed.
        let poll = now + POLL;
        let passive = cache.begin_read(poll).unwrap();
        assert!(cache.begin_edit(Snapshot::demo(), true, 5, poll).is_none());
        assert!(cache.begin_edit(reviewed, true, 0, poll).is_none()); // no-op
        for invalid in [7_u16, 240, u16::MAX] {
            assert!(cache.begin_edit(reviewed, true, invalid, poll).is_none());
        }
        assert!(cache.finish(passive, Receipt { observed: Some(confirmed), failed: false }, poll));
        assert_eq!(cache.snapshot(poll).revision, reviewed.revision);

        // Valid non-preset on-disk minutes read cleanly and keep the untouched source on edit.
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join(FILENAME);
        std::fs::write(&path, br#"{"version":1,"ac_minutes":7,"battery_minutes":20}"#).unwrap();
        let custom = read_at(&path).unwrap();
        assert_eq!((custom.minutes(true), custom.minutes(false)), (7, 20));
        assert!(custom.edited(true, 7).is_none());
        let next = custom.edited(true, 10).unwrap();
        let saved = perform_at(&path, Work::Save { before: custom, after: next });
        assert!(!saved.failed);
        assert_eq!(saved.observed.map(|p| (p.minutes(true), p.minutes(false))), Some((10, 20)));

        // Non-object JSON, malformed JSON, and oversized files fail closed without rewriting disk.
        let oversized = vec![b' '; (LIMIT + 1) as usize];
        for bad in [b"[]".as_slice(), b"{bad".as_slice(), oversized.as_slice()] {
            std::fs::write(&path, bad).unwrap();
            let read_res = perform_at(&path, Work::Read);
            assert!(read_res.failed && read_res.observed.is_none());
            let save_res = perform_at(&path, Work::Save { before: custom, after: next });
            assert!(save_res.failed && save_res.observed.is_none());
            assert_eq!(std::fs::read(&path).unwrap(), bad);
        }
    }
}
