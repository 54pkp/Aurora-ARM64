//! Private, owner-bound Quick Chat preference snapshots.
//! Callers admit the authenticated current owner and use a cloned snapshot
//! for explicit edits. This module neither inserts nor sends chat content.
use std::fmt;
use std::io;
use std::sync::{Arc, Condvar, Mutex, OnceLock};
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

#[derive(Clone)]
pub(crate) struct SaveReceipt(Arc<PublicationWitness>);
struct PublicationWitness { owner:u64, epoch:u64, before:store::Record, expected:store::Record }
impl fmt::Debug for SaveReceipt {
    fn fmt(&self,f:&mut fmt::Formatter<'_>)->fmt::Result { f.write_str("SaveReceipt([redacted])") }
}
#[derive(Debug)]
pub(crate) enum SaveOutcome { Confirmed, Pending(SaveReceipt), NotPublished, Conflict }

// One consumer witness for a visible Settings visit. The identity stays
// private to the cache; an older visit cannot re-offer its request.
#[derive(Clone, Default)]
pub(crate) struct VisitRead(Arc<AtomicBool>);

enum WorkerRequest {
    Load { owner: u64, epoch: u64, generation: u64 },
    Confirm(SaveReceipt),
}
enum Phase {
    Idle,
    Loading,
    Ready(store::Record),
    Saving,
    AwaitingPublication(SaveReceipt),
    Failed(Instant),
}

struct Cache {
    owner: u64,
    epoch: u64,
    phase: Phase,
    load_generation: u64,
    visit_read: Option<VisitRead>,
    pending: Option<WorkerRequest>,
    confirm_in_flight: bool,
    completed_receipt: Option<(SaveReceipt,SaveOutcome)>,
    worker_started: bool,
}

impl Default for Cache {
    fn default() -> Self {
        Self { owner: 0, epoch: 0, phase: Phase::Idle, load_generation: 0, visit_read: None,
            pending: None, confirm_in_flight:false,
            completed_receipt:None, worker_started: false }
    }
}

impl Cache {
    fn select(&mut self, owner: u64) {
        if self.owner != owner {
            self.owner = owner;
            self.epoch = self.epoch.wrapping_add(1);
            self.phase = Phase::Idle;
            self.visit_read = None;
            self.pending = None;
            self.confirm_in_flight=false;
            self.completed_receipt=None;
        }
    }

    fn matches(&self, owner: u64, epoch: u64) -> bool {
        owner != 0 && self.owner == owner && self.epoch == epoch
    }

    fn begin_visit_read(&mut self, visit: &VisitRead) -> bool {
        if self.visit_read.as_ref().is_some_and(|active| Arc::ptr_eq(&active.0, &visit.0)) {
            return true;
        }
        // A fresh view is not entitled to cancel another view's unsettled
        // durable save. Wait without taking its receipt or worker slot.
        if self.owner == 0 || matches!(self.phase, Phase::Saving | Phase::AwaitingPublication(_))
            || visit.0.swap(true, Ordering::Relaxed)
        {
            return false;
        }
        self.visit_read = Some(visit.clone());
        if matches!(self.phase, Phase::Ready(_) | Phase::Loading) {
            // The next queue replaces either a warm cache or a read started
            // for a preceding visit. No previous result arms this view.
            self.phase = Phase::Idle;
        }
        true
    }

    fn queue(&mut self, now: Instant) -> bool {
        if self.owner == 0 {
            return false;
        }
        if matches!(&self.phase, Phase::Idle)
            || matches!(&self.phase, Phase::Failed(at) if now >= *at)
        {
            self.phase = Phase::Loading;
            self.load_generation = self.load_generation.wrapping_add(1);
            self.pending = Some(WorkerRequest::Load {
                owner: self.owner, epoch: self.epoch, generation: self.load_generation,
            });
            return true;
        }
        false
    }

    fn finish_load(&mut self, owner: u64, epoch: u64, generation: u64,
        result: io::Result<store::Record>, now: Instant)
    {
        if self.matches(owner, epoch) && self.load_generation == generation
            && matches!(&self.phase, Phase::Loading)
        {
            self.phase = match result {
                Ok(record) if record.owner == owner => Phase::Ready(record),
                _ => Phase::Failed(now + RETRY),
            };
        }
    }

    fn receipt_matches(&self,receipt:&SaveReceipt)->bool {
        self.matches(receipt.0.owner,receipt.0.epoch)
            && matches!(&self.phase,Phase::AwaitingPublication(active) if Arc::ptr_eq(&active.0,&receipt.0))
    }

    fn reconcile(&mut self,receipt:&SaveReceipt,result:io::Result<store::Record>)->SaveOutcome {
        if !self.receipt_matches(receipt) { return SaveOutcome::Conflict; }
        let Ok(record)=result else { return SaveOutcome::Pending(receipt.clone()); };
        if record.owner != receipt.0.owner {
            self.phase=Phase::Failed(Instant::now()+RETRY);
            return SaveOutcome::Conflict;
        }
        let outcome=if record==receipt.0.expected { SaveOutcome::Confirmed }
            else if record==receipt.0.before { SaveOutcome::NotPublished }
            else { SaveOutcome::Conflict };
        self.phase=Phase::Ready(record);
        outcome
    }

    fn finish_confirmation(&mut self,receipt:&SaveReceipt,result:io::Result<store::Record>) {
        if !self.receipt_matches(receipt) {return;}
        self.confirm_in_flight=false;
        let outcome=self.reconcile(receipt,result);
        if !matches!(outcome,SaveOutcome::Pending(_)) {
            self.completed_receipt=Some((receipt.clone(),outcome));
        }
    }

    /// Admit the live snapshot and prepare the exact record for the disk CAS.
    fn prepare_save(&mut self, owner: u64, before: &QuickSet, after: &QuickSet, language: i18n::Lang)
        -> io::Result<(store::Record, Option<store::Record>, u64)>
    {
        if owner == 0 || before.stamp.owner != owner || after.stamp != before.stamp
            || !self.matches(owner, before.stamp.epoch)
            || self.ready(language).as_ref() != Some(before)
        {
            return Err(denied(io::ErrorKind::WouldBlock));
        }
        let Phase::Ready(record) = &self.phase else { return Err(denied(io::ErrorKind::WouldBlock)) };
        let base = record.clone();
        let desired = base.edited(before, after)?;
        let epoch = self.epoch;
        self.phase = Phase::Saving;
        Ok((base, desired, epoch))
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
        let request = {
            let Ok(mut cache) = engine.cache.lock() else { return };
            loop {
                if let Some(request) = cache.pending.take() { break request; }
                let Ok(next) = engine.wake.wait(cache) else { return };
                cache = next;
            }
        };
        match request {
            WorkerRequest::Load { owner, epoch, generation } => {
                let result=store::load(owner);
                let Ok(mut cache)=engine.cache.lock() else{return;};
                cache.finish_load(owner,epoch,generation,result,Instant::now());
            }
            WorkerRequest::Confirm(receipt)=>{
                // Cancel an already retired request before directory IO.
                let live=engine.cache.lock().ok().is_some_and(|cache|cache.receipt_matches(&receipt));
                if live {
                    let result=store::confirm(receipt.0.owner);
                    let Ok(mut cache)=engine.cache.lock() else{return;};
                    cache.finish_confirmation(&receipt,result);
                }
            }
        }
    }
}

/// Hot-path read: no filesystem I/O or blocking lock. At most one worker
/// and one replacement request; an A→B→A account switch invalidates old A.
/// On logout callers may pass zero to drop the previous owner's snapshot.
pub(crate) fn snapshot(owner: u64) -> Option<QuickSet> {
    snapshot_inner(owner, None)
}

/// Fresh per-visit readback. This shares the existing nonblocking polling
/// and single worker; neither the view nor the worker writes preferences.
pub(crate) fn visit_snapshot(owner: u64, visit: &VisitRead) -> Option<QuickSet> {
    snapshot_inner(owner, Some(visit))
}

fn snapshot_inner(owner: u64, visit: Option<&VisitRead>) -> Option<QuickSet> {
    #[cfg(test)]
    {
        // All tests use pure synthetic Cache/Record fixtures, never actual
        // host configuration even when UI paths exercise this API.
        visit_fixture::snapshot(owner, visit)
    }
    #[cfg(not(test))]
    {
        let engine = engine();
        let mut cache = engine.cache.try_lock().ok()?;
        cache.select(owner);
        if engine.start_failed.swap(false, Ordering::AcqRel) {
            cache.worker_started = false;
            cache.pending = None;
            cache.confirm_in_flight=false;
            if matches!(&cache.phase, Phase::Loading) {
                cache.phase = Phase::Failed(Instant::now() + RETRY);
            }
        }
        if owner == 0 || visit.is_some_and(|visit| !cache.begin_visit_read(visit)) { return None; }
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

/// The parked theme preview may have lasted across an external file edit.
/// Retire the exact old Ready cache before reopening the field; the existing
/// worker refreshes it, no new privilege or write.
pub(crate) fn refresh_parked_after_cover(owner:u64,before:&QuickSet)->bool {
    #[cfg(test)] { let _=(owner,before); true }
    #[cfg(not(test))] {
        let Ok(mut cache)=engine().cache.try_lock() else{return false;};
        if cache.matches(owner,before.stamp.epoch) && cache.ready(i18n::language()).as_ref()==Some(before) {
            cache.phase=Phase::Idle;
        }
        true
    }
}

// Count only calls that reach the synthetic denied writer, not paint frames,
// UI Save gestures, CAS rejections, or anything from another test thread.
#[cfg(test)]
std::thread_local! {
    static DENIED_SAVE_ATTEMPTS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
pub(in crate::bigpicture) fn denied_save_attempts() -> usize {
    DENIED_SAVE_ATTEMPTS.with(|attempts| attempts.get())
}

/// Explicit commit only. Compare both the active snapshot's private
/// revision/owner/epoch and the independently locked on-disk record before
/// replacement. Failure never populates a speculative new cache value.
pub(crate) fn save(owner: u64, before: &QuickSet, after: &QuickSet) -> io::Result<SaveOutcome> {
    #[cfg(test)]
    {
        let _ = (owner, before, after);
        DENIED_SAVE_ATTEMPTS.with(|attempts| attempts.set(attempts.get() + 1));
        Err(denied(io::ErrorKind::PermissionDenied))
    }
    #[cfg(not(test))]
    {
        let engine = engine();
        let (base, desired, epoch) = {
            let mut cache = engine.cache.lock().map_err(|_| denied(io::ErrorKind::Other))?;
            cache.prepare_save(owner, before, after, i18n::language())?
        };
        // A no-op against the rendered snapshot is not proof that it still
        // matches disk. Verify without creating a file or advancing revision.
        let result = match &desired {
            Some(next) => store::commit(owner, &base, next, engine, epoch),
            None => store::verify_unchanged(&base, store::load).map(store::Publication::Verified),
        };
        let mut cache = engine.cache.lock().map_err(|_| denied(io::ErrorKind::Other))?;
        if !cache.matches(owner, epoch) || !matches!(&cache.phase, Phase::Saving) {
            return Err(denied(io::ErrorKind::WouldBlock));
        }
        match result {
            Ok(store::Publication::Verified(verified)) => {
                cache.phase = Phase::Ready(verified);
                Ok(SaveOutcome::Confirmed)
            }
            Ok(store::Publication::Uncertain) => {
                let Some(expected)=desired else {
                    cache.phase=Phase::Failed(Instant::now()+RETRY);
                    return Err(denied(io::ErrorKind::WouldBlock));
                };
                let receipt=SaveReceipt(Arc::new(PublicationWitness {owner,epoch,before:base,expected}));
                cache.phase=Phase::AwaitingPublication(receipt.clone());
                cache.confirm_in_flight=false;
                cache.completed_receipt=None;
                Ok(SaveOutcome::Pending(receipt))
            }
            Ok(store::Publication::Replaced(observed)) => {
                let outcome=if observed==base { SaveOutcome::NotPublished } else { SaveOutcome::Conflict };
                cache.phase=Phase::Ready(observed);
                Ok(outcome)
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

/// Only the live UI action receipt may resolve its single original CAS.
/// A failed durable read leaves it pending. Neither branch rewrites.
pub(crate) fn confirm(receipt:&SaveReceipt)->SaveOutcome {
    #[cfg(test)] { let _=receipt; SaveOutcome::Conflict }
    #[cfg(not(test))] {
        let engine=engine();
        let Ok(mut cache)=engine.cache.try_lock() else{return SaveOutcome::Pending(receipt.clone());};
        if let Some((_,outcome))=cache.completed_receipt.take_if(|(completed,_)|Arc::ptr_eq(&completed.0,&receipt.0)) {return outcome;}
        if !cache.receipt_matches(receipt){return SaveOutcome::Conflict;}
        if !cache.confirm_in_flight && cache.pending.is_none() {
            cache.confirm_in_flight=true;
            cache.pending=Some(WorkerRequest::Confirm(receipt.clone()));
            engine.wake.notify_one();
        }
        SaveOutcome::Pending(receipt.clone())
    }
}
pub(crate) fn abandon(receipt:&SaveReceipt) {
    #[cfg(test)] { let _=receipt; }
    #[cfg(not(test))] {
        if let Ok(mut cache)=engine().cache.lock() {
            cache.completed_receipt.take_if(|(r,_)|Arc::ptr_eq(&r.0,&receipt.0));
            if cache.receipt_matches(receipt) {
                // Fresh visit can reload, but cannot claim this retired receipt.
                cache.phase=Phase::Failed(Instant::now());
                cache.confirm_in_flight=false;
                cache.pending.take_if(|pending|matches!(pending,WorkerRequest::Confirm(r) if Arc::ptr_eq(&r.0,&receipt.0)));
            }
        }
    }
}

// The ROOT regression drives the real admission and load-completion
// methods without spawning a worker or reading anyone's preference file.
#[cfg(test)]
pub(in crate::bigpicture) mod visit_fixture {
    use super::*;

    struct State { cache: Cache, disk: store::Record }
    std::thread_local! {
        static STATE: std::cell::RefCell<Option<State>> = const { std::cell::RefCell::new(None) };
    }

    pub(crate) struct Fixture;
    impl Fixture {
        pub(crate) fn warm(owner: u64) -> Self {
            STATE.with(|slot| {
                let mut cache = Cache::default();
                cache.select(owner);
                let disk = store::Record::blank(owner);
                cache.phase = Phase::Ready(disk.clone());
                assert!(slot.borrow_mut().replace(State { cache, disk }).is_none());
            });
            Self
        }

        pub(crate) fn external_edit(&self, owner: u64, value: &str) {
            STATE.with(|slot| {
                let mut slot = slot.borrow_mut();
                let state = slot.as_mut().unwrap();
                if state.disk.owner != owner { state.disk = store::Record::blank(owner); }
                let before = state.disk.snapshot(0, i18n::language());
                let mut after = before.clone();
                after.slots[0] = value.into();
                state.disk = state.disk.edited(&before, &after).unwrap().unwrap();
            });
        }

        pub(crate) fn take_load(&self) -> Option<impl FnOnce()> {
            STATE.with(|slot| {
                let mut slot = slot.borrow_mut();
                let state = slot.as_mut().unwrap();
                let request = state.cache.pending.take()?;
                let WorkerRequest::Load { owner, epoch, generation } = request else {
                    panic!("settings read must not queue a write or confirmation");
                };
                assert_eq!(owner, state.disk.owner);
                let observed = state.disk.clone();
                Some(move || STATE.with(|slot| {
                    let mut slot = slot.borrow_mut();
                    slot.as_mut().unwrap().cache.finish_load(owner, epoch, generation, Ok(observed), Instant::now());
                }))
            })
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) { STATE.with(|slot| { slot.borrow_mut().take(); }); }
    }

    pub(super) fn snapshot(owner: u64, visit: Option<&VisitRead>) -> Option<QuickSet> {
        STATE.with(|slot| {
            let mut slot = slot.borrow_mut();
            let cache = &mut slot.as_mut()?.cache;
            cache.select(owner);
            if owner == 0 || visit.is_some_and(|visit| !cache.begin_visit_read(visit)) { return None; }
            cache.queue(Instant::now());
            cache.ready(i18n::language())
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn w53_quick_chat_post_rename_readback_reconciles_without_rewrite() {
        let before=store::Record::blank(17);
        let view=before.snapshot(1,i18n::Lang::English);
        let mut desired=view.clone();desired.slots[7]="synthetic private receipt".into();
        let expected=before.edited(&view,&desired).unwrap().unwrap();
        let pending=|cache:&mut Cache| {
            cache.select(17);
            let ticket=SaveReceipt(Arc::new(PublicationWitness {owner:17,epoch:cache.epoch,
                before:before.clone(),expected:expected.clone()}));
            cache.phase=Phase::AwaitingPublication(ticket.clone());
            ticket
        };
        let mut cache=Cache::default();
        let receipt=pending(&mut cache);
        assert!(cache.ready(i18n::Lang::English).is_none());
        assert!(!cache.queue(Instant::now()+RETRY));
        assert!(matches!(cache.reconcile(&receipt,Err(denied(io::ErrorKind::Other))),SaveOutcome::Pending(_)));
        assert!(matches!(cache.reconcile(&receipt,Ok(expected.clone())),SaveOutcome::Confirmed));
        assert!(matches!(cache.reconcile(&receipt,Ok(expected.clone())),SaveOutcome::Conflict));
        let ticket=pending(&mut cache);
        assert!(matches!(cache.reconcile(&ticket,Ok(before.clone())),SaveOutcome::NotPublished));
        let ticket=pending(&mut cache);
        let newer=expected.snapshot(cache.epoch,i18n::Lang::English);
        let mut edit=newer.clone(); edit.slots[6]="replacement".into();
        let external=expected.edited(&newer,&edit).unwrap().unwrap();
        assert!(matches!(cache.reconcile(&ticket,Ok(external)),SaveOutcome::Conflict));
        let old=pending(&mut cache); cache.select(29); cache.select(17);
        let fresh=pending(&mut cache);
        assert!(matches!(cache.reconcile(&old,Ok(expected.clone())),SaveOutcome::Conflict));
        assert!(cache.receipt_matches(&fresh));
    }

    #[test]
    fn w53_quick_chat_visit_read_waits_for_another_save_receipt() {
        let mut cache = Cache::default();
        cache.select(17);
        let before = store::Record::blank(17);
        let snapshot = before.snapshot(cache.epoch, i18n::Lang::English);
        let mut desired = snapshot.clone();
        desired.slots[0] = "synthetic saved revision".into();
        let expected = before.edited(&snapshot, &desired).unwrap().unwrap();
        let receipt = SaveReceipt(Arc::new(PublicationWitness {
            owner: 17, epoch: cache.epoch, before, expected: expected.clone(),
        }));
        cache.phase = Phase::AwaitingPublication(receipt.clone());
        cache.pending = Some(WorkerRequest::Confirm(receipt.clone()));
        cache.confirm_in_flight = true;

        let visit = VisitRead::default();
        assert!(!cache.begin_visit_read(&visit));
        assert!(cache.receipt_matches(&receipt));
        let Some(WorkerRequest::Confirm(queued)) = cache.pending.take() else { panic!("receipt displaced") };
        assert!(Arc::ptr_eq(&queued.0, &receipt.0));
        cache.finish_confirmation(&receipt, Ok(expected));
        assert!(cache.begin_visit_read(&visit));
        assert!(cache.queue(Instant::now()));
        assert!(cache.begin_visit_read(&visit));
        assert!(!cache.queue(Instant::now()));
        let (saved, outcome) = cache.completed_receipt.take().expect("save outcome remains consumable");
        assert!(Arc::ptr_eq(&saved.0, &receipt.0));
        assert!(matches!(outcome, SaveOutcome::Confirmed));
    }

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
        cache.finish_load(17, old, cache.load_generation, Ok(store::Record::blank(17)), now);
        cache.finish_load(29, other, cache.load_generation, Ok(store::Record::blank(29)), now);
        assert!(cache.ready(i18n::Lang::English).is_none());
        let current = cache.epoch;
        cache.finish_load(17, current, cache.load_generation, Ok(store::Record::blank(17)), now);
        let mut snapshot = cache.ready(i18n::Lang::English).unwrap();
        snapshot.slots[0] = "synthetic private fixture".into();
        assert!(!format!("{snapshot:?}").contains("fixture"));
        cache.select(0);
        assert!(cache.ready(i18n::Lang::English).is_none());
        assert!(!cache.queue(now));
        cache.select(29);
        cache.queue(now);
        let epoch = cache.epoch;
        cache.finish_load(29, epoch, cache.load_generation, Err(denied(io::ErrorKind::InvalidData)), now);
        assert!(!cache.queue(now));
        assert!(cache.queue(now + RETRY));
    }


    #[test]
    fn m48v_couch_chat_three_overlapping_reloads_do_not_revive_cancelled_slot() {
        let owner = 17;
        let en = i18n::Lang::English;
        let zh = i18n::Lang::SimplifiedChinese;
        let now = Instant::now();
        let mut cache = Cache::default();
        cache.select(owner);
        let epoch = cache.epoch;
        let base = store::Record::blank(owner);
        let defaults_en = base.snapshot(epoch, en);
        let long = "再玩一局 / Encore / Готово / e\u{301} / 🎮 ".repeat(7);
        let mut first = defaults_en.clone();
        first.slots[0] = "old numbered slot".into();
        first.slots[7] = long.clone();
        let first_record = base.edited(&defaults_en, &first).unwrap().unwrap();
        let current = first_record.snapshot(epoch, en);
        let mut reset = current.clone();
        reset.slots[0] = "\u{3000}\u{200b} ".into();
        let cleared = first_record.edited(&current, &reset).unwrap().unwrap();
        let shown = cleared.snapshot(epoch, zh);
        let mut latest = shown.clone();
        latest.slots[5] = "third reload / أحدث / 新しい".into();
        let newest = cleared.edited(&shown, &latest).unwrap().unwrap();

        cache.phase = Phase::Ready(first_record.clone());
        let before = cache.ready(en).unwrap();
        let mut cancelled = before.clone();
        cancelled.slots[7] = "cancelled text".into();
        drop(cancelled);
        assert_eq!(cache.ready(en).unwrap(), before);

        let one = VisitRead::default();
        let two = VisitRead::default();
        let three = VisitRead::default();
        let begin = |cache: &mut Cache, ticket| {
            assert!(cache.begin_visit_read(ticket));
            assert!(cache.queue(now));
            let Some(WorkerRequest::Load { owner: requested, epoch: requested_epoch, generation }) =
                cache.pending.take()
            else { panic!("visit must only queue a read"); };
            assert_eq!((requested, requested_epoch), (owner, epoch));
            generation
        };
        let first_gen = begin(&mut cache, &one);
        let second_gen = begin(&mut cache, &two);
        let third_gen = begin(&mut cache, &three);
        assert!(!cache.begin_visit_read(&one));
        assert!(!cache.begin_visit_read(&two));
        cache.finish_load(owner, epoch, second_gen, Ok(cleared), now);
        assert!(cache.ready(zh).is_none(), "replaced middle load must not publish while the newest is pending");
        cache.finish_load(owner, epoch, third_gen, Ok(newest), now);
        cache.finish_load(owner, epoch, first_gen, Ok(first_record), now);
        assert!(cache.begin_visit_read(&three));
        assert!(!cache.queue(now));
        for lang in [en, zh] {
            let visible = cache.ready(lang).unwrap();
            assert_eq!(visible.slots[0], default_for(0, lang));
            assert_eq!(visible.slots[5], latest.slots[5]);
            assert_eq!(visible.slots[7], long);
            for index in [1, 2, 3, 4, 6] {
                assert_eq!(visible.slots[index], default_for(index, lang));
            }
        }
        assert!(matches!(cache.prepare_save(owner, &before, &before, en),
            Err(error) if error.kind() == io::ErrorKind::WouldBlock));
        let fresh = cache.ready(zh).unwrap();
        let (_, desired, _) = cache.prepare_save(owner, &fresh, &fresh, zh).unwrap();
        assert!(desired.is_none(), "an unchanged fresh snapshot cannot produce a write candidate");
    }

    #[test]
    fn m57e_quick_chat_duplicate_ordinals_clear_and_long_tail_edit_keep_independent_slots() {
        let en = i18n::Lang::English;
        let owner = 75;
        let mut cache = Cache::default();
        cache.select(owner);
        let epoch = cache.epoch;
        let empty = store::Record::blank(owner);
        let initial = empty.snapshot(epoch, en);
        // Empty local overrides are not an empty or writable remote list.
        assert_eq!(initial.slots, defaults(en));
        assert!(initial.slots.iter().all(|text| !text.is_empty()));
        let duplicate = "x".repeat(MAX_SLOT_SCALARS - 1) + "A";
        let changed = "x".repeat(MAX_SLOT_SCALARS - 1) + "B";
        assert!(valid(&duplicate) && valid(&changed));
        let mut edit = initial.clone();
        edit.slots[0] = duplicate.clone();
        let one = empty.edited(&initial, &edit).unwrap().unwrap();
        let first = one.snapshot(epoch, en);
        let mut edit = first.clone();
        edit.slots[6] = duplicate.clone();
        let two = one.edited(&first, &edit).unwrap().unwrap();
        cache.phase = Phase::Ready(two.clone());
        let before = cache.ready(en).unwrap();
        assert_eq!(before.slots[0], before.slots[6]);

        let mut cancelled = before.clone();
        cancelled.slots[6] = changed.clone();
        drop(cancelled);
        assert_eq!(cache.ready(en), Some(before.clone()));
        assert!(cache.pending.is_none());
        let mut edited = before.clone();
        edited.slots[6] = changed.clone();
        let (base, desired, admitted_epoch) = cache.prepare_save(owner, &before, &edited, en).unwrap();
        assert!(base == two);
        assert_eq!(admitted_epoch, epoch);
        let desired = desired.unwrap();
        // This is a synthetic observed record, not a real publication.
        let current = desired.snapshot(epoch, en);
        assert_eq!(current.slots[0], duplicate);
        assert_eq!(current.slots[6], changed);
        assert_ne!(current, before);
        cache.phase = Phase::Ready(desired.clone());
        assert!(matches!(cache.prepare_save(owner, &before, &edited, en),
            Err(error) if error.kind() == io::ErrorKind::WouldBlock));

        let mut cleared = current.clone();
        cleared.slots[0].clear();
        let restored = desired.edited(&current, &cleared).unwrap().unwrap();
        let mut clear_last = restored.snapshot(epoch, en);
        assert_eq!(clear_last.slots[0], default_for(0, en));
        assert_eq!(clear_last.slots[6], changed);
        let old = clear_last.clone();
        clear_last.slots[6].clear();
        let blank_again = restored.edited(&old, &clear_last).unwrap().unwrap();
        let result = blank_again.snapshot(epoch, en);
        assert_eq!(result.slots, defaults(en));
        assert_ne!(result, initial, "same visible defaults are not an old stamp");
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

    #[test]
    fn m54s_refresh_failure_retry_and_same_visible_phrases_never_rearm_old_stamp() {
        let en = i18n::Lang::English;
        let zh = i18n::Lang::SimplifiedChinese;
        let now = Instant::now();
        let owner = 17;
        let mut cache = Cache::default();
        cache.select(owner);
        let epoch = cache.epoch;

        // Entirely synthetic literals deliberately survive translation.
        // Equal labels cannot stand in for a current provenance witness.
        let blank = store::Record::blank(owner);
        let shown = blank.snapshot(epoch, en);
        let mut literal = shown.clone();
        literal.slots = std::array::from_fn(|i| format!("#synthetic slot {i} / e\u{301}"));
        let original = blank.edited(&shown, &literal).unwrap().unwrap();

        let queue = |cache: &mut Cache, at: Instant| {
            assert!(cache.queue(at));
            let Some(WorkerRequest::Load { owner, epoch, generation }) = cache.pending.take()
            else { panic!("refresh must issue a read only"); };
            (owner, epoch, generation)
        };
        let complete = |cache: &mut Cache, ticket: (u64,u64,u64), result, at| {
            cache.finish_load(ticket.0, ticket.1, ticket.2, result, at);
        };

        let first = queue(&mut cache, now);
        complete(&mut cache, first, Ok(original.clone()), now);
        let old = cache.ready(en).unwrap();

        // A changed then restored numbered phrase has the same visible text,
        // but is a different durable revision and cannot own an old picker.
        let mut changed = old.clone();
        changed.slots[3] = "temporary synthetic edit".into();
        let middle = original.edited(&old, &changed).unwrap().unwrap();
        let middle_view = middle.snapshot(epoch, en);
        let mut restored = middle_view.clone();
        restored.slots[3] = old.slots[3].clone();
        let newest = middle.edited(&middle_view, &restored).unwrap().unwrap();

        let cancelled = VisitRead::default();
        assert!(cache.begin_visit_read(&cancelled));
        let retired = queue(&mut cache, now);
        let fresh_visit = VisitRead::default();
        assert!(cache.begin_visit_read(&fresh_visit));
        let fresh = queue(&mut cache, now);
        assert!(!cache.begin_visit_read(&cancelled));
        complete(&mut cache, retired, Ok(middle.clone()), now);
        assert!(cache.ready(en).is_none());

        // Malformed or missing backing record fails closed. A retired
        // result that arrives during the retry interval cannot rearm it.
        complete(&mut cache, fresh, Err(denied(io::ErrorKind::InvalidData)), now);
        complete(&mut cache, retired, Ok(original.clone()), now);
        assert!(cache.ready(en).is_none());
        assert!(cache.ready(zh).is_none());
        assert!(!cache.queue(now + RETRY - Duration::from_millis(1)));
        assert!(matches!(cache.prepare_save(owner, &old, &old, en),
            Err(e) if e.kind() == io::ErrorKind::WouldBlock));

        let retry = queue(&mut cache, now + RETRY);
        complete(&mut cache, fresh, Ok(middle), now + RETRY);
        assert!(cache.ready(en).is_none());
        complete(&mut cache, retry, Ok(newest.clone()), now + RETRY);
        let live_en = cache.ready(en).unwrap();
        assert_eq!(live_en.slots, old.slots);
        assert_ne!(live_en, old, "equal labels after edit/revert do not revive old revision");
        assert!(matches!(cache.prepare_save(owner, &old, &old, en),
            Err(e) if e.kind() == io::ErrorKind::WouldBlock));

        let live_zh = cache.ready(zh).unwrap();
        assert_eq!(live_zh.slots, live_en.slots);
        assert_ne!(live_zh, live_en, "identical literals do not revive former language witness");
        assert!(matches!(cache.prepare_save(owner, &live_en, &live_en, zh),
            Err(e) if e.kind() == io::ErrorKind::WouldBlock));

        // A read from the same numeric owner after a context/account
        // transition (A -> logged out -> B -> A) has a new epoch.
        cache.select(0);
        assert!(cache.ready(en).is_none());
        cache.select(29);
        let other = queue(&mut cache, now + RETRY);
        cache.select(owner);
        let back = queue(&mut cache, now + RETRY);
        complete(&mut cache, other, Ok(store::Record::blank(29)), now + RETRY);
        complete(&mut cache, retry, Ok(newest.clone()), now + RETRY);
        assert!(cache.ready(zh).is_none());
        complete(&mut cache, back, Ok(newest), now + RETRY);
        let reopened = cache.ready(zh).unwrap();
        assert_eq!(reopened.slots, live_zh.slots);
        assert_ne!(reopened, live_zh, "same owner and revision after return requires a fresh epoch");
        assert!(matches!(cache.prepare_save(owner, &live_zh, &live_zh, zh),
            Err(e) if e.kind() == io::ErrorKind::WouldBlock));
        let (_, desired, _) = cache.prepare_save(owner, &reopened, &reopened, zh).unwrap();
        assert!(desired.is_none(), "new unchanged snapshot does not manufacture a write");
    }
}
