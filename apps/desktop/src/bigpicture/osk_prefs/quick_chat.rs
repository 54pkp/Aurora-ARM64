//! Private, owner-bound Quick Chat preference snapshots.
//! Callers admit the authenticated current owner and use a cloned snapshot
//! for explicit edits. This module neither inserts nor sends chat content.
use std::fmt;
use std::io;
use std::sync::{Condvar, Mutex, OnceLock};
use std::sync::atomic::{AtomicBool, Ordering};
use crate::bigpicture::system::accessibility::label_for;
use std::time::{Duration, Instant};

mod store;

const SLOT_COUNT: usize = 8;
const MAX_SLOT_SCALARS: usize = 256;
const MAX_SLOT_BYTES: usize = MAX_SLOT_SCALARS * 4;
const RETRY: Duration = Duration::from_secs(2);

#[derive(Clone, Copy, PartialEq, Eq)]
struct Stamp {
    owner: u64,
    epoch: u64,
    revision: u64,
    language: i18n::Lang,
}

/// Effective visible phrases; private provenance survives a clone. Editing
/// code must clone the actual current snapshot, not synthesize a witness.
#[derive(Clone, PartialEq, Eq)]
pub(crate) struct QuickSet {
    pub(crate) slots: [String; SLOT_COUNT],
    stamp: Stamp,
}

#[cfg(test)]
pub(in crate::bigpicture) fn synthetic_snapshot(owner: u64, revision: u64, value: &str) -> QuickSet {
    QuickSet {
        stamp: Stamp { owner, epoch: 1, revision, language: i18n::Lang::English },
        slots: std::array::from_fn(|_| value.to_owned()),
    }
}

impl fmt::Debug for QuickSet {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("QuickSet([redacted])")
    }
}

fn denied(kind: io::ErrorKind) -> io::Error {
    io::Error::new(kind, "quick chat preferences unavailable or changed")
}

fn valid(text: &str) -> bool {
    text.len() <= MAX_SLOT_BYTES
        && text.chars().count() <= MAX_SLOT_SCALARS
        && !text.chars().any(|c| c.is_control()
            || matches!(c, '\u{2028}' | '\u{2029}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}'))
}

/// Only these fixed public default phrases are ever localized. Use the
/// embedded Aurora catalog, not the official optional disk-backed token
/// lookup: even first-frame snapshot and locale changes perform no file IO.
/// A user's custom text starting with '#' is always literal.
fn default_for(index: usize, language: i18n::Lang) -> String {
    let fallback = match index {
        0 => label_for!(language, t!("Hello!")),
        1 => label_for!(language, t!("Yes")),
        2 => label_for!(language, t!("No")),
        3 => label_for!(language, t!("Want to play?")),
        4 => label_for!(language, t!("Give me a few minutes")),
        5 => label_for!(language, t!("Ready")),
        6 => label_for!(language, t!("Invite me")),
        7 => label_for!(language, t!("Can't pause right now")),
        _ => return String::new(),
    };
    fallback.to_owned()
}

fn defaults(language: i18n::Lang) -> [String; SLOT_COUNT] {
    std::array::from_fn(|i| default_for(i, language))
}

enum Phase {
    Idle,
    Loading,
    Ready(store::Record),
    Saving,
    Failed(Instant),
}

struct Cache {
    owner: u64,
    epoch: u64,
    phase: Phase,
    pending: Option<(u64, u64)>,
    worker_started: bool,
}

impl Default for Cache {
    fn default() -> Self {
        Self { owner: 0, epoch: 0, phase: Phase::Idle, pending: None, worker_started: false }
    }
}

impl Cache {
    fn select(&mut self, owner: u64) {
        if self.owner != owner {
            self.owner = owner;
            self.epoch = self.epoch.wrapping_add(1);
            self.phase = Phase::Idle;
            self.pending = None;
        }
    }

    fn matches(&self, owner: u64, epoch: u64) -> bool {
        owner != 0 && self.owner == owner && self.epoch == epoch
    }

    fn queue(&mut self, now: Instant) -> bool {
        if self.owner == 0 {
            return false;
        }
        if matches!(&self.phase, Phase::Idle)
            || matches!(&self.phase, Phase::Failed(at) if now >= *at)
        {
            self.phase = Phase::Loading;
            self.pending = Some((self.owner, self.epoch));
            return true;
        }
        false
    }

    fn finish_load(&mut self, owner: u64, epoch: u64, result: io::Result<store::Record>, now: Instant) {
        if self.matches(owner, epoch) && matches!(&self.phase, Phase::Loading) {
            self.phase = match result {
                Ok(record) if record.owner == owner => Phase::Ready(record),
                _ => Phase::Failed(now + RETRY),
            };
        }
    }

    fn ready(&self, language: i18n::Lang) -> Option<QuickSet> {
        let Phase::Ready(record) = &self.phase else { return None };
        if self.owner == 0 || record.owner != self.owner { return None }
        Some(record.snapshot(self.epoch, language))
    }
}

#[derive(Default)]
struct Engine {
    cache: Mutex<Cache>,
    wake: Condvar,
    start_failed: AtomicBool,
}

fn engine() -> &'static Engine {
    static ENGINE: OnceLock<Engine> = OnceLock::new();
    ENGINE.get_or_init(Engine::default)
}

fn worker(engine: &'static Engine) {
    loop {
        let (owner, epoch) = {
            let Ok(mut cache) = engine.cache.lock() else { return };
            loop {
                if let Some(request) = cache.pending.take() { break request; }
                let Ok(next) = engine.wake.wait(cache) else { return };
                cache = next;
            }
        };
        let result = store::load(owner);
        let Ok(mut cache) = engine.cache.lock() else { return };
        cache.finish_load(owner, epoch, result, Instant::now());
    }
}

/// Hot-path read: no filesystem I/O or blocking lock. At most one worker
/// and one replacement request; an A→B→A account switch invalidates old A.
/// On logout callers may pass zero to drop the previous owner's snapshot.
pub(crate) fn snapshot(owner: u64) -> Option<QuickSet> {
    #[cfg(test)]
    {
        // All tests use pure synthetic Cache/Record fixtures, never actual
        // host configuration even when UI paths exercise this API.
        let _ = owner;
        None
    }
    #[cfg(not(test))]
    {
        let engine = engine();
        let mut cache = engine.cache.try_lock().ok()?;
        cache.select(owner);
        if engine.start_failed.swap(false, Ordering::AcqRel) {
            cache.worker_started = false;
            cache.pending = None;
            if matches!(&cache.phase, Phase::Loading) {
                cache.phase = Phase::Failed(Instant::now() + RETRY);
            }
        }
        if owner == 0 { return None; }
        if let Some(ready) = cache.ready(i18n::language()) {
            return Some(ready);
        }
        let queued = cache.queue(Instant::now());
        let start = cache.pending.is_some() && !cache.worker_started;
        if start { cache.worker_started = true; }
        drop(cache);
        if start && std::thread::Builder::new().name("aurora-private-quick-chat".into())
            .spawn(move || worker(engine)).is_err()
        {
            // Record a failed spawn without waiting for the cache lock;
            // the next poll retires loading and applies a bounded retry.
            engine.start_failed.store(true, Ordering::Release);
            return None;
        }
        if queued { engine.wake.notify_one(); }
        None
    }
}

/// Explicit commit only. Compare both the active snapshot's private
/// revision/owner/epoch and the independently locked on-disk record before
/// replacement. Failure never populates a speculative new cache value.
pub(crate) fn save(owner: u64, before: &QuickSet, after: &QuickSet) -> io::Result<()> {
    #[cfg(test)]
    {
        let _ = (owner, before, after);
        Err(denied(io::ErrorKind::PermissionDenied))
    }
    #[cfg(not(test))]
    {
        let engine = engine();
        let (base, desired, epoch) = {
            let mut cache = engine.cache.lock().map_err(|_| denied(io::ErrorKind::Other))?;
            if owner == 0 || before.stamp.owner != owner || after.stamp != before.stamp
                || !cache.matches(owner, before.stamp.epoch)
                || cache.ready(i18n::language()).as_ref() != Some(before)
            {
                return Err(denied(io::ErrorKind::WouldBlock));
            }
            let Phase::Ready(record) = &cache.phase else { return Err(denied(io::ErrorKind::WouldBlock)) };
            let base = record.clone();
            let desired = base.edited(before, after)?;
            let epoch = cache.epoch;
            cache.phase = Phase::Saving;
            (base, desired, epoch)
        };
        // A no-op against the rendered snapshot is not proof that it still
        // matches disk. Verify without creating a file or advancing revision.
        let result = match &desired {
            Some(next) => store::commit(owner, &base, next, engine, epoch),
            None => store::verify_unchanged(&base, store::load),
        };
        let mut cache = engine.cache.lock().map_err(|_| denied(io::ErrorKind::Other))?;
        if !cache.matches(owner, epoch) || !matches!(&cache.phase, Phase::Saving) {
            return Err(denied(io::ErrorKind::WouldBlock));
        }
        match result {
            Ok(verified) => {
                cache.phase = Phase::Ready(verified);
                Ok(())
            }
            Err(error) => {
                // External edit, malformed/replaced file, or failed readback:
                // re-read on a bounded retry, never expose a fabricated value.
                cache.phase = Phase::Failed(Instant::now() + RETRY);
                Err(error)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn w50_quick_chat_owner_epoch_fences_old_load_and_redacts_debug() {
        let now = Instant::now();
        let mut cache = Cache::default();
        cache.select(17);
        assert!(cache.queue(now));
        let old = cache.epoch;
        cache.select(29);
        assert!(cache.queue(now));
        let other = cache.epoch;
        cache.select(17);
        assert!(cache.queue(now));
        cache.finish_load(17, old, Ok(store::Record::blank(17)), now);
        cache.finish_load(29, other, Ok(store::Record::blank(29)), now);
        assert!(cache.ready(i18n::Lang::English).is_none());
        let current = cache.epoch;
        cache.finish_load(17, current, Ok(store::Record::blank(17)), now);
        let mut snapshot = cache.ready(i18n::Lang::English).unwrap();
        snapshot.slots[0] = "synthetic private fixture".into();
        assert!(!format!("{snapshot:?}").contains("fixture"));
        cache.select(0);
        assert!(cache.ready(i18n::Lang::English).is_none());
        assert!(!cache.queue(now));
        cache.select(29);
        cache.queue(now);
        let epoch = cache.epoch;
        cache.finish_load(29, epoch, Err(denied(io::ErrorKind::InvalidData)), now);
        assert!(!cache.queue(now));
        assert!(cache.queue(now + RETRY));
    }

    #[test]
    fn w50_quick_chat_single_line_unicode_and_whole_value_bounds() {
        assert!(valid("公开测试 👨‍👩‍👧 e\u{301}"));
        assert!(valid(&"中".repeat(MAX_SLOT_SCALARS)));
        assert!(!valid(&"中".repeat(MAX_SLOT_SCALARS + 1)));
        for text in ["bad\nline","bad\rline","bad\0", "bad\t", "bad\u{2028}", "bad\u{202e}"] {
            assert!(!valid(text));
        }
    }
}
