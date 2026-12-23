//! Review-only native Turnip read broker. Not reachable in a production build.
//!
//! Every Live value and Key must come from the trusted host. A plugin name,
//! renderer payload, saved/session grant or generic Loader approval cannot
//! construct that proof. Do not wire this until both live incarnation sources
//! and the native acknowledgement/dispatch/delivery lifecycle are reviewed.
use super::{ARMADA_PLUGIN, LSFG_PLUGIN, turnip_read_ingress::is_exact_read};
use serde_json::Value;
use std::{
    num::{NonZeroU32, NonZeroU64},
    time::{Duration, Instant},
};

const TTL: Duration = Duration::from_secs(30);

#[derive(Clone, Copy)]
struct Live<'a> {
    // view is unique for this document; either generation advancing invalidates it.
    view: NonZeroU64,
    view_gen: NonZeroU64,
    context_gen: NonZeroU64,
    open: bool,
    owner: Option<NonZeroU64>,
    running: bool,
    running_appid: Option<NonZeroU32>,
    viewed_appid: Option<NonZeroU32>,
    // These roles require independently verified, non-reusable live epochs.
    source: Option<(&'a str, NonZeroU64)>,
    target: Option<(&'a str, NonZeroU64)>,
    // Separate, trusted revision of the exact factory/override inputs.
    config_revision: Option<NonZeroU64>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Scope {
    view: NonZeroU64,
    view_gen: NonZeroU64,
    context_gen: NonZeroU64,
    owner: NonZeroU64,
    source: NonZeroU64,
    read: ReadScope,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ReadScope {
    appid: NonZeroU32,
    target: NonZeroU64,
    config_revision: NonZeroU64,
}

struct Readback {
    // The hypothetical provider must observe the same independently verified
    // target and config inputs on both sides of the projection. Two echoes
    // of the review scope, or two samples of names, cannot serve as evidence.
    before: ReadScope,
    after: ReadScope,
    projected: Value,
}

// The preflight must establish its own scope without reading config content.
// The closure represents the exact prepared inputs, not a second path lookup.
struct PreparedRead<F> {
    observed: ReadScope,
    read: F,
}

struct AcquiredRead {
    key: Key,
    readback: Option<Readback>,
}

impl Live<'_> {
    fn scope(&self) -> Option<Scope> {
        let (source, source_epoch) = self.source?;
        let (target, target_epoch) = self.target?;
        let appid = self.running_appid?;
        if !self.open || !self.running || self.viewed_appid != Some(appid)
            || source != LSFG_PLUGIN || target != ARMADA_PLUGIN
        {
            return None;
        }
        Some(Scope {
            view: self.view,
            view_gen: self.view_gen,
            context_gen: self.context_gen,
            owner: self.owner?,
            source: source_epoch,
            read: ReadScope {
                appid,
                target: target_epoch,
                config_revision: self.config_revision?,
            },
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Key {
    request: NonZeroU64,
    sheet: NonZeroU64,
}

enum NativeChoice {
    AllowOnce,
    Deny,
}

#[derive(Clone, Copy)]
struct Review {
    key: Key,
    scope: Scope,
    issued: Instant,
    deadline: Instant,
}

impl Review {
    fn accepts(self, live: &Live<'_>, now: Instant) -> bool {
        self.issued <= now && now < self.deadline && live.scope() == Some(self.scope)
    }
}

#[derive(Default)]
enum Phase {
    #[default]
    Idle,
    Reviewed(Review),
    Approved(Review, Instant),
    Preparing(Review, Instant),
    Reading(Review, Instant),
    Spent,
}

/// Per-attempt native state. Not clonable or deserializable. Runtime integration
/// must serialize it with cancellation/invalidation and actual I/O admission.
/// No bridge handle, capability token, file path, or Loader RPC is returned.
#[derive(Default)]
struct OptIn(Phase);

impl OptIn {
    fn review(&mut self, key: Key, live: &Live<'_>, envelope: &Value, now: Instant) -> Option<Scope> {
        if !matches!(self.0, Phase::Idle) || !is_exact_read(envelope) {
            return None;
        }
        let scope = live.scope()?;
        let deadline = now.checked_add(TTL)?;
        self.0 = Phase::Reviewed(Review { key, scope, issued: now, deadline });
        Some(scope)
    }

    // Called only for the corresponding native prompt's actual answer. Do not
    // adapt a generic Confirmed, remembered grant, or auto-consent to this.
    fn decide(&mut self, key: Key, choice: NativeChoice, live: &Live<'_>, now: Instant) -> bool {
        let Phase::Reviewed(review) = self.0 else { return false };
        if review.key != key {
            return false;
        }
        self.0 = Phase::Spent;
        if !matches!(choice, NativeChoice::AllowOnce) || !review.accepts(live, now) {
            return false;
        }
        self.0 = Phase::Approved(review, now);
        true
    }

    // One-shot preflight; output only the vetted AppID, never its expected proof.
    fn prepare_read(&mut self, key: Key, live: &Live<'_>, now: Instant) -> Option<NonZeroU32> {
        let Phase::Approved(review, decided) = self.0 else { return None };
        if review.key != key {
            return None;
        }
        self.0 = Phase::Spent;
        if now < decided || !review.accepts(live, now) {
            return None;
        }
        self.0 = Phase::Preparing(review, now);
        Some(review.scope.read.appid)
    }

    // Independently prepared scope must match *before* consuming config bytes.
    // Re-sample the host and clock after preflight, not just at enqueue/delivery.
    fn admit_content_read(
        &mut self, key: Key, observed: ReadScope, live: &Live<'_>, now: Instant,
    ) -> bool {
        let Phase::Preparing(review, started) = self.0 else { return false };
        if review.key != key {
            return false;
        }
        self.0 = Phase::Spent;
        if now < started || !review.accepts(live, now) || observed != review.scope.read {
            return false;
        }
        self.0 = Phase::Reading(review, now);
        true
    }

    // Test wiring only; this does not create a trusted metadata provider or
    // serialize real descriptor acquisition with the production host lock.
    fn acquire<'a, F>(
        &mut self, key: Key, live: &Live<'_>, now: Instant,
        prepare: impl FnOnce(NonZeroU32) -> Option<PreparedRead<F>>,
        live_at_read: impl FnOnce() -> (Live<'a>, Instant),
    ) -> Option<AcquiredRead>
    where F: FnOnce() -> Option<(ReadScope, Value)>,
    {
        let appid = self.prepare_read(key, live, now)?;
        let Some(PreparedRead { observed, read }) = prepare(appid) else {
            self.cancel();
            return None;
        };
        let (current, at_read) = live_at_read();
        if !self.admit_content_read(key, observed, &current, at_read) {
            return None;
        }
        let readback = read().map(|(after, projected)| Readback {
            before: observed,
            after,
            projected,
        });
        Some(AcquiredRead { key, readback })
    }

    fn deliver(&mut self, acquired: AcquiredRead, live: &Live<'_>, now: Instant) -> Option<Value> {
        self.finish(acquired.key, live, now, acquired.readback)
    }

    // Call at delivery, not when the worker finishes. Never retry on failure.
    fn finish(
        &mut self, key: Key, live: &Live<'_>, now: Instant, readback: Option<Readback>,
    ) -> Option<Value> {
        let Phase::Reading(review, taken) = self.0 else { return None };
        if review.key != key {
            return None;
        }
        self.0 = Phase::Spent;
        if now < taken || !review.accepts(live, now) {
            return None;
        }
        let Readback { before, after, projected } = readback?;
        (before == review.scope.read && after == before
            && is_selector_projection(before.appid, &projected)).then_some(projected)
    }

    fn cancel(&mut self) {
        self.0 = Phase::Spent;
    }

    // For positive lifecycle cases with a known-good synthetic observation.
    fn admit_fixture_read(
        &mut self, key: Key, live: &Live<'_>, now: Instant,
    ) -> Option<NonZeroU32> {
        let appid = self.prepare_read(key, live, now)?;
        self.admit_content_read(key, read_scope(appid.get()), live, now).then_some(appid)
    }
}

// Validate the existing armada_selector output only; never accept a raw
// response and do not reimplement selection/inheritance. One finite env leaf.
fn is_selector_projection(appid: NonZeroU32, value: &Value) -> bool {
    fn selector_env(v: &Value) -> bool {
        let Some(env) = v.as_object() else { return false };
        env.is_empty() || (env.len() == 1 && env.get("TU_DEBUG").is_some_and(|mode| {
            mode.is_null() || matches!(mode.as_str(), Some("" | "sysmem" | "gmem"))
        }))
    }
    let Some(obj) = value.as_object() else { return false };
    let Some(tweaks) = obj.get("tweaks").and_then(Value::as_object) else { return false };
    let Some(global) = tweaks.get("global").and_then(Value::as_object) else { return false };
    let Some(games) = tweaks.get("games").and_then(Value::as_object) else { return false };
    obj.len() == 3
        && obj.get("read_only").and_then(Value::as_bool) == Some(true)
        && obj.get("selector_only").and_then(Value::as_bool) == Some(true)
        && tweaks.len() == 2 && global.len() == 1 && global.get("env").is_some_and(selector_env)
        && (games.is_empty() || (games.len() == 1
            && games.get(&appid.to_string()).and_then(Value::as_object).is_some_and(|game| {
                game.len() == 2 && game.get("enabled").and_then(Value::as_bool).is_some()
                    && game.get("env").is_some_and(selector_env)
            })))
}

use serde_json::json;

fn id(n: u64) -> NonZeroU64 { NonZeroU64::new(n).unwrap() }
fn app(n: u32) -> NonZeroU32 { NonZeroU32::new(n).unwrap() }

fn live() -> Live<'static> {
    Live {
        view: id(1), view_gen: id(2), context_gen: id(3), open: true, owner: Some(id(4)),
        running: true, running_appid: Some(app(42)), viewed_appid: Some(app(42)),
        source: Some((LSFG_PLUGIN, id(5))), target: Some((ARMADA_PLUGIN, id(6))),
        config_revision: Some(id(11)),
    }
}
fn key() -> Key { Key { request: id(7), sheet: id(8) } }
fn read() -> Value {
    json!({"plugin": ARMADA_PLUGIN, "method": "patch_tweaks", "legacy": false, "args": [[]]})
}
fn selector() -> Value {
    super::armada_selector(42, Some(&json!("sysmem")), &json!({
        "enabled": true, "env": {"TU_DEBUG": "gmem", "OTHER": "private"}
    })).unwrap()
}
fn read_scope(appid: u32) -> ReadScope {
    ReadScope { appid: app(appid), target: id(6), config_revision: id(11) }
}
fn readback(appid: u32) -> Option<Readback> {
    let observed = read_scope(appid);
    Some(Readback { before: observed, after: observed, projected: selector() })
}
fn reviewed(now: Instant) -> OptIn {
    let mut broker = OptIn::default();
    assert_eq!(broker.review(key(), &live(), &read(), now), live().scope());
    broker
}
fn approved(now: Instant) -> OptIn {
    let mut broker = reviewed(now);
    assert!(broker.decide(key(), NativeChoice::AllowOnce, &live(), now));
    broker
}

#[test]
fn turnip_opt_in_default_no_native_proof_and_wrong_sheet_do_not_admit_io() {
    let now = Instant::now();
    let mut broker = OptIn::default();
    assert!(!broker.decide(key(), NativeChoice::AllowOnce, &live(), now));
    assert_eq!(broker.admit_fixture_read(key(), &live(), now), None);

    let mut broker = reviewed(now);
    assert_eq!(broker.admit_fixture_read(key(), &live(), now), None);
    let wrong_sheet = Key { sheet: id(9), ..key() };
    assert!(!broker.decide(wrong_sheet, NativeChoice::AllowOnce, &live(), now));
    assert!(!broker.decide(key(), NativeChoice::Deny, &live(), now));
    assert!(!broker.decide(key(), NativeChoice::AllowOnce, &live(), now));
    assert_eq!(broker.admit_fixture_read(key(), &live(), now), None);
    assert_eq!(broker.review(key(), &live(), &read(), now), None);
}

#[test]
fn turnip_opt_in_rejects_write_legacy_wrong_target_and_client_scope() {
    let now = Instant::now();
    let mut broker = OptIn::default();
    for (field, value) in [
        ("args", json!([[{"remove": true}]])),
        ("args", json!([[], []])),
        ("args", json!([])), ("args", Value::Null),
        ("legacy", json!(true)), ("method", json!("get_initial_config")),
        ("plugin", json!("Other")), ("appid", json!(42)), ("owner", json!(4)),
    ] {
        let mut request = read();
        request[field] = value;
        assert!(broker.review(key(), &live(), &request, now).is_none());
    }
    let mut missing = read();
    missing.as_object_mut().unwrap().remove("legacy");
    assert!(broker.review(key(), &live(), &missing, now).is_none());
    assert_eq!(broker.admit_fixture_read(key(), &live(), now), None);
}

#[test]
fn turnip_opt_in_rejects_missing_or_changed_verified_scope_at_all_phases() {
    let now = Instant::now();
    for changed in [
        Live { open: false, ..live() }, Live { owner: None, ..live() },
        Live { owner: Some(id(99)), ..live() },
        Live { running: false, ..live() }, Live { running_appid: None, ..live() },
        Live { viewed_appid: Some(app(43)), ..live() },
        Live { running_appid: Some(app(43)), viewed_appid: Some(app(43)), ..live() },
        Live { view: id(99), ..live() }, Live { view_gen: id(99), ..live() },
        Live { context_gen: id(99), ..live() },
        Live { source: None, ..live() }, Live { target: None, ..live() },
        Live { source: Some((LSFG_PLUGIN, id(99))), ..live() },
        Live { target: Some((ARMADA_PLUGIN, id(99))), ..live() },
        Live { config_revision: None, ..live() },
        Live { config_revision: Some(id(99)), ..live() },
        Live { source: Some(("Untrusted", id(5))), ..live() },
    ] {
        if changed.scope().is_none() {
            assert!(OptIn::default().review(key(), &changed, &read(), now).is_none());
        }
        let mut pending = reviewed(now);
        assert!(!pending.decide(key(), NativeChoice::AllowOnce, &changed, now));
        assert_eq!(pending.admit_fixture_read(key(), &live(), now), None);
        let mut broker = approved(now);
        assert_eq!(broker.admit_fixture_read(key(), &changed, now), None);
        assert_eq!(broker.admit_fixture_read(key(), &live(), now), None);
        let mut broker = approved(now);
        assert_eq!(broker.admit_fixture_read(key(), &live(), now), Some(app(42)));
        assert!(broker.finish(key(), &changed, now, readback(42)).is_none());
        assert!(broker.finish(key(), &live(), now, readback(42)).is_none());
    }
}

#[test]
fn turnip_opt_in_consumes_once_and_drops_timeout_cancellation_or_replaced_result() {
    let now = Instant::now();
    let deadline = now + TTL;
    let mut broker = reviewed(now);
    assert!(!broker.decide(key(), NativeChoice::AllowOnce, &live(), deadline));
    assert_eq!(approved(now).admit_fixture_read(key(), &live(), deadline), None);

    let mut not_started = approved(now);
    not_started.cancel();
    assert_eq!(not_started.admit_fixture_read(key(), &live(), now), None);

    let mut broker = approved(now);
    assert_eq!(broker.admit_fixture_read(key(), &live(), now), Some(app(42)));
    assert_eq!(broker.admit_fixture_read(key(), &live(), now), None);
    assert_eq!(broker.finish(key(), &live(), deadline - Duration::from_millis(1), readback(42)), Some(selector()));
    assert_eq!(broker.finish(key(), &live(), now, readback(42)), None);
    for (when, cancel, result) in [
        (deadline, false, readback(42)),
        (now, true, readback(42)),
        (now, false, readback(43)),
        (now, false, None),
    ] {
        let mut broker = approved(now);
        assert_eq!(broker.admit_fixture_read(key(), &live(), now), Some(app(42)));
        if cancel { broker.cancel(); }
        assert!(broker.finish(key(), &live(), when, result).is_none());
        assert!(broker.finish(key(), &live(), now, readback(42)).is_none());
    }
}

#[test]
fn turnip_opt_in_rejects_wrong_read_provenance_even_if_live_scope_and_app_match() {
    let now = Instant::now();
    for observed in [
        ReadScope { config_revision: id(12), ..read_scope(42) },
        ReadScope { target: id(13), ..read_scope(42) },
    ] {
        let mut broker = approved(now);
        assert_eq!(broker.admit_fixture_read(key(), &live(), now), Some(app(42)));
        let wrong = Readback { before: observed, after: observed, projected: selector() };
        assert!(broker.finish(key(), &live(), now, Some(wrong)).is_none());
        assert!(broker.finish(key(), &live(), now, readback(42)).is_none());
    }
}

#[test]
fn turnip_opt_in_accepts_only_current_game_finite_existing_projection() {
    let mut other = selector();
    other["tweaks"]["games"]["43"] = json!({"enabled": true, "env": {}});
    let mut raw = selector();
    raw["tweaks"]["global"]["env"]["OTHER"] = json!("private");
    let mut unknown = selector();
    unknown["tweaks"]["games"]["42"]["env"]["TU_DEBUG"] = json!("not a mode");
    for bad in [other, raw, unknown, json!({"read_only":true})] {
        assert!(!is_selector_projection(app(42), &bad));
    }
    assert!(is_selector_projection(app(42), &selector()));
    let default = super::armada_selector(42, None, &Value::Null).unwrap();
    assert!(is_selector_projection(app(42), &default));
}


#[test]
fn turnip_opt_in_rejects_clock_reversals_without_restoring_used_review() {
    let now = Instant::now();
    let later = now + Duration::from_millis(10);
    let mut broker = reviewed(later);
    assert!(!broker.decide(key(), NativeChoice::AllowOnce, &live(), now));
    assert!(!broker.decide(key(), NativeChoice::AllowOnce, &live(), later));

    let mut broker = reviewed(now);
    assert!(broker.decide(key(), NativeChoice::AllowOnce, &live(), later));
    assert_eq!(broker.admit_fixture_read(key(), &live(), now), None);
    assert_eq!(broker.admit_fixture_read(key(), &live(), later), None);

    let mut broker = approved(now);
    assert_eq!(broker.admit_fixture_read(key(), &live(), later), Some(app(42)));
    assert!(broker.finish(key(), &live(), now, readback(42)).is_none());
    assert!(broker.finish(key(), &live(), later, readback(42)).is_none());
}

#[test]
fn turnip_opt_in_requires_the_same_request_and_sheet_at_each_phase() {
    let now = Instant::now();
    let expected = key();
    let mut broker = reviewed(now);
    let foreign_keys = [
        Key { request: id(9), ..expected },
        Key { sheet: id(10), ..expected },
    ];

    for foreign in foreign_keys {
        assert!(!broker.decide(foreign, NativeChoice::AllowOnce, &live(), now));
    }
    assert_eq!(broker.admit_fixture_read(expected, &live(), now), None);
    assert!(broker.decide(expected, NativeChoice::AllowOnce, &live(), now));

    for foreign in foreign_keys {
        assert_eq!(broker.admit_fixture_read(foreign, &live(), now), None);
    }
    assert_eq!(broker.prepare_read(expected, &live(), now), Some(app(42)));
    assert_eq!(broker.prepare_read(expected, &live(), now), None);
    for foreign in foreign_keys {
        assert!(!broker.admit_content_read(foreign, read_scope(42), &live(), now));
    }
    assert!(broker.admit_content_read(expected, read_scope(42), &live(), now));
    assert!(!broker.admit_content_read(expected, read_scope(42), &live(), now));
    for foreign in foreign_keys {
        assert_eq!(broker.finish(foreign, &live(), now, readback(42)), None);
    }

    assert_eq!(broker.finish(expected, &live(), now, readback(42)), Some(selector()));
    assert_eq!(broker.finish(expected, &live(), now, readback(42)), None);
}

#[test]
fn turnip_fixture_provider_is_not_called_before_review_or_after_revocation() {
    let now = Instant::now();
    let no_io = |_| -> Option<PreparedRead<fn() -> Option<(ReadScope, Value)>>> {
        panic!("unapproved fixture preflight")
    };
    let sample = || panic!("unapproved fixture read admission");
    assert!(OptIn::default().acquire(key(), &live(), now, no_io, sample).is_none());
    let mut denied = reviewed(now);
    assert!(!denied.decide(key(), NativeChoice::Deny, &live(), now));
    assert!(denied.acquire(key(), &live(), now, no_io, sample).is_none());
    let changed = Live { owner: Some(id(99)), ..live() };
    assert!(approved(now).acquire(key(), &changed, now, no_io, sample).is_none());
    assert!(approved(now).acquire(key(), &live(), now + TTL, no_io, sample).is_none());
    let mut canceled = approved(now);
    canceled.cancel();
    assert!(canceled.acquire(key(), &live(), now, no_io, sample).is_none());
}

#[test]
fn turnip_fixture_rejects_unbound_inputs_before_content_read() {
    let now = Instant::now();
    let expected = read_scope(42);
    let no_read = || -> Option<(ReadScope, Value)> { panic!("unbound content read") };
    for (observed, current, at_read) in [
        (read_scope(43), live(), now),
        (ReadScope { target: id(19), ..expected }, live(), now),
        (ReadScope { config_revision: id(12), ..expected }, live(), now),
        (expected, Live { context_gen: id(99), ..live() }, now),
        (expected, live(), now + TTL),
        (expected, live(), now.checked_sub(Duration::from_millis(1)).unwrap()),
    ] {
        let mut broker = approved(now);
        assert!(broker.acquire(
            key(), &live(), now,
            |appid| {
                assert_eq!(appid, app(42));
                Some(PreparedRead { observed, read: no_read })
            },
            || (current, at_read),
        ).is_none());
        assert!(broker.admit_fixture_read(key(), &live(), now).is_none());
    }
    let mut broker = approved(now);
    assert!(broker.acquire::<fn() -> Option<(ReadScope, Value)>>(
        key(), &live(), now, |_| None, || panic!("no prepared source"),
    ).is_none());
    assert!(broker.admit_fixture_read(key(), &live(), now).is_none());

    let mut broker = approved(now);
    assert_eq!(broker.prepare_read(key(), &live(), now), Some(app(42)));
    broker.cancel();
    assert!(!broker.admit_content_read(key(), expected, &live(), now));
    assert!(broker.admit_fixture_read(key(), &live(), now).is_none());
}

#[test]
fn turnip_fixture_provider_admits_once_and_requires_coherent_acquisition() {
    let now = Instant::now();
    let expected = read_scope(42);
    let changed = ReadScope { config_revision: id(12), ..expected };
    for (after, context_changed, ok) in [
        (Some(expected), false, true),
        (Some(expected), true, false),
        (None, false, false),
        (Some(changed), false, false),
    ] {
        let mut broker = approved(now);
        let completed = broker.acquire(key(), &live(), now, |appid| {
            assert_eq!(appid, app(42));
            Some(PreparedRead {
                observed: expected,
                read: move || after.map(|observed| (observed, selector())),
            })
        }, || (live(), now)).expect("exact native review admits one fixture read");
        assert!(broker.acquire::<fn() -> Option<(ReadScope, Value)>>(
            key(), &live(), now, |_| panic!("replay"), || panic!("replay"),
        ).is_none());
        let scope = if context_changed { Live { view_gen: id(99), ..live() } } else { live() };
        assert_eq!(broker.deliver(completed, &scope, now), ok.then(selector));
        assert!(broker.finish(key(), &live(), now, readback(42)).is_none());
    }
}
