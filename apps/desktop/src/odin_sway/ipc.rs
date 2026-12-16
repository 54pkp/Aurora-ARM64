//! Listen to window transitions from the private compositor only. Ignore
//! titles. Never read command lines or process environments. Commands use a
//! separate request/reply socket and fixed selectors with numeric IDs.
use super::{
    Result,
    focus::{
        Process, Reason, View, Watch,
        split::{Lease, Plan, RESTORE_WAIT},
    },
};
use serde_json::Value;
use std::time::{Duration, Instant};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
#[cfg(target_os = "linux")]
use tokio::net::UnixStream;

const RUN_COMMAND: u32 = 0;
const SUBSCRIBE: u32 = 2;
const GET_OUTPUTS: u32 = 3;
const GET_TREE: u32 = 4;
const WORKSPACE: u32 = 0x80000000;
const OUTPUT: u32 = 0x80000001;
const WINDOW: u32 = 0x80000003;

/// Coalesce the initial layout burst after a new mapping or fullscreen exit.
#[cfg(test)]
const DEBOUNCE: Duration = Duration::from_millis(40);
#[cfg(not(test))]
const DEBOUNCE: Duration = Duration::from_millis(85);
/// Cap restore delay in unit tests so async scenarios finish rapidly.
#[cfg(test)]
const RESTORE_DELAY: Duration = Duration::from_millis(20);
const ACTION_TIMEOUT: Duration = Duration::from_millis(800);
#[cfg(target_os = "linux")]
const IPC_CONNECT_TIMEOUT: Duration = Duration::from_millis(500);
#[cfg(test)]
const IPC_WRITE_TIMEOUT: Duration = Duration::from_millis(200);
#[cfg(not(test))]
const IPC_WRITE_TIMEOUT: Duration = Duration::from_millis(400);
#[cfg(test)]
const IPC_READ_TIMEOUT: Duration = Duration::from_millis(300);
#[cfg(not(test))]
const IPC_READ_TIMEOUT: Duration = Duration::from_millis(600);
#[cfg(test)]
const REFOCUS_DEDUPE_WINDOW: Duration = Duration::from_millis(120);
#[cfg(not(test))]
const REFOCUS_DEDUPE_WINDOW: Duration = Duration::from_millis(150);

#[derive(Default)]
struct RefocusDedupe {
    last: Option<(View, Instant)>,
}

impl RefocusDedupe {
    fn is_duplicate(&self, target: View, now: Instant) -> bool {
        self.last
            .is_some_and(|(view, at)| view == target && now.saturating_duration_since(at) < REFOCUS_DEDUPE_WINDOW)
    }

    fn record(&mut self, target: View, now: Instant) {
        self.last = Some((target, now));
    }

    fn clear(&mut self) {
        self.last = None;
    }
}

#[derive(Clone, Copy)]
enum Action {
    Focus(Reason),
    Park(View),
    Restore,
}

struct Restore {
    /// When the game window closed. The scope wait is bounded from here, so
    /// re-reading the tree on unrelated events cannot postpone it.
    since: Instant,
}

enum Outcome {
    Parked(Lease),
    Restore(RestoreFlow),
}

enum RestoreFlow {
    /// The leased launcher is back on its workspace or no longer ours to
    /// manage. Stop holding the lease.
    Release,
    /// The user is using the home workspace, another window is in the way, the
    /// output is not ready, or the tree changed while we looked. Keep the
    /// lease and retry from the next relevant event.
    Wait,
}

const MAGIC: &[u8; 6] = b"i3-ipc";

async fn recv_header<S: AsyncRead + Unpin>(s: &mut S) -> Result<(usize, u32)> {
    let mut header = [0; 14];
    s.read_exact(&mut header).await?;
    if &header[..6] != MAGIC {
        return Err("invalid Sway IPC header".into());
    }
    let len = u32::from_ne_bytes(header[6..10].try_into()?) as usize;
    let kind = u32::from_ne_bytes(header[10..14].try_into()?);
    if len > 2 * 1024 * 1024 {
        return Err("unexpected IPC payload size".into());
    }
    Ok((len, kind))
}

async fn recv_body<S: AsyncRead + Unpin>(s: &mut S, len: usize) -> Result<Value> {
    let mut body = vec![0; len];
    s.read_exact(&mut body).await?;
    Ok(serde_json::from_slice(&body)?)
}

async fn recv<S: AsyncRead + Unpin>(s: &mut S) -> Result<(u32, Value)> {
    let (len, kind) = recv_header(s).await?;
    Ok((kind, recv_body(s, len).await?))
}

async fn recv_event<S: AsyncRead + Unpin>(s: &mut S) -> Result<(u32, Value)> {
    let (len, kind) = recv_header(s).await?;
    let value = tokio::time::timeout(IPC_READ_TIMEOUT, recv_body(s, len))
        .await
        .map_err(|_| "Sway IPC event payload read timed out")??;
    Ok((kind, value))
}

async fn request_with_timeout<S: AsyncRead + AsyncWrite + Unpin>(
    s: &mut S,
    kind: u32,
    body: &str,
    write_timeout: Duration,
    read_timeout: Duration,
) -> Result<Value> {
    let mut bytes = Vec::with_capacity(14 + body.len());
    bytes.extend_from_slice(MAGIC);
    bytes.extend_from_slice(&u32::try_from(body.len())?.to_ne_bytes());
    bytes.extend_from_slice(&kind.to_ne_bytes());
    bytes.extend_from_slice(body.as_bytes());
    tokio::time::timeout(write_timeout, async {
        s.write_all(&bytes).await?;
        s.flush().await
    })
    .await
    .map_err(|_| "Sway IPC write timed out")??;
    let (response, value) = tokio::time::timeout(read_timeout, recv(s))
        .await
        .map_err(|_| "Sway IPC read timed out")??;
    if response != kind {
        return Err("unexpected IPC response".into());
    }
    Ok(value)
}

async fn request<S: AsyncRead + AsyncWrite + Unpin>(s: &mut S, kind: u32, body: &str) -> Result<Value> {
    request_with_timeout(s, kind, body, IPC_WRITE_TIMEOUT, IPC_READ_TIMEOUT).await
}

async fn run_command<S: AsyncRead + AsyncWrite + Unpin>(s: &mut S, cmd: &str) -> Result<Value> {
    if super::command_toggles_dpms(cmd) {
        return Err("refusing DPMS or output power toggle on Odin 3 DSI panel".into());
    }
    request(s, RUN_COMMAND, cmd).await
}

pub(super) async fn outputs<S: AsyncRead + AsyncWrite + Unpin>(s: &mut S) -> Result<Value> {
    request(s, GET_OUTPUTS, "").await
}

pub(super) async fn window_tree<S: AsyncRead + AsyncWrite + Unpin>(s: &mut S) -> Result<Value> {
    request(s, GET_TREE, "").await
}

pub(super) struct Events<S> {
    stream: S,
    commands: S,
}

#[cfg(test)]
impl<S> Events<S> {
    pub(super) fn mock_connection(stream: S, commands: S) -> Self {
        Self { stream, commands }
    }
}

#[cfg(target_os = "linux")]
impl Events<UnixStream> {
    pub(super) async fn connect(path: &str, pid: u32) -> Result<Self> {
        let mut stream = tokio::time::timeout(IPC_CONNECT_TIMEOUT, UnixStream::connect(path))
            .await
            .map_err(|_| "Sway IPC event socket connect timed out")??;
        let commands = tokio::time::timeout(IPC_CONNECT_TIMEOUT, UnixStream::connect(path))
            .await
            .map_err(|_| "Sway IPC command socket connect timed out")??;
        for fd in [&stream, &commands] {
            let cred = fd.peer_cred()?;
            // SAFETY: geteuid has no preconditions.
            if cred.pid() != Some(pid as i32) || cred.uid() != unsafe { libc::geteuid() } {
                return Err("IPC peer changed".into());
            }
        }
        if request(&mut stream, SUBSCRIBE, r#"["window","workspace","output"]"#).await?["success"] != true {
            return Err("window event subscription failed".into());
        }
        Ok(Self { stream, commands })
    }

    pub(super) async fn follow(mut self, pid: u32, headless: bool) {
        let enabled = std::env::var_os("AURORA_GAME_FOCUS").as_deref() != Some(std::ffi::OsStr::new("0"));
        let watch = Watch::new(pid, move |p| if enabled { super::focus::process(p, pid) } else { None });
        if let Err(e) = self.run(pid, watch, headless).await {
            // An unavailable window manager interface must never kill games.
            eprintln!("aurora-sway: window events stopped: {e}");
        }
        std::future::pending::<()>().await
    }

}

fn park_split_enabled(headless: bool, value: Option<&std::ffi::OsStr>) -> bool {
    super::drm_default_enabled(headless, value)
}

impl<S: AsyncRead + AsyncWrite + Unpin> Events<S> {
    pub(super) async fn run<F: Fn(u32) -> Option<Process>>(
        &mut self,
        pid: u32,
        watch: Watch<F>,
        headless: bool,
    ) -> Result<()> {
        // Default-enable workspace parking on real --drm sessions unless
        // explicitly disabled with AURORA_SWAY_PARK_SPLIT=0; keep --virtual opt-in.
        let park_split = park_split_enabled(headless, std::env::var_os(super::PARK_SPLIT).as_deref());
        self.run_with(pid, watch, park_split).await
    }

    pub(super) async fn run_with<F: Fn(u32) -> Option<Process>>(
        &mut self,
        pid: u32,
        mut watch: Watch<F>,
        park_split: bool,
    ) -> Result<()> {
        // A pending Focus correction or Park move can be coalesced. Restore
        // is driven by the same timer, but keeps its lease until the game's
        // launch scope is gone and the tree says it is safe to return.
        let mut pending: Option<(tokio::time::Instant, Action)> = None;
        let mut parked: Option<Lease> = None;
        let mut restore: Option<Restore> = None;
        let mut launcher_dedupe = RefocusDedupe::default();
        let mut launcher_restore_pending = false;
        loop {
            // recv_event() uses read_exact. Keep the partially read frame across
            // timer firings instead of losing bytes to select cancellation.
            let packet = recv_event(&mut self.stream);
            tokio::pin!(packet);
            let (kind, event) = loop {
                let Some((deadline, reason)) = pending else {
                    break packet.await?;
                };
                tokio::select! {
                    biased;
                    frame = &mut packet => break frame?,
                    _ready = async {
                        tokio::time::sleep_until(deadline).await;
                        if let (Action::Restore, Some(lease), Some(state)) =
                            (reason, parked.as_ref(), restore.as_ref())
                        {
                            // Bound the scope wait. The tree check below still
                            // verifies that no game window is visible.
                            return lease.settled(state.since, RESTORE_WAIT).await;
                        }
                        true
                    } => {
                        pending = None;
                        let action = async {
                            match reason {
                                Action::Focus(why) => {
                                    correct(&mut self.commands, &mut watch, why).await?;
                                    Ok::<Option<Outcome>, Box<dyn std::error::Error>>(None)
                                }
                                Action::Park(game) => Ok(park(&mut self.commands, &watch, game).await?.map(Outcome::Parked)),
                                Action::Restore => {
                                    let flow = match parked.as_ref() {
                                        Some(lease) => restore_now(&mut self.commands, &watch, lease).await?,
                                        None => RestoreFlow::Release,
                                    };
                                    Ok(Some(Outcome::Restore(flow)))
                                }
                            }
                        };
                        // The scope wait happens before this timeout, so a
                        // restore action is only a few local requests. A
                        // timeout here is a real IPC failure: stop tracking
                        // rather than risk reading a desynchronised reply.
                        let outcome = tokio::time::timeout(ACTION_TIMEOUT, action).await??;
                        match outcome {
                            Some(Outcome::Parked(lease)) => {
                                parked = Some(lease);
                                restore = None;
                            }
                            Some(Outcome::Restore(RestoreFlow::Release)) => {
                                parked = None;
                                restore = None;
                            }
                            Some(Outcome::Restore(RestoreFlow::Wait)) | None => {}
                        }
                    }
                }
            };
            if kind != WINDOW {
                if let Some(lease) = parked.as_ref() {
                    // Focus and output changes are not interruptions. Keep the
                    // lease; only re-check whether it is now safe to restore.
                    if restore.is_some() {
                        let relevant = kind == OUTPUT
                            || (kind == WORKSPACE
                                && matches!(
                                    event["change"].as_str(),
                                    Some("focus" | "init" | "empty" | "move" | "rename")
                                ));
                        if relevant && !matches!(pending, Some((_, Action::Restore))) {
                            pending = Some((tokio::time::Instant::now(), Action::Restore));
                        }
                    } else if kind == OUTPUT
                        && lease.populated() == Some(false)
                        && !watch.scope_open(lease.pair.scope())
                    {
                        // A parked game may have exited while suspended; restore
                        // the launcher once the output returns and the scope is empty.
                        restore = Some(Restore { since: Instant::now() });
                        pending = Some((tokio::time::Instant::now(), Action::Restore));
                    }
                    continue;
                }
                if kind == OUTPUT || (kind == WORKSPACE && !matches!(event["change"].as_str(), Some("init" | "empty"))) {
                    if !matches!(pending, Some((_, Action::Focus(_)))) {
                        pending = None;
                    }
                }
                if kind == OUTPUT && pending.is_none() {
                    let restored = tokio::time::timeout(
                        ACTION_TIMEOUT,
                        restore_launcher_if_needed(
                            &mut self.commands,
                            pid,
                            watch.launcher_app_id(),
                            &mut launcher_dedupe,
                            Instant::now(),
                            "aurora-sway: launcher no longer eligible after output wake",
                        ),
                    )
                    .await
                    .map_err(|_| "Sway IPC launcher restore timed out")??;
                    if restored {
                        launcher_restore_pending = false;
                    }
                }
                continue;
            }
            let now = Instant::now();
            let close = event["change"] == "close";
            let view = View::from(&event["container"]);
            if let Some(lease) = parked.as_ref() {
                let pair = lease.pair.clone();
                watch.event(&event, now);
                if close && view == Some(pair.launcher()) {
                    // Nothing to bring back.
                    parked = None;
                    restore = None;
                    pending = None;
                } else if restore.is_some() {
                    // The user may have returned to the launcher's workspace,
                    // or another window may have appeared or closed. Re-read
                    // the tree instead of interpreting each event.
                    if matches!(
                        event["change"].as_str(),
                        Some("close" | "new" | "focus" | "fullscreen_mode" | "floating" | "move")
                    ) && !matches!(pending, Some((_, Action::Restore)))
                    {
                        pending = Some((tokio::time::Instant::now(), Action::Restore));
                    }
                } else if close && view == Some(pair.game()) {
                    // Window destruction can precede the last process in the
                    // launch scope. If the scope has already exited cleanly,
                    // restore Aurora Home immediately (`Duration::ZERO`);
                    // otherwise wait briefly, then watch the scope retire.
                    let delay = super::restore_delay_for_scope(
                        lease.populated(),
                        watch.scope_open(pair.scope()),
                    );
                    #[cfg(test)]
                    let delay = delay.min(RESTORE_DELAY);
                    restore = Some(Restore { since: Instant::now() });
                    pending = Some((tokio::time::Instant::now() + delay, Action::Restore));
                }
                continue;
            }
            if event["change"] == "new" && view.is_some_and(|v| v.pid != pid) {
                launcher_dedupe.clear();
                launcher_restore_pending = false;
            } else if view.is_some_and(|v| v.pid == pid) {
                if event["change"] == "fullscreen_mode" {
                    if event["container"]["fullscreen_mode"] == 0 {
                        launcher_dedupe.clear();
                    } else if event["container"]["fullscreen_mode"] == 1 {
                        launcher_restore_pending = false;
                    }
                } else if event["change"] == "focus" && matches!(pending, Some((_, Action::Focus(_)))) {
                    pending = None;
                }
            }
            if close || event["change"] == "new" {
                let cancel = match pending {
                    // A game window closing makes a queued move pointless; a
                    // dialog mapping or closing does not. Let split_pair()
                    // validate the scene when the timer fires.
                    Some((_, Action::Park(game))) => close && view == Some(game),
                    _ => true,
                };
                if cancel {
                    pending = None;
                }
            }
            let split = if park_split { watch.split_trigger(&event, now) } else { None };
            let focus = watch.event(&event, now).map(Action::Focus);
            // A pending park is a structural repair of the split. Closing an
            // in-process dialog must not replace it with a fullscreen replay.
            let keep_park = matches!(pending, Some((_, Action::Park(_))));
            let reason = match (focus, split) {
                (Some(_), _) if keep_park => None,
                (Some(why), Some(_)) => Some(why),
                (Some(why), None) => Some(why),
                (None, split) => split.map(Action::Park),
            };
            if let Some(reason) = reason {
                // Sway emits new before evaluating floating rules and
                // fullscreen requests. Coalesce the initial resize burst.
                pending = Some((tokio::time::Instant::now() + DEBOUNCE, reason));
            }
            if close {
                let restored = tokio::time::timeout(
                    ACTION_TIMEOUT,
                    restore_launcher_if_needed(
                        &mut self.commands,
                        pid,
                        watch.launcher_app_id(),
                        &mut launcher_dedupe,
                        now,
                        "aurora-sway: launcher no longer eligible",
                    ),
                )
                .await
                .map_err(|_| "Sway IPC launcher restore timed out")??;
                if restored {
                    launcher_restore_pending = false;
                } else if view.is_some_and(|v| v.pid != pid) && !watch.has_mapped_games() {
                    launcher_restore_pending = true;
                }
            } else if launcher_restore_pending
                && view.is_some_and(|v| v.pid == pid)
                && event["change"] == "focus"
                && event["container"]["fullscreen_mode"] == 0
            {
                let restored = tokio::time::timeout(
                    ACTION_TIMEOUT,
                    restore_launcher_if_needed(
                        &mut self.commands,
                        pid,
                        watch.launcher_app_id(),
                        &mut launcher_dedupe,
                        now,
                        "aurora-sway: launcher no longer eligible after focus return",
                    ),
                )
                .await
                .map_err(|_| "Sway IPC launcher restore timed out")??;
                if restored {
                    launcher_restore_pending = false;
                }
            }
        }
    }
}

async fn park<F: Fn(u32) -> Option<Process>, S: AsyncRead + AsyncWrite + Unpin>(
    s: &mut S,
    watch: &Watch<F>,
    game: View,
) -> Result<Option<Lease>> {
    let Some(pair) = watch.split_pair(&window_tree(s).await?, game, Instant::now()) else { return Ok(None) };
    let Some(lease) = watch.pin_split(pair.clone()) else { return Ok(None) };
    if watch.split_pair(&window_tree(s).await?, game, Instant::now()) != Some(pair.clone()) || lease.populated() != Some(true) {
        return Ok(None);
    }
    let reply = run_command(s, &pair.park_command()).await?;
    Ok((reply[0]["success"] == true).then_some(lease))
}

/// Bring the parked launcher back only when a fresh tree says it is safe, and
/// verify the tree again between deciding and issuing a command. Every step is
/// idempotent: the result of a move is checked by planning again from a new
/// tree, rather than assuming Sway's reply described the final state.
async fn restore_now<F: Fn(u32) -> Option<Process>, S: AsyncRead + AsyncWrite + Unpin>(
    s: &mut S,
    watch: &Watch<F>,
    lease: &Lease,
) -> Result<RestoreFlow> {
    let pair = &lease.pair;
    // After the grace window, still refuse while a live window from this
    // launch remains mapped (for example a dialog belonging to the game).
    if lease.populated() != Some(false) && watch.scope_open(pair.scope()) {
        return Ok(RestoreFlow::Wait);
    }
    for _ in 0..3 {
        let plan = pair.plan(&window_tree(s).await?);
        match &plan {
            Plan::Done => return Ok(RestoreFlow::Release),
            Plan::Wait => return Ok(RestoreFlow::Wait),
            Plan::Move { from, to } => {
                if pair.plan(&window_tree(s).await?) != plan {
                    continue;
                }
                let Some(command) = pair.restore_command(from, to) else {
                    return Ok(RestoreFlow::Wait);
                };
                if run_command(s, &command).await?[0]["success"] != true {
                    return Ok(RestoreFlow::Wait);
                }
            }
            Plan::ShowHome { .. } => {
                if pair.plan(&window_tree(s).await?) != plan {
                    continue;
                }
                if !fullscreen(s, pair.launcher()).await? {
                    return Ok(RestoreFlow::Wait);
                }
            }
        }
    }
    Ok(RestoreFlow::Wait)
}

// Numeric selectors only. Sway's workspace fullscreen operation also focuses
// the destination. Never issue a separate focus against an unverified view.
async fn fullscreen<S: AsyncRead + AsyncWrite + Unpin>(commands: &mut S, v: View) -> Result<bool> {
    let reply = run_command(
        commands,
        &format!("[con_id={} pid={} tiling] fullscreen enable", v.id, v.pid),
    )
    .await?;
    Ok(reply[0]["success"] == true)
}

async fn fullscreen_borderless<S: AsyncRead + AsyncWrite + Unpin>(commands: &mut S, v: View) -> Result<bool> {
    let reply = run_command(
        commands,
        &format!("[con_id={} pid={}] border none, fullscreen enable", v.id, v.pid),
    )
    .await?;
    Ok(reply[0]["success"] == true)
}

async fn focus_fullscreen_borderless<S: AsyncRead + AsyncWrite + Unpin>(commands: &mut S, v: View) -> Result<bool> {
    let reply = run_command(
        commands,
        &format!("[con_id={} pid={}] border none, focus, fullscreen enable", v.id, v.pid),
    )
    .await?;
    Ok(reply[0]["success"] == true)
}

async fn correct<F: Fn(u32) -> Option<Process>, S: AsyncRead + AsyncWrite + Unpin>(
    commands: &mut S,
    watch: &mut Watch<F>,
    reason: Reason,
) -> Result<()> {
    let tree = window_tree(commands).await?;
    let Some(target) = watch.select(&tree, reason, Instant::now()) else {
        return Ok(());
    };
    // Verify the scope, process identity, launcher, and scene again. In
    // particular a modal mapping invalidates even a pending correction.
    let fresh = window_tree(commands).await?;
    if watch.select(&fresh, reason, Instant::now()) != Some(target) {
        return Ok(());
    }
    watch.consume(reason);
    #[cfg(test)]
    eprintln!("focus probe correction");
    let ok = match reason {
        Reason::XwaylandGame { .. } => fullscreen_borderless(commands, target).await?,
        Reason::SteamHandoffGame { .. } => focus_fullscreen_borderless(commands, target).await?,
        Reason::Console { .. } | Reason::Return { .. } | Reason::RefocusGame { .. } => fullscreen(commands, target).await?,
    };
    if !ok {
        eprintln!("aurora-sway: game no longer eligible");
    }
    Ok(())
}

async fn restore_launcher_if_needed<S: AsyncRead + AsyncWrite + Unpin>(
    commands: &mut S,
    pid: u32,
    launcher: &str,
    dedupe: &mut RefocusDedupe,
    now: Instant,
    ineligible_msg: &str,
) -> Result<bool> {
    let tree = window_tree(commands).await?;
    let Some(id) = restore_target(&tree, pid, launcher) else {
        return Ok(false);
    };
    let target = View { id, pid };
    if dedupe.is_duplicate(target, now) {
        return Ok(true);
    }
    if fullscreen(commands, target).await? {
        dedupe.record(target, now);
        Ok(true)
    } else {
        eprintln!("{ineligible_msg}");
        Ok(false)
    }
}

fn restore_target(tree: &Value, pid: u32, launcher: &str) -> Option<u64> {
    // A dialog or another game might still be present. Restrict restoration
    // to one focused native launcher on the active workspace.
    if tree["type"] == "workspace" {
        fn windows<'a>(node: &'a Value, found: &mut Vec<&'a Value>) {
            if node["pid"].is_u64() || node["shell"].is_string() {
                found.push(node);
            }
            for list in ["nodes", "floating_nodes"] {
                for child in node[list].as_array().into_iter().flatten() {
                    windows(child, found);
                }
            }
        }
        let mut views = vec![];
        windows(tree, &mut views);
        let [v] = views.as_slice() else {
            return None;
        };
        return (v["pid"] == pid
            && v["app_id"] == launcher
            && v["type"] == "con"
            && v["shell"] == "xdg_shell"
            && v["focused"] == true
            && v["fullscreen_mode"] == 0)
            .then(|| v["id"].as_u64())
            .flatten()
            .filter(|&id| id > 0 && id <= i32::MAX as u64);
    }
    tree["nodes"]
        .as_array()?
        .iter()
        .find_map(|child| restore_target(child, pid, launcher))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn only_restore_a_sole_focused_native_launcher() {
        let view =
            json!({"pid":42,"id":301,"type":"con","shell":"xdg_shell","app_id":"SteamInRust","focused":true,"fullscreen_mode":0});
        let mut tree = json!({"type":"workspace","nodes":[view]});
        assert_eq!(restore_target(&tree, 42, "SteamInRust"), Some(301));
        assert_eq!(restore_target(&tree, 99, "SteamInRust"), None);
        for (key, val) in [
            ("focused", json!(false)),
            ("app_id", json!("Other")),
            ("fullscreen_mode", json!(1)),
            ("shell", json!("xwayland")),
            ("id", json!("301; exit")),
            ("id", json!(0)),
        ] {
            let mut altered = tree.clone();
            altered["nodes"][0][key] = val;
            assert_eq!(restore_target(&altered, 42, "SteamInRust"), None);
        }
        tree["floating_nodes"] = json!([{"pid":43}]);
        assert_eq!(restore_target(&tree, 42, "SteamInRust"), None);
    }
    #[test]
    fn reject_garbage_and_unbounded_lengths_before_allocation() {
        tokio::runtime::Builder::new_current_thread()
            .enable_io()
            .build()
            .unwrap()
            .block_on(async {
                for tag in [b"i3-ipc", b"broken"] {
                    let (mut tx, mut rx) = tokio::io::duplex(1024);
                    tx.write_all(tag).await.unwrap();
                    tx.write_all(&u32::MAX.to_ne_bytes()).await.unwrap();
                    tx.write_all(&0u32.to_ne_bytes()).await.unwrap();
                    assert!(recv(&mut rx).await.is_err());
                }
            })
    }

    #[test]
    fn drm_enables_split_parking_unless_explicitly_zero() {
        use std::ffi::OsStr;

        assert!(park_split_enabled(false, None));
        assert!(park_split_enabled(false, Some(OsStr::new("1"))));
        assert!(park_split_enabled(false, Some(OsStr::new(""))));
        assert!(park_split_enabled(false, Some(OsStr::new("yes"))));
        assert!(!park_split_enabled(false, Some(OsStr::new("0"))));

        assert!(!park_split_enabled(true, None));
        assert!(!park_split_enabled(true, Some(OsStr::new("0"))));
        assert!(!park_split_enabled(true, Some(OsStr::new(""))));
        assert!(!park_split_enabled(true, Some(OsStr::new("yes"))));
        assert!(park_split_enabled(true, Some(OsStr::new("1"))));
    }

    #[test]
    fn run_command_rejects_dpms_and_power_toggles_before_writing_to_ipc() {
        tokio::runtime::Builder::new_current_thread()
            .enable_io()
            .build()
            .unwrap()
            .block_on(async {
                for forbidden in [
                    "output DSI-1 dpms off",
                    "output DSI-1 dpms on",
                    "output DSI-1 power off",
                    "output * power toggle",
                    "output DSI-1 disable",
                ] {
                    let (mut client, mut server) = tokio::io::duplex(256);
                    assert!(run_command(&mut client, forbidden).await.is_err());
                    drop(client);
                    let mut buf = Vec::new();
                    server.read_to_end(&mut buf).await.unwrap();
                    assert!(buf.is_empty(), "must not transmit forbidden IPC command: {forbidden}");
                }
            });
    }

    fn ipc_packet(kind: u32, v: &Value) -> Vec<u8> {
        let raw = serde_json::to_vec(v).unwrap();
        [
            MAGIC.as_slice(),
            &(raw.len() as u32).to_ne_bytes(),
            &kind.to_ne_bytes(),
            &raw,
        ]
        .concat()
    }

    async fn ipc_exchange(
        command: &mut tokio::io::DuplexStream,
        kind: u32,
        want: &str,
        response: &Value,
    ) {
        let mut header = [0u8; 14];
        tokio::time::timeout(Duration::from_secs(2), command.read_exact(&mut header))
            .await
            .expect("timed out waiting for Sway IPC")
            .unwrap();
        assert_eq!(&header[..6], MAGIC);
        assert_eq!(u32::from_ne_bytes(header[10..14].try_into().unwrap()), kind);
        assert_eq!(u32::from_ne_bytes(header[6..10].try_into().unwrap()) as usize, want.len());
        let mut body = vec![0u8; want.len()];
        command.read_exact(&mut body).await.unwrap();
        assert_eq!(body, want.as_bytes());
        command.write_all(&ipc_packet(kind, response)).await.unwrap();
    }

    #[tokio::test(flavor = "current_thread")]
    async fn request_with_timeout_bounds_stalled_read_and_write() {
        // Stalled read: peer accepts request bytes but never replies.
        let (mut client, _stalled_server) = tokio::io::duplex(256);
        let err = request_with_timeout(
            &mut client,
            GET_TREE,
            "",
            Duration::from_millis(50),
            Duration::from_millis(30),
        )
        .await
        .unwrap_err();
        assert!(err.to_string().contains("read timed out"), "unexpected error: {err}");

        // Stalled write: payload exceeds duplex buffer and peer never reads.
        let (mut client, _stalled_server) = tokio::io::duplex(16);
        let large_body = "x".repeat(256);
        let err = request_with_timeout(
            &mut client,
            RUN_COMMAND,
            &large_body,
            Duration::from_millis(30),
            Duration::from_millis(50),
        )
        .await
        .unwrap_err();
        assert!(err.to_string().contains("write timed out"), "unexpected error: {err}");
    }

    #[tokio::test(flavor = "current_thread")]
    async fn recv_event_times_out_on_stalled_payload() {
        let (mut tx, mut rx) = tokio::io::duplex(256);
        tx.write_all(MAGIC).await.unwrap();
        tx.write_all(&32u32.to_ne_bytes()).await.unwrap();
        tx.write_all(&WINDOW.to_ne_bytes()).await.unwrap();
        let err = recv_event(&mut rx).await.unwrap_err();
        assert!(
            err.to_string().contains("event payload read timed out"),
            "unexpected error: {err}"
        );
    }

    #[test]
    fn refocus_dedupe_suppresses_duplicates_until_cleared_or_expired() {
        let mut dedupe = RefocusDedupe::default();
        let target = View { id: 7, pid: 57 };
        let other = View { id: 8, pid: 57 };
        let now = Instant::now();

        assert!(!dedupe.is_duplicate(target, now));
        dedupe.record(target, now);
        assert!(dedupe.is_duplicate(target, now));
        assert!(!dedupe.is_duplicate(other, now));
        assert!(!dedupe.is_duplicate(target, now + REFOCUS_DEDUPE_WINDOW));

        dedupe.record(target, now);
        dedupe.clear();
        assert!(!dedupe.is_duplicate(target, now));
    }

    #[tokio::test(flavor = "current_thread")]
    async fn game_sigkill_with_delayed_launcher_focus_restores_and_deduplicates() {
        const APP: u32 = 57;
        let (mut compositor, stream) = tokio::io::duplex(64 * 1024);
        let (mut control, commands) = tokio::io::duplex(64 * 1024);
        let mut events = Events::mock_connection(stream, commands);
        let watch = Watch::new(APP, |_| None);

        let unfocused_tree = json!({
            "type": "workspace",
            "nodes": [{
                "pid": APP, "id": 7, "type": "con", "shell": "xdg_shell",
                "app_id": "SteamInRust", "focused": false, "fullscreen_mode": 0
            }]
        });
        let focused_tree = json!({
            "type": "workspace",
            "nodes": [{
                "pid": APP, "id": 7, "type": "con", "shell": "xdg_shell",
                "app_id": "SteamInRust", "focused": true, "fullscreen_mode": 0
            }]
        });

        let scenario = async {
            // Game dies via SIGKILL before Sway updates focus to Aurora.
            compositor
                .write_all(&ipc_packet(
                    WINDOW,
                    &json!({"change":"close","container":{"id":216,"pid":201,"fullscreen_mode":0}}),
                ))
                .await
                .unwrap();
            ipc_exchange(&mut control, GET_TREE, "", &unfocused_tree).await;

            // Sway transfers focus to Aurora moments later: must restore fullscreen once.
            compositor
                .write_all(&ipc_packet(
                    WINDOW,
                    &json!({"change":"focus","container":{"id":7,"pid":APP,"fullscreen_mode":0}}),
                ))
                .await
                .unwrap();
            ipc_exchange(&mut control, GET_TREE, "", &focused_tree).await;
            ipc_exchange(
                &mut control,
                RUN_COMMAND,
                "[con_id=7 pid=57 tiling] fullscreen enable",
                &json!([{"success":true}]),
            )
            .await;

            // Companion window closes immediately after: dedupe suppresses redundant fullscreen IPC.
            compositor
                .write_all(&ipc_packet(
                    WINDOW,
                    &json!({"change":"close","container":{"id":217,"pid":202,"fullscreen_mode":0}}),
                ))
                .await
                .unwrap();
            ipc_exchange(&mut control, GET_TREE, "", &focused_tree).await;
            let mut probe = [0u8; 1];
            assert!(
                tokio::time::timeout(Duration::from_millis(60), control.read(&mut probe))
                    .await
                    .is_err(),
                "must not flood duplicate fullscreen enable commands"
            );
        };

        tokio::select! {
            state = events.run_with(APP, watch, false) => panic!("observer ended early: {state:?}"),
            done = tokio::time::timeout(Duration::from_secs(2), scenario) => done.unwrap(),
        }
    }

    #[tokio::test(flavor = "current_thread")]
    async fn launcher_focus_cancels_pending_focus_action_without_redundant_ipc() {
        const APP: u32 = 57;
        let (mut compositor, stream) = tokio::io::duplex(64 * 1024);
        let (mut control, commands) = tokio::io::duplex(64 * 1024);
        let mut events = Events::mock_connection(stream, commands);
        let watch = Watch::new(APP, |_| None);

        let scenario = async {
            compositor
                .write_all(&ipc_packet(
                    WINDOW,
                    &json!({
                        "change": "new",
                        "container": {
                            "id": 216, "pid": 201, "shell": "xwayland", "fullscreen_mode": 0,
                            "window_properties": {"class": "steam_app_553420"},
                            "rect": {"width": 1920, "height": 1080},
                            "geometry": {"width": 1920, "height": 1080}
                        }
                    }),
                ))
                .await
                .unwrap();
            // Aurora immediately regains focus during DEBOUNCE: queued Focus action must cancel.
            compositor
                .write_all(&ipc_packet(
                    WINDOW,
                    &json!({"change":"focus","container":{"id":7,"pid":APP,"fullscreen_mode":0}}),
                ))
                .await
                .unwrap();
            let mut probe = [0u8; 1];
            assert!(
                tokio::time::timeout(DEBOUNCE + Duration::from_millis(60), control.read(&mut probe))
                    .await
                    .is_err(),
                "launcher focus must cancel pending Focus action before issuing GET_TREE"
            );
        };

        tokio::select! {
            state = events.run_with(APP, watch, false) => panic!("observer ended early: {state:?}"),
            done = tokio::time::timeout(Duration::from_secs(2), scenario) => done.unwrap(),
        }
    }
}
