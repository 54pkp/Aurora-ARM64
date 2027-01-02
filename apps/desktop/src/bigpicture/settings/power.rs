//! Sleep policy, activity keep-awake and charging settings.
use super::*;
use super::super::system::power as native_power;

use super::super::system::power::IdlePowerSource;

const BATTERY_ROW: &str = "power-show-battery-percentage";
const ACTIVITY_ROW: &str = "power-inhibit-activity";
const CHARGE_ENABLE_ROW: &str = "power-charge-limit-enable";
const CHARGE_RECOVERY_ROW: &str = "power-charge-limit-retry";

pub(super) fn ordinary_power_key(row: Id) -> Option<&'static str> {
    [BATTERY_ROW, ACTIVITY_ROW, CHARGE_ENABLE_ROW, CHARGE_RECOVERY_ROW].into_iter()
        .find(|key| Id::unique(("bp-set-row", POWER, *key)) == row)
}

pub(super) fn ordinary_power_readout(key: &str) -> bool {
    matches!(key, BATTERY_ROW | CHARGE_ENABLE_ROW)
}

// Keep the exact already-read values; in particular the battery snapshot is
// opaque and its PartialEq includes the publication stamp, not just On/Off.
#[derive(Clone, PartialEq)]
enum OrdinaryPowerValue {
    Battery(native_power::BatteryPercentageSnapshot),
    Activity(u64, PowerSleepPolicy),
    Charge {
        revision: u64,
        policy: armada_power::ChargeLimitPolicy,
        capability: armada_power::ChargeCapability,
        probe: (u64, Instant, Instant),
        mode: ChargeEditMode,
    },
}

#[derive(Clone)]
struct OrdinaryPowerSample {
    read: Option<(ChargeScope, u64, u64, OrdinaryPowerValue)>,
    generation: u64,
    frame: u64,
    pass: u64,
}

fn publish_ordinary_power_sample(ctx: &egui::Context, key: &str, scope: ChargeScope,
    io: &PowerPreferenceIo, value: Option<OrdinaryPowerValue>) {
    let id = Id::new(("power-ordinary-sample", ctx.viewport_id(), key));
    let frame = ctx.cumulative_frame_nr();
    let pass = ctx.cumulative_pass_nr();
    // next_id also covers an operation which began and ended between paints.
    let read = value.map(|value| (scope, io.view, io.next_id, value));
    ctx.data_mut(|d| {
        let old = d.get_temp::<OrdinaryPowerSample>(id);
        let generation = old.as_ref().map_or(1, |old| old.generation.wrapping_add(u64::from(
            old.read != read || frame.wrapping_sub(old.frame) > 1)));
        d.insert_temp(id, OrdinaryPowerSample { read, generation, frame, pass });
    });
}

// Only the pass which built these actual rows may lend its receipt to their
// painter. Neither a stale closure nor a cached row is evidence of a new edit.
pub(super) fn ordinary_power_sample(ctx: &egui::Context, key: &str) -> Option<Id> {
    let id = Id::new(("power-ordinary-sample", ctx.viewport_id(), key));
    let pass = ctx.cumulative_pass_nr();
    ctx.data(|d| d.get_temp::<OrdinaryPowerSample>(id))
        .filter(|stamp| stamp.pass == pass && stamp.read.is_some())
        .map(|stamp| id.with(stamp.generation))
}

const CHARGE_LIMIT_FILENAME: &str = "charge_limit.json";
pub(super) const CHARGE_THRESHOLD_ROW_KEY: &str = "power-charge-limit-pct";
const CHARGE_LIMIT_STEPS_PCT: [u8; 9] = [60, 65, 70, 75, 80, 85, 90, 95, 100];

// Compatibility for the preset-choice API; the Settings threshold is an
// absolute range and does not use these presets or their activation gesture.
pub(crate) fn step_charge_limit_pct(current: u8, delta: i32) -> u8 {
    step_power_preset(
        &CHARGE_LIMIT_STEPS_PCT,
        armada_power::clamp_charge_limit_pct(current),
        delta,
    )
}

// Persisted policy values need not be on a UI tick. Find the next tick
// in the requested direction rather than rounding first and skipping it.
fn step_power_preset<T: Copy + Ord>(presets: &[T], current: T, delta: i32) -> T {
    if delta < 0 {
        presets.iter().rev().copied().find(|&value| value < current)
    } else if delta > 0 {
        presets
            .iter()
            .copied()
            .find(|&value| value > current)
            .or_else(|| {
                // The compact choice passes 2 for the existing A/Enter cycle.
                if delta > 1 { presets.first().copied() } else { None }
            })
    } else {
        None
    }
    .unwrap_or(current)
}

#[cfg(test)]
const SLEEP_SAVE_ERROR: &str = "aurora_power_sleep_save_error";
const CHARGE_SAVE_ERROR: &str = "aurora_power_charge_save_error";
static CHARGE_REQUEST:std::sync::atomic::AtomicU64=std::sync::atomic::AtomicU64::new(0);
static CHARGE_PREF_SERIAL:std::sync::Mutex<()>=std::sync::Mutex::new(());

const CHARGE_CAP_TTL:Duration=Duration::from_secs(15);
#[cfg(any(test, target_os = "linux"))]
const CHARGE_UNAVAILABLE_RETRY: Duration = Duration::from_secs(3);
const PREFERENCE_READBACK_PERIOD: Duration = Duration::from_secs(3);

#[derive(Clone, Copy)]
struct PowerPreferenceReadback {
    visit: u64,
    wake: u64,
    sampled: Instant,
    charge_revision: u64,
    sleep_revision: u64,
    charge: Option<armada_power::ChargeLimitPolicy>,
    sleep: Option<PowerSleepPolicy>,
}

impl PowerPreferenceReadback {
    // Do not invalidate an open selector on an unchanged refresh, but never
    // reuse a displayed preference generation after a known change or loss.
    fn revise_from(&mut self, previous: Option<Self>) {
        let same_scope = previous.filter(|old| old.visit == self.visit && old.wake == self.wake);
        self.charge_revision = previous.map_or(1, |old| {
            old.charge_revision.wrapping_add(u64::from(same_scope.is_none_or(|old| old.charge != self.charge)))
        });
        self.sleep_revision = previous.map_or(1, |old| {
            old.sleep_revision.wrapping_add(u64::from(same_scope.is_none_or(|old| old.sleep != self.sleep)))
        });
    }

    fn same_sleep(self, expected: Self) -> bool {
        self.visit == expected.visit && self.wake == expected.wake
            && self.sleep_revision == expected.sleep_revision && self.sleep == expected.sleep
    }

    fn same_charge(self, expected: Self) -> bool {
        self.visit == expected.visit && self.wake == expected.wake
            && self.charge_revision == expected.charge_revision && self.charge == expected.charge
    }
}

fn preference_key() -> Id { Id::unique("w37-power-preference-readback") }

fn preference_readback(ctx: &egui::Context) -> Option<PowerPreferenceReadback> {
    ctx.data(|d| d.get_temp::<PowerPreferenceReadback>(preference_key()))
}

// Missing is a known factory default; unreadable/corrupt is not a confirmed
// preference. Neither an old UI cache nor a failed read can authorize a write.
fn observed_preference<T: Default>(read: std::io::Result<Option<T>>) -> Option<T> {
    read.ok().map(Option::unwrap_or_default)
}

const POWER_PREFERENCE_LEASE: Duration = Duration::from_secs(6);

#[derive(Clone)]
enum PowerPreferenceWork {
    Read,
    Battery { before: native_power::BatteryPercentageSnapshot },
    Sleep { before: PowerSleepPolicy, after: PowerSleepPolicy },
    Charge { before: armada_power::ChargeLimitPolicy, after: armada_power::ChargeLimitPolicy,
        scope: ChargeScope, apply: Option<ChargePreferenceApply> },
}

#[derive(Clone)]
struct ChargePreferenceApply {
    scope: ChargeScope,
    before: armada_power::ChargeCapability,
    policy: armada_power::ChargeLimitPolicy,
    hardware_epoch: u64,
}

#[derive(Clone)]
struct SavedChargeApply {
    ticket: PowerPreferenceTicket,
    apply: ChargePreferenceApply,
    saved: PowerPreferenceReadback,
    probe_started: Option<Instant>,
}

impl PowerPreferenceWork {
    fn is_edit(&self) -> bool { !matches!(self, Self::Read) }
}

#[derive(Clone)]
struct PowerPreferenceTicket {
    id: u64,
    view: u64,
    requested: Instant,
    work: PowerPreferenceWork,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PowerPreferenceFailure {
    Battery,
    Sleep(std::io::ErrorKind),
}

#[derive(Clone)]
enum PowerPreferenceResult {
    Read {
        charge: Option<armada_power::ChargeLimitPolicy>,
        sleep: Option<PowerSleepPolicy>,
        battery_known: bool,
    },
    Battery(bool),
    Sleep { observed: Option<PowerSleepPolicy>, error: Option<std::io::ErrorKind> },
    Charge { observed: Option<armada_power::ChargeLimitPolicy>, saved: bool },
    Unconfirmed,
}

#[derive(Clone, Default)]
struct PowerPreferenceIo {
    boundary: Option<ChargeScope>,
    view: u64,
    frame: Option<u64>,
    next_id: u64,
    pending: Option<PowerPreferenceTicket>,
    inbox: Option<PowerPreferenceResult>,
    last_read: Option<Instant>,
    sleep_read_finished_frame: Option<u64>,
    failure: Option<PowerPreferenceFailure>,
    charge_confirmed_at: Option<Instant>,
    sleep_readback_at: Option<Instant>,
    charge_authority: u64,
    charge_follow: Option<SavedChargeApply>,
    charge_follow_retired: Option<(ChargeScope, PowerPreferenceReadback)>,
}

impl PowerPreferenceIo {
    fn present(&mut self, boundary: Option<ChargeScope>, frame: u64) -> bool {
        let changed = self.boundary != boundary
            || self.frame.is_none_or(|previous| frame.saturating_sub(previous) > 1);
        if changed {
            self.view = self.view.wrapping_add(1);
            self.boundary = boundary;
            self.last_read = None;
            self.failure = None;
            self.charge_confirmed_at = None;
            self.sleep_readback_at = None;
            self.cancel_charge_follow();
        }
        self.frame = Some(frame);
        changed
    }

    fn cancel_charge_follow(&mut self) {
        self.charge_authority = self.charge_authority.wrapping_add(1);
        self.charge_follow = None;
        self.charge_follow_retired = None;
        // A covered visit can still receive the save result, but it must
        // not regain permission to apply after the overlay is dismissed.
        if let Some(PowerPreferenceTicket { work: PowerPreferenceWork::Charge { apply, .. }, .. }) = &mut self.pending {
            *apply = None;
        }
    }

    fn start(&mut self, work: PowerPreferenceWork, now: Instant) -> Option<PowerPreferenceTicket> {
        self.boundary?;
        if self.pending.is_some() { return None; }
        if !work.is_edit() {
            if self.last_read.is_some_and(|at| now.saturating_duration_since(at) < PREFERENCE_READBACK_PERIOD) {
                return None;
            }
            self.last_read = Some(now);
        }
        if matches!(&work, PowerPreferenceWork::Charge { .. }) {
            if self.charge_follow.is_some() { return None; }
            self.charge_follow_retired = None;
        }
        self.next_id = self.next_id.wrapping_add(1);
        let ticket = PowerPreferenceTicket { id: self.next_id, view: self.view, requested: now, work };
        self.pending = Some(ticket.clone());
        Some(ticket)
    }

    // The visible percentage remains the last accepted preference until the local
    // save returns. Only this exact visit/source may show the new requested target.
    fn saving_charge(&self, scope: ChargeScope, saved: PowerPreferenceReadback,
        now: Instant, frame: u64) -> Option<armada_power::ChargeLimitPolicy> {
        let ticket = self.pending.as_ref()?;
        let PowerPreferenceWork::Charge { before, after, scope: origin, .. } = &ticket.work else { return None; };
        (self.accepts(ticket, now, frame) && scope == *origin && saved.charge == Some(*before))
            .then_some(*after)
    }

    #[cfg(any(test, target_os = "linux"))]
    fn charge_contact_epoch(&self, scope: ChargeScope, frame: u64) -> Option<(u64, u64, u64)> {
        (self.boundary == Some(scope.boundary()) && self.view_live(self.view, frame)
            && self.pending.is_none() && self.charge_follow.is_none())
            .then_some((self.view, self.next_id, self.charge_authority))
    }

    // A save (including the read after a failed save) samples only sleep policy.
    // It cannot extend the shared passive read lease for other preferences.
    fn sleep_readback_live(&self, sampled: Instant, now: Instant) -> bool {
        now.saturating_duration_since(self.sleep_readback_at.unwrap_or(sampled)) < POWER_PREFERENCE_LEASE
    }

    fn idle_review_browse_only(&self, now: Instant, frame: u64) -> bool {
        // Input is captured before the page consumes the mailbox. A receipt
        // cannot authorize the confirmation batch that arrived alongside it.
        self.sleep_read_finished_frame == Some(frame)
            || self.pending.as_ref().is_some_and(|ticket|
                matches!(&ticket.work, PowerPreferenceWork::Read) && self.accepts(ticket, now, frame))
    }

    fn accepts(&self, ticket: &PowerPreferenceTicket, now: Instant, frame: u64) -> bool {
        self.view_live(ticket.view, frame)
            && now.checked_duration_since(ticket.requested).is_some_and(|age| age < POWER_PREFERENCE_LEASE)
    }

    fn view_live(&self, view: u64, frame: u64) -> bool {
        self.boundary.is_some() && self.view == view
            && self.frame.is_some_and(|previous| frame.saturating_sub(previous) <= 1)
    }

    fn charge_view_live(&self, view: u64, authority: u64, frame: u64) -> bool {
        self.charge_authority == authority && self.view_live(view, frame)
    }

    fn complete(&mut self, id: u64, result: PowerPreferenceResult) -> bool {
        if self.pending.as_ref().is_none_or(|ticket| ticket.id != id) || self.inbox.is_some() { return false; }
        self.inbox = Some(result);
        true
    }

    fn take(&mut self, now: Instant, frame: u64) -> Option<(PowerPreferenceTicket, PowerPreferenceResult)> {
        let result = self.inbox.take()?;
        let ticket = self.pending.take()?;
        if !self.accepts(&ticket, now, frame) {
            // The operation really ended; schedule only a passive read. No
            // old failure, edit, or hardware action carries into this visit.
            self.last_read = None;
            return None;
        }
        Some((ticket, result))
    }
}

fn power_io_key() -> Id { Id::unique("w53-power-preference-worker") }

fn preference_io_current(ctx: &egui::Context, gate: &ChargeGate, ticket: &PowerPreferenceTicket) -> bool {
    gate.current() && super::super::handoff::focused(ctx)
        && ctx.data(|d| d.get_temp::<PowerPreferenceIo>(power_io_key())).is_some_and(|io| {
            io.pending.as_ref().is_some_and(|pending| pending.id == ticket.id)
                && io.accepts(ticket, Instant::now(), ctx.cumulative_frame_nr())
        })
}

#[cfg(not(test))]
fn perform_power_preference(ctx: &egui::Context, gate: &ChargeGate, ticket: &PowerPreferenceTicket) -> PowerPreferenceResult {
    let current = || preference_io_current(ctx, gate, ticket);
    if !current() { return PowerPreferenceResult::Unconfirmed; }
    match &ticket.work {
        PowerPreferenceWork::Read => {
            let dir = client::store::config_dir();
            PowerPreferenceResult::Read {
                charge: observed_preference(read_charge_pref(&dir.join(CHARGE_LIMIT_FILENAME))),
                sleep: observed_preference(read_sleep_pref(&dir.join(display_ergonomics::POWER_SLEEP_POLICY_FILENAME))),
                battery_known: native_power::refresh_battery_percentage(),
            }
        }
        PowerPreferenceWork::Battery { before } =>
            PowerPreferenceResult::Battery(native_power::edit_battery_percentage(*before, current)),
        PowerPreferenceWork::Sleep { before, after } => {
            let path = PowerSleepPolicy::default_path();
            let saved = display_ergonomics::persist_preference_fields_checked(
                &path, before, after, PowerSleepPolicy::default(), current,
            );
            let error = saved.as_ref().err().map(std::io::Error::kind);
            let observed = match saved {
                Ok(actual) => Some(actual.sanitized()),
                Err(_) => observed_preference(read_sleep_pref(&path)),
            };
            PowerPreferenceResult::Sleep { observed, error }
        }
        PowerPreferenceWork::Charge { before, after, .. } => {
            let saved = save_charge_limit_policy_to_disk(*before, *after, || current() && gate.live(ctx)).is_ok();
            let observed = if saved { Some(*after) } else {
                observed_preference(read_charge_pref(&client::store::config_dir().join(CHARGE_LIMIT_FILENAME)))
            };
            PowerPreferenceResult::Charge { observed, saved }
        }
    }
}

fn launch_power_preference(f: &Frame, ctx: &egui::Context, gate: ChargeGate, ticket: PowerPreferenceTicket) {
    #[cfg(not(test))]
    {
        let ctx = ctx.clone();
        f.app._rt.spawn_blocking(move || {
            let terminal = std::panic::catch_unwind(std::panic::AssertUnwindSafe(||
                perform_power_preference(&ctx, &gate, &ticket)
            )).unwrap_or(PowerPreferenceResult::Unconfirmed);
            complete_power_preference(&ctx, ticket.id, terminal);
        });
    }
    #[cfg(test)]
    {
        let _ = (f, gate);
        // Tests inject results through the same mailbox without reading any
        // real profile. Polling frames still behave as a nonblocking client.
        let _ = (ctx, ticket);
    }
}

fn complete_power_preference(ctx: &egui::Context, id: u64, terminal: PowerPreferenceResult) {
    let changed = ctx.data_mut(|d| {
        let Some(mut io) = d.get_temp::<PowerPreferenceIo>(power_io_key()) else { return false; };
        if !io.complete(id, terminal) { return false; }
        d.insert_temp(power_io_key(), io);
        true
    });
    if changed { ctx.request_repaint(); }
}

fn retire_unconfirmed_power_preference(
    work: &PowerPreferenceWork, scope: ChargeScope, observed: &mut PowerPreferenceReadback,
    previous: PowerPreferenceReadback, io: &mut PowerPreferenceIo, d: &mut egui::util::IdTypeMap,
) {
    // A worker may have committed immediately before panicking or losing its
    // authorization. Without its observed result, the previous value is not
    // a fresh confirmation of either an edit or its rejection.
    match work {
        PowerPreferenceWork::Read => {
            observed.sleep = None;
            io.sleep_readback_at = None;
            observed.charge = None;
            io.charge_confirmed_at = None;
            io.cancel_charge_follow();
            let failure_key = Id::unique(CHARGE_SAVE_ERROR);
            if d.get_temp::<ChargeSaveFailure>(failure_key).is_some_and(|failure|
                failure.scope == scope && failure.readback.same_charge(previous))
            {
                d.remove::<ChargeSaveFailure>(failure_key);
            }
            // Keep the guard for any hardware work still in flight.
            // The independent probe remains valid until its own lease ends.
            if d.get_temp::<ChargeJournal>(journal_key()).is_some_and(|j|
                j.scope == scope && j.saved.same_charge(previous) && j.result.is_some())
            {
                d.remove::<ChargeJournal>(journal_key());
            }
        }
        PowerPreferenceWork::Sleep { .. } => {
            observed.sleep = None;
            io.sleep_readback_at = None;
        }
        PowerPreferenceWork::Charge { scope: origin, .. } => {
            observed.charge = None;
            io.charge_confirmed_at = None;
            io.cancel_charge_follow();
            let failure_key = Id::unique(CHARGE_SAVE_ERROR);
            d.remove::<ChargeSaveFailure>(failure_key);
            // A new input retires an old completed request, not a live worker.
            if d.get_temp::<ChargeJournal>(journal_key()).is_some_and(|j|
                j.scope == *origin && j.saved.same_charge(previous) && j.result.is_some())
            {
                d.remove::<ChargeJournal>(journal_key());
            }
            observed.revise_from(Some(previous));
            if *origin == scope {
                d.insert_temp(failure_key, ChargeSaveFailure { scope, readback: *observed });
            }
        }
        PowerPreferenceWork::Battery { .. } => {}
    }
    io.failure = match work {
        PowerPreferenceWork::Battery { .. } => Some(PowerPreferenceFailure::Battery),
        PowerPreferenceWork::Sleep { .. } => Some(PowerPreferenceFailure::Sleep(std::io::ErrorKind::Other)),
        _ => None,
    };
}


fn observe_power_preferences(
    bp: &mut BigPicture, f: &Frame, ctx: &egui::Context, gate: &ChargeGate, now: Instant,
) -> (PowerPreferenceReadback, PowerPreferenceIo) {
    let visit = bp.page_focus_epoch;
    let wake = gate.scope.wake;
    let empty = PowerPreferenceReadback { visit, wake, sampled: now, charge_revision: 0, sleep_revision: 0,
        charge: None, sleep: None };
    if !charge_settings_active(f, ctx) {
        return (PowerPreferenceReadback { charge: Some(Default::default()), sleep: Some(Default::default()), ..empty },
            PowerPreferenceIo::default());
    }
    let frame = ctx.cumulative_frame_nr();
    let boundary = (!f.app.exiting && bp.page() == Page::Settings && bp.settings.section == super::POWER
        && super::super::handoff::focused(ctx) && gate.current())
        .then_some(gate.scope.boundary());
    let uncovered = charge_edit_uncovered(bp, f, ctx);
    let (snapshot, io, request) = ctx.data_mut(|d| {
        let mut io = d.get_temp::<PowerPreferenceIo>(power_io_key()).unwrap_or_default();
        let changed = io.present(boundary, frame);
        if !uncovered { io.cancel_charge_follow(); }
        let old = d.get_temp::<PowerPreferenceReadback>(preference_key());
        let mut observed = old.unwrap_or(empty);
        let expired = now.saturating_duration_since(observed.sampled) >= POWER_PREFERENCE_LEASE;
        let sleep_expired = !io.sleep_readback_live(observed.sampled, now);
        if changed || expired || sleep_expired {
            let previous = observed;
            if changed || expired {
                if matches!(io.failure, Some(PowerPreferenceFailure::Battery)) { io.failure = None; }
                if io.charge_confirmed_at.is_none_or(|at| now.saturating_duration_since(at) >= POWER_PREFERENCE_LEASE) {
                    observed.charge = None;
                }
                d.remove::<ChargeSaveFailure>(Id::unique(CHARGE_SAVE_ERROR));
            }
            if changed || sleep_expired {
                if matches!(io.failure, Some(PowerPreferenceFailure::Sleep(_))) { io.failure = None; }
                observed.sleep = None;
            }
            observed.visit = visit;
            observed.wake = wake;
            observed.revise_from(Some(previous));
        }
        if let Some((ticket, result)) = io.take(now, frame) {
            if matches!(&ticket.work, PowerPreferenceWork::Read) {
                io.sleep_read_finished_frame = Some(frame);
            }
            let previous = observed;
            let mut refreshed = false;
            match result {
                PowerPreferenceResult::Read { charge, sleep, battery_known } => {
                    observed.charge = charge;
                    observed.sleep = sleep;
                    io.sleep_readback_at = None;
                    io.charge_confirmed_at = None;
                    refreshed = true;
                    if matches!(io.failure, Some(PowerPreferenceFailure::Battery)) && battery_known
                        || matches!(io.failure, Some(PowerPreferenceFailure::Sleep(_))) && sleep.is_some()
                    { io.failure = None; }
                    if charge.is_some() { d.remove::<ChargeSaveFailure>(Id::unique(CHARGE_SAVE_ERROR)); }
                }
                PowerPreferenceResult::Battery(saved) => {
                    io.failure = (!saved).then_some(PowerPreferenceFailure::Battery);
                }
                PowerPreferenceResult::Sleep { observed: actual, error } => {
                    observed.sleep = actual;
                    io.sleep_readback_at = Some(ticket.requested);
                    io.failure = error.map(PowerPreferenceFailure::Sleep);
                    if error.is_none() { bump_sleep_preference_revision(d); }
                }
                PowerPreferenceResult::Charge { observed: actual, saved } => {
                    let PowerPreferenceWork::Charge { apply: candidate, scope, .. } = &ticket.work else {
                        unreachable!("charge receipt without its local preference ticket")
                    };
                    d.remove::<ChargeSaveFailure>(Id::unique(CHARGE_SAVE_ERROR));
                    if *scope != gate.scope {
                        // A source switch during I/O leaves its completion
                        // advisory only. The next pass requests passive evidence.
                        observed.charge = None;
                    } else {
                        observed.charge = actual;
                        io.charge_confirmed_at = (saved && actual.is_some()).then_some(now);
                        // A failed setting must not resurrect a prior hardware transaction.
                        d.remove::<ChargeJournal>(journal_key());
                        observed.revise_from(Some(previous));
                        if saved {
                            if let Some(apply) = candidate.clone().filter(|apply| actual == Some(apply.policy)) {
                                io.charge_follow = Some(SavedChargeApply {
                                    ticket: ticket.clone(), apply, saved: observed, probe_started: None,
                                });
                            }
                        } else {
                            d.insert_temp(Id::unique(CHARGE_SAVE_ERROR), ChargeSaveFailure { scope: *scope, readback: observed });
                        }
                    }
                }
                PowerPreferenceResult::Unconfirmed => {
                    retire_unconfirmed_power_preference(&ticket.work, gate.scope, &mut observed,
                        previous, &mut io, d);
                },
            }
            if refreshed { observed.sampled = ticket.requested; }
            observed.revise_from(Some(previous));
            if ticket.work.is_edit() {
                // Do not make unrelated preference evidence younger. Keep
                // a scoped failure visible for one ordinary refresh cycle.
                io.last_read = Some(now);
            }
        }
        let request = if boundary.is_some() {
            io.start(PowerPreferenceWork::Read, now)
        } else { None };
        d.insert_temp(preference_key(), observed);
        d.insert_temp(power_io_key(), io.clone());
        (observed, io, request)
    });
    if let Some(ticket) = request { launch_power_preference(f, ctx, gate.clone(), ticket); }
    if let Some(saved) = snapshot.charge { bp.settings.charge_limit_policy = saved; }
    if let Some(saved) = snapshot.sleep { bp.settings.power_sleep_policy = saved; }
    bp.settings.charge_limit_loaded = snapshot.charge.is_some();
    bp.settings.power_sleep_loaded = snapshot.sleep.is_some();
    // Keep an active preference page repainting while a result is pending,
    // without blocking its input path or allowing repeated writes.
    ctx.request_repaint_after(if io.pending.is_some() || io.charge_follow.is_some() {
        Duration::from_millis(125)
    } else {
        PREFERENCE_READBACK_PERIOD
    });
    (snapshot, io)
}

fn queue_power_edit(f: &Frame, ctx: &egui::Context, gate: ChargeGate, work: PowerPreferenceWork) {
    let now = power_now(ctx);
    let ticket = ctx.data_mut(|d| {
        let mut io = d.get_temp::<PowerPreferenceIo>(power_io_key())?;
        if io.boundary != Some(gate.scope.boundary()) || io.pending.is_some() { return None; }
        let charge = matches!(&work, PowerPreferenceWork::Charge { .. });
        let journal = if charge { d.get_temp::<ChargeJournal>(journal_key()) } else { None };
        if journal.as_ref().is_some_and(|j| j.result.is_none()
            && j.request.ticket == CHARGE_REQUEST.load(std::sync::atomic::Ordering::Acquire)) { return None; }
        let ticket = io.start(work, now)?;
        // This accepted gesture owns the feedback slot immediately, not after
        // its asynchronous preference write. A rejected gesture retires nothing.
        if charge {
            if journal.is_some_and(|j| j.result.is_some()) { d.remove::<ChargeJournal>(journal_key()); }
            d.remove::<ChargeSaveFailure>(Id::unique(CHARGE_SAVE_ERROR));
        }
        d.insert_temp(power_io_key(), io);
        Some(ticket)
    });
    if let Some(ticket) = ticket {
        launch_power_preference(f, ctx, gate, ticket);
        ctx.request_repaint();
    }
}

fn power_now(ctx: &egui::Context) -> Instant {
    #[cfg(test)]
    if let Some(now) = ctx.data(|d| d.get_temp::<Instant>(Id::unique("w53-charge-follow-test-clock"))) {
        return now;
    }
    let _ = ctx;
    Instant::now()
}

fn charge_settings_active(f: &Frame, ctx: &egui::Context) -> bool {
    #[cfg(test)]
    if synthetic_charge_frames(ctx) { return true; }
    let _ = ctx;
    !f.app.demo
}

fn charge_edit_uncovered(bp: &BigPicture, f: &Frame, ctx: &egui::Context) -> bool {
    bp.menu.is_none() && bp.quick_access.is_none() && !bp.reader_private_owner(ctx, f.app)
}

fn preference_view_current(bp: &BigPicture, ctx: &egui::Context, visit: u64) -> Option<PowerPreferenceReadback> {
    if bp.page_focus_epoch != visit || bp.page() != Page::Settings || bp.settings.section != super::POWER {
        return None;
    }
    let now = power_now(ctx);
    preference_readback(ctx).filter(|observed| observed.visit == visit
        && observed.wake == super::system::current_wake_epoch()
        && now.saturating_duration_since(observed.sampled) < POWER_PREFERENCE_LEASE)
}

fn power_edit_origin_current(bp: &BigPicture, f: &Frame, ctx: &egui::Context, visit: u64, wake: u64) -> bool {
    charge_settings_active(f, ctx) && !f.app.exiting && ctx.current_pass_index() == 0
        && super::super::handoff::focused(ctx)
        && bp.page_focus_epoch == visit && bp.page() == Page::Settings
        && bp.settings.section == super::POWER
        && super::system::current_wake_epoch() == wake
}

fn claim_power_edit_frame(ctx: &egui::Context) -> bool {
    let frame = ctx.cumulative_frame_nr();
    let key = Id::unique("w37-power-edit-frame");
    ctx.data_mut(|d| {
        if d.get_temp::<u64>(key) == Some(frame) { return false; }
        d.insert_temp(key, frame);
        true
    })
}
// The settings AC sensor is independent of charge state (Full or Stopped
// does not prove AC). Reuse its measured receipt; do not add a producer.
const IDLE_POWER_MAX_AGE: Duration = Duration::from_secs(7);

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct ChargePowerStamp {
    revision: u64,
    source: Option<IdlePowerSource>,
}

/// A Settings-only fence. This history can suppress a pack, never supply
/// its direction, phase, watts, ETA or charge-limit evidence.
#[derive(Clone, Copy, Default)]
struct BatterySourceFence {
    last_known: Option<IdlePowerSource>,
    changed_at: Option<Instant>,
}

impl BatterySourceFence {
    #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
    fn observe(mut self, source: Option<IdlePowerSource>, published: Instant) -> Self {
        if let Some(source) = source {
            if self.last_known.is_some_and(|prior| prior != source) {
                self.changed_at = Some(published);
            }
            self.last_known = Some(source);
        }
        self
    }

    fn matches_source(self, passive_ac: Option<bool>) -> bool {
        self.last_known.is_none_or(|source| passive_ac == Some(source == IdlePowerSource::Ac))
    }

    fn after_change(self, sampled_at: Option<Instant>) -> bool {
        self.changed_at.is_none_or(|changed| sampled_at.is_some_and(|at| at >= changed))
    }
}

#[derive(Clone, Copy)]
struct ChargePowerObservation {
    boundary: ChargeScope,
    requested: Instant,
    stamp: ChargePowerStamp,
    battery: BatterySourceFence,
}

impl ChargePowerObservation {
    fn key() -> Id { Id::unique("aurora-charge-idle-power-source") }

    fn view(self, boundary: ChargeScope, now: Instant) -> ChargePowerStamp {
        if self.boundary != boundary { return ChargePowerStamp::default(); }
        if !idle_power_fresh(self.requested, now) {
            return ChargePowerStamp { source: None, ..self.stamp };
        }
        self.stamp
    }

    #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
    fn observe(previous: Option<Self>, boundary: ChargeScope, requested: Instant, published: Instant,
        source: Option<IdlePowerSource>) -> Self {
        let previous_pack_source = previous.filter(|p| p.boundary.wake == boundary.wake);
        let mut battery = previous_pack_source.map_or_else(BatterySourceFence::default, |p| p.battery);
        let previous = previous.filter(|p| p.boundary == boundary);
        let old = previous.map_or(ChargePowerStamp::default(), |p| p.stamp);
        // A delayed result must not re-open a revision that was already stale
        // while that observation was running, even if the AC bit is identical.
        let source = source.filter(|_| idle_power_fresh(requested, published));
        let expired = previous.is_some_and(|p| old.source.is_some()
            && !idle_power_fresh(p.requested, published));
        let revision = if old.source != source || expired { old.revision.wrapping_add(1) } else { old.revision };
        // A cable can have gone away and come back while its provider had
        // no usable reading. Equal AC and threshold bits do not revive the
        // previous pack sample. An uninterrupted same-source refresh is neutral.
        if source.is_some() && previous_pack_source.is_some_and(|p| p.battery.last_known.is_some()
            && (p.stamp.source.is_none() || !idle_power_fresh(p.requested, published))) {
            battery.changed_at = Some(published);
        }
        let battery = battery.observe(source, published);
        Self { boundary, requested, stamp: ChargePowerStamp { revision, source }, battery }
    }
}

fn idle_power_fresh(request: Instant, now: Instant) -> bool {
    now.checked_duration_since(request).is_some_and(|age| age < IDLE_POWER_MAX_AGE)
}

fn charge_power_stamp(get: impl FnOnce(Id) -> Option<ChargePowerObservation>, boundary: ChargeScope,
    now: Instant) -> ChargePowerStamp {
    get(ChargePowerObservation::key()).map_or(ChargePowerStamp::default(), |p| p.view(boundary, now))
}

// Instant does not advance across Linux suspend. Use the existing Odin
// monitor's prepare/loss stamp as well as the published wake generation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ChargeScope {
    visit: u64,
    wake: u64,
    #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
    input: Option<crate::odin_resume::InputStamp>,
    power: ChargePowerStamp,
}

impl ChargeScope {
    fn boundary(self) -> Self { Self { power: ChargePowerStamp::default(), ..self } }

    fn source_ready(self, odin_session: bool) -> bool {
        // Two missing stamps compare equal. This cannot establish a live
        // connection on Odin. Other desktops have no Odin AC producer.
        !odin_session || self.power.source.is_some()
    }
}

#[derive(Clone, Copy)]
struct ChargeSaveFailure {
    scope: ChargeScope,
    readback: PowerPreferenceReadback,
}

impl ChargeSaveFailure {
    fn is_current(self, scope: ChargeScope, readback: PowerPreferenceReadback, scope_live: bool) -> bool {
        scope_live && self.scope == scope && self.readback.same_charge(readback)
    }
}

#[derive(Clone)]
struct ChargeGate {
    scope: ChargeScope,
    #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
    input: Option<crate::odin_resume::Input>,
}

impl ChargeGate {
    fn capture(ctx: &egui::Context, visit: u64) -> Self {
        #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
        let input = ctx.data(|d| d.get_temp::<crate::odin_resume::Input>(Id::NULL));
        let boundary = ChargeScope {
            visit,
            wake: super::system::current_wake_epoch(),
            #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
            input: input.as_ref().map(crate::odin_resume::Input::stamp),
            power: ChargePowerStamp::default(),
        };
        let power = ctx.data(|d| charge_power_stamp(|key| d.get_temp(key), boundary, Instant::now()));
        Self {
            scope: ChargeScope { power, ..boundary },
            #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
            input,
        }
    }

    fn current_at(&self, wake: u64) -> bool {
        if self.scope.wake != wake { return false; }
        #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
        match (&self.input, self.scope.input) {
            (Some(input), Some(stamp)) => return input.accepts(stamp),
            (None, None) => {}
            _ => return false,
        }
        true
    }

    fn current(&self) -> bool {
        self.current_at(super::system::current_wake_epoch())
    }

    fn power_current(&self, get: impl FnOnce(Id) -> Option<ChargePowerObservation>) -> bool {
        charge_power_stamp(get, self.scope.boundary(), Instant::now()) == self.scope.power
    }

    fn idle_choice_current(ctx: &egui::Context, reviewed: ChargeScope) -> bool {
        let gate = Self::capture(ctx, reviewed.visit);
        // Both saved source policies can be edited without a hardware sensor.
        // A *change* in the observed source still ends an open review.
        gate.scope == reviewed && gate.current()
            && ctx.data(|d| gate.power_current(|key| d.get_temp(key)))
    }

    fn live(&self, ctx: &egui::Context) -> bool {
        self.source_ready() && self.current() && ctx.data(|d| self.power_current(|key| d.get_temp(key)))
    }

    fn source_ready(&self) -> bool {
        self.scope.source_ready(cfg!(all(target_os = "linux", target_arch = "aarch64"))
            && client::odin_sway_direct_resolution())
    }
}

#[derive(Clone)]
struct ChargeProbeMemo {
    scope: ChargeScope,
    ticket: u64,
    request:Instant, running:bool, observed:Option<(Instant,armada_power::ChargeSettingsProbe)>,
}
#[derive(Clone)]
struct ChargeJournal {
    scope: ChargeScope,
    saved: PowerPreferenceReadback,
    request:armada_power::ChargeRequest, result:Option<armada_power::ChargeResult>,
    evidence: ChargeReceiptEvidence,
}
fn cap_key()->Id{Id::unique("w16-charge-capability")}
fn journal_key()->Id{Id::unique("w16-charge-request")}
fn charge_journal(ctx:&egui::Context)->Option<ChargeJournal>{
    let seq=CHARGE_REQUEST.load(std::sync::atomic::Ordering::Acquire);
    ctx.data(|d|d.get_temp::<ChargeJournal>(journal_key())).filter(|j|j.request.ticket==seq)
}
fn charge_pending(ctx:&egui::Context)->bool{charge_journal(ctx).is_some_and(|j|j.result.is_none())}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ChargePendingView {
    Idle,
    Current,
    Retiring,
}

impl ChargePendingView {
    fn project(
        pending: Option<(ChargeScope, PowerPreferenceReadback)>,
        scope: ChargeScope,
        prefs: PowerPreferenceReadback,
        scope_live: bool,
    ) -> Self {
        match pending {
            None => Self::Idle,
            Some((origin, saved)) if scope_live && origin == scope && prefs.same_charge(saved) =>
                Self::Current,
            // A previous Set might still be running. Retire its UI proof, not
            // the serial guard: no replacement edit or hardware value yet.
            Some(_) => Self::Retiring,
        }
    }

    fn blocks_edit(self) -> bool {
        self != Self::Idle
    }

    fn note(self) -> Option<&'static str> {
        match self {
            Self::Idle => None,
            Self::Current => Some(t!("Charge limit request pending")),
            Self::Retiring => Some(t!("Charge limit review expired; effect not confirmed")),
        }
    }
}
#[derive(Clone)]
enum ChargeView { Waiting, NoSource, Stale, Probe(armada_power::ChargeSettingsProbe) }
impl ChargeView {
    fn writable(&self) -> Option<&armada_power::ChargeCapability> {
        match self {
            Self::Probe(p) => match &p.capability {
                armada_power::ChargeProbe::Writable(c) => Some(c),
                _ => None,
            },
            _ => None,
        }
    }

    fn readback(&self, scope_live: bool, pending: ChargePendingView) -> (Option<u8>, hardware_info::BatteryStatus) {
        use armada_power::ChargeProbe::*;
        use hardware_info::BatteryStatus;
        if scope_live && !pending.blocks_edit() && let Self::Probe(p) = self {
            let threshold = match &p.capability {
                Writable(cap) => Some(cap.threshold_pct),
                ReadOnly(pct) => Some(*pct),
                _ => None,
            };
            // Status comes from the same pinned battery, not from AC, the
            // configured threshold, or a denial. NotCharging gives no reason.
            return (threshold, p.status);
        }
        (None, BatteryStatus::Unknown)
    }

    fn message(&self) -> &'static str {
        use armada_power::ChargeProbe::*;
        match self {
            Self::Waiting => t!("Checking charge limit capability…"),
            Self::NoSource => t!("No fresh AC sensor reading"),
            Self::Stale => t!("Charge limit observation expired"),
            Self::Probe(p) => match &p.capability {
                Unknown => t!("Charge limit capability unknown"),
                Unsupported => t!("Charge limit unsupported on this kernel"),
                ReadOnly(_) => t!("Charge limit read-only; control unavailable"),
                Writable(_) => t!("Charge limit control available"),
            },
        }
    }
}
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn corroborated_passive_threshold(passive: Option<u8>, current: Option<u8>) -> Option<u8> {
    passive.filter(|pct| current == Some(*pct))
}

/// A new Settings source can precede the passive battery worker after a
/// cable change. The old frame's equal percentage cannot corroborate it.
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn passive_charge_display_for_source(
    passive_pct: Option<u8>, current_pct: Option<u8>, phase: hardware_info::BatteryStatus,
    passive_ac: Option<bool>, source: Option<IdlePowerSource>,
) -> (Option<u8>, hardware_info::BatteryStatus, Option<bool>) {
    if source.is_some_and(|source| passive_ac != Some(source == IdlePowerSource::Ac)) {
        return (None, hardware_info::BatteryStatus::Unknown, None);
    }
    // The writer probe only corroborates the passive threshold. Never use
    // it to fill a missing reading, including immediately after resume.
    (corroborated_passive_threshold(passive_pct, current_pct), phase, passive_ac)
}

/// The displayed threshold originates in the same battery snapshot as the
/// header; the Settings probe may only suppress it, not supply a replacement.
fn active_charge_display(
    permitted: bool, pending: ChargePendingView,
    fallback: (Option<u8>, hardware_info::BatteryStatus),
    battery: Option<&native_power::BatteryUiSnapshot>, source: Option<IdlePowerSource>,
) -> (Option<u8>, hardware_info::BatteryStatus, Option<bool>) {
    use hardware_info::BatteryStatus;
    if !permitted || pending.blocks_edit() { return (None, BatteryStatus::Unknown, None); }
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    {
        let Some(battery) = battery else { return (None, BatteryStatus::Unknown, None); };
        passive_charge_display_for_source(
            battery.display.charge_limit, fallback.0, battery.phase, battery.display.power_source, source,
        )
    }
    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
    { let _ = (battery, source); (fallback.0, fallback.1, None) }
}

impl ChargeJournal {
    fn probe_readback(&self, cap: Option<&armada_power::ChargeCapability>) -> Option<(bool, u8)> {
        cap.map(|c| (c.generation == self.request.before.generation, c.threshold_pct))
    }

    #[cfg(any(test, target_os = "linux"))]
    fn observe_completed_probe(&mut self, probe: &armada_power::ChargeProbe, started: Instant,
        sampled: Instant) {
        let Some(result) = self.result else { return; };
        let cap = match probe {
            armada_power::ChargeProbe::Writable(cap) => Some(cap),
            _ => None,
        };
        let readback = self.probe_readback(cap);
        self.evidence.observe_completed_probe_for_expected(
            result,
            self.request.policy.expected_readback_pct(),
            readback,
            started,
            sampled,
        );
    }
}

impl ChargeProbeMemo {
    #[cfg(any(test, target_os = "linux"))]
    fn belongs_to(&self, scope: ChargeScope, ticket: u64) -> bool {
        self.scope == scope && self.ticket == ticket
    }

    #[cfg(any(test, target_os = "linux"))]
    fn can_publish(&self, scope: ChargeScope, ticket: u64, request: Instant) -> bool {
        self.belongs_to(scope, ticket) && self.request == request && self.running
    }

    #[cfg(any(test, target_os = "linux"))]
    fn due(&self, now: Instant) -> bool {
        if self.running {
            return now.saturating_duration_since(self.request) >= Duration::from_secs(30);
        }
        self.observed.as_ref().is_none_or(|(at, probe)| {
            // A temporary provider failure must not occupy the entire healthy
            // probe window. Recheck without treating a read-only sample as writable.
            !charge_probe_fresh(self.request, *at, now)
                || matches!(&probe.capability, armada_power::ChargeProbe::Unknown | armada_power::ChargeProbe::ReadOnly(_))
                    && now.saturating_duration_since(*at) >= CHARGE_UNAVAILABLE_RETRY
        })
    }

    #[cfg(any(test, target_os = "linux"))]
    fn view_for(self, scope: ChargeScope, now: Instant) -> ChargeView {
        if self.scope != scope {
            return ChargeView::Waiting;
        }
        match self.observed {
            None => ChargeView::Waiting,
            Some((at, value)) if !self.running && charge_probe_fresh(self.request, at, now) => {
                ChargeView::Probe(value)
            }
            Some(_) => ChargeView::Stale,
        }
    }
}

// A slow probe has no newer freshness merely because its callback ran late.
// Bound the entire request and publication; the old sample may not reopen a
// control after its original observation window elapsed.
fn charge_probe_fresh(request: Instant, sampled: Instant, now: Instant) -> bool {
    sampled >= request && now >= sampled
        && now.duration_since(request) < CHARGE_CAP_TTL
}

fn current_charge_snapshot(ctx: &egui::Context, gate: &ChargeGate, now: Instant)
    -> (ChargeView, Option<ChargeProbeMemo>) {
    #[cfg(any(test, target_os = "linux"))]
    if cfg!(target_os = "linux") || synthetic_charge_frames(ctx) {
        if !gate.source_ready() { return (ChargeView::NoSource, None); }
        if !gate.current() { return (ChargeView::Waiting, None); }
        return ctx.data(|d| {
            // A callback may have published while this pass acquired the lock.
            #[cfg(not(test))]
            let now = now.max(Instant::now());
            if !gate.power_current(|key| d.get_temp(key)) { return (ChargeView::Waiting, None); }
            let ticket = CHARGE_REQUEST.load(std::sync::atomic::Ordering::Acquire);
            let memo = d.get_temp::<ChargeProbeMemo>(cap_key()).filter(|memo| memo.belongs_to(gate.scope, ticket));
            let view = memo.clone().map_or(ChargeView::Waiting, |memo| memo.view_for(gate.scope, now));
            (view, memo)
        });
    }
    let _ = (ctx, gate, now);
    (ChargeView::Probe(armada_power::ChargeSettingsProbe::without_status(armada_power::ChargeProbe::Unsupported)), None)
}

#[cfg(any(test, target_os = "linux"))]
fn synthetic_charge_frames(ctx: &egui::Context) -> bool {
    #[cfg(test)]
    if ctx.data(|d| d.get_temp::<Instant>(Id::unique("w53-charge-follow-test-clock"))).is_some() { return true; }
    let _ = ctx;
    false
}

fn current_charge_view(ctx: &egui::Context, gate: &ChargeGate) -> ChargeView {
    current_charge_snapshot(ctx, gate, power_now(ctx)).0
}

fn refresh_charge_probe(f: &Frame, ctx: &egui::Context, gate: &ChargeGate) -> (ChargeView, Option<ChargeProbeMemo>) {
    #[cfg(any(test, target_os = "linux"))]
    if (cfg!(target_os = "linux") || synthetic_charge_frames(ctx))
        && charge_settings_active(f, ctx) && !charge_pending(ctx) && gate.live(ctx)
    {
        let scope = gate.scope;
        let now = power_now(ctx);
        use std::sync::atomic::Ordering;
        // A probe ticket is captured before dispatch, not from whichever
        // write happens to be current when the read callback eventually runs.
        let launch = ctx.data_mut(|d| {
            let ticket = CHARGE_REQUEST.load(Ordering::Acquire);
            if d.get_temp::<ChargeJournal>(journal_key())
                .is_some_and(|j| j.request.ticket == ticket && j.result.is_none())
            {
                return None;
            }
            let old = d.get_temp::<ChargeProbeMemo>(cap_key())
                .filter(|m| m.belongs_to(scope, ticket));
            if old.as_ref().is_some_and(|m| !m.due(now)) { return None; }
            d.insert_temp(cap_key(), ChargeProbeMemo {
                scope, ticket, request: now, running: true, observed: old.and_then(|m| m.observed),
            });
            Some(ticket)
        });
        #[cfg(all(not(test), target_os = "linux"))]
        if let Some(ticket) = launch {
            let ctx = ctx.clone();
            let gate = gate.clone();
            f.app._rt.spawn_blocking(move || {
                if !gate.live(&ctx) || CHARGE_REQUEST.load(Ordering::Acquire) != ticket { return; }
                let value = armada_power::probe_charge_settings();
                publish_charge_probe(&ctx, &gate, ticket, now, Instant::now(), value);
            });
        }
        #[cfg(test)]
        let _ = launch; // The fixture publishes into the normal memo, never a device.
        ctx.request_repaint_after(Duration::from_secs(1));
    }
    let _ = f;
    current_charge_snapshot(ctx, gate, power_now(ctx))
}

#[cfg(any(test, target_os = "linux"))]
fn publish_charge_probe(ctx: &egui::Context, gate: &ChargeGate, ticket: u64, started: Instant,
    sampled: Instant, value: armada_power::ChargeSettingsProbe) {
    let scope = gate.scope;
    let published = ctx.data_mut(|d| {
        if !gate.current() || !gate.power_current(|key| d.get_temp(key))
            || CHARGE_REQUEST.load(std::sync::atomic::Ordering::Acquire) != ticket
            || d.get_temp::<ChargeProbeMemo>(cap_key()).is_none_or(|m| !m.can_publish(scope, ticket, started))
        {
            return false;
        }
        // A completed negative read must retire the receipt even if the
        // foreground skips this frame and re-probes before drawing it.
        if let Some(mut journal) = d.get_temp::<ChargeJournal>(journal_key())
            .filter(|j| j.scope == scope && j.request.ticket == ticket)
        {
            let old_evidence = journal.evidence;
            journal.observe_completed_probe(&value.capability, started, sampled);
            if journal.evidence != old_evidence { d.insert_temp(journal_key(), journal); }
        }
        d.insert_temp(cap_key(), ChargeProbeMemo {
            scope, ticket, request: started, running: false, observed: Some((sampled, value)),
        });
        true
    });
    if published { ctx.request_repaint(); }
}

/// Advance only this validated save receipt. An ordinary capability refresh
/// can delay it, but cannot renew its lease, retarget it or repeat the write.
fn advance_saved_charge_apply(
    bp: &BigPicture, f: &Frame, ctx: &egui::Context, gate: &ChargeGate,
    prefs: PowerPreferenceReadback, now: Instant,
) -> (bool, bool) {
    use std::sync::atomic::Ordering;
    let (view, memo) = current_charge_snapshot(ctx, gate, now);
    let pending = charge_pending(ctx);
    let scope = gate.scope;
    let allowed = charge_settings_active(f, ctx) && !f.app.exiting
        && bp.page() == Page::Settings && bp.settings.section == super::POWER
        && super::super::handoff::focused(ctx) && charge_edit_uncovered(bp, f, ctx) && gate.live(ctx);
    let first_pass = ctx.current_pass_index() == 0;
    let frame = ctx.cumulative_frame_nr();
    let (dispatch, waiting, retired) = ctx.data_mut(|d| {
        let Some(mut io) = d.get_temp::<PowerPreferenceIo>(power_io_key()) else { return (None, false, false); };
        if !first_pass {
            return (None, io.charge_follow.is_some(), allowed && io.charge_follow_retired
                .is_some_and(|(origin, saved)| origin == scope && prefs.same_charge(saved)));
        }
        let mut dispatch = None;
        if let Some(mut follow) = io.charge_follow.take() {
            let saved_matches = prefs.same_charge(follow.saved) && prefs.charge == Some(follow.apply.policy);
            let same_scope = allowed && scope == follow.apply.scope
                && io.view_live(follow.ticket.view, frame) && saved_matches;
            if same_scope {
                let same_epoch = CHARGE_REQUEST.load(Ordering::Acquire) == follow.apply.hardware_epoch;
                if io.accepts(&follow.ticket, now, frame) && !pending && same_epoch {
                    if view.writable() == Some(&follow.apply.before)
                        && follow.probe_started.is_none_or(|started| memo.as_ref().is_some_and(|m| m.request == started))
                    {
                        dispatch = Some((follow, io.charge_authority));
                    } else if matches!(&view, ChargeView::Waiting | ChargeView::Stale)
                        && let Some(m) = &memo
                        && follow.probe_started.is_none_or(|started| m.request == started)
                        && m.observed.as_ref().is_some_and(|(_, old)| {
                            matches!(&old.capability, armada_power::ChargeProbe::Writable(cap) if cap == &follow.apply.before)
                        })
                        && if m.running { m.request >= follow.ticket.requested } else { m.request < follow.ticket.requested }
                    {
                        // The old matching sample can only identify the
                        // ordinary read we are waiting for, never authorize a write.
                        if m.running { follow.probe_started = Some(m.request); }
                        io.charge_follow = Some(follow);
                    } else {
                        io.charge_follow_retired = Some((scope, follow.saved));
                    }
                } else {
                    io.charge_follow_retired = Some((scope, follow.saved));
                }
            }
        }
        let waiting = io.charge_follow.is_some();
        let retired = allowed && io.charge_follow_retired
            .is_some_and(|(origin, saved)| origin == scope && prefs.same_charge(saved));
        d.insert_temp(power_io_key(), io);
        (dispatch, waiting, retired)
    });
    if let Some((follow, authority)) = dispatch {
        let seen = follow.apply.hardware_epoch;
        let ticket = seen.wrapping_add(1);
        if ticket != 0 && CHARGE_REQUEST.compare_exchange(seen, ticket, Ordering::AcqRel, Ordering::Acquire).is_ok() {
            spawn_hardware_charge_limit(f, ctx, gate.clone(), follow.saved, follow.ticket.view, authority,
                follow.ticket.requested, armada_power::ChargeRequest {
                    ticket, before: follow.apply.before, policy: follow.apply.policy,
                });
        }
    }
    (waiting, retired)
}

#[derive(Debug, PartialEq, Eq)]
enum ChargeReceiptView {
    Pending,
    Verifying,
    Expired,
    Outcome(armada_power::ChargeResult),
}

// Project only against the currently visible, fresh capability. A previously
// sampled failure percentage is not the current readback after a refresh.
fn charge_receipt_view(
    result: Option<armada_power::ChargeResult>,
    same_policy: bool,
    current: Option<(bool, u8)>,
    fresh_probe_pending: bool,
) -> ChargeReceiptView {
    use armada_power::ChargeResult::*;
    if !same_policy || current.is_some_and(|(same_generation, _)| !same_generation) {
        return ChargeReceiptView::Expired;
    }
    let Some(result) = result else { return ChargeReceiptView::Pending };
    match result {
        Applied(_) | AlreadyObserved(_) if fresh_probe_pending && current.is_none() => ChargeReceiptView::Verifying,
        Applied(v) | AlreadyObserved(v) if current != Some((true, v)) => ChargeReceiptView::Expired,
        Unconfirmed(Some(v)) if current != Some((true, v)) =>
            ChargeReceiptView::Outcome(Unconfirmed(None)),
        result => ChargeReceiptView::Outcome(result),
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct ChargeReceiptEvidence {
    expired: bool,
    lost_failure_value: bool,
}

impl ChargeReceiptEvidence {
    #[cfg(test)]
    fn observe_completed_probe(&mut self, result: armada_power::ChargeResult,
        readback: Option<(bool, u8)>, started: Instant, sampled: Instant) {
        let current = readback.filter(|_| charge_probe_fresh(started, sampled, sampled));
        // This is a completed observation, not a scheduled or running probe.
        self.project(Some(result), true, current, false);
    }

    #[cfg(any(test, target_os = "linux"))]
    fn observe_completed_probe_for_expected(&mut self, result: armada_power::ChargeResult,
        expected_pct: u8, readback: Option<(bool, u8)>, started: Instant, sampled: Instant) {
        let current = readback.filter(|_| charge_probe_fresh(started, sampled, sampled));
        self.project_for_expected(Some(result), expected_pct, true, current, false);
    }

    fn project_for_expected(&mut self, result: Option<armada_power::ChargeResult>,
        expected_pct: u8, same_policy: bool, current: Option<(bool, u8)>,
        fresh_probe_pending: bool) -> ChargeReceiptView {
        // If an earlier Unconfirmed/Stale transaction is followed by a fresh
        // same-generation hardware reading that already matches the configured
        // target, retire the stale failure receipt instead of contradicting the
        // live hardware reading (without claiming the old write applied it).
        if !self.expired
            && same_policy
            && matches!(
                result,
                Some(armada_power::ChargeResult::Unconfirmed(_) | armada_power::ChargeResult::Stale)
            )
            && current == Some((true, expected_pct))
        {
            self.expired = true;
            return ChargeReceiptView::Expired;
        }
        self.project(result, same_policy, current, fresh_probe_pending)
    }

    fn project(&mut self, result: Option<armada_power::ChargeResult>, same_policy: bool,
        current: Option<(bool, u8)>, fresh_probe_pending: bool) -> ChargeReceiptView {
        use armada_power::ChargeResult::Unconfirmed;
        use ChargeReceiptView::{Expired, Outcome};
        if self.expired { return Expired; }
        let result = match result {
            Some(Unconfirmed(Some(_))) if self.lost_failure_value => Some(Unconfirmed(None)),
            value => value,
        };
        let view = charge_receipt_view(result, same_policy, current, fresh_probe_pending);
        // An actual incompatible/failed read retires previous evidence. The
        // same numerical threshold on a later sample is not that old receipt.
        if view == Expired {
            self.expired = true;
        } else if !fresh_probe_pending && matches!(result, Some(Unconfirmed(Some(_))))
            && view == Outcome(Unconfirmed(None)) {
            self.lost_failure_value = true;
        }
        view
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ChargeEditMode {
    Change { apply: bool },
    Retry(u64),
    ApplyConfigured,
}

fn charge_control_note(
    pending: ChargePendingView,
    saved: Option<armada_power::ChargeLimitPolicy>,
    observed_actual: Option<u8>,
    charge: &ChargeView,
    enabled: bool,
) -> String {
    if let Some(note) = pending.note() {
        note.to_owned()
    } else if saved.is_none() {
        t!("Charge limit preference could not be read").to_owned()
    } else if matches!((saved, observed_actual), (Some(policy), Some(pct)) if pct != policy.expected_readback_pct()) {
        let mismatch = t!("Configured charge limit differs from the hardware reading");
        if enabled { mismatch.to_owned() } else { format!("{mismatch} · {}", charge.message()) }
    } else {
        charge.message().to_owned()
    }
}

fn charge_pending_description(policy: armada_power::ChargeLimitPolicy) -> String {
    let expected = policy.expected_readback_pct();
    let pending = t!("Charge limit request pending");
    format!("{pending}: {expected}%")
}

fn charge_recovery_mode(
    configured: Option<armada_power::ChargeLimitPolicy>,
    writable_pct: Option<u8>,
    retry_ticket: Option<u64>,
) -> Option<ChargeEditMode> {
    let policy = configured?;
    let actual = writable_pct?;
    // Keep an unconfirmed receipt visible, but do not offer another request
    // if a fresh device reading already equals the saved effective setting.
    if policy.expected_readback_pct() == actual { return None; }
    Some(retry_ticket.map_or(ChargeEditMode::ApplyConfigured, ChargeEditMode::Retry))
}

fn charge_enabled_row(saved: Option<armada_power::ChargeLimitPolicy>, enabled: bool, note: &str, change: Act) -> Row {
    let key = CHARGE_ENABLE_ROW;
    let label = t!("Battery charge limit");
    if let Some(policy) = saved {
        toggle_enabled(key, label, note, policy.enabled, enabled, change)
    } else {
        // A binary switch, even greyed out, would invent a saved On/Off.
        // Keep the same focus slot with an inert, explicitly unknown readout.
        choice(key, label, note, t!("Unknown").into(), true, true,
            step_act(|_, _, _, _| {}))
    }
}

fn adjust_charge_threshold(
    policy: armada_power::ChargeLimitPolicy,
    delta: i32,
) -> Option<armada_power::ChargeLimitPolicy> {
    use armada_power::{CHARGE_LIMIT_MAX_PCT, CHARGE_LIMIT_MIN_PCT};

    let mut next = policy.sanitized();
    if !next.enabled {
        return None;
    }

    // Only single, directed adjustments are valid for an absolute threshold.
    // In particular, the compact choice's A/Enter token (2) is not a step.
    let pct = match delta {
        -1 if next.threshold_pct > CHARGE_LIMIT_MIN_PCT => next.threshold_pct - 1,
        1 if next.threshold_pct < CHARGE_LIMIT_MAX_PCT => next.threshold_pct + 1,
        _ => return None,
    };
    next.set_threshold_pct(pct);
    Some(next)
}

// An old touch release must not adjust a visually identical replacement
// row. Use already published preference and capability generations, not a
// new backend observation, and fail closed when either receipt is absent.
#[cfg(any(test, target_os = "linux"))]
fn charge_threshold_scope_id(visit: u64, wake: u64, power_revision: u64, preference_revision: u64,
    ticket: u64, requested: Instant, sampled: Instant) -> Id
{
    Id::new(("charge-threshold-input", visit, wake, power_revision, preference_revision, ticket, requested, sampled))
}

#[cfg(target_os = "linux")]
pub(super) fn charge_threshold_input_scope(ctx: &egui::Context, visit: u64) -> Option<Id> {
    let gate = ChargeGate::capture(ctx, visit);
    let prefs = preference_readback(ctx)?;
    // A press cannot survive an edit which starts and fails between paints,
    // even if the saved percentage and the capability both compare equal.
    let frame = ctx.cumulative_frame_nr();
    let epoch = ctx.data(|d| d.get_temp::<PowerPreferenceIo>(power_io_key()))?
        .charge_contact_epoch(gate.scope, frame)?;
    let memo = ctx.data(|d| {
        let ticket = CHARGE_REQUEST.load(std::sync::atomic::Ordering::Acquire);
        d.get_temp::<ChargeProbeMemo>(cap_key()).filter(|m| m.belongs_to(gate.scope, ticket))
    })?;
    let (sampled, probe) = memo.observed.as_ref()?;
    if prefs.visit != visit || prefs.wake != gate.scope.wake || prefs.charge.is_none_or(|p| !p.enabled)
        || memo.running || !gate.current()
        || !charge_probe_fresh(memo.request, *sampled, Instant::now())
        || !matches!(&probe.capability, armada_power::ChargeProbe::Writable(_))
    {
        return None;
    }
    Some(charge_threshold_scope_id(visit, gate.scope.wake, gate.scope.power.revision,
        prefs.charge_revision, memo.ticket, memo.request, *sampled).with(epoch))
}

fn charge_threshold_row(saved: Option<armada_power::ChargeLimitPolicy>, enabled: bool, note: &str, step: StepAct) -> Row {
    let key = CHARGE_THRESHOLD_ROW_KEY;
    let Some(policy) = saved else {
        // Keep the disabled row, but no thumb at 60% for an unknown value.
        return choice(key, t!("Charge limit threshold"), note, t!("Unknown").into(),
            true, true, step_act(|_, _, _, _| {}));
    };
    let pct = policy.sanitized().threshold_pct;
    let fraction = f32::from(pct - armada_power::CHARGE_LIMIT_MIN_PCT)
        / f32::from(armada_power::CHARGE_LIMIT_MAX_PCT - armada_power::CHARGE_LIMIT_MIN_PCT);
    slider_choice(key, &t!("Charge limit threshold ({pct}%)", pct = pct), note, format!("{pct}%"),
        !enabled || pct <= armada_power::CHARGE_LIMIT_MIN_PCT,
        !enabled || pct >= armada_power::CHARGE_LIMIT_MAX_PCT, fraction, step)
}

fn charge_threshold_visible(saved: Option<armada_power::ChargeLimitPolicy>) -> bool {
    // A known Off policy needs no range well, but an unreadable preference
    // is not Off. Keep disabled controls visible with their short reason.
    saved.is_none_or(|policy| policy.enabled)
}

// A valid saved duration may fall between presets. Give it a checked row
// instead of letting the picker focus its last option. Only actual presets
// can be written, and the callback still receives the original preset index.
fn idle_minute_menu(
    presets: &'static [u16],
    current: u16,
    label: impl Fn(u16) -> String,
    run: impl FnOnce(&mut BigPicture, &mut Frame, &egui::Context, ChoiceChange) + 'static,
) -> StepAct {
    let mut minutes = presets.to_vec();
    let selected = minutes.binary_search(&current).unwrap_or_else(|i| {
        minutes.insert(i, current);
        i
    });
    let entries = minutes.iter().map(|&m| (m.to_string(), label(m))).collect::<Vec<_>>();
    keyed_menu_step(entries, Some(selected), move |bp, f, ctx, change| {
        if let Some(change) = idle_minute_change(presets, &minutes, change) {
            run(bp, f, ctx, change);
        }
    })
}

fn bind_idle_minute_review(mut step: StepAct, scope: ChargeScope, revision: u64) -> StepAct {
    // ListedDropdown refreshes callbacks for identical options. Include the
    // invisible review identity so it closes the old picker (and restores
    // its origin) even if AC changes without changing any displayed label.
    if let Some(menu) = &mut step.menu {
        let review = format!(":{scope:?}:{revision}");
        for (key, _) in &mut menu.entries {
            key.push_str(&review);
        }
    }
    step
}

fn idle_minute_change(presets: &[u16], shown: &[u16], change: ChoiceChange) -> Option<ChoiceChange> {
    match change {
        ChoiceChange::Step(_) => Some(change),
        ChoiceChange::Pick(i) => presets.binary_search(shown.get(i)?).ok().map(ChoiceChange::Pick),
    }
}

// Fan tachometers have their own read-only refresh and request lifetime.
#[cfg(any(test, target_os = "linux"))]
const FAN_READBACK_PERIOD: Duration = Duration::from_secs(15);
#[cfg(any(test, target_os = "linux"))]
const FAN_READBACK_MAX_AGE: Duration = Duration::from_secs(30);

#[cfg(any(test, target_os = "linux"))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct FanVisit {
    page: u64,
    wake: u64,
}

#[cfg(any(test, target_os = "linux"))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct FanProbeTicket {
    visit: FanVisit,
    serial: u64,
    requested_at: Instant,
}

#[cfg(any(test, target_os = "linux"))]
impl FanProbeTicket {
    fn is_fresh(self, now: Instant) -> bool {
        now.checked_duration_since(self.requested_at)
            .is_some_and(|age| age < FAN_READBACK_MAX_AGE)
    }
}

#[cfg(any(test, target_os = "linux"))]
#[derive(Clone, Default)]
struct FanProbeMemo {
    active: Option<(FanVisit, u64)>,
    last_request: Option<FanProbeTicket>,
    reading: Option<(FanProbeTicket, Vec<u32>)>,
    serial: u64,
    // One current read and at most one retired blocking read. Changing
    // sections repeatedly or a hung sensor must not queue unlimited workers.
    workers: [Option<FanProbeTicket>; 2],
}

#[cfg(any(test, target_os = "linux"))]
impl FanProbeMemo {
    fn period_for(&self, ticket: FanProbeTicket) -> Duration {
        if self.workers.contains(&Some(ticket)) {
            FAN_READBACK_MAX_AGE
        } else {
            FAN_READBACK_PERIOD
        }
    }

    fn advance(
        &mut self,
        visit: Option<FanVisit>,
        frame: u64,
        now: Instant,
    ) -> Option<FanProbeTicket> {
        // Changing rail sections can leave the Settings page epoch unchanged.
        // A frame in which Power was not painted still ends that visit.
        let continuous = self.active.is_some_and(|(old_visit, old_frame)| {
            Some(old_visit) == visit && frame.wrapping_sub(old_frame) <= 1
        });
        if !continuous {
            self.last_request = None;
            self.reading = None;
        }
        self.active = visit.map(|visit| (visit, frame));
        let visit = visit?;

        if self.last_request.is_some_and(|ticket| {
            now.checked_duration_since(ticket.requested_at)
                .is_none_or(|age| age < self.period_for(ticket))
        }) {
            return None;
        }
        let slot = self.workers.iter_mut().find(|slot| slot.is_none())?;
        self.serial = self.serial.wrapping_add(1);
        let ticket = FanProbeTicket { visit, serial: self.serial, requested_at: now };
        *slot = Some(ticket);
        self.last_request = Some(ticket);
        Some(ticket)
    }

    fn finish(
        &mut self,
        ticket: FanProbeTicket,
        wake: u64,
        now: Instant,
        rpms: Vec<u32>,
    ) -> bool {
        let Some(slot) = self.workers.iter_mut().find(|slot| **slot == Some(ticket)) else {
            return false;
        };
        *slot = None;
        if self.last_request != Some(ticket) || ticket.visit.wake != wake {
            return false;
        }
        let accepted = ticket.is_fresh(now);
        // No tachometer is unknown. A readable, stationary fan is Some(0).
        self.reading = (accepted && !rpms.is_empty()).then_some((ticket, rpms));
        accepted
    }

    fn rpms(&self, now: Instant) -> Option<&[u32]> {
        self.reading.as_ref().and_then(|(ticket, rpms)| {
            (self.active.is_some_and(|(visit, _)| visit == ticket.visit) && ticket.is_fresh(now))
                .then_some(rpms.as_slice())
        })
    }

    #[cfg(target_os = "linux")]
    fn next_repaint(&self, now: Instant) -> Option<Duration> {
        self.active?;
        let refresh = self.last_request.filter(|_| self.workers.contains(&None)).and_then(|ticket| {
            now.checked_duration_since(ticket.requested_at)
                .and_then(|age| self.period_for(ticket).checked_sub(age))
        });
        let expiry = self.reading.as_ref().and_then(|(ticket, _)| {
            now.checked_duration_since(ticket.requested_at)
                .and_then(|age| FAN_READBACK_MAX_AGE.checked_sub(age))
        });
        refresh.into_iter().chain(expiry).filter(|delay| !delay.is_zero()).min()
    }
}

#[cfg(target_os = "linux")]
fn poll_power_fans(bp: &BigPicture, f: &Frame, ctx: &egui::Context) -> Option<Vec<u32>> {
    let key = Id::unique(("w52-power-fan-readback", ctx.viewport_id()));
    let scope = (!f.app.demo && !f.app.exiting && bp.page() == Page::Settings
        && bp.settings.section == super::POWER && super::super::handoff::focused(ctx))
        .then(|| FanVisit { page: bp.page_focus_epoch, wake: super::system::current_wake_epoch() });
    let now = Instant::now();
    let frame = ctx.cumulative_frame_nr();
    let (request, rpms, repaint) = ctx.data_mut(|d| {
        let mut memo = d.get_temp::<FanProbeMemo>(key).unwrap_or_default();
        let request = memo.advance(scope, frame, now);
        let rpms = memo.rpms(now).map(|rpms| rpms.to_vec());
        let repaint = memo.next_repaint(now);
        d.insert_temp(key, memo);
        (request, rpms, repaint)
    });
    if let Some(delay) = repaint {
        ctx.request_repaint_after(delay);
    }
    if let Some(ticket) = request {
        let ctx = ctx.clone();
        f.app._rt.spawn_blocking(move || {
            // The worker can wait for a blocking thread; scheduling delay
            // cannot make an expired request new at publication time.
            let rpms = if ticket.is_fresh(Instant::now())
                && ticket.visit.wake == super::system::current_wake_epoch()
            {
                hardware_info::fan_sensor_readback().rpms
            } else {
                Vec::new()
            };
            ctx.data_mut(|d| {
                if let Some(mut memo) = d.get_temp::<FanProbeMemo>(key) {
                    memo.finish(ticket, super::system::current_wake_epoch(), Instant::now(), rpms);
                    d.insert_temp(key, memo);
                }
            });
            // Also wake the page when a retired worker releases a slot.
            ctx.request_repaint();
        });
    }
    rpms
}

fn settings_battery_snapshot(
    source: BatterySourceFence,
    battery: &native_power::BatteryUiSnapshot,
) -> Option<&native_power::BatteryUiSnapshot> {
    (source.matches_source(battery.display.power_source)
        && source.after_change(battery.sampled_at()))
    .then_some(battery)
}

fn settings_battery_summary(battery: Option<&native_power::BatteryUiSnapshot>) -> Row {
    Row::Info {
        label: t!("Battery").into(),
        value: battery.map_or_else(|| t!("Unknown").into(), |pack| pack.detail.clone()),
    }
}

fn settings_battery_health(
    battery: Option<(Instant, hardware_info::BatteryHealthTelemetry)>,
    source: BatterySourceFence,
    source_consistent_pack: bool,
    locale: hardware_info::DisplayLocale,
) -> String {
    battery.map_or_else(|| t!("Unknown").into(), |(sampled_at, mut sample)| {
        use hardware_info::BatteryStatus;
        #[cfg(any(test, target_os = "linux"))]
        let incompatible = match source.last_known {
            Some(IdlePowerSource::Battery) =>
                matches!(sample.status, BatteryStatus::Charging),
            // A net discharging pack is possible even with a measured AC
            // connection. Don't infer phase from the cable bit on that side.
            _ => false,
        };
        #[cfg(not(any(test, target_os = "linux")))]
        let incompatible = false;
        if incompatible || !source.after_change(Some(sampled_at))
            || (source.last_known.is_some() && !source_consistent_pack)
        {
            sample.power_now_uw = None;
            sample.status = BatteryStatus::Unknown;
        }
        sample.format_summary(locale)
    })
}

pub(super) fn idle_timeout_confirmation_blocked(ctx: &egui::Context, row: Id) -> bool {
    if !["power-ac-sleep", "power-battery-sleep", "power-ac-dim", "power-battery-dim"]
        .into_iter().any(|key| Id::unique(("bp-set-row", POWER, key)) == row)
    {
        return false;
    }
    let frame = ctx.cumulative_frame_nr();
    let now = power_now(ctx);
    ctx.data(|d| d.get_temp::<PowerPreferenceIo>(power_io_key())
        .is_some_and(|io| io.idle_review_browse_only(now, frame)))
}

pub(super) fn power_rows(bp: &mut BigPicture, f: &mut Frame, ctx: &egui::Context) -> Vec<Row> {
    let visit = bp.page_focus_epoch;
    let mut charge_gate = ChargeGate::capture(ctx, visit);
    let now = power_now(ctx);
    let (prefs, io) = observe_power_preferences(bp, f, ctx, &charge_gate, now);
    let io_busy = io.pending.is_some();
    // Render the source readback and bind the pickers to the same observation.
    // A newly published AC reading must not leave an old review alive for a frame.
    let mut idle_readback_rows = Vec::new();
    let battery_source = append_idle_policy_readback(&mut idle_readback_rows, prefs.sleep, f, ctx, &mut charge_gate);
    let idle_scope = charge_gate.scope;
    let sleep_known = prefs.sleep.is_some();
    let (battery_wake, battery_now) = system::poll_hardware_probe(&mut bp.settings, f, ctx);
    let locale = hardware_info::DisplayLocale::current();
    let mut out = Vec::new();
    let battery = native_power::frame_battery_snapshot(ctx, &bp.sys_status);
    let battery = settings_battery_snapshot(battery_source, &battery);
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    out.push(settings_battery_summary(battery));
    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
    if battery.is_some_and(|battery| battery.display.percent.is_some()) {
        out.push(settings_battery_summary(battery));
    }
    let battery_text = native_power::cached_battery_percentage();
    // observe_power_preferences admitted this visit/wake/focus. Keep the
    // display valid on sizing passes too; only the actual input path is first-pass-only.
    let confirmed_owner = io.boundary == Some(idle_scope.boundary()) && charge_edit_uncovered(bp, f, ctx);
    let battery_enabled = confirmed_owner && !io_busy;
    let battery_saving = confirmed_owner && io.pending.as_ref().is_some_and(|ticket|
        matches!(&ticket.work, PowerPreferenceWork::Battery { before } if Some(*before) == battery_text)
            && io.accepts(ticket, now, ctx.cumulative_frame_nr()));
    let battery_note = if battery_saving { t!("Saving…") }
        else { t!("Show the measured battery level in the top bar.") };
    publish_ordinary_power_sample(ctx, BATTERY_ROW, idle_scope, &io,
        battery_text.filter(|_| battery_enabled).map(OrdinaryPowerValue::Battery));
    out.push(if let Some(before) = battery_text {
        toggle_enabled(BATTERY_ROW, t!("Show battery percentage"), battery_note, before.value,
            battery_enabled, act(move |bp, f, ctx| {
                if !power_edit_origin_current(bp, f, ctx, visit, prefs.wake)
                    || native_power::cached_battery_percentage() != Some(before)
                    || !claim_power_edit_frame(ctx) { return; }
                queue_power_edit(f, ctx, ChargeGate::capture(ctx, visit), PowerPreferenceWork::Battery { before });
            }))
    } else {
        choice(BATTERY_ROW, t!("Show battery percentage"), battery_note, t!("Unknown").into(),
            true, true, step_act(|_, _, _, _| {}))
    });
    if matches!(io.failure, Some(PowerPreferenceFailure::Battery)) {
        out.push(Row::Info {
            label: t!("Show battery percentage").into(),
            value: t!("Preference was not saved").into(),
        });
    }
    // These rows are policy values, not completion receipts from the hardware.
    let confirmed_sleep = prefs.sleep.map(|policy| policy.sanitized());
    let sp = confirmed_sleep.unwrap_or_else(|| bp.settings.power_sleep_policy.sanitized());
    let settings = [
        (IdlePowerSource::Ac, IdleTimer::Sleep, "power-ac-sleep",
            t!("Auto-sleep on AC"), t!("Automatically sleep after inactivity while plugged in.")),
        (IdlePowerSource::Battery, IdleTimer::Sleep, "power-battery-sleep",
            t!("Auto-sleep on battery"), t!("Automatically sleep after inactivity while on battery.")),
        (IdlePowerSource::Ac, IdleTimer::Dim, "power-ac-dim",
            t!("Dim screen on AC"), t!("Dim display brightness after inactivity while plugged in.")),
        (IdlePowerSource::Battery, IdleTimer::Dim, "power-battery-dim",
            t!("Dim screen on battery"), t!("Dim display brightness after inactivity while on battery.")),
    ];
    let idle_controls_active = !f.app.demo;
    #[cfg(test)]
    let idle_controls_active = idle_controls_active || synthetic_charge_frames(ctx);
    let idle_review_live = sleep_known && idle_controls_active
        && io.boundary == Some(idle_scope.boundary());
    let idle_browse_only = io.idle_review_browse_only(now, ctx.cumulative_frame_nr());
    let idle_writable = idle_review_live && !io_busy && !idle_browse_only;
    for (source, timer, key, label, help) in settings {
        let mins = timer.mins(source, sp);
        let note = match timer {
            IdleTimer::Dim => idle_dim_deadline_note(confirmed_sleep, source, i18n::language()).unwrap_or(help),
            IdleTimer::Sleep => help,
        };
        let row = Id::unique(("bp-set-row", POWER, key));
        let keep_review = idle_review_live && idle_browse_only
            && bp.settings.listed_dropdown.opened.as_ref().is_some_and(|(origin, _)|
                (origin.section, origin.row) == (POWER, row));

        if !idle_writable && !keep_review {
            // A disabled row has no menu to refresh or revoke the first
            // pass's callback when a read fails on a later pass.
            bp.settings.listed_dropdown.retire_row(POWER, row);
            out.push(choice(key, label,
                if sleep_known { note } else { t!("Sleep preference could not be read") },
                if sleep_known { format_idle_timeout_mins(mins) } else { t!("Unknown").into() },
                true, true, step_act(|_, _, _, _| {})));
            continue;
        }
        out.push(choice(
            key,
            label,
            note,
            format_idle_timeout_mins(mins),
            mins == 0,
            mins >= POWER_SLEEP_PRESETS_MINS[POWER_SLEEP_PRESETS_MINS.len() - 1],
            bind_idle_minute_review(idle_minute_menu(
                &POWER_SLEEP_PRESETS_MINS, mins, format_idle_timeout_mins,
                move |bp, f, ctx, change| {
                    if !idle_writable || !power_edit_origin_current(bp, f, ctx, visit, prefs.wake)
                        || !ChargeGate::idle_choice_current(ctx, idle_scope) || !sleep_edit_current(bp, ctx, prefs, sp) { return; }
                    if let Some(proposed) = sleep_timeout_selection(sp, source, timer, change)
                        && claim_power_edit_frame(ctx)
                    {
                        queue_power_edit(f, ctx, ChargeGate::capture(ctx, visit),
                            PowerPreferenceWork::Sleep { before: sp, after: proposed });
                    }
                },
            ), idle_scope, prefs.sleep_revision),
        ));
    }
    // These are independent Aurora slideshow preferences, not display
    // blanking, brightness, logind or sleep requests. Both controls use
    // the same confirmed snapshot and one authoritative input edge.
    let saver_snapshot = if f.app.demo {
        display_ergonomics::saver::Snapshot::demo()
    } else {
        display_ergonomics::saver::snapshot(ctx)
    };
    let wake = prefs.wake;
    for (on_ac, key, label, blank) in [
        (true, "power-ac-saver", t!("Screen saver on AC"), t!("Blank screen on AC")),
        (false, "power-battery-saver", t!("Screen saver on battery"), t!("Blank screen on battery")),
    ] {
        let current = saver_snapshot.policy.map(|p| p.minutes(on_ac));
        let value = current.map(format_idle_timeout_mins).unwrap_or_else(|| t!("Unknown").into());
        let note = if saver_snapshot.saving { t!("Saving…") }
            else if saver_snapshot.busy && current.is_none() { t!("Loading…") }
            else if saver_snapshot.failed { t!("Not confirmed") }
            else { "" };
        if let Some(mins) = saver_snapshot.editable_policy().filter(|_| !f.app.demo).map(|p| p.minutes(on_ac)) {
            out.push(choice(
                key, label, note, value, mins == 0,
                mins >= *display_ergonomics::saver::PRESETS.last().expect("nonempty presets"),
                bind_idle_minute_review(idle_minute_menu(
                    &display_ergonomics::saver::PRESETS, mins, format_idle_timeout_mins,
                    move |bp, f, ctx, change| {
                        if !power_edit_origin_current(bp, f, ctx, visit, wake)
                            || !ChargeGate::idle_choice_current(ctx, idle_scope) { return; }
                        let Some(next) = saver_choice(mins, change) else { return; };
                        if next != mins && claim_power_edit_frame(ctx) {
                            display_ergonomics::saver::update(ctx, saver_snapshot, on_ac, next);
                        }
                    },
                ), idle_scope, saver_snapshot.revision),
            ));
        } else {
            // Keep the original control shape while the private preference
            // is not yet known; never write against a speculative default.
            bp.settings.listed_dropdown.retire_row(POWER, Id::unique(("bp-set-row", POWER, key)));
            out.push(choice(key, label, note, value, true, true, step_act(|_, _, _, _| {})));
        }
        out.push(Row::Info {
            label: blank.into(),
            value: t!("Unavailable: no verified Wayland screen blanking").into(),
        });
    }
    let sleep_enabled = sleep_known && confirmed_owner && !io_busy;
    publish_ordinary_power_sample(ctx, ACTIVITY_ROW, idle_scope, &io,
        sleep_enabled.then_some(OrdinaryPowerValue::Activity(prefs.sleep_revision, sp)));
    let activity_label = t!("Keep awake during downloads & games");
    out.push(if sleep_known {
        toggle_enabled(ACTIVITY_ROW, activity_label, t!("Prevent automatic sleep while downloads or games are active."),
            sp.inhibit_during_activity, sleep_enabled, act(move |bp, f, ctx| {
                if !power_edit_origin_current(bp, f, ctx, visit, prefs.wake)
                    || !sleep_edit_current(bp, ctx, prefs, sp) || !claim_power_edit_frame(ctx) { return; }
                let mut proposed = sp;
                proposed.inhibit_during_activity = !proposed.inhibit_during_activity;
                queue_power_edit(f, ctx, ChargeGate::capture(ctx, visit),
                    PowerPreferenceWork::Sleep { before: sp, after: proposed });
            }))
    } else {
        choice(ACTIVITY_ROW, activity_label, t!("Sleep preference could not be read"),
            t!("Unknown").into(), true, true, step_act(|_, _, _, _| {}))
    });
    out.extend(idle_readback_rows);
    if let Some(PowerPreferenceFailure::Sleep(error)) = io.failure {
        let reason = if error == std::io::ErrorKind::PermissionDenied { t!("Permission denied") }
            else { t!("Sleep preference write not confirmed") };
        out.push(Row::Info {
            label: t!("Sleep preference write not confirmed").into(),
            value: reason.into(),
        });
    }
    // Keep the toggle and any applicable slider even while probing, unavailable or stale.
    // The value is the saved preference; only a matching request readback
    // below it may say that this attempt was applied.
    let charge_scope = charge_gate.scope;
    let (following_saved, follow_retired) =
        advance_saved_charge_apply(bp, f, ctx, &charge_gate, prefs, power_now(ctx));
    let (charge, probe_memo) = refresh_charge_probe(f, ctx, &charge_gate);
    let journal = charge_journal(ctx);
    let scope_live = charge_settings_active(f, ctx) && charge_gate.live(ctx);
    let pending = ChargePendingView::project(
        journal.as_ref().filter(|j| j.result.is_none()).map(|j| (j.scope, j.saved)),
        charge_scope, prefs, scope_live,
    );
    let journal = journal.filter(|j| j.scope == charge_scope && scope_live
        && (j.result.is_some() || pending == ChargePendingView::Current));
    let cap=charge.writable().cloned();
    let saved = if prefs.wake == charge_scope.wake { prefs.charge.map(|p| p.sanitized()) } else { None };
    let enabled = cap.is_some() && !pending.blocks_edit() && saved.is_some() && scope_live
        && !io_busy && !following_saved;
    // Present the saved control, measured threshold and measured phase
    // independently. A pending request never makes its percentage a sample.
    // The writer-specific observation remains the sole transaction receipt;
    // it does not stand in for the common passive display publication.
    let (actual, status) = charge.readback(scope_live, pending);
    let (display_actual, display_status, display_ac) = active_charge_display(
        scope_live, pending, (actual, status), battery, charge_scope.power.source);
    // Check `actual` from the live Settings probe so passive-worker lag after
    // resume, replug or vendor rejection never hides a real configured/effective mismatch.
    let note = charge_control_note(pending, saved, actual, &charge, enabled);
    let contact_probe = probe_memo.as_ref().and_then(|m| m.observed.as_ref()
        .map(|(sampled, _)| (m.ticket, m.request, *sampled)));
    let contact_charge = |mode| -> Option<OrdinaryPowerValue> {
        if !enabled || !confirmed_owner { return None; }
        Some(OrdinaryPowerValue::Charge { revision: prefs.charge_revision, policy: saved?,
            capability: cap.clone()?, probe: contact_probe?, mode })
    };
    publish_ordinary_power_sample(ctx, CHARGE_ENABLE_ROW, charge_scope, &io,
        contact_charge(ChargeEditMode::Change { apply: true }));
    let toggle_cap = cap.clone();
    out.push(charge_enabled_row(saved, enabled, &note, act(move |bp, f, ctx| {
        let Some(pol) = saved else { return; };
        let mut next = pol;
        next.enabled = !pol.enabled;
        charge_edit(bp, f, ctx, charge_scope, prefs, toggle_cap, pol, next, ChargeEditMode::Change { apply: true });
    })));
    if charge_threshold_visible(saved) {
        let step_cap = cap.clone();
        out.push(charge_threshold_row(saved, enabled, &note, step_act(move |bp, f, ctx, delta| {
            let Some(pol) = saved.filter(|_| enabled) else { return; };
            let Some(next) = adjust_charge_threshold(pol, delta) else { return; };
            charge_edit(bp, f, ctx, charge_scope, prefs, step_cap, pol, next, ChargeEditMode::Change { apply: next.enabled });
        })));
    }
    out.push(Row::Info {
        label: t!("Charge limit (current hardware reading)").into(),
        value: display_actual.map_or_else(|| t!("Unknown").into(), |value| format!("{value}%")),
    });
    let source = match display_ac {
        Some(true) => t!("AC"),
        Some(false) => t!("Battery"),
        None => t!("Unknown"),
    };
    out.push(Row::Info { label: t!("Battery").into(),
        value: format!("{} · {}: {source}", display_status.label(locale), t!("Power source")) });
    let mut retry_ticket = None;
    if let Some(target) = io.saving_charge(charge_scope, prefs, now, ctx.cumulative_frame_nr())
        .filter(|_| scope_live && confirmed_owner) {
        out.push(Row::Info { label: t!("Charge limit request").into(), value: charge_pending_description(target) });
    } else if following_saved || follow_retired {
        let value = if following_saved { ChargeView::Waiting.message() }
            else { t!("Charge limit review expired; effect not confirmed") };
        out.push(Row::Info { label: t!("Charge limit request").into(), value: value.into() });
    }
    if let Some(mut j) = journal {
        use armada_power::ChargeResult::*;
        use ChargeReceiptView::*;
        let current = j.probe_readback(cap.as_ref().filter(|_| actual.is_some()));
        let fresh_probe_pending = matches!(&charge, ChargeView::Waiting | ChargeView::Stale);
        let old_evidence = j.evidence;
        let same_policy = prefs.same_charge(j.saved) && saved == Some(j.request.policy);
        let view = j.evidence.project_for_expected(
            j.result,
            j.request.policy.expected_readback_pct(),
            same_policy,
            current,
            fresh_probe_pending,
        );
        if j.evidence != old_evidence {
            ctx.data_mut(|d| {
                if d.get_temp::<ChargeJournal>(journal_key()).is_some_and(|old|
                    old.scope == j.scope && old.request == j.request && old.result == j.result && old.evidence == old_evidence)
                {
                    d.insert_temp(journal_key(), j.clone());
                }
            });
        }
        let message = match view {
            Pending => charge_pending_description(j.request.policy),
            Verifying => ChargeView::Waiting.message().into(),
            Expired => t!("Charge limit confirmation expired").into(),
            Outcome(Applied(v)) => format!("{}: {v}%", t!("Charge limit applied")),
            Outcome(AlreadyObserved(v)) => format!("{}: {v}%", t!("Charge limit already observed")),
            Outcome(Stale) => t!("Charge limit review expired; effect not confirmed").into(),
            Outcome(Unconfirmed(Some(v))) => format!("{}: {v}%", t!("Charge limit not confirmed; observed")),
            Outcome(Unconfirmed(None)) => t!("Charge limit not confirmed").into(),
        };
        out.push(Row::Info{label:t!("Charge limit request").into(),value:message});
        if cap.as_ref().is_some_and(|c| retryable_charge(&j, prefs, j.request.ticket, c)) {
            retry_ticket = Some(j.request.ticket);
        }
    }
    let recovery = charge_recovery_mode(saved, actual, retry_ticket);
    publish_ordinary_power_sample(ctx, CHARGE_RECOVERY_ROW, charge_scope, &io,
        recovery.and_then(contact_charge));
    if let Some(cap) = cap.filter(|_| enabled)
        && let Some(pol) = saved
        && let Some(mode) = recovery
    {
        // Leaving the page or changing AC retires the old receipt. Offer a
        // new explicit request based on the current observation, never replay it.
        let label = match mode {
            ChargeEditMode::Retry(_) => t!("Retry"),
            _ => t!("Apply configured charge limit"),
        };
        out.push(Row::Button{key:CHARGE_RECOVERY_ROW.into(),icon:icons::POWER,label:label.into(),danger:false,checked:false,
            act:act(move|bp,f,ctx|charge_edit(bp,f,ctx,charge_scope,prefs,Some(cap),pol,pol,mode))});
    }
    let save_error = ctx.data(|d| d.get_temp::<ChargeSaveFailure>(Id::unique(CHARGE_SAVE_ERROR)));
    if save_error.is_some_and(|failure| failure.is_current(charge_scope, prefs, scope_live)) {
        out.push(Row::Info{label:t!("Battery charge limit").into(),value:t!("Charge limit preference write not confirmed").into()});
    }
    #[cfg(target_os = "linux")]
    {
        let fans = poll_power_fans(bp, f, ctx).map_or_else(|| t!("Unknown").to_owned(), |rpms| {
            rpms.iter().map(u32::to_string).collect::<Vec<_>>().join(" / ")
        });
        out.push(Row::Info { label: t!("Cooling fans (RPM, read-only)").into(), value: fans });
    }
    if let Some((_, hw)) = &bp.settings.hw_probe {
        out.push(Row::Info {
            label: t!("Battery health").into(),
            value: settings_battery_health(
                hw.battery_health_at(battery_wake, battery_now),
                battery_source,
                battery.is_some(),
                locale,
            ),
        });
        debug_assert!(hw.npu.is_read_only());
        out.push(Row::Info {
            label: t!("Hardware / NPU Telemetry (Read-Only)").into(),
            value: hw.npu.format_summary(locale),
        });
    }
    out.push(Row::Button {
        key: "power-open-menu".into(),
        icon: icons::POWER,
        label: t!("Power").into(),
        danger: false,
        checked: false,
        act: act(|bp,f,ctx|{
            // Coder-08 consumes this exact source once on the freshly opened
            // menu, refreshes Power capabilities, and returns B to this row.
            let source=(bp.page_focus_epoch,ctx.cumulative_frame_nr(),bp.focus.current,f.app.state.steam_id,f.now.to_bits());
            ctx.data_mut(|d|d.insert_temp(Id::unique("w16-power-menu-from-settings"),source));
            bp.open_menu(f.now);
        }),
    });
    // Official order: Battery controls, Battery idle (dim/saver/sleep),
    // then AC idle, with Odin-specific readbacks/actions afterwards. Keep
    // every original row key and action intact for native focus and B return.
    // Stable ordering also preserves the relative order of extension rows.
    order_power_rows(&mut out);
    restore_charge_focus(&mut bp.focus, &mut bp.settings, &out);
    out
}

fn restore_charge_focus(focus: &mut Focus, settings: &mut SettingsState, rows: &[Row]) {
    // Index fallback would move a disappearing threshold to Battery dim
    // or a disappearing Retry to the power menu. Keep the same setting.
    let id = |key: &str| Id::unique(("bp-set-row", POWER, key));
    let toggle = id("power-charge-limit-enable");
    for key in ["power-charge-limit-pct", "power-charge-limit-retry"] {
        if rows.iter().any(|row| matches!(row,
            Row::Choice { key: shown, .. } | Row::Button { key: shown, .. } if shown == key)) {
            continue;
        }
        let retired = id(key);
        if settings.last_focus == Some(retired) {
            settings.last_focus = Some(toggle);
            settings.last_row_index = None;
        }
        if settings.rows_paused == Some(retired) {
            settings.rows_paused = None;
        }
        if settings.pending_step.is_some_and(|(row, _)| row == retired) {
            settings.pending_step = None;
        }
        if focus.current == Some(retired) {
            focus.take_press();
            focus.redirect_direction(toggle);
            settings.last_focus = Some(toggle);
            settings.last_row_index = None;
        }
    }
}

/// Only the real first control in each block owns a heading. Neither an
/// optional charge threshold nor a later battery readout starts a section.
pub(super) fn power_group_heading(row: &Row) -> Option<&'static str> {
    match row {
        Row::Toggle { key, .. } | Row::Choice { key, .. } if key == BATTERY_ROW => Some(t!("Battery")),
        Row::Choice { key, .. } if key == "power-battery-dim" => Some(t!("When on battery and idle")),
        Row::Choice { key, .. } if key == "power-ac-dim" => Some(t!("When plugged in and idle")),
        _ => None,
    }
}

fn power_primary_order(key: &str) -> usize {
    match key {
        "power-show-battery-percentage" => 0,
        "power-charge-limit-enable" => 1,
        "power-charge-limit-pct" => 2,
        "power-battery-dim" => 3,
        "power-battery-saver" => 4,
        "power-battery-sleep" => 5,
        "power-ac-dim" => 6,
        "power-ac-saver" => 7,
        "power-ac-sleep" => 8,
        _ => 9,
    }
}

fn order_power_rows(rows: &mut [Row]) {
    rows.sort_by_key(|row| match row {
        Row::Toggle { key, .. } | Row::Choice { key, .. } => power_primary_order(key),
        _ => 9,
    });
}

// The shared hardware snapshot refreshes every 15 seconds. Bound the
// last-good sample too: an unavailable reader must not publish old battery
// information indefinitely as a current observation.
pub(super) const BATTERY_HEALTH_MAX_AGE: Duration = Duration::from_secs(30);

pub(super) fn battery_health_readback_current(sample: Instant, now: Instant) -> bool {
    now.checked_duration_since(sample).is_some_and(|age| age < BATTERY_HEALTH_MAX_AGE)
}

#[derive(Clone, Copy)]
enum IdleTimer {
    Dim,
    Sleep,
}

impl IdleTimer {
    fn mins(self, source: IdlePowerSource, policy: PowerSleepPolicy) -> u16 {
        let (dim, sleep) = source.timers(policy);
        match self {
            Self::Dim => dim,
            Self::Sleep => sleep,
        }
    }

    fn field(self, source: IdlePowerSource, policy: &mut PowerSleepPolicy) -> &mut u16 {
        match (self, source) {
            (Self::Dim, IdlePowerSource::Ac) => &mut policy.ac_dim_mins,
            (Self::Dim, IdlePowerSource::Battery) => &mut policy.battery_dim_mins,
            (Self::Sleep, IdlePowerSource::Ac) => &mut policy.ac_sleep_mins,
            (Self::Sleep, IdlePowerSource::Battery) => &mut policy.battery_sleep_mins,
        }
    }
}

// This describes the saved schedule, not a hardware completion receipt.
// The runtime evaluates sleep before dimming when both deadlines are due.
fn idle_dim_deadline_note(
    confirmed: Option<PowerSleepPolicy>,
    source: IdlePowerSource,
    lang: i18n::Lang,
) -> Option<&'static str> {
    let (dim, sleep) = source.timers(confirmed?);
    if dim == 0 || sleep == 0 || sleep > dim {
        return None;
    }

    Some(if sleep == dim {
        t!("Same timer. Sleep takes priority.", @lang lang)
    } else {
        t!("Sleep timer ends before dimming.", @lang lang)
    })
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
type IdleLockReadback = Result<native_power::IdleLockScope, native_power::Failure>;

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
#[derive(Default)]
struct IdlePolicyView {
    power: Option<ChargePowerStamp>,
    lock: Option<IdleLockReadback>,
    battery: BatterySourceFence,
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
impl IdlePolicyView {
    fn project(
        boundary: ChargeScope,
        now: Instant,
        power: Option<ChargePowerObservation>,
        lock: Option<(ChargeScope, Instant, IdleLockReadback)>,
    ) -> Self {
        Self {
            power: power
                .filter(|p| p.boundary == boundary && idle_power_fresh(p.requested, now))
                .map(|p| p.stamp),
            // Retain only a negative fence on re-entry (new visit, same
            // wake). The old receipt still cannot authorize any action.
            battery: power
                .filter(|p| p.boundary.wake == boundary.wake)
                .map_or_else(BatterySourceFence::default, |p| p.battery),
            lock: lock
                .filter(|(scope, requested, _)| *scope == boundary && idle_power_fresh(*requested, now))
                .map(|(_, _, lock)| lock),
        }
    }
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
fn idle_policy_readback(f: &Frame, ctx: &egui::Context, gate: &mut ChargeGate) -> IdlePolicyView {
    const PERIOD: Duration = Duration::from_secs(4);
    let requested = Id::unique("aurora_idle_policy_read_requested");
    let lock_result = Id::unique("aurora_idle_policy_lock_read_result");
    #[cfg(test)]
    if synthetic_charge_frames(ctx) {
        return IdlePolicyView { power: Some(gate.scope.power), ..Default::default() };
    }
    gate.scope.power = ChargePowerStamp::default();
    if f.app.demo
        || !client::odin_sway_direct_resolution()
        || std::env::var_os("WAYLAND_DISPLAY").is_none_or(|s| s.is_empty())
        || ["AURORA_ISOLATED_PROBE", "AURORA_MENU_PROBE", "AURORA_WAYLAND_PROBE"]
            .iter()
            .any(|key| std::env::var_os(key).is_some())
    {
        return IdlePolicyView::default();
    }
    if !gate.current() { return IdlePolicyView::default(); }
    let boundary = gate.scope.boundary();
    let now = Instant::now();
    let start = ctx.data_mut(|d| {
        let due = d.get_temp::<(ChargeScope, Instant)>(requested)
            .is_none_or(|(scope, prev)| scope != boundary || now.saturating_duration_since(prev) >= PERIOD);
        if due {
            d.insert_temp(requested, (boundary, now));
        }
        due
    });
    if start {
        let ctx = ctx.clone();
        let gate = gate.clone();
        f.app._rt.spawn(async move {
            if !gate.current() { return; }
            native_power::read_idle_policy(|source| {
                let published = ctx.data_mut(|d| {
                    // Retire old charge proof as soon as the AC provider reports
                    // a change, without waiting for the independent logind read.
                    if !gate.current() || d.get_temp::<(ChargeScope, Instant)>(requested) != Some((boundary, now)) {
                        return false;
                    }
                    let key = ChargePowerObservation::key();
                    let previous = d.get_temp::<ChargePowerObservation>(key);
                    d.insert_temp(key, ChargePowerObservation::observe(previous, boundary, now, Instant::now(), source));
                    true
                });
                if published { ctx.request_repaint(); }
            }, |lock| {
                let published = ctx.data_mut(|d| {
                    if !gate.current() || d.get_temp::<(ChargeScope, Instant)>(requested) != Some((boundary, now)) {
                        return false;
                    }
                    d.insert_temp(lock_result, (boundary, now, lock));
                    true
                });
                if published { ctx.request_repaint(); }
            }).await;
        });
    }
    ctx.request_repaint_after(PERIOD);
    ctx.data(|d| {
        // Both rows retain their individual freshness. Only the exact AC
        // observation used for the source label can authorize the charge row.
        let view = IdlePolicyView::project(boundary, Instant::now(),
            d.get_temp(ChargePowerObservation::key()), d.get_temp(lock_result));
        gate.scope.power = view.power.unwrap_or_default();
        view
    })
}

fn append_idle_policy_readback(out: &mut Vec<Row>, sp: Option<PowerSleepPolicy>, f: &Frame, ctx: &egui::Context, gate: &mut ChargeGate) -> BatterySourceFence {
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    let (source, lock, battery) = {
        use super::super::system::power::{Blocked, Failure};
        let observed = idle_policy_readback(f, ctx, gate);
        let source = match observed.power.map(|power| power.source) {
            None => t!("No fresh AC sensor reading").into(),
            Some(None) => t!("Unknown: no confirmed AC sensor reading").into(),
            Some(Some(source)) => {
                let label = match source {
                    IdlePowerSource::Ac => t!("AC"),
                    IdlePowerSource::Battery => t!("Battery"),
                };
                if let Some(sp) = sp {
                    let (dim, sleep) = source.timers(sp);
                    let dim = format_power_sleep_mins(dim, true);
                    let sleep = format_power_sleep_mins(sleep, false);
                    t!("{label} (configured dim: {dim}; sleep: {sleep})", label = label, dim = dim, sleep = sleep)
                } else { label.into() }
            }
        };
        let lock = match observed.lock {
            Some(Ok(scope)) if scope.idle && scope.sleep => t!("Idle and sleep locks held"),
            Some(Ok(scope)) if scope.idle => t!("Idle lock held; no sleep lock"),
            Some(Ok(scope)) if scope.sleep => t!("Sleep lock held; no idle lock"),
            Some(Ok(_)) => t!("No Aurora keep-awake lock held"),
            Some(Err(Failure::Blocked(Blocked::Timeout))) => t!("Unknown: logind read timed out"),
            Some(Err(Failure::Blocked(Blocked::LoginUnavailable))) => t!("Unknown: logind unavailable"),
            Some(Err(Failure::Blocked(Blocked::NotPermitted) | Failure::NotAuthorized)) =>
                t!("Unknown: logind denied inhibitor readback"),
            Some(Err(_)) => t!("Unknown: logind inhibitor readback failed"),
            None => t!("No fresh logind inhibitor reading"),
        };
        (source, lock, observed.battery)
    };
    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
    let (source, lock, battery) = {
        let _ = (sp, f, ctx, gate);
        (
            t!("Unavailable on this platform").to_string(),
            t!("Unavailable on this platform"),
            BatterySourceFence::default(),
        )
    };
    out.push(Row::Info { label: t!("Power source").into(), value: source });
    out.push(Row::Info { label: t!("Sleep inhibition").into(), value: lock.into() });
    battery
}

fn sleep_edit_current(bp: &BigPicture, ctx: &egui::Context, prefs: PowerPreferenceReadback, expected: PowerSleepPolicy) -> bool {
    if bp.page_focus_epoch != prefs.visit || bp.page() != Page::Settings || bp.settings.section != super::POWER
        || bp.settings.power_sleep_policy.sanitized() != expected {
        return false;
    }
    let now = power_now(ctx);
    let wake = super::system::current_wake_epoch();
    ctx.data(|d| {
        let Some(readback) = d.get_temp::<PowerPreferenceReadback>(preference_key()) else { return false; };
        readback.wake == wake && readback.same_sleep(prefs) && readback.sleep == Some(expected)
            && d.get_temp::<PowerPreferenceIo>(power_io_key()).is_some_and(|io|
                io.sleep_readback_live(readback.sampled, now))
    })
}

fn read_sleep_pref(path: &std::path::Path) -> std::io::Result<Option<PowerSleepPolicy>> {
    PowerSleepPolicy::read_preference(path)
}

fn bump_sleep_preference_revision(d: &mut egui::util::IdTypeMap) {
    let key = Id::unique(display_ergonomics::POWER_SLEEP_POLICY_REV_CTX_KEY);
    let next = d.get_temp::<u64>(key).unwrap_or(0).wrapping_add(1);
    d.insert_temp(key, next);
}

#[cfg(test)]
fn publish_sleep_preference_with(
    current: &mut PowerSleepPolicy,
    proposed: PowerSleepPolicy,
    ctx: &egui::Context,
    save: impl FnOnce(&PowerSleepPolicy) -> std::io::Result<PowerSleepPolicy>,
) -> bool {
    let proposed = proposed.sanitized();
    let saved = match save(&proposed) {
        Ok(saved) => saved.sanitized(),
        Err(err) => {
            let reason = match err.kind() {
                std::io::ErrorKind::PermissionDenied => t!("Permission denied"),
                _ => t!("Sleep preference write not confirmed"),
            };
            ctx.data_mut(|d| d.insert_temp(Id::unique(SLEEP_SAVE_ERROR), reason.to_string()));
            return false;
        }
    };
    *current = saved;
    ctx.data_mut(|d| {
        d.remove::<String>(Id::unique(SLEEP_SAVE_ERROR));
        bump_sleep_preference_revision(d);
    });
    true
}

#[cfg(test)]
mod a04_idle_preference_tests {
    use super::*;

    // Keep the large constructor return slots in their own frames. A Box
    // in the caller alone would still materialize the value there in debug
    // ARM64 builds; the non-inlined constructors return only the pointer.
    #[inline(never)]
    fn boxed_power_fixture_app(ctx: &egui::Context) -> Box<crate::app::SteamApp> {
        let cc = eframe::CreationContext::_new_kittest(ctx.clone());
        Box::new(crate::app::SteamApp::new(&cc, None))
    }

    #[inline(never)]
    fn boxed_power_fixture_page() -> Box<BigPicture> {
        Box::new(BigPicture::default())
    }

    // Box::new(make()) can reserve a T-sized return slot on the debug
    // test stack *while make is running*. SteamApp itself contains a
    // BigPicture. Put the initialized local across an await in a pinned
    // heap frame instead. Keep packing the still-uninitialized frame out
    // of the poller: any debug staging space there is gone before make().
    #[inline(never)]
    fn power_fixture_frame<T>(
        make: impl FnOnce() -> T,
        visit: impl FnOnce(&mut T),
    ) -> std::pin::Pin<Box<impl std::future::Future<Output = ()>>> {
        Box::pin(async move {
            let mut value = make();
            std::future::ready(()).await;
            visit(&mut value);
        })
    }

    fn with_power_fixture<T>(make: impl FnOnce() -> T, visit: impl FnOnce(&mut T)) {
        use std::future::Future;
        use std::task::{Context, Waker};
        let mut frame = power_fixture_frame(make, visit);
        // The only await is already ready. No executor, thread, wait or
        // new stack; all the real UI work runs synchronously on this one.
        assert!(frame.as_mut().poll(&mut Context::from_waker(Waker::noop())).is_ready());
    }

    #[test]
    fn m53w_unconfirmed_edit_retires_only_its_saved_witness_and_requires_fresh_read() {
        let at = Instant::now();
        let charge = armada_power::ChargeLimitPolicy { enabled: true, threshold_pct: 80 };
        let sleep = PowerSleepPolicy { ac_sleep_mins: 15, battery_sleep_mins: 5, ..Default::default() };
        for edit_charge in [true, false] {
            for source in [IdlePowerSource::Ac, IdlePowerSource::Battery] {
                let ctx = egui::Context::default();
                let scope = ChargeScope { visit: 7, wake: 3, input: None,
                    power: ChargePowerStamp { revision: 4, source: Some(source) } };
                let old = PowerPreferenceReadback {
                    visit: scope.visit, wake: scope.wake, sampled: at,
                    charge_revision: 5, sleep_revision: 7, charge: Some(charge), sleep: Some(sleep),
                };
                let mut io = PowerPreferenceIo::default();
                assert!(io.present(Some(scope.boundary()), 1));
                io.charge_confirmed_at = Some(at);
                io.sleep_readback_at = Some(at);
                let old_authority = io.charge_authority;
                let work = if edit_charge {
                    PowerPreferenceWork::Charge { before: charge, after: adjust_charge_threshold(charge, 1).unwrap(),
                        scope, apply: None }
                } else {
                    let next = sleep_timeout_selection(sleep, source, IdleTimer::Sleep, ChoiceChange::Step(1)).unwrap();
                    PowerPreferenceWork::Sleep { before: sleep, after: next }
                };
                let ticket = io.start(work, at).unwrap();
                assert!(io.start(PowerPreferenceWork::Read, at).is_none());
                assert!(io.complete(ticket.id, PowerPreferenceResult::Unconfirmed));
                let (ticket, terminal) = io.take(at, 1).unwrap();
                assert!(matches!(terminal, PowerPreferenceResult::Unconfirmed));
                let mut observed = old;
                ctx.data_mut(|d| retire_unconfirmed_power_preference(&ticket.work, scope, &mut observed, old, &mut io, d));
                observed.revise_from(Some(old));
                if edit_charge {
                    assert_eq!(observed.charge, None, "unobserved save cannot preserve the old displayed percentage");
                    assert_eq!(observed.sleep, old.sleep);
                    assert_eq!(observed.sleep_revision, old.sleep_revision);
                    assert_ne!(observed.charge_revision, old.charge_revision);
                    assert!(io.charge_confirmed_at.is_none() && io.charge_follow.is_none());
                    assert_eq!(io.sleep_readback_at, Some(at));
                    assert_ne!(io.charge_authority, old_authority);
                    let failure = ctx.data(|d| d.get_temp::<ChargeSaveFailure>(Id::unique(CHARGE_SAVE_ERROR))).expect("explicit write-not-confirmed");
                    assert!(failure.is_current(scope, observed, true));
                    assert!(!failure.is_current(scope, old, true));
                } else {
                    assert_eq!(observed.sleep, None, "unobserved sleep write must not reuse old minutes");
                    assert_eq!(observed.charge, old.charge);
                    assert_eq!(observed.charge_revision, old.charge_revision);
                    assert_ne!(observed.sleep_revision, old.sleep_revision);
                    assert_eq!(io.failure, Some(PowerPreferenceFailure::Sleep(std::io::ErrorKind::Other)));
                    assert!(io.sleep_readback_at.is_none());
                    assert_eq!(io.charge_confirmed_at, Some(at));
                    assert_eq!(io.charge_authority, old_authority);
                }
                // Equal numbers in a later confirmed read must get fresh
                // identity, not reactivate an old step, selection or failure.
                let read = io.start(PowerPreferenceWork::Read, at).unwrap();
                assert!(!io.complete(ticket.id, PowerPreferenceResult::Unconfirmed));
                assert!(io.complete(read.id, PowerPreferenceResult::Read {charge:Some(charge),sleep:Some(sleep),battery_known:true}));
                let (_, result) = io.take(at, 1).unwrap();
                let PowerPreferenceResult::Read { charge, sleep, .. } = result else { unreachable!() };
                let missing = observed;
                observed.charge = charge;
                observed.sleep = sleep;
                observed.revise_from(Some(missing));
                if edit_charge {
                    assert!(!observed.same_charge(old));
                    assert!(observed.same_sleep(old));
                    assert!(!ctx.data(|d| d.get_temp::<ChargeSaveFailure>(Id::unique(CHARGE_SAVE_ERROR))).unwrap()
                        .is_current(scope, observed, true));
                } else {
                    assert!(!observed.same_sleep(old));
                    assert!(observed.same_charge(old));
                }
                // A new source/wake/page cannot inherit even a still-held
                // old terminal or the last same-number readback.
                let wake_scope = ChargeScope { wake: scope.wake + 1, ..scope };
                let old_ticket = io.start(if edit_charge {
                    PowerPreferenceWork::Charge { before: charge.unwrap(), after: adjust_charge_threshold(charge.unwrap(), -1).unwrap(), scope, apply: None }
                } else {
                    let before = sleep.unwrap();
                    PowerPreferenceWork::Sleep { before, after: sleep_timeout_selection(before, source, IdleTimer::Sleep, ChoiceChange::Step(-1)).unwrap() }
                }, at).unwrap();
                assert!(io.present(Some(wake_scope.boundary()), 2));
                assert!(io.complete(old_ticket.id, PowerPreferenceResult::Unconfirmed));
                assert!(io.take(at, 2).is_none());
                assert!(io.failure.is_none());
            }
        }
    }


    #[test]
    fn w53_power_settings_blocked_preference_io_leaves_frames_live_and_retires_old_receipts() {
        use std::sync::mpsc;
        let ctx = egui::Context::default();
        let at = Instant::now();
        let boundary = ChargeScope { visit: 9, wake: 2, input: None, power: ChargePowerStamp::default() };
        let before = PowerSleepPolicy { ac_dim_mins: 10, battery_dim_mins: 15, ..Default::default() };
        let after = PowerSleepPolicy { ac_dim_mins: 30, ..before };
        let mut io = PowerPreferenceIo::default();
        assert!(io.present(Some(boundary), 1));
        let ticket = io.start(PowerPreferenceWork::Sleep { before, after }, at).unwrap();
        let original_view = ticket.view;
        ctx.data_mut(|d| d.insert_temp(power_io_key(), io));
        let (release, blocked) = mpsc::sync_channel(0);
        let (finished, done) = mpsc::channel();
        std::thread::scope(|threads| {
            let worker = ctx.clone();
            threads.spawn(move || {
                if blocked.recv_timeout(Duration::from_secs(2)).is_ok() {
                    complete_power_preference(&worker, ticket.id, PowerPreferenceResult::Sleep {
                        observed: Some(after), error: Some(std::io::ErrorKind::PermissionDenied),
                    });
                    let _ = finished.send(());
                }
            });
            // The injected worker has not returned. The real page mailbox
            // can still process frames, leave, and enter a fresh visit.
            ctx.data_mut(|d| {
                let mut io = d.get_temp::<PowerPreferenceIo>(power_io_key()).unwrap();
                assert!(!io.present(Some(boundary), 2));
                assert!(io.take(at, 2).is_none());
                assert!(io.start(PowerPreferenceWork::Sleep { before, after }, at).is_none());
                assert!(io.present(None, 3));
                assert!(io.present(Some(boundary), 4));
                assert!(!io.view_live(original_view, 4), "old pending work has no presentation in this visit");
                assert!(io.pending.as_ref().is_some_and(|old| !io.accepts(old, at, 4)));
                assert!(io.start(PowerPreferenceWork::Read, at).is_none());
                d.insert_temp(power_io_key(), io);
            });
            release.send(()).unwrap();
            done.recv_timeout(Duration::from_secs(2)).unwrap();
            ctx.data_mut(|d| {
                let mut io = d.get_temp::<PowerPreferenceIo>(power_io_key()).unwrap();
                assert!(io.take(at, 4).is_none());
                assert!(io.failure.is_none());
                assert!(io.pending.is_none());
                let read = io.start(PowerPreferenceWork::Read, at).unwrap();
                assert!(io.complete(read.id, PowerPreferenceResult::Read {
                    charge: None, sleep: Some(after), battery_known: false,
                }));
                let (_, result) = io.take(at, 4).unwrap();
                let PowerPreferenceResult::Read { sleep: Some(policy), .. } = result else { unreachable!() };
                assert_eq!((policy.ac_dim_mins, policy.battery_dim_mins), (30, 15));
                let next = io.start(PowerPreferenceWork::Sleep { before: after, after: before }, at).unwrap();
                let overdue = at + POWER_PREFERENCE_LEASE;
                assert!(!io.accepts(&next, overdue, 4));
                assert!(io.start(PowerPreferenceWork::Read, overdue).is_none());
                assert!(!io.complete(read.id, PowerPreferenceResult::Unconfirmed));
                assert!(io.complete(next.id, PowerPreferenceResult::Unconfirmed));
                assert!(io.take(overdue, 4).is_none());
                assert!(io.start(PowerPreferenceWork::Read, overdue).is_some());
            });
        });
    }

    #[test]
    fn w53_power_idle_picker_survives_same_scope_passive_refresh() {
        const CHILD: &str = "AURORA_POWER_IDLE_REVIEW_FIXTURE";
        const DONE: &str = "w53-power-idle-review-offline-fixture-finished";
        if std::env::var_os(CHILD).is_none() {
            let thread = std::thread::current();
            let exact = thread.name().expect("named Rust test");
            let out = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", exact, "--nocapture", "--skip", "--demo", "--skip", "--no-local",
                    "--skip", "--no-auto-login"])
                .env(CHILD, "1").output().expect("launch isolated power fixture");
            let stdout = String::from_utf8_lossy(&out.stdout);
            assert!(out.status.success() && stdout.contains(DONE), "{stdout}\n{}", String::from_utf8_lossy(&out.stderr));
            return;
        }
        let _profile = client::store::begin_demo_preview(std::env::args_os()).unwrap().expect("private preview profile");
        store::disable_for_preview().unwrap();
        let ctx = egui::Context::default();
        ctx.options_mut(|o| o.max_passes = 1.try_into().unwrap());
        with_power_fixture(
            || crate::app::SteamApp::new(&eframe::CreationContext::_new_kittest(ctx.clone()), None),
            |app| run_idle_picker_cases(&ctx, app),
        );
        println!("{DONE}");
    }

    #[inline(never)]
    fn run_idle_picker_cases(ctx: &egui::Context, app: &mut crate::app::SteamApp) {
        let mut textures = crate::test_textures::FrameTextures::default();
        assert!(app.demo);
        let start = Instant::now();
        let mut lane = 0;
        for lang in [i18n::Lang::English, i18n::Lang::SimplifiedChinese] {
            i18n::set_language(lang);
            for (scale, key, source, timer) in [
                (1.0, "power-ac-sleep", IdlePowerSource::Ac, IdleTimer::Sleep),
                (1.5, "power-battery-dim", IdlePowerSource::Battery, IdleTimer::Dim),
            ] {
                for case in ["same", "touch", "back", "changed", "read-error", "no-receipt", "expired", "unplugged",
                    "late-save-failure", "late-save-success"] {
                    lane += 1;
                    with_power_fixture(BigPicture::default, |bp| {
                        exercise_idle_picker_case(
                            ctx, &mut textures, app, bp, start, lane as u64 * 20_000,
                            lang, scale, key, source, timer, case,
                        );
                    });
                }
            }
        }
    }

    // A single independent slider/focus/mailbox scenario per frame, while
    // retaining exactly one Context, app and texture consumer for the loop.
    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    fn exercise_idle_picker_case(ctx: &egui::Context, textures: &mut crate::test_textures::FrameTextures,
        app: &mut crate::app::SteamApp, bp: &mut BigPicture, start: Instant, offset: u64, lang: i18n::Lang,
        scale: f32, key: &'static str, source: IdlePowerSource, timer: IdleTimer, case: &'static str) {
        use super::super::dropdowns::{capture_settings_dropdown, restore_listed_choice, route_listed_setting_row};
        use crate::bigpicture::Press;
        let at = |ms| start + Duration::from_millis(offset + ms);
        let secs = |ms| (offset + ms) as f64 / 1000.0;
        assert!(bp.stack.is_empty() && !bp.settings.listed_dropdown.is_open(),
            "an earlier case must not carry a selector into this fresh Settings visit");
        bp.open_settings_at(POWER, secs(0));
        apply_live_skin_with_path(&ctx, &mut bp.settings, ActiveSkin::SteamGameMode, None);
        bp.sync_skin_with_ctx(&ctx);
        // Keep the generic platform probe out of this fixture. All
        // preference results enter the production mailbox below.
        let (_hardware_keepalive, rx) = std::sync::mpsc::channel();
        bp.settings.hw_rx = Some(rx);
        let mut before = PowerSleepPolicy {
            ac_dim_mins: 15, battery_dim_mins: 5, ac_sleep_mins: 5,
            battery_sleep_mins: 30, ..Default::default()
        };
        before = before.sanitized();
        assert_eq!(timer.mins(source, before), 5);
        let initial_frame = ctx.cumulative_frame_nr();
        let scope = ChargeGate::capture(&ctx, bp.page_focus_epoch).scope.boundary();
        let ac = ChargePowerStamp { revision: 1, source: Some(IdlePowerSource::Ac) };
        let power_stamp = |stamp| ctx.data_mut(|d| d.insert_temp(
            ChargePowerObservation::key(), ChargePowerObservation {
                boundary: scope, requested: Instant::now(), stamp, battery: BatterySourceFence::default(),
            }));
        power_stamp(ac);
        ctx.data_mut(|d| {
            let mut io = PowerPreferenceIo::default();
            io.present(Some(scope), initial_frame);
            io.last_read = Some(at(0));
            d.insert_temp(power_io_key(), io);
            d.insert_temp(preference_key(), PowerPreferenceReadback {
                visit: scope.visit, wake: scope.wake, sampled: at(0),
                charge_revision: 1, sleep_revision: 1, charge: None, sleep: Some(before),
            });
        });
        let row = Id::unique(("bp-set-row", POWER, key));
        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(460.0, 305.0));
        let mut drive = |bp: &mut BigPicture, ms, open, mut presses: Vec<(Press, bool)>, events| {
            ctx.data_mut(|d| d.insert_temp(Id::unique("w53-charge-follow-test-clock"), at(ms)));
            let mut effect = false;
            let initial = ms == 20;
            let lost_read = ms == 3_020 && matches!(case, "read-error" | "no-receipt");
            let mut dim_rows = [None, None];
            let mut output = ctx.run_ui(egui::RawInput {
                screen_rect: Some(screen), time: Some(secs(ms)), events, focused: true, ..Default::default()
            }, |ui| {
                let input = capture_settings_dropdown(bp, &ctx, &mut presses, true, true);
                let mut actions = Vec::new();
                let mut f = Frame { app: &mut *app, actions: &mut actions, t: ui::Theme::default(),
                    s: scale, view: screen, pad: 24.0, now: secs(ms), x: false, y: false,
                    lt: false, rt: false, lb: false, rb: false, start: false, stick_scroll: 0.0 };
                let mut rows = power_rows(bp, &mut f, &ctx);
                if initial || lost_read {
                    dim_rows = ["power-ac-dim", "power-battery-dim"].map(|timer_key| {
                        rows.iter().find_map(|row| match row {
                            Row::Choice { key, note, value, .. } if key == timer_key =>
                                Some((note.clone(), value.clone())),
                            _ => None,
                        })
                    });
                }
                let i = rows.iter().position(|r| matches!(r, Row::Choice { key: actual, .. } if *actual == key))
                    .expect("real idle row");
                let Row::Choice { label, value, step, .. } = rows.remove(i) else { unreachable!() };
                route_listed_setting_row(bp, &ctx, row, &label, &value, true, open, step);
                if let Some((section, from, choice)) = bp.settings.listed_dropdown.draw(ui, screen, scale, &input, None) {
                    assert_eq!((section, from), (POWER, row));
                    restore_listed_choice(bp, section, from);
                    if let Some((step, index)) = choice {
                        effect = true;
                        (step.run)(bp, &mut f, &ctx, ChoiceChange::Pick(index));
                    }
                }
                assert!(actions.is_empty());
            });
            textures.finish(&mut output);
            if initial {
                assert_eq!(dim_rows, [
                    Some((idle_dim_deadline_note(Some(before), IdlePowerSource::Ac, lang)
                        .expect("AC sleep precedes dimming").into(), format_idle_timeout_mins(15))),
                    Some((t!("Dim display brightness after inactivity while on battery.").into(),
                        format_idle_timeout_mins(5))),
                ]);
            } else if lost_read {
                assert_eq!(dim_rows, std::array::from_fn(|_| {
                    Some((t!("Sleep preference could not be read").into(), t!("Unknown").into()))
                }), "both lanes must discard old deadline evidence");
            }
            effect
        };
        let pending = || ctx.data(|d| d.get_temp::<PowerPreferenceIo>(power_io_key()))
            .and_then(|io| io.pending);
        let readback = |policy| PowerPreferenceResult::Read { sleep: policy, charge: None, battery_known: false };
        let a = || vec![(Press::A, false)];

        assert!(!drive(bp, 20, true, vec![], vec![]));
        assert!(!drive(bp, 200, false, vec![], vec![]));
        let saved_focus = bp.settings.listed_dropdown.focus.current;
        if matches!(case, "late-save-failure" | "late-save-success") {
            assert!(!drive(bp, 230, false, vec![(Press::Move(Dir::Up), false)], vec![]));
            assert!(!drive(bp, 600, false, vec![], vec![]));
            assert!(drive(bp, 2_900, false, a(), vec![]));
            let save = pending().expect("one Never/Disabled save");
            let mut disabled = before;
            *timer.field(source, &mut disabled) = 0;
            assert!(matches!(&save.work, PowerPreferenceWork::Sleep { before: old, after }
                if *old == before && *after == disabled));
            let error = (case == "late-save-failure").then_some(std::io::ErrorKind::PermissionDenied);
            let actual = if error.is_some() { before } else { disabled };
            complete_power_preference(&ctx, save.id, PowerPreferenceResult::Sleep {
                observed: Some(actual), error,
            });
            for ms in [6_020, 6_040] {
                assert!(!drive(bp, ms, false, vec![], vec![]));
                assert_eq!(preference_readback(ctx).unwrap().sleep, Some(actual));
                assert_eq!(bp.settings.power_sleep_policy, actual);
                assert!(bp.settings.power_sleep_loaded);
                assert_eq!(ctx.data(|d| d.get_temp::<PowerPreferenceIo>(power_io_key()).unwrap().failure),
                    error.map(PowerPreferenceFailure::Sleep));
                assert!(pending().is_none());
            }
            assert!(!drive(bp, 6_060, true, vec![], vec![]));
            assert!(bp.settings.listed_dropdown.is_open(), "fresh readback can open a new selector");
            assert!(!drive(bp, 6_080, false, vec![(Press::B, false)], vec![]));
            assert!(!bp.settings.listed_dropdown.is_open());
            assert_eq!((bp.focus.current, bp.settings.last_focus), (Some(row), Some(row)));
            return;
        }
        assert!(!drive(bp, 230, false, vec![(Press::Move(Dir::Down), false)], vec![]));
        assert!(!drive(bp, 600, false, vec![], vec![]));
        let focus = bp.settings.listed_dropdown.focus.current.expect("candidate after Down");
        let origin = bp.settings.listed_dropdown.opened.as_ref().unwrap().clone();
        assert_eq!(origin.0.options.entries[2].0.split(':').next(), Some("10"));
        assert_ne!(Some(focus), saved_focus);
        let position = bp.settings.listed_dropdown.focus.focused().expect("candidate geometry").0.center();
        assert!(screen.contains(position));
        assert!(pending().is_none());

        // At 3s the production page starts its own passive Read.
        // A is consumed with no pick; the exact origin/focus survives.
        assert!(!drive(bp, 3_000, false, a(), vec![]));
        let read = pending().expect("scheduled preference read");
        assert!(matches!(&read.work, PowerPreferenceWork::Read));
        assert_eq!(bp.settings.listed_dropdown.opened.as_ref(), Some(&origin));
        assert_eq!(bp.settings.listed_dropdown.focus.current, Some(focus));
        if case == "back" {
            assert!(!drive(bp, 3_020, false, vec![(Press::A, false), (Press::B, false)], vec![]));
            assert_eq!((bp.focus.current, bp.settings.last_focus), (Some(row), Some(row)));
            assert!(!bp.settings.listed_dropdown.is_open());
            assert_eq!(pending().unwrap().id, read.id);
            return;
        }
        if case == "same" || case == "touch" {
            let pos = if case == "same" {
                // Mouse wheel remains attached to this real modal
                // during the read; its offset survives the receipt.
                let wheel = egui::Event::MouseWheel { unit: egui::MouseWheelUnit::Point,
                    delta: vec2(0.0, -8.0), phase: egui::TouchPhase::Move,
                    source: egui::MouseWheelSource::Wheel, modifiers: egui::Modifiers::NONE };
                assert!(!drive(bp, 3_010, false, vec![], vec![
                    egui::Event::PointerMoved(position), wheel,
                ]));
                let moved = bp.settings.listed_dropdown.focus.focused().unwrap().0.center();
                assert!(moved.y < position.y);
                // Undo the small scroll so the candidate is fully
                // selectable at both compact interface scales.
                let undo = egui::Event::MouseWheel { unit: egui::MouseWheelUnit::Point,
                    delta: vec2(0.0, 8.0), phase: egui::TouchPhase::Move,
                    source: egui::MouseWheelSource::Wheel, modifiers: egui::Modifiers::NONE };
                assert!(!drive(bp, 3_020, false, vec![], vec![undo]));
                bp.settings.listed_dropdown.focus.focused().unwrap().0.center()
            } else { position };
            let touch = |pressed| vec![
                egui::Event::Touch { device_id: egui::TouchDeviceId(1), id: egui::TouchId(1),
                    phase: if pressed { egui::TouchPhase::Start } else { egui::TouchPhase::End }, pos, force: None },
                egui::Event::PointerMoved(pos),
                egui::Event::PointerButton { pos, button: egui::PointerButton::Primary,
                    pressed, modifiers: egui::Modifiers::NONE },
            ];
            if case == "touch" {
                assert!(!drive(bp, 3_020, false, vec![], touch(true)));
            }
            assert_eq!(pending().unwrap().id, read.id);
            complete_power_preference(&ctx, read.id, readback(Some(before)));
            assert!(!drive(bp, 3_040, false, a(), vec![])); // same batch as the first ready read
            if case == "touch" {
                assert!(!drive(bp, 3_060, false, vec![], touch(false))); // old release
            }
            assert_eq!(bp.settings.listed_dropdown.opened.as_ref(), Some(&origin));
            assert_eq!(bp.settings.listed_dropdown.focus.current, Some(focus));
            assert_eq!(bp.settings.listed_dropdown.focus.focused().unwrap().0.center(), pos);
            assert!(pending().is_none());
            assert!(!drive(bp, 3_080, false, vec![], vec![]));
            assert!(drive(bp, 3_100, false, a(), vec![])); // distinct new confirmation
            assert!(!bp.settings.listed_dropdown.is_open());
            assert_eq!((bp.focus.current, bp.settings.last_focus), (Some(row), Some(row)));
            let mut expected = before;
            *timer.field(source, &mut expected) = 10;
            let save = pending().expect("one selected-field mail");
            assert!(matches!(&save.work, PowerPreferenceWork::Sleep { before: old, after }
                if *old == before && *after == expected));
            complete_power_preference(&ctx, save.id, PowerPreferenceResult::Sleep {
                observed: Some(before), error: Some(std::io::ErrorKind::PermissionDenied),
            });
            assert!(!drive(bp, 3_120, false, vec![], vec![]));
            assert_eq!(bp.settings.power_sleep_policy, before);
            assert!(pending().is_none());
            assert!(!bp.settings.listed_dropdown.is_open());
            return;
        }

        let next = match case {
            "changed" => {
                let mut changed = before;
                *timer.field(source, &mut changed) = 30;
                complete_power_preference(&ctx, read.id, readback(Some(changed)));
                3_020
            }
            "read-error" => { complete_power_preference(&ctx, read.id, readback(None)); 3_020 }
            "no-receipt" => { complete_power_preference(&ctx, read.id, PowerPreferenceResult::Unconfirmed); 3_020 }
            "expired" => 6_000,
            "unplugged" => {
                power_stamp(ChargePowerStamp { revision: 2, source: Some(IdlePowerSource::Battery) });
                3_020
            }
            _ => unreachable!(),
        };
        assert!(!drive(bp, next, false, a(), vec![]));
        assert!(!bp.settings.listed_dropdown.is_open(), "{lang:?} {key} {case}");
        assert_eq!((bp.focus.current, bp.settings.last_focus), (Some(row), Some(row)));
        assert!(pending().is_none_or(|ticket| matches!(ticket.work, PowerPreferenceWork::Read)));
    }

    // Offline only. The production row effects enter launch_power_preference's
    // test mailbox, never a worker, device, real account, or real config file.
    #[derive(Default)]
    struct PowerPaint {
        button: String,
        note: String,
        on: Option<bool>,
        editable: bool,
        unknown: bool,
        battery_failure: bool,
        charge_on: Option<bool>,
        charge_unknown: bool,
        threshold: Option<(String, Option<f32>)>,
        recovery: Option<String>,
        hardware: String,
        charge_receipt: bool,
        charge_save_failure: bool,
        unknown_timers: usize,
        picked: bool,
        point: Option<egui::Pos2>,
    }

    #[allow(clippy::too_many_arguments)]
    fn paint_power_control(ctx: &egui::Context, app: &mut crate::app::SteamApp, bp: &mut BigPicture,
        key: &'static str, scale: f32, clip_inset: f32, events: Vec<egui::Event>, confirm: bool) -> PowerPaint {
        paint_power_control_in(ctx, app, bp, key, scale, clip_inset, events, confirm, (960., Some(scale)))
    }

    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    fn paint_power_control_in(ctx: &egui::Context, app: &mut crate::app::SteamApp, bp: &mut BigPicture,
        key: &'static str, scale: f32, clip_inset: f32, events: Vec<egui::Event>, confirm: bool,
        (screen_width, page_scale): (f32, Option<f32>)) -> PowerPaint {
        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(screen_width, 720.0));
        let area = screen.shrink(16.0);
        let width = screen_width - 120.0;
        let id = Id::unique(("bp-set-row", POWER, key));
        let mut paint = PowerPaint::default();
        let mut confirm = confirm;
        let mut out = ctx.run_ui(egui::RawInput { focused: true, screen_rect: Some(screen),
            events, ..Default::default() }, |ui| {
            bp.focus.current = Some(id);
            bp.focus.begin(ui, None, std::mem::take(&mut confirm));
            let mut actions = Vec::new();
            let mut f = Frame { app: &mut *app, actions: &mut actions, t: ui::Theme::default(), s: scale,
                view: screen, pad: 24.0, now: 1.0, x: false, y: false, lt: false, rt: false,
                lb: false, rb: false, start: false, stick_scroll: 0.0 };
            let mut rows = power_rows(bp, &mut f, ctx);
            paint.battery_failure = rows.iter().any(|r| matches!(r, Row::Info { label, value }
                if label == t!("Show battery percentage") && value == t!("Preference was not saved")));
            let is_battery = |r: &Row| matches!(r, Row::Choice { key, .. } | Row::Toggle { key, .. }
                if key == BATTERY_ROW);
            assert!(rows.first().is_some_and(|r| is_battery(r) && power_group_heading(r) == Some(t!("Battery"))));
            assert_eq!(rows.iter().filter(|r| is_battery(r)).count(), 1, "one stable battery slot");
            for row in &rows {
                match row {
                    Row::Toggle { key, on, .. } if key == CHARGE_ENABLE_ROW => paint.charge_on = Some(*on),
                    Row::Choice { key, value, slider_fraction: None, at_start: true, at_end: true, step, .. }
                        if value == t!("Unknown") && step.menu.is_none() => {
                        if key == CHARGE_ENABLE_ROW { paint.charge_unknown = true; }
                        if matches!(key.as_str(), "power-ac-dim" | "power-ac-sleep" | "power-battery-dim" | "power-battery-sleep") {
                            paint.unknown_timers += 1;
                        }
                    }
                    Row::Button { key, label, .. } if key == CHARGE_RECOVERY_ROW => paint.recovery = Some(label.clone()),
                    Row::Info { label, value } if label == t!("Charge limit (current hardware reading)") => paint.hardware = value.clone(),
                    Row::Info { label, .. } if label == t!("Charge limit request") => paint.charge_receipt = true,
                    Row::Info { label, value } if label == t!("Battery charge limit")
                        && value == t!("Charge limit preference write not confirmed") => paint.charge_save_failure = true,
                    _ => {}
                }
                if let Row::Choice { key, value, slider_fraction, .. } = row && key == CHARGE_THRESHOLD_ROW_KEY {
                    paint.threshold = Some((value.clone(), *slider_fraction));
                }
            }
            // Feed the actual row and its original closure to its actual painter.
            // Isolate it from unrelated dynamic hardware readout heights.
            rows.retain(|r| matches!(r, Row::Choice { key: k, .. } | Row::Toggle { key: k, .. }
                | Row::Button { key: k, .. } if k == key));
            match rows.first() {
                Some(Row::Toggle { on, enabled, note, .. }) => {
                    paint.on = Some(*on); paint.editable = *enabled; paint.note = note.clone();
                }
                Some(Row::Choice { value, at_start: true, at_end: true, step, .. }) => {
                    paint.unknown = value == t!("Unknown") && step.menu.is_none();
                }
                Some(Row::Button { label, .. }) => { paint.button = label.clone(); paint.editable = true; }
                _ => {}
            }
            let pass = SettingsRowPass { area, rows_top: 36.0, x: 40.0, width,
                header_scrolls: false, reduced_motion: true, steam_skin: true, steam_launcher: true,
                launcher_page_scale: page_scale, reference: None, gap_style: None, gap_group: None,
                gap2: false, gap2_system: false, gap7_screen: false, gap8_downloads: false,
                gap1b_cards: false, gap19_security: false, download_unit: None, controller_inventory: false,
                visible_controller_cards: 0, gap18_inventory: false, gap18_advanced: false,
                security_grouped: false, security_more_open: false, security_more_id: Id::NULL,
                skin_overlay: false, dir: None };
            let body = dropdowns::W21BodyInput { native: true, active: true, direction: None, scrolling: false,
                clip: area.shrink(clip_inset), reveal: std::cell::Cell::new(None) };
            let rendered = pass.render(bp, ui, &mut f, rows, &body);
            paint.point = rendered.rendered_rows.iter().find(|(row, _, _)| *row == id)
                .map(|(_, top, bottom)| pos2(40.0 + width * 0.5, 36.0 + (top + bottom) * 0.5));
            assert!(rendered.picked_step.is_none(), "ordinary or Unknown row is never an adjustable choice");
            if let Some(act) = rendered.picked {
                let Act::Effect(invoke) = act else { panic!("not the original power effect") };
                assert!(!paint.picked, "same input was dispatched twice");
                paint.picked = true;
                invoke(bp, &mut f, ctx);
            }
            assert!(actions.is_empty(), "retired touch must not become a locked-row toast");
            bp.focus.end(&[], nav_id(POWER));
        });
        crate::test_textures::finish_frame(ctx, &mut out);
        paint
    }

    fn seed_power_contacts(ctx: &egui::Context, bp: &BigPicture, at: Instant, retry: bool) {
        let boundary = ChargeGate::capture(ctx, bp.page_focus_epoch).scope.boundary();
        ctx.data_mut(|d| d.insert_temp(ChargePowerObservation::key(), ChargePowerObservation {
            boundary, requested: Instant::now(),
            stamp: ChargePowerStamp { revision: 1, source: Some(IdlePowerSource::Ac) },
            battery: BatterySourceFence::default(),
        }));
        let scope = ChargeGate::capture(ctx, bp.page_focus_epoch).scope;
        let frame = ctx.cumulative_frame_nr();
        let epoch = CHARGE_REQUEST.load(std::sync::atomic::Ordering::Acquire);
        let cap = armada_power::ChargeCapability::for_test(1, 85);
        let policy = armada_power::ChargeLimitPolicy { enabled: true, threshold_pct: 80 };
        let prefs = PowerPreferenceReadback { visit: scope.visit, wake: scope.wake, sampled: at,
            charge_revision: 1, sleep_revision: 1, charge: Some(policy), sleep: Some(Default::default()) };
        ctx.data_mut(|d| {
            d.insert_temp(Id::unique("w53-charge-follow-test-clock"), at);
            let mut io = PowerPreferenceIo::default();
            io.present(Some(scope.boundary()), frame);
            io.last_read = Some(at);
            d.insert_temp(power_io_key(), io);
            d.insert_temp(preference_key(), prefs);
            d.insert_temp(cap_key(), ChargeProbeMemo { scope, ticket: epoch, request: at, running: false,
                observed: Some((at, armada_power::ChargeSettingsProbe::without_status(
                    armada_power::ChargeProbe::Writable(cap.clone())))) });
            d.remove::<ChargeJournal>(journal_key());
            if retry {
                d.insert_temp(journal_key(), ChargeJournal { scope, saved: prefs,
                    request: armada_power::ChargeRequest { ticket: epoch, before: cap, policy },
                    result: Some(armada_power::ChargeResult::Unconfirmed(Some(85))),
                    evidence: Default::default() });
            }
        });
    }

    // A paint can already own a read. Never clear a pending worker or consume its inbox.
    fn fixture_read(ctx: &egui::Context, bp: &BigPicture, at: Instant, stage: &str) -> Result<u64, &'static str> {
        let gate = ChargeGate::capture(ctx, bp.page_focus_epoch);
        let frame = ctx.cumulative_frame_nr();
        let boundary = (bp.page() == Page::Settings && bp.settings.section == POWER
            && crate::bigpicture::handoff::focused(ctx) && gate.current()).then_some(gate.scope.boundary());
        let (result, actual, view, previous, pending) = ctx.data_mut(|d| {
            let mut io = d.get_temp::<PowerPreferenceIo>(power_io_key()).unwrap_or_default();
            let result = if boundary.is_none() || io.boundary != boundary || !io.view_live(io.view, frame) {
                Err("inactive boundary or frame")
            } else if io.inbox.is_some() {
                Err("terminal already queued")
            } else if let Some(ticket) = &io.pending {
                if ticket.work.is_edit() { Err("edit owns slot") }
                else if ticket.view != io.view { Err("old visit") }
                else if !io.accepts(ticket, at, frame) { Err("outside read lease") }
                else { Ok(ticket.id) }
            } else {
                // Only the empty, live slot's cadence is synthetic. The ticket is real.
                io.last_read = None;
                io.start(PowerPreferenceWork::Read, at).map(|ticket| ticket.id).ok_or("read did not start")
            };
            let pending = io.pending.as_ref().map(|t| (t.id, t.view, at.checked_duration_since(t.requested)));
            let state = (result, io.boundary, io.view, io.frame, pending);
            if result.is_ok() { d.insert_temp(power_io_key(), io); }
            state
        });
        eprintln!("power fixture {stage}: {result:?}; expected={boundary:?} actual={actual:?} \
            view={view} frame={frame}/{previous:?} pending(id,view,age)={pending:?}");
        result
    }

    #[inline(never)]
    fn exercise_unconfirmed_power_rows(ctx: &egui::Context, app: &mut crate::app::SteamApp,
        bp: &mut BigPicture, private: &std::path::Path, scale: f32, held: &'static str) {
        let at = Instant::now();
        let unknown = t!("Unknown");
        let limit = armada_power::ChargeLimitPolicy { enabled: true, threshold_pct: 83 };
        let off = PowerSleepPolicy { inhibit_during_activity: false, ..Default::default() };
        let read = |charge, sleep| PowerPreferenceResult::Read { charge, sleep, battery_known: true };
        let deliver = |bp: &BigPicture, stage: &str, result| {
            let id = fixture_read(ctx, bp, at, stage).expect("current passive read");
            complete_power_preference(ctx, id, result);
        };
        let pending = || ctx.data(|d| d.get_temp::<PowerPreferenceIo>(power_io_key())).unwrap().pending;
        let mut draw = |bp: &mut BigPicture, key, events, confirm| paint_power_control_in(
            ctx, app, bp, key, scale, 0., events, confirm, (590., (scale != 1.).then_some(scale)));
        seed_power_contacts(ctx, bp, at, false);
        assert!(ChargeGate::capture(ctx, bp.page_focus_epoch).current(),
            "the new fixture must own a live input boundary before any receipt");
        ctx.data_mut(|d| d.remove::<PowerPreferenceReadback>(preference_key()));
        let cold = draw(bp, ACTIVITY_ROW, vec![], true);
        assert!(cold.unknown && cold.on.is_none() && !cold.picked && pending().is_none());
        assert_eq!(cold.unknown_timers, 4);

        let factory = observed_preference(read_sleep_pref(&private.join("m34u-absent-sleep.json")));
        assert!(factory.is_some_and(|p| p.inhibit_during_activity));
        deliver(bp, "factory", read(Some(limit), factory));
        let initial = draw(bp, ACTIVITY_ROW, vec![], false);
        assert_eq!((initial.on, initial.editable), (Some(true), true));
        assert_eq!(initial.threshold, Some(("83%".into(), Some(23.0 / 40.0))));
        let corrupt = private.join("m34u-corrupt-sleep.json");
        std::fs::write(&corrupt, b"not json").unwrap(); // private preview fixture only
        let invalid = observed_preference(read_sleep_pref(&corrupt));
        let denied = observed_preference::<PowerSleepPolicy>(Err(std::io::ErrorKind::PermissionDenied.into()));
        for (stage, loss) in [("invalid sleep", invalid), ("denied sleep", denied)] {
            assert!(loss.is_none());
            deliver(bp, stage, read(Some(limit), loss));
            let missing = draw(bp, ACTIVITY_ROW, vec![], true);
            assert!(missing.unknown && missing.on.is_none() && !missing.picked && pending().is_none());
            assert_eq!((missing.unknown_timers, missing.charge_on), (4, Some(true)));
        }

        deliver(bp, "known Off", read(Some(limit), Some(off)));
        let prior = draw(bp, ACTIVITY_ROW, vec![], false);
        assert_eq!(prior.on, Some(false));
        let saved = preference_readback(ctx).unwrap();
        let gate = ChargeGate::capture(ctx, bp.page_focus_epoch);
        let cap = current_charge_view(ctx, &gate).writable().cloned().unwrap();
        assert_eq!(cap.threshold_pct, 85);
        let epoch = CHARGE_REQUEST.load(std::sync::atomic::Ordering::Acquire);
        ctx.data_mut(|d| {
            if held == CHARGE_ENABLE_ROW {
                d.insert_temp(journal_key(), ChargeJournal { scope: gate.scope, saved,
                    request: armada_power::ChargeRequest { ticket: epoch, before: cap, policy: limit },
                    result: Some(armada_power::ChargeResult::Unconfirmed(Some(85))), evidence: Default::default() });
            } else {
                d.insert_temp(Id::unique(CHARGE_SAVE_ERROR), ChargeSaveFailure { scope: gate.scope, readback: saved });
            }
        });
        let before = draw(bp, held, vec![], false);
        assert!(before.editable);
        assert_eq!(before.recovery.as_deref(), Some(if held == CHARGE_ENABLE_ROW {
            t!("Retry") } else { t!("Apply configured charge limit") }));
        assert_eq!(before.charge_save_failure, held == ACTIVITY_ROW);
        let pos = before.point.unwrap();
        let edge = |pressed| egui::Event::PointerButton { pos, pressed, button: egui::PointerButton::Primary,
            modifiers: egui::Modifiers::NONE };
        draw(bp, held, vec![egui::Event::PointerMoved(pos)], false);
        draw(bp, held, vec![edge(true)], false);
        deliver(bp, "held touch loses read", PowerPreferenceResult::Unconfirmed);
        let lost = draw(bp, held, vec![], false);
        assert!(lost.unknown && lost.on.is_none() && lost.charge_unknown && lost.charge_on.is_none());
        assert_eq!(lost.threshold, Some((unknown.into(), None)));
        assert_eq!(lost.unknown_timers, 4);
        assert!(lost.recovery.is_none() && !lost.charge_receipt && !lost.charge_save_failure);
        assert!(!bp.settings.charge_limit_loaded && !bp.settings.power_sleep_loaded);
        assert_eq!(current_charge_view(ctx, &gate).writable().unwrap().threshold_pct, 85);
        #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
        assert_eq!(lost.hardware, "85%");
        assert_eq!(bp.focus.current, Some(Id::unique(("bp-set-row", POWER, held))));
        bp.open_menu(1.);
        let blocked = draw(bp, held, vec![egui::Event::Key { key: egui::Key::Enter, physical_key: None,
            pressed: true, repeat: false, modifiers: egui::Modifiers::NONE }], true);
        assert!(blocked.unknown && !blocked.picked && pending().is_none());
        bp.menu.take();

        // A matching 83% policy is new evidence, not the prior Retry or touch.
        deliver(bp, "restore after menu", read(Some(limit), Some(off)));
        let restored = draw(bp, held, vec![edge(false)], false);
        assert_eq!((restored.charge_on, restored.threshold), (Some(true), Some(("83%".into(), Some(23.0 / 40.0)))));
        assert_eq!(restored.recovery.as_deref(), Some(t!("Apply configured charge limit")));
        assert!(!restored.picked && !restored.charge_save_failure && !restored.charge_receipt && pending().is_none());
        let disabled = armada_power::ChargeLimitPolicy { enabled: false, ..limit };
        deliver(bp, "charge disabled", read(Some(disabled), Some(off)));
        let disabled_row = draw(bp, held, vec![], false);
        assert_eq!(disabled_row.charge_on, Some(false));
        assert!(disabled_row.threshold.is_none() && !disabled_row.picked);

        // An expired original ticket must not erase a still-current, separately
        // sampled Off. Its replacement is an ordinary read, never an edit.
        let requested = at - POWER_PREFERENCE_LEASE;
        assert!(pending().is_none(), "expiry setup needs a vacant slot; pending={:?}", pending().map(|t| t.id));
        let expired = fixture_read(ctx, bp, requested, "construct expiry").unwrap();
        assert_eq!(pending().map(|t| (t.id, t.requested)), Some((expired, requested)));
        assert_eq!(fixture_read(ctx, bp, at, "at lease edge"), Err("outside read lease"));
        complete_power_preference(ctx, expired, PowerPreferenceResult::Unconfirmed);
        let retained = draw(bp, held, vec![], false);
        assert_eq!((retained.on, retained.charge_on), (Some(false), Some(false)));
        let replacement = pending().expect("passive read after expired ticket");
        assert!(matches!(replacement.work, PowerPreferenceWork::Read));
        assert_ne!(replacement.id, expired);
        assert_eq!(fixture_read(ctx, bp, at, "bind painted replacement"), Ok(replacement.id));
        complete_power_preference(ctx, expired, PowerPreferenceResult::Unconfirmed); // wrong id
        assert!(ctx.data(|d| d.get_temp::<PowerPreferenceIo>(power_io_key()).unwrap().inbox.is_none()));
        complete_power_preference(ctx, replacement.id, read(Some(disabled), Some(off)));
        assert_eq!(fixture_read(ctx, bp, at, "duplicate replacement"), Err("terminal already queued"));
        complete_power_preference(ctx, replacement.id, PowerPreferenceResult::Unconfirmed); // duplicate
        let confirmed_off = draw(bp, held, vec![], false);
        assert_eq!((confirmed_off.on, confirmed_off.charge_on), (Some(false), Some(false)));
        assert!(draw(bp, held, vec![], true).picked);
        let edit = pending().unwrap();
        assert_eq!(fixture_read(ctx, bp, at, "edit still owns slot"), Err("edit owns slot"));
        assert_eq!(pending().map(|t| t.id), Some(edit.id));
        match edit.work {
            PowerPreferenceWork::Charge { before, after, .. } => {
                assert_eq!(before, disabled); assert!(after.enabled);
                complete_power_preference(ctx, edit.id, PowerPreferenceResult::Charge { observed: Some(before), saved: false });
            }
            PowerPreferenceWork::Sleep { before, after } => {
                assert_eq!(before, off); assert!(after.inhibit_during_activity);
                complete_power_preference(ctx, edit.id, PowerPreferenceResult::Sleep { observed: Some(off), error: None });
            }
            _ => panic!("expected a fresh edit"),
        }
        draw(bp, held, vec![], false);

        let old = fixture_read(ctx, bp, at, "bind departing visit").unwrap();
        bp.back(2.);
        bp.open_settings_at(POWER, 3.);
        assert_eq!(fixture_read(ctx, bp, at, "before reentry paint"), Err("inactive boundary or frame"));
        draw(bp, held, vec![], false);
        assert_eq!(fixture_read(ctx, bp, at, "after reentry paint"), Err("old visit"));
        assert_eq!(pending().map(|t| t.id), Some(old));
        complete_power_preference(ctx, old, PowerPreferenceResult::Unconfirmed);
        draw(bp, held, vec![], false);
        let current = pending().expect("new visit's read");
        assert_ne!(current.id, old);
        assert_eq!(fixture_read(ctx, bp, at, "bind new visit"), Ok(current.id));
        complete_power_preference(ctx, current.id, read(Some(limit), factory));
        draw(bp, ACTIVITY_ROW, vec![], false);
        complete_power_preference(ctx, old, PowerPreferenceResult::Unconfirmed);
        let newer = draw(bp, ACTIVITY_ROW, vec![], false);
        assert_eq!((newer.on, newer.charge_on), (Some(true), Some(true)));
        assert_eq!(newer.threshold, Some(("83%".into(), Some(23.0 / 40.0))));

        // Losing preference evidence must not free a worker's single-flight
        // ownership before its actual terminal receipt arrives.
        let fresh_scope = ChargeGate::capture(ctx, bp.page_focus_epoch).scope;
        let fresh_prefs = preference_readback(ctx).unwrap();
        ctx.data_mut(|d| d.insert_temp(journal_key(), ChargeJournal { scope: fresh_scope, saved: fresh_prefs,
            request: armada_power::ChargeRequest { ticket: epoch, before: armada_power::ChargeCapability::for_test(1, 85),
                policy: limit }, result: None, evidence: Default::default() }));
        deliver(bp, "hardware single flight", PowerPreferenceResult::Unconfirmed);
        let busy = draw(bp, CHARGE_ENABLE_ROW, vec![], true);
        assert!(busy.unknown && !busy.picked && charge_pending(ctx) && pending().is_none());
        assert_eq!(CHARGE_REQUEST.load(std::sync::atomic::Ordering::Acquire), epoch);
    }

    #[test]
    fn w53_power_ordinary_contacts_and_unknown_battery_use_real_rows() {
        const CHILD: &str = "AURORA_POWER_ORDINARY_CONTACT_FIXTURE";
        const DONE: &str = "w53-power-ordinary-contact-offline-finished";
        if std::env::var_os(CHILD).is_none() {
            let thread = std::thread::current();
            let exact = thread.name().expect("named test");
            let output = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", exact, "--nocapture", "--skip", "--demo", "--skip", "--no-local", "--skip", "--no-auto-login"])
                .env(CHILD, "1").env("RUST_MIN_STACK", "8388608").output().unwrap();
            let stdout = String::from_utf8_lossy(&output.stdout);
            assert!(output.status.success() && stdout.contains(DONE), "{stdout}\n{}", String::from_utf8_lossy(&output.stderr));
            return;
        }
        let profile = client::store::begin_demo_preview(std::env::args_os()).unwrap().expect("private preview");
        assert_eq!(client::store::config_dir(), profile.path());
        store::disable_for_preview().unwrap();
        let file = profile.path().join(native_power::BATTERY_TEXT_PREFERENCE);
        let ctx = egui::Context::default();
        ctx.options_mut(|o| o.max_passes = 1.try_into().unwrap());
        let mut app = boxed_power_fixture_app(&ctx);
        assert!(app.demo);
        let at = Instant::now();
        let pending = || ctx.data(|d| d.get_temp::<PowerPreferenceIo>(power_io_key())).and_then(|io| io.pending);
        let fresh_bp = || {
            // Each case is a new independent Settings host with its own
            // live synthetic Odin input producer. The prior case's handle
            // is no longer evidence; bind the new producer before opening
            // the page and retain its owner across that whole case.
            let (input, transition) = crate::odin_resume::Input::test_pair();
            ctx.data_mut(|d| d.insert_temp(Id::NULL, input));
            let mut bp = boxed_power_fixture_page();
            bp.open_settings_at(POWER, 0.0);
            apply_live_skin_with_path(&ctx, &mut bp.settings, ActiveSkin::SteamGameMode, None);
            bp.sync_skin_with_ctx(&ctx);
            let (keep, rx) = std::sync::mpsc::channel();
            bp.settings.hw_rx = Some(rx);
            assert!(ChargeGate::capture(&ctx, bp.page_focus_epoch).current(),
                "new fixture must be bound to the live producer");
            (bp, keep, transition)
        };
        let publish = |raw: &[u8]| {
            std::fs::write(&file, raw).unwrap();
            native_power::refresh_battery_percentage()
        };
        let edge = |pos, pressed| egui::Event::PointerButton { pos, pressed,
            button: egui::PointerButton::Primary, modifiers: egui::Modifiers::NONE };
        for lang in [i18n::Lang::English, i18n::Lang::SimplifiedChinese] {
            i18n::set_language(lang);
            for s in [1.0_f32, 1.5] {
                for held in [ACTIVITY_ROW, CHARGE_ENABLE_ROW] {
                    let (mut bp, _keep, _input_owner) = fresh_bp();
                    exercise_unconfirmed_power_rows(&ctx, &mut app, &mut bp, profile.path(), s, held);
                }
                let (mut bp, _keep, _input_owner) = fresh_bp();
                seed_power_contacts(&ctx, &bp, at, false);
                if !file.exists() {
                    // Newly launched child: absence of any read is not the
                    // known factory Off established by a successful missing-file read.
                    assert!(paint_power_control(&ctx, &mut app, &mut bp, BATTERY_ROW, s, 0., vec![], false).unknown);
                } else { std::fs::remove_file(&file).unwrap(); }
                // A battery-cache publication and the page's single-flight
                // preference read are separate. Drive a real passive read
                // through the paint path and finish its exact ticket, as the
                // worker would, before expecting a newly known row to edit.
                let previous_read = pending();
                if previous_read.is_none() {
                    ctx.data_mut(|d| {
                        let mut io = d.get_temp::<PowerPreferenceIo>(power_io_key()).unwrap();
                        io.last_read = None;
                        d.insert_temp(power_io_key(), io);
                    });
                }
                assert!(native_power::refresh_battery_percentage());
                let mut battery = |bp: &mut BigPicture, events, a| paint_power_control(
                    &ctx, &mut app, bp, BATTERY_ROW, s, 0., events, a);
                let waiting = battery(&mut bp, vec![], false);
                assert_eq!((waiting.on, waiting.editable, waiting.picked), (Some(false), false, false));
                let read = pending().expect("painted visit's pending passive read");
                assert!(matches!(read.work, PowerPreferenceWork::Read));
                if let Some(previous) = previous_read { assert_eq!(read.id, previous.id); }
                complete_power_preference(&ctx, read.id, PowerPreferenceResult::Read {
                    charge: Some(armada_power::ChargeLimitPolicy { enabled: true, threshold_pct: 80 }),
                    sleep: Some(Default::default()), battery_known: true,
                });
                let known = battery(&mut bp, vec![], false);
                assert!(pending().is_none(), "current finished read never becomes a second request");
                assert_eq!((known.on, known.editable), (Some(false), true));
                assert!(!publish(b"corrupt"));
                let unknown = battery(&mut bp, vec![], true);
                assert!(unknown.unknown && !unknown.picked && unknown.point.is_some());
                #[cfg(windows)]
                {
                    use std::os::windows::fs::OpenOptionsExt;
                    let denied = std::fs::OpenOptions::new().read(true).share_mode(0).open(&file).unwrap();
                    assert!(!native_power::refresh_battery_percentage(), "open denied by fixture share lock");
                    assert!(battery(&mut bp, vec![], false).unknown);
                    drop(denied);
                }
                assert!(publish(b"true"));
                let on = battery(&mut bp, vec![], false);
                assert_eq!((on.on, on.editable), (Some(true), true));
                let point = on.point.unwrap();
                battery(&mut bp, vec![egui::Event::PointerMoved(point)], false);
                battery(&mut bp, vec![edge(point, true)], false);
                assert!(publish(b"false") && publish(b"true"));
                let stale = battery(&mut bp, vec![edge(point, false)], false);
                assert_eq!(stale.point, Some(point));
                assert!(!stale.picked && pending().is_none(), "stamp ABA at the same rectangle");
                battery(&mut bp, vec![], false);
                assert!(battery(&mut bp, vec![], true).picked);
                let ticket = pending().expect("one fresh battery A");
                let saving = battery(&mut bp, vec![], false);
                assert_eq!((saving.on, saving.editable, saving.note.as_str()), (Some(true), false, t!("Saving…")));
                complete_power_preference(&ctx, ticket.id, PowerPreferenceResult::Battery(false));
                let failure = battery(&mut bp, vec![], false);
                assert!(failure.on == Some(true) && failure.battery_failure && pending().is_none());

                // A new accepted touch queues the same real action once.
                battery(&mut bp, vec![], false);
                battery(&mut bp, vec![edge(point, true)], false);
                assert!(battery(&mut bp, vec![edge(point, false)], false).picked);
                let success = pending().expect("one fresh battery touch");
                assert!(success.id != ticket.id && publish(b"false"));
                complete_power_preference(&ctx, success.id, PowerPreferenceResult::Battery(true));
                let confirmed = battery(&mut bp, vec![], false);
                assert!(confirmed.on == Some(false) && confirmed.editable && pending().is_none());
                battery(&mut bp, vec![], false);
                assert!(battery(&mut bp, vec![], true).picked);
                let previous = pending().expect("old visit owns this pending save");
                bp.back(2.0);
                bp.open_settings_at(POWER, 3.0);
                let reopened = battery(&mut bp, vec![], false);
                assert_eq!(reopened.on, Some(false));
                assert!(!reopened.editable && reopened.note != t!("Saving…"));
                complete_power_preference(&ctx, previous.id, PowerPreferenceResult::Battery(false));
                assert!(!battery(&mut bp, vec![], false).battery_failure, "old failure is not this visit's receipt");
                drop(battery);

                for (key, change) in [(ACTIVITY_ROW, "revision"), (CHARGE_ENABLE_ROW, "capability"),
                    (CHARGE_ENABLE_ROW, "locked"), (CHARGE_ENABLE_ROW, "release-locked"), (CHARGE_ENABLE_ROW, "clip"),
                    (ACTIVITY_ROW, "reentry"), (ACTIVITY_ROW, "scale"), (CHARGE_ENABLE_ROW, "wake"),
                    (CHARGE_ENABLE_ROW, "source"), (CHARGE_RECOVERY_ROW, "mode"),
                    (CHARGE_RECOVERY_ROW, "new-retry")] {
                    let (mut bp, _keep, transition) = fresh_bp();
                    seed_power_contacts(&ctx, &bp, at, matches!(change, "mode" | "new-retry"));
                    let mut draw = |bp: &mut BigPicture, scale, inset, events| paint_power_control(
                        &ctx, &mut app, bp, key, scale, inset, events, false);
                    let first = draw(&mut bp, s, 0., vec![]);
                    assert!(first.editable, "{key} {change}");
                    if matches!(change, "mode" | "new-retry") { assert_eq!(first.button, t!("Retry")); }
                    let pos = first.point.unwrap();
                    draw(&mut bp, s, 0., vec![egui::Event::PointerMoved(pos)]);
                    draw(&mut bp, s, 0., vec![edge(pos, true)]);
                    let mut release_scale = s;
                    let mut release_clip = 0.;
                    match change {
                        "revision" => ctx.data_mut(|d| {
                            let mut prefs = d.get_temp::<PowerPreferenceReadback>(preference_key()).unwrap();
                            prefs.sleep_revision += 1;
                            d.insert_temp(preference_key(), prefs);
                        }),
                        "capability" => ctx.data_mut(|d| {
                            let mut m = d.get_temp::<ChargeProbeMemo>(cap_key()).unwrap();
                            m.observed = Some((at, armada_power::ChargeSettingsProbe::without_status(
                                armada_power::ChargeProbe::Writable(armada_power::ChargeCapability::for_test(2, 85)))));
                            d.insert_temp(cap_key(), m);
                        }),
                        "locked" | "release-locked" => {
                            let id = ctx.data_mut(|d| {
                                let mut io = d.get_temp::<PowerPreferenceIo>(power_io_key()).unwrap();
                                io.last_read = None;
                                let ticket = io.start(PowerPreferenceWork::Read, at).unwrap();
                                d.insert_temp(power_io_key(), io);
                                ticket.id
                            });
                            let locked_events = if change == "release-locked" { vec![edge(pos, false)] } else { vec![] };
                            let locked = draw(&mut bp, s, 0., locked_events);
                            assert!(!locked.editable && !locked.picked);
                            let prefs = preference_readback(&ctx).unwrap();
                            complete_power_preference(&ctx, id, PowerPreferenceResult::Read {
                                charge: prefs.charge, sleep: prefs.sleep, battery_known: true,
                            });
                        }
                        "clip" => release_clip = 4.,
                        "scale" => release_scale = if s == 1.0 { 1.5 } else { 1.0 },
                        "reentry" => {
                            let old = bp.page_focus_epoch;
                            bp.back(2.0);
                            bp.open_settings_at(POWER, 3.0);
                            assert_ne!(bp.page_focus_epoch, old);
                            seed_power_contacts(&ctx, &bp, at, false);
                        }
                        "wake" => {
                            transition(crate::odin_resume::Action::PrepareForSleep);
                            transition(crate::odin_resume::Action::Resume);
                            seed_power_contacts(&ctx, &bp, at, false);
                        }
                        "source" => ctx.data_mut(|d| {
                            let mut source = d.get_temp::<ChargePowerObservation>(ChargePowerObservation::key()).unwrap();
                            source.stamp = ChargePowerStamp { revision: 2, source: Some(IdlePowerSource::Battery) };
                            d.insert_temp(ChargePowerObservation::key(), source);
                            let mut memo = d.get_temp::<ChargeProbeMemo>(cap_key()).unwrap();
                            memo.scope.power = source.stamp;
                            d.insert_temp(cap_key(), memo);
                        }),
                        "new-retry" => release_clip = 3.,
                        "mode" => ctx.data_mut(|d| { d.remove::<ChargeJournal>(journal_key()); }),
                        _ => unreachable!(),
                    }
                    let release = if change == "release-locked" { vec![] } else { vec![edge(pos, false)] };
                    let no = draw(&mut bp, release_scale, release_clip, release);
                    assert!(!no.picked && pending().is_none(), "{lang:?} {s} {key} {change}");
                    if matches!(change, "revision" | "capability" | "locked" | "clip" | "mode") {
                        assert_eq!(no.point, Some(pos), "real hit did not move");
                    }
                    if change == "mode" { assert_eq!(no.button, t!("Apply configured charge limit")); }
                    let fresh = no.point.unwrap();
                    draw(&mut bp, release_scale, release_clip, vec![egui::Event::PointerMoved(fresh)]);
                    draw(&mut bp, release_scale, release_clip, vec![edge(fresh, true)]);
                    assert!(draw(&mut bp, release_scale, release_clip, vec![edge(fresh, false)]).picked,
                        "new touch on stable {key} {change}");
                    match pending().unwrap().work {
                        PowerPreferenceWork::Sleep { before, after } => assert_ne!(before.inhibit_during_activity, after.inhibit_during_activity),
                        PowerPreferenceWork::Charge { before, after, apply: Some(_), .. } => {
                            assert_eq!(before == after, key == CHARGE_RECOVERY_ROW);
                            if before == after {
                                persist_charge_policy_with(before, after, || Ok(Some(before)),
                                    || panic!("fresh Retry/Apply must not rewrite the policy")).unwrap();
                            }
                        }
                        _ => panic!("wrong original action"),
                    }
                }
            }
        }
        println!("{DONE}");
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    enum FollowCase {
        Same, Provider, Threshold, Leave, Cover, Defocus, Wake, PowerSource, Revision, Expired,
        FailedSave, ApplyConfigured, Retry,
    }

    #[inline(never)]
    fn follow_frame(
        ctx: &egui::Context, textures: &mut crate::test_textures::FrameTextures,
        app: &mut crate::app::SteamApp, bp: &mut BigPicture,
        at: Instant, seconds: f64, focused: bool, gesture: Option<FollowCase>,
    ) -> Vec<Row> {
        ctx.data_mut(|d| d.insert_temp(Id::unique("w53-charge-follow-test-clock"), at));
        let view = Rect::from_min_size(pos2(0.0, 0.0), vec2(1280.0, 720.0));
        let mut rows = Vec::new();
        let mut out = ctx.run_ui(egui::RawInput {
            screen_rect: Some(view), time: Some(seconds), focused, ..Default::default()
        }, |_| {
            let mut actions = Vec::new();
            let mut f = Frame { app: &mut *app, actions: &mut actions, t: ui::Theme::default(),
                s: 1.0, view, pad: 24.0, now: seconds, x: false, y: false, lt: false,
                rt: false, lb: false, rb: false, start: false, stick_scroll: 0.0 };
            if bp.page() != Page::Settings { return; }
            rows = power_rows(bp, &mut f, ctx);
            match gesture {
                Some(FollowCase::ApplyConfigured | FollowCase::Retry) => {
                    let wanted = if gesture == Some(FollowCase::Retry) { t!("Retry") }
                        else { t!("Apply configured charge limit") };
                    let index = rows.iter().position(|r| matches!(r, Row::Button { key, label, .. }
                        if key == "power-charge-limit-retry" && label == wanted)).expect("explicit recovery action");
                    let Row::Button { act: Act::Effect(apply), .. } = rows.remove(index) else { unreachable!(); };
                    apply(bp, &mut f, ctx);
                }
                Some(_) => {
                    let index = rows.iter().position(|r| matches!(r, Row::Choice { key, at_end: false, .. }
                        if key == CHARGE_THRESHOLD_ROW_KEY)).expect("interactive 80% row");
                    let Row::Choice { value, step, .. } = rows.remove(index) else { unreachable!(); };
                    assert_eq!(value, "80%");
                    (step.run)(bp, &mut f, ctx, ChoiceChange::Step(1));
                }
                None => {}
            }
            assert!(actions.is_empty());
        });
        textures.finish(&mut out);
        rows
    }

    #[test]
    fn w53_charge_saved_apply_waits_for_ordinary_probe_once_or_retires() {
        // Follow the existing offline Settings host pattern. The app remains
        // in demo mode; only the synthetic charge mailbox is admitted.
        const CHILD: &str = "AURORA_CHARGE_FOLLOW_FIXTURE";
        const DONE: &str = "w53-charge-follow-offline-fixture-finished";
        if std::env::var_os(CHILD).is_none() {
            let thread = std::thread::current();
            let exact = thread.name().expect("named Rust test");
            let out = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", exact, "--nocapture", "--skip", "--demo", "--skip", "--no-local",
                    "--skip", "--no-auto-login"])
                .env(CHILD, "1").output().expect("launch offline charge fixture");
            let stdout = String::from_utf8_lossy(&out.stdout);
            assert!(out.status.success() && stdout.contains(DONE), "{stdout}\n{}", String::from_utf8_lossy(&out.stderr));
            return;
        }
        let _profile = client::store::begin_demo_preview(std::env::args_os()).unwrap().expect("private preview profile");
        store::disable_for_preview().unwrap();
        let ctx = egui::Context::default();
        with_power_fixture(
            || crate::app::SteamApp::new(&eframe::CreationContext::_new_kittest(ctx.clone()), None),
            |app| run_charge_follow_cases(&ctx, app),
        );
        println!("{DONE}");
    }

    #[inline(never)]
    fn run_charge_follow_cases(ctx: &egui::Context, app: &mut crate::app::SteamApp) {
        let mut textures = crate::test_textures::FrameTextures::default();
        assert!(app.demo);
        let start = Instant::now();

        for (i, case) in [FollowCase::Same, FollowCase::Provider, FollowCase::Threshold, FollowCase::Leave,
            FollowCase::Cover, FollowCase::Defocus, FollowCase::Wake, FollowCase::PowerSource, FollowCase::Revision,
            FollowCase::Expired, FollowCase::FailedSave, FollowCase::ApplyConfigured, FollowCase::Retry]
            .into_iter().enumerate()
        {
            with_power_fixture(BigPicture::default, |bp| {
                exercise_charge_follow_case(ctx, &mut textures, app, bp, start, i as u64 * 30_000, case);
            });
        }
    }

    #[inline(never)]
    fn exercise_charge_follow_case(ctx: &egui::Context, textures: &mut crate::test_textures::FrameTextures,
        app: &mut crate::app::SteamApp, bp: &mut BigPicture, start: Instant, offset: u64, case: FollowCase) {
        let eighty = armada_power::ChargeLimitPolicy { enabled: true, threshold_pct: 80 };
        let desired = armada_power::ChargeLimitPolicy { threshold_pct: 81, ..eighty };
        let cap = armada_power::ChargeCapability::for_test(1, 80);
        let probe = |cap| armada_power::ChargeSettingsProbe::without_status(armada_power::ChargeProbe::Writable(cap));
        let sequence = || CHARGE_REQUEST.load(std::sync::atomic::Ordering::Acquire);
        let has_recovery = |rows: &[Row]| rows.iter().any(|r|
            matches!(r, Row::Button { key, .. } if key == "power-charge-limit-retry"));
        let has_status = |rows: &[Row], wanted: &str| rows.iter().any(|r|
            matches!(r, Row::Info { label, value } if label == t!("Charge limit request") && value == wanted));
        let t = |millis| start + Duration::from_millis(offset + millis);
        let secs = |millis| (offset + millis) as f64 / 1000.0;
        assert!(bp.stack.is_empty() && bp.menu.is_none(),
            "an earlier case must not carry an overlay into this fresh Settings visit");
        bp.open_settings_at(POWER, secs(0));
        let (input, transition) = crate::odin_resume::Input::test_pair();
        let baseline_policy = if matches!(case, FollowCase::ApplyConfigured | FollowCase::Retry) { desired } else { eighty };
        let epoch = sequence();
        let frame = ctx.cumulative_frame_nr();
        ctx.data_mut(|d| d.insert_temp(Id::NULL, input));
        let boundary = ChargeGate::capture(&ctx, bp.page_focus_epoch).scope.boundary();
        ctx.data_mut(|d| {
            d.insert_temp(ChargePowerObservation::key(), ChargePowerObservation {
                boundary, requested: Instant::now(),
                stamp: ChargePowerStamp { revision: 1, source: Some(IdlePowerSource::Ac) },
                battery: BatterySourceFence::default(),
            });
            d.remove::<ChargeJournal>(journal_key());
            d.remove::<PowerPreferenceIo>(power_io_key());
            d.remove::<PowerPreferenceReadback>(preference_key());
        });
        let gate = ChargeGate::capture(&ctx, bp.page_focus_epoch);
        let baseline = PowerPreferenceReadback {
            visit: gate.scope.visit, wake: gate.scope.wake, sampled: t(14_800),
            charge_revision: 1, sleep_revision: 1, charge: Some(baseline_policy),
            sleep: Some(PowerSleepPolicy::default()),
        };
        ctx.data_mut(|d| {
            let mut io = PowerPreferenceIo::default();
            io.present(Some(gate.scope.boundary()), frame);
            io.last_read = Some(t(14_800));
            d.insert_temp(power_io_key(), io);
            d.insert_temp(preference_key(), baseline);
            d.insert_temp(cap_key(), ChargeProbeMemo {
                scope: gate.scope, ticket: epoch, request: t(0), running: false,
                observed: Some((t(0), probe(cap.clone()))),
            });
            if matches!(case, FollowCase::Same | FollowCase::FailedSave) {
                d.insert_temp(journal_key(), ChargeJournal {
                    scope: gate.scope, saved: baseline,
                    request: armada_power::ChargeRequest { ticket: epoch, before: armada_power::ChargeCapability::for_test(1, 79), policy: eighty },
                    result: Some(armada_power::ChargeResult::Applied(80)), evidence: Default::default(),
                });
            }
            if case == FollowCase::Retry {
                d.insert_temp(journal_key(), ChargeJournal {
                    scope: gate.scope, saved: baseline,
                    request: armada_power::ChargeRequest { ticket: epoch, before: cap.clone(), policy: desired },
                    result: Some(armada_power::ChargeResult::Unconfirmed(Some(80))),
                    evidence: ChargeReceiptEvidence::default(),
                });
            }
        });

        let before_input = follow_frame(ctx, textures, app, bp, t(14_900), secs(14_900), true, Some(case));
        if matches!(case, FollowCase::Same | FollowCase::FailedSave) {
            let old_success = format!("{}: 80%", t!("Charge limit applied"));
            assert!(has_status(&before_input, &old_success), "old ticket really was visible before input");
            let during = follow_frame(ctx, textures, app, bp, t(14_910), secs(14_910), true, None);
            assert!(has_status(&during, &charge_pending_description(desired)));
            assert!(!has_status(&during, &old_success));
            assert!(during.iter().any(|r| matches!(r, Row::Choice { key, value, at_end: true, .. }
                if key == CHARGE_THRESHOLD_ROW_KEY && value == "80%")), "pending is not a saved 81%");
            assert!(charge_journal(ctx).is_none(), "no old hardware success or speculative hardware dispatch");
        }
        let edit = ctx.data(|d| d.get_temp::<PowerPreferenceIo>(power_io_key())).unwrap().pending.unwrap();
        let PowerPreferenceWork::Charge { before, after, .. } = &edit.work else { panic!("expected real charge row action"); };
        assert_eq!((*before, *after), (baseline_policy, desired));
        if before == after {
            persist_charge_policy_with(*before, *after, || Ok(Some(desired)),
                || panic!("Apply configured / Retry is read-only in the preference store")).unwrap();
        }
        assert_eq!(sequence(), epoch, "{case:?}: before preference confirmation");

        follow_frame(ctx, textures, app, bp, t(15_000), secs(15_000), true, None);
        let pending_probe = ctx.data(|d| d.get_temp::<ChargeProbeMemo>(cap_key())).unwrap();
        assert!(pending_probe.can_publish(gate.scope, epoch, t(15_000)));
        let actual = if case == FollowCase::FailedSave { eighty } else { desired };
        complete_power_preference(&ctx, edit.id,
            PowerPreferenceResult::Charge { observed: Some(actual), saved: case != FollowCase::FailedSave });
        let waiting = follow_frame(ctx, textures, app, bp, t(15_100), secs(15_100), true, None);
        assert_eq!(sequence(), epoch, "{case:?}: saved before capability completion");
        let io = ctx.data(|d| d.get_temp::<PowerPreferenceIo>(power_io_key())).unwrap();
        assert_eq!(io.charge_follow.is_some(), case != FollowCase::FailedSave);
        if case != FollowCase::FailedSave {
            let follow = io.charge_follow.unwrap();
            assert_eq!((follow.ticket.id, follow.ticket.requested), (edit.id, t(14_900)));
            assert!(has_status(&waiting, ChargeView::Waiting.message()));
            assert!(!has_recovery(&waiting));
            assert!(waiting.iter().any(|r| matches!(r, Row::Choice { key, value, at_end: true, .. }
                if key == CHARGE_THRESHOLD_ROW_KEY && value == "81%")));
        } else {
            assert!(waiting.iter().any(|r| matches!(r, Row::Info { value, .. }
                if value == t!("Charge limit preference write not confirmed"))));
        }
        drop(waiting);
        match case {
            FollowCase::Leave => bp.back(secs(15_200)),
            FollowCase::Cover => bp.open_menu(secs(15_200)),
            FollowCase::Wake => {
                transition(crate::odin_resume::Action::PrepareForSleep);
                transition(crate::odin_resume::Action::Resume);
            }
            FollowCase::PowerSource => ctx.data_mut(|d| {
                d.insert_temp(ChargePowerObservation::key(), ChargePowerObservation {
                    boundary, requested: Instant::now(),
                    stamp: ChargePowerStamp { revision: 2, source: Some(IdlePowerSource::Battery) },
                    battery: BatterySourceFence::default(),
                });
            }),
            FollowCase::Revision => ctx.data_mut(|d| {
                let mut changed = d.get_temp::<PowerPreferenceReadback>(preference_key()).unwrap();
                changed.charge_revision += 2; // Same value after a different origin.
                d.insert_temp(preference_key(), changed);
            }),
            _ => {}
        }
        follow_frame(ctx, textures, app, bp, t(15_200), secs(15_200),
            case != FollowCase::Defocus, None);
        if case == FollowCase::Leave { bp.open_settings_at(POWER, secs(15_300)); }
        if case == FollowCase::Cover { bp.menu.take(); }

        let result = match case {
            FollowCase::Provider => armada_power::ChargeCapability::for_test(2, 80),
            FollowCase::Threshold => armada_power::ChargeCapability::for_test(1, 79),
            _ => cap.clone(),
        };
        let delivered = if case == FollowCase::Expired { 20_900 } else { 15_300 };
        if case == FollowCase::Expired {
            // Keep independent preference evidence current: expiry must
            // come from the original gesture's 6s lease, not stale prefs.
            follow_frame(ctx, textures, app, bp, t(18_200), secs(18_200), true, None);
            let io = ctx.data(|d| d.get_temp::<PowerPreferenceIo>(power_io_key())).unwrap();
            let read = io.pending.expect("ordinary preference read");
            assert!(matches!(read.work, PowerPreferenceWork::Read));
            complete_power_preference(&ctx, read.id, PowerPreferenceResult::Read {
                charge: Some(desired), sleep: Some(PowerSleepPolicy::default()), battery_known: false,
            });
        }
        publish_charge_probe(&ctx, &gate, epoch, pending_probe.request, t(delivered), probe(result));
        let after = follow_frame(ctx, textures, app, bp, t(delivered), secs(delivered), true, None);
        let dispatched = matches!(case, FollowCase::Same | FollowCase::ApplyConfigured | FollowCase::Retry);
        assert_eq!(sequence(), epoch + u64::from(dispatched), "{case:?}: number of hardware dispatches");
        if dispatched {
            let request = charge_journal(&ctx).expect("real hardware dispatch recorded before synthetic sink").request;
            assert_eq!((request.before, request.policy.expected_readback_pct()), (cap.clone(), 81));
        }
        if matches!(case, FollowCase::Provider | FollowCase::Threshold | FollowCase::Expired | FollowCase::Revision) {
            assert!(has_recovery(&after), "{case:?}: new explicit action remains available");
        }
        if matches!(case, FollowCase::Provider | FollowCase::Threshold | FollowCase::Expired) {
            assert!(has_status(&after, t!("Charge limit review expired; effect not confirmed")));
        }
        drop(after);
        follow_frame(ctx, textures, app, bp, t(delivered + 100), secs(delivered + 100), true, None);
        assert_eq!(sequence(), epoch + u64::from(dispatched), "{case:?}: never replay");
    }

    #[test]
    fn a04_idle_preference_updates_one_field_only_after_successful_save() {
        let ctx = egui::Context::default();
        let revision = Id::unique(display_ergonomics::POWER_SLEEP_POLICY_REV_CTX_KEY);
        let error = Id::unique(SLEEP_SAVE_ERROR);
        let mut current = PowerSleepPolicy::default();
        let before = current;
        let mut proposed = current;
        *IdleTimer::Dim.field(IdlePowerSource::Ac, &mut proposed) = 30;

        publish_sleep_preference_with(&mut current, proposed, &ctx, |candidate| {
            assert_eq!(candidate.ac_dim_mins, 30);
            Err(std::io::ErrorKind::PermissionDenied.into())
        });
        assert_eq!(current, before);
        assert!(ctx.data(|d| d.get_temp::<String>(error)).is_some());
        assert_eq!(ctx.data(|d| d.get_temp::<u64>(revision)), None);

        publish_sleep_preference_with(&mut current, proposed, &ctx, |candidate| {
            assert_eq!(*candidate, proposed);
            Ok(*candidate)
        });
        assert_eq!(current.ac_dim_mins, 30);
        assert_eq!(current.battery_dim_mins, before.battery_dim_mins);
        assert_eq!(current.ac_sleep_mins, before.ac_sleep_mins);
        assert_eq!(current.battery_sleep_mins, before.battery_sleep_mins);
        assert_eq!(ctx.data(|d| d.get_temp::<String>(error)), None);
        assert_eq!(ctx.data(|d| d.get_temp::<u64>(revision)), Some(1));
    }
}

pub(super) fn step_power_sleep_preset(current: u16, delta: i32) -> u16 {
    step_power_preset(
        &POWER_SLEEP_PRESETS_MINS,
        current.min(POWER_SLEEP_MAX_MINS),
        delta,
    )
}

#[cfg(test)]
mod w39_power_step_tests {
    use super::*;

    #[test]
    fn w39_charge_steps_use_neighbor_of_saved_non_tick_value() {
        let saved = armada_power::ChargeLimitPolicy {
            enabled: true,
            threshold_pct: 63,
        }.sanitized();
        assert_eq!(saved.threshold_pct, 63);
        assert_eq!(step_charge_limit_pct(saved.threshold_pct, 1), 65);
        assert_eq!(step_charge_limit_pct(saved.threshold_pct, -1), 60);
        assert_eq!(step_charge_limit_pct(62, -1), 60);
        assert_eq!(step_charge_limit_pct(99, 1), 100);
        assert_eq!(step_charge_limit_pct(100, 1), 100);
        assert_eq!(step_charge_limit_pct(100, 2), 60);
        assert_eq!(step_charge_limit_pct(63, 0), 63);
    }

    #[test]
    fn w39_sleep_step_keeps_legitimate_saved_minutes_and_only_moves_the_chosen_field() {
        let mut saved = PowerSleepPolicy {
            ac_sleep_mins: 20,
            battery_sleep_mins: 90,
            ..PowerSleepPolicy::default()
        }.sanitized();
        let original = saved;
        let ac = IdleTimer::Sleep.mins(IdlePowerSource::Ac, saved);
        assert_eq!(step_power_sleep_preset(ac, -1), 15);
        assert_eq!(step_power_sleep_preset(ac, 1), 30);
        assert_eq!(step_power_sleep_preset(29, 1), 30);
        assert_eq!(step_power_sleep_preset(1, -1), 0);
        assert_eq!(step_power_sleep_preset(90, -1), 60);
        assert_eq!(step_power_sleep_preset(90, 1), 90);
        assert_eq!(step_power_sleep_preset(60, 2), 0);
        assert_eq!(step_power_sleep_preset(0, -1), 0);
        assert_eq!(step_power_sleep_preset(20, 0), 20);
        *IdleTimer::Sleep.field(IdlePowerSource::Ac, &mut saved) = step_power_sleep_preset(ac, -1);
        assert_eq!(saved, PowerSleepPolicy { ac_sleep_mins: 15, ..original });
    }
}

fn sleep_timeout_selection(
    mut policy: PowerSleepPolicy,
    source: IdlePowerSource,
    timer: IdleTimer,
    change: ChoiceChange,
) -> Option<PowerSleepPolicy> {
    let current = timer.mins(source, policy);
    let next = match change {
        ChoiceChange::Step(delta) => step_power_sleep_preset(current, delta),
        ChoiceChange::Pick(i) => *POWER_SLEEP_PRESETS_MINS.get(i)?,
    };
    if current == next { return None; }
    *timer.field(source, &mut policy) = next;
    Some(policy)
}

// All three official idle controls use the same disabled/minutes wording;
// the independent diagnostic readback can still say Never dim/Never sleep.
fn format_idle_timeout_mins(mins: u16) -> String {
    if mins == 0 { t!("Disabled").into() } else { t!("{mins} min", mins = mins) }
}

fn saver_choice(current: u16, change: ChoiceChange) -> Option<u16> {
    let presets = &display_ergonomics::saver::PRESETS;
    match change {
        ChoiceChange::Step(delta) => Some(step_power_preset(presets, current, delta)),
        ChoiceChange::Pick(i) => presets.get(i).copied(),
    }
}

#[test]
fn w49_saver_choice_uses_the_displayed_preset_and_never_reinterprets_a_stale_pick() {
    assert_eq!(saver_choice(0, ChoiceChange::Pick(1)), Some(5));
    assert_eq!(saver_choice(5, ChoiceChange::Step(-1)), Some(0));
    assert_eq!(saver_choice(12, ChoiceChange::Step(1)), Some(15));
    assert_eq!(saver_choice(60, ChoiceChange::Step(1)), Some(60));
    assert_eq!(saver_choice(60, ChoiceChange::Step(2)), Some(0));
    assert_eq!(saver_choice(5, ChoiceChange::Pick(99)), None);
    assert_eq!(format_idle_timeout_mins(0), t!("Disabled"));
}

pub(super) fn format_power_sleep_mins(mins: u16, is_dim: bool) -> String {
    if mins == 0 {
        if is_dim {
            t!("Never dim").to_string()
        } else {
            t!("Never sleep").to_string()
        }
    } else {
        t!("{mins} min", mins = mins)
    }
}

fn read_charge_pref(path:&std::path::Path)->std::io::Result<Option<armada_power::ChargeLimitPolicy>>{
    use std::io::{Read,Error,ErrorKind};
    let meta=match std::fs::symlink_metadata(path){Ok(m)=>m,Err(e)if e.kind()==ErrorKind::NotFound=>return Ok(None),Err(e)=>return Err(e)};
    if !meta.is_file()||meta.len()>16*1024{return Err(Error::new(ErrorKind::InvalidData,"charge preference is not a small regular file"));}
    let mut opts=std::fs::OpenOptions::new();opts.read(true);
    #[cfg(unix)]{use std::os::unix::fs::OpenOptionsExt;opts.custom_flags(libc::O_NOFOLLOW|libc::O_NONBLOCK);}
    let file=opts.open(path)?;
    if !file.metadata()?.is_file(){return Err(Error::new(ErrorKind::InvalidData,"charge preference changed type"));}
    let mut buf=Vec::new();file.take(16*1024+1).read_to_end(&mut buf)?;
    if buf.len()>16*1024{return Err(Error::new(ErrorKind::InvalidData,"charge preference oversized"));}
    serde_json::from_slice::<armada_power::ChargeLimitPolicy>(&buf).map(|p|Some(p.sanitized()))
        .map_err(|_|Error::new(ErrorKind::InvalidData,"charge preference invalid"))
}
fn persist_charge_policy_with(previous:armada_power::ChargeLimitPolicy,next:armada_power::ChargeLimitPolicy,
    mut read:impl FnMut()->std::io::Result<Option<armada_power::ChargeLimitPolicy>>,
    write:impl FnOnce()->std::io::Result<()>)->std::io::Result<()>{
    use std::io::{Error,ErrorKind};
    let snapshot=read()?;
    if snapshot.unwrap_or_default()!=previous||read()?!=snapshot{
        return Err(Error::new(ErrorKind::WouldBlock,"charge preference changed"));
    }
    if previous == next { return Ok(()); }
    write()?;
    if read()?!=Some(next){return Err(Error::new(ErrorKind::InvalidData,"charge preference readback differs"));}
    Ok(())
}
fn save_charge_limit_policy_to_disk(previous:armada_power::ChargeLimitPolicy, policy:armada_power::ChargeLimitPolicy,
    current: impl Fn() -> bool) -> std::io::Result<()> {
    use std::io::{Error,ErrorKind};
    let _serial=CHARGE_PREF_SERIAL.lock().unwrap_or_else(|p|p.into_inner());
    let path=client::store::config_dir().join(CHARGE_LIMIT_FILENAME);
    let policy=policy.sanitized();
    let result=(||{
        if !current() { return Err(ErrorKind::WouldBlock.into()); }
        if previous == policy {
            // Applying an existing configuration does not need to create a
            // sidecar or acquire write access. Check the same saved policy
            // twice under the process guard; the hardware worker rechecks it.
            return persist_charge_policy_with(previous, policy, || {
                if !current() { return Err(ErrorKind::WouldBlock.into()); }
                read_charge_pref(&path)
            }, || Ok(()));
        }
        // Cooperating Aurora processes serialize the compare/save/readback on a
        // stable sidecar rather than locking the inode replaced by atomic rename.
        #[cfg(unix)]
        let _file={
            use std::os::unix::{fs::OpenOptionsExt,io::AsRawFd};
            if let Some(parent)=path.parent(){std::fs::create_dir_all(parent)?;}
            let file=std::fs::OpenOptions::new().read(true).write(true).create(true).mode(0o600)
                .custom_flags(libc::O_NOFOLLOW|libc::O_NONBLOCK).open(path.with_extension("lock"))?;
            if !file.metadata()?.is_file(){return Err(Error::new(ErrorKind::InvalidInput,"invalid charge lock"));}
            if unsafe{libc::flock(file.as_raw_fd(),libc::LOCK_EX|libc::LOCK_NB)}!=0{return Err(Error::last_os_error());}
            file
        };
        // The serialized filesystem update retains unrelated JSON siblings,
        // and validates the visible gesture again after awaiting the lock.
        if observed_preference(read_charge_pref(&path)) != Some(previous) {
            return Err(ErrorKind::WouldBlock.into());
        }
        let saved = display_ergonomics::persist_preference_fields_checked(
            &path, &previous, &policy, armada_power::ChargeLimitPolicy::default(),
            || current() && observed_preference(read_charge_pref(&path)) == Some(previous),
        )?;
        if saved.sanitized() != policy || read_charge_pref(&path)? != Some(policy) {
            return Err(Error::new(ErrorKind::InvalidData, "charge preference readback differs"));
        }
        Ok(())
    })();
    result
}
fn retryable_charge(
    j: &ChargeJournal,
    prefs: PowerPreferenceReadback,
    ticket: u64,
    current: &armada_power::ChargeCapability,
) -> bool {
    !j.evidence.expired && prefs.same_charge(j.saved)
        && current.threshold_pct != j.request.policy.expected_readback_pct()
        && retryable_charge_receipt(j.request.ticket, j.request.policy, j.result, prefs.charge, ticket,
            current.generation == j.request.before.generation)
}

fn retryable_charge_receipt(request_ticket: u64, policy: armada_power::ChargeLimitPolicy,
    result: Option<armada_power::ChargeResult>, saved: Option<armada_power::ChargeLimitPolicy>,
    ticket: u64, same_generation: bool) -> bool {
    same_generation && ticket == request_ticket && saved == Some(policy)
        && result.is_some_and(|r| matches!(r, armada_power::ChargeResult::Stale | armada_power::ChargeResult::Unconfirmed(_)))
}

fn charge_edit(bp:&mut BigPicture,f:&Frame,ctx:&egui::Context,scope:ChargeScope,prefs:PowerPreferenceReadback,captured:Option<armada_power::ChargeCapability>,
    before:armada_power::ChargeLimitPolicy,next:armada_power::ChargeLimitPolicy,mode:ChargeEditMode){
    let Some(cap)=captured else{return;};
    if !power_edit_origin_current(bp, f, ctx, scope.visit, scope.wake)
        || !charge_edit_uncovered(bp, f, ctx) { return; }
    let hardware_epoch = CHARGE_REQUEST.load(std::sync::atomic::Ordering::Acquire);
    // Revalidate the exact row's current observation before even saving a new
    // hardware-affecting preference. Background result/visit cannot retarget it.
    let gate = ChargeGate::capture(ctx, scope.visit);
    if gate.scope != scope || !gate.live(ctx) { return; }
    let Some(observed) = preference_view_current(bp, ctx, scope.visit) else { return; };
    if !observed.same_charge(prefs)||observed.charge != Some(before)||charge_pending(ctx)||bp.settings.charge_limit_policy.sanitized()!=before
        ||current_charge_view(ctx,&gate).writable()!=Some(&cap){return;}
    let next=next.sanitized();
    let apply = match mode {
        ChargeEditMode::Change { apply } if before != next => apply,
        ChargeEditMode::Retry(ticket) if before == next && charge_journal(ctx)
            .is_some_and(|j| j.scope == scope && retryable_charge(&j, observed, ticket, &cap)) => true,
        ChargeEditMode::ApplyConfigured if before == next && next.expected_readback_pct() != cap.threshold_pct => true,
        _ => return,
    };
    if !claim_power_edit_frame(ctx) || !gate.live(ctx) { return; }
    queue_power_edit(f, ctx, gate, PowerPreferenceWork::Charge {
        before, after: next, scope, apply: apply.then_some(ChargePreferenceApply { scope, before: cap, policy: next, hardware_epoch }),
    });
}
// The worker's last authority check precedes publication. A wake, AC
// revision, or saved-preference revision may change before the UI lock is
// acquired, without allocating a newer ticket. Retire that receipt while
// still releasing the pending guard for the request that actually returned.
#[cfg(any(test, target_os = "linux"))]
fn scoped_charge_completion(
    result: armada_power::ChargeResult,
    saved: PowerPreferenceReadback,
    observed: Option<PowerPreferenceReadback>,
    scope_live: bool,
) -> armada_power::ChargeResult {
    if scope_live && observed.is_some_and(|p| p.same_charge(saved)) {
        result
    } else {
        armada_power::ChargeResult::Stale
    }
}

fn spawn_hardware_charge_limit(f: &Frame, ctx: &egui::Context, gate: ChargeGate,
    saved: PowerPreferenceReadback, preference_view: u64, authority: u64, requested: Instant,
    request: armada_power::ChargeRequest) {
    #[cfg(any(test, target_os = "linux"))]
    if cfg!(target_os = "linux") || synthetic_charge_frames(ctx) {
        let scope = gate.scope;
        ctx.data_mut(|d| {
            d.insert_temp(journal_key(), ChargeJournal {
                scope, saved, request: request.clone(),
                result: None, evidence: ChargeReceiptEvidence::default(),
            });
            // A worker receipt is never a new UI probe, even when it observed
            // success. Drop the old sample now, not a newer sample at callback time.
            if d.get_temp::<ChargeProbeMemo>(cap_key()).is_some_and(|m| m.scope == scope) {
                d.remove::<ChargeProbeMemo>(cap_key());
            }
        });
        #[cfg(all(not(test), target_os = "linux"))]
        {
            use std::sync::atomic::Ordering;
            let ctx = ctx.clone();
            f.app._rt.spawn_blocking(move || {
                let live = || {
                    let frame = ctx.cumulative_frame_nr();
                    CHARGE_REQUEST.load(Ordering::Acquire) == request.ticket && gate.live(&ctx)
                        && requested.elapsed() < POWER_PREFERENCE_LEASE
                        && super::super::handoff::focused(&ctx)
                        && ctx.data(|d| d.get_temp::<PowerPreferenceIo>(power_io_key())
                            .is_some_and(|io| io.charge_view_live(preference_view, authority, frame)))
                        && preference_readback(&ctx).is_some_and(|p| p.same_charge(saved))
                };
                let current = || live()
                    && observed_preference(read_charge_pref(&client::store::config_dir().join(CHARGE_LIMIT_FILENAME))) == Some(request.policy)
                    && live();
                let result = armada_power::apply_charge_request_blocking(&request, current);
                let frame = ctx.cumulative_frame_nr();
                ctx.data_mut(|d| {
                    if CHARGE_REQUEST.load(Ordering::Acquire) != request.ticket
                        || d.get_temp::<ChargeJournal>(journal_key())
                            .is_none_or(|j| j.scope != scope || j.request != request
                                || !j.saved.same_charge(saved) || j.result.is_some())
                    { return; }
                    let scope_live = gate.source_ready() && gate.current()
                        && gate.power_current(|key| d.get_temp(key))
                        && d.get_temp::<PowerPreferenceIo>(power_io_key())
                            .is_some_and(|io| io.charge_view_live(preference_view, authority, frame));
                    let result = scoped_charge_completion(
                        result, saved, d.get_temp::<PowerPreferenceReadback>(preference_key()), scope_live,
                    );
                    d.insert_temp(journal_key(), ChargeJournal {
                        scope, saved, request, result: Some(result),
                        evidence: ChargeReceiptEvidence::default(),
                    });
                });
                ctx.request_repaint();
            });
        }
        return;
    }
    let _ = (&f, &ctx, &gate, &saved, &preference_view, &authority, &requested, &request);
}

#[cfg(test)]
mod w16_charge_pref_tests{
    use super::*;

    #[test]
    fn m56i_charge_cancelled_follow_and_unknown_refresh_keep_confirmed_value_separate() {
        use armada_power::{ChargeCapability, ChargeLimitPolicy, ChargeProbe, ChargeResult, ChargeSettingsProbe};
        use hardware_info::BatteryStatus;
        let now = Instant::now();
        let boundary = ChargeScope { visit: 31, wake: 7, input: None, power: ChargePowerStamp::default() };
        let origin = ChargeScope { power: ChargePowerStamp { revision: 2, source: Some(IdlePowerSource::Ac) }, ..boundary };
        let old = ChargeLimitPolicy { enabled: true, threshold_pct: 99 };
        let requested = adjust_charge_threshold(old, 1).unwrap();
        assert_eq!(requested.threshold_pct, 100);
        assert_eq!(requested.effective_dbus_level(), 0);
        assert_eq!(requested.expected_readback_pct(), 100);
        assert!(adjust_charge_threshold(requested, 1).is_none());
        assert_eq!(adjust_charge_threshold(requested, -1), Some(old));
        assert!(adjust_charge_threshold(old, 2).is_none(), "A/Enter cannot change the 1pp threshold");
        let mut prefs = PowerPreferenceReadback { visit: boundary.visit, wake: boundary.wake,
            sampled: now, charge_revision: 7, sleep_revision: 3, charge: Some(old), sleep: None };
        let saved = prefs;
        let cap = ChargeCapability::for_test(12, 99);
        let view = ChargeView::Probe(ChargeSettingsProbe { capability: ChargeProbe::Writable(cap.clone()),
            status: BatteryStatus::NotCharging });
        let mut io = PowerPreferenceIo::default();
        assert!(io.present(Some(boundary), 40));
        let old_epoch = io.charge_contact_epoch(origin, 40).unwrap();
        let mk_work = || PowerPreferenceWork::Charge { before: old, after: requested, scope: origin,
            apply: Some(ChargePreferenceApply { scope: origin, before: cap.clone(), policy: requested, hardware_epoch: 91 }) };
        let first = io.start(mk_work(), now).unwrap();
        assert!(io.start(mk_work(), now).is_none(), "rapid repeat cannot replace the first admitted target");
        assert_eq!(io.saving_charge(origin, saved, now, 40), Some(requested));
        assert_eq!(prefs.charge, Some(old), "requested 100% is not a confirmed preference");
        let pending = ChargePendingView::project(Some((origin, saved)), origin, prefs, true);
        assert_eq!(pending, ChargePendingView::Current);
        assert_eq!(view.readback(true, pending), (None, BatteryStatus::Unknown));
        assert_eq!(charge_control_note(pending, prefs.charge, Some(99), &view, false),
            t!("Charge limit request pending"));

        // Closing/covering the editor retires the hardware follow, not the
        // honest result of the already admitted local save. A failed save
        // retains the last confirmed 99%, without replaying the discarded 100.
        io.cancel_charge_follow();
        assert!(io.pending.is_some(), "cancellation cannot release an in-flight write");
        assert!(io.charge_follow.is_none());
        assert!(!io.charge_view_live(first.view, old_epoch.2, 40));
        assert!(io.complete(first.id, PowerPreferenceResult::Charge { observed: Some(old), saved: false }));
        let (settled, result) = io.take(now, 40).unwrap();
        assert!(matches!(settled.work, PowerPreferenceWork::Charge { apply: None, .. }),
            "cancelled local save must never reauthorize its hardware follow");
        let PowerPreferenceResult::Charge { observed, saved: confirmed } = result else { panic!("wrong receipt") };
        assert!(!confirmed);
        prefs.charge = observed;
        prefs.revise_from(Some(saved));
        assert_eq!(prefs.charge, Some(old));
        assert!(prefs.same_charge(saved));
        assert_eq!(io.saving_charge(origin, prefs, now, 40), None);
        let fresh_epoch = io.charge_contact_epoch(origin, 40).unwrap();
        assert_ne!(fresh_epoch, old_epoch);

        // Fresh request, then an unconfirmed result: an old receipt cannot
        // consume the successor's mailbox. Unknown must become unknown even
        // though the cached and requested values were previously exact.
        let second = io.start(mk_work(), now + Duration::from_millis(5)).unwrap();
        assert_ne!(first.id, second.id);
        assert!(!io.complete(first.id, PowerPreferenceResult::Charge { observed: Some(requested), saved: true }));
        assert!(io.complete(second.id, PowerPreferenceResult::Unconfirmed));
        let (settled, result) = io.take(now + Duration::from_millis(6), 40).unwrap();
        assert!(matches!(result, PowerPreferenceResult::Unconfirmed));
        let ctx = egui::Context::default();
        let previous = prefs;
        ctx.data_mut(|data| {
            retire_unconfirmed_power_preference(&settled.work, origin, &mut prefs, previous, &mut io, data);
            let failure = data.get_temp::<ChargeSaveFailure>(Id::unique(CHARGE_SAVE_ERROR)).unwrap();
            assert!(failure.is_current(origin, prefs, true));
        });
        assert_eq!(prefs.charge, None);
        assert!(!prefs.same_charge(saved));
        assert!(charge_threshold_visible(prefs.charge));
        assert_eq!(charge_control_note(ChargePendingView::Idle, prefs.charge, None, &ChargeView::Waiting, false),
            t!("Charge limit preference could not be read"));
        assert_eq!(ChargePendingView::project(Some((origin, saved)), origin, prefs, true), ChargePendingView::Retiring);
        assert_eq!(view.readback(true, ChargePendingView::Retiring), (None, BatteryStatus::Unknown));

        // An ordinary confirmed refresh may report 99 again, but it is
        // a new revision. It does not promote a failed/cancelled transaction
        // to Applied, or make the old cached input witness current.
        let read = io.start(PowerPreferenceWork::Read, now + Duration::from_secs(3)).unwrap();
        assert!(io.complete(read.id, PowerPreferenceResult::Read { charge: Some(old), sleep: None, battery_known: false }));
        let (_, result) = io.take(now + Duration::from_secs(3), 40).unwrap();
        let PowerPreferenceResult::Read { charge, .. } = result else { panic!("wrong ordinary read") };
        let unknown = prefs;
        prefs.charge = charge;
        prefs.revise_from(Some(unknown));
        assert_eq!(prefs.charge, Some(old));
        assert!(!prefs.same_charge(saved));
        assert_ne!(io.charge_contact_epoch(origin, 40).unwrap(), fresh_epoch);
        let mut evidence = ChargeReceiptEvidence::default();
        assert_eq!(evidence.project_for_expected(Some(ChargeResult::Unconfirmed(Some(99))), 100,
            true, Some((true, 99)), false), ChargeReceiptView::Outcome(ChargeResult::Unconfirmed(Some(99))));
        assert_eq!(evidence.project_for_expected(Some(ChargeResult::Unconfirmed(Some(99))), 100,
            false, Some((true, 100)), false), ChargeReceiptView::Expired);
        assert_eq!(evidence.project_for_expected(Some(ChargeResult::Unconfirmed(Some(99))), 100,
            true, Some((true, 100)), false), ChargeReceiptView::Expired);

        // Even a valid percentage policy cannot create a mW control.
        use armada_power::managed_limit::{power_limit_readout, PowerDomain};
        for domain in [PowerDomain::Cpu, PowerDomain::Gpu, PowerDomain::System] {
            let readout = power_limit_readout(domain);
            assert!(!readout.writable && readout.readback_mw.is_none() && readout.legal_range_mw.is_none());
        }
    }

    use std::{cell::Cell,io::{Error,ErrorKind}};
    #[test]
    fn w16_charge_save_conflict_and_failure_cannot_be_success(){
        let old=armada_power::ChargeLimitPolicy::default();
        let mut next=old;next.enabled=true;
        let wrote=Cell::new(false);
        assert!(persist_charge_policy_with(old,next,||Ok(Some(next)),||{wrote.set(true);Ok(())}).is_err());
        assert!(!wrote.get());
        assert!(persist_charge_policy_with(old,old,||Ok(Some(old)),||panic!("retry must not write")).is_ok());
        assert!(persist_charge_policy_with(old,next,||Ok(Some(old)),||Err(Error::new(ErrorKind::PermissionDenied,"fixture"))).is_err());
        assert!(persist_charge_policy_with(old,next,||Ok(Some(old)),||Ok(())).is_err());
        let disk=Cell::new(Some(old));
        assert!(persist_charge_policy_with(old,next,||Ok(disk.get()),||{disk.set(Some(next));Ok(())}).is_ok());
    }
    #[test]
    fn w37_power_preference_missing_unreadable_and_retry_are_distinct() {
        use armada_power::{ChargeLimitPolicy, ChargeResult};
        let old = ChargeLimitPolicy::default();
        let mut next = old; next.enabled = true;
        assert_eq!(observed_preference::<ChargeLimitPolicy>(Ok(None)), Some(old));
        assert_eq!(observed_preference::<ChargeLimitPolicy>(Err(ErrorKind::PermissionDenied.into())), None);
        assert_eq!(observed_preference::<ChargeLimitPolicy>(Ok(Some(next))), Some(next));
        assert!(retryable_charge_receipt(4, next, Some(ChargeResult::Unconfirmed(None)), Some(next), 4, true));
        assert!(retryable_charge_receipt(4, next, Some(ChargeResult::Stale), Some(next), 4, true));
        assert!(!retryable_charge_receipt(4, next, Some(ChargeResult::Stale), Some(old), 4, true));
        assert!(!retryable_charge_receipt(4, next, Some(ChargeResult::Stale), None, 4, true));
        assert!(!retryable_charge_receipt(4, next, Some(ChargeResult::Stale), Some(next), 5, true));
        assert!(!retryable_charge_receipt(4, next, None, Some(next), 4, true));
        assert!(!retryable_charge_receipt(4, next, Some(ChargeResult::Applied(80)), Some(next), 4, true));
        assert!(!retryable_charge_receipt(4, next, Some(ChargeResult::Stale), Some(next), 4, false));
        let ctx = egui::Context::default();
        assert!(claim_power_edit_frame(&ctx));
        assert!(!claim_power_edit_frame(&ctx));
        let sample = Instant::now();
        assert!(battery_health_readback_current(sample, sample + Duration::from_millis(29_999)));
        assert!(!battery_health_readback_current(sample, sample + Duration::from_secs(30)));
    }

    #[test]
    fn w52_fan_out_of_order_cannot_replace_current_zero_or_republish() {
        let at = Instant::now();
        let mut memo = FanProbeMemo::default();
        let first = FanVisit { page: 4, wake: 8 };
        let next = FanVisit { page: 5, ..first };
        let stale = memo.advance(Some(first), 10, at).unwrap();
        let current = memo.advance(Some(next), 11, at).unwrap();
        assert_eq!(stale.requested_at, current.requested_at);
        assert_ne!(stale.serial, current.serial);
        assert_eq!(memo.rpms(at), None);
        let completed = at + Duration::from_millis(1);
        assert!(memo.finish(current, next.wake, completed, vec![0, 1240]));
        assert!(!memo.finish(stale, first.wake, completed, vec![3500]));
        assert!(!memo.finish(current, next.wake, completed, vec![90]));
        assert_eq!(memo.rpms(completed), Some(&[0, 1240][..]));
    }

    #[test]
    fn w52_fan_freshness_comes_from_request_and_failure_is_unknown() {
        let at = Instant::now();
        let visit = FanVisit { page: 1, wake: 2 };
        let mut memo = FanProbeMemo::default();
        let first = memo.advance(Some(visit), 20, at).unwrap();
        let edge = at + FAN_READBACK_MAX_AGE;
        let near_edge = edge - Duration::from_millis(1);
        assert!(memo.advance(Some(visit), 21, near_edge).is_none());
        assert!(memo.finish(first, visit.wake, near_edge, vec![0]));
        assert_eq!(memo.rpms(near_edge), Some(&[0][..]));
        assert_eq!(memo.rpms(edge), None);
        assert_eq!(memo.rpms(at - Duration::from_millis(1)), None);
        let timeout = memo.advance(Some(visit), 22, edge).unwrap();
        assert!(!memo.finish(timeout, visit.wake, edge + FAN_READBACK_MAX_AGE, vec![900]));
        assert_eq!(memo.rpms(edge + FAN_READBACK_MAX_AGE), None);

        let mut memo = FanProbeMemo::default();
        let first = memo.advance(Some(visit), 1, at).unwrap();
        assert!(memo.finish(first, visit.wake, at, vec![0]));
        let due = at + FAN_READBACK_PERIOD;
        assert!(memo.advance(Some(visit), 1, due - Duration::from_millis(1)).is_none());
        let retry = memo.advance(Some(visit), 2, due).unwrap();
        assert_eq!(memo.rpms(due), Some(&[0][..]));
        assert!(memo.finish(retry, visit.wake, due, vec![]));
        assert_eq!(memo.rpms(due), None);
    }

    #[test]
    fn w52_fan_wake_and_rail_reentry_retire_readings_and_bound_inflight() {
        let at = Instant::now();
        let awake = FanVisit { page: 7, wake: 1 };
        let resumed = FanVisit { wake: 2, ..awake };
        let mut memo = FanProbeMemo::default();
        let before = memo.advance(Some(awake), 1, at).unwrap();
        assert!(!memo.finish(before, resumed.wake, at, vec![1550]));
        let resumed_request = memo.advance(Some(resumed), 2, at).unwrap();
        assert!(memo.finish(resumed_request, resumed.wake, at, vec![0]));
        assert_eq!(memo.rpms(at), Some(&[0][..]));

        // Frame 3 painted a different section under the same Settings epoch.
        let entered = memo.advance(Some(resumed), 4, at).unwrap();
        assert_eq!(memo.rpms(at), None);
        assert!(memo.advance(None, 5, at).is_none());
        let focused = memo.advance(Some(resumed), 6, at).unwrap();
        assert!(memo.advance(None, 7, at).is_none());
        assert!(memo.advance(Some(resumed), 8, at).is_none());
        assert!(!memo.finish(entered, resumed.wake, at, vec![990]));
        let fresh = memo.advance(Some(resumed), 9, at).unwrap();
        assert!(!memo.finish(focused, resumed.wake, at, vec![995]));
        assert!(memo.finish(fresh, resumed.wake, at, vec![0]));
        assert_eq!(memo.rpms(at), Some(&[0][..]));
    }

    #[test]
    fn w51_power_source_loss_timeout_and_replug_never_admit_the_old_probe() {
        use IdlePowerSource::{Ac, Battery};
        let at = Instant::now();
        let next = at + IDLE_POWER_MAX_AGE;
        let boundary = ChargeScope { visit: 9, wake: 1, input: None, power: ChargePowerStamp::default() };
        let scope = |power| ChargeScope { power, ..boundary };
        assert!(boundary.source_ready(false));
        assert!(!boundary.source_ready(true));
        let ac = ChargePowerObservation::observe(None, boundary, at, at, Some(Ac));
        let old = scope(ac.view(boundary, at));
        assert!(old.source_ready(true));
        assert!(!scope(ac.view(boundary, next)).source_ready(true));
        let late = ChargePowerObservation::observe(Some(ac), boundary, at, next, Some(Ac));
        let future = ChargePowerObservation::observe(Some(ac), boundary, next, at, Some(Ac));
        let lost = ChargePowerObservation::observe(Some(ac), boundary, next, next, None);
        let battery = ChargePowerObservation::observe(Some(lost), boundary, next, next, Some(Battery));
        let replug = ChargePowerObservation::observe(Some(battery), boundary, next, next, Some(Ac));
        assert!(!battery_health_readback_current(next, at));
        let memo = ChargeProbeMemo { scope: old, ticket: 0, request: at, running: false,
            observed: Some((at, armada_power::ChargeSettingsProbe::without_status(armada_power::ChargeProbe::ReadOnly(80)))) };
        for observed in [late, future, lost, battery, replug] {
            let current = scope(observed.view(boundary, next));
            assert_eq!(current.source_ready(true), matches!(observed.stamp.source, Some(Battery | Ac)));
            assert!(matches!(memo.clone().view_for(current, next), ChargeView::Waiting));
        }
        assert_eq!([late.stamp.source, future.stamp.source, lost.stamp.source], [None; 3]);
        assert_eq!(replug.stamp.source, Some(Ac));
        assert_eq!(charge_receipt_view(None, false, None, true), ChargeReceiptView::Expired);
    }

    #[test]
    fn w52_unplug_updates_charge_scope_while_lock_readback_is_pending() {
        use IdlePowerSource::{Ac, Battery};
        let at = Instant::now();
        let boundary = ChargeScope { visit: 9, wake: 2, input: None, power: ChargePowerStamp::default() };
        let ac = ChargePowerObservation::observe(None, boundary, at, at, Some(Ac));
        let unplugged = at + Duration::from_secs(4);
        let battery = ChargePowerObservation::observe(Some(ac), boundary, unplugged, unplugged, Some(Battery));
        let first = IdlePolicyView::project(boundary, unplugged, Some(battery), None);
        assert_eq!(first.power.and_then(|power| power.source), Some(Battery));
        assert_ne!(first.power, Some(ac.stamp));
        assert!(first.lock.is_none());

        let timed_out = Err(native_power::Failure::Blocked(native_power::Blocked::Timeout));
        let late_lock = IdlePolicyView::project(boundary, unplugged + Duration::from_secs(2), Some(battery),
            Some((boundary, unplugged, timed_out)));
        assert_eq!(late_lock.power, first.power);
        assert_eq!(late_lock.lock, Some(timed_out));
    }

    #[test]
    fn w52_power_and_lock_observations_expire_independently_per_visit_and_wake() {
        let at = Instant::now();
        let boundary = ChargeScope { visit: 9, wake: 2, input: None, power: ChargePowerStamp::default() };
        let ac = ChargePowerObservation::observe(None, boundary, at, at, Some(IdlePowerSource::Ac));
        let locked = Ok(native_power::IdleLockScope { idle: true, sleep: false });
        let late = at + IDLE_POWER_MAX_AGE;
        let live_lock = Some((boundary, late - Duration::from_secs(1), locked));
        let view = IdlePolicyView::project(boundary, late, Some(ac), live_lock);
        assert!(view.power.is_none());
        assert_eq!(view.lock, Some(locked));

        let unknown = ChargePowerObservation::observe(Some(ac), boundary, late, late, None);
        let view = IdlePolicyView::project(boundary, late, Some(unknown), live_lock);
        assert_eq!(view.power, Some(unknown.stamp));
        assert_eq!(view.power.and_then(|power| power.source), None);
        for changed in [ChargeScope { visit: 10, ..boundary }, ChargeScope { wake: 3, ..boundary }] {
            let view = IdlePolicyView::project(changed, late, Some(unknown), live_lock);
            assert!(view.power.is_none() && view.lock.is_none());
        }
    }

    #[test]
    fn w51_power_threshold_unknown_never_marks_the_minimum_and_saved_ticks_keep_their_value() {
        let row = |pct: Option<u8>, enabled| charge_threshold_row(
            pct.map(|threshold_pct| armada_power::ChargeLimitPolicy { enabled: true, threshold_pct }),
            enabled, "fixture", step_act(|_, _, _, _| {}),
        );
        assert!(matches!(row(None, false), Row::Choice {
            at_start: true, at_end: true, slider_fraction: None, value, ..
        } if value == t!("Unknown")));
        for pct in armada_power::CHARGE_LIMIT_MIN_PCT..=armada_power::CHARGE_LIMIT_MAX_PCT {
            for enabled in [true, false] {
                let Row::Choice { value, at_start, at_end, slider_fraction, .. } = row(Some(pct), enabled)
                    else { panic!("missing threshold row") };
                assert_eq!(value, format!("{pct}%"));
                assert_eq!(slider_fraction, Some(f32::from(pct - 60) / 40.0));
                assert_eq!((at_start, at_end), (!enabled || pct == 60, !enabled || pct == 100));
            }
        }
    }

    #[test]
    fn w52_charge_threshold_is_bounded_1pp_and_keeps_the_original_100_percent_mapping() {
        use armada_power::{CHARGE_LIMIT_MAX_PCT, CHARGE_LIMIT_MIN_PCT, ChargeLimitPolicy};

        for pct in CHARGE_LIMIT_MIN_PCT..=CHARGE_LIMIT_MAX_PCT {
            let before = ChargeLimitPolicy { enabled: true, threshold_pct: pct };
            for delta in [-1, 1] {
                let expected = u8::try_from(i32::from(pct) + delta).unwrap();
                let change = adjust_charge_threshold(before, delta);
                if !(CHARGE_LIMIT_MIN_PCT..=CHARGE_LIMIT_MAX_PCT).contains(&expected) {
                    assert_eq!(change, None, "{pct}% {delta:+}");
                    continue;
                }
                let next = change.expect("explicit in-range adjustment");
                assert_eq!(next.threshold_pct, expected);
                assert!(next.enabled);
                assert_eq!(next.effective_dbus_level(), if expected == CHARGE_LIMIT_MAX_PCT { 0 } else { i32::from(expected) });
                assert_eq!(next.expected_readback_pct(), expected);
            }
            for delta in [i32::MIN, -2, 0, 2, i32::MAX] {
                assert_eq!(adjust_charge_threshold(before, delta), None, "{pct}% {delta:+}");
            }
            for delta in [-1, 1] {
                assert_eq!(adjust_charge_threshold(ChargeLimitPolicy { enabled: false, ..before }, delta), None);
            }
        }
    }

    #[test]
    fn w52_m25g_charge_threshold_contact_scope_retires_same_geometry_on_each_receipt_edge() {
        let now = Instant::now();
        let sampled = now + Duration::from_millis(1);
        let later = sampled + Duration::from_millis(1);
        let scope = charge_threshold_scope_id(7, 8, 9, 10, 20, now, sampled);
        assert_eq!(scope, charge_threshold_scope_id(7, 8, 9, 10, 20, now, sampled));
        for replaced in [
            charge_threshold_scope_id(8, 8, 9, 10, 20, now, sampled), // reentry
            charge_threshold_scope_id(7, 9, 9, 10, 20, now, sampled), // wake
            charge_threshold_scope_id(7, 8, 10, 10, 20, now, sampled), // AC/power revision
            charge_threshold_scope_id(7, 8, 9, 11, 20, now, sampled), // saved policy
            charge_threshold_scope_id(7, 8, 9, 10, 21, now, sampled), // new edit/retry
            charge_threshold_scope_id(7, 8, 9, 10, 20, sampled, later), // refreshed capability
        ] {
            assert_ne!(scope, replaced);
        }
    }

    #[test]
    fn w51_power_idle_menu_checks_exact_duration_without_retargeting_a_preset() {
        use ChoiceChange::{Pick, Step};
        let lists: [&'static [u16]; 2] = [&POWER_SLEEP_PRESETS_MINS, &display_ergonomics::saver::PRESETS];
        for presets in lists {
            for current in [0, 12, 20, 60, 90] {
                let menu = idle_minute_menu(presets, current, format_idle_timeout_mins, |_, _, _, _| {}).menu.unwrap();
                let shown = menu.entries.iter().map(|(key, _)| key.parse::<u16>().unwrap()).collect::<Vec<_>>();
                assert_eq!(shown[menu.selected.unwrap()], current);
                assert!(shown.windows(2).all(|pair| pair[0] < pair[1]));
                for (i, minute) in shown.iter().enumerate() {
                    assert_eq!(idle_minute_change(presets, &shown, Pick(i)),
                        presets.iter().position(|m| m == minute).map(Pick));
                }
                assert_eq!(idle_minute_change(presets, &shown, Pick(shown.len())), None);
                assert_eq!(idle_minute_change(presets, &shown, Step(-1)), Some(Step(-1)));
            }
        }
    }

    #[test]
    fn w53_power_dim_deadline_note_is_per_confirmed_source_and_never_overrides_zero() {
        use IdlePowerSource::{Ac, Battery};
        use i18n::Lang::{English, SimplifiedChinese};

        let confirmed = PowerSleepPolicy {
            ac_dim_mins: 10, ac_sleep_mins: 5,
            battery_dim_mins: 5, battery_sleep_mins: 10,
            ..Default::default()
        };
        for (lang, earlier, tied) in [
            (English, "Sleep timer ends before dimming.", "Same timer. Sleep takes priority."),
            (SimplifiedChinese, "睡眠计时早于调暗计时到期。", "同时到期，睡眠优先。"),
        ] {
            assert_eq!(idle_dim_deadline_note(Some(confirmed), Ac, lang), Some(earlier));
            assert_eq!(idle_dim_deadline_note(Some(confirmed), Battery, lang), None);
            let tied_battery = PowerSleepPolicy { battery_sleep_mins: 5, ..confirmed };
            assert_eq!(idle_dim_deadline_note(Some(tied_battery), Ac, lang), Some(earlier));
            assert_eq!(idle_dim_deadline_note(Some(tied_battery), Battery, lang), Some(tied));
            for p in [
                PowerSleepPolicy { ac_dim_mins: 0, ..confirmed },
                PowerSleepPolicy { ac_sleep_mins: 0, ..confirmed },
                PowerSleepPolicy { ac_sleep_mins: 15, ..confirmed },
            ] {
                assert_eq!(idle_dim_deadline_note(Some(p), Ac, lang), None);
            }
            assert_eq!(idle_dim_deadline_note(None, Ac, lang), None);
            assert_eq!(idle_dim_deadline_note(None, Battery, lang), None);
        }
    }

    #[test]
    fn w53_idle_sleep_priority_does_not_undo_an_earlier_dim_on_another_source() {
        use crate::bigpicture::system::display_ergonomics::{IdlePowerAction as A, IdlePowerState};
        use std::time::{Duration, Instant};

        let start = Instant::now();
        for on_ac in [false, true] {
            for dim in [10, 15] {
                let mut policy = PowerSleepPolicy {
                    ac_dim_mins: 5, ac_sleep_mins: 30,
                    battery_dim_mins: 5, battery_sleep_mins: 30,
                    ..Default::default()
                };
                if on_ac {
                    policy.ac_dim_mins = dim;
                    policy.ac_sleep_mins = 10;
                } else {
                    policy.battery_dim_mins = dim;
                    policy.battery_sleep_mins = 10;
                }
                let tick = |state: &mut IdlePowerState, secs, ac, raw| {
                    state.tick(start + Duration::from_secs(secs), policy, ac, false, Some(raw), 4095)
                };
                let mut steady = IdlePowerState::new(start);
                assert_eq!(tick(&mut steady, 300, on_ac, 2048), A::None);
                assert_eq!(tick(&mut steady, 600, on_ac, 2048), A::TriggerAutoSleep);

                let mut switched = IdlePowerState::new(start);
                assert_eq!(tick(&mut switched, 300, !on_ac, 2048), A::DimBacklight { target_raw: 41 });
                assert_eq!(tick(&mut switched, 301, !on_ac, 41), A::None);
                let mut early = switched;
                assert_eq!(tick(&mut early, 599, on_ac, 41), A::RestoreBacklight { target_raw: 2048 });
                // At the deadline the other source has already dimmed the screen.
                // Sleep wins this tick; the prior dim was real and no restore ran.
                assert_eq!(tick(&mut switched, 600, on_ac, 41), A::TriggerAutoSleep);
                assert_eq!(tick(&mut switched, 601, on_ac, 41), A::None);
            }
        }
    }

    #[test]
    fn w53_power_dim_deadline_note_fits_native_choice_at_large_text_scale() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        ui::install_fonts(&ctx);
        let view = Rect::from_min_size(pos2(0.0, 0.0), vec2(960.0, 490.0));

        for scale in [1.0, 1.5] {
            for lang in [i18n::Lang::English, i18n::Lang::SimplifiedChinese] {
                let mut checks = Vec::new();
                let mut output = ctx.run_ui(
                    egui::RawInput { screen_rect: Some(view), ..Default::default() },
                    |ui| {
                        checks.clear();
                        let p = ui.painter();
                        let (title_rows, note_rows) = dropdowns::choice_text_row_limits(
                            POWER, "power-ac-dim", true, false, false,
                        );
                        for sleep in [5, 10] {
                            let policy = PowerSleepPolicy {
                                ac_dim_mins: 10, ac_sleep_mins: sleep, ..Default::default()
                            };
                            let note = idle_dim_deadline_note(Some(policy), IdlePowerSource::Ac, lang)
                                .unwrap_or_default();
                            let label = t!("Dim screen on AC", @lang lang);
                            for width in [440.0, 690.0] {
                                let plan = dropdowns::settings_dropdown_layout(width, scale,
                                    dropdowns::settings_dropdown_preferred_width("power-ac-dim", 0.0, scale));
                                let cols = plan.columns;
                                let room = cols.label_right - cols.label_left;
                                let title = layout_wrapped(p, label, w::font(16.0 * scale),
                                    Color32::WHITE, room, title_rows);
                                let subtitle = layout_wrapped(p, note, w::font(12.0 * scale),
                                    Color32::WHITE, room, note_rows);
                                let gap = dropdowns::settings_dropdown_note_gap(false, scale);
                                let h = steam_field_height(title.size().y, subtitle.size().y, true, scale);
                                let row = Rect::from_min_size(pos2(48.0, 88.0), vec2(width, h));
                                let face = dropdowns::settings_dropdown_box(row, plan.paint_scale, cols);
                                let top = pos2(row.left() + cols.label_left,
                                    row.center().y - (title.size().y + gap + subtitle.size().y) * 0.5);
                                let note_pos = top + vec2(0.0, title.size().y + gap);
                                checks.push((
                                    width,
                                    !note.is_empty() && !subtitle.elided && subtitle.job.text == note,
                                    top.x + title.size().x.max(subtitle.size().x) <= face.left() - 1.0,
                                    top.y >= row.top() && note_pos.y + subtitle.size().y <= row.bottom(),
                                    row.contains_rect(face),
                                ));
                                p.galley(top, title, Color32::WHITE);
                                p.galley(note_pos, subtitle, Color32::WHITE);
                                dropdowns::paint_settings_dropdown_box(p, face, "10", false, plan.paint_scale);
                            }
                        }
                    },
                );
                textures.finish(&mut output);
                assert_eq!(checks.len(), 4);
                for (width, complete, separate, inside, selector) in checks {
                    let case = format!("{lang:?}, scale {scale}, width {width}");
                    assert!(complete, "deadline explanation clipped: {case}");
                    assert!(separate, "deadline explanation overlaps selector: {case}");
                    assert!(inside && selector, "row geometry escaped its bounds: {case}");
                }
            }
        }
    }

    #[test]
    fn m28g_power_timeout_selection_preserves_sibling_policy_and_failed_save() {
        use ChoiceChange::{Pick, Step};
        let ctx = egui::Context::default();
        let start = PowerSleepPolicy {
            ac_dim_mins: 5, ac_sleep_mins: 30,
            battery_dim_mins: 10, battery_sleep_mins: 15,
            ..PowerSleepPolicy::default()
        };
        assert_eq!(format_idle_timeout_mins(0), t!("Disabled"));
        for (source, timer) in [
            (IdlePowerSource::Ac, IdleTimer::Dim),
            (IdlePowerSource::Ac, IdleTimer::Sleep),
            (IdlePowerSource::Battery, IdleTimer::Dim),
            (IdlePowerSource::Battery, IdleTimer::Sleep),
        ] {
            let mut expected = start;
            *timer.field(source, &mut expected) = 0;
            let proposal = sleep_timeout_selection(start, source, timer, Pick(0)).unwrap();
            assert_eq!(proposal, expected);
            assert!(sleep_timeout_selection(proposal, source, timer, Pick(0)).is_none());
            assert!(sleep_timeout_selection(start, source, timer, Pick(99)).is_none());
            let next = sleep_timeout_selection(start, source, timer, Step(1)).unwrap();
            *timer.field(source, &mut expected) = step_power_sleep_preset(timer.mins(source, start), 1);
            assert_eq!(next, expected);
            let mut displayed = start;
            assert!(!publish_sleep_preference_with(&mut displayed, proposal, &ctx, |_| {
                Err(std::io::Error::from(std::io::ErrorKind::PermissionDenied))
            }));
            assert_eq!(displayed, start);
            assert!(publish_sleep_preference_with(&mut displayed, proposal, &ctx, |p| Ok(*p)));
            assert_eq!(displayed, proposal);
        }
    }

    #[test]
    fn w52_power_idle_picker_keeps_back_origin_and_retires_same_label_old_source() {
        exercise_idle_picker("power-ac-saver", &display_ergonomics::saver::PRESETS, 1.5);
    }

    #[test]
    fn m28g_power_all_timeout_pickers_cancel_and_retire_on_mode_or_read_loss() {
        for key in ["power-ac-dim", "power-ac-sleep", "power-battery-dim", "power-battery-sleep"] {
            for scale in [1.0, 1.25, 1.5] {
                exercise_idle_picker(key, &POWER_SLEEP_PRESETS_MINS, scale);
            }
        }
    }

    fn exercise_idle_picker(key: &'static str, presets: &'static [u16], scale: f32) {
        use super::super::dropdowns::{capture_settings_dropdown, restore_listed_choice, route_listed_setting_row};
        use crate::bigpicture::Press;

        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        ctx.options_mut(|opts| opts.max_passes = 1.try_into().unwrap());
        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(960.0, 490.0));
        let source = Id::unique(("bp-set-row", POWER, key));
        let title = "Start the screen saver after this period of inactivity while connected to external power";
        let mut bp = BigPicture::default();
        bp.open_settings_at(POWER, 0.0);
        apply_live_skin_with_path(&ctx, &mut bp.settings, ActiveSkin::SteamGameMode, None);
        bp.sync_skin_with_ctx(&ctx);
        let ac = ChargeScope {
            visit: bp.page_focus_epoch, wake: 3, input: None,
            power: ChargePowerStamp { revision: 1, source: Some(IdlePowerSource::Ac) },
        };
        let battery = ChargeScope {
            power: ChargePowerStamp { revision: 2, source: Some(IdlePowerSource::Battery) },
            ..ac
        };
        let replug = ChargeScope { power: ChargePowerStamp { revision: 3, ..ac.power }, ..ac };
        let mut time = 0.0;
        let mut drive = |bp: &mut BigPicture, scope, revision: Option<u64>, open, mut presses: Vec<(Press, bool)>| {
            time += 0.25;
            let mut outcome = None;
            let mut output = ctx.run_ui(egui::RawInput {
                focused: true, screen_rect: Some(screen), time: Some(time), ..Default::default()
            }, |ui| {
                let input = capture_settings_dropdown(bp, &ctx, &mut presses, true, true);
                assert!(open || (input.blocks_background && presses.is_empty()));
                if let Some(revision) = revision {
                    let step = bind_idle_minute_review(idle_minute_menu(
                        presets, 5,
                        |mins| format!("{mins} minutes before the timeout while connected to external power"),
                        |_, _, _, _| panic!("fixture must not persist preferences"),
                    ), scope, revision);
                    route_listed_setting_row(bp, &ctx, source, title, "5 minutes", true, open, step);
                } else {
                    // Same retirement path as power_rows after a failed preference read.
                    bp.settings.listed_dropdown.retire_row(POWER, source);
                }
                if let Some((section, row, pick)) =
                    bp.settings.listed_dropdown.draw(ui, screen, scale, &input, None)
                {
                    assert_eq!((section, row), (POWER, source));
                    restore_listed_choice(bp, section, row);
                    if let Some((_, index)) = &pick {
                        assert_eq!(presets[*index], 10);
                    }
                    outcome = Some(pick.is_some());
                }
            });
            textures.finish(&mut output);
            outcome
        };

        assert_eq!(drive(&mut bp, ac, Some(4), true, vec![]), None);
        assert_eq!(drive(&mut bp, ac, Some(4), false, vec![]), None);
        assert!(bp.settings.listed_dropdown.is_open());
        bp.focus.current = None;
        assert_eq!(drive(&mut bp, ac, Some(4), false, vec![(Press::B, false), (Press::A, false)]), None);
        assert!(!bp.settings.listed_dropdown.is_open());
        assert_eq!((bp.focus.current, bp.settings.last_focus), (Some(source), Some(source)));

        // A fresh reviewed choice still returns a pick (without running its effect).
        assert_eq!(drive(&mut bp, ac, Some(4), true, vec![]), None);
        assert_eq!(drive(&mut bp, ac, Some(4), false, vec![]), None);
        assert_eq!(drive(&mut bp, ac, Some(4), false, vec![(Press::Move(Dir::Down), false)]), None);
        assert_eq!(drive(&mut bp, ac, Some(4), false, vec![(Press::A, false)]), Some(true));
        assert!(!bp.settings.listed_dropdown.is_open());

        for (current, revision) in [
            (battery, 4), (replug, 4), (ChargeScope { wake: 4, ..ac }, 4), (ac, 5),
        ] {
            assert_eq!(drive(&mut bp, ac, Some(4), true, vec![]), None);
            assert_eq!(drive(&mut bp, ac, Some(4), false, vec![]), None);
            assert_eq!(drive(&mut bp, ac, Some(4), false, vec![(Press::Move(Dir::Down), false)]), None);
            bp.focus.current = None;
            assert_eq!(drive(&mut bp, current, Some(revision), false, vec![(Press::A, false)]), Some(false));
            assert!(!bp.settings.listed_dropdown.is_open());
            assert_eq!((bp.focus.current, bp.settings.last_focus), (Some(source), Some(source)));
        }
        assert_eq!(drive(&mut bp, ac, Some(4), true, vec![]), None);
        assert_eq!(drive(&mut bp, ac, Some(4), false, vec![]), None);
        bp.focus.current = None;
        assert_eq!(drive(&mut bp, ac, None, false, vec![(Press::A, false)]), Some(false));
        assert!(!bp.settings.listed_dropdown.is_open());
        assert_eq!((bp.focus.current, bp.settings.last_focus), (Some(source), Some(source)));

        // Restoration after read loss may open a fresh menu but cannot carry
        // forward the retired selection or the confirmation that closed it.
        assert_eq!(drive(&mut bp, ac, Some(6), true, vec![]), None);
        assert_eq!(drive(&mut bp, ac, Some(6), false, vec![]), None);
        assert!(bp.settings.listed_dropdown.is_open());
        assert_eq!(drive(&mut bp, ac, Some(6), false, vec![(Press::B, false)]), None);
        assert_eq!((bp.focus.current, bp.settings.last_focus), (Some(source), Some(source)));
    }

    #[test]
    fn w51_power_retired_charge_rows_reveal_toggle_and_consume_old_press_at_all_scales() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let id = |key: &str| Id::unique(("bp-set-row", POWER, key));
        let target = id("power-charge-limit-enable");
        let rows = [toggle("power-charge-limit-enable", "fixture", "", false, act(|_, _, _| {}))];
        let screen = Rect::from_min_size(egui::Pos2::ZERO, vec2(820.0, 680.0));
        for scale in [1.0, 1.25, 1.5] {
            let rect = Rect::from_min_size(pos2(220.0, 90.0), vec2(420.0, 64.0 * scale));
            for retired in [id("power-charge-limit-pct"), id("power-charge-limit-retry")] {
                let mut focus = Focus::default();
                let mut settings = SettingsState::default();
                focus.current = Some(retired);
                settings.last_focus = Some(retired);
                settings.pending_step = Some((retired, 1));
                for (press, expected) in [(true, false), (false, false), (true, true)] {
                    let mut activated = false;
                    let mut edge = Some(press);
                    let mut output = ctx.run_ui(egui::RawInput {
                        screen_rect: Some(screen), focused: true, ..Default::default()
                    }, |ui| {
                        focus.begin(ui, None, edge.take().unwrap_or(false));
                        restore_charge_focus(&mut focus, &mut settings, &rows);
                        let hit = SettingsPageLayout::steam_settings_row_item(
                            &mut focus, ui, ui.painter(), target, rect, screen, scale, false,
                        );
                        assert!(hit.focused && ui.clip_rect().contains_rect(rect));
                        activated |= hit.activated;
                    });
                    textures.finish(&mut output);
                    assert_eq!(settings.last_focus, Some(target));
                    assert!(settings.pending_step.is_none());
                    assert_eq!(activated, expected);
                }
            }
        }
    }

    #[test]
    fn w51_power_preference_revisions_keep_unchanged_refresh_but_reject_aba_and_loss() {
        let at = Instant::now();
        let mut initial = PowerPreferenceReadback {
            visit: 12, wake: 3, sampled: at, charge_revision: 0, sleep_revision: 0,
            charge: Some(Default::default()), sleep: Some(Default::default()),
        };
        initial.revise_from(None);
        let mut refreshed = PowerPreferenceReadback { sampled: at + PREFERENCE_READBACK_PERIOD, ..initial };
        refreshed.revise_from(Some(initial));
        assert!(refreshed.same_sleep(initial));
        assert!(refreshed.same_charge(initial));
        let mut changed = refreshed;
        changed.sleep.as_mut().unwrap().ac_dim_mins = 30;
        changed.revise_from(Some(refreshed));
        assert!(!changed.same_sleep(initial));
        assert!(changed.same_charge(initial));
        let mut restored = refreshed;
        restored.revise_from(Some(changed));
        assert_eq!(restored.sleep, initial.sleep);
        assert!(!restored.same_sleep(initial));
        let mut unreadable = restored;
        unreadable.charge = None;
        unreadable.revise_from(Some(restored));
        assert!(!unreadable.same_charge(initial));
        let mut recovered = restored;
        recovered.revise_from(Some(unreadable));
        assert_eq!(recovered.charge, initial.charge);
        assert!(!recovered.same_charge(initial));
        let mut wake = PowerPreferenceReadback { wake: 4, ..recovered };
        wake.revise_from(Some(recovered));
        assert!(!wake.same_sleep(recovered));
        assert!(!wake.same_charge(recovered));
    }

    #[test]
    fn w51_power_late_probe_never_gets_a_new_ttl_from_completion() {
        use armada_power::ChargeProbe::ReadOnly;
        let at = Instant::now();
        let scope = ChargeScope { visit: 7, wake: 3, input: None, power: ChargePowerStamp::default() };
        let just_before = at + CHARGE_CAP_TTL - Duration::from_millis(1);
        let memo = ChargeProbeMemo { scope, ticket: 0, request: at, running: false, observed: Some((just_before, armada_power::ChargeSettingsProbe::without_status(ReadOnly(80)))) };
        assert!(matches!(memo.clone().view_for(scope, just_before), ChargeView::Probe(armada_power::ChargeSettingsProbe { capability: ReadOnly(80), .. })));
        assert!(matches!(memo.view_for(scope, at + CHARGE_CAP_TTL), ChargeView::Stale));
        let late = at + CHARGE_CAP_TTL + Duration::from_secs(2);
        let memo = ChargeProbeMemo { scope, ticket: 0, request: at, running: false, observed: Some((late, armada_power::ChargeSettingsProbe::without_status(ReadOnly(80)))) };
        assert!(matches!(memo.view_for(scope, late), ChargeView::Stale));
        assert!(!charge_probe_fresh(at, at, at - Duration::from_millis(1)));
    }

    #[test]
    fn w52_power_headers_follow_real_controls_without_extra_focus_rows() {
        let field = |key: &str| choice(key, "fixture", "", String::new(), true, true,
            step_act(|_, _, _, _| panic!("heading must not change a timer")));
        let switch = |key: &str| toggle(key, "fixture", "", false,
            act(|_, _, _| panic!("heading must not change a switch")));
        for threshold in [false, true] {
            let mut rows = vec![
                Row::Info { label: t!("Battery").into(), value: String::new() },
                field("power-ac-sleep"), field("power-battery-saver"),
                switch("power-charge-limit-enable"), field("power-ac-dim"),
                field("power-battery-sleep"), switch("power-show-battery-percentage"),
                field("power-ac-saver"), field("power-battery-dim"),
            ];
            if threshold {
                rows.push(field("power-charge-limit-pct"));
            }
            order_power_rows(&mut rows);
            let headers: Vec<_> = rows.iter().enumerate().filter_map(|(index, row)| {
                power_group_heading(row).map(|title| (index, title))
            }).collect();
            let extra = usize::from(threshold);
            assert_eq!(headers, [
                (0, t!("Battery")),
                (2 + extra, t!("When on battery and idle")),
                (5 + extra, t!("When plugged in and idle")),
            ]);
            assert_eq!(rows.len(), 9 + extra);
        }
    }

    #[test]
    fn w51_power_official_order_preserves_action_identity_and_optional_threshold() {
        let keyed = |key: &str| toggle(key, key, "", false, act(|_, _, _| {}));
        let mut rows = vec![
            keyed("power-ac-sleep"), keyed("extra-a"), keyed("power-battery-saver"),
            keyed("power-charge-limit-enable"), keyed("power-ac-dim"),
            keyed("power-battery-sleep"), keyed("power-show-battery-percentage"), keyed("extra-b"),
            keyed("power-ac-saver"), keyed("power-battery-dim"), keyed("power-charge-limit-pct"),
        ];
        order_power_rows(&mut rows);
        let keys = rows.iter().map(|r| match r { Row::Toggle { key, .. } => key.as_str(), _ => unreachable!() }).collect::<Vec<_>>();
        assert_eq!(keys, ["power-show-battery-percentage", "power-charge-limit-enable",
            "power-charge-limit-pct", "power-battery-dim", "power-battery-saver",
            "power-battery-sleep", "power-ac-dim", "power-ac-saver", "power-ac-sleep", "extra-a", "extra-b"]);
        rows.retain(|r| !matches!(r, Row::Toggle { key, .. } if key == "power-charge-limit-pct"));
        order_power_rows(&mut rows);
        assert!(matches!(&rows[2], Row::Toggle { key, .. } if key == "power-battery-dim"));
        assert_eq!(rows.len(), 10);
    }

    #[test]
    fn w52_power_pending_does_not_cross_wake_reopen_ac_or_saved_revision() {
        use ChargePendingView::{Current, Idle, Retiring};
        let at = Instant::now();
        let scope = ChargeScope {
            visit: 7, wake: 3, input: None,
            power: ChargePowerStamp { revision: 1, source: Some(IdlePowerSource::Ac) },
        };
        let prefs = PowerPreferenceReadback {
            visit: scope.visit, wake: scope.wake, sampled: at, charge_revision: 4,
            sleep_revision: 2, charge: Some(Default::default()), sleep: None,
        };
        let old = Some((scope, prefs));
        assert_eq!(ChargePendingView::project(old, scope, prefs, true), Current);
        let replace_ac = ChargeScope {
            power: ChargePowerStamp { revision: 2, source: Some(IdlePowerSource::Battery) },
            ..scope
        };
        for next in [replace_ac, ChargeScope { visit: 8, ..scope }, ChargeScope { wake: 4, ..scope }] {
            let pending = ChargePendingView::project(old, next, prefs, true);
            assert_eq!(pending, Retiring);
            assert!(pending.blocks_edit());
        }
        assert_eq!(ChargePendingView::project(old, scope, prefs, false), Retiring);
        assert_eq!(ChargePendingView::project(old, scope,
            PowerPreferenceReadback { charge_revision: 5, charge: None, ..prefs }, true), Retiring);
        assert!(!ChargePendingView::project(None, scope, prefs, true).blocks_edit());
        assert_eq!(ChargePendingView::project(None, scope, prefs, true), Idle);
    }

    #[test]
    fn w52_m26s_charge_completion_rechecks_scope_and_saved_revision() {
        use armada_power::ChargeResult::{AlreadyObserved, Applied, Stale, Unconfirmed};
        let saved = PowerPreferenceReadback {
            visit: 3, wake: 4, sampled: Instant::now(), charge_revision: 5, sleep_revision: 6,
            charge: Some(armada_power::ChargeLimitPolicy { enabled: true, threshold_pct: 80 }),
            sleep: None,
        };
        let changed_then_restored = PowerPreferenceReadback { charge_revision: 7, ..saved };
        let new_visit = PowerPreferenceReadback { visit: 8, ..saved };
        let new_wake = PowerPreferenceReadback { wake: 9, ..saved };
        let missing_policy = PowerPreferenceReadback { charge: None, ..saved };
        let unrelated_sleep_revision = PowerPreferenceReadback { sleep_revision: 8, ..saved };
        for result in [Applied(80), AlreadyObserved(80), Unconfirmed(Some(70)), Stale] {
            assert_eq!(scoped_charge_completion(result, saved, Some(saved), true), result);
            assert_eq!(scoped_charge_completion(result, saved, Some(unrelated_sleep_revision), true), result);
            for observed in [None, Some(changed_then_restored), Some(new_visit), Some(new_wake), Some(missing_policy)] {
                assert_eq!(scoped_charge_completion(result, saved, observed, true), Stale);
            }
            assert_eq!(scoped_charge_completion(result, saved, Some(saved), false), Stale);
        }
    }

    #[test]
    fn w42_charge_receipt_strips_stale_values_and_expires_replaced_device() {
        use armada_power::ChargeResult::*;
        use ChargeReceiptView::*;

        assert_eq!(charge_receipt_view(None, true, None, true), Pending);
        assert_eq!(charge_receipt_view(Some(Applied(80)), true, Some((true, 80)), false), Outcome(Applied(80)));
        assert_eq!(charge_receipt_view(Some(Applied(80)), true, None, true), Verifying);
        assert_eq!(charge_receipt_view(Some(Applied(80)), true, None, false), Expired);
        assert_eq!(charge_receipt_view(Some(Applied(80)), true, Some((false, 80)), false), Expired);
        assert_eq!(charge_receipt_view(Some(AlreadyObserved(100)), false, Some((true, 100)), false), Expired);
        assert_eq!(charge_receipt_view(Some(Unconfirmed(Some(70))), true, Some((true, 70)), false),
            Outcome(Unconfirmed(Some(70))));
        assert_eq!(charge_receipt_view(Some(Unconfirmed(Some(70))), true, Some((true, 85)), false),
            Outcome(Unconfirmed(None)));
        assert_eq!(charge_receipt_view(Some(Unconfirmed(Some(70))), true, None, true),
            Outcome(Unconfirmed(None)));
        assert_eq!(charge_receipt_view(Some(Unconfirmed(Some(70))), true, Some((false, 70)), false), Expired);
    }

    #[test]
    fn w42_charge_capability_does_not_cross_power_visits_or_expiry() {
        use armada_power::ChargeProbe::ReadOnly;
        let at = Instant::now();
        let scope = ChargeScope { visit: 7, wake: 3, input: None, power: ChargePowerStamp::default() };
        let memo = ChargeProbeMemo { scope, ticket: 0, request: at, running: false, observed: Some((at, armada_power::ChargeSettingsProbe::without_status(ReadOnly(80)))) };
        assert!(matches!(memo.clone().view_for(scope, at), ChargeView::Probe(armada_power::ChargeSettingsProbe { capability: ReadOnly(80), .. })));
        assert!(matches!(memo.clone().view_for(ChargeScope { visit: 8, ..scope }, at), ChargeView::Waiting));
        assert!(matches!(memo.clone().view_for(ChargeScope { wake: 4, ..scope }, at), ChargeView::Waiting));
        assert!(matches!(memo.clone().view_for(scope, at + CHARGE_CAP_TTL), ChargeView::Stale));
        assert!(matches!(ChargeProbeMemo { running: true, ..memo }.view_for(scope, at), ChargeView::Stale));
    }

    #[test]
    fn w48_charge_observed_power_change_refresh_loss_and_replug_retire_old_scope() {
        use IdlePowerSource::{Ac, Battery};
        let ctx = egui::Context::default();
        let at = Instant::now();
        let scope = ChargeGate::capture(&ctx, 7).scope.boundary();
        let ac = ChargePowerObservation::observe(None, scope, at, at, Some(Ac));
        let next = at + Duration::from_secs(4);
        let refresh = ChargePowerObservation::observe(Some(ac), scope, next, next, Some(Ac));
        assert_eq!(ac.stamp, refresh.stamp);
        ctx.data_mut(|d| d.insert_temp(ChargePowerObservation::key(), ac));
        let old = ChargeGate::capture(&ctx, 7);
        assert!(old.live(&ctx));
        let unplug = ChargePowerObservation::observe(Some(ac), scope, next, next, Some(Battery));
        ctx.data_mut(|d| d.insert_temp(ChargePowerObservation::key(), unplug));
        assert!(!old.live(&ctx));
        let replug = ChargePowerObservation::observe(Some(unplug), scope, next, next, Some(Ac));
        assert_ne!(replug.stamp, ac.stamp); // same AC value is not the same observation.
        let lost = ChargePowerObservation::observe(Some(replug), scope, next, next, None);
        assert_eq!(lost.stamp.source, None);
        assert_ne!(lost.stamp, ChargePowerStamp::default());
        let expired = at + IDLE_POWER_MAX_AGE;
        assert_eq!(ac.view(scope, expired).source, None);
        let delayed = ChargePowerObservation::observe(Some(ac), scope, next, expired, Some(Ac));
        assert_ne!(delayed.stamp, ac.stamp);
        assert_eq!(ac.view(ChargeScope { visit: 8, ..scope }, at), ChargePowerStamp::default());
        assert_eq!(ac.view(ChargeScope { wake: scope.wake.wrapping_add(1), ..scope }, at), ChargePowerStamp::default());
    }

    #[test]
    fn w52_battery_read_recovery_uses_current_writable_readback_not_retired_receipt() {
        use ChargeEditMode::{ApplyConfigured, Retry};
        let configured = armada_power::ChargeLimitPolicy { enabled: true, threshold_pct: 85 };
        // A failed write left 70%. Reentry or an AC change removed the old
        // receipt; a new proven mismatch is sufficient to offer a new request.
        assert_eq!(charge_recovery_mode(Some(configured), Some(70), None), Some(ApplyConfigured));
        assert_eq!(charge_recovery_mode(Some(configured), Some(85), None), None);
        assert_eq!(charge_recovery_mode(Some(configured), Some(70), Some(7)), Some(Retry(7)));
        assert_eq!(charge_recovery_mode(Some(configured), Some(85), Some(7)), None);
        assert_eq!(charge_recovery_mode(Some(configured), None, Some(7)), None);
        assert_eq!(charge_recovery_mode(None, Some(70), None), None);

        let off = armada_power::ChargeLimitPolicy { enabled: false, ..configured };
        let full = armada_power::ChargeLimitPolicy { threshold_pct: 100, ..configured };
        for no_limit in [off, full] {
            assert_eq!(charge_recovery_mode(Some(no_limit), Some(100), None), None);
            assert_eq!(charge_recovery_mode(Some(no_limit), Some(100), Some(7)), None);
            assert_eq!(charge_recovery_mode(Some(no_limit), Some(85), None), Some(ApplyConfigured));
        }
        assert_eq!(off.threshold_pct, 85);
    }

    #[test]
    fn w52_battery_read_reprobes_transient_unavailability_without_granting_write() {
        use armada_power::ChargeProbe::{ReadOnly, Unknown, Unsupported};
        let request = Instant::now();
        let sampled = request + Duration::from_secs(1);
        let retry = sampled + CHARGE_UNAVAILABLE_RETRY;
        let scope = ChargeGate::capture(&egui::Context::default(), 7).scope;
        for probe in [Unknown, ReadOnly(70), Unsupported] {
            let transient = !matches!(probe, Unsupported);
            let memo = ChargeProbeMemo { scope, ticket: 0, request, running: false, observed: Some((sampled, armada_power::ChargeSettingsProbe::without_status(probe))) };
            assert!(!memo.due(retry - Duration::from_millis(1)));
            assert_eq!(memo.due(retry), transient);
            assert!(memo.clone().view_for(scope, retry).writable().is_none());
            assert!(memo.due(request + CHARGE_CAP_TTL));
        }
    }

    #[test]
    fn w52_guide_unknown_saved_limit_is_not_a_disabled_on_or_off_snapshot() {
        let on = armada_power::ChargeLimitPolicy { enabled: true, threshold_pct: 85 };
        let off = armada_power::ChargeLimitPolicy { enabled: false, ..on };
        for (saved, expected) in [(on, true), (off, false)] {
            let row = charge_enabled_row(Some(saved), false, "fixture", act(|_, _, _| {}));
            assert!(matches!(row, Row::Toggle { on, enabled: false, .. } if on == expected));
        }
        let row = charge_enabled_row(None, false, "fixture", act(|_, _, _| panic!("no edit")));
        assert!(matches!(row, Row::Choice { key, value, at_start: true, at_end: true,
            slider_fraction: None, .. } if key == "power-charge-limit-enable" && value == t!("Unknown")));
    }

    #[test]
    fn w52_m24r_settings_display_retires_noncurrent_and_pending_observations() {
        use hardware_info::BatteryStatus::*;
        for status in [Charging, Full, NotCharging, Unknown] {
            assert_eq!(active_charge_display(false, ChargePendingView::Idle, (Some(80), status), None, None),
                (None, Unknown, None));
            assert_eq!(active_charge_display(true, ChargePendingView::Current, (Some(80), status), None, None),
                (None, Unknown, None));
            assert_eq!(active_charge_display(true, ChargePendingView::Retiring, (Some(80), status), None, None),
                (None, Unknown, None));
        }
    }

    #[test]
    fn w52_guide_same_limit_does_not_imply_charging_full_or_protection() {
        use armada_power::{ChargeProbe, ChargeSettingsProbe};
        use hardware_info::BatteryStatus::*;
        let at = Instant::now();
        let ac = ChargePowerStamp { revision: 1, source: Some(IdlePowerSource::Ac) };
        let scope = ChargeScope { visit: 7, wake: 2, input: None, power: ac };
        for status in [Charging, Full, NotCharging, Unknown] {
            let probe = ChargeSettingsProbe { capability: ChargeProbe::ReadOnly(70), status };
            let memo = ChargeProbeMemo { scope, ticket: 0, request: at, running: false, observed: Some((at, probe)) };
            let live = memo.clone().view_for(scope, at);
            assert_eq!(live.readback(true, ChargePendingView::Idle), (Some(70), status));
            assert_eq!(live.readback(true, ChargePendingView::Current), (None, Unknown));
            assert_eq!(live.readback(true, ChargePendingView::Retiring), (None, Unknown));
            assert_eq!(live.readback(false, ChargePendingView::Idle), (None, Unknown));
            assert!(live.writable().is_none());
            for changed in [
                ChargeScope { wake: 3, ..scope },
                ChargeScope { power: ChargePowerStamp { revision: 2, source: Some(IdlePowerSource::Battery) }, ..scope },
                ChargeScope { power: ChargePowerStamp { revision: 3, ..ac }, ..scope },
            ] {
                assert_eq!(memo.clone().view_for(changed, at).readback(true, ChargePendingView::Idle), (None, Unknown));
            }
        }
    }

    #[test]
    fn w48_charge_levels_rebuild_from_saved_policy_without_turning_unknown_off() {
        let off = armada_power::ChargeLimitPolicy { enabled: false, threshold_pct: 85 };
        assert!(!charge_threshold_visible(Some(off)));
        assert!(charge_threshold_visible(None));
        let reenabled = armada_power::ChargeLimitPolicy { enabled: true, ..off };
        assert!(charge_threshold_visible(Some(reenabled)));
        assert_eq!(reenabled.threshold_pct, 85);
        assert_eq!(step_charge_limit_pct(reenabled.threshold_pct, 1), 90);
        assert_eq!(off.effective_dbus_level(), 0);
    }

    #[test]
    fn w48_failed_charge_readback_cannot_resurrect_old_confirmation_or_failure_value() {
        use armada_power::ChargeResult::{Applied, Unconfirmed};
        use ChargeReceiptView::{Expired, Outcome, Verifying};
        let mut evidence = ChargeReceiptEvidence::default();
        assert_eq!(evidence.project(Some(Applied(80)), true, None, true), Verifying);
        assert_eq!(evidence.project(Some(Applied(80)), true, Some((true, 80)), false), Outcome(Applied(80)));
        assert_eq!(evidence.project(Some(Applied(80)), true, None, false), Expired);
        assert_eq!(evidence.project(Some(Applied(80)), true, Some((true, 80)), false), Expired);
        let mut failure = ChargeReceiptEvidence::default();
        assert_eq!(failure.project(Some(Unconfirmed(Some(70))), true, None, true), Outcome(Unconfirmed(None)));
        assert!(!failure.lost_failure_value);
        assert_eq!(failure.project(Some(Unconfirmed(Some(70))), true, None, false), Outcome(Unconfirmed(None)));
        assert_eq!(failure.project(Some(Unconfirmed(Some(70))), true, Some((true, 70)), false), Outcome(Unconfirmed(None)));
    }

    #[test]
    fn w52_m27e_charge_probe_publication_requires_the_original_transaction_ticket() {
        let start = Instant::now();
        let scope = ChargeScope { visit: 7, wake: 3, input: None, power: ChargePowerStamp::default() };
        let old = ChargeProbeMemo { scope, ticket: 10, request: start, running: true, observed: None };
        assert!(old.can_publish(scope, 10, start));
        // Same page, source and timestamp do not authorize a probe once
        // a newer charge edit begins, or after the same page resumes.
        assert!(!old.can_publish(scope, 11, start));
        assert!(!old.belongs_to(scope, 11));
        let resumed = ChargeScope { wake: 4, ..scope };
        assert!(!old.can_publish(resumed, 10, start));
        let new = ChargeProbeMemo { scope: resumed, ticket: 11, ..old };
        assert!(new.can_publish(resumed, 11, start));
        assert!(!new.can_publish(resumed, 11, start + Duration::from_millis(1)));
        assert!(!ChargeProbeMemo { running: false, ..new }.can_publish(resumed, 11, start));
    }

    #[test]
    fn w52_m27e_charge_display_does_not_revive_old_full_threshold_on_resume() {
        use armada_power::{ChargeProbe::ReadOnly, ChargeResult::Applied, ChargeSettingsProbe};
        use ChargeReceiptView::{Expired, Outcome, Verifying};
        let start = Instant::now();
        let sampled = start + Duration::from_millis(10);
        let old_passive = Some(100);
        let mut receipt = ChargeReceiptEvidence::default();

        // A successful transaction does not turn its result into a sample.
        assert_eq!(receipt.project(Some(Applied(80)), true, None, true), Verifying);
        assert_eq!(corroborated_passive_threshold(old_passive, None), None);
        assert_eq!(receipt.project(Some(Applied(80)), true, Some((true, 80)), false), Outcome(Applied(80)));
        assert_eq!(corroborated_passive_threshold(old_passive, Some(80)), None);
        assert_eq!(corroborated_passive_threshold(Some(80), Some(80)), Some(80));

        // Simulate the first failed probe, then a genuinely measured 100%.
        receipt.observe_completed_probe(Applied(80), None, start, sampled);
        assert_eq!(receipt.project(Some(Applied(80)), true, Some((true, 80)), false), Expired);
        let failed = ChargeView::Probe(ChargeSettingsProbe::without_status(armada_power::ChargeProbe::Unknown));
        let recovered = ChargeView::Probe(ChargeSettingsProbe::without_status(ReadOnly(100)));
        for (view, expected) in [(failed, None), (recovered, Some(100))] {
            let (threshold, _) = view.readback(true, ChargePendingView::Idle);
            assert_eq!(corroborated_passive_threshold(old_passive, threshold), expected);
        }
    }

    #[test]
    fn w52_charge_refresh_retires_unpainted_bad_readback_without_resurrecting() {
        use armada_power::ChargeResult::{AlreadyObserved, Applied};
        use ChargeReceiptView::{Expired, Outcome, Verifying};

        let start = Instant::now();
        let sampled = start + Duration::from_secs(1);
        let readback = Some((true, 80));
        for result in [Applied(80), AlreadyObserved(80)] {
            for (completed, at) in [
                (None, sampled),              // provider/battery read unavailable
                (Some((false, 80)), sampled), // restarted daemon or replacement target
                (Some((true, 75)), sampled),  // changed hardware threshold
                (readback, start + CHARGE_CAP_TTL), // completed too late to trust
            ] {
                let mut evidence = ChargeReceiptEvidence::default();
                assert_eq!(evidence.project(Some(result), true, readback, false), Outcome(result));
                // The bad result is published in the background; no row paints it.
                evidence.observe_completed_probe(result, completed, start, at);
                assert_eq!(evidence.project(Some(result), true, None, true), Expired);
                assert_eq!(evidence.project(Some(result), true, readback, false), Expired);
            }

            let mut healthy = ChargeReceiptEvidence::default();
            assert_eq!(healthy.project(Some(result), true, None, true), Verifying);
            healthy.observe_completed_probe(result, readback, start, sampled);
            assert_eq!(healthy.project(Some(result), true, readback, false), Outcome(result));
        }
    }

    #[test]
    fn w52_charge_refresh_drops_unpainted_failure_value_without_losing_failure() {
        use armada_power::ChargeResult::Unconfirmed;
        use ChargeReceiptView::Outcome;

        let start = Instant::now();
        let result = Unconfirmed(Some(70));
        let mut evidence = ChargeReceiptEvidence::default();
        assert_eq!(evidence.project(Some(result), true, Some((true, 70)), false), Outcome(result));
        evidence.observe_completed_probe(result, None, start, start + Duration::from_secs(1));
        assert_eq!(evidence.project(Some(result), true, None, true), Outcome(Unconfirmed(None)));
        assert_eq!(evidence.project(Some(result), true, Some((true, 70)), false), Outcome(Unconfirmed(None)));
    }

    #[test]
    fn w45_charge_gate_revokes_pre_sleep_requests_and_samples() {
        use crate::odin_resume::{Action, Input};
        let (input, transition) = Input::test_pair();
        let gate_at = |wake| ChargeGate {
            scope: ChargeScope { visit: 7, wake, input: Some(input.stamp()), power: ChargePowerStamp::default() },
            input: Some(input.clone()),
        };
        let displayed = gate_at(3);
        assert!(displayed.current_at(3));
        transition(Action::PrepareForSleep);
        assert!(!displayed.current_at(3));
        assert!(!gate_at(3).current_at(3)); // a freshly captured prepare stamp is also blocked
        transition(Action::Resume);
        assert!(!displayed.current_at(4));
        let resumed = gate_at(4);
        assert!(resumed.current_at(4));
        assert!(!resumed.current_at(5)); // even a coalesced wake retires the sample
        transition(Action::MonitorLost);
        assert!(!resumed.current_at(4));
    }

    #[test]
    fn w37_sleep_merged_receipt_uses_actual_saved_siblings() {
        let ctx = egui::Context::default();
        let mut current = PowerSleepPolicy::default();
        let mut proposed = current;
        proposed.ac_sleep_mins = 30;
        let mut merged = proposed;
        merged.battery_dim_mins = 15;
        assert!(publish_sleep_preference_with(&mut current, proposed, &ctx, |_| Ok(merged)));
        assert_eq!(current, merged);
        let revision = Id::unique(display_ergonomics::POWER_SLEEP_POLICY_REV_CTX_KEY);
        assert_eq!(ctx.data(|d| d.get_temp::<u64>(revision)), Some(1));
        assert!(!publish_sleep_preference_with(&mut current, proposed, &ctx,
            |_| Err(ErrorKind::WouldBlock.into())));
        assert_eq!(current, merged);
        assert_eq!(ctx.data(|d| d.get_temp::<u64>(revision)), Some(1));
    }

    #[test]
    fn w16_charge_conflict_between_reads_zero_save(){
        let old=armada_power::ChargeLimitPolicy::default();let mut next=old;next.enabled=true;
        let n=Cell::new(0);
        assert!(persist_charge_policy_with(old,next,||{n.set(n.get()+1);Ok(Some(if n.get()==1{old}else{next}))},||panic!("stale save")).is_err());
    }

    #[test]
    fn w52_m27u_charge_control_note_reports_mismatch_from_probe_even_before_passive_corroboration() {
        use armada_power::{ChargeProbe::ReadOnly, ChargeSettingsProbe};
        let configured = armada_power::ChargeLimitPolicy { enabled: true, threshold_pct: 85 };
        let view = ChargeView::Probe(ChargeSettingsProbe::without_status(ReadOnly(70)));
        // Passive battery worker still lags (None), but Settings probe already observed 70% != 85%.
        assert_eq!(
            charge_control_note(ChargePendingView::Idle, Some(configured), Some(70), &view, true),
            t!("Configured charge limit differs from the hardware reading")
        );
        assert_eq!(
            charge_control_note(ChargePendingView::Idle, Some(configured), Some(70), &view, false),
            format!("{} · {}", t!("Configured charge limit differs from the hardware reading"), view.message())
        );
        assert_eq!(
            charge_control_note(ChargePendingView::Idle, Some(configured), Some(85), &view, true),
            view.message()
        );
        assert_eq!(
            charge_control_note(ChargePendingView::Current, Some(configured), Some(70), &view, false),
            t!("Charge limit request pending")
        );
        assert_eq!(
            charge_control_note(ChargePendingView::Retiring, Some(configured), Some(70), &view, false),
            t!("Charge limit review expired; effect not confirmed")
        );
        assert_eq!(
            charge_control_note(ChargePendingView::Idle, None, Some(70), &view, false),
            t!("Charge limit preference could not be read")
        );
    }

    #[test]
    fn w52_m27u_charge_receipt_retires_unconfirmed_once_same_generation_matches_target() {
        use armada_power::ChargeResult::{Stale, Unconfirmed};
        use ChargeReceiptView::{Expired, Outcome};

        // Delayed hardware convergence: write returned Unconfirmed(Some(70)), then fresh probe reads 80%.
        let mut evidence = ChargeReceiptEvidence::default();
        assert_eq!(
            evidence.project_for_expected(Some(Unconfirmed(Some(70))), 80, true, Some((true, 70)), false),
            Outcome(Unconfirmed(Some(70)))
        );
        // Once hardware reads 80% on the same generation, stale failure receipt retires as Expired (never Applied).
        assert_eq!(
            evidence.project_for_expected(Some(Unconfirmed(Some(70))), 80, true, Some((true, 80)), false),
            Expired
        );
        // Later drift back to 70% must not resurrect the retired failure receipt.
        assert_eq!(
            evidence.project_for_expected(Some(Unconfirmed(Some(70))), 80, true, Some((true, 70)), false),
            Expired
        );

        // Same convergence rule for a Stale receipt and background observe_completed_probe_for_expected.
        let start = Instant::now();
        let sampled = start + Duration::from_millis(50);
        let mut bg = ChargeReceiptEvidence::default();
        bg.observe_completed_probe_for_expected(Stale, 80, Some((true, 80)), start, sampled);
        assert_eq!(bg.project_for_expected(Some(Stale), 80, true, Some((true, 80)), false), Expired);

        // A different-generation 80% also expires (already handled by charge_receipt_view).
        let mut replaced = ChargeReceiptEvidence::default();
        assert_eq!(
            replaced.project_for_expected(Some(Unconfirmed(Some(70))), 80, true, Some((false, 80)), false),
            Expired
        );
    }

    #[test]
    fn w53_m28y_save_failure_does_not_follow_new_input_or_preference_readback() {
        use IdlePowerSource::{Ac, Battery};
        let power = ChargePowerStamp { revision: 4, source: Some(Ac) };
        let scope = ChargeScope { visit: 7, wake: 3, input: None, power };
        let readback = PowerPreferenceReadback {
            visit: 7, wake: 3, sampled: Instant::now(), charge_revision: 2, sleep_revision: 2,
            charge: Some(Default::default()), sleep: None,
        };
        let failure = ChargeSaveFailure { scope, readback };
        assert!(failure.is_current(scope, readback, true));
        assert!(!failure.is_current(scope, readback, false));
        assert!(failure.is_current(scope, PowerPreferenceReadback {
            sleep_revision: 3, ..readback
        }, true)); // unrelated preference
        for changed in [
            ChargeScope { visit: 8, ..scope },
            ChargeScope { wake: 4, ..scope },
            ChargeScope { power: ChargePowerStamp { revision: 5, source: Some(Battery) }, ..scope },
            ChargeScope { power: ChargePowerStamp { revision: 6, ..power }, ..scope },
        ] {
            assert!(!failure.is_current(changed, readback, true));
        }
        // A failure must not return after a lost/recovered or changed-away/
        // changed-back preference, even if the saved target compares equal.
        for changed in [
            PowerPreferenceReadback { charge_revision: 3, charge: None, ..readback },
            PowerPreferenceReadback { charge_revision: 4, ..readback },
        ] {
            assert!(!failure.is_current(scope, changed, true));
        }
    }

    #[test]
    fn w53_power_battery_rows_reject_stale_source_fields_across_reentry() {
        use hardware_info::{BatteryHealthTelemetry, BatteryStatus::*, DisplayLocale};
        use native_power::{BatteryUiSnapshot, HeaderBatteryDisplay};
        use IdlePowerSource::{Ac, Battery};

        let at = Instant::now();
        let wake = 7;
        let before = ChargeScope { visit: 3, wake, input: None, power: ChargePowerStamp::default() };
        let reopened = ChargeScope { visit: 4, ..before };
        let unplug_at = at + Duration::from_millis(100);
        let replug_at = at + Duration::from_millis(200);
        let ac = ChargePowerObservation::observe(None, before, at, at, Some(Ac));
        let unplug = ChargePowerObservation::observe(Some(ac), before, unplug_at, unplug_at, Some(Battery));
        let replug = ChargePowerObservation::observe(Some(unplug), reopened, replug_at, replug_at, Some(Ac));
        let pack = |sampled_at, ac, phase, detail: &str| BatteryUiSnapshot {
            display: HeaderBatteryDisplay::from_observation(
                Some(70), Some(ac), false, false, Some(ac), false, false,
            ),
            detail: detail.into(),
            phase,
            worker_ticket: Some((sampled_at, wake)),
        };
        let old_ac = pack(at, true, Charging, "70% · Charging · 1h 25m · 8 W");
        let new_battery = pack(unplug_at, false, Discharging, "70% · 3h 00m · 5 W");
        let new_ac = pack(replug_at, true, Charging, &old_ac.detail);
        let stable = IdlePolicyView::project(before, at, Some(ac), None);
        let transition = IdlePolicyView::project(before, unplug_at, Some(unplug), None);
        let after_b = IdlePolicyView::project(reopened, replug_at, Some(unplug), None);
        let recovered_ac = IdlePolicyView::project(reopened, replug_at, Some(replug), None);
        let health = BatteryHealthTelemetry {
            status: Charging,
            power_now_uw: Some(8_000_000),
            temperature_deci_c: Some(370),
            ..Default::default()
        };
        assert!(after_b.power.is_none(), "old visit may suppress but cannot authorize");
        assert!(settings_battery_snapshot(stable.battery, &old_ac).is_some());
        assert!(settings_battery_snapshot(transition.battery, &old_ac).is_none());
        assert!(settings_battery_snapshot(after_b.battery, &old_ac).is_none());
        assert!(settings_battery_snapshot(recovered_ac.battery, &old_ac).is_none(),
            "the same AC and equal percent cannot revive the old pack after replug");
        assert!(settings_battery_snapshot(transition.battery, &new_battery).is_some());
        assert!(settings_battery_snapshot(recovered_ac.battery, &new_ac).is_some());

        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let key = "power-show-battery-percentage";
        let id = Id::unique(("bp-set-row", POWER, key));
        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(820.0, 680.0));
        for locale in [DisplayLocale::En, DisplayLocale::ZhCn, DisplayLocale::Fr] {
            for scale in [1.0, 1.5] {
                let mut focus = Focus::default();
                focus.current = Some(id);
                let mut settings = SettingsState::default();
                settings.last_focus = Some(id);
                for (source, pack, sample, is_live) in [
                    (stable.battery, &old_ac, (at, health), true),
                    (transition.battery, &old_ac, (at, health), false),
                    (after_b.battery, &old_ac, (at, health), false),
                    (recovered_ac.battery, &old_ac, (at, health), false),
                    (recovered_ac.battery, &new_ac, (replug_at, health), true),
                ] {
                    let battery = settings_battery_snapshot(source, pack);
                    let row = settings_battery_summary(battery);
                    let Row::Info { value, .. } = &row else { unreachable!() };
                    assert_eq!(value.contains("1h 25m"), is_live);
                    assert_eq!(value.contains("8 W"), is_live);
                    let label = settings_battery_health(Some(sample), source, battery.is_some(), locale);
                    assert_eq!(label.contains("8.0"), is_live);
                    assert_eq!(label.contains(Charging.label(locale)), is_live);
                    assert!(label.contains("37.0"));
                    let mut rows = vec![row, toggle(key, t!("Show battery percentage"), "", false,
                        act(|_, _, _| panic!("a readout cannot activate a write")))];
                    order_power_rows(&mut rows);
                    let mut output = ctx.run_ui(egui::RawInput {
                        screen_rect: Some(screen), focused: true, ..Default::default()
                    }, |ui| {
                        focus.begin(ui, None, false);
                        restore_charge_focus(&mut focus, &mut settings, &rows);
                        let rect = Rect::from_min_size(pos2(220.0, 90.0), vec2(420.0, 64.0 * scale));
                        let hit = SettingsPageLayout::steam_settings_row_item(
                            &mut focus, ui, ui.painter(), id, rect, screen, scale, false,
                        );
                        assert!(hit.focused);
                        assert!(!hit.activated);
                    });
                    textures.finish(&mut output);
                    assert_eq!(settings.last_focus, Some(id));
                }
            }
        }
    }

    #[test]
    fn m42n_charge_contact_and_pending_target_do_not_cross_a_failed_edit_or_replug() {
        use armada_power::ChargeLimitPolicy;
        use IdlePowerSource::{Ac, Battery};
        let now = Instant::now();
        let boundary = ChargeScope { visit: 9, wake: 3, input: None, power: ChargePowerStamp::default() };
        let origin = ChargeScope { power: ChargePowerStamp { revision: 2, source: Some(Ac) }, ..boundary };
        let old = ChargeLimitPolicy { enabled: true, threshold_pct: 80 };
        // The released right arrow wins over the simultaneous left repeat,
        // exactly as in the native range painter; only that chosen edge is saved.
        let chosen = super::super::system::recording_slider_input_delta(
            Some(Dir::Left), Some(-1), (false, true), (false, false));
        assert_eq!(chosen, Some(1));
        let next = adjust_charge_threshold(old, chosen.unwrap()).unwrap();
        assert_eq!(next.threshold_pct, 81);
        let prefs = PowerPreferenceReadback { visit: 9, wake: 3, sampled: now,
            charge_revision: 4, sleep_revision: 0, charge: Some(old), sleep: None };
        let mut io = PowerPreferenceIo::default();
        io.present(Some(boundary), 10);
        let press = io.charge_contact_epoch(origin, 10).unwrap();
        let work = PowerPreferenceWork::Charge { before: old, after: next, scope: origin, apply: None };
        let edit = io.start(work.clone(), now).unwrap();
        assert!(io.start(work, now).is_none(), "same-frame repeat cannot replace the admitted target");
        assert_eq!(io.saving_charge(origin, prefs, now, 10), Some(next));
        for (revision, source) in [(3, Battery), (4, Ac)] {
            let changed = ChargeScope { power: ChargePowerStamp { revision, source: Some(source) }, ..origin };
            assert_eq!(io.saving_charge(changed, prefs, now, 10), None);
        }
        assert_eq!(io.charge_contact_epoch(origin, 10), None);
        assert!(io.complete(edit.id, PowerPreferenceResult::Charge { observed: Some(old), saved: false }));
        assert!(io.take(now, 10).is_some());
        assert_eq!(io.saving_charge(origin, prefs, now, 10), None);
        let fresh = io.charge_contact_epoch(origin, 10).unwrap();
        assert_ne!(press, fresh, "an unchanged readback cannot re-arm a prior touch release");
        assert_eq!(io.charge_contact_epoch(origin, 11), Some(fresh));
        assert_eq!(io.charge_contact_epoch(origin, 12), None, "unpainted visit");
    }

    #[test]
    fn m42n_charge_pack_recovery_does_not_revive_identical_pre_gap_readings() {
        use IdlePowerSource::{Ac, Battery};
        let t = Instant::now();
        let boundary = ChargeScope { visit: 7, wake: 3, input: None, power: ChargePowerStamp::default() };
        let observed = |prev, at, src| ChargePowerObservation::observe(prev, boundary, at, at, src);
        let ac = observed(None, t, Some(Ac));
        let stable = observed(Some(ac), t + Duration::from_millis(10), Some(Ac));
        assert!(stable.battery.after_change(Some(t)), "uninterrupted refresh preserves a live pack");
        let lost = observed(Some(stable), t + Duration::from_millis(20), None);
        let requested = t + Duration::from_millis(30);
        let recovered = t + Duration::from_millis(40);
        let returned = ChargePowerObservation::observe(Some(lost), boundary, requested, recovered, Some(Ac));
        assert_ne!(returned.stamp, ac.stamp);
        assert!(returned.battery.matches_source(Some(true)));
        assert!(!returned.battery.matches_source(Some(false)));
        assert!(!returned.battery.after_change(Some(t)), "equal AC/threshold after an unknown interval is not the old sample");
        assert!(!returned.battery.after_change(None));
        assert!(!returned.battery.after_change(Some(requested)), "a pack from inside the recovery read is not newer than its evidence");
        assert!(returned.battery.after_change(Some(recovered)));
        let expired = recovered + IDLE_POWER_MAX_AGE;
        let resumed = observed(Some(returned), expired, Some(Ac));
        assert!(!resumed.battery.after_change(Some(recovered)), "silence and an explicit failed observation both break continuity");
        let unplugged = observed(Some(resumed), expired + Duration::from_millis(10), Some(Battery));
        assert!(!unplugged.battery.matches_source(Some(true)));
        assert!(unplugged.battery.matches_source(Some(false)));
    }

    #[test]
    fn w53_m28y_charge_display_never_corroborates_a_previous_source_by_percentage() {
        use IdlePowerSource::{Ac, Battery};
        use hardware_info::BatteryStatus::*;
        // The saved/requested 85% is not a current hardware percentage.
        let configured = armada_power::ChargeLimitPolicy { enabled: true, threshold_pct: 85 };
        assert_eq!(charge_pending_description(configured), format!("{}: 85%", t!("Charge limit request pending")));
        assert_eq!(active_charge_display(true, ChargePendingView::Current, (Some(85), Charging), None, Some(Ac)),
            (None, Unknown, None));
        assert_eq!(passive_charge_display_for_source(Some(70), Some(70), Charging, Some(true), Some(Ac)),
            (Some(70), Charging, Some(true)));
        // First post-unplug probe sees the same threshold, but the battery
        // worker has not yet published a frame for the new source.
        assert_eq!(passive_charge_display_for_source(Some(70), Some(70), Charging, Some(true), Some(Battery)),
            (None, Unknown, None));
        assert_eq!(passive_charge_display_for_source(Some(70), Some(70), Discharging, None, Some(Battery)),
            (None, Unknown, None));
        assert_eq!(passive_charge_display_for_source(Some(70), None, Discharging, Some(false), Some(Battery)),
            (None, Discharging, Some(false)));
        assert_eq!(passive_charge_display_for_source(Some(70), Some(70), Discharging, Some(false), Some(Battery)),
            (Some(70), Discharging, Some(false)));
        assert_eq!(passive_charge_display_for_source(Some(70), Some(70), Discharging, Some(false), Some(Ac)),
            (None, Unknown, None));
    }
}

pub(crate) use display_ergonomics::PowerSleepPolicy;
pub(crate) use display_ergonomics::{POWER_SLEEP_POLICY_FILENAME, POWER_SLEEP_MAX_MINS};
pub(crate) const POWER_SLEEP_PRESETS_MINS: [u16; 6] = [0, 5, 10, 15, 30, 60];
const _: () = assert!(POWER_SLEEP_PRESETS_MINS[5] <= POWER_SLEEP_MAX_MINS);
