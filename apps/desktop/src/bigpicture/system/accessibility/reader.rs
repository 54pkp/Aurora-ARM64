//! A local, single-worker reader for explicitly admitted public UI labels.
//!
//! The UI's focus admission path owns the privacy decision; no arbitrary
//! widget text, user content, input text, error text or account identity may
//! be passed to `speak`. This service never logs or stores utterances on disk.
//! Only the Linux production worker may launch the trusted local synthesizer.
//! Unit tests exercise the scheduler with in-memory output, never audio or processes.

use super::ReaderSettings;
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock, Weak};
use std::time::{Duration, Instant};

const MAX_LABEL_BYTES: usize = 512;
// Coalesce rapid replacements, including a short utterance that has
// already drained. The first focus after a real boundary is still ready
// immediately, and active speech is revoked at once.
const FOCUS_SETTLE: Duration = Duration::from_millis(75);
// A focus announcement is transient. A blocked probe, old child drain or
// slow backend launch must not start speaking that same label much later.
const MAX_HANDOFF_AGE: Duration = Duration::from_millis(500);
const MISSING_BACKEND_REPROBE: Duration = Duration::from_secs(1);
const MAX_MISSING_BACKEND_REPROBES: u8 = 4;
const DRAINED_OUTPUT_RETRY_COOLDOWN: Duration = Duration::from_secs(1);

// The existing process-wide wake epoch is a second fence independent of
// the retained ROOT frame. No power probe, extra thread or device access.
pub(crate) fn live_wake_epoch() -> u64 {
    #[cfg(all(target_os = "linux", target_arch = "aarch64", not(test)))]
    { crate::odin_resume::recovery::global_wake_epoch() }
    #[cfg(not(all(target_os = "linux", target_arch = "aarch64", not(test))))]
    { 0 }
}

/// Input lifecycle, not a reader preference or external audio route.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ResumeBoundary { Suspend, Resume, Retire }

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SpeechAdmission {
    Unchanged,
    WakeOnly,
    Claimed,
}

enum Work {
    Probe(u64),
    Speech(Utterance),
    WaitUntil(Instant),
    Idle,
}

/// Internal classifications only: no process error or user label escapes.
#[derive(Clone, Copy)]
enum OutputReceipt {
    Interrupted,
    Success,
    Failed,
    NonZeroOrTimedOut,
}

impl OutputReceipt {
    fn success(self) -> Option<bool> {
        match self {
            Self::Interrupted => None,
            Self::Success => Some(true),
            Self::Failed | Self::NonZeroOrTimedOut => Some(false),
        }
    }
}

struct Utterance {
    generation: u64,
    ready_at: Instant,
    expires_at: Instant,
    text: String,
    settings: ReaderSettings,
    language: i18n::Lang,
}

// Metadata only: an interrupted offer is never a source of speech text.
#[derive(Clone, Copy)]
struct OfferTiming {
    ready_at: Instant,
    expires_at: Instant,
}

impl From<&Utterance> for OfferTiming {
    fn from(job: &Utterance) -> Self {
        Self { ready_at: job.ready_at, expires_at: job.expires_at }
    }
}

struct Mailbox {
    settings: ReaderSettings,
    language: i18n::Lang,
    generation: u64,
    scalar_settle_until: Option<Instant>,
    recent_handoff: Option<Instant>,
    pending: Option<Utterance>,
    active: Option<u64>,
    active_unhanded: Option<OfferTiming>,
    clipped_offer: Option<OfferTiming>,
    paused: bool,
    wake_epoch: u64,
    // A real inability to establish termination of our owned child is a
    // backend failure, not a permission to play another child over it.
    drain_uncertain: bool,
    failed: bool,
    // Timing only. Never hold a failed utterance for retry; only a later
    // retained public focus may submit new text.
    drained_retry_at: Option<Instant>,
    settings_revision: u64,
    probe_pending: bool,
    unavailable_until: Option<Instant>,
    backend_missing: bool,
    reprobes_left: u8,
    worker_started: bool,
    start_attempted: bool,
}

impl Default for Mailbox {
    fn default() -> Self {
        Self {
            settings: ReaderSettings::default(),
            language: i18n::Lang::English,
            generation: 0,
            scalar_settle_until: None,
            recent_handoff: None,
            pending: None,
            active: None,
            active_unhanded: None,
            clipped_offer: None,
            paused: false,
            wake_epoch: live_wake_epoch(),
            drain_uncertain: false,
            failed: false,
            drained_retry_at: None,
            settings_revision: 0,
            probe_pending: false,
            unavailable_until: None,
            backend_missing: false,
            reprobes_left: 0,
            worker_started: false,
            start_attempted: false,
        }
    }
}

impl Mailbox {
    fn retire(&mut self) {
        self.generation = self.generation.wrapping_add(1);
        self.pending = None;
        self.active_unhanded = None;
        self.clipped_offer = None;
    }

    // Frame-end no-focus cancellation may be called more than once. Wake
    // only when a pending or still-current active ticket actually exists.
    fn revoke_if_live(&mut self) -> bool {
        self.clipped_offer = None;
        // A cover, lost owner or other true boundary must not carry even
        // the old visit's quiet-window timing into a new public focus.
        self.recent_handoff = None;
        if self.pending.is_none() && self.active != Some(self.generation) {
            return false;
        }
        self.retire();
        true
    }

    fn observe_wake(&mut self, live: u64) -> bool {
        if self.wake_epoch == live { return false; }
        self.wake_epoch = live;
        self.revoke_if_live()
    }

    fn cancel_clipped(&mut self, now: Instant) -> bool {
        let timing = self.pending.as_ref().map(OfferTiming::from)
            .or(self.active_unhanded).filter(|t| now < t.expires_at);
        let revoked = self.revoke_if_live();
        if revoked {
            self.clipped_offer = timing;
        }
        revoked
    }

    fn recover_clipped(&mut self, text: &str, now: Instant, language: i18n::Lang) -> SpeechAdmission {
        if self.observe_wake(live_wake_epoch()) {
            return SpeechAdmission::WakeOnly;
        }
        let clipped = self.clipped_offer.take();
        // RecoverClipped is a pickup of a preceding offer, not the fresh
        // visible target required to retry after a failed output.
        if self.drained_retry_at.is_some() {
            return SpeechAdmission::Unchanged;
        }
        let Some(timing) = clipped.filter(|t| now < t.expires_at) else {
            return SpeechAdmission::Unchanged;
        };
        let admitted = self.admit_current(text, now, language);
        if admitted == SpeechAdmission::Claimed {
            if let Some(job) = &mut self.pending {
                // One more real retained paint can recover a lost offer, but
                // cannot renew its queue lifetime or reset the settle clock.
                job.ready_at = timing.ready_at;
                job.expires_at = timing.expires_at;
            }
        }
        admitted
    }

    fn resume_boundary(&mut self, boundary: ResumeBoundary) -> bool {
        let paused = match boundary {
            ResumeBoundary::Suspend => true,
            ResumeBoundary::Resume => false,
            ResumeBoundary::Retire => self.paused,
        };
        let changed = self.paused != paused;
        self.paused = paused;
        let retired = self.revoke_if_live();
        changed || retired
    }

    /// Repeated frame publication is idempotent. Changes, including locale,
    /// invalidate the old ticket; disabling also discards pending text.
    fn configure(&mut self, settings: ReaderSettings, language: i18n::Lang) -> bool {
        self.configure_at(settings, language, Instant::now())
    }

    fn configure_at(&mut self, settings: ReaderSettings, language: i18n::Lang, now: Instant) -> bool {
        let settings = settings.bounded();
        if self.settings == settings && self.language == language {
            return false;
        }
        // A confirmed scalar edit clears the old queue before ROOT can
        // admit a fresh label. Keep a time-only settle fence across that
        // empty mailbox so rapid adjustments cannot each start speech.
        // Enable, mute and voice/interface changes retain their own gates.
        let scalar_only = self.settings.enabled && settings.enabled
            && self.settings.volume > 0 && settings.volume > 0
            && self.settings.language == settings.language && self.language == language;
        self.scalar_settle_until = scalar_only.then_some(now + FOCUS_SETTLE);
        self.recent_handoff = None;
        self.retire();
        self.settings = settings;
        self.language = language;
        self.settings_revision = self.settings_revision.wrapping_add(1);
        self.probe_pending = settings.enabled && !self.drain_uncertain;
        self.unavailable_until = None;
        self.backend_missing = false;
        self.reprobes_left = MAX_MISSING_BACKEND_REPROBES;
        // An explicitly changed voice/setting is a fresh attempt. Do not
        // let an old voice's failure suppress the new one indefinitely.
        // Identical frame publication still preserves the failure receipt.
        self.failed = self.drain_uncertain;
        self.drained_retry_at = None;
        // Allow one worker start for a changed configuration, even if the
        // prior spawn failed while speech remained enabled.
        self.start_attempted = false;
        true
    }

    fn take_probe(&mut self) -> Option<u64> {
        std::mem::take(&mut self.probe_pending).then_some(self.settings_revision)
    }

    fn finish_probe(&mut self, revision: u64, available: bool) {
        self.finish_probe_at(revision, available, Instant::now());
    }

    fn finish_probe_at(&mut self, revision: u64, available: bool, now: Instant) {
        // Focus offers and covers retire speech, not backend availability.
        // Only reconfiguration may make this receipt stale.
        if self.settings.enabled && self.settings_revision == revision && !self.drain_uncertain
            && !(self.start_attempted && !self.worker_started) {
            self.unavailable_until = (!available && self.reprobes_left > 0)
                .then_some(now + MISSING_BACKEND_REPROBE);
            if available {
                // Clear only recoverable absence, never an unrelated output failure.
                if self.backend_missing { self.failed = false; }
                self.backend_missing = false;
            } else {
                self.backend_missing = true;
                // A label admitted while availability was unknown is not
                // a ticket to try an already disproved backend. Drop the
                // actual queued text and require a new visible focus after a
                // successful independent reprobe.
                self.revoke_if_live();
                self.failed = true;
                self.drained_retry_at = None;
            }
        }
    }

    fn readout_failed(&self, supported: bool) -> bool {
        self.settings.enabled && (self.failed || !supported)
    }

    fn accepts_public_focus(&self, supported: bool) -> bool {
        // Keep publishing valid targets throughout the cooldown. Waiting to
        // publish until the timer expires could re-offer a stationary row.
        !self.settings.enabled || (supported && (!self.failed || self.drained_retry_at.is_some()))
    }

    fn reserve_worker_start(&mut self) -> bool {
        if !self.settings.enabled || self.drain_uncertain || self.worker_started || self.start_attempted {
            return false;
        }
        self.start_attempted = true;
        self.worker_started = true;
        true
    }

    fn worker_start_failed(&mut self) {
        self.worker_started = false;
        self.probe_pending = false;
        self.unavailable_until = None;
        self.backend_missing = false;
        self.failed = self.settings.enabled;
        self.drained_retry_at = None;
        self.revoke_if_live();
    }

    fn wake_on_revoke(&mut self) -> SpeechAdmission {
        if self.revoke_if_live() {
            SpeechAdmission::WakeOnly
        } else {
            SpeechAdmission::Unchanged
        }
    }

    fn admit(&mut self, text: &str, now: Instant, live: i18n::Lang) -> SpeechAdmission {
        self.clipped_offer = None;
        let wake_retired = self.observe_wake(live_wake_epoch());
        let result = self.admit_current(text, now, live);
        if wake_retired && result == SpeechAdmission::Unchanged { SpeechAdmission::WakeOnly }
        else { result }
    }

    fn admit_current(&mut self, text: &str, now: Instant, live: i18n::Lang) -> SpeechAdmission {
        if self.paused || self.drain_uncertain {
            return self.wake_on_revoke();
        }
        if self.language != live {
            return self.wake_on_revoke();
        }
        if !self.settings.enabled || self.settings.volume == 0 {
            return SpeechAdmission::Unchanged;
        }
        // Bound work before trimming. Revocation alone is never a speech claim.
        if text.len() > MAX_LABEL_BYTES || text.chars().any(char::is_control) {
            return self.wake_on_revoke();
        }
        let text = text.trim();
        if text.is_empty() {
            return self.wake_on_revoke();
        }
        if self.backend_missing {
            // Reprobe is worker-owned time-only work. Never retain label
            // text during a reprobe or after the bounded budget is exhausted.
            return SpeechAdmission::Unchanged;
        }
        if let Some(not_before) = self.drained_retry_at {
            if now < not_before {
                return self.wake_on_revoke();
            }
            // Reserve the quiet window at admission too: multiple focus
            // changes cannot race the worker or each start a child.
            self.drained_retry_at = Some(now + DRAINED_OUTPUT_RETRY_COOLDOWN);
        }
        // A short phrase may have finished before the next retained pass,
        // leaving both slots empty even though the user is still navigating.
        // Keep only the time of an actual handoff, never the previous label.
        // A retired child still blocks the worker until it is reaped, but
        // does not carry the old owner's settle window into a new visit.
        let replacing = self.pending.is_some() || self.active == Some(self.generation)
            || self.recent_handoff.is_some_and(|at|
                now.saturating_duration_since(at) < FOCUS_SETTLE);
        let ready_at = if replacing { now + FOCUS_SETTLE } else { now };
        let ready_at = self.scalar_settle_until.map_or(ready_at, |settle| ready_at.max(settle));
        self.retire();
        self.pending = Some(Utterance {
            generation: self.generation,
            ready_at,
            expires_at: now + MAX_HANDOFF_AGE,
            text: text.to_owned(),
            settings: self.settings,
            language: self.settings.language.resolve(self.language),
        });
        SpeechAdmission::Claimed
    }

    #[cfg(test)]
    fn offer(&mut self, text: &str) -> bool {
        self.offer_at(text, Instant::now())
    }

    #[cfg(test)]
    fn offer_at(&mut self, text: &str, now: Instant) -> bool {
        self.admit(text, now, self.language) != SpeechAdmission::Unchanged
    }

    fn current_at_wake(&self, generation: u64, live_wake: u64) -> bool {
        !self.paused && !self.drain_uncertain && self.wake_epoch == live_wake
            && self.settings.enabled && self.settings.volume > 0 && self.generation == generation
    }
    fn current(&self, generation: u64) -> bool {
        self.current_at_wake(generation, live_wake_epoch())
    }

    fn next_work(&mut self, now: Instant, live_language: i18n::Lang) -> Work {
        self.observe_wake(live_wake_epoch());
        if self.paused || self.drain_uncertain {
            return Work::Idle;
        }
        // Interface text can change before the next ROOT preference
        // publication, independently of the manually selected voice.
        if self.language != live_language {
            self.revoke_if_live();
            return Work::Idle;
        }
        // Discard without reporting a backend failure or deferring this
        // label to the next route/visit. The old child must still be reaped.
        if self.pending.as_ref().is_some_and(|job| now >= job.expires_at) {
            self.retire();
        }
        if self.active.is_some() {
            return Work::Idle;
        }
        if let Some(revision) = self.take_probe() {
            return Work::Probe(revision);
        }
        if self.backend_missing {
            if let Some(retry) = self.unavailable_until {
                if now < retry { return Work::WaitUntil(retry); }
                self.unavailable_until = None;
                if self.reprobes_left > 0 {
                    self.reprobes_left -= 1;
                    return Work::Probe(self.settings_revision);
                }
            }
            return Work::Idle;
        }
        if let Some(ready_at) = self.pending.as_ref().map(|job| job.ready_at) {
            if ready_at > now {
                return Work::WaitUntil(ready_at);
            }
        }
        self.take_speech().map_or(Work::Idle, Work::Speech)
    }

    fn can_output(&self, generation: u64, live_language: i18n::Lang) -> bool {
        self.active == Some(generation) && self.current(generation) && self.language == live_language
    }

    fn can_handoff_at(&self, job: &Utterance, live_language: i18n::Lang, now: Instant) -> bool {
        now < job.expires_at && self.can_output(job.generation, live_language)
    }

    #[cfg(test)]
    fn finish_output(&mut self, generation: u64, live_language: i18n::Lang, success: Option<bool>) {
        let accounted = if self.can_output(generation, live_language) { success } else { None };
        self.finish(generation, accounted);
    }

    #[cfg(test)]
    fn finish_drained(&mut self, generation: u64, live_language: i18n::Lang,
        success: Option<bool>, drained: bool)
    {
        let receipt = match success {
            None => OutputReceipt::Interrupted,
            Some(true) => OutputReceipt::Success,
            Some(false) => OutputReceipt::Failed,
        };
        self.finish_drained_at(generation, live_language, receipt, drained, Instant::now());
    }

    fn finish_drained_at(&mut self, generation: u64, live_language: i18n::Lang,
        receipt: OutputReceipt, drained: bool, now: Instant)
    {
        if self.active != Some(generation) { return; }
        if !drained {
            // The worker could not establish reap of its own child. Clear
            // both slots and fail closed for this process lifetime; changing
            // voice/locale or sleep cannot license overlapping output.
            self.retire();
            self.active = None;
            self.drain_uncertain = true;
            self.probe_pending = false;
            self.unavailable_until = None;
            self.backend_missing = false;
            self.failed = true;
            self.drained_retry_at = None;
            return;
        }
        let current = self.can_output(generation, live_language);
        self.active = None;
        self.active_unhanded = None;
        if current {
            if let Some(success) = receipt.success() {
                self.failed = !success;
                self.drained_retry_at = matches!(receipt, OutputReceipt::NonZeroOrTimedOut)
                    .then_some(now + DRAINED_OUTPUT_RETRY_COOLDOWN);
            }
        }
    }

    fn take_speech(&mut self) -> Option<Utterance> {
        if self.paused || self.drain_uncertain || self.active.is_some() {
            return None;
        }
        let job = self.pending.take()?;
        self.active = Some(job.generation);
        self.active_unhanded = Some(OfferTiming::from(&job));
        Some(job)
    }

    fn mark_handoff(&mut self, generation: u64) {
        self.mark_handoff_at(generation, Instant::now());
    }

    fn mark_handoff_at(&mut self, generation: u64, now: Instant) {
        if self.active == Some(generation) && self.current(generation)
            && self.active_unhanded.take().is_some()
        {
            self.recent_handoff = Some(now);
        }
    }

    #[cfg(test)]
    fn finish(&mut self, generation: u64, success: Option<bool>) {
        if self.active != Some(generation) {
            return;
        }
        self.active = None;
        self.active_unhanded = None;
        if self.current(generation) {
            if let Some(success) = success {
                self.failed = !success;
            }
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
struct SpeechParams {
    amplitude: u8,
    speed: u16,
    pitch: u8,
    voice: &'static str,
}

/// Keep all option operands bounded/typed and map locale to literal voice
/// IDs, not settings strings. espeak's pitch upper bound is 99.
fn speech_params(settings: ReaderSettings, lang: i18n::Lang, classic: bool) -> SpeechParams {
    let settings = settings.bounded();
    SpeechParams {
        amplitude: settings.volume,
        speed: 80 + u16::from(settings.rate) * 180 / 100,
        pitch: settings.pitch.min(99),
        voice: match lang {
            i18n::Lang::English => "en",
            i18n::Lang::French => "fr",
            i18n::Lang::Russian => "ru",
            i18n::Lang::Spanish => "es",
            i18n::Lang::SimplifiedChinese if classic => "zh",
            i18n::Lang::SimplifiedChinese => "cmn",
        },
    }
}

#[derive(Default)]
struct StatusWakeGate {
    retired: bool,
    in_flight: usize,
}

struct StatusWake {
    repaint: Box<dyn Fn() + Send + Sync>,
    gate: Mutex<StatusWakeGate>,
    idle: Condvar,
}

impl StatusWake {
    fn notify(&self) {
        let flight = {
            let mut gate = self.gate.lock().unwrap_or_else(|e| e.into_inner());
            if gate.retired {
                return;
            }
            gate.in_flight += 1;
            StatusWakeFlight(self)
        };
        (self.repaint)();
        drop(flight);
    }

    fn retire(&self) {
        let mut gate = self.gate.lock().unwrap_or_else(|e| e.into_inner());
        gate.retired = true;
        let _idle = self.idle
            .wait_while(gate, |gate| gate.in_flight != 0)
            .unwrap_or_else(|e| e.into_inner());
    }
}

struct StatusWakeFlight<'a>(&'a StatusWake);

impl Drop for StatusWakeFlight<'_> {
    fn drop(&mut self) {
        let mut gate = self.0.gate.lock().unwrap_or_else(|e| e.into_inner());
        gate.in_flight -= 1;
        if gate.in_flight == 0 {
            self.0.idle.notify_all();
        }
    }
}

type StatusWakeSlot = Mutex<Weak<StatusWake>>;

/// Owned by the live ROOT host, not by the process-wide reader. Retirement
/// drains any already leased repaint and prevents later dispatch.
pub(crate) struct StatusWakeRegistration {
    slot: Weak<StatusWakeSlot>,
    target: Arc<StatusWake>,
}

impl Drop for StatusWakeRegistration {
    fn drop(&mut self) {
        if let Some(slot) = self.slot.upgrade() {
            let mut registered = slot.lock().unwrap_or_else(|e| e.into_inner());
            if registered.ptr_eq(&Arc::downgrade(&self.target)) {
                *registered = Weak::new();
            }
        }
        self.target.retire();
    }
}

#[derive(Default)]
struct Engine {
    state: Mutex<Mailbox>,
    changed: Condvar,
    status_wake: Arc<StatusWakeSlot>,
}

impl Engine {
    fn lock(&self) -> MutexGuard<'_, Mailbox> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn subscribe_status_wake(&self, repaint: impl Fn() + Send + Sync + 'static) -> StatusWakeRegistration {
        let target = Arc::new(StatusWake {
            repaint: Box::new(repaint),
            gate: Mutex::default(),
            idle: Condvar::new(),
        });
        let previous = {
            let mut registered = self.status_wake.lock().unwrap_or_else(|e| e.into_inner());
            std::mem::replace(&mut *registered, Arc::downgrade(&target))
        };
        if let Some(previous) = previous.upgrade() {
            previous.retire();
        }
        StatusWakeRegistration { slot: Arc::downgrade(&self.status_wake), target }
    }

    fn update_readout<T>(&self, supported: bool, update: impl FnOnce(&mut Mailbox) -> T) -> T {
        let (result, target) = {
            let mut state = self.lock();
            let previous = state.readout_failed(supported);
            let result = update(&mut state);
            let target = if previous != state.readout_failed(supported) {
                // Capture the consumer at the transition, not a replacement
                // host that may register after the mailbox is unlocked.
                self.status_wake.lock().unwrap_or_else(|e| e.into_inner()).upgrade()
            } else {
                None
            };
            (result, target)
        };
        if let Some(target) = target {
            // Neither mailbox, registration slot nor gate is held here.
            target.notify();
        }
        result
    }

    #[cfg(any(target_os = "linux", test))]
    fn finish_worker_probe(&self, revision: u64, available: bool) {
        self.update_readout(true, |state| state.finish_probe(revision, available));
    }

    #[cfg(any(target_os = "linux", test))]
    fn finish_worker_speech(
        &self,
        generation: u64,
        language: i18n::Lang,
        receipt: OutputReceipt,
        drained: bool,
        now: Instant,
    ) {
        self.update_readout(true, |state| {
            state.finish_drained_at(generation, language, receipt, drained, now);
        });
    }
}

fn engine() -> &'static Engine {
    static ENGINE: OnceLock<Engine> = OnceLock::new();
    ENGINE.get_or_init(Engine::default)
}

/// Register the live ROOT's repaint request only. The callback must not
/// synchronously retire its own registration; ROOT owns that lifecycle.
/// Registration does not replay the state: ROOT already reads it on paint.
pub(crate) fn subscribe_status_wake(repaint: impl Fn() + Send + Sync + 'static) -> StatusWakeRegistration {
    engine().subscribe_status_wake(repaint)
}

/// Publish the current locally persisted, explicitly enabled preference.
/// The hot path is only an in-memory mailbox update. Initial enable can
/// create one sleeping background thread; it alone performs process I/O.
pub(crate) fn set_current(settings: ReaderSettings) {
    let engine = engine();
    let changed = engine.update_readout(cfg!(all(target_os = "linux", not(test))), |state| {
        state.configure(settings, i18n::language())
    });
    if changed {
        engine.changed.notify_one();
        #[cfg(all(target_os = "linux", not(test)))]
        ensure_worker(engine);
    }
}

/// Caller must admit a visible public static label (possibly a public
/// on/off or numeric value). Never pass arbitrary runtime widget strings.
pub(crate) fn speak(text: &str) {
    let _ = speak_for_feedback(text);
}

/// True only when this public label actually entered the live reader mailbox,
/// not on a revocation, a reprobe, or an unsupported platform. It is not a
/// receipt that the speakers played it; newer focus can still supersede it.
pub(crate) fn speak_for_feedback(text: &str) -> bool {
    #[cfg(all(target_os = "linux", not(test)))]
    {
        let engine = engine();
        let result = {
            let mut state = engine.lock();
            if state.worker_started {
                state.admit(text, Instant::now(), i18n::language())
            } else {
                SpeechAdmission::Unchanged
            }
        };
        if result != SpeechAdmission::Unchanged {
            engine.changed.notify_one();
        }
        result == SpeechAdmission::Claimed
    }
    // Unsupported platforms and test binaries must not launch a program or
    // retain speech text even if a preference is enabled.
    #[cfg(not(all(target_os = "linux", not(test))))]
    {
        let _ = text;
        false
    }
}

/// The ROOT arbiter calls this only for one verified clipped frame of the
/// same public logical row. Speech is still revoked immediately.
pub(crate) fn cancel_clipped() {
    let engine = engine();
    let changed = engine.lock().cancel_clipped(Instant::now());
    if changed {
        engine.changed.notify_one();
    }
}

/// The arbiter supplies fresh retained text for the exact returning row.
pub(crate) fn recover_clipped_for_feedback(text: &str) -> bool {
    #[cfg(all(target_os = "linux", not(test)))]
    {
        let engine = engine();
        let result = {
            let mut state = engine.lock();
            if state.worker_started {
                state.recover_clipped(text, Instant::now(), i18n::language())
            } else {
                SpeechAdmission::Unchanged
            }
        };
        if result != SpeechAdmission::Unchanged {
            engine.changed.notify_one();
        }
        result == SpeechAdmission::Claimed
    }
    #[cfg(not(all(target_os = "linux", not(test))))]
    {
        let _ = text;
        false
    }
}

/// Revoke the active ticket and the single pending utterance. This does not
/// change the user's preference, so a later admitted focus can speak again.
pub(crate) fn cancel() {
    let engine = engine();
    let changed = engine.lock().revoke_if_live();
    if changed {
        engine.changed.notify_one();
    }
}

/// Existing actual resume event owner calls this; it never launches I/O or
/// changes the saved preference. The worker alone stops/reaps its child.
pub(crate) fn resume_boundary(boundary: ResumeBoundary) {
    let engine = engine();
    let changed = engine.lock().resume_boundary(boundary);
    if changed { engine.changed.notify_one(); }
}

/// Publishing eligible Settings labels is distinct from claiming speech.
pub(crate) fn accepts_public_focus() -> bool {
    engine().lock().accepts_public_focus(cfg!(all(target_os = "linux", not(test))))
}

/// This is an unavailable/error indication, not a claim that sound reached
/// the speakers. A current successful reprobe clears only backend absence.
pub(crate) fn failed() -> bool {
    engine().lock().readout_failed(cfg!(all(target_os = "linux", not(test))))
}

#[cfg(target_os = "linux")]
fn ensure_worker(engine: &'static Engine) {
    if !engine.lock().reserve_worker_start() {
        return;
    }
    if std::thread::Builder::new()
        .name("aurora-public-reader".into())
        .spawn(move || linux::run(engine))
        .is_err()
    {
        engine.update_readout(true, Mailbox::worker_start_failed);
    }
}

// Both probe and launch use the same fixed distributor-owned candidates.
// The pure policy is also built in test binaries on unsupported platforms;
// only the Linux worker supplies filesystem metadata and a real spawn.
#[cfg(any(target_os = "linux", test))]
const SYNTHESIZERS: [(&str, bool); 2] = [
    ("/usr/bin/espeak-ng", false),
    ("/usr/bin/espeak", true),
];

#[cfg(any(target_os = "linux", test))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CandidateEvidence {
    Eligible,
    Ineligible,
    Unknown,
}

#[cfg(any(target_os = "linux", test))]
fn candidate_evidence(metadata: Result<(bool, u32), std::io::ErrorKind>) -> CandidateEvidence {
    match metadata {
        Ok((true, mode)) if mode & 0o111 != 0 => CandidateEvidence::Eligible,
        Ok(_) | Err(std::io::ErrorKind::NotFound) => CandidateEvidence::Ineligible,
        // A metadata failure other than absence is not proof of a bad
        // file. Do not silently bypass a potentially valid first program.
        Err(_) => CandidateEvidence::Unknown,
    }
}

#[cfg(any(target_os = "linux", test))]
fn fixed_available(mut probe: impl FnMut(&'static str) -> CandidateEvidence) -> bool {
    SYNTHESIZERS.iter().any(|&(path, _)| probe(path) == CandidateEvidence::Eligible)
}

#[cfg(any(target_os = "linux", test))]
fn launch_fixed<T>(
    job: &Utterance,
    mut probe: impl FnMut(&'static str) -> CandidateEvidence,
    mut live: impl FnMut() -> bool,
    mut spawn: impl FnMut(&'static str, SpeechParams) -> std::io::Result<T>,
) -> std::io::Result<Option<T>> {
    for (exe, classic) in SYNTHESIZERS {
        if !live() { return Ok(None); }
        if probe(exe) == CandidateEvidence::Ineligible { continue; }
        // Metadata may have taken time or focus/locale/wake may have
        // changed. Recheck just before each attempt, never hold the state
        // mutex over filesystem or process I/O.
        if !live() { return Ok(None); }
        let params = speech_params(job.settings, job.language, classic);
        match spawn(exe, params) {
            Ok(child) => return Ok(Some(child)),
            // Keep the existing absent-program/loader fallback. A genuinely
            // eligible or unproven program reporting PermissionDenied or
            // any other error is a real failure, not permission to skip it.
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(error) => return Err(error),
        }
    }
    if !live() { return Ok(None); }
    Err(std::io::Error::from(std::io::ErrorKind::NotFound))
}

// Keep the production backend type-checked by Linux test builds; tests
// cannot reach its launch path because publication/speak are gated above.
#[cfg(target_os = "linux")]
mod linux {
    use super::*;
    use std::io::{self, Write};
    use std::os::fd::AsRawFd;
    use std::os::unix::{fs::PermissionsExt, process::CommandExt};
    use std::process::{Child, Command, ExitStatus, Stdio};
    // Never search PATH or execute a user-supplied path, shell, service or
    // network provider. Both binaries are distro-owned local tools.
    const POLL: Duration = Duration::from_millis(20);
    const MAX_SPEECH: Duration = Duration::from_secs(20);

    enum Ready {
        Probe(u64),
        Speech(Utterance),
    }

    fn next(engine: &Engine) -> Ready {
        let mut state = engine.lock();
        loop {
            match state.next_work(Instant::now(), i18n::language()) {
                Work::Probe(revision) => return Ready::Probe(revision),
                Work::Speech(job) => return Ready::Speech(job),
                Work::WaitUntil(ready_at) => {
                    // Re-evaluate after every notification (replacement or
                    // revocation) rather than sleeping on an obsolete ticket.
                    let delay = ready_at.saturating_duration_since(Instant::now());
                    let (guard, _) = engine.changed.wait_timeout(state, delay)
                        .unwrap_or_else(|e| e.into_inner());
                    state = guard;
                }
                Work::Idle => {
                    // Idle (including disabled) does not poll.
                    state = engine.changed.wait(state).unwrap_or_else(|e| e.into_inner());
                }
            }
        }
    }

    fn probe_candidate(path: &'static str) -> CandidateEvidence {
        candidate_evidence(std::fs::metadata(path)
            .map(|m| (m.is_file(), m.permissions().mode()))
            .map_err(|error| error.kind()))
    }

    fn available() -> bool {
        fixed_available(probe_candidate)
    }

    pub(super) fn run(engine: &'static Engine) {
        loop {
            match next(engine) {
                Ready::Probe(revision) => {
                    let available = available();
                    engine.finish_worker_probe(revision, available);
                }
                Ready::Speech(job) => {
                    let (result, drained) = render(engine, &job);
                    engine.finish_worker_speech(
                        job.generation, i18n::language(), result, drained, Instant::now(),
                    );
                }
            }
        }
    }

    struct OwnedChild {
        child: Child,
        reaped: bool,
    }

    impl OwnedChild {
        fn try_wait(&mut self) -> io::Result<Option<ExitStatus>> {
            let result = self.child.try_wait()?;
            self.reaped = result.is_some();
            Ok(result)
        }

        fn stop_and_reap(&mut self) -> bool {
            if self.reaped { return true; }
            // Stop only our own child. A failed kill can mean it already
            // exited; only the real wait/reap establishes retirement.
            let _ = self.child.kill();
            if self.child.wait().is_ok() {
                self.reaped = true;
            }
            self.reaped
        }
    }

    impl Drop for OwnedChild {
        fn drop(&mut self) {
            // Last-resort cleanup of that exact child only, never a
            // process search. A failed explicit reap is still quarantined.
            let _ = self.stop_and_reap();
        }
    }

    fn launch(engine: &Engine, job: &Utterance) -> io::Result<Option<OwnedChild>> {
        let parent = unsafe { libc::getpid() };
        launch_fixed(job, probe_candidate,
            || engine.lock().can_handoff_at(job, i18n::language(), Instant::now()),
            |exe, p| {
            let mut command = Command::new(exe);
            command.args(["--stdin", "-b", "1", "-a"])
                .arg(p.amplitude.to_string())
                .arg("-s").arg(p.speed.to_string())
                .arg("-p").arg(p.pitch.to_string())
                .args(["-v", p.voice])
                // Do not consume user-defined synthesizer data paths or loader
                // overrides; the fixed distro program uses its installed data.
                .env_remove("ESPEAK_DATA_PATH")
                .env_remove("ESPEAKNG_DATA_PATH")
                .env_remove("LD_PRELOAD")
                .env_remove("LD_LIBRARY_PATH")
                .env_remove("LD_AUDIT")
                .stdin(Stdio::piped())
                .stdout(Stdio::null())
                .stderr(Stdio::null());
            // The job is owned by this app's persistent worker, including
            // abrupt process exit. The second parent check closes fork/exit
            // before prctl. No arbitrary code or allocation in pre_exec.
            unsafe {
                command.pre_exec(move || {
                    if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL, 0, 0, 0) != 0
                        || libc::getppid() != parent
                    {
                        return Err(io::Error::from_raw_os_error(libc::ESRCH));
                    }
                    Ok(())
                });
            }
            command.spawn().map(|child| OwnedChild { child, reaped: false })
        })
    }

    fn handoff_allowed(engine: &Engine, job: &Utterance) -> bool {
        engine.lock().can_handoff_at(job, i18n::language(), Instant::now())
    }

    fn failed_if_live(engine: &Engine, job: &Utterance) -> OutputReceipt {
        if handoff_allowed(engine, job) { OutputReceipt::Failed } else { OutputReceipt::Interrupted }
    }

    fn render(engine: &Engine, job: &Utterance) -> (OutputReceipt, bool) {
        if !handoff_allowed(engine, job) {
            return (OutputReceipt::Interrupted, true); // no child was launched
        }
        let mut active = match launch(engine, job) {
            Ok(Some(child)) => child,
            Ok(None) => return (OutputReceipt::Interrupted, true),
            Err(_) => return (failed_if_live(engine, job), true),
        };
        let result = render_owned(engine, job, &mut active);
        let drained = active.stop_and_reap();
        (result, drained)
    }

    fn render_owned(engine: &Engine, job: &Utterance, active: &mut OwnedChild) -> OutputReceipt {
        let mut stdin = match active.child.stdin.take() {
            Some(pipe) => pipe,
            None => return failed_if_live(engine, job),
        };
        // A single short nonblocking write, smaller than Linux PIPE_BUF.
        // The lock only covers the bounded handoff and ticket check, never
        // spawn, blocking pipe I/O, wait, or child cleanup. Revocation before the
        // check prevents stale text entering the new child at all.
        let fd = stdin.as_raw_fd();
        if unsafe {
            let flags = libc::fcntl(fd, libc::F_GETFL);
            flags < 0 || libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) < 0
        } {
            return failed_if_live(engine, job);
        }
        {
            let mut state = engine.lock();
            if !state.can_handoff_at(job, i18n::language(), Instant::now()) {
                return OutputReceipt::Interrupted;
            }
            if !matches!(stdin.write(job.text.as_bytes()), Ok(n) if n == job.text.len()) {
                return OutputReceipt::Failed;
            }
            // EOF is part of the short handoff. Do not let a revocation
            // slip between this check/write and committing the input.
            drop(stdin);
            state.mark_handoff(job.generation);
        }
        // After the text is handed off, keep the existing active time
        // budget and revocation checks; queue age must not clip live speech.
        let deadline = Instant::now() + MAX_SPEECH;
        loop {
            if !engine.lock().can_output(job.generation, i18n::language()) {
                return OutputReceipt::Interrupted; // render still has to prove reap.
            }
            match active.try_wait() {
                Ok(Some(status)) if status.success() => return OutputReceipt::Success,
                Ok(Some(_)) => return OutputReceipt::NonZeroOrTimedOut,
                Err(_) => return OutputReceipt::Failed,
                Ok(None) if Instant::now() >= deadline => return OutputReceipt::NonZeroOrTimedOut,
                Ok(None) => {}
            }
            let state = engine.lock();
            if !state.can_output(job.generation, i18n::language()) {
                return OutputReceipt::Interrupted;
            }
            // Notifications wake immediately for replacement/revocation;
            // bounded polling only while the one owned child is active.
            let (_state, _) = engine.changed.wait_timeout(state, POLL)
                .unwrap_or_else(|e| e.into_inner());
        }
    }
}

#[cfg(test)]
mod status_wake_tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn on() -> ReaderSettings {
        ReaderSettings { enabled: true, ..Default::default() }
    }

    fn initial_probe(engine: &Engine, now: Instant) -> u64 {
        let mut state = engine.lock();
        assert!(state.configure_at(on(), i18n::Lang::English, now));
        state.take_probe().expect("initial synthetic backend probe")
    }

    #[test]
    fn readout_probe_wake_is_distinct_current_and_outside_reader_locks() {
        let engine = Arc::new(Engine::default());
        let observed = Arc::new(Mutex::new(Vec::new()));
        let _bound = engine.subscribe_status_wake({
            let engine = Arc::downgrade(&engine);
            let observed = observed.clone();
            move || {
                let engine = engine.upgrade().unwrap();
                let failed = engine.state.try_lock().unwrap().readout_failed(true);
                let wake = engine.status_wake.try_lock().unwrap().upgrade().unwrap();
                assert!(wake.gate.try_lock().is_ok(), "lease gate held through wake");
                observed.lock().unwrap().push(failed);
            }
        });
        let revision = initial_probe(&engine, Instant::now());
        let count = || observed.lock().unwrap().len();
        assert_eq!(count(), 0, "registration and initial healthy state are quiet");
        // Both stale outcomes, a duplicate unavailable result, and a
        // duplicate successful probe are non-transitions.
        engine.finish_worker_probe(revision.wrapping_sub(1), false);
        assert_eq!(count(), 0);
        engine.finish_worker_probe(revision, false);
        engine.finish_worker_probe(revision, false);
        engine.finish_worker_probe(revision.wrapping_sub(1), true);
        assert_eq!(*observed.lock().unwrap(), [true]);
        let due = engine.lock().unavailable_until.expect("unchanged retry deadline");
        assert!(matches!(
            engine.lock().next_work(due, i18n::Lang::English),
            Work::Probe(retry) if retry == revision
        ));
        engine.finish_worker_probe(revision, true);
        engine.finish_worker_probe(revision, true);
        assert_eq!(*observed.lock().unwrap(), [true, false]);
    }

    #[test]
    fn readout_failure_recovery_and_cancel_use_current_worker_receipts_only() {
        let engine = Engine::default();
        let count = Arc::new(AtomicUsize::new(0));
        let _bound = engine.subscribe_status_wake({
            let count = count.clone();
            move || { count.fetch_add(1, Ordering::SeqCst); }
        });
        let en = i18n::Lang::English;
        let now = Instant::now();
        let revision = initial_probe(&engine, now);
        engine.finish_worker_probe(revision, true);
        let take = |at| {
            let mut state = engine.lock();
            assert_eq!(state.admit("Public synthetic row", at, en), SpeechAdmission::Claimed);
            state.take_speech().unwrap().generation
        };
        let cancelled = take(now);
        assert!(engine.lock().revoke_if_live());
        engine.finish_worker_speech(cancelled, en, OutputReceipt::Failed, true, now);
        assert_eq!(count.load(Ordering::SeqCst), 0);
        let failed = take(now);
        engine.finish_worker_speech(failed, en, OutputReceipt::NonZeroOrTimedOut, true, now);
        engine.finish_worker_speech(failed, en, OutputReceipt::Failed, true, now);
        engine.finish_worker_probe(revision, true);
        assert_eq!(count.load(Ordering::SeqCst), 1);
        assert!(engine.lock().readout_failed(true), "probe must not clear output failure");
        let later = now + DRAINED_OUTPUT_RETRY_COOLDOWN;
        let retried = take(later);
        engine.finish_worker_speech(retried, en, OutputReceipt::Success, true, later);
        assert_eq!(count.load(Ordering::SeqCst), 2);
        let undrained = take(later + FOCUS_SETTLE);
        assert!(engine.lock().revoke_if_live());
        engine.finish_worker_speech(undrained, en, OutputReceipt::Interrupted, false, later);
        assert_eq!(count.load(Ordering::SeqCst), 3, "unreaped output remains unavailable");
        engine.finish_worker_probe(revision, true);
        assert!(engine.lock().readout_failed(true));
        assert_eq!(count.load(Ordering::SeqCst), 3, "unreaped failure is not cleared");
        engine.update_readout(true, |state| state.configure_at(ReaderSettings::default(), en, later));
        assert!(!engine.lock().readout_failed(true));
        assert_eq!(count.load(Ordering::SeqCst), 4, "off hides the failure readout");
    }

    #[test]
    fn readout_old_targets_and_destroyed_consumer_cannot_repaint() {
        let engine = Engine::default();
        let before = Arc::new(AtomicUsize::new(0));
        let first = engine.subscribe_status_wake({
            let before = before.clone();
            move || { before.fetch_add(1, Ordering::SeqCst); }
        });
        let previous = first.target.clone();
        let after = Arc::new(AtomicUsize::new(0));
        let successor = engine.subscribe_status_wake({
            let after = after.clone();
            move || { after.fetch_add(1, Ordering::SeqCst); }
        });
        // A worker could already have captured the old target before it
        // was replaced. Retiring the old handle must not clear the successor.
        previous.notify();
        drop(first);
        assert_eq!(before.load(Ordering::SeqCst), 0);
        let revision = initial_probe(&engine, Instant::now());
        engine.finish_worker_probe(revision, false);
        assert_eq!(after.load(Ordering::SeqCst), 1);
        let captured = successor.target.clone();
        drop(successor);
        assert!(engine.status_wake.lock().unwrap().upgrade().is_none());
        captured.notify();
        engine.finish_worker_probe(revision, true);
        assert_eq!(after.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn m54y_reader_reopened_host_rejects_old_queue_and_duplicate_receipts() {
        let engine = Engine::default();
        let en = i18n::Lang::English;
        let fr = i18n::Lang::French;
        let now = Instant::now();
        let old_count = Arc::new(AtomicUsize::new(0));
        let old_registration = engine.subscribe_status_wake({
            let count = old_count.clone();
            move || { count.fetch_add(1, Ordering::SeqCst); }
        });
        let old_target = old_registration.target.clone();
        let old_revision = initial_probe(&engine, now);
        engine.finish_worker_probe(old_revision, true);
        let old_generation = {
            let mut state = engine.lock();
            assert_eq!(state.admit("Public first", now, en), SpeechAdmission::Claimed);
            let Work::Speech(first) = state.next_work(now, en) else { panic!("first offer") };
            state.mark_handoff_at(first.generation, now);
            for label in ["Public stale A", "Public stale B"] {
                assert_eq!(state.admit(label, now, en), SpeechAdmission::Claimed);
            }
            assert_eq!(state.pending.as_ref().unwrap().text, "Public stale B");
            assert!(state.resume_boundary(ResumeBoundary::Suspend));
            assert!(state.pending.is_none(), "suspend must forget queued text");
            assert!(!state.can_handoff_at(&first, en, now));
            first.generation
        };
        engine.update_readout(true, |state| {
            assert!(state.configure_at(ReaderSettings::default(), en, now));
            assert!(state.configure_at(on(), fr, now));
            state.resume_boundary(ResumeBoundary::Retire);
            assert!(state.paused, "retire must not unpause the reopened host");
            assert_eq!(state.admit("Public while paused", now, fr), SpeechAdmission::Unchanged);
            assert!(matches!(state.next_work(now, fr), Work::Idle));
        });
        let new_count = Arc::new(AtomicUsize::new(0));
        let _new_registration = engine.subscribe_status_wake({
            let count = new_count.clone();
            move || { count.fetch_add(1, Ordering::SeqCst); }
        });
        old_target.notify();
        drop(old_registration);
        assert_eq!(old_count.load(Ordering::SeqCst), 0);
        engine.finish_worker_probe(old_revision, false);
        assert!(!engine.lock().readout_failed(true), "old probe cannot poison new voice");
        {
            let mut state = engine.lock();
            assert!(state.resume_boundary(ResumeBoundary::Resume));
            assert!(matches!(state.next_work(now, fr), Work::Idle), "old handoff still owns drain");
        }
        engine.finish_worker_speech(old_generation, en, OutputReceipt::Failed, true, now);
        let new_revision = {
            let mut state = engine.lock();
            let Work::Probe(revision) = state.next_work(now, fr) else { panic!("new voice probe") };
            assert_ne!(revision, old_revision);
            revision
        };
        engine.finish_worker_probe(new_revision, true);
        let current_generation = {
            let mut state = engine.lock();
            assert!(matches!(state.next_work(now, fr), Work::Idle), "no stale replay");
            assert_eq!(state.admit("Public fresh", now, fr), SpeechAdmission::Claimed);
            let Work::Speech(current) = state.next_work(now, fr) else { panic!("fresh offer") };
            assert_eq!(current.text, "Public fresh");
            assert_eq!(current.language, fr);
            state.mark_handoff_at(current.generation, now);
            current.generation
        };
        engine.finish_worker_speech(old_generation, en, OutputReceipt::Success, true, now);
        assert!(engine.lock().can_output(current_generation, fr), "duplicate drain cannot clear new owner");
        assert_eq!(new_count.load(Ordering::SeqCst), 0);
        engine.finish_worker_speech(current_generation, fr, OutputReceipt::NonZeroOrTimedOut, true, now);
        engine.finish_worker_speech(current_generation, fr, OutputReceipt::Success, true, now);
        engine.finish_worker_probe(old_revision, true);
        assert!(engine.lock().readout_failed(true));
        assert_eq!(new_count.load(Ordering::SeqCst), 1);
        let retry = now + DRAINED_OUTPUT_RETRY_COOLDOWN;
        let retried = {
            let mut state = engine.lock();
            assert_eq!(state.admit("Public too soon", now, fr), SpeechAdmission::Unchanged);
            assert!(matches!(state.next_work(retry, fr), Work::Idle), "cooldown must not replay");
            assert_eq!(state.admit("Public newer", retry, fr), SpeechAdmission::Claimed);
            let Work::Speech(current) = state.next_work(retry, fr) else { panic!("fresh recovery") };
            assert_eq!(current.text, "Public newer");
            current.generation
        };
        engine.finish_worker_speech(retried, fr, OutputReceipt::Success, true, retry);
        assert_eq!(new_count.load(Ordering::SeqCst), 2);
        assert!(!engine.lock().readout_failed(true));
        assert!(matches!(engine.lock().next_work(retry, fr), Work::Idle));
        assert_eq!(old_count.load(Ordering::SeqCst), 0);
    }
}

#[cfg(test)]
mod tests {
    use crate::test_textures::FrameTextures;
    use super::*;

    fn on() -> ReaderSettings {
        ReaderSettings { enabled: true, ..Default::default() }
    }

    #[test]
    fn w52_reader_clipped_pending_and_pre_handoff_recover_from_a_fresh_offer_without_time_renewal() {
        let now = Instant::now();
        let ms = |n| now + Duration::from_millis(n);
        let en = i18n::Lang::English;
        for pre_handoff in [false, true] {
            let mut m = Mailbox::default();
            assert!(m.configure(on(), en));
            m.offer_at("Initial public focus", now);
            let preceding = m.take_speech().unwrap();
            m.mark_handoff(preceding.generation);
            assert_eq!(m.admit("Old slider 23%", ms(4), en), SpeechAdmission::Claimed);
            m.finish(preceding.generation, None);
            assert_eq!(m.pending.as_ref().unwrap().ready_at, ms(79));
            let in_flight = pre_handoff.then(|| m.take_speech().unwrap());
            assert!(m.cancel_clipped(ms(85)));
            assert!(m.pending.is_none());
            if let Some(old) = in_flight {
                assert!(!m.can_handoff_at(&old, en, ms(86)));
                m.finish_drained(old.generation, en, None, true);
            }
            assert_eq!(m.recover_clipped("Fresh painted label", ms(90), en), SpeechAdmission::Claimed);
            assert_eq!(m.recover_clipped("Duplicate retained pass", ms(91), en), SpeechAdmission::Unchanged);
            let job = m.take_speech().unwrap();
            assert_eq!(job.text, "Fresh painted label");
            assert_eq!(job.ready_at, ms(79));
            assert_eq!(job.expires_at, ms(504));
            assert!(m.can_handoff_at(&job, en, ms(503)));
            assert!(!m.can_handoff_at(&job, en, ms(504)));
        }
    }

    #[test]
    fn w52_reader_clipping_does_not_replay_spoken_text_or_cross_real_boundaries() {
        let now = Instant::now();
        let tick = |ms| now + Duration::from_millis(ms);
        let en = i18n::Lang::English;
        for boundary in ["handoff", "ordinary cancel", "expiry", "wake", "pause", "locale", "settings", "new focus", "second gap"] {
            let mut m = Mailbox::default();
            m.configure(on(), en);
            m.offer_at("Original public focus", now);
            if boundary == "handoff" {
                let handed = m.take_speech().unwrap();
                m.mark_handoff(handed.generation);
            }
            let gap = if boundary == "expiry" { tick(500) } else { tick(16) };
            assert!(m.cancel_clipped(gap));
            match boundary {
                "ordinary cancel" => { m.revoke_if_live(); }
                "wake" => { m.observe_wake(live_wake_epoch().wrapping_add(1)); }
                "pause" => { m.resume_boundary(ResumeBoundary::Suspend); }
                "locale" => { m.configure(on(), i18n::Lang::French); }
                "settings" => { m.configure(ReaderSettings { rate: 40, ..on() }, en); }
                "new focus" => { m.admit("A different row", tick(22), en); }
                "second gap" => { m.cancel_clipped(tick(32)); }
                _ => {}
            }
            let retry = m.recover_clipped("Fresh public focus", gap + Duration::from_millis(20), en);
            assert_ne!(retry, SpeechAdmission::Claimed, "{boundary}");
            assert_eq!(m.pending.as_ref().map(|u| u.text.as_str()),
                (boundary == "new focus").then_some("A different row"), "{boundary}");
        }
    }

    #[test]
    fn w52_reader_probe_and_launch_skip_only_proven_bad_first_candidate() {
        use std::io::{Error, ErrorKind};
        let zh = i18n::Lang::SimplifiedChinese;
        let mut mailbox = Mailbox::default();
        mailbox.configure(on(), zh);
        mailbox.offer("Public synthetic label");
        let job = mailbox.take_speech().unwrap();
        assert_eq!(job.language, zh);
        for first in [candidate_evidence(Ok((false, 0o755))),
            candidate_evidence(Ok((true, 0o644))), candidate_evidence(Err(ErrorKind::NotFound))]
        {
            assert_eq!(first, CandidateEvidence::Ineligible);
            let probe = |path| if path == "/usr/bin/espeak-ng" { first }
                else { candidate_evidence(Ok((true, 0o755))) };
            assert!(fixed_available(probe));
            let mut calls = Vec::new();
            let result = launch_fixed(&job, probe, || mailbox.can_output(job.generation, zh),
                |path, params| { calls.push((path, params)); Ok(17_u32) }).unwrap();
            assert_eq!(result, Some(17));
            assert_eq!(calls.len(), 1);
            assert_eq!(calls[0].0, "/usr/bin/espeak");
            assert_eq!(calls[0].1.voice, "zh");
        }
        let probe = |path| if path == "/usr/bin/espeak-ng" { candidate_evidence(Ok((false, 0o755))) }
            else { candidate_evidence(Ok((true, 0o600))) };
        assert!(!fixed_available(probe));
        let missing = launch_fixed::<()>(&job, probe, || true, |_, _| panic!("no candidate should launch"));
        assert_eq!(missing.unwrap_err().kind(), ErrorKind::NotFound);

        // Keep actual eligible first-program PermissionDenied, and do not
        // treat an unknown metadata result as proof of ineligibility.
        for first in [candidate_evidence(Ok((true, 0o755))), candidate_evidence(Err(ErrorKind::PermissionDenied))] {
            let probe = |path| if path == "/usr/bin/espeak-ng" { first } else { CandidateEvidence::Eligible };
            assert!(fixed_available(probe));
            let mut calls = Vec::new();
            let denied = launch_fixed::<()>(&job, probe, || true, |path, params| {
                calls.push((path, params));
                Err(Error::from(ErrorKind::PermissionDenied))
            });
            assert_eq!(denied.unwrap_err().kind(), ErrorKind::PermissionDenied);
            assert_eq!(calls.len(), 1);
            assert_eq!(calls[0].0, "/usr/bin/espeak-ng");
            assert_eq!(calls[0].1.voice, "cmn");
        }

        // A valid first success never opens a second child.
        let mut attempts = Vec::new();
        let first = launch_fixed(&job, |_| CandidateEvidence::Eligible, || true, |path, params| {
            attempts.push((path, params.voice));
            Ok(1_u32)
        }).unwrap();
        assert_eq!(first, Some(1));
        assert_eq!(attempts, [("/usr/bin/espeak-ng", "cmn")]);

        // The original actual spawn NotFound (e.g. vanished fixed file)
        // still allows the known second candidate, exactly once each.
        let mut attempts = Vec::new();
        let result = launch_fixed(&job, |_| CandidateEvidence::Eligible, || true, |path, params| {
            attempts.push((path, params.voice));
            if path == "/usr/bin/espeak-ng" { Err(Error::from(ErrorKind::NotFound)) }
            else { Ok(1_u32) }
        }).unwrap();
        assert_eq!(result, Some(1));
        assert_eq!(attempts, [("/usr/bin/espeak-ng", "cmn"), ("/usr/bin/espeak", "zh")]);
    }

    #[test]
    fn w52_reader_fixed_fallback_rechecks_retired_ticket_before_any_next_spawn() {
        use std::cell::RefCell;
        use std::io::{Error, ErrorKind};
        let zh = i18n::Lang::SimplifiedChinese;
        for revoke_during_probe in [true, false] {
            let now = Instant::now();
            let mut initial = Mailbox::default();
            initial.configure(on(), zh);
            initial.offer_at("Public old label", now);
            let old = initial.take_speech().unwrap();
            let mailbox = RefCell::new(initial);
            let mut probes = Vec::new();
            let mut spawned = Vec::new();
            let out = launch_fixed::<()>(&old, |path| {
                probes.push(path);
                if revoke_during_probe {
                    mailbox.borrow_mut().offer_at("Public newer label", now);
                }
                CandidateEvidence::Eligible
            }, || mailbox.borrow().can_output(old.generation, zh), |path, _| {
                spawned.push(path);
                mailbox.borrow_mut().offer_at("Public newer label", now);
                Err(Error::from(ErrorKind::NotFound))
            }).unwrap();
            assert!(out.is_none());
            assert_eq!(probes, ["/usr/bin/espeak-ng"]);
            if revoke_during_probe { assert!(spawned.is_empty()); }
            else { assert_eq!(spawned, ["/usr/bin/espeak-ng"]); }
            let mut state = mailbox.borrow_mut();
            assert!(!state.can_output(old.generation, zh));
            assert!(state.take_speech().is_none(), "old active slot must first retire");
            state.finish_drained(old.generation, zh, None, true);
            assert!(!state.failed);
            assert_eq!(state.take_speech().unwrap().text, "Public newer label");
        }
        let mut state = Mailbox::default();
        state.configure(on(), zh);
        state.offer("Public old canceled");
        let old = state.take_speech().unwrap();
        state.revoke_if_live();
        let out = launch_fixed::<()>(&old, |_| panic!("revoked before probe"),
            || state.can_output(old.generation, zh), |_, _| panic!("revoked before spawn")).unwrap();
        assert!(out.is_none());
    }

    #[test]
    fn w50_reader_latest_wins_idempotent_and_revocation_is_generation_bound() {
        let mut state = Mailbox::default();
        assert!(!state.offer("Public control"));
        assert!(state.configure(on(), i18n::Lang::English));
        assert!(state.offer("Public control"));
        let old = state.take_speech().unwrap();
        assert!(!state.configure(on(), i18n::Lang::English));
        assert!(state.current(old.generation));
        assert!(state.offer("Public toggle: On"));
        assert!(state.offer("Public volume: 50"));
        assert!(state.take_speech().is_none()); // one child at a time
        assert!(!state.current(old.generation));
        state.finish(old.generation, Some(false));
        assert!(!state.failed);
        let latest = state.take_speech().unwrap();
        assert_eq!(latest.text, "Public volume: 50");
        state.finish(latest.generation, Some(false));
        assert!(state.failed);
        state.offer("Public next control");
        let canceled = state.take_speech().unwrap();
        assert!(state.revoke_if_live());
        assert!(!state.revoke_if_live()); // idle revocation does not wake
        assert!(!state.current(canceled.generation));
        state.finish(canceled.generation, Some(true));
        assert!(state.failed); // old success cannot clear current error
        state.offer("Public fresh control");
        let current = state.take_speech().unwrap();
        state.finish(current.generation, Some(true));
        assert!(!state.failed);
        assert!(state.configure(ReaderSettings::default(), i18n::Lang::English));
        assert!(!state.current(current.generation));
        assert!(!state.offer("Public control"));
        assert!(state.configure(on(), i18n::Lang::English));
        assert!(state.pending.is_none()); // enable cannot replay old focus
    }

    #[test]
    fn w50_reader_volume_zero_language_change_and_input_bounds_revoke() {
        let mut state = Mailbox::default();
        state.configure(on(), i18n::Lang::English);
        state.offer("Public control");
        let before = state.generation;
        assert!(state.configure(on(), i18n::Lang::SimplifiedChinese));
        assert!(!state.current(before));
        assert!(state.pending.is_none());
        state.offer("公开控件");
        let chinese = state.take_speech().unwrap();
        assert_eq!(chinese.language, i18n::Lang::SimplifiedChinese);
        state.offer(&"a".repeat(MAX_LABEL_BYTES + 1));
        assert!(!state.current(chinese.generation));
        assert!(state.pending.is_none());
        state.finish(chinese.generation, None);
        assert!(!state.revoke_if_live());
        state.offer("a\0b");
        assert!(state.pending.is_none());
        state.offer("   ");
        assert!(state.pending.is_none());
        state.offer("Public control");
        let before = state.generation;
        state.configure(ReaderSettings { volume: 0, ..on() }, i18n::Lang::English);
        assert!(!state.current(before));
        assert!(!state.offer("Public control"));
        assert!(state.pending.is_none());
    }

    #[test]
    fn w50_reader_manual_voice_is_fresh_even_when_interface_is_unchanged() {
        use super::super::ReaderLanguage;
        let mut state = Mailbox::default();
        state.configure(on(), i18n::Lang::English);
        state.offer("Public control");
        let automatic = state.take_speech().unwrap();
        assert_eq!(automatic.language, i18n::Lang::English);
        let manual = ReaderSettings { language: ReaderLanguage::French, ..on() };
        assert!(state.configure(manual, i18n::Lang::English));
        assert!(!state.current(automatic.generation));
        state.finish(automatic.generation, Some(false));
        assert!(!state.failed);
        state.offer("Public control");
        let french = state.take_speech().unwrap();
        assert_eq!(french.language, i18n::Lang::French);
        state.finish(french.generation, Some(false));
        assert!(state.failed);
        assert!(!state.configure(manual, i18n::Lang::English));
        assert!(state.failed);
        let spanish = ReaderSettings { language: ReaderLanguage::Spanish, ..manual };
        state.configure(spanish, i18n::Lang::English);
        assert!(!state.failed); // new explicit voice may retry
        state.offer("Public control");
        let old_spanish = state.take_speech().unwrap();
        assert!(state.configure(spanish, i18n::Lang::Russian)); // UI text changed
        assert!(!state.current(old_spanish.generation));
        state.finish(old_spanish.generation, None);
        state.offer("Public control");
        let new_spanish = state.take_speech().unwrap();
        assert_eq!(new_spanish.language, i18n::Lang::Spanish);
        state.finish(new_spanish.generation, Some(true));
        assert!(state.configure(on(), i18n::Lang::Russian));
        state.offer("Public control");
        assert_eq!(state.take_speech().unwrap().language, i18n::Lang::Russian);
    }

    #[test]
    fn w51_reader_backend_probe_survives_cover_but_not_reconfiguration() {
        let mut state = Mailbox::default();
        assert!(state.configure(on(), i18n::Lang::English));
        let initial_probe = state.take_probe().unwrap();
        assert!(state.offer("Public control"));
        assert!(state.offer("Public next control"));
        assert!(state.revoke_if_live()); // OSK/PIN/authorization cover
        assert!(state.take_speech().is_none());
        state.finish_probe(initial_probe, false);
        assert!(state.failed); // Focus revocation must not mask an absent backend.
        let retry = state.unavailable_until.unwrap();
        let Work::Probe(recovered) = state.next_work(retry, i18n::Lang::English)
            else { panic!("cover must not strand a missing-backend timer"); };
        state.finish_probe_at(recovered, true, retry);
        assert!(!state.failed && state.pending.is_none());

        assert!(state.configure(on(), i18n::Lang::French));
        let fresh_probe = state.take_probe().unwrap();
        state.finish_probe(initial_probe, false);
        assert!(!state.failed);
        state.finish_probe(fresh_probe, true);
        assert!(!state.failed);

        assert!(state.configure(ReaderSettings::default(), i18n::Lang::French));
        assert!(state.take_probe().is_none());
        state.finish_probe(fresh_probe, false);
        assert!(!state.failed);
    }

    #[test]
    fn m29v_reader_recovers_backend_without_replaying_stale_focus() {
        let mut state = Mailbox::default();
        let start = Instant::now();
        let en = i18n::Lang::English;
        let zh = i18n::Lang::SimplifiedChinese;
        state.configure_at(on(), en, start);
        let initial = state.take_probe().unwrap();
        assert_eq!(state.admit("Old public row", start, en), SpeechAdmission::Claimed);
        state.finish_probe_at(initial, false, start);
        assert!(state.failed && state.pending.is_none());
        let at = start + MISSING_BACKEND_REPROBE;
        assert!(matches!(state.next_work(start, en), Work::WaitUntil(t) if t == at));
        let Work::Probe(revision) = state.next_work(at, en) else { panic!("worker timer"); };
        assert_eq!(state.admit("Hidden prior row", at, en), SpeechAdmission::Unchanged);
        state.configure_at(on(), zh, at);
        state.finish_probe_at(revision, true, at);
        assert!(state.pending.is_none() && state.probe_pending);
        let revision = state.take_probe().unwrap();
        state.finish_probe_at(revision, false, at);
        let next = at + MISSING_BACKEND_REPROBE;
        let Work::Probe(revision) = state.next_work(next, zh) else { panic!("current timer"); };
        state.finish_probe_at(revision, true, next);
        assert!(!state.failed && !state.backend_missing && state.pending.is_none());
        assert!(matches!(state.next_work(next, zh), Work::Idle));
        let fresh = "\u{6717}\u{8bfb}\u{5668}\u{97f3}\u{91cf} 75%";
        assert_eq!(state.admit(fresh, next, zh), SpeechAdmission::Claimed);
        let job = ready(&mut state, next, zh);
        assert_eq!(job.text, fresh);
        state.finish_drained(job.generation, zh, None, false);
        state.finish_probe_at(revision, true, next);
        assert!(state.failed && state.drain_uncertain);
        assert!(matches!(state.next_work(next + MISSING_BACKEND_REPROBE, zh), Work::Idle));
        let mut exhausted = Mailbox::default();
        exhausted.configure_at(on(), en, start);
        let initial = exhausted.take_probe().unwrap();
        exhausted.finish_probe_at(initial, false, start);
        for i in 1..=MAX_MISSING_BACKEND_REPROBES {
            let now = start + MISSING_BACKEND_REPROBE * u32::from(i);
            let Work::Probe(revision) = exhausted.next_work(now, en) else { panic!("bounded timer"); };
            exhausted.finish_probe_at(revision, false, now);
        }
        let late = start + MISSING_BACKEND_REPROBE * 10;
        assert!(matches!(exhausted.next_work(late, en), Work::Idle));
        assert_eq!(exhausted.admit("No stale replay", late, en), SpeechAdmission::Unchanged);
        assert!(exhausted.failed && exhausted.pending.is_none());
    }

    #[test]
    fn w51_reader_failed_worker_retries_only_on_changed_configuration() {
        let mut state = Mailbox::default();
        assert!(!state.reserve_worker_start());
        assert!(state.configure(on(), i18n::Lang::English));
        assert!(state.reserve_worker_start());
        assert!(state.offer("Public control"));
        let retired_revision = state.settings_revision;
        state.worker_start_failed();
        state.finish_probe(retired_revision, true);
        assert!(state.failed && !state.backend_missing);
        assert!(state.take_speech().is_none());
        assert!(!state.configure(on(), i18n::Lang::English));
        assert!(!state.reserve_worker_start()); // Identical frames never spin.

        let changed = ReaderSettings { rate: 30, ..on() };
        assert!(state.configure(changed, i18n::Lang::English));
        assert!(state.reserve_worker_start());
        assert!(!state.reserve_worker_start()); // Still only one live worker.
    }

    use crate::bigpicture::focus::reader as focus;

    #[derive(Default)]
    struct FakeOutput(Vec<(String, i18n::Lang)>);

    impl FakeOutput {
        fn handoff(&mut self, state: &Mailbox, job: &Utterance, live: i18n::Lang) -> bool {
            if !state.can_output(job.generation, live) {
                return false;
            }
            self.0.push((job.text.clone(), job.language));
            true
        }
    }

    #[test]
    fn w52_reader_announce_expires_pending_at_the_exact_deadline() {
        let (start, lang) = (Instant::now(), i18n::Lang::English);
        let mut state = Mailbox::default();
        state.configure(on(), lang);
        let Work::Probe(probe) = state.next_work(start, lang) else { panic!("expected probe") };
        let expired_at = start + MAX_HANDOFF_AGE;
        assert_eq!(state.admit("Old public focus", start, lang), SpeechAdmission::Claimed);
        state.finish_probe_at(probe, true, expired_at);
        assert!(matches!(state.next_work(expired_at, lang), Work::Idle));
        assert!(state.pending.is_none() && state.active.is_none() && !state.failed);

        // New input can claim a slot; the expired label did not get replayed.
        assert_eq!(state.admit("New public focus", expired_at, lang), SpeechAdmission::Claimed);
        let job = ready(&mut state, expired_at, lang);
        let mut sink = FakeOutput::default();
        assert!(sink.handoff(&state, &job, lang));
        assert_eq!(sink.0, [("New public focus".to_owned(), lang)]);
    }

    #[test]
    fn w52_reader_announce_handoff_rechecks_expiry_and_existing_revocation() {
        let (start, lang) = (Instant::now(), i18n::Lang::English);
        let mut state = Mailbox::default();
        state.configure(on(), lang);
        accept_probe(&mut state, start, lang);
        state.admit("Old preparing focus", start, lang);
        let old = ready(&mut state, start, lang);
        let deadline = start + MAX_HANDOFF_AGE;
        let mut sink = FakeOutput::default();
        let offer = |sink: &mut FakeOutput, state: &Mailbox, job: &Utterance, now| {
            state.can_handoff_at(job, lang, now) && sink.handoff(state, job, lang)
        };
        assert!(state.can_handoff_at(&old, lang, deadline - Duration::from_millis(1)));
        assert!(!offer(&mut sink, &state, &old, deadline));
        state.finish_drained(old.generation, lang, None, true);
        assert!(!state.failed);

        state.admit("Focus before cover", deadline, lang);
        let covered = ready(&mut state, deadline, lang);
        assert!(state.revoke_if_live());
        assert!(!offer(&mut sink, &state, &covered, deadline));
        state.finish_drained(covered.generation, lang, None, true);

        state.admit("Public after reveal", deadline, lang);
        let new = ready(&mut state, deadline, lang);
        assert!(offer(&mut sink, &state, &new, deadline));
        // Active cancellation still depends on the ticket, not its queue age.
        assert!(state.can_output(new.generation, lang));
        assert_eq!(sink.0, [("Public after reveal".to_owned(), lang)]);
    }

    #[test]
    fn w52_reader_announce_drops_expired_replacement_while_old_child_is_draining() {
        let (start, lang) = (Instant::now(), i18n::Lang::English);
        let mut state = Mailbox::default();
        let mut sink = FakeOutput::default();
        state.configure(on(), lang);
        accept_probe(&mut state, start, lang);
        state.admit("Public already handed off", start, lang);
        let playing = ready(&mut state, start, lang);
        assert!(sink.handoff(&state, &playing, lang));
        let new_at = start + Duration::from_millis(10);
        state.admit("Public first replacement", start, lang);
        state.admit("Public latest replacement", new_at, lang);
        assert_eq!(state.pending.as_ref().unwrap().text, "Public latest replacement");
        assert_eq!(state.active, Some(playing.generation));
        assert!(!state.can_output(playing.generation, lang));

        let deadline = new_at + MAX_HANDOFF_AGE;
        assert!(matches!(state.next_work(deadline, lang), Work::Idle));
        assert!(state.pending.is_none());
        assert_eq!(state.active, Some(playing.generation)); // no fake reap or second child
        state.finish_drained(playing.generation, lang, None, true);
        assert!(matches!(state.next_work(deadline, lang), Work::Idle));
        assert_eq!(sink.0, [("Public already handed off".to_owned(), lang)]);
    }

    fn retained_focus(
        ctx: &egui::Context, textures: &mut FrameTextures, state: &mut Mailbox, now: Instant,
        focus: Option<(focus::Scope, &'static str, &'static str)>,
    ) {
        let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
            let ctx = ui.ctx();
            focus::begin(ctx, true);
            let scope = focus.map(|(scope, _, _)| scope);
            focus::begin_layer(ctx, scope);
            let id = focus.map(|(_, name, text)| {
                let id = egui::Id::new(name);
                focus::offer_reader_label(ctx, id, true, text);
                id
            });
            focus::select_with_scope(ctx, scope, id);
            match focus::end(ctx, true) {
                focus::Effect::Speak(label) => { assert!(state.offer_at(&label, now)); }
                focus::Effect::Cancel => { state.revoke_if_live(); }
                focus::Effect::CancelClipped => { state.cancel_clipped(now); }
                focus::Effect::RecoverClipped(label) => {
                    state.recover_clipped(&label, now, i18n::Lang::English);
                }
                focus::Effect::None => {}
            }
        });
        textures.finish(&mut out);
    }

    fn ready(state: &mut Mailbox, at: Instant, live: i18n::Lang) -> Utterance {
        match state.next_work(at, live) {
            Work::Speech(job) => job,
            _ => panic!("a current focus must be ready"),
        }
    }

    fn accept_probe(state: &mut Mailbox, at: Instant, live: i18n::Lang) {
        let Work::Probe(revision) = state.next_work(at, live) else { panic!("expected probe") };
        state.finish_probe(revision, true);
    }

    #[test]
    fn w52_access_speech_drain_suspend_resume_and_wake_never_replay_queued_public_text() {
        let mut state = Mailbox::default();
        let mut output = FakeOutput::default();
        let en = i18n::Lang::English;
        let start = Instant::now();
        state.configure(on(), en);
        accept_probe(&mut state, start, en);
        state.admit("Public before sleep", start, en);
        let prior = ready(&mut state, start, en);
        assert!(output.handoff(&state, &prior, en));
        state.admit("Public queued before sleep", start, en);
        assert!(state.resume_boundary(ResumeBoundary::Suspend));
        assert!(!state.can_output(prior.generation, en));
        assert!(state.pending.is_none());
        assert_eq!(state.admit("Public paint while paused", start, en), SpeechAdmission::Unchanged);
        // Lost monitor / a mere input invalidation cannot unpause a real sleep.
        assert!(!state.resume_boundary(ResumeBoundary::Retire));
        assert!(state.paused);
        state.configure_at(ReaderSettings { rate: 30, ..on() }, en, start);
        assert!(state.paused);
        assert!(matches!(state.next_work(start + FOCUS_SETTLE, en), Work::Idle));
        assert!(state.resume_boundary(ResumeBoundary::Resume));
        assert!(!state.paused);
        assert!(matches!(state.next_work(start + FOCUS_SETTLE, en), Work::Idle),
            "old child must still be proven reaped");
        state.finish_drained(prior.generation, en, Some(false), true);
        accept_probe(&mut state, start + FOCUS_SETTLE, en);
        assert!(state.pending.is_none());
        assert_eq!(state.admit("Public after fresh focus", start + FOCUS_SETTLE, en), SpeechAdmission::Claimed);
        let fresh = ready(&mut state, start + FOCUS_SETTLE, en);
        assert!(state.current_at_wake(fresh.generation, 0));
        assert!(!state.current_at_wake(fresh.generation, 1));
        assert!(output.handoff(&state, &fresh, en));
        assert!(state.observe_wake(1));
        assert!(!state.current_at_wake(fresh.generation, 1));
        state.finish_drained(fresh.generation, en, Some(true), true);
        assert_eq!(output.0, [("Public before sleep".to_owned(), en), ("Public after fresh focus".to_owned(), en)]);
    }

    #[test]
    fn w52_access_speech_drain_failed_probe_retires_pending_and_requires_new_public_offer() {
        let mut state = Mailbox::default();
        let en = i18n::Lang::English;
        let start = Instant::now();
        state.configure(on(), en);
        let probe = state.take_probe().unwrap();
        assert_eq!(state.admit("Public queued during probe", start, en), SpeechAdmission::Claimed);
        state.finish_probe_at(probe, false, start);
        assert!(state.failed && state.pending.is_none());
        let retry = start + MISSING_BACKEND_REPROBE;
        assert!(matches!(state.next_work(start, en), Work::WaitUntil(at) if at == retry));
        assert_eq!(state.admit("Public reprobe request", retry, en), SpeechAdmission::Unchanged);
        let Work::Probe(probe) = state.next_work(retry, en) else { panic!("timed reprobe"); };
        state.finish_probe_at(probe, true, retry);
        assert!(state.pending.is_none());
        assert!(matches!(state.next_work(retry, en), Work::Idle));
        assert_eq!(state.admit("Public fresh after probe", retry, en), SpeechAdmission::Claimed);
        let fresh = ready(&mut state, retry, en);
        assert_eq!(fresh.text, "Public fresh after probe");
    }

    #[test]
    fn m29yr_reader_drained_output_retry_needs_fresh_visible_offer() {
        use OutputReceipt::{Failed, NonZeroOrTimedOut, Success};
        use SpeechAdmission::{Claimed, Unchanged};

        let lang = i18n::Lang::French;
        let now = Instant::now();
        let cd = DRAINED_OUTPUT_RETRY_COOLDOWN;
        let mut state = Mailbox::default();
        let mut sink = FakeOutput::default();
        state.configure_at(on(), lang, now);
        accept_probe(&mut state, now, lang);

        assert_eq!(state.admit("Première commande", now, lang), Claimed);
        let old = ready(&mut state, now, lang);
        assert!(sink.handoff(&state, &old, lang));
        state.finish_drained_at(old.generation, lang, NonZeroOrTimedOut, true, now);
        assert!(state.failed && state.accepts_public_focus(true));
        assert!(!state.accepts_public_focus(false));
        assert!(!state.configure_at(on(), lang, now));
        assert_eq!(state.admit("Avant le délai", now + cd / 2, lang), Unchanged);
        assert_eq!(state.recover_clipped("Ancienne commande", now + cd, lang), Unchanged);
        assert!(matches!(state.next_work(now + cd, lang), Work::Idle));
        assert!(state.failed, "a cooldown is not a successful render");

        assert_eq!(state.admit("Deuxième commande", now + cd, lang), Claimed);
        let retry = ready(&mut state, now + cd, lang);
        assert!(sink.handoff(&state, &retry, lang));
        let failed_again = now + cd + FOCUS_SETTLE;
        state.finish_drained_at(retry.generation, lang, NonZeroOrTimedOut, true, failed_again);
        assert_eq!(state.admit("Trop tôt", now + cd * 2, lang), Unchanged);
        assert!(matches!(state.next_work(failed_again + cd, lang), Work::Idle));
        assert_eq!(state.admit("Nouvelle commande", failed_again + cd, lang), Claimed);
        let fresh = ready(&mut state, failed_again + cd, lang);
        assert!(sink.handoff(&state, &fresh, lang));
        state.finish_drained_at(fresh.generation, lang, Success, true, failed_again + cd);
        assert!(!state.failed && state.drained_retry_at.is_none());
        assert_eq!(sink.0, [
            ("Première commande".to_owned(), lang),
            ("Deuxième commande".to_owned(), lang),
            ("Nouvelle commande".to_owned(), lang),
        ]);

        for (receipt, verified_reaped) in [(Failed, true), (NonZeroOrTimedOut, false)] {
            let mut state = Mailbox::default();
            state.configure_at(on(), lang, now);
            accept_probe(&mut state, now, lang);
            assert_eq!(state.admit("Commande publique", now, lang), Claimed);
            let job = ready(&mut state, now, lang);
            state.finish_drained_at(job.generation, lang, receipt, verified_reaped, now);
            assert!(state.failed && state.drained_retry_at.is_none());
            assert!(!state.accepts_public_focus(true));
            if !verified_reaped {
                assert_eq!(state.admit("Pas de reprise", now + cd, lang), Unchanged);
                assert!(matches!(state.next_work(now + cd, lang), Work::Idle));
            }
        }
    }

    #[test]
    fn m29yr_reader_settings_keeps_same_focus_silent_and_revokes_stale_retry() {
        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        let mut state = Mailbox::default();
        let mut sink = FakeOutput::default();
        let lang = i18n::Lang::SimplifiedChinese;
        let now = Instant::now();
        let late = now + DRAINED_OUTPUT_RETRY_COOLDOWN;
        let scope = focus::Scope { owner: 1, login: 2, visit: 3, layer: focus::Layer::Page };
        state.configure_at(on(), lang, now);
        accept_probe(&mut state, now, lang);
        ctx.set_zoom_factor(1.25);
        retained_focus(&ctx, &mut textures, &mut state, now, Some((scope, "volume", "朗读器音量 75%")));
        let old = ready(&mut state, now, lang);
        assert!(sink.handoff(&state, &old, lang));
        state.finish_drained_at(old.generation, lang, OutputReceipt::NonZeroOrTimedOut, true, now);
        assert!(state.accepts_public_focus(true));

        // Settings keeps publishing the valid row through the cooldown. A
        // repaint of that very row must not consume the retry at its deadline.
        retained_focus(&ctx, &mut textures, &mut state, late, Some((scope, "volume", "朗读器音量 75%")));
        assert!(matches!(state.next_work(late, lang), Work::Idle));
        retained_focus(&ctx, &mut textures, &mut state, late, Some((scope, "rate", "朗读器语速 50%")));
        let fresh = ready(&mut state, late, lang);
        retained_focus(&ctx, &mut textures, &mut state, late, None); // owner/cover revoked
        assert!(!sink.handoff(&state, &fresh, lang));
        state.finish_drained_at(fresh.generation, lang, OutputReceipt::NonZeroOrTimedOut, true, late);
        state.resume_boundary(ResumeBoundary::Suspend);
        state.resume_boundary(ResumeBoundary::Resume);
        assert!(matches!(state.next_work(late + DRAINED_OUTPUT_RETRY_COOLDOWN, lang), Work::Idle));
        assert_eq!(sink.0, [("朗读器音量 75%".to_owned(), lang)]);
    }

    #[test]
    fn w52_access_speech_drain_unverified_reap_blocks_new_children_across_settings_and_resume() {
        let mut state = Mailbox::default();
        let mut output = FakeOutput::default();
        let en = i18n::Lang::English;
        let fr = i18n::Lang::French;
        let start = Instant::now();
        state.configure(on(), en);
        accept_probe(&mut state, start, en);
        state.admit("Public old child", start, en);
        let old = ready(&mut state, start, en);
        assert!(output.handoff(&state, &old, en));
        state.admit("Public replacement", start, en);
        // Fake sink cannot certify the old child's termination.
        state.finish_drained(old.generation, en, Some(false), false);
        assert!(state.drain_uncertain && state.failed && state.pending.is_none());
        state.configure(on(), fr);
        state.resume_boundary(ResumeBoundary::Suspend);
        state.resume_boundary(ResumeBoundary::Resume);
        assert!(state.failed && state.drain_uncertain);
        assert_eq!(state.admit("Public new voice", start, fr), SpeechAdmission::Unchanged);
        assert!(matches!(state.next_work(start + FOCUS_SETTLE, fr), Work::Idle));
        assert_eq!(output.0, [("Public old child".to_owned(), en)]);
    }

    #[test]
    fn w52_m24g_nested_cover_and_reflow_announces_only_retained_public_parent() {
        use crate::bigpicture::focus_arbitrator::{FocusArbitratorState,FocusEvent,ForegroundLayer};
        let ctx=egui::Context::default();
        let mut textures = FrameTextures::default();
        let mut state=Mailbox::default();
        let mut sink=FakeOutput::default();
        let mut stack=FocusArbitratorState::new();
        let en=i18n::Lang::English;
        let now=Instant::now();
        state.configure(on(),en);
        accept_probe(&mut state,now,en);
        let parent=focus::Scope{owner:1,login:2,visit:3,layer:focus::Layer::Menu};
        stack.apply_event(FocusEvent::OpenLeftMenu);
        retained_focus(&ctx, &mut textures, &mut state,now,Some((parent,"safe-parent","Public parent")));
        let speaking=ready(&mut state,now,en);
        assert!(sink.handoff(&state,&speaking,en));
        // Same static semantic row after scale/time repaint must not enqueue.
        retained_focus(&ctx, &mut textures, &mut state,now+Duration::from_millis(20),Some((parent,"safe-parent","Public parent")));
        assert!(state.pending.is_none());
        stack.apply_event(FocusEvent::OpenModal);
        retained_focus(&ctx, &mut textures, &mut state,now,None);
        stack.apply_event(FocusEvent::OpenOsk);
        retained_focus(&ctx, &mut textures, &mut state,now,None);
        assert!(!state.can_output(speaking.generation,en));
        assert!(state.pending.is_none());
        state.finish_output(speaking.generation,en,Some(false));
        assert_eq!(stack.apply_event(FocusEvent::CloseTopOverlay).active_layer,ForegroundLayer::ModalDialog);
        retained_focus(&ctx, &mut textures, &mut state,now,None);
        assert!(matches!(state.next_work(now+FOCUS_SETTLE,en),Work::Idle));
        assert_eq!(stack.apply_event(FocusEvent::CloseTopOverlay).active_layer,ForegroundLayer::LeftSteamMenu);
        retained_focus(&ctx, &mut textures, &mut state,now,Some((parent,"safe-parent","Public parent")));
        let returned=ready(&mut state,now,en);
        assert!(sink.handoff(&state,&returned,en));
        state.finish_output(returned.generation,en,Some(true));
        assert_eq!(sink.0,[("Public parent".to_owned(),en),("Public parent".to_owned(),en)]);
        // Another account/lock loss while the returned focus is queued must
        // retire it and never replay a private or old-session label.
        let other=focus::Scope{owner:8,login:9,..parent};
        retained_focus(&ctx, &mut textures, &mut state,now,Some((other,"safe-parent","Public parent")));
        retained_focus(&ctx, &mut textures, &mut state,now,None);
        assert!(matches!(state.next_work(now+FOCUS_SETTLE,en),Work::Idle));
        assert_eq!(sink.0.len(),2);
    }

    #[test]
    fn w52_reader_same_page_reflow_recovers_only_a_not_yet_delivered_focus() {
        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        let mut box_ = Mailbox::default();
        let en = i18n::Lang::English;
        let page = focus::Scope { owner: 1, login: 2, visit: 3, layer: focus::Layer::Page };
        let row = egui::Id::new("public slider");
        let public = "UI Text Scale 125%";
        let start = Instant::now();
        box_.configure(on(), en);
        accept_probe(&mut box_, start, en);
        let frame = |textures: &mut FrameTextures, box_: &mut Mailbox, tick, visible: bool, covered: bool| {
            let at = start + Duration::from_millis(tick);
            let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
                let ctx = ui.ctx();
                focus::begin(ctx, true);
                let scope = (!covered).then_some(page);
                focus::begin_layer(ctx, scope);
                if visible { focus::offer_reader_label(ctx, row, true, public); }
                let boundary = focus::select_public(ctx, scope, (!covered).then_some(row), visible.then_some(row));
                if boundary == focus::Effect::Cancel { box_.revoke_if_live(); }
                match focus::end(ctx, true) {
                    focus::Effect::Speak(label) => { box_.admit(&label, at, en); }
                    focus::Effect::Cancel => { box_.revoke_if_live(); }
                    focus::Effect::CancelClipped => { box_.cancel_clipped(at); }
                    focus::Effect::RecoverClipped(label) => { box_.recover_clipped(&label, at, en); }
                    focus::Effect::None => {}
                }
            });
            textures.finish(&mut out);
        };
        frame(&mut textures, &mut box_, 0, true, false);
        frame(&mut textures, &mut box_, 16, false, false);
        assert!(box_.pending.is_none());
        frame(&mut textures, &mut box_, 32, true, false);
        frame(&mut textures, &mut box_, 48, true, false);
        let at = start + Duration::from_millis(48);
        let job = ready(&mut box_, at, en);
        let mut sink = FakeOutput::default();
        assert!(sink.handoff(&box_, &job, en));
        box_.mark_handoff(job.generation);
        frame(&mut textures, &mut box_, 64, false, false);
        frame(&mut textures, &mut box_, 80, true, false);
        assert!(box_.pending.is_none());
        box_.finish_drained(job.generation, en, None, true);
        frame(&mut textures, &mut box_, 96, false, true);
        assert!(box_.clipped_offer.is_none() && box_.pending.is_none());
        assert_eq!(sink.0, [(public.to_owned(), en)]);
    }

    #[test]
    fn w26a_confirmed_reader_scalar_burst_settles_across_idle_mailbox() {
        let start = Instant::now();
        let en = i18n::Lang::English;
        let mut state = Mailbox::default();
        assert!(state.configure_at(on(), en, start));
        accept_probe(&mut state, start, en);
        assert_eq!(state.admit("Public initial focus", start, en), SpeechAdmission::Claimed);
        let first = ready(&mut state, start, en);
        state.finish_output(first.generation, en, Some(true));

        let edits = [
            (10, ReaderSettings { rate: 41, ..on() }, "Public rate 41%"),
            (30, ReaderSettings { rate: 42, ..on() }, "Public rate 42%"),
            (48, ReaderSettings { rate: 42, pitch: 55, volume: 85, ..on() }, "Public volume 85%"),
        ];
        for (ms, settings, label) in edits {
            let at = start + Duration::from_millis(ms);
            // The settings path revokes before saving/readback.
            state.revoke_if_live();
            assert!(state.configure_at(settings, en, at));
            accept_probe(&mut state, at, en);
            let offer_at = at + Duration::from_millis(3);
            assert_eq!(state.admit(label, offer_at, en), SpeechAdmission::Claimed);
            assert_eq!(state.pending.as_ref().unwrap().expires_at, offer_at + MAX_HANDOFF_AGE);
            assert!(matches!(state.next_work(offer_at, en), Work::WaitUntil(until)
                if until == at + FOCUS_SETTLE));
        }

        let ready_at = start + Duration::from_millis(48) + FOCUS_SETTLE;
        // Identical repaint does not renew the quiet window or ticket.
        assert!(!state.configure_at(edits[2].1, en, ready_at - Duration::from_millis(1)));
        let job = ready(&mut state, ready_at, en);
        assert_eq!(job.text, "Public volume 85%");
        assert_eq!(job.settings, edits[2].1);
        state.finish_output(job.generation, en, Some(true));
        assert!(matches!(state.next_work(ready_at, en), Work::Idle));
    }

    #[test]
    fn w26a_scalar_settle_never_replays_after_private_cover_locale_or_mute() {
        let start = Instant::now();
        let en = i18n::Lang::English;
        let fr = i18n::Lang::French;
        for boundary in 0..4 {
            let mut state = Mailbox::default();
            state.configure_at(on(), en, start);
            accept_probe(&mut state, start, en);
            let changed = ReaderSettings { rate: 40, ..on() };
            state.configure_at(changed, en, start);
            accept_probe(&mut state, start, en);
            assert_eq!(state.admit("Old public label", start, en), SpeechAdmission::Claimed);
            assert!(matches!(state.next_work(start, en), Work::WaitUntil(_)));
            let now = start + Duration::from_millis(10);
            let lang = if boundary == 1 { fr } else { en };
            match boundary {
                0 => assert!(state.revoke_if_live()), // final ROOT cover/PIN
                1 => assert!(state.configure_at(changed, fr, now)),
                2 => assert!(state.configure_at(ReaderSettings { volume: 0, ..changed }, en, now)),
                _ => assert!(state.resume_boundary(ResumeBoundary::Suspend)),
            }
            assert!(state.pending.is_none());
            assert!(!matches!(state.next_work(now + FOCUS_SETTLE, lang), Work::Speech(_)));
            if boundary == 0 {
                let return_at = now + FOCUS_SETTLE;
                assert_eq!(state.admit("New retained public label", return_at, en), SpeechAdmission::Claimed);
                assert_eq!(ready(&mut state, return_at, en).text, "New retained public label");
            }
        }
    }

    #[test]
    fn m26d_reader_scalar_settle_survives_one_clipped_frame_without_renewal() {
        let start = Instant::now();
        let en = i18n::Lang::English;
        let mut state = Mailbox::default();
        state.configure_at(on(), en, start);
        accept_probe(&mut state, start, en);
        let edit_at = start + Duration::from_millis(10);
        let changed = ReaderSettings { rate: 41, ..on() };
        assert!(state.configure_at(changed, en, edit_at));
        accept_probe(&mut state, edit_at, en);
        let offer_at = edit_at + Duration::from_millis(3);
        assert_eq!(state.admit("Public rate 41%", offer_at, en), SpeechAdmission::Claimed);
        let ready_at = edit_at + FOCUS_SETTLE;
        let expires_at = offer_at + MAX_HANDOFF_AGE;
        assert!(state.cancel_clipped(offer_at + Duration::from_millis(4)));
        let recovered = offer_at + Duration::from_millis(10);
        assert_eq!(state.recover_clipped("Public rate 41% retained", recovered, en), SpeechAdmission::Claimed);
        assert!(matches!(state.next_work(recovered,en), Work::WaitUntil(until) if until == ready_at));
        assert_eq!(state.pending.as_ref().unwrap().expires_at, expires_at);
        let job = ready(&mut state, ready_at, en);
        assert_eq!(job.text, "Public rate 41% retained");
        assert_eq!(job.settings, changed);
        state.mark_handoff(job.generation);
        assert!(state.cancel_clipped(ready_at + Duration::from_millis(1)));
        assert_eq!(state.recover_clipped("No replay", ready_at + Duration::from_millis(2), en),
            SpeechAdmission::Unchanged);
        state.finish_drained(job.generation,en,None,true);
        assert!(state.pending.is_none());
    }

    #[test]
    fn w52_reader_latest_focus_preempts_active_output_and_coalesces_replacements() {
        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        let mut state = Mailbox::default();
        let mut output = FakeOutput::default();
        let page = focus::Scope { owner: 1, login: 2, visit: 3, layer: focus::Layer::Page };
        let menu = focus::Scope { layer: focus::Layer::Menu, ..page };
        let start = Instant::now();
        let en = i18n::Lang::English;
        state.configure(on(), en);
        accept_probe(&mut state, start, en);
        retained_focus(&ctx, &mut textures, &mut state, start, Some((page, "first", "Public first")));
        let old = ready(&mut state, start, en);
        assert!(output.handoff(&state, &old, en));

        for (ms, scope, id, text) in [
            (5, page, "intermediate", "Public intermediate"),
            (10, menu, "first-menu", "Public menu intermediate"),
            (15, menu, "last-menu", "Public menu current"),
        ] {
            retained_focus(&ctx, &mut textures, &mut state, start + Duration::from_millis(ms), Some((scope, id, text)));
            assert!(!state.can_output(old.generation, en));
        }
        let newest_ready = start + Duration::from_millis(15) + FOCUS_SETTLE;
        assert!(matches!(state.next_work(newest_ready, en), Work::Idle));
        state.finish_output(old.generation, en, Some(false)); // stopped/reaped
        assert!(!state.failed);
        assert!(matches!(
            state.next_work(newest_ready - Duration::from_millis(1), en),
            Work::WaitUntil(at) if at == newest_ready
        ));
        let latest = ready(&mut state, newest_ready, en);
        assert!(output.handoff(&state, &latest, en));
        state.finish_output(latest.generation, en, Some(true));
        assert!(matches!(state.next_work(newest_ready, en), Work::Idle));
        assert_eq!(output.0, [("Public first".to_owned(), en), ("Public menu current".to_owned(), en)]);
    }

    #[test]
    fn m27e_reader_rapid_focus_after_short_output_drain_coalesces_until_quiet() {
        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        let mut state = Mailbox::default();
        let mut sink = FakeOutput::default();
        let en = i18n::Lang::English;
        let page = focus::Scope { owner: 1, login: 2, visit: 3, layer: focus::Layer::Page };
        let start = Instant::now();
        let at = |ms| start + Duration::from_millis(ms);
        state.configure_at(on(), en, at(0));
        accept_probe(&mut state, at(0), en);

        let one = (page, "volume", "Public volume");
        retained_focus(&ctx, &mut textures, &mut state, at(0), Some(one));
        let first = ready(&mut state, at(0), en);
        assert!(sink.handoff(&state, &first, en));
        state.mark_handoff_at(first.generation, at(0));
        state.mark_handoff_at(first.generation, at(1)); // one actual handoff
        assert_eq!(state.recent_handoff, Some(at(0)));
        state.finish_drained(first.generation, en, Some(true), true);
        assert!(state.active.is_none() && state.pending.is_none());

        // A repaint does not renew the original timing or duplicate speech.
        retained_focus(&ctx, &mut textures, &mut state, at(10), Some(one));
        assert!(state.pending.is_none());
        retained_focus(&ctx, &mut textures, &mut state, at(20), Some((page, "rate", "Public rate")));
        assert!(matches!(state.next_work(at(20), en), Work::WaitUntil(until)
            if until == at(20) + FOCUS_SETTLE));
        retained_focus(&ctx, &mut textures, &mut state, at(40), Some((page, "pitch", "Public pitch")));
        assert!(matches!(state.next_work(at(114), en), Work::WaitUntil(until) if until == at(115)));
        let last = ready(&mut state, at(115), en);
        assert!(sink.handoff(&state, &last, en));
        assert_eq!(sink.0, [("Public volume".to_owned(), en), ("Public pitch".to_owned(), en)]);
    }

    #[test]
    fn m27e_reader_clears_rapid_focus_window_on_cover_disable_and_language_change() {
        let en = i18n::Lang::English;
        let fr = i18n::Lang::French;
        let start = Instant::now();
        let at = |ms| start + Duration::from_millis(ms);
        let page = focus::Scope { owner: 1, login: 2, visit: 3, layer: focus::Layer::Page };
        let new_owner = focus::Scope { owner: 4, login: 5, visit: 6, ..page };
        for boundary in 0..3 {
            let ctx = egui::Context::default();
            let mut textures = FrameTextures::default();
            let mut state = Mailbox::default();
            let mut sink = FakeOutput::default();
            state.configure_at(on(), en, at(0));
            accept_probe(&mut state, at(0), en);
            retained_focus(&ctx, &mut textures, &mut state, at(0), Some((page, "before", "Previous public row")));
            let first = ready(&mut state, at(0), en);
            state.mark_handoff_at(first.generation, at(0));
            state.finish_drained(first.generation, en, Some(true), true);
            retained_focus(&ctx, &mut textures, &mut state, at(10), Some((page, "pending", "Queued old row")));

            // No private input is offered: e.g. owner switched, Settings
            // closed or a password/keyboard layer acquired the surface.
            retained_focus(&ctx, &mut textures, &mut state, at(15), None);
            let lang = match boundary {
                1 => {
                    state.configure_at(ReaderSettings::default(), en, at(15));
                    assert_eq!(state.admit("Synthetic off-state row", at(15), en), SpeechAdmission::Unchanged);
                    state.configure_at(on(), en, at(16));
                    accept_probe(&mut state, at(16), en);
                    en
                }
                2 => {
                    state.configure_at(on(), fr, at(15));
                    accept_probe(&mut state, at(15), fr);
                    fr
                }
                _ => en,
            };
            assert!(state.pending.is_none() && state.recent_handoff.is_none());
            assert!(matches!(state.next_work(at(18), lang), Work::Idle));
            state.finish_output(first.generation, lang, Some(false));
            assert!(!state.failed);
            state.admit("Current public action", at(20), lang);
            let fresh = ready(&mut state, at(20), lang);
            assert!(sink.handoff(&state, &fresh, lang));
            assert_eq!(sink.0, [("Current public action".to_owned(), lang)]);
            // The next owner's genuine retained row is independently eligible.
            retained_focus(&ctx, &mut textures, &mut state, at(30), Some((new_owner, "same-name", "Public return")));
            assert_eq!(state.pending.as_ref().map(|job| job.text.as_str()), Some("Public return"));
        }
    }

    #[test]
    fn m27e_reader_idle_boundary_and_elapsed_quiet_window_do_not_delay_fresh_focus() {
        let en = i18n::Lang::English;
        let start = Instant::now();
        let page = focus::Scope { owner: 1, login: 2, visit: 3, layer: focus::Layer::Page };
        let next = focus::Scope { owner: 9, login: 10, visit: 11, ..page };
        for cover in [false, true] {
            let ctx = egui::Context::default();
            let mut textures = FrameTextures::default();
            let mut state = Mailbox::default();
            let mut sink = FakeOutput::default();
            state.configure_at(on(), en, start);
            accept_probe(&mut state, start, en);
            retained_focus(&ctx, &mut textures, &mut state, start, Some((page, "old", "Public old row")));
            let old = ready(&mut state, start, en);
            assert!(sink.handoff(&state, &old, en));
            state.mark_handoff_at(old.generation, start);
            state.finish_drained(old.generation, en, Some(true), true);
            assert!(state.active.is_none() && state.pending.is_none());

            let at = if cover {
                // The queue is empty, but a real owner loss must still clear the timing witness.
                retained_focus(&ctx, &mut textures, &mut state, start + Duration::from_millis(5), None);
                assert!(state.recent_handoff.is_none());
                start + Duration::from_millis(10)
            } else {
                // At the exact quiet-window boundary, no needless delay.
                start + FOCUS_SETTLE
            };
            state.mark_handoff_at(old.generation, at); // drained ticket cannot renew timing
            let scope = if cover { next } else { page };
            retained_focus(&ctx, &mut textures, &mut state, at, Some((scope, "fresh", "Public current row")));
            let fresh = ready(&mut state, at, en);
            assert!(sink.handoff(&state, &fresh, en));
            assert_eq!(sink.0, [("Public old row".to_owned(), en), ("Public current row".to_owned(), en)]);
        }
    }


    #[test]
    fn m42m_reader_fresh_owner_is_ready_as_soon_as_retired_child_drains() {
        let lang = i18n::Lang::English;
        let start = Instant::now();
        let at = |ms| start + Duration::from_millis(ms);
        for disabled in [false, true] {
            let mut state = Mailbox::default();
            let mut output = FakeOutput::default();
            state.configure_at(on(), lang, start);
            accept_probe(&mut state, start, lang);
            assert_eq!(state.admit("Public initial focus", start, lang), SpeechAdmission::Claimed);
            let old = ready(&mut state, start, lang);
            // The child was prepared but never received its label. Fast
            // scrolling queued a second label before the owner changed.
            assert_eq!(state.admit("Public scrolled focus", at(1), lang), SpeechAdmission::Claimed);
            assert!(state.revoke_if_live());
            if disabled {
                assert!(state.configure_at(ReaderSettings::default(), lang, at(2)));
                assert_eq!(state.admit("Public disabled focus", at(3), lang), SpeechAdmission::Unchanged);
                assert!(state.configure_at(on(), lang, at(4)));
            }
            assert!(state.pending.is_none());
            assert!(!state.can_handoff_at(&old, lang, at(5)));
            assert_eq!(state.admit("Public new owner", at(5), lang), SpeechAdmission::Claimed);
            assert!(matches!(state.next_work(at(5), lang), Work::Idle),
                "the retired child is still owned until a proven reap");
            state.finish_drained_at(old.generation, lang, OutputReceipt::NonZeroOrTimedOut, true, at(6));
            assert!(!state.failed && state.drained_retry_at.is_none(), "the old receipt is not current");
            if disabled { accept_probe(&mut state, at(6), lang); }
            let current = ready(&mut state, at(6), lang);
            assert_ne!(current.generation, old.generation);
            assert_eq!(current.expires_at, at(5) + MAX_HANDOFF_AGE);
            assert!(output.handoff(&state, &current, lang));
            state.finish_drained_at(current.generation, lang, OutputReceipt::Success, true, at(6));
            assert!(matches!(state.next_work(at(6) + FOCUS_SETTLE, lang), Work::Idle));
            assert_eq!(output.0, [("Public new owner".to_owned(), lang)]);
        }
    }

    #[test]
    fn m42m_retained_reader_menu_after_cover_never_replays_underlying_offer() {
        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        let mut state = Mailbox::default();
        let mut output = FakeOutput::default();
        let lang = i18n::Lang::English;
        let start = Instant::now();
        let at = |ms| start + Duration::from_millis(ms);
        let page = focus::Scope { owner: 1, login: 2, visit: 3, layer: focus::Layer::Page };
        let menu = focus::Scope { visit: 4, layer: focus::Layer::Menu, ..page };
        state.configure_at(on(), lang, start);
        accept_probe(&mut state, start, lang);
        retained_focus(&ctx, &mut textures, &mut state, start, Some((page, "one", "Public initial focus")));
        let first = ready(&mut state, start, lang);
        retained_focus(&ctx, &mut textures, &mut state, at(1), Some((page, "two", "Public next row")));
        retained_focus(&ctx, &mut textures, &mut state, at(2), None);
        retained_focus(&ctx, &mut textures, &mut state, at(3), Some((menu, "one", "Public menu row")));
        assert!(!state.can_handoff_at(&first, lang, at(3)));
        assert!(matches!(state.next_work(at(3), lang), Work::Idle));
        state.finish_drained_at(first.generation, lang, OutputReceipt::Interrupted, true, at(4));
        let current = ready(&mut state, at(4), lang);
        assert!(output.handoff(&state, &current, lang));
        state.finish_drained_at(current.generation, lang, OutputReceipt::Success, true, at(4));
        retained_focus(&ctx, &mut textures, &mut state, at(5), Some((menu, "one", "Public menu row")));
        assert!(matches!(state.next_work(at(5), lang), Work::Idle));
        assert_eq!(output.0, [("Public menu row".to_owned(), lang)]);
    }

    #[test]
    fn w52_reader_cover_locale_and_disable_fence_handoff_and_backend_receipts() {
        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        let mut state = Mailbox::default();
        let mut output = FakeOutput::default();
        let page = focus::Scope { owner: 1, login: 2, visit: 3, layer: focus::Layer::Page };
        let new_session = focus::Scope { owner: 4, login: 5, ..page };
        let start = Instant::now();
        let en = i18n::Lang::English;
        let fr = i18n::Lang::French;
        let es = i18n::Lang::Spanish;
        let manual = ReaderSettings { language: super::super::ReaderLanguage::Spanish, ..on() };
        state.configure(manual, en);
        accept_probe(&mut state, start, en);

        retained_focus(&ctx, &mut textures, &mut state, start, Some((page, "old", "Public prior session")));
        let preparing = ready(&mut state, start, en);
        retained_focus(&ctx, &mut textures, &mut state, start, Some((page, "pending", "Public queued")));
        retained_focus(&ctx, &mut textures, &mut state, start, None); // sensitive cover or owner left
        assert!(!output.handoff(&state, &preparing, en));
        state.finish_output(preparing.generation, en, Some(false));
        assert!(!state.failed);
        assert!(matches!(state.next_work(start + FOCUS_SETTLE, en), Work::Idle));

        retained_focus(&ctx, &mut textures, &mut state, start, Some((new_session, "anchor", "Public action")));
        let old_ui = ready(&mut state, start, en);
        assert_eq!(old_ui.language, es);
        // The interface switch may be seen before settings are republished,
        // even though the preferred voice is still Spanish.
        assert!(!output.handoff(&state, &old_ui, fr));
        assert!(state.offer_at("Public stale locale", start));
        state.finish_output(old_ui.generation, fr, Some(false));
        assert!(!state.failed);
        assert!(matches!(state.next_work(start + FOCUS_SETTLE, fr), Work::Idle));
        assert!(state.pending.is_none());

        state.configure(manual, fr);
        accept_probe(&mut state, start, fr);
        retained_focus(&ctx, &mut textures, &mut state, start, Some((new_session, "fresh", "Action publique")));
        let denied = ready(&mut state, start, fr);
        state.finish_output(denied.generation, fr, Some(false)); // fake permission error
        assert!(state.failed);
        retained_focus(&ctx, &mut textures, &mut state, start, Some((new_session, "allow", "Contrat public")));
        let fresh = ready(&mut state, start, fr);
        assert!(output.handoff(&state, &fresh, fr));
        state.finish_output(fresh.generation, fr, Some(true));
        assert!(!state.failed);
        retained_focus(&ctx, &mut textures, &mut state, start, Some((new_session, "last", "Dernier controle")));
        let disabled = ready(&mut state, start, fr);
        state.configure(ReaderSettings::default(), fr);
        assert!(!output.handoff(&state, &disabled, fr));
        state.finish_output(disabled.generation, fr, Some(true));
        assert!(matches!(state.next_work(start + FOCUS_SETTLE, fr), Work::Idle));
        assert_eq!(output.0, [("Contrat public".to_owned(), es)]);
    }

    #[test]
    fn w52_voice_feedback_admission_rejects_stale_revoke_muted_and_missing_backend() {
        use SpeechAdmission::{Claimed, Unchanged, WakeOnly};
        let en = i18n::Lang::English;
        let fr = i18n::Lang::French;
        let start = Instant::now();
        let mut state = Mailbox::default();
        state.configure(on(), en);
        accept_probe(&mut state, start, en);
        assert_eq!(state.admit("Public voice detail", start, en), Claimed);
        let old = ready(&mut state, start, en);
        assert_eq!(state.admit("Old language", start, fr), WakeOnly);
        assert!(!state.can_output(old.generation, fr));
        state.finish_output(old.generation, fr, Some(false));
        assert!(state.pending.is_none());

        state.configure(on(), fr);
        let probe = state.take_probe().unwrap();
        state.finish_probe_at(probe, false, start);
        assert_eq!(state.admit("Commande publique", start, fr), Unchanged);
        let retry = start + MISSING_BACKEND_REPROBE;
        assert_eq!(state.admit("Commande publique", retry, fr), Unchanged);
        assert_eq!(state.admit("Commande publique", retry, fr), Unchanged);
        assert!(state.pending.is_none()); // no delayed speech when a backend appears
        let Work::Probe(reprobe) = state.next_work(retry, fr) else { panic!("timed reprobe"); };
        state.finish_probe_at(reprobe, true, retry);
        assert_eq!(state.admit("Commande publique", retry, fr), Claimed);
        assert_eq!(state.admit("  ", retry, fr), WakeOnly);
        assert!(state.pending.is_none());
        state.configure(ReaderSettings { volume: 0, ..on() }, fr);
        assert_eq!(state.admit("Commande publique", retry, fr), Unchanged);
        state.configure(ReaderSettings::default(), fr);
        assert_eq!(state.admit("Commande publique", retry, fr), Unchanged);
    }

    #[test]
    fn w52_voice_feedback_retained_public_focus_wins_and_cover_falls_back_once() {
        use crate::bigpicture::nav_sound::{self, Cue, PlaybackPolicy};
        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        let mut state = Mailbox::default();
        let mut output = FakeOutput::default();
        let en = i18n::Lang::English;
        let fr = i18n::Lang::French;
        let start = Instant::now();
        let page = focus::Scope { owner: 1, login: 2, visit: 3, layer: focus::Layer::Page };
        let menu = focus::Scope { layer: focus::Layer::Menu, ..page };
        let qam = focus::Scope { layer: focus::Layer::Qam, ..page };
        let policy = PlaybackPolicy { ui_nav_sounds: true, do_not_disturb: false,
            system_muted: false, volume_percent: Some(60) };
        let draw = |textures: &mut FrameTextures, state: &mut Mailbox, at, lang, enabled, scope, id: &'static str, label: &'static str, cue| {
            let mut admission = (false, true);
            let mut out = ctx.run_ui(egui::RawInput { focused: true, ..Default::default() }, |ui| {
                let ctx = ui.ctx();
                nav_sound::begin_reader_feedback(ctx);
                focus::begin(ctx, enabled);
                focus::begin_layer(ctx, scope);
                {
                    let _nav = nav_sound::input_frame(ctx);
                    nav_sound::set_input_policy(ctx, policy);
                    admission = (nav_sound::play_input_cue(ctx, cue, true),
                        nav_sound::play_input_cue(ctx, cue, true));
                }
                let id = egui::Id::new(id);
                focus::offer_reader_label(ctx, id, true, label);
                focus::select_with_scope(ctx, scope, Some(id));
                let speech = match focus::end(ctx, true) {
                    focus::Effect::Speak(label) => state.admit(&label, at, lang) == SpeechAdmission::Claimed,
                    focus::Effect::Cancel => { state.revoke_if_live(); false }
                    focus::Effect::CancelClipped => { state.cancel_clipped(at); false }
                    focus::Effect::RecoverClipped(label) =>
                        state.recover_clipped(&label, at, lang) == SpeechAdmission::Claimed,
                    focus::Effect::None => false,
                };
                nav_sound::finish_reader_feedback(ctx, true, speech);
                nav_sound::finish_reader_feedback(ctx, true, speech);
            });
            textures.finish(&mut out);
            assert_eq!(admission, (true, false));
        };

        state.configure(on(), en);
        accept_probe(&mut state, start, en);
        let (_, cues) = nav_sound::record_test_cues(|| {
            draw(&mut textures, &mut state, start, en, true, Some(page), "voice", "Public microphone", Cue::Confirm);
            let first = ready(&mut state, start, en);
            assert!(output.handoff(&state, &first, en));
            draw(&mut textures, &mut state, start + Duration::from_millis(2), en, true,
                Some(page), "voice", "Public microphone muted", Cue::Confirm);
            assert!(!state.can_output(first.generation, en));
            for (ms, scope) in [(5, menu), (10, qam)] {
                draw(&mut textures, &mut state, start + Duration::from_millis(ms), en, true,
                    Some(scope), "other", "Public output", Cue::FocusMove);
            }
            assert!(!state.can_output(first.generation, en));
            // A modal/PIN/private-notice fixture offers no admitted public row.
            // It must not speak, leak previous pending text, or duplicate Back.
            draw(&mut textures, &mut state, start + Duration::from_millis(15), en, true,
                None, "covered", "Synthetic inadmissible fixture", Cue::Back);
            state.finish_output(first.generation, en, Some(false));
            assert!(matches!(state.next_work(start + FOCUS_SETTLE, en), Work::Idle));
            state.configure(on(), fr);
            accept_probe(&mut state, start + FOCUS_SETTLE, fr);
            draw(&mut textures, &mut state, start + FOCUS_SETTLE, fr, true,
                Some(page), "voice", "Microphone muet", Cue::Confirm);
            let fresh = ready(&mut state, start + FOCUS_SETTLE, fr);
            assert!(output.handoff(&state, &fresh, fr));
            state.finish_output(fresh.generation, fr, Some(true));
            state.configure(ReaderSettings::default(), fr);
            draw(&mut textures, &mut state, start + FOCUS_SETTLE, fr, false,
                Some(page), "voice", "Microphone muet", Cue::Confirm);
            assert!(state.pending.is_none());
        });
        assert_eq!(cues, [Cue::Back, Cue::Confirm]);
        assert_eq!(output.0, [("Public microphone".to_owned(), en), ("Microphone muet".to_owned(), fr)]);
    }

    #[test]
    fn w53_m43c_explicit_reader_voice_survives_missing_and_duplicate_backends() {
        use super::super::{AccessibilityConfig, ReaderLanguage};

        let raw = r#"{"screen_reader_settings":{"enabled":true,"language":"zh-CN","volume":63}}"#;
        let persisted = AccessibilityConfig::from_json(raw).unwrap();
        let manual = persisted.reader_settings();
        assert_eq!(manual.language, ReaderLanguage::SimplifiedChinese);

        let start = Instant::now();
        let mut state = Mailbox::default();
        assert!(state.configure_at(manual, i18n::Lang::English, start));
        let old_probe = state.take_probe().unwrap();
        assert!(state.offer_at("Public control", start));
        state.finish_probe_at(old_probe, fixed_available(|_| CandidateEvidence::Ineligible), start);
        assert!(state.failed && state.pending.is_none());
        assert_eq!(state.settings, manual);

        // A fresh locale publication changes public label ownership, not
        // the selected voice. An old missing receipt cannot poison it.
        let now = start + Duration::from_millis(10);
        let locale = i18n::Lang::French;
        assert!(state.configure_at(manual, locale, now));
        let current_probe = state.take_probe().unwrap();
        state.finish_probe_at(old_probe, false, now);
        assert!(!state.failed);
        state.finish_probe_at(current_probe, false, now);
        assert!(!state.offer_at("Public control", now));
        let retry = now + MISSING_BACKEND_REPROBE;
        let Work::Probe(revision) = state.next_work(retry, locale) else {
            panic!("independent backend recovery probe was not scheduled");
        };
        state.finish_probe_at(revision, fixed_available(|_| CandidateEvidence::Eligible), retry);
        assert!(!state.failed);
        assert!(matches!(state.next_work(retry, locale), Work::Idle));
        assert_eq!(state.settings, manual);

        // Reopen the exact actual stored configuration after the unavailable
        // interval. Both providers may report available, but never both speak.
        let saved = persisted.to_json_pretty().unwrap();
        let mut reopened = AccessibilityConfig::from_json(&saved).unwrap();
        assert_eq!(reopened.reader_settings(), manual);
        for (primary, expected_path, expected_voice) in [
            (true, "/usr/bin/espeak-ng", "cmn"),
            (false, "/usr/bin/espeak", "zh"),
        ] {
            let mut reopened_state = Mailbox::default();
            assert!(reopened_state.configure_at(reopened.reader_settings(), locale, retry));
            let probe = reopened_state.take_probe().unwrap();
            let evidence = |path| {
                if primary || path == "/usr/bin/espeak" { CandidateEvidence::Eligible }
                else { CandidateEvidence::Ineligible }
            };
            reopened_state.finish_probe_at(probe, fixed_available(evidence), retry);
            assert!(reopened_state.offer_at("Fresh public control", retry));
            let Work::Speech(job) = reopened_state.next_work(retry, locale) else {
                panic!("fresh, current public focus did not get a speech ticket");
            };
            assert_eq!(job.language, i18n::Lang::SimplifiedChinese);
            let mut attempted = vec![];
            let chosen = launch_fixed(&job, evidence,
                || reopened_state.can_handoff_at(&job, locale, retry),
                |path, params| { attempted.push((path, params.voice)); Ok(()) }).unwrap();
            assert_eq!(chosen, Some(()));
            assert_eq!(attempted, [(expected_path, expected_voice)]);
            reopened_state.finish_drained_at(job.generation, locale, OutputReceipt::Success, true, retry);
            assert!(!reopened_state.failed);
        }

        // Auto follows the freshly admitted interface language only after a
        // real choice; neither provider observation wrote that preference.
        reopened.set_reader_settings(ReaderSettings { language: ReaderLanguage::Auto, ..manual });
        let auto = AccessibilityConfig::from_json(&reopened.to_json_pretty().unwrap())
            .unwrap().reader_settings();
        let mut auto_state = Mailbox::default();
        assert!(auto_state.configure_at(auto, locale, retry));
        let probe = auto_state.take_probe().unwrap();
        auto_state.finish_probe_at(probe, true, retry);
        assert!(auto_state.offer_at("Fresh public control", retry));
        let Work::Speech(job) = auto_state.next_work(retry, locale) else {
            panic!("Auto failed to admit current public focus");
        };
        assert_eq!(job.language, locale);
        assert_eq!(speech_params(job.settings, job.language, false).voice, "fr");
    }

    #[test]
    fn w50_reader_parameters_are_bounded_literal_voices_not_option_text() {
        assert_eq!(speech_params(on(), i18n::Lang::English, false), SpeechParams {
            amplitude: 100, speed: 170, pitch: 50, voice: "en"
        });
        let high = ReaderSettings { enabled: true, volume: 255, rate: 255, pitch: 255, ..on() };
        assert_eq!(speech_params(high, i18n::Lang::SimplifiedChinese, false), SpeechParams {
            amplitude: 100, speed: 260, pitch: 99, voice: "cmn"
        });
        assert_eq!(speech_params(high, i18n::Lang::SimplifiedChinese, true).voice, "zh");
        let low = ReaderSettings { enabled: true, volume: 0, rate: 0, pitch: 0, ..on() };
        assert_eq!(speech_params(low, i18n::Lang::Russian, false), SpeechParams {
            amplitude: 0, speed: 80, pitch: 0, voice: "ru"
        });
        assert_eq!(speech_params(on(), i18n::Lang::French, false).voice, "fr");
        assert_eq!(speech_params(on(), i18n::Lang::Spanish, false).voice, "es");
    }
}
