//! One instance per open plugin. The native header, confirmation sheet and
//! text editor never share a DOM or an input queue with plugin content.
mod runtime;
mod shortcuts;
mod touch;
use super::super::{
    Dir, Press,
    loopback_webview::{LoopbackAction, LoopbackInputResult, LoopbackTarget, LoopbackWebView},
};
use super::{
    DrawerRows, Frame, Navigation, error_text,
    inventory::{Plugin, displayable},
    local_bridge::BridgeStatus,
    paint, qa_id,
    renderer::PaintFrame,
    web_input_guard::{self, CloseReason, GestureOrigin, HostEventQueueAction, KEYBOARD_GESTURE_WINDOW},
};
use crate::bigpicture::web_input::WebInput;
use egui::{Color32, ColorImage, Rect, TextureHandle, TextureOptions, Ui, pos2, vec2};
use i18n::{t, tr};
use runtime::Fault;
use serde_json::{Value, json};
use std::{
    collections::VecDeque,
    sync::{Arc, Mutex, atomic::{AtomicBool, AtomicU8, Ordering}},
    time::{Duration, Instant},
};
use tokio::sync::{mpsc, oneshot};
use ui::{Theme, icons, widgets as w};

#[derive(Debug, PartialEq, Eq)]
enum ExternalNavigationPlan {
    LoopbackWebUi(LoopbackTarget),
    NativeRoute { page: String, arg: Option<String> },
    ExternalBrowser(String),
    Rejected,
}

// Called only after the existing grant, isolation and native confirmation checks.
fn plan_external_navigation(url: &str) -> ExternalNavigationPlan {
    match runtime::classify_external_url_target(url) {
        runtime::ExternalUrlTarget::LoopbackWebUi(target) => {
            match LoopbackTarget::parse(&target) {
                Ok(validated) => ExternalNavigationPlan::LoopbackWebUi(validated),
                Err(_) => ExternalNavigationPlan::Rejected,
            }
        }
        runtime::ExternalUrlTarget::ExternalBrowser(target) => {
            let Some(safe) = crate::links::safe_web_target(&target) else {
                return ExternalNavigationPlan::Rejected;
            };
            if let Some((page, arg)) = crate::links::in_app(safe.as_str()) {
                return ExternalNavigationPlan::NativeRoute { page, arg };
            }
            ExternalNavigationPlan::ExternalBrowser(safe.into())
        }
        runtime::ExternalUrlTarget::Rejected => ExternalNavigationPlan::Rejected,
    }
}

#[cfg(test)]
fn external_navigation_action(url: &str, open: impl FnOnce(&str) -> bool) -> Option<extensions::Action> {
    match plan_external_navigation(url) {
        ExternalNavigationPlan::LoopbackWebUi(target) => {
            (!open(target.as_url())).then(|| extensions::Action::Toast(t!("Not available in Aurora").into()))
        }
        ExternalNavigationPlan::NativeRoute { page, arg } => {
            Some(extensions::Action::Navigate { page, arg })
        }
        ExternalNavigationPlan::ExternalBrowser(target) => {
            (!open(&target)).then(|| extensions::Action::Toast(t!("Not available in Aurora").into()))
        }
        ExternalNavigationPlan::Rejected => {
            Some(extensions::Action::Toast(t!("This web link is invalid or not allowed.").into()))
        }
    }
}

enum Action {
    Page(Value),
    Decide(u64, bool),
    Remember(u64),
    TrustSession(u64),
    SyncLiveTheme,
}

fn read_live_theme_css(ctx: &egui::Context) -> String {
    let prefs = super::theme_bridge::DeckyVisualPrefs::from_ctx(ctx, false, 100);
    prefs.css_for_ctx(ctx, egui::Id::unique(super::native_modal::LIVE_THEME_CTX_KEY))
}
#[derive(Clone, Copy)]
enum ReviewDecision {
    Deny,
    Allow,
    Remember,
    TrustSession,
}
pub(super) struct Review {
    id: u64,
    method: String,
    args: String,
    until: Instant,
    persistent: bool,
    kind: ReviewKind,
}
#[derive(Clone, Copy, PartialEq, Eq)]
enum ReviewKind {
    Request,
    // Only the host sets this from the original, typed RPC and verified scope.
    SessionEligible,
    // P09b.09 / P09b.10: Outbound diagnostic report/upload preview with
    // mandatory redaction summary and explicit per-action confirmation
    // defaulting to Cancel (never eligible for Always allow).
    ReportPreview {
        summary: super::redaction::RedactionSummary,
    },
    // `disclosure` is an i18n key from the trusted declaration; `root` mirrors
    // the native plugin flag so root plugins still show the warning.
    LocalBridge {
        disclosure: &'static str,
        #[allow(dead_code)] // Retained to mirror the native plugin root flag from local_bridge.
        root: bool,
    },
}
impl Review {
    // Last display boundary: a legacy/injected review must not put raw URL credentials
    // on the native sheet either. Malformed/pre-truncated JSON is not safe to show.
    fn display_args(&self) -> std::borrow::Cow<'_, str> {
        if self.method != "open_external_url" {
            return std::borrow::Cow::Borrowed(&self.args);
        }
        let args = serde_json::from_str::<Vec<Value>>(&self.args).unwrap_or_default();
        super::redaction::external_url_args_display(&args).into()
    }

    pub(super) fn bridge(id: u64, until: Instant, persistent: bool, disclosure: &'static str, root: bool) -> Self {
        Self {
            id,
            method: String::new(),
            args: String::new(),
            until,
            persistent,
            kind: ReviewKind::LocalBridge { disclosure, root },
        }
    }
}
pub(super) enum Notice {
    Ask(Review),
    Expired(u64),
    Warning(bool),
    DeclaredBridgeOff,
    SaveFailed(u64),
    Bridge(BridgeStatus),
    Keyboard(Value),
    AlwaysRender(bool),
    Back,
    Failure(Fault),
}
// Normal notifications retain the original bound. The final authenticated
// failure still fits when that bound is full, preserving order with Back,
// consent and frame-related notices without awaiting the UI.
const HOST_NOTICE_CAPACITY: usize = 32;

fn host_notice_channel() -> (mpsc::Sender<Notice>, mpsc::Receiver<Notice>, mpsc::OwnedPermit<Notice>) {
    let (send, events) = mpsc::channel(HOST_NOTICE_CAPACITY + 1);
    let terminal = send.clone().try_reserve_owned().ok().expect("fresh host notice queue");
    (send, events, terminal)
}

// A per-host queue for launch options only: hide can retire every outstanding
// request without changing the ordering or permission of unrelated host actions.
const LAUNCH_OPTIONS_QUEUE: usize = 16;
const LAUNCH_OPTIONS_WAIT: Duration = Duration::from_secs(3);
const OPTIONS_PENDING: u8 = 0;
const OPTIONS_COMMITTING: u8 = 1;
const OPTIONS_RETIRED: u8 = 2;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct LaunchOptionsOwner {
    owner: u64,
    launch_epoch: u64,
    login: u64,
}

impl LaunchOptionsOwner {
    fn live(f: &Frame<'_>) -> Option<Self> {
        let owner = f.app.state.steam_id;
        let launch_epoch = f.app.state.launch_epoch;
        let login = f.app.qam_identity_epochs().0;
        (f.app.state.phase == client::state::Phase::LoggedIn && owner != 0 && launch_epoch != 0
            && login != 0 && !f.app.demo).then_some(Self { owner, launch_epoch, login })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct LaunchOptionsScope {
    owner: LaunchOptionsOwner,
    visit: u64,
}

// This guard is owned by the runtime future. Dropping the future, including
// runtime cancellation or timeout, revokes an unstarted write. COMMITTING is
// the synchronous UI transaction's linearization point; we must not report a
// timeout for that transaction while its real result is still outstanding.
struct CancelLaunchOptions(Arc<AtomicU8>);
impl Drop for CancelLaunchOptions {
    fn drop(&mut self) {
        let _ = self.0.compare_exchange(OPTIONS_PENDING, OPTIONS_RETIRED,
            Ordering::AcqRel, Ordering::Acquire);
    }
}

struct LaunchOptionsRequest {
    scope: LaunchOptionsScope,
    appid: u32,
    options: String,
    until: Instant,
    state: Arc<AtomicU8>,
    reply: oneshot::Sender<Result<(), &'static str>>,
}

impl LaunchOptionsRequest {
    fn pending(&self, scope: LaunchOptionsScope, now: Instant) -> bool {
        self.scope == scope && self.appid != 0 && now < self.until
            && !self.reply.is_closed() && self.state.load(Ordering::Acquire) == OPTIONS_PENDING
    }

    // Called immediately before the synchronous authoritative save, after all
    // owner, view, target and visibility gates. Timeout/drop and commit contend
    // on the same state; no cancelled queued request can later win this claim.
    fn claim(&self, scope: LaunchOptionsScope, now: Instant) -> bool {
        self.pending(scope, now) && self.state.compare_exchange(
            OPTIONS_PENDING, OPTIONS_COMMITTING, Ordering::AcqRel, Ordering::Acquire).is_ok()
    }

    fn commit_with(&self, scope: LaunchOptionsScope, now: Instant, visible: bool,
        persist: impl FnOnce() -> Result<(), &'static str>) -> Result<(), &'static str>
    {
        if !visible || !self.claim(scope, now) { return Err(t!("Permission denied")); }
        persist()
    }

    fn finish(self, result: Result<(), &'static str>) {
        let old = self.state.swap(OPTIONS_RETIRED, Ordering::AcqRel);
        let result = if result.is_ok() && old != OPTIONS_COMMITTING {
            Err(t!("Aurora service unavailable"))
        } else { result };
        let _ = self.reply.send(result);
    }
}

struct PreparedLaunchOptions {
    request: LaunchOptionsRequest,
    expected: crate::builtin::library::LaunchOptionsSnapshot,
    frame: u64,
}

type LaunchOptionsGate = Arc<Mutex<Option<LaunchOptionsScope>>>;

struct LaunchOptionsInbox {
    gate: LaunchOptionsGate,
    rx: mpsc::Receiver<LaunchOptionsRequest>,
    owner: Option<LaunchOptionsOwner>,
    visit: u64,
    active_pass: Option<u64>,
    shown_frame: Option<u64>,
    prepared: Option<PreparedLaunchOptions>,
}

impl LaunchOptionsInbox {
    fn new(owner: Option<LaunchOptionsOwner>) -> (mpsc::Sender<LaunchOptionsRequest>, Self) {
        let (tx, rx) = mpsc::channel(LAUNCH_OPTIONS_QUEUE);
        (tx, Self { gate: Arc::default(), rx, owner, visit: 1,
            active_pass: None, shown_frame: None, prepared: None })
    }

    fn scope(&self) -> Option<LaunchOptionsScope> {
        Some(LaunchOptionsScope { owner: self.owner?, visit: self.visit })
    }

    fn show(&mut self, frame: u64) {
        self.shown_frame = Some(frame);
        if let Ok(mut gate) = self.gate.lock() { *gate = self.scope(); }
    }

    fn current(&self, owner: Option<LaunchOptionsOwner>, pass: u64, frame: u64) -> Option<LaunchOptionsScope> {
        let scope = self.scope()?;
        (owner == Some(scope.owner) && self.active_pass == Some(pass)
            && self.shown_frame.is_some_and(|shown| shown == frame || shown.checked_add(1) == Some(frame))
            && self.gate.lock().ok().is_some_and(|g| *g == Some(scope))).then_some(scope)
    }

    fn retire(&mut self) {
        // Serialize retirement with enqueue so the old visit has no late send
        // after this drain, even if a same-owner host becomes visible again.
        if let Ok(mut gate) = self.gate.lock() { *gate = None; }
        self.visit = self.visit.wrapping_add(1).max(1);
        self.active_pass = None;
        self.shown_frame = None;
        if let Some(p) = self.prepared.take() { p.request.finish(Err(t!("Permission denied"))); }
        while let Ok(r) = self.rx.try_recv() { r.finish(Err(t!("Permission denied"))); }
    }
}

fn dispatch_launch_options(
    tx: mpsc::Sender<LaunchOptionsRequest>, gate: LaunchOptionsGate, ctx: egui::Context,
    appid: u32, options: String,
) -> runtime::ServiceDispatchFuture {
    // Freeze the native view identity when the already-authorized typed RPC is
    // dispatched, not when a delayed future is polled or the host is reopened.
    let scope = gate.lock().ok().and_then(|g| *g);
    let until = Instant::now() + LAUNCH_OPTIONS_WAIT;
    Box::pin(async move {
        let scope = scope.ok_or(t!("Permission denied"))?;
        let state = Arc::new(AtomicU8::new(OPTIONS_PENDING));
        let _cancel = CancelLaunchOptions(state.clone());
        let (reply, mut result) = oneshot::channel();
        {
            let guard = gate.lock().map_err(|_| t!("Aurora service unavailable"))?;
            if *guard != Some(scope) || appid == 0 || Instant::now() >= until {
                return Err(t!("Permission denied"));
            }
            tx.try_send(LaunchOptionsRequest { scope, appid, options, until, state: state.clone(), reply })
                .map_err(|_| t!("Aurora service unavailable"))?;
        }
        ctx.request_repaint();
        let receipt = tokio::select! {
            biased;
            received = &mut result => received,
            _ = tokio::time::sleep_until(until.into()) => {
                if state.compare_exchange(OPTIONS_PENDING, OPTIONS_RETIRED,
                    Ordering::AcqRel, Ordering::Acquire).is_ok() {
                    return Err(t!("Aurora service unavailable"));
                }
                // A save already won the claim, or a rejection is on its
                // way. Await the single real receipt; do not invent a result.
                result.await
            }
        };
        receipt.map_err(|_| t!("Aurora service unavailable"))??;
        Ok(json!({"ok": true, "appid": appid}))
    })
}

#[cfg(test)]
mod launch_options_receipt_tests {
    use super::*;
    use crate::builtin::library::LaunchOptionsSnapshot;

    fn owner() -> LaunchOptionsOwner {
        LaunchOptionsOwner { owner: 7, launch_epoch: 9, login: 11 }
    }

    fn show(inbox: &mut LaunchOptionsInbox, frame: u64, pass: u64) -> LaunchOptionsScope {
        inbox.active_pass = Some(pass);
        inbox.show(frame);
        inbox.scope().unwrap()
    }

    fn request(scope: LaunchOptionsScope, until: Instant) -> (
        LaunchOptionsRequest, oneshot::Receiver<Result<(), &'static str>>
    ) {
        let (reply, receipt) = oneshot::channel();
        (LaunchOptionsRequest {
            scope, appid: 12, options: "--fixture".into(), until,
            state: Arc::new(AtomicU8::new(OPTIONS_PENDING)), reply,
        }, receipt)
    }

    #[test]
    fn launch_options_receipt_requires_claim_and_provider_result() {
        let (_, mut inbox) = LaunchOptionsInbox::new(Some(owner()));
        let scope = show(&mut inbox, 2, 9);
        let now = Instant::now();
        let (r, mut reply) = request(scope, now + LAUNCH_OPTIONS_WAIT);
        assert!(reply.try_recv().is_err()); // queue acceptance is not success
        let result = r.commit_with(scope, now, true, || Ok(()));
        assert!(result.is_ok());
        assert!(!r.claim(scope, now)); // duplicate native consumption cannot rewrite
        assert!(reply.try_recv().is_err());
        r.finish(result);
        assert_eq!(reply.try_recv().unwrap(), Ok(()));

        let (r, mut reply) = request(scope, now + LAUNCH_OPTIONS_WAIT);
        r.finish(Ok(())); // a missing library/claim can never synthesize success
        assert!(reply.try_recv().unwrap().is_err());
        let (r, mut reply) = request(scope, now + LAUNCH_OPTIONS_WAIT);
        let result = r.commit_with(scope, now, true, || Err("fake readback failure"));
        r.finish(result);
        assert_eq!(reply.try_recv().unwrap(), Err("fake readback failure"));
    }

    #[test]
    fn launch_options_same_owner_relogin_hidden_target_and_expiry_fail_closed() {
        let (_, mut inbox) = LaunchOptionsInbox::new(Some(owner()));
        let scope = show(&mut inbox, 3, 25);
        let now = Instant::now();
        let (r, mut reply) = request(scope, now + LAUNCH_OPTIONS_WAIT);
        let other = LaunchOptionsOwner { login: 12, ..owner() };
        assert_eq!(inbox.current(Some(owner()), 25, 4), Some(scope));
        assert_eq!(inbox.current(Some(other), 25, 4), None);
        assert_eq!(inbox.current(Some(owner()), 26, 4), None);
        assert_eq!(inbox.current(Some(owner()), 25, 5), None);
        let wrong = LaunchOptionsScope { owner: other, ..scope };
        assert!(r.commit_with(wrong, now, true, || panic!("stale login committed")).is_err());
        assert!(r.commit_with(scope, now, false, || panic!("hidden app committed")).is_err());
        assert!(r.commit_with(scope, now + LAUNCH_OPTIONS_WAIT, true,
            || panic!("expired request committed")).is_err());
        r.finish(Err("stale"));
        assert_eq!(reply.try_recv().unwrap(), Err("stale"));
    }

    #[test]
    fn launch_options_hidden_visit_retires_prepared_and_queued_without_touching_next_visit() {
        let (tx, mut inbox) = LaunchOptionsInbox::new(Some(owner()));
        let scope = show(&mut inbox, 3, 25);
        let (r, mut prepared_receipt) = request(scope, Instant::now() + LAUNCH_OPTIONS_WAIT);
        let expected = LaunchOptionsSnapshot::fixture_history(scope.owner.owner, r.appid, &["old"])
            .pop()
            .expect("first synthetic edit");
        assert_eq!(expected.revision, 1);
        inbox.prepared = Some(PreparedLaunchOptions { request: r, frame: 3, expected });
        let (r, mut queued_receipt) = request(scope, Instant::now() + LAUNCH_OPTIONS_WAIT);
        assert!(tx.try_send(r).is_ok());
        inbox.retire();
        assert!(inbox.prepared.is_none());
        assert!(inbox.rx.try_recv().is_err());
        assert!(prepared_receipt.try_recv().unwrap().is_err());
        assert!(queued_receipt.try_recv().unwrap().is_err());
        let fresh = show(&mut inbox, 5, 40);
        assert_ne!(fresh, scope);
        let (stale, _) = request(scope, Instant::now() + LAUNCH_OPTIONS_WAIT);
        assert!(!stale.claim(fresh, Instant::now()));
    }

    #[test]
    fn launch_options_future_drop_and_deadline_contend_with_the_single_commit_claim() {
        let (_, mut inbox) = LaunchOptionsInbox::new(Some(owner()));
        let scope = show(&mut inbox, 3, 25);
        let now = Instant::now();
        let (r, mut reply) = request(scope, now + LAUNCH_OPTIONS_WAIT);
        drop(CancelLaunchOptions(r.state.clone()));
        assert!(r.commit_with(scope, now, true, || panic!("dropped future committed")).is_err());
        r.finish(Err("cancelled"));
        assert!(reply.try_recv().unwrap().is_err());

        let (r, mut reply) = request(scope, now + LAUNCH_OPTIONS_WAIT);
        let guard = CancelLaunchOptions(r.state.clone());
        assert!(r.claim(scope, now));
        drop(guard); // already synchronously claimed, no fictitious timeout
        assert_eq!(r.state.load(Ordering::Acquire), OPTIONS_COMMITTING);
        r.finish(Ok(()));
        assert_eq!(reply.try_recv().unwrap(), Ok(()));

        let (r, _receipt) = request(scope, now);
        assert!(!r.claim(scope, now));
        let (r, receipt) = request(scope, now + LAUNCH_OPTIONS_WAIT);
        drop(receipt);
        assert!(!r.claim(scope, now));
    }

    #[test]
    fn launch_options_snapshot_is_not_recaptured_after_a_competing_edit() {
        let (_, mut inbox) = LaunchOptionsInbox::new(Some(owner()));
        let scope = show(&mut inbox, 3, 25);
        let now = Instant::now();
        let (r, mut reply) = request(scope, now + LAUNCH_OPTIONS_WAIT);
        let history = LaunchOptionsSnapshot::fixture_history(
            scope.owner.owner,
            r.appid,
            &["seed-a", "seed-b", "seed-c", "old", "other", "old"],
        );
        // Capture the earlier revision and the final same-text ABA edit from
        // one in-memory owner/app history, not from hand-written tokens.
        let expected = history[3].clone();
        let prepared = PreparedLaunchOptions { request: r, expected, frame: 3 };
        let current = &history[5];
        assert_eq!(prepared.expected.text, "old");
        assert_eq!(current.text, prepared.expected.text);
        assert_eq!((prepared.expected.revision, current.revision), (4, 6));
        let writes = std::cell::Cell::new(0);
        let result = prepared.request.commit_with(scope, now, true, || {
            if prepared.expected.revision != current.revision || prepared.expected.text != current.text {
                return Err("fake provider conflict");
            }
            writes.set(writes.get()+1);
            Ok(())
        });
        prepared.request.finish(result);
        assert_eq!(writes.get(), 0);
        assert_eq!(reply.try_recv().unwrap(), Err("fake provider conflict"));
    }

    #[tokio::test(flavor = "current_thread")]
    async fn launch_options_rpc_waits_for_receipt_and_delayed_dispatch_cannot_rebind() {
        let (tx, mut inbox) = LaunchOptionsInbox::new(Some(owner()));
        let scope = show(&mut inbox, 3, 25);
        let ctx = egui::Context::default();
        let future = dispatch_launch_options(tx.clone(), inbox.gate.clone(), ctx.clone(), 12, "--fixture".into());
        let task = tokio::spawn(future);
        let r = inbox.rx.recv().await.unwrap();
        assert_eq!(r.scope, scope);
        assert!(!task.is_finished());
        let receipt = r.commit_with(scope, Instant::now(), true, || Ok(()));
        r.finish(receipt);
        assert_eq!(task.await.unwrap().unwrap(), json!({"ok":true,"appid":12}));

        let delayed = dispatch_launch_options(tx.clone(), inbox.gate.clone(), ctx.clone(), 12, "new".into());
        inbox.retire();
        show(&mut inbox, 4, 26);
        assert!(delayed.await.is_err());
        assert!(inbox.rx.try_recv().is_err());

        // Backpressure never reports a successful queue admission.
        let scope = inbox.scope().unwrap();
        let mut replies = Vec::new();
        for _ in 0..LAUNCH_OPTIONS_QUEUE {
            let (r, reply) = request(scope, Instant::now() + LAUNCH_OPTIONS_WAIT);
            assert!(tx.try_send(r).is_ok());
            replies.push(reply);
        }
        assert!(dispatch_launch_options(tx, inbox.gate.clone(), ctx, 12, "extra".into()).await.is_err());
        inbox.retire();
        assert!(replies.iter_mut().all(|reply| reply.try_recv().unwrap().is_err()));
    }
}

enum HostUiAction {
    RunGame { appid: u32 },
    NavigateApp { appid: u32 },
    NavigateExternalUrl { url: String },
}

pub(super) trait UiActionSink {
    fn push_action(&mut self, action: extensions::Action);
    fn run_game(&mut self, appid: u32);
    fn loopback_env(&mut self) -> (tokio::runtime::Handle, f32);
    fn open_external_browser(&mut self, target: &str) -> bool;
}

impl UiActionSink for Frame<'_> {
    fn push_action(&mut self, action: extensions::Action) {
        self.actions.push(action);
    }

    fn run_game(&mut self, appid: u32) {
        crate::bigpicture::screens::with_library(self.app, self.actions, |lib, cx| {
            if lib.visible_to_plugins(appid) {
                lib.run_main_action(cx, appid);
            }
        });
    }

    fn loopback_env(&mut self) -> (tokio::runtime::Handle, f32) {
        (self.app._rt.handle().clone(), self.app.prefs.bigpicture_scale.clamp(0.75, 2.0))
    }

    fn open_external_browser(&mut self, target: &str) -> bool {
        crate::links::open_http(target)
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PageOffer {
    Accepted,
    Full,
    Closed,
}

pub(super) struct Host {
    actions: Option<mpsc::Sender<Action>>,
    // This is only an in-view receipt. The renderer protocol does not
    // prove the current DOM route, so never retain or replay a Back key.
    back_pressure_until: Option<Instant>,
    events: mpsc::Receiver<Notice>,
    pending_notices: VecDeque<Notice>,
    ui_actions: mpsc::Receiver<HostUiAction>,
    launch_options: LaunchOptionsInbox,
    frames: Arc<Mutex<Option<PaintFrame>>>,
    // Accepted hide/show edges are ordered with the first-party bridge.
    // An uploaded texture is not necessarily a presented one.
    visibility_epoch: u64,
    image_epoch: Option<u64>,
    resume_painted_frame: Option<u64>,
    image: Option<TextureHandle>,
    steam_fallback: Option<SteamFallbackTextureCache>,
    reviews: VecDeque<Review>,
    focused_review: Option<u64>,
    // Native review IDs already queued when the owner selected session trust.
    // Presentation only: no RPC is approved, sent, or removed by this timer.
    session_sweep: Option<(Instant, Vec<u64>)>,
    failure: Option<Fault>,
    recovery_focus_pending: bool,
    reconnect_sent: bool,
    size: [u32; 2],
    socket_warning: bool,
    warning: bool,
    save_failed: Option<u64>,
    bridge: Option<BridgeStatus>,
    read_only: bool,
    view_read_only: Arc<AtomicBool>, // Presentation only; never grants a capability.
    always_render: bool,
    paused: bool,
    // Page-side hide must not be overtaken by resume when the queue is full.
    hide_pending: bool,
    fixture: bool,
    language: String,
    plugin_name: String,
    plugin_version: Option<String>,
    started_at: Instant,
    startup_timeout: Duration,
    last_telemetry: Value,
    last_telemetry_at: Instant, // Poll cadence, distinct from successful publication.
    telemetry_retry_at: Option<Instant>,
    telemetry_attempt_frame: Option<u64>,
    last_playback_appid: Option<u32>,
    catalog_key: Option<TelemetryCatalogKey>,
    last_catalog_at: Instant,
    probe_changed: Option<bool>,
    editor: WebInput,
    keys: Vec<Press>,
    gesture: Option<Instant>,
    gesture_origin: Option<GestureOrigin>,
    last_web_close: Option<CloseReason>,
    pointer: Option<touch::Contact>,
    wheel: Option<touch::WheelWitness>,
    ctx: egui::Context,
    loopback_view: Option<LoopbackWebView>,
    // Owned by this exact Host/renderer visit, never transferable to another plugin.
    loopback_return: Option<LoopbackReturn>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum LoopbackReturn {
    AwaitParentPaint,
    Painted(u64),
}

// Non-blocking backstop slightly above renderer::mount_timeout() (12s) so a
// stalled bundle load or loader handshake never leaves the view stuck forever.
const STARTUP_TIMEOUT: Duration = Duration::from_secs(15);
const BACK_PRESSURE_NOTICE: Duration = Duration::from_secs(3);
const TELEMETRY_REFRESH_INTERVAL: Duration = Duration::from_secs(1);
const TELEMETRY_RETRY_INTERVAL: Duration = Duration::from_millis(250);
// Refresh unversioned hardware/catalog facts occasionally without building the
// library on every telemetry tick; launch and install changes bypass the wait.
const CATALOG_RECHECK: Duration = Duration::from_secs(15);

fn telemetry_catalog_due<T: PartialEq>(prev: Option<&T>, current: &T, age: Duration) -> bool {
    prev != Some(current) || age >= CATALOG_RECHECK
}

type TelemetryCatalogKey = (crate::bigpicture::Playback, u64, usize, usize);

fn telemetry_catalog_key(
    f: &Frame<'_>,
    playback: crate::bigpicture::Playback,
) -> TelemetryCatalogKey {
    (
        playback,
        f.app.state.playing_revision,
        f.app.local.installations.len(),
        f.app.state.apps.as_ref().map_or(0, |apps| apps.len()),
    )
}

#[test]
fn catalog_refresh_requires_changed_identity_or_expired_unversioned_data() {
    let previous = (3_u64, 7_usize);
    assert!(!telemetry_catalog_due(Some(&previous), &previous, Duration::from_secs(1)));
    assert!(telemetry_catalog_due(Some(&previous), &(3, 8), Duration::ZERO));
    assert!(telemetry_catalog_due(None, &previous, Duration::ZERO));
    assert!(telemetry_catalog_due(Some(&previous), &previous, CATALOG_RECHECK));
}
// Bounded recent user-interaction window permitting modal auto-focused inputs
// without allowing unsolicited background keyboard popups (defined in `web_input_guard`).

impl Drop for Host {
    fn drop(&mut self) {
        self.teardown();
    }
}

const LOADING_STEP_INTERVAL: Duration = Duration::from_millis(120);
const STEAM_LAST_TOAST_CTX_KEY: &str = "decky-host-steam-last-toast";

// One Host visit owns both the loading pixels and the actual GPU texture.
// No Context-global cache or cloned handle can outlive a retired visit.
struct SteamFallbackTextureCache {
    key: (u8, [usize; 2]),
    ctx: egui::Context,
    presentation: super::renderer::presentation::ViewPresentation,
    texture: TextureHandle,
}

fn steam_plugin_panel_span(rows: &DrawerRows<'_>) -> egui::Rangef {
    if rows.clip.is_positive() && rows.clip.width() >= rows.span.span() {
        rows.clip.x_range()
    } else {
        rows.span
    }
}

/// Paint a non-squeezing status pill docked to the bottom edge of `full_rect`
/// so non-blocking warnings never shift or rescale the Steam WebView viewport.
fn paint_steam_overlay_notice(painter: &egui::Painter, full_rect: Rect, notice: &str, s: f32) -> Option<Rect> {
    if !full_rect.is_finite() || !full_rect.is_positive() || !s.is_finite() || s <= 0.0
        || full_rect.width() < 40.0 || full_rect.height() < 40.0
    {
        return None;
    }
    let margin = 12.0 * s;
    let bounds = full_rect.shrink(margin);
    if !bounds.is_positive() {
        return None;
    }
    let pad_x = 12.0 * s;
    let pad_y = 8.0 * s;
    let inner_w = (bounds.width() - pad_x * 2.0 - 4.0 * s).max(1.0);
    let galley = painter.layout(
        notice.to_owned(),
        w::font(13.5 * s),
        crate::bigpicture::steam_skin::SpPalette::HIGH_EMPHASIS,
        inner_w,
    );
    let banner_h = (galley.size().y + pad_y * 2.0).max(28.0 * s).min(bounds.height());
    let banner = Rect::from_min_max(pos2(bounds.left(), bounds.bottom() - banner_h), bounds.max);
    let visible = banner.intersect(painter.clip_rect());
    if !visible.is_positive() {
        return None;
    }
    let painter = painter.with_clip_rect(visible);
    painter.rect_filled(banner, paint::radius(4.0 * s), super::renderer::presentation::STEAM_SURFACE_BG);
    painter.rect_filled(
        Rect::from_min_size(banner.min, vec2((3.0 * s).max(2.0), banner.height())),
        egui::CornerRadius::ZERO,
        crate::bigpicture::steam_skin::SpPalette::AMBER,
    );
    painter.galley(
        pos2(banner.left() + pad_x + 4.0 * s, banner.top() + pad_y),
        galley,
        crate::bigpicture::steam_skin::SpPalette::HIGH_EMPHASIS,
    );
    Some(visible)
}

fn draw_size(width: f32, height: f32) -> [u32; 2] {
    // Keep the original panel's CSS pixels usable even on a scaled UI.
    let width = width.clamp(325., 768.);
    let height = height.clamp(200., 1120.);
    [width.round() as u32, height.round() as u32]
}
fn key(press: Press) -> Option<&'static str> {
    Some(match press {
        Press::A => "accept",
        Press::B => "back",
        Press::X => "x",
        Press::Y => "y",
        Press::Move(Dir::Up) => "up",
        Press::Move(Dir::Down) => "down",
        Press::Move(Dir::Right) => "right",
        Press::Move(Dir::Left) => "left",
        Press::Lt => "lt",
        Press::Rt => "rt",
        Press::Lb => "lb",
        Press::Rb => "rb",
        Press::Start => "start",
        Press::Select => "select",
        _ => return None,
    })
}
fn local_preview(
    plugin: &Plugin,
    owner: u64,
    logged_in: bool,
    isolated: bool,
    disclosure: Option<(u64, &str, &str)>,
) -> Option<super::collection_preview::Preview> {
    let (approved_owner, name, version) = disclosure?;
    if isolated || !logged_in || plugin.root || name != plugin.name || version.is_empty()
        || plugin.version.as_deref() != Some(version)
        || super::local_bridge::is_declared_plugin(plugin)
    {
        return None;
    }
    super::collection_preview::Preview::for_view(owner, Some(approved_owner), name)
}

pub(super) fn reset_verified_plugin_backoff(name: &str) {
    runtime::clear_plugin_recovery(name);
}

pub(super) fn reset_recoverable_plugin_backoff() {
    runtime::clear_recoverable_plugin_recovery();
}

pub(super) fn clear_verified_lifecycle_backoff(name: &str) {
    runtime::clear_verified_lifecycle_backoff(name);
}

#[cfg(test)]
pub(super) use runtime::Fault as RuntimeFault;

#[cfg(test)]
pub(super) fn record_plugin_fault_for_test(name: &str, fault: Fault) {
    runtime::record_plugin_fault_for_test(name, fault);
}

#[cfg(test)]
pub(super) fn check_plugin_attach_for_test(name: &str) -> Result<(), Fault> {
    runtime::check_plugin_attach_for_test(name)
}

fn live_plugin_view(logged_in: bool, owner: u64, demo: bool, local_surface: bool) -> bool {
    logged_in && owner != 0 && !demo && local_surface
}

// The authenticated SetCompatTool branch owns this future. The installed
// catalog is authoritative for non-empty requests; empty means clear.
// Only a successful edit may produce a success receipt for either action.
fn dispatch_compat_tool(
    appid: u32,
    tool_name: String,
    read_only: bool,
    isolated: bool,
    builds: impl FnOnce() -> Vec<(String, String)> + Send + 'static,
    edit: impl FnOnce(u32, Option<String>) -> std::io::Result<()> + Send + 'static,
) -> runtime::ServiceDispatchFuture {
    if read_only || isolated {
        return Box::pin(async { Err(t!("Permission denied")) });
    }
    Box::pin(async move {
        let applied = tokio::task::spawn_blocking(move || -> Result<String, &'static str> {
            let canonical = if tool_name.is_empty() {
                None
            } else {
                Some(builds().into_iter()
                    .find_map(|(name, _)| name.eq_ignore_ascii_case(&tool_name).then_some(name))
                    .ok_or(t!("Cannot review this request"))?)
            };
            edit(appid, canonical.clone()).map_err(|err| {
                if err.kind() == std::io::ErrorKind::PermissionDenied {
                    t!("Permission denied")
                } else {
                    t!("Aurora service unavailable")
                }
            })?;
            Ok(canonical.unwrap_or_default())
        }).await.map_err(|_| t!("Aurora service unavailable"))??;
        Ok(json!({"ok": true, "appid": appid, "tool_name": applied}))
    })
}

fn grant_owner(owner: u64, logged_in: bool, isolated: bool) -> Option<u64> {
    (!isolated && logged_in && owner != 0).then_some(owner)
}

fn bridge_allowed(
    dedicated: bool,
    isolated: bool,
    preview_profile: bool,
    isolated_probe: bool,
) -> bool {
    // A collection preview adds read-only data to this already-authenticated
    // local document; it does not revoke document-token bridge eligibility.
    // Preview-profile, isolated probe and fixture/demo views remain excluded.
    dedicated && !isolated && !preview_profile && !isolated_probe
}

// Native status text for the K09 local connection. The original plugin panel
// stays visible; this line is the host's own authorization and failure report,
// never plugin-provided text. It must stay accurate in both consent modes
// (default writes are allowed after host validation; strict is read-only).
fn bridge_text(status: BridgeStatus) -> &'static str {
    match status {
        BridgeStatus::AuthorizedOnce => {
            t!("Local connection authorized for this view.")
        }
        BridgeStatus::AuthorizedSaved => {
            t!("Local connection authorized by a saved permission.")
        }
        BridgeStatus::Denied => t!("The local connection was denied. Reopen the plugin to ask again."),
        BridgeStatus::Revoked => t!("The local connection was revoked. Reopen the plugin to ask again."),
        BridgeStatus::Unavailable => {
            t!("This plugin version or its content did not match the verified local connection declaration. The local connection is unavailable.")
        }
        BridgeStatus::BackendUnavailable => {
            t!("The local backend is not running or could not be verified. The local connection is unavailable.")
        }
        BridgeStatus::BackendChanged => t!("The verified local backend changed. The local connection was closed."),
        BridgeStatus::ReadOnlyRejected => {
            t!("The local connection did not accept this operation.")
        }
        BridgeStatus::ToolsUnavailable => {
            t!("The local compatibility tool list could not be verified, so the backend state was not requested.")
        }
        BridgeStatus::Disconnected => {
            t!("The local backend disconnected. The displayed state may be out of date; reopen the plugin to try again.")
        }
        BridgeStatus::MessageRejected => {
            t!("A local backend message exceeded the safe limit or was invalid, so it was not displayed.")
        }
        BridgeStatus::TooManyConnections => {
            t!("Too many local connections were requested. Only a small number of verified local connections are allowed.")
        }
        BridgeStatus::ProtocolError => {
            t!("The local connection received an invalid message and was closed.")
        }
    }
}

fn host_error_text(fault: Fault) -> &'static str {
    use super::loader::Failure;
    match fault {
        Fault::Source => t!("The plugin interface could not be verified. Refresh the plugin list."),
        Fault::Renderer => t!("The isolated plugin view stopped. Select Reconnect Decky to continue."),
        // The host watchdog includes startup and first paint, so a timeout
        // does not prove that the Loader itself was contacted.
        Fault::Loader(Failure::Timeout) => t!("The plugin or Decky Loader did not respond in time. Select Reconnect Decky to continue."),
        Fault::Loader(Failure::Interrupted) => t!("Connection to Decky Loader was lost. Select Reconnect Decky to continue."),
        Fault::Loader(failure) => error_text(failure),
    }
}

impl Host {
    pub(super) fn start(
        f: &mut Frame<'_>,
        rows: &DrawerRows<'_>,
        plugin: &Plugin,
        info: Value,
        fixture: bool,
        disclosure: Option<(u64, &str, &str)>,
        modal_hub: super::native_modal::NativeModalHub,
    ) -> Self {
        let logged_in = f.app.state.phase == client::state::Phase::LoggedIn;
        let isolated = fixture || f.app.demo;
        // Do not turn an offline or SSH request into a synthetic success.
        // The local inventory stays browsable, but live plugins require an
        // authenticated owner on the local surface.
        let allow_runtime = fixture || live_plugin_view(
            logged_in, f.app.state.steam_id, f.app.demo,
            super::loader::standard::HostSafetyPolicy::local_surface(),
        );
        let owner = grant_owner(f.app.state.steam_id, logged_in, isolated);
        let preview = local_preview(plugin, f.app.state.steam_id, logged_in, isolated, disclosure);
        // K09: the read-only local bridge is only eligible on a real Odin 3
        // session and is never offered to a demo, fixture, preview profile,
        // collection-preview view or isolated probe.
        let bridge_ok = bridge_allowed(
            super::dedicated_session(),
            isolated,
            client::store::preview_root().is_some(),
            std::env::var_os("AURORA_ISOLATED_PROBE").as_deref() == Some(std::ffi::OsStr::new("1")),
        );
        let steam_skin = crate::bigpicture::steam_skin_switch::is_steam_skin_ctx(rows.ui.ctx());
        let size = if steam_skin {
            let panel_span = steam_plugin_panel_span(rows);
            let css_w = (panel_span.span() / rows.s).clamp(325., 768.);
            let eff_s = (panel_span.span() / css_w).max(0.1);
            let viewport = rows.clip.intersect(rows.ui.clip_rect());
            let header_y = if viewport.is_positive() { rows.y.max(viewport.top()) } else { rows.y };
            let header_h = (super::STEAM_DECKY_HEADER_HEIGHT * rows.s).max(paint::MIN_HIT_TARGET_PX);
            let reserved = header_h + super::STEAM_DECKY_HEADER_PAD * rows.s;
            let clip_bottom = if viewport.is_positive() { viewport.bottom() } else { rows.clip.bottom() };
            let avail_px = (clip_bottom - (header_y + reserved)).max(120. * rows.s);
            draw_size(css_w, avail_px / eff_s)
        } else {
            draw_size(rows.span.span() / rows.s, (rows.clip.bottom() - rows.y) / rows.s - 82.)
        };
        let consent = super::grants::ConsentMode::native();
        // Default (non-strict) product policy: the host-service dispatch closure
        // must not impose a read-only per-plugin gate for a real local
        // document-token bridge view. Strict mode keeps it.
        let full_local_allow = runtime::default_full_local_allow(
            consent,
            bridge_ok,
            isolated,
            preview.is_some(),
            owner.is_some(),
            true,
            info["syntheticOnly"] == true,
        );
        let read_only = !full_local_allow && super::context::is_strictly_read_only_plugin(&plugin.name);
        let mut info = info;
        // The page uses the same native policy as the host so default mode
        // never adds a JavaScript-side read-only lock. Strict keeps K09's split.
        info["strictConsent"] = Value::Bool(consent.strict_consent());
        super::context::enforce_plugin_policy(&mut info, &plugin.name);
        let initial_telemetry = info.clone();
        let initial_playback_appid = f.app.state.playing.filter(|&id| id != 0);
        let language = info["language"].as_str().unwrap_or_default().to_owned();
        let plugin_name = plugin.name.clone();
        let plugin_version = plugin.version.clone();
        let plugin = plugin.clone();
        let frames = Arc::new(Mutex::new(None));
        let (actions, recv) = mpsc::channel(40);
        let (send, events, terminal) = host_notice_channel();
        let (ui_tx, ui_actions) = mpsc::channel(16);
        let (launch_tx, launch_options) = LaunchOptionsInbox::new(
            if !read_only && !isolated && allow_runtime { LaunchOptionsOwner::live(f) } else { None });
        let launch_gate = launch_options.gate.clone();
        let launch_ctx = rows.ui.ctx().clone();
        let view_read_only = Arc::new(AtomicBool::new(read_only));
        let client = runtime::Client {
            // Capture the original native hub synchronously with this Host.
            // Asynchronous runtime/Drop never look up another view's hub.
            modal_hub: Some(modal_hub),
            view_read_only: Arc::clone(&view_read_only),
            events: send,
            frames: frames.clone(),
            ctx: rows.ui.ctx().clone(),
        };
        let hooks = runtime::RuntimeHooks {
            live_theme_css: Some(read_live_theme_css),
            consent,
            service_dispatch: Some(Arc::new(move |method: &str, args: &Value| {
                match super::services::parse_host_action(method, args) {
                    Ok(super::services::HostServiceAction::FetchNoCors(req)) => {
                        if read_only || isolated {
                            return Some(Box::pin(async { Err(t!("Permission denied")) }));
                        }
                        Some(Box::pin(async move {
                            let resp = super::services::execute_fetch_no_cors(&req)
                                .await
                                .map_err(|_| t!("Aurora service unavailable"))?;
                            if resp.body_base64 {
                                Ok(json!({
                                    "status": resp.status,
                                    "headers": resp.headers,
                                    "body": resp.body,
                                    "bodyBase64": true,
                                }))
                            } else {
                                Ok(json!({
                                    "status": resp.status,
                                    "headers": resp.headers,
                                    "body": resp.body,
                                }))
                            }
                        }))
                    }
                    // This generic RPC is also a legitimate explicit compatibility
                    // choice. The setter records a value, not an install transaction,
                    // previous value, owner or revision; equality with a later tool
                    // name is not evidence that a removed shortcut owns this pin.
                    Ok(super::services::HostServiceAction::SetCompatTool { appid, tool_name }) => {
                        Some(dispatch_compat_tool(appid, tool_name, read_only, isolated,
                            client::proton_builds, client::try_set_app_proton))
                    }
                    Ok(super::services::HostServiceAction::SetLaunchOptions { appid, options }) => {
                        if read_only || isolated {
                            return Some(Box::pin(async { Err(t!("Permission denied")) }));
                        }
                        Some(dispatch_launch_options(launch_tx.clone(), launch_gate.clone(), launch_ctx.clone(),
                            appid, options))
                    }
                    Ok(super::services::HostServiceAction::SetResolutionOverride { appid, resolution }) => {
                        if read_only || isolated {
                            return Some(Box::pin(async { Err(t!("Permission denied")) }));
                        }
                        Some(Box::pin(async move {
                            let saved = tokio::task::spawn_blocking(move || {
                                client::runtime_config::set_resolution_override(appid, resolution)
                            })
                            .await
                            .map_err(|_| t!("Aurora service unavailable"))?
                            .map_err(|_| t!("Aurora service unavailable"))?;
                            Ok(json!({
                                "ok": true,
                                "appid": appid,
                                "resolution": saved.resolution_override,
                            }))
                        }))
                    }
                    Ok(super::services::HostServiceAction::RunGame { appid }) => {
                        if read_only || isolated {
                            return Some(Box::pin(async { Err(t!("Permission denied")) }));
                        }
                        let tx = ui_tx.clone();
                        Some(Box::pin(async move {
                            tx.try_send(HostUiAction::RunGame { appid })
                                .map_err(|_| t!("Aurora service unavailable"))?;
                            Ok(json!({"ok": true, "appid": appid}))
                        }))
                    }
                    Ok(super::services::HostServiceAction::NavigateApp { appid }) => {
                        if read_only || isolated {
                            return Some(Box::pin(async { Err(t!("Permission denied")) }));
                        }
                        let tx = ui_tx.clone();
                        Some(Box::pin(async move {
                            tx.try_send(HostUiAction::NavigateApp { appid })
                                .map_err(|_| t!("Aurora service unavailable"))?;
                            Ok(json!({"ok": true, "appid": appid}))
                        }))
                    }
                    Ok(super::services::HostServiceAction::NavigateExternalUrl { url }) => {
                        if read_only || isolated {
                            return Some(Box::pin(async { Err(t!("Permission denied")) }));
                        }
                        let tx = ui_tx.clone();
                        Some(Box::pin(async move {
                            tx.try_send(HostUiAction::NavigateExternalUrl { url })
                                .map_err(|_| t!("Aurora service unavailable"))?;
                            Ok(json!({"ok": true}))
                        }))
                    }
                    Ok(_) => Some(Box::pin(async { Err(t!("Permission denied")) })),
                    Err(super::services::ServiceError::ForbiddenTarget) => {
                        Some(Box::pin(async { Err(t!("Permission denied")) }))
                    }
                    Err(super::services::ServiceError::InvalidArgs) => {
                        Some(Box::pin(async { Err(t!("Cannot review this request")) }))
                    }
                    Err(_) => None,
                }
            })),
            on_fault: Some(Arc::new(|plugin_name: &str, is_timeout: bool| {
                if is_timeout {
                    let _ = super::management::record_runtime_rpc_timeout(plugin_name);
                } else {
                    let _ = super::management::record_runtime_crash(plugin_name);
                }
            })),
        };
        f.app._rt.spawn(async move {
            let fault = if allow_runtime {
                runtime::run_with_hooks(
                    plugin, info, preview, fixture, bridge_ok, size, recv, &client, owner, hooks,
                ).await.err()
            } else {
                Some(Fault::Loader(super::loader::Failure::Session))
            };
            if let Some(fault) = fault {
                let _ = terminal.send(Notice::Failure(fault));
            }
            client.ctx.request_repaint();
        });
        let now = Instant::now();
        let initial_catalog_key = (!fixture).then(|| {
            let playback = super::context::live_playback(f);
            telemetry_catalog_key(f, playback)
        });
        Self {
            actions: Some(actions),
            back_pressure_until: None,
            events,
            pending_notices: VecDeque::new(),
            ui_actions,
            launch_options,
            frames,
            visibility_epoch: 0,
            image_epoch: None,
            resume_painted_frame: None,
            image: None,
            steam_fallback: None,
            reviews: VecDeque::default(),
            focused_review: None,
            session_sweep: None,
            failure: None,
            recovery_focus_pending: false,
            reconnect_sent: false,
            size,
            socket_warning: false,
            warning: false,
            save_failed: None,
            bridge: None,
            view_read_only,
            read_only,
            always_render: false,
            paused: false,
            hide_pending: false,
            fixture,
            language,
            plugin_name,
            plugin_version,
            started_at: now,
            startup_timeout: STARTUP_TIMEOUT,
            last_telemetry: initial_telemetry,
            last_telemetry_at: now,
            telemetry_retry_at: None,
            telemetry_attempt_frame: None,
            last_playback_appid: initial_playback_appid,
            catalog_key: initial_catalog_key,
            last_catalog_at: now,
            probe_changed: None,
            editor: WebInput::default(),
            keys: Vec::new(),
            gesture: None,
            gesture_origin: None,
            last_web_close: None,
            pointer: None,
            wheel: None,
            ctx: rows.ui.ctx().clone(),
            loopback_view: None,
            loopback_return: None,
        }
    }
    fn send(&mut self, action: Action) {
        let Some(actions) = &self.actions else {
            self.fail(Fault::Renderer);
            return;
        };
        if actions.try_send(action).is_err() {
            self.fail(Fault::Renderer);
        }
    }
    fn page(&mut self, action: &str, data: Value) {
        self.send(Action::Page(json!({"action":action,"data":data})));
    }
    fn offer_page(&mut self, action: &str, data: Value) -> PageOffer {
        let result = match &self.actions {
            Some(actions) => match actions.try_send(Action::Page(json!({"action":action,"data":data}))) {
                Ok(()) => PageOffer::Accepted,
                Err(mpsc::error::TrySendError::Full(_)) => PageOffer::Full,
                Err(mpsc::error::TrySendError::Closed(_)) => PageOffer::Closed,
            },
            None => PageOffer::Closed,
        };
        if result == PageOffer::Closed {
            self.fail(Fault::Renderer);
        }
        result
    }

    fn page_best_effort(&mut self, action: &str, data: Value) -> bool {
        self.offer_page(action, data) == PageOffer::Accepted
    }

    fn accept_page_key(&mut self, press: Press, key: &'static str) -> bool {
        let result = self.offer_page("key", json!(key));
        if press == Press::B {
            self.back_pressure_until = (result == PageOffer::Full).then(|| Instant::now() + BACK_PRESSURE_NOTICE);
            if self.back_pressure_until.is_some() {
                self.ctx.request_repaint();
            }
        }
        result == PageOffer::Accepted
    }

    fn back_pressure_notice(&self, now: Instant) -> Option<&'static str> {
        (self.back_pressure_until.is_some_and(|until| now < until)
            && self.failure.is_none() && !self.paused && self.image.is_some()
            && !self.preempts_collection_input())
            .then(|| t!("Plugin view is busy. Press Back again or use the Back button."))
    }
    fn sync_language(&mut self, language: &str) {
        if self.fixture || self.language == language {
            return;
        }
        let Some(actions) = &self.actions else {
            return;
        };
        // This is only a caption refresh. On backpressure retry on a later
        // ordinary draw, without polling or treating a full queue as a fault.
        let update = json!({"action":"update","data":{"language":language}});
        match actions.try_send(Action::Page(update)) {
            Ok(()) => language.clone_into(&mut self.language),
            Err(mpsc::error::TrySendError::Full(_)) => {}
            Err(mpsc::error::TrySendError::Closed(_)) => self.fail(Fault::Renderer),
        }
    }
    pub(super) fn sync_live_theme(&mut self) {
        if self.failure.is_some() || self.paused || self.hide_pending {
            return;
        }
        let Some(actions) = &self.actions else {
            return;
        };
        // Non-blocking nudge: on backpressure the 500ms runtime tick catches
        // up without stalling the UI thread or displacing visible/input edges;
        // on Closed let prepare_show drain any queued Back/Failure notice.
        let _ = actions.try_send(Action::SyncLiveTheme);
    }
    pub(super) fn is_terminated(&self) -> bool {
        self.failure.is_some() || self.actions.is_none()
    }
    fn discard_ui_actions(&mut self) {
        self.ui_actions.close();
        while self.ui_actions.try_recv().is_ok() {}
    }
    fn teardown(&mut self) {
        // Close the runtime's biased termination branch first, before the
        // action sender is dropped. Buffered inputs are not a new authority
        // for a retiring renderer; its events.closed branch revokes the view,
        // calls and approvals before consuming subsequent actions.
        self.events.close();
        self.actions = None;
        self.back_pressure_until = None;
        while self.events.try_recv().is_ok() {}
        self.pending_notices.clear();
        self.telemetry_retry_at = None;
        self.telemetry_attempt_frame = None;
        self.launch_options.retire();
        self.launch_options.rx.close();
        self.discard_ui_actions();
        // Detach this host's frame mailbox even if the worker currently
        // holds its lock. Never block the draw thread or let a late frame
        // become the retired host's next image. Clear the old box when free.
        let frames=std::mem::take(&mut self.frames);
        if let Ok(mut frame)=frames.try_lock(){*frame=None;}
        self.editor.cancel();
        self.keys.clear();
        self.image = None;
        self.image_epoch = None;
        self.resume_painted_frame = None;
        self.steam_fallback = None;
        self.ctx.data_mut(|d| {
            d.remove_temp::<Option<&'static str>>(egui::Id::unique(STEAM_LAST_TOAST_CTX_KEY));
        });
        self.reviews.clear();
        self.focused_review = None;
        self.session_sweep = None;
        self.save_failed = None;
        self.bridge = None;
        self.always_render = false;
        self.paused = false;
        self.hide_pending = false;
        self.gesture = None;
        self.gesture_origin = None;
        self.last_web_close = None;
        self.pointer = None;
        self.wheel = None;
        self.loopback_view = None;
        self.loopback_return = None;
    }
    pub(super) fn always_render(&self) -> bool {
        self.always_render && self.failure.is_none() && !self.fixture && self.loopback_view.is_none()
    }
    pub(super) fn pause(&mut self) {
        self.steam_fallback = None;
        self.back_pressure_until = None;
        self.launch_options.retire();
        if self.loopback_view.take().is_some() {
            self.loopback_return = Some(LoopbackReturn::AwaitParentPaint);
        }
        self.cancel_touch();
        self.editor.cancel();
        self.keys.clear();
        self.gesture = None;
        self.gesture_origin = None;
        if self.failure.is_none() {
            if !self.paused {
                self.paused = true;
                self.hide_pending = true;
                self.resume_painted_frame = None;
            }
            let _ = self.queue_pending_hide();
        }
    }

    fn queue_visibility(&mut self, visible: bool) -> bool {
        let Some(epoch) = self.visibility_epoch.checked_add(1) else {
            self.fail(Fault::Renderer);
            return false;
        };
        if !self.page_best_effort("visible", Value::Bool(visible)) {
            return false;
        }
        self.visibility_epoch = epoch;
        true
    }

    fn resume_presentation_fenced(&self) -> bool {
        self.visibility_epoch != 0 && self.resume_painted_frame
            .is_none_or(|frame| frame == self.ctx.cumulative_frame_nr())
    }

    fn note_resume_paint(&mut self, active: bool, visible: Rect) {
        if active && !self.paused && !self.hide_pending
            && self.visibility_epoch != 0 && self.image_epoch == Some(self.visibility_epoch)
            && self.resume_painted_frame.is_none()
            && visible.is_finite() && visible.is_positive()
        {
            self.resume_painted_frame = Some(self.ctx.cumulative_frame_nr());
            // Do not replay the input batch which revealed this texture.
            self.ctx.request_repaint();
        }
    }

    fn queue_pending_hide(&mut self) -> bool {
        if self.hide_pending {
            // Always-render hosts can survive a drawer visit. Withdraw these
            // native scalars before hide (and before a later visible=true).
            let mut diff = serde_json::Map::new();
            if let Some(mut audio) = self.last_telemetry.get("audioState").and_then(Value::as_object).cloned()
                && audio.remove("bMuted").is_some()
            {
                diff.insert("audioState".to_owned(), Value::Object(audio));
            }
            if self.last_telemetry.get("perfState").and_then(|p| p.get("nOverlayLevel")).is_some() {
                diff.insert("perfState".to_owned(),
                    super::context::perf_level_snapshot(self.last_telemetry.get("perfState"), None));
            }
            if !diff.is_empty() {
                if !self.offer_telemetry_update(Instant::now(), diff.clone()) { return false; }
                for (key, value) in diff { self.last_telemetry[key] = value; }
            }
            if !self.queue_visibility(false) { return false; }
        }
        self.hide_pending = false;
        true
    }

    pub(super) fn resume(&mut self) {
        if self.loopback_view.is_some() || self.loopback_return_fenced() {
            return;
        }
        self.loopback_return = None;
        // Panel calls resume only for active rows, before drain_ui_actions.
        self.launch_options.active_pass = Some(self.ctx.cumulative_pass_nr());
        self.resume_renderer();
    }

    fn resume_renderer(&mut self) {
        if self.paused && self.failure.is_none() {
            // The page snapshots its original focus on hide, then restores it
            // on show. Do not drop either edge or reopen native input before
            // both are ordered in the renderer queue.
            if self.queue_pending_hide() && self.queue_visibility(true) {
                self.paused = false;
            } else if self.failure.is_none() {
                // Only retry while an active view is trying to resume.
                self.ctx.request_repaint_after(LOADING_STEP_INTERVAL);
            }
        }
    }
    fn open_loopback_webview(&mut self, rt: tokio::runtime::Handle, target: LoopbackTarget, scale: f32) {
        self.pause();
        if self.is_terminated() {
            return;
        }
        let screen = self.ctx.content_rect();
        self.loopback_view = Some(LoopbackWebView::start(rt, self.ctx.clone(), target, screen, scale));
        self.ctx.request_repaint();
    }
    fn close_loopback_webview(&mut self) {
        if self.loopback_view.take().is_some() {
            // The raw-input batch that just closed a child belongs to that child.
            // Keep the original parent renderer (and its saved focus) hidden.
            self.loopback_return = Some(LoopbackReturn::AwaitParentPaint);
            self.ctx.request_repaint();
        }
    }

    fn loopback_return_fenced(&self) -> bool {
        match self.loopback_return {
            Some(LoopbackReturn::AwaitParentPaint) => true,
            Some(LoopbackReturn::Painted(frame)) => frame == self.ctx.cumulative_frame_nr(),
            None => false,
        }
    }

    fn finish_loopback_parent_paint(&mut self, active_return: bool, visible: Rect) {
        if active_return && visible.is_finite() && visible.is_positive()
            && self.loopback_return == Some(LoopbackReturn::AwaitParentPaint)
        {
            self.resume_renderer();
            if !self.paused && self.failure.is_none() {
                // A second pass or a synthetic press in the same frame is still
                // stale; the first fresh batch after this paint can use the page.
                self.loopback_return = Some(LoopbackReturn::Painted(self.ctx.cumulative_frame_nr()));
                self.ctx.request_repaint();
            }
        }
    }

    pub(super) fn recoverable_focus(&self) -> Option<&'static str> {
        let recoverable = match self.failure {
            Some(Fault::Renderer) => true,
            Some(Fault::Loader(reason)) => super::is_recoverable_failure(reason),
            _ => false,
        };
        (recoverable && !self.reconnect_sent).then_some(super::HOST_RECONNECT_FOCUS)
    }
    fn take_recovery_focus(&mut self) -> Option<Navigation> {
        // Both actor failures and the local startup watchdog use the same
        // single native focus handoff; the retired page cannot handle it.
        if std::mem::take(&mut self.recovery_focus_pending) {
            self.recoverable_focus().map(Navigation::Focus)
        } else { None }
    }
    fn explicit_reconnect(&mut self, activated: bool) -> Option<Navigation> {
        if !activated || self.recoverable_focus().is_none() { return None; }
        self.reconnect_sent = true;
        self.recovery_focus_pending = false;
        // Panel drops this host and its old native approval state, re-probes
        // the current session, and returns to the plugin list. No replay.
        Some(Navigation::Reconnect)
    }
    fn fail(&mut self, fault: Fault) {
        if self.failure.is_none() {
            self.failure = Some(fault);
            self.recovery_focus_pending = self.recoverable_focus().is_some();
            self.ctx.request_repaint();
        }
        self.teardown();
    }
    fn check_startup_timeout(&mut self, now: Instant) -> bool {
        if self.failure.is_some() || self.image.is_some() || !self.reviews.is_empty() {
            return false;
        }
        if now.saturating_duration_since(self.started_at) >= self.startup_timeout {
            if !self.fixture {
                let _ = super::management::record_runtime_rpc_timeout(&self.plugin_name);
            }
            self.fail(Fault::Loader(super::loader::Failure::Timeout));
            return true;
        }
        false
    }
    fn respond_to_review(&mut self, id: u64, decision: ReviewDecision, now: Instant) {
        self.gesture = None;
        self.gesture_origin = None;
        let Some(review) = self.reviews.front().filter(|review| review.id == id) else {
            return;
        };
        let fresh = now < review.until;
        if !fresh && !matches!(decision, ReviewDecision::Deny)
            && !matches!(review.kind, ReviewKind::LocalBridge { .. })
        {
            // Expiry is not an explicit refusal. The runtime retires its own
            // request; keep focused_review until update to block same-batch input.
            let _ = self.reviews.pop_front();
            return;
        }
        // The local bridge keeps its separate expiry/decision behavior. An
        // ineligible live choice still fails closed, never as a one-shot approval.
        let action = match decision {
            ReviewDecision::Allow => Action::Decide(id, fresh),
            ReviewDecision::Remember if fresh && review.persistent => Action::Remember(id),
            ReviewDecision::TrustSession if fresh && self.offers_session(review) => Action::TrustSession(id),
            _ => Action::Decide(id, false),
        };
        let sweep = matches!(action, Action::TrustSession(_)) && self.armada_tab_review(review);
        let _ = self.reviews.pop_front();
        if sweep {
            // The runtime checks each pending call independently, then expires
            // only the matching sheets. An unacknowledged sheet is shown again.
            let ids: Vec<_> = self.reviews.iter()
                .filter(|r| self.armada_tab_review(r))
                .map(|r| r.id)
                .collect();
            self.session_sweep = (!ids.is_empty()).then(|| (now + Duration::from_millis(800), ids));
        }
        self.send(action);
    }
    fn armada_tab_review(&self, r: &Review) -> bool {
        r.kind == ReviewKind::SessionEligible && r.args == "[]"
            && super::grants::armada_tab_read(&self.plugin_name, self.plugin_version.as_deref(), &r.method)
    }

    fn offers_session(&self, r: &Review) -> bool {
        !self.read_only && !super::context::is_strictly_read_only_plugin(&self.plugin_name)
            && r.kind == ReviewKind::SessionEligible
            && (!matches!(self.plugin_name.as_str(), "Armada Control" | "Armada Store") || self.armada_tab_review(r))
    }

    fn session_sweep_wait(&self, now: Instant) -> Option<Duration> {
        let (until, ids) = self.session_sweep.as_ref()?;
        let front = self.reviews.front()?;
        if !ids.contains(&front.id) { return None; }
        until.checked_duration_since(now).filter(|d| !d.is_zero())
    }

    pub(super) fn editing(&self) -> bool {
        self.editor.is_open()
    }

    // ACK-shaped packets are never a new keyboard request, even when malformed.
    fn keyboard_dom_ack(v: &Value) -> bool {
        v.get("domAckAttempt").is_some() || v.get("domAccepted").is_some()
    }

    // Same admission for preflight input ownership and real keyboard opens.
    // A terminating batch is retired wholesale by update(), and an Ask owns
    // the native review instead of a draft that would immediately be revoked.
    fn keyboard_open_allowed(&self, now: Instant) -> bool {
        !self.is_terminated() && !self.read_only && !self.paused && !self.hide_pending
            && !self.resume_presentation_fenced()
            && !self.events.is_closed()
            && self.reviews.is_empty() && self.focused_review.is_none()
            && self.loopback_view.is_none()
            && self.gesture.is_some_and(|t| now.saturating_duration_since(t) <= KEYBOARD_GESTURE_WINDOW)
            && !self.pending_notices.iter().any(|notice|
                matches!(notice, Notice::Ask(_) | Notice::Back | Notice::Failure(_)))
    }

    pub(super) fn has_pending_keyboard_notice(&mut self) -> bool {
        if self.is_terminated() || self.snapshot_events() || !self.keyboard_open_allowed(Instant::now()) {
            return false;
        }
        self.pending_notices
            .iter()
            .any(|n| matches!(n, Notice::Keyboard(v) if v["cancel"] != true && !Self::keyboard_dom_ack(v)))
    }

    pub(super) fn take_web_close_reason(&mut self) -> Option<CloseReason> {
        self.last_web_close.take()
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn keyboard(&mut self, ui: &Ui, screen: Rect, s: f32, t: &Theme, now: f64, physical: bool) {
        let was_open = self.editing();
        if let Some(result) = self.editor.web_frame(ui, screen, s, t, now, &mut self.keys, physical) {
            if was_open && !self.editing() {
                self.last_web_close = Some(if result.get("value").is_some() {
                    CloseReason::Commit
                } else {
                    CloseReason::Cancelled
                });
            }
            self.page("input", result);
        } else if was_open && !self.editing() {
            self.last_web_close = Some(CloseReason::Cancelled);
        }
        self.keys.clear();
    }
    /// The native collection entry sits alongside, not above, host input owners.
    pub(super) fn allows_collection_entry(&self) -> bool {
        self.image.is_some()
            && self.failure.is_none()
            && !self.paused
            && !self.resume_presentation_fenced()
            && (!self.events.is_closed() || !self.pending_notices.is_empty())
            && !self.preempts_collection_input()
    }

    /// Native buttons beside a verified, live Wine Cellar view. A bridge
    /// grant by itself never applies a Wine version or authorizes page writes.
    pub(super) fn allows_wine_version_entry(&self) -> bool {
        self.allows_collection_entry() && !self.fixture && !self.read_only
            && matches!(self.bridge, Some(BridgeStatus::AuthorizedOnce | BridgeStatus::AuthorizedSaved))
    }

    pub(super) fn preempts_collection_input(&self) -> bool {
        !self.events.is_empty()
            || !self.pending_notices.is_empty()
            || self.editing()
            || !self.reviews.is_empty()
            || self.focused_review.is_some()
            || self.loopback_view.is_some()
            || self.loopback_return_fenced()
    }

    pub(super) fn input(&mut self, p: Press) -> bool {
        if p != Press::B {
            self.back_pressure_until = None;
        }
        if p == Press::QuickAccess || self.failure.is_some() {
            return false;
        }
        if let Some(view) = self.loopback_view.as_mut() {
            return match view.input(p) {
                LoopbackInputResult::Consumed => true,
                LoopbackInputResult::Close => {
                    self.close_loopback_webview();
                    true
                }
                LoopbackInputResult::PassThrough => false,
            };
        }
        if self.loopback_return_fenced() {
            // The returning loopback owns this batch, including its Back.
            return key(p).is_some() || matches!(p, Press::Scroll(_));
        }
        if self.paused {
            // A blocked hide/show must not trap the user in the old view.
            return p != Press::B && (key(p).is_some() || matches!(p, Press::Scroll(_)));
        }
        // A new consent sheet or changed field can be in the inbox between
        // controller polling and this frame. Keep active WebInput presses
        // flowing unless a review sheet is pending/active.
        let events_non_empty = !self.events.is_empty() || !self.pending_notices.is_empty();
        let has_pending_review = !self.reviews.is_empty()
            || self.focused_review.is_some()
            || self.pending_notices.iter().any(|n| matches!(n, Notice::Ask(_)));
        match web_input_guard::route_press_with_pending_events(
            events_non_empty,
            self.editing(),
            has_pending_review,
        ) {
            HostEventQueueAction::QueueForWebInput => {
                if self.keys.len() < 32 {
                    self.keys.push(p);
                }
                return true;
            }
            HostEventQueueAction::DeferForNotice if events_non_empty || self.editing() => {
                return true;
            }
            HostEventQueueAction::DeferForNotice | HostEventQueueAction::Continue => {}
        }
        // A second press from the same input batch must not be able to click
        // an approval left selected on the previous sheet.
        if self.session_sweep_wait(Instant::now()).is_some()
            || self.focused_review != self.reviews.front().map(|r| r.id)
        {
            return true;
        }
        if let Some(id) = self.reviews.front().map(|r| r.id) {
            if p == Press::B {
                self.respond_to_review(id, ReviewDecision::Deny, Instant::now());
                return true;
            }
            return false;
        }
        if self.resume_presentation_fenced() {
            // No plugin Back on an old surface. Let native Back/QAM escape
            // and discard the remaining page edges instead of replaying them.
            return p != Press::B && (key(p).is_some() || matches!(p, Press::Scroll(_)));
        }
        if self.image.is_none() {
            return p != Press::B;
        }
        if let Press::Scroll(delta) = p {
            // Unlike a page key, a page wheel does not retire a held press.
            // Don't send it if the cancel could not reach the renderer queue.
            if let Some(contact) = self.pointer {
                if !self.send_touch_cancel(contact) {
                    return true;
                }
                let _ = self.retire_touch();
            }
            if self.wheel(80 * i32::from(delta)) {
                let _ = self.retire_touch();
            }
            return true;
        }
        let Some(k) = key(p) else { return false };
        // Full keeps this physical Back at its owning layer and exposes
        // explicit recovery. Closed still tears down into the existing native
        // renderer recovery; neither result emits a second Back.
        if !self.accept_page_key(p, k) {
            return true;
        }
        // The page takes pad ownership and rechecks focus scope around its
        // synchronous cancellation. Leave that atomic; retire only the
        // native capture so the old up cannot arm a new keyboard gesture.
        let _ = self.retire_touch();
        if !self.read_only
            && matches!(
                p,
                Press::A
                    | Press::X
                    | Press::Y
                    | Press::Start
                    | Press::Select
                    | Press::Move(_)
            )
        {
            self.gesture = Some(Instant::now());
            self.gesture_origin = Some(GestureOrigin::PadOrKey);
        }
        true
    }
    fn wheel(&mut self, delta: i32) -> bool {
        self.page_best_effort(
            "pointer",
            json!({"kind":"wheel","x":self.size[0]/2,"y":self.size[1]/2,"delta":delta.clamp(-400,400)}),
        )
    }
    #[cfg(target_arch = "aarch64")]
    pub(super) fn preview(&mut self) -> bool {
        if !self.fixture || self.image.is_none() || self.failure.is_some() || self.probe_changed.is_some() {
            return false;
        }
        self.probe_changed = Some(false);
        self.input(Press::A)
    }
    #[cfg(target_arch = "aarch64")]
    pub(super) fn label(&self) -> &'static str {
        if self.failure.is_some() {
            "plugin-error"
        } else if self.image.is_none() {
            "plugin-pending"
        } else if self.probe_changed == Some(true) {
            "plugin-changed"
        } else {
            "plugin"
        }
    }
    fn keyboard_request(&mut self, v: Value) {
        // The runtime has already authenticated this Host/document. Never take
        // a new gesture, open an editor, or send a scalar fallback for an ACK.
        if Self::keyboard_dom_ack(&v) {
            if !self.read_only && !self.paused && self.failure.is_none()
                && self.reviews.is_empty() && self.focused_review.is_none()
                && self.loopback_view.is_none()
            {
                let was_open = self.editing();
                // WebInput owns the exact current id/attempt/deadline. A false,
                // stale, malformed or unsolicited receipt cannot close it.
                let _ = self.editor.message(&v);
                if was_open && !self.editing() {
                    self.last_web_close = Some(CloseReason::Commit);
                    self.keys.clear();
                }
            }
            return;
        }
        let now = Instant::now();
        if v["cancel"] == true || self.keyboard_open_allowed(now) {
            if v["cancel"] != true {
                self.gesture = None;
                self.gesture_origin = None;
            }
            let was_open = self.editing();
            if let Some(result) = self.editor.message(&v) {
                self.page("input", result);
            }
            if was_open && !self.editing() && v["cancel"] == true {
                self.last_web_close = Some(CloseReason::Revoked);
            }
            if was_open != self.editing() || (self.editing() && v["cancel"] != true) {
                self.keys.clear();
            }
        } else if let Some(id) = v["id"].as_u64() {
            if self.gesture.is_some_and(|t| now.saturating_duration_since(t) > KEYBOARD_GESTURE_WINDOW) {
                self.gesture = None;
            }
            if self.gesture.is_none() {
                self.gesture_origin = None;
            }
            self.page("input", json!({"id":id,"cancel":true}));
        }
    }
    fn snapshot_events(&mut self) -> bool {
        let before = self.pending_notices.len();
        for _ in 0..self.events.len() {
            let Ok(notice) = self.events.try_recv() else { break; };
            self.pending_notices.push_back(notice);
        }
        let disconnected = self.events.is_closed();
        if disconnected {
            // The sender may have posted Back/Failure and dropped between
            // the initial length read and the closed check. Preserve that
            // last terminal reason; the closed queue cannot grow anew.
            for _ in 0..self.events.len() {
                let Ok(notice) = self.events.try_recv() else { break; };
                self.pending_notices.push_back(notice);
            }
        }
        if self.pending_notices.len() > before {
            self.ctx.request_repaint();
        }
        disconnected
    }

    fn has_terminal_or_closed_notice(&mut self) -> bool {
        if self.is_terminated() {
            return true;
        }
        let disconnected = self.snapshot_events();
        disconnected
            || self
                .pending_notices
                .iter()
                .any(|notice| matches!(notice, Notice::Back | Notice::Failure(_)))
    }

    fn take_queued_terminal(&mut self) -> Option<Option<Navigation>> {
        // Snapshot only the already waiting bounded batch. An Ask or
        // keyboard request preceding a terminal notice in that same batch
        // belongs to a view that has already ended. In particular, do not
        // enqueue its pointer-cancel or editor response just to tear down
        // the renderer immediately afterwards. Preserve the first terminal
        // in its original order; live nonterminal notices keep their order.
        let disconnected = self.snapshot_events();
        if let Some(index) = self
            .pending_notices
            .iter()
            .position(|notice| matches!(notice, Notice::Back | Notice::Failure(_)))
        {
            return match self.pending_notices.remove(index) {
                Some(Notice::Back) => {
                    self.teardown();
                    Some(Some(Navigation::Back))
                }
                Some(Notice::Failure(f)) => {
                    self.fail(f);
                    Some(self.take_recovery_focus())
                }
                _ => None,
            };
        }
        // A disconnected renderer cannot receive any queued review, keyboard
        // reply, or native UI action, even if its last nonterminal notices remain.
        if disconnected {
            self.fail(Fault::Renderer);
            return Some(self.take_recovery_focus());
        }
        None
    }

    pub(super) fn take_terminal_navigation(&mut self, plugin: &Plugin) -> Option<Option<Navigation>> {
        if !self.plugin_name.is_empty()
            && (plugin.name != self.plugin_name || plugin.version != self.plugin_version)
        {
            self.teardown();
            return Some(Some(Navigation::Back));
        }
        if self.failure.is_some() {
            return Some(self.take_recovery_focus());
        }
        if self.actions.is_none() {
            self.teardown();
            return Some(None);
        }
        self.take_queued_terminal()
    }

    fn update(&mut self, ctx: &egui::Context) -> Option<Navigation> {
        if self.failure.is_some() {
            return self.take_recovery_focus();
        }
        if self.actions.is_none() {
            self.teardown();
            return None;
        }
        if let Some(nav) = self.take_queued_terminal() {
            return nav;
        }
        while let Some(event) = self.pending_notices.pop_front() {
            if matches!(&event, Notice::Back | Notice::Failure(_) | Notice::Ask(_) | Notice::Keyboard(_)) {
                self.back_pressure_until = None;
            }
            match event {
                Notice::Back => {
                    self.teardown();
                    return Some(Navigation::Back);
                }
                Notice::Failure(f) => {
                    self.fail(f);
                    return self.take_recovery_focus();
                }
                Notice::Ask(r) => {
                    self.steam_fallback = None;
                    // A native sheet takes the page's pointer immediately,
                    // even if it expires before the next canvas paint.
                    self.cancel_touch();
                    self.reviews.push_back(r);
                    if let Some(cancel) = self.editor.revoke_web_frame(ctx) {
                        // The permission sheet owns the frame now. Queued
                        // controller input and IME edges belong to the old field,
                        // not the sheet or a future WebKit keyboard request.
                        self.keys.clear();
                        self.gesture = None;
                        self.gesture_origin = None;
                        self.last_web_close = Some(CloseReason::Revoked);
                        let _ = self.page_best_effort("input", cancel);
                    }
                }
                Notice::Expired(id) => self.reviews.retain(|r| r.id != id),
                // Show the existing separate-connection boundary without suggesting
                // that the backend's identity failed verification or that access was granted.
                Notice::DeclaredBridgeOff => self.socket_warning = true,
                Notice::Warning(socket) => {
                    self.socket_warning |= socket;
                    self.warning = true;
                }
                Notice::SaveFailed(id) => self.save_failed = Some(id),
                Notice::Bridge(status) => {
                    if matches!(status, BridgeStatus::AuthorizedOnce | BridgeStatus::AuthorizedSaved) {
                        self.socket_warning = false;
                    }
                    self.bridge = Some(status);
                }
                Notice::Keyboard(v) => self.keyboard_request(v),
                Notice::AlwaysRender(flag) => self.always_render = flag,
            }
        }
        if self.events.is_closed() && self.events.is_empty() && self.pending_notices.is_empty() {
            self.fail(Fault::Renderer);
            return self.take_recovery_focus();
        }
        // Notices racing this snapshot belong to the next update. Ask the
        // host to repaint even if their producer has not yet done so.
        if !self.events.is_empty(){ctx.request_repaint();}
        let next = match self.frames.try_lock() {
            Ok(mut frame) => frame.take(),
            Err(std::sync::TryLockError::WouldBlock) => {
                ctx.request_repaint();
                None
            }
            Err(std::sync::TryLockError::Poisoned(_)) => None,
        };
        if let Some(frame) = next
            && !self.paused && !self.hide_pending && frame.visibility_epoch == self.visibility_epoch
        {
            self.image_epoch = Some(frame.visibility_epoch);
            if let Some(tex) = &mut self.image {
                tex.set(frame.image, TextureOptions::LINEAR)
            } else {
                self.image = Some(ctx.load_texture("decky-panel", frame.image, TextureOptions::LINEAR))
            }
            self.steam_fallback = None;
            if self.probe_changed == Some(false) {
                self.probe_changed = Some(true);
            }
        }
        if self.check_startup_timeout(Instant::now()) {
            return self.take_recovery_focus();
        }
        if self.session_sweep.as_ref().is_some_and(|(until, ids)|
            *until <= Instant::now() || !self.reviews.iter().any(|r| ids.contains(&r.id))) {
            self.session_sweep = None;
        }
        let current = self.reviews.front().map(|r| r.id);
        // A failure belongs to the request that produced it. Once a different
        // request is at the front, clear the old note instead of attaching it
        // to the new request.
        if let Some(failed) = self.save_failed
            && current.is_some_and(|id| id != failed)
        {
            self.save_failed = None;
        }
        if self.focused_review != current {
            self.focused_review = current;
            self.cancel_touch();
            self.gesture = None;
            self.gesture_origin = None;
            return Some(Navigation::Focus(if self.reviews.is_empty() {
                "decky-back"
            } else {
                "decky-deny"
            }));
        }
        None
    }

    fn retire_touch(&mut self) -> Option<touch::Contact> {
        self.wheel = None;
        let contact = self.pointer.take();
        if contact.is_some() || self.gesture_origin == Some(GestureOrigin::Touch) {
            self.gesture = None;
            self.gesture_origin = None;
        }
        contact
    }

    fn send_touch_cancel(&mut self, contact: touch::Contact) -> bool {
        let [x, y] = contact.last;
        self.page_best_effort("pointer", json!({"kind":"cancel","x":x,"y":y}))
    }

    pub(super) fn cancel_touch(&mut self) {
        if let Some(contact) = self.retire_touch() {
            self.send_touch_cancel(contact);
        }
    }

    fn point(&mut self, rows: &DrawerRows<'_>, rect: Rect, cover: Option<Rect>) {
        if !rows.active || self.paused || self.resume_presentation_fenced() || self.editing() {
            self.cancel_touch();
            return;
        }
        if rows.ui.ctx().current_pass_index() != 0 {
            return;
        }
        let mut next = self.pointer;
        let mut wheel = self.wheel.take();
        let surface = touch::Surface {
            rect,
            clip: rows.clip.intersect(rows.ui.painter().clip_rect()),
            cover,
            size: self.size,
            scale: rows.s,
        };
        let frame = rows.ui.ctx().cumulative_frame_nr();
        let options = rows.ui.ctx().options(|o| o.input_options);
        let batch = rows.ui.input(|input| touch::collect(&mut next, &mut wheel, frame, input, options, surface));
        // Never enqueue only the beginning of a batch. Keep one slot for
        // cancelling a captured contact if the renderer is falling behind.
        let reserve = usize::from(next.is_some());
        let capacity = self.actions.as_ref().map_or(0, mpsc::Sender::capacity);
        if batch.events.len() + reserve > capacity {
            self.cancel_touch();
            return;
        }
        self.pointer = next;
        if let Some(tap) = batch.tap {
            if tap && !self.read_only {
                self.gesture = Some(Instant::now());
                self.gesture_origin = Some(GestureOrigin::Touch);
            } else {
                self.gesture = None;
                self.gesture_origin = None;
            }
        }
        for (kind, [x, y]) in batch.events {
            self.page_best_effort("pointer", json!({"kind":kind,"x":x,"y":y}));
        }
        match batch.wheel {
            Some(([x, y], delta)) => {
                // Do not carry the remainder of a delta the page did not accept.
                if self.actions.as_ref().map_or(0, mpsc::Sender::capacity) > reserve
                    && self.page_best_effort("pointer", json!({"kind":"wheel","x":x,"y":y,"delta":delta}))
                {
                    self.wheel = wheel;
                }
            }
            None if self.actions.is_some() => {
                // A raw trackpad Start can establish the scroll without moving.
                self.wheel = wheel;
            }
            None => {}
        }
    }

    fn review(&mut self, rows: &mut DrawerRows<'_>, plugin: &Plugin) -> Option<Navigation> {
        self.review_sheet(
            rows,
            &plugin.name,
            plugin.version.as_deref().unwrap_or(""),
            plugin.root,
        )
    }

    // The sheet is the only trusted place where a permanent permission can be
    // created. It shows the full method and arguments, keeps Deny as the
    // default focus, and never activates on a held/repeated Enter or Space.
    fn review_sheet(&mut self, rows: &mut DrawerRows<'_>, name: &str, version: &str, root: bool) -> Option<Navigation> {
        let heading = match self.reviews.front()?.kind {
            ReviewKind::LocalBridge { .. } => t!("Local read-only connection"),
            ReviewKind::ReportPreview { .. } => t!("Diagnostic report preview"),
            ReviewKind::Request | ReviewKind::SessionEligible => t!("Plugin request"),
        };
        super::with_review_heading(rows, heading, |rows| self.review_body(rows, name, version, root))
    }

    fn review_body(&mut self, rows: &mut DrawerRows<'_>, name: &str, version: &str, root: bool) -> Option<Navigation> {
        let (id, until, persistent, kind, text, offers_session) = {
            let review = self.reviews.front()?;
            let text = if matches!(review.kind, ReviewKind::Request | ReviewKind::SessionEligible | ReviewKind::ReportPreview { .. }) {
                format!("{}\n{}", review.method, review.display_args())
            } else {
                String::new()
            };
            (review.id, review.until, review.persistent, review.kind, text, self.offers_session(review))
        };
        // Never let bidi/zero-width metadata spoof the trusted consent sheet,
        // even if a caller bypassed the inventory/identity label checks.
        let unknown = t!("Unknown");
        let name = if displayable(name) { name } else { unknown };
        let version = if displayable(version) { version } else { unknown };
        let local = matches!(kind, ReviewKind::LocalBridge { .. });
        let report_preview = matches!(kind, ReviewKind::ReportPreview { .. });
        rows.note(&t!("{name} · {version}", name = name, version = version));
        if self.save_failed == Some(id) {
            rows.note(t!("Could not save permanent permission. The request was not run."));
        }
        if root {
            rows.note(t!("This plugin requests root access."));
        }
        match kind {
            ReviewKind::LocalBridge { disclosure, .. } => {
                rows.note(tr(disclosure));
                rows.note(t!(
                    "This connection only reads local backend status. Installation, removal, cancellation, update checks, backend restarts, Steam restarts and external links remain disabled."
                ));
            }
            ReviewKind::ReportPreview { summary } => {
                rows.note(t!(
                    "Sensitive details (usernames, home paths, IPs, SteamIDs, and tokens) are redacted in this preview. Nothing is sent unless you explicitly confirm."
                ));
                rows.note(&summary.label());
                let msg = paint::wrapped(
                    rows.ui.painter(),
                    pos2(rows.span.min + rows.s * 4., rows.y),
                    &text,
                    w::font_medium(rows.s * 17.5),
                    rows.theme.text,
                    rows.span.span() - 8. * rows.s,
                    usize::MAX,
                );
                rows.y = msg.bottom() + 16. * rows.s;
            }
            ReviewKind::Request | ReviewKind::SessionEligible => {
                rows.note(t!("This method may change settings. Check the method and its arguments."));
                let msg = paint::wrapped(
                    rows.ui.painter(),
                    pos2(rows.span.min + rows.s * 4., rows.y),
                    &text,
                    w::font_medium(rows.s * 17.5),
                    rows.theme.text,
                    rows.span.span() - 8. * rows.s,
                    usize::MAX,
                );
                rows.y = msg.bottom() + 16. * rows.s;
            }
        }
        let repeated = rows.ui.input(|i| {
            i.events.iter().any(|e| {
                matches!(
                    e,
                    egui::Event::Key {
                        key: egui::Key::Enter | egui::Key::Space,
                        pressed: true,
                        repeat: true,
                        ..
                    }
                )
            })
        });
        let can_approve = Instant::now() < until && self.failure.is_none();
        let ready = can_approve && self.focused_review == Some(id);
        let can_activate = rows.active && !repeated;
        let declined = rows.button(
            qa_id("decky-deny"),
            icons::BACK,
            if report_preview { t!("Cancel") } else { t!("Deny") },
            "",
            false,
        );
        let allow = ready
            && rows.button(
                qa_id("decky-allow").with(id),
                icons::CHECK,
                if local {
                    t!("Allow this view")
                } else if report_preview {
                    t!("Send redacted report")
                } else {
                    t!("Allow once")
                },
                if persistent && local {
                    t!("This view")
                } else if persistent {
                    t!("One time")
                } else {
                    ""
                },
                !persistent,
            )
            && can_activate;
        let trust_session = if offers_session && !super::context::is_strictly_read_only_plugin(name) && ready {
            rows.note(t!("Only reviewed plugin actions are trusted until this view closes."));
            rows.button(
                qa_id("decky-trust-session").with(id),
                icons::CHECK,
                t!("Trust plugin for session"),
                t!("This view"),
                false,
            ) && can_activate
        } else {
            false
        };
        let remember = if persistent && !report_preview && ready {
            rows.note(if local {
                t!("Always allow remembers this local read-only connection for this account, plugin version and verified content.")
            } else if root {
                t!("Always allow saves permanent root permission for this plugin version, method, and exact arguments.")
            } else {
                t!("Always allow saves permanent permission for this plugin version, method, and exact arguments.")
            });
            let value = if root { t!("Root") } else { t!("Permanent") };
            let hit = rows.button(
                qa_id("decky-remember").with(id),
                icons::CHECK,
                t!("Always allow"),
                value,
                true,
            ) && can_activate;
            rows.note(t!("You can revoke saved permissions anytime in Manage plugins."));
            super::super::steam_footer_extent(rows, qa_id("decky-remember").with(id));
            hit
        } else {
            false
        };
        if declined || allow || trust_session || remember {
            let decision = if declined {
                ReviewDecision::Deny
            } else if allow {
                ReviewDecision::Allow
            } else if trust_session {
                ReviewDecision::TrustSession
            } else {
                ReviewDecision::Remember
            };
            self.respond_to_review(id, decision, Instant::now());
            rows.ui.ctx().request_repaint();
            return None;
        }
        rows.ui.ctx().request_repaint_after(
            until
                .saturating_duration_since(Instant::now())
                .max(Duration::from_millis(50)),
        );
        None
    }

    fn launch_options_view_live(&self) -> bool {
        !self.fixture && !self.read_only && !self.paused && self.failure.is_none()
            && !self.resume_presentation_fenced()
            && self.actions.is_some() && !self.events.is_closed() && self.loopback_view.is_none()
            && crate::bigpicture::handoff::focused(&self.ctx)
            && super::loader::standard::HostSafetyPolicy::local_surface()
            && !self.ctx.data(|d| d.get_temp::<bool>(egui::Id::unique(super::native_modal::LIVE_LOCK_CTX_KEY)))
                .unwrap_or(false)
    }

    fn drain_launch_options(&mut self, f: &mut Frame<'_>) {
        // Observe already queued native retirement notices before any save.
        // Leave ordinary notices on their existing path on request-free frames.
        if self.launch_options.prepared.is_some() || !self.launch_options.rx.is_empty() {
            while let Ok(notice) = self.events.try_recv() { self.pending_notices.push_back(notice); }
        }
        let retiring = self.pending_notices.iter().any(|n| matches!(n, Notice::Back | Notice::Failure(_)));
        let frame = self.ctx.cumulative_frame_nr();
        let pass = self.ctx.cumulative_pass_nr();
        let owner = LaunchOptionsOwner::live(f);
        let active = !retiring && self.launch_options_view_live()
            && owner.is_some() && owner == self.launch_options.owner
            && self.launch_options.active_pass == Some(pass);
        let scope = active.then(|| self.launch_options.current(owner, pass, frame)).flatten();
        let Some(scope) = scope else {
            self.launch_options.retire();
            // A genuinely active first presentation is not a write authority
            // until show_prepared attests it. Preserve that same-pass evidence
            // only; no queued request or previous visit is restored.
            if active { self.launch_options.active_pass = Some(pass); }
            return;
        };
        if self.ctx.current_pass_index() != 0 || self.ctx.will_discard() {
            self.ctx.request_repaint();
            return;
        }

        if let Some(prepared) = self.launch_options.prepared.take() {
            if prepared.frame == frame {
                self.launch_options.prepared = Some(prepared);
                self.ctx.request_repaint();
                return;
            }
            let PreparedLaunchOptions { request, expected, .. } = prepared;
            // Revalidate the actual target immediately prior to entering the
            // provider's compare-and-save transaction. No fallback setter.
            let receipt = if request.pending(scope, Instant::now()) && LaunchOptionsOwner::live(f) == Some(scope.owner) {
                crate::bigpicture::screens::with_library(f.app, &mut Vec::new(), |lib, _| {
                    request.commit_with(scope, Instant::now(), lib.visible_to_plugins(request.appid), || {
                        // The provider owns the atomic private disk transaction
                        // and its readback. Never emulate it with a local setter.
                        lib.try_save_launch_options(scope.owner.owner, request.appid, &expected, &request.options)
                            .map_err(|_| t!("Aurora service unavailable"))?;
                        let observed = lib.launch_options_snapshot(scope.owner.owner, request.appid)
                            .ok_or(t!("Aurora service unavailable"))?;
                        if observed.text != request.options {
                            return Err(t!("Aurora service unavailable"));
                        }
                        Ok(())
                    })
                }).unwrap_or(Err(t!("Aurora service unavailable")))
            } else { Err(t!("Permission denied")) };
            if receipt.is_ok() {
                // Refresh the same sanitized telemetry publication after a
                // real acknowledged save, instead of waiting its catalog TTL.
                self.catalog_key = None;
                self.last_telemetry_at = Instant::now().checked_sub(TELEMETRY_REFRESH_INTERVAL)
                    .unwrap_or(self.last_telemetry_at);
            }
            request.finish(receipt);
        }
        // At most one additional request prepared per frame. Its authoritative
        // owner-specific snapshot is frozen here, never recreated at commit.
        if let Ok(request) = self.launch_options.rx.try_recv() {
            if !request.pending(scope, Instant::now()) {
                request.finish(Err(t!("Permission denied")));
            } else {
                let expected = crate::bigpicture::screens::with_library(f.app, &mut Vec::new(), |lib, _| {
                    if !lib.visible_to_plugins(request.appid) { return None; }
                    lib.launch_options_snapshot(scope.owner.owner, request.appid)
                }).flatten();
                if let Some(expected) = expected {
                    self.launch_options.prepared = Some(PreparedLaunchOptions { request, expected, frame });
                } else {
                    request.finish(Err(t!("Aurora service unavailable")));
                }
            }
            self.ctx.request_repaint();
        }
    }

    pub(super) fn drain_queued_ui_actions(&mut self, sink: &mut impl UiActionSink) -> bool {
        let queued = self.ui_actions.len();
        if self.has_terminal_or_closed_notice() {
            self.discard_ui_actions();
            self.launch_options.retire();
            self.ctx.request_repaint();
            return false;
        }
        let lock_screen = self
            .ctx
            .data(|d| d.get_temp::<bool>(egui::Id::unique(super::native_modal::LIVE_LOCK_CTX_KEY)))
            .unwrap_or(false);
        if !lock_screen {
            for _ in 0..queued {
                if self.has_terminal_or_closed_notice() {
                    self.discard_ui_actions();
                    self.launch_options.retire();
                    self.ctx.request_repaint();
                    return false;
                }
                let Ok(action) = self.ui_actions.try_recv() else {
                    break;
                };
                match action {
                    HostUiAction::RunGame { appid } => sink.run_game(appid),
                    HostUiAction::NavigateApp { appid } => {
                        self.launch_options.retire();
                        sink.push_action(extensions::Action::Navigate {
                            page: "library".into(),
                            arg: Some(appid.to_string()),
                        });
                    }
                    HostUiAction::NavigateExternalUrl { url } => {
                        match plan_external_navigation(&url) {
                            ExternalNavigationPlan::LoopbackWebUi(target) if !self.read_only && !self.fixture => {
                                let (rt, scale) = sink.loopback_env();
                                self.open_loopback_webview(rt, target, scale);
                            }
                            ExternalNavigationPlan::LoopbackWebUi(_) | ExternalNavigationPlan::Rejected => {
                                sink.push_action(extensions::Action::Toast(
                                    t!("This web link is invalid or not allowed.").into(),
                                ));
                            }
                            ExternalNavigationPlan::NativeRoute { page, arg } => {
                                self.launch_options.retire();
                                sink.push_action(extensions::Action::Navigate { page, arg });
                            }
                            ExternalNavigationPlan::ExternalBrowser(target) => {
                                self.launch_options.retire();
                                if !sink.open_external_browser(&target) {
                                    sink.push_action(extensions::Action::Toast(
                                        t!("Not available in Aurora").into(),
                                    ));
                                }
                            }
                        }
                    }
                }
            }
            if !self.ui_actions.is_empty() {
                self.ctx.request_repaint();
            }
        }
        if self.has_terminal_or_closed_notice() {
            self.discard_ui_actions();
            self.launch_options.retire();
            self.ctx.request_repaint();
            return false;
        }
        true
    }

    pub(super) fn drain_ui_actions(&mut self, f: &mut Frame<'_>, live: super::LiveState) {
        if !self.drain_queued_ui_actions(f) {
            return;
        }
        self.drain_launch_options(f);
        let steam_skin = crate::bigpicture::steam_skin_switch::is_steam_skin_ctx(&self.ctx);
        let toast_key = egui::Id::unique(STEAM_LAST_TOAST_CTX_KEY);
        if steam_skin {
            let notice = self.steam_non_blocking_notice();
            let prev = self
                .ctx
                .data(|d| d.get_temp::<Option<&'static str>>(toast_key))
                .flatten();
            if notice != prev {
                self.ctx.data_mut(|d| d.insert_temp(toast_key, notice));
                if let Some(msg) = notice {
                    f.actions.push(extensions::Action::Toast(msg.into()));
                }
            }
        } else {
            self.ctx.data_mut(|d| d.remove_temp::<Option<&'static str>>(toast_key));
        }
        self.sync_live_telemetry(f, live);
    }

    fn steam_non_blocking_notice(&self) -> Option<&'static str> {
        if self.save_failed.is_some() {
            return Some(t!("Could not save permanent permission. The request was not run."));
        }
        if let Some(status) = self.bridge
            && !matches!(status, BridgeStatus::AuthorizedOnce | BridgeStatus::AuthorizedSaved)
        {
            return Some(bridge_text(status));
        }
        if self.socket_warning {
            return Some(t!("This plugin needs a separate connection. Its backend is unavailable."));
        }
        if self.warning {
            return Some(t!("Some plugin features are unavailable."));
        }
        None
    }

    fn ensure_steam_fallback_texture(&mut self, ctx: &egui::Context) -> Option<egui::TextureId> {
        let step = ((self.started_at.elapsed().as_millis() / LOADING_STEP_INTERVAL.as_millis()) % 8) as u8;
        let size = [self.size[0].max(1) as usize, self.size[1].max(1) as usize];
        let key = (step, size);
        // A Host may be painted through another Context (e.g. detached
        // viewport/fixture). Never reuse a TextureId across texture managers.
        if self.steam_fallback.as_ref().is_some_and(|cached|
            !Arc::ptr_eq(&cached.ctx.tex_manager(), &ctx.tex_manager()))
        {
            self.steam_fallback = None;
        }
        if let Some(cache) = self.steam_fallback.as_mut() {
            if cache.key != key {
                for _ in 0..((step + 8 - cache.key.0) % 8) {
                    cache.presentation.advance_loading();
                }
                // Keep ViewPresentation's existing pixel allocation across
                // steps; egui needs an owned snapshot for its queued upload.
                let image = cache.presentation.fallback_image_for_skin(size, true)?.clone();
                cache.texture.set(image, TextureOptions::LINEAR);
                cache.key = key;
            }
            return Some(cache.texture.id());
        }
        let mut presentation = super::renderer::presentation::ViewPresentation::new();
        for _ in 0..step {
            presentation.advance_loading();
        }
        let image = presentation.fallback_image_for_skin(size, true)?.clone();
        let texture = ctx.load_texture("decky-panel-fallback", image, TextureOptions::LINEAR);
        let id = texture.id();
        self.steam_fallback = Some(SteamFallbackTextureCache {
            key, ctx: ctx.clone(), presentation, texture,
        });
        Some(id)
    }

    fn begin_telemetry_poll(&mut self, now: Instant, frame: u64, changed: bool) -> bool {
        if self.fixture || self.paused || self.failure.is_some() || self.image.is_none()
            || self.actions.is_none() || self.events.is_closed()
            || self.telemetry_attempt_frame == Some(frame)
        {
            return false;
        }
        if let Some(retry) = self.telemetry_retry_at {
            if now < retry {
                return false;
            }
        } else if !changed && now.saturating_duration_since(self.last_telemetry_at) < TELEMETRY_REFRESH_INTERVAL {
            return false;
        }

        self.telemetry_attempt_frame = Some(frame);
        // The renderer consumes these notices in order in update(). Observe a
        // queued close/failure before retrying, without chasing new notices.
        for _ in 0..self.events.len() {
            let Ok(notice) = self.events.try_recv() else { break };
            self.pending_notices.push_back(notice);
        }
        if self.pending_notices.iter().any(|n| matches!(n, Notice::Back | Notice::Failure(_))) {
            return false;
        }

        self.last_telemetry_at = now;
        true
    }

    fn offer_telemetry_update(&mut self, now: Instant, diff: serde_json::Map<String, Value>) -> bool {
        if self.page_best_effort("update", Value::Object(diff)) {
            self.telemetry_retry_at = None;
            true
        } else {
            // Full is transient. Retain only the deadline, never a payload. A
            // retry samples the current game and all relevant live fields again.
            if self.actions.is_some() {
                self.telemetry_retry_at = Some(now + TELEMETRY_RETRY_INTERVAL);
                self.ctx.request_repaint_after(TELEMETRY_RETRY_INTERVAL);
            }
            false
        }
    }

    fn sync_telemetry_delta(
        &mut self,
        now: Instant,
        fields: impl IntoIterator<Item = (&'static str, Value)>,
    ) {
        let diff: serde_json::Map<_, _> = fields
            .into_iter()
            .filter(|(key, value)| self.last_telemetry.get(*key) != Some(value))
            .map(|(key, value)| (key.to_owned(), value))
            .collect();
        if diff.is_empty() {
            self.telemetry_retry_at = None;
        } else if self.offer_telemetry_update(now, diff.clone()) {
            for (key, value) in diff {
                self.last_telemetry[key] = value;
            }
        }
    }

    fn sync_telemetry_catalog(
        &mut self,
        now: Instant,
        current_playing: Option<u32>,
        key: TelemetryCatalogKey,
        next: Value,
    ) {
        if let Some(diff) = super::context::telemetry_diff(&self.last_telemetry, &next) {
            if !self.offer_telemetry_update(now, diff) {
                return;
            }
            self.last_telemetry = next;
        } else {
            // The recheck found nothing new to publish. Record its validity
            // without replacing the last published snapshot.
            self.telemetry_retry_at = None;
        }
        self.catalog_key = Some(key);
        self.last_catalog_at = now;
        self.last_playback_appid = current_playing;
    }

    fn sync_live_telemetry(&mut self, f: &mut Frame<'_>, live: super::LiveState) {
        let now = Instant::now();
        let audio = super::context::audio_state_snapshot(&f.app.prefs, live.muted);
        let perf = super::context::perf_level_snapshot(self.last_telemetry.get("perfState"), live.hud_level);
        let current_playing = f.app.state.playing.filter(|&id| id != 0);
        let changed = self.last_telemetry.get("audioState") != Some(&audio)
            || self.last_telemetry.get("perfState") != Some(&perf)
            || current_playing != self.last_playback_appid
            || self.catalog_key.is_some_and(|(_, rev, n, _)| {
                rev != f.app.state.playing_revision || n != f.app.local.installations.len()
            });
        if !self.begin_telemetry_poll(now, self.ctx.cumulative_frame_nr(), changed) {
            return;
        }
        let playback = super::context::live_playback(f);
        let key = telemetry_catalog_key(f, playback);
        if telemetry_catalog_due(self.catalog_key.as_ref(), &key, now.saturating_duration_since(self.last_catalog_at)) {
            let next = super::context::live_telemetry_snapshot(f, playback, live);
            self.sync_telemetry_catalog(now, current_playing, key, next);
        } else {
            // These are the same allowlisted projections used by the full
            // snapshot. Downloads and network remain live without visible_catalog.
            let (downloads, paused) = super::context::downloads_snapshot(&f.app.state);
            let battery = super::context::peek_cached_sysfs_telemetry()
                .map(|(battery, _)| ("batteryState", battery));
            self.sync_telemetry_delta(now, [
                ("downloads", downloads),
                ("downloadsPaused", Value::Bool(paused)),
                ("networkState", super::context::network_state_snapshot(&f.app.state.link)),
                ("audioState", audio),
                ("perfState", perf),
                ("settings", super::context::settings_snapshot(&f.app.prefs)),
            ].into_iter().chain(battery));
        }
    }

    pub(super) fn prepare_show(&mut self, ctx: &egui::Context, plugin: &Plugin) -> Option<Navigation> {
        if let Some(nav) = self.take_terminal_navigation(plugin) {
            return nav;
        }
        let lock_screen = ctx
            .data(|d| d.get_temp::<bool>(egui::Id::unique(super::native_modal::LIVE_LOCK_CTX_KEY)))
            .unwrap_or(false);
        if lock_screen {
            self.back_pressure_until = None;
            self.close_loopback_webview();
        }
        let nav = self.update(ctx);
        if let Some(view) = self.loopback_view.as_mut() {
            view.update(ctx);
        }
        nav
    }

    #[cfg(test)]
    fn show(&mut self, rows: &mut DrawerRows<'_>, plugin: &Plugin) -> Option<Navigation> {
        self.prepare_show(rows.ui.ctx(), plugin).or_else(|| self.show_prepared(rows, plugin))
    }

    pub(super) fn show_prepared(&mut self, rows: &mut DrawerRows<'_>, plugin: &Plugin) -> Option<Navigation> {
        // prepare_show may drain a keyboard notice after QAM sampled its body
        // input gate. The WebInput now owns this pass, including the native
        // sticky Back above the web canvas; point() only fences the canvas.
        // An active prelude is not an actual parent paint: a native modal, a
        // loading surface or a clipped host may still own the screen. Register
        // the parent geometry without replaying this frame's input.
        let returning = self.loopback_view.is_none() && self.loopback_return_fenced()
            && self.reviews.is_empty() && !self.editing();
        if !rows.active || (!returning && !self.editing()) {
            return self.paint_prepared_rows(rows, plugin, false);
        }

        self.cancel_touch();
        rows.focus.retire_drawer_pointer_for_repaint();
        rows.focus.take_press();
        rows.active = false;
        let nav = self.paint_prepared_rows(rows, plugin, returning);
        rows.active = true;
        nav
    }

    fn paint_prepared_rows(&mut self, rows: &mut DrawerRows<'_>, plugin: &Plugin, active_return: bool) -> Option<Navigation> {
        let steam_skin = crate::bigpicture::steam_skin_switch::is_steam_skin_ctx(rows.ui.ctx());
        if !steam_skin || !self.reviews.is_empty() || self.loopback_view.is_some()
            || self.failure.is_some() || self.image.is_some()
        {
            self.steam_fallback = None;
        }
        if rows.active && self.launch_options_view_live()
            && self.launch_options.active_pass == Some(self.ctx.cumulative_pass_nr())
        {
            self.launch_options.show(self.ctx.cumulative_frame_nr());
        } else {
            self.launch_options.retire();
        }
        if !self.reviews.is_empty() && !self.editing() {
            if let Some(wait) = self.session_sweep_wait(Instant::now()) {
                rows.ui.ctx().request_repaint_after(wait);
                return None;
            }
            return self.review(rows, plugin);
        }
        let now = Instant::now();
        let back_pressure = rows.active.then(|| self.back_pressure_notice(now)).flatten();
        if back_pressure.is_some() && let Some(until) = self.back_pressure_until {
            rows.ui.ctx().request_repaint_after(until.saturating_duration_since(now));
        }
        let view_read_only = self.view_read_only.load(Ordering::Relaxed);
        let name = if displayable(&plugin.name) { plugin.name.as_str() } else { t!("Unknown") };
        if steam_skin {
            let pill = super::view_access_badge(view_read_only);
            let spec = super::SteamDeckyHeaderSpec {
                back_id: Some(qa_id("decky-back")),
                title: name,
                pill,
                actions: &[],
            };
            return super::with_steam_decky_header(rows, "decky-plugin-body", spec, |body, header| {
                let panel_span = steam_plugin_panel_span(body);
                let view_top = if body.clip.is_positive() { body.clip.top() } else { body.y };
                let view_bottom = if body.clip.is_positive() {
                    body.clip.bottom().max(view_top)
                } else {
                    view_top
                };
                let full_rect = Rect::from_min_max(
                    pos2(panel_span.min, view_top),
                    pos2(panel_span.max, view_bottom),
                );
                // Always fill the entire full-width viewport beneath the sticky 48px
                // header with `#0e141b` (0px border, 0px radius) before mounting content.
                super::renderer::presentation::paint_panel_surface(
                    body.ui.painter(),
                    full_rect,
                    true,
                    body.active,
                );
                if self.loopback_view.is_some() {
                    if let Some(view) = self.loopback_view.as_mut()
                        && view.show(body.ui.ctx(), body.theme, body.s, body.active) == LoopbackAction::Close
                    {
                        self.close_loopback_webview();
                    }
                    return None;
                }
                if header.back_activated {
                    return Some(Navigation::Back);
                }
                if let Some(err) = self.failure {
                    body.note(host_error_text(err));
                    if let Some(target) = self.recoverable_focus() {
                        let activated = super::reconnect_button(body, qa_id(target));
                        return self.explicit_reconnect(activated);
                    }
                    return None;
                }
                if body.active && self.image.is_some() {
                    self.sync_language(i18n::language().steam_name());
                }
                let rect = super::renderer::presentation::fit_in_drawer(
                    full_rect, full_rect.top(), self.size.map(|n| n as usize), body.s,
                    super::renderer::presentation::DrawerEdges::Flush,
                );
                let overlay_notice = back_pressure.or_else(|| self.steam_non_blocking_notice());
                if let Some(image) = &self.image {
                    body.ui.painter().image(
                        image.id(),
                        rect,
                        Rect::from_min_max(pos2(0., 0.), pos2(1., 1.)),
                        Color32::WHITE,
                    );
                    body.y = rect.bottom();
                    let cover = overlay_notice
                        .and_then(|notice| paint_steam_overlay_notice(body.ui.painter(), full_rect, notice, body.s));
                    let visible = rect.intersect(body.clip).intersect(body.ui.painter().clip_rect());
                    self.finish_loopback_parent_paint(active_return, visible);
                    self.note_resume_paint(body.active && !cover.is_some_and(|r| r.contains_rect(visible)), visible);
                    self.point(body, rect, cover);
                } else {
                    let ctx = body.ui.ctx().clone();
                    if let Some(fallback) = self.ensure_steam_fallback_texture(&ctx) {
                        body.ui.painter().image(
                            fallback,
                            rect,
                            Rect::from_min_max(pos2(0., 0.), pos2(1., 1.)),
                            Color32::WHITE,
                        );
                    }
                    if let Some(notice) = overlay_notice {
                        let _ = paint_steam_overlay_notice(body.ui.painter(), full_rect, notice, body.s);
                    }
                    body.y = full_rect.bottom();
                    let remaining = self
                        .startup_timeout
                        .saturating_sub(self.started_at.elapsed())
                        .max(Duration::from_millis(50));
                    body.ui.ctx().request_repaint_after(LOADING_STEP_INTERVAL.min(remaining));
                }
                None
            });
        }
        let status = super::power_view_badge(self.read_only, view_read_only);
        let back_id = qa_id("decky-back");
        let back_clicked = rows.button(back_id, icons::BACK, name, status, false);
        if let Some(resp) = rows.ui.ctx().read_response(back_id) {
            let qa_rect = if rows.clip.is_positive() {
                resp.interact_rect.intersect(rows.clip)
            } else {
                resp.interact_rect
            };
            crate::bigpicture::qa_state::record_focus_label(back_id, qa_rect, name);
        }
        if self.loopback_view.is_some() {
            if let Some(view) = self.loopback_view.as_mut()
                && view.show(rows.ui.ctx(), rows.theme, rows.s, rows.active) == LoopbackAction::Close
            {
                self.close_loopback_webview();
            }
            return None;
        }
        if back_clicked {
            return Some(Navigation::Back);
        }
        if let Some(err) = self.failure {
            rows.note(host_error_text(err));
            if let Some(target) = self.recoverable_focus() {
                let activated = super::reconnect_button(rows, qa_id(target));
                return self.explicit_reconnect(activated);
            }
            return None;
        }
        if let Some(notice) = back_pressure {
            rows.note(notice);
        }
        if self.save_failed.is_some() {
            rows.note(t!("Could not save permanent permission. The request was not run."));
        }
        if let Some(status) = self.bridge {
            rows.note(bridge_text(status));
        }
        if self.socket_warning {
            rows.note(t!("This plugin needs a separate connection. Its backend is unavailable."));
        } else if self.warning {
            rows.note(t!("Some plugin features are unavailable."));
        }
        if rows.active && self.image.is_some() {
            self.sync_language(i18n::language().steam_name());
        }
        let Some(image) = &self.image else {
            rows.note(t!("Opening plugin…"));
            let remaining = self
                .startup_timeout
                .saturating_sub(self.started_at.elapsed())
                .max(Duration::from_millis(50));
            rows.ui.ctx().request_repaint_after(remaining);
            return None;
        };
        // Keep the page's document-space origin when scrolled. Its visible
        // clip rejects hidden rows without stretching them across the canvas.
        let bounds = Rect::from_min_max(
            pos2(rows.span.min, rows.clip.top().min(rows.y)), pos2(rows.span.max, rows.clip.bottom()),
        );
        let rect = super::renderer::presentation::fit_in_drawer(
            bounds, rows.y, self.size.map(|n| n as usize), rows.s,
            super::renderer::presentation::DrawerEdges::FocusInset,
        );
        rows.ui.painter().image(
            image.id(),
            rect,
            Rect::from_min_max(pos2(0., 0.), pos2(1., 1.)),
            Color32::WHITE,
        );
        rows.y = rows.y.max(rect.bottom());
        let visible = rect.intersect(rows.clip).intersect(rows.ui.painter().clip_rect());
        self.finish_loopback_parent_paint(active_return, visible);
        self.note_resume_paint(rows.active, visible);
        self.point(rows, rect, None);
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn w122_compat_rpc(
        appid: u32, name: &str, read_only: bool, isolated: bool,
        edit: impl FnOnce(u32, Option<String>) -> std::io::Result<()> + Send + 'static,
    ) -> Result<Value, &'static str> {
        let args = json!({"appid": appid, "tool_name": name});
        let Ok(super::super::services::HostServiceAction::SetCompatTool { appid, tool_name }) =
            super::super::services::parse_host_action("set_compat_tool", &args) else {
                panic!("invalid RPC fixture")
            };
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        rt.block_on(dispatch_compat_tool(appid, tool_name, read_only, isolated,
            || vec![("Fixture-Proton".into(), "Fixture".into())], edit))
    }

    #[test]
    fn w122_set_compat_tool_rpc_requires_checked_set_and_clear() {
        use std::io::{Error, ErrorKind};
        const APP: u32 = 4_000_000_123;
        let applied = Arc::new(Mutex::new(Some("prior-fixture".to_owned())));
        for (requested, expected) in [("fixture-proton", Some("Fixture-Proton")), ("", None)] {
            let state = Arc::clone(&applied);
            let result = w122_compat_rpc(APP, requested, false, false, move |id, value| {
                assert_eq!(id, APP);
                assert_eq!(value.as_deref(), expected);
                *state.lock().unwrap() = value;
                Ok(())
            }).unwrap();
            assert_eq!(result, json!({"ok": true, "appid": APP, "tool_name": expected.unwrap_or("")}));
            assert_eq!(applied.lock().unwrap().as_deref(), expected);
        }

        for (id, request, failure) in [
            (APP + 1, "Fixture-Proton", ErrorKind::PermissionDenied),
            (APP + 1, "", ErrorKind::PermissionDenied),
            (APP, "Fixture-Proton", ErrorKind::PermissionDenied),
            (APP, "", ErrorKind::PermissionDenied),
            (APP, "Fixture-Proton", ErrorKind::Other),
            (APP, "", ErrorKind::Other),
        ] {
            let fired = Arc::new(AtomicBool::new(false));
            let observed = fired.clone();
            let result = w122_compat_rpc(id, request, false, false, move |actual, val| {
                assert_eq!(actual, id);
                assert_eq!(val.as_deref(), (!request.is_empty()).then_some("Fixture-Proton"));
                observed.store(true, Ordering::Relaxed);
                Err(Error::from(failure))
            });
            assert!(fired.load(Ordering::Relaxed));
            assert_eq!(result, Err(if failure == ErrorKind::PermissionDenied {
                t!("Permission denied")
            } else { t!("Aurora service unavailable") }));
        }

        for (request, read_only, isolated) in [
            ("Fixture-Proton", true, false), ("", true, false),
            ("Fixture-Proton", false, true), ("", false, true),
            ("unlisted-tool", false, false),
        ] {
            assert!(w122_compat_rpc(APP, request, read_only, isolated, |_, _| {
                panic!("blocked RPC cannot edit preferences")
            }).is_err());
        }
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    #[test]
    fn w122_set_compat_tool_rpc_actual_private_scope_rejects_other_app_and_stale_seed() {
        use std::{
            ffi::OsStr, fs, io::Write as _,
            os::unix::fs::{DirBuilderExt as _, OpenOptionsExt as _, PermissionsExt as _},
            path::{Path, PathBuf},
        };
        const CHILD: &str = "AURORA_TEST_W122_COMPAT_RPC";
        const FILTER: &str = "w122_set_compat_tool_rpc_actual_private_scope_rejects_other_app_and_stale_seed";
        const APP: u32 = 4_000_000_123;
        let Some(path) = std::env::var_os(CHILD) else {
            // Isolate the OnceLock and ALL config paths in a fresh test process.
            let root = tempfile::Builder::new().prefix("agy-qa-w122-").tempdir_in("/tmp").unwrap();
            // Keep discovery/config and the strict private Cloud seed root
            // disjoint, matching the admitted W124 fixture contract.
            let home = tempfile::Builder::new().prefix("aurora-w122-compat-home-").tempdir_in("/tmp").unwrap();
            for path in [root.path(), home.path()] {
                fs::set_permissions(path, fs::Permissions::from_mode(0o700)).unwrap();
            }
            let out = std::process::Command::new(std::env::current_exe().unwrap())
                .args([FILTER, "--test-threads=1", "--nocapture"])
                .env_clear()
                .env(CHILD, root.path())
                .env("HOME", home.path())
                .env("XDG_CONFIG_HOME", home.path())
                .env("XDG_DATA_HOME", home.path().join("fixture-data"))
                // The Cloud scope rejects even an empty STEAM_ROOT override.
                // Use the real default HOME resolver and no inherited env.
                .env("TMPDIR", home.path())
                .env("AURORA_ODIN_SESSION", "1")
                .env("AURORA_QA_STATE_FILE", root.path().join("state.json"))
                .env("AURORA_PERSISTENCE_PATH", root.path().join("qa-app.ron"))
                .output().unwrap();
            assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
            assert!(String::from_utf8_lossy(&out.stdout).contains("W122_COMPAT_RPC_OK"));
            return;
        };
        let root = Path::new(&path);
        assert_eq!(root.parent(), Some(Path::new("/tmp")));
        assert!(root.file_name().unwrap().to_str().unwrap().starts_with("agy-qa-w122-"));
        assert_eq!(root.canonicalize().unwrap(), root);
        assert_eq!(root.metadata().unwrap().permissions().mode() & 0o777, 0o700);
        let home = PathBuf::from(std::env::var_os("HOME").expect("isolated fixture HOME"));
        assert_ne!(home.as_path(), root);
        assert_eq!(home.parent(), Some(Path::new("/tmp")));
        assert!(home.file_name().unwrap().to_str().unwrap().starts_with("aurora-w122-compat-home-"));
        assert_eq!(home.canonicalize().unwrap(), home);
        assert_eq!(home.metadata().unwrap().permissions().mode() & 0o777, 0o700);
        assert_eq!(std::env::var_os("XDG_CONFIG_HOME").as_deref(), Some(home.as_os_str()));
        assert_eq!(std::env::var_os("XDG_DATA_HOME").as_deref(), Some(home.join("fixture-data").as_os_str()));
        assert_eq!(std::env::temp_dir(), home);
        assert!(std::env::var_os("STEAM_ROOT").is_none());
        assert!(fs::read_dir(root).unwrap().next().is_none(), "fixture must be fresh");
        assert!(fs::read_dir(&home).unwrap().next().is_none(), "fixture HOME must be fresh");
        // The old ordinary path is an in-memory pin, not a durable file edit.
        // Verify the actual ProjectDirs candidate is inside the isolated HOME.
        let dirs = directories::ProjectDirs::from("dev", "SteamInRust", "SteamInRust").unwrap();
        let config = dirs.config_dir();
        assert!(config.starts_with(&home) && !config.exists() && !config.starts_with(root));

        // The mock RPC catalog alone cannot grant a named private ARM64
        // preference. Register an inert, non-executable ELF header specimen
        // through the same real discovery/attestation path as W121/W124.
        let steam = home.join(".local/share/Steam");
        let compat = steam.join("compatibilitytools.d");
        let tool = compat.join("Fixture-Proton");
        let mut dirs = fs::DirBuilder::new();
        dirs.mode(0o700).recursive(true);
        dirs.create(steam.join("steamapps/common")).unwrap();
        dirs.create(&tool).unwrap();
        fs::OpenOptions::new().write(true).create_new(true).mode(0o600)
            .open(tool.join("compatibilitytool.vdf")).unwrap().write_all(
                br#""compatibilitytools" { "compat_tools" { "Fixture-Proton" { "install_path" "." } } }"#,
            ).unwrap();
        let mut elf = [0u8; 120]; // ELF64 header and one bounded program-header slot, no instructions.
        elf[..7].copy_from_slice(b"\x7fELF\x02\x01\x01");
        elf[16..18].copy_from_slice(&2u16.to_le_bytes());
        elf[18..20].copy_from_slice(&183u16.to_le_bytes()); // EM_AARCH64
        elf[20..24].copy_from_slice(&1u32.to_le_bytes());
        elf[32..40].copy_from_slice(&64u64.to_le_bytes());
        elf[52..54].copy_from_slice(&64u16.to_le_bytes());
        elf[54..56].copy_from_slice(&56u16.to_le_bytes());
        elf[56..58].copy_from_slice(&1u16.to_le_bytes());
        let payload = tool.join("proton");
        fs::OpenOptions::new().write(true).create_new(true).mode(0o600)
            .open(&payload).unwrap().write_all(&elf).unwrap();
        assert_eq!(payload.metadata().unwrap().permissions().mode() & 0o777, 0o600);
        assert_eq!(local::find_steam_root().as_deref(), Some(steam.as_path()));
        let entries = local::compat::compat_tools_in(&steam, [compat]);
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].name, "Fixture-Proton");
        assert_eq!(entries[0].dir.canonicalize().unwrap(), tool);
        assert_eq!(entries[0].commandline().unwrap().0.canonicalize().unwrap(), payload);
        let discovered = client::runtime_config::discovered_tools();
        let eligible = client::runtime_config::named_compat_tool_eligibility(&discovered, "Fixture-Proton", true).unwrap();
        assert_eq!(eligible.name, "Fixture-Proton");
        assert!(eligible.arm64 && std::env::var_os("STEAM_ROOT").is_none());
        let rpc = |app, name| w122_compat_rpc(app, name, false, false, client::try_set_app_proton);
        assert_eq!(rpc(APP, "fixture-proton").unwrap()["tool_name"], "Fixture-Proton");
        assert_eq!(client::app_protons().get(&APP).map(String::as_str), Some("Fixture-Proton"));
        assert_eq!(rpc(APP, "").unwrap()["tool_name"], "");
        assert!(!client::app_protons().contains_key(&APP));
        assert!(!client::runtime_config::config_path_in(config, APP).exists());
        let ron = root.join("qa-app.ron");
        let cloud = root.join("cloud");
        fs::create_dir(&cloud).unwrap();
        fs::set_permissions(&cloud, fs::Permissions::from_mode(0o700)).unwrap();
        let mut seed = fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&ron).unwrap();
        seed.write_all(b"()").unwrap();
        drop(seed);
        let seed = fs::File::open(&ron).unwrap();
        let id = APP.to_string();
        client::store::begin_qa_transfers(Some(&seed), None, Some(cloud.as_os_str()), Some(OsStr::new(&id))).unwrap();
        let old = client::app_protons();
        assert_eq!(rpc(APP, "fixture-proton").unwrap()["tool_name"], "Fixture-Proton");
        assert_eq!(client::app_proton(APP).as_deref(), Some("Fixture-Proton"));
        for name in ["Fixture-Proton", ""] {
            assert_eq!(rpc(APP + 1, name), Err(t!("Permission denied")));
            assert_eq!(client::app_proton(APP).as_deref(), Some("Fixture-Proton"));
        }
        assert_eq!(rpc(APP, "").unwrap()["tool_name"], "");
        assert!(client::app_proton(APP).is_none());
        // Invalidate only the synthetic scope's seed, never a real path.
        fs::hard_link(&ron, root.join("w122-fixture-alias")).unwrap();
        for name in ["Fixture-Proton", ""] {
            assert_eq!(rpc(APP, name), Err(t!("Permission denied")));
            assert_eq!(rpc(APP + 1, name), Err(t!("Permission denied")));
        }
        assert_eq!(client::app_protons(), old);
        assert_eq!(fs::read(&ron).unwrap(), b"()");
        println!("W122_COMPAT_RPC_OK");
    }

    pub(super) fn harness() -> (Host, mpsc::Sender<Notice>, mpsc::Receiver<Action>) {
        let (actions, input) = mpsc::channel(8);
        let (sender, events) = mpsc::channel(8);
        let (_ui_tx, ui_actions) = mpsc::channel(8);
        let host = Host {
            actions: Some(actions),
            back_pressure_until: None,
            events,
            pending_notices: VecDeque::new(),
            ui_actions,
            launch_options: LaunchOptionsInbox::new(None).1,
            frames: Arc::default(),
            visibility_epoch: 0,
            image_epoch: None,
            resume_painted_frame: None,
            image: None,
            steam_fallback: None,
            reviews: VecDeque::new(),
            focused_review: None,
            session_sweep: None,
            failure: None,
            recovery_focus_pending: false,
            reconnect_sent: false,
            size: [400, 320],
            socket_warning: false,
            warning: false,
            save_failed: None,
            bridge: None,
            read_only: false,
            view_read_only: Arc::default(),
            always_render: false,
            paused: false,
            hide_pending: false,
            fixture: true,
            language: "schinese".into(),
            plugin_name: String::new(),
            plugin_version: None,
            started_at: Instant::now(),
            startup_timeout: STARTUP_TIMEOUT,
            last_telemetry: Value::Null,
            last_telemetry_at: Instant::now(),
            telemetry_retry_at: None,
            telemetry_attempt_frame: None,
            last_playback_appid: None,
            catalog_key: None,
            last_catalog_at: Instant::now(),
            probe_changed: None,
            editor: WebInput::default(),
            keys: Vec::new(),
            gesture: None,
            gesture_origin: None,
            last_web_close: None,
            pointer: None,
            wheel: None,
            ctx: egui::Context::default(),
            loopback_view: None,
            loopback_return: None,
        };
        (host, sender, input)
    }

    fn telemetry_host() -> (Host, mpsc::Sender<Notice>, mpsc::Receiver<Action>) {
        let (mut host, events, actions) = harness();
        host.fixture = false;
        host.image = Some(host.ctx.load_texture(
            "fixture-telemetry",
            ColorImage::from_rgba_unmultiplied([1, 1], &[0, 0, 0, 255]),
            TextureOptions::LINEAR,
        ));
        (host, events, actions)
    }

    fn fill_telemetry_queue(host: &mut Host) {
        // The tiny in-memory harness has no renderer, service, or device.
        for index in 0..8 {
            host.page("fixture-input", json!(index));
        }
        assert!(host.failure.is_none());
    }

    fn drain_telemetry_fixture_input(actions: &mut mpsc::Receiver<Action>, count: u32) {
        for index in 0..count {
            let Ok(Action::Page(msg)) = actions.try_recv() else { panic!("missing fixture input") };
            assert_eq!(msg, json!({"action":"fixture-input", "data":index}));
        }
    }

    fn take_telemetry_update(actions: &mut mpsc::Receiver<Action>) -> Value {
        let Ok(Action::Page(msg)) = actions.try_recv() else { panic!("missing telemetry update") };
        assert_eq!(msg["action"], "update");
        msg["data"].clone()
    }

    #[test]
    fn w52_decky_live_delta_recovers_unchanged_snapshot_only_once() {
        let (mut host, _events, mut actions) = telemetry_host();
        let baseline = json!({"audioState":{"volume":10}, "batteryState":{"percent":76}});
        let snapshot = || [
            ("audioState", json!({"volume":21})),
            ("batteryState", json!({"percent":72})),
        ];
        host.last_telemetry = baseline.clone();
        let catalog_at = host.last_catalog_at;
        let now = host.last_telemetry_at + TELEMETRY_REFRESH_INTERVAL;
        fill_telemetry_queue(&mut host);
        assert!(host.begin_telemetry_poll(now, 11, false));
        host.sync_telemetry_delta(now, snapshot());
        let retry = now + TELEMETRY_RETRY_INTERVAL;
        assert_eq!(host.telemetry_retry_at, Some(retry));
        assert_eq!(host.last_telemetry, baseline);
        assert_eq!(host.last_catalog_at, catalog_at);
        assert!(!host.begin_telemetry_poll(now, 11, true));
        assert!(!host.begin_telemetry_poll(retry - Duration::from_millis(1), 12, true));
        assert!(!host.begin_telemetry_poll(retry, 11, true));
        drain_telemetry_fixture_input(&mut actions, 8);
        assert!(actions.try_recv().is_err());

        assert!(host.begin_telemetry_poll(retry, 13, false));
        host.sync_telemetry_delta(retry, snapshot());
        let update = take_telemetry_update(&mut actions);
        assert_eq!(update, json!({"audioState":{"volume":21}, "batteryState":{"percent":72}}));
        assert_eq!(host.last_telemetry, update);
        assert_eq!(host.telemetry_retry_at, None);
        assert!(!host.begin_telemetry_poll(retry, 13, true));
        assert!(!host.begin_telemetry_poll(retry, 14, false));
        let next = retry + TELEMETRY_REFRESH_INTERVAL;
        assert!(host.begin_telemetry_poll(next, 15, false));
        host.sync_telemetry_delta(next, snapshot());
        assert!(actions.try_recv().is_err());
    }

    #[test]
    fn w52_decky_live_mute_and_hud_delta_once_revoke_on_hide_and_close() {
        let (mut host, events, mut actions) = telemetry_host();
        let prefs = crate::app::Prefs::default();
        let audio = |muted| super::super::context::audio_state_snapshot(&prefs, muted);
        let perf = |level| super::super::context::perf_state_snapshot(&prefs, Some(60000), level);
        host.last_telemetry = json!({"audioState":audio(Some(true)), "perfState":perf(Some(4))});
        assert_eq!(host.last_telemetry["audioState"]["bMuted"], true);
        assert_eq!(host.last_telemetry["perfState"]["nOverlayLevel"], 4);
        let now = host.last_telemetry_at + TELEMETRY_REFRESH_INTERVAL;
        assert!(host.begin_telemetry_poll(now, 1, true));
        let next_perf = super::super::context::perf_level_snapshot(host.last_telemetry.get("perfState"), Some(0));
        assert_eq!(next_perf, perf(Some(0)));
        let next = || [("audioState", audio(Some(false))), ("perfState", next_perf.clone())];
        host.sync_telemetry_delta(now, next());
        assert_eq!(take_telemetry_update(&mut actions), json!({"audioState":audio(Some(false)), "perfState":perf(Some(0))}));
        host.sync_telemetry_delta(now, next());
        assert!(actions.try_recv().is_err());
        host.hide_pending = true;
        assert!(host.queue_pending_hide());
        assert_eq!(take_telemetry_update(&mut actions), json!({"audioState":audio(None), "perfState":perf(None)}));
        let Ok(Action::Page(visible)) = actions.try_recv() else { panic!("missing hide"); };
        assert_eq!(visible["action"], "visible");
        assert_eq!(visible["data"], false);
        assert!(host.queue_pending_hide());
        assert!(actions.try_recv().is_err());
        drop(events);
        assert!(!host.begin_telemetry_poll(now + Duration::from_secs(2), 2, true));
    }

    fn telemetry_game(app: u32, volume: u32, battery: u32) -> Value {
        json!({
            "readOnly": true,
            "game": {"appid": app, "display_name": format!("Fixture {app}"), "app_type": super::super::context::GAME},
            "runtime": {"running":true},
            "audioState": {"volume": volume},
            "batteryState": {"percent": battery},
        })
    }

    #[test]
    fn w52_decky_live_interleaved_delta_catalog_only_publishes_latest_game() {
        use crate::bigpicture::Playback;
        let (mut host, _events, mut actions) = telemetry_host();
        let base = telemetry_game(10, 10, 76);
        let base_key = (Playback::Steam(10), 1, 2, 3);
        let base_catalog_at = host.last_catalog_at;
        host.last_telemetry = base.clone();
        host.catalog_key = Some(base_key);
        host.last_playback_appid = Some(10);
        let now = host.last_telemetry_at + TELEMETRY_REFRESH_INTERVAL;
        fill_telemetry_queue(&mut host);
        assert!(host.begin_telemetry_poll(now, 1, false));
        host.sync_telemetry_delta(now, [("audioState", json!({"volume":20}))]);

        // A switch during backpressure cannot defeat the cooldown or overtake
        // the input queue. Its eventual rejected full snapshot is not saved.
        let first_retry = now + TELEMETRY_RETRY_INTERVAL;
        assert!(!host.begin_telemetry_poll(now + Duration::from_millis(30), 2, true));
        assert!(host.begin_telemetry_poll(first_retry, 3, true));
        host.sync_telemetry_catalog(first_retry, Some(20), (Playback::Steam(20), 2, 2, 3),
            telemetry_game(20, 30, 73));
        assert_eq!(host.last_telemetry, base);
        assert_eq!(host.catalog_key, Some(base_key));
        assert_eq!(host.last_catalog_at, base_catalog_at);
        assert_eq!(host.last_playback_appid, Some(10));

        drain_telemetry_fixture_input(&mut actions, 8);
        assert!(actions.try_recv().is_err());
        let recovered = first_retry + TELEMETRY_RETRY_INTERVAL;
        let actual = telemetry_game(30, 41, 69);
        let actual_key = (Playback::Steam(30), 3, 2, 3);
        assert!(host.begin_telemetry_poll(recovered, 4, true));
        host.sync_telemetry_catalog(recovered, Some(30), actual_key, actual.clone());
        let update = take_telemetry_update(&mut actions);
        assert_eq!(update["game"]["appid"], 30);
        assert_eq!(update["MainRunningApp"]["appid"], 30);
        assert_eq!(update["RunningApps"][0]["appid"], 30);
        assert_eq!(update["pluginGameContext"]["target"]["appid"], 30);
        assert_eq!(update["audioState"], json!({"volume":41}));
        assert_eq!(update["batteryState"], json!({"percent":69}));
        assert_eq!(host.last_telemetry, actual);
        assert_eq!(host.catalog_key, Some(actual_key));
        assert_eq!(host.last_catalog_at, recovered);
        assert_eq!(host.last_playback_appid, Some(30));
        assert_eq!(host.telemetry_retry_at, None);

        // A TTL-driven full recheck of the same data needs no publication.
        let later = recovered + CATALOG_RECHECK;
        assert!(host.begin_telemetry_poll(later, 5, false));
        host.sync_telemetry_catalog(later, Some(30), actual_key, actual.clone());
        assert_eq!(host.last_catalog_at, later);
        assert_eq!(host.last_telemetry, actual);
        assert!(actions.try_recv().is_err());
    }

    #[test]
    fn w52_decky_live_retry_does_not_cross_retired_or_replaced_page() {
        let (mut old, events, mut old_actions) = telemetry_host();
        let start = old.last_telemetry_at + TELEMETRY_REFRESH_INTERVAL;
        old.last_telemetry = json!({"audioState":{"volume":10}});
        fill_telemetry_queue(&mut old);
        assert!(old.begin_telemetry_poll(start, 1, false));
        old.sync_telemetry_delta(start, [("audioState", json!({"volume":20}))]);
        drain_telemetry_fixture_input(&mut old_actions, 8);
        assert!(events.try_send(Notice::Back).is_ok());
        let retry = start + TELEMETRY_RETRY_INTERVAL;
        assert!(!old.begin_telemetry_poll(retry, 2, true));
        assert!(old_actions.try_recv().is_err());
        assert!(matches!(old.update(&old.ctx.clone()), Some(Navigation::Back)));
        assert!(old.telemetry_retry_at.is_none());
        assert!(!old.begin_telemetry_poll(retry, 3, true));
        assert!(old_actions.try_recv().is_err());

        let (mut replacement, _events, mut new_actions) = telemetry_host();
        replacement.last_telemetry = json!({"audioState":{"volume":40}});
        assert!(replacement.telemetry_retry_at.is_none());
        let now = replacement.last_telemetry_at + TELEMETRY_REFRESH_INTERVAL;
        assert!(replacement.begin_telemetry_poll(now, 3, false));
        replacement.sync_telemetry_delta(now, [("audioState", json!({"volume":41}))]);
        assert_eq!(take_telemetry_update(&mut new_actions), json!({"audioState":{"volume":41}}));
        assert!(new_actions.try_recv().is_err());

        // A disconnected renderer takes the existing teardown path, not Full.
        drop(new_actions);
        let next = now + TELEMETRY_REFRESH_INTERVAL;
        assert!(replacement.begin_telemetry_poll(next, 4, false));
        replacement.sync_telemetry_delta(next, [("audioState", json!({"volume":42}))]);
        assert!(replacement.failure.is_some());
        assert!(replacement.telemetry_retry_at.is_none());
        assert_eq!(replacement.last_telemetry, json!({"audioState":{"volume":41}}));
        assert!(!replacement.begin_telemetry_poll(next + TELEMETRY_RETRY_INTERVAL, 5, true));
    }

    fn p08_test_panel(ctx: &egui::Context) -> (super::super::Panel, mpsc::Sender<Notice>, mpsc::Receiver<Action>) {
        use super::super::{Panel, TechPanel, services::tech::Source};
        let mut fonts = egui::FontDefinitions::default();
        let fallback = fonts.families[&egui::FontFamily::Proportional].clone();
        for font in [w::font(23.), w::font_medium(18.), w::font_semibold(20.5)] {
            fonts.families.insert(font.family, fallback.clone());
        }
        ctx.set_fonts(fonts);
        let (mut host, events, actions) = harness();
        host.image = Some(ctx.load_texture("fixture-p08", ColorImage::from_rgba_unmultiplied([1, 1], &[0, 0, 0, 255]), TextureOptions::LINEAR));
        let mut info = json!({"apps":[]});
        let source = Source::disclosed(7, 7, "Tech Collections", "1.0", &mut info).unwrap();
        let token = info["auroraNativeReview"].as_str().unwrap().parse().unwrap();
        let mut panel = Panel::default();
        panel.tech_review = Some(TechPanel::new(source, token));
        panel.host = Some(host);
        (panel, events, actions)
    }

    fn p08_draw_entry(
        ctx: &egui::Context,
        textures: &mut crate::test_textures::FrameTextures,
        panel: &mut super::super::Panel,
        focus: &mut crate::bigpicture::focus::Focus,
        raw_confirm: bool,
        active: bool,
        top: f32,
        events: Vec<egui::Event>,
    ) -> bool {
        use crate::bigpicture::focus::Place;
        let clip = Rect::from_min_size(pos2(0., 0.), vec2(500., 300.));
        let mut open = false;
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(clip), events, ..Default::default() }, |ui| {
            focus.begin_drawer(ui, None, raw_confirm, |_| false, false);
            let mut rows = DrawerRows {
                ui, theme: &Theme::default(), focus, clip, span: clip.x_range().shrink(16.),
                y: top, s: 1., active, place: Place::Page, open_style: true,
            };
            open = panel.tech_review.as_mut().unwrap().paint_entry(&mut rows);
        });
        textures.finish(&mut out);
        open
    }

    #[test]
    fn w42g_p08_first_focus_is_native_a_enter_only_open_and_back_restores() {
        use crate::bigpicture::{focus::Focus, input::key_map};
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let (mut panel, _events, mut actions) = p08_test_panel(&ctx);
        let mut focus = Focus::default();
        let id = qa_id("p08-open");
        // A used for Allow this view cannot activate its newly rendered successor.
        assert!(!p08_draw_entry(&ctx, &mut textures, &mut panel, &mut focus, true, true, 20., vec![]));
        assert_eq!(focus.current, Some(id));
        assert!(panel.collection_entry_focused());
        let enter = key_map(false).into_iter().find(|(key, _)| *key == egui::Key::Enter).unwrap().1;
        for p in [Press::A, enter] {
            assert!(panel.input_with_collection_surface(p, focus.current, || true));
            assert!(p08_draw_entry(&ctx, &mut textures, &mut panel, &mut focus, false, true, 20., vec![]));
            assert!(panel.tech_review.as_ref().unwrap().open);
            assert!(!p08_draw_entry(&ctx, &mut textures, &mut panel, &mut focus, false, true, 20., vec![]));
            // B closes the just-opened native review; a following A before
            // the return is painted cannot re-open it or click the page.
            focus.current = Some(qa_id("decky-back"));
            assert!(panel.input_with_collection_surface(Press::B, focus.current, || true));
            assert!(panel.input_with_collection_surface(Press::A, focus.current, || true));
            assert!(!p08_draw_entry(&ctx, &mut textures, &mut panel, &mut focus, false, true, 20., vec![]));
            assert_eq!(focus.current, Some(id));
        }
        // The entry changes only native review visibility; neither a Web
        // accept nor a native write/confirmation is routed by the opening key.
        assert!(actions.try_recv().is_err());
    }

    #[test]
    fn w42g_p08_down_does_not_pass_through_and_up_is_reserved_only_at_web_edge() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let (mut panel, _events, mut actions) = p08_test_panel(&ctx);
        let mut focus = crate::bigpicture::focus::Focus::default();
        let down = Press::Move(Dir::Down);
        let up = Press::Move(Dir::Up);
        let dir = |panel: &mut super::super::Panel, focus: &crate::bigpicture::focus::Focus, p| {
            panel.input_with_collection_surface(p, focus.current, || true)
        };
        assert!(!p08_draw_entry(&ctx, &mut textures, &mut panel, &mut focus, false, true, 20., vec![]));
        assert!(dir(&mut panel, &focus, down));
        assert!(dir(&mut panel, &focus, Press::A)); // even from a separate input call
        assert!(actions.try_recv().is_err());
        assert!(!p08_draw_entry(&ctx, &mut textures, &mut panel, &mut focus, false, true, 20., vec![]));
        assert_eq!(focus.current, None);
        assert!(dir(&mut panel, &focus, up));
        assert!(!p08_draw_entry(&ctx, &mut textures, &mut panel, &mut focus, false, true, 20., vec![]));
        assert_eq!(focus.current, Some(qa_id("p08-open")));
        assert!(dir(&mut panel, &focus, down));
        assert!(!p08_draw_entry(&ctx, &mut textures, &mut panel, &mut focus, false, true, 20., vec![]));
        assert!(dir(&mut panel, &focus, down));
        assert!(dir(&mut panel, &focus, up));
        for expected in ["down", "up"] {
            let Ok(Action::Page(message)) = actions.try_recv() else { panic!("expected an unchanged Web key") };
            assert_eq!(message["action"], "key");
            assert_eq!(message["data"], expected);
        }
        assert!(actions.try_recv().is_err());
    }

    #[test]
    fn w42g_p08_hidden_locked_revoked_or_modal_does_not_activate_the_entry() {
        use super::super::native_modal::{NativeModalKind, NativeModalOutcome};
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let (mut panel, events, mut actions) = p08_test_panel(&ctx);
        let mut focus = crate::bigpicture::focus::Focus::default();
        let id = Some(qa_id("p08-open"));
        assert!(!p08_draw_entry(&ctx, &mut textures, &mut panel, &mut focus, false, true, 20., vec![]));
        assert!(panel.input_with_collection_surface(Press::A, id, || true));
        assert!(!p08_draw_entry(&ctx, &mut textures, &mut panel, &mut focus, false, true, 500., vec![]));
        assert!(!panel.collection_entry_focused());
        assert!(!p08_draw_entry(&ctx, &mut textures, &mut panel, &mut focus, false, true, 20., vec![]));
        let mut modal = panel.native_modals.request(1, NativeModalKind::CollectionSync {
            plugin_name: "fixture".into(), name: "example".into(), appid_count: 0,
        }).unwrap();
        assert!(!panel.input_with_collection_surface(Press::A, id, || true));
        assert!(panel.input_with_collection_surface(Press::B, id, || true));
        assert_eq!(modal.try_recv().unwrap(), NativeModalOutcome::Cancelled);
        assert!(panel.input_with_collection_surface(Press::A, id, || true));
        assert!(!p08_draw_entry(&ctx, &mut textures, &mut panel, &mut focus, false, true, 20., vec![]));

        assert!(events.try_send(Notice::Ask(Review {
            id: 2, method: "fixture".into(), args: "[]".into(), until: Instant::now() + Duration::from_secs(30),
            persistent: false, kind: ReviewKind::Request,
        })).is_ok());
        assert!(panel.input_with_collection_surface(Press::A, id, || true));
        assert!(matches!(panel.host.as_mut().unwrap().update(&ctx), Some(Navigation::Focus("decky-deny"))));
        assert!(!panel.input_with_collection_surface(Press::A, id, || true)); // native consent owns it
        assert!(panel.input_with_collection_surface(Press::B, id, || true));
        assert!(matches!(actions.try_recv(), Ok(Action::Decide(2, false))));
        let host = panel.host.as_mut().unwrap();
        let _ = host.update(&ctx);
        let _ = host.editor.message(&json!({"type":"keyboard","id":1,"secret":false,"value":"fixture","selectionStart":0,"selectionEnd":0}));
        assert!(host.editing());
        assert!(panel.input_with_collection_surface(Press::A, id, || true));
        assert!(panel.host.as_ref().unwrap().keys.as_slice() == [Press::A]);
        assert!(actions.try_recv().is_err());

        for withdraw in [false, true] {
            let (mut panel, _events, mut actions) = p08_test_panel(&ctx);
            assert!(!p08_draw_entry(&ctx, &mut textures, &mut panel, &mut focus, false, true, 20., vec![]));
            if withdraw { panel.tech_review.as_ref().unwrap().source.revoke(); }
            else { panel.set_lock_screen_active(true); }
            assert!(panel.input_with_collection_surface(Press::A, id, || true));
            assert!(panel.tech_review.is_none() && actions.try_recv().is_err());
        }
    }

    #[test]
    fn expiring_review_between_paints_retires_only_the_old_page_contact() {
        let ctx = egui::Context::default();
        let (mut host, notices, mut actions) = harness();
        let rect = Rect::from_min_size(pos2(20., 20.), vec2(400., 320.));
        host.pointer = Some(touch::Contact::new([100, 50], rect));
        host.gesture = Some(Instant::now());
        host.gesture_origin = Some(GestureOrigin::Touch);
        assert!(notices.try_send(Notice::Ask(Review {
            id: 131, method: "fixture".into(), args: "[]".into(), until: Instant::now() + Duration::from_secs(30),
            persistent: false, kind: ReviewKind::Request,
        })).is_ok());
        assert!(notices.try_send(Notice::Expired(131)).is_ok());
        let _ = host.update(&ctx);
        assert!(host.pointer.is_none() && host.gesture.is_none() && host.reviews.is_empty());
        assert!(matches!(actions.try_recv(), Ok(Action::Page(v)) if
            v["action"] == "pointer" && v["data"] == json!({"kind":"cancel","x":100,"y":50})));
        assert!(actions.try_recv().is_err());
    }

    #[test]
    fn w42g_p08_egui_pointer_release_activates_only_the_native_row() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let (mut panel, _events, mut actions) = p08_test_panel(&ctx);
        let mut focus = crate::bigpicture::focus::Focus::default();
        let pos = pos2(180., 44.);
        let mouse = |pressed| egui::Event::PointerButton {
            pos, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE,
        };
        assert!(!p08_draw_entry(&ctx, &mut textures, &mut panel, &mut focus, false, true, 20., vec![]));
        assert!(!p08_draw_entry(&ctx, &mut textures, &mut panel, &mut focus, false, true, 20., vec![egui::Event::PointerMoved(pos), mouse(true)]));
        assert!(p08_draw_entry(&ctx, &mut textures, &mut panel, &mut focus, false, true, 20., vec![mouse(false)]));
        assert!(actions.try_recv().is_err());
    }

    #[cfg(target_arch = "aarch64")]
    #[test]
    fn consent_is_revoked_without_a_draw_and_cannot_activate_the_picker() {
        use crate::bigpicture::{BigPicture, focus::Place, quick_access::{QuickAccess, Section, SECTIONS}};
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let mut fonts = egui::FontDefinitions::default();
        let fallback = fonts.families[&egui::FontFamily::Proportional].clone();
        for font in [w::font(17.5), w::font_medium(17.5), w::font_semibold(20.5), w::font_bold(24.0)] {
            fonts.families.insert(font.family, fallback.clone());
        }
        ctx.set_fonts(fonts);
        let tick = |bp: &mut BigPicture, state: &client::State, focused| {
            let raw = egui::RawInput { focused, ..Default::default() };
            let _ = ctx.run_logic(&raw, |ctx| bp.guard_launcher(ctx, true, state));
        };
        for (focused, account) in [(false, 7), (true, 8)] {
            let mut state = client::State::default();
            state.phase = client::state::Phase::LoggedIn;
            state.steam_id = 7;
            let (mut host, events, actions) = harness();
            let review = Review {
                id: 1,
                method: "test".into(),
                args: "[]".into(),
                until: Instant::now() + Duration::from_secs(30),
                persistent: true,
                kind: ReviewKind::Request,
            };
            assert!(events.try_send(Notice::Ask(review)).is_ok());
            assert!(matches!(host.update(&ctx), Some(Navigation::Focus("decky-deny"))));

            let mut bp = BigPicture::default();
            let qa = bp.quick_access.insert(QuickAccess::new(0., Section::System));
            qa.tabs = SECTIONS;
            qa.select(Section::Decky);
            qa.decky.navigate(Navigation::Open(0), &mut qa.sections[Section::Decky.index()]);
            qa.decky.bound = Some((bp.playback, None, state.steam_id, true));
            qa.decky.host = Some(host);
            tick(&mut bp, &state, true);
            let qa = bp.quick_access.as_mut().unwrap();
            // A guard tick alone does not make a newly selected body actionable.
            assert!(qa.body_input_gate.blocked());
            qa.input(&[(Press::A, false)], 0.5);
            assert!(!qa.pending.press && !events.is_closed() && actions.is_empty());

            // Paint the actual native consent controls with no activation.
            // Only a visible, settled Deny row can arm the next input frame.
            let viewport = Rect::from_min_size(pos2(0., 0.), vec2(500., 900.));
            let deny = qa_id("decky-deny");
            let mut visible = false;
            let mut pointer_busy = true;
            let mut output = ctx.run_ui(egui::RawInput { screen_rect: Some(viewport), focused: true, ..Default::default() }, |ui| {
                let focus = &mut qa.sections[Section::Decky.index()].focus;
                focus.current = Some(deny);
                focus.begin_drawer(ui, None, false, |_| false, false);
                let mut rows = DrawerRows {
                    ui, theme: &Theme::default(), focus, clip: viewport, span: viewport.x_range().shrink(20.),
                    y: 16., s: 1., active: true, place: Place::Page, open_style: true,
                };
                assert!(qa.decky.host.as_mut().unwrap().review_sheet(&mut rows, "Fixture", "1.0", false).is_none());
                focus.end(&[deny], deny);
                let (rect, _) = focus.focused().unwrap();
                visible = focus.current == Some(deny) && rect.is_positive() && viewport.contains_rect(rect)
                    && ui.is_visible() && ui.opacity() >= 0.99 && ui.is_rect_visible(rect);
                pointer_busy = ui.input(|i| i.pointer.any_down() || i.pointer.any_pressed() || i.pointer.any_released());
            });
            textures.finish(&mut output);
            assert!(!output.shapes.is_empty() && visible && !pointer_busy);
            let tab = qa.active_steam_tab();
            qa.body_input_gate.presented(tab, qa.tab_motion.slide.is_none(), visible, pointer_busy);
            assert!(!qa.body_input_gate.blocked() && !qa.pending.press && actions.is_empty());
            qa.input(&[(Press::A, false)], 1.);
            assert!(qa.pending.press && !events.is_closed());

            // Neither a redraw nor a release may be required to revoke consent.
            state.steam_id = account;
            tick(&mut bp, &state, focused);
            assert!(events.is_closed() && actions.is_closed() && actions.is_empty());
            let qa = bp.quick_access.as_mut().unwrap();
            assert!(qa.decky.detail.is_none() && !qa.pending.press);
            qa.input(&[(Press::A, false)], 2.);
            assert!(!qa.pending.press && qa.closing.is_none());
        }
    }

    #[test]
    fn reject_then_accept_does_not_approve_the_next_request() {
        let (mut h, events, mut input) = harness();
        let ctx = egui::Context::default();
        for id in 1..=2 {
            assert!(
                events
                    .try_send(Notice::Ask(Review {
                        id,
                        method: "test".into(),
                        args: "[]".into(),
                        until: Instant::now() + Duration::from_secs(5),
                        persistent: true,
                        kind: ReviewKind::Request,
                    }))
                    .is_ok()
            );
        }
        assert!(matches!(h.update(&ctx), Some(Navigation::Focus("decky-deny"))));
        assert!(h.input(Press::B));
        assert!(h.input(Press::A));
        assert!(matches!(input.try_recv(), Ok(Action::Decide(1, false))));
        assert!(input.try_recv().is_err());
        assert!(matches!(h.update(&ctx), Some(Navigation::Focus("decky-deny"))));
        assert_eq!(h.focused_review, Some(2));
        assert!(events.try_send(Notice::Expired(2)).is_ok());
        assert!(matches!(h.update(&ctx), Some(Navigation::Focus("decky-back"))));
        assert!(input.try_recv().is_err());
    }

    #[test]
    fn field_revocation_drops_queued_controller_input_only_for_that_editor() {
        let (mut h, _events, _input) = harness();
        let request = |id| json!({"type":"keyboard","id":id,"value":"","secret":false,"inputType":"text","selectionStart":0,"selectionEnd":0,"maxLength":-1});
        h.gesture = Some(Instant::now());
        h.keyboard_request(request(5));
        assert!(h.editing());
        assert!(h.input(Press::B));
        h.keyboard_request(json!({"type":"keyboard","id":4,"cancel":true}));
        assert_eq!(h.keys, vec![Press::B]);
        h.keyboard_request(json!({"type":"keyboard","id":5,"cancel":true}));
        assert!(h.keys.is_empty());
        h.gesture = Some(Instant::now());
        h.keyboard_request(request(6));
        assert!(h.editing());
        assert!(h.keys.is_empty());
    }
    #[test]
    fn cancelled_touch_cannot_activate_the_nearest_edge_button() {
        let (mut h, _events, mut input) = harness();
        h.pointer = Some(touch::Contact::new([42, 20], Rect::EVERYTHING));
        h.cancel_touch();
        h.cancel_touch();
        let Ok(Action::Page(v)) = input.try_recv() else { panic!() };
        assert_eq!(v["data"]["kind"], "cancel");
        assert!(h.gesture.is_none() && input.try_recv().is_err());
    }

    #[test]
    fn accepted_page_pad_actions_retire_native_contact_without_arming_an_old_release() {
        use crate::bigpicture::focus::{Focus, Place};
        use egui::{Event, PointerButton, RawInput};
        let rect = Rect::from_min_size(pos2(0., 0.), vec2(400., 320.));
        for (press, route, pad_gesture) in [
            (Press::A, json!({"action":"key","data":"accept"}), true),
            (Press::Move(Dir::Down), json!({"action":"key","data":"down"}), true),
            (Press::Rb, json!({"action":"key","data":"rb"}), false),
            (Press::B, json!({"action":"key","data":"back"}), false),
            (Press::Scroll(1), json!({"action":"pointer","data":{
                "kind":"wheel","x":200,"y":160,"delta":80
            }}), false),
        ] {
            for read_only in [false, true] {
                let ctx = egui::Context::default();
                let mut textures = crate::test_textures::FrameTextures::default();
                let (mut h, _events, mut input) = harness();
                h.read_only = read_only;
                h.image = Some(ctx.load_texture(
                    "decky-input-fixture",
                    ColorImage::filled([1, 1], Color32::WHITE),
                    TextureOptions::NEAREST,
                ));
                let mut paint = |h: &mut Host, pressed| {
                    let mut out = ctx.run_ui(RawInput {
                        screen_rect: Some(rect),
                        events: vec![Event::PointerButton {
                            pos: pos2(100., 100.),
                            button: PointerButton::Primary,
                            pressed,
                            modifiers: Default::default(),
                        }],
                        ..Default::default()
                    }, |ui| {
                        h.point(
                            &DrawerRows {
                                ui,
                                theme: &Theme::default(),
                                focus: &mut Focus::default(),
                                clip: rect,
                                span: rect.x_range(),
                                y: 0.,
                                s: 1.,
                                active: true,
                                place: Place::Page,
                                open_style: true,
                            },
                            rect,
                            None,
                        );
                    });
                    textures.finish(&mut out);
                };
                paint(&mut h, true);
                let Ok(Action::Page(down)) = input.try_recv() else { panic!() };
                assert_eq!(down["data"]["kind"], "down");
                assert!(!h.input(Press::Guide));
                assert!(h.pointer.is_some() && input.try_recv().is_err());
                assert!(h.input(press));
                assert!(h.pointer.is_none());

                // Page keys must keep the page's own atomic cancel/scope
                // check; only the pointer-wheel action needs a prior cancel.
                if matches!(press, Press::Scroll(_)) {
                    let Ok(Action::Page(cancel)) = input.try_recv() else { panic!() };
                    assert_eq!(cancel, json!({"action":"pointer","data":{
                        "kind":"cancel","x":100,"y":100
                    }}));
                }
                let Ok(Action::Page(routed)) = input.try_recv() else { panic!() };
                assert_eq!(routed, route);
                paint(&mut h, false);
                assert!(input.try_recv().is_err());
                let allows_pad = pad_gesture && !read_only;
                assert_eq!(h.gesture.is_some(), allows_pad);
                assert_eq!(matches!(h.gesture_origin, Some(GestureOrigin::PadOrKey)), allows_pad);
            }
        }
    }

    #[test]
    fn rejected_pad_input_on_a_full_queue_does_not_claim_a_touch_takeover() {
        let ctx = egui::Context::default();
        let (mut h, _events, mut input) = harness();
        h.image = Some(ctx.load_texture(
            "decky-input-full-fixture",
            ColorImage::filled([1, 1], Color32::WHITE),
            TextureOptions::NEAREST,
        ));
        h.pointer = Some(touch::Contact::new([42, 20], Rect::EVERYTHING));
        for _ in 0..8 {
            h.page("key", json!("down"));
        }
        assert!(h.input(Press::A) && h.input(Press::Scroll(1)));
        assert!(h.pointer.is_some() && h.gesture.is_none() && h.failure.is_none());
        for _ in 0..8 {
            let Ok(Action::Page(v)) = input.try_recv() else { panic!() };
            assert_eq!(v, json!({"action":"key","data":"down"}));
        }
        assert!(input.try_recv().is_err());
        assert!(h.input(Press::Scroll(1)));
        assert!(h.pointer.is_none());
        let Ok(Action::Page(cancel)) = input.try_recv() else { panic!() };
        let Ok(Action::Page(wheel)) = input.try_recv() else { panic!() };
        assert_eq!(cancel["data"]["kind"], "cancel");
        assert_eq!(wheel["data"]["kind"], "wheel");
        assert!(input.try_recv().is_err());
    }

    #[test]
    fn swipes_and_read_only_panels_cannot_open_the_keyboard() {
        use crate::bigpicture::focus::{Focus, Place};
        use egui::{Event, PointerButton, RawInput};
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let rect = Rect::from_min_size(pos2(0., 0.), vec2(400., 320.));
        let button = |y, pressed| Event::PointerButton {
            pos: pos2(100., y),
            button: PointerButton::Primary,
            pressed,
            modifiers: Default::default(),
        };
        for (read_only, end, granted) in [
            (false, 100., true),
            (false, 150., false),
            (true, 100., false),
            (true, 150., false),
        ] {
            let (mut h, _events, mut input) = harness();
            h.read_only = read_only;
            h.gesture = Some(Instant::now());
            let raw = RawInput {
                screen_rect: Some(rect),
                events: vec![button(100., true), button(end, false), Event::PointerGone],
                ..Default::default()
            };
            let mut out = ctx.run_ui(raw, |ui| {
                h.point(
                    &DrawerRows {
                        ui,
                        theme: &Theme::default(),
                        focus: &mut Focus::default(),
                        clip: rect,
                        span: rect.x_range(),
                        y: 0.,
                        s: 1.,
                        active: true,
                        place: Place::Page,
                        open_style: true,
                    },
                    rect,
                    None,
                );
            });
            textures.finish(&mut out);
            assert_eq!(h.gesture.is_some(), granted);
            for kind in ["down", "up"] {
                let Ok(Action::Page(v)) = input.try_recv() else { panic!() };
                assert_eq!(v["data"]["kind"], kind);
            }
            assert!(input.try_recv().is_err());
        }
    }

    #[test]
    fn w48_host_forwards_wheel_only_on_the_uncovered_page() {
        use crate::bigpicture::focus::{Focus, Place};
        use egui::{Event, MouseWheelSource, MouseWheelUnit, RawInput, TouchPhase};

        let rect = Rect::from_min_size(pos2(0., 0.), vec2(400., 320.));
        let pos = pos2(100., 90.);
        let notice = Rect::from_center_size(pos, vec2(60., 30.));
        for (cover, forwarded) in [(None, true), (Some(notice), false)] {
            let (mut h, _events, mut input) = harness();
            let ctx = egui::Context::default();
            let mut textures = crate::test_textures::FrameTextures::default();
            let raw = RawInput {
                focused: true,
                screen_rect: Some(rect),
                events: vec![
                    Event::PointerMoved(pos),
                    Event::MouseWheel {
                        unit: MouseWheelUnit::Point,
                        delta: vec2(0., 0.),
                        phase: TouchPhase::Start,
                        source: MouseWheelSource::Trackpad,
                        modifiers: Default::default(),
                    },
                    Event::MouseWheel {
                        unit: MouseWheelUnit::Point,
                        delta: vec2(0., 14.),
                        phase: TouchPhase::Move,
                        source: MouseWheelSource::Trackpad,
                        modifiers: Default::default(),
                    },
                ],
                ..Default::default()
            };
            let mut out = ctx.run_ui(raw, |ui| {
                h.point(
                    &DrawerRows {
                        ui,
                        theme: &Theme::default(),
                        focus: &mut Focus::default(),
                        clip: rect,
                        span: rect.x_range(),
                        y: 0.,
                        s: 1.,
                        active: true,
                        place: Place::Page,
                        open_style: true,
                    },
                    rect,
                    cover,
                );
            });
            textures.finish(&mut out);

            if forwarded {
                let Ok(Action::Page(v)) = input.try_recv() else {
                    panic!("the uncovered wheel sample must reach the page");
                };
                assert_eq!(v["action"], "pointer");
                assert_eq!(v["data"]["kind"], "wheel");
                assert_eq!(v["data"]["x"], 100);
                assert_eq!(v["data"]["y"], 90);
                assert_eq!(v["data"]["delta"].as_f64(), Some(-14.));
            }
            assert_eq!(h.wheel.is_some(), forwarded);
            assert!(h.gesture.is_none() && input.try_recv().is_err());
        }
    }

    #[test]
    fn locale_only_refresh_is_deduplicated_and_retries_after_backpressure() {
        let (mut h, _events, mut input) = harness();
        h.sync_language("english");
        h.fixture = false;
        h.sync_language("schinese");
        assert!(input.try_recv().is_err());
        for _ in 0..8 {
            h.page("key", json!("back"));
        }
        h.sync_language("french");
        assert!(h.failure.is_none());
        assert_eq!(h.language, "schinese");
        for _ in 0..8 {
            assert!(input.try_recv().is_ok());
        }
        h.read_only = true;
        for name in ["french", "english", "schinese"] {
            h.sync_language(name);
            h.sync_language(name);
            let Ok(Action::Page(value)) = input.try_recv() else { panic!() };
            assert_eq!(value, json!({"action":"update","data":{"language":name}}));
            assert!(input.try_recv().is_err());
            assert!(h.read_only);
        }
    }

    #[test]
    fn key_map_reserves_system_buttons() {
        assert_eq!(key(Press::B), Some("back"));
        assert_eq!(key(Press::A), Some("accept"));
        assert_eq!(key(Press::Rb), Some("rb"));
        assert_eq!(key(Press::Start), Some("start"));
        assert_eq!(key(Press::Select), Some("select"));
        assert_eq!(key(Press::Move(Dir::Down)), Some("down"));
        assert_eq!(key(Press::QuickAccess), None);
        assert_eq!(key(Press::Guide), None);
        assert_eq!(key(Press::ToggleOsk), None);
    }
    #[test]
    fn layout_has_renderer_bounds() {
        assert_eq!(draw_size(596., 694.), [596, 694]);
        assert_eq!(draw_size(144., 0.), [325, 200]);
        assert_eq!(draw_size(1200., 2000.), [768, 1120]);
    }

    #[test]
    fn grant_owner_requires_logged_in_nonzero_and_non_isolated() {
        assert_eq!(grant_owner(7, true, false), Some(7));
        assert_eq!(grant_owner(0, true, false), None);
        assert_eq!(grant_owner(7, false, false), None);
        assert_eq!(grant_owner(7, true, true), None);
    }

    #[test]
    fn declared_wine_cellar_never_receives_a_collection_preview() {
        let owner = 76561198000000001;
        let wine = Plugin {
            name: "Wine Cellar".into(),
            version: Some("0.1.7".into()),
            loaded_version: Some("0.1.7".into()),
            status: super::super::inventory::Status::Loaded,
            root: false,
            api_version: Some(1),
        };
        for disclosure in [None, Some((owner, "Wine Cellar", "0.1.7"))] {
            let preview = local_preview(&wine, owner, true, false, disclosure);
            assert!(preview.is_none());
            // Eligible for native bridge review; this does not imply authorization.
            assert!(bridge_allowed(true, false, false, false));
        }
    }

    #[test]
    fn bridge_allowed_requires_real_odin_session_and_rejects_isolated_or_preview_profiles() {
        assert!(bridge_allowed(true, false, false, false));
        assert!(!bridge_allowed(false, false, false, false), "non-odin");
        assert!(!bridge_allowed(true, true, false, false), "fixture/demo");
        assert!(!bridge_allowed(true, false, true, false), "preview profile");
        assert!(!bridge_allowed(true, false, false, true), "isolated probe");
    }

    #[test]
    fn wave52_collection_preview_does_not_revoke_document_token_bridge_eligibility() {
        let owner = 76561198000000001;
        let tech = Plugin {
            name: "Tech Collections".into(),
            version: Some("1.0.0".into()),
            loaded_version: Some("1.0.0".into()),
            status: super::super::inventory::Status::Loaded,
            root: false,
            api_version: Some(1),
        };
        let preview = local_preview(&tech, owner, true, false, Some((owner, "Tech Collections", "1.0.0")));
        assert!(preview.is_some(), "default auto-disclosure creates the private-collection preview");
        assert!(
            bridge_allowed(true, false, false, false),
            "the document-token gate must not be revoked by a collection preview"
        );
        assert!(!bridge_allowed(false, false, false, false));
        assert!(!bridge_allowed(true, true, false, false));
        assert!(!bridge_allowed(true, false, true, false));
        assert!(!bridge_allowed(true, false, false, true));
    }

    #[test]
    fn save_failed_is_a_note_not_a_host_failure() {
        let (mut h, events, _input) = harness();
        let ctx = egui::Context::default();
        assert!(
            events
                .try_send(Notice::Ask(Review {
                    id: 1,
                    method: "set_fan".into(),
                    args: "[50]".into(),
                    until: Instant::now() + Duration::from_secs(30),
                    persistent: true,
                    kind: ReviewKind::Request,
                }))
                .is_ok()
        );
        assert!(matches!(h.update(&ctx), Some(Navigation::Focus("decky-deny"))));
        assert!(events.try_send(Notice::SaveFailed(1)).is_ok());
        assert!(h.update(&ctx).is_none());
        assert_eq!(h.save_failed, Some(1));
        assert!(h.failure.is_none());
        // A failed save must never approve or deny the pending request silently.
        assert_eq!(h.reviews.len(), 1);
        assert_eq!(h.focused_review, Some(1));
    }

    #[test]
    fn save_failed_note_is_scoped_to_the_failing_request() {
        let (mut h, events, _input) = harness();
        let ctx = egui::Context::default();
        for id in 1..=2 {
            assert!(
                events
                    .try_send(Notice::Ask(Review {
                        id,
                        method: "set_fan".into(),
                        args: "[50]".into(),
                        until: Instant::now() + Duration::from_secs(30),
                        persistent: true,
                        kind: ReviewKind::Request,
                    }))
                    .is_ok()
            );
        }
        assert!(matches!(h.update(&ctx), Some(Navigation::Focus("decky-deny"))));
        assert!(events.try_send(Notice::SaveFailed(1)).is_ok());
        assert!(h.update(&ctx).is_none());
        assert_eq!(h.save_failed, Some(1));

        // When another request becomes the front review, the old request's
        // failure must not be shown as if it belonged to the new request.
        assert!(events.try_send(Notice::Expired(1)).is_ok());
        assert!(matches!(h.update(&ctx), Some(Navigation::Focus("decky-deny"))));
        assert_eq!(h.reviews.front().map(|r| r.id), Some(2));
        assert_eq!(h.save_failed, None);
    }

    #[test]
    fn w26b_loader_failure_focuses_host_reconnect_on_first_notice_only() {
        let ctx = egui::Context::default();
        let (mut host, events, _actions) = harness();
        let reason = super::super::loader::Failure::Interrupted;
        assert!(events.try_send(Notice::Failure(Fault::Loader(reason))).is_ok());
        assert!(matches!(host.update(&ctx), Some(Navigation::Focus("decky-host-reconnect"))));
        assert_eq!(host.recoverable_focus(), Some("decky-host-reconnect"));
        assert!(host.update(&ctx).is_none());
        assert!(host.explicit_reconnect(false).is_none());
        assert!(matches!(host.explicit_reconnect(true), Some(Navigation::Reconnect)));
        assert!(host.explicit_reconnect(true).is_none());
    }

    #[test]
    fn w53_decky_full_notice_queue_preserves_terminal_session_reason() {
        use super::super::loader::Failure;
        let ctx = egui::Context::default();
        let (mut host, _test_notices, actions) = harness();
        let (send, events, terminal) = host_notice_channel();
        host.events = events;
        host.pointer = Some(touch::Contact::new([10, 10], Rect::EVERYTHING));
        let old_frames = host.frames.clone();
        for _ in 0..HOST_NOTICE_CAPACITY {
            assert!(send.try_send(Notice::Ask(Review::bridge(
                9, Instant::now() + Duration::from_secs(5), false, "", false,
            ))).is_ok());
        }
        assert!(matches!(send.try_send(Notice::Warning(false)), Err(mpsc::error::TrySendError::Full(_))));
        let _ = terminal.send(Notice::Failure(Fault::Loader(Failure::Session)));
        drop(send);

        assert!(host.update(&ctx).is_none());
        assert_eq!(host.failure, Some(Fault::Loader(Failure::Session)));
        assert!(host.recoverable_focus().is_none() && host.explicit_reconnect(true).is_none());
        assert!(host.reviews.is_empty() && host.pointer.is_none());
        assert!(actions.is_closed() && actions.is_empty());
        assert!(host.pending_notices.is_empty());
        assert!(!Arc::ptr_eq(&host.frames, &old_frames));
        let (mut replacement, _notices, _actions) = harness();
        *old_frames.lock().unwrap() = Some(PaintFrame::new(ColorImage::filled([2, 2], Color32::BLACK), 0));
        assert!(replacement.update(&ctx).is_none());
        assert!(replacement.image.is_none() && replacement.failure.is_none());
    }

    #[test]
    fn plugin_failure_discards_pending_reviews_and_invalidates_inflight_saves() {
        // A loader failure (for example the plugin being unloaded while the
        // view is open) must drop every pending request rather than leave a
        // sheet that can still approve something for a dead plugin.
        let (mut h, events, _input) = harness();
        let ctx = egui::Context::default();
        for id in 1..=3 {
            assert!(
                events
                    .try_send(Notice::Ask(Review {
                        id,
                        method: "set_fan".into(),
                        args: "[50]".into(),
                        until: Instant::now() + Duration::from_secs(30),
                        persistent: true,
                        kind: ReviewKind::Request,
                    }))
                    .is_ok()
            );
        }
        assert!(matches!(h.update(&ctx), Some(Navigation::Focus("decky-deny"))));
        assert_eq!(h.reviews.len(), 3);
        assert!(events.try_send(Notice::Failure(Fault::Renderer)).is_ok());
        assert!(matches!(h.update(&ctx), Some(Navigation::Focus("decky-host-reconnect"))));
        assert!(h.update(&ctx).is_none(), "renderer failure focus is handed off exactly once");
        assert!(h.failure.is_some());
        assert!(h.reviews.is_empty());
        assert!(events.is_closed());
        // No consent can be emitted after the failure.
        assert!(!h.input(Press::B));
        assert!(!h.input(Press::A));
    }

    #[test]
    fn wave12_socket_warning_clears_only_on_bridge_authorization() {
        for (status, should_clear) in [
            (BridgeStatus::AuthorizedOnce, true), (BridgeStatus::AuthorizedSaved, true),
            (BridgeStatus::Denied, false), (BridgeStatus::Revoked, false),
            (BridgeStatus::Disconnected, false), (BridgeStatus::BackendUnavailable, false),
        ] {
            let (mut host, events, _actions) = harness();
            let ctx = egui::Context::default();
            assert!(events.try_send(Notice::Warning(true)).is_ok());
            let _ = host.update(&ctx);
            assert!(host.socket_warning);
            assert!(events.try_send(Notice::Bridge(status)).is_ok());
            let _ = host.update(&ctx);
            assert_eq!(host.socket_warning, !should_clear);
            assert!(host.warning); // A bridge status cannot clear unrelated warnings.
            assert_eq!(host.bridge, Some(status));
        }
    }

    #[test]
    fn declared_bridge_off_shows_a_boundary_not_a_grant_or_verification_failure() {
        let (mut host, events, _actions) = harness();
        assert!(events.try_send(Notice::DeclaredBridgeOff).is_ok());
        let _ = host.update(&egui::Context::default());
        assert!(host.socket_warning);
        assert_eq!(host.bridge, None);
        assert!(host.reviews.is_empty());
    }

    #[test]
    fn local_bridge_review_is_read_only_and_defaults_to_deny() {
        let (mut h, events, mut input) = harness();
        let ctx = egui::Context::default();
        let review_id = super::super::local_bridge::REVIEW_ID;
        let until = Instant::now() + Duration::from_secs(30);
        let review = Review::bridge(review_id, until, false, "Synthetic read-only disclosure", false);
        assert!(events.try_send(Notice::Ask(review)).is_ok());
        // Deny is the default focus for a local bridge authorization too.
        assert!(matches!(h.update(&ctx), Some(Navigation::Focus("decky-deny"))));
        assert!(h.input(Press::B));
        let Ok(Action::Decide(id, allow)) = input.try_recv() else { panic!() };
        assert_eq!(id, review_id);
        assert!(!allow, "Back/Deny must never approve a local bridge");
        assert!(h.reviews.is_empty());

        // A native bridge status is a note, not a host failure.
        assert!(events.try_send(Notice::Bridge(BridgeStatus::BackendUnavailable)).is_ok());
        assert!(matches!(h.update(&ctx), Some(Navigation::Focus("decky-back"))));
        assert_eq!(h.bridge, Some(BridgeStatus::BackendUnavailable));
        assert!(h.failure.is_none() && h.save_failed.is_none());
        assert!(!bridge_text(BridgeStatus::BackendUnavailable).is_empty());
    }

    #[test]
    fn persistent_review_scrolls_third_choice_into_view_blocks_repeat_and_emits_remember() {
        use crate::bigpicture::focus::{Focus, Place, Scroller};
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let mut fonts = egui::FontDefinitions::default();
        let fallback = fonts.families[&egui::FontFamily::Proportional].clone();
        for font in [w::font(17.5), w::font_medium(17.5), w::font_semibold(20.5), w::font_bold(24.0)] {
            fonts.families.insert(font.family, fallback.clone());
        }
        ctx.set_fonts(fonts);

        let (mut h, events, mut input) = harness();
        let long_args = format!(r#"["{}"]"#, "x".repeat(480));
        for id in 1..=2 {
            assert!(
                events
                    .try_send(Notice::Ask(Review {
                        id,
                        method: "set_power_profile".into(),
                        args: long_args.clone(),
                        until: Instant::now() + Duration::from_secs(30),
                        persistent: true,
                        kind: ReviewKind::Request,
                    }))
                    .is_ok()
            );
        }
        assert!(matches!(h.update(&ctx), Some(Navigation::Focus("decky-deny"))));

        let viewport = Rect::from_min_size(pos2(0., 0.), vec2(500., 300.));
        let mut focus = Focus::default();
        focus.current = Some(qa_id("decky-deny"));
        let mut scroll = Scroller::default();
        let mut draw = |h: &mut Host,
                    focus: &mut Focus,
                    scroll: &mut Scroller,
                    dir: Option<Dir>,
                    press: bool,
                    extra: Vec<egui::Event>| {
            let mut height = 0.0_f32;
            let raw = egui::RawInput {
                screen_rect: Some(viewport),
                events: extra,
                ..Default::default()
            };
            let mut out = ctx.run_ui(raw, |ui| {
                focus.begin_drawer(ui, dir, press, |_| false, false);
                let top = viewport.top() - scroll.pos;
                let mut rows = DrawerRows {
                    ui,
                    theme: &Theme::default(),
                    focus,
                    clip: viewport,
                    span: viewport.x_range().shrink(20.),
                    y: top + 16.,
                    s: 1.,
                    active: true,
                    place: Place::Page,
                    open_style: true,
                };
                h.review_sheet(&mut rows, "PowerTools", "1.4.0", true);
                height = rows.y - top;
                let deny = qa_id("decky-deny");
                focus.end(&[deny], deny);
            });
            textures.finish(&mut out);
            scroll.follow_drawer(focus, viewport, false);
            scroll.clamp(height, viewport.height());
            scroll.pos = scroll.target;
            height
        };

        let height = draw(&mut h, &mut focus, &mut scroll, None, false, vec![]);
        assert!(height > viewport.height());
        assert_eq!(focus.current, Some(qa_id("decky-deny")));

        draw(&mut h, &mut focus, &mut scroll, Some(Dir::Down), false, vec![]);
        assert_eq!(focus.current, Some(qa_id("decky-allow").with(1_u64)));

        draw(&mut h, &mut focus, &mut scroll, Some(Dir::Down), false, vec![]);
        assert_eq!(focus.current, Some(qa_id("decky-remember").with(1_u64)));
        assert!(scroll.pos > 0.0);

        // Redraw at the scrolled position and verify the third choice is inside
        // the viewport and key-repeat Enter does not approve. egui 0.37 only
        // sets Key.repeat for a key already present in keys_down, so establish
        // the pressed state in one frame and send the repeat event in the next.
        let enter_down = egui::Event::Key {
            key: egui::Key::Enter,
            physical_key: Some(egui::Key::Enter),
            pressed: true,
            repeat: false,
            modifiers: egui::Modifiers::NONE,
        };
        draw(&mut h, &mut focus, &mut scroll, None, false, vec![enter_down]);
        assert!(input.try_recv().is_err());
        let repeat_enter = egui::Event::Key {
            key: egui::Key::Enter,
            physical_key: Some(egui::Key::Enter),
            pressed: true,
            repeat: true,
            modifiers: egui::Modifiers::NONE,
        };
        draw(&mut h, &mut focus, &mut scroll, None, true, vec![repeat_enter]);
        let (rect, _) = focus.focused().unwrap();
        assert!(viewport.contains_rect(rect));
        assert!(input.try_recv().is_err());

        // Release, then a clean press activates Always allow -> Action::Remember(1).
        let enter_up = egui::Event::Key {
            key: egui::Key::Enter,
            physical_key: Some(egui::Key::Enter),
            pressed: false,
            repeat: false,
            modifiers: egui::Modifiers::NONE,
        };
        draw(&mut h, &mut focus, &mut scroll, None, false, vec![enter_up]);
        assert!(input.try_recv().is_err());
        draw(&mut h, &mut focus, &mut scroll, None, true, vec![]);
        assert!(matches!(input.try_recv(), Ok(Action::Remember(1))));
        assert!(input.try_recv().is_err());

        // A queued second review blocks same-batch input and resets focus to Deny.
        assert!(h.input(Press::A));
        assert!(input.try_recv().is_err());
        assert!(matches!(h.update(&ctx), Some(Navigation::Focus("decky-deny"))));
        assert_eq!(h.focused_review, Some(2));
    }

    #[test]
    fn non_persistent_and_save_failed_behave_safely() {
        use crate::bigpicture::focus::{Focus, Place};
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let mut fonts = egui::FontDefinitions::default();
        let fallback = fonts.families[&egui::FontFamily::Proportional].clone();
        for font in [w::font(17.5), w::font_medium(17.5), w::font_semibold(20.5), w::font_bold(24.0)] {
            fonts.families.insert(font.family, fallback.clone());
        }
        ctx.set_fonts(fonts);

        // A live non-persistent review hides Always allow; the handler also denies it.
        let (mut h, events, mut input) = harness();
        assert!(
            events
                .try_send(Notice::Ask(Review {
                    id: 1,
                    method: "set_fan".into(),
                    args: "[50]".into(),
                    until: Instant::now() + Duration::from_secs(30),
                    persistent: false,
                    kind: ReviewKind::Request,
                }))
                .is_ok()
        );
        assert!(matches!(h.update(&ctx), Some(Navigation::Focus("decky-deny"))));
        let viewport = Rect::from_min_size(pos2(0., 0.), vec2(500., 600.));
        let mut focus = Focus::default();
        focus.current = Some(qa_id("decky-deny"));
        let mut step = |h: &mut Host, focus: &mut Focus, dir: Option<Dir>| {
            let mut end_y = 0.0_f32;
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(viewport), ..Default::default() }, |ui| {
                focus.begin_drawer(ui, dir, false, |_| false, false);
                let mut rows = DrawerRows {
                    ui,
                    theme: &Theme::default(),
                    focus,
                    clip: viewport,
                    span: viewport.x_range().shrink(20.),
                    y: 16.,
                    s: 1.,
                    active: true,
                    place: Place::Page,
                    open_style: true,
                };
                h.review_sheet(&mut rows, "FanControl", "1.0.0", false);
                end_y = rows.y;
                let deny = qa_id("decky-deny");
                focus.end(&[deny], deny);
            });
            textures.finish(&mut out);
            end_y
        };
        let y_before_save_failed = step(&mut h, &mut focus, None);
        step(&mut h, &mut focus, Some(Dir::Down));
        assert_eq!(focus.current, Some(qa_id("decky-allow").with(1_u64)));
        step(&mut h, &mut focus, Some(Dir::Down));
        assert_eq!(focus.current, Some(qa_id("decky-allow").with(1_u64)));

        // Notice::SaveFailed(id) marks that request failed without failing the host
        // and renders a visible note for it.
        assert!(events.try_send(Notice::SaveFailed(1)).is_ok());
        assert!(h.update(&ctx).is_none());
        assert_eq!(h.save_failed, Some(1));
        assert!(h.failure.is_none());
        let y_after_save_failed = step(&mut h, &mut focus, None);
        assert!(y_after_save_failed > y_before_save_failed);

        h.respond_to_review(1, ReviewDecision::Remember, Instant::now());
        assert!(matches!(input.try_recv(), Ok(Action::Decide(1, false))));
    }

    #[test]
    fn affirmative_gestures_send_only_before_the_review_deadline() {
        let ctx = egui::Context::default();
        let deadline = Instant::now() + Duration::from_secs(30);
        let delta = Duration::from_millis(1);
        for decision in [ReviewDecision::Allow, ReviewDecision::Remember, ReviewDecision::TrustSession] {
            for now in [deadline - delta, deadline, deadline + delta] {
                let (mut h, events, mut input) = harness();
                h.plugin_name = "Armada Control".into();
                h.plugin_version = Some("0.1.0".into());
                for (id, method, until) in [
                    (20, "get_installed_games", deadline),
                    (5, "get_compat_applied", deadline + Duration::from_secs(1)),
                ] {
                    assert!(events.try_send(Notice::Ask(Review {
                        id, method: method.into(), args: "[]".into(), until, persistent: true,
                        kind: ReviewKind::SessionEligible,
                    })).is_ok());
                }
                assert!(matches!(h.update(&ctx), Some(Navigation::Focus("decky-deny"))));
                let old_sweep = (now != deadline).then(|| (deadline + Duration::from_secs(1), vec![5]));
                h.session_sweep = old_sweep.clone();
                h.gesture = Some(now);
                h.respond_to_review(20, decision, now);

                assert!(h.gesture.is_none());
                assert_eq!(h.focused_review, Some(20));
                assert_eq!(h.reviews.front().map(|r| r.id), Some(5));
                if now < deadline {
                    assert!(matches!((decision, input.try_recv()),
                        (ReviewDecision::Allow, Ok(Action::Decide(20, true)))
                        | (ReviewDecision::Remember, Ok(Action::Remember(20)))
                        | (ReviewDecision::TrustSession, Ok(Action::TrustSession(20)))));
                    let expected_sweep = if matches!(decision, ReviewDecision::TrustSession) {
                        Some((now + Duration::from_millis(800), vec![5]))
                    } else {
                        old_sweep
                    };
                    assert_eq!(h.session_sweep, expected_sweep);
                } else {
                    // With no outbound action, no setter, persistence or grant
                    // modification can be triggered by the expired gesture.
                    assert_eq!(h.session_sweep, old_sweep);
                }
                assert!(matches!(input.try_recv(), Err(mpsc::error::TryRecvError::Empty)));
            }
        }
    }

    #[test]
    fn expired_always_allow_does_not_deny_or_activate_another_review() {
        let (mut h, events, mut input) = harness();
        let ctx = egui::Context::default();
        let deadline = Instant::now() + Duration::from_secs(30);
        let delta = Duration::from_millis(1);
        // Deliberately use unrelated IDs and deadline order. Only the review
        // that owned the gesture may be dismissed.
        for (id, until) in [(30, deadline), (2, deadline + delta), (50, deadline - delta)] {
            assert!(events.try_send(Notice::Ask(Review {
                id, method: "set_fan".into(), args: "[60]".into(), until, persistent: true,
                kind: ReviewKind::Request,
            })).is_ok());
        }
        assert!(matches!(h.update(&ctx), Some(Navigation::Focus("decky-deny"))));
        h.respond_to_review(30, ReviewDecision::Remember, deadline);
        assert_eq!(h.focused_review, Some(30));
        assert!(h.input(Press::A));
        assert!(h.input(Press::B));
        assert!(input.try_recv().is_err());
        assert_eq!(h.reviews.iter().map(|r| r.id).collect::<Vec<_>>(), vec![2, 50]);

        assert!(events.try_send(Notice::Expired(30)).is_ok());
        assert!(events.try_send(Notice::Expired(30)).is_ok());
        assert!(matches!(h.update(&ctx), Some(Navigation::Focus("decky-deny"))));
        assert_eq!(h.focused_review, Some(2));
        for decision in [ReviewDecision::Allow, ReviewDecision::Remember, ReviewDecision::TrustSession] {
            h.respond_to_review(30, decision, deadline);
        }
        assert!(input.try_recv().is_err());
        assert_eq!(h.reviews.front().map(|r| r.id), Some(2));
        h.respond_to_review(2, ReviewDecision::Allow, deadline);
        assert!(matches!(input.try_recv(), Ok(Action::Decide(2, true))));
        assert_eq!(h.reviews.front().map(|r| r.id), Some(50));
    }

    #[test]
    fn explicit_deny_and_back_still_refuse_an_expired_review() {
        for back in [false, true] {
            let (mut h, events, mut input) = harness();
            let now = Instant::now();
            assert!(events.try_send(Notice::Ask(Review {
                id: 1, method: "set_fan".into(), args: "[60]".into(), until: now,
                persistent: true, kind: ReviewKind::Request,
            })).is_ok());
            assert!(matches!(h.update(&egui::Context::default()), Some(Navigation::Focus("decky-deny"))));
            if back {
                assert!(h.input(Press::B));
            } else {
                h.respond_to_review(1, ReviewDecision::Deny, now);
            }
            assert!(matches!(input.try_recv(), Ok(Action::Decide(1, false))));
            assert!(input.try_recv().is_err() && h.reviews.is_empty());
        }
    }

    #[test]
    fn local_bridge_keeps_its_separate_expired_decision_behavior() {
        let (mut h, events, mut input) = harness();
        let id = super::super::local_bridge::REVIEW_ID;
        let deadline = Instant::now() + Duration::from_secs(30);
        for decision in [ReviewDecision::Allow, ReviewDecision::Remember] {
            let review = Review::bridge(id, deadline, true, "Synthetic read-only disclosure", false);
            assert!(events.try_send(Notice::Ask(review)).is_ok());
            let _ = h.update(&egui::Context::default());
            h.respond_to_review(id, decision, deadline);
            assert!(matches!(input.try_recv(), Ok(Action::Decide(got, false)) if got == id));
            assert!(input.try_recv().is_err() && h.reviews.is_empty());
        }
    }

    #[test]
    fn p09b_10_report_preview_defaults_to_cancel_and_never_allows_remember() {
        let ctx = egui::Context::default();
        let (mut h, events, mut input) = harness();
        let review = Review {
            id: 42,
            method: "upload_diagnostic_report".into(),
            args: r#"[{"path":"/home/[REDACTED_USER]/vela.log","ip":"[REDACTED_IP]"}]"#.into(),
            until: Instant::now() + Duration::from_secs(30),
            persistent: false,
            kind: ReviewKind::ReportPreview {
                summary: super::super::redaction::RedactionSummary {
                    urls_and_secrets: 1,
                    users_and_paths: 1,
                    ip_addresses: 1,
                    steam_ids: 1,
                },
            },
        };
        assert!(events.try_send(Notice::Ask(review)).is_ok());
        // Default focus is always the Cancel/Deny button.
        assert!(matches!(h.update(&ctx), Some(Navigation::Focus("decky-deny"))));
        // Pressing B immediately cancels without sending the report.
        assert!(h.input(Press::B));
        assert!(matches!(input.try_recv(), Ok(Action::Decide(42, false))));
        assert!(h.reviews.is_empty());

        // A live report preview cannot be remembered even if invoked directly.
        assert!(
            events
                .try_send(Notice::Ask(Review {
                    id: 43,
                    method: "send_diagnostics".into(),
                    args: r#"["[REDACTED_STEAMID]"]"#.into(),
                    until: Instant::now() + Duration::from_secs(30),
                    persistent: false,
                    kind: ReviewKind::ReportPreview {
                        summary: super::super::redaction::RedactionSummary::default(),
                    },
                }))
                .is_ok()
        );
        assert!(matches!(h.update(&ctx), Some(Navigation::Focus("decky-deny"))));
        h.respond_to_review(43, ReviewDecision::Remember, Instant::now());
        assert!(matches!(input.try_recv(), Ok(Action::Decide(43, false))));
    }

    #[test]
    fn clean_teardown_on_close_error_and_back_releases_channels_frames_and_reviews() {
        let ctx = egui::Context::default();

        // 1. Notice::Back immediately tears down channels, buffered frames, reviews, and bridge state.
        let (mut h, events, input) = harness();
        *h.frames.lock().unwrap() = Some(PaintFrame::new(ColorImage::filled([2, 2], Color32::WHITE), 0));
        h.bridge = Some(BridgeStatus::AuthorizedOnce);
        h.save_failed = Some(7);
        h.pointer = Some(touch::Contact::new([10, 10], Rect::EVERYTHING));
        h.gesture = Some(Instant::now());
        assert!(
            events
                .try_send(Notice::Ask(Review {
                    id: 1,
                    method: "set_mode".into(),
                    args: "[]".into(),
                    until: Instant::now() + Duration::from_secs(30),
                    persistent: false,
                    kind: ReviewKind::Request,
                }))
                .is_ok()
        );
        assert!(events.try_send(Notice::Back).is_ok());
        assert!(matches!(h.update(&ctx), Some(Navigation::Back)));
        assert!(events.is_closed());
        assert!(input.is_closed());
        assert!(input.is_empty());
        assert!(h.frames.lock().unwrap().is_none());
        assert!(h.reviews.is_empty());
        assert!(h.focused_review.is_none());
        assert!(h.save_failed.is_none());
        assert!(h.bridge.is_none());
        assert!(h.pointer.is_none());
        assert!(h.gesture.is_none());

        // 2. Dropping Host cleanly tears down all channels and buffered frames without sending actions.
        let (h2, events2, input2) = harness();
        let frames2 = h2.frames.clone();
        *frames2.lock().unwrap() = Some(PaintFrame::new(ColorImage::filled([2, 2], Color32::BLACK), 0));
        drop(h2);
        assert!(events2.is_closed());
        assert!(input2.is_closed());
        assert!(input2.is_empty());
        assert!(frames2.lock().unwrap().is_none());
    }

    #[test]
    fn w52_decky_terminal_batch_revokes_without_posting_late_review_or_keyboard_input(){
        use super::super::{
            HostPrelude, Panel, SectionState,
            inventory::Status,
            loader::Failure,
            native_modal::{CANCEL_BUTTON_KEY, NativeModalKind, NativeModalOutcome},
        };
        use crate::bigpicture::focus::{Focus, Place};

        struct MemoryNavSink {
            actions: Vec<extensions::Action>,
        }
        impl UiActionSink for MemoryNavSink {
            fn push_action(&mut self, action: extensions::Action) {
                self.actions.push(action);
            }
            fn run_game(&mut self, appid: u32) {
                panic!("regression fixture must never run a real game ({appid})");
            }
            fn loopback_env(&mut self) -> (tokio::runtime::Handle, f32) {
                panic!("regression fixture must never open a loopback webview");
            }
            fn open_external_browser(&mut self, target: &str) -> bool {
                panic!("regression fixture must never open an external browser ({target})");
            }
        }
        fn nav_sentinels<'a>(actions: &'a [extensions::Action]) -> Vec<(&'a str, Option<&'a str>)> {
            actions
                .iter()
                .map(|action| match action {
                    extensions::Action::Navigate { page, arg } => (page.as_str(), arg.as_deref()),
                    other => panic!("unexpected non-navigation action: {other:?}"),
                })
                .collect()
        }
        let attach_ui = |host: &mut Host, ctx: &egui::Context| {
            host.ctx = ctx.clone();
            let (tx, rx) = mpsc::channel(8);
            host.ui_actions = rx;
            tx
        };
        let queue_memory_nav = |tx: &mpsc::Sender<HostUiAction>, appid: u32| {
            assert!(tx.try_send(HostUiAction::NavigateApp { appid }).is_ok());
            assert!(tx.try_send(HostUiAction::NavigateExternalUrl {
                url: "https://steamcommunity.com/market/".into(),
            }).is_ok());
        };
        let ctx=egui::Context::default();
        let mut fonts=egui::FontDefinitions::default();
        let fallback=fonts.families[&egui::FontFamily::Proportional].clone();
        for font in [w::font(18.0),w::font_medium(17.5),w::font_semibold(20.5),w::font_bold(24.0)]{
            fonts.families.insert(font.family,fallback.clone());
        }
        ctx.set_fonts(fonts);
        let ask=||Notice::Ask(Review{id:23,method:"synthetic".into(),args:"[]".into(),
            until:Instant::now()+Duration::from_secs(5),persistent:false,kind:ReviewKind::Request});
        for failure in [false,true]{
            let (mut h,events,input)=harness();
            let ui_tx=attach_ui(&mut h,&ctx);
            h.fixture=false;
            h.pointer=Some(touch::Contact::new([10,10],Rect::EVERYTHING));
            h.gesture=Some(Instant::now());
            h.bridge=Some(BridgeStatus::AuthorizedOnce);
            h.focused_review=Some(11);
            *h.frames.lock().unwrap()=Some(PaintFrame::new(ColorImage::filled([2,2],Color32::WHITE), 0));
            // Queue native navigation, launch, and loopback subview requests
            // before the terminal notice; none may execute on a dead host.
            queue_memory_nav(&ui_tx,570);
            assert!(ui_tx.try_send(HostUiAction::RunGame{appid:570}).is_ok());
            assert!(ui_tx.try_send(HostUiAction::NavigateExternalUrl{
                url:"http://127.0.0.1:9090/ui/yacd/".into(),
            }).is_ok());
            // A telemetry/launch-option preflight may already have staged
            // the Ask before the renderer posts its terminal notice.
            h.pending_notices.push_back(ask());
            assert!(events.try_send(Notice::Keyboard(json!({"id":99,"value":"fixture"}))).is_ok());
            let terminal=if failure{Notice::Failure(Fault::Renderer)}else{Notice::Back};
            let later=if failure{Notice::Back}else{Notice::Failure(Fault::Renderer)};
            assert!(events.try_send(terminal).is_ok());
            assert!(events.try_send(later).is_ok());
            let mut sink=MemoryNavSink{actions:Vec::new()};
            assert!(!h.drain_queued_ui_actions(&mut sink));
            assert!(sink.actions.is_empty()&&h.loopback_view.is_none()&&ui_tx.is_closed());
            let nav=h.update(&ctx);
            if failure{
                assert!(matches!(nav,Some(Navigation::Focus(super::super::HOST_RECONNECT_FOCUS))));
                assert_eq!(h.failure,Some(Fault::Renderer));
            }else{
                assert!(matches!(nav,Some(Navigation::Back)));
                assert!(h.failure.is_none());
            }
            assert!(input.is_closed()&&input.is_empty()&&events.is_closed()&&ui_tx.is_closed());
            assert!(h.pending_notices.is_empty()&&h.reviews.is_empty()&&h.focused_review.is_none());
            assert!(h.bridge.is_none()&&h.pointer.is_none()&&h.gesture.is_none()&&!h.editing());
            assert!(h.frames.lock().unwrap().is_none()&&h.image.is_none());
            assert!(h.actions.is_none());
            // Re-polling a retired host never replays navigation or reclassifies Back as Renderer.
            assert!(!h.drain_queued_ui_actions(&mut sink));
            assert!(h.update(&ctx).is_none());
            assert!(sink.actions.is_empty());
            if !failure{assert!(h.failure.is_none());}
        }
        // Live Ask is still an immediate pointer-cancel and a real review.
        let (mut live,events,mut input)=harness();
        live.pointer=Some(touch::Contact::new([10,10],Rect::EVERYTHING));
        assert!(events.try_send(ask()).is_ok());
        assert!(matches!(live.update(&ctx),Some(Navigation::Focus("decky-deny"))));
        assert!(matches!(input.try_recv(),Ok(Action::Page(value))
            if value["action"]=="pointer"&&value["data"]["kind"]=="cancel"));
        assert!(input.is_empty()&&!input.is_closed());
        assert_eq!(live.focused_review,Some(23));
        assert!(live.pointer.is_none());
        // A disconnected renderer with a last Ask and queued UI actions cannot post a reply or navigate.
        let (mut closed,events,input)=harness();
        let closed_ui=attach_ui(&mut closed,&ctx);
        closed.pointer=Some(touch::Contact::new([10,10],Rect::EVERYTHING));
        queue_memory_nav(&closed_ui,400);
        assert!(events.try_send(ask()).is_ok());
        drop(events);
        let mut sink=MemoryNavSink{actions:Vec::new()};
        assert!(!closed.drain_queued_ui_actions(&mut sink));
        assert!(sink.actions.is_empty()&&closed_ui.is_closed());
        assert!(matches!(closed.update(&ctx),Some(Navigation::Focus(super::super::HOST_RECONNECT_FOCUS))));
        assert_eq!(closed.failure,Some(Fault::Renderer));
        assert!(input.is_closed()&&input.is_empty()&&closed.reviews.is_empty());
        // An explicit Back posted just before the renderer drops its sender
        // remains an ordinary Back rather than a disguised Renderer error,
        // and discards queued native navigation from the ended view.
        let (mut back,events,input)=harness();
        let back_ui=attach_ui(&mut back,&ctx);
        back.pointer=Some(touch::Contact::new([10,10],Rect::EVERYTHING));
        queue_memory_nav(&back_ui,440);
        assert!(events.try_send(ask()).is_ok());
        assert!(events.try_send(Notice::Back).is_ok());
        drop(events);
        assert!(!back.drain_queued_ui_actions(&mut sink));
        assert!(sink.actions.is_empty()&&back_ui.is_closed());
        assert!(matches!(back.update(&ctx),Some(Navigation::Back)));
        assert!(back.failure.is_none()&&input.is_closed()&&input.is_empty());

        // Panel/Host dual-queue regression using in-memory navigation sentinels only.
        let viewport=Rect::from_min_size(pos2(0.0,0.0),vec2(420.0,640.0));
        let make_plugin=|name:&str,version:&str| Plugin{
            name:name.into(),version:Some(version.into()),api_version:Some(1),
            root:false,status:Status::Loaded,loaded_version:Some(version.into()),
        };
        let modal_kind=|| NativeModalKind::DeckyBackendCall{
            plugin_name:"Fixture".into(),route:"fixture/test".into(),args_preview:String::new(),
        };
        let mut textures = crate::test_textures::FrameTextures::default();
        let mut step_panel=|panel:&mut Panel,plugin:&Plugin,sink:&mut MemoryNavSink|->HostPrelude{
            let mut focus=Focus::default();
            let mut prelude=HostPrelude::Return(None);
            let mut once=true;
            let mut out = ctx.run_ui(egui::RawInput{screen_rect:Some(viewport),focused:true,..Default::default()},|ui|{
                if !std::mem::take(&mut once){return;}
                let mut rows=DrawerRows{
                    ui,theme:&Theme::default(),focus:&mut focus,clip:viewport,
                    span:viewport.x_range().shrink(16.0),y:8.0,s:1.0,active:true,
                    place:Place::Page,open_style:true,
                };
                prelude=panel.prepare_host_frame_for_test(
                    &mut rows,plugin,false,false,sink,|h,sink|{let _=h.drain_queued_ui_actions(sink);},
                );
            });
            textures.finish(&mut out);
            prelude
        };

        // 1. Panel queue + Failure (Renderer, recoverable Loader::Busy, and closed channel),
        //    including while a native modal is active so its early return cannot mask teardown.
        for (with_modal,case) in [(false,0u8),(true,0),(true,1),(true,2)]{
            let plugin=make_plugin("PluginA","1.0.0");
            let (mut host,events,input)=harness();
            let ui_tx=attach_ui(&mut host,&ctx);
            host.plugin_name.clone_from(&plugin.name);
            host.plugin_version.clone_from(&plugin.version);
            queue_memory_nav(&ui_tx,570);
            let mut panel=Panel::default();
            let mut section=SectionState::default();
            panel.enter_plugin(None,&mut section);
            let mut modal_rx=if with_modal{
                assert!(panel.native_modals.bind_view(11));
                Some(panel.native_modals.request(11,modal_kind()).unwrap())
            }else{None};
            panel.host=Some(host);
            let mut events=Some(events);
            match case{
                0=>assert!(events.as_ref().unwrap().try_send(Notice::Failure(Fault::Renderer)).is_ok()),
                1=>assert!(events.as_ref().unwrap().try_send(Notice::Failure(Fault::Loader(Failure::Busy))).is_ok()),
                _=>{events=None;}
            }
            let mut sink=MemoryNavSink{actions:Vec::new()};
            let prelude=step_panel(&mut panel,&plugin,&mut sink);
            assert!(matches!(prelude,HostPrelude::Return(Some(Navigation::Focus(super::super::HOST_RECONNECT_FOCUS)))));
            assert!(sink.actions.is_empty()&&ui_tx.is_closed()&&input.is_closed()&&input.is_empty());
            if let Some(events)=&events{assert!(events.is_closed());}
            assert!(!panel.native_modals.has_active());
            if let Some(rx)=modal_rx.as_mut(){
                assert_eq!(rx.try_recv().ok(),Some(NativeModalOutcome::Cancelled));
            }
            let expected_fault=if case==1{Fault::Loader(Failure::Busy)}else{Fault::Renderer};
            assert_eq!(panel.host.as_ref().unwrap().failure,Some(expected_fault));
            // Subsequent frame paints the failure state without replaying Focus or queued actions.
            assert!(matches!(step_panel(&mut panel,&plugin,&mut sink),HostPrelude::PaintFailed));
            assert!(sink.actions.is_empty());
        }

        // 2. Panel queue + Back (with and without active native modal) and identity mismatch.
        for (with_modal,mismatch) in [(false,false),(true,false),(true,true)]{
            let plugin=make_plugin("PluginA","1.0.0");
            let other=make_plugin("PluginB","1.0.0");
            let (mut host,events,input)=harness();
            let ui_tx=attach_ui(&mut host,&ctx);
            host.plugin_name.clone_from(&plugin.name);
            host.plugin_version.clone_from(&plugin.version);
            queue_memory_nav(&ui_tx,730);
            let mut panel=Panel::default();
            let mut section=SectionState::default();
            panel.enter_plugin(None,&mut section);
            let mut modal_rx=if with_modal{
                assert!(panel.native_modals.bind_view(12));
                Some(panel.native_modals.request(12,modal_kind()).unwrap())
            }else{None};
            panel.host=Some(host);
            if !mismatch{
                assert!(events.try_send(Notice::Back).is_ok());
            }
            let mut sink=MemoryNavSink{actions:Vec::new()};
            let target=if mismatch{&other}else{&plugin};
            assert!(matches!(step_panel(&mut panel,target,&mut sink),HostPrelude::Return(Some(Navigation::Back))));
            assert!(sink.actions.is_empty()&&ui_tx.is_closed()&&events.is_closed()&&input.is_closed()&&input.is_empty());
            assert!(panel.host.as_ref().unwrap().failure.is_none());
            assert!(!panel.native_modals.has_active());
            if let Some(rx)=modal_rx.as_mut(){
                assert_eq!(rx.try_recv().ok(),Some(NativeModalOutcome::Cancelled));
            }
            panel.navigate(Navigation::Back,&mut section);
            assert!(panel.host.is_none()&&panel.detail.is_none());
        }

        // 3. Quiet normal active page preserves authorization, FIFO order, and zero replay;
        //    an active native modal pauses delivery without closing the live queue;
        //    retiring and reopening a new page isolates old senders and authorizes the replacement.
        let plugin_a=make_plugin("PluginA","1.0.0");
        let (mut host_a,events_a,input_a)=harness();
        let ui_tx_a=attach_ui(&mut host_a,&ctx);
        host_a.plugin_name.clone_from(&plugin_a.name);
        host_a.plugin_version.clone_from(&plugin_a.version);
        let mut panel=Panel::default();
        let mut section=SectionState::default();
        panel.enter_plugin(None,&mut section);
        panel.host=Some(host_a);

        let mut sink=MemoryNavSink{actions:Vec::new()};
        assert!(events_a.try_send(Notice::AlwaysRender(true)).is_ok());
        queue_memory_nav(&ui_tx_a,570);
        assert!(matches!(step_panel(&mut panel,&plugin_a,&mut sink),HostPrelude::PaintLive));
        assert_eq!(nav_sentinels(&sink.actions),vec![("library",Some("570")),("market",None)]);
        assert!(panel.host.as_ref().unwrap().always_render);
        assert!(!events_a.is_closed()&&!input_a.is_closed()&&!ui_tx_a.is_closed());
        assert!(panel.host.as_ref().unwrap().failure.is_none());

        // Second frame with no new actions never replays already accepted ones.
        sink.actions.clear();
        assert!(matches!(step_panel(&mut panel,&plugin_a,&mut sink),HostPrelude::PaintLive));
        assert!(sink.actions.is_empty());

        // Live native modal holds queued actions until the modal closes, then delivers in order.
        assert!(panel.native_modals.bind_view(21));
        let mut live_modal=panel.native_modals.request(21,modal_kind()).unwrap();
        assert!(ui_tx_a.try_send(HostUiAction::NavigateApp{appid:730}).is_ok());
        assert!(matches!(
            step_panel(&mut panel,&plugin_a,&mut sink),
            HostPrelude::Return(Some(Navigation::Focus(key))) if key==CANCEL_BUTTON_KEY
        ));
        assert!(sink.actions.is_empty()&&!ui_tx_a.is_closed()&&panel.native_modals.has_active());
        panel.native_modals.cancel_for_view(21);
        assert_eq!(live_modal.try_recv().ok(),Some(NativeModalOutcome::Cancelled));
        assert!(matches!(step_panel(&mut panel,&plugin_a,&mut sink),HostPrelude::PaintLive));
        assert_eq!(nav_sentinels(&sink.actions),vec![("library",Some("730"))]);
        sink.actions.clear();
        assert!(matches!(step_panel(&mut panel,&plugin_a,&mut sink),HostPrelude::PaintLive));
        assert!(sink.actions.is_empty());

        // Retire PluginA with a late queued sentinel + Back, then reopen PluginB.
        assert!(ui_tx_a.try_send(HostUiAction::NavigateApp{appid:999}).is_ok());
        assert!(events_a.try_send(Notice::Back).is_ok());
        assert!(matches!(step_panel(&mut panel,&plugin_a,&mut sink),HostPrelude::Return(Some(Navigation::Back))));
        assert!(sink.actions.is_empty()&&ui_tx_a.is_closed()&&events_a.is_closed()&&input_a.is_closed());
        panel.navigate(Navigation::Back,&mut section);
        assert!(panel.host.is_none()&&panel.detail.is_none());

        let plugin_b=make_plugin("PluginB","2.0.0");
        let (mut host_b,events_b,input_b)=harness();
        let ui_tx_b=attach_ui(&mut host_b,&ctx);
        host_b.plugin_name.clone_from(&plugin_b.name);
        host_b.plugin_version.clone_from(&plugin_b.version);
        panel.native_modals=Default::default();
        panel.enter_plugin(None,&mut section);
        panel.host=Some(host_b);

        // Old page channels cannot affect the reopened page.
        assert!(ui_tx_a.try_send(HostUiAction::NavigateApp{appid:888}).is_err());
        assert!(events_a.try_send(Notice::Back).is_err());
        queue_memory_nav(&ui_tx_b,1086940);
        assert!(matches!(step_panel(&mut panel,&plugin_b,&mut sink),HostPrelude::PaintLive));
        assert_eq!(nav_sentinels(&sink.actions),vec![("library",Some("1086940")),("market",None)]);
        assert!(!events_b.is_closed()&&!input_b.is_closed()&&!ui_tx_b.is_closed());
        sink.actions.clear();
        assert!(matches!(step_panel(&mut panel,&plugin_b,&mut sink),HostPrelude::PaintLive));
        assert!(sink.actions.is_empty());
    }

    #[test]
    fn m55g_same_plugin_reconnect_or_reload_keeps_fresh_native_routes_available() {
        #[derive(Default)]
        struct Sink {
            actions: Vec<extensions::Action>,
            failed_browser_offers: Vec<String>,
        }
        impl UiActionSink for Sink {
            fn push_action(&mut self, action: extensions::Action) {
                self.actions.push(action);
            }
            fn run_game(&mut self, _: u32) {
                panic!("this fixture must not launch a game");
            }
            fn loopback_env(&mut self) -> (tokio::runtime::Handle, f32) {
                panic!("this fixture must not open a webview");
            }
            fn open_external_browser(&mut self, target: &str) -> bool {
                self.failed_browser_offers.push(target.to_owned());
                false
            }
        }
        fn open_fixture(
            plugin: &Plugin,
            ctx: &egui::Context,
        ) -> (Host, mpsc::Sender<HostUiAction>, mpsc::Sender<Notice>) {
            let (mut host, events, _input) = harness();
            let (tx, rx) = mpsc::channel(8);
            host.plugin_name.clone_from(&plugin.name);
            host.plugin_version.clone_from(&plugin.version);
            host.ui_actions = rx;
            host.ctx = ctx.clone();
            (host, tx, events)
        }
        let plugin = |version: &str| Plugin {
            name: "Fixture".into(),
            version: Some(version.into()),
            api_version: Some(1),
            root: false,
            status: super::super::inventory::Status::Loaded,
            loaded_version: Some(version.into()),
        };
        let offer = |tx: &mpsc::Sender<HostUiAction>, url: &str| {
            tx.try_send(HostUiAction::NavigateExternalUrl { url: url.into() }).is_ok()
        };
        let ctx = egui::Context::default();
        for reload in [false, true] {
            let old_plugin = plugin("1");
            let next_plugin = plugin(if reload { "2" } else { "1" });
            let mut sink = Sink::default();
            let (mut old, old_ui, old_events) = open_fixture(&old_plugin, &ctx);
            assert!(offer(&old_ui, "https://example.invalid/docs"));
            assert!(old.drain_queued_ui_actions(&mut sink));
            assert_eq!(sink.failed_browser_offers, ["https://example.invalid/docs"]);
            assert!(matches!(sink.actions.as_slice(),
                [extensions::Action::Toast(msg)] if msg == t!("Not available in Aurora")));
            assert!(old.failure.is_none());
            sink.actions.clear();

            // An accepted action may still be queued when the old view retires.
            assert!(offer(&old_ui, "https://store.steampowered.com/app/11/"));
            if reload {
                assert!(matches!(old.take_terminal_navigation(&next_plugin),
                    Some(Some(Navigation::Back))));
            } else {
                assert!(old_events.try_send(Notice::Failure(Fault::Renderer)).is_ok());
                assert!(matches!(old.take_terminal_navigation(&old_plugin),
                    Some(Some(Navigation::Focus(super::super::HOST_RECONNECT_FOCUS)))));
                assert!(matches!(old.explicit_reconnect(true), Some(Navigation::Reconnect)));
                assert!(old.explicit_reconnect(true).is_none());
            }
            assert!(old_ui.is_closed() && old_events.is_closed());
            assert!(!old.drain_queued_ui_actions(&mut sink));
            assert!(!offer(&old_ui, "https://store.steampowered.com/app/22/"));
            assert!(sink.actions.is_empty());

            // A failed external offer must not make the next native route unavailable.
            let (mut fresh, fresh_ui, _fresh_events) = open_fixture(&next_plugin, &ctx);
            assert!(fresh.take_terminal_navigation(&next_plugin).is_none());
            assert!(offer(&fresh_ui, "https://example.invalid/new"));
            assert!(offer(&fresh_ui, "https://store.steampowered.com/app/570/"));
            assert!(fresh.drain_queued_ui_actions(&mut sink));
            assert!(matches!(sink.actions.as_slice(),
                [extensions::Action::Toast(msg), extensions::Action::Navigate { page, arg }]
                if msg == t!("Not available in Aurora")
                    && page == "store" && arg.as_deref() == Some("app:570")));
            assert_eq!(sink.failed_browser_offers,
                ["https://example.invalid/docs", "https://example.invalid/new"]);
            assert!(fresh.failure.is_none());
            sink.actions.clear();

            assert!(offer(&fresh_ui, "https://steamcommunity.com/market/"));
            assert!(fresh.drain_queued_ui_actions(&mut sink));
            assert!(matches!(sink.actions.as_slice(),
                [extensions::Action::Navigate { page, arg: None }] if page == "market"));
            sink.actions.clear();
            assert!(fresh.drain_queued_ui_actions(&mut sink));
            assert!(sink.actions.is_empty());
        }
    }

    #[test]
    fn w52_decky_teardown_detaches_a_busy_frame_mailbox_without_blocking(){
        let (mut h,events,input)=harness();
        let old=h.frames.clone();
        let mut held=old.lock().unwrap();
        *held=Some(PaintFrame::new(ColorImage::filled([2,2],Color32::WHITE), 0));
        // The actor owns the old lock; terminal host teardown never waits.
        h.teardown();
        assert!(!Arc::ptr_eq(&old,&h.frames));
        assert!(h.frames.lock().unwrap().is_none());
        // A late actor write is now isolated from the detached host.
        *held=Some(PaintFrame::new(ColorImage::filled([2,2],Color32::BLACK), 0));
        drop(held);
        assert!(h.frames.lock().unwrap().is_none());
        assert!(events.is_closed()&&input.is_closed()&&input.is_empty());
        assert!(h.image.is_none());
    }

    #[test]
    fn startup_timeout_fails_nonblocking_and_tears_down_cleanly() {
        let ctx = egui::Context::default();
        let (mut h, events, input) = harness();
        h.startup_timeout = Duration::ZERO;
        *h.frames.lock().unwrap() = None;

        assert!(matches!(h.update(&ctx), Some(Navigation::Focus(super::super::HOST_RECONNECT_FOCUS))));
        assert_eq!(h.failure, Some(Fault::Loader(super::super::loader::Failure::Timeout)));
        assert!(events.is_closed());
        assert!(input.is_closed() && input.is_empty());
        assert!(!h.input(Press::A));
        assert!(h.update(&ctx).is_none());
        assert!(matches!(h.explicit_reconnect(true), Some(Navigation::Reconnect)));
        assert!(h.explicit_reconnect(true).is_none());

        // Once a frame has been received, startup timeout never triggers spuriously.
        let (mut h2, events2, _input2) = harness();
        *h2.frames.lock().unwrap() = Some(PaintFrame::new(ColorImage::filled([2, 2], Color32::WHITE), 0));
        h2.startup_timeout = Duration::ZERO;
        assert!(h2.update(&ctx).is_none());
        assert!(h2.image.is_some());
        assert!(h2.failure.is_none());
        assert!(!events2.is_closed());
    }

    #[test]
    fn w52_decky_full_back_has_visible_recovery_and_never_replays() {
        let (mut host, _events, mut actions) = telemetry_host();
        fill_telemetry_queue(&mut host);
        assert!(host.input(Press::B), "a full page must keep B out of the native parent");
        assert_eq!(host.failure, None);
        assert!(host.back_pressure_notice(Instant::now()).is_some());
        assert!(host.back_pressure_notice(host.back_pressure_until.unwrap()).is_none());
        drain_telemetry_fixture_input(&mut actions, 8);
        assert!(matches!(actions.try_recv(), Err(mpsc::error::TryRecvError::Empty)));
        let ctx = host.ctx.clone();
        assert!(host.update(&ctx).is_none());
        assert!(matches!(actions.try_recv(), Err(mpsc::error::TryRecvError::Empty)), "drain and redraw are not a new press");
        assert!(host.input(Press::B));
        let Ok(Action::Page(accepted)) = actions.try_recv() else { panic!("missing new Back") };
        assert_eq!(accepted, json!({"action":"key","data":"back"}));
        assert!(matches!(actions.try_recv(), Err(mpsc::error::TryRecvError::Empty)));
        assert!(host.back_pressure_notice(Instant::now()).is_none());
    }

    #[test]
    fn w52_decky_full_back_never_targets_a_review_or_a_resumed_host() {
        let (mut host, events, mut actions) = telemetry_host();
        fill_telemetry_queue(&mut host);
        assert!(host.input(Press::B));
        drain_telemetry_fixture_input(&mut actions, 8);
        host.pause();
        host.resume_renderer();
        let Ok(Action::Page(hide)) = actions.try_recv() else { panic!("missing hide") };
        let Ok(Action::Page(show)) = actions.try_recv() else { panic!("missing show") };
        assert_eq!(hide, json!({"action":"visible","data":false}));
        assert_eq!(show, json!({"action":"visible","data":true}));
        assert!(host.back_pressure_notice(Instant::now()).is_none());
        assert!(matches!(actions.try_recv(), Err(mpsc::error::TryRecvError::Empty)));

        fill_telemetry_queue(&mut host);
        assert!(!host.input(Press::B), "pending fresh frame keeps Back native");
        drain_telemetry_fixture_input(&mut actions, 8);
        events.try_send(Notice::Ask(Review::bridge(8, Instant::now() + Duration::from_secs(30), false, "", false))).ok().expect("fake review delivery");
        let ctx = host.ctx.clone();
        assert!(matches!(host.update(&ctx), Some(Navigation::Focus("decky-deny"))));
        assert!(host.back_pressure_notice(Instant::now()).is_none());
        assert_eq!(host.reviews.front().map(|r| r.id), Some(8));
        assert!(matches!(actions.try_recv(), Err(mpsc::error::TryRecvError::Empty)));
    }

    #[test]
    fn w52_decky_closed_back_is_renderer_recovery_not_queue_pressure() {
        let (mut host, _events, actions) = telemetry_host();
        drop(actions);
        assert!(host.input(Press::B), "the failing renderer action is consumed only once");
        assert_eq!(host.failure, Some(Fault::Renderer));
        assert!(host.back_pressure_notice(Instant::now()).is_none());
        let ctx = host.ctx.clone();
        assert!(matches!(host.update(&ctx), Some(Navigation::Focus("decky-host-reconnect"))));
        assert!(host.update(&ctx).is_none());
    }

    #[test]
    fn backpressure_drops_transient_input_without_killing_plugin_while_closed_channel_fails() {
        let (mut h, events, mut input) = harness();
        // Fill the 8-slot channel completely.
        for _ in 0..8 {
            h.page("key", json!("down"));
        }
        assert!(h.failure.is_none());

        // Transient wheel/pointer/key events under backpressure are dropped without killing the host.
        h.wheel(120);
        h.page_best_effort("key", json!("up"));
        h.pointer = Some(touch::Contact::new([5, 5], Rect::EVERYTHING));
        h.cancel_touch();
        assert!(h.failure.is_none());
        assert!(!events.is_closed());

        // Drain and drop the receiver to simulate a dead runtime: next input or language sync fails closed.
        while input.try_recv().is_ok() {}
        drop(input);
        h.fixture = false;
        h.sync_language("english");
        assert_eq!(h.failure, Some(Fault::Renderer));
        assert!(events.is_closed());
        assert!(h.actions.is_none());
        assert!(matches!(h.update(&h.ctx.clone()), Some(Navigation::Focus("decky-host-reconnect"))));
        assert!(h.update(&h.ctx.clone()).is_none());
        assert!(!h.input(Press::A));
    }

    #[test]
    fn plugin_identity_mismatch_tears_down_immediately_with_zero_cross_plugin_bleed() {
        use crate::bigpicture::focus::{Focus, Place};
        use super::super::inventory::Status;

        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let (mut h, events, input) = harness();
        h.plugin_name = "PluginA".into();
        h.plugin_version = Some("1.0.0".into());
        *h.frames.lock().unwrap() = Some(PaintFrame::new(ColorImage::filled([2, 2], Color32::WHITE), 0));

        let other_plugin = Plugin {
            name: "PluginB".into(),
            version: Some("1.0.0".into()),
            api_version: Some(1),
            root: false,
            status: Status::Loaded,
            loaded_version: Some("1.0.0".into()),
        };

        let viewport = Rect::from_min_size(pos2(0., 0.), vec2(400., 320.));
        let mut focus = Focus::default();
        let mut nav = None;
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(viewport), ..Default::default() }, |ui| {
            let mut rows = DrawerRows {
                ui,
                theme: &Theme::default(),
                focus: &mut focus,
                clip: viewport,
                span: viewport.x_range(),
                y: 0.,
                s: 1.,
                active: true,
                place: Place::Page,
                open_style: true,
            };
            nav = h.show(&mut rows, &other_plugin);
        });
        textures.finish(&mut out);

        assert!(matches!(nav, Some(Navigation::Back)));
        assert!(events.is_closed());
        assert!(input.is_closed());
        assert!(h.frames.lock().unwrap().is_none());
        assert!(h.reviews.is_empty());
    }

    #[test]
    fn trust_session_sends_action_for_normal_plugin_and_denies_for_read_only_or_npu() {
        let (mut h, events, mut input) = harness();
        h.plugin_name = "Armada Control".into();
        h.plugin_version = Some("0.1.0".into());
        let ctx = egui::Context::default();
        assert!(
            events
                .try_send(Notice::Ask(Review {
                    id: 10,
                    method: "get_installed_games".into(),
                    args: "[]".into(),
                    until: Instant::now() + Duration::from_secs(30),
                    persistent: true,
                    kind: ReviewKind::SessionEligible,
                }))
                .is_ok()
        );
        let _ = h.update(&ctx);
        h.respond_to_review(10, ReviewDecision::TrustSession, Instant::now());
        assert!(matches!(input.try_recv(), Ok(Action::TrustSession(10))));

        // Strictly read-only / NPU plugin must never send TrustSession.
        let (mut npu, npu_events, mut npu_input) = harness();
        npu.plugin_name = super::super::context::ODIN3_NPU_POWER_PLUGIN.into();
        npu.read_only = true;
        assert!(
            npu_events
                .try_send(Notice::Ask(Review {
                    id: 11,
                    method: "set_npu_power_mode".into(),
                    args: "[]".into(),
                    until: Instant::now() + Duration::from_secs(30),
                    persistent: false,
                    kind: ReviewKind::Request,
                }))
                .is_ok()
        );
        let _ = npu.update(&ctx);
        npu.respond_to_review(11, ReviewDecision::TrustSession, Instant::now());
        assert!(matches!(npu_input.try_recv(), Ok(Action::Decide(11, false))));
    }

    #[test]
    fn armada_native_session_click_covers_only_reviewed_tabs_in_this_view() {
        use super::super::{grants, inventory::Status};
        let tmp = tempfile::tempdir().unwrap();
        let owner = 76561198000018008;
        let code = "a".repeat(64);
        let context = egui::Context::default();
        for (name, version, reads) in [
            ("Armada Control", "0.1.0", &[
                "get_installed_games", "get_compat_applied", "get_device_config",
                "get_controller_config", "get_profiles_config", "get_experimental_config",
                "get_about_config", "get_fans_state", "get_sleep_logs_status",
            ][..]),
            ("Armada Store", "0.2.0", &["get_catalog", "get_status"][..]),
        ] {
            let (mut host, notices, mut actions) = harness();
            host.plugin_name = name.into();
            host.plugin_version = Some(version.into());
            let plugin = Plugin { name: name.into(), version: Some(version.into()), api_version: Some(1),
                root: true, status: Status::Loaded, loaded_version: Some(version.into()) };
            let scope = grants::test_view_scope(tmp.path(), owner, &plugin, &code);
            let mut trust = grants::SessionGrants::new();
            // These are the actual scope and live-binding predicates that the
            // runtime checks for each owned Loader request, including queued ones.
            let replays = |trust: &grants::SessionGrants, m: &str, args: &[Value]| {
                scope.session_eligible(m, args) && trust.is_plugin_session_trusted(&scope, &plugin, &code, 1)
            };
            let ask = |id, method: &str, args: &str, kind| Review {
                id, method: method.into(), args: args.into(), until: Instant::now() + Duration::from_secs(30),
                persistent: false, kind,
            };
            assert!(reads.iter().all(|m| !replays(&trust, m, &[])));
            // Allow once does not create a view grant.
            notices.try_send(Notice::Ask(ask(1, reads[0], "[]", ReviewKind::SessionEligible))).ok().unwrap();
            let _ = host.update(&context);
            host.respond_to_review(1, ReviewDecision::Allow, Instant::now());
            assert!(matches!(actions.try_recv(), Ok(Action::Decide(1, true))));
            assert!(!replays(&trust, reads[1], &[]));

            // A second tab and a sensitive request are already waiting when the
            // owner makes one explicit native selection on the first read.
            for (id, method, kind) in [(2, reads[0], ReviewKind::SessionEligible),
                (3, reads[1], ReviewKind::SessionEligible), (4, "stop_ssh", ReviewKind::Request)] {
                notices.try_send(Notice::Ask(ask(id, method, "[]", kind))).ok().unwrap();
            }
            let _ = host.update(&context);
            host.respond_to_review(2, ReviewDecision::TrustSession, Instant::now());
            assert!(matches!(actions.try_recv(), Ok(Action::TrustSession(2))));
            assert!(trust.approve_plugin_session(&scope, &plugin, &code, 1));
            let (deadline, pending) = host.session_sweep.as_ref().unwrap();
            assert_eq!(pending.as_slice(), &[3]); // no sensitive ID in the presentation batch
            assert!(host.session_sweep_wait(*deadline - Duration::from_millis(1)).is_some());
            assert!(host.session_sweep_wait(*deadline).is_none()); // unacknowledged request returns
            assert_eq!(host.reviews.front().map(|r| r.id), Some(3)); // UI never removes it
            // Visit each page twice. An authorized read generates no new native
            // choice; neither its method prefix nor an object argument is enough.
            for _ in 0..2 {
                for &m in reads {
                    assert!(replays(&trust, m, &[]), "{name}: {m}");
                    for arg in [Value::Null, json!({}), json!(false)] {
                        assert!(!replays(&trust, m, &[arg]), "{name}: {m} with an argument");
                    }
                }
            }
            let other_plugin_read = if name == "Armada Control" { "get_catalog" } else { "get_fans_state" };
            if name == "Armada Control" {
                assert!(replays(&trust, "get_initial_config", &[]));
                assert!(!replays(&trust, "get_initial_config", &[json!({})]));
            } else {
                assert!(!replays(&trust, "get_initial_config", &[]));
            }
            for m in [other_plugin_read, "get_future_config", "set_companion_locked",
                "set_tdp", "stop_ssh", "clear_cache", "suspend", "switchToDesktop", "upgrade_core",
                "submit_report", "check_updates", "set_npu_profile", "set_npu_power_mode", "set_vela_service_enabled"] {
                assert!(!replays(&trust, m, &[]), "{name}: {m}");
                // Even a mislabelled UI notice must not offer a session button.
                assert!(!host.offers_session(&ask(9, m, "[]", ReviewKind::SessionEligible)));
            }
            assert!(!replays(&trust, "set_companion_locked", &[json!(true)]));
            assert!(!host.offers_session(&ask(9, reads[0], "[{}]", ReviewKind::SessionEligible)));
            assert!(!host.offers_session(&ask(9, reads[0], "[]", ReviewKind::Request)));
            notices.try_send(Notice::Expired(3)).ok().unwrap();
            let _ = host.update(&context);
            assert_eq!(host.reviews.front().map(|r| r.id), Some(4));
            assert!(host.session_sweep.is_none());
            // The sensitive front cannot obtain a session action.
            host.respond_to_review(4, ReviewDecision::TrustSession, Instant::now());
            assert!(matches!(actions.try_recv(), Ok(Action::Decide(4, false))));
            assert!(actions.try_recv().is_err());
            host.teardown();
            trust.clear(); // the runtime tears down with the native view
            assert!(reads.iter().all(|m| !replays(&trust, m, &[])));
            let reopened = grants::SessionGrants::new();
            assert!(reads.iter().all(|m| !replays(&reopened, m, &[])));
        }
        assert!(!tmp.path().join("decky-grants").exists());
    }

    #[test]
    fn always_render_pause_and_resume_toggle_page_visibility() {
        let (mut h, events, mut input) = harness();
        h.fixture = false;
        let ctx = egui::Context::default();
        assert!(!h.always_render());
        assert!(events.try_send(Notice::AlwaysRender(true)).is_ok());
        let _ = h.update(&ctx);
        assert!(h.always_render());

        h.pause();
        let Ok(Action::Page(v)) = input.try_recv() else { panic!("expected visible false") };
        assert_eq!(v, json!({"action": "visible", "data": false}));
        // Repeated pause is idempotent.
        h.pause();
        assert!(input.try_recv().is_err());

        h.resume();
        let Ok(Action::Page(v)) = input.try_recv() else { panic!("expected visible true") };
        assert_eq!(v, json!({"action": "visible", "data": true}));
        assert!(input.try_recv().is_err());
    }

    #[test]
    fn w52_decky_resume_retries_hide_then_show_before_fresh_input() {
        use crate::bigpicture::focus::{Focus, Place};
        use egui::{Event, PointerButton, RawInput};

        let (mut host, _events, _) = harness();
        let (tx, mut actions) = mpsc::channel(2);
        host.actions = Some(tx);
        let plugin = Plugin {
            name: "Fixture renderer that stays mounted — a very long control title".into(), version: Some("1".into()),
            api_version: Some(1), root: false, status: super::super::inventory::Status::Loaded,
            loaded_version: Some("1".into()),
        };
        host.plugin_name.clone_from(&plugin.name);
        host.plugin_version.clone_from(&plugin.version);
        let ctx = host.ctx.clone();
        let mut fonts = egui::FontDefinitions::default();
        let fallback = fonts.families[&egui::FontFamily::Proportional].clone();
        for font in [w::font(18.0), w::font_medium(18.0), w::font_semibold(18.0), w::font_bold(20.0)] {
            fonts.families.insert(font.family, fallback.clone());
        }
        ctx.set_fonts(fonts);
        ctx.data_mut(|d| d.insert_temp(egui::Id::unique("aurora_active_skin"),
            crate::bigpicture::steam_skin_switch::ActiveSkin::LegacyCompatibility));
        let mut textures = crate::test_textures::FrameTextures::default();
        let rect = Rect::from_min_size(pos2(0., 0.), vec2(400., 320.));
        host.image = Some(ctx.load_texture(
            "decky-resume-test",
            ColorImage::filled([1, 1], Color32::WHITE),
            TextureOptions::NEAREST,
        ));
        host.pointer = Some(touch::Contact::new([100, 100], rect));
        for fixture in [1, 2] {
            host.page("update", json!({"fixture": fixture}));
        }
        host.pause();
        host.resume();
        assert!(host.paused && host.hide_pending && host.failure.is_none());
        assert!(host.pointer.is_none());
        assert!(matches!(actions.try_recv(), Ok(Action::Page(v)) if v["data"]["fixture"] == 1));

        let button = |pressed| Event::PointerButton {
            button: PointerButton::Primary,
            pos: pos2(180., 160.),
            pressed,
            modifiers: Default::default(),
        };
        let mut paint = |host: &mut Host, events, active, probe| {
            let mut results = None;
            let mut nav = None;
            let mut focus = Focus::default();
            let mut out = ctx.run_ui(
                RawInput { screen_rect: Some(rect), events, ..Default::default() },
                |ui| {
                    focus.begin_drawer(ui, None, false, |_| false, false);
                    ui.set_clip_rect(rect);
                    nav = host.show(&mut DrawerRows {
                        ui, theme: &Theme::default(), focus: &mut focus,
                        clip: rect, span: rect.x_range(), y: 0., s: 1.,
                        active, place: Place::Page, open_style: true,
                    }, &plugin);
                    if probe {
                        results = Some([
                            host.input(Press::A), host.input(Press::Move(Dir::Down)),
                            host.input(Press::Scroll(1)), host.input(Press::B),
                            host.input(Press::QuickAccess),
                        ]);
                    }
                },
            );
            textures.finish(&mut out);
            assert!(nav.is_none());
            results
        };
        // There is now room for an action, but not permission to feed the
        // old/hidden plugin frame. Native system buttons still pass through.
        assert!(paint(&mut host, vec![button(false)], true, false).is_none());
        assert!(paint(&mut host, vec![button(true)], true, false).is_none());
        assert!(host.input(Press::A) && !host.input(Press::QuickAccess));
        assert!(!host.input(Press::B), "even a backpressured visibility handoff keeps Back native");
        assert!(host.pointer.is_none() && host.gesture.is_none());

        host.resume();
        assert!(host.paused && !host.hide_pending);
        assert!(matches!(actions.try_recv(), Ok(Action::Page(v)) if v["data"]["fixture"] == 2));
        assert!(matches!(actions.try_recv(), Ok(Action::Page(v)) if v == json!({"action":"visible","data":false})));
        host.resume();
        host.resume();
        assert!(!host.paused && host.failure.is_none());
        assert!(matches!(actions.try_recv(), Ok(Action::Page(v)) if v == json!({"action":"visible","data":true})));
        assert!(actions.try_recv().is_err());

        assert_eq!(host.visibility_epoch, 2);
        let mailbox = Arc::clone(&host.frames);
        let frame = |color, epoch| PaintFrame::new(
            ColorImage::filled([1, 1], color), epoch,
        );
        *mailbox.lock().unwrap() = Some(frame(Color32::GREEN, 0));
        assert_eq!(paint(&mut host, vec![button(false)], true, true),
            Some([true, true, true, false, false]));
        assert!(host.image_epoch.is_none() && host.resume_painted_frame.is_none());
        assert!(actions.try_recv().is_err());

        // Even a current frame in the mailbox is insufficient while the host
        // is inactive. The same white pixels then paint in the active visit.
        *mailbox.lock().unwrap() = Some(frame(Color32::WHITE, 2));
        assert!(paint(&mut host, vec![], false, false).is_none());
        assert_eq!(host.image_epoch, Some(2));
        assert!(host.resume_painted_frame.is_none());
        assert_eq!(paint(&mut host, vec![button(true), button(false)], true, true),
            Some([true, true, true, false, false]));
        assert!(host.resume_painted_frame.is_some());
        assert!(actions.try_recv().is_err(), "no edge on the reveal frame");

        assert!(paint(&mut host, vec![button(true), button(false)], true, false).is_none());
        for kind in ["down", "up"] {
            assert!(matches!(actions.try_recv(), Ok(Action::Page(v)) if v["data"]["kind"] == kind));
        }
        assert!(host.input(Press::A));
        assert!(matches!(actions.try_recv(), Ok(Action::Page(v)) if v == json!({"action":"key","data":"accept"})));
        assert!(host.input(Press::Move(Dir::Down)) && host.input(Press::Scroll(1)));
        assert!(matches!(actions.try_recv(), Ok(Action::Page(v)) if v == json!({"action":"key","data":"down"})));
        assert!(matches!(actions.try_recv(), Ok(Action::Page(v)) if v["action"] == "pointer" && v["data"]["kind"] == "wheel" && v["data"]["delta"] == 80));
        assert!(actions.try_recv().is_err());
    }

    #[test]
    fn w52_renderer_closed_channel_native_reconnect_is_explicit_one_shot() {
        use crate::bigpicture::{focus::{Focus, Place}, steam_skin_switch::ActiveSkin};
        use super::super::inventory::Status;
        use egui::{Event, Modifiers, PointerButton, RawInput};

        for skin in [ActiveSkin::SteamGameMode, ActiveSkin::LegacyCompatibility] {
            for pad in [true, false] {
                let ctx = egui::Context::default();
                let mut textures = crate::test_textures::FrameTextures::default();
                let mut fonts = egui::FontDefinitions::default();
                let fallback = fonts.families[&egui::FontFamily::Proportional].clone();
                for font in [w::font(17.5), w::font(18.0), w::font(23.0),
                    w::font_medium(13.5), w::font_medium(17.5), w::font_medium(18.0),
                    w::font_semibold(18.0), w::font_semibold(20.5), w::font_bold(20.0),
                    w::font_bold(24.0)] {
                    fonts.families.insert(font.family, fallback.clone());
                }
                ctx.set_fonts(fonts);
                ctx.data_mut(|d| d.insert_temp(egui::Id::unique("aurora_active_skin"), skin));
                let (mut host, notices, mut old_actions) = harness();
                host.ctx = ctx.clone();
                let plugin = Plugin { name:"Fixture".into(), version:Some("1.0".into()),
                    api_version:Some(1), root:false, status:Status::Loaded, loaded_version:Some("1.0".into()) };
                host.plugin_name.clone_from(&plugin.name);
                host.plugin_version.clone_from(&plugin.version);
                host.pointer = Some(touch::Contact::new([42, 20], Rect::EVERYTHING));
                host.gesture = Some(Instant::now());
                host.gesture_origin = Some(GestureOrigin::Touch);
                drop(notices);
                let reconnect = qa_id(super::super::HOST_RECONNECT_FOCUS);
                let back = qa_id("decky-back");
                let mut focus = Focus::default();
                focus.current = Some(back);
                let viewport = Rect::from_min_size(pos2(0.,0.),vec2(420.,720.));

                let mut draw = |host: &mut Host, focus: &mut Focus, events: Vec<Event>, press: bool| {
                    let mut nav = None;
                    let mut rect = None;
                    let mut out = ctx.run_ui(RawInput {screen_rect:Some(viewport),focused:true,
                        events,..Default::default()}, |ui| {
                        focus.begin_drawer(ui,None,press, |_| false,false);
                        let mut rows = DrawerRows {ui,theme:&Theme::default(),focus,clip:viewport,
                            span:viewport.x_range().shrink(16.),y:8.,s:1.,active:true,place:Place::Page,
                            open_style:true};
                        nav = host.show(&mut rows,&plugin);
                        rect = ui.ctx().read_response(reconnect).map(|r|r.interact_rect.intersect(viewport));
                        if nav.is_none() { focus.end(&[back,reconnect],back); }
                    });
                    textures.finish(&mut out);
                    (nav,rect)
                };

                // The same old confirm/contact is retired by the actual
                // closed-channel update, not treated as permission to retry.
                let (nav, _)=draw(&mut host,&mut focus,vec![],true);
                assert!(matches!(nav,Some(Navigation::Focus("decky-host-reconnect"))));
                assert_eq!(host.failure,Some(Fault::Renderer));
                assert!(host.actions.is_none() && host.pointer.is_none() && host.gesture.is_none());
                assert!(host.reviews.is_empty() && !host.input(Press::A));
                assert!(old_actions.try_recv().is_err());
                focus.current=Some(reconnect); // same native handoff as the parent
                let (nav,rect)=draw(&mut host,&mut focus,vec![],false);
                assert!(nav.is_none());
                let rect=rect.expect("actual native reconnect response");
                assert!(rect.is_positive() && viewport.contains_rect(rect));
                let activated=if pad {
                    draw(&mut host,&mut focus,vec![],true).0
                } else {
                    let pos=rect.center();
                    let button=|pressed| Event::PointerButton {pos,button:PointerButton::Primary,
                        pressed,modifiers:Modifiers::NONE};
                    assert!(draw(&mut host,&mut focus,vec![Event::PointerMoved(pos),button(true)],false).0.is_none());
                    draw(&mut host,&mut focus,vec![button(false)],false).0
                };
                assert!(matches!(activated,Some(Navigation::Reconnect)));
                // The real Panel drops the host immediately; even if a test
                // paints the retired host, no repeated gesture is delivered.
                assert!(host.recoverable_focus().is_none());
                assert!(draw(&mut host,&mut focus,vec![],true).0.is_none());
                assert!(old_actions.try_recv().is_err());
            }
        }
    }

    #[test]
    fn w52_renderer_recovery_never_reclassifies_source_version_or_session() {
        use super::super::loader::Failure;
        for fault in [Fault::Source,Fault::Loader(Failure::Version),Fault::Loader(Failure::Session),
            Fault::Loader(Failure::Steam),Fault::Loader(Failure::Rejected),Fault::Loader(Failure::Invalid)] {
            let (mut host, events, mut actions)=harness();
            assert!(events.try_send(Notice::Failure(fault)).is_ok());
            assert!(host.update(&host.ctx.clone()).is_none());
            assert_eq!(host.failure,Some(fault));
            assert!(host.recoverable_focus().is_none());
            // A later renderer failure must never override the earlier,
            // authoritative source/identity/session refusal.
            host.fail(Fault::Renderer);
            assert!(host.update(&host.ctx.clone()).is_none());
            assert_eq!(host.failure,Some(fault));
            assert!(host.explicit_reconnect(true).is_none());
            assert!(!host.input(Press::A) && actions.try_recv().is_err());
        }
    }

    #[test]
    fn host_failure_shows_reconnect_cta_for_recoverable_faults_and_yields_on_steam() {
        use super::super::inventory::Status;
        use super::super::loader::Failure;
        use crate::bigpicture::focus::{Focus, Place};

        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let plugin = Plugin {
            name: "Vela".into(),
            version: Some("1.0.0".into()),
            api_version: Some(1),
            root: false,
            status: Status::Loaded,
            loaded_version: Some("1.0.0".into()),
        };
        let viewport = Rect::from_min_size(pos2(0., 0.), vec2(400., 480.));

        let mut run_with_failure = |failure: Failure, press_reconnect: bool| {
            let (mut h, _events, _input) = harness();
            h.failure = Some(Fault::Loader(failure));
            let mut focus = Focus::default();
            if press_reconnect {
                focus.current = Some(qa_id("decky-host-reconnect"));
            }
            let mut nav = None;
            let mut end_y = 0.0_f32;
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(viewport), ..Default::default() }, |ui| {
                focus.begin_drawer(ui, None, press_reconnect, |_| false, false);
                let mut rows = DrawerRows {
                    ui,
                    theme: &Theme::default(),
                    focus: &mut focus,
                    clip: viewport,
                    span: viewport.x_range().shrink(16.),
                    y: 16.,
                    s: 0.67,
                    active: true,
                    place: Place::Page,
                    open_style: true,
                };
                nav = h.show(&mut rows, &plugin);
                end_y = rows.y;
                let back = qa_id("decky-back");
                focus.end(&[back], back);
            });
            textures.finish(&mut out);
            (nav, end_y)
        };

        for recoverable in [Failure::Busy, Failure::Auth, Failure::Interrupted, Failure::Timeout] {
            let (nav, y_recoverable) = run_with_failure(recoverable, true);
            assert!(
                matches!(nav, Some(Navigation::Reconnect)),
                "expected Reconnect CTA activation for {recoverable:?}"
            );
            let (steam_nav, y_steam) = run_with_failure(Failure::Steam, true);
            assert!(steam_nav.is_none(), "Steam failure must never expose Reconnect CTA");
            assert!(
                y_recoverable > y_steam,
                "recoverable fault should render the >=44px Reconnect Decky button"
            );
        }
    }

    #[test]
    fn popup_display_redacts_legacy_external_url_and_malformed_previews() {
        let mut review = Review { id: 1, method: "open_external_url".into(),
            args: r#"[{"url":"http://127.0.0.1:9090/ui/yacd/?port=9090&secret=synthetic-host-secret"}]"#.into(),
            until: Instant::now() + Duration::from_secs(10), persistent: false, kind: ReviewKind::Request };
        assert!(review.display_args().contains("/ui/yacd/?port=9090&secret=[REDACTED]"));
        assert!(!review.display_args().contains("synthetic-host-secret"));
        review.args.pop(); // Simulate a legacy raw preview clipped in the middle of JSON.
        assert!(!review.display_args().contains("synthetic-host-secret"));
        let (host, _, _) = harness();
        assert!(!host.read_only && !host.view_read_only.load(Ordering::Relaxed));
        host.view_read_only.store(true, Ordering::Relaxed);
        assert!(!host.read_only); // A change to the badge does not change any action gate.
        assert!(!super::super::view_access_badge(host.view_read_only.load(Ordering::Relaxed)).is_empty());
    }

    #[test]
    fn host_ui_actions_channel_carries_run_game_navigate_app_and_external_url_separately_from_notice() {
        let (tx, mut rx) = mpsc::channel::<HostUiAction>(8);
        assert!(tx.try_send(HostUiAction::RunGame { appid: 70300 }).is_ok());
        assert!(tx.try_send(HostUiAction::NavigateApp { appid: 70300 }).is_ok());
        assert!(
            tx.try_send(HostUiAction::NavigateExternalUrl {
                url: "https://example.org/docs".into(),
            })
            .is_ok()
        );
        assert!(matches!(rx.try_recv(), Ok(HostUiAction::RunGame { appid: 70300 })));
        assert!(matches!(rx.try_recv(), Ok(HostUiAction::NavigateApp { appid: 70300 })));
        assert!(matches!(
            rx.try_recv(),
            Ok(HostUiAction::NavigateExternalUrl { url }) if url == "https://example.org/docs"
        ));
        assert!(rx.try_recv().is_err());

        // Default-Cancel native review sheet for run_game/open_external_url focuses Deny and rejects on B.
        let ctx = egui::Context::default();
        let (mut h, events, mut input) = harness();
        for (id, method, args) in [
            (21, "run_game", r#"[{"appid":70300}]"#),
            (22, "open_external_url", r#"[{"url":"https://example.org/docs"}]"#),
        ] {
            assert!(
                events
                    .try_send(Notice::Ask(Review {
                        id,
                        method: method.into(),
                        args: args.into(),
                        until: Instant::now() + Duration::from_secs(30),
                        persistent: false,
                        kind: ReviewKind::Request,
                    }))
                    .is_ok()
            );
            assert!(matches!(h.update(&ctx), Some(Navigation::Focus("decky-deny"))));
            assert!(h.input(Press::B));
            assert!(matches!(input.try_recv(), Ok(Action::Decide(got, false)) if got == id));
        }
    }

    #[test]
    fn w13_dom_ack_shapes_never_open_consume_gesture_or_revoke_a_new_field() {
        let (mut h, events, mut input) = harness();
        let fake = json!({"type":"keyboard","id":105,"domAckAttempt":1,"domAccepted":true});
        let malformed = json!({"type":"keyboard","id":106,"domAckAttempt":null,"cancel":true});
        h.gesture = Some(Instant::now());
        let gesture = h.gesture;
        assert!(events.try_send(Notice::Keyboard(fake.clone())).is_ok());
        assert!(events.try_send(Notice::Keyboard(malformed.clone())).is_ok());
        assert!(!h.has_pending_keyboard_notice());
        for _ in 0..2 {
            let Some(Notice::Keyboard(v)) = h.pending_notices.pop_front() else { panic!() };
            h.keyboard_request(v);
        }
        assert_eq!(h.gesture, gesture);
        assert!(!h.editing() && h.take_web_close_reason().is_none() && input.try_recv().is_err());
        h.keyboard_request(json!({"type":"keyboard","id":107,"secret":false,
            "value":"","domAckVersion":1,"inputType":"text"}));
        assert!(h.editing());
        h.keys.push(Press::X);
        h.gesture = Some(Instant::now());
        let gesture = h.gesture;
        h.keyboard_request(fake);
        h.keyboard_request(json!({"type":"keyboard","id":107,"domAckAttempt":1,"domAccepted":true}));
        h.keyboard_request(malformed);
        assert!(h.editing() && h.take_web_close_reason().is_none());
        assert_eq!(h.gesture, gesture);
        assert_eq!(h.keys, vec![Press::X]);
        assert!(input.try_recv().is_err());
    }

    #[test]
    fn w13_dom_ack_commit_only_after_current_ticket_acceptance() {
        let (mut h, _events, mut input) = harness();
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(1280.0, 800.0));
        let mut now = 0.0;
        let mut frame = |h: &mut Host, keys: &[Press], events: Vec<egui::Event>| {
            now += 0.32;
            h.keys.extend_from_slice(keys);
            let mut out = ctx.run_ui(egui::RawInput {
                screen_rect: Some(screen), time: Some(now), focused: true, events, ..Default::default()
            }, |ui| h.keyboard(ui, screen, 0.72, &Theme::default(), now, true));
            textures.finish(&mut out);
        };
        h.gesture = Some(Instant::now());
        h.keyboard_request(json!({"type":"keyboard","id":7,"secret":false,
            "value":"","domAckVersion":1,"inputType":"text"}));
        frame(&mut h, &[], vec![]);
        frame(&mut h, &[], vec![egui::Event::Ime(egui::ImeEvent::Commit("😀中".into()))]);
        frame(&mut h, &[Press::Rt], vec![]);
        let Ok(Action::Page(first)) = input.try_recv() else { panic!("missing compound write") };
        assert_eq!(first["action"], "input");
        assert_eq!(first["data"]["id"], 7);
        assert_eq!(first["data"]["value"], "😀中");
        assert_eq!(first["data"]["caret"], 3);
        assert_eq!(first["data"]["submit"], false);
        let attempt = first["data"]["domAckAttempt"].as_u64().unwrap();
        assert!(h.editing() && h.take_web_close_reason().is_none());
        h.keyboard_request(json!({"type":"keyboard","id":7,"domAckAttempt":attempt,"domAccepted":false}));
        assert!(h.editing() && h.take_web_close_reason().is_none());
        frame(&mut h, &[], vec![]);
        frame(&mut h, &[Press::Rt], vec![]);
        let Ok(Action::Page(second)) = input.try_recv() else { panic!("missing retry") };
        let next = second["data"]["domAckAttempt"].as_u64().unwrap();
        assert!(next > attempt && second["data"]["value"] == "😀中");
        h.keyboard_request(json!({"type":"keyboard","id":7,"domAckAttempt":attempt,"domAccepted":true}));
        assert!(h.editing() && h.take_web_close_reason().is_none());
        h.keyboard_request(json!({"type":"keyboard","id":7,"domAckAttempt":next,"domAccepted":true}));
        assert!(!h.editing());
        assert!(matches!(h.take_web_close_reason(), Some(CloseReason::Commit)));
        assert!(input.try_recv().is_err());
    }

    #[test]
    fn w53_m28w_native_review_retires_preedit_and_back_stays_on_its_layer() {
        for cover in [false, true] {
            let (mut h, notices, mut actions) = harness();
            let ctx = egui::Context::default();
            let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(1280.0, 800.0));
            let mut now = 0.0;
            let mut frame = |h: &mut Host, cover: bool, events: Vec<egui::Event>| {
                now += 0.32;
                let mut out = ctx.run_ui(egui::RawInput {
                    screen_rect: Some(screen), time: Some(now), focused: true, events, ..Default::default()
                }, |ui| {
                    if cover && ui.ctx().current_pass_index() == 0 {
                        assert!(matches!(h.update(ui.ctx()), Some(Navigation::Focus("decky-deny"))));
                        assert!(!h.editing() && h.keys.is_empty());
                    }
                    h.keyboard(ui, screen, 0.72, &Theme::default(), now, true);
                    assert!(!ui.ctx().input(|i| i.events.iter().any(|event| matches!(
                        event, egui::Event::Ime(_) | egui::Event::Text(_) | egui::Event::Key { .. }
                    ))));
                });
                crate::test_textures::finish_frame(&ctx, &mut out);
            };
            h.gesture = Some(Instant::now());
            h.keyboard_request(json!({"type":"keyboard","id":41,"secret":false,
                "value":"original","inputType":"text","domAckVersion":1}));
            assert!(h.editing());
            frame(&mut h, false, vec![]);
            frame(&mut h, false, vec![egui::Event::Ime(egui::ImeEvent::Preedit {
                text: "preedit".into(), active_range_chars: None,
            })]);
            assert!(h.editing() && actions.try_recv().is_err());
            assert!(h.input(Press::Rt));
            if cover {
                assert!(notices.try_send(Notice::Ask(Review {
                    id: 91, method: "fixture".into(), args: "[]".into(),
                    until: Instant::now() + Duration::from_secs(30),
                    persistent: false, kind: ReviewKind::Request,
                })).is_ok());
            } else {
                // Back while preediting belongs to WebInput, not the QAM.
                assert!(h.input(Press::B));
            }
            frame(&mut h, cover, vec![
                egui::Event::Ime(egui::ImeEvent::Commit("old-ime".into())),
                egui::Event::Text("old-key".into()),
                egui::Event::Key { key: egui::Key::Enter, physical_key: None,
                    pressed: true, repeat: false, modifiers: egui::Modifiers::NONE },
            ]);
            assert!(!h.editing() && h.keys.is_empty());
            assert!(matches!(actions.try_recv(), Ok(Action::Page(v)) if
                v["action"] == "input" && v["data"] == json!({"id":41,"cancel":true})));
            let reason = h.take_web_close_reason();
            if cover {
                assert!(matches!(reason, Some(CloseReason::Revoked)));
                assert_eq!(h.reviews.front().map(|r| r.id), Some(91));
                // Only a separate fresh B may deny the review.
                assert!(h.input(Press::B));
                assert!(matches!(actions.try_recv(), Ok(Action::Decide(91, false))));
            } else {
                assert!(matches!(reason, Some(CloseReason::Cancelled)));
                assert!(h.reviews.is_empty());
            }
            assert!(actions.try_recv().is_err());
        }
    }

    #[test]
    fn w53_decky_keyboard_preflight_matches_actual_open_admission() {
        fn review() -> Review {
            Review {
                id: 9, method: "fixture.read".into(), args: "[]".into(),
                until: Instant::now() + Duration::from_secs(30),
                persistent: false, kind: ReviewKind::Request,
            }
        }
        for blocked in ["read-only", "no-gesture", "expired", "paused", "review",
            "queued-ask", "back-before", "back-after", "failure", "loopback", "allow"] {
            let (mut host, events, mut actions) = harness();
            let ctx = host.ctx.clone();
            host.gesture = Some(Instant::now());
            let mut keep_loopback = None;
            let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
            match blocked {
                "read-only" => host.read_only = true,
                "no-gesture" => host.gesture = None,
                "expired" => host.gesture = Instant::now().checked_sub(
                    KEYBOARD_GESTURE_WINDOW + Duration::from_millis(50)),
                "paused" => host.paused = true,
                "review" => host.reviews.push_back(review()),
                "queued-ask" => assert!(events.try_send(Notice::Ask(review())).is_ok()),
                "back-before" => assert!(events.try_send(Notice::Back).is_ok()),
                "loopback" => {
                    let target = LoopbackTarget::parse("http://localhost:9090/fixture").unwrap();
                    let (view, commands, notices, frames) =
                        LoopbackWebView::test_harness(rt.handle().clone(), target, [640, 400]);
                    host.loopback_view = Some(view);
                    keep_loopback = Some((commands, notices, frames));
                }
                _ => {}
            }
            assert!(events.try_send(Notice::Keyboard(json!({"type":"keyboard","id":41,"value":"",
                "secret":false,"inputType":"text","selectionStart":0,"selectionEnd":0,"maxLength":-1}))).is_ok());
            match blocked {
                "back-after" => assert!(events.try_send(Notice::Back).is_ok()),
                "failure" => assert!(events.try_send(Notice::Failure(Fault::Renderer)).is_ok()),
                _ => {}
            }
            let original_gesture = host.gesture;
            assert_eq!(host.has_pending_keyboard_notice(), blocked == "allow", "{blocked}");
            assert_eq!(host.gesture, original_gesture, "preflight must not consume gesture: {blocked}");
            let _ = host.update(&ctx);
            assert_eq!(host.editing(), blocked == "allow", "actual admission: {blocked}");
            if blocked == "allow" {
                assert!(host.gesture.is_none());
            } else if matches!(blocked, "back-before" | "back-after" | "failure") {
                assert!(actions.try_recv().is_err(), "terminated batch must not emit keyboard replies");
            } else {
                assert!(matches!(actions.try_recv(), Ok(Action::Page(v))
                    if v["action"] == "input" && v["data"]["id"] == 41 && v["data"]["cancel"] == true));
            }
            assert!(host.take_web_close_reason().is_none(), "denied open cannot produce a close");
            drop(host);
            drop(keep_loopback);
        }
    }

    #[test]
    fn modal_autofocus_keyboard_respects_2500ms_gesture_window() {
        let (mut h, _events, mut input) = harness();
        let req = |id| {
            json!({
                "type": "keyboard",
                "id": id,
                "value": "",
                "secret": false,
                "inputType": "text",
                "selectionStart": 0,
                "selectionEnd": 0,
                "maxLength": -1
            })
        };

        // Unsolicited background request without user interaction is rejected.
        h.keyboard_request(req(101));
        assert!(!h.editing());
        assert!(matches!(
            input.try_recv(),
            Ok(Action::Page(v)) if v["action"] == "input" && v["data"]["id"] == 101 && v["data"]["cancel"] == true
        ));

        // Expired gesture (>2500ms) is rejected.
        h.gesture = Instant::now().checked_sub(Duration::from_millis(2600));
        h.keyboard_request(req(102));
        assert!(!h.editing());
        assert!(matches!(
            input.try_recv(),
            Ok(Action::Page(v)) if v["action"] == "input" && v["data"]["id"] == 102 && v["data"]["cancel"] == true
        ));

        // Recent gesture within 2500ms admits modal auto-focused input.
        h.gesture = Instant::now().checked_sub(Duration::from_millis(1800));
        h.keyboard_request(req(103));
        assert!(h.editing());
        assert!(h.gesture.is_none());

        // Read-only panel rejects even with fresh gesture.
        h.keyboard_request(json!({"type":"keyboard","id":103,"cancel":true}));
        assert!(!h.editing());
        h.read_only = true;
        h.gesture = Some(Instant::now());
        h.keyboard_request(req(104));
        assert!(!h.editing());
        assert!(matches!(
            input.try_recv(),
            Ok(Action::Page(v)) if v["action"] == "input" && v["data"]["id"] == 104 && v["data"]["cancel"] == true
        ));
    }

    #[test]
    fn w52_late_decky_osk_claims_header_before_old_touch_or_confirm() {
        use super::super::inventory::Status;
        use crate::bigpicture::{focus::{Focus, Place}, steam_skin_switch::ActiveSkin};
        use egui::{Event, Modifiers, PointerButton, RawInput};

        for from_pad in [false, true] {
            let ctx = egui::Context::default();
            let mut textures = crate::test_textures::FrameTextures::default();
            let mut fonts = egui::FontDefinitions::default();
            let fallback = fonts.families[&egui::FontFamily::Proportional].clone();
            for font in [
                w::font(18.0), w::font_medium(13.5), w::font_medium(18.0),
                w::font_semibold(18.0), w::font_semibold(20.5), w::font_bold(20.0),
            ] {
                fonts.families.insert(font.family, fallback.clone());
            }
            ctx.set_fonts(fonts);
            ctx.data_mut(|d| {
                d.insert_temp(egui::Id::unique("aurora_active_skin"), ActiveSkin::SteamGameMode);
            });

            let (mut host, notices, _page) = harness();
            host.ctx = ctx.clone();
            host.size = [420, 658];
            host.image = Some(ctx.load_texture(
                "w52-late-osk-fixture",
                ColorImage::filled([4, 4], Color32::from_rgb(20, 24, 30)),
                TextureOptions::LINEAR,
            ));
            let plugin = Plugin {
                name: "Fixture".into(),
                version: Some("1.0".into()),
                api_version: Some(1),
                root: false,
                status: Status::Loaded,
                loaded_version: Some("1.0".into()),
            };
            host.plugin_name.clone_from(&plugin.name);
            host.plugin_version.clone_from(&plugin.version);
            let viewport = Rect::from_min_size(pos2(0.0, 0.0), vec2(420.0, 720.0));
            let back_id = qa_id("decky-back");
            let mut focus = Focus::default();
            focus.current = Some(back_id);

            let mut draw = |host: &mut Host, events: Vec<Event>, press: bool| {
                let mut nav = None;
                let mut back_rect = None;
                let mut out = ctx.run_ui(
                    RawInput { screen_rect: Some(viewport), focused: true, events, ..Default::default() },
                    |ui| {
                        focus.begin_drawer(ui, None, press, |_| false, false);
                        let mut rows = DrawerRows {
                            ui,
                            theme: &Theme::default(),
                            focus: &mut focus,
                            clip: viewport,
                            span: viewport.x_range().shrink(16.0),
                            y: 6.0,
                            s: 1.0,
                            // Model the active sample already taken by QAM.
                            active: true,
                            place: Place::Page,
                            open_style: true,
                        };
                        nav = host.show(&mut rows, &plugin);
                        assert!(rows.active, "do not rewrite the caller's QAM state");
                        back_rect = ui.ctx().read_response(back_id).map(|r| r.interact_rect);
                    },
                );
                textures.finish(&mut out);
                (nav, back_rect)
            };

            let (nav, back_rect) = draw(&mut host, vec![], false);
            assert!(nav.is_none());
            let pos = back_rect.expect("real clipped sticky Back").center();
            assert!(viewport.contains(pos));
            let mouse = |pressed| Event::PointerButton {
                pos, button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE,
            };
            if !from_pad {
                assert!(draw(&mut host, vec![Event::PointerMoved(pos), mouse(true)], false).0.is_none());
            }

            // Keep the production gesture check and use the real Host notice
            // drain. The request becomes visible only after QAM sampled active.
            assert!(host.input(Press::A));
            assert!(host.gesture.is_some() && !host.editing());
            assert!(notices.try_send(Notice::Keyboard(
                json!({"type":"keyboard","id":1,"secret":false,"inputType":"text","value":"fixture"}),
            )).is_ok());
            let old_edges = if from_pad { vec![] } else { vec![mouse(false)] };
            assert!(draw(&mut host, old_edges, from_pad).0.is_none(), "old Back must not exit");
            assert!(host.editing());

            assert!(notices.try_send(Notice::Keyboard(
                json!({"type":"keyboard","id":1,"cancel":true}),
            )).is_ok());
            assert!(draw(&mut host, vec![], false).0.is_none());
            assert!(!host.editing());
            assert_eq!(host.take_web_close_reason(), Some(CloseReason::Revoked));
            let nav = if from_pad {
                draw(&mut host, vec![], true).0
            } else {
                assert!(draw(&mut host, vec![Event::PointerMoved(pos), mouse(true)], false).0.is_none());
                draw(&mut host, vec![mouse(false)], false).0
            };
            assert!(matches!(nav, Some(Navigation::Back)), "a fresh Back must remain usable");
        }
    }

    #[test]
    fn w92_steam_plugin_back_bar_is_compact_flush_and_omits_benign_status_noise() {
        use super::super::inventory::Status;
        use crate::bigpicture::{
            focus::{Focus, Place},
            steam_skin_switch::ActiveSkin,
        };

        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let mut fonts = egui::FontDefinitions::default();
        let fallback = fonts.families[&egui::FontFamily::Proportional].clone();
        for font in [
            w::font(18.0),
            w::font_medium(13.5),
            w::font_medium(18.0),
            w::font_semibold(18.0),
            w::font_semibold(20.5),
            w::font_bold(20.0),
        ] {
            fonts.families.insert(font.family, fallback.clone());
        }
        ctx.set_fonts(fonts);
        ctx.data_mut(|d| {
            d.insert_temp(egui::Id::unique("aurora_active_skin"), ActiveSkin::SteamGameMode);
        });

        let (mut host, _events, _input) = harness();
        host.size = [420, 658];
        host.bridge = Some(BridgeStatus::AuthorizedOnce);
        host.image = Some(ctx.load_texture(
            "w92-vela-fixture",
            ColorImage::filled([4, 4], Color32::from_rgb(20, 24, 30)),
            TextureOptions::LINEAR,
        ));
        let plugin = Plugin {
            name: "Vela".into(),
            version: Some("0.32.1".into()),
            api_version: Some(1),
            root: false,
            status: Status::Loaded,
            loaded_version: Some("0.32.1".into()),
        };

        let viewport = Rect::from_min_size(pos2(0.0, 0.0), vec2(420.0, 720.0));
        let mut focus = Focus::default();
        focus.current = Some(qa_id("decky-back"));

        let mut run = |host: &mut Host, y_start: f32, press: bool| {
            let mut nav = None;
            let mut y_after = 0.0_f32;
            let mut back_rect = None;
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(viewport), ..Default::default() }, |ui| {
                focus.begin_drawer(ui, None, press, |_| false, false);
                let mut rows = DrawerRows {
                    ui,
                    theme: &Theme::default(),
                    focus: &mut focus,
                    clip: viewport,
                    span: viewport.x_range().shrink(16.0),
                    y: y_start,
                    s: 1.0,
                    active: true,
                    place: Place::Page,
                    open_style: true,
                };
                nav = host.show_prepared(&mut rows, &plugin);
                y_after = rows.y;
                // Read inside the active pass (egui 0.37 swaps prev/this_pass at end_pass without clearing this_pass).
                back_rect = ui.ctx().read_response(qa_id("decky-back")).map(|r| r.interact_rect);
            });
            textures.finish(&mut out);
            let texts: Vec<String> = out
                .shapes
                .iter()
                .filter_map(|clip| match &clip.shape {
                    egui::Shape::Text(t) => Some(t.galley.text().to_owned()),
                    _ => None,
                })
                .collect();
            (nav, y_after, back_rect, texts, out.shapes)
        };

        let (nav, y_after, back_rect, texts, shapes) = run(&mut host, 6.0, false);
        assert!(nav.is_none());
        let back_rect = back_rect.expect("decky-back button");
        assert!(
            back_rect.height() >= 44.0 && back_rect.height() <= 52.0,
            "Steam plugin back button hit height must be in [44, 52], got {}",
            back_rect.height()
        );
        // G4 (RE-2): ONLY the left 40px back button takes focus (NOT the full 420px bar!).
        assert!(
            (back_rect.width() - 40.0).abs() < 0.5,
            "Steam plugin back button must be compact 40px wide, not full-width focus bar, got {}",
            back_rect.width()
        );
        // Flush below the 48px compact bar (6 + 48 + 658 = 712) with zero bottom hairline.
        assert!(
            (y_after - (6.0 + super::super::STEAM_DECKY_HEADER_TOTAL + 658.0)).abs() < 1.0,
            "WebView must sit flush beneath compact 48px back bar, got y_after={y_after}"
        );
        assert!(
            !shapes.iter().any(|s| matches!(
                &s.shape,
                egui::Shape::LineSegment { stroke, .. }
                    if stroke.color == crate::bigpicture::steam_skin::SpPalette::FIELD_SEPARATOR
            )),
            "Steam plugin sticky header must not paint a hard 1px FIELD_SEPARATOR bottom line"
        );
        assert!(texts.iter().any(|t| t == "Vela"));
        for forbidden in [
            "DECKY",
            "Cancelled",
            "已取消",
            bridge_text(BridgeStatus::AuthorizedOnce),
        ] {
            assert!(
                !texts.iter().any(|t| t == forbidden),
                "Steam plugin subpage must not render '{forbidden}', got: {texts:?}"
            );
        }

        // Sticky header stays pinned at viewport.top() even when scrolled (-120px).
        let (_, _, sticky_back, _, _) = run(&mut host, -120.0, false);
        let sticky_back = sticky_back.expect("sticky decky-back");
        assert!(
            (sticky_back.top() - viewport.top()).abs() < 0.5,
            "sticky decky-back must pin at viewport.top()={}, got {}",
            viewport.top(),
            sticky_back.top()
        );
        assert!((sticky_back.width() - 40.0).abs() < 0.5);
        assert!(sticky_back.height() >= 44.0 && sticky_back.height() <= 52.0);

        // Activating the compact back button returns to the Decky root list.
        let (nav_back, _, _, _, _) = run(&mut host, 6.0, true);
        assert!(matches!(nav_back, Some(Navigation::Back)));

        // G5 (RE-2): Non-benign bridge fault surfaces as non-squeezing overlay status
        // without changing WebView y_after / fit (constant viewport geometry, zero side gaps!).
        host.bridge = Some(BridgeStatus::BackendUnavailable);
        let (_, y_with_fault, _, fault_texts, fault_shapes) = run(&mut host, 6.0, false);
        assert!(fault_texts.iter().any(|t| t == bridge_text(BridgeStatus::BackendUnavailable)));
        assert!(
            (y_with_fault - y_after).abs() < 0.5,
            "non-blocking fault notice must NEVER squeeze WebView geometry (expected {y_after}, got {y_with_fault})"
        );
        // Full viewport backdrop below sticky header is filled with #0e141b (CornerRadius::ZERO).
        assert!(
            fault_shapes.iter().any(|s| matches!(
                &s.shape,
                egui::Shape::Rect(r)
                    if r.fill == super::super::renderer::presentation::STEAM_CANVAS_BG
                        && r.rect.width() >= 419.5
                        && r.rect.bottom() >= 719.5
                        && r.rect.top() <= 55.0
            )),
            "Steam WebView must fill full back_bar.bottom()..clip.bottom() with #0e141b"
        );

        // G5 (RE-2): When self.image is None in Steam mode, render ViewPresentation borderless
        // fallback texture instead of bare "Opening plugin…" text.
        host.bridge = None;
        host.image = None;
        host.steam_fallback = None;
        let (_, _, _, loading_texts, loading_shapes) = run(&mut host, 0.0, false);
        assert!(
            !loading_texts.iter().any(|t| t == t!("Opening plugin…")),
            "Steam loading state must render borderless fallback canvas instead of bare text"
        );
        assert!(
            host.steam_fallback.is_some(),
            "fallback texture must be created from ViewPresentation"
        );
        let fallback_id = host.steam_fallback.as_ref().unwrap().texture.id();
        assert!(
            loading_shapes.iter().any(|s| fallback_shape_uses_texture(&s.shape, fallback_id)),
            "Steam loading state must paint this Host's fallback texture, not an unrelated mesh"
        );
    }

    fn fallback_shape_uses_texture(shape: &egui::Shape, id: egui::TextureId) -> bool {
        match shape {
            egui::Shape::Rect(r) => r.brush.as_ref().is_some_and(|b| b.fill_texture_id == id),
            egui::Shape::Mesh(mesh) => mesh.texture_id == id,
            egui::Shape::Vec(shapes) => shapes.iter().any(|s| fallback_shape_uses_texture(s, id)),
            _ => false,
        }
    }

    #[test]
    fn w53_decky_fallback_texture_is_retired_by_host_transitions() {
        use crate::bigpicture::{focus::{Focus, Place}, steam_skin_switch::ActiveSkin};
        use super::super::inventory::Status;

        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        let plugin = Plugin { name: "Fixture".into(), version: Some("1".into()), api_version: Some(1),
            root: false, status: Status::Loaded, loaded_version: Some("1".into()) };
        for lang in [i18n::Lang::English, i18n::Lang::SimplifiedChinese] {
            crate::builtin::with_language(lang, || {
                for s in [1.0, 1.42, 1.50] {
                    for exit in ["skin", "ask", "loopback", "frame", "drop"] {
                        // Deliberately NOT the Context stored in Host::ctx.
                        // Dropping must retire the actual paint manager's texture.
                        let ctx = egui::Context::default();
                        let mut textures = crate::test_textures::FrameTextures::default();
                        ui::install_fonts(&ctx);
                        let viewport = Rect::from_min_size(pos2(0.0, 0.0), vec2(420.0, 720.0));
                        let skin_key = egui::Id::unique("aurora_active_skin");
                        ctx.data_mut(|d| d.insert_temp(skin_key, ActiveSkin::SteamGameMode));
                        let (host, events, _actions) = harness();
                        let mut owner = Some(host);
                        let mut replacement_channels = None;
                        let mut loopback_channels = None;
                        let mut focus = Focus::default();
                        focus.current = Some(qa_id("decky-back"));

                        let mut draw = |host: &mut Host, retired: Option<egui::TextureId>| {
                            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(viewport),
                                ..Default::default() }, |ui| {
                                focus.begin_drawer(ui, None, false, |_| false, false);
                                let mut rows = DrawerRows { ui, theme: &Theme::default(), focus: &mut focus,
                                    clip: viewport, span: viewport.x_range().shrink(16.0), y: 6.0, s,
                                    active: true, place: Place::Page, open_style: true };
                                let _ = host.prepare_show(rows.ui.ctx(), &plugin);
                                let _ = host.show_prepared(&mut rows, &plugin);
                                focus.end(&[qa_id("decky-back")],qa_id("decky-back"));
                            });
                            let live = textures.with_frame(&mut out, |frame, output| {
                                let meshes = ctx.tessellate(output.shapes.clone(), output.pixels_per_point);
                                let raw_contains = |id| output.shapes.iter()
                                    .any(|shape| fallback_shape_uses_texture(&shape.shape, id));
                                let tess_contains = |id| meshes.iter().any(|primitive|
                                    matches!(&primitive.primitive, egui::epaint::Primitive::Mesh(m)
                                        if m.texture_id == id && !m.indices.is_empty()));
                                if let Some(id) = retired {
                                    assert!(output.textures_delta.free.contains(&id), "retirement missing: {exit}");
                                    assert!(!raw_contains(id) && !tess_contains(id), "stale texture drawn: {exit}");
                                }
                                host.steam_fallback.as_mut().map(|cache| {
                                    let id = cache.texture.id();
                                    assert!(raw_contains(id) && tess_contains(id), "fallback missing: {exit}");
                                    assert_ne!(retired, Some(id), "cross-visit texture reused: {exit}");
                                    let resident = frame.image(id).unwrap();
                                    let image = cache.presentation.fallback_image_for_skin(cache.key.1, true).unwrap();
                                    assert_eq!(resident, image, "uploaded image differs from real presentation");
                                    assert_eq!(image.pixels[0], super::super::renderer::presentation::STEAM_CANVAS_BG);
                                    (id, image.pixels.as_ptr() as usize)
                                })
                            });
                            if let Some(id) = retired {
                                assert!(textures.image(id).is_none(), "retired GPU texture remains resident");
                            }
                            live
                        };
                        let (fallback, allocation) = draw(owner.as_mut().unwrap(), None).unwrap();
                        owner.as_mut().unwrap().started_at = Instant::now() - LOADING_STEP_INTERVAL * 3;
                        let (next, next_allocation) = draw(owner.as_mut().unwrap(), None).unwrap();
                        assert_eq!(next, fallback);
                        assert_eq!(next_allocation, allocation, "ViewPresentation must reuse its pixel allocation");

                        match exit {
                            "skin" => { ctx.data_mut(|d| d.insert_temp(skin_key, ActiveSkin::AuroraDefault)); }
                            "ask" => assert!(events.try_send(Notice::Ask(Review {
                                id: 5, method: "fixture.read".into(), args: "[]".into(),
                                until: Instant::now() + Duration::from_secs(30),
                                persistent: false, kind: ReviewKind::Request,
                            })).is_ok()),
                            "frame" => {
                                let host = owner.as_mut().unwrap();
                                *host.frames.lock().unwrap() = Some(PaintFrame::new(ColorImage::filled([4, 4], Color32::BLACK), 0));
                            }
                            "loopback" => {
                                let host = owner.as_mut().unwrap();
                                host.pause(); // same retirement entry used by open_loopback_webview
                                let target = LoopbackTarget::parse("http://localhost:9090/fixture").unwrap();
                                let (view, commands, notices, frames) =
                                    LoopbackWebView::test_harness(rt.handle().clone(), target, [640, 400]);
                                host.loopback_view = Some(view);
                                loopback_channels = Some((commands, notices, frames));
                            }
                            "drop" => {
                                drop(owner.take());
                                let (replacement, events, actions) = harness();
                                owner = Some(replacement);
                                replacement_channels = Some((events, actions));
                            }
                            _ => unreachable!(),
                        }
                        let after = draw(owner.as_mut().unwrap(), Some(fallback));
                        assert_eq!(after.is_some(), exit == "drop", "{exit}");
                        if exit == "frame" {
                            assert!(owner.as_ref().unwrap().image.is_some());
                        }

                        // Teardown also frees a replacement loading texture (or
                        // the first live frame) on the same paint Context.
                        let final_id = after.map(|a| a.0)
                            .or_else(|| owner.as_ref().unwrap().image.as_ref().map(TextureHandle::id));
                        drop(owner.take());
                        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(viewport),
                            ..Default::default() }, |_| {});
                        textures.with_frame(&mut out, |_, output| {
                            if let Some(id) = final_id {
                                assert!(output.textures_delta.free.contains(&id));
                                assert!(!output.shapes.iter().any(|shape| fallback_shape_uses_texture(&shape.shape, id)));
                            }
                        });
                        if let Some(id) = final_id {
                            assert!(textures.image(id).is_none());
                        }
                        drop(replacement_channels);
                        drop(loopback_channels);
                    }
                }
            });
        }
    }

    #[test]
    fn w96_steam_decky_inner_back_button_emits_exact_qa_focused_label() {
        use super::super::super::super::focus::{Focus, Place};
        use super::super::inventory::Status;

        let plugin = Plugin {
            name: "Vela".into(),
            version: Some("0.25.1".into()),
            api_version: Some(1),
            root: false,
            status: Status::Loaded,
            loaded_version: Some("0.25.1".into()),
        };
        for (lang, expected) in [
            (i18n::Lang::SimplifiedChinese, "返回"),
            (i18n::Lang::English, "Back"),
        ] {
            crate::builtin::with_language(lang, || {
                let (mut host, _events, _input) = harness();
                let ctx = egui::Context::default();
                let mut textures = crate::test_textures::FrameTextures::default();
                ctx.data_mut(|d| {
                    d.insert_temp(
                        egui::Id::unique("aurora_active_skin"),
                        crate::bigpicture::steam_skin_switch::ActiveSkin::SteamGameMode,
                    );
                });
                let theme = ui::Theme::default();
                let viewport = Rect::from_min_size(pos2(0.0, 0.0), vec2(420.0, 720.0));
                let mut focus = Focus::default();
                focus.current = Some(qa_id("decky-back"));

                crate::bigpicture::qa_state::begin_explicit_labels(true);
                paint::qa_begin_frame(true);
                let mut back_rect = None;
                let mut out = ctx.run_ui(
                    egui::RawInput {
                        screen_rect: Some(viewport),
                        ..Default::default()
                    },
                    |ui| {
                        ui.set_clip_rect(viewport);
                        focus.begin_drawer(ui, None, false, |_| false, false);
                        let mut rows = DrawerRows {
                            ui,
                            theme: &theme,
                            focus: &mut focus,
                            clip: viewport,
                            span: egui::Rangef::new(0.0, 420.0),
                            y: 0.0,
                            s: 1.0,
                            active: true,
                            place: Place::Page,
                            open_style: false,
                        };
                        let _ = host.show(&mut rows, &plugin);
                        back_rect = ui.ctx().read_response(qa_id("decky-back")).map(|r| r.interact_rect);
                    },
                );
                textures.finish(&mut out);
                let rect = back_rect.expect("decky-back rect");
                let label = crate::bigpicture::qa_state::lookup_explicit_label(Some(qa_id("decky-back")), rect);
                assert_eq!(label.as_deref(), Some(expected), "decky-back label ({lang:?})");
                paint::qa_begin_frame(false);
                crate::bigpicture::qa_state::begin_explicit_labels(false);
            });
        }
    }

    #[tokio::test(flavor = "current_thread")]
    async fn m31l_host_panel_live_theme_sync_end_to_end_across_scales_and_locales() {
        use super::super::{
            Panel,
            inventory::Status,
            native_modal::{LIVE_THEME_CTX_KEY, NativeModalHub},
            renderer,
            theme_bridge::{DeckySkinTheme, DeckyVisualPrefs},
        };
        use crate::bigpicture::{
            focus::{Focus, Place},
            steam_skin_switch::ActiveSkin,
        };

        let plugin = Plugin {
            name: "M31lHostThemeFixture".into(),
            version: Some("1.0.0".into()),
            api_version: Some(1),
            root: false,
            status: Status::Loaded,
            loaded_version: Some("1.0.0".into()),
        };

        for lang in [i18n::Lang::SimplifiedChinese, i18n::Lang::English] {
            let mut plugin = plugin.clone();
            plugin.name = if lang == i18n::Lang::SimplifiedChinese {
                "合成面板：更长的翻译标题用于检验返回时焦点、边界和滚动".into()
            } else {
                "Synthetic panel with a translated long label, focus and scrolling".into()
            };
            let ctx = egui::Context::default();
            let mut textures = crate::test_textures::FrameTextures::default();
            let mut fonts = egui::FontDefinitions::default();
            let fallback = fonts.families[&egui::FontFamily::Proportional].clone();
            for font in [
                w::font(18.0),
                w::font_medium(13.5),
                w::font_medium(18.0),
                w::font_semibold(18.0),
                w::font_semibold(20.5),
                w::font_bold(20.0),
            ] {
                fonts.families.insert(font.family, fallback.clone());
            }
            ctx.set_fonts(fonts);
            ctx.data_mut(|d| {
                d.insert_temp(egui::Id::unique("aurora_active_skin"), ActiveSkin::SteamGameMode);
            });

            let mut panel = Panel::default();
            let boot_prefs = DeckyVisualPrefs::new(DeckySkinTheme::SteamGameMode, false, false, 100);
            panel.publish_live_visual_state(&ctx, boot_prefs, false);
            let boot_css = read_live_theme_css(&ctx);

            let (mut host, events_tx, mut actions_rx) = harness();
            host.fixture = false;
            host.ctx = ctx.clone();
            host.language = lang.steam_name().into();
            host.plugin_name.clone_from(&plugin.name);
            host.plugin_version.clone_from(&plugin.version);
            host.size = [420, 658];
            host.image = Some(ctx.load_texture(
                "m31l-host-theme-fixture",
                ColorImage::filled([4, 4], Color32::from_rgb(20, 24, 30)),
                TextureOptions::LINEAR,
            ));
            let client = runtime::Client {
                modal_hub: Some(NativeModalHub::default()),
                view_read_only: Arc::clone(&host.view_read_only),
                events: events_tx,
                ctx: ctx.clone(),
                frames: Arc::clone(&host.frames),
            };
            panel.host = Some(host);

            let (write_tx, mut write_rx) = mpsc::channel(16);
            let (recv_tx, mut recv_rx) = mpsc::channel(16);
            let info = json!({
                "themeCss": boot_css,
                "lockScreenActive": false,
                "language": lang.steam_name(),
            });
            let plugin_task = plugin.clone();
            let hooks = runtime::RuntimeHooks {
                live_theme_css: Some(read_live_theme_css),
                ..Default::default()
            };
            let (tick_tx, tick_rx) = mpsc::channel(1);
            let live_tick = || {
                let tick_tx = tick_tx.clone();
                async move {
                    let (done_tx, done_rx) = tokio::sync::oneshot::channel();
                    tick_tx.send(done_tx).await.expect("queue one live-state tick");
                    tokio::time::timeout(Duration::from_secs(2), done_rx)
                        .await.expect("live-state tick completed")
                        .expect("serve acknowledged the actual tick");
                }
            };
            let task = tokio::spawn(async move {
                runtime::serve_fixture_with_live_ticks_for_test(
                    &plugin_task,
                    info,
                    &client,
                    &mut actions_rx,
                    &write_tx,
                    &mut recv_rx,
                    hooks,
                    Some(tick_rx),
                )
                .await
            });

            for _ in 0..3 {
                tokio::task::yield_now().await;
            }
            assert!(write_rx.try_recv().is_err());

            // Startup window visual_prefs change -> mounted immediately emits update(themeCss).
            let mount_prefs = DeckyVisualPrefs::new(DeckySkinTheme::SteamGameMode, true, true, 125);
            panel.publish_live_visual_state(&ctx, mount_prefs, false);
            let mount_css = read_live_theme_css(&ctx);
            assert!(mount_css.contains("--aurora-ui-scale-pct: 125%;"));
            assert!(mount_css.contains("--decky-contrast: more;"));
            assert!(mount_css.contains("transition-duration: 0ms !important;"));
            live_tick().await;
            assert!(write_rx.try_recv().is_err(), "{lang:?}: pre-mount tick must not emit");

            recv_tx
                .send(renderer::Event::Message(json!({"type": "mounted", "alwaysRender": true})))
                .await
                .unwrap();
            recv_tx
                .send(renderer::Event::Frame(renderer::PaintFrame::new(ColorImage::filled(
                    [4, 4],
                    Color32::from_rgb(20, 24, 30),
                ), 0)))
                .await
                .unwrap();
            let mount_update = tokio::time::timeout(Duration::from_secs(2), write_rx.recv())
                .await
                .expect("mount themeCss update")
                .expect("write open");
            assert_eq!(
                mount_update,
                json!({"action": "update", "data": {"themeCss": mount_css}}),
                "{lang:?}: mounted must push startup themeCss immediately"
            );
            assert!(panel.host.as_mut().unwrap().update(&ctx).is_none());
            assert!(panel.host.as_ref().unwrap().always_render());
            live_tick().await;
            assert!(write_rx.try_recv().is_err(), "{lang:?}: unchanged active tick");

            let mut focus = Focus::default();
            focus.current = Some(qa_id("decky-back"));
            let draw = |panel: &mut Panel,
                        focus: &mut Focus,
                        tex: &mut crate::test_textures::FrameTextures,
                        scale: f32| {
                let viewport = Rect::from_min_size(pos2(0.0, 0.0), vec2(420.0 * scale, 720.0 * scale));
                let mut nav = None;
                let mut out = ctx.run_ui(
                    egui::RawInput {
                        screen_rect: Some(viewport),
                        focused: true,
                        ..Default::default()
                    },
                    |ui| {
                        crate::builtin::with_language(lang, || {
                            ui.set_clip_rect(viewport);
                            focus.begin_drawer(ui, None, false, |_| false, false);
                            let mut rows = DrawerRows {
                                ui,
                                theme: &Theme::default(),
                                focus,
                                clip: viewport,
                                span: viewport.x_range().shrink(16.0 * scale),
                                y: 6.0,
                                s: scale,
                                active: true,
                                place: Place::Page,
                                open_style: true,
                            };
                            if let Some(h) = panel.host.as_mut() {
                                nav = h.show(&mut rows, &plugin);
                            }
                        });
                    },
                );
                tex.finish(&mut out);
                assert!(nav.is_none());
            };
            draw(&mut panel, &mut focus, &mut textures, 1.25);

            // Pause always_render host, change theme while hidden (150% + high contrast,
            // reduced motion off), then resume: update(themeCss) must strictly precede visible(true).
            panel.host.as_mut().unwrap().pause();
            assert_eq!(
                tokio::time::timeout(Duration::from_secs(2), write_rx.recv()).await.unwrap().unwrap(),
                json!({"action": "visible", "data": false})
            );
            // A real hidden tick must not emit or consume the intermediate
            // revision. Repeated revision changes collapse to the last CSS.
            let interim_prefs = DeckyVisualPrefs::new(DeckySkinTheme::SteamGameMode, true, false, 100);
            panel.publish_live_visual_state(&ctx, interim_prefs, false);
            assert!(read_live_theme_css(&ctx).contains("--aurora-ui-scale-pct: 100%;"));
            live_tick().await;
            assert!(write_rx.try_recv().is_err(), "{lang:?}: intermediate hidden tick");

            // Exercise a late queued SyncLiveTheme that arrives after hide.
            // The matching repeated hide packet is a FIFO witness that the
            // runtime already handled the preceding explicit sync.
            let actions = panel.host.as_ref().unwrap().actions.as_ref().unwrap().clone();
            actions.send(Action::SyncLiveTheme).await.unwrap();
            actions.send(Action::Page(json!({"action": "visible", "data": false}))).await.unwrap();
            drop(actions);
            assert_eq!(
                tokio::time::timeout(Duration::from_secs(2), write_rx.recv()).await.unwrap().unwrap(),
                json!({"action": "visible", "data": false})
            );
            assert!(write_rx.try_recv().is_err(), "{lang:?}: late hidden explicit sync");
            let resume_prefs = DeckyVisualPrefs::new(DeckySkinTheme::SteamGameMode, false, true, 150);
            panel.publish_live_visual_state(&ctx, resume_prefs, false);
            let resume_css = read_live_theme_css(&ctx);
            assert!(resume_css.contains("--aurora-ui-scale-pct: 150%;"));
            assert!(resume_css.contains("--decky-contrast: more;"));
            assert!(!resume_css.contains("transition-duration: 0ms !important;"));
            live_tick().await;
            assert!(write_rx.try_recv().is_err(), "{lang:?}: latest hidden tick");

            // Security state is not cosmetic: lock and unlock still travel
            // on hidden ticks, without leaking/consuming the deferred CSS.
            panel.publish_live_visual_state(&ctx, resume_prefs, true);
            live_tick().await;
            assert_eq!(write_rx.try_recv().unwrap(),
                json!({"action": "update", "data": {"lockScreenActive": true}}));
            live_tick().await;
            assert!(write_rx.try_recv().is_err(), "{lang:?}: unchanged hidden lock");
            panel.publish_live_visual_state(&ctx, resume_prefs, false);
            live_tick().await;
            assert_eq!(write_rx.try_recv().unwrap(),
                json!({"action": "update", "data": {"lockScreenActive": false}}));
            for _ in 0..3 {
                tokio::task::yield_now().await;
            }
            assert!(panel.host.as_ref().unwrap().paused);
            assert!(write_rx.try_recv().is_err());

            panel.host.as_mut().unwrap().resume();
            let pre_show = tokio::time::timeout(Duration::from_secs(2), write_rx.recv())
                .await
                .expect("pre-resume themeCss update")
                .expect("write open");
            let show = tokio::time::timeout(Duration::from_secs(2), write_rx.recv())
                .await
                .expect("visible true")
                .expect("write open");
            assert_eq!(pre_show, json!({"action": "update", "data": {"themeCss": resume_css}}));
            assert_eq!(show, json!({"action": "visible", "data": true}));
            assert!(!panel.host.as_ref().unwrap().paused);
            live_tick().await;
            assert!(write_rx.try_recv().is_err());
            assert!(panel.host.as_mut().unwrap().input(Press::A));
            assert!(write_rx.try_recv().is_err());
            let mailbox = Arc::clone(&panel.host.as_ref().unwrap().frames);
            recv_tx.send(renderer::Event::Frame(renderer::PaintFrame::new(
                ColorImage::filled([4, 4], if lang == i18n::Lang::SimplifiedChinese {
                    Color32::from_rgb(20, 24, 30) // identical rendered pixels
                } else {
                    Color32::from_rgb(42, 24, 30) // changed hidden layout fixture
                }), 2,
            ))).await.unwrap();
            tokio::time::timeout(Duration::from_secs(2), async {
                loop {
                    if mailbox.lock().unwrap().as_ref().is_some_and(|f| f.visibility_epoch == 2) { break; }
                    tokio::task::yield_now().await;
                }
            }).await.expect("current frame mailbox");
            draw(&mut panel, &mut focus, &mut textures, 1.42);
            assert!(panel.host.as_ref().unwrap().resume_painted_frame.is_some());
            assert_eq!(focus.current, Some(qa_id("decky-back")));
            // Move beyond the reveal frame before testing a fresh controller edge.
            draw(&mut panel, &mut focus, &mut textures, 1.50);

            // Running visual_prefs restore (100%, normal contrast, motion restored) pushes
            // immediately before a subsequent gamepad key, and steady-state emits nothing.
            panel.publish_live_visual_state(&ctx, boot_prefs, false);
            let restored_css = read_live_theme_css(&ctx);
            assert_eq!(restored_css, boot_css);
            draw(&mut panel, &mut focus, &mut textures, 1.0);
            assert!(panel.host.as_mut().unwrap().input(Press::A));
            let live_update = tokio::time::timeout(Duration::from_secs(2), write_rx.recv())
                .await
                .expect("running visual_prefs update")
                .expect("write open");
            let key_accept = tokio::time::timeout(Duration::from_secs(2), write_rx.recv())
                .await
                .expect("accept key")
                .expect("write open");
            assert_eq!(live_update, json!({"action": "update", "data": {"themeCss": restored_css}}));
            assert_eq!(key_accept, json!({"action": "key", "data": "accept"}));

            // Unchanged visual_prefs emits no duplicate update.
            panel.publish_live_visual_state(&ctx, boot_prefs, false);
            assert!(panel.host.as_mut().unwrap().input(Press::Move(Dir::Down)));
            assert_eq!(
                tokio::time::timeout(Duration::from_secs(2), write_rx.recv()).await.unwrap().unwrap(),
                json!({"action": "key", "data": "down"})
            );
            assert!(write_rx.try_recv().is_err());

            // External CSS cache invalidation with unchanged prefs still refreshes cache
            // without sending a duplicate themeCss packet when CSS bytes are identical.
            ctx.data_mut(|d| {
                let _ = d.remove_temp::<String>(egui::Id::unique(LIVE_THEME_CTX_KEY));
            });
            panel.publish_live_visual_state(&ctx, boot_prefs, false);
            assert!(panel.host.as_mut().unwrap().input(Press::Move(Dir::Up)));
            assert_eq!(
                tokio::time::timeout(Duration::from_secs(2), write_rx.recv()).await.unwrap().unwrap(),
                json!({"action": "key", "data": "up"})
            );
            assert!(write_rx.try_recv().is_err());
            draw(&mut panel, &mut focus, &mut textures, 1.0);

            // Repeated same-CSS hide/show emits just its visibility packets.
            panel.host.as_mut().unwrap().pause();
            assert_eq!(tokio::time::timeout(Duration::from_secs(2), write_rx.recv()).await.unwrap().unwrap(),
                json!({"action": "visible", "data": false}));
            live_tick().await;
            assert!(write_rx.try_recv().is_err());
            panel.host.as_mut().unwrap().resume();
            assert_eq!(tokio::time::timeout(Duration::from_secs(2), write_rx.recv()).await.unwrap().unwrap(),
                json!({"action": "visible", "data": true}));
            live_tick().await;
            assert!(write_rx.try_recv().is_err());

            // Closing a hidden view must not flush a deferred theme.
            panel.host.as_mut().unwrap().pause();
            assert_eq!(tokio::time::timeout(Duration::from_secs(2), write_rx.recv()).await.unwrap().unwrap(),
                json!({"action": "visible", "data": false}));
            panel.publish_live_visual_state(&ctx, resume_prefs, false);
            live_tick().await;
            assert!(write_rx.try_recv().is_err());
            panel.host = None;
            assert_eq!(
                tokio::time::timeout(Duration::from_secs(2), task).await.unwrap().unwrap(),
                Ok(())
            );
            assert!(write_rx.try_recv().is_err(), "{lang:?}: hidden close must not flush CSS");
        }
    }

    #[test]
    fn m31l_host_sync_live_theme_nonblocking_under_backpressure_pause_and_close() {
        let (mut host, events, mut actions) = harness();
        host.fixture = false;

        // Active host queues lightweight SyncLiveTheme immediately.
        host.sync_live_theme();
        assert!(matches!(actions.try_recv(), Ok(Action::SyncLiveTheme)));
        assert!(actions.try_recv().is_err());

        // Paused host skips SyncLiveTheme and never disrupts visible(false)->visible(true)
        // ordering even under tight queue capacity.
        let (tx, mut tight) = mpsc::channel(2);
        host.actions = Some(tx);
        host.page("update", json!({"fixture": 1}));
        host.page("update", json!({"fixture": 2}));
        host.pause();
        assert!(host.paused && host.hide_pending && host.failure.is_none());
        host.sync_live_theme();
        assert!(matches!(tight.try_recv(), Ok(Action::Page(v)) if v["data"]["fixture"] == 1));
        assert!(matches!(tight.try_recv(), Ok(Action::Page(v)) if v["data"]["fixture"] == 2));
        host.resume();
        assert!(matches!(tight.try_recv(), Ok(Action::Page(v)) if v == json!({"action": "visible", "data": false})));
        assert!(matches!(tight.try_recv(), Ok(Action::Page(v)) if v == json!({"action": "visible", "data": true})));
        assert!(!host.paused && !host.hide_pending && host.failure.is_none());

        // Full queue: sync_live_theme never blocks and never marks the host failed.
        host.page("update", json!({"fixture": 3}));
        host.page("update", json!({"fixture": 4}));
        host.sync_live_theme();
        assert!(host.failure.is_none());
        assert!(matches!(tight.try_recv(), Ok(Action::Page(v)) if v["data"]["fixture"] == 3));
        assert!(matches!(tight.try_recv(), Ok(Action::Page(v)) if v["data"]["fixture"] == 4));
        assert!(tight.try_recv().is_err());

        // Closed actions channel with pending Notice::Back: sync_live_theme does not
        // clobber clean Back termination with Fault::Renderer.
        drop(tight);
        assert!(events.try_send(Notice::Back).is_ok());
        host.sync_live_theme();
        assert!(host.failure.is_none());
        let ctx = host.ctx.clone();
        assert!(matches!(host.update(&ctx), Some(Navigation::Back)));
    }
}

#[cfg(test)]
mod wave4_context_tests {
    use super::live_plugin_view;
    #[test]
    fn only_authenticated_local_views_can_open_a_live_runtime() {
        assert!(live_plugin_view(true, 7, false, true));
        for flags in [(false,7,false,true), (true,0,false,true), (true,7,true,true), (true,7,false,false)] {
            assert!(!live_plugin_view(flags.0, flags.1, flags.2, flags.3));
        }
    }
}

#[cfg(test)]
mod odin_host_link_tests {
    use super::*;

    #[test]
    fn approved_navigation_prefers_native_and_reports_blocked_external() {
        let action = external_navigation_action("https://steamcommunity.com/market/", |_| panic!("native route escaped"));
        assert!(matches!(action, Some(extensions::Action::Navigate { page, arg: None }) if page == "market"));
        assert!(matches!(external_navigation_action("https://example.org/", |_| false), Some(extensions::Action::Toast(_))));
        assert!(matches!(external_navigation_action("file:///a", |_| panic!("unsafe opener")), Some(extensions::Action::Toast(_))));
        assert!(matches!(external_navigation_action("http://127.0.0.1:1337/x", |_| panic!("loader port escaped")), Some(extensions::Action::Toast(_))));
        assert!(matches!(external_navigation_action("http://127.0.0.1:8887/x", |_| panic!("wine cellar port escaped")), Some(extensions::Action::Toast(_))));
        assert!(external_navigation_action("http://127.0.0.1:9090/ui/yacd/", |u| u == "http://127.0.0.1:9090/ui/yacd/").is_none());
        assert!(external_navigation_action("https://example.org/", |_| true).is_none());
    }

    #[test]
    fn loopback_plan_isolates_yacd_from_public_and_blocked_ports() {
        assert!(matches!(
            plan_external_navigation("http://127.0.0.1:9090/ui/yacd/?hostname=127.0.0.1&port=9090&secret=tok"),
            ExternalNavigationPlan::LoopbackWebUi(ref t) if t.port() == 9090 && t.redacted_display() == "127.0.0.1:9090/ui/yacd/"
        ));
        assert!(matches!(
            plan_external_navigation("https://example.org/docs"),
            ExternalNavigationPlan::ExternalBrowser(ref u) if u == "https://example.org/docs"
        ));
        for blocked in [
            "http://127.0.0.1:1337/auth",
            "http://127.0.0.1:8887/api",
            "http://127.0.0.1:47630/",
            "http://127.0.0.1:9090/run/vela-npu/power",
            "file:///etc/passwd",
        ] {
            assert_eq!(plan_external_navigation(blocked), ExternalNavigationPlan::Rejected);
        }
    }

    #[test]
    fn host_loopback_overlay_closes_on_b_and_resumes_plugin_for_qam() {
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        use super::super::{Panel, inventory::Status};
        use crate::bigpicture::focus::{Focus, Place};

        let plugin = Plugin {
            name: "Fixture".into(),
            version: Some("1".into()),
            api_version: Some(1),
            root: false,
            status: Status::Loaded,
            loaded_version: Some("1".into()),
        };
        let screen = Rect::from_min_size(pos2(0., 0.), vec2(720., 540.));
        for lang in [i18n::Lang::SimplifiedChinese, i18n::Lang::English] {
            crate::builtin::with_language(lang, || {
                for s in [1.0_f32, 1.42] {
                    for mouse_close in [false, true] {
                        let (mut host, _events, mut input) = tests::harness();
                        let ctx = host.ctx.clone();
                        let mut textures = crate::test_textures::FrameTextures::default();
                        ctx.data_mut(|d| {
                            d.insert_temp(
                                egui::Id::unique("aurora_active_skin"),
                                crate::bigpicture::steam_skin_switch::ActiveSkin::SteamGameMode,
                            )
                        });
                        host.plugin_name = plugin.name.clone();
                        host.plugin_version = plugin.version.clone();
                        host.image = Some(ctx.load_texture(
                            "original-loaded-parent",
                            ColorImage::filled([4, 4], Color32::BLACK),
                            TextureOptions::LINEAR,
                        ));
                        let original_image = host.image.as_ref().unwrap().id();
                        let mut focus = Focus::default();
                        let origin = qa_id("decky-back");
                        focus.current = Some(origin);
                        host.pause();
                        assert!(
                            matches!(input.try_recv(),Ok(Action::Page(v)) if v==json!({"action":"visible","data":false}))
                        );
                        let target = LoopbackTarget::parse("http://localhost:9090/fixture").unwrap();
                        let (view, mut cmds, _ev_tx, _frames) =
                            LoopbackWebView::test_harness(rt.handle().clone(), target, [640, 400]);
                        host.loopback_view = Some(view);
                        let mut panel = Panel::default();
                        panel.host = Some(host);
                        let route =
                            |panel: &mut Panel, p| panel.input_with_collection_surface(p, Some(origin), || true);
                        // Use the same QAM dispatch used by the controller drain.
                        assert!(route(&mut panel, Press::Move(Dir::Down)));
                        assert_eq!(cmds.try_recv().unwrap(), json!({"action":"key","data":"down"}));
                        assert!(input.try_recv().is_err());
                        let draw = |panel: &mut Panel,
                                    focus: &mut Focus,
                                    tex: &mut crate::test_textures::FrameTextures,
                                    active: bool,
                                    events: Vec<egui::Event>,
                                    post_key: bool| {
                            let mut out = ctx.run_ui(
                                egui::RawInput { screen_rect: Some(screen), events, ..Default::default() },
                                |ui| {
                                    ui.set_clip_rect(screen);
                                    focus.begin_drawer(ui, None, false, |_| false, false);
                                    let host = panel.host.as_mut().unwrap();
                                    if active {
                                        host.resume();
                                    }
                                    let mut rows = DrawerRows {
                                        ui,
                                        theme: &Theme::default(),
                                        focus,
                                        clip: screen,
                                        span: screen.x_range(),
                                        y: 0.,
                                        s,
                                        active,
                                        place: Place::Page,
                                        open_style: false,
                                    };
                                    assert!(host.show(&mut rows, &plugin).is_none());
                                    if post_key {
                                        assert!(route(panel, Press::A));
                                    }
                                },
                            );
                            tex.finish(&mut out);
                        };
                        if mouse_close {
                            draw(&mut panel, &mut focus, &mut textures, true, vec![], false);
                            draw(&mut panel, &mut focus, &mut textures, true, vec![], false);
                            let pos = ctx
                                .read_response(egui::Id::unique("loopback-back"))
                                .unwrap()
                                .interact_rect
                                .center();
                            let button = |pressed| egui::Event::PointerButton {
                                pos,
                                button: egui::PointerButton::Primary,
                                pressed,
                                modifiers: Default::default(),
                            };
                            draw(
                                &mut panel,
                                &mut focus,
                                &mut textures,
                                true,
                                vec![egui::Event::PointerMoved(pos), button(true)],
                                false,
                            );
                            draw(&mut panel, &mut focus, &mut textures, true, vec![button(false)], true);
                        } else {
                            assert!(route(&mut panel, Press::B));
                        }
                        assert!(panel.host.as_ref().unwrap().loopback_view.is_none());
                        assert_eq!(cmds.try_recv().unwrap(), json!({"action":"dispose"}));
                        assert!(cmds.try_recv().is_err());
                        for press in [Press::A, Press::B, Press::Move(Dir::Left)] {
                            assert!(route(&mut panel, press));
                        }
                        assert!(input.try_recv().is_err());
                        // Neither an ordinary prelude nor an inactive paint authorizes
                        // the old renderer. Same-frame trailing input is never replayed.
                        panel.host.as_mut().unwrap().resume();
                        draw(&mut panel, &mut focus, &mut textures, false, vec![], false);
                        assert!(panel.host.as_ref().unwrap().paused);
                        assert!(input.try_recv().is_err());
                        draw(&mut panel, &mut focus, &mut textures, true, vec![], true);
                        assert!(
                            matches!(input.try_recv(),Ok(Action::Page(v)) if v==json!({"action":"visible","data":true}))
                        );
                        assert!(input.try_recv().is_err());
                        assert_eq!(focus.current, Some(origin));
                        assert_eq!(panel.host.as_ref().unwrap().image.as_ref().unwrap().id(), original_image);
                        // Old parent paint let us order show, not forward
                        // input. Only this current renderer frame can reopen it.
                        let host = panel.host.as_ref().unwrap();
                        let mut mailbox = host.frames.lock().unwrap();
                        *mailbox = Some(PaintFrame::new(
                            ColorImage::filled([4, 4], Color32::BLACK), 2,
                        ));
                        drop(mailbox);
                        draw(&mut panel, &mut focus, &mut textures, true, vec![], true);
                        assert!(input.try_recv().is_err(), "parent reveal frame is fenced");
                        let mut fresh = ctx.run_ui(
                            egui::RawInput { screen_rect: Some(screen), ..Default::default() },
                            |_| {
                                assert!(route(&mut panel, Press::A));
                            },
                        );
                        textures.finish(&mut fresh);
                        assert!(
                            matches!(input.try_recv(),Ok(Action::Page(v)) if v==json!({"action":"key","data":"accept"}))
                        );
                        assert!(input.try_recv().is_err());

                        // A different inventory owner must retire the hidden host,
                        // not inherit its pending return or its original image.
                        let host = panel.host.as_mut().unwrap();
                        host.pause();
                        assert!(
                            matches!(input.try_recv(),Ok(Action::Page(v)) if v==json!({"action":"visible","data":false}))
                        );
                        let t = LoopbackTarget::parse("http://localhost:9090/second").unwrap();
                        let (view, mut retired, _state, _frames) =
                            LoopbackWebView::test_harness(rt.handle().clone(), t, [320, 200]);
                        host.loopback_view = Some(view);
                        assert!(host.input(Press::B));
                        assert_eq!(retired.try_recv().unwrap(), json!({"action":"dispose"}));
                        let replacement = Plugin { name: "Different fixture".into(), ..plugin.clone() };
                        assert!(matches!(
                            host.take_terminal_navigation(&replacement),
                            Some(Some(Navigation::Back))
                        ));
                        assert!(host.loopback_return.is_none() && host.image.is_none());
                        while let Ok(action) = input.try_recv() {
                            assert!(
                                !matches!(action,Action::Page(v) if v["action"]=="key" || v==json!({"action":"visible","data":true}))
                            );
                        }
                    }
                }
            });
        }
    }
}
