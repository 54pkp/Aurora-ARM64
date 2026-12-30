//! Trusted synthetic controller. Use actual declarations and the unedited
//! runtime::run (and therefore serve/Queue/rpc/reply) for every scenario.
use super::{
    CALL, CANCEL, CLOSED, H, INPUT_REOPEN, INPUT_RETIRE, NAME, NORMAL, Result, SERVICE, VERSION, W,
    inventory::{Plugin, Status},
    loader, local_bridge::BridgeStatus, pixels, renderer, services,
};
use egui::ColorImage;
use serde_json::{Value, json};
use std::{
    sync::{Arc, Mutex, atomic::Ordering},
    time::Instant,
};
use tokio::sync::mpsc::{self, Receiver, Sender, error::TrySendError};

pub(self) fn ui_language_code() -> &'static str {
    "en"
}

// The offline host-check fixture never reads or writes local shortcuts.
pub(super) mod shortcuts {
    use crate::inventory::Plugin;
    use serde_json::Value;

    #[derive(Clone, Debug)]
    pub(crate) struct Context;

    #[derive(Clone, Debug)]
    pub(crate) enum Operation {}

    #[derive(Clone, Copy, Debug)]
    pub(crate) enum Error {
        Storage,
    }

    impl Error {
        pub(crate) fn client_message(self) -> &'static str {
            "Aurora shortcut service unavailable"
        }
    }

    impl Operation {
        pub(crate) fn is_mutating(&self) -> bool {
            match *self {}
        }

        pub(crate) fn grant_method(&self) -> &'static str {
            match *self {}
        }

        pub(crate) fn canonical_args(&self) -> Vec<Value> {
            match *self {}
        }
    }

    impl Context {
        pub(crate) fn for_view(
            _owner: Option<u64>,
            _plugin: &Plugin,
            _fixture: bool,
            _read_only: bool,
        ) -> Option<Self> {
            None
        }

        pub(crate) fn execute(self, op: Operation) -> Result<Value, Error> {
            match op {}
        }
    }

    pub(crate) fn is_shortcut_method(_method: &str, _args: &Value) -> bool {
        false
    }

    pub(crate) fn parse_request(_method: &str, _args: &Value) -> Result<Operation, Error> {
        Err(Error::Storage)
    }
}

mod i18n_stub {
    macro_rules! t {
        ($s:literal) => {
            $s
        };
    }
    pub(super) use t;
}
use i18n_stub::t;

include!(concat!(env!("OUT_DIR"), "/runtime_module.rs"));
use runtime::Fault;
include!(concat!(env!("OUT_DIR"), "/parent.rs"));

enum Owner {
    Approval,
    Keyboard,
}
pub(super) struct Stale(Owner, Sender<Action>, u64);
type ControllerResult = Result<(Value, Option<Stale>)>;

fn send(actions: &Sender<Action>, action: Action) -> Result<()> {
    actions.try_send(action).map_err(|_| "controller channel")
}

async fn review(events: &mut Receiver<Notice>, id: u64, text: &str) -> Result<Instant> {
    let Some(Notice::Ask(request)) = events.recv().await else {
        return Err("expected trusted review");
    };
    if request.method != "apply_probe"
        || request.id != id
        || request.args != json!([text, 7]).to_string()
        || request.until <= Instant::now()
    {
        return Err("trusted review mismatch");
    }
    Ok(request.until)
}

fn obsolete(tx: &Sender<Action>, id: u64) -> Result<()> {
    match tx.try_send(Action::Decide(id, true)) {
        Err(TrySendError::Closed(_)) => Ok(()),
        _ => Err("stale authorization still reachable"),
    }
}

fn input_action(id: u64, value: &str) -> Action {
    Action::Page(json!({"action":"input","data":{
        "id":id,"value":value,"caret":value.encode_utf16().count(),"submit":false
    }}))
}

async fn drive_input(
    case: &str, actions: Sender<Action>, mut events: Receiver<Notice>, stale: Option<Stale>,
) -> ControllerResult {
    // Only the input fixture opts into alwaysRender. This notice comes from
    // an actual mounted document, never from a timer or a guessed first frame.
    if !matches!(events.recv().await, Some(Notice::AlwaysRender(true))) {
        return Err("input fixture not mounted");
    }
    send(&actions, Action::Page(json!({"action":"key","data":"accept"})))?;
    let Some(Notice::Keyboard(request)) = events.recv().await else {
        return Err("input request missing");
    };
    let id = request["id"].as_u64().ok_or("input request missing")?;
    if id != 1 {
        return Err("unexpected input id");
    }
    if case == INPUT_RETIRE {
        // Retire the native view, leaving an actual JS keyboard outstanding.
        // The drain-only disposed packet carries the revoked keyboard id.
        drop(events);
        actions.closed().await;
        return Ok((json!({"phase":"retired","id":id,"revoked":id,"writes":0}),
                   Some(Stale(Owner::Keyboard, actions, id))));
    }
    let Some(Stale(Owner::Keyboard, old, old_id)) = stale else {
        return Err("missing retired input");
    };
    // Both documents allocated their first number. The retained native
    // sender, not just the number, determines the owner of a late response.
    if id != old_id || !matches!(old.try_send(input_action(old_id, "stale")),
                                 Err(TrySendError::Closed(_))) {
        return Err("retired input still reachable");
    }
    let inspect = |point: &str| Action::Page(json!({
        "action":"emit","data":{"name":"inspect_input","args":[point]}
    }));
    send(&actions, inspect("pristine"))?;
    send(&actions, input_action(id, "fresh"))?;
    send(&actions, input_action(id, "repeat"))?;
    send(&actions, inspect("finished"))?;
    if !matches!(events.recv().await, Some(Notice::Back)) {
        return Err("input fixture did not finish");
    }
    actions.closed().await;
    Ok((json!({"phase":"reopened","id":id,"revoked":null,"writes":1,
               "stale_rejected":true,"replay_ignored":true}), None))
}

async fn drive(
    case: &str,
    actions: Sender<Action>,
    mut events: Receiver<Notice>,
    frames: Arc<Mutex<Option<ColorImage>>>,
    stale: Option<Stale>,
    png: bool,
) -> ControllerResult {
    let started = Instant::now();
    if crate::input_phase(case) {
        return drive_input(case, actions, events, stale).await;
    }
    let review_until = review(&mut events, 1, "拒绝").await?;
    if crate::tcg() {
        eprintln!("first-review-ms={}", started.elapsed().as_millis());
    }
    match case {
        CLOSED => {
            // Close the trusted surface with an unanswered approval. Keep
            // its sender alive, then try it both now and in the next tab.
            drop(events);
            // Queue a late response in the same scheduling turn as closing.
            // It must not reach Loader even before receiver teardown.
            let _ = actions.try_send(Action::Decide(1, true));
            actions.closed().await;
            obsolete(&actions, 1)?;
            Ok((json!({"pending_revoked":true}), Some(Stale(Owner::Approval, actions, 1))))
        }
        NORMAL => {
            let Some(Stale(Owner::Approval, old, id)) = stale else {
                return Err("missing stale sender");
            };
            obsolete(&old, id)?;
            send(&actions, Action::Decide(1, false))?;
            send(&actions, Action::Decide(1, true))?; // already rejected
            review(&mut events, 2, "确认").await?;
            send(&actions, Action::Decide(2, true))?;
            send(&actions, Action::Decide(2, true))?; // already consumed
            let image = pixels::wait(&frames, pixels::Target::Receipt { png }).await?;
            send(
                &actions,
                Action::Page(json!({"action":"key","data":"back"})),
            )?;
            if !matches!(events.recv().await, Some(Notice::Back)) {
                return Err("back not delivered");
            }
            actions.closed().await;
            Ok((
                json!({"reopened_id_isolated":true,"rejected":1,"approved":1,"replays_ignored":2,"back":true,"frame":image}),
                None,
            ))
        }
        CANCEL => {
            send(
                &actions,
                Action::Page(json!({"action":"emit","data":{"name":"expire_probe","args":[]}})),
            )?;
            if !matches!(events.recv().await, Some(Notice::Expired(1))) {
                return Err("JS cancellation not seen by controller");
            }
            send(&actions, Action::Decide(1, true))?;
            if crate::tcg() {
                eprintln!("cancel-ms={}", started.elapsed().as_millis());
            }
            // The JS timer posts cancel before its Promise rejects. Keep the
            // stale decision immediate, then verify the rejection actually
            // reached the real compositor before requesting Back.
            let image = pixels::wait(&frames, pixels::Target::Cancel).await?;
            if crate::tcg() {
                eprintln!("cancel-frame-ms={}", started.elapsed().as_millis());
            }
            send(
                &actions,
                Action::Page(json!({"action":"key","data":"back"})),
            )?;
            if !matches!(events.recv().await, Some(Notice::Back)) {
                return Err("cannot go back after timeout");
            }
            if crate::tcg() {
                eprintln!("cancel-back-ms={}", started.elapsed().as_millis());
            }
            actions.closed().await;
            Ok((
                json!({"watchdog":true,"pending_revoked":true,"back":true,"cancel_frame":image}),
                None,
            ))
        }
        CALL | SERVICE => {
            let kind = if case == CALL { "call" } else { "service" };
            // Keep the original immediate duplicate call. The service replay
            // separately covers the first painted, still unanswered panel.
            let frame = if case == SERVICE {
                let sample = tokio::select! {
                    biased;
                    notice = events.recv() => return Err(match notice {
                        None => "replay closed before frame",
                        Some(Notice::Expired(1)) => "replay review expired",
                        Some(_) => "unexpected notice before replay",
                    }),
                    _ = tokio::time::sleep_until(review_until.into()) => return Err("replay review expired"),
                    sample = pixels::wait(&frames, pixels::Target::Pending) => sample?,
                };
                if Instant::now() >= review_until {
                    return Err("replay review expired");
                }
                Some(sample)
            } else {
                None
            };
            send(
                &actions,
                Action::Page(
                    json!({"action":"emit","data":{"name":"check_duplicate","args":[1,kind]}}),
                ),
            )?;
            if crate::tcg() {
                eprintln!("replay-queued-ms={}", started.elapsed().as_millis());
            }
            // No further host action, close or approval. The duplicate alone
            // must cause a Renderer error and revoke the first request.
            actions.closed().await;
            if events.try_recv().is_ok() {
                return Err("duplicate request reached native UI");
            }
            obsolete(&actions, 1)?;
            let mut trace = json!({"rejected_duplicate":kind,"pending_revoked":true});
            if let Some(frame) = frame {
                trace["pending_frame"] = frame;
            }
            Ok((trace, None))
        }
        _ => Err("case"),
    }
}

pub(super) async fn exercise(case: &str, stale: Option<Stale>, png: bool) -> ControllerResult {
    // Isolate each synthetic case from intentional faults provoked by an earlier
    // case against the same fixture plugin name and reset any lingering mock server.
    super::bundle::select(case);
    runtime::clear_plugin_recovery(NAME);
    loader::reset();
    let plugin = Plugin {
        name: NAME.into(),
        version: Some(VERSION.into()),
        api_version: Some(1),
        root: false,
        status: Status::Loaded,
        loaded_version: Some(VERSION.into()),
    };
    let info = json!({"language":"schinese","messages":{},"check_case":case});
    let (tx, rx) = mpsc::channel(8);
    let (post, events) = mpsc::channel(8);
    let frames = Arc::new(Mutex::new(None));
    let client = runtime::Client {
        modal_hub: None,
        events: post,
        ctx: egui::Context::default(),
        frames: frames.clone(),
        view_read_only: Arc::default(),
    };
    // fixture=false is intentional. Only the in-memory connector exists in
    // this binary, so the complete production authorization path executes.
    // Drop the last event sender as soon as the server exits. Otherwise
    // a failed startup leaves review() waiting until the watchdog fires.
    let server = async move {
        runtime::run_with_hooks(
            plugin,
            info,
            None,
            false,
            false,
            [W, H],
            rx,
            &client,
            None,
            runtime::RuntimeHooks::default(),
        )
        .await
    };
    let controller = drive(case, tx, events, frames, stale, png);
    let began = Instant::now();
    let (result, control) = tokio::join!(server, controller);
    eprintln!("controller-ms={}", began.elapsed().as_millis());
    let wire = loader::finish(case, case == NORMAL).await;
    let renderer = renderer::RESULT.lock().unwrap().take();
    let service_calls = services::CALLS.load(Ordering::SeqCst);
    // Keep independent evidence when a renderer failure masks the controller
    // or wire result. No payload, request ID or plugin text crosses this path.
    if wire.is_err() || (crate::tcg() && matches!(case, CALL | SERVICE)) {
        let runtime = match result {
            Ok(()) => "ok",
            Err(Fault::Renderer) => "renderer",
            Err(Fault::Loader(_)) => "loader",
            Err(Fault::Source) => "source",
        };
        eprintln!("replay-case={case}");
        eprintln!("replay-runtime={runtime}");
        eprintln!(
            "replay-control={}",
            control.as_ref().err().copied().unwrap_or("ok")
        );
        eprintln!("replay-services={service_calls}");
        match &wire {
            Ok(report) => {
                eprintln!("replay-acks={}", report["acknowledgements"]);
                eprintln!("replay-calls={}", report["calls"]);
                eprintln!("replay-connections={}", report["connections"]);
            }
            Err(err) => {
                eprintln!("replay-wire-err={err}");
            }
        }
    }
    let verified = wire?;
    if renderer != Some(Ok(())) {
        eprintln!("renderer status: {renderer:?}");
        return Err("renderer or disposal");
    }
    if service_calls != 0 {
        return Err("duplicate service reached native handler");
    }
    if !matches!(
        (case, result),
        (NORMAL | CLOSED | CANCEL | INPUT_RETIRE | INPUT_REOPEN, Ok(())) | (CALL | SERVICE, Err(Fault::Renderer))
    ) {
        eprintln!("runtime status: {result:?}");
        return Err("runtime lifecycle");
    }
    let (mut trace, old) = control?;
    trace["wire"] = verified;
    trace["dismounted"] = Value::Bool(true);
    Ok((trace, old))
}

// Each load has its own WebKit process, runtime channels, mock Loader and
// observer receipt. Only the old native action sender crosses this boundary.
pub(super) async fn input_reload() -> ControllerResult {
    eprintln!("input-load=retired");
    let ((mut retired, old), timing) = crate::bounded(
        24, "controller watchdog", exercise(INPUT_RETIRE, None, false),
    ).await?;
    if let Some(timing) = timing { retired["tcg"] = timing; }
    eprintln!("input-load=reopened");
    let ((mut reopened, next), timing) = crate::bounded(
        24, "controller watchdog", exercise(INPUT_REOPEN, old, false),
    ).await?;
    if let Some(timing) = timing { reopened["tcg"] = timing; }
    Ok((json!({"dismounted":true,"loads":[retired,reopened]}), next))
}
