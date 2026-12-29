//! The engine loop: idle -> connect -> authenticate -> logon -> online -> idle.

use crate::{Command, Error, Event, Link, Sink, launch, offline, pics, store};
use auth::{Device, Guard, PendingAuth};
use model::{AppId, OwnedApp, Persona, PersonaState, Relationship, SteamId};
use net::{Connection, Packet, emsg, eresult};
use proto::*;
use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::mpsc;

// enums_clientserver.proto: ClientGetEmoticonList / ClientEmoticonList.
// These are CM packet IDs, not Unified Service names. The CM response has
// no list revision; the authenticated connection + one read per login is its fence.
const GET_OSK_LIST: u32 = 9330;
const OSK_LIST: u32 = 9331;
const OSK_WIRE_MAX: usize = 128 * 1024;
const OSK_ROWS_MAX: usize = 4096;

#[derive(Default)]
struct OskListRead {
    attempted: Option<(SteamId, u64)>,
    pending: bool,
}

impl OskListRead {
    fn begin(&mut self, owner: SteamId, epoch: u64, live: bool, send: impl FnOnce() -> bool) {
        if !live || owner == 0 || epoch == 0 || self.attempted == Some((owner, epoch)) {
            return;
        }
        self.attempted = Some((owner, epoch));
        self.pending = send();
    }

    fn receive(&mut self, owner: SteamId, epoch: u64, live: bool, p: &Packet) -> Option<Event> {
        if !live || !self.pending || self.attempted != Some((owner, epoch)) || p.emsg != OSK_LIST
            || p.header.steamid.is_some_and(|v| v != 0 && v != owner)
        {
            return None;
        }
        self.pending = false;
        if p.header.eresult.is_some_and(|v| v != 1) || p.body.len() > OSK_WIRE_MAX {
            return None;
        }
        let m: CMsgClientEmoticonList = p.body().ok()?;
        if m.emoticons.len() + m.stickers.len() + m.effects.len() > OSK_ROWS_MAX {
            return None;
        }
        let emoticons = osk_owned_names(m.emoticons.into_iter().map(|r| (r.name, r.count)), true)?;
        let stickers = osk_owned_names(m.stickers.into_iter().map(|r| (r.name, r.count)), false)?;
        Some(Event::OwnedOskAssets {
            owner, epoch, assets: std::sync::Arc::new(crate::OwnedOskAssets { emoticons, stickers }),
        })
    }
}

// Preserve CM order, and deduplicate within (never across) the two categories.
// An invalid row is not evidence of an empty/complete answer. Explicit zero
// quantities are not owned; omitted quantities are not assumed positive.
fn osk_owned_names(rows: impl Iterator<Item = (Option<String>, Option<i32>)>, emoticon: bool) -> Option<Vec<String>> {
    let mut names = Vec::new();
    let mut seen = HashSet::new();
    for (raw, count) in rows {
        match count? {
            0 => continue,
            n if n < 0 => return None,
            _ => {}
        }
        let raw = raw?;
        let mut name = raw.as_str();
        if emoticon {
            for delim in [':', 'ː'] {
                if let Some(inner) = name.strip_prefix(delim) {
                    name = inner.strip_suffix(delim)?;
                    break;
                }
            }
        }
        if !(2..=64).contains(&name.len())
            || !name.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
            || !name.bytes().any(|b| b.is_ascii_alphabetic())
        {
            return None;
        }
        if seen.insert(name.to_owned()) {
            names.push(name.to_owned());
        }
    }
    Some(names)
}

#[cfg(test)]
mod w35_owned_osk_assets_tests {
    use super::*;
    use proto::c_msg_client_emoticon_list::{Emoticon, Sticker};
    use std::cell::Cell;

    fn emo(name: &str, count: Option<i32>) -> Emoticon {
        Emoticon { name: Some(name.into()), count, ..Default::default() }
    }

    fn packet(owner: SteamId, rows: CMsgClientEmoticonList) -> Packet {
        Packet {
            emsg: OSK_LIST,
            header: CMsgProtoBufHeader { steamid: Some(owner), ..Default::default() },
            body: rows.encode_to_vec(),
        }
    }

    fn begin(owner: SteamId, epoch: u64) -> OskListRead {
        let mut read = OskListRead::default();
        read.begin(owner, epoch, true, || true);
        read
    }

    fn login(state: &mut crate::State, owner: SteamId, epoch: u64, account: &str) {
        state.apply(&Event::LoggedIn { steam_id: owner, account: account.into() });
        state.apply(&Event::LaunchEpoch { owner, epoch });
        state.apply(&Event::Link(Link::Online));
    }

    #[test]
    fn cm_owned_osk_once_per_live_login_and_single_terminal_answer() {
        let mut read = OskListRead::default();
        let calls = Cell::new(0);
        let send = || { calls.set(calls.get() + 1); true };
        read.begin(0, 1, true, send);
        read.begin(7, 0, true, send);
        read.begin(7, 1, false, send);
        assert_eq!(calls.get(), 0);
        read.begin(7, 1, true, send);
        read.begin(7, 1, true, send);
        assert_eq!(calls.get(), 1);
        let p = packet(7, Default::default());
        assert!(read.receive(7, 2, true, &p).is_none());
        assert!(read.receive(7, 1, false, &p).is_none());
        assert!(read.receive(7, 1, true, &packet(8, Default::default())).is_none());
        assert!(read.receive(7, 1, true, &p).is_some());
        assert!(read.receive(7, 1, true, &p).is_none());
        read.begin(7, 2, true, || false);
        read.begin(7, 2, true, || panic!("failed send is not retried per frame"));
        assert!(read.receive(7, 2, true, &p).is_none());
        read.begin(7, 3, true, send);
        assert_eq!(calls.get(), 2);
        assert!(read.receive(7, 3, true, &p).is_some());
    }

    #[test]
    fn cm_owned_osk_bare_names_order_distinct_kinds_and_known_empty() {
        let rows = CMsgClientEmoticonList {
            emoticons: vec![emo(":Beta:", Some(1)), emo("Beta", Some(2)), emo("ːAlpha_2ː", Some(1)), emo("Gone", Some(0))],
            stickers: vec![Sticker { name: Some("Beta".into()), count: Some(1), ..Default::default() }],
            ..Default::default()
        };
        let mut state = crate::State::default();
        login(&mut state, 7, 1, "fixture");
        assert!(state.owned_osk_assets().is_none());
        let event = begin(7, 1).receive(7, 1, true, &packet(7, rows)).unwrap();
        state.apply(&event);
        let (emoticons, stickers) = state.owned_osk_assets().unwrap();
        assert_eq!(emoticons, ["Beta", "Alpha_2"]);
        assert_eq!(stickers, ["Beta"]);
        let old_empty = begin(7, 1).receive(7, 1, true, &packet(7, Default::default())).unwrap();
        state.apply(&old_empty);
        assert_eq!(state.owned_osk_assets().unwrap().0, ["Beta", "Alpha_2"]);
        login(&mut state, 7, 2, "fixture");
        state.apply(&event);
        assert!(state.owned_osk_assets().is_none());
        state.apply(&begin(7, 2).receive(7, 2, true, &packet(7, Default::default())).unwrap());
        let (a, b) = state.owned_osk_assets().unwrap();
        assert!(a.is_empty() && b.is_empty());
    }

    #[test]
    fn cm_owned_osk_corrupt_negative_unknown_and_limits_stay_unknown() {
        let reject = |p| assert!(begin(7, 1).receive(7, 1, true, &p).is_none());
        let mut failed = packet(7, Default::default());
        failed.header.eresult = Some(2);
        reject(failed);
        let mut bad = packet(7, Default::default());
        bad.body = vec![0xff];
        reject(bad);
        let mut large = packet(7, Default::default());
        large.body = vec![0; OSK_WIRE_MAX + 1];
        reject(large);
        reject(packet(7, CMsgClientEmoticonList { emoticons: vec![Emoticon::default(); OSK_ROWS_MAX + 1], ..Default::default() }));
        for row in [emo("../test", Some(1)), emo(":bad", Some(1)), emo("good", None), emo("good", Some(-1)), emo(&"a".repeat(65), Some(1))] {
            // Do not silently publish the rest as a complete inventory.
            reject(packet(7, CMsgClientEmoticonList { emoticons: vec![emo("OK", Some(1)), row], ..Default::default() }));
        }
    }

    #[test]
    fn cm_owned_osk_logout_offline_and_same_owner_reauth_fence_old_receipts() {
        let mut state = crate::State::default();
        let event = begin(7, 11).receive(7, 11, true, &packet(7, Default::default())).unwrap();
        login(&mut state, 7, 11, "fixture");
        state.apply(&event);
        assert!(state.owned_osk_assets().is_some());
        state.apply(&Event::Link(Link::Offline));
        assert!(state.owned_osk_assets().is_none());
        state.apply(&Event::Link(Link::Online));
        state.apply(&event);
        assert!(state.owned_osk_assets().is_none());
        state.apply(&Event::LoggedIn { steam_id: 7, account: "fixture".into() });
        state.apply(&event);
        assert!(state.owned_osk_assets().is_none());
        login(&mut state, 8, 12, "fixture2");
        state.apply(&event);
        assert!(state.owned_osk_assets().is_none());
        state.apply(&Event::LoggedOut { reason: "fixture".into() });
        state.apply(&event);
        assert!(state.owned_osk_assets().is_none());
        login(&mut state, 7, 13, "demo");
        state.apply(&begin(7, 13).receive(7, 13, true, &packet(7, Default::default())).unwrap());
        assert!(state.owned_osk_assets().is_none());
    }
}

/// Compare only fields rendered by the social UI. Transport bookkeeping such
/// as last_logoff is still saved on the session even without notifying the UI.
fn same_visible_persona(a: &Persona, b: &Persona) -> bool {
    a.name == b.name && a.nickname == b.nickname && a.state == b.state
        && a.game_app_id == b.game_app_id && a.game_name == b.game_name
        && a.rich_status == b.rich_status && a.connect == b.connect
        && a.server == b.server && a.lobby == b.lobby
        && a.broadcasting == b.broadcasting && a.avatar_hash == b.avatar_hash
}

fn publish_visible_personas(changed: Vec<Persona>, sink: &Sink) {
    if !changed.is_empty() {
        sink(Event::Personas(changed));
    }
}

#[cfg(test)]
mod w36b_persona_wake_tests {
    use super::*;

    #[test]
    fn metadata_or_duplicate_is_not_a_visible_persona_delta() {
        let a = Persona::default();
        let mut b = a.clone();
        b.last_logoff = Some(37);
        assert!(same_visible_persona(&a, &b));
        macro_rules! changed {
            ($field:ident, $value:expr) => {{
                let mut b = a.clone();
                b.$field = $value;
                assert!(!same_visible_persona(&a, &b), stringify!($field));
            }};
        }
        changed!(name, "user".into());
        changed!(nickname, Some("friend".into()));
        changed!(state, PersonaState::from_u32(1));
        changed!(game_app_id, Some(7));
        changed!(game_name, Some("Game".into()));
        changed!(rich_status, Some("In game".into()));
        changed!(connect, Some("join".into()));
        changed!(server, Some("example.net".into()));
        changed!(lobby, Some(8));
        changed!(broadcasting, true);
        changed!(avatar_hash, Some("abc".into()));
    }

    #[test]
    fn empty_persona_list_does_not_hit_sink() {
        let called = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let n = called.clone();
        let sink: Sink = std::sync::Arc::new(move |e| {
            assert!(matches!(e, Event::Personas(v) if v.len() == 1));
            n.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        });
        publish_visible_personas(Vec::new(), &sink);
        assert_eq!(called.load(std::sync::atomic::Ordering::Relaxed), 0);
        publish_visible_personas(vec![Persona::default()], &sink);
        assert_eq!(called.load(std::sync::atomic::Ordering::Relaxed), 1);
    }
}

// QA-only observation of the real VerifyFinished event and its UI consumer.
// No paths, account identity, error strings, file names or manifest IDs enter
// this channel. The real event carries the same anonymous request through the
// worker; business handling is unchanged.
#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
pub mod qa_verify {
    use local::{manage::VerifyReport, odin_verify::{Outcome, classify}};
    use model::AppId;
    use std::collections::HashMap;
    use crate::{VerifyQaEpoch, VerifyQaRequest};
    use std::num::NonZeroU64;
    use std::sync::atomic::{AtomicU64, Ordering};

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    struct Counts {
        has_report: bool,
        files: usize,
        ok: usize,
        missing: usize,
        corrupt: usize,
        unchecked: usize,
        cancelled: bool,
        outcome: &'static str,
    }

    fn outcome_name(outcome: Outcome) -> &'static str {
        match outcome {
            Outcome::Passed => "passed",
            Outcome::NeedsReview(_) => "needs_review",
            Outcome::Incomplete => "incomplete",
            Outcome::Cancelled => "cancelled",
        }
    }

    impl Counts {
        fn from_result(result: &Result<VerifyReport, String>) -> Self {
            match result {
                Ok(r) => Self { has_report: true, files: r.files, ok: r.ok,
                    missing: r.missing.len(), corrupt: r.corrupt.len(), unchecked: r.unchecked_depots.len(),
                    cancelled: r.cancelled, outcome: outcome_name(classify(r)) },
                Err(_) => Self { has_report: false, files: 0, ok: 0, missing: 0, corrupt: 0,
                    unchecked: 0, cancelled: false, outcome: "error" },
            }
        }
    }

    #[derive(Clone, Copy, PartialEq, Eq)]
    enum Stage { Accepted, WorkerDone, Emitted(Counts) }

    #[derive(Default)]
    struct Ledger {
        pending: HashMap<VerifyQaRequest, (AppId, Stage)>,
        last_accepted: u64,
    }
    impl Ledger {
        fn accept(&mut self, app: AppId, request: VerifyQaRequest) -> bool {
            if app != 3029110 || request.sequence() <= self.last_accepted { return false; }
            self.last_accepted = request.sequence();
            // A missing completion may leave an entry; bounded retirement
            // cannot give its never-reused identity to a later activation.
            if self.pending.len() >= 64 {
                if let Some(old) = self.pending.keys().min_by_key(|r| r.sequence()).copied() {
                    self.pending.remove(&old);
                }
            }
            self.pending.insert(request, (app, Stage::Accepted));
            true
        }
        fn advance(&mut self, app: AppId, request: VerifyQaRequest, from: Stage, to: Stage) -> bool {
            if self.pending.get(&request) != Some(&(app, from)) { return false; }
            self.pending.insert(request, (app, to));
            true
        }
        fn consume(&mut self, app: AppId, request: VerifyQaRequest, counts: Counts) -> bool {
            // An unrelated application must not invalidate another request.
            if self.pending.get(&request).is_none_or(|(id, _)| *id != app) { return false; }
            self.pending.remove(&request) == Some((app, Stage::Emitted(counts)))
        }
    }

    fn next(counter: &AtomicU64) -> Option<NonZeroU64> {
        counter.fetch_update(Ordering::Relaxed, Ordering::Relaxed, |n| n.checked_add(1))
            .ok().and_then(|n| NonZeroU64::new(n + 1))
    }
    fn live_login() -> &'static std::sync::Mutex<Option<(model::SteamId, NonZeroU64)>> {
        static LIVE: std::sync::OnceLock<std::sync::Mutex<Option<(model::SteamId, NonZeroU64)>>> = std::sync::OnceLock::new();
        LIVE.get_or_init(|| std::sync::Mutex::new(None))
    }
    pub(super) struct LoginScope(NonZeroU64);
    impl Drop for LoginScope {
        fn drop(&mut self) {
            if let Ok(mut slot) = live_login().lock() && slot.is_some_and(|(_, epoch)| epoch == self.0) {
                *slot = None;
            }
        }
    }
    pub(super) fn begin_login(owner: model::SteamId) -> Option<LoginScope> {
        static LOGIN: AtomicU64 = AtomicU64::new(0);
        if owner == 0 || !enabled() { return None; }
        let generation = next(&LOGIN)?;
        *live_login().lock().ok()? = Some((owner, generation));
        Some(LoginScope(generation))
    }
    pub fn new_account_epoch(owner: model::SteamId) -> Option<VerifyQaEpoch> {
        static EPOCH: AtomicU64 = AtomicU64::new(0);
        if owner == 0 || !enabled() { return None; }
        let (live_owner, login) = (*live_login().lock().ok()?)?;
        if owner != live_owner { return None; }
        Some(VerifyQaEpoch { login, ui: next(&EPOCH)? })
    }
    pub fn current(request: VerifyQaRequest) -> bool {
        enabled() && live_login().lock().is_ok_and(|s| s.is_some_and(|(_, login)| login == request.epoch.login))
    }
    /// Called only by the actual Properties action, after its local copy and
    /// owner gates; the command may still be rejected by the real session.
    pub fn activated(app_id: AppId, epoch: VerifyQaEpoch, egui_pass: u64) -> Option<VerifyQaRequest> {
        static REQUEST: AtomicU64 = AtomicU64::new(0);
        if app_id != 3029110 || !enabled() { return None; }
        let request = VerifyQaRequest { seq: next(&REQUEST)?, epoch };
        if !current(request) { return None; }
        tracing::info!(pid = std::process::id(), app_id, egui_pass,
            verify_seq = request.sequence(), account_epoch = request.account_epoch(), login_epoch = request.login_epoch(), "QA_VERIFY_ACTIVATED");
        Some(request)
    }


    fn paired_success(counts: Counts, outcome: Option<Outcome>, applied: bool, matched: bool) -> bool {
        matched && applied && counts.has_report && counts.outcome == "passed"
            && outcome == Some(Outcome::Passed)
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    pub fn enabled() -> bool {
        // Scope is established by begin_qa_transfers before the client opens;
        // an arbitrary normal-process environment value alone cannot enable this.
        crate::store::qa_transfers_active()
            && std::env::var_os("AURORA_ODIN_SESSION").as_deref() == Some(std::ffi::OsStr::new("1"))
            && std::env::var_os("AURORA_QA_STATE_FILE").is_some_and(|v| !v.is_empty())
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    fn ledger() -> &'static std::sync::Mutex<Ledger> {
        static LEDGER: std::sync::OnceLock<std::sync::Mutex<Ledger>> = std::sync::OnceLock::new();
        LEDGER.get_or_init(|| std::sync::Mutex::new(Ledger::default()))
    }

    pub(super) fn accepted(app_id: AppId, request: Option<VerifyQaRequest>, login: Option<&LoginScope>) {
        let Some(request) = request.filter(|r| current(*r) && login.is_some_and(|s| s.0 == r.epoch.login)) else { return; };
        let accepted = ledger().lock().is_ok_and(|mut l| l.accept(app_id, request));
        if accepted {
            tracing::info!(pid = std::process::id(), app_id, verify_seq = request.sequence(),
                account_epoch = request.account_epoch(), login_epoch = request.login_epoch(), "QA_VERIFY_ACCEPTED");
        }
    }

    pub(super) fn worker_finished(app_id: AppId, request: Option<VerifyQaRequest>) {
        let Some(request) = request.filter(|r| current(*r)) else { return; };
        let done = ledger().lock().is_ok_and(|mut l| l.advance(app_id, request, Stage::Accepted, Stage::WorkerDone));
        if done {
            tracing::info!(pid = std::process::id(), app_id, verify_seq = request.sequence(),
                account_epoch = request.account_epoch(), login_epoch = request.login_epoch(), "QA_VERIFY_WORKER_DONE");
        }
    }

    pub(super) fn emitted(app_id: AppId, request: Option<VerifyQaRequest>, result: &Result<VerifyReport, String>) {
        if !enabled() { return; }
        let c = Counts::from_result(result);
        let matchable = request.is_some_and(|r| current(r) && ledger().lock().is_ok_and(|mut l|
            l.advance(app_id, r, Stage::WorkerDone, Stage::Emitted(c))));
        tracing::info!(pid = std::process::id(), app_id, verify_seq = request.map_or(0, VerifyQaRequest::sequence),
            account_epoch = request.map_or(0, VerifyQaRequest::account_epoch), login_epoch = request.map_or(0, VerifyQaRequest::login_epoch), matchable,
            has_report = c.has_report, files = c.files, ok = c.ok, missing = c.missing,
            corrupt = c.corrupt, unchecked = c.unchecked, cancelled = c.cancelled,
            report_outcome = c.outcome, "QA_VERIFY_FINISHED");
    }

    fn observed_sequence(app: AppId, request: Option<VerifyQaRequest>, success: bool) -> Option<VerifyQaRequest> {
        request.filter(|_| app == 3029110 && success)
    }

    pub fn ui_observed(app_id: AppId, request: Option<VerifyQaRequest>, result: &Result<VerifyReport, String>,
        outcome: Option<Outcome>, applied: bool, scope_matches: bool) -> Option<VerifyQaRequest> {
        if !enabled() { return None; }
        let c = Counts::from_result(result);
        let matched = request.is_some_and(|r| ledger().lock().is_ok_and(|mut l| l.consume(app_id, r, c)));
        let success = scope_matches && request.is_some_and(current) && paired_success(c, outcome, applied, matched);
        tracing::info!(pid = std::process::id(), app_id, verify_seq = request.map_or(0, VerifyQaRequest::sequence),
            account_epoch = request.map_or(0, VerifyQaRequest::account_epoch), login_epoch = request.map_or(0, VerifyQaRequest::login_epoch), matched, applied, scope_matches,
            disposition = if applied { "applied" } else { "ignored" },
            has_report = c.has_report, files = c.files, ok = c.ok, missing = c.missing,
            corrupt = c.corrupt, unchecked = c.unchecked, cancelled = c.cancelled,
            report_outcome = c.outcome, ui_outcome = outcome.map(outcome_name).unwrap_or("error"),
            success, "QA_VERIFY_UI");
        observed_sequence(app_id, request, success)
    }


    #[cfg(test)]
    mod tests {
        use super::*;

        fn full() -> VerifyReport {
            let mut r = VerifyReport::default();
            r.files = 3; r.ok = 3; r
        }

        fn token(seq: u64, epoch: u64) -> VerifyQaRequest {
            VerifyQaRequest { seq: NonZeroU64::new(seq).unwrap(), epoch: VerifyQaEpoch { login: NonZeroU64::new(epoch).unwrap(), ui: NonZeroU64::new(epoch).unwrap() } }
        }

        fn complete(ledger: &mut Ledger, request: VerifyQaRequest, counts: Counts) {
            assert!(ledger.accept(3029110, request));
            assert!(ledger.advance(3029110, request, Stage::Accepted, Stage::WorkerDone));
            assert!(ledger.advance(3029110, request, Stage::WorkerDone, Stage::Emitted(counts)));
        }

        #[test]
        fn w121_qa_verify_correlates_unique_app_and_counts_fail_closed() {
            let app = 3029110;
            let c = Counts::from_result(&Ok(full()));
            let different = Counts::from_result(&Ok(VerifyReport::default()));
            let mut l = Ledger::default();
            assert!(!l.accept(0, token(1, 1)));
            assert!(!l.accept(7, token(1, 1)));
            let first = token(1, 1);
            complete(&mut l, first, c);
            assert!(!l.consume(8, first, c));
            assert!(l.consume(app, first, c));
            assert!(!l.consume(app, first, c));
            let second = token(2, 1);
            complete(&mut l, second, c);
            assert!(!l.consume(app, second, different));
            assert!(!l.consume(app, second, c));
            assert!(!l.accept(app, second));
            // Duplicate counts are never sufficient: both identities must match.
            for n in 3..=67 { complete(&mut l, token(n, 1), c); }
            assert_eq!(l.pending.len(), 64);
            assert!(!l.consume(app, token(3, 1), c));
            assert!(!l.accept(app, token(3, 1)));
            assert!(!l.accept(app, token(67, 1)));
            assert!(!l.consume(app, token(67, 2), c));
            assert!(l.consume(app, token(67, 1), c));
            assert!(l.consume(app, token(66, 1), c));
        }

        #[test]
        fn w124_display_sequence_is_the_consumed_success_only() {
            let app = 3029110;
            let counts = Counts::from_result(&Ok(full()));
            let first = token(1, 1);
            let mut ledger = Ledger::default();
            complete(&mut ledger, first, counts);
            let consumed = ledger.consume(app, first, counts);
            let success = paired_success(counts, Some(Outcome::Passed), true, consumed);
            assert_eq!(observed_sequence(app, Some(first), success), Some(first));
            assert!(observed_sequence(app, Some(first), ledger.consume(app, first, counts)).is_none());
            assert!(observed_sequence(app, Some(first), false).is_none());
            assert!(observed_sequence(7, Some(first), true).is_none());
            assert!(observed_sequence(app, None, true).is_none());
            assert_eq!(next(&AtomicU64::new(u64::MAX)), None);
        }

        #[test]
        fn w124_qa_verify_requires_accept_worker_emission_and_exact_token_once() {
            let app = 3029110;
            let c = Counts::from_result(&Ok(full()));
            let old = token(1,1);
            let fresh = token(2,2);
            let mut l = Ledger::default();
            assert!(!l.advance(app, old, Stage::WorkerDone, Stage::Emitted(c)));
            assert!(l.accept(app, old));
            assert!(!l.advance(app, old, Stage::WorkerDone, Stage::Emitted(c)));
            assert!(l.advance(app, old, Stage::Accepted, Stage::WorkerDone));
            assert!(l.accept(app, fresh));
            assert!(l.advance(app, fresh, Stage::Accepted, Stage::WorkerDone));
            assert!(l.advance(app, fresh, Stage::WorkerDone, Stage::Emitted(c)));
            assert!(l.advance(app, old, Stage::WorkerDone, Stage::Emitted(c)));
            assert!(!l.advance(app, fresh, Stage::WorkerDone, Stage::Emitted(c)));
            assert!(!l.consume(app, token(2,1), c));
            assert!(l.consume(app, fresh, c));
            assert!(!l.consume(app, fresh, c));
            assert!(!l.accept(app, fresh)); // even repeated command cannot rearm
            assert!(l.consume(app, old, c)); // UI still must match current scope/token.
            assert!(!l.consume(app, old, c));
            assert!(!l.accept(app, old));
            assert!(!fresh.belongs_to(old.epoch));
            assert!(fresh.belongs_to(fresh.epoch));
            let later = token(3,3);
            assert!(l.accept(app,later));
            assert!(l.advance(app,later,Stage::Accepted,Stage::WorkerDone));
            assert!(l.advance(app,later,Stage::WorkerDone,Stage::Emitted(c)));
            assert!(!l.consume(app,later,Counts::from_result(&Ok(VerifyReport::default()))));
            assert!(!l.consume(app,later,c));
        }

        #[test]
        fn w124_qa_verify_lost_old_request_cannot_poison_later_identity() {
            let app=3029110;
            let c=Counts::from_result(&Ok(full()));
            let mut l=Ledger::default();
            for n in 1..=65 { assert!(l.accept(app,token(n,1))); }
            assert!(!l.advance(app,token(1,1),Stage::Accepted,Stage::WorkerDone));
            let latest=token(65,1);
            assert!(l.advance(app,latest,Stage::Accepted,Stage::WorkerDone));
            assert!(l.advance(app,latest,Stage::WorkerDone,Stage::Emitted(c)));
            assert!(l.consume(app,latest,c));
        }


        #[test]
        fn w121_qa_verify_success_requires_complete_report_and_applied_ui() {
            let c = Counts::from_result(&Ok(full()));
            assert!(paired_success(c, Some(Outcome::Passed), true, true));
            assert!(!paired_success(c, Some(Outcome::Passed), true, false));
            assert!(!paired_success(c, Some(Outcome::Passed), false, true));
            assert!(!paired_success(c, Some(Outcome::Incomplete), false, true));
            assert!(!paired_success(c, Some(Outcome::NeedsReview(1)), true, true));
            let err = Counts::from_result(&Err("not a logged field".into()));
            assert!(!err.has_report && !paired_success(err, None, false, true));
            let zero = Counts::from_result(&Ok(VerifyReport::default()));
            assert_eq!(zero.outcome, "incomplete");
            assert!(!paired_success(zero, Some(Outcome::Passed), true, true));
            for kind in 0..4 {
                let mut r = full();
                match kind {
                    0 => { r.cancelled = true; },
                    1 => { r.unchecked_depots.push(1); },
                    2 => { r.ok -= 1; r.missing.push("synthetic".into()); },
                    _ => { r.ok -= 1; r.corrupt.push("synthetic".into()); },
                }
                let c = Counts::from_result(&Ok(r));
                assert_ne!(c.outcome, "passed");
                assert!(!paired_success(c, Some(Outcome::Passed), true, true));
            }
        }
    }
}

fn emit_verify_finished(sink: &Sink, app_id: AppId, result: Result<local::manage::VerifyReport, String>,
    qa_request: Option<crate::VerifyQaRequest>) {
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    qa_verify::emitted(app_id, qa_request, &result);
    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
    let _ = qa_request;
    sink(Event::VerifyFinished { app_id, result,
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        qa_request,
    });
}

// Independent read-only verification uses the original pinned worker and
// byte counters but not its legacy Download row. All scoped receipts are
// emitted by the current actor, never directly by the worker's timer.
struct IntegrityVerifyWork {
    ticket: crate::IntegrityVerifyTicket,
    progress: std::sync::Arc<local::manage::Progress>,
    last: crate::IntegrityVerifyProgress,
    cancel_reported: bool,
}

impl IntegrityVerifyWork {
    fn new(request: crate::IntegrityVerifyRequest, progress: std::sync::Arc<local::manage::Progress>) -> Option<Self> {
        use std::sync::atomic::{AtomicU64, Ordering};
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let worker = NEXT.fetch_update(Ordering::Relaxed, Ordering::Relaxed, |n| n.checked_add(1)).ok()?;
        Some(Self { ticket: crate::IntegrityVerifyTicket { request, worker }, progress,
            last: Default::default(), cancel_reported: false })
    }

    fn sample(&mut self) -> crate::IntegrityVerifyProgress {
        use std::sync::atomic::Ordering;
        let done = self.progress.done_bytes.load(Ordering::Acquire);
        let total = self.progress.total_bytes.load(Ordering::Acquire);
        let observed = (total != 0 && total >= done).then_some(total);
        // The worker publishes total after manifest enumeration. A zero
        // before that point must not become a fictitious percentage.
        // Ignore a torn/inconsistent counter read, not a fabricated clamp.
        if done >= self.last.done_bytes && self.last.total_bytes.is_none_or(|old|
            observed == Some(old) && done <= old)
        {
            self.last = crate::IntegrityVerifyProgress { done_bytes: done, total_bytes: observed };
        }
        self.last
    }

    fn snapshot(&mut self, phase: crate::IntegrityVerifyPhase) -> crate::IntegrityVerifySnapshot {
        crate::IntegrityVerifySnapshot { ticket: self.ticket.clone(), progress: self.sample(), phase }
    }

    fn progress_event(&mut self) -> Option<crate::IntegrityVerifySnapshot> {
        use std::sync::atomic::Ordering;
        let previous = self.last;
        let cancelled = self.progress.cancel.load(Ordering::Acquire);
        let changed = cancelled != self.cancel_reported;
        self.cancel_reported = cancelled;
        let phase = if cancelled { crate::IntegrityVerifyPhase::CancelRequested } else { crate::IntegrityVerifyPhase::Running };
        let snapshot = self.snapshot(phase);
        (changed || snapshot.progress != previous).then_some(snapshot)
    }

    fn cancel(&self) {
        self.progress.cancel.store(true, std::sync::atomic::Ordering::Release);
    }

    fn finish(&mut self, report: local::manage::VerifyReport, copy_current: bool) -> crate::IntegrityVerifySnapshot {
        use crate::{IntegrityVerifyOutcome as O, IntegrityVerifyPhase as P};
        use local::odin_verify::Outcome;
        use std::sync::atomic::Ordering;
        let done = self.progress.done_bytes.load(Ordering::Acquire);
        let total = self.progress.total_bytes.load(Ordering::Acquire);
        let result = if report.cancelled || self.progress.cancel.load(Ordering::Acquire) {
            O::Cancelled
        } else if !copy_current {
            O::Failed { reason: "The selected installation changed or became busy during verification.".into() }
        } else if done != total {
            O::Failed { reason: "Verification did not finish checking the selected installation.".into() }
        } else {
            match local::odin_verify::classify(&report) {
                Outcome::Passed => O::Passed { report },
                Outcome::NeedsReview(_) => O::NeedsReview { report },
                Outcome::Cancelled => O::Cancelled,
                Outcome::Incomplete => O::Failed { reason: "Verification was incomplete or its manifest was unavailable. No files were repaired.".into() },
            }
        };
        let complete = matches!(result, O::Passed { .. } | O::NeedsReview { .. });
        let mut snapshot = self.snapshot(P::Terminal(result));
        if complete {
            // Completeness and an actual matching terminal report can prove
            // a real zero-byte installation; while running, zero is unknown.
            snapshot.progress = crate::IntegrityVerifyProgress { done_bytes: done, total_bytes: Some(total) };
        }
        snapshot
    }
}

impl Drop for IntegrityVerifyWork {
    fn drop(&mut self) { self.cancel(); }
}

fn integrity_verify_cancel_waiting(cmds: &mut Cmds, ticket: &crate::IntegrityVerifyTicket) -> bool {
    // Same priority as the old verify cancellation path, but only an exact
    // accepted worker may win over this queued terminal. Do not consume or
    // reorder pending commands, and never interpret a bare AppID as a ticket.
    for _ in 0..cmds.rx.len() {
        let Ok(item) = cmds.rx.try_recv() else { break; };
        cmds.deferred.push_back(item);
    }
    cmds.deferred.iter().any(|item| matches!(&item.command,
        Command::CancelVerifyScoped { ticket: queued } if queued == ticket))
}

fn reject_integrity_verify(sink: &Sink, request: crate::IntegrityVerifyRequest, reason: impl Into<String>) {
    sink(Event::IntegrityVerify(crate::IntegrityVerifyEvent::Rejected { request, reason: reason.into() }));
}

#[cfg(test)]
mod w28_integrity_worker_tests {
    use super::*;
    use crate::{IntegrityVerifyOutcome as O, IntegrityVerifyPhase as P};
    use std::sync::{Arc, atomic::Ordering};

    fn work() -> IntegrityVerifyWork {
        let ticket = crate::w28_integrity_fixture(7, 10, 42, 1, 1);
        IntegrityVerifyWork::new(ticket.request, Arc::new(local::manage::Progress::default())).unwrap()
    }
    fn report(ok: usize) -> local::manage::VerifyReport {
        let mut report = local::manage::VerifyReport::default();
        report.files = 1;
        report.ok = ok;
        report
    }
    fn counts(work: &IntegrityVerifyWork, done: u64, total: u64) {
        work.progress.total_bytes.store(total, Ordering::Release);
        work.progress.done_bytes.store(done, Ordering::Release);
    }

    #[test]
    fn w28_verify_unknown_total_monotonic_progress_and_cancel_wins() {
        let mut w = work();
        let start = w.snapshot(P::Running);
        assert_eq!(start.progress.total_bytes, None);
        assert!(w.progress_event().is_none());
        counts(&w, 20, 100);
        let progress = w.progress_event().unwrap();
        assert_eq!((progress.progress.done_bytes, progress.progress.total_bytes), (20, Some(100)));
        assert!(w.progress_event().is_none());
        counts(&w, 5, 100);
        assert!(w.progress_event().is_none());
        counts(&w, 21, 0);
        assert!(w.progress_event().is_none());
        w.cancel();
        assert!(matches!(w.progress_event().unwrap().phase, P::CancelRequested));
        assert!(w.progress_event().is_none());
        counts(&w, 100, 100);
        assert!(matches!(w.finish(report(1), true).phase, P::Terminal(O::Cancelled)));
    }

    #[test]
    fn w28_verify_terminal_requires_complete_current_copy_not_counter_or_repair() {
        let mut w = work();
        counts(&w, 100, 100);
        assert!(matches!(w.finish(report(1), true).phase, P::Terminal(O::Passed { .. })));
        let mut missing = report(0);
        missing.missing.push("file.txt".into());
        assert!(matches!(w.finish(missing, true).phase, P::Terminal(O::NeedsReview { .. })));
        let mut incomplete = report(1);
        incomplete.unchecked_depots.push(1);
        assert!(matches!(w.finish(incomplete, true).phase, P::Terminal(O::Failed { .. })));
        assert!(matches!(w.finish(report(1), false).phase, P::Terminal(O::Failed { .. })));
        counts(&w, 99, 100);
        assert!(matches!(w.finish(report(1), true).phase, P::Terminal(O::Failed { .. })));
        let mut zero = work();
        assert_eq!(zero.snapshot(P::Running).progress.total_bytes, None);
        let terminal = zero.finish(report(1), true);
        assert_eq!(terminal.progress.total_bytes, Some(0));
        assert!(matches!(terminal.phase, P::Terminal(O::Passed { .. })));
    }

    #[test]
    fn w28_verify_waiting_cancel_matches_exact_worker_and_preserves_other_commands() {
        let (tx, rx) = mpsc::unbounded_channel();
        let inbox = CloudInbox::default();
        let mut cmds = Cmds { rx, cloud: CloudInbox::default(), voice_rooms: Default::default(),
            auto_downloads: true, remember_login: true, deferred: Default::default() };
        let old = crate::w28_integrity_fixture(7, 10, 42, 1, 1);
        let active = crate::w28_integrity_fixture(7, 10, 42, 2, 2);
        let other = crate::w28_integrity_fixture(7, 10, 43, 3, 3);
        let wrong_epoch = crate::w28_integrity_fixture(7, 9, 42, 2, 2);
        for command in [Command::CancelVerify { app_id: 42 },
            Command::CancelVerifyScoped { ticket: old.clone() },
            Command::CancelVerifyScoped { ticket: other.clone() },
            Command::CancelVerifyScoped { ticket: wrong_epoch.clone() }] {
            assert!(tx.send(Queued::new(command, &inbox)).is_ok());
        }
        assert!(!integrity_verify_cancel_waiting(&mut cmds, &active));
        assert!(tx.send(Queued::new(Command::CancelVerifyScoped { ticket: active.clone() }, &inbox)).is_ok());
        assert!(integrity_verify_cancel_waiting(&mut cmds, &active));
        assert_eq!(cmds.deferred.len(), 5);
        assert!(matches!(&cmds.deferred[0].command, Command::CancelVerify { app_id: 42 }));
        for (index, expected) in [(1, old), (2, other), (3, wrong_epoch), (4, active)] {
            assert!(matches!(&cmds.deferred[index].command,
                Command::CancelVerifyScoped { ticket } if ticket == &expected));
        }
    }
}

const PROTOCOL_VERSION: u32 = 65580;
const OS_TYPE_WIN11: u32 = 20;
/// Status | PlayerName | Presence | LastSeen | GameExtraInfo | RichPresence
const PERSONA_FLAGS: u32 = 1 | 2 | 16 | 64 | 256 | 4096;

mod achievement_reads;
mod cloud_policy;

// A prefix initializer's error remains typed until its own worker receipt is
// reduced. Ordinary failures and pre-spawn cancellation have different cleanup
// evidence from a possibly still-running initializer.
#[cfg(not(windows))]
enum PrefixJobError {
    CancelledBeforeStart,
    CopyChanged(String),
    Prepare(launch::PrepareFailure),
}

#[cfg(not(windows))]
impl PrefixJobError {
    fn message(self) -> String {
        match self {
            Self::CancelledBeforeStart => "Game launch cancelled.".into(),
            Self::CopyChanged(reason) => reason,
            Self::Prepare(reason) => reason.message().into(),
        }
    }

    fn cleanup_unverified(&self) -> bool {
        matches!(self, Self::Prepare(launch::PrepareFailure::CleanupUnverified))
    }
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
struct RetainedPrefix {
    scope: crate::LaunchScope,
    instance: u64,
    // Both the original initializer identity and the actual filesystem lease
    // survive cancellation, stale receipt and actor/channel replacement.
    _initializer: launch::odin_helper::Setup,
    files: cloud_policy::CopyUse,
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
static PREFIX_CLEANUP_UNVERIFIED: std::sync::Mutex<Vec<RetainedPrefix>> =
    std::sync::Mutex::new(Vec::new());

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
pub fn prefix_cleanup_unverified(scope: &crate::LaunchScope) -> bool {
    if scope.owner == 0 || scope.login_epoch == 0 || scope.app_id == 0 || scope.turn == 0 {
        return false;
    }
    PREFIX_CLEANUP_UNVERIFIED.lock().unwrap_or_else(|e| e.into_inner())
        .iter().any(|old| old.instance != 0 && old.scope.same_turn(scope))
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
pub fn prefix_cleanup_blocks_copy(path: &std::path::Path) -> bool {
    let Ok(key) = cloud_policy::CopyKey::new(path) else { return false; };
    PREFIX_CLEANUP_UNVERIFIED.lock().unwrap_or_else(|e| e.into_inner())
        .iter().any(|old| old.files.key().overlaps(&key))
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
pub fn prefix_cleanup_blocks_ticket(ticket: &crate::LaunchCopyTicket, owner: SteamId, login: u64) -> bool {
    ticket.matches_context(owner, login) && ticket.current_copy()
        && prefix_cleanup_blocks_copy(&ticket.canonical)
}

// Read-only, generic reason. No path, account or process identity escapes.
#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
pub fn prefix_cleanup_block_reason() -> &'static str {
    launch::PrepareFailure::CleanupUnverified.message()
}

#[cfg(not(windows))]
struct PrefixWorkerLease {
    scope: crate::LaunchScope,
    instance: u64,
    setup: Option<launch::odin_helper::Setup>,
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    files: Option<cloud_policy::CopyUse>,
    started: bool,
    verified: bool,
}

#[cfg(not(windows))]
impl PrefixWorkerLease {
    fn begin_run(&mut self) { self.started = true; }

    fn observe_result(&mut self, result: &Result<launch::PrefixReadback, PrefixJobError>) {
        // Only the same worker's typed terminal result can attest cleanup.
        // Do not infer it from elapsed time, current AppID, or receiving any reply.
        if self.setup.is_none() { return; } // already transferred; a duplicate cannot release it
        self.verified = !self.started || !result.as_ref().err().is_some_and(PrefixJobError::cleanup_unverified);
        if !self.verified {
            self.retain_unverified();
        }
    }

    fn retain_unverified(&mut self) {
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        if let (Some(initializer), Some(files)) = (self.setup.take(), self.files.take()) {
            let instance = initializer.instance();
            debug_assert_eq!(self.instance, instance);
            // Transfer real copy occupancy before retiring the actor-local
            // scheduling entry. A different disk copy of the same AppID is
            // not blocked forever. The old physical copy is not released.
            let mut retained = PREFIX_CLEANUP_UNVERIFIED.lock().unwrap_or_else(|e| e.into_inner());
            initializer.detach_active();
            retained.push(RetainedPrefix { scope: self.scope, instance, _initializer: initializer, files });
        }
    }

    fn matches_scope(&self, scope: crate::LaunchScope) -> bool {
        self.instance != 0 && self.scope == scope
    }
}

#[cfg(not(windows))]
impl Drop for PrefixWorkerLease {
    fn drop(&mut self) {
        // If the worker panics or the actor/receiver disappears after it
        // entered initialization, lack of a verified receipt is not cleanup.
        if self.started && !self.verified { self.retain_unverified(); }
    }
}

#[cfg(all(test, target_os = "linux", target_arch = "aarch64"))]
mod prefix_cleanup_receipt_tests {
    use super::*;

    fn fixture(label: &str) -> (crate::LaunchScope, std::path::PathBuf, std::path::PathBuf) {
        let n = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)
            .unwrap().as_nanos();
        let root = std::env::temp_dir().join(format!("aurora-w29-prefix-{label}-{n}"));
        (crate::LaunchScope { owner: 777, login_epoch: 19, app_id: 42, turn: n as u64, phase: crate::LaunchPhase::Spawn },
         root.join("copy-a"), root.join("copy-b"))
    }

    fn lease(jobs: &launch::odin_helper::PrefixSetups, scope: crate::LaunchScope, dir: &std::path::Path)
        -> PrefixWorkerLease {
        let setup = jobs.begin(scope.app_id).unwrap();
        PrefixWorkerLease { scope, instance: setup.instance(), setup: Some(setup),
            files: Some(cloud_policy::CopyUse::claim(scope.owner, scope.login_epoch, scope.app_id, dir).unwrap()),
            started: false, verified: false }
    }

    #[test]
    fn cleanup_unverified_late_duplicate_and_relogin_keep_only_actual_copy() {
        let (scope, a, b) = fixture("unverified");
        let jobs = launch::odin_helper::PrefixSetups::default();
        let mut old = lease(&jobs, scope, &a);
        old.begin_run();
        let replacement = crate::LaunchScope { login_epoch: scope.login_epoch + 1, turn: scope.turn + 1, ..scope };
        assert!(!old.matches_scope(replacement)); // cancelled/late receipt never belongs to the new turn
        let failure = Err(PrefixJobError::Prepare(launch::PrepareFailure::CleanupUnverified));
        old.observe_result(&failure);
        old.observe_result(&failure); // duplicate terminal cannot transfer twice
        old.observe_result(&Err(PrefixJobError::Prepare(launch::PrepareFailure::TimedOut)));
        assert!(prefix_cleanup_unverified(&scope));
        assert!(!prefix_cleanup_unverified(&replacement));
        assert!(prefix_cleanup_blocks_copy(&a));
        assert!(!prefix_cleanup_blocks_copy(&b));
        assert!(cloud_policy::CopyUse::claim(replacement.owner, replacement.login_epoch, replacement.app_id, &a).is_err());
        let other = lease(&jobs, replacement, &b);
        drop(old);
        assert!(jobs.running(replacement.app_id));
        assert!(prefix_cleanup_blocks_copy(&a));
        drop(other);
        assert!(!jobs.running(replacement.app_id));
    }

    #[test]
    fn normal_failure_and_prestart_cancel_release_for_same_copy_retry() {
        let (scope, a, _) = fixture("verified");
        let jobs = launch::odin_helper::PrefixSetups::default();
        let mut first = lease(&jobs, scope, &a);
        first.observe_result(&Err(PrefixJobError::CancelledBeforeStart));
        drop(first);
        let mut second = lease(&jobs, scope, &a);
        second.begin_run();
        second.observe_result(&Err(PrefixJobError::Prepare(launch::PrepareFailure::TimedOut)));
        drop(second);
        assert!(!prefix_cleanup_unverified(&scope));
        assert!(!prefix_cleanup_blocks_copy(&a));
        let next = lease(&jobs, crate::LaunchScope { turn: scope.turn + 1, ..scope }, &a);
        drop(next);
    }

    #[test]
    fn entered_worker_without_verified_receipt_keeps_physical_copy() {
        let (scope, a, b) = fixture("drop");
        let jobs = launch::odin_helper::PrefixSetups::default();
        let mut first = lease(&jobs, scope, &a);
        first.begin_run();
        drop(first);
        assert!(prefix_cleanup_unverified(&scope));
        assert!(prefix_cleanup_blocks_copy(&a));
        assert!(!prefix_cleanup_blocks_copy(&b));
        assert!(!jobs.running(scope.app_id));
    }
}
pub(super) mod beta_access;
pub(super) use cloud_policy::Inbox as CloudInbox;
mod login_events;
pub(super) mod notifications;
pub(super) mod private_apps;
mod discovery_preferences;
mod store_preferences;
pub use store_preferences::compat_feedback as compatibility_feedback;
mod cart_scope;
pub use cart_scope::{Decision, TransactionKind};

/// One-shot local review. Approval reports a decision; it does not place an order.
pub struct TransactionReview {
    prompt: std::sync::Arc<()>,
    ticket: std::sync::Arc<()>,
    pub default: Decision,
}

enum ReviewRequest {
    Open { kind: TransactionKind, owner: SteamId, currency: Option<i32>, ticket: std::sync::Arc<()>,
           reply: tokio::sync::oneshot::Sender<TransactionReview> },
    Answer { review: TransactionReview, choice: Decision,
             reply: tokio::sync::oneshot::Sender<Option<TransactionKind>> },
}

impl crate::Client {
    fn queue_transaction_review(&self, ticket: std::sync::Arc<()>, request: ReviewRequest) -> bool {
        let crate::ClientTx::Engine(tx, inbox) = &self.tx else { return false };
        // The engine consumes the typed envelope before dispatching its read-only carrier.
        let mut queued = Queued::new(Command::LoadCart { ticket }, inbox);
        queued.transaction_review = Some(request);
        tx.send(queued).is_ok()
    }

    /// Start a review bound to the caller's observed owner, wallet and live cart ticket.
    pub async fn review_transaction(&self, kind: TransactionKind, owner: SteamId, currency: Option<i32>,
        ticket: std::sync::Arc<()>) -> Option<TransactionReview> {
        let (reply, rx) = tokio::sync::oneshot::channel();
        if !self.queue_transaction_review(ticket.clone(), ReviewRequest::Open { kind, owner, currency, ticket, reply }) { return None; }
        rx.await.ok()
    }

    /// Consumes the review; stale, cancelled and disconnected answers never grant approval.
    pub async fn answer_transaction_review(&self, review: TransactionReview, choice: Decision) -> Option<TransactionKind> {
        let (reply, rx) = tokio::sync::oneshot::channel();
        if !self.queue_transaction_review(review.ticket.clone(), ReviewRequest::Answer { review, choice, reply }) { return None; }
        rx.await.ok().flatten()
    }
}

mod inventory_scope;
mod review_scope;
mod friend_join;
mod wishlist_sync;
mod library;
use wishlist_sync::Action as WishAction;

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
mod odin_stop;

// The gate retains its original process-scope proof. A distinct review
// registry binds each installation to a never-reused route/worker nonce and
// the exact weak worker identity. Only an accepted GameStarted arms a ticket.
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
struct StopBinding {
    route_nonce: u64,
    worker_nonce: u64,
    run: std::sync::Weak<std::sync::atomic::AtomicBool>,
    started: bool,
}
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
#[derive(Default)]
struct StopReviewRegistry {
    routes: HashMap<AppId, StopBinding>,
    ready: Option<crate::StopReviewTicket>,
    last_started_nonce: u64,
}
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
impl StopReviewRegistry {
    fn install(&mut self, app: AppId, run: &std::sync::Arc<std::sync::atomic::AtomicBool>) -> Option<crate::StopReviewTicket> {
        let retired = self.retire(app);
        self.routes.insert(app, StopBinding { route_nonce: odin_stop::order(), worker_nonce: odin_stop::order(),
            run: std::sync::Arc::downgrade(run), started: false });
        retired
    }
    #[cfg(test)]
    fn ready(&mut self, owner: SteamId, epoch: u64, app: AppId,
        run: Option<&std::sync::Arc<std::sync::atomic::AtomicBool>>) -> Option<crate::StopReviewTicket> {
        self.observe_start(owner, epoch, app, run, true).flatten()
    }
    fn observe_start(&mut self, owner: SteamId, epoch: u64, app: AppId,
        run: Option<&std::sync::Arc<std::sync::atomic::AtomicBool>>, eligible: bool)
        -> Option<Option<crate::StopReviewTicket>> {
        let binding = self.routes.get_mut(&app)?;
        let run = run?;
        if owner == 0 || epoch == 0 || app == 0 || binding.route_nonce == 0 || binding.worker_nonce == 0
            || binding.route_nonce <= self.last_started_nonce || binding.started
            || !binding.run.ptr_eq(&std::sync::Arc::downgrade(run))
            || run.load(std::sync::atomic::Ordering::Acquire) { return None; }
        let ticket = crate::StopReviewTicket { owner, launch_epoch: epoch, app_id: app,
            route_nonce: binding.route_nonce, worker_nonce: binding.worker_nonce };
        binding.started = true;
        self.last_started_nonce = binding.route_nonce;
        // Keep the one-time observation even if the real gate has no target.
        // It may start play but cannot mint a normal-exit ticket.
        self.ready = eligible.then_some(ticket);
        Some(self.ready)
    }
    fn claim(&mut self, ticket: crate::StopReviewTicket, owner: SteamId, epoch: u64, issued: u64,
        run: Option<&std::sync::Arc<std::sync::atomic::AtomicBool>>) -> bool {
        let Some(binding) = self.routes.get(&ticket.app_id) else { return false; };
        if !ticket.matches(owner, epoch, ticket.app_id) || self.ready != Some(ticket)
            || !binding.started || ticket.route_nonce != binding.route_nonce
            || ticket.worker_nonce != binding.worker_nonce || issued <= ticket.route_nonce
            || run.is_none_or(|r| !binding.run.ptr_eq(&std::sync::Arc::downgrade(r))
                || r.load(std::sync::atomic::Ordering::Acquire)) { return false; }
        self.ready = None; // before calling the original one-shot Gate
        true
    }
    fn revoke(&mut self, app: AppId) -> Option<crate::StopReviewTicket> {
        self.ready.take_if(|ticket| ticket.app_id == app)
    }
    fn retire(&mut self, app: AppId) -> Option<crate::StopReviewTicket> {
        self.routes.remove(&app);
        self.revoke(app)
    }
    fn rebind(&mut self, owner: SteamId, epoch: u64,
        flags: &HashMap<AppId, std::sync::Arc<std::sync::atomic::AtomicBool>>) -> Option<crate::StopReviewTicket> {
        let old = self.ready.take()?;
        let binding = self.routes.get_mut(&old.app_id)?;
        if owner == 0 || epoch == 0 || old.owner != owner || old.launch_epoch == epoch || !binding.started
            || binding.route_nonce != old.route_nonce || binding.worker_nonce != old.worker_nonce
            || flags.get(&old.app_id).is_none_or(|r| !binding.run.ptr_eq(&std::sync::Arc::downgrade(r))
                || r.load(std::sync::atomic::Ordering::Acquire)) { return None; }
        let nonce = odin_stop::order();
        if nonce == 0 { return None; }
        binding.route_nonce = nonce;
        self.last_started_nonce = nonce;
        let ticket = crate::StopReviewTicket { launch_epoch: epoch, route_nonce: nonce, ..old };
        self.ready = Some(ticket);
        Some(ticket)
    }
}

#[cfg(test)]
mod w32_stop_review_registry_tests {
    use super::*;
    use std::sync::{Arc, atomic::{AtomicBool, Ordering}};
    #[test]
    fn w32_stop_review_exact_actor_worker_same_title_replacement_and_once() {
        let mut r = StopReviewRegistry::default();
        let a = Arc::new(AtomicBool::new(false));
        let b = Arc::new(AtomicBool::new(false));
        r.install(42, &a);
        assert!(r.ready(7, 9, 42, Some(&b)).is_none());
        let old = r.ready(7, 9, 42, Some(&a)).unwrap();
        assert_eq!(r.install(42, &b), Some(old));
        assert!(r.ready(7, 9, 42, Some(&a)).is_none());
        let current = r.ready(7, 9, 42, Some(&b)).unwrap();
        assert_ne!(old, current);
        assert!(!r.claim(old, 7, 9, odin_stop::order(), Some(&b)));
        assert!(!r.claim(current, 8, 9, odin_stop::order(), Some(&b)));
        assert!(!r.claim(current, 7, 10, odin_stop::order(), Some(&b)));
        assert!(!r.claim(current, 7, 9, current.route_nonce, Some(&b)));
        assert!(!r.claim(current, 7, 9, odin_stop::order(), Some(&a)));
        assert!(r.claim(current, 7, 9, odin_stop::order(), Some(&b)));
        assert!(!r.claim(current, 7, 9, odin_stop::order(), Some(&b)));
        assert!(r.ready(7, 9, 42, Some(&b)).is_none());
        assert!(r.retire(42).is_none());
        r.install(42, &a); r.install(43, &b);
        let new_title = r.ready(7, 9, 43, Some(&b)).unwrap();
        assert!(r.ready(7, 9, 42, Some(&a)).is_none());
        b.store(true, Ordering::Release);
        assert!(!r.claim(new_title, 7, 9, odin_stop::order(), Some(&b)));
    }
    #[test]
    fn w50_unverified_start_is_observed_but_never_grants_review() {
        let mut registry = StopReviewRegistry::default();
        let worker = Arc::new(AtomicBool::new(false));
        registry.install(42, &worker);
        assert_eq!(registry.observe_start(7, 9, 42, Some(&worker), false), Some(None));
        assert!(registry.ready(7, 9, 42, Some(&worker)).is_none());
        assert!(registry.rebind(7, 10, &HashMap::from([(42, worker.clone())])).is_none());
        registry.install(42, &worker);
        assert!(registry.observe_start(7, 10, 42, Some(&worker), true).flatten().is_some());
    }
    #[test]
    fn w32_stop_review_epoch_rebind_requires_same_live_worker() {
        let mut r = StopReviewRegistry::default();
        let a = Arc::new(AtomicBool::new(false));
        r.install(42, &a);
        let old = r.ready(7, 9, 42, Some(&a)).unwrap();
        let flags = HashMap::from([(42, a.clone())]);
        let new = r.rebind(7, 10, &flags).unwrap();
        assert_ne!(old, new);
        assert!(!r.claim(old, 7, 10, odin_stop::order(), Some(&a)));
        assert!(r.claim(new, 7, 10, odin_stop::order(), Some(&a)));
        assert!(r.rebind(7, 11, &flags).is_none());
        r.install(42, &a); let _ = r.ready(7, 10, 42, Some(&a)).unwrap();
        assert!(r.rebind(8, 11, &flags).is_none());
    }
}
#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
mod odin_verify;
#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
type StopScope = odin_stop::Scope;
#[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
type StopScope = ();

fn family_request(command: &Command) -> bool {
    matches!(command, Command::LoadFamily { .. } | Command::RecheckFamilyCopies(_) | Command::CreateFamily { .. }
        | Command::RenameFamily { .. } | Command::InviteToFamily { .. }
        | Command::CancelFamilyInvite { .. } | Command::ResendFamilyInvite { .. }
        | Command::JoinFamily { .. } | Command::RemoveFromFamily { .. } | Command::DeleteFamily { .. }
        | Command::SetPreferredLender { .. })
}

fn may_remove_workshop_files(
    active_owner: SteamId,
    owner: SteamId,
    online: bool,
    app_id: AppId,
    file_id: u64,
) -> bool {
    owner != 0 && owner == active_owner && online && app_id != 0 && file_id != 0
}

fn unambiguous_workshop_library(
    mut libraries: impl Iterator<Item = std::path::PathBuf>,
) -> Option<std::path::PathBuf> {
    let first = libraries.next()?;
    libraries.all(|library| library == first).then_some(first)
}

async fn finish_workshop_unsubscribe(
    result: Result<(), String>,
    app_id: AppId,
    file_id: u64,
    policy: crate::workshop::LocalDeleteConfirmation,
    source_live: impl Fn() -> bool + Send + 'static,
    locate_library: impl FnOnce() -> Option<std::path::PathBuf> + Send + 'static,
) -> Event {
    use crate::workshop::LocalDeleteConfirmation::ConfirmedDelete;

    if result.is_ok() && policy == ConfirmedDelete && source_live() {
        let _ = tokio::task::spawn_blocking(move || {
            // The scope can retire both while awaiting Steam and while waiting
            // for a blocking slot / reading the local install list. Never
            // start a delete after observing that retirement.
            if !source_live() {
                return;
            }
            if let Some(library) = locate_library()
                && source_live()
                && let Err(e) = crate::workshop::apply_unsubscribe_local_policy(
                    &library, app_id, file_id, policy,
                )
            {
                tracing::warn!(
                    "workshop {app_id}/{file_id}: refused to prune unsubscribed files: {e}"
                );
            }
        })
        .await;
    }
    Event::WorkshopUnsubscribed { file_id, result }
}

#[cfg(test)]
#[tokio::test]
async fn workshop_commands_and_replies_plain_unsubscribe_preserves_local_after_success() {
    use crate::workshop::{
        LocalDeleteConfirmation::KeepLocalFiles,
        workshop_preserve_fixture::{APP, Fixture, KEEP},
    };

    let fixture = Fixture::new();
    let receipt = finish_workshop_unsubscribe(
        Ok(()),
        APP,
        KEEP,
        KeepLocalFiles,
        || panic!("plain unsubscribe has no local write to authorize"),
        || panic!("plain unsubscribe must not even select a local library"),
    )
    .await;
    assert!(matches!(
        receipt,
        Event::WorkshopUnsubscribed {
            file_id: KEEP,
            result: Ok(())
        }
    ));
    fixture.assert_kept();
}

#[cfg(test)]
#[tokio::test]
async fn workshop_commands_and_replies_explicit_local_delete_requires_a_current_confirmed_scope() {
    use crate::workshop::{
        LocalDeleteConfirmation::ConfirmedDelete,
        workshop_preserve_fixture::{APP, Fixture, KEEP, OWNER},
    };
    let fixture = Fixture::new();
    assert!(may_remove_workshop_files(OWNER, OWNER, true, APP, KEEP));
    assert!(!may_remove_workshop_files(
        OWNER,
        OWNER + 1,
        true,
        APP,
        KEEP
    ));
    assert!(!may_remove_workshop_files(OWNER, 0, true, APP, KEEP));
    assert!(!may_remove_workshop_files(OWNER, OWNER, false, APP, KEEP));
    assert!(!may_remove_workshop_files(OWNER, OWNER, true, 0, KEEP));
    assert!(!may_remove_workshop_files(OWNER, OWNER, true, APP, 0));
    let library = fixture.library.clone();
    let ambiguous = unambiguous_workshop_library(
        [library.clone(), library.join("not-the-same-library")].into_iter(),
    );
    assert!(ambiguous.is_none());
    let _receipt = finish_workshop_unsubscribe(
        Ok(()),
        APP,
        KEEP,
        ConfirmedDelete,
        || true,
        move || ambiguous,
    )
    .await;
    fixture.assert_kept();
    let refusal = finish_workshop_unsubscribe(
        Err("synthetic Steam refusal".into()),
        APP,
        KEEP,
        ConfirmedDelete,
        || panic!("do not begin on a failed reply"),
        || panic!("do not choose a library after a failed reply"),
    )
    .await;
    assert!(matches!(
        refusal,
        Event::WorkshopUnsubscribed { result: Err(_), .. }
    ));
    let owned_scope: Sink = std::sync::Arc::new(|_| {});
    let scope = std::sync::Arc::new(login_events::LoginEvents::new(&owned_scope));
    let retired = std::sync::Arc::downgrade(&scope);
    drop(scope);
    let _receipt = finish_workshop_unsubscribe(
        Ok(()),
        APP,
        KEEP,
        ConfirmedDelete,
        move || retired.strong_count() != 0,
        || panic!("stale connection may not select a library"),
    )
    .await;
    let current = std::sync::Arc::new(login_events::LoginEvents::new(&owned_scope));
    let live = std::sync::Arc::downgrade(&current);
    let library = fixture.library.clone();
    let _receipt = finish_workshop_unsubscribe(
        Ok(()),
        APP,
        KEEP,
        ConfirmedDelete,
        move || live.strong_count() != 0,
        move || {
            drop(current);
            Some(library)
        },
    )
    .await;
    fixture.assert_kept();

    let library = fixture.library.clone();
    let current = std::sync::Arc::new(login_events::LoginEvents::new(&owned_scope));
    let live = std::sync::Arc::downgrade(&current);
    let receipt = finish_workshop_unsubscribe(
        Ok(()),
        APP,
        KEEP,
        ConfirmedDelete,
        move || live.strong_count() != 0,
        move || Some(library),
    )
    .await;
    assert!(matches!(
        receipt,
        Event::WorkshopUnsubscribed {
            file_id: KEEP,
            result: Ok(())
        }
    ));
    // Wave 31B remote-only unsubscribe policy: even the legacy ConfirmedDelete
    // variant is a no-op against local Workshop files and records.
    fixture.assert_kept();
    fixture.assert_siblings_preserved();
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn held_row_ready(
    network: bool,
    live_owner: bool,
    link: Link,
    catalog_fresh: bool,
    app_known: bool,
    occupied: bool,
    queued: bool,
    has_skip: bool,
    blocked_reason: bool,
) -> bool {
    if link != Link::Online || occupied || queued {
        return false;
    }
    if network {
        // F14-3: automatic reconnect is never explicit manual intent and
        // requires full catalog readiness plus owned app presence.
        catalog_fresh && app_known
    } else if catalog_fresh {
        app_known
    } else {
        // Cold PICS explicit human Review -> Confirm on non-dismissed,
        // non-ReleaseChanged held rows (e.g. Saved/Paused/Transfer): physical
        // storage check + durable persist enqueue into owner-scoped
        // manual_requests, leaving ownership and frozen==now proof to pump().
        live_owner && !has_skip && !blocked_reason
    }
}

// The session and integration tests enter through the same command handler.
// Its only dispatch signal is a successful durable enqueue: neither a rejected
// ticket nor a persisted storage error can inadvertently pump a waiting job.
#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
fn handle_held_command(
    cmd: Command, held: &mut crate::download::held::Queue,
    queue: &mut std::collections::VecDeque<crate::download::InstallRequest>,
    apps: &HashMap<AppId, OwnedApp>, link: Link, fresh: bool, auto_downloads: bool, any_active: bool,
    manual: &mut HashSet<AppId>, live_owner: bool, occupied: impl Fn(AppId) -> bool,
    persist: impl FnOnce(&crate::download::held::Queue,
        &std::collections::VecDeque<crate::download::InstallRequest>) -> std::io::Result<()>,
) -> bool {
    use crate::download::held::{Action, Reason};
    let Command::HeldDownload { ticket, visit, action } = cmd else { return false };
    if held.visit() != visit { return false; }
    let network = matches!(action, Action::Reconnect { .. });
    let action = match action {
        Action::Reconnect { generation } if auto_downloads && !any_active && held.admits_reconnect(generation, ticket) => Action::Confirm,
        Action::Reconnect { .. } => return false,
        // A raw/manual Confirm cannot spend another kind of capability.
        Action::Confirm if held.rows.iter().any(|r| r.reconnect_ticket() == Some(ticket)) => return false,
        other => other,
    };
    let catalog_fresh = fresh && held.catalog_ready;
    let ready = held.rows.iter().find(|r| if network {
        action == Action::Confirm && r.reconnect_ticket() == Some(ticket)
    } else { r.ticket == ticket }).is_some_and(|row| {
        let id = row.request.app_id;
        held_row_ready(
            network,
            live_owner,
            link,
            catalog_fresh,
            apps.contains_key(&id),
            occupied(id),
            queue.iter().any(|r| r.app_id == id),
            held.has_skip(id),
            matches!(row.reason, Reason::ReleaseChanged | Reason::Legacy),
        )
    });
    if ready && catalog_fresh && matches!(action, Action::Review | Action::Confirm) && !held.review_current(ticket, apps) {
        return false;
    }
    let affected=held.rows.iter().find(|r|r.ticket==ticket || (network && r.reconnect_ticket()==Some(ticket)))
        .map(|r|r.request.app_id).or_else(||held.skipped().find(|r|r.ticket==ticket).map(|r|r.app_id));
    let old = (held.clone(), queue.clone());
    let before = queue.len();
    if !held.resolve(ticket, visit, action, ready, queue) { return false; }
    if held.visit() != visit {
        (*held, *queue) = old;
        return false;
    }
    if persist(held, queue).is_err() {
        (*held, *queue) = old;
        held.reject_commit(ticket);
        return false;
    }
    held.unsaved = false;
    if let Some(id)=affected {
        // Only a committed human action against this visit/ticket may mark an
        // existing request. Enable without a queue is not a future install,
        // and held Confirm must never mint a dismissed-release retry receipt.
        if network || action==Action::Remove {
            manual.remove(&id);
        } else if live_owner && matches!(action,Action::Confirm|Action::Enable)
            && let Some(request)=queue.iter_mut().find(|r|r.app_id==id) {
            if action == Action::Confirm {
                if let Some(target) = request.target.as_mut() {
                    target.retry = None;
                    target.pending_retry = None;
                }
            } else {
                held.note_manual(request);
            }
            manual.insert(id);
        }
    }
    action == Action::Confirm && queue.len() > before
}

#[cfg(all(test, target_os = "linux", target_arch = "aarch64"))]
mod w44_held_entry_tests {
    use super::*;
    use crate::download::{Failure, InstallRequest, held::{Action, Queue, Reason, Step}, odin::Target};
    use std::{collections::VecDeque, path::PathBuf};

    struct Fixture {
        _dir: tempfile::TempDir, path: PathBuf,
        held: Queue, pending: VecDeque<InstallRequest>, req: InstallRequest, apps: HashMap<AppId, OwnedApp>,
        link: Link, fresh: bool, enabled: bool, active: bool, storage: SharedStorageJobs, pumps: usize,
        manual: HashSet<AppId>,
    }

    impl Fixture {
        fn new() -> Self {
            // Real storage identity and real private persistence, never a game library.
            // CI needs a writable supported mount with STATX_MNT_ID_UNIQUE.
            let dir = tempfile::tempdir().unwrap();
            let root = dir.path().canonicalize().unwrap();
            std::fs::create_dir_all(root.join("steamapps/common")).unwrap();
            let (library, _) = local::odin_storage::preview(&root, None).expect("local fixture mount");
            assert!(library.can_restore(), "fixture mount must support unique mount IDs");
            let app = OwnedApp { app_id: 17, name: "Fixture".into(), install_dir: "Fixture".into(),
                branches: vec![model::Branch { name: "public".into(), build_id: 7, ..Default::default() }],
                ..Default::default() };
            let req = InstallRequest { app_id: 17, library: root.clone(), steam_root: root.clone(), branch: "public".into(),
                language: "english".into(), skip_dlc: vec![], add_dlc: vec![], platform: String::new(),
                target: Some(Target::new(library, &app).expect("unoccupied fixture target")) };
            let mut held = Queue::default();
            held.catalog_ready = true;
            Self { _dir: dir, path: root.join("held.json"), held, pending: VecDeque::new(), req, apps: HashMap::from([(17, app)]),
                link: Link::Online, fresh: true, enabled: true, active: false, storage: Default::default(), pumps: 0, manual: Default::default() }
        }
        fn dispatch(&mut self) -> (AppId, u64) {
            assert!(self.held.dispatch(&mut self.req, &self.apps[&17]));
            self.held.worker().unwrap()
        }
        fn recover(&mut self) -> u64 {
            self.held.leave();
            self.held.disconnected(true);
            self.held.recovered();
            self.held.reconnect_generation().unwrap()
        }
        fn fail(&mut self) {
            let error = Failure::from(std::io::Error::from(std::io::ErrorKind::ConnectionReset));
            self.held.complete(17, Some(&self.req), Err(&error));
        }
        fn late(&mut self) -> (u64, u64) {
            let worker = self.dispatch();
            let generation = self.recover();
            self.fail();
            (generation, self.held.rows[0].reconnect_ticket_for_job(worker).unwrap())
        }
        fn submit(&mut self, ticket: u64, visit: u64, action: Action) -> bool {
            let cmd = Command::HeldDownload { ticket, visit, action };
            let pump = handle_held_command(cmd, &mut self.held, &mut self.pending, &self.apps, self.link, self.fresh,
                self.enabled, self.active, &mut self.manual, true, |id| storage_busy(&self.storage, id),
                |held, queue| store::write_private(&self.path, &held.encode(None, false, queue)?));
            if pump { self.pumps += 1; }
            pump
        }
        fn retry(&mut self, key: u64, generation: u64) -> bool {
            self.submit(key, self.held.visit(), Action::Reconnect { generation })
        }
    }

    #[test]
    fn w109_install_again_marks_only_the_same_restored_selection() {
        let mut f=Fixture::new();
        f.pending.push_back(f.req.clone());
        let mut wrong=f.req.clone();wrong.branch="different".into();
        note_manual_resident(&f.held,&mut f.pending,&mut f.manual,&wrong);
        assert!(f.manual.is_empty() && f.pending.len()==1);
        note_manual_resident(&f.held,&mut f.pending,&mut f.manual,&f.req);
        assert!(f.manual.contains(&17) && f.pending.len()==1);
        f.manual.clear();
        f.held.hold(f.pending.pop_front().unwrap(),Reason::Saved);
        note_manual_resident(&f.held,&mut f.pending,&mut f.manual,&f.req);
        assert!(f.manual.contains(&17) && f.held.has(17) && f.pending.is_empty());
    }

    #[test]
    fn late_same_job_is_spent_once_and_only_after_persist() {
        let mut f = Fixture::new();
        let (generation, key) = f.late();
        assert!(!f.submit(key, f.held.visit(), Action::Confirm)); // no manual fallback
        assert!(!f.submit(key, f.held.visit().wrapping_sub(1), Action::Reconnect { generation }));
        assert!(f.retry(key, generation));
        assert!(f.manual.is_empty()); // reconnect is never promoted to a user action
        assert!(!f.retry(key, generation));
        assert_eq!((f.pumps, f.pending.len()), (1, 1));
        let bytes = std::fs::read(&f.path).unwrap();
        let saved: Vec<InstallRequest> = serde_json::from_slice(&bytes).unwrap();
        assert_eq!((saved[0].library.as_path(), saved[0].branch.as_str()), (f.req.library.as_path(), "public"));
        assert_eq!(saved[0].target.as_ref().unwrap().folder(), "Fixture");
    }

    #[test]
    fn replacement_job_other_account_and_old_generation_never_relabel() {
        let mut f = Fixture::new();
        let old_job = f.dispatch();
        let g1 = f.recover();
        f.held.complete(17, Some(&f.req), Ok(()));
        let new_job = f.dispatch();
        assert_ne!(old_job, new_job);
        f.fail();
        assert!(f.held.rows[0].reconnect_ticket_for_job(old_job).is_none());
        let key = f.held.rows[0].reconnect_ticket_for_job(new_job).unwrap();
        assert!(!f.retry(key, g1)); // same app, new job after snapshot
        let g2 = f.recover();
        assert_ne!(g1, g2);
        assert!(!f.retry(key, g1)); // even when paired with today's visit
        let mut other = Fixture::new();
        let (other_g, other_key) = other.late();
        assert!(!other.retry(key, other_g) && !other.retry(other_key, g2));
        assert!(f.retry(key, g2) && other.retry(other_key, other_g));
    }

    #[test]
    fn disk_ticket_is_snapshot_only_and_manual_offline_revokes_it() {
        let mut f = Fixture::new();
        let worker = f.dispatch();
        f.fail();
        let old = f.held.rows[0].reconnect_ticket().unwrap();
        let bytes = f.held.encode(None, false, &f.pending).unwrap();
        let json: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(json[0]["retry_on_reconnect"], true);
        assert!(json[0].get("source_job").is_none() && json[0].get("generation").is_none());
        f.held = Queue::load(Ok(bytes));
        f.held.catalog_ready = true;
        let key = f.held.rows[0].reconnect_ticket().unwrap();
        assert_ne!(key, old);
        assert!(f.held.rows[0].reconnect_ticket_for_job(worker).is_none());
        let g1 = f.recover();
        f.held.disconnected(false); // GoOffline during reconnect or after success
        f.held.recovered(); // merely GoOnline
        assert!(f.held.reconnect_generation().is_none() && !f.retry(key, g1));
        let g2 = f.recover();
        assert!(f.retry(key, g2));
    }

    #[test]
    fn gated_held_command_cannot_enqueue_or_pump() {
        let mut f = Fixture::new();
        let (g, key) = f.late();
        f.link = Link::Offline;
        assert!(!f.retry(key, g));
        f.link = Link::Online;
        f.fresh = false;
        assert!(!f.retry(key, g));
        f.fresh = true;
        f.held.catalog_ready = false;
        assert!(!f.retry(key, g));
        f.held.catalog_ready = true;
        let app = f.apps.remove(&17).unwrap();
        assert!(!f.retry(key, g));
        f.apps.insert(17, app);
        f.enabled = false;
        assert!(!f.retry(key, g));
        f.enabled = true;
        f.active = true;
        assert!(!f.retry(key, g));
        f.active = false;
        f.pending.push_back(f.req.clone());
        assert!(!f.retry(key, g) && f.pending.len() == 1);
        f.pending.clear();
        f.storage.lock().unwrap().moving.insert(17, Default::default());
        assert!(!f.retry(key, g));
        f.storage.lock().unwrap().moving.clear();
        f.apps.get_mut(&17).unwrap().branches[0].build_id += 1;
        assert!(!f.retry(key, g));
        assert!(matches!(f.held.rows[0].reason, Reason::ReleaseChanged));
        assert!(f.held.rows[0].reconnect_ticket().is_none() && f.pending.is_empty() && f.pumps == 0);
    }

    #[test]
    fn replaced_directory_and_persist_failure_never_pump() {
        let mut changed = Fixture::new();
        let (g, key) = changed.late();
        std::fs::create_dir(changed.req.library.join("steamapps/common/Fixture")).unwrap();
        assert!(!changed.retry(key, g));
        assert!(matches!(changed.held.rows[0].reason, Reason::Storage(_)));
        assert!(changed.pending.is_empty() && changed.pumps == 0);
        let mut f = Fixture::new();
        let (g, key) = f.late();
        std::fs::write(&f.path, b"not a directory").unwrap();
        f.path = f.path.join("impossible.json");
        assert!(!f.retry(key, g));
        assert!(f.pending.is_empty() && f.pumps == 0 && f.held.rows[0].commit_failed);
        assert!(f.held.rows[0].reconnect_ticket().is_none() && !f.retry(key, g));
    }

    #[test]
    fn pause_cancel_and_manual_review_keep_distinct_authority() {
        for cancel in [false, true] {
            let mut f = Fixture::new();
            let worker = f.dispatch();
            let g = f.recover();
            if cancel { f.held.dismiss(&f.req); } else { f.held.manual_control(17, true); }
            f.fail();
            assert!(f.held.rows[0].reconnect_ticket_for_job(worker).is_none());
            let manual = f.held.rows[0].ticket;
            assert!(!f.retry(manual, g) && f.pending.is_empty() && f.pumps == 0);
        }
        let mut f = Fixture::new();
        let (g, key) = f.late();
        f.enabled = false; // user confirmation remains independent of automatic policy
        let visit = f.held.visit();
        let manual = f.held.rows[0].ticket;
        assert!(!f.submit(manual, visit, Action::Confirm)); // no Step::Review
        assert!(!f.submit(manual, visit, Action::Review));
        assert!(matches!(f.held.rows[0].step(visit), Step::Review(_)));
        assert!(!f.retry(key, g));
        let reviewed = f.held.rows[0].ticket;
        assert!(f.submit(reviewed, visit, Action::Confirm));
        assert!(f.manual.contains(&17)); // only after the confirmed request was persisted
        assert_eq!((f.pumps, f.pending.len()), (1, 1));
    }

    #[test]
    fn w110_cold_pics_manual_confirm_enqueues_saved_row_while_reconnect_skip_and_release_changed_stay_held() {
        // Cold PICS (!fresh, !catalog_ready): explicit Review -> Confirm on Reason::Saved
        // physically verifies storage, persists, enqueues into manual_requests with no
        // minted pending_retry, and lets dispatch_manual_current enforce release match.
        let mut f = Fixture::new();
        f.held.pin(&mut f.req, f.apps.get(&17));
        f.fresh = false;
        f.held.catalog_ready = false;
        f.held.hold(f.req.clone(), Reason::Saved);
        let visit = f.held.visit();
        let initial = f.held.rows[0].ticket;
        assert!(!f.submit(initial, visit, Action::Review));
        assert!(matches!(f.held.rows[0].step(visit), Step::Review(_)));
        let reviewed = f.held.rows[0].ticket;
        assert!(f.submit(reviewed, visit, Action::Confirm));
        assert!(f.manual.contains(&17));
        assert_eq!((f.pumps, f.pending.len()), (1, 1));
        let queued = f.pending.front().unwrap();
        let target = queued.target.as_ref().unwrap();
        assert!(target.retry.is_none() && target.pending_retry.is_none());
        let mut req_for_dispatch = f.pending.pop_front().unwrap();
        assert!(f.held.dispatch_manual_current(&mut req_for_dispatch, &f.apps[&17]));

        // Reconnect (network == true) STILL fails closed when !fresh.
        let mut net = Fixture::new();
        let (g, key) = net.late();
        net.fresh = false;
        net.held.catalog_ready = false;
        assert!(!net.retry(key, g));
        assert!(net.pending.is_empty() && net.manual.is_empty() && net.pumps == 0);

        // Dismissed/skipped app STILL fails closed on !fresh Review.
        let mut skipped = Fixture::new();
        skipped.held.dismiss(&skipped.req);
        skipped.fresh = false;
        skipped.held.catalog_ready = false;
        skipped.held.hold(skipped.req.clone(), Reason::Saved);
        let visit = skipped.held.visit();
        let ticket = skipped.held.rows[0].ticket;
        assert!(!skipped.submit(ticket, visit, Action::Review));
        assert!(matches!(skipped.held.rows[0].step(visit), Step::Idle));
        assert!(matches!(skipped.held.rows[0].reason, Reason::NotReady));

        // Reason::ReleaseChanged STILL fails closed on !fresh Review.
        let mut changed = Fixture::new();
        changed.fresh = false;
        changed.held.catalog_ready = false;
        changed.held.hold(changed.req.clone(), Reason::ReleaseChanged);
        let visit = changed.held.visit();
        let ticket = changed.held.rows[0].ticket;
        assert!(!changed.submit(ticket, visit, Action::Review));
        assert!(matches!(changed.held.rows[0].step(visit), Step::Idle));
        assert!(matches!(changed.held.rows[0].reason, Reason::NotReady));
    }
}

// Untagged queue actions can wait behind a saved login. A command issued
// by the preceding session must not operate on the new user's queue.
#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
fn download_action(command: &Command) -> bool {
    matches!(command, Command::Install(_) | Command::AutoInstall(_)
        | Command::SubmitLanguage(_) | Command::SubmitFrozenDlc(_) | Command::CancelFrozenDlc { .. }
        | Command::PauseDownload { .. } | Command::ResumeDownload { .. } | Command::ManualDownloadScoped(_)
        | Command::CancelDownload { .. } | Command::CancelReviewedDownload { .. } | Command::ReorderDownloads(_)
        | Command::ReorderDownloadsChecked(_)
        | Command::CancelMove { .. } | Command::CancelMoveScoped { .. } | Command::CancelVerify { .. }
        | Command::VerifyGameScoped { .. } | Command::CancelVerifyScoped { .. }
        | Command::RetryQueueSave | Command::MoveGame { .. } | Command::VerifyGame { .. }
        | Command::BackupGame { .. } | Command::CancelBackup { .. }
        | Command::RestoreGame { .. } | Command::CancelRestore)
}

/// Bind precisely this worker, never look up the current ticket when its
/// asynchronous reply arrives. Unrelated inventory observations stay distinct.
fn workshop_mutation_sink(ticket: crate::WorkshopMutationTicket, output: &Sink) -> Sink {
    let output = output.clone();
    std::sync::Arc::new(move |event| match event {
        Event::WorkshopSubscribed { file_id, result } if ticket.subscribe && ticket.file_id == file_id =>
            output(Event::WorkshopMutationResult { ticket, result }),
        Event::WorkshopUnsubscribed { file_id, result } if !ticket.subscribe && ticket.file_id == file_id =>
            output(Event::WorkshopMutationResult { ticket, result }),
        Event::WorkshopSubscribed { .. } | Event::WorkshopUnsubscribed { .. } => {}
        other => output(other),
    })
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
fn workshop_change(command: &Command) -> bool {
    matches!(command, Command::WorkshopVote(_) | Command::WorkshopFavorite(_) | Command::WorkshopMutation(_) | Command::WorkshopSubscribe { .. } | Command::UnsubscribeWorkshop { .. }
        | Command::UnsubscribeWorkshopAndDeleteLocal { .. } | Command::SyncWorkshop { .. })
}

#[cfg(test)]
#[test]
fn w40_workshop_mutation_correlates_worker_reply_not_latest_attempt() {
    use crate::WorkshopMutationTicket as Ticket;
    let make = || Ticket::new(11, 42, 7, true).unwrap();
    let (old, retry) = (make(), make());
    assert_ne!(old, retry);
    assert!(!old.may_dispatch(12, true));
    assert!(!old.may_dispatch(11, false));
    assert!(Ticket::new(0, 42, 7, true).is_none());
    let (tx, rx) = std::sync::mpsc::channel();
    let out: Sink = std::sync::Arc::new(move |e| tx.send(e).unwrap());
    let worker = workshop_mutation_sink(old, &out);
    worker(Event::WorkshopUnsubscribed { file_id: 7, result: Ok(()) });
    worker(Event::WorkshopSubscribed { file_id: 8, result: Ok(()) });
    assert!(rx.try_recv().is_err());
    worker(Event::WorkshopSubscribed { file_id: 7, result: Err("unconfirmed".into()) });
    assert!(matches!(rx.try_recv(), Ok(Event::WorkshopMutationResult {ticket, result:Err(_ )}) if ticket == old && ticket != retry));
    worker(Event::WorkshopSync { app_id: 42, result: Err("inventory offline".into()) });
    assert!(matches!(rx.try_recv(), Ok(Event::WorkshopSync {app_id:42,result:Err(_)})));
}

#[cfg(all(test, target_os = "linux", target_arch = "aarch64"))]
#[test]
fn workshop_commands_and_replies_are_bound_to_the_connection() {
    let inbox = CloudInbox::default();
    for command in [
        Command::WorkshopMutation(crate::WorkshopMutationTicket::new(77, 42, 7, true).unwrap()),
        Command::WorkshopSubscribe { app_id: 42, file_id: 7 },
        Command::UnsubscribeWorkshop { app_id: 42, file_id: 7 },
        Command::UnsubscribeWorkshopAndDeleteLocal { owner: 77, app_id: 42, file_id: 7 },
        Command::SyncWorkshop { app_id: 42 },
    ] {
        let old = Queued::new(command, &inbox);
        assert!(workshop_change(&old.command) && old.issued > 0 && old.issued < crate::download::held::ticket());
    }
    let (tx, rx) = std::sync::mpsc::channel();
    let out: Sink = std::sync::Arc::new(move |event| { tx.send(event).unwrap(); });
    let before = login_events::LoginEvents::new(&out);
    let worker = before.events.clone();
    drop(before);
    let after = login_events::LoginEvents::new(&out);
    assert!(!std::sync::Arc::ptr_eq(&worker, &after.events));
    worker(Event::WorkshopSubscribed { file_id: 7, result: Ok(()) });
    worker(Event::WorkshopUnsubscribed { file_id: 7, result: Ok(()) });
    worker(Event::WorkshopSync { app_id: 42, result: Err("old".into()) });
    (after.events)(Event::WorkshopSubscribed { file_id: 8, result: Ok(()) });
    assert!(matches!(rx.try_recv(), Ok(Event::WorkshopSubscribed { file_id: 8, .. })));
    assert!(rx.try_recv().is_err());
}

#[cfg(all(test, target_os = "linux", target_arch = "aarch64"))]
#[test]
fn download_commands_are_bound_to_their_original_login() {
    let inbox = CloudInbox::default();
    let old = Queued::new(Command::CancelDownload { app_id: 17 }, &inbox);
    let start = crate::download::held::ticket();
    let current = Queued::new(Command::CancelDownload { app_id: 17 }, &inbox);
    let reviewed = Queued::new(Command::CancelReviewedDownload {
        owner: 42, app_id: 17, expected: crate::download::held::CancelTarget::Queued { revision: 7 }, online: true,
    }, &inbox);
    assert!(download_action(&reviewed.command) && reviewed.issued > start);
    assert!(download_action(&old.command) && old.issued < start);
    assert!(download_action(&current.command) && current.issued > start);
    assert!(!download_action(&Command::SetAutoDownloads(true)));
}

#[cfg(all(test, target_os = "linux", target_arch = "aarch64"))]
#[test]
fn family_commands_are_stamped_before_the_connection_changes() {
    let inbox = CloudInbox::default();
    let preference = || Queued::new(Command::SetPreferredLender {
        request_id: 1, family_id: 7, app_id: 620, lender: 30,
    }, &inbox);
    let before = preference();
    let old = Queued::new(Command::JoinFamily { family_id: 7, language: String::new() }, &inbox);
    let reconnect = crate::download::held::ticket();
    let new = Queued::new(Command::LoadFamily { language: String::new() }, &inbox);
    assert!(family_request(&old.command) && old.issued < reconnect);
    assert!(family_request(&new.command) && new.issued > reconnect);
    let after = preference();
    assert!(family_request(&before.command) && before.issued > 0 && before.issued < reconnect);
    assert!(family_request(&after.command) && after.issued > reconnect);
}

// Both job creation and command admission use held::ticket(). A command
// queued before a replacement job must not reach that job, even for the
// same AppId and account. This check does not invent sleep ownership from
// an untyped UI command; issuance order is only a rejection criterion.
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn controls_current_worker(issued: u64, app: AppId, worker: Option<(AppId, u64)>) -> bool {
    worker.is_some_and(|(active, job)| active == app && job != 0 && issued > job)
}

#[cfg(test)]
#[test]
fn pause_or_wake_queued_before_a_same_app_replacement_is_stale() {
    assert!(controls_current_worker(22, 17, Some((17, 21))));
    for worker in [None, Some((18, 21)), Some((17, 0)), Some((17, 22)), Some((17, 23))] {
        assert!(!controls_current_worker(22, 17, worker));
    }
}

// Attribute a busy denial only after every ordinary admission guard and
// current-copy validation. A stale or invalid ticket cannot inherit a real
// busy signal that happens to be present for another valid request.
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SelectedCopyDecision { Rejected, OtherDeviceBusy, Admit }

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn selected_copy_admission(fresh: bool, expired: bool, owner_matches: bool, online: bool,
    current_copy_and_args: impl FnOnce() -> bool,
    other_device_busy: impl FnOnce() -> bool,
) -> SelectedCopyDecision {
    if !fresh || expired || !owner_matches || !online || !current_copy_and_args() {
        SelectedCopyDecision::Rejected
    } else if other_device_busy() {
        SelectedCopyDecision::OtherDeviceBusy
    } else {
        SelectedCopyDecision::Admit
    }
}

// Workshop item requests may start only on the exact authenticated transport.
fn workshop_item_actor_current(link: Link, owner: SteamId, epoch: u64, asked_owner: SteamId, asked_epoch: u64) -> bool {
    link == Link::Online && owner != 0 && epoch != 0 && owner == asked_owner && epoch == asked_epoch
}

#[test]
fn w33_workshop_item_actor_rejects_old_or_wrong_transport() {
    assert!(workshop_item_actor_current(Link::Online, 7, 9, 7, 9));
    for (link, owner, epoch, asked_owner, asked_epoch) in [
        (Link::Offline, 7, 9, 7, 9),
        (Link::Reconnecting { attempt: 1, retry_in: 0 }, 7, 9, 7, 9),
        (Link::Online, 7, 9, 8, 9), (Link::Online, 7, 10, 7, 9),
        (Link::Online, 0, 9, 0, 9), (Link::Online, 7, 0, 7, 0),
    ] { assert!(!workshop_item_actor_current(link, owner, epoch, asked_owner, asked_epoch)); }
}

pub(super) const OTHER_DEVICE_PLAYING_REASON: &str =
    "This Steam account is playing on another device.";

// Read only the real same-account CM 9600 observation, at admission time.
// An absent, false, stale, future, or offline sample is not a busy reason.
pub(super) fn other_device_blocks_play_at(link: Link, observation: Option<(bool, std::time::Instant)>,
    now: std::time::Instant) -> bool {
    link == Link::Online && observation.is_some_and(|(blocked, at)| blocked
        && now.checked_duration_since(at).is_some_and(|age| age <= Duration::from_secs(60)))
}

#[derive(Debug, PartialEq, Eq)]
struct OtherDeviceLaunchDenied;

// Both queued external routes sample their exact connection immediately before
// invoking the route. An earlier handoff choice is not a device-busy waiver.
fn run_queued_external_launch<T>(
    evidence: Option<&crate::family::FamilyLaunchSnapshot>,
    scope: crate::LaunchScope,
    sink: &Sink,
    route: impl FnOnce() -> Result<T, String>,
) -> Result<Option<T>, OtherDeviceLaunchDenied> {
    if let Some(reason) = evidence.and_then(|snapshot|
        snapshot.worker_block_reason(scope.owner, scope.login_epoch, scope.app_id))
    {
        if reason == OTHER_DEVICE_PLAYING_REASON {
            return Err(OtherDeviceLaunchDenied);
        }
        sink(Event::Error(reason.into()));
        return Ok(None);
    }
    match route() {
        Ok(result) => Ok(Some(result)),
        Err(error) => {
            sink(Event::Error(error));
            Ok(None)
        }
    }
}

#[test]
fn w34_queued_external_launch_rechecks_late_device_busy() {
    // The two production route workers both enter the helper below. Synthetic
    // route bodies are never allowed to reach an external client.
    for app_id in [41, 42] {
        let snapshot = crate::family::FamilyLaunchSnapshot::connected(7, 11);
        let scope = crate::LaunchScope { owner: 7, login_epoch: 11, app_id,
            turn: 3, phase: crate::LaunchPhase::Spawn };
        assert_eq!(snapshot.worker_block_reason(7, 11, app_id), None);

        let (queued, worker_queued) = std::sync::mpsc::sync_channel(0);
        let (resume, worker_resume) = std::sync::mpsc::sync_channel(0);
        let sink: Sink = std::sync::Arc::new(|_| panic!("only the actor emits the scoped denial"));
        let worker_snapshot = snapshot.clone();
        let worker = std::thread::spawn(move || {
            queued.send(()).unwrap();
            worker_resume.recv().unwrap();
            run_queued_external_launch::<()>(Some(&worker_snapshot), scope, &sink,
                || panic!("late authoritative busy must not invoke an external route"))
        });
        worker_queued.recv().unwrap();
        snapshot.observe_other_device(&Event::OtherDevicePlaying {
            owner: 7, epoch: 11, blocked: Some(true), app_id: Some(99),
        });
        resume.send(()).unwrap();
        assert_eq!(worker.join().unwrap(), Err(OtherDeviceLaunchDenied));
    }
}

#[test]
fn w34_queued_external_launch_rejects_retired_scope_without_guessing_busy() {
    let snapshot = crate::family::FamilyLaunchSnapshot::connected(7, 11);
    let scope = crate::LaunchScope { owner: 7, login_epoch: 11, app_id: 41,
        turn: 3, phase: crate::LaunchPhase::Spawn };
    let clean: Sink = std::sync::Arc::new(|_| panic!("no positive busy evidence"));
    for (owner, epoch, blocked) in [(8, 11, Some(true)), (7, 10, Some(true)),
        (7, 11, Some(false)), (7, 11, None)]
    {
        snapshot.observe_other_device(&Event::OtherDevicePlaying { owner, epoch, blocked, app_id: None });
        assert_eq!(run_queued_external_launch(Some(&snapshot), scope, &clean, || Ok(1)), Ok(Some(1)));
    }
    snapshot.retire();
    snapshot.observe_other_device(&Event::OtherDevicePlaying {
        owner: 7, epoch: 11, blocked: Some(true), app_id: Some(99),
    });
    let retired: Sink = std::sync::Arc::new(|event| {
        assert!(matches!(event, Event::Error(reason) if reason == "Game is unavailable"));
    });
    assert_eq!(run_queued_external_launch::<()>(Some(&snapshot), scope, &retired,
        || panic!("a retired online worker must not invoke its route")), Ok(None));
    // A worker admitted on the existing offline path has no online snapshot.
    assert_eq!(run_queued_external_launch(None, scope, &clean, || Ok(1)), Ok(Some(1)));
}

#[test]
fn w27_selected_copy_busy_is_only_last_valid_admission_gate() {
    use SelectedCopyDecision::*;
    for (fresh, expired, owner, online) in [
        (false,false,true,true), (true,true,true,true),
        (true,false,false,true), (true,false,true,false),
    ] {
        assert_eq!(selected_copy_admission(fresh,expired,owner,online,
            || panic!("invalid ticket must not probe current copy"),
            || panic!("invalid ticket must not claim busy")),Rejected);
    }
    assert_eq!(selected_copy_admission(true,false,true,true,||false,
        || panic!("copy or args invalid; no busy reason")),Rejected);
    assert_eq!(selected_copy_admission(true,false,true,true,||true,||true),OtherDeviceBusy);
    assert_eq!(selected_copy_admission(true,false,true,true,||true,||false),Admit);
    let now=std::time::Instant::now();
    assert!(other_device_blocks_play_at(Link::Online,Some((true,now)),now));
    assert!(other_device_blocks_play_at(Link::Online,Some((true,now-Duration::from_secs(60))),now));
    for sample in [None,Some((false,now)),Some((true,now-Duration::from_secs(61))),
        Some((true,now+Duration::from_secs(1)))] {
        assert!(!other_device_blocks_play_at(Link::Online,sample,now));
    }
    assert!(!other_device_blocks_play_at(Link::Offline,Some((true,now)),now));
    assert!(!other_device_blocks_play_at(Link::Reconnecting {attempt:1,retry_in:0},Some((true,now)),now));
}

// A dropped admission (including any existing busy/cloud guard above Play)
// must not confirm a failure card or silently dispatch another copy.
#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
struct CopyAdmission {
    ticket: crate::LaunchCopyTicket,
    sink: Sink,
    accepted: bool,
    fresh: bool,
    other_device_busy: bool,
}
#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
impl Drop for CopyAdmission {
    fn drop(&mut self) {
        if !self.accepted {
            (self.sink)(Event::LaunchCopyReceipt(crate::LaunchCopyReceipt {
                ticket: self.ticket.clone(),
                status: if self.other_device_busy { crate::LaunchCopyStatus::RejectedOtherDeviceBusy }
                    else { crate::LaunchCopyStatus::Rejected },
            }));
        }
    }
}

#[cfg(all(test, target_os = "linux", target_arch = "aarch64"))]
#[test]
fn w27_copy_admission_drop_emits_one_exact_rejection_and_never_begins() {
    use std::sync::{Arc,mpsc};
    use crate::LaunchCopyStatus;
    let (tx,rx)=mpsc::channel();
    let sink: Sink=Arc::new(move |event| {let _=tx.send(event);});
    let original=crate::launch_copy_tests::fixture(1,19);
    drop(CopyAdmission {ticket:original.clone(),sink:sink.clone(),
        accepted:false,fresh:true,other_device_busy:true});
    let Ok(Event::LaunchCopyReceipt(receipt))=rx.try_recv() else {panic!("expected one exact refusal")};
    assert!(receipt.ticket.same_attempt(&original));
    assert!(matches!(receipt.status,LaunchCopyStatus::RejectedOtherDeviceBusy));
    assert!(rx.try_recv().is_err());
    let retry=crate::launch_copy_tests::fixture(2,19);
    drop(CopyAdmission {ticket:retry.clone(),sink:sink.clone(),
        accepted:false,fresh:true,other_device_busy:false});
    let Ok(Event::LaunchCopyReceipt(receipt))=rx.try_recv() else {panic!("expected new generic refusal")};
    assert!(receipt.ticket.same_attempt(&retry));
    assert!(!receipt.ticket.same_attempt(&original));
    assert!(matches!(receipt.status,LaunchCopyStatus::Rejected));
    assert!(rx.try_recv().is_err());
    drop(CopyAdmission {ticket:retry,sink,accepted:true,fresh:true,other_device_busy:false});
    assert!(rx.try_recv().is_err());
}

// Stamp before enqueueing. A StopGame already waiting in the channel
// must not apply to a later launch of the same AppId.
pub(super) struct Queued {
    transaction_review: Option<ReviewRequest>,
    command: Command,
    // None means the original public manual command. Never infer Sleep from it.
    sleep: Option<crate::SleepGrant>,
    pub(super) auto_connect: bool,
    cloud_revision: u64,
    pub(super) chat: Option<crate::chat_delivery::Attempt>,
    social_order: Option<u64>,
    community_order: Option<u64>,
    voice_order: Option<u64>,
    pub(super) voice_leave: Option<crate::voice::LeaveDelivery>,
    pub(super) voice_join: Option<crate::voice::RoomJoinDelivery>,
    legacy_link: Option<LegacyLinkStamp>,
    pub(super) cloud_review: Option<std::sync::Arc<()>>,
    #[cfg(target_os = "linux")]
    issued: u64,
    #[cfg(target_os = "linux")]
    friend_join: Option<(SteamId, SteamId)>,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct LegacyLinkStamp { origin: crate::LegacyLinkOrigin, issued: u64 }

fn legacy_link_order() -> u64 {
    static ORDER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    ORDER.fetch_update(std::sync::atomic::Ordering::Relaxed, std::sync::atomic::Ordering::Relaxed,
        |old| old.checked_add(1)).unwrap_or(u64::MAX)
}

fn admits_legacy_link(stamp: Option<LegacyLinkStamp>, owner: SteamId, transport: u64,
    link: Link, floor: u64) -> bool
{
    use crate::{LegacyLinkKind, LegacyLinkOrigin};
    owner != 0 && transport != 0 && stamp.is_some_and(|stamp|
        stamp.issued > floor && stamp.issued != u64::MAX
            && stamp.origin == (LegacyLinkOrigin { owner, transport, kind: LegacyLinkKind::of(link) }))
}

#[test]
fn w39_legacy_mode_queue_never_rebinds_across_login_or_transport() {
    use crate::{LegacyLinkKind, LegacyLinkOrigin};
    let base = legacy_link_order();
    let original = LegacyLinkOrigin { owner: 7, transport: 11, kind: LegacyLinkKind::Reconnecting };
    let inbox = CloudInbox::default();
    let mut offline = Queued::new(Command::GoOffline, &inbox);
    offline.stamp_legacy_link(Some(original));
    let queued = offline.legacy_link;
    let link = Link::Reconnecting { attempt: 1, retry_in: 3 };
    assert!(admits_legacy_link(queued, 7, 11, link, base));
    assert!(admits_legacy_link(queued, 7, 11, Link::Reconnecting { attempt: 2, retry_in: 0 }, base));
    assert!(!admits_legacy_link(queued, 8, 11, link, base));
    assert!(!admits_legacy_link(queued, 7, 12, link, base)); // same username relogin
    assert!(!admits_legacy_link(queued, 7, 11, Link::Online, base));
    assert!(!admits_legacy_link(None, 7, 11, link, base));
    let transport_floor = legacy_link_order();
    assert!(!admits_legacy_link(queued, 7, 11, link, transport_floor)); // ABA reconnect
    let mut online = Queued::new(Command::GoOnline, &inbox);
    online.stamp_legacy_link(Some(LegacyLinkOrigin { transport: 12,
        kind: LegacyLinkKind::Offline, ..original }));
    assert!(admits_legacy_link(online.legacy_link, 7, 12, Link::Offline, transport_floor));
    assert!(!admits_legacy_link(online.legacy_link, 7, 12, Link::Online, transport_floor));
}

// Requests for public profiles and private community writes must not acquire
// the viewer/session of a subsequent login while waiting in the command queue.
#[derive(Clone, Copy, PartialEq, Eq)]
enum CommunityTarget { Viewer, Profile(SteamId), Room(model::GroupChatId, model::ChatRoomId) }

fn community_target(command: &Command) -> Option<CommunityTarget> {
    match command {
        Command::LoadProfile { steam_id } | Command::LoadProfilePage { steam_id, .. }
        | Command::LoadAliases { steam_id } | Command::LoadComments { steam_id, .. }
        | Command::PostComment { steam_id, .. } | Command::DeleteComment { steam_id, .. }
        | Command::BlockFriend { steam_id, .. } | Command::SetNickname { steam_id, .. } =>
            Some(CommunityTarget::Profile(*steam_id)),
        Command::LoadGroupHistory { group_id, chat_id, .. } =>
            Some(CommunityTarget::Room(*group_id, *chat_id)),
        Command::ClearAliases | Command::ResolveProfileUrl { .. }
        | Command::LoadFriendsGameplayInfo { .. } | Command::LoadAppUserNews { .. }
        | Command::PostStatusToFriends { .. } | Command::PostStatusScoped(_)
        | Command::ResolveGroupInvite { .. } | Command::JoinChatGroup { .. } | Command::GroupScoped(_) => Some(CommunityTarget::Viewer),
        _ => None,
    }
}

// Every scoped write is owned by this signed-in actor's exact transport.
// At most one live submission, no resend, no new login inheriting the old
// request. StatusPostControl independently handles UI-draft revocation.
#[derive(Default)]
struct StatusPostWindow {
    active: Option<crate::StatusPostControl>,
    last_attempt: u64,
}

impl StatusPostWindow {
    fn retire(&mut self) {
        if let Some(active) = self.active.take() { active.revoke(); }
    }

    fn admit(&mut self, request: &crate::StatusPostRequest, owner: SteamId, launch_epoch: u64, live: bool) -> bool {
        let ticket = &request.ticket;
        if self.active.as_ref().is_some_and(|active| active.same(&request.control)) {
            // The same cloned command cannot reject its own live receipt or send again.
            return false;
        }
        if !live || owner == 0 || ticket.owner != owner || launch_epoch == 0
            || ticket.launch_epoch != launch_epoch || ticket.app_id == Some(0)
            || ticket.attempt == 0 || ticket.attempt <= self.last_attempt {
            request.control.revoke();
            return false;
        }
        self.last_attempt = ticket.attempt;
        if self.active.as_ref().is_some_and(|active| active.remaining().is_zero()) {
            self.retire();
        }
        if self.active.as_ref().is_some_and(crate::StatusPostControl::pending) {
            request.control.reject("Another status submission is pending. Wait for its receipt.");
            return false;
        }
        let text = request.status_text.trim();
        if text.is_empty() || text.chars().count() > 1000 {
            request.control.reject("Status is empty or too long.");
            return false;
        }
        if !request.control.begin() {
            request.control.reject("The status request is no longer available.");
            return false;
        }
        self.active = Some(request.control.clone());
        true
    }

    fn submit(&mut self, request: crate::StatusPostRequest, st: &Online) {
        if !self.admit(&request, st.me, st.launch_epoch, st.live_social()) { return; }
        let conn = st.conn.clone();
        let refresh = st.refresh_token.clone();
        let web = st.web.clone();
        tokio::spawn(async move {
            use crate::feed::StatusPostReceipt as R;
            let crate::StatusPostRequest { ticket, status_text, control } = request;
            let owner = ticket.owner;
            let authority = || control.live() && conn.steam_id() == owner
                && conn.is_logged_on() && !conn.is_closed();
            let receipt = tokio::time::timeout(control.remaining(), async {
                if !authority() { return R::session_changed(); }
                match ticket.app_id {
                    Some(app) => crate::detail_social::post_status_receipt_with(
                        &conn, owner, app, &status_text, &refresh, &web, &authority).await,
                    None => {
                        // Home has no game. Acquire Web for the SAME current
                        // authenticated owner, never reuse another profile or app id.
                        match crate::market::web(&conn, owner, &refresh, &web).await {
                            Ok(session) if authority() && session.me == owner =>
                                crate::feed::post_status_receipt_with(&session, owner, &status_text, 0, &authority).await,
                            _ => R::session_changed(),
                        }
                    }
                }
            }).await.unwrap_or_else(|_| R::unknown());
            // No legacy broadcast: the caller owns this exact receipt and may
            // refresh its own news/feed only on Confirmed.
            control.finish(if authority() { receipt } else { R::unknown() });
        });
    }
}

impl Drop for StatusPostWindow {
    fn drop(&mut self) { self.retire(); }
}

#[cfg(test)]
mod scoped_status_window_tests {
    use super::*;
    use crate::{StatusPostTicket, StatusPostRequest, feed::StatusPostReceipt as R};

    fn request(owner: SteamId, epoch: u64, app: Option<AppId>, attempt: u64)
        -> (StatusPostRequest, crate::StatusPostPending) {
        StatusPostRequest::new(StatusPostTicket { owner, launch_epoch: epoch,
            app_id: app, language: "english".into(), attempt }, "synthetic".into(), || {})
    }

    #[test]
    fn w31_actor_rejects_old_owner_epoch_and_parallel_or_replayed_status() {
        let mut gate = StatusPostWindow::default();
        let (old, mut old_reply) = request(6, 13, Some(42), 99);
        assert!(!gate.admit(&old, 7, 13, true));
        assert!(matches!(old_reply.try_recv().unwrap().receipt, R::Rejected { .. }));
        let (old_epoch, mut old_epoch_reply) = request(7, 12, None, 99);
        assert!(!gate.admit(&old_epoch, 7, 13, true));
        assert!(matches!(old_epoch_reply.try_recv().unwrap().receipt, R::Rejected { .. }));

        let (home, mut home_reply) = request(7, 13, None, 1);
        assert!(gate.admit(&home, 7, 13, true));
        assert!(!gate.admit(&home.clone(), 7, 13, true));
        assert!(home_reply.try_recv().is_none());
        let (game, mut game_reply) = request(7, 13, Some(42), 2);
        assert!(!gate.admit(&game, 7, 13, true));
        assert!(matches!(game_reply.try_recv().unwrap().receipt, R::Rejected { .. }));
        home.control.finish(R::Confirmed);
        assert_eq!(home_reply.try_recv().unwrap().ticket.app_id, None);
        let (duplicate, mut duplicate_reply) = request(7, 13, Some(42), 2);
        assert!(!gate.admit(&duplicate, 7, 13, true));
        assert!(matches!(duplicate_reply.try_recv().unwrap().receipt, R::Rejected { .. }));

        let (new_game, mut new_reply) = request(7, 13, Some(42), 3);
        assert!(gate.admit(&new_game, 7, 13, true));
        gate.retire();
        assert_eq!(new_reply.try_recv().unwrap().ticket.app_id, Some(42));
        assert!(!new_game.control.live()); // fake late delivery cannot revive
        new_game.control.finish(R::Confirmed);
        assert!(new_reply.try_recv().is_none());
        let (offline, mut offline_reply) = request(7, 14, None, 4);
        assert!(!gate.admit(&offline, 7, 14, false));
        assert!(matches!(offline_reply.try_recv().unwrap().receipt, R::Rejected { .. }));
    }

    #[test]
    fn w31_invite_commands_get_a_transport_floor_without_reading_codes() {
        let join = Command::JoinChatGroup { group_id: None, chat_id: None, invite_code: Some("fixture".into()) };
        let resolve = Command::ResolveGroupInvite { invite: crate::GroupInviteRef::Link { code: "fixture".into() } };
        let old = community_order();
        let floor = community_order();
        let current = community_order();
        for cmd in [join, resolve] {
            let target = community_target(&cmd);
            assert!(matches!(target, Some(CommunityTarget::Viewer)));
            assert!(!current_community_request(old, floor, true, target));
            assert!(!current_community_request(current, floor, false, target));
            assert!(current_community_request(current, floor, true, target));
        }
    }
}

pub(crate) fn community_order() -> u64 {
    static ORDER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    ORDER.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
}

fn current_community_request(order: u64, floor: u64, live: bool, target: Option<CommunityTarget>) -> bool {
    live && order > floor && matches!(target,
        Some(CommunityTarget::Viewer | CommunityTarget::Profile(1..) | CommunityTarget::Room(1.., 1..)))
}

// MIT SteamInRust contributors (2026), integration adapted from
// SteamInRust-MIT-voice@0d2061090d99a61d97d78e4ccf6a89ab32a0ffc8.
// A command queued before auth or on an old CM must not be rebound to the
// next login, including a reconnect of exactly the same Steam account.
fn voice_order() -> u64 {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
}
fn voice_fresh(stamp: Option<u64>, floor: u64, owner: SteamId) -> bool {
    owner != 0 && stamp.is_some_and(|order| order > floor)
}

use model::voice::{VoiceCallScope, VoiceInviteTicket, VoiceOp, VoiceSessionScope};

fn voice_rejected(sink: &Sink, reason: &str) {
    sink(Event::VoiceRejected(reason.into()));
}

// Offline is an actual unavailable transport, never the upstream demo.
// Only a device listing is a safe account-independent request.
fn offline_voice(op: VoiceOp, sink: &Sink) {
    if matches!(op, VoiceOp::ListDevices) {
        crate::voice::offline(op, sink);
    } else {
        voice_rejected(sink, "Voice chat requires an active Steam connection.");
    }
}

fn voice_bare_allowed(op: &VoiceOp) -> bool {
    // Bare controls may stop transmission, never grant it, initiate a call,
    // accept a ring or silently apply a call-specific action to a new call.
    matches!(op, VoiceOp::ListDevices | VoiceOp::SetMuted(true) | VoiceOp::Leave)
}
fn voice_session_allowed(scope: VoiceSessionScope, owner: SteamId, op: &VoiceOp) -> bool {
    owner != 0 && scope.account == owner && scope.epoch != 0
        && match op {
            VoiceOp::ChangeSettings { ticket, .. } => ticket.session == scope
                && ticket.request != 0 && ticket.call.is_none_or(|call| call.session == scope),
            VoiceOp::Accept(ticket) | VoiceOp::Decline(ticket) => ticket.identifies(scope),
            VoiceOp::CallFriend(_) | VoiceOp::ListDevices => true,
            _ => false,
        }
}
fn voice_call_allowed(scope: VoiceCallScope, owner: SteamId, op: &VoiceOp) -> bool {
    owner != 0 && scope.session.account == owner && scope.session.epoch != 0
        && scope.generation != 0 && matches!(op, VoiceOp::SetMuted(true) | VoiceOp::GrantMicrophone { .. } | VoiceOp::SetDeaf(_) | VoiceOp::Leave)
}

// Every authenticated transport owns its actor and revocable sink. Never
// reuse old audio/media callbacks or an incoming caller across reconnection.
struct VoiceTransport {
    floor: u64,
    actor: Option<(login_events::LoginEvents, crate::voice::Voice, crate::chat_groups::ActiveGroups)>,
    friends_ready: bool,
    invitations: std::sync::Arc<std::sync::Mutex<Vec<VoiceInviteTicket>>>,
    rooms: crate::VoiceRooms,
    offline_events: Option<login_events::LoginEvents>,
    sink: Sink,
}

impl VoiceTransport {
    fn new(sink: &Sink, rooms: crate::VoiceRooms) -> Self {
        Self { floor: voice_order(), actor: None, friends_ready: false, invitations: Default::default(), rooms, offline_events: Some(login_events::LoginEvents::new(sink)), sink: sink.clone() }
    }

    fn retire(&mut self) {
        self.floor = voice_order();
        self.rooms.retire();
        self.friends_ready = false;
        self.invitations = Default::default(); // older actor closure cannot update its successor
        // Offline enumeration can also complete asynchronously; revoke it
        // before rebinding, just like the online actor's callbacks.
        self.offline_events = None;
        if let Some((events, actor, groups)) = self.actor.take() {
            // Cut old state before announcing the next login, or allowing any
            // late async device/RPC response to enqueue.
            drop(events);
            // V3 is contractually synchronous at the transmission gate:
            // invalidate the epoch, stop capture, purge pending encoded data,
            // then arrange async protocol shutdown. Drop alone is insufficient.
            actor.disconnected();
            groups.retire();
            drop(actor);
        }
        self.offline_events = Some(login_events::LoginEvents::new(&self.sink));
    }

    fn bind(&mut self, conn: Connection, me: SteamId, groups: crate::chat_groups::ActiveGroups, sink: &Sink) {
        self.retire();
        if me == 0 { groups.retire(); return; }
        let events = login_events::LoginEvents::new(sink);
        // A connection-specific read-only projection of the exact actor ticket;
        // queue authorization never reconstructs one from a friend ID. The
        // actor independently checks its own live pending map again.
        let projected = self.invitations.clone();
        let chat = events.chat.clone();
        let voice_sink: Sink = std::sync::Arc::new(move |event| {
            if let Event::Voice(model::voice::VoiceEvent::State(state)) = &event {
                *projected.lock().unwrap_or_else(|e| e.into_inner()) = state.incoming_tickets.clone();
            } else if matches!(&event, Event::VoiceSessionScope(None)) {
                projected.lock().unwrap_or_else(|e| e.into_inner()).clear();
            }
            chat(event);
        });
        let actor = crate::voice::Voice::spawn(voice_sink);
        let Some(scope) = actor.set_connection(conn, me) else { groups.retire(); return; };
        // Publish the same authenticated registry and actual actor epoch to UI.
        actor.set_groups(groups.clone());
        self.rooms.bind(scope, groups.clone());
        self.actor = Some((events, actor, groups));
    }

    fn current_invite(&self, scope: VoiceSessionScope, ticket: VoiceInviteTicket) -> bool {
        ticket.identifies(scope) && self.invitations.lock().unwrap_or_else(|e| e.into_inner()).contains(&ticket)
    }

    fn revoke_friend(&self, friend: SteamId) {
        self.invitations.lock().unwrap_or_else(|e| e.into_inner()).retain(|ticket| ticket.peer != friend);
        if let Some((_, actor, _)) = &self.actor {
            actor.revoke_friend(friend);
        }
    }

    fn route(&self, name: &str, packet: &Packet, may_ring: impl Fn(SteamId) -> bool) -> bool {
        self.actor.as_ref().is_some_and(|(_, actor, _)| actor.route(name, packet, may_ring))
    }

    fn dispatch(&self, command: Command, stamp: Option<u64>, owner: SteamId, live: bool,
        sink: &Sink, leave: Option<crate::voice::LeaveDelivery>,
        join: Option<crate::voice::RoomJoinDelivery>) {
        if !voice_fresh(stamp, self.floor, owner) {
            return; // Old commands cannot even report errors into the new account.
        }
        if matches!(&command, Command::VoiceSessionScoped(scope, VoiceOp::Accept(ticket) | VoiceOp::Decline(ticket))
            if !self.current_invite(*scope, *ticket)) { return; }
        // A tracked Leave has a private result channel. Do not broadcast
        // an unscoped rejection into a later call or account.
        if let Some(request) = leave {
            if let Command::VoiceScoped(scope, VoiceOp::Leave) = command
                && request.call == scope && voice_call_allowed(scope, owner, &VoiceOp::Leave)
                && let Some((_, actor, _)) = self.actor.as_ref().filter(|_| live)
            {
                actor.op_scoped_with_leave(scope, VoiceOp::Leave, Some(request));
            }
            return;
        }
        let Some((_, actor, groups)) = self.actor.as_ref().filter(|_| live) else {
            match command {
                Command::Voice(op) => {
                    if let Some(events) = &self.offline_events {
                        offline_voice(op, &events.chat);
                    }
                }
                _ => voice_rejected(sink, "The voice connection changed; try again."),
            }
            return;
        };
        match command {
            Command::VoiceRoomJoinScoped(ticket) => {
                if !self.rooms.matches(ticket)
                    || !groups.matches_voice_ticket(ticket.session, ticket)
                    || ticket.session.account != owner
                    || !actor.join_room_with_delivery(ticket, join) {
                    voice_rejected(sink, "The voice room membership changed; confirm again.");
                }
            }
            Command::Voice(op) if voice_bare_allowed(&op) => actor.op(op),
            // These two methods are the explicit V3 integration seam. The
            // actor must compare the captured scope with Machine's currently
            // bound session/call before dispatch, never attach a fresh scope.
            // V1 handle_call handles only explicit unmute and call callbacks;
            // other scoped controls must compare call_scope first, then use
            // handle_session in the same serialized turn. Device listing
            // needs the same session check before V3's enumeration.
            Command::VoiceSessionScoped(scope, op) if voice_session_allowed(scope, owner, &op) =>
                actor.op_session_scoped(scope, op),
            Command::VoiceScoped(scope, op) if voice_call_allowed(scope, owner, &op) =>
                actor.op_scoped(scope, op),
            _ => voice_rejected(sink, "Voice action needs confirmation for the current session or call."),
        }
    }
}

impl Drop for VoiceTransport {
    fn drop(&mut self) { self.retire(); }
}

#[cfg(test)]
#[test]
fn ui_w18_session_voice_projection_checks_original_invite_and_revoke() {
    let sink: Sink = std::sync::Arc::new(|_| {});
    let mut voice = VoiceTransport::new(&sink, Default::default());
    let session = VoiceSessionScope { account: 7, epoch: 3 };
    let a = VoiceInviteTicket { session, peer: 9, voice_chat: 44, generation: 1 };
    let b = VoiceInviteTicket { voice_chat: 45, generation: 2, ..a };
    *voice.invitations.lock().unwrap() = vec![a];
    assert!(voice.current_invite(session, a));
    *voice.invitations.lock().unwrap() = vec![b];
    assert!(!voice.current_invite(session, a));
    assert!(voice.current_invite(session, b));
    assert!(!voice.current_invite(VoiceSessionScope { epoch: 4, ..session }, b));
    voice.revoke_friend(9);
    assert!(!voice.current_invite(session, b));
    *voice.invitations.lock().unwrap() = vec![b];
    let old_projection = voice.invitations.clone();
    voice.retire();
    *old_projection.lock().unwrap() = vec![b];
    assert!(!voice.current_invite(session, b));
}

#[cfg(test)]
mod j1_voice_routing_tests {
    use super::*;
    use model::voice::CallTarget;

    #[test]
    fn w52_room_admission_predispatch_refuses_only_its_own_click() {
        use crate::voice::RoomJoinStatus;
        let (tx, mut rx) = mpsc::unbounded_channel();
        let client = crate::Client {
            tx: crate::ClientTx::Engine(tx, CloudInbox::default()),
            transfer_origin: Default::default(), legacy_link_origin: Default::default(),
            generations: Default::default(), voice_rooms: Default::default(), current_controller: Default::default(),
        };
        let session = VoiceSessionScope { account: 7, epoch: 2 };
        let groups = crate::chat_groups::ActiveGroups::default();
        groups.test_replace_voice_room(4, 5);
        client.voice_rooms.bind(session, groups.clone());
        let ticket = client.voice_room_ticket(session, 4, 5).unwrap();
        let diagnostics = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let n = diagnostics.clone();
        let sink: Sink = std::sync::Arc::new(move |event| {
            if matches!(event, Event::VoiceRejected(_)) { n.fetch_add(1, std::sync::atomic::Ordering::Relaxed); }
        });
        let mut voice = VoiceTransport::new(&sink, Default::default());
        let a = client.try_join_voice_room_tracked(ticket).unwrap();
        let b = client.try_join_voice_room_tracked(ticket).unwrap();
        assert!(a != b && b == b.clone());
        let original = rx.try_recv().unwrap();
        let retry = rx.try_recv().unwrap();
        voice.dispatch(retry.command, retry.voice_order, session.account, false, &sink, retry.voice_leave, retry.voice_join);
        assert_eq!(b.status_for(ticket), Some(RoomJoinStatus::Rejected(None)));
        assert_eq!(a.status_for(ticket), Some(RoomJoinStatus::Queued));
        assert_eq!(diagnostics.load(std::sync::atomic::Ordering::Relaxed), 1, "live-epoch global diagnostic preserved");
        voice.retire();
        voice.dispatch(original.command, original.voice_order, session.account, false, &sink, original.voice_leave, original.voice_join);
        assert_eq!(a.status_for(ticket), Some(RoomJoinStatus::Rejected(None)));
        assert_eq!(diagnostics.load(std::sync::atomic::Ordering::Relaxed), 1, "no stale global diagnostic");
        groups.test_replace_voice_room(4, 6);
        assert!(client.try_join_voice_room_tracked(ticket).is_none());
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn w52_leave_queue_and_session_refusals_are_private_and_scoped() {
        use crate::voice::LeaveStatus;
        let (tx, mut rx) = mpsc::unbounded_channel();
        let client = crate::Client {
            tx: crate::ClientTx::Engine(tx, CloudInbox::default()),
            transfer_origin: Default::default(), legacy_link_origin: Default::default(),
            generations: Default::default(), voice_rooms: Default::default(), current_controller: Default::default(),
        };
        let session = VoiceSessionScope { account: 7, epoch: 2 };
        let call = VoiceCallScope { session, generation: 3, target: CallTarget::Room { group: 4, room: 5 } };
        let sink: Sink = std::sync::Arc::new(|_| panic!("no unscoped leave diagnostics"));
        let mut voice = VoiceTransport::new(&sink, Default::default());
        assert!(client.try_leave_voice_call(VoiceCallScope { generation: 0, ..call }).is_none());
        for stale in [false, true] {
            let receipt = client.try_leave_voice_call(call).unwrap();
            let item = rx.try_recv().unwrap();
            assert!(matches!(&item.command, Command::VoiceScoped(scope, VoiceOp::Leave) if *scope == call));
            assert_eq!(receipt.status_for(call), Some(LeaveStatus::Queued));
            if stale { voice.retire(); }
            voice.dispatch(item.command, item.voice_order, session.account, false, &sink, item.voice_leave, item.voice_join);
            assert_eq!(receipt.status_for(call), Some(LeaveStatus::Rejected));
        }
        drop(rx);
        assert!(client.try_leave_voice_call(call).is_none());
    }

    #[test]
    fn ui_w08_j1_voice_queue_precedes_new_transport_and_cannot_replay() {
        let old = Queued::new(Command::Voice(VoiceOp::Leave), &CloudInbox::default());
        let floor = voice_order();
        assert!(!voice_fresh(old.voice_order, floor, 7));
        let new = Queued::new(Command::Voice(VoiceOp::ListDevices), &CloudInbox::default());
        assert!(voice_fresh(new.voice_order, floor, 7));
        assert!(!voice_fresh(new.voice_order, floor, 0));
        assert!(!voice_fresh(new.voice_order, voice_order(), 7));
        assert!(!voice_fresh(None, floor, 7));
    }

    #[test]
    fn ui_w08_j1_voice_explicit_scopes_never_promote_bare_unmute_or_call() {
        let session = VoiceSessionScope { account: 7, epoch: 1 };
        let call = VoiceCallScope { session, generation: 2, target: CallTarget::Friend(9) };
        assert!(!voice_bare_allowed(&VoiceOp::SetMuted(false)));
        assert!(!voice_bare_allowed(&VoiceOp::CallFriend(9)));
        let invite = VoiceInviteTicket { session: VoiceSessionScope { account: 7, epoch: 1 }, peer: 9, voice_chat: 55, generation: 1 };
        assert!(!voice_bare_allowed(&VoiceOp::Accept(invite)));
        assert!(!voice_bare_allowed(&VoiceOp::Decline(invite)));
        assert!(voice_session_allowed(invite.session, 7, &VoiceOp::Accept(invite)));
        assert!(!voice_session_allowed(VoiceSessionScope { epoch: 2, ..invite.session }, 7, &VoiceOp::Decline(invite)));
        assert!(!voice_bare_allowed(&VoiceOp::SetSettings(Default::default())));
        assert!(voice_bare_allowed(&VoiceOp::SetMuted(true)));
        assert!(voice_session_allowed(session, 7, &VoiceOp::CallFriend(9)));
        assert!(!voice_session_allowed(session, 8, &VoiceOp::CallFriend(9)));
        assert!(!voice_session_allowed(session, 7, &VoiceOp::SetMuted(false)));
        assert!(!voice_session_allowed(session, 7, &VoiceOp::SetSettings(Default::default())));
        assert!(voice_session_allowed(session, 7, &VoiceOp::ListDevices));
        let ticket = model::voice::VoiceSettingsTicket { session, call: Some(call), revision: 1, request: 2 };
        let change = model::voice::VoiceSettingsChange::Input(None);
        assert!(voice_session_allowed(session, 7, &VoiceOp::ChangeSettings { ticket, change: change.clone() }));
        assert!(!voice_session_allowed(VoiceSessionScope { epoch: 2, ..session }, 7, &VoiceOp::ChangeSettings { ticket, change }));
        assert!(!voice_call_allowed(call, 7, &VoiceOp::SetMuted(false)));
        assert!(voice_call_allowed(call, 7, &VoiceOp::GrantMicrophone { capture_revision: 1 }));
        assert!(!voice_call_allowed(call, 8, &VoiceOp::GrantMicrophone { capture_revision: 1 }));
        assert!(!voice_call_allowed(call, 8, &VoiceOp::SetMuted(false)));
        assert!(!voice_call_allowed(call, 7, &VoiceOp::CallFriend(9)));
        // Actor/Machine compares the actual current epoch, generation and target.
    }

    #[test]
    fn ui_w08_j1_voice_old_sink_retired_before_replacement() {
        let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let got = seen.clone();
        let sink: Sink = std::sync::Arc::new(move |e| got.lock().unwrap().push(e));
        let old = login_events::LoginEvents::new(&sink);
        let worker = old.chat.clone();
        drop(old);
        let fresh = login_events::LoginEvents::new(&sink);
        worker(Event::VoiceScope(None));
        (fresh.chat)(Event::VoiceSessionScope(None));
        let events = seen.lock().unwrap();
        assert_eq!(events.len(), 1);
        assert!(matches!(events.first(), Some(Event::VoiceSessionScope(None))));
    }
}

fn social_transport(link: Link, me: SteamId, connection_owner: SteamId, authenticated: bool) -> bool {
    link == Link::Online && authenticated && me != 0 && me == connection_owner
}

fn social_recipient(recipient: crate::ChatRecipient, relationship: Option<Relationship>) -> bool {
    match recipient {
        crate::ChatRecipient::Friend(to) =>
            to != 0 && !matches!(relationship, Some(Relationship::Blocked | Relationship::Ignored)),
        crate::ChatRecipient::Group { group_id, chat_id } => group_id != 0 && chat_id != 0,
    }
}

impl Queued {
    pub(super) fn stamp_legacy_link(&mut self, origin: Option<crate::LegacyLinkOrigin>) {
        if matches!(&self.command, Command::GoOnline | Command::GoOffline) {
            self.legacy_link = origin.map(|origin| LegacyLinkStamp { origin, issued: legacy_link_order() });
        }
    }

    pub(super) fn new(command: Command, inbox: &CloudInbox) -> Self {
        let cloud_revision = match &command {
            Command::CloudPreferences { account, enabled, disabled, steam_root } =>
                inbox.issue_at(Some(*account), *enabled, disabled, steam_root.as_deref()),
            Command::CloudSettings { disabled, steam_root } => inbox.issue_at(None, true, disabled, steam_root.as_deref()),
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            Command::LaunchSelected { .. } => inbox.revision(),
            Command::ReadPropertiesQuota(_) | Command::CloudSync { .. } | Command::CheckCloudCopy { .. } | Command::CheckHeldCloudCopy { .. } | Command::CloudDelete { .. } | Command::ReviewCloudChoice { .. } | Command::PlayWithoutCloudChoice { .. }
            | Command::Launch { .. } | Command::LaunchWithoutCloud { .. } => inbox.revision(),
            _ => 0,
        };
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        let issued = if download_action(&command) || workshop_change(&command) || family_request(&command) || matches!(&command, Command::LoadSteamCollections | Command::SaveSteamCollections { .. }) {
            crate::download::held::ticket()
        } else if matches!(command,
            Command::LaunchSelected { .. } | Command::Launch { .. } | Command::LaunchWithoutCloud { .. } | Command::CloudSync { then_launch: Some(_), .. }
                | Command::ReviewCloudChoice { then_launch: Some(_), .. } | Command::PlayWithoutCloudChoice { .. }
            | Command::CancelLaunch { .. } | Command::AbortPendingLaunch { .. } | Command::StopGame { .. } | Command::StopGameReviewed { .. }
        ) { odin_stop::order() } else { 0 };
        #[cfg(all(target_os = "linux", not(target_arch = "aarch64")))]
        let issued = 0u64;
        Self {
            transaction_review: None,
            social_order: crate::chat_delivery::stamp(&command),
            community_order: (community_target(&command).is_some()
                || matches!(&command, Command::OpenChatGroup { .. } | Command::LoadHistory { .. })).then(community_order),
            voice_leave: None,
            voice_join: None,
            voice_order: matches!(&command, Command::Voice(_) | Command::VoiceScoped(..) | Command::VoiceSessionScoped(..)
                | Command::VoiceRoomJoinScoped(_)).then(voice_order),
            command,
            sleep: None,
            auto_connect: false,
            cloud_revision,
            chat: None,
            cloud_review: None,
            legacy_link: None,
            #[cfg(target_os = "linux")]
            issued,
            #[cfg(target_os = "linux")]
            friend_join: None,
        }
    }

    pub(super) fn for_sleep(grant: crate::SleepGrant, inbox: &CloudInbox) -> Self {
        let mut item = Self::new(grant.request.command(), inbox);
        item.sleep = Some(grant);
        item
    }

    #[cfg(test)]
    pub(super) fn transfer_parts(&self) -> (&Command, Option<&crate::SleepGrant>) {
        (&self.command, self.sleep.as_ref())
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    pub(super) fn for_friend(command: Command, inbox: &CloudInbox, owner: SteamId, friend: SteamId) -> Self {
        let mut item = Self::new(command, inbox);
        item.issued = odin_stop::order();
        item.friend_join = Some((owner, friend));
        item
    }
}
struct Cmds {
    deferred: std::collections::VecDeque<Queued>,
    rx: mpsc::UnboundedReceiver<Queued>,
    cloud: CloudInbox,
    voice_rooms: crate::VoiceRooms,
    auto_downloads: bool,
    remember_login: bool,
}

impl Cmds {
    // Poll the command queue before a slow network step, including when a
    // reply and a cancellation are both ready. Keep the complete queued
    // metadata for other commands; never move it to a replacement login.
    async fn login_wait<F: std::future::Future>(
        &mut self, next: &mut Option<Command>, step: F,
    ) -> Result<F::Output, Error> {
        use std::task::Poll;
        let mut step = std::pin::pin!(step);
        std::future::poll_fn(|cx| {
            loop {
                match self.rx.poll_recv(cx) {
                    Poll::Pending => return step.as_mut().poll(cx).map(Ok),
                    Poll::Ready(Some(item)) => match item.command {
                        Command::CancelLogin | Command::LoginPassword { .. } | Command::LoginSaved { .. }
                        | Command::StartOffline { .. } | Command::LoginQr => *next = Some(item.command),
                        Command::SetRememberLogin(remember) => {
                            self.remember_login = remember;
                            continue;
                        }
                        Command::PrivateApps(request) => { request.reject(); continue; }
                        Command::NotificationPreferences(request) => {
                            request.reject();
                            continue;
                        }
                        Command::WorkshopFavorite(request) => { request.reject(); continue; }
                        Command::WorkshopVote(request) => { request.reject(); continue; }
                        Command::DiscoveryPreferences { reply, .. } => {
                            reply.reject(discovery_preferences::EXPIRED);
                            continue;
                        }
                        Command::CompatibilityFeedback(work) => { work.reject(); continue; }
                        Command::StoreAccountPreferences { reply, .. } => {
                            reply.reject(discovery_preferences::EXPIRED);
                            continue;
                        }
                        Command::PeerContentSettings(request) => {
                            request.reject(crate::peer_content::PeerContentReason::SessionChanged);
                            continue;
                        }
                        Command::CheckAppBeta(request) => {
                            request.reject(crate::AppBetaResult::SessionChanged);
                            continue;
                        }
                        Command::GoOnlineScoped(request) => {
                            request.finish(crate::GoOnlineResult::Replaced);
                            continue;
                        }
                        Command::GroupScoped(request) => { request.control.revoke(); continue; }
                        Command::PostStatusScoped(request) => {
                            request.control.revoke();
                            continue;
                        }
                        _ => {
                            self.deferred.push_back(item);
                            continue;
                        }
                    },
                    Poll::Ready(None) => {}
                }
                return Poll::Ready(Err(Error::Other("Login cancelled".into())));
            }
        }).await
    }

    async fn recv(&mut self) -> Option<Queued> {
        let cmd = match self.deferred.pop_front() {
            Some(item) => Some(item),
            None => self.rx.recv().await,
        };
        match &cmd {
            Some(Queued { command: Command::SetAutoDownloads(on), .. }) => self.auto_downloads = *on,
            Some(Queued { command: Command::SetRememberLogin(remember), .. }) => self.remember_login = *remember,
            _ => {}
        }
        cmd
    }
}

#[cfg(test)]
mod login_wait_tests {
    use super::*;
    use std::future::{Future, pending, ready};
    use std::task::{Context, Poll, Waker};

    fn commands() -> (mpsc::UnboundedSender<Queued>, Cmds) {
        let (tx, rx) = mpsc::unbounded_channel();
        (tx, Cmds { rx, cloud: CloudInbox::default(), voice_rooms: Default::default(), auto_downloads: true, remember_login: true, deferred: Default::default() })
    }

    #[test]
    fn set_remember_login_updates_preference_during_login_wait_without_cancelling() {
        let (tx, mut cmds) = commands();
        assert!(cmds.remember_login);
        let inbox = CloudInbox::default();
        let _ = tx.send(Queued::new(Command::SetRememberLogin(false), &inbox));
        let mut next = None;
        let mut cx = Context::from_waker(Waker::noop());
        {
            let mut fut = std::pin::pin!(cmds.login_wait(&mut next, ready(42u32)));
            assert!(matches!(fut.as_mut().poll(&mut cx), Poll::Ready(Ok(42))));
        }
        assert!(!cmds.remember_login);
        assert!(next.is_none());
    }

    #[test]
    fn cancel_or_switch_wins_over_ready_login_and_drops_a_stalled_step() {
        let (tx, mut cmds) = commands();
        let mut cx = Context::from_waker(Waker::noop());
        let mut next = None;
        let inbox = cmds.cloud.clone();
        let owner = std::sync::Arc::new(());
        let held = owner.clone();
        {
            let mut step = std::pin::pin!(cmds.login_wait(&mut next, async move {
                pending::<()>().await;
                drop(held);
            }));
            assert!(step.as_mut().poll(&mut cx).is_pending());
            tx.send(Queued::new(Command::CancelLogin, &inbox)).unwrap();
            assert!(matches!(step.as_mut().poll(&mut cx), Poll::Ready(Err(_))));
        }
        assert_eq!(std::sync::Arc::strong_count(&owner), 1);
        assert!(matches!(next.take(), Some(Command::CancelLogin)));
        tx.send(Queued::new(Command::StartOffline { account: "cached".into() }, &inbox)).unwrap();
        let committed = std::cell::Cell::new(false);
        let result = std::pin::pin!(cmds.login_wait(&mut next, async { committed.set(true) })).poll(&mut cx);
        assert!(matches!(result, Poll::Ready(Err(_))));
        assert!(!committed.get());
        assert!(matches!(next, Some(Command::StartOffline { account }) if account == "cached"));
    }

    #[test]
    fn guard_input_is_not_lost_and_shutdown_cancels_without_another_login() {
        let (tx, mut cmds) = commands();
        let mut next = None;
        let mut cx = Context::from_waker(Waker::noop());
        tx.send(Queued::new(Command::SubmitCode("TEST".into()), &cmds.cloud)).unwrap();
        assert!(matches!(std::pin::pin!(cmds.login_wait(&mut next, ready(7))).poll(&mut cx), Poll::Ready(Ok(7))));
        assert!(matches!(std::pin::pin!(cmds.recv()).poll(&mut cx),
            Poll::Ready(Some(Queued { command: Command::SubmitCode(code), .. })) if code == "TEST"));
        drop(tx);
        assert!(matches!(std::pin::pin!(cmds.login_wait(&mut next, pending::<()>())).poll(&mut cx), Poll::Ready(Err(_))));
        assert!(next.is_none());
    }
}


// A single FIFO carries both edges. A short game can start and exit before
// this loop next runs. Separate channels would let exit overtake startup.
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
mod odin_tracking;

// Start-state proof used by the private Odin observer. Keep the decision
// testable without a live Sway session or a native Linux target.
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
mod odin_start_proof {
    use super::{AppId, odin_tracking::{Views, Windows}};
    use serde_json::Value;
    use std::collections::BTreeSet;

    // A hidden native surface is not normally a start receipt. The special
    // case is a measured, normal native Steam toplevel whose exact app label
    // matches this launch AND whose peer is independently verified in the
    // pinned scope. This is a mapped game, not a synthetic visible/fullscreen
    // event; do not loosen the XWayland / generic-label / dialog paths.
    fn exact_native_game(node: &Value, app: AppId) -> Option<u32> {
        let expected = format!("steam_app_{app}");
        if app == 0 || node["shell"] != "xdg_shell" || node["app_id"].as_str() != Some(expected.as_str())
            || !matches!(node["type"].as_str(), Some("con" | "floating_con"))
            || !matches!(node["fullscreen_mode"].as_u64(), Some(0 | 1))
            || node["sticky"] == true
            || node["scratchpad_state"].as_str().is_some_and(|s| s != "none")
            || node["dialog"] == true || node["popup"] == true
            || node["id"].as_u64().is_none_or(|id| id == 0)
        { return None; }
        for props in [node, &node["window_properties"]] {
            if props["override_redirect"] == true || props["override_redirect"].as_u64() == Some(1)
                || props.get("transient_for").is_some_and(|id| !id.is_null() && id.as_u64() != Some(0))
                || ["window_role", "window_type", "shell_role", "xdg_role"].into_iter().any(|field| {
                    props[field].as_str().is_some_and(|s| matches!(s.to_ascii_lowercase().as_str(),
                        "dialog" | "splash" | "popup" | "pop-up" | "utility" | "notification" |
                        "popup_menu" | "menu" | "tooltip" | "xdg_popup"))
                })
            { return None; }
        }
        let size = |r: &Value| Some((r["width"].as_u64()?, r["height"].as_u64()?));
        let rect = size(&node["rect"])?;
        let geom = size(&node["geometry"]).unwrap_or(rect);
        // Match the focus observer's ordinary minimum landscape game-client
        // geometry, never any particular game's resolution.
        if [rect, geom].into_iter().any(|(w,h)| w <= 1 || h <= 1)
            || ![rect, geom].into_iter().any(|(w,h)| w >= 320 && h >= 200 && w > h)
        { return None; }
        u32::try_from(node["pid"].as_u64()?).ok().filter(|pid| *pid > 1)
    }

    pub(super) fn inspect_owned_snapshot(
        views: &mut Views, app: AppId, tree: &Value, members: &BTreeSet<u32>,
        flashes: &[(u64, u32)], is_main: impl Fn(u32) -> bool,
    ) -> Windows {
        // Only exact native candidates can add descendant peers. Validate each
        // against the current pinned kernel scope, not the advertised app label.
        let mut scope_members = members.clone();
        let mut hidden = BTreeSet::new();
        let mut ids = BTreeSet::new();
        let mut stack = vec![tree];
        if tree["type"] != "root" || !tree["nodes"].is_array() { return Windows::Unknown; }
        while let Some(node) = stack.pop() {
            if !node["type"].is_string() { return Windows::Unknown; }
            if let Some(id) = node["id"].as_u64().filter(|&id| id != 0)
                && !ids.insert(id)
            { return Windows::Unknown; }
            for key in ["nodes", "floating_nodes"] {
                if let Some(list) = node.get(key) {
                    let Some(list) = list.as_array() else { return Windows::Unknown };
                    stack.extend(list);
                }
            }
            if let Some(pid) = exact_native_game(node, app)
                && is_main(pid)
            {
                scope_members.insert(pid);
                if node["visible"] == false { hidden.insert(pid); }
            }
        }
        let observed = views.inspect_snapshot(app, tree, &scope_members, flashes, &is_main);
        // Re-read the candidate's membership / process identity after the
        // normal inspection. The baseline scope check around this receipt is
        // retained by Probe::wait_with. Do not claim a window was visible.
        if observed == Windows::Other && hidden.into_iter().any(is_main) {
            Windows::Game
        } else {
            observed
        }
    }


    #[cfg(test)]
    mod tests {
        use super::*;
        use crate::session::odin_tracking::{State, Change, Leader, Scope};
        use std::time::Duration;

        #[test]
        fn hidden_exact_native_peer_in_owned_descendant_starts_only_its_game() {
            use serde_json::json;
            let mut game = json!({
                "id": 55, "pid": 313, "type": "floating_con", "shell": "xdg_shell",
                "app_id": "steam_app_42", "floating": "user_on", "window_properties": null,
                "fullscreen_mode": 0, "focused": false, "visible": false,
                "rect": {"x":636,"y":283,"width":648,"height":514}
            });
            let scene = |game: &Value| json!({"type":"root","id":1,"nodes":[{
                "type":"workspace","id":3,"nodes":[],"floating_nodes":[game]
            }]});
            let members = BTreeSet::new(); // The game peer is in a child cgroup.
            let owns = |pid| pid == 313;
            let mut views = Views::default();
            assert_ne!(views.inspect_snapshot(42, &scene(&game), &BTreeSet::from([313]), &[], owns), Windows::Game);
            let observation = inspect_owned_snapshot(&mut Views::default(), 42, &scene(&game), &members, &[], owns);
            assert_eq!(observation, Windows::Game);
            let mut launch = State::default();
            assert_eq!(launch.observe(Duration::ZERO, Leader::Live, Scope::Active, observation, false), Some(Change::Started));
            // LaunchUpdate::Started is routed through Session::confirm_play into
            // this public Event. The progress modal gates playing.is_none(),
            // while qa_state running_game reads playing; verify both state edges.
            let mut public = crate::State::default();
            public.apply(&crate::Event::GameLaunching { app_id: 42 });
            assert_eq!(public.launching, Some(42));
            assert!(public.playing.is_none());
            public.apply(&crate::Event::GameStarted { app_id: 42 });
            assert!(public.launching.is_none());
            assert_eq!(public.playing, Some(42));
            assert_eq!(launch.observe(Duration::ZERO, Leader::Live, Scope::Active, observation, false), None);
            assert_eq!(State::default().observe(Duration::ZERO, Leader::Live, Scope::Active, observation, true), None);

            assert_ne!(inspect_owned_snapshot(&mut Views::default(), 42, &scene(&game), &members, &[], |_| false), Windows::Game);
            assert_ne!(inspect_owned_snapshot(&mut Views::default(), 43, &scene(&game), &members, &[], owns), Windows::Game);
            for (key,v) in [
                ("window_role", json!("splash")), ("window_type", json!("dialog")),
                ("xdg_role", json!("xdg_popup")), ("transient_for", json!(9)),
                ("override_redirect", json!(true)), ("geometry", json!({"width":1,"height":1})),
                ("rect", json!({"width":1,"height":1})),
            ] {
                let mut secondary = game.clone();
                secondary[key] = v;
                assert_ne!(inspect_owned_snapshot(&mut Views::default(), 42, &scene(&secondary), &members, &[], owns), Windows::Game, "{key}");
            }
            game["app_id"] = json!("generic");
            assert_ne!(inspect_owned_snapshot(&mut Views::default(), 42, &scene(&game), &members, &[], owns), Windows::Game);
        }

    }
}
#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
mod odin_observer;
#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
type LaunchProbe = odin_observer::Probe;
#[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
type LaunchProbe = ();

// Original private waiter identity and its post-admission launcher exit.
// A reconnect can retain the running child but must not rebind this evidence.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct NativeLauncherTerminal {
    owner: SteamId,
    epoch: u64,
    app_id: AppId,
    reason: crate::NativeLauncherReason,
}

#[cfg_attr(not(all(target_os = "linux", target_arch = "aarch64")), allow(dead_code))]
enum LaunchUpdate {
    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
    TransferGameStarted,
    LeaderExited(u32),
    Started(Option<StopScope>),
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    StopFailed(u64),
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    AbortExpired(std::sync::Weak<std::sync::atomic::AtomicBool>),
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    Observed(odin_observer::Receipt),
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    Scoped(odin_observer::RunUpdate),
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    OfficialExited(Option<(u32, u64)>),
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    CleanExit,
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    NativeExited(NativeLauncherTerminal),
    Failed(std::borrow::Cow<'static, str>),
    ExternalDeviceBusy {
        scope: crate::LaunchScope,
        run: std::sync::Weak<std::sync::atomic::AtomicBool>,
    },
    Exited(Option<std::path::PathBuf>),
}
// The observer's Arc identifies a physical waiter, not the current UI turn.
// Save its original Spawn scope at admission, then consume it only after that
// same private worker's update was accepted. A reconnect or newer Play cannot
// turn its eventual exit into feedback for a successor.
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
#[derive(Default)]
struct NativePendingLaunches(HashMap<AppId, (crate::LaunchScope, std::sync::Weak<std::sync::atomic::AtomicBool>)>);

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
impl NativePendingLaunches {
    fn bind(&mut self, scope: crate::LaunchScope, worker: &std::sync::Arc<std::sync::atomic::AtomicBool>) {
        self.0.insert(scope.app_id, (scope, std::sync::Arc::downgrade(worker)));
    }

    fn retire(&mut self, app: AppId) {
        self.0.remove(&app);
    }

    fn take_terminal(&mut self, app: AppId, worker: Option<&std::sync::Arc<std::sync::atomic::AtomicBool>>,
        live: crate::LaunchScope, preparation: Option<u64>, pending: bool, observed: bool) -> Option<crate::LaunchScope> {
        let worker = worker?;
        if !self.0.get(&app).is_some_and(|(_, original)| original.ptr_eq(&std::sync::Arc::downgrade(worker))) {
            return None; // an old waiter must not consume the newer binding
        }
        let (scope, _) = self.0.remove(&app)?;
        (observed && pending && scope == live && scope.app_id == app
            && scope.owner != 0 && scope.login_epoch != 0 && scope.turn != 0
            && scope.phase == crate::LaunchPhase::Spawn && preparation == Some(scope.turn)).then_some(scope)
    }
}

const NATIVE_PREPARATION_126: &str = "Launcher exit code 126 before the game window was ready. Check execute permission on the launcher and whether its runtime can be executed.";
const NATIVE_PREPARATION_127: &str = "Launcher exit code 127 before the game window was ready. Check that the launcher and its required runtime files are installed.";
const NATIVE_PREPARATION_255: &str = "Launcher exit code 255 before the game window was ready. Check the selected compatibility tool and the drive containing the game.";
const NATIVE_PREPARATION_UNVERIFIED: &str = "Game launch could not be verified.";
const PREPARATION_CODE_PREFIX: &str = "Launcher exit code ";
const PREPARATION_CODE_SUFFIX: &str = " before the game window was ready.";
const PREPARATION_SIGNAL_PREFIX: &str = "A system signal (";
const PREPARATION_SIGNAL_SUFFIX: &str = ") terminated the launcher before the game window was ready.";

fn valid_native_preparation_exit(reason: crate::NativeLauncherReason) -> bool {
    use crate::NativeLauncherReason::{Code, Signal};
    // Linux wait status: real nonzero exit codes are eight bits; signals
    // are the Linux signal numbers, not conventions such as exit code 137.
    matches!(reason, Code(1..=255) | Signal(1..=64))
}

fn native_preparation_failure_copy(reason: Option<crate::NativeLauncherReason>) -> std::borrow::Cow<'static, str> {
    use crate::NativeLauncherReason::{Code, Signal};
    use std::borrow::Cow;
    match reason.filter(|r| valid_native_preparation_exit(*r)) {
        Some(Code(126)) => Cow::Borrowed(NATIVE_PREPARATION_126),
        Some(Code(127)) => Cow::Borrowed(NATIVE_PREPARATION_127),
        Some(Code(255)) => Cow::Borrowed(NATIVE_PREPARATION_255),
        Some(Code(code)) => Cow::Owned(format!("{PREPARATION_CODE_PREFIX}{code}{PREPARATION_CODE_SUFFIX}")),
        Some(Signal(signal)) => Cow::Owned(format!("{PREPARATION_SIGNAL_PREFIX}{signal}{PREPARATION_SIGNAL_SUFFIX}")),
        None => Cow::Borrowed(NATIVE_PREPARATION_UNVERIFIED),
    }
}

impl crate::LaunchOutcome {
    /// Decode the bounded native preparation diagnostic for presentation.
    /// This is not an admission check. Only use it on the current native
    /// Spawn receipt after existing scope validation, not on generic Error
    /// strings. Render localized fixed copy and this number, not raw text.
    pub fn native_preparation_exit_detail(&self) -> Option<crate::NativeLauncherReason> {
        use crate::NativeLauncherReason::{Code, Signal};
        let Self::Failed(copy) = self else { return None };
        let reason = match copy.as_str() {
            NATIVE_PREPARATION_126 => Code(126),
            NATIVE_PREPARATION_127 => Code(127),
            NATIVE_PREPARATION_255 => Code(255),
            other => {
                if let Some(code) = other.strip_prefix(PREPARATION_CODE_PREFIX)
                    .and_then(|s| s.strip_suffix(PREPARATION_CODE_SUFFIX))
                {
                    Code(code.parse().ok()?)
                } else {
                    let signal = other.strip_prefix(PREPARATION_SIGNAL_PREFIX)?
                        .strip_suffix(PREPARATION_SIGNAL_SUFFIX)?;
                    Signal(signal.parse().ok()?)
                }
            }
        };
        // Canonical spelling only: no extra bytes, signs, leading zeroes,
        // out-of-range numbers, or alternate spellings of the three hints.
        (valid_native_preparation_exit(reason)
            && native_preparation_failure_copy(Some(reason)).as_ref() == copy.as_str()).then_some(reason)
    }
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn native_unverified_terminal(scope: crate::LaunchScope, cancelled: bool, clean: bool, relaunch: bool,
    observed_exit: Option<crate::NativeLauncherReason>, mut emit: impl FnMut(Event)) {
    let outcome = if cancelled || clean || relaunch {
        // A clean launcher exit is not a proved game start or a diagnostic
        // failure. Retire preparation; preserve the existing DRM prompt.
        crate::LaunchOutcome::Cancelled
    } else {
        // Only typed facts from the exact owned waiter can supply detail.
        crate::LaunchOutcome::Failed(native_preparation_failure_copy(observed_exit).into_owned())
    };
    emit(Event::LaunchScoped { scope, outcome });
    if relaunch && !cancelled {
        emit(Event::RelaunchForSteamDrm { app_id: scope.app_id });
    }
}

#[cfg(test)]
mod w38_native_launch_terminals {
    use super::*;
    use crate::{LaunchOutcome as Outcome, LaunchPhase as Phase, LaunchScope};
    use std::sync::{Arc, atomic::AtomicBool};

    fn scope(turn: u64) -> LaunchScope {
        LaunchScope { owner: 7, login_epoch: 9, app_id: 42, turn, phase: Phase::Spawn }
    }

    fn begin(state: &mut crate::State, scope: LaunchScope) {
        state.apply(&Event::LaunchScoped { scope: LaunchScope { phase: Phase::Prepare, ..scope }, outcome: Outcome::Begun });
        state.apply(&Event::LaunchScoped { scope, outcome: Outcome::Advanced });
        state.apply(&Event::GameLaunching { app_id: scope.app_id });
    }

    fn state() -> crate::State {
        let mut state = crate::State::default();
        state.apply(&Event::LoggedIn { steam_id: 7, account: "fixture".into() });
        state.apply(&Event::LaunchEpoch { owner: 7, epoch: 9 });
        state
    }

    #[test]
    fn current_worker_terminal_is_once_and_cancellation_wins() {
        for (cancelled, clean, drm) in [(false, false, false), (true, false, false),
            (false, true, false), (false, false, true), (true, true, true)] {
            let s = scope(11);
            let run = Arc::new(AtomicBool::new(false));
            let mut ledger = NativePendingLaunches::default();
            ledger.bind(s, &run);
            let mut state = state();
            begin(&mut state, s);
            let admitted = ledger.take_terminal(42, Some(&run), s, Some(11), true, true).unwrap();
            let mut events = Vec::new();
            native_unverified_terminal(admitted, cancelled, clean, drm,
                Some(crate::NativeLauncherReason::Code(126)), |event| events.push(event));
            assert_eq!(events.len(), if drm && !cancelled { 2 } else { 1 });
            assert!(matches!(&events[0], Event::LaunchScoped { scope, outcome } if *scope == s
                && if cancelled || clean || drm { *outcome == Outcome::Cancelled }
                else { matches!(outcome, Outcome::Failed(reason) if reason.contains("exit code 126")) }));
            if drm && !cancelled { assert!(matches!(events[1], Event::RelaunchForSteamDrm { app_id: 42 })); }
            for event in events { state.apply(&event); }
            assert_eq!(state.launching, None);
            assert_eq!(state.playing, None);
            assert!(state.last_error.is_none());
            assert!(ledger.take_terminal(42, Some(&run), s, Some(11), true, true).is_none());
        }
    }

    #[test]
    fn stale_scope_or_worker_cannot_touch_successor_or_issue_drm() {
        let old = scope(11);
        let next = scope(12);
        let run = Arc::new(AtomicBool::new(false));
        let replacement = Arc::new(AtomicBool::new(false));
        let mut state = state();
        begin(&mut state, old);
        begin(&mut state, next);
        let mut ledger = NativePendingLaunches::default();
        ledger.bind(old, &run);
        assert!(ledger.take_terminal(42, Some(&run), next, Some(12), true, true).is_none());
        ledger.bind(next, &replacement);
        assert!(ledger.take_terminal(42, Some(&run), next, Some(12), true, true).is_none());
        assert_eq!(ledger.take_terminal(42, Some(&replacement), next, Some(12), true, true), Some(next));
        assert_eq!(state.launch_scope, Some(next));
        assert_eq!(state.launching, Some(42));
        for (live, preparation, pending, observed) in [
            (LaunchScope { login_epoch: 10, ..old }, Some(11), true, true),
            (LaunchScope { owner: 8, ..old }, Some(11), true, true),
            (LaunchScope { app_id: 43, ..old }, Some(11), true, true),
            (old, None, true, true), // ordinary CancelLaunch already published
            (old, Some(11), false, true), // verified game: not preparation
            (old, Some(11), true, false), // no validated observer envelope
        ] {
            ledger.bind(old, &run);
            assert!(ledger.take_terminal(42, Some(&run), live, preparation, pending, observed).is_none());
        }
        let mut events = Vec::new();
        let raw = Outcome::Failed("fixture private path".into());
        native_unverified_terminal(next, false, false, false, raw.native_preparation_exit_detail(), |event| events.push(event));
        assert!(matches!(&events[0], Event::LaunchScoped { outcome: Outcome::Failed(reason), .. }
            if reason == "Game launch could not be verified."));
    }

    #[test]
    fn w52_observer_exit_detail_round_trips_only_canonical_bounded_copy() {
        use crate::NativeLauncherReason::{Code, Signal};

        for observed in (1..=255).map(Code).chain((1..=64).map(Signal)) {
            let s = scope(21);
            let mut events = Vec::new();
            native_unverified_terminal(s, false, false, false, Some(observed), |event| events.push(event));
            let [Event::LaunchScoped { scope: reported, outcome: outcome @ Outcome::Failed(_) }] = events.as_slice() else {
                panic!("expected only a single scoped failure");
            };
            assert_eq!(*reported, s);
            assert_eq!(outcome.native_preparation_exit_detail(), Some(observed));
        }
        for observed in [None, Some(Code(0)), Some(Code(-1)), Some(Code(256)), Some(Signal(0)), Some(Signal(65))] {
            let mut events = Vec::new();
            native_unverified_terminal(scope(21), false, false, false, observed, |event| events.push(event));
            assert!(matches!(events.as_slice(), [Event::LaunchScoped { outcome: Outcome::Failed(copy), .. }]
                if copy == "Game launch could not be verified."));
        }
        for copy in [
            "Launcher exit code 042 before the game window was ready.",
            "Launcher exit code +42 before the game window was ready.",
            "Launcher exit code 0 before the game window was ready.",
            "Launcher exit code 126 before the game window was ready.",
            "Launcher exit code 2147483648 before the game window was ready.",
            "Launcher exit code 42 before the game window was ready. fixture/private",
            "A system signal (0) terminated the launcher before the game window was ready.",
            "A system signal (65) terminated the launcher before the game window was ready.",
            "A system signal (15) terminated the launcher before the game window was ready.\nextra",
        ] {
            assert_eq!(Outcome::Failed(copy.into()).native_preparation_exit_detail(), None, "{copy}");
        }
        assert_eq!(Outcome::CloudFailed(native_preparation_failure_copy(Some(Signal(15))).into_owned())
            .native_preparation_exit_detail(), None);
    }
}

type LaunchTx = mpsc::UnboundedSender<(AppId, LaunchUpdate)>;
type DownloadTerminal = (AppId, Option<std::sync::Arc<depot::Progress>>, Result<String, crate::download::Failure>);

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
fn send_verified_stop(app_id: AppId, job: odin_stop::Request<StopScope>,
    flag: std::sync::Arc<std::sync::atomic::AtomicBool>, tx: LaunchTx, report_no_action: bool) {
    tokio::task::spawn_blocking(move || {
        let serial = job.serial;
        match job.send() {
            Ok(true) => flag.store(true, std::sync::atomic::Ordering::Release),
            Ok(false) if report_no_action => { let _ = tx.send((app_id, LaunchUpdate::StopFailed(serial))); }
            Ok(false) => {}
            Err(()) => { let _ = tx.send((app_id, LaunchUpdate::StopFailed(serial))); }
        }
    });
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
struct OdinPreparationWorker {
    ticket: crate::ShaderPreparationTicket,
    dir: std::path::PathBuf,
    args: crate::LaunchArgs,
    _files: cloud_policy::CopyUse,
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
enum OdinPreparation {
    Install(OdinPreparationWorker, crate::installscript::RunOutcome),
    ShaderProgress(crate::ShaderPreparationTicket, crate::shaders::CompileEvent),
    Shader(OdinPreparationWorker, Result<crate::shaders::CompileEnd, String>),
    ShaderReaped(crate::ShaderPreparationTicket),
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
struct OdinShaderJob {
    ticket: crate::ShaderPreparationTicket,
    dir: std::path::PathBuf,
    cancel: crate::shaders::ShaderCancel,
    files: cloud_policy::CopyUse,
    sequence: u64,
    skipping: bool,
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
fn preparation_receipt(sink: &Sink, ticket: &crate::ShaderPreparationTicket,
    dir: &std::path::Path, sequence: u64, stage: crate::LaunchPreparationStage, can_skip: bool)
{
    sink(Event::LaunchPreparation(crate::LaunchPreparationReceipt { stage,
        skip: can_skip.then(|| ticket.clone()), ticket: ticket.clone(),
        selected_dir: dir.to_owned(), sequence }));
}

// Preserve the exact request and worker identity until the session retires
// its reservation. Dropping a queued task must never count as success.
type StepMessage<T> = (u64, AppId, std::path::PathBuf, crate::LaunchArgs, T, Option<String>);
struct StepReply<T> {
    tx: mpsc::UnboundedSender<StepMessage<T>>,
    message: Option<StepMessage<T>>,
}

impl<T> StepReply<T> {
    fn new(tx: mpsc::UnboundedSender<StepMessage<T>>, message: StepMessage<T>) -> Self {
        Self { tx, message: Some(message) }
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    fn check(&self, queued: &std::sync::Weak<()>) -> Result<(), String> {
        let Some((_, app, dir, args, _, _)) = &self.message else { return Err("Game launch cancelled.".into()) };
        if queued.upgrade().is_none() {
            return Err("Game launch cancelled.".into());
        }
        args.check_selected_copy(*app, dir)?;
        // A removable drive check can block. Do not start a cancelled job.
        queued.upgrade().map(|_| ()).ok_or_else(|| "Game launch cancelled.".into())
    }

    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
    fn finish_install(self, outcome: crate::installscript::RunOutcome) {
        self.finish(outcome.into_result().err().map(str::to_owned));
    }

    fn finish(mut self, error: Option<String>) {
        self.send(error);
    }

    fn send(&mut self, error: Option<String>) {
        if let Some(mut message) = self.message.take() {
            message.5 = error;
            let _ = self.tx.send(message);
        }
    }
}

impl<T> Drop for StepReply<T> {
    fn drop(&mut self) {
        if launch::STANDALONE_ARM && self.message.is_some() {
            self.send(Some("Game launch cancelled.".into()));
        }
    }
}

#[cfg(all(test, not(all(target_os = "linux", target_arch = "aarch64"))))]
#[test]
fn w16_checked_install_step_receipt_only_resumes_completed() {
    use crate::installscript::RunOutcome;
    let (tx, mut rx) = mpsc::unbounded_channel();
    for (outcome, expected) in [
        (RunOutcome::Completed, None),
        (RunOutcome::Rejected("rejected"), Some("rejected")),
        (RunOutcome::PartialFailure { completed: 1, reason: "partial" }, Some("partial")),
        (RunOutcome::ExecutedUnconfirmed { completed: 2, reason: "unconfirmed" }, Some("unconfirmed")),
    ] {
        let dir = std::path::PathBuf::from("same-copy");
        StepReply::new(tx.clone(), (7, 42, dir.clone(), crate::LaunchArgs::default(), (), None))
            .finish_install(outcome);
        let (turn, app, reported_dir, _, (), error) = rx.try_recv().unwrap();
        assert_eq!((turn, app, reported_dir), (7, 42, dir));
        assert_eq!(error.as_deref(), expected);
        assert!(rx.try_recv().is_err());
    }
}

#[cfg(all(test, target_os = "linux", target_arch = "aarch64"))]
#[test]
fn launch_step_cancel_and_drop_return_one_failed_receipt() {
    let (tx, mut rx) = mpsc::unbounded_channel();
    let make = |turn| StepReply::new(tx.clone(), (turn, 7, std::path::PathBuf::new(), crate::LaunchArgs::default(), (), None));
    let mut jobs = odin_stop::Preparations::default();
    let first = odin_stop::order();
    jobs.begin(7, 1, first);
    jobs.wait_for_files(7, 1);
    let queued = jobs.queued(7);
    let reply = make(1);
    assert!(reply.check(&queued).is_ok());
    assert_eq!(jobs.cancel(7, odin_stop::order()), Some(1));
    assert!(reply.check(&queued).is_err());
    drop(reply);
    let (turn, app, _, _, _, failure) = rx.try_recv().unwrap();
    assert!(failure.is_some() && jobs.owns_files(app, turn));
    assert!(!jobs.files_done(app, turn));
    assert!(!jobs.busy(app));
    make(2).finish(None);
    assert!(matches!(rx.try_recv(), Ok((2, 7, _, _, _, None))));
    assert!(rx.try_recv().is_err());
}

enum Login {
    Password { account: String, password: String },
    Qr,
    Saved { account: store::SavedAccount, auto_connect: bool },
    /// Offline mode from the cached sign-in.
    Offline(store::SavedAccount),
}

#[derive(Default)]
struct StorageJobsInner {
    moving: HashMap<AppId, std::sync::Arc<local::manage::Progress>>,
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    move_tickets: HashMap<AppId, (crate::odin_storage::MoveTicket, std::sync::Arc<local::manage::Progress>)>,
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    move_scope: Option<(SteamId, u64)>,
    backing_up: HashMap<AppId, std::sync::Arc<local::manage::Progress>>,
    restoring: Option<(AppId, std::sync::Arc<local::manage::Progress>)>,
}

type SharedStorageJobs = std::sync::Arc<std::sync::Mutex<StorageJobsInner>>;

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
struct StorageMoveScope {
    jobs: SharedStorageJobs,
    scope: Option<(SteamId, u64)>,
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
impl StorageMoveScope {
    fn new(jobs: SharedStorageJobs) -> Self { Self { jobs, scope: None } }
    fn bind(&mut self, owner: SteamId, epoch: u64) {
        if self.scope == Some((owner, epoch)) { return; }
        self.retire();
        if owner != 0 && epoch != 0 {
            self.scope = Some((owner, epoch));
            self.jobs.lock().unwrap().move_scope = self.scope;
        }
    }
    fn retire(&mut self) {
        let Some(scope) = self.scope.take() else { return; };
        let mut jobs = self.jobs.lock().unwrap();
        if jobs.move_scope != Some(scope) { return; }
        jobs.move_scope = None;
        for (ticket, progress) in jobs.move_tickets.values() {
            if (ticket.owner(), ticket.login_epoch()) == scope {
                progress.request_move_cancel(); // atomic phase boundary, not a raw cancel bit
            }
        }
    }
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
impl Drop for StorageMoveScope { fn drop(&mut self) { self.retire(); } }

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn same_move_holder<T: PartialEq>(ticket: &T, progress: &std::sync::Arc<local::manage::Progress>,
    entry: Option<&(T, std::sync::Arc<local::manage::Progress>)>,
    active: Option<&std::sync::Arc<local::manage::Progress>>) -> bool {
    entry.is_some_and(|(current, p)| current == ticket && std::sync::Arc::ptr_eq(p, progress))
        && active.is_some_and(|p| std::sync::Arc::ptr_eq(p, progress))
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
fn matches_move_holder(jobs: &StorageJobsInner, ticket: &crate::odin_storage::MoveTicket,
    progress: &std::sync::Arc<local::manage::Progress>) -> bool {
    same_move_holder(ticket, progress, jobs.move_tickets.get(&ticket.app()), jobs.moving.get(&ticket.app()))
}

#[cfg(test)]
#[test]
fn ui_w18_move_cancel_tick_and_terminal_require_same_ticket_and_progress_arc() {
    use std::sync::Arc;
    // These are synthetic in-memory jobs, not files, mounts or real users.
    let a = Arc::new(local::manage::Progress::default());
    let b = Arc::new(local::manage::Progress::default());
    let old = (1u64, a.clone());
    let new = (2u64, b.clone());
    assert!(same_move_holder(&1, &a, Some(&old), Some(&a)));
    assert!(!same_move_holder(&1, &a, Some(&new), Some(&b)));
    assert!(!same_move_holder(&2, &a, Some(&new), Some(&b)));
    assert!(!same_move_holder(&2, &b, Some(&new), Some(&a)));
    assert!(!same_move_holder(&2, &b, Some(&new), None));
    assert!(same_move_holder(&2, &b, Some(&new), Some(&b)));
    assert!(b.request_move_cancel());
    assert_eq!(b.move_phase(), local::manage::MovePhase::StopRequested);
    assert!(!b.request_move_cancel());
    assert_eq!(a.move_phase(), local::manage::MovePhase::Preparing);
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
fn current_move_holder(jobs: &StorageJobsInner, ticket: &crate::odin_storage::MoveTicket,
    progress: &std::sync::Arc<local::manage::Progress>) -> bool {
    jobs.move_scope == Some((ticket.owner(), ticket.login_epoch()))
        && matches_move_holder(jobs, ticket, progress)
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
fn current_move_terminal(
    jobs: &StorageJobsInner,
    ticket: &crate::odin_storage::MoveTicket,
    progress: &std::sync::Arc<local::manage::Progress>,
    failure: Option<&crate::odin_storage::MoveFailure>,
) -> Option<crate::odin_storage::MoveSnapshot> {
    current_move_holder(jobs, ticket, progress)
        .then(|| crate::odin_storage::MoveSnapshot::terminal(ticket.clone(), progress, failure))
}

#[cfg(all(test, target_os = "linux", target_arch = "aarch64"))]
pub(crate) fn ui_w18_move_fixture(job: u64, login_epoch: u64) -> crate::odin_storage::MoveTicket {
    fn volume(root: &str, mount: u64) -> local::odin_storage::LibraryId {
        serde_json::from_value(serde_json::json!({"root":root,"canonical":root,"boot":"fixture-boot",
            "mount":mount,"unique_mount":mount,"mount_point":"/fixture","device":mount,
            "root_inode":1,"apps_inode":2,"apps_device":mount})).unwrap()
    }
    let from = "/fixture/source";
    let to = "/fixture/target";
    let source = model::InstalledGame { app_id: 42, name: "Fixture".into(),
        install_dir: "/fixture/source/steamapps/common/fixture".into(), library: from.into(),
        size_on_disk: 32, last_updated: Some(1), last_update_bytes: None, last_played: None,
        playtime_minutes: None, state: model::InstallState::Installed };
    let selection = crate::odin_storage::Selection::selected(volume(from, 10), volume(to, 20)).unwrap();
    crate::odin_storage::MoveTicket::new(10, login_epoch, 42, job, selection, &source)
}

#[cfg(all(test, target_os = "linux", target_arch = "aarch64"))]
#[test]
fn ui_w18_scoped_move_actor_rejects_previous_job_login_and_arc() {
    use std::sync::Arc;
    let a = ui_w18_move_fixture(9, 3);
    let b = ui_w18_move_fixture(10, 3);
    let c = ui_w18_move_fixture(11, 4);
    let p = Arc::new(local::manage::Progress::default());
    let previous = Arc::new(local::manage::Progress::default());
    let mut jobs = StorageJobsInner::default();
    jobs.move_scope = Some((10, 3));
    jobs.moving.insert(42, p.clone());
    jobs.move_tickets.insert(42, (b.clone(), p.clone()));
    assert!(!current_move_holder(&jobs, &a, &p));
    assert!(!current_move_holder(&jobs, &c, &p));
    assert!(!current_move_holder(&jobs, &b, &previous));
    assert!(current_move_holder(&jobs, &b, &p));
    jobs.move_scope = Some((10, 4));
    assert!(!current_move_holder(&jobs, &b, &p));
    assert!(matches_move_holder(&jobs, &b, &p)); // completion must only remove its own holder
    jobs.move_tickets.insert(42, (c.clone(), previous.clone()));
    jobs.moving.insert(42, previous.clone());
    assert!(!matches_move_holder(&jobs, &b, &p));
    assert!(current_move_holder(&jobs, &c, &previous));
}

#[cfg(all(test, target_os = "linux", target_arch = "aarch64"))]
#[test]
fn ui_w38_accepted_move_prepare_failure_retires_only_current_ticket() {
    use crate::odin_storage::{MoveFailure, MoveSnapshot};
    use local::{manage::{MovePhase, Progress}, odin_storage::StorageError};
    use std::sync::Arc;

    let previous = ui_w18_move_fixture(41, 3);
    let ticket = ui_w18_move_fixture(42, 3);
    let retired_login = ui_w18_move_fixture(43, 4);
    let progress = Arc::new(Progress::default());
    let stale_progress = Arc::new(Progress::default());
    let mut jobs = StorageJobsInner::default();
    jobs.move_scope = Some((10, 3));
    jobs.moving.insert(42, progress.clone());
    jobs.move_tickets.insert(42, (ticket.clone(), progress.clone()));
    let mut state = crate::State::default();
    state.phase = crate::state::Phase::LoggedIn;
    state.steam_id = 10;
    state.launch_epoch = 3;

    state.apply(&Event::MoveAccepted(MoveSnapshot::read(ticket.clone(), &progress)));
    assert_eq!(state.move_status(42).unwrap().phase, MovePhase::Preparing);
    assert!(state.moving.contains_key(&42));

    let failure = MoveFailure::from(StorageError::Unavailable);
    assert!(current_move_terminal(&jobs, &previous, &progress, Some(&failure)).is_none());
    assert!(current_move_terminal(&jobs, &retired_login, &progress, Some(&failure)).is_none());
    assert!(current_move_terminal(&jobs, &ticket, &stale_progress, Some(&failure)).is_none());
    jobs.move_scope = Some((10, 4));
    assert!(current_move_terminal(&jobs, &ticket, &progress, Some(&failure)).is_none());
    jobs.move_scope = Some((10, 3));

    let snapshot = current_move_terminal(&jobs, &ticket, &progress, Some(&failure)).unwrap();
    state.apply(&Event::MoveTerminal { snapshot, result: Err(failure.into_message()) });
    assert!(!state.moving.contains_key(&42));
    let current = state.move_status(42).unwrap();
    assert_eq!(current.phase, MovePhase::Failed);
    assert_eq!(current.storage_failure(), Some(StorageError::Unavailable));
    assert_eq!(current.ticket, ticket);
    // A queued stale progress receipt cannot reopen the failed card.
    state.apply(&Event::MoveProgressScoped(MoveSnapshot::read(ticket, &progress)));
    assert_eq!(state.move_status(42).unwrap().phase, MovePhase::Failed);
}

fn storage_busy(jobs: &SharedStorageJobs, app_id: AppId) -> bool {
    let g = jobs.lock().unwrap();
    g.moving.contains_key(&app_id)
        || g.backing_up.contains_key(&app_id)
        || g.restoring.as_ref().is_some_and(|(id, _)| *id == app_id)
}

fn spawn_storage_ticker(
    progress: std::sync::Arc<local::manage::Progress>,
    done: std::sync::Arc<std::sync::atomic::AtomicBool>,
    mut on_tick: impl FnMut(u64, u64) + Send + 'static,
) {
    tokio::spawn(async move {
        loop {
            tokio::time::sleep(Duration::from_millis(200)).await;
            if done.load(std::sync::atomic::Ordering::Relaxed) {
                break;
            }
            let d = progress.done_bytes.load(std::sync::atomic::Ordering::Relaxed);
            let t = progress.total_bytes.load(std::sync::atomic::Ordering::Relaxed);
            on_tick(d, t);
        }
    });
}

// Keep the existing account/app guard on the blocking worker. It survives
// reconnect and is shared with manual sync, automatic upload and launch.
#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
fn storage_permit(owner: Option<SteamId>, app: AppId, moving: Option<&std::path::Path>) -> Result<Option<CloudGuard>, String> {
    let Some(owner) = owner else { return Ok(None) };
    let guard = cloud_lock(owner, app).try_lock_owned()
        .map_err(|_| "Steam Cloud is already syncing this game.".to_owned())?;
    if let Some(dir) = moving
        && !matches!(offline::pending_claim(owner, app, dir)?, offline::Claim::Absent)
    {
        return Err("Saves pending. Reconnect to verify them or review them in Steam Cloud settings.".into());
    }
    Ok(Some(guard))
}

fn handle_storage_command(
    cmd: Command,
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    owner: Option<SteamId>,
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    login_epoch: u64,
    jobs: &SharedStorageJobs,
    is_running: impl FnOnce(AppId) -> bool,
    is_downloading: impl FnOnce(AppId) -> bool,
    is_verifying: impl FnOnce(AppId) -> bool,
    sink: &Sink,
) -> Option<Command> {
    match cmd {
        Command::MoveGame {
            game, dest_library,
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            selection,
        } => {
            let app_id = game.app_id;
            // A second press is not a terminal event for the first job.
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            if jobs.lock().unwrap().moving.contains_key(&app_id) {
                return None;
            }
            if is_running(app_id) {
                sink(Event::MoveFinished { app_id, result: Err("Close the game before moving it.".into()) });
                return None;
            }
            if is_downloading(app_id) {
                sink(Event::MoveFinished { app_id, result: Err("Wait for the download to finish or cancel it before moving this game.".into()) });
                return None;
            }
            if is_verifying(app_id) || storage_busy(jobs, app_id) {
                sink(Event::MoveFinished { app_id, result: Err("Another file operation is already in progress for this game.".into()) });
                return None;
            }
            let progress = std::sync::Arc::new(local::manage::Progress::default());
            progress.total_bytes.store(game.size_on_disk.max(1), std::sync::atomic::Ordering::Relaxed);
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            let ticket = {
                let Some(owner) = owner.filter(|owner| *owner != 0 && login_epoch != 0) else {
                    sink(Event::MoveFinished { app_id, result: Err("Sign in before moving this game.".into()) });
                    return None;
                };
                let Ok(selected) = &selection else {
                    sink(Event::MoveFinished { app_id, result: Err("Choose a valid storage library.".into()) });
                    return None;
                };
                static NEXT_MOVE: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
                use std::sync::atomic::Ordering;
                let Ok(old_job) = NEXT_MOVE.fetch_update(Ordering::AcqRel, Ordering::Acquire, |n| n.checked_add(1)) else {
                    return None;
                };
                let ticket = crate::odin_storage::MoveTicket::new(owner, login_epoch, app_id, old_job + 1, selected.clone(), &game);
                let mut held = jobs.lock().unwrap();
                if held.move_scope != Some((owner, login_epoch)) || held.moving.contains_key(&app_id) {
                    return None;
                }
                // The one accepted ticket owns exactly the same Arc used
                // by the worker, ticker, cancellation and terminal receipt.
                held.moving.insert(app_id, progress.clone());
                held.move_tickets.insert(app_id, (ticket.clone(), progress.clone()));
                sink(Event::MoveAccepted(crate::odin_storage::MoveSnapshot::read(ticket.clone(), &progress)));
                ticket
            };
            #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
            {
                jobs.lock().unwrap().moving.insert(app_id, progress.clone());
                sink(Event::MoveProgress { app_id, done_bytes: 0, total_bytes: game.size_on_disk.max(1) });
            }
            let done = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
            let (p_tick, d_tick, s_tick) = (progress.clone(), done.clone(), sink.clone());
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            {
                let (ticket, jobs, progress) = (ticket.clone(), jobs.clone(), progress.clone());
                spawn_storage_ticker(p_tick, d_tick, move |_, _| {
                    let held = jobs.lock().unwrap();
                    if current_move_holder(&held, &ticket, &progress) {
                        s_tick(Event::MoveProgressScoped(crate::odin_storage::MoveSnapshot::read(ticket.clone(), &progress)));
                    }
                });
            }
            #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
            spawn_storage_ticker(p_tick, d_tick, move |done_bytes, total_bytes| {
                s_tick(Event::MoveProgress { app_id, done_bytes, total_bytes });
            });
            let (jobs2, sink2) = (jobs.clone(), sink.clone());
            tokio::task::spawn_blocking(move || {
                #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                let result = (|| {
                    let _cloud = storage_permit(owner, app_id, Some(&game.install_dir))?;
                    crate::odin_storage::run(selection, &game, &dest_library, &progress)
                })();
                #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
                let result = local::manage::move_game(&game, &dest_library, &progress);
                done.store(true, std::sync::atomic::Ordering::Relaxed);
                #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
                {
                    jobs2.lock().unwrap().moving.remove(&app_id);
                    sink2(Event::MoveFinished { app_id, result });
                }
                #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                {
                    let mut held = jobs2.lock().unwrap();
                    if matches_move_holder(&held, &ticket, &progress) {
                        if let Some(snapshot) =
                            current_move_terminal(&held, &ticket, &progress, result.as_ref().err())
                        {
                            let result = result.map_err(crate::odin_storage::MoveFailure::into_message);
                            sink2(Event::MoveTerminal { snapshot, result: result.clone() });
                            // Retain the existing completion/rescan path, but
                            // only for the originating authenticated holder.
                            sink2(Event::MoveFinished { app_id, result });
                        }
                        held.move_tickets.remove(&app_id);
                        held.moving.remove(&app_id);
                    }
                }
            });
            None
        }
        Command::CancelMove { app_id } => {
            let held = jobs.lock().unwrap();
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            if held.move_tickets.contains_key(&app_id) { return None; }
            if let Some(p) = held.moving.get(&app_id) {
                p.cancel.store(true, std::sync::atomic::Ordering::Relaxed);
            }
            None
        }
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        Command::CancelMoveScoped { ticket } => {
            let held = jobs.lock().unwrap();
            if owner == Some(ticket.owner()) && login_epoch == ticket.login_epoch()
                && let Some((_, progress)) = held.move_tickets.get(&ticket.app())
                && current_move_holder(&held, &ticket, progress)
                && progress.request_move_cancel() {
                sink(Event::MoveProgressScoped(crate::odin_storage::MoveSnapshot::read(ticket, progress)));
            }
            None
        }
        Command::BackupGame {
            game, dest_dir,
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            selection,
        } => {
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            if jobs.lock().unwrap().backing_up.contains_key(&game.app_id) {
                return None;
            }
            let app_id = game.app_id;
            if is_running(app_id) {
                sink(Event::BackupFinished { app_id, result: Err("Close the game before backing it up.".into()) });
                return None;
            }
            if is_downloading(app_id) {
                sink(Event::BackupFinished { app_id, result: Err("Wait for the download to finish before backing up this game.".into()) });
                return None;
            }
            if is_verifying(app_id) || storage_busy(jobs, app_id) {
                sink(Event::BackupFinished { app_id, result: Err("Another file operation is already in progress for this game.".into()) });
                return None;
            }
            let progress = std::sync::Arc::new(local::manage::Progress::default());
            progress.total_bytes.store(game.size_on_disk.max(1), std::sync::atomic::Ordering::Relaxed);
            jobs.lock().unwrap().backing_up.insert(app_id, progress.clone());
            sink(Event::BackupProgress { app_id, done_bytes: 0, total_bytes: game.size_on_disk.max(1) });
            let done = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
            let (p_tick, d_tick, s_tick) = (progress.clone(), done.clone(), sink.clone());
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            let gate = std::sync::Arc::new(std::sync::Mutex::new(()));
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            let (tick_gate, tick_done) = (gate.clone(), done.clone());
            spawn_storage_ticker(p_tick, d_tick, move |done_bytes, total_bytes| {
                #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                let _order = tick_gate.lock().unwrap();
                #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                if tick_done.load(std::sync::atomic::Ordering::Relaxed) { return; }
                s_tick(Event::BackupProgress { app_id, done_bytes, total_bytes });
            });
            let (jobs2, sink2) = (jobs.clone(), sink.clone());
            tokio::task::spawn_blocking(move || {
                #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                let result = (|| {
                    let _cloud = storage_permit(owner, app_id, None)?;
                    let _writer = crate::download::odin::reserve_library(&selection.0).map_err(|e| e.to_string())?;
                    local::manage::backup_selected(&game, &dest_dir, &progress, &selection.0, &selection.1)
                })();
                #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
                let result = local::manage::backup_game(&game, &dest_dir, &progress);
                #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                let _order = gate.lock().unwrap();
                done.store(true, std::sync::atomic::Ordering::Relaxed);
                #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
                jobs2.lock().unwrap().backing_up.remove(&app_id);
                sink2(Event::BackupFinished { app_id, result });
                #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                jobs2.lock().unwrap().backing_up.remove(&app_id);
            });
            None
        }
        Command::CancelBackup { app_id } => {
            if let Some(p) = jobs.lock().unwrap().backing_up.get(&app_id) {
                p.cancel.store(true, std::sync::atomic::Ordering::Relaxed);
            }
            None
        }
        Command::RestoreGame {
            backup_dir, dest_library,
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            selection,
        } => {
            if jobs.lock().unwrap().restoring.is_some() {
                #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
                sink(Event::RestoreFinished { result: Err("Another backup restore is already in progress.".into()) });
                return None;
            }
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            let (target, info) = selection;
            #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
            let info = match local::manage::inspect_backup(&backup_dir) {
                Ok(i) => i,
                Err(e) => {
                    sink(Event::RestoreFinished { result: Err(e) });
                    return None;
                }
            };
            let app_id = info.app_id;
            if is_running(app_id) {
                sink(Event::RestoreFinished { result: Err("Close the game before restoring a backup for it.".into()) });
                return None;
            }
            if is_downloading(app_id) {
                sink(Event::RestoreFinished { result: Err("Wait for the download to finish before restoring a backup for this game.".into()) });
                return None;
            }
            if is_verifying(app_id) || storage_busy(jobs, app_id) {
                sink(Event::RestoreFinished { result: Err("Another file operation is already in progress for this game.".into()) });
                return None;
            }
            let progress = std::sync::Arc::new(local::manage::Progress::default());
            progress.total_bytes.store(info.total_bytes.max(1), std::sync::atomic::Ordering::Relaxed);
            jobs.lock().unwrap().restoring = Some((app_id, progress.clone()));
            let name = info.name.clone();
            sink(Event::RestoreProgress { app_id, name: name.clone(), done_bytes: 0, total_bytes: info.total_bytes.max(1) });
            let done = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
            let (p_tick, d_tick, s_tick, n_tick) = (progress.clone(), done.clone(), sink.clone(), name);
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            let gate = std::sync::Arc::new(std::sync::Mutex::new(()));
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            let (tick_gate, tick_done) = (gate.clone(), done.clone());
            spawn_storage_ticker(p_tick, d_tick, move |done_bytes, total_bytes| {
                #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                let _order = tick_gate.lock().unwrap();
                #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                if tick_done.load(std::sync::atomic::Ordering::Relaxed) { return; }
                s_tick(Event::RestoreProgress { app_id, name: n_tick.clone(), done_bytes, total_bytes });
            });
            let (jobs2, sink2) = (jobs.clone(), sink.clone());
            tokio::task::spawn_blocking(move || {
                #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                let result = (|| {
                    let _cloud = storage_permit(owner, app_id, None)?;
                    let _writer = crate::download::odin::reserve_library(&target).map_err(|e| e.to_string())?;
                    local::manage::restore_selected(&backup_dir, &dest_library, &progress, &info, &target)
                })();
                #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
                let result = local::manage::restore_game(&backup_dir, &dest_library, &progress);
                #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                let _order = gate.lock().unwrap();
                done.store(true, std::sync::atomic::Ordering::Relaxed);
                #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
                { jobs2.lock().unwrap().restoring = None; }
                sink2(Event::RestoreFinished { result });
                #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                { jobs2.lock().unwrap().restoring = None; }
            });
            None
        }
        Command::CancelRestore => {
            if let Some((_, p)) = &jobs.lock().unwrap().restoring {
                p.cancel.store(true, std::sync::atomic::Ordering::Relaxed);
            }
            None
        }
        other => Some(other),
    }
}

fn forget_account_storage(account: &str) {
    if store::qa_transfers_active() { return; }
    let owner = store::find(account).map(|a| a.steam_id).unwrap_or(0);
    store::remove(account);
    if owner != 0 {
        offline::clear_ephemeral(owner);
        let aliased = store::load()
            .iter()
            .any(|a| model::steam_id_to_account(a.steam_id) == model::steam_id_to_account(owner));
        if !aliased {
            let _ = offline::purge_account(owner);
            let _ = std::fs::remove_file(store::config_dir().join(format!("downloads-{owner}.json")));
        }
    }
}

pub(super) async fn run(rx: mpsc::UnboundedReceiver<Queued>, sink: Sink, cloud: CloudInbox, voice_rooms: crate::VoiceRooms) {
    let mut cmds = Cmds { rx, auto_downloads: true, remember_login: true, cloud, voice_rooms, deferred: Default::default() };
    // A login command that arrived while another login was waiting.
    let mut next: Option<Command> = None;
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    let mut storage_floor = 0;
    let storage: SharedStorageJobs = Default::default();
    loop {
        let (cmd, auto_connect) = match next.take() {
            Some(c) => (c, false),
            None => match cmds.recv().await {
                #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                Some(c) if matches!(c.command, Command::MoveGame { .. } | Command::CancelMove { .. } | Command::CancelMoveScoped { .. }
                    | Command::VerifyGame { .. } | Command::CancelVerify { .. }
                    | Command::VerifyGameScoped { .. } | Command::CancelVerifyScoped { .. }
                    | Command::BackupGame { .. } | Command::CancelBackup { .. }
                    | Command::RestoreGame { .. } | Command::CancelRestore) && c.issued <= storage_floor => continue,
                Some(c) => (c.command, c.auto_connect),
                None => return,
            },
        };
        let Some(cmd) = handle_storage_command(
            cmd,
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            None,
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            0,
            &storage, |_| false, |_| false, |_| false, &sink) else {
            continue;
        };
        let login = match cmd {
            Command::LoginPassword { account, password } => Login::Password { account, password },
            Command::LoginQr => Login::Qr,
            Command::CancelLogin => {
                // A network error may already be in the UI queue.
                sink(Event::LoginCancelled);
                continue;
            }
            Command::LoginSaved { account } => match store::credentials(&account) {
                // No token in the credential store (none on this system, or
                // it was cleared): the password is needed again.
                Some(saved) if saved.refresh_token.is_empty() => {
                    sink(Event::LoginFailed(format!("The saved sign-in for {account} isn't available. Sign in with your password.")));
                    continue;
                }
                Some(saved) => Login::Saved { account: saved, auto_connect },
                None => {
                    sink(Event::LoginFailed(format!("No saved login for {account}")));
                    continue;
                }
            },
            Command::StartOffline { account } => match store::credentials(&account) {
                Some(saved) => Login::Offline(saved),
                None => {
                    sink(Event::LoginFailed(format!("No saved login for {account}")));
                    continue;
                }
            },
            Command::ForgetAccount { account } => {
                forget_account_storage(&account);
                continue;
            }
            // Signed out: do not dispatch any carried-over account command,
            // including device requests. A logged-in offline session handles
            // explicit account-independent device enumeration below.
            Command::Voice(_) | Command::VoiceScoped(..) | Command::VoiceSessionScoped(..) | Command::VoiceRoomJoinScoped(_) => continue,
            Command::PrivateApps(request) => { request.reject(); continue; }
            Command::NotificationPreferences(request) => {
                request.reject();
                continue;
            }
            Command::WorkshopFavorite(request) => { request.reject(); continue; }
            Command::WorkshopVote(request) => { request.reject(); continue; }
            Command::DiscoveryPreferences { reply, .. } => {
                reply.reject(discovery_preferences::EXPIRED);
                continue;
            }
            Command::CompatibilityFeedback(work) => { work.reject(); continue; }
            Command::StoreAccountPreferences { reply, .. } => {
                reply.reject(discovery_preferences::EXPIRED);
                continue;
            }
            Command::PeerContentSettings(request) => {
                request.reject(crate::peer_content::PeerContentReason::SessionChanged);
                continue;
            }
            Command::CheckAppBeta(request) => {
                request.reject(crate::AppBetaResult::SessionChanged);
                continue;
            }
            Command::GoOnlineScoped(request) => {
                request.finish(crate::GoOnlineResult::Replaced);
                continue;
            }
            Command::GroupScoped(request) => { request.control.revoke(); continue; }
            Command::PostStatusScoped(request) => {
                request.control.revoke();
                continue;
            }
            Command::VerifyGameScoped { request } => {
                reject_integrity_verify(&sink, request, "The originating verification login has ended.");
                continue;
            }
            _ => continue,
        };
        // A saved login that can't reach Steam isn't a failed login: offer
        // offline mode instead, like Steam's "Connection error" window.
        let saved = match &login {
            Login::Saved { account, .. } => Some(account.clone()),
            _ => None,
        };
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        let login_attempt = next_launch_epoch();
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        sink(Event::ConnectingScoped { attempt: login_attempt });
        #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
        sink(Event::Connecting);
        let outcome = session(login, &mut cmds, &sink, &mut next, &storage).await;
        cmds.deferred.clear();
        cmds.remember_login = true;
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        {
            storage_floor = crate::download::held::ticket();
            let jobs = storage.lock().unwrap();
            for job in jobs.moving.values() {
                job.request_move_cancel();
            }
            for active in jobs.backing_up.values().chain(jobs.restoring.iter().map(|(_, p)| p)) {
                active.cancel.store(true, std::sync::atomic::Ordering::Relaxed);
            }
        }
        match outcome {
            Ok(reason) => sink(Event::LoggedOut { reason }),
            Err(_) if cmds.rx.is_closed() => return,
            Err(_) if next.is_some() => {} // cancelled or replaced; dispatch the queued command above
            Err(e) if saved.is_some() && is_network(&e) => {
                let Some(a) = saved else { continue };
                tracing::warn!("saved sign-in could not reach Steam");
                let offline_ready = offline::load_account_for(a.steam_id, &a.account_name).is_some();
                #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                sink(Event::ConnectionErrorScoped {
                    attempt: login_attempt,
                    account: a.account_name,
                    message: format_connection_error(&e),
                    offline_ready,
                });
                #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
                sink(Event::ConnectionError {
                    account: a.account_name,
                    message: format_connection_error(&e),
                    offline_ready,
                });
            }
            Err(e) => sink(Event::LoginFailed(format_connection_error(&e))),
        }
    }
}

/// Bounded retry budget for initial saved-account auto-connect when Wi-Fi/DNS
/// or NTP clock sync (`chronyd` on ARM64 handhelds without persisted RTC)
/// finishes coming up a few seconds after Aurora starts on a cold boot.
const INITIAL_CONNECT_BUDGET: Duration = Duration::from_secs(25);
const INITIAL_CONNECT_BACKOFFS: &[Duration] = &[
    Duration::from_millis(1500),
    Duration::from_millis(2000),
    Duration::from_millis(3000),
];
const MAX_INITIAL_CONNECT_RETRIES: usize = 8;

/// Deterministic diagnostic marker prepended to TLS certificate clock-skew
/// connection failures so UI layers can reliably detect cold-boot clock skew.
pub const TLS_CLOCK_SKEW_MARKER: &str = "[clock_skew:CERT_NOT_YET_VALID]";

/// Returns `true` when an error message indicates a TLS certificate failure
/// likely caused by an unsynced cold-boot system clock (`CERT_NOT_YET_VALID`).
pub fn is_tls_clock_skew_error(msg: &str) -> bool {
    is_transient_boot_tls_clock_message(msg)
}

fn is_transient_boot_tls_clock_message(msg: &str) -> bool {
    let lower = msg.to_ascii_lowercase();
    [
        "certificate verify failed",
        "tls_post_process_server_certificate",
        "certificate is not yet valid",
        "certificate has expired",
        "notyetvalid",
        "cert_not_yet_valid",
        "not valid yet",
        "clock_skew",
    ]
    .into_iter()
    .any(|needle| lower.contains(needle))
}

fn error_has_tls_clock_skew(err: &Error) -> bool {
    if is_transient_boot_tls_clock_message(&err.to_string()) {
        return true;
    }
    let mut cur: Option<&(dyn std::error::Error + 'static)> = match err {
        Error::Net(net::Error::Io(e)) => Some(e),
        Error::Net(net::Error::Http(e)) => Some(e),
        Error::Net(net::Error::WebSocket(e)) => Some(e),
        _ => None,
    };
    while let Some(source) = cur {
        if is_transient_boot_tls_clock_message(&source.to_string()) {
            return true;
        }
        cur = source.source();
    }
    false
}

fn format_connection_error(err: &Error) -> String {
    let raw = err.to_string();
    if error_has_tls_clock_skew(err)
        && !raw.contains("CERT_NOT_YET_VALID")
        && !raw.contains("clock_skew")
    {
        format!("{TLS_CLOCK_SKEW_MARKER} {raw}")
    } else {
        raw
    }
}

fn is_transient_dns_or_network_message(msg: &str) -> bool {
    let lower = msg.to_ascii_lowercase();
    [
        "failed to lookup address information",
        "no address associated with hostname",
        "temporary failure in name resolution",
        "name or service not known",
        "nodename nor servname provided",
        "no such host is known",
        "dns error",
        "network is unreachable",
        "network is down",
        "host is unreachable",
        "no route to host",
        "cannot assign requested address",
    ]
    .into_iter()
    .any(|needle| lower.contains(needle))
}

fn is_transient_boot_io_error(e: &std::io::Error) -> bool {
    use std::io::ErrorKind;
    matches!(
        e.kind(),
        ErrorKind::TimedOut
            | ErrorKind::ConnectionRefused
            | ErrorKind::ConnectionReset
            | ErrorKind::ConnectionAborted
            | ErrorKind::NotConnected
            | ErrorKind::AddrNotAvailable
            | ErrorKind::WouldBlock
            | ErrorKind::Interrupted
            | ErrorKind::NetworkUnreachable
            | ErrorKind::HostUnreachable
            | ErrorKind::NetworkDown
    ) || is_transient_dns_or_network_message(&e.to_string())
        || is_transient_boot_tls_clock_message(&e.to_string())
}

fn error_chain_has_transient_io(err: &(dyn std::error::Error + 'static)) -> bool {
    let mut cur = err.source();
    while let Some(source) = cur {
        if let Some(io_err) = source.downcast_ref::<std::io::Error>() {
            return is_transient_boot_io_error(io_err);
        }
        if is_transient_boot_tls_clock_message(&source.to_string()) {
            return true;
        }
        cur = source.source();
    }
    false
}

fn is_transient_boot_net_error(e: &net::Error) -> bool {
    use net::ErrorClass;
    use std::io::ErrorKind;

    // A connect error alone is not a transient failure. In particular, an
    // opaque TLS error or generic clock/certificate text does not justify
    // advancing a round. Prefer the existing typed transport/rejection split.
    let terminal_cause = |mut error: &(dyn std::error::Error + 'static)| {
        loop {
            if is_transient_boot_tls_clock_message(&error.to_string())
                || error.downcast_ref::<std::io::Error>().is_some_and(|io| matches!(
                    io.kind(), ErrorKind::InvalidData | ErrorKind::InvalidInput
                        | ErrorKind::PermissionDenied | ErrorKind::Unsupported,
                ))
            {
                return true;
            }
            let Some(source) = error.source() else { return false };
            error = source;
        }
    };

    match e {
        net::Error::NoServers | net::Error::Timeout | net::Error::Disconnected => true,
        net::Error::Io(io_err) => !terminal_cause(io_err) && is_transient_boot_io_error(io_err),
        net::Error::Http(http_err) => {
            http_err.status().is_none()
                && !terminal_cause(http_err)
                && (http_err.is_timeout() || error_chain_has_transient_io(http_err))
        }
        net::Error::WebSocket(ws_err) => {
            matches!(e.classify(), ErrorClass::Timeout | ErrorClass::TransportDrop)
                && !terminal_cause(ws_err)
                && error_chain_has_transient_io(ws_err)
        }
        net::Error::Decode(_) | net::Error::Truncated | net::Error::EResult(_, _) => false,
    }
}

/// Only transient cold-boot transport/DNS failures may retry during initial
/// auto-connect. Auth rejections, protocol errors, and cancellations never retry.
fn is_transient_boot_connect_error(e: &Error) -> bool {
    match e {
        Error::Net(net_err) => is_transient_boot_net_error(net_err),
        Error::Auth(_) | Error::Other(_) => false,
    }
}

#[derive(Clone, Debug)]
struct InitialConnectRetry {
    deadline: tokio::time::Instant,
    backoffs: &'static [Duration],
    max_retries: usize,
    attempt: usize,
}

impl InitialConnectRetry {
    fn new(now: tokio::time::Instant) -> Self {
        Self::with_schedule(now, INITIAL_CONNECT_BUDGET, INITIAL_CONNECT_BACKOFFS, MAX_INITIAL_CONNECT_RETRIES)
    }

    fn with_schedule(
        now: tokio::time::Instant,
        budget: Duration,
        backoffs: &'static [Duration],
        max_retries: usize,
    ) -> Self {
        Self { deadline: now + budget, backoffs, max_retries, attempt: 0 }
    }

    fn next_delay(&mut self, err: &Error, now: tokio::time::Instant) -> Option<Duration> {
        if self.attempt >= self.max_retries || !is_transient_boot_connect_error(err) {
            return None;
        }
        let remaining = self.deadline.checked_duration_since(now)?;
        let step = self
            .backoffs
            .get(self.attempt)
            .or_else(|| self.backoffs.last())
            .copied()
            .unwrap_or(Duration::from_secs(2));
        if remaining < step {
            return None;
        }
        self.attempt += 1;
        Some(step)
    }
}

/// Minimum wall-clock step (in seconds) considered a cold-boot RTC/NTP jump
/// (such as Odin 3's `Oct 18 08:00` built-in epoch advancing to real network
/// time via `chronyd`) that should immediately cancel any long TLS-failure
/// reconnect backoff.
pub const CLOCK_STEP_THRESHOLD_SECS: i64 = 60;

static CLOCK_STEP_TX: std::sync::LazyLock<tokio::sync::watch::Sender<u64>> =
    std::sync::LazyLock::new(|| tokio::sync::watch::channel(0u64).0);

fn subscribe_clock_step() -> tokio::sync::watch::Receiver<u64> {
    CLOCK_STEP_TX.subscribe()
}

fn notify_clock_stepped_on(tx: &tokio::sync::watch::Sender<u64>, delta_secs: i64) -> bool {
    if delta_secs.abs() <= CLOCK_STEP_THRESHOLD_SECS {
        return false;
    }
    tx.send_modify(|epoch| *epoch = epoch.wrapping_add(1));
    true
}

/// Notify the Steam CM session loop that the system wall clock stepped by
/// `delta_secs` (e.g. `chronyd` stepping Odin 3's cold-boot `Oct 18 08:00`
/// clock forward to real network time). When `delta_secs.abs() > 60`, any
/// active reconnect backoff timer is cancelled immediately so Steam CM
/// reconnects seamlessly without waiting out a long TLS-failure backoff.
#[allow(dead_code)]
pub fn notify_clock_stepped(delta_secs: i64) -> bool {
    notify_clock_stepped_on(&CLOCK_STEP_TX, delta_secs)
}

#[derive(Debug, Clone, Copy)]
struct ClockJumpMonitor {
    last_mono: tokio::time::Instant,
    last_wall: std::time::SystemTime,
}

impl ClockJumpMonitor {
    fn now() -> Self {
        Self::at(tokio::time::Instant::now(), std::time::SystemTime::now())
    }

    fn at(mono: tokio::time::Instant, wall: std::time::SystemTime) -> Self {
        Self { last_mono: mono, last_wall: wall }
    }

    /// Compare elapsed wall-clock time against elapsed monotonic time.
    /// Returns `Some(delta_secs)` when the wall clock stepped by more than
    /// [`CLOCK_STEP_THRESHOLD_SECS`].
    fn detect_jump_secs(
        &mut self,
        now_mono: tokio::time::Instant,
        now_wall: std::time::SystemTime,
    ) -> Option<i64> {
        let mono_secs = now_mono.saturating_duration_since(self.last_mono).as_secs();
        let wall_signed: i128 = match now_wall.duration_since(self.last_wall) {
            Ok(d) => d.as_secs() as i128,
            Err(e) => -(e.duration().as_secs() as i128),
        };
        self.last_mono = now_mono;
        self.last_wall = now_wall;
        let jump = wall_signed - (mono_secs as i128);
        let jump_i64 = jump.clamp(i64::MIN as i128, i64::MAX as i128) as i64;
        (jump_i64.abs() > CLOCK_STEP_THRESHOLD_SECS).then_some(jump_i64)
    }

    fn poll_jump_secs(&mut self) -> Option<i64> {
        self.detect_jump_secs(tokio::time::Instant::now(), std::time::SystemTime::now())
    }
}

async fn connect_with_boot_retry<T, F, Fut>(
    cmds: &mut Cmds,
    next: &mut Option<Command>,
    retry: &mut InitialConnectRetry,
    connect: F,
) -> Result<T, Error>
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = Result<T, Error>>,
{
    connect_with_boot_retry_with_clock(cmds, next, retry, subscribe_clock_step(), connect).await
}

async fn connect_with_boot_retry_with_clock<T, F, Fut>(
    cmds: &mut Cmds,
    next: &mut Option<Command>,
    retry: &mut InitialConnectRetry,
    mut clock_rx: tokio::sync::watch::Receiver<u64>,
    mut connect: F,
) -> Result<T, Error>
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = Result<T, Error>>,
{
    loop {
        let deadline = retry.deadline;
        // Keep the same absolute budget for discovery, dials and backoff.
        // login_wait still checks commands before polling a dial or timer.
        let step = async {
            if tokio::time::Instant::now() >= deadline {
                return Err(net::Error::Timeout.into());
            }
            tokio::select! {
                biased;
                _ = tokio::time::sleep_until(deadline) => Err(net::Error::Timeout.into()),
                result = connect() => result,
            }
        };
        match cmds.login_wait(next, step).await? {
            Ok(conn) => return Ok(conn),
            Err(err) => {
                let now = tokio::time::Instant::now();
                let Some(delay) = retry.next_delay(&err, now) else {
                    return Err(err);
                };
                tracing::info!(
                    attempt = retry.attempt,
                    delay_ms = delay.as_millis() as u64,
                    "initial auto-connect hit transient network/DNS error; retrying"
                );
                let wait_step = async {
                    tokio::select! {
                        _ = tokio::time::sleep_until(now + delay) => false,
                        res = clock_rx.changed() => res.is_ok(),
                    }
                };
                if cmds.login_wait(next, wait_step).await? {
                    tracing::info!("system clock stepped during initial auto-connect; retrying immediately");
                }
            }
        }
    }
}

#[cfg(test)]
mod initial_connect_retry_tests {
    use super::*;
    use std::io::ErrorKind;

    fn test_commands() -> (mpsc::UnboundedSender<Queued>, Cmds) {
        let (tx, rx) = mpsc::unbounded_channel();
        (tx, Cmds { rx, cloud: CloudInbox::default(), voice_rooms: Default::default(), auto_downloads: true, remember_login: true, deferred: Default::default() })
    }

    fn dns_lookup_error() -> Error {
        Error::Net(net::Error::Io(std::io::Error::new(
            ErrorKind::Other,
            "failed to lookup address information: No address associated with hostname",
        )))
    }

    #[test]
    fn transient_dns_and_network_errors_are_classified_for_boot_retry() {
        assert!(is_transient_dns_or_network_message(
            "IO error: failed to lookup address information: No address associated with hostname"
        ));
        assert!(is_transient_dns_or_network_message(
            "failed to lookup address information: Temporary failure in name resolution"
        ));
        assert!(is_transient_dns_or_network_message("Name or service not known"));
        assert!(is_transient_dns_or_network_message("No such host is known"));
        assert!(is_transient_boot_connect_error(&dns_lookup_error()));
        for kind in [
            ErrorKind::NetworkUnreachable,
            ErrorKind::HostUnreachable,
            ErrorKind::NetworkDown,
            ErrorKind::TimedOut,
            ErrorKind::ConnectionRefused,
        ] {
            let err = Error::Net(net::Error::Io(std::io::Error::new(kind, "transient")));
            assert!(is_transient_boot_connect_error(&err), "expected {kind:?} to be retryable");
        }
        assert!(is_transient_boot_connect_error(&Error::Net(net::Error::Timeout)));
        assert!(is_transient_boot_connect_error(&Error::Net(net::Error::NoServers)));
        assert!(is_transient_boot_connect_error(&Error::Net(net::Error::Disconnected)));
    }

    #[test]
    fn non_transient_auth_and_protocol_errors_never_retry() {
        for code in [
            eresult::ACCESS_DENIED,
            eresult::INVALID_PASSWORD,
            eresult::EXPIRED,
            eresult::ACCOUNT_LOGON_DENIED,
            eresult::RATE_LIMIT_EXCEEDED,
            eresult::LOGIN_THROTTLED,
        ] {
            let err = Error::Net(net::Error::EResult(code, String::new()));
            assert!(!is_transient_boot_connect_error(&err), "expected EResult {code} not to retry");
        }
        assert!(!is_transient_boot_connect_error(&Error::Net(net::Error::Truncated)));
        assert!(!is_transient_boot_connect_error(&Error::Net(net::Error::Io(
            std::io::Error::new(ErrorKind::PermissionDenied, "permission denied"),
        ))));
        assert!(!is_transient_boot_connect_error(&Error::Auth(auth::Error::BadKey)));
        assert!(!is_transient_boot_connect_error(&Error::Auth(auth::Error::Crypto("invalid key".into()))));
        assert!(!is_transient_boot_connect_error(&Error::Auth(auth::Error::Net(net::Error::Timeout))));
        assert!(!is_transient_boot_connect_error(&Error::Other("Login cancelled".into())));
        assert!(!is_transient_boot_connect_error(&Error::Other(
            "The saved sign-in for alice isn't available. Sign in with your password.".into()
        )));
    }

    #[test]
    fn retry_schedule_uses_short_backoff_and_exhausts_budget() {
        let start = tokio::time::Instant::now();
        let mut retry = InitialConnectRetry::new(start);
        let dns = dns_lookup_error();

        let expected = [
            Duration::from_millis(1500),
            Duration::from_millis(2000),
            Duration::from_millis(3000),
            Duration::from_millis(3000),
            Duration::from_millis(3000),
            Duration::from_millis(3000),
            Duration::from_millis(3000),
            Duration::from_millis(3000),
        ];
        let mut elapsed = Duration::ZERO;
        for step in expected {
            assert_eq!(retry.next_delay(&dns, start + elapsed), Some(step));
            elapsed += step;
        }
        assert_eq!(elapsed, Duration::from_millis(21_500));
        // Retry count cap reached -> exhausted.
        assert_eq!(retry.next_delay(&dns, start + elapsed), None);

        // Time budget also bounds retries when an attempt itself was slow.
        let mut slow = InitialConnectRetry::new(start);
        assert_eq!(slow.next_delay(&dns, start + Duration::from_secs(23)), Some(Duration::from_millis(1500)));
        assert_eq!(slow.next_delay(&dns, start + Duration::from_millis(24_500)), None);

        // Certificate/name/protocol failures cannot be converted to a retry
        // just because a wrapper contains a clock or transient network phrase.
        let mut tls_retry = InitialConnectRetry::new(start);
        for (kind, detail) in [
            (ErrorKind::Other, "TLS error: certificate verify failed: certificate is not yet valid"),
            (ErrorKind::InvalidData, "hostname mismatch: temporary failure in name resolution"),
            (ErrorKind::InvalidData, "malformed upgrade: no route to host"),
        ] {
            let rejection = Error::Net(net::Error::Io(std::io::Error::new(kind, detail)));
            assert!(!is_transient_boot_connect_error(&rejection));
            assert_eq!(tls_retry.next_delay(&rejection, start), None);
        }
        assert_eq!(tls_retry.attempt, 0);

        // Non-transient error does not retry or consume attempts.
        let mut auth_check = InitialConnectRetry::new(start);
        let denied = Error::Net(net::Error::EResult(eresult::ACCESS_DENIED, String::new()));
        assert_eq!(auth_check.next_delay(&denied, start), None);
        assert_eq!(auth_check.attempt, 0);
    }

    #[test]
    fn async_boot_retry_recovers_from_transient_dns_error() {
        let rt = tokio::runtime::Builder::new_current_thread().enable_time().build().unwrap();
        rt.block_on(async {
            let (_tx, mut cmds) = test_commands();
            let mut next = None;
            const DELAYS: &[Duration] = &[Duration::from_millis(5), Duration::from_millis(10)];
            let mut retry = InitialConnectRetry::with_schedule(
                tokio::time::Instant::now(),
                Duration::from_secs(2),
                DELAYS,
                5,
            );
            let mut attempts = 0usize;
            let connected = connect_with_boot_retry(&mut cmds, &mut next, &mut retry, || {
                attempts += 1;
                if attempts < 3 {
                    std::future::ready(Err(dns_lookup_error()))
                } else {
                    std::future::ready(Ok("connected"))
                }
            })
            .await
            .expect("should recover once DNS comes up");
            assert_eq!(connected, "connected");
            assert_eq!(attempts, 3);
            assert!(next.is_none());
        });
    }

    #[test]
    fn async_boot_retry_exhausts_budget_and_returns_last_network_error() {
        let rt = tokio::runtime::Builder::new_current_thread().enable_time().build().unwrap();
        rt.block_on(async {
            let (_tx, mut cmds) = test_commands();
            let mut next = None;
            const DELAYS: &[Duration] = &[Duration::from_millis(5), Duration::from_millis(5)];
            let mut retry = InitialConnectRetry::with_schedule(
                tokio::time::Instant::now(),
                Duration::from_secs(2),
                DELAYS,
                3,
            );
            let mut attempts = 0usize;
            let err = connect_with_boot_retry(&mut cmds, &mut next, &mut retry, || {
                attempts += 1;
                std::future::ready(Err::<(), Error>(dns_lookup_error()))
            })
            .await
            .unwrap_err();
            // 1 initial attempt + 3 bounded retries = 4 total attempts.
            assert_eq!(attempts, 4);
            assert!(is_network(&err));
            assert!(err.to_string().contains("No address associated with hostname"));
            assert!(next.is_none());
        });
    }

    #[tokio::test]
    async fn boot_transport_timeout_reaches_the_next_bounded_candidate_round() {
        let (_tx, mut cmds) = test_commands();
        let mut next = None;
        const DELAYS: &[Duration] = &[Duration::from_millis(5)];
        let mut retry = InitialConnectRetry::with_schedule(
            tokio::time::Instant::now(), Duration::from_secs(2), DELAYS, 3,
        );
        let exhausted = ["a", "b", "c", "d"].map(String::from);
        let tail = ["e", "f"].map(String::from);
        let attempted = std::cell::RefCell::new(Vec::new());
        let mut rounds = 0;
        let winner = connect_with_boot_retry(&mut cmds, &mut next, &mut retry, || {
            let candidates = if rounds == 0 { exhausted.as_slice() } else { tail.as_slice() };
            let attempted = &attempted;
            rounds += 1;
            async move {
                first_cm(candidates, Duration::ZERO, |candidate| {
                    attempted.borrow_mut().push(candidate.to_owned());
                    std::future::ready(if candidate == "e" { Ok(()) } else { Err(net::Error::Timeout) })
                }).await.map_err(Error::from)
            }
        }).await;
        assert!(winner.is_ok());
        assert_eq!(rounds, 2);
        assert_eq!(attempted.into_inner(), ["a", "b", "c", "d", "e"].map(String::from));
        assert!(next.is_none());
    }

    #[tokio::test]
    async fn boot_budget_cancels_an_inflight_transport() {
        use std::cell::Cell;
        struct Dropped<'a>(&'a Cell<usize>);
        impl Drop for Dropped<'_> {
            fn drop(&mut self) { self.0.set(self.0.get() + 1); }
        }

        let (_tx, mut cmds) = test_commands();
        let mut next = None;
        const DELAYS: &[Duration] = &[Duration::from_millis(5)];
        let mut retry = InitialConnectRetry::with_schedule(
            tokio::time::Instant::now(), Duration::from_millis(100), DELAYS, 3,
        );
        let mut attempts = 0;
        let dropped = Cell::new(0);
        let result = tokio::time::timeout(Duration::from_secs(2),
            connect_with_boot_retry(&mut cmds, &mut next, &mut retry, || {
                attempts += 1;
                let guard = Dropped(&dropped);
                async move {
                    let _guard = guard;
                    std::future::pending::<Result<(), Error>>().await
                }
            }),
        ).await.expect("boot deadline must drop the pending transport");
        assert!(matches!(result, Err(Error::Net(net::Error::Timeout))));
        assert_eq!(attempts, 1);
        assert_eq!(dropped.get(), 1);
        assert_eq!(retry.attempt, 0);
        assert!(next.is_none());
    }

    #[tokio::test]
    async fn expired_boot_budget_does_not_start_transport_or_replace_queued_cancel() {
        for cancel in [false, true] {
            let (tx, mut cmds) = test_commands();
            let mut next = None;
            if cancel {
                assert!(tx.send(Queued::new(Command::CancelLogin, &cmds.cloud)).is_ok());
            }
            let mut retry = InitialConnectRetry::with_schedule(
                tokio::time::Instant::now(), Duration::ZERO, &[], 3,
            );
            let result = connect_with_boot_retry(
                &mut cmds, &mut next, &mut retry,
                || -> std::future::Ready<Result<(), Error>> {
                    panic!("expired or canceled budget must not invoke the dial")
                },
            ).await;
            if cancel {
                assert!(result.is_err());
                assert!(matches!(next, Some(Command::CancelLogin)));
            } else {
                assert!(matches!(result, Err(Error::Net(net::Error::Timeout))));
                assert!(next.is_none());
            }
        }
    }

    #[test]
    fn async_boot_retry_does_not_retry_auth_failure() {
        let rt = tokio::runtime::Builder::new_current_thread().enable_time().build().unwrap();
        rt.block_on(async {
            let makers: [fn() -> Error; 3] = [
                || Error::Net(net::Error::EResult(eresult::ACCESS_DENIED, String::new())),
                || Error::Net(net::Error::EResult(eresult::INVALID_PASSWORD, String::new())),
                || Error::Auth(auth::Error::BadKey),
            ];
            for make_err in makers {
                let (_tx, mut cmds) = test_commands();
                let mut next = None;
                const DELAYS: &[Duration] = &[Duration::from_millis(5)];
                let mut retry = InitialConnectRetry::with_schedule(
                    tokio::time::Instant::now(),
                    Duration::from_secs(10),
                    DELAYS,
                    5,
                );
                let mut attempts = 0usize;
                let err = connect_with_boot_retry(&mut cmds, &mut next, &mut retry, || {
                    attempts += 1;
                    std::future::ready(Err::<(), Error>(make_err()))
                })
                .await
                .unwrap_err();
                assert_eq!(attempts, 1, "auth failure must not retry: {err}");
                assert!(!is_network(&err));
            }
        });
    }

    #[test]
    fn async_boot_retry_interrupts_during_backoff_sleep_immediately() {
        let rt = tokio::runtime::Builder::new_current_thread().enable_time().build().unwrap();
        for interrupt in [
            Command::CancelLogin,
            Command::StartOffline { account: "alice".into() },
        ] {
            let is_cancel = matches!(interrupt, Command::CancelLogin);
            rt.block_on(async move {
                let (tx, mut cmds) = test_commands();
                let inbox = cmds.cloud.clone();
                let mut next = None;
                const DELAYS: &[Duration] = &[Duration::from_secs(30)];
                let mut retry = InitialConnectRetry::with_schedule(
                    tokio::time::Instant::now(),
                    Duration::from_secs(60),
                    DELAYS,
                    3,
                );
                let mut attempts = 0usize;
                let mut interrupt_slot = Some(interrupt);
                let result = tokio::time::timeout(
                    Duration::from_secs(1),
                    connect_with_boot_retry(&mut cmds, &mut next, &mut retry, || {
                        attempts += 1;
                        if let Some(cmd) = interrupt_slot.take() {
                            let tx2 = tx.clone();
                            let inbox2 = inbox.clone();
                            tokio::spawn(async move {
                                tokio::time::sleep(Duration::from_millis(20)).await;
                                let _ = tx2.send(Queued::new(cmd, &inbox2));
                            });
                        }
                        std::future::ready(Err::<(), Error>(dns_lookup_error()))
                    }),
                )
                .await
                .expect("interrupt must abort backoff sleep immediately");
                assert!(result.is_err());
                assert_eq!(attempts, 1);
                if is_cancel {
                    assert!(matches!(next, Some(Command::CancelLogin)));
                } else {
                    assert!(matches!(next, Some(Command::StartOffline { account }) if account == "alice"));
                }
            });
        }
    }
}

async fn connect_any() -> Result<(Connection, net::connection::Events), Error> {
    let round = net::directory::websocket_connect_round().await?;
    let result = first_cm(round.endpoints(), Duration::from_secs(1), Connection::connect).await;
    // Only an actually completed existing transport race may advance the
    // directory cursor. Cancel/replaced/offline drops this future and every
    // dial without consuming the round. Authentication remains exactly once
    // in the unchanged caller after a transport winner.
    round.complete(result.is_ok());
    result.map_err(Into::into)
}

// Race only the transport handshake. Login starts once, after the remaining
// futures have been dropped. Cancellation also drops every in-flight dial.
async fn first_cm<'a, T, F>(
    servers: &'a [String],
    stagger: Duration,
    dial: impl Fn(&'a str) -> F,
) -> Result<T, net::Error>
where
    F: std::future::Future<Output = Result<T, net::Error>>,
{
    use futures_util::{stream::FuturesUnordered, StreamExt};
    let mut pending = FuturesUnordered::new();
    // Directory selection already validates and deduplicates authorities;
    // defensively prevent exact duplicates in this bounded generic race too.
    let mut seen = std::collections::HashSet::new();
    let unique: Vec<_> = servers.iter().filter(|&server| !server.is_empty() && seen.insert(server.as_str()))
        .take(net::directory::MAX_CM_DIALS).collect();
    let mut servers = unique.into_iter();
    let mut last = net::Error::NoServers;
    loop {
        if let Some(server) = servers.next() {
            pending.push(tokio::time::timeout(Duration::from_secs(10), dial(server)));
        }
        let result = if servers.len() == 0 {
            pending.next().await
        } else {
            tokio::select! {
                biased;
                result = pending.next() => result,
                _ = tokio::time::sleep(stagger) => continue,
            }
        };
        let Some(result) = result else { return Err(last) };
        match result {
            Ok(Ok(c)) => return Ok(c),
            Ok(Err(e)) => {
                tracing::warn!("CM connection attempt failed");
                last = e;
            }
            Err(_) => {
                tracing::warn!("CM connection attempt timed out");
                last = net::Error::Timeout;
            }
        }
    }
}

#[cfg(test)]
mod cm_stagger_tests {
    use super::{first_cm, CloudInbox, Cmds, Command, Queued, mpsc};
    use std::{cell::{Cell, RefCell}, time::Duration};

    #[tokio::test]
    async fn two_stalled_handshakes_do_not_block_the_third() {
        let servers = ["a", "b", "c", "d"].map(String::from);
        let calls = Cell::new(0);
        let active = Cell::new(0);
        struct Guard<'a>(&'a Cell<usize>);
        impl Drop for Guard<'_> {
            fn drop(&mut self) { self.0.set(self.0.get() - 1); }
        }
        let race = first_cm(&servers, Duration::from_millis(5), |name| {
            calls.set(calls.get() + 1);
            let active = &active;
            async move {
                active.set(active.get() + 1);
                let _guard = Guard(active);
                if name != "c" { std::future::pending::<()>().await; }
                Ok(name)
            }
        });
        assert_eq!(tokio::time::timeout(Duration::from_secs(2), race).await.unwrap().unwrap(), "c");
        assert_eq!((calls.get(), active.get()), (3, 0));
    }

    #[tokio::test]
    async fn fast_success_stops_and_immediate_failures_keep_four_attempt_limit() {
        let servers = ["a", "b", "c", "d", "e"].map(String::from);
        for success in [true, false] {
            let calls = Cell::new(0);
            let race = first_cm(&servers, Duration::from_secs(10), |_| {
                calls.set(calls.get() + 1);
                std::future::ready(if success { Ok(()) } else { Err(net::Error::Timeout) })
            });
            let result = tokio::time::timeout(Duration::from_secs(2), race).await.unwrap();
            assert_eq!(result.is_ok(), success);
            assert_eq!(calls.get(), if success { 1 } else { 4 });
        }
        assert!(matches!(first_cm::<(), _>(&[], Duration::ZERO, |_| std::future::pending()).await,
                         Err(net::Error::NoServers)));
    }

    #[tokio::test]
    async fn w42_cm_deduplicated_fake_race_keeps_four_limit_and_next_wave_can_win() {
        let servers = ["a", "a", "b", "c", "d", "e", "f"].map(String::from);
        let dialed = RefCell::new(Vec::new());
        assert!(first_cm(&servers, Duration::ZERO, |name| {
            dialed.borrow_mut().push(name.to_owned());
            std::future::ready(Err::<(), _>(net::Error::Timeout))
        }).await.is_err());
        assert_eq!(dialed.into_inner(), ["a", "b", "c", "d"].map(String::from));
        // The next already-authorized wave can succeed on a candidate beyond
        // the old prefix with the same race and no additional login.
        let next = ["e", "f"].map(String::from);
        let calls = Cell::new(0);
        let selected = first_cm(&next, Duration::ZERO, |name| {
            calls.set(calls.get() + 1);
            std::future::ready(Ok(name))
        }).await.unwrap();
        assert_eq!(selected, "e");
        assert_eq!(calls.get(), 1);
    }

    #[tokio::test]
    async fn w42_cm_explicit_offline_and_cancel_drop_fake_transport_without_logging_in() {
        let servers = ["a", "b", "c", "d", "e"].map(String::from);
        for prequeued in [true, false] {
            let (tx, rx) = mpsc::unbounded_channel();
            let mut cmds = Cmds { rx, cloud: CloudInbox::default(), voice_rooms: Default::default(),
                auto_downloads: true, remember_login: true, deferred: Default::default() };
            let inbox = cmds.cloud.clone();
            let mut next = None;
            let called = Cell::new(0);
            let active = Cell::new(0);
            if prequeued {
                assert!(tx.send(Queued::new(Command::StartOffline { account: "fixture".into() }, &inbox)).is_ok());
            }
            struct Guard<'a>(&'a Cell<usize>);
            impl Drop for Guard<'_> {
                fn drop(&mut self) { self.0.set(self.0.get() - 1); }
            }
            let race = first_cm(&servers, Duration::from_secs(30), |_| {
                called.set(called.get() + 1);
                if !prequeued && called.get() == 1 {
                    assert!(tx.send(Queued::new(Command::CancelLogin, &inbox)).is_ok());
                }
                let active = &active;
                async move {
                    active.set(active.get() + 1);
                    let _guard = Guard(active);
                    std::future::pending::<Result<(), net::Error>>().await
                }
            });
            let result = tokio::time::timeout(Duration::from_secs(1), cmds.login_wait(&mut next, race))
                .await.expect("explicit command must win, not the 30s stagger");
            assert!(result.is_err());
            assert_eq!(active.get(), 0);
            if prequeued {
                assert_eq!(called.get(), 0);
                assert!(matches!(next, Some(Command::StartOffline { account }) if account == "fixture"));
            } else {
                assert_eq!(called.get(), 1);
                assert!(matches!(next, Some(Command::CancelLogin)));
            }
        }
    }
}

/// Returns `Ok(reason)` once a logged-in session ends, `Err` if login failed.
/// The network failed (no connection, timeout, Steam down), as opposed to
/// Steam saying no to the login.
fn is_network(e: &Error) -> bool {
    match e {
        Error::Net(net::Error::EResult(code, _)) | Error::Auth(auth::Error::Net(net::Error::EResult(code, _))) => {
            // NoConnection, Timeout, ServiceUnavailable, TryAnotherCM.
            matches!(*code, 3 | 16 | eresult::SERVICE_UNAVAILABLE | eresult::TRY_ANOTHER_CM)
        }
        Error::Net(net::Error::Decode(_) | net::Error::Truncated) => false,
        Error::Net(_) | Error::Auth(auth::Error::Net(_)) => true,
        _ => false,
    }
}

/// Worth trying again later (while reconnecting): network trouble, or
/// Steam being busy. Anything else means the saved login is no good.
fn is_transient(e: &Error) -> bool {
    is_network(e) || matches!(e, Error::Net(net::Error::EResult(code, _)) if matches!(*code, eresult::FAIL | eresult::RATE_LIMIT_EXCEEDED | eresult::LOGIN_THROTTLED))
}

/// What a successful `ClientLogon` told us.
#[derive(Clone, Copy)]
struct Logon {
    steam_id: SteamId,
    heartbeat: i32,
    cell_id: u32,
    public_ip: u32,
}

// A QR login can start without an id. Never replace an already known
// account with a different one or persist id zero as a confirmed login.
fn confirmed_login(expected: SteamId, reply: Option<SteamId>) -> Option<SteamId> {
    let id = reply.filter(|&id| id != 0).unwrap_or(expected);
    (id != 0 && (expected == 0 || login_events::same_login(expected, id))).then_some(id)
}

fn current_sign_in(attempt: &store::SavedAccount, saved: &store::SavedAccount) -> bool {
    login_events::same_login(attempt.steam_id, saved.steam_id)
        && attempt.account_name.eq_ignore_ascii_case(&saved.account_name)
        && !attempt.refresh_token.is_empty()
        && attempt.refresh_token == saved.refresh_token
}

#[test]
fn login_owner_must_match_and_old_denials_do_not_forget_new_sign_ins() {
    assert_eq!(confirmed_login(0, Some(10)), Some(10));
    assert_eq!(confirmed_login(0, None), None);
    assert_eq!(confirmed_login(10, None), Some(10));
    assert_eq!(confirmed_login(10, Some(20)), None);
    let mut old = store::SavedAccount {
        steam_id: 10, account_name: "alice".into(), refresh_token: "synthetic".into(),
        persona_name: String::new(), avatar_hash: None, guard_data: None,
    };
    let mut current = old.clone();
    current.account_name = "ALICE".into();
    assert!(current_sign_in(&old, &current));
    current.steam_id = 20;
    assert!(!current_sign_in(&old, &current));
    current.steam_id = 10;
    current.refresh_token = "replaced".into();
    assert!(!current_sign_in(&old, &current));
    current.refresh_token.clear();
    old.refresh_token.clear();
    assert!(!current_sign_in(&old, &current));
}

/// `ClientLogon` with the saved refresh token, on a fresh connection.
async fn logon(conn: &Connection, events: &mut net::connection::Events, account: &store::SavedAccount, remember: bool, preserve_offline: bool) -> Result<Logon, Error> {
    let device = Device::default();
    conn.set_session(account.steam_id, 0);
    conn.send(
        emsg::CLIENT_LOGON,
        &CMsgClientLogon {
            protocol_version: Some(PROTOCOL_VERSION),
            client_os_type: Some(OS_TYPE_WIN11),
            // PICS has no per-request language field; set language on the CM session.
            client_language: Some(i18n::language().steam_name().into()),
            should_remember_password: Some(remember),
            account_name: Some(account.account_name.clone()),
            access_token: Some(account.refresh_token.clone()),
            machine_name: Some(device.name.clone()),
            chat_mode: Some(2),
            // Steam tells sessions on one account apart by this id: a second
            // sign-in with the same id replaces the first (error 34). Each run
            // of the app gets its own, like separate PCs; reconnecting keeps it,
            // so the new session replaces only our own old one.
            obfuscated_private_ip: Some(CMsgIpAddress {
                ip: Some(c_msg_ip_address::Ip::V4(logon_id() ^ 0xBAAD_F00D)),
            }),
            ..Default::default()
        },
    )?;
    let reply = wait_for(events, emsg::CLIENT_LOGON_RESPONSE).await?;
    let resp: CMsgClientLogonResponse = reply.body()?;
    if resp.eresult() != eresult::OK {
        // A rejected request must not forget a different or renewed saved sign-in.
        // An explicit attempt from offline must not discard the saved-account
        // entry supplying the offline library. Reauthentication is user initiated.
        if !preserve_offline && matches!(resp.eresult(), eresult::ACCESS_DENIED | eresult::INVALID_PASSWORD | eresult::EXPIRED)
            && store::credentials(&account.account_name).is_some_and(|saved| current_sign_in(account, &saved))
        {
            store::remove(&account.account_name);
        }
        return Err(net::Error::EResult(resp.eresult(), String::new()).into());
    }
    let steam_id = confirmed_login(account.steam_id, reply.header.steamid)
        .ok_or_else(|| Error::Other("Steam could not confirm the selected account. Sign in again.".into()))?;
    conn.set_session(steam_id, reply.header.client_sessionid());
    let public_ip = match resp.public_ip.as_ref().and_then(|ip| ip.ip.as_ref()) {
        Some(c_msg_ip_address::Ip::V4(v)) => *v,
        _ => 0,
    };
    Ok(Logon { steam_id, heartbeat: resp.heartbeat_seconds(), cell_id: resp.cell_id(), public_ip })
}

/// A new connection and sign-in for a session that lost its connection.
async fn reconnect(account: store::SavedAccount, preserve_offline: bool) -> Result<(Connection, net::connection::Events, Logon), Error> {
    let (conn, mut events) = connect_any().await?;
    conn.send(emsg::CLIENT_HELLO, &CMsgClientHello { protocol_version: Some(PROTOCOL_VERSION) })?;
    let remember = !offline::is_ephemeral(account.steam_id);
    let info = logon(&conn, &mut events, &account, remember, preserve_offline).await?;
    Ok((conn, events, info))
}

async fn session(login: Login, cmds: &mut Cmds, sink: &Sink, next: &mut Option<Command>, storage: &SharedStorageJobs) -> Result<String, Error> {
    if let Login::Offline(account) = &login {
        cmds.login_wait(next, std::future::ready(())).await?;
        if offline::load_account_for(account.steam_id, &account.account_name).is_none() {
            return Err(Error::Other("This account hasn't signed in online on this PC yet, so it can't start in offline mode.".into()));
        }
        return online(None, cmds, sink, account, storage, next).await;
    }
    let auto_connect = matches!(login, Login::Saved { auto_connect: true, .. });
    let (conn, mut events) = if auto_connect {
        let mut retry = InitialConnectRetry::new(tokio::time::Instant::now());
        connect_with_boot_retry(cmds, next, &mut retry, connect_any).await?
    } else {
        cmds.login_wait(next, connect_any()).await??
    };
    conn.send(emsg::CLIENT_HELLO, &CMsgClientHello { protocol_version: Some(PROTOCOL_VERSION) })?;
    let device = Device::default();

    let is_interactive = matches!(login, Login::Password { .. } | Login::Qr);
    let account = match login {
        Login::Saved { account: saved, .. } | Login::Offline(saved) => saved,
        Login::Qr => {
            let mut pending = cmds.login_wait(next, auth::begin_qr(&conn, &device)).await??;
            let Some(tokens) = guard_flow(&conn, &mut pending, cmds, sink, next).await? else {
                return Err(Error::Other("Login cancelled".into()));
            };
            store::SavedAccount {
                account_name: tokens.account_name,
                steam_id: tokens.steam_id,
                persona_name: String::new(),
                avatar_hash: None,
                refresh_token: tokens.refresh_token,
                guard_data: tokens.guard_data,
            }
        }
        Login::Password { account, password } => {
            let guard_data = store::credentials(&account).and_then(|a| a.guard_data);
            let mut pending = cmds.login_wait(
                next, auth::begin(&conn, &account, &password, guard_data, &device),
            ).await??;
            drop(password);
            let Some(tokens) = guard_flow(&conn, &mut pending, cmds, sink, next).await? else {
                return Err(Error::Other("Login cancelled".into()));
            };
            store::SavedAccount {
                account_name: if tokens.account_name.is_empty() { account } else { tokens.account_name },
                steam_id: tokens.steam_id,
                persona_name: String::new(),
                avatar_hash: None,
                refresh_token: tokens.refresh_token,
                guard_data: tokens.guard_data,
            }
        }
    };

    let remember = !is_interactive || cmds.remember_login;
    let info = cmds.login_wait(next, logon(&conn, &mut events, &account, remember, false)).await??;
    let account = store::SavedAccount { steam_id: info.steam_id, ..account };
    if remember {
        offline::clear_ephemeral(account.steam_id);
        store::upsert(account.clone());
    } else {
        offline::mark_ephemeral(account.steam_id);
        store::remove(&account.account_name);
        let _ = offline::purge_account(account.steam_id);
    }
    online(Some((conn, events, info)), cmds, sink, &account, storage, next).await
}

async fn guard_flow(
    conn: &Connection,
    pending: &mut PendingAuth,
    cmds: &mut Cmds,
    sink: &Sink,
    next: &mut Option<Command>,
) -> Result<Option<auth::Tokens>, Error> {
    let mut shown_url = pending.challenge_url.clone();
    if let Some(url) = &shown_url {
        sink(Event::QrChallenge { url: url.clone() });
    } else if pending.preferred() != Guard::None {
        sink(Event::GuardRequired { guards: pending.guards.clone() });
    }
    let mut tick = tokio::time::interval(pending.interval);
    loop {
        tokio::select! {
            _ = tick.tick() => {
                if let Some(t) = cmds.login_wait(next, pending.poll(conn)).await?? {
                    return Ok(Some(t));
                }
                if pending.challenge_url != shown_url {
                    shown_url = pending.challenge_url.clone();
                    if let Some(url) = &shown_url {
                        sink(Event::QrChallenge { url: url.clone() });
                    }
                }
            }
            cmd = cmds.recv() => match cmd.map(|item| item.command) {
                Some(Command::SubmitCode(code)) => match cmds.login_wait(next, pending.submit_code(conn, &code)).await? {
                    Ok(()) => {
                        if let Some(t) = cmds.login_wait(next, pending.poll(conn)).await?? {
                            return Ok(Some(t));
                        }
                    }
                    Err(e) => sink(Event::GuardCodeRejected(e.to_string())),
                },
                None => return Ok(None),
                Some(c @ (Command::CancelLogin | Command::LoginPassword { .. }
                    | Command::LoginSaved { .. } | Command::StartOffline { .. } | Command::LoginQr)) => {
                    *next = Some(c);
                    return Ok(None);
                }
                Some(Command::WorkshopFavorite(request)) => { request.reject(); }
                Some(Command::WorkshopVote(request)) => { request.reject(); }
                Some(Command::DiscoveryPreferences { reply, .. }) => {
                    reply.reject(discovery_preferences::EXPIRED);
                }
                Some(Command::CompatibilityFeedback(work)) => { work.reject(); }
                Some(Command::StoreAccountPreferences { reply, .. }) => {
                    reply.reject(discovery_preferences::EXPIRED);
                }
                Some(_) => {}
            }
        }
    }
}

async fn wait_for(events: &mut net::connection::Events, want: u32) -> Result<Packet, Error> {
    let deadline = tokio::time::sleep(Duration::from_secs(30));
    tokio::pin!(deadline);
    loop {
        tokio::select! {
            p = events.recv() => match p {
                Some(p) if p.emsg == want => return Ok(p),
                Some(p) if p.emsg == emsg::CLIENT_LOGGED_OFF => {
                    let off: CMsgClientLoggedOff = p.body()?;
                    return Err(net::Error::EResult(off.eresult(), String::new()).into());
                }
                Some(_) => {}
                None => return Err(net::Error::Disconnected.into()),
            },
            _ = &mut deadline => return Err(net::Error::Timeout.into()),
        }
    }
}

/// Detached tasks can outlive their online session during reconnect.
fn cloud_lock(account: SteamId, app: AppId) -> std::sync::Arc<tokio::sync::Mutex<()>> {
    use std::sync::{Arc, LazyLock, Mutex, Weak};
    type Locks = HashMap<(SteamId, AppId), Weak<tokio::sync::Mutex<()>>>;
    static LOCKS: LazyLock<Mutex<Locks>> = LazyLock::new(Mutex::default);
    let mut locks = LOCKS.lock().unwrap();
    if let Some(lock) = locks.get(&(account, app)).and_then(Weak::upgrade) {
        return lock;
    }
    locks.retain(|_, lock| lock.strong_count() > 0);
    let lock = Arc::new(tokio::sync::Mutex::new(()));
    locks.insert((account, app), Arc::downgrade(&lock));
    lock
}

/// Maximum number of recently retired/handled/cancelled handoff or exit
/// `request_id`s retained per session for duplicate/late-response diagnostics.
const RETIRED_HANDOFF_RING_CAP: usize = 64;

/// Result of resolving a pending one-shot Steam handoff or Steam exit request.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum HandoffAnswerStatus {
    Accepted { allow: bool },
    DuplicateOrExpired,
}

// The process identity stays in this login. Launch consent never authorizes
// shutdown. Even a repeated click cannot send a second global request, and
// any disconnect or reconnect invalidates a pending close review.
#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
#[derive(Clone, Copy)]
struct PendingSteamExit {
    app_id: AppId,
    request_id: u64,
    turn: u64,
    generation: u64,
    owner: (u32, u64),
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
#[derive(Default)]
struct SteamExitReview {
    pending: Option<PendingSteamExit>,
    retired: std::collections::VecDeque<u64>,
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
impl SteamExitReview {
    fn record_retired(&mut self, id: u64) {
        if self.retired.contains(&id) {
            return;
        }
        if self.retired.len() >= RETIRED_HANDOFF_RING_CAP {
            self.retired.pop_front();
        }
        self.retired.push_back(id);
    }

    fn is_retired(&self, id: u64) -> bool {
        self.retired.contains(&id)
    }

    fn offer(&mut self, app_id: AppId, turn: u64, generation: u64, owner: (u32, u64)) -> Event {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        if let Some(prev) = self.pending.take() {
            self.record_retired(prev.request_id);
        }
        let request_id = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        self.pending = Some(PendingSteamExit { app_id, request_id, turn, generation, owner });
        Event::SteamExitRequested { app_id, request_id }
    }

    fn invalidate(&mut self) {
        self.pending = None;
        self.retired.clear();
    }

    fn answer_with_status(
        &mut self,
        app_id: AppId,
        request_id: u64,
        turn: u64,
        generation: u64,
        allow: bool,
    ) -> (HandoffAnswerStatus, Option<(u32, u64)>) {
        let Some(pending) = self.pending else {
            return (HandoffAnswerStatus::DuplicateOrExpired, None);
        };
        if (pending.app_id, pending.request_id) != (app_id, request_id) {
            return (HandoffAnswerStatus::DuplicateOrExpired, None);
        }
        self.pending = None;
        self.record_retired(request_id);
        if pending.turn != turn || pending.generation != generation {
            return (HandoffAnswerStatus::DuplicateOrExpired, None);
        }
        (
            HandoffAnswerStatus::Accepted { allow },
            allow.then_some(pending.owner),
        )
    }

    #[cfg(test)]
    fn answer(&mut self, app_id: AppId, request_id: u64, turn: u64, generation: u64, allow: bool) -> Option<(u32, u64)> {
        self.answer_with_status(app_id, request_id, turn, generation, allow).1
    }
}

#[cfg(all(test, target_os = "linux", target_arch = "aarch64"))]
#[test]
fn steam_handoff_exit_requires_a_separate_current_single_use_choice() {
    let mut exit = SteamExitReview::default();
    let owner = (123, 456);
    let offer = |exit: &mut SteamExitReview, generation: u64| {
        let Event::SteamExitRequested { request_id, .. } = exit.offer(42, 3, generation, owner) else { panic!() };
        request_id
    };
    let first = offer(&mut exit, 0);
    assert_eq!(exit.answer(42, first, 3, 0, false), None);
    assert_eq!(exit.answer(42, first, 3, 0, true), None);
    let stale = offer(&mut exit, 0);
    assert_eq!(exit.answer(42, stale, 4, 0, true), None);
    assert_eq!(exit.answer(42, stale, 3, 0, true), None);
    let next = offer(&mut exit, 0);
    assert_eq!(SteamExitReview::default().answer(42, next, 3, 0, true), None);
    assert_eq!(exit.answer(41, next, 3, 0, true), None);
    assert_eq!(exit.answer(42, first, 3, 0, true), None);
    assert_eq!(exit.answer(42, next, 3, 0, true), Some(owner));
    assert_eq!(exit.answer(42, next, 3, 0, true), None);
}

#[cfg(all(test, target_os = "linux", target_arch = "aarch64"))]
#[test]
fn steam_handoff_reconnect_and_disconnect_invalidate_stale_exit_requests() {
    let mut exit = SteamExitReview::default();
    let owner = (123, 456);
    let Event::SteamExitRequested { request_id: before_reconnect, .. } = exit.offer(42, 3, 0, owner) else { panic!() };
    // Even with the same cloud_turn, a bumped connection generation rejects the stale close request.
    assert_eq!(exit.answer(42, before_reconnect, 3, 1, true), None);
    assert_eq!(exit.answer(42, before_reconnect, 3, 0, true), None);

    // Explicit invalidation on disconnect/reconnect retires a queued close approval immediately.
    let Event::SteamExitRequested { request_id: queued_before_drop, .. } = exit.offer(42, 3, 1, owner) else { panic!() };
    exit.invalidate();
    assert_eq!(exit.answer(42, queued_before_drop, 3, 1, true), None);

    // A stale pre-reconnect close request cannot confirm or disturb a fresh post-reconnect review.
    let Event::SteamExitRequested { request_id: after_reconnect, .. } = exit.offer(42, 3, 2, owner) else { panic!() };
    assert_ne!(queued_before_drop, after_reconnect);
    assert_eq!(exit.answer(42, queued_before_drop, 3, 2, true), None);
    assert_eq!(exit.answer(42, after_reconnect, 3, 2, true), Some(owner));
    assert_eq!(exit.answer(42, after_reconnect, 3, 2, true), None);
}

#[cfg(test)]
#[test]
fn steam_handoff_exit_never_infers_cloud_sync_success() {
    assert!(!crate::LaunchMode::OfficialSteam { anti_cheat: "Easy Anti-Cheat".into() }.uses_aurora_sync());
    let inbox = CloudInbox::default();
    let mut policy = inbox.login(17);
    let first = inbox.issue_at(Some(17), true, &[], None);
    assert!(policy.apply(first, true, vec![]));
    let prior_upload = policy.permit(42).unwrap();
    assert!(prior_upload.valid());

    // Official-Steam handoff starts without an Aurora preflight permit; game exit
    // must never authorize an Aurora upload or re-enable unattended cloud replay.
    policy.started_with(42, None);
    assert!(!prior_upload.valid());
    assert!(!policy.finished(42));
    assert!(!policy.can_retry(42));

    policy.reconnect();
    let after_reconnect = inbox.issue_at(Some(17), true, &[], None);
    assert!(policy.apply(after_reconnect, true, vec![]));
    assert!(!policy.can_retry(42));
}

/// Keep the launch data in the session. The UI can only answer an existing request.
struct PendingHandoff {
    id: u64,
    // Same monotonic source as queued Odin cancellation commands. Request
    // IDs alone do not order a delayed B against a replacement dialog.
    #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
    opened: u64,
    dir: std::path::PathBuf,
    args: crate::LaunchArgs,
    reason: String,
    by_preference: bool,
}

#[derive(Default)]
struct Handoffs {
    pending: HashMap<AppId, PendingHandoff>,
    retired: std::collections::VecDeque<u64>,
}

impl Handoffs {
    #[cfg_attr(not(all(target_os = "linux", target_arch = "aarch64")), allow(dead_code))]
    fn is_empty(&self) -> bool {
        self.pending.is_empty()
    }

    fn record_retired(&mut self, id: u64) {
        if self.retired.contains(&id) {
            return;
        }
        if self.retired.len() >= RETIRED_HANDOFF_RING_CAP {
            self.retired.pop_front();
        }
        self.retired.push_back(id);
    }

    fn is_retired(&self, id: u64) -> bool {
        self.retired.contains(&id)
    }

    fn request(&mut self, app_id: AppId, dir: &std::path::Path, args: &crate::LaunchArgs, reason: &str, by_preference: bool) -> Option<Event> {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        let std::collections::hash_map::Entry::Vacant(slot) = self.pending.entry(app_id) else { return None };
        let id = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        slot.insert(PendingHandoff {
            id,
            #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
            opened: odin_stop::order(),
            dir: dir.to_owned(), args: args.clone(), reason: reason.into(), by_preference,
        });
        Some(Event::SteamHandoffRequested { app_id, request_id: id, reason: reason.into(), by_preference })
    }

    fn answer_with_status(&mut self, app_id: AppId, id: u64, allow: bool) -> (HandoffAnswerStatus, Option<PendingHandoff>) {
        let Some(current) = self.pending.get(&app_id) else {
            return (HandoffAnswerStatus::DuplicateOrExpired, None);
        };
        if current.id != id {
            return (HandoffAnswerStatus::DuplicateOrExpired, None);
        }
        let pending = self.pending.remove(&app_id);
        self.record_retired(id);
        (HandoffAnswerStatus::Accepted { allow }, pending.filter(|_| allow))
    }

    #[cfg(test)]
    fn answer(&mut self, app_id: AppId, id: u64, allow: bool) -> Option<PendingHandoff> {
        self.answer_with_status(app_id, id, allow).1
    }

    #[cfg_attr(not(any(test, all(target_os = "linux", target_arch = "aarch64"))), allow(dead_code))]
    fn cancel(&mut self, app_id: AppId) -> Option<u64> {
        let removed = self.pending.remove(&app_id)?;
        self.record_retired(removed.id);
        Some(removed.id)
    }

    #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
    fn cancel_launch(
        &mut self, preparations: &mut odin_stop::Preparations, original: crate::LaunchScope,
        current: crate::LaunchScope, running: bool, issued: u64,
    ) -> Option<u64> {
        let app_id = original.app_id;
        if running || original.owner == 0 || original.login_epoch == 0 || app_id == 0
            || original.turn == 0 || !original.same_turn(&current)
            || preparations.turn(app_id) != Some(original.turn)
            || !preparations.accepts_abort(app_id, original.turn, issued)
        {
            // A dialog without the original live preparation is not permission
            // to retire some other turn's dialog, worker or cloud continuation.
            return None;
        }
        // Like the command, the dialog must have been issued during this
        // preparation, not left behind by an earlier turn for the same app.
        let dialog = self.pending.get(&app_id)
            .filter(|p| preparations.accepts_abort(app_id, original.turn, p.opened));
        if dialog.is_some_and(|p| issued <= p.opened) {
            return None;
        }
        let retire_dialog = dialog.is_some();
        let turn = preparations.cancel(app_id, issued)?;
        if retire_dialog { self.cancel(app_id); }
        Some(turn)
    }

    fn invalidate(&mut self) {
        self.pending.clear();
        self.retired.clear();
    }
}

#[cfg(test)]
#[test]
fn w20_handoff_cancel_rejects_stale_scope_and_order_without_mutation() {
    let mut q = Handoffs::default();
    let mut preparations = odin_stop::Preparations::default();
    let request = |q: &mut Handoffs| {
        let Some(Event::SteamHandoffRequested { request_id, .. }) =
            q.request(42, std::path::Path::new("/games"), &crate::LaunchArgs::default(), "fixture", false)
            else { panic!("expected pending handoff") };
        request_id
    };
    let prior = request(&mut q);
    let old_cancel = odin_stop::order();
    assert_eq!(q.cancel(42), Some(prior));
    preparations.begin(42, 17, odin_stop::order());
    let between = odin_stop::order();
    let current = request(&mut q);
    let a = crate::LaunchScope { owner: 7, login_epoch: 11, app_id: 42, turn: 17,
        phase: crate::LaunchPhase::Prepare };
    let advanced = crate::LaunchScope { phase: crate::LaunchPhase::Spawn, ..a };
    for stale in [0, old_cancel, between] {
        assert_eq!(q.cancel_launch(&mut preparations, a, advanced, false, stale), None);
    }
    for wrong in [
        crate::LaunchScope { owner: 3, ..a },
        crate::LaunchScope { login_epoch: 10, ..a },
        crate::LaunchScope { app_id: 43, ..a },
        crate::LaunchScope { turn: 16, ..a },
    ] {
        assert_eq!(q.cancel_launch(&mut preparations, wrong, advanced, false, odin_stop::order()), None);
    }
    assert_eq!(q.cancel_launch(&mut preparations, a, advanced, true, odin_stop::order()), None);
    assert_eq!(preparations.turn(42), Some(17));
    assert_eq!(q.pending[&42].id, current);
    assert!(!q.is_retired(current));
    let issued = odin_stop::order();
    assert_eq!(q.cancel_launch(&mut preparations, a, advanced, false, issued), Some(17));
    assert_eq!(q.cancel_launch(&mut preparations, a, advanced, false, issued), None);
    assert!(q.is_retired(current));
    let without_worker = request(&mut q);
    assert_eq!(q.cancel_launch(&mut preparations, a, advanced, false, odin_stop::order()), None);
    assert_eq!(q.pending[&42].id, without_worker);
    assert!(!q.is_retired(without_worker));
    preparations.begin(42, 18, odin_stop::order());
    let b = crate::LaunchScope { turn: 18, ..a };
    assert_eq!(q.cancel_launch(&mut preparations, a, b, false, odin_stop::order()), None);
    assert_eq!(q.pending[&42].id, without_worker);
    assert_eq!(preparations.turn(42), Some(18));
    assert_eq!(q.cancel_launch(&mut preparations, b, b, false, odin_stop::order()), Some(18));
    assert_eq!(q.pending[&42].id, without_worker);
    assert!(!q.is_retired(without_worker));
}

#[cfg(test)]
#[test]
fn w113_handoff_replacement_rejects_older_cancel_but_allows_current_dialog_without_worker() {
    let mut q = Handoffs::default();
    let mut preparations = odin_stop::Preparations::default();
    let request = |q: &mut Handoffs| {
        let Some(Event::SteamHandoffRequested { request_id, .. }) = q.request(
            42,
            std::path::Path::new("/games"),
            &crate::LaunchArgs::default(),
            "fixture",
            false,
        ) else {
            panic!("expected pending handoff");
        };
        request_id
    };

    let prior = request(&mut q);
    let old_cancel = odin_stop::order();
    let (status, launch) = q.answer_with_status(42, prior, false);
    assert_eq!(status, HandoffAnswerStatus::Accepted { allow: false });
    assert!(launch.is_none() && q.is_retired(prior) && q.is_empty());

    preparations.begin(42, 17, odin_stop::order());
    let between = odin_stop::order();
    let current = request(&mut q);
    let scope = crate::LaunchScope {
        owner: 7,
        login_epoch: 11,
        app_id: 42,
        turn: 17,
        phase: crate::LaunchPhase::Prepare,
    };
    let advanced = crate::LaunchScope {
        phase: crate::LaunchPhase::Spawn,
        ..scope
    };
    for stale in [0, old_cancel, between] {
        assert_eq!(
            q.cancel_launch(&mut preparations, scope, advanced, false, stale),
            None
        );
        assert_eq!(preparations.turn(42), Some(17));
        assert_eq!(q.pending[&42].id, current);
        assert!(!q.is_retired(current));
    }
    let (status, launch) = q.answer_with_status(42, prior, false);
    assert_eq!(status, HandoffAnswerStatus::DuplicateOrExpired);
    assert!(launch.is_none());
    assert_eq!(q.pending[&42].id, current);

    let issued = odin_stop::order();
    assert_eq!(
        q.cancel_launch(&mut preparations, scope, advanced, false, issued),
        Some(17)
    );
    assert_eq!(preparations.turn(42), None);
    assert!(q.is_retired(current) && q.is_empty());

    // W20 separated generic launch cancellation from the exact dialog answer:
    // without a live preparation, even a newly issued CancelLaunch grants no
    // cancellation authority, while the current dialog's explicit decline
    // still works through the same reducer used by ResolveSteamHandoff.
    let without_worker = request(&mut q);
    for stale in [old_cancel, issued, odin_stop::order()] {
        assert_eq!(
            q.cancel_launch(&mut preparations, scope, advanced, false, stale),
            None
        );
        assert_eq!(preparations.turn(42), None);
        assert_eq!(q.pending[&42].id, without_worker);
        assert!(!q.is_retired(without_worker));
    }
    let (status, launch) = q.answer_with_status(42, current, false);
    assert_eq!(status, HandoffAnswerStatus::DuplicateOrExpired);
    assert!(launch.is_none());
    assert_eq!(q.pending[&42].id, without_worker);
    let (status, launch) = q.answer_with_status(42, without_worker, false);
    assert_eq!(status, HandoffAnswerStatus::Accepted { allow: false });
    assert!(launch.is_none() && q.is_retired(without_worker) && q.is_empty());
    assert_eq!(preparations.turn(42), None);
    let (status, launch) = q.answer_with_status(42, without_worker, true);
    assert_eq!(status, HandoffAnswerStatus::DuplicateOrExpired);
    assert!(launch.is_none());

    preparations.begin(42, 18, odin_stop::order());
    let next = crate::LaunchScope { turn: 18, ..scope };
    assert_eq!(
        q.cancel_launch(&mut preparations, scope, next, false, odin_stop::order()),
        None
    );
    assert_eq!(
        q.cancel_launch(&mut preparations, next, next, false, old_cancel),
        None
    );
    assert_eq!(preparations.turn(42), Some(18));
    assert_eq!(
        q.cancel_launch(&mut preparations, next, next, false, odin_stop::order()),
        Some(18)
    );
    assert_eq!(preparations.turn(42), None);
    assert!(q.is_empty());
}

#[cfg(test)]
#[test]
fn steam_handoff_is_per_game_per_launch_and_single_use() {
    let mut q = Handoffs::default();
    let request = |q: &mut Handoffs| q.request(42, std::path::Path::new("/games"), &crate::LaunchArgs::default(), "Steam DRM", false);
    let Some(Event::SteamHandoffRequested { request_id: first, .. }) = request(&mut q) else { panic!() };
    assert!(request(&mut q).is_none());
    assert!(q.answer(7, first, true).is_none());
    assert!(q.answer(42, first, false).is_none());
    assert!(q.answer(42, first, true).is_none());
    let Some(Event::SteamHandoffRequested { request_id: second, .. }) = request(&mut q) else { panic!() };
    assert_ne!(first, second);
    assert!(q.answer(42, first, true).is_none());
    assert_eq!(q.answer(42, second, true).unwrap().reason, "Steam DRM");
    assert!(q.answer(42, second, true).is_none());
}

#[cfg(test)]
#[test]
fn g03_04_05_06_handoffs_guard_late_duplicate_and_cross_account_responses() {
    let mut q = Handoffs::default();
    let dir = std::path::Path::new("/games");
    let args = crate::LaunchArgs::default();

    // G03.04: Late response after cancel/timeout returns DuplicateOrExpired and never launches.
    let Some(Event::SteamHandoffRequested { request_id: cancelled_id, .. }) =
        q.request(100, dir, &args, "Steam DRM", false)
    else {
        panic!("expected handoff request");
    };
    assert_eq!(q.cancel(100), Some(cancelled_id));
    assert!(q.is_retired(cancelled_id));
    let (status, pending) = q.answer_with_status(100, cancelled_id, true);
    assert_eq!(status, HandoffAnswerStatus::DuplicateOrExpired);
    assert!(pending.is_none());

    // G03.05: Duplicate response with same request_id is accepted once, then DuplicateOrExpired.
    let Some(Event::SteamHandoffRequested { request_id: dup_id, .. }) =
        q.request(100, dir, &args, "Steam DRM", false)
    else {
        panic!("expected second handoff request");
    };
    let (status1, pending1) = q.answer_with_status(100, dup_id, true);
    assert_eq!(status1, HandoffAnswerStatus::Accepted { allow: true });
    assert!(pending1.is_some());
    assert!(q.is_retired(dup_id));
    let (status2, pending2) = q.answer_with_status(100, dup_id, true);
    assert_eq!(status2, HandoffAnswerStatus::DuplicateOrExpired);
    assert!(pending2.is_none());

    // Bounded ring cap (64) evicts oldest retired IDs without unbounded growth.
    let mut ids = Vec::new();
    for i in 0..70u32 {
        let Some(Event::SteamHandoffRequested { request_id, .. }) =
            q.request(1000 + i, dir, &args, "Steam DRM", false)
        else {
            panic!("expected request {i}");
        };
        let (st, _) = q.answer_with_status(1000 + i, request_id, false);
        assert_eq!(st, HandoffAnswerStatus::Accepted { allow: false });
        ids.push(request_id);
    }
    assert_eq!(q.retired.len(), RETIRED_HANDOFF_RING_CAP);
    assert!(!q.is_retired(ids[0]));
    assert!(q.is_retired(*ids.last().unwrap()));

    // G03.06: Cross-account / disconnect / reconnect invalidation clears pending and retired IDs.
    let Some(Event::SteamHandoffRequested { request_id: old_acct_id, .. }) =
        q.request(200, dir, &args, "Easy Anti-Cheat", false)
    else {
        panic!("expected account A request");
    };
    q.invalidate();
    assert!(q.is_empty());
    assert!(q.retired.is_empty());
    let (stale_status, stale_pending) = q.answer_with_status(200, old_acct_id, true);
    assert_eq!(stale_status, HandoffAnswerStatus::DuplicateOrExpired);
    assert!(stale_pending.is_none());
}

#[cfg(all(test, target_os = "linux", target_arch = "aarch64"))]
#[test]
fn g03_04_05_06_steam_exit_review_tracks_retired_ids_and_status() {
    let mut exit = SteamExitReview::default();
    let owner = (321, 654);

    let Event::SteamExitRequested { request_id: id1, .. } = exit.offer(42, 1, 1, owner) else {
        panic!("expected exit offer");
    };
    let (st1, res1) = exit.answer_with_status(42, id1, 1, 1, true);
    assert_eq!(st1, HandoffAnswerStatus::Accepted { allow: true });
    assert_eq!(res1, Some(owner));
    assert!(exit.is_retired(id1));

    // Duplicate answer returns DuplicateOrExpired.
    let (st_dup, res_dup) = exit.answer_with_status(42, id1, 1, 1, true);
    assert_eq!(st_dup, HandoffAnswerStatus::DuplicateOrExpired);
    assert_eq!(res_dup, None);

    // Generation bump / invalidation rejects stale exit request.
    let Event::SteamExitRequested { request_id: id2, .. } = exit.offer(42, 1, 1, owner) else {
        panic!("expected second exit offer");
    };
    exit.invalidate();
    assert!(exit.retired.is_empty());
    let (st_inv, res_inv) = exit.answer_with_status(42, id2, 1, 1, true);
    assert_eq!(st_inv, HandoffAnswerStatus::DuplicateOrExpired);
    assert_eq!(res_inv, None);
}

// Only the online loop can publish a transfer, change the offline queue
// or resume a launch. Keep the per-game lock until it consumes the result.
type CloudGuard = tokio::sync::OwnedMutexGuard<()>;

enum CloudWork {
    Sync(crate::cloud::Mode, Vec<String>, Vec<String>, Option<std::sync::Arc<()>>),
    Delete(Vec<String>),
    Upload,
}

enum CloudUpdate {
    Ready(crate::cloud::Target, cloud_policy::Permit, CloudGuard),
    HeldChecked {
        generation: u64, read: u64, scope: crate::LaunchScope,
        old: std::sync::Arc<()>, source: crate::CloudReportSource, request: u64,
        permit: cloud_policy::Permit, guard: CloudGuard,
        report: model::CloudReport, review: crate::cloud::Review, limit: Option<u64>,
    },
    Finished {
        generation: u64,
        owner: SteamId,
        login_epoch: u64,
        read: u64,
        applied_limit: Option<u64>,
        source: Option<crate::CloudReportSource>,
        request: Option<(crate::CloudReportSource, u64)>,
        permit: cloud_policy::Permit,
        guard: CloudGuard,
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        files: Option<cloud_policy::CopyUse>,
        dir: std::path::PathBuf,
        report: model::CloudReport,
        claim: Result<offline::Claim, &'static str>,
        review: crate::cloud::Review,
        work: CloudWork,
        then_launch: Option<crate::LaunchArgs>,
        choice: Option<crate::CloudChoiceTicket>,
    },
}

// The session owns the refresh, including its post-mark delay. Dropping
// the connection also drops the old job and the right to mark its items.
#[derive(Default)]
struct Inbox {
    // Only this inbox owns the strong reference. Old UI snapshots and queued
    // commands cannot extend access past reconnect or a newer refresh.
    ticket: Option<std::sync::Arc<()>>,
    pending: Option<std::pin::Pin<Box<dyn std::future::Future<Output = Option<model::Notifications>> + Send>>>,
    not_before: Option<tokio::time::Instant>,
    refresh: u64,
    scheduled: Option<(SteamId, u64, u64)>,
    published: Option<(SteamId, u64, u64)>,
    last: Option<model::Notifications>,
    last_request: u64,
    reads: Vec<(crate::NotificationReadRequest, u64)>,
}

impl Inbox {
    fn accepts(&self, ticket: &std::sync::Weak<()>) -> bool {
        self.ticket.as_ref().is_some_and(|current| std::sync::Weak::ptr_eq(&std::sync::Arc::downgrade(current), ticket))
    }

    fn begin(&mut self, owner: SteamId, epoch: u64) -> Option<u64> {
        if owner == 0 || epoch == 0 { return None; }
        let refresh = self.refresh.checked_add(1)?;
        self.refresh = refresh;
        self.scheduled = Some((owner, epoch, refresh));
        Some(refresh)
    }

    fn can_read(&mut self, ticket: &std::sync::Weak<()>, ids: &[u64],
        read: &crate::NotificationReadRequest, owner: SteamId, epoch: u64) -> bool {
        if !read.identifies(owner, epoch) || read.ids.as_slice() != ids || !self.accepts(ticket)
            || self.published != Some((owner, epoch, read.refresh)) || read.request <= self.last_request
            || self.reads.iter().any(|(pending, _)| pending.overlaps(read)) {
            return false;
        }
        let Some(data) = &self.last else { return false; };
        let unread = if ids.is_empty() { data.unread != 0 || data.items.iter().any(|item| !item.read) }
            else { ids.iter().all(|id| data.items.iter().any(|item| item.id == *id && !item.read))
                && ids.iter().copied().collect::<HashSet<_>>().len() == ids.len() };
        if unread { self.last_request = read.request; }
        unread
    }

    async fn next(&mut self) -> Option<model::Notifications> {
        match &mut self.pending {
            Some(job) => job.await,
            None => std::future::pending().await,
        }
    }

    fn finish(&mut self, result: Option<model::Notifications>, owner: SteamId, epoch: u64, sink: &Sink) {
        self.pending = None;
        self.not_before = None;
        let Some((origin, login, refresh)) = self.scheduled.take() else { return; };
        if origin != owner || login != epoch { return; }
        if let Some(data) = result.as_ref() {
            let ticket = std::sync::Arc::new(());
            self.ticket = Some(ticket.clone());
            self.last = Some(data.clone());
            self.published = Some((owner, epoch, refresh));
            sink(Event::NotificationSnapshot { owner, login_epoch: epoch, refresh,
                ticket: std::sync::Arc::downgrade(&ticket), data: data.clone() });
        }
        self.reads.retain(|(request, after)| {
            if refresh < *after { return true; }
            if request.identifies(owner, epoch) {
                let confirmed = result.as_ref().is_some_and(|data| request.confirmed_by(data));
                sink(Event::NotificationReadReceipt { request: request.clone(), confirmed });
            }
            false
        });
    }
}

#[cfg(test)]
#[test]
fn notification_read_cannot_follow_an_old_inbox() {
    let (tx, rx) = std::sync::mpsc::channel();
    let out: Sink = std::sync::Arc::new(move |e| tx.send(e).unwrap());
    let mut state = crate::State::default();
    let mut inbox = Inbox::default();
    let snapshot = |read| model::Notifications {
        unread: if read { 0 } else { 1 },
        items: vec![model::Notification { id: 7, read, ..Default::default() }],
        ..Default::default()
    };
    state.apply(&Event::Link(Link::Online));
    state.apply(&Event::LoggedIn { steam_id: 1, account: "fixture".into() });
    state.apply(&Event::LaunchEpoch { owner: 1, epoch: 10 });
    inbox.begin(1, 10).unwrap();
    inbox.finish(Some(snapshot(false)), 1, 10, &out);
    for e in rx.try_iter() { state.apply(&e); }
    let Some(Command::MarkNotificationsRead { ticket, ids, read }) = state.notification_read(Some(7)) else { panic!() };
    assert!(inbox.can_read(&ticket, &ids, &read, 1, 10));
    assert!(!inbox.can_read(&ticket, &ids, &read, 1, 10));
    state.note_notification_queued(read.clone());
    let after = inbox.begin(1, 10).unwrap();
    inbox.reads.push((read, after));
    inbox.finish(None, 1, 10, &out);
    for e in rx.try_iter() { state.apply(&e); }
    assert_eq!(state.notifications.as_ref().unwrap().unread, 1);
    assert_eq!(state.notification_read_status(Some(7)), crate::NotificationReadStatus::Failed);
    let Some(Command::MarkNotificationsRead { ticket: retry, ids, read }) = state.notification_read(Some(7)) else { panic!() };
    assert!(inbox.can_read(&retry, &ids, &read, 1, 10));
    state.note_notification_queued(read.clone());
    let after = inbox.begin(1, 10).unwrap();
    inbox.reads.push((read.clone(), after));
    inbox.finish(Some(snapshot(true)), 1, 10, &out);
    for e in rx.try_iter() { state.apply(&e); }
    assert_eq!(state.notification_read_status(Some(7)), crate::NotificationReadStatus::Read);
    assert_eq!(state.notifications.as_ref().unwrap().unread, 0);
    assert!(!inbox.accepts(&ticket));
    assert!(!inbox.can_read(&retry, &ids, &read, 1, 11));
    state.apply(&Event::LoggedIn { steam_id: 1, account: "fixture".into() });
    state.apply(&Event::LaunchEpoch { owner: 1, epoch: 11 });
    state.apply(&Event::NotificationReadReceipt { request: read, confirmed: true });
    assert_eq!(state.notification_read_status(Some(7)), crate::NotificationReadStatus::Unknown);
    state.apply(&Event::Link(Link::Offline));
    assert!(state.notification_read(None).is_none());
}


#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct RegionProbeTicket {
    owner: SteamId,
    epoch: u64,
    request_id: u64,
}

impl RegionProbeTicket {
    fn current(self, owner: SteamId, epoch: u64) -> bool {
        self.owner != 0 && self.owner == owner
            && self.epoch != 0 && self.epoch == epoch && self.request_id != 0
    }

    fn receipt(self, regions: Vec<model::DownloadRegion>) -> crate::RegionProbeReceipt {
        crate::RegionProbeReceipt {
            owner: self.owner, epoch: self.epoch, request_id: self.request_id, regions,
        }
    }
}

/// Admission and publication both belong to the serialized login actor. A
/// detached worker may finish after a new request or epoch, but may never
/// turn its payload into a receipt for that new request.
#[derive(Default)]
struct RegionProbeGate {
    latest: Option<RegionProbeTicket>,
    pending: bool,
}

impl RegionProbeGate {
    fn admit(&mut self, ticket: RegionProbeTicket, owner: SteamId, epoch: u64) -> bool {
        // A signed-in offline account is eligible too: the region probe does
        // not require an authenticated CM transport. No online-link predicate.
        if !ticket.current(owner, epoch) || self.latest.is_some_and(|latest| {
            latest.owner == owner && latest.epoch == epoch
                && latest.request_id >= ticket.request_id
        }) {
            return false;
        }
        self.latest = Some(ticket);
        self.pending = true;
        true
    }

    fn finish(&mut self, receipt: crate::RegionProbeReceipt, owner: SteamId, epoch: u64, sink: &Sink) -> bool {
        let ticket = RegionProbeTicket {
            owner: receipt.owner, epoch: receipt.epoch, request_id: receipt.request_id,
        };
        if !ticket.current(owner, epoch) || self.latest != Some(ticket) || !self.pending {
            return false;
        }
        // Consume before publication: duplicate or superseded completions cannot
        // become a new result. The UI additionally checks its still-live view ticket.
        self.pending = false;
        sink(Event::Regions(receipt));
        true
    }
}

#[cfg(test)]
#[test]
fn ui_w25_region_probe_rejects_mismatched_and_superseded_tickets_without_publishing() {
    let (tx, rx) = std::sync::mpsc::channel();
    let sink: Sink = std::sync::Arc::new(move |event| { tx.send(event).unwrap(); });
    let mut gate = RegionProbeGate::default();
    let old = RegionProbeTicket { owner: 41, epoch: 9, request_id: 1 };
    let latest = RegionProbeTicket { request_id: 2, ..old };
    assert!(!gate.admit(RegionProbeTicket { owner: 0, ..old }, 41, 9));
    assert!(!gate.admit(RegionProbeTicket { owner: 42, ..old }, 41, 9));
    assert!(!gate.admit(RegionProbeTicket { epoch: 0, ..old }, 41, 9));
    assert!(!gate.admit(RegionProbeTicket { epoch: 8, ..old }, 41, 9));
    assert!(!gate.admit(RegionProbeTicket { request_id: 0, ..old }, 41, 9));
    assert!(gate.admit(old, 41, 9));
    assert!(!gate.admit(old, 41, 9));
    assert!(gate.admit(latest, 41, 9));
    assert!(!gate.admit(old, 41, 9));
    assert!(!gate.finish(old.receipt(Vec::new()), 41, 9, &sink));
    assert!(!gate.finish(latest.receipt(Vec::new()), 42, 9, &sink));
    assert!(!gate.finish(latest.receipt(Vec::new()), 41, 10, &sink));
    assert!(rx.try_recv().is_err());

    let region = model::DownloadRegion {
        cell_id: 7, name: "synthetic".into(), speed_kbps: Some(42), ..Default::default()
    };
    assert!(gate.finish(latest.receipt(vec![region]), 41, 9, &sink));
    let Event::Regions(receipt) = rx.try_recv().expect("exact current result") else { panic!("wrong event") };
    assert_eq!((receipt.owner, receipt.epoch, receipt.request_id), (41, 9, 2));
    assert_eq!(receipt.regions.len(), 1);
    assert_eq!(receipt.regions[0].cell_id, 7);
    assert_eq!(receipt.regions[0].speed_kbps, Some(42));
    assert!(!gate.finish(latest.receipt(Vec::new()), 41, 9, &sink));
    assert!(!gate.admit(latest, 41, 9));
    assert!(rx.try_recv().is_err());
}

#[cfg(test)]
#[test]
fn ui_w25_region_probe_offline_owner_keeps_capability_but_relogin_retires_old_worker() {
    // The actor uses the same admission and return gate in its signed-in
    // offline loop. An absent CM connection does not invalidate this local
    // account/epoch or fabricate a result. No actual network/Steam calls.
    let (tx, rx) = std::sync::mpsc::channel();
    let sink: Sink = std::sync::Arc::new(move |event| { tx.send(event).unwrap(); });
    let mut gate = RegionProbeGate::default();
    let offline = RegionProbeTicket { owner: 41, epoch: 12, request_id: 20 };
    let mut state = crate::State::default();
    // Mirror the event sequence used by Online::start_offline.
    state.apply(&Event::Link(Link::Offline));
    state.apply(&Event::LoggedIn { steam_id: 41, account: "synthetic".into() });
    state.apply(&Event::LaunchEpoch { owner: 41, epoch: 12 });
    assert!(!state.online());
    assert_eq!((state.steam_id, state.launch_epoch), (41, 12));
    assert!(gate.admit(offline, state.steam_id, state.launch_epoch));
    assert!(gate.finish(offline.receipt(Vec::new()), state.steam_id, state.launch_epoch, &sink));
    assert!(matches!(rx.try_recv(), Ok(Event::Regions(crate::RegionProbeReceipt {
        owner: 41, epoch: 12, request_id: 20, ..
    }))));
    let retired = RegionProbeTicket { request_id: 21, ..offline };
    assert!(gate.admit(retired, 41, 12));
    // Reconnect or same-owner relogin installs a new launch epoch.
    assert!(!gate.finish(retired.receipt(Vec::new()), 41, 13, &sink));
    let fresh = RegionProbeTicket { epoch: 13, request_id: 1, ..offline };
    assert!(gate.admit(fresh, 41, 13));
    assert!(!gate.finish(retired.receipt(Vec::new()), 41, 13, &sink));
    assert!(!gate.admit(retired, 41, 13));
    assert!(rx.try_recv().is_err());
    // Even empty genuine results retain their original ticket.
    assert!(gate.finish(fresh.receipt(Vec::new()), 41, 13, &sink));
    assert!(matches!(rx.try_recv(), Ok(Event::Regions(crate::RegionProbeReceipt {
        owner: 41, epoch: 13, request_id: 1, ..
    }))));
    let switched = RegionProbeTicket { owner: 42, epoch: 14, request_id: 1 };
    assert!(gate.admit(switched, 42, 14));
    assert!(!gate.finish(fresh.receipt(Vec::new()), 42, 14, &sink));
    assert!(rx.try_recv().is_err());
    assert!(gate.finish(switched.receipt(Vec::new()), 42, 14, &sink));
    assert!(matches!(rx.try_recv(), Ok(Event::Regions(crate::RegionProbeReceipt {
        owner: 42, epoch: 14, request_id: 1, ..
    }))));
    assert!(rx.try_recv().is_err());
}

// Capture the actual viewer separately from the target profile, before any
// web authentication or detached I/O. A successful public fallback and a
// denial/error have the same lifetime as the originating request.
#[derive(Clone, Copy)]
struct CardSetReadScope {
    viewer: SteamId,
    login_epoch: u64,
    steam_id: SteamId,
    app_id: AppId,
    foil: bool,
}

impl CardSetReadScope {
    fn capture(viewer: SteamId, login_epoch: u64, steam_id: SteamId,
               app_id: AppId, foil: bool, link: Link) -> Option<Self> {
        (viewer != 0 && login_epoch != 0 && steam_id != 0 && app_id != 0
            && link == Link::Online)
            .then_some(Self { viewer, login_epoch, steam_id, app_id, foil })
    }

    fn receipt(self, result: Result<model::CardSet, String>) -> Event {
        Event::CardSetSnapshot {
            viewer: self.viewer, login_epoch: self.login_epoch,
            steam_id: self.steam_id, app_id: self.app_id, foil: self.foil, result,
        }
    }
}

#[test]
fn w26_cardset_original_scope_and_revoked_sink_reject_late_delivery() {
    use std::sync::{Arc, mpsc};
    let (tx, rx) = mpsc::channel();
    let sink: Sink = Arc::new(move |event| { let _ = tx.send(event); });
    let old = login_events::LoginEvents::new(&sink);
    // The dedicated always-scoped channel does not require adding each new
    // event variant to the profile event classifier.
    let late = old.chat.clone();
    let original = CardSetReadScope::capture(7, 11, 8, 42, true, Link::Online).unwrap();
    assert!(CardSetReadScope::capture(0, 11, 8, 42, true, Link::Online).is_none());
    assert!(CardSetReadScope::capture(7, 0, 8, 42, true, Link::Online).is_none());
    assert!(CardSetReadScope::capture(7, 11, 0, 42, true, Link::Online).is_none());
    assert!(CardSetReadScope::capture(7, 11, 8, 0, true, Link::Online).is_none());
    assert!(CardSetReadScope::capture(7, 11, 8, 42, true, Link::Offline).is_none());
    late(original.receipt(Err("fixture denial".into())));
    assert!(matches!(rx.try_recv(), Ok(Event::CardSetSnapshot {
        viewer: 7, login_epoch: 11, steam_id: 8, app_id: 42, foil: true, result: Err(_),
    })));
    drop(old);
    let current = login_events::LoginEvents::new(&sink);
    late(original.receipt(Ok(model::CardSet::default())));
    assert!(rx.try_recv().is_err());
    let retry = CardSetReadScope::capture(7, 12, 8, 42, true, Link::Online).unwrap();
    (current.chat)(retry.receipt(Ok(model::CardSet { title: "fixture retry".into(), ..Default::default() })));
    assert!(matches!(rx.try_recv(), Ok(Event::CardSetSnapshot {
        viewer: 7, login_epoch: 12, steam_id: 8, app_id: 42, foil: true, result: Ok(_),
    })));
    assert!(rx.try_recv().is_err());
}

type SaleAssetSnapshot = std::sync::Arc<std::sync::OnceLock<HashMap<u64, (String, Option<f64>, u64)>>>;

/// Data the online loop keeps between messages.
fn next_launch_epoch() -> u64 {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
}

/// Frozen job remains in this session only, never restored as an ordinary Install.
struct ActiveFrozenDlc {
    language: Option<crate::game_language::ContentRequest>,
    plan: std::sync::Arc<crate::download::FrozenDlcPlan>,
    live: std::sync::Arc<std::sync::atomic::AtomicBool>,
    expires: std::time::Instant,
    receipt: Option<bool>,
}
impl ActiveFrozenDlc {
    fn can_accept(&self, proof: &crate::download::FrozenDlcReady, owner: SteamId, epoch: u64,
        active: Option<&(AppId, std::sync::Arc<depot::Progress>)>,
        now: std::time::Instant) -> bool {
        use std::sync::atomic::Ordering::Acquire;
        self.receipt.is_none() && std::sync::Arc::ptr_eq(&self.plan, &proof.plan)
            && self.live.load(Acquire) && now < self.expires
            && proof.plan.matches_scope(owner, epoch) && proof.plan.matches_target(&proof.resolved)
            && active.is_some_and(|(id,p)| *id == self.plan.app_id
                && std::sync::Arc::ptr_eq(p, &proof.progress)
                && !p.cancel.load(Acquire) && !p.ended.load(Acquire))
    }

    fn report(&mut self, accepted: bool, sink: &Sink) {
        if self.receipt.is_some() { return; }
        self.receipt = Some(accepted);
        if let Some(job)=&self.language {
            use crate::game_language::ContentPhase::*;
            job.report(if accepted {Accepted} else {Rejected}); return;
        }
        sink(Event::DlcPlanReceipt { owner: self.plan.owner, login_epoch: self.plan.login_epoch,
            app_id: self.plan.app_id, ticket: self.plan.ticket, accepted });
    }
}

#[derive(Default)]
struct InspectionEpoch {
    live: std::sync::Arc<std::sync::Mutex<Option<(SteamId, u64, u64)>>>,
    latest_current_config: std::sync::Arc<std::sync::atomic::AtomicU64>,
    // A lifetime, not a reusable numeric identity. Only the active actor owns
    // the strong witness, under the same lock used to admit and publish.
    current_lifetime: std::sync::Mutex<std::sync::Arc<()>>,
}

impl InspectionEpoch {
    fn activate(&self, owner: SteamId, epoch: u64, generation: u64) {
        let mut live = self.live.lock().unwrap_or_else(|e| e.into_inner());
        if *live != Some((owner, epoch, generation)) {
            *self.current_lifetime.lock().unwrap_or_else(|p| p.into_inner()) = Default::default();
            if let Some((old_owner, old_epoch, old_generation)) = live.take() {
                crate::input_config::retire_inspections(old_owner, old_epoch, old_generation);
            }
            *live = Some((owner, epoch, generation));
        }
    }

    fn retire(&self) {
        let mut live = self.live.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((owner, epoch, generation)) = live.take() {
            *self.current_lifetime.lock().unwrap_or_else(|p| p.into_inner()) = Default::default();
            crate::input_config::retire_inspections(owner, epoch, generation);
        }
    }
}

// Keep rank updates and final replies under the existing login/transport
// scope lock so a replacement cannot interleave with publishing an old preview.
#[derive(Clone)]
struct CurrentControllerGuard {
    live: std::sync::Arc<std::sync::Mutex<Option<(SteamId, u64, u64)>>>,
    latest: std::sync::Arc<std::sync::atomic::AtomicU64>,
    lifetime: std::sync::Weak<()>,
    scope: (SteamId, u64, u64),
    order: u64,
}

impl InspectionEpoch {
    fn claim_current_controller(&self, scope: (SteamId, u64, u64), order: u64) -> Option<CurrentControllerGuard> {
        let live = self.live.lock().unwrap_or_else(|e| e.into_inner());
        if *live != Some(scope) || self.latest_current_config.fetch_max(order, std::sync::atomic::Ordering::Relaxed) >= order {
            return None;
        }
        Some(CurrentControllerGuard {
            live: self.live.clone(), latest: self.latest_current_config.clone(), scope, order,
            lifetime: std::sync::Arc::downgrade(&*self.current_lifetime.lock().unwrap_or_else(|p| p.into_inner())),
        })
    }
}

impl CurrentControllerGuard {
    fn read<R>(&self, f: impl FnOnce(bool) -> R) -> R {
        let live = self.live.lock().unwrap_or_else(|e| e.into_inner());
        f(*live == Some(self.scope) && self.lifetime.strong_count() > 0 && self.latest.load(std::sync::atomic::Ordering::Relaxed) == self.order)
    }
}

#[cfg(test)]
#[test]
fn w52_current_controller_guard_retires_on_replacement_and_transport_loss() {
    let epoch = InspectionEpoch::default();
    let owner = model::account_to_steam_id(u32::MAX - 21);
    let first = (owner, 22, 0);
    epoch.activate(first.0, first.1, first.2);
    let old = epoch.claim_current_controller(first, 1).unwrap();
    let newer = epoch.claim_current_controller(first, 2).unwrap();
    assert!(!old.read(|live| live));
    assert!(newer.read(|live| live));
    assert!(epoch.claim_current_controller(first, 2).is_none());
    epoch.retire();
    assert!(!newer.read(|live| live));
    // Re-activating an identical visible tuple cannot resurrect an old lease.
    epoch.activate(first.0, first.1, first.2);
    assert!(!newer.read(|live| live));
    let next = (owner, 22, 1);
    epoch.activate(next.0, next.1, next.2);
    assert!(epoch.claim_current_controller(first, 3).is_none());
    assert!(epoch.claim_current_controller(next, 3).unwrap().read(|live| live));
}

impl Drop for InspectionEpoch {
    fn drop(&mut self) { self.retire(); }
}

#[cfg(test)]
#[test]
fn ui_w18_inspection_scope_retirement_rejects_old_worker_after_same_owner_relogin() {
    let guard = InspectionEpoch::default();
    let fixture_owner = u64::MAX - 21;
    guard.activate(fixture_owner, 7, 0);
    let old_worker = guard.live.clone();
    assert_eq!(*old_worker.lock().unwrap(), Some((fixture_owner, 7, 0)));
    guard.retire();
    assert_eq!(*old_worker.lock().unwrap(), None);
    guard.activate(fixture_owner, 7, 1);
    assert_eq!(*old_worker.lock().unwrap(), Some((fixture_owner, 7, 1)));
    guard.activate(fixture_owner, 8, 2);
    assert_ne!(*old_worker.lock().unwrap(), Some((fixture_owner, 7, 0)));
    assert_eq!(*old_worker.lock().unwrap(), Some((fixture_owner, 8, 2)));
    drop(guard);
    assert_eq!(*old_worker.lock().unwrap(), None);
}

// Separate observer of the already authenticated Family response. Missing
// role/snapshot does not grant a read. Forwarding family events is unchanged.
type HomeThreadPolicy = (bool, Option<(u64, Arc<std::sync::atomic::AtomicBool>)>);

#[derive(Default)]
struct HomeThreadFamily(Arc<std::sync::Mutex<HomeThreadPolicy>>, bool);

impl Clone for HomeThreadFamily {
    fn clone(&self) -> Self { Self(self.0.clone(), false) }
}

impl Drop for HomeThreadFamily {
    fn drop(&mut self) {
        // Only the Online owner retires, not an observer/sink clone.
        if self.1 { self.retire(); }
    }
}

impl HomeThreadFamily {
    fn connected() -> Self { Self(Arc::new(std::sync::Mutex::new((true, None))), true) }

    fn retire(&self) {
        if let Ok(mut state) = self.0.lock() {
            state.0 = false;
            if let Some((_, lease)) = state.1.take() {
                lease.store(false, std::sync::atomic::Ordering::Release);
            }
        }
    }

    fn observe(&self, owner: SteamId, event: &Event) {
        let next = match event {
            Event::Family { steam_id, result } if *steam_id == owner =>
                result.as_ref().ok().and_then(|status| crate::HomeFriendThreadVisit::adult_family(owner, status)),
            Event::FamilyAction(Ok(_)) => None,
            _ => return,
        };
        let Ok(mut state) = self.0.lock() else { return; };
        if !state.0 { return; }
        let known = &mut state.1;
        if known.as_ref().map(|(id, _)| *id) != next {
            if let Some((_, retired)) = known.take() {
                retired.store(false, std::sync::atomic::Ordering::Release);
            }
            *known = next.map(|id| (id, Arc::new(std::sync::atomic::AtomicBool::new(true))));
        }
    }

    fn permit(&self, family: u64) -> Option<crate::HomeFriendThreadAccess> {
        let known = self.0.lock().ok()?;
        let (id, live) = known.1.as_ref()?;
        (*id == family).then(|| crate::HomeFriendThreadAccess(Arc::downgrade(live)))
    }
}

#[cfg(test)]
#[test]
fn w52_home_thread_family_requires_positive_adult_and_retires_old_receipts() {
    let policy = HomeThreadFamily::connected();
    let observer = policy.clone();
    let roster = |role| model::FamilyStatus {
        role,
        family: Some(model::Family {
            id: 2, members: vec![model::FamilyMember { steam_id: 7, role, ..Default::default() }],
            ..Default::default()
        }),
        ..Default::default()
    };
    let answer = |steam_id, result| Event::Family { steam_id, result };
    observer.observe(7, &answer(8, Ok(roster(model::FamilyRole::Adult))));
    assert!(observer.permit(2).is_none());
    observer.observe(7, &answer(7, Ok(model::FamilyStatus::default())));
    assert!(observer.permit(2).is_none());
    observer.observe(7, &answer(7, Ok(roster(model::FamilyRole::Child))));
    assert!(observer.permit(2).is_none());
    observer.observe(7, &answer(7, Ok(roster(model::FamilyRole::Adult))));
    let first = observer.permit(2).unwrap();
    assert!(first.is_current());
    observer.observe(7, &answer(7, Err("fixture unverified".into())));
    assert!(!first.is_current());
    observer.observe(7, &answer(7, Ok(roster(model::FamilyRole::Adult))));
    let renewed = observer.permit(2).unwrap();
    assert!(renewed.is_current());
    assert!(!first.is_current());
    drop(policy);
    observer.observe(7, &answer(7, Ok(roster(model::FamilyRole::Adult))));
    assert!(!renewed.is_current());
    assert!(observer.permit(2).is_none());
}

struct HomeThreadRead {
    request: crate::HomeFriendThreadRequest,
    generation: u64,
    access: crate::HomeFriendThreadAccess,
    task: std::pin::Pin<Box<dyn Future<Output=crate::feed::FriendThreadReceipt> + Send>>,
}

impl HomeThreadRead {
    fn live(request: &crate::HomeFriendThreadRequest, st: &Online) -> bool {
        st.live_social() && st.account != "demo" && st.voice.friends_ready
            && request.target.home_transport(st.me, st.launch_epoch)
                .is_some_and(|friend| st.friends.get(&friend) == Some(&Relationship::Friend))
            && (request.current())()
    }

    fn start(request: crate::HomeFriendThreadRequest, st: &Online) -> Option<Self> {
        let Some(access) = st.home_thread_family.permit(request.family_id).filter(|p| p.is_current())
            .filter(|_| Self::live(&request, st)) else {
                request.send(crate::HomeFriendThreadReply::Unknown);
                return None;
            };
        let current = request.current();
        let lease = crate::HomeFriendThreadAccess(access.0.clone());
        let (conn, target, cursor, attempt) = (
            st.conn.clone(), request.target.clone(), request.cursor.clone(), request.attempt,
        );
        // Polled by the session select loop, rather than a detached worker.
        // The owning actor rechecks its live friendship before each poll;
        // the worker checks the visit/family leases again at each RPC boundary.
        let task = Box::pin(async move {
            crate::feed::read_friend_status_thread(&conn, &target, cursor.as_ref(), attempt,
                || (current() && lease.is_current()).then(|| (target.clone(), attempt))).await
        });
        Some(Self { request, generation: st.generation, access, task })
    }

    fn current(&self, st: &Online) -> bool {
        self.generation == st.generation && self.access.is_current() && Self::live(&self.request, st)
    }
}

async fn next_home_thread_read(job: &mut Option<HomeThreadRead>) -> crate::feed::FriendThreadReceipt {
    match job {
        Some(job) => job.task.as_mut().await,
        None => std::future::pending().await,
    }
}

struct Online {
    osk_read: OskListRead,
    home_thread_family: HomeThreadFamily,
    launch_epoch: u64,
    legacy_link_floor: u64,
    inspection_epoch: InspectionEpoch,
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    move_scope: StorageMoveScope,
    handoffs: Handoffs,
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    steam_exit: SteamExitReview,
    conn: Connection,
    conn_tx: tokio::sync::watch::Sender<Connection>,
    voice: VoiceTransport,
    beta_access: beta_access::BetaAccess,
    me: SteamId,
    account: String,
    friends: HashMap<SteamId, Relationship>,
    personas: HashMap<SteamId, Persona>,
    apps: HashMap<AppId, OwnedApp>,
    playing: Option<AppId>,
    /// Process ids of games we started.
    running: HashMap<AppId, u32>,
    /// Reserve the slot, input and IPC before the first verified game window.
    pending_play: HashSet<AppId>,
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    native_pending_launches: NativePendingLaunches,
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    stop_routes: HashMap<AppId, odin_stop::Gate<StopScope>>,
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    stop_reviews: StopReviewRegistry,
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    native_hdr: Option<odin_observer::hdr::Lease>,
    /// Per-game stop flags to cancel launch waits or post-exit grace immediately.
    stop_flags: HashMap<AppId, std::sync::Arc<std::sync::atomic::AtomicBool>>,
    cell_id: u32,
    /// Content host the player picked (a partner CDN), tried first.
    download_host: Option<String>,
    /// Games whose names we've looked up (not in the library).
    names_asked: std::collections::HashSet<AppId>,
    /// Your nicknames for people.
    nicknames: HashMap<SteamId, String>,
    /// Download region the player picked (overrides the login's region).
    download_cell: Option<u32>,
    /// Steam Cloud: where `userdata` is, and games the player turned it off for.
    steam_root: Option<std::path::PathBuf>,
    // Set only by account-scoped CloudPreferences, not legacy CloudSettings.
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    steam_root_owner: Option<SteamId>,
    auto_cloud: cloud_policy::Policy,
    cloud_tx: mpsc::UnboundedSender<CloudUpdate>,
    cloud_active: HashMap<AppId, (u64, Option<u64>)>,
    cloud_review_sources: HashMap<AppId, crate::CloudReportSource>,
    // Actor-issued report identity and exact held launch authority, never inferred from AppID.
    cloud_review_origins: HashMap<AppId, (std::sync::Arc<()>, Option<crate::LaunchScope>, std::path::PathBuf, Option<crate::LaunchArgs>)>,
    // While an exact held report is refreshing (including a failed refresh),
    // its old capability is not eligible for another destructive confirmation.
    cloud_retry_blocked: HashMap<AppId, std::sync::Arc<()>>,
    cloud_choices: HashMap<AppId, (crate::CloudChoiceTicket, Option<crate::LaunchScope>)>,
    download_settings_seen: [u64; 2],
    peer_content_settings: crate::peer_content::Gate,
    notification_preferences: notifications::Gate,
    private_apps: private_apps::Gate,
    cloud_runs: HashMap<AppId, crate::cloud::ownership::Run>,
    cloud_reviews: HashMap<AppId, crate::cloud::Review>,
    cloud_turn: u64,
    cloud_pending_read: std::sync::atomic::AtomicU64,
    cloud_report_read: u64,
    /// Install folders of games we started (for the upload after they close).
    launched_dirs: HashMap<AppId, std::path::PathBuf>,
    queue: std::collections::VecDeque<crate::download::InstallRequest>,
    language_licenses: Option<(u64,crate::CurrentCatalogLicense)>,
    frozen_dlc_seen: HashSet<(u64, u64)>,
    frozen_dlc_active: Option<ActiveFrozenDlc>,
    active: Option<(AppId, std::sync::Arc<depot::Progress>)>,
    throttle: crate::download::WorkerThrottle,
    download_games: HashSet<AppId>,
    manual_requests: HashSet<AppId>,
    manual_catalog: ManualDownloadCatalog,
    manual_app_tx: mpsc::UnboundedSender<ManualAppReceipt>,
    free_tools: FreeToolGate,
    free_tool_tx: mpsc::UnboundedSender<FreeToolEvent>,
    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
    restored_paused: HashSet<AppId>,
    /// The running download's request, kept so it can be saved and resumed.
    active_req: Option<crate::download::InstallRequest>,
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    active_copy: Option<cloud_policy::CopyUse>,
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    verify_copies: HashMap<AppId, cloud_policy::CopyUse>,
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    held: crate::download::held::Queue,
    /// Unfinished downloads from the last run were put back in the queue.
    downloads_restored: bool,
    /// The library came from Steam this session (not just the saved copy
    /// shown at start-up). Installs wait for it: the saved depot info may be
    /// out of date.
    apps_fresh: bool,
    /// Games whose files are being verified, with the check's progress.
    verifying: HashMap<AppId, std::sync::Arc<local::manage::Progress>>,
    integrity_verifies: HashMap<AppId, IntegrityVerifyWork>,
    integrity_verify_seen: HashMap<AppId, u64>,
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    legacy_verify_issued: HashMap<AppId, u64>,
    limit_kbps: u64,
    concurrency: u32,
    refresh_token: String,
    /// Short-lived web token for steamcommunity.com (memory only).
    web: crate::market::OwnedWebCache,
    // Replace the cell at request time. A stale async reply can fill only its old cell.
    sale_assets: HashMap<(AppId, u64), SaleAssetSnapshot>,
    sale_rules: HashMap<(AppId, String), std::sync::Arc<std::sync::OnceLock<model::fees::Rules>>>,
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    collection_epoch: Option<(u64, login_events::LoginEvents)>,
    // A reconnect can retain the login and app while replacing the connection.
    workshop_events: std::sync::Arc<login_events::LoginEvents>,
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    workshop_since: u64,
    // Revoke writes on disconnect and older reads when a fresher snapshot is requested.
    profile_events: login_events::LoginEvents,
    profile_read: Option<login_events::LoginEvents>,
    discovery_reads:crate::discovery::QueueReadLane,
    // Revoke even same-account family replies at the connection boundary.
    family_events: login_events::LoginEvents,
    family_launch: crate::family::FamilyLaunchSnapshot,
    store_recs_attempt: u64,
    family_gate: std::sync::Arc<tokio::sync::Mutex<()>>,
    rich_presence: std::sync::Arc<crate::rich_presence::RichPresenceCache>,
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    family_since: u64,
    inbox: Inbox,
    cart: cart_scope::Scope,
    inventory_writes: inventory_scope::Scope,
    review_scope: review_scope::Scope,
    wishlist: wishlist_sync::Worker,
    /// Pipe that games with our steamclient DLL talk to.
    ipc: crate::ipc::Server,
    /// Account + connection-epoch guard for friend game/lobby joins.
    join_epoch: friend_join::JoinEpoch,
    /// Each running game's token on that pipe.
    launch_tokens: HashMap<AppId, String>,
    // Privacy intent is frozen for each actual managed Steamclient launch.
    network_privacy_login: crate::network_privacy::LoginLease,
    network_privacy_launches: HashMap<AppId, crate::network_privacy::LaunchPolicy>,
    launch_layouts: HashMap<AppId, std::sync::Arc<tokio::sync::Mutex<crate::input_config::LaunchLayout>>>,
    // One actor-owned lifetime for the actual spawned instance, never AppID alone.
    layout_authority: HashMap<AppId, (u64, std::sync::Arc<std::sync::atomic::AtomicBool>)>,
    /// Games we read non-Xbox controllers for (see pads.rs).
    pad_users: HashSet<AppId>,
    /// Games backed by OS virtual Xbox 360 pads (`app_id -> include_xbox`).
    vpad_users: HashMap<AppId, bool>,
    /// Games the official Steam client runs (anti-cheat), by install folder.
    official: HashMap<AppId, std::path::PathBuf>,
    /// Games stopped because their Steam DRM refused our steamclient: Play
    /// starts them again (on Valve's engine) once they've closed.
    drm_relaunch: std::collections::HashSet<AppId>,
    /// Two-letter country of this connection.
    country: String,
    /// The wallet's Steam currency code, once known (prices and cart country).
    wallet_currency: Option<i32>,
    /// Reject delayed prices, errors and rates after a currency change or reconnect.
    quote_events: Option<login_events::LoginEvents>,
    /// Auth session tickets for games with our steamclient.
    auth: crate::ipc::SharedAuth,
    /// Online, offline mode or reconnecting.
    link: Link,
    /// The reconnect running now was a "Go online" from offline mode.
    from_offline: bool,
    /// Bumped for every new connection (tells stale checks apart).
    generation: u64,
    /// When Steam last sent anything (to spot a connection gone silent).
    last_rx: std::time::Instant,
    probing: bool,
    /// The status the player chose (set again after reconnecting).
    persona_state: PersonaState,
    /// Games running while not connected: (start, in offline mode).
    unconnected_play: HashMap<AppId, (u64, bool)>,
    /// The running download was paused because the connection dropped.
    auto_paused: bool,
    /// Automatic downloads are allowed (the "Automatic updates" setting). When
    /// off, downloads aren't resumed by themselves on startup.
    auto_downloads: bool,
    /// The offline cache needs writing; when it was last written.
    cache_dirty: bool,
    cache_refresh: offline::CacheRefresh,
    catalog_worker: CatalogWorker,
    store_os: library::StoreOsLane,
    catalog_retry: CatalogRetryState,
    cache_gaps: std::sync::Arc<pics::Gaps>,
    cache_saved: std::time::Instant,
    active_groups: crate::chat_groups::ActiveGroups,
    /// Games compiling their shaders before launch; set to skip the rest.
    shader_jobs: HashMap<AppId, std::sync::Arc<std::sync::atomic::AtomicBool>>,
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    odin_shader_jobs: HashMap<AppId, OdinShaderJob>,
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    odin_install_jobs: HashMap<AppId, crate::ShaderPreparationTicket>,
    /// A pending first-run setup owns the launch until the worker returns.
    prefix_setups: launch::odin_helper::PrefixSetups,
}

// The existing free-license command is a server-validated, no-purchase
// request. A nonempty package reply is an acknowledgement, NOT entitlement.
async fn request_free_only(conn:&Connection,app_id:AppId)->Result<(),String> {
    match conn.request(emsg::CLIENT_REQUEST_FREE_LICENSE, &CMsgClientRequestFreeLicense { appids: vec![app_id] }).await {
        Ok(p) => match p.body::<CMsgClientRequestFreeLicenseResponse>() {
            // Steam answers OK even when it grants nothing (not free here).
            Ok(r) if r.eresult() == 1 && (r.granted_appids.contains(&app_id) || !r.granted_packageids.is_empty()) => Ok(()),
            Ok(r) if r.eresult() == 1 => Err("Steam didn't add it: this game isn't free in your region, or you already have it.".to_string()),
            Ok(r) => Err(format!("Steam refused (error {})", r.eresult())),
            Err(e) => Err(e.to_string()),
        },
        Err(e) => Err(e.to_string()),
    }
}

#[derive(Clone,Copy,PartialEq,Eq,Debug)]
struct FreeToolTicket {owner:SteamId,generation:u64,app_id:AppId}
enum FreeToolEvent { Metadata(FreeToolTicket,Option<OwnedApp>), Reply(FreeToolTicket,bool), Timeout(FreeToolTicket) }
#[derive(Clone,Copy,PartialEq,Eq,Debug)]
enum FreeToolStage { Metadata, Requesting, WaitingMembership }
#[derive(Default)]
struct FreeToolGate {
    // Online is recreated on every authenticated login. Reconnect revokes
    // pending work but cannot reset the once-per-login attempt limit.
    clicks:HashSet<AppId>, attempted:HashSet<(SteamId,AppId)>,
    // Set when the free-only request is authorized. Neither its result nor a
    // cached OwnedApp can discharge this; only an accepted package receipt can.
    required:HashSet<(SteamId,AppId)>,
    active:HashMap<AppId,(FreeToolTicket,FreeToolStage,std::sync::Arc<()>)>,
}
impl FreeToolGate {
    fn begin(&mut self,t:FreeToolTicket)->bool {
        if t.owner==0 || t.app_id==0 || !self.clicks.contains(&t.app_id)
            || !self.attempted.insert((t.owner,t.app_id)) {return false;}
        self.active.insert(t.app_id,(t,FreeToolStage::Metadata,Default::default()));true
    }
    fn at(&self,t:FreeToolTicket,stage:FreeToolStage)->bool {
        self.active.get(&t.app_id).is_some_and(|(a,s,_)|*a==t && *s==stage)
    }
    fn offer(&mut self,t:FreeToolTicket,app:Option<&OwnedApp>)->Option<std::sync::Weak<()>> {
        if !self.at(t,FreeToolStage::Metadata){return None;}
        // Tool is only eligibility to ASK the free-only endpoint, not proof
        // of a free price or ownership. No trusted is_free flag is carried
        // for non-Tools by targeted PICS/OwnedApp, so decline those here.
        if !app.is_some_and(|a|a.app_id==t.app_id && a.kind=="tool") {
            self.active.remove(&t.app_id);return None;
        }
        let (_,stage,permit)=self.active.get_mut(&t.app_id)?;
        self.required.insert((t.owner,t.app_id));
        *stage=FreeToolStage::Requesting;Some(std::sync::Arc::downgrade(permit))
    }
    fn reply(&mut self,t:FreeToolTicket,accepted:bool)->bool {
        if !self.at(t,FreeToolStage::Requesting){return false;}
        if !accepted {self.active.remove(&t.app_id);return false;}
        self.active.get_mut(&t.app_id).unwrap().1=FreeToolStage::WaitingMembership;
        true
    }
    fn accept_owned(&mut self,owner:SteamId,owned:&HashSet<AppId>) {
        let confirmed:Vec<_>=self.required.iter().filter_map(|(o,id)|(*o==owner && owned.contains(id)).then_some(*id)).collect();
        for id in confirmed {self.required.remove(&(owner,id));self.forget(id);}
    }
    fn forget(&mut self,id:AppId) {self.clicks.remove(&id);self.active.remove(&id);}
    fn disconnect(&mut self) {self.clicks.clear();self.active.clear();}
}

// Manual installs need independent, current-generation positive evidence.
// A saved preview is not permission to dispatch while the catalog is sparse.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ManualCatalogScope {
    owner: SteamId,
    generation: u64,
    turn: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ManualAppTicket {
    scope: ManualCatalogScope,
    app_id: AppId,
    serial: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ManualAppFailure {
    Unavailable,
    TimedOut,
    WrongApp,
    MalformedMetadata,
}

enum ManualAppOutcome {
    Metadata(OwnedApp),
    Exhausted(ManualAppFailure),
    Interrupted,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ManualAppCompletion {
    Metadata,
    Exhausted(ManualAppFailure),
    Interrupted,
}

const MANUAL_METADATA_FAILURE_MESSAGE:&str="Could not fetch current app metadata from Steam. Retry in Downloads.";

struct ManualAppReceipt {
    ticket: ManualAppTicket,
    outcome: ManualAppOutcome,
}

struct PendingManualApp {
    ticket: ManualAppTicket,
    request: crate::download::InstallRequest,
}

// Separate the shape of current metadata from entitlement, storage/release
// approval, and DLC membership. A locked branch is an authorization wait, not
// malformed metadata, even if its build or manifests are not yet disclosed.
fn manual_metadata_failure(req: &crate::download::InstallRequest, app: &OwnedApp) -> Option<ManualAppFailure> {
    if req.app_id == 0 || app.app_id != req.app_id {
        return Some(ManualAppFailure::WrongApp);
    }
    if app.name.trim().is_empty() || crate::download::install_folder_name(app).is_err()
        || req.branch.is_empty() || req.branch.trim() != req.branch {
        return Some(ManualAppFailure::MalformedMetadata);
    }
    let mut branches = app.branches.iter().filter(|b| b.name == req.branch);
    let Some(branch) = branches.next() else { return Some(ManualAppFailure::MalformedMetadata); };
    if branches.next().is_some() {
        return Some(ManualAppFailure::MalformedMetadata);
    }
    if branch.password {
        return None;
    }
    if branch.build_id == 0 || !app.depots.iter().any(|d| d.id != 0 && d.dlc_app.is_none()
        && !d.shared_install && !d.low_violence && d.is_global_realm()
        && d.manifest(&req.branch).is_some_and(|(gid, _)| gid != 0)) {
        return Some(ManualAppFailure::MalformedMetadata);
    }
    None
}

// This is the production bounded worker loop. The injected transport hooks
// also allow deterministic offline regression tests of both attempts.
async fn fetch_manual_appinfo<F, Fut>(
    req: &crate::download::InstallRequest,
    connected: impl Fn() -> bool,
    mut fetch: F,
    retry_delay: Duration,
) -> ManualAppOutcome
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = Option<OwnedApp>>,
{
    let mut failure = ManualAppFailure::Unavailable;
    for attempt in 0..2 {
        if attempt != 0 { tokio::time::sleep(retry_delay).await; }
        if !connected() { return ManualAppOutcome::Interrupted; }
        let reply = tokio::time::timeout(Duration::from_secs(30), fetch()).await;
        // Losing authentication/transport never authorizes a terminal failure.
        if !connected() { return ManualAppOutcome::Interrupted; }
        failure = match reply {
            Ok(Some(app)) => match manual_metadata_failure(req, &app) {
                None => return ManualAppOutcome::Metadata(app),
                Some(reason) => reason,
            },
            Ok(None) => ManualAppFailure::Unavailable,
            Err(_) => ManualAppFailure::TimedOut,
        };
    }
    ManualAppOutcome::Exhausted(failure)
}

// Unlike a new human click, a delayed worker receipt has no permission to
// re-select a destination or change any pinned request field (even transient
// retry permissions). This compares the exact in-memory snapshot.
fn same_manual_receipt_request(a:&crate::download::InstallRequest,b:&crate::download::InstallRequest)->bool {
    a.app_id==b.app_id && a.app_id!=0 && a.library==b.library && a.steam_root==b.steam_root
        && a.branch==b.branch && a.language==b.language && a.platform==b.platform
        && a.skip_dlc==b.skip_dlc && a.add_dlc==b.add_dlc
        && {
            #[cfg(all(target_os="linux",target_arch="aarch64"))]
            { a.target==b.target }
            #[cfg(not(all(target_os="linux",target_arch="aarch64")))]
            { true }
        }
}

struct ManualMembership {
    owned: HashSet<AppId>,
    // True only for authoritative current memberships, not merely a terminal
    // response or a catalog with a missing/denied package.
    complete: bool,
}

#[derive(Default)]
struct ManualDownloadCatalog {
    scope: Option<ManualCatalogScope>,
    membership: Option<ManualMembership>,
    metadata: HashMap<AppId, OwnedApp>,
    attempted: HashSet<AppId>,
    pending: Option<PendingManualApp>,
    worker: Option<tokio::task::JoinHandle<()>>,
    serial: u64,
}

impl ManualDownloadCatalog {
    fn retire(&mut self) {
        if let Some(worker)=self.worker.take(){worker.abort();}
        self.scope=None;
        self.membership=None;
        self.metadata.clear();
        self.attempted.clear();
        self.pending=None;
    }

    fn begin(&mut self,scope:ManualCatalogScope) {
        self.retire();
        if scope.owner!=0 {self.scope=Some(scope);}
    }

    fn current(&self,owner:SteamId,generation:u64,link:Link)->bool {
        link==Link::Online && owner!=0
            && self.scope.is_some_and(|s|s.owner==owner && s.generation==generation)
    }

    fn membership(&mut self,scope:ManualCatalogScope,owned:HashSet<AppId>,complete:bool)->bool {
        if self.scope!=Some(scope){return false;}
        self.membership=Some(ManualMembership{owned,complete});
        true
    }

    fn request(&mut self,request:&crate::download::InstallRequest)->Option<ManualAppTicket> {
        let scope=self.scope?;
        let app_id=request.app_id;
        if app_id==0 || self.pending.is_some() || self.metadata.contains_key(&app_id)
            || self.attempted.contains(&app_id) {return None;}
        // A complete current membership without this app must not trigger
        // public appinfo fetches as a substitute for license ownership.
        if self.membership.as_ref().is_some_and(|p|p.complete && !p.owned.contains(&app_id)){return None;}
        self.attempted.insert(app_id);
        self.serial=self.serial.wrapping_add(1);
        let ticket=ManualAppTicket{scope,app_id,serial:self.serial};
        self.pending=Some(PendingManualApp{ticket,request:request.clone()});
        Some(ticket)
    }

    fn pending_request(&self,ticket:ManualAppTicket)->Option<&crate::download::InstallRequest> {
        if self.scope!=Some(ticket.scope){return None;}
        self.pending.as_ref().filter(|p|p.ticket==ticket).map(|p|&p.request)
    }

    // A receipt may settle only one unique exact, still-manual queue entry.
    // Reordering is harmless; cancellation, replacement, duplicates, stale
    // ticket/turn or withdrawal cannot authorize touching a different entry.
    fn receipt_index(&self,ticket:ManualAppTicket,owner:SteamId,generation:u64,link:Link,
        live_connection:bool,apps_fresh:bool,manual:&HashSet<AppId>,
        queue:&std::collections::VecDeque<crate::download::InstallRequest>)->Option<usize> {
        if !live_connection || apps_fresh || !self.current(owner,generation,link)
            || !manual.contains(&ticket.app_id)
            || self.membership.as_ref().is_some_and(|m|m.complete && !m.owned.contains(&ticket.app_id)) {
            return None;
        }
        let request=self.pending_request(ticket)?;
        let mut matching=queue.iter().enumerate().filter(|(_,q)|q.app_id==ticket.app_id);
        let (index,current)=matching.next()?;
        (matching.next().is_none() && same_manual_receipt_request(request,current)).then_some(index)
    }

    fn finish(&mut self,ticket:ManualAppTicket,app:Option<OwnedApp>)->bool {
        let Some(request) = self.pending_request(ticket) else { return false; };
        let app = app.filter(|a| manual_metadata_failure(request, a).is_none());
        self.pending=None;
        let _=self.worker.take();
        if let Some(app)=app {
            self.metadata.insert(ticket.app_id,app);
        }
        true
    }

    fn finish_outcome(&mut self,ticket:ManualAppTicket,outcome:ManualAppOutcome)->Option<ManualAppCompletion> {
        let request = self.pending_request(ticket)?;
        let (app,completion)=match outcome {
            ManualAppOutcome::Metadata(app) => match manual_metadata_failure(request, &app) {
                None => (Some(app), ManualAppCompletion::Metadata),
                Some(reason) => (None, ManualAppCompletion::Exhausted(reason)),
            },
            ManualAppOutcome::Exhausted(failure) => (None,ManualAppCompletion::Exhausted(failure)),
            ManualAppOutcome::Interrupted => (None,ManualAppCompletion::Interrupted),
        };
        self.finish(ticket,app).then_some(completion)
    }

    fn withdraw(&mut self,ids:&HashSet<AppId>){
        if let Some(membership)=self.membership.as_mut() {
            membership.owned.retain(|id|!ids.contains(id));
        }
        for &id in ids {self.cancel(id);}
    }

    fn cancel(&mut self,app_id:AppId) {
        if self.pending.as_ref().is_some_and(|p|p.ticket.app_id==app_id) {
            if let Some(worker)=self.worker.take(){worker.abort();}
            self.pending=None;
        }
        self.attempted.remove(&app_id);
        self.metadata.remove(&app_id);
    }

    // Contains the full current target metadata *and* entitlement proof.
    // Missing DLC membership cannot remove data from a physically checked fresh
    // target. Unknown, unverified and update targets still need complete negatives.
    fn ready(&self,req:&crate::download::InstallRequest)->Option<(&OwnedApp,&HashSet<AppId>)> {
        self.ready_with_fresh(req, || {
            #[cfg(all(target_os="linux",target_arch="aarch64"))]
            { req.target.as_ref().is_some_and(|t|t.checked_fresh(req)) }
            #[cfg(not(all(target_os="linux",target_arch="aarch64")))]
            { false }
        })
    }

    fn ready_with_fresh(&self,req:&crate::download::InstallRequest,fresh:impl FnOnce()->bool)
        ->Option<(&OwnedApp,&HashSet<AppId>)> {
        let membership=self.membership.as_ref()?;
        if !membership.owned.contains(&req.app_id){return None;}
        let app=self.metadata.get(&req.app_id)?;
        if manual_metadata_failure(req, app).is_some()
            || app.branches.iter().any(|b| b.name == req.branch && b.password)
            || (!membership.complete && app.depots.iter().filter_map(|d|d.dlc_app)
                .any(|id|!membership.owned.contains(&id)) && !fresh())
        {return None;}
        Some((app,&membership.owned))
    }
}

impl Drop for ManualDownloadCatalog {
    fn drop(&mut self){self.retire();}
}

// Outside Odin ARM64 the legacy GUI sends *both* user and automatic
// installs as Command::Install. It cannot safely attest a manual origin.
// Odin's existing distinct AutoInstall command provides that discriminator.
fn install_command_has_manual_origin()->bool {
    cfg!(all(target_os="linux",target_arch="aarch64"))
}

// Only new, unsolicited work is suppressed in either explicit QA scope.
// Saved rows keep their own download preference, ownership and review gates.
fn allow_new_automatic_work(requested: bool, isolated: bool) -> bool {
    requested && !isolated
}

fn launch_workshop_enabled(sync: bool, link: Link, running: bool, isolated: bool) -> bool {
    allow_new_automatic_work(sync, isolated) && link == Link::Online && !running
}

fn check_qa_launch_route(mode: &crate::LaunchMode, isolated: bool) -> Result<(), String> {
    if isolated && !matches!(mode, crate::LaunchMode::Aurora | crate::LaunchMode::NoSteam { .. }) {
        return Err("This game requires an external Steam client, unavailable during isolated QA.".into());
    }
    Ok(())
}

#[cfg(test)]
#[test]
fn w113_isolated_launch_rejects_external_steam_without_changing_the_route() {
    use crate::LaunchMode::*;
    for mode in [OfficialSteam { anti_cheat: "fixture".into() },
        HeadlessHost { steam_drm: true }, HeadlessHost { steam_drm: false }] {
        assert!(check_qa_launch_route(&mode, false).is_ok());
        assert!(check_qa_launch_route(&mode, true).is_err());
    }
    for mode in [Aurora, NoSteam { reason: "fixture".into() }] {
        assert!(check_qa_launch_route(&mode, false).is_ok());
        assert!(check_qa_launch_route(&mode, true).is_ok());
    }
}

#[cfg(all(target_os="linux",target_arch="aarch64"))]
fn same_manual_install(old:&crate::download::InstallRequest,click:&crate::download::InstallRequest)->bool {
    old.app_id==click.app_id && old.app_id!=0 && old.library==click.library && old.steam_root==click.steam_root
        && old.branch==click.branch && old.language==click.language && old.platform==click.platform
        && old.skip_dlc==click.skip_dlc && old.add_dlc==click.add_dlc
        && old.target.as_ref().zip(click.target.as_ref()).is_some_and(|(a,b)|a.same_selection(b))
}

#[cfg(all(target_os="linux",target_arch="aarch64"))]
fn note_manual_resident(held:&crate::download::held::Queue,queue:&mut std::collections::VecDeque<crate::download::InstallRequest>,
    manual:&mut HashSet<AppId>,click:&crate::download::InstallRequest)->bool {
    if let Some(queued)=queue.iter_mut().find(|q|q.app_id==click.app_id) {
        if same_manual_install(queued,click) {
            held.note_manual(queued);
            manual.insert(click.app_id);
            return true;
        }
    } else if held.rows.iter().filter(|r|r.request.app_id==click.app_id).count()==1
        && held.rows.iter().any(|r|same_manual_install(&r.request,click)) {
        // A held row still needs its ordinary storage review; this cannot enqueue it.
        manual.insert(click.app_id);
        return true;
    }
    false
}

#[cfg(all(target_os="linux",target_arch="aarch64"))]
fn hold_manual_metadata_failure(held:&mut crate::download::held::Queue,mut request:crate::download::InstallRequest,message:&str) {
    if let Some(target)=request.target.as_mut(){
        target.retry=None;
        target.pending_retry=None;
    }
    // Preserve every destination/release field; Queue::hold creates only a
    // human-recoverable row, never the worker's reconnect capability.
    held.hold(request,crate::download::held::Reason::Transfer(message.into()));
}

fn download_candidate_ready(active:bool,link:Link,apps_fresh:bool,manual:bool,manual_proof:bool,verifying:bool)->bool {
    !active && link==Link::Online && !verifying && (apps_fresh || (manual && manual_proof))
}

#[cfg(test)]
mod w106_manual_download_catalog_tests {
    use super::*;
    use crate::download::InstallRequest;

    fn request(app_id:AppId) -> InstallRequest {
        InstallRequest { app_id, library:"fixture-library".into(), steam_root:"fixture-steam".into(),
            #[cfg(all(target_os="linux",target_arch="aarch64"))]
            target:None,
            branch:"public".into(), language:"english".into(), skip_dlc:vec![],add_dlc:vec![],platform:String::new() }
    }

    fn app(app_id:AppId)->OwnedApp {
        OwnedApp { app_id, name:"Fixture".into(), install_dir:"Fixture".into(), kind:"game".into(),
            branches:vec![model::Branch{name:"public".into(),build_id:7,..Default::default()}],
            depots:vec![model::DepotInfo{id:app_id+1,manifests:vec![("public".into(),17,4096)],..Default::default()}],
            ..Default::default() }
    }

    fn scope()->ManualCatalogScope { ManualCatalogScope{owner:(1u64<<32)|17,generation:4,turn:11} }

    fn proven() -> ManualDownloadCatalog {
        let mut catalog=ManualDownloadCatalog::default();
        catalog.begin(scope());
        assert!(catalog.membership(scope(),HashSet::from([212680]),false));
        let ticket=catalog.request(&request(212680)).unwrap();
        assert!(catalog.finish(ticket,Some(app(212680))));
        catalog
    }

    #[test]
    fn w106_manual_download_pump_starts_exact_current_metadata_without_global_freshness() {
        let catalog=proven();
        let proof=catalog.ready(&request(212680));
        assert_eq!(proof.map(|(a,_)|a.app_id),Some(212680));
        // An earlier automatic entry must not strand an eligible manual one.
        let queue=[request(44),request(212680),request(99)];
        let manual=HashSet::from([212680]);
        let index=queue.iter().position(|req|download_candidate_ready(false,Link::Online,false,
            manual.contains(&req.app_id),catalog.ready(req).is_some(),false));
        assert_eq!(index,Some(1));
        assert!(!download_candidate_ready(false,Link::Online,false,true,false,false));
        assert!(!download_candidate_ready(false,Link::Online,false,true,true,true));
        assert!(!download_candidate_ready(true,Link::Online,false,true,true,false));
    }

    #[test]
    fn w106_manual_download_legacy_install_origin_is_not_a_windows_auto_bypass() {
        assert_eq!(install_command_has_manual_origin(),cfg!(all(target_os="linux",target_arch="aarch64")));
        #[cfg(not(all(target_os="linux",target_arch="aarch64")))]
        assert!(!download_candidate_ready(false,Link::Online,false,install_command_has_manual_origin(),true,false));
    }

    #[test]
    fn w113_queue_isolation_blocks_new_automatic_work_without_promoting_saved_rows() {
        for requested in [false, true] {
            assert_eq!(allow_new_automatic_work(requested, false), requested);
            assert!(!allow_new_automatic_work(requested, true));
            for link in [Link::Online, Link::Offline, Link::Reconnecting { attempt: 1, retry_in: 0 }] {
                for running in [false, true] {
                    assert_eq!(launch_workshop_enabled(requested, link, running, false),
                        requested && link == Link::Online && !running);
                    assert!(!launch_workshop_enabled(requested, link, running, true));
                }
            }
        }
        // An existing automatic row still needs a fresh catalog. A manual
        // request can proceed with exact provenance but not an absent proof.
        assert!(!download_candidate_ready(false, Link::Online, false, false, true, false));
        assert!(download_candidate_ready(false, Link::Online, true, false, false, false));
        assert!(!download_candidate_ready(false, Link::Online, false, true, false, false));
        assert!(download_candidate_ready(false, Link::Online, false, true, true, false));
    }

    #[test]
    fn w106_manual_download_automatic_and_offline_wait() {
        for link in [Link::Offline,Link::Reconnecting{attempt:1,retry_in:0}] {
            for fresh in [false,true] {
                for manual in [false,true] {
                    assert!(!download_candidate_ready(false,link,fresh,manual,true,false));
                }
            }
        }
        assert!(!download_candidate_ready(false,Link::Online,false,false,true,false));
        assert!(download_candidate_ready(false,Link::Online,true,false,false,false));
    }

    #[test]
    fn w106_manual_download_rejects_stale_owner_generation_turn_and_requeued_receipts() {
        let mut catalog=ManualDownloadCatalog::default();
        let s=scope();
        catalog.begin(s);
        let a=catalog.request(&request(212680)).unwrap();
        assert!(catalog.request(&request(212680)).is_none());
        assert!(catalog.request(&request(3029110)).is_none()); // bounded single target request
        catalog.cancel(212680);
        let b=catalog.request(&request(212680)).unwrap();
        assert_ne!(a,b);
        assert!(!catalog.finish(a,Some(app(212680))));
        assert!(catalog.finish(b,Some(app(3029110)))); // wrong ID not retained
        assert!(catalog.ready(&request(212680)).is_none());
        assert!(!catalog.membership(ManualCatalogScope{owner:17,..s},HashSet::from([212680]),true));
        assert!(!catalog.membership(ManualCatalogScope{generation:5,..s},HashSet::from([212680]),true));
        assert!(!catalog.membership(ManualCatalogScope{turn:12,..s},HashSet::from([212680]),true));
        assert!(!catalog.current(s.owner,5,Link::Online));
        assert!(!catalog.current(s.owner,s.generation,Link::Offline));
        catalog.retire();
        assert!(!catalog.finish(b,Some(app(212680))));
        assert!(catalog.request(&request(212680)).is_none());
    }

    #[test]
    fn w112_manual_metadata_exhaustion_requires_exact_live_unique_manual_receipt() {
        use std::collections::VecDeque;
        let mut c=ManualDownloadCatalog::default();
        let s=scope();
        let original=request(3029110);
        let manual=HashSet::from([original.app_id]);
        let mut queue=VecDeque::from([request(17),original.clone()]);
        c.begin(s);
        let ticket=c.request(&original).unwrap();
        let index=|c:&ManualDownloadCatalog,t,queue:&VecDeque<InstallRequest>|
            c.receipt_index(t,s.owner,s.generation,Link::Online,true,false,&manual,queue);
        assert_eq!(index(&c,ticket,&queue),Some(1));
        queue.swap(0,1);
        assert_eq!(index(&c,ticket,&queue),Some(0)); // reorder does not replace the request
        assert_eq!(c.receipt_index(ticket,s.owner+1,s.generation,Link::Online,true,false,&manual,&queue),None);
        assert_eq!(c.receipt_index(ticket,s.owner,s.generation+1,Link::Online,true,false,&manual,&queue),None);
        assert_eq!(c.receipt_index(ticket,s.owner,s.generation,Link::Offline,true,false,&manual,&queue),None);
        assert_eq!(c.receipt_index(ticket,s.owner,s.generation,Link::Online,false,false,&manual,&queue),None);
        assert_eq!(c.receipt_index(ticket,s.owner,s.generation,Link::Online,true,true,&manual,&queue),None);
        assert_eq!(c.receipt_index(ticket,s.owner,s.generation,Link::Online,true,false,&HashSet::new(),&queue),None);
        assert_eq!(index(&c,ManualAppTicket{scope:ManualCatalogScope{turn:s.turn+1,..s},..ticket},&queue),None);
        assert_eq!(index(&c,ManualAppTicket{serial:ticket.serial+1,..ticket},&queue),None);
        for changed in [
            InstallRequest{library:"other-library".into(),..original.clone()},
            InstallRequest{steam_root:"other-steam".into(),..original.clone()},
            InstallRequest{branch:"beta".into(),..original.clone()},
            InstallRequest{language:"german".into(),..original.clone()},
            InstallRequest{platform:"linux".into(),..original.clone()},
            InstallRequest{skip_dlc:vec![41],..original.clone()},
            InstallRequest{add_dlc:vec![42],..original.clone()},
        ] {
            assert_eq!(index(&c,ticket,&VecDeque::from([changed,request(17)])),None);
        }
        queue.push_back(original.clone());
        assert_eq!(index(&c,ticket,&queue),None);
        let _=queue.pop_back();
        c.cancel(original.app_id);
        let replacement=c.request(&original).unwrap();
        assert_eq!(index(&c,ticket,&queue),None); // cancel/requeue same AppId and data
        assert_eq!(c.finish_outcome(ticket,ManualAppOutcome::Exhausted(ManualAppFailure::Unavailable)),None);
        assert_eq!(index(&c,replacement,&queue),Some(0));
        c.withdraw(&HashSet::from([original.app_id]));
        assert_eq!(index(&c,replacement,&queue),None);
        assert!(c.membership(s,HashSet::new(),true));
        assert!(c.request(&original).is_none()); // authoritative denial remains gated
        assert_eq!(queue.len(),2); // no stale observation removed either row
    }

    #[test]
    fn w112_manual_metadata_exhaustion_is_terminal_but_interruption_and_stale_result_are_not() {
        let mut c=ManualDownloadCatalog::default();
        let s=scope();
        let req=request(3029110);
        c.begin(s);
        let interrupted=c.request(&req).unwrap();
        assert_eq!(c.finish_outcome(interrupted,ManualAppOutcome::Interrupted),Some(ManualAppCompletion::Interrupted));
        assert!(c.request(&req).is_none()); // same-turn interruption is not an endless retry
        let next=ManualCatalogScope{turn:s.turn+1,..s};
        c.begin(next);
        let current=c.request(&req).unwrap();
        assert_eq!(c.finish_outcome(interrupted,ManualAppOutcome::Exhausted(ManualAppFailure::TimedOut)),None);
        assert!(c.pending_request(current).is_some());
        assert_eq!(c.finish_outcome(current,ManualAppOutcome::Exhausted(ManualAppFailure::Unavailable)),
            Some(ManualAppCompletion::Exhausted(ManualAppFailure::Unavailable)));
        assert!(c.ready(&req).is_none());
        assert_eq!(c.finish_outcome(current,ManualAppOutcome::Exhausted(ManualAppFailure::TimedOut)),None);
        // Production clears this exact removed/manual request at the held
        // transition; only a new explicit queue/manual admission may call request.
        c.cancel(req.app_id);
        let retry=c.request(&req).unwrap();
        assert_ne!(retry,current);
        assert_eq!(c.finish_outcome(retry,ManualAppOutcome::Metadata(app(99))),
            Some(ManualAppCompletion::Exhausted(ManualAppFailure::WrongApp)));
        assert!(c.ready(&req).is_none());
        c.cancel(req.app_id);
        let success=c.request(&req).unwrap();
        assert_eq!(c.finish_outcome(success,ManualAppOutcome::Metadata(app(req.app_id))),Some(ManualAppCompletion::Metadata));
        assert!(c.ready(&req).is_none()); // no ownership fabricated
        assert!(c.membership(next,HashSet::from([req.app_id]),true));
        assert!(c.ready(&req).is_some());
    }

    #[test]
    fn w113_manual_metadata_shape_rejects_bad_branch_and_base_depot() {
        let req = request(3029110);
        let good = app(req.app_id);
        assert_eq!(manual_metadata_failure(&req, &good), None);
        let mut missing_branch = good.clone();
        missing_branch.branches.clear();
        let mut wrong_branch = good.clone();
        wrong_branch.branches[0].name = "beta".into();
        let mut duplicate_branch = good.clone();
        duplicate_branch.branches.push(good.branches[0].clone());
        let mut zero_build = good.clone();
        zero_build.branches[0].build_id = 0;
        let mut no_depots = good.clone();
        no_depots.depots.clear();
        let mut dlc_only = good.clone();
        dlc_only.depots[0].dlc_app = Some(42);
        let mut zero_manifest = good.clone();
        zero_manifest.depots[0].manifests = vec![("public".into(), 0, 4096)];
        for bad in [missing_branch, wrong_branch, duplicate_branch, zero_build, no_depots, dlc_only, zero_manifest] {
            assert_eq!(manual_metadata_failure(&req, &bad), Some(ManualAppFailure::MalformedMetadata));
        }
        assert_eq!(manual_metadata_failure(&req, &app(99)), Some(ManualAppFailure::WrongApp));
    }

    #[tokio::test]
    async fn w113_manual_metadata_bad_some_retries_good_some_and_has_bounded_exhaustion() {
        use std::{collections::VecDeque, future::ready};
        let req = request(3029110);
        let mut bad = app(req.app_id);
        bad.branches.clear();
        let mut bad_depot = app(req.app_id);
        bad_depot.depots.clear();
        let mut replies = VecDeque::from([Some(bad.clone()), Some(app(req.app_id))]);
        let outcome = fetch_manual_appinfo(&req, || true, || ready(replies.pop_front().unwrap()), Duration::ZERO).await;
        assert!(matches!(&outcome, ManualAppOutcome::Metadata(a) if a.app_id == req.app_id));
        assert!(replies.is_empty());

        let mut c = ManualDownloadCatalog::default();
        c.begin(scope());
        let ticket = c.request(&req).unwrap();
        assert_eq!(c.finish_outcome(ticket, outcome), Some(ManualAppCompletion::Metadata));
        assert!(c.ready(&req).is_none()); // entitlement not yet proved
        assert!(c.membership(scope(), HashSet::from([req.app_id]), true));
        assert!(c.ready(&req).is_some());

        c.cancel(req.app_id);
        let ticket = c.request(&req).unwrap();
        let mut replies = VecDeque::from([Some(bad), Some(bad_depot)]);
        let outcome = fetch_manual_appinfo(&req, || true, || ready(replies.pop_front().unwrap()), Duration::ZERO).await;
        assert!(replies.is_empty());
        assert_eq!(c.finish_outcome(ticket, outcome),
            Some(ManualAppCompletion::Exhausted(ManualAppFailure::MalformedMetadata)));
        assert!(!c.metadata.contains_key(&req.app_id));
        assert!(c.ready(&req).is_none());

        // A late completion cannot pollute a re-admitted explicit request.
        c.cancel(req.app_id);
        let replacement = c.request(&req).unwrap();
        assert_eq!(c.finish_outcome(ticket, ManualAppOutcome::Metadata(app(req.app_id))), None);
        assert!(c.pending_request(replacement).is_some());
        // Independently reject an injected malformed success at the receipt boundary.
        let mut malformed = app(req.app_id);
        malformed.depots.clear();
        assert_eq!(c.finish_outcome(replacement, ManualAppOutcome::Metadata(malformed)),
            Some(ManualAppCompletion::Exhausted(ManualAppFailure::MalformedMetadata)));
        assert!(c.metadata.is_empty());
    }

    #[tokio::test]
    async fn w113_manual_metadata_auth_wait_and_disconnect_are_not_exhaustion() {
        use std::{cell::Cell, future::ready};
        let req = request(3029110);
        let mut locked = app(req.app_id);
        locked.branches[0].password = true;
        locked.branches[0].build_id = 0;
        locked.depots.clear();
        assert_eq!(manual_metadata_failure(&req, &locked), None);
        let mut calls = 0;
        let outcome = fetch_manual_appinfo(&req, || true, || {
            calls += 1;
            ready(Some(locked.clone()))
        }, Duration::ZERO).await;
        assert_eq!(calls, 1);
        let mut c = ManualDownloadCatalog::default();
        c.begin(scope());
        let ticket = c.request(&req).unwrap();
        assert_eq!(c.finish_outcome(ticket, outcome), Some(ManualAppCompletion::Metadata));
        assert!(c.membership(scope(), HashSet::from([req.app_id]), true));
        assert!(c.ready(&req).is_none()); // locked beta cannot dispatch

        // A structurally valid partial DLC membership stays a distinct wait.
        c.cancel(req.app_id);
        let ticket = c.request(&req).unwrap();
        let mut with_dlc = app(req.app_id);
        with_dlc.depots.push(model::DepotInfo { id: 42, dlc_app: Some(99), ..Default::default() });
        assert_eq!(c.finish_outcome(ticket, ManualAppOutcome::Metadata(with_dlc)), Some(ManualAppCompletion::Metadata));
        assert!(c.membership(scope(), HashSet::from([req.app_id]), false));
        assert!(c.ready_with_fresh(&req, || false).is_none());
        assert!(c.ready_with_fresh(&req, || true).is_some()); // existing checked-fresh exception

        let connected = Cell::new(true);
        let mut calls = 0;
        let outcome = fetch_manual_appinfo(&req, || connected.get(), || {
            calls += 1;
            connected.set(false);
            let mut bad = app(req.app_id);
            bad.depots.clear();
            ready(Some(bad))
        }, Duration::ZERO).await;
        assert_eq!(calls, 1);
        assert!(matches!(outcome, ManualAppOutcome::Interrupted));
    }

    #[cfg(all(target_os="linux",target_arch="aarch64"))]
    #[tokio::test]
    async fn w112_manual_metadata_failure_held_replays_without_auto_retry_or_old_work_order_mutation() {
        use crate::download::held::{Queue,Reason};
        use std::collections::VecDeque;
        // Synthetic records only: construct checked-kind identity in memory,
        // never call storage preview/check/review, CM, or real persistence.
        let fixture=|app_id|serde_json::from_value::<InstallRequest>(serde_json::json!({
            "app_id":app_id,"library":"/sample","steam_root":"/base","branch":"public",
            "language":"english","skip_dlc":[],"platform":"linux",
            "target":{"library":{"root":"/sample","canonical":"/sample","boot":"fixture",
                "mount":1,"unique_mount":5,"mount_point":"/","device":1,"root_inode":7,"apps_inode":8},
                "folder":"Example","update":true,"release":{"branch":"public","build_id":7}}
        })).unwrap();
        let mut held=Queue::default();
        let old=fixture(17);
        held.hold(old.clone(),Reason::Storage("old reason".into()));
        let old_ticket=held.rows[0].ticket;
        let mut req=fixture(3029110);
        held.dismiss(&req); // unrelated existing skip authority for the requested release
        let skip_ticket=held.skipped().next().unwrap().ticket;
        let mut c=ManualDownloadCatalog::default();
        let scope=scope();
        c.begin(scope);
        let first=c.request(&req).unwrap();
        let manual=HashSet::from([req.app_id]);
        req.target.as_mut().unwrap().pending_retry=Some(skip_ticket);
        let queue=VecDeque::from([req.clone()]);
        assert_eq!(c.receipt_index(first,scope.owner,scope.generation,Link::Online,true,false,&manual,&queue),None);
        c.cancel(req.app_id);
        let current=c.request(&req).unwrap();
        assert!(c.membership(scope, HashSet::from([req.app_id]), true));
        let mut no_branch=app(req.app_id);
        no_branch.branches.clear();
        let mut no_depot=app(req.app_id);
        no_depot.depots.clear();
        let mut replies=VecDeque::from([Some(no_branch), Some(no_depot)]);
        let outcome=fetch_manual_appinfo(&req, || true,
            || std::future::ready(replies.pop_front().unwrap()), Duration::ZERO).await;
        assert!(replies.is_empty());
        assert_eq!(c.receipt_index(current,scope.owner,scope.generation,Link::Online,false,false,&manual,&queue),None);
        assert_eq!(c.receipt_index(first,scope.owner,scope.generation,Link::Online,true,false,&manual,&queue),None);
        assert_eq!(held.rows.len(),1); // stale/disconnected receipts may not hold
        assert_eq!(c.receipt_index(current,scope.owner,scope.generation,Link::Online,true,false,&manual,&queue),Some(0));
        assert_eq!(c.finish_outcome(current,outcome),
            Some(ManualAppCompletion::Exhausted(ManualAppFailure::MalformedMetadata)));
        let before=req.clone();
        c.cancel(req.app_id);
        hold_manual_metadata_failure(&mut held,req,MANUAL_METADATA_FAILURE_MESSAGE);
        assert_eq!(held.rows.len(),2);
        assert_eq!(held.rows[0].ticket,old_ticket);
        assert!(matches!(&held.rows[0].reason,Reason::Storage(e) if e=="old reason"));
        assert_eq!(held.skipped().next().unwrap().ticket,skip_ticket);
        let row=&held.rows[1];
        assert!(matches!(&row.reason,Reason::Transfer(e) if e==MANUAL_METADATA_FAILURE_MESSAGE));
        assert!(row.reconnect_ticket().is_none());
        assert!(row.request.target.as_ref().unwrap().retry.is_none());
        assert!(row.request.target.as_ref().unwrap().pending_retry.is_none());
        let mut expected=before;
        expected.target.as_mut().unwrap().pending_retry=None;
        assert!(same_manual_receipt_request(&row.request,&expected));
        let queue=VecDeque::from([fixture(99)]);
        let bytes=held.encode(None,false,&queue).unwrap();
        let payload:Vec<serde_json::Value>=serde_json::from_slice(&bytes).unwrap();
        let item=payload.iter().find(|v|v["app_id"].as_u64()==Some(3029110)).unwrap();
        assert_eq!(item["held"].as_str(),Some("transfer"));
        assert_eq!(item["transfer_error"].as_str(),Some(MANUAL_METADATA_FAILURE_MESSAGE));
        assert!(item.get("retry_on_reconnect").is_none());
        assert!(item.get("skip_auto").is_none());
        let mut replay=Queue::load(Ok(bytes));
        assert!(replay.has_skip(3029110));
        assert!(replay.has(17));
        let row=replay.rows.iter().find(|row|row.request.app_id==3029110).unwrap();
        assert!(matches!(&row.reason,Reason::Transfer(e) if e==MANUAL_METADATA_FAILURE_MESSAGE));
        assert!(same_manual_receipt_request(&row.request,&expected));
        assert!(row.reconnect_ticket().is_none());
        replay.disconnected(true);replay.recovered();
        assert!(!replay.has_reconnect_wake());
        let mut restored=VecDeque::new();
        replay.restore(&mut restored,|_|true);
        assert!(!restored.iter().any(|r|r.app_id==3029110));
        assert!(replay.has(3029110));
    }

    #[test]
    fn w106_manual_download_partial_entitlement_cannot_remove_unknown_dlc_or_guess_release() {
        let mut catalog=proven();
        let req=request(212680);
        let mut row=app(req.app_id);
        row.depots.push(model::DepotInfo{id:9,dlc_app:Some(777),manifests:vec![("public".into(),42,12)],..Default::default()});
        catalog.metadata.insert(req.app_id,row.clone());
        assert!(catalog.ready(&req).is_none()); // unverified or absent installed target
        assert!(catalog.ready_with_fresh(&req,||false).is_none());
        let (_,owned)=catalog.ready_with_fresh(&req,||true).expect("checked fresh: base depot is authorized");
        assert!(!owned.contains(&777)); // positive-only selection does not grant optional DLC
        assert!(catalog.membership(scope(),HashSet::from([212680,777]),false));
        assert!(catalog.ready(&req).is_some());
        assert!(catalog.membership(scope(),HashSet::from([212680]),true));
        assert!(catalog.ready(&req).is_some()); // authoritative absence, same normal update policy
        row.branches.push(row.branches[0].clone());
        catalog.metadata.insert(req.app_id,row.clone());
        assert!(catalog.ready(&req).is_none()); // ambiguous release
        row.branches.pop();
        row.depots[0].manifests.clear();
        catalog.metadata.insert(req.app_id,row);
        assert!(catalog.ready(&req).is_none()); // DLC alone is not a base manifest
    }

    #[test]
    fn w109_free_only_asks_once_for_an_explicit_current_tool_without_granting_ownership() {
        let mut gate=FreeToolGate::default();
        let t=FreeToolTicket{owner:17,generation:3,app_id:42};
        assert!(!gate.begin(t));
        gate.clicks.insert(42);assert!(gate.begin(t));assert!(!gate.begin(t));
        let mut tool=app(42);tool.kind="tool".into();
        assert!(gate.offer(FreeToolTicket{owner:99,..t},Some(&tool)).is_none());
        let permit=gate.offer(t,Some(&tool)).unwrap();assert!(permit.upgrade().is_some());
        assert!(gate.offer(t,Some(&tool)).is_none());
        assert!(gate.reply(t,true));assert!(gate.at(t,FreeToolStage::WaitingMembership));
        gate.accept_owned(99,&HashSet::from([42]));gate.accept_owned(t.owner,&HashSet::from([41]));
        assert!(gate.required.contains(&(t.owner,42))); // neither wrong owner nor unrelated grant
        let mut catalog=proven();catalog.metadata.insert(42,tool);
        assert!(catalog.ready(&request(42)).is_none()); // accepted reply alone is never entitlement
        assert!(catalog.membership(scope(),HashSet::from([42]),true));
        gate.accept_owned(t.owner,&HashSet::from([42]));
        assert!(!gate.required.contains(&(t.owner,42)) && !gate.active.contains_key(&42));
        assert!(catalog.ready(&request(42)).is_some());
        gate.disconnect();assert!(permit.upgrade().is_none());
        gate.clicks.insert(42);assert!(!gate.begin(FreeToolTicket{generation:4,..t}));
        let mut next_login=FreeToolGate::default();assert!(!next_login.begin(t));
        let paid=FreeToolTicket{app_id:43,..t};next_login.clicks.insert(43);
        assert!(next_login.begin(paid));assert!(next_login.offer(paid,Some(&app(43))).is_none()); // paid game
        assert!(!next_login.begin(paid));
        let mut denied=app(44);denied.kind="tool".into();
        let denied_t=FreeToolTicket{app_id:44,..t};next_login.clicks.insert(44);
        assert!(next_login.begin(denied_t));assert!(next_login.offer(denied_t,Some(&denied)).is_some());
        assert!(!next_login.reply(denied_t,false));assert!(!next_login.begin(denied_t));
    }

    #[test]
    fn w109_tool_type_and_public_metadata_do_not_satisfy_ownership() {
        let mut c=proven();
        for (id,kind) in [(41,"game"),(42,"tool")] {
            let mut row=app(id);row.kind=kind.into();c.metadata.insert(id,row);
            assert!(c.ready_with_fresh(&request(id),||true).is_none());
        }
        assert!(c.membership(scope(),HashSet::from([42]),true));
        assert!(c.ready(&request(42)).is_some()); // resolved, owner-scoped positive membership
        assert!(c.ready(&request(41)).is_none());
    }

    #[test]
    fn w106_manual_download_membership_receipt_is_not_global_catalog_publication() {
        let owner=scope().owner;
        let mut refresh=offline::CacheRefresh::default();
        let previous=refresh.begin(true);
        let turn=refresh.begin(true);
        let mut apps=HashMap::from([(17,app(17))]);
        let receipt=|owner,turn|CatalogReceipt{owner,turn,update:CatalogUpdate::ManualMembership{
            owned:HashSet::from([212680]),complete:true}};
        assert!(matches!(receipt(17,turn).accept_detailed(owner,true,&mut refresh,&mut apps),CatalogAcceptOutcome::Ignored));
        assert!(matches!(receipt(owner,previous).accept_detailed(owner,true,&mut refresh,&mut apps),CatalogAcceptOutcome::Ignored));
        assert!(matches!(receipt(owner,turn).accept_detailed(owner,false,&mut refresh,&mut apps),CatalogAcceptOutcome::Ignored));
        assert!(matches!(receipt(owner,turn).accept_detailed(owner,true,&mut refresh,&mut apps),
            CatalogAcceptOutcome::ManualMembership{owner:o,turn:t,owned,complete:true} if o==owner && t==turn && owned.contains(&212680)));
        assert!(!refresh.can_publish(true));
        assert_eq!(apps.keys().copied().collect::<HashSet<_>>(),HashSet::from([17]));
    }

    #[test]
    fn w106_manual_download_missing_app_requests_once_requires_membership_and_exact_metadata() {
        let mut catalog=ManualDownloadCatalog::default();
        catalog.begin(scope());
        let ticket=catalog.request(&request(3029110)).unwrap();
        assert!(catalog.finish(ticket,Some(app(3029110))));
        assert!(catalog.ready(&request(3029110)).is_none()); // public metadata not ownership
        assert!(catalog.membership(scope(),HashSet::from([3029110]),false));
        assert!(catalog.ready(&request(3029110)).is_some());
        assert!(catalog.membership(scope(),HashSet::from([212680]),true));
        assert!(catalog.ready(&request(3029110)).is_none()); // withdrawn
        assert!(catalog.request(&request(9999)).is_none()); // authoritative absence
    }

    #[test]
    fn w110_cold_pics_held_gate_and_full_resolved_free_tool_acceptance() {
        // Cold PICS explicit human Review/Confirm allowed for live owner on non-skipped, non-ReleaseChanged row.
        assert!(held_row_ready(false, true, Link::Online, false, false, false, false, false, false));
        // F14-3: Reconnect (network == true) must stay closed when !fresh.
        assert!(!held_row_ready(true, true, Link::Online, false, true, false, false, false, false));
        assert!(held_row_ready(true, true, Link::Online, true, true, false, false, false, false));
        // Dismissed/skipped, ReleaseChanged/Legacy, non-live owner, offline, occupied, or already queued stay closed.
        assert!(!held_row_ready(false, true, Link::Online, false, false, false, false, true, false));
        assert!(!held_row_ready(false, true, Link::Online, false, false, false, false, false, true));
        assert!(!held_row_ready(false, false, Link::Online, false, false, false, false, false, false));
        assert!(!held_row_ready(false, true, Link::Offline, false, false, false, false, false, false));
        assert!(!held_row_ready(false, true, Link::Online, false, false, true, false, false, false));
        assert!(!held_row_ready(false, true, Link::Online, false, false, false, true, false, false));

        // Full PICS Resolved ownership clears FreeToolGate only for the exact owner's resolved apps.
        let mut gate = FreeToolGate::default();
        let ticket = FreeToolTicket { owner: 76561198286290698, generation: 2, app_id: 3029110 };
        gate.clicks.insert(3029110);
        assert!(gate.begin(ticket));
        let mut tool = app(3029110);
        tool.kind = "tool".into();
        assert!(gate.offer(ticket, Some(&tool)).is_some());
        assert!(gate.reply(ticket, true));
        assert!(gate.required.contains(&(ticket.owner, 3029110)));
        gate.accept_owned(ticket.owner + 1, &HashSet::from([3029110]));
        assert!(gate.required.contains(&(ticket.owner, 3029110)));
        let resolved_apps: HashSet<AppId> = HashSet::from([48000, 3029110]);
        gate.accept_owned(ticket.owner, &resolved_apps);
        assert!(!gate.required.contains(&(ticket.owner, 3029110)));
        assert!(!gate.active.contains_key(&3029110));
    }
}

type CatalogKey = Vec<(u32, u64, u32)>; // package, token, acquisition time

#[derive(Default)]
struct CatalogWorker {
    serial: std::sync::Arc<tokio::sync::Mutex<()>>,
    current: Option<(CatalogKey, tokio::task::JoinHandle<()>)>,
}

impl CatalogWorker {
    fn is_running(&self, key: &CatalogKey) -> bool {
        self.current.as_ref().is_some_and(|(prior, task)| prior == key && !task.is_finished())
    }

    fn start(&mut self, key: CatalogKey, work: impl Future<Output = ()> + Send + 'static) {
        self.cancel();
        let serial = self.serial.clone();
        self.current = Some((key, tokio::spawn(async move {
            // Even if abort races with an old poll, its successor cannot
            // issue requests until the former resolver releases this guard.
            let _one = serial.lock().await;
            work.await;
        })));
    }

    fn cancel(&mut self) {
        if let Some((_, task)) = self.current.take() { task.abort(); }
    }
}

impl Drop for CatalogWorker {
    fn drop(&mut self) { self.cancel(); }
}

const CATALOG_RETRY_BACKOFFS: &[Duration] = &[
    Duration::from_secs(15),
    Duration::from_secs(45),
    Duration::from_secs(120),
];
const MAX_CATALOG_RETRY_ATTEMPTS: usize = 3;

// The missing-occupancy exception requires directly attributed, unrestricted
// account licenses. Nonzero flags/periods/limits or ambiguous owner cannot be
// interpreted as valid personal authority.
fn personal_unrestricted_packages(list: &CMsgClientLicenseList, owner: SteamId) -> std::collections::BTreeSet<u32> {
    let account = model::steam_id_to_account(owner);
    if owner == 0 || account == 0 || list.eresult() != eresult::OK { return Default::default(); }
    let mut checked = std::collections::BTreeMap::<u32, bool>::new();
    for license in &list.licenses {
        let Some(package) = license.package_id else { return Default::default(); };
        let admissible = license.owner_id == Some(account)
            && license.flags.unwrap_or_default() == 0
            && license.minute_limit.unwrap_or_default() == 0
            && license.minutes_used.unwrap_or_default() == 0
            && license.time_next_process.unwrap_or_default() == 0
            && license.initial_period.unwrap_or_default() == 0
            && license.renewal_period.unwrap_or_default() == 0
            && license.territory_code.unwrap_or_default() == 0;
        checked.entry(package).and_modify(|valid| *valid &= admissible).or_insert(admissible);
    }
    checked.into_iter().filter_map(|(id, valid)| valid.then_some(id)).collect()
}

#[derive(Default)]
struct CatalogRetryState {
    last_key: Option<CatalogKey>,
    personal_packages: std::collections::BTreeSet<u32>,
    personal_turn: u64,
    attempts: usize,
    pending_timer: Option<tokio::task::JoinHandle<()>>,
    last_attempt: Option<std::time::Instant>,
}

impl CatalogRetryState {
    fn reset_for_licenses(&mut self, key: Option<CatalogKey>) {
        self.cancel_timer();
        self.last_attempt = key.as_ref().map(|_| std::time::Instant::now());
        self.last_key = key;
        self.personal_packages.clear();
        self.personal_turn = 0;
        self.attempts = 0;
    }

    fn cancel_timer(&mut self) {
        if let Some(handle) = self.pending_timer.take() {
            handle.abort();
        }
    }

    fn normal_refresh_due(&self, now: std::time::Instant, online: bool, worker_busy: bool) -> bool {
        online && !worker_busy && self.pending_timer.is_none()
            && self.last_key.as_ref().is_some_and(|key| !key.is_empty())
            && self.last_attempt.is_some_and(|at| now.saturating_duration_since(at) >= Duration::from_secs(3600))
    }
    fn clear_on_complete(&mut self) {
        self.last_attempt = Some(std::time::Instant::now());
        self.cancel_timer();
        self.attempts = 0;
    }

    fn clear_on_disconnect(&mut self) {
        self.last_attempt = None;
        self.cancel_timer();
        self.last_key = None;
        self.personal_packages.clear();
        self.personal_turn = 0;
        self.attempts = 0;
    }

    /// Compute the next bounded exponential backoff retry (`15s / 45s / 120s`, max 3 attempts)
    /// mirroring official `UpdatesJob: apps still needs updates, run again`.
    fn next_retry(&mut self) -> Option<(usize, Duration, CatalogKey)> {
        if self.attempts >= MAX_CATALOG_RETRY_ATTEMPTS {
            return None;
        }
        let key = self.last_key.clone()?;
        let delay = CATALOG_RETRY_BACKOFFS
            .get(self.attempts)
            .or_else(|| CATALOG_RETRY_BACKOFFS.last())
            .copied()?;
        self.attempts += 1;
        Some((self.attempts, delay, key))
    }
}

impl Drop for CatalogRetryState {
    fn drop(&mut self) {
        self.cancel_timer();
    }
}

enum CatalogUpdate {
    ManualMembership { owned:HashSet<AppId>, complete:bool },
    RetryWithdrawn(HashSet<AppId>),
    Resolved(Result<pics::Catalog, Error>),
}

enum CatalogAcceptOutcome {
    Ignored,
    ManualMembership { owner:SteamId, turn:u64, owned:HashSet<AppId>, complete:bool },
    IncompleteNeedsRetry,
    Resolved(Result<pics::Catalog, Error>),
}

struct CatalogReceipt {
    owner: SteamId,
    turn: u64,
    update: CatalogUpdate,
}

impl CatalogReceipt {
    #[cfg(test)]
    fn accept(
        self, owner: SteamId, online: bool, refresh: &mut offline::CacheRefresh,
        apps: &mut HashMap<AppId, OwnedApp>,
    ) -> Option<Result<pics::Catalog, Error>> {
        match self.accept_detailed(owner, online, refresh, apps) {
            CatalogAcceptOutcome::Resolved(res) => Some(res),
            CatalogAcceptOutcome::Ignored | CatalogAcceptOutcome::ManualMembership{..}
                | CatalogAcceptOutcome::IncompleteNeedsRetry => None,
        }
    }

    fn accept_detailed(
        self, owner: SteamId, online: bool, refresh: &mut offline::CacheRefresh,
        apps: &mut HashMap<AppId, OwnedApp>,
    ) -> CatalogAcceptOutcome {
        if owner == 0 || self.owner != owner || !online || !refresh.accepts(self.turn) {
            return CatalogAcceptOutcome::Ignored;
        }
        match self.update {
            CatalogUpdate::ManualMembership{owned,complete} =>
                CatalogAcceptOutcome::ManualMembership{owner:self.owner,turn:self.turn,owned,complete},
            CatalogUpdate::RetryWithdrawn(withdrawn) => {
                apps.retain(|id, _| !withdrawn.contains(id));
                CatalogAcceptOutcome::Ignored
            }
            CatalogUpdate::Resolved(Ok(catalog)) if !catalog.gaps.is_empty() => {
                // NO-WIPE: keep the same-owner preview and persisted checkpoint untouched,
                // except for proven withdrawals.
                apps.retain(|id, _| !catalog.withdrawn.contains(id));
                let terminal = catalog.gaps.terminal_rejections();
                tracing::warn!(
                    transient_missing_apps = catalog.gaps.transient_missing_apps(),
                    missing_packages = catalog.gaps.has_package_gaps(),
                    terminal_denied_missing_token = terminal.denied_missing_token,
                    terminal_inline_rejected = terminal.inline_rejected,
                    terminal_denied_or_unknown_packages = catalog.gaps.terminal_rejected_packages(),
                    "PICS catalog incomplete; keeping previous library and checkpoint (UpdatesJob: apps still needs updates, run again)"
                );
                CatalogAcceptOutcome::IncompleteNeedsRetry
            }
            CatalogUpdate::Resolved(Ok(catalog)) => match refresh.received(self.turn) {
                true => CatalogAcceptOutcome::Resolved(Ok(catalog)),
                false => CatalogAcceptOutcome::Ignored,
            },
            CatalogUpdate::Resolved(Err(error)) => CatalogAcceptOutcome::Resolved(Err(error)),
        }
    }
}

#[cfg(test)]
mod pics_refresh_tests {
    #[test]
    fn w16_personal_license_packages_reject_foreign_ambiguous_and_restricted() {
        let owner = (1u64 << 32) | 7;
        let mut list = super::CMsgClientLicenseList::default();
        list.eresult = Some(super::eresult::OK);
        for (package, account, flags, minutes, next) in [
            (1, Some(7), 0, 0, 0), (2, Some(8), 0, 0, 0),
            (3, None, 0, 0, 0), (4, Some(7), 8, 0, 0),
            (5, Some(7), 0, 30, 0), (6, Some(7), 0, 0, 1),
            (7, Some(7), 0, 0, 0), (7, Some(7), 16, 0, 0),
            (8, Some(7), 0, 0, 0),
        ] {
            list.licenses.push(Default::default());
            let row = list.licenses.last_mut().unwrap();
            row.package_id = Some(package);
            row.owner_id = account;
            row.flags = Some(flags);
            row.minute_limit = Some(minutes);
            row.time_next_process = Some(next);
        }
        list.licenses.last_mut().unwrap().minutes_used = Some(1);
        assert_eq!(super::personal_unrestricted_packages(&list, owner), std::collections::BTreeSet::from([1]));
        list.licenses[0].package_id = None;
        assert!(super::personal_unrestricted_packages(&list, owner).is_empty());
    }

    #[test]
    fn w11_hourly_refresh_requires_current_licenses_idle_worker_and_online() {
        let mut state = super::CatalogRetryState::default();
        let start = std::time::Instant::now();
        state.last_attempt = Some(start);
        state.last_key = Some(vec![(1, 0, 1)]);
        let before = start + std::time::Duration::from_secs(3599);
        let due = start + std::time::Duration::from_secs(3600);
        assert!(!state.normal_refresh_due(before, true, false));
        assert!(!state.normal_refresh_due(due, false, false));
        assert!(!state.normal_refresh_due(due, true, true));
        assert!(state.normal_refresh_due(due, true, false));
        state.clear_on_disconnect();
        assert!(!state.normal_refresh_due(due, true, false));
    }
    use super::*;

    #[test]
    fn catalog_receipts_fence_owner_and_turn_before_revocation_or_publication() {
        let owner = 17;
        let mut refresh = offline::CacheRefresh::default();
        let prior = refresh.begin(true);
        let turn = refresh.begin(true);
        let mut apps = [10, 11, 20, 30].into_iter().map(|app_id| (app_id, OwnedApp { app_id, ..Default::default() })).collect();
        let withdrawal = |owner, turn, app| CatalogReceipt {
            owner, turn, update: CatalogUpdate::RetryWithdrawn(HashSet::from([app])),
        };
        let resolved = |owner, turn, catalog| CatalogReceipt { owner, turn, update: CatalogUpdate::Resolved(catalog) };
        assert!(withdrawal((1 << 32) | owner, turn, 10).accept(owner, true, &mut refresh, &mut apps).is_none());
        assert!(withdrawal(owner, prior, 10).accept(owner, true, &mut refresh, &mut apps).is_none());
        assert!(withdrawal(owner, turn, 10).accept(owner, false, &mut refresh, &mut apps).is_none());
        assert!(resolved(owner, prior, Err(Error::Other("stale".into()))).accept(owner, true, &mut refresh, &mut apps).is_none());
        assert_eq!(apps.len(), 4);
        assert!(withdrawal(owner, turn, 20).accept(owner, true, &mut refresh, &mut apps).is_none());
        assert!(!apps.contains_key(&20));
        let sparse = pics::Catalog::fixture(&[10, 11, 99], &[10, 99], &[30]);
        assert!(resolved(owner, turn, Ok(sparse)).accept(owner, true, &mut refresh, &mut apps).is_none());
        assert!(!refresh.can_publish(true));
        assert_eq!(apps.keys().copied().collect::<HashSet<_>>(), HashSet::from([10, 11]));
        let complete = pics::Catalog::fixture(&[10], &[10], &[11]);
        let complete = resolved(owner, turn, Ok(complete)).accept(owner, true, &mut refresh, &mut apps).unwrap().unwrap();
        assert_eq!(complete.apps.iter().map(|app| app.app_id).collect::<Vec<_>>(), [10]);
        assert!(complete.checkpoint.is_some() && refresh.can_publish(true));
        assert!(withdrawal(owner, turn, 10).accept(owner, true, &mut refresh, &mut apps).is_none());
        let next = refresh.begin(true);
        let empty = pics::Catalog::fixture(&[], &[], &[10]);
        let empty = resolved(owner, next, Ok(empty)).accept(owner, true, &mut refresh, &mut apps).unwrap().unwrap();
        assert!(empty.apps.is_empty() && empty.gaps.certified_empty() && refresh.can_publish(true));
        refresh.disconnected();
        assert!(!refresh.can_publish(true));
    }

    #[test]
    fn self_consistent_sparse_package_receipt_cannot_publish_unexplained_loss() {
        let owner = (1u64 << 32) | 17;
        let mut refresh = offline::CacheRefresh::default();
        let turn = refresh.begin(true);
        let ids: Vec<AppId> = (1..=21_073).collect();
        let current = &ids[..27];
        let mut apps: HashMap<_, _> = ids.iter().map(|&app_id| {
            (app_id, OwnedApp { app_id, name: format!("Saved {app_id}"), ..Default::default() })
        }).collect();
        for projection in [current, &ids[..80], &[][..]] {
            let sparse = pics::Catalog::fixture_with_previous(&ids, None, projection);
            assert!(!sparse.gaps.is_empty() && !sparse.gaps.certified_empty());
            assert!(sparse.checkpoint.is_some() && sparse.withdrawn.is_empty());
            assert!(CatalogReceipt { owner, turn, update: CatalogUpdate::Resolved(Ok(sparse)) }
                .accept(owner, true, &mut refresh, &mut apps).is_none());
            assert!(!refresh.can_publish(true));
            assert_eq!(apps.len(), ids.len());
            assert_eq!(apps[&21_073].name, "Saved 21073");
        }
        // Exact previous memberships prove the shrink is legitimate. The
        // same current projection is now publishable, without weakening the
        // rejection of missing/ownerless previous membership.
        let proven = pics::Catalog::fixture_with_previous(&ids, Some(&ids), current);
        assert_eq!(proven.withdrawn.len(), ids.len() - current.len());
        let accepted = CatalogReceipt { owner, turn, update: CatalogUpdate::Resolved(Ok(proven)) }
            .accept(owner, true, &mut refresh, &mut apps).unwrap().unwrap();
        assert!(accepted.gaps.is_empty() && accepted.checkpoint.is_some());
        assert_eq!(accepted.apps.len(), 27);
        assert!(refresh.can_publish(true));
    }

    #[test]
    fn catalog_receipt_accepts_terminal_rejections_and_rejects_transient_gaps() {
        let owner = (1u64 << 32) | 17;
        let mut refresh = offline::CacheRefresh::default();
        let turn = refresh.begin(true);
        let previous: Vec<AppId> = (1..=200).collect();
        let expected: Vec<AppId> = (1..=203).collect();
        let mut apps: HashMap<_, _> = previous.iter().map(|&app_id| {
            (app_id, OwnedApp { app_id, name: format!("Saved {app_id}"), kind: "game".into(), ..Default::default() })
        }).collect();

        // 197 resolved + 1 transient missing (198) + 2 denied_missing_token (199, 200)
        // + 3 inline_rejected (201, 202, 203): transient missing app MUST keep receipt rejected & NO-WIPE.
        let with_transient = pics::Catalog::fixture_with_terminal(
            &expected, &(1..=197).collect::<Vec<_>>(), &[199, 200], &[201, 202, 203], &previous,
        );
        assert!(!with_transient.gaps.is_empty());
        assert!(with_transient.checkpoint.is_none());
        assert!(CatalogReceipt { owner, turn, update: CatalogUpdate::Resolved(Ok(with_transient)) }
            .accept(owner, true, &mut refresh, &mut apps).is_none());
        assert!(!refresh.can_publish(true));
        assert_eq!(apps.len(), 200);

        // Once transient app 198 resolves, only permanent server rejections remain
        // (denied_missing_token=2, inline_rejected=3): receipt is accepted and checkpoint publishes!
        let complete = pics::Catalog::fixture_with_terminal(
            &expected, &(1..=198).collect::<Vec<_>>(), &[199, 200], &[201, 202, 203], &previous,
        );
        assert!(complete.gaps.is_empty());
        assert_eq!(complete.gaps.transient_missing_apps(), 0);
        assert_eq!(complete.gaps.terminal_rejections().denied_missing_token, 2);
        assert_eq!(complete.gaps.terminal_rejections().inline_rejected, 3);
        let accepted = CatalogReceipt { owner, turn, update: CatalogUpdate::Resolved(Ok(complete)) }
            .accept(owner, true, &mut refresh, &mut apps).unwrap().unwrap();
        assert_eq!(accepted.apps.len(), 198);
        assert!(accepted.checkpoint.is_some());
        assert!(refresh.can_publish(true));
    }

    #[test]
    fn s0_pics_full_cold_restart_session_receipt_preserves_persisted_catalog_without_wipe() {
        let dir = tempfile::tempdir().unwrap();
        let pics_path = dir.path().join("pics.json");
        let account_path = dir.path().join("account.json");
        let owner = (1u64 << 32) | 9203;
        let licenses = [(10, 1), (20, 2)];
        let language = "schinese";
        let full_at = unix_now().max(1_700_000_000);
        let change_number = 42_640_200;

        let previous: Vec<AppId> = (1..=200).collect();
        let packages = std::collections::BTreeMap::from([
            (10, (1..=100).collect::<Vec<_>>()),
            (20, (101..=203).collect::<Vec<_>>()),
        ]);
        let valid_apps: Vec<OwnedApp> = (1..=198)
            .map(|app_id| OwnedApp {
                app_id,
                name: format!("持久化游戏 {app_id}"),
                kind: "game".into(),
                install_dir: format!("Dir_{app_id}"),
                ..Default::default()
            })
            .collect();

        // Phase 1: Full PICS refresh completes with denied_missing_token=2 & inline_rejected=3,
        // is accepted by CatalogReceipt, and persists pics.json + account.json to disk.
        let persisted_pics_bytes = {
            let mut refresh = offline::CacheRefresh::default();
            let turn = refresh.begin(true);
            let mut apps: HashMap<AppId, OwnedApp> = previous
                .iter()
                .map(|&app_id| (app_id, OwnedApp { app_id, name: format!("Prior {app_id}"), kind: "game".into(), ..Default::default() }))
                .collect();

            let full_catalog = pics::Catalog::fixture_full_persistable(
                owner,
                language,
                full_at,
                change_number,
                &licenses,
                packages,
                valid_apps.clone(),
                &[199, 200],
                &[201, 202, 203],
                &previous,
            );
            assert!(full_catalog.gaps.is_empty());
            assert_eq!(full_catalog.gaps.terminal_rejections().denied_missing_token, 2);
            assert_eq!(full_catalog.gaps.terminal_rejections().inline_rejected, 3);

            let accepted = CatalogReceipt {
                owner,
                turn,
                update: CatalogUpdate::Resolved(Ok(full_catalog)),
            }
            .accept(owner, true, &mut refresh, &mut apps)
            .expect("receipt accepted")
            .expect("catalog ok");
            assert!(refresh.can_publish(true));
            assert_eq!(accepted.apps.len(), 198);

            let checkpoint = accepted.checkpoint.expect("completed catalog must emit checkpoint");
            assert!(checkpoint.persist_to(&pics_path).unwrap());

            let account_cache = offline::AccountCache {
                steam_id: owner,
                account: "session_cold_restart".into(),
                apps: accepted.apps,
                saved: full_at,
                ..Default::default()
            };
            crate::store::write_private(&account_path, &serde_json::to_vec(&account_cache).unwrap()).unwrap();
            std::fs::read(&pics_path).unwrap()
        };
        // All Phase 1 in-memory session state (`refresh`, `apps`, `checkpoint`) is now dropped.

        // Phase 2: Cold restart strictly from disk into a fresh session state.
        let reloaded_account: offline::AccountCache = offline::read(&account_path)
            .expect("account.json must reload on cold restart");
        assert_eq!(reloaded_account.apps.len(), 198);
        let mut cold_apps: HashMap<AppId, OwnedApp> = reloaded_account
            .apps
            .into_iter()
            .map(|a| (a.app_id, a))
            .collect();
        let cold_previous: HashSet<AppId> = cold_apps.keys().copied().collect();

        let (reloaded_catalog, refetch_count) = pics::Catalog::reload_cold_restart_from_disk(
            &pics_path,
            owner,
            language,
            full_at + 60,
            &licenses,
            cold_previous,
        )
        .expect("pics.json must reload cleanly without triggering full destructive reset");
        assert_eq!(refetch_count, 0, "cold restart with unchanged catalog must not trigger refetch/reset");
        assert!(reloaded_catalog.gaps.is_empty(), "reloaded session catalog must report complete == true");
        assert_eq!(reloaded_catalog.gaps.transient_missing_apps(), 0);
        assert_eq!(reloaded_catalog.gaps.terminal_rejections().denied_missing_token, 2);
        assert_eq!(reloaded_catalog.gaps.terminal_rejections().inline_rejected, 3);
        assert_eq!(reloaded_catalog.apps.len(), 198);
        assert!(reloaded_catalog.checkpoint.is_some());

        // Accept reloaded catalog in a fresh session turn; all 198 apps and metadata stay intact.
        let mut cold_refresh = offline::CacheRefresh::default();
        let cold_turn = cold_refresh.begin(true);
        let cold_accepted = CatalogReceipt {
            owner,
            turn: cold_turn,
            update: CatalogUpdate::Resolved(Ok(reloaded_catalog)),
        }
        .accept(owner, true, &mut cold_refresh, &mut cold_apps)
        .expect("cold restart receipt must be accepted")
        .expect("cold restart catalog ok");
        assert!(cold_refresh.can_publish(true));
        cold_apps = cold_accepted.apps.into_iter().map(|a| (a.app_id, a)).collect();
        assert_eq!(cold_apps.len(), 198);
        for id in 1..=198 {
            assert_eq!(cold_apps[&id].name, format!("持久化游戏 {id}"));
            assert_eq!(cold_apps[&id].install_dir, format!("Dir_{id}"));
        }

        // Phase 3: A later incomplete receipt after restart MUST be rejected with ZERO library wipe.
        let broken_turn = cold_refresh.begin(true);
        let sparse = pics::Catalog::fixture_with_previous(&(1..=198).collect::<Vec<_>>(), None, &[1, 2, 3]);
        assert!(CatalogReceipt {
            owner,
            turn: broken_turn,
            update: CatalogUpdate::Resolved(Ok(sparse)),
        }
        .accept(owner, true, &mut cold_refresh, &mut cold_apps)
        .is_none());
        assert!(!cold_refresh.can_publish(true));
        assert_eq!(cold_apps.len(), 198, "incomplete post-restart receipt must NEVER wipe loaded library");
        assert_eq!(std::fs::read(&pics_path).unwrap(), persisted_pics_bytes);
    }

    // Deliberately wall-clock based: verifies a stalled worker cannot make a
    // retained account library disappear at the actual 60-second boundary.
    #[tokio::test]
    #[ignore = "60-second offline catalog soak; run explicitly"]
    async fn large_preview_survives_sixty_seconds_without_a_catalog_receipt() {
        let owner = (1u64 << 32) | 17;
        let ids: Vec<AppId> = (1..=21_073).collect();
        let mut apps: HashMap<_, _> = ids.iter().map(|&app_id| {
            (app_id, OwnedApp { app_id, kind: "game".into(), ..Default::default() })
        }).collect();
        let mut refresh = offline::CacheRefresh::default();
        let turn = refresh.begin(true);
        let mut worker = CatalogWorker::default();
        let (started_tx, started_rx) = tokio::sync::oneshot::channel();
        let (release_tx, release_rx) = tokio::sync::oneshot::channel();
        let (receipts_tx, mut receipts_rx) = mpsc::unbounded_channel();
        let expected = ids.clone();
        let key = vec![(1, 2, 3)];
        worker.start(key.clone(), async move {
            started_tx.send(()).unwrap();
            release_rx.await.unwrap();
            let sparse = pics::Catalog::fixture(&expected, &expected[..27], &[]);
            assert!(receipts_tx.send(CatalogReceipt {
                owner, turn, update: CatalogUpdate::Resolved(Ok(sparse)),
            }).is_ok());
        });
        started_rx.await.unwrap();
        assert!(worker.is_running(&key));
        assert_eq!(apps.len(), 21_073);
        let start = std::time::Instant::now();
        assert!(tokio::time::timeout(Duration::from_secs(60), receipts_rx.recv()).await.is_err());
        assert!(start.elapsed() >= Duration::from_secs(60));
        assert!(worker.is_running(&key) && !refresh.can_publish(true));
        assert_eq!(apps.len(), 21_073);
        assert!(apps.contains_key(&21_073));
        release_tx.send(()).unwrap();
        let sparse = receipts_rx.recv().await.unwrap();
        assert!(sparse.accept(owner, true, &mut refresh, &mut apps).is_none());
        assert!(!refresh.can_publish(true));
        assert_eq!(apps.len(), 21_073);
        assert!(apps.contains_key(&21_073));
        let full = CatalogReceipt { owner, turn,
            update: CatalogUpdate::Resolved(Ok(pics::Catalog::fixture(&ids, &ids, &[]))),
        }.accept(owner, true, &mut refresh, &mut apps).unwrap().unwrap();
        assert_eq!(full.apps.len(), 21_073);
        assert!(full.checkpoint.is_some() && refresh.can_publish(true));
    }

    #[tokio::test]
    async fn catalog_worker_coalesces_identical_input_and_retires_replaced_work() {
        use tokio::sync::oneshot;
        let mut worker = CatalogWorker::default();
        let key = vec![(1, 2, 3)];
        let (started, running) = oneshot::channel();
        let (old_live, mut old) = oneshot::channel::<()>();
        worker.start(key.clone(), async move {
            started.send(()).unwrap();
            std::future::pending::<()>().await;
            drop(old_live);
        });
        running.await.unwrap();
        assert!(worker.is_running(&key));
        let next = vec![(1, 17, 3)];
        assert!(!worker.is_running(&next));
        let (started, running) = oneshot::channel();
        let (new_live, new) = oneshot::channel::<()>();
        worker.start(next.clone(), async move {
            assert!(matches!(old.try_recv(), Err(oneshot::error::TryRecvError::Closed)));
            started.send(()).unwrap();
            std::future::pending::<()>().await;
            drop(new_live);
        });
        running.await.unwrap();
        assert!(!worker.is_running(&key) && worker.is_running(&next));
        drop(worker);
        assert!(new.await.is_err());
    }

    #[test]
    fn re4_p5_incomplete_receipt_keeps_no_wipe_and_schedules_bounded_backoff_retries() {
        let owner = (1u64 << 32) | 9405;
        let mut refresh = offline::CacheRefresh::default();
        let turn = refresh.begin(true);
        let ids: Vec<AppId> = (1..=500).collect();
        let mut apps: HashMap<AppId, OwnedApp> = ids
            .iter()
            .map(|&app_id| (app_id, OwnedApp { app_id, name: format!("Saved {app_id}"), kind: "game".into(), ..Default::default() }))
            .collect();

        // Incomplete refresh (missing apps 401..=500):
        // 1) Returns IncompleteNeedsRetry so the session schedules a bounded retry.
        // 2) Keeps ALL 500 saved apps untouched (NO-WIPE) and does NOT mark refresh publishable.
        let incomplete = pics::Catalog::fixture(&ids, &ids[..400], &[]);
        let outcome = CatalogReceipt {
            owner,
            turn,
            update: CatalogUpdate::Resolved(Ok(incomplete)),
        }
        .accept_detailed(owner, true, &mut refresh, &mut apps);
        assert!(matches!(outcome, CatalogAcceptOutcome::IncompleteNeedsRetry));
        assert!(!refresh.can_publish(true));
        assert_eq!(apps.len(), 500);

        // Stale turn / offline / wrong owner must be Ignored (never trigger spurious retries).
        let stale_outcome = CatalogReceipt {
            owner,
            turn: turn.wrapping_sub(1),
            update: CatalogUpdate::Resolved(Ok(pics::Catalog::fixture(&ids, &ids[..10], &[]))),
        }
        .accept_detailed(owner, true, &mut refresh, &mut apps);
        assert!(matches!(stale_outcome, CatalogAcceptOutcome::Ignored));

        // Bounded exponential backoff retry schedule: 15s / 45s / 120s, max 3 attempts.
        let key: CatalogKey = vec![(10, 111, 1_700_000_000)];
        let mut retry = CatalogRetryState::default();
        retry.reset_for_licenses(Some(key.clone()));

        let (a1, d1, k1) = retry.next_retry().expect("attempt 1 scheduled");
        assert_eq!((a1, d1, k1), (1, Duration::from_secs(15), key.clone()));
        let (a2, d2, k2) = retry.next_retry().expect("attempt 2 scheduled");
        assert_eq!((a2, d2, k2), (2, Duration::from_secs(45), key.clone()));
        let (a3, d3, k3) = retry.next_retry().expect("attempt 3 scheduled");
        assert_eq!((a3, d3, k3), (3, Duration::from_secs(120), key.clone()));
        assert!(retry.next_retry().is_none(), "must stop after max 3 attempts");

        // Complete refresh resets retry attempts; disconnect clears key and attempts.
        retry.clear_on_complete();
        assert_eq!(retry.attempts, 0);
        assert!(retry.next_retry().is_some());
        retry.clear_on_disconnect();
        assert!(retry.next_retry().is_none());
    }
}

const RECONNECT_BACKOFF_MIN: Duration = Duration::from_secs(1);
const RECONNECT_BACKOFF_MAX: Duration = Duration::from_secs(60);
const RECONNECT_STABLE_WINDOW: Duration = Duration::from_secs(30);
const RECONNECT_MANUAL_MIN_GAP: Duration = Duration::from_millis(500);

/// Seconds before reconnect attempt `n` (1, 2, …), like Steam: quick at
/// first, then at most once a minute.
fn backoff(attempt: u32) -> u32 {
    match attempt {
        0 | 1 => 2,
        n => (5u32 << (n - 2).min(4)).min(RECONNECT_BACKOFF_MAX.as_secs() as u32),
    }
}

/// Bounded exponential backoff with jitter for the session reconnect loop.
/// Guarantees strictly positive delays (never CPU busy-wait) and escalates
/// across rapid connect/disconnect flaps until a connection stays stable.
#[derive(Debug)]
struct ReconnectBackoff {
    attempt: u32,
    connected_at: Option<tokio::time::Instant>,
    last_attempt_at: Option<tokio::time::Instant>,
    jitter_state: u64,
}

impl ReconnectBackoff {
    fn new(seed: u64) -> Self {
        Self {
            attempt: 0,
            connected_at: None,
            last_attempt_at: None,
            jitter_state: seed ^ 0x9e37_79b9_7f4a_7c15,
        }
    }

    fn next_u64(&mut self) -> u64 {
        let mut x = if self.jitter_state == 0 { 0x9e37_79b9_7f4a_7c15 } else { self.jitter_state };
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.jitter_state = x;
        x.wrapping_mul(0x2545_f491_4f6c_dd1d)
    }

    fn jittered_delay(&mut self, attempt: u32) -> Duration {
        let base_ms = (backoff(attempt) as u64).saturating_mul(1000);
        // Apply up to 20% negative jitter so retries spread out while staying
        // strictly within [RECONNECT_BACKOFF_MIN, RECONNECT_BACKOFF_MAX].
        let span = (base_ms / 5).max(1);
        let sub = self.next_u64() % span;
        let ms = base_ms.saturating_sub(sub).clamp(
            RECONNECT_BACKOFF_MIN.as_millis() as u64,
            RECONNECT_BACKOFF_MAX.as_millis() as u64,
        );
        Duration::from_millis(ms)
    }

    fn on_connected(&mut self, now: tokio::time::Instant) {
        self.connected_at = Some(now);
    }

    fn on_offline(&mut self) {
        self.attempt = 0;
        self.connected_at = None;
    }

    fn note_attempt_started(&mut self, now: tokio::time::Instant) {
        self.last_attempt_at = Some(now);
    }

    fn on_disconnect(&mut self, now: tokio::time::Instant) -> (u32, Duration) {
        if self.connected_at.take().is_some_and(|t| now >= t && now - t >= RECONNECT_STABLE_WINDOW) {
            self.attempt = 0;
        }
        self.next_retry()
    }

    fn on_transient_failure(&mut self) -> (u32, Duration) {
        self.next_retry()
    }

    fn next_retry(&mut self) -> (u32, Duration) {
        self.attempt = self.attempt.saturating_add(1);
        let delay = self.jittered_delay(self.attempt);
        (self.attempt, delay)
    }

    /// Rate-limit repeated manual `GoOnline` requests so rapid retries cannot busy-spin.
    fn manual_retry_at(&self, now: tokio::time::Instant) -> tokio::time::Instant {
        match self.last_attempt_at {
            Some(last) => (last + RECONNECT_MANUAL_MIN_GAP).max(now),
            None => now,
        }
    }

    /// Reset backoff state after a significant system wall-clock jump (e.g.
    /// cold-boot `Oct 18 08:00` advancing to real network time via `chronyd`)
    /// so any long TLS-failure backoff is cancelled immediately.
    fn on_clock_stepped(&mut self, now: tokio::time::Instant) -> tokio::time::Instant {
        self.attempt = 0;
        self.connected_at = None;
        self.last_attempt_at = None;
        now
    }
}

fn handle_clock_step_in_session(
    link: Link,
    reconnect_in_flight: bool,
    reconnect_backoff: &mut ReconnectBackoff,
    retry_at: &mut Option<tokio::time::Instant>,
    clock_step_pending: &mut bool,
    now: tokio::time::Instant,
    mut set_link: impl FnMut(Link),
) -> bool {
    match link {
        Link::Offline | Link::Online => {
            // Preserve explicit Offline Mode (never auto-reconnect) and
            // already-online sessions.
            *clock_step_pending = false;
            false
        }
        Link::Reconnecting { .. } => {
            if reconnect_in_flight {
                *clock_step_pending = true;
                return true;
            }
            *clock_step_pending = false;
            *retry_at = Some(reconnect_backoff.on_clock_stepped(now));
            set_link(Link::Reconnecting { attempt: 1, retry_in: 0 });
            true
        }
    }
}

#[cfg(test)]
mod reconnect_backoff_tests {
    use super::*;

    #[test]
    fn repeated_failures_grow_exponentially_with_jitter_and_cap() {
        let mut b = ReconnectBackoff::new(42);
        let mut prev_base = 0u32;
        for step in 1..=12u32 {
            let (attempt, delay) = b.on_transient_failure();
            assert_eq!(attempt, step);
            assert!(delay >= RECONNECT_BACKOFF_MIN, "delay must never busy-wait: {delay:?}");
            assert!(delay <= RECONNECT_BACKOFF_MAX, "delay must never exceed cap: {delay:?}");
            let base_secs = backoff(attempt);
            assert!(base_secs >= prev_base);
            prev_base = base_secs;
            let base = Duration::from_secs(base_secs as u64);
            let floor = Duration::from_millis((base.as_millis() as u64 * 4) / 5);
            assert!(delay <= base && delay >= floor.max(RECONNECT_BACKOFF_MIN));
        }
        // Different seeds produce varied jittered delays at cap.
        let distinct: std::collections::HashSet<Duration> = (1u64..=8)
            .map(|seed| {
                let mut r = ReconnectBackoff::new(seed);
                for _ in 0..6 {
                    r.on_transient_failure();
                }
                r.on_transient_failure().1
            })
            .collect();
        assert!(distinct.len() > 1, "jitter should spread reconnects across seeds");
    }

    #[test]
    fn rapid_flapping_escalates_and_stable_session_resets() {
        let start = tokio::time::Instant::now();
        let mut b = ReconnectBackoff::new(7);
        b.on_connected(start);

        // Disconnect after only 2s -> rapid flap, attempt increments from 0 -> 1.
        let (a1, d1) = b.on_disconnect(start + Duration::from_secs(2));
        assert_eq!(a1, 1);
        assert!(d1 >= RECONNECT_BACKOFF_MIN);

        // Reconnect, then flap again 1s later -> must escalate to attempt 2, not reset to 1.
        b.on_connected(start + Duration::from_secs(5));
        let (a2, d2) = b.on_disconnect(start + Duration::from_secs(6));
        assert_eq!(a2, 2);
        assert!(d2 > d1);

        // Reconnect and stay stable past RECONNECT_STABLE_WINDOW -> resets to attempt 1.
        let stable_start = start + Duration::from_secs(10);
        b.on_connected(stable_start);
        let (a3, _) = b.on_disconnect(stable_start + RECONNECT_STABLE_WINDOW);
        assert_eq!(a3, 1);
    }

    #[test]
    fn manual_go_online_is_immediate_first_time_and_rate_limited_on_spam() {
        let start = tokio::time::Instant::now();
        let mut b = ReconnectBackoff::new(9);
        assert_eq!(b.manual_retry_at(start), start);
        b.note_attempt_started(start);
        let next = b.manual_retry_at(start + Duration::from_millis(50));
        assert_eq!(next, start + RECONNECT_MANUAL_MIN_GAP);
        let later = start + RECONNECT_MANUAL_MIN_GAP + Duration::from_millis(10);
        assert_eq!(b.manual_retry_at(later), later);
    }

    #[test]
    fn clock_step_cancels_long_tls_backoff_and_preserves_offline_mode() {
        let start = tokio::time::Instant::now();
        let mut backoff_state = ReconnectBackoff::new(42);
        // Simulate repeated TLS-failure retries escalating into a long ~60s backoff.
        let mut last_delay = Duration::ZERO;
        let mut last_attempt = 0;
        for _ in 0..6 {
            let (attempt, delay) = backoff_state.on_transient_failure();
            last_attempt = attempt;
            last_delay = delay;
        }
        assert_eq!(last_attempt, 6);
        assert!(last_delay >= Duration::from_secs(30));

        // 1. Explicit Link::Offline must NEVER auto-reconnect when the clock steps.
        let mut retry_at = None;
        let mut pending = false;
        let mut updates = Vec::new();
        assert!(!handle_clock_step_in_session(
            Link::Offline,
            false,
            &mut backoff_state,
            &mut retry_at,
            &mut pending,
            start,
            |link| updates.push(link),
        ));
        assert!(retry_at.is_none());
        assert!(!pending);
        assert!(updates.is_empty());

        // 2. While waiting in a long Link::Reconnecting backoff, clock step resets immediately.
        let mut retry_at = Some(start + last_delay);
        let jump_time = start + Duration::from_secs(2);
        assert!(handle_clock_step_in_session(
            Link::Reconnecting { attempt: last_attempt, retry_in: last_delay.as_secs() as u32 },
            false,
            &mut backoff_state,
            &mut retry_at,
            &mut pending,
            jump_time,
            |link| updates.push(link),
        ));
        assert_eq!(retry_at, Some(jump_time));
        assert!(!pending);
        assert_eq!(updates, vec![Link::Reconnecting { attempt: 1, retry_in: 0 }]);
        // Next transient failure starts fresh from attempt 1 (short backoff), not attempt 7.
        let (next_attempt, next_delay) = backoff_state.on_transient_failure();
        assert_eq!(next_attempt, 1);
        assert!(next_delay <= Duration::from_secs(2));

        // 3. Clock step while a reconnect is already in-flight arms immediate retry if it fails.
        let mut inflight_retry = None;
        let mut inflight_updates = Vec::new();
        assert!(handle_clock_step_in_session(
            Link::Reconnecting { attempt: 3, retry_in: 0 },
            true,
            &mut backoff_state,
            &mut inflight_retry,
            &mut pending,
            jump_time,
            |link| inflight_updates.push(link),
        ));
        assert!(pending);
        assert!(inflight_retry.is_none());
        assert!(inflight_updates.is_empty());
    }

    #[test]
    fn clock_jump_monitor_detects_cold_boot_oct_18_to_real_time_step() {
        let t0 = tokio::time::Instant::now();
        // Odin 3 cold-boot built-in epoch: 2026-10-18 00:00:00 UTC (08:00 CST).
        let oct_18 = std::time::UNIX_EPOCH + Duration::from_secs(1_792_281_600);
        let mut mon = ClockJumpMonitor::at(t0, oct_18);

        // Normal 30s elapsed (wall and monotonic advance together) -> no jump.
        assert_eq!(
            mon.detect_jump_secs(t0 + Duration::from_secs(30), oct_18 + Duration::from_secs(30)),
            None
        );
        // Exactly 60s drift is at threshold (not > 60s) -> no jump.
        assert_eq!(
            mon.detect_jump_secs(t0 + Duration::from_secs(35), oct_18 + Duration::from_secs(95)),
            None
        );
        // chronyd steps clock forward by +5,155,145s (~59.67 days) to real time.
        let after_step_wall = oct_18 + Duration::from_secs(95 + 42 + 5_155_145);
        assert_eq!(
            mon.detect_jump_secs(t0 + Duration::from_secs(35 + 42), after_step_wall),
            Some(5_155_145)
        );
    }

    #[test]
    fn tls_cert_not_yet_valid_error_is_tagged_as_clock_skew_recoverable() {
        let cert_err = Error::Net(net::Error::Io(std::io::Error::other(
            "TLS error: certificate verify failed: certificate is not yet valid",
        )));
        assert!(is_transient_boot_connect_error(&cert_err));
        let formatted = format_connection_error(&cert_err);
        assert!(formatted.contains("clock_skew"), "expected clock_skew marker: {formatted}");
        assert!(
            formatted.contains("CERT_NOT_YET_VALID"),
            "expected CERT_NOT_YET_VALID marker: {formatted}"
        );
        assert!(is_tls_clock_skew_error(&formatted));
        assert!(is_tls_clock_skew_error("SSL_ERROR_SYSCALL: CERT_NOT_YET_VALID"));

        // Ordinary transport errors are not misclassified as TLS clock skew.
        let plain_err = Error::Net(net::Error::Io(std::io::Error::new(
            std::io::ErrorKind::ConnectionRefused,
            "connection refused",
        )));
        let plain_formatted = format_connection_error(&plain_err);
        assert!(!plain_formatted.contains("clock_skew"));
        assert!(!is_tls_clock_skew_error(&plain_formatted));

        // Pre-tagged errors are not double-tagged.
        let pre_tagged = Error::Net(net::Error::Io(std::io::Error::other(
            "[clock_skew:CERT_NOT_YET_VALID] tls handshake failed",
        )));
        let once = format_connection_error(&pre_tagged);
        assert_eq!(once.matches("CERT_NOT_YET_VALID").count(), 1);
    }

    #[test]
    fn notify_clock_stepped_enforces_threshold_and_wakes_boot_retry() {
        assert!(!notify_clock_stepped(0));
        assert!(!notify_clock_stepped(CLOCK_STEP_THRESHOLD_SECS));
        assert!(!notify_clock_stepped(-CLOCK_STEP_THRESHOLD_SECS));

        let rt = tokio::runtime::Builder::new_current_thread().enable_time().build().unwrap();
        rt.block_on(async {
            let (clock_tx, clock_rx) = tokio::sync::watch::channel(0u64);
            assert!(!notify_clock_stepped_on(&clock_tx, 60));

            let (_cmd_tx, rx) = mpsc::unbounded_channel();
            let mut cmds = Cmds {
                rx,
                cloud: CloudInbox::default(),
                voice_rooms: Default::default(),
                auto_downloads: true,
                remember_login: true,
                deferred: Default::default(),
            };
            let mut next = None;
            const LONG_DELAY: &[Duration] = &[Duration::from_secs(30)];
            let mut retry = InitialConnectRetry::with_schedule(
                tokio::time::Instant::now(),
                Duration::from_secs(60),
                LONG_DELAY,
                3,
            );
            let mut attempts = 0usize;
            let tx_trigger = clock_tx.clone();
            let result = tokio::time::timeout(
                Duration::from_secs(1),
                connect_with_boot_retry_with_clock(&mut cmds, &mut next, &mut retry, clock_rx, || {
                    attempts += 1;
                    if attempts == 1 {
                        let tx2 = tx_trigger.clone();
                        tokio::spawn(async move {
                            tokio::time::sleep(Duration::from_millis(20)).await;
                            assert!(notify_clock_stepped_on(&tx2, 5_155_145));
                        });
                        std::future::ready(Err(Error::Net(net::Error::Timeout)))
                    } else {
                        std::future::ready(Ok("reconnected-after-clock-step"))
                    }
                }),
            )
            .await
            .expect("clock step must cancel the 30s transport backoff sleep immediately")
            .expect("second attempt after clock step should succeed");
            assert_eq!(result, "reconnected-after-clock-step");
            assert_eq!(attempts, 2);
            assert!(next.is_none());
        });
    }
}

#[cfg(test)]
mod s4_3_proxy_reconnect_tests {
    use super::*;

    #[tokio::test]
    async fn s4_3_g01c_06_session_disconnect_and_reconnect_preserve_steaminrust_proxy_and_evict_stale_state() {
        use net::connection::ProxyResolution;
        use std::sync::Arc;
        use std::sync::atomic::{AtomicBool, Ordering};
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        // Local loopback HTTP proxy listener (no live internet).
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let proxy_addr = listener.local_addr().unwrap();
        let proxy_url = format!("http://{proxy_addr}");
        let seen_get = Arc::new(AtomicBool::new(false));
        let shutdown = Arc::new(AtomicBool::new(false));

        let seen_srv = seen_get.clone();
        let shutdown_srv = shutdown.clone();
        let proxy_task = tokio::spawn(async move {
            loop {
                if shutdown_srv.load(Ordering::SeqCst) {
                    break;
                }
                let Ok(Ok((mut stream, _))) = tokio::time::timeout(
                    Duration::from_millis(100),
                    listener.accept(),
                ).await else {
                    continue;
                };
                let mut buf = [0u8; 2048];
                let n = tokio::time::timeout(Duration::from_secs(5), stream.read(&mut buf))
                    .await
                    .ok()
                    .and_then(|r| r.ok())
                    .unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]);
                if req.starts_with("GET ") {
                    seen_srv.store(true, Ordering::SeqCst);
                    let _ = stream
                        .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok")
                        .await;
                    let _ = stream.shutdown().await;
                } else {
                    drop(stream);
                }
            }
        });

        let target_host = "steamcloud-usw2.storage.googleapis.com";
        let env_guard = crate::cloud::ProxyEnvGuard::lock_and_set(&[
            ("STEAMINRUST_PROXY", Some(&proxy_url)),
            ("HTTP_PROXY", Some("http://127.0.0.1:1")),
            ("NO_PROXY", Some("*")),
        ])
        .await;

        let owner: SteamId = (1u64 << 32) | 4306;
        let inbox = CloudInbox::default();
        let mut policy = inbox.login(owner);
        let rev1 = inbox.issue(Some(owner), true, &[]);
        assert!(policy.apply(rev1, true, vec![]));

        let pre_permit = policy.permit(440).expect("online session should issue cloud permit");
        assert!(pre_permit.valid());

        // Populate CloudHttpCache and a pending Cloud review before disconnect.
        assert!(crate::cloud::http_for_host(target_host).is_ok());
        assert_eq!(
            crate::cloud::cached_http_proxy(),
            Some(ProxyResolution::Url(proxy_url.clone()))
        );
        let dummy_target = crate::cloud::Target {
            app_id: 440,
            steam_id: owner,
            install_dir: std::path::PathBuf::new(),
            steam_root: None,
            config: None,
            cell_id: 0,
            prefix_user: None,
        };
        let mut cloud_reviews = HashMap::from([(440u32, crate::cloud::Review::new(&dummy_target, None, None))]);

        // 1) Session disconnect transition (exact helper invoked by Online::disconnected):
        //    must revoke active permits, clear stale reviews, and evict stale HTTP proxy pool
        //    while preserving STEAMINRUST_PROXY.
        let mut backoff_state = ReconnectBackoff::new(4306);
        let t0 = tokio::time::Instant::now();
        backoff_state.on_connected(t0);
        let (attempt, wait) = backoff_state.on_disconnect(t0 + Duration::from_secs(5));
        assert_eq!(attempt, 1);
        assert!(wait >= RECONNECT_BACKOFF_MIN);

        reset_cloud_transport_on_link_transition(&mut policy, &mut cloud_reviews, false);
        assert!(!pre_permit.valid(), "disconnect must invalidate pre-disconnect cloud permit");
        assert!(cloud_reviews.is_empty(), "disconnect must clear stale cloud reviews");
        assert!(
            crate::cloud::cached_http_proxy().is_none(),
            "disconnect must evict stale pooled Cloud HTTP client"
        );
        assert!(policy.permit(440).is_none(), "disconnected session must not issue cloud permits");
        assert_eq!(
            net::connection::resolve_proxy_for_host(target_host),
            ProxyResolution::Url(proxy_url.clone()),
            "STEAMINRUST_PROXY must stay intact while reconnecting"
        );

        // 2) Session reconnect transition (exact helper invoked by Online::reconnected):
        //    re-arms policy on a new generation, keeps HTTP cache clean until fresh rebuild,
        //    and allows post-reconnect cloud/session requests through the preserved proxy.
        reset_cloud_transport_on_link_transition(&mut policy, &mut cloud_reviews, true);
        backoff_state.on_connected(t0 + Duration::from_secs(10));
        assert!(crate::cloud::cached_http_proxy().is_none());
        assert!(!policy.apply(rev1, true, vec![]), "stale pre-disconnect preference revision must be rejected");
        let rev2 = inbox.issue(Some(owner), true, &[]);
        assert!(policy.apply(rev2, true, vec![]));
        let post_permit = policy.manual_at(rev2).expect("reconnected session must issue fresh permit");
        assert!(post_permit.valid());

        // Rebuild Cloud HTTP client post-reconnect and confirm STEAMINRUST_PROXY is preserved & functional.
        assert!(crate::cloud::http_for_host(target_host).is_ok());
        assert_eq!(
            crate::cloud::cached_http_proxy(),
            Some(ProxyResolution::Url(proxy_url.clone()))
        );
        let ProxyResolution::Url(resolved_post) = net::connection::resolve_proxy_for_host(target_host) else {
            panic!("STEAMINRUST_PROXY must remain resolved post-reconnect");
        };
        assert_eq!(resolved_post, proxy_url);

        let client = reqwest::Client::builder()
            .no_proxy()
            .proxy(reqwest::Proxy::all(&resolved_post).unwrap())
            .build()
            .unwrap();
        let resp = client
            .get(format!("http://{target_host}/session/post-reconnect"))
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), reqwest::StatusCode::OK);
        assert_eq!(resp.text().await.unwrap(), "ok");
        assert!(seen_get.load(Ordering::SeqCst));

        shutdown.store(true, Ordering::SeqCst);
        let _ = proxy_task.await;
        let expected_prev = env_guard.saved_proxy().map(std::ffi::OsStr::to_os_string);
        let (restored_proxy, cached_after) = env_guard.restore_locked();
        assert_eq!(restored_proxy, expected_prev);
        assert!(cached_after.is_none());
    }
}

fn unix_now() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

/// A packet stream that never delivers anything (while not connected).
fn quiet_events() -> (mpsc::UnboundedSender<Packet>, net::connection::Events) {
    mpsc::unbounded_channel()
}

// This classification applies only to CLIENT_LOGGED_OFF after logon.
fn logged_on_cm_end(code: i32) -> Ended {
    const BUSY: i32 = 10;
    if matches!(code, 3 | BUSY | 16 | eresult::SERVICE_UNAVAILABLE | eresult::TRY_ANOTHER_CM) {
        Ended::Dropped
    } else {
        Ended::Logout(eresult::describe(code, ""))
    }
}

#[test]
fn w20_logged_on_cm_busy_reconnects_without_resurrecting_terminated_logons() {
    for code in [3, 10, 16, eresult::SERVICE_UNAVAILABLE, eresult::TRY_ANOTHER_CM] {
        assert!(matches!(logged_on_cm_end(code), Ended::Dropped));
    }
    for code in [6, 34, 26] { // Signed-out/replaced, and revoked.
        assert!(matches!(logged_on_cm_end(code), Ended::Logout(_)));
    }
}

/// How a server message ends the session.
enum Ended {
    /// Signed out for good (logged off, replaced): back to sign-in.
    Logout(String),
    /// Steam dropped us for a reason that passes (maintenance, busy server).
    Dropped,
}

// Scoped operation cannot join an unrelated automatic reconnect. The actor
// remembers the exact offline transport and internal connection generation.
struct ScopedReconnect {
    request: crate::GoOnlineRequest,
    generation: u64,
}

fn admit_go_online(ticket: crate::GoOnlineTicket, owner: SteamId, transport: u64,
    link: Link, busy: bool, last_operation: u64, needs_auth: bool) -> Result<(), crate::GoOnlineResult> {
    use crate::GoOnlineResult::*;
    if ticket.operation == 0 || ticket.operation <= last_operation || owner == 0 || ticket.owner != owner || ticket.transport == 0
        || ticket.transport != transport || link != Link::Offline || busy {
        return Err(Replaced);
    }
    if needs_auth { return Err(AuthenticationRequired); }
    Ok(())
}

fn manual_online_failure(error: &Error) -> crate::GoOnlineResult {
    use crate::GoOnlineResult::*;
    match error {
        Error::Net(net::Error::EResult(code, _)) | Error::Auth(auth::Error::Net(net::Error::EResult(code, _)))
            if matches!(*code, eresult::ACCESS_DENIED | eresult::INVALID_PASSWORD | eresult::EXPIRED
            | eresult::ACCOUNT_LOGON_DENIED | eresult::INVALID_LOGIN_AUTH_CODE
            | eresult::NEED_TWO_FACTOR | eresult::TWO_FACTOR_MISMATCH
            | eresult::LOGON_SESSION_REPLACED | eresult::LOGGED_IN_ELSEWHERE) => AuthenticationRequired,
        // This specific local error is generated by the selected-account check
        // after a successful logon response, not an arbitrary server detail.
        Error::Other(reason) if reason == "Steam could not confirm the selected account. Sign in again." => AuthenticationRequired,
        _ => FailedStillOffline,
    }
}

#[cfg(test)]
mod scoped_go_online_tests {
    use super::*;
    use crate::{GoOnlineTicket, GoOnlineRequest, GoOnlineResult::*};

    #[test]
    fn w30_admission_is_exact_offline_transport_and_single_operation() {
        let ticket = GoOnlineTicket { operation: 9, owner: 7, transport: 16 };
        assert_eq!(admit_go_online(ticket, 7, 16, Link::Offline, false, 8, false), Ok(()));
        assert_eq!(admit_go_online(ticket, 7, 16, Link::Offline, false, 8, true), Err(AuthenticationRequired));
        assert_eq!(admit_go_online(ticket, 7, 16, Link::Offline, false, 9, false), Err(Replaced));
        assert_eq!(admit_go_online(ticket, 8, 16, Link::Offline, false, 0, false), Err(Replaced));
        assert_eq!(admit_go_online(ticket, 7, 17, Link::Offline, false, 0, false), Err(Replaced));
        assert_eq!(admit_go_online(ticket, 7, 16, Link::Offline, true, 0, false), Err(Replaced));
        assert_eq!(admit_go_online(ticket, 7, 16, Link::Reconnecting { attempt: 1, retry_in: 0 }, false, 0, false), Err(Replaced));
    }

    #[test]
    fn w30_terminal_does_not_cross_transport_generation_or_operation() {
        let ticket = GoOnlineTicket { operation: 9, owner: 7, transport: 16 };
        let (request, mut rx) = GoOnlineRequest::new(ticket).unwrap();
        let duplicate = request.clone();
        let mut pending = Some(ScopedReconnect { request, generation: 3 });
        finish_scoped_reconnect(&mut pending, 7, 16, 4, Authenticated { transport: 17 });
        assert_eq!(rx.try_recv().unwrap(), crate::GoOnlineReceipt { ticket, result: Replaced });
        duplicate.finish(FailedStillOffline);
        assert!(pending.is_none());
        let (request, mut rx) = GoOnlineRequest::new(GoOnlineTicket { operation: 10, ..ticket }).unwrap();
        let mut pending = Some(ScopedReconnect { request, generation: 3 });
        finish_scoped_reconnect(&mut pending, 7, 16, 3, FailedStillOffline);
        assert_eq!(rx.try_recv().unwrap().result, FailedStillOffline);
        assert_eq!(manual_online_failure(&net::Error::EResult(eresult::EXPIRED, String::new()).into()), AuthenticationRequired);
        assert_eq!(manual_online_failure(&net::Error::Timeout.into()), FailedStillOffline);
    }
}

fn finish_scoped_reconnect(pending: &mut Option<ScopedReconnect>, owner: SteamId, origin: u64,
    generation: u64, result: crate::GoOnlineResult) {
    if let Some(pending) = pending.take() {
        let ticket = pending.request.ticket;
        pending.request.finish(if ticket.owner == owner && ticket.transport == origin
            && pending.generation == generation { result } else { crate::GoOnlineResult::Replaced });
    }
}

/// Publish only metadata already fetched with the original live permit.
fn properties_quota_readout_event(
    ticket: crate::cloud::PropertiesQuotaTicket,
    quota: Option<crate::cloud::PropertiesQuota>,
    scope_current: bool,
    policy: &cloud_policy::Policy,
    permit: &cloud_policy::Permit,
) -> Event {
    // Catalog refreshes resend the same settings with a new revision. The
    // current policy must be applied and enabled, and the original app,
    // root and connection witnesses must all still be live. A revocation
    // followed by re-enable cannot revive that permit.
    let result = quota.filter(|_| scope_current && policy.enabled(ticket.app) && permit.valid());
    Event::PropertiesQuotaResult { ticket, result }
}

#[cfg(test)]
#[test]
fn w52_properties_quota_readout_keeps_an_accepted_refresh_but_not_a_revocation() {
    use crate::cloud::{PropertiesQuota as Q, PropertiesQuotaStatus::*};

    let owner = 7;
    let app_id = 42;
    let inbox = CloudInbox::default();
    let mut policy = inbox.login(owner);
    let prefs = |disabled| {
        Queued::new(Command::CloudPreferences { account: owner, steam_root: None, enabled: true, disabled }, &inbox)
    };
    let accept = |policy: &mut cloud_policy::Policy, queued: Queued| {
        let Command::CloudPreferences { enabled, disabled, .. } = queued.command else { unreachable!() };
        assert!(policy.apply(queued.cloud_revision, enabled, disabled));
    };
    let first = prefs(Vec::new());
    let issued = first.cloud_revision;
    accept(&mut policy, first);
    assert!(policy.current(issued, app_id));

    let mut state = crate::State::default();
    state.apply(&Event::LoggedIn { steam_id: owner, account: "fixture".into() });
    state.apply(&Event::Link(Link::Online));
    state.apply(&Event::LaunchEpoch { owner, epoch: 9 });
    state.apply(&Event::Apps(vec![model::OwnedApp { app_id, cloud: Some(model::CloudConfig {
        quota: 999, ..Default::default()
    }), ..Default::default() }]));
    let visit = (1, 1);
    let ticket = state.begin_properties_quota(app_id, visit, false).unwrap();
    let permit = policy.preflight(app_id).unwrap();
    let scope = ticket.current(owner, 9);
    accept(&mut policy, prefs(Vec::new()));
    assert!(!policy.current(issued, app_id));
    assert!(permit.valid());
    let used = Q { used: Some(17), limit: None };
    state.apply(&properties_quota_readout_event(ticket, Some(used), scope, &policy, &permit));
    assert_eq!(state.properties_quota_status(app_id, visit), Some(Ready(used)));

    for reply in [Q { used: None, limit: Some(240) }, Q { used: None, limit: None }] {
        let retry = state.begin_properties_quota(app_id, visit, true).unwrap();
        let scope = retry.current(owner, 9);
        let permit = policy.preflight(app_id).unwrap();
        state.apply(&properties_quota_readout_event(retry, Some(reply), scope, &policy, &permit));
        assert_eq!(state.properties_quota_status(app_id, visit), Some(Ready(reply)));
        assert_eq!(reply.available(), None); // no data from a previous reply or config
    }
    let retry = state.begin_properties_quota(app_id, visit, true).unwrap();
    let scope = retry.current(owner, 9);
    let before_revoke = policy.preflight(app_id).unwrap();
    accept(&mut policy, prefs(vec![app_id]));
    accept(&mut policy, prefs(Vec::new()));
    assert!(policy.enabled(app_id) && !before_revoke.valid());
    let both = Q { used: Some(0), limit: Some(0) };
    state.apply(&properties_quota_readout_event(retry, Some(both), scope, &policy, &before_revoke));
    assert_eq!(state.properties_quota_status(app_id, visit), Some(Failed));
    let retry = state.begin_properties_quota(app_id, visit, true).unwrap();
    let scope = retry.current(owner, 9);
    let current = policy.preflight(app_id).unwrap();
    state.apply(&properties_quota_readout_event(retry, Some(both), scope, &policy, &current));
    assert_eq!(state.properties_quota_status(app_id, visit), Some(Ready(both)));
    assert_eq!(both.available(), Some(0));
}

/// The signed-in session, connected or not. `link` is `None` for offline
/// mode: everything comes from the cache saved at the last sign-in. A lost
/// connection doesn't end it: running games and the UI carry on while it
/// reconnects in the background.
async fn online(
    link: Option<(Connection, net::connection::Events, Logon)>,
    cmds: &mut Cmds,
    sink: &Sink,
    account: &store::SavedAccount,
    storage: &SharedStorageJobs,
    next_login: &mut Option<Command>,
) -> Result<String, Error> {
    // Workers outlive their spawning future. Revoke this generation on every
    // exit, before run() announces the end of the login. Reconnects stay here.
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    let download_login = crate::download::held::ticket();
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    let mut join_login = odin_stop::order();
    #[cfg(all(target_os = "linux", not(target_arch = "aarch64")))]
    let mut join_login = 0u64;
    let generation_events = login_events::LoginEvents::new(sink);
    let sink = &generation_events.events;
    let chat_sink = &generation_events.chat;
    let mut chat_window = crate::chat_delivery::Window::new();
    let mut community_floor = community_order();
    let mut status_posts = StatusPostWindow::default();
    let mut home_thread_read: Option<HomeThreadRead> = None;
    let mut group_requests = crate::chat_groups::GroupWindow::default();
    launch::repair_registry();
    let (ipc_server, mut ipc_rx) = crate::ipc::Server::start();
    // Put Valve's steamclient back in the registry however this session ends.
    struct RestoreRegistry;
    impl Drop for RestoreRegistry {
        fn drop(&mut self) {
            launch::swap_restore_now();
        }
    }
    let _restore = RestoreRegistry;
    let offline_start = link.is_none();
    // Keeps the quiet stream open while not connected.
    let mut quiet_tx: Option<mpsc::UnboundedSender<Packet>> = None;
    let (conn, mut events, info) = match link {
        Some(l) => l,
        None => {
            let (tx, rx) = quiet_events();
            quiet_tx = Some(tx);
            (Connection::closed(), rx, Logon { steam_id: account.steam_id, heartbeat: 9, cell_id: 0, public_ip: 0 })
        }
    };
    // Publish family snapshots and accepted preferences in order.
    let family_gate = std::sync::Arc::new(tokio::sync::Mutex::new(()));
    let me = info.steam_id;
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    let qa_login = qa_verify::begin_login(me);
    let (cloud_tx, mut cloud_rx) = mpsc::unbounded_channel();
    let (region_probe_tx, mut region_probe_rx) = mpsc::unbounded_channel::<crate::RegionProbeReceipt>();
    let mut region_probes = RegionProbeGate::default();
    let (quota_tx, mut quota_rx) = mpsc::unbounded_channel::<(
        crate::cloud::PropertiesQuotaTicket, cloud_policy::Permit, Option<crate::cloud::PropertiesQuota>
    )>();
    let mut last_quota: Option<crate::cloud::PropertiesQuotaTicket> = None;
    let (manual_app_tx,mut manual_app_rx)=mpsc::unbounded_channel::<ManualAppReceipt>();
    let (free_tool_tx,mut free_tool_rx)=mpsc::unbounded_channel::<FreeToolEvent>();
    let mut achievement_reads = achievement_reads::Reads::default();
    let (conn_tx, _) = tokio::sync::watch::channel(conn.clone());
    let mut st = Online {
        osk_read: OskListRead::default(),
        conn: conn.clone(),
        conn_tx,
        voice: VoiceTransport::new(sink, cmds.voice_rooms.clone()),
        beta_access: beta_access::BetaAccess::default(),
        me,
        account: account.account_name.clone(),
        friends: HashMap::new(),
        personas: HashMap::new(),
        apps: HashMap::new(),
        playing: None,
        running: HashMap::new(),
        pending_play: HashSet::new(),
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        native_pending_launches: Default::default(),
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        stop_routes: HashMap::new(),
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        stop_reviews: Default::default(),
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        native_hdr: None,
        stop_flags: HashMap::new(),
        cell_id: info.cell_id,
        download_cell: None,
        names_asked: Default::default(),
        nicknames: Default::default(),
        download_host: None,
        steam_root: None,
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        steam_root_owner: None,
        auto_cloud: cmds.cloud.login(me),
        cloud_tx,
        cloud_active: HashMap::new(),
        cloud_review_sources: HashMap::new(),
        cloud_review_origins: HashMap::new(),
        cloud_retry_blocked: HashMap::new(),
        cloud_choices: HashMap::new(),
        download_settings_seen: [0; 2],
        peer_content_settings: Default::default(),
        notification_preferences: Default::default(),
        private_apps: Default::default(),
        cloud_runs: HashMap::new(),
        cloud_reviews: HashMap::new(),
        launch_epoch: next_launch_epoch(),
        legacy_link_floor: legacy_link_order(),
        inspection_epoch: InspectionEpoch::default(),
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        move_scope: StorageMoveScope::new(storage.clone()),
        cloud_turn: 0,
        cloud_pending_read: std::sync::atomic::AtomicU64::new(0),
        cloud_report_read: 0,
        launched_dirs: HashMap::new(),
        queue: Default::default(),
        language_licenses: None,
        frozen_dlc_seen: HashSet::new(),
        frozen_dlc_active: None,
        active_req: None,
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        active_copy: None,
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        verify_copies: HashMap::new(),
        throttle: Default::default(),
        download_games: Default::default(),
        manual_requests: Default::default(),
        manual_catalog: Default::default(),
        manual_app_tx, free_tool_tx, free_tools:Default::default(),
        #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
        restored_paused: Default::default(),
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        held: Default::default(),
        downloads_restored: false,
        apps_fresh: false,
        verifying: HashMap::new(),
        integrity_verifies: HashMap::new(),
        integrity_verify_seen: HashMap::new(),
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        legacy_verify_issued: HashMap::new(),
        active: None,
        limit_kbps: 0,
        concurrency: 16,
        refresh_token: account.refresh_token.clone(),
        web: Default::default(),
        sale_assets: Default::default(),
        sale_rules: Default::default(),
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        collection_epoch: (!offline_start).then(|| (crate::download::held::ticket(), login_events::LoginEvents::new(sink))),
        workshop_events: std::sync::Arc::new(login_events::LoginEvents::new(sink)),
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        workshop_since: download_login,
        profile_events: login_events::LoginEvents::new(sink),
        profile_read: None,
        discovery_reads:Default::default(),
        family_events: login_events::LoginEvents::new(sink),
        family_launch: Default::default(),
        home_thread_family: Default::default(),
        store_recs_attempt: 0,
        family_gate: family_gate.clone(),
        rich_presence: Default::default(),
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        family_since: download_login,
        inbox: Inbox::default(),
        cart: Default::default(),
        inventory_writes: Default::default(),
        review_scope: Default::default(),
        wishlist: Default::default(),
        ipc: ipc_server,
        join_epoch: {
            let mut epoch = friend_join::JoinEpoch::new(me);
            if offline_start {
                epoch.invalidate();
            }
            epoch
        },
        launch_tokens: HashMap::new(),
        network_privacy_login: Default::default(),
        network_privacy_launches: HashMap::new(),
        launch_layouts: HashMap::new(),
        layout_authority: HashMap::new(),
        pad_users: HashSet::new(),
        vpad_users: HashMap::new(),
        official: HashMap::new(),
        handoffs: Handoffs::default(),
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        steam_exit: SteamExitReview::default(),
        drm_relaunch: Default::default(),
        country: String::new(),
        wallet_currency: None,
        quote_events: None,
        auth: crate::ipc::Auth::new(info.public_ip),
        link: if offline_start { Link::Offline } else { Link::Online },
        generation: 0,
        last_rx: std::time::Instant::now(),
        probing: false,
        persona_state: PersonaState::Online,
        unconnected_play: HashMap::new(),
        auto_paused: false,
        auto_downloads: !cfg!(all(target_os = "linux", target_arch = "aarch64")) || cmds.auto_downloads,
        cache_dirty: false,
        cache_refresh: offline::CacheRefresh::default(),
        catalog_worker: CatalogWorker::default(),
        store_os: Default::default(),
        catalog_retry: CatalogRetryState::default(),
        cache_gaps: Default::default(),
        cache_saved: std::time::Instant::now(),
        active_groups: Default::default(),
        shader_jobs: Default::default(),
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        odin_shader_jobs: Default::default(),
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        odin_install_jobs: Default::default(),
        prefix_setups: Default::default(),
        from_offline: false,
    };
    let (dl_tx, mut dl_rx) = mpsc::unbounded_channel::<DownloadTerminal>();
    let (dlc_ready_tx, mut dlc_ready_rx) = mpsc::unbounded_channel::<crate::download::FrozenDlcReady>();
    let (apps_tx, mut apps_rx) = mpsc::unbounded_channel::<CatalogReceipt>();
    let (store_os_tx, mut store_os_rx) = mpsc::unbounded_channel::<library::StoreOsReceipt>();
    let (catalog_retry_tx, mut catalog_retry_rx) = mpsc::unbounded_channel::<(SteamId, u64, CatalogKey)>();
    let (exit_tx, mut exit_rx) = mpsc::unbounded_channel::<(AppId, LaunchUpdate)>();
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    let mut preparations = odin_stop::Preparations::default();
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    let mut abort: Option<odin_stop::PendingAbort> = None;
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    let mut stopping = HashMap::<AppId, u64>::new();
    // Signal delivery can precede the blocking stop worker's flag write.
    // Retain the exact accepted Stop/Abort intent until this run settles;
    // do not alter the old abort-only `stopping` notification path.
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    let mut native_stop_intents = HashMap::<AppId, std::sync::Weak<std::sync::atomic::AtomicBool>>::new();
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    let mut normal_stop_receipts = HashMap::<AppId, (u64, crate::StopReviewTicket)>::new();
    // Installers, Workshop and shaders keep independent worker identities.
    let (launch_tx, mut launch_rx) = mpsc::unbounded_channel::<StepMessage<()>>();
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    let (prep_tx, mut prep_rx) = mpsc::unbounded_channel::<OdinPreparation>();
    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
    let (_prep_tx, mut prep_rx) = mpsc::unbounded_channel::<()>();
    #[cfg(not(windows))]
    let (prefix_tx, mut prefix_rx) = mpsc::unbounded_channel::<(
        crate::LaunchScope, std::path::PathBuf, crate::LaunchArgs,
        PrefixWorkerLease, Result<launch::PrefixReadback, PrefixJobError>)>();
    #[cfg(windows)]
    let (_prefix_tx, mut prefix_rx) = mpsc::unbounded_channel::<()>();
    let (ws_tx, mut ws_rx) = mpsc::unbounded_channel::<StepMessage<Sink>>();
    let (sh_tx, mut sh_rx) = mpsc::unbounded_channel::<StepMessage<std::sync::Arc<std::sync::atomic::AtomicBool>>>();
    // Verifications that ended.
    let (vf_tx, mut vf_rx) = mpsc::unbounded_channel::<(AppId, std::sync::Arc<local::manage::Progress>,
        local::manage::VerifyReport, Option<crate::VerifyQaRequest>)>();
    // Reconnect attempts, and checks of a connection that went quiet.
    // Keep the attempt inside this login: a detached logon can still remove a
    // saved account on rejection after logout or a subsequent fresh login.
    let mut reconnecting = None;
    let mut scoped_reconnect: Option<ScopedReconnect> = None;
    let mut last_scoped_online_operation = 0;
    // Keep an auth denial local to this offline login. Explicit sign-in is
    // still available; repeated Go online cannot retry a denied token.
    let mut offline_needs_sign_in = false;
    let (probe_tx, mut probe_rx) = mpsc::unbounded_channel::<(u64, bool)>();
    let (flush_tx, mut flush_rx) = mpsc::unbounded_channel::<()>();
    let mut retry_at: Option<tokio::time::Instant> = None;
    let mut clock_rx = subscribe_clock_step();
    let mut clock_jump_monitor = ClockJumpMonitor::now();
    let mut clock_step_pending = false;
    let mut reconnect_backoff = ReconnectBackoff::new(
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos() as u64)
            .unwrap_or(1),
    );
    if !offline_start {
        reconnect_backoff.on_connected(tokio::time::Instant::now());
    }
    let mut hb = tokio::time::interval(Duration::from_secs(info.heartbeat.clamp(5, 60) as u64));
    hb.tick().await;
    // Session serializes policy changes with pause/resume, disconnect and storage checks.
    let mut throttle_tick = tokio::time::interval(Duration::from_millis(500));
    throttle_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut integrity_tick = tokio::time::interval(Duration::from_millis(500));
    integrity_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    // Polled only while an approved batch has pending capabilities (never a new sweep).
    let mut catalog_tick = tokio::time::interval(Duration::from_secs(60));
    catalog_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut reconnect_tick = tokio::time::interval(Duration::from_secs(5));
    reconnect_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

    if !offline_start {
        let live = st.live_social() && st.account != "demo";
        st.network_privacy_login.bind(me, st.launch_epoch, live);
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        st.move_scope.bind(me, st.launch_epoch);
        sink(Event::LoggedIn { steam_id: me, account: account.account_name.clone() });
        sink(Event::LaunchEpoch { owner: me, epoch: st.launch_epoch });
    }
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    {
        st.held = crate::download::held::Queue::load(store::read_transfer(st.downloads_path()));
        if !offline_start { st.publish_held(sink); }
    }
    if offline_start {
        match offline::load_account_for(me, &account.account_name) {
            Some(cache) => st.start_offline(cache, sink),
            None => return Err(Error::Other("No offline data for this account".into())),
        }
    } else {
        sink(Event::Link(Link::Online));
        st.connected(sink);
        // Show the library saved at the last sign-in right away, like Steam;
        // the fresh one from Steam replaces it in a few seconds.
        if let Some(cache) = offline::load_account_for(me, &account.account_name).filter(|c| !c.apps.is_empty()) {
            tracing::info!("showing the saved library ({} apps) while Steam sends the current one", cache.apps.len());
            st.apps = cache.apps.iter().map(|a| (a.app_id, a.clone())).collect();
            sink(Event::Apps(cache.apps));
        }
        // Play time and stats from an earlier offline run go to Steam now.
        st.flush_offline(sink);
    }
    st.send_offline_lists(sink);

    // The connection is gone: carry on without it and try again soon.
    macro_rules! lost {
        ($why:expr) => {{
            tracing::warn!("lost the connection to Steam: {}", $why);
            status_posts.retire();
            group_requests.retire();
            chat_window.disconnect(chat_sink);
            chat_window = crate::chat_delivery::Window::new();
            let now = tokio::time::Instant::now();
            let (attempt, wait) = reconnect_backoff.on_disconnect(now);
            let (tx, rx) = st.drop_connection(
                sink,
                Link::Reconnecting { attempt, retry_in: wait.as_secs().max(1) as u32 },
            );
            events = rx;
            quiet_tx = Some(tx);
            retry_at = Some(now + wait);
        }};
    }

    // The last step before a game starts, like Steam's "Processing Vulkan
    // shaders": compile its shaders (Linux). Games the official client runs
    // get Steam's own.
    macro_rules! launch_now {
        ($app_id:expr, $install_dir:expr, $args:expr) => {{
            launch_now!($app_id, $install_dir, $args, None::<CloudGuard>)
        }};
        ($app_id:expr, $install_dir:expr, $args:expr, $preadmitted:expr) => {{
            let (app_id, install_dir, args): (AppId, std::path::PathBuf, crate::LaunchArgs) = ($app_id, $install_dir, $args);
            let preadmitted: Option<CloudGuard> = $preadmitted;
            let held_pause = preadmitted.is_some();
            if let Some(reason) = st.family_play_block(app_id) {
                #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                preparations.finish(app_id);
                st.launch_failed(app_id, crate::LaunchPhase::Spawn, reason.into(), sink);
                continue;
            }
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            if prefix_cleanup_blocks_copy(&install_dir) {
                preparations.finish(app_id);
                st.launch_failed(app_id, crate::LaunchPhase::Spawn, prefix_cleanup_block_reason().into(), sink);
                continue;
            }
            if st.prefix_setups.running(app_id) {
                continue;
            }
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            let turn = preparations.turn(app_id).unwrap_or(0);
            #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
            let turn = st.cloud_turn;
            // Preserve the local-only decision through delayed setup and shader jobs.
            let args = if st.auto_cloud.enabled(app_id) { args } else { args.without_automatic_cloud() };
            if store::qa_play_active() && !private_launch_metadata_matches(app_id, st.apps.get(&app_id).map(|app| app.app_id)) {
                #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                preparations.finish(app_id);
                st.launch_failed(app_id, crate::LaunchPhase::Spawn, "Private QA play requires current game metadata.".into(), sink);
                continue;
            }
            let local_only_guard = if args.skip_cloud_upload && !st.running.contains_key(&app_id) {
                #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                if let Err(e) = args.check_selected_copy(app_id, &install_dir) {
                    st.launch_failed(app_id, crate::LaunchPhase::Spawn, e, sink);
                    continue;
                }
                if let Some(guard) = preadmitted { Some(guard) }
                else {
                    let Ok(guard) = cloud_lock(st.me, app_id).try_lock_owned() else {
                        st.launch_failed(app_id, crate::LaunchPhase::Spawn, "Steam Cloud is already syncing this game.".into(), sink);
                        continue;
                    };
                    Some(guard)
                }
            } else { None };
            let app = st.apps.get(&app_id);
            let mode = match app.map(|app| st.game_launch_mode(app, &install_dir, &args)).transpose() {
                Ok(mode) => mode,
                Err(e) => {
                    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                    if store::qa_play_active() { preparations.finish(app_id); }
                    st.launch_failed(app_id, crate::LaunchPhase::Spawn, e, sink);
                    continue;
                }
            };
            if let Err(e) = launch::safe_connect_args(&args.connect) {
                st.launch_failed(app_id, crate::LaunchPhase::Spawn, e, sink);
                continue;
            }
            // The isolated QA route must not infer that missing metadata or
            // a failed script discovery means there is no install script.
            // This is before pending(), which can otherwise prepare a real prefix.
            let checked = match app {
                Some(app) => crate::installscript::qa_play_check(app, &install_dir),
                None if store::qa_play_active() => Err("Private QA play requires current game metadata.".into()),
                None => Ok(()),
            };
            if let Err(reason) = checked {
                #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                preparations.finish(app_id);
                st.launch_failed(app_id, crate::LaunchPhase::Spawn, reason, sink);
                continue;
            }
            if !st.running.contains_key(&app_id)
                && app.zip(mode.as_ref()).is_some_and(|(app, mode)| launch::needs_anti_cheat_warning(app, &install_dir, mode))
            {
                sink(Event::AntiCheatWarning { app_id, install_dir, args, skip_cloud: true });
            } else {
            // An invalid launch cannot change any local saves. Preserve
            // earlier pending work until this request passes validation.
            if let Some(_guard) = local_only_guard {
                if !held_pause && st.apps.get(&app_id).is_some_and(|a| a.cloud.is_some()) && offline::hold_cloud_pending(st.me, app_id).is_err() {
                    st.launch_failed(app_id, crate::LaunchPhase::Spawn, "Could not pause an earlier Steam Cloud upload.".into(), sink);
                    continue;
                }
                st.cloud_reviews.remove(&app_id);
                st.auto_cloud.started(app_id, false);
            }
            // Steam's download and shader settings as chosen in Aurora,
            // before anything of Steam's starts for this game.
            if !st.shaders_busy(app_id) && !st.running.contains_key(&app_id)
                && !matches!(mode, Some(crate::LaunchMode::OfficialSteam { .. }))
            {
                launch::apply_steam_prefs();
            }
            // First launch: the game's install script (registry keys,
            // anti-cheat setup…), like Steam's "Running install script".
            // The official client runs its own.
            let busy = st.running.contains_key(&app_id) || st.shaders_busy(app_id);
            let starts_here = !matches!(mode, Some(crate::LaunchMode::OfficialSteam { .. }));
            let script = match app.filter(|_| !busy && starts_here).map(|a| crate::installscript::pending_checked(a, &install_dir)) {
                Some(crate::installscript::PendingCheck::Pending(p)) => Some(p),
                Some(crate::installscript::PendingCheck::Rejected(reason)) => {
                    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                    {
                        if let Ok(key) = cloud_policy::CopyKey::new(&install_dir) {
                            let receipt = st.preparation_ticket(app_id, key.path());
                            preparation_receipt(sink, &receipt, &install_dir, 1, crate::LaunchPreparationStage::InstallFailed, false);
                        }
                        preparations.finish(app_id);
                    }
                    st.launch_failed(app_id, crate::LaunchPhase::Spawn, reason.into(), sink);
                    continue;
                }
                _ => None,
            };
            // First launch in a new Proton prefix, no install script to
            // create it: set it up so our steamclient answers from the start.
            #[cfg(not(windows))]
            let prefix_candidate = app.filter(|_| mode == Some(crate::LaunchMode::Aurora) && script.is_none() && !busy);
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            let mut prefix_files = if prefix_candidate.is_some() {
                match st.claim_copy(app_id, &install_dir) {
                    Some(files) => Some(files),
                    None => {
                        preparations.finish(app_id);
                        st.launch_failed(app_id, crate::LaunchPhase::Spawn, cloud_policy::COPY_BUSY.into(), sink);
                        continue;
                    }
                }
            } else { None };
            #[cfg(not(windows))]
            let setup = match prefix_candidate {
                Some(app) => match launch::prefix_setup(app, &install_dir) {
                    Ok(launch::PrefixPreparation::NotApplicable) => None,
                    Ok(launch::PrefixPreparation::Ready(readback)) => {
                        if let Err(error) = readback.recheck(app, &install_dir) {
                            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                            preparations.finish(app_id);
                            st.launch_failed(app_id, crate::LaunchPhase::Spawn, error.message().into(), sink);
                            continue;
                        }
                        None
                    }
                    Ok(launch::PrefixPreparation::SetupRequired(initializer)) => Some(initializer),
                    Err(error) => {
                        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                        preparations.finish(app_id);
                        st.launch_failed(app_id, crate::LaunchPhase::Spawn, error.message().into(), sink);
                        continue;
                    }
                },
                None => None,
            };
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            let queued = preparations.queued(app_id);
            #[cfg(not(windows))]
            if let Some(initializer) = setup {
                let scope = st.launch_scope(app_id, crate::LaunchPhase::Spawn);
                let Some(ticket) = st.prefix_setups.begin(app_id) else { continue };
                let instance = ticket.instance();
                let mut lease = PrefixWorkerLease { scope, instance, setup: Some(ticket),
                    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                    files: prefix_files.take(),
                    started: false, verified: false };
                sink(Event::InstallScript { app_id, step: Some("Proton setup".into()) });
                #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                preparations.wait_for_files(app_id, turn);
                let tx = prefix_tx.clone();
                tokio::task::spawn_blocking(move || {
                    // The lease is kept in the receipt until the actor checks
                    // the exact launch scope, even if initialization fails.
                    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                        {
                            if queued.upgrade().is_none() { return Err(PrefixJobError::CancelledBeforeStart); }
                            if !lease.files.as_ref().is_some_and(|files| files.matches(&install_dir)) {
                                return Err(PrefixJobError::Prepare(launch::PrepareFailure::ScopeChanged));
                            }
                            args.check_selected_copy(app_id, &install_dir).map_err(PrefixJobError::CopyChanged)?;
                            if queued.upgrade().is_none() { return Err(PrefixJobError::CancelledBeforeStart); }
                        }
                        lease.begin_run();
                        initializer.run(Duration::from_secs(180)).map_err(PrefixJobError::Prepare)
                    })).unwrap_or_else(|_| Err(PrefixJobError::Prepare(
                        if lease.started { launch::PrepareFailure::CleanupUnverified }
                        else { launch::PrepareFailure::Unknown })));
                    lease.observe_result(&result);
                    let _ = tx.send((scope, install_dir, args, lease, result));
                });
                continue;
            }
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            drop(prefix_files);
            if let Some(p) = script {
                #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                {
                    let Some(files) = st.claim_copy(app_id, &install_dir) else {
                        preparations.finish(app_id);
                        st.launch_failed(app_id, crate::LaunchPhase::Spawn, cloud_policy::COPY_BUSY.into(), sink);
                        continue;
                    };
                    let script_ticket = if crate::installscript::odin_install::enabled() {
                        match crate::installscript::odin_install::reserve(app_id) {
                            Ok(ticket) => Some(ticket),
                            Err(reason) => {
                                preparations.finish(app_id);
                                st.launch_failed(app_id, crate::LaunchPhase::Spawn, reason.into(), sink);
                                continue;
                            }
                        }
                    } else { None };
                    let ticket = st.preparation_ticket(app_id, files.key().path());
                    st.odin_install_jobs.insert(app_id, ticket.clone());
                    preparations.wait_for_files(app_id, turn);
                    preparation_receipt(sink, &ticket, &install_dir, 1, crate::LaunchPreparationStage::InstallPreparing, false);
                    let worker = OdinPreparationWorker { ticket, dir: install_dir, args, _files: files };
                    let tx = prep_tx.clone();
                    tokio::task::spawn_blocking(move || {
                        use crate::installscript::RunOutcome;
                        let supervised = script_ticket.is_some();
                        let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                            if queued.upgrade().is_none() || worker.args.check_selected_copy(app_id, &worker.dir).is_err()
                                || queued.upgrade().is_none() || !worker._files.matches(&worker.dir)
                            {
                                return RunOutcome::Rejected("The selected installed copy is no longer available.");
                            }
                            if let Some(ticket) = script_ticket {
                                ticket.run(p, |_| {})
                            } else {
                                crate::installscript::run_checked(p, |_| {})
                            }
                        })).unwrap_or(RunOutcome::ExecutedUnconfirmed { completed: 0,
                            reason: "The installation worker did not finish. Review the installer before trying again." });
                        if supervised && crate::installscript::odin_install::check(app_id).is_err() {
                            // This provider cannot distinguish Draining from Retry in a typed readout.
                            // Keep the copy protected until a subsequent explicit Play is able to
                            // reopen the provider's Retry state; never infer an installer exit.
                            cloud_policy::retain_install_drain(app_id, worker._files.clone());
                        }
                        let _ = tx.send(OdinPreparation::Install(worker, outcome));
                    });
                }
                #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
                {
                    sink(Event::InstallScript { app_id, step: Some(String::new()) });
                    let sink = sink.clone();
                    let reply = StepReply::new(launch_tx.clone(), (turn, app_id, install_dir, args, (), None));
                    tokio::task::spawn_blocking(move || {
                        let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                            crate::installscript::run_checked(p, |s| sink(Event::InstallScript { app_id, step: Some(s.to_string()) }))
                        })).unwrap_or(crate::installscript::RunOutcome::ExecutedUnconfirmed {
                            completed: 0,
                            reason: "The installation worker did not finish. Review the installer before trying again.",
                        });
                        sink(Event::InstallScript { app_id, step: None });
                        reply.finish_install(outcome);
                    });
                }
            } else {
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            {
                use crate::shaders::PendingState;
                let pending = if !busy && starts_here && app.is_some() {
                    crate::shaders::pending_checked(&install_dir, app_id)
                } else { Ok(PendingState::Disabled) };
                if st.shaders_busy(app_id) { continue; }
                match pending {
                    Ok(PendingState::Ready(p)) => {
                        let Some(files) = st.claim_copy(app_id, &install_dir) else {
                            preparations.finish(app_id);
                            st.launch_failed(app_id, crate::LaunchPhase::Spawn, cloud_policy::COPY_BUSY.into(), sink);
                            continue;
                        };
                        let ticket = st.preparation_ticket(app_id, files.key().path());
                        let cancel = p.cancel_token();
                        st.odin_shader_jobs.insert(app_id, OdinShaderJob { ticket: ticket.clone(),
                            dir: install_dir.clone(), cancel: cancel.clone(), files: files.clone(), sequence: 1, skipping: false });
                        preparations.wait_for_files(app_id, turn);
                        preparation_receipt(sink, &ticket, &install_dir, 1,
                            crate::LaunchPreparationStage::ShaderCompiling { done: 0, total: 0 }, true);
                        let worker = OdinPreparationWorker { ticket, dir: install_dir, args, _files: files };
                        let tx = prep_tx.clone();
                        tokio::task::spawn_blocking(move || {
                            use crate::shaders::CompileEnd;
                            let outcome = if queued.upgrade().is_none()
                                || worker.args.check_selected_copy(app_id, &worker.dir).is_err()
                                || queued.upgrade().is_none() || !worker._files.matches(&worker.dir)
                            { Ok(CompileEnd::NotStarted) } else {
                                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                                    crate::shaders::compile_checked(&p, &cancel, |e| {
                                        let _ = tx.send(OdinPreparation::ShaderProgress(worker.ticket.clone(), e));
                                    })
                                })).unwrap_or_else(|_| Ok(CompileEnd::ReapFailed("Shader worker result is unconfirmed.".into())))
                            };
                            let recover = matches!(outcome, Ok(CompileEnd::ReapFailed(_)));
                            let retained = recover.then(|| (worker.ticket.clone(), worker._files.clone()));
                            let _ = tx.send(OdinPreparation::Shader(worker, outcome));
                            if let Some((ticket, files)) = retained {
                                loop {
                                    match cancel.retry_reap() {
                                        Ok(true) => {
                                            let _ = tx.send(OdinPreparation::ShaderReaped(ticket));
                                            break;
                                        }
                                        Ok(false) => {
                                            // No recorded child is not proof of exit. Keep the file gate closed.
                                            cloud_policy::retain_unknown_shader(files);
                                            break;
                                        }
                                        Err(_) => std::thread::sleep(Duration::from_secs(2)),
                                    }
                                }
                            }
                        });
                    }
                    other => {
                        if other.is_err() || matches!(other, Ok(PendingState::ToolUnavailable | PendingState::PreviouslyDegraded)) {
                            if let Ok(key) = cloud_policy::CopyKey::new(&install_dir) {
                                let ticket = st.preparation_ticket(app_id, key.path());
                                preparation_receipt(sink, &ticket, &install_dir, 1,
                                    crate::LaunchPreparationStage::ShaderDegraded, false);
                            }
                        }
                        let files = if !busy && starts_here && app.is_some() {
                            let Some(files) = st.claim_copy(app_id, &install_dir) else {
                                preparations.finish(app_id);
                                st.launch_failed(app_id, crate::LaunchPhase::Spawn, cloud_policy::COPY_BUSY.into(), sink);
                                continue;
                            };
                            Some(files)
                        } else { None };
                        let _ = st.launch(app_id, &install_dir, &args, sink, &exit_tx, None).await;
                        drop(files);
                        if store::qa_play_active() && !st.running.contains_key(&app_id) { preparations.finish(app_id); }
                    }
                }
            }
            #[cfg(all(not(windows), not(all(target_os = "linux", target_arch = "aarch64"))))]
            {
                let pending = app.filter(|_| !busy && starts_here)
                    .and_then(|_| crate::shaders::pending(&install_dir, app_id));
                match pending {
                    // Already compiling: Play again doesn't start it twice.
                    _ if st.shaders_busy(app_id) => {}
                    Some(p) => {
                        let cancel = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
                        st.shader_jobs.insert(app_id, cancel.clone());
                        sink(Event::ShaderCompile { app_id, done: 0, total: 0 });
                        let sink = sink.clone();
                        let reply = StepReply::new(sh_tx.clone(), (turn, app_id, install_dir, args, cancel.clone(), None));
                        tokio::task::spawn_blocking(move || {
                            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                            if let Err(error) = reply.check(&queued) {
                                reply.finish(Some(error));
                                return;
                            }
                            let mut last = None;
                            let result = crate::shaders::compile(&p, &cancel, |done, total| {
                                #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                                if queued.upgrade().is_none() {
                                    return;
                                }
                                if last != Some((done, total)) {
                                    last = Some((done, total));
                                    sink(Event::ShaderCompile { app_id, done, total });
                                }
                            });
                            if let Err(e) = result {
                                tracing::warn!("shaders for {app_id}: {e}");
                            }
                            #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
                            sink(Event::ShaderCompileDone { app_id });
                            reply.finish(None);
                        });
                    }
                    None => {
                        let _ = st.launch(app_id, &install_dir, &args, sink, &exit_tx, None).await;
                        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                        if store::qa_play_active() && !st.running.contains_key(&app_id) { preparations.finish(app_id); }
                    }
                }
            }
            #[cfg(windows)]
            {
                let _ = st.launch(app_id, &install_dir, &args, sink, &exit_tx, None).await;
            }
            }
            }
        }};
    }

    // Launch with Steam Cloud first, like Steam: bring down newer cloud
    // saves (games the official client runs get its own cloud sync).
    macro_rules! launch_cloud {
        ($app_id:expr, $install_dir:expr, $args:expr) => {{
            let (app_id, install_dir, args): (AppId, std::path::PathBuf, crate::LaunchArgs) = ($app_id, $install_dir, $args);
            if store::qa_play_active() && !private_launch_metadata_matches(app_id, st.apps.get(&app_id).map(|app| app.app_id)) {
                #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                preparations.finish(app_id);
                st.launch_failed(app_id, crate::LaunchPhase::Cloud, "Private QA play requires current game metadata.".into(), sink);
                continue;
            }
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            if prefix_cleanup_blocks_copy(&install_dir) {
                preparations.finish(app_id);
                st.launch_failed(app_id, crate::LaunchPhase::Spawn, prefix_cleanup_block_reason().into(), sink);
                continue;
            }
            if st.prefix_setups.running(app_id) {
                continue;
            }
            if let Err(e) = launch::safe_connect_args(&args.connect) {
                st.launch_failed(app_id, crate::LaunchPhase::Cloud, e, sink);
            } else {
                // Like Steam: bring down newer cloud saves first.
                let sync = match st.apps.get(&app_id).map(|app| st.game_launch_mode(app, &install_dir, &args)).transpose() {
                    Ok(mode) => mode.is_some_and(|m| m.uses_aurora_sync()),
                    Err(e) => {
                        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                        if store::qa_play_active() { preparations.finish(app_id); }
                        st.launch_failed(app_id, crate::LaunchPhase::Cloud, e, sink);
                        continue;
                    }
                };
                match st.cloud_target(app_id, &install_dir).filter(|_| sync && !args.skip_cloud_upload) {
                    // Offline: play with the saves on this PC; they go up once online.
                    Some(_) if st.link != Link::Online && !st.running.contains_key(&app_id) => {
                        sink(Event::CloudSkipped { app_id });
                        launch_now!(app_id, install_dir, args);
                    }
                    Some(target) if !st.running.contains_key(&app_id) => {
                        let Ok(guard) = cloud_lock(st.me, app_id).try_lock_owned() else {
                            st.launch_failed(app_id, crate::LaunchPhase::Cloud, "Steam Cloud is already syncing this game.".into(), sink);
                            continue;
                        };
                        let Some(permit) = st.auto_cloud.preflight(app_id) else {
                            st.launch_failed(app_id, crate::LaunchPhase::Cloud, "Steam Cloud settings changed. Please press Play again.".into(), sink);
                            continue;
                        };
                        let work = CloudWork::Sync(crate::cloud::Mode::Download, vec![], vec![], None);
                        st.start_cloud(target, permit, guard, work, Some(args), sink);
                    }
                    _ => launch_now!(app_id, install_dir, args),
                }
            }
        }};
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    let mut last_copy_attempt = 0u64;
    loop {
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        let mut copy_admission: Option<CopyAdmission> = None;
        let private_scope = st.private_apps.selected_app().and_then(|app| st.private_app_scope(app));
        st.private_apps.reconcile(private_scope.as_ref());
        let conn = st.conn.clone();
        #[cfg(target_os = "linux")]
        let mut issued = 0;
        #[cfg(target_os = "linux")]
        let mut join_scope = None;
        let mut cloud_revision = 0;
        let mut chat_attempt = None;
        let mut transaction_review = None;
        let mut sleep_grant = None;
        let mut social_order = None;
        let mut community_stamp = None;
        let mut legacy_link = None;
        let mut voice_stamp = None;
        let mut voice_leave = None;
        let mut voice_join = None;
        // drop_connection / reconnected retire these sinks. Late HTTP or chat
        // replies cannot repopulate the next transport's private caches.
        let transport_events = st.profile_events.chat.clone();
        let chat_sink = &transport_events;
        let mut cloud_review = None;
        if home_thread_read.as_ref().is_some_and(|job| !job.current(&st)) {
            if let Some(job) = home_thread_read.take() {
                job.request.send(crate::HomeFriendThreadReply::Unknown);
            }
        }
        tokio::select! {
            receipt = next_home_thread_read(&mut home_thread_read) => {
                if let Some(job) = home_thread_read.take() {
                    let reply = if job.current(&st) {
                        crate::HomeFriendThreadReply::Receipt(receipt, job.access)
                    } else {
                        crate::HomeFriendThreadReply::Unknown
                    };
                    job.request.send(reply);
                }
            }
            result = st.peer_content_settings.next() => {
                let live = st.live_social() && st.account != "demo";
                st.peer_content_settings.complete(result, st.me, st.launch_epoch, st.generation, live);
            }
            result = st.private_apps.next() => {
                let scope = st.private_apps.selected_app().and_then(|app| st.private_app_scope(app));
                st.private_apps.complete(result, scope.as_ref());
            }
            result = st.notification_preferences.next() => {
                let scope = st.notification_preferences_scope();
                st.notification_preferences.complete(result, scope, &st.conn);
            }
            result = st.inbox.next() => st.inbox.finish(result, st.me, st.launch_epoch, sink),
            Some((ticket, permit, result)) = quota_rx.recv() => {
                if last_quota.as_ref().is_some_and(|latest| latest.same(&ticket))
                    && ticket.current(st.me, st.launch_epoch)
                {
                    let scope_current = st.properties_quota_scope_current(&ticket);
                    sink(properties_quota_readout_event(ticket, result, scope_current, &st.auto_cloud, &permit));
                }
            }
            Some(receipt) = region_probe_rx.recv() => {
                region_probes.finish(receipt, st.me, st.launch_epoch, sink);
            }
            result = st.cart.next() => st.cart.finish(result, sink),
            () = st.inventory_writes.next() => st.inventory_writes.ready(st.me, sink),
            result = st.review_scope.next() => st.review_scope.finish(result, sink),
            result = st.wishlist.next() => st.wishlist.finish(result, sink),
            p = events.recv() => match p {
                Some(p) => {
                    st.last_rx = std::time::Instant::now();
                    match st.handle(p, sink, &apps_tx) {
                        Ok(None) => {}
                        Ok(Some(Ended::Logout(reason))) => return Ok(reason),
                        Ok(Some(Ended::Dropped)) => lost!("Steam ended the session for now"),
                        Err(e) => tracing::warn!("bad message from Steam: {e}"),
                    }
                }
                None => lost!("the server closed the connection"),
            },
            cmd = cmds.recv() => match cmd.map(|item| {
                cloud_revision = item.cloud_revision;
                transaction_review = item.transaction_review;
                sleep_grant = item.sleep;
                chat_attempt = item.chat;
                social_order = item.social_order;
                community_stamp = item.community_order;
                legacy_link = item.legacy_link;
                voice_stamp = item.voice_order;
                voice_leave = item.voice_leave;
                voice_join = item.voice_join;
                cloud_review = item.cloud_review;
                #[cfg(target_os = "linux")]
                { issued = item.issued; join_scope = item.friend_join; }
                #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                let command = match item.command {
                    Command::LaunchSelected { ticket, args } => {
                        let command = Command::Launch { app_id: ticket.app_id(), install_dir: ticket.game.install_dir.clone(),
                            args: args.with_selected_copy(&ticket.game, ticket.volume.clone()) };
                        let fresh = ticket.attempt() > last_copy_attempt;
                        if fresh { last_copy_attempt = ticket.attempt(); }
                        copy_admission = Some(CopyAdmission { ticket, sink: sink.clone(), accepted: false, fresh, other_device_busy: false });
                        command
                    }
                    other => other,
                };
                #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
                let command = item.command;
                command
            }) {
                None => {
                    st.record_active_unconnected_play();
                    return Ok("Shutting down".into());
                }
                Some(_) if transaction_review.is_some() => {
                    if let Some(request) = transaction_review.take() {
                        st.cart.review(st.me, st.link, st.wallet_currency, request);
                    }
                }

                #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                Some(Command::ReorderDownloadsChecked(request)) => {
                    // Claim the terminal receipt once, even if someone cloned
                    // a Command. Same-account re-login also retires the witness.
                    if let Some(reply) = request.take_reply() {
                        let result = if issued <= download_login {
                            crate::DownloadReorderOutcome::Stale
                        } else {
                            st.apply_checked_download_reorder(&request, sink)
                        };
                        let _ = reply.send(result);
                    }
                }
                #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                Some(ref cmd) if download_action(cmd) && issued <= download_login => continue,
                // Always consume the envelope here, including on platforms without a
                // published authoritative worker id. Never fall through to manual control.
                Some(_) if sleep_grant.is_some() => {
                    if let Some(grant) = sleep_grant.take() { st.apply_sleep_transfer(&grant, sink); }
                }
                #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                Some(Command::PauseDownload { app_id } | Command::ResumeDownload { app_id })
                    if !controls_current_worker(issued, app_id, st.held.worker()) => continue,
                #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                Some(Command::WorkshopFavorite(request))
                    if issued <= st.workshop_since || st.link != Link::Online || st.me == 0 => {
                        request.reject();
                    }
                #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                Some(Command::WorkshopVote(request))
                    if issued <= st.workshop_since || st.link != Link::Online || st.me == 0 => {
                        request.reject();
                    }
                #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                Some(ref cmd) if workshop_change(cmd)
                    && (issued <= st.workshop_since || st.link != Link::Online || st.me == 0) => continue,
                // Untagged text links, attachments and invitations also belong
                // to the transport on which they were queued.
                Some(_) if social_order.is_some_and(|order| !chat_window.current(order, st.live_social())) => continue,
                Some(Command::GroupScoped(request)) if !community_stamp.is_some_and(|order|
                    current_community_request(order, community_floor, st.live_social(), Some(CommunityTarget::Viewer))) => {
                    request.control.revoke();
                }
                Some(Command::PostStatusScoped(request)) if !community_stamp.is_some_and(|order|
                    current_community_request(order, community_floor, st.live_social(), Some(CommunityTarget::Viewer))) => {
                    request.control.revoke();
                }
                Some(ref cmd) if community_target(cmd).is_some() && community_stamp.is_some_and(|order|
                    !current_community_request(order, community_floor, st.live_social(), community_target(cmd))) => continue,
                // A success may already have crossed the login boundary
                // when the picker sends Cancel or another explicit selection.
                Some(c @ (Command::LogOut | Command::CancelLogin | Command::LoginQr | Command::LoginSaved { .. }
                    | Command::LoginPassword { .. } | Command::StartOffline { .. })) => {
                    finish_scoped_reconnect(&mut scoped_reconnect, st.me, st.launch_epoch, st.generation, crate::GoOnlineResult::Replaced);
                    status_posts.retire();
                    group_requests.retire();
                    st.voice.retire();
                    st.active_groups.retire();
                    if !matches!(c, Command::LogOut | Command::CancelLogin) {
                        *next_login = Some(c);
                    }
                    st.join_epoch.on_account_switch(0);
                    st.record_active_unconnected_play();
                    st.refresh_token.clear();
                    offline::clear_ephemeral(st.me);
                    let _ = conn.send(emsg::CLIENT_LOG_OFF, &CMsgClientLogOff {});
                    return Ok("Logged out".into());
                }
                Some(Command::GoOnlineScoped(request)) => {
                    let ticket = request.ticket;
                    // A cloned replay must not consume the original live sender
                    // and report rejection while that very operation is running.
                    if scoped_reconnect.as_ref().is_some_and(|p| p.request.same_reply(&request)) {
                        continue;
                    }
                    let result = admit_go_online(ticket, st.me, st.launch_epoch, st.link,
                        scoped_reconnect.is_some() || reconnecting.is_some() || retry_at.is_some(),
                        last_scoped_online_operation, offline_needs_sign_in || account.refresh_token.is_empty());
                    // Even a rejected operation is consumed, but never let an
                    // unrelated identity/transport advance this login's floor.
                    if ticket.owner == st.me && ticket.transport == st.launch_epoch {
                        last_scoped_online_operation = last_scoped_online_operation.max(ticket.operation);
                    }
                    match result {
                        Ok(()) => {
                            scoped_reconnect = Some(ScopedReconnect { request, generation: st.generation });
                            st.legacy_link_floor = legacy_link_order();
                            st.from_offline = true;
                            retry_at = Some(reconnect_backoff.manual_retry_at(tokio::time::Instant::now()));
                        }
                        Err(result) => request.finish(result),
                    }
                }
                Some(Command::GoOnline) => {
                    if cfg!(all(target_os = "linux", target_arch = "aarch64"))
                        && !admits_legacy_link(legacy_link, st.me, st.launch_epoch, st.link, st.legacy_link_floor) {
                        continue;
                    }
                    if st.link != Link::Online && reconnecting.is_none() && scoped_reconnect.is_none() {
                        // Do not send an empty or already denied token; keep the local library.
                        if offline_needs_sign_in || account.refresh_token.is_empty() {
                            sink(Event::Error("No saved sign-in is available. Sign out and sign in again to go online.".into()));
                            continue;
                        }
                        st.legacy_link_floor = legacy_link_order();
                        st.from_offline = st.link == Link::Offline;
                        retry_at = Some(reconnect_backoff.manual_retry_at(tokio::time::Instant::now()));
                    }
                }
                Some(Command::GoOffline) => {
                    if cfg!(all(target_os = "linux", target_arch = "aarch64"))
                        && !admits_legacy_link(legacy_link, st.me, st.launch_epoch, st.link, st.legacy_link_floor) {
                        continue;
                    }
                    st.legacy_link_floor = legacy_link_order();
                    finish_scoped_reconnect(&mut scoped_reconnect, st.me, st.launch_epoch, st.generation, crate::GoOnlineResult::Replaced);
                    status_posts.retire();
                    group_requests.retire();
                    st.voice.retire();
                    st.active_groups.retire();
                    reconnecting = None;
                    st.from_offline = false;
                    retry_at = None;
                    clock_step_pending = false;
                    reconnect_backoff.on_offline();
                    if st.link == Link::Online {
                        let _ = conn.send(emsg::CLIENT_LOG_OFF, &CMsgClientLogOff {});
                        chat_window.disconnect(chat_sink);
                        chat_window = crate::chat_delivery::Window::new();
                        #[cfg(target_os = "linux")]
                        { join_login = 0; }
                        let (tx, rx) = st.drop_connection(sink, Link::Offline);
                        events = rx;
                        quiet_tx = Some(tx);
                    } else {
                        st.handoffs.invalidate();
                        st.join_epoch.invalidate();
                        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                        st.steam_exit.invalidate();
                        st.set_link(Link::Offline, sink);
                    }
                }
                #[cfg(target_os = "linux")]
                Some(ref cmd) if join_scope.is_some_and(|scope|
                    !friend_join::allow_launch(&st, cmd, scope, join_login, issued, sink)) => continue,
                Some(ref cmd) if st.inventory_writes.rejects(cmd, st.link, st.wallet_currency) => continue,
                Some(Command::CheckAppBeta(request)) => {
                    let apps = &st.apps;
                    let current_catalog = st.apps_fresh;
                    st.beta_access.submit(request, st.me, st.launch_epoch, &st.conn, st.link == Link::Online,
                        |app_id| current_catalog && apps.contains_key(&app_id));
                }
                Some(cmd @ (Command::Voice(_) | Command::VoiceScoped(..) | Command::VoiceSessionScoped(..) | Command::VoiceRoomJoinScoped(_))) => {
                    let live = st.live_social();
                    // Current friendship is an additional preflight, never a
                    // replacement for V3's current session/call/incoming check.
                    let friend = match &cmd {
                        Command::VoiceSessionScoped(_, VoiceOp::CallFriend(friend)) => Some(*friend),
                        Command::VoiceSessionScoped(scope, VoiceOp::Accept(ticket) | VoiceOp::Decline(ticket)) => {
                            if !st.voice.current_invite(*scope, *ticket) { continue; }
                            Some(ticket.peer)
                        }
                        _ => None,
                    };
                    if let Some(friend) = friend {
                        if live && voice_fresh(voice_stamp, st.voice.floor, st.me)
                            && (!st.voice.friends_ready || friend == 0 || friend == st.me || st.friends.get(&friend) != Some(&Relationship::Friend)) {
                            voice_rejected(sink, "Voice is available only with current friends.");
                            continue;
                        }
                    }
                    st.voice.dispatch(cmd, voice_stamp, st.me, live, sink, voice_leave, voice_join);
                }
                Some(Command::SetPersonaState(s)) => {
                    st.persona_state = s;
                    let _ = set_persona(&conn, s);
                }
                Some(Command::JoinRunningGame { app_id, friend, connect }) => {
                    let Some(token) = st.join_epoch.issue_token(friend, app_id, connect) else {
                        continue;
                    };
                    if !friend_join::allow_direct_join_running(&st, &token) {
                        continue;
                    }
                    let lobby = lobby_of(&token.connect);
                    st.ipc.push(token.app_id, crate::ipc::protocol::GameEvent::JoinRequested { lobby, friend: token.friend, connect: token.connect });
                }
                Some(Command::TextInputReply { key, floating, submitted, text }) => {
                    let result = crate::ingame::TextInputResult {
                        app_id: key.app_id,
                        floating,
                        submitted,
                        text,
                    };
                    st.ipc.complete_text(&key, floating, result.into_ipc_event(key.request_id));
                }
                Some(Command::OverlayActivated { app_id, active, user_initiated }) => {
                    st.ipc.push(
                        app_id,
                        crate::ipc::protocol::GameEvent::GameOverlayActivated {
                            active,
                            user_initiated,
                            app_id,
                        },
                    );
                }
                Some(Command::AttachGame { app_id, install_dir }) => {
                    st.launched_dirs.insert(app_id, install_dir);
                    let token = st.ipc.register(app_id);
                    sink(Event::GameAttached { app_id, env: st.ipc.env_value(&token) });
                }
                Some(Command::CloudSync { .. } | Command::CloudDelete { .. }
                    | Command::Launch { .. } | Command::LaunchWithoutCloud { .. })
                    if !st.auto_cloud.belongs(cloud_revision) => continue,
                Some(Command::CloudSync { app_id, .. } | Command::CloudDelete { app_id, .. }) if store::qa_transfers_active() => {
                    st.cancel_cloud(app_id, None, sink);
                }
                Some(Command::CloudSync { .. } | Command::CloudDelete { .. }) if st.link != Link::Online => {
                    sink(Event::StoreError("Steam is offline".into()));
                }
                // A quarantined physical copy cannot be retried by Detail Play,
                // local-only Play or Cloud continuation even after a new login.
                #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                Some(Command::Launch { install_dir, .. } | Command::LaunchWithoutCloud { install_dir, .. }
                    | Command::CloudSync { install_dir, then_launch: Some(_), .. })
                    if prefix_cleanup_blocks_copy(&install_dir) =>
                {
                    sink(Event::StoreError(prefix_cleanup_block_reason().into()));
                }
                // A cancelled child keeps its reservation until a verified exit.
                #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                Some(Command::Launch { app_id, .. } | Command::LaunchWithoutCloud { app_id, .. }
                    | Command::CloudSync { app_id, then_launch: Some(_), .. })
                    if st.pending_play.contains(&app_id) || st.shaders_busy(app_id) || preparations.busy(app_id) => {
                        if preparations.turn(app_id).is_none() {
                            sink(Event::StoreError("This launch is still finishing. Try again when it closes.".into()));
                        }
                    }
                // A second Play during Proton setup must not start another
                // sync or fall through to the game in the same prefix.
                Some(Command::Launch { app_id, .. } | Command::LaunchWithoutCloud { app_id, .. })
                    if st.prefix_setups.running(app_id) => {}
                #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                Some(Command::Launch { app_id, .. } | Command::LaunchWithoutCloud { app_id, .. })
                    if crate::installscript::odin_install::running(app_id) => {}
                // Like Steam: no playing while the game's files are changing.
                Some(Command::Launch { app_id, .. } | Command::LaunchWithoutCloud { app_id, .. })
                    if st.verifying.contains_key(&app_id)
                        || st.active.as_ref().is_some_and(|(a, _)| *a == app_id)
                        || storage_busy(storage, app_id) =>
                {
                    sink(Event::StoreError("This game is being updated, verified, or moved. You can play when that finishes.".into()));
                }
                Some(Command::VerifyGame {
                    game, steam_root,
                    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                    selection,
                    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                    qa_request,
                }) => {
                    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
                    let qa_request = None;
                    let app_id = game.app_id;
                    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                    if st.verifying.contains_key(&app_id) {
                        continue;
                    }
                    if st.running.contains_key(&app_id) {
                        emit_verify_finished(sink, app_id, Err("Close the game before verifying its files.".into()), qa_request);
                    } else if st.verifying.contains_key(&app_id)
                        || (!cfg!(all(target_os = "linux", target_arch = "aarch64"))
                            && st.active.as_ref().is_some_and(|(a, _)| *a == app_id))
                        || storage_busy(storage, app_id)
                    {
                        emit_verify_finished(sink, app_id, Err("This game is already being updated, verified, or moved.".into()), qa_request);
                    } else {
                        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                        let files = {
                            if st.queued_copy_conflicts(app_id, &game.install_dir) {
                                emit_verify_finished(sink, app_id, Err(cloud_policy::COPY_BUSY.into()), qa_request);
                                continue;
                            }
                            let Some(files) = st.claim_copy(app_id, &game.install_dir) else {
                                emit_verify_finished(sink, app_id, Err(cloud_policy::COPY_BUSY.into()), qa_request);
                                continue;
                            };
                            st.verify_copies.insert(app_id, files.clone());
                            files
                        };
                        let progress = std::sync::Arc::new(local::manage::Progress::default());
                        st.verifying.insert(app_id, progress.clone());
                        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                        st.legacy_verify_issued.insert(app_id, issued);
                        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                        {
                            qa_verify::accepted(app_id, qa_request, qa_login.as_ref());
                            odin_verify::start(game, steam_root, selection, progress, files, sink.clone(), qa_request, vf_tx.clone());
                        }
                        #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
                        {
                            // The check runs on a blocking thread; this task shows its
                            // progress on the Downloads page twice a second and then
                            // reports the result, so no progress arrives after it.
                            let (p2, sink2, tx) = (progress.clone(), sink.clone(), vf_tx.clone());
                            let result = std::sync::Arc::new(std::sync::Mutex::new(None));
                            let result2 = result.clone();
                            tokio::spawn(async move {
                                loop {
                                    if let Some(report) = result2.lock().unwrap().take() {
                                        let _ = tx.send((app_id, p2.clone(), report, None));
                                        break;
                                    }
                                    sink2(Event::Download(model::DownloadStatus {
                                        app_id,
                                        phase: model::DownloadPhase::Verifying,
                                        disk_done: p2.done_bytes.load(std::sync::atomic::Ordering::Relaxed),
                                        disk_total: p2.total_bytes.load(std::sync::atomic::Ordering::Relaxed),
                                        ..Default::default()
                                    }));
                                    tokio::time::sleep(Duration::from_millis(500)).await;
                                }
                            });
                            tokio::task::spawn_blocking(move || {
                                let report = local::manage::verify(&steam_root, &game, &progress);
                                *result.lock().unwrap() = Some(report);
                            });
                        }
                    }
                }
                #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
                Some(Command::VerifyGameScoped { request }) => {
                    // This new scoped route is specifically the native
                    // verified-volume/CopyUse backend. Keep old compatibility
                    // VerifyGame on other platforms, never claim a new exact
                    // copy receipt without that platform identity.
                    reject_integrity_verify(sink, request, "Independent verified-copy integrity checking is unavailable on this platform.");
                }
                #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                Some(Command::VerifyGameScoped { request }) => {
                    let app_id = request.app_id();
                    if !request.matches_context(st.me, st.launch_epoch) {
                        reject_integrity_verify(sink, request, "The originating verification login has ended.");
                        continue;
                    }
                    if request.attempt() == 0 || st.integrity_verify_seen.get(&app_id).is_some_and(|seen| request.attempt() <= *seen) {
                        // A duplicate activation cannot terminate an existing
                        // same-request worker or reacquire its selected copy.
                        continue;
                    }
                    st.integrity_verify_seen.insert(app_id, request.attempt());
                    if st.running.contains_key(&app_id) || st.playing == Some(app_id)
                        || st.pending_play.contains(&app_id) || st.prefix_setups.running(app_id)
                    {
                        reject_integrity_verify(sink, request, "Close the game before verifying its files.");
                        continue;
                    }
                    if st.verifying.contains_key(&app_id) || st.shaders_busy(app_id)
                        || st.active.as_ref().is_some_and(|(a, _)| *a == app_id)
                        || storage_busy(storage, app_id)
                    {
                        reject_integrity_verify(sink, request, "This game is already being updated, verified, or moved.");
                        continue;
                    }
                    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                    let (files, volume) = {
                        let Some(volume) = request.volume.clone().filter(|id| id.root() == request.game.library.as_path()) else {
                            reject_integrity_verify(sink, request, "The selected storage identity is unavailable.");
                            continue;
                        };
                        if st.queued_copy_conflicts(app_id, &request.game.install_dir)
                            || st.cloud_target_busy(app_id, &request.game.install_dir)
                        {
                            reject_integrity_verify(sink, request, cloud_policy::COPY_BUSY);
                            continue;
                        }
                        let Some(files) = st.claim_copy(app_id, &request.game.install_dir) else {
                            reject_integrity_verify(sink, request, cloud_policy::COPY_BUSY);
                            continue;
                        };
                        (files, volume)
                    };
                    let progress = std::sync::Arc::new(local::manage::Progress::default());
                    let Some(mut work) = IntegrityVerifyWork::new(request.clone(), progress.clone()) else {
                        reject_integrity_verify(sink, request, "Verification worker identity is exhausted.");
                        continue;
                    };
                    let accepted = work.snapshot(crate::IntegrityVerifyPhase::Running);
                    st.verifying.insert(app_id, progress.clone());
                    st.integrity_verifies.insert(app_id, work);
                    sink(Event::IntegrityVerify(crate::IntegrityVerifyEvent::Accepted(accepted)));
                    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                    {
                        st.verify_copies.insert(app_id, files.clone());
                        // Same strict inode/ACF/volume and copy reservation as
                        // the legacy worker. Its Download-shaped progress is
                        // not published; the scoped actor samples actual atomics.
                        let silent: Sink = std::sync::Arc::new(|_| {});
                        odin_verify::start(request.game, request.steam_root, Ok(volume), progress,
                            files, silent, None, vf_tx.clone());
                    }
                }
                Some(Command::CancelVerifyScoped { ticket }) => {
                    if ticket.matches_context(st.me, st.launch_epoch)
                        && let Some(work) = st.integrity_verifies.get_mut(&ticket.app_id())
                        && work.ticket == ticket
                    {
                        work.cancel();
                        if let Some(snapshot) = work.progress_event() {
                            sink(Event::IntegrityVerify(crate::IntegrityVerifyEvent::Progress(snapshot)));
                        }
                    }
                }
                Some(Command::CancelVerify { app_id }) => {
                    // Compatibility with the legacy Downloads row only.
                    // A naked AppID must never cancel an independent worker.
                    if st.integrity_verifies.contains_key(&app_id) { continue; }
                    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                    if st.legacy_verify_issued.get(&app_id).is_none_or(|start| issued <= *start) { continue; }
                    if let Some(p) = st.verifying.get(&app_id) {
                        p.cancel.store(true, std::sync::atomic::Ordering::Release);
                    }
                }
                Some(Command::Launch { app_id, install_dir, args }) => {
                    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                    if let Some(grant) = copy_admission.as_mut() {
                        let ticket = &grant.ticket;
                        match selected_copy_admission(grant.fresh, ticket.expired(),
                            ticket.matches_context(st.me, st.launch_epoch), st.link == Link::Online,
                            || ticket.current_copy() && args.check_selected_copy(app_id, &install_dir).is_ok()
                                && !ticket.expired(),
                            || st.other_device_blocks_play()) {
                            SelectedCopyDecision::Rejected => continue,
                            SelectedCopyDecision::OtherDeviceBusy => {
                                // Preserve this exact original ticket on Drop.
                                // Do not allocate a turn, emit Accepted/Begun,
                                // take over a device or schedule a retry.
                                grant.other_device_busy = true;
                                continue;
                            }
                            SelectedCopyDecision::Admit => {}
                        }
                    }
                    st.cloud_turn += 1;
                    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                    if let Some(grant) = copy_admission.as_mut() {
                        grant.accepted = true;
                        sink(Event::LaunchCopyReceipt(crate::LaunchCopyReceipt { ticket: grant.ticket.clone(),
                            status: crate::LaunchCopyStatus::Accepted(st.launch_scope(app_id, crate::LaunchPhase::Prepare)) }));
                    }
                    st.launch_receipt(app_id, crate::LaunchPhase::Prepare, crate::LaunchOutcome::Begun, sink);
                    if st.other_device_blocks_play() {
                        st.launch_failed(app_id, crate::LaunchPhase::Prepare, OTHER_DEVICE_PLAYING_REASON.into(), sink);
                        continue;
                    }
                    if let Some(reason) = st.family_play_block(app_id) {
                        st.launch_failed(app_id, crate::LaunchPhase::Prepare, reason.into(), sink);
                        continue;
                    }
                    let args = if st.auto_cloud.enabled(app_id) { args } else { args.without_automatic_cloud() };
                    if let Err(e) = launch::safe_connect_args(&args.connect) {
                        st.launch_failed(app_id, crate::LaunchPhase::Prepare, e, sink);
                    } else {
                        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                        {
                            crate::installscript::odin_install::new_play(app_id);
                            if crate::installscript::odin_install::check(app_id).is_ok() {
                                cloud_policy::release_install_drain(app_id);
                            }
                        }
                        // Like Steam: subscribed Workshop items are downloaded
                        // (or updated) before the game starts, then cloud saves.
                        let sync = if let Some(app) = st.apps.get(&app_id) {
                            let mode = match st.game_launch_mode(app, &install_dir, &args) {
                                Ok(mode) => mode,
                                Err(e) => {
                                    st.launch_failed(app_id, crate::LaunchPhase::Prepare, e, sink);
                                    continue;
                                }
                            };
                            if !st.running.contains_key(&app_id) && launch::needs_anti_cheat_warning(app, &install_dir, &mode) {
                                sink(Event::AntiCheatWarning { app_id, install_dir, args, skip_cloud: false });
                                continue;
                            }
                            mode.uses_aurora_sync()
                        } else {
                            false
                        };
                        if !st.running.contains_key(&app_id) {
                            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                            preparations.begin(app_id, st.cloud_turn, issued);
                            sink(Event::GameLaunching { app_id });
                        }
                        let library = crate::workshop::library_of(&install_dir).filter(|_| {
                            launch_workshop_enabled(sync, st.link, st.running.contains_key(&app_id),
                                store::qa_transfers_active())
                        });
                        match library {
                            Some(library) => {
                                let (conn, sink, tx, turn, me, cell, opts) = (
                                    st.conn.clone(),
                                    st.workshop_events.events.clone(),
                                    ws_tx.clone(),
                                    st.cloud_turn,
                                    st.me,
                                    st.download_cell.unwrap_or(st.cell_id),
                                    st.workshop_options(),
                                );
                                #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                                preparations.wait_for_files(app_id, turn);
                                #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                                let queued = preparations.queued(app_id);
                                let reply = StepReply::new(tx, (turn, app_id, install_dir, args, sink.clone(), None));
                                tokio::spawn(async move {
                                    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                                    if let Err(error) = reply.check(&queued) {
                                        reply.finish(Some(error));
                                        return;
                                    }
                                    let result = crate::workshop::sync(&conn, me, app_id, &library, cell, Vec::new(), opts).await;
                                    if !matches!(&result, Ok(r) if r.downloaded.is_empty() && r.failed.is_empty()) {
                                        sink(Event::WorkshopSync { app_id, result });
                                    }
                                    reply.finish(None);
                                });
                            }
                            None => launch_cloud!(app_id, install_dir, args),
                        }
                    }
                }
                Some(Command::SyncWorkshop { app_id }) => st.sync_workshop(app_id, Vec::new(), &st.workshop_events.events),
                Some(Command::InspectInputConfig { key, install_dir }) => {
                    if st.link != Link::Online || key.account != model::account_id(st.me)
                        || st.me == 0 || st.launch_epoch == 0 || key.request_id == 0 {
                        continue;
                    }
                    let root = st
                        .steam_root
                        .clone()
                        .or_else(|| launch::reg_string("Software\\Valve\\Steam", "SteamPath").map(|p| std::path::PathBuf::from(p.replace('/', "\\"))))
                        .unwrap_or_default();
                    let (owner, login_epoch, generation) = (st.me, st.launch_epoch, st.generation);
                    st.inspection_epoch.activate(owner, login_epoch, generation);
                    let Some(ticket) = crate::input_config::begin_inspect(owner, login_epoch, key.request_id,
                        key.app_id, &root, &install_dir) else { continue; };
                    let (conn, sink, live) = (st.conn.clone(), sink.clone(), st.inspection_epoch.live.clone());
                    tokio::spawn(async move {
                        let report = crate::input_config::inspect_scoped(&conn, ticket.clone()).await;
                        // Bind publication to the originating connection and
                        // login, not whatever account is current after await.
                        let scope = live.lock().unwrap_or_else(|e| e.into_inner());
                        if *scope == Some((owner, login_epoch, generation))
                            && crate::input_config::inspection_is_current(&ticket) {
                            sink(Event::InputConfigInspected { key, report });
                        }
                    });
                }
                Some(Command::InspectCurrentControllerConfig { lookup }) => {
                    use crate::CurrentReadError as E;
                    let Some(reply) = lookup.take_reply() else { continue; };
                    if reply.is_closed() { continue; }
                    let scope = (st.me, st.launch_epoch, st.generation);
                    let denied = if !lookup.intent_live() || !lookup.admits(scope.0, scope.1) { Some(E::Revoked) }
                        else if st.link != Link::Online || st.conn.is_closed() || !st.conn.is_logged_on() { Some(E::Offline) }
                        else if st.account == "demo" || st.conn.steam_id() != scope.0 { Some(E::WrongOwner) } else { None };
                    if let Some(e) = denied { reply.finish(Err(e)); continue; }
                    st.inspection_epoch.activate(scope.0, scope.1, scope.2);
                    let Some(guard) = st.inspection_epoch.claim_current_controller(scope, lookup.order()) else {
                        reply.finish(Err(E::Revoked)); continue;
                    };
                    let conn = st.conn.clone();
                    let (read_guard, original) = (guard.clone(), conn.clone());
                    if !lookup.bind_transport(move || read_guard.read(|live| live) && !original.is_closed()
                        && original.is_logged_on() && original.steam_id() == scope.0) {
                        reply.finish(Err(E::Revoked)); continue;
                    }
                    tokio::spawn(async move {
                        let authority = lookup.clone();
                        let current = || !reply.is_closed() && authority.live();
                        let result = crate::input_config::community::read_current_controller(&conn, lookup, current).await;
                        guard.read(|live| {
                            // Do not re-enter the scope lock through authority.live().
                            let current = live && authority.intent_live() && !conn.is_closed()
                                && conn.is_logged_on() && conn.steam_id() == scope.0;
                            reply.finish(if current { result } else { Err(E::Revoked) });
                        });
                    });
                }
                Some(Command::QueryControllerLayouts { key, cursor }) => {
                    if key.account != model::account_id(st.me) {
                        continue;
                    }
                    let (conn, sink) = (st.conn.clone(), sink.clone());
                    let online = st.link == Link::Online;
                    tokio::spawn(async move {
                        let result = if online {
                            crate::input_config::community::query(&conn, key.app_id, cursor).await
                        } else { Err("Steam is offline".into()) };
                        sink(Event::ControllerLayouts { key, result });
                    });
                }
                Some(Command::DownloadControllerLayout { ticket }) => {
                    let key = ticket.key();
                    if key.account != model::account_id(st.me) { continue; }
                    if st.link != Link::Online {
                        sink(Event::ControllerLayoutDownloaded { key, result: Err("Steam is offline".into()) });
                        continue;
                    }
                    let scope = (st.me, st.launch_epoch, st.generation);
                    st.inspection_epoch.activate(scope.0, scope.1, scope.2);
                    let lease = match ticket.reserve(scope) {
                        Ok(lease) => lease,
                        Err(err) => {
                            sink(Event::ControllerLayoutDownloaded { key, result: Err(err) });
                            continue;
                        }
                    };
                    let (conn, sink, live) = (st.conn.clone(), sink.clone(), st.inspection_epoch.live.clone());
                    tokio::spawn(async move {
                        let result = crate::input_config::community::download(&conn, ticket, lease).await;
                        let current = live.lock().unwrap_or_else(|e| e.into_inner());
                        if *current == Some(scope) {
                            sink(Event::ControllerLayoutDownloaded { key, result });
                        }
                    });
                }
                #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                Some(Command::ResolveSteamExit { app_id, request_id, allow }) => {
                    let (status, owner) = st.steam_exit.answer_with_status(app_id, request_id, st.cloud_turn, st.generation, allow);
                    if status == HandoffAnswerStatus::DuplicateOrExpired {
                        tracing::info!(
                            app_id,
                            request_id,
                            allow,
                            retired = st.steam_exit.is_retired(request_id),
                            "Launch request expired or already handled."
                        );
                        continue;
                    }
                    if !allow { continue; }
                    if let Some(owner) = owner
                        && st.running.is_empty() && st.pending_play.is_empty() && st.handoffs.is_empty()
                        && tokio::task::spawn_blocking(move || launch::request_reviewed_exit(app_id, owner)).await.unwrap_or(false)
                    {
                        continue;
                    }
                    sink(Event::StoreError("Steam exit not confirmed. Check Steam and exit manually.".into()));
                }
                Some(Command::ResolveSteamHandoff { app_id, request_id, allow }) => {
                    let (status, request) = st.handoffs.answer_with_status(app_id, request_id, allow);
                    if status == HandoffAnswerStatus::DuplicateOrExpired {
                        tracing::info!(
                            app_id,
                            request_id,
                            allow,
                            retired = st.handoffs.is_retired(request_id),
                            "Launch request expired or already handled."
                        );
                        continue;
                    }
                    let Some(request) = request else { continue };
                    if st.verifying.contains_key(&app_id)
                        || st.active.as_ref().is_some_and(|(id, _)| *id == app_id)
                        || st.shaders_busy(app_id)
                        || storage_busy(storage, app_id)
                    {
                        sink(Event::StoreError("This game is being updated, verified, or moved. You can play when that finishes.".into()));
                        continue;
                    }
                    st.cloud_turn += 1;
                    let _ = st.launch(app_id, &request.dir, &request.args, sink, &exit_tx, Some((&request.reason, request.by_preference))).await;
                    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                    if store::qa_play_active() && !st.running.contains_key(&app_id) { preparations.finish(app_id); }
                }
                Some(Command::LaunchWithoutCloud { app_id, install_dir, args }) => {
                    // Legacy local-only routes must not consume a held cloud
                    // review by AppID. A pending review needs its own exact ticket.
                    if st.cloud_review_origins.get(&app_id).is_some_and(|(_, scope, _, _)| scope.is_some()) {
                        sink(Event::StoreError("This held cloud review requires a new explicit review action.".into()));
                        continue;
                    }
                    st.cloud_turn += 1;
                    st.launch_receipt(app_id, crate::LaunchPhase::Prepare, crate::LaunchOutcome::Begun, sink);
                    if args.skip_cloud_upload && !st.auto_cloud.same_revision(cloud_revision) {
                        st.launch_failed(app_id, crate::LaunchPhase::Prepare, "Steam Cloud settings changed. Please press Play again.".into(), sink);
                        continue;
                    }
                    if !st.running.contains_key(&app_id) {
                        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                        preparations.begin(app_id, st.cloud_turn, issued);
                        sink(Event::GameLaunching { app_id });
                    }
                    launch_now!(app_id, install_dir, args);
                }
                Some(Command::CancelHeldCloudLaunch { scope }) => {
                    let current = scope.owner == st.me && scope.login_epoch == st.launch_epoch
                        && scope.turn == st.cloud_turn && scope.phase == crate::LaunchPhase::Cloud
                        && !st.running.contains_key(&scope.app_id);
                    let idle_holder = st.cloud_review_origins.get(&scope.app_id)
                        .is_some_and(|(_, origin, _, _)| *origin == Some(scope)) && st.cloud_reviews.contains_key(&scope.app_id);
                    let active = st.cloud_active.get(&scope.app_id).is_some_and(|(_, turn)| *turn == Some(scope.turn))
                        && !st.cloud_choices.contains_key(&scope.app_id); // Typed receipts have their own revocation path.
                    if current && (idle_holder || active) {
                        st.cloud_review_origins.remove(&scope.app_id);
                        st.cloud_reviews.remove(&scope.app_id);
                        st.cloud_retry_blocked.remove(&scope.app_id);
                        st.cloud_turn = st.cloud_turn.wrapping_add(1);
                        sink(Event::LaunchScoped { scope, outcome: crate::LaunchOutcome::Cancelled });
                    } else {
                        sink(Event::CloudHoldCancelRejected { scope, reason: "The held launch changed or can no longer be cancelled.".into() });
                    }
                }
                Some(Command::PlayWithoutCloudChoice { ticket, install_dir }) => {
                    let app_id = ticket.app_id();
                    let reply = |status| sink(Event::CloudChoiceReceipt { ticket: ticket.clone(), status });
                    let reject = |why: &str| reply(crate::CloudChoiceStatus::Rejected(why.into()));
                    let Some(scope) = ticket.origin() else { reject("No held launch to continue."); continue; };
                    let idle = |s: &Online| !s.cloud_files_busy(app_id)
                        && !s.verifying.contains_key(&app_id)
                        && !s.active.as_ref().is_some_and(|(id, _)| *id == app_id);
                    if store::qa_transfers_active() || !st.auto_cloud.belongs(cloud_revision)
                        || !st.auto_cloud.current(cloud_revision, app_id)
                        || !st.accepts_cloud_choice(&ticket, &install_dir, true)
                        || !idle(&st) || storage_busy(storage, app_id) {
                        reject("The held launch, account, policy or installed copy changed."); continue;
                    }
                    if let Some(reason) = st.family_play_block(app_id) { reject(reason); continue; }
                    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                    if crate::installscript::odin_install::running(app_id) {
                        reject("Installation is still changing."); continue;
                    }
                    let Ok(guard) = cloud_lock(st.me, app_id).try_lock_owned() else {
                        reject("Steam Cloud is already syncing this game."); continue;
                    };
                    if !st.accepts_cloud_choice(&ticket, &install_dir, true)
                        || !st.auto_cloud.current(cloud_revision, app_id) || !idle(&st)
                        || storage_busy(storage, app_id) {
                        reject("The held offer changed before approval."); continue;
                    }
                    let Some(args) = st.cloud_review_origins.get(&app_id).and_then(|(_, _, _, args)| args.clone())
                        .map(|a| a.without_automatic_cloud()) else {
                        reject("The original held launch is unavailable."); continue;
                    };
                    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                    if args.check_selected_copy(app_id, &install_dir).is_err() {
                        reject("Installed copy changed. Review the request again."); continue;
                    }
                    if launch::safe_connect_args(&args.connect).is_err()
                        || !st.apps.contains_key(&app_id)
                        || st.apps.get(&app_id).is_some_and(|a| !matches!(st.game_launch_mode(a, &install_dir, &args),
                            Ok(crate::LaunchMode::Aurora | crate::LaunchMode::NoSteam { .. }))) {
                        reject("The original launch options are unavailable."); continue;
                    }
                    // A family report can change during preparation; preserve
                    // the original holder and all choices on a fresh denial.
                    if let Some(reason) = st.family_play_block(app_id) { reject(reason); continue; }
                    // Pause existing local pending upload, never sync/choose a side.
                    // Reject before erasing the holder if that pause cannot be recorded.
                    if !ticket.accept() { continue; }
                    if !ticket.seal_without_io() {
                        // Signed C18 direct CAS; no sync worker is created on bypass.
                        ticket.finish();
                        reject("This held choice is no longer current."); continue;
                    }
                    if st.apps.get(&app_id).is_some_and(|a| a.cloud.is_some())
                        && offline::hold_cloud_pending(st.me, app_id).is_err() {
                        ticket.finish();
                        reject("Could not pause an earlier Steam Cloud upload."); continue;
                    }
                    // Exact holder consumed once only after all admission checks.
                    st.cloud_review_origins.remove(&app_id);
                    st.cloud_reviews.remove(&app_id);
                    reply(crate::CloudChoiceStatus::Accepted { scope: Some(scope) });
                    reply(crate::CloudChoiceStatus::Irrevocable);
                    // This acknowledges admission to continuation, NOT GameStarted.
                    st.cloud_turn = st.cloud_turn.wrapping_add(1);
                    st.launch_receipt(app_id, crate::LaunchPhase::Prepare, crate::LaunchOutcome::Begun, sink);
                    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                    preparations.begin(app_id, st.cloud_turn, issued);
                    sink(Event::GameLaunching { app_id });
                    reply(crate::CloudChoiceStatus::Completed { continued_launch: true });
                    ticket.finish();
                    launch_now!(app_id, install_dir, args, Some(guard));
                }
                Some(Command::ReviewCloudChoice { ticket, install_dir, keep_local, keep_cloud, then_launch }) => {
                    let app_id = ticket.app_id();
                    let reply = |status| sink(Event::CloudChoiceReceipt { ticket: ticket.clone(), status });
                    let rejected = |why: &str| reply(crate::CloudChoiceStatus::Rejected(why.into()));
                    // A duplicate of the already accepted exact ticket cannot poison its status.
                    if st.cloud_choices.get(&app_id).is_some_and(|(old, _)| old == &ticket) { continue; }
                    if store::qa_transfers_active() || !st.auto_cloud.belongs(cloud_revision) {
                        rejected("Save operation unavailable for the current connection or mode."); continue;
                    }
                    if !st.accepts_cloud_choice(&ticket, &install_dir, then_launch.is_some()) || st.cloud_target_busy(app_id, &install_dir) {
                        rejected("The save review, account or launch changed. Check again."); continue;
                    }
                    if then_launch.is_some() && let Some(reason) = st.family_play_block(app_id) {
                        rejected(reason); continue;
                    }
                    let Some(target) = st.cloud_target_any(app_id, &install_dir) else {
                        rejected("Installed copy changed. Check saves again."); continue;
                    };
                    let Ok(guard) = cloud_lock(st.me, app_id).try_lock_owned() else {
                        rejected("Steam Cloud is already syncing this game."); continue;
                    };
                    // Recheck under the same cloud lock which owns the eventual worker and save review.
                    if !st.accepts_cloud_choice(&ticket, &install_dir, then_launch.is_some()) || st.cloud_target_busy(app_id, &install_dir) {
                        rejected("The save review changed before it could be accepted."); continue;
                    }
                    // The worker holds the exact original launch args and installation.
                    // The confirmation may renew the generation, not substitute another executable/route.
                    let then_launch = match then_launch {
                        Some(submitted) => {
                            let Some(mut held) = st.cloud_review_origins.get(&app_id).and_then(|(_, _, _, args)| args.clone()) else {
                                rejected("The held launch is no longer available."); continue;
                            };
                            held.generation = submitted.generation;
                            Some(held)
                        }
                        None => None,
                    };
                    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                    if let Some(args) = &then_launch && args.check_selected_copy(app_id, &install_dir).is_err() {
                        rejected("Installed copy changed. Check saves again."); continue;
                    }
                    if then_launch.as_ref().is_some_and(|args| launch::safe_connect_args(&args.connect).is_err()) {
                        rejected("Launch options changed. Review the request again."); continue;
                    }
                    let permit = if then_launch.is_some() {
                        st.auto_cloud.preflight(app_id).filter(|_| st.auto_cloud.current(cloud_revision, app_id))
                    } else { st.auto_cloud.manual_at(cloud_revision) };
                    let Some(permit) = permit else { rejected("Steam Cloud policy changed. Review again."); continue; };
                    if then_launch.is_some() && let Some(reason) = st.family_play_block(app_id) {
                        rejected(reason); continue;
                    }
                    if !ticket.accept() { rejected("This review has already been submitted."); continue; }
                    let scope = if then_launch.is_some() {
                        st.cloud_turn = st.cloud_turn.wrapping_add(1);
                        let scope = st.launch_scope(app_id, crate::LaunchPhase::Cloud);
                        sink(Event::LaunchScoped { scope, outcome: crate::LaunchOutcome::Begun });
                        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                        preparations.begin(app_id, st.cloud_turn, issued);
                        sink(Event::GameLaunching { app_id });
                        Some(scope)
                    } else { None };
                    st.cloud_choices.insert(app_id, (ticket.clone(), scope));
                    reply(crate::CloudChoiceStatus::Accepted { scope });
                    let key = ticket.report_key();
                    st.start_cloud(target, permit, guard, CloudWork::Sync(crate::cloud::Mode::Sync, keep_local, keep_cloud, Some(key)), then_launch, sink);
                }
                Some(Command::CancelCloudChoice { ticket }) => {
                    let app_id = ticket.app_id();
                    let found = st.cloud_choices.get(&app_id).filter(|(current, _)|
                        current == &ticket && ticket.owner() == st.me && ticket.epoch() == st.launch_epoch);
                    let scope = found.and_then(|(_, scope)| *scope);
                    if found.is_some() && ticket.revoke() {
                        if let Some(scope) = scope {
                            if scope.turn == st.cloud_turn { st.cloud_turn = st.cloud_turn.wrapping_add(1); }
                            sink(Event::LaunchScoped { scope, outcome: crate::LaunchOutcome::Cancelled });
                        }
                        sink(Event::CloudChoiceReceipt { ticket, status: crate::CloudChoiceStatus::Cancelled });
                    } else {
                        sink(Event::CloudChoiceReceipt { ticket, status: crate::CloudChoiceStatus::CancelRejected(
                            "The operation has changed or its irreversible point has passed.".into()) });
                    }
                }
                Some(Command::SkipShaderCompile { app_id }) => {
                    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
                    if let Some(cancel) = st.shader_jobs.get(&app_id) {
                        cancel.store(true, std::sync::atomic::Ordering::Relaxed);
                    }
                    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                    let _ = app_id; // AppID alone is never Skip authority on Odin.
                }
                Some(Command::SkipShaderCompileScoped { ticket }) => {
                    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                    {
                        let id = ticket.scope.app_id;
                        if !st.current_preparation(&ticket) || !preparations.owns_files(id, ticket.scope.turn) { continue; }
                        if let Some(job) = st.odin_shader_jobs.get_mut(&id)
                            && job.ticket == ticket && job.files.matches(&job.dir) && job.cancel.request_skip()
                        {
                            job.skipping = true;
                            job.sequence = job.sequence.saturating_add(1);
                            preparation_receipt(sink, &job.ticket, &job.dir, job.sequence,
                                crate::LaunchPreparationStage::ShaderSkipRequested, false);
                        }
                    }
                    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
                    let _ = ticket;
                }
                Some(Command::ProbeRegions { owner, epoch, request_id }) => {
                    let ticket = RegionProbeTicket { owner, epoch, request_id };
                    if !region_probes.admit(ticket, st.me, st.launch_epoch) { continue; }
                    let (tx, root) = (region_probe_tx.clone(), st.steam_root.clone());
                    tokio::spawn(async move {
                        let regions = crate::regions::probe(root).await;
                        // If the session ended, its receiver is gone. Never send
                        // directly through a stale UI sink or synthesize success.
                        let _ = tx.send(ticket.receipt(regions));
                    });
                }
                Some(Command::DownloadRegion { cell_id, host }) => {
                    st.download_cell = cell_id;
                    st.download_host = host;
                }
                Some(Command::CloudSettings { steam_root, disabled }) => {
                    if st.auto_cloud.apply(cloud_revision, !store::qa_transfers_active(), disabled) {
                        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                        { st.steam_root_owner = None; }
                        st.steam_root = steam_root;
                        st.flush_cloud(sink);
                    }
                }
                Some(Command::CloudPreferences { account, steam_root, enabled, disabled }) => {
                    if account == st.me && st.auto_cloud.apply(cloud_revision, enabled && !store::qa_transfers_active(), disabled) {
                        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                        { st.steam_root_owner = (account != 0 && steam_root.is_some()).then_some(account); }
                        st.steam_root = steam_root;
                        st.flush_cloud(sink);
                    }
                }
                Some(Command::ReadPropertiesQuota(ticket)) => {
                    if !ticket.current(st.me, st.launch_epoch)
                        || last_quota.as_ref().is_some_and(|old| old.same(&ticket)) { continue; }
                    last_quota = Some(ticket.clone());
                    let permit = st.properties_quota_authorized(&ticket, cloud_revision)
                        .then(|| st.auto_cloud.preflight(ticket.app)).flatten().filter(|p| p.valid());
                    let Some(permit) = permit else {
                        sink(Event::PropertiesQuotaResult { ticket, result: None });
                        continue;
                    };
                    let (conn, tx) = (st.conn.clone(), quota_tx.clone());
                    tokio::spawn(async move {
                        let result = if permit.valid() {
                            crate::cloud::properties_quota_rpc(&conn, &ticket).await
                        } else { None };
                        let _ = tx.send((ticket, permit, result));
                    });
                }
                Some(Command::CheckHeldCloudCopy { source, scope, review: old, request }) => {
                    let app_id = source.app_id();
                    let valid = request != 0 && st.held_refresh_current(&source, scope, &old)
                        && !store::qa_transfers_active() && st.auto_cloud.current(cloud_revision, app_id);
                    let target = valid.then(|| st.cloud_target_any(app_id, source.install_dir())).flatten();
                    let permit = st.auto_cloud.preflight(app_id).filter(|_| valid);
                    let Some((target, permit)) = target.zip(permit) else {
                        sink(Event::CloudSourceReadRejected { source, request, busy: false });
                        continue;
                    };
                    if st.cloud_active.contains_key(&app_id) || st.cloud_target_busy(app_id, source.install_dir())
                        || storage_busy(storage, app_id) {
                        sink(Event::CloudSourceReadRejected { source, request, busy: true });
                        continue;
                    }
                    let Ok(guard) = cloud_lock(st.me, app_id).try_lock_owned() else {
                        sink(Event::CloudSourceReadRejected { source, request, busy: true });
                        continue;
                    };
                    if !st.held_refresh_current(&source, scope, &old) || !permit.valid() {
                        sink(Event::CloudSourceReadRejected { source, request, busy: false });
                        continue;
                    }
                    // The original held args and review stay in the actor; the worker
                    // receives neither a side choice nor launch authority.
                    st.cloud_retry_blocked.insert(app_id, old.clone());
                    st.cloud_report_read = st.cloud_report_read.wrapping_add(1).max(1);
                    let read = st.cloud_report_read;
                    st.cloud_active.insert(app_id, (read, None));
                    let (conn, tx, generation) = (st.conn.clone(), st.cloud_tx.clone(), st.generation);
                    tokio::spawn(async move {
                        let mut review = crate::cloud::Review::new(&target, None, None);
                        let valid = || permit.valid() && source.still_current();
                        let (report, limit) = if valid() {
                            let claim = offline::pending_claim(target.steam_id, app_id, &target.install_dir);
                            crate::cloud::sync_reviewed_with_quota(&conn, &target, crate::cloud::Mode::Check,
                                &[], &[], &valid, &mut review, &claim, false).await
                        } else {
                            (model::CloudReport { app_id, ..Default::default() }, None)
                        };
                        let _ = tx.send(CloudUpdate::HeldChecked {
                            generation, read, scope, old, source, request, permit, guard, report, review, limit,
                        });
                    });
                }
                Some(Command::CheckCloudCopy { source, request }) => {
                    let app_id = source.app_id();
                    // An ordinary manual-copy read must never retire a current held offer.
                    // A superseded turn is no longer an offer and must not block manual reads.
                    if st.cloud_review_origins.get(&app_id).is_some_and(|(_, holder, _, _)|
                        *holder == Some(st.launch_scope(app_id, crate::LaunchPhase::Cloud))) {
                        sink(Event::CloudSourceReadRejected { source, request, busy: false });
                        continue;
                    }
                    let target = (request != 0 && st.link == Link::Online
                        && source.is_owner(st.me, st.launch_epoch) && source.still_current())
                        .then(|| st.cloud_target_any(app_id, source.install_dir())).flatten();
                    let Some((target, permit)) = target.zip(st.auto_cloud.manual_at(cloud_revision)) else {
                        sink(Event::CloudSourceReadRejected { source, request, busy: false });
                        continue;
                    };
                    if st.cloud_active.contains_key(&app_id) || st.cloud_target_busy(app_id, source.install_dir()) {
                        sink(Event::CloudSourceReadRejected { source, request, busy: true });
                        continue;
                    }
                    let Ok(guard) = cloud_lock(st.me, app_id).try_lock_owned() else {
                        sink(Event::CloudSourceReadRejected { source, request, busy: true });
                        continue;
                    };
                    st.start_cloud_read(target, permit, guard,
                        CloudWork::Sync(crate::cloud::Mode::Check, Vec::new(), Vec::new(), None),
                        None, Some((source, request)), sink);
                }
                Some(Command::CloudSync { app_id, install_dir, mode, keep_local, keep_cloud, then_launch }) => {
                    if then_launch.is_none() && st.cloud_review_origins.get(&app_id)
                        .is_some_and(|(_, holder, _, _)|
                            *holder == Some(st.launch_scope(app_id, crate::LaunchPhase::Cloud))) {
                        sink(Event::StoreError("This held cloud review requires a new explicit review action.".into()));
                        continue;
                    }
                    // The conflict dialog can stay open across a card swap.
                    // Recheck before touching the chosen copy's saves.
                    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                    if let Some(args) = &then_launch && let Err(e) = args.check_selected_copy(app_id, &install_dir) {
                        sink(Event::Error(e));
                        continue;
                    }
                    let permit = if then_launch.is_some() {
                        st.cloud_turn += 1;
                        st.launch_receipt(app_id, crate::LaunchPhase::Cloud, crate::LaunchOutcome::Begun, sink);
                        let Some(permit) = st.auto_cloud.preflight(app_id).filter(|_| st.auto_cloud.current(cloud_revision, app_id)) else {
                            sink(Event::Error("Steam Cloud settings changed. Please press Play again.".into()));
                            continue;
                        };
                        permit
                    } else if let Some(permit) = st.auto_cloud.manual_at(cloud_revision) {
                        permit
                    } else {
                        st.cancel_cloud(app_id, None, sink);
                        continue;
                    };
                    if let Some(Err(e)) = then_launch.as_ref().map(|a| launch::safe_connect_args(&a.connect)) {
                        sink(Event::Error(e));
                    } else if mode != crate::cloud::Mode::Check && st.cloud_target_busy(app_id, &install_dir) {
                        sink(Event::Error("Close the game before syncing Steam Cloud.".into()));
                    } else if let Some(target) = st.cloud_target_any(app_id, &install_dir) {
                        let Ok(guard) = cloud_lock(st.me, app_id).try_lock_owned() else {
                            sink(Event::Error("Steam Cloud is already syncing this game.".into()));
                            continue;
                        };
                        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                        if then_launch.is_some() && !st.running.contains_key(&app_id) {
                            preparations.begin(app_id, st.cloud_turn, issued);
                            sink(Event::GameLaunching { app_id });
                        }
                        st.start_cloud(target, permit, guard, CloudWork::Sync(mode, keep_local, keep_cloud, cloud_review), then_launch, sink);
                    } else if cloud_review.is_some() || !keep_local.is_empty() || !keep_cloud.is_empty() {
                        st.cloud_reviews.remove(&app_id);
                        sink(Event::Error("Could not recheck these saves. Check Steam Cloud again.".into()));
                    }
                }
                Some(Command::CloudDelete { app_id, install_dir, names }) => {
                    if st.cloud_target_busy(app_id, &install_dir) {
                        sink(Event::Error("Close the game before deleting Steam Cloud files.".into()));
                    } else if let Some(target) = st.cloud_target_any(app_id, &install_dir) {
                        let Ok(guard) = cloud_lock(st.me, app_id).try_lock_owned() else {
                            sink(Event::Error("Steam Cloud is already syncing this game.".into()));
                            continue;
                        };
                        let Some(permit) = st.auto_cloud.manual_at(cloud_revision) else {
                            st.cancel_cloud(app_id, None, sink);
                            continue;
                        };
                        st.start_cloud(target, permit, guard, CloudWork::Delete(names), None, sink);
                    }
                }
                #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                Some(Command::AbortPendingLaunch { scope, ticket }) => {
                    let app_id = ticket.app;
                    // Retain the process ticket and require its original turn.
                    // A late Back is not consent to terminate a replacement or Stop.
                    let Some(worker) = st.stop_flags.get(&app_id) else { continue };
                    if scope.turn == 0 || scope.login_epoch == 0
                        || !scope.same_turn(&st.launch_scope(app_id, crate::LaunchPhase::Spawn))
                        || !ticket.matches(app_id, st.me) || !ticket.run.ptr_eq(&std::sync::Arc::downgrade(worker))
                    {
                        continue;
                    }
                    if abort.as_ref().is_some_and(|a| a.current(app_id, st.me, st.cloud_turn, Some(worker))) {
                        continue;
                    }
                    if st.playing.is_some() || st.running.len() != 1 || !st.running.contains_key(&app_id)
                        || !st.pending_play.contains(&app_id) || st.stop_routes.contains_key(&app_id)
                        || !preparations.accepts_abort(app_id, st.cloud_turn, issued) {
                        sink(Event::LaunchAbortStatus { app_id, status: crate::LaunchAbortStatus::Unavailable });
                        continue;
                    }
                    let Some(intent) = odin_stop::PendingAbort::arm(&ticket, st.me, st.cloud_turn,
                        worker, std::time::Instant::now()) else { continue };
                    let tx = exit_tx.clone();
                    let until = intent.deadline();
                    tokio::spawn(async move {
                        tokio::time::sleep_until(until.into()).await;
                        let _ = tx.send((app_id, LaunchUpdate::AbortExpired(ticket.run)));
                    });
                    // Keep observing normally. Do not set the old cancellation
                    // bit, retire the launch, or claim any process has exited.
                    abort = Some(intent);
                    sink(Event::LaunchAbortStatus { app_id, status: crate::LaunchAbortStatus::Waiting });
                }
                #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                Some(Command::CancelLaunch { scope }) => {
                    let app_id = scope.app_id;
                    let current = st.launch_scope(app_id, crate::LaunchPhase::Spawn);
                    let running = st.playing == Some(app_id) || st.stop_routes.contains_key(&app_id);
                    let Some(turn) = st.handoffs.cancel_launch(&mut preparations, scope, current, running, issued)
                        else { continue };
                    // Revoke only this launch tail. Background installs and sync
                    // must settle normally. Skipping shaders alone still plays.
                    if let Some(job) = st.odin_shader_jobs.get(&app_id).filter(|job| job.ticket.scope.turn == turn) {
                        job.cancel.request_skip();
                    }
                    let pending = st.pending_play.contains(&app_id);
                    if pending && let Some(flag) = st.stop_flags.get(&app_id) {
                        // Observation only: never signal an unconfirmed child.
                        flag.store(true, std::sync::atomic::Ordering::Release);
                    }
                    // The preparation was consumed above. The exact terminal
                    // itself retires the actor/UI launch, including its window
                    // witness; an AppID-only or generic cancellation suffix
                    // could otherwise clear the next Play of the same title.
                    st.native_pending_launches.retire(app_id);
                    sink(Event::LaunchScoped { scope: current, outcome: crate::LaunchOutcome::Cancelled });
                    st.cloud_turn = st.cloud_turn.wrapping_add(1);
                }
                Some(Command::StopGame { app_id }) => {
                    // ARM64 managed routes require the reviewed exact instance.
                    // Keep the established non-Odin controls for other platforms.
                    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                    { let _ = app_id; continue; }
                    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
                    st.stop_legacy_game(app_id);
                }
                Some(Command::StopGameReviewed { ticket }) => {
                    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                    {
                        let app_id = ticket.app_id;
                        if !st.stop_reviews.claim(ticket, st.me, st.launch_epoch, issued, st.stop_flags.get(&app_id)) {
                            // A duplicate or retired ticket must not overwrite the existing receipt.
                            // Only the exact still-published ticket may be withdrawn on refusal.
                            if st.stop_reviews.ready == Some(ticket)
                                && ticket.matches(st.me, st.launch_epoch, app_id) {
                                st.stop_reviews.revoke(app_id);
                                sink(Event::StopReviewOutcome { ticket, status: crate::GameExitStatus::Rejected });
                                sink(Event::StopReviewRevoked { ticket });
                            }
                            continue;
                        }
                        let flag = st.stop_flags.get(&app_id).cloned();
                        let eligible = st.running.contains_key(&app_id) && flag.is_some()
                            && st.stop_routes.get(&app_id).is_some_and(|gate| gate.normal_exit_ready(app_id, st.playing));
                        let action = if eligible {
                            st.stop_routes.get_mut(&app_id).map(|gate| gate.request(app_id, st.playing, issued))
                        } else { None };
                        match (action, flag) {
                            (Some(odin_stop::Action::Run(job)), Some(flag)) => {
                                normal_stop_receipts.insert(app_id, (job.serial, ticket));
                                native_stop_intents.insert(app_id, std::sync::Arc::downgrade(&flag));
                                st.native_hdr = None;
                                sink(Event::StopReviewOutcome { ticket, status: crate::GameExitStatus::Closing });
                                send_verified_stop(app_id, job, flag, exit_tx.clone(), true);
                            }
                            // Never fall back to process-name/legacy termination from a native review.
                            _ => sink(Event::StopReviewOutcome { ticket, status: crate::GameExitStatus::Rejected }),
                        }
                        sink(Event::StopReviewRevoked { ticket });
                    }
                    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
                    let _ = ticket; // No reviewed Odin ticket is issued here.
                }
                Some(Command::ForgetAccount { account }) => forget_account_storage(&account),
                Some(Command::SendMessage { to, text }) => {
                    if let Some(output) = chat_window.sink(chat_attempt.take(), st.me, st.live_social(), chat_sink) {
                        st.send_message(to, text, &output);
                    }
                }
                Some(Command::SendChatAttachment { recipient, attachment }) => st.send_chat_attachment(recipient, attachment, chat_sink),
                Some(Command::LoadChatGroups) => crate::chat_groups::load_my_groups(st.conn.clone(), st.me, st.active_groups.clone(), chat_sink.clone()),
                Some(Command::OpenChatGroup { group_id }) => {
                    if let Some(order) = community_stamp { st.active_groups.history_left(Some(group_id), order); }
                    crate::chat_groups::load_group_state(st.conn.clone(), st.me, group_id, st.active_groups.clone(), chat_sink.clone());
                }
                Some(Command::LoadGroupHistory { group_id, chat_id, before }) => {
                    if let Some(order) = community_stamp
                        && current_community_request(order, community_floor, st.live_social(),
                            Some(CommunityTarget::Room(group_id, chat_id)))
                        && let Some(read) = st.active_groups.history_request(group_id, chat_id, order)
                        && let Some(page) = st.profile_events.scoped_group_history(
                            st.me, st.launch_epoch, group_id, chat_id, before, order, read.turn())
                    {
                        crate::chat_groups::load_history(st.conn.clone(), st.me, read, before, page);
                    }
                }
                Some(Command::SendGroupMessage { group_id, chat_id, text }) => {
                    if let Some(output) = chat_window.sink(chat_attempt.take(), st.me, st.live_social(), chat_sink) {
                        if st.may_deliver(crate::ChatRecipient::Group { group_id, chat_id }) {
                            crate::chat_groups::send_message(st.conn.clone(), st.me, group_id, chat_id, text, output);
                        } else {
                            output(Event::ChatTextUnconfirmed);
                        }
                    }
                }
                Some(Command::AckFriendMessage { friend, timestamp }) => {
                    if friend != 0 {
                        let ts = if timestamp > 0 {
                            timestamp
                        } else {
                            std::time::SystemTime::now()
                                .duration_since(std::time::UNIX_EPOCH)
                                .map_or(0, |d| d.as_secs() as u32)
                        };
                        let _ = st.conn.notify_service(
                            "FriendMessages.AckMessage#1",
                            &CFriendMessagesAckMessageNotification {
                                steamid_partner: Some(friend),
                                timestamp: Some(ts),
                            },
                        );
                        sink(Event::FriendMessagesAcked { friend, timestamp: ts });
                    }
                }
                Some(Command::AckGroupMessage { group_id, chat_id, timestamp }) => crate::chat_groups::ack_message(&st.conn, group_id, chat_id, timestamp),
                Some(Command::GroupScoped(request)) => group_requests.submit(request, st.conn.clone(), st.me,
                    st.launch_epoch, st.live_social(), st.active_groups.clone(), chat_sink.clone()),
                Some(Command::CreateChatGroup { name, invitees }) => crate::chat_groups::create_group(st.conn.clone(), st.me, st.active_groups.clone(), name, invitees, chat_sink.clone()),
                Some(Command::InviteToChatGroup { owner, group_id, chat_id, friend }) => {
                    if st.may_deliver(crate::ChatRecipient::Friend(friend))
                        && crate::chat_delivery::may_invite(st.me, owner, friend, st.friends.get(&friend).copied())
                        && group_id != 0 && chat_id != Some(0) {
                        crate::chat_groups::invite_friend(st.conn.clone(), group_id, chat_id, friend, chat_sink.clone());
                    }
                }
                Some(Command::JoinChatGroup { group_id, chat_id, invite_code }) => {
                    if community_stamp.is_some_and(|order| current_community_request(order, community_floor, st.live_social(), Some(CommunityTarget::Viewer))) {
                        crate::chat_groups::join_group(st.conn.clone(), st.me, st.active_groups.clone(), group_id, chat_id, invite_code, chat_sink.clone());
                    }
                }
                Some(Command::LeaveChatGroup { group_id }) => crate::chat_groups::leave_group(st.conn.clone(), st.active_groups.clone(), group_id, chat_sink.clone()),
                Some(Command::SaveChatGroup { group_id, name }) => crate::chat_groups::save_group(st.conn.clone(), st.me, st.active_groups.clone(), group_id, name, chat_sink.clone()),
                Some(Command::RenameChatGroup { group_id, name }) => crate::chat_groups::rename_group(st.conn.clone(), st.me, st.active_groups.clone(), group_id, name, chat_sink.clone()),
                Some(Command::SetChatGroupTagline { group_id, tagline }) => crate::chat_groups::set_tagline(st.conn.clone(), st.me, st.active_groups.clone(), group_id, tagline, chat_sink.clone()),
                Some(Command::CreateChatChannel { group_id, name, allow_voice }) => crate::chat_groups::create_channel(st.conn.clone(), st.me, st.active_groups.clone(), group_id, name, allow_voice, chat_sink.clone()),
                Some(Command::RenameChatChannel { group_id, chat_id, name }) => crate::chat_groups::rename_channel(st.conn.clone(), st.me, st.active_groups.clone(), group_id, chat_id, name, chat_sink.clone()),
                Some(Command::DeleteChatChannel { group_id, chat_id }) => crate::chat_groups::delete_channel(st.conn.clone(), st.me, st.active_groups.clone(), group_id, chat_id, chat_sink.clone()),
                Some(Command::CreateGroupInviteLink { group_id, chat_id, seconds_valid }) => crate::chat_groups::create_invite_link(st.conn.clone(), group_id, chat_id, seconds_valid, chat_sink.clone()),
                Some(Command::LoadGroupInviteLinks { group_id }) => crate::chat_groups::load_invite_links(st.conn.clone(), group_id, chat_sink.clone()),
                Some(Command::DeleteGroupInviteLink { group_id, code }) => crate::chat_groups::delete_invite_link(st.conn.clone(), group_id, code, chat_sink.clone()),
                Some(Command::ResolveGroupInvite { invite }) => {
                    if community_stamp.is_some_and(|order| current_community_request(order, community_floor, st.live_social(), Some(CommunityTarget::Viewer))) {
                        crate::chat_groups::resolve_invite(st.conn.clone(), st.me, invite, chat_sink.clone());
                    }
                }
                Some(Command::KickGroupMember { group_id, steam_id, expiration_secs }) => crate::chat_groups::kick_member(st.conn.clone(), group_id, steam_id, expiration_secs, chat_sink.clone()),
                Some(Command::BanGroupMember { group_id, steam_id, ban }) => crate::chat_groups::ban_member(st.conn.clone(), group_id, steam_id, ban, chat_sink.clone()),
                Some(Command::LoadGroupBanList { group_id }) => crate::chat_groups::load_ban_list(st.conn.clone(), group_id, chat_sink.clone()),
                Some(Command::UpdateGroupReaction { group_id, chat_id, timestamp, ordinal, reaction_type, reaction, add }) => {
                    crate::chat_groups::update_reaction(st.conn.clone(), st.me, group_id, chat_id, timestamp, ordinal, reaction_type, reaction, add, chat_sink.clone());
                }
                Some(Command::DeleteGroupMessages { group_id, chat_id, messages }) => crate::chat_groups::delete_messages(st.conn.clone(), group_id, chat_id, messages, chat_sink.clone()),
                Some(Command::SetGroupNotificationPrefs { group_id, unread_muted, desktop_level }) => {
                    crate::chat_groups::set_preferences(st.conn.clone(), st.me, st.active_groups.clone(), group_id, unread_muted, desktop_level, chat_sink.clone());
                }
                Some(Command::SearchGroupMembers { group_id, query }) => crate::chat_groups::search_members(st.conn.clone(), group_id, query, chat_sink.clone()),
                Some(Command::InviteToLobby { owner, app_id, lobby, friend }) => {
                    if !friend_join::allow_lobby_invite(&st, owner, app_id, lobby, friend) {
                        continue;
                    }
                    // Steam's own lobby invite: it lets them in (private and
                    // friends-only lobbies) and Steam writes the [lobbyinvite]
                    // chat message every client shows.
                    crate::ipc::lobby_invite(&st.conn, app_id, lobby, friend);
                }
                Some(Command::LoadHistory { friend }) => {
                    if let Some(order) = community_stamp { st.active_groups.history_left(None, order); }
                    st.load_history(friend, chat_sink);
                }
                Some(Command::LoadProfile { steam_id }) => st.load_profile(steam_id, chat_sink),
                Some(Command::AddFriend { steam_id }) => {
                    let _ = conn.send(emsg::CLIENT_ADD_FRIEND, &CMsgClientAddFriend { steamid_to_add: Some(steam_id), ..Default::default() });
                }
                Some(Command::RemoveFriend { steam_id }) => {
                    let _ = conn.send(emsg::CLIENT_REMOVE_FRIEND, &CMsgClientRemoveFriend { friendid: Some(steam_id) });
                }
                Some(Command::LoadInventory { steam_id, app_id, context_id, language }) => st.load_inventory(steam_id, app_id, context_id, language, sink),
                Some(Command::LoadInventoryApps { steam_id }) => st.load_inventory_apps(steam_id, sink),
                Some(Command::MarketPrice { app_id, hash_name, currency, country, full, retry_web }) => st.market_price(app_id, hash_name, currency, country, full, retry_web),
                Some(Command::SellItem { ticket: _, currency: _, app_id, context_id, asset_id, amount, receive }) => st.sell_item(app_id, context_id, asset_id, amount, receive, sink),
                Some(Command::LoadMyListings) => st.my_listings(sink),
                Some(Command::LoadMarketHistory) => st.market_history(sink),
                Some(Command::LoadProfileEdit { language }) => {
                    let conn = st.conn.clone();
                    // Capture the real request authority, not the epoch
                    // observed later when a consumer receives the result.
                    let (owner, epoch) = (st.me, st.launch_epoch);
                    let scoped = st.link == Link::Online && owner != 0 && epoch != 0
                        && st.account != "demo" && conn.is_logged_on() && conn.steam_id() == owner;
                    // Only the latest requested snapshot may refresh the editors.
                    let read = st.profile_read.insert(login_events::LoginEvents::new(sink)).events.clone();
                    st.with_web(&read, move |web, sink| async move {
                        let mut r = match web {
                            Ok(w) => crate::profile_edit::load(&w, &conn, &language).await,
                            Err(e) => Err(e),
                        };
                        if let Ok(edit) = &mut r {
                            let current = scoped && conn.is_logged_on() && conn.steam_id() == owner;
                            if !current || edit.startup_movies_owner != owner {
                                edit.startup_movies.clear();
                                edit.startup_movies_owner = 0;
                            }
                            // Keep the originating epoch even when the owned
                            // RPC failed; unknown is not a successful empty
                            // list. An old transport reply remains old.
                            edit.startup_movies_epoch = if scoped { epoch } else { 0 };
                        }
                        sink(Event::ProfileEdit(r));
                    })
                }
                Some(Command::SaveProfileInfo(e)) => st.with_web(&st.profile_events.events, move |web, sink| async move {
                    let result = match web {
                        Ok(w) => crate::profile_edit::save_info(&w, &e).await,
                        Err(e) => Err(e),
                    };
                    sink(Event::ProfileSaved { what: model::ProfileSave::Info, result });
                }),
                Some(Command::SaveProfilePrivacy(p)) => st.with_web(&st.profile_events.events, move |web, sink| async move {
                    let result = match web {
                        Ok(w) => crate::profile_edit::save_privacy(&w, &p).await,
                        Err(e) => Err(e),
                    };
                    sink(Event::ProfileSaved { what: model::ProfileSave::Privacy, result });
                }),
                Some(Command::UploadAvatar { path }) => st.with_web(&st.profile_events.events, move |web, sink| async move {
                    let result = match web {
                        Ok(w) => match crate::profile_edit::read_avatar_file(&path) {
                            Ok((bytes, name)) => crate::profile_edit::upload_avatar(&w, bytes, &name).await,
                            Err(e) => Err(e),
                        },
                        Err(e) => Err(e),
                    };
                    sink(Event::ProfileSaved { what: model::ProfileSave::Avatar, result });
                }),
                Some(Command::EquipProfileItem { kind, id }) => {
                    let (conn, sink) = (st.conn.clone(), st.profile_events.events.clone());
                    tokio::spawn(async move {
                        let result = crate::profile_edit::equip(&conn, kind, id).await;
                        sink(Event::ProfileSaved { what: model::ProfileSave::Item, result });
                    });
                }
                Some(Command::SetBackgroundFullScreen { id, full }) => {
                    let (conn, sink) = (st.conn.clone(), st.profile_events.events.clone());
                    tokio::spawn(async move {
                        let result = crate::profile_edit::set_background_full(&conn, id, full).await;
                        sink(Event::ProfileSaved { what: model::ProfileSave::BackgroundFlags, result });
                    });
                }
                Some(Command::SetFavoriteBadge { badge }) => {
                    let (conn, sink) = (st.conn.clone(), st.profile_events.events.clone());
                    tokio::spawn(async move {
                        let result = crate::profile_edit::set_favorite_badge(&conn, badge).await;
                        sink(Event::ProfileSaved { what: model::ProfileSave::Badge, result });
                    });
                }
                Some(Command::SetProfileTheme(theme)) => {
                    let (conn, sink) = (st.conn.clone(), st.profile_events.events.clone());
                    tokio::spawn(async move {
                        let result = crate::profile_edit::set_theme(&conn, &theme).await;
                        sink(Event::ProfileSaved { what: model::ProfileSave::Theme, result });
                    });
                }
                Some(Command::LoadLocations { country, state }) => st.with_web(sink, move |web, sink| async move {
                    let result = crate::profile_edit::locations(web.as_deref().ok(), country.as_deref(), state.as_deref()).await;
                    sink(Event::Locations { country, state, result });
                }),
                Some(Command::LoadSteamCollections) => {
                    let owner = st.me;
                    let launch_epoch = st.launch_epoch;
                    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                    let Some((epoch, events)) = &st.collection_epoch else { continue };
                    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                    if issued <= *epoch || st.link != Link::Online { continue; }
                    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                    let sink = &events.events;
                    let (conn, sink) = (conn.clone(), sink.clone());
                    tokio::spawn(async move {
                        let req = proto::webui::CCloudConfigStoreDownloadRequest { versions: vec![proto::webui::CCloudConfigStoreNamespaceVersion { enamespace: Some(1), version: Some(0) }] };
                        let result = conn
                            .call::<_, proto::webui::CCloudConfigStoreDownloadResponse>("CloudConfigStore.Download#1", &req)
                            .await
                            .map_err(|e| e.to_string());
                        let rules = result.as_ref().map_err(|e| e.clone()).and_then(|r| {
                            let mut rows = r.data.iter().filter(|d| d.enamespace == Some(1));
                            let d = rows.next().ok_or_else(|| "Missing collection namespace".to_owned())?;
                            if rows.next().is_some() { return Err("Ambiguous collection namespace".into()); }
                            Ok(crate::social::collection_rules(d.version, d.entries.iter()
                                .map(|e| (e.key(), e.is_deleted(), e.value(), e.version))))
                        });
                        sink(Event::SteamCollectionRules { owner, epoch: launch_epoch, result: rules });
                        sink(Event::SteamCollections(result.map(|r| crate::social::collections(r.data.iter()
                            .flat_map(|d| d.entries.iter()).map(|e| (e.key(), e.is_deleted(), e.value()))))));
                    });
                }
                Some(Command::SaveSteamCollections {
                    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                    owner,
                    save, delete,
                }) => {
                    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                    let Some((epoch, events)) = &st.collection_epoch else { continue };
                    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                    if issued <= *epoch || owner == 0 || owner != st.me || st.link != Link::Online { continue; }
                    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                    let sink = &events.events;
                    let (conn, sink) = (conn.clone(), sink.clone());
                    tokio::spawn(async move {
                        let result = crate::collections::save(&conn, &save, &delete).await;
                        if let Err(e) = &result {
                            tracing::warn!("saving collections to Steam failed: {e}");
                        }
                        sink(Event::SteamCollectionsSaved { save, delete, result });
                    });
                }
                Some(Command::LoadComments { steam_id, start }) => st.with_web(chat_sink, move |web, sink| async move {
                    let result = crate::social::comments(web.as_deref().ok(), steam_id, start).await;
                    sink(Event::Comments { steam_id, result });
                }),
                Some(Command::LoadProfilePage { steam_id, language }) => st.with_web(chat_sink, move |web, sink| async move {
                    let result = crate::profile_page::load(web.as_deref().ok(), steam_id, &language).await;
                    sink(Event::ProfilePage { steam_id, result });
                }),
                Some(Command::LoadAliases { steam_id }) => st.with_web(chat_sink, move |web, sink| async move {
                    let result = crate::social::aliases(web.as_deref().ok(), steam_id).await;
                    sink(Event::Aliases { steam_id, result });
                }),
                Some(Command::ResolveProfileUrl { vanity }) => st.with_web(chat_sink, move |web, sink| async move {
                    let vanity = vanity.to_ascii_lowercase();
                    let result = crate::social::resolve_vanity(web.as_deref().ok(), &vanity).await;
                    sink(Event::ProfileUrlResolved { vanity, result });
                }),
                Some(Command::ClearAliases) => {
                    let me = st.me;
                    st.with_web(chat_sink, move |web, sink| async move {
                        let result = match web {
                            Ok(w) => crate::social::clear_aliases(&w, me).await,
                            Err(e) => Err(e),
                        };
                        sink(Event::AliasesCleared(result));
                    })
                }
                Some(Command::LoadShowcases { steam_id, language }) => {
                    let (conn, sink) = (st.conn.clone(), sink.clone());
                    tokio::spawn(async move {
                        let result = crate::showcases::load(&conn, steam_id, &language).await;
                        sink(Event::Showcases { steam_id, result });
                    });
                }
                Some(Command::SetNickname { steam_id, nickname }) => {
                    let nick = nickname.clone().unwrap_or_default();
                    let _ = st.conn.send(emsg::AM_CLIENT_SET_PLAYER_NICKNAME, &CMsgClientSetPlayerNickname { steamid: Some(steam_id), nickname: Some(nick) });
                    match nickname.filter(|n| !n.is_empty()) {
                        Some(n) => st.nicknames.insert(steam_id, n),
                        None => st.nicknames.remove(&steam_id),
                    };
                    let entry = st.personas.entry(steam_id).or_insert_with(|| Persona { steam_id, ..Default::default() });
                    entry.nickname = st.nicknames.get(&steam_id).cloned();
                    sink(Event::Personas(vec![entry.clone()]));
                }
                Some(Command::BlockFriend { steam_id, block }) => st.with_web(chat_sink, move |web, sink| async move {
                    let result = match web {
                        Ok(w) => crate::social::block_user(&w, steam_id, block).await,
                        Err(e) => Err(e),
                    };
                    sink(Event::Blocked { steam_id, result });
                }),
                Some(Command::QueryServer { addr }) => {
                    let sink = sink.clone();
                    tokio::task::spawn_blocking(move || {
                        let result = crate::a2s::query(&addr);
                        sink(Event::ServerInfo { addr, result });
                    });
                }
                Some(Command::BrowseGameServers { request_id, filter, max }) => {
                    let conn = st.conn.clone();
                    let sink = sink.clone();
                    let app_id = filter
                        .split('\\')
                        .collect::<Vec<_>>()
                        .windows(2)
                        .find(|w| w[0].eq_ignore_ascii_case("appid"))
                        .and_then(|w| w[1].parse::<AppId>().ok())
                        .unwrap_or(0);
                    tokio::spawn(async move {
                        let result = crate::game_servers::browse(&conn, app_id, &filter, max)
                            .await
                            .map(|list| list.into_iter().map(crate::game_servers::entry_from_wire).collect());
                        sink(Event::GameServerList { request_id, result });
                    });
                }
                Some(Command::DiscoverLanServers { request_id }) => {
                    let sink = sink.clone();
                    tokio::task::spawn_blocking(move || {
                        let found = crate::a2s::discover_lan(Duration::from_millis(1500));
                        let servers = found
                            .into_iter()
                            .map(|(addr, info)| {
                                let port = addr
                                    .rsplit_once(':')
                                    .and_then(|(_, p)| p.parse::<u16>().ok())
                                    .unwrap_or(27015);
                                let ip = local::servers::parse_ipv4_port(&addr).map(|(ip, _)| ip).unwrap_or(0);
                                model::GameServerEntry {
                                    addr,
                                    ip,
                                    game_port: port,
                                    query_port: port,
                                    steam_id: 0,
                                    app_id: 0,
                                    name: info.name,
                                    map: info.map,
                                    game_dir: String::new(),
                                    description: info.game,
                                    players: u32::from(info.players),
                                    max_players: u32::from(info.max_players),
                                    bots: u32::from(info.bots),
                                    password: info.password,
                                    secure: info.vac,
                                    ping_ms: info.ping_ms,
                                    tags: String::new(),
                                }
                            })
                            .collect();
                        sink(Event::LanServerList { request_id, servers });
                    });
                }
                Some(Command::QueryServerDetails { addr }) => {
                    let sink = sink.clone();
                    tokio::task::spawn_blocking(move || {
                        let info = crate::a2s::query(&addr);
                        sink(Event::ServerInfo { addr: addr.clone(), result: info });
                        let players = crate::a2s::query_players(&addr);
                        sink(Event::ServerPlayers { addr: addr.clone(), result: players });
                        let rules = crate::a2s::query_rules(&addr);
                        sink(Event::ServerRules { addr, result: rules });
                    });
                }
                Some(Command::LoadRecentPlayers) => {
                    let me = st.me;
                    st.with_web(sink, move |web, sink| async move {
                        let result = crate::social::recent_players(web.as_deref().ok(), me).await;
                        sink(Event::RecentPlayers(result));
                    });
                }
                Some(Command::PostComment { steam_id, text }) => st.with_web(chat_sink, move |web, sink| async move {
                    let result = match web {
                        Ok(w) => crate::social::post_comment(&w, steam_id, &text).await,
                        Err(e) => Err(e),
                    };
                    let ok = result.is_ok();
                    sink(Event::CommentPosted { steam_id, result: result.map(|_| ()) });
                    if ok {
                        let w = crate::market::Web::anonymous();
                        sink(Event::Comments { steam_id, result: crate::social::comments(Some(&w), steam_id, 0).await });
                    }
                }),
                Some(Command::DeleteComment { steam_id, comment_id }) => {
                    let conn = st.conn.clone();
                    st.with_web(chat_sink, move |web, sink| async move {
                    // Steam's comment service first (what its web pages use
                    // now), the old form endpoint if that fails.
                    let result = match crate::social::delete_comment_service(&conn, steam_id, comment_id).await {
                        Ok(()) => {
                            let anon = crate::market::Web::anonymous();
                            let w: &crate::market::Web = match &web {
                                Ok(w) => w,
                                Err(_) => &anon,
                            };
                            crate::social::comments(Some(w), steam_id, 0).await
                        }
                        Err(service) => {
                            tracing::warn!("Community.DeleteCommentFromThread: {service}");
                            match web {
                                Ok(w) => crate::social::delete_comment(&w, steam_id, comment_id).await,
                                Err(e) => Err(e),
                            }
                        }
                    };
                    match result {
                        Ok(page) => sink(Event::Comments { steam_id, result: Ok(page) }),
                        Err(e) => sink(Event::Error(format!("Couldn't delete the comment: {e}"))),
                    }
                    });
                }
                Some(Command::LoadBadges { steam_id }) => st.with_web(sink, move |web, sink| async move {
                    let result = crate::social::badges(web.as_deref().ok(), steam_id).await;
                    sink(Event::Badges { steam_id, result });
                }),
                Some(Command::LoadReviews { steam_id, page }) => st.with_web(sink, move |web, sink| async move {
                    let result = crate::social::reviews(web.as_deref().ok(), steam_id, page).await;
                    sink(Event::Reviews { steam_id, page, result });
                }),
                Some(Command::LoadGroups { steam_id }) => st.with_web(sink, move |web, sink| async move {
                    let result = crate::social::groups(web.as_deref().ok(), steam_id).await;
                    sink(Event::Groups { steam_id, result });
                }),
                Some(Command::LoadAppReviews { app_id, language, cursor, filter }) => {
                    let sink = sink.clone();
                    tokio::spawn(async move {
                        let more = cursor.is_some();
                        let result = crate::reviews::load_filtered(app_id, &language, cursor.as_deref().unwrap_or("*"), filter).await;
                        sink(Event::AppReviews { app_id, filter, more, result });
                    });
                }
                Some(Command::LoadMyReview { app_id }) => st.review(app_id, None, sink),
                Some(Command::PostReview { app_id, ticket, request, text, recommended, public, allow_comments, language }) => {
                    let draft = crate::reviews::Draft { text, recommended, public, allow_comments, language };
                    st.review(app_id, Some((ticket, request, Some(draft))), sink);
                }
                Some(Command::DeleteReview { app_id, ticket, request }) => st.review(app_id, Some((ticket, request, None)), sink),
                Some(Command::LoadStoreRecommendations { ticket }) => {
                    if st.link == Link::Online && st.me != 0 && st.me == ticket.owner
                        && st.launch_epoch != 0 && st.launch_epoch == ticket.launch_epoch
                        && ticket.attempt > st.store_recs_attempt && !ticket.language.trim().is_empty() {
                        st.store_recs_attempt = ticket.attempt;
                        sink(Event::StoreRecsStarted(ticket.clone()));
                        let (conn, sink) = (conn.clone(), sink.clone());
                        tokio::spawn(async move {
                            let result = crate::store_recs::load(&conn, &ticket.language).await;
                            // Only an exact current reducer admission can
                            // publish this reply, even across same-owner reconnect.
                            sink(Event::StoreRecommendations { ticket, result });
                        });
                    }
                }
                Some(Command::SendTradeOffer { ticket: _, partner, token, message, give, take }) => st.with_inventory(false, sink, move |web, sink| async move {
                    let result = match web {
                        Ok(w) => crate::market::send_trade_offer(&w, partner, token.as_deref(), &message, &give, &take).await,
                        Err(e) => Err(e),
                    };
                    sink(Event::TradeOfferSent { partner, result });
                }),
                Some(Command::LoadCardSet { steam_id, app_id, foil }) => {
                    let Some(scope) = CardSetReadScope::capture(st.me, st.launch_epoch,
                        steam_id, app_id, foil, st.link) else { continue };
                    // The existing dedicated login channel is always retired
                    // with this profile generation, independent of event kind.
                    // State still validates the stamp at actual delivery,
                    // because an already-enqueued receipt can cross a boundary.
                    let scoped = st.profile_events.chat.clone();
                    st.with_web(&scoped, move |web, sink| async move {
                        let result = match web {
                            Ok(web) if web.me != scope.viewer =>
                                Err("Card collection session changed.".into()),
                            Ok(web) => crate::social::card_set(Some(web.as_ref()),
                                scope.steam_id, scope.app_id, scope.foil).await,
                            // Preserve the existing public-profile fallback on
                            // web sign-in error, still stamped for this viewer.
                            Err(_) => crate::social::card_set(None,
                                scope.steam_id, scope.app_id, scope.foil).await,
                        };
                        sink(scope.receipt(result));
                    });
                }
                Some(Command::PrivateApps(request)) => {
                    let scope = st.private_app_scope(request.app_id());
                    st.private_apps.submit(request, scope, &st.conn);
                }
                Some(Command::NotificationPreferences(request)) => {
                    let scope = st.notification_preferences_scope();
                    st.notification_preferences.submit(request, scope, &st.conn);
                }
                Some(Command::LoadNotifications) => st.load_notifications(),
                Some(Command::MarkNotificationsRead { ticket, ids, read }) => {
                    if st.link == Link::Online && st.inbox.can_read(&ticket, &ids, &read, st.me, st.launch_epoch) {
                        st.mark_read(read, sink);
                    } else if read.identifies(st.me, st.launch_epoch) {
                        sink(Event::NotificationReadReceipt { request: read, confirmed: false });
                    }
                }
                Some(Command::LoadSupportTickets) => st.support_tickets(sink),
                Some(Command::LoadAccountSecurity) => {
                    let (conn, sink) = (st.conn.clone(), sink.clone());
                    tokio::spawn(async move { sink(Event::AccountSecurity(crate::account::security(&conn).await)) });
                }
                Some(ref cmd) if family_request(cmd) && st.link != Link::Online => continue,
                #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                Some(ref cmd) if family_request(cmd) && issued <= st.family_since => continue,
                Some(Command::RecheckFamilyCopies(request)) => {
                    use crate::family::FamilyRecheckResult;
                    // Reuse the already-authorized family read with an explicit
                    // running-app notification request. The corresponding RPC
                    // response contains roster information, NOT occupancy.
                    // Never synthesize FamilyRunningApps from it.
                    if let Some(reply) = request.take_reply() {
                        if !request.belongs_to(st.me, st.launch_epoch)
                            || !st.family_launch.authorizes_recheck(&request) {
                            let _ = reply.send(FamilyRecheckResult::Failed);
                            continue;
                        }
                        let (conn, actor, gate) = (st.conn.clone(), st.family_launch.clone(), family_gate.clone());
                        tokio::spawn(async move {
                            let _guard = gate.lock().await;
                            if !actor.authorizes_recheck(&request) {
                                let _ = reply.send(FamilyRecheckResult::Failed);
                                return;
                            }
                            let query = proto::webui::CFamilyGroupsGetFamilyGroupRequest {
                                family_groupid: Some(request.group()), send_running_apps: Some(true),
                            };
                            let result = tokio::time::timeout(std::time::Duration::from_secs(12),
                                conn.call::<_, proto::webui::CFamilyGroupsGetFamilyGroupResponse>(
                                    "FamilyGroups.GetFamilyGroup#1", &query)).await;
                            if !actor.authorizes_recheck(&request) { return; }
                            let outcome = match result {
                                Ok(Ok(group)) if request.confirms_members(&group.members.iter()
                                    .map(|member| member.steamid()).collect::<Vec<_>>()) => FamilyRecheckResult::Requested,
                                _ => FamilyRecheckResult::Failed,
                            };
                            let _ = reply.send(outcome);
                        });
                    }
                }
                Some(Command::LoadFamily { language }) => {
                    let (conn, sink, me, family_gate) = (st.conn.clone(), st.family_events.events.clone(), st.me, family_gate.clone());
                    tokio::spawn(async move { reload_family(&family_gate, &conn, &sink, me, &language).await });
                }
                Some(Command::CreateFamily { name, language }) => {
                    let (conn, sink, me, family_gate) = (st.conn.clone(), st.family_events.events.clone(), st.me, family_gate.clone());
                    tokio::spawn(async move {
                        match crate::account::create_family(&conn, me, &name).await {
                            Ok(_) => {
                                sink(Event::FamilyAction(Ok(model::FamilyActionDone::Created)));
                                reload_family(&family_gate, &conn, &sink, me, &language).await;
                            }
                            Err(e) => sink(Event::FamilyAction(Err(e))),
                        }
                    });
                }
                Some(Command::RenameFamily { family_id, name, language }) => {
                    let (conn, sink, me, family_gate) = (st.conn.clone(), st.family_events.events.clone(), st.me, family_gate.clone());
                    tokio::spawn(async move {
                        match crate::account::rename_family(&conn, family_id, &name).await {
                            Ok(()) => {
                                sink(Event::FamilyAction(Ok(model::FamilyActionDone::Renamed)));
                                reload_family(&family_gate, &conn, &sink, me, &language).await;
                            }
                            Err(e) => sink(Event::FamilyAction(Err(e))),
                        }
                    });
                }
                Some(Command::InviteToFamily { family_id, steam_id, role, language }) => {
                    let (conn, sink, me, family_gate) = (st.conn.clone(), st.family_events.events.clone(), st.me, family_gate.clone());
                    tokio::spawn(async move {
                        match crate::account::invite_to_family(&conn, family_id, steam_id, role).await {
                            Ok(needs_2fa) => {
                                sink(Event::FamilyAction(Ok(model::FamilyActionDone::Invited { needs_2fa })));
                                reload_family(&family_gate, &conn, &sink, me, &language).await;
                            }
                            Err(e) => sink(Event::FamilyAction(Err(e))),
                        }
                    });
                }
                Some(Command::CancelFamilyInvite { family_id, steam_id, language }) => {
                    let (conn, sink, me, family_gate) = (st.conn.clone(), st.family_events.events.clone(), st.me, family_gate.clone());
                    tokio::spawn(async move {
                        match crate::account::cancel_family_invite(&conn, family_id, steam_id).await {
                            Ok(()) => {
                                sink(Event::FamilyAction(Ok(model::FamilyActionDone::InviteCancelled)));
                                reload_family(&family_gate, &conn, &sink, me, &language).await;
                            }
                            Err(e) => sink(Event::FamilyAction(Err(e))),
                        }
                    });
                }
                Some(Command::ResendFamilyInvite { family_id, steam_id }) => {
                    let (conn, sink) = (st.conn.clone(), st.family_events.events.clone());
                    tokio::spawn(async move {
                        match crate::account::resend_family_invite(&conn, family_id, steam_id).await {
                            Ok(()) => sink(Event::FamilyAction(Ok(model::FamilyActionDone::InviteResent))),
                            Err(e) => sink(Event::FamilyAction(Err(e))),
                        }
                    });
                }
                Some(Command::JoinFamily { family_id, language }) => {
                    let (conn, sink, me, family_gate) = (st.conn.clone(), st.family_events.events.clone(), st.me, family_gate.clone());
                    tokio::spawn(async move {
                        match crate::account::join_family(&conn, family_id).await {
                            Ok(needs_2fa) => {
                                sink(Event::FamilyAction(Ok(model::FamilyActionDone::Joined { needs_2fa })));
                                reload_family(&family_gate, &conn, &sink, me, &language).await;
                            }
                            Err(e) => sink(Event::FamilyAction(Err(e))),
                        }
                    });
                }
                Some(Command::RemoveFromFamily { family_id, steam_id, language }) => {
                    let (conn, sink, me, family_gate) = (st.conn.clone(), st.family_events.events.clone(), st.me, family_gate.clone());
                    tokio::spawn(async move {
                        match crate::account::remove_from_family(&conn, family_id, steam_id).await {
                            Ok(()) => {
                                let done = if steam_id == me { model::FamilyActionDone::Left } else { model::FamilyActionDone::Removed };
                                sink(Event::FamilyAction(Ok(done)));
                                reload_family(&family_gate, &conn, &sink, me, &language).await;
                            }
                            Err(e) => sink(Event::FamilyAction(Err(e))),
                        }
                    });
                }
                Some(Command::DeleteFamily { family_id, language }) => {
                    let (conn, sink, me, family_gate) = (st.conn.clone(), st.family_events.events.clone(), st.me, family_gate.clone());
                    tokio::spawn(async move {
                        match crate::account::delete_family(&conn, family_id).await {
                            Ok(()) => {
                                sink(Event::FamilyAction(Ok(model::FamilyActionDone::Deleted)));
                                reload_family(&family_gate, &conn, &sink, me, &language).await;
                            }
                            Err(e) => sink(Event::FamilyAction(Err(e))),
                        }
                    });
                }
                Some(Command::SetPreferredLender { request_id, family_id, app_id, lender }) => {
                    let (conn, sink, steam_id) = (st.conn.clone(), st.family_events.events.clone(), st.me);
                    let turn = st.family_events.family_turn(family_gate.clone());
                    tokio::spawn(async move {
                        let Some(_guard) = turn.await else { return };
                        let result = crate::account::set_preferred_lender(&conn, family_id, app_id, lender).await;
                        sink(Event::PreferredCopyChanged { request_id, steam_id, family_id, app_id, lender, result });
                    });
                }
                Some(Command::LoadPurchases { language, cursor }) => st.with_web(sink, move |web, sink| async move {
                    let more = cursor.is_some();
                    let result = match web {
                        Ok(w) => crate::account::purchases(&w, &language, cursor).await,
                        Err(e) => Err(e),
                    };
                    sink(Event::Purchases { more, result });
                }),
                Some(Command::LoadLicenses { language }) => st.with_web(sink, move |web, sink| async move {
                    let result = match web {
                        Ok(w) => crate::account::licenses(&w, &language).await,
                        Err(e) => Err(e),
                    };
                    sink(Event::LicenseList(result));
                }),
                Some(Command::LoadSupportTicket { id, url }) => st.support_ticket(id, url, sink),
                Some(Command::CancelListing { ticket: _, listing_id }) => st.cancel_listing(listing_id, sink),
                Some(Command::CancelBuyOrder { ticket: _, order_id }) => st.cancel_buy_order(order_id, sink),
                Some(Command::LoadPlayerGames { steam_id, language }) => st.load_player_games(steam_id, language, sink),
                Some(Command::LoadAchievementProgress { app_ids }) => st.load_achievement_progress(app_ids, sink),
                Some(Command::LoadAchievements { app_id, language }) => {
                    let reply = achievement_reads.begin(app_id, &language, false, sink);
                    st.load_achievements(app_id, language, None, &reply);
                }
                Some(Command::CheckAchievementUnlocks { app_id, language, since, seen }) => {
                    if st.live_social() && st.running.contains_key(&app_id) {
                        // A reconnect can keep both the same AppId and its poll's
                        // since value. The issuing transport must still own the callback.
                        let reply = achievement_reads.begin(app_id, &language, true, chat_sink);
                        st.load_achievements(app_id, language, Some((since, seen)), &reply);
                    }
                }
                Some(Command::ActivateKey { key }) => st.activate_key(key, sink),
                #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                Some(Command::AutoInstall(mut req)) => {
                    let id = req.app_id;
                    let latest = st.held.release(&req, st.apps.get(&id));
                    if allow_new_automatic_work(st.auto_downloads, store::qa_transfers_active())
                        && st.held.catalog_ready && !storage_busy(storage, id)
                        && !st.held.skip_auto(id, latest.as_ref())
                        && !st.active.as_ref().is_some_and(|a| a.0 == id) && !st.queue.iter().any(|r| r.app_id == id)
                    {
                        st.held.pin(&mut req, st.apps.get(&id));
                        st.queue.push_back(req);
                        st.pump(sink, &dl_tx);
                        st.save_downloads(sink);
                    }
                }
                #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                Some(Command::RetryQueueSave) => st.save_downloads(sink),
                #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                Some(cmd @ Command::HeldDownload { .. }) => {
                    let path = st.downloads_path();
                    let paused = st.held_persisted_pause();
                    let active_req = if st.frozen_dlc_active.is_some() { None } else { st.active_req.as_ref() };
                    let live_owner=st.link==Link::Online && st.me!=0 && st.conn.steam_id()==st.me
                        && st.conn.is_logged_on() && !st.conn.is_closed();
                    let was_confirm = matches!(
                        cmd,
                        Command::HeldDownload { action: crate::download::held::Action::Confirm, .. }
                    );
                    let pump = handle_held_command(cmd, &mut st.held, &mut st.queue, &st.apps,
                        st.link, st.apps_fresh, st.auto_downloads, st.active.is_some() || active_req.is_some(),
                        &mut st.manual_requests, live_owner,
                        |id| storage_busy(storage, id) || st.running.contains_key(&id) || st.verifying.contains_key(&id)
                            || st.active.as_ref().is_some_and(|a| a.0 == id),
                        |held, queue| store::write_transfer(&path, &held.encode(active_req, paused, queue)?));
                    if pump && live_owner && was_confirm
                        && let Some(id) = st.queue.back().map(|r| r.app_id).filter(|id| st.manual_requests.contains(id))
                    {
                        st.free_tools.clicks.insert(id);
                    }
                    st.free_tools.clicks.retain(|id|st.manual_requests.contains(id));
                    st.free_tools.active.retain(|id,_|st.manual_requests.contains(id));
                    if pump { st.pump(sink, &dl_tx); }
                    st.publish_held(sink);
                }
                Some(Command::CancelFrozenDlc { owner, login_epoch, app_id, ticket }) => {
                    let pending = st.frozen_dlc_active.as_ref().is_some_and(|r|
                        r.language.is_none() && r.receipt.is_none() && r.plan.owner == owner && r.plan.login_epoch == login_epoch
                        && r.plan.app_id == app_id && r.plan.ticket == ticket
                        && owner == st.me && login_epoch == st.launch_epoch);
                    if pending { st.revoke_frozen_dlc(sink); }
                }
                Some(cmd @ (Command::SubmitFrozenDlc(_) | Command::SubmitLanguage(_))) => {
                    let (plan,language)=match cmd {
                        Command::SubmitLanguage(job) => {
                            if !job.claim() {continue;}
                            (job.plan.clone(), Some(job))
                        }
                        Command::SubmitFrozenDlc(p)=>(p,None), _=>unreachable!(),
                    };
                    let same_login = plan.owner != 0 && plan.owner == st.me
                        && plan.login_epoch != 0 && plan.login_epoch == st.launch_epoch && plan.ticket != 0;
                    if language.is_none() && same_login && !st.frozen_dlc_seen.insert((plan.login_epoch, plan.ticket)) { continue; }
                    let current = same_login && plan.matches_scope(st.me, st.launch_epoch)
                        && st.link == Link::Online && st.conn.steam_id() == st.me
                        && st.conn.is_logged_on() && !st.conn.is_closed();
                    let reject = |p: &crate::download::FrozenDlcPlan| {
                        if let Some(job)=&language {job.report(crate::game_language::ContentPhase::Rejected);}
                        else {sink(Event::DlcPlanReceipt {owner:p.owner,login_epoch:p.login_epoch,app_id:p.app_id,ticket:p.ticket,accepted:false});}
                    };
                    let id = plan.app_id;
                    // Reserve actual idle slot only. Never persist a frozen plan as a legacy queue row.
                    if !current || language.as_ref().is_some_and(|r|!st.language_authorized(r) || !crate::download::language_mount_current(r,false))
                        || !st.apps_fresh || store::qa_transfers_active()
                        || st.active.is_some() || st.active_req.is_some() || !st.queue.is_empty()
                        || st.frozen_dlc_active.is_some() || st.cloud_files_busy(id)
                        || storage_busy(storage, id) || st.verifying.contains_key(&id) {
                        reject(&plan); continue;
                    }
                    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
                    { reject(&plan); }
                    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                    {
                        let Some(app) = st.apps.get(&id).cloned() else { reject(&plan); continue; };
                        let owned = st.apps.keys().copied().collect::<HashSet<_>>();
                        let mut req = plan.request.clone();
                        let current_release = st.held.release(&req, Some(&app));
                        // Do not overwrite an already reviewed old release with current metadata.
                        let drift = req.target.as_ref().and_then(|target| target.release.as_ref())
                            .is_some_and(|prior| Some(prior) != current_release.as_ref());
                        if drift || !st.held.catalog_ready || st.held.has(id) || st.held.has_skip(id)
                            || req.target.is_none()
                            || !req.add_dlc.iter().all(|dlc| owned.contains(dlc))
                            || !req.skip_dlc.iter().chain(&req.add_dlc).all(|dlc|
                                app.depots.iter().any(|d| d.dlc_app == Some(*dlc)))
                            || current_release.is_none()
                            || !st.held.admit_manual(&mut req, Some(&app)) || !st.held.dispatch(&mut req, &app)
                            || !plan.same_worker_request(&req) {
                            reject(&plan); continue;
                        }
                        let plan = std::sync::Arc::new(plan);
                        let live = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(true));
                        let expires = std::time::Instant::now() + std::time::Duration::from_secs(120);
                        let worker = crate::download::FrozenDlcWorker { language:language.clone(), plan: plan.clone(), live: live.clone(),
                            expires, ready: dlc_ready_tx.clone() };
                        st.frozen_dlc_active = Some(ActiveFrozenDlc { language, plan, live, expires, receipt: None });
                        st.start_tracked_download(req, app, owned, sink, &dl_tx, Some(worker));
                    }
                }
                Some(Command::Install(req)) => {
                    if storage_busy(storage, req.app_id) {
                        sink(Event::DownloadFinished { app_id: req.app_id, result: Err("Wait for the file operation to finish before updating this game.".into()) });
                    } else {
                        // A download being cancelled doesn't count: "Apply now" restarts it.
                        let running = st.active.as_ref().is_some_and(|(a, p)| *a == req.app_id && !p.cancel.load(std::sync::atomic::Ordering::Relaxed));
                        let manual=install_command_has_manual_origin() && st.link==Link::Online && st.me!=0
                            && st.conn.steam_id()==st.me && st.conn.is_logged_on() && !st.conn.is_closed();
                        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                        if manual && !running {
                            if note_manual_resident(&st.held,&mut st.queue,&mut st.manual_requests,&req) {
                                st.free_tools.clicks.insert(req.app_id);
                            }
                        }
                        if !running && !st.queue.iter().any(|q| q.app_id == req.app_id) {
                            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                            let req = {
                                let app = st.apps.get(&req.app_id);
                                let mut req = req;
                                if !st.held.admit_manual(&mut req, app) {
                                    st.publish_held(sink);
                                    continue;
                                }
                                if !manual && let Some(t)=req.target.as_mut() {t.retry=None;t.pending_retry=None;}
                                req
                            };
                            if manual {
                                st.free_tools.clicks.insert(req.app_id);
                                st.manual_requests.insert(req.app_id);
                            }
                            st.queue.push_back(req);
                        }
                        st.pump(sink, &dl_tx);
                        st.save_downloads(sink);
                    }
                }
                #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                Some(Command::GameDownloadPause { job, .. }) => {
                    // Older views can request a recheck; stale queued UI events never
                    // manufacture manual pause/resume commands or revive a replacement.
                    if st.held.worker().is_some_and(|(_, current)| current == job) {
                        st.refresh_active_throttle(sink);
                    }
                }
                #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                Some(Command::ManualDownloadScoped(request)) => {
                    if controls_current_worker(issued, request.intent.app, st.held.worker()) {
                        st.apply_manual_download(&request, sink);
                    }
                }
                Some(Command::PauseDownload { app_id }) => {
                    if !st.active.as_ref().is_some_and(|(id, _)| *id == app_id) { continue; }
                    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                    {
                        if !st.active_req.as_ref().is_some_and(|r| r.app_id == app_id) { continue; }
                        if st.active.as_ref().is_some_and(|(id, p)| *id == app_id && crate::odin_install_finish::publishing(p)) {
                            continue;
                        }
                        st.held.manual_control(app_id, true);
                    }
                    st.throttle.manual(false, false);
                    st.auto_paused = false;
                    st.with_progress(app_id, |p| p.paused.store(true, std::sync::atomic::Ordering::Relaxed));
                    st.save_downloads(sink);
                }
                Some(Command::ResumeDownload { app_id }) => {
                    if st.active.as_ref().is_some_and(|(id, _)| *id == app_id) {
                        let playing = st.download_gameplay();
                        st.throttle.manual(true, playing);
                        st.resume_download(app_id, sink);
                    }
                }
                Some(Command::SetAutoDownloads(on)) => {
                    st.auto_downloads = on;
                    // Turned back on: pick up anything saved and get it going
                    // (restore_downloads skips anything already in flight).
                    if on {
                        st.restore_downloads(sink, &dl_tx);
                    }
                }
                #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                Some(Command::CancelReviewedDownload { owner, app_id, expected, online }) => {
                    if owner == 0 || owner != st.me || online != (st.link == Link::Online) { continue; }
                    use std::sync::atomic::Ordering::Acquire;
                    if st.active.as_ref().is_some_and(|(id, p)| *id == app_id && (p.ended.load(Acquire) || p.cancel.load(Acquire))) {
                        continue;
                    }
                    let active = st.active.as_ref().map(|(id, p)| (*id, p.paused.load(Acquire)));
                    if st.held.matches_cancel(app_id, expected, active, st.active_req.as_ref().map(|r| r.app_id), &st.queue) {
                        // No await between checking the snapshot and cancel_transfer's phase lock.
                        st.cancel_download(app_id, sink);
                        st.pump(sink,&dl_tx);
                    }
                }
                Some(Command::CancelDownload { app_id }) => {
                    st.cancel_download(app_id,sink);
                    st.pump(sink,&dl_tx);
                }
                #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                Some(Command::ReorderDownloads(_)) => {
                    // Native order changes require a reviewed actor witness.
                    // A legacy full order is not authority to update this queue.
                    tracing::debug!("unchecked native download reorder refused");
                }
                #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
                Some(Command::ReorderDownloads(order)) => {
                    st.queue = reorder(std::mem::take(&mut st.queue), &order);
                    st.save_downloads(sink);
                    sink(Event::DownloadQueue(st.queue.iter().map(|q| q.app_id).collect()));
                }
                Some(Command::PeerContentSettings(request)) => {
                    let live = st.live_social() && st.account != "demo";
                    st.peer_content_settings.submit(request, st.me, st.launch_epoch, st.generation, live);
                }
                Some(Command::ApplyDownloadSettings { owner, epoch, request_id, settings }) => {
                    let family = match &settings { crate::DownloadSettings::Limits { .. } => 0, crate::DownloadSettings::Region { .. } => 1 };
                    let result = if owner == 0 || owner != st.me || epoch != st.launch_epoch
                        || st.link != Link::Online || request_id == 0 || request_id <= st.download_settings_seen[family] {
                        Err("Download account or connection changed".to_owned())
                    } else {
                        st.download_settings_seen[family] = request_id;
                        match settings {
                            crate::DownloadSettings::Limits { limit_kbps, concurrency } => {
                                st.limit_kbps = limit_kbps;
                                st.concurrency = concurrency.clamp(1, 64);
                                if let Some((_, p)) = &st.active {
                                    p.limit_kbps.store(crate::download::speed_limit_kbps(), std::sync::atomic::Ordering::Release);
                                }
                                Ok(crate::DownloadSettings::Limits { limit_kbps, concurrency: st.concurrency })
                            }
                            crate::DownloadSettings::Region { cell_id, host } => {
                                st.download_cell = cell_id;
                                st.download_host = host.clone();
                                Ok(crate::DownloadSettings::Region { cell_id, host })
                            }
                        }
                    };
                    sink(Event::DownloadSettingsApplied { owner, epoch, request_id, result });
                }
                Some(Command::DownloadLimits { limit_kbps, concurrency }) => {
                    st.limit_kbps = limit_kbps;
                    // This queued message carries concurrency as well. Do not replay a
                    // stale UI cap over a newer atomically published settings snapshot.
                    st.concurrency = concurrency.clamp(1, 64);
                    if let Some((_, p)) = &st.active {
                        p.limit_kbps.store(crate::download::speed_limit_kbps(), std::sync::atomic::Ordering::Release);
                    }
                }
                Some(Command::WorkshopVote(request)) => {
                    let Some((scope, op, reply)) = request.take() else { continue; };
                    if !scope.current(st.me, st.launch_epoch, st.link == Link::Online)
                        || !st.conn.is_logged_on() || st.conn.steam_id() != st.me
                        || st.conn.is_closed() || reply.is_closed()
                    {
                        let _ = reply.send(Err(crate::workshop::VoteFailure::Unavailable));
                        continue;
                    }
                    let source = std::sync::Arc::downgrade(&st.workshop_events);
                    let conn = st.conn.clone();
                    tokio::spawn(async move {
                        crate::workshop::perform_vote(conn, scope, op, reply,
                            move || source.strong_count() != 0).await;
                    });
                }
                Some(Command::WorkshopFavorite(request)) => {
                    let Some((scope, op, reply)) = request.take() else { continue; };
                    if !scope.current(st.me, st.launch_epoch, st.link == Link::Online) || reply.is_closed() {
                        let _ = reply.send(Err(crate::workshop::FavoriteFailure::Unavailable));
                        continue;
                    }
                    // No ownership of the login source is retained by the
                    // worker. A replaced link/login invalidates this weak
                    // authority before any later write or receipt.
                    let source = std::sync::Arc::downgrade(&st.workshop_events);
                    let conn = st.conn.clone();
                    tokio::spawn(async move {
                        crate::workshop::perform_favorite(conn, scope, op, reply,
                            move || source.strong_count() != 0).await;
                    });
                }
                Some(Command::WorkshopMutation(ticket)) => {
                    if !ticket.may_dispatch(st.me, st.link == Link::Online) {
                        // A queued command may arrive after switching accounts. Never
                        // issue the write and never acknowledge it as successful.
                        (st.workshop_events.chat)(Event::WorkshopMutationResult {
                            ticket, result: Err("Workshop change not confirmed".into()),
                        });
                        continue;
                    }
                    // This is LoginEvents' unconditional source-gated sink (also
                    // used by chat), not a fresh lease on the current account.
                    let output = workshop_mutation_sink(ticket, &st.workshop_events.chat);
                    if ticket.subscribe {
                        st.workshop_subscribe(ticket.app_id, ticket.file_id, &output);
                    } else {
                        st.unsubscribe(ticket.app_id, ticket.file_id, crate::workshop::LocalDeleteConfirmation::KeepLocalFiles, &output);
                    }
                }
                Some(Command::UnsubscribeWorkshop { app_id, file_id }) => st.unsubscribe(
                    app_id, file_id, crate::workshop::LocalDeleteConfirmation::KeepLocalFiles, &st.workshop_events.events,
                ),
                Some(Command::UnsubscribeWorkshopAndDeleteLocal { owner, app_id, file_id }) => {
                    if may_remove_workshop_files(st.me, owner, st.link == Link::Online, app_id, file_id) {
                        st.unsubscribe(
                            app_id, file_id, crate::workshop::LocalDeleteConfirmation::ConfirmedDelete, &st.workshop_events.events,
                        );
                    }
                }
                Some(Command::WorkshopQuery { request_id, language, app_id, query_type, page, search, days, tags }) => {
                    st.workshop_query(WorkshopQueryCaller::Legacy, request_id, language, app_id, query_type, page, search, days, tags, sink)
                }
                Some(Command::QueryNativeWorkshop { request_id, language, app_id, query_type, page, search, days, tags }) => {
                    st.workshop_query(WorkshopQueryCaller::Native, request_id, language, app_id, query_type, page, search, days, tags, sink)
                }
                Some(Command::WorkshopSubscribe { app_id, file_id }) => st.workshop_subscribe(app_id, file_id, &st.workshop_events.events),
                Some(Command::LoadWorkshopTags { app_id, language, request_id }) => {
                    let sink = sink.clone();
                    tokio::spawn(async move {
                        let result = crate::social::workshop_tags(app_id, &language).await;
                        sink(Event::WorkshopTags { app_id, request_id, result });
                    });
                }
                Some(Command::LoadWishlist { ticket }) => st.start_wishlist(ticket, WishAction::Load, sink),
                Some(Command::WishlistAdd { app_id, ticket }) => st.start_wishlist(ticket, WishAction::Change(app_id, true), sink),
                Some(Command::WishlistRemove { app_id, ticket }) => st.start_wishlist(ticket, WishAction::Change(app_id, false), sink),
                Some(Command::WishlistMove { app_id, to, ticket }) => st.start_wishlist(ticket, WishAction::Move(app_id, to), sink),
                Some(Command::LoadDiscoveryQueue { country, rebuild }) => st.load_discovery_queue(country, rebuild, sink),
                Some(Command::LoadDiscoveryQueueScoped { country, rebuild, owner, launch_epoch, request }) => {
                    st.load_discovery_queue_scoped(country, rebuild, owner, launch_epoch, request);
                },
                Some(Command::DiscoveryPreferences { owner, launch_epoch, kind, change, request, reply }) => {
                    // Claim first: even a cloned command cannot replay the
                    // operation. The same queue lane is retired by existing
                    // link/login transitions and serializes current reads and
                    // rebuilds from this exact authenticated connection.
                    let Some(reply) = reply.take() else { continue; };
                    if !crate::discovery::scoped_queue_current(owner, launch_epoch, st.me, st.launch_epoch,
                        st.link == Link::Online, &request) || reply.is_closed()
                    {
                        let _ = reply.send(Err(discovery_preferences::EXPIRED.into()));
                        continue;
                    }
                    discovery_preferences::submit(st.conn.clone(), st.discovery_reads.clone(), owner,
                        kind, change, request, reply);
                }
                Some(Command::CompatibilityFeedback(work)) => {
                    work.dispatch(st.conn.clone(), st.discovery_reads.clone(), st.me,
                        st.launch_epoch, st.link == Link::Online);
                }
                Some(Command::StoreAccountPreferences { owner, launch_epoch, request, reply }) => {
                    let Some(reply) = reply.take() else { continue; };
                    if !crate::discovery::scoped_queue_current(owner, launch_epoch, st.me, st.launch_epoch,
                        st.link == Link::Online, &request) || reply.is_closed()
                    {
                        let _ = reply.send(Err(discovery_preferences::EXPIRED.into()));
                        continue;
                    }
                    // Same current transport lease as the existing Store queue
                    // reads, but never send a queue request or a write.
                    store_preferences::submit(st.conn.clone(), st.discovery_reads.clone(), owner,
                        request, reply);
                }
                Some(Command::LoadPointsBalance) => {
                    let conn = conn.clone();
                    let refresh = st.refresh_token.clone();
                    let me = st.me;
                    let sink = sink.clone();
                    tokio::spawn(async move {
                        let res = fetch_points_balance(&conn, &refresh, me).await;
                        sink(Event::PointsBalance(res));
                    });
                }
                Some(Command::SkipDiscoveryQueueItem { app_id, owner, request }) => {
                    let (conn, sink) = (conn.clone(), sink.clone());
                    let live = owner != 0 && owner == st.me && st.link == Link::Online;
                    tokio::spawn(async move {
                        let Some(request) = request.upgrade() else { return };
                        let confirmed = live && crate::discovery::skip(&conn, app_id).await.is_ok();
                        sink(Event::DiscoverySkipped { request, confirmed });
                    });
                }
                Some(Command::IgnoreApp { app_id, ignore }) => st.with_web(sink, move |web, sink| async move {
                    let result = match web {
                        Ok(w) => crate::discovery::ignore(&w, app_id, ignore).await,
                        Err(e) => Err(e),
                    };
                    if let Err(e) = &result {
                        tracing::warn!("ignore app {app_id}: {e}");
                        sink(Event::StoreError(e.clone()));
                    }
                    sink(Event::AppIgnored { app_id, ignored: ignore, result });
                }),
                Some(Command::FollowApp { app_id, follow }) => st.with_web(sink, move |web, sink| async move {
                    let result = match web {
                        Ok(w) => crate::discovery::follow(&w, app_id, follow).await,
                        Err(e) => Err(e),
                    };
                    if let Err(e) = &result {
                        tracing::warn!("follow app {app_id}: {e}");
                        sink(Event::StoreError(e.clone()));
                    }
                    sink(Event::AppFollowed { app_id, result });
                }),
                Some(Command::LoadCart { ticket }) => {
                    if st.cart.begin(st.link, &ticket, false, sink) { st.load_cart(); }
                }
                Some(Command::CartAdd { package_id, gift, gift_to, ticket }) => {
                    if st.cart.begin(st.link, &ticket, true, sink) { st.cart_add(package_id, gift, gift_to); }
                }
                Some(Command::CartModify { line_item_id, gift, gift_to, ticket }) => {
                    if st.cart.begin(st.link, &ticket, true, sink) { st.cart_modify(line_item_id, gift, gift_to); }
                }
                Some(Command::RequestFreeLicense { app_id }) => {
                    let (conn, sink) = (conn.clone(), sink.clone());
                    tokio::spawn(async move {
                        let result=request_free_only(&conn,app_id).await;
                        sink(Event::FreeLicense { app_id, result });
                    });
                }
                Some(Command::CartRemove { line_item_id, ticket }) => {
                    if st.cart.begin(st.link, &ticket, true, sink) { st.cart_remove(line_item_id); }
                }
                Some(Command::LoadFriendsGameplayInfo { app_id }) => {
                    if st.live_social() { tokio::spawn(crate::detail_social::load_friends(conn.clone(),st.me,app_id,chat_sink.clone())); }
                }
                Some(Command::LoadAppUserNews { app_id,language }) => {
                    if st.live_social() { tokio::spawn(crate::detail_social::load_news(conn.clone(),st.me,app_id,language,chat_sink.clone())); }
                }
                Some(Command::ReadHomeFriendThread(request)) => {
                    if home_thread_read.is_none() {
                        home_thread_read = HomeThreadRead::start(request, &st);
                    } else {
                        request.send(crate::HomeFriendThreadReply::Unknown);
                    }
                }
                Some(Command::PostStatusScoped(request)) => status_posts.submit(request, &st),
                Some(Command::PostStatusToFriends { app_id,status_text,language }) => {
                    if st.live_social() { tokio::spawn(crate::detail_social::post_status(conn.clone(),st.me,app_id,status_text,language,st.refresh_token.clone(),st.web.clone(),chat_sink.clone())); }
                }
                Some(Command::Hub(req)) => {
                    // Only the new exact Workshop item ticket has an
                    // authenticated transport contract. Old Item/read APIs
                    // retain their existing behavior; a retired request
                    // cannot invoke the web worker or terminate this actor.
                    let admitted = match &req {
                        crate::hub::Request::WorkshopItem { ticket } =>
                            workshop_item_actor_current(st.link, st.me, st.launch_epoch, ticket.owner, ticket.launch_epoch),
                        _ => true,
                    };
                    if admitted {
                        let (conn, me) = (conn.clone(), st.me);
                        st.with_web(sink, move |web, sink| crate::hub::handle(conn, me, web, req, sink));
                    }
                }
                Some(Command::Typing { to }) => {
                    let conn = conn.clone();
                    tokio::spawn(async move {
                        let _: Result<CFriendMessagesSendMessageResponse, _> = conn
                            .call("FriendMessages.SendMessage#1", &CFriendMessagesSendMessageRequest {
                                steamid: Some(to), chat_entry_type: Some(2), ..Default::default()
                            })
                            .await;
                    });
                }
                Some(other) => {
                    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                    {
                        let transfer = match &other {
                            Command::RestoreGame { selection: (_, info), .. } => Some(info.app_id),
                            Command::BackupGame { game, .. } | Command::MoveGame { game, .. } => Some(game.app_id),
                            _ => None,
                        };
                        if transfer.is_some_and(|id| st.held.has(id)) {
                            sink(Event::StoreError("Review the pending task in Downloads first.".into()));
                            continue;
                        }
                        if transfer.is_some_and(|id| st.cloud_files_busy(id) || st.cloud_active.contains_key(&id)
                            || st.cloud_reviews.contains_key(&id)) {
                            sink(Event::StoreError("Another file operation is already in progress for this game.".into()));
                            continue;
                        }
                    }
                    if let Some(unhandled) = handle_storage_command(
                        other,
                        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                        Some(st.me),
                        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                        st.launch_epoch,
                        storage,
                        |id| st.running.contains_key(&id),
                        |id| st.active.as_ref().is_some_and(|(a, _)| *a == id) || st.queue.iter().any(|q| q.app_id == id),
                        |id| st.verifying.contains_key(&id),
                        sink,
                    ) {
                        tracing::debug!("ignored while signed in: {unhandled:?}");
                    }
                }
            },
            Some(event)=free_tool_rx.recv() => {
                st.on_free_tool_event(event);
                st.pump(sink,&dl_tx);
            }
            Some(receipt)=manual_app_rx.recv() => {
                if st.finish_manual_appinfo(receipt,sink)
                    && st.link==Link::Online && st.conn.steam_id()==st.me
                    && st.conn.is_logged_on() && !st.conn.is_closed() {
                    st.pump(sink,&dl_tx);
                }
            }
            Some(receipt) = store_os_rx.recv() => {
                if st.cache_refresh.can_publish(st.link == Link::Online)
                    && st.conn.is_logged_on() && !st.conn.is_closed() && st.conn.steam_id() == st.me
                {
                    let live = library::StoreOsScope {
                        owner: st.me, generation: st.generation, epoch: st.launch_epoch,
                        turn: st.catalog_retry.personal_turn,
                    };
                    if let Some(view) = st.store_os.accept(live, receipt, &st.apps) {
                        // Same event as normal library refresh, without modifying either cache,
                        // ownership, install authority, or the PICS checkpoint.
                        sink(Event::Apps(view));
                    }
                }
            }
            Some(receipt) = apps_rx.recv() => {
                let license_turn = receipt.turn;
                // The normal catalog receipt still owns the withdrawal
                // authority; retire any matching temporary install proof
                // before a withdrawn app could start on its preview.
                if receipt.owner==st.me && st.link==Link::Online && st.cache_refresh.accepts(receipt.turn) {
                    match &receipt.update{
                        CatalogUpdate::RetryWithdrawn(ids)=>st.manual_catalog.withdraw(ids),
                        CatalogUpdate::Resolved(Ok(catalog))=>st.manual_catalog.withdraw(&catalog.withdrawn),
                        _=>{},
                    }
                }
                let result = match receipt.accept_detailed(
                    st.me,
                    st.link == Link::Online,
                    &mut st.cache_refresh,
                    &mut st.apps,
                ) {
                    CatalogAcceptOutcome::Ignored => continue,
                    CatalogAcceptOutcome::ManualMembership{owner,turn,owned,complete} => {
                        let scope=ManualCatalogScope{owner,generation:st.generation,turn};
                        if st.manual_catalog.membership(scope,owned,complete) {
                            if let Some(m)=st.manual_catalog.membership.as_ref() {
                                st.free_tools.accept_owned(st.me,&m.owned);
                            }
                            st.pump(sink,&dl_tx);
                        }
                        continue;
                    }
                    CatalogAcceptOutcome::IncompleteNeedsRetry => {
                        st.schedule_catalog_retry(&catalog_retry_tx);
                        continue;
                    }
                    CatalogAcceptOutcome::Resolved(result) => result,
                };
                let pics::Catalog { apps, gaps, checkpoint, withdrawn } = match result {
                    Ok(catalog) => catalog,
                    Err(e) => {
                        sink(Event::Error(format!("Could not load library: {e}")));
                        st.schedule_catalog_retry(&catalog_retry_tx);
                        continue;
                    }
                };
                st.catalog_retry.clear_on_complete();
                let license_scope = ManualCatalogScope { owner: st.me, generation: st.generation, turn: license_turn };
                // The receipt above is accepted and complete. The exact
                // scope's PICS checkpoint maps only the current personal package
                // subset, never the general manual-membership app union.
                let personal_license_apps = checkpoint.as_ref()
                    .filter(|_| st.manual_catalog.scope == Some(license_scope))
                    .filter(|_| st.catalog_retry.personal_turn == license_turn)
                    .and_then(|proof| proof.personal_license_apps(st.me, &st.catalog_retry.personal_packages, &apps))
                    .map(|mut personal| {
                        personal.retain(|id| !withdrawn.contains(id));
                        std::sync::Arc::new(personal)
                    });
                st.manual_catalog.retire();
                if let Some(checkpoint) = checkpoint {
                    checkpoint.publish();
                }
                #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                {
                    st.held.catalog_ready = true;
                    st.publish_held(sink);
                }
                st.cache_gaps = std::sync::Arc::new(gaps);
                st.apps = apps.iter().map(|a| (a.app_id, a.clone())).collect();
                st.free_tools.accept_owned(st.me, &st.apps.keys().copied().collect());
                let scope = library::StoreOsScope {
                    owner: st.me, generation: st.generation, epoch: st.launch_epoch, turn: license_turn,
                };
                // Use only an already confirmed native local launch from this login.
                // A path in PICS, a remote activity or a merely pending child is not evidence.
                #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                let priority = st.playing.filter(|&id| {
                    st.stop_reviews.ready.is_some_and(|ticket| ticket.matches(scope.owner, scope.epoch, id))
                        && st.stop_routes.get(&id).is_some_and(|gate| gate.normal_exit_ready(id, st.playing))
                        && st.running.contains_key(&id)
                        && !st.pending_play.contains(&id)
                        && st.stop_flags.get(&id).is_some_and(|flag| !flag.load(std::sync::atomic::Ordering::Acquire))
                        && st.launched_dirs.get(&id).is_some_and(|dir| dir.is_absolute())
                });
                #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
                let priority = None;
                st.store_os.start(scope, st.conn.clone(), &apps, priority, store_os_tx.clone());
                sink(Event::Apps(apps));
                st.language_licenses=None;
                if let Some(apps) = personal_license_apps {
                    let license=crate::CurrentCatalogLicense {
                        owner:st.me,epoch:st.launch_epoch,turn:license_turn,apps:Some(apps),
                    };
                    st.language_licenses=Some((st.generation,license.clone()));
                    sink(Event::CurrentCatalogLicense(license));
                }
                // Installs queued while the saved library was showing go now.
                if !st.apps_fresh {
                    st.apps_fresh = true;
                    st.pump(sink, &dl_tx);
                }
                // The complete current catalog can now resolve owned pending rows.
                st.send_pending_saves(sink);
                // Downloads that were running or queued when the app closed
                // carry on (files already on disk are checked and kept).
                if !st.downloads_restored {
                    st.downloads_restored = true;
                    st.restore_downloads(sink, &dl_tx);
                }
                st.cache_dirty = true;
                st.save_cache();
                // Saves changed offline go up once the library has sent its
                // cloud settings for these games (a moment later).
                let tx = flush_tx.clone();
                tokio::spawn(async move {
                    tokio::time::sleep(Duration::from_secs(5)).await;
                    let _ = tx.send(());
                });
            }
            _ = catalog_tick.tick() => {
                let now = std::time::Instant::now();
                if st.catalog_retry.normal_refresh_due(now, st.link == Link::Online,
                        st.catalog_worker.current.as_ref().is_some_and(|(_, task)| !task.is_finished()))
                    && let Some(key) = st.catalog_retry.last_key.clone().filter(|k| !k.is_empty()) {
                    st.catalog_retry.last_attempt = Some(now);
                    st.catalog_retry.attempts = 0;
                    let _ = catalog_retry_tx.send((st.me, st.generation, key));
                }
            }
            Some((owner, generation, key)) = catalog_retry_rx.recv() => {
                if owner != st.me || generation != st.generation || st.link != Link::Online {
                    continue;
                }
                if st.catalog_retry.last_key.as_ref() != Some(&key) || st.catalog_worker.is_running(&key) {
                    continue;
                }
                st.catalog_retry.pending_timer = None;
                st.catalog_retry.last_attempt = Some(std::time::Instant::now());
                st.retire_store_os(sink);
                let turn = st.cache_refresh.begin(true);
                st.catalog_retry.personal_turn = turn;
                sink(Event::CurrentCatalogLicense(crate::CurrentCatalogLicense {
                    owner, epoch: st.launch_epoch, turn, apps: None,
                }));
                st.manual_catalog.begin(ManualCatalogScope{owner,generation,turn});
                st.pump(sink,&dl_tx);
                let created: Vec<(u32, u32)> = key.iter().map(|&(pkg, _, ts)| (pkg, ts)).collect();
                let licenses: Vec<(u32, u64)> = key.iter().map(|&(pkg, tok, _)| (pkg, tok)).collect();
                let previous = st.apps.keys().copied().collect();
                let (conn, tx) = (st.conn.clone(), apps_tx.clone());
                tracing::info!(
                    attempt = st.catalog_retry.attempts,
                    max_attempts = MAX_CATALOG_RETRY_ATTEMPTS,
                    licenses = licenses.len(),
                    "UpdatesJob: running scheduled PICS retry"
                );
                st.catalog_worker.start(key, async move {
                    let result = pics::resolve(&conn, &licenses, &created, owner, previous, |withdrawn| {
                        let _ = tx.send(CatalogReceipt { owner, turn, update: CatalogUpdate::RetryWithdrawn(withdrawn) });
                    }, |owned,complete| {
                        let _=tx.send(CatalogReceipt{owner,turn,update:CatalogUpdate::ManualMembership{owned,complete}});
                    }).await;
                    let _ = tx.send(CatalogReceipt { owner, turn, update: CatalogUpdate::Resolved(result) });
                });
            }
            _ = reconnect_tick.tick(), if st.reconnect_wake_enabled() => {
                #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                {
                    st.held.prune_reconnect();
                    if st.held.has_reconnect_wake() { st.publish_held(sink); }
                }
            }
            _ = integrity_tick.tick(), if !st.integrity_verifies.is_empty() => {
                for work in st.integrity_verifies.values_mut() {
                    if work.ticket.matches_context(st.me, st.launch_epoch)
                        && let Some(snapshot) = work.progress_event()
                    {
                        sink(Event::IntegrityVerify(crate::IntegrityVerifyEvent::Progress(snapshot)));
                    }
                }
            },
            _ = throttle_tick.tick(), if st.active.is_some() => {
                if st.frozen_dlc_active.as_ref().is_some_and(|r|
                    (r.receipt.is_none() && std::time::Instant::now() >= r.expires)
                    || r.language.as_ref().is_some_and(|job|!st.language_authorized(job))) {
                    st.revoke_frozen_dlc(sink);
                }
                st.refresh_active_throttle(sink);
            },
            Some(proof) = dlc_ready_rx.recv() => {
                let current = st.frozen_dlc_active.as_ref().is_some_and(|r|
                    r.can_accept(&proof, st.me, st.launch_epoch, st.active.as_ref(), std::time::Instant::now())
                    && st.link == Link::Online && st.conn.steam_id() == st.me
                    && st.conn.is_logged_on() && !st.conn.is_closed() && st.apps_fresh
                    && r.language.as_ref().is_none_or(|job|st.language_authorized(job) && crate::download::language_mount_current(job,false))
                    && !storage_busy(storage, r.plan.app_id) && !st.verifying.contains_key(&r.plan.app_id)
                    && st.active_req.as_ref().is_some_and(|req| r.plan.same_worker_request(req)
                        && st.frozen_dlc_catalog_current(&r.plan, req)));
                if current {
                    let delivered = proof.advance.send(true).is_ok();
                    if let Some(r) = st.frozen_dlc_active.as_mut() { r.report(delivered, sink); }
                    if !delivered { st.revoke_frozen_dlc(sink); }
                } else {
                    let _ = proof.advance.send(false);
                    if st.frozen_dlc_active.as_ref().is_some_and(|r| std::sync::Arc::ptr_eq(&r.plan, &proof.plan)) {
                        st.revoke_frozen_dlc(sink);
                    }
                }
            }
            Some(()) = flush_rx.recv() => st.flush_cloud(sink),
            Some((app_id, _worker, result)) = dl_rx.recv() => {
                #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                if !st.active.as_ref().is_some_and(|(id, current)| *id == app_id
                    && _worker.as_ref().is_some_and(|worker| std::sync::Arc::ptr_eq(current, worker)))
                { continue; }
                let frozen = st.frozen_dlc_active.take();
                let was_frozen = frozen.is_some();
                if let Some(mut reviewed) = frozen {
                    if let Some(job)=&reviewed.language {
                        use crate::game_language::ContentPhase::*;
                        let proved=reviewed.receipt==Some(true) && result.is_ok() && st.language_authorized(job)
                            && st.active_req.as_ref().is_some_and(|req|reviewed.plan.same_worker_request(req))
                            && crate::download::language_mount_current(job,true);
                        job.report(if proved {Mounted} else if reviewed.receipt!=Some(true) {Rejected}
                            else {result.as_ref().err().map_or(Unverified,crate::download::content_failure)});
                    }
                    reviewed.live.store(false, std::sync::atomic::Ordering::Release);
                    reviewed.report(false, sink); // rejected iff never admitted
                }
                st.active = None;
                st.throttle.forget_sleep();
                #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                {
                    let persisted = if was_frozen { None } else { st.active_req.as_ref() };
                    st.held.complete(app_id, persisted, result.as_ref().map(|_| ()));
                }
                st.active_req = None;
                #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                { st.active_copy = None; }
                st.auto_paused = false;
                sink(Event::DownloadFinished { app_id, result: result.map_err(crate::DownloadFinishError::from) });
                st.pump(sink, &dl_tx);
                st.flush_cloud(sink);
                st.save_downloads(sink);
            }
            Some(prefix) = prefix_rx.recv() => {
                #[cfg(windows)]
                let _ = prefix;
                #[cfg(not(windows))]
                {
                    let (scope, dir, args, lease, result) = prefix;
                    let app_id = scope.app_id;
                    if !lease.matches_scope(scope) { continue; }
                    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                    {
                        if !preparations.owns_files(app_id, scope.turn) { continue; }
                        sink(Event::InstallScript { app_id, step: None });
                        // This retires only the per-actor scheduling entry.
                        // An unverified worker already transferred the actual
                        // CopyUse and initializer to its scoped quarantine,
                        // including cancelled/late/receiver-dropped results.
                        if !preparations.files_done(app_id, scope.turn) { continue; }
                    }
                    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
                    sink(Event::InstallScript { app_id, step: None });
                    let current = scope == st.launch_scope(app_id, crate::LaunchPhase::Spawn)
                        && scope.owner != 0 && scope.login_epoch != 0 && scope.turn != 0
                        && !st.running.contains_key(&app_id) && !st.pending_play.contains(&app_id);
                    if !current {
                        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                        if preparations.turn(app_id) == Some(scope.turn) { preparations.finish(app_id); }
                        continue;
                    }
                    let checked = result.map_err(PrefixJobError::message).and_then(|readback| {
                        let app = st.apps.get(&app_id).ok_or_else(|| "Game metadata changed during prefix setup.".to_string())?;
                        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                        {
                            if !lease.files.as_ref().is_some_and(|files| files.matches(&dir)) {
                                return Err("The game copy, compatibility tool or prefix changed during preparation. Press Play again.".into());
                            }
                            args.check_selected_copy(app_id, &dir)?;
                        }
                        // This is the current actor's same-copy readback, not a
                        // worker exit code or remembered AppID completion.
                        readback.recheck(app, &dir).map_err(|error| error.message().into())
                    });
                    drop(lease);
                    if let Err(reason) = checked {
                        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                        preparations.finish(app_id);
                        st.launch_failed(app_id, crate::LaunchPhase::Spawn, reason, sink);
                        continue;
                    }
                    // Re-enter the normal launch path, including Ready recheck.
                    launch_now!(app_id, dir, args);
                }
            }
            Some(update) = prep_rx.recv() => {
                #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
                let _ = update;
                #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                {
                    use crate::LaunchPreparationStage as Stage;
                    use crate::installscript::RunOutcome;
                    use crate::shaders::{CompileEnd, CompileEvent};
                    match update {
                        OdinPreparation::Install(worker, outcome) => {
                            let id = worker.ticket.scope.app_id;
                            let turn = worker.ticket.scope.turn;
                            if st.odin_install_jobs.get(&id) != Some(&worker.ticket) { continue; }
                            st.odin_install_jobs.remove(&id);
                            let owned = preparations.owns_files(id, turn);
                            let live = preparations.files_done(id, turn);
                            if !owned || !live || !st.current_preparation(&worker.ticket) { continue; }
                            let stage = match outcome {
                                RunOutcome::Completed => Stage::InstallCompleted,
                                RunOutcome::Rejected(_) => Stage::InstallFailed,
                                RunOutcome::PartialFailure { completed, .. } => Stage::InstallPartial { completed },
                                RunOutcome::ExecutedUnconfirmed { completed, .. } => Stage::InstallExecutedUnconfirmed { completed },
                            };
                            preparation_receipt(sink, &worker.ticket, &worker.dir, 2, stage, false);
                            let copy_ok = worker._files.matches(&worker.dir)
                                && worker.args.check_selected_copy(id, &worker.dir).is_ok();
                            drop(worker._files);
                            if let Err(reason) = outcome.into_result() {
                                preparations.finish(id);
                                st.launch_failed(id, crate::LaunchPhase::Spawn, reason.into(), sink);
                            } else if !copy_ok {
                                preparations.finish(id);
                                st.launch_failed(id, crate::LaunchPhase::Spawn,
                                    "The selected installed copy is no longer available.".into(), sink);
                            } else {
                                launch_now!(id, worker.dir, worker.args);
                            }
                        }
                        OdinPreparation::ShaderProgress(ticket, event) => {
                            let id = ticket.scope.app_id;
                            if !st.current_preparation(&ticket) || !preparations.owns_files(id, ticket.scope.turn) { continue; }
                            let Some(job) = st.odin_shader_jobs.get_mut(&id).filter(|j| j.ticket == ticket) else { continue; };
                            let stage = match event {
                                CompileEvent::Progress { done, total } if !job.skipping => Stage::ShaderCompiling { done, total },
                                CompileEvent::Progress { .. } => continue,
                                CompileEvent::SkipRequested => { job.skipping = true; Stage::ShaderSkipRequested }
                                CompileEvent::Reaping => { job.skipping = true; Stage::ShaderReaping }
                            };
                            job.sequence = job.sequence.saturating_add(1);
                            preparation_receipt(sink, &job.ticket, &job.dir, job.sequence, stage, !job.skipping);
                        }
                        OdinPreparation::Shader(worker, outcome) => {
                            let id = worker.ticket.scope.app_id;
                            let turn = worker.ticket.scope.turn;
                            let Some(job) = st.odin_shader_jobs.get(&id).filter(|job| job.ticket == worker.ticket) else { continue; };
                            let sequence = job.sequence.saturating_add(1);
                            let current = st.current_preparation(&worker.ticket) && preparations.owns_files(id, turn);
                            if matches!(outcome, Ok(CompileEnd::ReapFailed(_))) {
                                if current {
                                    preparation_receipt(sink, &worker.ticket, &worker.dir, sequence, Stage::ShaderReapFailed, false);
                                    st.launch_failed(id, crate::LaunchPhase::Spawn, "The shader worker has not exited.".into(), sink);
                                }
                                // Not a terminal file receipt. Leave the exact worker and preparation in place.
                                continue;
                            }
                            st.odin_shader_jobs.remove(&id);
                            let live = preparations.files_done(id, turn);
                            if !current || !live { continue; }
                            let stage = match outcome {
                                Ok(CompileEnd::Compiled) => Stage::ShaderCompiled,
                                Ok(CompileEnd::NotStarted) => Stage::ShaderNotStarted,
                                Ok(CompileEnd::Cancelled) => Stage::ShaderSkipped,
                                Ok(CompileEnd::OptionalUnavailable | CompileEnd::Degraded) | Err(_) => Stage::ShaderDegraded,
                                Ok(CompileEnd::ReapFailed(_)) => unreachable!("handled without release"),
                            };
                            preparation_receipt(sink, &worker.ticket, &worker.dir, sequence, stage, false);
                            let copy_ok = worker._files.matches(&worker.dir)
                                && worker.args.check_selected_copy(id, &worker.dir).is_ok();
                            if !copy_ok {
                                preparations.finish(id);
                                st.launch_failed(id, crate::LaunchPhase::Spawn,
                                    "The selected installed copy is no longer available.".into(), sink);
                                continue;
                            }
                            let _ = st.launch(id, &worker.dir, &worker.args, sink, &exit_tx, None).await;
                            drop(worker._files);
                            if store::qa_play_active() && !st.running.contains_key(&id) { preparations.finish(id); }
                        }
                        OdinPreparation::ShaderReaped(ticket) => {
                            let id = ticket.scope.app_id;
                            if let Some(job) = st.odin_shader_jobs.get(&id).filter(|job| job.ticket == ticket) {
                                if st.current_preparation(&ticket) && preparations.owns_files(id, ticket.scope.turn) {
                                    preparation_receipt(sink, &ticket, &job.dir, job.sequence.saturating_add(2),
                                        Stage::ShaderReaped, false);
                                }
                                st.odin_shader_jobs.remove(&id);
                                if preparations.owns_files(id, ticket.scope.turn) {
                                    preparations.files_done(id, ticket.scope.turn);
                                    preparations.finish(id);
                                }
                            }
                        }
                    }
                    st.pump(sink, &dl_tx);
                    st.flush_cloud(sink);
                }
            }
            Some((_turn, app_id, dir, args, (), error)) = launch_rx.recv() => {
                // A non-ARM worker also belongs to the exact admitted launch turn.
                // Never replay or publish its failure against a newer request.
                #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
                if _turn != st.cloud_turn { continue; }
                #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                {
                    if !preparations.owns_files(app_id, _turn) {
                        continue;
                    }
                    sink(Event::InstallScript { app_id, step: None });
                    if !preparations.files_done(app_id, _turn) {
                        continue;
                    }
                }
                if let Some(reason) = error {
                    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                    preparations.finish(app_id);
                    if _turn == st.cloud_turn {
                        st.launch_failed(app_id, crate::LaunchPhase::Spawn, reason, sink);
                    }
                } else {
                    launch_now!(app_id, dir, args);
                }
            }
            Some((_turn, app_id, dir, args, _job, error)) = sh_rx.recv() => {
                // A late receipt must not release another worker's reservation.
                #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                if !st.shader_jobs.get(&app_id).is_some_and(|job| std::sync::Arc::ptr_eq(job, &_job)) {
                    continue;
                }
                st.shader_jobs.remove(&app_id);
                #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                {
                    sink(Event::ShaderCompileDone { app_id });
                    if preparations.turn(app_id) != Some(_turn) {
                        continue;
                    }
                }
                if let Some(reason) = error {
                    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                    preparations.finish(app_id);
                    if _turn == st.cloud_turn {
                        st.launch_failed(app_id, crate::LaunchPhase::Spawn, reason, sink);
                    }
                    continue;
                }
                let _ = st.launch(app_id, &dir, &args, sink, &exit_tx, None).await;
                #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                if store::qa_play_active() && !st.running.contains_key(&app_id) { preparations.finish(app_id); }
            }
            Some((turn, app_id, dir, args, source, error)) = ws_rx.recv() => {
                #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                if !preparations.files_done(app_id, turn) {
                    continue;
                }
                if turn == st.cloud_turn {
                    if let Some(reason) = error {
                        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                        preparations.finish(app_id);
                        st.launch_failed(app_id, crate::LaunchPhase::Prepare, reason, sink);
                    } else if std::sync::Arc::ptr_eq(&source, &st.workshop_events.events) {
                        launch_cloud!(app_id, dir, args);
                    } else if st.pending_play.is_empty() && !st.running.contains_key(&app_id) {
                        st.launch_failed(app_id, crate::LaunchPhase::Prepare, "Offline".into(), sink);
                    }
                }
            }
            Some(result) = cloud_rx.recv() => {
                if let Some((app_id, dir, args)) = st.finish_cloud(result, sink) {
                    launch_now!(app_id, dir, args);
                }
                #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                st.pump(sink, &dl_tx);
            }
            Some((app_id, worker, report, qa_request)) = vf_rx.recv() => {
                if !st.verifying.get(&app_id).is_some_and(|live| std::sync::Arc::ptr_eq(live, &worker)) { continue; }
                if let Some(mut work) = st.integrity_verifies.remove(&app_id) {
                    if !std::sync::Arc::ptr_eq(&work.progress, &worker) {
                        st.integrity_verifies.insert(app_id, work);
                        continue;
                    }
                    if integrity_verify_cancel_waiting(cmds, &work.ticket) { work.cancel(); }
                    st.verifying.remove(&app_id);
                    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                    let (report, copy_current) = {
                        let files = st.verify_copies.remove(&app_id);
                        let current = files.as_ref().is_some_and(|files| {
                            files.matches(&work.ticket.request.game.install_dir)
                                && !st.active_copy.as_ref().is_some_and(|live| live.key().overlaps(files.key()))
                                && !st.queued_key_conflicts(app_id, files.key())
                        });
                        (odin_verify::finish(&worker, report, !current), current)
                    };
                    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
                    let copy_current = false; // no native verified-copy reservation
                    // Even after account/epoch renewal, retire the old actual
                    // worker/reservation. Never publish it as a new login's row.
                    if work.ticket.matches_context(st.me, st.launch_epoch) {
                        let snapshot = work.finish(report, copy_current);
                        sink(Event::IntegrityVerify(crate::IntegrityVerifyEvent::Terminal(snapshot)));
                    }
                    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                    { st.pump(sink, &dl_tx); st.flush_cloud(sink); }
                    continue;
                }
                #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                let legacy_issued = st.legacy_verify_issued.remove(&app_id).unwrap_or(0);
                #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                let report = {
                    let Some(progress) = st.verifying.remove(&app_id) else { continue };
                    if odin_verify::cancel_waiting(cmds, download_login.max(legacy_issued), app_id) {
                        progress.cancel.store(true, std::sync::atomic::Ordering::Release);
                    }
                    let Some(files) = st.verify_copies.remove(&app_id) else { continue; };
                    let updating = st.active_copy.as_ref().is_some_and(|live| live.key().overlaps(files.key()))
                        || st.queued_key_conflicts(app_id, files.key());
                    odin_verify::finish(&progress, report, updating)
                };
                #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
                st.verifying.remove(&app_id);
                emit_verify_finished(sink, app_id, Ok(report), qa_request);
                #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                {
                    st.pump(sink, &dl_tx);
                    st.flush_cloud(sink);
                }
            }
            Some(call) = ipc_rx.recv() => st.ipc_call(call, sink, chat_sink, &mut achievement_reads),
            Some((app_id, update)) = exit_rx.recv() => {
                let mut external_busy = None;
                #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                let mut native_exit: Option<NativeLauncherTerminal> = None;
                #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
                let native_exit: Option<NativeLauncherTerminal> = None;
                #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                let mut review = None;
                #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                let mut clean_exit = false;
                #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                let mut observed_preparation_exit = None;
                #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                let mut abort_window = None;
                #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                let mut hdr = None;
                #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                let mut scoped_observer = false;
                #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                let update = match update {
                    LaunchUpdate::Scoped(mut receipt) => {
                        let pending = st.pending_play.contains(&app_id) && st.running.contains_key(&app_id);
                        if pending && st.playing.is_none() && st.running.len() == 1
                            && preparations.turn(app_id) == Some(st.cloud_turn)
                            && abort.as_ref().is_some_and(|a| a.current(app_id, st.me, st.cloud_turn, st.stop_flags.get(&app_id))) {
                            abort_window = receipt.abort_window(app_id);
                        }
                        if pending && st.playing.is_none() && st.running.len() == 1
                            && preparations.turn(app_id) == Some(st.cloud_turn)
                            && !abort.as_ref().is_some_and(|a| a.app == app_id) {
                            hdr = receipt.take_hdr();
                        }
                        let observed = receipt.before_window_exit();
                        let Some(update) = receipt.take_for(app_id, st.stop_flags.get(&app_id), pending, st.playing) else { continue };
                        // Do not carry the number past a rejected waiter or
                        // use it before the exact Spawn binding is consumed.
                        observed_preparation_exit = observed;
                        scoped_observer = true;
                        update
                    }
                    other => other,
                };
                let (host_cloud_dir, _legacy_failure) = match update {
                    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                    LaunchUpdate::Scoped(_) => unreachable!("scoped receipt resolved above"),
                    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
                    LaunchUpdate::TransferGameStarted => {
                        if st.running.contains_key(&app_id) && st.download_games.insert(app_id) {
                            st.refresh_active_throttle(sink);
                        }
                        continue;
                    }
                    LaunchUpdate::LeaderExited(pid) => {
                        // Keep the reservation without following a recycled PID.
                        // StopGame on this route uses only its pinned scope.
                        if let Some(root) = st.running.get_mut(&app_id) && *root == pid {
                            *root = 0;
                        }
                        continue;
                    }
                    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                    LaunchUpdate::Observed(receipt) => {
                        if let Some(event) = receipt.take_for(st.stop_flags.get(&app_id)) {
                            if matches!(&event, Event::GameStarted { app_id: id } if *id == app_id) {
                                let eligible = st.stop_routes.get(&app_id)
                                    .is_some_and(|gate| gate.normal_exit_ready(app_id, st.playing));
                                let Some(ticket) = st.stop_reviews.observe_start(st.me, st.launch_epoch, app_id,
                                    st.stop_flags.get(&app_id), eligible) else { continue; };
                                if st.download_games.insert(app_id) { st.refresh_active_throttle(sink); }
                                sink(event);
                                if let Some(ticket) = ticket { sink(Event::StopReviewReady { ticket }); }
                            } else {
                                sink(event);
                            }
                        }
                        continue;
                    }
                    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                    LaunchUpdate::AbortExpired(run) => {
                        if abort.as_ref().is_some_and(|a| a.app == app_id && a.deadline() <= std::time::Instant::now())
                            && st.stop_flags.get(&app_id).is_some_and(|w| run.ptr_eq(&std::sync::Arc::downgrade(w))) {
                            abort = None;
                            sink(Event::LaunchAbortStatus { app_id, status: crate::LaunchAbortStatus::Unavailable });
                        }
                        continue;
                    }
                    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                    LaunchUpdate::StopFailed(serial) => {
                        if st.playing == Some(app_id) && st.stop_routes.get(&app_id).is_some_and(|gate| gate.current(serial)) {
                            stopping.remove(&app_id);
                            if let Some((_, ticket)) = normal_stop_receipts.remove(&app_id)
                                .filter(|(original, _)| *original == serial) {
                                sink(Event::StopReviewOutcome { ticket, status: crate::GameExitStatus::Failed });
                            }
                            sink(Event::Error(odin_stop::FAILED.into()));
                        }
                        continue;
                    }
                    LaunchUpdate::Started(target) => {
                        // A private start reached here only after its ticket was
                        // accepted in this same turn. Recovery retains the normal Stop gate.
                        if st.pending_play.remove(&app_id) && st.running.contains_key(&app_id) {
                            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                            {
                                st.native_pending_launches.retire(app_id);
                                preparations.finish(app_id);
                                if let Some(worker) = st.stop_flags.get(&app_id).cloned() {
                                    st.install_stop_route(app_id, odin_stop::Gate::game(target), &worker, sink);
                                } else {
                                    // No valid worker means no review or process authority.
                                    continue;
                                }
                            }
                            #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
                            let _ = target;
                            st.confirm_play(app_id, sink);
                            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                            if let Some(candidate) = hdr {
                                st.native_hdr = Some(candidate.activate());
                            }
                            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                            if let Some(intent) = abort.take_if(|a| a.app == app_id)
                                .filter(|a| a.current(app_id, st.me, st.cloud_turn, st.stop_flags.get(&app_id))) {
                                if let (Some(first), Some(gate), Some(flag)) = (abort_window,
                                    st.stop_routes.get_mut(&app_id), st.stop_flags.get(&app_id))
                                    && let odin_stop::Action::Run(job) = gate.abort(intent, st.playing, first, std::time::Instant::now()) {
                                    stopping.insert(app_id, job.serial);
                                    if let Some(ticket) = st.stop_reviews.revoke(app_id) {
                                        sink(Event::StopReviewRevoked { ticket });
                                    }
                                    native_stop_intents.insert(app_id, std::sync::Arc::downgrade(flag));
                                    send_verified_stop(app_id, job, flag.clone(), exit_tx.clone(), false);
                                } else {
                                    sink(Event::LaunchAbortStatus { app_id, status: crate::LaunchAbortStatus::Unavailable });
                                }
                            }
                        }
                        continue;
                    }
                    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                    LaunchUpdate::CleanExit if !st.pending_play.contains(&app_id) => continue,
                    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                    LaunchUpdate::CleanExit => {
                        clean_exit = true;
                        (None, None)
                    }
                    LaunchUpdate::Failed(_) if !st.pending_play.contains(&app_id) => continue,
                    LaunchUpdate::Failed(reason) => (None, Some(reason)),
                    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                    LaunchUpdate::OfficialExited(owner) => {
                        if !st.official.contains_key(&app_id) { continue; }
                        review = owner;
                        (None, None)
                    }
                    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                    LaunchUpdate::NativeExited(terminal) => {
                        native_exit = Some(terminal);
                        (None, None)
                    }
                    LaunchUpdate::ExternalDeviceBusy { scope, run } => {
                        let Some(flag) = st.stop_flags.get(&app_id) else { continue; };
                        if scope.app_id != app_id || !run.ptr_eq(&std::sync::Arc::downgrade(flag)) {
                            continue;
                        }
                        external_busy = Some(scope);
                        (None, None)
                    }
                    LaunchUpdate::Exited(dir) => (dir, None),
                };
                if st.running.remove(&app_id).is_none() {
                    continue;
                }
                #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                let native_pending_scope = {
                    let live = st.launch_scope(app_id, crate::LaunchPhase::Spawn);
                    st.native_pending_launches.take_terminal(app_id, st.stop_flags.get(&app_id), live,
                        preparations.turn(app_id), st.pending_play.contains(&app_id), scoped_observer)
                };
                #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                {
                    let requested = abort.take_if(|a| a.app == app_id)
                        .filter(|a| a.current(app_id, st.me, st.cloud_turn, st.stop_flags.get(&app_id)));
                    let observed = stopping.remove(&app_id)
                        .is_some_and(|serial| st.stop_routes.get(&app_id).is_some_and(|gate| gate.current(serial)));
                    let stop_intent = native_stop_intents.remove(&app_id).is_some_and(|worker|
                        st.stop_flags.get(&app_id).is_some_and(|current| worker.ptr_eq(&std::sync::Arc::downgrade(current))));
                    if stop_intent || observed || requested.is_some() || st.stop_flags.get(&app_id)
                        .is_some_and(|flag| flag.load(std::sync::atomic::Ordering::Acquire)) {
                        native_exit = None;
                    }
                    if (observed || requested.is_some()) && !st.pending_play.contains(&app_id) {
                        // Existing, verified game Stop receipt. A pre-window
                        // abort is settled only by the exact preparation terminal.
                        sink(Event::LaunchAbortStatus { app_id, status: crate::LaunchAbortStatus::Stopped });
                    }
                    if requested.is_some() && st.pending_play.contains(&app_id) {
                        // This worker ended without a verified game start.
                        if let Some(flag) = st.stop_flags.get(&app_id) {
                            flag.store(true, std::sync::atomic::Ordering::Release);
                        }
                    }
                }
                #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                {
                    normal_stop_receipts.remove(&app_id);
                    st.stop_routes.remove(&app_id);
                    if let Some(ticket) = st.stop_reviews.retire(app_id) {
                        sink(Event::StopReviewRevoked { ticket });
                    }
                }
                #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                if st.playing == Some(app_id) {
                    st.native_hdr = None;
                }
                let upload_allowed = st.auto_cloud.finished(app_id);
                let cloud_run = st.cloud_runs.remove(&app_id);
                if !upload_allowed && offline::hold_cloud_pending(st.me, app_id).is_err() {
                    sink(Event::Error("Could not pause an earlier Steam Cloud upload.".into()));
                }
                #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                let cancelled = st.pending_play.contains(&app_id) && st.stop_flags.get(&app_id)
                    .is_some_and(|flag| flag.load(std::sync::atomic::Ordering::Acquire));
                #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                preparations.finish(app_id);
                let stop_flag = st.stop_flags.remove(&app_id);
                st.retire_layout_launch(app_id);
                st.official.remove(&app_id);
                if st.pad_users.remove(&app_id) {
                    crate::pads::stop();
                }
                if let Some(include_xbox) = st.vpad_users.remove(&app_id) {
                    crate::pads::stop_virtual_pads(include_xbox);
                }
                st.network_privacy_launches.remove(&app_id);
                if let Some(token) = st.launch_tokens.remove(&app_id) {
                    launch::swap_exited(&token);
                    st.ipc.forget(&token);
                    crate::ipc::game_closed(&conn, &st.auth, app_id);
                }
                if st.pending_play.remove(&app_id) || external_busy.is_some() {
                    // No start edge, no playtime, presence or exit upload.
                    // The directory may have been needed by IPC during startup.
                    st.launched_dirs.remove(&app_id);
                    st.unconnected_play.remove(&app_id);
                    sink(Event::ControllerLayoutRoute { app_id, enabled: false });
                    if let Some(scope) = external_busy {
                        // This was an admission refusal, not an unverified
                        // process exit. Do not report a generic failure or
                        // retry a different route using the old intent.
                        st.drm_relaunch.remove(&app_id);
                        if !stop_flag.is_some_and(|flag| flag.load(std::sync::atomic::Ordering::Acquire))
                            && scope.owner == st.me && scope.login_epoch == st.launch_epoch
                        {
                            sink(Event::LaunchScoped { scope,
                                outcome: crate::LaunchOutcome::Failed(OTHER_DEVICE_PLAYING_REASON.into()) });
                        }
                        continue;
                    }
                    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                    {
                        let relaunch = st.drm_relaunch.remove(&app_id);
                        if let Some(scope) = native_pending_scope {
                            native_unverified_terminal(scope, cancelled, clean_exit, relaunch, observed_preparation_exit, |event| sink(event));
                        }
                        // The old worker is cleaned up above even when its
                        // context has retired. Do not publish an AppID-only
                        // cancellation, generic error, or DRM prompt for it.
                    }
                    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
                    if st.drm_relaunch.remove(&app_id) {
                        sink(Event::RelaunchForSteamDrm { app_id });
                    } else {
                        sink(Event::Error(_legacy_failure.unwrap_or_else(|| "Game launch could not be verified.".into()).into_owned()));
                    }
                    continue;
                }
                // Played while not connected: keep the time here (Steam never saw it).
                let offline_stop_published = if let Some((start, offline_mode)) = st.unconnected_play.remove(&app_id)
                    && !store::qa_play_active() {
                    offline::record_play(st.me, offline::PlaySession { app_id, start, seconds: unix_now().saturating_sub(start), offline: offline_mode, reported: false });
                    // Read back this owner's durable totals. Publish them adjacent to
                    // the stop notification, before cloud staging can suspend this turn.
                    publish_offline_stop(app_id, &offline::play_sessions(st.me), |ev| sink(ev));
                    st.send_pending_saves(sink);
                    true
                } else { false };
                // Like Steam: send changed saves up after the game closes,
                // or remember to once back online.
                if let Some(dir) = st.launched_dirs.remove(&app_id).or(host_cloud_dir).filter(|_| upload_allowed) {
                    use crate::cloud::ownership::PAUSED;
                    // Finish the observation while this login still owns the run.
                    // A later retry must never adopt whatever bytes it first sees.
                    let staged = match cloud_run {
                        Some(run) => run.finish(st.me, app_id, &dir).await,
                        None => Err(PAUSED),
                    };
                    if let Err(reason) = staged {
                        let reason = offline::remember_unconfirmed(st.me, app_id, &dir).err().unwrap_or(reason);
                        sink(Event::CloudReport {
                            report: model::CloudReport {
                                app_id, finished: unix_now(), errors: vec![(String::new(), reason.into())],
                                ..Default::default()
                            },
                            held_launch: None,
                        });
                    } else if st.cache_refresh.can_publish(st.link == Link::Online)
                        && let Some(target) = st.cloud_target(app_id, &dir)
                    {
                        st.upload_saves(app_id, target, sink, false);
                    }
                    if offline_stop_published {
                        st.send_pending_saves(sink);
                    } else {
                        st.send_offline_lists(sink);
                    }
                }
                let playing_before_stop = st.playing;
                if st.playing == Some(app_id) {
                    st.playing = None;
                    let _ = games_played(&conn, None);
                }
                st.download_games.remove(&app_id);
                st.refresh_active_throttle(sink);
                if !offline_stop_published {
                    publish_game_stopped(app_id, native_exit, st.me, st.launch_epoch, playing_before_stop, |event| sink(event));
                }
                #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                if let Some(owner) = review
                    && st.running.is_empty() && st.pending_play.is_empty() && st.handoffs.is_empty()
                {
                    sink(st.steam_exit.offer(app_id, st.cloud_turn, st.generation, owner));
                }
                // The final unlock can land between the last overlay poll and exit.
                // Refresh only games observed in this login, in their last requested language.
                if st.link == Link::Online && st.me != 0 && let Some(language) = achievement_reads.language(app_id) {
                    let reply = achievement_reads.begin(app_id, &language, false, sink);
                    st.load_achievements(app_id, language, None, &reply);
                }
                if st.drm_relaunch.remove(&app_id) {
                    sink(Event::RelaunchForSteamDrm { app_id });
                }
            }
            _ = sleep_until(retry_at), if retry_at.is_some() && reconnecting.is_none() => {
                retry_at = None;
                let attempt = match st.link {
                    Link::Reconnecting { attempt, .. } => attempt,
                    _ => 1,
                };
                reconnect_backoff.note_attempt_started(tokio::time::Instant::now());
                st.set_link(Link::Reconnecting { attempt, retry_in: 0 }, sink);
                // Keep the name, id and credential from a single confirmed sign-in.
                reconnecting = Some(Box::pin(reconnect(account.clone(), st.from_offline)));
            }
            result = wait_reconnect(&mut reconnecting), if reconnecting.is_some() => {
                reconnecting = None;
                let (origin, generation) = (st.launch_epoch, st.generation);
                match result {
                    Ok((_, _, info)) if !login_events::same_login(st.me, info.steam_id) => {
                        // Manual recovery must neither install another identity nor discard the offline session.
                        if st.from_offline {
                            st.from_offline = false;
                            offline_needs_sign_in = true;
                            clock_step_pending = false;
                            st.set_link(Link::Offline, sink);
                            finish_scoped_reconnect(&mut scoped_reconnect, st.me, origin, generation, crate::GoOnlineResult::AuthenticationRequired);
                            sink(Event::Error("Steam could not confirm the selected account. Sign in again.".into()));
                        } else {
                            return Ok("Logged out".into());
                        }
                    }
                    Ok((c, e, info)) => {
                        events = e;
                        quiet_tx = None;
                        clock_step_pending = false;
                        reconnect_backoff.on_connected(tokio::time::Instant::now());
                        hb = tokio::time::interval(Duration::from_secs(info.heartbeat.clamp(5, 60) as u64));
                        hb.tick().await;
                        chat_window = crate::chat_delivery::Window::new();
                        status_posts.retire();
                        group_requests.retire();
                        community_floor = community_order();
                        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                        { join_login = odin_stop::order(); }
                        #[cfg(all(target_os = "linux", not(target_arch = "aarch64")))]
                        { join_login = join_login.wrapping_add(1).max(1); }
                        st.reconnected(c, info, sink);
                        offline_needs_sign_in = false;
                        finish_scoped_reconnect(&mut scoped_reconnect, st.me, origin, generation,
                            crate::GoOnlineResult::Authenticated { transport: st.launch_epoch });
                        st.pump(sink, &dl_tx);
                    }
                    Err(e) if is_transient(&e) => {
                        tracing::info!("Steam reconnection is still pending");
                        match st.link {
                            // A "Go online" from offline mode that didn't work: stay offline.
                            Link::Reconnecting { .. } if st.from_offline => {
                                st.from_offline = false;
                                clock_step_pending = false;
                                st.set_link(Link::Offline, sink);
                                finish_scoped_reconnect(&mut scoped_reconnect, st.me, origin, generation, crate::GoOnlineResult::FailedStillOffline);
                                sink(Event::Error(format!("Couldn't connect to Steam: {e}")));
                            }
                            Link::Reconnecting { .. } if std::mem::take(&mut clock_step_pending) => {
                                let now = tokio::time::Instant::now();
                                retry_at = Some(reconnect_backoff.on_clock_stepped(now));
                                st.set_link(Link::Reconnecting { attempt: 1, retry_in: 0 }, sink);
                                tracing::info!("in-flight reconnect failed around clock step; retrying immediately");
                            }
                            Link::Reconnecting { .. } => {
                                let now = tokio::time::Instant::now();
                                let (next, wait) = reconnect_backoff.on_transient_failure();
                                st.set_link(
                                    Link::Reconnecting { attempt: next, retry_in: wait.as_secs().max(1) as u32 },
                                    sink,
                                );
                                retry_at = Some(now + wait);
                            }
                            _ => {}
                        }
                    }
                    // An explicit offline-to-online failure must keep the offline login
                    // alive and point to the existing user-initiated sign-in path.
                    Err(e) if st.from_offline => {
                        st.from_offline = false;
                        let result = manual_online_failure(&e);
                        offline_needs_sign_in = result == crate::GoOnlineResult::AuthenticationRequired;
                        clock_step_pending = false;
                        st.set_link(Link::Offline, sink);
                        finish_scoped_reconnect(&mut scoped_reconnect, st.me, origin, generation, result);
                        sink(Event::Error(if offline_needs_sign_in {
                            "Saved sign-in could not be confirmed. Sign in again to go online.".into()
                        } else { "Couldn't connect to Steam. Still offline.".into() }));
                    }
                    // Preserve the existing automatic recovery's terminal behavior.
                    Err(e) => return Ok(e.to_string()),
                }
            }
            Some((generation, dead)) = probe_rx.recv() => {
                if generation == st.generation {
                    st.probing = false;
                    if dead && st.link == Link::Online {
                        lost!("Steam stopped answering");
                    } else {
                        st.last_rx = std::time::Instant::now();
                    }
                }
            }
            Ok(()) = clock_rx.changed() => {
                if handle_clock_step_in_session(
                    st.link,
                    reconnecting.is_some(),
                    &mut reconnect_backoff,
                    &mut retry_at,
                    &mut clock_step_pending,
                    tokio::time::Instant::now(),
                    |link| st.set_link(link, sink),
                ) {
                    tracing::info!("system clock stepped; cancelling reconnect backoff and retrying Steam CM immediately");
                }
            }
            _ = hb.tick() => {
                if let Some(delta_secs) = clock_jump_monitor.poll_jump_secs() {
                    if handle_clock_step_in_session(
                        st.link,
                        reconnecting.is_some(),
                        &mut reconnect_backoff,
                        &mut retry_at,
                        &mut clock_step_pending,
                        tokio::time::Instant::now(),
                        |link| st.set_link(link, sink),
                    ) {
                        tracing::info!(delta_secs, "detected wall-clock jump on heartbeat; resetting Steam CM reconnect backoff");
                    }
                }
                if st.link == Link::Online {
                    if conn.send(emsg::CLIENT_HEARTBEAT, &CMsgClientHeartBeat { send_reply: Some(false) }).is_err() {
                        lost!("the connection is closed");
                    } else if st.last_rx.elapsed() > Duration::from_secs(60) && !st.probing {
                        // Quiet for a minute: make sure the connection still works.
                        st.probing = true;
                        let (c, tx, generation) = (conn.clone(), probe_tx.clone(), st.generation);
                        tokio::spawn(async move {
                            let r = c.call::<_, CPlayerGetGameBadgeLevelsResponse>("Player.GetGameBadgeLevels#1", &CPlayerGetGameBadgeLevelsRequest { appid: Some(0) }).await;
                            let _ = tx.send((generation, matches!(r, Err(net::Error::Timeout | net::Error::Disconnected))));
                        });
                    }
                }
                if st.cache_dirty && st.cache_saved.elapsed() > Duration::from_secs(60) {
                    st.save_cache();
                }
            }
        }
        let _ = &quiet_tx;
    }
}

// Losing one select! turn drops only the borrow. Going offline or leaving
// online() drops the owned future, so a stale attempt cannot run again.
async fn wait_reconnect<F: std::future::Future>(slot: &mut Option<std::pin::Pin<Box<F>>>) -> F::Output {
    match slot {
        Some(attempt) => attempt.await,
        None => std::future::pending().await,
    }
}

#[test]
fn reconnect_survives_other_commands_but_cancels_with_its_session() {
    use std::future::{Future, poll_fn};
    use std::task::{Context, Poll, Waker};
    let mut cx = Context::from_waker(Waker::noop());
    let mut polls = 0;
    let mut slot = Some(Box::pin(poll_fn(|_| {
        polls += 1;
        if polls == 1 { Poll::Pending } else { Poll::Ready(17) }
    })));
    assert!(std::pin::pin!(wait_reconnect(&mut slot)).poll(&mut cx).is_pending());
    assert_eq!(std::pin::pin!(wait_reconnect(&mut slot)).poll(&mut cx), Poll::Ready(17));
    let owner = std::sync::Arc::new(());
    let held = owner.clone();
    let mut pending = Some(Box::pin(async move {
        std::future::pending::<()>().await;
        drop(held);
    }));
    assert!(std::pin::pin!(wait_reconnect(&mut pending)).poll(&mut cx).is_pending());
    pending = None;
    assert_eq!(std::sync::Arc::strong_count(&owner), 1);
    assert!(std::pin::pin!(wait_reconnect(&mut pending)).poll(&mut cx).is_pending());
}

/// Wait until `at` (forever when `None`; the branch is disabled then anyway).
async fn sleep_until(at: Option<tokio::time::Instant>) {
    match at {
        Some(t) => tokio::time::sleep_until(t).await,
        None => std::future::pending().await,
    }
}

fn set_persona(conn: &Connection, s: PersonaState) -> Result<(), Error> {
    conn.send(
        emsg::CLIENT_CHANGE_STATUS,
        &CMsgClientChangeStatus {
            persona_state: Some(s.as_u32()),
            persona_set_by_user: Some(true),
            ..Default::default()
        },
    )?;
    Ok(())
}

/// `ClientGamesPlayedWithDataBlob`: the message Steam's client sends. With the
/// older `ClientGamesPlayed` (742) Steam marks you "In-Game" but shows no game.
const CLIENT_GAMES_PLAYED_WITH_DATA_BLOB: u32 = 5410;

fn games_played(conn: &Connection, app: Option<AppId>) -> Result<(), Error> {
    conn.send(
        CLIENT_GAMES_PLAYED_WITH_DATA_BLOB,
        &CMsgClientGamesPlayed {
            games_played: app
                .map(|id| c_msg_client_games_played::GamePlayed {
                    game_id: Some(id as u64),
                    ..Default::default()
                })
                .into_iter()
                .collect(),
            client_os_type: Some(OS_TYPE_WIN11),
            ..Default::default()
        },
    )?;
    Ok(())
}

fn is_individual(id: SteamId) -> bool {
    (id >> 52) & 0xF == 1
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

impl Online {
    /// Returns `Some` when the server ends the session.
    fn handle(
        &mut self,
        p: Packet,
        sink: &Sink,
        apps_tx: &mpsc::UnboundedSender<CatalogReceipt>,
    ) -> Result<Option<Ended>, Error> {
        match p.emsg {
            // EMsgClientPlayingSessionState (9600), authenticated same-account
            // CM notification. This is not Steam Family lender occupancy.
            9600 => {
                let n: proto::CMsgClientPlayingSessionState = p.body()?;
                if self.link == Link::Online {
                    let event = Event::OtherDevicePlaying { owner: self.me, epoch: self.launch_epoch,
                        blocked: n.playing_blocked, app_id: n.playing_app.filter(|id| *id != 0) };
                    self.family_launch.observe_other_device(&event);
                    sink(event);
                }
            }
            emsg::CLIENT_LICENSE_LIST => {
                let list: CMsgClientLicenseList = match p.body() {
                    Ok(list) => list,
                    Err(error) => {
                        // The session logs decode failures without disconnecting.
                        // Retire only this presentation readout, even if an old
                        // catalog worker later completes. Keep original dispatch.
                        self.catalog_retry.personal_packages.clear();
                        self.language_licenses=None;
                        if self.catalog_retry.personal_turn != 0 {
                            sink(Event::CurrentCatalogLicense(crate::CurrentCatalogLicense {
                                owner: self.me, epoch: self.launch_epoch,
                                turn: self.catalog_retry.personal_turn, apps: None,
                            }));
                        }
                        return Err(error.into());
                    }
                };
                // A malformed successful list cannot certify missing licenses.
                let accepted = list.eresult() == eresult::OK
                    && list.licenses.iter().all(|license| license.package_id.is_some());
                let mut key: CatalogKey = list.licenses.iter()
                    .map(|l| (l.package_id(), l.access_token(), l.time_created())).collect();
                key.sort_unstable();
                let personal_packages = if accepted { personal_unrestricted_packages(&list, self.me) }
                    else { Default::default() };
                // Package/token key alone cannot deduplicate a change of the
                // personal license evidence while a resolver is in flight.
                if accepted && self.catalog_worker.is_running(&key)
                    && self.catalog_retry.personal_packages == personal_packages { return Ok(None); }
                self.catalog_worker.cancel();
                self.catalog_retry.reset_for_licenses(accepted.then(|| key.clone()));
                self.catalog_retry.personal_packages = personal_packages;
                self.retire_store_os(sink);
                let turn = self.cache_refresh.begin(accepted);
                self.catalog_retry.personal_turn = turn;
                sink(Event::CurrentCatalogLicense(crate::CurrentCatalogLicense {
                    owner: self.me, epoch: self.launch_epoch, turn, apps: None,
                }));
                self.manual_catalog.retire();
                if accepted {
                    self.manual_catalog.begin(ManualCatalogScope{owner:self.me,generation:self.generation,turn});
                }
                #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
                { self.apps_fresh = false; }
                #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                if self.held.begin_catalog_refresh(&mut self.apps_fresh, &mut self.downloads_restored) {
                    self.publish_held(sink);
                }
                if !accepted {
                    // An error is not an authoritative empty catalog. Keep the
                    // last view and wait for a successful list before restoring.
                    sink(Event::Error("Could not load library".into()));
                    return Ok(None);
                }
                let created: Vec<_> = list.licenses.iter().map(|l| (l.package_id(), l.time_created())).collect();
                let licenses: Vec<(u32, u64)> = list
                    .licenses
                    .iter()
                    .map(|l| (l.package_id(), l.access_token()))
                    .collect();
                sink(Event::Licenses { count: licenses.len() });
                let previous = self.apps.keys().copied().collect();
                let (conn, tx, owner) = (self.conn.clone(), apps_tx.clone(), self.me);
                self.catalog_worker.start(key, async move {
                    let result = pics::resolve(&conn, &licenses, &created, owner, previous, |withdrawn| {
                        let _ = tx.send(CatalogReceipt { owner, turn, update: CatalogUpdate::RetryWithdrawn(withdrawn) });
                    }, |owned,complete| {
                        let _=tx.send(CatalogReceipt{owner,turn,update:CatalogUpdate::ManualMembership{owned,complete}});
                    }).await;
                    let _ = tx.send(CatalogReceipt { owner, turn, update: CatalogUpdate::Resolved(result) });
                });
            }
            emsg::CLIENT_FRIENDS_LIST => {
                let list: CMsgClientFriendsList = p.body()?;
                let prior_voice_friends: Vec<_> = self.friends.iter()
                    .filter_map(|(id, rel)| (*rel == Relationship::Friend).then_some(*id)).collect();
                if !list.bincremental() {
                    self.friends.clear();
                }
                let mut new_ids = Vec::new();
                for f in &list.friends {
                    let id = f.ulfriendid();
                    if !is_individual(id) {
                        continue;
                    }
                    let rel = Relationship::from_u32(f.efriendrelationship());
                    if rel == Relationship::None {
                        self.friends.remove(&id);
                    } else {
                        // A cached name is not a current presence after reconnect.
                        if self.personas.get(&id).is_none_or(|p| p.name.is_empty()
                            || (!list.bincremental() && self.generation != 0 && p.state == PersonaState::Offline)) {
                            new_ids.push(id);
                        }
                        self.friends.insert(id, rel);
                    }
                }
                // Only an authenticated complete list authorizes voice; cached
                // friends from a previous transport never authorize a new call.
                if self.live_social() && !list.bincremental() {
                    self.voice.friends_ready = true;
                }
                if self.live_social() {
                    // Fence asynchronous Hello against any later relationship
                    // update (full or incremental) in this same generation.
                    self.network_privacy_login.observe_roster();
                    self.active_groups.observe_friends(&self.friends, !list.bincremental());
                }
                for id in prior_voice_friends {
                    if self.friends.get(&id) != Some(&Relationship::Friend) {
                        self.voice.revoke_friend(id);
                    }
                }
                sink(Event::Friends(self.friends.iter().map(|(k, v)| (*k, *v)).collect()));
                self.cache_dirty = true;
                if !new_ids.is_empty() {
                    self.conn.send(
                        emsg::CLIENT_REQUEST_FRIEND_DATA,
                        &CMsgClientRequestFriendData {
                            persona_state_requested: Some(PERSONA_FLAGS),
                            friends: new_ids,
                        },
                    )?;
                }
            }
            emsg::CLIENT_PLAYER_NICKNAME_LIST => {
                let list: CMsgClientPlayerNicknameList = p.body()?;
                let removal = list.removal();
                // A replacement list also clears nicknames omitted by Steam.
                let mut touched: std::collections::BTreeSet<SteamId> = if !list.incremental() && !removal {
                    std::mem::take(&mut self.nicknames).into_keys().collect()
                } else {
                    Default::default()
                };
                for n in list.nicknames {
                    let id = n.steamid();
                    touched.insert(id);
                    if removal || n.nickname().is_empty() {
                        self.nicknames.remove(&id);
                    } else {
                        self.nicknames.insert(id, n.nickname().to_string());
                    }
                }
                let mut changed = Vec::new();
                for id in touched {
                    let nick = self.nicknames.get(&id);
                    if self.personas.get(&id).and_then(|p| p.nickname.as_ref()) != nick {
                        let entry = self.personas.entry(id).or_insert_with(|| Persona { steam_id: id, ..Default::default() });
                        entry.nickname = nick.cloned();
                        changed.push(entry.clone());
                    }
                }
                publish_visible_personas(changed, sink);
            }
            emsg::CLIENT_PERSONA_STATE => {
                let msg: CMsgClientPersonaState = p.body()?;
                let mut changed = Vec::new();
                let mut unknown_games = Vec::new();
                for f in msg.friends {
                    let id = f.friendid();
                    let entry = self
                        .personas
                        .entry(id)
                        .or_insert_with(|| Persona { steam_id: id, ..Default::default() });
                    let previous = entry.clone();
                    if let Some(n) = f.player_name {
                        entry.name = n;
                    }
                    if let Some(s) = f.persona_state {
                        entry.state = PersonaState::from_u32(s);
                    }
                    // A friend can switch games using only the 64-bit field.
                    // Never pair the previous app with the new lobby or vice versa.
                    let old_app = entry.game_app_id;
                    let game64 = cfg!(all(target_os = "linux", target_arch = "aarch64")) && f.gameid.is_some();
                    if game64 {
                        entry.game_app_id = None;
                    }
                    if let Some(g) = f.game_played_app_id {
                        entry.game_app_id = (g != 0).then_some(g);
                    }
                    // Some games only fill the 64-bit game id (app id in the low 24 bits).
                    if entry.game_app_id.is_none() {
                        if let Some(gid) = f.gameid.filter(|g| *g != 0) {
                            let app = (gid & 0xFF_FFFF) as AppId;
                            entry.game_app_id = (app != 0 && (gid >> 56) == 0).then_some(app);
                        }
                    }
                    let app_changed = cfg!(all(target_os = "linux", target_arch = "aarch64")) && old_app != entry.game_app_id;
                    if app_changed {
                        entry.game_name = None;
                    }
                    if f.persona_state.is_some() || f.game_played_app_id.is_some() || app_changed
                        || (game64 && (f.game_lobby_id.is_some() || f.game_server_ip.is_some() || !f.rich_presence.is_empty()))
                    {
                        let status = f.rich_presence.iter().find(|kv| kv.key() == "status").map(|kv| kv.value().trim().to_string());
                        if let Some(raw) = status.as_deref().filter(|s| s.starts_with('#')) {
                            entry.rich_status = None;
                            if let Some(app_id) = entry.game_app_id {
                                let params: HashMap<String, String> = f
                                    .rich_presence
                                    .iter()
                                    .map(|kv| (kv.key().to_owned(), kv.value().to_owned()))
                                    .collect();
                                let raw = raw.to_owned();
                                let (conn, cache, sink_rp) = (self.conn.clone(), self.rich_presence.clone(), sink.clone());
                                let language = crate::ipc::preferred_steam_ui_language().unwrap_or("english").to_owned();
                                tokio::spawn(async move {
                                    let tokens = cache.fetch(&conn, app_id, &language).await;
                                    if let Some(tokens) = tokens
                                        && let Some(resolved) = crate::rich_presence::resolve_rich_presence(&raw, &params, &tokens)
                                    {
                                        sink_rp(Event::FriendRichPresence { steam_id: id, app_id, rich_status: resolved });
                                    }
                                });
                            }
                        } else {
                            entry.rich_status = status.filter(|s| !s.is_empty());
                        }
                        // How to join them: server, lobby, or the game's own "connect" line.
                        entry.connect = f.rich_presence.iter().find(|kv| kv.key() == "connect").map(|kv| kv.value().trim().to_string()).filter(|c| !c.is_empty());
                        entry.server = match (f.game_server_ip.unwrap_or(0), f.game_server_port.unwrap_or(0)) {
                            (ip, port) if ip != 0 && port != 0 => Some(format!("{}:{port}", std::net::Ipv4Addr::from(ip))),
                            _ => None,
                        };
                        entry.lobby = f.game_lobby_id.filter(|l| *l != 0);
                        entry.broadcasting = f.broadcast_id.is_some_and(|b| b != 0);
                    }
                    if let Some(nick) = self.nicknames.get(&id) {
                        entry.nickname = Some(nick.clone());
                    }
                    if let Some(app) = entry.game_app_id {
                        if !self.apps.contains_key(&app) && self.names_asked.insert(app) {
                            unknown_games.push(app);
                        }
                    }
                    if let Some(n) = f.game_name {
                        entry.game_name = (!n.is_empty()).then_some(n);
                    }
                    // Presence updates are partial. An explicit logoff/hide supersedes
                    // any game cached from a previous update; an omitted state does not.
                    crate::state::clear_explicit_hidden_game(entry, f.persona_state);
                    if let Some(h) = f.avatar_hash {
                        entry.avatar_hash = Some(hex(&h));
                    }
                    if let Some(t) = f.last_logoff {
                        entry.last_logoff = Some(t as u64);
                    }
                    if id == self.me && !offline::is_ephemeral(self.me) {
                        let (name, avatar) = (entry.name.clone(), entry.avatar_hash.clone());
                        store::update(&self.account, |a| {
                            if !name.is_empty() {
                                a.persona_name = name;
                            }
                            a.avatar_hash = avatar.or(a.avatar_hash.take());
                        });
                    }
                    if !same_visible_persona(&previous, entry) {
                        changed.push(entry.clone());
                    }
                }
                publish_visible_personas(changed, sink);
                self.cache_dirty = true;
                // Names for games friends play that aren't in our library.
                if !unknown_games.is_empty() {
                    let (conn, sink) = (self.conn.clone(), sink.clone());
                    tokio::spawn(async move {
                        if let Ok(names) = pics::names(&conn, &unknown_games).await {
                            sink(Event::AppNames(names));
                        }
                    });
                }
            }
            crate::ipc::EMSG_MMS_LOBBY_DATA
            | crate::ipc::EMSG_MMS_LOBBY_CHAT
            | crate::ipc::EMSG_MMS_USER_JOINED_LOBBY
            | crate::ipc::EMSG_MMS_USER_LEFT_LOBBY
            | crate::ipc::EMSG_MMS_LOBBY_GAME_SERVER_SET
            | crate::ipc::EMSG_P2P_CONNECTION_INFO => {
                // Lobby changes, lobby chat and P2P signals for running games.
                if let Some((app_id, event)) = crate::ipc::game_event(&p) {
                    self.ipc.push(app_id, event);
                }
            }
            crate::ipc::EMSG_GAME_CONNECT_TOKENS => {
                let m: CMsgClientGameConnectTokens = p.body()?;
                self.auth.lock().unwrap().add_tokens(&m);
            }
            crate::ipc::EMSG_AUTH_LIST_ACK => {
                let m: CMsgClientAuthListAck = p.body()?;
                self.auth.lock().unwrap().on_ack(&m);
            }
            crate::ipc::EMSG_TICKET_AUTH_COMPLETE => {
                let m: CMsgClientTicketAuthComplete = p.body()?;
                self.auth.lock().unwrap().on_auth_complete(&m);
            }
            OSK_LIST => {
                let live = self.live_social() && self.account != "demo";
                if let Some(event) = self.osk_read.receive(self.me, self.launch_epoch, live, &p) {
                    sink(event);
                }
            }
            emsg::CLIENT_ACCOUNT_INFO => {
                let info: CMsgClientAccountInfo = p.body()?;
                let name = info.persona_name().to_string();
                if !offline::is_ephemeral(self.me) {
                    store::update(&self.account, |a| a.persona_name = name.clone());
                }
                self.country = info.ip_country().to_string();
                self.cache_dirty = true;
                sink(Event::AccountInfo { persona_name: name, country: info.ip_country().into() });
                // Ask for our own persona so the avatar shows up.
                self.conn.send(
                    emsg::CLIENT_REQUEST_FRIEND_DATA,
                    &CMsgClientRequestFriendData {
                        persona_state_requested: Some(PERSONA_FLAGS),
                        friends: vec![self.me],
                    },
                )?;
            }
            emsg::SERVICE_METHOD => {
                let name = p.header.target_job_name().to_string();
                if self.live_social() && self.account != "demo"
                    && crate::profile_edit::private_apps::list_changed_hint(&p, self.me)
                {
                    self.private_apps.changed_hint();
                } else if matches!(name.as_str(), "SteamNotificationClient.PreferencesUpdated#1" | "SteamNotificationClient.PreferencesUpdated") {
                    let scope = self.notification_preferences_scope();
                    self.notification_preferences.preferences_updated(&p, scope, &self.conn);
                } else if name.starts_with("SteamNotificationClient.NotificationsReceived") {
                    let scope = self.notification_preferences_scope();
                    if self.notification_preferences.receive_push(&p, scope, &self.conn, sink)? {
                        // Even a repeated preview may signal an updated unread
                        // count. Only the readback, not preview dedupe, owns it.
                        self.load_notifications();
                    }
                } else if name.starts_with("FriendMessagesClient.IncomingMessage") {
                    let n: CFriendMessagesIncomingMessageNotification = p.body()?;
                    match n.chat_entry_type() {
                        1 => {
                            // The markup keeps invites (game, lobby, group); the plain text loses them.
                            let parsed = model::chat::parse_message(n.message());
                            let text = if parsed.text.is_empty() && parsed.invite.is_none() && parsed.group_invite.is_none() && parsed.media.is_empty() {
                                n.message_no_bbcode().to_string()
                            } else {
                                parsed.text
                            };
                            sink(Event::Message(model::ChatMessage {
                                friend: n.steamid_friend(),
                                from: if n.local_echo() { self.me } else { n.steamid_friend() },
                                text,
                                time: n.rtime32_server_timestamp() as u64,
                                invite: parsed.invite,
                                group_invite: parsed.group_invite,
                                media: parsed.media,
                            }))
                        }
                        2 => sink(Event::Typing { from: n.steamid_friend() }),
                        _ => {}
                    }
                } else if name.starts_with("FriendMessagesClient.NotifyAckMessageEcho") {
                    let n: CFriendMessagesAckMessageNotification = p.body()?;
                    let friend = n.steamid_partner();
                    if friend != 0 {
                        sink(Event::FriendMessagesAcked { friend, timestamp: n.timestamp() });
                    }
                } else if self.live_social() && self.voice.route(&name, &p, |from| {
                    self.voice.friends_ready && from != 0 && from != self.me && self.friends.get(&from) == Some(&Relationship::Friend)
                        && !matches!(self.persona_state, PersonaState::Invisible | PersonaState::Busy | PersonaState::Offline)
                }) {
                    // V3 recognizes exact methods, including the room rejoin notification.
                    // Unknown/non-voice ChatRoomClient.* still reach chat_groups below.
                } else if name.starts_with("ChatRoomClient.") {
                    crate::chat_groups::handle_notification(&self.conn, self.me, &self.active_groups, &name, &p, sink)?;
                } else if name.starts_with("FamilyGroupsClient.NotifyRunningApps") {
                    let n: proto::webui::CFamilyGroupsClientNotifyRunningAppsNotification = p.body()?;
                    let family_id = n.family_groupid();
                    let apps = n
                        .running_apps
                        .iter()
                        .filter_map(|a| {
                            let app_id = a.appid();
                            if app_id == 0 {
                                return None;
                            }
                            let playing_members = a
                                .playing_members
                                .iter()
                                // Preserve every reported row, including zero member IDs.
                                // The reducer must distinguish malformed from genuinely empty.
                                .map(|m| model::FamilyPlayingMember {
                                    member: m.member_steamid(),
                                    owner: m.owner_steamid(),
                                })
                                .collect();
                            Some(model::FamilyRunningApp { app_id, playing_members })
                        })
                        .collect();
                    (self.family_events.events)(Event::FamilyRunningApps {
                        steam_id: self.me,
                        family_id,
                        apps,
                    });
                } else {
                    sink(Event::Unhandled { emsg: p.emsg, name });
                }
            }
            emsg::CLIENT_EMAIL_ADDR_INFO => {
                let e: CMsgClientEmailAddrInfo = p.body()?;
                sink(Event::Email { address: e.email_address().to_string(), validated: e.email_is_validated() });
            }
            emsg::CLIENT_WALLET_INFO_UPDATE => {
                let w: CMsgClientWalletInfoUpdate = p.body()?;
                let currency = (w.has_wallet() && w.currency() > 0).then_some(w.currency());
                let changed = currency != self.wallet_currency;
                if changed {
                    self.cart.invalidate_review();
                    self.sale_rules.clear();
                    self.wallet_currency = currency;
                    self.quote_events = currency.filter(|c| crate::market::known_currency(*c))
                        .map(|_| login_events::LoginEvents::new(sink));
                }
                if let Some(currency) = currency {
                    let balance = w.balance64.unwrap_or(w.balance() as i64);
                    let pending = w.balance64_delayed.unwrap_or(w.balance_delayed() as i64);
                    sink(Event::Wallet { balance, currency, pending });
                } else {
                    sink(Event::Wallet { balance: 0, currency: 0, pending: 0 });
                }
                if changed {
                    self.inventory_writes.wallet_changed(self.me, sink);
                }
            }
            emsg::CLIENT_LOGGED_OFF => {
                let off: CMsgClientLoggedOff = p.body()?;
                // Maintenance or a busy server: reconnect instead of signing out.
                return Ok(Some(logged_on_cm_end(off.eresult())));
            }
            other => sink(Event::Unhandled { emsg: other, name: emsg::name(other) }),
        }
        Ok(None)
    }

    fn private_app_scope(&self, app_id: AppId) -> Option<crate::profile_edit::private_apps::PrivateAppScope> {
        if !self.live_social() || self.account == "demo" || !self.apps_fresh
            || self.me == 0 || self.launch_epoch == 0 { return None; }
        let (generation, license) = self.language_licenses.as_ref()?;
        if *generation != self.generation || license.owner != self.me
            || license.epoch != self.launch_epoch || license.turn == 0
            || license.turn != self.catalog_retry.personal_turn { return None; }
        let selection = crate::profile_edit::private_apps::PrivateAppSelection::from_catalog(
            self.me, self.launch_epoch, license.turn, app_id, license.apps.as_deref()?,
            |id| self.apps.get(&id),
        )?;
        // The existing transport generation starts at zero; the native
        // scope reserves zero for unknown. This is a checked 1:1 encoding.
        selection.scope(self.generation.checked_add(1)?)
    }

    fn notification_preferences_scope(&self) -> Option<notifications::Scope> {
        notifications::Scope::new(self.me, self.launch_epoch, self.generation,
            self.live_social() && self.account != "demo")
    }

    fn live_social(&self) -> bool {
        social_transport(self.link, self.me, self.conn.steam_id(), self.conn.is_logged_on() && !self.conn.is_closed())
    }

    // Visibility is an independent user setting. Sending never calls set_persona
    // or promotes Offline/Invisible to Online. The transport alone must be live.
    fn may_deliver(&self, recipient: crate::ChatRecipient) -> bool {
        let relationship = match recipient {
            crate::ChatRecipient::Friend(to) => self.friends.get(&to).copied(),
            crate::ChatRecipient::Group { .. } => None,
        };
        self.live_social() && social_recipient(recipient, relationship)
    }

    fn send_message(&self, to: SteamId, text: String, sink: &Sink) {
        if !self.may_deliver(crate::ChatRecipient::Friend(to)) {
            sink(Event::ChatTextUnconfirmed);
            return;
        }
        let (conn, sink, me) = (self.conn.clone(), sink.clone(), self.me);
        tokio::spawn(Self::send_direct_message(conn, sink, me, to, text));
    }

    fn send_chat_attachment(&self, recipient: crate::ChatRecipient, attachment: crate::ChatAttachment, sink: &Sink) {
        use crate::{ChatAttachment, ChatRecipient};
        if !self.may_deliver(recipient) {
            sink(Event::ChatAttachmentFailed("Chat attachment unavailable for this session or recipient.".into()));
            return;
        }
        let (conn, me) = (self.conn.clone(), self.me);
        if matches!(&attachment, ChatAttachment::TradeOfferUrl) {
            let sink = sink.clone();
            tokio::spawn(async move {
                match crate::chat_attachments::trade_offer_url(&conn, me).await {
                    Ok(text) => match recipient {
                        ChatRecipient::Friend(to) => Self::send_direct_message(conn, sink, me, to, text).await,
                        ChatRecipient::Group { group_id, chat_id } => crate::chat_groups::send_message(conn, me, group_id, chat_id, text, sink),
                    },
                    Err(e) => sink(Event::ChatAttachmentFailed(format!("Couldn't get the trade offer URL: {e}"))),
                }
            });
            return;
        }
        let root = self.steam_root.clone();
        self.with_web(sink, move |web, sink| async move {
            let result = async {
                let web = web?;
                let image = tokio::task::spawn_blocking(move || crate::chat_attachments::read_image(attachment, root.as_deref(), me))
                    .await
                    .map_err(|e| e.to_string())??;
                crate::chat_attachments::upload(&web, recipient, image).await
            }.await;
            if let Err(e) = result {
                sink(Event::ChatAttachmentFailed(e));
            }
        });
    }

    async fn send_direct_message(conn: Connection, sink: Sink, me: SteamId, to: SteamId, text: String) {
        if to == 0 || me == 0 || conn.steam_id() != me || !conn.is_logged_on() || conn.is_closed() {
            sink(Event::ChatTextUnconfirmed);
            return;
        }
        let r: Result<CFriendMessagesSendMessageResponse, _> = conn
            .call(
                "FriendMessages.SendMessage#1",
                &CFriendMessagesSendMessageRequest {
                    steamid: Some(to),
                    chat_entry_type: Some(1),
                    message: Some(text.clone()),
                    contains_bbcode: Some(false),
                    ..Default::default()
                },
            )
            .await;
        match r {
            Ok(r) => {
                let parsed = model::chat::parse_message(if r.modified_message().is_empty() { &text } else { r.modified_message() });
                sink(Event::Message(model::ChatMessage {
                    friend: to,
                    from: me,
                    text: parsed.text,
                    time: r.server_timestamp() as u64,
                    invite: parsed.invite,
                    group_invite: parsed.group_invite,
                    media: parsed.media,
                }))
            }
            Err(e) => sink(Event::Error(format!("Message not sent: {e}"))),
        }
    }

    fn download_gameplay(&self) -> bool {
        self.playing.is_some() || !self.download_games.is_empty()
    }

    // Only platforms publishing the authoritative job identity may act on a sleep
    // envelope. Never synthesize a job from an AppId or a manual pause command.
    fn sleep_worker(&self) -> Option<(AppId, u64)> {
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        { self.held.worker() }
        #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
        { None }
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    fn apply_manual_download(&mut self, request: &crate::ManualDownloadRequest, sink: &Sink) {
        use std::sync::atomic::Ordering::Release;
        let Some((app, progress)) = &self.active else { return; };
        let Some(req) = &self.active_req else { return; };
        let app = *app;
        let progress = progress.clone();
        let resume = request.intent.direction == crate::ManualDownloadDirection::Resume;
        let online = self.link == Link::Online;
        let playing = self.download_gameplay();
        let req_app = req.app_id;
        let target = req.target.as_ref();
        let changed = request.consume(self.me, self.launch_epoch, self.held.worker(),
            app, req_app, &progress, || {
                // Never probe storage for a mismatched owner/job or a manual pause.
                (resume && online).then(|| target.ok_or(local::odin_storage::StorageError::ConfirmationRequired)
                    .and_then(|t| t.check(app)))
            }, |storage, paused| {
                self.held.manual_control(app, true);
                self.throttle.manual(resume, playing);
                if !resume {
                    self.auto_paused = false;
                    paused.store(true, Release);
                } else if let Some(result) = storage {
                    self.held.paused = result.err().map(|e| (app, e));
                    if self.held.paused.is_none() {
                        self.held.manual_control(app, false);
                        paused.store(false, Release);
                    }
                } else {
                    // The user's resume is pending connectivity, not a false unpause.
                    self.auto_paused = true;
                }
            });
        if changed { self.save_downloads(sink); }
    }

    fn apply_sleep_transfer(&mut self, grant: &crate::SleepGrant, sink: &Sink) {
        let worker = self.sleep_worker();
        let Some((id, progress)) = &self.active else { return };
        if *id != grant.request.app || !self.active_req.as_ref().is_some_and(|r| r.app_id == *id)
            || !grant.request.matches(self.me, worker) { return; }
        let blocked = progress.cancel.load(std::sync::atomic::Ordering::Acquire)
            || progress.ended.load(std::sync::atomic::Ordering::Acquire)
            || matches!(progress.phase(), depot::Phase::Finishing | depot::Phase::Done);
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        let blocked = blocked || self.held.manually_paused(*id) || self.held.paused_for_game(*id)
            || self.held.paused.is_some_and(|(app, _)| app == *id)
            || crate::odin_install_finish::publishing(progress);
        if self.throttle.accept_sleep(grant, self.me, worker, blocked, &progress.paused) {
            self.refresh_active_throttle(sink);
            self.save_downloads(sink);
        }
    }

    fn refresh_active_throttle(&mut self, sink: &Sink) {
        let playing = self.download_gameplay();
        let Some((id, p)) = &self.active else { return };
        let id = *id;
        if !self.active_req.as_ref().is_some_and(|req| req.app_id == id)
            || p.cancel.load(std::sync::atomic::Ordering::Acquire)
            || p.ended.load(std::sync::atomic::Ordering::Acquire)
            || matches!(p.phase(), depot::Phase::Finishing | depot::Phase::Done) { return; }
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        if (!self.auto_paused && self.held.manually_paused(id)) || self.held.paused.is_some_and(|(held, _)| held == id) {
            self.throttle.owns_pause = false;
            p.limit_kbps.store(crate::download::speed_limit_kbps(), std::sync::atomic::Ordering::Release);
            return;
        }
        if self.throttle.owns_sleep() {
            // Connectivity and gameplay cannot release a sleep pause. A wake
            // received offline stays pending until its exact worker is eligible.
            let worker = self.sleep_worker();
            if self.link != Link::Online || !self.throttle.pending_wake_is_current(self.me, worker)
                || !self.throttle.sleep_policy_allows(playing, crate::download::per_game_gameplay_throttle(id)) {
                return;
            }
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            {
                if crate::odin_install_finish::publishing(p) { return; }
                let check = self.active_req.as_ref().and_then(|r| r.target.as_ref())
                    .ok_or(local::odin_storage::StorageError::ConfirmationRequired)
                    .and_then(|t| t.check(id));
                if let Err(error) = check {
                    self.held.paused = Some((id, error));
                    self.throttle.forget_sleep();
                    self.save_downloads(sink);
                    return;
                }
            }
            if self.throttle.release_sleep(self.me, worker, true, &p.paused) {
                self.auto_paused = false;
                self.save_downloads(sink);
            }
            return;
        }
        let was_owned = self.throttle.owns_pause;
        let online = self.link == Link::Online;
        let per_game = crate::download::per_game_gameplay_throttle(id);
        if self.throttle.apply(p, playing, per_game,
            self.auto_paused, online)
        {
            self.auto_paused = false;
            self.resume_download(id, sink);
        } else if self.throttle.owns_pause {
            // Reconnect may not independently release a gameplay-owned pause.
            self.auto_paused = false;
            if !was_owned {
                #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                if let Some((worker, job)) = self.held.worker()
                    && worker == id && let Some(game) = self.playing.or_else(|| self.download_games.iter().next().copied()) {
                    // Publish the reason only after this specific worker claimed the pause.
                    self.held.game_pause(job, game, true, false);
                }
                self.save_downloads(sink);
            }
        }
    }

    fn language_authorized(&self, r:&crate::game_language::ContentRequest) -> bool {
        let p=&r.plan;
        r.live() && self.link==Link::Online && self.me!=0 && self.me==p.owner && self.launch_epoch==p.login_epoch
            && self.conn.steam_id()==self.me && self.conn.is_logged_on() && !self.conn.is_closed()
            && self.apps_fresh && self.language_licenses.as_ref().is_some_and(|(generation,license)|
                *generation==self.generation && license.owner==p.owner && license.epoch==p.login_epoch
                && license.turn!=0 && license.turn==self.catalog_retry.personal_turn
                && license.apps.as_ref().is_some_and(|apps|apps.contains(&p.app_id)))
            && self.apps.get(&p.app_id).is_some_and(|app|r.catalog_matches(app))
    }

    fn frozen_dlc_catalog_current(&self, plan: &crate::download::FrozenDlcPlan,
        req: &crate::download::InstallRequest) -> bool {
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        {
            let Some(app) = self.apps.get(&plan.app_id) else { return false };
            let Some(target) = req.target.as_ref() else { return false };
            let owned = self.apps.keys().copied().collect::<HashSet<_>>();
            let source = plan.depot_manifests.iter().map(|(id,_)|*id).collect::<HashSet<_>>();
            let resolved = crate::download::pick_depots(app, &owned, req, &source).into_iter()
                .map(|d| d.manifest(&req.branch).map(|(gid,_)|(d.id,gid))).collect::<Option<Vec<_>>>();
            self.apps_fresh && self.held.catalog_ready && owned.contains(&plan.app_id)
                && req.add_dlc.iter().all(|id| owned.contains(id))
                && target.release.as_ref().is_some_and(|release| self.held.release(req, Some(app)).as_ref() == Some(release))
                && resolved.is_some_and(|resolved| plan.matches_target(&resolved))
        }
        #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
        { let _ = (plan,req); false }
    }

    fn revoke_frozen_dlc(&mut self, sink: &Sink) {
        let Some(review) = self.frozen_dlc_active.as_mut() else { return };
        // Once publication has irreversibly begun, do not fake rollback.
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        if let Some((id, p)) = &self.active && *id == review.plan.app_id
            && !crate::odin_install_finish::cancel_transfer(p) {
            return;
        }
        review.live.store(false, std::sync::atomic::Ordering::Release);
        review.report(false, sink);
    }

    fn cancel_download(&mut self, app_id: AppId, sink: &Sink) {
        if self.frozen_dlc_active.as_ref().is_some_and(|r| r.plan.app_id == app_id) {
            self.revoke_frozen_dlc(sink);
            return;
        }
        if self.active.as_ref().is_some_and(|(id, _)| *id == app_id) { self.throttle.forget_sleep(); }
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        if let Some((id, progress)) = &self.active
            && *id == app_id && self.active_req.as_ref().is_some_and(|req| req.app_id == app_id)
            && !crate::odin_install_finish::cancel_transfer(progress)
        {
            return;
        }
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        if let Some(req) = self.active_req.iter().chain(self.queue.iter()).find(|r| r.app_id == app_id) {
            self.held.dismiss(req);
            self.held.manual_control(app_id, false);
            if self.held.paused.is_some_and(|(id, _)| id == app_id) { self.held.paused = None; }
        }
        self.queue.retain(|q| q.app_id != app_id);
        self.manual_requests.remove(&app_id);
        self.free_tools.forget(app_id);
        self.manual_catalog.cancel(app_id);
        #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
        self.restored_paused.remove(&app_id);
        #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
        self.with_progress(app_id, |p| p.cancel.store(true, std::sync::atomic::Ordering::Relaxed));
        if self.active_req.as_ref().is_some_and(|r| r.app_id == app_id) {
            self.active_req = None;
        }
        self.save_downloads(sink);
        sink(Event::DownloadQueue(self.queue.iter().map(|q| q.app_id).collect()));
    }

    fn resume_download(&mut self, app_id: AppId, _sink: &Sink) {
        #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
        if self.link != Link::Online {
            self.auto_paused = true;
            self.save_downloads(_sink);
            return;
        }
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        {
            let Some(req) = self.active_req.as_ref().filter(|r| r.app_id == app_id) else { return };
            if self.active.as_ref().is_some_and(|(id, p)| *id == app_id && crate::odin_install_finish::publishing(p)) {
                return;
            }
            self.held.manual_control(app_id, true);
            if self.link != Link::Online {
                // Keep the worker paused until reconnection, unless a later
                // user pause supersedes this resume request.
                self.auto_paused = true;
                self.save_downloads(_sink);
                return;
            }
            let result = req.target.as_ref().ok_or(local::odin_storage::StorageError::ConfirmationRequired)
                .and_then(|t| t.check(app_id));
            self.held.paused = result.err().map(|e| (app_id, e));
            if self.held.paused.is_some() {
                self.save_downloads(_sink);
                return;
            }
            self.held.manual_control(app_id, false);
        }
        self.with_progress(app_id, |p| p.paused.store(false, std::sync::atomic::Ordering::Relaxed));
        self.save_downloads(_sink);
    }

    fn with_progress(&self, app_id: AppId, f: impl FnOnce(&depot::Progress)) {
        if let Some((id, p)) = &self.active {
            if *id == app_id {
                f(p);
            }
        }
    }

    fn free_tool_candidate(&self,id:AppId)->bool {
        self.manual_requests.contains(&id) && self.free_tools.clicks.contains(&id)
            && self.me!=0 && self.link==Link::Online && self.conn.steam_id()==self.me
            && self.conn.is_logged_on() && !self.conn.is_closed()
            && self.queue.iter().any(|r|r.app_id==id)
            && if self.apps_fresh {!self.apps.contains_key(&id)} else {
                self.manual_catalog.current(self.me,self.generation,self.link)
                    && self.manual_catalog.membership.as_ref().is_some_and(|m|!m.owned.contains(&id))
            }
    }

    fn prepare_free_tools(&mut self) {
        // Positive current membership makes even an acknowledged/pending
        // request irrelevant. The normal catalog still validates depots.
        let claimed:Vec<_>=self.free_tools.active.keys().copied().filter(|id|
            (self.apps_fresh && self.apps.contains_key(id)) ||
            (self.manual_catalog.current(self.me,self.generation,self.link) &&
                self.manual_catalog.membership.as_ref().is_some_and(|m|m.owned.contains(id)))).collect();
        for id in claimed {
            if !self.free_tools.required.contains(&(self.me,id)) {self.free_tools.forget(id);}
        }
        let candidates:Vec<_>=self.free_tools.clicks.iter().copied()
            .filter(|id|!self.free_tools.attempted.contains(&(self.me,*id)) && self.free_tool_candidate(*id)).collect();
        for app_id in candidates {
            let ticket=FreeToolTicket{owner:self.me,generation:self.generation,app_id};
            if !self.free_tools.begin(ticket){continue;}
            let conn=self.conn.clone();let tx=self.free_tool_tx.clone();
            tokio::spawn(async move {
                let metadata=tokio::time::timeout(Duration::from_secs(30),
                    pics::targeted_download_app(&conn,ticket.owner,app_id)).await.ok().flatten();
                let _=tx.send(FreeToolEvent::Metadata(ticket,metadata));
            });
        }
    }

    fn on_free_tool_event(&mut self,event:FreeToolEvent) {
        let t=match &event {FreeToolEvent::Metadata(t,_)|FreeToolEvent::Reply(t,_)|FreeToolEvent::Timeout(t)=>*t};
        if t.owner!=self.me || t.generation!=self.generation {return;}
        match event {
            FreeToolEvent::Metadata(_,app)=>{
                if !self.free_tools.at(t,FreeToolStage::Metadata){return;}
                if !self.free_tool_candidate(t.app_id){self.free_tools.forget(t.app_id);return;}
                let Some(permit)=self.free_tools.offer(t,app.as_ref()) else{return;};
                let (conn,tx)=(self.conn.clone(),self.free_tool_tx.clone());
                tokio::spawn(async move {
                    if permit.strong_count()==0 || conn.is_closed() || !conn.is_logged_on()
                        || conn.steam_id()!=t.owner {let _=tx.send(FreeToolEvent::Reply(t,false));return;}
                    let ok=matches!(tokio::time::timeout(Duration::from_secs(30),
                        request_free_only(&conn,t.app_id)).await,Ok(Ok(())));
                    let _=tx.send(FreeToolEvent::Reply(t,ok));
                });
            }
            FreeToolEvent::Reply(_,accepted)=>{
                if self.free_tools.reply(t,accepted) {
                    // A grant reply never publishes membership. Bound the wait
                    // for an independently resolved license-list notification.
                    let tx=self.free_tool_tx.clone();
                    tokio::spawn(async move {tokio::time::sleep(Duration::from_secs(60)).await;
                        let _=tx.send(FreeToolEvent::Timeout(t));});
                }
            }
            FreeToolEvent::Timeout(_)=>{
                if self.free_tools.at(t,FreeToolStage::WaitingMembership){self.free_tools.forget(t.app_id);}
            }
        }
    }

    // One targeted full-app request at a time, only for a currently queued
    // explicit manual install, never for a restored/background request.
    // The normal PICS resolver can continue its independent catalog work.
    fn request_manual_appinfo(&mut self) {
        if self.apps_fresh || !self.manual_catalog.current(self.me,self.generation,self.link)
            || self.conn.steam_id()!=self.me || !self.conn.is_logged_on() || self.conn.is_closed() {
            return;
        }
        let manual=&self.manual_requests;
        let verifying=&self.verifying;
        let catalog=&mut self.manual_catalog;
        let Some(ticket)=self.queue.iter()
            .filter(|req|manual.contains(&req.app_id) && !verifying.contains_key(&req.app_id)
                && !self.free_tools.active.contains_key(&req.app_id)
                && !self.free_tools.required.contains(&(self.me,req.app_id))
                && self.queue.iter().filter(|q|q.app_id==req.app_id).count()==1
                && {
                    #[cfg(all(target_os="linux",target_arch="aarch64"))]
                    { !self.held.has(req.app_id) }
                    #[cfg(not(all(target_os="linux",target_arch="aarch64")))]
                    { true }
                })
            .find_map(|req|catalog.request(req)) else{return;};
        let Some(request) = catalog.pending_request(ticket).cloned() else { return; };
        let (conn,tx)=(self.conn.clone(),self.manual_app_tx.clone());
        catalog.worker=Some(tokio::spawn(async move {
            // Bounded per-queue-request, no persistent polling or public-info
            // fallback. Future catalog turns can admit a new attempt.
            let connected=|| !conn.is_closed() && conn.is_logged_on() && conn.steam_id()==ticket.scope.owner;
            let outcome = fetch_manual_appinfo(&request, connected,
                || pics::targeted_download_app(&conn,ticket.scope.owner,ticket.app_id),
                Duration::from_secs(1)).await;
            let _=tx.send(ManualAppReceipt{ticket,outcome});
        }));
    }

    // Complete only the exact authenticated, live worker and manual request.
    // The regular held row exposes a recoverable failure, not download
    // progress, storage approval, ownership or an automatic retry capability.
    fn finish_manual_appinfo(&mut self,receipt:ManualAppReceipt,sink:&Sink)->bool {
        let ticket=receipt.ticket;
        let id=ticket.app_id;
        let connected=self.conn.steam_id()==self.me && self.conn.is_logged_on() && !self.conn.is_closed();
        if !connected || !self.manual_catalog.current(self.me,self.generation,self.link)
            || self.apps_fresh || self.manual_catalog.pending_request(ticket).is_none() {return false;}
        let index=self.manual_catalog.receipt_index(ticket,self.me,self.generation,self.link,
            connected,self.apps_fresh,&self.manual_requests,&self.queue);
        let Some(index)=index.filter(|_| !self.verifying.contains_key(&id)
            && !self.free_tools.active.contains_key(&id)
            && !self.free_tools.required.contains(&(self.me,id))
            && !self.active.as_ref().is_some_and(|(active,_)|*active==id)
            && !self.active_req.as_ref().is_some_and(|r|r.app_id==id)) else {
            // Only this exact ticket is still pending. Discard its evidence,
            // never remove another row or a newer receipt. A legitimate
            // replacement can receive its own bounded metadata request.
            // Don't run pump/queue-removal logic on an invalid receipt.
            self.manual_catalog.cancel(id);
            if self.active.is_none() && self.active_req.is_none(){self.request_manual_appinfo();}
            return false;
        };
        match self.manual_catalog.finish_outcome(ticket,receipt.outcome) {
            Some(ManualAppCompletion::Metadata)=>true,
            Some(ManualAppCompletion::Interrupted)|None=>{
                // No terminal claim, no queue or persistent state changes.
                // Disconnect/scope retirement may safely permit another turn.
                false
            }
            Some(ManualAppCompletion::Exhausted(failure))=>{
                // Recheck the shared transport immediately before mutating
                // durable queue state; the connection can close concurrently.
                if self.conn.is_closed() || !self.conn.is_logged_on() || self.conn.steam_id()!=self.me {return false;}
                tracing::warn!(app_id=id,reason=?failure,"manual app metadata request exhausted bounded attempts");
                #[cfg(all(target_os="linux",target_arch="aarch64"))]
                if self.held.has(id) {
                    // Pre-existing held/skip review owns its own identity.
                    // Never synthesize an ambiguous duplicate held row.
                    return false;
                }
                let Some(req)=self.queue.remove(index) else{return false;};
                self.manual_requests.remove(&id);
                self.free_tools.forget(id);
                self.manual_catalog.cancel(id);
                #[cfg(all(target_os="linux",target_arch="aarch64"))]
                hold_manual_metadata_failure(&mut self.held,req,MANUAL_METADATA_FAILURE_MESSAGE);
                #[cfg(not(all(target_os="linux",target_arch="aarch64")))]
                {
                    let _=req;
                    sink(Event::DownloadFinished{app_id:id,result:Err(MANUAL_METADATA_FAILURE_MESSAGE.into())});
                }
                self.save_downloads(sink);
                // Explicit publication immediately, even if another worker is
                // active; pump remains the sole normal dispatch path.
                sink(Event::DownloadQueue(self.queue.iter().map(|q|q.app_id).collect()));
                true
            }
        }
    }

    // A complete, current license membership can settle a missing manual app
    // even when unrelated app metadata is still sparse. Do not strand it in
    // Queued or pretend public info bestowed ownership.
    fn retire_unowned_manual_requests(&mut self,sink:&Sink) {
        let membership=self.manual_catalog.membership.as_ref().filter(|p|p.complete
            && self.manual_catalog.current(self.me,self.generation,self.link));
        let denied:HashSet<_>=self.queue.iter().filter(|r|!self.free_tools.active.contains_key(&r.app_id)
            && (self.free_tools.required.contains(&(self.me,r.app_id)) ||
                self.manual_requests.contains(&r.app_id) && membership.is_some_and(|m|!m.owned.contains(&r.app_id))))
            .map(|r|r.app_id).collect();
        if denied.is_empty(){return;}
        let mut old=std::mem::take(&mut self.queue);
        while let Some(req)=old.pop_front(){
            if !denied.contains(&req.app_id){self.queue.push_back(req);continue;}
            self.manual_requests.remove(&req.app_id);
            self.manual_catalog.cancel(req.app_id);
            #[cfg(all(target_os="linux",target_arch="aarch64"))]
            self.held.hold(req,crate::download::held::Reason::NotReady);
            #[cfg(not(all(target_os="linux",target_arch="aarch64")))]
            sink(Event::DownloadFinished{app_id:req.app_id,result:Err("This game is not in the current owned license inventory.".into())});
        }
        self.save_downloads(sink);
    }

    /// Start the next queued download if nothing is running.
    fn pump(&mut self, sink: &Sink, done: &mpsc::UnboundedSender<DownloadTerminal>) {
        // The queue is reported after the next game leaves it, so the one
        // that's downloading isn't also listed as "queued".
        if self.active.is_some() || self.link != Link::Online {
            sink(Event::DownloadQueue(self.queue.iter().map(|q| q.app_id).collect()));
            return;
        }
        self.prepare_free_tools();
        let fresh=self.apps_fresh;
        let current=self.manual_catalog.current(self.me,self.generation,self.link)
            && self.conn.steam_id()==self.me && self.conn.is_logged_on() && !self.conn.is_closed();
        self.retire_unowned_manual_requests(sink);
        if !fresh && current {
            self.request_manual_appinfo();
        }
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        let (req,app,owned)=loop {
            let index = self.queue.iter().position(|req| {
                let app = if fresh { self.apps.get(&req.app_id) }
                    else { self.manual_catalog.ready(req).map(|(app, _)| app) };
                !self.free_tools.active.contains_key(&req.app_id)
                    && download_candidate_ready(false,Link::Online,fresh,self.manual_requests.contains(&req.app_id),
                        current && self.manual_catalog.ready(req).is_some(),false)
                    && app.is_none_or(|app| !cloud_policy::CopyUse::busy(&Self::download_copy(req, app)))
            });
            let Some(mut req) = index.and_then(|i| self.queue.remove(i)) else {
                sink(Event::DownloadQueue(self.queue.iter().map(|q|q.app_id).collect()));
                return;
            };
            let reason=if fresh {
                if let Some(app)=self.apps.get(&req.app_id) {
                    if self.held.dispatch(&mut req,app) {
                        break (req,app.clone(),self.apps.keys().copied().collect::<HashSet<_>>());
                    }
                    crate::download::held::Reason::ReleaseChanged
                }else{crate::download::held::Reason::NotReady}
            }else if current && self.manual_requests.contains(&req.app_id) {
                if let Some((app,owned))=self.manual_catalog.ready(&req) {
                    // No global readiness override, no storage review or
                    // dismissed-release retry minted from a metadata reply.
                    if self.held.dispatch_manual_current(&mut req,app) {
                        break (req,app.clone(),owned.clone());
                    }
                    crate::download::held::Reason::ReleaseChanged
                }else{crate::download::held::Reason::NotReady}
            }else{crate::download::held::Reason::NotReady};
            self.manual_requests.remove(&req.app_id);
            self.manual_catalog.cancel(req.app_id);
            self.held.hold(req,reason);
            self.save_downloads(sink);
        };
        #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
        let (req,app,owned)={
            let next=self.queue.iter().position(|req|
                !self.free_tools.active.contains_key(&req.app_id) && download_candidate_ready(false,Link::Online,fresh,self.manual_requests.contains(&req.app_id),
                    current && self.manual_catalog.ready(req).is_some(),self.verifying.contains_key(&req.app_id)))
                .and_then(|index|self.queue.remove(index));
            sink(Event::DownloadQueue(self.queue.iter().map(|q|q.app_id).collect()));
            let Some(req)=next else{return;};
            let snapshot=if fresh {
                self.apps.get(&req.app_id).cloned().map(|app|(app,self.apps.keys().copied().collect::<HashSet<_>>()))
            }else if current && self.manual_requests.contains(&req.app_id) {
                self.manual_catalog.ready(&req).map(|(app,owned)|(app.clone(),owned.clone()))
            }else{None};
            let Some((app,owned))=snapshot else{
                self.manual_requests.remove(&req.app_id);
                self.manual_catalog.cancel(req.app_id);
                let _=done.send((req.app_id,None,Err("Your library is still loading. Try again in a moment.".into())));
                return;
            };
            (req,app,owned)
        };
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        sink(Event::DownloadQueue(self.queue.iter().map(|q| q.app_id).collect()));
        self.start_tracked_download(req, app, owned, sink, done, None);
    }

    fn start_tracked_download(&mut self, req: crate::download::InstallRequest,
        app: OwnedApp, owned: HashSet<AppId>, sink: &Sink,
        done: &mpsc::UnboundedSender<DownloadTerminal>,
        frozen: Option<crate::download::FrozenDlcWorker>) {
        let app_id = req.app_id;
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        let files = {
            let dest = Self::download_copy(&req, &app);
            let Some(files) = self.claim_copy(app_id, &dest) else {
                if frozen.is_some() {
                    // The admission owned the review, but no original worker or
                    // terminal transfer receipt exists for this rejection.
                    if let Some(mut review) = self.frozen_dlc_active.take() {
                        review.live.store(false, std::sync::atomic::Ordering::Release);
                        review.report(false, sink);
                    }
                } else {
                    // Contention after selection is not a download failure.
                    self.queue.push_front(req);
                    sink(Event::DownloadQueue(self.queue.iter().map(|q| q.app_id).collect()));
                    self.save_downloads(sink);
                }
                return;
            };
            self.active_copy = Some(files.clone());
            files
        };
        // A consumed manual receipt is tied to this one queued request.
        self.free_tools.forget(app_id);
        let _manual=self.manual_requests.remove(&app_id) || frozen.is_some();
        self.manual_catalog.cancel(app_id);
        self.active_req = Some(req.clone());
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        self.save_downloads(sink);
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        let dest = Self::download_copy(&req, &app);
        #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
        let dest = req.library.join("steamapps").join("common").join(if app.install_dir.is_empty() { &app.name } else { &app.install_dir });
        let progress = std::sync::Arc::new(depot::Progress::default());
        progress.limit_kbps.store(crate::download::speed_limit_kbps(), std::sync::atomic::Ordering::Release);
        progress.concurrency.store(self.concurrency, std::sync::atomic::Ordering::Relaxed);
        self.throttle = Default::default();
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        { self.throttle.priority = _manual; }
        #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
        if self.restored_paused.remove(&app_id) {
            // Persisted pauses require explicit user recovery. A connectivity
            // or gameplay transition must not promote this to a sleep ticket.
            self.throttle.manual(false, false);
            progress.paused.store(true, std::sync::atomic::Ordering::Release);
        }
        self.active = Some((app_id, progress.clone()));
        self.refresh_active_throttle(sink);
        let (conn_rx, cell, me, done, sink2) = (self.conn_tx.subscribe(), self.download_cell.unwrap_or(self.cell_id), self.me, done.clone(), sink.clone());
        let host = self.download_host.clone();

        // Progress ticker: speed over a sliding window, ~2 updates per second.
        let (p2, sink3) = (progress.clone(), sink.clone());
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        let session = done.clone();
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        let final_dest = dest.clone();
        // Both tasks retain the exact destination chosen for this worker.
        let ticker_dest = dest.clone();
        let _ticker = tokio::spawn(async move {
            // (time, bytes from the network, bytes on disk)
            let mut samples: std::collections::VecDeque<(std::time::Instant, u64, u64)> = Default::default();
            loop {
                tokio::time::sleep(Duration::from_millis(500)).await;
                let now = std::time::Instant::now();
                let net = p2.downloaded.load(std::sync::atomic::Ordering::Relaxed);
                // Real writes only: files found complete aren't disk activity.
                let disk = p2.written.load(std::sync::atomic::Ordering::Relaxed);
                samples.push_back((now, net, disk));
                while samples.len() > 10 {
                    samples.pop_front();
                }
                let (speed, disk_speed) = match (samples.front(), samples.back()) {
                    (Some(a), Some(b)) if b.0 > a.0 => {
                        let secs = (b.0 - a.0).as_secs_f64();
                        ((b.1.saturating_sub(a.1) as f64 / secs) as u64, (b.2.saturating_sub(a.2) as f64 / secs) as u64)
                    }
                    _ => (0, 0),
                };
                // Checked before sending: once a download has ended (failed
                // included), a late "Downloading" tick must not cover the result.
                if p2.ended.load(std::sync::atomic::Ordering::Relaxed) {
                    break;
                }
                let mut status = crate::download::sampled_status(app_id, &p2, speed, disk_speed);
                status.install_dir = Some(ticker_dest.clone());
                #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                if session.is_closed() { break; }
                #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                crate::odin_install_finish::pending(&mut status);
                sink3(Event::Download(status));
                if p2.phase() == depot::Phase::Done || p2.cancel.load(std::sync::atomic::Ordering::Relaxed) {
                    break;
                }
            }
        });
        tokio::spawn(async move {
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            let _files = files; // the worker and actor each retain the exact reservation
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            if !_files.matches(&dest) {
                progress.ended.store(true, std::sync::atomic::Ordering::Release);
                _ticker.abort();
                let _ = done.send((app_id, Some(progress), Err(cloud_policy::COPY_BUSY.into())));
                return;
            }
            let ended = progress.clone();
            let task = crate::download::run_tracked_frozen(conn_rx, app, owned, req, cell, host, me, progress, frozen);
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            let result = {
                tokio::pin!(task);
                tokio::select! {
                    biased;
                    _ = done.closed() => {
                        // A login ended. Never send user cancellation here:
                        // cancellation removes files. Once finalization has
                        // begun, finish the manifest commit under the lock.
                        if matches!(ended.phase(), depot::Phase::Finishing | depot::Phase::Done) {
                            task.await
                        } else {
                            ended.ended.store(true, std::sync::atomic::Ordering::Relaxed);
                            _ticker.abort();
                            return;
                        }
                    }
                    result = &mut task => result,
                }
            };
            #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
            let result = task.await;
            ended.ended.store(true, std::sync::atomic::Ordering::Relaxed);
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            {
                _ticker.abort();
                let _ = _ticker.await;
                if !done.is_closed() {
                    let mut status = crate::download::status(app_id, &ended, 0);
                    status.install_dir = Some(final_dest);
                    let reused = result.as_ref().map_or(0, |r| r.reused_bytes);
                    sink2(Event::Download(crate::odin_install_finish::last(status, reused)));
                }
            }
            let msg = result.map(|r| {
                format!(
                    "{} MB downloaded, {} MB reused, {} files unchanged",
                    r.downloaded_bytes / 1_048_576,
                    r.reused_bytes / 1_048_576,
                    r.skipped
                )
            });
            if let Err(e) = &msg {
                tracing::warn!("download {app_id} failed: {e}");
            }
            let _ = sink2;
            let _ = done.send((app_id, Some(ended), msg));
        });
    }

    fn reconnect_wake_enabled(&self) -> bool {
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        { self.link == Link::Online && self.auto_downloads && self.apps_fresh && self.held.catalog_ready
            && !self.held.unsaved && !self.held.damaged && !self.held.unreadable
            && self.active.is_none() && self.queue.is_empty() && self.held.has_reconnect_wake() }
        #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
        { false }
    }


    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    fn apply_checked_download_reorder(
        &mut self, request: &crate::DownloadReorderRequest, sink: &Sink,
    ) -> crate::DownloadReorderOutcome {
        use crate::{DownloadReorderOutcome as Outcome, DownloadReorderWitness};
        let queue: Vec<_> = self.queue.iter().map(|q| q.app_id).collect();
        let Some(current) = DownloadReorderWitness::actor_snapshot(
            self.me, self.launch_epoch, self.link, &self.held, &queue,
            self.active.as_ref().map(|(id, _)| *id),
            self.active_req.as_ref().map(|req| req.app_id),
        ) else { return Outcome::Unavailable; };
        // No awaits between actor snapshot, compare, mutation and revision
        // retirement. Even same-set ABA gets a new held queue revision.
        let Some(swaps) = request.witness.move_swaps(&current, request.moved, request.target)
            else { return Outcome::Stale; };
        for (left, right) in swaps { self.queue.swap(left, right); }
        self.save_downloads(sink);
        sink(Event::DownloadQueue(self.queue.iter().map(|q| q.app_id).collect()));
        Outcome::Applied
    }

    /// Unfinished downloads (running first, then the queue), per account.
    fn downloads_path(&self) -> std::path::PathBuf {
        store::qa_transfer_dir().unwrap_or_else(store::config_dir).join(format!("downloads-{}.json", self.me))
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    fn publish_held(&self, sink: &Sink) {
        sink(Event::HeldDownloads { owner: self.me, state: self.held.clone() });
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    fn held_persisted_pause(&self) -> bool {
        self.active.as_ref().is_some_and(|(id, p)| self.held.manually_paused(*id)
            || (!self.auto_paused && !self.throttle.owns_pause && !self.throttle.owns_sleep() && !self.held.paused_for_game(*id)
                && p.paused.load(std::sync::atomic::Ordering::Relaxed)))
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    fn persist_held(&self) -> std::io::Result<()> {
        let legacy_active = if self.frozen_dlc_active.is_some() { None } else { self.active_req.as_ref() };
        let bytes = self.held.encode(legacy_active, self.held_persisted_pause(), &self.queue)?;
        store::write_transfer(&self.downloads_path(), &bytes)
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    fn save_downloads(&mut self, sink: &Sink) {
        self.held.refresh_queue_revision();
        self.held.unsaved = self.persist_held().is_err();
        self.publish_held(sink);
    }

    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
    fn save_downloads(&self, _sink: &Sink) {
        let paused = self.active.as_ref().is_some_and(|(_, p)| {
            !self.auto_paused && !self.throttle.owns_pause && p.paused.load(std::sync::atomic::Ordering::Relaxed)
        });
        let path = self.downloads_path();
        if self.active_req.is_none() && self.queue.is_empty() {
            let _ = std::fs::remove_file(&path);
        } else if let Ok(bytes) = crate::download::encode_persisted_queue(&self.active_req.iter()
            .map(|req| (req, paused))
            .chain(self.queue.iter().map(|req| (req, self.restored_paused.contains(&req.app_id))))
            .map(|(req, paused)| crate::download::PersistedDownload { request: req.clone(), paused,
                paused_failure: false, pause_error: None }).collect::<Vec<_>>()) {
            if let Err(e) = store::write_private(&path, &bytes) {
                tracing::warn!("couldn't save {}: {e}", path.display());
            }
        }
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    fn restore_downloads(&mut self, sink: &Sink, done: &mpsc::UnboundedSender<DownloadTerminal>) {
        if !self.auto_downloads || !self.apps_fresh { return; }
        let apps = &self.apps;
        let active = self.active.as_ref().map(|a| a.0);
        let before=self.queue.len();
        self.held.restore(&mut self.queue, |id| apps.contains_key(&id) && active != Some(id));
        for restored in self.queue.iter().skip(before) {
            self.manual_requests.remove(&restored.app_id);self.free_tools.forget(restored.app_id);
        }
        self.pump(sink, done);
        self.save_downloads(sink);
    }

    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
    fn restore_downloads(&mut self, sink: &Sink, done: &mpsc::UnboundedSender<DownloadTerminal>) {
        // With automatic downloads off, don't resume by ourselves on startup;
        // the saved list stays on disk and comes back when they're turned on
        // again (or the player starts the game).
        if !self.auto_downloads {
            tracing::info!("automatic downloads are off; not resuming saved downloads");
            return;
        }
        let Ok(bytes) = std::fs::read(self.downloads_path()) else { return };
        let Some(list) = crate::download::decode_queue(&bytes) else { return };
        for entry in list {
            let req = entry.request;
            let busy = self.active.as_ref().is_some_and(|a| a.0 == req.app_id) || self.queue.iter().any(|q| q.app_id == req.app_id);
            if !busy && self.apps.contains_key(&req.app_id) {
                tracing::info!("resuming the download of {} (paused={})", req.app_id, entry.paused);
                if entry.paused {
                    self.restored_paused.insert(req.app_id);
                }
                self.queue.push_back(req);
            }
        }
        self.pump(sink, done);
        self.save_downloads(sink);
    }

    fn unsubscribe(
        &self, app_id: AppId, file_id: u64, policy: crate::workshop::LocalDeleteConfirmation, sink: &Sink,
    ) {
        let source = std::sync::Arc::downgrade(&self.workshop_events);
        let (conn, sink, root) = (self.conn.clone(), sink.clone(), self.steam_root.clone());
        tokio::spawn(async move {
            let r: Result<CPublishedFileUnsubscribeResponse, _> = conn
                .call(
                    "PublishedFile.Unsubscribe#1",
                    &CPublishedFileUnsubscribeRequest { publishedfileid: Some(file_id), list_type: Some(1), appid: Some(app_id as i32), notify_client: Some(true) },
                )
                .await;
            let receipt = finish_workshop_unsubscribe(
                r.map(|_| ()).map_err(|e| e.to_string()), app_id, file_id, policy,
                move || source.strong_count() != 0,
                move || {
                    let found = local::load(root).ok()?;
                    unambiguous_workshop_library(found.games.into_iter()
                        .filter(|g| g.app_id == app_id)
                        .map(|g| g.library))
                },
            ).await;
            sink(receipt);
        });
    }

    #[allow(clippy::too_many_arguments)]
    fn workshop_query(&self, caller: WorkshopQueryCaller, request_id: u64, language: String, app_id: AppId, query_type: u32, page: u32, search: String, days: u32, tags: Vec<String>, sink: &Sink) {
        let (conn, sink, me) = (self.conn.clone(), sink.clone(), self.me);
        tokio::spawn(async move {
            if crate::workshop::is_subscribed_query(query_type) {
                let req = CPublishedFileGetUserFilesRequest {
                    steamid: Some(me),
                    appid: Some(app_id),
                    page: Some(page.max(1)),
                    numperpage: Some(30),
                    r#type: Some("mysubscriptions".into()),
                    ids_only: Some(false),
                    return_previews: Some(true),
                    return_short_description: Some(true),
                    return_vote_data: Some(true),
                    return_tags: Some(true),
                    language: Some(crate::hub::language_id(&language)),
                    ..Default::default()
                };
                match conn.call::<_, CPublishedFileGetUserFilesResponse>("PublishedFile.GetUserFiles#1", &req).await {
                    Ok(r) => {
                        let raw_items: Vec<model::WorkshopEntry> = r
                            .publishedfiledetails
                            .iter()
                            .filter(|d| d.result() == 1 && !d.banned())
                            .map(workshop_entry_from_detail)
                            .collect();
                        let (items, total) = filter_subscribed_workshop_entries(raw_items, r.total() as u64, &search);
                        sink(Event::WorkshopResults { request_id, total, items });
                    }
                    Err(e) => sink(caller.failure(request_id, e.to_string())),
                }
                return;
            }
            let req = CPublishedFileQueryFilesRequest {
                query_type: Some(if search.trim().is_empty() { query_type } else { 12 }),
                page: Some(page.max(1)),
                numperpage: Some(30),
                creator_appid: Some(app_id),
                appid: Some(app_id),
                search_text: Some(search).filter(|s| !s.trim().is_empty()),
                days: Some(days).filter(|d| *d > 0),
                return_previews: Some(true),
                return_short_description: Some(true),
                return_vote_data: Some(true),
                return_tags: Some(true),
                language: Some(crate::hub::language_id(&language)),
                requiredtags: tags,
                match_all_tags: Some(true),
                ..Default::default()
            };
            match conn.call::<_, CPublishedFileQueryFilesResponse>("PublishedFile.QueryFiles#1", &req).await {
                Ok(r) => {
                    let items = r
                        .publishedfiledetails
                        .iter()
                        .map(workshop_entry_from_detail)
                        .collect();
                    sink(Event::WorkshopResults { request_id, total: r.total() as u64, items });
                }
                Err(e) => sink(caller.failure(request_id, e.to_string())),
            }
        });
    }

    fn workshop_options(&self) -> crate::workshop::SyncOptions {
        crate::workshop::SyncOptions {
            concurrency: self.concurrency,
            limit_kbps: self.limit_kbps,
            preferred_host: self.download_host.clone(),
        }
    }

    fn workshop_subscribe(&self, app_id: AppId, file_id: u64, sink: &Sink) {
        let source = std::sync::Arc::downgrade(&self.workshop_events);
        let (conn, sink, me, cell, root, opts) = (
            self.conn.clone(),
            sink.clone(),
            self.me,
            self.download_cell.unwrap_or(self.cell_id),
            self.steam_root.clone(),
            self.workshop_options(),
        );
        tokio::spawn(async move {
            let r: Result<CPublishedFileSubscribeResponse, _> = conn
                .call(
                    "PublishedFile.Subscribe#1",
                    &CPublishedFileSubscribeRequest { publishedfileid: Some(file_id), list_type: Some(1), appid: Some(app_id as i32), notify_client: Some(true), include_dependencies: Some(true) },
                )
                .await;
            let ok = r.is_ok();
            sink(Event::WorkshopSubscribed { file_id, result: r.map(|_| ()).map_err(|e| e.to_string()) });
            // Like Steam: an installed game gets the item right away.
            if ok && source.strong_count() != 0 {
                sync_installed(conn, me, cell, root, app_id, vec![file_id], opts, sink).await;
            }
        });
    }

    /// Download `items` (or every subscribed item) for an installed game.
    fn sync_workshop(&self, app_id: AppId, items: Vec<u64>, sink: &Sink) {
        let (conn, sink, me, cell, root, opts) = (
            self.conn.clone(),
            sink.clone(),
            self.me,
            self.download_cell.unwrap_or(self.cell_id),
            self.steam_root.clone(),
            self.workshop_options(),
        );
        tokio::spawn(sync_installed(conn, me, cell, root, app_id, items, opts, sink));
    }

    fn load_discovery_queue(&self, country: String, rebuild: bool, sink: &Sink) {
        let (conn, sink, me) = (self.conn.clone(), sink.clone(), self.me);
        let lane=self.discovery_reads.clone();
        tokio::spawn(async move {
            // Legacy command/result remains public. Share ordering so it
            // cannot race a newer native rebuild on the same connection.
            let guard=lane.serial().await;
            if !lane.is_live(){return;}
            let result = crate::discovery::queue(&conn, &country, rebuild).await;
            drop(guard);
            if !lane.is_live(){return;}
            sink(Event::DiscoveryQueue(result));
            if let Ok(followed) = crate::discovery::followed(&conn, me).await && lane.is_live() {
                sink(Event::FollowedApps(followed));
            }
        });
    }

    fn load_discovery_queue_scoped(&self, country:String, rebuild:bool, owner:SteamId, launch_epoch:u64,
        request:std::sync::Weak<()>) {
        if !crate::discovery::scoped_queue_current(owner,launch_epoch,self.me,self.launch_epoch,
            self.link==Link::Online,&request) { return; }
        let conn=self.conn.clone();
        // As well as the immutable request epoch, retire this transport's
        // event path on account/connection replacement.
        let sink=self.profile_events.events.clone();
        let lane=self.discovery_reads.clone();
        tokio::spawn(async move {
            let current=||lane.is_live() && request.strong_count()!=0;
            let guard=lane.serial().await;
            if !current(){return;}
            let result=crate::discovery::queue(&conn,&country,rebuild).await;
            drop(guard);
            if !current(){return;}
            sink(Event::DiscoveryQueueScoped { owner, launch_epoch, request:request.clone(), result });
            if !current(){return;}
            if let Ok(ids)=crate::discovery::followed(&conn,owner).await
                && current() {
                sink(Event::DiscoveryQueueFollowedScoped { owner, launch_epoch, request:request.clone(), ids });
            }
        });
    }

    /// The country the cart prices in: the wallet's (like Steam's client),
    /// else where Steam sees us. Steam needs it to add anything.
    fn cart_country(&self) -> Option<String> {
        model::store_country(self.wallet_currency, &self.country).map(|c| c.to_uppercase())
    }

    fn load_cart(&mut self) {
        let (conn, country) = (self.conn.clone(), self.cart_country());
        self.cart.pending = Some(Box::pin(async move {
            use proto::webui::*;
            let r = conn.call::<_, CAccountCartGetCartResponse>("AccountCart.GetCart#1", &CAccountCartGetCartRequest { user_country: country })
                .await.map_err(|_| ())?;
            Ok(cart_lines(r.cart))
        }));
    }

    fn cart_add(&mut self, package_id: u32, gift: bool, gift_to: Option<SteamId>) {
        let (conn, country) = (self.conn.clone(), self.cart_country());
        self.cart.pending = Some(Box::pin(async move {
            use proto::webui::*;
            let gift = gift || gift_to.is_some();
            let item = CAccountCartAddItemsToCartRequestItemToAdd {
                packageid: Some(package_id),
                gift_info: gift_to.map(|id| CartGiftInfo { accountid_giftee: Some(model::account_id(id) as i32), ..Default::default() }),
                flags: Some(AccountCartLineItemFlags { is_gift: Some(gift), is_private: None }),
                ..Default::default()
            };
            let req = CAccountCartAddItemsToCartRequest { user_country: country, items: vec![item], ..Default::default() };
            match conn.call::<_, CAccountCartAddItemsToCartResponse>("AccountCart.AddItemsToCart#1", &req).await {
                Ok(r) => {
                    let lines = cart_lines(r.cart);
                    // Steam can answer "OK" without adding anything: check.
                    let added = lines.iter().any(|line| line.package_id == package_id
                        && line.line_item_id != 0 && r.line_item_ids.contains(&line.line_item_id)
                        && line.is_gift == gift && line.gift_to == gift_to.map(model::account_id));
                    added.then_some(lines).ok_or(())
                }
                Err(_) => Err(()),
            }
        }));
    }

    fn cart_modify(&mut self, line_item_id: u64, gift: bool, gift_to: Option<SteamId>) {
        let (conn, country) = (self.conn.clone(), self.cart_country());
        self.cart.pending = Some(Box::pin(async move {
            use proto::webui::*;
            let gift = gift || gift_to.is_some();
            let req = CAccountCartModifyLineItemRequest {
                line_item_id: Some(line_item_id),
                user_country: country,
                // No recipient (or "For my account") clears it.
                gift_info: Some(CartGiftInfo { accountid_giftee: Some(gift_to.map(|id| model::account_id(id) as i32).unwrap_or(0)), ..Default::default() }),
                flags: Some(AccountCartLineItemFlags { is_gift: Some(gift), is_private: None }),
                ..Default::default()
            };
            let r = conn.call::<_, CAccountCartModifyLineItemResponse>("AccountCart.ModifyLineItem#1", &req).await.map_err(|_| ())?;
            let lines = cart_lines(r.cart);
            let matched = lines.iter().any(|line| line.line_item_id == line_item_id
                && line.is_gift == gift && line.gift_to == gift_to.map(model::account_id));
            matched.then_some(lines).ok_or(())
        }));
    }

    fn cart_remove(&mut self, line_item_id: u64) {
        let (conn, country) = (self.conn.clone(), self.cart_country());
        self.cart.pending = Some(Box::pin(async move {
            use proto::webui::*;
            let r = conn.call::<_, CAccountCartRemoveItemFromCartResponse>("AccountCart.RemoveItemFromCart#1", &CAccountCartRemoveItemFromCartRequest { line_item_id: Some(line_item_id), user_country: country }).await.map_err(|_| ())?;
            if r.cart.is_none() { return Err(()); }
            let lines = cart_lines(r.cart);
            (!lines.iter().any(|line| line.line_item_id == line_item_id)).then_some(lines).ok_or(())
        }));
    }

    fn activate_key(&self, key: String, sink: &Sink) {
        let (conn, sink) = (self.conn.clone(), sink.clone());
        tokio::spawn(async move {
            let req = CStoreRegisterCdKeyRequest {
                activation_code: Some(key.trim().to_string()),
                purchase_platform: None,
                is_request_from_client: Some(true),
            };
            let result = match conn.call_packet("Store.RegisterCDKey#1", &req).await {
                Ok(p) => {
                    let body: CStoreRegisterCdKeyResponse = p.body().unwrap_or_default();
                    let detail = body.purchase_result_details();
                    let items: Vec<String> = body
                        .purchase_receipt_info
                        .as_ref()
                        .map(|r| r.line_items.iter().map(|l| l.line_item_description().to_string()).collect())
                        .unwrap_or_default();
                    if p.eresult() == eresult::OK && detail == 0 {
                        Ok(items)
                    } else {
                        Err(key_error(detail, p.eresult()))
                    }
                }
                Err(e) => Err(e.to_string()),
            };
            sink(Event::KeyActivated(result));
        });
    }

    fn load_profile(&self, steam_id: SteamId, sink: &Sink) {
        let (conn, sink) = (self.conn.clone(), sink.clone());
        tokio::spawn(async move {
            let mut info = model::ProfileInfo { steam_id, ..Default::default() };
            let items: Result<CPlayerGetProfileItemsEquippedResponse, _> = conn
                .call(
                    "Player.GetProfileItemsEquipped#1",
                    &CPlayerGetProfileItemsEquippedRequest { steamid: Some(steam_id), language: Some("english".into()) },
                )
                .await;
            if let Ok(items) = items {
                let url = |i: &Option<ProfileItem>| {
                    i.as_ref().map(|i| i.image_large()).filter(|s| !s.is_empty()).map(model::art::community_item)
                };
                info.background = url(&items.profile_background);
                info.background_full = items.profile_background.as_ref().is_some_and(|i| i.equipped_flags() & 1 != 0);
                info.mini_background = url(&items.mini_profile_background);
                info.animated_avatar = items
                    .animated_avatar
                    .as_ref()
                    .map(|i| i.image_small())
                    .filter(|s| !s.is_empty())
                    .map(model::art::community_item);
                info.avatar_frame = items
                    .avatar_frame
                    .as_ref()
                    .map(|i| i.image_small())
                    .filter(|s| !s.is_empty())
                    .map(model::art::community_item);
            }
            let custom: Result<CPlayerGetProfileCustomizationResponse, _> = conn
                .call("Player.GetProfileCustomization#1", &CPlayerGetProfileCustomizationRequest { steamid: Some(steam_id), ..Default::default() })
                .await;
            if let Ok(c) = custom {
                info.theme = c.profile_theme.as_ref().map(|t| t.theme_id().to_string()).unwrap_or_default();
            }
            let reply = conn
                .request(emsg::CLIENT_FRIEND_PROFILE_INFO, &CMsgClientFriendProfileInfo { steamid_friend: Some(steam_id) })
                .await;
            if let Ok(r) = reply.and_then(|p| p.body::<CMsgClientFriendProfileInfoResponse>()) {
                info.real_name = r.real_name().into();
                info.summary = r.summary().into();
                info.location = [r.city_name(), r.state_name(), r.country_name()]
                    .into_iter()
                    .filter(|s| !s.is_empty())
                    .collect::<Vec<_>>()
                    .join(", ");
                info.member_since = Some(r.time_created() as u64).filter(|t| *t > 0);
            }
            (info.visibility, info.vac_banned) = public_summary(steam_id).await;
            sink(Event::Profile(info));
        });
    }

    fn load_inventory(&mut self, steam_id: SteamId, app_id: AppId, context_id: u64, language: String, sink: &Sink) {
        let (conn, sink) = (self.conn.clone(), sink.clone());
        let evidence = (steam_id == self.me && self.link == Link::Online).then(|| {
            let cell = std::sync::Arc::new(std::sync::OnceLock::new());
            self.sale_assets.insert((app_id, context_id), cell.clone());
            cell
        });
        tokio::spawn(async move {
            let mut inv = model::Inventory { steam_id, app_id, context_id, ..Default::default() };
            let mut start = None;
            // Steam caps a page at 2000 items; stop at a sane total.
            while inv.items.len() < 20_000 {
                let req = CEconGetInventoryItemsWithDescriptionsRequest {
                    steamid: Some(steam_id),
                    appid: Some(app_id),
                    contextid: Some(context_id),
                    get_descriptions: Some(true),
                    language: Some(language.clone()),
                    start_assetid: start,
                    count: Some(2000),
                    ..Default::default()
                };
                match conn.call::<_, CEconGetInventoryItemsWithDescriptionsResponse>("Econ.GetInventoryItemsWithDescriptions#1", &req).await {
                    Ok(r) => {
                        inv.total = r.total_inventory_count();
                        let descs: HashMap<(u64, u64), &CEconItemDescription> = r.descriptions.iter().map(|d| ((d.classid(), d.instanceid()), d)).collect();
                        for a in &r.assets {
                            let Some(d) = descs.get(&(a.classid(), a.instanceid())) else { continue };
                            inv.items.push(econ_item(steam_id, a, d));
                        }
                        if r.more_items() && r.last_assetid() != 0 {
                            start = Some(r.last_assetid());
                        } else {
                            break;
                        }
                    }
                    Err(net::Error::EResult(code, _)) if code == eresult::ACCESS_DENIED => {
                        inv.error = Some("private".into());
                        break;
                    }
                    Err(e) => {
                        inv.error = Some(e.to_string());
                        break;
                    }
                }
            }
            if inv.total == 0 {
                inv.total = inv.items.len() as u32;
            }
            if let Some(cell) = evidence.filter(|_| inv.error.is_none()) {
                let _ = cell.set(inv.items.iter().filter(|i| i.marketable && !i.market_hash_name.is_empty())
                    .map(|i| (i.asset_id, (i.market_hash_name.clone(), i.market_fee, i.amount))).collect());
            }
            sink(Event::Inventory(inv));
        });
    }

    /// Run `f` with the signed-in web session (made on first use).
    fn with_web<F, Fut>(&self, sink: &Sink, f: F)
    where
        F: FnOnce(Result<std::sync::Arc<crate::market::Web>, String>, Sink) -> Fut + Send + 'static,
        Fut: std::future::Future<Output = ()> + Send + 'static,
    {
        let (conn, sink, me, refresh, cache) = (self.conn.clone(), sink.clone(), self.me, self.refresh_token.clone(), self.web.clone());
        tokio::spawn(async move {
            let web = crate::market::web(&conn, me, &refresh, &cache).await;
            if let Err(e) = &web {
                tracing::warn!("web sign-in: {e}");
            }
            f(web, sink).await;
        });
    }

    fn with_inventory<F, Fut>(&mut self, sale: bool, sink: &Sink, f: F)
    where
        F: FnOnce(Result<std::sync::Arc<crate::market::Web>, String>, Sink) -> Fut + Send + 'static,
        Fut: std::future::Future<Output = ()> + Send + 'static,
    {
        let (conn, sink, me, refresh, cache) = (self.conn.clone(), sink.clone(), self.me, self.refresh_token.clone(), self.web.clone());
        let wallet = self.inventory_writes.wallet();
        self.inventory_writes.start(async move {
            let web = crate::market::web(&conn, me, &refresh, &cache).await;
            let web = web.and_then(|w| {
                if me != 0 && w.me == me && (!sale || wallet.upgrade().is_some()) {
                    Ok(w)
                } else {
                    Err("Inventory session changed.".into())
                }
            });
            f(web, sink).await;
        });
    }

    fn load_inventory_apps(&self, steam_id: SteamId, sink: &Sink) {
        let fees = self.quote_events.as_ref().map(|q| (self.wallet_currency, q.events.clone()));
        self.with_web(sink, move |web, sink| async move {
            let (result, rules) = crate::market::inventory_apps_with_wallet(web.as_deref().ok(), steam_id).await;
            if let (Some((Some(expected), out)), Some((found, rules))) = (fees, rules) {
                if expected == found {
                    out(Event::FeeRules(rules));
                }
            }
            if let Err(e) = &result {
                tracing::info!("inventory list for {steam_id}: {e}");
            }
            sink(Event::InventoryApps { steam_id, result });
        });
    }

    fn market_price(&mut self, app_id: AppId, hash_name: String, currency: i32, country: String, full: bool, retry_web: bool) {
        let Some(scope) = &self.quote_events else { return };
        if self.link != Link::Online || self.wallet_currency != Some(currency) {
            return;
        }
        let evidence = full.then(|| {
            let cell = std::sync::Arc::new(std::sync::OnceLock::new());
            self.sale_rules.insert((app_id, hash_name.clone()), cell.clone());
            cell
        });
        let (conn, me, refresh, cache) = (self.conn.clone(), self.me, self.refresh_token.clone(), self.web.clone());
        self.with_web(&scope.events, move |web, sink| async move {
            let hash = &hash_name;
            let country_code = &country;
            let result = crate::market::one_market_price_attempt(
                &cache, web, full, retry_web,
                || async { crate::market::web(&conn, me, &refresh, &cache).await },
                |web| async move {
                    crate::market::price(web.as_deref(), app_id, hash, currency, country_code, full).await
                },
            ).await;
            if let (Some(cell), Ok(quote)) = (evidence, &result) {
                if let Some(rules) = quote.fee_rules.filter(|_| quote.currency == currency) { let _ = cell.set(rules); }
            }
            sink(Event::MarketPrice { app_id, hash_name, full, result });
        });
    }

    fn sell_item(&mut self, app_id: AppId, context_id: u64, asset_id: u64, amount: u64, receive: u64, sink: &Sink) {
        let permitted = self.sale_assets.get(&(app_id, context_id)).and_then(|cell| cell.get())
            .and_then(|assets| assets.get(&asset_id)).is_some_and(|(name, item_rate, available)| {
                let rules = self.sale_rules.get(&(app_id, name.clone())).and_then(|cell| cell.get());
                amount > 0 && amount <= *available && receive > 0 && receive <= i32::MAX as u64
                    && crate::market::wallet_fee_rate(self.wallet_currency, rules, *item_rate).is_ok()
            });
        if !permitted {
            sink(Event::ItemListed { app_id, context_id, asset_id, result: Err("Current market fee quote unavailable".into()) });
            return;
        }
        self.with_inventory(true, sink, move |web, sink| async move {
            let result = match web {
                Ok(w) => crate::market::sell(&w, app_id, context_id, asset_id, amount, receive).await,
                Err(e) => Err(e),
            };
            sink(Event::ItemListed { app_id, context_id, asset_id, result });
        });
    }

    fn my_listings(&self, sink: &Sink) {
        let (conn, me, refresh, cache, sink) = (self.conn.clone(), self.me, self.refresh_token.clone(), self.web.clone(), sink.clone());
        tokio::spawn(async move {
            let result = match crate::market::web(&conn, me, &refresh, &cache).await {
                Ok(w) => match crate::market::my_listings_checked(&w).await {
                    Ok(v) => Ok(v),
                    Err(crate::market::MyListingsError::Auth(_)) => {
                        crate::market::invalidate_web(&cache).await;
                        match crate::market::web(&conn, me, &refresh, &cache).await {
                            Ok(fresh) => crate::market::my_listings_checked(&fresh).await.map_err(crate::market::MyListingsError::into_message),
                            Err(e) => Err(e),
                        }
                    }
                    Err(e) => Err(e.into_message()),
                },
                Err(e) => Err(e),
            };
            sink(Event::MyListings(result));
        });
    }

    fn market_history(&self, sink: &Sink) {
        let (conn, me, refresh, cache, sink) = (self.conn.clone(), self.me, self.refresh_token.clone(), self.web.clone(), sink.clone());
        tokio::spawn(async move {
            let result = match crate::market::web(&conn, me, &refresh, &cache).await {
                Ok(w) => match crate::market::market_history_checked(&w, 50).await {
                    Ok(v) => Ok(v),
                    Err(crate::market::MyListingsError::Auth(_)) => {
                        crate::market::invalidate_web(&cache).await;
                        match crate::market::web(&conn, me, &refresh, &cache).await {
                            Ok(fresh) => crate::market::market_history_checked(&fresh, 50).await.map_err(crate::market::MyListingsError::into_message),
                            Err(e) => Err(e),
                        }
                    }
                    Err(e) => Err(e.into_message()),
                },
                Err(e) => Err(e),
            };
            sink(Event::MarketHistory(result));
        });
    }

    fn load_notifications(&mut self) {
        if self.link != Link::Online { return; }
        if self.inbox.begin(self.me, self.launch_epoch).is_none() { return; }
        let conn = self.conn.clone();
        let after = self.inbox.not_before;
        // A new refresh supersedes its predecessor, but a push cannot
        // bypass the server's post-mark settling interval.
        self.inbox.pending = Some(Box::pin(async move {
            if let Some(at) = after { tokio::time::sleep_until(at).await; }
            Online::fetch_notifications(conn).await
        }));
    }

    async fn fetch_notifications(conn: Connection) -> Option<model::Notifications> {
        let req = proto::webui::CSteamNotificationGetSteamNotificationsRequest { include_hidden: Some(false), include_read: Some(true), ..Default::default() };
        match conn.call::<_, proto::webui::CSteamNotificationGetSteamNotificationsResponse>("SteamNotification.GetSteamNotifications#1", &req).await {
            Ok(r) => {
                let mut items: Vec<model::Notification> = r.notifications.iter().map(crate::notify::convert).collect();
                items.sort_by_key(|n| std::cmp::Reverse(n.time));
                Some(model::Notifications {
                    unread: r.unread_count.unwrap_or_else(|| items.iter().filter(|n| !n.read).count() as u32),
                    items,
                    pending_gifts: r.pending_gift_count(),
                    pending_friends: r.pending_friend_count(),
                    confirmations: r.confirmation_count().max(0) as u32,
                })
            }
            Err(e) => {
                tracing::warn!("notifications: {e}");
                None
            }
        }
    }

    fn mark_read(&mut self, read: crate::NotificationReadRequest, sink: &Sink) {
        let req = proto::webui::CSteamNotificationMarkNotificationsReadNotification {
            mark_all_read: Some(read.ids.is_empty()),
            notification_ids: read.ids.clone(),
            ..Default::default()
        };
        if let Err(e) = self.conn.notify_service("SteamNotification.MarkNotificationsRead#1", &req) {
            tracing::warn!("mark read: {e}");
            sink(Event::NotificationReadReceipt { request: read, confirmed: false });
            return;
        }
        sink(Event::NotificationReadPending(read.clone()));
        // A post-mark refresh must start later than every pre-mark snapshot.
        self.inbox.not_before = Some(tokio::time::Instant::now() + Duration::from_millis(800));
        let before = self.inbox.refresh;
        self.load_notifications();
        if self.inbox.refresh > before {
            self.inbox.reads.push((read, self.inbox.refresh));
        } else {
            sink(Event::NotificationReadReceipt { request: read, confirmed: false });
        }
    }

    fn support_tickets(&self, sink: &Sink) {
        self.with_web(sink, move |web, sink| async move {
            let result = match web {
                Ok(w) => match crate::market::page(&w, "https://help.steampowered.com/en/wizard/HelpRequests").await {
                    Ok(body) => {
                        Ok(crate::support::parse_tickets(&body))
                    }
                    Err(e) => Err(e),
                },
                Err(e) => Err(e),
            };
            sink(Event::SupportTickets(result));
        });
    }

    fn support_ticket(&self, id: String, url: String, sink: &Sink) {
        self.with_web(sink, move |web, sink| async move {
            let result = match web {
                Ok(w) => match validate_support_ticket_url(&url) {
                    Ok(valid) => crate::market::page(&w, valid.as_str()).await.map(|b| crate::support::parse_messages(&b)),
                    Err(e) => Err(e),
                },
                Err(e) => Err(e),
            };
            sink(Event::SupportTicket { id, result });
        });
    }

    fn cancel_listing(&mut self, listing_id: u64, sink: &Sink) {
        self.with_inventory(false, sink, move |web, sink| async move {
            let result = match web {
                Ok(w) => crate::market::cancel_listing(&w, listing_id).await,
                Err(e) => Err(e),
            };
            sink(Event::ListingCancelled { listing_id, result });
        });
    }

    fn cancel_buy_order(&mut self, order_id: u64, sink: &Sink) {
        self.with_inventory(false, sink, move |web, sink| async move {
            let result = match web {
                Ok(w) => crate::market::cancel_buy_order(&w, order_id).await,
                Err(e) => Err(e),
            };
            sink(Event::BuyOrderCancelled { order_id, result });
        });
    }

    fn load_achievement_progress(&self, app_ids: Vec<AppId>, sink: &Sink) {
        let (conn, sink, me) = (self.conn.clone(), sink.clone(), self.me);
        tokio::spawn(async move {
            let req = CPlayerGetAchievementsProgressRequest { steamid: Some(me), language: Some("english".into()), appids: app_ids, ..Default::default() };
            match conn.call::<_, CPlayerGetAchievementsProgressResponse>("Player.GetAchievementsProgress#1", &req).await {
                Ok(r) => sink(Event::AchievementProgress(r.achievement_progress.iter().map(|a| (a.appid() as AppId, a.unlocked(), a.total())).collect())),
                Err(e) => tracing::debug!("achievement progress: {e}"),
            }
        });
    }

    fn load_achievements(&self, app_id: AppId, language: String, watch: Option<(u64, Vec<u32>)>, sink: &Sink) {
        let (conn, sink, me) = (self.conn.clone(), sink.clone(), self.me);
        tokio::spawn(async move {
            let schema_request = CPlayerGetGameAchievementsRequest { appid: Some(app_id), language: Some(language.clone()), hash_only: Some(false) };
            let user_request = CPlayerGetUserAchievementsRequest { steamid: Some(me), appid: Some(app_id) };
            let get_schema = conn.call::<_, CPlayerGetGameAchievementsResponse>("Player.GetGameAchievements#1", &schema_request);
            let get_unlocks = async {
                conn.call::<_, CPlayerGetUserAchievementsResponse>("Player.GetUserAchievements#1", &user_request)
                    .await
                    .map(|m| m.achievements.iter().filter(|a| a.unlocked()).map(|a| (a.internal_key(), a.unlock_time() as u64)).collect::<HashMap<_, _>>())
            };
            let is_new = |key: u32, time: u64| {
                watch.as_ref().is_some_and(|(since, seen)| time != 0 && time >= *since && !seen.contains(&key))
            };
            let (schema, unlocked) = if watch.is_some() {
                let Ok(unlocked) = get_unlocks.await else { return };
                if !unlocked.iter().any(|(&key, &time)| is_new(key, time)) {
                    return;
                }
                (get_schema.await, Ok(unlocked))
            } else {
                tokio::join!(get_schema, get_unlocks)
            };
            let result = match (schema, unlocked) {
                (Err(_), _) if watch.is_some() => return,
                (Ok(schema), _) if schema.achievements.iter().all(|a| a.archived()) => Ok(Vec::new()),
                (Err(e), _) | (_, Err(e)) => Err(e.to_string()),
                (Ok(schema), Ok(unlocked)) => {
                    let image = |file: &str| if file.is_empty() { String::new() } else { format!("https://cdn.akamai.steamstatic.com/steamcommunity/public/images/apps/{app_id}/{file}") };
                    let mut achievements = Vec::new();
                    let list = schema
                        .achievements
                        .iter()
                        .filter(|a| !a.archived())
                        .map(|a| {
                            let key = a.internal_key();
                            let achievement = model::Achievement {
                                name: a.localized_name().to_string(),
                                description: a.localized_desc().to_string(),
                                icon: image(a.icon()),
                                icon_gray: image(a.icon_gray()),
                                hidden: a.hidden(),
                                unlocked: unlocked.contains_key(&key),
                                unlock_time: unlocked.get(&key).copied().unwrap_or(0),
                                global_percent: a.player_percent_unlocked().parse().unwrap_or(0.0),
                            };
                            if is_new(key, achievement.unlock_time) {
                                achievements.push((key, achievement.clone()));
                            }
                            achievement
                        })
                        .collect();
                    if let Some((since, _)) = &watch {
                        achievements.sort_by_key(|(key, a)| (a.unlock_time, *key));
                        sink(Event::AchievementUnlocks { app_id, since: *since, achievements });
                    }
                    Ok(list)
                }
            };
            sink(Event::Achievements { app_id, language, result });
        });
    }

    fn load_player_games(&self, steam_id: SteamId, language: String, sink: &Sink) {
        let (conn, sink) = (self.conn.clone(), sink.clone());
        tokio::spawn(async move {
            let req = CPlayerGetOwnedGamesRequest {
                steamid: Some(steam_id),
                include_appinfo: Some(true),
                include_played_free_games: Some(true),
                language: Some(language),
                ..Default::default()
            };
            let result = match conn.call::<_, CPlayerGetOwnedGamesResponse>("Player.GetOwnedGames#1", &req).await {
                // Steam answers a private profile with an empty reply.
                Ok(r) if r.game_count.is_none() && r.games.is_empty() => Err("private".to_string()),
                Ok(r) => Ok(r
                    .games
                    .iter()
                    .map(|g| model::PlayerGame {
                        app_id: g.appid() as AppId,
                        name: g.name().to_string(),
                        playtime_minutes: g.playtime_forever().max(0) as u64,
                        playtime_2weeks: g.playtime_2weeks().max(0) as u64,
                        last_played: Some(g.rtime_last_played() as u64).filter(|t| *t > 0),
                        icon: Some(g.img_icon_url().to_string()).filter(|s| !s.is_empty()),
                    })
                    .collect()),
                Err(net::Error::EResult(code, _)) if code == eresult::ACCESS_DENIED => Err("private".to_string()),
                Err(e) => Err(e.to_string()),
            };
            sink(Event::PlayerGames { steam_id, result });
        });
    }

    fn load_history(&self, friend: SteamId, sink: &Sink) {
        let (conn, sink, me) = (self.conn.clone(), sink.clone(), self.me);
        tokio::spawn(async move {
            let r: Result<CFriendMessagesGetRecentMessagesResponse, _> = conn
                .call(
                    "FriendMessages.GetRecentMessages#1",
                    &CFriendMessagesGetRecentMessagesRequest {
                        steamid1: Some(me),
                        steamid2: Some(friend),
                        count: Some(50),
                        most_recent_conversation: Some(false),
                        // With markup, so invites keep their game and lobby.
                        bbcode_format: Some(true),
                        ..Default::default()
                    },
                )
                .await;
            let base = me & 0xFFFF_FFFF_0000_0000;
            match r {
                Ok(r) => {
                    let mut messages: Vec<model::ChatMessage> = r
                        .messages
                        .iter()
                        .map(|m| {
                            let parsed = model::chat::parse_message(m.message());
                            model::ChatMessage {
                                friend,
                                from: base | m.accountid() as u64,
                                text: parsed.text,
                                time: m.timestamp() as u64,
                                invite: parsed.invite,
                                group_invite: parsed.group_invite,
                                media: parsed.media,
                            }
                        })
                        .collect();
                    messages.sort_by_key(|m| m.time);
                    sink(Event::History { friend, messages });
                }
                Err(e) => tracing::warn!("chat history: {e}"),
            }
        });
    }

    /// Pure metadata scope: do not construct a file target/Proton prefix.
    fn properties_quota_scope_current(&self, ticket: &crate::cloud::PropertiesQuotaTicket) -> bool {
        ticket.current(self.me, self.launch_epoch) && self.account != "demo" && self.link == Link::Online
            && self.conn.is_logged_on() && !self.conn.is_closed() && self.conn.steam_id() == self.me
            && self.apps_fresh && !store::qa_transfers_active()
            && crate::cloud::ownership::supports_cloud(self.apps.get(&ticket.app).and_then(|a| a.cloud.as_ref()))
    }

    fn properties_quota_authorized(&self, ticket: &crate::cloud::PropertiesQuotaTicket, revision: u64) -> bool {
        self.properties_quota_scope_current(ticket) && self.auto_cloud.current(revision, ticket.app)
    }

    /// What Steam Cloud needs for this game, if it uses the cloud and the
    /// player hasn't turned it off.
    fn cloud_target(&self, app_id: AppId, install_dir: &std::path::Path) -> Option<crate::cloud::Target> {
        if !self.auto_cloud.enabled(app_id) {
            return None;
        }
        self.cloud_target_any(app_id, install_dir)
    }

    fn cloud_target_any(&self, app_id: AppId, install_dir: &std::path::Path) -> Option<crate::cloud::Target> {
        // Manual sync and deletion can bypass the automatic preference.
        if store::qa_transfers_active() { return None; }
        let config = self.apps.get(&app_id)?.cloud.clone()?;
        let prefix_user = launch::proton_user_dir(self.apps.get(&app_id)?, install_dir);
        Some(crate::cloud::Target { app_id, steam_id: self.me, install_dir: install_dir.to_path_buf(), steam_root: self.steam_root.clone(), config: Some(config), cell_id: self.cell_id, prefix_user })
    }

    fn game_launch_mode(&self, app: &OwnedApp, dir: &std::path::Path, args: &crate::LaunchArgs) -> Result<crate::LaunchMode, String> {
        // Re-check at every boundary. A removable library or selected
        // compatibility tool can disappear while another async job runs.
        let qa_client = qa_play_client_data(app.app_id)?;
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        args.check_selected_copy(app.app_id, dir)?;
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        crate::installscript::odin_install::check(app.app_id)?;
        let mode = launch::checked_mode_for_launch(app, dir, args.controller, self.link == Link::Online)?;
        mode.validate_saved_options(args)?;
        // Check again on every re-resolution including a handoff answer.
        // An external client cannot share this process's QA isolation.
        check_qa_launch_route(&mode, store::qa_transfers_active())?;
        if qa_client.is_some() {
            // Fail rather than route around normal DRM/ownership/mode checks.
            if !matches!(&mode, crate::LaunchMode::Aurora) {
                return Err("Private QA play cannot use a different launch mode.".into());
            }
            // Preflight before cloud, prefix or shader preparation. No live
            // game or stop ticket exists yet; this only proves the managed
            // route is eligible to be selected, never that it has started.
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            { prepare_private_native_probe(app.app_id, app.app_id, &mode)?; }
        }
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        if matches!(&mode, crate::LaunchMode::NoSteam { .. } | crate::LaunchMode::Aurora) {
            crate::odin_uri::ensure_profile(app.app_id)?;
        }
        Ok(mode)
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    fn vela_launch_env(&self, app_id: AppId) -> Option<launch::VelaNpusr> {
        // A new preferences command revokes the old root at enqueue time.
        if self.me == 0 || self.steam_root_owner != Some(self.me) || !self.auto_cloud.ready() {
            return None;
        }
        let root = self.steam_root.as_deref()?;
        let account = model::account_id(self.me);
        let raw = local::read_steam_app_launch_options(root, account, app_id)?;
        let value = launch::VelaNpusr::parse(&raw)?;
        self.auto_cloud.ready().then_some(value)
    }

    fn other_device_blocks_play(&self) -> bool {
        self.link == Link::Online && self.family_launch.other_device_blocks_play(self.me, self.launch_epoch)
    }

    fn family_play_block(&self, app_id: AppId) -> Option<&'static str> {
        if self.link != Link::Online { return None; }
        self.family_launch.block_reason(self.me, self.launch_epoch, app_id)
    }

    fn launch_scope(&self, app_id: AppId, phase: crate::LaunchPhase) -> crate::LaunchScope {
        crate::LaunchScope { owner: self.me, login_epoch: self.launch_epoch, app_id,
            turn: self.cloud_turn, phase }
    }
    fn launch_receipt(&self, app_id: AppId, phase: crate::LaunchPhase, outcome: crate::LaunchOutcome, sink: &Sink) {
        sink(Event::LaunchScoped { scope: self.launch_scope(app_id, phase), outcome });
    }
    fn launch_failed(&self, app_id: AppId, phase: crate::LaunchPhase, reason: String, sink: &Sink) {
        self.launch_receipt(app_id, phase, crate::LaunchOutcome::Failed(reason), sink);
    }

    async fn launch(
        &mut self,
        app_id: AppId,
        dir: &std::path::Path,
        args: &crate::LaunchArgs,
        sink: &Sink,
        exit_tx: &LaunchTx,
        accepted_route: Option<(&str, bool)>,
    ) -> Result<(), Error> {
        let scope = self.launch_scope(app_id, crate::LaunchPhase::Spawn);
        let downstream = sink.clone();
        downstream(Event::LaunchScoped { scope, outcome: crate::LaunchOutcome::Advanced });
        let scoped: Sink = std::sync::Arc::new(move |event| {
            match event {
                Event::Error(reason) => downstream(Event::LaunchScoped { scope, outcome: crate::LaunchOutcome::Failed(reason) }),
                Event::GameStarted { app_id: started } if started == scope.app_id => {
                    downstream(Event::LaunchScoped { scope, outcome: crate::LaunchOutcome::Started });
                    downstream(Event::GameStarted { app_id: started });
                }
                other => downstream(other),
            }
        });
        let sink = &scoped;
        if self.other_device_blocks_play() {
            sink(Event::Error(OTHER_DEVICE_PLAYING_REASON.into()));
            return Ok(());
        }
        if let Some(reason) = self.family_play_block(app_id) {
            sink(Event::Error(reason.into()));
            return Ok(());
        }
        if let Err(e) = launch::safe_connect_args(&args.connect) {
            sink(Event::Error(e));
            return Ok(());
        }
        let Some(app) = self.apps.get(&app_id) else {
            sink(Event::Error("Library is still loading, try again in a moment".into()));
            return Ok(());
        };
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        if prefix_cleanup_blocks_copy(dir) {
            sink(Event::Error(prefix_cleanup_block_reason().into()));
            return Ok(());
        }
        if self.prefix_setups.running(app_id) {
            return Ok(());
        }
        if self.running.contains_key(&app_id) {
            sink(Event::Error(format!("{} is already running", app.name)));
            return Ok(());
        }
        let private_play = store::qa_play_active();
        if private_play && !private_launch_metadata_matches(app_id, Some(app.app_id)) {
            sink(Event::Error("Private QA play requires current game metadata.".into()));
            return Ok(());
        }
        let mode = match self.game_launch_mode(app, dir, args) {
            Ok(mode) => mode,
            Err(e) => {
                sink(Event::Error(e));
                return Ok(());
            }
        };
        // A delayed setup/shader receipt is not proof that the installation
        // still has no required scripts. Recheck just before the final launch
        // (the earlier pre-pending check remains mandatory).
        if store::qa_play_active() && let Err(reason)=crate::installscript::qa_play_check(app, dir) {
            sink(Event::Error(reason));
            return Ok(());
        }
        // The route may have changed during preparation or while the dialog was
        // open. Never launch a different route based on a stale confirmation.
        if let crate::LaunchMode::OfficialSteam { anti_cheat } = &mode {
            let preference = launch::prefer_official();
            if cfg!(all(target_os = "linux", target_arch = "aarch64"))
                && accepted_route != Some((anti_cheat.as_str(), preference))
            {
                if let Some(event) = self.handoffs.request(app_id, dir, args, anti_cheat, preference) {
                    sink(event);
                }
                return Ok(());
            }
            launch::apply_steam_prefs();
        } else if accepted_route.is_some() {
            sink(Event::Error("Launch method changed. Please press Play again.".into()));
            return Ok(());
        }
        // The available Steam route can change during shader compilation.
        if launch::needs_anti_cheat_warning(app, dir, &mode) {
            sink(Event::AntiCheatWarning { app_id, install_dir: dir.to_path_buf(), args: args.clone(), skip_cloud: true });
            return Ok(());
        }
        tracing::info!("{} starts as {mode:?}", app.name);
        #[cfg(not(windows))]
        {
            let boundary = launch::diagnose_launch_steam_api_init(app, dir);
            if boundary != launch::SteamApiInitBoundary::NativeLinux {
                tracing::info!(
                    app_id,
                    app_name = %app.name,
                    mode = ?mode,
                    steam_api_boundary = ?boundary,
                    detail = boundary.summary(),
                    "Proton SteamAPI_Init boundary diagnosis"
                );
            }
        }
        sink(Event::LaunchMode { app_id, mode: mode.clone() });
        sink(Event::GameLaunching { app_id });
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        let probe = {
            let prepared = if private_play {
                prepare_private_native_probe(app_id, app.app_id, &mode).map(Some)
            } else if matches!(&mode, crate::LaunchMode::Aurora | crate::LaunchMode::NoSteam { .. }) {
                LaunchProbe::prepare(app_id).map_err(str::to_owned)
            } else { Ok(None) };
            match prepared {
                Ok(probe) => probe,
                Err(reason) => {
                    odin_observer::report_unverified(app_id, false, false, Some(reason.into()), |event| sink(event));
                    return Ok(());
                }
            }
        };
        #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
        let probe = None;
        let stop_flag = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        self.cloud_reviews.remove(&app_id);
        let automatic = !args.skip_cloud_upload && mode.uses_aurora_sync() && app.cloud.is_some();
        let Ok(_cloud_guard) = cloud_lock(self.me, app_id).try_lock_owned() else {
            sink(Event::Error("Steam Cloud is already syncing this game.".into()));
            return Ok(());
        };
        if app.cloud.is_some() && (!automatic || !self.auto_cloud.enabled(app_id)) && offline::hold_cloud_pending(self.me, app_id).is_err() {
            sink(Event::Error("Could not pause an earlier Steam Cloud upload.".into()));
            return Ok(());
        }
        self.cloud_runs.remove(&app_id);
        let (cloud_run, exit_permit) = if automatic && let Some(target) = self.cloud_target(app_id, dir) {
            let permit = self.auto_cloud.preflight(app_id);
            (crate::cloud::ownership::Run::begin(target).await, permit)
        } else { (None, None) };
        // A private launch cannot downgrade to the historical observer-free
        // path across the cloud await. Revalidate the same existing scope,
        // current native route and actual prepared probe before any spawn.
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        let probe = if private_play {
            let verified = match probe {
                Some(original) => original.verify_private_peer(app_id).await.map_err(str::to_owned),
                None => Err("Cannot verify this game's private display or launch scope.".into()),
            };
            match verified.and_then(|current| {
                // QA identity is read again after the bounded local peer
                // check; a missing/revoked root cannot become normal mode.
                if qa_play_client_data(app_id)?.is_some() { Ok(current) }
                else { Err("Private QA client-data scope could not be verified.".into()) }
            }) {
                Ok(current) => Some(current),
                Err(reason) => {
                    odin_observer::report_unverified(app_id, false, false, Some(reason.into()), |event| sink(event));
                    return Ok(());
                }
            }
        } else { probe };
        // Ownership preparation may await; check again before any real route.
        if let Some(reason) = self.family_play_block(app_id) {
            sink(Event::Error(reason.into()));
            return Ok(());
        }
        let launch_evidence = (self.link == Link::Online).then(|| self.family_launch.clone());
        match mode {
            crate::LaunchMode::OfficialSteam { .. } => {
                // The official client runs it; we only follow along. No
                // GamesPlayed from us (Steam sends its own) and no cloud sync.
                self.running.insert(app_id, 0);
                if let Some(run) = cloud_run { self.cloud_runs.insert(app_id, run); }
                self.auto_cloud.started_with(app_id, exit_permit);
                #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                self.install_stop_route(app_id, odin_stop::Gate::legacy(), &stop_flag, sink);
                #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                let sink = odin_observer::Receipt::route(app_id, &stop_flag, exit_tx.clone());
                let run = std::sync::Arc::downgrade(&stop_flag);
                self.stop_flags.insert(app_id, stop_flag);
                self.official.insert(app_id, dir.to_path_buf());
                let (tx, sink, args, me, offline) = (exit_tx.clone(), sink.clone(), args.clone(), self.me, self.link != Link::Online);
                tokio::task::spawn_blocking(move || {
                    let started = || {
                        #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
                        let _ = tx.send((app_id, LaunchUpdate::TransferGameStarted));
                        sink(Event::GameStarted { app_id });
                    };
                    let update = match run_queued_external_launch(launch_evidence.as_ref(), scope, &sink,
                        || launch::run_through_steam(app_id, &args, me, offline, started))
                    {
                        Err(OtherDeviceLaunchDenied) => LaunchUpdate::ExternalDeviceBusy { scope, run },
                        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                        Ok(result) => LaunchUpdate::OfficialExited(result.flatten()),
                        #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
                        Ok(_) => LaunchUpdate::Exited(None),
                    };
                    let _ = tx.send((app_id, update));
                });
                return Ok(());
            }
            crate::LaunchMode::HeadlessHost { steam_drm } => {
                // The user's own Steam engine, headless, signs in on a second
                // CM session and reports ClientGamesPlayed itself once the game
                // connects via Steamworks. Do NOT call games_played() on
                // Aurora's CM connection here — Steam enforces single-session
                // gaming and will kick Aurora with EResult::LoggedInElsewhere
                // ("Logged in from another location") as soon as the game
                // initializes Steamworks (#139). It needs the live refresh token.
                let app = app.clone();
                let (account, token, me, persona) = (self.account.clone(), self.refresh_token.clone(), self.me, self.persona_state);
                self.running.insert(app_id, 0);
                if let Some(run) = cloud_run { self.cloud_runs.insert(app_id, run); }
                self.auto_cloud.started_with(app_id, exit_permit);
                #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                self.install_stop_route(app_id, odin_stop::Gate::legacy(), &stop_flag, sink);
                self.stop_flags.insert(app_id, stop_flag.clone());
                self.official.insert(app_id, dir.to_path_buf());
                #[cfg(not(windows))]
                let overlay = if launch::app_overlay_enabled(app_id) {
                    self.ipc.overlay_port().map(|port| {
                        let tok = self.ipc.register(app_id);
                        self.launch_tokens.insert(app_id, tok.clone());
                        (port, tok)
                    })
                } else {
                    None
                };
                #[cfg(windows)]
                let overlay: Option<(u16, String)> = None;
                let needs_vpad = launch::needs_aurora_input_route(app_id, args.controller);
                let ctrl_override = crate::pads::effective_controller_override(app_id, args.controller);
                let include_xbox = ctrl_override == 1
                    || crate::input_config::app_binding(app_id) != crate::input_config::BindingChoice::Auto;
                let vpad_started = if needs_vpad {
                    if crate::pads::start_virtual_pads(include_xbox) {
                        self.vpad_users.insert(app_id, include_xbox);
                        tracing::info!(
                            "controllers: HeadlessHost launch for {} using {} virtual Xbox 360 pad",
                            app.name,
                            crate::pads::virtual_pad_backend()
                        );
                        true
                    } else {
                        tracing::warn!(
                            "controllers: HeadlessHost launch for {} needs controller translation, but {} is unavailable ({})",
                            app.name,
                            crate::pads::virtual_pad_backend(),
                            crate::pads::virtual_pad_hint()
                        );
                        false
                    }
                } else {
                    false
                };
                sink(Event::ControllerLayoutRoute { app_id, enabled: false });
                #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                let sink = odin_observer::Receipt::route(app_id, &stop_flag, exit_tx.clone());
                let (tx, sink, args, dir2) = (exit_tx.clone(), sink.clone(), args.clone(), dir.to_path_buf());
                tokio::task::spawn_blocking(move || {
                    let started = || {
                        #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
                        let _ = tx.send((app_id, LaunchUpdate::TransferGameStarted));
                        sink(Event::GameStarted { app_id });
                    };
                    let ov = overlay.as_ref().map(|(p, t)| (*p, t.as_str()));
                    let overlay_sink = sink.clone();
                    let profile = move |target: SteamId| overlay_sink(Event::GameOverlay { app_id, dialog: "user:steamid".into(), target: target.to_string() });
                    let update = match run_queued_external_launch(launch_evidence.as_ref(), scope, &sink,
                        || launch::run_through_host_cancellable(&app, &dir2, &args, &account, &token, me, persona, ov, vpad_started, Some(&stop_flag), started, profile))
                    {
                        Err(OtherDeviceLaunchDenied) => LaunchUpdate::ExternalDeviceBusy {
                            scope, run: std::sync::Arc::downgrade(&stop_flag),
                        },
                        Ok(result) => LaunchUpdate::Exited(result.filter(|_| !steam_drm).map(|_| dir2)),
                    };
                    let _ = tx.send((app_id, update));
                });
                return Ok(());
            }
            crate::LaunchMode::Aurora => {
                let token = self.ipc.register(app_id);
                let is64 = launch::exe_is_64bit(app, dir);
                let dll64 = launch::steamclient_dll_for_app(app_id, true);
                let dll32 = launch::steamclient_dll_for_app(app_id, false);
                let primary_ok = match is64 {
                    Some(true) => dll64.is_some(),
                    Some(false) => dll32.is_some(),
                    None => dll64.is_some() || dll32.is_some(),
                };
                let account_id = model::account_id(self.me);
                let swapped = if primary_ok {
                    launch::swap_begin_both(&token, dll64.as_deref(), dll32.as_deref(), account_id)
                } else {
                    Err("steamclient DLL missing".to_string())
                };
                let ctrl_override = crate::pads::effective_controller_override(app_id, args.controller);
                let input_decision = crate::pads::resolve_steam_input(ctrl_override, &crate::pads::settings().families);
                let pads = (swapped.is_ok() && input_decision.enabled && input_decision.use_shm_bridge)
                    .then(crate::pads::start)
                    .flatten();
                #[cfg(not(windows))]
                let (vpad_started, vpad_include_xbox) = {
                    let include_xbox = ctrl_override == 1
                        || crate::input_config::app_binding(app_id) != crate::input_config::BindingChoice::Auto;
                    let ok = swapped.is_ok()
                        && input_decision.enabled
                        && launch::needs_aurora_input_route(app_id, args.controller)
                        && crate::pads::start_virtual_pads(include_xbox);
                    (ok, include_xbox)
                };
                #[cfg(windows)]
                let (vpad_started, vpad_include_xbox) = (false, false);
                #[cfg(target_os = "linux")]
                let overlay = if launch::app_overlay_enabled(app_id) {
                    self.ipc.overlay_port().map(|port| (port, token.clone()))
                } else {
                    None
                };
                #[cfg(not(target_os = "linux"))]
                let overlay: Option<(u16, String)> = None;
                let started = swapped.and_then(|_| {
                    if let Some(reason) = self.family_play_block(app_id) { return Err(reason.into()); }
                    let ov = overlay.as_ref().map(|(p, t)| (*p, t.as_str()));
                    launch::spawn_with_steamclient(
                        app, dir, args, &self.ipc.env_value(&token), &self.account, pads.as_deref(), ov, vpad_started,
                        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                        self.vela_launch_env(app_id),
                    )
                });
                if started.is_err() {
                    if pads.is_some() {
                        crate::pads::stop();
                    }
                    if vpad_started {
                        crate::pads::stop_virtual_pads(vpad_include_xbox);
                    }
                }
                match started {
                    Ok(child) => {
                        if pads.is_some() {
                            self.pad_users.insert(app_id);
                        }
                        if vpad_started {
                            self.vpad_users.insert(app_id, vpad_include_xbox);
                        }
                        self.launch_tokens.insert(app_id, token.clone());
                        let live = self.live_social() && self.account != "demo";
                        if let Some(policy) = self.network_privacy_login.freeze_launch(live) {
                            self.network_privacy_launches.insert(app_id, policy);
                        } else {
                            self.network_privacy_launches.remove(&app_id);
                        }
                        if input_decision.enabled {
                            self.retire_layout_launch(app_id);
                            static NEXT_LAYOUT_RUN: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
                            let instance = NEXT_LAYOUT_RUN.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                            self.layout_authority.insert(app_id, (instance, std::sync::Arc::new(std::sync::atomic::AtomicBool::new(true))));
                            self.launch_layouts.insert(app_id, Default::default());
                        }
                        sink(Event::ControllerLayoutRoute { app_id, enabled: input_decision.enabled });
                        // A game that never loads the DLL mustn't keep it in the registry.
                        tokio::spawn(async move {
                            tokio::time::sleep(Duration::from_secs(300)).await;
                            launch::swap_loaded(&token);
                        });
                        if let Some(run) = cloud_run { self.cloud_runs.insert(app_id, run); }
                        self.auto_cloud.started_with(app_id, exit_permit);
                        self.track(app_id, dir, child, sink, exit_tx, probe)?;
                    }
                    Err(e) => {
                        launch::swap_exited(&token);
                        self.ipc.forget(&token);
                        sink(Event::Error(e));
                    }
                }
            }
            crate::LaunchMode::NoSteam { .. } => {
                #[cfg(target_os = "linux")]
                let overlay = if launch::app_overlay_enabled(app_id) {
                    self.ipc.overlay_port().map(|port| {
                        let tok = self.ipc.register(app_id);
                        (port, tok)
                    })
                } else {
                    None
                };
                #[cfg(not(target_os = "linux"))]
                let overlay: Option<(u16, String)> = None;
                let ov = overlay.as_ref().map(|(p, t)| (*p, t.as_str()));
                let started = match self.family_play_block(app_id) {
                    Some(reason) => Err(reason.into()),
                    None => launch::spawn(
                        app, dir, args, ov, model::account_id(self.me), self.steam_root.as_deref(),
                        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                        self.vela_launch_env(app_id),
                    ),
                };
                match started {
                    Ok(child) => {
                        if let Some((_, tok)) = overlay {
                            self.launch_tokens.insert(app_id, tok);
                        }
                        if let Some(run) = cloud_run { self.cloud_runs.insert(app_id, run); }
                        self.auto_cloud.started_with(app_id, exit_permit);
                        self.track(app_id, dir, child, sink, exit_tx, probe)?;
                    }
                    Err(e) => {
                        if let Some((_, tok)) = overlay {
                            self.ipc.forget(&tok);
                        }
                        sink(Event::Error(e));
                    }
                }
            }
        }
        Ok(())
    }

    /// Reserve the owned process immediately. Accounting may start later.
    fn track(&mut self, app_id: AppId, dir: &std::path::Path, child: std::process::Child, sink: &Sink, exit_tx: &LaunchTx, probe: Option<LaunchProbe>) -> Result<(), Error> {
        let stop_flag = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        self.running.insert(app_id, child.id());
        self.stop_flags.insert(app_id, stop_flag.clone());
        self.launched_dirs.insert(app_id, dir.to_path_buf());
        let tx = exit_tx.clone();
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        if let Some(probe) = probe {
            let scope = self.launch_scope(app_id, crate::LaunchPhase::Spawn);
            self.native_pending_launches.bind(scope, &stop_flag);
            self.pending_play.insert(app_id);
            sink(Event::LaunchAbortReady(crate::LaunchAbortTicket {
                app: app_id, owner: self.me, run: std::sync::Arc::downgrade(&stop_flag),
                claimed: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
            }));
            let (owner, epoch) = (self.me, self.launch_epoch);
            // Only the original successfully spawned child can hand its frozen profile
            // to this installed route. A stale/missing/non-allow ticket leaves HDR unchanged.
            let tearing = launch::TearingLaunch::for_child(owner, epoch, app_id, &child);
            tokio::task::spawn_blocking(move || probe.wait(child, &stop_flag, &tx, owner, epoch, tearing));
            return Ok(());
        }
        #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
        let _ = probe;
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        self.install_stop_route(app_id, odin_stop::Gate::legacy(), &stop_flag, sink);
        self.confirm_play(app_id, sink);
        let dir_owned = dir.to_path_buf();
        tokio::task::spawn_blocking(move || {
            let id = launch::wait_in_dir_cancellable(app_id, &dir_owned, child, Some(&stop_flag));
            let _ = tx.send((id, LaunchUpdate::Exited(None)));
        });
        Ok(())
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    fn install_stop_route(&mut self, app: AppId, gate: odin_stop::Gate<StopScope>,
        worker: &std::sync::Arc<std::sync::atomic::AtomicBool>, sink: &Sink) {
        if let Some(ticket) = self.stop_reviews.install(app, worker) {
            sink(Event::StopReviewRevoked { ticket });
        }
        self.stop_routes.insert(app, gate);
    }

    fn stop_legacy_game(&self, app_id: AppId) {
        if let Some(flag) = self.stop_flags.get(&app_id) {
            flag.store(true, std::sync::atomic::Ordering::Release);
        }
        if let Some(dir) = self.official.get(&app_id).cloned() {
            tokio::task::spawn_blocking(move || launch::kill_in_folder(&dir));
        } else if let Some(pid) = self.running.get(&app_id).copied() {
            tokio::task::spawn_blocking(move || launch::kill_tree(pid));
        }
    }

    fn confirm_play(&mut self, app_id: AppId, sink: &Sink) {
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        { self.native_hdr = None; }
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        if let Some(old) = self.playing.filter(|&old| old != app_id)
            && let Some(route) = self.stop_routes.get(&old).filter(|route| route.scoped()) {
            route.revoke();
        }
        self.playing = Some(app_id);
        self.download_games.insert(app_id);
        self.refresh_active_throttle(sink);
        if self.link == Link::Online {
            let _ = games_played(&self.conn, Some(app_id));
        } else if !store::qa_play_active() {
            // Steam won't see this; keep the time here.
            self.unconnected_play.insert(app_id, (unix_now(), self.link == Link::Offline));
        }
        sink(Event::GameStarted { app_id });
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        {
            let eligible = self.stop_routes.get(&app_id)
                .is_some_and(|gate| gate.normal_exit_ready(app_id, self.playing));
            if let Some(Some(ticket)) = self.stop_reviews.observe_start(self.me, self.launch_epoch, app_id,
                self.stop_flags.get(&app_id), eligible) {
                sink(Event::StopReviewReady { ticket });
            }
        }
    }

    fn action_ipc_layout(&self, app: AppId, token: &str, pid: u32)
        -> Option<(u64, tokio::sync::MutexGuard<'_, crate::input_config::LaunchLayout>)> {
        // Existing authenticated launch token plus actual tracked PID. No
        // AppID-only authority, no old PID or preview document admission.
        if self.me == 0 || self.launch_epoch == 0 || pid == 0 || token.is_empty()
            || self.launch_tokens.get(&app).is_none_or(|t| t != token)
            || self.running.get(&app).copied() != Some(pid) { return None; }
        let (instance, live) = self.layout_authority.get(&app)?;
        if *instance == 0 || !live.load(std::sync::atomic::Ordering::Acquire) { return None; }
        let cache = self.launch_layouts.get(&app)?.try_lock().ok()?;
        Some((*instance, cache))
    }

    /// A request from a game running with our steamclient DLL.
    fn ipc_call(&mut self, call: crate::ipc::Call, _sink: &Sink, chat_sink: &Sink, reads: &mut achievement_reads::Reads) {
        use crate::ipc::protocol::{Reply, Request};
        let crate::ipc::Call { app_id, token, pid, req, reply } = call;
        let (conn, me) = (self.conn.clone(), self.me);
        let qa_active = store::qa_play_active();
        if qa_active && !qa_ipc_current(app_id, me, self.running.contains_key(&app_id), self.launch_tokens.get(&app_id).map(String::as_str), &token) {
            let _ = reply.send(Reply::Err { message: "Private QA game session is no longer current.".into() });
            return;
        }
        let private_client = match qa_play_client_data(app_id) {
            Ok(root) => root,
            Err(message) => { let _ = reply.send(Reply::Err { message }); return; }
        };
        let private = private_client.is_some();
        if private && let Err(message) = qa_ipc_request_allowed(&req, app_id) {
            if matches!(&req, Request::SteamDrm) {
                _sink(Event::Error(message.into()));
            }
            let _ = reply.send(Reply::Err { message: message.into() });
            return;
        }
        // The only route that gives a game its RemoteStorage/screenshots
        // root, including Hello after reconnect. Ordinary mode keeps the
        // exact previous fallback; private mode never evaluates it.
        let normal_root=self.steam_root.clone();
        let ipc_root=|| private_client.clone().unwrap_or_else(|| normal_root.clone().unwrap_or_else(|| store::config_dir().join("steam")));
        // An IPC call may have been dequeued just as its launch ended. Do not
        // send an old game's mutations over the current connection.
        if matches!(&req, Request::StoreStats { .. } | Request::LbUpload { .. } | Request::Inventory(_))
            && (me == 0 || !self.running.contains_key(&app_id) || self.launch_tokens.get(&app_id) != Some(&token)) {
            let _ = reply.send(Reply::Err { message: "game session is no longer current".into() });
            return;
        }
        let mark_swap_loaded = |tok: String| {
            #[cfg(windows)]
            {
                // Keep our steamclient registered briefly after the first Hello
                // so a launcher that spawns the actual gameplay child process
                // (possibly of a different bitness) still loads Aurora's DLL.
                tokio::spawn(async move {
                    tokio::time::sleep(Duration::from_secs(15)).await;
                    launch::swap_loaded(&tok);
                });
            }
            #[cfg(not(windows))]
            launch::swap_loaded(&tok);
        };
        match req {
            Request::Hello if self.link != Link::Online => {
                tracing::info!("game {app_id} (pid {pid}) connected to Aurora's steamclient (offline)");
                let privacy = self.network_privacy_receipt(app_id, Some(&token));
                mark_swap_loaded(token);
                let mut session = self.ipc_session(app_id, &ipc_root());
                session.steam_networking_share_ip = crate::network_privacy::receipt_mode(privacy.as_ref());
                if !private { session.stats = offline::offline_view(&offline::load_stats(me, app_id)); }
                let _ = reply.send(Reply::Hello(Box::new(session)));
            }
            Request::UserStats { steam_id } if self.link != Link::Online => {
                let result = if steam_id == me && !private { offline::offline_view(&offline::load_stats(me, app_id)).ok_or_else(|| "offline".to_string()) } else { Err("offline".into()) };
                let _ = reply.send(Reply::Stats { result });
            }
            Request::StoreStats { stats, crc, reset } if self.link != Link::Online => {
                // Keep locally for later sync, but honestly report NoConnection / unsynced
                // so the game never believes offline stats/achievements were synced to Steam.
                offline::store_offline(me, app_id, &stats, reset);
                tracing::info!("game {app_id} queued {} stat(s) locally while offline (not synced to Steam)", stats.len());
                let _ = reply.send(Reply::Stored { eresult: 3, crc, synced: false, reverted: Vec::new() });
            }
            Request::Hello => {
                tracing::info!("game {app_id} (pid {pid}) connected to Aurora's steamclient");
                let privacy = self.network_privacy_receipt(app_id, Some(&token));
                mark_swap_loaded(token);
                let ipc_root=ipc_root();
                let session = self.ipc_session(app_id, &ipc_root);
                let language = session.game_language.clone();
                tokio::spawn(async move {
                    let mut session = session;
                    let badges = async {
                        conn.call::<_, CPlayerGetGameBadgeLevelsResponse>("Player.GetGameBadgeLevels#1", &CPlayerGetGameBadgeLevelsRequest { appid: Some(0) })
                            .await
                            .ok()
                            .map(|r| r.player_level())
                    };
                    let (stats, level) = tokio::join!(crate::ipc::user_stats(&conn, app_id, me, &language), badges);
                    if private {
                        // The read-only live response is usable in memory, but
                        // neither read an old shared offline cache nor write it.
                        if !matches!(qa_play_client_data(app_id), Ok(Some(ref checked)) if checked == &ipc_root) {
                            let _ = reply.send(Reply::Err { message: "Private QA client-data identity is no longer current.".into() });
                            return;
                        }
                        session.stats = stats.ok();
                        session.level = level.unwrap_or(0);
                        session.steam_networking_share_ip = crate::network_privacy::receipt_mode(privacy.as_ref());
                        let _ = reply.send(Reply::Hello(Box::new(session)));
                        return;
                    }
                    let mut cached = offline::load_stats(me, app_id);
                    match stats {
                        // Changes from an offline session not sent yet still count.
                        Ok(s) if !cached.pending.is_empty() || cached.reset => {
                            cached.stats = Some(s);
                            session.stats = offline::offline_view(&cached);
                        }
                        Ok(s) => {
                            offline::remember_stats(me, app_id, &s);
                            session.stats = Some(s);
                        }
                        Err(e) => {
                            tracing::info!("no stats for {app_id}: {e}");
                            session.stats = offline::offline_view(&cached);
                        }
                    }
                    session.level = level.unwrap_or(0);
                    session.steam_networking_share_ip = crate::network_privacy::receipt_mode(privacy.as_ref());
                    let _ = reply.send(Reply::Hello(Box::new(session)));
                });
            }
            Request::UserStats { steam_id } => {
                let language = self.ipc_session(app_id, &ipc_root()).game_language;
                tokio::spawn(async move {
                    let result = crate::ipc::user_stats(&conn, app_id, steam_id, &language).await;
                    let _ = reply.send(Reply::Stats { result });
                });
            }
            Request::StoreStats { stats, crc, reset } => {
                let language = self.ipc_session(app_id, &ipc_root()).game_language;
                tokio::spawn(async move {
                    let (eresult, mut next_crc, mut reverted) = crate::ipc::store_checked(&conn, app_id, me, &stats, crc, reset).await;
                    tracing::info!("game {app_id} stored {} stat(s): result {eresult}", stats.len());
                    if eresult == net::eresult::OK {
                        let mut cache = offline::load_stats(me, app_id);
                        if let Some(saved) = cache.stats.as_mut().filter(|s| s.crc == crc) {
                            apply_confirmed_values(saved, next_crc, &stats);
                            offline::save_stats(me, app_id, &cache);
                        } else {
                            // No matching baseline: never apply this delta to a different
                            // revision. Get the owner's authoritative snapshot instead.
                            let old_cache_crc = cache.stats.as_ref().map(|s| s.crc);
                            let (conn, language) = (conn.clone(), language.clone());
                            tokio::spawn(async move {
                                if let Ok(fresh) = crate::ipc::user_stats(&conn, app_id, me, &language).await
                                    && fresh.crc == next_crc
                                    && offline::load_stats(me, app_id).stats.as_ref().map(|s| s.crc) == old_cache_crc {
                                    offline::remember_stats(me, app_id, &fresh);
                                }
                            });
                        }
                    } else if eresult == 8 {
                        // Read the current owner's authoritative state; never retry a rejected write here.
                        if let Ok(current) = crate::ipc::user_stats(&conn, app_id, me, &language).await {
                            next_crc = current.crc;
                            reverted = current.stats.iter().map(|s| (s.id, s.value)).collect();
                            offline::remember_stats(me, app_id, &current);
                        }
                    }
                    let (mut stored_reply, queue_offline) = classify_store_stats_reply(eresult, next_crc);
                    if let Reply::Stored { reverted: rows, .. } = &mut stored_reply {
                        *rows = reverted;
                    }
                    if queue_offline {
                        // The connection dropped: cache locally for retry, but never
                        // rewrite the EResult to OK or claim it synced to Steam.
                        offline::store_offline(me, app_id, &stats, reset);
                    }
                    let _ = reply.send(stored_reply);
                });
            }
            Request::AchievementsUnlocked { unlocks } => {
                if self.link == Link::Online
                    && self.running.contains_key(&app_id)
                    && self.launch_tokens.get(&app_id) == Some(&token)
                {
                    if !unlocks.is_empty() {
                        emit_stored_achievements(_sink, app_id, unlocks);
                        // A toast is not proof for the library list. Publish a same-login
                        // authoritative read using the same ordering as polls and game exit.
                        let language = reads.language(app_id).unwrap_or_else(|| self.ipc_session(app_id, &ipc_root()).game_language);
                        let ordered = reads.begin(app_id, &language, false, _sink);
                        self.load_achievements(app_id, language, None, &ordered);
                    }
                }
                let _ = reply.send(Reply::Ok);
            }
            Request::SteamDrm => {
                let _ = reply.send(Reply::Ok);
                // A private Sway game must close before the existing
                // relaunch decision is surfaced to the user.
                if launch::mark_steam_drm(app_id) {
                    tracing::info!("game {app_id} carries Steam DRM: queuing the relaunch decision");
                    self.drm_relaunch.insert(app_id);
                    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                    if self.pending_play.contains(&app_id) || self.stop_routes.get(&app_id).is_some_and(|route| route.scoped()) {
                        // A DRM notification is not the user's StopGame.
                        // Keep the decision queued until an observed exit.
                        return;
                    }
                    let (pid, dir) = (self.running.get(&app_id).copied(), self.launched_dirs.get(&app_id).cloned());
                    tokio::task::spawn_blocking(move || {
                        if let Some(pid) = pid {
                            launch::kill_tree(pid);
                        }
                        if let Some(dir) = dir {
                            launch::kill_in_folder(&dir);
                        }
                    });
                }
            }
            Request::RichPresence { pairs } => {
                // "connect" is how friends join the game ("Invite to game").
                let connect = pairs.iter().find(|(k, _)| k.eq_ignore_ascii_case("connect")).map(|(_, v)| v.clone()).filter(|v| !v.is_empty());
                _sink(Event::GameConnect { app_id, connect });
                crate::ipc::rich_presence(&conn, &pairs);
                let _ = reply.send(Reply::Ok);
            }
            Request::CurrentPlayers => {
                tokio::spawn(async move {
                    let count = crate::ipc::current_players(&conn, app_id).await;
                    let _ = reply.send(Reply::Players { count });
                });
            }
            Request::AuthTicket { identity } => {
                let auth = self.auth.clone();
                tokio::spawn(async move {
                    if !identity.is_empty() {
                        tracing::info!("game {app_id} wants a web API ticket for {identity}");
                    }
                    let r = match crate::ipc::auth_ticket(&conn, &auth, app_id, pid).await {
                        Ok((ticket, crc, seq)) => Reply::Ticket { ticket, crc, seq },
                        Err(message) => Reply::Err { message },
                    };
                    let _ = reply.send(r);
                });
            }
            Request::AuthTicketWait { seq } => {
                let auth = self.auth.clone();
                tokio::spawn(async move {
                    let ok = crate::ipc::wait_ack(&auth, seq).await;
                    let _ = reply.send(if ok { Reply::Ok } else { Reply::Err { message: "Steam didn't confirm the ticket".into() } });
                });
            }
            Request::CancelTicket { crc } => {
                crate::ipc::cancel_ticket(&conn, &self.auth, crc);
                let _ = reply.send(Reply::Ok);
            }
            Request::BeginAuth { steam_id, ticket } => {
                let auth = self.auth.clone();
                tokio::spawn(async move {
                    let (response, owner) = crate::ipc::begin_auth(&conn, &auth, app_id, pid, steam_id, &ticket).await;
                    let _ = reply.send(Reply::AuthResult { response, owner });
                });
            }
            Request::EndAuth { steam_id } => {
                crate::ipc::end_auth(&conn, &self.auth, app_id, steam_id);
                let _ = reply.send(Reply::Ok);
            }
            Request::Poll => {
                let _ = reply.send(Reply::Events { events: Vec::new() });
            }
            Request::LobbyCreate { kind, max_members } => {
                let name = self.my_name();
                let sink = _sink.clone();
                tokio::spawn(async move {
                    let (eresult, lobby) = crate::ipc::lobby_create(&conn, app_id, kind, max_members, &name).await;
                    tracing::info!("game {app_id} created lobby {lobby}: result {eresult}");
                    if eresult == eresult::OK {
                        crate::ipc::lobby_refresh(&conn, app_id, lobby);
                        sink(Event::GameLobby { app_id, lobby: Some(lobby) });
                    }
                    let _ = reply.send(Reply::LobbyCreated { eresult, lobby });
                });
            }
            Request::LobbyJoin { lobby } => {
                let name = self.my_name();
                let sink = _sink.clone();
                tokio::spawn(async move {
                    let id = lobby;
                    let (response, lobby) = crate::ipc::lobby_join(&conn, app_id, lobby, &name).await;
                    // EChatRoomEnterResponse 1 = success.
                    if response == 1 {
                        sink(Event::GameLobby { app_id, lobby: Some(id) });
                    }
                    let _ = reply.send(Reply::LobbyJoined { response, lobby });
                });
            }
            Request::LobbyLeave { lobby } => {
                _sink(Event::GameLobby { app_id, lobby: None });
                crate::ipc::lobby_leave(&conn, app_id, lobby);
                let _ = reply.send(Reply::Ok);
            }
            Request::LobbyList { filters, count } => {
                tokio::spawn(async move {
                    let lobbies = crate::ipc::lobby_list(&conn, app_id, &filters, count).await;
                    let _ = reply.send(Reply::LobbyList { lobbies });
                });
            }
            Request::LobbySetData { lobby, member, data, max_members, kind, flags } => {
                tokio::spawn(async move {
                    let eresult = crate::ipc::lobby_set_data(&conn, app_id, me, lobby, member, &data, max_members, kind, flags).await;
                    let _ = reply.send(Reply::Result { eresult });
                });
            }
            Request::LobbyRefresh { lobby } => {
                crate::ipc::lobby_refresh(&conn, app_id, lobby);
                let _ = reply.send(Reply::Ok);
            }
            Request::LobbyChat { lobby, data } => {
                crate::ipc::lobby_chat(&conn, app_id, lobby, 0, &data);
                let _ = reply.send(Reply::Ok);
            }
            Request::LobbySetOwner { lobby, owner } => {
                crate::ipc::lobby_set_owner(&conn, app_id, lobby, owner);
                let _ = reply.send(Reply::Ok);
            }
            Request::LobbyInvite { lobby, user } => {
                crate::ipc::lobby_invite(&conn, app_id, lobby, user);
                let _ = reply.send(Reply::Ok);
            }
            Request::Signal { to, data, lobby } => {
                crate::ipc::signal(&conn, app_id, me, to, &data, lobby);
                let _ = reply.send(Reply::Ok);
            }
            Request::LbFind { name, create, sort, display } => {
                tokio::spawn(async move {
                    let _ = reply.send(crate::ipc::lb_find(&conn, app_id, &name, create, sort, display).await);
                });
            }
            Request::LbEntries { lb, request, start, end, users } => {
                tokio::spawn(async move {
                    let _ = reply.send(crate::ipc::lb_entries(&conn, app_id, lb, request, start, end, &users).await);
                });
            }
            Request::LbUpload { lb, method, score, details } => {
                tokio::spawn(async move {
                    let _ = reply.send(crate::ipc::lb_upload(&conn, app_id, lb, method, score, &details).await);
                });
            }
            Request::GlobalPercentages => {
                tokio::spawn(async move {
                    let list = crate::ipc::global_percentages(&conn, app_id).await;
                    let _ = reply.send(Reply::Percentages { list });
                });
            }
            Request::Avatar { steam_id, size } => {
                // Default avatar for players we have no persona data for.
                let hash = self.personas.get(&steam_id).and_then(|p| p.avatar_hash.clone()).unwrap_or_else(|| "fef49e7fa7e1997310d705b2a6158ff8dc1cdfeb".into());
                tokio::spawn(async move {
                    let r = match crate::ipc::avatar(&hash, size).await {
                        Some((width, height, rgba)) => Reply::Image { width, height, rgba },
                        None => Reply::Err { message: "avatar unavailable".into() },
                    };
                    let _ = reply.send(r);
                });
            }
            Request::UgcQuery(q) => {
                tokio::spawn(async move {
                    let _ = reply.send(crate::game_ugc::query(&conn, app_id, &q).await);
                });
            }
            Request::UgcSubscribed => {
                tokio::spawn(async move {
                    let _ = reply.send(Reply::UgcIds { ids: crate::game_ugc::subscribed(&conn, app_id, me).await });
                });
            }
            Request::UgcSubscribe { id, list, on } => {
                tokio::spawn(async move {
                    let _ = reply.send(Reply::Result { eresult: crate::game_ugc::subscribe(&conn, app_id, id, list, on).await });
                });
            }
            Request::UgcVote { id, up } => {
                tokio::spawn(async move {
                    let _ = reply.send(Reply::Result { eresult: crate::game_ugc::vote(&conn, id, up).await });
                });
            }
            Request::UgcGetVote { id } => {
                tokio::spawn(async move {
                    let _ = reply.send(crate::game_ugc::get_vote(&conn, id).await);
                });
            }
            Request::UgcCreateItem { consumer_app, file_type } => {
                tokio::spawn(async move {
                    let _ = reply.send(crate::game_ugc::create_item(&conn, app_id, consumer_app, file_type).await);
                });
            }
            Request::UgcUpdateItem(upd) => {
                let cell_id = self.cell_id;
                tokio::spawn(async move {
                    let _ = reply.send(crate::game_ugc::update_item(&conn, app_id, cell_id, &upd).await);
                });
            }
            Request::UgcDeleteItem { id } => {
                tokio::spawn(async move {
                    let _ = reply.send(Reply::Result { eresult: crate::game_ugc::delete_item(&conn, app_id, id).await });
                });
            }
            Request::Inventory(_) if self.link != Link::Online => {
                let _ = reply.send(Reply::Inventory { eresult: 3, items: Vec::new(), ticket: Vec::new() });
            }
            Request::Inventory(op) => {
                tokio::spawn(async move {
                    let _ = reply.send(crate::game_inventory::run(&conn, app_id, me, op).await);
                });
            }
            Request::ItemDefs => {
                let refresh = self.refresh_token.clone();
                let cache_dir = crate::store::config_dir().join("itemdefs");
                tokio::spawn(async move {
                    let _ = reply.send(crate::game_inventory::item_defs(&conn, app_id, me, &refresh, &cache_dir).await);
                });
            }
            Request::InputConfig | Request::InputLayout { .. } => {
                let Some(cache) = self.launch_layouts.get(&app_id).cloned()
                    .filter(|_| self.launch_tokens.get(&app_id) == Some(&token))
                else {
                    let _ = reply.send(Reply::InputConfig { bindings: String::new(), source: String::new() });
                    return;
                };
                let root = self.steam_root.clone()
                    .or_else(|| launch::reg_string("Software\\Valve\\Steam", "SteamPath").map(std::path::PathBuf::from))
                    .unwrap_or_default();
                let dir = self.launched_dirs.get(&app_id).cloned().unwrap_or_default();
                let online = self.link == Link::Online;
                let epoch = self.launch_epoch;
                let Some((instance, live)) = self.layout_authority.get(&app_id).map(|(id, live)| (*id, live.clone())) else {
                    let _ = reply.send(Reply::InputConfig { bindings: String::new(), source: String::new() });
                    return;
                };
                tokio::spawn(async move {
                    let mut cache = cache.lock().await;
                    let current = || live.load(std::sync::atomic::Ordering::Acquire);
                    let (mut generation, mut choice) = crate::input_config::selection(app_id);
                    loop {
                        if !current() { cache.retire_action_foreground(); return; }
                        if cache.current.as_ref().is_some_and(|(current, _)| *current == generation) {
                            break;
                        }
                        let layout = crate::input_config::resolve_layout(
                            online.then_some(&conn), app_id, model::account_id(me), &root, &dir, &choice, None,
                        ).await;
                        let latest = crate::input_config::selection(app_id);
                        if latest.0 == generation {
                            cache.current = Some((generation, layout));
                            break;
                        }
                        (generation, choice) = latest;
                    }
                    if !current() { cache.retire_action_foreground(); return; }
                    // Bind the resolved document to the exact live spawn and login.
                    // This is staging only. No Focus proof in an IPC layout request.
                    cache.bind_action_launch(me, epoch, app_id, &token, instance);
                    if !current() { cache.retire_action_foreground(); return; }
                    let (revision, layout) = cache.current.as_ref().unwrap();
                    let response = match req {
                        Request::InputConfig => Reply::InputConfig { bindings: layout.text.clone(), source: layout.source.clone() },
                        Request::InputLayout { known_revision } if known_revision == Some(*revision) => Reply::Ok,
                        _ => Reply::InputLayout { revision: *revision, bindings: layout.text.clone(), source: layout.source.clone() },
                    };
                    let _ = reply.send(response);
                });
            }
            Request::InputActionContext { revision } => {
                let result = self.action_ipc_layout(app_id, &token, pid).and_then(|(instance, cache)| {
                    cache.action_observation_context(me, self.launch_epoch, app_id, &token, instance, revision)
                });
                let response = match result {
                    Some((instance, layout_sha256)) => Reply::InputActionContext { instance, layout_sha256 },
                    None => Reply::Err { message: "Current action context is unavailable.".into() },
                };
                let _ = reply.send(response);
            }
            Request::InputActionObserved(observation) => {
                let accepted = self.action_ipc_layout(app_id, &token, pid).is_some_and(|(instance, cache)| {
                    cache.record_action_observation(me, self.launch_epoch, app_id, &token, instance, pid, &observation)
                });
                let _ = reply.send(if accepted { Reply::Ok } else {
                    Reply::Err { message: "Action observation is no longer current.".into() }
                });
            }
            Request::InputLayoutApplied { revision } => {
                if self.launch_tokens.get(&app_id) == Some(&token)
                    && let Some(mut cache) = self.launch_layouts.get(&app_id).and_then(|c| c.try_lock().ok())
                    && crate::input_config::selection(app_id).0 == revision
                    && let Some((_, layout)) = cache.current.as_ref().filter(|(current, _)| *current == revision)
                {
                    if cache.acknowledged != Some(revision) {
                        _sink(Event::ControllerLayoutApplied { app_id, source: layout.source.clone() });
                        cache.acknowledged = Some(revision);
                        cache.acknowledge_action_layout(revision); // Transport acknowledgment only.
                    }
                    let _ = reply.send(Reply::Ok);
                }
            }
            Request::Overlay { dialog, target } => {
                _sink(Event::GameOverlay { app_id, dialog, target });
                let _ = reply.send(Reply::Ok);
            }
            Request::TextInputOpen {
                request_id,
                kind,
                input_mode,
                line_mode,
                description,
                char_max,
                existing_text,
                rect,
            } => {
                let floating = kind == crate::ipc::protocol::TextInputKind::Floating;
                let key = crate::text_request::TextRequestKey { app_id, token: token.clone(), pid, request_id };
                if !self.ipc.begin_text(key, floating) {
                    let _ = reply.send(Reply::Err { message: "text request is not current".into() });
                    return;
                }
                _sink(Event::GameTextInputOpen {
                    app_id,
                    token,
                    pid,
                    request_id,
                    floating,
                    password: input_mode == 1,
                    multiline: line_mode == 1,
                    description,
                    char_max,
                    existing_text,
                    rect,
                });
                let _ = reply.send(Reply::Ok);
            }
            Request::TextInputDismiss { request_id } => {
                let key = crate::text_request::TextRequestKey { app_id, token: token.clone(), pid, request_id };
                if self.ipc.dismiss_text(&key) {
                    _sink(Event::GameTextInputDismiss { app_id, token, pid, request_id });
                }
                let _ = reply.send(Reply::Ok);
            }
            Request::GameInvite { friend, connect } => {
                // Official clients drop invite markup from other clients; a
                // steam://run link arrives as a normal, clickable message.
                self.send_message(friend, invite_link(app_id, &connect), chat_sink);
                let _ = reply.send(Reply::Ok);
            }
            Request::ServerList { filter, max } => {
                tokio::spawn(async move {
                    let _ = reply.send(crate::game_servers::list(&conn, app_id, &filter, max).await);
                });
            }
            Request::FavoriteServers { history } => {
                let account_id = model::account_id(self.me);
                let ipc_root=ipc_root();
                let lists = if private {
                    match qa_server_lists(&ipc_root, account_id, app_id) {
                        Ok(lists) => lists,
                        Err(message) => { let _ = reply.send(Reply::Err { message }); return; }
                    }
                } else { local::servers::load_lists(&ipc_root, account_id) };
                let src = if history { &lists.history } else { &lists.favorites };
                let flag = if history { 2 } else { 1 };
                let servers = src
                    .iter()
                    .filter_map(|s| {
                        if private && s.app_id != app_id { return None; }
                        let (ip, port) = local::servers::parse_ipv4_port(&s.addr)?;
                        Some(crate::ipc::protocol::FavoriteServer {
                            app_id: s.app_id,
                            ip,
                            conn_port: port,
                            query_port: port,
                            flags: flag,
                            last_played: u32::try_from(s.last_played).unwrap_or(u32::MAX),
                        })
                    })
                    .collect();
                let _ = reply.send(Reply::FavoriteServers { servers });
            }
            Request::FavoriteServerAdd(srv) => {
                // Private mutations were explicitly rejected above (the
                // ordinary path-based writer cannot pin game-created parents).
                let root = ipc_root();
                let account_id = model::account_id(self.me);
                let port = if srv.query_port != 0 { srv.query_port } else { srv.conn_port };
                let addr = local::servers::format_ipv4_port(srv.ip, port);
                let entry = local::servers::SavedServer {
                    addr,
                    name: String::new(),
                    app_id: srv.app_id,
                    game_dir: String::new(),
                    last_played: u64::from(srv.last_played),
                };
                if srv.flags & 2 != 0 {
                    let _ = local::servers::record_history(&root, account_id, entry.clone());
                }
                if srv.flags & 1 != 0 || srv.flags == 0 {
                    let _ = local::servers::add_favorite(&root, account_id, entry);
                }
                let _ = reply.send(Reply::Ok);
            }
            Request::FavoriteServerRemove { app_id: _, ip, conn_port, query_port, flags } => {
                let root = ipc_root();
                let account_id = model::account_id(self.me);
                let q_addr = local::servers::format_ipv4_port(ip, query_port);
                let c_addr = local::servers::format_ipv4_port(ip, conn_port);
                let mut lists = local::servers::load_lists(&root, account_id);
                if flags & 1 != 0 || flags == 0 {
                    lists.favorites.retain(|s| s.addr != q_addr && s.addr != c_addr);
                }
                if flags & 2 != 0 {
                    lists.history.retain(|s| s.addr != q_addr && s.addr != c_addr);
                }
                let _ = local::servers::save_lists(&root, account_id, &lists);
                let _ = reply.send(Reply::Ok);
            }
            Request::FriendServers { app_id: filter_app } => {
                let servers = self
                    .personas
                    .values()
                    .filter(|p| filter_app == 0 || p.game_app_id == Some(filter_app))
                    .filter_map(|p| {
                        let srv = p.server.as_deref()?;
                        let (ip, port) = local::servers::parse_ipv4_port(srv)?;
                        Some(crate::ipc::protocol::GameServer {
                            ip,
                            query_port: port,
                            game_port: port,
                            app_id: p.game_app_id.unwrap_or(filter_app),
                            name: p.name.clone(),
                            ..Default::default()
                        })
                    })
                    .collect();
                let _ = reply.send(Reply::Servers { servers });
            }
            Request::PlayedWith { steam_id } => {
                let time = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.as_secs())
                    .unwrap_or(0);
                _sink(Event::CoplayRecorded { steam_id, app_id, time });
                let _ = reply.send(Reply::Ok);
            }
            Request::PromoItems if self.link != Link::Online => {
                let _ = reply.send(Reply::PromoItems { eresult: 3, defs: Vec::new() });
            }
            Request::PromoItems => {
                tokio::spawn(async move {
                    let _ = reply.send(crate::game_inventory::promo_items(&conn, app_id, me).await);
                });
            }
            Request::UgcDownload { id } => {
                let dir = self.launched_dirs.get(&app_id).cloned().unwrap_or_default();
                let cell = self.download_cell.unwrap_or(self.cell_id);
                tokio::spawn(async move {
                    let _ = reply.send(crate::game_ugc::download(&conn, app_id, me, id, &dir, cell).await);
                });
            }
            Request::Http { method, url, headers, params, body, timeout_ms } => {
                tokio::spawn(async move {
                    let _ = reply.send(crate::ipc::http_request(method, &url, &headers, &params, body, timeout_ms).await);
                });
            }
            Request::EncryptedTicket { data } => {
                tokio::spawn(async move {
                    let r = match crate::ipc::encrypted_ticket(&conn, app_id, &data).await {
                        Ok(data) => Reply::Bytes { data },
                        Err(message) => Reply::Err { message },
                    };
                    let _ = reply.send(r);
                });
            }
            Request::NetworkingCert { public_key } => {
                tokio::spawn(async move {
                    let _ = reply.send(crate::ipc::networking_cert(&conn, app_id, &public_key).await);
                });
            }
            Request::Rendezvous { to, data } => {
                crate::ipc::rendezvous(&conn, app_id, me, to, &data);
                let _ = reply.send(Reply::Ok);
            }
        }
    }

    fn my_name(&self) -> String {
        self.personas.get(&self.me).map(|p| p.name.clone()).filter(|n| !n.is_empty()).unwrap_or_else(|| self.account.clone())
    }

    fn network_privacy_receipt(&self, app_id: AppId, hello_token: Option<&str>)
        -> Option<crate::network_privacy::LaunchReceipt>
    {
        // Only the existing actual managed launch may publish this preference.
        // No change to IPC authentication or the old friends API.
        if !self.live_social() || self.account == "demo" || !self.running.contains_key(&app_id)
            || hello_token.is_some_and(|token| self.launch_tokens.get(&app_id).map(String::as_str) != Some(token))
        {
            return None;
        }
        self.network_privacy_launches.get(&app_id)?.receipt(self.voice.friends_ready)
    }

    /// What a game learns about the player at start-up.
    fn ipc_session(&self, app_id: AppId, steam_root: &std::path::Path) -> crate::ipc::protocol::Session {
        use crate::ipc::protocol::{Friend, Session};
        let install_dir = self.launched_dirs.get(&app_id).cloned().unwrap_or_default();
        let (language, beta, build_id) = crate::ipc::manifest_info(app_id, &install_dir);
        // Native content publishes its language only after mounting. A saved
        // UserConfig choice may survive deferral or cancellation, so never
        // report that choice as the proved language on a native relaunch.
        let native = crate::STANDALONE_ARM && launch::odin_sway_direct_resolution();
        let mounted = (native && self.me != 0 && self.launch_epoch != 0 && self.account != "demo")
            .then(|| crate::ipc::manifest_language_content(app_id, &install_dir))
            .flatten();
        let language = if native {
            mounted.as_ref().and_then(|receipt| crate::game_language::runtime_mounted_language(
                self.me, self.launch_epoch, app_id, &install_dir, receipt,
            ))
        } else {
            language.as_deref()
        };
        let ui_language = crate::ipc::steam_ui_language().unwrap_or_else(|| "english".into());
        let languages = crate::game_language::for_runtime(self.apps.get(&app_id), language, Some(&ui_language));
        let me = self.personas.get(&self.me);
        let odin_session = std::env::var("AURORA_ODIN_SESSION").as_deref() == Ok("1");
        let big_picture = odin_session || std::env::args().any(|a| a == "--big-picture");
        Session {
            app_id,
            steam_id: self.me,
            account: self.account.clone(),
            persona_name: me
                .map(|p| p.name.clone())
                .filter(|n| !n.is_empty())
                .or_else(|| store::find(&self.account).map(|a| a.persona_name).filter(|n| !n.is_empty()))
                .unwrap_or_else(|| self.account.clone()),
            country: self.country.clone(),
            game_language: languages.current,
            available_game_languages: languages.available,
            ui_language,
            level: 0,
            owned: self.apps.keys().copied().collect(),
            dlc: self.apps.values().filter(|a| a.parent == Some(app_id)).map(|a| (a.app_id, a.name.clone())).collect(),
            friends: self
                .friends
                .iter()
                .map(|(id, rel)| {
                    let p = self.personas.get(id);
                    let online = self.link == Link::Online;
                    Friend {
                        steam_id: *id,
                        name: p.map(|p| p.name.clone()).unwrap_or_default(),
                        state: if online { p.map(|p| p.state.as_u32()).unwrap_or(0) } else { 0 },
                        relationship: relationship_code(*rel),
                        game: if online { p.and_then(|p| p.game_app_id).unwrap_or(0) } else { 0 },
                    }
                })
                .collect(),
            install_dir: install_dir.to_string_lossy().into_owned(),
            steam_root: steam_root.to_string_lossy().into_owned(),
            build_id,
            beta,
            stats: None,
            offline: self.link != Link::Online,
            overlay_enabled: true,
            big_picture,
            steam_deck: odin_session,
            steam_networking_share_ip: crate::network_privacy::receipt_mode(
                self.network_privacy_receipt(app_id, None).as_ref()),
        }
    }
}

fn private_launch_metadata_matches(requested: AppId, metadata: Option<AppId>) -> bool {
    requested != 0 && metadata == Some(requested)
}

// The caller enters this path only under the store's existing private-play
// scope. A missing observer is a refusal, not a legacy route. The prepared
// value itself is carried to the caller; no synthetic witness is created.
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn require_private_native_probe<T>(
    requested: AppId, metadata: AppId, private_root: bool, mode: &crate::LaunchMode,
    native_sway: bool, prepare: impl FnOnce() -> Result<Option<T>, &'static str>,
) -> Result<T, &'static str> {
    if !private_launch_metadata_matches(requested, Some(metadata)) || !private_root {
        return Err("Private QA client-data scope could not be verified.");
    }
    if !matches!(mode, crate::LaunchMode::Aurora) {
        return Err("Private QA play cannot use a different launch mode.");
    }
    if !native_sway {
        return Err("Cannot verify this game's private display or launch scope.");
    }
    prepare()?.ok_or("Cannot verify this game's private display or launch scope.")
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
fn prepare_private_native_probe(requested: AppId, metadata: AppId, mode: &crate::LaunchMode)
    -> Result<LaunchProbe, String> {
    let private_root = store::qa_play_active() && qa_play_client_data(requested)?.is_some();
    require_private_native_probe(requested, metadata, private_root, mode,
        launch::odin_sway_direct_resolution(), || LaunchProbe::prepare(requested)).map_err(str::to_owned)
}

// The store owns scope/identity admission. Never infer normal mode from a
// missing private path, a wrong app or any resolver error.
fn qa_client_data_path(active: bool, scope: std::io::Result<Option<std::path::PathBuf>>) -> Result<Option<std::path::PathBuf>, String> {
    let denied = || "Private QA client-data scope could not be verified.".to_string();
    match (active,scope.map_err(|_| denied())?) {
        (false,None) => Ok(None),
        (true,Some(root)) if root.is_absolute() && root.to_str().is_some()
            && root.components().all(|c| !matches!(c,std::path::Component::ParentDir | std::path::Component::CurDir)) => {
            Ok(Some(root.join("client-data")))
        }
        _ => Err(denied()),
    }
}

fn qa_play_client_data(app_id: AppId) -> Result<Option<std::path::PathBuf>, String> {
    let path = qa_client_data_path(store::qa_play_active(),store::qa_play_root(app_id))?;
    if let Some(path)=path.as_ref() {
        #[cfg(all(target_os="linux",target_arch="aarch64"))]
        {
            use std::os::unix::fs::MetadataExt;
            let denied=|| "Private QA client-data directory identity could not be verified.".to_string();
            let parent=path.parent().ok_or_else(denied)?;
            let base=std::fs::symlink_metadata(parent).map_err(|_|denied())?;
            let data=std::fs::symlink_metadata(path).map_err(|_|denied())?;
            if !base.is_dir() || !data.is_dir() || base.uid()!=unsafe{libc::geteuid()}
                || data.uid()!=base.uid() || data.dev()!=base.dev() || data.mode()&0o7777!=0o700 {
                return Err(denied());
            }
        }
        #[cfg(not(all(target_os="linux",target_arch="aarch64")))]
        { let _=path; return Err("Private QA client-data is unsupported on this platform.".into()); }
    }
    Ok(path)
}

#[cfg(test)]
mod w114_private_qa_session_tests {
    use super::*;
    use crate::ipc::protocol::{FavoriteServer,InventoryOp,Request};
    use std::{io,path::PathBuf};

    fn private_fixture() -> PathBuf {
        #[cfg(windows)]
        { PathBuf::from(r"C:\qa-synthetic\one-game") }
        #[cfg(not(windows))]
        { PathBuf::from("/qa-synthetic/one-game") }
    }

    #[test]
    fn w114_qa_ipc_scope_never_converts_wrong_app_missing_path_or_identity_failure_into_normal_root() {
        let root=private_fixture();
        assert_eq!(qa_client_data_path(false,Ok(None)),Ok(None));
        assert_eq!(qa_client_data_path(true,Ok(Some(root.clone()))),Ok(Some(root.join("client-data"))));
        assert!(qa_client_data_path(true,Ok(None)).is_err());
        assert!(qa_client_data_path(false,Ok(Some(root.clone()))).is_err());
        for active in [false,true] {
            assert!(qa_client_data_path(active,Err(io::ErrorKind::PermissionDenied.into())).is_err());
            assert!(qa_client_data_path(active,Err(io::ErrorKind::NotFound.into())).is_err());
        }
        for bad in [PathBuf::new(),PathBuf::from("relative/root"),root.join("..").join("real") ] {
            assert!(qa_client_data_path(true,Ok(Some(bad))).is_err());
        }
        // Scope's expected-app rejection is an Err, not normal mode. No real
        // root, userdata, environment setting, or file is read by this test.
        let resolve=|id| if id==17 { Ok(Some(root.clone())) } else { Err(io::ErrorKind::PermissionDenied.into()) };
        assert!(qa_client_data_path(true,resolve(17)).unwrap().is_some());
        assert!(qa_client_data_path(true,resolve(18)).is_err());
    }

    #[test]
    fn w51_private_launch_admits_only_exact_root_native_aurora_and_actual_probe() {
        use crate::LaunchMode::*;
        let calls = std::cell::Cell::new(0);
        let prepare = || { calls.set(calls.get() + 1); Ok(Some(17_u64)) };
        for (requested, metadata, scope, sway, mode) in [
            (17, 18, true, true, Aurora),
            (0, 0, true, true, Aurora),
            (17, 17, false, true, Aurora),
            (17, 17, true, false, Aurora),
            (17, 17, true, true, OfficialSteam { anti_cheat: "fixture".into() }),
            (17, 17, true, true, HeadlessHost { steam_drm: false }),
            (17, 17, true, true, NoSteam { reason: "fixture".into() }),
        ] {
            assert!(require_private_native_probe(requested, metadata, scope, &mode, sway, prepare).is_err());
        }
        assert_eq!(calls.get(), 0, "no prepare after an invalid private plan");
        assert!(require_private_native_probe(17, 17, true, &Aurora, true, || Ok(None::<u64>)).is_err());
        assert_eq!(require_private_native_probe(17, 17, true, &Aurora, true, || Err::<Option<u64>, _>("busy")), Err("busy"));
        assert_eq!(require_private_native_probe(17, 17, true, &Aurora, true, prepare), Ok(17));
        assert_eq!(calls.get(), 1);
        assert!(!private_launch_metadata_matches(17, None));
    }

    #[test]
    fn w114_qa_ipc_requires_current_running_game_owner_and_launch_token() {
        assert!(qa_ipc_current(17,42,true,Some("current"),"current"));
        assert!(!qa_ipc_current(0,42,true,Some("current"),"current"));
        assert!(!qa_ipc_current(17,0,true,Some("current"),"current"));
        assert!(!qa_ipc_current(17,42,false,Some("current"),"current"));
        assert!(!qa_ipc_current(17,42,true,None,"current"));
        assert!(!qa_ipc_current(17,42,true,Some("new"),"old"));
        assert!(!qa_ipc_current(17,42,true,Some(""),""));
    }

    #[test]
    fn w114_qa_ipc_allows_read_and_existing_auth_only_and_explicitly_denies_risky_mutations() {
        let id=17;
        assert!(qa_ipc_request_allowed(&Request::Hello,id).is_ok());
        assert!(qa_ipc_request_allowed(&Request::FavoriteServers{history:true},id).is_ok());
        assert!(qa_ipc_request_allowed(&Request::UserStats{steam_id:42},id).is_ok());
        assert!(qa_ipc_request_allowed(&Request::AuthTicket{identity:String::new()},id).is_ok());
        assert!(qa_ipc_request_allowed(&Request::BeginAuth{steam_id:42,ticket:vec![]},id).is_ok());
        assert!(qa_ipc_request_allowed(&Request::Inventory(InventoryOp::All),id).is_ok());
        assert!(qa_ipc_request_allowed(&Request::Inventory(InventoryOp::ByIds(vec![8])),id).is_ok());
        assert!(qa_ipc_request_allowed(&Request::LbFind{name:"board".into(),create:false,sort:0,display:0},id).is_ok());
        for request in [
            Request::SteamDrm,
            Request::StoreStats{stats:vec![(1,2)],crc:3,reset:false},
            Request::AchievementsUnlocked{unlocks:vec![]},
            Request::RichPresence{pairs:vec![]},
            Request::Inventory(InventoryOp::Consume{item:1,quantity:1}),
            Request::Inventory(InventoryOp::Promo(vec![])),
            Request::LbFind{name:"board".into(),create:true,sort:0,display:0},
            Request::LbUpload{lb:1,method:1,score:2,details:vec![]},
            Request::UgcDownload{id:3}, Request::UgcDeleteItem{id:3},
            Request::ItemDefs, Request::InputConfig, Request::InputLayout{known_revision:None},
            Request::InputLayoutApplied{revision:1}, Request::GameInvite{friend:42,connect:String::new()},
            Request::FavoriteServerAdd(FavoriteServer{app_id:id,..Default::default()}),
            Request::FavoriteServerRemove{app_id:id,ip:1,conn_port:2,query_port:2,flags:1},
            Request::Http{method:1,url:String::new(),headers:vec![],params:vec![],body:None,timeout_ms:10},
        ] { assert!(qa_ipc_request_allowed(&request,id).is_err()); }
        assert_eq!(qa_ipc_request_allowed(&Request::FavoriteServerAdd(FavoriteServer{app_id:18,..Default::default()}),id),
            Err("Private QA server entry is for a different app."));
        assert_eq!(qa_ipc_request_allowed(&Request::FavoriteServerRemove{app_id:18,ip:1,conn_port:2,query_port:2,flags:1},id),
            Err("Private QA server entry is for a different app."));
    }
}

fn qa_ipc_current(app_id: AppId, owner: SteamId, running: bool, expected: Option<&str>, token: &str) -> bool {
    app_id!=0 && owner!=0 && running && !token.is_empty() && expected==Some(token)
}

// Exhaustive on purpose: a future game RPC needs an explicit QA review.
// Preserve the original authorization requests; do not substitute success,
// infer ownership, launch another route, upload or mutate shared state.
fn qa_ipc_request_allowed(req: &crate::ipc::protocol::Request, app_id: AppId) -> Result<(), &'static str> {
    use crate::ipc::protocol::{InventoryOp,Request::*};
    const DENIED:&str="This game request is unavailable during private QA play.";
    match req {
        Hello | UserStats { .. } | CurrentPlayers | AuthTicket { .. } | AuthTicketWait { .. }
        | CancelTicket { .. } | BeginAuth { .. } | EndAuth { .. } | EncryptedTicket { .. }
        | NetworkingCert { .. } | Poll | LobbyList { .. } | LbFind { create:false,.. }
        | LbEntries { .. } | GlobalPercentages | Avatar { .. } | UgcQuery(_) | UgcSubscribed
        | UgcGetVote { .. } | Inventory(InventoryOp::All | InventoryOp::ByIds(_)) | PromoItems
        | ServerList { .. } | FavoriteServers { .. } | FriendServers { .. }
        | Overlay { .. } | TextInputOpen { .. } | TextInputDismiss { .. } => Ok(()),
        // Ordinary server-history writers follow path parents created by the
        // game. Do not use them under isolation or claim a write succeeded.
        FavoriteServerAdd(srv) if srv.app_id!=app_id => Err("Private QA server entry is for a different app."),
        FavoriteServerRemove { app_id: other,.. } if *other!=app_id => Err("Private QA server entry is for a different app."),
        FavoriteServerAdd(_) | FavoriteServerRemove { .. } => Err("Private QA server-history writes are unavailable."),
        SteamDrm => Err("Private QA play cannot switch to a DRM relaunch route. The game must use its normal authorized launch."),
        StoreStats { .. } | AchievementsUnlocked { .. } | RichPresence { .. }
        | LobbyCreate { .. } | LobbyJoin { .. } | LobbyLeave { .. } | LobbySetData { .. }
        | LobbyRefresh { .. } | LobbyChat { .. } | LobbySetOwner { .. } | LobbyInvite { .. }
        | Signal { .. } | LbFind { create:true,.. } | LbUpload { .. } | Http { .. }
        | UgcSubscribe { .. } | UgcVote { .. } | UgcDownload { .. } | UgcCreateItem { .. }
        | UgcUpdateItem(_) | UgcDeleteItem { .. } | Inventory(_) | ItemDefs
        | PlayedWith { .. } | InputConfig | InputLayout { .. } | InputLayoutApplied { .. }
        | InputActionContext { .. } | InputActionObserved(_)
        | GameInvite { .. } | Rendezvous { .. } => Err(DENIED),
    }
}

#[cfg(all(target_os="linux",target_arch="aarch64"))]
fn qa_server_lists(root:&std::path::Path, account_id:u32, app_id:AppId) -> Result<local::servers::ServerBrowserLists,String> {
    use rustix::{fs::{open,openat2,Mode,OFlags,ResolveFlags},io::Errno};
    use std::{fs::File,io::Read,os::unix::fs::MetadataExt};
    let denied=|| "Private QA server-history path could not be verified.".to_string();
    if account_id==0 { return Err(denied()); }
    // Pin the private parent, resolve only this relative path, no links or
    // nested mount crossing. Unlike the normal load_lists(), fail on malformed
    // or unexpected data rather than disguising errors as an empty browser.
    let before=std::fs::symlink_metadata(root).map_err(|_|denied())?;
    let directory=File::from(open(root,OFlags::RDONLY|OFlags::DIRECTORY|OFlags::NOFOLLOW|OFlags::CLOEXEC,Mode::empty()).map_err(|_|denied())?);
    let pinned=directory.metadata().map_err(|_|denied())?;
    if !matches!(qa_play_client_data(app_id),Ok(Some(ref checked)) if checked.as_path()==root) {return Err(denied());}
    let current=std::fs::symlink_metadata(root).map_err(|_|denied())?;
    if !before.is_dir() || !pinned.is_dir() || !current.is_dir() || before.dev()!=pinned.dev() || before.ino()!=pinned.ino()
        || current.dev()!=pinned.dev() || current.ino()!=pinned.ino() || pinned.uid()!=unsafe{libc::geteuid()}
        || pinned.mode()&0o7777!=0o700 {return Err(denied());}
    let relative=format!("userdata/{account_id}/7/remote/serverbrowser_hist.vdf");
    let file=match openat2(&directory,relative.as_str(),OFlags::RDONLY|OFlags::NOFOLLOW|OFlags::NONBLOCK|OFlags::CLOEXEC,
        Mode::empty(),ResolveFlags::BENEATH|ResolveFlags::NO_SYMLINKS|ResolveFlags::NO_XDEV) {
        Ok(fd)=>File::from(fd),
        Err(Errno::NOENT)=>return Ok(local::servers::ServerBrowserLists::default()),
        Err(_)=>return Err(denied()),
    };
    const MAX:u64=4*1024*1024;
    let meta=file.metadata().map_err(|_|denied())?;
    if !meta.is_file() || meta.uid()!=pinned.uid() || meta.dev()!=pinned.dev() || meta.nlink()!=1 || meta.len()>MAX {return Err(denied());}
    let mut bytes=String::new();
    file.take(MAX+1).read_to_string(&mut bytes).map_err(|_|denied())?;
    if bytes.len() as u64>MAX {return Err(denied());}
    local::servers::parse_vdf(&bytes).map_err(|_|denied())
}

#[cfg(not(all(target_os="linux",target_arch="aarch64")))]
fn qa_server_lists(_root:&std::path::Path,_account_id:u32,_app_id:AppId) -> Result<local::servers::ServerBrowserLists,String> {
    Err("Private QA server history is unsupported on this platform.".into())
}

/// Reset per-connection Cloud policy, pending reviews, and pooled HTTPS proxy
/// connections at a link disconnect or reconnect boundary so stale proxy tunnels
/// never survive across a session reconnect while `STEAMINRUST_PROXY` stays intact.
fn reset_cloud_transport_on_link_transition(
    auto_cloud: &mut cloud_policy::Policy,
    cloud_reviews: &mut HashMap<AppId, crate::cloud::Review>,
    reconnecting_online: bool,
) {
    if reconnecting_online {
        auto_cloud.reconnect();
    } else {
        auto_cloud.disconnect();
    }
    cloud_reviews.clear();
    crate::cloud::evict_http_client();
}

/// Connection changes and the offline cache.
impl Online {
    fn schedule_catalog_retry(&mut self, retry_tx: &mpsc::UnboundedSender<(SteamId, u64, CatalogKey)>) {
        if self.link != Link::Online || self.me == 0 {
            return;
        }
        self.catalog_retry.cancel_timer();
        let Some((attempt, delay, key)) = self.catalog_retry.next_retry() else {
            tracing::warn!(
                max_attempts = MAX_CATALOG_RETRY_ATTEMPTS,
                "PICS catalog incomplete after max retries; keeping previous library and checkpoint untouched"
            );
            return;
        };
        tracing::info!(
            attempt,
            max_attempts = MAX_CATALOG_RETRY_ATTEMPTS,
            delay_secs = delay.as_secs(),
            "UpdatesJob: apps still needs updates, scheduling bounded PICS retry"
        );
        let (tx, owner, generation) = (retry_tx.clone(), self.me, self.generation);
        self.catalog_retry.pending_timer = Some(tokio::spawn(async move {
            tokio::time::sleep(delay).await;
            let _ = tx.send((owner, generation, key));
        }));
    }

    fn retire_manual_intent(&mut self) {
        self.manual_requests.clear();
        self.free_tools.disconnect();
        #[cfg(all(target_os="linux",target_arch="aarch64"))]
        for req in self.queue.iter_mut().chain(self.held.rows.iter_mut().map(|r|&mut r.request)) {
            if let Some(t)=req.target.as_mut() { t.retry=None; t.pending_retry=None; }
        }
    }

    fn retire_store_os(&mut self, sink: &Sink) {
        if let Some(base) = self.store_os.retire(&self.apps) {
            sink(Event::Apps(base));
        }
    }

    fn set_link(&mut self, link: Link, sink: &Sink) {
        if self.link != link {
            if crate::LegacyLinkKind::of(self.link) != crate::LegacyLinkKind::of(link) {
                self.legacy_link_floor = legacy_link_order();
            }
            if link!=Link::Online {
                self.home_thread_family.retire();
                self.network_privacy_login.retire();
                self.retire_store_os(sink);
                self.discovery_reads.retire();
                self.family_launch.retire();
                self.family_launch = Default::default();
                self.store_recs_attempt = 0;
                self.beta_access.retire();
                self.retire_cloud_choices(sink);
                self.download_settings_seen = [0; 2];
                self.peer_content_settings.retire();
                self.notification_preferences.retire();
                self.private_apps.retire();
                self.retire_manual_intent();
                self.manual_catalog.retire();
                self.apps_fresh=false;
            }
            // GoOffline while a reconnect is pending does not call drop_connection.
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            if link == Link::Offline { self.held.disconnected(false); }
            self.link = link;
            sink(Event::Link(link));
        }
    }

    fn retire_layout_launch(&mut self, app: AppId) {
        if let Some((_, live)) = self.layout_authority.remove(&app) {
            live.store(false, std::sync::atomic::Ordering::Release);
        }
        if let Some(cache) = self.launch_layouts.remove(&app) {
            if let Ok(cache) = cache.try_lock() { cache.retire_action_foreground(); }
            // An async resolver still holding the lock sees the retired flag
            // before/after binding and cannot publish a current action set.
        }
    }

    /// Stop using the connection: it dropped, or the player chose "Go offline".
    /// Games keep running; their time from now on is kept here.
    fn drop_connection(&mut self, sink: &Sink, next_link: Link) -> (mpsc::UnboundedSender<Packet>, net::connection::Events) {
        let offline_mode = next_link == Link::Offline;
        self.private_apps.retire();
        self.inspection_epoch.retire();
        self.revoke_frozen_dlc(sink);
        for app in self.layout_authority.keys().copied().collect::<Vec<_>>() {
            self.retire_layout_launch(app);
        }
        self.voice.retire();
        self.active_groups.retire();
        self.web = Default::default();
        self.sale_rules.clear();
        self.sale_assets.clear();
        self.quote_events = None;
        self.wallet_currency = None;
        self.osk_read = OskListRead::default();
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        { self.collection_epoch = None; }
        self.workshop_events = std::sync::Arc::new(login_events::LoginEvents::new(sink));
        self.profile_read = None;
        self.profile_events = login_events::LoginEvents::new(sink);
        self.discovery_reads.retire();
        self.family_events = login_events::LoginEvents::new(sink);
        self.family_launch.retire();
        self.family_launch = Default::default();
        self.store_recs_attempt = 0;
        self.inbox = Inbox::default();
        self.cart = Default::default();
        self.inventory_writes = Default::default();
        self.review_scope = Default::default();
        self.wishlist = Default::default();
        reset_cloud_transport_on_link_transition(&mut self.auto_cloud, &mut self.cloud_reviews, false);
        for (app_id, (_, turn)) in std::mem::take(&mut self.cloud_active) {
            self.cancel_cloud(app_id, turn, sink);
        }
        if self.cache_dirty {
            self.save_cache();
        }
        self.catalog_worker.cancel();
        self.retire_manual_intent();
        self.manual_catalog.retire();
        self.apps_fresh=false;
        self.catalog_retry.clear_on_disconnect();
        self.cache_refresh.disconnected();
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        {
            self.held.leave();
            self.held.disconnected(self.link == Link::Online && matches!(next_link, Link::Reconnecting { .. }));
            self.held.catalog_ready = false;
            self.apps_fresh = false;
            self.downloads_restored = false;
            self.publish_held(sink);
        }
        crate::state::retire_presence(self.me, self.personas.values_mut());
        self.conn = Connection::closed();
        let _ = self.conn_tx.send(self.conn.clone());
        self.generation += 1;
        self.legacy_link_floor = legacy_link_order();
        self.handoffs.invalidate();
        self.join_epoch.invalidate();
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        self.steam_exit.invalidate();
        self.probing = false;
        self.from_offline = false;
        let now = unix_now();
        for app in self.running.keys() {
            if !store::qa_play_active() && !self.official.contains_key(app) && !self.pending_play.contains(app) {
                self.unconnected_play.entry(*app).or_insert((now, offline_mode));
            }
        }
        // Downloads wait for the connection (Steam pauses them too).
        if let Some((_, p)) = &self.active {
            if !p.paused.swap(true, std::sync::atomic::Ordering::Relaxed) {
                self.auto_paused = true;
            }
        }
        self.set_link(next_link, sink);
        quiet_events()
    }

    /// Signed in again on a new connection: same session for the UI.
    fn reconnected(&mut self, conn: Connection, info: Logon, sink: &Sink) {
        tracing::info!("reconnected to Steam");
        self.inspection_epoch.retire();
        self.conn = conn;
        let _ = self.conn_tx.send(self.conn.clone());
        self.generation += 1;
        self.handoffs.invalidate();
        self.join_epoch.on_reconnect(self.me);
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        self.steam_exit.invalidate();
        self.last_rx = std::time::Instant::now();
        self.probing = false;
        self.from_offline = false;
        debug_assert_eq!(self.me, info.steam_id);
        self.cell_id = info.cell_id;
        self.auth = crate::ipc::Auth::new(info.public_ip);
        self.web = Default::default();
        self.record_active_unconnected_play();
        reset_cloud_transport_on_link_transition(&mut self.auto_cloud, &mut self.cloud_reviews, true);
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        {
            self.family_since = crate::download::held::ticket();
            self.workshop_since = crate::download::held::ticket();
            self.held.recovered();
            // The immutable generation + membership must reach the UI before Online.
            self.publish_held(sink);
        }
        // Retire any reads issued while disconnected before announcing the new transport.
        self.profile_read = None;
        self.profile_events = login_events::LoginEvents::new(sink);
        self.discovery_reads.retire();
        self.set_link(Link::Online, sink);
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        { self.collection_epoch = Some((crate::download::held::ticket(), login_events::LoginEvents::new(sink))); }
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        self.move_scope.retire();
        sink(Event::LoggedIn { steam_id: self.me, account: self.account.clone() });
        for work in self.integrity_verifies.values() { work.cancel(); }
        self.launch_epoch = next_launch_epoch();
        let live = self.live_social() && self.account != "demo";
        self.network_privacy_login.bind(self.me, self.launch_epoch, live);
        self.legacy_link_floor = legacy_link_order();
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        self.move_scope.bind(self.me, self.launch_epoch);
        self.download_settings_seen = [0; 2];
        self.peer_content_settings.retire();
        self.notification_preferences.retire();
        self.cloud_review_origins.clear();
        sink(Event::LaunchEpoch { owner: self.me, epoch: self.launch_epoch });
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        if let Some(ticket) = self.stop_reviews.rebind(self.me, self.launch_epoch, &self.stop_flags) {
            if self.stop_routes.get(&ticket.app_id)
                .is_some_and(|gate| gate.normal_exit_ready(ticket.app_id, self.playing)) {
                sink(Event::StopReviewReady { ticket });
            } else {
                self.stop_reviews.revoke(ticket.app_id);
            }
        }
        self.connected(sink);
        self.refresh_active_throttle(sink);
        self.flush_offline(sink);
        self.send_offline_lists(sink);
    }

    /// What a fresh connection needs: our status, the game we're in, level
    /// and notifications. Steam sends licenses, friends and personas itself.
    fn connected(&mut self, sink: &Sink) {
        let live = self.live_social() && self.account != "demo";
        let conn = &self.conn;
        self.osk_read.begin(self.me, self.launch_epoch, live, || {
            conn.send(GET_OSK_LIST, &CMsgClientGetEmoticonList::default()).is_ok()
        });
        // A fresh immutable family source for this transport. Old workers
        // may only hold the retired instance, even for the same SteamID.
        self.family_launch.retire();
        self.family_launch = crate::family::FamilyLaunchSnapshot::connected(self.me, self.launch_epoch);
        self.store_recs_attempt = 0;
        self.home_thread_family.retire();
        self.home_thread_family = HomeThreadFamily::connected();
        let thread_family = self.home_thread_family.clone();
        let family_sink = self.family_launch.sink(sink);
        let me = self.me;
        let scoped_family_sink: Sink = Arc::new(move |event| {
            thread_family.observe(me, &event);
            family_sink(event);
        });
        self.family_events = login_events::LoginEvents::new(&scoped_family_sink);
        // A new actual login/CM connection, never a resumption of the old call.
        self.active_groups.retire();
        self.active_groups = Default::default();
        if self.live_social() {
            self.active_groups.bind_history_view(self.me, self.launch_epoch);
            self.voice.bind(self.conn.clone(), self.me, self.active_groups.clone(), sink);
        } else {
            self.voice.retire();
            self.active_groups.retire();
        }
        self.cart.connected(sink);
        self.inventory_writes.ready(self.me, sink);
        self.wishlist.connected(sink);
        let _ = set_persona(&self.conn, self.persona_state);
        if let Some(app) = self.playing {
            let _ = games_played(&self.conn, Some(app));
        }
        let (conn, sink2) = (self.conn.clone(), sink.clone());
        tokio::spawn(async move {
            let r: Result<CPlayerGetGameBadgeLevelsResponse, _> = conn.call("Player.GetGameBadgeLevels#1", &CPlayerGetGameBadgeLevelsRequest { appid: Some(0) }).await;
            if let Ok(r) = r {
                sink2(Event::Level(r.player_level()));
            }
        });
        self.load_notifications();
        crate::chat_groups::load_my_groups(self.conn.clone(), self.me, self.active_groups.clone(), sink.clone());
        let (conn_fam, sink_fam, me_fam, family_gate) = (
            self.conn.clone(),
            self.family_events.events.clone(),
            self.me,
            self.family_gate.clone(),
        );
        let fam_lang = crate::ipc::preferred_steam_ui_language().unwrap_or("english").to_owned();
        tokio::spawn(async move {
            reload_family(&family_gate, &conn_fam, &sink_fam, me_fam, &fam_lang).await;
        });
        let (conn_msg, sink_msg, me_base) = (self.conn.clone(), sink.clone(), self.me & 0xFFFF_FFFF_0000_0000);
        tokio::spawn(async move {
            let req = CFriendsMessagesGetActiveMessageSessionsRequest {
                only_sessions_with_messages: Some(true),
                ..Default::default()
            };
            if let Ok(resp) = conn_msg
                .call::<_, CFriendsMessagesGetActiveMessageSessionsResponse>(
                    "FriendMessages.GetActiveMessageSessions#1",
                    &req,
                )
                .await
            {
                let unread: Vec<(SteamId, usize)> = resp
                    .message_sessions
                    .iter()
                    .filter_map(|s| {
                        let account_id = s.accountid_friend();
                        let count = s.unread_message_count() as usize;
                        (account_id != 0 && count > 0).then(|| (me_base | u64::from(account_id), count))
                    })
                    .collect();
                if !unread.is_empty() {
                    sink_msg(Event::UnreadFriendMessages(unread));
                }
            }
        });
    }

    /// Offline mode: the library and friends as they were at the last sign-in.
    fn start_offline(&mut self, cache: offline::AccountCache, sink: &Sink) {
        tracing::info!("starting {} in offline mode ({} apps from {})", self.account, cache.apps.len(), cache.saved);
        self.apps = cache.apps.iter().map(|a| (a.app_id, a.clone())).collect();
        self.friends = cache.friends.iter().copied().collect();
        self.country = cache.country.clone();
        for mut p in cache.personas {
            // Nobody's status is known offline.
            crate::state::retire_presence(self.me, std::iter::once(&mut p));
            self.personas.insert(p.steam_id, p);
        }
        let saved = store::find(&self.account);
        let name = Some(cache.persona_name.clone()).filter(|n| !n.is_empty()).or_else(|| saved.as_ref().map(|a| a.persona_name.clone())).unwrap_or_else(|| self.account.clone());
        let avatar = cache.avatar_hash.clone().or_else(|| saved.and_then(|a| a.avatar_hash));
        self.personas.insert(self.me, Persona { steam_id: self.me, name: name.clone(), state: PersonaState::Offline, avatar_hash: avatar, ..Default::default() });
        sink(Event::Link(Link::Offline));
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        self.move_scope.retire();
        sink(Event::LoggedIn { steam_id: self.me, account: self.account.clone() });
        self.inspection_epoch.retire();
        for work in self.integrity_verifies.values() { work.cancel(); }
        self.launch_epoch = next_launch_epoch();
        self.legacy_link_floor = legacy_link_order();
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        self.move_scope.bind(self.me, self.launch_epoch);
        sink(Event::LaunchEpoch { owner: self.me, epoch: self.launch_epoch });
        sink(Event::AccountInfo { persona_name: name, country: cache.country });
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        self.publish_held(sink);
        sink(Event::Apps(cache.apps));
        sink(Event::Friends(self.friends.iter().map(|(k, v)| (*k, *v)).collect()));
        sink(Event::Personas(self.personas.values().cloned().collect()));
    }

    /// Offline play time and waiting cloud uploads, for the UI.
    fn send_offline_lists(&self, sink: &Sink) {
        sink(Event::OfflinePlaytime(offline::playtime_totals(&offline::play_sessions(self.me))));
        self.send_pending_saves(sink);
    }

    fn send_pending_saves(&self, sink: &Sink) {
        use crate::cloud::{CloudPendingKey, CloudPendingPublication, CloudPendingPublicationState as P};
        // One synchronous actor read owns both halves. Begin and terminal
        // share all four fields; no synthetic empty on failure.
        let read = self.cloud_pending_read.load(std::sync::atomic::Ordering::Relaxed).checked_add(1);
        let key = read.filter(|_| self.link == Link::Online && self.me != 0 && self.launch_epoch != 0)
            .and_then(|read| Some(CloudPendingKey { owner: self.me, login_epoch: self.launch_epoch,
                connection: self.generation.checked_add(1)?, read }));
        if let Some(key) = key {
            self.cloud_pending_read.store(key.read, std::sync::atomic::Ordering::Relaxed);
            sink(Event::CloudPendingPaired(CloudPendingPublication { key, state: P::Loading }));
        }
        let state = match offline::pending_for_ui(self.me) {
            Ok((all, apps)) => {
                let pending: std::collections::BTreeSet<_> = all.iter().copied().collect();
                let owned: std::collections::BTreeSet<_> = apps.iter().copied().collect();
                sink(Event::CloudPending(all));
                sink(Event::CloudPendingOwned { owner: self.me, apps });
                if self.apps_fresh && self.cache_gaps.is_empty()
                    && pending == owned && pending.iter().all(|id| *id != 0 && self.apps.contains_key(id)) {
                    P::Ready { pending, owned }
                } else { P::Failed }
            }
            Err(reason) => {
                sink(Event::Error(reason.into()));
                P::Failed
            }
        };
        if let Some(key) = key { sink(Event::CloudPendingPaired(CloudPendingPublication { key, state })); }
    }

    /// Write the offline cache (only from live data).
    fn save_cache(&mut self) {
        if !self.cache_refresh.can_publish(self.link == Link::Online) {
            return;
        }
        self.cache_dirty = false;
        self.cache_saved = std::time::Instant::now();
        let saved = store::find(&self.account);
        let me = self.personas.get(&self.me);
        let cache = offline::AccountCache {
            steam_id: self.me,
            account: self.account.clone(),
            persona_name: me.map(|p| p.name.clone()).filter(|n| !n.is_empty()).or_else(|| saved.as_ref().map(|a| a.persona_name.clone())).unwrap_or_default(),
            avatar_hash: me.and_then(|p| p.avatar_hash.clone()).or_else(|| saved.and_then(|a| a.avatar_hash)),
            country: self.country.clone(),
            apps: self.apps.values().cloned().collect(),
            friends: self.friends.iter().map(|(k, v)| (*k, *v)).collect(),
            personas: self
                .friends
                .keys()
                .filter_map(|id| self.personas.get(id))
                .map(|p| Persona { steam_id: p.steam_id, name: p.name.clone(), avatar_hash: p.avatar_hash.clone(), last_logoff: p.last_logoff, ..Default::default() })
                .collect(),
            saved: unix_now(),
        };
        offline::save_online_snapshot(cache, self.cache_gaps.clone());
    }

    /// A game may be preparing or attached before it appears in the
    /// running list. Only read-only checks are safe during those transitions.
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    fn download_copy(req: &crate::download::InstallRequest, app: &OwnedApp) -> std::path::PathBuf {
        req.library.join("steamapps/common").join(req.target.as_ref().map(|t| t.folder()).unwrap_or(&app.install_dir))
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    fn queued_key_conflicts(&self, id: AppId, key: &cloud_policy::CopyKey) -> bool {
        self.queue.iter().any(|req| {
            let app = self.apps.get(&req.app_id).or_else(|| self.manual_catalog.ready(req).map(|(app, _)| app));
            app.and_then(|app| cloud_policy::CopyKey::new(&Self::download_copy(req, app)).ok())
                .map_or(req.app_id == id, |candidate| candidate.overlaps(key))
        })
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    fn queued_copy_conflicts(&self, id: AppId, dir: &std::path::Path) -> bool {
        cloud_policy::CopyKey::new(dir).map_or(true, |key| self.queued_key_conflicts(id, &key))
    }

    fn cloud_target_busy(&self, app: AppId, dir: &std::path::Path) -> bool {
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        {
            let launched = self.running.contains_key(&app) || self.playing == Some(app) || self.pending_play.contains(&app);
            let same_running = launched && self.launched_dirs.get(&app).is_none_or(|live|
                cloud_policy::CopyKey::new(live).and_then(|l| cloud_policy::CopyKey::new(dir).map(|d| l.overlaps(&d))).unwrap_or(true));
            return same_running || self.prefix_setups.running(app) || cloud_policy::CopyUse::busy(dir);
        }
        #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
        { let _ = dir; self.cloud_files_busy(app) }
    }

    fn shaders_busy(&self, id: AppId) -> bool {
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        if self.odin_shader_jobs.contains_key(&id) { return true; }
        self.shader_jobs.contains_key(&id)
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    fn claim_copy(&self, app: AppId, path: &std::path::Path) -> Option<cloud_policy::CopyUse> {
        cloud_policy::CopyUse::claim(self.me, self.launch_epoch, app, path).ok()
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    fn preparation_ticket(&self, id: AppId, path: &std::path::Path) -> crate::ShaderPreparationTicket {
        use std::sync::atomic::{AtomicU64, Ordering};
        static NEXT: AtomicU64 = AtomicU64::new(1);
        crate::ShaderPreparationTicket { scope: self.launch_scope(id, crate::LaunchPhase::Spawn),
            worker: NEXT.fetch_add(1, Ordering::Relaxed), connection: self.generation,
            canonical_copy: path.to_owned() }
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    fn current_preparation(&self, ticket: &crate::ShaderPreparationTicket) -> bool {
        ticket.scope == self.launch_scope(ticket.scope.app_id, crate::LaunchPhase::Spawn)
            && ticket.scope.owner != 0 && ticket.scope.login_epoch != 0 && ticket.scope.turn != 0
            && ticket.connection == self.generation
    }

    fn cloud_files_busy(&self, app_id: AppId) -> bool {
        self.running.contains_key(&app_id)
            || self.playing == Some(app_id)
            || self.pending_play.contains(&app_id)
            || self.prefix_setups.running(app_id)
            || self.shaders_busy(app_id)
    }

    fn held_refresh_current(&self, source: &crate::CloudReportSource, scope: crate::LaunchScope,
        old: &std::sync::Arc<()>) -> bool {
        let app = source.app_id();
        self.link == Link::Online && source.is_owner(self.me, self.launch_epoch)
            && source.still_current() && scope.turn != 0
            && scope == self.launch_scope(app, crate::LaunchPhase::Cloud)
            && !self.cloud_choices.contains_key(&app) && self.cloud_reviews.contains_key(&app)
            && self.cloud_review_sources.get(&app) == Some(source)
            && self.cloud_review_origins.get(&app).is_some_and(|(key, holder, dir, args)|
                std::sync::Arc::ptr_eq(key, old) && *holder == Some(scope)
                && dir.as_path() == source.install_dir() && args.is_some())
    }

    fn accepts_cloud_choice(&self, ticket: &crate::CloudChoiceTicket, dir: &std::path::Path, then_launch: bool) -> bool {
        let app_id = ticket.app_id();
        self.link == Link::Online && ticket.owner() == self.me && ticket.epoch() == self.launch_epoch
            && !self.cloud_choices.contains_key(&app_id) && !self.cloud_active.contains_key(&app_id)
            && !self.cloud_retry_blocked.get(&app_id).is_some_and(|key| ticket.exact_report(key))
            && self.cloud_reviews.contains_key(&app_id)
            && then_launch == ticket.origin().is_some()
            && (then_launch || self.cloud_review_sources.get(&app_id)
                .is_none_or(|source| source.install_dir() == dir && source.still_current()))
            && self.cloud_review_origins.get(&app_id).is_some_and(|(key, holder, installed, held_args)|
                installed.as_path() == dir && then_launch == held_args.is_some()
                    && ticket.exact_report(key) && *holder == ticket.origin()
                    && holder.is_none_or(|s| s.turn == self.cloud_turn && s.owner == self.me
                        && s.login_epoch == self.launch_epoch && s.app_id == app_id && s.phase == crate::LaunchPhase::Cloud))
    }

    fn retire_cloud_choices(&mut self, sink: &Sink) {
        self.cloud_review_origins.clear();
        self.cloud_review_sources.clear();
        self.cloud_retry_blocked.clear();
        for (_, (ticket, _)) in self.cloud_choices.drain() {
            if ticket.revoked() { continue; }
            let _ = ticket.revoke();
            ticket.finish();
            sink(Event::CloudChoiceReceipt { ticket, status: crate::CloudChoiceStatus::Failed(
                "Connection changed. The sync result may be unknown; no launch will continue.".into()) });
        }
    }

    fn start_cloud(
        &mut self, target: crate::cloud::Target, permit: cloud_policy::Permit, guard: CloudGuard,
        work: CloudWork, then_launch: Option<crate::LaunchArgs>, sink: &Sink,
    ) {
        self.start_cloud_read(target, permit, guard, work, then_launch, None, sink);
    }

    fn start_cloud_read(
        &mut self, target: crate::cloud::Target, permit: cloud_policy::Permit, guard: CloudGuard,
        work: CloudWork, then_launch: Option<crate::LaunchArgs>,
        request: Option<(crate::CloudReportSource, u64)>, sink: &Sink,
    ) {
        let app_id = target.app_id;
        // Every new scan retires the preceding report. A queued decision
        // carries the receipt from its own dialog, not the latest by name.
        let receipt = match &work {
            CloudWork::Sync(_, _, _, token) => token.as_ref(),
            _ => None,
        };
        let choice = self.cloud_choices.get(&app_id)
            .filter(|(ticket, _)| receipt.is_some_and(|key| ticket.exact_report(key))).map(|(ticket, _)| ticket.clone());
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        let files = if matches!(&work, CloudWork::Sync(crate::cloud::Mode::Check, ..)) {
            None
        } else {
            let bound = !self.cloud_target_busy(app_id, &target.install_dir);
            let Some(files) = bound.then(|| self.claim_copy(app_id, &target.install_dir)).flatten() else {
                if let Some(ticket) = choice {
                    self.cloud_choices.remove(&app_id);
                    ticket.finish();
                    sink(Event::CloudChoiceReceipt { ticket,
                        status: crate::CloudChoiceStatus::Failed(cloud_policy::COPY_BUSY.into()) });
                } else if !matches!(&work, CloudWork::Upload) {
                    self.cancel_cloud_with_reason(app_id, then_launch.as_ref().map(|_| self.cloud_turn), cloud_policy::COPY_BUSY, sink);
                }
                return;
            };
            Some(files)
        };
        self.cloud_review_origins.remove(&app_id);
        self.cloud_retry_blocked.remove(&app_id);
        let choice_source = self.cloud_review_sources.remove(&app_id).filter(|_| choice.is_some());
        let mut review = crate::cloud::Review::new(&target, self.cloud_reviews.remove(&app_id), receipt);
        self.cloud_report_read = self.cloud_report_read.wrapping_add(1).max(1);
        let (owner, login_epoch, read) = (self.me, self.launch_epoch, self.cloud_report_read);
        self.cloud_active.insert(app_id, (read, then_launch.as_ref().map(|_| self.cloud_turn)));
        if then_launch.is_some() {
            self.launch_receipt(app_id, crate::LaunchPhase::Cloud, crate::LaunchOutcome::Advanced, sink);
        }
        sink(Event::CloudSyncing { app_id });
        sink(Event::CloudQuotaReadStarted { owner, epoch: login_epoch, app_id, read });
        let (conn, tx, generation) = (self.conn.clone(), self.cloud_tx.clone(), self.generation);
        let progress_sink = sink.clone();
        tokio::spawn(async move {
            use crate::cloud::{Mode, delete_if, sync_reviewed_with_quota};
            let valid = || {
                #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                if files.as_ref().is_some_and(|copy| !copy.matches(&target.install_dir)) { return false; }
                permit.valid()
            };
            let observed = (crate::STANDALONE_ARM || request.is_some())
                .then(|| crate::CloudReportSource::capture(target.steam_id, login_epoch, app_id, &target.install_dir))
                .flatten().filter(crate::CloudReportSource::still_current);
            let source_admitted = request.as_ref().is_none_or(|(source, _)| observed.as_ref() == Some(source))
                && choice_source.as_ref().is_none_or(|source| observed.as_ref() == Some(source));
            let started = source_admitted && valid() && choice.as_ref().is_none_or(|ticket| ticket.begin_io());
            if started && let Some(ticket) = &choice && ticket.origin().is_none() {
                // Manual cloud writes cannot be cancelled after entering this boundary.
                progress_sink(Event::CloudChoiceReceipt { ticket: ticket.clone(), status: crate::CloudChoiceStatus::Irrevocable });
            }
            let claim = if started { offline::pending_claim(target.steam_id, app_id, &target.install_dir) }
                else { Err("Cloud operation was cancelled before I/O") };
            let check_copy = || -> Result<(), String> {
                #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                if let Some(args) = then_launch.as_ref() {
                    args.check_selected_copy(app_id, &target.install_dir)?;
                }
                Ok(())
            };
            let (report, applied_limit) = if !started || !valid() {
                (model::CloudReport { app_id, errors: vec![(String::new(), "Cloud operation not started or interrupted.".into())], ..Default::default() }, None)
            } else if let Err(error) = check_copy() {
                (model::CloudReport {
                    app_id, errors: vec![(String::new(), error)], ..Default::default()
                }, None)
            } else {
                match &work {
                    CloudWork::Sync(mode, local, remote, _) => sync_reviewed_with_quota(&conn, &target, *mode, local, remote, &valid, &mut review, &claim, false).await,
                    CloudWork::Upload => sync_reviewed_with_quota(&conn, &target, Mode::Upload, &[], &[], &valid, &mut review, &claim, true).await,
                    CloudWork::Delete(names) => {
                        let deleted = delete_if(&conn, &target, names, &valid).await;
                        let (mut report, _) = if valid() {
                            sync_reviewed_with_quota(&conn, &target, Mode::Check, &[], &[], &valid, &mut review, &claim, false).await
                        } else {
                            (model::CloudReport { app_id, ..Default::default() }, None)
                        };
                        if let Err(e) = deleted {
                            report.errors.push((String::new(), format!("Couldn't delete from Steam Cloud: {e}")));
                        }
                        // Deletion is not a read-only capacity observation.
                        (report, None)
                    }
                }
            };
            let source = observed.filter(|source| started && source.still_current());
            let _ = tx.send(CloudUpdate::Finished {
                generation, owner, login_epoch, read, applied_limit, source, request, permit, guard,
                #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                files,
                dir: target.install_dir, report, claim, review, work, then_launch, choice,
            });
        });
    }

    fn cancel_cloud(&self, app_id: AppId, turn: Option<u64>, sink: &Sink) {
        self.cancel_cloud_with_reason(app_id, turn, "Steam Cloud sync was interrupted.", sink);
    }

    fn cancel_cloud_with_reason(&self, app_id: AppId, turn: Option<u64>, reason: &str, sink: &Sink) {
        let report = model::CloudReport {
            app_id, finished: unix_now(), errors: vec![(String::new(), reason.into())], ..Default::default()
        };
        sink(Event::CloudReport { report, held_launch: None });
        self.cloud_launch_failed(app_id, turn, sink);
    }

    fn cloud_launch_failed(&self, app_id: AppId, turn: Option<u64>, sink: &Sink) {
        // Event::Error targets the current launch popup, regardless of AppId.
        if turn == Some(self.cloud_turn) && self.pending_play.is_empty() && !self.running.contains_key(&app_id) {
            self.launch_receipt(app_id, crate::LaunchPhase::Cloud,
                crate::LaunchOutcome::CloudFailed("Steam Cloud did not finish. Review the choice before playing.".into()), sink);
        }
    }

    fn finish_cloud(&mut self, update: CloudUpdate, sink: &Sink) -> Option<(AppId, std::path::PathBuf, crate::LaunchArgs)> {
        use crate::cloud::Mode;
        let update = match update {
            CloudUpdate::HeldChecked { generation, read, scope, old, source, request,
                permit, guard, mut report, review, limit } => {
                let app_id = source.app_id();
                if generation != self.generation || !source.is_owner(self.me, self.launch_epoch)
                    || self.cloud_active.get(&app_id) != Some(&(read, None)) {
                    return None;
                }
                self.cloud_active.remove(&app_id);
                if !permit.valid() || !self.held_refresh_current(&source, scope, &old)
                    || self.cloud_target_busy(app_id, source.install_dir())
                    || self.cloud_target_any(app_id, source.install_dir()).is_none()
                    || report.app_id != app_id || !report.errors.is_empty()
                    || report.review_changed || report.conflicts.is_empty() {
                    // No fresh actionable conflict: retain the original held
                    // launch (and block the old choice). No generic report or
                    // success receipt that could accidentally release it.
                    sink(Event::CloudSourceReadRejected { source, request, busy: false });
                    return None;
                }
                let Some(review) = review.publish(&mut report) else {
                    sink(Event::CloudSourceReadRejected { source, request, busy: false });
                    return None;
                };
                let Some(key) = report.review.clone() else {
                    sink(Event::CloudSourceReadRejected { source, request, busy: false });
                    return None;
                };
                let Some((_, _, dir, args)) = self.cloud_review_origins.get(&app_id).cloned() else {
                    sink(Event::CloudSourceReadRejected { source, request, busy: false });
                    return None;
                };
                // Same held turn and args, new capability. Only subsequent
                // independent confirmation can consume it; never launch here.
                self.cloud_reviews.insert(app_id, review);
                self.cloud_review_origins.insert(app_id, (key.clone(), Some(scope), dir, args.clone()));
                self.cloud_retry_blocked.remove(&app_id);
                sink(Event::CloudSyncing { app_id });
                sink(Event::CloudQuotaReadStarted { owner: scope.owner, epoch: scope.login_epoch, app_id, read });
                sink(Event::CloudReviewOrigin { owner: scope.owner, epoch: scope.login_epoch, app_id,
                    report: key, origin: Some(scope) });
                sink(Event::CloudReport { report: report.clone(), held_launch: args });
                sink(Event::CloudQuotaReadFinished { owner: scope.owner, epoch: scope.login_epoch, app_id, read, limit });
                sink(Event::CloudSourceRead { source, read, request: Some(request), report });
                drop(guard);
                return None;
            }
            other => other,
        };
        let CloudUpdate::Finished { generation, owner, login_epoch, read, applied_limit, source, request, permit, guard,
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            files,
            dir, mut report, claim, review, work, then_launch, choice } = update else {
            if let CloudUpdate::Ready(target, permit, guard) = update
                && permit.valid() && self.cache_refresh.can_publish(self.link == Link::Online)
                && !self.cloud_target_busy(target.app_id, &target.install_dir) && !self.cloud_reviews.contains_key(&target.app_id)
                // The catalog or userdata root may have changed while waiting for the lock.
                // If unresolved, keep the pending record for a later authorized flush.
                && let Some(target) = self.cloud_target(target.app_id, &target.install_dir)
            {
                self.start_cloud(target, permit, guard, CloudWork::Upload, None, sink);
            }
            return None;
        };
        if generation != self.generation || self.link != Link::Online || owner == 0
            || owner != self.me || login_epoch != self.launch_epoch || read == 0
        { return None; }
        let app_id = report.app_id;
        let current_choice = self.cloud_choices.get(&app_id).map(|(ticket, _)| ticket);
        if current_choice != choice.as_ref()
            || !self.cloud_active.get(&app_id).is_some_and(|(active, _)| *active == read)
        { return None; }
        let accepted = self.cloud_choices.remove(&app_id);
        let (_, turn) = self.cloud_active.remove(&app_id)?;
        if !permit.valid() {
            let reason = permit.interruption_issue().interruption_reason();
            if let Some((ticket, _)) = accepted {
                if !ticket.revoked() { sink(Event::CloudChoiceReceipt { ticket: ticket.clone(),
                    status: crate::CloudChoiceStatus::Failed(reason.into()) }); }
                ticket.finish();
            }
            self.cancel_cloud_with_reason(app_id, turn, reason, sink);
            if let Some((source, request)) = request {
                sink(Event::CloudSourceReadRejected { source, request, busy: false });
            }
            return None;
        }
        let source = source.filter(|source| source.is_owner(owner, login_epoch)
            && source.app_id() == app_id && source.install_dir() == dir.as_path() && source.still_current());
        if request.as_ref().is_some_and(|(asked, _)| source.as_ref() != Some(asked)) {
            report.errors.push((String::new(), "The selected installed copy changed during Steam Cloud work.".into()));
        }
        let cancelled = choice.as_ref().is_some_and(|ticket| ticket.revoked());
        // Inspect the original operation, not the filtered launch below. A
        // superseded launch, write, or delete's follow-up scan is not Check.
        let initial_conflict_check = then_launch.is_none() && choice.is_none()
            && matches!(&work, CloudWork::Sync(Mode::Check, ..));
        let launch = then_launch.filter(|_| !cancelled && turn == Some(self.cloud_turn) && !self.running.contains_key(&app_id));
        let changed = matches!(work, CloudWork::Upload | CloudWork::Sync(Mode::Sync | Mode::Upload, ..));
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        let copy_current = files.as_ref().is_none_or(|hold| hold.matches(&dir));
        #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
        let copy_current = true;
        if !copy_current {
            report.errors.push((String::new(), "The selected installed copy changed during Steam Cloud work.".into()));
        }
        if changed && report.errors.is_empty() && report.conflicts.is_empty() {
            if let Err(reason) = claim.and_then(|expected| offline::complete_cloud_pending(self.me, app_id, &dir, &expected)) {
                report.errors.push((String::new(), reason.into()));
            }
        }
        if copy_current && (changed || launch.is_some()) && (!report.conflicts.is_empty() || report.review_changed)
            && offline::hold_cloud_pending(self.me, app_id).is_err()
        {
            report.errors.push((String::new(), "Could not pause an earlier Steam Cloud upload.".into()));
        }
        if changed {
            self.send_pending_saves(sink);
        }
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        drop(files); // retain until the actor has consumed this exact terminal result
        // The accepted original report and continuation authorization must still
        // match, even if a worker returned a successful scan after replacement.
        let continuation_current = launch.as_ref().is_some_and(|args| {
            permit.valid() && copy_current && turn == Some(self.cloud_turn)
                && !self.cloud_target_busy(app_id, &dir)
                && (cfg!(all(target_os = "linux", target_arch = "aarch64")) ||
                    (!self.verifying.contains_key(&app_id) && !self.active.as_ref().is_some_and(|(id, _)| *id == app_id)))
                && self.cloud_target(app_id, &dir).is_some()
                && self.apps.get(&app_id).is_some_and(|app| self.game_launch_mode(app, &dir, args)
                    .is_ok_and(|mode| mode.uses_aurora_sync()))
                && launch::safe_connect_args(&args.connect).is_ok()
        });
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        let continuation_current = continuation_current && launch.as_ref().is_some_and(|args| args.check_selected_copy(app_id, &dir).is_ok());
        let exact_choice = accepted.as_ref().is_none_or(|(ticket, scope)| {
            ticket.owner() == self.me && ticket.epoch() == self.launch_epoch && ticket.app_id() == app_id
                && scope.is_some_and(|s| s == self.launch_scope(app_id, crate::LaunchPhase::Cloud))
                && matches!(&work, CloudWork::Sync(_, _, _, Some(key)) if ticket.exact_report(key))
        });
        if launch.is_some() && (!continuation_current || !exact_choice) {
            report.errors.push((String::new(), "The original launch, installed copy or Steam Cloud permission changed.".into()));
        }
        if let Some(current) = review.publish(&mut report) {
            self.cloud_reviews.insert(app_id, current);
        }
        let failed = !report.errors.is_empty();
        let conflict = !report.conflicts.is_empty();
        let changed_review = report.review_changed;
        let family_block = launch.as_ref().and_then(|_| self.family_play_block(app_id));
        let origin = (conflict && !failed && launch.is_some() && family_block.is_none())
            .then(|| self.launch_scope(app_id, crate::LaunchPhase::Cloud));
        if let Some(key) = report.review.as_ref() {
            self.cloud_review_origins.insert(app_id, (key.clone(), origin, dir.clone(),
                launch.clone().filter(|_| origin.is_some())));
            if let Some(source) = &source {
                self.cloud_review_sources.insert(app_id, source.clone());
            }
            sink(Event::CloudReviewOrigin { owner: self.me, epoch: self.launch_epoch, app_id, report: key.clone(), origin });
        }
        let limit = if matches!(&work, CloudWork::Sync(Mode::Check, ..))
            && !failed && !changed_review && permit.valid() { applied_limit } else { None };
        let scoped_report = source.map(|source| Event::CloudSourceRead {
            source, read, request: request.as_ref().map(|(_, request)| *request), report: report.clone(),
        });
        let conflict_notice = (initial_conflict_check && copy_current && !cancelled
            && permit.valid() && self.link == Link::Online && !failed && conflict
            && !changed_review && report.finished != 0 && report.uploaded == 0
            && report.downloaded == 0 && origin.is_none())
            .then(|| report.review.clone()).flatten();
        sink(Event::CloudReport { report, held_launch: launch.clone().filter(|_| origin.is_some()) });
        sink(Event::CloudQuotaReadFinished { owner, epoch: login_epoch, app_id, read, limit });
        if let Some(scoped_report) = scoped_report {
            sink(scoped_report);
        } else if let Some((source, request)) = request {
            sink(Event::CloudSourceReadRejected { source, request, busy: false });
        }
        if let Some(review) = conflict_notice && permit.valid() {
            // FIFO follows the paired terminal report and quota read (even
            // when the limit is unknown). No file names or raw errors travel.
            sink(Event::CloudInitialConflictCheck {
                owner, epoch: login_epoch, app_id, read, review,
            });
        }
        if let Some(scope) = origin {
            sink(Event::LaunchScoped { scope, outcome: crate::LaunchOutcome::HeldCloudReview });
        }
        drop(guard);
        // Last current-holder check is at the actor continuation boundary, after I/O and lock release.
        // Successful revocation can never race with a subsequent launch.
        // This negative gate is independent of the genuine cloud result.
        // A finished sync is still finished, even if playing is now denied.
        let family_block = family_block.or_else(|| launch.as_ref().and_then(|_| self.family_play_block(app_id)));
        let mut continue_launch = !failed && !conflict && !changed_review && permit.valid()
            && continuation_current && exact_choice && launch.is_some() && family_block.is_none();
        if let Some((ticket, scope)) = accepted {
            if ticket.revoked() {
                continue_launch = false;
            } else {
                if continue_launch {
                    continue_launch = scope.is_some_and(|s| s.turn == self.cloud_turn && s.login_epoch == self.launch_epoch)
                        && ticket.seal();
                    if continue_launch {
                        sink(Event::CloudChoiceReceipt { ticket: ticket.clone(), status: crate::CloudChoiceStatus::Irrevocable });
                    }
                }
                let status = if family_block.is_some() && !failed && !changed_review && !conflict && permit.valid() {
                    crate::CloudChoiceStatus::Completed { continued_launch: false }
                } else if failed || changed_review || conflict || !permit.valid() || (ticket.origin().is_some() && !continue_launch) {
                    crate::CloudChoiceStatus::Failed("Saves could not be confirmed for continuation. Review the current result.".into())
                } else { crate::CloudChoiceStatus::Completed { continued_launch: continue_launch } };
                sink(Event::CloudChoiceReceipt { ticket: ticket.clone(), status });
            }
            ticket.finish();
        }
        if let Some(reason) = family_block.filter(|_| turn == Some(self.cloud_turn)) {
            self.launch_failed(app_id, crate::LaunchPhase::Cloud, reason.into(), sink);
        } else if failed || !permit.valid() {
            self.cloud_launch_failed(app_id, turn, sink);
        }
        if continue_launch { launch.map(|args| (app_id, dir, args)) } else { None }
    }

    /// The exit edge already published an atomic, account-bound queue record.
    fn upload_saves(&mut self, app_id: AppId, target: crate::cloud::Target, sink: &Sink, retry: bool) {
        // An automatic retry must not retire a decision the player is reviewing.
        if self.cloud_reviews.contains_key(&app_id) {
            return;
        }
        let Some(permit) = self.auto_cloud.permit(app_id) else { return };
        let lock = cloud_lock(self.me, app_id);
        if let Ok(guard) = lock.clone().try_lock_owned() {
            self.start_cloud(target, permit, guard, CloudWork::Upload, None, sink);
        } else if !retry {
            let tx = self.cloud_tx.clone();
            tokio::spawn(async move {
                let guard = lock.lock_owned().await;
                let _ = tx.send(CloudUpdate::Ready(target, permit, guard));
            });
        }
    }

    /// Upload the saves of games played while offline.
    fn flush_cloud(&mut self, sink: &Sink) {
        if store::qa_transfers_active() { return; }
        // The cached library may predate new platform rules. Preferences alone
        // do not authorize replay until this connection resolved its own catalog.
        if !self.cache_refresh.can_publish(self.link == Link::Online) || self.apps.is_empty() || self.steam_root.is_none() {
            return;
        }
        for (app_id, dir) in offline::cloud_pending(self.me) {
            if self.cloud_target_busy(app_id, &dir) || !self.auto_cloud.can_retry(app_id) || !offline::retry_cloud_pending(self.me, app_id) {
                continue; // keep pending data while disabled or explicitly skipped
            }
            match self.cloud_target(app_id, &dir) {
                Some(t) => {
                    tracing::info!("uploading saves of {app_id} changed while offline");
                    self.upload_saves(app_id, t, sink, true);
                }
                // An incomplete library snapshot is not proof of a successful upload.
                None => continue,
            }
        }
    }

    /// Flush any currently running offline/disconnected game sessions into
    /// `playtime.json` (used on reconnect, logout, and shutdown).
    fn record_active_unconnected_play(&mut self) {
        if store::qa_play_active() { return; }
        let now = unix_now();
        for (app_id, (start, offline_mode)) in std::mem::take(&mut self.unconnected_play) {
            offline::record_play(self.me, offline::PlaySession { app_id, start, seconds: now.saturating_sub(start), offline: offline_mode, reported: false });
        }
    }

    /// Back online: send play time and game stats recorded while offline.
    fn flush_offline(&self, sink: &Sink) {
        if store::qa_play_active() { return; }
        let (conn, sink, me) = (self.conn.clone(), sink.clone(), self.me);
        tokio::spawn(async move {
            let sessions = offline::play_sessions(me);
            if offline::SEND_TO_STEAM {
                if let Some((req, unsent)) = build_disconnected_playtime_request(me, &sessions) {
                    // What Steam's own client sends for time played while disconnected.
                    match conn.call::<_, CPlayerRecordDisconnectedPlaytimeResponse>("Player.RecordDisconnectedPlaytime#1", &req).await {
                        Ok(_) => {
                            tracing::info!("sent {} offline play session(s) to Steam", unsent.len());
                            offline::mark_reported(me, &unsent);
                        }
                        Err(e) => tracing::warn!("offline play time not sent: {e}"),
                    }
                    sink(Event::OfflinePlaytime(offline::playtime_totals(&offline::play_sessions(me))));
                }
            }
            if offline::SEND_TO_STEAM {
                for app_id in offline::stats_pending(me) {
                    send_offline_stats(&conn, me, app_id).await;
                }
            }
        });
    }
}

/// Map a Steam `StoreUserStats2` result to an honest IPC reply plus whether
/// the changes should be queued locally for later offline retry.
///
/// Never rewrites `NoConnection` (3) or any failure into `eresult::OK`, and
/// only sets `synced: true` when Steam actually returned `eresult::OK`.
fn classify_store_stats_reply(eresult: i32, crc: u32) -> (crate::ipc::protocol::Reply, bool) {
    let synced = eresult == net::eresult::OK;
    let queue_offline = eresult == 3;
    (crate::ipc::protocol::Reply::Stored { eresult, crc, synced, reverted: Vec::new() }, queue_offline)
}

/// Reflect only a CM-confirmed batch in the existing same-owner cache. Leave
/// pending offline changes separate, and never fabricate server unlock timestamps.
fn apply_confirmed_values(saved: &mut crate::ipc::protocol::Stats, crc: u32, rows: &[(u32, u32)]) {
    saved.crc = crc;
    for s in &mut saved.stats {
        if let Some(&(_, value)) = rows.iter().find(|r| r.0 == s.id) { s.value = value; }
    }
    for a in &mut saved.achievements {
        if let Some(bits) = rows.iter().find(|r| r.0 == a.block).and_then(|r| r.1.checked_shr(a.bit)) {
            a.unlocked = bits & 1 == 1;
            if !a.unlocked { a.unlock_time = 0; }
        }
    }
}

#[test]
fn confirmed_snapshot_updates_only_the_acked_stat_and_achievement_block() {
    use crate::ipc::protocol::{Achievement, Stat, Stats};
    let mut cache = Stats { crc: 3, stats: vec![Stat { id: 1, value: 4, ..Default::default() },
        Stat { id: 2, value: 17, ..Default::default() }],
        achievements: vec![Achievement { block: 1, bit: 0, ..Default::default() }] };
    apply_confirmed_values(&mut cache, 9, &[(1, 1)]);
    assert_eq!((cache.crc, cache.stats[0].value, cache.stats[1].value), (9, 1, 17));
    assert!(cache.achievements[0].unlocked);
    assert_eq!(cache.achievements[0].unlock_time, 0);
}

fn emit_stored_achievements(sink: &Sink, app_id: AppId, unlocks: Vec<crate::ipc::protocol::AchievementToast>) {
    let achievements: Vec<_> = unlocks.into_iter().filter_map(|a| {
        let name: String = a.title.chars().filter(|c| !c.is_control()).take(256).collect();
        if name.trim().is_empty() {
            return None;
        }
        let icon = a.icon.rsplit('/').next().filter(|s| !s.is_empty() && s.len() <= 80
            && s.bytes().all(|c| c.is_ascii_alphanumeric() || matches!(c, b'.' | b'_' | b'-'))
            && !matches!(*s, "." | ".."))
            .map(|file| format!("https://cdn.akamai.steamstatic.com/steamcommunity/public/images/apps/{app_id}/{file}"))
            .unwrap_or_default();
        Some(model::Achievement { name, icon, unlocked: true, ..Default::default() })
    }).collect();
    if !achievements.is_empty() {
        sink(Event::GameAchievementsUnlocked { app_id, achievements });
    }
}

// The optional fact is not a game crash diagnosis. Deliver it immediately
// before the existing GameStopped on the same sink, and only for the original
// accepted run's still-current owner/login/foreground. Offline stop retains
// its existing independent pair and never goes through this publisher.
fn publish_game_stopped(app_id: AppId, native: Option<NativeLauncherTerminal>,
    owner: SteamId, epoch: u64, playing: Option<AppId>, mut emit: impl FnMut(Event)) {
    if let Some(terminal) = native.filter(|terminal| owner != 0 && epoch != 0 && app_id != 0
        && terminal.owner == owner && terminal.epoch == epoch && terminal.app_id == app_id
        && playing == Some(app_id) && match terminal.reason {
            crate::NativeLauncherReason::Code(code) => code != 0,
            crate::NativeLauncherReason::Signal(signal) => signal > 0,
        }) {
        emit(Event::NativeLauncherExit { owner, epoch, app_id, reason: terminal.reason });
    }
    emit(Event::GameStopped { app_id });
}

#[test]
fn w24_native_launcher_terminal_is_adjacent_and_rejects_retired_scope() {
    use crate::NativeLauncherReason::{Code, Signal};
    let terminal = NativeLauncherTerminal { owner: 7, epoch: 19, app_id: 41, reason: Code(137) };
    let mut events = Vec::new();
    publish_game_stopped(41, Some(terminal), 7, 19, Some(41), |event| events.push(event));
    assert!(matches!(events.as_slice(), [
        Event::NativeLauncherExit { owner: 7, epoch: 19, app_id: 41, reason: Code(137) },
        Event::GameStopped { app_id: 41 },
    ]));
    events.clear();
    publish_game_stopped(41, Some(NativeLauncherTerminal { reason: Signal(15), ..terminal }), 7, 19, Some(41), |event| events.push(event));
    assert!(matches!(events.as_slice(), [
        Event::NativeLauncherExit { owner: 7, epoch: 19, app_id: 41, reason: Signal(15) },
        Event::GameStopped { app_id: 41 },
    ]));
    for (fact, owner, epoch, app, playing) in [
        (None, 7, 19, 41, Some(41)), // intentional/unknown/ordinary exit
        (Some(terminal), 8, 19, 41, Some(41)),
        (Some(terminal), 7, 20, 41, Some(41)),
        (Some(terminal), 7, 19, 41, None),
        (Some(terminal), 7, 19, 41, Some(42)),
        (Some(terminal), 7, 19, 42, Some(42)),
        (Some(NativeLauncherTerminal { reason: Code(0), ..terminal }), 7, 19, 41, Some(41)),
        (Some(NativeLauncherTerminal { reason: Signal(0), ..terminal }), 7, 19, 41, Some(41)),
    ] {
        events.clear();
        publish_game_stopped(app, fact, owner, epoch, playing, |event| events.push(event));
        assert!(matches!(events.as_slice(), [Event::GameStopped { app_id }] if *app_id == app));
    }
}

/// Deliver a matched local-stop pair in order; no intervening cloud I/O and no
/// derived totals from a different owner's account or an unpersisted duration.
fn publish_offline_stop(app_id: AppId, sessions: &[offline::PlaySession], mut emit: impl FnMut(Event)) {
    emit(Event::OfflinePlaytime(offline::playtime_totals(sessions)));
    emit(Event::GameStopped { app_id });
}

#[test]
fn local_stop_notifies_current_totals_once_before_stopped() {
    let session = offline::PlaySession { app_id: 41, start: 100, seconds: 65, offline: true, reported: false };
    let mut events = Vec::new();
    publish_offline_stop(41, &[session.clone(), session], |event| events.push(event));
    let mut received = events.into_iter();
    assert!(matches!(received.next(), Some(Event::OfflinePlaytime(rows)) if rows == [(41, 65, 65)]));
    assert!(matches!(received.next(), Some(Event::GameStopped { app_id: 41 })));
    assert!(received.next().is_none());
}

/// Build a `Player.RecordDisconnectedPlaytime#1` request from unreported,
/// non-zero play sessions, returning `None` if nothing needs sending.
fn build_disconnected_playtime_request(
    me: SteamId,
    sessions: &[offline::PlaySession],
) -> Option<(CPlayerRecordDisconnectedPlaytimeRequest, Vec<offline::PlaySession>)> {
    let unsent: Vec<offline::PlaySession> = sessions.iter().filter(|s| !s.reported && s.seconds > 0).cloned().collect();
    if unsent.is_empty() {
        return None;
    }
    let owner = model::account_id(me);
    let req = CPlayerRecordDisconnectedPlaytimeRequest {
        play_sessions: unsent
            .iter()
            .map(|s| c_player_record_disconnected_playtime_request::PlayHistory {
                appid: Some(s.app_id),
                session_time_start: Some(s.start.min(u32::MAX as u64) as u32),
                seconds: Some(s.seconds.min(u32::MAX as u64) as u32),
                offline: Some(s.offline),
                owner: Some(owner),
            })
            .collect(),
    };
    Some((req, unsent))
}

/// Send stats and achievements a game stored while offline.
async fn send_offline_stats(conn: &Connection, me: SteamId, app_id: AppId) {
    let pending = offline::load_stats(me, app_id);
    if pending.pending.is_empty() && !pending.reset {
        return;
    }
    let current = match crate::ipc::user_stats(conn, app_id, me, "english").await {
        Ok(s) => s,
        Err(e) => return tracing::warn!("offline stats of {app_id} not sent: {e}"),
    };
    let values: Vec<(u32, u32)> = pending
        .pending
        .iter()
        .map(|(&id, &v)| match current.stats.iter().find(|s| s.id == id) {
            // Achievements unlocked elsewhere in the meantime stay unlocked.
            Some(s) if s.kind == 4 && !pending.reset => (id, v | s.value),
            _ => (id, v),
        })
        .collect();
    let (result, _) = crate::ipc::store_stats(conn, app_id, me, &values, current.crc, pending.reset).await;
    if result == eresult::OK {
        tracing::info!("sent {} stat(s) of {app_id} stored while offline", values.len());
        offline::stats_sent(me, app_id);
        if let Ok(fresh) = crate::ipc::user_stats(conn, app_id, me, "english").await {
            offline::remember_stats(me, app_id, &fresh);
        }
    } else {
        tracing::warn!("Steam didn't take the offline stats of {app_id}: result {result}");
    }
}


/// EFriendRelationship number.
fn relationship_code(r: Relationship) -> u32 {
    match r {
        Relationship::None => 0,
        Relationship::Blocked => 1,
        Relationship::RequestRecipient => 2,
        Relationship::Friend => 3,
        Relationship::RequestInitiator => 4,
        Relationship::Ignored => 5,
        Relationship::Other(v) => v,
    }
}


/// Steam's purchase result details for key activation (EPurchaseResultDetail).
fn key_error(detail: i32, result: i32) -> String {
    match detail {
        9 => "You already own this product",
        13 => "This product isn't available in your region",
        14 => "That key isn't valid",
        15 => "That key has already been used",
        24 => "This needs a game you don't own (for example, the base game)",
        53 => "Too many attempts. Try again in an hour",
        54 => "You own something that prevents this activation",
        _ => return net::eresult::describe(result, &format!("purchase detail {detail}")),
    }
    .into()
}

fn cart_lines(cart: Option<proto::webui::AccountCartContents>) -> Vec<model::CartLine> {
    cart.map(|c| {
        c.line_items
            .iter()
            .map(|l| model::CartLine {
                line_item_id: l.line_item_id(),
                package_id: l.packageid(),
                price: l.price_when_added.as_ref().map(|p| p.formatted_amount().to_string()).unwrap_or_default(),
                gift_to: l.gift_info.as_ref().map(|g| g.accountid_giftee() as u32).filter(|a| *a != 0),
                is_gift: l.flags.as_ref().is_some_and(|f| f.is_gift()) || l.gift_info.as_ref().is_some_and(|g| g.accountid_giftee() != 0),
            })
            .collect()
    })
    .unwrap_or_default()
}

fn econ_item(owner: SteamId, a: &CEconAsset, d: &CEconItemDescription) -> model::InventoryItem {
    let raw_rate = d.market_fee();
    let market_fee = raw_rate.parse::<f64>().ok().filter(|rate| (0.0..=1.0).contains(rate));
    // Only an omitted override permits using the wallet default.
    let valid_rate = raw_rate.is_empty() || market_fee.is_some();
    let color = |c: &str| Some(c.trim_start_matches('#').to_string()).filter(|c| !c.is_empty());
    model::InventoryItem {
        asset_id: a.assetid(),
        class_id: a.classid(),
        amount: a.amount().max(1) as u64,
        name: if d.name().is_empty() { d.market_name().to_string() } else { d.name().to_string() },
        kind: d.r#type().to_string(),
        name_color: color(d.name_color()),
        background: color(d.background_color()),
        icon: d.icon_url().to_string(),
        icon_large: Some(d.icon_url_large().to_string()).filter(|s| !s.is_empty()),
        tradable: d.tradable(),
        marketable: d.marketable() && valid_rate,
        market_hash_name: d.market_hash_name().to_string(),
        description: d.descriptions.iter().filter(|l| !l.value().trim().is_empty()).map(|l| (l.value().to_string(), color(l.color()))).collect(),
        tags: d
            .tags
            .iter()
            .map(|t| (t.localized_category_name().to_string(), t.localized_tag_name().to_string(), color(t.color())))
            .collect(),
        actions: d
            .actions
            .iter()
            .map(|x| (x.name().to_string(), x.link().replace("%owner_steamid%", &owner.to_string()).replace("%assetid%", &a.assetid().to_string())))
            .collect(),
        context_id: a.contextid(),
        owner_notes: d.owner_descriptions.iter().map(|l| l.value().trim().to_string()).filter(|v| !v.is_empty()).collect(),
        trade_hold_days: d.market_tradable_restriction().max(0) as u32,
        market_hold_days: d.market_marketable_restriction().max(0) as u32,
        commodity: d.commodity(),
        market_fee,
        card_set: card_set(d.tags.iter().map(|t| (t.category(), t.internal_name())), d.market_hash_name()),
    }
}

/// A trading card's game and foil flag, from Steam's language-independent
/// tag names (`item_class_2` = trading card, `app_<id>`, `cardborder_1` =
/// foil); the market name ("<app>-Card name") is the fallback for the game.
fn card_set<'a>(tags: impl Iterator<Item = (&'a str, &'a str)> + Clone, hash_name: &str) -> Option<(AppId, bool)> {
    let tag = |cat: &str| tags.clone().find(|(c, _)| c.eq_ignore_ascii_case(cat)).map(|(_, n)| n);
    if tag("item_class")? != "item_class_2" {
        return None;
    }
    let app = tag("Game").and_then(|n| n.strip_prefix("app_")?.parse().ok()).or_else(|| hash_name.split_once('-')?.0.parse().ok())?;
    Some((app, tag("cardborder") == Some("cardborder_1")))
}

/// A profile's community visibility, from its public XML summary.
/// Visibility and VAC status from the profile's public XML summary.
async fn public_summary(steam_id: SteamId) -> (model::Visibility, bool) {
    static HTTP: std::sync::OnceLock<reqwest::Client> = std::sync::OnceLock::new();
    let http = HTTP.get_or_init(|| reqwest::Client::builder().timeout(Duration::from_secs(10)).build().unwrap_or_default());
    let url = format!("https://steamcommunity.com/profiles/{steam_id}/?xml=1");
    let Ok(body) = async { http.get(url).send().await?.text().await }.await else { return (model::Visibility::Unknown, false) };
    let tag = |name: &str| -> Option<String> {
        let open = format!("<{name}>");
        let start = body.find(&open)? + open.len();
        let end = body[start..].find('<')? + start;
        Some(body[start..end].trim().to_string())
    };
    let vis = match tag("visibilityState").as_deref() {
        Some("3") => model::Visibility::Public,
        Some("2") => model::Visibility::FriendsOnly,
        Some("1") => model::Visibility::Private,
        _ => model::Visibility::Unknown,
    };
    (vis, tag("vacBanned").as_deref() == Some("1"))
}


/// This run's session id: stable while the app runs (so reconnecting replaces
/// our own old session), different from any other run or tool signed in to
/// the same account.
fn logon_id() -> u32 {
    static ID: std::sync::OnceLock<u32> = std::sync::OnceLock::new();
    *ID.get_or_init(|| {
        let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
        let mixed = (nanos as u64) ^ ((std::process::id() as u64) << 32);
        let mixed = mixed.wrapping_mul(0x9E37_79B9_7F4A_7C15);
        ((mixed >> 32) as u32).max(1)
    })
}

#[derive(Clone, Copy)]
enum WorkshopQueryCaller {
    Legacy,
    Native,
}

impl WorkshopQueryCaller {
    fn failure(self, request_id: u64, error: String) -> Event {
        match self {
            Self::Legacy => Event::StoreError(error),
            Self::Native => Event::WorkshopQueryFailed { request_id, error },
        }
    }
}

fn workshop_entry_from_detail(d: &PublishedFileDetails) -> model::WorkshopEntry {
    model::WorkshopEntry {
        id: d.publishedfileid(),
        title: d.title().to_string(),
        preview: Some(d.preview_url().to_string()).filter(|p| !p.is_empty()),
        description: d.short_description().to_string(),
        size: d.file_size(),
        subscriptions: d.subscriptions() as u64,
        favorited: d.favorited() as u64,
        updated: d.time_updated() as u64,
        votes_up: d.vote_data.as_ref().map(|v| v.votes_up()).unwrap_or(0),
        votes_down: d.vote_data.as_ref().map(|v| v.votes_down()).unwrap_or(0),
        tags: d
            .tags
            .iter()
            .filter(|t| !t.adminonly())
            .map(|t| t.tag().to_string())
            .filter(|t| !t.is_empty())
            .collect(),
    }
}

fn filter_subscribed_workshop_entries(
    items: Vec<model::WorkshopEntry>,
    server_total: u64,
    search: &str,
) -> (Vec<model::WorkshopEntry>, u64) {
    let needle = search.trim().to_lowercase();
    if needle.is_empty() {
        return (items, server_total);
    }
    let filtered: Vec<model::WorkshopEntry> = items
        .into_iter()
        .filter(|it| {
            it.title.to_lowercase().contains(&needle)
                || it.description.to_lowercase().contains(&needle)
                || it.id.to_string().contains(&needle)
        })
        .collect();
    let count = filtered.len() as u64;
    (filtered, count)
}

/// Workshop downloads for a game, if it's installed (found in the Steam libraries).
async fn sync_installed(
    conn: Connection,
    me: SteamId,
    cell: u32,
    root: Option<std::path::PathBuf>,
    app_id: AppId,
    items: Vec<u64>,
    options: crate::workshop::SyncOptions,
    sink: Sink,
) {
    let library = tokio::task::spawn_blocking(move || local::load(root).ok().and_then(|l| l.games.into_iter().find(|g| g.app_id == app_id)).map(|g| g.library)).await.ok().flatten();
    let Some(library) = library else { return };
    let result = crate::workshop::sync(&conn, me, app_id, &library, cell, items, options).await;
    sink(Event::WorkshopSync { app_id, result });
}

/// "+connect_lobby <id>" in a connect string or command line → the lobby.
fn lobby_of(connect: &str) -> u64 {
    let mut words = connect.split_whitespace();
    while let Some(w) = words.next() {
        if w == "+connect_lobby" {
            return words.next().and_then(|id| id.parse().ok()).unwrap_or(0);
        }
    }
    0
}

/// `steam://run/<app>//<args>`: Steam starts the game with these arguments.
fn invite_link(app_id: AppId, connect: &str) -> String {
    let args: String = connect
        .bytes()
        .map(|b| if b.is_ascii_alphanumeric() || b"-_.~+".contains(&b) { (b as char).to_string() } else { format!("%{b:02X}") })
        .collect();
    format!("steam://run/{app_id}//{args}")
}

/// Fetch the user's Steam Family status, request personas for non-friend
/// members/inviters, and emit `Event::Family`.
async fn reload_family(gate: &tokio::sync::Mutex<()>, conn: &Connection, sink: &Sink, me: SteamId, language: &str) {
    let _guard = gate.lock().await;
    let r = crate::account::family(conn, me, language).await;
    if let Ok(f) = &r {
        let mut ids: Vec<SteamId> = f.invites.iter().map(|i| i.inviter).collect();
        if let Some(g) = &f.family {
            ids.extend(g.members.iter().map(|m| m.steam_id).chain(g.invites.iter().map(|i| i.0)));
        }
        ids.retain(|id| *id != me && *id != 0);
        if !ids.is_empty() {
            let _ = conn.send(emsg::CLIENT_REQUEST_FRIEND_DATA, &CMsgClientRequestFriendData { persona_state_requested: Some(PERSONA_FLAGS), friends: ids });
        }
    }
    sink(Event::Family { steam_id: me, result: r });
}

#[cfg(test)]
mod invite_tests {
    #[test]
    fn connect_strings() {
        assert_eq!(super::lobby_of("+connect_lobby 109775243904435019"), 109775243904435019);
        assert_eq!(super::lobby_of("-dev +connect 1.2.3.4"), 0);
        assert_eq!(super::invite_link(477160, "+connect_lobby 5"), "steam://run/477160//+connect_lobby%205");
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn workshop_rpc_failure_routes_by_command_origin_not_request_id() {
        use super::WorkshopQueryCaller;
        use crate::Event;

        for (request_id, failure) in [(1, "subscriptions unavailable"), (u64::MAX, "query unavailable")] {
            assert!(matches!(
                WorkshopQueryCaller::Native.failure(request_id, failure.into()),
                Event::WorkshopQueryFailed { request_id: id, error }
                    if id == request_id && error == failure
            ));
            assert!(matches!(
                WorkshopQueryCaller::Legacy.failure(request_id, failure.into()),
                Event::StoreError(error) if error == failure
            ));
        }
    }

    #[test]
    fn social_delivery_requires_the_live_owner_and_an_unblocked_destination() {
        use super::{Link, Relationship, social_recipient, social_transport};
        use crate::ChatRecipient::{Friend, Group};
        assert!(social_transport(Link::Online, 7, 7, true));
        for (link, me, peer, auth) in [
            (Link::Offline, 7, 7, true), (Link::Reconnecting { attempt: 1, retry_in: 1 }, 7, 7, true),
            (Link::Online, 0, 0, true), (Link::Online, 7, 8, true), (Link::Online, 7, 7, false),
        ] {
            assert!(!social_transport(link, me, peer, auth));
        }
        assert!(social_recipient(Friend(8), Some(Relationship::Friend)));
        assert!(!social_recipient(Friend(0), None));
        for relationship in [Relationship::Blocked, Relationship::Ignored] {
            assert!(!social_recipient(Friend(8), Some(relationship)));
        }
        assert!(social_recipient(Group { group_id: 4, chat_id: 3 }, None));
        assert!(!social_recipient(Group { group_id: 0, chat_id: 3 }, None));
        assert!(!social_recipient(Group { group_id: 4, chat_id: 0 }, None));
    }

    #[test]
    fn queued_community_request_cannot_move_to_another_viewer_or_transport() {
        use super::{CommunityTarget, community_order, community_target, current_community_request};
        let previous = community_order();
        let floor = community_order();
        let fresh = community_order();
        let clear = community_target(&crate::Command::ClearAliases);
        assert!(current_community_request(fresh, floor, true, clear));
        assert!(!current_community_request(previous, floor, true, clear));
        assert!(!current_community_request(fresh, floor, false, clear));
        assert!(!current_community_request(fresh, floor, true, Some(CommunityTarget::Profile(0))));
        let history = community_target(&crate::Command::LoadGroupHistory {
            group_id: 8, chat_id: 9, before: Some((40, 3)),
        });
        assert!(matches!(history, Some(CommunityTarget::Room(8, 9))));
        assert!(!current_community_request(previous, floor, true, history));
        assert!(!current_community_request(fresh, floor, false, history));
        assert!(!current_community_request(fresh, floor, true, Some(CommunityTarget::Room(8, 0))));
        assert!(current_community_request(fresh, floor, true, history));
    }

    #[test]
    fn cloud_operations_share_a_lock_only_for_the_same_account_and_app() {
        let guard = super::cloud_lock(10, 20).try_lock_owned().unwrap();
        assert!(super::cloud_lock(10, 20).try_lock_owned().is_err());
        assert!(super::cloud_lock(11, 20).try_lock_owned().is_ok());
        assert!(super::cloud_lock(10, 21).try_lock_owned().is_ok());
        drop(guard);
        assert!(super::cloud_lock(10, 20).try_lock_owned().is_ok());
    }

    #[test]
    fn trading_cards_know_their_set() {
        let card = [("Game", "app_365360"), ("item_class", "item_class_2"), ("cardborder", "cardborder_0")];
        assert_eq!(super::card_set(card.iter().copied(), "365360-The Goblins"), Some((365360, false)));
        let foil = [("item_class", "item_class_2"), ("cardborder", "cardborder_1")];
        assert_eq!(super::card_set(foil.iter().copied(), "20920-Zoltan (Foil)"), Some((20920, true)));
        let emoticon = [("Game", "app_365360"), ("item_class", "item_class_4")];
        assert_eq!(super::card_set(emoticon.iter().copied(), "365360-:goblin:"), None);
        assert_eq!(super::card_set([("Rarity", "Rare")].iter().copied(), "AK-47 | Redline"), None);
    }
}

fn validate_support_ticket_url(url: &str) -> Result<reqwest::Url, String> {
    crate::market::validate_steam_url(url, "help.steampowered.com").map_err(|_| "not a Steam Support link".to_string())
}

/// The queue in the order asked for; games not in `order` follow, in the
/// order they were, so nothing is ever dropped. Legacy non-native path only.
#[cfg(any(test, not(all(target_os = "linux", target_arch = "aarch64"))))]
fn reorder(queue: std::collections::VecDeque<crate::download::InstallRequest>, order: &[AppId]) -> std::collections::VecDeque<crate::download::InstallRequest> {
    let mut rest: Vec<_> = queue.into_iter().collect();
    let mut out = std::collections::VecDeque::with_capacity(rest.len());
    for id in order {
        if let Some(i) = rest.iter().position(|r| r.app_id == *id) {
            out.push_back(rest.remove(i));
        }
    }
    out.extend(rest);
    out
}

#[cfg(test)]
mod reorder_tests {
    use super::reorder;

    fn q(ids: &[u32]) -> std::collections::VecDeque<crate::download::InstallRequest> {
        ids.iter().map(|&app_id| crate::download::InstallRequest {
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            target: None,
            app_id, library: Default::default(), steam_root: Default::default(), branch: String::new(), language: String::new(), skip_dlc: Vec::new(), add_dlc: Vec::new(), platform: String::new() }).collect()
    }
    fn ids(q: &std::collections::VecDeque<crate::download::InstallRequest>) -> Vec<u32> {
        q.iter().map(|r| r.app_id).collect()
    }

    #[test]
    fn moves_and_keeps_the_rest() {
        assert_eq!(ids(&reorder(q(&[1, 2, 3, 4]), &[3, 1])), vec![3, 1, 2, 4]);
        // Unknown ids are ignored; nothing is dropped or duplicated.
        assert_eq!(ids(&reorder(q(&[1, 2]), &[9, 2, 2])), vec![2, 1]);
        assert_eq!(ids(&reorder(q(&[]), &[1])), Vec::<u32>::new());
    }

    #[test]
    fn support_ticket_url_rejects_traversal_and_bad_origins() {
        for bad in [
            "https://help.steampowered.com/en/%2e%2e/admin",
            "https://help.steampowered.com/en/../admin",
            "https://help.steampowered.com.evil.tld/en/",
            "https://user@help.steampowered.com/en/",
            "http://help.steampowered.com/en/",
        ] {
            assert!(super::validate_support_ticket_url(bad).is_err(), "must reject {bad}");
        }
        assert!(super::validate_support_ticket_url("https://help.steampowered.com/en/wizard/HelpRequest/HT-1234").is_ok());
    }

    #[test]
    fn disconnected_playtime_request_filters_and_maps_fields() {
        let steam_id: model::SteamId = 76561198000000123;
        let expected_owner = model::account_id(steam_id);
        let sessions = vec![
            crate::offline::PlaySession { app_id: 440, start: 1_700_000_000, seconds: 300, offline: true, reported: false },
            // Already reported: must be skipped.
            crate::offline::PlaySession { app_id: 570, start: 1_700_000_500, seconds: 600, offline: true, reported: true },
            // Zero seconds: must be skipped.
            crate::offline::PlaySession { app_id: 730, start: 1_700_000_900, seconds: 0, offline: false, reported: false },
            // Disconnected (not offline mode) with large seconds clamped to u32::MAX.
            crate::offline::PlaySession { app_id: 730, start: 1_700_001_000, seconds: u64::from(u32::MAX) + 50, offline: false, reported: false },
        ];

        let (req, unsent) = super::build_disconnected_playtime_request(steam_id, &sessions).expect("should build request");
        assert_eq!(unsent.len(), 2);
        assert_eq!(req.play_sessions.len(), 2);

        assert_eq!(req.play_sessions[0].appid, Some(440));
        assert_eq!(req.play_sessions[0].session_time_start, Some(1_700_000_000));
        assert_eq!(req.play_sessions[0].seconds, Some(300));
        assert_eq!(req.play_sessions[0].offline, Some(true));
        assert_eq!(req.play_sessions[0].owner, Some(expected_owner));

        assert_eq!(req.play_sessions[1].appid, Some(730));
        assert_eq!(req.play_sessions[1].session_time_start, Some(1_700_001_000));
        assert_eq!(req.play_sessions[1].seconds, Some(u32::MAX));
        assert_eq!(req.play_sessions[1].offline, Some(false));
        assert_eq!(req.play_sessions[1].owner, Some(expected_owner));

        // When all sessions are already reported or zero-second, returns None.
        let none = super::build_disconnected_playtime_request(steam_id, &sessions[1..3]);
        assert!(none.is_none());
    }

    #[test]
    fn store_stats_reply_never_falsely_reports_synced_on_offline_or_failure() {
        use crate::ipc::protocol::{CapabilityBoundary, InGameCapability, Reply, capability_boundary};

        let (ok_reply, ok_queue) = super::classify_store_stats_reply(net::eresult::OK, 42);
        assert!(!ok_queue);
        assert!(matches!(ok_reply, Reply::Stored { eresult: 1, crc: 42, synced: true, .. }));

        // Connection loss (EResult 3) queues locally for retry, but stays unsynced & non-OK.
        let (no_conn_reply, no_conn_queue) = super::classify_store_stats_reply(3, 42);
        assert!(no_conn_queue);
        assert!(matches!(no_conn_reply, Reply::Stored { eresult: 3, crc: 42, synced: false, .. }));

        // Server/validation failure (EResult 2) neither queues nor claims synced.
        let (fail_reply, fail_queue) = super::classify_store_stats_reply(net::eresult::FAIL, 42);
        assert!(!fail_queue);
        assert!(matches!(fail_reply, Reply::Stored { eresult: 2, crc: 42, synced: false, .. }));

        // Capability boundaries distinguish local/offline, Aurora-direct, and official-client-only.
        assert_eq!(capability_boundary(InGameCapability::AchievementsAndStatsSync, false), CapabilityBoundary::LocalOnly);
        assert_eq!(capability_boundary(InGameCapability::AchievementsAndStatsSync, true), CapabilityBoundary::AuroraDirect);
        assert_eq!(capability_boundary(InGameCapability::FriendLiveStatus, false), CapabilityBoundary::LocalOnly);
        assert_eq!(capability_boundary(InGameCapability::FriendLiveStatus, true), CapabilityBoundary::AuroraDirect);
        assert_eq!(capability_boundary(InGameCapability::InventoryReadWrite, false), CapabilityBoundary::LocalOnly);
        assert_eq!(capability_boundary(InGameCapability::InventoryReadWrite, true), CapabilityBoundary::AuroraDirect);
        assert_eq!(capability_boundary(InGameCapability::InventoryPurchaseCheckout, true), CapabilityBoundary::OfficialClientRequired);
    }
}

/// The wishlist in its own order ("Your rank"), as (game, date added).
fn wishlist_in_order(items: &[proto::webui::CWishlistGetWishlistResponseWishlistItem]) -> Vec<(AppId, u64)> {
    let mut ranked: Vec<crate::wishlist::Ranked> =
        items.iter().map(|i| crate::wishlist::Ranked { app_id: i.appid(), priority: i.priority(), added: i.date_added() as u64 }).collect();
    crate::wishlist::sort(&mut ranked);
    ranked.into_iter().map(|r| (r.app_id, r.added)).collect()
}

/// Fetch the signed-in user's Steam Points balance via `ILoyaltyRewardsService/GetSummary/v1/`.
async fn fetch_points_balance(conn: &net::Connection, refresh_token: &str, me: SteamId) -> Result<u64, String> {
    if refresh_token.is_empty() || me == 0 {
        return Err("Not signed in".into());
    }
    let token_req = proto::CAuthenticationAccessTokenGenerateForAppRequest {
        refresh_token: Some(refresh_token.to_string()),
        steamid: Some(me),
        ..Default::default()
    };
    let tok: proto::CAuthenticationAccessTokenGenerateForAppResponse = conn
        .call("Authentication.GenerateAccessTokenForApp#1", &token_req)
        .await
        .map_err(|e| e.to_string())?;
    let access = tok.access_token();
    if access.is_empty() {
        return Err("No access token".into());
    }
    let v: serde_json::Value = crate::http()
        .get("https://api.steampowered.com/ILoyaltyRewardsService/GetSummary/v1/")
        .timeout(std::time::Duration::from_secs(12))
        .query(&[("access_token", access), ("steamid", &me.to_string())])
        .send()
        .await
        .map_err(|e| e.to_string())?
        .error_for_status()
        .map_err(|e| e.to_string())?
        .json()
        .await
        .map_err(|e| e.to_string())?;
    let pts = v
        .get("response")
        .and_then(|r| r.get("summary"))
        .and_then(|s| s.get("points"))
        .and_then(|p| p.as_u64().or_else(|| p.as_str().and_then(|s| s.parse().ok())))
        .ok_or_else(|| "Steam didn't return a points balance".to_string())?;
    Ok(pts)
}

#[cfg(test)]
mod workshop_query_tests {
    use super::*;

    fn sample_entry(id: u64, title: &str, description: &str) -> model::WorkshopEntry {
        model::WorkshopEntry {
            id,
            title: title.into(),
            preview: None,
            description: description.into(),
            size: 1024,
            subscriptions: 10,
            favorited: 2,
            updated: 100,
            votes_up: 5,
            votes_down: 0,
            tags: vec![],
        }
    }

    #[test]
    fn subscribed_query_sentinel_and_search_filter_behave_cleanly() {
        assert!(crate::workshop::is_subscribed_query(crate::workshop::WORKSHOP_QUERY_SUBSCRIBED));
        assert!(!crate::workshop::is_subscribed_query(3));

        let entries = vec![
            sample_entry(101, "Portal HD Textures", "Crisp 4K pack"),
            sample_entry(202, "Co-op Chamber", "Two-player puzzle map"),
        ];
        // Empty search preserves server_total (e.g. paginated total > page size).
        let (all, total) = filter_subscribed_workshop_entries(entries.clone(), 42, "   ");
        assert_eq!(all.len(), 2);
        assert_eq!(total, 42);

        // Case-insensitive title/description/id matching.
        let (by_title, total_t) = filter_subscribed_workshop_entries(entries.clone(), 42, "portal");
        assert_eq!(by_title.len(), 1);
        assert_eq!(by_title[0].id, 101);
        assert_eq!(total_t, 1);

        let (by_desc, _) = filter_subscribed_workshop_entries(entries.clone(), 42, "PUZZLE");
        assert_eq!(by_desc.len(), 1);
        assert_eq!(by_desc[0].id, 202);

        let (by_id, _) = filter_subscribed_workshop_entries(entries, 42, "202");
        assert_eq!(by_id.len(), 1);
        assert_eq!(by_id[0].id, 202);
    }
}


#[cfg(test)]
mod w15_frozen_dlc_admission_tests {
    use super::*;
    use crate::download::{FrozenDlcPlan, FrozenDlcReady, InstallRequest};
    use std::sync::{Arc, atomic::{AtomicBool, Ordering}};
    use std::time::{Duration,Instant};

    fn plan() -> Arc<FrozenDlcPlan> {
        let root = if cfg!(windows) { "C:/fixture" } else { "/fixture" };
        Arc::new(FrozenDlcPlan { owner:7, login_epoch:9, app_id:42, ticket:10,
            request: InstallRequest { app_id:42, library:root.into(), steam_root:root.into(),
                #[cfg(all(target_os="linux",target_arch="aarch64"))] target:None,
                branch:"public".into(), language:"english".into(), platform:"linux".into(),
                skip_dlc:vec![43], add_dlc:vec![44] },
            installed_build:22, depot_manifests:vec![(5,20)], target_manifests:vec![(5,21),(6,31)] })
    }
    #[test]
    fn exact_worker_and_decoded_target_only_and_terminal_once() {
        let plan = plan();
        let progress = Arc::new(depot::Progress::default());
        let active = (42,progress.clone());
        let now=Instant::now();
        let mut actor=ActiveFrozenDlc {language:None,plan:plan.clone(), live:Arc::new(AtomicBool::new(true)),
            expires:now+Duration::from_secs(2),receipt:None};
        let proof = |p:Arc<FrozenDlcPlan>, progress:Arc<depot::Progress>, resolved| {
            let (advance,_reply)=tokio::sync::oneshot::channel();
            FrozenDlcReady {plan:p,progress,resolved,advance}
        };
        let valid=proof(plan.clone(),progress.clone(),vec![(6,31),(5,21)]);
        assert!(actor.can_accept(&valid,7,9,Some(&active),now));
        assert!(!actor.can_accept(&valid,8,9,Some(&active),now));
        assert!(!actor.can_accept(&valid,7,10,Some(&active),now));
        assert!(!actor.can_accept(&valid,7,9,None,now));
        assert!(!actor.can_accept(&valid,7,9,Some(&active),actor.expires));
        assert!(!actor.can_accept(&proof(Arc::new((*plan).clone()),progress.clone(),vec![(5,21),(6,31)]),7,9,Some(&active),now));
        assert!(!actor.can_accept(&proof(plan.clone(),Arc::new(depot::Progress::default()),vec![(5,21),(6,31)]),7,9,Some(&active),now));
        assert!(!actor.can_accept(&proof(plan.clone(),progress.clone(),vec![(5,20)]),7,9,Some(&active),now));
        progress.cancel.store(true,Ordering::Release);
        assert!(!actor.can_accept(&valid,7,9,Some(&active),now));
        progress.cancel.store(false,Ordering::Release);
        actor.live.store(false,Ordering::Release);
        assert!(!actor.can_accept(&valid,7,9,Some(&active),now));
        let (tx,rx)=std::sync::mpsc::channel();
        let sink:Sink=Arc::new(move|event|{let _=tx.send(event);});
        actor.report(false,&sink); actor.report(true,&sink);
        assert!(matches!(rx.try_recv(),Ok(Event::DlcPlanReceipt{owner:7,login_epoch:9,app_id:42,ticket:10,accepted:false})));
        assert!(rx.try_recv().is_err());
    }
}
