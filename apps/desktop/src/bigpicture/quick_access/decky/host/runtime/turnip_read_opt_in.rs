//! Review-only native Turnip read broker. Not reachable in a production build.
//!
//! Every Live value and Key must come from the trusted host. A plugin name,
//! renderer payload, saved/session grant or generic Loader approval cannot
//! construct that proof. Do not wire this until both live incarnation sources
//! and the native acknowledgement/dispatch/delivery lifecycle are reviewed.
use super::{ARMADA_PLUGIN, ContextFence, LSFG_PLUGIN, turnip_read_ingress::{self, is_exact_read}};
use serde_json::Value;
use std::{
    num::{NonZeroU32, NonZeroU64},
    sync::Arc,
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

// This private in-process identity belongs to one reviewed attempt. Even
// reused synthetic IDs, timestamps and scope values cannot alias another
// live broker's sheet or content result. No numeric or serialized token is
// exposed; it is defense in depth, not proof of a real host identity.
#[derive(Clone)]
struct AttemptSeal(Arc<()>);

impl AttemptSeal {
    fn new() -> Self { Self(Arc::new(())) }

    fn matches(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

struct AcquiredRead {
    key: Key,
    seal: AttemptSeal,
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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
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

// Native-only disclosure view for a future dedicated sheet. The visible
// copy identifies only the parties, the exact host game, and the bounded
// read. Internal identity/revision proofs are not renderer data.
#[derive(Debug, PartialEq, Eq)]
enum ReadIntent {
    CurrentGameSelectorAndApplicableDefault,
}

#[derive(Debug, PartialEq, Eq)]
struct NativeDisclosure {
    source: &'static str,
    target: &'static str,
    appid: NonZeroU32,
    intent: ReadIntent,
}

// Neither sheet nor answer is clonable, serializable or a Loader grant.
// The actual owner on the trusted native surface must select AllowOnce
// or Deny; opening the sheet does not select either. The native owner
// integration and non-reusable Key allocation remain prerequisites.
struct NativeSheet {
    binding: Review,
    seal: AttemptSeal,
}

impl NativeSheet {
    fn disclosure(&self) -> NativeDisclosure {
        NativeDisclosure {
            source: LSFG_PLUGIN,
            target: ARMADA_PLUGIN,
            appid: self.binding.scope.read.appid,
            intent: ReadIntent::CurrentGameSelectorAndApplicableDefault,
        }
    }

    fn answer(self, choice: NativeChoice) -> NativeAnswer {
        NativeAnswer { binding: self.binding, seal: self.seal, choice }
    }
}

struct NativeAnswer {
    binding: Review,
    seal: AttemptSeal,
    choice: NativeChoice,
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
struct OptIn(Phase, Option<AttemptSeal>);

impl OptIn {
    fn review(&mut self, key: Key, live: &Live<'_>, envelope: &Value, now: Instant) -> Option<Scope> {
        if !matches!(self.0, Phase::Idle) || !is_exact_read(envelope) {
            return None;
        }
        let scope = live.scope()?;
        let deadline = now.checked_add(TTL)?;
        self.0 = Phase::Reviewed(Review { key, scope, issued: now, deadline });
        self.1 = Some(AttemptSeal::new());
        Some(scope)
    }

    // Review-only integration seam, intentionally not called from runtime.rs.
    // An exact request plus independently supplied live proof may create a
    // sheet, not a permission or data receipt. No provider is used here.
    fn open_native_review(
        &mut self, key: Key, live: &Live<'_>, envelope: &Value, now: Instant,
    ) -> Option<NativeSheet> {
        self.review(key, live, envelope, now)?;
        let Phase::Reviewed(binding) = self.0 else { return None; };
        Some(NativeSheet { binding, seal: self.1.as_ref()?.clone() })
    }

    // A callback must carry the exact issued sheet's binding. A foreign or
    // stale answer must not consume the still-current matching attempt.
    fn accept_native_answer(&mut self, answer: NativeAnswer, live: &Live<'_>, now: Instant) -> bool {
        let Phase::Reviewed(expected) = self.0 else { return false; };
        if expected != answer.binding
            || !self.1.as_ref().is_some_and(|seal| seal.matches(&answer.seal))
        {
            return false;
        }
        self.decide(expected.key, answer.choice, live, now)
    }

    // Internal phase transition, tested separately; production must use a
    // dedicated native owner decision, not generic Confirmed, remembered
    // grant, client payload or auto-consent.
    fn decide(&mut self, key: Key, choice: NativeChoice, live: &Live<'_>, now: Instant) -> bool {
        let Phase::Reviewed(review) = self.0 else { return false };
        if review.key != key {
            return false;
        }
        self.0 = Phase::Spent;
        if !matches!(choice, NativeChoice::AllowOnce) || !review.accepts(live, now) {
            self.1 = None;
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
            self.1 = None;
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
            self.1 = None;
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
        // Capture the same attempt's private identity before calling the
        // prepared content closure. A worker cannot manufacture a result
        // for a later review by supplying only colliding request/sheet IDs.
        let seal = self.1.as_ref()?.clone();
        let readback = read().map(|(after, projected)| Readback {
            before: observed,
            after,
            projected,
        });
        Some(AcquiredRead { key, seal, readback })
    }

    fn deliver(&mut self, acquired: AcquiredRead, live: &Live<'_>, now: Instant) -> Option<SelectorReceipt> {
        // A mismatched attempt must not consume the matching broker's
        // result opportunity, even if IDs, app and observed revisions match.
        if !self.1.as_ref().is_some_and(|seal| seal.matches(&acquired.seal)) {
            return None;
        }
        self.finish(acquired.key, live, now, acquired.readback)
    }

    // Call at delivery, not when the worker finishes. Never retry on failure.
    fn finish(
        &mut self, key: Key, live: &Live<'_>, now: Instant, readback: Option<Readback>,
    ) -> Option<SelectorReceipt> {
        let Phase::Reading(review, taken) = self.0 else { return None };
        if review.key != key {
            return None;
        }
        self.0 = Phase::Spent;
        self.1 = None;
        if now < taken || !review.accepts(live, now) {
            return None;
        }
        let Readback { before, after, projected } = readback?;
        if before != review.scope.read || after != before {
            return None;
        }
        SelectorReceipt::from_projection(before.appid, &projected)
    }

    fn cancel(&mut self) {
        self.0 = Phase::Spent;
        self.1 = None;
    }

    // For positive lifecycle cases with a known-good synthetic observation.
    fn admit_fixture_read(
        &mut self, key: Key, live: &Live<'_>, now: Instant,
    ) -> Option<NonZeroU32> {
        let appid = self.prepare_read(key, live, now)?;
        self.admit_content_read(key, read_scope(appid.get()), live, now).then_some(appid)
    }
}

// Native observation, not permission to set a mode or proof that one was
// applied. Preserve absent/null/empty as distinct wire states; choosing
// inheritance or claiming effective GPU behavior is not this broker's job.
#[derive(Debug, PartialEq, Eq)]
enum SelectorLeaf {
    Missing,
    Null,
    Empty,
    Sysmem,
    Gmem,
}

impl SelectorLeaf {
    fn from_env(value: &Value) -> Option<Self> {
        let env = value.as_object()?;
        if env.is_empty() {
            return Some(Self::Missing);
        }
        if env.len() != 1 {
            return None;
        }
        match env.get("TU_DEBUG")? {
            Value::Null => Some(Self::Null),
            Value::String(s) => match s.as_str() {
                "" => Some(Self::Empty),
                "sysmem" => Some(Self::Sysmem),
                "gmem" => Some(Self::Gmem),
                _ => None,
            },
            _ => None,
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
struct GameSelectorObservation {
    enabled: bool,
    leaf: SelectorLeaf,
}

// No proof epochs, account, raw JSON/env map, path or grant are returned.
// Convert only an already reduced armada_selector projection after
// matching both observed acquisition scopes and the reviewed host scope.
#[derive(Debug, PartialEq, Eq)]
struct SelectorReceipt {
    appid: NonZeroU32,
    global: SelectorLeaf,
    game: Option<GameSelectorObservation>,
}

impl SelectorReceipt {
    fn from_projection(appid: NonZeroU32, value: &Value) -> Option<Self> {
        let obj = value.as_object()?;
        if obj.len() != 3
            || obj.get("read_only")?.as_bool() != Some(true)
            || obj.get("selector_only")?.as_bool() != Some(true)
        {
            return None;
        }
        let tweaks = obj.get("tweaks")?.as_object()?;
        let global = tweaks.get("global")?.as_object()?;
        let games = tweaks.get("games")?.as_object()?;
        if tweaks.len() != 2 || global.len() != 1 || games.len() > 1 {
            return None;
        }
        let global = SelectorLeaf::from_env(global.get("env")?)?;
        let game = if games.is_empty() {
            None
        } else {
            let game = games.get(&appid.to_string())?.as_object()?;
            if game.len() != 2 {
                return None;
            }
            Some(GameSelectorObservation {
                enabled: game.get("enabled")?.as_bool()?,
                leaf: SelectorLeaf::from_env(game.get("env")?)?,
            })
        };
        Some(Self { appid, global, game })
    }
}

fn is_selector_projection(appid: NonZeroU32, value: &Value) -> bool {
    SelectorReceipt::from_projection(appid, value).is_some()
}

// Review-only stand-in for the future native ingress. Scope fields the
// existing host already owns are sampled from its actual fence, not from an
// envelope or from the fixture's independent source/target evidence.
fn observe_fixture_fence<'a>(fence: &ContextFence, proof: Live<'a>) -> Live<'a> {
    fn appid(value: Option<u64>) -> Option<NonZeroU32> {
        value.and_then(|n| u32::try_from(n).ok()).and_then(NonZeroU32::new)
    }
    let game = fence.target();
    let generation = fence.generation();
    Live {
        // ContextFence starts at one and only advances with saturation.
        context_gen: NonZeroU64::new(generation).expect("nonzero context generation"),
        open: fence.is_live(generation),
        owner: fence.owner.and_then(NonZeroU64::new),
        running: game.running == Some(true),
        running_appid: appid(game.running_appid),
        viewed_appid: appid(game.viewed_appid),
        ..proof
    }
}

fn open_review_from_fixture_ingress(
    broker: &mut OptIn, route: (bool, &str), envelope: &Value, key: Key,
    fence: &ContextFence, proof: Live<'_>, now: Instant,
) -> Option<NativeSheet> {
    let (allow_all, source) = route;
    if turnip_read_ingress::ingress_for_review_fixture(allow_all, source, envelope, fence)
        != turnip_read_ingress::Ingress::AwaitingVerifiedNativeProof
    {
        return None;
    }
    broker.open_native_review(key, &observe_fixture_fence(fence, proof), envelope, now)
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
fn expected_receipt() -> SelectorReceipt {
    SelectorReceipt {
        appid: app(42),
        global: SelectorLeaf::Sysmem,
        game: Some(GameSelectorObservation { enabled: true, leaf: SelectorLeaf::Gmem }),
    }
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
    let mut broker = OptIn::default();
    let sheet = broker.open_native_review(key(), &live(), &read(), now).expect("native test sheet");
    assert!(broker.accept_native_answer(sheet.answer(NativeChoice::AllowOnce), &live(), now));
    broker
}

#[test]
fn turnip_native_sheet_discloses_only_the_read_without_admitting_io() {
    let now = Instant::now();
    let mut broker = OptIn::default();
    let no_preflight = |_| -> Option<PreparedRead<fn() -> Option<(ReadScope, Value)>>> {
        panic!("native disclosure alone must not admit any preflight")
    };
    let no_sample = || panic!("native disclosure alone must not admit content");
    let missing = Live { target: None, ..live() };
    assert!(broker.open_native_review(key(), &missing, &read(), now).is_none());
    let sheet = broker.open_native_review(key(), &live(), &read(), now).unwrap();
    assert_eq!(sheet.disclosure(), NativeDisclosure {
        source: LSFG_PLUGIN,
        target: ARMADA_PLUGIN,
        appid: app(42),
        intent: ReadIntent::CurrentGameSelectorAndApplicableDefault,
    });
    assert!(broker.acquire(key(), &live(), now, no_preflight, no_sample).is_none());
    assert!(!broker.accept_native_answer(sheet.answer(NativeChoice::Deny), &live(), now));
    assert!(broker.acquire(key(), &live(), now, no_preflight, no_sample).is_none());
    assert!(broker.open_native_review(key(), &live(), &read(), now).is_none());
}

#[test]
fn turnip_native_answer_rejects_another_or_stale_sheet_and_live_change() {
    let now = Instant::now();
    let later = now + Duration::from_millis(1);
    let mut older = OptIn::default();
    let stale = older.open_native_review(key(), &live(), &read(), now).unwrap();
    let mut other = OptIn::default();
    let foreign = other.open_native_review(Key { sheet: id(99), ..key() }, &live(), &read(), later).unwrap();
    let mut broker = OptIn::default();
    let current = broker.open_native_review(key(), &live(), &read(), later).unwrap();
    assert!(!broker.accept_native_answer(stale.answer(NativeChoice::AllowOnce), &live(), later));
    assert!(!broker.accept_native_answer(foreign.answer(NativeChoice::AllowOnce), &live(), later));
    assert!(broker.prepare_read(key(), &live(), later).is_none());
    assert!(broker.accept_native_answer(current.answer(NativeChoice::AllowOnce), &live(), later));
    assert_eq!(broker.prepare_read(key(), &live(), later), Some(app(42)));

    for (scope, at) in [
        (Live { context_gen: id(77), ..live() }, later),
        (Live { source: Some((LSFG_PLUGIN, id(77))), ..live() }, later),
        (Live { target: Some((ARMADA_PLUGIN, id(77))), ..live() }, later),
        (live(), now + TTL),
    ] {
        let mut broker = OptIn::default();
        let sheet = broker.open_native_review(key(), &live(), &read(), now).unwrap();
        assert!(!broker.accept_native_answer(sheet.answer(NativeChoice::AllowOnce), &scope, at));
        assert!(broker.prepare_read(key(), &live(), later).is_none());
    }
    let mut canceled = OptIn::default();
    let sheet = canceled.open_native_review(key(), &live(), &read(), now).unwrap();
    canceled.cancel();
    assert!(!canceled.accept_native_answer(sheet.answer(NativeChoice::AllowOnce), &live(), now));
    assert!(canceled.prepare_read(key(), &live(), now).is_none());
}

#[test]
fn turnip_native_sheet_and_readback_do_not_cross_attempts_on_equal_fixture_ids_and_ticks() {
    let now = Instant::now();
    let mut first = OptIn::default();
    let mut second = OptIn::default();
    let first_sheet = first.open_native_review(key(), &live(), &read(), now).unwrap();
    let second_sheet = second.open_native_review(key(), &live(), &read(), now).unwrap();

    // This is deliberately the identical fixture key/scope/issued/deadline.
    assert_eq!(first_sheet.binding, second_sheet.binding);
    assert!(!first_sheet.seal.matches(&second_sheet.seal));
    assert!(!second.accept_native_answer(first_sheet.answer(NativeChoice::AllowOnce), &live(), now));
    assert!(second.prepare_read(key(), &live(), now).is_none());
    assert!(second.accept_native_answer(second_sheet.answer(NativeChoice::AllowOnce), &live(), now));
    second.cancel();

    let prepare = |appid: NonZeroU32| {
        let scope = read_scope(appid.get());
        Some(PreparedRead { observed: scope, read: move || Some((scope, selector())) })
    };
    let mut first = approved(now);
    let mut second = approved(now);
    let foreign = first.acquire(key(), &live(), now, prepare, || (live(), now)).unwrap();
    let current = second.acquire(key(), &live(), now, prepare, || (live(), now)).unwrap();
    assert_eq!(foreign.key, current.key);
    assert!(!foreign.seal.matches(&current.seal));
    assert_eq!(second.deliver(foreign, &live(), now), None);
    assert_eq!(second.deliver(current, &live(), now), Some(expected_receipt()));
    assert!(second.1.is_none());
    assert!(second.finish(key(), &live(), now, readback(42)).is_none());

    let mut canceled = approved(now);
    let late = canceled.acquire(key(), &live(), now, prepare, || (live(), now)).unwrap();
    canceled.cancel();
    assert_eq!(canceled.deliver(late, &live(), now), None);
    assert!(canceled.1.is_none());
}

#[test]
fn turnip_typed_receipt_preserves_each_read_state_without_grant_or_raw_env() {
    for (raw, expected) in [
        (None, SelectorLeaf::Missing),
        (Some(Value::Null), SelectorLeaf::Null),
        (Some(json!("")), SelectorLeaf::Empty),
        (Some(json!("sysmem")), SelectorLeaf::Sysmem),
        (Some(json!("gmem")), SelectorLeaf::Gmem),
    ] {
        let projection = super::armada_selector(42, raw.as_ref(), &Value::Null).unwrap();
        let receipt = SelectorReceipt::from_projection(app(42), &projection).unwrap();
        assert_eq!(receipt, SelectorReceipt { appid: app(42), global: expected, game: None });
    }
    let game = super::armada_selector(42, None,
        &json!({"enabled": false, "env": {"TU_DEBUG": null, "OTHER": "private"}})).unwrap();
    assert_eq!(SelectorReceipt::from_projection(app(42), &game),
        Some(SelectorReceipt { appid: app(42), global: SelectorLeaf::Missing,
            game: Some(GameSelectorObservation { enabled: false, leaf: SelectorLeaf::Null }) }));
    let mut raw = selector();
    raw["proof"] = json!("not display data");
    assert!(SelectorReceipt::from_projection(app(42), &raw).is_none());
    assert!(SelectorReceipt::from_projection(app(43), &selector()).is_none());
    let now = Instant::now();
    let mut broker = approved(now);
    assert_eq!(broker.admit_fixture_read(key(), &live(), now), Some(app(42)));
    let scope = read_scope(42);
    assert!(broker.finish(key(), &live(), now, Some(Readback {
        before: scope, after: scope, projected: raw
    })).is_none());
    assert!(broker.finish(key(), &live(), now, readback(42)).is_none());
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
    assert_eq!(broker.finish(key(), &live(), deadline - Duration::from_millis(1), readback(42)), Some(expected_receipt()));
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

    assert_eq!(broker.finish(expected, &live(), now, readback(42)), Some(expected_receipt()));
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
        assert_eq!(broker.deliver(completed, &scope, now), ok.then(expected_receipt));
        assert!(broker.finish(key(), &live(), now, readback(42)).is_none());
    }
}

fn native_fixture_fence() -> ContextFence {
    ContextFence::with_owner(
        &json!({"game": {"appid": 42}, "viewedAppId": 42, "runtime": {"running": true}}),
        Some(4),
    )
}

fn forbidden_preflight(_: NonZeroU32) -> Option<PreparedRead<fn() -> Option<(ReadScope, Value)>>> {
    panic!("this attempt must not reach even a metadata preflight")
}

#[test]
fn turnip_ingress_fixture_denies_unverified_or_declined_review_before_io() {
    let now = Instant::now();
    let mut broker = OptIn::default();
    let fence = native_fixture_fence();
    let mut closed = native_fixture_fence();
    let _ = closed.close();
    let mut write = read();
    write["args"] = json!([[{"remove": true}]]);
    let mut forged = read();
    forged["owner"] = json!(4);
    let no_target = Live { target: None, ..live() };
    let no_config = Live { config_revision: None, ..live() };
    let exact = read();
    for (route, request, real_fence, proof) in [
        ((false, LSFG_PLUGIN), &exact, &fence, live()),
        ((true, "Another plugin"), &exact, &fence, live()),
        ((true, LSFG_PLUGIN), &write, &fence, live()),
        ((true, LSFG_PLUGIN), &forged, &fence, live()),
        ((true, LSFG_PLUGIN), &exact, &closed, live()),
        ((true, LSFG_PLUGIN), &exact, &fence, no_target),
        ((true, LSFG_PLUGIN), &exact, &fence, no_config),
    ] {
        assert!(open_review_from_fixture_ingress(
            &mut broker, route, request, key(), real_fence, proof, now,
        ).is_none());
        assert!(broker.acquire(
            key(), &observe_fixture_fence(real_fence, proof), now, forbidden_preflight,
            || panic!("content sampling on rejected ingress"),
        ).is_none());
    }

    let sheet = open_review_from_fixture_ingress(
        &mut broker, (true, LSFG_PLUGIN), &exact, key(), &fence, live(), now,
    ).expect("matching ingress and independent fixture proofs");
    let current = observe_fixture_fence(&fence, live());
    assert_eq!(sheet.disclosure().appid, app(42));
    assert!(broker.acquire(
        key(), &current, now, forbidden_preflight, || panic!("sheet alone is not approval"),
    ).is_none());
    assert!(!broker.accept_native_answer(sheet.answer(NativeChoice::Deny), &current, now));
    assert!(broker.acquire(
        key(), &current, now, forbidden_preflight, || panic!("denied review has no content"),
    ).is_none());
}

#[test]
fn turnip_ingress_fixture_uses_actual_fence_at_content_and_delivery() {
    use std::cell::{Cell, RefCell};

    #[derive(Clone, Copy, PartialEq, Eq)]
    enum AccountSwitch { None, DuringPreflight, BeforeDelivery }

    let now = Instant::now();
    for switch in [AccountSwitch::None, AccountSwitch::DuringPreflight, AccountSwitch::BeforeDelivery] {
        let fence = RefCell::new(native_fixture_fence());
        let sample = || observe_fixture_fence(&fence.borrow(), live());
        let initial = sample();
        let switch_and_return = || {
            let mut fence = fence.borrow_mut();
            for owner in [9_u64, 4] {
                assert!(fence.apply_page_transition(&json!({"action":"update","data":{
                    "owner":owner,"game":{"appid":42},"viewedAppId":42,"runtime":{"running":true}
                }})).expect("account transition").account_changed);
            }
            let current = observe_fixture_fence(&fence, live());
            assert_eq!(current.owner, initial.owner);
            assert_eq!(current.running_appid, initial.running_appid);
            assert_eq!(current.viewed_appid, initial.viewed_appid);
            assert_ne!(current.context_gen, initial.context_gen);
        };
        let mut broker = OptIn::default();
        let sheet = open_review_from_fixture_ingress(
            &mut broker, (true, LSFG_PLUGIN), &read(), key(), &fence.borrow(), live(), now,
        ).expect("accepted fixture ingress");
        assert!(broker.accept_native_answer(sheet.answer(NativeChoice::AllowOnce), &sample(), now));

        let preflights = Cell::new(0);
        let reads = Cell::new(0);
        let acquired = broker.acquire(
            key(), &sample(), now,
            |appid| {
                assert_eq!(appid, app(42));
                preflights.set(preflights.get() + 1);
                if switch == AccountSwitch::DuringPreflight {
                    switch_and_return();
                }
                Some(PreparedRead {
                    observed: read_scope(appid.get()),
                    read: || {
                        reads.set(reads.get() + 1);
                        Some((read_scope(42), selector()))
                    },
                })
            },
            || (sample(), now + Duration::from_millis(1)),
        );
        assert_eq!(preflights.get(), 1);
        if switch == AccountSwitch::DuringPreflight {
            assert_eq!(reads.get(), 0);
            assert!(acquired.is_none());
        } else {
            assert_eq!(reads.get(), 1);
            if switch == AccountSwitch::BeforeDelivery {
                switch_and_return();
            }
            let actual = broker.deliver(acquired.expect("one fixture read"), &sample(), now + Duration::from_millis(2));
            assert_eq!(actual, (switch == AccountSwitch::None).then(expected_receipt));
        }
        assert!(broker.acquire(key(), &sample(), now, forbidden_preflight,
            || panic!("a completed or revoked fixture attempt cannot replay")).is_none());
    }
}
